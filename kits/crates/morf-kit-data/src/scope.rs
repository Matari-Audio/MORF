//! Triggers that hold an oscilloscope still, and the columns of a fixed piece of sound. For a
//! scope that scrolls or zooms, use [`crate::trace`] and [`crate::signal_scope`].

use std::sync::Arc;

/// One column of a waveform: the amplitudes it covers, as `[min, max, -rms, rms]`.
pub type Span = [f32; 4];

/// A column without any data. Pictures leave it open: it is not silence.
pub const GAP: Span = [f32::NAN; 4];

/// The loudest amplitude in `spans`.
#[must_use]
pub fn peak(spans: &[Span]) -> f32 {
    spans
        .iter()
        .fold(0.0, |loud, [lo, hi, ..]| loud.max(lo.abs()).max(hi.abs()))
}

/// Reduces `samples` to `columns` columns that lose no peak. A sample that is not finite counts
/// as missing, and a column of only those is a [`GAP`]. Fewer samples than columns repeat.
#[must_use]
pub fn reduce(samples: &[f32], columns: usize) -> Arc<[Span]> {
    if samples.is_empty() {
        return Arc::from([]);
    }
    let edge = |column: usize| (column as u128 * samples.len() as u128 / columns as u128) as usize;
    (0..columns)
        .map(|column| {
            let from = edge(column);
            of(samples[from..edge(column + 1).max(from + 1)]
                .iter()
                .copied())
        })
        .collect()
}

/// The column between two positions in `samples` that need not be whole. Outside there is
/// silence. A column narrower than a sample follows a smooth curve through its neighbours.
#[must_use]
pub fn column(samples: &[f32], from: f32, to: f32) -> Span {
    if samples.is_empty() || !from.is_finite() || !to.is_finite() {
        return [0.0; 4];
    }
    let (from, to) = (from.min(to), from.max(to));
    if to - from < 1.0 {
        let points = [from, 0.5 * (from + to), to].map(|at| smooth(samples, at));
        return of(points.into_iter());
    }
    let ends = [from, to].map(|at| {
        if at < 0.0 || at >= samples.len() as f32 {
            return 0.0;
        }
        let i = at as usize;
        let next = samples.get(i + 1).copied().unwrap_or(0.0);
        samples[i] + at.fract() * (next - samples[i])
    });
    let start = (from.floor().max(0.0) as usize + 1).min(samples.len());
    let end = (to.ceil().max(0.0) as usize).clamp(start, samples.len());
    of(ends.into_iter().chain(samples[start..end].iter().copied()))
}

fn of(samples: impl Iterator<Item = f32>) -> Span {
    let (mut lo, mut hi, mut power, mut many) = (f32::INFINITY, f32::NEG_INFINITY, 0.0_f32, 0_u32);
    for x in samples.filter(|x| x.is_finite()) {
        (lo, hi) = (lo.min(x), hi.max(x));
        power += x * x;
        many += 1;
    }
    if many == 0 {
        return GAP;
    }
    let rms = (power / many as f32).sqrt();
    [lo, hi, -rms, rms]
}

/// Catmull-Rom between the samples around `at`.
fn smooth(samples: &[f32], at: f32) -> f32 {
    let last = samples.len() - 1;
    if at < 0.0 || at >= samples.len() as f32 {
        return 0.0;
    }
    let (i, u) = (at as usize, at.fract());
    if i == last {
        return samples[last] * (1.0 - u);
    }
    let [a, b, c, d] = [
        samples[i.saturating_sub(1)],
        samples[i],
        samples[i + 1],
        samples[(i + 2).min(last)],
    ];
    let cubic = 2.0 * a - 5.0 * b + 4.0 * c - d + u * (3.0 * b - a - 3.0 * c + d);
    b + 0.5 * u * (c - a + u * cubic)
}

/// Where each point of a picture is in the samples: after one, and how far on the way to the next.
pub type Places = Vec<(usize, f32)>;

/// The samples at `places`, with a straight line between neighbours.
#[must_use]
pub fn read_at(samples: &[f32], places: &Places) -> Vec<f32> {
    let get = |i: usize| samples.get(i).copied().unwrap_or(0.0);
    places
        .iter()
        .map(|&(i, part)| get(i) + part * (get(i + 1) - get(i)))
        .collect()
}

/// Reads linearly interpolated samples into reusable storage, replacing its contents.
/// As with [`read_at`], missing neighbours contribute silence.
pub fn read_at_into(samples: &[f32], places: &[(usize, f32)], out: &mut Vec<f32>) {
    let get = |i: usize| samples.get(i).copied().unwrap_or(0.0);
    out.clear();
    out.extend(places.iter().map(|&(i, part)| {
        let a = get(i);
        a + part * (get(i.saturating_add(1)) - a)
    }));
}

/// How alike two pictures are, `-1..=1`, whatever their size.
#[must_use]
pub fn alike(a: &[f32], b: &[f32]) -> f32 {
    let sum = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(a, b)| a * b).sum::<f32>();
    sum(a, b) / (sum(a, a) * sum(b, b)).sqrt().max(1e-9)
}

/// What decides where a picture starts, so that a steady sound stands still.
#[derive(Debug, Clone, Copy)]
pub enum Trigger<'a> {
    /// Nothing: the newest sound.
    Free,
    /// The last zero crossing upwards since the sound went below `-arm`.
    Crossing { arm: f32 },
    /// A note that started this many samples in.
    Note(usize),
    /// The last multiple of the picture's length in a song, whose position at the first sample
    /// is given in samples.
    Tempo { song: f64 },
    /// The last complete round of a phase that runs from 0 to `round` beside the samples. The
    /// picture is stretched by it, so that any pitch fills it.
    Phase { turn: &'a [f32], round: f32 },
    /// The piece that looks most like what is shown now, at most one width back.
    Alike { shown: &'a [f32] },
}

impl Trigger<'_> {
    /// Finds `width` samples in `samples` and spreads `columns` points over them. Without a
    /// match, for example in silence or before there is enough sound, there are none.
    #[must_use]
    pub fn places(self, samples: &[f32], width: f64, columns: usize) -> Option<Places> {
        if let Self::Phase { turn, round } = self {
            return phase(turn, round, columns);
        }
        let last = samples.len() as f64 - 1.0 - width;
        if !(width >= 1.0 && last >= 0.0) || columns < 2 {
            return None;
        }
        let start = match self {
            Self::Free => last,
            Self::Crossing { arm } => crossing(&samples[..last as usize + 1], arm)? as f64,
            Self::Note(at) => Some(at as f64).filter(|at| *at <= last)?,
            Self::Tempo { song } => {
                let at = ((song + last) / width).floor() * width - song;
                Some(at).filter(|at| *at >= 0.0)?
            }
            Self::Alike { shown } => look(samples, last, width, shown)?,
            Self::Phase { .. } => return None,
        };
        let step = width / (columns - 1) as f64;
        let place = |column: usize| {
            let at = start + step * column as f64;
            (at as usize, at.fract() as f32)
        };
        Some((0..columns).map(place).collect())
    }
}

fn crossing(samples: &[f32], arm: f32) -> Option<usize> {
    let (mut armed, mut found) = (false, None);
    for (i, pair) in samples.windows(2).enumerate() {
        if pair[1] < -arm {
            armed = true;
        } else if armed && pair[0] < 0.0 && pair[1] >= 0.0 {
            (armed, found) = (false, Some(i + 1));
        }
    }
    found
}

fn phase(turn: &[f32], round: f32, columns: usize) -> Option<Places> {
    let phase = |i: usize| turn[i].rem_euclid(round);
    let mut starts = (1..turn.len())
        .rev()
        .filter(|&i| phase(i) + 0.5 * round < phase(i - 1));
    let (end, begin) = (starts.next()?, starts.next()?);
    let mut i = begin;
    let place = |column: usize| {
        let want = round * column as f32 / (columns - 1) as f32;
        while i + 1 < end && phase(i + 1) <= want {
            i += 1;
        }
        let (from, to) = (phase(i), if i + 1 < end { phase(i + 1) } else { round });
        (i, ((want - from) / (to - from).max(1e-6)).clamp(0.0, 1.0))
    };
    Some((0..columns).map(place).collect())
}

fn look(samples: &[f32], last: f64, width: f64, shown: &[f32]) -> Option<f64> {
    /// Places that are tried, and points that are compared.
    const TRIES: usize = 192;
    const POINTS: usize = 64;
    if last < width || shown.is_empty() {
        return None;
    }
    let shown: Vec<f32> = (0..POINTS)
        .map(|i| shown[i * shown.len() / POINTS])
        .collect();
    (0..TRIES)
        .map(|i| last - width * i as f64 / TRIES as f64)
        .map(|start| {
            let at = |i: usize| samples[(start + width * i as f64 / POINTS as f64) as usize];
            let now: Vec<f32> = (0..POINTS).map(at).collect();
            (alike(&now, &shown), start)
        })
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, start)| start)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_at_into_matches_read_at_and_reuses_capacity() {
        let samples = [0.0_f32, 2.0, -4.0, 6.0];
        let places = vec![(0, 0.25), (1, 0.5), (2, 0.75), (3, 0.5)];
        let expected = read_at(&samples, &places);

        let mut out = Vec::with_capacity(16);
        out.extend([9.0, 9.0]);
        let ptr = out.as_ptr();
        let cap = out.capacity();
        read_at_into(&samples, &places, &mut out);

        assert_eq!(out, expected);
        assert_eq!(out.as_ptr(), ptr);
        assert_eq!(out.capacity(), cap);
    }
}

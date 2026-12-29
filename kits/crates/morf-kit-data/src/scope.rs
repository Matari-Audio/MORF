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
        let mut out = Places::new();
        self.places_into(samples, width, columns, &mut out)
            .then_some(out)
    }

    /// Finds `width` samples in `samples` and writes `columns` points into reusable storage `out`,
    /// replacing its contents. Returns `true` when a trigger match was found; returns `false` and
    /// clears `out` when there is no match.
    pub fn places_into(
        self,
        samples: &[f32],
        width: f64,
        columns: usize,
        out: &mut Places,
    ) -> bool {
        out.clear();
        if samples.is_empty() || columns < 2 {
            return false;
        }
        if let Self::Phase { turn, round } = self {
            return phase_into(turn, round, columns, out);
        }
        let last = samples.len() as f64 - 1.0 - width;
        if !(width >= 1.0 && last >= 0.0) {
            return false;
        }
        let Some(start) = (match self {
            Self::Free => Some(last),
            Self::Crossing { arm } => {
                crossing(&samples[..last as usize + 1], arm).map(|i| i as f64)
            }
            Self::Note(at) => Some(at as f64).filter(|at| *at <= last),
            Self::Tempo { song } => {
                let at = ((song + last) / width).floor() * width - song;
                Some(at).filter(|at| *at >= 0.0)
            }
            Self::Alike { shown } => look(samples, last, width, shown),
            Self::Phase { .. } => None,
        }) else {
            return false;
        };
        let step = width / (columns - 1) as f64;
        out.reserve(columns);
        out.extend((0..columns).map(|column| {
            let at = start + step * column as f64;
            (at as usize, at.fract() as f32)
        }));
        true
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

fn phase_into(turn: &[f32], round: f32, columns: usize, out: &mut Places) -> bool {
    if columns < 2 || turn.len() < 2 || !round.is_finite() || round <= 0.0 {
        return false;
    }
    let phase = |i: usize| turn[i].rem_euclid(round);
    let mut starts = (1..turn.len()).rev().filter(|&i| {
        turn[i].is_finite() && turn[i - 1].is_finite() && phase(i) + 0.5 * round < phase(i - 1)
    });
    let (Some(end), Some(begin)) = (starts.next(), starts.next()) else {
        return false;
    };
    if !turn[begin..=end].iter().all(|s| s.is_finite()) {
        return false;
    }
    let mut i = begin;
    out.reserve(columns);
    out.extend((0..columns).map(|column| {
        let want = round * column as f32 / (columns - 1) as f32;
        while i + 1 < end && phase(i + 1) <= want {
            i += 1;
        }
        let (from, to) = (phase(i), if i + 1 < end { phase(i + 1) } else { round });
        (i, ((want - from) / (to - from).max(1e-6)).clamp(0.0, 1.0))
    }));
    true
}

fn look(samples: &[f32], last: f64, width: f64, shown: &[f32]) -> Option<f64> {
    /// Places that are tried, and points that are compared.
    const TRIES: usize = 192;
    const POINTS: usize = 64;
    if last < width || shown.is_empty() {
        return None;
    }
    let shown_buf: [f32; POINTS] = std::array::from_fn(|i| shown[i * shown.len() / POINTS]);
    let shown_energy: f32 = shown_buf.iter().map(|&x| x * x).sum();
    (0..TRIES)
        .map(|i| last - width * i as f64 / TRIES as f64)
        .map(|start| {
            let (mut dot, mut now_energy) = (0.0_f32, 0.0_f32);
            for (i, &ref_sample) in shown_buf.iter().enumerate() {
                let s = samples[(start + width * i as f64 / POINTS as f64) as usize];
                dot += s * ref_sample;
                now_energy += s * s;
            }
            let score = dot / (now_energy * shown_energy).sqrt().max(1e-9);
            (score, start)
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

    fn reference_look(samples: &[f32], last: f64, width: f64, shown: &[f32]) -> Option<f64> {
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

    #[test]
    fn alike_trigger_matches_reference_oracle_bit_for_bit() {
        let len = 2048;
        let signals: [Vec<f32>; 3] = [
            // Pure sine
            (0..len).map(|i| (i as f32 * 0.09).sin()).collect(),
            // Multi-harmonic saw-like wave
            (0..len)
                .map(|i| {
                    let t = i as f32 * 0.045;
                    0.6 * t.sin() + 0.3 * (2.0 * t).sin() - 0.15 * (3.0 * t).cos()
                })
                .collect(),
            // Chirp / transient burst
            (0..len)
                .map(|i| {
                    let x = i as f32 / len as f32;
                    (x * x * 180.0).sin() * (0.2 + 0.8 * x)
                })
                .collect(),
        ];

        for samples in &signals {
            let width = 317.5_f64;
            let last = samples.len() as f64 - 1.0 - width;
            let shown = &samples[500..756];
            let got = look(samples, last, width, shown);
            let expected = reference_look(samples, last, width, shown);
            assert_eq!(
                got.map(f64::to_bits),
                expected.map(f64::to_bits),
                "stack-buffered look() must match reference bit-for-bit"
            );
        }
    }

    #[test]
    fn places_into_matches_places_for_all_triggers_and_reuses_capacity() {
        let samples: Vec<f32> = (0..1024).map(|i| (i as f32 * 0.08).sin()).collect();
        let shown: Vec<f32> = (0..256).map(|i| (i as f32 * 0.08 + 0.5).sin()).collect();
        let turn: Vec<f32> = (0..1024).map(|i| (i as f32 * 0.03) % 1.0).collect();

        let triggers = [
            Trigger::Free,
            Trigger::Crossing { arm: 0.2 },
            Trigger::Note(120),
            Trigger::Tempo { song: 345.0 },
            Trigger::Phase {
                turn: &turn,
                round: 1.0,
            },
            Trigger::Alike { shown: &shown },
        ];

        let mut out = Places::with_capacity(512);
        let ptr = out.as_ptr();
        let cap = out.capacity();

        for trigger in triggers {
            let expected = trigger.places(&samples, 256.0, 256);
            let matched = trigger.places_into(&samples, 256.0, 256, &mut out);
            assert_eq!(matched, expected.is_some());
            if let Some(exp) = expected {
                assert_eq!(out, exp);
            } else {
                assert!(out.is_empty());
            }
            assert_eq!(out.as_ptr(), ptr, "places_into must reuse buffer pointer");
            assert_eq!(
                out.capacity(),
                cap,
                "places_into must reuse buffer capacity"
            );
        }

        // Repeated Alike searches must stay fast and never reallocate `out`.
        for _ in 0..200 {
            assert!(Trigger::Alike { shown: &shown }.places_into(&samples, 256.0, 256, &mut out));
        }
        assert_eq!(out.as_ptr(), ptr);
        assert_eq!(out.capacity(), cap);
    }

    #[test]
    fn places_guards_huge_columns_on_empty_input_and_non_finite_phase_samples() {
        // Must validate inputs (including empty `samples` even with valid `turn` phase data)
        // before reserving `columns`, never panicking on `(empty, usize::MAX)`.
        assert_eq!(Trigger::Free.places(&[], 16.0, usize::MAX), None);
        assert_eq!(
            Trigger::Phase {
                turn: &[],
                round: 1.0,
            }
            .places(&[], 16.0, usize::MAX),
            None
        );

        let valid_turn: Vec<f32> = (0..128).map(|i| (i as f32 * 0.05) % 1.0).collect();
        assert_eq!(
            Trigger::Phase {
                turn: &valid_turn,
                round: 1.0,
            }
            .places(&[], 16.0, usize::MAX),
            None,
            "valid phase data with empty samples must return None before reserving columns"
        );

        // Non-finite or non-positive `round` must return None cleanly.
        for bad_round in [0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(
                Trigger::Phase {
                    turn: &valid_turn,
                    round: bad_round,
                }
                .places(&valid_turn, 32.0, 32),
                None,
                "bad round {bad_round} must not produce places"
            );
        }

        // Interior NaN or Inf sample inside the detected phase cycle must be rejected cleanly
        // rather than emitting NaN interpolation fractions.
        for bad_sample in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut turn = valid_turn.clone();
            // Corrupt an interior point inside the last complete phase cycle (indices ~80..120).
            turn[105] = bad_sample;
            assert_eq!(
                Trigger::Phase {
                    turn: &turn,
                    round: 1.0,
                }
                .places(&turn, 32.0, 32),
                None,
                "interior {bad_sample} phase sample must return None"
            );
        }
    }
}

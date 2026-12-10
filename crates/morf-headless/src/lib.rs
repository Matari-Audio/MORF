#![forbid(unsafe_code)]
//! Deterministic headless framebuffer export (PPM), perceptual pixel-diff / PSNR
//! golden-image regression harness, per-phase profiler (Perfetto/Chrome Trace JSON +
//! ASCII reports), and virtual-clock regression runner for MORF Next.

use std::fmt::Write as _;
use std::time::Instant;

/// Deterministic RGBA8 headless frame buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadlessFrame {
    pub width: u32,
    pub height: u32,
    pub rgba8: Vec<u8>,
}

impl HeadlessFrame {
    pub fn from_rgba8(width: u32, height: u32, rgba8: Vec<u8>) -> Result<Self, &'static str> {
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or("dimensions overflow")?;
        if rgba8.len() != expected {
            return Err("rgba8 buffer length mismatch");
        }
        Ok(Self { width, height, rgba8 })
    }

    pub fn solid(width: u32, height: u32, rgba: [u8; 4]) -> Self {
        let count = (width as usize) * (height as usize);
        let mut rgba8 = Vec::with_capacity(count * 4);
        for _ in 0..count {
            rgba8.extend_from_slice(&rgba);
        }
        Self { width, height, rgba8 }
    }

    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        [self.rgba8[idx], self.rgba8[idx + 1], self.rgba8[idx + 2], self.rgba8[idx + 3]]
    }

    pub fn set_pixel(&mut self, x: u32, y: u32, rgba: [u8; 4]) {
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        self.rgba8[idx..idx + 4].copy_from_slice(&rgba);
    }

    /// Exports binary P6 PPM image bytes (RGB) for zero-dependency visual inspection.
    pub fn encode_ppm(&self) -> Vec<u8> {
        let header = format!("P6\n{} {}\n255\n", self.width, self.height);
        let mut out =
            Vec::with_capacity(header.len() + (self.width as usize) * (self.height as usize) * 3);
        out.extend_from_slice(header.as_bytes());
        for px in self.rgba8.as_chunks::<4>().0 {
            out.extend_from_slice(&px[..3]);
        }
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DiffReport {
    pub total_pixels: usize,
    pub changed_pixels: usize,
    pub max_channel_delta: u8,
    pub rmse: f64,
    pub psnr_db: f64,
}

impl DiffReport {
    pub fn changed_ratio(self) -> f64 {
        if self.total_pixels == 0 { 0.0 } else { self.changed_pixels as f64 / self.total_pixels as f64 }
    }
}

pub fn diff_frames(
    expected: &HeadlessFrame,
    actual: &HeadlessFrame,
    channel_tolerance: u8,
) -> Result<DiffReport, &'static str> {
    if expected.width != actual.width || expected.height != actual.height {
        return Err("frame dimensions do not match");
    }
    let total_pixels = (expected.width as usize) * (expected.height as usize);
    let mut changed_pixels = 0usize;
    let mut max_channel_delta = 0u8;
    let mut sum_sq = 0.0f64;

    for (a, b) in expected.rgba8.as_chunks::<4>().0.iter().zip(actual.rgba8.as_chunks::<4>().0.iter()) {
        let mut px_max = 0u8;
        for c in 0..4 {
            let d = a[c].abs_diff(b[c]);
            px_max = px_max.max(d);
            sum_sq += f64::from(d) * f64::from(d);
        }
        max_channel_delta = max_channel_delta.max(px_max);
        if px_max > channel_tolerance {
            changed_pixels += 1;
        }
    }

    let mse = if total_pixels == 0 { 0.0 } else { sum_sq / (total_pixels as f64 * 4.0) };
    let rmse = mse.sqrt();
    let psnr_db = if mse == 0.0 { f64::INFINITY } else { 20.0 * (255.0_f64 / rmse).log10() };
    Ok(DiffReport { total_pixels, changed_pixels, max_channel_delta, rmse, psnr_db })
}

#[derive(Debug, Clone, Copy)]
pub struct GoldenAssert;

impl GoldenAssert {
    pub fn assert_matches(
        expected: &HeadlessFrame,
        actual: &HeadlessFrame,
        max_changed_ratio: f64,
        channel_tolerance: u8,
    ) -> Result<DiffReport, String> {
        let rep = diff_frames(expected, actual, channel_tolerance).map_err(str::to_owned)?;
        if rep.changed_ratio() > max_changed_ratio {
            return Err(format!(
                "visual regression: {}/{} pixels changed ({:.3}% > {:.3}%), max_delta={}, psnr={:.2} dB",
                rep.changed_pixels,
                rep.total_pixels,
                rep.changed_ratio() * 100.0,
                max_changed_ratio * 100.0,
                rep.max_channel_delta,
                rep.psnr_db,
            ));
        }
        Ok(rep)
    }
}

/// Aggregated latency summary (nanoseconds) for a single profiling phase.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PhaseSummary {
    pub count: usize,
    pub p50_ns: u64,
    pub p95_ns: u64,
    pub p99_ns: u64,
    pub max_ns: u64,
    pub mean_ns: f64,
}

/// Per-phase nanosecond timing accumulator with exact nearest-rank percentiles.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PhaseStats {
    samples_ns: Vec<u64>,
}

impl PhaseStats {
    pub fn new() -> Self { Self { samples_ns: Vec::new() } }
    pub fn push(&mut self, duration_ns: u64) { self.samples_ns.push(duration_ns); }

    pub fn record_since(&mut self, start: Instant) -> u64 {
        let ns = start.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
        self.samples_ns.push(ns);
        ns
    }

    pub fn samples(&self) -> &[u64] { &self.samples_ns }

    pub fn summary(&self) -> PhaseSummary {
        if self.samples_ns.is_empty() {
            return PhaseSummary::default();
        }
        let mut sorted = self.samples_ns.clone();
        sorted.sort_unstable();
        let n = sorted.len();
        let sum: u128 = sorted.iter().map(|&v| u128::from(v)).sum();
        let pct = |p: f64| -> u64 {
            let rank = ((p / 100.0) * n as f64).ceil() as usize;
            sorted[rank.saturating_sub(1).min(n - 1)]
        };
        PhaseSummary {
            count: n,
            p50_ns: pct(50.0),
            p95_ns: pct(95.0),
            p99_ns: pct(99.0),
            max_ns: sorted[n - 1],
            mean_ns: sum as f64 / n as f64,
        }
    }
}

/// Per-frame timing breakdown (nanoseconds) and optional heap allocation telemetry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameSample {
    pub frame_index: u64,
    pub timestamp_ns: u64,
    pub layout_ns: u64,
    pub paint_ns: u64,
    pub composite_ns: u64,
    pub total_ns: u64,
    pub alloc_count: Option<u64>,
    pub alloc_bytes: Option<u64>,
    pub label: Option<&'static str>,
}

impl FrameSample {
    pub fn from_phases(layout_ns: u64, paint_ns: u64, composite_ns: u64) -> Self {
        Self {
            layout_ns,
            paint_ns,
            composite_ns,
            total_ns: layout_ns.saturating_add(paint_ns).saturating_add(composite_ns),
            ..Self::default()
        }
    }

    pub fn with_allocs(mut self, alloc_count: u64, alloc_bytes: u64) -> Self {
        self.alloc_count = Some(alloc_count);
        self.alloc_bytes = Some(alloc_bytes);
        self
    }

    /// Times a closure with `std::time::Instant` and returns `(output, elapsed_ns)`.
    pub fn measure<T>(f: impl FnOnce() -> T) -> (T, u64) {
        let start = Instant::now();
        let out = f();
        (out, start.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64)
    }
}

/// Multi-phase headless profiler with Perfetto/Chrome Trace JSON and ASCII reporting.
#[derive(Debug, Clone, Default)]
pub struct HeadlessProfiler {
    pub name: String,
    pub layout: PhaseStats,
    pub paint: PhaseStats,
    pub composite: PhaseStats,
    pub total: PhaseStats,
    frames: Vec<FrameSample>,
}

impl HeadlessProfiler {
    pub fn new(name: impl Into<String>) -> Self {
        Self { name: name.into(), ..Self::default() }
    }

    pub fn record(&mut self, mut sample: FrameSample) {
        if sample.total_ns == 0 {
            sample.total_ns = sample
                .layout_ns
                .saturating_add(sample.paint_ns)
                .saturating_add(sample.composite_ns);
        }
        self.layout.push(sample.layout_ns);
        self.paint.push(sample.paint_ns);
        self.composite.push(sample.composite_ns);
        self.total.push(sample.total_ns);
        self.frames.push(sample);
    }

    pub fn frames(&self) -> &[FrameSample] { &self.frames }

    pub fn summary(&self, phase: &str) -> Option<PhaseSummary> {
        match phase {
            "layout" => Some(self.layout.summary()),
            "paint" => Some(self.paint.summary()),
            "composite" => Some(self.composite.summary()),
            "total" => Some(self.total.summary()),
            _ => None,
        }
    }

    /// Emits valid Chrome Trace Event Format / Perfetto JSON (`ui.perfetto.dev`).
    pub fn to_chrome_trace_json(&self) -> String {
        let mut out = String::with_capacity(self.frames.len() * 320 + 64);
        out.push_str("{\"traceEvents\":[");
        let mut first = true;
        let mut cursor_ns = 0u64;
        for f in &self.frames {
            let t0 = cursor_ns.max(f.timestamp_ns);
            cursor_ns = t0.saturating_add(f.total_ns.max(1));
            push_trace_span(&mut out, &mut first, "frame", "morf.frame", t0, f.total_ns, f);
            let t1 = t0.saturating_add(f.layout_ns);
            let t2 = t1.saturating_add(f.paint_ns);
            push_trace_span(&mut out, &mut first, "layout", "morf.phase", t0, f.layout_ns, f);
            push_trace_span(&mut out, &mut first, "paint", "morf.phase", t1, f.paint_ns, f);
            push_trace_span(&mut out, &mut first, "composite", "morf.phase", t2, f.composite_ns, f);
            if f.alloc_count.is_some() || f.alloc_bytes.is_some() {
                if !first { out.push(','); }
                first = false;
                let _ = write!(
                    out,
                    "{{\"name\":\"heap\",\"cat\":\"morf.alloc\",\"ph\":\"C\",\"ts\":{:.3},\"pid\":1,\"tid\":1,\"args\":{{\"alloc_count\":{},\"alloc_bytes\":{}}}}}",
                    t0 as f64 / 1_000.0,
                    f.alloc_count.unwrap_or(0),
                    f.alloc_bytes.unwrap_or(0),
                );
            }
        }
        out.push_str("]}");
        out
    }

    /// Formats a CI/terminal ASCII summary table and `total_ns` latency histogram.
    pub fn format_report(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "MORF Headless Profile: {} ({} frames)", self.name, self.frames.len());
        let _ = writeln!(
            out,
            "{:<10} {:>6} {:>10} {:>10} {:>10} {:>10} {:>10}",
            "Phase", "Count", "p50(us)", "p95(us)", "p99(us)", "max(us)", "mean(us)"
        );
        for (label, s) in [
            ("layout", self.layout.summary()),
            ("paint", self.paint.summary()),
            ("composite", self.composite.summary()),
            ("total", self.total.summary()),
        ] {
            let _ = writeln!(
                out,
                "{:<10} {:>6} {:>10.1} {:>10.1} {:>10.1} {:>10.1} {:>10.1}",
                label, s.count, s.p50_ns as f64 / 1e3, s.p95_ns as f64 / 1e3,
                s.p99_ns as f64 / 1e3, s.max_ns as f64 / 1e3, s.mean_ns / 1e3,
            );
        }
        if self.frames.iter().any(|f| f.alloc_count.is_some() || f.alloc_bytes.is_some()) {
            let cnt: u64 = self.frames.iter().filter_map(|f| f.alloc_count).sum();
            let bytes: u64 = self.frames.iter().filter_map(|f| f.alloc_bytes).sum();
            let _ = writeln!(out, "Heap Allocs: {} allocs, {} bytes total", cnt, bytes);
        }
        let samples = self.total.samples();
        if !samples.is_empty() {
            let min_ns = samples.iter().copied().min().unwrap_or(0);
            let max_ns = samples.iter().copied().max().unwrap_or(min_ns);
            let span = (max_ns - min_ns).max(1);
            let mut bins = [0usize; 6];
            for &v in samples {
                let idx = (((v - min_ns) as u128 * 6) / (span as u128 + 1)).min(5) as usize;
                bins[idx] += 1;
            }
            let peak = bins.iter().copied().max().unwrap_or(1).max(1);
            let _ = writeln!(out, "Total Latency Histogram:");
            for (i, &cnt) in bins.iter().enumerate() {
                let lo = min_ns as f64 + (span as f64 * i as f64) / 6.0;
                let hi = min_ns as f64 + (span as f64 * (i + 1) as f64) / 6.0;
                let bar = "#".repeat((cnt * 24) / peak);
                let _ = writeln!(out, "  {:>7.1}-{:<7.1} us | {:<24} ({})", lo / 1e3, hi / 1e3, bar, cnt);
            }
        }
        out
    }
}

fn push_trace_span(out: &mut String, first: &mut bool, name: &str, cat: &str, ts_ns: u64, dur_ns: u64, f: &FrameSample) {
    if !*first { out.push(','); }
    *first = false;
    let _ = write!(
        out,
        "{{\"name\":\"{}\",\"cat\":\"{}\",\"ph\":\"X\",\"ts\":{:.3},\"dur\":{:.3},\"pid\":1,\"tid\":1,\"args\":{{\"frame\":{}",
        name, cat, ts_ns as f64 / 1_000.0, dur_ns as f64 / 1_000.0, f.frame_index
    );
    if let Some(lbl) = f.label {
        out.push_str(",\"label\":\"");
        for ch in lbl.chars() {
            match ch {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                c if c.is_control() => { let _ = write!(out, "\\u{:04x}", c as u32); }
                c => out.push(c),
            }
        }
        out.push('"');
    }
    out.push_str("}}");
}

/// Deterministic scripted input/lifecycle event for `VirtualClockSession`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ScriptStep {
    AdvanceMs(f32),
    PointerMove(f32, f32),
    PointerDown(f32, f32),
    PointerUp(f32, f32),
    Resize(u32, u32, f32),
    SetParam(u32, f32),
    Snapshot(&'static str),
}

/// Deterministic virtual-time headless driver feeding `HeadlessProfiler`.
#[derive(Debug, Clone)]
pub struct VirtualClockSession {
    pub dt_ms: f64,
    pub frame_index: u64,
    pub elapsed_ms: f64,
    pub profiler: HeadlessProfiler,
    snapshots: Vec<(u64, &'static str)>,
}

impl VirtualClockSession {
    pub fn new(name: impl Into<String>, dt_ms: f64) -> Self {
        Self {
            dt_ms: dt_ms.max(0.0),
            frame_index: 0,
            elapsed_ms: 0.0,
            profiler: HeadlessProfiler::new(name),
            snapshots: Vec::new(),
        }
    }

    pub fn snapshots(&self) -> &[(u64, &'static str)] { &self.snapshots }

    pub fn run<F>(&mut self, steps: &[ScriptStep], mut tick: F)
    where
        F: FnMut(u64, f64, &ScriptStep) -> FrameSample,
    {
        for step in steps {
            let (sub_steps, step_dt) = match *step {
                ScriptStep::AdvanceMs(ms) => {
                    let ms = f64::from(ms.max(0.0));
                    let n = if self.dt_ms > 0.0 { (ms / self.dt_ms).round().max(1.0) as u64 } else { 1 };
                    (n, ms / n as f64)
                }
                _ => (1, self.dt_ms),
            };
            for _ in 0..sub_steps {
                let mut sample = tick(self.frame_index, self.elapsed_ms, step);
                sample.frame_index = self.frame_index;
                if sample.timestamp_ns == 0 {
                    sample.timestamp_ns = (self.elapsed_ms * 1_000_000.0).round() as u64;
                }
                if let ScriptStep::Snapshot(tag) = *step {
                    sample.label = sample.label.or(Some(tag));
                    self.snapshots.push((self.frame_index, tag));
                }
                self.profiler.record(sample);
                self.frame_index += 1;
                self.elapsed_ms += step_dt;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_match_subtolerance_aa_shift_regression_and_ppm_export() {
        let base = HeadlessFrame::solid(16, 16, [24, 28, 36, 255]);
        let exact = diff_frames(&base, &base, 0).expect("exact");
        assert_eq!(exact.changed_pixels, 0);
        assert!(exact.psnr_db.is_infinite());

        let mut aa_shift = base.clone();
        aa_shift.set_pixel(4, 4, [25, 28, 36, 255]);
        assert!(GoldenAssert::assert_matches(&base, &aa_shift, 0.0, 1).is_ok());

        let mut broken = base.clone();
        for x in 0..8 { broken.set_pixel(x, 0, [255, 0, 0, 255]); }
        assert!(GoldenAssert::assert_matches(&base, &broken, 0.01, 2).is_err());

        let ppm = base.encode_ppm();
        assert!(ppm.starts_with(b"P6\n16 16\n255\n"));
        assert_eq!(ppm.len(), b"P6\n16 16\n255\n".len() + 16 * 16 * 3);
    }

    #[test]
    fn phase_stats_exact_percentiles_and_mean() {
        let mut stats = PhaseStats::new();
        for v in (1..=100u64).rev() {
            stats.push(v * 1_000);
        }
        let s = stats.summary();
        assert_eq!(s.count, 100);
        assert_eq!((s.p50_ns, s.p95_ns, s.p99_ns, s.max_ns), (50_000, 95_000, 99_000, 100_000));
        assert!((s.mean_ns - 50_500.0).abs() < 1e-6);
    }

    #[test]
    fn chrome_trace_json_and_ascii_report_generation() {
        let mut prof = HeadlessProfiler::new("kontra_idle");
        prof.record(FrameSample::from_phases(120_000, 340_000, 80_000).with_allocs(2, 512));
        let mut s2 = FrameSample::from_phases(150_000, 410_000, 90_000).with_allocs(0, 0);
        s2.label = Some("snap\"1");
        prof.record(s2);

        let json = prof.to_chrome_trace_json();
        assert!(json.starts_with("{\"traceEvents\":[") && json.ends_with("]}"));
        assert!(json.contains("\"name\":\"layout\"") && json.contains("\"name\":\"heap\""));
        assert!(json.contains("\"label\":\"snap\\\"1\""));
        assert_eq!(json.chars().filter(|&c| c == '{').count(), json.chars().filter(|&c| c == '}').count());

        let report = prof.format_report();
        assert!(report.contains("MORF Headless Profile: kontra_idle (2 frames)"));
        assert!(report.contains("Heap Allocs: 2 allocs, 512 bytes total"));
        assert!(report.contains("Total Latency Histogram:"));
        assert!(report.contains("composite"));
    }

    #[test]
    fn virtual_clock_session_is_deterministic() {
        let script = [
            ScriptStep::Resize(1280, 720, 2.0),
            ScriptStep::AdvanceMs(32.0),
            ScriptStep::PointerMove(120.0, 64.0),
            ScriptStep::PointerDown(120.0, 64.0),
            ScriptStep::SetParam(3, 0.75),
            ScriptStep::PointerUp(120.0, 64.0),
            ScriptStep::Snapshot("after_drag"),
        ];
        let mut session = VirtualClockSession::new("kurv_drag", 16.0);
        session.run(&script, |frame, elapsed_ms, step| {
            let base = 100_000 + frame * 10_000 + (elapsed_ms as u64) * 100;
            let bump = matches!(step, ScriptStep::Resize(..)) as u64 * 50_000;
            FrameSample::from_phases(base + bump, base * 2, 40_000)
        });
        assert_eq!(session.frame_index, 8);
        assert!((session.elapsed_ms - 128.0).abs() < 1e-9);
        assert_eq!(session.snapshots(), &[(7, "after_drag")]);
        assert_eq!(session.profiler.frames().len(), 8);
        assert_eq!(session.profiler.frames()[7].label, Some("after_drag"));
        assert_eq!(session.profiler.summary("total").expect("total").count, 8);
    }
}

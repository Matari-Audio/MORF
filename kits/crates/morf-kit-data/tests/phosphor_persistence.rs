//! Unit and `Bench` render tests for `SignalScope` multi-frame phosphor persistence,
//! finite convergence to exact 0-Hz idle, live-core sharpness over decayed trails,
//! `MotionPolicy` degradation, malformed/mismatched/NaN traces, zero/NaN intensity suppression,
//! `before_after` state clearing, and `core_boost == 0.0` bit-identical equivalence.
#![allow(clippy::unwrap_used)]

use morf::prelude::{Color, Input, Len, MotionPolicy, stack};
use morf_kit::testing::Bench;
use morf_kit::{Tokens, Tone};
use morf_kit_data::signal_scope::{Line, Look, PhosphorConfig, PhosphorPersistence, SignalScope};
use morf_kit_data::trace::{Sound, Trace, View};

fn build_pulse_trace(columns: &View, center_frac: f32, amplitude: f32) -> Trace {
    let n = 512usize;
    let center = center_frac * n as f32;
    let sigma = 14.0_f32;
    let samples: Vec<f32> = (0..n)
        .map(|i| {
            let d = (i as f32 - center) / sigma;
            amplitude * (-0.5 * d * d).exp()
        })
        .collect();
    let mut trace = Trace::default();
    trace.read_by(Sound::samples(&samples, 0), columns, |c| {
        (c as f64 / columns.len() as f64) * samples.len() as f64
    });
    trace
}

fn build_silent_trace(columns: &View) -> Trace {
    let samples = vec![0.0_f32; 512];
    let mut trace = Trace::default();
    trace.read_by(Sound::samples(&samples, 0), columns, |c| {
        (c as f64 / columns.len() as f64) * samples.len() as f64
    });
    trace
}

fn region_energy(
    px: &morf::raw::Pixmap,
    bg: [u8; 4],
    x_range: std::ops::Range<u32>,
    y_range: std::ops::Range<u32>,
) -> (u64, u32, (u32, u32)) {
    let mut sum = 0_u64;
    let mut max_diff = 0_u32;
    let mut peak_xy = (x_range.start, y_range.start);
    for y in y_range {
        for x in x_range.clone() {
            let p = px.pixel(x, y);
            let diff = p[0].abs_diff(bg[0]) as u32
                + p[1].abs_diff(bg[1]) as u32
                + p[2].abs_diff(bg[2]) as u32;
            sum += u64::from(diff);
            if diff > max_diff {
                max_diff = diff;
                peak_xy = (x, y);
            }
        }
    }
    (sum, max_diff, peak_xy)
}

#[test]
fn impulse_then_silence_decays_monotonically_to_exact_zero_hz_idle() {
    let t = Tokens::studio();
    let accent = t.tone(Tone::Accent);
    let view = View::new(160.0, 160.0, 160);
    let impulse = build_pulse_trace(&view, 0.5, 0.85);
    let silence = build_silent_trace(&view);

    let cfg = PhosphorConfig::new()
        .decay_secs(0.24)
        .intensity(0.85)
        .core_boost(0.5);
    let mut persistence = PhosphorPersistence::new(cfg);
    assert!(persistence.is_settled());
    assert_eq!(persistence.active_trails(), 0);
    assert_eq!(persistence.max_trail_weight(), 0.0);

    let mut bench = Bench::new((200.0, 100.0));

    // Frame 0: active impulse starts phosphor persistence and requests follow-up decay frame.
    persistence.push(&impulse, 0.0);
    assert!(!persistence.is_settled());
    assert_eq!(persistence.active_trails(), 1);
    bench.frame(Input::default(), &mut |ui| {
        stack([
            SignalScope::new("phosphor-decay-test", view, Look::PHOSPHOR)
                .with_phosphor(ui, &persistence, Line::new(&impulse, accent).width(1.6))
                .el(),
        ])
        .fill(t.tone(Tone::Well))
        .w(Len::Fill)
        .h(Len::Fill)
    });
    assert!(
        bench.ui.is_animating(),
        "active phosphor trail must request a follow-up decay frame"
    );

    // Silence ticks: rendered phosphor energy decays strictly monotonically.
    let mut prev_energy = u64::MAX;
    let mut prev_weight = 1.0_f32;
    for step in 1..=3 {
        persistence.push(&silence, 0.06);
        let weight = persistence.max_trail_weight();
        assert!(
            weight > 0.0 && weight < prev_weight,
            "step {step}: expected strict monotonic weight decay, got {weight} vs {prev_weight}"
        );
        prev_weight = weight;
        assert!(!persistence.is_settled());

        bench.frame(Input::default(), &mut |ui| {
            stack([
                SignalScope::new("phosphor-decay-test", view, Look::PHOSPHOR)
                    .with_phosphor(ui, &persistence, Line::new(&silence, accent).width(1.6))
                    .el(),
            ])
            .fill(t.tone(Tone::Well))
            .w(Len::Fill)
            .h(Len::Fill)
        });
        assert!(
            bench.ui.is_animating(),
            "step {step}: unsettled phosphor trail must continue animating"
        );
        let px = bench.render(1.0);
        let bg = px.pixel(2, 2);
        let (energy, peak, _) = region_energy(&px, bg, 60..140, 4..36);
        assert!(
            peak > 12,
            "step {step}: decayed phosphor afterglow must remain visible before decay_secs, peak={peak}"
        );
        assert!(
            energy < prev_energy,
            "step {step}: rendered phosphor energy must decay strictly ({energy} vs {prev_energy})"
        );
        prev_energy = energy;
    }

    // Final tick passes `decay_secs`: exact convergence to 0-Hz idle.
    persistence.push(&silence, 0.08);
    assert!(persistence.is_settled());
    assert_eq!(persistence.active_trails(), 0);
    assert_eq!(persistence.max_trail_weight(), 0.0);

    bench.frame(Input::default(), &mut |ui| {
        stack([
            SignalScope::new("phosphor-decay-test", view, Look::PHOSPHOR)
                .with_phosphor(ui, &persistence, Line::new(&silence, accent).width(1.6))
                .el(),
        ])
        .fill(t.tone(Tone::Well))
        .w(Len::Fill)
        .h(Len::Fill)
    });
    assert!(
        !bench.ui.is_animating(),
        "settled phosphor scope must stop requesting frames (exact 0-Hz idle)"
    );
    let px_settled = bench.render(1.0);

    // Bit-for-bit equality against clean settled baseline.
    let mut baseline_bench = Bench::new((200.0, 100.0));
    baseline_bench.frame(Input::default(), &mut |ui| {
        stack([
            SignalScope::new("phosphor-decay-baseline", view, Look::PHOSPHOR)
                .with_phosphor(
                    ui,
                    &PhosphorPersistence::new(cfg),
                    Line::new(&silence, accent).width(1.6),
                )
                .el(),
        ])
        .fill(t.tone(Tone::Well))
        .w(Len::Fill)
        .h(Len::Fill)
    });
    let px_baseline = baseline_bench.render(1.0);
    for y in 4..36 {
        for x in 60..140 {
            assert_eq!(
                px_settled.pixel(x, y),
                px_baseline.pixel(x, y),
                "settled phosphor region must match clean silent baseline bit-for-bit at ({x}, {y})"
            );
        }
    }
}

#[test]
fn live_trace_peak_stays_brighter_and_sharper_than_decayed_phosphor_tail() {
    let t = Tokens::studio();
    let accent = Color::from_rgba8(64, 215, 255, 255);
    let view = View::new(200.0, 200.0, 200);
    let left_pulse = build_pulse_trace(&view, 0.28, 0.85);
    let right_pulse = build_pulse_trace(&view, 0.72, 0.85);

    let cfg = PhosphorConfig::new()
        .decay_secs(0.35)
        .intensity(0.75)
        .core_boost(0.55);
    let mut persistence = PhosphorPersistence::new(cfg);

    persistence.push(&left_pulse, 0.0);
    persistence.push(&right_pulse, 0.14);

    let mut bench = Bench::new((240.0, 120.0));
    bench.frame(Input::default(), &mut |ui| {
        stack([
            SignalScope::new("phosphor-core-vs-tail", view, Look::PHOSPHOR)
                .with_phosphor(ui, &persistence, Line::new(&right_pulse, accent).width(1.5))
                .el(),
        ])
        .fill(t.tone(Tone::Well))
        .w(Len::Fill)
        .h(Len::Fill)
    });

    let px = bench.render(1.0);
    let bg = px.pixel(2, 2);

    let (_tail_energy, tail_peak, tail_xy) = region_energy(&px, bg, 20..110, 6..44);
    let (_live_energy, live_peak, live_xy) = region_energy(&px, bg, 130..220, 6..44);

    assert!(
        tail_peak > 15,
        "decayed phosphor tail must still be visibly rendered, got tail_peak={tail_peak}"
    );
    assert!(
        live_peak > tail_peak + 40,
        "live signal core peak ({live_peak} at {live_xy:?}) must be strictly brighter than decayed tail ({tail_peak} at {tail_xy:?})"
    );

    let luma_diff = |x: u32, y: u32| -> i32 {
        let p = px.pixel(x, y);
        (p[0].abs_diff(bg[0]) as i32)
            + (p[1].abs_diff(bg[1]) as i32)
            + (p[2].abs_diff(bg[2]) as i32)
    };
    let live_drop = luma_diff(live_xy.0, live_xy.1)
        - luma_diff(live_xy.0, (live_xy.1 + 3).min(px.height() - 1));
    let tail_drop = luma_diff(tail_xy.0, tail_xy.1)
        - luma_diff(tail_xy.0, (tail_xy.1 + 3).min(px.height() - 1));
    assert!(
        live_drop > tail_drop,
        "live core edge gradient ({live_drop}) must be sharper than decayed tail ({tail_drop})"
    );
}

#[test]
fn motion_policy_off_on_active_live_signal_and_reduced_policy() {
    let t = Tokens::studio();
    let accent = t.tone(Tone::Accent);
    let view = View::new(160.0, 160.0, 160);
    let left_pulse = build_pulse_trace(&view, 0.25, 0.85);
    let right_pulse = build_pulse_trace(&view, 0.75, 0.85);
    let silence = build_silent_trace(&view);

    // MotionPolicy::Off on an ACTIVE non-silent live signal: zero ghost trail from `left_pulse`,
    // bit-identical to single-trace `right_pulse` baseline, and zero wakeups.
    let mut off = PhosphorPersistence::new(
        PhosphorConfig::new()
            .core_boost(0.45)
            .motion(MotionPolicy::Off),
    );
    off.push(&left_pulse, 0.0);
    off.push(&right_pulse, 0.05);
    assert!(off.is_settled());
    assert_eq!(off.active_trails(), 0);
    assert_eq!(off.max_trail_weight(), 0.0);

    let mut bench = Bench::new((200.0, 100.0));
    bench.ui.set_motion_policy(MotionPolicy::Off);
    bench.frame(Input::default(), &mut |ui| {
        stack([
            SignalScope::new("phosphor-off-active", view, Look::PHOSPHOR)
                .with_phosphor(ui, &off, Line::new(&right_pulse, accent).width(1.6))
                .el(),
        ])
        .fill(t.tone(Tone::Well))
        .w(Len::Fill)
        .h(Len::Fill)
    });
    assert!(!bench.ui.is_animating());
    let px = bench.render(1.0);

    let mut clean_bench = Bench::new((200.0, 100.0));
    clean_bench.frame(Input::default(), &mut |_| {
        stack([
            SignalScope::new("phosphor-off-active-baseline", view, Look::PHOSPHOR)
                .core_boost(off.config().core_boost)
                .line(Line::new(&right_pulse, accent).width(1.6))
                .el(),
        ])
        .fill(t.tone(Tone::Well))
        .w(Len::Fill)
        .h(Len::Fill)
    });
    let px_clean = clean_bench.render(1.0);
    for y in 0..px.height() {
        for x in 0..px.width() {
            assert_eq!(
                px.pixel(x, y),
                px_clean.pixel(x, y),
                "MotionPolicy::Off on active signal must match single-trace baseline bit-for-bit at ({x}, {y})"
            );
        }
    }

    // MotionPolicy::Reduced -> shorter persistence window settles strictly faster than Full.
    let mut full = PhosphorPersistence::new(
        PhosphorConfig::new()
            .decay_secs(0.40)
            .motion(MotionPolicy::Full),
    );
    let mut reduced = PhosphorPersistence::new(
        PhosphorConfig::new()
            .decay_secs(0.40)
            .motion(MotionPolicy::Reduced),
    );
    full.push(&left_pulse, 0.0);
    reduced.push(&left_pulse, 0.0);

    full.push(&silence, 0.20);
    reduced.push(&silence, 0.20);
    assert!(!full.is_settled());
    assert!(reduced.is_settled());
}

#[test]
fn zero_or_non_finite_intensity_suppresses_capture_clears_slots_and_stays_settled() {
    let t = Tokens::studio();
    let accent = t.tone(Tone::Accent);
    let view = View::new(160.0, 160.0, 160);
    let impulse = build_pulse_trace(&view, 0.5, 0.85);

    for bad_intensity in [0.0_f32, -0.5, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut persistence =
            PhosphorPersistence::new(PhosphorConfig::new().intensity(bad_intensity));
        persistence.push(&impulse, 0.0);
        assert!(
            persistence.is_settled(),
            "intensity={bad_intensity:?} must report is_settled() == true"
        );
        assert_eq!(persistence.active_trails(), 0);
        assert_eq!(persistence.max_trail_weight(), 0.0);

        let mut bench = Bench::new((160.0, 80.0));
        bench.frame(Input::default(), &mut |ui| {
            stack([
                SignalScope::new("phosphor-zero-intensity", view, Look::PHOSPHOR)
                    .with_phosphor(ui, &persistence, Line::new(&impulse, accent))
                    .el(),
            ])
            .fill(t.tone(Tone::Well))
            .w(Len::Fill)
            .h(Len::Fill)
        });
        assert!(
            !bench.ui.is_animating(),
            "intensity={bad_intensity:?} must request 0 frames"
        );
    }

    // Transitioning an already-active persistence ring to intensity == 0.0 clears slots immediately.
    let mut active = PhosphorPersistence::new(PhosphorConfig::new().intensity(0.8));
    active.push(&impulse, 0.0);
    assert!(!active.is_settled());
    assert_eq!(active.active_trails(), 1);
    active.set_config(PhosphorConfig::new().intensity(0.0));
    assert!(active.is_settled());
    assert_eq!(active.active_trails(), 0);
    assert_eq!(active.max_trail_weight(), 0.0);
}

#[test]
fn malformed_mismatched_and_non_finite_traces_are_handled_safely() {
    let t = Tokens::studio();
    let accent = t.tone(Tone::Accent);
    let view = View::new(128.0, 128.0, 128);
    let n = view.len();

    // 1. Mismatched `hi` lane length must never enter persistence or panic `SignalScope`.
    let mut mismatched = Trace::default();
    mismatched.lo = vec![0.5; n];
    mismatched.hi = vec![0.5; n - 3];
    mismatched.rms = vec![0.5; n];

    let mut persistence = PhosphorPersistence::new(PhosphorConfig::new());
    persistence.push(&mismatched, 0.0);
    assert!(
        persistence.is_settled(),
        "mismatched hi-lane trace must not be captured into persistence"
    );
    let mut bench = Bench::new((160.0, 80.0));
    bench.frame(Input::default(), &mut |_| {
        SignalScope::new("mismatched-trace", view, Look::PHOSPHOR)
            .line(Line::new(&mismatched, accent))
            .el()
    });
    let _ = bench.render(1.0);

    // 1b. RMS-only mismatched length (`lo.len() == hi.len() != rms.len()`) must also be rejected
    // safely by both `PhosphorPersistence` and `SignalScope::el()`.
    let mut rms_mismatch = Trace::default();
    rms_mismatch.lo = vec![-0.4; n];
    rms_mismatch.hi = vec![0.6; n];
    rms_mismatch.rms = vec![0.5; n - 2];

    persistence.push(&rms_mismatch, 0.0);
    assert!(
        persistence.is_settled(),
        "RMS-only mismatched trace must not be captured into persistence"
    );
    assert_eq!(persistence.active_trails(), 0);
    let mut rms_bench = Bench::new((160.0, 80.0));
    rms_bench.frame(Input::default(), &mut |_| {
        SignalScope::new("mismatched-rms-trace", view, Look::PHOSPHOR)
            .line(Line::new(&rms_mismatch, accent))
            .el()
    });
    let _ = rms_bench.render(1.0);

    // 2. Mixed valid + NaN/Inf samples across `lo`, `hi`, `rms` preserve valid signal and map
    // invalid columns to gaps without panicking or leaking NaN/Inf.
    let mut mixed = build_pulse_trace(&view, 0.5, 0.8);
    mixed.lo[5] = f32::NAN;
    mixed.hi[10] = f32::INFINITY;
    mixed.lo[15] = f32::NEG_INFINITY;
    mixed.rms[20] = f32::NAN;
    mixed.rms[25] = f32::INFINITY;

    persistence.push(&mixed, 0.0);
    assert!(
        !persistence.is_settled(),
        "mixed trace with valid pulse must still be captured cleanly after sanitization"
    );
    let silence = build_silent_trace(&view);
    persistence.push(&silence, 0.06);

    let mut mixed_bench = Bench::new((160.0, 80.0));
    mixed_bench.frame(Input::default(), &mut |ui| {
        stack([SignalScope::new("mixed-nan-trace", view, Look::PHOSPHOR)
            .with_phosphor(ui, &persistence, Line::new(&mixed, accent).width(1.6))
            .el()])
        .fill(t.tone(Tone::Well))
        .w(Len::Fill)
        .h(Len::Fill)
    });
    let px = mixed_bench.render(1.0);
    let bg = px.pixel(2, 2);
    let (_, peak, _) = region_energy(&px, bg, 40..120, 4..36);
    assert!(
        peak > 30,
        "valid samples in mixed NaN/Inf trace must still render cleanly, peak={peak}"
    );
}

#[test]
fn phosphor_lines_clears_before_after_state_and_core_boost_zero_is_bit_identical() {
    let t = Tokens::studio();
    let accent = t.tone(Tone::Accent);
    let view = View::new(160.0, 160.0, 160);
    let a = build_pulse_trace(&view, 0.3, 0.8);
    let b = build_pulse_trace(&view, 0.7, 0.8);

    let mut persistence = PhosphorPersistence::new(PhosphorConfig::new());
    persistence.push(&a, 0.0);
    persistence.push(&b, 0.08);

    // 1. Prior `before_after` comparison state must be cleared by `phosphor_lines`.
    let scope_after_ba = SignalScope::new("ba-then-phosphor", view, Look::PHOSPHOR)
        .before_after(&t, &a, &b)
        .phosphor_lines(&persistence, Line::new(&b, accent).width(1.6));
    assert!(
        scope_after_ba.change.is_none(),
        "phosphor_lines must clear incompatible before_after comparison state"
    );
    let scope_clean = SignalScope::new("ba-then-phosphor", view, Look::PHOSPHOR)
        .phosphor_lines(&persistence, Line::new(&b, accent).width(1.6));

    let mut b1 = Bench::new((180.0, 90.0));
    b1.frame(Input::default(), &mut |_| {
        stack([scope_after_ba.el()])
            .fill(t.tone(Tone::Well))
            .w(Len::Fill)
            .h(Len::Fill)
    });
    let mut b2 = Bench::new((180.0, 90.0));
    b2.frame(Input::default(), &mut |_| {
        stack([scope_clean.el()])
            .fill(t.tone(Tone::Well))
            .w(Len::Fill)
            .h(Len::Fill)
    });
    let (p1, p2) = (b1.render(1.0), b2.render(1.0));
    for y in 0..p1.height() {
        for x in 0..p1.width() {
            assert_eq!(
                p1.pixel(x, y),
                p2.pixel(x, y),
                "before_after + phosphor_lines must match clean phosphor_lines bit-for-bit at ({x}, {y})"
            );
        }
    }

    // 2. Explicit `core_boost(0.0)` must be bit-identical to default `SignalScope` (no hot core).
    let mut c1 = Bench::new((180.0, 90.0));
    c1.frame(Input::default(), &mut |_| {
        stack(
            [SignalScope::new("core-boost-default", view, Look::PHOSPHOR)
                .line(Line::new(&b, accent).width(1.6))
                .el()],
        )
        .fill(t.tone(Tone::Well))
        .w(Len::Fill)
        .h(Len::Fill)
    });
    let mut c2 = Bench::new((180.0, 90.0));
    c2.frame(Input::default(), &mut |_| {
        stack([SignalScope::new("core-boost-zero", view, Look::PHOSPHOR)
            .core_boost(0.0)
            .line(Line::new(&b, accent).width(1.6))
            .el()])
        .fill(t.tone(Tone::Well))
        .w(Len::Fill)
        .h(Len::Fill)
    });
    let (cp1, cp2) = (c1.render(1.0), c2.render(1.0));
    for y in 0..cp1.height() {
        for x in 0..cp1.width() {
            assert_eq!(
                cp1.pixel(x, y),
                cp2.pixel(x, y),
                "core_boost(0.0) must be bit-identical to default SignalScope at ({x}, {y})"
            );
        }
    }
}

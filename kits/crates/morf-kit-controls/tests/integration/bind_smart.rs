//! Tests for smart `Bound<'_, P>` (`morf_kit::bind`) metadata, bipolar detection, semantic
//! snapping/detents, formatting, `widest_text`, and automatic `ValueControl` integration.

use std::sync::Arc;

use moose::prelude::*;
use moose_morf::{Params as BoundParams, TypedBridge};
use morf::prelude::{El, ElKind, Mods, Ui, col};
use morf_kit::snap::{SnapGrid, SnapMode};
use morf_kit::testing::Host;
use morf_kit::{Bind, Tokens, Value};
use morf_kit_controls::{bar_slider, info_strip};

#[derive(Params)]
struct SmartTestParams {
    #[param(
        name = "Gain",
        range = "linear(-24, 24)",
        default = 0.0,
        unit = "dB",
        desc = "Output trim in decibels"
    )]
    gain: FloatParam,

    #[param(
        name = "Cutoff",
        range = "log(20, 20000)",
        default = 1000.0,
        unit = "Hz",
        desc = "Filter cutoff frequency",
        snap = "cutoff",
        detents = [1000.0]
    )]
    cutoff: FloatParam,

    #[param(name = "Freq", range = "log(20, 20000)", default = 440.0, unit = "Hz")]
    freq: FloatParam,

    #[param(
        name = "Attack",
        range = "linear(1, 2000)",
        default = 20.0,
        unit = "ms"
    )]
    attack: FloatParam,

    #[param(name = "Mix", range = "linear(0, 100)", default = 50.0, unit = "%")]
    mix: FloatParam,

    #[param(name = "Pitch", range = "linear(-12, 12)", default = 0.0, unit = "st")]
    pitch: FloatParam,

    #[param(
        name = "Balance",
        range = "linear(-1, 1)",
        default = 0.0,
        desc = "Bipolar unitless balance"
    )]
    balance: FloatParam,

    #[param(name = "Free", range = "linear(-1, 1)", default = 0.0, snap = "none")]
    free: FloatParam,

    #[param(
        name = "CustomDetent",
        range = "linear(-12, 12)",
        default = 0.0,
        unit = "dB",
        detents = [-6.0, 0.0, 6.0]
    )]
    custom_detent: FloatParam,

    #[param(
        name = "AsymGain",
        range = "linear(-60, 12)",
        default = 0.0,
        unit = "dB"
    )]
    asym_gain: FloatParam,

    #[param(name = "SkewedSigned", range = "skewed(-1, 1, 2.0)", default = 0.0)]
    skewed_signed: FloatParam,

    #[param(name = "Bypass", default = false)]
    bypass: BoolParam,

    #[param(name = "Polarity", default = false)]
    polarity: BoolParam,

    #[param(name = "Mono", default = false)]
    mono: BoolParam,
}

type P = SmartTestParamsParamId;

fn make_params() -> BoundParams<P> {
    let store: Arc<dyn moose_params::Params> = SmartTestParams::new_arc();
    BoundParams::new(store, TypedBridge::new(0), None)
}

fn collect_texts(el: &El, out: &mut Vec<String>) {
    if let ElKind::Text(ref s) = el.kind {
        out.push(s.to_string());
    }
    for c in &el.children {
        collect_texts(c, out);
    }
}

#[test]
fn bound_exposes_bipolar_description_format_at_and_widest_text() {
    let p = make_params();

    // Bipolar vs unipolar detection.
    assert!(p.bind(P::Gain).bipolar());
    assert!(p.bind(P::Balance).bipolar());
    assert!(p.bind(P::Pitch).bipolar());
    assert!(!p.bind(P::Mix).bipolar());
    assert!(!p.bind(P::Cutoff).bipolar());
    assert!(!p.bind(P::Bypass).bipolar());

    // Description forwarding.
    assert_eq!(
        p.bind(P::Gain).description().as_ref(),
        "Output trim in decibels"
    );
    assert_eq!(
        p.bind(P::Cutoff).description().as_ref(),
        "Filter cutoff frequency"
    );
    assert_eq!(p.bind(P::Mix).description().as_ref(), "");

    // format_at does not mutate underlying param.
    let before = p.norm(P::Gain);
    let lo_text = p.bind(P::Gain).format_at(0.0).expect("format_at low");
    let mid_text = p.bind(P::Gain).format_at(0.5).expect("format_at mid");
    let hi_text = p.bind(P::Gain).format_at(1.0).expect("format_at high");
    assert_ne!(lo_text, hi_text);
    assert!(lo_text.contains("24"), "got {lo_text}");
    assert!(mid_text.contains('0'), "got {mid_text}");
    assert!((p.norm(P::Gain) - before).abs() < 1e-12);

    // widest_text selects the longest formatted sample.
    let widest = p
        .bind(P::Gain)
        .widest_text()
        .expect("widest_text should return non-empty sample");
    assert!(
        widest.chars().count() >= mid_text.chars().count()
            && widest.chars().count() >= lo_text.chars().count(),
        "widest={widest:?} vs lo={lo_text:?} mid={mid_text:?} hi={hi_text:?}"
    );
}

#[test]
fn bound_resolves_semantic_snap_grids_detents_and_ticks() {
    let p = make_params();
    let ctrl = Mods {
        ctrl: !cfg!(target_os = "macos"),
        meta: cfg!(target_os = "macos"),
        ..Mods::default()
    };
    let alt = Mods {
        alt: true,
        ..Mods::default()
    };
    let none = Mods::default();

    // dB: Db3 grid + resting 0 dB center detent (borrowed zero-alloc &[0.5]).
    {
        let grid_n = {
            let b = p.bind(P::Gain);
            let spec = b.snap_spec().expect("dB snap spec");
            assert_eq!(spec.grid, SnapGrid::Db3);
            let detents = b.detents().expect("0 dB detent");
            assert_eq!(detents.as_ref(), &[0.5_f32]);
            assert!(
                matches!(detents, std::borrow::Cow::Borrowed(_)),
                "symmetric bipolar center detent should borrow static slice with zero alloc"
            );
            // Resting drag near 0.5 captures to 0.5 (Detent); Alt bypasses to Free (None).
            let (landed, mode) = b.snapped_detail(0.515, none).expect("captures 0 dB detent");
            assert_eq!(mode, SnapMode::Detent);
            assert!((landed - 0.5).abs() < 1e-9);
            assert_eq!(b.snapped_detail(0.515, alt), None);
            // Ctrl snaps to 3 dB increments.
            let (grid_n, grid_mode) = b.snapped_detail(0.6, ctrl).expect("grid snap");
            assert_eq!(grid_mode, SnapMode::Grid);
            let ticks = b.snap_ticks().expect("dB snap ticks");
            assert!(ticks.len() >= 10, "expected Db3 ticks, got {ticks:?}");
            grid_n
        };
        let plain = p.info(P::Gain).unwrap().range.denormalize(grid_n);
        assert!(
            (plain % 3.0).abs() < 1e-6,
            "expected 3 dB grid, got {plain}"
        );
    }

    // Hz (Auto -> Decades125) and Cutoff (CutoffThirdOctave + 1 kHz detent).
    assert_eq!(
        p.bind(P::Freq).snap_spec().unwrap().grid,
        SnapGrid::Decades125
    );
    assert!(p.bind(P::Freq).detents().is_none());
    {
        let detent_norm = {
            let b = p.bind(P::Cutoff);
            let spec = b.snap_spec().unwrap();
            assert_eq!(spec.grid, SnapGrid::CutoffThirdOctave);
            let detents = b.detents().expect("1 kHz detent");
            assert_eq!(detents.len(), 1);
            f64::from(detents[0])
        };
        let plain = p.info(P::Cutoff).unwrap().range.denormalize(detent_norm);
        assert!(
            (plain - 1000.0).abs() < 1.0,
            "expected ~1000 Hz detent, got {plain}"
        );
    }

    // ms, %, st, and bipolar unitless [-1, 1].
    assert_eq!(
        p.bind(P::Attack).snap_spec().unwrap().grid,
        SnapGrid::Decades125
    );
    assert_eq!(p.bind(P::Mix).snap_spec().unwrap().grid, SnapGrid::Percent5);
    assert_eq!(
        p.bind(P::Pitch).snap_spec().unwrap().grid,
        SnapGrid::Semitones
    );
    assert_eq!(p.bind(P::Pitch).detents().as_deref(), Some(&[0.5_f32][..]));
    {
        let b = p.bind(P::Balance);
        let spec = b.snap_spec().unwrap();
        assert_eq!(spec.grid, SnapGrid::LinearDivisions(20));
        assert_eq!(b.detents().as_deref(), Some(&[0.5_f32][..]));
    }

    // ParamSnap::None -> no snap, no detents, no ticks.
    {
        let b = p.bind(P::Free);
        assert!(b.snap_spec().is_none());
        assert!(b.detents().is_none());
        assert!(b.snap_ticks().is_none());
        assert_eq!(b.snapped(0.51, none), None);
        assert_eq!(b.snapped(0.51, ctrl), None);
    }

    // Custom detents merged with default 0 dB detent cleanly without duplicates.
    {
        let b = p.bind(P::CustomDetent);
        let detents = b.detents().expect("custom detents");
        assert_eq!(detents.as_ref(), &[0.25_f32, 0.5, 0.75]);
    }

    // Discrete bool param skips snapping.
    assert!(p.bind(P::Bypass).snap_spec().is_none());
    assert!(p.bind(P::Bypass).detents().is_none());
    assert!(p.bind(P::Bypass).snap_ticks().is_none());

    // Asymmetric signed gain (-60..=+12 dB): NOT bipolar (0 dB sits at 5/6, not 0.5!),
    // yet still receives its 0 dB resting detent at norm = 5/6 as a zero-alloc borrowed slice!
    assert!(!p.bind(P::AsymGain).bipolar());
    {
        let b = p.bind(P::AsymGain);
        let detents = b.detents().expect("0 dB detent on asymmetric range");
        assert!(
            matches!(detents, std::borrow::Cow::Borrowed(_)),
            "cached detents must borrow slice with zero alloc"
        );
        let expected = 60.0_f32 / 72.0_f32;
        assert_eq!(detents.len(), 1);
        assert!(
            (detents[0] - expected).abs() < 1e-5,
            "expected 0 dB detent at {expected}, got {:?}",
            detents
        );
        let (landed, mode) = b
            .snapped_detail(f64::from(expected) + 0.01, none)
            .expect("captures 0 dB detent");
        assert_eq!(mode, SnapMode::Detent);
        assert!((landed - f64::from(expected)).abs() < 1e-5);
    }

    // Skewed signed range (-1..=1, factor 2.0): 0.0 is NOT at 0.5 -> bipolar() == false!
    assert!(!p.bind(P::SkewedSigned).bipolar());
    assert!(
        p.bind(P::SkewedSigned).detents().is_some(),
        "skewed signed range still keeps its 0.0 resting detent"
    );

    // Multi-detent param also returns zero-alloc Cow::Borrowed after first touch.
    assert!(matches!(
        p.bind(P::CustomDetent).detents(),
        Some(std::borrow::Cow::Borrowed(_))
    ));
}

#[test]
fn bound_param_in_value_control_auto_populates_info_strip_and_auto_reserves() {
    use std::cell::RefCell;

    let t = Tokens::studio();
    let params = make_params();
    let strip_texts = RefCell::new(Vec::new());

    let mut build = |ui: &mut Ui| {
        let ctl = bar_slider(params.bind(P::Gain))
            .spread()
            .auto_reserve()
            .el(ui, &t);
        let strip = info_strip(ui, &t, "Idle");
        let mut texts = strip_texts.borrow_mut();
        texts.clear();
        collect_texts(&strip, &mut texts);
        col([ctl, strip]).gap(8.0).pad(12.0).w(480.0).h(120.0)
    };

    let mut h = Host::new(&mut build);
    assert_eq!(*strip_texts.borrow(), vec!["Idle".to_owned()]);

    // Hovering Gain auto-populates info_strip with param name, formatted value, and ParamHints description!
    let c = h.centre("Gain");
    h.go(c, &mut build);
    let texts = strip_texts.borrow();
    assert!(texts.iter().any(|s| s == "Gain"), "{texts:?}");
    assert!(
        texts.iter().any(|s| s == "Output trim in decibels"),
        "{texts:?}"
    );
}

#[test]
fn bound_param_shift_fine_drag_bypasses_detent_smoothly() {
    use moose_core::local_params::LocalParams;
    use moose_morf::Param as _;
    use morf::prelude::{Button, Buttons, Mods, PointerInput, Vec2};
    use morf::raw::Focus as _;
    use morf_kit::behavior::{Cx, DragValue};

    let local = LocalParams::new(SmartTestParams::new_arc());
    let params = BoundParams::local(&local, || {});
    // Gain is -24..=24 dB with a resting 0 dB detent at norm = 0.50.
    let shift = Mods {
        shift: true,
        ..Mods::default()
    };
    assert_eq!(
        params.bind(P::Gain).snapped_detail(0.505, shift),
        None,
        "Shift must bypass resting detent on Bound params"
    );

    // Command+Shift stays CoarseSnap (matches DragMode::from_mods) so ticks & snap stay in sync.
    let ctrl_shift = Mods {
        ctrl: !cfg!(target_os = "macos"),
        meta: cfg!(target_os = "macos"),
        shift: true,
        ..Mods::default()
    };
    assert_eq!(
        params
            .bind(P::Gain)
            .snapped_detail(0.6, ctrl_shift)
            .map(|(_, m)| m),
        Some(SnapMode::Grid),
        "Ctrl+Shift must still coarse-snap instead of bypassing"
    );

    // Real Shift fine-drag right across 0.50 moves smoothly with zero stall and zero jump.
    params.update(P::Gain, 0.49);
    assert!((params.norm(P::Gain) - 0.49).abs() < 1e-9);
    let gain_id = P::Gain.id();
    let latest_norm = std::cell::Cell::new(0.49_f64);
    let mut b = morf_kit::testing::Bench::new((200.0, 200.0));
    let mut build = |ui: &mut Ui| {
        let mut bound = params.bind(P::Gain);
        let _ = Cx::new(ui).drag(&mut bound, &DragValue::vertical().throw(160.0));
        latest_norm.set(params.norm(P::Gain));
        col([morf::prelude::block(40.0, 100.0)
            .id(gain_id.as_str())
            .focusable()])
        .pad(20.0)
    };
    b.frame(Default::default(), &mut build);
    let r = b.rect(&gain_id);
    let p = Vec2::new(r.x + r.w * 0.5, r.y + r.h * 0.5);
    let send = |b: &mut morf_kit::testing::Bench,
                pos: Vec2,
                down: bool,
                pressed: Option<Button>,
                released: Option<Button>,
                build: &mut dyn FnMut(&mut Ui) -> morf::prelude::El| {
        b.frame(
            PointerInput {
                pos: Some(pos),
                down: Buttons {
                    primary: down,
                    ..Buttons::default()
                },
                pressed,
                released,
                mods: shift,
            }
            .into(),
            build,
        );
    };

    send(&mut b, p, false, None, None, &mut build);
    send(&mut b, p, true, Some(Button::Primary), None, &mut build);
    let mut prev = 0.49_f64;
    let expected_step = f64::from(morf::prelude::FINE_DRAG) / 160.0;
    for step in 1..=40 {
        let pos = Vec2::new(p.x, p.y - step as f32);
        send(&mut b, pos, true, None, None, &mut build);
        let cur = latest_norm.get();
        let delta = cur - prev;
        assert!(
            delta > 0.0 && (delta - expected_step).abs() < 1e-4,
            "step {step}: Bound Shift fine-drag stalled/jumped (delta={delta}, expected={expected_step}, cur={cur})"
        );
        prev = cur;
    }
    assert!(prev > 0.51, "must cross past 0.50 detent, got {prev}");
    send(
        &mut b,
        Vec2::new(p.x, p.y - 40.0),
        false,
        None,
        Some(Button::Primary),
        &mut build,
    );
}

#[test]
fn multiple_simultaneous_bound_handles_work_in_meter_box_without_refcell() {
    use moose_core::local_params::LocalParams;
    use moose_morf::Param as _;
    use morf_kit_controls::{MeterChannels, meter_box};
    use morf_kit_data::Ballistics;

    let t = Tokens::studio();
    let local = LocalParams::new(SmartTestParams::new_arc());
    // Notice `params` is NOT `mut` and NOT wrapped in `RefCell`.
    let params = BoundParams::local(&local, || {});

    let mut build = |ui: &mut Ui| {
        let mut gain = params.bind(P::Gain);
        let mut polarity = params.bind(P::Polarity);
        let mut mono = params.bind(P::Mono);
        let out = meter_box(MeterChannels::Stereo([Ballistics::new(-60.0); 2]))
            .gain(&mut gain)
            .polarity(&mut polarity)
            .mono(&mut mono)
            .show(ui, &t);
        col([out.el]).pad(12.0).w(240.0).h(260.0)
    };

    let mut h = Host::new(&mut build);
    assert!(!params.on(P::Polarity));
    assert!(!params.on(P::Mono));

    let pol_pos = h.centre(&P::Polarity.id());
    h.click(pol_pos, &mut build);
    assert!(
        params.on(P::Polarity),
        "clicking Polarity toggle flips param"
    );
    assert!(!params.on(P::Mono));

    let mono_pos = h.centre(&P::Mono.id());
    h.click(mono_pos, &mut build);
    assert!(params.on(P::Mono), "clicking Mono toggle flips param");
}

#[test]
fn bool_value_drives_toggle_directly_on_local_bool() {
    use morf_kit::BoolValue;
    use morf_kit_controls::toggle;

    let t = Tokens::studio();
    let mut enabled = false;
    let mut last_changed = false;

    let build = |ui: &mut Ui, enabled: &mut bool, last_changed: &mut bool| {
        let mut v = BoolValue::new("local.enabled", enabled)
            .label("Local Toggle")
            .default(false);
        let el = toggle(ui, &t, &mut v).label("Local Toggle").el();
        *last_changed = v.changed();
        col([el]).pad(12.0).w(200.0).h(80.0)
    };

    let mut h = Host::new(&mut |ui| build(ui, &mut enabled, &mut last_changed));
    assert!(!enabled);
    assert!(!last_changed);

    let pos = h.centre("local.enabled");
    h.click(pos, &mut |ui| build(ui, &mut enabled, &mut last_changed));
    assert!(enabled, "clicking toggle flips local bool via BoolValue");
    assert!(last_changed);

    h.click(pos, &mut |ui| build(ui, &mut enabled, &mut last_changed));
    assert!(!enabled, "second click toggles local bool back off");
    assert!(last_changed);
}

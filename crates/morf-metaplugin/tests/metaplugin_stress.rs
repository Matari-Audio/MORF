//! Comprehensive integration & stress suite for `morf-metaplugin`.
//!
//! Covers:
//! 1. Multi-instance isolation (2 concurrent `MorfEditor` instances, independent pixels, zero crosstalk).
//! 2. Full lifecycle stress (open -> render -> resize -> DPI scale `1.0..=2.0` -> pointer drag,
//!    wheel scroll, keyboard & IME composition/cancel -> active-drag close -> reopen -> destroy).
//! 3. Audio + GUI concurrency across block sizes `1, 13, 64, 128, 256, 512` and sample rates
//!    `22050..=192000` with NaN/Inf/subnormal inputs & MIDI events (`rt-paranoid` clean).
//! 4. State save/restore roundtrip + factory preset recall + parameter automation consistency.
//! 5. `Editor::screenshot()` pixel oracle (non-empty, non-flat RGBA; tab/param changes alter pixels).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use moose::prelude::*;
use moose_core::events::{Event, EventBody, EventList, TransportInfo};
use moose_morf::{MorfEditor, NativeButton, NativeEvent, NativeKey, NativeMods, ParentWindow};
use moose_params::Params as MooseParams;
use morf_os::native_window::NativeImeEvent;

use morf_metaplugin::{
    DEFAULT_EDITOR_SIZE, FACTORY_PRESETS, Metaplugin, MetapluginParams,
    MetapluginParamsParamId as P, MetapluginProcessor, MetapluginView, PluginShell,
    apply_preset_direct,
};

fn frame_has_non_uniform_pixels(rgba: &[u8]) -> bool {
    if rgba.len() < 8 {
        return false;
    }
    let first = &rgba[0..4];
    let mut non_zero_alpha = false;
    let mut distinct = false;
    for px in rgba.as_chunks::<4>().0 {
        if px[3] > 0 {
            non_zero_alpha = true;
        }
        if px.as_slice() != first {
            distinct = true;
            if non_zero_alpha {
                return true;
            }
        }
    }
    non_zero_alpha && distinct
}

fn pixel_diff_count(a: &[u8], b: &[u8]) -> usize {
    assert_eq!(a.len(), b.len(), "frame sizes must match for pixel diff");
    a.as_chunks::<4>()
        .0
        .iter()
        .zip(b.as_chunks::<4>().0.iter())
        .filter(|(pa, pb)| pa != pb)
        .count()
}

fn center_of(ed: &MorfEditor<MetapluginView>, id: &str) -> (f32, f32) {
    let rect = ed
        .driver()
        .ui()
        .rect(id)
        .unwrap_or_else(|| panic!("expected element rect for `{id}`"));
    (rect.x + rect.w * 0.5, rect.y + rect.h * 0.5)
}

#[test]
fn multi_instance_isolation_renders_independently_with_zero_crosstalk() {
    let params_a = Arc::new(MetapluginParams::new());
    let params_b = Arc::new(MetapluginParams::new());

    apply_preset_direct(&params_a, 0);
    params_a.set_active_tab_index(0);
    params_a.set_note_text("Instance A — Main Tab");

    apply_preset_direct(&params_b, 2);
    params_b.set_normalized(P::Bypass.into(), 1.0);
    params_b.set_active_tab_index(1);
    params_b.set_note_text("Instance B — Strokes & Text Tab");

    let pa_clone = params_a.clone();
    let pb_clone = params_b.clone();

    let handle_a = thread::spawn(move || {
        let mut ed = MorfEditor::open(
            ParentWindow::Headless,
            DEFAULT_EDITOR_SIZE.0,
            DEFAULT_EDITOR_SIZE.1,
            1.0,
            "Metaplugin A",
            MetapluginView::headless(pa_clone),
        )
        .expect("open instance A");
        assert!(ed.tick(1.0 / 60.0).expect("tick A"));
        let px = ed.pixmap().data().to_vec();
        let dims = (ed.pixmap().width(), ed.pixmap().height());
        ed.close();
        (px, dims)
    });

    let handle_b = thread::spawn(move || {
        let mut ed = MorfEditor::open(
            ParentWindow::Headless,
            DEFAULT_EDITOR_SIZE.0,
            DEFAULT_EDITOR_SIZE.1,
            1.0,
            "Metaplugin B",
            MetapluginView::headless(pb_clone),
        )
        .expect("open instance B");
        assert!(ed.tick(1.0 / 60.0).expect("tick B"));
        let px = ed.pixmap().data().to_vec();
        let dims = (ed.pixmap().width(), ed.pixmap().height());
        ed.close();
        (px, dims)
    });

    let (px_a, dims_a) = handle_a.join().expect("join A");
    let (px_b, dims_b) = handle_b.join().expect("join B");

    assert_eq!(dims_a, DEFAULT_EDITOR_SIZE);
    assert_eq!(dims_b, DEFAULT_EDITOR_SIZE);
    assert!(
        frame_has_non_uniform_pixels(&px_a),
        "instance A frame must be non-empty and non-uniform"
    );
    assert!(
        frame_has_non_uniform_pixels(&px_b),
        "instance B frame must be non-empty and non-uniform"
    );
    assert!(
        pixel_diff_count(&px_a, &px_b) > 2_000,
        "distinct instances must produce visibly distinct pixels"
    );

    // Zero cross-talk in shared state.
    assert_eq!(params_a.active_tab_index(), 0);
    assert_eq!(params_b.active_tab_index(), 1);
    assert!(!params_a.bypass.value());
    assert!(params_b.bypass.value());
    assert_eq!(params_a.note_text_string(), "Instance A — Main Tab");
    assert_eq!(
        params_b.note_text_string(),
        "Instance B — Strokes & Text Tab"
    );
}

#[test]
fn lifecycle_resize_dpi_pointer_scroll_ime_and_active_drag_close_stress() {
    let shared = Arc::new(MetapluginParams::new());

    // First lifecycle: open -> render -> resize -> DPI scale -> drag/scroll/wheel/key/IME -> active-drag close.
    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        DEFAULT_EDITOR_SIZE.0,
        DEFAULT_EDITOR_SIZE.1,
        1.0,
        "Lifecycle Stress",
        MetapluginView::headless(shared.clone()),
    )
    .expect("open first lifecycle");

    let mut presented_frames = 0u32;
    if ed.tick(1.0 / 60.0).expect("initial tick") {
        presented_frames += 1;
    }
    assert!(presented_frames > 0, "initial open must present a frame");
    assert!(frame_has_non_uniform_pixels(ed.pixmap().data()));

    // Rapid resize (small, large, non-16-aligned/fractional-ratio dimensions).
    for (w, h) in [(560, 400), (913, 627), (1280, 840), (760, 520)] {
        ed.resize(w, h, 1.0);
        if ed.tick(1.0 / 60.0).expect("resize tick") {
            presented_frames += 1;
        }
        assert!(frame_has_non_uniform_pixels(ed.pixmap().data()));
    }

    // DPI scale transitions: 1.0 -> 1.25 -> 1.5 -> 2.0 -> 1.0.
    for scale in [1.0, 1.25, 1.5, 2.0, 1.0] {
        ed.resize(DEFAULT_EDITOR_SIZE.0, DEFAULT_EDITOR_SIZE.1, scale);
        if ed.tick(1.0 / 60.0).expect("scale tick") {
            presented_frames += 1;
        }
        let expected_w = (f64::from(DEFAULT_EDITOR_SIZE.0) * scale).round() as u32;
        let expected_h = (f64::from(DEFAULT_EDITOR_SIZE.1) * scale).round() as u32;
        assert_eq!(
            (ed.pixmap().width(), ed.pixmap().height()),
            (expected_w, expected_h),
            "physical framebuffer must track DPI scale {scale}"
        );
        assert!(frame_has_non_uniform_pixels(ed.pixmap().data()));
    }

    // Pointer drag on Gain knob.
    let gain_before = shared.gain_db.value();
    let (gx, gy) = center_of(&ed, "knob_gain");
    ed.window_mut()
        .push_event(NativeEvent::PointerMove(gx, gy, NativeMods::default()));
    ed.window_mut().push_event(NativeEvent::PointerDown(
        NativeButton::Primary,
        gx,
        gy,
        NativeMods::default(),
    ));
    let _ = ed.tick(1.0 / 60.0).expect("knob down");
    for step in 1..=6 {
        ed.window_mut().push_event(NativeEvent::PointerMove(
            gx,
            gy - step as f32 * 8.0,
            NativeMods::default(),
        ));
        let _ = ed.tick(1.0 / 60.0).expect("knob drag");
    }
    ed.window_mut().push_event(NativeEvent::PointerUp(
        NativeButton::Primary,
        gx,
        gy - 48.0,
        NativeMods::default(),
    ));
    let _ = ed.tick(1.0 / 60.0).expect("knob up");
    assert!(
        shared.gain_db.value() > gain_before + 1.0,
        "upward drag on knob_gain must raise gain_db ({gain_before} -> {})",
        shared.gain_db.value()
    );

    // Switch to Tab 1 (Strokes & Text) and wheel-scroll the scrollable panel.
    let (t1x, t1y) = center_of(&ed, "tab_1");
    ed.window_mut().push_event(NativeEvent::PointerDown(
        NativeButton::Primary,
        t1x,
        t1y,
        NativeMods::default(),
    ));
    ed.window_mut().push_event(NativeEvent::PointerUp(
        NativeButton::Primary,
        t1x,
        t1y,
        NativeMods::default(),
    ));
    let _ = ed.tick(1.0 / 60.0).expect("tab 1 click");
    let _ = ed.tick(1.0 / 60.0).expect("tab 1 layout");
    assert_eq!(shared.active_tab_index(), 1);

    let (sx, sy) = center_of(&ed, "status_scroll_panel");
    ed.window_mut()
        .push_event(NativeEvent::PointerMove(sx, sy, NativeMods::default()));
    for _ in 0..4 {
        ed.window_mut()
            .push_event(NativeEvent::Wheel(0.0, -3.0, NativeMods::default()));
        let _ = ed.tick(1.0 / 60.0).expect("wheel scroll");
    }
    assert!(
        ed.driver().ui().scroll_y("status_scroll_panel") > 0.0,
        "wheel events over status_scroll_panel must advance scroll_y"
    );

    // Focus note input + type + IME preedit -> clear -> commit -> Backspace.
    let (nx, ny) = center_of(&ed, "note_input");
    ed.window_mut().push_event(NativeEvent::PointerDown(
        NativeButton::Primary,
        nx,
        ny,
        NativeMods::default(),
    ));
    ed.window_mut().push_event(NativeEvent::PointerUp(
        NativeButton::Primary,
        nx,
        ny,
        NativeMods::default(),
    ));
    let _ = ed.tick(1.0 / 60.0).expect("focus note_input");

    ed.window_mut().push_event(NativeEvent::KeyDown {
        key: NativeKey::Char('!'),
        code: None,
        text: "!".to_string(),
        mods: NativeMods::default(),
        repeat: false,
    });
    let _ = ed.tick(1.0 / 60.0).expect("type char");
    assert!(shared.note_text_string().ends_with('!'));

    // IME composition preedit -> cancel (Clear) must NOT commit preedit text,
    // and pumping IME events must preserve current pointer hover/position state.
    assert!(
        ed.driver().ui().hovered("note_input"),
        "pointer must be hovering note_input prior to IME events"
    );
    let before_cancel = shared.note_text_string();
    ed.window_mut()
        .push_ime_event(NativeImeEvent::Preedit("テスト".to_string()));
    let _ = ed.tick(1.0 / 60.0).expect("ime preedit");
    assert_eq!(ed.driver().view().ime_preedit(), "テスト");
    assert!(
        ed.driver().ui().hovered("note_input"),
        "IME Preedit must not clobber pointer hover state"
    );
    ed.window_mut().push_ime_event(NativeImeEvent::Clear);
    let _ = ed.tick(1.0 / 60.0).expect("ime clear");
    assert!(ed.driver().view().ime_preedit().is_empty());
    assert!(
        ed.driver().ui().hovered("note_input"),
        "IME Clear must not clobber pointer hover state"
    );
    assert_eq!(shared.note_text_string(), before_cancel);

    // IME commit appends committed UTF-8 cleanly while keeping hover intact.
    ed.window_mut()
        .push_ime_event(NativeImeEvent::Preedit("音".to_string()));
    let _ = ed.tick(1.0 / 60.0).expect("ime preedit 2");
    assert_eq!(ed.driver().view().ime_preedit(), "音");
    ed.window_mut()
        .push_ime_event(NativeImeEvent::Commit("音響".to_string()));
    let _ = ed.tick(1.0 / 60.0).expect("ime commit");
    assert!(ed.driver().view().ime_preedit().is_empty());
    assert!(
        ed.driver().ui().hovered("note_input"),
        "IME Commit must not clobber pointer hover state"
    );
    assert!(shared.note_text_string().ends_with("音響"));

    // Toggle overlay open and close.
    let (ox, oy) = center_of(&ed, "toggle_overlay");
    ed.window_mut().push_event(NativeEvent::PointerDown(
        NativeButton::Primary,
        ox,
        oy,
        NativeMods::default(),
    ));
    ed.window_mut().push_event(NativeEvent::PointerUp(
        NativeButton::Primary,
        ox,
        oy,
        NativeMods::default(),
    ));
    let _ = ed.tick(1.0 / 60.0).expect("overlay open");
    assert!(ed.driver().view().overlay_open());

    // Switch back to Tab 0 and start an active drag on knob_drive, then close MID-DRAG.
    let (t0x, t0y) = center_of(&ed, "tab_0");
    ed.window_mut().push_event(NativeEvent::PointerDown(
        NativeButton::Primary,
        t0x,
        t0y,
        NativeMods::default(),
    ));
    ed.window_mut().push_event(NativeEvent::PointerUp(
        NativeButton::Primary,
        t0x,
        t0y,
        NativeMods::default(),
    ));
    let _ = ed.tick(1.0 / 60.0).expect("tab 0");
    let _ = ed.tick(1.0 / 60.0).expect("tab 0 layout");
    let (dx, dy) = center_of(&ed, "knob_drive");
    ed.window_mut().push_event(NativeEvent::PointerDown(
        NativeButton::Primary,
        dx,
        dy,
        NativeMods::default(),
    ));
    ed.window_mut().push_event(NativeEvent::PointerMove(
        dx,
        dy - 18.0,
        NativeMods::default(),
    ));
    let _ = ed.tick(1.0 / 60.0).expect("active drag before close");
    // Close mid-drag (must tear down cleanly without panic or stuck gesture).
    ed.close();

    // Second lifecycle: reopen with the same shared params and verify clean render & teardown.
    let mut reopened = MorfEditor::open(
        ParentWindow::Headless,
        DEFAULT_EDITOR_SIZE.0,
        DEFAULT_EDITOR_SIZE.1,
        1.5,
        "Lifecycle Reopen",
        MetapluginView::headless(shared),
    )
    .expect("reopen second lifecycle");
    assert!(reopened.tick(1.0 / 60.0).expect("reopen tick"));
    assert!(frame_has_non_uniform_pixels(reopened.pixmap().data()));
    assert!(presented_frames >= 8);
    reopened.close();
}

#[test]
fn audio_and_gui_concurrency_across_block_sizes_sample_rates_and_hostile_inputs() {
    let shared = Arc::new(MetapluginParams::new());
    let stop = Arc::new(AtomicBool::new(false));

    let gui_shared = shared.clone();
    let gui_stop = stop.clone();
    let gui_thread = thread::spawn(move || {
        let mut ed = MorfEditor::open(
            ParentWindow::Headless,
            DEFAULT_EDITOR_SIZE.0,
            DEFAULT_EDITOR_SIZE.1,
            1.0,
            "Concurrent GUI",
            MetapluginView::headless(gui_shared.clone()),
        )
        .expect("open concurrent GUI");
        let mut frames = 0u32;
        while !gui_stop.load(Ordering::Relaxed) || frames < 6 {
            let tab = frames % 3;
            gui_shared.set_active_tab_index(tab);
            ed.driver_mut().view_mut().set_overlay_open(frames % 2 == 0);
            let _ = ed.tick(1.0 / 60.0).expect("concurrent gui tick");
            assert!(frame_has_non_uniform_pixels(ed.pixmap().data()));
            frames += 1;
            if frames >= 12 {
                break;
            }
        }
        ed.close();
        frames
    });

    // Exercise sample rates 22050..=192000 and block sizes 1, 13, 64, 128, 256, 512, 4096
    // with NaN, +/-Inf, and subnormal inputs + MIDI NoteOn/NoteOff events.
    let sample_rates = [22_050.0, 44_100.0, 48_000.0, 96_000.0, 192_000.0];
    let block_sizes = [1usize, 13, 64, 128, 256, 512, 4096];

    for &sr in &sample_rates {
        let mut proc = MetapluginProcessor::new(&shared, sr);
        for (idx, &bs) in block_sizes.iter().enumerate() {
            shared.set_normalized(P::GainDb.into(), (0.4 + idx as f64 * 0.08).clamp(0.0, 1.0));
            shared.set_normalized(P::Drive.into(), (idx as f64 * 0.15).clamp(0.0, 1.0));
            shared.set_normalized(P::CutoffHz.into(), (0.2 + idx as f64 * 0.1).clamp(0.0, 1.0));
            shared.set_normalized(P::Mode.into(), (idx % 4) as f64 / 3.0);

            let mut in_l = vec![0.0f32; bs];
            let mut in_r = vec![0.0f32; bs];
            for s in 0..bs {
                in_l[s] = match s % 6 {
                    0 => f32::NAN,
                    1 => f32::INFINITY,
                    2 => f32::NEG_INFINITY,
                    3 => 1.0e-40_f32, // subnormal
                    4 => -1.0e-41_f32,
                    _ => ((s as f32) * 0.17).sin() * 0.6,
                };
                in_r[s] = ((s as f32) * 0.23).cos() * 0.5;
            }
            let mut out_l = vec![0.0f32; bs];
            let mut out_r = vec![0.0f32; bs];

            let mut events = EventList::default();
            events.push(Event::new(
                0,
                EventBody::NoteOn {
                    group: 0,
                    channel: 0,
                    note: 60 + (idx as u8),
                    velocity: 100,
                },
            ));
            events.push(Event::new(
                (bs.saturating_sub(1)) as u32,
                EventBody::NoteOff {
                    group: 0,
                    channel: 0,
                    note: 60 + (idx as u8),
                    velocity: 0,
                },
            ));

            let transport = TransportInfo::default();
            let mut out_events = EventList::default();
            let mut ctx = ProcessContext::new(&transport, sr, bs, &mut out_events);
            let inputs: [&[f32]; 2] = [&in_l, &in_r];
            let mut outputs: [&mut [f32]; 2] = [&mut out_l, &mut out_r];
            let mut buf = AudioBuffer::from_slices_checked(&inputs, &mut outputs, bs);

            // Assert zero audio-thread allocations when `rt-paranoid` is active.
            let ((), violations) = moose::rt::audit(|| {
                let _ = proc.process_block(&shared, &mut buf, &events, &mut ctx);
            });
            assert_eq!(
                violations, 0,
                "process_block allocated under rt-paranoid (sr={sr}, bs={bs})"
            );

            for &v in out_l.iter().chain(out_r.iter()) {
                assert!(
                    v.is_finite() && v.abs() <= 16.0,
                    "output sample must stay finite and bounded (got {v}, sr={sr}, bs={bs})"
                );
                assert!(
                    v == 0.0 || v.abs() >= 1.0e-25,
                    "subnormal output sample leaked (got {v}, sr={sr}, bs={bs})"
                );
            }
        }
    }

    stop.store(true, Ordering::Relaxed);
    let rendered = gui_thread.join().expect("join GUI thread");
    assert!(rendered >= 6);
    assert!(shared.midi.note_count() > 0);
}

#[test]
fn state_roundtrip_preset_recall_and_param_automation_consistency() {
    let params_src = Arc::new(MetapluginParams::new());

    // Recall each factory preset and verify all parameters + persisted note update cleanly.
    for (idx, preset) in FACTORY_PRESETS.iter().enumerate() {
        apply_preset_direct(&params_src, idx).expect("valid preset index");
        assert!((f64::from(params_src.gain_db.value()) - preset.gain_db).abs() < 1e-3);
        assert!((f64::from(params_src.drive.value()) - preset.drive).abs() < 1e-3);
        assert!((f64::from(params_src.mix.value()) - preset.mix).abs() < 1e-3);
        assert!((f64::from(params_src.cutoff_hz.value()) - preset.cutoff_hz).abs() < 1.0);
        assert!((f64::from(params_src.resonance.value()) - preset.resonance).abs() < 1e-3);
        assert_eq!(params_src.mode.value(), preset.mode);
        assert_eq!(params_src.bypass.value(), preset.bypass);
        assert_eq!(params_src.note_text_string(), preset.note);
    }

    // Mutate parameters & persisted UI state via normalized automation.
    params_src.set_normalized(P::GainDb.into(), 0.82);
    params_src.set_normalized(P::Drive.into(), 0.77);
    params_src.set_normalized(P::Mix.into(), 0.44);
    params_src.set_normalized(P::CutoffHz.into(), 0.61);
    params_src.set_normalized(P::Resonance.into(), 0.88);
    params_src.set_normalized(P::Mode.into(), 1.0);
    params_src.set_normalized(P::Bypass.into(), 1.0);
    params_src.set_active_tab_index(2);
    params_src.set_note_text("Persisted Stress Roundtrip 42");
    params_src.preset_index.store(1);

    let persist_blob = params_src.serialize_persist();
    let param_snapshot: Vec<(u32, f64)> = params_src
        .param_infos()
        .iter()
        .map(|info| {
            (
                info.id,
                params_src
                    .get_normalized(info.id)
                    .expect("normalized param value"),
            )
        })
        .collect();

    // Restore into a brand-new MetapluginParams instance.
    let params_dst = Arc::new(MetapluginParams::new());
    for (id, norm) in &param_snapshot {
        params_dst.set_normalized(*id, *norm);
    }
    assert!(
        MetapluginParams::validate_persist(&persist_blob),
        "saved persist blob must validate cleanly"
    );
    params_dst.load_persist(&persist_blob);

    for (id, expected) in &param_snapshot {
        let got = params_dst
            .get_normalized(*id)
            .expect("restored param value");
        assert!(
            (got - expected).abs() < 1e-6,
            "param id {id} mismatch after roundtrip: got {got}, expected {expected}"
        );
    }
    assert_eq!(params_dst.active_tab_index(), 2);
    assert_eq!(
        params_dst.note_text_string(),
        "Persisted Stress Roundtrip 42"
    );
    assert_eq!(params_dst.preset_index.load(), 1);

    // Run Moose's full host-format state & metadata conformance assertions on PluginShell.
    moose_test::assert_state_round_trip::<PluginShell>();
    moose_test::assert_corrupt_state_no_crash::<PluginShell>();
    moose_test::assert_empty_state_no_crash::<PluginShell>();
    moose_test::assert_param_defaults_match::<PluginShell>();
    moose_test::assert_param_normalized_roundtrip::<PluginShell>();
    moose_test::assert_no_duplicate_param_ids::<PluginShell>();
    moose_test::assert_au_type_codes_ascii::<PluginShell>();
    moose_test::assert_fourcc_roundtrip::<PluginShell>();
    moose_test::assert_editor_lifecycle::<PluginShell>();
    moose_test::assert_editor_size_consistent::<PluginShell>();
}

#[test]
fn editor_screenshot_oracle_renders_non_flat_rgba_and_reflects_tab_and_param_changes() {
    let shared = Arc::new(MetapluginParams::new());
    apply_preset_direct(&shared, 0);
    shared.set_active_tab_index(0);

    let mut editor = Metaplugin::editor(shared.clone());
    let (px_tab0, w0, h0) = editor
        .screenshot(shared.clone())
        .expect("Editor::screenshot() must return RGBA pixels on tab 0");
    assert_eq!((w0, h0), DEFAULT_EDITOR_SIZE);
    assert_eq!(px_tab0.len(), (w0 * h0 * 4) as usize);
    assert!(
        frame_has_non_uniform_pixels(&px_tab0),
        "tab 0 screenshot must be non-flat"
    );

    // Mutate parameters & bypass on Tab 0 -> pixels must visibly change.
    apply_preset_direct(&shared, 2);
    shared.set_normalized(P::Bypass.into(), 1.0);
    let (px_tab0_mod, w1, h1) = editor
        .screenshot(shared.clone())
        .expect("Editor::screenshot() after param change");
    assert_eq!((w1, h1), DEFAULT_EDITOR_SIZE);
    assert!(
        pixel_diff_count(&px_tab0, &px_tab0_mod) > 400,
        "changing parameters and bypass must visibly change rendered pixels"
    );

    // Switch to Tab 1 (Strokes & Text) -> pixels must visibly change.
    shared.set_active_tab_index(1);
    let (px_tab1, w2, h2) = editor
        .screenshot(shared.clone())
        .expect("Editor::screenshot() on tab 1");
    assert_eq!((w2, h2), DEFAULT_EDITOR_SIZE);
    assert!(frame_has_non_uniform_pixels(&px_tab1));
    assert!(
        pixel_diff_count(&px_tab0_mod, &px_tab1) > 2_000,
        "switching tabs must visibly change rendered pixels"
    );

    // Switch to Tab 2 (Presets) -> pixels must visibly change.
    shared.set_active_tab_index(2);
    let (px_tab2, w3, h3) = editor
        .screenshot(shared.clone())
        .expect("Editor::screenshot() on tab 2");
    assert_eq!((w3, h3), DEFAULT_EDITOR_SIZE);
    assert!(frame_has_non_uniform_pixels(&px_tab2));
    assert!(
        pixel_diff_count(&px_tab1, &px_tab2) > 2_000,
        "switching to presets tab must visibly change rendered pixels"
    );
}

#![forbid(unsafe_code)]

use morf_widgets::{
    BinSpectrum, Clipboard, ContinuousContract, ContinuousKind, CurveEditor, DiscreteContract,
    DiscreteKind, EditKind, FieldSlotLayout, FreqScale, Key, KitTokens, Knot, Modifiers,
    MotionToken, Oklch, OklchColorPicker, PointerButton, Rect, RowItemSpec, ScrollView, SelectMenu,
    ShapeCorners, ShapeMorph, ShapeToken, StateLayer, TextInput, audit_continuous_drag,
    audit_field_slot, audit_hit_bounds, audit_kit_contrast, audit_responsive_row,
    clamp_hit_to_slot, degrade_row, expand_hit_at_least, truncate_ellipsis,
    truncate_ellipsis_chars,
};

struct MemClip(Option<String>);
impl Clipboard for MemClip {
    fn get_text(&self) -> Option<String> {
        self.0.clone()
    }
    fn set_text(&mut self, t: &str) {
        self.0 = Some(t.to_owned());
    }
}

#[test]
fn all_five_studio_widgets_work_end_to_end() {
    let (mut cb, mut ti) = (MemClip(None), TextInput::with_text("", false, 16));
    for c in "Morf".chars() {
        ti.handle_key(Key::Char(c), Modifiers::default(), &mut cb);
    }
    assert_eq!(ti.text(), "Morf");
    assert!(ti.handle_key(
        Key::Char('z'),
        Modifiers {
            ctrl_or_cmd: true,
            ..Default::default()
        },
        &mut cb
    ));
    assert_eq!(ti.text(), "");

    let mut sv = ScrollView::new(240_000.0, 240.0);
    sv.scroll_by(2400.0);
    for _ in 0..120 {
        sv.step(1.0 / 60.0);
    }
    let vis = sv.visible_range(24.0, 10_000);
    assert!(vis.len() <= 12 && vis.start >= 95);

    let mut ce = CurveEditor::new(vec![
        Knot::new(0.0, 0.0, 0.0),
        Knot::new(0.5, 0.8, 0.2),
        Knot::new(1.0, 0.0, 0.0),
    ]);
    assert!((ce.evaluate(0.5) - 0.8).abs() < 1e-4);
    ce.move_knot(1, 0.9, 0.5, true, true);
    assert!((ce.knots()[1].y - 0.8).abs() < 1e-4);

    let mut bs = BinSpectrum::new(FreqScale::Linear);
    bs.paint_to(0.1, 0.9, PointerButton::Primary);
    bs.paint_to(0.2, 0.9, PointerButton::Primary);
    assert_eq!(bs.coalesce_to_pixels(200).len(), 200);
    assert!(bs.bins[150] > 0.85);

    let mut cp = OklchColorPicker::new(0.5, 0.1, 200.0);
    cp.drag_hue(0.5);
    assert!((cp.h - 180.0).abs() < 1e-4);
    let mut menu = SelectMenu::new(vec!["Sine".into(), "Saw".into(), "Fold".into()]);
    menu.toggle();
    menu.handle_key(Key::Char('f'));
    menu.handle_key(Key::Enter);
    assert_eq!(menu.selected, 2);
}

#[test]
fn text_input_reopen_long_text_scrolls_to_caret() {
    let (mut cb, saved) = (MemClip(None), "MatariAudio_Studio_MasterBus_Preset_042");
    let mut ti = TextInput::with_text(saved, false, 16);
    assert!(
        ti.scroll_x() > 0.0,
        "reopening with long text must scroll caret into view"
    );
    ti.handle_key(Key::Home, Modifiers::default(), &mut cb);
    assert_eq!((ti.caret(), ti.scroll_x()), (0, 0.0));
    ti.handle_key(Key::End, Modifiers::default(), &mut cb);
    assert_eq!(ti.caret(), saved.len());
    assert!(ti.scroll_x() > 0.0);
}

#[test]
fn text_input_keys_cut_redo_delete_home_end_enter_escape() {
    let mut cb = MemClip(None);
    let (ctrl, shift, mut ti) = (
        Modifiers {
            ctrl_or_cmd: true,
            ..Default::default()
        },
        Modifiers {
            shift: true,
            ..Default::default()
        },
        TextInput::with_text("STUDIO", false, 16),
    );
    assert!(
        ti.handle_key(Key::Home, Modifiers::default(), &mut cb)
            && ti.handle_key(Key::Delete, Modifiers::default(), &mut cb)
    );
    assert_eq!(ti.text(), "TUDIO");
    assert!(ti.handle_key(Key::End, shift, &mut cb));
    assert_eq!(ti.selected_text(), "TUDIO");
    assert!(ti.handle_key(Key::Char('x'), ctrl, &mut cb));
    assert_eq!((ti.text(), cb.get_text().as_deref()), ("", Some("TUDIO")));
    assert!(ti.handle_key(Key::Char('z'), ctrl, &mut cb) && ti.text() == "TUDIO");
    assert!(ti.handle_key(Key::Char('y'), ctrl, &mut cb) && ti.text().is_empty());
    assert!(ti.handle_key(Key::Escape, Modifiers::default(), &mut cb) && ti.text() == "STUDIO");
    ti.insert_str(" v2", EditKind::Typing);
    assert!(ti.handle_key(Key::Enter, Modifiers::default(), &mut cb) && ti.submitted());
    ti.insert_str(" draft", EditKind::Typing);
    assert!(ti.handle_key(Key::Escape, Modifiers::default(), &mut cb) && ti.text() == "STUDIO v2");
}

#[test]
fn text_input_rejects_replacement_and_control_chars_and_enforces_max_len() {
    let mut cb = MemClip(Some("A\u{FFFD}\x00\x1B\nB\rCDEFG".into()));
    let ctrl = Modifiers {
        ctrl_or_cmd: true,
        ..Default::default()
    };
    let mut ti = TextInput::with_text("", false, 16).with_max_len(Some(4));
    assert!(ti.handle_key(Key::Char('v'), ctrl, &mut cb) && ti.text() == "ABCD");
    assert!(!ti.handle_key(Key::Char('\u{FFFD}'), Modifiers::default(), &mut cb));
    ti.insert_str("\u{FFFD}\x07", EditKind::Other);
    assert_eq!(ti.text(), "ABCD");
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    ti.handle_key(Key::Left, shift, &mut cb);
    ti.handle_key(Key::Left, shift, &mut cb);
    ti.insert_str("XYZ", EditKind::Other);
    assert_eq!(ti.text(), "ABXY");
}

#[test]
fn select_menu_popover_rect_handles_empty_and_clamps_to_viewport() {
    let r_empty = SelectMenu::new(vec![]).popover_rect(
        Rect::new(20.0, 20.0, 120.0, 28.0),
        24.0,
        800.0,
        600.0,
    );
    assert!(r_empty.h >= 24.0 && r_empty.w >= 140.0);
    let menu = SelectMenu::new((0..8).map(|i| format!("Preset {i}")).collect());
    let r_br = menu.popover_rect(Rect::new(760.0, 580.0, 120.0, 28.0), 24.0, 800.0, 600.0);
    assert!(r_br.x >= 0.0 && r_br.x + r_br.w <= 800.0 && r_br.y >= 0.0 && r_br.bottom() <= 600.0);
    let r_tl = menu.popover_rect(Rect::new(-40.0, -50.0, 120.0, 28.0), 24.0, 800.0, 600.0);
    assert_eq!((r_tl.x, r_tl.y), (0.0, 0.0));
    assert!(r_tl.x + r_tl.w <= 800.0 && r_tl.bottom() <= 600.0);
}

#[test]
fn axiom_tokens_and_field_slot_non_overlap() {
    let tok = KitTokens::studio_dark();
    assert_eq!((tok.row_h, tok.icon_slot), (26.0, 24.0));
    for width in [300.0, 120.0, 64.0, 40.0, 0.0] {
        let slot = Rect::new(10.0, 20.0, width, tok.row_h);
        let rep = audit_field_slot(slot, &FieldSlotLayout::from_tokens(slot, true, true, &tok));
        assert!(rep.passed, "width {width}: {:?}", rep.violations);
    }
}

#[test]
fn axiom_ellipsis_truncation_empty_short_and_very_long() {
    let measure = |s: &str| s.chars().count() as f32 * 7.0;
    assert_eq!(
        (
            truncate_ellipsis("", 40.0, measure),
            truncate_ellipsis("Gain", 40.0, measure)
        ),
        ("".into(), "Gain".into())
    );
    let out = truncate_ellipsis(
        "Very Long Modulation Routing Destination Label Name",
        70.0,
        measure,
    );
    assert!(out.ends_with('…') && measure(&out) <= 70.0);
    assert_eq!(
        (
            truncate_ellipsis("abc", 0.0, measure),
            truncate_ellipsis_chars("abcdef", 4),
            truncate_ellipsis_chars("", 4)
        ),
        ("".into(), "abc…".into(), "".into())
    );
}

#[test]
fn axiom_hit_area_at_least_visible_and_clamped_to_slot() {
    let (slot, tiny_vis, edge_vis) = (
        Rect::new(0.0, 0.0, 32.0, 26.0),
        Rect::new(10.0, 7.0, 12.0, 12.0),
        Rect::new(24.0, 2.0, 8.0, 22.0),
    );
    let hit = clamp_hit_to_slot(expand_hit_at_least(tiny_vis, 24.0), slot);
    assert!(hit.w >= 24.0 && hit.h >= 24.0 && audit_hit_bounds(tiny_vis, hit, slot).passed);
    assert!(
        audit_hit_bounds(
            edge_vis,
            clamp_hit_to_slot(expand_hit_at_least(edge_vis, 24.0), slot),
            slot
        )
        .passed
    );
}

#[test]
fn axiom_responsive_row_degrades_without_overlap() {
    let items = vec![
        RowItemSpec::new("title", 48.0, 120.0, false, true),
        RowItemSpec::new("badge", 40.0, 52.0, true, false),
        RowItemSpec::new("meta", 50.0, 80.0, true, true),
        RowItemSpec::new("action", 24.0, 24.0, false, false),
    ];
    for w in [320.0, 180.0, 120.0, 80.0, 40.0, 0.0] {
        let rep = audit_responsive_row(&degrade_row(&items, w), w);
        assert!(rep.passed, "avail_w {w}: {:?}", rep.violations);
    }
    let tight = degrade_row(&items, 90.0);
    assert!(!tight[2].visible && tight[0].visible && tight[3].visible);
}

#[test]
fn axiom_fader_and_knob_gestures_fine_drag_wheel_and_reset() {
    let mut fader = ContinuousContract::new(ContinuousKind::Fader, 0.2, 0.5);
    fader.press_at(0.75, false, false);
    assert!((fader.norm - 0.75).abs() < 1e-6);
    fader.drag(0.10, true);
    assert!((fader.norm - 0.76).abs() < 1e-6);
    fader.drag(0.04, false);
    fader.release();
    assert!(audit_continuous_drag(&fader.events).passed && fader.tooltip.as_deref() == Some("80%"));
    fader.wheel(-2.0, false);
    assert!((fader.norm - 0.70).abs() < 1e-6);
    fader.press_at(0.1, true, true);
    assert!((fader.norm - 0.5).abs() < 1e-6);

    let mut knob = ContinuousContract::new(ContinuousKind::Knob, 0.4, 0.5);
    knob.press_at(0.9, true, false);
    assert!((knob.norm - 0.4).abs() < 1e-6);
    knob.drag(0.2, false);
    knob.release();
    assert!(audit_continuous_drag(&knob.events).passed);
}

#[test]
fn axiom_discrete_controls_states_and_keyboard_activation() {
    let (slot, vis) = (
        Rect::new(0.0, 0.0, 80.0, 26.0),
        Rect::new(4.0, 4.0, 18.0, 18.0),
    );
    let mut tog = DiscreteContract::new(DiscreteKind::Toggle, vis, slot, 24.0, 1);
    assert!(audit_hit_bounds(vis, tog.hit_rect(), slot).passed);
    tog.focused = true;
    assert!(
        tog.key_activate(Key::Char(' '))
            && tog.selected
            && tog.key_activate(Key::Enter)
            && !tog.selected
    );
    tog.disabled = true;
    tog.pointer_down();
    assert!(!tog.active && !tog.pointer_up(true) && !tog.key_activate(Key::Enter));

    let mut seg = DiscreteContract::new(DiscreteKind::Segmented, slot, slot, 24.0, 3);
    seg.focused = true;
    assert!(seg.key_activate(Key::Left) && seg.active_index == 2);
    assert!(seg.key_activate(Key::Right) && seg.active_index == 0);
}

#[test]
fn axiom_m3_shape_scale_monotonic_and_full_resolution() {
    let expected = [0.0, 4.0, 8.0, 12.0, 16.0, 20.0, 28.0, 32.0, 48.0];
    let mut prev = -1.0f32;
    for (tok, exp) in ShapeToken::FIXED_SCALE.into_iter().zip(expected) {
        let base = tok.base_radius().expect("fixed token has base radius");
        assert_eq!((base, tok.resolve(200.0, 200.0)), (exp, exp));
        assert!(base > prev, "{tok:?} must be strictly monotonic");
        prev = base;
    }
    assert_eq!(
        (
            ShapeToken::Full.base_radius(),
            ShapeToken::Full.resolve(120.0, 36.0),
            ShapeToken::Full.resolve(24.0, 80.0),
            ShapeToken::Full.resolve(0.0, 40.0)
        ),
        (None, 18.0, 12.0, 0.0)
    );
    assert_eq!(
        ShapeCorners::from_tokens(
            [
                ShapeToken::Large,
                ShapeToken::ExtraSmall,
                ShapeToken::ExtraSmall,
                ShapeToken::Large
            ],
            120.0,
            40.0
        ),
        ShapeCorners::new(16.0, 4.0, 4.0, 16.0)
    );
}

#[test]
fn axiom_shape_morph_lerp_endpoints_and_clamping() {
    let (sq, pill) = (
        ShapeToken::Medium.corners(100.0, 40.0),
        ShapeToken::Full.corners(100.0, 40.0),
    );
    assert_eq!(
        (
            ShapeMorph::lerp(sq, pill, 0.0),
            ShapeMorph::lerp(sq, pill, 1.0),
            ShapeMorph::lerp(sq, pill, -2.0),
            ShapeMorph::lerp(sq, pill, 3.5),
            ShapeMorph::lerp(sq, pill, f32::NAN)
        ),
        (sq, pill, sq, pill, sq)
    );
    assert_eq!(ShapeMorph::lerp(sq, pill, 0.5), ShapeCorners::uniform(16.0));
    let morph = ShapeMorph::new(ShapeToken::Small, ShapeToken::Full);
    assert_eq!(
        (morph.sample(80.0, 32.0, 0.0), morph.sample(80.0, 32.0, 1.0)),
        (ShapeCorners::uniform(8.0), ShapeCorners::uniform(16.0))
    );
}

#[test]
fn axiom_m3_motion_effects_never_overshoot_and_spatial_bounces() {
    for tok in MotionToken::ALL {
        let sp = tok.spring();
        assert!(sp.stiffness > 0.0 && sp.damping_ratio > 0.0);
        if tok.is_effects() {
            assert!(
                sp.damping_ratio >= 1.0 && sp.is_critically_damped() && !sp.allows_overshoot(),
                "{tok:?} must not overshoot"
            );
        } else {
            assert!(
                sp.damping_ratio < 1.0 && sp.allows_overshoot() && !sp.is_critically_damped(),
                "{tok:?} should allow expressive bounce"
            );
        }
    }
    assert!(
        MotionToken::FastSpatial.spring().stiffness
            > MotionToken::DefaultSpatial.spring().stiffness
            && MotionToken::DefaultSpatial.spring().stiffness
                > MotionToken::SlowSpatial.spring().stiffness
    );
    assert!(
        MotionToken::FastEffects.spring().stiffness
            > MotionToken::DefaultEffects.spring().stiffness
            && MotionToken::DefaultEffects.spring().stiffness
                > MotionToken::SlowEffects.spring().stiffness
    );
}

#[test]
fn axiom_studio_dark_state_layers_and_contrast_legibility() {
    let tok = KitTokens::studio_dark();
    let sl = tok.state_layer;
    assert_eq!(
        (
            sl.hover,
            sl.focus,
            sl.pressed,
            sl.dragged,
            sl.disabled_container,
            sl.disabled_content
        ),
        (0.08, 0.10, 0.10, 0.16, 0.12, 0.38)
    );
    let rep = audit_kit_contrast(&tok);
    assert!(
        rep.passed,
        "studio_dark contrast failed: {:?}",
        rep.violations
    );
    let hovered = StateLayer::blend(tok.surface, tok.text, sl.hover);
    assert!(hovered.l > tok.surface.l && hovered.l < tok.text.l);
    let mut bad = tok;
    bad.text_muted = Oklch::opaque(0.24, 0.01, 250.0);
    assert!(!audit_kit_contrast(&bad).passed);
}

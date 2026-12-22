use std::cell::RefCell;

use morf::prelude::{
    Axis, Button, Buttons, El, Input, Key, KeyPress, Mods, PointerInput, Rect, Ui, Vec2, block,
};
use morf_kit::behavior::{BehaviorState, Edit, Event, Geometry, Reorder};
use morf_kit::testing::{Bench, centre};
use morf_kit::{Ink, Tokens, Tone};
use morf_kit_rack::{
    GroupAction, GroupState, ModuleAction, ModuleCardIds, ModuleMeta, RackEdit, RackOrder,
    RackState, RailSide, ReorderMode, SoloMode, insertion_bar, module_card, rack, rack_group,
};

/// Verifies every `Edit::Begin` is closed by exact one `Commit` or `Cancel`, and every committed
/// `after` value was previewed first (or stayed equal to `before`).
fn assert_balanced_reorder_trace<K: Clone + Eq + std::fmt::Debug>(edits: &[RackEdit<K>]) {
    let mut open_before: Option<RackOrder<K>> = None;
    let mut last_preview: Option<RackOrder<K>> = None;
    for edit in edits {
        let RackEdit::Reorder(tx) = edit else {
            continue;
        };
        match tx {
            Edit::Begin { before } => {
                assert!(open_before.is_none(), "nested Begin without close: {tx:?}");
                open_before = Some(before.clone());
                last_preview = Some(before.clone());
            }
            Edit::Preview { value } => {
                assert!(open_before.is_some(), "Preview without open Begin: {tx:?}");
                last_preview = Some(value.clone());
            }
            Edit::Commit { before, after } => {
                let start = open_before.take().expect("Commit without open Begin");
                assert_eq!(&start, before, "Commit before != Begin before");
                assert_eq!(
                    last_preview.as_ref(),
                    Some(after),
                    "Commit after was not previewed"
                );
                last_preview = None;
            }
            Edit::Cancel { restore } => {
                let start = open_before.take().expect("Cancel without open Begin");
                assert_eq!(&start, restore, "Cancel did not restore exact Begin order");
                last_preview = None;
            }
        }
    }
    assert!(open_before.is_none(), "unclosed Begin at end of trace");
}

fn horizontal_slots(count: usize) -> Vec<Rect> {
    (0..count)
        .map(|i| Rect::new(i as f32 * 110.0, 0.0, 100.0, 80.0))
        .collect()
}

fn mods_alt() -> Mods {
    Mods {
        alt: true,
        ..Mods::default()
    }
}

#[test]
fn order_uniqueness_and_mutations() {
    let mut order = RackOrder::new(["a", "b", "a", "c", "b"]);
    assert_eq!(order.keys(), &["a", "b", "c"]);
    assert!(!order.push("b"));
    assert!(!order.insert_at(0, "c"));
    assert!(order.insert_at(99, "d"));
    assert_eq!(order.keys(), &["a", "b", "c", "d"]);
    assert_eq!(order.remove(&"b"), Some((1, "b")));
    assert_eq!(order.remove(&"missing"), None);
    assert_eq!(order.keys(), &["a", "c", "d"]);
    assert!(order.move_to(0, 2));
    assert_eq!(order.keys(), &["c", "d", "a"]);
    assert!(!order.move_to(0, 99));
    assert!(!order.move_to(1, 1));
    assert_eq!(order.step_target(&"c", -1), Some((0, 0)));
    assert_eq!(order.step_target(&"a", 5), Some((2, 2)));
}

#[test]
fn flags_solo_modes_and_effective_mute() {
    let mut state = RackState::new(["osc", "flt", "fx"]).with_solo_mode(SoloMode::Multi);
    let mut edits = Vec::new();

    assert!(!state.set_folded(&"missing", true, &mut edits));
    assert!(state.toggle_folded(&"osc", &mut edits));
    assert!(state.is_folded(&"osc"));
    assert!(state.toggle_bypassed(&"fx", &mut edits));
    assert!(state.is_effectively_muted(&"fx"));
    assert!(!state.is_effectively_muted(&"osc"));

    assert!(state.toggle_solo(&"osc", &mut edits));
    assert!(state.has_any_solo());
    assert!(!state.is_effectively_muted(&"osc"));
    assert!(state.is_effectively_muted(&"flt"));
    assert!(state.toggle_solo(&"flt", &mut edits));
    assert!(state.is_solo(&"osc") && state.is_solo(&"flt"));

    // Exclusive toggle clears other solos; second exclusive toggle clears all.
    assert!(state.toggle_solo_exclusive(&"flt", &mut edits));
    assert!(!state.is_solo(&"osc") && state.is_solo(&"flt"));
    assert!(state.toggle_solo_exclusive(&"flt", &mut edits));
    assert!(!state.has_any_solo());

    // Exclusive solo mode.
    state.solo_mode = SoloMode::Exclusive;
    assert!(state.set_solo(&"osc", true, &mut edits));
    assert!(state.set_solo(&"flt", true, &mut edits));
    assert!(!state.is_solo(&"osc") && state.is_solo(&"flt"));

    // Remove cleans metadata and ui_slot.
    assert!(state.remove(&"flt", &mut edits).is_some());
    assert!(!state.has_any_solo());
    assert_eq!(state.meta(&"flt"), None);
    assert_eq!(state.ui_slot(&"flt"), None);
}

#[test]
fn headless_reorder_live_and_indicator_commit_and_cancel() {
    let slots = horizontal_slots(4);
    let g = Geometry::new(Rect::new(0.0, 0.0, 440.0, 80.0));
    for mode in [ReorderMode::LivePreview, ReorderMode::IndicatorOnly] {
        let mut state = RackState::new(["a", "b", "c", "d"]).with_reorder_mode(mode);
        let original = state.order().clone();
        let mut re = BehaviorState::<Reorder<'_>>::default();
        let b = Reorder::horizontal(&slots);
        let mut edits = Vec::new();
        let mods = Mods::default();

        // Zigzag drag from slot 0 -> slot 3 -> slot 1 -> commit.
        let p0 = centre(slots[0]);
        let p3 = Vec2::new(centre(slots[3]).x + 5.0, p0.y);
        let p1 = Vec2::new(centre(slots[1]).x + 5.0, p0.y);
        state.feed_reorder_event(
            &mut re,
            &b,
            &Event::press(p0, Button::Primary, 1, mods),
            &g,
            &mut edits,
        );
        state.feed_reorder_event(&mut re, &b, &Event::Move { pos: p3, mods }, &g, &mut edits);
        assert!(state.is_dragging());
        assert_eq!(state.insertion_slot(), Some(3));
        if mode == ReorderMode::IndicatorOnly {
            assert_eq!(state.order(), &original);
        } else {
            assert_eq!(state.keys(), &["b", "c", "d", "a"]);
        }
        state.feed_reorder_event(&mut re, &b, &Event::Move { pos: p1, mods }, &g, &mut edits);
        assert_eq!(state.insertion_slot(), Some(1));
        state.feed_reorder_event(
            &mut re,
            &b,
            &Event::Release {
                pos: p1,
                button: Button::Primary,
                over: true,
                mods,
            },
            &g,
            &mut edits,
        );
        assert!(!state.is_dragging());
        assert_eq!(state.keys(), &["b", "a", "c", "d"]);

        // Escape restores exact pre-drag snapshot.
        let before_esc = state.order().clone();
        state.feed_reorder_event(
            &mut re,
            &b,
            &Event::press(p0, Button::Primary, 1, mods),
            &g,
            &mut edits,
        );
        state.feed_reorder_event(&mut re, &b, &Event::Move { pos: p3, mods }, &g, &mut edits);
        state.feed_reorder_event(&mut re, &b, &Event::key(Key::Escape), &g, &mut edits);
        assert!(!state.is_dragging());
        assert_eq!(state.order(), &before_esc);

        // Lost capture restores exact pre-drag snapshot.
        state.feed_reorder_event(
            &mut re,
            &b,
            &Event::press(p0, Button::Primary, 1, mods),
            &g,
            &mut edits,
        );
        state.feed_reorder_event(&mut re, &b, &Event::Move { pos: p3, mods }, &g, &mut edits);
        state.feed_reorder_event(&mut re, &b, &Event::Lost, &g, &mut edits);
        assert!(!state.is_dragging());
        assert_eq!(state.order(), &before_esc);

        assert_balanced_reorder_trace(&edits);
    }
}

#[test]
fn hostile_inputs_and_mid_drag_structural_mutations_stay_balanced() {
    let mut state = RackState::new(["a", "b", "c"]);
    let mut edits = Vec::new();

    // Stray previews / commits / cancels / out-of-range begins.
    state.apply_reorder_edit(Edit::Preview { value: 2 }, &mut edits);
    state.apply_reorder_edit(
        Edit::Commit {
            before: 0,
            after: 2,
        },
        &mut edits,
    );
    state.apply_reorder_edit(Edit::Cancel { restore: 0 }, &mut edits);
    state.apply_reorder_edit(Edit::Begin { before: 99 }, &mut edits);
    assert!(edits.is_empty());
    assert!(!state.is_dragging());

    // Double begin cancels first transaction before opening second.
    state.apply_reorder_edit(Edit::Begin { before: 0 }, &mut edits);
    state.apply_reorder_edit(Edit::Preview { value: 2 }, &mut edits);
    state.apply_reorder_edit(Edit::Begin { before: 1 }, &mut edits);
    state.apply_reorder_edit(Edit::Preview { value: 0 }, &mut edits);
    state.apply_reorder_edit(
        Edit::Commit {
            before: 1,
            after: 0,
        },
        &mut edits,
    );
    assert_eq!(state.keys(), &["b", "a", "c"]);

    // Mid-drag insert cancels open drag first so snapshot is never stale.
    state.apply_reorder_edit(Edit::Begin { before: 0 }, &mut edits);
    state.apply_reorder_edit(Edit::Preview { value: 2 }, &mut edits);
    assert!(state.insert_with_meta(
        1,
        "x",
        ModuleMeta::default().with_accent_slot(2),
        &mut edits
    ));
    assert!(!state.is_dragging());
    assert_eq!(state.keys(), &["b", "x", "a", "c"]);

    // Non-finite pointer events do nothing.
    let slots = horizontal_slots(4);
    let g = Geometry::new(Rect::new(0.0, 0.0, 440.0, 80.0));
    let mut re = BehaviorState::<Reorder<'_>>::default();
    let b = Reorder::horizontal(&slots);
    let nan = Vec2::new(f32::NAN, 0.0);
    state.feed_reorder_event(
        &mut re,
        &b,
        &Event::press(nan, Button::Primary, 1, Mods::default()),
        &g,
        &mut edits,
    );
    state.feed_reorder_event(
        &mut re,
        &b,
        &Event::Move {
            pos: nan,
            mods: Mods::default(),
        },
        &g,
        &mut edits,
    );
    state.set_drag_travel(f32::INFINITY);
    assert!(!state.is_dragging());

    // Slot reuse stays bounded across churn.
    let mut churn = RackState::new(["k0", "k1"]);
    let mut c_edits = Vec::new();
    for _ in 2..50 {
        churn.remove(&"k1", &mut c_edits);
        churn.push("k1", &mut c_edits);
    }
    assert!(churn.ui_slot(&"k1").expect("k1 slot present") < 4);

    assert_balanced_reorder_trace(&edits);
    assert_balanced_reorder_trace(&c_edits);
}

#[test]
fn keyboard_reorder_and_escape_cancel() {
    let mut state = RackState::new(["a", "b", "c"]);
    let mut edits = Vec::new();

    let right = KeyPress {
        key: Key::Right,
        mods: mods_alt(),
    };
    let left = KeyPress {
        key: Key::Left,
        mods: mods_alt(),
    };
    let down = KeyPress {
        key: Key::Down,
        mods: mods_alt(),
    };

    assert!(!state.handle_key(
        &"a",
        KeyPress {
            key: Key::Right,
            mods: Mods::default()
        },
        Axis::X,
        &mut edits
    ));
    assert!(state.handle_key(&"a", right, Axis::X, &mut edits));
    assert_eq!(state.keys(), &["b", "a", "c"]);
    assert!(state.handle_key(&"a", right, Axis::X, &mut edits));
    assert_eq!(state.keys(), &["b", "c", "a"]);
    // Edge clamp consumes key without emitting empty edit.
    assert!(state.handle_key(&"a", right, Axis::X, &mut edits));
    assert_eq!(state.keys(), &["b", "c", "a"]);
    assert!(state.handle_key(&"a", left, Axis::X, &mut edits));
    assert_eq!(state.keys(), &["b", "a", "c"]);
    assert!(state.handle_key(&"b", down, Axis::Y, &mut edits));
    assert_eq!(state.keys(), &["a", "b", "c"]);

    // Escape cancels open drag.
    state.apply_reorder_edit(Edit::Begin { before: 0 }, &mut edits);
    state.apply_reorder_edit(Edit::Preview { value: 2 }, &mut edits);
    assert!(state.handle_key(
        &"a",
        KeyPress {
            key: Key::Escape,
            mods: Mods::default()
        },
        Axis::X,
        &mut edits
    ));
    assert_eq!(state.keys(), &["a", "b", "c"]);
    assert_balanced_reorder_trace(&edits);
}

struct DemoData {
    state: RackState<&'static str>,
    edits: Vec<RackEdit<&'static str>>,
    actions: Vec<(&'static str, ModuleAction)>,
    add: Option<usize>,
}

fn build_demo(
    ui: &mut Ui,
    t: &Tokens,
    data: &RefCell<DemoData>,
    axis: Axis,
    between: bool,
    rail_side: RailSide,
) -> El {
    let mut d = data.borrow_mut();
    let resp = rack("demo-rack")
        .axis(axis)
        .between_add_slots(between)
        .show(ui, t, &mut d.state, |ui, t, key, idx, st, base_id| {
            module_card(base_id, *key)
                .rail_side(rail_side)
                .accent(Ink::Series(idx as u8))
                .folded(st.is_folded(key))
                .bypassed(st.is_bypassed(key))
                .solo(st.is_solo(key))
                .muted(st.is_muted(key))
                .effectively_muted(st.is_effectively_muted(key))
                .dragged(st.dragged().is_some_and(|(dk, _, _)| dk == key))
                .well(block(80.0, 48.0))
                .controls(block(80.0, 28.0))
                .build(ui, t)
        });
    d.edits.extend(resp.edits);
    d.actions.extend(resp.module_actions);
    if resp.add_clicked.is_some() {
        d.add = resp.add_clicked;
    }
    resp.el
}

fn rect_of(ui: &Ui, id: morf::Id) -> Rect {
    ui.rect(id).expect("element laid out")
}

fn slot_ids(data: &RefCell<DemoData>, key: &'static str) -> ModuleCardIds {
    let slot = data.borrow().state.ui_slot(&key).expect("key slot present");
    let base = morf_kit::part_id(morf::Id::of("demo-rack").join("slot"), slot);
    ModuleCardIds::from_base(base)
}

fn settle(bench: &mut Bench, build: &mut dyn FnMut(&mut Ui) -> El) {
    for _ in 0..45 {
        bench.frame(Input::default(), build);
    }
}

#[test]
fn ui_pointer_reorder_commit_escape_and_lost_capture() {
    let t = Tokens::studio();
    for mode in [ReorderMode::LivePreview, ReorderMode::IndicatorOnly] {
        let data = RefCell::new(DemoData {
            state: RackState::new(["A", "B", "C"]).with_reorder_mode(mode),
            edits: Vec::new(),
            actions: Vec::new(),
            add: None,
        });
        let mut bench = Bench::new((900.0, 300.0));
        let mut build = |ui: &mut Ui| build_demo(ui, &t, &data, Axis::X, false, RailSide::Top);
        bench.frame(Input::default(), &mut build);
        let drag_a = centre(rect_of(&bench.ui, slot_ids(&data, "A").drag_handle));
        let card_c = centre(rect_of(&bench.ui, slot_ids(&data, "C").card));

        bench.hover(drag_a, &mut build);
        bench.press(drag_a, &mut build);
        bench.move_held(Vec2::new(card_c.x + 12.0, drag_a.y), false, &mut build);
        assert!(data.borrow().state.is_dragging());
        bench.release(Vec2::new(card_c.x + 12.0, drag_a.y), &mut build);
        assert!(!data.borrow().state.is_dragging());
        assert_eq!(data.borrow().state.keys(), &["B", "C", "A"]);

        // Let layout spring settle before grabbing moved modules.
        settle(&mut bench, &mut build);

        // Escape cancels drag and restores exact order.
        let drag_b = centre(rect_of(&bench.ui, slot_ids(&data, "B").drag_handle));
        let card_a = centre(rect_of(&bench.ui, slot_ids(&data, "A").card));
        bench.hover(drag_b, &mut build);
        bench.press(drag_b, &mut build);
        bench.move_held(Vec2::new(card_a.x + 12.0, drag_b.y), false, &mut build);
        assert!(data.borrow().state.is_dragging());
        bench.key(Key::Escape, &mut build);
        assert!(!data.borrow().state.is_dragging());
        assert_eq!(data.borrow().state.keys(), &["B", "C", "A"]);

        settle(&mut bench, &mut build);

        // Lost capture (pointer button released externally without primary Release event).
        let drag_b = centre(rect_of(&bench.ui, slot_ids(&data, "B").drag_handle));
        let card_a = centre(rect_of(&bench.ui, slot_ids(&data, "A").card));
        bench.hover(drag_b, &mut build);
        bench.press(drag_b, &mut build);
        bench.move_held(Vec2::new(card_a.x + 12.0, drag_b.y), false, &mut build);
        assert!(data.borrow().state.is_dragging());
        bench.frame(
            PointerInput {
                pos: Some(card_a),
                down: Buttons::default(),
                pressed: None,
                released: None,
                mods: Mods::default(),
            }
            .into(),
            &mut build,
        );
        assert!(!data.borrow().state.is_dragging());
        assert_eq!(data.borrow().state.keys(), &["B", "C", "A"]);

        assert_balanced_reorder_trace(&data.borrow().edits);
    }
}

#[test]
fn ui_card_controls_add_slots_vertical_reorder_and_group() {
    let t = Tokens::graphite();
    let data = RefCell::new(DemoData {
        state: RackState::new(["X", "Y"]),
        edits: Vec::new(),
        actions: Vec::new(),
        add: None,
    });
    let mut bench = Bench::new((480.0, 720.0));
    let mut build = |ui: &mut Ui| build_demo(ui, &t, &data, Axis::Y, true, RailSide::Left);
    bench.frame(Input::default(), &mut build);

    let x_ids = slot_ids(&data, "X");
    bench.click(centre(rect_of(&bench.ui, x_ids.power)), &mut build);
    assert!(data.borrow().state.is_bypassed(&"X"));
    bench.click(centre(rect_of(&bench.ui, x_ids.fold)), &mut build);
    assert!(data.borrow().state.is_folded(&"X"));
    bench.frame(Input::default(), &mut build);
    assert!(bench.ui.rect(x_ids.well).is_none());
    bench.click(centre(rect_of(&bench.ui, x_ids.fold)), &mut build);
    assert!(!data.borrow().state.is_folded(&"X"));
    bench.frame(Input::default(), &mut build);
    bench.click(centre(rect_of(&bench.ui, x_ids.title)), &mut build);
    assert!(data.borrow().state.is_solo(&"X"));
    bench.click(centre(rect_of(&bench.ui, x_ids.remove)), &mut build);
    assert!(data.borrow().actions.contains(&("X", ModuleAction::Remove)));

    // End + between add slots.
    let end_id = morf::Id::of("demo-rack").join("add_end");
    bench.click(centre(rect_of(&bench.ui, end_id)), &mut build);
    assert_eq!(data.borrow().add, Some(2));
    data.borrow_mut().add = None;
    let between_1 = morf_kit::part_id(morf::Id::of("demo-rack").join("add_at"), 1);
    bench.click(centre(rect_of(&bench.ui, between_1)), &mut build);
    assert_eq!(data.borrow().add, Some(1));

    // Vertical drag reorder.
    let drag_x = centre(rect_of(&bench.ui, slot_ids(&data, "X").drag_handle));
    let card_y = centre(rect_of(&bench.ui, slot_ids(&data, "Y").card));
    bench.hover(drag_x, &mut build);
    bench.press(drag_x, &mut build);
    bench.move_held(Vec2::new(drag_x.x, card_y.y + 30.0), false, &mut build);
    bench.release(Vec2::new(drag_x.x, card_y.y + 30.0), &mut build);
    assert_eq!(data.borrow().state.keys(), &["Y", "X"]);

    // Render sanity + insertion_bar bounds across both axes.
    let px = bench.render(1.0);
    assert!(px.width() == 480 && px.height() == 720);
    let slots = horizontal_slots(3);
    let _bar_x = insertion_bar(
        &t,
        Axis::X,
        Ink::Tone(Tone::Accent),
        Rect::new(0.0, 0.0, 400.0, 100.0),
        &slots,
        1,
        8.0,
        0.16,
        0.86,
    );
    let _bar_y = insertion_bar(
        &t,
        Axis::Y,
        Ink::Tone(Tone::Accent),
        Rect::new(0.0, 0.0, 400.0, 400.0),
        &slots,
        3,
        8.0,
        0.16,
        0.86,
    );
    assert_balanced_reorder_trace(&data.borrow().edits);

    // Collapsible group test.
    let g_state = RefCell::new(GroupState::default());
    let g_action = RefCell::new(None);
    let mut g_bench = Bench::new((400.0, 200.0));
    let mut g_build = |ui: &mut Ui| {
        let resp = rack_group("grp", "Filters", block(120.0, 60.0).id("grp-body"))
            .state(*g_state.borrow())
            .accent(Ink::Tone(Tone::Accent))
            .build(ui, &t);
        *g_action.borrow_mut() = resp.action;
        resp.el
    };
    g_bench.frame(Input::default(), &mut g_build);
    assert!(g_bench.ui.rect("grp-body").is_some());
    g_bench.click(
        centre(rect_of(&g_bench.ui, morf::Id::of("grp").join("fold"))),
        &mut g_build,
    );
    assert_eq!(*g_action.borrow(), Some(GroupAction::ToggleFold));
    g_state.borrow_mut().folded = true;
    g_bench.frame(Input::default(), &mut g_build);
    assert!(g_bench.ui.rect("grp-body").is_none());
}

#[test]
fn grouped_rack_cross_group_moves_and_bounds_invariants() {
    use morf_kit_rack::{GroupedRackEdit, GroupedRackState, MoveCard};

    let mut state =
        GroupedRackState::from_groups([("g1", vec!["c1", "c2", "c3"]), ("g2", vec!["d1", "d2"])]);
    let mut edits = Vec::new();

    // Cross-group move into middle of g2.
    let mv = state
        .move_card(
            MoveCard {
                card: "c2",
                from_group: "g1",
                to_group: "g2",
                to_index: 1,
            },
            &mut edits,
        )
        .expect("cross-group move succeeds");
    assert_eq!(mv.to_index, 1);
    assert_eq!(state.group(&"g1").unwrap().cards.keys(), &["c1", "c3"]);
    assert_eq!(
        state.group(&"g2").unwrap().cards.keys(),
        &["d1", "c2", "d2"]
    );
    assert!(edits.iter().any(|e| matches!(
        e,
        GroupedRackEdit::MoveCard {
            card: "c2",
            from_group: "g1",
            to_group: "g2",
            to_index: 1,
        }
    )));

    // Out-of-bounds to_index clamps cleanly to end of destination group.
    let clamped = state
        .move_card(
            MoveCard {
                card: "c1",
                from_group: "g1",
                to_group: "g2",
                to_index: 999,
            },
            &mut edits,
        )
        .expect("clamped cross-group move");
    assert_eq!(clamped.to_index, 3);
    assert_eq!(
        state.group(&"g2").unwrap().cards.keys(),
        &["d1", "c2", "d2", "c1"]
    );

    // Intra-group move clamps and validates no-op.
    let intra = state
        .move_card(
            MoveCard {
                card: "c1",
                from_group: "g2",
                to_group: "g2",
                to_index: 0,
            },
            &mut edits,
        )
        .expect("intra-group move");
    assert_eq!(intra.to_index, 0);
    assert_eq!(
        state.group(&"g2").unwrap().cards.keys(),
        &["c1", "d1", "c2", "d2"]
    );
    assert!(
        state
            .move_card(
                MoveCard {
                    card: "c1",
                    from_group: "g2",
                    to_group: "g2",
                    to_index: 0,
                },
                &mut edits,
            )
            .is_none()
    );

    // Wrong source group or unknown destination leaves state untouched.
    assert!(
        state
            .move_card(
                MoveCard {
                    card: "c1",
                    from_group: "g1",
                    to_group: "g2",
                    to_index: 1,
                },
                &mut edits,
            )
            .is_none()
    );
    assert!(
        state
            .move_card(
                MoveCard {
                    card: "c1",
                    from_group: "g2",
                    to_group: "missing",
                    to_index: 0,
                },
                &mut edits,
            )
            .is_none()
    );
    assert_eq!(state.order().total_cards(), 5);
}

#[test]
fn grouped_rack_drag_new_group_on_drop_and_cancel_rollback() {
    use morf::geometry::Point;
    use morf_kit_rack::{
        DropTarget, GroupDropGeometry, GroupedRackEdit, GroupedRackState, new_group_drop_zone,
        resolve_drop_target,
    };

    let mut state = GroupedRackState::from_groups([(1u32, vec!["a", "b"]), (2u32, vec!["c"])])
        .with_prune_empty_groups(true);
    let mut next_group_id = 3u32;
    let mut edits = Vec::new();

    // Drag "a" to a new group inserted between group 1 and group 2 (index 1).
    assert!(state.begin_card_drag(&"a", &mut edits));
    assert!(state.is_dragging());
    assert!(state.preview_drop(
        DropTarget::NewGroup {
            insert_group_index: 1
        },
        &mut edits
    ));
    assert_eq!(
        state.active_drop_target(),
        Some(&DropTarget::NewGroup {
            insert_group_index: 1
        })
    );
    let committed = state
        .commit_drop(
            || {
                let id = next_group_id;
                next_group_id += 1;
                id
            },
            &mut edits,
        )
        .expect("new group commit");
    assert_eq!(committed.card, "a");
    assert_eq!(committed.from_group, 1);
    assert_eq!(committed.to_group, 3);
    assert_eq!(committed.to_index, 0);
    assert!(!state.is_dragging());
    let gids: Vec<u32> = state.groups().iter().map(|g| g.id).collect();
    assert_eq!(gids, vec![1, 3, 2]);
    assert_eq!(state.group(&1).unwrap().cards.keys(), &["b"]);
    assert_eq!(state.group(&3).unwrap().cards.keys(), &["a"]);
    assert!(
        edits
            .iter()
            .any(|e| matches!(e, GroupedRackEdit::GroupCreated { group: 3, index: 1 }))
    );

    // Dragging the sole card "b" of group 1 onto NewGroup at index 2 prunes group 1 and shifts
    // insert_group_index from 2 -> 1 cleanly!
    edits.clear();
    assert!(state.begin_card_drag(&"b", &mut edits));
    assert!(state.preview_drop(
        DropTarget::NewGroup {
            insert_group_index: 2
        },
        &mut edits
    ));
    let mv2 = state
        .commit_drop(
            || {
                let id = next_group_id;
                next_group_id += 1;
                id
            },
            &mut edits,
        )
        .expect("prune + new group");
    assert_eq!(mv2.to_group, 4);
    let gids2: Vec<u32> = state.groups().iter().map(|g| g.id).collect();
    assert_eq!(gids2, vec![3, 4, 2]);
    assert!(
        edits
            .iter()
            .any(|e| matches!(e, GroupedRackEdit::GroupRemoved { group: 1, index: 0 }))
    );

    // Cancel drag restores exact pre-drag snapshot.
    let before = state.order().clone();
    assert!(state.begin_card_drag(&"a", &mut edits));
    assert!(state.preview_drop(DropTarget::GroupSlot { group: 2, index: 0 }, &mut edits,));
    assert!(state.cancel_drag(&mut edits));
    assert!(!state.is_dragging());
    assert_eq!(state.order(), &before);

    // Geometry hit-testing resolves both GroupSlot and NewGroup targets accurately.
    let geoms = vec![
        GroupDropGeometry {
            group: 3u32,
            group_rect: Rect::new(0.0, 0.0, 200.0, 100.0),
            card_rects: vec![
                Rect::new(10.0, 10.0, 80.0, 80.0),
                Rect::new(100.0, 10.0, 80.0, 80.0),
            ],
        },
        GroupDropGeometry {
            group: 2u32,
            group_rect: Rect::new(240.0, 0.0, 200.0, 100.0),
            card_rects: vec![Rect::new(250.0, 10.0, 80.0, 80.0)],
        },
    ];
    let zones = vec![(1usize, Rect::new(205.0, 0.0, 30.0, 100.0))];
    assert_eq!(
        resolve_drop_target(Point::new(220.0, 50.0), Axis::X, &geoms, &zones),
        Some(DropTarget::NewGroup {
            insert_group_index: 1
        })
    );
    assert_eq!(
        resolve_drop_target(Point::new(20.0, 50.0), Axis::X, &geoms, &zones),
        Some(DropTarget::GroupSlot { group: 3, index: 0 })
    );
    assert_eq!(
        resolve_drop_target(Point::new(120.0, 50.0), Axis::X, &geoms, &zones),
        Some(DropTarget::GroupSlot { group: 3, index: 1 })
    );
    assert_eq!(
        resolve_drop_target(Point::new(160.0, 50.0), Axis::X, &geoms, &zones),
        Some(DropTarget::GroupSlot { group: 3, index: 2 })
    );

    // Visual drop zone builds cleanly.
    let t = Tokens::default();
    let mut bench = Bench::new((240.0, 120.0));
    bench.frame(Input::default(), &mut |_ui| {
        new_group_drop_zone(
            &t,
            "new-grp",
            "+ New Group",
            true,
            Axis::X,
            Ink::Tone(Tone::Accent),
        )
    });
    assert!(bench.ui.rect("new-grp").is_some());
}

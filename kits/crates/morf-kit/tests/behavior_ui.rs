//! Behaviours on a real `Ui`: hit testing, capture, focus and who owns Escape.

use std::collections::BTreeSet;

use morf::prelude::{
    A11y, Button, Buttons, El, Input, Key, Mods, Rect, Ui, Vec2, block, col, row, stack,
};
use morf::{Id, InputState};
use morf_kit::behavior::{
    Bind, Carry, Cx, Dismiss, DismissCause, DragDrop, DragPoint, DragValue, Edit, InlineEdit,
    Marquee, PanZoom, Point, Press, PressOut, Reorder, Span, Target, View,
};
use morf_kit::testing::{Bench, Call, Recorder, centre};

/// A bench driven the way a host drives it: one `Input` per event, buttons and modifiers carried.
struct Host {
    bench: Bench,
    input: InputState,
}

impl Host {
    fn new(build: &mut dyn FnMut(&mut Ui) -> El) -> Self {
        let mut h = Self {
            bench: Bench::new((400.0, 300.0)),
            input: InputState::default(),
        };
        h.bench.frame(Input::default(), build);
        h
    }
    fn send(
        &mut self,
        event: impl FnOnce(&mut InputState) -> Input,
        build: &mut dyn FnMut(&mut Ui) -> El,
    ) {
        let input = event(&mut self.input);
        self.bench.frame(input, build);
    }
    fn go(&mut self, p: Vec2, build: &mut dyn FnMut(&mut Ui) -> El) {
        self.send(|i| i.moved(p, i.mods), build);
    }
    fn button(&mut self, b: Button, down: bool, p: Vec2, build: &mut dyn FnMut(&mut Ui) -> El) {
        self.send(|i| i.button(b, down, p, i.mods), build);
    }
    fn press(&mut self, p: Vec2, build: &mut dyn FnMut(&mut Ui) -> El) {
        self.go(p, build);
        self.button(Button::Primary, true, p, build);
    }
    fn release(&mut self, p: Vec2, build: &mut dyn FnMut(&mut Ui) -> El) {
        self.button(Button::Primary, false, p, build);
    }
    fn click(&mut self, p: Vec2, build: &mut dyn FnMut(&mut Ui) -> El) {
        self.press(p, build);
        self.release(p, build);
    }
    fn key(&mut self, key: Key, text: &str, build: &mut dyn FnMut(&mut Ui) -> El) {
        self.send(|i| i.key(Some(key), text.to_owned(), i.mods, None), build);
    }
    fn centre(&self, id: &str) -> Vec2 {
        centre(self.bench.rect(id))
    }
}

fn pad(id: &str) -> El {
    block(100.0, 100.0).id(id).focusable()
}

#[test]
fn a_bound_value_gets_whole_host_gestures_and_escape_puts_it_back() {
    let mut v = Recorder::new("gain", 0.4);
    let mut undo: Vec<(f64, f64)> = Vec::new();
    let mut build = |ui: &mut Ui| {
        let action = Cx::new(ui).value(&mut v, &DragValue::vertical());
        undo.extend(action.commits().map(|(a, b)| (*a, *b)));
        col([pad("gain")]).pad(20.0)
    };
    let mut h = Host::new(&mut build);
    let p = h.centre("gain");
    let raised = Vec2::new(p.x, p.y - 30.0);
    h.press(p, &mut build);
    h.go(raised, &mut build);
    h.key(Key::Escape, "", &mut build);
    // The hand is still down and moving, but the gesture is over.
    h.go(p, &mut build);
    h.release(p, &mut build);
    // Losing the window mid-drag drops the drag too.
    h.press(p, &mut build);
    h.go(raised, &mut build);
    h.bench.ui.cancel();
    h.go(p, &mut build);
    h.release(p, &mut build);
    // One that finishes.
    h.press(p, &mut build);
    h.go(raised, &mut build);
    h.release(raised, &mut build);
    drop(build);
    assert!(v.bracketed(), "{:?}", v.calls);
    assert_eq!(v.count(|c| *c == Call::Begin), 3);
    assert_eq!(v.count(|c| *c == Call::Set(0.4)), 2, "two exact restores");
    assert_eq!(undo, [(0.4, v.norm)], "only the finished drag is a step");
    assert!((v.norm - 0.7).abs() < 1e-6);
}

#[test]
fn wheel_keys_and_double_click_reach_a_value_once_each() {
    let mut v = Recorder::new("gain", 0.25);
    let mut build = |ui: &mut Ui| {
        let _ = Cx::new(ui).value(&mut v, &DragValue::vertical());
        col([pad("gain")]).pad(20.0)
    };
    let mut h = Host::new(&mut build);
    let p = h.centre("gain");
    h.go(p, &mut build);
    h.send(
        |i| i.wheel(Vec2::new(0.0, -40.0), Mods::default()),
        &mut build,
    );
    h.key(Key::Up, "", &mut build); // Not focused yet, so not ours.
    h.key(Key::Tab, "", &mut build);
    h.key(Key::End, "", &mut build);
    h.click(p, &mut build);
    h.click(p, &mut build);
    drop(build);
    let sets: Vec<f64> = v
        .calls
        .iter()
        .filter_map(|c| match c {
            Call::Set(n) => Some(*n),
            _ => None,
        })
        .collect();
    assert!(v.bracketed());
    assert_eq!(sets.len(), 3, "{sets:?}");
    assert!(sets[0] > 0.25 && sets[1] == 1.0 && sets[2] == v.default);
}

#[test]
fn escape_closes_one_thing_at_a_time_whatever_the_build_order() {
    for inner_first in [false, true] {
        let (mut outer, mut inner, mut v) = (true, true, 0.5_f64);
        let mut causes = Vec::new();
        let mut build = |ui: &mut Ui| {
            let mut cx = Cx::new(ui);
            let rule = Dismiss::new();
            let _ = cx.run("knob", &DragValue::vertical(), &mut v);
            // The first frame opens outer, then inner; after that the order may flip.
            let flip = inner_first && cx.ui().rect("inner").is_some();
            for turn in 0..2 {
                let hit = if (turn == 0) == flip {
                    cx.dismiss("inner", &[], &rule, &mut inner)
                } else {
                    cx.dismiss("outer", &[], &rule, &mut outer)
                };
                causes.extend(hit.map(|c| (c, outer, inner)));
            }
            let mut layers = vec![pad("base")];
            if outer {
                layers.push(
                    col([pad("knob")])
                        .pad(30.0)
                        .id("outer")
                        .overlay_at(150.0, 20.0),
                );
            }
            if inner {
                layers.push(pad("inner").overlay_at(20.0, 150.0));
            }
            stack(layers)
        };
        let mut h = Host::new(&mut build);
        let knob = h.centre("knob");
        h.press(knob, &mut build);
        h.release(knob, &mut build);
        // That press was outside `inner` but inside `outer`.
        // Far enough from the last press not to pair with it as a double click.
        let grab = Vec2::new(knob.x + 20.0, knob.y);
        h.press(grab, &mut build);
        h.go(Vec2::new(grab.x, grab.y - 20.0), &mut build);
        h.key(Key::Escape, "", &mut build);
        h.release(knob, &mut build);
        h.key(Key::Enter, "", &mut build);
        h.key(Key::Escape, "", &mut build);
        h.key(Key::Escape, "", &mut build);
        drop(build);
        assert_eq!(
            causes,
            [
                (DismissCause::Outside, true, false),
                (DismissCause::Escape, false, false),
            ],
            "the drag's Escape closed no layer"
        );
        assert_eq!(v, 0.5);
    }
}

#[test]
fn two_open_layers_take_two_escapes_and_a_locked_one_shields_those_below() {
    let (mut a, mut b, mut lock) = (true, true, false);
    let mut build = |ui: &mut Ui, locked: bool| {
        let mut cx = Cx::new(ui);
        let _ = cx.dismiss("a", &[], &Dismiss::new(), &mut a);
        let _ = cx.dismiss("b", &["opener"], &Dismiss::new(), &mut b);
        lock = locked;
        let _ = cx.dismiss("lock", &[], &Dismiss::locked(), &mut lock);
        let mut els = vec![pad("opener")];
        for (id, open) in [("a", a), ("b", b), ("lock", lock)] {
            if open {
                els.push(pad(id));
            }
        }
        (row(els), (a, b))
    };
    let mut locked = true;
    let mut seen = (true, true);
    let mut frame = |ui: &mut Ui, locked: bool| {
        let (el, open) = build(ui, locked);
        seen = open;
        el
    };
    let mut h = Host::new(&mut |ui| frame(ui, locked));
    h.key(Key::Escape, "", &mut |ui| frame(ui, locked));
    locked = false;
    h.key(Key::Space, "", &mut |ui| frame(ui, locked));
    let opener = h.centre("opener");
    h.click(opener, &mut |ui| frame(ui, locked));
    let mut after = Vec::new();
    for _ in 0..3 {
        h.key(Key::Escape, "", &mut |ui| {
            let (el, open) = build(ui, false);
            after.push(open);
            el
        });
    }
    assert_eq!(after, [(true, false), (false, false), (false, false)]);
}

#[test]
fn press_reports_clicks_on_the_element_and_a_menu_click_beside_it() {
    let mut out: Vec<PressOut> = Vec::new();
    let mut ring = false;
    let mut build = |ui: &mut Ui| {
        let action = Cx::new(ui).press("go", &Press::new().hold(0.2));
        ring = action.focus_ring;
        out.extend(action.out);
        row([pad("go"), pad("other")])
    };
    let mut h = Host::new(&mut build);
    let (go, other) = (h.centre("go"), h.centre("other"));
    h.click(go, &mut build);
    h.click(go, &mut build);
    h.press(go, &mut build);
    h.release(other, &mut build);
    h.button(Button::Secondary, true, go, &mut build);
    h.button(Button::Secondary, false, go, &mut build);
    h.button(Button::Secondary, true, other, &mut build);
    h.button(Button::Secondary, false, other, &mut build);
    // A hold asks for frames until it fires, then stops.
    h.press(go, &mut build);
    let mut frames = 0;
    while h.bench.ui.is_animating() {
        frames += 1;
        assert!(frames < 60, "the hold never fired");
        h.go(go, &mut build);
    }
    h.release(go, &mut build);
    h.key(Key::Tab, "", &mut build);
    h.key(Key::Tab, "", &mut build);
    h.key(Key::Space, " ", &mut build);
    drop(build);
    let want = [
        PressOut::Click,
        PressOut::DoubleClick,
        PressOut::SecondaryClick,
        PressOut::Hold,
        PressOut::Click,
    ];
    assert_eq!(out, want);
    assert!(ring);
}

#[test]
fn inline_edit_takes_typed_text_only_while_open() {
    let mut name = "Old".to_owned();
    let mut commits = Vec::new();
    let mut build = |ui: &mut Ui| {
        let mut cx = Cx::new(ui);
        let action = cx.run("name", &InlineEdit::new(), &mut name);
        commits.extend(action.commits().map(|(a, b)| (a.clone(), b.clone())));
        let role = if action.open { "textbox" } else { "button" };
        row([pad("name").a11y(A11y::new("Name", role)), pad("other")])
    };
    let mut h = Host::new(&mut build);
    let (p, other) = (h.centre("name"), h.centre("other"));
    h.click(p, &mut build);
    h.key(Key::Char('q'), "q", &mut build);
    h.click(p, &mut build);
    h.click(p, &mut build);
    h.key(Key::Char('N'), "N", &mut build);
    h.key(Key::Char('o'), "o", &mut build);
    h.key(Key::Escape, "", &mut build);
    // Again, and click away: that commits.
    h.click(p, &mut build);
    h.click(p, &mut build);
    h.key(Key::Char('N'), "N", &mut build);
    h.click(other, &mut build);
    drop(build);
    assert_eq!(commits, [("Old".to_owned(), "N".to_owned())]);
    assert_eq!(name, "N");
}

#[test]
fn lists_payloads_boxes_and_views_work_through_element_ids() {
    let ids = ["r0", "r1", "r2"].map(Id::of);
    let mut order = vec!['a', 'b', 'c'];
    let mut landed = None;
    let mut picked = BTreeSet::from([9_usize]);
    let mut knot = Point::new(0.5, 0.5);
    let mut view = View::default();
    let mut build = |ui: &mut Ui| {
        let mut cx = Cx::new(ui);
        let slots = cx.rects(&ids);
        let list = Target::new("list").handles(&ids);
        for e in cx.run(list, &Reorder::vertical(&slots), &mut ()).out {
            if let Edit::Commit { before, after } = e {
                morf_kit::behavior::move_item(&mut order, before, after);
            }
        }
        let zones = cx.zones(&[Id::of("sink")]);
        for e in cx.run("source", &DragDrop::new(&7_u8, &zones), &mut ()).out {
            if let Edit::Commit { after, .. } = e {
                landed = Some(after);
            }
        }
        let items: Vec<(usize, Rect)> = slots.iter().copied().enumerate().collect();
        let _ = cx.run("floor", &Marquee::new(&items), &mut picked);
        let node = Target::new("knot").area("plot");
        let _ = cx.run(node, &DragPoint::new(Span::UNIT, Span::UNIT), &mut knot);
        let _ = cx.run("plot", &PanZoom::new(View::default()), &mut view);
        let rows = ids.map(|id| block(60.0, 30.0).id(id));
        row([
            col([col(rows).id("list"), block(60.0, 100.0).id("floor")]),
            block(50.0, 50.0).id("source"),
            block(50.0, 50.0).id("sink"),
            stack([block(200.0, 100.0), block(20.0, 20.0).id("knot")]).id("plot"),
        ])
    };
    let mut h = Host::new(&mut build);
    let drag = |h: &mut Host, b, from, to, build: &mut dyn FnMut(&mut Ui) -> El| {
        h.go(from, build);
        h.button(b, true, from, build);
        h.go(to, build);
        h.button(b, false, to, build);
    };
    let primary = Button::Primary;
    let (r0, r2) = (h.centre("r0"), h.centre("r2"));
    drag(&mut h, primary, r0, r2, &mut build);
    let (source, sink) = (h.centre("source"), h.centre("sink"));
    drag(&mut h, primary, source, sink, &mut build);
    let floor = h.centre("floor");
    drag(&mut h, primary, floor, r2, &mut build);
    let (k, plot) = (h.centre("knot"), h.bench.rect("plot"));
    let moved = Vec2::new(k.x + 50.0, k.y - 10.0);
    drag(&mut h, primary, k, moved, &mut build);
    // The wheel over the knot is the plot's too, and a middle drag starting on it pans.
    h.go(k, &mut build);
    h.send(
        |i| i.wheel(Vec2::new(0.0, -80.0), Mods::default()),
        &mut build,
    );
    drag(&mut h, Button::Middle, moved, k, &mut build);
    assert!(h.input.buttons == Buttons::default());
    drop(build);
    assert_eq!(order, ['b', 'c', 'a']);
    let want = Carry {
        payload: 7,
        over: Some(Id::of("sink")),
    };
    assert_eq!(landed, Some(want));
    assert_eq!(picked, BTreeSet::from([2]));
    let want = (0.5 + 50.0 / plot.w, 0.5 + 10.0 / plot.h);
    let off = (knot.x - f64::from(want.0), knot.y - f64::from(want.1));
    assert!(
        off.0.abs() < 1e-6 && off.1.abs() < 1e-6,
        "{knot:?} in {plot:?}"
    );
    assert!(view.x.len() < 1.0 && view.x.lo > 0.0, "{view:?}");
}

#[test]
fn a_mapped_bind_cancels_to_the_model_value_its_mapping_cannot_reach() {
    // A mapping that rounds to whole Hz: only a kept copy can restore 440.37.
    let mut hz = 440.37_f64;
    let mut edits = Vec::new();
    let mut build =
        |ui: &mut Ui| {
            let action = Bind::new(&mut hz, |hz| hz / 1000.0, |n: &f64| (n * 1000.0).round())
                .drive(&mut Cx::new(ui), "hz", &DragValue::horizontal());
            edits.extend(action.out);
            col([pad("hz")])
        };
    let mut h = Host::new(&mut build);
    let p = h.centre("hz");
    let right = Vec2::new(p.x + 10.0, p.y);
    h.press(p, &mut build);
    h.go(right, &mut build);
    h.key(Key::Escape, "", &mut build);
    h.release(right, &mut build);
    h.press(p, &mut build);
    h.go(right, &mut build);
    h.release(right, &mut build);
    drop(build);
    let begin = Edit::Begin { before: 440.37 };
    let preview = Edit::Preview { value: 540.0 };
    assert_eq!(
        edits,
        [
            begin,
            preview,
            Edit::Cancel { restore: 440.37 },
            begin,
            preview,
            Edit::Commit {
                before: 440.37,
                after: 540.0
            },
        ]
    );
    assert_eq!(hz, 540.0);
}

#[test]
fn non_primary_escape_cancels_pan_zoom_and_inline_edit_on_real_ui() {
    // Middle-drag PanZoom and focused InlineEdit both live in slot.other and must cancel on Escape.
    let mut view = View::default();
    let mut label = String::from("Kick");
    let mut pan_edits = Vec::new();
    let mut text_edits = Vec::new();
    let mut views = Vec::new();
    let mut build = |ui: &mut Ui| {
        let mut cx = Cx::new(ui);
        let p = cx.run("plot", &PanZoom::new(View::default()), &mut view);
        pan_edits.extend(p.out);
        let t = cx.run("title", &InlineEdit::new(), &mut label);
        text_edits.extend(t.out);
        views.push(view);
        row([pad("plot"), pad("title")])
    };
    let mut h = Host::new(&mut build);
    // 1. Zoom in first so pan has room, then middle-drag + Escape.
    let pc = h.centre("plot");
    h.go(pc, &mut build);
    h.send(
        |i| i.wheel(Vec2::new(0.0, -80.0), Mods::default()),
        &mut build,
    );
    h.button(Button::Middle, true, pc, &mut build);
    let shifted = Vec2::new(pc.x + 25.0, pc.y);
    h.go(shifted, &mut build);
    h.key(Key::Escape, "", &mut build);
    h.button(Button::Middle, false, shifted, &mut build);

    // 2. Double-click title to enter InlineEdit, type text, press Escape -> restores "Kick".
    let tc = h.centre("title");
    h.click(tc, &mut build);
    h.click(tc, &mut build);
    h.key(Key::Char('X'), "X", &mut build);
    h.key(Key::Escape, "", &mut build);
    drop(build);
    let zoomed = views[2];
    let panned = views[4];
    let after_esc = views[5];
    let after_rel = views[6];
    assert!(zoomed.x.len() < 1.0);
    assert_ne!(panned, zoomed);
    assert_eq!(after_esc, zoomed, "Escape must restore PanZoom view");
    assert_eq!(after_rel, zoomed, "MMB release after Escape stays restored");
    assert_eq!(label, "Kick");
    assert!(
        pan_edits.iter().any(|e| matches!(e, Edit::Cancel { .. })),
        "PanZoom must emit Cancel on Escape: {pan_edits:?}"
    );
    assert!(
        text_edits.iter().any(|e| matches!(e, Edit::Cancel { .. })),
        "InlineEdit must emit Cancel on Escape: {text_edits:?}"
    );
}

#[test]
fn stale_focused_slot_clears_when_focus_moves_away() {
    // Regression: router.touched must include slots that held state last frame so losing focus
    // drops DragValue's Focus state instead of leaving it sticky.
    let mut a = Recorder::new("a", 0.5);
    let mut b = Recorder::new("b", 0.5);
    let mut a_hist = Vec::new();
    let mut build = |ui: &mut Ui| {
        let mut cx = Cx::new(ui);
        let _ = cx.value(&mut a, &DragValue::vertical());
        let _ = cx.value(&mut b, &DragValue::vertical());
        a_hist.push(a.norm);
        row([pad("a"), pad("b")])
    };
    let mut h = Host::new(&mut build);
    h.click(h.centre("a"), &mut build);
    h.key(Key::Up, "", &mut build);
    // Focus moves to b; Up must now move ONLY b and a's state must be cleared.
    h.click(h.centre("b"), &mut build);
    h.key(Key::Up, "", &mut build);
    drop(build);
    let a_after_up = a_hist[4];
    assert!(a_after_up > 0.5);
    assert_eq!(a.norm, a_after_up);
    assert!(b.norm > 0.5);
}

#[test]
fn shortcut_modified_arrows_and_home_do_not_step_drag_value_or_point() {
    // Regression: Ctrl/Cmd/Alt + Arrow/Home/End must pass through to global shortcuts.
    let mut v = Recorder::new("gain", 0.5);
    let mut pt = Point::new(0.5, 0.5);
    let mut build = |ui: &mut Ui| {
        let mut cx = Cx::new(ui);
        let _ = cx.value(&mut v, &DragValue::vertical());
        let _ = cx.run("xy", &DragPoint::new(Span::UNIT, Span::UNIT), &mut pt);
        row([pad("gain"), pad("xy")])
    };
    let mut h = Host::new(&mut build);
    let ctrl = Mods {
        ctrl: true,
        ..Mods::default()
    };
    h.click(h.centre("gain"), &mut build);
    h.send(
        |i| i.key(Some(Key::Up), String::new(), ctrl, None),
        &mut build,
    );
    h.send(
        |i| i.key(Some(Key::Home), String::new(), ctrl, None),
        &mut build,
    );
    h.click(h.centre("xy"), &mut build);
    h.send(
        |i| i.key(Some(Key::Right), String::new(), ctrl, None),
        &mut build,
    );
    drop(build);
    assert_eq!(v.norm, 0.5, "Ctrl+Arrow/Home must not move DragValue");
    assert_eq!(
        pt,
        Point::new(0.5, 0.5),
        "Ctrl+Arrow must not move DragPoint"
    );
}

//! Gesture traces for every behaviour, fed as pure events. The oracles are the `Edit` contract
//! (one close per `Begin`, exact restore) and geometry worked out from the inputs.

use std::collections::BTreeSet;

use morf::prelude::{Button, DRAG_THRESHOLD, FINE_DRAG, Key, KeyPress, Mods, Rect, Vec2};
use morf_kit::behavior::{
    Behavior, BehaviorState, Dismiss, DismissCause, DragInfo, DragMode, DragPoint, DragValue, Edit,
    Event, Geometry, InlineEdit, Marquee, PanZoom, Point, Press, PressOut, Reorder, Span, View,
    move_item,
};

const NONE: Mods = Mods {
    shift: false,
    ctrl: false,
    alt: false,
    meta: false,
};
const SHIFT: Mods = Mods {
    shift: true,
    ..NONE
};
const CTRL: Mods = Mods { ctrl: true, ..NONE };
const CMD: Mods = Mods {
    ctrl: !cfg!(target_os = "macos"),
    meta: cfg!(target_os = "macos"),
    ..NONE
};
const ALT: Mods = Mods { alt: true, ..NONE };
const ESC: Event<'static> = Event::key(Key::Escape);
const G: Geometry = Geometry::new(Rect::new(10.0, 20.0, 200.0, 100.0));

fn at(x: f32, y: f32) -> Vec2 {
    Vec2::new(x, y)
}
fn down(p: Vec2) -> Event<'static> {
    Event::press(p, Button::Primary, 1, NONE)
}
fn double(p: Vec2) -> Event<'static> {
    Event::press(p, Button::Primary, 2, NONE)
}
fn to(p: Vec2) -> Event<'static> {
    Event::Move { pos: p, mods: NONE }
}
fn up(p: Vec2) -> Event<'static> {
    Event::Release {
        pos: p,
        button: Button::Primary,
        over: true,
        mods: NONE,
    }
}
fn wheel(p: Vec2, dy: f32, mods: Mods) -> Event<'static> {
    Event::Wheel {
        pos: p,
        delta: at(0.0, dy),
        mods,
    }
}

/// Feeds a whole trace and returns every output.
fn trace<B: Behavior>(
    s: &mut BehaviorState<B>,
    b: &B,
    v: &mut B::Value,
    events: &[Event<'_>],
) -> Vec<B::Out> {
    events
        .iter()
        .flat_map(|e| s.feed(b, v, e, &G).out)
        .collect()
}

/// One close per `Begin`, nothing outside a bracket, and each close names the `Begin`'s value.
/// Returns whether a transaction is still open.
fn balanced<T: PartialEq + std::fmt::Debug>(edits: &[Edit<T>]) -> bool {
    let (mut open, mut live) = (None, None);
    for e in edits {
        match e {
            Edit::Begin { before } => {
                assert!(open.is_none(), "nested Begin in {edits:?}");
                (open, live) = (Some(before), Some(before));
            }
            Edit::Preview { value } => {
                assert!(open.is_some(), "stray Preview in {edits:?}");
                live = Some(value);
            }
            Edit::Commit { before, after } => {
                assert_eq!((open.take(), live), (Some(before), Some(after)));
            }
            Edit::Cancel { restore } => assert_eq!(open.take(), Some(restore)),
        }
    }
    open.is_some()
}

#[test]
fn escape_and_lost_capture_restore_the_exact_value_in_every_editing_behaviour() {
    fn check<B: Behavior<Out = Edit<T>>, T: PartialEq + std::fmt::Debug>(
        b: &B,
        start: B::Value,
        opening: &[Event<'_>],
    ) where
        B::Value: Clone + PartialEq + std::fmt::Debug,
    {
        for end in [ESC, Event::Lost] {
            let (mut s, mut v) = (BehaviorState::<B>::default(), start.clone());
            let mut out = trace(&mut s, b, &mut v, opening);
            assert!(s.is_open() && balanced(&out), "gesture is open: {out:?}");
            assert!(out.iter().any(|e| matches!(e, Edit::Preview { .. })));
            let last = s.feed(b, &mut v, &end, &G);
            assert!(last.consumed && matches!(last.out[..], [Edit::Cancel { .. }]));
            out.extend(last.out);
            assert!(!balanced(&out) && !s.is_open());
            assert_eq!(v, start, "the model holds its old value exactly");
            // The rest of the physical gesture lands on nothing.
            let rest = trace(
                &mut s,
                b,
                &mut v,
                &[to(at(0.0, 0.0)), up(at(0.0, 0.0)), ESC],
            );
            assert!(rest.is_empty() && v == start);
        }
    }
    let (a, b) = (at(50.0, 50.0), at(90.0, 80.0));
    let drag = [down(a), to(b)];
    // A value no slider position rounds back to.
    check(&DragValue::vertical(), 0.1 + 0.2, &drag);
    check(&DragValue::horizontal().steps(4), 0.123_456_789, &drag);
    check(&DragValue::circular(), 0.3, &drag);
    let unit = Span::UNIT;
    check(
        &DragPoint::new(unit, unit),
        Point::new(0.3, 1.0 / 3.0),
        &drag,
    );
    let items = [
        (1_u8, Rect::new(60.0, 60.0, 10.0, 10.0)),
        (2, Rect::default()),
    ];
    check(&Marquee::new(&items), BTreeSet::from([2_u8, 9]), &drag);
    let slots = [
        Rect::new(10.0, 20.0, 60.0, 100.0),
        Rect::new(70.0, 20.0, 30.0, 100.0),
    ];
    check(
        &Reorder::horizontal(&slots),
        (),
        &[down(a), to(at(110.0, 50.0))],
    );
    let view = View::new(Span::new(0.2, 0.3), Span::new(0.4, 0.7));
    let grab = Event::press(a, Button::Primary, 1, ALT);
    check(&PanZoom::new(View::default()), view, &[grab, to(b)]);
    let typed = [double(a), Event::Text("x")];
    check(&InlineEdit::new(), "naïve".to_owned(), &typed);
}

#[test]
fn drag_value_travel_fine_reset_steps_and_wheel() {
    let b = DragValue::vertical().default(0.25);
    let (mut s, mut v) = (BehaviorState::default(), 0.5);
    let p = at(50.0, 70.0);
    let px = 20.0;
    let share = f64::from(px / G.rect.h);
    let near = |a: f64, b: f64| assert!((a - b).abs() < 1e-6, "{a} is not {b}");

    // Shift scales only the stretch moved under it, and neither edge of Shift jumps.
    trace(&mut s, &b, &mut v, &[down(p), to(at(p.x, p.y - px))]);
    near(v, 0.5 + share);
    let held = v;
    let still = Event::Move {
        pos: at(p.x, p.y - px),
        mods: SHIFT,
    };
    trace(&mut s, &b, &mut v, &[still]);
    assert_eq!(v, held);
    let fine = Event::Move {
        pos: at(p.x, p.y - 2.0 * px),
        mods: SHIFT,
    };
    trace(&mut s, &b, &mut v, &[fine]);
    near(v, 0.5 + share + share * f64::from(FINE_DRAG));
    let after_fine = v;
    let out = trace(&mut s, &b, &mut v, &[up(p)]);
    let commit = Edit::Commit {
        before: 0.5,
        after: after_fine,
    };
    assert_eq!(out, [commit]);
    assert_eq!(out[0].committed(), Some((&0.5, &after_fine)));

    // Double click and Alt-click reset as one whole edit, and the rest of the press is inert.
    for reset in [double(p), Event::press(p, Button::Primary, 1, ALT)] {
        v = 0.9;
        let out = trace(&mut s, &b, &mut v, &[reset, to(at(p.x, 0.0)), up(p)]);
        let whole = [
            Edit::Begin { before: 0.9 },
            Edit::Preview { value: 0.25 },
            Edit::Commit {
                before: 0.9,
                after: 0.25,
            },
        ];
        assert_eq!(out, whole);
        assert_eq!(v, 0.25);
    }

    // A press that moves nothing closes with no undo step.
    let out = trace(&mut s, &b, &mut v, &[down(p), up(p)]);
    assert!(!balanced(&out) && out.iter().all(|e| e.committed().is_none()));

    // Wheel up raises; Shift is finer by the same factor as a drag.
    let (mut coarse, mut small) = (0.5, 0.5);
    let notch = -Event::WHEEL_NOTCH;
    trace(&mut s, &b, &mut coarse, &[wheel(p, notch, NONE)]);
    trace(&mut s, &b, &mut small, &[wheel(p, notch, SHIFT)]);
    assert!(coarse > 0.5);
    near((small - 0.5) / (coarse - 0.5), f64::from(FINE_DRAG));

    // A stepped value lands on its grid and gathers small wheel deltas into whole steps.
    let stepped = DragValue::vertical().steps(4);
    let (mut s, mut v) = (BehaviorState::default(), 0.5);
    let quarter = [wheel(p, notch / 4.0, NONE); 3];
    assert!(trace(&mut s, &stepped, &mut v, &quarter).is_empty());
    trace(&mut s, &stepped, &mut v, &quarter[..1]);
    assert_eq!(v, 0.75);
    trace(&mut s, &stepped, &mut v, &[Event::key(Key::Down)]);
    assert_eq!(v, 0.5);
}

#[test]
fn drag_value_circular_follows_the_angle_across_the_seam_and_the_hub() {
    let b = DragValue::circular();
    let c = at(G.rect.x + G.rect.w / 2.0, G.rect.y + G.rect.h / 2.0);
    let on = |deg: f32| {
        let (sin, cos) = deg.to_radians().sin_cos();
        at(c.x + 40.0 * cos, c.y + 40.0 * sin)
    };
    // Across the ±180° seam, clockwise on screen: 27° of 270° is a tenth.
    let (mut s, mut v) = (BehaviorState::default(), 0.5);
    trace(&mut s, &b, &mut v, &[down(on(170.0)), to(on(197.0))]);
    assert!((v - 0.6).abs() < 1e-5, "{v}");
    // Through the centre there is no angle, so nothing moves until the pointer is out again.
    let held = v;
    trace(&mut s, &b, &mut v, &[to(c), to(on(10.0))]);
    assert_eq!(v, held);
    trace(&mut s, &b, &mut v, &[to(on(37.0))]);
    assert!((v - 0.7).abs() < 1e-5, "{v}");
}

#[test]
fn drag_value_jump_puts_the_track_under_the_pointer() {
    let b = DragValue::horizontal().jump();
    let (mut s, mut v) = (BehaviorState::default(), 0.9);
    let frac = 0.25;
    let p = at(G.rect.x + G.rect.w * frac, 50.0);
    let out = trace(&mut s, &b, &mut v, &[down(p), ESC]);
    assert_eq!(
        out,
        [
            Edit::Begin { before: 0.9 },
            Edit::Preview {
                value: f64::from(frac)
            },
            Edit::Cancel { restore: 0.9 },
        ]
    );
    assert_eq!(v, 0.9);
}

#[test]
fn drag_value_stationary_modifier_immediately_snaps_unsnaps_and_reports_drag_info() {
    use morf_kit::snap::{SnapGrid, SnapMode, SnapSpec, snap_norm};

    let spec = SnapSpec::new(SnapGrid::LinearDivisions(4)).detents(&[0.5][..]);
    let snap_fn = |norm: f64, mods: Mods| {
        let out = snap_norm(norm, |n| n, |p| p, &spec, mods.command(), mods.alt);
        (out.mode != SnapMode::Free).then_some(out.norm)
    };
    let b = DragValue::vertical().throw(100.0).snap(&snap_fn);
    let (mut s, mut v) = (BehaviorState::<DragValue>::default(), 0.20);
    let p = at(50.0, 70.0);

    assert_eq!(s.drag_info(), None);

    // Drag up 11 px -> raw grip = 0.31 (free, between 0.25 and 0.50).
    let moved_pos = at(p.x, p.y - 11.0);
    trace(&mut s, &b, &mut v, &[down(p), to(moved_pos)]);
    assert!((v - 0.31).abs() < 1e-6, "free drag expected 0.31, got {v}");
    assert_eq!(
        s.drag_info(),
        Some(DragInfo {
            live: v,
            anchor: 0.20,
            mode: DragMode::Normal,
            at_detent: false,
        })
    );

    // Hold Command/Ctrl WITHOUT moving the pointer -> immediately snaps to nearest 1/4 grid (0.25).
    let out_ctrl = trace(
        &mut s,
        &b,
        &mut v,
        &[Event::Move {
            pos: moved_pos,
            mods: CMD,
        }],
    );
    assert_eq!(out_ctrl, [Edit::Preview { value: 0.25 }]);
    assert_eq!(v, 0.25);
    assert_eq!(
        s.drag_info(),
        Some(DragInfo {
            live: 0.25,
            anchor: 0.20,
            mode: DragMode::CoarseSnap,
            at_detent: false,
        })
    );

    // Release Ctrl WITHOUT moving -> immediately returns to unrounded 0.31.
    let out_free = trace(&mut s, &b, &mut v, &[to(moved_pos)]);
    assert_eq!(out_free.len(), 1);
    assert!(
        (v - 0.31).abs() < 1e-6,
        "release Ctrl expected 0.31, got {v}"
    );

    // Drag into the 0.50 detent capture zone (raw = 0.49 -> captured to 0.50).
    let detent_pos = at(p.x, p.y - 29.0);
    trace(&mut s, &b, &mut v, &[to(detent_pos)]);
    assert_eq!(v, 0.50);
    assert_eq!(
        s.drag_info(),
        Some(DragInfo {
            live: 0.50,
            anchor: 0.20,
            mode: DragMode::Normal,
            at_detent: true,
        })
    );

    // Hold Alt WITHOUT moving -> immediately bypasses detent back to 0.49.
    let out_alt = trace(
        &mut s,
        &b,
        &mut v,
        &[Event::Move {
            pos: detent_pos,
            mods: ALT,
        }],
    );
    assert_eq!(out_alt.len(), 1);
    assert!((v - 0.49).abs() < 1e-6, "Alt bypass expected 0.49, got {v}");
    assert_eq!(
        s.drag_info(),
        Some(DragInfo {
            live: v,
            anchor: 0.20,
            mode: DragMode::FreeBypass,
            at_detent: false,
        })
    );

    // Shift reports DragMode::Fine.
    trace(
        &mut s,
        &b,
        &mut v,
        &[Event::Move {
            pos: detent_pos,
            mods: SHIFT,
        }],
    );
    assert_eq!(s.drag_info().map(|i| i.mode), Some(DragMode::Fine));

    trace(&mut s, &b, &mut v, &[up(detent_pos)]);
    assert_eq!(s.drag_info(), None);

    // Regression: pressing at 0.48 (inside 0.50's capture radius, not on the detent) must NOT
    // report at_detent=true, and holding stationary Shift must update mode=Fine WITHOUT jumping
    // from 0.48 to 0.50.
    let mut v_near = 0.48;
    trace(&mut s, &b, &mut v_near, &[down(p)]);
    assert_eq!(
        s.drag_info(),
        Some(DragInfo {
            live: 0.48,
            anchor: 0.48,
            mode: DragMode::Normal,
            at_detent: false,
        })
    );
    let shift_out = trace(
        &mut s,
        &b,
        &mut v_near,
        &[Event::Move {
            pos: p,
            mods: SHIFT,
        }],
    );
    assert!(
        shift_out.is_empty(),
        "stationary Shift must not jump to detent"
    );
    assert_eq!(v_near, 0.48);
    assert_eq!(
        s.drag_info(),
        Some(DragInfo {
            live: 0.48,
            anchor: 0.48,
            mode: DragMode::Fine,
            at_detent: false,
        })
    );
    trace(&mut s, &b, &mut v_near, &[up(p)]);
}

#[test]
fn drag_value_page_up_and_page_down_coarse_step() {
    let b = DragValue::vertical();
    let (mut s, mut v) = (BehaviorState::default(), 0.5);

    // Default page_step = 4 * 0.05 = 0.20.
    let out = trace(&mut s, &b, &mut v, &[Event::key(Key::PageUp)]);
    assert!(!balanced(&out));
    assert!((v - 0.7).abs() < 1e-9, "PageUp expected 0.7, got {v}");

    trace(&mut s, &b, &mut v, &[Event::key(Key::PageDown)]);
    assert!((v - 0.5).abs() < 1e-9, "PageDown expected 0.5, got {v}");

    // Custom page_step overrides default.
    let custom = DragValue::vertical().page_step(0.25);
    trace(&mut s, &custom, &mut v, &[Event::key(Key::PageUp)]);
    assert!(
        (v - 0.75).abs() < 1e-9,
        "custom PageUp expected 0.75, got {v}"
    );

    // Stepped control moves 4 discrete steps per PageUp/PageDown.
    let stepped = DragValue::vertical().steps(16);
    let mut sv = 0.25;
    trace(&mut s, &stepped, &mut sv, &[Event::key(Key::PageUp)]);
    assert!(
        (sv - 0.5).abs() < 1e-9,
        "stepped PageUp expected 0.5, got {sv}"
    );
    trace(&mut s, &stepped, &mut sv, &[Event::key(Key::PageDown)]);
    assert!(
        (sv - 0.25).abs() < 1e-9,
        "stepped PageDown expected 0.25, got {sv}"
    );
}

#[test]
fn drag_value_threshold_defers_begin_sanitizes_bounds_and_clears_on_cancel() {
    let p = at(50.0, 50.0);

    // 1. Default `threshold(0.0)` and non-finite/negative thresholds sanitize to 0.0 and emit
    // `Begin` immediately on press.
    for px in [0.0_f32, -5.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let b = DragValue::vertical().threshold(px);
        let (mut s, mut v) = (BehaviorState::default(), 0.5);
        let out = trace(&mut s, &b, &mut v, &[down(p)]);
        assert_eq!(
            out,
            vec![Edit::Begin { before: 0.5 }],
            "threshold({px:?}) must emit Begin on press"
        );
        assert!(DragValue::is_open(&s));
    }

    // 2. `threshold(4.0)` stationary click (and sub-threshold jitter <= 4px) emits zero edits and
    // disarms cleanly on release.
    {
        let b = DragValue::vertical().threshold(4.0);
        let (mut s, mut v) = (BehaviorState::default(), 0.5);
        let out = trace(
            &mut s,
            &b,
            &mut v,
            &[down(p), to(at(p.x, p.y - 3.5)), up(at(p.x, p.y - 3.5))],
        );
        assert!(
            out.is_empty(),
            "stationary/sub-threshold click must emit zero edits, got {out:?}"
        );
        assert!(!DragValue::is_open(&s));
        assert!(s.live().is_none());
        assert_eq!(v, 0.5);
    }

    // 3. Armed state clears cleanly with zero Cancel/Commit on Escape, Lost, and `enabled(false)`.
    for cancel_case in [0_u8, 1, 2] {
        let b = DragValue::vertical().threshold(4.0);
        let (mut s, mut v) = (BehaviorState::default(), 0.5);
        let press_out = trace(&mut s, &b, &mut v, &[down(p)]);
        assert!(press_out.is_empty());
        assert!(DragValue::is_open(&s), "armed must report open to router");
        assert!(s.live().is_none(), "armed must not report live drag yet");
        let cancel_out = match cancel_case {
            0 => trace(&mut s, &b, &mut v, &[Event::key(Key::Escape)]),
            1 => trace(&mut s, &b, &mut v, &[Event::Lost]),
            _ => trace(&mut s, &b.enabled(false), &mut v, &[to(at(p.x, p.y - 1.0))]),
        };
        assert!(
            cancel_out.is_empty(),
            "armed cancel case {cancel_case} must emit zero Cancel/Commit, got {cancel_out:?}"
        );
        assert!(
            !DragValue::is_open(&s),
            "armed cancel case {cancel_case} must disarm"
        );
    }

    // 4. Crossing `threshold(4.0)` opens the transaction, resets stale `at_detent`, and commits on release.
    {
        let detent = |n: f64, _m: Mods| ((n - 0.5).abs() < 0.03).then_some(0.5);
        let b = DragValue::vertical()
            .throw(100.0)
            .threshold(4.0)
            .snap(&detent);
        let (mut s, mut v) = (BehaviorState::default(), 0.5);
        // First drag onto detent so `at_detent` becomes true.
        trace(
            &mut s,
            &b,
            &mut v,
            &[down(p), to(at(p.x, p.y - 5.0)), up(p)],
        );
        // Now start away from detent and cross threshold without moving onto a detent.
        v = 0.2;
        let out = trace(&mut s, &b, &mut v, &[down(p), to(at(p.x, p.y - 10.0))]);
        assert!(matches!(out.first(), Some(Edit::Begin { .. })));
        assert_eq!(s.drag_info().map(|i| i.at_detent), Some(false));
        let end_out = trace(&mut s, &b, &mut v, &[up(at(p.x, p.y - 10.0))]);
        assert!(matches!(end_out.as_slice(), [Edit::Commit { .. }]));
        assert!(!DragValue::is_open(&s));
    }
}

#[test]
fn drag_point_maps_the_plot_holds_bounds_locks_an_axis_and_snaps() {
    let (x, y) = (Span::new(-10.0, 10.0), Span::new(0.0, 4.0));
    let b = DragPoint::new(x, y);
    let start = Point::new(0.0, 1.0);
    let p = at(100.0, 60.0);
    let (mut s, mut v) = (BehaviorState::default(), start);
    let (dx, dy) = (30.0, -10.0);
    trace(&mut s, &b, &mut v, &[down(p), to(at(p.x + dx, p.y + dy))]);
    let want = Point::new(
        start.x + f64::from(dx / G.rect.w) * x.len(),
        start.y - f64::from(dy / G.rect.h) * y.len(),
    );
    assert!((v.x - want.x).abs() < 1e-6 && (v.y - want.y).abs() < 1e-6);
    // Shift mid-drag puts the lesser axis back exactly.
    let locked = Event::Move {
        pos: at(p.x + dx, p.y + dy),
        mods: SHIFT,
    };
    trace(&mut s, &b, &mut v, &[locked]);
    assert_eq!((v.x, v.y), (want.x, start.y));
    // Far outside holds at the corner; coming back to the press gives the start exactly.
    trace(&mut s, &b, &mut v, &[to(at(1e6, -1e6))]);
    assert_eq!((v.x, v.y), (x.hi, y.hi));
    trace(&mut s, &b, &mut v, &[to(p), up(p)]);
    assert_eq!(v, start);

    // A snap keeps to the bounds, and a snap that answers NaN is not used.
    let grid = |p: Point| Point::new((p.x / 3.0).round() * 3.0, p.y);
    let b = DragPoint::new(x, y).snap(&grid);
    let mut v = start;
    trace(&mut s, &b, &mut v, &[down(p), to(at(p.x + 32.0, p.y))]);
    assert_eq!(v.x, 3.0);
    trace(&mut s, &b, &mut v, &[to(at(1e6, p.y)), up(p)]);
    assert_eq!(v.x, 9.0, "the last grid line inside the bounds");
    // An arrow leaves the grid line even though one nudge is smaller than the grid.
    trace(&mut s, &b, &mut v, &[Event::key(Key::Left)]);
    assert_eq!(v.x, 6.0);
    let bad = |_: Point| Point::new(f64::NAN, 0.0);
    let b = DragPoint::new(x, y).snap(&bad);
    let mut v = start;
    trace(&mut s, &b, &mut v, &[down(p), to(at(p.x + dx, p.y))]);
    assert!((v.x - want.x).abs() < 1e-6);
}

#[test]
fn marquee_replaces_adds_toggles_and_a_plain_click_clears() {
    let cell = |k: u8| {
        let x = 20.0 + 40.0 * f32::from(k);
        (k, Rect::new(x, 40.0, 20.0, 20.0))
    };
    let items: Vec<_> = (0..4).map(cell).collect();
    let b = Marquee::new(&items);
    let base = BTreeSet::from([0, 3]);
    let (from, over_0_1) = (at(12.0, 30.0), at(70.0, 50.0));
    let covered = BTreeSet::from([0, 1]);
    for (mods, want) in [
        (NONE, covered.clone()),
        (SHIFT, &base | &covered),
        (CTRL, &base ^ &covered),
    ] {
        let (mut s, mut v) = (BehaviorState::default(), base.clone());
        let press = Event::press(from, Button::Primary, 1, mods);
        trace(&mut s, &b, &mut v, &[press, to(over_0_1)]);
        assert_eq!(v, want, "{mods:?}");
        let area = s.area().expect("a box");
        assert_eq!((area.x, area.w), (from.x, over_0_1.x - from.x));
        // Pulled back off the items, the box gives them back: it never accumulates.
        trace(&mut s, &b, &mut v, &[to(at(12.0, 20.0))]);
        assert_eq!(
            v,
            if mods == NONE {
                BTreeSet::new()
            } else {
                base.clone()
            }
        );
        trace(&mut s, &b, &mut v, &[up(from)]);
    }
    for (mods, want) in [
        (NONE, BTreeSet::new()),
        (SHIFT, base.clone()),
        (CTRL, base.clone()),
    ] {
        let (mut s, mut v) = (BehaviorState::default(), base.clone());
        let press = Event::press(from, Button::Primary, 1, mods);
        let out = trace(&mut s, &b, &mut v, &[press, up(from)]);
        assert!(!balanced(&out));
        assert_eq!(v, want);
    }
}

#[test]
fn reorder_reports_the_index_the_item_lands_at() {
    // Unequal slots along y. Oracle: sort the items by centre with the held one displaced.
    let heights = [30.0, 50.0, 20.0, 40.0];
    let mut y = 0.0;
    let slots: Vec<Rect> = heights
        .iter()
        .map(|&h| {
            let r = Rect::new(0.0, y, 80.0, h);
            y += h;
            r
        })
        .collect();
    let b = Reorder::vertical(&slots);
    for from in 0..slots.len() {
        let grab = at(5.0, slots[from].y + 3.0);
        for travel in [-137.0, -61.0, -33.0, -7.0, 7.0, 33.0, 61.0, 137.0] {
            let mut centres: Vec<(f32, usize)> = slots
                .iter()
                .enumerate()
                .map(|(i, r)| (r.y + r.h / 2.0 + if i == from { travel } else { 0.0 }, i))
                .collect();
            centres.sort_by(|a, b| a.0.total_cmp(&b.0));
            let order: Vec<usize> = centres.iter().map(|c| c.1).collect();

            let mut s = BehaviorState::default();
            let end = at(500.0, grab.y + travel);
            trace(&mut s, &b, &mut (), &[down(grab), to(end)]);
            assert_eq!(s.dragged().map(|d| d.0), Some(from));
            let landed = s.insertion().expect("open");
            let out = trace(&mut s, &b, &mut (), &[up(end)]);
            assert_eq!(
                out,
                [Edit::Commit {
                    before: from,
                    after: landed
                }]
            );
            let mut moved: Vec<usize> = (0..slots.len()).collect();
            move_item(&mut moved, from, landed);
            assert_eq!(moved, order, "item {from} by {travel}");
        }
        let mut s = BehaviorState::default();
        assert!(trace(&mut s, &b, &mut (), &[down(grab), up(grab)]).is_empty());
    }
    let mut short = [1, 2];
    move_item(&mut short, 0, 9);
    move_item(&mut short, 9, 0);
    assert_eq!(short, [1, 2]);
}

#[test]
fn pan_zoom_keeps_the_data_under_the_pointer_and_stays_in_its_limits() {
    let limits = View::new(Span::new(0.0, 600.0), Span::new(-1.0, 1.0));
    let start = View::new(Span::new(200.0, 300.0), Span::new(-0.2, 0.2));
    let b = PanZoom::new(limits).min_span(0.01);
    let close = |a: (f64, f64), b: (f64, f64)| {
        let ok = (a.0 - b.0).abs() < 1e-6 * limits.x.len() && (a.1 - b.1).abs() < 1e-5;
        assert!(ok, "{a:?} is not {b:?}");
    };
    let cmd = CMD;
    let off_platform = Mods {
        ctrl: cfg!(target_os = "macos"),
        meta: !cfg!(target_os = "macos"),
        ..NONE
    };
    for p in [at(15.0, 25.0), at(110.0, 70.0), at(200.0, 111.0)] {
        for dy in [-90.0, -10.0, 10.0, 40.0] {
            let (mut s, mut v) = (BehaviorState::default(), start);
            let before = v.data_at(p, &G).expect("area");
            let out = trace(&mut s, &b, &mut v, &[wheel(p, dy, cmd)]);
            assert!(!balanced(&out) && out.len() == 3);
            assert_eq!(
                v.x.len() < start.x.len(),
                dy < 0.0,
                "Command+wheel up zooms in"
            );
            close(v.data_at(p, &G).expect("area"), before);

            // Off-platform modifier+wheel pans rather than zooming.
            let (mut s2, mut v2) = (BehaviorState::default(), start);
            let _ = trace(&mut s2, &b, &mut v2, &[wheel(p, dy, off_platform)]);
            assert!(
                (v2.x.len() - start.x.len()).abs() < 1e-9,
                "off-platform modifier+wheel must not zoom"
            );
        }
        // A pan carries the grabbed data with the hand.
        let (mut s, mut v) = (BehaviorState::default(), start);
        let grabbed = v.data_at(p, &G).expect("area");
        let end = at(p.x + 31.0, p.y - 17.0);
        let middle = Event::press(p, Button::Middle, 1, NONE);
        trace(&mut s, &b, &mut v, &[middle, to(end)]);
        assert!(s.is_panning());
        close(v.data_at(end, &G).expect("area"), grabbed);
    }

    // Plain 2D trackpad wheel pans smoothly on both axes simultaneously without zooming.
    {
        let (mut s, mut v) = (BehaviorState::default(), start);
        let diag = Event::Wheel {
            pos: at(60.0, 40.0),
            delta: Vec2::new(20.0, 30.0),
            mods: NONE,
        };
        trace(&mut s, &b, &mut v, &[diag]);
        assert!(
            (v.x.len() - start.x.len()).abs() < 1e-9,
            "plain wheel must not zoom X"
        );
        assert!(
            (v.y.len() - start.y.len()).abs() < 1e-9,
            "plain wheel must not zoom Y"
        );
        assert!(v.x.lo > start.x.lo, "positive dx pans X right: {v:?}");
        assert!(v.y.lo < start.y.lo, "positive dy pans Y down: {v:?}");
    }

    // Shift+vertical wheel (dx == 0) pans horizontally without changing Y or zoom.
    {
        let (mut s, mut v) = (BehaviorState::default(), start);
        trace(&mut s, &b, &mut v, &[wheel(at(60.0, 40.0), 40.0, SHIFT)]);
        assert!((v.x.len() - start.x.len()).abs() < 1e-9);
        assert!(v.x.lo > start.x.lo, "Shift+wheel down pans right: {v:?}");
        assert_eq!(v.y, start.y, "Shift+wheel leaves Y untouched");
    }

    let inside = |v: View| {
        [(v.x, limits.x), (v.y, limits.y)]
            .iter()
            .all(|(v, l)| v.lo >= l.lo && v.hi <= l.hi + 1e-9 && v.len() >= l.len() * 0.01 - 1e-9)
    };
    let (mut s, mut v) = (BehaviorState::default(), start);
    let p = at(60.0, 40.0);
    for dy in [-1e5, 1e5, -300.0, 1e30, -1e30] {
        trace(
            &mut s,
            &b,
            &mut v,
            &[wheel(p, dy, cmd), wheel(p, dy, NONE), wheel(p, dy, SHIFT)],
        );
        assert!(inside(v), "{v:?}");
    }
    // Zooming on against the stop holds still instead of sliding.
    trace(&mut s, &b, &mut v, &[wheel(p, -1e5, cmd)]);
    let stopped = v;
    trace(&mut s, &b, &mut v, &[wheel(at(190.0, 100.0), -50.0, cmd)]);
    assert!((v.x.lo - stopped.x.lo).abs() < 1e-6);
    let out = trace(&mut s, &b, &mut v, &[double(p)]);
    assert!(!balanced(&out));
    assert!((v.x.lo, v.x.hi) == (0.0, 600.0) && (v.y.lo, v.y.hi) == (-1.0, 1.0));

    // One axis (timeline): Ctrl+wheel zooms X only; plain vertical wheel & diagonal trackpad
    // swipes (dominant axis) pan X without stalling or zooming.
    let b = PanZoom::timeline(limits.x);
    let mut v = start;
    trace(&mut s, &b, &mut v, &[wheel(p, 40.0, NONE)]);
    assert!(
        v.y == start.y && (v.x.len() - start.x.len()).abs() < 1e-9 && v.x.lo > start.x.lo,
        "timeline plain wheel pans X without zooming: {v:?}"
    );
    let mut v_diag = start;
    let jitter_swipe = Event::Wheel {
        pos: p,
        delta: Vec2::new(0.5, 30.0),
        mods: NONE,
    };
    trace(&mut s, &b, &mut v_diag, &[jitter_swipe]);
    let expected_dx = start.x.len() * (30.0 / f64::from(G.rect.w));
    assert!(
        v_diag.y == start.y
            && (v_diag.x.len() - start.x.len()).abs() < 1e-9
            && ((v_diag.x.lo - start.x.lo) - expected_dx).abs() < 1e-6,
        "timeline dominant-axis diagonal swipe must use dy (30.0) instead of stalling on dx (0.5): {v_diag:?}"
    );
    let mut v = start;
    trace(&mut s, &b, &mut v, &[wheel(p, -60.0, cmd)]);
    assert!(v.y == start.y && v.x.len() < start.x.len());
}

#[test]
fn inline_edit_opens_types_commits_and_refuses_bad_text() {
    let (p, enter) = (at(50.0, 50.0), Event::key(Key::Enter));
    let b = InlineEdit::new();
    let (mut s, mut v) = (BehaviorState::default(), "Lead".to_owned());
    assert!(trace(&mut s, &b, &mut v, &[down(p), Event::Text("x")]).is_empty());
    let unringed = Event::Key {
        press: KeyPress {
            key: Key::Enter,
            mods: NONE,
        },
        ring: false,
    };
    assert!(trace(&mut s, &b, &mut v, &[unringed]).is_empty());

    // Opening selects everything, so typing replaces it; carets step by whole characters.
    trace(&mut s, &b, &mut v, &[enter]);
    assert!(s.is_editing() && s.selects_all());
    let keys = [
        Event::Text("né\r"),
        Event::key(Key::Left),
        Event::Text("o"),
        Event::key(Key::Delete),
        Event::key(Key::Delete),
    ];
    trace(&mut s, &b, &mut v, &keys);
    assert_eq!((s.draft(), s.caret()), (Some("no"), 2));
    let undo = Event::Key {
        press: KeyPress {
            key: Key::Char('z'),
            mods: CMD,
        },
        ring: true,
    };
    assert!(!s.feed(&b, &mut v, &undo, &G).consumed, "a shortcut passes");
    let out = trace(&mut s, &b, &mut v, &[enter]);
    assert_eq!(
        out[0].committed().map(|(a, b)| (&**a, &**b)),
        Some(("Lead", "no"))
    );
    assert_eq!(v, "no");

    // Losing the focus commits too, and a number field reverts what is not a number.
    let b = InlineEdit::number();
    for (text, end, want) in [
        ("-12.5", Event::Blur, "-12.5"),
        ("loud", enter, "0"),
        ("inf", Event::Blur, "0"),
    ] {
        let (mut s, mut v) = (BehaviorState::default(), "0".to_owned());
        let out = trace(&mut s, &b, &mut v, &[double(p), Event::Text(text), end]);
        assert!(!balanced(&out));
        assert_eq!(v, want);
    }
}

#[test]
fn press_tells_clicks_holds_and_keys_apart() {
    let b = Press::new().hold(0.5);
    let (p, far) = (at(50.0, 50.0), at(50.0 + 2.0 * DRAG_THRESHOLD, 50.0));
    let mut s = BehaviorState::default();
    let mut run = |events: &[Event<'_>]| trace(&mut s, &b, &mut (), events);
    let outside = Event::Release {
        pos: p,
        button: Button::Primary,
        over: false,
        mods: NONE,
    };
    let tick = |now| Event::Tick { now };
    assert_eq!(run(&[down(p), up(p)]), [PressOut::Click]);
    assert_eq!(run(&[double(p), up(p)]), [PressOut::DoubleClick]);
    assert_eq!(run(&[down(p), to(far), up(far)]), []);
    assert_eq!(run(&[down(p), outside]), []);
    assert_eq!(run(&[down(p), ESC, up(p)]), [PressOut::Cancel]);
    let hold = [down(p), tick(9.0), tick(9.4), tick(9.5), tick(9.9), up(p)];
    assert_eq!(run(&hold), [PressOut::Hold]);
    assert_eq!(run(&[down(p), tick(1.0), to(far), tick(8.0)]), []);
    let menu = Event::press(p, Button::Secondary, 1, NONE);
    let menu_up = Event::Release {
        pos: p,
        button: Button::Secondary,
        over: true,
        mods: NONE,
    };
    assert_eq!(run(&[menu, up(p), menu_up]), [PressOut::SecondaryClick]);
    let key = |key, mods, ring| Event::Key {
        press: KeyPress { key, mods },
        ring,
    };
    assert_eq!(run(&[key(Key::Space, NONE, true)]), [PressOut::Click]);
    assert_eq!(run(&[key(Key::Enter, NONE, true)]), [PressOut::Click]);
    assert_eq!(run(&[key(Key::Space, NONE, false)]), [], "the host's Space");
    assert_eq!(run(&[key(Key::Enter, CTRL, true)]), []);
}

#[test]
fn dismiss_uses_only_escape_and_outside_presses() {
    let p = at(50.0, 50.0);
    let mut s = BehaviorState::<Dismiss>::default();
    let foreign = [
        down(p),
        up(p),
        Event::key(Key::Enter),
        Event::Text("a"),
        Event::Blur,
    ];
    for (layer, escape, outside) in [
        (Dismiss::new(), true, true),
        (Dismiss::modal(), true, false),
        (Dismiss::locked(), false, false),
    ] {
        for (event, closes, cause) in [
            (ESC, escape, DismissCause::Escape),
            (Event::Outside, outside, DismissCause::Outside),
        ] {
            let mut open = true;
            for e in &foreign {
                assert!(!s.feed(&layer, &mut open, e, &G).consumed && open);
            }
            let flow = s.feed(&layer, &mut open, &event, &G);
            assert_eq!((flow.consumed, open), (closes, !closes));
            assert_eq!(flow.out.first(), closes.then_some(&cause));
            // Closed, it leaves the next one to whoever is below.
            open = false;
            assert!(!s.feed(&layer, &mut open, &event, &G).consumed);
        }
    }
}

/// A small deterministic generator, so a failure repeats.
struct Rng(u64);
impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as usize % n
    }
    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len())]
    }
}

const HOSTILE: [f32; 12] = [
    f32::NAN,
    f32::INFINITY,
    f32::NEG_INFINITY,
    f32::MAX,
    f32::MIN,
    0.0,
    -1.0,
    15.0,
    40.0,
    60.0,
    90.0,
    1e9,
];

fn hostile_event(r: &mut Rng) -> Event<'static> {
    let pos = at(r.pick(&HOSTILE), r.pick(&HOSTILE));
    let button = r.pick(&[
        Button::Primary,
        Button::Primary,
        Button::Secondary,
        Button::Middle,
    ]);
    let mods = r.pick(&[NONE, NONE, SHIFT, CTRL, ALT]);
    let key = r.pick(&[
        Key::Escape,
        Key::Enter,
        Key::Left,
        Key::Up,
        Key::Home,
        Key::Backspace,
        Key::Delete,
        Key::Char('a'),
    ]);
    match r.below(12) {
        0..=2 => Event::press(pos, button, r.pick(&[0, 1, 1, 2, 3]), mods),
        3..=5 => Event::Move { pos, mods },
        6 | 7 => Event::Release {
            pos,
            button,
            over: r.below(2) == 0,
            mods,
        },
        8 => Event::Wheel {
            pos,
            delta: at(r.pick(&HOSTILE), r.pick(&HOSTILE)),
            mods,
        },
        9 => Event::Key {
            press: KeyPress { key, mods },
            ring: r.below(2) == 0,
        },
        10 => r.pick(&[
            Event::Text("é1"),
            Event::Text("\u{8}"),
            Event::Tick { now: f64::NAN },
        ]),
        _ => r.pick(&[Event::Blur, Event::Outside, Event::Lost]),
    }
}

/// Random hostile streams over random geometry: no panic, every bracket balanced, the model always
/// equal to the last edit, and `sane` after every event.
fn torture<B, T>(b: &B, start: B::Value, sane: impl Fn(&B::Value) -> bool)
where
    B: Behavior<Out = Edit<T>>,
    B::Value: Clone,
    T: PartialEq + std::fmt::Debug,
{
    for seed in 1..=300_u64 {
        let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let (mut s, mut v) = (BehaviorState::<B>::default(), start.clone());
        let mut all = Vec::new();
        for _ in 0..120 {
            let rect = Rect::new(
                r.pick(&[0.0, 10.0, f32::NAN]),
                0.0,
                r.pick(&[100.0, 100.0, 0.0, -5.0, f32::INFINITY]),
                r.pick(&[100.0, 100.0, 0.0, f32::NAN]),
            );
            let event = hostile_event(&mut r);
            all.extend(s.feed(b, &mut v, &event, &Geometry::new(rect)).out);
            assert!(sane(&v), "seed {seed}: {event:?} over {rect:?}");
        }
        all.extend(s.feed(b, &mut v, &Event::Lost, &G).out);
        assert!(!s.is_open(), "seed {seed}: Lost left it open");
        assert!(!balanced(&all), "seed {seed}: unclosed {all:?}");
    }
}

#[test]
fn hostile_streams_never_panic_unbalance_or_poison_the_value() {
    let unit = |v: &f64| (0.0..=1.0).contains(v);
    for travel in [
        DragValue::vertical(),
        DragValue::horizontal().jump(),
        DragValue::circular().steps(3),
        DragValue::knob().throw(0.0),
        DragValue::vertical().throw(f32::NAN).default(f64::NAN),
    ] {
        torture(&travel, 0.4, unit);
    }
    let (x, y) = (Span::new(0.0, 1.0), Span::new(5.0, -5.0));
    torture(&DragPoint::new(x, y), Point::new(0.5, 0.0), |p| {
        (0.0..=1.0).contains(&p.x) && (-5.0..=5.0).contains(&p.y)
    });
    let nan = Span::new(f64::NAN, f64::INFINITY);
    torture(&DragPoint::new(nan, nan), Point::default(), |p| {
        p.x.is_finite() && p.y.is_finite()
    });
    let rects = [
        Rect::new(10.0, 10.0, 30.0, 30.0),
        Rect::default(),
        Rect::new(f32::NAN, 0.0, f32::INFINITY, -4.0),
        Rect::new(40.0, 40.0, 60.0, 60.0),
    ];
    torture(&Reorder::vertical(&rects), (), |()| true);
    torture(&Reorder::horizontal(&[]), (), |()| true);
    let items = [(1_u8, rects[0]), (2, rects[1]), (3, rects[2])];
    torture(&Marquee::new(&items), BTreeSet::from([9]), |_| true);
    let wide = View::new(Span::new(0.0, 100.0), Span::new(-1.0, 1.0));
    let inside = |v: &View| v.x.lo >= 0.0 && v.x.hi <= 100.0 + 1e-6 && v.x.len() > 0.0;
    torture(&PanZoom::new(wide), wide, inside);
    torture(&PanZoom::new(wide).min_span(f64::NAN), wide, inside);
    let flat = View::new(Span::new(3.0, 3.0), Span::new(f64::NAN, 1.0));
    torture(&PanZoom::new(flat).min_span(9.0), wide, |v| *v == wide);
    torture(&InlineEdit::new(), "aé".to_owned(), |_| true);

    // `Press` and `Dismiss` have no transaction; they only must not panic.
    let mut r = Rng(7);
    let mut press = BehaviorState::<Press>::default();
    let mut layer = BehaviorState::<Dismiss>::default();
    let mut open = true;
    for _ in 0..20_000 {
        let e = hostile_event(&mut r);
        press.feed(&Press::new().hold(f64::NAN), &mut (), &e, &G);
        layer.feed(&Dismiss::new(), &mut open, &e, &G);
    }
    assert!(!open);
}

#[test]
fn a_second_press_closes_the_first_and_an_out_of_order_release_does_nothing() {
    let b = DragValue::vertical();
    let (mut s, mut v) = (BehaviorState::default(), 0.5);
    let p = at(50.0, 60.0);
    assert!(trace(&mut s, &b, &mut v, &[up(p), to(p), ESC]).is_empty());
    let out = trace(&mut s, &b, &mut v, &[down(p), to(at(50.0, 40.0)), down(p)]);
    let moved = v;
    assert!(balanced(&out), "the second is open");
    // The first gesture's release never came, so what it showed is kept.
    assert!(out.contains(&Edit::Commit {
        before: 0.5,
        after: moved
    }));
    trace(&mut s, &b, &mut v, &[to(at(50.0, 70.0)), ESC]);
    assert_eq!(v, moved, "and Escape goes back only to there");
}

#[test]
fn edits_replay_onto_another_copy() {
    let b = DragValue::horizontal();
    let (mut s, mut v, mut mirror) = (BehaviorState::<DragValue>::default(), 0.2, 0.2);
    let events = [
        down(at(20.0, 50.0)),
        to(at(80.0, 50.0)),
        to(at(60.0, 50.0)),
        ESC,
    ];
    for e in events {
        for edit in s.feed(&b, &mut v, &e, &G).out {
            edit.apply(&mut mirror);
        }
        assert_eq!(v, mirror);
    }
    let db = Edit::Commit {
        before: 0.0,
        after: 1.0,
    }
    .map(|n: f64| n * 60.0 - 60.0);
    assert_eq!(db.committed(), Some((&-60.0, &0.0)));
}

#[test]
fn secondary_and_middle_clicks_never_begin_primary_drag_value_under_all_button_capture() {
    use morf::prelude::{Buttons, Ui, block, col, row};
    use morf::raw::Focus as _;
    use morf_kit::behavior::Cx;
    use morf_kit::testing::{Host, Recorder};

    let mut v = Recorder::new("gain", 0.4);
    let mut presses = Vec::new();
    let mut build = |ui: &mut Ui| {
        ui.set_default_capture_buttons(Buttons::ALL);
        let mut cx = Cx::new(ui);
        let _ = cx.value(&mut v, &DragValue::knob());
        let p = cx.press("menu_btn", &Press::new());
        presses.extend(p.out);
        col([row([
            block(60.0, 60.0)
                .id("gain")
                .focusable()
                .capture_buttons(Buttons::ALL),
            block(60.0, 60.0)
                .id("menu_btn")
                .focusable()
                .capture_buttons(Buttons::ALL),
        ])])
        .pad(20.0)
    };
    let mut h = Host::new(&mut build);
    let gain = h.centre("gain");
    let menu_btn = h.centre("menu_btn");

    // 1. Right-click (press, hold/drag, release) on a DragValue control with Buttons::ALL
    // must emit ZERO begin()/set()/end() calls (regression: ui.edits() emits Capture::Begin
    // for non-primary buttons too).
    h.go(gain, &mut build);
    h.button(Button::Secondary, true, gain, &mut build);
    h.go(Vec2::new(gain.x, gain.y - 30.0), &mut build);
    h.button(Button::Secondary, false, gain, &mut build);

    // 2. Middle-click drag must also emit ZERO begin()/set()/end() calls.
    h.button(Button::Middle, true, gain, &mut build);
    h.go(Vec2::new(gain.x, gain.y - 30.0), &mut build);
    h.button(Button::Middle, false, gain, &mut build);

    // 3. Secondary click on a Press control with Buttons::ALL still fires SecondaryClick.
    h.go(menu_btn, &mut build);
    h.button(Button::Secondary, true, menu_btn, &mut build);
    h.button(Button::Secondary, false, menu_btn, &mut build);

    // 4. Primary held on background, then Secondary pressed on control: still ZERO drag calls.
    let bg = Vec2::new(4.0, 4.0);
    h.press(bg, &mut build);
    h.go(gain, &mut build);
    h.button(Button::Secondary, true, gain, &mut build);
    h.button(Button::Secondary, false, gain, &mut build);
    h.release(gain, &mut build);

    drop(build);
    assert!(
        v.calls.is_empty(),
        "secondary/middle clicks must emit zero DragValue calls, got {:?}",
        v.calls
    );
    assert_eq!(v.norm, 0.4);
    assert_eq!(presses, [PressOut::SecondaryClick]);
}

//! The guided tour: the card never covers what it is about, keys and clicks do what they say, and
//! only what is lit stays sharp, bright and in reach.

use morf::MotionPolicy;
use morf::dsl::Focus;
use morf::prelude::{
    Align, Button, Buttons, El, Input, Key, KeyPress, Mods, PointerInput, Rect, Ui, Vec2, block,
    stack,
};
use morf_kit::testing::{Bench, centre, pixel};
use morf_kit::{Tokens, Tone};
use morf_kit_shell::tour::{
    RichSpan, TourConfig, TourPoint, TourSide, TourState, TourStep, inspect_pressed,
    parse_rich_line, parse_rich_lines, place, tour_overlay,
};

const SIZE: (f32, f32) = (900.0, 500.0);
const POINTS: &[TourPoint] = &[
    TourPoint::new(
        "First",
        "A detail that is long enough to need two lines of the card.",
    ),
    TourPoint::new(
        "Second",
        "Another one, also long enough to need two of its lines.",
    ),
    TourPoint::new("Third", "And the last."),
];
const STEPS: &[TourStep] = &[
    TourStep::new("Top", "At the top.")
        .target("top")
        .points(POINTS)
        .interactive(),
    TourStep::new("Low", "At the bottom.")
        .target("low")
        .points(POINTS),
    TourStep::new("All", "Everything.")
        .target("all")
        .points(POINTS),
    TourStep::new("End", "Nowhere.").points(POINTS),
];
const TOUR: TourConfig = TourConfig::new("tour", STEPS);

/// A striped window with two regions, and the tour over it.
struct Stage {
    bench: Bench,
    state: TourState,
    /// Clicks that came through to the regions.
    through: [usize; 2],
    ended: usize,
    seen: Vec<Rect>,
}

fn put(id: &str, r: (f32, f32, f32, f32), t: &Tokens) -> El {
    block(r.2, r.3)
        .fill(t.tone(Tone::Accent))
        .anchor_xy(Align::Start, Align::Start)
        .nudge(r.0, r.1)
        .focusable()
        .id(id)
}

impl Stage {
    fn new(size: (f32, f32)) -> Self {
        let mut s = Self {
            bench: Bench::new(size),
            state: TourState::default(),
            through: [0; 2],
            ended: 0,
            seen: Vec::new(),
        };
        s.frame(Input::default());
        s
    }
    fn frame(&mut self, input: Input) {
        let t = Tokens::studio();
        let (w, h) = self.bench.size;
        let (state, through, ended) = (&mut self.state, &mut self.through, &mut self.ended);
        self.bench.frame(input, &mut |ui: &mut Ui| {
            if inspect_pressed(ui) {
                state.open_for_hover(ui, STEPS);
            }
            for (id, n) in ["top", "low"].into_iter().zip(through.iter_mut()) {
                *n += usize::from(ui.clicked(id));
            }
            let stripes = (0..(w / 8.0) as usize).map(|i| {
                block(4.0, h)
                    .fill(t.tone(Tone::Ink))
                    .anchor_xy(Align::Start, Align::Start)
                    .nudge(i as f32 * 8.0, 0.0)
            });
            let all = stack(stripes).full().id("all");
            let top = put("top", (20.0, 10.0, 160.0, 24.0), &t);
            let low = put("low", (300.0, h - 70.0, 200.0, 40.0), &t);
            let out = tour_overlay(ui, &t, state, &TOUR, |_, _| None);
            *ended += usize::from(out.closed);
            stack([all, top, low].into_iter().chain(out.el))
                .fill(t.tone(Tone::Canvas))
                .full()
        });
    }
    fn open(&mut self, step: usize) {
        self.state.open_at(step);
        self.settle();
    }
    fn settle(&mut self) {
        for _ in 0..60 {
            self.frame(Input::default());
        }
    }
    fn press(&mut self, key: Key) {
        self.frame(Input {
            keys: vec![KeyPress {
                key,
                mods: Mods::default(),
            }],
            ..Input::default()
        });
    }
    fn click_at(&mut self, at: Vec2) {
        let primary = Some(Button::Primary);
        for (down, pressed, released) in [
            (false, None, None),
            (true, primary, None),
            (false, None, primary),
        ] {
            let down = Buttons {
                primary: down,
                ..Buttons::default()
            };
            self.frame(
                PointerInput {
                    pos: Some(at),
                    down,
                    pressed,
                    released,
                    ..PointerInput::default()
                }
                .into(),
            );
        }
    }
    fn click(&mut self, id: &str) {
        self.click_at(centre(self.bench.rect(id)));
    }
    /// The lit region, as the strips around it leave it.
    fn window(&self) -> Rect {
        let [top, bottom] = ["tour::veil::top", "tour::veil::bottom"].map(|id| self.bench.rect(id));
        let [left, right] = ["tour::veil::left", "tour::veil::right"].map(|id| self.bench.rect(id));
        Rect {
            x: left.x + left.w,
            y: top.y + top.h,
            w: right.x - left.w,
            h: bottom.y - top.h,
        }
    }
}

fn apart(a: Rect, b: Rect) -> bool {
    a.x + a.w <= b.x || b.x + b.w <= a.x || a.y + a.h <= b.y || b.y + b.h <= a.y
}

fn within(r: Rect, (w, h): (f32, f32)) -> bool {
    r.x >= 0.0 && r.y >= 0.0 && r.x + r.w <= w + 0.5 && r.y + r.h <= h + 0.5
}

#[test]
fn the_room_of_the_card_never_meets_the_region_or_leaves_the_window() {
    let parts = [0.0_f32, 0.1, 0.35, 0.6, 0.9];
    let sizes = [0.03_f32, 0.2, 0.5, 0.8, 1.0];
    for size in [
        (1040.0, 560.0),
        (856.0, 400.0),
        (480.0, 320.0),
        (300.0, 200.0),
    ] {
        for (x, y) in parts.iter().flat_map(|x| parts.map(|y| (*x, y))) {
            for (w, h) in sizes.iter().flat_map(|w| sizes.map(|h| (*w, h))) {
                let spot = Rect {
                    x: 1.0 + x * (size.0 - 2.0),
                    y: 1.0 + y * (size.1 - 2.0),
                    w: w.min(1.0 - x) * (size.0 - 2.0),
                    h: h.min(1.0 - y) * (size.1 - 2.0),
                };
                let p = place(Some(spot), size, 12.0);
                assert!(within(p.room, size), "{size:?} {spot:?}: {p:?}");
                assert!(p.room.w >= 200.0 && p.room.h >= 150.0, "{spot:?}: {p:?}");
                match p.spot {
                    Some(lit) => {
                        assert!(apart(lit, p.room), "{size:?} {spot:?}: {p:?}");
                        assert!(within(lit, size) && lit.w > 0.0 && lit.h > 0.0);
                        assert!(lit.x >= spot.x - 0.01 && lit.w <= spot.w + 0.01);
                    }
                    None => assert_eq!(p.side, TourSide::Center),
                }
            }
        }
    }
}

#[test]
fn the_card_docks_below_the_top_above_the_bottom_and_beside_the_rest() {
    for size in [SIZE, (856.0, 400.0)] {
        let mut s = Stage::new(size);
        for step in 0..STEPS.len() {
            s.open(step);
            let card = s.bench.rect("tour::card");
            assert!(within(card, size), "step {step}: {card:?}");
            for part in ["close", "next", "step::0", "step::3"] {
                let r = s.bench.rect(&format!("tour::{part}"));
                let inside = r.x >= card.x && r.x + r.w <= card.x + card.w;
                let inside = inside && r.y >= card.y && r.y + r.h <= card.y + card.h;
                assert!(inside, "step {step} {part}: {r:?} in {card:?}");
            }
            if step < 3 {
                let lit = s.window();
                assert!(apart(card, lit), "step {step}: {card:?} {lit:?}");
                match step {
                    0 => assert!(card.y > lit.y + lit.h),
                    1 => assert!(card.y + card.h < lit.y),
                    _ => assert!(card.x > lit.x + lit.w),
                }
            }
        }
    }
}

#[test]
fn keys_step_and_the_one_that_opened_it_does_not() {
    let mut s = Stage::new(SIZE);
    s.bench.ui.focus("low");
    // Opened on the very frame whose Enter opened it.
    s.bench.frame(
        Input {
            keys: vec![KeyPress {
                key: Key::Enter,
                mods: Mods::default(),
            }],
            ..Input::default()
        },
        &mut |ui| {
            s.state.open_on(ui, 0);
            let t = Tokens::studio();
            let out = tour_overlay(ui, &t, &mut s.state, &TOUR, |_, _| None);
            stack(out.el).full()
        },
    );
    assert_eq!((s.state.is_open(), s.state.step()), (true, 0));
    for (key, step) in [
        (Key::Left, 0),
        (Key::Right, 1),
        (Key::Enter, 2),
        (Key::Left, 1),
        (Key::Space, 2),
        (Key::Right, 3),
        (Key::Right, 3),
    ] {
        s.press(key);
        assert_eq!((s.state.is_open(), s.state.step()), (true, step), "{key:?}");
    }
    assert_eq!(s.ended, 0);
    s.press(Key::Enter);
    assert_eq!((s.state.is_open(), s.ended), (false, 1));
    s.open(2);
    s.press(Key::Escape);
    assert_eq!((s.state.is_open(), s.ended), (false, 2));
}

#[test]
fn buttons_step_and_every_dimmed_side_ends_it() {
    let mut s = Stage::new(SIZE);
    s.open(0);
    for (id, step) in [("next", 1), ("back", 0), ("step::3", 3), ("step::1", 1)] {
        s.click(&format!("tour::{id}"));
        s.settle();
        assert_eq!(s.state.step(), step, "{id}");
    }
    for part in ["close", "skip"] {
        s.open(1);
        s.click(&format!("tour::{part}"));
        assert!(!s.state.is_open(), "{part}");
    }
    for side in ["top", "bottom", "left", "right"] {
        s.open(1);
        let r = s.bench.rect(&format!("tour::veil::{side}"));
        // Its corner, which no card reaches.
        s.click_at(Vec2::new(r.x + 3.0, r.y + r.h - 3.0));
        assert!(!s.state.is_open(), "{side}");
    }
    assert_eq!(s.through, [0, 0], "nothing came through the veil");
}

#[test]
fn only_an_interactive_region_can_be_used() {
    let mut s = Stage::new(SIZE);
    s.open(0);
    s.click("top");
    assert_eq!((s.through, s.state.is_open()), ([1, 0], true));
    s.open(1);
    s.click("low");
    assert_eq!((s.through, s.state.is_open()), ([1, 0], true));
}

#[test]
fn the_question_mark_opens_it_on_what_is_under_the_pointer() {
    for (at, step) in [
        (Vec2::new(60.0, 20.0), 0),
        (Vec2::new(400.0, 450.0), 1),
        // Only the largest is there.
        (Vec2::new(700.0, 200.0), 2),
    ] {
        let mut s = Stage::new(SIZE);
        let pointer = PointerInput {
            pos: Some(at),
            ..PointerInput::default()
        };
        s.frame(pointer.into());
        s.frame(Input {
            pointer,
            keys: vec![KeyPress {
                key: Key::Char('?'),
                mods: Mods::default(),
            }],
            ..Input::default()
        });
        assert_eq!((s.state.is_open(), s.state.step()), (true, step), "{at:?}");
    }
    let mut s = Stage::new(SIZE);
    s.press(Key::Char('?'));
    assert_eq!((s.state.is_open(), s.state.step()), (true, 0), "no pointer");

    // Hovering outside a step's `.part(...)` cutout still hits the full target element.
    const PART_STEPS: &[TourStep] = &[
        TourStep::new("Top", "Top.").target("top"),
        TourStep::new("All", "All.")
            .target("all")
            .part(0.0, 0.0, 0.4, 0.4),
    ];
    let mut b = Bench::new(SIZE);
    let mut st = TourState::default();
    let ptr = PointerInput {
        pos: Some(Vec2::new(750.0, 350.0)),
        ..PointerInput::default()
    };
    let mut build = |ui: &mut Ui| {
        let t = Tokens::studio();
        if inspect_pressed(ui) {
            st.open_for_hover(ui, PART_STEPS);
        }
        let all = block(SIZE.0, SIZE.1).id("all");
        let top = put("top", (20.0, 10.0, 160.0, 24.0), &t);
        stack([all, top]).full()
    };
    b.frame(ptr.into(), &mut build);
    b.frame(
        Input {
            pointer: ptr,
            keys: vec![KeyPress {
                key: Key::Char('?'),
                mods: Mods::default(),
            }],
            ..Input::default()
        },
        &mut build,
    );
    assert_eq!(
        (st.is_open(), st.step()),
        (true, 1),
        "pointer outside .part() must still resolve its full target"
    );
}

#[test]
fn wrapped_point_details_grow_card_height_instead_of_clipping() {
    let mut s = Stage::new(SIZE);
    s.open(0);
    // POINTS has 2 two-line details + 1 one-line detail + 1 summary line (>= 6 wrapped lines).
    // If rows under-measure wrapped text to 1 line each, body height shrinks below ~75px.
    let body = s.bench.rect("tour::body");
    assert!(
        body.h >= 90.0,
        "wrapped point details under-measured: body={body:?}"
    );
}

#[test]
fn the_window_glides_and_comes_to_rest() {
    let mut s = Stage::new(SIZE);
    s.open(0);
    let from = s.window();
    s.press(Key::Right);
    s.seen.clear();
    for _ in 0..60 {
        s.frame(Input::default());
        let now = s.window();
        s.seen.push(now);
    }
    let to = s.window();
    let between = s.seen.iter().filter(|r| r.x > from.x && r.x < to.x);
    assert!(between.count() >= 5, "{from:?} to {to:?}: {:?}", s.seen);
    assert!(s.seen.windows(2).all(|w| w[1].x >= w[0].x));
    assert!(!s.bench.ui.is_animating(), "it rests");

    s.bench.ui.set_motion_policy(MotionPolicy::Off);
    s.press(Key::Left);
    assert_eq!(s.window(), from, "without motion it is there at once");
    // Button clicks must also move the spotlight immediately on the click frame without relying
    // on a follow-up `ui.request_frame()` (which `MotionPolicy::Off` suppresses).
    s.click("tour::next");
    assert_eq!(s.state.step(), 1);
    assert_eq!(
        s.window(),
        to,
        "Next click must update the spotlight on the same frame under MotionPolicy::Off"
    );
    s.click("tour::back");
    assert_eq!(s.state.step(), 0);
    assert_eq!(
        s.window(),
        from,
        "Back click must update the spotlight on the same frame under MotionPolicy::Off"
    );
}

#[test]
fn narrow_viewport_does_not_panic_in_caret_clamp() {
    let mut s = Stage::new((30.0, 400.0));
    s.open(0);
    let _ = s.bench.render(1.0);
}

#[test]
fn a_target_that_is_not_there_does_not_keep_the_editor_awake() {
    const LOST: TourConfig = TourConfig::new(
        "lost",
        &[TourStep::new("Lost", "Nowhere to be seen.").target("nobody")],
    );
    let mut state = TourState::default();
    state.open_at(0);
    let mut b = Bench::new(SIZE);
    for _ in 0..60 {
        b.frame(Input::default(), &mut |ui| {
            let t = Tokens::studio();
            stack(tour_overlay(ui, &t, &mut state, &LOST, |_, _| None).el).full()
        });
    }
    assert!(!b.ui.is_animating());
    let card = centre(b.rect("lost::card"));
    assert!((card.x - SIZE.0 / 2.0).abs() < 1.0 && (card.y - SIZE.1 / 2.0).abs() < 1.0);
}

/// The stripes behind it all: their contrast in a row of pixels, and their mean.
fn stripes(px: &morf::raw::Pixmap, x: f32, y: f32) -> (f32, f32) {
    let row: Vec<f32> = (0..32)
        .map(|i| f32::from(pixel(px, x + i as f32, y)[1]))
        .collect();
    let (low, high) = row
        .iter()
        .fold((255.0_f32, 0.0_f32), |(a, b), v| (a.min(*v), b.max(*v)));
    (high - low, row.iter().sum::<f32>() / 32.0)
}

#[test]
fn what_is_lit_is_untouched_and_the_rest_is_blurred_and_dark() {
    let mut s = Stage::new(SIZE);
    let before = s.bench.render(1.0);
    s.open(2);
    let after = s.bench.render(1.0);
    let lit = s.window();
    let (x, y) = (lit.x + 40.0, lit.y + 150.0);
    for (dx, dy) in [(0.0, 0.0), (3.0, 0.0), (9.0, 40.0), (100.0, 100.0)] {
        let at = |px| pixel(px, x + dx, y + dy);
        assert_eq!(at(&before), at(&after), "inside, at +{dx} +{dy}");
    }
    s.open(1);
    let after = s.bench.render(1.0);
    let ((sharp, bright), (soft, dark)) = (
        stripes(&before, 700.0, 250.0),
        stripes(&after, 700.0, 250.0),
    );
    assert!(sharp > 100.0 && soft < 0.15 * sharp, "{sharp} to {soft}");
    assert!(dark < 0.75 * bright, "{bright} to {dark}");
}

#[test]
fn tour_state_lifecycle_helpers_persist_first_run_and_handle_shortcuts() {
    let dir = std::env::temp_dir().join(format!("morf-tour-lifecycle-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let marker = dir.join("tour_seen.txt");

    // 1. None path never auto-opens (headless / test mode).
    let mut headless = TourState::with_first_run(None, None);
    assert!(!headless.maybe_auto_open(false));
    assert!(!headless.is_open());

    // 2. First run waits while suppressed (modal open), auto-opens once clear, persists on close.
    let mut first = TourState::with_first_run(Some(marker.clone()), None);
    assert!(!first.maybe_auto_open(true));
    assert!(!first.is_open());
    assert!(first.maybe_auto_open(false));
    assert!(first.is_open());
    assert!(first.lights(STEPS, "top"));
    assert!(!first.lights(STEPS, "low"));
    first.close();
    assert!(!first.is_open());

    // 3. Second instance reads persisted seen marker and does not auto-open.
    let mut second = TourState::with_first_run(Some(marker), None);
    assert!(!second.maybe_auto_open(false));
    assert!(!second.is_open());

    // 4. toggle_on and handle_inspect_key work cleanly on a live Ui frame.
    let mut s = Stage::new(SIZE);
    let mut state = TourState::default();
    let target = centre(s.bench.rect("low"));
    let mut toggled_open = false;
    let mut inspected = false;
    s.bench.frame(
        Input {
            pointer: morf::prelude::PointerInput {
                pos: Some(target),
                ..Default::default()
            },
            keys: vec![morf::prelude::KeyPress {
                key: morf::prelude::Key::Char('?'),
                mods: morf::prelude::Mods::default(),
            }],
            ..Input::default()
        },
        &mut |ui| {
            inspected = state.handle_inspect_key(ui, STEPS);
            morf::prelude::El::empty()
        },
    );
    assert!(inspected);
    assert!(state.is_open());
    assert!(state.lights(STEPS, "low"));

    s.bench.frame(Input::default(), &mut |ui| {
        toggled_open = state.toggle_on(ui, 0);
        morf::prelude::El::empty()
    });
    assert!(!toggled_open);
    assert!(!state.is_open());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rich_text_parser_handles_keycaps_terms_multiline_and_unclosed_delimiters() {
    // 1. Toggle keycaps `[A]` and multi-word keycaps `[Right-click]` with attached punctuation.
    assert_eq!(
        parse_rich_line("Toggle [A], then [Right-click] to solo."),
        vec![
            RichSpan::Text("Toggle "),
            RichSpan::Keycap("A"),
            RichSpan::Text(", then "),
            RichSpan::Keycap("Right-click"),
            RichSpan::Text(" to solo."),
        ]
    );

    // 2. Semantic backtick terms `` `Dyn` ``, `` `Red` ``, `` `Green` ``, `` `Amber` ``.
    assert_eq!(
        parse_rich_line("`Dyn`: 0 ms (`Ahead` off). `Red` cancels, `Green` on, `Amber` solo."),
        vec![
            RichSpan::Term("Dyn"),
            RichSpan::Text(": 0 ms ("),
            RichSpan::Term("Ahead"),
            RichSpan::Text(" off). "),
            RichSpan::Term("Red"),
            RichSpan::Text(" cancels, "),
            RichSpan::Term("Green"),
            RichSpan::Text(" on, "),
            RichSpan::Term("Amber"),
            RichSpan::Text(" solo."),
        ]
    );

    // 3. Multi-line `\n` splitting preserves each line cleanly.
    assert_eq!(
        parse_rich_lines("Line 1 with [B]\nLine 2 with `Rescue`"),
        vec![
            vec![RichSpan::Text("Line 1 with "), RichSpan::Keycap("B")],
            vec![RichSpan::Text("Line 2 with "), RichSpan::Term("Rescue")],
        ]
    );

    // 4. Unclosed delimiters and empty `[]` / `` `` `` fall back safely to plain text.
    assert_eq!(
        parse_rich_line("Unclosed [bracket and `backtick stay safe"),
        vec![RichSpan::Text("Unclosed [bracket and `backtick stay safe")]
    );
    assert_eq!(
        parse_rich_line("Empty [] and `` stay plain"),
        vec![RichSpan::Text("Empty [] and `` stay plain")]
    );
    assert_eq!(
        parse_rich_line("Empty `` then `Dyn`"),
        vec![RichSpan::Text("Empty `` then "), RichSpan::Term("Dyn"),]
    );
    assert_eq!(
        parse_rich_line("Empty [] then [A]"),
        vec![RichSpan::Text("Empty [] then "), RichSpan::Keycap("A"),]
    );
    assert_eq!(
        parse_rich_line("Stray [open before [?] recovers"),
        vec![
            RichSpan::Text("Stray [open before "),
            RichSpan::Keycap("?"),
            RichSpan::Text(" recovers"),
        ]
    );

    // 5. Plain text compatibility (UTF-8 punctuation/symbols intact).
    assert_eq!(
        parse_rich_line("Plain copy (20 Hz → 20 kHz, ±12 dB)."),
        vec![RichSpan::Text("Plain copy (20 Hz → 20 kHz, ±12 dB).")]
    );
}

#[test]
fn rich_tour_card_renders_chips_terms_and_multiline_points_without_clipping() {
    const RICH_POINTS: &[TourPoint] = &[
        TourPoint::new(
            "Phase Modes",
            "`Dyn`: 0 ms (`Ahead` off).\n`Hyb` short delay, `Lin` zero phase, `FFT` high precision.",
        ),
        TourPoint::new(
            "Timing [A]",
            "Toggle [A] for auto timing, [Right-click] to solo (`Amber`), [Double-click] to reset.",
        ),
        TourPoint::new(
            "Status",
            "`Blue` sums cleanly, `Red` cancels, `Green` is active. Unclosed [ok",
        ),
    ];
    const RICH_STEPS: &[TourStep] = &[TourStep::new(
        "Phase Modes, Timing & Precision",
        "Use `Dyn` or `Lin` and press [?] anytime for context help.",
    )
    .target("top")
    .points(RICH_POINTS)];
    const RICH_TOUR: TourConfig = TourConfig::new("rich", RICH_STEPS);

    let mut b = Bench::new(SIZE);
    let mut state = TourState::default();
    state.open_at(0);
    for _ in 0..60 {
        b.frame(Input::default(), &mut |ui| {
            let t = Tokens::studio();
            let top = put("top", (20.0, 10.0, 160.0, 24.0), &t);
            let out = tour_overlay(ui, &t, &mut state, &RICH_TOUR, |_, _| None);
            stack([top].into_iter().chain(out.el))
                .fill(t.tone(Tone::Canvas))
                .full()
        });
    }

    let card = b.rect("rich::card");
    let body = b.rect("rich::body");
    let next = b.rect("rich::next");
    let close = b.rect("rich::close");
    assert!(
        within(card, SIZE),
        "rich tour card must stay inside viewport: {card:?}"
    );
    assert!(
        card.w >= 420.0 && card.w <= 440.0,
        "widened tour card should be ~436px wide: {card:?}"
    );
    assert!(
        body.h >= 100.0,
        "multi-line rich points must expand card body height without clipping: {body:?}"
    );
    for (name, r) in [("body", body), ("next", next), ("close", close)] {
        assert!(
            r.x >= card.x - 0.5
                && r.x + r.w <= card.x + card.w + 0.5
                && r.y >= card.y - 0.5
                && r.y + r.h <= card.y + card.h + 0.5,
            "rich card part `{name}` ({r:?}) must fit inside card ({card:?})"
        );
    }

    // Verify rendering succeeds cleanly to a pixmap with zero panics.
    let _px = b.render(1.0);
}

#[test]
fn long_multi_char_heading_chip_wraps_cleanly_inside_heading_column() {
    const LONG_HEADING_POINTS: &[TourPoint] = &[
        TourPoint::new(
            "Tolerance [Scroll / Right-click]",
            "[Scroll] widens the global corridor. [Right-click] a knot for per-point tolerance.",
        ),
        TourPoint::new(
            "Points & Snap [Double-click / Alt]",
            "[Double-click] adds or removes a knot; hold [Alt] to fine-drag.",
        ),
    ];
    const LONG_STEPS: &[TourStep] = &[TourStep::new(
        "Drawing Your Target",
        "Check long multi-char chips inside the 104 px heading column.",
    )
    .target("top")
    .points(LONG_HEADING_POINTS)];
    const LONG_TOUR: TourConfig = TourConfig::new("longhead", LONG_STEPS);

    let mut b = Bench::new(SIZE);
    let mut state = TourState::default();
    state.open_at(0);
    for _ in 0..60 {
        b.frame(Input::default(), &mut |ui| {
            let t = Tokens::studio();
            let top = put("top", (20.0, 10.0, 160.0, 24.0), &t);
            let out = tour_overlay(ui, &t, &mut state, &LONG_TOUR, |_, _| None);
            stack([top].into_iter().chain(out.el))
                .fill(t.tone(Tone::Canvas))
                .full()
        });
    }

    let card = b.rect("longhead::card");
    let body = b.rect("longhead::body");
    assert!(
        within(card, SIZE),
        "card with long heading chips must stay within viewport: {card:?}"
    );
    assert!(
        body.h >= 90.0,
        "wrapped multi-char heading chips must expand height rather than clipping: {body:?}"
    );
    assert!(
        body.x >= card.x - 0.5 && body.x + body.w <= card.x + card.w + 0.5,
        "body with long heading chips must not overflow card width: body={body:?}, card={card:?}"
    );
    let _px = b.render(1.0);
}

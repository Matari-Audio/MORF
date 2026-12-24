//! Emit-time plane and accent inheritance: colours follow the ancestors, and every retained path
//! (memos, keyed canvases) redraws when `(plane, accent)` changes around it.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use morf::geometry::vector::{Draw, Paint, Path};
use morf::prelude::*;
use morf::raw::*;
use morf::{Plane, PlaneContext, PlaneRole::*, plane_context};

const VIEW: Size = Size { w: 200.0, h: 200.0 };

fn frame(ui: &mut Ui, root: El) {
    let _ = ui.frame(root, Some(VIEW), Input::default(), 0.016).unwrap();
}

fn rgba(c: Color) -> [u8; 4] {
    c.to_srgb_rgba8()
}

/// The fill of every quad in paint order.
fn quads(ui: &Ui) -> Vec<[u8; 4]> {
    let fill = |cmd: &PaintCmd| match cmd {
        PaintCmd::Quad {
            fill: Some(Paint::Solid([r, g, b, a])),
            ..
        } => Some(rgba(Color::from_linear_rgba(morf::theme::LinearRgba::new(
            *r, *g, *b, *a,
        )))),
        _ => None,
    };
    ui.scene().commands.iter().filter_map(fill).collect()
}

fn planes(ui: &Ui, want: &[Plane]) -> Vec<[u8; 4]> {
    want.iter()
        .map(|&p| rgba(ui.color_tokens().plane(p)))
        .collect()
}

#[test]
fn containers_resolve_their_plane_from_their_ancestors() {
    for look in [Look::StudioDark, Look::PaperLight] {
        let mut ui = Ui::new(look);
        let leaf = || block(20.0, 20.0);
        let root = col([
            col([col([leaf().plane(Card)]).pad(4.0).plane(Card)])
                .pad(4.0)
                .plane(Card),
            col([leaf().plane(Well)]).pad(4.0).plane(Well),
            col([leaf().plane(Well)]).pad(4.0).plane(Overlay),
        ])
        .plane(Page);
        frame(&mut ui, root);
        use Plane::{Overlay as O, Page as P, Panel, Raised, Well as W};
        assert_eq!(
            quads(&ui),
            planes(&ui, &[P, Panel, Raised, O, W, P, O, W]),
            "{look:?}"
        );
    }
}

#[test]
fn an_inherited_accent_reaches_roles_and_an_inner_scope_wins() {
    let mut ui = Ui::default();
    let lamp = || block(8.0, 8.0).fill(Role::Accent);
    let root = col([
        lamp(),
        col([lamp(), lamp().accent(AccentScope::Info)]).accent(AccentScope::Danger),
        lamp(),
    ]);
    frame(&mut ui, root);
    let want = [
        AccentScope::Primary,
        AccentScope::Danger,
        AccentScope::Info,
        AccentScope::Primary,
    ]
    .map(|s| rgba(ui.color_tokens().accent(s).fill));
    assert_eq!(quads(&ui), want);
}

/// The same tree every frame except the wrapper's `(plane, accent)`; the memo's key never changes.
fn memoized(ui: &mut Ui, how: usize, role: PlaneRole, scope: Option<AccentScope>) -> El {
    let build = || {
        col([
            block(30.0, 10.0).plane(Card),
            block(10.0, 10.0).fill(Role::Accent),
            block(10.0, 10.0).fill(Role::Wash(40)),
        ])
    };
    let inner = match how {
        0 => build(),
        1 => ui.memo(7, 1, |_| build()),
        2 => ui.memo_token().memo(7, 1, build),
        // A memo inside a memo.
        _ => ui.memo(7, 1, |ui| {
            col([ui.memo(8, 1, |_| build()), block(5.0, 5.0)])
        }),
    };
    let mut wrap = col([inner]).pad(6.0).plane(role);
    wrap.accent = scope;
    wrap
}

#[test]
fn changing_plane_or_accent_busts_memo_replay_at_once() {
    let steps = [
        (Card, None),
        (Card, None),
        (Well, None),
        (Well, Some(AccentScope::Danger)),
        (Well, Some(AccentScope::Danger)),
        (Well, Some(AccentScope::Info)),
        (Overlay, Some(AccentScope::Info)),
        (Overlay, None),
        (Card, None),
    ];
    for how in 1..=3 {
        let mut ui = Ui::default();
        let mut last = None;
        for (i, step) in steps.into_iter().enumerate() {
            let root = memoized(&mut ui, how, step.0, step.1);
            frame(&mut ui, root);
            // Oracle: a fresh Ui that has nothing to replay.
            let mut fresh = Ui::default();
            let root = memoized(&mut fresh, how, step.0, step.1);
            frame(&mut fresh, root);
            let got = quads(&ui);
            assert_eq!(got, quads(&fresh), "memo {how} is stale at step {i}");
            if let Some((prev, colours)) = &last {
                assert_eq!(
                    *prev == step,
                    *colours == got,
                    "memo {how} step {i}: colours change exactly when the context does"
                );
            }
            last = Some((step, got));
        }
    }
}

#[test]
fn an_unchanged_context_still_replays_the_memo() {
    let mut ui = Ui::default();
    let mut drawings = Vec::new();
    for role in [Card, Card, Well, Well] {
        let root = memoized(&mut ui, 1, role, None);
        frame(&mut ui, root);
        drawings.push(ui.scene().keyed.first().unwrap().drawing);
    }
    assert_eq!(drawings[0], drawings[1], "same context replays");
    assert_ne!(drawings[1], drawings[2], "a new plane redraws");
    assert_eq!(drawings[2], drawings[3], "and is then replayed");
}

#[test]
fn a_plane_chained_onto_a_memo_handle_applies() {
    let mut ui = Ui::default();
    for role in [Card, Well, Card] {
        let root = ui.memo(3, 1, |_| block(20.0, 20.0)).plane(role);
        frame(&mut ui, root);
        let plane = Plane::Page.enter(role);
        assert_eq!(quads(&ui), planes(&ui, &[plane]));
    }
}

#[test]
fn keyed_canvases_are_kept_apart_per_context() {
    let (mut ui, calls) = (Ui::default(), Arc::new(AtomicUsize::new(0)));
    let seen = Arc::new(std::sync::Mutex::new(Vec::<PlaneContext>::new()));
    let painter = |calls: &Arc<AtomicUsize>, seen: &Arc<std::sync::Mutex<Vec<PlaneContext>>>| {
        let (calls, seen) = (calls.clone(), seen.clone());
        canvas_keyed(99, move |r| {
            calls.fetch_add(1, Relaxed);
            seen.lock().unwrap().push(plane_context());
            let mut p = Path::new();
            p.rect(morf::geometry::Rect {
                x: r.x,
                y: r.y,
                w: r.w,
                h: r.h,
            });
            vec![Draw::fill(p, Paint::Solid([1.0; 4]))]
        })
        .size(10.0, 10.0)
    };
    for _ in 0..3 {
        let root = col([
            col([painter(&calls, &seen)]).plane(Card),
            col([painter(&calls, &seen)]).plane(Well),
            col([painter(&calls, &seen)]).plane(Well),
        ]);
        frame(&mut ui, root);
    }
    let seen: Vec<_> = seen.lock().unwrap().iter().map(|c| c.plane).collect();
    assert_eq!(seen, [Plane::Panel, Plane::Well], "one drawing per context");
    assert_eq!(plane_context(), PlaneContext::default(), "nothing leaks");
}

#[test]
fn new_color_tokens_repaint_memos_and_equal_ones_do_not() {
    let mut ui = Ui::default();
    let light = morf::theme::derive(&Look::PaperLight.spec());
    let mut fills = Vec::new();
    for _ in 0..3 {
        let root = memoized(&mut ui, 1, Card, None);
        frame(&mut ui, root);
        fills.push((quads(&ui), ui.scene().keyed.first().unwrap().drawing));
        ui.set_color_tokens(&light);
    }
    assert_ne!(fills[0].0, fills[1].0, "the new theme shows at once");
    assert_eq!(fills[1], fills[2], "setting equal tokens keeps the replay");
}

#[test]
fn system_high_contrast_edges_every_plane_and_lifts_secondary_text() {
    let mut ui = Ui::default();
    ui.set_system_high_contrast();
    let spec = Look::StudioDark.spec();
    ui.set_color_tokens(&morf::theme::derive(&spec));
    assert_eq!(ui.color_tokens().dim, ui.color_tokens().ink);
    let edges = |ui: &mut Ui, plane| {
        let root = memoized(ui, 1, plane, None);
        frame(ui, root);
        ui.scene()
            .commands
            .iter()
            .filter(|c| format!("{c:?}").contains("Border"))
            .count()
    };
    assert!(edges(&mut ui, Card) > 0, "a card has an edge");
    assert_eq!(edges(&mut Ui::default(), Card), 0, "only when asked");
}

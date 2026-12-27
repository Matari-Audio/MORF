//! Independent oracle for `Ui::memo`: a twin `Ui` building the exact same tree without `Ui::memo` must
//! produce identical `ResolvedScene` commands, `node_count`, CPU pixels, damage rects, `rect`/`hovered`/
//! `focused`/`cursor` interaction state, and `KeyedSpan` reuse over random frames.

use morf::raw::Focus as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use morf::geometry::Point;
use morf::geometry::vector::{Cap, Draw, Paint, Path, StrokeStyle};
use morf::prelude::{
    A11y, Color, Cursor, El, Id, IntoEl, PointerInput, Rect, Ui, Vec2, block, col, row, stack, text,
};
use morf::raw::{CanvasKey, Pixmap, SoftwareRenderer, canvas_keyed};
use morf::{Button, Input, Key, KeyPress, Mods, Size};

const RACKS: usize = 6;
const KNOBS: usize = 4;

fn arc_draw(r: Rect, v: f32) -> Vec<Draw> {
    let mut arc = Path::new();
    arc.arc(
        Point {
            x: r.x + r.w * 0.5,
            y: r.y + r.h * 0.5,
        },
        r.w.min(r.h) * 0.38,
        -2.35,
        4.7 * v.max(0.05),
    );
    vec![Draw::stroke(
        arc,
        Paint::Solid([0.2 + 0.6 * v, 0.7, 1.0 - 0.5 * v, 1.0]),
        StrokeStyle {
            width: 1.5,
            cap: Cap::Round,
            ..StrokeStyle::default()
        },
    )]
}

#[allow(clippy::too_many_arguments)]
fn build_tree(
    ui: &mut Ui,
    vals: &[[f32; KNOBS]; RACKS],
    shown: &[bool; RACKS],
    gap: f32,
    parent_disabled: bool,
    parent_clip: bool,
    scroll_tab: u64,
    use_memo: bool,
    build_counts: Option<&Arc<[AtomicUsize; RACKS]>>,
) -> El {
    let mut rows = Vec::with_capacity(RACKS + 2);
    for r in 0..RACKS {
        if !shown[r] {
            continue;
        }
        let rk = (0..KNOBS)
            .fold(CanvasKey::new(0x6d65_6d6f).u64(r as u64), |k, c| {
                k.f32(vals[r][c])
            })
            .finish();
        let make_rack = |ui: &mut Ui| {
            if let Some(bc) = build_counts {
                bc[r].fetch_add(1, Relaxed);
            }
            let knobs = (0..KNOBS).map(|c| {
                let v = vals[r][c];
                let id = Id::from(format!("r{r}k{c}"));
                let ck = CanvasKey::new(0x4b4e_4f42)
                    .u64((r * KNOBS + c) as u64)
                    .f32(v)
                    .finish();
                let mut el = canvas_keyed(ck, move |b| arc_draw(b, v))
                    .size(20.0, 18.0)
                    .focusable()
                    .cursor(Cursor::Pointer)
                    .id(id);
                if c == 0 {
                    el = el.tip(format!("rack {r}"));
                }
                if c == 1 {
                    el = el.a11y(A11y::new("val", "textbox"));
                }
                el
            });
            let _ = ui;
            row(knobs)
                .gap(2.0)
                .pad(3.0)
                .fill(Color::oklch(0.22 + 0.02 * r as f32, 0.02, 250.0))
                .radius(4.0)
                .id(format!("rack{r}"))
        };
        let rack = if use_memo {
            ui.memo(r as u64, rk, make_rack)
        } else {
            make_rack(ui)
        };
        rows.push(rack);
    }
    // A memoized scrolled list (exercises scroll_key + scroll_gen invalidation).
    let sk = CanvasKey::new(0x5343_524c).u64(scroll_tab).finish();
    let make_scroll = |_ui: &mut Ui| {
        col((0..5)
            .map(|i| block(40.0, 16.0).fill(Color::oklch(0.3 + 0.05 * i as f32, 0.05, 180.0))))
        .gap(2.0)
        .w(50.0)
        .h(36.0)
        .scroll()
        .scroll_key(scroll_tab)
        .id("sc")
    };
    rows.push(if use_memo {
        ui.memo(100, sk, make_scroll)
    } else {
        make_scroll(ui)
    });
    // A nested memo + duplicate-slot fallback check.
    let nested_k = CanvasKey::new(0x4e45_5354).f32(vals[0][0]).finish();
    let make_nested = |ui: &mut Ui| {
        let inner_k = CanvasKey::new(0x494e_4e52).f32(vals[0][0]).finish();
        let inner = if use_memo {
            ui.memo(201, inner_k, |_| {
                text("ok").fill(Color::oklch(0.9, 0.01, 250.0))
            })
        } else {
            text("ok").fill(Color::oklch(0.9, 0.01, 250.0))
        };
        row([inner]).pad(2.0)
    };
    rows.push(if use_memo {
        ui.memo(200, nested_k, make_nested)
    } else {
        make_nested(ui)
    });

    let mut root = col(rows)
        .gap(gap)
        .pad(6.0)
        .fill(Color::oklch(0.12, 0.01, 260.0));
    if parent_disabled {
        root = root.disabled();
    }
    if parent_clip {
        root = root.clip();
    }
    root.into_el()
}

#[test]
fn memo_matches_unmemoized_twin_over_random_frames() {
    let counts: Arc<[AtomicUsize; RACKS]> = Arc::new(std::array::from_fn(|_| AtomicUsize::new(0)));
    let (mut memo_ui, mut twin_ui) = (Ui::default(), Ui::default());
    let (mut memo_ren, mut twin_ren) = (SoftwareRenderer::new(1, 1), SoftwareRenderer::new(1, 1));
    let mut vals = [[0.25f32; KNOBS]; RACKS];
    let mut shown = [true; RACKS];
    let (mut w, mut h, mut gap) = (260.0f32, 240.0f32, 3.0f32);
    let (mut p_dis, mut p_clip, mut scroll_tab) = (false, false, 0u64);
    let mut seed = 0x517c_c1b7_u32;
    let mut rnd = |n: u32| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed % n
    };
    let (mut reused_racks, mut dirty_racks, mut resizes) = (0usize, 0usize, 0usize);

    for f in 0..70u32 {
        let mut input = Input::default();
        if f > 0 {
            match rnd(9) {
                0 | 1 => {
                    let (r, c) = (rnd(RACKS as u32) as usize, rnd(KNOBS as u32) as usize);
                    vals[r][c] = 0.05 + 0.9 * (rnd(1000) as f32 / 1000.0);
                    dirty_racks += 1;
                }
                2 => {
                    w = 220.0 + rnd(80) as f32;
                    h = 210.0 + rnd(60) as f32;
                    resizes += 1;
                }
                3 => gap = 2.0 + rnd(5) as f32,
                4 => {
                    let r = rnd(RACKS as u32) as usize;
                    shown[r] = !shown[r];
                }
                5 => p_dis = !p_dis,
                6 => p_clip = !p_clip,
                7 => {
                    scroll_tab = scroll_tab.wrapping_add(1);
                    memo_ui.set_scroll_y("sc", 12.0);
                    twin_ui.set_scroll_y("sc", 12.0);
                }
                _ => {
                    input.pointer = PointerInput {
                        pos: Some(Vec2::new(15.0 + rnd(90) as f32, 15.0 + rnd(120) as f32)),
                        pressed: if f.is_multiple_of(2) {
                            Some(Button::Primary)
                        } else {
                            None
                        },
                        ..PointerInput::default()
                    };
                    if f.is_multiple_of(3) {
                        input.keys.push(KeyPress {
                            key: Key::Tab,
                            mods: Mods::default(),
                        });
                    }
                }
            }
        }
        let vp = Size::new(w, h);
        let before: [usize; RACKS] = std::array::from_fn(|r| counts[r].load(Relaxed));
        memo_ui.begin_frame(input.clone(), vp, 1.0 / 60.0);
        let m_tree = build_tree(
            &mut memo_ui,
            &vals,
            &shown,
            gap,
            p_dis,
            p_clip,
            scroll_tab,
            true,
            Some(&counts),
        );
        let m_cursor = memo_ui.end_frame(m_tree).cursor;

        twin_ui.begin_frame(input, vp, 1.0 / 60.0);
        let t_tree = build_tree(
            &mut twin_ui,
            &vals,
            &shown,
            gap,
            p_dis,
            p_clip,
            scroll_tab,
            false,
            None,
        );
        let t_cursor = twin_ui.end_frame(t_tree).cursor;

        assert_eq!(
            memo_ui.scene().node_count,
            twin_ui.scene().node_count,
            "frame {f}: node_count differs"
        );
        assert_eq!(
            format!("{:?}", memo_ui.scene().commands),
            format!("{:?}", twin_ui.scene().commands),
            "frame {f}: commands differ"
        );
        assert_eq!(m_cursor, t_cursor, "frame {f}: cursor differs");
        assert_eq!(
            memo_ui.focus_key(),
            twin_ui.focus_key(),
            "frame {f}: focus_key differs"
        );
        assert_eq!(
            memo_ui.scroll_y("sc"),
            twin_ui.scroll_y("sc"),
            "frame {f}: scroll_y differs"
        );
        for r in 0..RACKS {
            let rid = format!("rack{r}");
            assert_eq!(
                memo_ui.rect(rid.as_str()),
                twin_ui.rect(rid.as_str()),
                "frame {f}: rack{r} rect differs"
            );
            for c in 0..KNOBS {
                let kid = format!("r{r}k{c}");
                assert_eq!(
                    memo_ui.rect(kid.as_str()),
                    twin_ui.rect(kid.as_str()),
                    "frame {f}: {kid} rect differs"
                );
                assert_eq!(
                    memo_ui.hovered(kid.as_str()),
                    twin_ui.hovered(kid.as_str()),
                    "frame {f}: {kid} hovered differs"
                );
            }
            if shown[r] && counts[r].load(Relaxed) == before[r] {
                reused_racks += 1;
            }
        }

        // Verify CPU rendered pixels + damage match twin on every 5th frame (and frame 0/1).
        if f < 4 || f % 5 == 0 {
            let (pw, ph) = (w as u32, h as u32);
            let (mut mp, mut tp) = (Pixmap::new(pw, ph), Pixmap::new(pw, ph));
            memo_ren.render_scene_scaled(memo_ui.scene(), 1.0, &mut mp);
            twin_ren.render_scene_scaled(twin_ui.scene(), 1.0, &mut tp);
            assert!(mp.data() == tp.data(), "frame {f}: CPU pixels differ");
            assert_eq!(
                memo_ren.last_damage_rects(),
                twin_ren.last_damage_rects(),
                "frame {f}: damage differs"
            );
        }
    }
    assert!(
        reused_racks > 100 && dirty_racks > 0 && resizes > 0,
        "insufficient exercise: reused={reused_racks}, dirty={dirty_racks}, resizes={resizes}"
    );
}

#[test]
fn memo_token_outer_overrides_and_cross_ui_clone_match_twin() {
    let mut ui_memo = Ui::new(morf::Look::StudioDark);
    let mut ui_ref = Ui::new(morf::Look::StudioDark);
    let mut builds = 0usize;
    let vp = Size::new(240.0, 120.0);

    let cases = [
        (0.25f32, Some((40.0f32, 24.0f32)), false, false),
        (0.25, Some((40.0, 24.0)), false, false),
        (0.25, Some((64.0, 32.0)), false, true),
        (0.25, Some((64.0, 32.0)), false, true),
        (0.25, None, true, false),
        (0.75, Some((40.0, 24.0)), false, false),
    ];

    for (step, &(val, sz, pill, dis)) in cases.iter().enumerate() {
        let b0 = builds;
        ui_memo.begin_frame(Input::default(), vp, 0.016);
        let tok = ui_memo.memo_token();
        let make_inner = || {
            col([block(20.0, 12.0)
                .fill(Color::oklch(0.3 + val * 0.5, 0.1, 200.0))
                .radius(2.0)])
            .pad(2.0)
            .fill(Color::oklch(0.2, 0.01, 260.0))
            .focusable()
            .id("ctrl")
        };
        let mut el_m = tok.memo(42, CanvasKey::new(42).f32(val).finish(), || {
            builds += 1;
            make_inner()
        });
        let mut el_r = make_inner();
        if let Some((w, h)) = sz {
            el_m = el_m.size(w, h);
            el_r = el_r.size(w, h);
        }
        if pill {
            el_m = el_m.pill();
            el_r = el_r.pill();
        }
        if dis {
            el_m = el_m.disabled();
            el_r = el_r.disabled();
        }
        let root_m = row([el_m]).pad(8.0);
        let root_r = row([el_r]).pad(8.0);
        let cloned_m = root_m.clone();

        ui_memo.end_frame(root_m);
        ui_ref.begin_frame(Input::default(), vp, 0.016);
        ui_ref.end_frame(root_r);

        let want_built = step == 0 || step == 5;
        assert_eq!(
            builds > b0,
            want_built,
            "step {step}: builds={builds} b0={b0}"
        );
        assert_eq!(
            ui_memo.rect("ctrl"),
            ui_ref.rect("ctrl"),
            "step {step}: rect mismatch"
        );
        assert_eq!(
            format!("{:?}", ui_memo.scene().commands),
            format!("{:?}", ui_ref.scene().commands),
            "step {step}: cmds mismatch"
        );

        let mut fresh = Ui::new(morf::Look::StudioDark);
        fresh
            .frame(cloned_m, Some(vp), Input::default(), 0.016)
            .expect("fresh");
        assert_eq!(
            format!("{:?}", fresh.scene().commands),
            format!("{:?}", ui_ref.scene().commands),
            "step {step}: cross-Ui clone mismatch"
        );
    }
}

#[test]
fn nested_memo_survives_1250_cached_frames_and_layout_gen_bump() {
    let mut memo_ui = Ui::new(morf::Look::StudioDark);
    let mut twin_ui = Ui::new(morf::Look::StudioDark);
    let vp = Size::new(400.0, 200.0);
    let (mut outer_builds, mut mid_builds, mut inner_builds, mut tok_builds) =
        (0usize, 0usize, 0usize, 0usize);

    for f in 0..=1255usize {
        // Non-resize layout_gen bump on frame 1250: sibling width changes while outer memo key stays constant.
        let sibling_w = if f >= 1250 { 90.0 } else { 40.0 };

        memo_ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
        let tok = memo_ui.memo_token();
        let outer_m = memo_ui.memo(100, 0xA001, |ui| {
            outer_builds += 1;
            let mid = ui.memo(200, 0xB001, |ui| {
                mid_builds += 1;
                let inner = ui.memo(300, 0xC001, |_| {
                    inner_builds += 1;
                    col([
                        block(80.0, 32.0)
                            .fill(Color::oklch(0.65, 0.16, 145.0))
                            .id("inner_box"),
                        text("Nested").id("inner_txt"),
                    ])
                    .gap(4.0)
                });
                let tok_inner = tok.memo(301, 0xD001, || {
                    tok_builds += 1;
                    block(60.0, 24.0)
                        .fill(Color::oklch(0.6, 0.18, 250.0))
                        .id("tok_inner_box")
                });
                row([inner, tok_inner]).gap(8.0).id("mid_row")
            });
            col([mid]).pad(6.0).id("outer_col")
        });
        let root_m = row([block(sibling_w, 20.0).id("sibling"), outer_m])
            .gap(6.0)
            .size(400.0, 200.0);
        memo_ui.end_frame(root_m);

        twin_ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
        let outer_t = col([row([
            col([
                block(80.0, 32.0)
                    .fill(Color::oklch(0.65, 0.16, 145.0))
                    .id("inner_box"),
                text("Nested").id("inner_txt"),
            ])
            .gap(4.0),
            block(60.0, 24.0)
                .fill(Color::oklch(0.6, 0.18, 250.0))
                .id("tok_inner_box"),
        ])
        .gap(8.0)
        .id("mid_row")])
        .pad(6.0)
        .id("outer_col");
        let root_t = row([block(sibling_w, 20.0).id("sibling"), outer_t])
            .gap(6.0)
            .size(400.0, 200.0);
        twin_ui.end_frame(root_t);

        if matches!(f, 0 | 605 | 1205 | 1250 | 1255) {
            for id in [
                "outer_col",
                "mid_row",
                "inner_box",
                "inner_txt",
                "tok_inner_box",
            ] {
                let got = memo_ui.rect(id);
                let want = twin_ui.rect(id);
                assert_eq!(got, want, "frame {f}: rect mismatch for {id}");
                let r = got.expect("rect present");
                assert!(
                    r.w >= 10.0 && r.h >= 10.0,
                    "frame {f}: {id} collapsed to {r:?}"
                );
            }
            assert_eq!(
                format!("{:?}", memo_ui.scene().commands),
                format!("{:?}", twin_ui.scene().commands),
                "frame {f}: paint commands diverged from un-memoized twin",
            );
        }
    }
    assert_eq!(
        (outer_builds, mid_builds, inner_builds, tok_builds),
        (1, 1, 1, 1)
    );
}

#[test]
fn dead_nested_memo_is_still_evicted_after_keep_window() {
    let mut ui = Ui::new(morf::Look::StudioDark);
    let vp = Size::new(240.0, 120.0);
    let (outer_b, inner_b, tok_b) = (
        AtomicUsize::new(0),
        AtomicUsize::new(0),
        AtomicUsize::new(0),
    );

    let run_with_memo = |ui: &mut Ui| {
        ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
        let tok = ui.memo_token();
        let m = ui.memo(500, 0xE001, |ui| {
            outer_b.fetch_add(1, Relaxed);
            let inner = ui.memo(501, 0xE002, |_| {
                inner_b.fetch_add(1, Relaxed);
                block(40.0, 20.0)
            });
            let shared = tok.memo(502, 0xE003, || {
                tok_b.fetch_add(1, Relaxed);
                block(30.0, 20.0)
            });
            row([inner, shared])
        });
        ui.end_frame(m);
    };

    run_with_memo(&mut ui);
    assert_eq!(
        (
            outer_b.load(Relaxed),
            inner_b.load(Relaxed),
            tok_b.load(Relaxed)
        ),
        (1, 1, 1)
    );

    // Drop the outer memo for > 1200 frames (2 sweep windows) so both outer and nested slots must be swept.
    for _ in 0..1250 {
        ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
        ui.end_frame(block(10.0, 10.0));
    }

    run_with_memo(&mut ui);
    assert_eq!(
        (
            outer_b.load(Relaxed),
            inner_b.load(Relaxed),
            tok_b.load(Relaxed)
        ),
        (2, 2, 2),
        "unreferenced outer and nested memos must be evicted"
    );
}

#[test]
fn passthrough_overlay_parent_allows_child_memo_spans_to_record_and_replay() {
    let mut memo_ui = Ui::new(morf::Look::StudioDark);
    let mut twin_ui = Ui::new(morf::Look::StudioDark);
    let vp = Size::new(400.0, 200.0);
    let mut card_a_builds = 0usize;
    let mut card_b_builds = 0usize;

    let mut last_card_a_drawing = None;
    for f in 0..5u64 {
        // Frame 0..2: root hits on 1..2. Frame 3..4: root & card_b rebuild while card_a hits!
        let root_key = if f < 3 { 1 } else { 2 + (f - 3) };
        let card_b_key = root_key;

        memo_ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
        let root_m = memo_ui.memo(900, root_key, |ui| {
            let card_a = ui.memo(901, 0xCA01, |_| {
                card_a_builds += 1;
                col([
                    block(120.0, 40.0)
                        .fill(Color::oklch(0.62, 0.16, 200.0))
                        .id("card_a_box"),
                    text("Card A").id("card_a_txt"),
                ])
                .gap(4.0)
                .id("card_a")
            });
            let card_b = ui.memo(902, card_b_key, |_| {
                card_b_builds += 1;
                col([
                    block(120.0, 40.0)
                        .fill(Color::oklch(0.55, 0.16, 40.0 + card_b_key as f32 * 5.0))
                        .id("card_b_box"),
                    text(format!("Card B {card_b_key}")).id("card_b_txt"),
                ])
                .gap(4.0)
                .id("card_b")
            });
            // Root contains an overlay, forcing it into passthrough so child memos record & replay directly.
            let badge = block(24.0, 14.0)
                .fill(Color::oklch(0.75, 0.15, 120.0))
                .overlay()
                .id("root_ov");
            stack([row([card_a, card_b]).gap(8.0), badge]).size(400.0, 200.0)
        });
        memo_ui.end_frame(root_m);

        twin_ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
        let root_t = stack([
            row([
                col([
                    block(120.0, 40.0)
                        .fill(Color::oklch(0.62, 0.16, 200.0))
                        .id("card_a_box"),
                    text("Card A").id("card_a_txt"),
                ])
                .gap(4.0)
                .id("card_a"),
                col([
                    block(120.0, 40.0)
                        .fill(Color::oklch(0.55, 0.16, 40.0 + card_b_key as f32 * 5.0))
                        .id("card_b_box"),
                    text(format!("Card B {card_b_key}")).id("card_b_txt"),
                ])
                .gap(4.0)
                .id("card_b"),
            ])
            .gap(8.0),
            block(24.0, 14.0)
                .fill(Color::oklch(0.75, 0.15, 120.0))
                .overlay()
                .id("root_ov"),
        ])
        .size(400.0, 200.0);
        twin_ui.end_frame(root_t);

        assert_eq!(
            format!("{:?}", memo_ui.scene().commands),
            format!("{:?}", twin_ui.scene().commands),
            "frame {f}: commands diverged from unmemoized twin",
        );
        for id in [
            "card_a",
            "card_a_box",
            "card_a_txt",
            "card_b",
            "card_b_box",
            "card_b_txt",
            "root_ov",
        ] {
            assert_eq!(
                memo_ui.rect(id),
                twin_ui.rect(id),
                "frame {f}: rect mismatch for {id}"
            );
        }
        // Frame 0 discovers passthrough on root; frames 1+ must publish keyed spans for child cards,
        // and card_a's drawing id must remain stable across frames 1..4 (replaying even when root & card_b rebuild!).
        if f >= 1 {
            assert!(
                memo_ui.scene().keyed.len() >= 2,
                "frame {f}: expected child memo keyed spans, got {:?}",
                memo_ui.scene().keyed
            );
            let card_a_drawing = memo_ui.scene().keyed[0].drawing;
            if let Some(prev) = last_card_a_drawing {
                assert_eq!(
                    card_a_drawing, prev,
                    "frame {f}: card_a span must replay without re-emitting"
                );
            }
            last_card_a_drawing = Some(card_a_drawing);
        }
    }
    assert_eq!(card_a_builds, 1, "card_a should build once");
    assert_eq!(card_b_builds, 3, "card_b should build on keys 1, 2, 3");
}

#[test]
fn surface_flags_matches_surfaces_for_focusable_and_disabled() {
    let mut ui = Ui::new(morf::Look::StudioDark);
    let vp = Size::new(320.0, 160.0);
    ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
    let root = row([
        block(40.0, 20.0).id("plain"),
        block(40.0, 20.0).focusable().id("focusable"),
        block(40.0, 20.0).disabled().id("disabled"),
        block(40.0, 20.0).focusable().disabled().id("both"),
    ])
    .gap(8.0)
    .size(320.0, 160.0);
    ui.end_frame(root);

    let via_iter: std::collections::HashMap<_, _> =
        ui.surfaces().map(|(id, r, f, d)| (id, (r, f, d))).collect();
    for name in ["plain", "focusable", "disabled", "both"] {
        let got = ui.surface_flags(name).expect("surface present");
        let want = via_iter[&morf::prelude::Id::of(name)];
        assert_eq!(got, want, "surface_flags mismatch for {name}");
    }
    assert!(!ui.surface_flags("plain").unwrap().1);
    assert!(!ui.surface_flags("plain").unwrap().2);
    assert!(ui.surface_flags("focusable").unwrap().1);
    assert!(!ui.surface_flags("focusable").unwrap().2);
    assert!(!ui.surface_flags("disabled").unwrap().1);
    assert!(ui.surface_flags("disabled").unwrap().2);
    assert!(ui.surface_flags("both").unwrap().2);
    assert!(ui.surface_flags("missing").is_none());
}

#[test]
fn nested_outer_memo_replays_as_single_span_and_clean_children_replay_on_outer_miss() {
    let mut memo_ui = Ui::new(morf::Look::StudioDark);
    let mut twin_ui = Ui::new(morf::Look::StudioDark);
    let (mut memo_ren, mut twin_ren) = (SoftwareRenderer::new(1, 1), SoftwareRenderer::new(1, 1));
    let vp = Size::new(420.0, 220.0);
    const N: usize = 16;
    let mut vals = [0.5f32; N];
    let mut outer_builds = 0usize;
    let mut inner_builds = [0usize; N];
    let mut first_outer_drawing = None;

    for f in 0..8usize {
        // Frames 0..=2: panel unchanged, sibling meter bar changes height (bumping global layout_gen!).
        // Frame 3: 1 of 16 inner controls changes -> outer misses, 15/16 inner controls hit.
        // Frames 4..=7: panel unchanged again while sibling meter keeps ticking.
        let meter_h = 10.0 + (f % 4) as f32 * 8.0;
        if f == 3 {
            vals[7] = 0.9;
        }
        let outer_key = vals
            .iter()
            .fold(CanvasKey::new(0x5041_4e4c), |k, &v| k.f32(v))
            .finish();

        memo_ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
        let tok = memo_ui.memo_token();
        let panel_m = memo_ui.memo(700, outer_key, |ui| {
            outer_builds += 1;
            let kids: Vec<El> = (0..N)
                .map(|i| {
                    let v = vals[i];
                    let ik = CanvasKey::new(0x494e_4e00 + i as u64).f32(v).finish();
                    if i % 2 == 0 {
                        ui.memo(701 + i as u64, ik, |_| {
                            inner_builds[i] += 1;
                            block(16.0, 16.0)
                                .fill(Color::oklch(0.3 + v * 0.4, 0.12, 200.0))
                                .id(format!("ctl_{i}"))
                        })
                    } else {
                        tok.memo(701 + i as u64, ik, || {
                            inner_builds[i] += 1;
                            block(16.0, 16.0)
                                .fill(Color::oklch(0.3 + v * 0.4, 0.12, 120.0))
                                .id(format!("ctl_{i}"))
                        })
                    }
                })
                .collect();
            row(kids)
                .gap(2.0)
                .pad(4.0)
                .fill(Color::oklch(0.18, 0.01, 250.0))
                .id("panel_outer")
        });
        let meter_m = col([block(20.0, meter_h)
            .fill(Color::oklch(0.7, 0.2, 140.0))
            .id("meter_bar")])
        .size(24.0, 60.0);
        memo_ui.end_frame(row([panel_m, meter_m]).gap(6.0).pad(4.0).size(420.0, 220.0));

        twin_ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
        let kids_t: Vec<El> = (0..N)
            .map(|i| {
                let v = vals[i];
                let hue = if i % 2 == 0 { 200.0 } else { 120.0 };
                block(16.0, 16.0)
                    .fill(Color::oklch(0.3 + v * 0.4, 0.12, hue))
                    .id(format!("ctl_{i}"))
            })
            .collect();
        let panel_t = row(kids_t)
            .gap(2.0)
            .pad(4.0)
            .fill(Color::oklch(0.18, 0.01, 250.0))
            .id("panel_outer");
        let meter_t = col([block(20.0, meter_h)
            .fill(Color::oklch(0.7, 0.2, 140.0))
            .id("meter_bar")])
        .size(24.0, 60.0);
        twin_ui.end_frame(row([panel_t, meter_t]).gap(6.0).pad(4.0).size(420.0, 220.0));

        assert_eq!(
            memo_ui.scene().node_count,
            twin_ui.scene().node_count,
            "frame {f}: node_count"
        );
        assert_eq!(
            format!("{:?}", memo_ui.scene().commands),
            format!("{:?}", twin_ui.scene().commands),
            "frame {f}: commands"
        );
        assert_eq!(
            memo_ui.rect("panel_outer"),
            twin_ui.rect("panel_outer"),
            "frame {f}: outer rect"
        );
        assert_eq!(
            memo_ui.rect("ctl_7"),
            twin_ui.rect("ctl_7"),
            "frame {f}: ctl_7 rect"
        );

        // Outer memo must publish ONE outermost KeyedSpan covering all 16 controls + panel background (17 cmds),
        // never degrading to passthrough!
        assert_eq!(
            memo_ui.scene().keyed.len(),
            1,
            "frame {f}: expected 1 outermost KeyedSpan, got {:?}",
            memo_ui.scene().keyed
        );
        assert_eq!(
            memo_ui.scene().keyed[0].len,
            N + 1,
            "frame {f}: outer span must cover panel + all {N} controls"
        );
        let cur_drawing = memo_ui.scene().keyed[0].drawing;
        if f == 0 {
            first_outer_drawing = Some(cur_drawing);
        }
        if f == 1 || f == 2 {
            // Even though meter_h changed (bumping global layout_gen), outer panel did NOT move and has no dynamic layout -> replays!
            assert_eq!(
                Some(cur_drawing),
                first_outer_drawing,
                "frame {f}: outer memo must replay across unrelated layout_gen bump"
            );
        }
        if f == 3 {
            assert_ne!(
                Some(cur_drawing),
                first_outer_drawing,
                "frame 3: dirty outer memo must emit a fresh drawing"
            );
            first_outer_drawing = Some(cur_drawing);
        }
        if f >= 4 {
            assert_eq!(
                Some(cur_drawing),
                first_outer_drawing,
                "frame {f}: outer memo must replay again after rebuild"
            );
        }

        let (mut mp, mut tp) = (Pixmap::new(420, 220), Pixmap::new(420, 220));
        memo_ren.render_scene_scaled(memo_ui.scene(), 1.0, &mut mp);
        twin_ren.render_scene_scaled(twin_ui.scene(), 1.0, &mut tp);
        assert!(
            mp.data() == tp.data(),
            "frame {f}: pixels diverged from unmemoized twin"
        );
    }

    assert_eq!(
        outer_builds, 2,
        "outer panel should build on frame 0 and frame 3 only"
    );
    for (i, &b) in inner_builds.iter().enumerate() {
        let want = if i == 7 { 2 } else { 1 };
        assert_eq!(
            b, want,
            "inner control {i} built {b} times (expected {want})"
        );
    }
}

#[test]
fn memo_and_memo_token_invalidate_when_theme_gen_changes_and_cache_otherwise() {
    let mut ui = Ui::new(morf::Look::StudioDark);
    let light_colors = *Ui::new(morf::Look::PaperLight).color_tokens();
    let mut direct_builds = 0usize;
    let mut token_builds = 0usize;

    let step = |ui: &mut Ui, direct_builds: &mut usize, token_builds: &mut usize| {
        ui.begin_frame(Input::default(), Size::new(240.0, 120.0), 0.016);
        let tok = ui.memo_token();
        let a = ui.memo(4101, 0xCAFE, |ui| {
            *direct_builds += 1;
            let fill = ui.color_tokens().field;
            block(60.0, 40.0).fill(fill)
        });
        let bg = ui.color_tokens().field;
        let b = tok.memo(4102, 0xBEEF, || {
            *token_builds += 1;
            block(60.0, 40.0).fill(bg)
        });
        let _ = ui.end_frame(row([a, b]));
    };

    // Frame 0: initial build populates both memo slots.
    step(&mut ui, &mut direct_builds, &mut token_builds);
    assert_eq!((direct_builds, token_builds), (1, 1));

    // Frame 1: unchanged theme_gen & key -> both stay cached.
    step(&mut ui, &mut direct_builds, &mut token_builds);
    assert_eq!(
        (direct_builds, token_builds),
        (1, 1),
        "memos must remain cached when theme_gen and key are unchanged"
    );

    // Frame 2: theme change increments theme_gen -> both must rebuild with new theme colors.
    let before_gen = ui.theme_gen();
    ui.set_color_tokens(&light_colors);
    assert!(
        ui.theme_gen() > before_gen,
        "set_color_tokens must increment theme_gen"
    );
    step(&mut ui, &mut direct_builds, &mut token_builds);
    assert_eq!(
        (direct_builds, token_builds),
        (2, 2),
        "ui.memo and MemoToken::memo must rebuild when theme_gen increments"
    );

    // Frame 3: unchanged again after theme switch -> both stay cached.
    step(&mut ui, &mut direct_builds, &mut token_builds);
    assert_eq!(
        (direct_builds, token_builds),
        (2, 2),
        "memos must stay cached once rebuilt under the new theme_gen"
    );
}

#[test]
fn toggling_overlay_inside_outer_memo_never_panics_on_child_memo_span_splice() {
    let mut memo_ui = Ui::new(morf::Look::StudioDark);
    let mut twin_ui = Ui::new(morf::Look::StudioDark);
    let vp = Size::new(400.0, 220.0);

    // Sequence of (show_overlay, outer_key, dirty_b_key):
    // 0-1: overlay present -> outer memo is passthrough; child container records >=2 inner memo spans.
    // 2-3: overlay dismissed -> outer memo collapses to 1 memo_span; clean child must not splice with
    //      stale inside_memo=false ranges.
    // 4-5: overlay returns while outer & sibling rebuild and clean inner memo splices -> must stay in
    //      bounds of prev.memo_spans and match the unmemoized twin.
    let frames = [
        (true, 1u64, 1u64),
        (true, 1, 1),
        (false, 2, 1),
        (false, 2, 1),
        (true, 3, 2),
        (true, 4, 3),
        (false, 5, 3),
        (true, 6, 4),
    ];

    for (f, &(show_overlay, outer_key, b_key)) in frames.iter().enumerate() {
        memo_ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
        let root_m = memo_ui.memo(950, outer_key, |ui| {
            let inner_a = ui.memo(951, 0xA001, |_| {
                block(80.0, 40.0)
                    .fill(Color::oklch(0.62, 0.16, 200.0))
                    .id("inner_a")
            });
            let inner_b = ui.memo(952, b_key, |_| {
                block(80.0, 40.0)
                    .fill(Color::oklch(0.55, 0.16, 40.0 + b_key as f32 * 5.0))
                    .id("inner_b")
            });
            let inner_c = ui.memo(953, 0xC001, |_| {
                block(80.0, 40.0)
                    .fill(Color::oklch(0.58, 0.14, 140.0))
                    .id("inner_c")
            });
            let group = row([inner_a, inner_b, inner_c]).gap(6.0).id("inner_group");
            let mut children = vec![group];
            if show_overlay {
                children.push(
                    block(24.0, 14.0)
                        .fill(Color::oklch(0.75, 0.15, 120.0))
                        .overlay()
                        .id("toggle_ov"),
                );
            }
            stack(children).size(400.0, 220.0).id("outer_stack")
        });
        memo_ui.end_frame(root_m);

        twin_ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
        let mut twin_children = vec![
            row([
                block(80.0, 40.0)
                    .fill(Color::oklch(0.62, 0.16, 200.0))
                    .id("inner_a"),
                block(80.0, 40.0)
                    .fill(Color::oklch(0.55, 0.16, 40.0 + b_key as f32 * 5.0))
                    .id("inner_b"),
                block(80.0, 40.0)
                    .fill(Color::oklch(0.58, 0.14, 140.0))
                    .id("inner_c"),
            ])
            .gap(6.0)
            .id("inner_group"),
        ];
        if show_overlay {
            twin_children.push(
                block(24.0, 14.0)
                    .fill(Color::oklch(0.75, 0.15, 120.0))
                    .overlay()
                    .id("toggle_ov"),
            );
        }
        let root_t = stack(twin_children).size(400.0, 220.0).id("outer_stack");
        twin_ui.end_frame(root_t);

        assert_eq!(
            format!("{:?}", memo_ui.scene().commands),
            format!("{:?}", twin_ui.scene().commands),
            "frame {f} (show_overlay={show_overlay}): commands diverged from unmemoized twin",
        );
    }
}

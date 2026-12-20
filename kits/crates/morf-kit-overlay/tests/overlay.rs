//! Integration and regression tests for `morf-kit-overlay`: `select`, `menu`, `drawer`, and the
//! pinned-popup width regression oracle across all 3 studio families.

use std::path::Path;

use morf::Ui;
use morf::prelude::{Key, Len, Vec2, col, row};
use morf_kit::testing::{Bench, centre};
use morf_kit::{Face, Family, Tokens, Tone, Type, ink_text};
use morf_kit_overlay::{
    FilePathAction, FilePathMenuActions, clamped_modal_bounds, drawer, file_path_menu, menu, select,
};

#[test]
fn opens_picks_and_closes() {
    let t = Tokens::default();
    let options = ["Low", "Mid", "High"];
    let mut sel = 0;
    let mut changes = 0;
    let mut b = Bench::new((t.size.knob * 6.0, t.size.knob * 6.0));
    let mut build = |ui: &mut Ui| {
        let r = select(ui, &t, "q", &mut sel, &options);
        changes += usize::from(r.changed);
        col([r.el.w(t.size.knob * 2.0)]).pad(t.space.m)
    };
    b.frame(Default::default(), &mut build);
    b.click(centre(b.rect("q")), &mut build);
    let items: Vec<_> = (0..options.len())
        .map(|i| b.rect(&format!("q:{i}")))
        .collect();
    let trig = b.rect("q");
    assert!(
        items.iter().all(|r| r.y >= trig.y + trig.h - 0.5),
        "menu sits under its trigger: {items:?} vs {trig:?}"
    );
    b.click(centre(items[2]), &mut build);
    b.frame(Default::default(), &mut build);
    assert!(b.ui.rect("q:menu").is_none(), "picking closes the menu");
    b.click(centre(b.rect("q")), &mut build);
    b.key(Key::Escape, &mut build);
    b.frame(Default::default(), &mut build);
    let closed = b.ui.rect("q:menu").is_none();
    drop(build);
    assert_eq!((sel, changes), (2, 1));
    assert!(closed, "Escape closes it");
}

#[test]
fn menu_picks_once_and_closes_outside() {
    let t = Tokens::default();
    let items = ["Cut", "Copy", "Paste"];
    let (mut open, mut picks) = (true, Vec::new());
    let mut b = Bench::new((t.size.knob * 6.0, t.size.knob * 6.0));
    let mut build = |ui: &mut Ui| {
        let (m, pick) = menu(ui, &t, "edit", &mut open, &items);
        picks.extend(pick);
        col([
            row([ink_text(
                &t,
                "Edit",
                Type::Label,
                Face::Body,
                t.tone(Tone::Ink),
            )])
            .w(t.size.knob * 2.0)
            .h(t.size.control)
            .id("edit"),
            m,
        ])
        .pad(t.space.m)
    };
    b.frame(Default::default(), &mut build);
    b.frame(Default::default(), &mut build);
    let anchor = b.rect("edit");
    let rows: Vec<_> = (0..items.len())
        .map(|i| b.rect(&format!("edit:{i}")))
        .collect();
    assert!(
        rows.windows(2).all(|w| w[1].y > w[0].y),
        "items stack: {rows:?}"
    );
    assert!(rows[0].y >= anchor.y + anchor.h - 0.5, "under the anchor");
    b.click(centre(rows[1]), &mut build);
    b.frame(Default::default(), &mut build);
    assert!(b.ui.rect("edit:menu").is_none(), "a pick closes it");
    drop(build);
    assert_eq!((picks.as_slice(), open), (&[1][..], false));

    let (mut open, mut picked) = (true, false);
    let mut build = |ui: &mut Ui| {
        let (m, pick) = menu(ui, &t, "edit", &mut open, &items);
        picked |= pick.is_some();
        col([row([]).w(t.size.knob).h(t.size.control).id("edit"), m]).pad(t.space.m)
    };
    b.frame(Default::default(), &mut build);
    b.frame(Default::default(), &mut build);
    let far = Vec2::new(t.size.knob * 5.5, t.size.knob * 5.5);
    b.click(far, &mut build);
    drop(build);
    assert!(!open && !picked, "a press outside closes without a pick");
}

/// Regression oracle: pinned `select` and `menu` popups must size to `max(anchor_w, content_w)`
/// and NEVER stretch across the root viewport width (`menu_rect.w < viewport_w * 0.5`).
#[test]
fn select_and_menu_popups_never_stretch_to_viewport_width() {
    let viewport_w = 1000.0_f32;
    let trigger_w = 140.0_f32;
    let options = ["LP 12dB", "LP 24dB", "BP 12dB", "Notch"];
    for family in [Family::Studio, Family::Graphite, Family::Obsidian] {
        let t = Tokens::for_family(family);
        let mut sel = 1;
        let mut b = Bench::new((viewport_w, 400.0));
        let mut build = |ui: &mut Ui| {
            let r = select(ui, &t, "filt", &mut sel, &options);
            col([r.el.w(trigger_w)]).pad(20.0)
        };
        b.frame(Default::default(), &mut build);
        b.click(centre(b.rect("filt")), &mut build);
        let trig = b.rect("filt");
        let popup = b.rect("filt:menu");
        assert!(
            popup.w >= trig.w - 0.5,
            "{family:?}: select popup ({popup:?}) narrower than trigger ({trig:?})"
        );
        assert!(
            popup.w < viewport_w * 0.5,
            "{family:?}: select popup stretched to viewport width: {} vs {viewport_w}",
            popup.w
        );

        let mut open = true;
        let mut bm = Bench::new((viewport_w, 400.0));
        let mut build_m = |ui: &mut Ui| {
            let (m, _) = menu(ui, &t, "act", &mut open, &options);
            col([row([]).w(trigger_w).h(t.size.control).id("act"), m]).pad(20.0)
        };
        bm.frame(Default::default(), &mut build_m);
        bm.frame(Default::default(), &mut build_m);
        let anchor = bm.rect("act");
        let mrect = bm.rect("act:menu");
        assert!(
            mrect.w >= anchor.w - 0.5 && mrect.w < viewport_w * 0.5,
            "{family:?}: menu popup width {} out of bounds (anchor {}, viewport {viewport_w})",
            mrect.w,
            anchor.w
        );
    }
}

#[test]
fn drawer_stacks_its_title_over_a_scrolling_body() {
    let t = Tokens::default();
    let mut b = Bench::new((t.size.knob * 6.0, t.size.knob * 4.0));
    let mut build = |_: &mut Ui| {
        let rows = (0..40)
            .map(|i| {
                ink_text(
                    &t,
                    format!("row {i}"),
                    Type::Label,
                    Face::Body,
                    t.tone(Tone::Ink),
                )
                .id(format!("r{i}"))
            })
            .collect();
        col([drawer(&t, "fx", "Effects", vec![], rows)])
            .h(Len::Fill)
            .pad(t.space.m)
    };
    b.frame(Default::default(), &mut build);
    let (panel, body) = (b.rect("fx"), b.rect("fx.body"));
    assert!(body.y > panel.y && body.y + body.h <= panel.y + panel.h + 0.5);
    assert!(
        b.rect("r39").y > body.y + body.h,
        "the rows run past the body, which scrolls"
    );
}

#[test]
fn clamped_modal_bounds_handles_normal_small_and_hostile_viewports() {
    // Preferred fits comfortably inside viewport - 2*margin.
    assert_eq!(
        clamped_modal_bounds((1280.0, 720.0), (600.0, 420.0), (320.0, 240.0), 24.0),
        (600.0, 420.0)
    );

    // Preferred exceeds available space: clamps to viewport - 2*margin.
    assert_eq!(
        clamped_modal_bounds((500.0, 400.0), (640.0, 480.0), (320.0, 240.0), 20.0),
        (460.0, 360.0)
    );

    // Preferred smaller than min when min fits: lifts to min.
    assert_eq!(
        clamped_modal_bounds((800.0, 600.0), (200.0, 120.0), (320.0, 240.0), 20.0),
        (320.0, 240.0)
    );

    // Embedded/small DAW viewport where available < min: clamps to min.min(available) = available.
    assert_eq!(
        clamped_modal_bounds((300.0, 220.0), (500.0, 400.0), (320.0, 240.0), 16.0),
        (268.0, 188.0)
    );
    assert_eq!(
        clamped_modal_bounds((300.0, 220.0), (50.0, 40.0), (320.0, 240.0), 16.0),
        (268.0, 188.0)
    );

    // Ultra-tiny viewport where 2*margin >= viewport: safely collapses to 0.0 without overflowing.
    assert_eq!(
        clamped_modal_bounds((24.0, 32.0), (400.0, 300.0), (200.0, 150.0), 16.0),
        (0.0, 0.0)
    );

    // Negative margin is treated as 0.0 (never allows overflowing viewport).
    assert_eq!(
        clamped_modal_bounds((400.0, 300.0), (500.0, 400.0), (200.0, 150.0), -10.0),
        (400.0, 300.0)
    );

    // Zero, negative, and non-finite inputs never panic and always return finite non-negative sizes.
    let hostile = [
        ((0.0, 0.0), (400.0, 300.0), (200.0, 150.0), 16.0),
        ((-100.0, -50.0), (400.0, 300.0), (200.0, 150.0), 16.0),
        (
            (f32::NAN, f32::INFINITY),
            (400.0, 300.0),
            (200.0, 150.0),
            16.0,
        ),
        (
            (f32::NEG_INFINITY, 400.0),
            (f32::NAN, f32::INFINITY),
            (f32::NAN, f32::NEG_INFINITY),
            f32::NAN,
        ),
        (
            (600.0, 400.0),
            (f32::NAN, f32::NEG_INFINITY),
            (320.0, 240.0),
            16.0,
        ),
        (
            (600.0, 400.0),
            (400.0, 300.0),
            (f32::INFINITY, -50.0),
            f32::INFINITY,
        ),
        ((600.0, 400.0), (400.0, 300.0), (200.0, 150.0), f32::MAX),
    ];
    for (viewport, preferred, min, margin) in hostile {
        let (w, h) = clamped_modal_bounds(viewport, preferred, min, margin);
        assert!(
            w.is_finite() && h.is_finite() && w >= 0.0 && h >= 0.0,
            "non-finite or negative result ({w}, {h}) for viewport={viewport:?} preferred={preferred:?} min={min:?} margin={margin}"
        );
        if viewport.0.is_finite() && viewport.0 > 0.0 {
            let clean_m = if margin.is_finite() {
                margin.max(0.0)
            } else {
                0.0
            };
            let avail_w = (viewport.0 - 2.0 * clean_m).max(0.0);
            assert!(
                w <= avail_w + f32::EPSILON,
                "w={w} exceeded avail_w={avail_w}"
            );
        }
        if viewport.1.is_finite() && viewport.1 > 0.0 {
            let clean_m = if margin.is_finite() {
                margin.max(0.0)
            } else {
                0.0
            };
            let avail_h = (viewport.1 - 2.0 * clean_m).max(0.0);
            assert!(
                h <= avail_h + f32::EPSILON,
                "h={h} exceeded avail_h={avail_h}"
            );
        }
    }

    // NaN preferred falls back to effective min floor (not 0 when min is provided).
    assert_eq!(
        clamped_modal_bounds(
            (600.0, 400.0),
            (f32::NAN, f32::NEG_INFINITY),
            (320.0, 240.0),
            16.0
        ),
        (320.0, 240.0)
    );
}

#[test]
fn file_path_action_labels_and_builder_cover_platforms_and_subsets() {
    assert_eq!(
        FilePathAction::RevealInFileManager.label_for_os("macos"),
        "Reveal in Finder"
    );
    assert_eq!(
        FilePathAction::RevealInFileManager.label_for_os("windows"),
        "Show in Explorer"
    );
    assert_eq!(
        FilePathAction::RevealInFileManager.label_for_os("linux"),
        "Reveal in File Manager"
    );
    assert_eq!(
        FilePathAction::RevealInFileManager.label_for_os("freebsd"),
        "Reveal in File Manager"
    );
    for os in ["macos", "windows", "linux", "freebsd"] {
        assert_eq!(FilePathAction::CopyPath.label_for_os(os), "Copy Path");
    }
    for action in [
        FilePathAction::RevealInFileManager,
        FilePathAction::CopyPath,
    ] {
        assert_eq!(action.label(), action.label_for_os(std::env::consts::OS));
    }

    let all = FilePathMenuActions::default();
    assert_eq!(all, FilePathMenuActions::all());
    assert_eq!(all.len(), 2);
    assert!(!all.is_empty());
    let mut buf = [""; 2];
    assert_eq!(
        all.labels_into(&mut buf),
        &[FilePathAction::RevealInFileManager.label(), "Copy Path"]
    );

    assert_eq!(
        FilePathMenuActions::for_path(None),
        FilePathMenuActions::empty()
    );
    assert_eq!(
        FilePathMenuActions::for_path(Some(Path::new(""))),
        FilePathMenuActions::empty()
    );
    assert_eq!(
        FilePathMenuActions::for_path(Some(Path::new("/presets/init.preset"))),
        FilePathMenuActions::all()
    );

    let copy_only = FilePathMenuActions::all().with_reveal(false);
    assert_eq!(copy_only.len(), 1);
    assert_eq!(copy_only.action_at(0), Some(FilePathAction::CopyPath));
    assert_eq!(copy_only.action_at(1), None);
    assert_eq!(copy_only.labels_into(&mut buf), &["Copy Path"]);

    let reveal_only = FilePathMenuActions::all().with_copy_path(false);
    assert_eq!(reveal_only.len(), 1);
    assert_eq!(
        reveal_only.action_at(0),
        Some(FilePathAction::RevealInFileManager)
    );
    assert_eq!(reveal_only.action_at(1), None);
    assert_eq!(
        reveal_only.labels_into(&mut buf),
        &[FilePathAction::RevealInFileManager.label()]
    );

    let empty = FilePathMenuActions::empty();
    assert!(empty.is_empty());
    assert_eq!(empty.len(), 0);
    assert_eq!(empty.action_at(0), None);
    assert!(empty.labels_into(&mut buf).is_empty());

    // Combined menu offset resolution.
    let mut combined = vec!["Load", "Rename", "Delete"];
    let offset = all.append_labels(&mut combined);
    assert_eq!(offset, 3);
    assert_eq!(combined.len(), 5);
    assert_eq!(combined[3], FilePathAction::RevealInFileManager.label());
    assert_eq!(combined[4], "Copy Path");
    assert_eq!(all.resolve_offset(0, offset), None);
    assert_eq!(all.resolve_offset(2, offset), None);
    assert_eq!(
        all.resolve_offset(3, offset),
        Some(FilePathAction::RevealInFileManager)
    );
    assert_eq!(
        all.resolve_offset(4, offset),
        Some(FilePathAction::CopyPath)
    );
    assert_eq!(all.resolve_offset(5, offset), None);
}

#[test]
fn file_path_menu_picks_actions_and_handles_subsets() {
    let t = Tokens::default();
    let mut b = Bench::new((t.size.knob * 8.0, t.size.knob * 6.0));

    // Clicking item 0 picks RevealInFileManager and closes the menu.
    let (mut open, mut picked) = (true, Vec::new());
    let mut build = |ui: &mut Ui| {
        let (m, act) = file_path_menu(ui, &t, "row0", &mut open, FilePathMenuActions::all());
        picked.extend(act);
        col([
            row([ink_text(
                &t,
                "Preset A",
                Type::Label,
                Face::Body,
                t.tone(Tone::Ink),
            )])
            .w(t.size.knob * 3.0)
            .h(t.size.control)
            .id("row0"),
            m,
        ])
        .pad(t.space.m)
    };
    b.frame(Default::default(), &mut build);
    b.frame(Default::default(), &mut build);
    let item0 = b.rect("row0:0");
    b.click(centre(item0), &mut build);
    b.frame(Default::default(), &mut build);
    assert!(b.ui.rect("row0:menu").is_none());
    drop(build);
    assert_eq!(picked, vec![FilePathAction::RevealInFileManager]);
    assert!(!open);

    // Clicking item 1 picks CopyPath and closes the menu.
    let (mut open, mut picked) = (true, Vec::new());
    let mut build = |ui: &mut Ui| {
        let (m, act) = file_path_menu(ui, &t, "row1", &mut open, FilePathMenuActions::all());
        picked.extend(act);
        col([row([]).w(t.size.knob * 3.0).h(t.size.control).id("row1"), m]).pad(t.space.m)
    };
    b.frame(Default::default(), &mut build);
    b.frame(Default::default(), &mut build);
    let item1 = b.rect("row1:1");
    b.click(centre(item1), &mut build);
    drop(build);
    assert_eq!(picked, vec![FilePathAction::CopyPath]);
    assert!(!open);

    // Reveal disabled: item 0 resolves to CopyPath.
    let (mut open, mut picked) = (true, Vec::new());
    let copy_only = FilePathMenuActions::all().with_reveal(false);
    let mut build = |ui: &mut Ui| {
        let (m, act) = file_path_menu(ui, &t, "row2", &mut open, copy_only);
        picked.extend(act);
        col([row([]).w(t.size.knob * 3.0).h(t.size.control).id("row2"), m]).pad(t.space.m)
    };
    b.frame(Default::default(), &mut build);
    b.frame(Default::default(), &mut build);
    let item0 = b.rect("row2:0");
    b.click(centre(item0), &mut build);
    drop(build);
    assert_eq!(picked, vec![FilePathAction::CopyPath]);
    assert!(!open);

    // Empty actions immediately close menu without picking.
    let (mut open, mut picked) = (true, None);
    let mut build = |ui: &mut Ui| {
        let (m, act) = file_path_menu(ui, &t, "row3", &mut open, FilePathMenuActions::empty());
        picked = act;
        col([row([]).w(t.size.knob * 3.0).h(t.size.control).id("row3"), m]).pad(t.space.m)
    };
    b.frame(Default::default(), &mut build);
    drop(build);
    assert!(!open);
    assert_eq!(picked, None);

    // Closed menu with non-empty actions short-circuits without opening or picking.
    let (mut open, mut picked) = (false, None);
    let mut build = |ui: &mut Ui| {
        let (m, act) = file_path_menu(ui, &t, "row4", &mut open, FilePathMenuActions::all());
        picked = act;
        col([row([]).w(t.size.knob * 3.0).h(t.size.control).id("row4"), m]).pad(t.space.m)
    };
    b.frame(Default::default(), &mut build);
    assert!(b.ui.rect("row4:menu").is_none());
    drop(build);
    assert!(!open);
    assert_eq!(picked, None);
}

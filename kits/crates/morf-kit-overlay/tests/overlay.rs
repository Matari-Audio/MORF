//! Integration and regression tests for `morf-kit-overlay`: `select`, `menu`, `drawer`, and the
//! pinned-popup width regression oracle across all 3 studio families.

use morf::Ui;
use morf::prelude::{Key, Len, Vec2, col, row};
use morf_kit::testing::{Bench, centre};
use morf_kit::{Face, Family, Tokens, Tone, Type, ink_text};
use morf_kit_overlay::{drawer, menu, select};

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

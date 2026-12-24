//! Integration tests and optional 2× visual contact sheet for `morf_kit_controls::studio_chrome`
//! and the bundled Apache-2.0 Adobe Spectrum 2 icon pack.

use std::cell::Cell;
use std::path::Path;

use morf::prelude::{Align, El, Input, IntoEl, Justify, Len, Ui, col, row, stack};
use morf_kit::testing::{Bench, centre};
use morf_kit::{Face, Role, Skin, Tokens, Tone, Type, ink_text, label};
use morf_kit_controls::{
    AudioGlyph, S2Icon, audio_glyph, audio_toggle_btn, close_btn, module_header, power_toggle_btn,
    refresh_btn, reset_btn, s2_glyph, s2_icon_btn, s2_toggle_btn, settings_btn,
};
use morf_kit_data::studio_fonts::register_studio_fonts;

fn studio_tokens(ui: &mut Ui) -> Tokens {
    let mut t = Tokens::studio();
    register_studio_fonts(ui, &mut t);
    t
}

fn non_bg_pixels(px: &morf::raw::Pixmap, bg: [u8; 4]) -> usize {
    let mut count = 0;
    for y in 0..px.height() {
        for x in 0..px.width() {
            let p = px.pixel(x, y);
            let diff = p[0].abs_diff(bg[0]) as usize
                + p[1].abs_diff(bg[1]) as usize
                + p[2].abs_diff(bg[2]) as usize;
            if diff > 12 {
                count += 1;
            }
        }
    }
    count
}

#[test]
fn every_s2_icon_renders_ink_pixels_in_morf() {
    let cols = 12;
    let cell = 28.0;
    let rows = S2Icon::ALL.len().div_ceil(cols);
    let mut b = Bench::new((cols as f32 * cell, rows as f32 * cell));
    b.frame(Input::default(), &mut |ui| {
        let t = studio_tokens(ui);
        let bg = t.tone(Tone::Surface);
        let ink = t.tone(Tone::Ink);
        let grid_rows: Vec<El> = S2Icon::ALL
            .chunks(cols)
            .map(|chunk| {
                let cells: Vec<El> = chunk
                    .iter()
                    .map(|&icon| {
                        row([s2_glyph(&t, icon, ink, 18.0)])
                            .align(Align::Center)
                            .justify(Justify::Center)
                            .size(cell, cell)
                            .fixed()
                    })
                    .collect();
                row(cells).align(Align::Center)
            })
            .collect();
        col(grid_rows).fill(bg).w(Len::Fill).h(Len::Fill)
    });

    let px = b.render(1.0);
    let bg = px.pixel(0, 0);
    for (idx, &icon) in S2Icon::ALL.iter().enumerate() {
        let gx = (idx % cols) as u32 * cell as u32;
        let gy = (idx / cols) as u32 * cell as u32;
        let mut lit = 0usize;
        for y in gy..(gy + cell as u32).min(px.height()) {
            for x in gx..(gx + cell as u32).min(px.width()) {
                let p = px.pixel(x, y);
                let diff = p[0].abs_diff(bg[0]) as usize
                    + p[1].abs_diff(bg[1]) as usize
                    + p[2].abs_diff(bg[2]) as usize;
                if diff > 16 {
                    lit += 1;
                }
            }
        }
        assert!(
            lit >= 4,
            "S2Icon::{} rendered too few ink pixels ({lit})",
            icon.name()
        );
    }
}

#[test]
fn new_audio_glyphs_render_distinct_idle_and_active_pixels() {
    for kind in [AudioGlyph::Power, AudioGlyph::Snap, AudioGlyph::Delta] {
        let render = |active: bool| {
            let mut b = Bench::new((24.0, 24.0));
            b.frame(Input::default(), &mut |ui| {
                let t = studio_tokens(ui);
                row([audio_glyph(&t, kind, active)])
                    .align(Align::Center)
                    .justify(Justify::Center)
                    .fill(t.tone(Tone::Surface))
                    .size(24.0, 24.0)
            });
            b.render(2.0)
        };
        let idle = render(false);
        let active = render(true);
        let bg = idle.pixel(0, 0);
        assert!(non_bg_pixels(&idle, bg) > 16, "{kind:?} idle blank");
        assert!(non_bg_pixels(&active, bg) > 16, "{kind:?} active blank");
        assert_ne!(
            idle.data(),
            active.data(),
            "{kind:?} active must differ visually from idle"
        );
    }
}

#[test]
fn studio_buttons_fire_clicks_and_module_header_preserves_asymmetric_geometry() {
    let mut b = Bench::new((320.0, 140.0));
    let clicks = Cell::new([false; 6]);
    let mut build = |ui: &mut Ui| {
        let t = studio_tokens(ui);
        let (pwr, c_pwr) = power_toggle_btn(ui, &t, "pwr", "Toggle module", true);
        let (set, c_set) = settings_btn(ui, &t, "set", false);
        let (cls, c_cls) = close_btn(ui, &t, "cls");
        let (ref_b, c_ref) = refresh_btn(ui, &t, "ref", "Refresh list");
        let (rst_b, c_rst) = reset_btn(ui, &t, "rst", "Reset module");
        let (aud, c_aud) = audio_toggle_btn(ui, &t, "aud", AudioGlyph::Snap, "Snap", true);
        clicks.set([c_pwr, c_set, c_cls, c_ref, c_rst, c_aud]);

        let title = label(&t, "Fundamental")
            .ty(Type::Title)
            .face(Face::Head)
            .into_el()
            .id("hdr_title");
        let right = row([set, ref_b, rst_b, cls])
            .gap(t.space.xs)
            .align(Align::Center)
            .id("hdr_right");
        let hdr = module_header(&t, pwr, title, right).id("hdr");
        let body = row([
            aud,
            ink_text(&t, "Body row", Type::Label, Face::Body, t.tone(Tone::Dim)),
        ])
        .gap(t.space.m)
        .align(Align::Center)
        .id("body");
        Skin::new(Role::Group)
            .apply(&t, col([hdr, body]).pad(t.space.xl).align(Align::Stretch))
            .w(Len::Fill)
    };

    b.frame(Input::default(), &mut build);
    let r_pwr = b.rect("pwr");
    let r_title = b.rect("hdr_title");
    let r_right = b.rect("hdr_right");
    let r_hdr = b.rect("hdr");
    let r_body = b.rect("body");
    let t = Tokens::studio();

    // Asymmetric X | Title    | O geometry: power adjacent to title, right group flush right.
    assert!(r_pwr.x < r_title.x);
    let gap = r_title.x - (r_pwr.x + r_pwr.w);
    assert!(
        (gap - t.space.xs).abs() < 1.5,
        "title must sit t.space.xs ({}) from power, got {gap}",
        t.space.xs
    );
    assert!(r_right.x > r_title.x + r_title.w + 16.0);
    // Shared optical midline.
    let mid_pwr = r_pwr.y + r_pwr.h * 0.5;
    let mid_title = r_title.y + r_title.h * 0.5;
    let mid_right = r_right.y + r_right.h * 0.5;
    assert!((mid_pwr - mid_title).abs() < 1.5);
    assert!((mid_pwr - mid_right).abs() < 1.5);
    // Bottom breathing space between header content and body row equals t.space.m.
    let hdr_bottom_pad = r_body.y - (r_pwr.y + r_pwr.h);
    assert!(
        (hdr_bottom_pad - t.space.m).abs() < 1.5,
        "header bottom breathing room expected {}, got {hdr_bottom_pad} (hdr.h={})",
        t.space.m,
        r_hdr.h
    );

    // Click each control and confirm activation (click completes on release frame).
    for (idx, id) in ["pwr", "set", "cls", "ref", "rst", "aud"]
        .into_iter()
        .enumerate()
    {
        let pos = centre(b.rect(id));
        b.click(pos, &mut build);
        assert!(clicks.get()[idx], "{id} should report click");
    }
}

#[test]
fn render_s2_icons_contact_sheet() {
    let dir = Path::new("/tmp/morf-s2-icons");
    if std::env::var("MORF_WRITE_CONTACT_SHEET").is_err() {
        return;
    }
    let _ = std::fs::create_dir_all(dir);

    let cols = 12usize;
    let cell_w = 88.0_f32;
    let cell_h = 54.0_f32;
    let rows = S2Icon::ALL.len().div_ceil(cols);
    let sheet_w = cols as f32 * cell_w + 48.0;
    let sheet_h = rows as f32 * cell_h + 290.0;

    let mut b = Bench::new((sheet_w, sheet_h));
    b.frame(Input::default(), &mut |ui| {
        let t = studio_tokens(ui);
        let bg = t.tone(Tone::Canvas);
        let ink = t.tone(Tone::Ink);
        let dim = t.tone(Tone::Dim);

        let heading = ink_text(
            &t,
            format!(
                "Adobe Spectrum 2 Icon Pack (Apache-2.0) — {} glyphs via s2_icon_font()",
                S2Icon::ALL.len()
            ),
            Type::Title,
            Face::Head,
            ink,
        );

        let grid_rows: Vec<El> = S2Icon::ALL
            .chunks(cols)
            .map(|chunk| {
                let cells: Vec<El> = chunk
                    .iter()
                    .map(|&icon| {
                        col([
                            s2_glyph(&t, icon, ink, 20.0),
                            ink_text(&t, icon.name(), Type::Micro, Face::Body, dim),
                        ])
                        .gap(4.0)
                        .align(Align::Center)
                        .justify(Justify::Center)
                        .size(cell_w, cell_h)
                        .fixed()
                    })
                    .collect();
                row(cells).align(Align::Center)
            })
            .collect();
        let icon_panel = Skin::new(Role::Group).apply(&t, col(grid_rows).pad(8.0));

        let (set_off, _) = settings_btn(ui, &t, "cs_set_off", false);
        let (set_on, _) = settings_btn(ui, &t, "cs_set_on", true);
        let (cls, _) = close_btn(ui, &t, "cs_cls");
        let (ref_b, _) = refresh_btn(ui, &t, "cs_ref", "Refresh");
        let (pwr_off, _) = power_toggle_btn(ui, &t, "cs_pwr_off", "Power off", false);
        let (pwr_on, _) = power_toggle_btn(ui, &t, "cs_pwr_on", "Power on", true);
        let (star_off, _) = s2_toggle_btn(ui, &t, "cs_star_off", S2Icon::Star, "Fav", false);
        let (star_on, _) = s2_toggle_btn(ui, &t, "cs_star_on", S2Icon::StarFilled, "Fav on", true);
        let (lock_off, _) = s2_icon_btn(ui, &t, "cs_lock", S2Icon::Lock, "Lock");
        let (hc_off, _) = audio_toggle_btn(ui, &t, "cs_hc0", AudioGlyph::HardClip, "HC", false);
        let (hc_on, _) = audio_toggle_btn(ui, &t, "cs_hc1", AudioGlyph::HardClip, "HC", true);
        let (nm_off, _) = audio_toggle_btn(ui, &t, "cs_nm0", AudioGlyph::Normalize, "Norm", false);
        let (nm_on, _) = audio_toggle_btn(ui, &t, "cs_nm1", AudioGlyph::Normalize, "Norm", true);
        let (vl_off, _) = audio_toggle_btn(ui, &t, "cs_vl0", AudioGlyph::VelLength, "VL", false);
        let (vl_on, _) = audio_toggle_btn(ui, &t, "cs_vl1", AudioGlyph::VelLength, "VL", true);
        let (sn_off, _) = audio_toggle_btn(ui, &t, "cs_sn0", AudioGlyph::Snap, "Snap", false);
        let (sn_on, _) = audio_toggle_btn(ui, &t, "cs_sn1", AudioGlyph::Snap, "Snap", true);
        let (rst_b, _) = reset_btn(ui, &t, "cs_rst", "Reset");
        let (fh_b, _) = s2_icon_btn(ui, &t, "cs_fh", S2Icon::ZoomFitToHeight, "Fit height");
        let (fw_b, _) = s2_icon_btn(ui, &t, "cs_fw", S2Icon::ZoomFitToWidth, "Fit width");

        let btn_strip = Skin::new(Role::Group).apply(
            &t,
            row([
                set_off, set_on, cls, ref_b, rst_b, pwr_off, pwr_on, star_off, star_on, lock_off,
                fh_b, fw_b, hc_off, hc_on, nm_off, nm_on, vl_off, vl_on, sn_off, sn_on,
            ])
            .gap(8.0)
            .align(Align::Center)
            .pad((12.0, 10.0)),
        );

        let (hdr_pwr, _) = power_toggle_btn(ui, &t, "cs_hdr_pwr", "Enable Fundamental", true);
        let (hdr_rst, _) = reset_btn(ui, &t, "cs_hdr_rst", "Reset Fundamental");
        let hdr = module_header(
            &t,
            hdr_pwr,
            label(&t, "Fundamental")
                .ty(Type::Title)
                .face(Face::Head)
                .into_el(),
            hdr_rst,
        );
        let card = Skin::new(Role::Group).apply(
            &t,
            col([
                hdr,
                ink_text(
                    &t,
                    "Asymmetric X | Title    | O header with t.space.m bottom breathing room",
                    Type::Label,
                    Face::Body,
                    dim,
                ),
            ])
            .pad(14.0)
            .w(500.0),
        );

        let buttons_label = ink_text(
            &t,
            "Studio chrome buttons (idle / active) & AudioGlyph toggles",
            Type::Label,
            Face::Head,
            ink,
        );

        stack([col([heading, icon_panel, buttons_label, btn_strip, card])
            .gap(10.0)
            .pad(16.0)
            .align(Align::Stretch)
            .fill(bg)
            .w(Len::Fill)
            .h(Len::Fill)])
        .w(Len::Fill)
        .h(Len::Fill)
    });

    let px = b.render(2.0);
    let w = px.width();
    let h = px.height();
    let mut bytes = Vec::with_capacity((w * h * 3) as usize + 32);
    bytes.extend_from_slice(format!("P6\n{w} {h}\n255\n").as_bytes());
    for y in 0..h {
        for x in 0..w {
            let [r, g, b, _a] = px.pixel(x, y);
            bytes.extend_from_slice(&[r, g, b]);
        }
    }
    let out = dir.join("contact-sheet.ppm");
    std::fs::write(&out, bytes).expect("write contact-sheet.ppm");
}

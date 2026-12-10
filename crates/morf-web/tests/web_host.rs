//! `WebHost` drives an arbitrary `View`: pixels, damage, 0 Hz idle, zoomed pointer, keys, paste, resize, and the macro ABI.

use morf::prelude::{A11y, IntoEl, Role, block, col, row, text};
use morf::{Button, Key, Mods, Size, Ui, host::View};
use morf_web::{WebHost, key_from_code, mods_from_bits};

/// Zooms with the window width (400 CSS px = 1x), like a plugin that scales to fit.
#[derive(Debug, Default)]
struct Probe {
    clicks: u32,
    name: String,
}
impl View for Probe {
    fn zoom(&self, window: Size) -> f64 {
        (f64::from(window.w) / 400.0).clamp(0.5, 4.0)
    }
    fn build(&mut self, ui: &mut Ui) -> morf::El {
        if ui.clicked("hit") {
            self.clicks += 1;
        }
        // A bare text field: the host's typed text, paste and Backspace reach it only
        // while it holds the focus (the kit entry adds caret and selection on top).
        if ui.focused("name") {
            let backspaces = ui.keys().iter().filter(|k| k.key == Key::Backspace).count();
            for _ in 0..backspaces {
                self.name.pop();
            }
            if let Some(typed) = ui.take_text("name") {
                self.name.push_str(&typed);
            }
            if let Some(pasted) = ui.take_paste() {
                self.name.push_str(&pasted);
            }
        }
        // Each control shows its own state, so every input that changes it repaints.
        let pad = |id: &str, role: &str, w: f32, h: f32, lit: bool| {
            let fill = if lit { Role::Accent } else { Role::Field };
            block(w, h).fill(fill).a11y(A11y::new(id, role)).focusable().id(id)
        };
        let name_lit = ui.focused("name");
        col([
            row([
                text("PROBE"),
                pad("hit", "button", 100.0, 40.0, false),
                text(format!("{}", self.clicks)),
            ])
            .into_el(),
            row([pad("name", "textbox", 200.0, 32.0, name_lit), text(self.name.clone())]).into_el(),
        ])
        .pad(12.0)
    }
}

fn varied_pixels(px: &[u8]) -> usize {
    let (quads, _) = px.as_chunks::<4>();
    quads.iter().filter(|p| **p != quads[0]).count()
}

fn click(host: &mut WebHost<Probe>, id: &str, zoom: f32) {
    let r = host
        .driver()
        .ui()
        .rect(id)
        .unwrap_or_else(|| panic!("{id} laid out"));
    // Oracle: CSS position = layout position * view zoom.
    let (x, y) = ((r.x + r.w / 2.0) * zoom, (r.y + r.h / 2.0) * zoom);
    host.pointer_move(x, y, Mods::default());
    host.pointer_button(Button::Primary, true, x, y, Mods::default());
    host.pointer_button(Button::Primary, false, x, y, Mods::default());
    assert!(host.tick(1.0 / 60.0).rendered, "a click on {id} repaints");
}

#[test]
fn web_host_renders_idles_and_routes_zoomed_input_keys_paste_and_resize() {
    let (w, h, dpr) = (400_u32, 200_u32, 2.0);
    let mut host = WebHost::new(Probe::default(), w, h, dpr);
    let first = host.tick(1.0 / 60.0);
    assert!(first.rendered, "first frame renders");
    assert_eq!(
        host.physical_size(),
        ((f64::from(w) * dpr) as u32, (f64::from(h) * dpr) as u32)
    );
    assert_eq!(
        host.pixels().len(),
        (host.physical_size().0 * host.physical_size().1 * 4) as usize
    );
    assert!(
        varied_pixels(host.pixels()) > 500,
        "view content is rasterized"
    );
    let (pw, ph) = host.physical_size();
    assert!(
        host.dirty_rects()
            .iter()
            .all(|r| r[0] + r[2] <= pw && r[1] + r[3] <= ph),
        "damage lies inside the pixmap"
    );
    assert_eq!(
        host.tick(1.0 / 60.0),
        morf_web::WebFrame::default(),
        "an untouched view idles at 0 Hz"
    );

    // Resize to twice the width: zoom 2. Pointer input is CSS pixels and must land after zoom.
    host.resize(800, 400, dpr);
    assert!(host.tick(1.0 / 60.0).rendered, "resize repaints");
    assert_eq!(
        host.physical_size(),
        ((800.0 * dpr) as u32, (400.0 * dpr) as u32)
    );
    click(&mut host, "hit", 2.0);
    assert_eq!(host.view().clicks, 1, "zoomed click hits the button once");

    click(&mut host, "name", 2.0);
    host.key(Key::Char('a'), Mods::default());
    host.key(Key::Char('b'), Mods::default());
    host.paste("cd".into());
    assert!(host.tick(1.0 / 60.0).rendered);
    assert_eq!(
        host.view().name,
        "abcd",
        "typed keys and paste reach the focused text field"
    );
    host.key(Key::Backspace, Mods::default());
    host.tick(1.0 / 60.0);
    assert_eq!(host.view().name, "abc");
}

#[test]
fn abi_codes_decode() {
    assert_eq!(key_from_code(1), Some(Key::Enter));
    assert_eq!(key_from_code(11), Some(Key::Down));
    assert_eq!(key_from_code(32), Some(Key::Space));
    assert_eq!(key_from_code(u32::from('é')), Some(Key::Char('é')));
    assert_eq!(key_from_code(0), None);
    assert_eq!(key_from_code(20), None);
    for bits in 0..16 {
        let m = mods_from_bits(bits);
        assert_eq!(
            u32::from(m.shift)
                | u32::from(m.ctrl) << 1
                | u32::from(m.alt) << 2
                | u32::from(m.meta) << 3,
            bits
        );
    }
}

mod abi {
    morf_web::export_wasm_host!(super::Probe, super::Probe::default);

    #[test]
    fn exported_abi_drives_the_view_through_one_slot() {
        assert_eq!(morf_tick(0.016), 0, "ticks before init are no-ops");
        morf_init(300.0, 150.0, 1.5);
        assert_eq!((morf_width(), morf_height()), (450, 225));
        assert_eq!(morf_tick(0.016) & 1, 1, "first frame renders");
        assert!(
            !morf_pixels_ptr().is_null() && morf_dirty_count() > 0 && !morf_dirty_ptr().is_null()
        );
        assert_eq!(morf_tick(0.016), 0, "idle");
        // Paste via the text buffer into the focused field.
        let r = with_host_mut(|h| h.driver().ui().rect("name"))
            .flatten()
            .expect("name laid out");
        let zoom = 300.0 / 400.0;
        let (x, y) = ((r.x + r.w / 2.0) * zoom, (r.y + r.h / 2.0) * zoom);
        morf_pointer_move(x, y, 0);
        morf_pointer_button(0, 1, x, y, 0);
        morf_pointer_button(0, 0, x, y, 0);
        morf_tick(0.016);
        assert!(
            !morf_text_buf(3).is_null(),
            "JS gets a writable text buffer"
        );
        morf_key(u32::from('x'), 0);
        morf_tick(0.016);
        assert_eq!(
            with_host_mut(|h| h.view().name.clone()).as_deref(),
            Some("x")
        );
        assert_eq!(morf_clipboard(), 0, "nothing copied");
    }
}

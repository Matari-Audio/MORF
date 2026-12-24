//! What every Matari Audio plugin has in common: the logo in the top left corner, and the About
//! box behind it.

use morf::Ui;
use morf::prelude::{A11y, El};
use morf_kit::{Face, Shape, Tokens, Tone, Type, art, container, ink_text, rule};
use morf_kit_controls::{Variant, button};

use crate::about::{AboutBrand, AboutModal};
use crate::mark;

const SITE: &str = "https://matari-audio.com";
const DISCORD: &str = "https://discord.gg/7hpCbGasQa";

/// The Matari Audio logo, `h` high.
#[must_use]
pub fn logo(t: &Tokens, h: f32) -> El {
    // Keep a small margin around the mark so `art`'s clip never cuts its anti-aliased edges.
    const PAD: f32 = 4.0;
    let shift = |pts: &[(f32, f32)]| pts.iter().map(|&(x, y)| (x + PAD, y + PAD)).collect();
    let contours = [shift(&mark::LEFT), shift(&mark::RIGHT), shift(&mark::HOLE)].to_vec();
    let shape = Shape::Fill {
        contours,
        ink: Tone::Ink.into(),
        alpha: 1.0,
    };
    let view = (mark::VIEW.0 + 2.0 * PAD, mark::VIEW.1 + 2.0 * PAD);
    let size = (h * view.0 / view.1, h);
    art(t, vec![shape], view, size, false)
        .fixed()
        .a11y(A11y::new("Matari Audio", "image"))
}

/// The logo, a separator and the name of the plugin.
#[must_use]
pub fn wordmark(t: &Tokens, name: &str) -> El {
    let line = rule(t).w(t.stroke.hairline).h(t.size.icon).fixed();
    let name = ink_text(t, name, Type::Title, Face::Brand, t.tone(Tone::Ink));
    // The cut for large sizes: more contrast, and tighter.
    let name = name.axes(&[("opsz", 144.0)]).lines(1).fixed();
    container::strip_nowrap(t, [logo(t, t.size.icon), line, name]).pass_through()
}

/// The [`wordmark`] as a button, for the start of a top bar, and whether it was pressed. It opens
/// [`about`].
pub fn title(ui: &mut Ui, t: &Tokens, id: &str, name: &str) -> (El, bool) {
    let b = button(ui, t, id, format!("About {name}"))
        .content(wordmark(t, name))
        .variant(Variant::Ghost)
        .inline();
    let hit = b.clicked();
    (b.el().fixed(), hit)
}

/// The About box of the plugin `name`: what it is, its page, support and the community.
pub fn about(name: &str, version: &str, summary: &str) -> AboutModal {
    let slug = name.to_ascii_lowercase().replace(' ', "-");
    let page = |path: &str| {
        format!("{SITE}/{path}?utm_source={slug}&utm_medium=plugin&utm_campaign=about_modal")
    };
    AboutModal::new(name, version, summary)
        .target(format!(
            "{} {}",
            std::env::consts::OS,
            std::env::consts::ARCH
        ))
        .brand(
            AboutBrand::new("Matari Audio")
                .tagline("Made for producers who would rather keep creating.")
                .url(page("")),
        )
        .link("Website", page(&slug))
        .link("Support", page("support"))
        .link("Discord", DISCORD)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AboutState;
    use morf::prelude::{Input, col};
    use morf_kit::testing::{Bench, centre};

    /// The box is as large as what is in it, and its links lead somewhere.
    #[test]
    fn the_about_box_hugs_its_content() {
        let t = Tokens::default();
        let mut state = AboutState::default();
        let mut opened = None;
        let mut bench = Bench::new((1000.0, 700.0));
        let mut build = |ui: &mut Ui| {
            let out = about("TEST TONE", "1.0.0", "A tone.").show(ui, &t, &mut state);
            opened = out.open_url;
            col([out.el]).center().full()
        };
        bench.frame(Input::default(), &mut build);
        let card = bench.rect("about");
        assert!(card.w < 420.0 && card.h < 320.0, "{card:?}");
        bench.click(centre(bench.rect("about.link.1")), &mut build);
        let url = opened.expect("a link opens");
        assert!(url.starts_with("https://matari-audio.com/support?utm_source=test-tone"));
    }
}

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
    // The cut for large sizes: more contrast, tighter, and OpenType pair interlocks (`KO`, `AT`, `LA`, `RA`, `FF`, `MA`).
    let name = name
        .axes(&[("opsz", 144.0)])
        .features(&[("calt", true), ("ss03", true)])
        .lines(1)
        .fixed();
    container::strip_nowrap(t, [logo(t, t.size.icon), line, name]).pass_through()
}

/// The product name sits next to the version. The house mark belongs to the publisher.
pub(crate) fn nameplate(t: &Tokens, name: &str) -> El {
    ink_text(t, name, Type::Title, Face::Brand, t.tone(Tone::Ink))
        .text_size(t.text.title * 1.6)
        .axes(&[("opsz", 144.0)])
        .features(&[("calt", true), ("ss03", true)])
        .wrap_text()
        .min_w(0.0)
}

/// The colours of `theme` in `plugin` as its user left them, in the user's own folder.
#[cfg(feature = "moose")]
#[must_use]
pub fn colors(plugin: &str, theme: &str, shipped: morf_kit::ThemeSpec) -> crate::Colors {
    let Some(dir) = moose_morf::kit::user_config_dir() else {
        return crate::Colors::new(shipped);
    };
    let dir = dir.join("Matari Audio").join(plugin);
    crate::Colors::at(dir.join(format!("colors-{theme}.txt")), shipped)
}

/// Where a link in [`about_with`] leads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Home,
    Product,
    Support,
    ReleaseNotes,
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

/// A complete product surface. A logo replaces the nameplate and each link joins the footer.
/// An empty summary omits the description.
///
/// ```
/// use morf_kit_shell::matari;
/// let page = matari::about("Example", "1.0", "")
///     .link("Manual", "https://example.org/manual")
///     .changelog("## 1.0\n- First release");
/// ```
pub fn about(name: &str, version: &str, summary: &str) -> AboutModal {
    let slug = name.to_ascii_lowercase().replace(' ', "-");
    about_with(name, version, summary, |page| {
        let (path, campaign) = match page {
            Page::Home => ("", "about_modal"),
            Page::Product => (slug.as_str(), "about_modal"),
            Page::Support => ("support", "about_modal"),
            Page::ReleaseNotes => (slug.as_str(), "release_notes"),
        };
        format!("{SITE}/{path}?utm_source={slug}&utm_medium=plugin&utm_campaign={campaign}")
    })
}

/// [`about`] for a plugin that has no page of its own yet: its links lead to ours.
pub fn about_unlisted(name: &str, version: &str, summary: &str) -> AboutModal {
    let mut about = about_with(name, version, summary, |page| match page {
        Page::Support => format!("{SITE}/support"),
        _ => SITE.to_owned(),
    });
    about.full_changelog_url = None;
    about
}

/// [`about`] for a plugin that writes its own web addresses.
pub fn about_with(
    name: &str,
    version: &str,
    summary: &str,
    url: impl Fn(Page) -> String,
) -> AboutModal {
    AboutModal::new(name, version, summary)
        .nameplate()
        .target(format!(
            "{} {}",
            std::env::consts::OS,
            std::env::consts::ARCH
        ))
        .brand(AboutBrand::new("Matari Audio").url(url(Page::Home)))
        .link("Website", url(Page::Product))
        .link("Support", url(Page::Support))
        .link("Discord", DISCORD)
        .full_changelog_url(url(Page::ReleaseNotes))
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
            let out = about(
                "TEST TONE",
                "1.0.0",
                "A tone generator for checking signal paths.",
            )
            .show(ui, &t, &mut state);
            opened = out.open_url;
            col([out.el]).center().full()
        };
        bench.frame(Input::default(), &mut build);
        assert!(bench.rect("about.summary").h > 0.0);
        let card = bench.rect("about");
        assert!(card.w < 420.0 && card.h < 260.0, "{card:?}");
        bench.click(centre(bench.rect("about.link.1")), &mut build);
        let url = opened.expect("a link opens");
        assert!(url.starts_with("https://matari-audio.com/support?utm_source=test-tone"));
    }

    /// A fact too long for its line takes two, and what is below moves down.
    #[test]
    fn a_long_fact_makes_room_for_itself() {
        let t = Tokens::default();
        let layout = |formats: &str| {
            let mut state = AboutState::default();
            let mut bench = Bench::new((320.0, 540.0));
            let mut view = |ui: &mut Ui| {
                let out = about("TEST TONE", "1.0.0", "")
                    .formats(formats)
                    .changelog("## 1.0.0\n\n- New")
                    .show(ui, &t, &mut state);
                col([out.el]).center().full()
            };
            bench.frame(Input::default(), &mut view);
            assert!(bench.ui.rect("about.metadata").is_none());
            bench.click(centre(bench.rect("about.details")), &mut view);
            let metadata = bench.rect("about.metadata");
            let copy = bench.rect("about.copy");
            assert!(metadata.y + metadata.h <= copy.y);
            (metadata.h, copy.y - bench.rect("about").y)
        };
        let long = layout("CLAP · VST3 · AUv2 · AAX · Standalone · Audio Unit Extension");
        let short = layout("CLAP");
        assert!(long.0 > short.0 && long.1 > short.1, "{long:?} {short:?}");
    }
}

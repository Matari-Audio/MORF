//! About modal surface: two-column build info + cached O(releases) scrollable changelog,
//! optional brand attribution, external links, and a unified 1.5s [`CopyFlash`] clipboard latch.

use std::time::Instant;

use morf::Ui;
use morf::dsl::Elevation;
use morf::prelude::{A11y, Align, El, Len, col, row, spacer};
use morf_kit::{Face, Tokens, Tone, Type, activated, ink_text, panel, rule};
use morf_kit_controls::{Variant, button};

use crate::{CopyFlash, escape_consumed, escape_pressed, heading_pair, vrule};

/// Build metadata displayed in the About modal and formatted for clipboard copy.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BuildInfo {
    pub app_name: String,
    pub version: String,
    pub revision: Option<String>,
    pub built_at: Option<String>,
    pub target: Option<String>,
    pub formats: Option<String>,
    pub edition: Option<String>,
}

impl BuildInfo {
    /// Formats populated build metadata into a single concise support string.
    #[must_use]
    pub fn format_version_info(&self) -> String {
        format_version_info(self)
    }
}

/// Formats populated [`BuildInfo`] fields into a single concise clipboard/support string.
#[must_use]
pub fn format_version_info(info: &BuildInfo) -> String {
    let mut head = String::new();
    if !info.app_name.is_empty() {
        head.push_str(info.app_name.trim());
    }
    if !info.version.is_empty() {
        if !head.is_empty() {
            head.push(' ');
        }
        head.push_str(info.version.trim());
    }
    let mut parts: Vec<String> = Vec::new();
    if let Some(rev) = info.revision.as_deref().filter(|s| !s.trim().is_empty()) {
        parts.push(rev.trim().to_owned());
    }
    if let Some(ed) = info.edition.as_deref().filter(|s| !s.trim().is_empty()) {
        parts.push(ed.trim().to_owned());
    }
    if let Some(target) = info.target.as_deref().filter(|s| !s.trim().is_empty()) {
        parts.push(target.trim().to_owned());
    }
    if let Some(built) = info.built_at.as_deref().filter(|s| !s.trim().is_empty()) {
        parts.push(format!("built {}", built.trim()));
    }
    if parts.is_empty() {
        head
    } else if head.is_empty() {
        parts.join(", ")
    } else {
        format!("{head} ({})", parts.join(", "))
    }
}

/// Optional publisher/brand credit shown in the About modal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AboutBrand {
    pub name: String,
    pub tagline: Option<String>,
    pub url: Option<String>,
}

/// A labelled external link displayed in the About modal footer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AboutLink {
    pub label: String,
    pub url: String,
}

/// One parsed release section from a Markdown changelog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangelogRelease {
    pub heading: String,
    pub lines: Vec<String>,
}

/// Parses `CHANGELOG.md` releases in file order (newest first): each `## ` heading and the
/// `- ` / `* ` bullet lines under it, stripping Markdown links and inline emphasis to plain text
/// and joining wrapped continuation lines. Preamble text before the first `## ` is ignored.
#[must_use]
pub fn parse_changelog(md: &str) -> Vec<ChangelogRelease> {
    let mut releases: Vec<ChangelogRelease> = Vec::new();
    for raw in md.lines() {
        if let Some(h) = raw.strip_prefix("## ") {
            releases.push(ChangelogRelease {
                heading: strip_markdown(h),
                lines: Vec::new(),
            });
            continue;
        }
        let Some(rel) = releases.last_mut() else {
            continue;
        };
        if let Some(item) = raw.strip_prefix("- ").or_else(|| raw.strip_prefix("* ")) {
            let clean = strip_markdown(item);
            if !clean.is_empty() {
                rel.lines.push(clean);
            }
        } else if raw.starts_with("  ")
            && !raw.trim().is_empty()
            && let Some(last) = rel.lines.last_mut()
        {
            last.push(' ');
            last.push_str(&strip_markdown(raw.trim()));
        }
    }
    releases
}

fn strip_markdown(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(open) = rest.find('[') {
        let (before, after) = rest.split_at(open);
        out.push_str(before);
        let link = after
            .find("](")
            .and_then(|c| Some((c, c + after[c..].find(')')?)));
        match link {
            Some((c, end)) => {
                out.push_str(after.get(1..c).unwrap_or_default());
                rest = after.get(end + 1..).unwrap_or_default();
            }
            None => {
                out.push('[');
                rest = after.get(1..).unwrap_or_default();
            }
        }
    }
    out.push_str(rest);
    out.replace("**", "")
        .replace("__", "")
        .replace('`', "")
        .replace('→', "->")
        .trim()
        .to_owned()
}

/// Configuration for [`about_modal`].
#[derive(Debug)]
pub struct AboutSpec<'a> {
    pub id: &'a str,
    pub build: &'a BuildInfo,
    pub summary: Option<&'a str>,
    pub changelog_md: Option<&'a str>,
    pub full_changelog_url: Option<&'a str>,
    pub brand: Option<&'a AboutBrand>,
    pub links: &'a [AboutLink],
    pub logo: Option<Box<El>>,
}

/// Persistent UI state for [`about_modal`].
#[derive(Debug, Clone, Default)]
pub struct AboutState {
    flash: CopyFlash,
}

impl AboutState {
    /// Returns `true` while the 1.5s `"Copied"` confirmation latch is active.
    #[must_use]
    pub fn is_copied(&self) -> bool {
        self.flash.active()
    }

    /// Expiry instant if the 1.5s `"Copied"` latch is currently active.
    #[must_use]
    pub fn expires_at(&self) -> Option<Instant> {
        self.flash.expires_at()
    }

    /// Activates the 1.5s `"Copied"` confirmation latch.
    pub fn mark_copied(&mut self) {
        self.flash.mark();
    }

    /// Clears the copy latch.
    pub fn reset(&mut self) {
        self.flash.clear();
    }
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

#[derive(Debug, Default)]
struct ChangelogCache {
    source_len: usize,
    source_hash: u64,
    initialized: bool,
    entries: Vec<(String, String)>,
}

impl ChangelogCache {
    fn get_or_parse(&mut self, md: &str) -> &[(String, String)] {
        let len = md.len();
        let hash = fnv1a64(md.as_bytes());
        if self.initialized && self.source_len == len && self.source_hash == hash {
            return &self.entries;
        }
        self.source_len = len;
        self.source_hash = hash;
        self.initialized = true;
        self.entries = parse_changelog(md)
            .into_iter()
            .map(|rel| {
                let body = rel
                    .lines
                    .iter()
                    .map(|l| format!("•  {l}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                (rel.heading, body)
            })
            .collect();
        &self.entries
    }
}

/// Output of [`about_modal`] for the current frame.
#[derive(Debug, Clone)]
pub struct AboutOutput {
    pub el: El,
    pub open: bool,
    pub copy_text: Option<String>,
    pub open_url: Option<String>,
}

/// Renders a two-column About modal: build metadata, optional brand credit, links and a 1.5s
/// `"Copied"` latch on the left; an O(releases) scrollable changelog on the right.
pub fn about_modal(
    ui: &mut Ui,
    t: &Tokens,
    state: &mut AboutState,
    spec: AboutSpec<'_>,
) -> AboutOutput {
    let close_id = format!("{}.close", spec.id);
    let copy_id = format!("{}.copy", spec.id);
    let close_b = button(ui, t, &close_id, "Close")
        .label("Close")
        .variant(Variant::Soft);
    let close_hit = close_b.clicked();
    let open = !(close_hit || (escape_pressed(ui) && !escape_consumed(ui)));

    let mut open_url: Option<String> = None;

    // Left column: identity + build facts + optional brand + links + copy button.
    let mut left_items: Vec<El> = Vec::new();
    if let Some(logo) = spec.logo {
        left_items.push(*logo);
    }
    if !spec.build.app_name.is_empty() {
        left_items.push(heading_pair(t, &spec.build.app_name, spec.summary));
    } else if let Some(summary) = spec.summary.filter(|s| !s.is_empty()) {
        left_items.push(
            ink_text(t, summary, Type::Caption, Face::Body, t.tone(Tone::Dim))
                .wrap_text()
                .w(Len::Pct(100.0))
                .min_w(0.0),
        );
    }
    left_items.push(rule(t));

    let facts = [
        ("Version", Some(spec.build.version.as_str())),
        ("Commit", spec.build.revision.as_deref()),
        ("Built", spec.build.built_at.as_deref()),
        ("Target", spec.build.target.as_deref()),
        ("Formats", spec.build.formats.as_deref()),
        ("Edition", spec.build.edition.as_deref()),
    ];
    for (label, value) in facts {
        let Some(val) = value.filter(|s| !s.trim().is_empty()) else {
            continue;
        };
        left_items.push(
            row([
                ink_text(t, label, Type::Caption, Face::Body, t.tone(Tone::Dim))
                    .w(t.text.body * 5.0)
                    .fixed(),
                ink_text(t, val, Type::Caption, Face::Mono, t.tone(Tone::Ink))
                    .lines(2)
                    .min_w(0.0)
                    .grow(1.0),
            ])
            .gap(t.space.s)
            .align(Align::Start),
        );
    }

    if let Some(brand) = spec.brand {
        left_items.push(rule(t));
        let mut brand_col: Vec<El> = Vec::new();
        if let Some(url) = brand.url.as_deref().filter(|s| !s.is_empty()) {
            let brand_id = format!("{}.brand", spec.id);
            let b = button(ui, t, &brand_id, &brand.name)
                .label(&brand.name)
                .variant(Variant::Ghost)
                .tone(Tone::Accent)
                .inline()
                .role("link");
            if b.clicked() {
                open_url = Some(url.to_owned());
            }
            brand_col.push(b.el());
        } else {
            brand_col.push(
                ink_text(t, &brand.name, Type::Label, Face::Head, t.tone(Tone::Ink)).lines(1),
            );
        }
        if let Some(tagline) = brand.tagline.as_deref().filter(|s| !s.is_empty()) {
            brand_col.push(
                ink_text(t, tagline, Type::Caption, Face::Body, t.tone(Tone::Dim))
                    .wrap_text()
                    .w(Len::Pct(100.0))
                    .min_w(0.0),
            );
        }
        left_items.push(col(brand_col).gap(t.space.xs).align(Align::Start));
    }

    left_items.push(spacer());

    let mut copy_text: Option<String> = None;
    if activated(ui, &copy_id) {
        let formatted = spec.build.format_version_info();
        ui.set_clipboard(formatted.clone());
        state.mark_copied();
        copy_text = Some(formatted);
    }
    let copied = state.flash.poll_active(ui);
    let copy_label = if copied { "Copied" } else { "Copy info" };
    let copy_b = button(ui, t, &copy_id, copy_label)
        .label(copy_label)
        .variant(Variant::Soft)
        .tone(if copied { Tone::Success } else { Tone::Accent });

    let mut footer_row: Vec<El> = Vec::new();
    for (idx, link) in spec.links.iter().enumerate() {
        if idx > 0 {
            footer_row
                .push(ink_text(t, "·", Type::Caption, Face::Body, t.tone(Tone::Dim)).lines(1));
        }
        let lid = format!("{}.link.{idx}", spec.id);
        let b = button(ui, t, &lid, &link.label)
            .label(&link.label)
            .variant(Variant::Ghost)
            .tone(Tone::Accent)
            .inline()
            .role("link");
        if b.clicked() {
            open_url = Some(link.url.clone());
        }
        footer_row.push(b.el());
    }
    footer_row.push(spacer());
    footer_row.push(copy_b.el());
    left_items.push(row(footer_row).gap(t.space.xs).align(Align::Center));

    let left = col(left_items)
        .gap(t.space.s)
        .align(Align::Stretch)
        .w(t.text.body * 20.0)
        .fixed();

    // Right column: cached changelog with O(releases) text nodes parsed only when markdown changes.
    let mut right_head = vec![
        ink_text(t, "Changelog", Type::Label, Face::Head, t.tone(Tone::Ink)).lines(1),
        spacer(),
    ];
    if let Some(url) = spec.full_changelog_url.filter(|s| !s.is_empty()) {
        let full_id = format!("{}.changelog.full", spec.id);
        let b = button(ui, t, &full_id, "Full changelog")
            .label("Full changelog")
            .variant(Variant::Ghost)
            .tone(Tone::Accent)
            .inline()
            .role("link");
        if b.clicked() {
            open_url = Some(url.to_owned());
        }
        right_head.push(b.el());
    }

    let changelog_id = format!("{}.changelog", spec.id);
    let log_el = match spec.changelog_md {
        Some(md) if !md.is_empty() => {
            let entries = ui.local::<ChangelogCache>(&changelog_id).get_or_parse(md);
            if entries.is_empty() {
                ink_text(
                    t,
                    "No changelog entries available.",
                    Type::Caption,
                    Face::Body,
                    t.tone(Tone::Dim),
                )
            } else {
                let mut nodes: Vec<El> = Vec::with_capacity(entries.len() * 2);
                for (heading, body) in entries {
                    nodes.push(
                        ink_text(t, heading, Type::Label, Face::Head, t.tone(Tone::Ink))
                            .lines(1)
                            .min_w(0.0),
                    );
                    if !body.is_empty() {
                        nodes.push(
                            ink_text(t, body, Type::Caption, Face::Body, t.tone(Tone::Ink))
                                .wrap_text()
                                .w(Len::Pct(100.0))
                                .min_w(0.0),
                        );
                    }
                }
                col(nodes).gap(t.space.xs).align(Align::Stretch)
            }
        }
        _ => ink_text(
            t,
            "No changelog entries available.",
            Type::Caption,
            Face::Body,
            t.tone(Tone::Dim),
        ),
    };

    let right = col([
        row(right_head).gap(t.space.s).align(Align::Center),
        col([log_el])
            .align(Align::Stretch)
            .scroll()
            .id(changelog_id)
            .min_h(0.0)
            .grow(1.0),
    ])
    .gap(t.space.m)
    .align(Align::Stretch)
    .min_w(0.0)
    .min_h(0.0)
    .grow(1.0);

    let header = row([
        ink_text(t, "About", Type::Title, Face::Head, t.tone(Tone::Ink)).lines(1),
        spacer(),
        close_b.el(),
    ])
    .gap(t.space.s)
    .align(Align::Center);

    let body = row([left, vrule(t), right])
        .gap(t.space.l)
        .align(Align::Stretch)
        .min_h(0.0)
        .grow(1.0);

    let el = panel(t, Tone::Surface, [header, rule(t), body])
        .w(Len::Pct(100.0))
        .h(Len::Pct(100.0))
        .max_w(t.text.body * 56.0)
        .max_h(t.text.body * 38.0)
        .min_w(0.0)
        .min_h(0.0)
        .stroke(t.tone(Tone::Hairline), t.stroke.hairline)
        .elevation(Elevation::Floating)
        .a11y(A11y::new("About", "dialog"))
        .id(spec.id);

    AboutOutput {
        el,
        open,
        copy_text,
        open_url,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use morf::prelude::{Input, Key};
    use morf_kit::testing::{Bench, centre};

    #[test]
    fn parse_changelog_strips_markdown_and_joins_continuations() {
        let md = "\
# Changelog

Preamble text
- ignored bullet before first release

## 1.2.0 (2026-12-18)

- Added [shell kit](https://example.org/shell) with **zero** `branding`
  continued on next line
* Audio → MIDI routing fix

## 1.1.0 — 2026-11-01

- Initial __public__ release with [unclosed bracket
";
        let releases = parse_changelog(md);
        assert_eq!(releases.len(), 2);
        assert_eq!(releases[0].heading, "1.2.0 (2026-12-18)");
        assert_eq!(
            releases[0].lines,
            [
                "Added shell kit with zero branding continued on next line",
                "Audio -> MIDI routing fix",
            ]
        );
        assert_eq!(releases[1].heading, "1.1.0 — 2026-11-01");
        assert_eq!(
            releases[1].lines,
            ["Initial public release with [unclosed bracket"]
        );
    }

    #[test]
    fn format_version_info_handles_minimal_and_full_fields() {
        let minimal = BuildInfo {
            app_name: "SynthBox".into(),
            version: "0.4.0".into(),
            ..BuildInfo::default()
        };
        assert_eq!(format_version_info(&minimal), "SynthBox 0.4.0");

        let full = BuildInfo {
            app_name: "SynthBox".into(),
            version: "0.4.0".into(),
            revision: Some("abc1234".into()),
            built_at: Some("2026-12-18".into()),
            target: Some("x86_64-linux".into()),
            formats: Some("CLAP · VST3".into()),
            edition: Some("Community".into()),
        };
        assert_eq!(
            full.format_version_info(),
            "SynthBox 0.4.0 (abc1234, Community, x86_64-linux, built 2026-12-18)"
        );
    }

    #[test]
    fn about_modal_copy_latch_and_escape_close() {
        let tokens = Tokens::default();
        let build = BuildInfo {
            app_name: "WaveLab".into(),
            version: "2.0.0".into(),
            revision: Some("f8e7ce3".into()),
            ..BuildInfo::default()
        };
        let links = [AboutLink {
            label: "Docs".into(),
            url: "https://example.org/docs".into(),
        }];
        let mut state = AboutState::default();
        let mut bench = Bench::new((760.0, 520.0));
        let mut copied = None;
        let mut still_open = true;

        let step = |ui: &mut Ui,
                    state: &mut AboutState,
                    copied: &mut Option<String>,
                    still_open: &mut bool| {
            let out = about_modal(
                ui,
                &tokens,
                state,
                AboutSpec {
                    id: "about",
                    build: &build,
                    summary: Some("Modular DSP workstation"),
                    changelog_md: Some("## 2.0.0\n- Native MORF 2 UI\n"),
                    full_changelog_url: Some("https://example.org/changelog"),
                    brand: None,
                    links: &links,
                    logo: None,
                },
            );
            *copied = out.copy_text;
            *still_open = out.open;
            out.el
        };

        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut state, &mut copied, &mut still_open)
        });
        assert!(still_open);
        assert!(!state.is_copied());

        let copy_pos = centre(bench.rect("about.copy"));
        bench.click(copy_pos, &mut |ui| {
            step(ui, &mut state, &mut copied, &mut still_open)
        });
        assert!(state.is_copied());
        assert_eq!(copied.as_deref(), Some("WaveLab 2.0.0 (f8e7ce3)"));
        assert_eq!(bench.clipboard.as_deref(), Some("WaveLab 2.0.0 (f8e7ce3)"));

        bench.key(Key::Escape, &mut |ui| {
            step(ui, &mut state, &mut copied, &mut still_open)
        });
        assert!(!still_open);
    }
}

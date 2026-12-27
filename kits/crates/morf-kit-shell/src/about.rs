//! About modal surface: two-column build info + cached O(releases) scrollable changelog,
//! optional brand attribution, external links, and a unified 1.5s [`CopyFlash`] clipboard latch.

use std::rc::Rc;
use std::time::Instant;

use crate::sheet;
use morf::Ui;
use morf::dsl::Elevation;
use morf::prelude::{A11y, Align, El, GridTrack, Len, col, grid, row, spacer};
use morf_kit::{Face, Tokens, Tone, Type, activated, container, ink_text, rule};
use morf_kit_controls::{Variant, button, close_btn};

use morf_kit::behavior::escape_consumed;

use crate::{CopyFlash, escape_pressed, vrule};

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
    /// Creates build metadata with the required application name and version string.
    #[must_use]
    pub fn new(app_name: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            app_name: app_name.into(),
            version: version.into(),
            ..Self::default()
        }
    }

    /// Sets the VCS revision/commit string.
    #[must_use]
    pub fn revision(mut self, revision: impl Into<String>) -> Self {
        self.revision = Some(revision.into());
        self
    }

    /// Sets the build timestamp/date string.
    #[must_use]
    pub fn built_at(mut self, built_at: impl Into<String>) -> Self {
        self.built_at = Some(built_at.into());
        self
    }

    /// Sets the target triple/platform label.
    #[must_use]
    pub fn target(mut self, target: impl Into<String>) -> Self {
        self.target = Some(target.into());
        self
    }

    /// Sets the packaged plugin format summary (e.g. `"CLAP · VST3"`).
    #[must_use]
    pub fn formats(mut self, formats: impl Into<String>) -> Self {
        self.formats = Some(formats.into());
        self
    }

    /// Sets the edition/tier label.
    #[must_use]
    pub fn edition(mut self, edition: impl Into<String>) -> Self {
        self.edition = Some(edition.into());
        self
    }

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

impl AboutBrand {
    /// Creates a publisher/brand credit with the given display name.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }

    /// Sets the brand tagline displayed beneath its name.
    #[must_use]
    pub fn tagline(mut self, tagline: impl Into<String>) -> Self {
        self.tagline = Some(tagline.into());
        self
    }

    /// Sets the external URL opened when clicking the brand name.
    #[must_use]
    pub fn url(mut self, url: impl Into<String>) -> Self {
        self.url = Some(url.into());
        self
    }
}

/// A labelled external link displayed in the About modal footer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AboutLink {
    pub label: String,
    pub url: String,
}

impl AboutLink {
    /// Creates a labelled external footer link.
    #[must_use]
    pub fn new(label: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            url: url.into(),
        }
    }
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
            let clean = strip_commit_prefix(&strip_markdown(item));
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

fn strip_commit_prefix(s: &str) -> String {
    let trimmed = s.trim_start();
    let lower = trimmed.to_ascii_lowercase();
    for prefix in ["fix:", "feat:", "improvement:", "optimization:"] {
        if lower.starts_with(prefix) {
            return trimmed[prefix.len()..].trim_start().to_owned();
        }
    }
    trimmed.to_owned()
}

fn strip_markdown(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(close) = rest.find("](") {
        let Some(open) = rest[..close].rfind('[') else {
            out.push_str(&rest[..close + 2]);
            rest = &rest[close + 2..];
            continue;
        };
        let Some(end_rel) = rest[close + 2..].find(')') else {
            break;
        };
        let end = close + 2 + end_rel;
        out.push_str(&rest[..open]);
        out.push_str(&rest[open + 1..close]);
        rest = &rest[end + 1..];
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

impl<'a> AboutSpec<'a> {
    /// Creates a borrowing [`AboutSpec`] with empty optional fields.
    #[must_use]
    pub const fn new(id: &'a str, build: &'a BuildInfo) -> Self {
        Self {
            id,
            build,
            summary: None,
            changelog_md: None,
            full_changelog_url: None,
            brand: None,
            links: &[],
            logo: None,
        }
    }

    /// Starts an owned [`AboutModal`] builder with plugin name, version, and short tagline.
    pub fn plugin(
        name: impl Into<String>,
        version: impl Into<String>,
        tagline: impl Into<String>,
    ) -> AboutModal {
        AboutModal::new(name, version, tagline)
    }
}

/// Owned builder for a standard two-column About modal, rendered with [`AboutModal::show`].
#[derive(Debug)]
#[must_use]
pub struct AboutModal {
    id: String,
    build: BuildInfo,
    summary: Option<String>,
    changelog_md: Option<String>,
    pub(crate) full_changelog_url: Option<String>,
    brand: Option<AboutBrand>,
    links: Vec<AboutLink>,
    logo: Option<Box<El>>,
    nameplate: bool,
}

impl AboutModal {
    /// Creates an About modal builder with plugin name, version, and summary tagline.
    pub fn new(
        name: impl Into<String>,
        version: impl Into<String>,
        tagline: impl Into<String>,
    ) -> Self {
        let tagline = tagline.into();
        Self {
            id: "about".to_owned(),
            build: BuildInfo::new(name, version),
            summary: (!tagline.is_empty()).then_some(tagline),
            changelog_md: None,
            full_changelog_url: None,
            brand: None,
            links: Vec::new(),
            logo: None,
            nameplate: false,
        }
    }

    /// Returns `true` when this About modal has non-empty changelog markdown to display.
    #[must_use]
    pub fn has_changelog(&self) -> bool {
        self.changelog_md
            .as_deref()
            .is_some_and(|md| !md.is_empty())
    }

    /// Overrides the modal element id (defaults to `"about"`).
    pub fn id(mut self, id: impl Into<String>) -> Self {
        self.id = id.into();
        self
    }

    /// Sets or replaces the summary tagline shown under the plugin name.
    pub fn summary(mut self, summary: impl Into<String>) -> Self {
        let s = summary.into();
        self.summary = (!s.is_empty()).then_some(s);
        self
    }

    /// Replaces the entire [`BuildInfo`] block.
    pub fn build_info(mut self, build: BuildInfo) -> Self {
        self.build = build;
        self
    }

    /// Sets the VCS revision/commit metadata field.
    pub fn revision(mut self, revision: impl Into<String>) -> Self {
        self.build = self.build.revision(revision);
        self
    }

    /// Sets the build timestamp/date metadata field.
    pub fn built_at(mut self, built_at: impl Into<String>) -> Self {
        self.build = self.build.built_at(built_at);
        self
    }

    /// Sets the target platform metadata field.
    pub fn target(mut self, target: impl Into<String>) -> Self {
        self.build = self.build.target(target);
        self
    }

    /// Sets the packaged formats metadata field.
    pub fn formats(mut self, formats: impl Into<String>) -> Self {
        self.build = self.build.formats(formats);
        self
    }

    /// Sets the edition/tier metadata field.
    pub fn edition(mut self, edition: impl Into<String>) -> Self {
        self.build = self.build.edition(edition);
        self
    }

    /// Sets the optional publisher/brand credit block.
    pub fn brand(mut self, brand: AboutBrand) -> Self {
        self.brand = Some(brand);
        self
    }

    /// Appends one footer link.
    pub fn link(mut self, label: impl Into<String>, url: impl Into<String>) -> Self {
        self.links.push(AboutLink::new(label, url));
        self
    }

    /// Appends multiple footer links.
    pub fn links(mut self, links: impl IntoIterator<Item = AboutLink>) -> Self {
        self.links.extend(links);
        self
    }

    /// Sets the Markdown changelog source displayed in the right column.
    pub fn changelog(mut self, md: impl Into<String>) -> Self {
        self.changelog_md = Some(md.into());
        self
    }

    /// Sets the URL opened by the `"Full changelog"` link.
    pub fn full_changelog_url(mut self, url: impl Into<String>) -> Self {
        self.full_changelog_url = Some(url.into());
        self
    }

    /// Sets an optional logo element rendered above the heading.
    pub fn logo(mut self, el: El) -> Self {
        self.logo = Some(Box::new(el));
        self
    }

    /// Heads the card with the name set large beside the house mark, unless there is a [`Self::logo`].
    pub(crate) const fn nameplate(mut self) -> Self {
        self.nameplate = true;
        self
    }

    /// Renders this About modal by delegating to [`about_modal`].
    pub fn show(self, ui: &mut Ui, t: &Tokens, state: &mut AboutState) -> AboutOutput {
        let nameplate = self.nameplate && self.logo.is_none();
        let nameplate =
            nameplate.then(|| Box::new(crate::matari::nameplate(t, &self.build.app_name)));
        let spec = AboutSpec {
            id: &self.id,
            build: &self.build,
            summary: self.summary.as_deref(),
            changelog_md: self.changelog_md.as_deref(),
            full_changelog_url: self.full_changelog_url.as_deref(),
            brand: self.brand.as_ref(),
            links: &self.links,
            logo: self.logo.or(nameplate),
        };
        about_modal(ui, t, state, spec)
    }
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

/// Maximum number of newest releases that extract clickable Accent link rows beneath their body,
/// keeping very large changelogs bounded well below MORF's text cache cap.
const RICH_CHANGELOG_RELEASES: usize = 6;

#[derive(Debug, Clone, PartialEq, Eq)]
struct CachedRelease {
    heading: String,
    body: String,
    links: Vec<(String, String)>,
}

#[derive(Debug)]
struct ChangelogCache {
    source_len: usize,
    source_hash: u64,
    initialized: bool,
    entries: Rc<[CachedRelease]>,
}

impl Default for ChangelogCache {
    fn default() -> Self {
        Self {
            source_len: 0,
            source_hash: 0,
            initialized: false,
            entries: Rc::from([]),
        }
    }
}

fn extract_markdown_links(s: &str, out: &mut Vec<(String, String)>) {
    let mut rest = s;
    while let Some(close) = rest.find("](") {
        let Some(open) = rest[..close].rfind('[') else {
            rest = &rest[close + 2..];
            continue;
        };
        let Some(end_rel) = rest[close + 2..].find(')') else {
            break;
        };
        let end = close + 2 + end_rel;
        let label = strip_markdown(&rest[open + 1..close]);
        let url = rest[close + 2..end].trim();
        let valid_url = url.starts_with("https://") || url.starts_with("http://");
        if !label.is_empty() && valid_url && !out.iter().any(|(_, existing)| existing == url) {
            out.push((label, url.to_owned()));
        }
        rest = &rest[end + 1..];
    }
}

fn parse_changelog_cached(md: &str) -> Rc<[CachedRelease]> {
    let mut raw_releases: Vec<(String, Vec<String>)> = Vec::new();
    for raw in md.lines() {
        if let Some(h) = raw.strip_prefix("## ") {
            raw_releases.push((strip_markdown(h), Vec::new()));
            continue;
        }
        let Some((_, lines)) = raw_releases.last_mut() else {
            continue;
        };
        if let Some(item) = raw.strip_prefix("- ").or_else(|| raw.strip_prefix("* ")) {
            let trimmed = strip_commit_prefix(item.trim());
            if !trimmed.is_empty() {
                lines.push(trimmed);
            }
        } else if raw.starts_with("  ")
            && !raw.trim().is_empty()
            && let Some(last) = lines.last_mut()
        {
            last.push(' ');
            last.push_str(raw.trim());
        }
    }
    raw_releases
        .into_iter()
        .enumerate()
        .map(|(idx, (heading, lines))| {
            let mut links = Vec::new();
            let mut plain_lines = Vec::with_capacity(lines.len());
            for line in &lines {
                if idx < RICH_CHANGELOG_RELEASES {
                    extract_markdown_links(line, &mut links);
                }
                let clean = strip_commit_prefix(&strip_markdown(line));
                if !clean.is_empty() {
                    plain_lines.push(format!("•  {clean}"));
                }
            }
            CachedRelease {
                heading,
                body: plain_lines.join("\n"),
                links,
            }
        })
        .collect::<Vec<_>>()
        .into()
}

impl ChangelogCache {
    fn get_or_parse(&mut self, md: &str) -> Rc<[CachedRelease]> {
        let len = md.len();
        let hash = fnv1a64(md.as_bytes());
        if self.initialized && self.source_len == len && self.source_hash == hash {
            return Rc::clone(&self.entries);
        }
        self.source_len = len;
        self.source_hash = hash;
        self.initialized = true;
        self.entries = parse_changelog_cached(md);
        Rc::clone(&self.entries)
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
    let (close_el, close_hit) = close_btn(ui, t, &close_id);
    let open = !(close_hit || (escape_pressed(ui) && !escape_consumed(ui)));

    let mut open_url: Option<String> = None;

    // Left column: identity + build facts + optional brand + links + copy button.
    let mut left_items: Vec<El> = Vec::new();
    let has_logo = spec.logo.is_some();
    if let Some(logo) = spec.logo {
        left_items.push(*logo);
    }
    if !has_logo && !spec.build.app_name.is_empty() {
        left_items.push(container::item_heading(
            t,
            &spec.build.app_name,
            spec.summary.unwrap_or_default(),
        ));
    } else if let Some(summary) = spec.summary.filter(|s| !s.is_empty()) {
        left_items.push(
            ink_text(t, summary, Type::Caption, Face::Body, t.tone(Tone::Dim))
                .wrap_text()
                .w(Len::Pct(100.0))
                .min_w(0.0),
        );
    }

    let mut fact_rows: Vec<El> = Vec::new();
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
        fact_rows.push(ink_text(t, label, Type::Caption, Face::Body, t.tone(Tone::Dim)).lines(1));
        fact_rows.push(
            ink_text(t, val, Type::Caption, Face::Mono, t.tone(Tone::Ink))
                .wrap_text()
                .min_w(0.0),
        );
    }

    // A grid, not rows: a value that wraps is measured in the width it gets.
    left_items.push(
        grid(2, fact_rows)
            .grid_tracks([GridTrack::Px(t.text.body * 5.0), GridTrack::Fr(1.0)])
            .gap(t.space.s)
            .line_gap(t.space.xs)
            .align(Align::Start),
    );

    if let Some(brand) = spec.brand {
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
        left_items.push(col(brand_col).gap(t.space.xxs).align(Align::Start));
    }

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

    let mut links: Vec<El> = Vec::new();
    for (idx, link) in spec.links.iter().enumerate() {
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
        // The dot stays with the link before it when the links wrap.
        let dot = (idx + 1 < spec.links.len())
            .then(|| ink_text(t, "·", Type::Caption, Face::Body, t.tone(Tone::Dim)).lines(1));
        links.push(
            row(std::iter::once(b.el()).chain(dot))
                .gap(t.space.xs)
                .align(Align::Center)
                .fixed(),
        );
    }
    let links = row(links).gap(t.space.xs).wrap().min_w(0.0).grow(1.0);
    let footer_row = row([links, copy_b.el().fixed()])
        .gap(t.space.l)
        .align(Align::Center);
    left_items.push(
        col([rule(t), footer_row])
            .gap(t.space.m)
            .align(Align::Stretch),
    );

    let changelog = spec.changelog_md.filter(|md| !md.is_empty());
    // A small window scrolls to the links instead of cutting them off.
    let mut left = col([col(left_items).gap(t.space.l).align(Align::Stretch)])
        .align(Align::Stretch)
        .scroll_y()
        .id(format!("{}.facts", spec.id))
        .min_h(0.0);
    let body = if let Some(md) = changelog {
        left = left.w(t.text.body * 20.0).fixed();
        let log = changelog_column(ui, t, spec.id, md, spec.full_changelog_url, &mut open_url);
        row([left, vrule(t), log])
            .gap(t.space.l)
            .align(Align::Stretch)
            .min_h(0.0)
            .grow(1.0)
    } else {
        left.max_w(t.text.body * 28.0)
    };

    let header = row([
        ink_text(t, "About", Type::Title, Face::Head, t.tone(Tone::Ink)).lines(1),
        spacer(),
        close_el,
    ])
    .gap(t.space.s)
    .align(Align::Center);

    let (max_w, max_h) = if changelog.is_some() {
        (t.text.body * 56.0, t.text.body * 38.0)
    } else {
        (t.text.body * 30.0, t.text.body * 26.0)
    };
    let el = sheet(t, [header, body])
        .gap(t.space.l)
        .pad(t.space.xl)
        .max_w(max_w)
        .max_h(max_h)
        .min_w(0.0)
        .min_h(0.0)
        .elevation(Elevation::Floating)
        .a11y(A11y::new("About", "dialog"))
        .id(spec.id);
    // Short facts hug their text. A changelog takes the width there is, up to the maximum:
    // without this the card keeps its full width and leaves a small window.
    let el = if changelog.is_some() {
        el.w(Len::Pct(100.0))
    } else {
        el
    };

    AboutOutput {
        el,
        open,
        copy_text,
        open_url,
    }
}

/// The scrolling changelog, parsed only when its source changes.
fn changelog_column(
    ui: &mut Ui,
    t: &Tokens,
    id: &str,
    md: &str,
    full_url: Option<&str>,
    open_url: &mut Option<String>,
) -> El {
    let mut head = vec![
        ink_text(t, "Changelog", Type::Label, Face::Head, t.tone(Tone::Ink)).lines(1),
        spacer(),
    ];
    if let Some(url) = full_url.filter(|s| !s.is_empty()) {
        let full_id = format!("{id}.changelog.full");
        let b = button(ui, t, &full_id, "Full changelog")
            .label("Full changelog")
            .variant(Variant::Ghost)
            .tone(Tone::Accent)
            .inline()
            .role("link");
        if b.clicked() {
            *open_url = Some(url.to_owned());
        }
        head.push(b.el());
    }
    let log_id = format!("{id}.changelog");
    let entries = ui.local::<ChangelogCache>(&log_id).get_or_parse(md);
    let mut link_idx = 0usize;
    let releases: Vec<El> = entries
        .iter()
        .map(|rel| {
            let mut nodes = vec![
                ink_text(t, &rel.heading, Type::Label, Face::Head, t.tone(Tone::Ink))
                    .lines(1)
                    .min_w(0.0),
            ];
            if !rel.body.is_empty() {
                nodes.push(
                    ink_text(t, &rel.body, Type::Caption, Face::Body, t.tone(Tone::Ink))
                        .wrap_text()
                        .w(Len::Pct(100.0))
                        .min_w(0.0),
                );
            }
            if !rel.links.is_empty() {
                let mut link_els: Vec<El> = Vec::with_capacity(rel.links.len());
                for (idx, (label, url)) in rel.links.iter().enumerate() {
                    let lid = format!("{id}.changelog.link.{link_idx}");
                    link_idx += 1;
                    let b = button(ui, t, &lid, label)
                        .label(label)
                        .ty(Type::Caption)
                        .variant(Variant::Ghost)
                        .tone(Tone::Accent)
                        .inline()
                        .role("link");
                    if b.clicked() {
                        *open_url = Some(url.clone());
                    }
                    let dot = (idx + 1 < rel.links.len()).then(|| {
                        ink_text(t, "·", Type::Caption, Face::Body, t.tone(Tone::Dim)).lines(1)
                    });
                    link_els.push(
                        row(std::iter::once(b.el()).chain(dot))
                            .gap(t.space.xs)
                            .align(Align::Center)
                            .fixed(),
                    );
                }
                nodes.push(
                    row(link_els)
                        .gap(t.space.xs)
                        .wrap()
                        .w(Len::Pct(100.0))
                        .min_w(0.0),
                );
            }
            col(nodes).gap(t.space.xxs).align(Align::Stretch)
        })
        .collect();
    let releases = col(releases).gap(t.space.l).align(Align::Stretch);
    let log = col([releases])
        .align(Align::Stretch)
        .pad((0.0, t.space.l, 0.0, 0.0))
        .scroll_y()
        .id(log_id)
        .min_h(0.0)
        .grow(1.0);
    col([row(head).gap(t.space.s).align(Align::Center), log])
        .gap(t.space.m)
        .align(Align::Stretch)
        .min_w(0.0)
        .min_h(0.0)
        .grow(1.0)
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

    #[test]
    fn about_spec_plugin_builder_renders_brand_links_and_copy() {
        let tokens = Tokens::default();
        let mut state = AboutState::default();
        let mut bench = Bench::new((760.0, 520.0));
        let mut copied = None;
        let mut opened = None;

        let step = |ui: &mut Ui,
                    state: &mut AboutState,
                    copied: &mut Option<String>,
                    opened: &mut Option<String>| {
            let out = AboutSpec::plugin("SynthBox", "1.2.3", "Polyphonic studio synth")
                .revision("a1b2c3d")
                .formats("CLAP · VST3")
                .brand(
                    AboutBrand::new("Example Audio")
                        .tagline("Instrument tools")
                        .url("https://example.org"),
                )
                .link("Docs", "https://example.org/docs")
                .changelog("## 1.2.3\n- Concise builder API\n")
                .show(ui, &tokens, state);
            *copied = out.copy_text;
            *opened = out.open_url;
            out.el
        };

        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut state, &mut copied, &mut opened)
        });
        assert!(bench.rect("about").w > 0.0);

        let link_pos = centre(bench.rect("about.link.0"));
        bench.click(link_pos, &mut |ui| {
            step(ui, &mut state, &mut copied, &mut opened)
        });
        assert_eq!(opened.as_deref(), Some("https://example.org/docs"));

        let copy_pos = centre(bench.rect("about.copy"));
        bench.click(copy_pos, &mut |ui| {
            step(ui, &mut state, &mut copied, &mut opened)
        });
        assert_eq!(copied.as_deref(), Some("SynthBox 1.2.3 (a1b2c3d)"));
    }

    #[test]
    fn parse_changelog_strips_commit_prefixes() {
        let md = "## 1.0.0\n\
                  - fix: Prevent click on loop seam\n\
                  - feat: Add horizontal bar slider\n\
                  - Improvement: Smoother OKLCH plane\n\
                  - optimization: Cache frame layout\n\
                  - Unprefixed release note\n";
        let releases = parse_changelog(md);
        assert_eq!(releases.len(), 1);
        assert_eq!(
            releases[0].lines,
            vec![
                "Prevent click on loop seam",
                "Add horizontal bar slider",
                "Smoother OKLCH plane",
                "Cache frame layout",
                "Unprefixed release note",
            ]
        );
    }

    #[test]
    fn changelog_renders_clickable_markdown_links() {
        let tokens = Tokens::default();
        let mut state = AboutState::default();
        let mut bench = Bench::new((760.0, 520.0));
        let mut opened = None;
        let md = "## 1.2.3\n- Fixed arr[0] and see [Release Notes](https://example.org/notes) for details\n";
        let mut links = Vec::new();
        extract_markdown_links(md, &mut links);
        assert_eq!(
            links,
            vec![(
                "Release Notes".to_owned(),
                "https://example.org/notes".to_owned()
            )]
        );
        let mut build = |ui: &mut Ui| {
            let out = AboutModal::new("SynthBox", "1.2.3", "")
                .changelog(md)
                .show(ui, &tokens, &mut state);
            opened = out.open_url;
            out.el
        };
        bench.frame(Input::default(), &mut build);
        let link = bench.rect("about.changelog.link.0");
        assert!(link.w > 0.0 && link.h > 0.0);
        bench.click(centre(link), &mut build);
        assert_eq!(opened.as_deref(), Some("https://example.org/notes"));
    }

    #[test]
    fn compact_about_hugs_links_and_card_height() {
        let tokens = Tokens::studio();
        let mut state = AboutState::default();
        let mut bench = Bench::new((760.0, 520.0));
        bench.frame(Input::default(), &mut |ui| {
            let out = crate::matari::about("Example", "1.4.0 (2026-12-27 22:18 IST)", "")
                .show(ui, &tokens, &mut state);
            col([out.el]).center().full()
        });
        let card = bench.rect("about");
        let brand = bench.rect("about.brand");
        let l0 = bench.rect("about.link.0");
        let l1 = bench.rect("about.link.1");
        let l2 = bench.rect("about.link.2");
        let copy = bench.rect("about.copy");

        assert!(
            brand.w > 0.0 && brand.w < 140.0,
            "about.brand must hug its text width: {brand:?}"
        );
        for (name, r) in [("l0", l0), ("l1", l1), ("l2", l2)] {
            assert!(
                r.w > 0.0 && r.w < 100.0,
                "{name} must hug its text width: {r:?}"
            );
        }
        assert!(
            (l0.y - l1.y).abs() < 2.0 && (l0.y - l2.y).abs() < 2.0,
            "footer links must stay on one horizontal row: l0={l0:?} l1={l1:?} l2={l2:?}"
        );
        assert!(
            l2.x + l2.w < copy.x,
            "footer links must not overlap Copy info: l2={l2:?} copy={copy:?}"
        );
        let bottom_pad = (card.y + card.h) - (copy.y + copy.h);
        assert!(
            card.h < 255.0 && bottom_pad < tokens.space.xl + 8.0,
            "compact card must hug its content vertically: card={card:?} copy={copy:?} bottom_pad={bottom_pad}"
        );
    }
}

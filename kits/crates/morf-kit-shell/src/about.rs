//! About modal surface: product identity, expandable build info + cached bounded scrollable changelog,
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

use crate::{CopyFeedback, CopyFlash, escape_pressed};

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

/// Keep social shortcuts compact while retaining the link's accessible name and tooltip.
fn social_mark(url: &str) -> Option<&'static morf::raw::SvgDocument> {
    use morf::raw::SvgDocument;
    use std::sync::LazyLock;
    static DISCORD: LazyLock<SvgDocument> = LazyLock::new(|| {
        SvgDocument::parse(include_str!("../assets/discord.svg")).expect("bundled Discord mark")
    });
    static X: LazyLock<SvgDocument> = LazyLock::new(|| {
        SvgDocument::parse(r#"<svg viewBox="0 0 24 24"><path fill="currentColor" fill-rule="evenodd" d="M2 2 H8 L13 9 L19 2 H22 L14.3 10.7 L22 22 H16 L10.5 14 L3.5 22 H1 L9.3 12.4 Z M5 3.6 L17 20.4 H19 L7 3.6 Z"/></svg>"#).expect("X mark")
    });
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let host = rest.split(['/', '?', '#']).next()?.to_ascii_lowercase();
    let host = host.as_str();
    match host.strip_prefix("www.").unwrap_or(host) {
        "discord.gg" | "discord.com" => Some(&DISCORD),
        "x.com" | "twitter.com" => Some(&X),
        _ => None,
    }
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

/// Owned builder for a standard About modal, rendered with [`AboutModal::show`].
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

    /// Returns `true` when this About modal has release notes to display.
    #[must_use]
    pub fn has_changelog(&self) -> bool {
        self.changelog_md
            .as_deref()
            .is_some_and(|md| !parse_changelog_cached(md).entries.is_empty())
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

    /// Replaces the standard nameplate. The kit still supplies version, details and actions.
    pub fn logo(mut self, el: El) -> Self {
        self.logo = Some(Box::new(el));
        self
    }

    /// Use the house mark and product name unless the product supplies its own logo.
    pub(crate) const fn nameplate(mut self) -> Self {
        self.nameplate = true;
        self
    }

    /// Renders this About modal by delegating to [`about_modal`].
    pub fn show(self, ui: &mut Ui, t: &Tokens, state: &mut AboutState) -> AboutOutput {
        let brand_mark = self.nameplate && self.logo.is_none();
        let nameplate =
            brand_mark.then(|| Box::new(crate::matari::nameplate(t, &self.build.app_name)));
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
        render_about(ui, t, state, spec, brand_mark)
    }
}

/// Persistent UI state for [`about_modal`].
#[derive(Debug, Clone, Default)]
pub struct AboutState {
    flash: CopyFlash,
    details: bool,
}

impl AboutState {
    /// Returns `true` while the 1.5s `"Copied"` confirmation latch is active.
    #[must_use]
    pub fn is_copied(&self) -> bool {
        self.flash.active()
    }

    /// Returns `true` while the 1.5s clipboard write failure latch is active.
    #[must_use]
    pub fn is_copy_failed(&self) -> bool {
        self.flash.failed()
    }

    /// Returns `true` while a queued clipboard write is awaiting host acknowledgement.
    #[must_use]
    pub const fn is_copy_pending(&self) -> bool {
        self.flash.is_pending()
    }

    /// Expiry instant if the 1.5s copy feedback latch is currently active.
    #[must_use]
    pub fn expires_at(&self) -> Option<Instant> {
        self.flash.expires_at()
    }

    /// Queues `text` to the OS clipboard on `ui` and tracks its exclusive write acknowledgement.
    pub fn write_clipboard(&mut self, ui: &mut Ui, text: impl Into<String>) {
        self.flash.write(ui, text);
    }

    /// Marks a clipboard write with `token` as queued and awaiting native write confirmation.
    pub fn begin_copy(&mut self, token: morf_kit::ClipboardWriteToken) {
        self.flash.begin_write(token);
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

/// Maximum number of newest non-empty published releases rendered in the in-app About changelog.
///
/// A non-empty `## Unreleased` section at the top is preserved without counting against this cap;
/// older published releases beyond this limit are omitted and replaced by a single muted caption.
const MAX_CHANGELOG_RELEASES: usize = 12;

fn is_unreleased_heading(heading: &str) -> bool {
    heading
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim()
        .eq_ignore_ascii_case("unreleased")
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CachedRelease {
    heading: String,
    body: String,
    links: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CachedChangelog {
    entries: Rc<[CachedRelease]>,
    omitted: usize,
}

impl Default for CachedChangelog {
    fn default() -> Self {
        Self {
            entries: Rc::from([]),
            omitted: 0,
        }
    }
}

#[derive(Debug, Default)]
struct ChangelogCache {
    source_len: usize,
    source_hash: u64,
    initialized: bool,
    parsed: CachedChangelog,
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

/// Parses and bounds `CHANGELOG.md` for in-app rendering: keeps an optional non-empty top
/// `## Unreleased` section plus at most [`MAX_CHANGELOG_RELEASES`] newest non-empty published
/// releases, extracts clickable links only for the first [`RICH_CHANGELOG_RELEASES`] kept
/// sections, and counts omitted non-empty older releases without allocating their text.
fn parse_changelog_cached(md: &str) -> CachedChangelog {
    #[derive(Default)]
    struct Builder {
        entries: Vec<CachedRelease>,
        published_count: usize,
        omitted: usize,
        current_heading: Option<String>,
        current_lines: Vec<String>,
        current_capped: bool,
        current_capped_has_bullet: bool,
    }

    impl Builder {
        fn flush(&mut self) {
            if self.current_capped {
                if self.current_capped_has_bullet {
                    self.omitted += 1;
                }
                self.current_capped_has_bullet = false;
                return;
            }
            let Some(heading) = self.current_heading.take() else {
                return;
            };
            let raw_lines = std::mem::take(&mut self.current_lines);
            if raw_lines.is_empty() {
                return;
            }
            let is_top_unreleased = self.entries.is_empty() && is_unreleased_heading(&heading);
            if !is_top_unreleased && self.published_count >= MAX_CHANGELOG_RELEASES {
                self.omitted += 1;
                return;
            }
            let rich = self.entries.len() < RICH_CHANGELOG_RELEASES;
            let mut links = Vec::new();
            let mut plain_lines = Vec::with_capacity(raw_lines.len());
            for line in &raw_lines {
                if rich {
                    extract_markdown_links(line, &mut links);
                }
                let clean = strip_commit_prefix(&strip_markdown(line));
                if !clean.is_empty() {
                    plain_lines.push(format!("•  {clean}"));
                }
            }
            self.entries.push(CachedRelease {
                heading,
                body: plain_lines.join("\n"),
                links,
            });
            if !is_top_unreleased {
                self.published_count += 1;
            }
        }
    }

    let mut b = Builder::default();
    for raw in md.lines() {
        if let Some(h) = raw.strip_prefix("## ") {
            b.flush();
            b.current_capped = b.published_count >= MAX_CHANGELOG_RELEASES;
            b.current_capped_has_bullet = false;
            b.current_heading = (!b.current_capped).then(|| strip_markdown(h));
            continue;
        }
        if b.current_capped {
            if !b.current_capped_has_bullet
                && let Some(item) = raw.strip_prefix("- ").or_else(|| raw.strip_prefix("* "))
                && !strip_commit_prefix(item.trim()).is_empty()
            {
                b.current_capped_has_bullet = true;
            }
            continue;
        }
        if b.current_heading.is_none() {
            continue;
        }
        if let Some(item) = raw.strip_prefix("- ").or_else(|| raw.strip_prefix("* ")) {
            let trimmed = strip_commit_prefix(item.trim());
            if !trimmed.is_empty() {
                b.current_lines.push(trimmed);
            }
        } else if raw.starts_with("  ")
            && !raw.trim().is_empty()
            && let Some(last) = b.current_lines.last_mut()
        {
            last.push(' ');
            last.push_str(raw.trim());
        }
    }
    b.flush();

    CachedChangelog {
        entries: b.entries.into(),
        omitted: b.omitted,
    }
}

impl ChangelogCache {
    fn get_or_parse(&mut self, md: &str) -> CachedChangelog {
        let len = md.len();
        let hash = fnv1a64(md.as_bytes());
        if self.initialized && self.source_len == len && self.source_hash == hash {
            return self.parsed.clone();
        }
        self.source_len = len;
        self.source_hash = hash;
        self.initialized = true;
        self.parsed = parse_changelog_cached(md);
        self.parsed.clone()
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

/// Renders a single-column About modal: build metadata, optional brand credit, links and a 1.5s
/// `"Copied"` latch. The identity and release history share one scroll region.
pub fn about_modal(
    ui: &mut Ui,
    t: &Tokens,
    state: &mut AboutState,
    spec: AboutSpec<'_>,
) -> AboutOutput {
    render_about(ui, t, state, spec, false)
}

fn render_about(
    ui: &mut Ui,
    t: &Tokens,
    state: &mut AboutState,
    spec: AboutSpec<'_>,
    brand_mark: bool,
) -> AboutOutput {
    let close_id = format!("{}.close", spec.id);
    let copy_id = format!("{}.copy", spec.id);
    let (close_el, close_hit) = close_btn(ui, t, &close_id);
    let open = !(close_hit || (escape_pressed(ui) && !escape_consumed(ui)));

    let mut open_url: Option<String> = None;

    let mut header = Vec::new();
    if brand_mark {
        header.push(crate::matari::logo(t, t.size.icon));
    }
    if let Some(brand) = spec.brand {
        if let Some(url) = brand.url.as_deref().filter(|url| !url.is_empty()) {
            let link = button(ui, t, format!("{}.brand", spec.id), &brand.name)
                .label(&brand.name)
                .variant(Variant::Ghost)
                .tone(Tone::Ink)
                .inline()
                .role("link");
            if link.clicked() {
                open_url = Some(url.to_owned());
            }
            header.push(link.el().fixed());
        } else {
            header.push(ink_text(
                t,
                &brand.name,
                Type::Label,
                Face::Head,
                t.tone(Tone::Ink),
            ));
        }
        if let Some(tagline) = brand.tagline.as_deref().filter(|s| !s.is_empty()) {
            header.push(
                ink_text(t, tagline, Type::Caption, Face::Body, t.tone(Tone::Dim))
                    .wrap_text()
                    .min_w(0.0),
            );
        }
    } else {
        header.push(ink_text(
            t,
            "About",
            Type::Label,
            Face::Head,
            t.tone(Tone::Dim),
        ));
    }
    header.extend([spacer(), close_el.fixed()]);
    let header = row(header).gap(t.space.m).align(Align::Center).fixed();

    let name = spec.logo.map_or_else(
        || {
            ink_text(
                t,
                &spec.build.app_name,
                Type::Title,
                Face::Head,
                t.tone(Tone::Ink),
            )
            .wrap_text()
        },
        |logo| *logo,
    );
    let mut identity = vec![name.min_w(0.0)];
    if !spec.build.version.trim().is_empty() {
        identity.push(
            ink_text(
                t,
                &spec.build.version,
                Type::Label,
                Face::Mono,
                t.tone(Tone::Dim),
            )
            .wrap_text()
            .min_w(0.0)
            .id(format!("{}.version", spec.id)),
        );
    }
    let mut body = vec![
        row(identity)
            .wrap()
            .gap(t.space.l)
            .line_gap(t.space.xs)
            .align(Align::Center),
    ];
    if let Some(summary) = spec.summary.filter(|s| !s.is_empty()) {
        body.push(
            ink_text(t, summary, Type::Body, Face::Body, t.tone(Tone::Dim))
                .id(format!("{}.summary", spec.id))
                .wrap_text()
                .min_w(0.0),
        );
    }

    let facts = [
        ("Edition", spec.build.edition.as_deref()),
        ("Formats", spec.build.formats.as_deref()),
        ("Target", spec.build.target.as_deref()),
        ("Built", spec.build.built_at.as_deref()),
        ("Commit", spec.build.revision.as_deref()),
    ];
    let mut facts = facts
        .into_iter()
        .filter_map(|(label, value)| value.filter(|s| !s.trim().is_empty()).map(|v| (label, v)))
        .peekable();
    if facts.peek().is_some() {
        let details_id = format!("{}.details", spec.id);
        if activated(ui, &details_id) {
            state.details = !state.details;
        }
        let details_state = if state.details {
            "expanded"
        } else {
            "collapsed"
        };
        let details = button(ui, t, details_id, "Build details")
            .label(if state.details {
                "−  Build details"
            } else {
                "+  Build details"
            })
            .variant(Variant::Ghost)
            .tone(Tone::Ink)
            .inline()
            .el()
            .a11y(A11y::new("Build details", "button").value(details_state));
        body.push(row([details]));
        if state.details {
            let cells = facts.flat_map(|(label, value)| {
                [
                    ink_text(t, label, Type::Caption, Face::Body, t.tone(Tone::Dim)).lines(1),
                    ink_text(t, value, Type::Caption, Face::Mono, t.tone(Tone::Ink))
                        .wrap_text()
                        .min_w(0.0),
                ]
            });
            body.push(
                grid(2, cells)
                    .grid_tracks([GridTrack::Auto, GridTrack::Fr(1.0)])
                    .gap(t.space.l)
                    .line_gap(t.space.xs)
                    .align(Align::Start)
                    .id(format!("{}.metadata", spec.id)),
            );
        }
    }

    let mut copy_text: Option<String> = None;
    let mut feedback = state.flash.poll_feedback(ui);
    if activated(ui, &copy_id) {
        let formatted = spec.build.format_version_info();
        state.write_clipboard(ui, formatted.clone());
        feedback = CopyFeedback::Idle;
        copy_text = Some(formatted);
    }
    let (copy_label, copy_tone) = match feedback {
        CopyFeedback::Copied => ("Copied", Tone::Success),
        CopyFeedback::Failed => ("Copy failed", Tone::Danger),
        CopyFeedback::Idle => ("Copy info", Tone::Ink),
    };
    let copy_b = button(ui, t, &copy_id, copy_label)
        .label(copy_label)
        .variant(Variant::Soft)
        .tone(copy_tone);

    let mut links: Vec<El> = Vec::new();
    for (idx, link) in spec.links.iter().enumerate() {
        let lid = format!("{}.link.{idx}", spec.id);
        let b = button(ui, t, &lid, &link.label)
            .variant(Variant::Ghost)
            .tone(Tone::Ink)
            .inline()
            .role("link");
        let b = if let Some(mark) = social_mark(&link.url) {
            b.picture(t.size.control, |t, ink| {
                let side = t.size.icon;
                let key = morf::raw::CanvasKey::new(0x736f636c)
                    .str(&link.url)
                    .color(ink)
                    .f32(side)
                    .finish();
                morf::raw::canvas_keyed(key, move |r| {
                    let h = r.w * mark.view_box.h / mark.view_box.w;
                    let target = morf::geometry::Rect::new(r.x, r.y + (r.h - h) * 0.5, r.w, h);
                    mark.to_draw_list(target, ink.to_linear_rgba().to_array())
                })
                .size(side, side)
            })
        } else {
            b.label(&link.label)
        };
        if b.clicked() {
            open_url = Some(link.url.clone());
        }
        links.push(b.el().min_h(t.size.control).fixed().tip(&link.label));
    }
    let links = container::strip(t, links)
        .min_w(0.0)
        .grow(1.0)
        .line_gap(t.space.xs);
    let footer = grid(2, [links, copy_b.el().fixed()])
        .grid_tracks([GridTrack::Fr(1.0), GridTrack::Auto])
        .gap(t.space.l)
        .align(Align::Center)
        .fixed();

    let changelog = spec
        .changelog_md
        .map(|md| {
            ui.local::<ChangelogCache>(format!("{}.changelog", spec.id))
                .get_or_parse(md)
        })
        .filter(|parsed| !parsed.entries.is_empty());
    if let Some(parsed) = &changelog {
        body.push(rule(t));
        body.push(changelog_column(
            ui,
            t,
            spec.id,
            parsed,
            spec.full_changelog_url,
            &mut open_url,
        ));
    }
    let scroll_id = if changelog.is_some() {
        "changelog"
    } else {
        "facts"
    };
    let body = col(body)
        .gap(t.space.l)
        .align(Align::Stretch)
        .pad((0.0, t.space.l, 0.0, 0.0))
        .scroll_y()
        .min_h(0.0)
        .grow(1.0)
        .id(format!("{}.{scroll_id}", spec.id));
    let el = sheet(t, [header, body, rule(t).fixed(), footer])
        .min_w(0.0)
        .min_h(0.0)
        .elevation(Elevation::Floating)
        .a11y(A11y::new("About", "dialog"))
        .id(spec.id);
    let el = if changelog.is_some() {
        el.w(Len::Pct(100.0))
            .max_w(t.text.body * 42.0)
            .max_h(t.text.body * 34.0)
    } else {
        el.max_w(t.text.body * 30.0).max_h(t.text.body * 26.0)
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
    changelog: &CachedChangelog,
    full_url: Option<&str>,
    open_url: &mut Option<String>,
) -> El {
    let full_url = full_url.filter(|s| !s.is_empty());
    let mut head = vec![
        ink_text(t, "What’s new", Type::Label, Face::Head, t.tone(Tone::Ink)).lines(1),
        spacer(),
    ];
    if let Some(url) = full_url {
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
    let mut link_idx = 0usize;
    let mut releases: Vec<El> = changelog
        .entries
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
    if changelog.omitted > 0 {
        let note = if full_url.is_some() {
            format!(
                "Showing latest {MAX_CHANGELOG_RELEASES} releases — open Full changelog for earlier history"
            )
        } else {
            format!("Showing latest {MAX_CHANGELOG_RELEASES} releases")
        };
        releases.push(
            ink_text(t, note, Type::Caption, Face::Body, t.tone(Tone::Dim))
                .wrap_text()
                .w(Len::Pct(100.0))
                .min_w(0.0)
                .id(format!("{id}.changelog.truncated")),
        );
    }
    let releases = col(releases).gap(t.space.l).align(Align::Stretch);
    col([
        row(head).gap(t.space.s).align(Align::Center).wrap(),
        releases,
    ])
    .gap(t.space.m)
    .align(Align::Stretch)
    .min_w(0.0)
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
        assert!(!state.is_copied(), "must not claim Copied before write ack");
        assert!(state.is_copy_pending());
        assert_eq!(copied.as_deref(), Some("WaveLab 2.0.0 (f8e7ce3)"));
        assert_eq!(bench.clipboard.as_deref(), Some("WaveLab 2.0.0 (f8e7ce3)"));

        // Failed clipboard write must surface failure instead of false "Copied".
        bench.ui.acknowledge_clipboard_write(false);
        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut state, &mut copied, &mut still_open)
        });
        assert!(!state.is_copied());
        assert!(state.is_copy_failed());

        // Successful clipboard write activates the "Copied" confirmation latch.
        bench.click(copy_pos, &mut |ui| {
            step(ui, &mut state, &mut copied, &mut still_open)
        });
        bench.ui.acknowledge_clipboard_write(true);
        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut state, &mut copied, &mut still_open)
        });
        assert!(state.is_copied());
        assert!(!state.is_copy_failed());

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
    fn empty_release_headings_keep_the_compact_layout() {
        let t = Tokens::studio();
        let mut state = AboutState::default();
        let mut bench = Bench::new((720.0, 480.0));
        for (md, expected) in [
            ("## Unreleased", false),
            ("## 1.0\n- New", true),
            ("## Unreleased\n## 1.0", false),
        ] {
            bench.frame(Input::default(), &mut |ui| {
                let page = crate::matari::about("Example", "1.0", "").changelog(md);
                assert_eq!(page.has_changelog(), expected);
                col([page.show(ui, &t, &mut state).el]).center().full()
            });
            assert_eq!(bench.ui.rect("about.changelog").is_some(), expected);
            assert_eq!(bench.ui.rect("about.changelog.full").is_some(), expected);
            assert_eq!(bench.ui.rect("about.facts").is_some(), !expected);
        }
    }

    #[test]
    fn social_links_keep_their_destination_and_hit_area() {
        let t = Tokens::studio();
        let mut state = AboutState::default();
        let mut bench = Bench::new((380.0, 260.0));
        bench.ui.set_accessibility(true);
        let mut destination = None;
        let mut view = |ui: &mut Ui| {
            let out = crate::matari::about("Example", "1.0", "")
                .link("X", "https://x.com/example")
                .show(ui, &t, &mut state);
            destination = out.open_url;
            col([out.el]).center().full()
        };
        bench.frame(Input::default(), &mut view);
        let x = bench.rect("about.link.3");
        assert!(x.w >= t.size.control && x.h >= t.size.control);
        bench.click(centre(x), &mut view);
        assert_eq!(destination.as_deref(), Some("https://x.com/example"));
        assert!(social_mark("https://x.com.example.org/").is_none());
        assert!(social_mark("HTTPS://WWW.X.COM?from=app").is_some());
        assert!(social_mark("https://Discord.GG#invite").is_some());
    }

    #[test]
    fn small_about_keeps_custom_brand_links_and_actions_reachable() {
        let t = Tokens::studio();
        let mut state = AboutState::default();
        let mut bench = Bench::new((320.0, 220.0));
        let mut opened = None;
        let mut view = |ui: &mut Ui| {
            let out = crate::matari::about("Example", "1.0", "")
                .logo(crate::matari::logo(&t, t.size.control).id("custom"))
                .link("Report a bug", "https://example.org/report")
                .changelog("## Unreleased\n## 1.0\n- Fixed a bug.\n".repeat(8))
                .show(ui, &t, &mut state);
            opened = out.open_url;
            col([out.el]).center().full()
        };
        bench.frame(Input::default(), &mut view);
        assert!(bench.rect("custom").w > 0.0);
        let notes = bench.rect("about.changelog");
        assert!(notes.w > 240.0 && notes.h > 0.0, "{notes:?}");
        for id in ["about.link.3", "about.close", "about.copy", "about.version"] {
            let r = bench.rect(id);
            assert!(
                r.x >= 0.0 && r.y >= 0.0 && r.x + r.w <= 320.0 && r.y + r.h <= 220.0,
                "{id} {r:?}"
            );
        }
        bench.click(centre(bench.rect("about.link.3")), &mut view);
        assert_eq!(opened.as_deref(), Some("https://example.org/report"));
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

    fn build_numbered_changelog(count: usize, include_unreleased: bool) -> String {
        use std::fmt::Write as _;
        let mut md = String::new();
        if include_unreleased {
            md.push_str(
                "## Unreleased\n- Pending [draft note](https://example.org/unreleased)\n\n",
            );
        }
        for n in (1..=count).rev() {
            let _ = writeln!(
                md,
                "## 1.{n}.0\n- Release {n} details in [notes {n}](https://example.org/r/{n})\n"
            );
        }
        md
    }

    fn scene_has_text(bench: &Bench, needle: &str) -> bool {
        bench.ui.scene().commands.iter().any(
            |cmd| matches!(cmd, morf::raw::PaintCmd::Text { text, .. } if text.contains(needle)),
        )
    }

    #[test]
    fn long_changelog_caps_to_latest_12_releases_bounds_links_and_shows_truncation_note() {
        let md = build_numbered_changelog(30, false);
        let parsed = parse_changelog_cached(&md);
        assert_eq!(parsed.entries.len(), MAX_CHANGELOG_RELEASES);
        assert_eq!(parsed.omitted, 30 - MAX_CHANGELOG_RELEASES);
        assert_eq!(parsed.entries[0].heading, "1.30.0");
        assert_eq!(parsed.entries[MAX_CHANGELOG_RELEASES - 1].heading, "1.19.0");
        for (idx, rel) in parsed.entries.iter().enumerate() {
            assert_eq!(
                rel.links.len(),
                usize::from(idx < RICH_CHANGELOG_RELEASES),
                "release {idx} link count must respect RICH_CHANGELOG_RELEASES"
            );
        }

        // With `full_changelog_url`: 12 releases rendered, links bounded to 6, full-changelog note shown.
        let t = Tokens::studio();
        let mut state = AboutState::default();
        let mut bench = Bench::new((760.0, 520.0));
        bench.frame(Input::default(), &mut |ui| {
            AboutModal::new("Example", "1.30.0", "")
                .changelog(&md)
                .full_changelog_url("https://example.org/changelog")
                .show(ui, &t, &mut state)
                .el
        });
        for idx in 0..RICH_CHANGELOG_RELEASES {
            assert!(
                bench
                    .ui
                    .rect(format!("about.changelog.link.{idx}"))
                    .is_some(),
                "expected clickable link {idx} within RICH_CHANGELOG_RELEASES"
            );
        }
        assert!(
            bench
                .ui
                .rect(format!("about.changelog.link.{RICH_CHANGELOG_RELEASES}"))
                .is_none(),
            "links beyond RICH_CHANGELOG_RELEASES must not render as buttons"
        );
        let note_rect = bench.rect("about.changelog.truncated");
        assert!(note_rect.w > 0.0 && note_rect.h > 0.0, "{note_rect:?}");
        assert!(scene_has_text(&bench, "1.30.0"));
        assert!(scene_has_text(&bench, "1.19.0"));
        assert!(!scene_has_text(&bench, "1.18.0"));
        assert!(scene_has_text(
            &bench,
            "Showing latest 12 releases — open Full changelog for earlier history"
        ));

        // Without `full_changelog_url`: concise truncation caption without Full changelog pointer.
        let mut state_no_url = AboutState::default();
        let mut bench_no_url = Bench::new((760.0, 520.0));
        bench_no_url.frame(Input::default(), &mut |ui| {
            AboutModal::new("Example", "1.30.0", "")
                .changelog(&md)
                .show(ui, &t, &mut state_no_url)
                .el
        });
        assert!(bench_no_url.ui.rect("about.changelog.truncated").is_some());
        assert!(scene_has_text(&bench_no_url, "Showing latest 12 releases"));
        assert!(!scene_has_text(&bench_no_url, "open Full changelog"));

        // Non-empty `## Unreleased` at the top is preserved without counting against the 12 published cap.
        let with_unreleased = build_numbered_changelog(13, true);
        let parsed_unreleased = parse_changelog_cached(&with_unreleased);
        assert_eq!(parsed_unreleased.entries.len(), MAX_CHANGELOG_RELEASES + 1);
        assert_eq!(parsed_unreleased.entries[0].heading, "Unreleased");
        assert_eq!(parsed_unreleased.entries[1].heading, "1.13.0");
        assert_eq!(
            parsed_unreleased.entries[MAX_CHANGELOG_RELEASES].heading,
            "1.2.0"
        );
        assert_eq!(parsed_unreleased.omitted, 1);
    }

    #[test]
    fn short_changelog_up_to_12_releases_has_no_truncation_note() {
        let t = Tokens::studio();
        for include_unreleased in [false, true] {
            let md = build_numbered_changelog(MAX_CHANGELOG_RELEASES, include_unreleased);
            let parsed = parse_changelog_cached(&md);
            assert_eq!(parsed.omitted, 0);
            assert_eq!(
                parsed.entries.len(),
                MAX_CHANGELOG_RELEASES + usize::from(include_unreleased)
            );

            let mut state = AboutState::default();
            let mut bench = Bench::new((760.0, 520.0));
            bench.frame(Input::default(), &mut |ui| {
                AboutModal::new("Example", "1.12.0", "")
                    .changelog(&md)
                    .full_changelog_url("https://example.org/changelog")
                    .show(ui, &t, &mut state)
                    .el
            });
            assert!(
                bench.ui.rect("about.changelog.truncated").is_none(),
                "<= 12 published releases must not display a truncation note"
            );
            assert!(!scene_has_text(&bench, "Showing latest"));
        }
    }

    #[test]
    fn about_details_toggle_exposes_collapsed_and_expanded_a11y_state() {
        let t = Tokens::studio();
        let mut state = AboutState::default();
        let mut bench = Bench::new((760.0, 520.0));
        bench.ui.set_accessibility(true);

        let mut view = |ui: &mut Ui| {
            AboutSpec::plugin("SynthBox", "1.2.3", "Modular studio instrument")
                .revision("a1b2c3d")
                .formats("CLAP · VST3")
                .show(ui, &t, &mut state)
                .el
        };

        let details_a11y = |bench: &Bench| {
            let node = bench
                .ui
                .access_nodes()
                .into_iter()
                .find(|n| n.id == morf::Id::of("about.details"))
                .expect("about.details a11y node");
            assert!(node.focusable, "about.details toggle must remain focusable");
            (
                node.a11y.name.clone(),
                node.a11y.role.as_str(),
                node.a11y.value.clone(),
            )
        };

        bench.frame(Input::default(), &mut view);
        assert!(bench.ui.rect("about.metadata").is_none());
        let collapsed = details_a11y(&bench);
        assert_eq!(collapsed.0, "Build details");
        assert_eq!(collapsed.1, "button");
        assert_eq!(collapsed.2.as_deref(), Some("collapsed"));

        bench.click(centre(bench.rect("about.details")), &mut view);
        assert!(bench.ui.rect("about.metadata").is_some());
        let expanded = details_a11y(&bench);
        assert_eq!(expanded.0, "Build details");
        assert_eq!(expanded.1, "button");
        assert_eq!(expanded.2.as_deref(), Some("expanded"));
        assert_ne!(collapsed.2, expanded.2);

        bench.click(centre(bench.rect("about.details")), &mut view);
        assert!(bench.ui.rect("about.metadata").is_none());
        let collapsed_again = details_a11y(&bench);
        assert_eq!(collapsed_again.2.as_deref(), Some("collapsed"));
    }
}

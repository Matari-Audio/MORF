//! A guided tour over the live editor. All but one region is blurred and dimmed, and a coach card
//! docks beside that region. From step to step the bright window glides across the workspace.
//!
//! A step names its region by the id of a live element, so the tour follows whatever the layout
//! does. [`TourState::open_for_hover`] opens it on the region under the pointer.
//!
//! ```
//! use morf::prelude::{El, Ui};
//! use morf_kit::Tokens;
//! use morf_kit_shell::tour::{TourConfig, TourState, TourStep, tour_overlay};
//!
//! const STEPS: &[TourStep] = &[
//!     TourStep::new("Cutoff", "Where the filter starts to work.").target("cutoff").interactive(),
//!     TourStep::new("That is all", "Press ? over any control to come back to it."),
//! ];
//!
//! fn overlay(ui: &mut Ui, t: &Tokens, state: &mut TourState) -> Option<El> {
//!     let tour = TourConfig::new("tour", STEPS);
//!     tour_overlay(ui, t, state, &tour, |_, _| None).el
//! }
//! ```

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use moose_core::prefs::{PrefsFile, user_config_dir};

use morf::Ui;
use morf::prelude::{
    A11y, Align, Color, El, GridTrack, Id, Justify, Key, Len, Mods, Rect, block, col, grid, row,
    spacer, stack,
};
use morf::raw::MemoToken;
use morf_kit::{Face, RadiusRole, Shape, Tokens, Tone, Type, activated, art, container, ink_text};
use morf_kit_controls::{Variant, button, close_btn};

/// Preferred size of the coach card. It is as high as its text, and scrolls where it has to.
const CARD: (f32, f32) = (436.0, 280.0);
/// The least room worth docking the card in.
const CARD_MIN: (f32, f32) = (280.0, 168.0);
/// The least width of a region that had to make room for the card.
const SPOT_MIN: f32 = 48.0;
/// Room between the region and the card, for the caret.
const GAP: f32 = 16.0;
const CARET: f32 = 8.0;
/// Width of the headings of a card's points.
const HEADING: f32 = 104.0;
/// How dark everything but the region is.
const VEIL: f32 = 0.72;
/// How much wider than its rest the frame starts on a new region.
const LOCK: f32 = 10.0;
/// The glow around the frame, inside out: distance, width and opacity of each ring.
const GLOW: [(f32, f32, f32); 3] = [(2.0, 2.0, 0.34), (4.0, 2.0, 0.16), (6.5, 3.0, 0.07)];
const STEP_TAGS: [&str; MAX_STEPS] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11"];

/// The most steps that a tour shows; later ones are left out.
pub const MAX_STEPS: usize = 12;

/// One line of a coach card: what it is about, and what to know of that.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TourPoint {
    pub heading: &'static str,
    pub detail: &'static str,
}

impl TourPoint {
    #[must_use]
    pub const fn new(heading: &'static str, detail: &'static str) -> Self {
        Self { heading, detail }
    }
}

/// One stop of a tour.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TourStep {
    /// The id of the live element to light up. Without one, the card stands in the middle.
    pub target: Option<&'static str>,
    /// The part of the target to light, as fractions `(x, y, w, h)` of it.
    pub part: (f32, f32, f32, f32),
    pub title: &'static str,
    pub summary: &'static str,
    pub points: &'static [TourPoint],
    /// Whether the region can be used while it is lit.
    pub interactive: bool,
}

impl TourStep {
    #[must_use]
    pub const fn new(title: &'static str, summary: &'static str) -> Self {
        Self {
            target: None,
            part: (0.0, 0.0, 1.0, 1.0),
            title,
            summary,
            points: &[],
            interactive: false,
        }
    }
    #[must_use]
    pub const fn target(mut self, id: &'static str) -> Self {
        self.target = Some(id);
        self
    }
    /// Lights only this part of a large target, as fractions of it.
    #[must_use]
    pub const fn part(mut self, x: f32, y: f32, w: f32, h: f32) -> Self {
        self.part = (x, y, w, h);
        self
    }
    #[must_use]
    pub const fn points(mut self, points: &'static [TourPoint]) -> Self {
        self.points = points;
        self
    }
    #[must_use]
    pub const fn interactive(mut self) -> Self {
        self.interactive = true;
        self
    }

    fn rect(&self, ui: &Ui) -> Option<Rect> {
        let r = ui.rect(self.target?).filter(|r| r.w > 0.0 && r.h > 0.0)?;
        let (x, y, w, h) = self.part;
        Some(Rect {
            x: r.x + x * r.w,
            y: r.y + y * r.h,
            w: w * r.w,
            h: h * r.h,
        })
    }
}

/// What a tour shows.
///
/// Its parts are named after `id`: `"{id}::card"`, `"::close"`, `"::skip"`, `"::back"`, `"::next"`,
/// `"::step::0"` and on, and around the region `"::veil::top"`, `"::bottom"`, `"::left"` and
/// `"::right"`.
#[derive(Debug, Clone, Copy)]
pub struct TourConfig {
    pub id: &'static str,
    pub steps: &'static [TourStep],
}

impl TourConfig {
    #[must_use]
    pub const fn new(id: &'static str, steps: &'static [TourStep]) -> Self {
        Self { id, steps }
    }

    fn len(&self) -> usize {
        self.steps.len().min(MAX_STEPS)
    }
}

/// Whether a key asks what the control under the pointer does: `?`, on any layout that types it
/// with Shift and `/` too.
#[must_use]
pub const fn is_inspect_key(key: Key, mods: Mods) -> bool {
    match key {
        Key::Char('?') => !mods.ctrl && !mods.meta,
        Key::Char('/') => mods.shift && !mods.ctrl && !mods.meta,
        _ => false,
    }
}

/// Whether [`is_inspect_key`] was pressed on this frame, other than into a text field.
#[must_use]
pub fn inspect_pressed(ui: &Ui) -> bool {
    !ui.focus_is_text() && ui.keys().iter().any(|k| is_inspect_key(k.key, k.mods))
}

/// Environment variable set by headless UI contract runners to suppress first-run auto-open.
pub const CONTRACT_CHILD_ENV: &str = "MOOSE_MORF_UI_CONTRACT_CHILD";

fn parse_bool_flag(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" | "force" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn parse_env_bool(name: &str) -> Option<bool> {
    let raw = std::env::var(name).ok()?;
    parse_bool_flag(&raw)
}

fn resolve_auto_open(seen: bool, env_override_value: Option<&str>, contract_child: bool) -> bool {
    if contract_child {
        return false;
    }
    env_override_value
        .and_then(parse_bool_flag)
        .unwrap_or(!seen)
}

/// Process-local record of `(prefs_path, key)` entries already marked seen in this session so
/// subsequent [`Onboarding::new`] calls in the same process never race against detached saves.
fn seen_prefs_in_session() -> &'static Mutex<HashSet<(PathBuf, &'static str)>> {
    static SEEN: OnceLock<Mutex<HashSet<(PathBuf, &'static str)>>> = OnceLock::new();
    SEEN.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Configuration for per-user [`Onboarding`] guided-tour persistence in `prefs.txt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OnboardingConfig {
    /// Vendor directory name under the user's config folder.
    pub vendor: &'static str,
    /// Plugin directory name under `vendor`.
    pub plugin: &'static str,
    /// Key inside `prefs.txt` storing whether the tour has been seen.
    pub prefs_key: &'static str,
    /// Optional environment variable name that forces auto-open on (`1`/`true`/`yes`/`on`/`force`)
    /// or off (`0`/`false`/`no`/`off`).
    pub env_override: Option<&'static str>,
}

impl OnboardingConfig {
    /// Default key written to `prefs.txt`.
    pub const DEFAULT_PREFS_KEY: &'static str = "onboarding_seen";

    /// Creates a config storing `<config_dir>/<vendor>/<plugin>/prefs.txt` with key
    /// [`Self::DEFAULT_PREFS_KEY`].
    #[must_use]
    pub const fn new(vendor: &'static str, plugin: &'static str) -> Self {
        Self {
            vendor,
            plugin,
            prefs_key: Self::DEFAULT_PREFS_KEY,
            env_override: None,
        }
    }

    /// Overrides the `prefs.txt` key name (for compatibility with existing preference files).
    #[must_use]
    pub const fn with_prefs_key(mut self, key: &'static str) -> Self {
        self.prefs_key = key;
        self
    }

    /// Sets an optional environment variable name that overrides first-run auto-open.
    #[must_use]
    pub const fn with_env_override(mut self, env_var: &'static str) -> Self {
        self.env_override = Some(env_var);
        self
    }
}

/// Outcome of [`Onboarding::guide_keys`] for the current frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuideKeyEvent {
    /// No guide key action occurred.
    None,
    /// `?` opened the guide on the hovered region; callers should dismiss transient popovers.
    Opened,
    /// `?` closed the open guide (and persisted the seen marker).
    Closed,
    /// Another popover or menu is active, so tour navigation keys were held for this frame.
    Held,
}

impl GuideKeyEvent {
    /// Returns `true` when `?` opened or closed the guide on this frame.
    #[must_use]
    pub const fn toggled(self) -> bool {
        matches!(self, Self::Opened | Self::Closed)
    }
}

/// Guided-tour controller with per-user `prefs.txt` persistence, environment override,
/// headless contract-runner suppression, deferred first-run auto-open, and `?` key handling.
#[derive(Debug)]
pub struct Onboarding {
    tour: TourState,
    config: TourConfig,
    pending_auto_open: bool,
    prefs: Option<Arc<Mutex<PrefsFile>>>,
    prefs_key: &'static str,
    seen: bool,
    async_save: bool,
}

impl Onboarding {
    /// Creates a guided-tour controller with optional per-user persistence.
    ///
    /// Auto-open is suppressed when `persist` is `false` (headless tests or detached previews),
    /// when [`CONTRACT_CHILD_ENV`] is set, or when `config.env_override` evaluates to `false`.
    /// Disk writes on [`Self::close`] run on a detached background thread so closing the tour
    /// never blocks the UI thread on `fsync`.
    #[must_use]
    pub fn new(tour: TourConfig, config: OnboardingConfig, persist: bool) -> Self {
        if !persist || std::env::var_os(CONTRACT_CHILD_ENV).is_some() {
            return Self::headless(tour);
        }
        let prefs = user_config_dir()
            .map(|dir| {
                dir.join(config.vendor)
                    .join(config.plugin)
                    .join("prefs.txt")
            })
            .and_then(|path| PrefsFile::at(path).ok());
        let env_val = config
            .env_override
            .and_then(|name| std::env::var(name).ok());
        Self::from_prefs(tour, prefs, config.prefs_key, env_val.as_deref(), true)
    }

    /// Creates a non-persisted controller that never touches disk and never auto-opens.
    #[must_use]
    pub fn headless(tour: TourConfig) -> Self {
        Self {
            tour: TourState::default(),
            config: tour,
            pending_auto_open: false,
            prefs: None,
            prefs_key: OnboardingConfig::DEFAULT_PREFS_KEY,
            seen: true,
            async_save: false,
        }
    }

    /// Creates a controller backed by an explicit `prefs.txt` path.
    ///
    /// Saves synchronously on [`Self::close`] so isolated tests and harnesses can immediately
    /// verify the persisted preference file without sleeping.
    #[must_use]
    pub fn at(tour: TourConfig, path: impl Into<PathBuf>) -> Self {
        Self::at_with_key(tour, path, OnboardingConfig::DEFAULT_PREFS_KEY, None)
    }

    /// Like [`Self::at`], with a custom `prefs.txt` key and optional environment variable
    /// override.
    #[must_use]
    pub fn at_with_key(
        tour: TourConfig,
        path: impl Into<PathBuf>,
        prefs_key: &'static str,
        env_override: Option<&'static str>,
    ) -> Self {
        let prefs = PrefsFile::at(path).ok();
        let env_val = env_override.and_then(|name| std::env::var(name).ok());
        Self::from_prefs(tour, prefs, prefs_key, env_val.as_deref(), false)
    }

    fn from_prefs(
        tour: TourConfig,
        prefs: Option<PrefsFile>,
        prefs_key: &'static str,
        env_override_value: Option<&str>,
        async_save: bool,
    ) -> Self {
        let seen = prefs.as_ref().is_none_or(|file| {
            let in_session = async_save
                && seen_prefs_in_session()
                    .lock()
                    .is_ok_and(|set| set.contains(&(file.path().to_path_buf(), prefs_key)));
            in_session || file.bool(prefs_key).unwrap_or(false)
        });
        let pending_auto_open = resolve_auto_open(seen, env_override_value, false);
        Self {
            tour: TourState::default(),
            config: tour,
            pending_auto_open,
            prefs: prefs.map(|file| Arc::new(Mutex::new(file))),
            prefs_key,
            seen,
            async_save,
        }
    }

    /// Whether the guide overlay is currently visible.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.tour.is_open()
    }

    /// Current zero-based step index.
    #[must_use]
    pub const fn step(&self) -> usize {
        self.tour.step()
    }

    /// Whether the guide is open and its current step targets an element id starting with `region`.
    #[must_use]
    pub fn lights(&self, region: &str) -> bool {
        self.tour.lights(self.config.steps, region)
    }

    /// Direct read access to the underlying [`TourState`].
    #[must_use]
    pub const fn state(&self) -> &TourState {
        &self.tour
    }

    /// Direct mutable access to the underlying [`TourState`].
    pub fn state_mut(&mut self) -> &mut TourState {
        &mut self.tour
    }

    /// One-shot first-run latch: auto-opens once no blocking surface (such as a shell modal) is
    /// covering the editor. Returns `true` on the call that opens the guide.
    pub const fn maybe_auto_open(&mut self, suppressed: bool) -> bool {
        if self.pending_auto_open && !suppressed {
            self.pending_auto_open = false;
            self.tour.open_at(0);
            true
        } else {
            false
        }
    }

    /// Opens the guide at step `0` without a frame (useful in headless tests).
    pub const fn open(&mut self) {
        self.pending_auto_open = false;
        self.tour.open_at(0);
    }

    /// Opens the guide at `step` without a frame.
    pub const fn open_at(&mut self, step: usize) {
        self.pending_auto_open = false;
        self.tour.open_at(step);
    }

    /// Reopens the guide from step `0` on an explicit user click (for example `?` button or
    /// Settings replay). The key or click that opened it will not also step forward.
    pub fn open_on(&mut self, ui: &Ui) {
        self.pending_auto_open = false;
        self.tour.open_on(ui, 0);
    }

    /// Opens the guide on the smallest region under the pointer, or step `0` if none matches.
    pub fn open_for_hover(&mut self, ui: &Ui) {
        self.pending_auto_open = false;
        self.tour.open_for_hover(ui, self.config.steps);
    }

    /// Closes the guide and persists the seen flag once (skipping disk I/O once already seen).
    pub fn close(&mut self) {
        self.pending_auto_open = false;
        self.tour.close();
        if self.seen {
            return;
        }
        self.seen = true;
        let Some(prefs) = self.prefs.as_ref() else {
            return;
        };
        let key = self.prefs_key;
        if self.async_save {
            if let Ok(guard) = prefs.lock()
                && let Ok(mut set) = seen_prefs_in_session().lock()
            {
                set.insert((guard.path().to_path_buf(), key));
            }
            let prefs = Arc::clone(prefs);
            let _ = std::thread::Builder::new()
                .name("morf-onboarding-save".into())
                .spawn(move || {
                    if let Ok(mut file) = prefs.lock() {
                        file.set(key, 1.0_f64);
                        let _ = file.save();
                    }
                });
        } else if let Ok(mut file) = prefs.lock() {
            file.set(key, 1.0_f64);
            let _ = file.save();
        }
    }

    /// Whether the open guide claims `key`, for a view's `claims_key`.
    #[must_use]
    pub const fn claims_key(&self, key: Key) -> bool {
        self.tour.claims_key(key)
    }

    /// Leaves this frame's keys to another surface (such as a popover or context menu open over
    /// the guide).
    pub fn hold_keys(&mut self, ui: &Ui) {
        self.tour.hold_keys(ui);
    }

    /// Handles the `?` inspect shortcut and defers tour navigation keys while menus or popovers
    /// are busy.
    ///
    /// - When `shell_covers` is `true`, returns [`GuideKeyEvent::None`].
    /// - When `?` is pressed: closes an open guide ([`GuideKeyEvent::Closed`]), or opens on the
    ///   hovered region when `!open_blocked` ([`GuideKeyEvent::Opened`]).
    /// - Otherwise, when `hold_keys_while` is `true`, holds keys for this frame
    ///   ([`GuideKeyEvent::Held`]).
    pub fn guide_keys(
        &mut self,
        ui: &Ui,
        shell_covers: bool,
        open_blocked: bool,
        hold_keys_while: bool,
    ) -> GuideKeyEvent {
        if shell_covers {
            return GuideKeyEvent::None;
        }
        if inspect_pressed(ui) {
            if self.is_open() {
                self.close();
                return GuideKeyEvent::Closed;
            }
            if !open_blocked {
                self.open_for_hover(ui);
                return GuideKeyEvent::Opened;
            }
            return GuideKeyEvent::None;
        }
        if hold_keys_while {
            self.hold_keys(ui);
            return GuideKeyEvent::Held;
        }
        GuideKeyEvent::None
    }

    /// Renders [`tour_overlay`] when open and automatically calls [`Self::close`] (persisting the
    /// seen preference) if the user dismissed or finished the tour on this frame.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        t: &Tokens,
        action: impl FnOnce(&mut Ui, usize) -> Option<El>,
    ) -> TourOutput {
        let out = tour_overlay(ui, t, &mut self.tour, &self.config, action);
        if out.closed {
            self.close();
        }
        out
    }
}

/// Process-local record of seen-marker paths already closed in this session so subsequent
/// `TourState::with_first_run` calls in the same process never race against background disk writes.
fn seen_in_session() -> &'static Mutex<HashSet<PathBuf>> {
    static SEEN: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    SEEN.get_or_init(|| Mutex::new(HashSet::new()))
}

fn read_seen_flag(path: &Path) -> bool {
    if seen_in_session().lock().is_ok_and(|set| set.contains(path)) {
        return true;
    }
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    text.lines().any(|line| {
        let trimmed = line.trim();
        trimmed == "1"
            || trimmed.eq_ignore_ascii_case("true")
            || trimmed.eq_ignore_ascii_case("seen = true")
            || trimmed.eq_ignore_ascii_case("seen = 1")
    })
}

/// Where a tour is.
#[derive(Debug, Clone, Default)]
pub struct TourState {
    open: bool,
    step: usize,
    /// The frame whose keys are dealt with.
    keys_of: Option<MemoToken>,
    /// The step on the last frame. None on the first frame of a tour.
    drawn: Option<usize>,
    /// Frames spent waiting for a target that is not laid out.
    waited: u8,
    /// Queued first-run auto-open waiting for blocking overlays to clear.
    pending_auto_open: bool,
    /// Optional path storing the per-user first-run seen marker.
    seen_file: Option<PathBuf>,
}

impl TourState {
    /// Creates a tour state with optional per-user first-run persistence at `seen_file`.
    ///
    /// Auto-open is suppressed when `seen_file` is `None` (headless tests / non-persisted hosts)
    /// or when `MOOSE_MORF_UI_CONTRACT_CHILD` is set. When `env_override` names an environment
    /// variable set to `1/true/yes/on/force` or `0/false/no/off`, that value overrides the
    /// persisted seen state.
    #[must_use]
    pub fn with_first_run(seen_file: Option<PathBuf>, env_override: Option<&str>) -> Self {
        if seen_file.is_none() || std::env::var_os(CONTRACT_CHILD_ENV).is_some() {
            return Self::default();
        }
        let seen = seen_file.as_deref().is_some_and(read_seen_flag);
        let pending_auto_open = env_override.and_then(parse_env_bool).unwrap_or(!seen);
        Self {
            pending_auto_open,
            seen_file,
            ..Self::default()
        }
    }

    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.open
    }
    #[must_use]
    pub const fn step(&self) -> usize {
        self.step
    }
    /// Returns `true` when the tour is open and the current step targets an element id starting
    /// with `region`.
    #[must_use]
    pub fn lights(&self, steps: &[TourStep], region: &str) -> bool {
        self.open
            && steps
                .get(self.step)
                .and_then(|s| s.target)
                .is_some_and(|id| id.starts_with(region))
    }
    /// Opens the tour on first run once `suppressed` (for example an open shell modal) clears.
    /// Returns `true` on the call that opens the tour.
    pub const fn maybe_auto_open(&mut self, suppressed: bool) -> bool {
        if self.pending_auto_open && !suppressed {
            self.open_at(0);
            true
        } else {
            false
        }
    }
    /// Opens the tour at `step`. Prefer [`Self::open_on`] where there is a frame.
    pub const fn open_at(&mut self, step: usize) {
        self.open = true;
        self.step = step;
        self.drawn = None;
        self.waited = 0;
        self.pending_auto_open = false;
    }
    /// Opens the tour at `step`. The key that did it does not also step on.
    pub fn open_on(&mut self, ui: &Ui, step: usize) {
        self.open_at(step);
        self.hold_keys(ui);
    }
    /// Toggles the tour: closes it (and records the first-run seen marker) if open, otherwise
    /// opens at `step`. Returns whether the tour is now open.
    pub fn toggle_on(&mut self, ui: &Ui, step: usize) -> bool {
        if self.open {
            self.close();
            false
        } else {
            self.open_on(ui, step);
            true
        }
    }
    /// Opens the tour on the smallest region under the pointer, or at its start.
    ///
    /// Matches a step's highlighted sub-region first; if the pointer is on another part of a
    /// target that uses [`TourStep::part`], falls back to the full target element.
    pub fn open_for_hover(&mut self, ui: &Ui, steps: &[TourStep]) {
        let at = ui.last_pointer();
        let hit = |r: Rect| {
            let inside = at.is_some_and(|p| {
                (r.x..=r.x + r.w).contains(&p.x) && (r.y..=r.y + r.h).contains(&p.y)
            });
            inside.then_some(r.w * r.h)
        };
        let pick = |rect_of: fn(&TourStep, &Ui) -> Option<Rect>| {
            steps
                .iter()
                .take(MAX_STEPS)
                .enumerate()
                .filter_map(|(i, s)| Some((i, hit(rect_of(s, ui)?)?)))
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .map(|u| u.0)
        };
        let step = pick(TourStep::rect)
            .or_else(|| pick(|s, ui| ui.rect(s.target?).filter(|r| r.w > 0.0 && r.h > 0.0)))
            .unwrap_or(0);
        self.open_on(ui, step);
    }
    /// Handles the `?` inspect shortcut when not typing in a text field, opening the tour on the
    /// region under the pointer. Returns `true` when triggered so callers can close other
    /// overlays.
    pub fn handle_inspect_key(&mut self, ui: &Ui, steps: &[TourStep]) -> bool {
        if inspect_pressed(ui) {
            self.open_for_hover(ui, steps);
            true
        } else {
            false
        }
    }
    /// Persists the first-run seen marker once per session (when configured via
    /// [`Self::with_first_run`]) and clears any queued auto-open.
    ///
    /// Disk persistence runs on a detached background thread outside unit tests so clicking
    /// `Done`, `Skip`, or `Close` never stalls the UI main thread on `fsync` / `sync_dir`.
    pub fn mark_seen(&mut self) {
        self.pending_auto_open = false;
        if let Some(path) = self.seen_file.take() {
            if let Ok(mut set) = seen_in_session().lock() {
                set.insert(path.clone());
            }
            #[cfg(test)]
            {
                let _ = moose_core::file::write(&path, "seen = true\n");
            }
            #[cfg(not(test))]
            {
                let _ = std::thread::Builder::new()
                    .name("morf-tour-seen".into())
                    .spawn(move || {
                        let _ = moose_core::file::write(&path, "seen = true\n");
                    });
            }
        }
    }
    /// Closes the tour and persists the first-run seen marker if configured.
    pub fn close(&mut self) {
        self.open = false;
        self.mark_seen();
    }
    /// Leaves the keys of this frame to someone else, such as a menu that is open over the tour.
    pub fn hold_keys(&mut self, ui: &Ui) {
        self.keys_of = Some(ui.memo_token());
    }
    /// Whether the open tour wants `key`, for the `claims_key` of a view.
    #[must_use]
    pub const fn claims_key(&self, key: Key) -> bool {
        self.open
            && matches!(
                key,
                Key::Escape | Key::Left | Key::Right | Key::Enter | Key::Space
            )
    }

    /// Escape closes, the arrows step, Enter and Space step on. A control that has the keyboard
    /// keeps all of them but Escape.
    fn take_keys(&mut self, ui: &Ui, tour: &TourConfig) {
        let frame = ui.memo_token();
        if self.keys_of.replace(frame) == Some(frame) {
            return;
        }
        let card = Id::from(tour.id).join("card");
        let step = &tour.steps[self.step];
        let used = step.interactive && step.target.is_some_and(|id| ui.group_focused(id));
        let on_card = ui.group_focus_visible(card);
        for press in ui.keys() {
            match press.key {
                Key::Escape => return self.close(),
                Key::Left if !used => self.step = self.step.saturating_sub(1),
                Key::Right if !used => self.step = (self.step + 1).min(tour.len() - 1),
                Key::Enter | Key::Space if !used && !on_card => {
                    if !self.advance(tour) {
                        return;
                    }
                }
                _ => {}
            }
        }
    }

    /// The next step, or the end. Whether the tour is still open.
    fn advance(&mut self, tour: &TourConfig) -> bool {
        if self.step + 1 < tour.len() {
            self.step += 1;
        } else {
            self.close();
        }
        self.open
    }
}

/// What a frame of [`tour_overlay`] came to.
#[derive(Debug)]
pub struct TourOutput {
    /// Lies over the whole window.
    pub el: Option<El>,
    /// Whether the user ended the tour on this frame.
    pub closed: bool,
}

/// The side of the region that the card is at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TourSide {
    Below,
    Above,
    Right,
    Left,
    /// No region is lit, and the card is in the middle of the window.
    Center,
}

/// Where the lit region and the card are. They never meet, and neither leaves the window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TourPlacement {
    pub spot: Option<Rect>,
    pub side: TourSide,
    /// The room that the card has. It is as wide as that, and at the end towards the region.
    pub room: Rect,
}

fn right(r: Rect) -> f32 {
    r.x + r.w
}
fn bottom(r: Rect) -> f32 {
    r.y + r.h
}
fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect { x, y, w, h }
}

/// `r` grown by `by`, on whole px, and inside a window of `size` with a px left for the frame.
fn grown(r: Rect, by: f32, size: (f32, f32)) -> Rect {
    let end = |v: f32, most: f32| (v + by).round().clamp(1.0, (most - 1.0).max(1.0));
    let start = |v: f32, most: f32| (v - by).round().clamp(1.0, (most - 1.0).max(1.0));
    let (x, y) = (start(r.x, size.0), start(r.y, size.1));
    let (w, h) = (end(right(r), size.0) - x, end(bottom(r), size.1) - y);
    rect(x, y, w.max(0.0), h.max(0.0))
}

/// Docks a card beside `spot`, in a window of `size`, `margin` from its edges. A region that leaves
/// no room on any side gives some up.
#[must_use]
pub fn place(spot: Option<Rect>, size: (f32, f32), margin: f32) -> TourPlacement {
    let (vw, vh) = size;
    let safe = rect(
        margin,
        margin,
        (vw - 2.0 * margin).max(0.0),
        (vh - 2.0 * margin).max(0.0),
    );
    let wide = CARD.0.min(safe.w);
    let middle = TourPlacement {
        spot: None,
        side: TourSide::Center,
        room: rect((vw - wide) / 2.0, safe.y, wide, safe.h),
    };
    let Some(mut spot) = spot.filter(|s| s.w > 0.0 && s.h > 0.0) else {
        return middle;
    };
    let x = (spot.x + spot.w / 2.0 - wide / 2.0).clamp(safe.x, right(safe) - wide);
    let below = bottom(spot) + GAP;
    let after = right(spot) + GAP;
    let before = (spot.x - GAP - safe.x).clamp(0.0, CARD.0);
    let rooms = [
        (TourSide::Below, rect(x, below, wide, bottom(safe) - below)),
        (
            TourSide::Above,
            rect(x, safe.y, wide, spot.y - GAP - safe.y),
        ),
        (
            TourSide::Right,
            rect(after, safe.y, (right(safe) - after).min(CARD.0), safe.h),
        ),
        (
            TourSide::Left,
            rect(spot.x - GAP - before, safe.y, before, safe.h),
        ),
    ];
    let fit = |r: &Rect| {
        let enough = r.w >= CARD_MIN.0.min(safe.w) && r.h >= CARD_MIN.1;
        enough.then(|| (r.w / CARD.0).min(1.0) * (r.h / CARD.1).min(1.0))
    };
    let mut best: Option<(f32, TourSide, Rect)> = None;
    for (side, room) in rooms {
        if let Some(fit) = fit(&room)
            && best.is_none_or(|b| fit > b.0)
        {
            best = Some((fit, side, room));
        }
    }
    if let Some((_, side, room)) = best {
        let spot = Some(spot);
        return TourPlacement { spot, side, room };
    }
    // Too large to stand beside: the card takes the side with more room, and the region the rest.
    let wide = CARD.0.min(safe.w / 2.0).max(CARD_MIN.0.min(safe.w));
    let side = if vw - right(spot) >= spot.x {
        let room = rect(right(safe) - wide, safe.y, wide, safe.h);
        spot.w = room.x - GAP - spot.x;
        (TourSide::Right, room)
    } else {
        let room = rect(safe.x, safe.y, wide, safe.h);
        let end = right(spot);
        spot.x = right(room) + GAP;
        spot.w = end - spot.x;
        (TourSide::Left, room)
    };
    if spot.w < SPOT_MIN {
        return middle;
    }
    TourPlacement {
        spot: Some(spot),
        side: side.0,
        room: side.1,
    }
}

/// The outline of `r` grown by `by`, clockwise.
fn outline(r: Rect, by: f32, radius: f32) -> Vec<(f32, f32)> {
    const ARC: usize = 6;
    let (l, t, r, b) = (r.x - by, r.y - by, right(r) + by, bottom(r) + by);
    if radius <= 0.0 {
        return vec![(l, t), (r, t), (r, b), (l, b)];
    }
    let c = (radius + by).clamp(0.0, ((r - l) / 2.0).min((b - t) / 2.0));
    let corners = [
        (l + c, t + c),
        (r - c, t + c),
        (r - c, b - c),
        (l + c, b - c),
    ];
    let arc = |(k, (x, y)): (usize, (f32, f32))| {
        (0..=ARC).map(move |i| {
            let turn = 2.0 + k as f32 + i as f32 / ARC as f32;
            let (sin, cos) = (turn * std::f32::consts::FRAC_PI_2).sin_cos();
            (x + c * cos, y + c * sin)
        })
    };
    corners.into_iter().enumerate().flat_map(arc).collect()
}

fn at(el: El, r: Rect) -> El {
    el.w(r.w)
        .h(r.h)
        .anchor_xy(Align::Start, Align::Start)
        .nudge(r.x, r.y)
}

/// The parts of the window around `spot`: above, below, and at its sides.
fn around(spot: Option<Rect>, (w, h): (f32, f32)) -> [(&'static str, Rect); 4] {
    let s = spot.unwrap_or(rect(0.0, h, w, 0.0));
    [
        ("top", rect(0.0, 0.0, w, s.y)),
        ("bottom", rect(0.0, bottom(s), w, h - bottom(s))),
        ("left", rect(0.0, s.y, s.x, s.h)),
        ("right", rect(right(s), s.y, w - right(s), s.h)),
    ]
}

/// A value that runs from `from` to `to` each time `restart` says so.
fn run(ui: &mut Ui, t: &Tokens, id: Id, restart: bool, (from, to): (f32, f32), over: f32) -> f32 {
    if restart {
        ui.tween_ease(id, from, 0.0, t.motion.ease);
    }
    ui.tween_ease(id, to, over, t.motion.ease)
}

/// Shows the tour while `state` is open. `action` may give a step a control of its own under its
/// text; it gets the number of the step.
///
/// Clicking what is dimmed, Escape, Skip and the last button all end the tour.
pub fn tour_overlay(
    ui: &mut Ui,
    t: &Tokens,
    state: &mut TourState,
    tour: &TourConfig,
    action: impl FnOnce(&mut Ui, usize) -> Option<El>,
) -> TourOutput {
    let gone = |closed| TourOutput { el: None, closed };
    if !state.open {
        return gone(false);
    }
    if tour.steps.is_empty() {
        state.close();
        return gone(true);
    }
    let base = Id::from(tour.id);
    state.step = state.step.min(tour.len() - 1);
    state.take_keys(ui, tour);
    let veil = base.join("veil");
    let veils = ["top", "bottom", "left", "right"].map(|side| veil.join(side));
    if !state.open || veils.into_iter().any(|id| ui.clicked(id)) {
        state.close();
        return gone(true);
    }
    let first = state.drawn.is_none();
    if first {
        // What opened the tour would take its keys.
        ui.blur();
    } else {
        // Resolve card button activations before snapshotting `now`, so clicks update on the same
        // frame without depending on `ui.request_frame()` (which `MotionPolicy::Off` suppresses).
        if activated(ui, base.join("close")) || activated(ui, base.join("skip")) {
            state.close();
            return gone(true);
        }
        if activated(ui, base.join("back")) {
            state.step = state.step.saturating_sub(1);
        } else if activated(ui, base.join("next")) {
            if !state.advance(tour) {
                return gone(true);
            }
        } else {
            for (i, tag) in STEP_TAGS.iter().take(tour.len()).enumerate() {
                if activated(ui, base.join("step").join(tag)) {
                    state.step = i;
                    break;
                }
            }
        }
    }
    let now = state.step;
    let entered = state.drawn != Some(now);
    state.drawn = Some(now);
    let step = &tour.steps[now];

    let size = ui.viewport().layout_size();
    let size = (size.w, size.h);
    let target = step.rect(ui);
    if entered || target.is_some() {
        state.waited = 0;
    }
    if target.is_none() && step.target.is_some() && state.waited < 2 {
        // On the very first frame of an editor nothing has a place yet.
        state.waited += 1;
        ui.request_frame();
    }
    let place = place(target.map(|r| grown(r, t.space.s, size)), size, t.space.l);

    let glide = 2.0 * t.motion.hover_s;
    let shown = run(ui, t, base.join("shown"), first, (0.0, 1.0), glide);
    let enter = run(ui, t, base.join("enter"), entered, (0.0, 1.0), glide);
    let lock = run(ui, t, base.join("lock"), entered, (1.0, 0.0), 2.0 * glide);
    // The bright window starts out as the whole one.
    let to = place.spot.unwrap_or(rect(0.0, 0.0, size.0, size.1));
    let edges = [
        ("x0", 0.0, to.x),
        ("y0", 0.0, to.y),
        ("x1", size.0, right(to)),
        ("y1", size.1, bottom(to)),
    ];
    let [x0, y0, x1, y1] = edges.map(|(tag, from, to)| {
        run(ui, t, base.join("spot").join(tag), first, (from, to), glide).round()
    });
    let spot = place.spot.map(|_| rect(x0, y0, x1 - x0, y1 - y0));

    let card = card(ui, t, now, tour, action);

    let mut layers = Vec::with_capacity(9);
    // The veils only blur: one that also dimmed would darken what the next one blurs.
    let blur = morf::Effect::Blur {
        radius: t.space.s * shown.max(0.1),
    };
    for (side, r) in around(spot, size) {
        if r.w > 0.0 && r.h > 0.0 {
            let strip = block(r.w, r.h).backdrop_effect(blur.clone());
            layers.push(at(strip.id(veil.join(side)), r));
        }
    }
    let corner = t.radius_for(RadiusRole::Control);
    layers.push(shade(t, spot, corner, VEIL * shown, size));
    if let Some(spot) = spot {
        if !step.interactive {
            layers.push(at(block(spot.w, spot.h).id(base.join("cover")), spot));
        }
        layers.push(frame(t, spot, corner, lock, size));
    }
    layers.extend(caret(ui, t, base, entered, &place, size).map(|el| el.opacity(enter)));
    let end = towards(&place);
    let card = card.max_h(place.room.h).opacity(enter);
    let dock = col([card]).justify(end).align(Align::Stretch);
    layers.push(at(dock, around_spot(&place)));
    TourOutput {
        el: Some(stack(layers).full()),
        closed: false,
    }
}

/// All but `spot`, darkened in one piece, so that no seam shows.
fn shade(t: &Tokens, spot: Option<Rect>, corner: f32, alpha: f32, size: (f32, f32)) -> El {
    let mut contours = vec![outline(rect(0.0, 0.0, size.0, size.1), 0.0, 0.0)];
    contours.extend(spot.map(|s| outline(s, 0.0, corner).into_iter().rev().collect()));
    let dark = Shape::Fill {
        contours,
        ink: Tone::Well.into(),
        alpha,
    };
    art(t, vec![dark], size, size, false).pass_through()
}

/// The frame of the lit region, with its glow. `lock` (1 to 0) closes a second one in on it.
fn frame(t: &Tokens, spot: Rect, corner: f32, lock: f32, size: (f32, f32)) -> El {
    let ring = |by: f32, width: f32, alpha: f32| Shape::Line {
        pts: outline(spot, by, corner),
        width,
        closed: true,
        ink: Tone::Accent.into(),
        alpha,
    };
    let mut rings: Vec<_> = GLOW.map(|(by, w, a)| ring(by, w, a * (1.0 + lock))).into();
    rings.push(ring(0.0, t.stroke.bold, 1.0));
    if lock > 0.0 {
        rings.push(ring(LOCK * lock, t.stroke.regular, lock));
    }
    art(t, rings, size, size, false).pass_through()
}

/// Which end of its room the card is at.
fn towards(place: &TourPlacement) -> Justify {
    match (place.side, place.spot) {
        (TourSide::Below, _) => Justify::Start,
        (TourSide::Above, _) => Justify::End,
        (TourSide::Center, _) | (_, None) => Justify::Center,
        (_, Some(spot)) => {
            let (up, down) = beside(spot, place.room);
            if up.min(down) >= CARD.1 / 2.0 {
                Justify::Center
            } else if up < down {
                Justify::Start
            } else {
                Justify::End
            }
        }
    }
}

/// How far the room beside `spot` reaches above and below the middle of it.
fn beside(spot: Rect, room: Rect) -> (f32, f32) {
    let y = spot.y + spot.h / 2.0;
    (y - room.y, bottom(room) - y)
}

/// The room of the card. Beside a region it is cut to be as far above the middle as below.
fn around_spot(place: &TourPlacement) -> Rect {
    let room = place.room;
    match (towards(place), place.side, place.spot) {
        (Justify::Center, TourSide::Left | TourSide::Right, Some(spot)) => {
            let (up, down) = beside(spot, room);
            let half = up.min(down);
            rect(room.x, room.y + up - half, room.w, 2.0 * half)
        }
        _ => room,
    }
}

/// The tip of the card, which points at the middle of the region.
fn caret(
    ui: &Ui,
    t: &Tokens,
    base: Id,
    entered: bool,
    place: &TourPlacement,
    size: (f32, f32),
) -> Option<El> {
    let (spot, room) = (place.spot?, place.room);
    // Use the laid-out card rect once settled on this step so short cards never detach their caret.
    let card = (!entered)
        .then(|| ui.rect(base.join("card")))
        .flatten()
        .filter(|r| {
            r.w > 0.0 && r.h > 0.0 && r.y >= room.y - 1.0 && bottom(*r) <= bottom(room) + 1.0
        })
        .unwrap_or_else(|| around_spot(place));
    // Clear of the corners of the card.
    let clear = CARET + t.radius_for(RadiusRole::Floating) + t.space.xs;
    let clamp_span = |v: f32, lo: f32, hi: f32| (lo <= hi).then(|| v.clamp(lo, hi));
    // Where it leaves the card, and the way to the region.
    let ((x, y), (dx, dy)) = match place.side {
        TourSide::Below => {
            let x = clamp_span(spot.x + spot.w / 2.0, room.x + clear, right(room) - clear)?;
            ((x, room.y), (0.0, -1.0))
        }
        TourSide::Above => {
            let x = clamp_span(spot.x + spot.w / 2.0, room.x + clear, right(room) - clear)?;
            ((x, bottom(room)), (0.0, 1.0))
        }
        TourSide::Right => {
            let y = clamp_span(spot.y + spot.h / 2.0, card.y + clear, bottom(card) - clear)?;
            ((room.x, y), (-1.0, 0.0))
        }
        TourSide::Left => {
            let y = clamp_span(spot.y + spot.h / 2.0, card.y + clear, bottom(card) - clear)?;
            ((right(room), y), (1.0, 0.0))
        }
        TourSide::Center => return None,
    };
    // `along` towards the region, `across` to its side.
    let p = |along: f32, across: f32| (x + along * dx + across * dy, y + along * dy + across * dx);
    let tip = Shape::Fill {
        contours: vec![vec![p(-1.0, -CARET), p(CARET, 0.0), p(-1.0, CARET)]],
        ink: Tone::Overlay.into(),
        alpha: 1.0,
    };
    let lead = Shape::Line {
        pts: vec![p(CARET, 0.0), p(GAP, 0.0)],
        width: t.stroke.bold,
        closed: false,
        ink: Tone::Accent.into(),
        alpha: 1.0,
    };
    Some(art(t, vec![lead, tip], size, size, false).pass_through())
}

/// Parsed inline rich-text span for guided tour copy (`step.summary`, `point.heading`,
/// `point.detail`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RichSpan<'a> {
    /// Plain prose text (may contain spaces; split on whitespace when wrapping alongside chips).
    Text(&'a str),
    /// Bracketed keycap or control chip (`[A]`, `[B]`, `[?]`, `[Right-click]`, `[Double-click]`).
    Keycap(&'a str),
    /// Backticked semantic term highlight (`` `Dyn` ``, `` `Hyb` ``, `` `Red` ``, `` `Rescue` ``).
    Term(&'a str),
}

/// Parses a single line of tour copy into inline [`RichSpan`] tokens.
///
/// Unclosed `[` or `` ` `` delimiters and empty `[]` / `` `` `` pairs fall back safely to
/// [`RichSpan::Text`] without panicking.
#[must_use]
pub fn parse_rich_line(line: &str) -> Vec<RichSpan<'_>> {
    let mut spans = Vec::new();
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut plain_start = 0;
    let mut i = 0;

    while i < len {
        match bytes[i] {
            b'[' => {
                // Empty `[]`: consume both literal brackets so neither can be re-parsed against a
                // subsequent `[Key]` chip.
                if bytes.get(i + 1) == Some(&b']') {
                    i += 2;
                    continue;
                }
                // Find the next `]` without crossing another `[` so an unclosed `[` earlier on
                // the line never swallows a valid `[A]` chip later on the same line.
                let mut close = None;
                let mut j = i + 1;
                while j < len {
                    match bytes[j] {
                        b']' => {
                            close = Some(j);
                            break;
                        }
                        b'[' => break,
                        _ => j += 1,
                    }
                }
                if let Some(end) = close {
                    if plain_start < i {
                        spans.push(RichSpan::Text(&line[plain_start..i]));
                    }
                    spans.push(RichSpan::Keycap(&line[i + 1..end]));
                    i = end + 1;
                    plain_start = i;
                } else {
                    i += 1;
                }
            }
            b'`' => {
                // Empty `` `` ``: consume both literal backticks so the second one is never
                // re-parsed as an opening delimiter for a subsequent `` `Term` ``.
                if bytes.get(i + 1) == Some(&b'`') {
                    i += 2;
                    continue;
                }
                if let Some(rel) = line[i + 1..].find('`') {
                    let end = i + 1 + rel;
                    if plain_start < i {
                        spans.push(RichSpan::Text(&line[plain_start..i]));
                    }
                    spans.push(RichSpan::Term(&line[i + 1..end]));
                    i = end + 1;
                    plain_start = i;
                } else {
                    i += 1;
                }
            }
            _ => {
                let step = line[i..].chars().next().map_or(1, char::len_utf8);
                i += step;
            }
        }
    }
    if plain_start < len {
        spans.push(RichSpan::Text(&line[plain_start..]));
    }
    spans
}

/// Splits multi-line tour copy on `'\n'` and parses each line with [`parse_rich_line`].
#[must_use]
pub fn parse_rich_lines(text: &str) -> Vec<Vec<RichSpan<'_>>> {
    text.split('\n').map(parse_rich_line).collect()
}

/// Groups a parsed line into whitespace-delimited inline clusters so punctuation adjacent to a
/// chip or badge (e.g. `` `Dyn`: ``, `[A],`, `` (`Ahead`) ``) stays glued with zero gap.
fn group_inline_clusters<'a>(spans: &[RichSpan<'a>]) -> Vec<Vec<RichSpan<'a>>> {
    let mut clusters: Vec<Vec<RichSpan<'a>>> = Vec::new();
    let mut current: Vec<RichSpan<'a>> = Vec::new();

    for &span in spans {
        match span {
            RichSpan::Keycap(_) | RichSpan::Term(_) => current.push(span),
            RichSpan::Text(txt) => {
                let starts_ws = txt.chars().next().is_some_and(char::is_whitespace);
                let ends_ws = txt.chars().next_back().is_some_and(char::is_whitespace);
                if starts_ws && !current.is_empty() {
                    clusters.push(std::mem::take(&mut current));
                }
                let words: Vec<&str> = txt.split_whitespace().collect();
                if words.is_empty() {
                    continue;
                }
                let mut idx = 0;
                if !starts_ws && !current.is_empty() {
                    current.push(RichSpan::Text(words[0]));
                    if words.len() > 1 || ends_ws {
                        clusters.push(std::mem::take(&mut current));
                    }
                    idx = 1;
                }
                for (offset, &word) in words[idx..].iter().enumerate() {
                    let is_last = idx + offset + 1 == words.len();
                    if is_last && !ends_ws {
                        current.push(RichSpan::Text(word));
                    } else {
                        clusters.push(vec![RichSpan::Text(word)]);
                    }
                }
            }
        }
    }
    if !current.is_empty() {
        clusters.push(current);
    }
    clusters
}

fn keycap_chip(t: &Tokens, label: &str) -> El {
    let is_single_char = label.chars().count() == 1;
    let (bg, border, ink) = if is_single_char {
        let accent = t.tone(Tone::Accent);
        (accent.with_alpha(0.16), accent.with_alpha(0.45), accent)
    } else {
        (
            t.tone(Tone::Raised),
            t.tone(Tone::Hairline),
            t.tone(Tone::Ink),
        )
    };
    let r = t.radius.control.min(t.space.xs);
    let text = if is_single_char {
        ink_text(t, label, Type::Caption, Face::Mono, ink).lines(1)
    } else {
        ink_text(t, label, Type::Caption, Face::Mono, ink)
            .wrap_text()
            .min_w(0.0)
    };
    let chip = row([text])
        .align(Align::Center)
        .pad((t.space.xs, t.space.hair))
        .fill(bg)
        .stroke(border, t.stroke.hairline)
        .radius(r);
    if is_single_char {
        chip.fixed()
    } else {
        chip.min_w(0.0)
    }
}

fn term_badge(t: &Tokens, term: &str) -> El {
    let is_single_char = term.chars().count() == 1;
    let (bg, ink) = match term {
        "Red" => (t.tone(Tone::Danger).with_alpha(0.16), t.tone(Tone::Danger)),
        "Green" => (
            t.tone(Tone::Success).with_alpha(0.16),
            t.tone(Tone::Success),
        ),
        "Amber" => (
            t.tone(Tone::Warning).with_alpha(0.16),
            t.tone(Tone::Warning),
        ),
        _ => (t.tone(Tone::Accent).with_alpha(0.14), t.tone(Tone::Ink)),
    };
    let r = t.radius.control.min(t.space.xs);
    let text = if is_single_char {
        ink_text(t, term, Type::Caption, Face::Body, ink).lines(1)
    } else {
        ink_text(t, term, Type::Caption, Face::Body, ink)
            .wrap_text()
            .min_w(0.0)
    };
    let badge = row([text])
        .align(Align::Center)
        .pad((t.space.xs, t.space.hair))
        .fill(bg)
        .radius(r);
    if is_single_char {
        badge.fixed()
    } else {
        badge.min_w(0.0)
    }
}

fn render_rich_line(t: &Tokens, line: &str, text_color: Color) -> El {
    let spans = parse_rich_line(line);
    let has_rich = spans
        .iter()
        .any(|s| matches!(s, RichSpan::Keycap(_) | RichSpan::Term(_)));
    if !has_rich {
        return ink_text(t, line, Type::Caption, Face::Body, text_color)
            .wrap_text()
            .min_w(0.0);
    }

    let clusters = group_inline_clusters(&spans);
    let word_gap = t.space.xxs + t.space.hair;
    let els: Vec<El> = clusters
        .into_iter()
        .map(|cluster| {
            if cluster.len() == 1 {
                match cluster[0] {
                    RichSpan::Text(w) => ink_text(t, w, Type::Caption, Face::Body, text_color)
                        .lines(1)
                        .min_w(0.0),
                    RichSpan::Keycap(k) => keycap_chip(t, k),
                    RichSpan::Term(m) => term_badge(t, m),
                }
            } else {
                let has_wrappable = cluster.iter().any(|s| match s {
                    RichSpan::Keycap(k) => k.chars().count() > 1,
                    RichSpan::Term(m) => m.chars().count() > 1,
                    RichSpan::Text(_) => false,
                });
                let parts: Vec<El> = cluster
                    .into_iter()
                    .map(|span| match span {
                        RichSpan::Text(w) => ink_text(t, w, Type::Caption, Face::Body, text_color)
                            .lines(1)
                            .fixed(),
                        RichSpan::Keycap(k) => keycap_chip(t, k),
                        RichSpan::Term(m) => term_badge(t, m),
                    })
                    .collect();
                let glued = row(parts).gap(0.0).align(Align::Center);
                if has_wrappable {
                    glued.min_w(0.0)
                } else {
                    glued.fixed()
                }
            }
        })
        .collect();

    row(els)
        .gap(word_gap)
        .line_gap(t.space.xxs)
        .align(Align::Center)
        .wrap()
        .min_w(0.0)
}

fn rich_text(t: &Tokens, text: &str, text_color: Color) -> El {
    if !text.contains('\n') {
        return render_rich_line(t, text, text_color);
    }
    let lines: Vec<El> = text
        .split('\n')
        .map(|line| render_rich_line(t, line, text_color))
        .collect();
    col(lines).gap(t.space.xs).align(Align::Stretch).min_w(0.0)
}

/// The coach card of the current step.
fn card(
    ui: &mut Ui,
    t: &Tokens,
    now: usize,
    tour: &TourConfig,
    action: impl FnOnce(&mut Ui, usize) -> Option<El>,
) -> El {
    let base = Id::from(tour.id);
    let step = &tour.steps[now];
    let (close, _) = close_btn(ui, t, base.join("close"));
    let count = format!("{} / {}", now + 1, tour.len());
    let header = container::strip_nowrap(
        t,
        [
            ink_text(t, step.title, Type::Body, Face::Body, t.tone(Tone::Ink))
                .lines(1)
                .min_w(0.0),
            ink_text(t, count, Type::Caption, Face::Mono, t.tone(Tone::Dim))
                .lines(1)
                .fixed(),
            spacer(),
            close.fixed(),
        ],
    );

    let summary_col = t.tone(Tone::Ink).mix(t.tone(Tone::Dim), 0.3);
    let mut body = vec![rich_text(t, step.summary, summary_col)];
    if !step.points.is_empty() {
        let mut rows = Vec::with_capacity(step.points.len() * 2);
        let divider_col = t.tone(Tone::Hairline).with_alpha(0.5);
        for (idx, p) in step.points.iter().enumerate() {
            if idx > 0 {
                rows.push(block(Len::Fill, t.stroke.hairline).fill(divider_col));
            }
            // A 2-column grid row: wrapped detail lines are measured at the exact column width.
            rows.push(
                grid(
                    2,
                    [
                        rich_text(t, p.heading, t.tone(Tone::Accent)),
                        rich_text(t, p.detail, t.tone(Tone::Dim)),
                    ],
                )
                .grid_tracks([GridTrack::Px(HEADING), GridTrack::Fr(1.0)])
                .gap(t.space.s)
                .align(Align::Start),
            );
        }
        body.push(col(rows).gap(t.space.xs).align(Align::Stretch));
    }
    body.extend(action(ui, now).map(|el| row([el, spacer()])));
    let body = container::group(t, body)
        .min_h(0.0)
        .scroll_y()
        .scroll_key(now)
        .id(base.join("body"));

    let footer = footer(ui, t, now, tour);
    let parts = [header.fixed(), body, footer.fixed()];
    let inside = col(parts).gap(t.space.l).align(Align::Stretch);
    let inside = inside.pad(t.space.xs).min_h(0.0);
    container::popover(t, [inside])
        .min_h(0.0)
        .a11y(A11y::new(step.title, "dialog"))
        .id(base.join("card"))
}

/// The steps, and the ways on, back and out.
fn footer(ui: &mut Ui, t: &Tokens, now: usize, tour: &TourConfig) -> El {
    let base = Id::from(tour.id);
    let last = now + 1 == tour.len();
    let mut steps = Vec::with_capacity(tour.len());
    for (i, (step, tag)) in tour.steps.iter().zip(STEP_TAGS).enumerate() {
        let id = base.join("step").join(tag);
        let dot = t.size.dot;
        let (wide, tone) = if i == now {
            (2.0 * dot, Tone::Accent)
        } else {
            (dot, Tone::Dim)
        };
        let mark = block(wide, dot).pill().fill(t.tone(tone));
        let b = button(ui, t, id, format!("Step {}: {}", i + 1, step.title));
        let b = b.variant(Variant::Ghost).tone(Tone::Ink);
        let b = b.content(mark).inline();
        let el = b.el().min_h(t.size.control).pad((t.space.xs, 0.0));
        steps.push(el.tip(step.title));
    }

    let mut ways = Vec::with_capacity(3);
    if !last {
        let skip = button(ui, t, base.join("skip"), "Skip the tour").label("Skip");
        let skip = skip.variant(Variant::Ghost).tone(Tone::Ink);
        ways.push(skip.el());
    }
    if now > 0 {
        let back = button(ui, t, base.join("back"), "Previous step").label("Back");
        let back = back.variant(Variant::Soft).tone(Tone::Ink);
        ways.push(back.el());
    }
    let name = if last { "Done" } else { "Next" };
    let next = button(ui, t, base.join("next"), name).label(name);
    let next = next.variant(Variant::Solid).tone(Tone::Accent);
    ways.push(next.el());
    let steps = row(steps).align(Align::Center);
    let ways = container::cells(t, ways);
    container::strip_nowrap(t, [steps, spacer(), ways])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mark_seen_consumes_seen_file_once_and_persists_synchronously_in_unit_tests() {
        let dir = std::env::temp_dir().join(format!("morf-tour-mark-seen-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let marker = dir.join("seen.txt");

        let mut state = TourState::with_first_run(Some(marker.clone()), None);
        assert!(state.seen_file.is_some());
        state.close();
        assert!(
            state.seen_file.is_none(),
            "mark_seen must consume seen_file so subsequent closes do not repeat disk I/O"
        );
        let content = std::fs::read_to_string(&marker).expect("marker written on first close");
        assert!(content.contains("seen = true"));

        // Removing the file and calling close() again must NOT rewrite it.
        std::fs::remove_file(&marker).expect("remove marker");
        state.close();
        assert!(
            !marker.exists(),
            "second close must not perform redundant disk write"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    const SAMPLE_STEPS: &[TourStep] = &[
        TourStep::new("Overview", "Main workspace overview.").target("workspace"),
        TourStep::new("Controls", "Adjust primary controls.").target("controls"),
    ];
    const SAMPLE_TOUR: TourConfig = TourConfig::new("guide", SAMPLE_STEPS);

    fn temp_onboarding_path(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("morf-onboarding-test-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("prefs.txt")
    }

    #[test]
    fn onboarding_headless_never_auto_opens_and_claims_expected_keys() {
        let mut g = Onboarding::headless(SAMPLE_TOUR);
        assert!(!g.is_open());
        assert!(!g.maybe_auto_open(false));
        assert!(!g.is_open());
        for key in [Key::Escape, Key::Left, Key::Right, Key::Enter, Key::Space] {
            assert!(!g.claims_key(key));
        }

        g.open();
        assert!(g.is_open());
        assert_eq!(g.step(), 0);
        assert!(g.lights("workspace"));
        assert!(!g.lights("controls"));
        for key in [Key::Escape, Key::Left, Key::Right, Key::Enter, Key::Space] {
            assert!(g.claims_key(key));
        }
        assert!(!g.claims_key(Key::Delete));

        g.close();
        assert!(!g.is_open());
    }

    #[test]
    fn onboarding_waits_for_shell_modal_persists_seen_and_preserves_other_prefs() {
        let path = temp_onboarding_path("roundtrip");
        // Seed an unrelated pref to prove Onboarding merges per key instead of clobbering.
        let mut seed = PrefsFile::at(&path).expect("create seed prefs");
        seed.set("ui_scale", 125_i64);
        seed.save().expect("save seed prefs");

        let mut first = Onboarding::at(SAMPLE_TOUR, &path);
        assert!(
            !first.maybe_auto_open(true),
            "must wait while shell modal covers editor"
        );
        assert!(!first.is_open());
        assert!(
            first.maybe_auto_open(false),
            "must auto-open once shell modal clears"
        );
        assert!(first.is_open());
        first.close();
        assert!(!first.is_open());

        let persisted = std::fs::read_to_string(&path).expect("prefs file written");
        assert!(
            persisted.contains("onboarding_seen = 1"),
            "expected numeric compatibility format, got: {persisted:?}"
        );
        assert!(
            persisted.contains("ui_scale = 125"),
            "unrelated prefs must stay intact, got: {persisted:?}"
        );

        let mut second = Onboarding::at(SAMPLE_TOUR, &path);
        assert!(
            !second.maybe_auto_open(false),
            "persisted seen flag suppresses second launch"
        );
        assert!(!second.is_open());

        // Closing again after seen is persisted performs zero disk writes.
        std::fs::remove_file(&path).expect("remove prefs file");
        second.open();
        second.close();
        assert!(
            !path.exists(),
            "closing an already-seen tour must skip redundant disk writes"
        );

        if let Some(dir) = path.parent() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn onboarding_custom_key_and_env_override_resolution() {
        let path = temp_onboarding_path("custom_key");
        let mut first = Onboarding::at_with_key(SAMPLE_TOUR, &path, "seen", None);
        assert!(first.maybe_auto_open(false));
        first.close();

        let disk = std::fs::read_to_string(&path).expect("read custom key prefs");
        assert!(disk.contains("seen = 1"), "got: {disk:?}");

        let mut second = Onboarding::at_with_key(SAMPLE_TOUR, &path, "seen", None);
        assert!(!second.maybe_auto_open(false));

        // Pure env/contract-child precedence checks (race-free under parallel tests).
        assert!(resolve_auto_open(false, None, false));
        assert!(!resolve_auto_open(true, None, false));
        assert!(resolve_auto_open(true, Some("force"), false));
        assert!(resolve_auto_open(true, Some("1"), false));
        assert!(!resolve_auto_open(false, Some("0"), false));
        assert!(!resolve_auto_open(false, Some("off"), false));
        assert!(!resolve_auto_open(false, Some("force"), true));
        assert!(resolve_auto_open(false, Some("invalid"), false));

        if let Some(dir) = path.parent() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn onboarding_guide_keys_toggles_and_respects_guards() {
        use morf::prelude::{Input, KeyPress, col};
        use morf_kit::testing::Bench;

        let mut g = Onboarding::headless(SAMPLE_TOUR);
        let mut bench = Bench::new((400.0, 300.0));
        let question = || Input {
            keys: vec![KeyPress {
                key: Key::Char('?'),
                mods: Mods::default(),
            }],
            ..Input::default()
        };

        // Shell covering suppresses `?`.
        let mut ev = GuideKeyEvent::None;
        bench.frame(question(), &mut |ui| {
            ev = g.guide_keys(ui, true, false, false);
            col([])
        });
        assert_eq!(ev, GuideKeyEvent::None);
        assert!(!g.is_open());

        // Busy menu blocks opening on `?`.
        bench.frame(question(), &mut |ui| {
            ev = g.guide_keys(ui, false, true, true);
            col([])
        });
        assert_eq!(ev, GuideKeyEvent::None);
        assert!(!g.is_open());

        // Clear state opens on `?`, then second `?` closes.
        bench.frame(question(), &mut |ui| {
            ev = g.guide_keys(ui, false, false, false);
            col([])
        });
        assert_eq!(ev, GuideKeyEvent::Opened);
        assert!(ev.toggled());
        assert!(g.is_open());

        bench.frame(question(), &mut |ui| {
            ev = g.guide_keys(ui, false, false, false);
            col([])
        });
        assert_eq!(ev, GuideKeyEvent::Closed);
        assert!(ev.toggled());
        assert!(!g.is_open());

        // Holding keys when another popover is active returns Held without toggling.
        g.open();
        bench.frame(Input::default(), &mut |ui| {
            ev = g.guide_keys(ui, false, false, true);
            col([])
        });
        assert_eq!(ev, GuideKeyEvent::Held);
        assert!(!ev.toggled());
        assert!(g.is_open());
    }
}

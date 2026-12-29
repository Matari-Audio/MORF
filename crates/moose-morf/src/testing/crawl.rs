#![forbid(unsafe_code)]
//! Automatic headless UI crawler (`Walk -> Tree -> Distil`) and sandboxed `ui_contract!` runner.
//!
//! Drives [`crate::PluginEditor`] through [`morf::host::Driver`] with zero rasterization,
//! discovering pointer-reachable controls strictly via [`morf::Ui::hit_targets`], verifying six
//! automatic invariants, and shrinking any failure down to a minimal reproducing step sequence.

use std::borrow::Cow;
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::{self, Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use moose_core::editor::{ClosureBridge, Editor, PluginContext};
use moose_core::events::TransportInfo;
use moose_params::Params as MooseParams;
use morf::host::Driver;
use morf::{
    Button, Buttons, DEFAULT_DOUBLE_CLICK_MAX_SECS, HitTarget, Id, Input, Key, KeyPress, Mods,
    PointerInput, Rect, Vec2,
};

use crate::PluginEditor;
use crate::plugin::DynView;

const FRAME_DT: f64 = 1.0 / 60.0;
const SETTLE_DT: f64 = 3.0 / 60.0;
const GESTURE_GAP_SECS: f64 = DEFAULT_DOUBLE_CLICK_MAX_SECS + 0.05;
const MAX_SETTLE_FRAMES: usize = 30;
const MAX_DISTIL_REPLAYS: usize = 64;
const DEFAULT_MAX_DEPTH: usize = 3;
const DEFAULT_MAX_REPEATED_ROWS: usize = 6;
const DEFAULT_CHILD_TIMEOUT: Duration = Duration::from_secs(240);

const CHILD_ENV: &str = "MOOSE_MORF_UI_CONTRACT_CHILD";
const SANDBOX_ROOT_ENV: &str = "MOOSE_MORF_UI_CONTRACT_SANDBOX";
const SANDBOX_DIR_PREFIX: &str = "moose-morf-ui-contract-";
const SANDBOX_TMP_SUBDIR: &str = "tmp";
const DIAGNOSTICS_DISABLE_ENV: &str = "MOOSE_DIAGNOSTICS_UPLOAD_DISABLE";
const CHILD_OK_SENTINEL: &str = "MOOSE_MORF_UI_CONTRACT_CHILD_OK";
const STRIPPED_SANDBOX_ENV_VARS: &[&str] = &[
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "DBUS_SESSION_BUS_ADDRESS",
    "XDG_MUSIC_DIR",
    "XDG_DOCUMENTS_DIR",
    "XDG_DESKTOP_DIR",
    "XDG_DOWNLOAD_DIR",
    "XDG_PICTURES_DIR",
    "XDG_VIDEOS_DIR",
    "XDG_PUBLICSHARE_DIR",
    "XDG_TEMPLATES_DIR",
];

/// One synthetic user action executed by the UI crawler.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Act {
    Click(Button, Mods),
    Double,
    Drag(Vec2),
    Wheel(Vec2),
    Type(&'static str),
    Key(Key),
    Resize(u32, u32, f64),
    Cancel,
}

impl fmt::Display for Act {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Click(btn, mods) if mods == Mods::default() => write!(f, "Click({btn:?})"),
            Self::Click(btn, mods) => write!(f, "Click({btn:?}, {mods:?})"),
            Self::Double => f.write_str("Double"),
            Self::Drag(v) => write!(f, "Drag({}, {})", v.x, v.y),
            Self::Wheel(v) => write!(f, "Wheel({}, {})", v.x, v.y),
            Self::Type(s) => write!(f, "Type({s:?})"),
            Self::Key(k) => write!(f, "Key({k:?})"),
            Self::Resize(w, h, scale) => write!(f, "Resize({w}, {h}, {scale})"),
            Self::Cancel => f.write_str("Cancel"),
        }
    }
}

/// One targeted or viewport-level step in a crawl trace.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Step {
    pub on: Option<Id>,
    pub act: Act,
}

impl Step {
    const fn on(id: Id, act: Act) -> Self {
        Self { on: Some(id), act }
    }
    const fn global(act: Act) -> Self {
        Self { on: None, act }
    }
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.on {
            Some(id) => write!(f, "{} on {:?}", self.act, id.as_str()),
            None => write!(f, "{}", self.act),
        }
    }
}

/// Tuning parameters for [`crawl_editor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CrawlConfig {
    /// Maximum recursion depth when a gesture reveals newly visible target IDs.
    pub max_depth: usize,
    /// Maximum number of controls sampled per digit-normalized list-row bucket.
    pub max_repeated_rows: usize,
    /// Maximum replay attempts spent shrinking a failure with `Distil`.
    pub max_distil_replays: usize,
    /// Print and flush each step before executing so hangs or aborts leave a live trace.
    pub trace_steps: bool,
}

impl Default for CrawlConfig {
    fn default() -> Self {
        Self {
            max_depth: DEFAULT_MAX_DEPTH,
            max_repeated_rows: DEFAULT_MAX_REPEATED_ROWS,
            max_distil_replays: MAX_DISTIL_REPLAYS,
            trace_steps: true,
        }
    }
}

/// Summary returned when [`crawl_editor`] passes all six invariants.
#[derive(Debug, Clone, PartialEq)]
pub struct CrawlReport {
    pub discovered_targets: usize,
    pub steps_executed: usize,
    pub skipped_repeated: usize,
    pub unreachable_targets: usize,
    pub trace: Vec<Step>,
}

/// Failure category preserved by `Distil` while shrinking a failing trace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FailureKind {
    Panic(String),
    NonFiniteGeometry { target: Id },
    StuckCapture { target: Id },
    UnbalancedEdit { param_id: u32 },
    InvalidParamWrite { param_id: u32 },
    NonFiniteParam { param_id: u32 },
}

/// Shrunk counterexample produced when any UI contract invariant fails.
#[derive(Debug, Clone, PartialEq)]
pub struct CrawlFailure {
    pub kind: FailureKind,
    pub detail: String,
    pub minimal_steps: Vec<Step>,
    pub total_steps: usize,
    pub distil_replays: usize,
}

impl fmt::Display for CrawlFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "ui_contract failed: {}", self.detail)?;
        writeln!(
            f,
            "minimal repro ({} of {} steps):",
            self.minimal_steps.len(),
            self.total_steps
        )?;
        if self.minimal_steps.is_empty() {
            writeln!(f, "  (initial frame)")?;
        } else {
            for step in &self.minimal_steps {
                writeln!(f, "  {step}")?;
            }
        }
        Ok(())
    }
}

impl std::error::Error for CrawlFailure {}

#[derive(Debug, Clone)]
struct RawFailure {
    kind: FailureKind,
    detail: String,
}

impl RawFailure {
    fn new(kind: FailureKind, detail: String) -> Self {
        Self { kind, detail }
    }
}

#[derive(Default)]
struct ParamRecord {
    counts: BTreeMap<u32, (u32, u32)>,
    invalid_write: Option<(u32, f64)>,
    underflow_end: Option<(u32, u32, u32)>,
}

impl ParamRecord {
    fn check(&self) -> Result<(), RawFailure> {
        if let Some((param_id, value)) = self.invalid_write {
            return Err(RawFailure::new(
                FailureKind::InvalidParamWrite { param_id },
                format!("invalid param write, param {param_id} ({value})"),
            ));
        }
        if let Some((param_id, b, e)) = self.underflow_end {
            return Err(RawFailure::new(
                FailureKind::UnbalancedEdit { param_id },
                format!("unbalanced edit, param {param_id} (begin {b}, end {e})"),
            ));
        }
        for (&param_id, &(b, e)) in &self.counts {
            if b != e {
                return Err(RawFailure::new(
                    FailureKind::UnbalancedEdit { param_id },
                    format!("unbalanced edit, param {param_id} (begin {b}, end {e})"),
                ));
            }
        }
        Ok(())
    }
}

fn recording_context(
    params: Arc<dyn MooseParams>,
) -> (PluginContext<dyn MooseParams>, Arc<Mutex<ParamRecord>>) {
    let rec = Arc::new(Mutex::new(ParamRecord::default()));
    let (r_begin, r_set, r_end) = (Arc::clone(&rec), Arc::clone(&rec), Arc::clone(&rec));
    let (p_set, p_get, p_plain, p_fmt) = (
        Arc::clone(&params),
        Arc::clone(&params),
        Arc::clone(&params),
        Arc::clone(&params),
    );
    let transport = TransportInfo::for_screenshot();
    let ctx = PluginContext::from_closures(
        ClosureBridge {
            begin_edit: Box::new(move |id| {
                let mut r = r_begin.lock().expect("param record poisoned");
                let e = r.counts.entry(id).or_default();
                e.0 = e.0.saturating_add(1);
            }),
            set_param: Box::new(move |id, value| {
                if !value.is_finite() || !(0.0..=1.0).contains(&value) {
                    r_set
                        .lock()
                        .expect("param record poisoned")
                        .invalid_write
                        .get_or_insert((id, value));
                }
                p_set.set_normalized(id, value);
            }),
            end_edit: Box::new(move |id| {
                let mut r = r_end.lock().expect("param record poisoned");
                let (b, e) = {
                    let entry = r.counts.entry(id).or_default();
                    entry.1 = entry.1.saturating_add(1);
                    *entry
                };
                if e > b && r.underflow_end.is_none() {
                    r.underflow_end = Some((id, b, e));
                }
            }),
            request_resize: Box::new(|_, _| false),
            get_param: Box::new(move |id| p_get.get_normalized(id).unwrap_or(0.5)),
            get_param_plain: Box::new(move |id| p_plain.get_plain(id).unwrap_or(0.0)),
            format_param: Box::new(move |id| {
                let plain = p_fmt.get_plain(id).unwrap_or(0.0);
                p_fmt
                    .format_value(id, plain)
                    .unwrap_or_else(|| format!("{plain:.2}"))
            }),
            get_meter: Box::new(|_| 0.0),
            get_state: Box::new(Vec::new),
            set_state: Box::new(|_| {}),
            transport: Box::new(move || Some(transport)),
        },
        params,
    );
    (ctx, rec)
}

struct Session {
    driver: Driver<DynView>,
    /// The current frame's targets, found on first use. [`Session::execute`] clears it before it
    /// drives the editor, the only place frames run after [`Session::open`].
    targets: OnceCell<Vec<HitTarget>>,
    // Field declaration order is load-bearing: Rust drops struct fields in declaration order, so
    // `driver` (and its `DynView`) must drop before `_editor`. Keeping `_editor` alive here
    // ensures `PluginEditor::drop -> close -> on_close` fires at real session teardown after the
    // view drops rather than prematurely at the end of `Session::open`.
    _editor: PluginEditor,
    params: Arc<dyn MooseParams>,
    param_ids: Vec<u32>,
    record: Arc<Mutex<ParamRecord>>,
    default_size: (u32, u32),
    min_size: (u32, u32),
}

impl Session {
    fn open<P: MooseParams + 'static>(
        build: &mut impl FnMut() -> (PluginEditor, Arc<P>),
    ) -> Result<Self, RawFailure> {
        run_guarded(|| {
            let (mut editor, params) = build();
            let dyn_params: Arc<dyn MooseParams> = params;
            let param_ids = dyn_params.param_infos().into_iter().map(|i| i.id).collect();
            let (default_size, min_size) = (Editor::size(&editor), Editor::min_size(&editor));
            let (ctx, record) = recording_context(Arc::clone(&dyn_params));
            let mut driver = editor.headless_driver(ctx);
            settle(&mut driver);
            let s = Self {
                driver,
                targets: OnceCell::new(),
                _editor: editor,
                params: dyn_params,
                param_ids,
                record,
                default_size,
                min_size,
            };
            s.check_invariants()?;
            Ok(s)
        })
    }

    fn hit_targets(&self) -> &[HitTarget] {
        self.targets.get_or_init(|| self.driver.ui().hit_targets())
    }

    fn check_invariants(&self) -> Result<(), RawFailure> {
        if let Some(target) = self.driver.ui().active_id() {
            return Err(RawFailure::new(
                FailureKind::StuckCapture { target },
                format!("stuck pointer capture on {:?}", target.as_str()),
            ));
        }
        for t in self.hit_targets() {
            check_hit_target_geometry(t)?;
        }
        for node in self.driver.ui().access_nodes() {
            if !rect_finite(node.rect) {
                return Err(RawFailure::new(
                    FailureKind::NonFiniteGeometry { target: node.id },
                    format!(
                        "non-finite control geometry {:?} (rect={:?})",
                        node.id.as_str(),
                        node.rect
                    ),
                ));
            }
        }
        self.record.lock().expect("param record poisoned").check()?;
        for &param_id in &self.param_ids {
            if let Some(v) = self.params.get_normalized(param_id)
                && !v.is_finite()
            {
                return Err(RawFailure::new(
                    FailureKind::NonFiniteParam { param_id },
                    format!("non-finite normalized param {param_id} ({v})"),
                ));
            }
            if let Some(v) = self.params.get_plain(param_id)
                && !v.is_finite()
            {
                return Err(RawFailure::new(
                    FailureKind::NonFiniteParam { param_id },
                    format!("non-finite plain param {param_id} ({v})"),
                ));
            }
        }
        Ok(())
    }

    fn execute(&mut self, step: Step, trace: bool) -> Result<bool, RawFailure> {
        if trace {
            let display_step = normalize_step(step);
            let _ = writeln!(io::stdout(), "  ui_contract step: {display_step}");
            let _ = io::stdout().flush();
        }
        let z = self.driver.zoom() as f32;
        let pos = match step.on {
            Some(id) => {
                let Some(t) = find_hit_target(self.hit_targets(), id) else {
                    return Ok(false);
                };
                Some(Vec2::new(t.at.x * z, t.at.y * z))
            }
            None => None,
        };

        self.targets.take();
        run_guarded(|| {
            match step.act {
                Act::Click(btn, mods) => {
                    let p = pos.expect("Click requires a target");
                    advance_gesture_gap(&mut self.driver);
                    push_step(&mut self.driver, hover_input(p, mods));
                    push_step(&mut self.driver, press_input(p, btn, mods));
                    push_step(&mut self.driver, release_input(p, btn, mods));
                }
                Act::Double => {
                    let p = pos.expect("Double requires a target");
                    let m = Mods::default();
                    advance_gesture_gap(&mut self.driver);
                    push_step(&mut self.driver, hover_input(p, m));
                    for _ in 0..2 {
                        push_step(&mut self.driver, press_input(p, Button::Primary, m));
                        push_step(&mut self.driver, release_input(p, Button::Primary, m));
                    }
                }
                Act::Drag(delta) => {
                    let p = pos.expect("Drag requires a target");
                    let d = Vec2::new(delta.x * z, delta.y * z);
                    let m = Mods::default();
                    advance_gesture_gap(&mut self.driver);
                    push_step(&mut self.driver, hover_input(p, m));
                    push_step(&mut self.driver, press_input(p, Button::Primary, m));
                    for i in 1..=4 {
                        let f = i as f32 / 4.0;
                        let cur = Vec2::new(p.x + d.x * f, p.y + d.y * f);
                        let mut inp = hover_input(cur, m);
                        inp.pointer.down = Buttons::PRIMARY;
                        push_step(&mut self.driver, inp);
                    }
                    let end = Vec2::new(p.x + d.x, p.y + d.y);
                    push_step(&mut self.driver, release_input(end, Button::Primary, m));
                }
                Act::Wheel(wheel) => {
                    let p = pos.expect("Wheel requires a target");
                    let mut inp = hover_input(p, Mods::default());
                    inp.wheel = wheel;
                    push_step(&mut self.driver, inp);
                }
                Act::Type(text) => {
                    let inp = Input {
                        text: text.to_owned(),
                        ..Input::default()
                    };
                    push_step(&mut self.driver, inp);
                }
                Act::Key(key) => {
                    let kp = KeyPress {
                        key,
                        mods: Mods::default(),
                    };
                    push_step(
                        &mut self.driver,
                        Input {
                            keys: vec![kp],
                            ..Input::default()
                        },
                    );
                    push_step(
                        &mut self.driver,
                        Input {
                            keys_up: vec![key],
                            ..Input::default()
                        },
                    );
                }
                Act::Resize(w, h, scale) => {
                    self.driver.resize(w as f32, h as f32, scale);
                    self.driver.mark_dirty();
                }
                Act::Cancel => {
                    let p = pos.expect("Cancel requires a target");
                    let m = Mods::default();
                    advance_gesture_gap(&mut self.driver);
                    push_step(&mut self.driver, hover_input(p, m));
                    push_step(&mut self.driver, press_input(p, Button::Primary, m));
                    self.driver.cancel();
                }
            }
            settle(&mut self.driver);
            self.check_invariants()?;
            Ok(true)
        })
    }
}

/// Crawls a plugin editor headlessly, enforcing all six UI contract invariants and shrinking any
/// failure with `Distil`.
///
/// # Errors
/// Returns a shrunk [`CrawlFailure`] if any invariant fails on the root view, any discovered
/// surface, or at minimum/default/`2.0x` DPI viewports.
pub fn crawl_editor<P, F>(build: F, config: CrawlConfig) -> Result<CrawlReport, CrawlFailure>
where
    P: MooseParams + 'static,
    F: FnMut() -> (PluginEditor, Arc<P>),
{
    crawl_editor_in_sandbox(build, config, env_sandbox_root())
}

fn crawl_editor_in_sandbox<P, F>(
    mut build: F,
    config: CrawlConfig,
    sandbox: Option<PathBuf>,
) -> Result<CrawlReport, CrawlFailure>
where
    P: MooseParams + 'static,
    F: FnMut() -> (PluginEditor, Arc<P>),
{
    let sandbox = sandbox.and_then(|p| validate_sandbox_root(&p));
    let mut crawler = Crawler {
        build: &mut build,
        config,
        sandbox,
        session: None,
        known_ids: BTreeSet::new(),
        bucket_counts: BTreeMap::new(),
        total_steps: 0,
        skipped_repeated: 0,
        unreachable_targets: 0,
        full_trace: Vec::new(),
        session_trace: Vec::new(),
    };

    if let Err(raw) = crawler.open_fresh_session() {
        return Err(crawler.finish_failure(raw));
    }
    let path = Vec::new();
    if let Err(raw) = crawler.probe_viewports(&path, &[]) {
        return Err(crawler.finish_failure(raw));
    }
    let root_targets = crawler.session().hit_targets().to_vec();
    crawler
        .known_ids
        .extend(root_targets.iter().map(|t| normalize_id(t.id)));
    if let Err(raw) = crawler.walk_surface(&path, root_targets, 0) {
        return Err(crawler.finish_failure(raw));
    }
    if let Err(raw) = crawler.drop_session_and_wipe() {
        return Err(crawler.finish_failure(raw));
    }

    Ok(CrawlReport {
        discovered_targets: crawler.known_ids.len(),
        steps_executed: crawler.total_steps,
        skipped_repeated: crawler.skipped_repeated,
        unreachable_targets: crawler.unreachable_targets,
        trace: crawler.full_trace,
    })
}

struct Crawler<'a, F> {
    build: &'a mut F,
    config: CrawlConfig,
    sandbox: Option<PathBuf>,
    session: Option<Session>,
    known_ids: BTreeSet<Id>,
    bucket_counts: BTreeMap<String, usize>,
    total_steps: usize,
    skipped_repeated: usize,
    unreachable_targets: usize,
    full_trace: Vec<Step>,
    session_trace: Vec<Step>,
}

impl<P, F> Crawler<'_, F>
where
    P: MooseParams + 'static,
    F: FnMut() -> (PluginEditor, Arc<P>),
{
    fn session(&self) -> &Session {
        self.session.as_ref().expect("crawler session open")
    }

    fn session_mut(&mut self) -> &mut Session {
        self.session.as_mut().expect("crawler session open")
    }

    fn drop_session_and_wipe(&mut self) -> Result<(), RawFailure> {
        // Drop the live editor/session inside `run_guarded` before wiping so teardown hooks
        // (`View::drop` and `PluginEditor::on_close`) finish first and any panic is captured
        // instead of escaping as an uncaught unwind. Always wipe afterward so a panicking
        // teardown never leaves stale sandbox files behind.
        let res = match self.session.take() {
            Some(session) => run_guarded(|| {
                drop(session);
                Ok(())
            }),
            None => Ok(()),
        };
        if let Some(ref dir) = self.sandbox {
            wipe_sandbox(dir);
        }
        res
    }

    fn open_fresh_session(&mut self) -> Result<(), RawFailure> {
        self.drop_session_and_wipe()?;
        self.session = Some(Session::open(self.build)?);
        Ok(())
    }

    fn run_step(&mut self, step: Step) -> Result<bool, RawFailure> {
        self.total_steps += 1;
        self.full_trace.push(normalize_step(step));
        self.session_trace.push(step);
        let trace = self.config.trace_steps;
        self.session_mut().execute(step, trace)
    }

    fn pick_probe_target(&self, surface_ids: &[Id]) -> Option<Id> {
        let live = self.session().hit_targets();
        surface_ids
            .iter()
            .copied()
            .find_map(|id| find_hit_target(live, id).map(|t| t.id))
            .or_else(|| live.first().map(|t| t.id))
    }

    fn probe_viewports(&mut self, path: &[Step], surface_ids: &[Id]) -> Result<(), RawFailure> {
        let ((min_w, min_h), (def_w, def_h)) = {
            let s = self.session();
            (s.min_size, s.default_size)
        };

        let _ = self.run_step(Step::global(Act::Resize(min_w, min_h, 1.0)))?;
        if let Some(id) = self.pick_probe_target(surface_ids) {
            let _ = self.run_step(Step::on(id, Act::Click(Button::Primary, Mods::default())))?;
        }

        // Rebuild clean surface before 2.0x DPI so min-size click/resize cannot contaminate it.
        self.rebuild_and_replay(path)?;

        let _ = self.run_step(Step::global(Act::Resize(def_w, def_h, 2.0)))?;
        if let Some(id) = self.pick_probe_target(surface_ids) {
            let _ = self.run_step(Step::on(id, Act::Click(Button::Primary, Mods::default())))?;
        }

        // Restore clean default size & 1.0x scale before walking the surface.
        self.rebuild_and_replay(path)?;
        Ok(())
    }

    fn rebuild_and_replay(&mut self, path: &[Step]) -> Result<(), RawFailure> {
        self.open_fresh_session()?;
        self.session_trace.clear();
        for &step in path {
            self.session_trace.push(step);
            let _ = self.session_mut().execute(step, false)?;
        }
        Ok(())
    }

    fn ensure_target(&mut self, path: &[Step], id: Id) -> Result<Option<HitTarget>, RawFailure> {
        if let Some(t) = find_hit_target(self.session().hit_targets(), id) {
            return Ok(Some(t));
        }
        self.rebuild_and_replay(path)?;
        if let Some(t) = find_hit_target(self.session().hit_targets(), id) {
            return Ok(Some(t));
        }
        self.unreachable_targets += 1;
        Ok(None)
    }

    fn is_target_focused(&self, id: Id) -> bool {
        let ui = self.session().driver.ui();
        if ui.focused(id) {
            return true;
        }
        find_hit_target(self.session().hit_targets(), id).is_some_and(|t| ui.focused(t.id))
    }

    fn step_and_discover(
        &mut self,
        path: &[Step],
        step: Step,
        depth: usize,
    ) -> Result<(), RawFailure> {
        let _ = self.run_step(step)?;
        if depth >= self.config.max_depth {
            return Ok(());
        }
        // Only peek before probing viewports; commit newly discovered controls to `known_ids` and
        // the walk queue after `probe_viewports` finishes its clean replay so transient dirty-state
        // targets never pollute `known_ids` with unreachable controls.
        let candidate_ids: Vec<Id> = self
            .session()
            .hit_targets()
            .iter()
            .filter(|t| !self.known_ids.contains(&normalize_id(t.id)))
            .map(|t| t.id)
            .collect();
        if candidate_ids.is_empty() {
            return Ok(());
        }
        let mut child_path = path.to_vec();
        child_path.push(step);
        self.probe_viewports(&child_path, &candidate_ids)?;
        let fresh: Vec<HitTarget> = self
            .session()
            .hit_targets()
            .iter()
            .filter(|t| !self.known_ids.contains(&normalize_id(t.id)))
            .copied()
            .collect();
        self.known_ids
            .extend(fresh.iter().map(|t| normalize_id(t.id)));
        if fresh.is_empty() {
            return Ok(());
        }
        self.walk_surface(&child_path, fresh, depth + 1)
    }

    fn exercise_focused_input(
        &mut self,
        path: &[Step],
        focus_step: Step,
        depth: usize,
    ) -> Result<(), RawFailure> {
        let acts: &[Act] = if self.session().driver.ui().focus_is_numeric() {
            &[Act::Type("0.5"), Act::Key(Key::Enter)]
        } else if self.session().driver.ui().focus_is_text() {
            &[
                Act::Type("abc"),
                Act::Key(Key::Backspace),
                Act::Key(Key::Enter),
            ]
        } else {
            return Ok(());
        };
        // Carry the focusing click/double-click and all preceding typed steps so nested targets
        // revealed by typing or Enter can be deterministically replayed if dismissed.
        let mut typed_path = path.to_vec();
        typed_path.push(focus_step);
        for (idx, &act) in acts.iter().enumerate() {
            if idx > 0 {
                let ui = self.session().driver.ui();
                if !(ui.focus_is_text() || ui.focus_is_numeric()) {
                    self.rebuild_and_replay(&typed_path)?;
                }
            }
            let step = Step::global(act);
            self.step_and_discover(&typed_path, step, depth)?;
            typed_path.push(step);
        }
        Ok(())
    }

    fn walk_surface(
        &mut self,
        path: &[Step],
        targets: Vec<HitTarget>,
        depth: usize,
    ) -> Result<(), RawFailure> {
        for initial in targets {
            let mut full_gestures = true;
            if let Some(bucket) = list_row_bucket(initial.id) {
                let count = self.bucket_counts.entry(bucket).or_insert(0);
                if *count >= self.config.max_repeated_rows {
                    self.skipped_repeated += 1;
                    full_gestures = false;
                } else {
                    *count += 1;
                }
            }
            let Some(live) = self.ensure_target(path, initial.id)? else {
                continue;
            };
            let click = Step::on(live.id, Act::Click(Button::Primary, Mods::default()));
            self.step_and_discover(path, click, depth)?;
            if !full_gestures {
                continue;
            }
            if self.is_target_focused(live.id) {
                self.exercise_focused_input(path, click, depth)?;
            }

            let followups = [
                Act::Click(Button::Secondary, Mods::default()),
                Act::Double,
                Act::Drag(Vec2::new(0.0, -40.0)),
                Act::Drag(Vec2::new(40.0, 0.0)),
                Act::Cancel,
            ];
            for act in followups {
                if let Some(live) = self.ensure_target(path, initial.id)? {
                    let step = Step::on(live.id, act);
                    self.step_and_discover(path, step, depth)?;
                    if act == Act::Double {
                        self.exercise_focused_input(path, step, depth)?;
                    }
                }
            }

            if let Some(live) = self.ensure_target(path, initial.id)?
                && live.scrolls
            {
                let wheel = Step::on(live.id, Act::Wheel(Vec2::new(0.0, -120.0)));
                self.step_and_discover(path, wheel, depth)?;
            }
        }

        for key in [Key::Tab, Key::Escape] {
            self.step_and_discover(path, Step::global(Act::Key(key)), depth)?;
        }
        Ok(())
    }

    fn finish_failure(&mut self, raw: RawFailure) -> CrawlFailure {
        // Ignore secondary teardown panics (e.g. a poisoned shared mutex locked by `on_close`
        // after `View::build` panicked) so they never clobber the original failure and trace.
        let _ = self.drop_session_and_wipe();
        let trace = std::mem::take(&mut self.session_trace);
        distil(
            self.build,
            self.sandbox.as_deref(),
            trace,
            raw,
            self.total_steps,
            self.config.max_distil_replays,
        )
    }
}

fn replay_for_failure<P: MooseParams + 'static>(
    build: &mut impl FnMut() -> (PluginEditor, Arc<P>),
    sandbox: Option<&Path>,
    steps: &[Step],
) -> Option<RawFailure> {
    if let Some(dir) = sandbox {
        wipe_sandbox(dir);
    }
    let mut session = match Session::open(build) {
        Ok(s) => s,
        Err(err) => return Some(err),
    };
    for &step in steps {
        if let Err(err) = session.execute(step, false) {
            let _ = run_guarded(|| {
                drop(session);
                Ok(())
            });
            return Some(err);
        }
    }
    run_guarded(|| {
        drop(session);
        Ok(())
    })
    .err()
}

fn same_failure_kind(a: &FailureKind, b: &FailureKind) -> bool {
    match (a, b) {
        (FailureKind::Panic(ma), FailureKind::Panic(mb)) => {
            normalize_uuid_str(ma) == normalize_uuid_str(mb)
        }
        (
            FailureKind::NonFiniteGeometry { target: ta },
            FailureKind::NonFiniteGeometry { target: tb },
        )
        | (FailureKind::StuckCapture { target: ta }, FailureKind::StuckCapture { target: tb }) => {
            normalize_id(*ta) == normalize_id(*tb)
        }
        _ => a == b,
    }
}

fn distil<P: MooseParams + 'static>(
    build: &mut impl FnMut() -> (PluginEditor, Arc<P>),
    sandbox: Option<&Path>,
    mut current: Vec<Step>,
    initial: RawFailure,
    total_steps: usize,
    max_replays: usize,
) -> CrawlFailure {
    let target_kind = initial.kind;
    let mut detail = initial.detail;
    let mut replays = 0usize;

    let mut try_cut = |cand: &[Step], replays: &mut usize, detail: &mut String| -> bool {
        if *replays >= max_replays {
            return false;
        }
        *replays += 1;
        if let Some(fail) = replay_for_failure(build, sandbox, cand)
            && same_failure_kind(&fail.kind, &target_kind)
        {
            *detail = fail.detail;
            return true;
        }
        false
    };

    if !current.is_empty() && try_cut(&[], &mut replays, &mut detail) {
        return CrawlFailure {
            kind: target_kind,
            detail,
            minimal_steps: Vec::new(),
            total_steps,
            distil_replays: replays,
        };
    }

    while current.len() > 1 && replays < max_replays {
        let mut progressed = false;
        let len = current.len();
        let mut chunks = [len / 2, len / 4, 1];
        chunks.sort_unstable_by(|a, b| b.cmp(a));
        let mut prev = 0;

        for chunk in chunks {
            if chunk == 0 || chunk == prev || chunk >= current.len() {
                continue;
            }
            prev = chunk;
            let mut start = 0;
            while start < current.len() && replays < max_replays {
                let end = (start + chunk).min(current.len());
                if start == 0 && end == current.len() {
                    break;
                }
                let mut cand = Vec::with_capacity(current.len() - (end - start));
                cand.extend_from_slice(&current[..start]);
                cand.extend_from_slice(&current[end..]);
                if try_cut(&cand, &mut replays, &mut detail) {
                    current = cand;
                    progressed = true;
                } else {
                    start = end;
                }
            }
            if progressed {
                break;
            }
        }
        if !progressed {
            break;
        }
    }

    CrawlFailure {
        kind: target_kind,
        detail,
        minimal_steps: current.into_iter().map(normalize_step).collect(),
        total_steps,
        distil_replays: replays,
    }
}

fn run_guarded<T>(f: impl FnOnce() -> Result<T, RawFailure>) -> Result<T, RawFailure> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(res) => res,
        Err(payload) => {
            let msg = panic_message(payload.as_ref());
            Err(RawFailure::new(
                FailureKind::Panic(msg.clone()),
                format!("panic: {msg}"),
            ))
        }
    }
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "non-string panic payload".to_owned())
}

fn check_hit_target_geometry(t: &HitTarget) -> Result<(), RawFailure> {
    if !rect_finite(t.rect) || !point_finite(t.at) {
        return Err(RawFailure::new(
            FailureKind::NonFiniteGeometry { target: t.id },
            format!(
                "non-finite hit target {:?} (rect={:?}, at={:?})",
                t.id.as_str(),
                t.rect,
                t.at
            ),
        ));
    }
    Ok(())
}

fn rect_finite(r: Rect) -> bool {
    r.x.is_finite() && r.y.is_finite() && r.w.is_finite() && r.h.is_finite()
}

fn point_finite(p: Vec2) -> bool {
    p.x.is_finite() && p.y.is_finite()
}

fn advance_gesture_gap(driver: &mut Driver<DynView>) {
    driver.mark_dirty();
    let _ = driver.advance(GESTURE_GAP_SECS);
}

fn push_step(driver: &mut Driver<DynView>, input: Input) {
    driver.push_input(input);
    let _ = driver.advance(FRAME_DT);
}

fn settle(driver: &mut Driver<DynView>) {
    for _ in 0..MAX_SETTLE_FRAMES {
        if driver.advance(SETTLE_DT).is_none() {
            break;
        }
    }
}

fn hover_input(pos: Vec2, mods: Mods) -> Input {
    Input::from(PointerInput {
        pos: Some(pos),
        mods,
        ..PointerInput::default()
    })
}

fn press_input(pos: Vec2, btn: Button, mods: Mods) -> Input {
    Input::from(PointerInput {
        pos: Some(pos),
        down: Buttons::from_button(btn),
        pressed: Some(btn),
        mods,
        ..PointerInput::default()
    })
}

fn release_input(pos: Vec2, btn: Button, mods: Mods) -> Input {
    Input::from(PointerInput {
        pos: Some(pos),
        down: Buttons::NONE,
        released: Some(btn),
        mods,
        ..PointerInput::default()
    })
}

fn is_hyphenated_uuid(b: &[u8]) -> bool {
    b.len() == 36
        && b[8] == b'-'
        && b[13] == b'-'
        && b[18] == b'-'
        && b[23] == b'-'
        && b.iter()
            .enumerate()
            .all(|(idx, &c)| matches!(idx, 8 | 13 | 18 | 23) || c.is_ascii_hexdigit())
}

fn is_compact_uuid(b: &[u8]) -> bool {
    b.len() == 32 && b.iter().all(u8::is_ascii_hexdigit)
}

fn is_uuid_boundary(bytes: &[u8], start: usize, end: usize) -> bool {
    let left_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
    let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
    left_ok && right_ok
}

fn normalize_uuid_str(s: &str) -> Cow<'_, str> {
    let bytes = s.as_bytes();
    if bytes.len() < 32 {
        return Cow::Borrowed(s);
    }
    let mut out: Option<String> = None;
    let mut copied_up_to = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let matched_len = if i + 36 <= bytes.len()
            && is_uuid_boundary(bytes, i, i + 36)
            && is_hyphenated_uuid(&bytes[i..i + 36])
        {
            Some(36)
        } else if i + 32 <= bytes.len()
            && is_uuid_boundary(bytes, i, i + 32)
            && is_compact_uuid(&bytes[i..i + 32])
        {
            Some(32)
        } else {
            None
        };
        if let Some(len) = matched_len {
            let buf = out.get_or_insert_with(|| String::with_capacity(s.len()));
            buf.push_str(&s[copied_up_to..i]);
            buf.push('*');
            i += len;
            copied_up_to = i;
        } else {
            i += s[i..].chars().next().map_or(1, char::len_utf8);
        }
    }
    match out {
        Some(mut buf) => {
            buf.push_str(&s[copied_up_to..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(s),
    }
}

fn normalize_id(id: Id) -> Id {
    match normalize_uuid_str(id.as_str()) {
        Cow::Borrowed(_) => id,
        Cow::Owned(norm) => Id::of(&norm),
    }
}

fn normalize_step(step: Step) -> Step {
    Step {
        on: step.on.map(normalize_id),
        act: step.act,
    }
}

fn find_hit_target(targets: &[HitTarget], id: Id) -> Option<HitTarget> {
    if let Some(exact) = targets.iter().find(|t| t.id == id) {
        return Some(*exact);
    }
    let norm = normalize_id(id);
    if norm == id && !id.as_str().contains('*') {
        return None;
    }
    targets.iter().find(|t| normalize_id(t.id) == norm).copied()
}

fn list_row_bucket(id: Id) -> Option<String> {
    let norm = normalize_uuid_str(id.as_str());
    let has_uuid = matches!(norm, Cow::Owned(_));
    let s: &str = &norm;
    if !s.bytes().any(|b| b.is_ascii_digit()) {
        return has_uuid.then(|| s.to_owned());
    }
    let mut out = String::with_capacity(s.len());
    let mut in_digits = false;
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            if !in_digits {
                out.push('#');
                in_digits = true;
            }
        } else {
            in_digits = false;
            out.push(ch);
        }
    }
    Some(out)
}

/// Computes the `libtest` `--exact` filter from `module_path!()` and the test function name.
#[must_use]
pub(crate) fn libtest_name(module_path: &str, fn_name: &str) -> String {
    match module_path.split_once("::") {
        Some((_, rest)) => format!("{rest}::{fn_name}"),
        None => fn_name.to_owned(),
    }
}

fn env_sandbox_root() -> Option<PathBuf> {
    std::env::var_os(SANDBOX_ROOT_ENV)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn validate_sandbox_root(path: &Path) -> Option<PathBuf> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_dir() {
        return None;
    }
    let canon = std::fs::canonicalize(path).ok()?;
    let name = canon.file_name()?.to_str()?;
    if !name.starts_with(SANDBOX_DIR_PREFIX) {
        return None;
    }
    let temp_canon = std::fs::canonicalize(std::env::temp_dir()).ok()?;
    // Either the sandbox sits directly under the OS temp dir, or the child's TMPDIR/TEMP/TMP was
    // routed into `<sandbox>/tmp` by the parent runner.
    let inside_temp = canon.parent() == Some(temp_canon.as_path())
        || temp_canon == canon.join(SANDBOX_TMP_SUBDIR);
    inside_temp.then_some(canon)
}

fn clear_dir_contents(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let entry_path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            let _ = std::fs::remove_dir_all(&entry_path);
        } else {
            let _ = std::fs::remove_file(&entry_path);
        }
    }
}

fn wipe_sandbox(path: &Path) {
    let Some(canon) = validate_sandbox_root(path) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(&canon) else {
        return;
    };
    for entry in entries.flatten() {
        let entry_path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() && entry.file_name() == SANDBOX_TMP_SUBDIR {
            // Keep `<sandbox>/tmp` intact while clearing its contents so `$TMPDIR` stays valid.
            clear_dir_contents(&entry_path);
        } else if ft.is_dir() {
            let _ = std::fs::remove_dir_all(&entry_path);
        } else {
            let _ = std::fs::remove_file(&entry_path);
        }
    }
    let _ = std::fs::create_dir_all(canon.join(SANDBOX_TMP_SUBDIR));
}

struct TempSandboxDir(PathBuf);

impl TempSandboxDir {
    fn create() -> io::Result<Self> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let pid = std::process::id();
        let base = std::env::temp_dir();
        for _ in 0..64 {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let path = base.join(format!("{SANDBOX_DIR_PREFIX}{pid}-{n}-{nanos}"));
            match std::fs::create_dir(&path) {
                Ok(()) => {
                    let dir = Self(path);
                    std::fs::create_dir(dir.tmp_dir())?;
                    return Ok(dir);
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "failed to create unique ui_contract sandbox directory",
        ))
    }

    fn tmp_dir(&self) -> PathBuf {
        self.0.join(SANDBOX_TMP_SUBDIR)
    }
}

impl Drop for TempSandboxDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Entry point invoked by [`crate::ui_contract!`].
///
/// Re-executes the current test binary inside an isolated child process with a temporary
/// `HOME`/`XDG_*`/`APPDATA` sandbox, stripped display/D-Bus variables, disabled crash uploads,
/// sticky [`morf_os::external::deny`], and a hard hang timeout.
///
/// # Panics
/// When the sandboxed child fails an invariant, hangs past the timeout, or fails to execute the
/// target test.
pub fn run_ui_contract_test<P, F>(module_path: &str, fn_name: &str, build: F)
where
    P: MooseParams + 'static,
    F: FnMut() -> (PluginEditor, Arc<P>),
{
    run_ui_contract_test_with_timeout(module_path, fn_name, DEFAULT_CHILD_TIMEOUT, build);
}

fn run_ui_contract_test_with_timeout<P, F>(
    module_path: &str,
    fn_name: &str,
    timeout: Duration,
    build: F,
) where
    P: MooseParams + 'static,
    F: FnMut() -> (PluginEditor, Arc<P>),
{
    if std::env::var_os(CHILD_ENV).is_some() {
        morf_os::external::deny();
        match crawl_editor(build, CrawlConfig::default()) {
            Ok(report) => {
                let _ = writeln!(
                    io::stdout(),
                    "{CHILD_OK_SENTINEL} targets={} steps={} skipped={} unreachable={}",
                    report.discovered_targets,
                    report.steps_executed,
                    report.skipped_repeated,
                    report.unreachable_targets,
                );
                let _ = io::stdout().flush();
            }
            Err(failure) => panic!("{failure}"),
        }
        return;
    }

    let test_name = libtest_name(module_path, fn_name);
    let sandbox = TempSandboxDir::create().expect("create ui_contract sandbox dir");
    let exe = std::env::current_exe().expect("resolve current test executable");
    let cmd = sandbox_child_command(&exe, &test_name, &sandbox);

    run_sandboxed_child(cmd, &test_name, timeout);
}

fn sandbox_child_command(exe: &Path, test_name: &str, sandbox: &TempSandboxDir) -> Command {
    let sandbox_tmp = sandbox.tmp_dir();
    let mut cmd = Command::new(exe);
    cmd.args(["--exact", test_name, "--nocapture"])
        .env(CHILD_ENV, "1")
        .env(SANDBOX_ROOT_ENV, &sandbox.0)
        .env(DIAGNOSTICS_DISABLE_ENV, "1")
        .env("HOME", &sandbox.0)
        .env("XDG_CONFIG_HOME", &sandbox.0)
        .env("XDG_DATA_HOME", &sandbox.0)
        .env("XDG_CACHE_HOME", &sandbox.0)
        .env("XDG_STATE_HOME", &sandbox.0)
        .env("APPDATA", &sandbox.0)
        .env("LOCALAPPDATA", &sandbox.0)
        .env("TMPDIR", &sandbox_tmp)
        .env("TEMP", &sandbox_tmp)
        .env("TMP", &sandbox_tmp)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for var in STRIPPED_SANDBOX_ENV_VARS {
        cmd.env_remove(var);
    }
    cmd
}

fn run_sandboxed_child(mut cmd: Command, test_name: &str, timeout: Duration) {
    let mut child = cmd.spawn().expect("spawn sandboxed ui_contract child");
    let stdout = child.stdout.take().expect("piped child stdout");
    let stderr = child.stderr.take().expect("piped child stderr");
    let captured = Arc::new(Mutex::new(String::new()));

    let out_buf = Arc::clone(&captured);
    let out_reader = std::thread::spawn(move || drain_pipe(stdout, out_buf));
    let err_buf = Arc::clone(&captured);
    let err_reader = std::thread::spawn(move || drain_pipe(stderr, err_buf));

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait().expect("poll ui_contract child status") {
            Some(status) => break Ok(status),
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(());
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };

    let _ = out_reader.join();
    let _ = err_reader.join();
    let log = captured.lock().expect("capture lock poisoned").clone();

    match status {
        Err(()) => panic!(
            "ui_contract child timed out after {}s for `{test_name}`; streamed trace:\n{log}",
            timeout.as_secs()
        ),
        Ok(status) if !status.success() => {
            panic!("ui_contract child failed ({status}) for `{test_name}`:\n{log}")
        }
        Ok(_) if !log.contains(CHILD_OK_SENTINEL) => panic!(
            "ui_contract child exited 0 without sentinel `{CHILD_OK_SENTINEL}` for `{test_name}` \
             (filter matched 0 tests?):\n{log}"
        ),
        Ok(_) => {}
    }
}

fn drain_pipe(mut pipe: impl Read, sink: Arc<Mutex<String>>) {
    let mut buf = [0u8; 4096];
    while let Ok(n) = pipe.read(&mut buf) {
        if n == 0 {
            break;
        }
        let chunk = String::from_utf8_lossy(&buf[..n]);
        sink.lock().expect("capture lock poisoned").push_str(&chunk);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

    use moose_params::{ParamFlags, ParamInfo, ParamRange, ParamUnit, ParamValueKind};
    use morf::prelude::{A11y, El, Len, Ui, View, block, col};

    use super::*;

    struct MiniParams {
        val: AtomicU64,
    }

    impl Default for MiniParams {
        fn default() -> Self {
            Self {
                val: AtomicU64::new(0.5_f64.to_bits()),
            }
        }
    }

    impl moose_params::__private::Sealed for MiniParams {}
    impl MooseParams for MiniParams {
        fn param_infos(&self) -> Vec<ParamInfo> {
            vec![ParamInfo {
                id: 0,
                name: "Gain",
                short_name: "Gain",
                group: "",
                range: ParamRange::Linear { min: 0.0, max: 1.0 },
                default_plain: 0.5,
                flags: ParamFlags::empty(),
                unit: ParamUnit::None,
                kind: ParamValueKind::Float,
                midi_map: None,
                midi_channel: None,
            }]
        }
        fn count(&self) -> usize {
            1
        }
        fn get_normalized(&self, id: u32) -> Option<f64> {
            (id == 0).then(|| f64::from_bits(self.val.load(Ordering::Acquire)))
        }
        fn set_normalized(&self, id: u32, value: f64) {
            if id == 0 {
                self.val.store(value.to_bits(), Ordering::Release);
            }
        }
        fn get_plain(&self, id: u32) -> Option<f64> {
            self.get_normalized(id)
        }
        fn set_plain(&self, id: u32, value: f64) {
            self.set_normalized(id, value);
        }
        fn format_value(&self, id: u32, value: f64) -> Option<String> {
            (id == 0).then(|| format!("{value:.2}"))
        }
        fn parse_value(&self, id: u32, text: &str) -> Option<f64> {
            (id == 0).then(|| text.trim().parse().ok()).flatten()
        }
        fn snap_smoothers(&self) {}
        fn set_sample_rate(&self, _: f64) {}
        fn collect_values(&self) -> (Vec<u32>, Vec<f64>) {
            (
                vec![0],
                vec![f64::from_bits(self.val.load(Ordering::Acquire))],
            )
        }
        fn restore_values(&self, values: &[(u32, f64)]) {
            for &(id, v) in values {
                self.set_normalized(id, v);
            }
        }
    }

    struct CleanView {
        ctx: PluginContext,
        animating: bool,
        clicks: Arc<AtomicU32>,
        dbl_clicks: Arc<AtomicU32>,
    }

    impl View for CleanView {
        fn build(&mut self, ui: &mut Ui) -> El {
            if ui.clicked("btn") {
                self.clicks.fetch_add(1, Ordering::Relaxed);
                self.ctx.begin_edit(0u32);
                self.ctx.set_param(0u32, 0.75);
                self.ctx.end_edit(0u32);
            }
            if ui.double_click("btn") {
                self.dbl_clicks.fetch_add(1, Ordering::Relaxed);
            }
            col([block(120.0, 40.0)
                .control(A11y::new("Button", "button"))
                .id("btn")])
            .w(Len::Fill)
            .h(Len::Fill)
        }
        fn wants_frame(&self) -> bool {
            self.animating
        }
    }

    #[test]
    fn libtest_name_strips_crate_prefix_in_unit_and_integration_paths() {
        assert_eq!(libtest_name("my_crate", "ui_contract"), "ui_contract");
        assert_eq!(
            libtest_name("my_crate::editor::tests", "ui_contract"),
            "editor::tests::ui_contract"
        );
        assert_eq!(libtest_name("ui_contract_it", "ui_contract"), "ui_contract");
        assert_eq!(
            libtest_name("ui_contract_it::sub", "ui_contract"),
            "sub::ui_contract"
        );
    }

    #[test]
    fn hit_target_geometry_rejects_nan_and_inf_in_rect_and_probe() {
        let id = Id::of("bad_geo");
        let finite = HitTarget {
            id,
            at: Vec2::new(10.0, 10.0),
            rect: Rect {
                x: 0.0,
                y: 0.0,
                w: 20.0,
                h: 20.0,
            },
            in_overlay: false,
            scrolls: false,
        };
        assert!(check_hit_target_geometry(&finite).is_ok());

        for bad in [
            HitTarget {
                rect: Rect {
                    x: f32::NAN,
                    ..finite.rect
                },
                ..finite
            },
            HitTarget {
                rect: Rect {
                    w: f32::INFINITY,
                    ..finite.rect
                },
                ..finite
            },
            HitTarget {
                at: Vec2::new(f32::NAN, 10.0),
                ..finite
            },
            HitTarget {
                at: Vec2::new(10.0, f32::NEG_INFINITY),
                ..finite
            },
        ] {
            assert_eq!(
                check_hit_target_geometry(&bad)
                    .expect_err("must reject")
                    .kind,
                FailureKind::NonFiniteGeometry { target: id }
            );
        }
    }

    #[test]
    fn list_row_bucket_normalizes_digits_only_when_present() {
        assert_eq!(list_row_bucket(Id::of("gain")), None);
        assert_eq!(
            list_row_bucket(Id::of("preset::row::12::btn")).as_deref(),
            Some("preset::row::#::btn")
        );
        assert_eq!(
            list_row_bucket(Id::of("row_0")),
            list_row_bucket(Id::of("row_99"))
        );
    }

    #[test]
    fn recording_context_writes_live_params_and_tracks_balance() {
        let params = Arc::new(MiniParams::default());
        let (ctx, rec) = recording_context(Arc::clone(&params) as Arc<dyn MooseParams>);
        ctx.begin_edit(0u32);
        ctx.set_param(0u32, 0.8);
        ctx.end_edit(0u32);
        assert!((params.get_normalized(0).expect("param 0") - 0.8).abs() < 1e-9);
        assert!(rec.lock().expect("lock").check().is_ok());

        ctx.begin_edit(0u32);
        assert!(matches!(
            rec.lock().expect("lock").check(),
            Err(RawFailure {
                kind: FailureKind::UnbalancedEdit { param_id: 0 },
                ..
            })
        ));
    }

    #[test]
    fn consecutive_clicks_respect_double_click_gap_and_forever_animating_view_settles() {
        let clicks = Arc::new(AtomicU32::new(0));
        let dbls = Arc::new(AtomicU32::new(0));
        let (c, d) = (Arc::clone(&clicks), Arc::clone(&dbls));
        let mut build = move || {
            let params = Arc::new(MiniParams::default());
            let (c, d) = (Arc::clone(&c), Arc::clone(&d));
            let ed = PluginEditor::new("TEST", (320, 200), (200, 120), move |ctx| CleanView {
                ctx,
                animating: true,
                clicks: Arc::clone(&c),
                dbl_clicks: Arc::clone(&d),
            });
            (ed, params)
        };

        let mut session = Session::open(&mut build).expect("open session");
        let btn = Id::of("btn");
        let click = Step::on(btn, Act::Click(Button::Primary, Mods::default()));
        assert!(session.execute(click, false).expect("first click"));
        assert!(session.execute(click, false).expect("second click"));
        assert_eq!(
            dbls.load(Ordering::Relaxed),
            0,
            "separate primary clicks must not merge into a double-click"
        );
        assert!(
            session
                .execute(Step::on(btn, Act::Double), false)
                .expect("explicit double-click")
        );
        assert_eq!(dbls.load(Ordering::Relaxed), 1);

        let report = crawl_editor(
            build,
            CrawlConfig {
                trace_steps: false,
                ..CrawlConfig::default()
            },
        )
        .expect("forever-animating view must settle within 30 frames");
        assert!(report.discovered_targets >= 1);
        assert!(report.steps_executed >= 5);
    }

    // Exercise the `ui_contract!` macro inside a unit test module so `libtest_name` + sandbox
    // environment + sticky `morf_os::external::deny()` are verified end-to-end in unit tests.
    crate::ui_contract!(unit_macro_sandbox_and_deny, || {
        assert!(
            morf_os::external::denied(),
            "child must call morf_os::external::deny() before constructing the editor"
        );
        assert_eq!(
            std::env::var(DIAGNOSTICS_DISABLE_ENV).as_deref(),
            Ok("1"),
            "child must disable diagnostics uploads"
        );
        for var in STRIPPED_SANDBOX_ENV_VARS {
            assert!(
                std::env::var_os(var).is_none(),
                "sandboxed child must strip {var}"
            );
        }
        let home = std::env::var("HOME").expect("sandbox HOME set");
        assert!(
            home.contains(SANDBOX_DIR_PREFIX),
            "HOME must point to isolated temp sandbox, got {home}"
        );
        let sandbox_root =
            std::env::var(SANDBOX_ROOT_ENV).expect("sandbox root env must be set in child");
        assert_eq!(sandbox_root, home);
        let expected_tmp = PathBuf::from(&sandbox_root).join(SANDBOX_TMP_SUBDIR);
        assert!(
            expected_tmp.is_dir(),
            "sandbox tmp subdir must exist at {}",
            expected_tmp.display()
        );
        assert_eq!(
            std::env::var("TMPDIR").map(PathBuf::from).ok().as_deref(),
            Some(expected_tmp.as_path())
        );
        assert_eq!(
            std::env::var("TEMP").map(PathBuf::from).ok().as_deref(),
            Some(expected_tmp.as_path())
        );
        assert_eq!(
            std::env::var("TMP").map(PathBuf::from).ok().as_deref(),
            Some(expected_tmp.as_path())
        );
        assert_eq!(
            std::fs::canonicalize(std::env::temp_dir()).ok(),
            std::fs::canonicalize(&expected_tmp).ok(),
            "std::env::temp_dir() must resolve inside the sandbox"
        );
        let params = Arc::new(MiniParams::default());
        let ed = PluginEditor::new("SANDBOX", (300, 200), (200, 140), |ctx| CleanView {
            ctx,
            animating: false,
            clicks: Arc::new(AtomicU32::new(0)),
            dbl_clicks: Arc::new(AtomicU32::new(0)),
        });
        (ed, params)
    });

    #[test]
    fn uuid_normalization_and_target_matching_handle_hyphenated_and_compact_uuids() {
        let u1 = "550e8400-e29b-41d4-a716-446655440000";
        let u2 = "123e4567-e89b-12d3-a456-426614174000";
        let compact = "550e8400e29b41d4a716446655440000";
        assert_eq!(normalize_uuid_str("gain"), Cow::Borrowed("gain"));
        assert_eq!(
            normalize_uuid_str(&format!("preset/row/{u1}")),
            Cow::<str>::Owned("preset/row/*".to_owned())
        );
        assert_eq!(
            normalize_uuid_str(&format!("preset::delete::{u1}::confirm")),
            Cow::<str>::Owned("preset::delete::*::confirm".to_owned())
        );
        assert_eq!(
            normalize_uuid_str(&format!("item_{compact}")),
            Cow::<str>::Owned("item_*".to_owned())
        );
        // 33 hex chars is not a UUID and must remain untouched.
        let too_long = "550e8400e29b41d4a7164466554400000";
        assert_eq!(normalize_uuid_str(too_long), Cow::Borrowed(too_long));
        assert_eq!(
            list_row_bucket(Id::of(&format!("preset/row/{u1}"))),
            list_row_bucket(Id::of(&format!("preset/row/{u2}")))
        );
        assert_eq!(
            list_row_bucket(Id::of(&format!("preset/row/{u1}"))).as_deref(),
            Some("preset/row/*")
        );

        let mk_target = |name: &str, x: f32| HitTarget {
            id: Id::of(name),
            at: Vec2::new(x, 10.0),
            rect: Rect {
                x,
                y: 0.0,
                w: 20.0,
                h: 20.0,
            },
            in_overlay: false,
            scrolls: false,
        };
        let t_u2 = mk_target(&format!("preset/row/{u2}"), 40.0);
        let t_other = mk_target("save_btn", 10.0);
        let targets = [t_other, t_u2];

        // Exact miss on old UUID falls back to normalized match on newly minted UUID.
        assert_eq!(
            find_hit_target(&targets, Id::of(&format!("preset/row/{u1}"))),
            Some(t_u2)
        );
        // Wildcard normalized ID also matches the live UUID target.
        assert_eq!(
            find_hit_target(&targets, Id::of("preset/row/*")),
            Some(t_u2)
        );
        // Non-UUID missing target never spuriously matches.
        assert_eq!(find_hit_target(&targets, Id::of("missing_btn")), None);

        // Distil failure matching normalizes UUIDs embedded inside panic messages.
        assert!(same_failure_kind(
            &FailureKind::Panic(format!("row {u1} failed")),
            &FailureKind::Panic(format!("row {u2} failed")),
        ));
        assert!(!same_failure_kind(
            &FailureKind::Panic(format!("row {u1} failed")),
            &FailureKind::Panic(format!("other {u2} failed")),
        ));
    }

    #[test]
    fn crawl_editor_never_wipes_non_sandbox_directory_or_sentinel() {
        const WIPE_SAFETY_CHILD_ENV: &str = "MOOSE_MORF_WIPE_SAFETY_TEST_CHILD";

        if std::env::var_os(WIPE_SAFETY_CHILD_ENV).is_some() {
            let report = crawl_editor(
                || {
                    let params = Arc::new(MiniParams::default());
                    let ed = PluginEditor::new("SAFE", (300, 200), (200, 140), |ctx| CleanView {
                        ctx,
                        animating: false,
                        clicks: Arc::new(AtomicU32::new(0)),
                        dbl_clicks: Arc::new(AtomicU32::new(0)),
                    });
                    (ed, params)
                },
                CrawlConfig {
                    trace_steps: false,
                    ..CrawlConfig::default()
                },
            )
            .expect("direct crawl_editor must succeed");
            assert!(report.steps_executed >= 5);
            return;
        }

        struct CleanupDir(PathBuf);
        impl Drop for CleanupDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let non_prefixed = std::env::temp_dir().join(format!(
            "not-a-crawler-sandbox-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir(&non_prefixed).expect("create non-prefixed temp dir");
        let _cleanup = CleanupDir(non_prefixed.clone());

        let sentinel = non_prefixed.join("sentinel.txt");
        std::fs::write(&sentinel, "do-not-wipe").expect("write sentinel file");

        assert!(validate_sandbox_root(&non_prefixed).is_none());
        assert!(validate_sandbox_root(&non_prefixed.join("..")).is_none());
        let nested_prefixed = non_prefixed.join(format!("{SANDBOX_DIR_PREFIX}nested"));
        std::fs::create_dir(&nested_prefixed).expect("create nested prefixed dir");
        assert!(
            validate_sandbox_root(&nested_prefixed).is_none(),
            "nested dir outside direct temp parent must be rejected"
        );
        wipe_sandbox(&non_prefixed);
        assert_eq!(
            std::fs::read_to_string(&sentinel).expect("sentinel must survive wipe_sandbox"),
            "do-not-wipe"
        );

        #[cfg(unix)]
        {
            let link = std::env::temp_dir().join(format!(
                "{SANDBOX_DIR_PREFIX}symlink-guard-{}-{nanos}",
                std::process::id()
            ));
            std::os::unix::fs::symlink(&non_prefixed, &link).expect("create symlink");
            assert!(
                validate_sandbox_root(&link).is_none(),
                "symlink with sandbox prefix must be rejected"
            );
            wipe_sandbox(&link);
            let _ = std::fs::remove_file(&link);
            assert_eq!(
                std::fs::read_to_string(&sentinel).expect("sentinel must survive symlink guard"),
                "do-not-wipe"
            );
        }

        // Direct in-process crawl with a non-prefixed path passed as sandbox must never wipe.
        let report = crawl_editor_in_sandbox(
            || {
                let params = Arc::new(MiniParams::default());
                let ed = PluginEditor::new("SAFE", (300, 200), (200, 140), |ctx| CleanView {
                    ctx,
                    animating: false,
                    clicks: Arc::new(AtomicU32::new(0)),
                    dbl_clicks: Arc::new(AtomicU32::new(0)),
                });
                (ed, params)
            },
            CrawlConfig {
                trace_steps: false,
                ..CrawlConfig::default()
            },
            Some(non_prefixed.clone()),
        )
        .expect("crawl_editor_in_sandbox must succeed");
        assert!(report.steps_executed >= 5);
        assert_eq!(
            std::fs::read_to_string(&sentinel)
                .expect("sentinel must survive crawl_editor_in_sandbox"),
            "do-not-wipe"
        );

        // Subprocess calling public `crawl_editor` directly with HOME and SANDBOX_ROOT_ENV
        // pointing at the non-prefixed folder must never wipe the sentinel file.
        let test_name = libtest_name(
            module_path!(),
            "crawl_editor_never_wipes_non_sandbox_directory_or_sentinel",
        );
        let exe = std::env::current_exe().expect("resolve current test executable");
        let output = Command::new(exe)
            .args(["--exact", &test_name, "--nocapture"])
            .env(WIPE_SAFETY_CHILD_ENV, "1")
            .env("HOME", &non_prefixed)
            .env("XDG_CONFIG_HOME", &non_prefixed)
            .env(SANDBOX_ROOT_ENV, &non_prefixed)
            .output()
            .expect("spawn wipe-safety child");
        assert!(
            output.status.success(),
            "wipe-safety child failed:\n{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            std::fs::read_to_string(&sentinel)
                .expect("sentinel must survive public crawl_editor child"),
            "do-not-wipe"
        );
    }

    #[test]
    fn clean_discovery_ignores_transient_dirty_state_targets() {
        struct TransientDirtyView {
            armed: bool,
            transient_open: bool,
        }
        impl View for TransientDirtyView {
            fn build(&mut self, ui: &mut Ui) -> El {
                if ui.clicked("arm_btn") {
                    self.armed = true;
                }
                if ui.clicked("trigger_btn") && self.armed {
                    self.transient_open = true;
                }
                // Paint `arm_btn` last (topmost) so it runs first and arms `self.armed`, causing
                // `trigger_btn` to show `transient_only` in the dirty session but NOT after a
                // clean replay of `[Click(trigger_btn)]`.
                let mut items = vec![
                    block(100.0, 28.0)
                        .control(A11y::new("Trigger", "button"))
                        .id("trigger_btn"),
                    block(100.0, 28.0)
                        .control(A11y::new("Arm", "button"))
                        .id("arm_btn"),
                ];
                if self.transient_open {
                    items.push(
                        block(100.0, 28.0)
                            .control(A11y::new("Transient", "button"))
                            .id("transient_only"),
                    );
                }
                col(items).w(Len::Fill).h(Len::Fill)
            }
        }

        let report = crawl_editor(
            || {
                let params = Arc::new(MiniParams::default());
                let ed =
                    PluginEditor::new("CLEAN", (300, 200), (200, 140), |_| TransientDirtyView {
                        armed: false,
                        transient_open: false,
                    });
                (ed, params)
            },
            CrawlConfig {
                trace_steps: false,
                ..CrawlConfig::default()
            },
        )
        .expect("transient dirty-state view must pass cleanly");
        assert_eq!(
            report.unreachable_targets, 0,
            "transient dirty-state targets must not pollute known_ids as unreachable"
        );
    }

    #[test]
    fn session_targets_follow_every_step() {
        struct Toggle(bool);
        impl View for Toggle {
            fn build(&mut self, ui: &mut Ui) -> El {
                self.0 ^= ui.clicked("toggle");
                let button = |id: &str| {
                    block(100.0, 28.0)
                        .control(A11y::new("Button", "button"))
                        .id(id)
                };
                let mut items = vec![button("toggle")];
                if self.0 {
                    items.push(button("revealed"));
                }
                col(items).w(Len::Fill).h(Len::Fill)
            }
        }
        let mut build = || {
            let ed = PluginEditor::new("TOGGLE", (300, 200), (200, 140), |_| Toggle(false));
            (ed, Arc::new(MiniParams::default()))
        };
        let mut session = Session::open(&mut build).expect("open session");
        let click = Act::Click(Button::Primary, Mods::default());
        for (step, revealed) in [
            (Step::on(Id::of("toggle"), click), true),
            (Step::global(Act::Resize(260, 160, 2.0)), true),
            (Step::on(Id::of("toggle"), click), false),
        ] {
            assert!(session.execute(step, false).expect("step"));
            assert_eq!(session.hit_targets(), session.driver.ui().hit_targets());
            assert_eq!(
                find_hit_target(session.hit_targets(), Id::of("revealed")).is_some(),
                revealed,
                "after {step}"
            );
        }
    }

    struct HangingView {
        hung: AtomicBool,
    }

    impl View for HangingView {
        fn build(&mut self, ui: &mut Ui) -> El {
            if ui.clicked("hang_btn") && !self.hung.swap(true, Ordering::Relaxed) {
                std::thread::sleep(Duration::from_secs(10));
            }
            col([block(120.0, 40.0)
                .control(A11y::new("Hang", "button"))
                .id("hang_btn")])
            .w(Len::Fill)
            .h(Len::Fill)
        }
    }

    #[test]
    fn sandbox_child_command_strips_display_dbus_and_xdg_user_dirs() {
        let sandbox = TempSandboxDir::create().expect("create temp sandbox");
        let cmd = sandbox_child_command(Path::new("/bin/true"), "dummy_test", &sandbox);
        let removed: BTreeSet<String> = cmd
            .get_envs()
            .filter(|&(_, v)| v.is_none())
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();
        for &var in STRIPPED_SANDBOX_ENV_VARS {
            assert!(
                removed.contains(var),
                "sandbox_child_command must call env_remove({var:?}); removed={removed:?}"
            );
        }
    }

    #[test]
    fn session_keeps_plugin_editor_alive_until_driver_drops() {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        enum Event {
            ViewBuild,
            ViewDropped,
            EditorClosed,
        }

        struct LifecycleView {
            events: Arc<Mutex<Vec<Event>>>,
            closed: Arc<AtomicBool>,
        }

        impl View for LifecycleView {
            fn build(&mut self, _ui: &mut Ui) -> El {
                assert!(
                    !self.closed.load(Ordering::Acquire),
                    "PluginEditor::on_close must not fire while the headless View is live"
                );
                self.events
                    .lock()
                    .expect("events lock")
                    .push(Event::ViewBuild);
                col([block(120.0, 40.0)
                    .control(A11y::new("Ping", "button"))
                    .id("ping_btn")])
                .w(Len::Fill)
                .h(Len::Fill)
            }
        }

        impl Drop for LifecycleView {
            fn drop(&mut self) {
                self.events
                    .lock()
                    .expect("events lock")
                    .push(Event::ViewDropped);
            }
        }

        let events = Arc::new(Mutex::new(Vec::new()));
        let closed = Arc::new(AtomicBool::new(false));
        let (ev_for_build, closed_for_build) = (Arc::clone(&events), Arc::clone(&closed));
        let mut build = move || {
            let params = Arc::new(MiniParams::default());
            let ev_view = Arc::clone(&ev_for_build);
            let closed_view = Arc::clone(&closed_for_build);
            let ev_close = Arc::clone(&ev_for_build);
            let closed_hook = Arc::clone(&closed_for_build);
            let ed = PluginEditor::new("LIFECYCLE", (300, 200), (200, 140), move |_| {
                LifecycleView {
                    events: Arc::clone(&ev_view),
                    closed: Arc::clone(&closed_view),
                }
            })
            .on_close(move || {
                closed_hook.store(true, Ordering::Release);
                ev_close
                    .lock()
                    .expect("events lock")
                    .push(Event::EditorClosed);
            });
            (ed, params)
        };

        let mut session = Session::open(&mut build).expect("open session");
        assert!(
            !closed.load(Ordering::Acquire),
            "PluginEditor::on_close must not fire during Session::open while Driver is live"
        );
        assert!(
            session
                .execute(
                    Step::on(
                        Id::of("ping_btn"),
                        Act::Click(Button::Primary, Mods::default())
                    ),
                    false
                )
                .expect("click while session is live")
        );
        assert!(
            !closed.load(Ordering::Acquire),
            "PluginEditor::on_close must remain unfired across live interactions"
        );

        drop(session);

        assert!(
            closed.load(Ordering::Acquire),
            "PluginEditor::on_close must fire once Session drops"
        );
        let log = events.lock().expect("events lock");
        let n = log.len();
        assert!(n >= 3, "expected builds followed by teardown, got {log:?}");
        assert!(
            log[..n - 2].iter().all(|&e| e == Event::ViewBuild),
            "only ViewBuild events may occur before teardown, got {log:?}"
        );
        assert_eq!(
            &log[n - 2..],
            &[Event::ViewDropped, Event::EditorClosed],
            "Driver/View must drop before PluginEditor::on_close fires, got {log:?}"
        );
    }

    #[test]
    fn sandbox_child_timeout_kills_hanging_view_with_streamed_trace() {
        let result = catch_unwind(AssertUnwindSafe(|| {
            run_ui_contract_test_with_timeout(
                module_path!(),
                "sandbox_child_timeout_kills_hanging_view_with_streamed_trace",
                Duration::from_secs(1),
                || {
                    let params = Arc::new(MiniParams::default());
                    let ed = PluginEditor::new("HANG", (300, 200), (200, 140), |_| HangingView {
                        hung: AtomicBool::new(false),
                    });
                    (ed, params)
                },
            );
        }));
        let err = result.expect_err("hanging child must fail via parent timeout");
        let msg = panic_message(err.as_ref());
        assert!(
            msg.contains("timed out"),
            "expected timeout message, got:\n{msg}"
        );
        assert!(
            msg.contains("Click(Primary) on \"hang_btn\""),
            "timeout message must include streamed step trace, got:\n{msg}"
        );
    }
}

#![forbid(unsafe_code)]
//! Automatic headless UI crawler (`Walk -> Tree -> Distil`) and sandboxed `ui_contract!` runner.
//!
//! Drives [`crate::PluginEditor`] through [`morf::host::Driver`] with zero rasterization,
//! discovering pointer-reachable controls strictly via [`morf::Ui::hit_targets`], verifying six
//! automatic invariants, and shrinking any failure down to a minimal reproducing step sequence.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::{self, Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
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
const GESTURE_GAP_SECS: f64 = DEFAULT_DOUBLE_CLICK_MAX_SECS + 0.05;
const MAX_SETTLE_FRAMES: usize = 30;
const MAX_DISTIL_REPLAYS: usize = 64;
const DEFAULT_MAX_DEPTH: usize = 3;
const DEFAULT_MAX_REPEATED_ROWS: usize = 6;
const DEFAULT_CHILD_TIMEOUT: Duration = Duration::from_secs(30);

const CHILD_ENV: &str = "MOOSE_MORF_UI_CONTRACT_CHILD";
const DIAGNOSTICS_DISABLE_ENV: &str = "MOOSE_DIAGNOSTICS_UPLOAD_DISABLE";
const CHILD_OK_SENTINEL: &str = "MOOSE_MORF_UI_CONTRACT_CHILD_OK";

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

    fn hit_targets(&self) -> Vec<HitTarget> {
        self.driver.ui().hit_targets()
    }

    fn check_invariants(&self) -> Result<(), RawFailure> {
        if let Some(target) = self.driver.ui().active_id() {
            return Err(RawFailure::new(
                FailureKind::StuckCapture { target },
                format!("stuck pointer capture on {:?}", target.as_str()),
            ));
        }
        for t in self.driver.ui().hit_targets() {
            check_hit_target_geometry(&t)?;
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
            let _ = writeln!(io::stdout(), "  ui_contract step: {step}");
            let _ = io::stdout().flush();
        }
        let z = self.driver.zoom() as f32;
        let pos = match step.on {
            Some(id) => {
                let Some(t) = self.hit_targets().into_iter().find(|t| t.id == id) else {
                    return Ok(false);
                };
                Some(Vec2::new(t.at.x * z, t.at.y * z))
            }
            None => None,
        };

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
pub fn crawl_editor<P, F>(mut build: F, config: CrawlConfig) -> Result<CrawlReport, CrawlFailure>
where
    P: MooseParams + 'static,
    F: FnMut() -> (PluginEditor, Arc<P>),
{
    let mut crawler = Crawler {
        build: &mut build,
        config,
        known_ids: BTreeSet::new(),
        bucket_counts: BTreeMap::new(),
        total_steps: 0,
        skipped_repeated: 0,
        unreachable_targets: 0,
        full_trace: Vec::new(),
        session_trace: Vec::new(),
    };

    let mut session = match Session::open(crawler.build) {
        Ok(s) => s,
        Err(raw) => return Err(crawler.finish_failure(raw)),
    };
    let root_targets = session.hit_targets();
    crawler.known_ids.extend(root_targets.iter().map(|t| t.id));

    let path = Vec::new();
    if let Err(raw) = crawler.probe_viewports(&mut session, &path, &[]) {
        return Err(crawler.finish_failure(raw));
    }
    if let Err(raw) = crawler.walk_surface(&mut session, &path, root_targets, 0) {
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
    fn run_step(&mut self, session: &mut Session, step: Step) -> Result<bool, RawFailure> {
        self.total_steps += 1;
        self.full_trace.push(step);
        self.session_trace.push(step);
        session.execute(step, self.config.trace_steps)
    }

    fn probe_viewports(
        &mut self,
        session: &mut Session,
        path: &[Step],
        surface_ids: &[Id],
    ) -> Result<(), RawFailure> {
        let ((min_w, min_h), (def_w, def_h)) = (session.min_size, session.default_size);
        let pick_target = |s: &Session| -> Option<Id> {
            let live = s.hit_targets();
            surface_ids
                .iter()
                .copied()
                .find(|id| live.iter().any(|t| t.id == *id))
                .or_else(|| live.first().map(|t| t.id))
        };

        let _ = self.run_step(session, Step::global(Act::Resize(min_w, min_h, 1.0)))?;
        if let Some(id) = pick_target(session) {
            let _ = self.run_step(
                session,
                Step::on(id, Act::Click(Button::Primary, Mods::default())),
            )?;
        }

        // Rebuild clean surface before 2.0x DPI so min-size click/resize cannot contaminate it.
        self.rebuild_and_replay(session, path)?;

        let _ = self.run_step(session, Step::global(Act::Resize(def_w, def_h, 2.0)))?;
        if let Some(id) = pick_target(session) {
            let _ = self.run_step(
                session,
                Step::on(id, Act::Click(Button::Primary, Mods::default())),
            )?;
        }

        // Restore clean default size & 1.0x scale before walking the surface.
        self.rebuild_and_replay(session, path)?;
        Ok(())
    }

    fn rebuild_and_replay(
        &mut self,
        session: &mut Session,
        path: &[Step],
    ) -> Result<(), RawFailure> {
        *session = Session::open(self.build)?;
        self.session_trace.clear();
        for &step in path {
            self.session_trace.push(step);
            let _ = session.execute(step, false)?;
        }
        Ok(())
    }

    fn ensure_target(
        &mut self,
        session: &mut Session,
        path: &[Step],
        id: Id,
    ) -> Result<Option<HitTarget>, RawFailure> {
        if let Some(t) = session.hit_targets().into_iter().find(|t| t.id == id) {
            return Ok(Some(t));
        }
        self.rebuild_and_replay(session, path)?;
        if let Some(t) = session.hit_targets().into_iter().find(|t| t.id == id) {
            return Ok(Some(t));
        }
        self.unreachable_targets += 1;
        Ok(None)
    }

    fn step_and_discover(
        &mut self,
        session: &mut Session,
        path: &[Step],
        step: Step,
        depth: usize,
    ) -> Result<(), RawFailure> {
        let _ = self.run_step(session, step)?;
        if depth >= self.config.max_depth {
            return Ok(());
        }
        let fresh: Vec<HitTarget> = session
            .hit_targets()
            .into_iter()
            .filter(|t| self.known_ids.insert(t.id))
            .collect();
        if fresh.is_empty() {
            return Ok(());
        }
        let mut child_path = path.to_vec();
        child_path.push(step);
        let fresh_ids: Vec<Id> = fresh.iter().map(|t| t.id).collect();
        self.probe_viewports(session, &child_path, &fresh_ids)?;
        self.walk_surface(session, &child_path, fresh, depth + 1)
    }

    fn exercise_focused_input(
        &mut self,
        session: &mut Session,
        path: &[Step],
        focus_step: Step,
        depth: usize,
    ) -> Result<(), RawFailure> {
        let acts: &[Act] = if session.driver.ui().focus_is_numeric() {
            &[Act::Type("0.5"), Act::Key(Key::Enter)]
        } else if session.driver.ui().focus_is_text() {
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
            if idx > 0
                && !(session.driver.ui().focus_is_text() || session.driver.ui().focus_is_numeric())
            {
                self.rebuild_and_replay(session, &typed_path)?;
            }
            let step = Step::global(act);
            self.step_and_discover(session, &typed_path, step, depth)?;
            typed_path.push(step);
        }
        Ok(())
    }

    fn walk_surface(
        &mut self,
        session: &mut Session,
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
            if self.ensure_target(session, path, initial.id)?.is_none() {
                continue;
            }
            let click = Step::on(initial.id, Act::Click(Button::Primary, Mods::default()));
            self.step_and_discover(session, path, click, depth)?;
            if !full_gestures {
                continue;
            }
            if session.driver.ui().focused(initial.id) {
                self.exercise_focused_input(session, path, click, depth)?;
            }

            let followups = [
                Act::Click(Button::Secondary, Mods::default()),
                Act::Double,
                Act::Drag(Vec2::new(0.0, -40.0)),
                Act::Drag(Vec2::new(40.0, 0.0)),
                Act::Cancel,
            ];
            for act in followups {
                if self.ensure_target(session, path, initial.id)?.is_some() {
                    let step = Step::on(initial.id, act);
                    self.step_and_discover(session, path, step, depth)?;
                    if act == Act::Double {
                        self.exercise_focused_input(session, path, step, depth)?;
                    }
                }
            }

            if let Some(live) = self.ensure_target(session, path, initial.id)?
                && live.scrolls
            {
                let wheel = Step::on(initial.id, Act::Wheel(Vec2::new(0.0, -120.0)));
                self.step_and_discover(session, path, wheel, depth)?;
            }
        }

        for key in [Key::Tab, Key::Escape] {
            self.step_and_discover(session, path, Step::global(Act::Key(key)), depth)?;
        }
        Ok(())
    }

    fn finish_failure(&mut self, raw: RawFailure) -> CrawlFailure {
        let trace = std::mem::take(&mut self.session_trace);
        distil(
            self.build,
            trace,
            raw,
            self.total_steps,
            self.config.max_distil_replays,
        )
    }
}

fn replay_for_failure<P: MooseParams + 'static>(
    build: &mut impl FnMut() -> (PluginEditor, Arc<P>),
    steps: &[Step],
) -> Option<RawFailure> {
    let mut session = match Session::open(build) {
        Ok(s) => s,
        Err(err) => return Some(err),
    };
    for &step in steps {
        if let Err(err) = session.execute(step, false) {
            return Some(err);
        }
    }
    None
}

fn distil<P: MooseParams + 'static>(
    build: &mut impl FnMut() -> (PluginEditor, Arc<P>),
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
        if let Some(fail) = replay_for_failure(build, cand)
            && fail.kind == target_kind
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
        minimal_steps: current,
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
        if driver.advance(FRAME_DT).is_none() {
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

fn list_row_bucket(id: Id) -> Option<String> {
    let s = id.as_str();
    if !s.bytes().any(|b| b.is_ascii_digit()) {
        return None;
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
            let path = base.join(format!("moose-morf-ui-contract-{pid}-{n}-{nanos}"));
            match std::fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "failed to create unique ui_contract sandbox directory",
        ))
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
    let mut cmd = Command::new(exe);
    cmd.args(["--exact", &test_name, "--nocapture"])
        .env(CHILD_ENV, "1")
        .env(DIAGNOSTICS_DISABLE_ENV, "1")
        .env("HOME", &sandbox.0)
        .env("XDG_CONFIG_HOME", &sandbox.0)
        .env("XDG_DATA_HOME", &sandbox.0)
        .env("XDG_CACHE_HOME", &sandbox.0)
        .env("XDG_STATE_HOME", &sandbox.0)
        .env("APPDATA", &sandbox.0)
        .env("LOCALAPPDATA", &sandbox.0)
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    run_sandboxed_child(cmd, &test_name, timeout);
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
        assert!(std::env::var_os("DISPLAY").is_none());
        assert!(std::env::var_os("WAYLAND_DISPLAY").is_none());
        assert!(std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none());
        let home = std::env::var("HOME").expect("sandbox HOME set");
        assert!(
            home.contains("moose-morf-ui-contract-"),
            "HOME must point to isolated temp sandbox, got {home}"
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

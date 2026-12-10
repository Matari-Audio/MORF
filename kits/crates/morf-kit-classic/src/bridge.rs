//! A Classic editor's link to its plugin's params: a control bound to a param reads the host's
//! normalized value, and the control's gesture reaches the host as `begin_edit`, `set_param`*,
//! `end_edit`, bracketed from the frame's `Edit`s exactly as MORF 1's bridge did.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use moose_core::editor::PluginContext;
use moose_params::Params;
use morf::prelude::{Edit, El, Id, IntoEl, Ui};

/// The widget id a param-bound control takes: `param-<id>`.
pub fn widget_id(param: impl Into<u32>) -> Id {
    Id::from(format!("param-{}", param.into()))
}

/// The editor's side of the plugin's params.
pub struct Bridge<S: ?Sized = dyn Params> {
    params: Arc<S>,
    context: Option<PluginContext<S>>,
    /// Gestures begun and not yet ended.
    open: HashSet<u32>,
    /// Values sent but not yet visible in the store (no host attached, or a host that applies
    /// later): what the next build shows.
    pending: HashMap<u32, f64>,
    /// Params bound in this build.
    bound: Vec<u32>,
}

impl<S: ?Sized> std::fmt::Debug for Bridge<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Bridge")
            .field("open", &self.open)
            .finish_non_exhaustive()
    }
}

impl<S: Params + ?Sized> Bridge<S> {
    /// A bridge over `params`; without a context, gestures stay local (headless tests, captures).
    pub fn new(params: Arc<S>) -> Self {
        Self {
            params,
            context: None,
            open: HashSet::new(),
            pending: HashMap::new(),
            bound: Vec::new(),
        }
    }
    /// Gestures go to `context`.
    pub fn with_context<Q: ?Sized>(mut self, context: Option<PluginContext<Q>>) -> Self {
        self.context = context.map(|c| c.with_params(Arc::clone(&self.params)));
        self
    }
    /// The host context, when attached.
    pub fn context(&self) -> Option<&PluginContext<S>> {
        self.context.as_ref()
    }
    /// Attaches a host context (MORF 1's `Bridge::attach`).
    pub fn attach<Q: ?Sized>(&mut self, context: PluginContext<Q>) {
        self.context = Some(context.with_params(Arc::clone(&self.params)));
    }
    /// Ends open gestures and detaches the host context.
    pub fn detach(&mut self) {
        self.end_all();
        self.context = None;
    }
    /// Closes the bridge on editor teardown (MORF 1's `Bridge::close`).
    pub fn close(&mut self) {
        self.detach();
    }
    /// The plugin's params.
    pub fn params(&self) -> &Arc<S> {
        &self.params
    }
    /// The host's normalized value of `param` (or the value a gesture just sent).
    pub fn value(&self, param: impl Into<u32>) -> f64 {
        let id = param.into();
        self.pending
            .get(&id)
            .copied()
            .or_else(|| self.params.get_normalized(id))
            .unwrap_or(0.0)
    }
    /// A meter the audio thread published, `0.0` while closed (MORF 1's `Bridge::meter`).
    pub fn meter(&self, id: impl Into<u32>) -> f32 {
        self.context.as_ref().map_or(0.0, |c| c.get_meter(id))
    }
    /// `param`'s value as the param formats it, unit included.
    pub fn text(&self, param: impl Into<u32>) -> String {
        let id = param.into();
        let plain = self
            .params
            .param_infos()
            .iter()
            .find(|i| i.id == id)
            .map(|i| i.range.denormalize(self.value(id)));
        plain
            .and_then(|v| self.params.format_value(id, v))
            .unwrap_or_default()
    }
    /// A control bound to `param` under [`widget_id`]: `control` gets the normalized value to
    /// edit in place.
    pub fn bind<R: IntoEl>(
        &mut self,
        ui: &mut Ui,
        param: impl Into<u32>,
        control: impl FnOnce(&mut Ui, Id, &mut f64) -> R,
    ) -> El {
        let id = param.into();
        self.bind_as(ui, id, widget_id(id), control)
    }
    /// [`Self::bind`] under the widget id `widget`, for a second control on one param.
    pub fn bind_as<R: IntoEl>(
        &mut self,
        ui: &mut Ui,
        param: impl Into<u32>,
        widget: Id,
        control: impl FnOnce(&mut Ui, Id, &mut f64) -> R,
    ) -> El {
        let id = param.into();
        self.bound.push(id);
        let edits: Vec<Edit> = ui
            .edits()
            .iter()
            .filter(|(k, _)| k == widget.as_str())
            .map(|(_, e)| *e)
            .collect();
        let last = |e: Edit| edits.iter().rposition(|x| *x == e);
        if last(Edit::Begin).is_some() && self.open.insert(id) {
            self.host(|c| c.begin_edit(id));
        }
        let before = self.value(id);
        let mut value = before;
        let el = control(ui, widget, &mut value).into_el();
        if (value - before).abs() > f64::EPSILON {
            let value = value.clamp(0.0, 1.0);
            let opened = self.open.contains(&id);
            self.host(|c| {
                if !opened {
                    c.begin_edit(id);
                }
                c.set_param(id, value);
                if !opened {
                    c.end_edit(id);
                }
            });
            self.pending.insert(id, value);
        }
        let ended = match (last(Edit::End), last(Edit::Begin)) {
            (Some(end), Some(begin)) => end > begin,
            (Some(_), None) => true,
            _ => false,
        };
        if ended && self.open.remove(&id) {
            self.host(|c| c.end_edit(id));
        }
        el
    }
    /// A bool param bound to a control that edits a `bool`.
    pub fn bind_bool<R: IntoEl>(
        &mut self,
        ui: &mut Ui,
        param: impl Into<u32>,
        control: impl FnOnce(&mut Ui, Id, &mut bool) -> R,
    ) -> El {
        self.bind(ui, param, |ui, id, v| {
            let mut on = *v >= 0.5;
            let el = control(ui, id, &mut on);
            *v = if on { 1.0 } else { 0.0 };
            el
        })
    }
    /// Ends the build: drops pending values the store now shows, and ends gestures on params no
    /// control bound this build (their control went away mid-drag).
    pub fn end_unbound(&mut self) {
        let params = Arc::clone(&self.params);
        self.pending.retain(|id, v| {
            params
                .get_normalized(*id)
                .is_none_or(|s| (s - *v).abs() > 1e-9)
        });
        let bound: HashSet<u32> = self.bound.drain(..).collect();
        let stale: Vec<u32> = self.open.extract_if(|id| !bound.contains(id)).collect();
        stale
            .into_iter()
            .for_each(|id| self.host(|c| c.end_edit(id)));
    }
    /// Ends every open gesture (the editor closed or cancelled).
    pub fn end_all(&mut self) {
        let open: Vec<u32> = self.open.drain().collect();
        open.into_iter()
            .for_each(|id| self.host(|c| c.end_edit(id)));
    }
    /// `f` with the host, when one is attached.
    fn host(&self, f: impl FnOnce(&PluginContext<S>)) {
        if let Some(c) = &self.context {
            f(c);
        }
    }
    /// Every param's normalized value, to tell a host change from no change.
    pub(crate) fn snapshot(&self, out: &mut Vec<f64>) {
        out.clear();
        out.extend(
            self.params
                .param_infos()
                .iter()
                .map(|i| self.params.get_normalized(i.id).unwrap_or(0.0)),
        );
    }
}

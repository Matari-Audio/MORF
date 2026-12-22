//! One of a few named things, over the model's own type instead of an index.

use morf::Ui;
use morf::prelude::{El, Id};
use morf_kit::{Response, Tokens, Value, commit};

use crate::button::{segmented, segmented_with_ids};

/// One option of a [`Choice`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub struct ChoiceOption {
    label: String,
    marked: bool,
    id: Option<Id>,
}

pub fn option(label: impl Into<String>) -> ChoiceOption {
    ChoiceOption {
        label: label.into(),
        marked: false,
        id: None,
    }
}

impl ChoiceOption {
    /// A dot beside the label: a page with edits, a slot in use.
    pub fn marked(mut self, marked: bool) -> Self {
        self.marked = marked;
        self
    }
    /// Overrides this option's element id (defaults to `"{choice_id}:{i}"`).
    pub fn id(mut self, id: impl Into<Id>) -> Self {
        self.id = Some(id.into());
        self
    }
}

type Hook<'a, T> = Box<dyn FnOnce(&T) + 'a>;

/// Builds a strip of options; see [`choice`].
#[must_use]
pub struct Choice<'a, T> {
    id: Id,
    current: T,
    pick: Hook<'a, T>,
    on_commit: Option<Hook<'a, T>>,
    options: Vec<(T, ChoiceOption)>,
    tabs: bool,
    neutral: bool,
    fill: bool,
}

impl<T: std::fmt::Debug> std::fmt::Debug for Choice<'_, T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Choice")
            .field("id", &self.id)
            .field("current", &self.current)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

/// Picks one value of `model`'s own type.
///
/// ```
/// # use morf::prelude::{El, Ui};
/// # use morf_kit::Tokens;
/// use morf_kit_controls::{choice, option};
/// #[derive(Clone, Copy, PartialEq)]
/// enum Page { Osc, Fx }
/// # fn view(ui: &mut Ui, t: &Tokens, page: &mut Page, used: &dyn Fn(Page) -> bool) -> El {
/// choice("page", page)
///     .each([(Page::Osc, "Osc"), (Page::Fx, "FX")], |page, name| option(name).marked(used(*page)))
///     .tabs()
///     .el(ui, t)
/// # }
/// ```
///
/// Option `i` has the id `"{id}:{i}"`. A model no option matches lights none.
pub fn choice<'a, T: Clone + PartialEq>(id: impl Into<Id>, model: &'a mut T) -> Choice<'a, T> {
    Choice {
        id: id.into(),
        current: model.clone(),
        pick: Box::new(move |next| model.clone_from(next)),
        on_commit: None,
        options: Vec::new(),
        tabs: false,
        neutral: true,
        fill: false,
    }
}

/// [`choice`] over a stepped [`Value`], whose options are its steps in order. A pick is one whole
/// gesture.
pub fn choice_value<'a, V: Value + 'a>(mut v: V) -> Choice<'a, usize> {
    let last = v.steps().max(1) as f64;
    Choice {
        id: v.hit_id(),
        current: (v.norm() * last).round() as usize,
        pick: Box::new(move |step| commit(&mut v, *step as f64 / last)),
        on_commit: None,
        options: Vec::new(),
        tabs: false,
        neutral: true,
        fill: false,
    }
}

impl Choice<'_, usize> {
    /// The options `0, 1, 2…` by name.
    pub fn labels<L: Into<String>>(self, labels: impl IntoIterator<Item = L>) -> Self {
        self.options(labels.into_iter().enumerate())
    }
}

impl<'a, T: Clone + PartialEq> Choice<'a, T> {
    pub fn options<L: Into<String>>(self, items: impl IntoIterator<Item = (T, L)>) -> Self {
        self.each(items, |_, label| option(label))
    }
    /// One option per item, as `show` describes it.
    pub fn each<L>(
        mut self,
        items: impl IntoIterator<Item = (T, L)>,
        mut show: impl FnMut(&T, L) -> ChoiceOption,
    ) -> Self {
        self.options.extend(items.into_iter().map(|(value, label)| {
            let shown = show(&value, label);
            (value, shown)
        }));
        self
    }
    /// Draws a tab strip in place of a pill.
    pub fn tabs(mut self) -> Self {
        self.tabs = true;
        self
    }
    /// Uses a calm neutral high-contrast selected surface instead of `Tone::Accent`.
    pub fn neutral(mut self) -> Self {
        self.neutral = true;
        self
    }
    /// Opts into `Tone::Accent` selection highlight for live signals or primary choices.
    pub fn accent(mut self) -> Self {
        self.neutral = false;
        self
    }
    /// Spans the parent's width; the options share it equally.
    pub fn fill(mut self) -> Self {
        self.fill = true;
        self
    }
    /// Runs once per pick, after the model has it.
    pub fn on_commit(mut self, f: impl FnOnce(&T) + 'a) -> Self {
        self.on_commit = Some(Box::new(f));
        self
    }

    pub fn el(self, ui: &mut Ui, t: &Tokens) -> El {
        self.show(ui, t).el
    }

    /// `changed` and `submitted` are both a pick of another option.
    pub fn show(self, ui: &mut Ui, t: &Tokens) -> Response {
        let labels: Vec<&str> = self.options.iter().map(|(_, o)| o.label.as_str()).collect();
        let at = self.options.iter().position(|(v, _)| *v == self.current);
        let mut selected = at.unwrap_or(usize::MAX);
        let mut strip = if self.options.iter().any(|(_, o)| o.id.is_some()) {
            let ids = self
                .options
                .iter()
                .enumerate()
                .map(|(i, (_, o))| o.id.unwrap_or_else(|| morf_kit::part_id(self.id, i)))
                .collect();
            segmented_with_ids(ui, t, self.id.as_str(), &mut selected, &labels, ids)
        } else {
            segmented(ui, t, self.id.as_str(), &mut selected, &labels)
        };
        if self.options.iter().any(|(_, o)| o.marked) {
            strip = strip.marks(self.options.iter().map(|(_, o)| o.marked).collect());
        }
        if self.tabs {
            strip = strip.tabs();
        }
        if self.neutral {
            strip = strip.neutral();
        } else {
            strip = strip.accent();
        }
        if self.fill {
            strip = strip.fill();
        }
        let el = strip.el();
        let picked = self.options.get(selected).filter(|_| at != Some(selected));
        if let Some((value, _)) = picked {
            (self.pick)(value);
            if let Some(done) = self.on_commit {
                done(value);
            }
        }
        Response {
            changed: picked.is_some(),
            submitted: picked.is_some(),
            el,
        }
    }
}

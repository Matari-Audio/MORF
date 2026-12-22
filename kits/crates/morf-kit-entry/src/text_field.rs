//! One line of text with its box, picture and button, and a rule for when it counts as entered.

use morf::Ui;
use morf::prelude::{A11y, Align, Cursor, El, Id, row};
use morf_kit::plane::{self, Emphasis, Role, State};
use morf_kit::{Face, Mark, Response, Tokens, Tone, Type, activated, hover};

use crate::{EntryOpts, entry};

/// Seconds without typing before a [`Commit::Settled`] field commits.
const SETTLE_S: f64 = 0.6;

/// When typed text counts as entered. The model always holds what is typed; this decides when
/// [`TextField::on_commit`] and [`Response::submitted`] fire. Leaving the field always commits an
/// edit, and Escape puts the old text back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Commit {
    /// On Enter or on leaving: a name, a path.
    #[default]
    Submit,
    /// Also once the typing rests: a search that costs something.
    Settled,
    /// On every edit: a filter over a short list.
    Immediate,
}

#[derive(Debug, Default)]
struct FieldState {
    /// The text last committed, known while the field is in use.
    committed: Option<String>,
    /// When the edit not yet committed was made.
    edited_at: Option<f64>,
}

type OnText<'a> = Box<dyn FnOnce(&str) + 'a>;

struct Action<'a> {
    mark: Mark,
    tip: String,
    run: Box<dyn FnOnce(&mut String) + 'a>,
}

/// Builds a text field; see [`text_field`].
#[must_use]
pub struct TextField<'a> {
    id: Id,
    text: &'a mut String,
    opts: EntryOpts,
    name: Option<String>,
    icon: Option<Mark>,
    commit: Commit,
    action: Option<Action<'a>>,
    on_commit: Option<OnText<'a>>,
}

impl std::fmt::Debug for TextField<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextField")
            .field("id", &self.id)
            .field("opts", &self.opts)
            .field("commit", &self.commit)
            .finish_non_exhaustive()
    }
}

/// A boxed one-line entry for `text`.
///
/// ```
/// # use morf::prelude::{El, Ui};
/// # use morf_kit::{Symbol, Tokens};
/// use morf_kit_entry::{Commit, text_field};
/// # fn view(ui: &mut Ui, t: &Tokens, query: &mut String, mut search: impl FnMut(&str)) -> El {
/// text_field("search", query)
///     .placeholder("Search")
///     .commit(Commit::Settled)
///     .action(Symbol::Cross, "Clear", String::clear)
///     .on_commit(|q| search(q))
///     .el(ui, t)
/// # }
/// ```
///
/// The entry has the id itself and its button `"{id}::action"`.
pub fn text_field<'a>(id: impl Into<Id>, text: &'a mut String) -> TextField<'a> {
    TextField {
        id: id.into(),
        text,
        opts: EntryOpts {
            bare: true,
            ..EntryOpts::default()
        },
        name: None,
        icon: None,
        commit: Commit::default(),
        action: None,
        on_commit: None,
    }
}

impl<'a> TextField<'a> {
    /// Shown while empty, and spoken as the name when there is no [`Self::label`].
    pub fn placeholder(mut self, s: impl Into<String>) -> Self {
        self.opts.placeholder = s.into();
        self
    }
    /// The accessible name.
    pub fn label(mut self, s: impl Into<String>) -> Self {
        self.name = Some(s.into());
        self
    }
    /// Shows dots, and never copies.
    pub fn secret(mut self) -> Self {
        self.opts.secret = true;
        self
    }
    pub fn max_len(mut self, chars: usize) -> Self {
        self.opts.max_len = Some(chars);
        self
    }
    pub fn font(mut self, face: Face, ty: Type) -> Self {
        (self.opts.face, self.opts.ty) = (face, ty);
        self
    }
    /// A picture before the text.
    pub fn icon(mut self, mark: impl Into<Mark>) -> Self {
        self.icon = Some(mark.into());
        self
    }
    pub fn commit(mut self, when: Commit) -> Self {
        self.commit = when;
        self
    }
    /// A button at the end. What `run` does to the text is committed at once.
    pub fn action(
        mut self,
        mark: impl Into<Mark>,
        tip: impl Into<String>,
        run: impl FnOnce(&mut String) + 'a,
    ) -> Self {
        self.action = Some(Action {
            mark: mark.into(),
            tip: tip.into(),
            run: Box::new(run),
        });
        self
    }
    pub fn on_commit(mut self, f: impl FnOnce(&str) + 'a) -> Self {
        self.on_commit = Some(Box::new(f));
        self
    }

    pub fn el(self, ui: &mut Ui, t: &Tokens) -> El {
        self.show(ui, t).el
    }

    /// `changed` is an edit this frame, `submitted` a commit.
    pub fn show(self, ui: &mut Ui, t: &Tokens) -> Response {
        let (id, text) = (self.id, self.text);
        let in_use = ui.focused(id);
        let mut state = std::mem::take(ui.local::<FieldState>(id));
        if in_use && state.committed.is_none() {
            state.committed = Some(text.clone());
        }

        let (mut ran, mut button) = (false, None);
        if let Some(Action { mark, tip, run }) = self.action {
            let part = id.join("action");
            if activated(ui, part) {
                let before = text.clone();
                run(text);
                ran = *text != before;
            }
            button = Some(icon_button(ui, t, part, mark, tip));
        }

        let entered = entry(ui, t, id.as_str(), text, &self.opts);
        let changed = entered.changed || ran;
        let now = ui.clock_s();
        if changed {
            state.edited_at = Some(now);
        }
        let due = state.edited_at.is_some_and(|at| {
            ran || !ui.focused(id)
                || match self.commit {
                    Commit::Submit => false,
                    Commit::Settled => now - at >= SETTLE_S,
                    Commit::Immediate => true,
                }
        });
        let submitted =
            entered.submitted || due && (ran || state.committed.as_ref() != Some(&*text));
        if entered.submitted || due {
            state.edited_at = None;
            state.committed = Some(text.clone());
        }
        if state.edited_at.is_none() && !ui.focused(id) {
            state.committed = None;
        } else if state.edited_at.is_some() && self.commit == Commit::Settled {
            ui.request_frame();
        }
        *ui.local::<FieldState>(id) = state;
        if submitted && let Some(f) = self.on_commit {
            f(text);
        }

        let mut el = entered.el;
        if let Some(name) = self.name {
            el = el.a11y(A11y::new(name, "textbox"));
        }
        let mut parts = Vec::with_capacity(3);
        parts.extend(self.icon.map(|mark| mark.el(t, t.tone(Tone::Dim))));
        parts.push(el.grow(1.0).min_w(0.0));
        parts.extend(button);
        Response {
            changed,
            submitted,
            el: boxed(ui, t, id, parts),
        }
    }
}

fn boxed(ui: &Ui, t: &Tokens, id: Id, parts: Vec<El>) -> El {
    let state = State::interactive(ui.hovered(id), false, ui.focused(id), false);
    let surf = plane::surface(
        t,
        Role::Field,
        Role::Canvas,
        Emphasis::Tonal,
        state,
        0.0,
        0.0,
    );
    let row = row(parts)
        .gap(t.space.xxs)
        .align(Align::Center)
        .h(t.size.control)
        .pad((t.space.xs, 0.0));
    plane::apply(row, &surf)
}

fn icon_button(ui: &mut Ui, t: &Tokens, id: Id, mark: Mark, tip: String) -> El {
    let h = hover(ui, t, id);
    let state = State::interactive(h > 0.0, false, ui.focus_visible(id), false);
    let surf = plane::surface(
        t,
        Role::Control,
        Role::Field,
        Emphasis::Quiet,
        state,
        h,
        0.0,
    );
    let ink = t.tone(Tone::Dim).mix(surf.ink, h);
    plane::apply(
        row([mark.el(t, ink)]).center().pad(t.space.hair).fixed(),
        &surf,
    )
    .a11y(A11y::new(tip.as_str(), "button"))
    .tip(tip)
    .cursor(Cursor::Pointer)
    .focusable()
    .id(id)
}

//! The transaction every value-changing behaviour speaks.

/// One step of a change to a `T`. Each `Begin` is closed by exactly one `Commit` or `Cancel`.
///
/// An undo history needs only the closed, real changes:
///
/// ```ignore
/// for (before, after) in action.commits() {
///     history.record(param, *before, *after);
/// }
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Edit<T> {
    /// A change opens; `before` is the value it can return to.
    Begin { before: T },
    /// The live value changed. Every value a `Commit` keeps was previewed first.
    Preview { value: T },
    /// The change is kept. `before == after` when the gesture moved nothing.
    Commit { before: T, after: T },
    /// The change is dropped and the value is `restore` again.
    Cancel { restore: T },
}

impl<T> Edit<T> {
    /// The value the model holds after this step.
    #[must_use]
    pub const fn value(&self) -> &T {
        match self {
            Self::Begin { before } => before,
            Self::Preview { value } => value,
            Self::Commit { after, .. } => after,
            Self::Cancel { restore } => restore,
        }
    }

    /// Whether this step closes its transaction.
    #[must_use]
    pub const fn closes(&self) -> bool {
        matches!(self, Self::Commit { .. } | Self::Cancel { .. })
    }

    /// The same step over another type: view units to model units, a value to a message.
    #[must_use]
    pub fn map<U>(self, mut f: impl FnMut(T) -> U) -> Edit<U> {
        match self {
            Self::Begin { before } => Edit::Begin { before: f(before) },
            Self::Preview { value } => Edit::Preview { value: f(value) },
            Self::Commit { before, after } => Edit::Commit {
                before: f(before),
                after: f(after),
            },
            Self::Cancel { restore } => Edit::Cancel {
                restore: f(restore),
            },
        }
    }
}

impl<T: PartialEq> Edit<T> {
    /// `(before, after)` of a commit that changed something: one undo step.
    #[must_use]
    pub fn committed(&self) -> Option<(&T, &T)> {
        match self {
            Self::Commit { before, after } if before != after => Some((before, after)),
            _ => None,
        }
    }
}

impl<T: Clone> Edit<T> {
    /// Replays this step onto another copy of the model.
    pub fn apply(&self, model: &mut T) {
        model.clone_from(self.value());
    }
}

/// The open half of an [`Edit`] transaction. Behaviours change values only through this, which is
/// what makes an unbalanced `Begin` impossible. Every method is total: closing or previewing with
/// nothing open does nothing, and a second `begin` first commits the value on screen.
#[derive(Debug, Clone, PartialEq)]
pub struct Tx<T>(Option<(T, T)>);

impl<T> Default for Tx<T> {
    fn default() -> Self {
        Self(None)
    }
}

impl<T: Clone + PartialEq> Tx<T> {
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.0.is_some()
    }

    /// The value from before the open transaction.
    #[must_use]
    pub fn before(&self) -> Option<&T> {
        self.0.as_ref().map(|(before, _)| before)
    }

    /// The live value of the open transaction.
    #[must_use]
    pub fn live(&self) -> Option<&T> {
        self.0.as_ref().map(|(_, live)| live)
    }

    pub fn begin(&mut self, before: T, out: &mut Vec<Edit<T>>) {
        self.commit(out);
        self.0 = Some((before.clone(), before.clone()));
        out.push(Edit::Begin { before });
    }

    /// Moves the live value and `model` to `next`; silent when it is already there.
    pub fn preview(&mut self, model: &mut T, next: T, out: &mut Vec<Edit<T>>) {
        if let Some((_, live)) = &mut self.0
            && *live != next
        {
            live.clone_from(&next);
            model.clone_from(&next);
            out.push(Edit::Preview { value: next });
        }
    }

    pub fn commit(&mut self, out: &mut Vec<Edit<T>>) {
        if let Some((before, after)) = self.0.take() {
            out.push(Edit::Commit { before, after });
        }
    }

    /// Puts the exact `before` value back into `model`.
    pub fn cancel(&mut self, model: &mut T, out: &mut Vec<Edit<T>>) {
        if let Some((restore, _)) = self.0.take() {
            model.clone_from(&restore);
            out.push(Edit::Cancel { restore });
        }
    }

    /// A whole transaction at once: a key step, a wheel notch, a reset.
    pub fn step(&mut self, model: &mut T, next: T, out: &mut Vec<Edit<T>>) {
        self.commit(out);
        let before = model.clone();
        model.clone_from(&next);
        out.push(Edit::Begin {
            before: before.clone(),
        });
        out.push(Edit::Preview {
            value: next.clone(),
        });
        out.push(Edit::Commit {
            before,
            after: next,
        });
    }
}

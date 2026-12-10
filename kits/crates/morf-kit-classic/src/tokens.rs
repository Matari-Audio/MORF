//! Classic sizes where MORF 1's values differ from morf-next's: spacing `L` = 18 and `Xl` = 28
//! (morf-next: 16 and 24), and the type scale (title 18, body 13, caption 11).

use morf::prelude::{El, Len, Padding, PxVal};

/// A Classic spacing step; also a control size (`knob(..).size(Xl)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Space {
    Xs,
    S,
    #[default]
    M,
    L,
    Xl,
}

pub use Space::{L, M, S, Xl, Xs};

impl Space {
    /// The step in px.
    pub const fn px(self) -> f32 {
        match self {
            Self::Xs => 4.0,
            Self::S => 8.0,
            Self::M => 12.0,
            Self::L => 18.0,
            Self::Xl => 28.0,
        }
    }
    /// A control's size in `Theme::control` units.
    pub const fn control_steps(self) -> f64 {
        match self {
            Self::Xs => 6.0,
            Self::S => 8.0,
            Self::M => 10.0,
            Self::L => 12.0,
            Self::Xl => 14.0,
        }
    }
}

impl From<Space> for PxVal {
    fn from(s: Space) -> Self {
        Self(s.px())
    }
}
impl From<Space> for Len {
    fn from(s: Space) -> Self {
        Self::Px(s.px())
    }
}
impl From<Space> for Padding {
    fn from(s: Space) -> Self {
        Self::all(s.px())
    }
}

/// Classic type scale.
pub const TITLE: f32 = 18.0;
pub const BODY: f32 = 13.0;
pub const CAPTION: f32 = 11.0;

/// Body text in the Classic size.
pub fn text(s: impl Into<std::sync::Arc<str>>) -> El {
    let s: std::sync::Arc<str> = s.into();
    morf::prelude::text(s.as_ref()).text_size(BODY)
}
/// A heading.
pub fn title(s: impl Into<std::sync::Arc<str>>) -> El {
    let s: std::sync::Arc<str> = s.into();
    morf::prelude::text(s.as_ref()).text_size(TITLE)
}
/// Body text (MORF 1's `body`, the same as [`text`]).
pub use self::text as body;
/// A footnote: small text in the ink that reads on what it sits on.
pub fn caption(s: impl Into<std::sync::Arc<str>>) -> El {
    let s: std::sync::Arc<str> = s.into();
    morf::prelude::text(s.as_ref()).text_size(CAPTION)
}

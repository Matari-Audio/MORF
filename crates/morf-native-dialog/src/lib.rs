#![forbid(unsafe_code)]
//! Native OS file dialog abstraction for MORF.
//!
//! Provides:
//! - Portable request/filter/result descriptors ([`DialogRequest`], [`DialogKind`],
//!   [`DialogFilter`], [`DialogResult`]).
//! - Non-blocking single-active-dialog UI slot ([`DialogSlot`]) and plugin-instance
//!   lifecycle runtime ([`DialogRuntime`], [`DialogSession`], [`PendingDialog`],
//!   [`DialogCancel`], [`run_blocking`]).
//! - On Linux with feature `xdg-portal`, direct XDG Desktop Portal D-Bus integration
//!   (`DialogService`, `DialogJob`, `CancelHandle`, `DialogWindow`,
//!   `DialogWindows`).

use std::path::PathBuf;

/// Errors available before opening a dialog, and failures reported by its backend.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DialogError {
    InvalidX11Parent,
    InvalidWaylandParent,
    Backend(String),
}
impl std::fmt::Display for DialogError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidX11Parent => "File picker parent has no X11 window",
            Self::InvalidWaylandParent => "File picker parent has no exported Wayland handle",
            Self::Backend(message) => message,
        })
    }
}
impl std::error::Error for DialogError {}

impl Parent {
    /// Validate the copied identity before scheduling any asynchronous work.
    pub fn identifier(&self) -> Result<String, DialogError> {
        match self {
            Self::X11(0) => Err(DialogError::InvalidX11Parent),
            Self::X11(window) => Ok(format!("x11:{window:x}")),
            Self::Wayland(handle) if handle.trim().is_empty() || handle.contains('\0') => {
                Err(DialogError::InvalidWaylandParent)
            }
            Self::Wayland(handle) => Ok(format!("wayland:{handle}")),
        }
    }
}

/// A copied portal identity, never a borrowed native window/display pointer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Parent {
    X11(u32),
    /// An already exported xdg-foreign handle. Its GUI owner keeps the export
    /// alive until the request finishes or is cancelled.
    Wayland(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DialogKind {
    OpenFile { multiple: bool },
    SaveFile { file_name: Option<String> },
    PickFolder { multiple: bool },
}

/// File extensions without a leading dot, e.g. `wav`, `json`, or `*`.
/// An empty extension list offers no filter; these are not MIME types.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DialogFilter {
    pub name: String,
    pub extensions: Vec<String>,
}

impl DialogFilter {
    /// Construct a file filter from a display name and extension list.
    #[must_use]
    pub fn new(
        name: impl Into<String>,
        extensions: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self {
            name: name.into(),
            extensions: extensions.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DialogRequest {
    pub parent: Option<Parent>,
    pub title: String,
    pub kind: DialogKind,
    pub directory: Option<PathBuf>,
    pub filters: Vec<DialogFilter>,
}

impl DialogRequest {
    fn new(title: impl Into<String>, kind: DialogKind) -> Self {
        Self {
            parent: None,
            title: title.into(),
            kind,
            directory: None,
            filters: Vec::new(),
        }
    }

    /// Single-file open dialog.
    #[must_use]
    pub fn open_file(title: impl Into<String>) -> Self {
        Self::new(title, DialogKind::OpenFile { multiple: false })
    }

    /// Multi-file open dialog.
    #[must_use]
    pub fn open_files(title: impl Into<String>) -> Self {
        Self::new(title, DialogKind::OpenFile { multiple: true })
    }

    /// Save-file dialog with optional suggested file name.
    #[must_use]
    pub fn save_file(title: impl Into<String>, file_name: Option<impl Into<String>>) -> Self {
        Self::new(
            title,
            DialogKind::SaveFile {
                file_name: file_name.map(Into::into),
            },
        )
    }

    /// Single-folder picker dialog.
    #[must_use]
    pub fn pick_folder(title: impl Into<String>) -> Self {
        Self::new(title, DialogKind::PickFolder { multiple: false })
    }

    /// Set the initial directory for the dialog.
    #[must_use]
    pub fn with_directory(mut self, directory: impl Into<PathBuf>) -> Self {
        self.directory = Some(directory.into());
        self
    }

    /// Set the optional initial directory for the dialog.
    #[must_use]
    pub fn with_optional_directory(mut self, directory: Option<PathBuf>) -> Self {
        self.directory = directory;
        self
    }

    /// Append one file extension filter.
    #[must_use]
    pub fn with_filter(
        mut self,
        name: impl Into<String>,
        extensions: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.filters.push(DialogFilter::new(name, extensions));
        self
    }

    /// Replace all filters on the request.
    #[must_use]
    pub fn with_filters(mut self, filters: Vec<DialogFilter>) -> Self {
        self.filters = filters;
        self
    }

    /// Set the optional copied portal parent handle.
    #[must_use]
    pub fn with_parent(mut self, parent: Option<Parent>) -> Self {
        self.parent = parent;
        self
    }
}

/// `Ok(None)` is cancellation; transport/backend/invalid-response errors are
/// `Err`. The caller reads or writes the selected paths itself.
pub type DialogResult = Result<Option<Vec<PathBuf>>, String>;

#[cfg(all(target_os = "linux", feature = "xdg-portal"))]
mod portal;
#[cfg(all(target_os = "linux", feature = "xdg-portal"))]
pub use portal::{CancelHandle, DialogJob, DialogService};

pub mod runtime;
pub use runtime::{
    DEFAULT_SHUTDOWN_GRACE, DialogCancel, DialogRuntime, DialogSession, DialogSlot,
    DialogSlotError, PendingDialog, PendingParts, run_blocking, run_blocking_single,
};
#[cfg(all(target_os = "linux", feature = "xdg-portal"))]
pub use runtime::{DialogWindow, DialogWindows};

#[test]
fn parent_identity_is_validated_before_dispatch() {
    assert_eq!(Parent::X11(42).identifier().expect("valid XID"), "x11:2a");
    assert_eq!(
        Parent::X11(0).identifier(),
        Err(DialogError::InvalidX11Parent)
    );
    assert_eq!(
        Parent::Wayland("a\0b".into()).identifier(),
        Err(DialogError::InvalidWaylandParent)
    );
}

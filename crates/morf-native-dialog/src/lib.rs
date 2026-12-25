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
//!   ([`DialogService`], [`DialogJob`], [`CancelHandle`], [`DialogWindow`],
//!   [`DialogWindows`]).

use std::path::PathBuf;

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
    /// Single-file open dialog.
    #[must_use]
    pub fn open_file(title: impl Into<String>) -> Self {
        Self {
            parent: None,
            title: title.into(),
            kind: DialogKind::OpenFile { multiple: false },
            directory: None,
            filters: Vec::new(),
        }
    }

    /// Multi-file open dialog.
    #[must_use]
    pub fn open_files(title: impl Into<String>) -> Self {
        Self {
            parent: None,
            title: title.into(),
            kind: DialogKind::OpenFile { multiple: true },
            directory: None,
            filters: Vec::new(),
        }
    }

    /// Save-file dialog with optional suggested file name.
    #[must_use]
    pub fn save_file(title: impl Into<String>, file_name: Option<impl Into<String>>) -> Self {
        Self {
            parent: None,
            title: title.into(),
            kind: DialogKind::SaveFile {
                file_name: file_name.map(Into::into),
            },
            directory: None,
            filters: Vec::new(),
        }
    }

    /// Single-folder picker dialog.
    #[must_use]
    pub fn pick_folder(title: impl Into<String>) -> Self {
        Self {
            parent: None,
            title: title.into(),
            kind: DialogKind::PickFolder { multiple: false },
            directory: None,
            filters: Vec::new(),
        }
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
    DialogSlotError, PendingDialog, PendingParts, run_blocking,
};
#[cfg(all(target_os = "linux", feature = "xdg-portal"))]
pub use runtime::{DialogWindow, DialogWindows};

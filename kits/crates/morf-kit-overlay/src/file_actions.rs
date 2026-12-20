//! Standard file-path context menu actions (`Reveal in …`, `Copy Path`) with platform-idiomatic
//! wording and index resolution for preset and library browsers.

use std::path::Path;

use morf::Ui;
use morf::prelude::El;
use morf_kit::Tokens;

use crate::menu;

/// Standard file-system context menu actions for file-backed preset or library rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FilePathAction {
    /// Reveal or highlight the file or directory in the operating system's file manager.
    RevealInFileManager,
    /// Copy the file path to the system clipboard.
    CopyPath,
}

impl FilePathAction {
    /// Platform-idiomatic label for this action on the current target OS:
    /// - macOS: `"Reveal in Finder"`
    /// - Windows: `"Show in Explorer"`
    /// - Linux / other: `"Reveal in File Manager"`
    /// - [`Self::CopyPath`]: `"Copy Path"`
    #[must_use]
    pub const fn label(self) -> &'static str {
        self.label_for_os(std::env::consts::OS)
    }

    /// Platform-idiomatic label for a specific `std::env::consts::OS` value (`"macos"`,
    /// `"windows"`, or any Unix / other OS).
    #[must_use]
    pub const fn label_for_os(self, target_os: &str) -> &'static str {
        match self {
            Self::RevealInFileManager => match target_os.as_bytes() {
                b"macos" => "Reveal in Finder",
                b"windows" => "Show in Explorer",
                _ => "Reveal in File Manager",
            },
            Self::CopyPath => "Copy Path",
        }
    }
}

/// Configurable builder for standard file-path context menu entries.
///
/// Produces consistent ordering, platform-native labels, and index-to-[`FilePathAction`]
/// resolution whether rendered standalone via [`file_path_menu`] or appended to an existing
/// context menu via [`Self::append_labels`] and [`Self::resolve_offset`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FilePathMenuActions {
    include_reveal: bool,
    include_copy_path: bool,
}

impl Default for FilePathMenuActions {
    fn default() -> Self {
        Self::all()
    }
}

impl FilePathMenuActions {
    /// Builder with both standard actions enabled (`Reveal in …`, `Copy Path`).
    #[must_use]
    pub const fn all() -> Self {
        Self {
            include_reveal: true,
            include_copy_path: true,
        }
    }

    /// Empty builder containing no actions (e.g. for virtual / in-memory items with no path).
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            include_reveal: false,
            include_copy_path: false,
        }
    }

    /// Enables both standard actions when `path` is `Some` and non-empty; otherwise returns
    /// [`Self::empty`].
    #[must_use]
    pub fn for_path(path: Option<&Path>) -> Self {
        if path.is_some_and(|p| !p.as_os_str().is_empty()) {
            Self::all()
        } else {
            Self::empty()
        }
    }

    /// Toggles whether [`FilePathAction::RevealInFileManager`] is included.
    #[must_use]
    pub const fn with_reveal(mut self, enabled: bool) -> Self {
        self.include_reveal = enabled;
        self
    }

    /// Toggles whether [`FilePathAction::CopyPath`] is included.
    #[must_use]
    pub const fn with_copy_path(mut self, enabled: bool) -> Self {
        self.include_copy_path = enabled;
        self
    }

    /// Number of enabled file-path actions (`0..=2`).
    #[must_use]
    pub const fn len(&self) -> usize {
        self.include_reveal as usize + self.include_copy_path as usize
    }

    /// Returns `true` when no file-path actions are enabled.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        !self.include_reveal && !self.include_copy_path
    }

    /// Maps a local menu index (`0..self.len()`) to its [`FilePathAction`].
    #[must_use]
    pub const fn action_at(&self, index: usize) -> Option<FilePathAction> {
        match (self.include_reveal, self.include_copy_path, index) {
            (true, _, 0) => Some(FilePathAction::RevealInFileManager),
            (true, true, 1) | (false, true, 0) => Some(FilePathAction::CopyPath),
            _ => None,
        }
    }

    /// Maps a picked index in a combined menu where file-path items start at `base_offset`.
    #[must_use]
    pub const fn resolve_offset(
        &self,
        picked_index: usize,
        base_offset: usize,
    ) -> Option<FilePathAction> {
        match picked_index.checked_sub(base_offset) {
            Some(local) => self.action_at(local),
            None => None,
        }
    }

    /// Populates `buf` with enabled labels for the current target OS and returns the active slice
    /// without heap allocation.
    #[must_use]
    pub fn labels_into<'a>(&self, buf: &'a mut [&'static str; 2]) -> &'a [&'static str] {
        let mut len = 0;
        while let Some(action) = self.action_at(len) {
            buf[len] = action.label();
            len += 1;
        }
        &buf[..len]
    }

    /// Appends enabled labels onto an existing menu label list and returns the starting offset
    /// for [`Self::resolve_offset`].
    pub fn append_labels(&self, out: &mut Vec<&'static str>) -> usize {
        let offset = out.len();
        let mut buf = [""; 2];
        out.extend_from_slice(self.labels_into(&mut buf));
        offset
    }
}

/// Renders a pinned context menu for `actions` under `anchor` using [`menu`], returning the menu
/// element and the picked [`FilePathAction`] (if any) on the frame an entry is activated.
pub fn file_path_menu(
    ui: &mut Ui,
    t: &Tokens,
    anchor: &str,
    open: &mut bool,
    actions: FilePathMenuActions,
) -> (El, Option<FilePathAction>) {
    if !*open || actions.is_empty() {
        *open = false;
        return (El::empty(), None);
    }
    let mut buf = [""; 2];
    let labels = actions.labels_into(&mut buf);
    let (el, picked) = menu(ui, t, anchor, open, labels);
    (el, picked.and_then(|idx| actions.action_at(idx)))
}

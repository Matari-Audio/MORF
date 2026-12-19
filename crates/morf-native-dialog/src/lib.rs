#![forbid(unsafe_code)]
//! Native file dialogs for MORF desktop windows.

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

#[derive(Clone, Debug)]
pub struct DialogRequest {
    pub parent: Option<Parent>,
    pub title: String,
    pub kind: DialogKind,
    pub directory: Option<std::path::PathBuf>,
    pub filters: Vec<DialogFilter>,
}

/// `Ok(None)` is cancellation; transport/backend/invalid-response errors are
/// `Err`. The caller reads or writes the selected paths itself.
pub type DialogResult = Result<Option<Vec<std::path::PathBuf>>, String>;

#[cfg(all(target_os = "linux", feature = "xdg-portal"))]
mod portal;
#[cfg(all(target_os = "linux", feature = "xdg-portal"))]
pub use portal::{CancelHandle, DialogJob, DialogService};

/// Show a modal dialog on the window's UI thread. The native backend returns
/// `None` for cancellation or a platform failure. Linux uses the portal service.
#[cfg(any(target_os = "windows", target_os = "macos"))]
pub fn show_modal(owner: &mut morf_os::NativeWindow, request: DialogRequest) -> DialogResult {
    if request.parent.is_some() {
        return Err("A portal parent is invalid for a native modal dialog".into());
    }
    let parent = owner
        .dialog_owner()
        .ok_or("A live native window is required")?;
    let mut dialog = rfd::FileDialog::new()
        .set_parent(&parent)
        .set_title(request.title);
    if let Some(path) = request.directory {
        dialog = dialog.set_directory(path);
    }
    for filter in request.filters {
        if !filter.extensions.is_empty() {
            dialog = dialog.add_filter(filter.name, &filter.extensions);
        }
    }
    Ok(match request.kind {
        DialogKind::OpenFile { multiple: true } => dialog.pick_files(),
        DialogKind::OpenFile { multiple: false } => dialog.pick_file().map(|p| vec![p]),
        DialogKind::PickFolder { multiple: true } => dialog.pick_folders(),
        DialogKind::PickFolder { multiple: false } => dialog.pick_folder().map(|p| vec![p]),
        DialogKind::SaveFile { file_name } => {
            if let Some(name) = file_name {
                dialog = dialog.set_file_name(name);
            }
            dialog.save_file().map(|p| vec![p])
        }
    })
}

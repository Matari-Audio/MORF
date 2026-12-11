#![forbid(unsafe_code)]
//! Native OS file and alert dialog abstraction for MORF.

use std::collections::VecDeque;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileFilter { pub name: String, pub extensions: Vec<String> }

impl FileFilter {
    pub fn new(name: impl Into<String>, exts: impl IntoIterator<Item = impl Into<String>>) -> Self {
        let extensions = exts
            .into_iter()
            .map(|e| e.into().trim_start_matches('.').to_ascii_lowercase())
            .filter(|e| !e.is_empty())
            .collect();
        Self { name: name.into(), extensions }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DialogMode { OpenFile, OpenMultipleFiles, SaveFile, PickFolder }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDialogSpec {
    pub mode: DialogMode,
    pub title: String,
    pub default_dir: Option<String>,
    pub default_name: Option<String>,
    pub filters: Vec<FileFilter>,
}

impl FileDialogSpec {
    pub fn new(mode: DialogMode, title: impl Into<String>) -> Self {
        Self { mode, title: title.into(), default_dir: None, default_name: None, filters: Vec::new() }
    }
    pub fn open_file(title: impl Into<String>) -> Self { Self::new(DialogMode::OpenFile, title) }
    pub fn open_multiple(title: impl Into<String>) -> Self { Self::new(DialogMode::OpenMultipleFiles, title) }
    pub fn save_file(title: impl Into<String>) -> Self { Self::new(DialogMode::SaveFile, title) }
    pub fn pick_folder(title: impl Into<String>) -> Self { Self::new(DialogMode::PickFolder, title) }
    pub fn with_dir(mut self, dir: impl Into<String>) -> Self { self.default_dir = Some(dir.into()); self }
    pub fn with_name(mut self, name: impl Into<String>) -> Self { self.default_name = Some(name.into()); self }
    pub fn with_filter(mut self, filter: FileFilter) -> Self { self.filters.push(filter); self }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MessageKind { Info, Warning, Error, Confirm }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageDialogSpec {
    pub kind: MessageKind,
    pub title: String,
    pub body: String,
    pub ok_label: Option<String>,
    pub cancel_label: Option<String>,
}

impl MessageDialogSpec {
    pub fn new(kind: MessageKind, title: impl Into<String>, body: impl Into<String>) -> Self {
        Self { kind, title: title.into(), body: body.into(), ok_label: None, cancel_label: None }
    }
    pub fn with_labels(mut self, ok: impl Into<String>, cancel: Option<impl Into<String>>) -> Self {
        self.ok_label = Some(ok.into());
        self.cancel_label = cancel.map(Into::into);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialogResponse { Paths(Vec<String>), Confirmed(bool), Cancelled }

pub trait NativeDialogHost {
    fn show_file_dialog(&mut self, spec: &FileDialogSpec) -> DialogResponse;
    fn show_message_dialog(&mut self, spec: &MessageDialogSpec) -> DialogResponse;
}

#[derive(Debug, Default)]
pub struct HeadlessDialogHost {
    queue: VecDeque<DialogResponse>,
    file_requests: Vec<FileDialogSpec>,
    message_requests: Vec<MessageDialogSpec>,
}

impl HeadlessDialogHost {
    pub fn new() -> Self { Self::default() }
    pub fn with_responses(responses: impl IntoIterator<Item = DialogResponse>) -> Self {
        Self { queue: responses.into_iter().collect(), ..Self::default() }
    }
    pub fn push_response(&mut self, response: DialogResponse) { self.queue.push_back(response); }
    pub fn file_requests(&self) -> &[FileDialogSpec] { &self.file_requests }
    pub fn message_requests(&self) -> &[MessageDialogSpec] { &self.message_requests }
}

impl NativeDialogHost for HeadlessDialogHost {
    fn show_file_dialog(&mut self, spec: &FileDialogSpec) -> DialogResponse {
        self.file_requests.push(spec.clone());
        self.queue.pop_front().unwrap_or(DialogResponse::Cancelled)
    }
    fn show_message_dialog(&mut self, spec: &MessageDialogSpec) -> DialogResponse {
        self.message_requests.push(spec.clone());
        self.queue.pop_front().unwrap_or(DialogResponse::Cancelled)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsDialogDescriptor {
    pub api: &'static str,
    pub title: String,
    pub flags: Vec<&'static str>,
    pub filters: Vec<String>,
    pub default_dir: Option<String>,
    pub default_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeDialogCommand {
    pub macos: OsDialogDescriptor,
    pub windows: OsDialogDescriptor,
    pub linux_portal: OsDialogDescriptor,
}

impl NativeDialogCommand {
    pub fn from_file_spec(spec: &FileDialogSpec) -> Self {
        let (mac_api, mac_flags) = match spec.mode {
            DialogMode::OpenFile => ("NSOpenPanel", vec!["canChooseFiles"]),
            DialogMode::OpenMultipleFiles => ("NSOpenPanel", vec!["canChooseFiles", "allowsMultipleSelection"]),
            DialogMode::SaveFile => ("NSSavePanel", vec!["canCreateDirectories"]),
            DialogMode::PickFolder => ("NSOpenPanel", vec!["canChooseDirectories"]),
        };
        let (win_api, win_flags) = match spec.mode {
            DialogMode::OpenFile => ("IFileOpenDialog", vec!["FOS_FORCEFILESYSTEM", "FOS_FILEMUSTEXIST"]),
            DialogMode::OpenMultipleFiles => ("IFileOpenDialog", vec!["FOS_FORCEFILESYSTEM", "FOS_FILEMUSTEXIST", "FOS_ALLOWMULTISELECT"]),
            DialogMode::SaveFile => ("IFileSaveDialog", vec!["FOS_FORCEFILESYSTEM", "FOS_OVERWRITEPROMPT"]),
            DialogMode::PickFolder => ("IFileOpenDialog", vec!["FOS_FORCEFILESYSTEM", "FOS_PICKFOLDERS"]),
        };
        let (lin_api, lin_flags) = match spec.mode {
            DialogMode::OpenFile => ("org.freedesktop.portal.FileChooser.OpenFile", vec![]),
            DialogMode::OpenMultipleFiles => ("org.freedesktop.portal.FileChooser.OpenFile", vec!["multiple=true"]),
            DialogMode::SaveFile => ("org.freedesktop.portal.FileChooser.SaveFile", vec![]),
            DialogMode::PickFolder => ("org.freedesktop.portal.FileChooser.OpenFile", vec!["directory=true"]),
        };
        let globs = |f: &FileFilter| f.extensions.iter().map(|e| format!("*.{e}")).collect::<Vec<_>>().join(";");
        let mk = |api, flags, filters| OsDialogDescriptor {
            api, flags, filters, title: spec.title.clone(),
            default_dir: spec.default_dir.clone(), default_name: spec.default_name.clone(),
        };
        Self {
            macos: mk(mac_api, mac_flags, spec.filters.iter().flat_map(|f| f.extensions.clone()).collect()),
            windows: mk(win_api, win_flags, spec.filters.iter().map(|f| format!("{} ({})", f.name, globs(f))).collect()),
            linux_portal: mk(lin_api, lin_flags, spec.filters.iter().map(|f| format!("{}|{}", f.name, globs(f))).collect()),
        }
    }

    pub fn for_current_os(&self) -> &OsDialogDescriptor {
        #[cfg(target_os = "macos")] { &self.macos }
        #[cfg(target_os = "windows")] { &self.windows }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))] { &self.linux_portal }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_host_and_os_descriptors_work() {
        let mut host = HeadlessDialogHost::with_responses([
            DialogResponse::Paths(vec!["/presets/init.morf".into()]),
            DialogResponse::Confirmed(true),
        ]);
        let file = FileDialogSpec::save_file("Export Audio")
            .with_name("bounce.wav")
            .with_filter(FileFilter::new("Audio", [".wav", "AIFF"]));
        let msg = MessageDialogSpec::new(MessageKind::Confirm, "Overwrite?", "Replace preset?")
            .with_labels("Overwrite", Some("Cancel"));

        assert_eq!(host.show_file_dialog(&file), DialogResponse::Paths(vec!["/presets/init.morf".into()]));
        assert_eq!(host.show_message_dialog(&msg), DialogResponse::Confirmed(true));
        let cmd = NativeDialogCommand::from_file_spec(&file);
        assert_eq!(cmd.macos.api, "NSSavePanel");
        assert_eq!(cmd.windows.api, "IFileSaveDialog");
        assert_eq!(cmd.linux_portal.api, "org.freedesktop.portal.FileChooser.SaveFile");
    }
}

/// Runs modal native dialogs. Call from the UI thread.
#[derive(Debug, Default)]
pub struct OsDialogHost;

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
mod desktop;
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

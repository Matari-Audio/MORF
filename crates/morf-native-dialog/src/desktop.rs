use super::{
    DialogMode, DialogResponse, FileDialogSpec, MessageDialogSpec, MessageKind, NativeDialogHost,
    OsDialogHost,
};
use rfd::{FileDialog, MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};
use std::path::PathBuf;

impl NativeDialogHost for OsDialogHost {
    fn show_file_dialog(&mut self, spec: &FileDialogSpec) -> DialogResponse {
        let mut dialog = FileDialog::new().set_title(&spec.title);
        if let Some(dir) = &spec.default_dir {
            dialog = dialog.set_directory(dir);
        }
        if let Some(name) = &spec.default_name {
            dialog = dialog.set_file_name(name);
        }
        if spec.mode != DialogMode::PickFolder {
            for filter in &spec.filters {
                let extensions = clean_extensions(&filter.extensions);
                if !extensions.is_empty() {
                    dialog = dialog.add_filter(filter.name.replace('\0', ""), &extensions);
                }
            }
        }
        file_response(match spec.mode {
            DialogMode::OpenFile => dialog.pick_file().map(|path| vec![path]),
            DialogMode::OpenMultipleFiles => dialog.pick_files(),
            DialogMode::SaveFile => dialog.save_file().map(|path| vec![path]),
            DialogMode::PickFolder => dialog.pick_folder().map(|path| vec![path]),
        })
    }

    fn show_message_dialog(&mut self, spec: &MessageDialogSpec) -> DialogResponse {
        let level = match spec.kind {
            MessageKind::Info | MessageKind::Confirm => MessageLevel::Info,
            MessageKind::Warning => MessageLevel::Warning,
            MessageKind::Error => MessageLevel::Error,
        };
        let result = MessageDialog::new()
            .set_title(&spec.title)
            .set_description(&spec.body)
            .set_level(level)
            .set_buttons(message_buttons(spec))
            .show();
        message_response(spec, result)
    }
}

fn clean_extensions(exts: &[String]) -> Vec<&str> {
    exts.iter()
        .filter(|ext| !ext.contains('\0'))
        .map(|ext| ext.trim_start_matches('.'))
        .filter(|ext| !ext.is_empty())
        .collect()
}

fn file_response(paths: Option<Vec<PathBuf>>) -> DialogResponse {
    // The existing response API represents paths as UTF-8. Fail the entire
    // selection if any path would need lossy conversion.
    if let Some(paths) = paths.filter(|paths| !paths.is_empty())
        && let Ok(paths) = paths
            .into_iter()
            .map(|path| path.into_os_string().into_string())
            .collect()
    {
        return DialogResponse::Paths(paths);
    }
    DialogResponse::Cancelled
}

fn message_buttons(spec: &MessageDialogSpec) -> MessageButtons {
    match (spec.kind, &spec.ok_label, &spec.cancel_label) {
        (MessageKind::Confirm, None, None) => MessageButtons::OkCancel,
        (MessageKind::Confirm, ok, cancel) => MessageButtons::OkCancelCustom(
            ok.clone().unwrap_or_else(|| "OK".into()),
            cancel.clone().unwrap_or_else(|| "Cancel".into()),
        ),
        (_, Some(ok), _) => MessageButtons::OkCustom(ok.clone()),
        _ => MessageButtons::Ok,
    }
}

fn message_response(spec: &MessageDialogSpec, result: MessageDialogResult) -> DialogResponse {
    match result {
        MessageDialogResult::Ok | MessageDialogResult::Yes => DialogResponse::Confirmed(true),
        MessageDialogResult::No => DialogResponse::Confirmed(false),
        MessageDialogResult::Custom(label) => {
            DialogResponse::Confirmed(label == spec.ok_label.as_deref().unwrap_or("OK"))
        }
        MessageDialogResult::Cancel if spec.kind == MessageKind::Confirm => {
            DialogResponse::Confirmed(false)
        }
        MessageDialogResult::Cancel => DialogResponse::Cancelled,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_keeps_selection_order_and_uses_cancel_for_empty_selection() {
        assert_eq!(file_response(None), DialogResponse::Cancelled);
        assert_eq!(file_response(Some(vec![])), DialogResponse::Cancelled);
        assert_eq!(
            file_response(Some(vec!["second.wav".into(), "first.wav".into()])),
            DialogResponse::Paths(vec!["second.wav".into(), "first.wav".into()]),
        );
    }

    #[test]
    fn confirm_handles_custom_platform_responses() {
        let spec = MessageDialogSpec::new(MessageKind::Confirm, "Replace?", "Existing file")
            .with_labels("Replace", Some("Keep"));
        assert!(
            matches!(message_buttons(&spec), MessageButtons::OkCancelCustom(ok, cancel) if ok == "Replace" && cancel == "Keep")
        );
        assert_eq!(
            message_response(&spec, MessageDialogResult::Custom("Replace".into())),
            DialogResponse::Confirmed(true)
        );
        assert_eq!(
            message_response(&spec, MessageDialogResult::Custom("Keep".into())),
            DialogResponse::Confirmed(false)
        );
        assert_eq!(
            message_response(&spec, MessageDialogResult::Cancel),
            DialogResponse::Confirmed(false)
        );
        let info = MessageDialogSpec::new(MessageKind::Info, "Saved", "Done");
        assert_eq!(message_response(&info, MessageDialogResult::Ok), DialogResponse::Confirmed(true));
        assert_eq!(message_response(&info, MessageDialogResult::Cancel), DialogResponse::Cancelled);
        assert_eq!(
            clean_extensions(&[".wav".into(), "".into(), ".".into(), "a\0b".into(), "flac".into()]),
            vec!["wav", "flac"]
        );
    }
}

#![forbid(unsafe_code)]
//! The card the bridge draws over any plugin's editor when a new version is out or installed.
//!
//! [`UpdateChecker`] decides what there is to say; this only draws it and passes on the answer.
//! It is built from theme roles, so it takes each plugin's own colours and font. With nothing to
//! announce it adds no element and no frame.

use std::sync::{Arc, OnceLock};

use moose_core::updates::{Prompt, PromptStage, UpdateChecker};
use morf::dsl::Elevation;
use morf::prelude::{
    A11y, Align, El, Justify, Len, M, Role, S, Ui, Xs, body, caption, col, row, stack,
};

/// The card and its answers. Tests and host automation find them by these ids.
pub const UPDATE_CARD_ID: &str = "moose.update";
/// Installs the update, or opens its page where it can't be installed from here.
pub const UPDATE_GET_ID: &str = "moose.update.get";
pub const UPDATE_LATER_ID: &str = "moose.update.later";
/// Skips an offered version, or closes the note about an installed one.
pub const UPDATE_SKIP_ID: &str = "moose.update.skip";
/// Stops installing updates without asking.
pub const UPDATE_MANUAL_ID: &str = "moose.update.manual";

const CARD_WIDTH: f32 = 340.0;
/// Below this editor height the change list is left out.
const ROOMY_HEIGHT: f32 = 320.0;
const RADIUS: f32 = 6.0;

/// Redraws the editor from another thread; filled in once the editor exists.
pub(crate) type WakeSlot = Arc<OnceLock<Box<dyn Fn() + Send + Sync>>>;

pub(crate) struct UpdatePrompt {
    checker: Arc<UpdateChecker>,
    seen: u32,
    open: fn(&str),
    wake: WakeSlot,
}

impl UpdatePrompt {
    pub(crate) fn new(checker: Arc<UpdateChecker>) -> Self {
        Self {
            seen: checker.revision(),
            checker,
            open: crate::kit::open_url,
            wake: WakeSlot::default(),
        }
    }

    /// The prompt for the plugin whose editor is opening on this thread.
    pub(crate) fn for_current_plugin() -> Option<Self> {
        if morf_os::external::denied() {
            return None;
        }
        moose_install::enable();
        let (product, version) = moose_core::diagnostics::current_session()?.plugin_identity();
        let checker = moose_core::updates::checker(&product, &version);
        checker.is_enabled().then(|| Self::new(checker))
    }

    pub(crate) fn checker(&self) -> Arc<UpdateChecker> {
        Arc::clone(&self.checker)
    }

    pub(crate) fn wake_slot(&self) -> WakeSlot {
        Arc::clone(&self.wake)
    }

    pub(crate) fn changed(&self) -> bool {
        self.checker.revision() != self.seen
    }

    /// `root` with the card over its bottom-right corner while there is an update to announce.
    pub(crate) fn over(&mut self, ui: &mut Ui, root: El) -> El {
        self.seen = self.checker.revision();
        let Some(prompt) = self.checker.prompt() else {
            return root;
        };
        if ui.clicked(UPDATE_GET_ID) {
            if prompt.stage == PromptStage::Update {
                let wake = self.wake_slot();
                self.checker.install(move || {
                    if let Some(wake) = wake.get() {
                        wake();
                    }
                });
            } else {
                (self.open)(&prompt.release.url);
                // The browser has it now; ask again later if it was not installed.
                self.checker.snooze();
            }
        } else if ui.clicked(UPDATE_LATER_ID) {
            self.checker.snooze();
        } else if ui.clicked(UPDATE_SKIP_ID) {
            if prompt.stage == PromptStage::Installed {
                self.checker.acknowledge();
            } else {
                self.checker.skip();
            }
        } else if ui.clicked(UPDATE_MANUAL_ID) {
            self.checker.set_automatic(false);
            self.checker.acknowledge();
        } else {
            let corner = row([card(ui, &prompt)])
                .pad(M)
                .pass_through()
                .anchor_xy(Align::End, Align::End);
            return stack([root, corner]).full();
        }
        ui.request_frame();
        root
    }
}

type Button = (&'static str, &'static str, bool);

fn card(ui: &Ui, Prompt { release, stage }: &Prompt) -> El {
    let window = ui.viewport().layout_size();
    let roomy = window.h >= ROOMY_HEIGHT;
    let name = format!("{} {}", release.name, release.version);
    let (headline, detail, answers): (String, Option<&str>, &[Button]) = match stage {
        PromptStage::Download => (
            format!("{name} is available"),
            None,
            &[
                (UPDATE_SKIP_ID, "Skip this version", false),
                (UPDATE_LATER_ID, "Later", false),
                (UPDATE_GET_ID, "Download", true),
            ],
        ),
        PromptStage::Update => (
            format!("{name} is available"),
            None,
            &[
                (UPDATE_SKIP_ID, "Skip this version", false),
                (UPDATE_LATER_ID, "Later", false),
                (UPDATE_GET_ID, "Update", true),
            ],
        ),
        PromptStage::Installing => (
            format!("Installing {name}"),
            Some("You can keep working."),
            &[],
        ),
        PromptStage::Installed => (
            format!("{name} is installed"),
            // Hosts keep a loaded plugin until they close, so adding it again is not enough.
            Some("Restart your DAW to use it."),
            &[
                (UPDATE_MANUAL_ID, "Turn off auto-update", false),
                (UPDATE_SKIP_ID, "Got it", true),
            ],
        ),
    };
    let mut lines = vec![body(headline.clone()).lines(2)];
    lines.extend(detail.map(|line| caption(line).lines(2)));
    if roomy {
        lines.extend(
            release
                .highlights
                .iter()
                .map(|line| caption(line.clone()).lines(2)),
        );
    }
    let mut parts = vec![col(lines).gap(Xs)];
    if !answers.is_empty() {
        let buttons = answers
            .iter()
            .map(|(id, label, primary)| button(ui, id, label, *primary));
        parts.push(
            row(buttons.collect::<Vec<_>>())
                .gap(Xs)
                .justify(Justify::End),
        );
    }
    col(parts)
        .gap(S)
        .pad(M)
        .align(Align::Stretch)
        .w(Len::Px(CARD_WIDTH.min(window.w - 2.0 * M.px()).max(0.0)))
        .radius(RADIUS)
        .fill(Role::Raised)
        .elevation(Elevation::Floating)
        .a11y(A11y::new(headline, "status"))
        .id(UPDATE_CARD_ID)
}

fn button(ui: &Ui, id: &'static str, label: &'static str, primary: bool) -> El {
    let lit = ui.hovered(id) || ui.active(id);
    let (fill, ink) = match (primary, lit) {
        (true, false) => (Role::Accent, Role::OnAccent),
        (true, true) => (Role::AccentWash(24), Role::OnAccent),
        (false, false) => (Role::Raised, Role::Ink),
        (false, true) => (Role::Wash(24), Role::Ink),
    };
    row([body(label).fill(ink).lines(1)])
        .pad((S, Xs))
        .radius(RADIUS)
        .fill(fill)
        .control(A11y::new(label, "button"))
        .id(id)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::path::PathBuf;

    use moose_core::updates::{InstallOutcome, Installer, UpdateRelease};
    use morf::Input;
    use morf::host::View;
    use morf::prelude::block;

    use super::*;
    use crate::testing::Harness;
    use morf::raw::Focus as _;

    thread_local! {
        static OPENED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    struct Editor(UpdatePrompt);
    impl View for Editor {
        fn build(&mut self, ui: &mut Ui) -> El {
            let clicks = usize::from(ui.clicked("knob"));
            let knob = block(40.0, 40.0).focusable().id("knob");
            let root = col([knob]).full().fill(Role::Background).id(if clicks > 0 {
                "root.clicked"
            } else {
                "root"
            });
            self.0.over(ui, root)
        }
    }

    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn editor(tag: &str, installed: &str, size: (u32, u32)) -> (Harness<Editor>, Scratch) {
        editor_with(tag, installed, size, None)
    }

    fn editor_with(
        tag: &str,
        installed: &str,
        size: (u32, u32),
        installer: Option<Installer>,
    ) -> (Harness<Editor>, Scratch) {
        let dir = std::env::temp_dir().join(format!("morf-update-{tag}-{}", std::process::id()));
        let release = UpdateRelease {
            name: "SYNTH".into(),
            version: "1.1.0".into(),
            url: "https://plugins.example/synth#download".into(),
            highlights: vec![
                "Sixteen new filter models, with a drive stage in front of every one of them"
                    .into(),
                "Faster preset browser".into(),
            ],
            record: "signed".into(),
            signature: "signature".into(),
            download_base: "https://plugins.example/file?key=".into(),
        };
        let checker = moose_core::updates::checker_offering(&dir, installed, release, installer);
        let mut prompt = UpdatePrompt::new(checker);
        prompt.open = |url| OPENED.with_borrow_mut(|all| all.push(url.to_owned()));
        (Harness::new(Editor(prompt), size), Scratch(dir))
    }

    const PARTS: [&str; 4] = [
        UPDATE_CARD_ID,
        UPDATE_GET_ID,
        UPDATE_LATER_ID,
        UPDATE_SKIP_ID,
    ];

    #[test]
    fn the_card_fits_every_editor_and_leaves_the_editor_usable() {
        for size in [(330, 117), (440, 156), (560, 660), (1600, 1000)] {
            let (mut h, _scratch) = editor(&format!("fit{}", size.0), "1.0.0", size);
            h.assert_inside(&PARTS);
            h.click("knob");
            assert!(
                h.ui.rect("root.clicked").is_some(),
                "the knob still works at {size:?}"
            );
            assert!(h.ui.rect(UPDATE_CARD_ID).is_some(), "and the card stays");
        }
    }

    #[test]
    fn an_up_to_date_plugin_shows_nothing() {
        let (h, _scratch) = editor("current", "1.1.0", (560, 660));
        assert!(h.ui.rect(UPDATE_CARD_ID).is_none());
        assert!(!h.view.0.changed());
    }

    #[test]
    fn each_answer_closes_the_card_and_only_download_opens_the_page() {
        for (id, opened) in [
            (UPDATE_GET_ID, 1),
            (UPDATE_LATER_ID, 0),
            (UPDATE_SKIP_ID, 0),
        ] {
            OPENED.with_borrow_mut(Vec::clear);
            let (mut h, _scratch) = editor(id, "1.0.0", (560, 660));
            h.click(id);
            h.frame(Input::default());
            assert!(h.ui.rect(UPDATE_CARD_ID).is_none(), "{id} closes the card");
            assert!(!h.view.0.changed(), "{id} leaves the editor idle");
            OPENED.with_borrow(|all| assert_eq!(all.len(), opened, "{id}: {all:?}"));
        }
    }

    #[test]
    fn an_installed_update_says_to_restart_and_can_stop_doing_it_alone() {
        for size in [(330, 117), (560, 660)] {
            let installs: Installer = |_| InstallOutcome::Installed;
            let tag = format!("installed{}", size.0);
            let (mut h, _scratch) = editor_with(&tag, "1.0.0", size, Some(installs));
            h.assert_inside(&[UPDATE_CARD_ID, UPDATE_SKIP_ID, UPDATE_MANUAL_ID]);
            assert!(h.ui.rect(UPDATE_GET_ID).is_none(), "nothing left to get");
            h.click(UPDATE_MANUAL_ID);
            h.frame(Input::default());
            assert!(h.ui.rect(UPDATE_CARD_ID).is_none());
            assert!(!h.view.0.checker.is_automatic());
        }
    }

    #[test]
    fn a_protected_folder_waits_for_the_update_button() {
        OPENED.with_borrow_mut(Vec::clear);
        let asks: Installer = |request| {
            if request.may_ask_permission {
                InstallOutcome::Installed
            } else {
                InstallOutcome::NeedsPermission
            }
        };
        let (mut h, _scratch) = editor_with("asks", "1.0.0", (560, 660), Some(asks));
        let (done, installed) = std::sync::mpsc::channel();
        let _ = h.view.0.wake.set(Box::new(move || {
            let _ = done.send(());
        }));
        h.click(UPDATE_GET_ID);
        installed
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the finished install wakes the editor");
        h.frame(Input::default());
        assert!(h.ui.rect(UPDATE_MANUAL_ID).is_some(), "it says installed");
        OPENED.with_borrow(|all| assert!(all.is_empty(), "no browser: {all:?}"));
    }

    /// `UPDATE_PROMPT_SHOTS=<dir>` also writes the frames as PPM, to look at.
    #[test]
    fn the_card_is_drawn_in_the_editors_theme() {
        let mut frames = Vec::new();
        let installs: Installer = |_| InstallOutcome::Installed;
        for (name, look, installer) in [
            ("dark", None, None),
            ("light", Some(morf::Look::PaperLight), None),
            ("installed", None, Some(installs)),
        ] {
            let (mut h, _scratch) = editor_with(name, "1.0.0", (560, 360), installer);
            if let Some(look) = look {
                h.ui.set_color_tokens(&morf::theme::derive(&look.spec()));
            }
            let px = h.frame(Input::default());
            if let Some(dir) = std::env::var_os("UPDATE_PROMPT_SHOTS") {
                let mut ppm = b"P6 560 360 255\n".to_vec();
                ppm.extend(
                    px.as_chunks::<4>()
                        .0
                        .iter()
                        .flat_map(|p| [p[0], p[1], p[2]]),
                );
                std::fs::write(PathBuf::from(dir).join(format!("{name}.ppm")), ppm)
                    .expect("write the frame");
            }
            frames.push(px);
        }
        assert_ne!(frames[0], frames[1]);
        assert_ne!(frames[0], frames[2]);
    }
}

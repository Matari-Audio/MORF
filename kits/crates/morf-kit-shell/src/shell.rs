//! What runs a plugin's About, Settings and Diagnostics. The plugin says what is in them; [`Shell`]
//! keeps their state, fits them to the window, opens links, and applies and saves the common
//! settings.

use morf::prelude::{El, MotionPolicy, TipPolicy, Ui, spacer};
#[cfg(feature = "moose")]
use morf_kit::Tone;
use morf_kit::{Tokens, activated};
use morf_kit_controls::{Variant, button};

use crate::about::{AboutModal, AboutState};
use crate::diagnostics::{DiagnosticsAction, DiagnosticsModal, DiagnosticsState};
#[cfg(feature = "moose")]
use crate::escape_pressed;
use crate::settings::{SettingsSpec, SettingsState, settings_panel};
use crate::shell_overlay::{PluginShellOverlay, ShellModal};
#[cfg(feature = "moose")]
use morf::prelude::stack;

/// The surfaces that Settings links to in its footer.
const LINKS: [(&str, &str, ShellModal); 2] = [
    (
        "settings.open_diagnostics",
        "Diagnostics",
        ShellModal::Diagnostics,
    ),
    ("settings.open_about", "About", ShellModal::About),
];

/// What a [`Shell`] needs from the program around it.
#[derive(Debug, Clone, Copy)]
pub struct ShellHost {
    /// Opens a web page.
    pub open_url: fn(&str),
    /// Opens a local folder in the OS file manager.
    pub open_folder: fn(&std::path::Path),
    /// Saves whether anonymous diagnostics are on, if given, and tells whether they are.
    pub diagnostics: fn(Option<bool>) -> bool,
}

impl Default for ShellHost {
    /// For a preview: opens no page or folder and saves nothing.
    fn default() -> Self {
        Self {
            open_url: |_| {},
            open_folder: |_| {},
            diagnostics: |on| on.unwrap_or(true),
        }
    }
}

/// What a surface shows.
#[derive(Debug)]
pub enum ShellPage<'a> {
    About(Box<AboutModal>),
    Settings(Box<SettingsSpec<'a>>),
    Diagnostics(Box<DiagnosticsModal<'a>>),
    /// A card built by someone else, its popup, and whether it stays open.
    Card(Box<El>, Option<Box<El>>, bool),
}

impl From<AboutModal> for ShellPage<'_> {
    fn from(about: AboutModal) -> Self {
        Self::About(Box::new(about))
    }
}

impl<'a> From<SettingsSpec<'a>> for ShellPage<'a> {
    fn from(settings: SettingsSpec<'a>) -> Self {
        Self::Settings(Box::new(settings))
    }
}

impl<'a> From<DiagnosticsModal<'a>> for ShellPage<'a> {
    fn from(diagnostics: DiagnosticsModal<'a>) -> Self {
        Self::Diagnostics(Box::new(diagnostics))
    }
}

/// The surfaces over one plugin window.
#[derive(Debug)]
pub struct Shell {
    /// The common settings, for a plugin that saves or reads them.
    pub settings: SettingsState,
    overlay: PluginShellOverlay,
    about: AboutState,
    diagnostics: DiagnosticsState,
    host: ShellHost,
}

impl Default for Shell {
    fn default() -> Self {
        Self::new(ShellHost::default())
    }
}

impl Shell {
    #[must_use]
    pub fn new(host: ShellHost) -> Self {
        Self {
            settings: SettingsState::default().with_diagnostics_enabled((host.diagnostics)(None)),
            overlay: PluginShellOverlay::new(),
            about: AboutState::default(),
            diagnostics: DiagnosticsState::default(),
            host,
        }
    }

    #[must_use]
    pub const fn active(&self) -> ShellModal {
        self.overlay.active()
    }

    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.overlay.is_open()
    }

    /// Opens `modal` in place of any other.
    pub fn open(&mut self, modal: ShellModal) {
        self.settings.scale_menu_open = false;
        // Another window may have changed it since.
        self.settings.common.diagnostics_opt_in = (self.host.diagnostics)(None);
        self.overlay.open(modal);
    }

    /// Opens `modal`, or closes it if it is open.
    pub fn toggle(&mut self, modal: ShellModal) {
        if self.active() == modal {
            self.close();
        } else {
            self.open(modal);
        }
    }

    pub fn close(&mut self) {
        self.overlay.close();
    }

    /// The scale the user chose, for `View::user_scale_override`.
    #[must_use]
    pub fn user_scale(&self) -> Option<f32> {
        let pct = self.settings.common.ui_scale_pct;
        (pct != 100).then(|| f32::from(pct) / 100.0)
    }

    /// The open surface over its scrim, for [`crate::PluginShell::overlay`]. Asks `page` only for
    /// that one. Call it after the buttons that open surfaces, and it shows on the frame of the
    /// press.
    pub fn show<'a>(
        &mut self,
        ui: &mut Ui,
        t: &Tokens,
        page: impl FnOnce(&mut Ui, ShellModal) -> ShellPage<'a>,
    ) -> Option<El> {
        self.follow_links(ui);
        let Self {
            settings,
            overlay,
            about,
            diagnostics,
            host,
            ..
        } = self;
        let mut parts = Parts {
            settings,
            about,
            diagnostics,
            host: *host,
        };
        let el = overlay.render_with(ui, t, true, |ui, modal| {
            let page = page(ui, modal);
            parts.card(ui, t, page)
        });
        self.apply(ui);
        el
    }

    /// The open surface alone, filling the window it is in.
    #[cfg(feature = "moose")]
    pub(crate) fn window<'a>(
        &mut self,
        ui: &mut Ui,
        t: &Tokens,
        page: impl FnOnce(&mut Ui, ShellModal) -> ShellPage<'a>,
    ) -> El {
        self.follow_links(ui);
        let page = page(ui, self.active());
        let (el, floating, open) = self.card(ui, t, page);
        if !open || (escape_pressed(ui) && !morf_kit::behavior::escape_consumed(ui)) {
            self.close();
        }
        let size = ui.viewport().layout_size();
        let mut card = el.max_w(size.w).max_h(size.h).full().radius(0.0);
        // Standalone native dialog windows have no canvas underneath needing an elevated Overlay
        // step; settle standard Overlay sheets onto crisp Surface while keeping welded Canvas rails.
        if card.style.fill == Some(morf::dsl::Fill::Color(t.tone(Tone::Overlay))) {
            card = card.fill(t.tone(Tone::Surface));
        }
        stack(std::iter::once(card).chain(floating)).full()
    }

    fn follow_links(&mut self, ui: &Ui) {
        if self.active() == ShellModal::Settings
            && let Some((.., to)) = LINKS.iter().find(|(id, ..)| activated(ui, *id))
        {
            self.open(*to);
        }
    }

    /// `page` alone, for a window of its own: the card, its popup, and whether it stays open.
    pub fn card<'a>(
        &mut self,
        ui: &mut Ui,
        t: &Tokens,
        page: impl Into<ShellPage<'a>>,
    ) -> (El, Option<El>, bool) {
        let mut parts = Parts {
            settings: &mut self.settings,
            about: &mut self.about,
            diagnostics: &mut self.diagnostics,
            host: self.host,
        };
        let out = parts.card(ui, t, page.into());
        self.apply(ui);
        out
    }

    /// Gives the window the motion and tooltips the user chose, when that changes.
    pub(crate) fn apply(&self, ui: &mut Ui) {
        /// The reduced motion and tooltips that a window has now.
        #[derive(Default)]
        struct Applied(Option<(bool, bool)>);

        let common = &self.settings.common;
        let want = (common.reduced_motion, common.show_tooltips);
        let applied = ui.local::<Applied>("shell.applied");
        if applied.0 == Some(want) || (applied.0.is_none() && want == (false, true)) {
            return;
        }
        applied.0 = Some(want);
        ui.set_motion_policy(if want.0 {
            MotionPolicy::Off
        } else {
            MotionPolicy::Full
        });
        let tips = if want.1 {
            TipPolicy::Default
        } else {
            TipPolicy::Off
        };
        ui.set_tip_policy(tips);
    }
}

/// What the surfaces need while the overlay is borrowed.
struct Parts<'s> {
    settings: &'s mut SettingsState,
    about: &'s mut AboutState,
    diagnostics: &'s mut DiagnosticsState,
    host: ShellHost,
}

impl Parts<'_> {
    fn card(&mut self, ui: &mut Ui, t: &Tokens, page: ShellPage<'_>) -> (El, Option<El>, bool) {
        let window = ui.viewport().layout_size();
        let room = (
            2.0f32.mul_add(-t.space.l, window.w).max(0.0),
            2.0f32.mul_add(-t.space.l, window.h).max(0.0),
        );
        let (el, floating, open) = match page {
            ShellPage::About(modal) => {
                let out = modal.show(ui, t, self.about);
                if let Some(url) = out.open_url {
                    (self.host.open_url)(&url);
                }
                (out.el, None, out.open)
            }
            ShellPage::Settings(mut spec) => {
                if spec.links {
                    spec.footer.push(spacer());
                    spec.footer.extend(LINKS.map(|(id, name, _)| {
                        button(ui, t, id, name)
                            .label(name)
                            .variant(Variant::Ghost)
                            .el()
                    }));
                }
                let out = settings_panel(ui, t, self.settings, *spec);
                self.share(out.diagnostics_toggled);
                (out.el, out.floating, out.open)
            }
            ShellPage::Diagnostics(modal) => {
                let out = modal.close_button().show(ui, t, self.diagnostics);
                self.share(out.diagnostics_toggled);
                match out.action {
                    Some(DiagnosticsAction::OpenIssue { url, body }) => {
                        self.diagnostics.write_clipboard(ui, body);
                        (self.host.open_url)(&url);
                    }
                    Some(DiagnosticsAction::OpenLogs(path)) => {
                        (self.host.open_folder)(&path);
                    }
                    _ => {}
                }
                (out.el, None, out.open)
            }
            ShellPage::Card(el, floating, open) => (*el, floating.map(|el| *el), open),
        };
        (fit(el, room), floating, open)
    }

    /// Saves the choice made just now about diagnostics.
    fn share(&mut self, chosen: Option<bool>) {
        if chosen.is_some() {
            self.settings.common.diagnostics_opt_in = (self.host.diagnostics)(chosen);
        }
    }
}

/// `el` no larger than `room`, whatever it asks for.
fn fit(el: El, (w, h): (f32, f32)) -> El {
    let own = el.rare.as_ref().map(|r| (r.max_w, r.max_h));
    let (own_w, own_h) = own.unwrap_or_default();
    let max_w = own_w.map_or(w, |own| own.min(w));
    let max_h = own_h.map_or(h, |own| own.min(h));
    el.max_w(max_w).max_h(max_h)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::matari;
    use morf::prelude::{Input, Key, col};
    use morf_kit::testing::{Bench, centre};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    static SHARED: AtomicBool = AtomicBool::new(true);
    static OPENED: AtomicUsize = AtomicUsize::new(0);

    fn host() -> ShellHost {
        ShellHost {
            open_url: |url| {
                assert!(url.starts_with("https://"), "{url}");
                OPENED.fetch_add(1, Ordering::Relaxed);
            },
            open_folder: |_| {},
            diagnostics: |set| {
                if let Some(on) = set {
                    SHARED.store(on, Ordering::Relaxed);
                }
                SHARED.load(Ordering::Relaxed)
            },
        }
    }

    fn page<'a>(modal: ShellModal) -> ShellPage<'a> {
        match modal {
            ShellModal::About => matari::about("TEST TONE", "1.0.0", "A tone.").into(),
            ShellModal::Diagnostics => DiagnosticsModal::new("Diagnostics", None, &[])
                .sys_info("TEST TONE 1.0.0")
                .into(),
            _ => SettingsSpec::compact("settings").links().into(),
        }
    }

    /// Every surface stays inside every window, its links lead on, and what it changes is kept.
    #[test]
    fn a_shell_runs_its_surfaces() {
        let t = Tokens::default();
        for size in [(1000.0, 700.0), (420.0, 260.0)] {
            SHARED.store(true, Ordering::Relaxed);
            let mut shell = Shell::new(host());
            let mut bench = Bench::new(size);
            let show = |shell: &mut Shell, ui: &mut Ui| {
                let el = shell.show(ui, &t, |_, modal| page(modal));
                el.unwrap_or_else(|| col([]).full())
            };
            let inside = |bench: &Bench, id: &str| {
                let r = bench.rect(id);
                assert!(
                    r.w > 0.0 && r.x >= 0.0 && r.y >= 0.0,
                    "{id} in {size:?}: {r:?}"
                );
                assert!(
                    r.x + r.w <= size.0 && r.y + r.h <= size.1,
                    "{id} in {size:?}: {r:?}"
                );
            };

            shell.open(ShellModal::Settings);
            bench.frame(Input::default(), &mut |ui| show(&mut shell, ui));
            inside(&bench, "settings");
            if size.1 > 400.0 {
                let row = centre(bench.rect("settings.common.diagnostics"));
                bench.click(row, &mut |ui| show(&mut shell, ui));
                assert!(!SHARED.load(Ordering::Relaxed), "the choice is saved");
            }

            for (id, _, to) in LINKS {
                shell.open(ShellModal::Settings);
                bench.frame(Input::default(), &mut |ui| show(&mut shell, ui));
                let link = centre(bench.rect(id));
                bench.click(link, &mut |ui| show(&mut shell, ui));
                assert_eq!(shell.active(), to);
            }
            inside(&bench, "about");
            let before = OPENED.load(Ordering::Relaxed);
            let link = centre(bench.rect("about.link.0"));
            bench.click(link, &mut |ui| show(&mut shell, ui));
            assert_eq!(OPENED.load(Ordering::Relaxed), before + 1);

            bench.key(Key::Escape, &mut |ui| show(&mut shell, ui));
            assert!(!shell.is_open());
        }
    }

    #[cfg(feature = "moose")]
    #[test]
    fn window_settles_overlay_sheet_to_surface_and_preserves_welded_canvas() {
        use morf::raw::PaintCmd;

        let t = Tokens::default();
        let expected_surface = t.tone(Tone::Surface).to_linear_rgba().to_array();
        let expected_canvas = t.tone(Tone::Canvas).to_linear_rgba().to_array();

        // 1. Standard compact Settings sheet uses Tone::Overlay; Shell::window settles it to Surface.
        let mut shell = Shell::new(host());
        shell.open(ShellModal::Settings);
        let mut bench = Bench::new((480.0, 380.0));
        bench.frame(Input::default(), &mut |ui| {
            shell.window(ui, &t, |_, modal| page(modal))
        });
        let bg_fill = bench.ui.scene().commands.iter().find_map(|cmd| match cmd {
            PaintCmd::Quad {
                rect,
                fill: Some(morf::geometry::vector::Paint::Solid(c)),
                ..
            } if rect.w >= 479.0 && rect.h >= 379.0 => Some(*c),
            _ => None,
        });
        assert_eq!(
            bg_fill,
            Some(expected_surface),
            "standalone native Overlay sheet must settle onto Tone::Surface"
        );

        // 2. Welded Sidebar Settings sheet uses Tone::Canvas for its rail; Shell::window preserves it.
        let mut welded = Shell::new(host());
        welded.open(ShellModal::Settings);
        let mut bench2 = Bench::new((600.0, 440.0));
        bench2.frame(Input::default(), &mut |ui| {
            welded.window(ui, &t, |_, _| {
                SettingsSpec::new("settings").welded_sidebar(true).into()
            })
        });
        let rail_fill = bench2.ui.scene().commands.iter().find_map(|cmd| match cmd {
            PaintCmd::Quad {
                rect,
                fill: Some(morf::geometry::vector::Paint::Solid(c)),
                ..
            } if rect.w >= 599.0 && rect.h >= 439.0 => Some(*c),
            _ => None,
        });
        assert_eq!(
            rail_fill,
            Some(expected_canvas),
            "welded sidebar native sheet must preserve Tone::Canvas for the rail"
        );
    }

    #[test]
    fn shell_routes_open_logs_to_host_open_folder() {
        use moose_core::diagnostics::LiveDiagnosticsSnapshot;
        use std::path::PathBuf;
        use std::sync::Mutex;

        static OPENED_FOLDER: Mutex<Option<PathBuf>> = Mutex::new(None);
        *OPENED_FOLDER.lock().expect("lock") = None;

        let expected = PathBuf::from("/tmp/morf-shell-diagnostics-logs");
        let snapshot = LiveDiagnosticsSnapshot {
            plugin_id: "com.example.shell".into(),
            plugin_name: "Shell Test".into(),
            plugin_version: "1.0.0".into(),
            git_sha: String::new(),
            monorepo_sha: String::new(),
            format: "CLAP".into(),
            host_name: "Host".into(),
            host_process: "host".into(),
            os: "linux".into(),
            os_version: String::new(),
            cpu_arch: "x86_64".into(),
            cpu_model: String::new(),
            cpu_cores: 8,
            ram_mb: 16384,
            gpu_backend: "Vulkan".into(),
            gpu_adapter: "Test GPU".into(),
            gpu_driver_version: String::new(),
            gpu_vram_mb: 0,
            swapchain_mode: "Fifo".into(),
            display_hz: 60,
            display_scale_pct: 100,
            pacer_mode: "Timer".into(),
            last_milestone: "first_frame_present_ok".into(),
            gpu_error: None,
            ui_never_visible: None,
            blocks_done: 100,
            set_processing_count: 1,
            audio_perf: None,
            auto_upload_enabled: true,
            endpoint_configured: true,
            log_dir: expected.clone(),
            pending_reports: 0,
            submitted_reports: 0,
            breadcrumbs: Vec::new(),
        };

        let host = ShellHost {
            open_url: |_| {},
            open_folder: |path| {
                *OPENED_FOLDER.lock().expect("lock") = Some(path.to_path_buf());
            },
            diagnostics: |on| on.unwrap_or(true),
        };
        let t = Tokens::default();
        let mut shell = Shell::new(host);
        shell.open(ShellModal::Diagnostics);
        let mut bench = Bench::new((640.0, 480.0));

        let show = |shell: &mut Shell, ui: &mut Ui| {
            shell
                .show(ui, &t, |_, _| {
                    DiagnosticsModal::global("Diagnostics")
                        .snapshot(snapshot.clone())
                        .into()
                })
                .unwrap_or_else(|| col([]).full())
        };

        bench.frame(Input::default(), &mut |ui| show(&mut shell, ui));
        let open_logs_pos = centre(bench.rect("diag.open_logs"));
        bench.click(open_logs_pos, &mut |ui| show(&mut shell, ui));

        assert_eq!(
            OPENED_FOLDER.lock().expect("lock").as_ref(),
            Some(&expected),
            "Shell must route DiagnosticsAction::OpenLogs to ShellHost::open_folder"
        );
    }
}

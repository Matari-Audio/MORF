//! A [`Shell`] whose surfaces open in windows of their own where the host allows it, and over the
//! plugin elsewhere.

use std::cell::{RefCell, RefMut};
use std::fmt;
use std::rc::Rc;

use moose_morf::{
    EditorWindows, FloatingWindowRole, PopupWindowHost, PopupWindowSpec, supports_native_popups,
};
use morf::host::View;
use morf::prelude::{El, Key, Mods, Ui};
use morf_kit::Tokens;

use crate::shell::{Shell, ShellHost, ShellPage};
use crate::shell_overlay::ShellModal;

impl ShellHost {
    /// The host of a plugin: links open in the browser, log folders open in the OS file manager,
    /// and every plugin shares the choice about diagnostics.
    pub const PLUGIN: Self = Self {
        open_url: moose_morf::kit::open_url,
        open_folder: |path| {
            let _ = moose_morf::kit::open_folder(path);
        },
        diagnostics: moose_morf::kit::sync_diagnostics_setting,
    };
}

/// Default native popup window size for a full About modal (with changelog).
pub const ABOUT_WINDOW: (u32, u32) = (680, 460);

/// Compact native popup window size for a single-column About modal (no changelog).
pub const ABOUT_COMPACT_WINDOW: (u32, u32) = (380, 260);

/// Maps a [`ShellModal`] to its semantic [`FloatingWindowRole`] so native child windows are
/// attributed accurately in diagnostics without inferring roles from localized titles.
#[must_use]
pub const fn modal_window_role(modal: ShellModal) -> FloatingWindowRole {
    match modal {
        ShellModal::Settings => FloatingWindowRole::Settings,
        ShellModal::About => FloatingWindowRole::About,
        ShellModal::Diagnostics => FloatingWindowRole::Diagnostics,
        ShellModal::License => FloatingWindowRole::License,
        ShellModal::None => FloatingWindowRole::Popup,
    }
}

/// Reason a shell modal fell back from a native floating window to an inline overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupFallbackReason {
    /// Host window capabilities do not allow native floating child windows.
    UnsupportedHost,
    /// Hosted macOS plugins keep License activation inline for reliable input delivery.
    HostedMacOsInline,
    /// Native popup open was refused by the platform window manager.
    PlatformRefused,
    /// An open native child popup window failed while ticking and fell back inline.
    ChildTickFailed,
}

impl fmt::Display for PopupFallbackReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedHost => f.write_str("host does not support native floating popups"),
            Self::HostedMacOsInline => f.write_str("hosted macOS keeps license activation inline"),
            Self::PlatformRefused => f.write_str("platform refused native popup window open"),
            Self::ChildTickFailed => f.write_str("native popup child window failed while ticking"),
        }
    }
}

/// Diagnostic record retained by [`ShellWindows`] when a native popup is refused or falls back
/// to an inline overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PopupRefusalRecord {
    pub modal: ShellModal,
    pub role: FloatingWindowRole,
    pub reason: PopupFallbackReason,
}

impl fmt::Display for PopupRefusalRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} ({:?}): {}", self.modal, self.role, self.reason)
    }
}

/// What a plugin shows in its surfaces, whichever window they are in.
pub trait Pages: 'static {
    /// The look of a window, with its fonts and colours set in `ui`.
    fn tokens(&mut self, ui: &mut Ui) -> Tokens;

    /// What `modal` shows.
    fn page<'a>(&'a mut self, ui: &mut Ui, t: &Tokens, modal: ShellModal) -> ShellPage<'a>;

    /// The first size of the window of `modal`, or `None` to keep it over the plugin.
    fn window(&self, modal: ShellModal) -> Option<(u32, u32)> {
        Some(match modal {
            ShellModal::About => ABOUT_WINDOW,
            ShellModal::Diagnostics => (520, 400),
            _ => (440, 420),
        })
    }
}

/// The surfaces of one plugin and the windows they are in.
#[derive(Debug)]
pub struct ShellWindows<P> {
    name: &'static str,
    windows: EditorWindows,
    popups: PopupWindowHost<ShellModal>,
    shared: Rc<RefCell<Shared<P>>>,
    about_compact: Option<bool>,
    last_popup_refusal: Option<PopupRefusalRecord>,
    reported_fallback_modal: Option<ShellModal>,
    #[cfg(test)]
    hosted_macos_override: Option<bool>,
}

#[derive(Debug)]
struct Shared<P> {
    shell: Shell,
    pages: P,
    /// Whether the user did something in a window that the plugin has not drawn yet.
    acted: bool,
}

impl<P: Pages> ShellWindows<P> {
    /// The surfaces of the plugin `name`.
    #[must_use]
    pub fn new(name: &'static str, windows: EditorWindows, host: ShellHost, pages: P) -> Self {
        let mut popups = PopupWindowHost::new(supports_native_popups(&windows));
        for modal in [
            ShellModal::Settings,
            ShellModal::About,
            ShellModal::Diagnostics,
            ShellModal::License,
        ] {
            popups.set_window_role(modal, modal_window_role(modal));
        }
        Self {
            name,
            popups,
            windows,
            shared: Rc::new(RefCell::new(Shared {
                shell: Shell::new(host),
                pages,
                acted: false,
            })),
            about_compact: None,
            last_popup_refusal: None,
            reported_fallback_modal: None,
            #[cfg(test)]
            hosted_macos_override: None,
        }
    }

    /// Most recent native popup refusal or inline fallback diagnostic, if any.
    #[must_use]
    pub const fn last_popup_refusal(&self) -> Option<PopupRefusalRecord> {
        self.last_popup_refusal
    }

    /// Takes and clears the most recent native popup refusal diagnostic, if any.
    #[must_use]
    pub fn take_popup_refusal(&mut self) -> Option<PopupRefusalRecord> {
        self.last_popup_refusal.take()
    }

    fn is_hosted_macos(&self) -> bool {
        #[cfg(test)]
        if let Some(hosted) = self.hosted_macos_override {
            return hosted;
        }
        self.windows.is_hosted_macos()
    }

    #[cfg(test)]
    fn set_hosted_macos_for_test(&mut self, hosted_macos: bool) {
        self.hosted_macos_override = Some(hosted_macos);
    }

    #[must_use]
    pub fn shell(&self) -> RefMut<'_, Shell> {
        RefMut::map(self.shared.borrow_mut(), |s| &mut s.shell)
    }

    #[must_use]
    pub fn pages(&self) -> RefMut<'_, P> {
        RefMut::map(self.shared.borrow_mut(), |s| &mut s.pages)
    }

    #[must_use]
    pub fn active(&self) -> ShellModal {
        self.shared.borrow().shell.active()
    }

    /// Refresh a native page after its backing data changes, without waking
    /// other windows or redrawing an unchanged page on every host tick.
    pub fn set_content_revision(&mut self, modal: ShellModal, revision: u64) {
        self.popups.set_content_revision(modal, revision);
    }

    /// Whether a surface lies over the plugin, and not in a window of its own.
    #[must_use]
    pub fn covers(&self) -> bool {
        let modal = self.active();
        modal.is_open() && !self.popups.is_key_open(modal)
    }

    /// The open surface over the plugin, or `None` while it is in its own window. Call it on every
    /// frame, after the buttons that open surfaces.
    pub fn show(&mut self, ui: &mut Ui, t: &Tokens) -> Option<El> {
        self.poll();
        let modal = self.active();
        if !modal.is_open() || self.reported_fallback_modal.is_some_and(|m| m != modal) {
            self.reported_fallback_modal = None;
        }
        if modal != ShellModal::About {
            self.about_compact = None;
        }
        let mut size = if modal == ShellModal::License && self.is_hosted_macos() {
            // Keep license activation inline inside hosted macOS plugins where floating child
            // windows can be obscured or rendered unclickable by host window servers.
            self.record_fallback_once(ShellModal::License, PopupFallbackReason::HostedMacOsInline);
            None
        } else {
            modal
                .is_open()
                .then(|| self.shared.borrow().pages.window(modal))
                .flatten()
        };
        if modal == ShellModal::About && size == Some(ABOUT_WINDOW) {
            let compact = *self.about_compact.get_or_insert_with(|| {
                let mut shared = self.shared.borrow_mut();
                matches!(
                    shared.pages.page(ui, t, ShellModal::About),
                    ShellPage::About(about) if !about.has_changelog()
                )
            });
            if compact {
                size = Some(ABOUT_COMPACT_WINDOW);
            }
        }
        let spec = size.map(|size| (modal, self.spec(modal, size)));
        if let Some((m, _)) = &spec {
            self.popups.set_window_role(*m, modal_window_role(*m));
        }
        let was_native = self.popups.is_native_active();
        let shared = &self.shared;
        let native = self.popups.sync(&self.windows, spec.as_slice(), |modal| {
            Box::new(Window {
                modal,
                shared: Rc::clone(shared),
                held: false,
            })
        });
        if !native && let Some((m, _)) = &spec {
            if !supports_native_popups(&self.windows) {
                self.record_fallback_once(*m, PopupFallbackReason::UnsupportedHost);
            } else if was_native && !self.popups.is_native_active() {
                self.record_fallback(*m, PopupFallbackReason::PlatformRefused);
            }
        }
        let Shared { shell, pages, .. } = &mut *self.shared.borrow_mut();
        if native && spec.is_some() {
            self.reported_fallback_modal = None;
            shell.apply(ui);
            return None;
        }
        shell.show(ui, t, |ui, modal| pages.page(ui, t, modal))
    }

    /// Whether a window changed something that the plugin shows, for `View::changed`.
    pub fn changed(&mut self) -> bool {
        self.poll() | std::mem::take(&mut self.shared.borrow_mut().acted)
    }

    fn record_fallback(&mut self, modal: ShellModal, reason: PopupFallbackReason) {
        self.reported_fallback_modal = Some(modal);
        self.last_popup_refusal = Some(PopupRefusalRecord {
            modal,
            role: modal_window_role(modal),
            reason,
        });
    }

    fn record_fallback_once(&mut self, modal: ShellModal, reason: PopupFallbackReason) {
        if self.reported_fallback_modal != Some(modal) {
            self.record_fallback(modal, reason);
        }
    }

    /// Learns which windows opened, failed, or were closed.
    fn poll(&mut self) -> bool {
        let was_native = self.popups.is_native_active();
        let active_modal = self.active();
        let changed = self.popups.poll(&self.windows);
        let failed = self.popups.take_failed();
        let closed = self.popups.take_closed();
        let became_refused = was_native && !self.popups.is_native_active();
        self.apply_poll_outcomes(changed, became_refused, active_modal, &failed, &closed)
    }

    /// Reconciles drained popup outcomes: intentional closes dismiss `shell`, while native popup
    /// failures leave `shell.active()` open so the next `show()` renders inline as a fallback and
    /// retain the refusal diagnostic for callers.
    fn apply_poll_outcomes(
        &mut self,
        changed: bool,
        became_refused: bool,
        active_modal: ShellModal,
        failed: &[ShellModal],
        closed: &[ShellModal],
    ) -> bool {
        if let Some(&modal) = failed.first() {
            self.record_fallback(modal, PopupFallbackReason::ChildTickFailed);
        } else if became_refused && active_modal.is_open() {
            self.record_fallback(active_modal, PopupFallbackReason::PlatformRefused);
        }
        for &modal in closed {
            let shell = &mut self.shared.borrow_mut().shell;
            if shell.active() == modal {
                shell.close();
            }
        }
        changed || !failed.is_empty()
    }

    fn spec(&self, modal: ShellModal, size: (u32, u32)) -> PopupWindowSpec {
        const MIN: (u32, u32) = (320, 220);
        let scale = self
            .shared
            .borrow()
            .shell
            .user_scale()
            .filter(|s| s.is_finite() && *s > 0.0)
            .unwrap_or(1.0)
            .clamp(0.5, 4.0);
        let scaled = |(w, h): (u32, u32)| -> (u32, u32) {
            (
                (w as f32 * scale).round().max(1.0) as u32,
                (h as f32 * scale).round().max(1.0) as u32,
            )
        };
        let size = scaled(size);
        let min = scaled(MIN);
        let name = self.name;
        let title = match modal {
            ShellModal::Settings => format!("{name} Settings"),
            ShellModal::Diagnostics => format!("{name} Diagnostics"),
            ShellModal::License => format!("{name} License"),
            ShellModal::About | ShellModal::None => format!("About {name}"),
        };
        PopupWindowSpec::new(title, size).min_size((min.0.min(size.0), min.1.min(size.1)))
    }
}

/// The window of one surface.
struct Window<P> {
    modal: ShellModal,
    shared: Rc<RefCell<Shared<P>>>,
    /// Whether a button was down at the last frame.
    held: bool,
}

impl<P: Pages> View for Window<P> {
    fn build(&mut self, ui: &mut Ui) -> El {
        let Shared {
            shell,
            pages,
            acted,
        } = &mut *self.shared.borrow_mut();
        let t = pages.tokens(ui);
        if shell.active() != self.modal {
            // It closes when the plugin draws next.
            return El::empty();
        }
        // The plugin draws after what the user does here, but not after each move of the pointer:
        // each of its frames draws this window again.
        let down = ui.last_buttons().primary;
        *acted |= down || self.held || !ui.keys().is_empty();
        self.held = down;
        shell.window(ui, &t, |ui, modal| pages.page(ui, &t, modal))
    }

    fn claims_key(&self, key: &Key, _mods: Mods) -> bool {
        *key == Key::Escape
    }

    fn user_scale_override(&self) -> Option<f32> {
        self.shared.borrow().shell.user_scale()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DiagnosticsModal, SettingsSpec, matari};
    use moose_morf::testing::Harness;
    use moose_morf::{Backdrop, NativeWindow, ParentWindow, PluginWindowManager, WindowCaps};
    use morf::prelude::{Input, col, row};
    use morf_kit_controls::button;

    #[derive(Default)]
    struct Tone {
        license_clicks: usize,
        builds: usize,
    }
    impl Pages for Tone {
        fn tokens(&mut self, _: &mut Ui) -> Tokens {
            Tokens::default()
        }
        fn page<'a>(&'a mut self, ui: &mut Ui, t: &Tokens, modal: ShellModal) -> ShellPage<'a> {
            self.builds += 1;
            match modal {
                ShellModal::About => matari::about("TEST TONE", "1.0.0", "A tone.").into(),
                ShellModal::Diagnostics => DiagnosticsModal::new("Diagnostics", None, &[]).into(),
                ShellModal::License => {
                    let activate = button(ui, t, "license.activate", "Activate").label("Activate");
                    if activate.clicked() {
                        self.license_clicks += 1;
                    }
                    ShellPage::Card(
                        Box::new(col([activate.el()]).id("license.card")),
                        None,
                        true,
                    )
                }
                _ => SettingsSpec::compact("settings").links().into(),
            }
        }
    }

    struct Plugin(ShellWindows<Tone>);
    impl View for Plugin {
        fn build(&mut self, ui: &mut Ui) -> El {
            let t = Tokens::default();
            let open = button(ui, &t, "open", "Settings").label("Settings");
            if open.clicked() {
                self.0.shell().toggle(ShellModal::Settings);
            }
            let license = button(ui, &t, "license", "License").label("License");
            if license.clicked() {
                self.0.shell().toggle(ShellModal::License);
            }
            let bar = row([open.el(), license.el()]);
            col(std::iter::once(bar).chain(self.0.show(ui, &t))).full()
        }
        fn changed(&mut self) -> bool {
            self.0.changed()
        }
    }

    fn plugin(caps: WindowCaps) -> (Harness<Plugin>, EditorWindows) {
        let windows = EditorWindows::headless(caps);
        let host = ShellHost::default();
        let shell = ShellWindows::new("TEST TONE", windows.clone(), host, Tone::default());
        (Harness::new(Plugin(shell), (900, 700)), windows)
    }

    #[test]
    fn a_background_revision_refreshes_an_idle_settings_window_once() {
        let owner = headless_owner(native_caps());
        let mut manager = PluginWindowManager::new(owner.window_caps());
        let (mut h, windows) = plugin(native_caps());
        h.click("open");
        h.frame(Input::default());
        assert!(windows.flush_into(&mut manager, &owner));
        for _ in 0..4 {
            h.view.0.poll();
            let _ = manager.tick_all(1. / 60.);
        }
        let settled = h.view.0.pages().builds;
        assert!(settled > 0);
        h.view.0.set_content_revision(ShellModal::Settings, 7);
        assert!(manager.tick_all(1. / 60.));
        assert_eq!(h.view.0.pages().builds, settled + 1);
        h.view.0.set_content_revision(ShellModal::Settings, 7);
        let _ = manager.tick_all(1. / 60.);
        assert_eq!(h.view.0.pages().builds, settled + 1);
    }

    /// Each surface gets its own window, which leads on to the others and closes from either side.
    #[test]
    fn a_surface_opens_in_a_window_of_its_own() {
        let caps = WindowCaps {
            windows: true,
            transient: true,
            positioning: true,
            backdrop: Backdrop::Opaque,
        };
        let mut owner =
            NativeWindow::open(ParentWindow::Headless, 900, 700, "TEST TONE").expect("a window");
        owner.set_work_area(Some((0, 0, 1920, 1080)));
        owner.set_window_caps(caps);
        let mut manager = PluginWindowManager::new(owner.window_caps());
        let (mut h, windows) = plugin(caps);

        h.click("open");
        h.frame(Input::default());
        assert!(windows.flush_into(&mut manager, &owner));
        assert_eq!(manager.count(), 1);
        assert!(!h.view.0.covers(), "nothing lies over the plugin");
        assert!(h.ui.rect("settings").is_none());

        let window = |h: &Harness<Plugin>, modal| Window {
            modal,
            shared: Rc::clone(&h.view.0.shared),
            held: false,
        };
        let _ = h.view.changed();
        let mut settings = Harness::new(window(&h, ShellModal::Settings), (440, 420));
        settings.frame(Input::default());
        settings.assert_inside(&["settings", "settings.open_about"]);
        assert!(!h.view.changed(), "a window alone does not draw the plugin");
        settings.click("settings.open_about");
        assert!(h.view.changed(), "the plugin follows the window");
        assert_eq!(h.view.0.active(), ShellModal::About);
        h.frame(Input::default());
        assert!(windows.flush_into(&mut manager, &owner));
        assert_eq!(manager.count(), 1);
        let about_id = (1u32..=16)
            .filter_map(moose_morf::WindowId::new)
            .find(|&id| manager.is_open(id))
            .expect("about popup window id");
        assert_eq!(manager.logical_size(about_id), Some(ABOUT_COMPACT_WINDOW));

        let mut about = Harness::new(window(&h, ShellModal::About), ABOUT_COMPACT_WINDOW);
        about.frame(Input::default());
        about.assert_inside(&["about", "about.copy"]);
        about.key(Key::Escape);
        assert!(!h.view.0.active().is_open());
        h.frame(Input::default());
        assert!(windows.flush_into(&mut manager, &owner));
        assert_eq!(manager.count(), 0);
    }

    #[test]
    fn without_windows_a_surface_lies_over_the_plugin() {
        let (mut h, _) = plugin(WindowCaps::default());
        h.click("open");
        h.frame(Input::default());
        assert!(h.view.0.covers());
        h.assert_inside(&["settings"]);
    }

    #[test]
    fn settings_window_fits_without_clipping_at_100_125_150_and_live_resizes_while_open() {
        let caps = WindowCaps {
            windows: true,
            transient: true,
            positioning: true,
            backdrop: Backdrop::Opaque,
        };
        let mut owner =
            NativeWindow::open(ParentWindow::Headless, 900, 700, "TEST TONE").expect("a window");
        owner.set_work_area(Some((0, 0, 1920, 1080)));
        owner.set_window_caps(caps);
        let mut manager = PluginWindowManager::new(owner.window_caps());
        let (mut h, windows) = plugin(caps);

        // Open Settings at 100% scale.
        h.click("open");
        h.frame(Input::default());
        assert!(windows.flush_into(&mut manager, &owner));
        assert_eq!(manager.count(), 1);
        let id = (1u32..=16)
            .filter_map(moose_morf::WindowId::new)
            .find(|&id| manager.is_open(id))
            .expect("settings popup window id");
        assert_eq!(manager.logical_size(id), Some((440, 420)));
        assert_eq!(manager.declared_min_size(id), Some((320, 220)));

        // Verify Settings fits inside its scaled window without clipping at 100%, 125%, and 150%,
        // and that changing `ui_scale_pct` live-resizes the already-open floating popup window.
        for (pct, expected_size, expected_min) in [
            (100_u16, (440_u32, 420_u32), (320_u32, 220_u32)),
            (125_u16, (550_u32, 525_u32), (400_u32, 275_u32)),
            (150_u16, (660_u32, 630_u32), (480_u32, 330_u32)),
        ] {
            h.view.0.shell().settings.common.ui_scale_pct = pct;
            h.frame(Input::default());
            let _ = windows.flush_into(&mut manager, &owner);
            assert_eq!(
                manager.logical_size(id),
                Some(expected_size),
                "open Settings popup must live-resize to {expected_size:?} at {pct}% UI scale"
            );
            assert_eq!(
                manager.declared_min_size(id),
                Some(expected_min),
                "open Settings popup min_size must scale to {expected_min:?} at {pct}% UI scale"
            );
            let _ = manager.tick_all(0.016);

            // Render the popup Window view at the scaled window size with its `user_scale_override`
            // applied and assert every key Settings control lies inside the viewport without clipping.
            let win_view = Window {
                modal: ShellModal::Settings,
                shared: Rc::clone(&h.view.0.shared),
                held: false,
            };
            let scale_override = win_view.user_scale_override();
            let mut driver = morf::host::Driver::new(
                win_view,
                Ui::new(morf::Look::default()),
                morf::Size::new(expected_size.0 as f32, expected_size.1 as f32),
                1.0,
            );
            driver.set_user_scale_override(scale_override);
            let _ = driver.advance(0.016);
            let vp = driver.ui().viewport().layout_size();
            for widget in [
                "settings",
                "settings.open_about",
                "settings.open_diagnostics",
            ] {
                let r = driver
                    .ui()
                    .rect(widget)
                    .unwrap_or_else(|| panic!("missing `{widget}` at {pct}% scale"));
                assert!(
                    r.x >= -0.5
                        && r.y >= -0.5
                        && r.x + r.w <= vp.w + 0.5
                        && r.y + r.h <= vp.h + 0.5,
                    "`{widget}` clipped at {pct}% UI scale: rect={r:?} viewport={vp:?} window={expected_size:?}"
                );
            }
        }
    }

    fn native_caps() -> WindowCaps {
        WindowCaps {
            windows: true,
            transient: true,
            positioning: true,
            backdrop: Backdrop::Opaque,
        }
    }

    fn headless_owner(caps: WindowCaps) -> NativeWindow {
        let mut owner =
            NativeWindow::open(ParentWindow::Headless, 900, 700, "TEST TONE").expect("a window");
        owner.set_work_area(Some((0, 0, 1920, 1080)));
        owner.set_window_caps(caps);
        owner
    }

    #[test]
    fn hosted_macos_keeps_license_inline_while_settings_opens_natively() {
        let caps = native_caps();
        let owner = headless_owner(caps);
        let mut manager = PluginWindowManager::new(owner.window_caps());
        let (mut h, windows) = plugin(caps);
        h.view.0.set_hosted_macos_for_test(true);

        // License stays inline on hosted macOS and remains clickable inside the plugin view.
        h.click("license");
        h.frame(Input::default());
        let _ = windows.flush_into(&mut manager, &owner);
        assert_eq!(
            manager.count(),
            0,
            "hosted macOS must not spawn a native License popup"
        );
        assert!(h.view.0.covers(), "hosted macOS License must render inline");
        h.assert_inside(&["license.card", "license.activate"]);
        h.click("license.activate");
        assert_eq!(h.view.0.pages().license_clicks, 1);

        // Non-License modals still open natively on hosted macOS.
        h.view.0.shell().open(ShellModal::Settings);
        h.frame(Input::default());
        assert!(windows.flush_into(&mut manager, &owner));
        assert_eq!(manager.count(), 1);
        assert!(
            !h.view.0.covers(),
            "Settings must still open in a native popup on hosted macOS"
        );
        assert!(h.ui.rect("settings").is_none());

        // Switching from a native modal back to License closes the native popup and renders inline.
        h.view.0.shell().open(ShellModal::License);
        h.frame(Input::default());
        assert!(windows.flush_into(&mut manager, &owner));
        assert_eq!(manager.count(), 0);
        assert!(h.view.0.covers());
        h.assert_inside(&["license.card", "license.activate"]);
    }

    #[test]
    fn non_hosted_license_opens_natively() {
        let caps = native_caps();
        let owner = headless_owner(caps);
        let mut manager = PluginWindowManager::new(owner.window_caps());
        let (mut h, windows) = plugin(caps);
        assert!(!windows.is_hosted_macos());

        h.click("license");
        h.frame(Input::default());
        assert!(windows.flush_into(&mut manager, &owner));
        assert_eq!(
            manager.count(),
            1,
            "non-hosted License must open in a native popup when supported"
        );
        assert!(!h.view.0.covers());
        assert!(h.ui.rect("license.card").is_none());
    }

    #[test]
    fn popup_failure_recovers_inline_while_intentional_close_dismisses_shell() {
        // 1. Intentional OS window close drains `take_closed()` and closes `shell`.
        let caps = native_caps();
        let owner = headless_owner(caps);
        let mut manager = PluginWindowManager::new(owner.window_caps());
        let (mut h, windows) = plugin(caps);

        h.click("open");
        h.frame(Input::default());
        assert!(windows.flush_into(&mut manager, &owner));
        assert_eq!(manager.count(), 1);
        assert!(!h.view.0.covers());
        // Promote Opening -> Open so OS close events are tracked.
        assert!(h.view.changed());
        let id = (1u32..=16)
            .filter_map(moose_morf::WindowId::new)
            .find(|&id| manager.is_open(id))
            .expect("open settings window id");
        manager
            .window_mut(id)
            .expect("settings native window")
            .push_event(moose_morf::NativeEvent::CloseRequested);
        let _ = manager.tick_all(0.016);
        assert_eq!(manager.count(), 0);
        assert!(windows.sync_from(&mut manager));
        assert!(h.view.changed(), "OS close must wake the main view");
        assert_eq!(h.view.0.active(), ShellModal::None);
        assert!(!h.view.0.covers());

        // Native popups remain active after an intentional close.
        h.click("open");
        h.frame(Input::default());
        assert!(windows.flush_into(&mut manager, &owner));
        assert_eq!(manager.count(), 1);

        // 2. Platform refusal during popup open keeps the modal active and renders inline.
        let mut refusing_manager = PluginWindowManager::new(WindowCaps::default());
        let (mut fallback_h, fallback_windows) = plugin(caps);
        fallback_h.click("license");
        fallback_h.frame(Input::default());
        assert!(fallback_windows.flush_into(&mut refusing_manager, &owner));
        assert_eq!(refusing_manager.count(), 0);
        assert!(
            fallback_h.view.changed(),
            "popup refusal must wake the main view to draw inline fallback"
        );
        assert_eq!(fallback_h.view.0.active(), ShellModal::License);
        assert!(fallback_h.view.0.covers());
        fallback_h.frame(Input::default());
        fallback_h.assert_inside(&["license.card", "license.activate"]);
        fallback_h.click("license.activate");
        assert_eq!(fallback_h.view.0.pages().license_clicks, 1);

        // 3. Child tick failure (`take_failed()`) wakes the main view without closing `shell`,
        //    whereas `take_closed()` dismisses `shell`.
        assert!(
            fallback_h.view.0.apply_poll_outcomes(
                false,
                true,
                ShellModal::License,
                &[ShellModal::License],
                &[],
            ),
            "non-empty `failed` must wake the main view even when `changed` is false"
        );
        assert_eq!(
            fallback_h.view.0.active(),
            ShellModal::License,
            "failed popup must keep the modal active for inline fallback"
        );
        assert!(fallback_h.view.0.covers());
        assert_eq!(
            fallback_h.view.0.last_popup_refusal(),
            Some(PopupRefusalRecord {
                modal: ShellModal::License,
                role: FloatingWindowRole::License,
                reason: PopupFallbackReason::ChildTickFailed,
            })
        );

        let _ = fallback_h.view.0.apply_poll_outcomes(
            false,
            false,
            ShellModal::License,
            &[],
            &[ShellModal::License],
        );
        assert_eq!(
            fallback_h.view.0.active(),
            ShellModal::None,
            "closed popup must dismiss `shell`"
        );
        assert!(!fallback_h.view.0.covers());
    }

    #[test]
    fn semantic_modal_roles_and_refusal_reasons_are_retained() {
        // Every ShellModal variant maps to its semantic FloatingWindowRole.
        assert_eq!(
            modal_window_role(ShellModal::Settings),
            FloatingWindowRole::Settings
        );
        assert_eq!(
            modal_window_role(ShellModal::About),
            FloatingWindowRole::About
        );
        assert_eq!(
            modal_window_role(ShellModal::Diagnostics),
            FloatingWindowRole::Diagnostics
        );
        assert_eq!(
            modal_window_role(ShellModal::License),
            FloatingWindowRole::License
        );
        assert_eq!(
            modal_window_role(ShellModal::None),
            FloatingWindowRole::Popup
        );

        // 1. Unsupported host retains UnsupportedHost refusal with semantic role once per opening.
        let (mut unsupported, _) = plugin(WindowCaps::default());
        unsupported.click("open");
        unsupported.frame(Input::default());
        assert!(unsupported.view.0.covers());
        let rec = unsupported
            .view
            .0
            .take_popup_refusal()
            .expect("unsupported refusal recorded");
        assert_eq!(
            rec,
            PopupRefusalRecord {
                modal: ShellModal::Settings,
                role: FloatingWindowRole::Settings,
                reason: PopupFallbackReason::UnsupportedHost,
            }
        );
        assert!(rec.to_string().contains("Settings"));
        // Subsequent frames while Settings remains open must NOT regenerate the refusal record.
        for _ in 0..3 {
            unsupported.frame(Input::default());
            assert_eq!(unsupported.view.0.take_popup_refusal(), None);
        }
        // Closing and reopening Settings records a fresh fallback transition.
        unsupported.view.0.shell().close();
        unsupported.frame(Input::default());
        unsupported.view.0.shell().open(ShellModal::Settings);
        unsupported.frame(Input::default());
        assert_eq!(
            unsupported.view.0.take_popup_refusal(),
            Some(PopupRefusalRecord {
                modal: ShellModal::Settings,
                role: FloatingWindowRole::Settings,
                reason: PopupFallbackReason::UnsupportedHost,
            })
        );

        // 2. Hosted macOS inline License retains HostedMacOsInline with License role once per opening.
        let caps = native_caps();
        let (mut hosted, _) = plugin(caps);
        hosted.view.0.set_hosted_macos_for_test(true);
        hosted.click("license");
        hosted.frame(Input::default());
        assert_eq!(
            hosted.view.0.take_popup_refusal(),
            Some(PopupRefusalRecord {
                modal: ShellModal::License,
                role: FloatingWindowRole::License,
                reason: PopupFallbackReason::HostedMacOsInline,
            })
        );
        for _ in 0..3 {
            hosted.frame(Input::default());
            assert_eq!(hosted.view.0.take_popup_refusal(), None);
        }
        hosted.view.0.shell().close();
        hosted.frame(Input::default());
        hosted.view.0.shell().open(ShellModal::License);
        hosted.frame(Input::default());
        assert_eq!(
            hosted.view.0.take_popup_refusal(),
            Some(PopupRefusalRecord {
                modal: ShellModal::License,
                role: FloatingWindowRole::License,
                reason: PopupFallbackReason::HostedMacOsInline,
            })
        );

        // 3. Platform refusal during open retains PlatformRefused while recovering inline.
        let owner = headless_owner(caps);
        let mut refusing_manager = PluginWindowManager::new(WindowCaps::default());
        let (mut refused, refused_windows) = plugin(caps);
        refused.view.0.shell().open(ShellModal::Diagnostics);
        refused.frame(Input::default());
        assert!(refused_windows.flush_into(&mut refusing_manager, &owner));
        assert!(refused.view.changed());
        assert_eq!(refused.view.0.active(), ShellModal::Diagnostics);
        assert!(refused.view.0.covers());
        assert_eq!(
            refused.view.0.last_popup_refusal(),
            Some(PopupRefusalRecord {
                modal: ShellModal::Diagnostics,
                role: FloatingWindowRole::Diagnostics,
                reason: PopupFallbackReason::PlatformRefused,
            })
        );
        assert!(refused.view.0.take_popup_refusal().is_some());
        assert_eq!(refused.view.0.last_popup_refusal(), None);

        // 4. Native popups for all 4 modals open cleanly with semantic roles registered.
        let mut manager = PluginWindowManager::new(owner.window_caps());
        let (mut ok, ok_windows) = plugin(caps);
        for modal in [
            ShellModal::Settings,
            ShellModal::About,
            ShellModal::Diagnostics,
            ShellModal::License,
        ] {
            ok.view.0.shell().open(modal);
            ok.frame(Input::default());
            assert!(ok_windows.flush_into(&mut manager, &owner));
            assert_eq!(manager.count(), 1, "expected native popup for {modal:?}");
            assert!(!ok.view.0.covers());
            assert_eq!(ok.view.0.last_popup_refusal(), None);
        }
    }
}

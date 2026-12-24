//! A [`Shell`] whose surfaces open in windows of their own where the host allows it, and over the
//! plugin elsewhere.

use std::cell::{RefCell, RefMut};
use std::rc::Rc;

use moose_morf::{EditorWindows, PopupWindowHost, PopupWindowSpec, supports_native_popups};
use morf::host::View;
use morf::prelude::{El, Key, Mods, Ui};
use morf_kit::Tokens;

use crate::shell::{Shell, ShellHost, ShellPage};
use crate::shell_overlay::ShellModal;

impl ShellHost {
    /// The host of a plugin: links open in the browser, and every plugin shares the choice about
    /// diagnostics.
    pub const PLUGIN: Self = Self {
        open_url: moose_morf::kit::open_url,
        diagnostics: moose_morf::kit::sync_diagnostics_setting,
    };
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
            ShellModal::About => (680, 460),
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
        Self {
            name,
            popups: PopupWindowHost::new(supports_native_popups(&windows)),
            windows,
            shared: Rc::new(RefCell::new(Shared {
                shell: Shell::new(host),
                pages,
                acted: false,
            })),
        }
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
        let size = modal
            .is_open()
            .then(|| self.shared.borrow().pages.window(modal))
            .flatten();
        let spec = size.map(|size| (modal, self.spec(modal, size)));
        let shared = &self.shared;
        let native = self.popups.sync(&self.windows, spec.as_slice(), |modal| {
            Box::new(Window {
                modal,
                shared: Rc::clone(shared),
                held: false,
            })
        });
        let Shared { shell, pages, .. } = &mut *self.shared.borrow_mut();
        if native && spec.is_some() {
            shell.apply(ui);
            return None;
        }
        shell.show(ui, t, |ui, modal| pages.page(ui, t, modal))
    }

    /// Whether a window changed something that the plugin shows, for `View::changed`.
    pub fn changed(&mut self) -> bool {
        self.poll() | std::mem::take(&mut self.shared.borrow_mut().acted)
    }

    /// Learns which windows opened or were closed.
    fn poll(&mut self) -> bool {
        let changed = self.popups.poll(&self.windows);
        for closed in self.popups.take_closed() {
            let shell = &mut self.shared.borrow_mut().shell;
            if shell.active() == closed {
                shell.close();
            }
        }
        changed
    }

    fn spec(&self, modal: ShellModal, size: (u32, u32)) -> PopupWindowSpec {
        const MIN: (u32, u32) = (320, 220);
        let name = self.name;
        let title = match modal {
            ShellModal::Settings => format!("{name} Settings"),
            ShellModal::Diagnostics => format!("{name} Diagnostics"),
            ShellModal::License => format!("{name} License"),
            ShellModal::About | ShellModal::None => format!("About {name}"),
        };
        PopupWindowSpec::new(title, size).min_size((MIN.0.min(size.0), MIN.1.min(size.1)))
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

    struct Tone;
    impl Pages for Tone {
        fn tokens(&mut self, _: &mut Ui) -> Tokens {
            Tokens::default()
        }
        fn page<'a>(&'a mut self, _: &mut Ui, _: &Tokens, modal: ShellModal) -> ShellPage<'a> {
            match modal {
                ShellModal::About => matari::about("TEST TONE", "1.0.0", "A tone.").into(),
                ShellModal::Diagnostics => DiagnosticsModal::new("Diagnostics", None, &[]).into(),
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
            let bar = row([open.el()]);
            col(std::iter::once(bar).chain(self.0.show(ui, &t))).full()
        }
        fn changed(&mut self) -> bool {
            self.0.changed()
        }
    }

    fn plugin(caps: WindowCaps) -> (Harness<Plugin>, EditorWindows) {
        let windows = EditorWindows::headless(caps);
        let host = ShellHost::default();
        let shell = ShellWindows::new("TEST TONE", windows.clone(), host, Tone);
        (Harness::new(Plugin(shell), (900, 700)), windows)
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

        let mut about = Harness::new(window(&h, ShellModal::About), (680, 460));
        about.frame(Input::default());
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
}

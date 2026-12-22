//! End-to-end `morf::Ui` composition and interaction tests for `morf-kit-shell`:
//! `PluginShellOverlay`, `settings_panel`, `about_modal`, `diagnostics_panel`, `license_pill`,
//! `license_panel`, and `license_modal` across `Tokens::{studio, graphite, obsidian}()`.

use morf::prelude::{El, Input, Key, KeyPress, Mods, col, stack};
use morf::{Ui, Vec2};
use morf_kit::Tokens;
use morf_kit::testing::{Bench, centre};
use morf_kit_controls::{Variant, button};
use morf_kit_shell::{
    AboutLink, AboutSpec, AboutState, ActivityItem, ActivitySeverity, BuildInfo, DiagnosticsAction,
    DiagnosticsMetrics, DiagnosticsSpec, DiagnosticsState, LicenseAction, LicenseCapabilities,
    LicenseConfirm, LicenseDeviceRow, LicenseLinkCta, LicenseState, LicenseStatusKind,
    LicenseViewModel, OVERLAY_SCRIM_ID, PluginShellOverlay, ReportTarget, SettingsLayout,
    SettingsSpec, SettingsState, SettingsTab, ShellModal, about_modal, diagnostics_panel,
    license_card, license_modal, license_panel, license_pill, modal_card, settings_panel,
    shell_overlay_frame,
};

fn press_key(b: &mut Bench, key: Key, build: &mut dyn FnMut(&mut Ui) -> El) {
    b.frame(
        Input {
            keys: vec![KeyPress {
                key,
                mods: Mods::default(),
            }],
            ..Input::default()
        },
        build,
    );
}

fn full_license_vm() -> LicenseViewModel {
    LicenseViewModel {
        status: LicenseStatusKind::Trial {
            headline: "Trial Active".into(),
            remaining: "14 days left".into(),
        },
        capabilities: LicenseCapabilities {
            online_key: true,
            offline_file: true,
            trial: true,
            manage_devices: true,
            storefront_refresh: true,
        },
        key_placeholder: "XXXX-XXXX-XXXX-XXXX".into(),
        error_banner: Some("Activation server unreachable".into()),
        info_banner: Some("Offline activation is also available.".into()),
        busy: false,
        primary_cta: Some(LicenseLinkCta {
            label: "Manage Account".into(),
            url: "https://example.org/account".into(),
        }),
        secondary_cta: Some(LicenseLinkCta {
            label: "Purchase License".into(),
            url: "https://example.org/buy".into(),
        }),
        storefront_refresh_label: Some("Refresh Storefront".into()),
        devices: vec![
            LicenseDeviceRow {
                id: "dev-1".into(),
                label: "Studio Workstation".into(),
                platform: "Linux x86_64".into(),
                last_seen: "Active now".into(),
                is_current: true,
            },
            LicenseDeviceRow {
                id: "dev-2".into(),
                label: "Stage Laptop".into(),
                platform: "macOS arm64".into(),
                last_seen: "2 days ago".into(),
                is_current: false,
            },
        ],
        show_deactivate_current: true,
    }
}

struct ShellHarness {
    tokens: Tokens,
    overlay: PluginShellOverlay,
    settings: SettingsState,
    about: AboutState,
    diag: DiagnosticsState,
    bg_clicks: usize,
    build_info: BuildInfo,
    links: Vec<AboutLink>,
    metrics: DiagnosticsMetrics,
    activity: Vec<ActivityItem>,
    target: ReportTarget,
}

impl ShellHarness {
    fn new() -> Self {
        Self {
            tokens: Tokens::studio(),
            overlay: PluginShellOverlay::new(),
            settings: SettingsState::default(),
            about: AboutState::default(),
            diag: DiagnosticsState::default(),
            bg_clicks: 0,
            build_info: BuildInfo {
                app_name: "WaveSynth".into(),
                version: "1.4.0".into(),
                revision: Some("deadbee".into()),
                ..BuildInfo::default()
            },
            links: vec![AboutLink {
                label: "Docs".into(),
                url: "https://example.org/docs".into(),
            }],
            metrics: DiagnosticsMetrics {
                cpu_pct: Some(21.5),
                voices: Some(6),
                xruns: Some(0),
                ..DiagnosticsMetrics::default()
            },
            activity: vec![ActivityItem {
                timestamp: "10:00:00".into(),
                severity: ActivitySeverity::Info,
                message: "Engine initialized".into(),
            }],
            target: ReportTarget::None,
        }
    }

    fn build(&mut self, ui: &mut Ui) -> El {
        let tokens = &self.tokens;
        let bg_btn = button(ui, tokens, "bg.action", "Background Action")
            .label("Background Action")
            .variant(Variant::Soft);
        if bg_btn.clicked() {
            self.bg_clicks += 1;
        }
        let base = col([bg_btn.el()]).pad(tokens.space.m).full();
        let active_el = self
            .overlay
            .render_with(ui, tokens, true, |ui, modal| match modal {
                ShellModal::Settings => {
                    let out = settings_panel(
                        ui,
                        tokens,
                        &mut self.settings,
                        SettingsSpec::new("settings"),
                    );
                    (out.el, out.floating, out.open)
                }
                ShellModal::About => {
                    let out = about_modal(
                        ui,
                        tokens,
                        &mut self.about,
                        AboutSpec {
                            id: "about",
                            build: &self.build_info,
                            summary: Some("Zero-branding synth shell"),
                            changelog_md: Some("## 1.4.0\n- Unified overlay coordinator\n"),
                            full_changelog_url: None,
                            brand: None,
                            links: &self.links,
                            logo: None,
                        },
                    );
                    (out.el, None, out.open)
                }
                ShellModal::Diagnostics => {
                    let out = diagnostics_panel(
                        ui,
                        tokens,
                        &mut self.diag,
                        &DiagnosticsSpec {
                            id: "diag",
                            sys_info: "WaveSynth 1.4.0",
                            metrics: &self.metrics,
                            activity: &self.activity,
                            report_target: &self.target,
                        },
                    );
                    let card = modal_card(
                        tokens,
                        "diag.modal",
                        "Diagnostics",
                        None,
                        out.el,
                        tokens.text.body * 44.0,
                        tokens.text.body * 34.0,
                    );
                    (card, None, true)
                }
                ShellModal::License | ShellModal::None => unreachable!(),
            });
        if let Some(ov) = active_el {
            stack([base, ov]).full()
        } else {
            base
        }
    }
}

#[test]
fn overlay_switches_modals_exclusively_and_dismisses_via_escape_and_scrim() {
    let mut h = ShellHarness::new();
    let mut bench = Bench::new((960.0, 680.0));

    // Baseline: no modal open, background action clickable.
    bench.frame(Input::default(), &mut |ui| h.build(ui));
    let bg_pos = centre(bench.rect("bg.action"));
    bench.click(bg_pos, &mut |ui| h.build(ui));
    assert_eq!(h.bg_clicks, 1);

    // Opening Settings shows modal over scrim and blocks background clicks.
    h.overlay.open(ShellModal::Settings);
    bench.frame(Input::default(), &mut |ui| h.build(ui));
    assert!(bench.rect("settings").w > 100.0);
    assert!(bench.rect(OVERLAY_SCRIM_ID).w >= 959.0);
    // Clicking the scrim dismisses the modal without clicking through to the background button.
    bench.click(Vec2::new(6.0, 6.0), &mut |ui| h.build(ui));
    assert_eq!(h.overlay.active(), ShellModal::None);
    assert_eq!(h.bg_clicks, 1);

    // Opening About replaces Settings cleanly.
    h.overlay.open(ShellModal::Settings);
    h.overlay.open(ShellModal::About);
    assert_eq!(h.overlay.active(), ShellModal::About);
    bench.frame(Input::default(), &mut |ui| h.build(ui));
    let about_rect = bench.rect("about");
    assert!(about_rect.w > 100.0 && about_rect.h > 100.0);

    // Clicking inside the modal card does NOT dismiss it.
    bench.click(
        Vec2::new(about_rect.x + 12.0, about_rect.y + 12.0),
        &mut |ui| h.build(ui),
    );
    assert_eq!(h.overlay.active(), ShellModal::About);

    // Toggling Diagnostics replaces About, and toggling Diagnostics again closes it.
    h.overlay.toggle(ShellModal::Diagnostics);
    assert_eq!(h.overlay.active(), ShellModal::Diagnostics);
    bench.frame(Input::default(), &mut |ui| h.build(ui));
    assert!(bench.rect("diag.modal").w > 100.0);
    h.overlay.toggle(ShellModal::Diagnostics);
    assert_eq!(h.overlay.active(), ShellModal::None);

    // Escape closes an open dismissible modal.
    h.overlay.open(ShellModal::About);
    bench.frame(Input::default(), &mut |ui| h.build(ui));
    press_key(&mut bench, Key::Escape, &mut |ui| h.build(ui));
    assert_eq!(h.overlay.active(), ShellModal::None);
}

#[test]
fn overlay_hoisted_settings_popup_renders_above_card_and_escape_closes_popup_first() {
    let tokens = Tokens::graphite();
    let mut overlay = PluginShellOverlay::new();
    overlay.open(ShellModal::Settings);
    let mut settings_state = SettingsState::default();
    let mut last_changed = false;

    let mut bench = Bench::new((900.0, 640.0));
    let step = |ui: &mut Ui,
                overlay: &mut PluginShellOverlay,
                settings_state: &mut SettingsState,
                last_changed: &mut bool| {
        let ov = overlay.render_with(ui, &tokens, true, |ui, _| {
            let out = settings_panel(ui, &tokens, settings_state, SettingsSpec::new("settings"));
            *last_changed = out.changed;
            (out.el, out.floating, out.open)
        });
        ov.unwrap_or_else(|| col([]).full())
    };

    bench.frame(Input::default(), &mut |ui| {
        step(ui, &mut overlay, &mut settings_state, &mut last_changed)
    });
    assert_eq!(settings_state.common.ui_scale_pct, 100);

    // Open UI scale dropdown -> hoisted popup renders above card with valid bounds.
    let trig_rect = bench.rect("settings.common.scale");
    bench.click(centre(trig_rect), &mut |ui| {
        step(ui, &mut overlay, &mut settings_state, &mut last_changed)
    });
    assert!(settings_state.scale_menu_open);
    let menu_rect = bench.rect("settings.common.scale:menu");
    assert!(
        menu_rect.w >= trig_rect.w - 0.5 && menu_rect.h > 0.0,
        "hoisted popup rect {menu_rect:?} should match or exceed trigger {trig_rect:?}"
    );

    // Pick "125%" (index 2) -> updates scale, closes popup, keeps Settings modal open.
    let opt_rect = bench.rect("settings.common.scale:2");
    bench.click(centre(opt_rect), &mut |ui| {
        step(ui, &mut overlay, &mut settings_state, &mut last_changed)
    });
    assert_eq!(settings_state.common.ui_scale_pct, 125);
    assert!(last_changed);
    assert!(!settings_state.scale_menu_open);
    assert_eq!(overlay.active(), ShellModal::Settings);

    // Re-open dropdown -> single scrim click closes ONLY the popup, keeping Settings modal open.
    let trig_center = centre(bench.rect("settings.common.scale"));
    bench.click(trig_center, &mut |ui| {
        step(ui, &mut overlay, &mut settings_state, &mut last_changed)
    });
    assert!(settings_state.scale_menu_open);
    bench.click(Vec2::new(6.0, 6.0), &mut |ui| {
        step(ui, &mut overlay, &mut settings_state, &mut last_changed)
    });
    assert!(!settings_state.scale_menu_open);
    assert_eq!(
        overlay.active(),
        ShellModal::Settings,
        "first scrim click while popup is open must close only the popup"
    );

    // Second scrim click closes Settings modal.
    bench.click(Vec2::new(6.0, 6.0), &mut |ui| {
        step(ui, &mut overlay, &mut settings_state, &mut last_changed)
    });
    assert_eq!(overlay.active(), ShellModal::None);

    // Reopen modal, open dropdown -> Escape closes popup FIRST, keeping Settings modal open.
    overlay.open(ShellModal::Settings);
    bench.frame(Input::default(), &mut |ui| {
        step(ui, &mut overlay, &mut settings_state, &mut last_changed)
    });
    let trig_center = centre(bench.rect("settings.common.scale"));
    bench.click(trig_center, &mut |ui| {
        step(ui, &mut overlay, &mut settings_state, &mut last_changed)
    });
    assert!(settings_state.scale_menu_open);
    press_key(&mut bench, Key::Escape, &mut |ui| {
        step(ui, &mut overlay, &mut settings_state, &mut last_changed)
    });
    assert!(!settings_state.scale_menu_open);
    assert_eq!(overlay.active(), ShellModal::Settings);

    // Second Escape closes Settings modal.
    press_key(&mut bench, Key::Escape, &mut |ui| {
        step(ui, &mut overlay, &mut settings_state, &mut last_changed)
    });
    assert_eq!(overlay.active(), ShellModal::None);
}

#[test]
fn settings_scale_popup_clears_on_keyboard_tab_switch_and_modal_reopen() {
    let tokens = Tokens::studio();
    let mut overlay = PluginShellOverlay::new();
    overlay.open(ShellModal::Settings);
    let mut settings_state = SettingsState::default();
    let mut has_floating = false;

    let mut bench = Bench::new((900.0, 640.0));
    let step = |ui: &mut Ui,
                overlay: &mut PluginShellOverlay,
                settings_state: &mut SettingsState,
                has_floating: &mut bool| {
        let ov = overlay.render_with(ui, &tokens, true, |ui, _| {
            let mut spec = SettingsSpec::new("settings");
            spec.custom_tabs
                .push(SettingsTab::new("audio", "Audio", col([])));
            let out = settings_panel(ui, &tokens, settings_state, spec);
            *has_floating = out.floating.is_some();
            (out.el, out.floating, out.open)
        });
        ov.unwrap_or_else(|| col([]).full())
    };

    bench.frame(Input::default(), &mut |ui| {
        step(ui, &mut overlay, &mut settings_state, &mut has_floating)
    });
    // Open scale dropdown.
    let trig = centre(bench.rect("settings.common.scale"));
    bench.click(trig, &mut |ui| {
        step(ui, &mut overlay, &mut settings_state, &mut has_floating)
    });
    assert!(settings_state.scale_menu_open);
    assert!(has_floating);

    // Tab until "settings.tab.audio" has keyboard focus, then press Enter to switch tabs.
    for _ in 0..16 {
        if bench.ui.focused("settings.tab.audio") {
            break;
        }
        press_key(&mut bench, Key::Tab, &mut |ui| {
            step(ui, &mut overlay, &mut settings_state, &mut has_floating)
        });
    }
    assert!(
        bench.ui.focused("settings.tab.audio"),
        "expected keyboard Tab to reach Audio tab"
    );
    press_key(&mut bench, Key::Enter, &mut |ui| {
        step(ui, &mut overlay, &mut settings_state, &mut has_floating)
    });
    assert_eq!(settings_state.active_tab, 1);
    assert!(!settings_state.scale_menu_open);
    assert!(!has_floating);

    // Switch back to General tab, re-open dropdown, then close & reopen modal programmatically.
    let gen_tab = centre(bench.rect("settings.tab.common"));
    bench.click(gen_tab, &mut |ui| {
        step(ui, &mut overlay, &mut settings_state, &mut has_floating)
    });
    let trig = centre(bench.rect("settings.common.scale"));
    bench.click(trig, &mut |ui| {
        step(ui, &mut overlay, &mut settings_state, &mut has_floating)
    });
    assert!(settings_state.scale_menu_open);

    // Programmatic close + clear + reopen must not resurrect a stale popup.
    overlay.close();
    settings_state.scale_menu_open = false;
    bench.frame(Input::default(), &mut |ui| {
        step(ui, &mut overlay, &mut settings_state, &mut has_floating)
    });
    overlay.open(ShellModal::Settings);
    bench.frame(Input::default(), &mut |ui| {
        step(ui, &mut overlay, &mut settings_state, &mut has_floating)
    });
    assert!(!settings_state.scale_menu_open);
    assert!(!has_floating);
}

#[test]
fn license_panel_embeds_in_settings_tab_and_exercises_real_entry_and_actions() {
    let tokens = Tokens::obsidian();
    let mut settings_state = SettingsState::default();
    let mut license_state = LicenseState::new();
    let mut vm = full_license_vm();
    let mut last_action: Option<LicenseAction> = None;

    let mut bench = Bench::new((900.0, 660.0));
    let step = |ui: &mut Ui,
                settings_state: &mut SettingsState,
                license_state: &mut LicenseState,
                vm: &LicenseViewModel,
                last_action: &mut Option<LicenseAction>| {
        let (lic_el, lic_action) = license_panel(ui, &tokens, license_state, vm);
        *last_action = lic_action;
        let mut spec = SettingsSpec::new("settings");
        spec.custom_tabs
            .push(SettingsTab::new("license", "Account / License", lic_el));
        let out = settings_panel(ui, &tokens, settings_state, spec);
        if let Some(pop) = out.floating {
            stack([out.el, pop]).full()
        } else {
            out.el
        }
    };

    bench.frame(Input::default(), &mut |ui| {
        step(
            ui,
            &mut settings_state,
            &mut license_state,
            &vm,
            &mut last_action,
        )
    });

    // Switch to the embedded "Account / License" tab.
    let tab_pos = centre(bench.rect("settings.tab.license"));
    bench.click(tab_pos, &mut |ui| {
        step(
            ui,
            &mut settings_state,
            &mut license_state,
            &vm,
            &mut last_action,
        )
    });
    assert_eq!(settings_state.active_tab, 1);

    // Empty or whitespace-only key submission (via Enter or Activate click) emits None.
    let key_pos = centre(bench.rect("license.key"));
    bench.click(key_pos, &mut |ui| {
        step(
            ui,
            &mut settings_state,
            &mut license_state,
            &vm,
            &mut last_action,
        )
    });
    press_key(&mut bench, Key::Enter, &mut |ui| {
        step(
            ui,
            &mut settings_state,
            &mut license_state,
            &vm,
            &mut last_action,
        )
    });
    assert_eq!(last_action, None);

    bench.click(key_pos, &mut |ui| {
        step(
            ui,
            &mut settings_state,
            &mut license_state,
            &vm,
            &mut last_action,
        )
    });
    bench.frame(
        Input {
            text: "   ".into(),
            ..Input::default()
        },
        &mut |ui| {
            step(
                ui,
                &mut settings_state,
                &mut license_state,
                &vm,
                &mut last_action,
            )
        },
    );
    let act_pos = centre(bench.rect("license.activate"));
    bench.click(act_pos, &mut |ui| {
        step(
            ui,
            &mut settings_state,
            &mut license_state,
            &vm,
            &mut last_action,
        )
    });
    assert_eq!(last_action, None);
    license_state.clear_key();

    // Click real morf_kit_entry::entry, type a key with surrounding spaces, and press Enter.
    let key_pos = centre(bench.rect("license.key"));
    bench.click(key_pos, &mut |ui| {
        step(
            ui,
            &mut settings_state,
            &mut license_state,
            &vm,
            &mut last_action,
        )
    });
    bench.frame(
        Input {
            text: "  ABCD-1234-EFGH-5678  ".into(),
            ..Input::default()
        },
        &mut |ui| {
            step(
                ui,
                &mut settings_state,
                &mut license_state,
                &vm,
                &mut last_action,
            )
        },
    );
    assert_eq!(license_state.key_buffer, "  ABCD-1234-EFGH-5678  ");
    assert!(license_state.entry.caret > 0);
    press_key(&mut bench, Key::Enter, &mut |ui| {
        step(
            ui,
            &mut settings_state,
            &mut license_state,
            &vm,
            &mut last_action,
        )
    });
    assert_eq!(
        last_action,
        Some(LicenseAction::ActivateKey("ABCD-1234-EFGH-5678".into()))
    );

    // Clicking the explicit Activate button emits the trimmed key as well.
    let act_pos = centre(bench.rect("license.activate"));
    bench.click(act_pos, &mut |ui| {
        step(
            ui,
            &mut settings_state,
            &mut license_state,
            &vm,
            &mut last_action,
        )
    });
    assert_eq!(
        last_action,
        Some(LicenseAction::ActivateKey("ABCD-1234-EFGH-5678".into()))
    );

    // Secondary actions & CTAs.
    for (id, expected) in [
        ("license.start_trial", LicenseAction::StartTrial),
        ("license.import_file", LicenseAction::ImportFile),
        ("license.copy_request", LicenseAction::CopyRequest),
        ("license.refresh", LicenseAction::RefreshStorefront),
        ("license.retry", LicenseAction::Retry),
        (
            "license.cta.primary",
            LicenseAction::OpenUrl("https://example.org/account".into()),
        ),
        (
            "license.cta.secondary",
            LicenseAction::OpenUrl("https://example.org/buy".into()),
        ),
    ] {
        let pos = centre(bench.rect(id));
        bench.click(pos, &mut |ui| {
            step(
                ui,
                &mut settings_state,
                &mut license_state,
                &vm,
                &mut last_action,
            )
        });
        assert_eq!(last_action, Some(expected), "failed action for {id}");
    }

    // Busy flag suppresses duplicate activation/action triggers.
    vm.busy = true;
    bench.frame(Input::default(), &mut |ui| {
        step(
            ui,
            &mut settings_state,
            &mut license_state,
            &vm,
            &mut last_action,
        )
    });
    let act_pos = centre(bench.rect("license.activate"));
    bench.click(act_pos, &mut |ui| {
        step(
            ui,
            &mut settings_state,
            &mut license_state,
            &vm,
            &mut last_action,
        )
    });
    assert_eq!(last_action, None);
    let trial_pos = centre(bench.rect("license.start_trial"));
    bench.click(trial_pos, &mut |ui| {
        step(
            ui,
            &mut settings_state,
            &mut license_state,
            &vm,
            &mut last_action,
        )
    });
    assert_eq!(last_action, None);
}

#[test]
fn license_panel_device_deactivation_requires_two_step_confirmation() {
    let tokens = Tokens::studio();
    let mut state = LicenseState::new();
    let mut vm = full_license_vm();
    let mut last_action: Option<LicenseAction> = None;

    let mut bench = Bench::new((720.0, 560.0));
    let step = |ui: &mut Ui,
                state: &mut LicenseState,
                vm: &LicenseViewModel,
                last_action: &mut Option<LicenseAction>| {
        let (el, action) = license_panel(ui, &tokens, state, vm);
        *last_action = action;
        col([el]).pad(tokens.space.m).full()
    };

    bench.frame(Input::default(), &mut |ui| {
        step(ui, &mut state, &vm, &mut last_action)
    });

    // Step 1 on dev-2: opens inline confirmation, does not emit yet.
    let p = centre(bench.rect("license.device.dev-2.deactivate"));
    bench.click(p, &mut |ui| step(ui, &mut state, &vm, &mut last_action));
    assert_eq!(
        state.confirm,
        LicenseConfirm::DeactivateDevice("dev-2".into())
    );
    assert_eq!(last_action, None);

    // Clicking dev-1 deactivate switches confirmation cleanly to dev-1 (only dev-1 confirms,
    // dev-2 immediately returns to its normal Deactivate button on the same frame).
    let p = centre(bench.rect("license.device.dev-1.deactivate"));
    bench.click(p, &mut |ui| step(ui, &mut state, &vm, &mut last_action));
    assert_eq!(
        state.confirm,
        LicenseConfirm::DeactivateDevice("dev-1".into())
    );
    assert!(bench.ui.rect("license.device.dev-1.confirm").is_some());
    assert!(bench.ui.rect("license.device.dev-2.confirm").is_none());
    assert!(bench.ui.rect("license.device.dev-2.deactivate").is_some());

    // Cancel clears confirmation cleanly.
    let p = centre(bench.rect("license.device.dev-1.cancel"));
    bench.click(p, &mut |ui| step(ui, &mut state, &vm, &mut last_action));
    assert_eq!(state.confirm, LicenseConfirm::None);
    assert_eq!(last_action, None);

    // Step 1 -> Step 2 Confirm emits DeactivateDevice("dev-2").
    let p = centre(bench.rect("license.device.dev-2.deactivate"));
    bench.click(p, &mut |ui| step(ui, &mut state, &vm, &mut last_action));
    let p = centre(bench.rect("license.device.dev-2.confirm"));
    bench.click(p, &mut |ui| step(ui, &mut state, &vm, &mut last_action));
    assert_eq!(
        last_action,
        Some(LicenseAction::DeactivateDevice("dev-2".into()))
    );
    assert_eq!(state.confirm, LicenseConfirm::None);

    // Firing a non-confirm action clears any pending inline confirmation.
    let p = centre(bench.rect("license.device.dev-2.deactivate"));
    bench.click(p, &mut |ui| step(ui, &mut state, &vm, &mut last_action));
    assert_eq!(
        state.confirm,
        LicenseConfirm::DeactivateDevice("dev-2".into())
    );
    let p = centre(bench.rect("license.start_trial"));
    bench.click(p, &mut |ui| step(ui, &mut state, &vm, &mut last_action));
    assert_eq!(last_action, Some(LicenseAction::StartTrial));
    assert_eq!(state.confirm, LicenseConfirm::None);

    // If the target device disappears from `vm.devices`, `state.confirm` is sanitized to None.
    let p = centre(bench.rect("license.device.dev-2.deactivate"));
    bench.click(p, &mut |ui| step(ui, &mut state, &vm, &mut last_action));
    assert_eq!(
        state.confirm,
        LicenseConfirm::DeactivateDevice("dev-2".into())
    );
    vm.devices.retain(|d| d.id != "dev-2");
    bench.frame(Input::default(), &mut |ui| {
        step(ui, &mut state, &vm, &mut last_action)
    });
    assert_eq!(state.confirm, LicenseConfirm::None);

    // Deactivate current device two-step flow.
    let p = centre(bench.rect("license.deactivate_current"));
    bench.click(p, &mut |ui| step(ui, &mut state, &vm, &mut last_action));
    assert_eq!(state.confirm, LicenseConfirm::DeactivateCurrent);
    assert_eq!(last_action, None);
    let p = centre(bench.rect("license.deactivate_current.confirm"));
    bench.click(p, &mut |ui| step(ui, &mut state, &vm, &mut last_action));
    assert_eq!(last_action, Some(LicenseAction::DeactivateCurrent));
    assert_eq!(state.confirm, LicenseConfirm::None);
}

#[test]
fn escape_in_embedded_license_entry_blurs_without_closing_settings_or_overlay() {
    let tokens = Tokens::studio();
    let mut overlay = PluginShellOverlay::new();
    overlay.open(ShellModal::Settings);
    let mut settings_state = SettingsState {
        active_tab: 1,
        ..SettingsState::default()
    };
    let mut license_state = LicenseState::new();
    license_state.key_buffer = "ORIG-KEY".into();
    let vm = full_license_vm();

    let mut bench = Bench::new((900.0, 660.0));
    let step = |ui: &mut Ui,
                overlay: &mut PluginShellOverlay,
                settings_state: &mut SettingsState,
                license_state: &mut LicenseState| {
        let ov = overlay.render_with(ui, &tokens, true, |ui, _| {
            let (lic_el, _) = license_panel(ui, &tokens, license_state, &vm);
            let mut spec = SettingsSpec::new("settings");
            spec.custom_tabs
                .push(SettingsTab::new("license", "Account / License", lic_el));
            let out = settings_panel(ui, &tokens, settings_state, spec);
            (out.el, out.floating, out.open)
        });
        ov.unwrap_or_else(|| col([]).full())
    };

    bench.frame(Input::default(), &mut |ui| {
        step(ui, &mut overlay, &mut settings_state, &mut license_state)
    });
    let key_pos = centre(bench.rect("license.key"));
    bench.click(key_pos, &mut |ui| {
        step(ui, &mut overlay, &mut settings_state, &mut license_state)
    });
    bench.frame(
        Input {
            text: "-DRAFT".into(),
            ..Input::default()
        },
        &mut |ui| step(ui, &mut overlay, &mut settings_state, &mut license_state),
    );
    assert_eq!(license_state.key_buffer, "ORIG-KEY-DRAFT");

    // First Escape blurs & restores the key entry WITHOUT closing Settings or PluginShellOverlay.
    press_key(&mut bench, Key::Escape, &mut |ui| {
        step(ui, &mut overlay, &mut settings_state, &mut license_state)
    });
    assert!(license_state.consumed_escape());
    assert_eq!(license_state.key_buffer, "ORIG-KEY");
    assert_eq!(overlay.active(), ShellModal::Settings);

    // Second Escape closes the Settings modal cleanly.
    press_key(&mut bench, Key::Escape, &mut |ui| {
        step(ui, &mut overlay, &mut settings_state, &mut license_state)
    });
    assert!(!license_state.consumed_escape());
    assert_eq!(overlay.active(), ShellModal::None);
}

#[test]
fn shell_modal_license_composes_cleanly_through_plugin_shell_overlay() {
    let tokens = Tokens::obsidian();
    let mut overlay = PluginShellOverlay::new();
    overlay.open(ShellModal::License);
    let mut license_state = LicenseState::new();
    let vm = full_license_vm();
    let mut dismissible = true;
    let mut last_action: Option<LicenseAction> = None;

    let mut bench = Bench::new((900.0, 660.0));
    let step = |ui: &mut Ui,
                overlay: &mut PluginShellOverlay,
                license_state: &mut LicenseState,
                dismissible: bool,
                last_action: &mut Option<LicenseAction>| {
        let ov = overlay.render_with(ui, &tokens, dismissible, |ui, modal| {
            assert_eq!(modal, ShellModal::License);
            let out = license_card(ui, &tokens, license_state, &vm, dismissible);
            *last_action = out.action;
            (out.el, None, !out.dismissed)
        });
        ov.unwrap_or_else(|| col([]).full())
    };

    bench.frame(Input::default(), &mut |ui| {
        step(
            ui,
            &mut overlay,
            &mut license_state,
            dismissible,
            &mut last_action,
        )
    });
    assert!(bench.rect("license.modal").w > 100.0);
    assert!(bench.rect(OVERLAY_SCRIM_ID).w >= 899.0);

    // Escape while editing key entry blurs entry first without closing ShellModal::License.
    let key_pos = centre(bench.rect("license.key"));
    bench.click(key_pos, &mut |ui| {
        step(
            ui,
            &mut overlay,
            &mut license_state,
            dismissible,
            &mut last_action,
        )
    });
    bench.frame(
        Input {
            text: "TEMP".into(),
            ..Input::default()
        },
        &mut |ui| {
            step(
                ui,
                &mut overlay,
                &mut license_state,
                dismissible,
                &mut last_action,
            )
        },
    );
    press_key(&mut bench, Key::Escape, &mut |ui| {
        step(
            ui,
            &mut overlay,
            &mut license_state,
            dismissible,
            &mut last_action,
        )
    });
    assert_eq!(overlay.active(), ShellModal::License);
    assert_eq!(license_state.key_buffer, "");

    // Second Escape closes ShellModal::License.
    press_key(&mut bench, Key::Escape, &mut |ui| {
        step(
            ui,
            &mut overlay,
            &mut license_state,
            dismissible,
            &mut last_action,
        )
    });
    assert_eq!(overlay.active(), ShellModal::None);

    // Blocking gate through PluginShellOverlay ignores Escape and scrim click.
    dismissible = false;
    overlay.open(ShellModal::License);
    bench.frame(Input::default(), &mut |ui| {
        step(
            ui,
            &mut overlay,
            &mut license_state,
            dismissible,
            &mut last_action,
        )
    });
    press_key(&mut bench, Key::Escape, &mut |ui| {
        step(
            ui,
            &mut overlay,
            &mut license_state,
            dismissible,
            &mut last_action,
        )
    });
    bench.click(Vec2::new(6.0, 6.0), &mut |ui| {
        step(
            ui,
            &mut overlay,
            &mut license_state,
            dismissible,
            &mut last_action,
        )
    });
    assert_eq!(overlay.active(), ShellModal::License);
}

#[test]
fn license_modal_blocking_gate_ignores_escape_and_scrim_while_dismissible_closes() {
    let tokens = Tokens::studio();
    let mut state = LicenseState::new();
    let vm = LicenseViewModel {
        status: LicenseStatusKind::Locked {
            headline: "Activation Required".into(),
            detail: "Enter a license key to unlock audio processing.".into(),
        },
        capabilities: LicenseCapabilities {
            online_key: true,
            trial: true,
            ..LicenseCapabilities::default()
        },
        ..LicenseViewModel::default()
    };
    let mut dismissible = false;
    let mut last_action = None;
    let mut last_dismissed = false;

    let mut bench = Bench::new((860.0, 620.0));
    let step = |ui: &mut Ui,
                state: &mut LicenseState,
                dismissible: bool,
                last_action: &mut Option<LicenseAction>,
                last_dismissed: &mut bool| {
        let out = license_modal(ui, &tokens, state, &vm, dismissible);
        *last_action = out.action;
        *last_dismissed = out.dismissed;
        out.el
    };

    // Blocking gate (`dismissible == false`): Escape & scrim clicks do NOT dismiss.
    bench.frame(Input::default(), &mut |ui| {
        step(
            ui,
            &mut state,
            dismissible,
            &mut last_action,
            &mut last_dismissed,
        )
    });
    assert!(bench.rect("license.modal").w > 100.0);
    press_key(&mut bench, Key::Escape, &mut |ui| {
        step(
            ui,
            &mut state,
            dismissible,
            &mut last_action,
            &mut last_dismissed,
        )
    });
    assert!(!last_dismissed);
    bench.click(Vec2::new(6.0, 6.0), &mut |ui| {
        step(
            ui,
            &mut state,
            dismissible,
            &mut last_action,
            &mut last_dismissed,
        )
    });
    assert!(!last_dismissed);

    // Activation still works inside the blocking gate.
    let key_pos = centre(bench.rect("license.key"));
    bench.click(key_pos, &mut |ui| {
        step(
            ui,
            &mut state,
            dismissible,
            &mut last_action,
            &mut last_dismissed,
        )
    });
    bench.frame(
        Input {
            text: "KEY-9999".into(),
            ..Input::default()
        },
        &mut |ui| {
            step(
                ui,
                &mut state,
                dismissible,
                &mut last_action,
                &mut last_dismissed,
            )
        },
    );
    let act_pos = centre(bench.rect("license.activate"));
    bench.click(act_pos, &mut |ui| {
        step(
            ui,
            &mut state,
            dismissible,
            &mut last_action,
            &mut last_dismissed,
        )
    });
    assert_eq!(
        last_action,
        Some(LicenseAction::ActivateKey("KEY-9999".into()))
    );
    assert!(!last_dismissed);

    // Dismissible mode (`dismissible == true`): Escape inside focused entry blurs first.
    dismissible = true;
    bench.frame(Input::default(), &mut |ui| {
        step(
            ui,
            &mut state,
            dismissible,
            &mut last_action,
            &mut last_dismissed,
        )
    });
    let key_pos = centre(bench.rect("license.key"));
    bench.click(key_pos, &mut |ui| {
        step(
            ui,
            &mut state,
            dismissible,
            &mut last_action,
            &mut last_dismissed,
        )
    });
    bench.frame(
        Input {
            text: "-EDIT".into(),
            ..Input::default()
        },
        &mut |ui| {
            step(
                ui,
                &mut state,
                dismissible,
                &mut last_action,
                &mut last_dismissed,
            )
        },
    );
    press_key(&mut bench, Key::Escape, &mut |ui| {
        step(
            ui,
            &mut state,
            dismissible,
            &mut last_action,
            &mut last_dismissed,
        )
    });
    assert!(!last_dismissed);
    assert_eq!(state.key_buffer, "KEY-9999");

    // Next Escape dismisses the modal.
    press_key(&mut bench, Key::Escape, &mut |ui| {
        step(
            ui,
            &mut state,
            dismissible,
            &mut last_action,
            &mut last_dismissed,
        )
    });
    assert!(last_dismissed);

    // Scrim click dismisses when dismissible.
    bench.frame(Input::default(), &mut |ui| {
        step(
            ui,
            &mut state,
            dismissible,
            &mut last_action,
            &mut last_dismissed,
        )
    });
    bench.click(Vec2::new(6.0, 6.0), &mut |ui| {
        step(
            ui,
            &mut state,
            dismissible,
            &mut last_action,
            &mut last_dismissed,
        )
    });
    assert!(last_dismissed);

    // Close button dismisses when dismissible.
    bench.frame(Input::default(), &mut |ui| {
        step(
            ui,
            &mut state,
            dismissible,
            &mut last_action,
            &mut last_dismissed,
        )
    });
    let close_pos = centre(bench.rect("license.modal.close"));
    bench.click(close_pos, &mut |ui| {
        step(
            ui,
            &mut state,
            dismissible,
            &mut last_action,
            &mut last_dismissed,
        )
    });
    assert!(last_dismissed);
}

#[test]
fn license_pill_and_all_shell_surfaces_render_cleanly_across_all_three_token_families() {
    let families = [Tokens::studio(), Tokens::graphite(), Tokens::obsidian()];
    let statuses = [
        LicenseStatusKind::Active {
            label: "Licensed".into(),
        },
        LicenseStatusKind::Trial {
            headline: "Trial".into(),
            remaining: "7d left".into(),
        },
        LicenseStatusKind::Locked {
            headline: "Unlicensed".into(),
            detail: "Activation required".into(),
        },
        LicenseStatusKind::Checking {
            label: "Checking…".into(),
        },
    ];
    let build_info = BuildInfo {
        app_name: "PolyLab".into(),
        version: "3.0.0".into(),
        ..BuildInfo::default()
    };
    let vm = full_license_vm();

    for tokens in &families {
        for (i, status) in statuses.iter().enumerate() {
            let mut clicked = false;
            let mut bench = Bench::new((420.0, 120.0));
            let pill_id = format!("header.pill.{i}");
            let step = |ui: &mut Ui, clicked: &mut bool| {
                let (el, hit) = license_pill(ui, tokens, &pill_id, status);
                *clicked = hit;
                col([el]).pad(tokens.space.s)
            };
            bench.frame(Input::default(), &mut |ui| step(ui, &mut clicked));
            let r = bench.rect(&pill_id);
            assert!(r.w > 0.0 && r.h > 0.0);
            bench.click(centre(r), &mut |ui| step(ui, &mut clicked));
            assert!(clicked);
        }

        // Compose About, Settings (all 3 layouts), Diagnostics, and License in real frames.
        for layout in [
            SettingsLayout::Sidebar,
            SettingsLayout::Tabs,
            SettingsLayout::ModalCard,
        ] {
            let mut st = SettingsState::default();
            let mut bench = Bench::new((860.0, 620.0));
            bench.frame(Input::default(), &mut |ui| {
                let mut spec = SettingsSpec::new("s");
                spec.layout = layout;
                let out = settings_panel(ui, tokens, &mut st, spec);
                shell_overlay_frame(ui, tokens, ShellModal::Settings, true, out.el, out.floating)
                    .0
                    .expect("overlay rendered")
            });
            let r = bench.rect("s");
            assert!(r.w > 100.0 && r.h > 100.0);
        }

        let mut about_st = AboutState::default();
        let mut diag_st = DiagnosticsState::default();
        let mut lic_st = LicenseState::new();
        let mut bench = Bench::new((860.0, 620.0));
        bench.frame(Input::default(), &mut |ui| {
            let out = about_modal(
                ui,
                tokens,
                &mut about_st,
                AboutSpec {
                    id: "a",
                    build: &build_info,
                    summary: Some("Audio tool"),
                    changelog_md: Some("## 3.0.0\n- Public shell kit\n"),
                    full_changelog_url: None,
                    brand: None,
                    links: &[],
                    logo: None,
                },
            );
            shell_overlay_frame(ui, tokens, ShellModal::About, true, out.el, None)
                .0
                .expect("about overlay rendered")
        });
        assert!(bench.rect("a").w > 100.0);

        let metrics = DiagnosticsMetrics {
            cpu_pct: Some(42.0),
            xruns: Some(0),
            ..DiagnosticsMetrics::default()
        };
        let target = ReportTarget::HttpsEndpoint {
            url: "https://example.org/report".into(),
            label: None,
        };
        let mut last_diag_action = None;
        bench.frame(Input::default(), &mut |ui| {
            let out = diagnostics_panel(
                ui,
                tokens,
                &mut diag_st,
                &DiagnosticsSpec {
                    id: "d",
                    sys_info: "PolyLab 3.0.0",
                    metrics: &metrics,
                    activity: &[],
                    report_target: &target,
                },
            );
            last_diag_action = out.action;
            let card = modal_card(
                tokens,
                "d.card",
                "Diagnostics",
                None,
                out.el,
                tokens.text.body * 44.0,
                tokens.text.body * 32.0,
            );
            shell_overlay_frame(ui, tokens, ShellModal::Diagnostics, true, card, None)
                .0
                .expect("diagnostics overlay rendered")
        });
        assert!(bench.rect("d.card").w > 100.0);
        assert_eq!(last_diag_action, None);

        bench.frame(Input::default(), &mut |ui| {
            license_modal(ui, tokens, &mut lic_st, &vm, true).el
        });
        assert!(bench.rect("license.modal").w > 100.0);
    }

    // Verify DiagnosticsAction HttpsEndpoint emission via real click.
    let tokens = Tokens::default();
    let mut diag_st = DiagnosticsState::default();
    let metrics = DiagnosticsMetrics::default();
    let target = ReportTarget::HttpsEndpoint {
        url: "https://example.org/report".into(),
        label: Some("Send".into()),
    };
    let mut emitted = None;
    let mut bench = Bench::new((640.0, 420.0));
    let step =
        |ui: &mut Ui, diag_st: &mut DiagnosticsState, emitted: &mut Option<DiagnosticsAction>| {
            let out = diagnostics_panel(
                ui,
                &tokens,
                diag_st,
                &DiagnosticsSpec {
                    id: "diag",
                    sys_info: "App 1.0",
                    metrics: &metrics,
                    activity: &[],
                    report_target: &target,
                },
            );
            *emitted = out.action;
            out.el
        };
    bench.frame(Input::default(), &mut |ui| {
        step(ui, &mut diag_st, &mut emitted)
    });
    let pos = centre(bench.rect("diag.report"));
    bench.click(pos, &mut |ui| step(ui, &mut diag_st, &mut emitted));
    assert!(matches!(
        emitted,
        Some(DiagnosticsAction::SubmitReport { ref url, .. }) if url == "https://example.org/report"
    ));
}

#[test]
fn facade_reexports_and_gestalt_helpers_compose_cleanly() {
    use morf::prelude::row;
    use morf_kit_shell::kit::container;

    let tokens = morf_kit_shell::kit::Tokens::default();
    let mut bench = Bench::new((480.0, 240.0));
    bench.frame(Input::default(), &mut |ui| {
        let btn = morf_kit_shell::controls::button(ui, &tokens, "facade.btn", "Action")
            .label("Action")
            .el();
        let chev =
            morf_kit_shell::overlay::chevron(false, tokens.tone(morf_kit_shell::kit::Tone::Dim));
        let pair = container::item_heading(&tokens, "Audio", "Driver and latency.");
        container::section_with(
            &tokens,
            "Section",
            "Grouped by proximity.",
            [pair, row([btn, chev])],
        )
    });
    assert!(bench.rect("facade.btn").w > 0.0);
    let _modal: morf_kit_shell::overlay::ShellModal = morf_kit_shell::overlay::ShellModal::None;
    let _entry_state = morf_kit_shell::entry::EntryState::default();
}

#[test]
fn settings_panel_lazy_builds_only_active_tab() {
    use morf_kit_shell::kit::{Face, Tone, Type, ink_text};
    use std::cell::Cell;

    let tokens = Tokens::default();
    let mut state = SettingsState::default();
    let audio_builds = Cell::new(0usize);
    let midi_builds = Cell::new(0usize);
    let mut bench = Bench::new((720.0, 520.0));

    let step = |ui: &mut Ui, state: &mut SettingsState| {
        let mut spec = morf_kit_shell::LazySettingsSpec::new("lazy");
        spec.custom_tabs.push(morf_kit_shell::LazySettingsTab::new(
            "audio",
            "Audio",
            |_, t| {
                audio_builds.set(audio_builds.get() + 1);
                ink_text(t, "Audio body", Type::Body, Face::Body, t.tone(Tone::Ink))
            },
        ));
        spec.custom_tabs.push(morf_kit_shell::LazySettingsTab::new(
            "midi",
            "MIDI",
            |_, t| {
                midi_builds.set(midi_builds.get() + 1);
                ink_text(t, "MIDI body", Type::Body, Face::Body, t.tone(Tone::Ink))
            },
        ));
        morf_kit_shell::settings_panel_lazy(ui, &tokens, state, spec).el
    };

    // Frame 1: General tab active -> neither custom tab closure runs.
    bench.frame(Input::default(), &mut |ui| step(ui, &mut state));
    assert_eq!(audio_builds.get(), 0);
    assert_eq!(midi_builds.get(), 0);

    // Switch to Audio -> only Audio closure executes (MIDI stays at 0).
    let audio_tab = centre(bench.rect("lazy.tab.audio"));
    bench.click(audio_tab, &mut |ui| step(ui, &mut state));
    assert_eq!(state.active_tab, 1);
    let audio_after_switch = audio_builds.get();
    assert!(audio_after_switch > 0);
    assert_eq!(midi_builds.get(), 0);

    // Switch to MIDI -> on subsequent idle frames, Audio builds 0 times and MIDI builds once.
    let midi_tab = centre(bench.rect("lazy.tab.midi"));
    bench.click(midi_tab, &mut |ui| step(ui, &mut state));
    assert_eq!(state.active_tab, 2);
    let audio_before_idle = audio_builds.get();
    let midi_before_idle = midi_builds.get();
    assert!(midi_before_idle > 0);
    bench.frame(Input::default(), &mut |ui| step(ui, &mut state));
    assert_eq!(audio_builds.get(), audio_before_idle);
    assert_eq!(midi_builds.get(), midi_before_idle + 1);
}

#[test]
fn overlay_restores_opener_focus_on_escape_close() {
    let tokens = Tokens::default();
    let mut overlay = PluginShellOverlay::new();
    let mut bench = Bench::new((720.0, 520.0));

    let step = |ui: &mut Ui, overlay: &mut PluginShellOverlay| {
        let opener = morf_kit_shell::controls::button(ui, &tokens, "opener.btn", "Open About")
            .label("Open About")
            .el();
        let modal = overlay.render_with(ui, &tokens, true, |_, _| {
            let card = modal_card(&tokens, "about.card", "About", None, col([]), 400.0, 300.0);
            (card, None, true)
        });
        if let Some(ov) = modal {
            stack([opener, ov])
        } else {
            opener
        }
    };

    bench.frame(Input::default(), &mut |ui| step(ui, &mut overlay));
    bench.ui.focus("opener.btn");
    assert!(bench.ui.focused("opener.btn"));

    overlay.open(ShellModal::About);
    bench.frame(Input::default(), &mut |ui| step(ui, &mut overlay));
    assert_eq!(overlay.active(), ShellModal::About);

    press_key(&mut bench, Key::Escape, &mut |ui| step(ui, &mut overlay));
    assert_eq!(overlay.active(), ShellModal::None);
    assert!(
        bench.ui.focused("opener.btn"),
        "closing modal via Escape must restore focus to opener"
    );
}

#[test]
fn copy_flash_animates_only_while_active_and_idles_when_expired() {
    let mut bench = Bench::new((320.0, 120.0));
    let mut flash = morf_kit_shell::CopyFlash::default();

    // Idle before trigger -> 0 Hz (not animating).
    bench.frame(Input::default(), &mut |ui| {
        assert!(!flash.poll_active(ui));
        col([])
    });
    assert!(!bench.ui.is_animating());
    assert!(flash.expires_at().is_none());

    // Triggered -> active and requests frames so the label reverts cleanly after 1.5s.
    flash.mark();
    assert!(flash.expires_at().is_some());
    bench.frame(Input::default(), &mut |ui| {
        assert!(flash.poll_active(ui));
        col([])
    });
    assert!(bench.ui.is_animating());

    // Reset / expired -> immediately settles back to 0 Hz idle.
    flash.clear();
    assert!(flash.expires_at().is_none());
    bench.frame(Input::default(), &mut |ui| {
        assert!(!flash.poll_active(ui));
        col([])
    });
    assert!(!bench.ui.is_animating());
}

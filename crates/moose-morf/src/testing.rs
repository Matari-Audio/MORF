#![forbid(unsafe_code)]
//! Headless test scaffolding for plugin editors: a frame-by-frame [`Harness`] over a [`View`],
//! the automatic headless UI crawler ([`crawl`]), and the editor contract every plugin's
//! [`MorfEditor`] must keep (renders, submits GPU work only to a target, idles at 0 Hz, wakes
//! once per change).

pub mod crawl;

pub use crawl::{
    Act, CrawlConfig, CrawlFailure, CrawlReport, FailureKind, Step, crawl_editor,
    run_ui_contract_test,
};

use morf::{
    Button, Buttons, Input, Key, KeyPress, Mods, PointerInput, Rect, Size, Ui, Vec2,
    host::View,
    renderer::{Pixmap, SoftwareRenderer},
};

use crate::{GpuActiveBackend, MorfEditor};

/// One view, its `Ui` and a window size, stepped a frame at a time.
#[derive(Debug)]
pub struct Harness<V: View> {
    pub ui: Ui,
    pub view: V,
    pub size: (u32, u32),
}

impl<V: View> Harness<V> {
    /// Lays out and paints a first frame.
    pub fn new(view: V, size: (u32, u32)) -> Self {
        let mut h = Self {
            ui: Ui::default(),
            view,
            size,
        };
        h.frame(Input::default());
        h
    }

    /// One frame with `input`; returns the RGBA pixels.
    pub fn frame(&mut self, input: Input) -> Vec<u8> {
        let (w, h) = self.size;
        self.ui
            .begin_frame(input, Size::new(w as f32, h as f32), 1.0 / 60.0);
        let root = self.view.build(&mut self.ui);
        let frame = self.ui.end_frame(root);
        let mut pixmap = Pixmap::new(w, h);
        SoftwareRenderer::new(w, h).render_scene(frame.scene, &mut pixmap);
        pixmap.data().to_vec()
    }

    /// The laid-out rect of `id`; panics naming it when it is missing.
    #[must_use]
    pub fn rect(&self, id: &str) -> Rect {
        self.ui
            .rect(id)
            .unwrap_or_else(|| panic!("{id} is laid out at {:?}", self.size))
    }

    fn pointer(
        &mut self,
        at: Vec2,
        down: bool,
        pressed: Option<Button>,
        released: Option<Button>,
        mods: Mods,
    ) {
        self.frame(
            PointerInput {
                pos: Some(at),
                down: Buttons {
                    primary: down,
                    ..Buttons::default()
                },
                mods,
                pressed,
                released,
            }
            .into(),
        );
    }
    /// Moves the pointer to `at` (window coordinates) with no buttons held.
    pub fn move_to(&mut self, at: Vec2) {
        self.pointer(at, false, None, None, Mods::default());
    }
    /// Moves the pointer to `at` while holding the primary button.
    pub fn drag_to(&mut self, at: Vec2) {
        self.pointer(at, true, None, None, Mods::default());
    }
    /// A primary press at `at` (window coordinates).
    pub fn press_at(&mut self, at: Vec2) {
        self.pointer(at, true, Some(Button::Primary), None, Mods::default());
    }
    /// A primary release at `at`.
    pub fn release_at(&mut self, at: Vec2) {
        self.pointer(at, false, None, Some(Button::Primary), Mods::default());
    }
    /// Hover, press and release at `at` with `mods` held.
    pub fn click_with_mods(&mut self, at: Vec2, mods: Mods) {
        self.pointer(at, false, None, None, mods);
        self.pointer(at, true, Some(Button::Primary), None, mods);
        self.pointer(at, false, None, Some(Button::Primary), mods);
    }
    /// Hover and double-click (two rapid primary press/release pairs) at `at`.
    pub fn double_click(&mut self, at: Vec2) {
        self.move_to(at);
        self.press_at(at);
        self.release_at(at);
        self.press_at(at);
        self.release_at(at);
    }
    /// Hover, press and release at the centre of `id`.
    pub fn click(&mut self, id: &str) {
        let r = self.rect(id);
        let at = Vec2::new(r.x + r.w / 2.0, r.y + r.h / 2.0);
        self.click_with_mods(at, Mods::default());
    }

    /// One frame of typed `text`.
    pub fn type_text(&mut self, text: &str) {
        self.frame(Input {
            text: text.into(),
            ..Input::default()
        });
    }
    /// One frame pasting `text`.
    pub fn paste(&mut self, text: &str) {
        self.frame(Input {
            paste: Some(text.into()),
            ..Input::default()
        });
    }
    /// One frame pressing `key` with no modifiers.
    pub fn key(&mut self, key: Key) {
        self.frame(Input {
            keys: vec![KeyPress {
                key,
                mods: Mods::default(),
            }],
            ..Input::default()
        });
    }

    /// Every id is laid out, has area and lies inside the window.
    pub fn assert_inside(&self, ids: &[&str]) {
        let (w, h) = (self.size.0 as f32 + 0.5, self.size.1 as f32 + 0.5);
        for id in ids {
            let r = self.rect(id);
            assert!(
                r.w > 0.0 && r.h > 0.0,
                "{id} has area at {:?}: {r:?}",
                self.size
            );
            assert!(
                r.x >= -0.5 && r.y >= -0.5 && r.x + r.w <= w && r.y + r.h <= h,
                "{id} inside the window at {:?}: {r:?}",
                self.size
            );
        }
    }
}

/// Whether two RGBA pixels match within `tol` per colour channel.
#[must_use]
pub fn near(a: &[u8], b: &[u8], tol: u8) -> bool {
    a.iter().zip(b).take(3).all(|(x, y)| x.abs_diff(*y) <= tol)
}

/// Presentation path verified by [`assert_editor_contract_with_mode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorContractMode {
    /// Adapts to the active presenter: enforces full offscreen GPU submission and readback when
    /// a hardware or explicitly opted-in software GPU presenter is active, and enforces the
    /// CPU-only contract on `ParallelCpu` / forced-CPU hosts without Vulkan/GPU adapters.
    Auto,
    /// Enforces the CPU-only (`ParallelCpu` / forced-CPU) contract and fails if a GPU presenter
    /// is active.
    CpuOnly,
    /// Enforces offscreen GPU submission on either hardware or explicitly opted-in software GPU
    /// rasterizers (e.g. llvmpipe/WARP), failing if the editor degraded to CPU-only.
    SoftwareOrHardwareGpu,
    /// Enforces offscreen GPU submission on a hardware GPU adapter, failing on both CPU-only
    /// hosts and software-GPU rasterizers.
    HardwareGpu,
}

/// The contract of a freshly opened headless editor at `logical` size and `scale`: the first frame
/// fills the physical framebuffer with `bg` in the corner and content on the right half and submits
/// no GPU work (nothing would show it); when a GPU presenter is active, attaching an offscreen
/// target makes the next tick submit a full, non-empty GPU frame (hardware-dispatched and readable
/// on Vulkan) without any scene change; on CPU-only (`ParallelCpu` / forced-CPU) hosts, attaching a
/// present config submits no spurious GPU work; with the target removed again, untouched it idles
/// at 0 Hz.
///
/// Use [`assert_editor_contract_with_mode`] when a test must strictly require a hardware GPU,
/// software-or-hardware GPU, or CPU-only path.
///
/// # Panics
/// When any part of the contract fails.
pub fn assert_editor_contract<V: View>(
    ed: &mut MorfEditor<V>,
    logical: (u32, u32),
    scale: f64,
    bg: [u8; 4],
) {
    assert_editor_contract_with_mode(ed, logical, scale, bg, EditorContractMode::Auto);
}

/// Like [`assert_editor_contract`], with an explicit [`EditorContractMode`] requirement.
///
/// # Panics
/// When any part of the contract or requested [`EditorContractMode`] fails.
pub fn assert_editor_contract_with_mode<V: View>(
    ed: &mut MorfEditor<V>,
    logical: (u32, u32),
    scale: f64,
    bg: [u8; 4],
    mode: EditorContractMode,
) {
    let at = format!("logical={logical:?} scale={scale}");
    assert!(
        ed.tick(1.0 / 60.0).expect("initial tick renders"),
        "{at}: first frame renders"
    );
    let (w, h) = (
        (f64::from(logical.0) * scale).round() as usize,
        (f64::from(logical.1) * scale).round() as usize,
    );
    let px = ed
        .window()
        .headless_pixels()
        .expect("headless pixels present");
    assert_eq!(
        px.len(),
        w * h * 4,
        "{at}: framebuffer is the physical size"
    );
    assert!(
        near(&px[..4], &bg, 2),
        "{at}: corner pixel is the background: {:?}",
        &px[..4]
    );
    let content = (0..h)
        .flat_map(|y| (w / 2..w).map(move |x| (y * w + x) * 4))
        .filter(|&i| !near(&px[i..i + 4], &bg, 8))
        .count();
    assert!(
        content > 500,
        "{at}: the right half renders controls, got {content} px"
    );
    assert_eq!(
        (ed.gpu_presenter().frame_count(), ed.last_gpu_receipt()),
        (0, None),
        "{at}: no GPU work without a target"
    );

    let has_gpu_presenter =
        !ed.gpu_forced_cpu_mode() && ed.gpu_backend() != GpuActiveBackend::ParallelCpu;
    let is_software_gpu = ed.gpu_presenter().is_gpu_software_rasterizer();
    match mode {
        EditorContractMode::Auto => assert!(
            !ed.had_gpu_init_failure() && ed.fallback_counts().surface_attach_failed == 0,
            "{at}: GPU initialization failed ({:?}, surface_attach_failed={}); refusing to silently pass on CPU fallback",
            ed.gpu_init_status(),
            ed.fallback_counts().surface_attach_failed,
        ),
        EditorContractMode::CpuOnly => assert!(
            !has_gpu_presenter,
            "{at}: expected CPU-only contract, got active GPU backend {:?} (forced_cpu={})",
            ed.gpu_backend(),
            ed.gpu_forced_cpu_mode()
        ),
        EditorContractMode::SoftwareOrHardwareGpu => assert!(
            has_gpu_presenter,
            "{at}: expected GPU presenter (hardware or software GPU), got {:?} (forced_cpu={})",
            ed.gpu_backend(),
            ed.gpu_forced_cpu_mode()
        ),
        EditorContractMode::HardwareGpu => assert!(
            has_gpu_presenter && !is_software_gpu,
            "{at}: expected hardware GPU presenter, got {:?} (forced_cpu={}, software_gpu={})",
            ed.gpu_backend(),
            ed.gpu_forced_cpu_mode(),
            is_software_gpu
        ),
    }

    if has_gpu_presenter {
        ed.set_present_config(Some(crate::PresentConfig::default()));
        assert!(
            ed.tick(1.0 / 60.0).expect("target tick renders"),
            "{at}: a new target gets a frame"
        );
        let receipt = ed
            .last_gpu_receipt()
            .expect("the first tick with a target submits a GPU frame");
        assert_eq!(receipt.viewport, [w as u32, h as u32], "{at}: GPU viewport");
        assert!(
            receipt.primitive_count > 0
                && receipt.style_count > 0
                && receipt.uploaded_bytes > 0
                && receipt.draw_calls >= 1,
            "{at}: non-empty GPU frame: {receipt:?}"
        );
        if ed.gpu_backend() == GpuActiveBackend::Vulkan {
            assert!(
                receipt.hardware_dispatched,
                "{at}: Vulkan hardware-dispatches the frame: {receipt:?}"
            );
            #[cfg(all(target_os = "linux", feature = "vulkan-ffi"))]
            if w * h * 8 <= 4 * 1024 * 1024
                && let Some(dev) = ed.gpu_presenter_mut().vulkan_device_mut()
            {
                // morf-hal-native's readback staging buffer is 4 MiB.
                let texels = dev.read_target_linear().expect("vulkan target readback");
                assert!(
                    texels.len() == w * h && texels.iter().flatten().any(|&v| v != 0.0),
                    "{at}: Vulkan readback is the frame"
                );
            }
        }
        // Back to the CPU-presented window the plugin tests read pixels from.
        ed.set_present_config(None);
    } else if ed.gpu_forced_cpu_mode() {
        // Forced-CPU / degraded software-GPU host: attaching a present config must not mark
        // dirty or submit spurious GPU frames.
        ed.set_present_config(Some(crate::PresentConfig::default()));
        assert!(
            !ed.tick(1.0 / 60.0).expect("cpu-only untouched tick"),
            "{at}: forced-CPU editor does not spuriously render unchanged scene on present config"
        );
        assert_eq!(
            (ed.gpu_presenter().frame_count(), ed.last_gpu_receipt()),
            (0, None),
            "{at}: forced-CPU editor submits no GPU frames"
        );
        ed.set_present_config(None);
    } else {
        // Pure ParallelCpu host (no GPU ICD): ensure present config never triggers a hardware
        // dispatch claim and cleanly detaches back to 0 Hz CPU idle.
        ed.set_present_config(Some(crate::PresentConfig::default()));
        let _ = ed.tick(1.0 / 60.0).expect("parallel-cpu target tick");
        if let Some(receipt) = ed.last_gpu_receipt() {
            assert!(
                !receipt.hardware_dispatched,
                "{at}: ParallelCpu must never report hardware_dispatched: {receipt:?}"
            );
        }
        ed.set_present_config(None);
    }

    let _ = ed.window_mut().wait_events_timeout(Some(0));
    assert!(
        !ed.tick(1.0 / 60.0).expect("idle tick"),
        "{at}: an untouched editor idles at 0 Hz"
    );
    assert!(
        !ed.window_mut().wait_events_timeout(Some(0)),
        "{at}: no spurious wake is pending"
    );
}

/// `poke` must signal the editor's OS wake handle; the editor then renders once and returns to idle.
pub fn assert_wakes<V: View>(ed: &mut MorfEditor<V>, what: &str, poke: impl FnOnce()) {
    poke();
    assert!(
        ed.window_mut().wait_events_timeout(Some(0)),
        "{what} signals the wake handle"
    );
    assert!(
        ed.tick(1.0 / 60.0).expect("wake tick"),
        "{what} renders a frame"
    );
    assert!(
        !ed.tick(1.0 / 60.0).expect("idle tick"),
        "{what}: the editor returns to 0 Hz idle"
    );
}

/// Bare vehicles for host tests: the least an element needs to take a drag, a click or typing.
/// They prove the editor's plumbing (input routing, gestures, focus, clipboard); real editors use
/// the `morf-kit` components, which carry the looks and the full behaviour.
pub mod probe {
    use morf::Ui;
    use morf::prelude::{A11y, El, Key, block};

    /// A vertical drag target: `value` moves by the drag over the target's height.
    /// Returns the element and whether `value` changed.
    pub fn drag(ui: &mut Ui, id: &str, value: &mut f32, size: (f32, f32)) -> (El, bool) {
        let (dy, h) = (
            ui.drag_delta_px(id).y,
            ui.rect(id).map_or(size.1, |r| r.h).max(1.0),
        );
        let before = *value;
        if dy != 0.0 {
            *value = (*value - dy / h).clamp(0.0, 1.0);
        }
        (
            block(size.0, size.1)
                .control(A11y::new(id, "slider"))
                .id(id),
            *value != before,
        )
    }

    /// A textbox: focused, it takes typed text and pastes, Backspace, Ctrl+V and Ctrl+C.
    pub fn text(ui: &mut Ui, id: &str, value: &mut String, size: (f32, f32)) -> El {
        if ui.focused(id) {
            let keys = ui.keys().to_vec();
            for k in keys {
                match k.key {
                    Key::Backspace => {
                        value.pop();
                    }
                    Key::Char('v' | 'V') if k.mods.ctrl || k.mods.meta => {
                        if let Some(p) = ui.take_paste().or_else(|| ui.clipboard_in()) {
                            value.push_str(&p);
                        }
                    }
                    Key::Char('c' | 'C') if k.mods.ctrl || k.mods.meta => {
                        ui.set_clipboard(value.clone())
                    }
                    _ => {}
                }
            }
            if let Some(t) = ui.take_text(id) {
                value.extend(t.chars().filter(|c| !c.is_control()));
            }
            if let Some(p) = ui.take_paste() {
                value.push_str(&p);
            }
        }
        block(size.0, size.1)
            .control(A11y::new(id, "textbox"))
            .id(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use morf::prelude::{Color, El, Ui, block, row};
    use morf_os::ParentWindow;

    const BG_U8: [u8; 4] = [24, 26, 30, 255];

    struct ContractProbeView;
    impl View for ContractProbeView {
        fn build(&mut self, _ui: &mut Ui) -> El {
            let bg = Color::from_rgba8(BG_U8[0], BG_U8[1], BG_U8[2], BG_U8[3]);
            row![
                block(308.0, 218.0).fill(bg),
                block(308.0, 218.0)
                    .fill(Color::from_rgba8(180, 120, 60, 255))
                    .id("right_panel"),
            ]
            .fill(bg)
        }
    }

    #[test]
    fn assert_editor_contract_passes_on_default_host_and_forced_cpu_and_parallel_cpu() {
        // 1. Default host presenter (exercises full Vulkan/Metal/D3D11 GPU path when present,
        // or CPU-only path on GPU-less CI runners).
        let mut ed = MorfEditor::open(
            ParentWindow::Headless,
            616,
            218,
            1.0,
            "ContractDefault",
            ContractProbeView,
        )
        .expect("open default headless editor");
        assert_editor_contract(&mut ed, (616, 218), 1.0, BG_U8);
        ed.close();

        // 2. Forced-CPU host (models WARP/llvmpipe auto-degrade & MORF_FORCE_CPU=1,
        // the exact regression path of Matari-Audio/relay#84).
        let mut forced_cpu =
            MorfEditor::open_cpu_only_for_test(616, 218, 1.0, true, ContractProbeView)
                .expect("open forced-cpu headless editor");
        assert!(forced_cpu.gpu_forced_cpu_mode());
        assert_editor_contract(&mut forced_cpu, (616, 218), 1.0, BG_U8);
        forced_cpu.close();

        let mut forced_cpu_strict =
            MorfEditor::open_cpu_only_for_test(616, 218, 1.0, true, ContractProbeView)
                .expect("open forced-cpu strict editor");
        assert_editor_contract_with_mode(
            &mut forced_cpu_strict,
            (616, 218),
            1.0,
            BG_U8,
            EditorContractMode::CpuOnly,
        );
        forced_cpu_strict.close();

        // 3. Pure ParallelCpu host (no hardware GPU adapter, force_cpu = false).
        let mut parallel_cpu =
            MorfEditor::open_cpu_only_for_test(616, 218, 1.0, false, ContractProbeView)
                .expect("open parallel-cpu headless editor");
        assert_eq!(parallel_cpu.gpu_backend(), GpuActiveBackend::ParallelCpu);
        assert_eq!(
            parallel_cpu.gpu_init_status(),
            crate::GpuInitStatus::NoHardwareAdapter
        );
        assert_editor_contract(&mut parallel_cpu, (616, 218), 1.0, BG_U8);
        parallel_cpu.close();

        // 4. Software-GPU degraded to native CPU TileGrid (WARP/llvmpipe without opt-in).
        let mut sw_degraded =
            MorfEditor::open_cpu_only_for_test(616, 218, 1.0, true, ContractProbeView)
                .expect("open software-degraded headless editor");
        sw_degraded.set_gpu_init_status_for_test(crate::GpuInitStatus::SoftwareGpuDegraded);
        assert_editor_contract(&mut sw_degraded, (616, 218), 1.0, BG_U8);
        sw_degraded.close();
    }

    #[test]
    #[should_panic(expected = "GPU initialization failed")]
    fn assert_editor_contract_auto_rejects_broken_hardware_gpu_init() {
        let hw_probe = morf_hal_native::resilience::AdapterProbeInfo {
            backend: "vulkan",
            has_hw_adapter: true,
            fingerprint: morf_hal_native::resilience::DriverFingerprint {
                backend: "vulkan".to_owned(),
                vendor_id: 0x10DE,
                device_id: 0x2684,
                driver_version: "test-broken-init".to_owned(),
            },
        };
        let mut broken = MorfEditor::open_with_gpu_probe_for_test(
            616,
            218,
            1.0,
            false,
            hw_probe,
            || panic!("simulated hardware GPU init failure"),
            ContractProbeView,
        )
        .expect("open editor with simulated GPU init panic");
        assert!(broken.had_gpu_init_failure());
        assert_eq!(broken.gpu_init_status(), crate::GpuInitStatus::InitFailed);
        assert_editor_contract(&mut broken, (616, 218), 1.0, BG_U8);
    }

    #[test]
    #[should_panic(expected = "expected GPU presenter")]
    fn assert_editor_contract_gpu_mode_rejects_cpu_only_editor() {
        let mut forced_cpu =
            MorfEditor::open_cpu_only_for_test(616, 218, 1.0, true, ContractProbeView)
                .expect("open forced-cpu editor");
        assert_editor_contract_with_mode(
            &mut forced_cpu,
            (616, 218),
            1.0,
            BG_U8,
            EditorContractMode::SoftwareOrHardwareGpu,
        );
    }

    #[derive(Default)]
    struct PointerProbeView {
        hovered_frames: usize,
        clicks: Vec<Mods>,
        double_clicks: usize,
        drag_value: f32,
    }

    impl View for PointerProbeView {
        fn build(&mut self, ui: &mut Ui) -> El {
            if ui.hovered("btn") {
                self.hovered_frames += 1;
            }
            if ui.clicked("btn") {
                self.clicks.push(ui.mods());
            }
            if ui.double_click("btn") {
                self.double_clicks += 1;
            }
            let (drag_el, _) = probe::drag(ui, "slider", &mut self.drag_value, (80.0, 100.0));
            row![
                block(80.0, 40.0)
                    .control(morf::prelude::A11y::new("btn", "button"))
                    .id("btn"),
                drag_el,
            ]
        }
    }

    #[test]
    fn harness_pointer_helpers_dispatch_hover_drag_double_click_and_mod_click() {
        let mut h = Harness::new(
            PointerProbeView {
                drag_value: 0.5,
                ..PointerProbeView::default()
            },
            (240, 140),
        );
        let btn = h.rect("btn");
        let btn_center = Vec2::new(btn.x + btn.w * 0.5, btn.y + btn.h * 0.5);

        // 1. `move_to` hovers the control without clicking or pressing.
        h.move_to(btn_center);
        assert!(h.ui.hovered("btn"), "move_to must hover target");
        assert!(
            h.view.hovered_frames >= 1 && h.view.clicks.is_empty() && h.view.double_clicks == 0,
            "move_to must only hover, not click: hovered={} clicks={:?} dclicks={}",
            h.view.hovered_frames,
            h.view.clicks,
            h.view.double_clicks
        );

        // 2. `click_with_mods` dispatches primary press+release carrying exact modifiers.
        let alt_shift = Mods {
            alt: true,
            shift: true,
            ..Mods::default()
        };
        h.click_with_mods(btn_center, alt_shift);
        assert_eq!(
            h.view.clicks,
            vec![alt_shift],
            "click_with_mods must deliver modifier state on click"
        );
        assert_eq!(h.view.double_clicks, 0);

        // 3. `double_click` triggers `ui.double_click(id)` on a fresh target position.
        // Move off and wait past the double-click window before double-clicking cleanly.
        h.move_to(Vec2::new(220.0, 120.0));
        for _ in 0..35 {
            h.frame(Input::default());
        }
        h.view.clicks.clear();
        h.double_click(btn_center);
        assert_eq!(
            h.view.double_clicks, 1,
            "double_click must fire exactly one ui.double_click event"
        );
        assert_eq!(
            h.view.clicks.len(),
            2,
            "double_click performs two primary click pairs"
        );

        // 4. `press_at` + `drag_to` + `release_at` drags a vertical slider cleanly.
        let slider = h.rect("slider");
        let start = Vec2::new(slider.x + slider.w * 0.5, slider.y + slider.h * 0.5);
        let up = Vec2::new(start.x, start.y - 25.0);
        let before = h.view.drag_value;
        h.move_to(start);
        h.press_at(start);
        h.drag_to(up);
        h.release_at(up);
        assert!(
            (h.view.drag_value - (before + 0.25)).abs() < 0.02,
            "drag_to must move active drag target: before={before} after={}",
            h.view.drag_value
        );
    }
}

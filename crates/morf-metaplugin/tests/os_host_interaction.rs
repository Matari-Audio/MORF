//! Real-OS Native Host Embedded Interaction Suite for `morf-metaplugin`.
//!
//! Creates a genuine OS parent window acting as a DAW host, embeds `morf-metaplugin`'s real
//! [`moose_morf::PluginEditor`] via [`moose_core::editor::Editor::open`], injects real OS input
//! events, and empirically asserts:
//!
//! 1. **Focus non-stealing (REAPER/Bitwig contract):** Clicking knobs/background keeps OS keyboard
//!    focus on the host parent window and does not swallow `Space`.
//! 2. **Text box OS typing + editing + focus release:** Clicking `note_input` acquires real OS
//!    keyboard focus, accepts OS keystrokes (`Ctrl/Cmd+A`, `Backspace`, `Left`/`Right`/`Home`/`End`,
//!    Unicode char-boundary `Backspace`, `Enter` commit, `Escape` revert), and returns OS keyboard
//!    focus to the host parent window.
//! 3. **Numeric entry box OS typing:** Clicking `num_drive`, typing `"0.75"` + `Enter` updates the
//!    real `moose` `Drive` parameter and releases focus; `Escape` reverts without mutating `Drive`.
//! 4. **Knob interaction:** Real OS drag moves `Gain`, `Shift` fine-drag reduces sensitivity,
//!    `Alt`-click & double-click reset to default, dragging past window bounds & releasing outside
//!    cleanly terminates capture, and OS wheel increments the parameter.
//! 5. **Scroll containers:** Real OS vertical and horizontal wheel events scroll `scroll_contract_v`
//!    and `scroll_contract_h`.
//! 6. **Context menu:** Right-click opens `ctx_menu`, picking an item executes the action, `Escape`
//!    dismisses, and clicking outside directly over `ctx_bg_btn` dismisses with ZERO click-through.
//! 7. **Child/popup window:** Clicking `toggle_popup` opens a live child plugin window (including
//!    with paused host `on_timer` on Linux X11), renders frames, and closes cleanly.
//! 8. **Host lifecycle:** `set_size` resize, `set_scale_factor` (`1.0 -> 1.5`), rapid `close()` +
//!    reopen preserves persisted/parameter state with zero crashes or leaked child windows.

#![allow(unsafe_code)]

use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use moose_core::editor::{ClosureBridge, Editor, PluginContext};
use moose_core::events::TransportInfo;
use moose_morf::PluginEditor;
use moose_params::{FloatParamReadF32, Params as MooseParams};
use morf_metaplugin::{
    ContractProbe, ContractSnapshot, DEFAULT_EDITOR_SIZE, MetapluginParams, MetapluginView,
};

/// Live DAW-host [`PluginContext`] that actually writes normalized UI edits back into `params`
/// (unlike `for_test_params`, whose `set_param` closure is a screenshot-only no-op).
fn live_host_context(params: Arc<MetapluginParams>) -> PluginContext {
    let dyn_params: Arc<dyn MooseParams> = params;
    let p_set = Arc::clone(&dyn_params);
    let p_get = Arc::clone(&dyn_params);
    let p_plain = Arc::clone(&dyn_params);
    let p_fmt = Arc::clone(&dyn_params);
    let transport = TransportInfo::for_screenshot();
    PluginContext::from_closures(
        ClosureBridge {
            begin_edit: Box::new(|_| {}),
            set_param: Box::new(move |id, norm| {
                p_set.set_normalized(id, norm);
            }),
            end_edit: Box::new(|_| {}),
            request_resize: Box::new(|_, _| true),
            get_param: Box::new(move |id| p_get.get_normalized(id).unwrap_or(0.5)),
            get_param_plain: Box::new(move |id| p_plain.get_plain(id).unwrap_or(0.0)),
            format_param: Box::new(move |id| {
                let plain = p_fmt.get_plain(id).unwrap_or(0.0);
                p_fmt
                    .format_value(id, plain)
                    .unwrap_or_else(|| format!("{plain:.2}"))
            }),
            get_meter: Box::new(|_| 0.0),
            get_state: Box::new(Vec::new),
            set_state: Box::new(|_| {}),
            transport: Box::new(move || Some(transport)),
        },
        dyn_params,
    )
}

#[derive(Debug, Clone, Copy, Default)]
struct TestMods {
    shift: bool,
    ctrl: bool,
    alt: bool,
    meta: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TestKey {
    Char(char),
    Space,
    Backspace,
    Enter,
    Escape,
    Left,
    Home,
    End,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FocusOwner {
    HostParent,
    PluginChild,
    Unknown,
}

trait HostBackend {
    fn platform_name(&self) -> &'static str;
    fn editor(&self) -> &PluginEditor;
    fn probe(&self) -> &ContractProbe;
    fn shared(&self) -> &Arc<MetapluginParams>;
    fn select_all_mods(&self) -> TestMods;

    /// Pump host loop / sleep briefly until `pred` returns `true` or `timeout` expires.
    fn wait_until(&mut self, timeout: Duration, pred: impl FnMut(&mut Self) -> bool) -> bool;

    fn move_pointer(&mut self, lx: f32, ly: f32, mods: TestMods);
    fn pointer_down(&mut self, button: u8, lx: f32, ly: f32, mods: TestMods);
    fn pointer_up(&mut self, button: u8, lx: f32, ly: f32, mods: TestMods);
    fn wheel(&mut self, dx: f32, dy: f32, lx: f32, ly: f32, mods: TestMods);
    fn send_key_to_plugin(&mut self, key: TestKey, mods: TestMods);

    /// Verify host transport `Space` reaches the host parent window (direct on fresh open;
    /// and forwarded from unfocused child once `KeyGate` is active).
    fn verify_host_receives_space(&mut self, test_child_forwarding: bool);

    /// Query the real OS keyboard focus owner (X11 `XGetInputFocus`, Win32 `GetFocus`,
    /// macOS `NSWindow::firstResponder`).
    fn os_focus_owner(&mut self) -> FocusOwner;

    /// Whether the active OS windowing session granted initial keyboard focus to the parent window.
    fn session_supports_os_focus(&self) -> bool;

    /// Resize both the real OS host parent window and the embedded plugin editor.
    fn resize_host_and_editor(&mut self, w: u32, h: u32);

    /// Update the host DPI scale factor (`Editor::set_scale_factor`).
    fn set_scale_factor(&mut self, scale: f64);

    /// Close the embedded editor and reopen it inside the same real OS host parent window.
    fn reopen_embedded(&mut self);

    /// Click inside the live child/popup OS window at popup-local logical coordinates `(lx, ly)`.
    fn click_popup_action(&mut self, lx: f32, ly: f32);

    /// Run OS-specific protocol checks (e.g. `_XEMBED` `ClientMessage` on X11).
    fn run_platform_specific_checks(&mut self);
}

/// Cold software-GPU (lavapipe LLVM JIT / WARP) first-frame pipeline compilation on CI runners can
/// exceed 5 s in debug test builds; `wait_until` still returns as soon as Frame 2 publishes rects.
const INITIAL_LAYOUT_TIMEOUT: Duration = Duration::from_secs(20);
/// Opening a child popup allocates a new native window + swapchain and renders its initial frame.
const POPUP_OPEN_TIMEOUT: Duration = Duration::from_secs(10);
/// Post-reopen window + swapchain creation and initial layout frame under software-GPU CI.
const REOPEN_LAYOUT_TIMEOUT: Duration = Duration::from_secs(15);
/// Layout, resize, and DPI scale propagation waits under loaded software-GPU CI runners.
const LAYOUT_UPDATE_TIMEOUT: Duration = Duration::from_secs(10);
/// Interactive focus, key, click, context-menu, and child-teardown assertion waits.
const INTERACTION_TIMEOUT: Duration = Duration::from_secs(5);

const REQUIRED_INITIAL_WIDGETS: [&str; 8] = [
    "knob_gain",
    "note_input",
    "num_drive",
    "ctx_target",
    "ctx_bg_btn",
    "scroll_contract_v",
    "scroll_contract_h",
    "toggle_popup",
];

fn snap<H: HostBackend>(h: &H) -> ContractSnapshot {
    h.probe().snapshot()
}

fn wait_for<H: HostBackend>(h: &mut H, pred: impl FnMut(&mut H) -> bool) -> bool {
    h.wait_until(INTERACTION_TIMEOUT, pred)
}

fn widget_center<H: HostBackend>(h: &mut H, id: &str) -> (f32, f32) {
    let ok = h.wait_until(LAYOUT_UPDATE_TIMEOUT, |host| {
        host.probe().snapshot().center_of(id).is_some()
    });
    assert!(ok, "timed out waiting for layout rect of widget `{id}`");
    h.probe()
        .snapshot()
        .center_of(id)
        .expect("widget center available")
}

/// Sleep slightly past MORF's double-click window (`morf::DEFAULT_DOUBLE_CLICK_MAX_SECS`, 0.50 s)
/// so consecutive primary presses at the same coordinates never coalesce into a double-click.
fn past_double_click() {
    thread::sleep(Duration::from_secs_f64(
        morf::DEFAULT_DOUBLE_CLICK_MAX_SECS + 0.05,
    ));
}

fn click_at<H: HostBackend>(h: &mut H, button: u8, lx: f32, ly: f32, mods: TestMods) {
    h.move_pointer(lx, ly, mods);
    h.pointer_down(button, lx, ly, mods);
    h.pointer_up(button, lx, ly, mods);
}

fn double_click_at<H: HostBackend>(h: &mut H, lx: f32, ly: f32) {
    let none = TestMods::default();
    h.move_pointer(lx, ly, none);
    h.pointer_down(1, lx, ly, none);
    h.pointer_up(1, lx, ly, none);
    h.pointer_down(1, lx, ly, none);
    h.pointer_up(1, lx, ly, none);
}

fn click_widget<H: HostBackend>(h: &mut H, id: &str, button: u8, mods: TestMods) {
    let (cx, cy) = widget_center(h, id);
    click_at(h, button, cx, cy, mods);
}

fn type_ascii<H: HostBackend>(h: &mut H, text: &str) {
    for ch in text.chars() {
        let mods = TestMods {
            shift: ch.is_ascii_uppercase(),
            ..TestMods::default()
        };
        h.send_key_to_plugin(TestKey::Char(ch), mods);
    }
}

fn assert_os_focus<H: HostBackend>(h: &mut H, expected: FocusOwner, context: &str) {
    if !h.session_supports_os_focus() {
        return;
    }
    let ok = h.wait_until(INTERACTION_TIMEOUT, |host| {
        host.os_focus_owner() == expected
    });
    let actual = h.os_focus_owner();
    assert!(
        ok,
        "[{plat}] {context}: expected OS focus {expected:?}, got {actual:?}",
        plat = h.platform_name()
    );
}

fn run_contract_suite<H: HostBackend>(h: &mut H) {
    let plat = h.platform_name();
    println!("[os_host_interaction] Starting real-OS contract suite on {plat}");

    // Ensure initial layout rects are ready.
    let layout_start = Instant::now();
    let ready = h.wait_until(INITIAL_LAYOUT_TIMEOUT, |host| {
        let s = host.probe().snapshot();
        s.frames_built >= 1
            && REQUIRED_INITIAL_WIDGETS
                .iter()
                .all(|id| s.center_of(id).is_some())
    });
    let layout_elapsed = layout_start.elapsed();
    if !ready {
        let s = snap(h);
        let missing: Vec<&str> = REQUIRED_INITIAL_WIDGETS
            .iter()
            .copied()
            .filter(|id| s.center_of(id).is_none())
            .collect();
        panic!(
            "[{plat}] editor failed to build initial layout rects after {:.3}s (timeout={}s, frames_built={}, rects_present={}, viewport={:?}, missing={missing:?})",
            layout_elapsed.as_secs_f64(),
            INITIAL_LAYOUT_TIMEOUT.as_secs(),
            s.frames_built,
            s.rects.len(),
            s.viewport_logical,
        );
    }
    println!(
        "[os_host_interaction] Initial layout ready on {plat} in {:.3}s (frames_built={})",
        layout_elapsed.as_secs_f64(),
        snap(h).frames_built,
    );

    // -------------------------------------------------------------------------
    // Scenario 1: Focus non-stealing (REAPER/Bitwig contract) + platform protocol
    // -------------------------------------------------------------------------
    let none = TestMods::default();
    assert_os_focus(h, FocusOwner::HostParent, "initial host focus");
    let (kx, ky) = widget_center(h, "knob_gain");
    h.move_pointer(kx, ky, none);
    h.pointer_down(1, kx, ky, none);
    assert!(
        wait_for(h, |h| snap(h).knob_gain_active),
        "[{plat}] pressing knob_gain did not activate pointer capture"
    );
    h.pointer_up(1, kx, ky, none);
    assert!(
        wait_for(h, |h| !snap(h).knob_gain_active),
        "[{plat}] releasing knob_gain did not clear pointer capture"
    );
    assert!(
        !snap(h).focus_is_text,
        "[{plat}] clicking knob_gain must not enter text focus"
    );
    assert_os_focus(
        h,
        FocusOwner::HostParent,
        "after clicking knob_gain (must not steal focus)",
    );
    h.verify_host_receives_space(false);
    h.run_platform_specific_checks();
    println!("[os_host_interaction] PASS [{plat}] 1/8 Focus non-stealing & host Space transport");

    // -------------------------------------------------------------------------
    // Scenario 2: Text box OS typing, editing keys, UTF-8 Backspace & focus release
    // -------------------------------------------------------------------------
    click_widget(h, "note_input", 1, TestMods::default());
    assert!(
        h.wait_until(INTERACTION_TIMEOUT, |host| {
            let s = host.probe().snapshot();
            s.focus_is_text && s.focused_id.as_deref() == Some("note_input")
        }),
        "[{plat}] clicking note_input must acquire text focus"
    );
    assert_os_focus(
        h,
        FocusOwner::PluginChild,
        "while note_input holds text focus",
    );

    // Select-all + Backspace clears default text.
    let select_all = h.select_all_mods();
    h.send_key_to_plugin(TestKey::Char('a'), select_all);
    h.send_key_to_plugin(TestKey::Backspace, TestMods::default());

    // Type "Abc", Backspace -> "Ab", Left + 'X' -> "AXb", Home + '1' -> "1AXb", End + '9' -> "1AXb9".
    type_ascii(h, "Abc");
    h.send_key_to_plugin(TestKey::Backspace, TestMods::default());
    h.send_key_to_plugin(TestKey::Left, TestMods::default());
    type_ascii(h, "X");
    h.send_key_to_plugin(TestKey::Home, TestMods::default());
    type_ascii(h, "1");
    h.send_key_to_plugin(TestKey::End, TestMods::default());
    type_ascii(h, "9");

    let commits_before = snap(h).note_commits;
    h.send_key_to_plugin(TestKey::Enter, TestMods::default());
    assert!(
        h.wait_until(INTERACTION_TIMEOUT, |host| {
            let s = host.probe().snapshot();
            s.note_commits > commits_before && !s.focus_is_text
        }),
        "[{plat}] Enter in note_input must commit and blur (got text={:?})",
        h.shared().note_text_string()
    );
    assert_eq!(
        h.shared().note_text_string(),
        "1AXb9",
        "[{plat}] note_input editing sequence mismatch"
    );
    assert_os_focus(
        h,
        FocusOwner::HostParent,
        "after Enter commits note_input (must release OS focus back to host)",
    );

    // Escape revert + focus release.
    click_widget(h, "note_input", 1, TestMods::default());
    assert!(
        h.wait_until(INTERACTION_TIMEOUT, |host| {
            host.probe().snapshot().focus_is_text
        }),
        "[{plat}] re-focusing note_input failed"
    );
    type_ascii(h, "ZZ");
    let cancels_before = snap(h).note_cancels;
    h.send_key_to_plugin(TestKey::Escape, TestMods::default());
    assert!(
        h.wait_until(INTERACTION_TIMEOUT, |host| {
            let s = host.probe().snapshot();
            s.note_cancels > cancels_before && !s.focus_is_text
        }),
        "[{plat}] Escape in note_input must revert and blur"
    );
    assert_eq!(
        h.shared().note_text_string(),
        "1AXb9",
        "[{plat}] Escape in note_input must restore pre-edit text"
    );
    assert_os_focus(
        h,
        FocusOwner::HostParent,
        "after Escape cancels note_input (must release OS focus back to host)",
    );
    // Verify unfocused embedded child forwards Space back to host parent after focus release.
    h.verify_host_receives_space(true);

    // Multi-byte UTF-8 char-boundary Backspace + commit.
    h.shared().set_note_text("Café");
    click_widget(h, "note_input", 1, none);
    assert!(wait_for(h, |h| snap(h).focus_is_text));
    let utf8_commits_before = snap(h).note_commits;
    h.send_key_to_plugin(TestKey::Backspace, none);
    h.send_key_to_plugin(TestKey::Enter, none);
    assert!(wait_for(h, |h| {
        let s = snap(h);
        s.note_commits > utf8_commits_before && !s.focus_is_text
    }));
    assert_eq!(
        h.shared().note_text_string(),
        "Caf",
        "[{plat}] Backspace over UTF-8 multi-byte char must delete full scalar cleanly"
    );
    // Restore canonical test note for lifecycle reopen check.
    h.shared().set_note_text("1AXb9");
    println!(
        "[os_host_interaction] PASS [{plat}] 2/8 Text input typing, navigation, UTF-8 & focus release"
    );

    // -------------------------------------------------------------------------
    // Scenario 3: Numeric entry box OS typing + Enter commit + Esc revert
    // -------------------------------------------------------------------------
    let initial_drive = h.shared().drive.value();
    assert!(
        (initial_drive - 0.2).abs() < 0.05,
        "[{plat}] expected default drive ~0.2, got {initial_drive}"
    );
    click_widget(h, "num_drive", 1, TestMods::default());
    assert!(
        h.wait_until(INTERACTION_TIMEOUT, |host| {
            let s = host.probe().snapshot();
            s.focus_is_text && s.focused_id.as_deref() == Some("num_drive")
        }),
        "[{plat}] clicking num_drive must acquire numeric text focus"
    );
    assert_os_focus(h, FocusOwner::PluginChild, "while num_drive is focused");

    type_ascii(h, "0.75");
    let num_commits_before = snap(h).num_commits;
    h.send_key_to_plugin(TestKey::Enter, TestMods::default());
    assert!(
        h.wait_until(INTERACTION_TIMEOUT, |host| {
            let s = host.probe().snapshot();
            s.num_commits > num_commits_before && !s.focus_is_text
        }),
        "[{plat}] Enter in num_drive must commit and blur"
    );
    let committed_drive = h.shared().drive.value();
    assert!(
        (committed_drive - 0.75).abs() < 1e-3,
        "[{plat}] typing 0.75 + Enter must set Drive to 0.75 (got {committed_drive})"
    );
    assert_os_focus(
        h,
        FocusOwner::HostParent,
        "after Enter commits num_drive (must release OS focus back to host)",
    );

    // Esc revert in numeric box must NOT mutate Drive.
    click_widget(h, "num_drive", 1, TestMods::default());
    assert!(h.wait_until(INTERACTION_TIMEOUT, |host| {
        host.probe().snapshot().focus_is_text
    }));
    type_ascii(h, "0.10");
    let num_cancels_before = snap(h).num_cancels;
    h.send_key_to_plugin(TestKey::Escape, TestMods::default());
    assert!(
        h.wait_until(INTERACTION_TIMEOUT, |host| {
            let s = host.probe().snapshot();
            s.num_cancels > num_cancels_before && !s.focus_is_text
        }),
        "[{plat}] Escape in num_drive must revert and blur"
    );
    assert!(
        (h.shared().drive.value() - 0.75).abs() < 1e-3,
        "[{plat}] Escape in num_drive must leave Drive unchanged at 0.75 (got {})",
        h.shared().drive.value()
    );
    assert_os_focus(h, FocusOwner::HostParent, "after Escape cancels num_drive");
    println!("[os_host_interaction] PASS [{plat}] 3/8 Numeric entry box commit & Escape revert");

    // -------------------------------------------------------------------------
    // Scenario 4: Knob drag + Shift fine-drag + Alt/double-click reset +
    //             outside-bounds drag capture + wheel increment
    // -------------------------------------------------------------------------
    let (gx, gy) = widget_center(h, "knob_gain");
    let gain_start = h.shared().gain_db.value();

    // Normal downward drag by 40px (0.0 dB -> ~-17.14 dB, well inside [-48, +12] dB without clamping).
    h.move_pointer(gx, gy, none);
    h.pointer_down(1, gx, gy, none);
    for step in 1..=5 {
        h.move_pointer(gx, gy + (step as f32) * 8.0, none);
    }
    h.pointer_up(1, gx, gy + 40.0, none);
    assert!(
        wait_for(h, |h| !snap(h).knob_gain_active
            && (h.shared().gain_db.value() - gain_start).abs() > 10.0),
        "[{plat}] normal downward drag on knob_gain must lower gain >10 dB ({gain_start} -> {})",
        h.shared().gain_db.value()
    );
    let gain_after_normal = h.shared().gain_db.value();
    let delta_normal = (gain_after_normal - gain_start).abs();

    // Shift fine-drag upward by 40px, starting offset inside the 56x56 dial so it is not coalesced
    // as a double-click with the previous press at `(gx, gy)`.
    let shift = TestMods {
        shift: true,
        ..none
    };
    let (fx, fy) = (gx + 10.0, gy + 10.0);
    h.move_pointer(fx, fy, shift);
    h.pointer_down(1, fx, fy, shift);
    for step in 1..=5 {
        h.move_pointer(fx, fy - (step as f32) * 8.0, shift);
    }
    h.pointer_up(1, fx, fy - 40.0, shift);
    assert!(
        wait_for(h, |h| !snap(h).knob_gain_active
            && (h.shared().gain_db.value() - gain_after_normal).abs() > 0.5),
        "[{plat}] Shift fine-drag on knob_gain did not move gain >0.5 dB ({gain_after_normal} -> {})",
        h.shared().gain_db.value()
    );
    let gain_after_fine = h.shared().gain_db.value();
    let delta_fine = (gain_after_fine - gain_after_normal).abs();
    let s_fine = snap(h);
    assert!(
        delta_fine > 0.5 && delta_fine < delta_normal * 0.25,
        "[{plat}] Shift fine-drag sensitivity out of range: delta_fine={delta_fine:.3} dB vs delta_normal={delta_normal:.3} dB (gain_start={gain_start:.3}, gain_after_normal={gain_after_normal:.3}, gain_after_fine={gain_after_fine:.3}, last_mods={:?}, dpi={:.2}/{:.2}, zoom={:.2})",
        s_fine.last_mods,
        s_fine.viewport_os_dpi,
        s_fine.viewport_effective_dpi,
        s_fine.viewport_effective_zoom
    );

    // Alt-click reset to default (0.0 dB).
    let alt = TestMods { alt: true, ..none };
    click_at(h, 1, gx, gy, alt);
    assert!(
        wait_for(h, |h| !snap(h).knob_gain_active
            && h.shared().gain_db.value().abs() < 0.05),
        "[{plat}] Alt-click on knob_gain must reset to 0.0 dB (got {})",
        h.shared().gain_db.value()
    );

    // Drag away, then double-click reset to default (0.0 dB). Separate this primary press at
    // `(gx, gy)` from the Alt-click above so `Ui::clock_s` advances past the double-click window.
    past_double_click();
    h.pointer_down(1, gx, gy, none);
    assert!(
        wait_for(h, |h| snap(h).knob_gain_active),
        "[{plat}] pre-double-click press must activate knob_gain"
    );
    h.move_pointer(gx, gy - 36.0, none);
    h.pointer_up(1, gx, gy - 36.0, none);
    assert!(
        wait_for(h, |h| !snap(h).knob_gain_active
            && h.shared().gain_db.value() > 4.0),
        "[{plat}] pre-double-click drag must move gain away from 0.0 dB (got {})",
        h.shared().gain_db.value()
    );
    let (dcx, dcy) = (gx - 10.0, gy - 10.0);
    double_click_at(h, dcx, dcy);
    assert!(
        wait_for(h, |h| !snap(h).knob_gain_active
            && h.shared().gain_db.value().abs() < 0.05),
        "[{plat}] double-click on knob_gain must reset to 0.0 dB (got {})",
        h.shared().gain_db.value()
    );

    // Drag capture outside window bounds (-60, -40) and clean release outside.
    h.move_pointer(gx, gy, none);
    h.pointer_down(1, gx, gy, none);
    assert!(
        wait_for(h, |h| snap(h).knob_gain_active),
        "[{plat}] knob_gain must be active while held"
    );
    h.move_pointer(-60.0, -40.0, none);
    assert!(
        wait_for(h, |h| snap(h).knob_gain_active
            && h.shared().gain_db.value() > 2.0),
        "[{plat}] dragging past top edge must keep drag capture and update gain (active={}, gain={})",
        snap(h).knob_gain_active,
        h.shared().gain_db.value()
    );
    h.pointer_up(1, -60.0, -40.0, none);
    assert!(
        wait_for(h, |h| !snap(h).knob_gain_active),
        "[{plat}] releasing outside window bounds must cleanly terminate drag capture"
    );

    // Reset via Alt-click (separated from the press at `(gx, gy)` above), then verify wheel up.
    past_double_click();
    h.pointer_down(1, gx, gy, alt);
    assert!(
        wait_for(h, |h| snap(h).knob_gain_active),
        "[{plat}] Alt-click press before wheel check must activate knob_gain"
    );
    h.pointer_up(1, gx, gy, alt);
    assert!(
        wait_for(h, |h| !snap(h).knob_gain_active
            && h.shared().gain_db.value().abs() < 0.05),
        "[{plat}] Alt-click before wheel check must reset knob_gain to 0.0 dB (got {})",
        h.shared().gain_db.value()
    );
    let gain_before_wheel = h.shared().gain_db.value();
    h.move_pointer(gx, gy, none);
    h.wheel(0.0, 1.0, gx, gy, none);
    assert!(
        wait_for(h, |h| h.shared().gain_db.value() > gain_before_wheel + 0.5),
        "[{plat}] wheel up over knob_gain must increment gain ({gain_before_wheel} -> {})",
        h.shared().gain_db.value()
    );
    println!(
        "[os_host_interaction] PASS [{plat}] 4/8 Knob drag, Shift fine, Alt/double reset, outside capture & wheel"
    );

    // -------------------------------------------------------------------------
    // Scenario 5: Vertical & horizontal OS wheel scroll containers
    // -------------------------------------------------------------------------
    let (svx, svy) = widget_center(h, "scroll_contract_v");
    h.move_pointer(svx, svy, none);
    for _ in 0..3 {
        h.wheel(0.0, -1.0, svx, svy, none);
    }
    assert!(
        wait_for(h, |h| snap(h).scroll_v_y > 0.0),
        "[{plat}] vertical wheel over scroll_contract_v must advance scroll_v_y (got {})",
        snap(h).scroll_v_y
    );

    let (shx, shy) = widget_center(h, "scroll_contract_h");
    h.move_pointer(shx, shy, none);
    for _ in 0..3 {
        h.wheel(1.0, 0.0, shx, shy, none);
    }
    assert!(
        wait_for(h, |h| snap(h).scroll_h_x > 0.0),
        "[{plat}] horizontal wheel over scroll_contract_h must advance scroll_h_x (got {})",
        snap(h).scroll_h_x
    );
    println!("[os_host_interaction] PASS [{plat}] 5/8 Vertical & horizontal OS wheel scroll");

    // -------------------------------------------------------------------------
    // Scenario 6: Context menu open + pick + Esc dismiss + outside-click
    //             dismiss without click-through to ctx_bg_btn
    // -------------------------------------------------------------------------
    click_widget(h, "ctx_bg_btn", 1, none);
    assert!(
        wait_for(h, |h| snap(h).ctx_bg_clicks == 1),
        "[{plat}] baseline click on ctx_bg_btn must register (got {})",
        snap(h).ctx_bg_clicks
    );

    // Right-click opens context menu, pick "Boost Gain".
    click_widget(h, "ctx_target", 3, TestMods::default());
    assert!(
        h.wait_until(INTERACTION_TIMEOUT, |host| {
            let s = host.probe().snapshot();
            s.ctx_menu_open && s.center_of("ctx_item_boost").is_some()
        }),
        "[{plat}] right-clicking ctx_target must open ctx_menu"
    );
    click_widget(h, "ctx_item_boost", 1, TestMods::default());
    assert!(
        h.wait_until(INTERACTION_TIMEOUT, |host| {
            let s = host.probe().snapshot();
            !s.ctx_menu_open && s.ctx_last_action.as_deref() == Some("boost")
        }),
        "[{plat}] picking ctx_item_boost must execute action and close menu"
    );
    assert_eq!(snap(h).ctx_action_count, 1);

    // Open context menu again, dismiss with Escape.
    click_widget(h, "ctx_target", 3, TestMods::default());
    assert!(h.wait_until(INTERACTION_TIMEOUT, |host| {
        host.probe().snapshot().ctx_menu_open
    }));
    h.send_key_to_plugin(TestKey::Escape, TestMods::default());
    assert!(
        h.wait_until(INTERACTION_TIMEOUT, |host| {
            !host.probe().snapshot().ctx_menu_open
        }),
        "[{plat}] Escape must dismiss open context menu"
    );

    // Open context menu again, click directly on ctx_bg_btn coordinates:
    // menu MUST dismiss AND ctx_bg_clicks MUST stay 1 (zero click-through!).
    let (bgx, bgy) = widget_center(h, "ctx_bg_btn");
    click_widget(h, "ctx_target", 3, TestMods::default());
    assert!(h.wait_until(INTERACTION_TIMEOUT, |host| {
        let s = host.probe().snapshot();
        s.ctx_menu_open && s.rects.contains_key("ctx_menu")
    }));
    let menu_rect = snap(h)
        .rects
        .get("ctx_menu")
        .copied()
        .expect("ctx_menu rect");
    assert!(
        !(bgx >= menu_rect.x
            && bgx <= menu_rect.x + menu_rect.w
            && bgy >= menu_rect.y
            && bgy <= menu_rect.y + menu_rect.h),
        "[{plat}] ctx_bg_btn center ({bgx},{bgy}) must lie outside ctx_menu ({menu_rect:?})"
    );
    click_at(h, 1, bgx, bgy, TestMods::default());
    assert!(
        h.wait_until(INTERACTION_TIMEOUT, |host| {
            !host.probe().snapshot().ctx_menu_open
        }),
        "[{plat}] outside click must dismiss context menu"
    );
    assert_eq!(
        snap(h).ctx_bg_clicks,
        1,
        "[{plat}] outside click dismissing context menu must NOT click through to ctx_bg_btn"
    );
    println!(
        "[os_host_interaction] PASS [{plat}] 6/8 Context menu pick, Esc & zero-click-through dismiss"
    );

    // -------------------------------------------------------------------------
    // Scenario 7: Child/popup window open, real UserIntent, OS click & teardown
    // -------------------------------------------------------------------------
    click_widget(h, "toggle_popup", 1, TestMods::default());
    let popup_opened = h.wait_until(POPUP_OPEN_TIMEOUT, |host| {
        let s = host.probe().snapshot();
        host.editor().plugin_window_count() == 1
            && s.popup_frames >= 1
            && s.popup_action_rect.is_some()
    });
    assert!(
        popup_opened,
        "[{plat}] clicking toggle_popup must open child popup and render >=1 frame (count={}, frames={}, action_rect={:?})",
        h.editor().plugin_window_count(),
        snap(h).popup_frames,
        snap(h).popup_action_rect
    );
    assert!(
        snap(h).popup_used_real_intent,
        "[{plat}] opening child popup must consume a genuine OS UserIntent (no synthetic fallback)"
    );
    let popup_rect = snap(h)
        .popup_action_rect
        .expect("popup_action rect available");
    let (px, py) = (
        popup_rect.x + popup_rect.w * 0.5,
        popup_rect.y + popup_rect.h * 0.5,
    );
    let clicks_before = snap(h).popup_clicks;
    h.click_popup_action(px, py);
    assert!(
        h.wait_until(INTERACTION_TIMEOUT, |host| {
            host.probe().snapshot().popup_clicks > clicks_before
        }),
        "[{plat}] clicking popup_action inside child popup must deliver OS input (clicks={})",
        snap(h).popup_clicks
    );
    click_widget(h, "toggle_popup", 1, TestMods::default());
    assert!(
        h.wait_until(INTERACTION_TIMEOUT, |host| {
            host.editor().plugin_window_count() == 0
        }),
        "[{plat}] second click on toggle_popup must close child popup"
    );
    // Reopen popup so Scenario 8 also verifies parent close tears down open popups cleanly.
    click_widget(h, "toggle_popup", 1, TestMods::default());
    assert!(
        h.wait_until(POPUP_OPEN_TIMEOUT, |host| {
            host.editor().plugin_window_count() == 1
        }),
        "[{plat}] reopening child popup before parent close failed"
    );
    println!(
        "[os_host_interaction] PASS [{plat}] 7/8 Child/popup window open, real intent, click & close"
    );

    // -------------------------------------------------------------------------
    // Scenario 8: Host lifecycle (resize, DPI 1.0 -> 1.5, close + reopen)
    // -------------------------------------------------------------------------
    h.resize_host_and_editor(920, 620);
    assert!(
        h.wait_until(LAYOUT_UPDATE_TIMEOUT, |host| {
            let (w, h_px) = host.editor().size();
            let (vw, vh) = host.probe().snapshot().viewport_logical;
            w == 920 && h_px == 620 && (vw - 920.0).abs() <= 2.0 && (vh - 620.0).abs() <= 2.0
        }),
        "[{plat}] resize_host_and_editor(920, 620) did not propagate (editor={:?}, viewport={:?})",
        h.editor().size(),
        snap(h).viewport_logical
    );

    h.set_scale_factor(1.5);
    assert!(
        h.wait_until(LAYOUT_UPDATE_TIMEOUT, |host| {
            (host.probe().snapshot().viewport_effective_dpi - 1.5).abs() < 0.05
        }),
        "[{plat}] set_scale_factor(1.5) did not propagate (effective_dpi={}, os_dpi={}, window_scale={:?})",
        snap(h).viewport_effective_dpi,
        snap(h).viewport_os_dpi,
        h.editor().window_scale()
    );

    // Rapid close + reopen on the same OS host window preserves state and tears down popup.
    h.reopen_embedded();
    assert!(
        h.editor().is_open(),
        "[{plat}] editor must be open after rapid close + reopen"
    );
    assert_eq!(
        h.editor().plugin_window_count(),
        0,
        "[{plat}] reopen must start with zero leaked child popups"
    );
    assert_eq!(
        h.shared().note_text_string(),
        "1AXb9",
        "[{plat}] note text must survive close + reopen"
    );
    assert!(
        (h.shared().drive.value() - 0.75).abs() < 1e-3,
        "[{plat}] Drive parameter must survive close + reopen"
    );
    // Verify reopened window still processes real OS pointer clicks cleanly.
    let bg_before = snap(h).ctx_bg_clicks;
    click_widget(h, "ctx_bg_btn", 1, none);
    assert!(
        wait_for(h, |h| snap(h).ctx_bg_clicks == bg_before + 1),
        "[{plat}] reopened editor must remain interactive to OS clicks (before={bg_before}, now={})",
        snap(h).ctx_bg_clicks
    );
    println!("[os_host_interaction] PASS [{plat}] 8/8 Resize, DPI 1.5x, close & reopen lifecycle");
}

// =============================================================================
// Linux X11 Real Host Harness (runs under Xvfb locally & in GitHub Actions)
// =============================================================================

#[cfg(target_os = "linux")]
mod x11_host {
    use super::*;
    use std::ffi::{CStr, CString, OsString, c_char, c_int, c_long, c_uint, c_ulong, c_void};
    use std::io::Read;
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicU8, Ordering};

    use moose_core::editor::RawWindowHandle;

    type DisplayPtr = *mut c_void;
    type Window = c_ulong;
    type Atom = c_ulong;
    type KeySym = c_ulong;
    type XErrorHandler = Option<unsafe extern "C" fn(DisplayPtr, *mut XErrorEvent) -> c_int>;

    const KEY_PRESS: c_int = 2;
    const KEY_RELEASE: c_int = 3;
    const BUTTON_PRESS: c_int = 4;
    const BUTTON_RELEASE: c_int = 5;
    const MOTION_NOTIFY: c_int = 6;
    const CLIENT_MESSAGE: c_int = 33;

    const NO_EVENT_MASK: c_long = 0;
    const KEY_PRESS_MASK: c_long = 1 << 0;
    const KEY_RELEASE_MASK: c_long = 1 << 1;
    const BUTTON_PRESS_MASK: c_long = 1 << 2;
    const BUTTON_RELEASE_MASK: c_long = 1 << 3;
    const POINTER_MOTION_MASK: c_long = 1 << 6;
    const STRUCTURE_NOTIFY_MASK: c_long = 1 << 17;
    const SUBSTRUCTURE_NOTIFY_MASK: c_long = 1 << 19;
    const FOCUS_CHANGE_MASK: c_long = 1 << 21;

    const SHIFT_MASK: c_uint = 1 << 0;
    const CONTROL_MASK: c_uint = 1 << 2;
    const MOD1_MASK: c_uint = 1 << 3;
    const MOD4_MASK: c_uint = 1 << 6;
    const BUTTON1_MASK: c_uint = 1 << 8;

    const REVERT_TO_PARENT: c_int = 2;
    const CURRENT_TIME: c_ulong = 0;
    const IS_VIEWABLE: c_int = 2;
    const BAD_MATCH: u8 = 8;

    const XK_SPACE: KeySym = 0x0020;
    const XK_BACKSPACE: KeySym = 0xff08;
    const XK_RETURN: KeySym = 0xff0d;
    const XK_ESCAPE: KeySym = 0xff1b;
    const XK_HOME: KeySym = 0xff50;
    const XK_LEFT: KeySym = 0xff51;
    const XK_END: KeySym = 0xff57;

    const XEMBED_EMBEDDED_NOTIFY: c_long = 0;
    const XEMBED_WINDOW_ACTIVATE: c_long = 1;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct XAnyEvent {
        ev_type: c_int,
        serial: c_ulong,
        send_event: c_int,
        display: DisplayPtr,
        window: Window,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct XKeyEvent {
        ev_type: c_int,
        serial: c_ulong,
        send_event: c_int,
        display: DisplayPtr,
        window: Window,
        root: Window,
        subwindow: Window,
        time: c_ulong,
        x: c_int,
        y: c_int,
        x_root: c_int,
        y_root: c_int,
        state: c_uint,
        keycode: c_uint,
        same_screen: c_int,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct XButtonEvent {
        ev_type: c_int,
        serial: c_ulong,
        send_event: c_int,
        display: DisplayPtr,
        window: Window,
        root: Window,
        subwindow: Window,
        time: c_ulong,
        x: c_int,
        y: c_int,
        x_root: c_int,
        y_root: c_int,
        state: c_uint,
        button: c_uint,
        same_screen: c_int,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct XMotionEvent {
        ev_type: c_int,
        serial: c_ulong,
        send_event: c_int,
        display: DisplayPtr,
        window: Window,
        root: Window,
        subwindow: Window,
        time: c_ulong,
        x: c_int,
        y: c_int,
        x_root: c_int,
        y_root: c_int,
        state: c_uint,
        is_hint: c_char,
        same_screen: c_int,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct XClientMessageEvent {
        ev_type: c_int,
        serial: c_ulong,
        send_event: c_int,
        display: DisplayPtr,
        window: Window,
        message_type: Atom,
        format: c_int,
        data: [c_long; 5],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    union XEvent {
        ev_type: c_int,
        any: XAnyEvent,
        key: XKeyEvent,
        button: XButtonEvent,
        motion: XMotionEvent,
        client: XClientMessageEvent,
        pad: [c_long; 24],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    #[allow(dead_code)]
    struct XWindowAttributes {
        x: c_int,
        y: c_int,
        width: c_int,
        height: c_int,
        border_width: c_int,
        depth: c_int,
        visual: *mut c_void,
        root: Window,
        class: c_int,
        bit_gravity: c_int,
        win_gravity: c_int,
        backing_store: c_int,
        backing_planes: c_ulong,
        backing_pixel: c_ulong,
        save_under: c_int,
        colormap: c_ulong,
        map_installed: c_int,
        map_state: c_int,
        all_event_masks: c_long,
        your_event_mask: c_long,
        do_not_propagate_mask: c_long,
        override_redirect: c_int,
        screen: *mut c_void,
    }

    #[cfg(target_pointer_width = "64")]
    const _: () = assert!(
        std::mem::size_of::<XWindowAttributes>() == 136
            && std::mem::align_of::<XWindowAttributes>() == 8
            && std::mem::offset_of!(XWindowAttributes, map_state) == 92
    );

    #[repr(C)]
    #[derive(Clone, Copy)]
    #[allow(dead_code)]
    struct XErrorEvent {
        ev_type: c_int,
        display: DisplayPtr,
        resourceid: c_ulong,
        serial: c_ulong,
        error_code: u8,
        request_code: u8,
        minor_code: u8,
    }

    #[cfg(target_pointer_width = "64")]
    const _: () = assert!(
        std::mem::size_of::<XErrorEvent>() == 40
            && std::mem::align_of::<XErrorEvent>() == 8
            && std::mem::offset_of!(XErrorEvent, error_code) == 32
    );

    static LAST_X_ERROR_CODE: AtomicU8 = AtomicU8::new(0);

    unsafe extern "C" fn capture_x_error(_display: DisplayPtr, event: *mut XErrorEvent) -> c_int {
        if !event.is_null() {
            // SAFETY: Xlib passes a valid pointer to `XErrorEvent` for the duration of the callback.
            let code = unsafe { (*event).error_code };
            LAST_X_ERROR_CODE.store(code, Ordering::Release);
        }
        0
    }

    struct ScopedXErrorHandler {
        prev: XErrorHandler,
    }

    impl ScopedXErrorHandler {
        /// Installs a temporary Xlib error handler on the single-threaded setup path before
        /// opening the editor so transient `BadMatch` errors during `XSetInputFocus` cannot
        /// trigger Xlib's fatal default handler.
        unsafe fn install() -> Self {
            LAST_X_ERROR_CODE.store(0, Ordering::Release);
            // SAFETY: Called on the main thread before any background X11 threads exist.
            let prev = unsafe { XSetErrorHandler(Some(capture_x_error)) };
            Self { prev }
        }
    }

    impl Drop for ScopedXErrorHandler {
        fn drop(&mut self) {
            // SAFETY: Restores the prior process error handler unconditionally.
            unsafe {
                XSetErrorHandler(self.prev);
            }
        }
    }

    #[link(name = "X11")]
    unsafe extern "C" {
        fn XOpenDisplay(display_name: *const c_char) -> DisplayPtr;
        fn XCloseDisplay(display: DisplayPtr) -> c_int;
        fn XDefaultScreen(display: DisplayPtr) -> c_int;
        fn XRootWindow(display: DisplayPtr, screen: c_int) -> Window;
        fn XCreateSimpleWindow(
            display: DisplayPtr,
            parent: Window,
            x: c_int,
            y: c_int,
            width: c_uint,
            height: c_uint,
            border_width: c_uint,
            border: c_ulong,
            background: c_ulong,
        ) -> Window;
        fn XDestroyWindow(display: DisplayPtr, w: Window) -> c_int;
        fn XSelectInput(display: DisplayPtr, w: Window, event_mask: c_long) -> c_int;
        fn XMapWindow(display: DisplayPtr, w: Window) -> c_int;
        fn XGetWindowAttributes(
            display: DisplayPtr,
            w: Window,
            window_attributes_return: *mut XWindowAttributes,
        ) -> c_int;
        fn XSetErrorHandler(handler: XErrorHandler) -> XErrorHandler;
        fn XResizeWindow(display: DisplayPtr, w: Window, width: c_uint, height: c_uint) -> c_int;
        fn XFlush(display: DisplayPtr) -> c_int;
        fn XSync(display: DisplayPtr, discard: c_int) -> c_int;
        fn XQueryTree(
            display: DisplayPtr,
            w: Window,
            root_ret: *mut Window,
            parent_ret: *mut Window,
            children_ret: *mut *mut Window,
            nchildren_ret: *mut c_uint,
        ) -> c_int;
        fn XFree(data: *mut c_void) -> c_int;
        fn XSendEvent(
            display: DisplayPtr,
            w: Window,
            propagate: c_int,
            event_mask: c_long,
            event_send: *mut XEvent,
        ) -> c_int;
        fn XKeysymToKeycode(display: DisplayPtr, keysym: KeySym) -> u8;
        fn XLookupKeysym(key_event: *mut XKeyEvent, index: c_int) -> KeySym;
        fn XGetInputFocus(
            display: DisplayPtr,
            focus_ret: *mut Window,
            revert_to_ret: *mut c_int,
        ) -> c_int;
        fn XSetInputFocus(
            display: DisplayPtr,
            focus: Window,
            revert_to: c_int,
            time: c_ulong,
        ) -> c_int;
        fn XPending(display: DisplayPtr) -> c_int;
        fn XNextEvent(display: DisplayPtr, event_return: *mut XEvent) -> c_int;
        fn XInternAtom(
            display: DisplayPtr,
            atom_name: *const c_char,
            only_if_exists: c_int,
        ) -> Atom;
        fn XFetchName(
            display: DisplayPtr,
            w: Window,
            window_name_return: *mut *mut c_char,
        ) -> c_int;
    }

    const F_SETFD: c_int = 2;
    const POLLIN: i16 = 1;
    const PR_SET_PDEATHSIG: c_int = 1;
    const SIGTERM: c_int = 15;
    const RTLD_LAZY: c_int = 1;
    const XK_SHIFT_L: KeySym = 0xFFE1;
    const XK_CONTROL_L: KeySym = 0xFFE3;
    const XK_CONTROL_R: KeySym = 0xFFE4;

    #[repr(C)]
    struct PollFd {
        fd: c_int,
        events: i16,
        revents: i16,
    }

    unsafe extern "C" {
        fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
        fn poll(fds: *mut PollFd, nfds: c_ulong, timeout: c_int) -> c_int;
        fn prctl(option: c_int, ...) -> c_int;
        fn getppid() -> c_int;
        fn kill(pid: c_int, sig: c_int) -> c_int;
        fn _exit(status: c_int) -> !;
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }

    /// Sends `SIGTERM` so `Xvfb` can unlink `/tmp/.X11-unix/X{n}` and `/tmp/.X{n}-lock`, waiting
    /// briefly for clean exit before falling back to `SIGKILL`.
    fn terminate_xvfb(child: &mut Child) {
        if child.try_wait().ok().flatten().is_some() {
            return;
        }
        if let Ok(pid) = c_int::try_from(child.id())
            && pid > 0
        {
            // SAFETY: `child` has not been reaped yet (`try_wait()` returned `None`), so `pid`
            // still uniquely identifies our child process and cannot have been recycled.
            unsafe {
                kill(pid, SIGTERM);
            }
        }
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            if child.try_wait().ok().flatten().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = child.kill();
        let _ = child.wait();
    }

    /// Child-process RAII guard that ensures a private `Xvfb` instance exits cleanly and is reaped.
    struct XvfbChild(Child);

    impl Drop for XvfbChild {
        fn drop(&mut self) {
            terminate_xvfb(&mut self.0);
        }
    }

    /// Owns a private isolated `Xvfb` display for the Linux X11 test run and restores process
    /// display/GPU environment variables on drop (after `X11Host::drop` closes the editor and X11 dpy).
    struct XvfbGuard {
        _child: XvfbChild,
        display: String,
        prev_display: Option<OsString>,
        prev_wayland: Option<OsString>,
        prev_require_gpu: Option<OsString>,
    }

    impl Drop for XvfbGuard {
        fn drop(&mut self) {
            // SAFETY: Single-threaded `harness = false` teardown after `X11Host::drop` closed
            // the editor and Xlib display connection.
            unsafe {
                match &self.prev_display {
                    Some(val) => std::env::set_var("DISPLAY", val),
                    None => std::env::remove_var("DISPLAY"),
                }
                match &self.prev_wayland {
                    Some(val) => std::env::set_var("WAYLAND_DISPLAY", val),
                    None => std::env::remove_var("WAYLAND_DISPLAY"),
                }
                match &self.prev_require_gpu {
                    Some(val) => std::env::set_var("MORF_REQUIRE_GPU", val),
                    None => std::env::remove_var("MORF_REQUIRE_GPU"),
                }
            }
        }
    }

    impl XvfbGuard {
        fn spawn_if_available() -> Option<Self> {
            const DISPLAY_BASE: u32 = 99;
            const DISPLAY_SPAN: u32 = 501; // 99..=599 — never touch live :0..:98 displays

            let use_live = std::env::var("MORF_USE_LIVE_DISPLAY")
                .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
            if use_live {
                return None;
            }

            let start_offset = std::process::id() % DISPLAY_SPAN;
            let mut last_err = String::new();
            let mut chosen: Option<(XvfbChild, String)> = None;

            for step in 0..DISPLAY_SPAN {
                let candidate = DISPLAY_BASE + ((start_offset + step) % DISPLAY_SPAN);
                let lock_path = format!("/tmp/.X{candidate}-lock");
                let sock_path = format!("/tmp/.X11-unix/X{candidate}");
                if std::fs::symlink_metadata(&lock_path).is_ok()
                    || std::fs::symlink_metadata(&sock_path).is_ok()
                {
                    continue;
                }

                let display_arg = format!(":{candidate}");
                let (mut reader, writer) =
                    std::io::pipe().expect("create pipe for Xvfb -displayfd");
                let write_fd = writer.as_raw_fd();
                let parent_pid = std::process::id() as c_int;
                let mut cmd = Command::new("Xvfb");
                cmd.args([
                    display_arg.as_str(),
                    "-displayfd",
                    &write_fd.to_string(),
                    "-screen",
                    "0",
                    "1280x1024x24",
                    "-noreset",
                    "-nolisten",
                    "tcp",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped());
                // SAFETY: `pre_exec` invokes only async-signal-safe syscalls (`prctl`, `getppid`,
                // `_exit`, `fcntl`) with plain integer arguments and no heap allocations or locks:
                // 1. `prctl(PR_SET_PDEATHSIG, SIGTERM, 0, 0, 0)` asks the Linux kernel to send
                //    `SIGTERM` to `Xvfb` if this test process dies (including `SIGKILL`) so `Xvfb`
                //    unlinks `/tmp/.X11-unix/X{n}` and `/tmp/.X{n}-lock` before exiting.
                // 2. Re-checking `getppid() != parent_pid` right after `prctl` closes the classic
                //    fork-to-prctl race if the parent already died before `PR_SET_PDEATHSIG` took
                //    effect, terminating the orphaned child via `_exit(1)`.
                // 3. `fcntl(write_fd, F_SETFD, 0)` clears `FD_CLOEXEC` so `Xvfb` inherits the write
                //    end of the `-displayfd` pipe.
                unsafe {
                    cmd.pre_exec(move || {
                        if prctl(
                            PR_SET_PDEATHSIG,
                            SIGTERM as c_ulong,
                            0 as c_ulong,
                            0 as c_ulong,
                            0 as c_ulong,
                        ) == -1
                        {
                            return Err(std::io::Error::last_os_error());
                        }
                        if getppid() != parent_pid {
                            _exit(1);
                        }
                        if fcntl(write_fd, F_SETFD, 0) == -1 {
                            return Err(std::io::Error::last_os_error());
                        }
                        Ok(())
                    });
                }

                let child = match cmd.spawn() {
                    Ok(child) => child,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
                    Err(e) => panic!("failed to spawn private Xvfb: {e}"),
                };
                drop(writer);
                let mut guard = XvfbChild(child);

                let deadline = Instant::now() + Duration::from_secs(10);
                let mut line = Vec::with_capacity(16);
                let mut byte = [0u8; 1];
                loop {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        let mut err_out = String::new();
                        terminate_xvfb(&mut guard.0);
                        if let Some(mut stderr) = guard.0.stderr.take() {
                            let _ = stderr.read_to_string(&mut err_out);
                        }
                        panic!(
                            "timed out waiting for private Xvfb {display_arg} -displayfd readiness (stderr: {err_out})"
                        );
                    }
                    let mut pfd = PollFd {
                        fd: reader.as_raw_fd(),
                        events: POLLIN,
                        revents: 0,
                    };
                    let timeout_ms = remaining.as_millis().min(c_int::MAX as u128) as c_int;
                    // SAFETY: `pfd` points to one valid `PollFd` wrapping `reader`'s open fd.
                    let rc = unsafe { poll(&mut pfd, 1, timeout_ms) };
                    if rc < 0 {
                        let err = std::io::Error::last_os_error();
                        if err.kind() == std::io::ErrorKind::Interrupted {
                            continue;
                        }
                        panic!("poll on Xvfb -displayfd pipe failed: {err}");
                    }
                    if rc == 0 {
                        continue;
                    }
                    match reader.read(&mut byte) {
                        Ok(0) => break,
                        Ok(_) => {
                            if byte[0] == b'\n' {
                                break;
                            }
                            line.push(byte[0]);
                            if line.len() >= 32 {
                                break;
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(e) => panic!("reading Xvfb -displayfd pipe failed: {e}"),
                    }
                }

                let display_str = String::from_utf8_lossy(&line);
                if let Ok(display_num) = display_str.trim().parse::<u32>() {
                    assert!(
                        display_num >= DISPLAY_BASE,
                        "private Xvfb must never claim display :{display_num} below :{DISPLAY_BASE}"
                    );
                    chosen = Some((guard, format!(":{display_num}")));
                    break;
                }

                let mut err_out = String::new();
                terminate_xvfb(&mut guard.0);
                if let Some(mut stderr) = guard.0.stderr.take() {
                    let _ = stderr.read_to_string(&mut err_out);
                }
                last_err = format!(
                    "{display_arg} exited before readiness (got {display_str:?}, stderr={err_out})"
                );
            }

            let (guard, display) = chosen.unwrap_or_else(|| {
                panic!(
                    "failed to spawn private Xvfb on displays :{DISPLAY_BASE}..=599 ({last_err})"
                )
            });
            let prev_display = std::env::var_os("DISPLAY");
            let prev_wayland = std::env::var_os("WAYLAND_DISPLAY");
            let prev_require_gpu = std::env::var_os("MORF_REQUIRE_GPU");
            // SAFETY: Single-threaded `harness = false` test setup before creating Xlib/morf-os
            // connections or spawning worker threads.
            // Xvfb lacks DRI3 swapchain support on hardware Vulkan drivers, so clear
            // `MORF_REQUIRE_GPU` strictly for this private Xvfb interaction harness to allow CPU
            // X11 presentation while GPU rendering remains covered by the dedicated Vulkan suites.
            unsafe {
                std::env::set_var("DISPLAY", &display);
                std::env::remove_var("WAYLAND_DISPLAY");
                std::env::remove_var("MORF_REQUIRE_GPU");
            }
            println!("[os_host_interaction] launched private Xvfb on DISPLAY={display}");
            Some(Self {
                _child: guard,
                display,
                prev_display,
                prev_wayland,
                prev_require_gpu,
            })
        }
    }

    pub(super) struct X11Host {
        dpy: DisplayPtr,
        root: Window,
        parent: Window,
        child: Window,
        shared: Arc<MetapluginParams>,
        probe: ContractProbe,
        editor: PluginEditor,
        scale: f64,
        button1_held: bool,
        timestamp: c_ulong,
        focus_ready: bool,
        _xvfb: Option<XvfbGuard>,
    }

    impl Drop for X11Host {
        fn drop(&mut self) {
            self.editor.close();
            if !self.dpy.is_null() {
                // SAFETY: `self.dpy` and `self.parent` are live Xlib handles created in `open`.
                unsafe {
                    if self.parent != 0 {
                        XDestroyWindow(self.dpy, self.parent);
                    }
                    XSync(self.dpy, 0);
                    XCloseDisplay(self.dpy);
                }
            }
        }
    }

    impl X11Host {
        pub(super) fn open() -> Option<Self> {
            let xvfb = XvfbGuard::spawn_if_available();
            let display_cstr = xvfb
                .as_ref()
                .map(|x| CString::new(x.display.as_str()).expect("valid Xvfb display"));
            if xvfb.is_none() {
                let display_set = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty());
                if !display_set {
                    let required = std::env::var("MORF_REQUIRE_OS_HOST_TESTS")
                        .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
                    assert!(
                        !required,
                        "MORF_REQUIRE_OS_HOST_TESTS=1 is set, but DISPLAY is unset and Xvfb is not on PATH"
                    );
                    println!(
                        "[os_host_interaction] DISPLAY unset and Xvfb not on PATH; skipping live X11 suite"
                    );
                    return None;
                }
            }

            // SAFETY: Calling standard Xlib display/window setup APIs on main thread.
            let (dpy, root, parent, focus_ready) = unsafe {
                let dpy = XOpenDisplay(display_cstr.as_ref().map_or(null(), |c| c.as_ptr()));
                assert!(
                    !dpy.is_null(),
                    "XOpenDisplay failed for DISPLAY={:?}",
                    std::env::var_os("DISPLAY")
                );
                let screen = XDefaultScreen(dpy);
                let root = XRootWindow(dpy, screen);
                let parent = XCreateSimpleWindow(
                    dpy,
                    root,
                    0,
                    0,
                    DEFAULT_EDITOR_SIZE.0,
                    DEFAULT_EDITOR_SIZE.1,
                    0,
                    0,
                    0,
                );
                assert!(parent != 0, "XCreateSimpleWindow failed");
                XSelectInput(
                    dpy,
                    parent,
                    KEY_PRESS_MASK
                        | KEY_RELEASE_MASK
                        | STRUCTURE_NOTIFY_MASK
                        | SUBSTRUCTURE_NOTIFY_MASK
                        | FOCUS_CHANGE_MASK,
                );
                XMapWindow(dpy, parent);
                let focus_ready =
                    Self::focus_window_when_viewable(dpy, parent, Duration::from_secs(2));
                (dpy, root, parent, focus_ready)
            };

            let shared = Arc::new(MetapluginParams::new());
            let probe = ContractProbe::new();
            let mut editor =
                MetapluginView::plugin_editor_with_probe(shared.clone(), probe.clone());
            editor.open(
                RawWindowHandle::X11(parent),
                live_host_context(shared.clone()),
            );
            assert!(editor.is_open(), "PluginEditor::open(X11) failed");

            let child = Self::wait_for_child_window(dpy, parent, 0);
            let mut host = Self {
                dpy,
                root,
                parent,
                child,
                shared,
                probe,
                editor,
                scale: 1.0,
                button1_held: false,
                timestamp: 100,
                focus_ready,
                _xvfb: xvfb,
            };
            host.drain_parent_events();
            Some(host)
        }

        /// Waits until `target` reaches `IsViewable` before calling `XSetInputFocus`, guarding
        /// against transient `BadMatch` protocol errors on slower Xvfb/compositor setups and
        /// retrying until `XGetInputFocus` reports `target`.
        fn focus_window_when_viewable(dpy: DisplayPtr, target: Window, timeout: Duration) -> bool {
            let deadline = Instant::now() + timeout;
            loop {
                // SAFETY: `dpy` and `target` are live X11 handles; `XWindowAttributes` matches
                // Xlib's C layout (compile-time asserted on LP64).
                let viewable = unsafe {
                    XSync(dpy, 0);
                    let mut attrs: XWindowAttributes = std::mem::zeroed();
                    XGetWindowAttributes(dpy, target, &mut attrs) != 0
                        && attrs.map_state == IS_VIEWABLE
                };
                if viewable {
                    // SAFETY: Installed only around `XSetInputFocus` + `XSync` on the main test
                    // thread and restored on drop.
                    let err_code = unsafe {
                        let _guard = ScopedXErrorHandler::install();
                        XSetInputFocus(dpy, target, REVERT_TO_PARENT, CURRENT_TIME);
                        XSync(dpy, 0);
                        LAST_X_ERROR_CODE.load(Ordering::Acquire)
                    };
                    if err_code == 0 {
                        let mut cur_focus: Window = 0;
                        let mut revert: c_int = 0;
                        // SAFETY: `dpy` is live; query current input focus window.
                        unsafe {
                            XGetInputFocus(dpy, &mut cur_focus, &mut revert);
                        }
                        if cur_focus == target {
                            return true;
                        }
                    } else {
                        assert_eq!(
                            err_code, BAD_MATCH,
                            "unexpected X11 protocol error {err_code} from XSetInputFocus"
                        );
                    }
                }
                if Instant::now() >= deadline {
                    return false;
                }
                thread::sleep(Duration::from_millis(5));
            }
        }

        fn wait_for_child_window(dpy: DisplayPtr, parent: Window, exclude: Window) -> Window {
            const CHILD_WINDOW_TIMEOUT: Duration = Duration::from_secs(15);
            let started = Instant::now();
            let deadline = started + CHILD_WINDOW_TIMEOUT;
            while Instant::now() < deadline {
                // SAFETY: `XQueryTree` writes a freshly allocated child window array freed via `XFree`.
                let found = unsafe {
                    let mut root_ret: Window = 0;
                    let mut parent_ret: Window = 0;
                    let mut children: *mut Window = null_mut();
                    let mut nchildren: c_uint = 0;
                    let ok = XQueryTree(
                        dpy,
                        parent,
                        &mut root_ret,
                        &mut parent_ret,
                        &mut children,
                        &mut nchildren,
                    );
                    let mut picked = 0;
                    if ok != 0 && !children.is_null() {
                        let slice = std::slice::from_raw_parts(children, nchildren as usize);
                        if let Some(&w) = slice.iter().rev().find(|&&w| w != 0 && w != exclude) {
                            picked = w;
                        }
                        XFree(children.cast());
                    }
                    picked
                };
                if found != 0 {
                    return found;
                }
                thread::sleep(Duration::from_millis(10));
            }
            panic!(
                "timed out after {:.3}s waiting for embedded X11 child window under parent {parent:#x}",
                started.elapsed().as_secs_f64()
            );
        }

        fn next_time(&mut self) -> c_ulong {
            self.timestamp = self.timestamp.wrapping_add(15);
            self.timestamp
        }

        fn to_phys(&self, lx: f32, ly: f32) -> (c_int, c_int) {
            (
                (f64::from(lx) * self.scale).round() as c_int,
                (f64::from(ly) * self.scale).round() as c_int,
            )
        }

        fn mods_mask(&self, mods: TestMods, include_btn1: bool) -> c_uint {
            let mut m = 0;
            if mods.shift {
                m |= SHIFT_MASK;
            }
            if mods.ctrl {
                m |= CONTROL_MASK;
            }
            if mods.alt {
                m |= MOD1_MASK;
            }
            if mods.meta {
                m |= MOD4_MASK;
            }
            if include_btn1 && self.button1_held {
                m |= BUTTON1_MASK;
            }
            m
        }

        fn keysym_for(key: TestKey) -> KeySym {
            match key {
                TestKey::Char(c) => c as KeySym,
                TestKey::Space => XK_SPACE,
                TestKey::Backspace => XK_BACKSPACE,
                TestKey::Enter => XK_RETURN,
                TestKey::Escape => XK_ESCAPE,
                TestKey::Left => XK_LEFT,
                TestKey::Home => XK_HOME,
                TestKey::End => XK_END,
            }
        }

        fn send_key_to_window(&mut self, target: Window, key: TestKey, mods: TestMods) {
            let ks = Self::keysym_for(key);
            // SAFETY: `self.dpy` is valid; `XKeysymToKeycode` queries the X server keymap.
            let kc = unsafe { XKeysymToKeycode(self.dpy, ks) };
            assert!(kc != 0, "XKeysymToKeycode returned 0 for keysym {ks:#x}");
            let state = self.mods_mask(mods, false);
            let t_press = self.next_time();
            let t_rel = self.next_time();
            let mut press = XEvent {
                key: XKeyEvent {
                    ev_type: KEY_PRESS,
                    serial: 0,
                    send_event: 1,
                    display: self.dpy,
                    window: target,
                    root: self.root,
                    subwindow: 0,
                    time: t_press,
                    x: 16,
                    y: 16,
                    x_root: 16,
                    y_root: 16,
                    state,
                    keycode: c_uint::from(kc),
                    same_screen: 1,
                },
            };
            let mut release = press;
            release.key.ev_type = KEY_RELEASE;
            release.key.time = t_rel;
            // SAFETY: `press` and `release` are properly initialized `XKeyEvent`s for live `target`.
            unsafe {
                XSendEvent(self.dpy, target, 0, KEY_PRESS_MASK, &mut press);
                XSendEvent(self.dpy, target, 0, KEY_RELEASE_MASK, &mut release);
                XFlush(self.dpy);
            }
        }

        fn drain_parent_events(&mut self) -> Vec<KeySym> {
            let mut keys = Vec::new();
            // SAFETY: `self.dpy` is valid; drain pending events queued for `self.parent`.
            unsafe {
                XSync(self.dpy, 0);
                while XPending(self.dpy) > 0 {
                    let mut ev = XEvent { pad: [0; 24] };
                    XNextEvent(self.dpy, &mut ev);
                    if ev.any.ev_type == KEY_PRESS && ev.any.window == self.parent {
                        let ks = XLookupKeysym(&mut ev.key, 0);
                        keys.push(ks);
                    }
                }
            }
            keys
        }

        fn find_popup_window(&self) -> Option<Window> {
            // SAFETY: Query top-level X11 windows under `self.root` and match title via `XFetchName`.
            unsafe {
                let mut root_ret: Window = 0;
                let mut parent_ret: Window = 0;
                let mut children: *mut Window = null_mut();
                let mut nchildren: c_uint = 0;
                let ok = XQueryTree(
                    self.dpy,
                    self.root,
                    &mut root_ret,
                    &mut parent_ret,
                    &mut children,
                    &mut nchildren,
                );
                let mut found = None;
                if ok != 0 && !children.is_null() {
                    let slice = std::slice::from_raw_parts(children, nchildren as usize);
                    for &w in slice.iter().rev() {
                        if w == 0 || w == self.parent || w == self.child {
                            continue;
                        }
                        let mut name_ptr: *mut c_char = null_mut();
                        if XFetchName(self.dpy, w, &mut name_ptr) != 0 && !name_ptr.is_null() {
                            let is_match =
                                CStr::from_ptr(name_ptr).to_str() == Ok("MORF Metaplugin Popup");
                            XFree(name_ptr.cast());
                            if is_match {
                                found = Some(w);
                                break;
                            }
                        }
                    }
                    XFree(children.cast());
                }
                found
            }
        }

        /// Prove the embedded X11 loop processes a fresh pointer event sent *after* prior async
        /// X11 traffic rather than being satisfied by any stale in-flight frame.
        ///
        /// Moves onto a distinct hover target (`target_id`) with Shift held so `Driver::advance`
        /// must rebuild (`hover_target_would_change`) and publish `last_mods = (true, false, false, false)`,
        /// then moves onto `restore_id` with cleared modifiers so subsequent checks see clean state.
        fn sync_event_loop_roundtrip(&mut self, target_id: &str, restore_id: &str, context: &str) {
            debug_assert_ne!(target_id, restore_id);
            let before = self.probe.snapshot();
            assert_eq!(
                before.last_mods,
                (false, false, false, false),
                "{context}: expected cleared modifiers before X11 roundtrip probe"
            );
            let probe_mods = TestMods {
                shift: true,
                ..TestMods::default()
            };
            let (tx, ty) = widget_center(self, target_id);
            self.move_pointer(tx, ty, probe_mods);
            assert!(
                self.wait_until(INTERACTION_TIMEOUT, |host| {
                    let s = host.probe.snapshot();
                    s.frames_built > before.frames_built
                        && s.last_mods == (true, false, false, false)
                }),
                "{context} (did not observe probe Shift modifier on `{target_id}`; last_mods={:?})",
                self.probe.snapshot().last_mods
            );
            let after_probe = self.probe.snapshot().frames_built;
            let (rx, ry) = widget_center(self, restore_id);
            self.move_pointer(rx, ry, TestMods::default());
            assert!(
                self.wait_until(INTERACTION_TIMEOUT, |host| {
                    let s = host.probe.snapshot();
                    s.frames_built > after_probe && s.last_mods == (false, false, false, false)
                }),
                "{context} (did not restore cleared modifiers on `{restore_id}`; last_mods={:?})",
                self.probe.snapshot().last_mods
            );
        }

        /// Injects real server-level modifier press/release events via `XTestFakeKeyEvent`
        /// (NOT `XSendEvent` with hand-written `state`) while the pointer stays completely
        /// stationary, verifying post-event `ui.mods()` delivery, zero stuck modifiers on
        /// release, and Left+Right modifier chord tracking.
        pub(super) fn verify_stationary_xtest_modifiers(&mut self) {
            type XTestQueryExtFn = unsafe extern "C" fn(
                DisplayPtr,
                *mut c_int,
                *mut c_int,
                *mut c_int,
                *mut c_int,
            ) -> c_int;
            type XTestFakeKeyFn = unsafe extern "C" fn(DisplayPtr, c_uint, c_int, c_ulong) -> c_int;

            struct XTestLib {
                fake_key: XTestFakeKeyFn,
                dpy: DisplayPtr,
                pressed: Vec<u8>,
            }
            impl XTestLib {
                fn open(dpy: DisplayPtr) -> Self {
                    // SAFETY: `libXtst.so.6` and symbol names are valid NUL-terminated strings;
                    // `XTestQueryExtension` and `XTestFakeKeyEvent` match libXtst's C ABI.
                    // Intentionally never `dlclose` because libXtst registers an Xlib
                    // `XESetCloseDisplay` hook on `dpy` that runs during `XCloseDisplay`.
                    unsafe {
                        let handle = dlopen(c"libXtst.so.6".as_ptr(), RTLD_LAZY);
                        assert!(
                            !handle.is_null(),
                            "libXtst.so.6 is required for real XTest stationary modifier tests"
                        );
                        let q_sym = dlsym(handle, c"XTestQueryExtension".as_ptr());
                        let k_sym = dlsym(handle, c"XTestFakeKeyEvent".as_ptr());
                        assert!(
                            !q_sym.is_null() && !k_sym.is_null(),
                            "failed to resolve XTest symbols from libXtst.so.6"
                        );
                        let query: XTestQueryExtFn = std::mem::transmute(q_sym);
                        let fake_key: XTestFakeKeyFn = std::mem::transmute(k_sym);
                        let (mut ev_base, mut err_base, mut major, mut minor) = (0, 0, 0, 0);
                        let ok = query(dpy, &mut ev_base, &mut err_base, &mut major, &mut minor);
                        assert!(ok != 0, "X server does not support XTEST extension");
                        Self {
                            fake_key,
                            dpy,
                            pressed: Vec::new(),
                        }
                    }
                }
                fn key(&mut self, kc: u8, press: bool) {
                    if press {
                        self.pressed.push(kc);
                    } else if let Some(pos) = self.pressed.iter().position(|&k| k == kc) {
                        self.pressed.swap_remove(pos);
                    }
                    // SAFETY: `self.dpy` is live and `self.fake_key` is a valid libXtst symbol.
                    unsafe {
                        (self.fake_key)(self.dpy, c_uint::from(kc), c_int::from(press), 0);
                        XSync(self.dpy, 0);
                    }
                }
            }
            impl Drop for XTestLib {
                fn drop(&mut self) {
                    // SAFETY: Release any held keys so Xvfb keyboard state stays clean on teardown.
                    unsafe {
                        for kc in self.pressed.drain(..) {
                            (self.fake_key)(self.dpy, c_uint::from(kc), 0, 0);
                        }
                        XSync(self.dpy, 0);
                    }
                }
            }

            // Prove the reopened X11 editor loop is live and settles on `knob_gain` with cleared
            // modifiers, then never move the pointer again during the stationary XTest checks.
            self.sync_event_loop_roundtrip(
                "knob_drive",
                "knob_gain",
                "[Linux X11 (Xvfb)] pre-stationary-xtest baseline",
            );

            // Wait for `self.child` to be viewable and actually own X11 keyboard focus before
            // injecting real server-level XTest key events (avoids transient Xvfb focus races
            // immediately after `reopen_embedded`).
            let focused =
                Self::focus_window_when_viewable(self.dpy, self.child, Duration::from_secs(2));
            assert!(
                focused && self.os_focus_owner() == FocusOwner::PluginChild,
                "[Linux X11 (Xvfb)] embedded child window must own X11 focus before XTest modifier injection (focused={focused}, owner={:?})",
                self.os_focus_owner()
            );

            // SAFETY: `self.dpy` is live; query server keycodes for real modifier keysyms.
            let (kc_shift_l, kc_ctrl_l, kc_ctrl_r) = unsafe {
                (
                    XKeysymToKeycode(self.dpy, XK_SHIFT_L),
                    XKeysymToKeycode(self.dpy, XK_CONTROL_L),
                    XKeysymToKeycode(self.dpy, XK_CONTROL_R),
                )
            };
            assert!(
                kc_shift_l != 0 && kc_ctrl_l != 0 && kc_ctrl_r != 0,
                "expected non-zero X11 keycodes for Shift_L={kc_shift_l}, Control_L={kc_ctrl_l}, Control_R={kc_ctrl_r}"
            );

            let mut xtest = XTestLib::open(self.dpy);

            // 1. Ctrl down (pointer stationary) -> ctrl == true.
            xtest.key(kc_ctrl_l, true);
            assert!(
                self.wait_until(INTERACTION_TIMEOUT, |host| {
                    host.probe.snapshot().last_mods == (false, true, false, false)
                }),
                "[Linux X11 (Xvfb)] stationary Ctrl_L down must deliver ctrl=true; got {:?}",
                self.probe.snapshot().last_mods
            );

            // 2. Ctrl up (pointer stationary) -> ctrl == false (NOT stuck!).
            xtest.key(kc_ctrl_l, false);
            assert!(
                self.wait_until(INTERACTION_TIMEOUT, |host| {
                    host.probe.snapshot().last_mods == (false, false, false, false)
                }),
                "[Linux X11 (Xvfb)] stationary Ctrl_L up must clear ctrl=false; got {:?}",
                self.probe.snapshot().last_mods
            );
            // Verify ctrl stays false across subsequent frames without pointer motion.
            for _ in 0..5 {
                self.editor.on_timer();
                thread::sleep(Duration::from_millis(16));
            }
            assert_eq!(
                self.probe.snapshot().last_mods,
                (false, false, false, false),
                "[Linux X11 (Xvfb)] ctrl must stay false across idle ticks after release"
            );

            // 3. Shift down -> shift == true, Shift up -> shift == false.
            xtest.key(kc_shift_l, true);
            assert!(
                self.wait_until(INTERACTION_TIMEOUT, |host| {
                    host.probe.snapshot().last_mods == (true, false, false, false)
                }),
                "[Linux X11 (Xvfb)] stationary Shift_L down must deliver shift=true; got {:?}",
                self.probe.snapshot().last_mods
            );
            xtest.key(kc_shift_l, false);
            assert!(
                self.wait_until(INTERACTION_TIMEOUT, |host| {
                    host.probe.snapshot().last_mods == (false, false, false, false)
                }),
                "[Linux X11 (Xvfb)] stationary Shift_L up must clear shift=false; got {:?}",
                self.probe.snapshot().last_mods
            );

            // 4. Left + Right Control chord: Control_L down, Control_R down, Control_L up -> ctrl stays true;
            //    Control_R up -> ctrl becomes false.
            xtest.key(kc_ctrl_l, true);
            assert!(
                self.wait_until(INTERACTION_TIMEOUT, |host| {
                    host.probe.snapshot().last_mods == (false, true, false, false)
                }),
                "[Linux X11 (Xvfb)] Control_L down must set ctrl=true; got {:?}",
                self.probe.snapshot().last_mods
            );
            xtest.key(kc_ctrl_r, true);
            for _ in 0..3 {
                self.editor.on_timer();
                thread::sleep(Duration::from_millis(16));
            }
            assert_eq!(
                self.probe.snapshot().last_mods,
                (false, true, false, false),
                "[Linux X11 (Xvfb)] Control_L + Control_R held must keep ctrl=true"
            );
            xtest.key(kc_ctrl_l, false);
            for _ in 0..5 {
                self.editor.on_timer();
                thread::sleep(Duration::from_millis(16));
            }
            assert_eq!(
                self.probe.snapshot().last_mods,
                (false, true, false, false),
                "[Linux X11 (Xvfb)] releasing Control_L while Control_R is held must keep ctrl=true"
            );
            xtest.key(kc_ctrl_r, false);
            assert!(
                self.wait_until(INTERACTION_TIMEOUT, |host| {
                    host.probe.snapshot().last_mods == (false, false, false, false)
                }),
                "[Linux X11 (Xvfb)] releasing final Control_R must clear ctrl=false; got {:?}",
                self.probe.snapshot().last_mods
            );
        }
    }

    impl HostBackend for X11Host {
        fn platform_name(&self) -> &'static str {
            "Linux X11 (Xvfb)"
        }
        fn editor(&self) -> &PluginEditor {
            &self.editor
        }
        fn probe(&self) -> &ContractProbe {
            &self.probe
        }
        fn shared(&self) -> &Arc<MetapluginParams> {
            &self.shared
        }
        fn select_all_mods(&self) -> TestMods {
            TestMods {
                ctrl: true,
                ..TestMods::default()
            }
        }

        fn wait_until(
            &mut self,
            timeout: Duration,
            mut pred: impl FnMut(&mut Self) -> bool,
        ) -> bool {
            let deadline = Instant::now() + timeout;
            while Instant::now() < deadline {
                if pred(self) {
                    return true;
                }
                thread::sleep(Duration::from_millis(5));
            }
            pred(self)
        }

        fn move_pointer(&mut self, lx: f32, ly: f32, mods: TestMods) {
            let (px, py) = self.to_phys(lx, ly);
            let t = self.next_time();
            let mut ev = XEvent {
                motion: XMotionEvent {
                    ev_type: MOTION_NOTIFY,
                    serial: 0,
                    send_event: 1,
                    display: self.dpy,
                    window: self.child,
                    root: self.root,
                    subwindow: 0,
                    time: t,
                    x: px,
                    y: py,
                    x_root: px,
                    y_root: py,
                    state: self.mods_mask(mods, true),
                    is_hint: 0,
                    same_screen: 1,
                },
            };
            // SAFETY: Valid `XMotionEvent` sent to live embedded child window.
            unsafe {
                XSendEvent(self.dpy, self.child, 0, POINTER_MOTION_MASK, &mut ev);
                XFlush(self.dpy);
            }
        }

        fn pointer_down(&mut self, button: u8, lx: f32, ly: f32, mods: TestMods) {
            if button == 1 {
                self.button1_held = true;
            }
            let (px, py) = self.to_phys(lx, ly);
            let t = self.next_time();
            let mut ev = XEvent {
                button: XButtonEvent {
                    ev_type: BUTTON_PRESS,
                    serial: 0,
                    send_event: 1,
                    display: self.dpy,
                    window: self.child,
                    root: self.root,
                    subwindow: 0,
                    time: t,
                    x: px,
                    y: py,
                    x_root: px,
                    y_root: py,
                    state: self.mods_mask(mods, false),
                    button: c_uint::from(button),
                    same_screen: 1,
                },
            };
            // SAFETY: Valid `XButtonEvent` press sent to live embedded child window.
            unsafe {
                XSendEvent(self.dpy, self.child, 0, BUTTON_PRESS_MASK, &mut ev);
                XFlush(self.dpy);
            }
        }

        fn pointer_up(&mut self, button: u8, lx: f32, ly: f32, mods: TestMods) {
            let state = self.mods_mask(mods, true);
            if button == 1 {
                self.button1_held = false;
            }
            let (px, py) = self.to_phys(lx, ly);
            let t = self.next_time();
            let mut ev = XEvent {
                button: XButtonEvent {
                    ev_type: BUTTON_RELEASE,
                    serial: 0,
                    send_event: 1,
                    display: self.dpy,
                    window: self.child,
                    root: self.root,
                    subwindow: 0,
                    time: t,
                    x: px,
                    y: py,
                    x_root: px,
                    y_root: py,
                    state,
                    button: c_uint::from(button),
                    same_screen: 1,
                },
            };
            // SAFETY: Valid `XButtonEvent` release sent to live embedded child window.
            unsafe {
                XSendEvent(self.dpy, self.child, 0, BUTTON_RELEASE_MASK, &mut ev);
                XFlush(self.dpy);
            }
        }

        fn wheel(&mut self, dx: f32, dy: f32, lx: f32, ly: f32, mods: TestMods) {
            let btn = if dy > 0.0 {
                4u8
            } else if dy < 0.0 {
                5u8
            } else if dx < 0.0 {
                6u8
            } else {
                7u8
            };
            self.pointer_down(btn, lx, ly, mods);
            self.pointer_up(btn, lx, ly, mods);
        }

        fn send_key_to_plugin(&mut self, key: TestKey, mods: TestMods) {
            let child = self.child;
            self.send_key_to_window(child, key, mods);
        }

        fn verify_host_receives_space(&mut self, test_child_forwarding: bool) {
            self.drain_parent_events();
            // 1. Direct Space sent to host parent window arrives cleanly.
            let parent = self.parent;
            self.send_key_to_window(parent, TestKey::Space, TestMods::default());
            let direct_ok = self.wait_until(INTERACTION_TIMEOUT, |host| {
                host.drain_parent_events().contains(&XK_SPACE)
            });
            assert!(direct_ok, "X11 host parent must receive direct XK_space");

            // 2. Space sent directly to unfocused embedded child window MUST be forwarded back
            //    to `parent` by `morf-os` (never swallowed!).
            if test_child_forwarding {
                let child = self.child;
                self.send_key_to_window(child, TestKey::Space, TestMods::default());
                let forwarded_ok = self.wait_until(INTERACTION_TIMEOUT, |host| {
                    host.drain_parent_events().contains(&XK_SPACE)
                });
                assert!(
                    forwarded_ok,
                    "unfocused X11 embedded child must forward XK_space back to host parent"
                );
            }
        }

        fn os_focus_owner(&mut self) -> FocusOwner {
            let mut focus: Window = 0;
            let mut revert: c_int = 0;
            // SAFETY: `self.dpy` is live; query current X11 input focus window.
            unsafe {
                XSync(self.dpy, 0);
                XGetInputFocus(self.dpy, &mut focus, &mut revert);
            }
            if focus == self.parent {
                FocusOwner::HostParent
            } else if focus == self.child {
                FocusOwner::PluginChild
            } else {
                FocusOwner::Unknown
            }
        }

        fn session_supports_os_focus(&self) -> bool {
            self.focus_ready
        }

        fn resize_host_and_editor(&mut self, w: u32, h: u32) {
            assert!(self.editor.set_size(w, h));
            let pw = (f64::from(w) * self.scale).round().max(1.0) as c_uint;
            let ph = (f64::from(h) * self.scale).round().max(1.0) as c_uint;
            // SAFETY: `self.dpy` and `self.parent` are live X11 handles.
            unsafe {
                XResizeWindow(self.dpy, self.parent, pw, ph);
                XSync(self.dpy, 0);
            }
        }

        fn set_scale_factor(&mut self, scale: f64) {
            self.scale = scale;
            self.editor.set_scale_factor(scale);
        }

        fn reopen_embedded(&mut self) {
            self.editor.close();
            assert!(!self.editor.is_open());
            assert_eq!(self.editor.plugin_window_count(), 0);
            // Verify the X server actually destroyed the closed embedded child window (zero leak)
            // before reopening (the X server may recycle the same XID for the next client).
            let destroyed = self.wait_until(INTERACTION_TIMEOUT, |host| {
                // SAFETY: `XQueryTree` writes a child array freed via `XFree`.
                unsafe {
                    let mut root_ret: Window = 0;
                    let mut parent_ret: Window = 0;
                    let mut children: *mut Window = null_mut();
                    let mut nchildren: c_uint = 0;
                    let ok = XQueryTree(
                        host.dpy,
                        host.parent,
                        &mut root_ret,
                        &mut parent_ret,
                        &mut children,
                        &mut nchildren,
                    );
                    if !children.is_null() {
                        XFree(children.cast());
                    }
                    ok != 0 && nchildren == 0
                }
            });
            assert!(
                destroyed,
                "closing embedded X11 editor must destroy its child window under parent"
            );
            // Reset host size/scale back to 1.0x default before reopening.
            self.scale = 1.0;
            self.editor.set_scale_factor(1.0);
            let _ = self
                .editor
                .set_size(DEFAULT_EDITOR_SIZE.0, DEFAULT_EDITOR_SIZE.1);
            // SAFETY: Resize parent back to default logical dimensions before re-embedding.
            unsafe {
                XResizeWindow(
                    self.dpy,
                    self.parent,
                    DEFAULT_EDITOR_SIZE.0,
                    DEFAULT_EDITOR_SIZE.1,
                );
                XSync(self.dpy, 0);
            }
            let frames_before = self.probe.snapshot().frames_built;
            self.editor.open(
                RawWindowHandle::X11(self.parent),
                live_host_context(self.shared.clone()),
            );
            assert!(self.editor.is_open());
            self.child = Self::wait_for_child_window(self.dpy, self.parent, 0);
            let reopened = self.wait_until(REOPEN_LAYOUT_TIMEOUT, |host| {
                let s = host.probe.snapshot();
                s.frames_built > frames_before && s.center_of("ctx_bg_btn").is_some()
            });
            assert!(
                reopened,
                "reopened X11 editor did not rebuild layout rects (frames_before={frames_before}, frames_now={}, has_ctx_bg_btn={})",
                self.probe.snapshot().frames_built,
                self.probe.snapshot().center_of("ctx_bg_btn").is_some(),
            );
        }

        fn click_popup_action(&mut self, lx: f32, ly: f32) {
            let mut popup_win = 0;
            let found = self.wait_until(POPUP_OPEN_TIMEOUT, |host| {
                if let Some(w) = host.find_popup_window() {
                    popup_win = w;
                    true
                } else {
                    false
                }
            });
            assert!(
                found && popup_win != 0,
                "failed to locate live X11 popup window titled \"MORF Metaplugin Popup\""
            );
            // Synchronize a causal editor-loop round-trip on `self.child` (hover `toggle_popup` ->
            // `ctx_bg_btn` -> `ctx_target`) so the popup's initial layout frame finishes presenting
            // before sending events to `popup_win`, without being fooled by an in-flight frame.
            self.sync_event_loop_roundtrip(
                "ctx_bg_btn",
                "ctx_target",
                "main X11 editor loop did not advance after popup opened",
            );
            let (px, py) = self.to_phys(lx, ly);
            let t_mov = self.next_time();
            let t_down = self.next_time();
            let t_up = self.next_time();
            let mut mov = XEvent {
                motion: XMotionEvent {
                    ev_type: MOTION_NOTIFY,
                    serial: 0,
                    send_event: 1,
                    display: self.dpy,
                    window: popup_win,
                    root: self.root,
                    subwindow: 0,
                    time: t_mov,
                    x: px,
                    y: py,
                    x_root: px,
                    y_root: py,
                    state: 0,
                    is_hint: 0,
                    same_screen: 1,
                },
            };
            let mut down = XEvent {
                button: XButtonEvent {
                    ev_type: BUTTON_PRESS,
                    serial: 0,
                    send_event: 1,
                    display: self.dpy,
                    window: popup_win,
                    root: self.root,
                    subwindow: 0,
                    time: t_down,
                    x: px,
                    y: py,
                    x_root: px,
                    y_root: py,
                    state: 0,
                    button: 1,
                    same_screen: 1,
                },
            };
            let mut up = XEvent {
                button: XButtonEvent {
                    ev_type: BUTTON_RELEASE,
                    serial: 0,
                    send_event: 1,
                    display: self.dpy,
                    window: popup_win,
                    root: self.root,
                    subwindow: 0,
                    time: t_up,
                    x: px,
                    y: py,
                    x_root: px,
                    y_root: py,
                    state: BUTTON1_MASK,
                    button: 1,
                    same_screen: 1,
                },
            };
            // SAFETY: Valid X11 pointer events sent to the live child popup window.
            unsafe {
                XSendEvent(self.dpy, popup_win, 0, POINTER_MOTION_MASK, &mut mov);
                XSendEvent(self.dpy, popup_win, 0, BUTTON_PRESS_MASK, &mut down);
                XSendEvent(self.dpy, popup_win, 0, BUTTON_RELEASE_MASK, &mut up);
                XFlush(self.dpy);
            }
        }

        fn run_platform_specific_checks(&mut self) {
            // Dispatch real `_XEMBED` ClientMessages (`XEMBED_EMBEDDED_NOTIFY` &
            // `XEMBED_WINDOW_ACTIVATE`) to the embedded child window and verify zero crash/hang.
            let name = CString::new("_XEMBED").expect("cstring");
            // SAFETY: Intern `_XEMBED` atom and send valid 32-bit `ClientMessage`s to `self.child`.
            unsafe {
                let xembed = XInternAtom(self.dpy, name.as_ptr(), 0);
                assert!(xembed != 0, "XInternAtom(_XEMBED) failed");
                for msg in [XEMBED_EMBEDDED_NOTIFY, XEMBED_WINDOW_ACTIVATE] {
                    let mut cm = XEvent {
                        client: XClientMessageEvent {
                            ev_type: CLIENT_MESSAGE,
                            serial: 0,
                            send_event: 1,
                            display: self.dpy,
                            window: self.child,
                            message_type: xembed,
                            format: 32,
                            data: [self.next_time() as c_long, msg, 0, self.parent as c_long, 0],
                        },
                    };
                    XSendEvent(self.dpy, self.child, 0, NO_EVENT_MASK, &mut cm);
                }
                XSync(self.dpy, 0);
            }
            // Move pointer off `knob_gain` onto distinct hover targets with a causal modifier
            // round-trip so a stale in-flight frame cannot mask a hung loop after `_XEMBED`.
            self.sync_event_loop_roundtrip(
                "ctx_bg_btn",
                "ctx_target",
                "embedded X11 loop became unresponsive after _XEMBED ClientMessages",
            );
        }
    }
}

// =============================================================================
// Windows Win32 Real Host Harness (runs on windows-latest in GitHub Actions)
// =============================================================================

#[cfg(target_os = "windows")]
mod win32_host {
    use super::*;
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};

    use moose_core::editor::RawWindowHandle;

    type Hwnd = *mut c_void;
    type Hinstance = *mut c_void;
    type Hmenu = *mut c_void;
    type Hicon = *mut c_void;
    type Hcursor = *mut c_void;
    type Hbrush = *mut c_void;
    type Wparam = usize;
    type Lparam = isize;
    type Lresult = isize;
    type Bool = i32;
    type Uint = u32;
    type Dword = u32;
    type Atom = u16;

    const WS_OVERLAPPEDWINDOW: Dword = 0x00CF_0000;
    const WS_VISIBLE: Dword = 0x1000_0000;
    const SW_SHOW: i32 = 5;
    const GW_CHILD: Uint = 5;
    const PM_REMOVE: Uint = 0x0001;

    const WM_KEYDOWN: Uint = 0x0100;
    const WM_KEYUP: Uint = 0x0101;
    const WM_CHAR: Uint = 0x0102;
    const WM_MOUSEMOVE: Uint = 0x0200;
    const WM_LBUTTONDOWN: Uint = 0x0201;
    const WM_LBUTTONUP: Uint = 0x0202;
    const WM_RBUTTONDOWN: Uint = 0x0204;
    const WM_RBUTTONUP: Uint = 0x0205;
    const WM_MOUSEWHEEL: Uint = 0x020A;
    const WM_MOUSEHWHEEL: Uint = 0x020E;
    const WM_MOUSELEAVE: Uint = 0x02A3;

    const MK_LBUTTON: Wparam = 0x0001;
    const MK_RBUTTON: Wparam = 0x0002;
    const MK_SHIFT: Wparam = 0x0004;
    const MK_CONTROL: Wparam = 0x0008;

    const VK_BACK: usize = 0x08;
    const VK_RETURN: usize = 0x0D;
    const VK_SHIFT: usize = 0x10;
    const VK_CONTROL: usize = 0x11;
    const VK_MENU: usize = 0x12;
    const VK_ESCAPE: usize = 0x1B;
    const VK_SPACE: usize = 0x20;
    const VK_END: usize = 0x23;
    const VK_HOME: usize = 0x24;
    const VK_LEFT: usize = 0x25;
    const VK_OEM_PLUS: usize = 0xBB;
    const VK_OEM_MINUS: usize = 0xBD;
    const VK_OEM_PERIOD: usize = 0xBE;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct Msg {
        hwnd: Hwnd,
        message: Uint,
        wparam: Wparam,
        lparam: Lparam,
        time: Dword,
        pt: Point,
        lprivate: Dword,
    }

    #[repr(C)]
    struct WndClassExW {
        cb_size: Uint,
        style: Uint,
        lpfn_wnd_proc: Option<unsafe extern "system" fn(Hwnd, Uint, Wparam, Lparam) -> Lresult>,
        cb_cls_extra: i32,
        cb_wnd_extra: i32,
        h_instance: Hinstance,
        h_icon: Hicon,
        h_cursor: Hcursor,
        hbr_background: Hbrush,
        lpsz_menu_name: *const u16,
        lpsz_class_name: *const u16,
        h_icon_sm: Hicon,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(lp_module_name: *const u16) -> Hinstance;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterClassExW(wc: *const WndClassExW) -> Atom;
        fn UnregisterClassW(lp_class_name: *const u16, h_instance: Hinstance) -> Bool;
        fn CreateWindowExW(
            dw_ex_style: Dword,
            lp_class_name: *const u16,
            lp_window_name: *const u16,
            dw_style: Dword,
            x: i32,
            y: i32,
            n_width: i32,
            n_height: i32,
            hwnd_parent: Hwnd,
            h_menu: Hmenu,
            h_instance: Hinstance,
            lp_param: *mut c_void,
        ) -> Hwnd;
        fn DestroyWindow(hwnd: Hwnd) -> Bool;
        fn ShowWindow(hwnd: Hwnd, n_cmd_show: i32) -> Bool;
        fn UpdateWindow(hwnd: Hwnd) -> Bool;
        fn MoveWindow(hwnd: Hwnd, x: i32, y: i32, w: i32, h: i32, repaint: Bool) -> Bool;
        fn DefWindowProcW(hwnd: Hwnd, msg: Uint, wp: Wparam, lp: Lparam) -> Lresult;
        fn SendMessageW(hwnd: Hwnd, msg: Uint, wp: Wparam, lp: Lparam) -> Lresult;
        fn PostMessageW(hwnd: Hwnd, msg: Uint, wp: Wparam, lp: Lparam) -> Bool;
        fn ClientToScreen(hwnd: Hwnd, lp_point: *mut Point) -> Bool;
        fn FindWindowW(lp_class_name: *const u16, lp_window_name: *const u16) -> Hwnd;
        fn PeekMessageW(
            lp_msg: *mut Msg,
            hwnd: Hwnd,
            w_msg_filter_min: Uint,
            w_msg_filter_max: Uint,
            w_remove_msg: Uint,
        ) -> Bool;
        fn TranslateMessage(lp_msg: *const Msg) -> Bool;
        fn DispatchMessageW(lp_msg: *const Msg) -> Lresult;
        fn GetWindow(hwnd: Hwnd, u_cmd: Uint) -> Hwnd;
        fn GetFocus() -> Hwnd;
        fn SetFocus(hwnd: Hwnd) -> Hwnd;
        fn SetActiveWindow(hwnd: Hwnd) -> Hwnd;
        fn SetForegroundWindow(hwnd: Hwnd) -> Bool;
        fn GetKeyboardState(lp_key_state: *mut u8) -> Bool;
        fn SetKeyboardState(lp_key_state: *const u8) -> Bool;
    }

    thread_local! {
        static PARENT_KEYDOWN_VKS: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    }

    unsafe extern "system" fn host_wnd_proc(
        hwnd: Hwnd,
        msg: Uint,
        wp: Wparam,
        lp: Lparam,
    ) -> Lresult {
        if msg == WM_KEYDOWN {
            PARENT_KEYDOWN_VKS.with(|v| v.borrow_mut().push(wp));
        }
        // SAFETY: Standard Win32 default window procedure forwarding.
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn pack_point_lparam(x: i32, y: i32) -> Lparam {
        let lx = (x as i16) as u16 as usize;
        let ly = (y as i16) as u16 as usize;
        ((ly << 16) | lx) as Lparam
    }

    struct KeyStateGuard {
        saved: [u8; 256],
    }

    impl KeyStateGuard {
        fn apply(mods: TestMods) -> Self {
            let mut saved = [0u8; 256];
            // SAFETY: Valid 256-byte keyboard state buffer for current thread.
            unsafe {
                GetKeyboardState(saved.as_mut_ptr());
                let mut next = saved;
                next[VK_SHIFT] = if mods.shift { 0x80 } else { 0x00 };
                next[VK_CONTROL] = if mods.ctrl { 0x80 } else { 0x00 };
                next[VK_MENU] = if mods.alt { 0x80 } else { 0x00 };
                SetKeyboardState(next.as_ptr());
            }
            Self { saved }
        }
    }

    impl Drop for KeyStateGuard {
        fn drop(&mut self) {
            // SAFETY: Restores original 256-byte keyboard state saved on entry.
            unsafe {
                SetKeyboardState(self.saved.as_ptr());
            }
        }
    }

    pub(super) struct Win32Host {
        hinst: Hinstance,
        class_name: Vec<u16>,
        parent: Hwnd,
        child: Hwnd,
        shared: Arc<MetapluginParams>,
        probe: ContractProbe,
        editor: PluginEditor,
        scale: f64,
        button1_held: bool,
        focus_ready: bool,
    }

    impl Drop for Win32Host {
        fn drop(&mut self) {
            self.editor.close();
            // SAFETY: Destroy live parent HWND and unregister its window class.
            unsafe {
                if !self.parent.is_null() {
                    DestroyWindow(self.parent);
                }
                UnregisterClassW(self.class_name.as_ptr(), self.hinst);
            }
        }
    }

    impl Win32Host {
        pub(super) fn open() -> Self {
            let class_name = wide("MorfMetapluginOsHostTestWindow");
            let title = wide("MORF Metaplugin Real Win32 Host");
            // SAFETY: Standard Win32 class registration and top-level host window creation.
            let (hinst, parent, focus_ready) = unsafe {
                let hinst = GetModuleHandleW(null());
                let wc = WndClassExW {
                    cb_size: std::mem::size_of::<WndClassExW>() as Uint,
                    style: 0,
                    lpfn_wnd_proc: Some(host_wnd_proc),
                    cb_cls_extra: 0,
                    cb_wnd_extra: 0,
                    h_instance: hinst,
                    h_icon: null_mut(),
                    h_cursor: null_mut(),
                    hbr_background: null_mut(),
                    lpsz_menu_name: null(),
                    lpsz_class_name: class_name.as_ptr(),
                    h_icon_sm: null_mut(),
                };
                let _ = RegisterClassExW(&wc);
                let parent = CreateWindowExW(
                    0,
                    class_name.as_ptr(),
                    title.as_ptr(),
                    WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                    40,
                    40,
                    (DEFAULT_EDITOR_SIZE.0 + 32) as i32,
                    (DEFAULT_EDITOR_SIZE.1 + 56) as i32,
                    null_mut(),
                    null_mut(),
                    hinst,
                    null_mut(),
                );
                assert!(!parent.is_null(), "CreateWindowExW for host parent failed");
                ShowWindow(parent, SW_SHOW);
                UpdateWindow(parent);
                SetForegroundWindow(parent);
                SetActiveWindow(parent);
                SetFocus(parent);
                (hinst, parent, GetFocus() == parent)
            };

            let shared = Arc::new(MetapluginParams::new());
            let probe = ContractProbe::new();
            let mut editor =
                MetapluginView::plugin_editor_with_probe(shared.clone(), probe.clone());
            editor.open(
                RawWindowHandle::Win32(parent),
                live_host_context(shared.clone()),
            );
            assert!(editor.is_open(), "PluginEditor::open(Win32) failed");
            editor.on_timer();

            // SAFETY: Query embedded child HWND created under `parent`.
            let child = unsafe { GetWindow(parent, GW_CHILD) };
            assert!(
                !child.is_null(),
                "expected embedded Win32 child HWND under host parent"
            );

            let mut host = Self {
                hinst,
                class_name,
                parent,
                child,
                shared,
                probe,
                editor,
                scale: 1.0,
                button1_held: false,
                focus_ready,
            };
            host.pump_once();
            host
        }

        fn pump_once(&mut self) {
            // SAFETY: Standard Win32 non-blocking message pump on the host thread.
            unsafe {
                let mut msg = Msg {
                    hwnd: null_mut(),
                    message: 0,
                    wparam: 0,
                    lparam: 0,
                    time: 0,
                    pt: Point::default(),
                    lprivate: 0,
                };
                while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                    // `Win32Host` drives all pointer input on `self.child` synchronously via
                    // `SendMessageW`. Drop asynchronous `WM_MOUSEMOVE`/`WM_MOUSELEAVE` synthesized
                    // by Windows from the physical runner cursor (e.g. after `SetCapture` or
                    // `TrackMouseEvent`), which otherwise jump active drags (observed as a
                    // +528 px downward jump -> -22.629 dB during Shift fine-drag on windows-latest).
                    if msg.hwnd == self.child && matches!(msg.message, WM_MOUSEMOVE | WM_MOUSELEAVE)
                    {
                        continue;
                    }
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            self.editor.on_timer();
        }

        fn to_phys(&self, lx: f32, ly: f32) -> (i32, i32) {
            (
                (f64::from(lx) * self.scale).round() as i32,
                (f64::from(ly) * self.scale).round() as i32,
            )
        }

        fn mouse_wparam(&self, mods: TestMods, button: Option<u8>) -> Wparam {
            let mut wp = 0usize;
            if self.button1_held || button == Some(1) {
                wp |= MK_LBUTTON;
            }
            if button == Some(3) {
                wp |= MK_RBUTTON;
            }
            if mods.shift {
                wp |= MK_SHIFT;
            }
            if mods.ctrl {
                wp |= MK_CONTROL;
            }
            wp
        }

        fn vk_for(key: TestKey) -> (usize, Option<u16>) {
            match key {
                TestKey::Space => (VK_SPACE, Some(b' ' as u16)),
                TestKey::Backspace => (VK_BACK, None),
                TestKey::Enter => (VK_RETURN, None),
                TestKey::Escape => (VK_ESCAPE, None),
                TestKey::Left => (VK_LEFT, None),
                TestKey::Home => (VK_HOME, None),
                TestKey::End => (VK_END, None),
                TestKey::Char(c) => {
                    let vk = match c {
                        'a'..='z' | 'A'..='Z' => c.to_ascii_uppercase() as usize,
                        '0'..='9' => c as usize,
                        '.' => VK_OEM_PERIOD,
                        '-' => VK_OEM_MINUS,
                        '+' => VK_OEM_PLUS,
                        _ => c.to_ascii_uppercase() as usize,
                    };
                    (vk, Some(c as u16))
                }
            }
        }
    }

    impl HostBackend for Win32Host {
        fn platform_name(&self) -> &'static str {
            "Windows Win32"
        }
        fn editor(&self) -> &PluginEditor {
            &self.editor
        }
        fn probe(&self) -> &ContractProbe {
            &self.probe
        }
        fn shared(&self) -> &Arc<MetapluginParams> {
            &self.shared
        }
        fn select_all_mods(&self) -> TestMods {
            TestMods {
                ctrl: true,
                ..TestMods::default()
            }
        }

        fn wait_until(
            &mut self,
            timeout: Duration,
            mut pred: impl FnMut(&mut Self) -> bool,
        ) -> bool {
            let deadline = Instant::now() + timeout;
            while Instant::now() < deadline {
                self.pump_once();
                if pred(self) {
                    return true;
                }
                thread::sleep(Duration::from_millis(5));
            }
            self.pump_once();
            pred(self)
        }

        fn move_pointer(&mut self, lx: f32, ly: f32, mods: TestMods) {
            let _guard = KeyStateGuard::apply(mods);
            let (px, py) = self.to_phys(lx, ly);
            let wp = self.mouse_wparam(mods, None);
            // SAFETY: Synchronous `WM_MOUSEMOVE` dispatch to live embedded child HWND.
            unsafe {
                SendMessageW(self.child, WM_MOUSEMOVE, wp, pack_point_lparam(px, py));
            }
        }

        fn pointer_down(&mut self, button: u8, lx: f32, ly: f32, mods: TestMods) {
            if button == 1 {
                self.button1_held = true;
            }
            let _guard = KeyStateGuard::apply(mods);
            let (px, py) = self.to_phys(lx, ly);
            let msg = if button == 3 {
                WM_RBUTTONDOWN
            } else {
                WM_LBUTTONDOWN
            };
            let wp = self.mouse_wparam(mods, Some(button));
            // SAFETY: Synchronous button-down dispatch to live embedded child HWND.
            unsafe {
                SendMessageW(self.child, msg, wp, pack_point_lparam(px, py));
            }
        }

        fn pointer_up(&mut self, button: u8, lx: f32, ly: f32, mods: TestMods) {
            if button == 1 {
                self.button1_held = false;
            }
            let _guard = KeyStateGuard::apply(mods);
            let (px, py) = self.to_phys(lx, ly);
            let msg = if button == 3 {
                WM_RBUTTONUP
            } else {
                WM_LBUTTONUP
            };
            let wp = self.mouse_wparam(mods, None);
            // SAFETY: Synchronous button-up dispatch to live embedded child HWND.
            unsafe {
                SendMessageW(self.child, msg, wp, pack_point_lparam(px, py));
            }
        }

        fn wheel(&mut self, dx: f32, dy: f32, lx: f32, ly: f32, mods: TestMods) {
            let _guard = KeyStateGuard::apply(mods);
            let (px, py) = self.to_phys(lx, ly);
            let mut screen_pt = Point { x: px, y: py };
            // SAFETY: Convert child-client coordinates to screen coordinates as required by
            // `WM_MOUSEWHEEL` / `WM_MOUSEHWHEEL` `lParam` semantics.
            unsafe {
                let _ = ClientToScreen(self.child, &mut screen_pt);
            }
            let (msg, delta) = if dy.abs() >= dx.abs() {
                (WM_MOUSEWHEEL, (dy * 120.0).round() as i16)
            } else {
                (WM_MOUSEHWHEEL, (dx * 120.0).round() as i16)
            };
            let wp = ((delta as u16 as usize) << 16) | self.mouse_wparam(mods, None);
            // SAFETY: Synchronous wheel message dispatch to live embedded child HWND.
            unsafe {
                SendMessageW(
                    self.child,
                    msg,
                    wp,
                    pack_point_lparam(screen_pt.x, screen_pt.y),
                );
            }
        }

        fn send_key_to_plugin(&mut self, key: TestKey, mods: TestMods) {
            let _guard = KeyStateGuard::apply(mods);
            let (vk, ch) = Self::vk_for(key);
            let emit_char = ch.filter(|_| !mods.ctrl && !mods.meta && !mods.alt);
            // SAFETY: Mirror real Win32 `TranslateMessage` -> `DispatchMessageW` queue ordering:
            // queue `WM_CHAR` BEFORE `WM_KEYDOWN` so `win32.rs::pending_char` (`PeekMessageW`
            // with `PM_NOREMOVE`) inspects the translated character during `admit_key`, then
            // dispatch the queued `WM_CHAR` before `WM_KEYUP` while `KeyStateGuard` is active.
            unsafe {
                if let Some(code) = emit_char {
                    PostMessageW(self.child, WM_CHAR, usize::from(code), 1);
                }
                SendMessageW(self.child, WM_KEYDOWN, vk, 1);
                if emit_char.is_some() {
                    let mut msg = Msg {
                        hwnd: null_mut(),
                        message: 0,
                        wparam: 0,
                        lparam: 0,
                        time: 0,
                        pt: Point::default(),
                        lprivate: 0,
                    };
                    while PeekMessageW(&mut msg, self.child, WM_CHAR, WM_CHAR, PM_REMOVE) != 0 {
                        DispatchMessageW(&msg);
                    }
                }
                SendMessageW(self.child, WM_KEYUP, vk, 1);
            }
        }

        fn verify_host_receives_space(&mut self, test_child_forwarding: bool) {
            PARENT_KEYDOWN_VKS.with(|v| v.borrow_mut().clear());
            if test_child_forwarding {
                // Send Space directly to unfocused child HWND; `win32.rs` must forward it to `parent`.
                self.send_key_to_plugin(TestKey::Space, TestMods::default());
                self.pump_once();
                let got = PARENT_KEYDOWN_VKS.with(|v| v.borrow().contains(&VK_SPACE));
                assert!(
                    got,
                    "unfocused Win32 embedded child must forward VK_SPACE to host parent HWND"
                );
            } else {
                // Direct Space to host parent HWND arrives cleanly.
                // SAFETY: Send WM_KEYDOWN(VK_SPACE) directly to live host parent HWND.
                unsafe {
                    SendMessageW(self.parent, WM_KEYDOWN, VK_SPACE, 1);
                }
                let got = PARENT_KEYDOWN_VKS.with(|v| v.borrow().contains(&VK_SPACE));
                assert!(got, "Win32 host parent must receive direct VK_SPACE");
            }
        }

        fn os_focus_owner(&mut self) -> FocusOwner {
            // SAFETY: Query thread's live Win32 focus HWND.
            let focus = unsafe { GetFocus() };
            if focus == self.parent {
                FocusOwner::HostParent
            } else if focus == self.child {
                FocusOwner::PluginChild
            } else {
                FocusOwner::Unknown
            }
        }

        fn session_supports_os_focus(&self) -> bool {
            self.focus_ready
        }

        fn resize_host_and_editor(&mut self, w: u32, h: u32) {
            assert!(self.editor.set_size(w, h));
            let pw = (f64::from(w) * self.scale).round().max(1.0) as i32;
            let ph = (f64::from(h) * self.scale).round().max(1.0) as i32;
            // SAFETY: Resize host parent HWND to match requested size.
            unsafe {
                MoveWindow(self.parent, 40, 40, pw + 32, ph + 56, 1);
            }
        }

        fn set_scale_factor(&mut self, scale: f64) {
            self.scale = scale;
            self.editor.set_scale_factor(scale);
        }

        fn reopen_embedded(&mut self) {
            self.editor.close();
            assert!(!self.editor.is_open());
            assert_eq!(self.editor.plugin_window_count(), 0);
            self.scale = 1.0;
            self.editor.set_scale_factor(1.0);
            let _ = self
                .editor
                .set_size(DEFAULT_EDITOR_SIZE.0, DEFAULT_EDITOR_SIZE.1);
            // SAFETY: Resize Win32 host parent back to default dimensions before re-embedding.
            unsafe {
                MoveWindow(
                    self.parent,
                    40,
                    40,
                    (DEFAULT_EDITOR_SIZE.0 + 32) as i32,
                    (DEFAULT_EDITOR_SIZE.1 + 56) as i32,
                    1,
                );
            }
            let frames_before = self.probe.snapshot().frames_built;
            self.editor.open(
                RawWindowHandle::Win32(self.parent),
                live_host_context(self.shared.clone()),
            );
            assert!(self.editor.is_open());
            self.pump_once();
            // SAFETY: Query newly created embedded child HWND under `self.parent`.
            self.child = unsafe { GetWindow(self.parent, GW_CHILD) };
            assert!(
                !self.child.is_null(),
                "expected new Win32 child HWND after reopen"
            );
            let reopened = self.wait_until(REOPEN_LAYOUT_TIMEOUT, |host| {
                let s = host.probe.snapshot();
                s.frames_built > frames_before && s.center_of("ctx_bg_btn").is_some()
            });
            assert!(
                reopened,
                "reopened Win32 editor did not rebuild layout rects (frames_before={frames_before}, frames_now={}, has_ctx_bg_btn={})",
                self.probe.snapshot().frames_built,
                self.probe.snapshot().center_of("ctx_bg_btn").is_some(),
            );
        }

        fn click_popup_action(&mut self, lx: f32, ly: f32) {
            let popup_title = wide("MORF Metaplugin Popup");
            let mut popup_hwnd: Hwnd = null_mut();
            let found = self.wait_until(POPUP_OPEN_TIMEOUT, |_host| {
                // SAFETY: Lookup top-level Win32 popup HWND by exact window title.
                popup_hwnd = unsafe { FindWindowW(null(), popup_title.as_ptr()) };
                !popup_hwnd.is_null()
            });
            assert!(
                found && !popup_hwnd.is_null(),
                "failed to locate live Win32 popup HWND titled \"MORF Metaplugin Popup\""
            );
            let (px, py) = self.to_phys(lx, ly);
            let lp = pack_point_lparam(px, py);
            // SAFETY: Dispatch real Win32 pointer move/down/up messages to the live popup HWND.
            unsafe {
                SendMessageW(popup_hwnd, WM_MOUSEMOVE, 0, lp);
                SendMessageW(popup_hwnd, WM_LBUTTONDOWN, MK_LBUTTON, lp);
                SendMessageW(popup_hwnd, WM_LBUTTONUP, 0, lp);
            }
            self.pump_once();
        }

        fn run_platform_specific_checks(&mut self) {}
    }
}

// =============================================================================
// macOS AppKit Real Host Harness (runs on macos-15 in GitHub Actions)
// =============================================================================

#[cfg(target_os = "macos")]
mod appkit_host {
    use super::*;
    use std::cell::RefCell;
    use std::ffi::{CStr, CString, c_char, c_void};
    use std::mem::transmute;
    use std::ptr::{null, null_mut};
    use std::sync::OnceLock;

    use moose_core::editor::RawWindowHandle;

    type Id = *mut c_void;
    type Sel = *const c_void;
    type Class = *const c_void;
    type NsuInteger = usize;
    type NsInteger = isize;

    const NS_EVENT_TYPE_LEFT_MOUSE_DOWN: NsuInteger = 1;
    const NS_EVENT_TYPE_LEFT_MOUSE_UP: NsuInteger = 2;
    const NS_EVENT_TYPE_RIGHT_MOUSE_DOWN: NsuInteger = 3;
    const NS_EVENT_TYPE_RIGHT_MOUSE_UP: NsuInteger = 4;
    const NS_EVENT_TYPE_MOUSE_MOVED: NsuInteger = 5;
    const NS_EVENT_TYPE_LEFT_MOUSE_DRAGGED: NsuInteger = 6;
    const NS_EVENT_TYPE_KEY_DOWN: NsuInteger = 10;
    const NS_EVENT_TYPE_KEY_UP: NsuInteger = 11;

    const NS_MOD_SHIFT: NsuInteger = 1 << 17;
    const NS_MOD_CONTROL: NsuInteger = 1 << 18;
    const NS_MOD_OPTION: NsuInteger = 1 << 19;
    const NS_MOD_COMMAND: NsuInteger = 1 << 20;

    const NS_WINDOW_STYLE_MASK: NsuInteger = (1 << 0) | (1 << 1) | (1 << 2) | (1 << 3);
    const NS_BACKING_STORE_BUFFERED: NsuInteger = 2;
    const CG_SCROLL_EVENT_UNIT_LINE: u32 = 1;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct NsPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct NsSize {
        width: f64,
        height: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct NsRect {
        origin: NsPoint,
        size: NsSize,
    }

    #[link(name = "objc")]
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> Class;
        fn objc_allocateClassPair(
            superclass: Class,
            name: *const c_char,
            extra_bytes: usize,
        ) -> *mut c_void;
        fn class_addMethod(
            cls: *mut c_void,
            name: Sel,
            imp: *const c_void,
            types: *const c_char,
        ) -> i8;
        fn objc_registerClassPair(cls: *mut c_void);
        fn sel_registerName(name: *const c_char) -> Sel;
        fn objc_msgSend();
    }

    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {}

    #[link(name = "Foundation", kind = "framework")]
    unsafe extern "C" {}

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        // Non-variadic macOS 10.13+ API (avoids ARM64 C-variadic ABI UB on `CGEventCreateScrollWheelEvent`).
        fn CGEventCreateScrollWheelEvent2(
            source: *const c_void,
            units: u32,
            wheel_count: u32,
            wheel1: i32,
            wheel2: i32,
            wheel3: i32,
        ) -> *mut c_void;
        fn CFRelease(cf: *const c_void);
    }

    thread_local! {
        static HOST_KEYCODES: RefCell<Vec<u16>> = const { RefCell::new(Vec::new()) };
    }

    extern "C" fn host_view_accepts_first_responder(_self: Id, _cmd: Sel) -> i8 {
        1 // YES
    }

    extern "C" fn host_view_key_down(_self: Id, _cmd: Sel, ev: Id) {
        if !ev.is_null() {
            // SAFETY: AppKit invokes `keyDown:` with a live `NSEvent*`.
            let code: u16 = unsafe {
                let f: unsafe extern "C" fn(Id, Sel) -> u16 = transmute(objc_msgSend as *const ());
                f(ev, sel("keyCode"))
            };
            HOST_KEYCODES.with(|v| v.borrow_mut().push(code));
        }
    }

    fn host_view_class() -> Class {
        static CLS: OnceLock<usize> = OnceLock::new();
        let raw = *CLS.get_or_init(|| {
            let name = CString::new("MorfMetapluginHostContentView").expect("class name");
            // SAFETY: Register a minimal `NSView` subclass once on the macOS main thread
            // overriding `acceptsFirstResponder` -> YES and `keyDown:` to capture host keys.
            unsafe {
                let existing = objc_getClass(name.as_ptr());
                if !existing.is_null() {
                    return existing as usize;
                }
                let pair = objc_allocateClassPair(cls("NSView"), name.as_ptr(), 0);
                assert!(
                    !pair.is_null(),
                    "objc_allocateClassPair(MorfMetapluginHostContentView) failed"
                );
                let ok_afr = class_addMethod(
                    pair,
                    sel("acceptsFirstResponder"),
                    host_view_accepts_first_responder as *const c_void,
                    c"c@:".as_ptr(),
                );
                let ok_kd = class_addMethod(
                    pair,
                    sel("keyDown:"),
                    host_view_key_down as *const c_void,
                    c"v@:@".as_ptr(),
                );
                assert!(ok_afr != 0 && ok_kd != 0, "class_addMethod failed");
                objc_registerClassPair(pair);
                pair as usize
            }
        });
        raw as Class
    }

    fn cls(name: &str) -> Class {
        let c = CString::new(name).expect("class name");
        // SAFETY: Query standard Foundation/AppKit Objective-C class by NUL-terminated name.
        let p = unsafe { objc_getClass(c.as_ptr()) };
        assert!(!p.is_null(), "Objective-C class `{name}` not found");
        p
    }

    fn sel(name: &str) -> Sel {
        let c = CString::new(name).expect("selector name");
        // SAFETY: Register/lookup Objective-C selector by NUL-terminated name.
        unsafe { sel_registerName(c.as_ptr()) }
    }

    unsafe fn msg0_id(obj: Id, s: Sel) -> Id {
        // SAFETY: Caller guarantees receiver and selector match `fn(Id, Sel) -> Id`.
        let f: unsafe extern "C" fn(Id, Sel) -> Id =
            unsafe { transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, s) }
    }

    unsafe fn msg0_void(obj: Id, s: Sel) {
        // SAFETY: Caller guarantees receiver and selector match `fn(Id, Sel)`.
        let f: unsafe extern "C" fn(Id, Sel) = unsafe { transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, s) }
    }

    unsafe fn msg1_id_void(obj: Id, s: Sel, a1: Id) {
        // SAFETY: Caller guarantees receiver and selector match `fn(Id, Sel, Id)`.
        let f: unsafe extern "C" fn(Id, Sel, Id) = unsafe { transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, s, a1) }
    }

    unsafe fn msg1_id_bool(obj: Id, s: Sel, a1: Id) -> bool {
        // SAFETY: Caller guarantees receiver and selector match `fn(Id, Sel, Id) -> i8`.
        let f: unsafe extern "C" fn(Id, Sel, Id) -> i8 =
            unsafe { transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, s, a1) != 0 }
    }

    unsafe fn ns_string(s: &str) -> Id {
        let c = CString::new(s).expect("nsstring");
        // SAFETY: `NSString::stringWithUTF8String:` returns an autoreleased `NSString*`.
        let f: unsafe extern "C" fn(Id, Sel, *const c_char) -> Id =
            unsafe { transmute(objc_msgSend as *const ()) };
        unsafe {
            f(
                cls("NSString") as Id,
                sel("stringWithUTF8String:"),
                c.as_ptr(),
            )
        }
    }

    pub(super) struct AppKitHost {
        pool: Id,
        window: Id,
        parent_view: Id,
        child_view: Id,
        shared: Arc<MetapluginParams>,
        probe: ContractProbe,
        editor: PluginEditor,
        button1_held: bool,
        timestamp: f64,
        focus_ready: bool,
    }

    impl Drop for AppKitHost {
        fn drop(&mut self) {
            self.editor.close();
            // SAFETY: Close NSWindow and drain the outer NSAutoreleasePool on the main thread.
            unsafe {
                if !self.window.is_null() {
                    msg0_void(self.window, sel("close"));
                }
                if !self.pool.is_null() {
                    msg0_void(self.pool, sel("drain"));
                }
            }
        }
    }

    impl AppKitHost {
        pub(super) fn open() -> Self {
            // SAFETY: Called on macOS main thread (`harness = false`); creates real NSApplication,
            // NSWindow, and host NSView.
            let (pool, window, parent_view, focus_ready) = unsafe {
                let pool = msg0_id(
                    msg0_id(cls("NSAutoreleasePool") as Id, sel("alloc")),
                    sel("init"),
                );
                let app = msg0_id(cls("NSApplication") as Id, sel("sharedApplication"));
                let set_policy: unsafe extern "C" fn(Id, Sel, NsInteger) -> i8 =
                    transmute(objc_msgSend as *const ());
                let _ = set_policy(app, sel("setActivationPolicy:"), 1); // Accessory

                let rect = NsRect {
                    origin: NsPoint { x: 40.0, y: 40.0 },
                    size: NsSize {
                        width: f64::from(DEFAULT_EDITOR_SIZE.0),
                        height: f64::from(DEFAULT_EDITOR_SIZE.1),
                    },
                };
                let win_alloc = msg0_id(cls("NSWindow") as Id, sel("alloc"));
                let init_win: unsafe extern "C" fn(
                    Id,
                    Sel,
                    NsRect,
                    NsuInteger,
                    NsuInteger,
                    i8,
                ) -> Id = transmute(objc_msgSend as *const ());
                let window = init_win(
                    win_alloc,
                    sel("initWithContentRect:styleMask:backing:defer:"),
                    rect,
                    NS_WINDOW_STYLE_MASK,
                    NS_BACKING_STORE_BUFFERED,
                    0,
                );
                assert!(!window.is_null(), "NSWindow creation failed");
                let host_frame = NsRect {
                    origin: NsPoint { x: 0.0, y: 0.0 },
                    size: rect.size,
                };
                let view_alloc = msg0_id(host_view_class() as Id, sel("alloc"));
                let init_view: unsafe extern "C" fn(Id, Sel, NsRect) -> Id =
                    transmute(objc_msgSend as *const ());
                let parent_view = init_view(view_alloc, sel("initWithFrame:"), host_frame);
                assert!(
                    !parent_view.is_null(),
                    "MorfMetapluginHostContentView initWithFrame: failed"
                );
                msg1_id_void(window, sel("setContentView:"), parent_view);
                msg1_id_void(window, sel("makeKeyAndOrderFront:"), null_mut());
                let accepted = msg1_id_bool(window, sel("makeFirstResponder:"), parent_view);
                let fr = msg0_id(window, sel("firstResponder"));
                assert!(
                    accepted && fr == parent_view,
                    "host NSView subclass must accept firstResponder on macOS"
                );
                (pool, window, parent_view, fr == parent_view)
            };

            let shared = Arc::new(MetapluginParams::new());
            let probe = ContractProbe::new();
            let mut editor =
                MetapluginView::plugin_editor_with_probe(shared.clone(), probe.clone());
            editor.open(
                RawWindowHandle::AppKit(parent_view),
                live_host_context(shared.clone()),
            );
            assert!(editor.is_open(), "PluginEditor::open(AppKit) failed");
            editor.on_timer();

            let child_view = Self::find_child_view(parent_view);
            let mut host = Self {
                pool,
                window,
                parent_view,
                child_view,
                shared,
                probe,
                editor,
                button1_held: false,
                timestamp: 1.0,
                focus_ready,
            };
            host.pump_once();
            host
        }

        fn find_child_view(parent_view: Id) -> Id {
            // SAFETY: Query `parent_view.subviews.lastObject` on the main thread.
            let child = unsafe {
                let subviews = msg0_id(parent_view, sel("subviews"));
                msg0_id(subviews, sel("lastObject"))
            };
            assert!(
                !child.is_null(),
                "expected embedded MORF NSView subview under host NSView"
            );
            child
        }

        fn pump_once(&mut self) {
            // SAFETY: Spin current NSRunLoop briefly to process AppKit events, then tick editor.
            unsafe {
                let run_loop = msg0_id(cls("NSRunLoop") as Id, sel("currentRunLoop"));
                let date_f: unsafe extern "C" fn(Id, Sel, f64) -> Id =
                    transmute(objc_msgSend as *const ());
                let until = date_f(
                    cls("NSDate") as Id,
                    sel("dateWithTimeIntervalSinceNow:"),
                    0.002,
                );
                msg1_id_void(run_loop, sel("runUntilDate:"), until);
            }
            self.editor.on_timer();
        }

        fn next_timestamp(&mut self) -> f64 {
            self.timestamp += 0.016;
            self.timestamp
        }

        fn window_number(&self) -> NsInteger {
            // SAFETY: `self.window` is a live NSWindow.
            let f: unsafe extern "C" fn(Id, Sel) -> NsInteger =
                unsafe { transmute(objc_msgSend as *const ()) };
            unsafe { f(self.window, sel("windowNumber")) }
        }

        fn to_window_point(&self, lx: f32, ly: f32) -> NsPoint {
            let pt = NsPoint {
                x: f64::from(lx),
                y: f64::from(ly),
            };
            // SAFETY: `self.child_view` is a live flipped NSView; `convertPoint:toView:nil`
            // converts child-local logical coordinates into NSWindow bottom-left coordinates.
            let f: unsafe extern "C" fn(Id, Sel, NsPoint, Id) -> NsPoint =
                unsafe { transmute(objc_msgSend as *const ()) };
            unsafe { f(self.child_view, sel("convertPoint:toView:"), pt, null_mut()) }
        }

        fn mod_flags(mods: TestMods) -> NsuInteger {
            let mut f = 0;
            if mods.shift {
                f |= NS_MOD_SHIFT;
            }
            if mods.ctrl {
                f |= NS_MOD_CONTROL;
            }
            if mods.alt {
                f |= NS_MOD_OPTION;
            }
            if mods.meta {
                f |= NS_MOD_COMMAND;
            }
            f
        }

        fn make_mouse_event(
            &mut self,
            ev_type: NsuInteger,
            lx: f32,
            ly: f32,
            mods: TestMods,
        ) -> Id {
            let loc = self.to_window_point(lx, ly);
            let ts = self.next_timestamp();
            let win_num = self.window_number();
            // SAFETY: Construct standard AppKit `NSEvent` mouse event on the main thread.
            let f: unsafe extern "C" fn(
                Id,
                Sel,
                NsuInteger,
                NsPoint,
                NsuInteger,
                f64,
                NsInteger,
                Id,
                NsInteger,
                NsInteger,
                f32,
            ) -> Id = unsafe { transmute(objc_msgSend as *const ()) };
            unsafe {
                f(
                    cls("NSEvent") as Id,
                    sel(
                        "mouseEventWithType:location:modifierFlags:timestamp:windowNumber:context:eventNumber:clickCount:pressure:",
                    ),
                    ev_type,
                    loc,
                    Self::mod_flags(mods),
                    ts,
                    win_num,
                    null_mut(),
                    0,
                    1,
                    1.0,
                )
            }
        }

        fn mac_key_parts(key: TestKey) -> (u16, String, String) {
            match key {
                TestKey::Enter => (36, "\r".to_owned(), "\r".to_owned()),
                TestKey::Space => (49, " ".to_owned(), " ".to_owned()),
                TestKey::Backspace => (51, "\u{7f}".to_owned(), "\u{7f}".to_owned()),
                TestKey::Escape => (53, "\u{1b}".to_owned(), "\u{1b}".to_owned()),
                TestKey::Home => (115, "\u{f729}".to_owned(), "\u{f729}".to_owned()),
                TestKey::End => (119, "\u{f72b}".to_owned(), "\u{f72b}".to_owned()),
                TestKey::Left => (123, "\u{f702}".to_owned(), "\u{f702}".to_owned()),
                TestKey::Char(c) => {
                    let code = match c.to_ascii_lowercase() {
                        'a' => 0,
                        'b' => 11,
                        'c' => 8,
                        'x' => 7,
                        'z' => 6,
                        '0' => 29,
                        '1' => 18,
                        '5' => 23,
                        '7' => 26,
                        '9' => 25,
                        '.' => 47,
                        _ => 0,
                    };
                    (code, c.to_string(), c.to_ascii_lowercase().to_string())
                }
            }
        }
    }

    impl HostBackend for AppKitHost {
        fn platform_name(&self) -> &'static str {
            "macOS AppKit"
        }
        fn editor(&self) -> &PluginEditor {
            &self.editor
        }
        fn probe(&self) -> &ContractProbe {
            &self.probe
        }
        fn shared(&self) -> &Arc<MetapluginParams> {
            &self.shared
        }
        fn select_all_mods(&self) -> TestMods {
            TestMods {
                meta: true,
                ..TestMods::default()
            }
        }

        fn wait_until(
            &mut self,
            timeout: Duration,
            mut pred: impl FnMut(&mut Self) -> bool,
        ) -> bool {
            let deadline = Instant::now() + timeout;
            while Instant::now() < deadline {
                self.pump_once();
                if pred(self) {
                    return true;
                }
                thread::sleep(Duration::from_millis(5));
            }
            self.pump_once();
            pred(self)
        }

        fn move_pointer(&mut self, lx: f32, ly: f32, mods: TestMods) {
            let (ty, selector) = if self.button1_held {
                (NS_EVENT_TYPE_LEFT_MOUSE_DRAGGED, sel("mouseDragged:"))
            } else {
                (NS_EVENT_TYPE_MOUSE_MOVED, sel("mouseMoved:"))
            };
            let ev = self.make_mouse_event(ty, lx, ly, mods);
            // SAFETY: Dispatch live mouse NSEvent to embedded child NSView.
            unsafe { msg1_id_void(self.child_view, selector, ev) };
        }

        fn pointer_down(&mut self, button: u8, lx: f32, ly: f32, mods: TestMods) {
            let (ty, selector) = if button == 3 {
                (NS_EVENT_TYPE_RIGHT_MOUSE_DOWN, sel("rightMouseDown:"))
            } else {
                self.button1_held = true;
                (NS_EVENT_TYPE_LEFT_MOUSE_DOWN, sel("mouseDown:"))
            };
            let ev = self.make_mouse_event(ty, lx, ly, mods);
            // SAFETY: Dispatch live button-down NSEvent to embedded child NSView.
            unsafe { msg1_id_void(self.child_view, selector, ev) };
        }

        fn pointer_up(&mut self, button: u8, lx: f32, ly: f32, mods: TestMods) {
            let (ty, selector) = if button == 3 {
                (NS_EVENT_TYPE_RIGHT_MOUSE_UP, sel("rightMouseUp:"))
            } else {
                self.button1_held = false;
                (NS_EVENT_TYPE_LEFT_MOUSE_UP, sel("mouseUp:"))
            };
            let ev = self.make_mouse_event(ty, lx, ly, mods);
            // SAFETY: Dispatch live button-up NSEvent to embedded child NSView.
            unsafe { msg1_id_void(self.child_view, selector, ev) };
        }

        fn wheel(&mut self, dx: f32, dy: f32, _lx: f32, _ly: f32, _mods: TestMods) {
            // `macos.rs` maps `x = -scrollingDeltaX`, `y = scrollingDeltaY`.
            let wheel1 = dy.round() as i32;
            let wheel2 = (-dx).round() as i32;
            // SAFETY: Create real CGEvent scroll wheel event via non-variadic
            // `CGEventCreateScrollWheelEvent2`, wrap in NSEvent, and release CGEvent.
            unsafe {
                let cg = CGEventCreateScrollWheelEvent2(
                    null(),
                    CG_SCROLL_EVENT_UNIT_LINE,
                    2,
                    wheel1,
                    wheel2,
                    0,
                );
                assert!(!cg.is_null(), "CGEventCreateScrollWheelEvent2 failed");
                let from_cg: unsafe extern "C" fn(Id, Sel, *const c_void) -> Id =
                    transmute(objc_msgSend as *const ());
                let ev = from_cg(cls("NSEvent") as Id, sel("eventWithCGEvent:"), cg);
                CFRelease(cg);
                assert!(!ev.is_null(), "NSEvent eventWithCGEvent failed");
                msg1_id_void(self.child_view, sel("scrollWheel:"), ev);
            }
        }

        fn send_key_to_plugin(&mut self, key: TestKey, mods: TestMods) {
            let (code, chars, unmod) = Self::mac_key_parts(key);
            let ts = self.next_timestamp();
            let win_num = self.window_number();
            let loc = NsPoint { x: 16.0, y: 16.0 };
            // SAFETY: Construct real NSEvent keyDown/keyUp on main thread and dispatch to child NSView.
            unsafe {
                let ns_chars = ns_string(&chars);
                let ns_unmod = ns_string(&unmod);
                let f: unsafe extern "C" fn(
                    Id,
                    Sel,
                    NsuInteger,
                    NsPoint,
                    NsuInteger,
                    f64,
                    NsInteger,
                    Id,
                    Id,
                    Id,
                    i8,
                    u16,
                ) -> Id = transmute(objc_msgSend as *const ());
                let down = f(
                    cls("NSEvent") as Id,
                    sel(
                        "keyEventWithType:location:modifierFlags:timestamp:windowNumber:context:characters:charactersIgnoringModifiers:isARepeat:keyCode:",
                    ),
                    NS_EVENT_TYPE_KEY_DOWN,
                    loc,
                    Self::mod_flags(mods),
                    ts,
                    win_num,
                    null_mut(),
                    ns_chars,
                    ns_unmod,
                    0,
                    code,
                );
                let up = f(
                    cls("NSEvent") as Id,
                    sel(
                        "keyEventWithType:location:modifierFlags:timestamp:windowNumber:context:characters:charactersIgnoringModifiers:isARepeat:keyCode:",
                    ),
                    NS_EVENT_TYPE_KEY_UP,
                    loc,
                    Self::mod_flags(mods),
                    ts + 0.005,
                    win_num,
                    null_mut(),
                    ns_chars,
                    ns_unmod,
                    0,
                    code,
                );
                if mods.meta {
                    let handled = msg1_id_bool(self.child_view, sel("performKeyEquivalent:"), down);
                    if !handled {
                        msg1_id_void(self.child_view, sel("keyDown:"), down);
                    }
                } else {
                    msg1_id_void(self.child_view, sel("keyDown:"), down);
                }
                msg1_id_void(self.child_view, sel("keyUp:"), up);
            }
        }

        fn verify_host_receives_space(&mut self, test_child_forwarding: bool) {
            const MAC_KEYCODE_SPACE: u16 = 49;
            HOST_KEYCODES.with(|v| v.borrow_mut().clear());
            if test_child_forwarding {
                // Send Space to unfocused child NSView; `macos.rs::admit_key` must forward
                // `keyDown:` up the responder chain to our host `parent_view`.
                self.send_key_to_plugin(TestKey::Space, TestMods::default());
                self.pump_once();
                let got = HOST_KEYCODES.with(|v| v.borrow().contains(&MAC_KEYCODE_SPACE));
                assert!(
                    got,
                    "unfocused macOS embedded NSView must forward Space (keyCode 49) up responder chain to host view"
                );
            } else {
                // Direct Space to host `parent_view` arrives cleanly and child does not steal focus.
                let ts = self.next_timestamp();
                let win_num = self.window_number();
                let loc = NsPoint { x: 16.0, y: 16.0 };
                // SAFETY: Construct real NSEvent keyDown(Space) and dispatch directly to `parent_view`.
                unsafe {
                    let ns_sp = ns_string(" ");
                    let f: unsafe extern "C" fn(
                        Id,
                        Sel,
                        NsuInteger,
                        NsPoint,
                        NsuInteger,
                        f64,
                        NsInteger,
                        Id,
                        Id,
                        Id,
                        i8,
                        u16,
                    ) -> Id = transmute(objc_msgSend as *const ());
                    let down = f(
                        cls("NSEvent") as Id,
                        sel(
                            "keyEventWithType:location:modifierFlags:timestamp:windowNumber:context:characters:charactersIgnoringModifiers:isARepeat:keyCode:",
                        ),
                        NS_EVENT_TYPE_KEY_DOWN,
                        loc,
                        0,
                        ts,
                        win_num,
                        null_mut(),
                        ns_sp,
                        ns_sp,
                        0,
                        MAC_KEYCODE_SPACE,
                    );
                    msg1_id_void(self.parent_view, sel("keyDown:"), down);
                }
                let got = HOST_KEYCODES.with(|v| v.borrow().contains(&MAC_KEYCODE_SPACE));
                assert!(
                    got,
                    "macOS host NSView must receive direct Space (keyCode 49)"
                );
            }
            assert!(
                !self.probe.snapshot().focus_is_text,
                "macOS unfocused child must not enter text focus on Space"
            );
            assert_ne!(
                self.os_focus_owner(),
                FocusOwner::PluginChild,
                "macOS child view must not steal firstResponder on Space"
            );
        }

        fn os_focus_owner(&mut self) -> FocusOwner {
            // SAFETY: Query `NSWindow::firstResponder` on the main thread.
            let fr = unsafe { msg0_id(self.window, sel("firstResponder")) };
            if fr == self.parent_view || fr == self.window {
                FocusOwner::HostParent
            } else if fr == self.child_view {
                FocusOwner::PluginChild
            } else {
                FocusOwner::Unknown
            }
        }

        fn session_supports_os_focus(&self) -> bool {
            self.focus_ready
        }

        fn resize_host_and_editor(&mut self, w: u32, h: u32) {
            assert!(self.editor.set_size(w, h));
            let size = NsSize {
                width: f64::from(w),
                height: f64::from(h),
            };
            // SAFETY: Resize NSWindow content size on the main thread.
            unsafe {
                let f: unsafe extern "C" fn(Id, Sel, NsSize) = transmute(objc_msgSend as *const ());
                f(self.window, sel("setContentSize:"), size);
            }
        }

        fn set_scale_factor(&mut self, scale: f64) {
            self.editor.set_scale_factor(scale);
        }

        fn reopen_embedded(&mut self) {
            self.editor.close();
            assert!(!self.editor.is_open());
            assert_eq!(self.editor.plugin_window_count(), 0);
            self.editor.set_scale_factor(1.0);
            let _ = self
                .editor
                .set_size(DEFAULT_EDITOR_SIZE.0, DEFAULT_EDITOR_SIZE.1);
            let default_sz = NsSize {
                width: f64::from(DEFAULT_EDITOR_SIZE.0),
                height: f64::from(DEFAULT_EDITOR_SIZE.1),
            };
            // SAFETY: Resize NSWindow content back to default logical dimensions before reopening.
            unsafe {
                let f: unsafe extern "C" fn(Id, Sel, NsSize) = transmute(objc_msgSend as *const ());
                f(self.window, sel("setContentSize:"), default_sz);
            }
            let frames_before = self.probe.snapshot().frames_built;
            self.editor.open(
                RawWindowHandle::AppKit(self.parent_view),
                live_host_context(self.shared.clone()),
            );
            assert!(self.editor.is_open());
            self.pump_once();
            self.child_view = Self::find_child_view(self.parent_view);
            let reopened = self.wait_until(REOPEN_LAYOUT_TIMEOUT, |host| {
                let s = host.probe.snapshot();
                s.frames_built > frames_before && s.center_of("ctx_bg_btn").is_some()
            });
            assert!(
                reopened,
                "reopened AppKit editor did not rebuild layout rects (frames_before={frames_before}, frames_now={}, has_ctx_bg_btn={})",
                self.probe.snapshot().frames_built,
                self.probe.snapshot().center_of("ctx_bg_btn").is_some(),
            );
        }

        fn click_popup_action(&mut self, lx: f32, ly: f32) {
            let mut popup_win: Id = null_mut();
            let mut popup_view: Id = null_mut();
            let found = self.wait_until(POPUP_OPEN_TIMEOUT, |_host| {
                // SAFETY: Inspect `[NSApp windows]` on the macOS main thread to locate the live
                // popup NSWindow titled `"MORF Metaplugin Popup"`.
                unsafe {
                    let app = msg0_id(cls("NSApplication") as Id, sel("sharedApplication"));
                    let wins = msg0_id(app, sel("windows"));
                    let count_f: unsafe extern "C" fn(Id, Sel) -> NsuInteger =
                        transmute(objc_msgSend as *const ());
                    let at_f: unsafe extern "C" fn(Id, Sel, NsuInteger) -> Id =
                        transmute(objc_msgSend as *const ());
                    let utf8_f: unsafe extern "C" fn(Id, Sel) -> *const c_char =
                        transmute(objc_msgSend as *const ());
                    let count = count_f(wins, sel("count"));
                    for i in 0..count {
                        let w = at_f(wins, sel("objectAtIndex:"), i);
                        let title = msg0_id(w, sel("title"));
                        if !title.is_null() {
                            let cstr = utf8_f(title, sel("UTF8String"));
                            if !cstr.is_null()
                                && CStr::from_ptr(cstr).to_str() == Ok("MORF Metaplugin Popup")
                            {
                                popup_win = w;
                                popup_view = msg0_id(w, sel("contentView"));
                                return !popup_view.is_null();
                            }
                        }
                    }
                    false
                }
            });
            assert!(
                found && !popup_win.is_null() && !popup_view.is_null(),
                "failed to locate live macOS popup NSWindow titled \"MORF Metaplugin Popup\""
            );
            let ts = self.next_timestamp();
            // SAFETY: Convert popup-local logical coords into popup window coords and dispatch
            // real AppKit mouseMoved/mouseDown/mouseUp NSEvents to `popup_view`.
            unsafe {
                let conv_f: unsafe extern "C" fn(Id, Sel, NsPoint, Id) -> NsPoint =
                    transmute(objc_msgSend as *const ());
                let loc = conv_f(
                    popup_view,
                    sel("convertPoint:toView:"),
                    NsPoint {
                        x: f64::from(lx),
                        y: f64::from(ly),
                    },
                    null_mut(),
                );
                let num_f: unsafe extern "C" fn(Id, Sel) -> NsInteger =
                    transmute(objc_msgSend as *const ());
                let win_num = num_f(popup_win, sel("windowNumber"));
                let mk_f: unsafe extern "C" fn(
                    Id,
                    Sel,
                    NsuInteger,
                    NsPoint,
                    NsuInteger,
                    f64,
                    NsInteger,
                    Id,
                    NsInteger,
                    NsInteger,
                    f32,
                ) -> Id = transmute(objc_msgSend as *const ());
                let mk = |ty: NsuInteger, t: f64| {
                    mk_f(
                        cls("NSEvent") as Id,
                        sel(
                            "mouseEventWithType:location:modifierFlags:timestamp:windowNumber:context:eventNumber:clickCount:pressure:",
                        ),
                        ty,
                        loc,
                        0,
                        t,
                        win_num,
                        null_mut(),
                        0,
                        1,
                        1.0,
                    )
                };
                msg1_id_void(
                    popup_view,
                    sel("mouseMoved:"),
                    mk(NS_EVENT_TYPE_MOUSE_MOVED, ts),
                );
                msg1_id_void(
                    popup_view,
                    sel("mouseDown:"),
                    mk(NS_EVENT_TYPE_LEFT_MOUSE_DOWN, ts + 0.004),
                );
                msg1_id_void(
                    popup_view,
                    sel("mouseUp:"),
                    mk(NS_EVENT_TYPE_LEFT_MOUSE_UP, ts + 0.008),
                );
            }
            self.pump_once();
        }

        fn run_platform_specific_checks(&mut self) {}
    }
}

const TEST_CASE_NAME: &str = "real_os_host_embedded_interaction_suite";

fn positional_test_filter(args: &[String]) -> Option<&str> {
    let mut skip_value = false;
    for arg in args {
        if skip_value {
            skip_value = false;
            continue;
        }
        match arg.as_str() {
            "--format" | "--test-threads" | "--color" | "--logfile" | "--skip"
            | "--report-time" => {
                skip_value = true;
            }
            a if a.starts_with('-') => {}
            positional => return Some(positional),
        }
    }
    None
}

fn main() {
    // Support standard `libtest` discovery/filtering flags (`--list`, `--ignored`, filter arg)
    // so both `cargo test` and `cargo nextest` run this `harness = false` binary cleanly while
    // keeping execution on the OS main thread (required by macOS AppKit).
    let args: Vec<String> = std::env::args().skip(1).collect();
    let is_list = args.iter().any(|a| a == "--list");
    let is_ignored = args.iter().any(|a| a == "--ignored");
    if is_list {
        if !is_ignored {
            println!("{TEST_CASE_NAME}: test");
        }
        return;
    }
    if is_ignored {
        return;
    }
    if let Some(f) = positional_test_filter(&args)
        && !TEST_CASE_NAME.contains(f)
    {
        return;
    }

    #[cfg(target_os = "linux")]
    {
        if let Some(mut host) = x11_host::X11Host::open() {
            run_contract_suite(&mut host);
            host.verify_stationary_xtest_modifiers();
        }
    }
    #[cfg(target_os = "windows")]
    {
        let mut host = win32_host::Win32Host::open();
        run_contract_suite(&mut host);
    }
    #[cfg(target_os = "macos")]
    {
        let mut host = appkit_host::AppKitHost::open();
        run_contract_suite(&mut host);
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    {
        println!("[os_host_interaction] unsupported OS target; skipping");
    }
}

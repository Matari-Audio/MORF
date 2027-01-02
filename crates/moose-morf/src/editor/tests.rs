use super::*;

fn union_compute_target_damage(
    damage: &FrameDamage,
    target_ids: impl IntoIterator<Item = u64>,
    screen_rect: impl Fn(u64) -> Option<[u32; 4]>,
) -> FrameDamage {
    union_compute_dirty_damage(
        damage,
        target_ids.into_iter().map(|image_id| ComputeTargetDamage {
            image_id,
            image_size: [0, 0],
            dirty_rect: None,
        }),
        |target| {
            let r = screen_rect(target.image_id)?;
            if r[2] == 0 || r[3] == 0 {
                return None;
            }
            Some(vec![r])
        },
    )
}
use crate::testing::probe;
use morf::prelude::{block, col, row, spacer, text};
use morf::raw::Focus as _;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TestParam {
    Gain,
    Mix,
}
impl ParamIndex for TestParam {
    const COUNT: usize = 2;
    fn index(self) -> usize {
        match self {
            Self::Gain => 0,
            Self::Mix => 1,
        }
    }
}

struct DemoView {
    bridge: Bridge,
    drive: f32,
}
impl View for DemoView {
    fn build(&mut self, ui: &mut Ui) -> morf::El {
        self.drive = self.bridge.get_param(0);
        let (k, changed) = probe::drag(ui, "drive", &mut self.drive, (52.0, 60.0));
        if changed {
            self.bridge.set_param(0, self.drive);
        }
        row([text("DEMO"), k]).pad(8.0)
    }
    fn changed(&mut self) -> bool {
        self.bridge.take_dirty()
    }
}

#[derive(Default)]
struct HiDpiRightButtonView {
    clicks: usize,
}
impl View for HiDpiRightButtonView {
    fn build(&mut self, ui: &mut Ui) -> morf::El {
        if ui.clicked("right_btn") {
            self.clicks += 1;
        }
        col([
            spacer().h(64.0),
            row([
                spacer().w(220.0),
                block(200.0, 80.0)
                    .fill(morf::Color::from_rgb8(200, 200, 200))
                    .focusable()
                    .id("right_btn"),
            ]),
        ])
    }
}

#[derive(Default)]
struct TextEditView {
    value: String,
}
impl View for TextEditView {
    fn build(&mut self, ui: &mut Ui) -> morf::El {
        row([probe::text(
            ui,
            "preset_name",
            &mut self.value,
            (200.0, 32.0),
        )])
        .pad(8.0)
    }
}

/// A named group with a button and a disabled one, as a kit builds them.
#[derive(Default)]
struct NamedView {
    clicks: u32,
}
impl View for NamedView {
    fn build(&mut self, ui: &mut Ui) -> morf::El {
        self.clicks += u32::from(ui.clicked("play"));
        let named =
            |id: &str, role: &str| block(60.0, 30.0).id(id).control(morf::A11y::new(id, role));
        row([named("play", "button"), named("stop", "button").disabled()])
            .id("transport")
            .a11y(morf::A11y::new("Transport", "group"))
    }
}

#[test]
fn a_screen_reader_sees_named_controls_and_its_press_and_focus_reach_them() {
    let mut ed = open_ed(400, 200, 2.0, NamedView::default());
    assert!(ed.driver.ui().access_nodes().is_empty(), "off until asked");
    ed.driver.ui_mut().set_accessibility(true);
    ed.driver.mark_dirty();
    ed.tick(1.0 / 60.0).expect("tick");

    let nodes = ed.driver.ui().access_nodes();
    let index = |name: &str| nodes.iter().position(|n| n.a11y.name == name).expect(name);
    let (group, play, stop) = (index("Transport"), index("play"), index("stop"));
    assert_eq!(nodes[play].parent, Some(group));
    assert!(nodes[stop].disabled && !nodes[play].disabled);
    let (id, r) = (access_id(nodes[play].id), nodes[play].rect);

    ed.handle_event(NativeEvent::FocusControl(id))
        .expect("focus");
    ed.tick(1.0 / 60.0).expect("tick");
    assert!(ed.driver.ui().focused("play"));

    let s = ed.eff_scale;
    click(&mut ed, (r.x + r.w * 0.5) * s, (r.y + r.h * 0.5) * s);
    ed.tick(1.0 / 60.0).expect("tick");
    ed.tick(1.0 / 60.0).expect("tick");
    assert_eq!(ed.driver.view().clicks, 1);
}

struct PanickingView;
impl View for PanickingView {
    fn build(&mut self, _ui: &mut Ui) -> morf::El {
        panic!("simulated plugin ui panic");
    }
}

struct MinSizedView;
impl View for MinSizedView {
    fn build(&mut self, _ui: &mut Ui) -> morf::El {
        row([text("MIN")]).min_w(200.0).min_h(120.0)
    }
}

fn max_rgb_diff(a: [u8; 4], b: [u8; 4]) -> u8 {
    a[0].abs_diff(b[0])
        .max(a[1].abs_diff(b[1]))
        .max(a[2].abs_diff(b[2]))
}
fn open_ed<V: View>(w: u32, h: u32, scale: f64, view: V) -> MorfEditor<V> {
    let mut ed = MorfEditor::open(ParentWindow::Headless, w, h, scale, "T", view).expect("open");
    assert!(ed.tick(1.0 / 60.0).expect("init"));
    ed
}
fn click<V: View>(ed: &mut MorfEditor<V>, x: f32, y: f32) -> bool {
    let m = NativeMods::default();
    ed.handle_event(NativeEvent::PointerDown(NativeButton::Primary, x, y, m))
        .expect("down");
    ed.handle_event(NativeEvent::PointerUp(NativeButton::Primary, x, y, m))
        .expect("up");
    ed.tick(1.0 / 60.0).expect("click tick")
}
fn key_down<V: View>(ed: &mut MorfEditor<V>, key: NativeKey, text: &str, mods: NativeMods) {
    ed.handle_event(NativeEvent::KeyDown {
        key,
        code: None,
        text: text.into(),
        mods,
        repeat: false,
    })
    .expect("key");
}

#[test]
fn hidpi_2x_editor_renders_full_880x312_pixmap_and_clicks_align() {
    let mut ed = open_ed(440, 156, 2.0, HiDpiRightButtonView::default());
    assert_eq!((ed.pixmap.width(), ed.pixmap.height()), (880, 312));
    let bg = ed.pixmap.pixel(0, 0);
    let non_bg_far: usize = (201..312)
        .flat_map(|y| (501..880).map(move |x| (x, y)))
        .filter(|&(x, y)| max_rgb_diff(ed.pixmap.pixel(x, y), bg) > 8)
        .count();
    assert!(
        non_bg_far > 100,
        "expected rendered pixels past x > 500, y > 200 (got {non_bg_far})"
    );
    let m = NativeMods::default();
    ed.handle_event(NativeEvent::PointerDown(
        NativeButton::Primary,
        600.0,
        220.0,
        m,
    ))
    .expect("down");
    assert!(ed.tick(1.0 / 60.0).expect("down tick"));
    ed.handle_event(NativeEvent::PointerUp(
        NativeButton::Primary,
        600.0,
        220.0,
        m,
    ))
    .expect("up");
    assert!(ed.tick(1.0 / 60.0).expect("up tick"));
    assert_eq!(
        ed.driver().view().clicks,
        1,
        "physical (600, 220) at 2x must click right-side button"
    );
    ed.handle_event(NativeEvent::ScaleChanged(1.5))
        .expect("scale change");
    assert!(ed.tick(1.0 / 60.0).expect("scale tick"));
    assert_eq!((ed.pixmap.width(), ed.pixmap.height()), (660, 234));
    assert!(ed.min_size().w >= 0.0 && ed.min_size().h >= 0.0);
    ed.close();
}

#[test]
fn keyboard_typing_clipboard_paste_and_copy_roundtrip() {
    let mut ed = open_ed(320, 96, 1.0, TextEditView::default());
    let r = ed
        .driver()
        .ui()
        .rect("preset_name")
        .expect("text_input rect");
    let no_mods = NativeMods::default();
    assert!(click(&mut ed, r.x + r.w * 0.5, r.y + r.h * 0.5));
    for ch in ['H', 'i', ' '] {
        let key = if ch == ' ' {
            NativeKey::Space
        } else {
            NativeKey::Char(ch)
        };
        key_down(&mut ed, key, &ch.to_string(), no_mods);
        ed.handle_event(NativeEvent::KeyUp {
            key,
            code: None,
            mods: no_mods,
        })
        .expect("key up");
    }
    assert!(ed.tick(1.0 / 60.0).expect("type tick") && ed.driver().view().value == "Hi ");
    ed.window_mut().clipboard_set("MORF");
    let cmd = NativeMods {
        ctrl: !cfg!(target_os = "macos"),
        meta: cfg!(target_os = "macos"),
        ..NativeMods::default()
    };
    key_down(&mut ed, NativeKey::Char('v'), "v", cmd);
    assert!(ed.tick(1.0 / 60.0).expect("paste tick") && ed.driver().view().value == "Hi MORF");
    ed.window_mut().clipboard_set("");
    key_down(&mut ed, NativeKey::Char('a'), "a", cmd);
    key_down(&mut ed, NativeKey::Char('c'), "c", cmd);
    assert!(
        ed.tick(1.0 / 60.0).expect("copy tick")
            && ed.window().clipboard_get().as_deref() == Some("Hi MORF")
    );
    ed.handle_event(NativeEvent::PointerLeave).expect("leave");
    assert!(ed.input.pos.is_none());
    ed.handle_event(NativeEvent::FocusChanged(false))
        .expect("blur");
    assert!(ed.input.buttons.is_empty());
    ed.close();
}

#[test]
fn typed_bridge_edit_brackets_host_sync_and_cancel_active() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<TypedBridge<TestParam>>();
    let (bridge, mut edits) = (TypedBridge::<TestParam>::new(2), Vec::new());
    let ui = bridge.clone();
    ui.end_edit(TestParam::Gain);
    ui.begin_edit(TestParam::Gain);
    ui.begin_edit(TestParam::Gain);
    for v in [f32::NAN, -0.0, 0.75, 0.75] {
        ui.set_param(TestParam::Gain, v);
    }
    ui.end_edit(TestParam::Gain);
    ui.end_edit(TestParam::Gain);
    assert!(
        (bridge.get_param(TestParam::Gain) - 0.75).abs() < 1e-6
            && bridge.take_dirty()
            && !bridge.take_dirty()
    );
    assert!(bridge.try_drain_edits(&mut edits));
    assert_eq!(
        edits,
        vec![
            ParamEdit::Begin(TestParam::Gain),
            ParamEdit::Set(TestParam::Gain, 0.75),
            ParamEdit::End(TestParam::Gain)
        ]
    );
    edits.clear();
    {
        let _guard = bridge.lock_edits();
        assert!(!bridge.try_drain_edits(&mut edits));
    }
    bridge.set_from_host(TestParam::Mix, 0.5);
    assert!((ui.get_param(TestParam::Mix) - 0.5).abs() < 1e-6 && ui.take_dirty());
    bridge.drain_edits(&mut edits);
    assert!(
        edits.is_empty(),
        "set_from_host must not echo edits back to host"
    );
    bridge.push_meter(1, 0.42);
    assert!((ui.read_meter(1) - 0.42).abs() < 1e-6);
    ui.begin_edit(TestParam::Mix);
    bridge.drain_edits(&mut edits);
    assert_eq!(edits, vec![ParamEdit::Begin(TestParam::Mix)]);
    edits.clear();
    ui.cancel_active_edits();
    bridge.drain_edits(&mut edits);
    assert_eq!(edits, vec![ParamEdit::End(TestParam::Mix)]);
    edits.clear();
    ui.cancel_active_edits();
    bridge.drain_edits(&mut edits);
    assert!(edits.is_empty());

    // L4A-08 bounded RT drain: pops at most existing spare capacity from the VecDeque in O(k)
    // with zero reallocation, leaves overflow queued, and reports false under contention.
    ui.begin_edit(TestParam::Gain);
    ui.set_param(TestParam::Gain, 0.25);
    ui.end_edit(TestParam::Gain);
    let mut bounded = Vec::with_capacity(2);
    let initial_cap = bounded.capacity();
    assert!(bridge.try_drain_edits_bounded(&mut bounded));
    assert_eq!(bounded.capacity(), initial_cap);
    assert_eq!(
        bounded,
        vec![
            ParamEdit::Begin(TestParam::Gain),
            ParamEdit::Set(TestParam::Gain, 0.25),
        ]
    );
    bounded.clear();
    assert!(bridge.try_drain_edits_bounded(&mut bounded));
    assert_eq!(bounded.capacity(), initial_cap);
    assert_eq!(bounded, vec![ParamEdit::End(TestParam::Gain)]);

    {
        let _held = bridge.lock_edits();
        assert!(!bridge.try_drain_edits_bounded(&mut bounded));
    }
}

#[test]
fn editor_drag_wheel_scale_and_expose_behavior() {
    let audio = Bridge::new(1, 1);
    audio.set_param(0, f32::NAN);
    audio.set_param(0, -0.0);
    assert_eq!(audio.get_param(0).to_bits(), 0.0f32.to_bits());
    let mut ed = open_ed(
        200,
        100,
        2.0,
        DemoView {
            bridge: audio.clone(),
            drive: 0.0,
        },
    );
    assert_eq!(
        ed.window().headless_pixels().expect("pixels").len(),
        400 * 200 * 4
    );
    let r = ed.driver().ui().rect("drive").expect("knob");
    let (cx, cy, m) = (
        (r.x + r.w * 0.5) * 2.0,
        (r.y + r.h * 0.5) * 2.0,
        NativeMods::default(),
    );
    for ev in [
        NativeEvent::PointerDown(NativeButton::Primary, cx, cy, m),
        NativeEvent::PointerMove(cx, cy - 96.0, m),
        NativeEvent::PointerUp(NativeButton::Primary, cx, cy - 96.0, m),
    ] {
        ed.handle_event(ev).expect("event");
        assert!(ed.tick(0.016).expect("tick"));
    }
    assert!(
        ed.driver().view().drive > 0.1 && audio.get_param(0) > 0.1 && ed.input.buttons.is_empty()
    );
    let frame_edits = ed.drain_frame_edits();
    assert!(
        frame_edits
            .iter()
            .any(|(id, e)| id == "drive" && *e == Edit::Begin)
            && frame_edits
                .iter()
                .any(|(id, e)| id == "drive" && *e == Edit::End)
    );
    ed.handle_event(NativeEvent::Wheel(0.0, 1.0, m))
        .expect("wheel");
    assert!(ed.input.buttons.is_empty() && ed.tick(0.016).expect("wheel tick"));
    assert!(
        ed.handle_event(NativeEvent::Expose).expect("expose")
            && ed.window().headless_pixels() == Some(ed.pixmap.data())
    );
    ed.handle_event(NativeEvent::CloseRequested)
        .expect("close req");
    assert!(ed.close_requested());
    ed.close();
}

#[test]
fn l4a04_undrained_frame_edits_stays_strictly_bounded_at_cap() {
    let mut buf = VecDeque::new();
    let total = MAX_FRAME_EDITS + 250;
    for i in 0..total {
        let id = morf::Id::from(format!("drive-{i}").as_str());
        let edit = if i % 2 == 0 { Edit::Begin } else { Edit::End };
        push_bounded_frame_edits(&mut buf, &[(id, edit)]);
    }
    assert_eq!(
        buf.len(),
        MAX_FRAME_EDITS,
        "undrained frame_edits must remain strictly bounded at MAX_FRAME_EDITS"
    );
    assert_eq!(
        buf.front(),
        Some(&(morf::Id::from("drive-250"), Edit::Begin)),
        "oldest edits beyond cap must be evicted FIFO"
    );
    let last_edit = if (total - 1) % 2 == 0 {
        Edit::Begin
    } else {
        Edit::End
    };
    assert_eq!(
        buf.back(),
        Some(&(
            morf::Id::from(format!("drive-{}", total - 1).as_str()),
            last_edit
        )),
        "newest edits must be preserved"
    );

    // A single oversized batch also caps cleanly to the trailing MAX_FRAME_EDITS items.
    let oversized: Vec<(morf::Id, Edit)> = (0..(MAX_FRAME_EDITS + 17))
        .map(|i| {
            let id = morf::Id::from(format!("mix-{i}").as_str());
            let edit = if i % 2 == 0 { Edit::Begin } else { Edit::End };
            (id, edit)
        })
        .collect();
    push_bounded_frame_edits(&mut buf, &oversized);
    assert_eq!(buf.len(), MAX_FRAME_EDITS);
    assert_eq!(buf.front(), Some(&(morf::Id::from("mix-17"), Edit::End)));
    assert_eq!(
        buf.back(),
        Some(&(
            morf::Id::from(format!("mix-{}", MAX_FRAME_EDITS + 16).as_str()),
            Edit::Begin
        ))
    );
}

#[test]
fn focus_changed_true_hands_back_focus_on_non_text_click_and_unhandled_space() {
    let mut ed = open_ed(320, 120, 1.0, TextEditView::default());
    assert!(!ed.keyboard_focused);
    ed.handle_event(NativeEvent::FocusChanged(true))
        .expect("focus gain");
    assert!(ed.keyboard_focused);
    let _ = click(&mut ed, 300.0, 100.0);
    assert!(
        !ed.keyboard_focused,
        "clicking non-text widget must hand keyboard focus back"
    );
    ed.handle_event(NativeEvent::FocusChanged(true))
        .expect("focus gain 2");
    assert!(ed.keyboard_focused);
    key_down(&mut ed, NativeKey::Space, " ", NativeMods::default());
    assert!(
        !ed.keyboard_focused,
        "unhandled Spacebar must hand keyboard focus back"
    );
    let r = ed
        .driver()
        .ui()
        .rect("preset_name")
        .expect("text_input rect");
    assert!(click(&mut ed, r.x + r.w * 0.5, r.y + r.h * 0.5) && ed.keyboard_focused);
    assert!(click(&mut ed, 300.0, 100.0) && !ed.keyboard_focused);
    ed.close();
}

#[test]
fn callback_guard_catches_panicking_view_and_exposes_gpu_backend_and_refresh_hz() {
    let mut ed = MorfEditor::open(ParentWindow::Headless, 160, 96, 1.0, "Guard", PanickingView)
        .expect("open");
    assert_eq!(ed.gpu_backend(), ed.gpu.capabilities().backend);
    assert!(matches!(
        ed.gpu_backend(),
        GpuActiveBackend::ParallelCpu
            | GpuActiveBackend::Vulkan
            | GpuActiveBackend::Metal
            | GpuActiveBackend::D3d11
    ));
    assert!((ed.window().refresh_hz() - 60.0).abs() < f64::EPSILON);
    assert!(
        !ed.tick(1.0 / 60.0)
            .expect("panicking tick must not crash host")
            && ed.callback_guard().panic_count == 1
    );
    assert!(
        ed.callback_guard()
            .last_panic
            .as_ref()
            .is_some_and(|p| p.message.contains("simulated plugin ui panic"))
    );
    ed.handle_event(NativeEvent::CloseRequested)
        .expect("close req");
    ed.run(&AtomicBool::new(false))
        .expect("run returns once close is requested");
    ed.close();
}

#[test]
fn below_min_size_resize_crops_pixmap_without_shrinking_layout() {
    let mut ed = open_ed(320, 160, 1.0, MinSizedView);
    let (min_w, min_h) = ed.min_size_u32();
    assert!(min_w >= 200 && min_h >= 120);
    ed.handle_event(NativeEvent::Resize(60, 20))
        .expect("below-min resize");
    // Immediately after NativeEvent::Resize, logical and physical remain 1:1 synced (no silent logical-only inflation).
    assert_eq!(
        ((ed.width, ed.height), (ed.phys_width, ed.phys_height)),
        ((60, 20), (60, 20))
    );
    // On tick, grow-to-minimum resizes logical, physical, window, and pixmap atomically in lockstep.
    assert!(ed.tick(1.0 / 60.0).expect("tick after resize"));
    assert_eq!(
        (
            (ed.width, ed.height),
            (ed.pixmap.width(), ed.pixmap.height())
        ),
        ((min_w, min_h), (min_w, min_h))
    );
    assert_eq!(
        ed.window().headless_pixels().expect("pixels").len(),
        (min_w * min_h * 4) as usize
    );
    ed.close();
}

#[test]
fn escape_and_release_focus_to_parent_hand_back_keyboard_focus() {
    let mut ed = open_ed(320, 120, 1.0, TextEditView::default());
    ed.handle_event(NativeEvent::FocusChanged(true))
        .expect("focus");
    assert!(ed.keyboard_focused);
    key_down(&mut ed, NativeKey::Escape, "", NativeMods::default());
    assert!(
        !ed.keyboard_focused,
        "Esc must hand keyboard focus back to parent"
    );
    ed.handle_event(NativeEvent::FocusChanged(true))
        .expect("focus 2");
    assert!(ed.keyboard_focused);
    ed.release_focus_to_parent();
    assert!(!ed.keyboard_focused);
    ed.close();
}

#[test]
fn focus_release_defers_during_drag_and_ignores_self_blur() {
    let mut ed = open_ed(320, 120, 1.0, TextEditView::default());
    let (r, m) = (
        ed.driver().ui().rect("preset_name").expect("rect"),
        NativeMods::default(),
    );
    assert!(click(&mut ed, r.x + 8.0, r.y + 8.0) && ed.keyboard_focused);
    ed.handle_event(NativeEvent::PointerDown(
        NativeButton::Primary,
        300.0,
        100.0,
        m,
    ))
    .expect("outside down");
    let _ = ed.tick(1.0 / 60.0).expect("drag tick");
    assert!(
        ed.keyboard_focused && !ed.input.buttons.is_empty(),
        "must defer focus release while pointer button is down"
    );
    ed.handle_event(NativeEvent::PointerUp(
        NativeButton::Primary,
        300.0,
        100.0,
        m,
    ))
    .expect("outside up");
    let _ = ed.tick(1.0 / 60.0).expect("release tick");
    assert!(!ed.keyboard_focused && ed.self_releasing_focus);
    ed.handle_event(NativeEvent::PointerDown(
        NativeButton::Primary,
        300.0,
        100.0,
        m,
    ))
    .expect("redown");
    ed.handle_event(NativeEvent::FocusChanged(false))
        .expect("self blur");
    assert!(
        !ed.input.buttons.is_empty(),
        "self-triggered FocusChanged(false) must not clear buttons"
    );
    ed.handle_event(NativeEvent::FocusChanged(false))
        .expect("ext blur");
    assert!(
        !ed.keyboard_focused && !ed.input.buttons.is_empty(),
        "external FocusChanged(false) mid-press drops keyboard focus but keeps the press"
    );
    ed.handle_event(NativeEvent::PointerUp(
        NativeButton::Primary,
        300.0,
        100.0,
        m,
    ))
    .expect("up");
    ed.handle_event(NativeEvent::FocusChanged(false))
        .expect("idle blur");
    assert!(
        ed.input.buttons.is_empty(),
        "external FocusChanged(false) with no button held clears input"
    );
    ed.close();
}

/// Diego (Zorin/X11, VST3): the WM takes focus back between press and release; clicks must land.
#[test]
fn a_window_manager_taking_focus_back_mid_press_does_not_cancel_the_click() {
    let mut ed = open_ed(440, 156, 1.0, HiDpiRightButtonView::default());
    let r = ed.driver().ui().rect("right_btn").expect("rect");
    let (x, y, m) = (r.x + r.w / 2.0, r.y + r.h / 2.0, NativeMods::default());
    for n in 1..=2 {
        ed.handle_event(NativeEvent::PointerDown(NativeButton::Primary, x, y, m))
            .expect("down");
        ed.handle_event(NativeEvent::FocusChanged(true))
            .expect("focus in");
        let _ = ed.tick(1.0 / 60.0).expect("down tick");
        ed.handle_event(NativeEvent::FocusChanged(false))
            .expect("wm takes focus back");
        ed.handle_event(NativeEvent::PointerUp(NativeButton::Primary, x, y, m))
            .expect("up");
        let _ = ed.tick(1.0 / 60.0).expect("up tick");
        assert_eq!(ed.driver().view().clicks, n, "click {n} must land");
    }
    ed.close();
}

#[test]
fn resize_and_scale_changed_update_min_size_clamp_scale_and_keep_window_pixmap_in_sync() {
    let mut ed = open_ed(320, 160, 1.0, MinSizedView);
    let (min_w, min_h) = ed.min_size_u32();
    ed.resize(60, 20, 2.0);
    assert_eq!(
        ed.window().min_size(),
        Some((physical_dim(min_w, 2.0), physical_dim(min_h, 2.0)))
    );
    assert_eq!(
        (
            ed.window().size(),
            (ed.pixmap.width(), ed.pixmap.height()),
            (ed.width, ed.height)
        ),
        ((120, 40), (120, 40), (60, 20))
    );
    for (req, expected) in [(20.0, 8.0), (0.05, 0.25)] {
        ed.handle_event(NativeEvent::ScaleChanged(req))
            .expect("scale");
        assert!(
            (ed.scale - expected).abs() < f64::EPSILON
                && ed.window().min_size()
                    == Some((physical_dim(min_w, expected), physical_dim(min_h, expected)))
                && ed.window().size() == (ed.pixmap.width(), ed.pixmap.height())
        );
    }
    ed.close();
}

#[test]
fn bounded_min_size_is_zoom_aware_and_host_scale_override_blocks_os_dpi_clobber() {
    let mut ed = open_ed(400, 300, 1.0, MinSizedView);
    ed.set_user_scale_override(Some(1.5));
    assert!(ed.tick(1.0 / 60.0).expect("tick with 1.5x user scale"));
    // MinSizedView has 200x120 layout floor -> at 1.5x zoom, bounded_min_size is 300x180.
    let (bmw, bmh) = ed.bounded_min_size();
    assert!(
        bmw >= 300 && bmh >= 180,
        "expected >= (300, 180), got ({bmw}, {bmh})"
    );

    // Explicit host_scale_override = Some(1.0) must not be clobbered by OS ScaleChanged(2.0).
    ed.set_host_scale_override(Some(1.0));
    assert_eq!(ed.host_scale_override(), Some(1.0));
    ed.handle_event(NativeEvent::ScaleChanged(2.0))
        .expect("os dpi change");
    assert!((ed.scale() - 1.0).abs() < f64::EPSILON);
    assert!((ed.viewport().os_dpi - 2.0).abs() < f64::EPSILON);
    assert_eq!(ed.viewport().host_override, Some(1.0));
    ed.close();
}

#[test]
fn union_compute_target_damage_always_includes_image_even_with_partial_playhead_tiles() {
    // Non-empty partial damage (playhead inside spectrogram + disjoint scrollbar below).
    let playhead = [240, 0, 16, 160];
    let scrollbar = [0, 180, 320, 12];
    let spec_rect = [0, 0, 320, 160];
    let base = FrameDamage::from_tiles(&[playhead, scrollbar]).expect("base tiles");
    let combined =
        union_compute_target_damage(&base, [42u64], |id| (id == 42).then_some(spec_rect));
    let FrameDamage::Tiles { rects, len } = combined else {
        panic!("expected FrameDamage::Tiles, got {combined:?}");
    };
    assert_eq!(
        len, 2,
        "playhead tile must merge into spec_rect while keeping disjoint scrollbar"
    );
    assert!(rects[..len].contains(&spec_rect));
    assert!(rects[..len].contains(&scrollbar));

    // Unknown compute target escalates safely to FrameDamage::Full.
    assert_eq!(
        union_compute_target_damage(&base, [99u64], |_| None),
        FrameDamage::Full
    );

    // Overflowing MAX_TILES with disjoint tiles escalates cleanly to FrameDamage::Full.
    let full_tiles: Vec<[u32; 4]> = (0..FrameDamage::MAX_TILES as u32)
        .map(|i| [i * 20, 200, 10, 10])
        .collect();
    let maxed = FrameDamage::from_tiles(&full_tiles).expect("maxed tiles");
    assert_eq!(
        union_compute_target_damage(&maxed, [42u64], |_| Some(spec_rect)),
        FrameDamage::Full
    );
}

#[test]
fn cpu_fallback_breaks_encode_storm_and_resumes_gpu_when_cause_clears() {
    struct FallbackStormView {
        bridge: Bridge,
        unfit: morf::Image,
    }
    impl View for FallbackStormView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            let tick = self.bridge.get_param(0);
            let bad = self.bridge.get_param(1) > 0.5;
            let meter = block(16.0 + tick * 40.0, 12.0).fill(Color::oklch(0.65, 0.14, 150.0));
            if bad {
                // An oversized nine-slice image cannot tile and triggers Fallback::Images in 1 pass.
                let img = morf::prelude::image(self.unfit.clone())
                    .nine_slice([4.0; 4])
                    .size(80.0, 24.0);
                col([meter, img]).pad(4.0)
            } else {
                col([
                    meter,
                    block(80.0, 24.0).fill(Color::oklch(0.35, 0.04, 240.0)),
                ])
                .pad(4.0)
            }
        }
        fn changed(&mut self) -> bool {
            self.bridge.take_dirty()
        }
    }
    let bridge = Bridge::new(2, 0);
    bridge.set_param(1, 1.0);
    let side = crate::images::IMAGE_TEXTURE_SIDE + 32;
    let unfit = morf::Image::from_rgba(side, 16, vec![200u8; (side as usize) * 16 * 4])
        .expect("unfit image");
    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        200,
        96,
        1.0,
        "FallbackBreaker",
        FallbackStormView {
            bridge: bridge.clone(),
            unfit,
        },
    )
    .expect("open");
    ed.allow_cpu_fallback = true;
    ed.set_present_config(Some(PresentConfig::default()));

    // Frame 0 hits Fallback::Images once and enters CpuFallback.
    assert!(ed.tick(1.0 / 60.0).expect("frame 0"));
    assert_eq!(ed.gpu_encoder().encode_passes(), 1);
    assert_eq!(ed.fallback_counts().encode[Fallback::Images.index()], 1);

    // Next 10 animated frames mutate the meter while the unfit image stays in the scene:
    // GpuState must skip GPU encode completely (0 retries, 0 fallback count bumps).
    for k in 1..=10 {
        bridge.set_param(0, k as f32 / 10.0);
        assert!(ed.tick(1.0 / 60.0).expect("animated fallback tick"));
    }
    assert_eq!(
        ed.gpu_encoder().encode_passes(),
        1,
        "animated frames during persistent fallback must not re-run GPU encode"
    );
    assert_eq!(
        ed.fallback_counts().encode[Fallback::Images.index()],
        1,
        "fallback count must not storm across animated frames"
    );

    // Removing the offending image changes the fallback fingerprint -> GPU encode resumes immediately on the next tick.
    bridge.set_param(1, 0.0);
    assert!(ed.tick(1.0 / 60.0).expect("recovery tick"));
    assert_eq!(
        ed.gpu_encoder().encode_passes(),
        2,
        "clearing the fallback cause must immediately resume GPU encoding"
    );
    assert!(
        ed.gpu_encoder().is_complete(),
        "recovered frame must encode completely for GPU"
    );
    ed.close();
}

#[test]
fn gpu_fallback_never_latches_blank_and_recovers_with_bounded_backoff() {
    let _diag_lock = lock_unpoison(&DIAG_SESSION_TEST_LOCK);
    struct SimpleView {
        bridge: Bridge,
    }
    impl View for SimpleView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            let v = self.bridge.get_param(0);
            block(40.0 + v * 40.0, 24.0).fill(Color::oklch(0.62, 0.12, 200.0))
        }
        fn changed(&mut self) -> bool {
            self.bridge.take_dirty()
        }
    }
    let bridge = Bridge::new(1, 0);
    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        160,
        80,
        1.0,
        "BlankTrapRegression",
        SimpleView {
            bridge: bridge.clone(),
        },
    )
    .expect("open");
    ed.allow_cpu_fallback = true;
    ed.presentation.surface = GpuSurfaceState::Attached;
    assert!(
        !ed.has_live_wayland_gpu_surface(),
        "headless / Windows / macOS / X11 surfaces must never trigger the Wayland wl_shm guard"
    );
    ed.enter_cpu_fallback(FallbackCause::SubmitFailed, 0, "simulated submit failure");
    assert!(
        matches!(ed.presentation.gpu_state, GpuState::CpuFallback { .. }),
        "entering CpuFallback must keep CpuFallback retry backoff active"
    );

    // Verify bounded exponential backoff schedule: 30 -> 60 -> 120 -> 240 -> 240.
    // With `retry_in = N`, `should_try_gpu()` skips `N` frames (`retry_in: N -> 0`) and retries on frame `N + 1`.
    for expected_interval in [30u32, 60, 120, 240, 240] {
        for _ in 0..expected_interval {
            assert!(
                !ed.should_try_gpu(),
                "must not retry before backoff interval {expected_interval}"
            );
        }
        assert!(
            ed.should_try_gpu(),
            "must retry after backoff interval {expected_interval}"
        );
        // Simulate retry still failing -> doubles interval up to cap 240.
        ed.enter_cpu_fallback(FallbackCause::SubmitFailed, 0, "still failing");
    }

    // Fatal detach clears gpu_surface_attached and allows clean CPU presentation.
    ed.detach_gpu_surface("simulated fatal device loss");
    assert!(
        !ed.gpu_surface_attached(),
        "fatal detach must clear gpu_surface_attached"
    );
    bridge.set_param(0, 0.5);
    assert!(ed.tick(1.0 / 60.0).expect("cpu fallback tick after detach"));
    assert!(
        ed.pixmap().data().iter().any(|&b| b != 0),
        "CPU fallback frame must present non-blank pixels after GPU surface detach"
    );
    ed.close();
}

#[test]
fn force_cpu_skips_hardware_probe_and_renders_via_cpu() {
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
    let mut sentinel = CrashSentinel::new(MemSentinelStore::new());
    let probe_calls = AtomicUsize::new(0);
    let (gpu, forced_cpu, status) = init_gpu_with_sentinel(&mut sentinel, true, || {
        probe_calls.fetch_add(1, AtomicOrdering::SeqCst);
        GpuPresenter::probe()
    });
    assert_eq!(
        probe_calls.load(AtomicOrdering::SeqCst),
        0,
        "MORF_FORCE_CPU=1 must skip hardware GPU probe"
    );
    assert!(forced_cpu, "force_cpu must report forced_cpu=true");
    assert_eq!(status, GpuInitStatus::UserForcedCpu);
    assert_eq!(gpu.capabilities().backend, GpuActiveBackend::ParallelCpu);

    // Verify env parser accepts truthy values and rejects falsy/empty values.
    use std::ffi::OsStr;
    assert!(diagnostics::parse_truthy_env(Some(OsStr::new("1"))));
    assert!(diagnostics::parse_truthy_env(Some(OsStr::new("true"))));
    assert!(diagnostics::parse_truthy_env(Some(OsStr::new("YES"))));
    assert!(!diagnostics::parse_truthy_env(Some(OsStr::new("0"))));
    assert!(!diagnostics::parse_truthy_env(Some(OsStr::new("false"))));
    assert!(!diagnostics::parse_truthy_env(None));
}

#[test]
fn crash_sentinel_trips_on_probe_panic_and_persists_across_restarts() {
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
    let dir = std::env::temp_dir().join(format!("morf-sentinel-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);

    // First startup: hardware probe panics -> CrashSentinel catches it, leaves tripped marker
    // on disk, and falls back cleanly to ParallelCpu.
    let mut first_sentinel = CrashSentinel::new(FileSentinelStore::new(&dir));
    let (gpu1, forced1, status1) = init_gpu_with_sentinel(&mut first_sentinel, false, || {
        panic!("simulated driver crash during GPU probe");
    });
    assert!(forced1, "panicked probe must fall back to forced CPU mode");
    assert_eq!(status1, GpuInitStatus::InitFailed);
    assert_eq!(gpu1.capabilities().backend, GpuActiveBackend::ParallelCpu);

    // Second startup in the same sentinel directory: tripped marker must short-circuit BEFORE
    // calling the hardware probe closure at all!
    let mut second_sentinel = CrashSentinel::new(FileSentinelStore::new(&dir));
    let second_probe_calls = AtomicUsize::new(0);
    let (gpu2, forced2, status2) = init_gpu_with_sentinel(&mut second_sentinel, false, || {
        second_probe_calls.fetch_add(1, AtomicOrdering::SeqCst);
        GpuPresenter::probe()
    });
    assert_eq!(
        second_probe_calls.load(AtomicOrdering::SeqCst),
        0,
        "tripped CrashSentinel must skip probe on restart"
    );
    assert!(forced2);
    assert_eq!(status2, GpuInitStatus::InitFailed);
    assert_eq!(gpu2.capabilities().backend, GpuActiveBackend::ParallelCpu);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn register_atlas_propagates_invalid_dimensions_error() {
    struct EmptyView;
    impl View for EmptyView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(32.0, 32.0)
        }
    }
    let mut ed = MorfEditor::open(ParentWindow::Headless, 128, 64, 1.0, "AtlasErr", EmptyView)
        .expect("open");
    let bad_desc = AtlasTextureDesc::storage_rgba8(AtlasTextureId(99), 0, 0);
    let err = ed
        .register_atlas(bad_desc)
        .expect_err("zero-dimension atlas must fail explicitly");
    assert_eq!(
        err,
        FfiError::InvalidDimensions {
            width: 0,
            height: 0
        }
    );
    ed.close();
}

#[test]
fn present_expose_during_cpu_fallback_guards_wayland_only_and_presents_elsewhere() {
    // Guard matrix: strictly live Wayland + hardware backend.
    let wl = Some(RawSurfaceHandle::Wayland {
        display: 1,
        surface: 2,
    });
    let x11 = Some(RawSurfaceHandle::Xlib {
        display: 1,
        window: 2,
    });
    let win32 = Some(RawSurfaceHandle::Win32 {
        hinstance: 1,
        hwnd: 2,
    });
    let metal = Some(RawSurfaceHandle::Metal { ns_view: 1 });
    assert!(should_skip_cpu_present_for_wayland(
        true,
        GpuActiveBackend::Vulkan,
        wl
    ));
    assert!(!should_skip_cpu_present_for_wayland(
        false,
        GpuActiveBackend::Vulkan,
        wl
    ));
    assert!(!should_skip_cpu_present_for_wayland(
        true,
        GpuActiveBackend::ParallelCpu,
        wl
    ));
    assert!(!should_skip_cpu_present_for_wayland(
        true,
        GpuActiveBackend::Vulkan,
        x11
    ));
    assert!(!should_skip_cpu_present_for_wayland(
        true,
        GpuActiveBackend::D3d11,
        win32
    ));
    assert!(!should_skip_cpu_present_for_wayland(
        true,
        GpuActiveBackend::Metal,
        metal
    ));
    assert!(!should_skip_cpu_present_for_wayland(
        true,
        GpuActiveBackend::Vulkan,
        None
    ));

    // On a non-Wayland surface in CpuFallback, Expose must NOT latch gpu_force_full and MUST
    // present non-blank CPU pixels.
    struct SolidView;
    impl View for SolidView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(80.0, 40.0).fill(Color::oklch(0.65, 0.14, 210.0))
        }
    }
    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        120,
        60,
        1.0,
        "ExposeFallback",
        SolidView,
    )
    .expect("open");
    ed.allow_cpu_fallback = true;
    ed.set_present_config(Some(PresentConfig::default()));
    // Initial GPU-backed tick runs `prepare_scaled` (marking CPU pixels stale while leaving pixmap 1x1).
    assert!(ed.tick(1.0 / 60.0).expect("initial tick"));
    ed.enter_cpu_fallback(FallbackCause::SubmitFailed, 0, "transient submit error");
    assert!(matches!(
        ed.presentation.gpu_state,
        GpuState::CpuFallback { .. }
    ));
    ed.present_expose()
        .expect("present_expose during CpuFallback must succeed");
    assert!(
        matches!(ed.presentation.gpu_state, GpuState::CpuFallback { .. }),
        "present_expose during CpuFallback must not clobber CpuFallback state"
    );
    assert_eq!(
        ed.window().headless_pixels(),
        Some(ed.pixmap.data()),
        "present_expose during CpuFallback on non-Wayland must blit the CPU pixmap"
    );
    assert!(
        ed.pixmap().data().iter().any(|&b| b != 0),
        "present_expose during CpuFallback on non-Wayland must render non-blank CPU pixels"
    );
    ed.close();
}

#[test]
fn present_retry_distinguishes_busy_queue_from_occluded_backoff() {
    use morf_hal_native::PresentOutcome;
    assert_eq!(
        classify_present_retry(false, PresentOutcome::Hidden),
        PresentRetryKind::None
    );
    assert_eq!(
        classify_present_retry(true, PresentOutcome::Shown),
        PresentRetryKind::None
    );
    assert_eq!(
        classify_present_retry(true, PresentOutcome::Busy),
        PresentRetryKind::BusyNextRefresh
    );
    assert_eq!(
        classify_present_retry(true, PresentOutcome::Hidden),
        PresentRetryKind::UnseenBackoff
    );
    assert_eq!(
        classify_present_retry(true, PresentOutcome::Retry),
        PresentRetryKind::BusyNextRefresh
    );

    struct CounterView {
        value: u32,
    }
    impl View for CounterView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(80.0 + (self.value % 4) as f32, 40.0).fill(Color::oklch(0.65, 0.14, 210.0))
        }
    }

    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        120,
        60,
        1.0,
        "RetryPolicy",
        CounterView { value: 0 },
    )
    .expect("open");
    ed.allow_cpu_fallback = true;
    ed.set_present_config(Some(PresentConfig::default()));
    assert!(ed.tick(1.0 / 60.0).expect("initial tick"));

    // 1. Busy queue (`WAS_STILL_DRAWING`): static settled frame repaints on the very next
    //    refresh interval without pausing for 100ms `UNSEEN_RETRY`.
    ed.presentation.retry = PresentRetry::BusyImmediate { streak: 1 };
    ed.presentation.mark_needs_full();
    assert!(ed.redraw_owed());
    assert!(ed.wants_frame());
    assert!(
        ed.tick(1.0 / 60.0).expect("busy static retry tick"),
        "busy_retry must repaint a settled static frame on the next refresh interval"
    );
    assert!(!matches!(
        ed.presentation.retry,
        PresentRetry::BusyImmediate { .. }
    ));
    assert!(!matches!(
        ed.presentation.retry,
        PresentRetry::UnseenBackoff { .. }
    ));

    // 2. Busy queue during active animation: dirty tick renders immediately on the next
    //    refresh interval (never blocked for 100ms).
    ed.presentation.retry = PresentRetry::BusyImmediate { streak: 1 };
    ed.presentation.mark_needs_full();
    ed.driver.view_mut().value += 1;
    ed.driver.mark_dirty();
    assert!(
        ed.tick(1.0 / 60.0).expect("busy animated retry tick"),
        "busy_retry must not stall animated frames behind 100ms UNSEEN_RETRY"
    );
    assert!(!matches!(
        ed.presentation.retry,
        PresentRetry::BusyImmediate { .. }
    ));

    // 3. Genuine occlusion/minimization (`UnseenBackoff`): dirty ticks before 100ms deadline
    //    skip presentation and latch `NeedsFull`.
    ed.presentation.retry = PresentRetry::UnseenBackoff {
        until: Instant::now() + UNSEEN_RETRY,
    };
    ed.presentation.gpu_state = GpuState::Active;
    ed.driver.view_mut().value += 1;
    ed.driver.mark_dirty();
    assert!(ed.redraw_owed());
    assert!(
        !ed.tick(1.0 / 60.0).expect("occluded backoff tick"),
        "unseen_retry must skip presentation while occluded within 100ms backoff window"
    );
    assert!(
        ed.presentation.needs_full_gpu_frame(),
        "unseen_retry skip must latch NeedsFull for recovery"
    );

    // 4. Exponential backoff on consecutive busy frames:
    //    streak 0 -> immediate next refresh (`None`), 1 -> 2x, 2 -> 4x, 3+ -> capped at 100ms,
    //    and shown frame resets streak back to 0.
    let hz60 = 1.0 / 60.0;
    assert_eq!(busy_retry_delay(0, hz60), None);
    let d1 = busy_retry_delay(1, hz60).expect("streak 1 delay");
    let d2 = busy_retry_delay(2, hz60).expect("streak 2 delay");
    let d3 = busy_retry_delay(3, hz60).expect("streak 3 delay");
    let d9 = busy_retry_delay(9, hz60).expect("capped delay");
    assert!((d1.as_secs_f64() - 2.0 * hz60).abs() < 1e-6);
    assert!((d2.as_secs_f64() - 4.0 * hz60).abs() < 1e-6);
    assert_eq!(d3, UNSEEN_RETRY);
    assert_eq!(d9, UNSEEN_RETRY);

    ed.presentation.retry = PresentRetry::None;
    // First busy frame: immediate next refresh, streak advances to 1.
    ed.apply_gpu_present_retry(true, PresentOutcome::Busy);
    assert_eq!(
        ed.presentation.retry,
        PresentRetry::BusyImmediate { streak: 1 }
    );
    // Second consecutive busy frame: switches to exponential BusyBackoff, streak -> 2.
    ed.apply_gpu_present_retry(true, PresentOutcome::Busy);
    assert!(matches!(
        ed.presentation.retry,
        PresentRetry::BusyBackoff { streak: 2, .. }
    ));
    // Transient swapchain retry uses BusyNextRefresh.
    ed.presentation.retry = PresentRetry::None;
    ed.presentation.gpu_state = GpuState::Active;
    ed.apply_gpu_present_retry(true, PresentOutcome::Retry);
    assert_eq!(
        ed.presentation.retry,
        PresentRetry::BusyImmediate { streak: 1 }
    );
    assert!(ed.presentation.needs_full_gpu_frame());
    ed.apply_gpu_present_retry(true, PresentOutcome::Retry);
    assert!(matches!(
        ed.presentation.retry,
        PresentRetry::BusyBackoff { streak: 2, .. }
    ));
    // Hidden/occluded frame switches to 100 ms UnseenBackoff, forces full redraw, and clears busy state.
    ed.presentation.gpu_state = GpuState::Active;
    ed.apply_gpu_present_retry(true, PresentOutcome::Hidden);
    assert!(matches!(
        ed.presentation.retry,
        PresentRetry::UnseenBackoff { .. }
    ));
    assert!(ed.presentation.needs_full_gpu_frame());
    assert_eq!(ed.presentation.retry.busy_streak(), 0);
    // Shown frame resets streak and clears all retry state.
    ed.apply_gpu_present_retry(true, PresentOutcome::Shown);
    assert_eq!(ed.presentation.retry, PresentRetry::None);
    ed.close();
}

#[test]
fn apply_resize_clears_busy_backoff_while_preserving_hidden_window_backoff() {
    use morf::dsl::Len;
    use morf_hal_native::PresentOutcome;

    struct SimpleView;
    impl View for SimpleView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(Len::Fill, Len::Fill)
        }
    }

    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        160,
        100,
        1.0,
        "R5BusyBackoff",
        SimpleView,
    )
    .expect("open");
    ed.allow_cpu_fallback = true;
    ed.set_present_config(Some(PresentConfig::default()));
    assert!(ed.tick(1.0 / 60.0).expect("initial tick"));

    // Two consecutive `Retry` outcomes arm exponential busy backoff (2x refresh -> up to 100ms).
    ed.apply_gpu_present_retry(true, PresentOutcome::Retry);
    ed.apply_gpu_present_retry(true, PresentOutcome::Retry);
    assert_eq!(ed.presentation.retry.busy_streak(), 2);
    assert!(ed.redraw_owed(), "busy backoff must owe a redraw");

    ed.apply_resize(240, 140, 240, 140, 1.0);
    assert_eq!(
        ed.presentation.retry.busy_streak(),
        0,
        "R5: physical resize must reset busy_streak"
    );
    assert!(
        ed.tick(1.0 / 60.0).expect("resize tick after busy backoff"),
        "R5: resize must present immediately instead of stalling behind busy Retry backoff"
    );

    ed.apply_gpu_present_retry(true, PresentOutcome::Hidden);
    assert!(matches!(
        ed.presentation.retry,
        PresentRetry::UnseenBackoff { .. }
    ));
    ed.apply_resize(260, 150, 260, 150, 1.0);
    assert!(
        matches!(ed.presentation.retry, PresentRetry::UnseenBackoff { .. }),
        "R5: apply_resize must preserve hidden-window unseen_retry backoff"
    );
    assert!(
        !ed.tick(1.0 / 60.0).expect("hidden resize tick"),
        "R5: hidden window must remain backed off during unseen_retry window"
    );
    ed.close();
}

#[test]
fn platform_gpu_fallback_and_reattach_contracts() {
    let _diag_lock = lock_unpoison(&DIAG_SESSION_TEST_LOCK);
    use moose_core::diagnostics::{SessionGuard, SessionInfo};
    use morf_hal_native::resilience::{GpuErrorClass, GpuRecoveryAction};
    use std::sync::atomic::{AtomicU64, Ordering};

    struct SimpleView;
    impl View for SimpleView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(100.0, 100.0)
        }
    }

    static NONCE: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "moose-morf-gpu-fallback-contracts-{}-{}",
        std::process::id(),
        NONCE.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp diag dir");
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());
    let diag_guard = SessionGuard::begin_in(
        &dir,
        SessionInfo {
            plugin_id: "com.matari.test.gpu_fallback_contracts".to_owned(),
            plugin_name: "GpuFallbackContracts".to_owned(),
            plugin_version: "0.1.0".to_owned(),
            git_sha: "0000000".to_owned(),
            format: moose_core::HostFormat::Standalone,
            host_name: "TestHost".to_owned(),
        },
    );
    let diag_handle = diag_guard.handle();

    // DXGI_ERROR_NOT_CURRENTLY_AVAILABLE (0x887A0022) must be recognized as a
    // transient/deferrable attach error that retries cleanly within MAX_GPU_REATTACH_ATTEMPTS
    // without recording ANY `gpu_failure:*` breadcrumb until retries exhaust.
    let dxgi_not_avail = FfiError::D3d11 {
        call: "IDXGIFactory::CreateSwapChain(BitBlt)",
        hresult: 0x887A_0022u32 as i32,
    };
    assert_eq!(dxgi_not_avail.classify(), GpuErrorClass::SwapchainOutOfDate);
    assert!(is_transient_initial_surface_attach_error(&dxgi_not_avail));
    assert!(is_deferrable_surface_attach_error(&dxgi_not_avail));

    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        120,
        80,
        1.0,
        "GpuFallbackContracts",
        SimpleView,
    )
    .expect("open");
    ed.bind_diagnostics_session(diag_handle.clone());
    ed.test_surface_handle = Some(RawSurfaceHandle::Win32 {
        hinstance: 1,
        hwnd: 2,
    });
    ed.allow_cpu_fallback = true;
    ed.presentation.surface = GpuSurfaceState::NeedsReattach { attempts: 0 };

    for attempt in 1..MAX_GPU_REATTACH_ATTEMPTS {
        ed.handle_reattach_surface_error(&dxgi_not_avail);
        assert_eq!(ed.presentation.surface.failed_attempts(), attempt);
        assert!(
            ed.presentation.surface.needs_reattach(),
            "transient 0x887A0022 attempt {attempt} must stay queued for retry"
        );
        assert_eq!(
            ed.fallbacks.surface_attach_failed, 0,
            "transient 0x887A0022 attempt {attempt} must defer without recording attach failure"
        );
        let snap = diag_handle.snapshot();
        assert!(
            snap.breadcrumbs
                .iter()
                .all(|b| !b.milestone.starts_with("gpu_failure:")),
            "deferred 0x887A0022 attempt {attempt} must NOT record any gpu_failure breadcrumb; got {:?}",
            snap.breadcrumbs
        );
    }
    // Final attempt exhausts the bounded budget and records gpu_failure:gpu.surface_attach_failed.
    ed.handle_reattach_surface_error(&dxgi_not_avail);
    assert_eq!(
        ed.presentation.surface.failed_attempts(),
        MAX_GPU_REATTACH_ATTEMPTS
    );
    assert!(!ed.presentation.surface.needs_reattach());
    assert_eq!(ed.fallbacks.surface_attach_failed, 1);
    let snap_after = diag_handle.snapshot();
    assert!(
        snap_after
            .breadcrumbs
            .iter()
            .any(|b| b.milestone == "gpu_failure:gpu.surface_attach_failed"),
        "exhausted 0x887A0022 retries must record gpu_failure:gpu.surface_attach_failed; got {:?}",
        snap_after.breadcrumbs
    );

    // Wayland set_visible(true) must NOT arm gpu_surface_needs_reattach on ParallelCpu,
    // while real hardware backends (Vulkan) still re-attach on remap.
    assert!(!should_reattach_wayland_on_show(
        GpuState::NeedsFull,
        false,
        GpuActiveBackend::ParallelCpu
    ));
    assert!(should_reattach_wayland_on_show(
        GpuState::NeedsFull,
        false,
        GpuActiveBackend::Vulkan
    ));
    assert!(!should_reattach_wayland_on_show(
        GpuState::ForcedCpu,
        false,
        GpuActiveBackend::Vulkan
    ));
    assert!(!should_reattach_wayland_on_show(
        GpuState::NeedsFull,
        true,
        GpuActiveBackend::Vulkan
    ));

    // Permanent Metal pipeline creation failure must retire immediately to CPU
    // fallback instead of looping RetryAfterBackoff.
    let metal_pso_err = GpuSubmitError::Ffi(FfiError::PipelineCreationFailed {
        backend: "Metal",
        domain: "MTLLibraryErrorDomain",
        code: 3,
    });
    assert_eq!(metal_pso_err.classify(), GpuErrorClass::Permanent);
    let action = ed.handle_gpu_submit_error(&metal_pso_err, Instant::now());
    assert_eq!(
        action,
        GpuRecoveryAction::RetireToCpuFallback,
        "permanent Metal PSO creation failure must immediately retire to CPU"
    );
    assert!(
        !ed.presentation.surface.needs_reattach(),
        "retired GPU must not keep requesting re-attach"
    );

    // Linux VM/headless vkCreateInstance -9 (INCOMPATIBLE_DRIVER) and -7
    // (EXTENSION_NOT_PRESENT) must classify as benign software_render, while real device
    // errors still report gpu.probe_failed.
    assert!(is_benign_probe_error(None));
    assert!(is_benign_probe_error(Some(&FfiError::NoHardwareAdapter(
        morf_hal_native::FallbackReason::NoAdaptersFound
    ))));
    assert!(is_benign_probe_error(Some(&FfiError::Vulkan {
        call: "vkCreateInstance",
        result: -9,
    })));
    assert!(is_benign_probe_error(Some(&FfiError::Vulkan {
        call: "vkCreateInstance",
        result: -7,
    })));
    assert!(!is_benign_probe_error(Some(&FfiError::Vulkan {
        call: "vkCreateDevice",
        result: -4,
    })));
    assert!(!is_benign_probe_error(Some(&FfiError::Vulkan {
        call: "vkCreateInstance",
        result: -1,
    })));
    ed.close();
}

#[test]
fn from_window_preserves_logical_size_when_unscaled_hwnd_opens_on_hidpi_monitor() {
    struct EmptyView;
    impl View for EmptyView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(800.0, 500.0)
        }
    }
    // Pre-DPI 1.0x open on a 2.0x Retina / Win32 GetDpiForWindow monitor:
    // `window.size()` starts at (800, 500) while `window.scale_factor()` reports 2.0.
    // Must adopt 2.0x (never clobbering `window.scale_factor()` to 1.0), preserve logical
    // (800, 500) (avoiding 0.5x double-division to 400x250), and resize the native window
    // to (1600, 1000) physical pixels.
    let mut win_unscaled =
        NativeWindow::open(ParentWindow::Headless, 800, 500, "HidpiOpen").expect("open");
    win_unscaled.set_scale(2.0);
    let ed = MorfEditor::from_window(win_unscaled, 800, 500, 1.0, Backdrop::Opaque, EmptyView)
        .expect("from_window");
    assert_eq!(ed.logical_size(), (800, 500));
    assert_eq!((ed.phys_width, ed.phys_height), (1600, 1000));
    assert_eq!(ed.window().size(), (1600, 1000));
    assert!((ed.scale() - 2.0).abs() < 1e-6);
    assert!((ed.window().scale_factor() - 2.0).abs() < 1e-6);
    assert!((ed.viewport().os_dpi - 2.0).abs() < 1e-6);
    if !cfg!(target_os = "macos") {
        assert_eq!(ed.window_scale(), Some(2.0));
    }
    ed.close();

    // Pre-scaled 2.0x window scenario: window physical size is ALREADY 1600x1000 at 2.0x.
    // Caller passes scale=1.0; must adopt window's 2.0x scale and keep logical 800x500
    // without 2x inflation to 3200x2000.
    let mut win_retina =
        NativeWindow::open(ParentWindow::Headless, 1600, 1000, "Retina").expect("open");
    win_retina.set_scale(2.0);
    let ed_retina = MorfEditor::from_window(win_retina, 800, 500, 1.0, Backdrop::Opaque, EmptyView)
        .expect("from_window");
    assert_eq!(ed_retina.logical_size(), (800, 500));
    assert_eq!((ed_retina.phys_width, ed_retina.phys_height), (1600, 1000));
    assert_eq!(ed_retina.window().size(), (1600, 1000));
    assert!((ed_retina.scale() - 2.0).abs() < 1e-6);
    assert!((ed_retina.window().scale_factor() - 2.0).abs() < 1e-6);
    ed_retina.close();

    // Explicit host_scale_override = Some(1.0) on a 2.0x monitor must keep 1.0x physical (800, 500)
    // while preserving viewport.os_dpi == 2.0.
    let mut win_hosted =
        NativeWindow::open(ParentWindow::Headless, 800, 500, "Host1x").expect("open");
    win_hosted.set_scale(2.0);
    let ed_hosted = MorfEditor::from_window_with_compute_and_host_scale(
        win_hosted,
        800,
        500,
        1.0,
        Some(1.0),
        Backdrop::Opaque,
        GpuComputeHandle::new_unavailable(),
        |_| EmptyView,
    )
    .expect("from_window hosted");
    assert_eq!(ed_hosted.logical_size(), (800, 500));
    assert_eq!((ed_hosted.phys_width, ed_hosted.phys_height), (800, 500));
    assert!((ed_hosted.scale() - 1.0).abs() < 1e-6);
    assert_eq!(ed_hosted.host_scale_override(), Some(1.0));
    assert!((ed_hosted.viewport().os_dpi - 2.0).abs() < 1e-6);
    ed_hosted.close();
}

#[test]
fn unsolicited_scale_changed_invokes_host_callback_and_preserves_host_committed_resize() {
    struct EmptyView;
    impl View for EmptyView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(640.0, 360.0)
        }
    }
    let mut ed = open_ed(640, 360, 1.0, EmptyView);
    let recorded = Rc::new(RefCell::new(Vec::<(f64, (u32, u32))>::new()));
    let rec_cb = Rc::clone(&recorded);
    ed.on_unsolicited_scale_changed(move |ns, sz| {
        rec_cb.borrow_mut().push((ns, sz));
        true
    });

    // Unsolicited ScaleChanged(2.0) when host_scale_override is None notifies host callback.
    ed.handle_event(NativeEvent::ScaleChanged(2.0))
        .expect("scale 2.0");
    assert_eq!(recorded.borrow().as_slice(), &[(2.0, (640, 360))]);
    assert_eq!(ed.window().size(), (1280, 720));

    // Duplicate ScaleChanged(2.0) does not spam duplicate host callbacks.
    ed.handle_event(NativeEvent::ScaleChanged(2.0))
        .expect("dup scale 2.0");
    assert_eq!(recorded.borrow().len(), 1);

    // Host-committed resize preserves native window.resize(phys_w, phys_h).
    ed.resize(800, 450, 2.0);
    assert_eq!(ed.logical_size(), (800, 450));
    assert_eq!(ed.window().size(), (1600, 900));

    // When host_scale_override is Some(_), OS ScaleChanged updates os_dpi only and does NOT fire host callback.
    ed.set_host_scale_override(Some(1.5));
    ed.handle_event(NativeEvent::ScaleChanged(2.5))
        .expect("blocked scale 2.5");
    assert_eq!(recorded.borrow().len(), 1);
    assert!((ed.scale() - 1.5).abs() < 1e-6);
    assert!((ed.viewport().os_dpi - 2.5).abs() < 1e-6);
    assert_eq!(ed.window().size(), (1200, 675));
    ed.close();
}

struct SpaceShortcutView;
impl View for SpaceShortcutView {
    fn build(&mut self, _ui: &mut Ui) -> morf::El {
        block(200.0, 120.0)
    }
    fn claims_key(&self, key: &Key, _mods: Mods) -> bool {
        matches!(key, Key::Space | Key::Char('a' | 'z'))
    }
}

#[test]
fn ignored_focus_request_allows_blur_and_click_retry() {
    let mut ed = open_ed(200, 120, 1.0, SpaceShortcutView);
    ed.focus_requested = true;
    ed.sync_keyboard_focus(None);
    assert!(!ed.focus_requested);
    for pending in [false, true] {
        ed.focus_requested = pending;
        click(&mut ed, 50.0, 50.0);
        assert!(ed.keyboard_focused && !ed.focus_requested);
        ed.release_focus_to_parent();
    }
    ed.close();
}

#[cfg(target_os = "linux")]
#[test]
fn standalone_x11_reacquires_retained_focus_without_focus_event() {
    // anti-slop:allow-silent-return requires a live DISPLAY (run under xvfb-run)
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let mut ed = MorfEditor::open(
        ParentWindow::X11(0),
        200,
        120,
        1.0,
        "Focus",
        SpaceShortcutView,
    )
    .expect("open");
    ed.set_visible(true);
    ed.request_keyboard_focus();
    assert!(ed.keyboard_focused);
    ed.release_focus_to_parent();
    assert!(!ed.keyboard_focused);
    ed.request_keyboard_focus();
    assert!(ed.keyboard_focused && !ed.focus_requested);
    ed.close();
}

#[test]
fn modifier_key_passed_never_evicts_keyboard_focus() {
    let mut ed = open_ed(200, 120, 1.0, SpaceShortcutView);
    let _ = ed.tick(0.016);
    // Click to acquire focus on a view that claims shortcuts.
    let _ = ed.handle_event(NativeEvent::PointerDown(
        NativeButton::Primary,
        50.0,
        50.0,
        NativeMods::default(),
    ));
    let _ = ed.handle_event(NativeEvent::PointerUp(
        NativeButton::Primary,
        50.0,
        50.0,
        NativeMods::default(),
    ));
    assert!(
        ed.keyboard_focused,
        "clicking a shortcut-claiming view must hold keyboard focus"
    );

    // Pressing XKB modifier keysyms (Shift / Control / Alt / Super / AltGr / NumLock) must
    // NEVER call key_passed() or evict focus.
    for keysym in [0xFFE1u32, 0xFFE2, 0xFFE3, 0xFFE9, 0xFFEB, 0xFE03, 0xFF7F] {
        let mods = NativeMods {
            ctrl: true,
            ..NativeMods::default()
        };
        let _ = ed.handle_event(NativeEvent::KeyPassed {
            key: NativeKey::Unknown(keysym),
            mods,
            pressed: true,
            xkb: None,
        });
        assert!(
            ed.keyboard_focused,
            "modifier KeyPassed (0x{keysym:X}) must NOT evict keyboard focus"
        );
        assert!(
            ed.input.mods.ctrl,
            "modifier KeyPassed must still update live modifier state"
        );
    }

    // An actual unclaimed non-modifier key (e.g. Ctrl+S) still releases focus back to host.
    let _ = ed.handle_event(NativeEvent::KeyPassed {
        key: NativeKey::Char('s'),
        mods: NativeMods {
            ctrl: true,
            ..NativeMods::default()
        },
        pressed: true,
        xkb: None,
    });
    assert!(
        !ed.keyboard_focused,
        "genuine unclaimed non-modifier KeyPassed must release focus"
    );
    ed.close();
}

#[test]
fn modifiers_changed_updates_live_mods_without_evicting_keyboard_focus() {
    #[derive(Default)]
    struct ShortcutView;
    impl View for ShortcutView {
        fn claims_key(&self, key: &Key, mods: Mods) -> bool {
            *key == Key::Char('a') && mods.ctrl
        }
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(200.0, 100.0)
        }
    }

    let mut ed = open_ed(200, 100, 1.0, ShortcutView);
    let _ = ed.tick(1.0 / 60.0).expect("initial tick");
    ed.handle_event(NativeEvent::PointerDown(
        NativeButton::Primary,
        50.0,
        50.0,
        NativeMods::default(),
    ))
    .expect("click");
    ed.handle_event(NativeEvent::PointerUp(
        NativeButton::Primary,
        50.0,
        50.0,
        NativeMods::default(),
    ))
    .expect("release");
    assert!(ed.keyboard_focused);

    let ctrl_shift = NativeMods {
        ctrl: true,
        shift: true,
        ..NativeMods::default()
    };
    ed.handle_event(NativeEvent::ModifiersChanged(ctrl_shift))
        .expect("modifiers changed");
    let _ = ed.tick(1.0 / 60.0).expect("tick after modifiers changed");
    assert!(
        ed.keyboard_focused,
        "ModifiersChanged must never evict keyboard focus"
    );
    assert!(ed.input.mods.ctrl && ed.input.mods.shift);
    assert!(ed.driver().ui().mods().ctrl && ed.driver().ui().mods().shift);

    ed.handle_event(NativeEvent::ModifiersChanged(NativeMods::default()))
        .expect("modifiers cleared");
    let _ = ed.tick(1.0 / 60.0).expect("tick after modifiers cleared");
    assert!(ed.keyboard_focused);
    assert_eq!(ed.driver().ui().mods(), Mods::default());
    ed.close();
}

#[test]
fn sentinel_fingerprint_uses_v2_epoch_to_unpoison_legacy_markers() {
    let (backend, fp) = platform_driver_fingerprint();
    assert!(
        fp.driver_version.ends_with("-v2"),
        "fingerprint must carry v2 epoch: {}",
        fp.driver_version
    );
    let legacy = DriverFingerprint {
        backend: backend.to_owned(),
        vendor_id: 0,
        device_id: 0,
        driver_version: format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
    };
    assert_ne!(
        fp.key(),
        legacy.key(),
        "v2 fingerprint key must differ from legacy un-epoched key so old poisoned sentinels do not block GPU"
    );
}

#[test]
fn bounded_reattach_budget_clears_needs_reattach_only_after_max_attempts() {
    struct EmptyView;
    impl View for EmptyView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(120.0, 60.0)
        }
    }
    let mut ed = open_ed(120, 60, 1.0, EmptyView);
    assert_eq!(ed.presentation.surface.failed_attempts(), 0);
    // Simulate exhausted reattach attempts: try_reattach_gpu_surface must clear needs_reattach.
    ed.presentation.surface = GpuSurfaceState::NeedsReattach {
        attempts: MAX_GPU_REATTACH_ATTEMPTS,
    };
    ed.try_reattach_gpu_surface();
    assert!(!ed.presentation.surface.needs_reattach());
    ed.close();
}

#[test]
fn transient_initial_surface_attach_errors_arm_retry_and_linux_detail_logs_display_and_size() {
    let init_failed = FfiError::Vulkan {
        call: "vkCreateSwapchainKHR",
        result: -3,
    };
    let surface_lost = FfiError::Vulkan {
        call: "vkCreateSwapchainKHR",
        result: -1_000_000_000,
    };
    let device_lost = FfiError::Vulkan {
        call: "vkCreateSwapchainKHR",
        result: -4,
    };
    assert!(is_transient_initial_surface_attach_error(&init_failed));
    assert!(is_transient_initial_surface_attach_error(&surface_lost));
    assert!(!is_transient_initial_surface_attach_error(&device_lost));
    assert!(!is_transient_initial_surface_attach_error(
        &FfiError::Backend("no native presentation backend")
    ));

    let xwayland = format_surface_attach_failed_detail_linux(
        GpuActiveBackend::Vulkan,
        &init_failed,
        960,
        640,
        None,
        true,
    );
    assert!(xwayland.contains("wayland_display=1"), "{xwayland}");
    assert!(xwayland.contains("size=960x640"), "{xwayland}");
    assert!(xwayland.contains("vkCreateSwapchainKHR"), "{xwayland}");

    let native_xorg_retry = format_surface_attach_failed_detail_linux(
        GpuActiveBackend::Vulkan,
        &surface_lost,
        1280,
        720,
        Some(2),
        false,
    );
    assert!(
        native_xorg_retry.contains("wayland_display=0"),
        "{native_xorg_retry}"
    );
    assert!(
        native_xorg_retry.contains("size=1280x720"),
        "{native_xorg_retry}"
    );
    assert!(
        native_xorg_retry.contains("attempt 2/3"),
        "{native_xorg_retry}"
    );
}

#[test]
fn recoverable_gpu_errors_preserve_hardware_while_device_lost_retires_and_retry_respects_time_and_fingerprint()
 {
    struct EmptyView;
    impl View for EmptyView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(120.0, 60.0)
        }
    }
    let mut ed = open_ed(120, 60, 1.0, EmptyView);
    if ed.gpu_backend() == GpuActiveBackend::ParallelCpu {
        // Host has no hardware adapter; verify real probe behavior separately below.
        ed.close();
        return;
    }
    let t0 = Instant::now();
    let fp_orig = ed.gpu.driver_fingerprint();
    assert!(
        fp_orig.is_hardware_identified(),
        "live hardware GPU must populate non-zero DriverFingerprint: {fp_orig:?}"
    );

    // 1. SwapchainOutOfDate -> RebuildSwapchain, must NOT retire GPU.
    let out_of_date = GpuSubmitError::Ffi(FfiError::Vulkan {
        call: "vkAcquireNextImageKHR",
        result: -1_000_001_004,
    });
    assert_eq!(
        ed.handle_gpu_submit_error(&out_of_date, t0),
        GpuRecoveryAction::RebuildSwapchain
    );
    assert!(
        !ed.gpu_forced_cpu_mode(),
        "SwapchainOutOfDate must not retire GPU"
    );
    assert!(
        ed.presentation.needs_full_gpu_frame(),
        "fallback transition must force full target reconstruction"
    );

    // 2. SurfaceLost -> RecreateSurface, must NOT retire GPU.
    let surface_lost = GpuSubmitError::Ffi(FfiError::Vulkan {
        call: "vkAcquireNextImageKHR",
        result: -1_000_000_000,
    });
    assert_eq!(
        ed.handle_gpu_submit_error(&surface_lost, t0 + Duration::from_millis(600)),
        GpuRecoveryAction::RecreateSurface
    );
    assert!(!ed.gpu_forced_cpu_mode(), "SurfaceLost must not retire GPU");

    // 3. OutOfMemory (within budget) -> ShrinkCachesAndRetry; reaching max_attempts (3)
    // immediately returns RetireToCpuFallback + sets retired = true (no stuck-Wayland gap).
    let oom = GpuSubmitError::Ffi(FfiError::Vulkan {
        call: "vkAllocateMemory",
        result: -2,
    });
    assert_eq!(
        ed.handle_gpu_submit_error(&oom, t0 + Duration::from_millis(1200)),
        GpuRecoveryAction::RetireToCpuFallback,
        "3rd consecutive failure (max_attempts) must immediately retire GPU and detach surface"
    );
    assert!(ed.gpu.retry_gate().is_retired());
    assert!(ed.gpu_forced_cpu_mode());
    assert!(!ed.gpu_surface_attached());

    // Reset via successful frame, then verify OOM recovers within budget and wall-clock
    // backoff is enforced by production `should_try_gpu()`.
    ed.presentation.gpu_state = GpuState::NeedsFull;
    ed.gpu.record_submit_success();
    let t_fail = Instant::now();
    assert_eq!(
        ed.handle_gpu_submit_error(&oom, t_fail),
        GpuRecoveryAction::ShrinkCachesAndRetry
    );
    assert!(
        !ed.gpu_forced_cpu_mode(),
        "bounded OutOfMemory must not retire GPU"
    );
    assert!(
        !ed.should_try_gpu(),
        "production should_try_gpu() must respect wall-clock GpuRetryGate cooldown immediately after failure"
    );
    assert_eq!(
        ed.evaluate_gpu_retry_after_fallback(t_fail + Duration::from_millis(100), &fp_orig),
        HardwareRetryDecision::StayCpu,
        "bounded retry must wait for elapsed cooldown before retrying same driver"
    );
    assert_eq!(
        ed.evaluate_gpu_retry_after_fallback(t_fail + Duration::from_millis(600), &fp_orig),
        HardwareRetryDecision::RetryHardware {
            force_full_target_rebuild: true,
        }
    );
    assert!(ed.presentation.needs_full_gpu_frame());
    assert_eq!(ed.presentation.gpu_state, GpuState::NeedsFull);

    // Production present_cpu() enforces CpuFallbackPixelContract even if pixmap was mismatched.
    ed.pixmap = Pixmap::new(1, 1);
    ed.present_cpu_inner(false, false)
        .expect("present_cpu must rebuild mismatched pixmap to match contract");
    assert_eq!(
        (ed.pixmap.width(), ed.pixmap.height()),
        (ed.phys_width, ed.phys_height)
    );
    assert_eq!(
        GpuPresenter::validate_cpu_fallback_buffer(
            ed.phys_width,
            ed.phys_height,
            ed.pixmap.data().len()
        ),
        Ok(
            morf_hal_native::resilience::CpuFallbackPixelContract::rgba8_straight_srgb(
                ed.phys_width,
                ed.phys_height
            )
        )
    );
    assert_eq!(
        ed.window().headless_last_alpha_mode(),
        Some(morf_os::CpuAlphaMode::Straight)
    );

    // 4. DeviceLost -> bounded RebuildDevice recovery with backoff cooldown on the same
    //    DriverFingerprint before retiring permanently once the retry budget is exhausted.
    ed.presentation.gpu_state = GpuState::NeedsFull;
    ed.gpu.record_submit_success();
    let device_lost = GpuSubmitError::Ffi(FfiError::Vulkan {
        call: "vkQueueSubmit",
        result: -4,
    });
    let t_lost = t_fail + Duration::from_secs(1);
    assert_eq!(
        ed.handle_gpu_submit_error(&device_lost, t_lost),
        GpuRecoveryAction::RebuildDevice,
        "first DeviceLost must schedule bounded rebuild rather than retiring permanently"
    );
    assert!(
        !ed.gpu_forced_cpu_mode(),
        "bounded DeviceLost rebuild must not permanently force CPU"
    );
    assert!(!ed.gpu_surface_attached());
    assert_eq!(
        ed.evaluate_gpu_retry_after_fallback(t_lost + Duration::from_millis(100), &fp_orig),
        HardwareRetryDecision::StayCpu,
        "bounded DeviceLost rebuild must wait for backoff cooldown"
    );
    assert_eq!(
        ed.evaluate_gpu_retry_after_fallback(t_lost + Duration::from_millis(600), &fp_orig),
        HardwareRetryDecision::RetryHardware {
            force_full_target_rebuild: true,
        },
        "bounded DeviceLost rebuild must retry hardware on same fingerprint after cooldown"
    );

    // Second DeviceLost still retries within budget (max_attempts = 3); 3rd retires permanently.
    assert_eq!(
        ed.handle_gpu_submit_error(&device_lost, t_lost + Duration::from_secs(2)),
        GpuRecoveryAction::RebuildDevice
    );
    assert!(!ed.gpu_forced_cpu_mode());
    let t_retire = t_lost + Duration::from_secs(4);
    assert_eq!(
        ed.handle_gpu_submit_error(&device_lost, t_retire),
        GpuRecoveryAction::RetireToCpuFallback
    );
    assert!(
        ed.gpu_forced_cpu_mode(),
        "exhausted DeviceLost budget must retire cleanly into CPU fallback"
    );
    assert!(!ed.gpu_surface_attached());
    assert_eq!(
        ed.evaluate_gpu_retry_after_fallback(t_retire + Duration::from_secs(60), &fp_orig),
        HardwareRetryDecision::StayCpu,
        "retired DeviceLost must stay on CPU while DriverFingerprint is unchanged"
    );
    let live_probed = GpuPresenter::probe_driver_fingerprint().fingerprint;
    assert_eq!(
        live_probed, fp_orig,
        "live probe_driver_fingerprint() must match GpuPresenter::driver_fingerprint()"
    );
    assert_eq!(
        ed.evaluate_gpu_retry_after_fallback(t_retire + Duration::from_secs(9), &live_probed),
        HardwareRetryDecision::StayCpu
    );

    // 5. DriverFingerprint change unlocks recovery and forces full target reconstruction.
    let mut fp_updated = fp_orig;
    fp_updated.driver_version.push_str("-upgraded");
    assert_eq!(
        ed.evaluate_gpu_retry_after_fallback(t_retire, &fp_updated),
        HardwareRetryDecision::RetryHardware {
            force_full_target_rebuild: true,
        }
    );
    assert!(!ed.gpu_forced_cpu_mode());
    assert!(ed.presentation.needs_full_gpu_frame());
    assert_eq!(ed.presentation.gpu_state, GpuState::NeedsFull);
    ed.close();
}

#[test]
fn device_loss_preserves_hw_fingerprint_and_resumes_identical_hardware_pixels() {
    struct ColoredSceneView;
    impl View for ColoredSceneView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            morf::prelude::stack([
                block(120.0, 80.0).fill(morf::Color::from_rgb8(26, 38, 51)),
                block(60.0, 40.0).fill(morf::Color::from_rgb8(217, 89, 51)),
            ])
            .full()
        }
    }
    let mut fresh = open_ed(120, 80, 1.0, ColoredSceneView);
    if fresh.gpu_backend() == GpuActiveBackend::ParallelCpu {
        // silent-skip-ok: no hardware GPU adapter on this host.
        fresh.close();
        return;
    }
    fresh.set_present_config(Some(PresentConfig::default()));
    let _ = fresh.tick(0.016).expect("fresh tick");
    let expected_px = fresh.gpu.read_present_rgba8().expect("fresh pixels");
    fresh.close();

    let mut ed = open_ed(120, 80, 1.0, ColoredSceneView);
    ed.set_present_config(Some(PresentConfig::default()));
    let _ = ed.tick(0.016).expect("initial tick");
    let fp_orig = ed.gpu.driver_fingerprint();
    assert!(fp_orig.is_hardware_identified());

    // Inject real device loss: backend drops to ParallelCpu, yet failed_fingerprint preserves fp_orig.
    // First DeviceLost schedules a bounded rebuild on the SAME fingerprint after cooldown.
    let t_lost = Instant::now();
    ed.gpu.simulate_device_loss();
    assert_eq!(ed.gpu_backend(), GpuActiveBackend::ParallelCpu);
    let device_lost = GpuSubmitError::Ffi(FfiError::Vulkan {
        call: "vkQueueSubmit",
        result: -4,
    });
    assert_eq!(
        ed.handle_gpu_submit_error(&device_lost, t_lost),
        GpuRecoveryAction::RebuildDevice
    );
    assert_eq!(
        ed.gpu.retry_gate().failed_fingerprint(),
        &fp_orig,
        "failed_fingerprint must preserve pre-drop hardware fingerprint, not cpu zero sentinel"
    );
    assert_eq!(
        ed.evaluate_gpu_retry_after_fallback(t_lost + Duration::from_millis(100), &fp_orig),
        HardwareRetryDecision::StayCpu
    );
    assert_eq!(
        ed.evaluate_gpu_retry_after_fallback(t_lost + Duration::from_millis(600), &fp_orig),
        HardwareRetryDecision::RetryHardware {
            force_full_target_rebuild: true,
        }
    );

    // Exhausting the bounded DeviceLost budget retires permanently on the unchanged fingerprint.
    assert_eq!(
        ed.handle_gpu_submit_error(&device_lost, t_lost + Duration::from_secs(1)),
        GpuRecoveryAction::RebuildDevice
    );
    let t_retire = t_lost + Duration::from_secs(2);
    assert_eq!(
        ed.handle_gpu_submit_error(&device_lost, t_retire),
        GpuRecoveryAction::RetireToCpuFallback
    );
    assert_eq!(
        ed.evaluate_gpu_retry_after_fallback(t_retire + Duration::from_secs(60), &fp_orig),
        HardwareRetryDecision::StayCpu
    );
    assert_eq!(
        ed.evaluate_gpu_retry_after_fallback(
            t_retire + Duration::from_secs(60),
            &ed.gpu.recovery_fingerprint()
        ),
        HardwareRetryDecision::StayCpu
    );

    // Trigger recovery (e.g. driver fingerprint change) and drive rebuild automatically through `ed.tick(...)`.
    let mut fp_upgraded = fp_orig.clone();
    fp_upgraded.driver_version.push_str("-recovered");
    assert_eq!(
        ed.evaluate_gpu_retry_after_fallback(t_retire + Duration::from_secs(1), &fp_upgraded),
        HardwareRetryDecision::RetryHardware {
            force_full_target_rebuild: true,
        }
    );
    ed.last_gpu_receipt = None;
    let drew = ed.tick(0.016).expect("recovered tick");
    assert!(
        drew,
        "recovered tick must rebuild backend and redraw a full hardware frame"
    );
    assert_ne!(
        ed.gpu_backend(),
        GpuActiveBackend::ParallelCpu,
        "ed.tick() must automatically rebuild the native GPU backend"
    );
    assert!(
        ed.last_gpu_receipt.is_some_and(|r| r.hardware_dispatched),
        "hardware frames must resume after backend rebuild"
    );
    assert!(
        !ed.gpu.retry_gate().is_retired(),
        "retry_gate must reset after successful backend rebuild"
    );
    let recovered_px = ed.gpu.read_present_rgba8().expect("recovered pixels");
    assert_eq!(
        recovered_px, expected_px,
        "recovered hardware pixels must match fresh editor"
    );
    ed.close();
}

#[test]
fn presentation_policy_respects_no_hardware_adapter_probe_without_invoking_probe_fn() {
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
    let mut sentinel = CrashSentinel::new(MemSentinelStore::new());
    let calls = AtomicUsize::new(0);
    let (gpu, forced_cpu, status) = init_gpu_with_probe(
        &mut sentinel,
        false,
        AdapterProbeInfo::no_hardware("vulkan"),
        || {
            calls.fetch_add(1, AtomicOrdering::SeqCst);
            GpuPresenter::probe()
        },
    );
    assert_eq!(calls.load(AtomicOrdering::SeqCst), 0);
    assert!(forced_cpu);
    assert_eq!(status, GpuInitStatus::NoHardwareAdapter);
    assert_eq!(gpu.capabilities().backend, GpuActiveBackend::ParallelCpu);
}

#[cfg(all(target_os = "linux", feature = "vulkan-ffi"))]
#[test]
fn platform_driver_fingerprint_is_nonzero_on_live_vulkan() {
    let probe = platform_adapter_probe();
    assert_eq!(probe.backend, "vulkan");
    if GpuPresenter::probe().capabilities().backend == GpuActiveBackend::Vulkan {
        assert!(probe.has_hw_adapter);
        assert!(
            probe.fingerprint.is_hardware_identified(),
            "live Vulkan platform_driver_fingerprint must be non-zero: {:?}",
            probe.fingerprint
        );
    }
}

#[test]
fn coalesce_damage_tiles_passes_through_when_within_max_tiles() {
    let rects: Vec<Rect> = (0..16)
        .map(|i| Rect {
            x: (i % 4) as f32 * 50.0,
            y: (i / 4) as f32 * 50.0,
            w: 20.0,
            h: 20.0,
        })
        .collect();
    let viewport_area = 1000.0 * 1000.0;
    let out = coalesce_damage_tiles(&rects, FrameDamage::MAX_TILES, viewport_area)
        .expect("<= 16 small rects should not fall back to Full");
    assert_eq!(out, rects);
}

#[test]
fn coalesce_damage_tiles_merges_twenty_small_rects_without_full_fallback() {
    // 20 small modulated cards/meters laid out in a 5x4 grid inside a 1200x800 viewport.
    let rects: Vec<Rect> = (0..20)
        .map(|i| Rect {
            x: 20.0 + (i % 5) as f32 * 60.0,
            y: 20.0 + (i / 5) as f32 * 60.0,
            w: 24.0,
            h: 24.0,
        })
        .collect();
    let viewport_area = 1200.0 * 800.0;
    let out = coalesce_damage_tiles(&rects, FrameDamage::MAX_TILES, viewport_area)
        .expect("20 small rects should coalesce cleanly to <= 16 tiles");
    assert!(out.len() <= FrameDamage::MAX_TILES);
    assert!(!out.is_empty());
    // Every input rect must be fully contained in at least one output tile.
    for r in &rects {
        assert!(
            out.iter().any(|t| {
                t.x <= r.x && t.y <= r.y && t.x + t.w >= r.x + r.w && t.y + t.h >= r.y + r.h
            }),
            "coalesced tiles must cover input rect {r:?}"
        );
    }
    // Coalesced tiles must remain pairwise disjoint.
    for i in 0..out.len() {
        for j in (i + 1)..out.len() {
            assert!(
                !rects_overlap(out[i], out[j]),
                "coalesced tiles {i} and {j} must be disjoint: {:?} vs {:?}",
                out[i],
                out[j]
            );
        }
    }
}

#[test]
fn coalesce_damage_tiles_falls_back_to_none_above_area_threshold_or_zero_viewport() {
    let huge = vec![
        Rect {
            x: 0.0,
            y: 0.0,
            w: 600.0,
            h: 500.0,
        },
        Rect {
            x: 0.0,
            y: 500.0,
            w: 600.0,
            h: 500.0,
        },
    ];
    // 600_000 / 1_000_000 = 60% > 55% threshold => None (FrameDamage::Full).
    assert!(coalesce_damage_tiles(&huge, FrameDamage::MAX_TILES, 1_000_000.0).is_none());
    // Zero / negative viewport area => None.
    let small = vec![Rect {
        x: 0.0,
        y: 0.0,
        w: 10.0,
        h: 10.0,
    }];
    assert!(coalesce_damage_tiles(&small, FrameDamage::MAX_TILES, 0.0).is_none());
    assert!(coalesce_damage_tiles(&small, FrameDamage::MAX_TILES, -100.0).is_none());
}

#[test]
fn ordered_input_pump_preserves_pointer_across_ime_and_cancels_on_pointer_cancel() {
    type PointerSnapshot = (Option<Vec2>, Buttons, Mods);
    struct CaptureView {
        seen_ime: Rc<RefCell<Vec<Ime>>>,
        seen_files: Rc<RefCell<Vec<FileDrag>>>,
        pointer_during_ime: Rc<RefCell<Vec<PointerSnapshot>>>,
    }
    impl View for CaptureView {
        fn build(&mut self, ui: &mut Ui) -> morf::El {
            if !ui.ime().is_empty() {
                self.seen_ime.borrow_mut().extend(ui.ime().iter().cloned());
                self.pointer_during_ime.borrow_mut().push((
                    ui.last_pointer(),
                    ui.last_buttons(),
                    ui.mods(),
                ));
            }
            if let Some(files) = ui.files() {
                self.seen_files.borrow_mut().push(files.clone());
            }
            row([text("CAP")])
        }
    }

    let seen_ime = Rc::new(RefCell::new(Vec::new()));
    let seen_files = Rc::new(RefCell::new(Vec::new()));
    let pointer_during_ime = Rc::new(RefCell::new(Vec::new()));
    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        200,
        100,
        1.0,
        "ordered-input",
        CaptureView {
            seen_ime: Rc::clone(&seen_ime),
            seen_files: Rc::clone(&seen_files),
            pointer_during_ime: Rc::clone(&pointer_during_ime),
        },
    )
    .expect("open");
    ed.tick(0.016).expect("initial tick");

    let shift = NativeMods {
        shift: true,
        ..NativeMods::default()
    };
    ed.window_mut().push_event(NativeEvent::PointerDown(
        NativeButton::Primary,
        50.0,
        25.0,
        shift,
    ));
    ed.window_mut()
        .push_ime_event(NativeImeEvent::Preedit("ni".into()));
    ed.window_mut()
        .push_ime_event(NativeImeEvent::Commit("日".into()));
    ed.window_mut()
        .push_file_drop(InboundDropEvent::Enter(DropData::Files(vec![
            "/tmp/sample.wav".into(),
        ])));
    ed.tick(0.016).expect("ordered tick");

    assert_eq!(
        *seen_ime.borrow(),
        vec![Ime::Preedit("ni".into()), Ime::Commit("日".into())],
        "IME events must be pumped via the unified ordered event queue"
    );
    assert!(
        pointer_during_ime
            .borrow()
            .iter()
            .all(|&(pos, btns, mods)| pos == Some(Vec2::new(50.0, 25.0))
                && btns == Buttons::PRIMARY
                && mods.shift),
        "IME events must preserve pointer pos, buttons, and mods: {:?}",
        pointer_during_ime.borrow()
    );
    assert!(
        ed.dnd.inbound_active().is_some(),
        "inbound file drag should be active after Enter"
    );

    // Start a fresh IME composition, then deliver PointerCancel and verify capture,
    // active inbound drag, and active IME composition are all cleaned up.
    seen_ime.borrow_mut().clear();
    ed.window_mut()
        .push_ime_event(NativeImeEvent::Preedit("ho".into()));
    ed.window_mut().push_event(NativeEvent::PointerCancel);
    ed.tick(0.016).expect("cancel tick");

    assert!(
        ed.input.buttons.is_empty(),
        "PointerCancel must clear held buttons"
    );
    assert!(
        ed.dnd.inbound_active().is_none(),
        "PointerCancel must clear active inbound drag"
    );
    assert!(
        !ed.ime_composing,
        "PointerCancel must clear active IME composition state"
    );
    assert_eq!(
        *seen_ime.borrow(),
        vec![Ime::Preedit("ho".into()), Ime::Clear],
        "PointerCancel must emit Ime::Clear when composition was active"
    );
}

#[test]
fn pointer_leave_preserves_inbound_file_drag_while_cancel_and_drop_leave_clear_it() {
    type HoverSnapshot = (Option<Vec2>, Option<FileDrag>);
    struct DragSpy {
        snapshots: Rc<RefCell<Vec<HoverSnapshot>>>,
    }
    impl View for DragSpy {
        fn build(&mut self, ui: &mut Ui) -> morf::El {
            self.snapshots
                .borrow_mut()
                .push((ui.last_pointer(), ui.files().cloned()));
            row([text("DND")])
        }
    }

    let snapshots = Rc::new(RefCell::new(Vec::new()));
    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        400,
        300,
        1.0,
        "pointer-leave-dnd",
        DragSpy {
            snapshots: Rc::clone(&snapshots),
        },
    )
    .expect("headless editor");
    ed.tick(0.016).expect("initial tick");
    snapshots.borrow_mut().clear();

    // During an inbound OS file drag from an external app, our window holds no mouse buttons
    // (`input.buttons.is_empty() == true`) and compositors routinely emit `PointerLeave`
    // (Wayland wl_pointer::leave on wl_data_device::enter, Win32 WM_MOUSELEAVE, X11 NotifyGrab).
    // PointerLeave MUST NOT cancel the active inbound OS file drag.
    ed.window_mut()
        .push_file_drop(InboundDropEvent::Enter(DropData::Files(vec![
            "/tmp/stem.wav".into(),
        ])));
    ed.window_mut().push_event(NativeEvent::PointerLeave);
    ed.window_mut()
        .push_file_drop(InboundDropEvent::Hover { x: 120.0, y: 80.0 });
    ed.tick(0.016).expect("drag hover after PointerLeave");

    assert!(
        ed.input.buttons.is_empty(),
        "inbound external file drag should not require local held buttons"
    );
    assert!(
        ed.dnd.inbound_active().is_some(),
        "PointerLeave must NOT prematurely cancel an active inbound OS file drag"
    );
    assert!(
        snapshots.borrow().iter().any(|(pos, files)| {
            *pos == Some(Vec2::new(120.0, 80.0))
                && files.as_ref().is_some_and(|f| {
                    !f.dropped && f.paths == vec![std::path::PathBuf::from("/tmp/stem.wav")]
                })
        }),
        "inbound drag hover after PointerLeave must still reach the view with active paths: {:?}",
        snapshots.borrow()
    );

    // Protocol drag-exit (`InboundDropEvent::Leave`) cleanly ends the inbound drag.
    ed.window_mut().push_file_drop(InboundDropEvent::Leave);
    ed.tick(0.016).expect("drag leave tick");
    assert!(
        ed.dnd.inbound_active().is_none(),
        "InboundDropEvent::Leave must clear active inbound drag"
    );

    // Re-entering and receiving `PointerCancel` still cleanly aborts the active inbound drag.
    ed.window_mut()
        .push_file_drop(InboundDropEvent::Enter(DropData::Files(vec![
            "/tmp/stem2.wav".into(),
        ])));
    ed.tick(0.016).expect("re-enter tick");
    assert!(ed.dnd.inbound_active().is_some());

    ed.window_mut().push_event(NativeEvent::PointerCancel);
    ed.tick(0.016).expect("cancel tick");
    assert!(
        ed.dnd.inbound_active().is_none(),
        "PointerCancel must still clear active inbound drag"
    );
}

#[test]
fn delayed_surface_readiness_defers_gpu_attach_and_cpu_present_until_ready_then_redraws() {
    struct SolidView;
    impl View for SolidView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            row([text("WAYLAND READY")])
        }
    }

    let mut win = NativeWindow::open(ParentWindow::Headless, 200, 100, "delayed-configure")
        .expect("headless window");
    win.set_headless_surface_ready(false);

    let mut ed =
        MorfEditor::from_window(win, 200, 100, 1.0, Backdrop::Opaque, SolidView).expect("editor");
    assert_eq!(
        ed.presentation.deferred,
        DeferredPresent::UntilSurfaceReady,
        "opening on an unconfigured surface must defer initial presentation"
    );
    assert!(!ed.gpu_surface_attached());

    // Ticking while unconfigured must NOT commit CPU buffers or attempt GPU attach.
    assert!(
        !ed.tick(0.0).expect("unready tick(0.0)"),
        "tick(0.0) while unconfigured must defer presentation"
    );
    assert!(
        !ed.tick(0.016).expect("unready tick(0.016)"),
        "subsequent ticks while unconfigured must defer presentation"
    );
    ed.present_expose().expect("unready present_expose");
    assert!(
        ed.window()
            .headless_pixels()
            .expect("headless pixels")
            .iter()
            .all(|&b| b == 0),
        "unconfigured surface must never receive a CPU buffer commit"
    );

    // Even if GPU reattach is pending, `try_reattach_gpu_surface` must not burn attempts
    // or clear `gpu_surface_needs_reattach` while `!window.surface_ready()`.
    ed.presentation.surface = GpuSurfaceState::NeedsReattach { attempts: 0 };
    ed.try_reattach_gpu_surface();
    assert!(
        ed.presentation.surface.needs_reattach(),
        "unconfigured surface must retain pending GPU attach until surface_ready"
    );
    assert_eq!(
        ed.presentation.surface.failed_attempts(),
        0,
        "unconfigured surface must not attempt GPU swapchain attach"
    );

    // Compositor delivers initial `ack_configure` -> `surface_ready()` flips to `true`.
    ed.window_mut().set_headless_surface_ready(true);
    assert!(
        ed.wants_frame(),
        "transitioning to surface_ready with a deferred present must request a frame"
    );
    assert!(
        ed.tick(0.016).expect("ready tick"),
        "first tick after surface_ready must present a full redraw"
    );
    assert_eq!(ed.presentation.deferred, DeferredPresent::None);
    assert!(
        ed.window()
            .headless_pixels()
            .expect("headless pixels")
            .iter()
            .any(|&b| b != 0),
        "configured surface must render non-blank pixels once ready"
    );

    // Simulate unmap (`set_visible(false)`) -> remap awaiting fresh configure:
    // expose while unready defers cleanly, and becoming ready again triggers redraw.
    ed.window_mut().set_headless_surface_ready(false);
    ed.window_mut().push_event(NativeEvent::Expose);
    assert!(
        !ed.tick(0.016).expect("unmapped expose tick"),
        "expose while unmapped must defer until reconfigured"
    );
    assert_eq!(ed.presentation.deferred, DeferredPresent::UntilSurfaceReady);

    ed.window_mut().set_headless_surface_ready(true);
    assert!(
        ed.tick(0.016).expect("remapped ready tick"),
        "completing remap configure must trigger a full redraw"
    );
    assert_eq!(ed.presentation.deferred, DeferredPresent::None);
}

#[test]
fn morf_editor_ui_probe_binds_to_owning_session_not_global_fallback() {
    let _diag_lock = lock_unpoison(&DIAG_SESSION_TEST_LOCK);
    struct EmptyView;
    impl View for EmptyView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(120.0, 80.0)
        }
    }
    use moose_core::diagnostics::{
        ReportKind, SessionGuard, SessionInfo, take_pending_crash_reports_in, with_active_session,
    };
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    static NONCE: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "moose-morf-ui-probe-session-{}-{}",
        std::process::id(),
        NONCE.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp diag dir");
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());

    let sample_info = |id: &str| SessionInfo {
        plugin_id: id.to_owned(),
        plugin_name: id.to_owned(),
        plugin_version: "0.1.0".to_owned(),
        git_sha: "0000000".to_owned(),
        format: moose_core::HostFormat::Standalone,
        host_name: "TestHost".to_owned(),
    };

    let id_a = "com.matari.test.morf_ui_probe.a";
    let id_b = "com.matari.test.morf_ui_probe.b";
    let id_c = "com.matari.test.morf_ui_probe.c";

    // 1. Open editor A without TLS active session (only `current_session()` sees A).
    //    `HangProbe::new` would leave `ui_probe` unbound here; `HangProbe::new_for_session`
    //    must bind `ui_probe` directly to session A.
    let guard_a = SessionGuard::begin_in(&dir, sample_info(id_a));
    let handle_a = guard_a.handle();
    let mut ed_a = MorfEditor::open(ParentWindow::Headless, 120, 80, 1.0, "ProbeA", EmptyView)
        .expect("open A");
    assert_eq!(
        ed_a.diag_session
            .as_ref()
            .expect("editor A captures session A")
            .snapshot()
            .plugin_id,
        id_a
    );
    assert_eq!(ed_a.ui_probe.stage(), "ui.frame");

    // 2. Create session C, then session B so PROCESS_ACTIVE_SESSION points at B.
    let guard_c = SessionGuard::begin_in(&dir, sample_info(id_c));
    let handle_c = guard_c.handle();
    let _guard_b = SessionGuard::begin_in(&dir, sample_info(id_b));

    // 3. Opening under `with_active_session(&handle_a, ...)` while B is process-active
    //    must bind strictly to A, never B.
    let ed_a_tls = with_active_session(&handle_a, || {
        MorfEditor::open(ParentWindow::Headless, 120, 80, 1.0, "ProbeATls", EmptyView)
            .expect("open A under TLS")
    });
    assert_eq!(
        ed_a_tls
            .diag_session
            .as_ref()
            .expect("editor A TLS captures session A")
            .snapshot()
            .plugin_id,
        id_a
    );

    // 4. Open an editor under B, then explicitly rebind it to C via `bind_diagnostics_session`.
    let mut ed_rebound = MorfEditor::open(
        ParentWindow::Headless,
        120,
        80,
        1.0,
        "ProbeRebound",
        EmptyView,
    )
    .expect("open rebound");
    ed_rebound.bind_diagnostics_session(handle_c);
    // Keep this hang-watchdog test's 5s+ unticked drop cleanup off the process-wide
    // `UI_HEALTH_PROCESS_CAP` budget shared by `ui_health_e2e_*` tests in `cargo test`.
    let watchdog_ui_health_sink = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    ed_a.set_ui_health_test_sink(std::rc::Rc::clone(&watchdog_ui_health_sink));
    ed_rebound.set_ui_health_test_sink(watchdog_ui_health_sink);
    assert_eq!(
        ed_rebound
            .diag_session
            .as_ref()
            .expect("rebound editor holds session C")
            .snapshot()
            .plugin_id,
        id_c
    );

    // 5. Stall both `ed_a.ui_probe` and `ed_rebound.ui_probe` while PROCESS_ACTIVE_SESSION
    //    points at B and TLS is unset. Live watchdog must attribute strictly to A and C,
    //    never to B.
    let _busy_a = ed_a.ui_probe.enter();
    let _sub_a = ed_a.ui_probe.enter_stage("test.editor_a_stall");
    let _busy_c = ed_rebound.ui_probe.enter();
    let _sub_c = ed_rebound.ui_probe.enter_stage("test.editor_c_rebind");

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut hang_a = Vec::new();
    let mut hang_c = Vec::new();
    while Instant::now() < deadline {
        if hang_a.is_empty() {
            hang_a.extend(
                take_pending_crash_reports_in(&dir, id_a)
                    .into_iter()
                    .filter(|p| p.report.kind == ReportKind::Hang),
            );
        }
        if hang_c.is_empty() {
            hang_c.extend(
                take_pending_crash_reports_in(&dir, id_c)
                    .into_iter()
                    .filter(|p| p.report.kind == ReportKind::Hang),
            );
        }
        if !hang_a.is_empty() && !hang_c.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    let hang_b: Vec<_> = take_pending_crash_reports_in(&dir, id_b)
        .into_iter()
        .filter(|p| p.report.kind == ReportKind::Hang)
        .collect();

    assert_eq!(
        hang_a.len(),
        1,
        "stalled editor A ui_probe must report hang strictly to session A"
    );
    assert_eq!(hang_a[0].report.last_milestone, "hang:ui.frame");
    assert!(
        hang_a[0]
            .report
            .breadcrumbs
            .last()
            .is_some_and(|b| b.detail.contains("substage=test.editor_a_stall")),
        "session A hang breadcrumb must preserve substage: {:?}",
        hang_a[0].report.breadcrumbs.last()
    );

    assert_eq!(
        hang_c.len(),
        1,
        "rebound editor C ui_probe must report hang strictly to session C"
    );
    assert_eq!(hang_c[0].report.last_milestone, "hang:ui.frame");
    assert!(
        hang_c[0]
            .report
            .breadcrumbs
            .last()
            .is_some_and(|b| b.detail.contains("substage=test.editor_c_rebind")),
        "session C hang breadcrumb must preserve substage: {:?}",
        hang_c[0].report.breadcrumbs.last()
    );

    assert!(
        hang_b.is_empty(),
        "unrelated newer PROCESS_ACTIVE_SESSION B must receive zero hang reports"
    );

    drop(_sub_c);
    drop(_busy_c);
    drop(_sub_a);
    drop(_busy_a);
    ed_rebound.close();
    ed_a_tls.close();
    ed_a.close();
}

#[test]
fn warp_software_gpu_degrades_to_cpu_tile_grid_unless_explicitly_opted_in() {
    // Production default: emulated GPU software rasterizer (D3D11 WARP / llvmpipe) degrades to native CPU TileGrid.
    assert!(should_degrade_software_gpu_to_cpu(true, false, false));
    // Explicit opt-in (MORF_ALLOW_WARP / MORF_FORCE_WARP / MORF_ALLOW_SOFTWARE_GPU) preserves opted-in backend.
    assert!(!should_degrade_software_gpu_to_cpu(true, true, false));
    // MORF_REQUIRE_GPU preserves GPU path for fail-closed CI.
    assert!(!should_degrade_software_gpu_to_cpu(true, false, true));
    // Real hardware GPU is never degraded.
    assert!(!should_degrade_software_gpu_to_cpu(false, false, false));
    assert!(!should_degrade_software_gpu_to_cpu(false, true, true));

    // WARP-only D3D11 probe (no hardware adapter) skips device creation and routes directly to ParallelCpu.
    let mut sentinel = CrashSentinel::new(MemSentinelStore::new());
    let mut probe_calls = 0usize;
    let (gpu, forced_cpu, status) = init_gpu_with_probe(
        &mut sentinel,
        false,
        AdapterProbeInfo::no_hardware("d3d11"),
        || {
            probe_calls += 1;
            GpuPresenter::probe()
        },
    );
    assert_eq!(probe_calls, 0);
    assert!(forced_cpu);
    assert_eq!(status, GpuInitStatus::NoHardwareAdapter);
    assert_eq!(gpu.capabilities().backend, GpuActiveBackend::ParallelCpu);
}

#[cfg(target_os = "linux")]
#[test]
fn run_with_coalescing_loop_breaks_immediately_on_child_fd_wake() {
    use std::io::{Read as _, Write as _};
    use std::os::fd::AsRawFd as _;

    struct StaticView;
    impl View for StaticView {
        fn build(&mut self, _ui: &mut morf::Ui) -> morf::prelude::El {
            morf::prelude::block(200.0, 120.0)
        }
    }

    let (mut child_rx, mut child_tx) = std::io::pipe().expect("pipe");
    let child_fd = child_rx.as_raw_fd();
    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        200,
        120,
        1.0,
        "wake-test",
        StaticView,
    )
    .expect("open headless editor");
    let stop = Arc::new(AtomicBool::new(false));
    let stop_for_writer = Arc::clone(&stop);
    let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let (wrote_tx, wrote_rx) = std::sync::mpsc::sync_channel::<Instant>(1);

    let writer = std::thread::spawn(move || {
        if entered_rx.recv_timeout(Duration::from_secs(2)).is_ok() {
            std::thread::sleep(Duration::from_millis(1));
            let sent_at = Instant::now();
            let _ = child_tx.write_all(&[1]);
            let _ = wrote_tx.send(sent_at);
        }
        // Safety fuse so a regression cannot hang CI.
        std::thread::sleep(Duration::from_millis(500));
        stop_for_writer.store(true, Ordering::Release);
    });

    let mut steps = 0usize;
    let mut woke_at: Option<Instant> = None;
    let mut entered = Some(entered_tx);
    ed.run_with(&stop, |_ed, _dt, fds| {
        steps += 1;
        fds.push(child_fd);
        if steps == 1 {
            if let Some(tx) = entered.take() {
                let _ = tx.send(());
            }
        } else {
            woke_at = Some(Instant::now());
            let mut buf = [0u8; 4];
            let _ = child_rx.read(&mut buf);
            stop.store(true, Ordering::Release);
        }
        false
    })
    .expect("run_with");

    let sent_at = wrote_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("writer sent");
    let woke_at = woke_at.expect("second step must fire after child fd wake");
    let latency = woke_at.saturating_duration_since(sent_at);
    assert!(
        latency < Duration::from_millis(12),
        "coalescing loop must break immediately on child fd wake (latency {latency:?}, expected < 12ms vs 16.7ms frame period)"
    );
    let _ = writer.join();
}

#[test]
fn function_paging_and_insert_keys_roundtrip_native_and_host() {
    #[derive(Default)]
    struct KeySinkView {
        seen: Vec<(Key, Mods)>,
    }
    impl View for KeySinkView {
        fn build(&mut self, ui: &mut Ui) -> morf::El {
            for kp in ui.keys() {
                self.seen.push((kp.key, kp.mods));
            }
            block(100.0, 40.0)
        }
        fn claims_key(&self, key: &Key, _mods: Mods) -> bool {
            matches!(
                key,
                Key::PageUp | Key::PageDown | Key::Insert | Key::F(1..=12)
            )
        }
    }

    let mut ed = open_ed(200, 100, 1.0, KeySinkView::default());
    assert!(ed.driver().view_claims_any_key());
    let claims = ed.driver().key_claims();
    let shift_native = NativeMods {
        shift: true,
        ..NativeMods::default()
    };
    for expected in [
        NativeKey::PageUp,
        NativeKey::PageDown,
        NativeKey::Insert,
        NativeKey::F(1),
        NativeKey::F(10),
        NativeKey::F(12),
    ] {
        assert!(
            claims.shortcuts.contains(&(expected, shift_native)),
            "key_claims must include {expected:?} with Shift"
        );
    }

    // Round-trip via NativeEvent::KeyDown.
    let mut expected_native = vec![
        (NativeKey::PageUp, Key::PageUp),
        (NativeKey::PageDown, Key::PageDown),
        (NativeKey::Insert, Key::Insert),
    ];
    for n in 1u8..=12 {
        expected_native.push((NativeKey::F(n), Key::F(n)));
    }
    for &(nk, k) in &expected_native {
        ed.driver_mut().view_mut().seen.clear();
        key_down(&mut ed, nk, "", shift_native);
        assert!(ed.tick(1.0 / 60.0).expect("native key tick"));
        assert_eq!(
            ed.driver().view().seen,
            vec![(
                k,
                Mods {
                    shift: true,
                    ..Mods::default()
                }
            )],
            "NativeKey {nk:?} must arrive as {k:?}"
        );
    }

    // Round-trip via host-dispatched VST3-style HostKeyEvent.
    use moose_core::{HostKeyEvent, HostKeyModifiers, HostVirtualKey as V};
    let host_pairs = [
        (V::PageUp, Key::PageUp),
        (V::PageDown, Key::PageDown),
        (V::Insert, Key::Insert),
        (V::F1, Key::F(1)),
        (V::F2, Key::F(2)),
        (V::F3, Key::F(3)),
        (V::F4, Key::F(4)),
        (V::F5, Key::F(5)),
        (V::F6, Key::F(6)),
        (V::F7, Key::F(7)),
        (V::F8, Key::F(8)),
        (V::F9, Key::F(9)),
        (V::F10, Key::F(10)),
        (V::F11, Key::F(11)),
        (V::F12, Key::F(12)),
    ];
    for (vk, k) in host_pairs {
        ed.driver_mut().view_mut().seen.clear();
        let consumed = ed.handle_host_key(HostKeyEvent {
            character: None,
            virtual_key: Some(vk),
            modifiers: HostKeyModifiers::default(),
            pressed: true,
        });
        assert!(consumed, "host key {vk:?} must be claimed");
        assert!(ed.tick(1.0 / 60.0).expect("host key tick"));
        assert_eq!(ed.driver().view().seen, vec![(k, Mods::default())]);
    }
    ed.close();
}

#[test]
fn on_demand_clipboard_request_delivers_non_empty_and_empty_responses() {
    #[derive(Default)]
    struct ClipMenuView {
        ask_now: bool,
        responses: Vec<Option<String>>,
    }
    impl View for ClipMenuView {
        fn build(&mut self, ui: &mut Ui) -> morf::El {
            if let Some(resp) = ui.take_clipboard_response() {
                self.responses.push(resp);
            }
            if std::mem::take(&mut self.ask_now) {
                ui.request_clipboard();
            }
            block(120.0, 60.0)
        }
    }

    let mut ed = open_ed(160, 80, 1.0, ClipMenuView::default());

    // 1. Fresh headless window has an empty (`None`) clipboard: request still delivers
    // `Some(None)` on the next tick so callers do not wait indefinitely.
    ed.driver_mut().view_mut().ask_now = true;
    ed.driver_mut().mark_dirty();
    assert!(ed.tick(1.0 / 60.0).expect("empty request frame"));
    assert!(
        ed.driver().wants_frame(),
        "empty clipboard response must still wake the next frame"
    );
    assert!(ed.tick(1.0 / 60.0).expect("empty delivery frame"));
    assert_eq!(ed.driver().view().responses, vec![None]);

    // 2. Populated clipboard delivers text without any Ctrl/Cmd+V key press.
    ed.window_mut().clipboard_set("patch-json-payload");
    ed.driver_mut().view_mut().ask_now = true;
    ed.driver_mut().mark_dirty();
    assert!(ed.tick(1.0 / 60.0).expect("request frame"));
    assert!(
        ed.driver().wants_frame(),
        "clipboard response must wake the next frame immediately"
    );
    assert!(ed.tick(1.0 / 60.0).expect("delivery frame"));
    assert_eq!(
        ed.driver().view().responses,
        vec![None, Some("patch-json-payload".to_owned())]
    );
    ed.close();
}

#[test]
fn view_on_close_requested_can_veto_and_allow_close() {
    #[derive(Default)]
    struct DirtyCloseView {
        dirty: bool,
        prompt_open: bool,
        close_attempts: usize,
        builds: usize,
    }
    impl View for DirtyCloseView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            self.builds += 1;
            block(120.0, 60.0)
        }
        fn on_close_requested(&mut self) -> bool {
            self.close_attempts += 1;
            if self.dirty {
                self.prompt_open = true;
                false
            } else {
                true
            }
        }
    }

    let mut ed = open_ed(
        160,
        80,
        1.0,
        DirtyCloseView {
            dirty: true,
            ..DirtyCloseView::default()
        },
    );
    let builds_before = ed.driver().view().builds;
    ed.handle_event(NativeEvent::CloseRequested)
        .expect("vetoed close");
    assert!(
        !ed.close_requested(),
        "returning false from on_close_requested must veto close"
    );
    assert!(ed.driver().view().prompt_open);
    assert_eq!(ed.driver().view().close_attempts, 1);
    assert!(
        ed.tick(1.0 / 60.0).expect("render confirm prompt"),
        "vetoed close must mark driver dirty so confirmation prompt renders"
    );
    assert!(ed.driver().view().builds > builds_before);

    // Once document is clean (or user confirmed), CloseRequested succeeds.
    ed.driver_mut().view_mut().dirty = false;
    ed.handle_event(NativeEvent::CloseRequested)
        .expect("allowed close");
    assert!(ed.close_requested());
    assert_eq!(ed.driver().view().close_attempts, 2);
    ed.close();
}

#[test]
fn win32_gpu_submit_error_records_submit_failed_before_detach_and_benign_fallback_skips_failure() {
    let _diag_lock = lock_unpoison(&DIAG_SESSION_TEST_LOCK);
    use moose_core::diagnostics::{
        ReportKind, SessionGuard, SessionInfo, take_pending_crash_reports_in,
    };
    use std::sync::atomic::{AtomicU64, Ordering};

    struct EmptyView;
    impl View for EmptyView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(120.0, 80.0)
        }
    }

    static NONCE: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "moose-morf-win32-gpu-err-{}-{}",
        std::process::id(),
        NONCE.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp diag dir");
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());

    let sample_info = |id: &str| SessionInfo {
        plugin_id: id.to_owned(),
        plugin_name: id.to_owned(),
        plugin_version: "0.1.0".to_owned(),
        git_sha: "0000000".to_owned(),
        format: moose_core::HostFormat::Standalone,
        host_name: "TestHost".to_owned(),
    };
    let win32_handle = Some(RawSurfaceHandle::Win32 {
        hinstance: 1,
        hwnd: 2,
    });
    let submit_err = GpuSubmitError::Ffi(FfiError::D3d11 {
        call: "IDXGISwapChain::Present",
        hresult: 0x887A_0001u32.cast_signed(),
    });

    // 1. GPU submit failure on Win32 must record `gpu.submit_failed` with the real error
    //    BEFORE detaching the surface, and the detach reason must also carry the error.
    let submit_id = "com.matari.test.win32_gpu_error_order.submit";
    let guard = SessionGuard::begin_in(&dir, sample_info(submit_id));
    let handle = guard.handle();
    let mut ed = open_ed(120, 80, 1.0, EmptyView);
    ed.bind_diagnostics_session(handle.clone());
    ed.test_surface_handle = win32_handle;
    ed.presentation.surface = GpuSurfaceState::Attached;

    let _ = ed.handle_gpu_submit_error(&submit_err, Instant::now());
    assert!(!ed.gpu_surface_attached());

    let snap = handle.snapshot();
    let gpu_crumbs: Vec<_> = snap
        .breadcrumbs
        .iter()
        .filter(|b| b.milestone.starts_with("gpu_failure:"))
        .collect();
    assert!(
        gpu_crumbs.len() >= 2,
        "expected submit_failed + surface_detached breadcrumbs, got {gpu_crumbs:?}"
    );
    assert_eq!(
        gpu_crumbs[0].milestone, "gpu_failure:gpu.submit_failed",
        "first GPU failure breadcrumb must be gpu.submit_failed, not surface_detached"
    );
    assert!(
        gpu_crumbs[0].detail.contains("IDXGISwapChain::Present"),
        "gpu.submit_failed detail must retain original error: {}",
        gpu_crumbs[0].detail
    );
    let detach_crumb = gpu_crumbs
        .iter()
        .find(|b| b.milestone == "gpu_failure:gpu.surface_detached")
        .expect("surface_detached breadcrumb");
    assert!(
        detach_crumb.detail.contains("IDXGISwapChain::Present")
            && detach_crumb.detail != "win32_cpu_fallback",
        "surface_detached detail must retain underlying error: {}",
        detach_crumb.detail
    );
    let sw_crumb = snap
        .breadcrumbs
        .iter()
        .find(|b| b.milestone == "software_render:runtime.surface_detached")
        .expect("software_render breadcrumb");
    assert!(
        sw_crumb.detail.contains("IDXGISwapChain::Present"),
        "software_render detach detail must retain underlying error: {}",
        sw_crumb.detail
    );

    drop(ed);
    drop(guard);
    let pending: Vec<_> = take_pending_crash_reports_in(&dir, submit_id)
        .into_iter()
        .filter(|p| p.report.kind == ReportKind::GpuFailure)
        .collect();
    let submit_reports: Vec<_> = pending
        .iter()
        .filter(|p| p.report.last_milestone == "gpu_failure:gpu.submit_failed")
        .collect();
    assert_eq!(
        submit_reports.len(),
        1,
        "expected 1 deduplicated gpu.submit_failed incident, got {pending:?}"
    );
    assert!(
        pending
            .iter()
            .all(|p| p.report.last_milestone != "gpu_failure:runtime.submit_failed"),
        "must not emit redundant runtime.submit_failed after gpu.submit_failed"
    );
    let gpu_err = submit_reports[0]
        .report
        .gpu_error
        .as_ref()
        .expect("structured gpu_error populated on submit_failed");
    assert_eq!(gpu_err.api_call, "IDXGISwapChain::Present");
    assert_eq!(gpu_err.code, -2_005_270_527);
    assert!(
        submit_reports[0]
            .report
            .breadcrumbs
            .iter()
            .any(|b| b.milestone == "gpu_failure:gpu.submit_failed"
                && b.detail.contains("IDXGISwapChain::Present")),
        "emitted GPU incident must preserve original submit error: {:?}",
        submit_reports[0].report.breadcrumbs
    );

    // 2. Benign non-failure Win32 CPU fallback detach (e.g. scene encode fallback on Expose)
    //    must detach for GDI visibility WITHOUT emitting a GpuFailure incident or consuming
    //    the per-process GPU incident slot needed by a later real failure.
    let benign_id = "com.matari.test.win32_gpu_error_order.benign";
    let benign_guard = SessionGuard::begin_in(&dir, sample_info(benign_id));
    let benign_handle = benign_guard.handle();
    let mut benign_ed = open_ed(120, 80, 1.0, EmptyView);
    benign_ed.bind_diagnostics_session(benign_handle.clone());
    benign_ed.allow_cpu_fallback = true;
    benign_ed.presentation.gpu_state = GpuState::NeedsFull;
    benign_ed.test_surface_handle = win32_handle;
    benign_ed.presentation.surface = GpuSurfaceState::Attached;
    benign_ed.enter_cpu_fallback(FallbackCause::Encode(Fallback::Images), 1, "encode: Images");
    benign_ed
        .present_expose()
        .expect("benign Win32 expose fallback must succeed");
    assert!(!benign_ed.gpu_surface_attached());
    assert!(benign_ed.presentation.surface.needs_reattach());

    let benign_snap = benign_handle.snapshot();
    assert!(
        benign_snap
            .breadcrumbs
            .iter()
            .all(|b| !b.milestone.starts_with("gpu_failure:")),
        "benign Win32 CPU fallback detach must not record gpu_failure breadcrumbs: {:?}",
        benign_snap.breadcrumbs
    );
    assert!(
        benign_snap
            .breadcrumbs
            .iter()
            .all(|b| b.milestone != "software_render:runtime.surface_detached"),
        "benign Win32 CPU fallback detach must not record software_render breadcrumb: {:?}",
        benign_snap.breadcrumbs
    );
    let premature: Vec<_> = take_pending_crash_reports_in(&dir, benign_id)
        .into_iter()
        .filter(|p| p.report.kind == ReportKind::GpuFailure)
        .collect();
    assert!(
        premature.is_empty(),
        "benign Win32 CPU fallback detach must not emit a GpuFailure incident"
    );

    // A later real GPU submit error in the same session still emits its GpuFailure incident.
    benign_ed.presentation.surface = GpuSurfaceState::Attached;
    let _ = benign_ed.handle_gpu_submit_error(&submit_err, Instant::now());
    drop(benign_ed);
    drop(benign_guard);
    let after_real: Vec<_> = take_pending_crash_reports_in(&dir, benign_id)
        .into_iter()
        .filter(|p| p.report.kind == ReportKind::GpuFailure)
        .collect();
    assert_eq!(
        after_real
            .iter()
            .filter(|p| p.report.last_milestone == "gpu_failure:gpu.submit_failed")
            .count(),
        1
    );
}

#[test]
fn draw_gpu_frame_needs_full_frame_retries_once_and_bounds_repeat() {
    struct PartialDamageView {
        bridge: Bridge,
    }
    impl View for PartialDamageView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            let v = self.bridge.get_param(0);
            let fill = if v > 0.5 {
                Color::from_rgb8(210, 90, 48)
            } else {
                Color::from_rgb8(48, 120, 210)
            };
            col([block(24.0, 24.0).fill(fill), spacer().h(96.0)]).pad(8.0)
        }
        fn changed(&mut self) -> bool {
            self.bridge.take_dirty()
        }
    }

    let ok_receipt = |viewport| GpuSubmitReceipt {
        backend: GpuActiveBackend::Vulkan,
        hardware_dispatched: true,
        frame_index: 1,
        primitive_count: 1,
        style_count: 1,
        uploaded_bytes: 0,
        viewport,
        command_count: 1,
        draw_calls: 1,
        compute_dispatched: false,
        record_copies: 0,
        atlas_uploads: 0,
        atlas_bytes: 0,
        copied_bytes: 0,
        damage_px: u64::from(viewport[0]) * u64::from(viewport[1]),
        direct: true,
        gpu_ns: None,
        present_outcome: morf_hal_native::PresentOutcome::Shown,
    };

    let bridge = Bridge::new(1, 0);
    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        200,
        120,
        1.0,
        "NeedsFullFrameRetry",
        PartialDamageView {
            bridge: bridge.clone(),
        },
    )
    .expect("open");
    ed.allow_cpu_fallback = true;
    ed.set_present_config(Some(PresentConfig::default()));
    assert!(ed.tick(1.0 / 60.0).expect("initial tick"));

    // Prepare a small partial-damage update without forcing a full frame.
    let prepare_partial_damage = |ed: &mut MorfEditor<PartialDamageView>, v: f32| {
        bridge.set_param(0, v);
        assert!(ed.driver.advance(1.0 / 60.0).is_some());
        ed.renderer.prepare_scaled(
            ed.driver.ui().scene(),
            ed.eff_scale,
            ed.phys_width,
            ed.phys_height,
        );
        ed.presentation.gpu_state = GpuState::Active;
    };

    // 1. NeedsFullFrame on an incremental tile frame runs assemble-and-submit exactly twice:
    //    attempt 0 submits Tiles (clear_color = None), attempt 1 re-encodes and submits Full.
    prepare_partial_damage(&mut ed, 1.0);
    let passes_before = ed.gpu_encoder().encode_passes();
    let mut seen = Vec::new();
    let drew = ed.draw_gpu_frame_with(ed.eff_scale, |_gpu, frame, _recs, _fx| {
        seen.push((
            frame.damage,
            frame.clear_color.is_some(),
            !frame.prims.is_empty(),
        ));
        if seen.len() == 1 {
            Err(GpuSubmitError::Ffi(FfiError::NeedsFullFrame))
        } else {
            Ok(ok_receipt(frame.viewport))
        }
    });
    assert!(drew, "retry with FrameDamage::Full must succeed");
    assert_eq!(
        seen.len(),
        2,
        "NeedsFullFrame must trigger exactly two submit attempts"
    );
    assert!(
        matches!(seen[0].0, FrameDamage::Tiles { .. }) && !seen[0].1,
        "attempt 0 must be incremental tile damage without clear_color: {:?}",
        seen[0]
    );
    assert_eq!(seen[1], (FrameDamage::Full, true, true));
    assert_eq!(ed.gpu_encoder().encode_passes(), passes_before + 2);
    assert!(ed.last_gpu_receipt.is_some_and(|r| r.hardware_dispatched));

    // 2. Repeated NeedsFullFrame must NOT infinite-loop: stops after the single full retry.
    prepare_partial_damage(&mut ed, 0.0);
    let submit_fails_before = ed.fallback_counts().submit_failed;
    let mut repeat_seen = Vec::new();
    let drew_repeat = ed.draw_gpu_frame_with(ed.eff_scale, |_gpu, frame, _recs, _fx| {
        repeat_seen.push(frame.damage);
        Err(GpuSubmitError::Ffi(FfiError::NeedsFullFrame))
    });
    assert!(!drew_repeat, "repeated NeedsFullFrame must report failure");
    assert_eq!(
        repeat_seen.len(),
        2,
        "repeated NeedsFullFrame must terminate after 2 attempts"
    );
    assert!(matches!(repeat_seen[0], FrameDamage::Tiles { .. }));
    assert_eq!(repeat_seen[1], FrameDamage::Full);
    assert_eq!(ed.fallback_counts().submit_failed, submit_fails_before + 1);
    ed.close();
}

#[test]
fn ime_to_logical_rect_scales_by_zoom_and_guards_non_finite() {
    let base = Some((Vec2::new(40.0, 20.0), Size::new(2.0, 16.0)));
    assert_eq!(
        ime_to_logical_rect(base, 1.0),
        Some(morf_os::LogicalRect::new(40.0, 20.0, 2.0, 16.0))
    );
    assert_eq!(
        ime_to_logical_rect(base, 2.0),
        Some(morf_os::LogicalRect::new(80.0, 40.0, 4.0, 32.0))
    );
    assert_eq!(
        ime_to_logical_rect(base, 1.5),
        Some(morf_os::LogicalRect::new(60.0, 30.0, 3.0, 24.0))
    );
    assert_eq!(ime_to_logical_rect(None, 2.0), None);
    assert_eq!(
        ime_to_logical_rect(Some((Vec2::new(f32::NAN, 10.0), Size::new(2.0, 16.0))), 1.0),
        None
    );
}

#[test]
fn editor_sync_frame_os_dedups_scales_and_clears_ime_cursor_rect() {
    use morf::prelude::{A11y, block, col};

    struct ImeView {
        caret: Rc<RefCell<Option<Rect>>>,
    }
    impl View for ImeView {
        fn build(&mut self, ui: &mut Ui) -> morf::El {
            if ui.focused("field")
                && let Some(r) = *self.caret.borrow()
            {
                ui.set_ime_local_rect("field", r);
            }
            col([
                block(160.0, 28.0)
                    .control(A11y::new("Field", "textbox"))
                    .id("field"),
                block(80.0, 28.0)
                    .control(A11y::new("Button", "button"))
                    .id("btn"),
            ])
        }
    }

    // 1. 100% OS DPI (scale = 1.0), 100% -> 200% user UI zoom.
    let caret = Rc::new(RefCell::new(Some(Rect {
        x: 40.0,
        y: 4.0,
        w: 2.0,
        h: 16.0,
    })));
    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        320,
        160,
        1.0,
        "ime-sync-1x",
        ImeView {
            caret: Rc::clone(&caret),
        },
    )
    .expect("open 1x");
    ed.tick(0.016).expect("initial tick");
    assert_eq!(ed.last_ime_rect, None);
    assert_eq!(ed.ime_rect_updates, 0);

    // Focus textbox -> publishes 1x logical caret rect once.
    ed.driver.ui_mut().focus("field");
    ed.driver.mark_dirty();
    ed.tick(0.016).expect("focus tick");
    assert_eq!(
        ed.last_ime_rect,
        Some(morf_os::LogicalRect::new(40.0, 4.0, 2.0, 16.0))
    );
    assert_eq!(ed.ime_rect_updates, 1);

    // Identical caret on subsequent frames is deduplicated (zero OS FFI spam).
    ed.driver.mark_dirty();
    ed.tick(0.016).expect("unchanged tick");
    assert_eq!(ed.ime_rect_updates, 1);

    // Moving caret updates the OS rect once.
    *caret.borrow_mut() = Some(Rect {
        x: 72.0,
        y: 4.0,
        w: 2.0,
        h: 16.0,
    });
    ed.driver.mark_dirty();
    ed.tick(0.016).expect("moved caret tick");
    assert_eq!(
        ed.last_ime_rect,
        Some(morf_os::LogicalRect::new(72.0, 4.0, 2.0, 16.0))
    );
    assert_eq!(ed.ime_rect_updates, 2);

    // 200% user UI zoom (`eff_scale = 2.0`, `zoom = 2.0`) scales UI layout rect into OS logical
    // window points (`2x`).
    ed.set_user_scale_override(Some(2.0));
    ed.tick(0.016).expect("200% zoom tick");
    assert!((ed.eff_scale - 2.0).abs() < 1e-4);
    assert_eq!(
        ed.last_ime_rect,
        Some(morf_os::LogicalRect::new(144.0, 8.0, 4.0, 32.0))
    );
    assert_eq!(ed.ime_rect_updates, 3);

    // OS DPI monitor change (`1.0 -> 2.0`) keeps the logical rect identical, yet MUST re-emit
    // `set_ime_cursor_rect` so DPI-multiplying backends (X11/Win32) update physical coordinates.
    ed.window_mut().push_event(NativeEvent::ScaleChanged(2.0));
    ed.tick(0.016).expect("dpi scale change tick");
    assert!((ed.scale - 2.0).abs() < 1e-6);
    assert_eq!(
        ed.last_ime_rect,
        Some(morf_os::LogicalRect::new(144.0, 8.0, 4.0, 32.0))
    );
    assert_eq!(ed.ime_rect_updates, 4);
    // Subsequent tick at the same DPI is deduplicated again.
    ed.driver.mark_dirty();
    ed.tick(0.016).expect("post-dpi unchanged tick");
    assert_eq!(ed.ime_rect_updates, 4);

    // Blur clears IME cursor rect once and deduplicates subsequent frames.
    ed.driver.ui_mut().blur();
    ed.driver.mark_dirty();
    ed.tick(0.016).expect("blur tick");
    assert_eq!(ed.last_ime_rect, None);
    assert_eq!(ed.ime_rect_updates, 5);
    ed.driver.mark_dirty();
    ed.tick(0.016).expect("still blurred tick");
    assert_eq!(ed.ime_rect_updates, 5);
    ed.close();

    // 2. 200% OS DPI (scale = 2.0, zoom = 1.0, eff_scale = 2.0): LogicalRect stays in logical
    //    window points (`1x` UI coords) because X11/Win32 multiply by OS DPI internally while
    //    Wayland/AppKit consume logical surface/view points directly.
    let caret_hidpi = Rc::new(RefCell::new(Some(Rect {
        x: 40.0,
        y: 4.0,
        w: 2.0,
        h: 16.0,
    })));
    let mut ed_hidpi = MorfEditor::open(
        ParentWindow::Headless,
        320,
        160,
        2.0,
        "ime-sync-hidpi",
        ImeView {
            caret: Rc::clone(&caret_hidpi),
        },
    )
    .expect("open 2x dpi");
    ed_hidpi.tick(0.016).expect("hidpi initial tick");
    ed_hidpi.driver.ui_mut().focus("field");
    ed_hidpi.driver.mark_dirty();
    ed_hidpi.tick(0.016).expect("hidpi focus tick");
    assert!((ed_hidpi.eff_scale - 2.0).abs() < 1e-4);
    assert_eq!(
        ed_hidpi.last_ime_rect,
        Some(morf_os::LogicalRect::new(40.0, 4.0, 2.0, 16.0))
    );
    assert_eq!(ed_hidpi.ime_rect_updates, 1);
    ed_hidpi.close();
}

#[test]
fn poll_events_suspends_ui_probe_while_handle_event_stays_watched() {
    let _diag_lock = lock_unpoison(&DIAG_SESSION_TEST_LOCK);
    use moose_core::diagnostics::{
        HangProbe, ReportKind, SessionGuard, SessionInfo, take_pending_crash_reports_in,
    };
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    struct EmptyView;
    impl View for EmptyView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(120.0, 80.0)
        }
    }

    static NONCE: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "moose-morf-poll-probe-{}-{}",
        std::process::id(),
        NONCE.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp diag dir");
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());

    let sample_info = |id: &str| SessionInfo {
        plugin_id: id.to_owned(),
        plugin_name: id.to_owned(),
        plugin_version: "0.1.0".to_owned(),
        git_sha: "0000000".to_owned(),
        format: moose_core::HostFormat::Standalone,
        host_name: "TestHost".to_owned(),
    };

    // 1. A modal block inside `poll_events` past the probe threshold must report zero
    //    `ui.frame` hangs because `ui_probe` is suspended across OS event polling.
    let poll_id = "com.matari.test.poll_events_probe.modal_poll";
    let poll_guard = SessionGuard::begin_in(&dir, sample_info(poll_id));
    let poll_handle = poll_guard.handle();
    let mut poll_ed = open_ed(120, 80, 1.0, EmptyView);
    poll_ed.bind_diagnostics_session(poll_handle.clone());
    poll_ed.ui_probe = HangProbe::new_for_session("ui.frame", 400, &poll_handle);

    poll_ed
        .tick_with_poll(0.016, |_window, _events| {
            std::thread::sleep(Duration::from_millis(2000));
        })
        .expect("modal poll tick must succeed");
    drop(poll_ed);
    drop(poll_guard);

    let poll_hangs: Vec<_> = take_pending_crash_reports_in(&dir, poll_id)
        .into_iter()
        .filter(|p| p.report.kind == ReportKind::Hang)
        .collect();
    assert!(
        poll_hangs.is_empty(),
        "blocked poll_events must not emit a ui.frame hang report, got {poll_hangs:?}"
    );

    // 2. A block inside `handle_event` after `poll_events` returns MUST still report a
    //    `ui.frame` hang because suspension ends strictly before event dispatch.
    let handle_id = "com.matari.test.poll_events_probe.blocked_handle";
    let handle_guard = SessionGuard::begin_in(&dir, sample_info(handle_id));
    let handle_session = handle_guard.handle();
    let mut handle_ed = open_ed(120, 80, 1.0, EmptyView);
    handle_ed.bind_diagnostics_session(handle_session.clone());
    handle_ed.ui_probe = HangProbe::new_for_session("ui.frame", 400, &handle_session);

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    handle_ed.on_unsolicited_scale_changed(move |_scale, _size| {
        let _ = entered_tx.send(());
        let _ = release_rx.recv_timeout(Duration::from_secs(6));
        true
    });

    let watch_dir = dir.clone();
    let watcher = std::thread::spawn(move || {
        let _ = entered_rx.recv_timeout(Duration::from_secs(2));
        let deadline = Instant::now() + Duration::from_secs(6);
        let mut hangs = Vec::new();
        while Instant::now() < deadline {
            hangs.extend(
                take_pending_crash_reports_in(&watch_dir, handle_id)
                    .into_iter()
                    .filter(|p| p.report.kind == ReportKind::Hang),
            );
            if !hangs.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = release_tx.send(());
        hangs
    });

    handle_ed
        .tick_with_poll(0.016, |_window, events| {
            events.push(NativeEvent::ScaleChanged(2.0));
        })
        .expect("blocked handle_event tick must finish once released");
    let handle_hangs = watcher.join().expect("watcher thread panicked");
    drop(handle_ed);
    drop(handle_guard);

    assert!(
        !handle_hangs.is_empty(),
        "blocked handle_event must still emit a ui.frame hang report"
    );
    assert_eq!(handle_hangs[0].report.last_milestone, "hang:ui.frame");
}

#[test]
fn benign_win32_detach_skips_software_render_and_display_info_overwrite() {
    let _diag_lock = lock_unpoison(&DIAG_SESSION_TEST_LOCK);
    use moose_core::diagnostics::{SessionGuard, SessionInfo};
    use std::sync::atomic::{AtomicU64, Ordering};

    struct EmptyView;
    impl View for EmptyView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(120.0, 80.0)
        }
    }

    static NONCE: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "moose-morf-benign-detach-{}-{}",
        std::process::id(),
        NONCE.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp diag dir");
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());

    let sample_info = |id: &str| SessionInfo {
        plugin_id: id.to_owned(),
        plugin_name: id.to_owned(),
        plugin_version: "0.1.0".to_owned(),
        git_sha: "0000000".to_owned(),
        format: moose_core::HostFormat::Standalone,
        host_name: "TestHost".to_owned(),
    };
    let win32_handle = Some(RawSurfaceHandle::Win32 {
        hinstance: 1,
        hwnd: 2,
    });

    // 1. Benign recoverable per-frame fallback (`failure_reason == None`, `!gpu_force_cpu`):
    //    detaches the Win32 swapchain for GDI visibility and schedules reattach, WITHOUT
    //    overwriting display info to `"Software"` or recording `software_render`.
    let benign_id = "com.matari.test.benign_detach.transient";
    let benign_guard = SessionGuard::begin_in(&dir, sample_info(benign_id));
    let benign_handle = benign_guard.handle();
    benign_handle.record_display_info("BitBltDiscard", 60, 100);
    let mut benign_ed = open_ed(120, 80, 1.0, EmptyView);
    benign_ed.bind_diagnostics_session(benign_handle.clone());
    benign_ed.test_surface_handle = win32_handle;
    benign_ed.presentation.surface = GpuSurfaceState::Attached;
    benign_ed.presentation.gpu_state = GpuState::NeedsFull;
    benign_ed.enter_cpu_fallback(FallbackCause::Encode(Fallback::Images), 1, "encode: Images");
    benign_ed
        .present_expose()
        .expect("benign expose fallback must succeed");

    assert!(!benign_ed.gpu_surface_attached());
    assert!(benign_ed.presentation.surface.needs_reattach());
    let benign_snap = benign_handle.snapshot();
    assert_eq!(
        benign_snap.swapchain_mode, "BitBltDiscard",
        "benign None detach must not overwrite display info to Software"
    );
    assert!(
        benign_snap
            .breadcrumbs
            .iter()
            .all(|b| b.milestone != "software_render:runtime.surface_detached"),
        "benign None detach must not record software_render breadcrumb: {:?}",
        benign_snap.breadcrumbs
    );
    assert!(
        benign_snap
            .breadcrumbs
            .iter()
            // Tests running beside this one can leave their own `gpu_failure` breadcrumbs here.
            .all(|b| b.milestone != "gpu_failure:gpu.surface_detached"),
        "benign None detach must not record gpu_failure breadcrumb: {:?}",
        benign_snap.breadcrumbs
    );
    drop(benign_ed);
    drop(benign_guard);

    // 2. Permanent CPU-forced detach (`failure_reason == None`, `gpu_force_cpu == true`):
    //    MUST still overwrite display info to `"Software"` and record `software_render`.
    let forced_id = "com.matari.test.benign_detach.force_cpu";
    let forced_guard = SessionGuard::begin_in(&dir, sample_info(forced_id));
    let forced_handle = forced_guard.handle();
    forced_handle.record_display_info("BitBltDiscard", 60, 100);
    let mut forced_ed = open_ed(120, 80, 1.0, EmptyView);
    forced_ed.bind_diagnostics_session(forced_handle.clone());
    forced_ed.test_surface_handle = win32_handle;
    forced_ed.presentation.surface = GpuSurfaceState::Attached;
    forced_ed.presentation.gpu_state = GpuState::ForcedCpu;
    forced_ed.detach_gpu_surface_for_cpu_fallback(None);

    assert!(!forced_ed.gpu_surface_attached());
    let forced_snap = forced_handle.snapshot();
    assert_eq!(
        forced_snap.swapchain_mode, "Software",
        "gpu_force_cpu detach must record Software display info"
    );
    assert!(
        forced_snap
            .breadcrumbs
            .iter()
            .any(|b| b.milestone == "software_render:runtime.surface_detached"),
        "gpu_force_cpu detach must record software_render breadcrumb: {:?}",
        forced_snap.breadcrumbs
    );
    drop(forced_ed);
    drop(forced_guard);

    // 3. Real GPU failure detach (`failure_reason == Some(reason)`):
    //    MUST record `gpu_failure`, overwrite display info to `"Software"`, and record
    //    `software_render` with the failure detail.
    let fail_id = "com.matari.test.benign_detach.failure";
    let fail_guard = SessionGuard::begin_in(&dir, sample_info(fail_id));
    let fail_handle = fail_guard.handle();
    fail_handle.record_display_info("FlipDiscard", 120, 100);
    let mut fail_ed = open_ed(120, 80, 1.0, EmptyView);
    fail_ed.bind_diagnostics_session(fail_handle.clone());
    fail_ed.test_surface_handle = win32_handle;
    fail_ed.presentation.surface = GpuSurfaceState::Attached;
    fail_ed.presentation.gpu_state = GpuState::NeedsFull;
    fail_ed.detach_gpu_surface_for_cpu_fallback(Some("swapchain present failed"));

    assert!(!fail_ed.gpu_surface_attached());
    let fail_snap = fail_handle.snapshot();
    assert_eq!(
        fail_snap.swapchain_mode, "Software",
        "failure detach must record Software display info"
    );
    assert!(
        fail_snap
            .breadcrumbs
            .iter()
            .any(|b| b.milestone == "gpu_failure:gpu.surface_detached"
                && b.detail.contains("swapchain present failed")),
        "failure detach must record gpu_failure breadcrumb: {:?}",
        fail_snap.breadcrumbs
    );
    assert!(
        fail_snap.breadcrumbs.iter().any(|b| b.milestone
            == "software_render:runtime.surface_detached"
            && b.detail.contains("swapchain present failed")),
        "failure detach must record software_render breadcrumb: {:?}",
        fail_snap.breadcrumbs
    );
    drop(fail_ed);
    drop(fail_guard);
}

#[test]
fn zero_size_viewport_returns_early_without_detaching_gpu_surface() {
    struct EmptyView;
    impl View for EmptyView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(120.0, 80.0)
        }
    }

    let mut ed = open_ed(120, 80, 1.0, EmptyView);
    ed.test_surface_handle = Some(RawSurfaceHandle::Win32 {
        hinstance: 1,
        hwnd: 2,
    });
    ed.presentation.surface = GpuSurfaceState::Attached;
    ed.presentation.gpu_state = GpuState::Active;
    ed.phys_width = 0;
    ed.phys_height = 0;

    ed.present_expose()
        .expect("zero-size present_expose must return Ok(())");
    assert!(
        ed.gpu_surface_attached(),
        "zero-size present_expose must not detach a healthy swapchain"
    );
    assert!(
        ed.presentation.needs_full_gpu_frame(),
        "zero-size present_expose must schedule a full frame once non-zero"
    );

    ed.presentation.gpu_state = GpuState::Active;
    ed.driver.mark_dirty();
    let presented = ed
        .tick(0.016)
        .expect("zero-size tick must return Ok(false) without PresentFailed");
    assert!(!presented);
    assert!(
        ed.gpu_surface_attached(),
        "zero-size tick must not detach a healthy swapchain"
    );
    assert!(
        ed.presentation.needs_full_gpu_frame(),
        "zero-size tick must schedule a full frame once non-zero"
    );
    ed.close();
}

#[test]
fn color_ramps_fallback_fingerprint_includes_push_layer_gradient_mask() {
    use morf::geometry::Point;
    use morf::geometry::vector::{ColorStop, Gradient, Paint};

    let make_scene = |end_rgba: [f32; 4]| {
        let mask = Paint::Gradient(Gradient::Linear {
            start: Point::new(0.0, 0.0),
            end: Point::new(100.0, 0.0),
            stops: vec![
                ColorStop {
                    offset: 0.0,
                    rgba: [1.0, 1.0, 1.0, 1.0],
                },
                ColorStop {
                    offset: 1.0,
                    rgba: end_rgba,
                },
            ]
            .into(),
        });
        morf::ResolvedScene {
            commands: vec![
                morf::PaintCmd::PushLayer {
                    bounds: morf::Rect {
                        x: 0.0,
                        y: 0.0,
                        w: 100.0,
                        h: 100.0,
                    },
                    opacity: 1.0,
                    blend: morf::BlendMode::SrcOver,
                    mask: Some(mask),
                    effects: morf::EffectChain::default(),
                },
                morf::PaintCmd::PopLayer,
            ],
            node_count: 1,
            keyed: Vec::new(),
            groups: Vec::new(),
        }
    };

    let scene_a = make_scene([1.0, 1.0, 1.0, 0.0]);
    let scene_b = make_scene([0.2, 0.4, 0.6, 0.5]);
    assert_ne!(
        fallback_fingerprint(&scene_a, crate::gpu_encode::Fallback::ColorRamps),
        fallback_fingerprint(&scene_b, crate::gpu_encode::Fallback::ColorRamps),
        "PushLayer gradient mask stop changes must invalidate Fallback::ColorRamps fingerprint"
    );
}

#[test]
fn stationary_modifier_keys_and_focus_loss_sync_driver_mods() {
    struct StationaryModsView {
        animate: bool,
        seen_mods: Vec<Mods>,
        clicks: u32,
    }
    impl View for StationaryModsView {
        fn build(&mut self, ui: &mut Ui) -> morf::El {
            self.seen_mods.push(ui.mods());
            let _ = ui.hovered("knob");
            if ui.clicked("knob") {
                self.clicks += 1;
            }
            block(200.0, 120.0).id("knob")
        }
        fn wants_frame(&self) -> bool {
            self.animate
        }
        fn hover_only_on_target_change(&self, _ui: &Ui) -> bool {
            true
        }
    }

    let mut ed = open_ed(
        200,
        120,
        1.0,
        StationaryModsView {
            animate: false,
            seen_mods: Vec::new(),
            clicks: 0,
        },
    );
    let _ = ed.tick(1.0 / 60.0).expect("init tick");

    // Hover at (60, 60) with no modifiers.
    ed.handle_event(NativeEvent::PointerMove(60.0, 60.0, NativeMods::default()))
        .expect("hover");
    let _ = ed.tick(1.0 / 60.0).expect("hover tick");
    assert_eq!(ed.driver().ui().mods(), Mods::default());

    let ctrl_native = NativeMods {
        ctrl: true,
        ..NativeMods::default()
    };
    let ctrl = Mods {
        ctrl: true,
        ..Mods::default()
    };

    // 1. Pure modifier KeyDown (`NativeKey::Unknown(VK_CONTROL)`) without moving the mouse.
    ed.driver_mut().view_mut().seen_mods.clear();
    ed.handle_event(NativeEvent::KeyDown {
        key: NativeKey::Unknown(0x11),
        code: None,
        text: String::new(),
        mods: ctrl_native,
        repeat: false,
    })
    .expect("ctrl down");
    let _ = ed.tick(1.0 / 60.0).expect("ctrl down tick");
    assert_eq!(ed.driver().ui().mods(), ctrl);
    assert_eq!(
        ed.driver().view().seen_mods.last(),
        Some(&ctrl),
        "stationary pure-modifier KeyDown must reach the view without mouse motion"
    );
    assert_eq!(ed.driver().view().clicks, 0, "no spurious click");

    // 2. Pure modifier KeyUp without moving the mouse must clear Ctrl immediately.
    ed.driver_mut().view_mut().seen_mods.clear();
    ed.handle_event(NativeEvent::KeyUp {
        key: NativeKey::Unknown(0x11),
        code: None,
        mods: NativeMods::default(),
    })
    .expect("ctrl up");
    let _ = ed.tick(1.0 / 60.0).expect("ctrl up tick");
    assert_eq!(ed.driver().ui().mods(), Mods::default());
    assert_eq!(
        ed.driver().view().seen_mods.last(),
        Some(&Mods::default()),
        "stationary pure-modifier KeyUp must clear mods in the view without mouse motion"
    );

    // 3. Pure modifier KeyPassed (unclaimed modifier key path on X11/Win32/Wayland/macOS).
    ed.driver_mut().view_mut().seen_mods.clear();
    ed.handle_event(NativeEvent::KeyPassed {
        key: NativeKey::Unknown(0xFFE3),
        mods: ctrl_native,
        pressed: true,
        xkb: None,
    })
    .expect("ctrl passed down");
    let _ = ed.tick(1.0 / 60.0).expect("ctrl passed down tick");
    assert_eq!(ed.driver().ui().mods(), ctrl);
    assert_eq!(
        ed.driver().view().seen_mods.last(),
        Some(&ctrl),
        "stationary modifier KeyPassed(pressed=true) must deliver mods to view"
    );

    // 4. Focus loss while Ctrl is held must clear mods cleanly (never leave Ctrl stuck).
    ed.driver_mut().view_mut().seen_mods.clear();
    ed.handle_event(NativeEvent::FocusChanged(false))
        .expect("focus lost");
    let _ = ed.tick(1.0 / 60.0).expect("focus lost tick");
    assert_eq!(
        ed.driver().ui().mods(),
        Mods::default(),
        "FocusChanged(false) must clear driver ui.mods()"
    );
    assert_eq!(ed.input.mods, Mods::default());
    assert_eq!(
        ed.driver().view().seen_mods.last(),
        Some(&Mods::default()),
        "view must observe cleared mods after FocusChanged(false)"
    );

    // 5. Mid-drag stationary modifier toggle + external FocusChanged(false) preserves buttons
    //    and clears stuck modifiers cleanly.
    ed.handle_event(NativeEvent::PointerDown(
        NativeButton::Primary,
        60.0,
        60.0,
        NativeMods::default(),
    ))
    .expect("drag down");
    let _ = ed.tick(1.0 / 60.0).expect("drag down tick");
    ed.handle_event(NativeEvent::KeyPassed {
        key: NativeKey::Unknown(0x11),
        mods: ctrl_native,
        pressed: true,
        xkb: None,
    })
    .expect("drag ctrl down");
    let _ = ed.tick(1.0 / 60.0).expect("drag ctrl tick");
    assert_eq!(ed.driver().ui().mods(), ctrl);
    assert!(!ed.input.buttons.is_empty());

    ed.handle_event(NativeEvent::FocusChanged(false))
        .expect("mid-drag focus lost");
    let _ = ed.tick(1.0 / 60.0).expect("mid-drag focus lost tick");
    assert!(
        !ed.input.buttons.is_empty(),
        "mid-drag FocusChanged(false) must still keep held pointer buttons"
    );
    assert_eq!(
        ed.driver().ui().mods(),
        Mods::default(),
        "mid-drag FocusChanged(false) must clear stuck modifiers in driver"
    );

    // Release drag, hold Ctrl again, then PointerLeave without focus/buttons must clear Ctrl.
    ed.handle_event(NativeEvent::PointerUp(
        NativeButton::Primary,
        60.0,
        60.0,
        NativeMods::default(),
    ))
    .expect("drag up");
    let _ = ed.tick(1.0 / 60.0).expect("drag up tick");
    ed.handle_event(NativeEvent::KeyPassed {
        key: NativeKey::Unknown(0x11),
        mods: ctrl_native,
        pressed: true,
        xkb: None,
    })
    .expect("ctrl before leave");
    let _ = ed.tick(1.0 / 60.0).expect("ctrl before leave tick");
    assert_eq!(ed.driver().ui().mods(), ctrl);
    ed.handle_event(NativeEvent::PointerLeave)
        .expect("pointer leave");
    let _ = ed.tick(1.0 / 60.0).expect("pointer leave tick");
    assert_eq!(
        ed.driver().ui().mods(),
        Mods::default(),
        "PointerLeave without held buttons or keyboard focus must clear modifiers"
    );
    assert_eq!(ed.input.mods, Mods::default());

    ed.close();
}

#[test]
fn cpu_fallback_detaches_win32_metal_and_wayland_surfaces_without_freezing_wayland() {
    struct SolidView;
    impl View for SolidView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(120.0, 80.0).fill(Color::from_rgb8(42, 130, 210))
        }
    }

    // Win32, Metal, and Wayland all detach on CPU fallback and schedule clean re-attach.
    for handle in [
        RawSurfaceHandle::Win32 {
            hinstance: 1,
            hwnd: 2,
        },
        RawSurfaceHandle::Metal { ns_view: 3 },
        RawSurfaceHandle::Wayland {
            display: 4,
            surface: 5,
        },
    ] {
        let mut ed = open_ed(120, 80, 1.0, SolidView);
        ed.allow_cpu_fallback = true;
        ed.test_surface_handle = Some(handle);
        ed.presentation.surface = GpuSurfaceState::Attached;
        ed.presentation.gpu_state = GpuState::NeedsFull;
        ed.enter_cpu_fallback(FallbackCause::Encode(Fallback::Images), 1, "encode: Images");
        ed.present_expose()
            .expect("CPU fallback expose must detach and present");
        assert!(
            !ed.gpu_surface_attached(),
            "handle {handle:?} must detach before present_cpu"
        );
        assert!(
            ed.presentation.surface.needs_reattach(),
            "handle {handle:?} must mark gpu_surface_needs_reattach"
        );
        assert!(
            ed.pixmap().data().iter().any(|&b| b != 0),
            "handle {handle:?} must actually present CPU pixels instead of freezing"
        );
        ed.close();
    }

    // Xlib stays attached because X11 CPU blits do not conflict with an attached handle.
    let mut xlib_ed = open_ed(120, 80, 1.0, SolidView);
    xlib_ed.test_surface_handle = Some(RawSurfaceHandle::Xlib {
        display: 1,
        window: 2,
    });
    xlib_ed.presentation.surface = GpuSurfaceState::Attached;
    xlib_ed.detach_gpu_surface_for_cpu_fallback(None);
    assert!(xlib_ed.gpu_surface_attached());
    xlib_ed.close();
}

#[test]
fn transient_initial_attach_covers_vulkan_and_d3d11_and_secondary_atlas_oom_steps_down() {
    // Vulkan transient attach codes
    for result in [-3, -1_000_000_000, -1_000_000_001, -1_000_001_004] {
        assert!(
            is_transient_initial_surface_attach_error(&FfiError::Vulkan {
                call: "vkCreateSwapchainKHR",
                result,
            }),
            "Vulkan result {result} must arm initial attach retry"
        );
    }
    // D3D11/DXGI transient attach HRESULTs
    for hr in [0x887A_0001u32, 0x887A_0005, 0x887A_0007] {
        assert!(
            is_transient_initial_surface_attach_error(&FfiError::D3d11 {
                call: "CreateSwapChainForHwnd",
                hresult: hr as i32,
            }),
            "D3D11 HRESULT 0x{hr:08X} must arm initial attach retry"
        );
    }

    // Startup atlas registration registers ONLY core atlases (`GLYPH_CURVES`, `COLOR_RAMP`),
    // deferring `IMAGES` (16 MiB) and `SHADER_DATA` (4 MiB) until first actual upload.
    let mut startup_seen: Vec<AtlasTextureId> = Vec::new();
    let initial_side = register_default_atlases_with(None, |desc| {
        startup_seen.push(desc.id);
        Ok(())
    })
    .expect("core startup atlases must register");
    assert_eq!(initial_side, crate::images::INITIAL_IMAGE_TEXTURE_SIDE);
    assert_eq!(
        startup_seen,
        vec![AtlasTextureId::GLYPH_CURVES, AtlasTextureId::COLOR_RAMP],
        "startup must defer IMAGES and SHADER_DATA atlases until first use"
    );

    // Lazy IMAGES registration starts at 2048 without storage and steps down to 1024 on OOM.
    let mut seen: Vec<(AtlasTextureId, u32, bool)> = Vec::new();
    let side = register_images_atlas_with(initial_side, false, |desc| {
        seen.push((desc.id, desc.width, desc.storage));
        if desc.width == 2048 {
            return Err(FfiError::OutOfMemory("images oom at 2048"));
        }
        Ok(())
    })
    .expect("lazy IMAGES OOM must step down to 1024");
    assert_eq!(side, crate::images::MIN_IMAGE_TEXTURE_SIDE);
    assert!(
        seen.iter().all(|(_, _, storage)| !storage),
        "lazy IMAGES atlas must not request storage/UAV usage before compute needs it"
    );
    assert_eq!(
        seen.iter().map(|(_, w, _)| *w).collect::<Vec<_>>(),
        vec![2048, 1024]
    );
}

#[test]
fn lazy_image_atlas_starts_at_2048_and_grows_on_demand_for_large_images() {
    struct LargeImageView {
        img: morf::Image,
    }
    impl View for LargeImageView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            morf::prelude::image(self.img.clone())
                .nine_slice([4.0; 4])
                .size(120.0, 80.0)
        }
    }
    // 3000x32 nine-slice image exceeds the 2048 initial atlas but fits in 4096.
    let wide = morf::Image::from_rgba(3000, 32, vec![180u8; 3000 * 32 * 4]).expect("wide");
    let mut ed = open_ed(120, 80, 1.0, LargeImageView { img: wide });
    assert_eq!(
        ed.gpu_encoder().images().side(),
        crate::images::INITIAL_IMAGE_TEXTURE_SIDE,
        "editor must open with 2048 initial image atlas, not 8192"
    );
    if ed.gpu_backend() == GpuActiveBackend::ParallelCpu {
        // silent-skip-ok: no hardware GPU adapter on this host.
        ed.close();
        return;
    }
    ed.set_present_config(Some(PresentConfig::default()));
    assert!(ed.tick(1.0 / 60.0).expect("grow tick"));
    assert_eq!(
        ed.gpu_encoder().images().side(),
        4096,
        "overflowing 2048 atlas must grow lazily to 4096 and keep GPU rendering"
    );
    assert_eq!(ed.fallback_counts().encode[Fallback::Images.index()], 0);
    assert!(ed.last_gpu_receipt().is_some_and(|r| r.hardware_dispatched));
    ed.close();
}

#[test]
fn handle_host_key_accepts_windows_altgr_characters_and_blocks_plain_ctrl() {
    let mut ed = open_ed(320, 96, 1.0, TextEditView::default());
    let r = ed
        .driver()
        .ui()
        .rect("preset_name")
        .expect("text_input rect");
    assert!(click(&mut ed, r.x + r.w * 0.5, r.y + r.h * 0.5));

    let altgr = moose_core::HostKeyModifiers {
        shift: false,
        ctrl: true,
        alt: true,
        command: false,
    };
    for ch in ['@', '€', '{', '['] {
        assert!(
            ed.handle_host_key(moose_core::HostKeyEvent {
                character: Some(ch),
                virtual_key: None,
                modifiers: altgr,
                pressed: true,
            }),
            "AltGr character {ch:?} must be claimed when a text field is focused"
        );
    }
    let _ = ed.tick(0.016).expect("altgr tick");
    assert_eq!(
        ed.driver().view().value.as_str(),
        "@€{[",
        "AltGr characters must be delivered to text input"
    );

    // Plain Ctrl+q (without Alt) must NOT type 'q' into the text field.
    let plain_ctrl = moose_core::HostKeyModifiers {
        shift: false,
        ctrl: true,
        alt: false,
        command: false,
    };
    let _ = ed.handle_host_key(moose_core::HostKeyEvent {
        character: Some('q'),
        virtual_key: None,
        modifiers: plain_ctrl,
        pressed: true,
    });
    let _ = ed.tick(0.016).expect("ctrl tick");
    assert_eq!(ed.driver().view().value.as_str(), "@€{[");
    ed.close();
}

#[test]
fn handle_host_key_and_native_paste_support_vst3_kcommand_ascii_control_and_shift_insert() {
    let mut ed = open_ed(320, 96, 1.0, TextEditView::default());
    let r = ed
        .driver()
        .ui()
        .rect("preset_name")
        .expect("text_input rect");

    // Unfocused Shift+Insert must NOT be claimed (passes through to DAW).
    let shift_host = moose_core::HostKeyModifiers {
        shift: true,
        ..moose_core::HostKeyModifiers::default()
    };
    assert!(
        !ed.handle_host_key(moose_core::HostKeyEvent {
            character: None,
            virtual_key: Some(moose_core::HostVirtualKey::Insert),
            modifiers: shift_host,
            pressed: true,
        }),
        "unfocused Shift+Insert must stay unclaimed"
    );

    assert!(click(&mut ed, r.x + r.w * 0.5, r.y + r.h * 0.5));

    // 1. Some Windows VST3 hosts send Ctrl+V as `kCommandKey` (`command=true, ctrl=false`) + 0x16.
    let kcommand = moose_core::HostKeyModifiers {
        command: true,
        ..moose_core::HostKeyModifiers::default()
    };
    ed.window_mut().clipboard_set("LIVE-");
    assert!(
        ed.handle_host_key(moose_core::HostKeyEvent {
            character: Some('\u{0016}'),
            virtual_key: None,
            modifiers: kcommand,
            pressed: true,
        }),
        "VST3 kCommandKey + 0x16 must be claimed and decoded as Ctrl/Cmd+V"
    );
    assert!(ed.tick(0.016).expect("kcommand 0x16 paste tick"));
    assert_eq!(ed.driver().view().value.as_str(), "LIVE-");

    // 2. VST3 `kCommandKey` + printable `'v'` also pastes cleanly.
    ed.window_mut().clipboard_set("KEY-");
    assert!(ed.handle_host_key(moose_core::HostKeyEvent {
        character: Some('v'),
        virtual_key: None,
        modifiers: kcommand,
        pressed: true,
    }));
    assert!(ed.tick(0.016).expect("kcommand 'v' paste tick"));
    assert_eq!(ed.driver().view().value.as_str(), "LIVE-KEY-");

    // 3. VST3 `kCommandKey` + 0x03 (`Ctrl+C`) copies the focused field back to clipboard.
    ed.window_mut().clipboard_set("");
    assert!(ed.handle_host_key(moose_core::HostKeyEvent {
        character: Some('\u{0003}'),
        virtual_key: None,
        modifiers: kcommand,
        pressed: true,
    }));
    let _ = ed.tick(0.016).expect("kcommand 0x03 copy tick");
    assert_eq!(
        ed.window().clipboard_get().as_deref(),
        Some("LIVE-KEY-"),
        "VST3 kCommandKey + 0x03 must copy focused text"
    );

    // 4. Host-dispatched Shift+Insert pastes clipboard.
    ed.window_mut().clipboard_set("HOST-");
    assert!(ed.handle_host_key(moose_core::HostKeyEvent {
        character: None,
        virtual_key: Some(moose_core::HostVirtualKey::Insert),
        modifiers: shift_host,
        pressed: true,
    }));
    assert!(ed.tick(0.016).expect("host Shift+Insert paste tick"));
    assert_eq!(ed.driver().view().value.as_str(), "LIVE-KEY-HOST-");

    // 5. Native `KeyDown` Shift+Insert pastes clipboard too.
    ed.window_mut().clipboard_set("OK");
    let shift_native = NativeMods {
        shift: true,
        ..NativeMods::default()
    };
    key_down(&mut ed, NativeKey::Insert, "", shift_native);
    assert!(ed.tick(0.016).expect("native Shift+Insert paste tick"));
    assert_eq!(ed.driver().view().value.as_str(), "LIVE-KEY-HOST-OK");

    // 6. On non-macOS, VST3 `kCommandKey` folds into `Mods::ctrl` so `ctrl_only` shortcuts match.
    let mapped = host_key_mods(kcommand);
    if cfg!(target_os = "macos") {
        assert!(mapped.meta && !mapped.ctrl && mapped.command());
    } else {
        assert!(mapped.ctrl && !mapped.meta && mapped.command());
    }
    ed.close();
}

#[test]
fn wayland_set_visible_detaches_on_hide_and_arms_reattach_on_show() {
    struct EmptyView;
    impl View for EmptyView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(120.0, 80.0)
        }
    }
    let mut ed = open_ed(120, 80, 1.0, EmptyView);
    ed.test_surface_handle = Some(RawSurfaceHandle::Wayland {
        display: 11,
        surface: 22,
    });
    ed.presentation.surface = GpuSurfaceState::Attached;
    ed.presentation.gpu_state = GpuState::NeedsFull;

    ed.set_visible(false);
    assert!(
        !ed.gpu_surface_attached(),
        "hiding a Wayland window must detach its live GPU surface"
    );
    assert!(ed.presentation.surface.needs_reattach());

    ed.presentation.clear_reattach_schedule();
    ed.set_visible(true);
    assert!(
        ed.presentation.surface.needs_reattach(),
        "showing a Wayland window must arm GPU surface reattach"
    );
    assert!(ed.presentation.needs_full_gpu_frame());
    ed.close();
}

#[test]
fn benign_reattach_only_counts_failed_attempts_and_initial_device_failure_arms_retry() {
    struct EmptyView;
    impl View for EmptyView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(120.0, 80.0)
        }
    }

    // 1. Repeated benign CPU-fallback detach/reattach cycles must NOT burn
    //    `gpu_reattach_attempts` or kill GPU rendering after 3 cycles.
    let mut ed = open_ed(120, 80, 1.0, EmptyView);
    ed.test_surface_handle = Some(RawSurfaceHandle::Win32 {
        hinstance: 1,
        hwnd: 2,
    });
    for _ in 0..6 {
        ed.presentation.surface = GpuSurfaceState::Attached;
        ed.detach_gpu_surface_for_cpu_fallback(None);
        assert!(!ed.gpu_surface_attached());
        assert!(ed.presentation.surface.needs_reattach());
        ed.presentation.on_surface_attached();
    }
    assert_eq!(ed.presentation.surface.failed_attempts(), 0);
    assert!(!ed.gpu_forced_cpu_mode());
    ed.close();

    // 2. When a hardware adapter exists but initial device creation transiently returns
    //    ParallelCpu (without user force-CPU or tripped sentinel), editor marks InitFailed
    //    and does NOT permanently force CPU mode.
    let hw_probe = AdapterProbeInfo {
        backend: "vulkan",
        has_hw_adapter: true,
        fingerprint: DriverFingerprint {
            backend: "vulkan".to_owned(),
            vendor_id: 0x10de,
            device_id: 0x2684,
            driver_version: "560.35-v2".to_owned(),
        },
    };
    let ed2 = MorfEditor::open_with_gpu_probe_for_test(
        120,
        80,
        1.0,
        false,
        hw_probe,
        || GpuPresenter::probe_with_filter(&FORCE_CPU_FILTER),
        EmptyView,
    )
    .expect("open transient init failure");
    assert_eq!(ed2.gpu_init_status(), GpuInitStatus::InitFailed);
    assert!(!ed2.gpu_forced_cpu_mode());
    ed2.close();
}

#[test]
fn recoverable_oom_and_transient_submit_errors_preserve_or_reupload_dirty_resources() {
    use morf::geometry::Point;
    use morf::geometry::vector::{ColorStop, Gradient};

    struct ImageAndRampView {
        img: morf::Image,
    }
    impl View for ImageAndRampView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            let ramp = Gradient::Linear {
                start: Point::new(0.0, 0.0),
                end: Point::new(48.0, 0.0),
                stops: vec![
                    ColorStop {
                        offset: 0.0,
                        rgba: [1.0, 0.2, 0.1, 1.0],
                    },
                    ColorStop {
                        offset: 0.5,
                        rgba: [0.2, 0.9, 0.3, 1.0],
                    },
                    ColorStop {
                        offset: 1.0,
                        rgba: [0.1, 0.4, 1.0, 1.0],
                    },
                ]
                .into(),
            };
            col([
                morf::prelude::image(self.img.clone()).size(48.0, 32.0),
                block(48.0, 24.0).fill_gradient(ramp),
            ])
        }
    }

    let img = morf::Image::from_rgba(48, 32, vec![200u8; 48 * 32 * 4]).expect("img");
    let mut ed = open_ed(160, 80, 1.0, ImageAndRampView { img });
    if ed.gpu_backend() == GpuActiveBackend::ParallelCpu {
        // silent-skip-ok: requires hardware GPU backend to test surviving-device recovery.
        ed.close();
        return;
    }

    // 1. Synchronous SwapchainOutOfDate (RebuildSwapchain) resets encoder GPU caches so
    //    both synchronous and delayed async failures cleanly re-stage uploads on recovery.
    let epoch_0 = ed.atlas.images.generation();
    assert!(!ed.draw_gpu_frame_with(1.0, |_, _, _, _| {
        Err(GpuSubmitError::Ffi(FfiError::Vulkan {
            call: "vkAcquireNextImageKHR",
            result: -1_000_001_004,
        }))
    }));
    assert!(ed.presentation.needs_full_gpu_frame());
    assert!(ed.atlas.images.generation() > epoch_0);
    assert!(
        ed.gpu_encoder.images().is_empty(),
        "RebuildSwapchain must reset encoder GPU caches so recovery re-uploads cleanly"
    );
    assert!(ed.encode_gpu(1.0, [160, 80], None).is_some());
    assert!(
        ed.gpu_encoder.images().pending_bytes() > 0,
        "recovery encode after RebuildSwapchain must re-stage image uploads"
    );
    assert!(
        !ed.gpu_encoder.ramp_atlas().dirty_rows().is_empty(),
        "recovery encode after RebuildSwapchain must re-stage color-ramp uploads"
    );

    // 2. Synchronous OutOfMemory resets GPU encoder caches on the surviving device so
    //    recovery re-uploads cleanly under memory pressure without losing images/ramps.
    ed.gpu.record_submit_success();
    let epoch_before = ed.atlas.images.generation();
    let ok = ed.draw_gpu_frame_with(1.0, |_, _, _, _| {
        Err(GpuSubmitError::Ffi(FfiError::OutOfMemory(
            "command buffer out of memory",
        )))
    });
    assert!(!ok);
    assert!(matches!(
        ed.presentation.gpu_state,
        GpuState::CpuFallback {
            cause: FallbackCause::SubmitFailed,
            ..
        }
    ));
    assert!(ed.presentation.needs_full_gpu_frame());
    assert!(ed.atlas.images.generation() > epoch_before);
    assert!(
        ed.gpu_encoder.images().is_empty(),
        "ShrinkCachesAndRetry must reset encoder GPU caches so the next frame re-uploads"
    );

    // 3. Let a frame succeed so encoder dirty trackers are cleared (simulating async frame N
    //    returning Ok before completing with an error on the GPU).
    ed.gpu.record_submit_success();
    let ok = ed.draw_gpu_frame_with(1.0, |gpu, frame, recs, fx| {
        gpu.submit_frame_full(frame, recs, fx)
    });
    assert!(ok);
    assert!(!ed.gpu_encoder.images().is_empty());
    assert_eq!(ed.gpu_encoder.images().pending_bytes(), 0);
    assert!(ed.gpu_encoder.ramp_atlas().dirty_rows().is_empty());

    // 4. Frame N+1 surfaces a recoverable Transient error (e.g. Metal NotPermitted/Timeout)
    //    on the surviving device: encoder caches must reset so the recovery frame re-uploads
    //    glyphs/images/ramps instead of leaving them missing in VRAM.
    let epoch_mid = ed.atlas.images.generation();
    let transient = GpuSubmitError::Ffi(FfiError::Backend("Metal command buffer transient error"));
    let action = ed.handle_gpu_submit_error(&transient, Instant::now());
    assert_eq!(action, GpuRecoveryAction::RetryAfterBackoff);
    assert!(!ed.gpu_forced_cpu_mode());
    assert!(matches!(
        ed.presentation.gpu_state,
        GpuState::CpuFallback {
            cause: FallbackCause::SubmitFailed,
            ..
        }
    ));
    assert!(ed.presentation.needs_full_gpu_frame());
    assert!(ed.atlas.images.generation() > epoch_mid);
    assert!(
        ed.gpu_encoder.images().is_empty(),
        "RetryAfterBackoff must reset encoder GPU caches for clean re-upload on resume"
    );

    // Re-encoding after recovery re-stages image and color-ramp uploads for the surviving device.
    assert!(ed.encode_gpu(1.0, [160, 80], None).is_some());
    assert!(
        ed.gpu_encoder.images().pending_bytes() > 0,
        "recovery encode after reset_gpu_resources must re-stage image uploads"
    );
    assert!(
        !ed.gpu_encoder.ramp_atlas().dirty_rows().is_empty(),
        "recovery encode after reset_gpu_resources must re-stage color-ramp uploads"
    );
    ed.close();
}

#[test]
fn numeric_spinbutton_accepts_shifted_oem_text_and_rejects_non_numeric_or_ctrl() {
    #[derive(Default)]
    struct NumericSpinView {
        value: String,
    }
    impl View for NumericSpinView {
        fn build(&mut self, ui: &mut Ui) -> morf::El {
            if ui.focused("gain_db")
                && let Some(t) = ui.take_text("gain_db")
            {
                self.value.push_str(&t);
            }
            row([block(200.0, 32.0)
                .control(morf::A11y::new("gain_db", "spinbutton"))
                .id("gain_db")])
            .pad(8.0)
        }
    }

    let mut ed = open_ed(260, 72, 1.0, NumericSpinView::default());
    let r = ed.driver().ui().rect("gain_db").expect("spinbutton rect");
    assert!(click(&mut ed, r.x + r.w * 0.5, r.y + r.h * 0.5));
    assert!(ed.driver().ui().focus_is_numeric());

    let shift = NativeMods {
        shift: true,
        ..NativeMods::default()
    };
    let none = NativeMods::default();
    let ctrl = NativeMods {
        ctrl: true,
        ..NativeMods::default()
    };

    // 1. AZERTY Shift+; produces '.' while unshifted VK_OEM_PERIOD maps to ';'.
    key_down(&mut ed, NativeKey::Char(';'), ".", shift);
    // 2. US Shift+= produces '+' while unshifted VK_OEM_PLUS maps to '='.
    key_down(&mut ed, NativeKey::Char('='), "+", shift);
    // 3. Plain digit '5' and US '.' still deliver normally.
    key_down(&mut ed, NativeKey::Char('5'), "5", none);
    key_down(&mut ed, NativeKey::Char('.'), ".", none);
    let _ = ed.tick(1.0 / 60.0).expect("numeric text tick");
    assert_eq!(ed.driver().view().value.as_str(), ".+5.");

    // 4. Audio unit suffixes (2.5k, -inf, 12dB, 50ms, 440Hz, 100%) are admitted cleanly.
    for (ch, m) in [
        ('k', none),
        ('m', none),
        ('s', none),
        ('d', none),
        ('B', shift),
        ('i', none),
        ('n', none),
        ('f', none),
        ('H', shift),
        ('z', none),
        ('%', shift),
    ] {
        let s = ch.to_string();
        key_down(&mut ed, NativeKey::Char(ch.to_ascii_lowercase()), &s, m);
    }
    let _ = ed.tick(1.0 / 60.0).expect("numeric unit suffixes tick");
    assert_eq!(ed.driver().view().value.as_str(), ".+5.kmsdBinfHz%");

    // 5. Non-numeric letter 'a', Space, Ctrl chords, and Alt menu mnemonics (both empty-text
    // Win32 WM_SYSKEYDOWN and X11 text-bearing Alt+letter) must still be rejected.
    let alt = NativeMods { alt: true, ..none };
    key_down(&mut ed, NativeKey::Char('a'), "a", none);
    key_down(&mut ed, NativeKey::Space, " ", none);
    key_down(&mut ed, NativeKey::Char('.'), ".", ctrl);
    key_down(&mut ed, NativeKey::Char('s'), "s", ctrl);
    key_down(&mut ed, NativeKey::Char('f'), "", alt);
    key_down(&mut ed, NativeKey::Char('f'), "f", alt);
    key_down(&mut ed, NativeKey::Char('s'), "s", alt);
    key_down(&mut ed, NativeKey::Char('m'), "m", alt);
    let _ = ed.tick(1.0 / 60.0).expect("rejected keys tick");
    assert_eq!(
        ed.driver().view().value.as_str(),
        ".+5.kmsdBinfHz%",
        "non-unit char, Space, Ctrl chords, and Alt menu mnemonics must not enter a focused numeric spinbutton"
    );
    ed.close();
}

#[test]
fn key_events_plumb_physical_key_and_repeat_from_native_window_into_ui() {
    #[derive(Default)]
    struct KeyEventView {
        seen: Vec<morf::KeyEvent>,
        held_during_down: bool,
        held_after_up: bool,
        phys_down_on_press: bool,
    }
    impl View for KeyEventView {
        fn build(&mut self, ui: &mut Ui) -> morf::El {
            if !ui.shortcut_events().is_empty() {
                self.seen.extend_from_slice(ui.shortcut_events());
                self.phys_down_on_press |= ui.physical_key_down(morf::PhysicalKey::KeyZ);
                self.held_during_down = ui.physical_key_held(morf::PhysicalKey::KeyZ);
            }
            if !ui.keys_up_codes().is_empty() {
                self.held_after_up = ui.physical_key_held(morf::PhysicalKey::KeyZ);
            }
            block(160.0, 80.0)
        }
        fn claims_key(&self, key: &Key, _mods: Mods) -> bool {
            matches!(key, Key::Char('w'))
        }
    }

    let mut ed = open_ed(160, 80, 1.0, KeyEventView::default());
    let _ = ed.tick(1.0 / 60.0).expect("initial tick");

    // Simulate AZERTY pressing physical Z (which yields logical 'w'): first press, then repeat, then up.
    let _ = ed.handle_event(NativeEvent::KeyDown {
        key: NativeKey::Char('w'),
        code: Some(morf_os::PhysicalKey::KeyZ),
        text: "w".into(),
        mods: NativeMods::default(),
        repeat: false,
    });
    let _ = ed.tick(1.0 / 60.0).expect("initial keydown tick");
    assert!(ed.driver().view().phys_down_on_press);
    assert!(ed.driver().view().held_during_down);
    assert!(ed.driver().ui().physical_key_held(morf::PhysicalKey::KeyZ));

    let _ = ed.handle_event(NativeEvent::KeyDown {
        key: NativeKey::Char('w'),
        code: Some(morf_os::PhysicalKey::KeyZ),
        text: "w".into(),
        mods: NativeMods::default(),
        repeat: true,
    });
    let _ = ed.tick(1.0 / 60.0).expect("repeat keydown tick");

    let _ = ed.handle_event(NativeEvent::KeyUp {
        key: NativeKey::Char('w'),
        code: Some(morf_os::PhysicalKey::KeyZ),
        mods: NativeMods::default(),
    });
    let _ = ed.tick(1.0 / 60.0).expect("keyup tick");

    let view = ed.driver().view();
    assert_eq!(view.seen.len(), 2);
    assert_eq!(view.seen[0].key, Key::Char('w'));
    assert_eq!(view.seen[0].code, Some(morf::PhysicalKey::KeyZ));
    assert!(!view.seen[0].repeat);
    assert_eq!(view.seen[1].code, Some(morf::PhysicalKey::KeyZ));
    assert!(view.seen[1].repeat);
    assert!(!view.held_after_up);
    assert!(!ed.driver().ui().physical_key_held(morf::PhysicalKey::KeyZ));
    ed.close();
}

#[test]
fn device_loss_rebuild_loop_retires_after_three_consecutive_losses_across_rebuilds() {
    struct SimpleView;
    impl View for SimpleView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(120.0, 80.0).fill(Color::oklch(0.6, 0.12, 220.0))
        }
    }
    let mut ed = open_ed(120, 80, 1.0, SimpleView);
    if ed.gpu_backend() == GpuActiveBackend::ParallelCpu {
        // silent-skip-ok: requires a live hardware GPU backend to exercise real rebuilds.
        ed.close();
        return;
    }
    let device_lost = GpuSubmitError::Ffi(FfiError::Vulkan {
        call: "vkQueueSubmit",
        result: -4,
    });
    let t0 = Instant::now();

    // Loss 1 -> bounded RebuildDevice, then backend rebuild succeeds (installing a fresh GpuRetryGate).
    assert_eq!(
        ed.handle_gpu_submit_error(&device_lost, t0),
        GpuRecoveryAction::RebuildDevice
    );
    assert!(!ed.gpu_forced_cpu_mode());
    assert_eq!(ed.gpu_backend(), GpuActiveBackend::ParallelCpu);
    assert!(
        ed.try_rebuild_gpu_backend(),
        "first DeviceLost rebuild must succeed on hardware host"
    );
    assert_ne!(ed.gpu_backend(), GpuActiveBackend::ParallelCpu);
    // A single frame after rebuild must NOT reset the consecutive loss counter.
    assert!(ed.draw_gpu_frame_with(1.0, |gpu, frame, recs, fx| {
        gpu.submit_frame_full(frame, recs, fx)
    }));
    assert_eq!(ed.presentation.device_loss.consecutive, 1);

    // Loss 2 -> bounded RebuildDevice, second rebuild also succeeds.
    assert_eq!(
        ed.handle_gpu_submit_error(&device_lost, t0 + Duration::from_secs(1)),
        GpuRecoveryAction::RebuildDevice
    );
    assert!(!ed.gpu_forced_cpu_mode());
    assert!(
        ed.try_rebuild_gpu_backend(),
        "second DeviceLost rebuild must succeed on hardware host"
    );
    assert_eq!(ed.presentation.device_loss.consecutive, 2);

    // Loss 3 -> MUST retire permanently instead of looping rebuilds forever.
    assert_eq!(
        ed.handle_gpu_submit_error(&device_lost, t0 + Duration::from_secs(2)),
        GpuRecoveryAction::RetireToCpuFallback
    );
    assert!(ed.gpu_forced_cpu_mode());
    assert!(ed.gpu.retry_gate().is_retired());
    assert!(
        !ed.try_rebuild_gpu_backend(),
        "retired editor must refuse further rebuilds"
    );
    ed.close();
}

#[test]
fn back_and_forward_buttons_never_alias_primary_or_abort_lmb_drag() {
    assert_eq!(map_button(NativeButton::Primary), Some(Button::Primary));
    assert_eq!(map_button(NativeButton::Secondary), Some(Button::Secondary));
    assert_eq!(map_button(NativeButton::Middle), Some(Button::Middle));
    assert_eq!(map_button(NativeButton::Back), None);
    assert_eq!(map_button(NativeButton::Forward), None);

    struct DragView {
        clicks: usize,
    }
    impl View for DragView {
        fn build(&mut self, ui: &mut Ui) -> morf::El {
            if ui.clicked("pad") {
                self.clicks += 1;
            }
            block(200.0, 200.0).focusable().id("pad")
        }
    }

    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        200,
        200,
        1.0,
        "BackForward",
        DragView { clicks: 0 },
    )
    .expect("open");
    let _ = ed.tick(1.0 / 60.0).expect("initial");
    let m = NativeMods::default();

    // Back / Forward clicks must never synthesize a Primary click.
    for side in [NativeButton::Back, NativeButton::Forward] {
        let _ = ed.handle_event(NativeEvent::PointerMove(50.0, 50.0, m));
        let _ = ed.handle_event(NativeEvent::PointerDown(side, 50.0, 50.0, m));
        let _ = ed.handle_event(NativeEvent::PointerUp(side, 50.0, 50.0, m));
        let _ = ed.tick(1.0 / 60.0).expect("tick side");
    }
    assert_eq!(
        ed.driver().view().clicks,
        0,
        "Back/Forward must never alias Primary clicks"
    );
    assert!(ed.input.buttons.is_empty());

    // Start a Primary LMB drag, then press & release Back/Forward mid-drag: LMB must stay held!
    let _ = ed.handle_event(NativeEvent::PointerMove(50.0, 50.0, m));
    let _ = ed.handle_event(NativeEvent::PointerDown(
        NativeButton::Primary,
        50.0,
        50.0,
        m,
    ));
    let _ = ed.handle_event(NativeEvent::PointerMove(70.0, 50.0, m));
    let _ = ed.tick(1.0 / 60.0).expect("drag start");
    assert!(ed.input.buttons.primary);

    let _ = ed.handle_event(NativeEvent::PointerDown(NativeButton::Back, 70.0, 50.0, m));
    let _ = ed.handle_event(NativeEvent::PointerUp(NativeButton::Back, 70.0, 50.0, m));
    let _ = ed.handle_event(NativeEvent::PointerDown(
        NativeButton::Forward,
        70.0,
        50.0,
        m,
    ));
    let _ = ed.handle_event(NativeEvent::PointerUp(NativeButton::Forward, 70.0, 50.0, m));
    let _ = ed.tick(1.0 / 60.0).expect("mid-drag side buttons");
    assert!(
        ed.input.buttons.primary,
        "Back/Forward press/release mid-drag must not cancel Primary LMB drag"
    );

    // Completing LMB release finishes normally.
    let _ = ed.handle_event(NativeEvent::PointerUp(NativeButton::Primary, 70.0, 50.0, m));
    let _ = ed.tick(1.0 / 60.0).expect("drag end");
    assert!(!ed.input.buttons.primary);
    ed.close();
}

#[test]
fn record_device_loss_unifies_budget_and_stable_frame_reset() {
    struct SolidView;
    impl View for SolidView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(120.0, 80.0).fill(Color::from_rgb8(42, 130, 210))
        }
    }
    let mut ed = open_ed(120, 80, 1.0, SolidView);
    let t0 = Instant::now();

    // Single loss -> bounded RebuildDevice; 59 stable frames do not reset, 60th does.
    assert_eq!(ed.record_device_loss(t0), GpuRecoveryAction::RebuildDevice);
    assert_eq!(ed.presentation.device_loss.consecutive, 1);
    assert!(!ed.gpu.retry_gate().is_retired());
    for _ in 0..(DEVICE_LOSS_STABLE_FRAMES - 1) {
        ed.presentation.device_loss.note_stable_frame();
    }
    assert_eq!(ed.presentation.device_loss.consecutive, 1);
    ed.presentation.device_loss.note_stable_frame();
    assert_eq!(ed.presentation.device_loss.consecutive, 0);
    assert_eq!(ed.presentation.device_loss.stable_frames, 0);

    // Intervening loss resets the stable-frame counter: 30 stable -> loss -> 59 stable must NOT clear.
    ed.gpu.record_submit_success();
    assert_eq!(ed.record_device_loss(t0), GpuRecoveryAction::RebuildDevice);
    for _ in 0..(DEVICE_LOSS_STABLE_FRAMES / 2) {
        ed.presentation.device_loss.note_stable_frame();
    }
    assert_eq!(
        ed.presentation.device_loss.stable_frames,
        DEVICE_LOSS_STABLE_FRAMES / 2
    );
    ed.gpu.record_submit_success();
    assert_eq!(
        ed.record_device_loss(t0 + Duration::from_secs(1)),
        GpuRecoveryAction::RebuildDevice
    );
    assert_eq!(ed.presentation.device_loss.consecutive, 2);
    assert_eq!(ed.presentation.device_loss.stable_frames, 0);
    for _ in 0..(DEVICE_LOSS_STABLE_FRAMES - 1) {
        ed.presentation.device_loss.note_stable_frame();
    }
    assert_eq!(ed.presentation.device_loss.consecutive, 2);
    ed.presentation.device_loss.note_stable_frame();
    assert_eq!(ed.presentation.device_loss.consecutive, 0);

    // 30-second stability window resets consecutive_device_losses on the next stable frame.
    ed.gpu.record_submit_success();
    assert_eq!(ed.record_device_loss(t0), GpuRecoveryAction::RebuildDevice);
    ed.presentation.device_loss.recovered_at = Some(Instant::now() - DEVICE_LOSS_STABLE_WINDOW);
    ed.presentation.device_loss.note_stable_frame();
    assert_eq!(ed.presentation.device_loss.consecutive, 0);

    // Three consecutive losses across fresh retry gates (simulating rebuilds) must retire.
    ed.gpu.record_submit_success();
    assert_eq!(ed.record_device_loss(t0), GpuRecoveryAction::RebuildDevice);
    ed.gpu.record_submit_success();
    assert_eq!(
        ed.record_device_loss(t0 + Duration::from_secs(1)),
        GpuRecoveryAction::RebuildDevice
    );
    ed.gpu.record_submit_success();
    assert_eq!(
        ed.record_device_loss(t0 + Duration::from_secs(2)),
        GpuRecoveryAction::RetireToCpuFallback
    );
    assert!(ed.gpu.retry_gate().is_retired());
    assert_eq!(
        ed.presentation.device_loss.consecutive,
        MAX_CONSECUTIVE_DEVICE_LOSS_REBUILDS
    );
    ed.close();
}

#[test]
fn present_cpu_after_detach_detaches_gpu_surfaces_before_cpu_present() {
    struct SolidView;
    impl View for SolidView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(120.0, 80.0).fill(Color::from_rgb8(42, 130, 210))
        }
    }
    for handle in [
        RawSurfaceHandle::Win32 {
            hinstance: 1,
            hwnd: 2,
        },
        RawSurfaceHandle::Metal { ns_view: 3 },
        RawSurfaceHandle::Wayland {
            display: 4,
            surface: 5,
        },
    ] {
        let mut ed = open_ed(120, 80, 1.0, SolidView);
        ed.allow_cpu_fallback = true;
        ed.test_surface_handle = Some(handle);
        ed.presentation.surface = GpuSurfaceState::Attached;
        ed.presentation.gpu_state = GpuState::NeedsFull;
        ed.renderer = SoftwareRenderer::new(120, 80);
        ed.pixmap = Pixmap::new(120, 80);
        assert!(ed.gpu_surface_attached());
        assert!(ed.pixmap().data().iter().all(|&b| b == 0));
        ed.present_cpu_after_detach_inner(false, false)
            .expect("present_cpu_after_detach must detach and present CPU pixels");
        assert!(!ed.gpu_surface_attached());
        assert!(!ed.has_live_wayland_gpu_surface());
        assert!(ed.presentation.surface.needs_reattach());
        assert!(ed.pixmap().data().iter().any(|&b| b != 0));
        ed.close();
    }
}

#[test]
fn gpu_static_shrink_promotes_empty_damage_until_shown_and_preserves_partial_tiles() {
    struct ToggleDotView {
        bridge: Bridge,
    }
    impl View for ToggleDotView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            let fill = if self.bridge.get_param(0) > 0.5 {
                Color::from_rgb8(220, 80, 60)
            } else {
                Color::from_rgb8(40, 120, 210)
            };
            col([
                block(24.0, 24.0).fill(fill),
                block(80.0, 40.0).fill(Color::from_rgb8(28, 30, 36)),
            ])
        }
        fn changed(&mut self) -> bool {
            self.bridge.take_dirty()
        }
    }

    let make_receipt = |viewport, outcome| GpuSubmitReceipt {
        backend: GpuActiveBackend::Vulkan,
        hardware_dispatched: true,
        frame_index: 1,
        primitive_count: 1,
        style_count: 1,
        uploaded_bytes: 0,
        viewport,
        command_count: 1,
        draw_calls: 1,
        compute_dispatched: false,
        record_copies: 0,
        atlas_uploads: 0,
        atlas_bytes: 0,
        copied_bytes: 0,
        damage_px: u64::from(viewport[0]) * u64::from(viewport[1]),
        direct: true,
        gpu_ns: None,
        present_outcome: outcome,
    };

    let bridge = Bridge::new(1, 0);
    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        400,
        300,
        1.0,
        "StaticShrink",
        ToggleDotView {
            bridge: bridge.clone(),
        },
    )
    .expect("open");
    ed.allow_cpu_fallback = true;
    ed.presentation.surface = GpuSurfaceState::Attached;
    ed.presentation.gpu_state = GpuState::Active;
    ed.set_present_config(Some(PresentConfig::default()));

    // Establish initial rendered scene at 400x300.
    assert!(ed.tick(1.0 / 60.0).expect("initial tick"));
    let mut seen = Vec::new();
    assert!(ed.draw_gpu_frame_with(1.0, |_gpu, frame, _rec, _fx| {
        seen.push((frame.viewport, frame.damage));
        Ok(make_receipt(
            frame.viewport,
            morf_hal_native::PresentOutcome::Shown,
        ))
    }));
    assert_eq!(ed.presentation.presented_phys_size, Some((400, 300)));
    assert_eq!(ed.window.headless_last_gpu_prepare_size(), Some((400, 300)));

    // Static shrink to 250x180: no pixels changed inside 250x180 (empty damage).
    ed.resize(250, 180, 1.0);
    let _ = ed.driver.advance(1.0 / 60.0);
    ed.renderer
        .prepare_scaled(ed.driver.ui().scene(), ed.eff_scale, 250, 180);
    assert!(
        ed.renderer.last_damage_rects().is_empty(),
        "static shrink must produce empty damage rects to exercise size-obligation promotion"
    );

    ed.presentation.gpu_state = GpuState::Active;

    // First attempt returns Busy -> must submit Full and NOT clear the size obligation.
    seen.clear();
    assert!(ed.draw_gpu_frame_with(1.0, |_gpu, frame, _rec, _fx| {
        seen.push((frame.viewport, frame.damage));
        Ok(make_receipt(
            frame.viewport,
            morf_hal_native::PresentOutcome::Busy,
        ))
    }));
    assert_eq!(
        seen.len(),
        1,
        "static shrink must submit even with empty damage"
    );
    assert_eq!(seen[0].0, [250, 180]);
    assert!(matches!(seen[0].1, FrameDamage::Full));
    assert_eq!(
        ed.presentation.presented_phys_size,
        Some((400, 300)),
        "Busy outcome must NOT mark shrunk size as presented"
    );

    // Retry with Shown -> promotes empty damage to Full again and satisfies the obligation.
    seen.clear();
    assert!(ed.draw_gpu_frame_with(1.0, |_gpu, frame, _rec, _fx| {
        seen.push((frame.viewport, frame.damage));
        Ok(make_receipt(
            frame.viewport,
            morf_hal_native::PresentOutcome::Shown,
        ))
    }));
    assert_eq!(seen.len(), 1);
    assert!(matches!(seen[0].1, FrameDamage::Full));
    assert_eq!(ed.presentation.presented_phys_size, Some((250, 180)));
    assert_eq!(ed.window.headless_last_gpu_prepare_size(), Some((250, 180)));

    // Subsequent shrink WITH partial tile damage must preserve FrameDamage::Tiles when target is kept.
    if ed.gpu.keeps_target([220, 160]) {
        ed.resize(220, 160, 1.0);
        bridge.set_param(0, 1.0);
        let _ = ed.driver.advance(1.0 / 60.0);
        ed.renderer
            .prepare_scaled(ed.driver.ui().scene(), ed.eff_scale, 220, 160);

        ed.presentation.gpu_state = GpuState::Active;
        seen.clear();
        assert!(ed.draw_gpu_frame_with(1.0, |_gpu, frame, _rec, _fx| {
            seen.push((frame.viewport, frame.damage));
            Ok(make_receipt(
                frame.viewport,
                morf_hal_native::PresentOutcome::Shown,
            ))
        }));
        assert_eq!(seen.len(), 1);
        assert!(
            matches!(seen[0].1, FrameDamage::Tiles { .. }),
            "shrink with existing partial damage must preserve tiled optimization, got {:?}",
            seen[0].1
        );
        assert_eq!(ed.presentation.presented_phys_size, Some((220, 160)));
    }
    ed.close();
}

#[test]
fn wait_loop_folds_resize_plus_expose_into_resize_pace() {
    struct FillView;
    impl View for FillView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(400.0, 300.0).fill(Color::from_rgb8(44, 52, 68))
        }
    }
    let mut ed = open_ed(400, 300, 1.0, FillView);
    let interval = ed.refresh_interval();
    assert_eq!(ed.presentation.presented_phys_size, Some((400, 300)));

    // Pump Resize + Expose together in one OS batch.
    ed.window.push_event(NativeEvent::Resize(260, 180));
    ed.window.push_event(NativeEvent::Expose);
    let needs_expose = ed.pump().expect("pump");
    assert!(needs_expose);
    assert!(ed.pace.owed);

    // Wait-loop expose handler must fold Expose into ResizePace instead of presenting stale scene.
    let resize_pending = ed
        .handle_wait_expose(needs_expose)
        .expect("handle_wait_expose");
    assert!(resize_pending);
    assert!(ed.pace.deferred_expose);
    assert_eq!(
        ed.presentation.presented_phys_size,
        Some((400, 300)),
        "wait loop must not immediately present stale scene at new size before layout"
    );

    // Next paced tick lays out & presents the new size and clears deferred_expose.
    assert!(ed.tick(interval).expect("paced resize tick"));
    assert!(!ed.pace.deferred_expose);
    assert!(!ed.pace.owed);
    assert_eq!(ed.presentation.presented_phys_size, Some((260, 180)));
    assert_eq!((ed.pixmap().width(), ed.pixmap().height()), (260, 180));
    ed.close();
}

#[test]
fn run_with_hooks_applies_geometry_before_first_tick() {
    let seen_sizes = Arc::new(Mutex::new(Vec::<(u32, u32)>::new()));
    struct SizeSpy {
        seen: Arc<Mutex<Vec<(u32, u32)>>>,
    }
    impl View for SizeSpy {
        fn build(&mut self, ui: &mut Ui) -> morf::El {
            let (w, h) = ui.viewport().host_logical;
            self.seen
                .lock()
                .unwrap()
                .push((w.round() as u32, h.round() as u32));
            block(w, h).fill(Color::from_rgb8(24, 28, 34))
        }
    }
    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        320,
        200,
        1.0,
        "PreTick",
        SizeSpy {
            seen: Arc::clone(&seen_sizes),
        },
    )
    .expect("open");
    let stop = AtomicBool::new(false);
    let mut pending = Some((500u32, 340u32));
    ed.run_with_hooks(
        &stop,
        &mut pending,
        |ed, pending_sz| {
            if let Some((w, h)) = pending_sz.take() {
                ed.resize(w, h, ed.scale());
            }
        },
        |_ed, _ctx, _dt, _fds| {
            stop.store(true, Ordering::Release);
            false
        },
        |_, _| None,
    )
    .expect("run_with_hooks");
    let sizes = seen_sizes.lock().unwrap().clone();
    assert_eq!(
        sizes.first().copied(),
        Some((500, 340)),
        "first tick inside run_with_hooks must see pre-tick mailbox geometry, not stale initial size: {sizes:?}"
    );
    ed.close();
}

#[test]
fn cpu_present_deferred_keeps_presented_phys_size_pending_until_present_succeeds() {
    struct StaticBox;
    impl View for StaticBox {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(80.0, 40.0)
        }
    }
    let mut ed = open_ed(400, 300, 1.0, StaticBox);
    assert_eq!(ed.presentation.presented_phys_size, Some((400, 300)));
    assert!(!ed.resize_or_size_pending());

    // Simulate Wayland SHM backpressure (all slots busy) during a static shrink.
    ed.window_mut().set_headless_cpu_present_deferred(true);
    ed.resize(300, 200, 1.0);
    assert!(
        ed.tick(1.0 / 30.0).expect("deferred shrink tick"),
        "shrink tick executes CPU present path"
    );
    assert_eq!(
        ed.presentation.presented_phys_size,
        Some((400, 300)),
        "deferred CPU present must NOT record the unpresented shrink dimensions"
    );
    assert!(
        ed.resize_or_size_pending(),
        "size presentation obligation must remain pending while CPU present was deferred"
    );

    // Once backpressure clears and an expose arrives, the size obligation completes.
    ed.window_mut().set_headless_cpu_present_deferred(false);
    ed.window_mut().push_event(NativeEvent::Expose);
    assert!(
        ed.tick(1.0 / 30.0).expect("recovery expose tick"),
        "expose after backpressure clears must present the pending size"
    );
    assert_eq!(ed.presentation.presented_phys_size, Some((300, 200)));
    assert!(!ed.resize_or_size_pending());
    ed.close();
}

#[test]
fn autonomous_wake_delay_uses_unseen_backoff_instead_of_refresh_rate() {
    struct AnimView;
    impl View for AnimView {
        fn build(&mut self, ui: &mut Ui) -> morf::El {
            ui.request_frame();
            block(80.0, 40.0)
        }
    }
    let refresh = Duration::from_millis(16);

    // 1. Persistently hidden / occluded window with active animation sleeps for the
    //    remaining 100 ms backoff instead of spinning at 16 ms refresh rate.
    let mut anim_ed = MorfEditor::open(
        ParentWindow::Headless,
        320,
        200,
        1.0,
        "HiddenBackoff",
        AnimView,
    )
    .expect("open anim");
    anim_ed.tick(1.0 / 60.0).expect("initial anim tick");
    let now = Instant::now();
    anim_ed.presentation.retry = PresentRetry::UnseenBackoff {
        until: now + UNSEEN_RETRY,
    };
    assert_eq!(
        anim_ed.autonomous_wake_delay(now, refresh),
        Some(UNSEEN_RETRY),
        "hidden/occluded unseen_retry must sleep for full backoff instead of refresh rate"
    );
    assert_eq!(
        anim_ed.autonomous_wake_delay(now + Duration::from_millis(30), refresh),
        Some(Duration::from_millis(70)),
        "backoff delay must track remaining time until unseen_retry deadline"
    );
    assert_eq!(
        anim_ed.autonomous_wake_delay(now + UNSEEN_RETRY, refresh),
        Some(refresh),
        "once unseen_retry deadline is reached, wake immediately at refresh cadence"
    );
    anim_ed.close();

    // 2. Idle static editor returns None (0 Hz sleep), and immediate busy_retry or
    //    resize_owed returns refresh_delay.
    struct StaticBox;
    impl View for StaticBox {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(80.0, 40.0)
        }
    }
    let mut static_ed = open_ed(320, 200, 1.0, StaticBox);
    let now = Instant::now();
    assert_eq!(
        static_ed.autonomous_wake_delay(now, refresh),
        None,
        "idle editor must return None for 0 Hz sleep"
    );
    static_ed.presentation.retry = PresentRetry::BusyImmediate { streak: 1 };
    assert_eq!(
        static_ed.autonomous_wake_delay(now, refresh),
        Some(refresh),
        "immediate busy_retry must wake at refresh cadence"
    );
    static_ed.presentation.retry = PresentRetry::None;
    static_ed.pace.owed = true;
    assert_eq!(
        static_ed.autonomous_wake_delay(now, refresh),
        Some(refresh),
        "deferred resize_owed must wake at refresh cadence"
    );
    static_ed.close();
}

#[test]
fn failed_clipboard_write_reaches_next_view_frame() {
    struct ReceiptView {
        read: bool,
        result: Option<bool>,
    }
    impl View for ReceiptView {
        fn build(&mut self, ui: &mut Ui) -> morf::El {
            if self.read {
                self.result = ui.take_clipboard_write_result();
            }
            block(80.0, 40.0)
        }
    }
    let mut ed = open_ed(
        160,
        90,
        1.0,
        ReceiptView {
            read: true,
            result: None,
        },
    );
    ed.write_clipboard("request", |_, _| false);
    assert!(ed.tick(0.016).unwrap());
    assert_eq!(ed.driver.view().result, Some(false));
    ed.driver.view_mut().read = false;
    ed.write_clipboard("ignored", |_, _| true);
    assert!(ed.tick(0.016).unwrap());
    assert_eq!(ed.driver.ui_mut().take_clipboard_write_result(), None);
    ed.driver.view_mut().read = true;
    ed.driver.mark_dirty();
    assert!(ed.tick(0.016).unwrap());
    assert_eq!(ed.driver.view().result, None);
}

#[test]
fn covered_startup_then_dirty_expose_retires_first_visible_deadline() {
    struct Static;
    impl View for Static {
        fn build(&mut self, _: &mut Ui) -> morf::El {
            block(80.0, 40.0).fill(Color::from_rgba8(20, 80, 180, 255))
        }
    }
    let mut ed = MorfEditor::open(ParentWindow::Headless, 80, 40, 1.0, "Static", Static).unwrap();
    let mut vis = morf_os::WindowVisibilitySnapshot {
        view_hidden: false,
        has_window: true,
        occlusion_bits: 0x2000,
        view_w: 80,
        view_h: 40,
        layer_w: 80,
        layer_h: 40,
        drawable_w: 80,
        drawable_h: 40,
    };
    ed.window.set_headless_visibility_snapshot(Some(vis));
    ed.record_frame_present_milestones(true, Some(PresentOutcome::Hidden));
    ed.apply_gpu_present_retry(true, PresentOutcome::Hidden);
    assert!(ed.first_visible_pending());
    assert_eq!(
        ed.startup_blocker(&ed.current_surface_visibility()),
        Some("covered")
    );
    vis.occlusion_bits = 0x2002;
    ed.window.set_headless_visibility_snapshot(Some(vis));
    ed.presentation.presented_phys_size = Some((80, 40));
    ed.window.push_event(NativeEvent::Expose);
    ed.driver.mark_dirty();
    assert!(ed.tick(0.016).unwrap());
    assert!(!ed.first_visible_pending());
    assert!(
        ed.window
            .headless_pixels()
            .unwrap()
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| p[2] > 100)
    );
    assert!(!ed.tick(0.016).unwrap());
    let refresh = Duration::from_millis(16);
    let now = Instant::now();
    assert_eq!(ed.autonomous_wake_delay(now, refresh), None);
    // A static scene with size credit still needs confirmation.
    ed.first_frame_present_ok_reported = false;
    ed.record_frame_present_milestones(true, Some(PresentOutcome::Hidden));
    ed.first_visible_recheck = Some(now);
    ed.record_frame_present_milestones(true, Some(PresentOutcome::Hidden));
    let deadline = ed.first_visible_recheck.expect("confirmation deadline");
    assert!(deadline >= now + UNSEEN_RETRY);
    assert_eq!(
        ed.autonomous_wake_delay(deadline - UNSEEN_RETRY, refresh),
        Some(UNSEEN_RETRY)
    );
    vis.has_window = false;
    ed.window.set_headless_visibility_snapshot(Some(vis));
    assert_eq!(
        ed.startup_blocker(&ed.current_surface_visibility()),
        Some("detached")
    );
    // While detached, fast 100 ms `UNSEEN_RETRY` render spin is suppressed, while the slower
    // `DETACHED_ATTACH_RETRY` probe keeps attach/first-frame recovery alive even after the
    // one-shot 5 s attach-timeout diagnostic fires.
    let detached_wake = ed
        .autonomous_wake_delay(now, refresh)
        .expect("detached editor must keep bounded attach retry alive");
    assert!(
        detached_wake > UNSEEN_RETRY && detached_wake <= WALL_CLOCK_ATTACH_VISIBILITY_TIMEOUT,
        "detached wake must be slower than UNSEEN_RETRY and <= 5s, got {detached_wake:?}"
    );
    ed.wall_clock_visibility_timeout_reported = true;
    assert_eq!(
        ed.autonomous_wake_delay(now, refresh),
        Some(DETACHED_ATTACH_RETRY),
        "detached editor must keep low-frequency attach retry alive instead of going dormant"
    );
    ed.wall_clock_visibility_timeout_reported = false;
    vis.has_window = true;
    vis.view_w = 1;
    ed.window.set_headless_visibility_snapshot(Some(vis));
    assert_eq!(
        ed.startup_blocker(&ed.current_surface_visibility()),
        Some("placeholder")
    );
    ed.mark_visible_frame_shown(true, 1);
    assert_eq!(ed.autonomous_wake_delay(now, refresh), None);
}

#[test]
fn diagnostics_v2_first_frame_milestones_and_ui_never_visible() {
    let _diag_lock = lock_unpoison(&DIAG_SESSION_TEST_LOCK);
    use moose_core::diagnostics::{
        Milestone, ReportKind, SessionGuard, SessionInfo, take_pending_crash_reports_in,
    };
    use std::sync::atomic::{AtomicU64, Ordering};

    struct SolidView;
    impl View for SolidView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(160.0, 90.0)
        }
    }

    static NONCE: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "moose-morf-diag-v2-{}-{}",
        std::process::id(),
        NONCE.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp diag dir");
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());

    let sample_info = |id: &str| SessionInfo {
        plugin_id: id.to_owned(),
        plugin_name: id.to_owned(),
        plugin_version: "0.1.0".to_owned(),
        git_sha: "0000000".to_owned(),
        format: moose_core::HostFormat::Standalone,
        host_name: "TestHost".to_owned(),
    };

    // 1. Hidden / Busy GPU frames record FirstFrameSubmitted ONLY (never FirstFramePresentOk
    //    or mark_first_frame_shown); a subsequent Shown frame records FirstFramePresentOk.
    let id_milestones = "com.matari.test.diag_v2.milestones";
    let guard_m = SessionGuard::begin_in(&dir, sample_info(id_milestones));
    let handle_m = guard_m.handle();
    let mut ed_m =
        MorfEditor::open(ParentWindow::Headless, 320, 200, 1.0, "M", SolidView).expect("open");
    ed_m.bind_diagnostics_session(handle_m.clone());

    ed_m.record_frame_present_milestones(true, Some(PresentOutcome::Hidden));
    ed_m.record_frame_present_milestones(true, Some(PresentOutcome::Busy));
    assert!(ed_m.first_frame_submitted_reported);
    assert!(!ed_m.first_frame_present_ok_reported);
    assert_eq!(ed_m.shown_frames, 0);
    assert_eq!(ed_m.hidden_frames, 1);
    assert_eq!(ed_m.busy_frames, 1);
    assert_eq!(ed_m.window.headless_first_frame_shown(), Some(false));
    assert_eq!(
        handle_m.snapshot().last_milestone,
        Milestone::FirstFrameSubmitted.as_str()
    );

    ed_m.record_frame_present_milestones(true, Some(PresentOutcome::Shown));
    assert!(ed_m.first_frame_present_ok_reported);
    assert_eq!(ed_m.shown_frames, 1);
    assert_eq!(ed_m.window.headless_first_frame_shown(), Some(true));
    assert_eq!(
        handle_m.snapshot().last_milestone,
        Milestone::FirstFramePresentOk.as_str()
    );
    // Once shown_frames > 0, ui.never_visible MUST NEVER fire even after >= 5s.
    ed_m.maybe_report_ui_never_visible(ed_m.opened_at + Duration::from_secs(10));
    assert!(!ed_m.never_visible_reported);
    assert!(
        take_pending_crash_reports_in(&dir, id_milestones)
            .into_iter()
            .all(|r| r.report.kind != ReportKind::UiNeverVisible),
        "ui.never_visible must not fire once shown_frames > 0"
    );
    ed_m.close();

    // A failed child shares diagnostics but must leave the main report slot available.
    let id_nv = "com.matari.test.diag_v2.never_visible";
    let guard_nv = SessionGuard::begin_in(&dir, sample_info(id_nv));
    let handle_nv = guard_nv.handle();
    let nv_health_sink = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let mut ed_nv =
        MorfEditor::open(ParentWindow::Headless, 400, 240, 2.0, "NV", SolidView).expect("open");
    ed_nv.bind_diagnostics_session(handle_nv.clone());
    ed_nv.set_ui_health_test_sink(std::rc::Rc::clone(&nv_health_sink));
    let mut child =
        MorfEditor::open(ParentWindow::Headless, 120, 80, 1.0, "Child", SolidView).unwrap();
    child.window_role = WindowRole::Child;
    child.bind_diagnostics_session(handle_nv.clone());
    child.set_ui_health_test_sink(std::rc::Rc::clone(&nv_health_sink));
    child.maybe_report_ui_never_visible(child.opened_at + UI_NEVER_VISIBLE_THRESHOLD);
    assert!(child.never_visible_reported);
    assert!(handle_nv.snapshot().ui_never_visible.is_none());
    child.close();

    // A covered opening must not consume the report even after the wall-clock threshold.
    let mut visibility = morf_os::WindowVisibilitySnapshot {
        view_hidden: false,
        has_window: true,
        occlusion_bits: 0,
        view_w: 400,
        view_h: 240,
        layer_w: 400,
        layer_h: 240,
        drawable_w: 800,
        drawable_h: 480,
    };
    ed_nv
        .window
        .set_headless_visibility_snapshot(Some(visibility));
    ed_nv.record_frame_present_milestones(true, Some(PresentOutcome::Hidden));
    ed_nv.record_frame_present_milestones(true, Some(PresentOutcome::Busy));
    ed_nv.maybe_report_ui_never_visible(ed_nv.opened_at + Duration::from_secs(4));
    assert!(!ed_nv.never_visible_reported);

    ed_nv.maybe_report_ui_never_visible(ed_nv.opened_at + Duration::from_secs(5));
    assert!(!ed_nv.never_visible_reported);
    assert_eq!(ed_nv.eligible_elapsed, Duration::ZERO);
    visibility.occlusion_bits = 0x2002;
    ed_nv
        .window
        .set_headless_visibility_snapshot(Some(visibility));
    ed_nv.maybe_report_ui_never_visible(ed_nv.opened_at + Duration::from_secs(6));
    assert!(!ed_nv.never_visible_reported);
    ed_nv.maybe_report_ui_never_visible(ed_nv.opened_at + Duration::from_secs(11));
    assert!(ed_nv.never_visible_reported);
    assert_eq!(ed_nv.eligible_elapsed, UI_NEVER_VISIBLE_THRESHOLD);
    // Second call must be a no-op (emitted once per editor open).
    ed_nv.maybe_report_ui_never_visible(ed_nv.opened_at + Duration::from_secs(12));
    ed_nv.close();

    let incidents = take_pending_crash_reports_in(&dir, id_nv);
    assert!(incidents.iter().any(|r| {
        r.report.kind == ReportKind::Error
            && r.report.breadcrumbs.iter().any(|b| {
                b.milestone.contains("ui.child_never_visible") && b.detail.contains("role=child")
            })
    }));
    let reports: Vec<_> = incidents
        .into_iter()
        .filter(|r| r.report.kind == ReportKind::UiNeverVisible)
        .collect();
    assert_eq!(reports.len(), 1, "ui.never_visible must fire exactly once");
    let nv = reports[0]
        .report
        .ui_never_visible
        .as_ref()
        .expect("ui_never_visible payload populated");
    assert_eq!(nv.shown_frames, 0);
    assert_eq!(nv.hidden_frames, 1);
    assert_eq!(nv.busy_frames, 1);
    assert!(nv.has_window);
    assert_eq!(nv.occlusion_bits, 0x2002);
    assert_eq!((nv.view_w, nv.view_h), (400, 240));
    assert_eq!((nv.drawable_w, nv.drawable_h), (800, 480));
    assert_eq!(nv.open_ms, 11_000);
    assert!(nv.reason.contains("last_blocker=covered"));
    assert!(
        nv.reason.contains(
            "role=main drawable_busy eligible_ms=5000 submitted=0 occluded_probes=0 last=gpu:busy"
        ),
        "{}",
        nv.reason
    );
}

#[test]
fn async_gpu_error_latch_forces_idle_recovery_and_preserves_backend_and_occlusion_accuracy() {
    let _diag_lock = lock_unpoison(&DIAG_SESSION_TEST_LOCK);
    use moose_core::diagnostics::{Milestone, SessionGuard, SessionInfo};

    struct StaticSolidView;
    impl View for StaticSolidView {
        fn build(&mut self, _ui: &mut morf::Ui) -> morf::El {
            morf::dsl::block(320.0, 200.0)
        }
    }

    let dir = std::env::temp_dir().join(format!(
        "morf-m01-m08-m09-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    let _ = std::fs::create_dir_all(&dir);
    let id = "com.matari.test.m01_m08_m09";
    let _guard = SessionGuard::begin_in(
        &dir,
        SessionInfo {
            plugin_id: id.to_owned(),
            plugin_name: "Test".to_owned(),
            plugin_version: "0.0.1".to_owned(),
            git_sha: "0000000".to_owned(),
            format: moose_core::HostFormat::Standalone,
            host_name: "TestHost".to_owned(),
        },
    );
    let handle = _guard.handle();

    // M01: Idle editor with latched async GPU error forces recovery wake & redraw on next tick.
    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        320,
        200,
        1.0,
        "M01",
        StaticSolidView,
    )
    .expect("open");
    ed.bind_diagnostics_session(handle.clone());
    assert!(ed.tick(0.0).expect("initial tick"));
    assert!(!ed.tick(0.016).expect("settled idle tick"));
    let refresh = Duration::from_millis(16);
    let now = Instant::now();
    assert_eq!(ed.autonomous_wake_delay(now, refresh), None);

    // Even if unseen_retry backoff is active, an async GPU error demands immediate wake.
    ed.presentation.retry = PresentRetry::UnseenBackoff {
        until: now + Duration::from_millis(250),
    };
    ed.async_gpu_error_pending.store(true, Ordering::Release);
    assert_eq!(ed.autonomous_wake_delay(now, refresh), Some(refresh));
    assert!(ed.redraw_owed());
    // Next tick consumes the latch and forces a recovery redraw despite idle View::advance.
    assert!(
        ed.tick(0.016).expect("recovery tick"),
        "M01: latched async GPU error must force an idle editor redraw/recovery"
    );
    assert!(!ed.async_gpu_error_pending.load(Ordering::Acquire));

    // M08: Occluded first-frame probe (`occlusion_bits == 0`) with `PresentOutcome::Shown`
    // must NOT increment `shown_frames` or emit `FirstFramePresentOk`.
    let mut ed_occ = MorfEditor::open(
        ParentWindow::Headless,
        320,
        200,
        1.0,
        "M08",
        StaticSolidView,
    )
    .expect("open");
    ed_occ.bind_diagnostics_session(handle.clone());
    ed_occ
        .window
        .set_headless_visibility_snapshot(Some(morf_os::WindowVisibilitySnapshot {
            view_hidden: false,
            has_window: true,
            occlusion_bits: 0,
            view_w: 320,
            view_h: 200,
            layer_w: 320,
            layer_h: 200,
            drawable_w: 320,
            drawable_h: 200,
        }));
    ed_occ.record_frame_present_milestones(true, Some(PresentOutcome::Shown));
    assert_eq!(
        ed_occ.shown_frames, 0,
        "M08: occluded probe must not increment shown_frames"
    );
    assert!(!ed_occ.first_frame_present_ok_reported);

    // Once the window becomes visible (`VISIBLE_BIT = 1 << 1`), `Shown` marks first frame OK.
    ed_occ
        .window
        .set_headless_visibility_snapshot(Some(morf_os::WindowVisibilitySnapshot {
            view_hidden: false,
            has_window: true,
            occlusion_bits: 1 << 1,
            view_w: 320,
            view_h: 200,
            layer_w: 320,
            layer_h: 200,
            drawable_w: 320,
            drawable_h: 200,
        }));
    ed_occ.record_frame_present_milestones(true, Some(PresentOutcome::Shown));
    assert_eq!(ed_occ.shown_frames, 1);
    assert!(ed_occ.first_frame_present_ok_reported);
    assert_eq!(
        handle.snapshot().last_milestone,
        Milestone::FirstFramePresentOk.as_str()
    );
    ed_occ.close();
    ed.close();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn live_backdrop_device_lost_schedules_rebuild_and_retires_when_budget_exhausted() {
    struct SolidView;
    impl View for SolidView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(160.0, 100.0).fill(Color::from_rgb8(24, 30, 40))
        }
    }
    let mut ed = open_ed(160, 100, 1.0, SolidView);
    let device_lost = FfiError::D3d11 {
        call: "IDXGIFactory2::CreateSwapChainForHwnd",
        hresult: 0x887A_0005u32 as i32,
    };
    let t0 = Instant::now();

    // First DeviceLost during a live backdrop change must detach the surface, retire the lost
    // native device (if any) to ParallelCpu, and set `gpu_surface_needs_reattach` so the next
    // tick enters the GPU rebuild/reattach branch instead of getting stuck on CPU forever.
    ed.presentation.surface = GpuSurfaceState::Attached;
    assert_eq!(
        ed.handle_backdrop_surface_error(&device_lost, t0),
        GpuRecoveryAction::RebuildDevice
    );
    assert!(!ed.gpu_surface_attached());
    assert!(
        ed.presentation.surface.needs_reattach(),
        "W2: RebuildDevice must schedule reattach so next tick rebuilds GPU instead of sticking on CPU"
    );
    assert!(!ed.gpu_forced_cpu_mode());
    assert_eq!(ed.gpu.capabilities().backend, GpuActiveBackend::ParallelCpu);

    // Second DeviceLost still schedules bounded rebuild; third exhausts budget and retires to CPU.
    ed.presentation.surface = GpuSurfaceState::Attached;
    assert_eq!(
        ed.handle_backdrop_surface_error(&device_lost, t0 + Duration::from_secs(1)),
        GpuRecoveryAction::RebuildDevice
    );
    assert!(ed.presentation.surface.needs_reattach());
    assert!(!ed.gpu_forced_cpu_mode());

    ed.presentation.surface = GpuSurfaceState::Attached;
    assert_eq!(
        ed.handle_backdrop_surface_error(&device_lost, t0 + Duration::from_secs(2)),
        GpuRecoveryAction::RetireToCpuFallback
    );
    assert!(!ed.gpu_surface_attached());
    assert!(!ed.presentation.surface.needs_reattach());
    assert!(
        ed.gpu_forced_cpu_mode(),
        "W2: exhausted DeviceLost budget during live backdrop change must retire to CPU cleanly"
    );
    ed.close();
}

#[test]
fn diag_session_bound_during_view_build_events_and_restores_outer_session() {
    let _diag_lock = lock_unpoison(&DIAG_SESSION_TEST_LOCK);
    use moose_core::diagnostics::{
        SessionGuard, SessionInfo, current_session, with_active_session,
    };
    use std::sync::atomic::AtomicU64;

    static NONCE: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "moose-morf-diag-view-bind-{}-{}",
        std::process::id(),
        NONCE.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp diag dir");
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());

    let sample_info = |id: &str| SessionInfo {
        plugin_id: id.to_owned(),
        plugin_name: id.to_owned(),
        plugin_version: "1.0.0".to_owned(),
        git_sha: "0000000".to_owned(),
        format: moose_core::HostFormat::Standalone,
        host_name: "TestHost".to_owned(),
    };

    let id_a = "com.matari.test.view_bind.a";
    let id_b = "com.matari.test.view_bind.b";
    let id_c = "com.matari.test.view_bind.c";

    let guard_a = SessionGuard::begin_in(&dir, sample_info(id_a));
    let session_a = guard_a.handle();
    let guard_c = SessionGuard::begin_in(&dir, sample_info(id_c));
    let session_c = guard_c.handle();
    // Create session B last so PROCESS_ACTIVE_SESSION points at B.
    let guard_b = SessionGuard::begin_in(&dir, sample_info(id_b));
    let session_b = guard_b.handle();
    assert_eq!(
        current_session().map(|s| s.plugin_identity().0),
        Some(id_b.to_owned())
    );

    struct SessionSpyView {
        dirty: Rc<std::cell::Cell<bool>>,
        build_ids: Rc<RefCell<Vec<Option<String>>>>,
        cancel_ids: Rc<RefCell<Vec<Option<String>>>>,
        key_ids: Rc<RefCell<Vec<Option<String>>>>,
        close_ids: Rc<RefCell<Vec<Option<String>>>>,
    }

    impl View for SessionSpyView {
        fn changed(&mut self) -> bool {
            self.dirty.replace(false)
        }

        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            self.build_ids
                .borrow_mut()
                .push(current_session().map(|s| s.plugin_identity().0));
            morf::El::empty()
        }

        fn cancel(&mut self, _ui: &mut Ui) {
            self.cancel_ids
                .borrow_mut()
                .push(current_session().map(|s| s.plugin_identity().0));
        }

        fn claims_key(&self, key: &Key, _mods: Mods) -> bool {
            if *key == Key::Space {
                self.key_ids
                    .borrow_mut()
                    .push(current_session().map(|s| s.plugin_identity().0));
                return true;
            }
            false
        }

        fn on_close_requested(&mut self) -> bool {
            self.close_ids
                .borrow_mut()
                .push(current_session().map(|s| s.plugin_identity().0));
            false
        }
    }

    let dirty = Rc::new(std::cell::Cell::new(true));
    let build_ids = Rc::new(RefCell::new(Vec::new()));
    let cancel_ids = Rc::new(RefCell::new(Vec::new()));
    let key_ids = Rc::new(RefCell::new(Vec::new()));
    let close_ids = Rc::new(RefCell::new(Vec::new()));
    let ctor_id = Rc::new(RefCell::new(None));

    let win = NativeWindow::open(ParentWindow::Headless, 200, 120, "DiagViewBind").expect("win");
    let mut ed = with_active_session(&session_a, || {
        let dirty = Rc::clone(&dirty);
        let build_ids = Rc::clone(&build_ids);
        let cancel_ids = Rc::clone(&cancel_ids);
        let key_ids = Rc::clone(&key_ids);
        let close_ids = Rc::clone(&close_ids);
        let ctor_id = Rc::clone(&ctor_id);
        MorfEditor::from_window_with_compute(
            win,
            200,
            120,
            1.0,
            Backdrop::Opaque,
            GpuComputeHandle::new_unavailable(),
            move |_| {
                *ctor_id.borrow_mut() = current_session().map(|s| s.plugin_identity().0);
                SessionSpyView {
                    dirty,
                    build_ids,
                    cancel_ids,
                    key_ids,
                    close_ids,
                }
            },
        )
        .expect("open editor under session A")
    });
    assert_eq!(ctor_id.borrow().as_deref(), Some(id_a));
    assert_eq!(
        current_session().map(|s| s.plugin_identity().0),
        Some(id_b.to_owned()),
        "session B must remain process-active outside editor ticks"
    );

    // 1. Tick with no TLS session (process-active is B): View::build must see A, then restore B.
    assert!(ed.tick(1.0 / 60.0).expect("tick 1"));
    assert_eq!(
        build_ids.borrow().last().and_then(Option::as_deref),
        Some(id_a),
        "View::build must observe bound session A while B is process-active"
    );
    assert_eq!(
        current_session().map(|s| s.plugin_identity().0),
        Some(id_b.to_owned()),
        "tick() must restore process-active session B on return"
    );

    // 2. Tick while outer TLS explicitly holds session B: View::build must still see A,
    //    and outer TLS session B must be restored on return.
    dirty.set(true);
    with_active_session(&session_b, || {
        assert!(ed.tick(1.0 / 60.0).expect("tick 2 under outer B"));
        assert_eq!(
            current_session().map(|s| s.plugin_identity().0),
            Some(id_b.to_owned()),
            "nested tick() must restore outer TLS session B immediately on return"
        );
    });
    assert_eq!(
        build_ids.borrow().last().and_then(Option::as_deref),
        Some(id_a)
    );

    // 3. Direct event / host-key dispatch must also see session A and restore session B.
    with_active_session(&session_b, || {
        let _ = ed
            .handle_event(NativeEvent::FocusChanged(false))
            .expect("focus");
        let _ = ed.handle_event(NativeEvent::CloseRequested).expect("close");
        let claimed = ed.handle_host_key(moose_core::HostKeyEvent {
            pressed: true,
            character: Some(' '),
            virtual_key: Some(moose_core::HostVirtualKey::Space),
            modifiers: moose_core::HostKeyModifiers::default(),
        });
        assert!(claimed);
        assert_eq!(
            current_session().map(|s| s.plugin_identity().0),
            Some(id_b.to_owned())
        );
    });
    assert_eq!(
        cancel_ids.borrow().last().and_then(Option::as_deref),
        Some(id_a)
    );
    assert_eq!(
        close_ids.borrow().last().and_then(Option::as_deref),
        Some(id_a)
    );
    assert_eq!(
        key_ids.borrow().last().and_then(Option::as_deref),
        Some(id_a)
    );

    // 4. Explicit rebinding updates subsequent View::build and Drop::cancel to session C.
    ed.bind_diagnostics_session(session_c);
    dirty.set(true);
    assert!(ed.tick(1.0 / 60.0).expect("tick 3 after rebind"));
    assert_eq!(
        build_ids.borrow().last().and_then(Option::as_deref),
        Some(id_c)
    );
    ed.close();
    assert_eq!(
        cancel_ids.borrow().last().and_then(Option::as_deref),
        Some(id_c),
        "Drop::cancel must observe rebound session C"
    );
    assert_eq!(
        current_session().map(|s| s.plugin_identity().0),
        Some(id_b.to_owned())
    );
}

#[test]
fn m1_translucent_compute_target_damage_from_none_promotes_to_full_on_metal_and_d3d11() {
    let base_damage = FrameDamage::None;
    let with_compute = union_compute_target_damage(&base_damage, [42u64], |id| {
        (id == 42).then_some([16, 24, 128, 64])
    });
    assert!(
        matches!(with_compute, FrameDamage::Tiles { len: 1, .. }),
        "compute target union upgrades None -> Tiles first"
    );
    for backend in [GpuActiveBackend::Metal, GpuActiveBackend::D3d11] {
        for backdrop in [Backdrop::Translucent, Backdrop::Frosted] {
            assert_eq!(
                promote_translucent_gpu_damage(&with_compute, backdrop, backend),
                FrameDamage::Full,
                "M-1: translucent {backdrop:?} compute frame on {backend:?} must promote to Full"
            );
            assert_eq!(
                promote_translucent_gpu_damage(&FrameDamage::None, backdrop, backend),
                FrameDamage::None,
                "empty non-compute frame stays None"
            );
        }
        assert_eq!(
            promote_translucent_gpu_damage(&with_compute, Backdrop::Opaque, backend),
            with_compute,
            "opaque {backend:?} preserves partial compute tiles"
        );
    }
    assert_eq!(
        promote_translucent_gpu_damage(
            &with_compute,
            Backdrop::Translucent,
            GpuActiveBackend::Vulkan
        ),
        with_compute,
        "Vulkan preserves partial tiles on translucent surfaces"
    );
}

#[test]
fn l4a05_glyph_fallback_fingerprint_walks_nested_draw_text() {
    use morf::geometry::vector::{Draw, DrawText};
    use morf::geometry::{Point, Rect as GeoRect};

    let make_scene = |label: &str| {
        let mut scene = morf::ResolvedScene::default();
        scene.commands.push(morf::PaintCmd::Draws {
            draws: std::sync::Arc::from([Draw::Clip {
                rect: GeoRect::new(0.0, 0.0, 200.0, 80.0),
                ops: vec![Draw::Text(Box::new(DrawText::new(
                    Point::new(8.0, 16.0),
                    label,
                    14.0,
                    [1.0, 1.0, 1.0, 1.0],
                )))],
            }]),
            offset: [0.0, 0.0],
        });
        scene
    };
    let fp_a = fallback_fingerprint(&make_scene("Alpha"), Fallback::GlyphCurves);
    let fp_b = fallback_fingerprint(&make_scene("Beta"), Fallback::GlyphCurves);
    assert_ne!(
        fp_a, fp_b,
        "L4A-05: nested Draw::Text inside Draw::Clip must affect GlyphCurves fingerprint"
    );
}

#[test]
fn l4a06_explicit_cpu_stays_locked_while_retired_gpu_reaches_retry_gate() {
    struct SolidView;
    impl View for SolidView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(100.0, 60.0).fill(Color::from_rgb8(40, 80, 120))
        }
    }
    let mut ed = open_ed(100, 60, 1.0, SolidView);
    ed.allow_cpu_fallback = true;
    ed.presentation.gpu_state = GpuState::NeedsFull;
    // Exhaust retry gate and retire to CPU via runtime failure.
    let now = Instant::now();
    for _ in 0..=ed.gpu.retry_gate().max_attempts() {
        let _ = ed.gpu.record_submit_failure(GpuErrorClass::DeviceLost, now);
    }
    ed.retire_gpu_to_cpu(None);
    assert_eq!(ed.presentation.gpu_state, GpuState::RetiredToCpu);
    assert!(ed.gpu_forced_cpu_mode());
    // Same driver fingerprint while retired stays on CPU.
    assert!(
        !ed.should_try_gpu(),
        "retired GPU must not retry while fingerprint is unchanged"
    );
    // Simulate a driver fingerprint change: RetiredToCpu must be recoverable via retry gate.
    let new_fp = DriverFingerprint {
        backend: "test-rebound".into(),
        vendor_id: 0x9999,
        device_id: 0x1234,
        driver_version: "2.0.0".into(),
    };
    let decision = ed.evaluate_gpu_retry_after_fallback(now, &new_fp);
    assert!(
        matches!(decision, HardwareRetryDecision::RetryHardware { .. }),
        "changed driver fingerprint must re-enable retired GPU"
    );
    assert_eq!(ed.presentation.gpu_state, GpuState::NeedsFull);

    // Explicit ForcedCpu must NEVER recover even on driver fingerprint change.
    ed.presentation.gpu_state = GpuState::ForcedCpu;
    assert!(!ed.should_try_gpu());
    let _ = ed.evaluate_gpu_retry_after_fallback(now, &new_fp);
    assert_eq!(
        ed.presentation.gpu_state,
        GpuState::ForcedCpu,
        "explicit ForcedCpu must never transition back to GPU-eligible"
    );
    ed.close();
}

#[test]
fn l4a12_ordinary_cpu_frame_rasterizes_once_per_tick() {
    struct CountingView(u32);
    impl View for CountingView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            self.0 += 1;
            block(120.0, 80.0).fill(Color::from_rgb8(
                (self.0.wrapping_mul(37) & 0xff) as u8,
                90,
                140,
            ))
        }
        fn changed(&mut self) -> bool {
            true
        }
    }
    let mut ed = open_ed(120, 80, 1.0, CountingView(0));
    ed.presentation.gpu_state = GpuState::ForcedCpu;
    ed.cpu_rasterize_count = 0;
    assert!(ed.tick(1.0 / 60.0).expect("cpu tick 1"));
    assert_eq!(
        ed.cpu_rasterize_count, 1,
        "L4A-12: ordinary CPU frame must rasterize once, not twice"
    );
    assert!(ed.tick(1.0 / 60.0).expect("cpu tick 2"));
    assert_eq!(
        ed.cpu_rasterize_count, 2,
        "second ordinary CPU frame must rasterize once more"
    );
    ed.close();
}

#[test]
fn ordered_cancel_barrier_prevents_revived_capture_and_preserves_unrelated_keys() {
    #[derive(Default)]
    struct CancelView {
        clicks: usize,
        cancels: usize,
        typed: String,
    }
    impl View for CancelView {
        fn build(&mut self, ui: &mut Ui) -> morf::El {
            if ui.clicked("btn") {
                self.clicks += 1;
            }
            if let Some(t) = ui.take_text("field") {
                self.typed.push_str(&t);
            }
            col([
                block(120.0, 50.0).id("btn"),
                block(120.0, 50.0)
                    .control(morf::A11y::new("field", "textbox"))
                    .id("field"),
            ])
            .gap(4.0)
        }
        fn cancel(&mut self, _ui: &mut Ui) {
            self.cancels += 1;
        }
        fn claims_key(&self, key: &Key, _mods: Mods) -> bool {
            matches!(key, Key::Char('x' | 'y'))
        }
    }

    let mut ed = open_ed(200, 140, 1.0, CancelView::default());
    let btn = ed.driver().ui().rect("btn").expect("btn rect");
    let (bx, by) = (btn.x + btn.w * 0.5, btn.y + btn.h * 0.5);
    let m0 = NativeMods::default();

    // 1. Down + Cancel in one native drain: zero revived capture, balanced Begin/End, zero clicks.
    ed.window_mut()
        .push_event(NativeEvent::PointerDown(NativeButton::Primary, bx, by, m0));
    ed.window_mut().push_event(NativeEvent::PointerCancel);
    assert!(ed.tick(1.0 / 60.0).expect("down+cancel tick"));
    let edits = ed.drain_frame_edits();
    assert_eq!(
        edits,
        vec![
            (morf::Id::of("btn"), Edit::Begin),
            (morf::Id::of("btn"), Edit::End)
        ],
        "Down + Cancel must balance Begin and End with zero ghost edit"
    );
    assert!(
        !ed.driver().ui().active("btn")
            && !ed.driver().ui().active("field")
            && ed.driver().ui().last_buttons().is_empty(),
        "Down + Cancel must not revive capture or leave held buttons"
    );
    assert!(ed.input.buttons.is_empty());
    assert_eq!(ed.driver().view().clicks, 0);
    assert_eq!(ed.driver().view().cancels, 1);

    // 2. Down + Move + Cancel + Up in one native drain: zero revived capture, zero click, balanced edits.
    ed.window_mut()
        .push_event(NativeEvent::PointerDown(NativeButton::Primary, bx, by, m0));
    ed.window_mut()
        .push_event(NativeEvent::PointerMove(bx + 15.0, by, m0));
    ed.window_mut().push_event(NativeEvent::PointerCancel);
    ed.window_mut()
        .push_event(NativeEvent::PointerUp(NativeButton::Primary, bx, by, m0));
    assert!(ed.tick(1.0 / 60.0).expect("down+move+cancel+up tick"));
    let edits = ed.drain_frame_edits();
    assert_eq!(
        edits,
        vec![
            (morf::Id::of("btn"), Edit::Begin),
            (morf::Id::of("btn"), Edit::End)
        ],
        "Down + Move + Cancel + Up must emit one balanced Begin/End pair without duplicate End"
    );
    assert!(!ed.driver().ui().active("btn") && !ed.driver().ui().active("field"));
    assert!(ed.driver().ui().last_buttons().is_empty() && ed.input.buttons.is_empty());
    assert_eq!(ed.driver().view().clicks, 0);
    assert_eq!(ed.driver().view().cancels, 2);

    // 3. Down + Up + Resign (FocusChanged(false)) in one native drain: click runs before resign,
    //    then resign clears focus/capture cleanly so focus is never revived after resign.
    let field = ed.driver().ui().rect("field").expect("field rect");
    let (fx, fy) = (field.x + field.w * 0.5, field.y + field.h * 0.5);
    ed.window_mut()
        .push_event(NativeEvent::PointerDown(NativeButton::Primary, fx, fy, m0));
    ed.window_mut()
        .push_event(NativeEvent::PointerUp(NativeButton::Primary, fx, fy, m0));
    ed.window_mut().push_event(NativeEvent::FocusChanged(false));
    assert!(ed.tick(1.0 / 60.0).expect("down+up+resign tick"));
    let edits = ed.drain_frame_edits();
    assert_eq!(
        edits,
        vec![
            (morf::Id::of("field"), Edit::Begin),
            (morf::Id::of("field"), Edit::End),
        ]
    );
    assert!(
        ed.driver().ui().focused_id().is_none()
            && !ed.driver().ui().active("field")
            && !ed.driver().ui().active("btn"),
        "Down + Up + Resign must clear focus and capture after Up"
    );
    assert!(ed.driver().ui().last_buttons().is_empty() && ed.input.buttons.is_empty());

    // 4. Unrelated queued keyboard events before and after Cancel are NOT discarded.
    ed.driver.ui_mut().focus("field");
    let _ = ed.tick(1.0 / 60.0).expect("focus tick");
    ed.window_mut().push_event(NativeEvent::KeyDown {
        key: NativeKey::Char('x'),
        code: None,
        text: "x".into(),
        mods: m0,
        repeat: false,
    });
    ed.window_mut()
        .push_event(NativeEvent::PointerDown(NativeButton::Primary, bx, by, m0));
    ed.window_mut().push_event(NativeEvent::PointerCancel);
    assert!(ed.tick(1.0 / 60.0).expect("key+down+cancel tick"));
    assert_eq!(
        ed.driver().view().typed,
        "x",
        "keyboard input before PointerCancel must execute in order and not be discarded"
    );
    ed.close();
}

#[test]
fn coalesced_out_and_back_drag_never_clicks_while_small_jitter_still_clicks() {
    #[derive(Default)]
    struct ClickView {
        clicks: usize,
    }
    impl View for ClickView {
        fn build(&mut self, ui: &mut Ui) -> morf::El {
            if ui.clicked("pad") {
                self.clicks += 1;
            }
            block(200.0, 120.0).id("pad")
        }
    }
    let mut ed = open_ed(200, 120, 1.0, ClickView::default());
    let m0 = NativeMods::default();

    // 1. High-rate out-and-back drag (10,10) -> (50,10) -> (10,10) coalesced into one tick/drain.
    ed.window_mut().push_event(NativeEvent::PointerDown(
        NativeButton::Primary,
        10.0,
        10.0,
        m0,
    ));
    ed.window_mut()
        .push_event(NativeEvent::PointerMove(30.0, 10.0, m0));
    ed.window_mut()
        .push_event(NativeEvent::PointerMove(50.0, 10.0, m0));
    ed.window_mut()
        .push_event(NativeEvent::PointerMove(25.0, 10.0, m0));
    ed.window_mut()
        .push_event(NativeEvent::PointerMove(10.0, 10.0, m0));
    ed.window_mut().push_event(NativeEvent::PointerUp(
        NativeButton::Primary,
        10.0,
        10.0,
        m0,
    ));
    assert!(ed.tick(1.0 / 60.0).expect("out-and-back drag tick"));
    assert_eq!(
        ed.driver().view().clicks,
        0,
        "out-and-back >4px drag coalesced in one drain must NOT trigger clicked()"
    );

    // 2. Small jitter <= 4px (10,10) -> (12,11) -> (10,10) still clicks normally.
    ed.window_mut().push_event(NativeEvent::PointerDown(
        NativeButton::Primary,
        10.0,
        10.0,
        m0,
    ));
    ed.window_mut()
        .push_event(NativeEvent::PointerMove(12.0, 11.0, m0));
    ed.window_mut()
        .push_event(NativeEvent::PointerMove(10.0, 10.0, m0));
    ed.window_mut().push_event(NativeEvent::PointerUp(
        NativeButton::Primary,
        10.0,
        10.0,
        m0,
    ));
    assert!(ed.tick(1.0 / 60.0).expect("jitter click tick"));
    assert_eq!(
        ed.driver().view().clicks,
        1,
        "small <=4px jitter must still trigger clicked()"
    );

    // 3. Multi-button re-anchor (R9b): hold Secondary at (0,10), press Primary at (100,10),
    //    coalesce moves (90,10) -> (100,10), release Primary at (100,10). Even though
    //    dist((90,10),(0,10)) < dist((100,10),(0,10)), re-anchoring on Primary press preserves
    //    the 10px excursion from (100,10) so Primary does NOT click.
    ed.window_mut().push_event(NativeEvent::PointerDown(
        NativeButton::Secondary,
        0.0,
        10.0,
        m0,
    ));
    ed.window_mut().push_event(NativeEvent::PointerDown(
        NativeButton::Primary,
        100.0,
        10.0,
        m0,
    ));
    ed.window_mut()
        .push_event(NativeEvent::PointerMove(90.0, 10.0, m0));
    ed.window_mut()
        .push_event(NativeEvent::PointerMove(100.0, 10.0, m0));
    ed.window_mut().push_event(NativeEvent::PointerUp(
        NativeButton::Primary,
        100.0,
        10.0,
        m0,
    ));
    ed.window_mut().push_event(NativeEvent::PointerUp(
        NativeButton::Secondary,
        100.0,
        10.0,
        m0,
    ));
    assert!(ed.tick(1.0 / 60.0).expect("multi-button drag tick"));
    assert_eq!(
        ed.driver().view().clicks,
        1,
        "re-anchored primary out-and-back drag while secondary is held must NOT click"
    );

    // 4. Reverse multi-button order (R9b): press Primary at (10,10), then Secondary at (13,10),
    //    coalesce moves (15,10) -> (10,10), release Primary at (10,10). Even though Secondary's
    //    anchor (13,10) is closer to (15,10) than to (10,10), per-button anchoring preserves
    //    Primary's 5px excursion (15,10) so Primary does NOT click.
    ed.window_mut().push_event(NativeEvent::PointerDown(
        NativeButton::Primary,
        10.0,
        10.0,
        m0,
    ));
    ed.window_mut().push_event(NativeEvent::PointerDown(
        NativeButton::Secondary,
        13.0,
        10.0,
        m0,
    ));
    ed.window_mut()
        .push_event(NativeEvent::PointerMove(15.0, 10.0, m0));
    ed.window_mut()
        .push_event(NativeEvent::PointerMove(10.0, 10.0, m0));
    ed.window_mut().push_event(NativeEvent::PointerUp(
        NativeButton::Primary,
        10.0,
        10.0,
        m0,
    ));
    ed.window_mut().push_event(NativeEvent::PointerUp(
        NativeButton::Secondary,
        10.0,
        10.0,
        m0,
    ));
    assert!(ed.tick(1.0 / 60.0).expect("reverse multi-button drag tick"));
    assert_eq!(
        ed.driver().view().clicks,
        1,
        "primary 5px out-and-back drag with secondary pressed mid-drag must NOT click"
    );
    ed.close();
}

#[test]
fn async_clipboard_single_token_separates_paste_from_read_and_drops_stale_target() {
    #[derive(Default)]
    struct AsyncPasteView {
        request_read_once: bool,
        request_on_ctrl_v: bool,
        focus_b_on_enter: bool,
        ctrl_v_keys_seen: usize,
        same_frame_dual_delivery: usize,
        pastes: Vec<String>,
        clip_reads: Vec<Option<String>>,
        clipboard_ins: Vec<String>,
    }
    impl View for AsyncPasteView {
        fn build(&mut self, ui: &mut Ui) -> morf::El {
            let p = ui.take_paste();
            let c = ui.clipboard_in();
            let resp = ui.take_clipboard_response();
            if p.is_some() && (c.is_some() || resp.is_some()) {
                self.same_frame_dual_delivery += 1;
            }
            if let Some(p) = p {
                self.pastes.push(p);
            }
            if let Some(c) = c {
                self.clipboard_ins.push(c);
            }
            if let Some(resp) = resp {
                self.clip_reads.push(resp);
            }
            if ui
                .keys()
                .iter()
                .any(|k| k.key == Key::Char('v') && k.mods.command())
            {
                self.ctrl_v_keys_seen += 1;
                if self.request_on_ctrl_v {
                    // Mimics `morf-kit-entry` requesting clipboard when sync paste wasn't ready.
                    ui.request_clipboard();
                }
            }
            if self.focus_b_on_enter && ui.keys().iter().any(|k| k.key == Key::Enter) {
                ui.focus("field_b");
            }
            if std::mem::take(&mut self.request_read_once) {
                ui.request_clipboard();
            }
            col([
                block(120.0, 40.0)
                    .control(morf::A11y::new("field_a", "textbox"))
                    .id("field_a"),
                block(120.0, 40.0)
                    .control(morf::A11y::new("field_b", "textbox"))
                    .id("field_b"),
            ])
            .gap(4.0)
        }
    }

    let mut ed = open_ed(200, 120, 1.0, AsyncPasteView::default());
    let m0 = NativeMods::default();
    let cmd = NativeMods {
        ctrl: !cfg!(target_os = "macos"),
        meta: cfg!(target_os = "macos"),
        ..NativeMods::default()
    };

    // (a) Async PasteShortcut suppresses synchronous Ctrl+V on focused text fields (so
    //     `morf-kit-entry` does not latch stuck `pending_paste`), emits `paste` ONCE, and does
    //     NOT populate `clipboard` or `clipboard_ready`.
    ed.driver.ui_mut().focus("field_a");
    ed.driver.view_mut().request_on_ctrl_v = true;
    let _ = ed.tick(1.0 / 60.0).expect("focus field_a");
    let (tx1, rx1) = std::sync::mpsc::channel();
    ed.window_mut().set_headless_pending_clipboard(Some(rx1));
    ed.window_mut().push_event(NativeEvent::KeyDown {
        key: NativeKey::Char('v'),
        code: None,
        text: "v".into(),
        mods: cmd,
        repeat: false,
    });
    let _ = ed.tick(1.0 / 60.0).expect("ctrl+v pending tick");
    assert_eq!(
        ed.driver().view().ctrl_v_keys_seen,
        0,
        "synchronous Ctrl+V must be suppressed while async paste is in flight on a text field"
    );
    tx1.send(Some("REMOTE_PASTE".into())).expect("send paste");
    assert!(ed.tick(1.0 / 60.0).expect("paste delivery tick"));
    assert_eq!(ed.driver().view().pastes, vec!["REMOTE_PASTE"]);
    assert!(
        ed.driver().view().clip_reads.is_empty() && ed.driver().view().clipboard_ins.is_empty(),
        "async PasteShortcut must NOT duplicate into clipboard or clipboard_ready"
    );

    // (b) Async ClipboardRead emits `clipboard` ONCE and does NOT populate `paste`.
    let (tx2, rx2) = std::sync::mpsc::channel();
    ed.window_mut().set_headless_pending_clipboard(Some(rx2));
    ed.driver.view_mut().request_read_once = true;
    ed.driver.mark_dirty();
    let _ = ed.tick(1.0 / 60.0).expect("request clipboard tick");
    tx2.send(Some("CLIP_ONLY".into())).expect("send clip");
    assert!(ed.tick(1.0 / 60.0).expect("clip delivery tick"));
    assert_eq!(
        ed.driver().view().clip_reads,
        vec![Some("CLIP_ONLY".into())]
    );
    assert_eq!(
        ed.driver().view().pastes,
        vec!["REMOTE_PASTE"],
        "async ClipboardRead must NOT populate paste"
    );

    // (c) Overlapping ClipboardRead followed by PasteShortcut in the SAME focus epoch:
    //     neither swallows the other, and each delivers on its own separate Input/frame.
    let (tx_read, rx_read) = std::sync::mpsc::channel();
    let (tx_paste, rx_paste) = std::sync::mpsc::channel();
    ed.window_mut()
        .set_headless_pending_clipboard(Some(rx_read));
    ed.window_mut()
        .set_headless_pending_clipboard(Some(rx_paste));
    ed.driver.view_mut().request_read_once = true;
    ed.driver.mark_dirty();
    let _ = ed.tick(1.0 / 60.0).expect("start overlapping read");
    ed.window_mut().push_event(NativeEvent::KeyDown {
        key: NativeKey::Char('v'),
        code: None,
        text: "v".into(),
        mods: cmd,
        repeat: false,
    });
    let _ = ed.tick(1.0 / 60.0).expect("start overlapping paste");
    tx_read
        .send(Some("OVERLAP_READ".into()))
        .expect("send overlap read");
    tx_paste
        .send(Some("OVERLAP_PASTE".into()))
        .expect("send overlap paste");
    assert!(ed.tick(1.0 / 60.0).expect("deliver overlapping jobs"));
    assert_eq!(
        ed.driver().view().pastes,
        vec!["REMOTE_PASTE", "OVERLAP_PASTE"],
        "pending ClipboardRead must NOT swallow a subsequent PasteShortcut"
    );
    assert_eq!(
        ed.driver().view().clip_reads,
        vec![Some("CLIP_ONLY".into()), Some("OVERLAP_READ".into())],
        "overlapping ClipboardRead must still deliver its own response"
    );
    assert_eq!(
        ed.driver().view().same_frame_dual_delivery,
        0,
        "a single Input/frame must NEVER carry both paste and clipboard"
    );

    // (d) Queued Tab + async paste completing in the SAME tick drops the stale reply
    //     so field_b NEVER receives field_a's paste (R10-B).
    let (tx_tab, rx_tab) = std::sync::mpsc::channel();
    ed.window_mut().set_headless_pending_clipboard(Some(rx_tab));
    ed.window_mut().push_event(NativeEvent::KeyDown {
        key: NativeKey::Char('v'),
        code: None,
        text: "v".into(),
        mods: cmd,
        repeat: false,
    });
    let _ = ed.tick(1.0 / 60.0).expect("start paste before queued Tab");
    ed.window_mut().push_event(NativeEvent::KeyDown {
        key: NativeKey::Tab,
        code: None,
        text: String::new(),
        mods: m0,
        repeat: false,
    });
    tx_tab
        .send(Some("STALE_TAB_PASTE".into()))
        .expect("send stale tab paste");
    let _ = ed.tick(1.0 / 60.0).expect("same-tick Tab + paste reply");
    let _ = ed.tick(1.0 / 60.0).expect("follow-up tick after Tab");
    assert_eq!(
        ed.driver().ui().focused_id(),
        Some(morf::Id::of("field_b")),
        "Tab must advance focus to field_b"
    );
    assert_eq!(
        ed.driver().view().pastes,
        vec!["REMOTE_PASTE", "OVERLAP_PASTE"],
        "same-tick queued Tab must drop stale async paste before delivery to field_b"
    );

    // (e) Queued view-driven focus shift (Enter -> ui.focus("field_b")) + async paste
    //     completing in the SAME tick also defers delivery past advance() and drops stale text.
    ed.driver.ui_mut().focus("field_a");
    ed.driver.view_mut().focus_b_on_enter = true;
    ed.driver.mark_dirty();
    let _ = ed.tick(1.0 / 60.0).expect("refocus field_a");
    let (tx_enter, rx_enter) = std::sync::mpsc::channel();
    ed.window_mut()
        .set_headless_pending_clipboard(Some(rx_enter));
    ed.window_mut().push_event(NativeEvent::KeyDown {
        key: NativeKey::Char('v'),
        code: None,
        text: "v".into(),
        mods: cmd,
        repeat: false,
    });
    let _ = ed
        .tick(1.0 / 60.0)
        .expect("start paste before queued Enter");
    ed.window_mut().push_event(NativeEvent::KeyDown {
        key: NativeKey::Enter,
        code: None,
        text: String::new(),
        mods: m0,
        repeat: false,
    });
    tx_enter
        .send(Some("STALE_ENTER_PASTE".into()))
        .expect("send stale enter paste");
    let _ = ed.tick(1.0 / 60.0).expect("same-tick Enter + paste reply");
    let _ = ed.tick(1.0 / 60.0).expect("follow-up tick after Enter");
    assert_eq!(
        ed.driver().ui().focused_id(),
        Some(morf::Id::of("field_b")),
        "view-driven Enter must move focus to field_b"
    );
    assert_eq!(
        ed.driver().view().pastes,
        vec!["REMOTE_PASTE", "OVERLAP_PASTE"],
        "queued view-driven focus change must invalidate ready async paste before delivery"
    );

    // (f) Programmatic focus change before async completion also drops the stale reply.
    ed.driver.ui_mut().focus("field_a");
    ed.driver.mark_dirty();
    let _ = ed.tick(1.0 / 60.0).expect("refocus field_a 2");
    let (tx3, rx3) = std::sync::mpsc::channel();
    ed.window_mut().set_headless_pending_clipboard(Some(rx3));
    ed.window_mut().push_event(NativeEvent::KeyDown {
        key: NativeKey::Char('v'),
        code: None,
        text: "v".into(),
        mods: cmd,
        repeat: false,
    });
    let _ = ed.tick(1.0 / 60.0).expect("ctrl+v pending 3");
    ed.driver.ui_mut().focus("field_b");
    ed.driver.mark_dirty();
    let _ = ed.tick(1.0 / 60.0).expect("focus switch tick");
    tx3.send(Some("STALE_TEXT".into())).expect("send stale");
    let _ = ed.tick(1.0 / 60.0).expect("post-stale tick");
    assert_eq!(
        ed.driver().view().pastes,
        vec!["REMOTE_PASTE", "OVERLAP_PASTE"],
        "stale async paste after programmatic focus transfer must be dropped"
    );
    ed.close();
}

#[test]
fn rejected_focus_request_retries_once_on_attach_or_expose_and_stays_bounded() {
    let mut ed = open_ed(240, 100, 1.0, TextEditView::default());
    let m0 = NativeMods::default();

    // 1. Transient rejection during initial attach -> succeeds on Expose without an extra click.
    ed.window_mut()
        .set_headless_focus_request_result(Some(false));
    ed.driver.ui_mut().focus("preset_name");
    ed.driver.mark_dirty();
    let _ = ed.tick(1.0 / 60.0).expect("initial focus attempt");
    assert!(!ed.keyboard_focused && ed.focus_requested);
    assert_eq!(ed.window().headless_focus_request_count(), 1);

    // Ordinary tick without attach/expose must NOT busy-loop or re-request focus.
    ed.driver.mark_dirty();
    let _ = ed.tick(1.0 / 60.0).expect("idle tick");
    assert_eq!(
        ed.window().headless_focus_request_count(),
        1,
        "rejected focus request must not retry on ordinary ticks"
    );

    // Window becomes active/exposed -> single bounded retry succeeds without another click.
    ed.window_mut().set_headless_focus_request_result(None);
    ed.window_mut().push_event(NativeEvent::Expose);
    let _ = ed.tick(1.0 / 60.0).expect("expose retry tick");
    assert!(
        ed.keyboard_focused && !ed.focus_requested,
        "positive Expose edge must retry focus once and acquire keyboard focus"
    );
    assert_eq!(ed.window().headless_focus_request_count(), 2);

    // 2. Repeated automatic non-user edges remain strictly capped at 1 retry per logical focus epoch.
    ed.release_focus_to_parent();
    ed.driver.ui_mut().blur();
    let _ = ed.tick(1.0 / 60.0).expect("blur tick");
    ed.window_mut()
        .set_headless_focus_request_result(Some(false));
    let count_before = ed.window().headless_focus_request_count();
    ed.driver.ui_mut().focus("preset_name");
    ed.driver.mark_dirty();
    let _ = ed.tick(1.0 / 60.0).expect("initial attempt epoch 2");
    assert_eq!(ed.window().headless_focus_request_count(), count_before + 1);

    for _ in 0..5 {
        ed.window_mut().push_event(NativeEvent::Expose);
        let _ = ed.tick(1.0 / 60.0).expect("repeated expose");
        ed.set_visible(true);
    }
    assert_eq!(
        ed.window().headless_focus_request_count(),
        count_before + 2,
        "automatic non-user focus retries must be strictly capped at 1 per logical focus epoch"
    );

    // 3. Explicit fresh user PointerDown performs at most 1 deliberate request per click and
    //    never re-arms automatic Expose/visibility retries within the same logical focus epoch.
    let r = ed
        .driver()
        .ui()
        .rect("preset_name")
        .expect("preset_name rect");
    let (px, py) = (r.x + r.w * 0.5, r.y + r.h * 0.5);
    ed.window_mut()
        .push_event(NativeEvent::PointerDown(NativeButton::Primary, px, py, m0));
    ed.window_mut()
        .push_event(NativeEvent::PointerUp(NativeButton::Primary, px, py, m0));
    let _ = ed.tick(1.0 / 60.0).expect("explicit click focus request");
    assert_eq!(
        ed.window().headless_focus_request_count(),
        count_before + 3,
        "an explicit user click may re-request focus at most once"
    );
    for _ in 0..3 {
        ed.window_mut().push_event(NativeEvent::Expose);
        let _ = ed.tick(1.0 / 60.0).expect("post-click expose");
        ed.set_visible(true);
    }
    assert_eq!(
        ed.window().headless_focus_request_count(),
        count_before + 3,
        "an explicit user click must NOT re-arm automatic retries in the same focus epoch"
    );
    ed.close();
}

static NEXT_UI_HEALTH_TEST_ID: AtomicU64 = AtomicU64::new(1);

struct IdleTestView;
impl View for IdleTestView {
    fn build(&mut self, _ui: &mut Ui) -> morf::El {
        block(160.0, 80.0)
    }
}

#[test]
fn ui_health_e2e_dead_click_with_negative_controls_and_zero_pii_leak() {
    use moose_core::diagnostics::{
        ReportKind, SessionGuard, SessionInfo, UiHealthDetector, UiSurfaceRoute, UiWindowRole,
        sanitize_ui_health_stage, sanitize_ui_health_token, take_pending_crash_reports_in,
    };

    let _lock = DIAG_SESSION_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let dir = std::env::temp_dir().join(format!(
        "morf_ui_health_dead_click_{}_{}",
        std::process::id(),
        NEXT_UI_HEALTH_TEST_ID.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("create temp diag dir");
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());

    #[derive(Default)]
    struct ButtonsView {
        toggled: bool,
    }
    impl View for ButtonsView {
        fn build(&mut self, ui: &mut Ui) -> morf::El {
            if ui.clicked("working_toggle_btn") {
                self.toggled = !self.toggled;
            }
            let good_bg = if self.toggled {
                Color::from_rgb8(50, 200, 80)
            } else {
                Color::from_rgb8(80, 80, 80)
            };
            morf::col![
                block(120.0, 32.0)
                    .id("secret_dead_btn_pii")
                    .cursor(morf::prelude::Cursor::Pointer)
                    .fill(Color::from_rgb8(100, 100, 100)),
                block(120.0, 32.0)
                    .id("working_toggle_btn")
                    .cursor(morf::prelude::Cursor::Pointer)
                    .fill(good_bg),
                block(120.0, 32.0)
                    .id("disabled_btn")
                    .cursor(morf::prelude::Cursor::Pointer)
                    .disabled()
                    .fill(Color::from_rgb8(50, 50, 50)),
            ]
        }
    }

    let plugin_id = "com.matari.test.ui_health.dead_click";
    let guard = SessionGuard::begin_in(
        &dir,
        SessionInfo {
            plugin_id: plugin_id.to_owned(),
            plugin_name: "UiHealthDeadClick".to_owned(),
            plugin_version: "0.1.0".to_owned(),
            git_sha: "0000000".to_owned(),
            format: moose_core::HostFormat::Clap,
            host_name: "TestHost".to_owned(),
        },
    );

    let mut ed = open_ed(240, 140, 1.0, ButtonsView::default());
    ed.set_ui_health_identity(UiWindowRole::Main, UiSurfaceRoute::Embedded, 0);
    ed.bind_diagnostics_session(guard.handle());
    ed.set_ui_health_clock_ms(Some(0));
    let _ = ed.tick(0.0).expect("initial build");

    let m0 = NativeMods::default();
    let center = |ed: &MorfEditor<ButtonsView>, id: &str| {
        let r = ed.driver().ui().rect(id).expect("button rect");
        (r.x + r.w * 0.5, r.y + r.h * 0.5)
    };
    let (dx, dy) = center(&ed, "secret_dead_btn_pii");
    let (gx, gy) = center(&ed, "working_toggle_btn");
    let (dis_x, dis_y) = center(&ed, "disabled_btn");

    // Negative control 1: working button clicks produce scene diffs -> zero DeadClick reports.
    let mut t = 100u64;
    for _ in 0..4 {
        ed.set_ui_health_clock_ms(Some(t));
        ed.window_mut()
            .push_event(NativeEvent::PointerDown(NativeButton::Primary, gx, gy, m0));
        ed.window_mut()
            .push_event(NativeEvent::PointerUp(NativeButton::Primary, gx, gy, m0));
        let _ = ed.tick(1.0 / 60.0).expect("working click");
        t += 600;
        ed.set_ui_health_clock_ms(Some(t));
        let _ = ed.tick(0.6).expect("working settle");
        t += 100;
    }

    // Negative control 2: disabled button clicks -> zero DeadClick reports.
    for _ in 0..4 {
        ed.set_ui_health_clock_ms(Some(t));
        ed.window_mut().push_event(NativeEvent::PointerDown(
            NativeButton::Primary,
            dis_x,
            dis_y,
            m0,
        ));
        ed.window_mut().push_event(NativeEvent::PointerUp(
            NativeButton::Primary,
            dis_x,
            dis_y,
            m0,
        ));
        let _ = ed.tick(1.0 / 60.0).expect("disabled click");
        t += 300;
        ed.set_ui_health_clock_ms(Some(t));
        let _ = ed.tick(1.0 / 60.0).expect("disabled settle");
        t += 100;
    }

    // Negative control 3: drags (> 4 px) on dead button -> zero DeadClick reports.
    for _ in 0..4 {
        ed.set_ui_health_clock_ms(Some(t));
        ed.window_mut()
            .push_event(NativeEvent::PointerDown(NativeButton::Primary, dx, dy, m0));
        ed.window_mut()
            .push_event(NativeEvent::PointerMove(dx + 12.0, dy, m0));
        ed.window_mut()
            .push_event(NativeEvent::PointerUp(NativeButton::Primary, dx, dy, m0));
        let _ = ed.tick(1.0 / 60.0).expect("drag on dead btn");
        t += 300;
        ed.set_ui_health_clock_ms(Some(t));
        let _ = ed.tick(1.0 / 60.0).expect("drag settle");
        t += 100;
    }

    assert!(
        take_pending_crash_reports_in(&dir, plugin_id)
            .into_iter()
            .all(|r| r.report.kind != ReportKind::UiHealth),
        "negative controls must emit zero ui_health reports"
    );

    // Positive case: 3 clean primary click pairs on dead button within 8s -> emits DeadClick.
    // Space ticks by 0.6s on settle so ui.clock_s() treats them as separate single clicks
    // (not a rapid double-click sequence).
    for _ in 0..3 {
        ed.set_ui_health_clock_ms(Some(t));
        ed.window_mut()
            .push_event(NativeEvent::PointerDown(NativeButton::Primary, dx, dy, m0));
        ed.window_mut()
            .push_event(NativeEvent::PointerUp(NativeButton::Primary, dx, dy, m0));
        let _ = ed.tick(1.0 / 60.0).expect("dead click");
        t += 600;
        ed.set_ui_health_clock_ms(Some(t));
        let _ = ed.tick(0.6).expect("dead click settle");
        t += 100;
    }

    let reports = take_pending_crash_reports_in(&dir, plugin_id);
    let ui_health_reports: Vec<_> = reports
        .iter()
        .filter(|r| r.report.kind == ReportKind::UiHealth)
        .collect();
    assert_eq!(
        ui_health_reports.len(),
        1,
        "3 unmatched clean clicks on dead button must emit exactly 1 UiHealth report"
    );
    let pending = ui_health_reports[0];
    let rec = pending
        .report
        .ui_health
        .as_ref()
        .expect("ui_health payload present");
    assert_eq!(rec.detector, UiHealthDetector::DeadClick);
    assert_eq!(rec.stage, "ui.health.dead_click");
    assert_eq!(rec.reason, "unmatched_primary_click");
    assert_eq!(rec.evidence_class, "input_action_gap");
    assert_eq!(rec.window_role, UiWindowRole::Main);
    assert_eq!(rec.route, UiSurfaceRoute::Embedded);
    assert_eq!(sanitize_ui_health_stage(&rec.stage), rec.stage);
    assert_eq!(sanitize_ui_health_token(&rec.reason), rec.reason);
    assert_eq!(
        sanitize_ui_health_token(&rec.evidence_class),
        rec.evidence_class
    );
    assert!(rec.primary_downs >= 3);
    assert!(rec.primary_hits >= 3);
    assert!(rec.action_acks >= 4);
    let raw_json = pending.report.to_json();
    assert!(!raw_json.contains("secret_dead_btn_pii"));
    assert!(!raw_json.contains("working_toggle_btn"));

    // Negative control 4 (S1): a fresh unbound editor opened while another SessionGuard is
    // alive in-process must NEVER inherit PROCESS_ACTIVE_SESSION or emit ui_health records.
    let mut unbound = open_ed(200, 100, 1.0, IdleTestView);
    unbound.write_clipboard("secret_unbound_clip", |_, _| false);
    assert!(
        take_pending_crash_reports_in(&dir, plugin_id)
            .into_iter()
            .all(|r| r.report.kind != ReportKind::UiHealth),
        "fresh unbound MorfEditor must never emit via PROCESS_ACTIVE_SESSION fallback"
    );

    ed.close();
    unbound.close();
    drop(guard);
}

#[test]
fn ui_health_e2e_clipboard_write_and_async_read_failures() {
    use moose_core::diagnostics::{
        ReportKind, SessionGuard, SessionInfo, UiHealthDetector, UiSurfaceRoute, UiWindowRole,
        take_pending_crash_reports_in,
    };

    let _lock = DIAG_SESSION_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let dir = std::env::temp_dir().join(format!(
        "morf_ui_health_clipboard_{}_{}",
        std::process::id(),
        NEXT_UI_HEALTH_TEST_ID.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("create temp diag dir");
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());

    #[derive(Default)]
    struct ClipView {
        copy_once: bool,
        read_once: bool,
    }
    impl View for ClipView {
        fn build(&mut self, ui: &mut Ui) -> morf::El {
            if std::mem::take(&mut self.copy_once) {
                ui.set_clipboard("super_secret_clipboard_payload_1234");
            }
            if std::mem::take(&mut self.read_once) {
                ui.request_clipboard();
            }
            let _ = ui.take_clipboard_response();
            block(160.0, 80.0).id("clip_root").focusable()
        }
    }

    let plugin_id = "com.matari.test.ui_health.clipboard";
    let guard = SessionGuard::begin_in(
        &dir,
        SessionInfo {
            plugin_id: plugin_id.to_owned(),
            plugin_name: "UiHealthClipboard".to_owned(),
            plugin_version: "0.1.0".to_owned(),
            git_sha: "0000000".to_owned(),
            format: moose_core::HostFormat::Vst3,
            host_name: "TestHost".to_owned(),
        },
    );

    let mut ed = open_ed(160, 80, 1.0, ClipView::default());
    ed.set_ui_health_identity(UiWindowRole::Main, UiSurfaceRoute::Embedded, 0);
    ed.bind_diagnostics_session(guard.handle());
    ed.set_ui_health_clock_ms(Some(0));
    let _ = ed.tick(0.0).expect("initial build");

    // 1. Real clipboard_set() == false emits immediately with zero payload leakage.
    ed.window_mut()
        .set_headless_clipboard_set_result(Some(false));
    ed.driver.view_mut().copy_once = true;
    ed.driver.mark_dirty();
    let _ = ed.tick(1.0 / 60.0).expect("copy failure tick");

    let reports = take_pending_crash_reports_in(&dir, plugin_id);
    let write_rep = reports
        .iter()
        .find(|r| {
            r.report.kind == ReportKind::UiHealth
                && r.report.ui_health.as_ref().is_some_and(|u| {
                    u.detector == UiHealthDetector::ClipboardOrDialogSilentFailure
                        && u.reason == "clipboard_write_failed"
                })
        })
        .expect("clipboard_set() == false must emit ClipboardOrDialogSilentFailure");
    let rec = write_rep.report.ui_health.as_ref().expect("ui_health");
    assert_eq!(rec.stage, "ui.health.clipboard");
    assert_eq!(rec.evidence_class, "os_clipboard_result");
    assert!(
        !write_rep
            .report
            .to_json()
            .contains("super_secret_clipboard_payload_1234")
    );

    // 2. Normal empty async clipboard (Ready(None)) & superseded focus must NOT emit.
    for i in 0..3u64 {
        ed.set_ui_health_clock_ms(Some(1_000 + i * 200));
        let (tx, rx) = std::sync::mpsc::channel();
        ed.window_mut().set_headless_pending_clipboard(Some(rx));
        ed.driver.view_mut().read_once = true;
        ed.driver.mark_dirty();
        let _ = ed.tick(1.0 / 60.0).expect("request empty clipboard");
        tx.send(None).expect("send normal empty clipboard");
        let _ = ed.tick(1.0 / 60.0).expect("deliver empty clipboard");
    }
    // Superseded focus before disconnect must NOT emit.
    for i in 0..3u64 {
        ed.set_ui_health_clock_ms(Some(3_000 + i * 200));
        let (tx, rx) = std::sync::mpsc::channel();
        ed.window_mut().set_headless_pending_clipboard(Some(rx));
        ed.driver.view_mut().read_once = true;
        ed.driver.mark_dirty();
        let _ = ed.tick(1.0 / 60.0).expect("request before focus change");
        ed.window_mut().push_event(NativeEvent::FocusChanged(false));
        let _ = ed.tick(1.0 / 60.0).expect("focus change invalidates job");
        drop(tx);
        let _ = ed.tick(1.0 / 60.0).expect("post-invalidate tick");
    }
    assert!(
        take_pending_crash_reports_in(&dir, plugin_id)
            .into_iter()
            .all(|r| r.report.kind != ReportKind::UiHealth),
        "normal empty clipboard and superseded focus must emit zero reports"
    );

    // 3. Two non-empty-error async clipboard read failures (disconnect + timeout) within 30s -> emit.
    ed.set_ui_health_clock_ms(Some(5_000));
    let (tx_err, rx_err) = std::sync::mpsc::channel();
    ed.window_mut().set_headless_pending_clipboard(Some(rx_err));
    ed.driver.view_mut().read_once = true;
    ed.driver.mark_dirty();
    let _ = ed.tick(1.0 / 60.0).expect("async read 1");
    drop(tx_err); // worker disconnected without response
    let _ = ed.tick(1.0 / 60.0).expect("poll disconnect 1");

    ed.set_ui_health_clock_ms(Some(6_000));
    let (_tx_hang, rx_hang) = std::sync::mpsc::channel();
    ed.window_mut()
        .set_headless_pending_clipboard(Some(rx_hang));
    ed.driver.view_mut().read_once = true;
    ed.driver.mark_dirty();
    let _ = ed.tick(1.0 / 60.0).expect("async read 2");
    ed.set_ui_health_clock_ms(Some(8_500)); // > 2000ms timeout
    let _ = ed.tick(1.0 / 60.0).expect("poll timeout 2");

    let read_reports = take_pending_crash_reports_in(&dir, plugin_id);
    let read_rep = read_reports
        .iter()
        .find(|r| {
            r.report.kind == ReportKind::UiHealth
                && r.report.ui_health.as_ref().is_some_and(|u| {
                    u.detector == UiHealthDetector::ClipboardOrDialogSilentFailure
                        && u.reason == "clipboard_read_failed"
                })
        })
        .expect("2 async clipboard read failures/timeouts in 30s must emit");
    assert_eq!(
        read_rep.report.ui_health.as_ref().expect("ui_health").stage,
        "ui.health.clipboard"
    );

    ed.close();
    drop(guard);
}

#[test]
fn ui_health_e2e_focus_request_rejected_loop_and_child_window_identity() {
    use moose_core::diagnostics::{
        ReportKind, SessionGuard, SessionInfo, UiHealthDetector, UiSurfaceRoute, UiWindowRole,
        take_pending_crash_reports_in,
    };

    let _lock = DIAG_SESSION_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let dir = std::env::temp_dir().join(format!(
        "morf_ui_health_focus_{}_{}",
        std::process::id(),
        NEXT_UI_HEALTH_TEST_ID.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("create temp diag dir");
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());

    let plugin_id = "com.matari.test.ui_health.focus";
    let guard = SessionGuard::begin_in(
        &dir,
        SessionInfo {
            plugin_id: plugin_id.to_owned(),
            plugin_name: "UiHealthFocus".to_owned(),
            plugin_version: "0.1.0".to_owned(),
            git_sha: "0000000".to_owned(),
            format: moose_core::HostFormat::Au,
            host_name: "TestHost".to_owned(),
        },
    );

    let mut ed = open_ed(240, 100, 1.0, TextEditView::default());
    ed.set_ui_health_identity(UiWindowRole::Main, UiSurfaceRoute::Embedded, 0);
    ed.bind_diagnostics_session(guard.handle());
    ed.set_ui_health_clock_ms(Some(0));
    let _ = ed.tick(0.0).expect("initial build");

    let r = ed
        .driver()
        .ui()
        .rect("preset_name")
        .expect("preset_name rect");
    let (px, py) = (r.x + r.w * 0.5, r.y + r.h * 0.5);
    let m0 = NativeMods::default();

    // Negative control: single rejection that succeeds on retry emits ZERO reports.
    ed.window_mut()
        .set_headless_focus_request_result(Some(false));
    ed.set_ui_health_clock_ms(Some(100));
    ed.window_mut()
        .push_event(NativeEvent::PointerDown(NativeButton::Primary, px, py, m0));
    ed.window_mut()
        .push_event(NativeEvent::PointerUp(NativeButton::Primary, px, py, m0));
    let _ = ed.tick(1.0 / 60.0).expect("click 1 rejected");
    ed.window_mut()
        .set_headless_focus_request_result(Some(true));
    ed.window_mut().push_event(NativeEvent::Expose);
    let _ = ed.tick(1.0 / 60.0).expect("retry succeeded");
    assert!(
        take_pending_crash_reports_in(&dir, plugin_id)
            .into_iter()
            .all(|r| r.report.kind != ReportKind::UiHealth),
        "single rejection followed by retry success must emit zero reports"
    );

    // Positive case: 2 rejected explicit user focus clicks within 5s with zero accepted edits -> emit.
    ed.release_focus_to_parent();
    ed.window_mut()
        .set_headless_focus_request_result(Some(false));
    ed.set_ui_health_clock_ms(Some(1_000));
    ed.window_mut()
        .push_event(NativeEvent::PointerDown(NativeButton::Primary, px, py, m0));
    ed.window_mut()
        .push_event(NativeEvent::PointerUp(NativeButton::Primary, px, py, m0));
    let _ = ed.tick(1.0 / 60.0).expect("user focus click 1");

    ed.set_ui_health_clock_ms(Some(1_800));
    ed.window_mut()
        .push_event(NativeEvent::PointerDown(NativeButton::Primary, px, py, m0));
    ed.window_mut()
        .push_event(NativeEvent::PointerUp(NativeButton::Primary, px, py, m0));
    let _ = ed.tick(1.0 / 60.0).expect("user focus click 2");

    let reports = take_pending_crash_reports_in(&dir, plugin_id);
    let focus_rep = reports
        .iter()
        .find(|r| {
            r.report.kind == ReportKind::UiHealth
                && r.report.ui_health.as_ref().is_some_and(|u| {
                    u.detector == UiHealthDetector::FocusRequestRejectedLoop
                        && u.reason == "focus_request_rejected"
                })
        })
        .expect("2 rejected user focus clicks on text field within 5s must emit");
    let rec = focus_rep.report.ui_health.as_ref().expect("ui_health");
    assert_eq!(rec.stage, "ui.health.focus");
    assert_eq!(rec.evidence_class, "native_responder_gap");
    assert!(!focus_rep.report.to_json().contains("preset_name"));

    // Verify child window manager stamps explicit FloatingWindowRole (NOT title sniffing),
    // NativeChild route, and ordinal.
    let mut mgr = crate::PluginWindowManager::new(morf_os::WindowCaps {
        windows: true,
        ..morf_os::WindowCaps::default()
    });
    mgr.bind_diagnostics_session(guard.handle());
    // Localized German title + explicit FloatingWindowRole::Settings -> UiWindowRole::Settings.
    let req_settings = morf_os::WindowRequest {
        title: "Einstellungen".to_owned(),
        size: (320, 240),
        min_size: (200, 160),
        resizable: true,
        backdrop: Backdrop::Opaque,
        placement: morf_os::Placement::Centered,
        focus: true,
    };
    let opened_settings = mgr
        .open_with_view_role(
            ed.window(),
            req_settings,
            morf_os::FloatingWindowRole::Settings,
            UserIntent::from_input(1, 1),
            IdleTestView,
        )
        .expect("open child settings window");
    assert_eq!(opened_settings.id.get(), 1);
    let child_ctx = mgr
        .child_ui_health_context(opened_settings.id)
        .expect("child ui_health context");
    assert_eq!(child_ctx.window_role, UiWindowRole::Settings);
    assert_eq!(child_ctx.route, UiSurfaceRoute::NativeChild);
    assert_eq!(child_ctx.window_ordinal, 1);
    assert!(child_ctx.surface_epoch >= 1);

    // English "Audio Settings" title without explicit role -> defaults to Popup (no sniffing!).
    let req_default = morf_os::WindowRequest {
        title: "Audio Settings".to_owned(),
        size: (320, 240),
        min_size: (200, 160),
        resizable: true,
        backdrop: Backdrop::Opaque,
        placement: morf_os::Placement::Centered,
        focus: true,
    };
    let opened_default = mgr
        .open_with_view(
            ed.window(),
            req_default,
            UserIntent::from_input(2, 2),
            IdleTestView,
        )
        .expect("open default popup child");
    let default_ctx = mgr
        .child_ui_health_context(opened_default.id)
        .expect("default popup context");
    assert_eq!(default_ctx.window_role, UiWindowRole::Popup);
    assert_eq!(default_ctx.window_ordinal, 2);

    // Explicit Inspector role maps cleanly to UiWindowRole::Popup.
    let req_inspector = morf_os::WindowRequest {
        title: "Inspector".to_owned(),
        size: (320, 240),
        min_size: (200, 160),
        resizable: true,
        backdrop: Backdrop::Opaque,
        placement: morf_os::Placement::Centered,
        focus: true,
    };
    let opened_inspector = mgr
        .open_with_view_role(
            ed.window(),
            req_inspector,
            morf_os::FloatingWindowRole::Inspector,
            UserIntent::from_input(3, 3),
            IdleTestView,
        )
        .expect("open inspector child");
    assert_eq!(
        mgr.child_ui_health_context(opened_inspector.id)
            .expect("inspector context")
            .window_role,
        UiWindowRole::Popup
    );
    mgr.close_all();

    ed.close();
    drop(guard);
}

#[test]
fn ui_health_e2e_tiny_viewport_and_frame_stall() {
    use moose_core::diagnostics::{
        ReportKind, SessionGuard, SessionInfo, UiHealthDetector, UiSurfaceRoute, UiWindowRole,
        take_pending_crash_reports_in,
    };

    let _lock = DIAG_SESSION_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let dir = std::env::temp_dir().join(format!(
        "morf_ui_health_vp_stall_{}_{}",
        std::process::id(),
        NEXT_UI_HEALTH_TEST_ID.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("create temp diag dir");
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());

    let plugin_id = "com.matari.test.ui_health.vp_stall";
    let guard = SessionGuard::begin_in(
        &dir,
        SessionInfo {
            plugin_id: plugin_id.to_owned(),
            plugin_name: "UiHealthVpStall".to_owned(),
            plugin_version: "0.1.0".to_owned(),
            git_sha: "0000000".to_owned(),
            format: moose_core::HostFormat::Standalone,
            host_name: "TestHost".to_owned(),
        },
    );

    let mut ed = open_ed(800, 500, 1.0, IdleTestView);
    ed.set_ui_health_identity(UiWindowRole::Main, UiSurfaceRoute::Standalone, 0);
    ed.bind_diagnostics_session(guard.handle());
    ed.set_ui_health_clock_ms(Some(0));
    let _ = ed.tick(0.0).expect("initial build");

    // Tiny viewport while explicitly hidden must NOT emit.
    let tiny_vis = morf_os::WindowVisibilitySnapshot {
        view_hidden: false,
        has_window: true,
        occlusion_bits: 0x2,
        view_w: 1,
        view_h: 500,
        layer_w: 1,
        layer_h: 500,
        drawable_w: 1,
        drawable_h: 500,
    };
    ed.window_mut()
        .set_headless_visibility_snapshot(Some(tiny_vis));
    ed.set_visible(false);
    for ts in [1_000u64, 2_500, 4_500] {
        ed.set_ui_health_clock_ms(Some(ts));
        let _ = ed.tick(1.0 / 60.0).expect("hidden tick");
    }
    assert!(
        take_pending_crash_reports_in(&dir, plugin_id)
            .into_iter()
            .all(|r| r.report.kind != ReportKind::UiHealth),
        "explicitly hidden tiny viewport must emit zero reports"
    );

    // Visible eligible tiny viewport across >= 3 snapshots spanning >= 3_000 ms -> emits!
    ed.set_visible(true);
    for ts in [10_000u64, 11_500, 13_200] {
        ed.set_ui_health_clock_ms(Some(ts));
        let _ = ed.tick(1.0 / 60.0).expect("visible tiny tick");
    }
    let vp_reports = take_pending_crash_reports_in(&dir, plugin_id);
    let vp_rep = vp_reports
        .iter()
        .find(|r| {
            r.report.kind == ReportKind::UiHealth
                && r.report.ui_health.as_ref().is_some_and(|u| {
                    u.detector == UiHealthDetector::StuckZeroOrTinyViewport
                        && u.reason == "tiny_viewport_while_visible"
                })
        })
        .expect("visible tiny viewport across 3 snapshots / 3s must emit");
    let vp_rec = vp_rep.report.ui_health.as_ref().expect("ui_health");
    assert_eq!(vp_rec.expected_size, [800, 500]);
    assert_eq!(vp_rec.actual_size, [1, 500]);
    assert_eq!(vp_rec.route, UiSurfaceRoute::Standalone);
    assert!(vp_rec.surface_epoch >= 2);

    // Restore normal viewport and test MainThreadFrameStall on active interaction tick.
    ed.window_mut().set_headless_visibility_snapshot(None);
    ed.set_ui_health_clock_ms(Some(20_000));
    ed.set_ui_health_frame_ms_override(Some(2_400));
    ed.window_mut()
        .push_event(NativeEvent::PointerMove(20.0, 20.0, NativeMods::default()));
    ed.driver.mark_dirty();
    let _ = ed.tick(1.0 / 60.0).expect("stalled active tick");

    let stall_reports = take_pending_crash_reports_in(&dir, plugin_id);
    let stall_rep = stall_reports
        .iter()
        .find(|r| {
            r.report.kind == ReportKind::UiHealth
                && r.report.ui_health.as_ref().is_some_and(|u| {
                    u.detector == UiHealthDetector::MainThreadFrameStall
                        && u.reason == "frame_budget_exceeded"
                })
        })
        .expect("2400ms active frame must emit MainThreadFrameStall");
    let stall_rec = stall_rep.report.ui_health.as_ref().expect("ui_health");
    assert_eq!(stall_rec.stage, "ui.health.frame_stall");
    assert_eq!(stall_rec.evidence_class, "frame_timing_histogram");
    assert_eq!(stall_rec.stall_bins[9], 1);

    ed.close();
    drop(guard);
}

#[test]
fn ui_health_jester_regressions_session_rebind_two_editor_isolation_and_dead_click_edge_cases() {
    use moose_core::diagnostics::{
        SessionGuard, SessionInfo, UiHealthDetector, UiSurfaceRoute, UiWindowRole,
    };

    let _lock = DIAG_SESSION_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let dir = std::env::temp_dir().join(format!(
        "morf_ui_health_jester_d1_{}_{}",
        std::process::id(),
        NEXT_UI_HEALTH_TEST_ID.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("create temp diag dir");
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());

    let make_session = |id: &str| {
        SessionGuard::begin_in(
            &dir,
            SessionInfo {
                plugin_id: id.to_owned(),
                plugin_name: id.to_owned(),
                plugin_version: "0.1.0".to_owned(),
                git_sha: "0000000".to_owned(),
                format: moose_core::HostFormat::Clap,
                host_name: "TestHost".to_owned(),
            },
        )
    };
    let id_a = "com.matari.test.ui_health.jester.a";
    let id_b = "com.matari.test.ui_health.jester.b";
    let guard_a = make_session(id_a);
    let guard_b = make_session(id_b);

    // Animated meter + dead button + already-selected tab + double-click target.
    struct AnimatedMeterDeadClickView {
        frame: u32,
    }
    impl View for AnimatedMeterDeadClickView {
        fn wants_frame(&self) -> bool {
            true
        }
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            self.frame = self.frame.wrapping_add(1);
            let meter_w = 10.0 + ((self.frame % 40) as f32) * 2.0;
            morf::col![
                block(120.0, 28.0)
                    .id("dead_beside_meter")
                    .cursor(morf::prelude::Cursor::Pointer)
                    .fill(Color::from_rgb8(90, 90, 90)),
                block(120.0, 28.0)
                    .id("selected_tab_btn")
                    .control(morf::A11y::new("General", morf::A11yRole::Tab).value("selected"))
                    .fill(Color::from_rgb8(70, 120, 200)),
                // Continuously mutating unrelated named animated control (NOT even A11yRole::Meter)
                // elsewhere in the tree — must NOT mask a dead click on `dead_beside_meter`!
                block(meter_w, 16.0)
                    .id("unrelated_animated_named_badge")
                    .fill(Color::from_rgb8(40, 220, 80)),
            ]
        }
    }

    // Editor B mutates URL / action scope every build to prove D1.1 two-editor isolation.
    struct NoisyEditorBView {
        trigger: bool,
    }
    impl View for NoisyEditorBView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            if std::mem::take(&mut self.trigger) {
                crate::kit::open_url("https://example.com");
                crate::ui_health::record_editor_action_ack();
            }
            block(120.0, 40.0).id("ed_b_btn")
        }
    }

    let sink_a = Rc::new(RefCell::new(Vec::new()));
    let mut ed_a = open_ed(240, 120, 1.0, AnimatedMeterDeadClickView { frame: 0 });
    ed_a.set_ui_health_identity(UiWindowRole::Main, UiSurfaceRoute::Embedded, 0);
    ed_a.bind_diagnostics_session(guard_a.handle());
    ed_a.set_ui_health_test_sink(Rc::clone(&sink_a));
    ed_a.set_ui_health_clock_ms(Some(0));
    let _ = ed_a.tick(0.0).expect("init ed_a");

    let sink_b = Rc::new(RefCell::new(Vec::new()));
    let mut ed_b = open_ed(160, 80, 1.0, NoisyEditorBView { trigger: false });
    ed_b.set_ui_health_identity(UiWindowRole::Main, UiSurfaceRoute::Embedded, 0);
    ed_b.bind_diagnostics_session(guard_b.handle());
    ed_b.set_ui_health_test_sink(Rc::clone(&sink_b));
    ed_b.set_ui_health_clock_ms(Some(0));
    let _ = ed_b.tick(0.0).expect("init ed_b");

    let m0 = NativeMods::default();
    let rect_center = |r: morf::Rect| (r.x + r.w * 0.5, r.y + r.h * 0.5);
    let (dx, dy) = rect_center(
        ed_a.driver()
            .ui()
            .rect("dead_beside_meter")
            .expect("dead rect"),
    );
    let (tx, ty) = rect_center(
        ed_a.driver()
            .ui()
            .rect("selected_tab_btn")
            .expect("tab rect"),
    );

    // D1.2 negative control: repeated clicks on already-selected tab emit ZERO DeadClick.
    let mut t = 100u64;
    for _ in 0..4 {
        ed_a.set_ui_health_clock_ms(Some(t));
        ed_a.window_mut()
            .push_event(NativeEvent::PointerDown(NativeButton::Primary, tx, ty, m0));
        ed_a.window_mut()
            .push_event(NativeEvent::PointerUp(NativeButton::Primary, tx, ty, m0));
        let _ = ed_a.tick(1.0 / 60.0).expect("tab click");
        t += 300;
        ed_a.set_ui_health_clock_ms(Some(t));
        let _ = ed_a.tick(1.0 / 60.0).expect("tab settle");
        t += 300;
    }
    // D1.2 negative control: double-click sequences at 350 ms (inside 500 ms window, before
    // 550 ms settle) on dead button are excluded cleanly without premature click-1 settlement.
    for _ in 0..4 {
        ed_a.set_ui_health_clock_ms(Some(t));
        ed_a.window_mut()
            .push_event(NativeEvent::PointerDown(NativeButton::Primary, dx, dy, m0));
        ed_a.window_mut()
            .push_event(NativeEvent::PointerUp(NativeButton::Primary, dx, dy, m0));
        let _ = ed_a.tick(1.0 / 60.0).expect("dbl 1");
        t += 350;
        ed_a.set_ui_health_clock_ms(Some(t));
        ed_a.window_mut()
            .push_event(NativeEvent::PointerDown(NativeButton::Primary, dx, dy, m0));
        ed_a.window_mut()
            .push_event(NativeEvent::PointerUp(NativeButton::Primary, dx, dy, m0));
        let _ = ed_a.tick(1.0 / 60.0).expect("dbl 2");
        t += 700;
        ed_a.set_ui_health_clock_ms(Some(t));
        let _ = ed_a.tick(0.6).expect("dbl settle");
        t += 700;
    }
    assert!(
        sink_a.borrow().is_empty(),
        "already-selected tab clicks and 350 ms double-clicks must emit zero DeadClick"
    );

    // S1.1: accumulate 2 dead clicks under session A, rebind to session B, then 1 more click
    // must NOT fire into session B (state reset on rebind!).
    for _ in 0..2 {
        ed_a.set_ui_health_clock_ms(Some(t));
        ed_a.window_mut()
            .push_event(NativeEvent::PointerDown(NativeButton::Primary, dx, dy, m0));
        ed_a.window_mut()
            .push_event(NativeEvent::PointerUp(NativeButton::Primary, dx, dy, m0));
        let _ = ed_a.tick(0.6).expect("pre-rebind click");
        t += 600;
        ed_a.set_ui_health_clock_ms(Some(t));
        let _ = ed_a.tick(0.6).expect("pre-rebind settle");
        t += 600;
    }
    ed_a.bind_diagnostics_session(guard_b.handle());
    ed_a.set_ui_health_clock_ms(Some(t));
    ed_a.window_mut()
        .push_event(NativeEvent::PointerDown(NativeButton::Primary, dx, dy, m0));
    ed_a.window_mut()
        .push_event(NativeEvent::PointerUp(NativeButton::Primary, dx, dy, m0));
    let _ = ed_a.tick(0.6).expect("post-rebind click 1");
    t += 600;
    ed_a.set_ui_health_clock_ms(Some(t));
    let _ = ed_a.tick(0.6).expect("post-rebind settle 1");
    assert!(
        sink_a.borrow().is_empty() && sink_b.borrow().is_empty(),
        "session rebind must reset prior dead-click history"
    );

    // D1.1 + D1.2 positive: rebind back to A; while Editor B fires URL/param/window acks
    // AND Editor A's unrelated animated named badge mutates every frame, 3 clean clicks on
    // dead_beside_meter MUST still emit DeadClick to session A!
    ed_a.bind_diagnostics_session(guard_a.handle());
    t += 600;
    for _ in 0..3 {
        ed_a.set_ui_health_clock_ms(Some(t));
        ed_a.window_mut()
            .push_event(NativeEvent::PointerDown(NativeButton::Primary, dx, dy, m0));
        ed_a.window_mut()
            .push_event(NativeEvent::PointerUp(NativeButton::Primary, dx, dy, m0));
        let _ = ed_a.tick(0.6).expect("dead click beside meter");
        // Editor B performs actions between Editor A's click and settlement!
        ed_b.driver.view_mut().trigger = true;
        ed_b.driver.mark_dirty();
        let _ = ed_b.tick(1.0 / 60.0).expect("editor B action");
        t += 600;
        ed_a.set_ui_health_clock_ms(Some(t));
        let _ = ed_a.tick(0.6).expect("dead click settle beside meter");
        t += 600;
    }
    assert!(
        sink_a
            .borrow()
            .iter()
            .any(|u| u.detector == UiHealthDetector::DeadClick),
        "Editor A must still detect DeadClick beside animating meter despite Editor B activity"
    );

    ed_a.close();
    ed_b.close();
    drop(guard_b);
    drop(guard_a);
}

#[test]
fn ui_health_jester_regressions_focus_unfocused_click_unconsumed_edit_and_late_clipboard() {
    use moose_core::diagnostics::{
        SessionGuard, SessionInfo, UiHealthDetector, UiSurfaceRoute, UiWindowRole,
    };

    let _lock = DIAG_SESSION_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let dir = std::env::temp_dir().join(format!(
        "morf_ui_health_jester_d2_d3_{}_{}",
        std::process::id(),
        NEXT_UI_HEALTH_TEST_ID.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("create temp diag dir");
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());

    let plugin_id = "com.matari.test.ui_health.jester.d2d3";
    let guard = SessionGuard::begin_in(
        &dir,
        SessionInfo {
            plugin_id: plugin_id.to_owned(),
            plugin_name: "JesterD2D3".to_owned(),
            plugin_version: "0.1.0".to_owned(),
            git_sha: "0000000".to_owned(),
            format: moose_core::HostFormat::Vst3,
            host_name: "TestHost".to_owned(),
        },
    );

    // Text field that ignores typed keys when `consume_edits == false`, and collects pastes.
    #[derive(Default)]
    struct TextBoxView {
        consume_edits: bool,
        pastes: Vec<String>,
    }
    impl View for TextBoxView {
        fn claims_key(&self, _key: &morf::Key, _mods: morf::Mods) -> bool {
            // Intentionally claims keys BEFORE logical focus lands (tests D2 pre-focus click!).
            true
        }
        fn build(&mut self, ui: &mut Ui) -> morf::El {
            if self.consume_edits {
                let _ = ui.take_text("search_box");
            }
            if let Some(p) = ui.take_paste() {
                self.pastes.push(p);
            }
            block(160.0, 32.0)
                .id("search_box")
                .control(morf::A11y::new("Search", morf::A11yRole::TextBox))
                .fill(Color::from_rgb8(40, 40, 40))
        }
    }

    let sink = Rc::new(RefCell::new(Vec::new()));
    let mut ed = open_ed(200, 80, 1.0, TextBoxView::default());
    ed.set_ui_health_identity(UiWindowRole::Main, UiSurfaceRoute::Embedded, 0);
    ed.bind_diagnostics_session(guard.handle());
    ed.set_ui_health_test_sink(Rc::clone(&sink));
    ed.window_mut()
        .set_headless_focus_request_result(Some(false));
    ed.set_ui_health_clock_ms(Some(0));
    let _ = ed.tick(0.0).expect("initial build (unfocused)");
    assert_eq!(ed.driver().ui().focused_id(), None);

    let r = ed.driver().ui().rect("search_box").expect("box rect");
    let (bx, by) = (r.x + r.w * 0.5, r.y + r.h * 0.5);
    let m0 = NativeMods::default();

    // D2: Click #1 on UNFOCUSED text field while view claims keys -> rejection #1 must be
    // attributed AFTER logical focus lands on `search_box`!
    ed.set_ui_health_clock_ms(Some(100));
    ed.window_mut()
        .push_event(NativeEvent::PointerDown(NativeButton::Primary, bx, by, m0));
    ed.window_mut()
        .push_event(NativeEvent::PointerUp(NativeButton::Primary, bx, by, m0));
    let _ = ed
        .tick(1.0 / 60.0)
        .expect("click 1 on unfocused text field");
    assert!(ed.driver().ui().focus_is_text());

    // D2: Push a KeyDown that the broken widget IGNORES (never calls take_text) -> must NOT
    // falsely acknowledge an accepted edit!
    ed.set_ui_health_clock_ms(Some(300));
    ed.window_mut().push_event(NativeEvent::KeyDown {
        key: NativeKey::Char('a'),
        code: None,
        text: "a".into(),
        mods: m0,
        repeat: false,
    });
    let _ = ed.tick(1.0 / 60.0).expect("unconsumed key tick");

    // D2: Click #2 within 5s -> MUST emit FocusRequestRejectedLoop!
    ed.set_ui_health_clock_ms(Some(800));
    ed.window_mut()
        .push_event(NativeEvent::PointerDown(NativeButton::Primary, bx, by, m0));
    ed.window_mut()
        .push_event(NativeEvent::PointerUp(NativeButton::Primary, bx, by, m0));
    let _ = ed.tick(1.0 / 60.0).expect("click 2 on text field");
    assert!(
        sink.borrow()
            .iter()
            .any(|u| u.detector == UiHealthDetector::FocusRequestRejectedLoop),
        "unfocused click #1 + unconsumed key + click #2 must emit FocusRequestRejectedLoop"
    );

    // D3: Non-destructive 2s timeout observation — a slow paste past 2_000 ms reports timeout
    // once, stays armed, and STILL delivers when the OS clipboard responds late!
    let cmd = NativeMods {
        ctrl: !cfg!(target_os = "macos"),
        meta: cfg!(target_os = "macos"),
        ..NativeMods::default()
    };
    let (tx_late, rx_late) = std::sync::mpsc::channel();
    ed.window_mut()
        .set_headless_pending_clipboard_result(Some(rx_late));
    ed.set_ui_health_clock_ms(Some(10_000));
    ed.window_mut().push_event(NativeEvent::KeyDown {
        key: NativeKey::Char('v'),
        code: None,
        text: "v".into(),
        mods: cmd,
        repeat: false,
    });
    let _ = ed.tick(1.0 / 60.0).expect("start slow paste");
    ed.set_ui_health_clock_ms(Some(12_500)); // >= 2_000 ms diagnostic timeout
    let _ = ed
        .tick(1.0 / 60.0)
        .expect("observe timeout non-destructively");
    // Now the slow OS clipboard completes late -> MUST still deliver!
    tx_late
        .send(morf_os::ClipboardReadResult::Ready(Some(
            "LATE_PASTE_OK".into(),
        )))
        .expect("send late paste");
    ed.set_ui_health_clock_ms(Some(12_600));
    let _ = ed.tick(1.0 / 60.0).expect("deliver late paste");
    assert_eq!(
        ed.driver().view().pastes,
        vec!["LATE_PASTE_OK"],
        "diagnostic 2s timeout observation must NOT discard a late-succeeding paste"
    );

    // D3: Typed native ClipboardReadResult::Failed emits after 2 failures within 30s
    // (1 from timeout above + 1 typed Failed right now -> emits!).
    let (tx_fail, rx_fail) = std::sync::mpsc::channel();
    ed.window_mut()
        .set_headless_pending_clipboard_result(Some(rx_fail));
    ed.set_ui_health_clock_ms(Some(13_000));
    ed.window_mut().push_event(NativeEvent::KeyDown {
        key: NativeKey::Char('v'),
        code: None,
        text: "v".into(),
        mods: cmd,
        repeat: false,
    });
    let _ = ed.tick(1.0 / 60.0).expect("start failing paste");
    tx_fail
        .send(morf_os::ClipboardReadResult::Failed)
        .expect("send typed failure");
    let _ = ed.tick(1.0 / 60.0).expect("poll typed failure");
    assert!(
        sink.borrow().iter().any(|u| {
            u.detector == UiHealthDetector::ClipboardOrDialogSilentFailure
                && u.reason == "clipboard_read_failed"
        }),
        "timeout + typed ClipboardReadResult::Failed within 30s must emit"
    );

    // D3: Bound stale_clipboard_jobs to <= MAX_STALE_CLIPBOARD_JOBS (4).
    let mut kept_senders = Vec::new();
    for i in 0..10 {
        let (tx, rx) = std::sync::mpsc::channel::<morf_os::ClipboardReadResult>();
        kept_senders.push(tx);
        ed.push_stale_clipboard_job(morf_os::ClipboardJob::from_result_receiver(rx));
        assert!(
            ed.stale_clipboard_jobs.len() <= MAX_STALE_CLIPBOARD_JOBS,
            "stale_clipboard_jobs exceeded cap on push {i}"
        );
    }
    assert_eq!(ed.stale_clipboard_jobs.len(), MAX_STALE_CLIPBOARD_JOBS);

    ed.close();
    drop(kept_senders);
    drop(guard);
}

#[test]
fn ui_health_jester_regressions_hidpi_viewport_passive_anim_modal_wait_and_cancel_builds() {
    use moose_core::diagnostics::{
        SessionGuard, SessionInfo, UiHealthDetector, UiSurfaceRoute, UiWindowRole,
    };

    let _lock = DIAG_SESSION_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let dir = std::env::temp_dir().join(format!(
        "morf_ui_health_jester_d4_d5_d6_{}_{}",
        std::process::id(),
        NEXT_UI_HEALTH_TEST_ID.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("create temp diag dir");
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());

    let plugin_id = "com.matari.test.ui_health.jester.d456";
    let guard = SessionGuard::begin_in(
        &dir,
        SessionInfo {
            plugin_id: plugin_id.to_owned(),
            plugin_name: "JesterD456".to_owned(),
            plugin_version: "0.1.0".to_owned(),
            git_sha: "0000000".to_owned(),
            format: moose_core::HostFormat::Standalone,
            host_name: "TestHost".to_owned(),
        },
    );

    // D4: 2x HiDPI tiny viewport — expected 400x300 pt, resized to physical 4x4 px = logical 2x2 pt!
    let sink = Rc::new(RefCell::new(Vec::new()));
    let mut ed_hidpi = open_ed(400, 300, 2.0, IdleTestView);
    ed_hidpi.set_ui_health_identity(UiWindowRole::Main, UiSurfaceRoute::Standalone, 0);
    ed_hidpi.bind_diagnostics_session(guard.handle());
    ed_hidpi.set_ui_health_test_sink(Rc::clone(&sink));
    ed_hidpi.set_ui_health_clock_ms(Some(0));
    let _ = ed_hidpi.tick(0.0).expect("init 2x hidpi");
    // Shrink native window to physical 4x4 px at 2x scale (= logical 2x2 pt).
    ed_hidpi.window_mut().resize(4, 4);
    let vis = ed_hidpi
        .window()
        .surface_visibility_snapshot()
        .expect("headless snapshot");
    assert_eq!(
        (vis.view_w, vis.view_h),
        (2, 2),
        "4x4 px at 2x = 2x2 logical pt"
    );
    assert_eq!((vis.drawable_w, vis.drawable_h), (4, 4));
    for ts in [1_000u64, 2_600, 4_200] {
        ed_hidpi.set_ui_health_clock_ms(Some(ts));
        let _ = ed_hidpi.tick(1.0 / 60.0).expect("hidpi tiny tick");
    }
    {
        let vp_reports = sink.borrow();
        let vp_rec = vp_reports
            .iter()
            .find(|u| u.detector == UiHealthDetector::StuckZeroOrTinyViewport)
            .expect(
                "physical 4x4 px at 2x scale (= logical 2x2 pt) must emit StuckZeroOrTinyViewport",
            );
        assert_eq!(vp_rec.expected_size, [400, 300]);
        assert_eq!(vp_rec.actual_size, [2, 2]);
    }
    sink.borrow_mut().clear();
    ed_hidpi.close();

    // D4 negative control: attached window with expected_size < 64x64 must NOT emit.
    let mut small_ed = open_ed(32, 32, 1.0, IdleTestView);
    small_ed.bind_diagnostics_session(guard.handle());
    small_ed.set_ui_health_test_sink(Rc::clone(&sink));
    small_ed.window_mut().resize(1, 1);
    for ts in [1_000u64, 2_600, 4_200] {
        small_ed.set_ui_health_clock_ms(Some(ts));
        let _ = small_ed.tick(1.0 / 60.0).expect("small expected tick");
    }
    assert!(
        sink.borrow().is_empty(),
        "expected_size < 64x64 must NOT bypass 64x64 floor even when attached"
    );
    small_ed.close();

    // D5: Passive animation (no user input) and modal-suspended active tick must NOT emit.
    struct PassiveAndModalView {
        enter_modal: bool,
    }
    impl View for PassiveAndModalView {
        fn wants_frame(&self) -> bool {
            true
        }
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            if std::mem::take(&mut self.enter_modal) {
                let _modal_guard = crate::suspend_ui_health_modal_wait();
            }
            block(200.0, 120.0).id("passive_root")
        }
    }
    let mut ed_stall = open_ed(200, 120, 1.0, PassiveAndModalView { enter_modal: false });
    ed_stall.bind_diagnostics_session(guard.handle());
    ed_stall.set_ui_health_test_sink(Rc::clone(&sink));
    ed_stall.set_ui_health_clock_ms(Some(0));
    let _ = ed_stall.tick(0.0).expect("init stall ed");

    // Passive animation only (no user input) + 2_500 ms frame -> ZERO stall emission!
    ed_stall.set_ui_health_clock_ms(Some(1_000));
    ed_stall.set_ui_health_frame_ms_override(Some(2_500));
    let _ = ed_stall.tick(1.0 / 60.0).expect("passive anim slow tick");

    // Active user input WITH blocking modal wait guard + 2_500 ms frame -> ZERO stall emission!
    ed_stall.set_ui_health_clock_ms(Some(2_000));
    ed_stall.set_ui_health_frame_ms_override(Some(2_500));
    ed_stall.driver.view_mut().enter_modal = true;
    ed_stall
        .window_mut()
        .push_event(NativeEvent::PointerMove(20.0, 20.0, NativeMods::default()));
    let _ = ed_stall
        .tick(1.0 / 60.0)
        .expect("modal suspended active tick");

    assert!(
        sink.borrow().is_empty(),
        "passive animation and modal-suspended ticks must emit zero MainThreadFrameStall"
    );
    ed_stall.close();

    // D6.1: Geometry-lane-only frames (full_build == false) do NOT count toward cancel watch,
    // while a static surviving capture requests a genuine 2nd full build once >= 250 ms elapses.
    let mut mon = crate::ui_health::UiHealthMonitor::new(
        crate::ui_health::UiHealthContext::default(),
        [400, 300],
    );
    mon.on_cancel_or_buttons_clear(1_000);
    // 1 genuine full build.
    assert!(
        mon.on_cancel_watch_step(1_016, true, true, true, true)
            .is_none()
    );
    // 5 geometry-lane-only frames (`built == false`) spanning > 250 ms must NOT emit!
    for step in 1..=5u64 {
        assert!(
            mon.on_cancel_watch_step(1_016 + step * 100, true, false, true, true)
                .is_none(),
            "geometry-lane-only frame must not count as a genuine full build"
        );
    }
    assert!(
        mon.needs_followup_full_build(1_600, true, true),
        "static surviving capture must schedule a genuine 2nd full build"
    );
    let rec = mon
        .on_cancel_watch_step(1_600, true, true, true, true)
        .expect("2nd genuine full build >= 250ms after cancel must emit");
    assert_eq!(rec.detector, UiHealthDetector::TouchOrPointerCancelStuck);

    drop(guard);
}

#[test]
fn ui_health_round2_regressions_wake_deadlines_field_b_focus_eviction_and_drag_modal_suspend() {
    use moose_core::diagnostics::{
        ReportKind, SessionGuard, SessionInfo, UiHealthDetector, UiSurfaceRoute, UiWindowRole,
        take_pending_crash_reports_in,
    };

    let _lock = DIAG_SESSION_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let dir = std::env::temp_dir().join(format!(
        "morf_ui_health_r2_{}_{}",
        std::process::id(),
        NEXT_UI_HEALTH_TEST_ID.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("create temp diag dir");
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());

    let plugin_id = "com.matari.test.ui_health.round2";
    let guard = SessionGuard::begin_in(
        &dir,
        SessionInfo {
            plugin_id: plugin_id.to_owned(),
            plugin_name: "UiHealthR2".to_owned(),
            plugin_version: "0.1.0".to_owned(),
            git_sha: "0000000".to_owned(),
            format: moose_core::HostFormat::Clap,
            host_name: "TestHost".to_owned(),
        },
    );
    let refresh = Duration::from_millis(16);
    let m0 = NativeMods::default();

    // 1. S1: Unbound PluginEditor opened while another SessionGuard is alive in-process
    // (`PROCESS_ACTIVE_SESSION` active) MUST NOT inherit `PROCESS_ACTIVE_SESSION` for ui_health_v1!
    {
        use moose_core::Editor as _;
        let mut plugin_ed =
            crate::plugin::PluginEditor::new("UnboundPluginS1", (200, 120), (100, 80), |_ctx| {
                IdleTestView
            });
        let win = NativeWindow::open(ParentWindow::Headless, 200, 120, "UnboundPluginS1")
            .expect("headless win");
        let ctx =
            moose_core::editor::for_test_params(Arc::new(moose_params::DynamicParams::<0>::new()));
        plugin_ed.open_embedded_window(Ok(win), ctx);
        // Trigger an immediate clipboard write failure on the unbound editor's underlying MorfEditor.
        let ran = plugin_ed.with_active_embedded_editor_for_test(|ed| {
            ed.write_clipboard("secret_unbound_plugin_clip", |_, _| false);
        });
        assert!(ran.is_some(), "embedded editor should be active");
        plugin_ed.close();
        assert!(
            take_pending_crash_reports_in(&dir, plugin_id)
                .into_iter()
                .all(|r| r.report.kind != ReportKind::UiHealth),
            "unbound PluginEditor must NEVER promote PROCESS_ACTIVE_SESSION into ui_health_v1"
        );

        // S1 non-sticky explicit ownership: reusing an explicitly bound `PluginWindowManager`
        // with an implicit `EditorWindows` slot MUST clear stale explicit ownership on both
        // existing and newly opened popups so neither emits `ui_health_v1` to either session!
        let plugin_id_a = "com.matari.test.ui_health.round3.s1_mgr_a";
        let guard_a = SessionGuard::begin_in(
            &dir,
            SessionInfo {
                plugin_id: plugin_id_a.to_owned(),
                plugin_name: "MgrExplicitA".to_owned(),
                plugin_version: "0.1.0".to_owned(),
                git_sha: "0000000".to_owned(),
                format: moose_core::HostFormat::Clap,
                host_name: "TestHost".to_owned(),
            },
        );
        let owner = NativeWindow::open(ParentWindow::Headless, 200, 120, "OwnerS1")
            .expect("owner headless");
        let full_caps = morf_os::WindowCaps {
            windows: true,
            ..morf_os::WindowCaps::default()
        };
        let mut mgr = crate::plugin::PluginWindowManager::new(full_caps);
        mgr.bind_diagnostics_session(guard_a.handle());
        let mut owner_ed = open_ed(200, 120, 1.0, IdleTestView);
        owner_ed
            .handle_event(NativeEvent::PointerDown(
                NativeButton::Primary,
                10.0,
                10.0,
                m0,
            ))
            .expect("intent down");
        let intent_a = owner_ed.take_user_intent().expect("intent A");
        let req = morf_os::WindowRequest {
            title: "ExistingChild".to_owned(),
            size: (180, 100),
            min_size: (100, 80),
            resizable: true,
            backdrop: morf_os::Backdrop::Opaque,
            placement: morf_os::Placement::Centered,
            focus: false,
        };
        let existing_id = mgr
            .open_with_view_role(
                &owner,
                req.clone(),
                morf_os::FloatingWindowRole::Settings,
                intent_a,
                IdleTestView,
            )
            .expect("open explicit child")
            .id;
        // Create a fresh implicit `EditorWindows` while `guard_b` (`PROCESS_ACTIVE_SESSION`)
        // is active (no explicit TLS scope), and flush a new popup into the reused `mgr`.
        let plugin_id_b = "com.matari.test.ui_health.round3.s1_implicit_b";
        let guard_b = SessionGuard::begin_in(
            &dir,
            SessionInfo {
                plugin_id: plugin_id_b.to_owned(),
                plugin_name: "ImplicitB".to_owned(),
                plugin_version: "0.1.0".to_owned(),
                git_sha: "0000000".to_owned(),
                format: moose_core::HostFormat::Clap,
                host_name: "TestHost".to_owned(),
            },
        );
        let implicit_wins = crate::plugin::EditorWindows::headless(full_caps);
        owner_ed
            .handle_event(NativeEvent::PointerDown(
                NativeButton::Primary,
                10.0,
                10.0,
                m0,
            ))
            .expect("intent down 2");
        let intent_b = owner_ed.take_user_intent().expect("intent B");
        let open_reply = implicit_wins.queue_open_with_role(
            req,
            morf_os::FloatingWindowRole::Popup,
            intent_b,
            IdleTestView,
        );
        assert!(implicit_wins.flush_into(&mut mgr, &owner));
        let new_id = open_reply
            .take()
            .expect("reply ready")
            .expect("open implicit child")
            .id;
        // Both the pre-existing child and the newly opened child MUST have cleared explicit
        // `ui_health_session` -> clipboard write failure emits ZERO reports to A or B!
        assert!(
            mgr.with_child_editor_for_test(existing_id, |ed| {
                ed.write_clipboard("secret_reused_existing", |_, _| false);
            })
            .is_some()
        );
        assert!(
            mgr.with_child_editor_for_test(new_id, |ed| {
                ed.write_clipboard("secret_reused_new", |_, _| false);
            })
            .is_some()
        );
        mgr.close_all();
        owner_ed.close();
        assert!(
            take_pending_crash_reports_in(&dir, plugin_id_a)
                .into_iter()
                .all(|r| r.report.kind != ReportKind::UiHealth),
            "reusing explicit manager with implicit slot must clear stale explicit ownership on session A"
        );
        assert!(
            take_pending_crash_reports_in(&dir, plugin_id_b)
                .into_iter()
                .all(|r| r.report.kind != ReportKind::UiHealth),
            "reusing explicit manager with implicit slot must NOT promote implicit session B into ui_health_v1"
        );
        drop(guard_b);
        drop(guard_a);
    }

    // 2. D1 + D6.1: Completely static MorfEditor schedules real wake deadlines through
    // `autonomous_wake_delay` -> `wants_frame` -> `tick`, settles DeadClick and CancelStuck
    // with zero unrelated user input, and returns to 0 Hz sleep (`None`) once settled.
    struct StaticDeadAndCancelView;
    impl View for StaticDeadAndCancelView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(120.0, 32.0)
                .id("static_dead_btn")
                .cursor(morf::prelude::Cursor::Pointer)
                .fill(Color::from_rgb8(110, 110, 110))
        }
    }
    let sink = Rc::new(RefCell::new(Vec::new()));
    let mut ed_static = open_ed(240, 120, 1.0, StaticDeadAndCancelView);
    ed_static.set_ui_health_identity(UiWindowRole::Main, UiSurfaceRoute::Embedded, 0);
    ed_static.bind_diagnostics_session(guard.handle());
    ed_static.set_ui_health_test_sink(Rc::clone(&sink));
    ed_static.set_ui_health_clock_ms(Some(0));
    let _ = ed_static.tick(0.0).expect("init static");
    assert_eq!(
        ed_static.autonomous_wake_delay(Instant::now(), refresh),
        None,
        "idle static editor must sleep at 0 Hz"
    );
    let r_dead = ed_static
        .driver()
        .ui()
        .rect("static_dead_btn")
        .expect("dead rect");
    let (dx, dy) = (r_dead.x + r_dead.w * 0.5, r_dead.y + r_dead.h * 0.5);
    let mut t = 1_000u64;
    for _ in 0..3 {
        ed_static.set_ui_health_clock_ms(Some(t));
        ed_static.window_mut().push_event(NativeEvent::PointerDown(
            NativeButton::Primary,
            dx,
            dy,
            m0,
        ));
        ed_static.window_mut().push_event(NativeEvent::PointerUp(
            NativeButton::Primary,
            dx,
            dy,
            m0,
        ));
        let _ = ed_static.tick(1.0 / 60.0).expect("static click build 1");
        // Editor MUST schedule a real autonomous wake for the 550 ms settle deadline!
        let wake = ed_static
            .autonomous_wake_delay(Instant::now(), refresh)
            .expect("static editor with pending DeadClick must schedule autonomous wake");
        assert_eq!(
            wake,
            Duration::from_millis(crate::ui_health::DEAD_CLICK_ACK_MIN_MS)
        );
        // Advance clock by the scheduled wake delay with ZERO extra user input.
        t += wake.as_millis() as u64;
        ed_static.set_ui_health_clock_ms(Some(t));
        assert!(
            ed_static.wants_frame(),
            "static editor must want a follow-up full build once wake deadline arrives"
        );
        let _ = ed_static
            .tick(1.0 / 60.0)
            .expect("autonomous follow-up full build 2");
        assert_eq!(
            ed_static.autonomous_wake_delay(Instant::now(), refresh),
            None,
            "after settling, static editor returns to 0 Hz sleep"
        );
        t += 700;
    }
    assert!(
        sink.borrow()
            .iter()
            .any(|u| u.detector == UiHealthDetector::DeadClick),
        "static editor wake path must settle and emit DeadClick without unrelated input"
    );
    sink.borrow_mut().clear();

    // D6.1 real editor wake path: press to acquire pointer capture, then inject an
    // authoritative PointerCancel / buttons-clear watch while pointer capture survives on a
    // static editor -> editor schedules 250 ms autonomous wake -> follow-up full build emits!
    t += 1_000;
    ed_static.set_ui_health_clock_ms(Some(t));
    ed_static
        .window_mut()
        .push_event(NativeEvent::PointerDown(NativeButton::Primary, dx, dy, m0));
    let _ = ed_static.tick(1.0 / 60.0).expect("acquire capture");
    assert!(ed_static.driver().ui().has_pointer_capture());
    // Simulate a buggy cancel path where native buttons clear & cancel watch arms while UI
    // pointer capture remains stuck after build #1.
    ed_static.input.buttons = Default::default();
    ed_static.ui_health.on_cancel_or_buttons_clear(t);
    ed_static.driver.mark_dirty();
    let _ = ed_static.tick(1.0 / 60.0).expect("cancel build 1");
    let cancel_wake = ed_static
        .autonomous_wake_delay(Instant::now(), refresh)
        .expect("static editor with surviving capture must schedule 250 ms wake");
    assert_eq!(
        cancel_wake,
        Duration::from_millis(crate::ui_health::CANCEL_STUCK_MIN_MS)
    );
    t += cancel_wake.as_millis() as u64;
    ed_static.set_ui_health_clock_ms(Some(t));
    assert!(ed_static.wants_frame());
    let _ = ed_static
        .tick(1.0 / 60.0)
        .expect("autonomous cancel follow-up build 2");
    assert!(
        sink.borrow()
            .iter()
            .any(|u| u.detector == UiHealthDetector::TouchOrPointerCancelStuck),
        "static editor wake path must settle and emit TouchOrPointerCancelStuck"
    );
    sink.borrow_mut().clear();
    ed_static.close();

    // 3. D2: (a) Clicking Field B while Field A was focused attributes rejection to Field B
    // (never prematurely to Field A), and (b) ignored Backspace + focused-field cosmetic
    // repaint/geometry/IME-rect change + generic non-paste clipboard response must NOT reset
    // the rejection loop!
    struct TwoFieldsUnrelatedView {
        unrelated_dirty: bool,
        unrelated_counter: u8,
        request_non_paste_clipboard: bool,
        observed_non_paste_clipboard: Option<String>,
    }
    impl View for TwoFieldsUnrelatedView {
        fn claims_key(&self, _key: &morf::Key, _mods: morf::Mods) -> bool {
            true
        }
        fn changed(&mut self) -> bool {
            std::mem::take(&mut self.unrelated_dirty)
        }
        fn build(&mut self, ui: &mut Ui) -> morf::El {
            self.unrelated_counter = self.unrelated_counter.wrapping_add(1);
            if std::mem::take(&mut self.request_non_paste_clipboard) {
                ui.request_clipboard();
            }
            if let Some(Some(clip)) = ui.take_clipboard_response() {
                self.observed_non_paste_clipboard = Some(clip);
            }
            // Mutate Field B's OWN fill color, geometry, and IME rect on every build to prove
            // cosmetic/layout/IME-rect changes on the focused field during an ignored Backspace
            // never falsely count as an accepted text edit!
            let field_b_w = 140.0 + f32::from(self.unrelated_counter % 5) * 4.0;
            let field_b_h = 28.0 + f32::from(self.unrelated_counter % 3) * 2.0;
            ui.set_ime_local_rect(
                "field_b_secret",
                morf::Rect::new(f32::from(self.unrelated_counter) * 2.0, 2.0, 2.0, 18.0),
            );
            morf::col![
                block(140.0, 28.0)
                    .id("field_a_secret")
                    .focusable()
                    .control(morf::A11y::new("Field A", morf::A11yRole::TextBox))
                    .fill(Color::from_rgb8(40, 40, 40)),
                block(field_b_w, field_b_h)
                    .id("field_b_secret")
                    .focusable()
                    .control(morf::A11y::new("Field B", morf::A11yRole::TextBox))
                    .fill(Color::from_rgb8(50 + self.unrelated_counter, 50, 50)),
                block(80.0, 20.0)
                    .id("unrelated_status_pill")
                    .fill(Color::from_rgb8(self.unrelated_counter, 80, 120)),
            ]
        }
    }
    let mut ed_f = open_ed(
        200,
        120,
        1.0,
        TwoFieldsUnrelatedView {
            unrelated_dirty: false,
            unrelated_counter: 0,
            request_non_paste_clipboard: false,
            observed_non_paste_clipboard: None,
        },
    );
    ed_f.set_ui_health_identity(UiWindowRole::Main, UiSurfaceRoute::Embedded, 0);
    ed_f.bind_diagnostics_session(guard.handle());
    ed_f.set_ui_health_test_sink(Rc::clone(&sink));
    ed_f.window_mut()
        .set_headless_focus_request_result(Some(false));
    ed_f.set_ui_health_clock_ms(Some(0));
    let _ = ed_f.tick(0.0).expect("init two fields");
    let ra = ed_f.driver().ui().rect("field_a_secret").expect("rect a");
    let rb = ed_f.driver().ui().rect("field_b_secret").expect("rect b");
    let (ax, ay) = (ra.x + ra.w * 0.5, ra.y + ra.h * 0.5);
    let (bx, by) = (rb.x + rb.w * 0.5, rb.y + rb.h * 0.5);

    // Click 1 on Field A -> rejection #1 on Field A (no emit).
    ed_f.set_ui_health_clock_ms(Some(100));
    ed_f.window_mut()
        .push_event(NativeEvent::PointerDown(NativeButton::Primary, ax, ay, m0));
    ed_f.window_mut()
        .push_event(NativeEvent::PointerUp(NativeButton::Primary, ax, ay, m0));
    let _ = ed_f.tick(1.0 / 60.0).expect("click field A");
    assert_eq!(
        ed_f.driver().ui().focused_id(),
        Some(morf::Id::of("field_a_secret"))
    );

    // Click 1 on Field B while Field A was focused -> MUST attribute to Field B (count 1),
    // NOT prematurely to Field A (which would have falsely emitted count 2)!
    ed_f.set_ui_health_clock_ms(Some(400));
    ed_f.window_mut()
        .push_event(NativeEvent::PointerDown(NativeButton::Primary, bx, by, m0));
    ed_f.window_mut()
        .push_event(NativeEvent::PointerUp(NativeButton::Primary, bx, by, m0));
    let _ = ed_f.tick(1.0 / 60.0).expect("click field B #1");
    assert_eq!(
        ed_f.driver().ui().focused_id(),
        Some(morf::Id::of("field_b_secret"))
    );
    assert!(
        sink.borrow().is_empty(),
        "clicking Field B while Field A was focused must attribute to B, not emit on A"
    );

    // Send an ignored Backspace key + cosmetic repaint/geometry/IME-rect mutation on Field B
    // itself + a generic non-paste clipboard read response -> MUST NOT reset Field B's
    // rejection streak!
    let (clip_tx, clip_rx) = std::sync::mpsc::channel();
    clip_tx
        .send(morf_os::ClipboardReadResult::Ready(Some(
            "non_paste_clipboard_read".into(),
        )))
        .expect("send non-paste clip");
    ed_f.window_mut()
        .set_headless_pending_clipboard_result(Some(clip_rx));
    ed_f.set_ui_health_clock_ms(Some(600));
    ed_f.driver.view_mut().unrelated_dirty = true;
    ed_f.driver.view_mut().request_non_paste_clipboard = true;
    ed_f.window_mut().push_event(NativeEvent::KeyDown {
        key: NativeKey::Backspace,
        code: None,
        text: String::new(),
        mods: m0,
        repeat: false,
    });
    let _ = ed_f
        .tick(1.0 / 60.0)
        .expect("ignored backspace + focused field repaint + non-paste clip request");
    ed_f.set_ui_health_clock_ms(Some(650));
    let _ = ed_f
        .tick(1.0 / 60.0)
        .expect("deliver non-paste clipboard response");
    assert_eq!(
        ed_f.driver().view().observed_non_paste_clipboard.as_deref(),
        Some("non_paste_clipboard_read"),
        "non-paste clipboard response should be consumed without counting as an accepted edit"
    );

    // Click 2 on Field B -> rejection #2 on Field B -> MUST emit FocusRequestRejectedLoop!
    ed_f.set_ui_health_clock_ms(Some(900));
    ed_f.window_mut()
        .push_event(NativeEvent::PointerDown(NativeButton::Primary, bx, by, m0));
    ed_f.window_mut()
        .push_event(NativeEvent::PointerUp(NativeButton::Primary, bx, by, m0));
    let _ = ed_f.tick(1.0 / 60.0).expect("click field B #2");
    assert!(
        sink.borrow()
            .iter()
            .any(|u| u.detector == UiHealthDetector::FocusRequestRejectedLoop),
        "ignored key + unrelated view.changed() must NOT reset FocusRequestRejectedLoop on Field B"
    );
    sink.borrow_mut().clear();
    ed_f.close();

    // 4. D3: Evicting stale clipboard jobs backed by blocked worker threads returns immediately
    // without synchronously `.join()`ing on the UI thread.
    let mut ed_clip = open_ed(160, 80, 1.0, IdleTestView);
    let mut unblockers = Vec::new();
    let t_evict_start = Instant::now();
    for _ in 0..(MAX_STALE_CLIPBOARD_JOBS + 2) {
        let (unblock_tx, unblock_rx) = std::sync::mpsc::channel::<()>();
        let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
        let (res_tx, res_rx) = std::sync::mpsc::channel::<morf_os::ClipboardReadResult>();
        let worker = std::thread::spawn(move || {
            let _keep_tx = res_tx;
            let _ = started_tx.send(());
            let _ = unblock_rx.recv();
        });
        started_rx.recv().expect("clipboard worker started");
        ed_clip.push_stale_clipboard_job(morf_os::ClipboardJob::from_result_receiver_with_worker(
            res_rx, worker,
        ));
        unblockers.push(unblock_tx);
    }
    assert!(
        t_evict_start.elapsed() < Duration::from_millis(500),
        "evicting stale ClipboardJobs must detach without blocking UI thread"
    );
    assert_eq!(ed_clip.stale_clipboard_jobs.len(), MAX_STALE_CLIPBOARD_JOBS);
    ed_clip.close();
    for tx in unblockers {
        let _ = tx.send(());
    }

    // 5. D5: Production `start_file_drag` path in `sync_frame_os` enters
    // `suspend_ui_health_modal_wait()` alongside `probe.suspend()` -> 2_500 ms frame during
    // outbound file drag emits ZERO `MainThreadFrameStall` reports.
    struct FileDragView {
        start_drag: bool,
    }
    impl View for FileDragView {
        fn build(&mut self, ui: &mut Ui) -> morf::El {
            if std::mem::take(&mut self.start_drag) {
                ui.drag_files(vec![std::path::PathBuf::from("/tmp/sample.wav")]);
            }
            block(160.0, 80.0).id("drag_root")
        }
    }
    let mut ed_drag = open_ed(160, 80, 1.0, FileDragView { start_drag: false });
    ed_drag.set_ui_health_identity(UiWindowRole::Main, UiSurfaceRoute::Embedded, 0);
    ed_drag.bind_diagnostics_session(guard.handle());
    ed_drag.set_ui_health_test_sink(Rc::clone(&sink));
    ed_drag.set_ui_health_clock_ms(Some(0));
    let _ = ed_drag.tick(0.0).expect("init drag view");
    ed_drag.set_ui_health_clock_ms(Some(1_000));
    ed_drag.set_ui_health_frame_ms_override(Some(2_500));
    ed_drag.driver.view_mut().start_drag = true;
    ed_drag
        .window_mut()
        .push_event(NativeEvent::PointerMove(20.0, 20.0, m0));
    let _ = ed_drag.tick(1.0 / 60.0).expect("outbound file drag tick");
    assert!(
        sink.borrow().is_empty(),
        "production start_file_drag modal suspension must suppress false MainThreadFrameStall"
    );
    ed_drag.close();

    drop(guard);
}

#[test]
fn wall_clock_attach_visibility_timeout_fires_once_for_detached_occluded_and_tiny_viewports() {
    use moose_core::diagnostics::{
        ReportKind, SessionGuard, SessionInfo, UiHealthDetector, take_pending_crash_reports_in,
    };
    use std::cell::RefCell;
    use std::rc::Rc;

    let _diag_lock = lock_unpoison(&DIAG_SESSION_TEST_LOCK);
    struct StaticView;
    impl View for StaticView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(320.0, 200.0)
        }
    }

    static NONCE: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "moose-morf-wall-clock-vis-timeout-{}-{}",
        std::process::id(),
        NONCE.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp diag dir");
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());

    let cases = [
        (
            "com.matari.test.wall_clock.detached",
            morf_os::WindowVisibilitySnapshot {
                view_hidden: false,
                has_window: false,
                occlusion_bits: 0,
                view_w: 320,
                view_h: 200,
                layer_w: 320,
                layer_h: 200,
                drawable_w: 320,
                drawable_h: 200,
            },
            "detached",
        ),
        (
            "com.matari.test.wall_clock.occluded",
            morf_os::WindowVisibilitySnapshot {
                view_hidden: false,
                has_window: true,
                occlusion_bits: 0,
                view_w: 320,
                view_h: 200,
                layer_w: 320,
                layer_h: 200,
                drawable_w: 320,
                drawable_h: 200,
            },
            "occlusion_bits",
        ),
        (
            "com.matari.test.wall_clock.tiny",
            morf_os::WindowVisibilitySnapshot {
                view_hidden: false,
                has_window: true,
                occlusion_bits: 0x2002,
                view_w: 1,
                view_h: 1,
                layer_w: 1,
                layer_h: 1,
                drawable_w: 1,
                drawable_h: 1,
            },
            "tiny_viewport",
        ),
    ];

    for (plugin_id, vis, expected_blocker) in cases {
        let guard = SessionGuard::begin_in(
            &dir,
            SessionInfo {
                plugin_id: plugin_id.to_owned(),
                plugin_name: "WallClockTest".to_owned(),
                plugin_version: "0.1.0".to_owned(),
                git_sha: "0000000".to_owned(),
                format: moose_core::HostFormat::Au,
                host_name: "AUHostingService".to_owned(),
            },
        );
        let sink = Rc::new(RefCell::new(Vec::new()));
        let mut ed = MorfEditor::open(ParentWindow::Headless, 320, 200, 1.0, "WC", StaticView)
            .expect("open");
        ed.bind_diagnostics_session(guard.handle());
        ed.set_ui_health_test_sink(Rc::clone(&sink));
        ed.window.set_headless_visibility_snapshot(Some(vis));

        // Before 5 s: nothing fires.
        ed.maybe_report_ui_never_visible(ed.opened_at + Duration::from_secs(4));
        assert!(!ed.wall_clock_visibility_timeout_reported);
        assert!(sink.borrow().is_empty());

        // At 5 s: wall-clock attach/visibility timeout fires even though eligible time is 0.
        ed.maybe_report_ui_never_visible(ed.opened_at + WALL_CLOCK_ATTACH_VISIBILITY_TIMEOUT);
        assert!(ed.wall_clock_visibility_timeout_reported);
        assert!(
            !ed.never_visible_reported,
            "wall-clock timeout must not consume eligible-time UiNeverVisible for {expected_blocker}"
        );
        assert_eq!(ed.eligible_elapsed, Duration::ZERO);

        // Second call at 6 s is rate-limited (fires once per open).
        ed.maybe_report_ui_never_visible(
            ed.opened_at + WALL_CLOCK_ATTACH_VISIBILITY_TIMEOUT + Duration::from_secs(1),
        );
        {
            let reports = sink.borrow();
            assert_eq!(
                reports.len(),
                1,
                "wall-clock timeout must emit exactly once for {expected_blocker}"
            );
            let expected_detector = if expected_blocker == "tiny_viewport" {
                UiHealthDetector::StuckZeroOrTinyViewport
            } else {
                UiHealthDetector::SilentBlankOrMonochromeFrame
            };
            assert_eq!(reports[0].detector, expected_detector);
            assert_eq!(reports[0].reason, expected_blocker);
        }
        ed.close();
        drop(guard);

        let incidents = take_pending_crash_reports_in(&dir, plugin_id);
        assert!(
            incidents.iter().any(|r| {
                r.report.kind == ReportKind::Error
                    && r.report.breadcrumbs.iter().any(|b| {
                        b.milestone.contains("ui.attach_visibility_timeout")
                            && b.detail.contains(&format!("blocker={expected_blocker}"))
                    })
            }),
            "diagnostics must record ui.attach_visibility_timeout for {expected_blocker}"
        );
    }
}

#[test]
fn static_editor_tiny_viewport_schedules_bounded_wake_and_reports_stuck_tiny() {
    use moose_core::diagnostics::{SessionGuard, SessionInfo, UiHealthDetector};
    use std::cell::RefCell;
    use std::rc::Rc;

    let _diag_lock = lock_unpoison(&DIAG_SESSION_TEST_LOCK);
    struct StaticTinyView;
    impl View for StaticTinyView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(400.0, 300.0)
        }
    }

    static NONCE: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "moose-morf-static-tiny-wake-{}-{}",
        std::process::id(),
        NONCE.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp diag dir");
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());

    let guard = SessionGuard::begin_in(
        &dir,
        SessionInfo {
            plugin_id: "com.matari.test.static_tiny_wake".to_owned(),
            plugin_name: "StaticTinyWake".to_owned(),
            plugin_version: "0.1.0".to_owned(),
            git_sha: "0000000".to_owned(),
            format: moose_core::HostFormat::Au,
            host_name: "TestHost".to_owned(),
        },
    );
    let sink = Rc::new(RefCell::new(Vec::new()));
    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        400,
        300,
        1.0,
        "Tiny",
        StaticTinyView,
    )
    .expect("open");
    ed.bind_diagnostics_session(guard.handle());
    ed.set_ui_health_test_sink(Rc::clone(&sink));
    ed.set_ui_health_clock_ms(Some(0));
    let _ = ed.tick(0.0).expect("initial tick");

    // Shrink to 1x1 pt on a completely static/timerless editor.
    ed.window_mut().resize(1, 1);
    let mut clock_ms = 1_000u64;
    ed.set_ui_health_clock_ms(Some(clock_ms));
    let _ = ed.tick(1.0 / 60.0).expect("first tiny tick");

    // Drive exclusively via autonomous_wake_delay() to prove a static editor wakes itself.
    let mut emitted = false;
    for _ in 0..8 {
        let wake = ed.autonomous_wake_delay(Instant::now(), Duration::from_millis(16));
        let delay = wake.expect("tiny viewport must schedule a bounded wake on static editor");
        assert!(
            delay <= Duration::from_secs(1),
            "tiny viewport wake delay must be bounded to <= 1s, got {delay:?}"
        );
        clock_ms = clock_ms.saturating_add(delay.as_millis().max(1) as u64);
        ed.set_ui_health_clock_ms(Some(clock_ms));
        let _ = ed
            .tick(delay.as_secs_f64())
            .expect("scheduled tiny wake tick");
        if sink
            .borrow()
            .iter()
            .any(|r| r.detector == UiHealthDetector::StuckZeroOrTinyViewport)
        {
            emitted = true;
            break;
        }
    }
    assert!(
        emitted,
        "static editor stuck at 1x1 must emit StuckZeroOrTinyViewport via autonomous_wake_delay"
    );
    // Once reported, a static editor must settle back to 0 Hz idle.
    assert_eq!(
        ed.autonomous_wake_delay(Instant::now(), Duration::from_millis(16)),
        None,
        "static editor must return to 0 Hz idle after StuckZeroOrTinyViewport is emitted"
    );
    ed.close();
    drop(guard);
}

#[test]
fn detached_static_editor_schedules_oneshot_attach_timeout_wake_and_settles_idle() {
    use moose_core::diagnostics::{
        ReportKind, SessionGuard, SessionInfo, UiHealthDetector, take_pending_crash_reports_in,
    };
    use std::cell::RefCell;
    use std::rc::Rc;

    let _diag_lock = lock_unpoison(&DIAG_SESSION_TEST_LOCK);
    struct StaticDetachedView;
    impl View for StaticDetachedView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(320.0, 200.0)
        }
    }

    static NONCE: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "moose-morf-detached-oneshot-wake-{}-{}",
        std::process::id(),
        NONCE.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp diag dir");
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());

    let plugin_id = "com.matari.test.dj01.detached_oneshot_wake";
    let guard = SessionGuard::begin_in(
        &dir,
        SessionInfo {
            plugin_id: plugin_id.to_owned(),
            plugin_name: "DetachedWake".to_owned(),
            plugin_version: "0.1.0".to_owned(),
            git_sha: "0000000".to_owned(),
            format: moose_core::HostFormat::Au,
            host_name: "AUHostingService".to_owned(),
        },
    );
    let sink = Rc::new(RefCell::new(Vec::new()));
    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        320,
        200,
        1.0,
        "DetachedWake",
        StaticDetachedView,
    )
    .expect("open");
    ed.bind_diagnostics_session(guard.handle());
    ed.set_ui_health_test_sink(Rc::clone(&sink));
    ed.window
        .set_headless_visibility_snapshot(Some(morf_os::WindowVisibilitySnapshot {
            view_hidden: false,
            has_window: false,
            occlusion_bits: 0,
            view_w: 320,
            view_h: 200,
            layer_w: 320,
            layer_h: 200,
            drawable_w: 320,
            drawable_h: 200,
        }));

    // Initial tick while detached must NOT mark first visible (DJ-03).
    let _ = ed.tick(0.0).expect("initial detached tick");
    assert!(
        !ed.has_shown_first_frame(),
        "detached CPU present must not earn FirstFramePresentOk"
    );
    assert!(sink.borrow().is_empty());

    // Static detached editor must still schedule a bounded one-shot <= 5s diagnostic wake.
    let refresh = Duration::from_millis(16);
    let wake = ed
        .autonomous_wake_delay(ed.opened_at, refresh)
        .expect("detached static editor must schedule one-shot wall-clock timeout wake");
    assert!(
        wake <= WALL_CLOCK_ATTACH_VISIBILITY_TIMEOUT,
        "detached wake must be <= 5s, got {wake:?}"
    );

    // Advance opened_at past 5s so the scheduled wake fires on the next tick().
    ed.opened_at = Instant::now() - WALL_CLOCK_ATTACH_VISIBILITY_TIMEOUT - Duration::from_secs(1);
    assert_eq!(
        ed.autonomous_wake_delay(Instant::now(), refresh),
        Some(Duration::ZERO),
        "expired wall-clock attach timeout must wake immediately"
    );
    let _ = ed.tick(0.016).expect("timeout wake tick");
    assert!(ed.wall_clock_visibility_timeout_reported);
    assert_eq!(sink.borrow().len(), 1);
    assert_eq!(
        sink.borrow()[0].detector,
        UiHealthDetector::SilentBlankOrMonochromeFrame
    );
    assert_eq!(sink.borrow()[0].reason, "detached");

    // Once reported, a detached static editor does NOT emit a duplicate timeout on subsequent
    // ticks, keeps the low-frequency `DETACHED_ATTACH_RETRY` probe alive, and renders immediately
    // once the host attaches the view, then settles cleanly to 0 Hz (`None`).
    assert_eq!(
        ed.autonomous_wake_delay(Instant::now(), refresh),
        Some(DETACHED_ATTACH_RETRY),
        "detached static editor must keep low-frequency attach retry alive after one-shot timeout"
    );
    let _ = ed.tick(0.016).expect("post-timeout tick");
    assert_eq!(sink.borrow().len(), 1);

    ed.window
        .set_headless_visibility_snapshot(Some(morf_os::WindowVisibilitySnapshot {
            view_hidden: false,
            has_window: true,
            occlusion_bits: 2,
            view_w: 320,
            view_h: 200,
            layer_w: 320,
            layer_h: 200,
            drawable_w: 320,
            drawable_h: 200,
        }));
    assert!(
        ed.tick(0.016).expect("attached recovery tick"),
        "attaching after detached timeout must render immediately on the next wake"
    );
    assert!(
        ed.has_shown_first_frame(),
        "attaching after detached timeout must reach FirstFramePresentOk"
    );
    assert_eq!(
        ed.autonomous_wake_delay(Instant::now(), refresh),
        None,
        "static editor must settle to 0 Hz (None) once first visible frame completes"
    );

    ed.close();
    drop(guard);

    let incidents = take_pending_crash_reports_in(&dir, plugin_id);
    assert!(
        incidents.iter().any(|r| {
            r.report.kind == ReportKind::Error
                && r.report.breadcrumbs.iter().any(|b| {
                    b.milestone.contains("ui.attach_visibility_timeout")
                        && b.detail.contains("blocker=detached")
                })
        }),
        "diagnostics must record ui.attach_visibility_timeout on detached wake"
    );
}

#[test]
fn m1_gpu_frame1_zero_cpu_raster_and_zero_cpu_buffers_until_fallback() {
    struct AccentView;
    impl View for AccentView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(480.0, 300.0).fill(Color::from_rgb8(42, 128, 210))
        }
    }

    // 480×300 @ 2.0× = 960×600 physical px (9.22 MiB LinearFramebuffer + 2.30 MiB Pixmap if allocated).
    let mut ed =
        MorfEditor::open(ParentWindow::Headless, 480, 300, 2.0, "M1", AccentView).expect("open");
    assert_eq!(ed.physical_size(), (960, 600));
    assert_eq!(
        ed.pixmap.capacity_bytes(),
        0,
        "M1: newly opened editor must not eagerly allocate Pixmap bytes"
    );
    assert_eq!(
        ed.renderer.cpu_buffer_capacity_bytes(),
        0,
        "M1: newly opened editor must not eagerly allocate LinearFramebuffer bytes"
    );
    assert_eq!(ed.cpu_rasterize_count, 0);

    // Simulate a healthy GPU editor starting in `GpuState::NeedsFull` (Frame 1).
    ed.presentation.surface = GpuSurfaceState::Attached;
    ed.presentation.gpu_state = GpuState::NeedsFull;
    assert!(
        ed.will_draw_on_gpu(),
        "M1: healthy GPU editor in NeedsFull must route Frame 1 to GPU, not CPU"
    );

    // Advance layout + damage-only prepare, then submit Frame 1 on GPU.
    let _ = ed.driver.advance(1.0 / 60.0).expect("frame 1 advance");
    let (pw, ph) = ed.physical_size();
    ed.renderer
        .prepare_scaled(ed.driver.ui().scene(), ed.driver.ui_scale() as f32, pw, ph);
    let ok = ed.draw_gpu_frame_with(ed.driver.ui_scale() as f32, |_, frame, _, _| {
        Ok(GpuSubmitReceipt {
            backend: GpuActiveBackend::Vulkan,
            hardware_dispatched: true,
            frame_index: 1,
            primitive_count: frame.prims.len(),
            style_count: frame.styles.len(),
            uploaded_bytes: 128,
            viewport: frame.viewport,
            command_count: 3,
            draw_calls: 1,
            compute_dispatched: false,
            record_copies: 0,
            atlas_uploads: 0,
            atlas_bytes: 0,
            copied_bytes: 0,
            damage_px: u64::from(pw) * u64::from(ph),
            direct: true,
            gpu_ns: None,
            present_outcome: morf_hal_native::PresentOutcome::Shown,
        })
    });
    assert!(ok);
    assert_eq!(ed.presentation.gpu_state, GpuState::Active);
    assert_eq!(
        ed.cpu_rasterize_count, 0,
        "M1: Frame 1 GPU render must perform 0 CPU rasterizations"
    );
    assert_eq!(
        ed.pixmap.capacity_bytes(),
        0,
        "M1: Frame 1 GPU render must keep Pixmap at 0 bytes"
    );
    assert_eq!(
        ed.renderer.cpu_buffer_capacity_bytes(),
        0,
        "M1: Frame 1 GPU render must keep LinearFramebuffer at 0 bytes"
    );

    // Now force CPU fallback and verify lazy allocation + pixel-identical Frame 1 output.
    ed.allow_cpu_fallback = true;
    ed.presentation.gpu_state = GpuState::ForcedCpu;
    ed.presentation.surface = GpuSurfaceState::Detached { failed_attempts: 0 };
    ed.driver.mark_dirty();
    assert!(ed.tick(1.0 / 60.0).expect("cpu fallback tick"));
    assert_eq!(ed.cpu_rasterize_count, 1);
    assert_eq!((ed.pixmap.width(), ed.pixmap.height()), (960, 600));
    assert!(ed.pixmap.capacity_bytes() >= 960 * 600 * 4);
    assert!(ed.renderer.cpu_buffer_capacity_bytes() >= 960 * 600 * 16);

    let mut oracle_pm = Pixmap::new(960, 600);
    let mut oracle_ren = SoftwareRenderer::new(960, 600);
    oracle_ren.render_scene_scaled(
        ed.driver.ui().scene(),
        ed.driver.ui_scale() as f32,
        &mut oracle_pm,
    );
    assert_eq!(
        ed.pixmap.data(),
        oracle_pm.data(),
        "M1: CPU fallback Frame 1 must match fresh CPU oracle pixel-for-pixel"
    );

    // Transitioning cleanly back onto GPU must release stranded CPU buffers.
    ed.presentation.surface = GpuSurfaceState::Attached;
    ed.presentation.gpu_state = GpuState::NeedsFull;
    let recovered = ed.draw_gpu_frame_with(ed.driver.ui_scale() as f32, |_, frame, _, _| {
        Ok(GpuSubmitReceipt {
            backend: GpuActiveBackend::Vulkan,
            hardware_dispatched: true,
            frame_index: 2,
            primitive_count: frame.prims.len(),
            style_count: frame.styles.len(),
            uploaded_bytes: 128,
            viewport: frame.viewport,
            command_count: 3,
            draw_calls: 1,
            compute_dispatched: false,
            record_copies: 0,
            atlas_uploads: 0,
            atlas_bytes: 0,
            copied_bytes: 0,
            damage_px: u64::from(pw) * u64::from(ph),
            direct: true,
            gpu_ns: None,
            present_outcome: morf_hal_native::PresentOutcome::Shown,
        })
    });
    assert!(recovered);
    assert_eq!(
        ed.pixmap.capacity_bytes(),
        0,
        "M1: recovering cleanly onto GPU must release stranded Pixmap"
    );
    assert_eq!(
        ed.renderer.cpu_buffer_capacity_bytes(),
        0,
        "M1: recovering cleanly onto GPU must release stranded LinearFramebuffer"
    );
    ed.close();

    // Also exercise the live Vulkan offscreen Frame-1 path when a hardware adapter is present.
    let mut vk_ed =
        MorfEditor::open(ParentWindow::Headless, 320, 200, 2.0, "M1Vk", AccentView).expect("open");
    if vk_ed.gpu_backend() == GpuActiveBackend::Vulkan {
        vk_ed.set_present_config(Some(PresentConfig::default()));
        assert!(vk_ed.tick(1.0 / 60.0).expect("live vulkan frame 1"));
        let receipt = vk_ed.last_gpu_receipt().expect("vulkan receipt");
        assert!(receipt.hardware_dispatched && receipt.confirms_gpu_recovery());
        assert_eq!(vk_ed.cpu_rasterize_count, 0);
        assert_eq!(vk_ed.pixmap.capacity_bytes(), 0);
        assert_eq!(vk_ed.renderer.cpu_buffer_capacity_bytes(), 0);
    }
    vk_ed.close();
}

#[test]
fn p3_lazy_images_and_shader_data_atlas_registration() {
    fn stub_shader_cpu(_: &morf::ShaderInput<'_>, _: &[f32]) -> [f32; 4] {
        [0.2, 0.4, 0.8, 1.0]
    }
    static STUB_SHADER: morf::ShaderFill<()> = morf::ShaderFill::new(morf::ShaderDesc {
        name: "p3_lazy_data_test",
        id: 0x0000_0000_5033_DA7A,
        spirv: &[0x0723_0203],
        msl: "",
        hlsl: "",
        cpu: stub_shader_cpu,
        params: &[],
        reads_time: false,
        reads_pointer: false,
        extended: true,
        source_path: None,
    });

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Stage {
        VectorOnly,
        WithImage,
        WithShaderData,
    }
    struct LazyAtlasView {
        stage: Stage,
        img: morf::Image,
        data: morf::ShaderData,
    }
    impl View for LazyAtlasView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            match self.stage {
                Stage::VectorOnly => block(160.0, 100.0).fill(Color::from_rgb8(40, 50, 70)),
                Stage::WithImage => morf::prelude::image(self.img.clone()).size(64.0, 64.0),
                Stage::WithShaderData => block(160.0, 100.0)
                    .shader(&STUB_SHADER, ())
                    .shader_data(self.data.clone()),
            }
        }
    }

    let img = morf::Image::from_rgba(32, 32, vec![200u8; 32 * 32 * 4]).expect("img");
    let data = morf::ShaderData::with_id(901, &[0.1, 0.2, 0.3, 0.4], [2, 2]);
    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        160,
        100,
        1.0,
        "P3",
        LazyAtlasView {
            stage: Stage::VectorOnly,
            img,
            data,
        },
    )
    .expect("open");

    // (a) Newly opened vector-only editor must NOT eagerly register IMAGES or SHADER_DATA.
    assert!(!ed.atlas.images.is_registered());
    assert!(!ed.atlas.shader_data_registered);
    assert!(
        !ed.gpu.has_registered_atlas(AtlasTextureId::IMAGES),
        "P3: IMAGES (16 MiB) must not be eagerly registered at open"
    );
    assert!(
        !ed.gpu.has_registered_atlas(AtlasTextureId::SHADER_DATA),
        "P3: SHADER_DATA (4 MiB) must not be eagerly registered at open"
    );
    if ed.gpu_backend() != GpuActiveBackend::ParallelCpu {
        assert!(ed.gpu.has_registered_atlas(AtlasTextureId::GLYPH_CURVES));
        assert!(ed.gpu.has_registered_atlas(AtlasTextureId::COLOR_RAMP));
    }

    // Vector-only GPU frame keeps both IMAGES and SHADER_DATA unregistered (0 MiB).
    ed.presentation.surface = GpuSurfaceState::Attached;
    ed.presentation.gpu_state = GpuState::NeedsFull;
    let _ = ed.driver.advance(1.0 / 60.0).expect("vector advance");
    let ok_vec = ed.draw_gpu_frame_with(1.0, |_, frame, _, _| {
        assert!(frame.atlas_uploads.iter().all(
            |u| u.texture != AtlasTextureId::IMAGES && u.texture != AtlasTextureId::SHADER_DATA
        ));
        Ok(GpuSubmitReceipt {
            backend: GpuActiveBackend::Vulkan,
            hardware_dispatched: true,
            frame_index: 1,
            primitive_count: frame.prims.len(),
            style_count: frame.styles.len(),
            uploaded_bytes: 64,
            viewport: frame.viewport,
            command_count: 2,
            draw_calls: 1,
            compute_dispatched: false,
            record_copies: 0,
            atlas_uploads: 0,
            atlas_bytes: 0,
            copied_bytes: 0,
            damage_px: 160 * 100,
            direct: true,
            gpu_ns: None,
            present_outcome: morf_hal_native::PresentOutcome::Shown,
        })
    });
    assert!(ok_vec);
    assert!(!ed.atlas.images.is_registered());
    assert!(!ed.atlas.shader_data_registered);
    assert!(!ed.gpu.has_registered_atlas(AtlasTextureId::IMAGES));
    assert!(!ed.gpu.has_registered_atlas(AtlasTextureId::SHADER_DATA));

    // (b1) First image upload lazily registers IMAGES on demand while keeping SHADER_DATA unregistered.
    ed.driver.view_mut().stage = Stage::WithImage;
    ed.driver.mark_dirty();
    let _ = ed.driver.advance(1.0 / 60.0).expect("image advance");
    ed.presentation.mark_needs_full();
    let mut saw_image_upload = false;
    let ok_img = ed.draw_gpu_frame_with(1.0, |gpu, frame, _, _| {
        saw_image_upload = frame
            .atlas_uploads
            .iter()
            .any(|u| u.texture == AtlasTextureId::IMAGES);
        assert!(
            gpu.has_registered_atlas(AtlasTextureId::IMAGES),
            "P3: IMAGES must be registered before the first image upload reaches submit"
        );
        Ok(GpuSubmitReceipt {
            backend: GpuActiveBackend::Vulkan,
            hardware_dispatched: true,
            frame_index: 2,
            primitive_count: frame.prims.len(),
            style_count: frame.styles.len(),
            uploaded_bytes: 64,
            viewport: frame.viewport,
            command_count: 3,
            draw_calls: 1,
            compute_dispatched: false,
            record_copies: 0,
            atlas_uploads: 1,
            atlas_bytes: 32 * 32 * 4,
            copied_bytes: 0,
            damage_px: 160 * 100,
            direct: true,
            gpu_ns: None,
            present_outcome: morf_hal_native::PresentOutcome::Shown,
        })
    });
    assert!(ok_img);
    assert!(saw_image_upload);
    assert!(ed.atlas.images.is_registered());
    assert!(ed.gpu.has_registered_atlas(AtlasTextureId::IMAGES));
    assert!(
        !ed.atlas.shader_data_registered
            && !ed.gpu.has_registered_atlas(AtlasTextureId::SHADER_DATA),
        "P3: SHADER_DATA must remain unregistered until custom shader data is uploaded"
    );

    // (b2) First shader data upload lazily registers SHADER_DATA on demand.
    ed.driver.view_mut().stage = Stage::WithShaderData;
    ed.driver.mark_dirty();
    let _ = ed.driver.advance(1.0 / 60.0).expect("shader data advance");
    ed.presentation.mark_needs_full();
    let mut saw_data_upload = false;
    let ok_data = ed.draw_gpu_frame_with(1.0, |gpu, frame, _, _| {
        saw_data_upload = frame
            .atlas_uploads
            .iter()
            .any(|u| u.texture == AtlasTextureId::SHADER_DATA);
        assert!(
            gpu.has_registered_atlas(AtlasTextureId::SHADER_DATA),
            "P3: SHADER_DATA must be registered before the first shader data upload reaches submit"
        );
        Ok(GpuSubmitReceipt {
            backend: GpuActiveBackend::Vulkan,
            hardware_dispatched: true,
            frame_index: 3,
            primitive_count: frame.prims.len(),
            style_count: frame.styles.len(),
            uploaded_bytes: 64,
            viewport: frame.viewport,
            command_count: 3,
            draw_calls: 1,
            compute_dispatched: false,
            record_copies: 0,
            atlas_uploads: 1,
            atlas_bytes: 16,
            copied_bytes: 0,
            damage_px: 160 * 100,
            direct: true,
            gpu_ns: None,
            present_outcome: morf_hal_native::PresentOutcome::Shown,
        })
    });
    assert!(ok_data);
    assert!(saw_data_upload);
    assert!(ed.atlas.shader_data_registered);
    assert!(ed.gpu.has_registered_atlas(AtlasTextureId::SHADER_DATA));
    ed.close();
}

#[test]
fn p2_eight_covered_animated_cpu_editors_zero_raster_until_expose() {
    struct AnimColorView {
        frame: u32,
        running: bool,
    }
    impl View for AnimColorView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            if self.running {
                self.frame += 1;
            }
            let r = ((self.frame.wrapping_mul(19) + 40) & 0xff) as u8;
            block(240.0, 160.0).fill(Color::from_rgb8(r, 96, 180))
        }
        fn changed(&mut self) -> bool {
            self.running
        }
    }

    let covered = morf_os::WindowVisibilitySnapshot {
        view_hidden: false,
        has_window: true,
        occlusion_bits: 0,
        view_w: 240,
        view_h: 160,
        layer_w: 240,
        layer_h: 160,
        drawable_w: 240,
        drawable_h: 160,
    };
    let visible = morf_os::WindowVisibilitySnapshot {
        occlusion_bits: 1 << 1,
        ..covered
    };

    let mut editors: Vec<_> = (0..8)
        .map(|i| {
            let mut ed = MorfEditor::open(
                ParentWindow::Headless,
                240,
                160,
                1.0,
                "P2Covered",
                AnimColorView {
                    frame: i,
                    running: true,
                },
            )
            .expect("open");
            ed.presentation.gpu_state = GpuState::ForcedCpu;
            ed.window.set_headless_visibility_snapshot(Some(covered));
            ed
        })
        .collect();

    // Run 20 animated ticks across all 8 covered CPU editors (160 ticks total).
    for _ in 0..20 {
        for ed in &mut editors {
            let presented = ed.tick(1.0 / 60.0).expect("covered tick");
            assert!(
                !presented,
                "P2: covered CPU editor must not present while occluded"
            );
        }
    }
    for (i, ed) in editors.iter().enumerate() {
        assert_eq!(
            ed.cpu_rasterize_count, 0,
            "P2: covered animated CPU editor #{i} must rasterize 0 frames while covered"
        );
        assert_eq!(
            ed.pixmap.capacity_bytes(),
            0,
            "P2: covered CPU editor #{i} must not allocate Pixmap while covered"
        );
        assert_eq!(
            ed.renderer.cpu_buffer_capacity_bytes(),
            0,
            "P2: covered CPU editor #{i} must not allocate LinearFramebuffer while covered"
        );
        assert!(
            !ed.has_shown_first_frame(),
            "P2/DJ-03: covered CPU editor #{i} must not earn FirstFramePresentOk"
        );
        assert_eq!(ed.presentation.deferred, DeferredPresent::CpuOccluded);
    }

    // Pause animation, uncover all 8 editors, and deliver Expose: every editor must repaint immediately!
    for (i, ed) in editors.iter_mut().enumerate() {
        ed.driver.view_mut().running = false;
        ed.window.set_headless_visibility_snapshot(Some(visible));
        let presented = ed
            .tick_with_poll(1.0 / 60.0, |_, evs| evs.push(NativeEvent::Expose))
            .expect("expose reveal tick");
        assert!(
            presented,
            "P2: revealed CPU editor #{i} must present immediately on Expose"
        );
        assert_eq!(
            ed.cpu_rasterize_count, 1,
            "P2: revealed CPU editor #{i} must rasterize once on Expose"
        );
        assert!(
            ed.has_shown_first_frame(),
            "P2: revealed CPU editor #{i} must earn FirstFramePresentOk after visible present"
        );
        assert_eq!(ed.presentation.deferred, DeferredPresent::None);
        assert_eq!((ed.pixmap.width(), ed.pixmap.height()), (240, 160));
        assert!(
            ed.pixmap.data().iter().any(|&b| b != 0),
            "P2: revealed CPU editor #{i} must render non-zero pixels"
        );
    }
    for ed in editors {
        ed.close();
    }
}

#[test]
fn r01_busy_hidden_and_zero_command_frames_never_clear_device_loss_debt() {
    struct RecoveryView;
    impl View for RecoveryView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(240.0, 160.0).fill(Color::from_rgb8(64, 92, 128))
        }
    }
    let mut ed =
        MorfEditor::open(ParentWindow::Headless, 240, 160, 1.0, "R01", RecoveryView).expect("open");
    ed.presentation.surface = GpuSurfaceState::Attached;
    ed.presentation.gpu_state = GpuState::NeedsFull;
    let _ = ed.driver.advance(1.0 / 60.0).expect("advance");

    // Inject a device-loss debt event.
    let _ = ed.record_device_loss(Instant::now());
    assert_eq!(ed.presentation.device_loss.consecutive, 1);
    assert_eq!(ed.presentation.device_loss.stable_frames, 0);
    assert_eq!(ed.presentation.surface, GpuSurfaceState::Attached);
    assert_eq!(ed.gpu.retry_gate().attempts(), 1);

    // Drive 80 non-qualifying frames (preflight Busy, executed Busy/Hidden/Retry, zero-command Shown).
    let bad_receipts = [
        GpuSubmitReceipt {
            backend: GpuActiveBackend::Metal,
            hardware_dispatched: true,
            frame_index: 0,
            primitive_count: 1,
            style_count: 1,
            uploaded_bytes: 0,
            viewport: [240, 160],
            command_count: 0,
            draw_calls: 0,
            compute_dispatched: false,
            record_copies: 0,
            atlas_uploads: 0,
            atlas_bytes: 0,
            copied_bytes: 0,
            damage_px: 0,
            direct: true,
            gpu_ns: None,
            present_outcome: morf_hal_native::PresentOutcome::Busy,
        },
        GpuSubmitReceipt {
            backend: GpuActiveBackend::D3d11,
            hardware_dispatched: true,
            frame_index: 1,
            primitive_count: 1,
            style_count: 1,
            uploaded_bytes: 64,
            viewport: [240, 160],
            command_count: 3,
            draw_calls: 1,
            compute_dispatched: false,
            record_copies: 0,
            atlas_uploads: 0,
            atlas_bytes: 0,
            copied_bytes: 0,
            damage_px: 240 * 160,
            direct: true,
            gpu_ns: None,
            present_outcome: morf_hal_native::PresentOutcome::Hidden,
        },
        GpuSubmitReceipt {
            backend: GpuActiveBackend::D3d11,
            hardware_dispatched: true,
            frame_index: 2,
            primitive_count: 1,
            style_count: 1,
            uploaded_bytes: 64,
            viewport: [240, 160],
            command_count: 3,
            draw_calls: 1,
            compute_dispatched: false,
            record_copies: 0,
            atlas_uploads: 0,
            atlas_bytes: 0,
            copied_bytes: 0,
            damage_px: 240 * 160,
            direct: true,
            gpu_ns: None,
            present_outcome: morf_hal_native::PresentOutcome::Busy,
        },
        GpuSubmitReceipt {
            backend: GpuActiveBackend::Metal,
            hardware_dispatched: true,
            frame_index: 3,
            primitive_count: 1,
            style_count: 1,
            uploaded_bytes: 64,
            viewport: [240, 160],
            command_count: 3,
            draw_calls: 1,
            compute_dispatched: false,
            record_copies: 0,
            atlas_uploads: 0,
            atlas_bytes: 0,
            copied_bytes: 0,
            damage_px: 240 * 160,
            direct: true,
            gpu_ns: None,
            present_outcome: morf_hal_native::PresentOutcome::Retry,
        },
        GpuSubmitReceipt {
            backend: GpuActiveBackend::Vulkan,
            hardware_dispatched: true,
            frame_index: 4,
            primitive_count: 0,
            style_count: 0,
            uploaded_bytes: 0,
            viewport: [240, 160],
            command_count: 0,
            draw_calls: 0,
            compute_dispatched: false,
            record_copies: 0,
            atlas_uploads: 0,
            atlas_bytes: 0,
            copied_bytes: 0,
            damage_px: 0,
            direct: true,
            gpu_ns: None,
            present_outcome: morf_hal_native::PresentOutcome::Shown,
        },
    ];

    for i in 0..(DEVICE_LOSS_STABLE_FRAMES + 20) {
        ed.presentation.mark_needs_full();
        let receipt = bad_receipts[(i as usize) % bad_receipts.len()];
        let ok = ed.draw_gpu_frame_with(1.0, |_, _, _, _| Ok(receipt));
        assert!(ok);
        if !receipt.executed_gpu_work() {
            ed.record_frame_present_milestones(true, Some(receipt.present_outcome));
            assert!(
                !ed.first_frame_submitted_reported,
                "01: zero-command preflight skip must not latch FirstFrameSubmitted"
            );
        }
    }

    assert_eq!(
        ed.presentation.device_loss.consecutive, 1,
        "01: Busy/Hidden/Retry/zero-command frames must NEVER clear consecutive_device_losses"
    );
    assert_eq!(
        ed.presentation.device_loss.stable_frames, 0,
        "01: Busy/Hidden/Retry/zero-command frames must NEVER earn device_loss_stable_frames"
    );
    assert_eq!(
        ed.presentation.surface,
        GpuSurfaceState::Attached,
        "01: attached surface cannot hold stale reattach attempts"
    );
    assert_eq!(
        ed.gpu.retry_gate().attempts(),
        1,
        "01: non-Shown / zero-command frames must NEVER clear GpuRetryGate attempts"
    );
    assert_eq!(
        ed.presentation.gpu_state,
        GpuState::NeedsFull,
        "01: non-Shown / zero-command frames must keep NeedsFull until a real Shown frame succeeds"
    );

    // Now submit DEVICE_LOSS_STABLE_FRAMES real executed Shown frames and verify honest recovery.
    for frame_no in 1..=DEVICE_LOSS_STABLE_FRAMES {
        ed.presentation.mark_needs_full();
        let ok = ed.draw_gpu_frame_with(1.0, |_, frame, _, _| {
            Ok(GpuSubmitReceipt {
                backend: GpuActiveBackend::Vulkan,
                hardware_dispatched: true,
                frame_index: u64::from(frame_no),
                primitive_count: frame.prims.len(),
                style_count: frame.styles.len(),
                uploaded_bytes: 64,
                viewport: frame.viewport,
                command_count: 3,
                draw_calls: 1,
                compute_dispatched: false,
                record_copies: 0,
                atlas_uploads: 0,
                atlas_bytes: 0,
                copied_bytes: 0,
                damage_px: 240 * 160,
                direct: true,
                gpu_ns: None,
                present_outcome: morf_hal_native::PresentOutcome::Shown,
            })
        });
        assert!(ok);
        if frame_no == 1 {
            assert_eq!(ed.presentation.gpu_state, GpuState::Active);
            assert_eq!(ed.presentation.surface.failed_attempts(), 0);
            assert_eq!(ed.gpu.retry_gate().attempts(), 0);
            assert_eq!(ed.presentation.device_loss.stable_frames, 1);
        }
    }
    assert_eq!(
        ed.presentation.device_loss.consecutive, 0,
        "01: DEVICE_LOSS_STABLE_FRAMES real Shown frames must clear device-loss debt"
    );
    assert_eq!(ed.presentation.device_loss.stable_frames, 0);
    ed.close();
}

#[test]
fn r03_refused_unsolicited_scale_resize_reconciles_to_host_granted_bounds() {
    struct StaticBoxView;
    impl View for StaticBoxView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(640.0, 360.0)
        }
    }

    let mut ed = open_ed(640, 360, 1.0, StaticBoxView);
    let calls = Rc::new(RefCell::new(Vec::<(f64, f64, (u32, u32))>::new()));
    let calls_cb = Rc::clone(&calls);
    ed.on_unsolicited_scale_changed_checked(move |prev_scale, next_scale, logical| {
        calls_cb
            .borrow_mut()
            .push((prev_scale, next_scale, logical));
        false // Host refuses the mixed-DPI resize!
    });

    // Unsolicited ScaleChanged(2.0): host refuses, so embedded child and resolved viewport must
    // stay reconciled to host-granted 640×360 @ 1.0 while preserving real `viewport.os_dpi`.
    ed.handle_event(NativeEvent::ScaleChanged(2.0))
        .expect("refused scale 2.0");
    assert_eq!(calls.borrow().as_slice(), &[(1.0, 2.0, (640, 360))]);
    assert_eq!(
        ed.window().size(),
        (640, 360),
        "03: refused mixed-DPI resize must keep child window at host-granted physical bounds"
    );
    assert_eq!(ed.physical_size(), (640, 360));
    assert_eq!(ed.logical_size(), (640, 360));
    assert!((ed.scale() - 1.0).abs() < 1e-6);
    assert!(
        (ed.viewport().os_dpi - 2.0).abs() < 1e-6,
        "03: os_dpi telemetry still tracks reported OS scale"
    );
    let resolved_after_refusal = ed.viewport().resolve();
    assert!(
        (resolved_after_refusal.dpi_scale - 1.0).abs() < 1e-6,
        "03: resolved dpi_scale must stay at granted 1.0, not jump to refused 2.0"
    );
    assert_eq!(
        resolved_after_refusal.phys_size,
        (640, 360),
        "03: resolved viewport physical bounds must match host-granted 640×360"
    );
    assert!(
        (ed.driver.ui_scale() - 1.0).abs() < 1e-6,
        "03: ui_scale must stay aligned with granted scale"
    );

    // Duplicate ScaleChanged(2.0) while bounds unchanged must not spam the host.
    ed.handle_event(NativeEvent::ScaleChanged(2.0))
        .expect("duplicate refused scale 2.0");
    assert_eq!(calls.borrow().len(), 1);

    // Subsequent NativeEvent::Resize must keep reconciled granted scale AND preserve real os_dpi.
    ed.handle_event(NativeEvent::Resize(700, 400))
        .expect("subsequent resize after refused scale");
    assert_eq!(ed.window().size(), (700, 400));
    assert_eq!(ed.physical_size(), (700, 400));
    assert_eq!(ed.logical_size(), (700, 400));
    assert!((ed.scale() - 1.0).abs() < 1e-6);
    assert!(
        (ed.viewport().os_dpi - 2.0).abs() < 1e-6,
        "03: subsequent Resize event must not clobber real os_dpi with retained granted scale"
    );
    let resolved_after_resize = ed.viewport().resolve();
    assert!((resolved_after_resize.dpi_scale - 1.0).abs() < 1e-6);
    assert_eq!(resolved_after_resize.phys_size, (700, 400));

    // If the host clamps/grants a different physical size before refusing, child reconciles to it.
    ed.window_mut().resize(500, 300);
    ed.handle_event(NativeEvent::ScaleChanged(1.5))
        .expect("refused scale 1.5 with clamped host window");
    assert_eq!(calls.borrow().len(), 2);
    assert_eq!(ed.window().size(), (500, 300));
    assert_eq!(ed.physical_size(), (500, 300));
    assert_eq!(ed.logical_size(), (500, 300));
    assert!((ed.scale() - 1.0).abs() < 1e-6);
    assert!((ed.viewport().os_dpi - 1.5).abs() < 1e-6);
    assert_eq!(ed.viewport().resolve().phys_size, (500, 300));

    // Subsequent host-committed resize still works cleanly.
    ed.resize(800, 480, 2.0);
    assert_eq!(ed.logical_size(), (800, 480));
    assert_eq!(ed.physical_size(), (1600, 960));
    assert_eq!(ed.window().size(), (1600, 960));
    assert!((ed.scale() - 2.0).abs() < 1e-6);
    assert_eq!(ed.viewport().resolve().phys_size, (1600, 960));
    ed.close();
}

#[test]
fn p2_paced_reveal_without_expose_repaints_once_pacing_yields() {
    struct ColorToggleView {
        bright: bool,
    }
    impl View for ColorToggleView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            let c = if self.bright {
                morf::Color::from_rgb8(220, 120, 40)
            } else {
                morf::Color::from_rgb8(20, 30, 50)
            };
            block(240.0, 160.0).fill(c)
        }
    }

    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        240,
        160,
        1.0,
        "P2PacedReveal",
        ColorToggleView { bright: false },
    )
    .expect("open");
    ed.presentation.gpu_state = GpuState::ForcedCpu;
    let interval = ed.refresh_interval();

    // Initial visible frame + first resize stamps `pace.answered`.
    assert!(ed.tick(interval).expect("initial tick"));
    ed.resize(260, 170, 1.0);
    assert!(ed.tick(interval).expect("first resize tick"));
    let rasters_before_cover = ed.cpu_rasterize_count;

    // Hide the editor, dirty the view, and resize while hidden -> `tick(interval)` stamps
    // `pace.answered = Some(pace.clock)` and consumes the dirty build while skipping CPU
    // rasterization (`cpu_present_deferred_occluded = true`, clean driver).
    ed.set_visible(false);
    ed.driver_mut().view_mut().bright = true;
    ed.driver_mut().mark_dirty();
    ed.resize(280, 180, 1.0);
    assert!(!ed.tick(interval).expect("hidden tick"));
    assert_eq!(ed.cpu_rasterize_count, rasters_before_cover);
    assert_eq!(ed.presentation.deferred, DeferredPresent::CpuOccluded);
    assert!(
        !ed.driver().wants_frame(),
        "P2 test setup: driver must be clean so only deferred reveal drives the post-pace repaint"
    );

    // Reveal WITHOUT an explicit Expose event while resize pacing is active (`pace.owed = true`,
    // `dt < interval`, and driver NOT dirty):
    ed.pace.owed = true;
    ed.explicitly_hidden = false;
    ed.window_mut().set_visible(true);
    // Paced early return (`dt < interval`) MUST NOT drop the deferred CPU reveal repaint.
    assert!(
        !ed.tick_with_poll(interval * 0.1, |_, _| {})
            .expect("paced reveal tick"),
        "P2: tick inside refresh interval must be paced"
    );
    assert!(ed.resize_owed());
    assert_eq!(ed.cpu_rasterize_count, rasters_before_cover);
    assert!(
        ed.presentation.deferred == DeferredPresent::CpuOccluded && ed.pace.deferred_expose,
        "P2: paced reveal must preserve deferred CPU repaint until pacing yields"
    );

    // Once pacing yields — with ZERO explicit Expose events and a clean driver — the editor
    // MUST repaint via the preserved deferred reveal!
    assert!(
        ed.tick_with_poll(interval, |_, _| {})
            .expect("post-pace reveal tick"),
        "P2: editor must repaint cleanly once resize pacing yields even without Expose"
    );
    assert_eq!(ed.presentation.deferred, DeferredPresent::None);
    assert!(
        ed.cpu_rasterize_count > rasters_before_cover,
        "P2: deferred CPU reveal must rasterize once pacing yields"
    );
    assert_eq!(ed.pixmap().width(), 280);
    assert_eq!((ed.pixmap().width(), ed.pixmap().height()), (280, 180));
    assert!(
        ed.pixmap().data().iter().any(|&b| b > 180),
        "P2: revealed frame must contain updated bright pixels"
    );
    ed.close();
}

#[test]
fn cpu_present_passes_narrow_damage_on_steady_updates_and_full_on_first_expose_resize() {
    struct ToggleCornerView {
        hot: bool,
    }
    impl View for ToggleCornerView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            let badge = if self.hot {
                Color::from_rgb8(240, 40, 60)
            } else {
                Color::from_rgb8(30, 120, 220)
            };
            col([
                block(24.0, 24.0).fill(badge),
                block(320.0, 200.0).fill(Color::from_rgb8(20, 22, 28)),
            ])
            .w(320.0)
            .h(224.0)
        }
    }

    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        320,
        224,
        1.0,
        "CpuDamageTest",
        ToggleCornerView { hot: false },
    )
    .expect("open headless editor");
    ed.presentation.gpu_state = GpuState::ForcedCpu;

    // First present must be full-frame (`headless_last_present_damage() == None`).
    assert!(ed.tick(0.016).expect("frame 1"));
    assert!(
        ed.window().headless_last_present_damage().is_none(),
        "first CPU present must upload full frame"
    );

    // Steady-state small change in top-left 24x24 corner must pass narrow partial damage.
    ed.driver.view_mut().hot = true;
    ed.driver.mark_dirty();
    assert!(ed.tick(0.016).expect("frame 2"));
    let damage = ed
        .window()
        .headless_last_present_damage()
        .expect("steady-state CPU update must pass partial damage rects");
    assert!(!damage.is_empty());
    let damaged_px: u64 = damage
        .iter()
        .map(|r| u64::from(r[2]) * u64::from(r[3]))
        .sum();
    assert!(
        damaged_px < (320 * 224) / 4,
        "partial damage area ({damaged_px} px) must stay narrow"
    );
    assert_eq!(
        ed.window().pixels(),
        Some(ed.pixmap().data()),
        "partial CPU present must keep window pixels bit-for-bit identical to full pixmap"
    );

    // Expose must force full-frame present.
    assert!(
        ed.tick_with_poll(0.016, |_, evs| evs.push(NativeEvent::Expose))
            .expect("expose")
    );
    assert!(
        ed.window().headless_last_present_damage().is_none(),
        "Expose must force a full-frame CPU present"
    );

    // Resize must force full-frame present.
    ed.resize(340, 240, 1.0);
    assert!(ed.tick(0.05).expect("resize frame"));
    assert!(
        ed.window().headless_last_present_damage().is_none(),
        "Resize must force a full-frame CPU present"
    );
    assert_eq!(
        ed.window().pixels(),
        Some(ed.pixmap().data()),
        "post-resize CPU present must match full pixmap"
    );
    ed.close();
}

#[test]
fn scale_changed_and_same_scale_monitor_move_sync_live_diagnostics_display_metrics() {
    let _diag_lock = lock_unpoison(&DIAG_SESSION_TEST_LOCK);
    use moose_core::diagnostics::{SessionGuard, SessionInfo};
    use std::sync::atomic::{AtomicU64, Ordering};

    struct StaticView;
    impl View for StaticView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(200.0, 120.0).fill(Color::from_rgb8(24, 24, 28))
        }
    }

    static NONCE: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "moose-morf-display-sync-{}-{}",
        std::process::id(),
        NONCE.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp diag dir");
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());

    let guard = SessionGuard::begin_in(
        &dir,
        SessionInfo {
            plugin_id: "com.matari.test.display_sync".to_owned(),
            plugin_name: "display_sync".to_owned(),
            plugin_version: "0.1.0".to_owned(),
            git_sha: "0000000".to_owned(),
            format: moose_core::HostFormat::Standalone,
            host_name: "TestHost".to_owned(),
        },
    );
    let handle = guard.handle();
    handle.record_display_info("Software", 60, 100);

    let mut ed = open_ed(200, 120, 1.0, StaticView);
    ed.bind_diagnostics_session(handle.clone());

    // 1. Committed ScaleChanged (1.0 -> 1.5) updates display_scale_pct in LiveDiagnosticsSnapshot.
    ed.handle_event(NativeEvent::ScaleChanged(1.5))
        .expect("handle ScaleChanged(1.5)");
    let snap1 = handle.snapshot();
    assert_eq!(snap1.display_hz, 60);
    assert_eq!(snap1.display_scale_pct, 150);

    // Return to 100% scale (1.0).
    ed.handle_event(NativeEvent::ScaleChanged(1.0))
        .expect("handle ScaleChanged(1.0)");
    let snap2 = handle.snapshot();
    assert_eq!(snap2.display_hz, 60);
    assert_eq!(snap2.display_scale_pct, 100);

    // 2. Same-scale monitor move (60 Hz 100% -> 144 Hz 100%) updates display_hz while keeping scale 100%.
    ed.window_mut().set_headless_refresh_hz(144.0);
    ed.handle_event(NativeEvent::DisplayMetricsChanged {
        refresh_hz: 144.0,
        scale: 1.0,
    })
    .expect("handle DisplayMetricsChanged(144 Hz)");
    let snap3 = handle.snapshot();
    assert_eq!(snap3.display_hz, 144);
    assert_eq!(snap3.display_scale_pct, 100);

    ed.close();
    drop(guard);
}

#[test]
fn dirty_frame_with_expose_after_first_visible_forces_full_cpu_upload() {
    struct ToggleCornerView {
        hot: bool,
    }
    impl View for ToggleCornerView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            let badge = if self.hot {
                Color::from_rgb8(240, 40, 60)
            } else {
                Color::from_rgb8(30, 120, 220)
            };
            col([
                block(24.0, 24.0).fill(badge),
                block(320.0, 200.0).fill(Color::from_rgb8(20, 22, 28)),
            ])
            .w(320.0)
            .h(224.0)
        }
    }

    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        320,
        224,
        1.0,
        "ExposeDirtyCpuTest",
        ToggleCornerView { hot: false },
    )
    .expect("open headless editor");
    ed.presentation.gpu_state = GpuState::ForcedCpu;

    // Frame 1 completes first_visible_pending().
    assert!(ed.tick(0.016).expect("frame 1"));
    assert!(!ed.first_visible_pending());
    assert!(ed.window().headless_last_present_damage().is_none());

    // Frame 2: steady dirty update without Expose uses narrow partial damage.
    ed.driver.view_mut().hot = true;
    ed.driver.mark_dirty();
    assert!(ed.tick(0.016).expect("frame 2"));
    assert!(ed.window().headless_last_present_damage().is_some());

    // Frame 3: dirty update coinciding with Expose AFTER first_visible MUST force full upload.
    ed.driver.view_mut().hot = false;
    ed.driver.mark_dirty();
    assert!(
        ed.tick_with_poll(0.016, |_, evs| evs.push(NativeEvent::Expose))
            .expect("dirty frame + Expose")
    );
    assert!(
        ed.window().headless_last_present_damage().is_none(),
        "dirty frame coinciding with Expose after first_visible must force a full CPU upload"
    );
    assert_eq!(ed.window().pixels(), Some(ed.pixmap().data()));
    ed.close();
}

#[test]
fn deferred_or_failed_cpu_present_forces_full_upload_on_next_frame_preserving_skipped_damage() {
    struct TwoCornersView {
        left_hot: bool,
        right_hot: bool,
    }
    impl View for TwoCornersView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            let left = if self.left_hot {
                Color::from_rgb8(245, 50, 60)
            } else {
                Color::from_rgb8(30, 60, 120)
            };
            let right = if self.right_hot {
                Color::from_rgb8(40, 230, 90)
            } else {
                Color::from_rgb8(60, 30, 120)
            };
            col([
                row([
                    block(24.0, 24.0).fill(left),
                    block(272.0, 24.0).fill(Color::from_rgb8(20, 22, 28)),
                    block(24.0, 24.0).fill(right),
                ])
                .w(320.0)
                .h(24.0),
                block(320.0, 200.0).fill(Color::from_rgb8(20, 22, 28)),
            ])
            .w(320.0)
            .h(224.0)
        }
    }

    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        320,
        224,
        1.0,
        "DeferredCpuDamageTest",
        TwoCornersView {
            left_hot: false,
            right_hot: false,
        },
    )
    .expect("open headless editor");
    ed.presentation.gpu_state = GpuState::ForcedCpu;

    // Frame 1: initial full present.
    assert!(ed.tick(0.016).expect("frame 1"));
    assert!(ed.window().headless_last_present_damage().is_none());
    assert!(
        ed.presentation.last_present_was_cpu,
        "successful CPU present must set last_present_was_cpu"
    );

    // Frame 2 (deferred): mutate left corner while CPU present is deferred (backpressure).
    ed.window_mut().set_headless_cpu_present_deferred(true);
    ed.driver.view_mut().left_hot = true;
    ed.driver.mark_dirty();
    assert!(ed.tick(0.016).expect("deferred frame 2"));
    assert!(
        !ed.presentation.last_present_was_cpu,
        "deferred CPU present must invalidate editor.last_present_was_cpu directly"
    );

    // Frame 3 (recovered): mutate ONLY disjoint right corner. Because Frame 2 was deferred,
    // Frame 3 must force a full upload so the skipped left-corner change is not lost!
    ed.window_mut().set_headless_cpu_present_deferred(false);
    ed.driver.view_mut().right_hot = true;
    ed.driver.mark_dirty();
    assert!(ed.tick(0.016).expect("recovered frame 3"));
    assert!(ed.presentation.last_present_was_cpu);
    assert!(
        ed.window().headless_last_present_damage().is_none(),
        "first CPU present after a deferred frame must upload full frame"
    );
    assert_eq!(
        ed.window().pixels(),
        Some(ed.pixmap().data()),
        "window pixels must include both skipped left-corner and new right-corner updates"
    );

    // Frame 4 (error): mutate left corner back while present returns Err(PresentFailed).
    ed.window_mut().set_headless_present_error(true);
    ed.driver.view_mut().left_hot = false;
    ed.driver.mark_dirty();
    assert!(ed.tick(0.016).is_err());
    assert!(
        !ed.presentation.last_present_was_cpu,
        "failed CPU present must invalidate editor.last_present_was_cpu directly"
    );

    // Frame 5 (recovered): mutate ONLY right corner back -> must force full upload again.
    ed.window_mut().set_headless_present_error(false);
    ed.driver.view_mut().right_hot = false;
    ed.driver.mark_dirty();
    assert!(ed.tick(0.016).expect("recovered frame 5"));
    assert!(ed.presentation.last_present_was_cpu);
    assert!(
        ed.window().headless_last_present_damage().is_none(),
        "first CPU present after a failed frame must upload full frame"
    );
    assert_eq!(
        ed.window().pixels(),
        Some(ed.pixmap().data()),
        "window pixels must match full pixmap after recovering from present error"
    );
    ed.close();
}

#[test]
fn compute_dirty_subrect_and_shader_image_consumer_tracking() {
    use crate::gpu_encode::{GpuSceneEncoder, ImageConsumerRect};
    use morf::image::{Fit, Image, ImageFormat, ImageStyle};
    use morf::shader::{ShaderDesc, ShaderInput};
    use morf::{PaintCmd, Rect, ResolvedScene};

    fn dummy_cpu(_: &ShaderInput<'_>, _: &[f32]) -> [f32; 4] {
        [0.0; 4]
    }
    static DUMMY_SHADER: ShaderDesc = ShaderDesc {
        name: "test_compute_shader_image",
        id: 0xABCD_1234,
        spirv: &[0x0723_0203],
        msl: "",
        hlsl: "",
        cpu: dummy_cpu,
        params: &[],
        reads_time: false,
        reads_pointer: false,
        extended: true,
        source_path: None,
    };

    // 1. Direct projection: a 16x256 column dirty rect on a 1024x256 target drawn 1:1 at
    // [100, 50, 1024, 256] must damage ONLY the matching [164, 50, 16, 256] band.
    let img = Image::gpu_surface(1024, 256, ImageFormat::Rgba8);
    let img_id = img.texels().id();
    let mut scene = ResolvedScene::default();
    scene.commands.push(PaintCmd::Image {
        rect: Rect {
            x: 100.0,
            y: 50.0,
            w: 1024.0,
            h: 256.0,
        },
        image: img,
        style: ImageStyle {
            fit: Fit::Fill,
            ..ImageStyle::default()
        },
    });
    let mut enc = GpuSceneEncoder::new();
    enc.encode(&scene, 1.0, [1280, 400], None);

    let band = union_compute_dirty_damage(
        &FrameDamage::None,
        [ComputeTargetDamage {
            image_id: img_id,
            image_size: [1024, 256],
            dirty_rect: Some([64, 0, 16, 256]),
        }],
        |t| enc.image_damage_rects(t.image_id, t.image_size, t.dirty_rect),
    );
    assert_eq!(
        band,
        FrameDamage::from_tiles(&[[164, 50, 16, 256]]).unwrap(),
        "16x256 dirty column must damage only the matching screen-space band"
    );

    // 2. `dirty_rect: None` preserves conservative full-image invalidation.
    let full_img = union_compute_dirty_damage(
        &FrameDamage::None,
        [ComputeTargetDamage {
            image_id: img_id,
            image_size: [1024, 256],
            dirty_rect: None,
        }],
        |t| enc.image_damage_rects(t.image_id, t.image_size, t.dirty_rect),
    );
    assert_eq!(
        full_img,
        FrameDamage::from_tiles(&[[100, 50, 1024, 256]]).unwrap(),
        "dirty_rect: None must conservatively invalidate full image bounds"
    );

    // 3. Out-of-bounds dirty subrect clamps cleanly to target dimensions.
    let clamped = union_compute_dirty_damage(
        &FrameDamage::None,
        [ComputeTargetDamage {
            image_id: img_id,
            image_size: [1024, 256],
            dirty_rect: Some([1000, 0, 100, 500]),
        }],
        |t| enc.image_damage_rects(t.image_id, t.image_size, t.dirty_rect),
    );
    assert_eq!(
        clamped,
        FrameDamage::from_tiles(&[[1100, 50, 24, 256]]).unwrap(),
        "overhanging dirty_rect must clamp to target dimensions"
    );

    // 4. `.shader_image()` referencing a compute texture is registered in the unified
    // consumer dependency map and gets exact consumer damage invalidation (not missing,
    // not full-canvas).
    let shader_img = Image::gpu_surface(256, 128, ImageFormat::Rgba8);
    let shader_img_id = shader_img.texels().id();
    let mut shader_scene = ResolvedScene::default();
    shader_scene.commands.push(PaintCmd::Shader {
        rect: Rect {
            x: 40.0,
            y: 80.0,
            w: 300.0,
            h: 160.0,
        },
        radii: [0.0; 4],
        shader: &DUMMY_SHADER,
        params: Vec::new(),
        time: 0.0,
        pointer: [0.0, 0.0],
        hovered: false,
        data: None,
        image: Some(shader_img),
        ramp: None,
    });
    enc.encode(&shader_scene, 1.0, [1280, 400], None);
    assert_eq!(
        enc.image_screen_rect(shader_img_id),
        Some([40, 80, 300, 160]),
        ".shader_image() must be registered in the unified screen-space consumer map"
    );
    let shader_dmg = union_compute_dirty_damage(
        &FrameDamage::None,
        [ComputeTargetDamage {
            image_id: shader_img_id,
            image_size: [256, 128],
            dirty_rect: Some([0, 0, 16, 128]),
        }],
        |t| enc.image_damage_rects(t.image_id, t.image_size, t.dirty_rect),
    );
    assert_eq!(
        shader_dmg,
        FrameDamage::from_tiles(&[[40, 80, 300, 160]]).unwrap(),
        ".shader_image() consumer must invalidate exact shader element bounds conservatively"
    );

    // 5. Non-trivial UV consumer (`map_rect: None`) falls back to full consumer screen rect.
    let cropped = ImageConsumerRect {
        screen_rect: [20, 30, 200, 100],
        map_rect: None,
        image_size: [512, 256],
    };
    assert_eq!(
        cropped.project_dirty_rect(Some([0, 0, 8, 8]), [512, 256]),
        Some([20, 30, 200, 100])
    );

    // 6. Completely clipped-out dirty band returns `None` without underflow panic!
    let clipped_consumer = ImageConsumerRect {
        screen_rect: [100, 100, 50, 50],
        map_rect: Some([0.0, 0.0, 200.0, 200.0]),
        image_size: [200, 200],
    };
    assert_eq!(
        clipped_consumer.project_dirty_rect(Some([0, 0, 16, 16]), [200, 200]),
        None,
        "completely clipped dirty subrect must return None without underflow"
    );
    assert_eq!(
        clipped_consumer.project_dirty_rect(Some([180, 180, 16, 16]), [200, 200]),
        None,
        "dirty subrect past bottom-right clip edge must return None without underflow"
    );

    // 7. 4× magnified bilinear image expands projected dirty rect by half a source texel
    // (`ceil(0.5 * 4.0) = 2` screen px on each side) to cover the full bilinear footprint.
    let mag4x = ImageConsumerRect {
        screen_rect: [0, 0, 256, 256],
        map_rect: Some([0.0, 0.0, 256.0, 256.0]),
        image_size: [64, 64],
    };
    // Dirty texel [10, 20, 1, 1] maps to screen [40..44, 80..84], plus +-2 px bilinear pad
    // -> [38..46, 78..86] = [38, 78, 8, 8] (covers pixels 38..=45 whose uv falls in (9.5, 11.5)).
    assert_eq!(
        mag4x.project_dirty_rect(Some([10, 20, 1, 1]), [64, 64]),
        Some([38, 78, 8, 8]),
        "4x magnified bilinear image must expand dirty rect by ceil(0.5 * scale) per axis"
    );

    // 8. Crossing the 512-consumer cap sets overflow and forces conservative full-frame
    // invalidation (`None` -> `FrameDamage::Full`) instead of under-invalidating evicted images,
    // until a full scene encode with <= 512 consumers clears overflow.
    let mut overflow_scene = ResolvedScene::default();
    let mut first_id = 0u64;
    for i in 0..520u32 {
        let im = Image::gpu_surface(4, 4, ImageFormat::Rgba8);
        if i == 0 {
            first_id = im.texels().id();
        }
        let x = (i % 64) as f32 * 4.0;
        let y = (i / 64) as f32 * 4.0;
        overflow_scene.commands.push(PaintCmd::Image {
            rect: Rect {
                x,
                y,
                w: 4.0,
                h: 4.0,
            },
            image: im,
            style: ImageStyle::default(),
        });
    }
    let mut ov_enc = GpuSceneEncoder::new();
    ov_enc.encode(&overflow_scene, 1.0, [512, 512], None);
    assert_eq!(
        ov_enc.image_damage_rects(first_id, [4, 4], Some([0, 0, 2, 2])),
        None,
        "overflowing 512-consumer cap must force conservative None (Full) invalidation"
    );
    let escalated = union_compute_dirty_damage(
        &FrameDamage::None,
        [ComputeTargetDamage {
            image_id: first_id,
            image_size: [4, 4],
            dirty_rect: Some([0, 0, 2, 2]),
        }],
        |t| ov_enc.image_damage_rects(t.image_id, t.image_size, t.dirty_rect),
    );
    assert_eq!(escalated, FrameDamage::Full);

    // A subsequent full (unculled) encode with <= 512 consumers clears overflow cleanly.
    ov_enc.encode(&scene, 1.0, [1280, 400], None);
    assert_eq!(
        ov_enc.image_damage_rects(img_id, [1024, 256], Some([64, 0, 16, 256])),
        Some(vec![[164, 50, 16, 256]]),
        "full rebuild under 512 consumers must clear overflow and restore subrect tracking"
    );
}

#[test]
fn set_present_config_propagates_hdr_settings_to_software_renderer() {
    use morf::Color;

    struct EmissiveHdrView;
    impl View for EmissiveHdrView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            col([block(40.0, 40.0).fill(Color::oklch(0.85, 0.25, 145.0).emissive(4.0))])
                .w(128.0)
                .h(128.0)
                .pad(44.0)
                .fill(Color::oklch(0.0, 0.0, 0.0))
        }
    }

    // Open a CPU-locked editor and let it settle through an initial tick.
    let mut ed = open_ed(128, 128, 1.0, EmissiveHdrView);
    ed.presentation.gpu_state = GpuState::ForcedCpu;
    assert!(
        !ed.tick(0.016).expect("settled tick"),
        "editor must be settled idle before PresentConfig toggle"
    );
    let baseline_pixels = ed.pixmap.data().to_vec();
    let halo_idx = ((64 * 128 + 38) * 4) as usize; // 6 px left of the emissive quad
    assert_eq!(
        baseline_pixels[halo_idx + 1],
        0,
        "without PresentConfig, pixel outside emissive quad must stay black"
    );

    // Passthrough `PresentConfig::default()` must be a true CPU no-op: keep 0-Hz idle on the
    // next tick AND leave pixels bit-for-bit identical even after a later forced repaint
    // (no silent highlight roll-off or dither enabled in `SoftwareRenderer`).
    let before_passthrough = ed.cpu_rasterize_count;
    ed.set_present_config(Some(PresentConfig::default()));
    assert!(
        !ed.tick(0.016).expect("passthrough default tick"),
        "PresentConfig::default() must preserve 0-Hz idle on a settled CPU-locked editor"
    );
    assert_eq!(ed.cpu_rasterize_count, before_passthrough);
    ed.driver.mark_dirty();
    assert!(
        ed.tick(0.016)
            .expect("forced repaint after passthrough default"),
        "forced repaint must re-rasterize the frame"
    );
    assert_eq!(
        ed.pixmap.data(),
        baseline_pixels.as_slice(),
        "PresentConfig::default() must not alter software-rendered pixels on subsequent repaints"
    );
    assert!(!ed.tick(0.016).expect("re-settled tick before HDR enable"));

    // Enabling PresentConfig with bloom on a settled CPU-locked editor must schedule a redraw
    // and update the presented software pixmap on the very next `tick()`.
    let before_raster = ed.cpu_rasterize_count;
    ed.set_present_config(Some(PresentConfig {
        bloom_intensity: 0.75,
        bloom_threshold: 1.0,
        exposure: 1.2,
        dither: false,
        direct: false,
    }));
    assert!(
        ed.tick(0.016).expect("tick after enabling HDR"),
        "enabling PresentConfig must trigger an editor tick redraw even in CPU-locked mode"
    );
    assert!(ed.cpu_rasterize_count > before_raster);
    let hdr_halo_g = ed.pixmap.data()[halo_idx + 1];
    assert!(
        hdr_halo_g > 20,
        "set_present_config must propagate bloom/exposure to SoftwareRenderer on tick (got g={hdr_halo_g})"
    );

    // Settle idle again, then clear PresentConfig back to None (SDR) — must schedule another
    // redraw and clear bloom on the next `tick()`.
    assert!(!ed.tick(0.016).expect("settled HDR tick"));
    let before_clear = ed.cpu_rasterize_count;
    ed.set_present_config(None);
    assert!(
        ed.tick(0.016).expect("tick after clearing HDR"),
        "clearing PresentConfig back to SDR must trigger an editor tick redraw"
    );
    assert!(ed.cpu_rasterize_count > before_clear);
    assert_eq!(
        ed.pixmap.data()[halo_idx + 1],
        0,
        "set_present_config(None) must disable software HDR bloom on tick"
    );
    ed.close();
}

#[test]
fn set_visible_false_trims_gpu_fx_pools_immediately() {
    use morf::Color;

    struct BlurLayerView;
    impl View for BlurLayerView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            col([block(160.0, 120.0)
                .fill(Color::oklch(0.6, 0.15, 220.0))
                .effects(morf::EffectChain::new().blur(4.0))])
            .w(256.0)
            .h(256.0)
            .fill(Color::oklch(0.12, 0.01, 260.0))
        }
    }

    let mut ed = open_ed(256, 256, 1.0, BlurLayerView);
    if ed.gpu.capabilities().backend == GpuActiveBackend::ParallelCpu {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but GPU backend is unavailable"
        );
        ed.close();
        return;
    }
    ed.set_present_config(Some(PresentConfig::default()));
    ed.driver.mark_dirty();
    assert!(ed.tick(1.0 / 60.0).expect("GPU blur frame"));
    assert!(
        ed.fx_pool_resident_bytes() > 0,
        "GPU blur frame must populate FX target pool"
    );

    ed.set_visible(false);
    assert_eq!(
        ed.fx_pool_resident_bytes(),
        0,
        "set_visible(false) must trim GPU FX target pools to 0 bytes immediately"
    );
    ed.close();
}

#[test]
fn typed_presentation_state_lifecycle_leaves_zero_stale_flags() {
    struct SimpleView;
    impl View for SimpleView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(160.0, 100.0).fill(Color::oklch(0.3, 0.05, 240.0))
        }
    }

    let mut ed = open_ed(160, 100, 1.0, SimpleView);
    let t0 = Instant::now();
    let refresh = Duration::from_millis(16);

    // 1. Start attached -> simulate Wayland detach -> schedule reattach.
    ed.test_surface_handle = Some(RawSurfaceHandle::Wayland {
        display: 1,
        surface: 2,
    });
    ed.presentation.surface = GpuSurfaceState::Attached;
    ed.presentation.gpu_state = GpuState::Active;
    ed.presentation.on_surface_detached(true);
    assert!(
        matches!(
            ed.presentation.surface,
            GpuSurfaceState::NeedsReattach { attempts: 0 }
        ),
        "detach with reattach must enter NeedsReattach with zero stale attempts"
    );
    assert!(!ed.presentation.surface.is_attached());
    assert!(!ed.presentation.last_present_was_cpu);
    assert_eq!(ed.presentation.retry, PresentRetry::None);

    // 2. Reattach -> clears busy retry, forces first-visible full frame, zero failed attempts.
    ed.presentation.on_surface_attached();
    assert_eq!(ed.presentation.surface, GpuSurfaceState::Attached);
    assert_eq!(ed.presentation.surface.failed_attempts(), 0);
    assert!(!ed.presentation.surface.needs_reattach());
    assert_eq!(ed.presentation.gpu_state, GpuState::NeedsFull);
    assert_eq!(ed.presentation.retry, PresentRetry::None);

    // 3. First-visible confirmed recovery -> steady Active state with presented size recorded.
    ed.presentation.on_gpu_confirmed_recovery(Some((160, 100)));
    assert_eq!(ed.presentation.gpu_state, GpuState::Active);
    assert_eq!(ed.presentation.presented_phys_size, Some((160, 100)));
    assert!(!ed.presentation.needs_full_gpu_frame());

    // 4. Busy retry escalation -> BusyImmediate -> BusyPending -> BusyBackoff -> confirmed recovery.
    let trimmed =
        ed.presentation
            .record_gpu_present_outcome(true, PresentOutcome::Busy, 1.0 / 60.0, t0);
    assert!(!trimmed);
    assert_eq!(
        ed.presentation.retry,
        PresentRetry::BusyImmediate { streak: 1 }
    );
    assert!(ed.presentation.needs_full_gpu_frame());
    assert!(ed.presentation.retry.redraw_owed());
    assert!(!ed.presentation.retry.is_waiting());

    assert!(ed.presentation.retry.take_due(t0));
    assert_eq!(
        ed.presentation.retry,
        PresentRetry::BusyPending { streak: 1 }
    );
    assert!(!ed.presentation.retry.redraw_owed());

    // Escalate busy streak past immediate threshold into BusyBackoff.
    for _ in 0..4 {
        let _ =
            ed.presentation
                .record_gpu_present_outcome(true, PresentOutcome::Busy, 1.0 / 60.0, t0);
        let _ = ed.presentation.retry.take_due(t0 + Duration::from_secs(10));
    }
    let _ = ed
        .presentation
        .record_gpu_present_outcome(true, PresentOutcome::Busy, 1.0 / 60.0, t0);
    assert!(matches!(
        ed.presentation.retry,
        PresentRetry::BusyBackoff { .. }
    ));
    assert!(ed.presentation.retry.is_waiting());
    assert!(ed.presentation.retry.busy_streak() >= 4);

    // Recovery clears busy streak/retry and returns to steady Active state.
    let _ = ed
        .presentation
        .record_gpu_present_outcome(true, PresentOutcome::Shown, 1.0 / 60.0, t0);
    ed.presentation.on_gpu_confirmed_recovery(Some((160, 100)));
    assert_eq!(ed.presentation.retry, PresentRetry::None);
    assert_eq!(ed.presentation.retry.busy_streak(), 0);
    assert_eq!(ed.presentation.gpu_state, GpuState::Active);

    // 5. Hide -> detaches Wayland surface, arms reattach & full frame, zero stale busy state.
    ed.set_visible(false);
    assert!(!ed.presentation.surface.is_attached());
    assert!(ed.presentation.surface.needs_reattach());
    assert_eq!(ed.presentation.gpu_state, GpuState::NeedsFull);
    assert_eq!(ed.presentation.retry, PresentRetry::None);

    // 6. Reopen -> keeps reattach armed and full redraw scheduled without stale flags.
    ed.presentation.clear_reattach_schedule();
    ed.set_visible(true);
    assert!(ed.presentation.needs_full_gpu_frame());
    assert_eq!(ed.presentation.retry, PresentRetry::None);
    assert!(
        ed.presentation
            .retry
            .wake_delay(t0, refresh, false)
            .is_none(),
        "clean reopen must not leave stale retry wake timers"
    );
    ed.close();
}

#[test]
fn single_damage_plan_encodes_at_most_once_per_frame_and_preserves_zero_hz_idle() {
    struct ToggleEffectsView {
        pulse: f32,
        blur_on: bool,
        dirty: bool,
    }
    impl View for ToggleEffectsView {
        fn changed(&mut self) -> bool {
            std::mem::take(&mut self.dirty)
        }
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            let mut children = vec![
                row([
                    block(48.0, 48.0).fill(Color::oklch(0.35 + self.pulse * 0.2, 0.12, 220.0)),
                    block(80.0, 48.0).fill(Color::oklch(0.2, 0.02, 260.0)),
                    block(48.0, 48.0).fill(Color::oklch(0.55 - self.pulse * 0.2, 0.15, 40.0)),
                ])
                .gap(8.0)
                .pad(8.0),
            ];
            if self.blur_on {
                children.push(
                    block(190.0, 40.0)
                        .fill(Color::oklcha(0.25, 0.04, 240.0, 0.5))
                        .backdrop_blur(4.0),
                );
            }
            morf::prelude::stack(children)
                .w(240.0)
                .h(120.0)
                .fill(Color::oklch(0.12, 0.01, 260.0))
        }
    }

    let mut ed = open_ed(
        240,
        120,
        1.0,
        ToggleEffectsView {
            pulse: 0.1,
            blur_on: false,
            dirty: true,
        },
    );
    if ed.gpu.capabilities().backend == GpuActiveBackend::ParallelCpu {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but GPU backend is unavailable"
        );
        ed.close();
        return;
    }
    ed.set_present_config(Some(PresentConfig::default()));

    let assert_max_one_encode = |ed: &mut MorfEditor<ToggleEffectsView>, label: &str| {
        let before = ed.gpu_scene_encode_count();
        let drew = ed.tick(1.0 / 60.0).expect(label);
        let delta = ed.gpu_scene_encode_count() - before;
        assert!(
            drew && delta <= 1,
            "{label}: expected drew=true and <= 1 scene encode, got drew={drew}, encodes={delta}"
        );
    };

    // 1. First full frame.
    assert_max_one_encode(&mut ed, "initial full frame");

    // 2. Partial UI update (two disjoint tiles).
    ed.driver_mut().view_mut().pulse = 0.5;
    ed.driver_mut().view_mut().dirty = true;
    assert_max_one_encode(&mut ed, "partial UI update");

    // 3. Toggle BackdropBlur ON -> upfront plan promotes to Full in 1 encode.
    ed.driver_mut().view_mut().blur_on = true;
    ed.driver_mut().view_mut().pulse = 0.7;
    ed.driver_mut().view_mut().dirty = true;
    assert_max_one_encode(&mut ed, "backdrop blur ON");

    // 4. Two disjoint tiles overlapping live BackdropBlur -> upfront merged bbox in 1 encode!
    ed.driver_mut().view_mut().pulse = 0.25;
    ed.driver_mut().view_mut().dirty = true;
    assert_max_one_encode(&mut ed, "multi-tile partial over backdrop blur");

    // 5. Toggle BackdropBlur OFF -> upfront effects_toggled Full in 1 encode.
    ed.driver_mut().view_mut().blur_on = false;
    ed.driver_mut().view_mut().pulse = 0.4;
    ed.driver_mut().view_mut().dirty = true;
    assert_max_one_encode(&mut ed, "backdrop blur OFF");

    // 6. Resize -> 1 encode.
    ed.resize(280, 140, 1.0);
    assert_max_one_encode(&mut ed, "resize frame");

    // 7. Expose -> 1 encode.
    let before = ed.gpu_scene_encode_count();
    ed.present_expose().expect("expose");
    assert!(
        ed.gpu_scene_encode_count() - before <= 1,
        "expose must execute <= 1 scene encode"
    );

    // 8. Hide -> reveal -> expose -> 1 encode.
    ed.set_visible(false);
    ed.set_visible(true);
    let before = ed.gpu_scene_encode_count();
    ed.present_expose().expect("reveal expose");
    assert!(
        ed.gpu_scene_encode_count() - before <= 1,
        "reveal expose must execute <= 1 scene encode"
    );

    // 9. Strict 0-Hz idle preserved after settle.
    assert!(
        !ed.wants_frame(),
        "static settled editor must not want frames"
    );
    assert!(
        !ed.redraw_owed(),
        "static settled editor must not owe redraws"
    );
    // Mark first-frame shown settled (headless offscreen editor already reported FirstFramePresentOk).
    let wake = ed.autonomous_wake_delay(Instant::now(), Duration::from_millis(16));
    assert!(
        wake.is_none(),
        "settled editor must return None wake delay for 0-Hz idle, got {wake:?}"
    );
    let idle_encodes = ed.gpu_scene_encode_count();
    for _ in 0..5 {
        assert!(
            !ed.tick(1.0 / 60.0).expect("idle tick"),
            "idle tick must not draw"
        );
    }
    assert_eq!(
        ed.gpu_scene_encode_count(),
        idle_encodes,
        "idle ticks must execute zero scene encodes"
    );
    ed.close();
}

#[test]
fn deferred_native_startup_preserves_reattach_across_set_present_config() {
    struct SolidView;
    impl View for SolidView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(160.0, 90.0).fill(Color::oklch(0.25, 0.04, 240.0))
        }
    }

    let mut win = NativeWindow::open(ParentWindow::Headless, 160, 90, "deferred-hdr-reattach")
        .expect("headless window");
    win.set_headless_surface_ready(false);

    let mut ed =
        MorfEditor::from_window(win, 160, 90, 1.0, Backdrop::Opaque, SolidView).expect("editor");
    ed.test_surface_handle = Some(RawSurfaceHandle::Wayland {
        display: 0x1000,
        surface: 0x2000,
    });
    ed.presentation.gpu_state = GpuState::NeedsFull;
    ed.presentation.surface = GpuSurfaceState::NeedsReattach { attempts: 0 };
    ed.presentation.deferred = DeferredPresent::UntilSurfaceReady;

    // Toggling HDR PresentConfig while native surface is still deferred must NEVER clobber
    // pending native reattachment or enter headless offscreen mode.
    ed.set_present_config(Some(PresentConfig {
        bloom_intensity: 0.35,
        bloom_threshold: 0.8,
        direct: true,
        ..PresentConfig::default()
    }));
    assert_eq!(
        ed.presentation.surface,
        GpuSurfaceState::NeedsReattach { attempts: 0 },
        "set_present_config(Some(hdr)) must preserve NeedsReattach on native windows"
    );
    assert!(
        !ed.presentation.offscreen_present,
        "native window must not enter headless offscreen mode while awaiting surface_ready"
    );
    assert_eq!(ed.presentation.deferred, DeferredPresent::UntilSurfaceReady);

    // Once native surface becomes ready, newly_ready keeps reattachment armed and tick
    // invokes `try_reattach_gpu_surface` (which drains the pending reattach on the ready
    // tick instead of getting stuck in offscreen mode).
    ed.window_mut().set_headless_surface_ready(true);
    assert!(ed.wants_frame());
    let _ = ed.tick(1.0 / 60.0).expect("ready tick");
    assert_eq!(ed.presentation.deferred, DeferredPresent::None);
    assert!(
        !ed.presentation.surface.needs_reattach(),
        "ready tick must invoke try_reattach_gpu_surface and consume pending reattach, got {:?}",
        ed.presentation.surface
    );
    assert!(!ed.presentation.offscreen_present);

    // Contrast: a truly headless editor (no native surface) still enters offscreen mode.
    ed.test_surface_handle = None;
    ed.set_present_config(Some(PresentConfig::default()));
    assert!(ed.presentation.offscreen_present);
    assert!(ed.gpu_target());
    ed.close();
}

#[test]
fn occluded_present_expose_while_surface_not_ready_preserves_until_surface_ready() {
    struct SolidView;
    impl View for SolidView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(160.0, 90.0).fill(Color::oklch(0.22, 0.03, 250.0))
        }
    }

    let mut win = NativeWindow::open(ParentWindow::Headless, 160, 90, "occluded-unready-expose")
        .expect("headless window");
    win.set_headless_surface_ready(false);

    let mut ed =
        MorfEditor::from_window(win, 160, 90, 1.0, Backdrop::Opaque, SolidView).expect("editor");
    ed.test_surface_handle = Some(RawSurfaceHandle::Wayland {
        display: 0x1000,
        surface: 0x2000,
    });
    ed.presentation.deferred = DeferredPresent::UntilSurfaceReady;
    ed.presentation.surface = GpuSurfaceState::Detached { failed_attempts: 0 };
    ed.explicitly_hidden = true;

    // Occluded/hidden expose while !surface_ready must preserve UntilSurfaceReady rather than
    // downgrading to CpuOccluded (which would skip newly_ready reattach when surface_ready flips).
    ed.present_expose().expect("occluded unready expose");
    assert_eq!(
        ed.presentation.deferred,
        DeferredPresent::UntilSurfaceReady,
        "present_expose while !surface_ready must preserve UntilSurfaceReady"
    );

    ed.explicitly_hidden = false;
    ed.window_mut().set_headless_surface_ready(true);
    assert!(
        ed.wants_frame(),
        "preserved UntilSurfaceReady must wake editor when surface becomes ready"
    );
    assert!(ed.tick(1.0 / 60.0).expect("ready tick"));
    assert_eq!(ed.presentation.deferred, DeferredPresent::None);
    ed.close();
}

#[test]
fn unified_gpu_state_retirement_recovery_and_forced_cpu_invariants() {
    let detached = GpuSurfaceState::Detached { failed_attempts: 0 };

    // ForcedCpu starts locked and refuses every transition that could re-enable GPU.
    let mut forced = PresentationState::new(true, detached, true, true);
    assert_eq!(forced.gpu_state, GpuState::ForcedCpu);
    assert!(forced.gpu_state.is_explicit_cpu());
    assert!(forced.gpu_state.is_cpu_locked());
    assert!(!forced.gpu_state.is_gpu_ready());
    forced.on_retire_to_cpu();
    assert_eq!(forced.gpu_state, GpuState::ForcedCpu);
    forced.invalidate_gpu_frame();
    forced.mark_needs_full();
    forced.on_physical_resize(true);
    forced.on_gpu_confirmed_recovery(Some((200, 100)));
    forced.on_retry_hardware(true, true, true);
    assert_eq!(forced.gpu_state, GpuState::ForcedCpu);
    assert_eq!(forced.surface, detached);
    assert!(!forced.on_present_config_changed(true, true, true, false));
    assert!(!forced.offscreen_present);
    assert!(
        forced
            .gpu_state
            .enter_cpu_fallback(FallbackCause::SubmitFailed, 0),
        "ForcedCpu suppresses duplicate fallback logging and stays ForcedCpu"
    );
    assert_eq!(forced.gpu_state, GpuState::ForcedCpu);

    // Hardware-eligible lifecycle: NeedsFull -> Active -> CpuFallback (backoff) -> RetiredToCpu -> NeedsFull.
    let mut st = PresentationState::new(false, detached, false, true);
    assert_eq!(st.gpu_state, GpuState::NeedsFull);
    st.on_surface_attached();
    assert!(st.surface.is_attached());
    assert_eq!(st.gpu_state, GpuState::NeedsFull);
    st.on_gpu_confirmed_recovery(Some((320, 200)));
    assert_eq!(st.gpu_state, GpuState::Active);
    assert!(!st.needs_full_gpu_frame());

    // Submit fallback exponential backoff and physical resize recovery.
    assert!(
        !st.gpu_state
            .enter_cpu_fallback(FallbackCause::SubmitFailed, 0)
    );
    assert_eq!(
        st.gpu_state,
        GpuState::CpuFallback {
            cause: FallbackCause::SubmitFailed,
            fingerprint: 0,
            retry_in: 30,
            backoff: 30,
        }
    );
    assert!(
        st.gpu_state
            .enter_cpu_fallback(FallbackCause::SubmitFailed, 0)
    );
    assert_eq!(
        st.gpu_state,
        GpuState::CpuFallback {
            cause: FallbackCause::SubmitFailed,
            fingerprint: 0,
            retry_in: 60,
            backoff: 60,
        }
    );
    assert!(!st.tick_submit_fallback_retry());
    st.on_physical_resize(false);
    assert_eq!(st.gpu_state, GpuState::NeedsFull);

    // Encode fallback stays in CpuFallback across physical resize (until scene fingerprint changes).
    assert!(
        !st.gpu_state
            .enter_cpu_fallback(FallbackCause::Encode(Fallback::Images), 42)
    );
    st.on_physical_resize(false);
    assert!(matches!(
        st.gpu_state,
        GpuState::CpuFallback {
            cause: FallbackCause::Encode(Fallback::Images),
            fingerprint: 42,
            ..
        }
    ));

    // Retirement clears pending reattach and blocks all non-retry-gate transitions.
    st.on_surface_detached(true);
    assert!(st.surface.needs_reattach());
    st.on_retire_to_cpu();
    assert_eq!(st.gpu_state, GpuState::RetiredToCpu);
    assert!(!st.surface.needs_reattach());
    st.invalidate_gpu_frame();
    st.mark_needs_full();
    st.on_physical_resize(true);
    st.on_gpu_confirmed_recovery(Some((320, 200)));
    assert!(
        st.gpu_state
            .enter_cpu_fallback(FallbackCause::SubmitFailed, 0)
    );
    assert_eq!(
        st.gpu_state,
        GpuState::RetiredToCpu,
        "none of invalidate/resize/confirmed/fallback may escape RetiredToCpu"
    );

    // Only explicit hardware retry re-enables RetiredToCpu into NeedsFull + reattach.
    st.on_retry_hardware(true, false, true);
    assert_eq!(st.gpu_state, GpuState::NeedsFull);
    assert!(st.surface.needs_reattach());
    assert!(should_reattach_wayland_on_show(
        st.gpu_state,
        false,
        GpuActiveBackend::Vulkan
    ));
    assert!(!should_reattach_wayland_on_show(
        GpuState::RetiredToCpu,
        false,
        GpuActiveBackend::Vulkan
    ));
}

#[test]
fn gpu_atlas_state_typed_lifecycle_transitions() {
    let mut atlases = GpuAtlases::new(2048);
    assert_eq!(
        atlases.images,
        GpuAtlasState::Unregistered {
            preferred_side: 2048,
            generation: 0,
        }
    );
    assert!(!atlases.images.is_registered());
    assert!(!atlases.images.has_storage());
    assert_eq!(atlases.images.side(), 2048);
    assert!(!atlases.shader_data_registered);

    // Unregistered -> Sampled at preferred side (no resize, generation unchanged).
    assert!(!atlases.register_images(2048, false, false));
    assert_eq!(
        atlases.images,
        GpuAtlasState::Sampled {
            side: 2048,
            generation: 0,
        }
    );
    assert!(atlases.images.is_registered());
    assert!(!atlases.images.has_storage());

    // Sampled grow preserves Sampled variant and bumps generation.
    atlases.images.set(4096, atlases.images.has_storage(), true);
    assert_eq!(
        atlases.images,
        GpuAtlasState::Sampled {
            side: 4096,
            generation: 1,
        }
    );

    // Sampled -> Storage upgrade at same side bumps generation and switches variant.
    assert!(!atlases.register_images(4096, true, true));
    assert_eq!(
        atlases.images,
        GpuAtlasState::Storage {
            side: 4096,
            generation: 2,
        }
    );
    assert!(atlases.images.has_storage());

    // Storage step-down resizes, caps max_side, and bumps generation.
    assert!(atlases.register_images(1024, true, true));
    assert_eq!(
        atlases.images,
        GpuAtlasState::Storage {
            side: 1024,
            generation: 3,
        }
    );
    assert_eq!(atlases.max_side, 1024);

    // Device-loss rebuild resets IMAGES to Unregistered, clears SHADER_DATA, restores max_side,
    // and preserves monotonic generation across rebuilds.
    atlases.shader_data_registered = true;
    atlases.reset_for_rebuild(2048);
    assert_eq!(
        atlases.images,
        GpuAtlasState::Unregistered {
            preferred_side: 2048,
            generation: 3,
        }
    );
    assert!(!atlases.images.is_registered());
    assert!(!atlases.images.has_storage());
    assert!(!atlases.shader_data_registered);
    assert_eq!(atlases.max_side, crate::images::IMAGE_TEXTURE_SIDE);

    // Explicit generation bump works even while Unregistered.
    atlases.images.bump_generation();
    assert_eq!(atlases.images.generation(), 4);
}

#[test]
fn compute_handle_reports_the_largest_atlas_the_device_allows() {
    struct Empty;
    impl View for Empty {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            morf::prelude::spacer()
        }
    }
    let mut ed =
        MorfEditor::open(ParentWindow::Headless, 64, 64, 1.0, "AtlasSide", Empty).expect("open");
    let handle = ed.compute_handle();
    assert_eq!(handle.max_image_side(), crate::images::IMAGE_TEXTURE_SIDE);
    // What a failed growth leaves behind.
    ed.atlas.max_side = crate::images::INITIAL_IMAGE_TEXTURE_SIDE;
    ed.sync_compute_handle();
    assert_eq!(
        handle.max_image_side(),
        crate::images::INITIAL_IMAGE_TEXTURE_SIDE
    );
}

#[test]
fn register_atlas_images_clears_slots_bumps_generation_and_invalidates_frame() {
    struct ImgView(morf::Image);
    impl View for ImgView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            morf::prelude::image(self.0.clone()).size(64.0, 64.0)
        }
    }
    let img = morf::Image::from_rgba(16, 16, vec![255u8; 16 * 16 * 4]).expect("img");
    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        128,
        64,
        1.0,
        "ImgAtlas",
        ImgView(img),
    )
    .expect("open");
    ed.presentation.surface = GpuSurfaceState::Attached;
    ed.presentation.gpu_state = GpuState::Active;
    let _ = ed.driver.advance(1.0 / 60.0).expect("settle initial dirty");
    assert!(!ed.presentation.needs_full_gpu_frame());

    // Populate a resident slot in the encoder image atlas before external replacement.
    assert!(ed.encode_gpu(1.0, [128, 64], None).is_some());
    assert!(!ed.gpu_encoder.images().is_empty());

    let gen_before = ed.atlas.images.generation();
    let epoch_before = ed.compute_handle().atlas_epoch();

    // 1. Replacing IMAGES with a new side and storage flag must clear slots, resize encoder,
    //    bump generation + compute atlas epoch, mark full-frame invalidation, and dirty driver.
    ed.register_atlas(AtlasTextureDesc::images(AtlasTextureId::IMAGES, 1024).with_storage(true))
        .expect("register IMAGES storage 1024");
    assert_eq!(
        ed.atlas.images,
        GpuAtlasState::Storage {
            side: 1024,
            generation: gen_before + 1,
        }
    );
    assert!(ed.gpu_encoder.images().is_empty());
    assert_eq!(ed.gpu_encoder.images().side(), 1024);
    assert_eq!(ed.presentation.gpu_state, GpuState::NeedsFull);
    assert!(ed.presentation.needs_full_gpu_frame());
    assert!(ed.wants_frame());
    assert!(ed.compute_handle().atlas_epoch() > epoch_before);

    // 2. Replacing IMAGES at the same side with sampled-only must still reset resident slots,
    //    bump generation + compute atlas epoch, and invalidate Active -> NeedsFull.
    ed.presentation.gpu_state = GpuState::Active;
    let _ = ed.driver.advance(1.0 / 60.0).expect("settle dirty");
    assert!(ed.encode_gpu(1.0, [128, 64], None).is_some());
    assert!(!ed.gpu_encoder.images().is_empty());

    let gen_mid = ed.atlas.images.generation();
    let epoch_mid = ed.compute_handle().atlas_epoch();
    ed.register_atlas(AtlasTextureDesc::images(AtlasTextureId::IMAGES, 1024))
        .expect("register IMAGES sampled 1024");
    assert_eq!(
        ed.atlas.images,
        GpuAtlasState::Sampled {
            side: 1024,
            generation: gen_mid + 1,
        }
    );
    assert!(ed.gpu_encoder.images().is_empty());
    assert_eq!(ed.presentation.gpu_state, GpuState::NeedsFull);
    assert!(ed.wants_frame());
    assert!(ed.compute_handle().atlas_epoch() > epoch_mid);

    // 3. Invalid IMAGES descriptors (tiny <4, non-square, wrong format) must be rejected BEFORE
    //    touching GPU or editor state.
    ed.presentation.gpu_state = GpuState::Active;
    let _ = ed.driver.advance(1.0 / 60.0).expect("settle dirty");
    assert!(ed.encode_gpu(1.0, [128, 64], None).is_some());
    assert!(!ed.gpu_encoder.images().is_empty());
    let snap_atlas = ed.atlas;
    let snap_epoch = ed.compute_handle().atlas_epoch();

    for bad in [
        AtlasTextureDesc::images(AtlasTextureId::IMAGES, 1),
        AtlasTextureDesc::images(AtlasTextureId::IMAGES, 3),
        AtlasTextureDesc {
            id: AtlasTextureId::IMAGES,
            format: AtlasFormat::Rgba8Unorm,
            width: 512,
            height: 256,
            storage: false,
        },
    ] {
        assert_eq!(
            ed.register_atlas(bad),
            Err(FfiError::InvalidDimensions {
                width: bad.width,
                height: bad.height,
            })
        );
    }
    assert_eq!(
        ed.register_atlas(AtlasTextureDesc {
            id: AtlasTextureId::IMAGES,
            format: AtlasFormat::Rgba16Float,
            width: 1024,
            height: 1024,
            storage: false,
        }),
        Err(FfiError::AtlasFormatMismatch(AtlasTextureId::IMAGES))
    );

    // 4. Incompatible SHADER_DATA (wrong dimensions or format) and reserved GLYPH_CURVES /
    //    COLOR_RAMP must be rejected without mutating GPU or editor state.
    assert_eq!(
        ed.register_atlas(AtlasTextureDesc::shader_data(
            AtlasTextureId::SHADER_DATA,
            512
        )),
        Err(FfiError::InvalidDimensions {
            width: 512,
            height: 512,
        })
    );
    assert_eq!(
        ed.register_atlas(AtlasTextureDesc {
            id: AtlasTextureId::SHADER_DATA,
            format: AtlasFormat::Rgba32Float,
            width: crate::images::DATA_TEXTURE_SIDE,
            height: crate::images::DATA_TEXTURE_SIDE,
            storage: false,
        }),
        Err(FfiError::AtlasFormatMismatch(AtlasTextureId::SHADER_DATA))
    );
    assert!(
        ed.register_atlas(AtlasTextureDesc::glyph_curves(AtlasTextureId::GLYPH_CURVES))
            .is_err()
    );
    assert!(
        ed.register_atlas(AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP))
            .is_err()
    );

    // Rejected calls must leave existing atlas state, encoder slots, and GPU state untouched.
    assert_eq!(ed.atlas, snap_atlas);
    assert!(!ed.gpu_encoder.images().is_empty());
    assert_eq!(ed.gpu_encoder.images().side(), 1024);
    assert_eq!(ed.presentation.gpu_state, GpuState::Active);
    assert_eq!(ed.compute_handle().atlas_epoch(), snap_epoch);
    assert!(!ed.gpu.has_registered_atlas(AtlasTextureId::SHADER_DATA));

    // 5. Valid SHADER_DATA (1024x1024 R32Float) registers and invalidates cleanly, and custom
    //    external atlas IDs (e.g. COMPUTE_TARGET / scene3d) remain completely unrestricted.
    ed.register_atlas(AtlasTextureDesc::shader_data(
        AtlasTextureId::SHADER_DATA,
        crate::images::DATA_TEXTURE_SIDE,
    ))
    .expect("valid SHADER_DATA registers cleanly");
    assert!(ed.atlas.shader_data_registered);
    assert_eq!(ed.presentation.gpu_state, GpuState::NeedsFull);

    let custom_compute = AtlasTextureDesc::storage_rgba16f(AtlasTextureId::COMPUTE_TARGET, 64, 32);
    ed.register_atlas(custom_compute)
        .expect("custom compute target atlas must remain unrestricted");
    assert!(ed.gpu.has_registered_atlas(AtlasTextureId::COMPUTE_TARGET));

    let scene3d_id = AtlasTextureId(AtlasTextureId::SCENE3D_BASE.0 + 1);
    let custom_scene3d = AtlasTextureDesc::storage_rgba8(scene3d_id, 256, 128);
    ed.register_atlas(custom_scene3d)
        .expect("custom scene3d atlas must remain unrestricted");
    assert!(ed.gpu.has_registered_atlas(scene3d_id));
    ed.close();
}

#[test]
fn async_first_present_grace_prevents_false_ui_never_visible_and_syncs_eligible_time() {
    use moose_core::diagnostics::{
        ReportKind, SessionGuard, SessionInfo, take_pending_crash_reports_in,
    };

    let _diag_lock = lock_unpoison(&DIAG_SESSION_TEST_LOCK);
    struct StaticView;
    impl View for StaticView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(320.0, 200.0).fill(Color::from_rgb8(60, 120, 200))
        }
    }

    static NONCE: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "moose-morf-async-first-present-grace-{}-{}",
        std::process::id(),
        NONCE.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp diag dir");
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());

    let plugin_id = "com.matari.test.async_first_present_grace";
    let guard = SessionGuard::begin_in(
        &dir,
        SessionInfo {
            plugin_id: plugin_id.to_owned(),
            plugin_name: "AsyncGrace".to_owned(),
            plugin_version: "0.1.0".to_owned(),
            git_sha: "0000000".to_owned(),
            format: moose_core::HostFormat::Vst3,
            host_name: "TestHost".to_owned(),
        },
    );
    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        320,
        200,
        1.0,
        "AsyncGrace",
        StaticView,
    )
    .expect("open");
    let health_sink = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    ed.bind_diagnostics_session(guard.handle());
    ed.set_ui_health_test_sink(std::rc::Rc::clone(&health_sink));
    // Build once so the initial scene is clean (simulating a cold first frame that just finished
    // building and submitted to an async Metal backend with `confirmed_present_frames == Some(0)`).
    assert!(ed.tick(0.016).unwrap());
    ed.shown_frames = 0;
    ed.first_frame_present_ok_reported = false;
    ed.first_visible_recheck = None;
    ed.eligible_since = Some(ed.opened_at);
    ed.eligible_elapsed = Duration::ZERO;
    ed.test_confirmed_gpu_presents = Some(0);
    ed.window
        .set_headless_visibility_snapshot(Some(morf_os::WindowVisibilitySnapshot {
            view_hidden: false,
            has_window: true,
            occlusion_bits: 2,
            view_w: 320,
            view_h: 200,
            layer_w: 320,
            layer_h: 200,
            drawable_w: 320,
            drawable_h: 200,
        }));

    // Simulate a slow cold first frame (10 s) that just submitted to an async Metal backend
    // (`confirmed_present_frames == Some(0)`). Checking 1 ms after first submission MUST NOT
    // falsely fire `ui_never_visible` or `ui.attach_visibility_timeout`.
    let submit_at = ed.opened_at + Duration::from_secs(10);
    ed.first_frame_submitted_reported = true;
    ed.first_frame_submitted_at = Some(submit_at);
    ed.maybe_report_ui_never_visible(submit_at + Duration::from_millis(1));
    assert!(
        !ed.never_visible_reported,
        "ui_never_visible must not fire 1 ms after first async submission"
    );
    assert!(
        !ed.wall_clock_visibility_timeout_reported,
        "attach timeout must not fire 1 ms after first async submission"
    );
    assert!(
        ed.eligible_elapsed >= Duration::from_secs(10),
        "eligible_elapsed must be sampled cleanly before timeout checks"
    );
    assert_eq!(
        ed.autonomous_wake_delay(
            submit_at + Duration::from_millis(1),
            Duration::from_millis(16)
        ),
        Some(UNSEEN_RETRY),
        "editor must stay awake at UNSEEN_RETRY during async first-present confirmation grace without spinning at 0 ms"
    );

    // If Metal completes 10 ms later, FirstFramePresentOk fires and ui_never_visible never triggers.
    ed.test_confirmed_gpu_presents = Some(1);
    ed.maybe_report_ui_never_visible(submit_at + Duration::from_millis(10));
    assert!(ed.has_shown_first_frame());
    assert!(!ed.never_visible_reported);
    ed.close();
    drop(guard);

    let reports = take_pending_crash_reports_in(&dir, plugin_id);
    assert!(
        reports
            .iter()
            .all(|r| r.report.kind != ReportKind::UiNeverVisible),
        "async confirmation inside grace must never emit UiNeverVisible"
    );

    // Now verify that if async completion truly never arrives past grace expiry, ui_never_visible
    // DOES fire and includes both `eligible_ms=` and `since_submit_ms=`.
    let plugin_id2 = "com.matari.test.async_first_present_stuck";
    let guard2 = SessionGuard::begin_in(
        &dir,
        SessionInfo {
            plugin_id: plugin_id2.to_owned(),
            plugin_name: "AsyncStuck".to_owned(),
            plugin_version: "0.1.0".to_owned(),
            git_sha: "0000000".to_owned(),
            format: moose_core::HostFormat::Vst3,
            host_name: "TestHost".to_owned(),
        },
    );
    let mut ed2 = MorfEditor::open(
        ParentWindow::Headless,
        320,
        200,
        1.0,
        "AsyncStuck",
        StaticView,
    )
    .expect("open");
    ed2.bind_diagnostics_session(guard2.handle());
    ed2.set_ui_health_test_sink(health_sink);
    ed2.test_confirmed_gpu_presents = Some(0);
    let submit_at2 = ed2.opened_at + Duration::from_secs(6);
    ed2.first_frame_submitted_reported = true;
    ed2.first_frame_submitted_at = Some(submit_at2);
    ed2.maybe_report_ui_never_visible(
        submit_at2 + ASYNC_FIRST_PRESENT_CONFIRM_GRACE + Duration::from_millis(50),
    );
    assert!(
        ed2.never_visible_reported,
        "stuck async first frame past grace expiry must still emit ui_never_visible"
    );
    ed2.close();
    drop(guard2);
    let reports2 = take_pending_crash_reports_in(&dir, plugin_id2);
    let nv = reports2
        .iter()
        .find(|r| r.report.kind == ReportKind::UiNeverVisible)
        .and_then(|r| r.report.ui_never_visible.as_ref())
        .expect("UiNeverVisible crash report recorded");
    assert!(
        nv.reason.contains("since_submit_ms="),
        "ui_never_visible reason must separate post-submit wait: {}",
        nv.reason
    );
}

#[test]
fn placeholder_au_view_stays_alive_and_renders_immediately_when_sized() {
    struct StaticView;
    impl View for StaticView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(320.0, 200.0).fill(Color::from_rgb8(90, 180, 120))
        }
    }

    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        320,
        200,
        1.0,
        "PlaceholderAU",
        StaticView,
    )
    .expect("open");
    // Host opens with a 1×1 placeholder view attached to a window.
    ed.window
        .set_headless_visibility_snapshot(Some(morf_os::WindowVisibilitySnapshot {
            view_hidden: false,
            has_window: true,
            occlusion_bits: 2,
            view_w: 1,
            view_h: 1,
            layer_w: 1,
            layer_h: 1,
            drawable_w: 1,
            drawable_h: 1,
        }));

    let _ = ed.tick(0.0).expect("placeholder tick");
    assert!(
        !ed.has_shown_first_frame(),
        "1×1 placeholder view must not earn FirstFramePresentOk"
    );
    // Even after a hidden GPU present arms `PresentRetry::UnseenBackoff` and
    // `first_visible_recheck`, an attached 1×1 placeholder MUST use the 500 ms
    // `DETACHED_ATTACH_RETRY` cadence instead of early-returning the 100 ms `UNSEEN_RETRY`.
    ed.record_frame_present_milestones(true, Some(PresentOutcome::Hidden));
    ed.apply_gpu_present_retry(true, PresentOutcome::Hidden);
    let now = Instant::now();
    assert_eq!(
        ed.autonomous_wake_delay(now, Duration::from_millis(16)),
        Some(DETACHED_ATTACH_RETRY),
        "attached 1×1 placeholder must pace wakes at 500 ms before 5 s timeout"
    );
    ed.wall_clock_visibility_timeout_reported = true;
    assert_eq!(
        ed.autonomous_wake_delay(now, Duration::from_millis(16)),
        Some(DETACHED_ATTACH_RETRY),
        "placeholder view must stay awake on 500 ms retry even past 5 s timeout"
    );

    // Host finishes layout and resizes view to 320×200 without sending Expose.
    ed.window
        .set_headless_visibility_snapshot(Some(morf_os::WindowVisibilitySnapshot {
            view_hidden: false,
            has_window: true,
            occlusion_bits: 2,
            view_w: 320,
            view_h: 200,
            layer_w: 320,
            layer_h: 200,
            drawable_w: 320,
            drawable_h: 200,
        }));
    assert!(
        ed.tick(0.016).expect("sized recovery tick"),
        "placeholder transitioning to real size must render immediately"
    );
    assert!(
        ed.has_shown_first_frame(),
        "sized view must complete FirstFramePresentOk"
    );
    assert_eq!(
        ed.autonomous_wake_delay(Instant::now(), Duration::from_millis(16)),
        None,
        "editor must return to 0 Hz idle once visible"
    );
    ed.close();
}

#[test]
fn async_first_present_completion_while_detached_or_placeholder_preserves_recovery() {
    use moose_core::diagnostics::{SessionGuard, SessionInfo};

    let _diag_lock = lock_unpoison(&DIAG_SESSION_TEST_LOCK);
    struct StaticView;
    impl View for StaticView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(320.0, 200.0).fill(Color::from_rgb8(70, 140, 210))
        }
    }

    static NONCE: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "moose-morf-async-blocked-recovery-{}-{}",
        std::process::id(),
        NONCE.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp diag dir");
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());

    let visible_snap = morf_os::WindowVisibilitySnapshot {
        view_hidden: false,
        has_window: true,
        occlusion_bits: 2,
        view_w: 320,
        view_h: 200,
        layer_w: 320,
        layer_h: 200,
        drawable_w: 320,
        drawable_h: 200,
    };
    let cases = [
        (
            "detached",
            morf_os::WindowVisibilitySnapshot {
                has_window: false,
                ..visible_snap
            },
        ),
        (
            "placeholder_1x1",
            morf_os::WindowVisibilitySnapshot {
                view_w: 1,
                view_h: 1,
                layer_w: 1,
                layer_h: 1,
                drawable_w: 1,
                drawable_h: 1,
                ..visible_snap
            },
        ),
    ];

    for (label, blocked_snap) in cases {
        let plugin_id = format!("com.matari.test.async_blocked_{label}");
        let guard = SessionGuard::begin_in(
            &dir,
            SessionInfo {
                plugin_id,
                plugin_name: format!("AsyncBlocked_{label}"),
                plugin_version: "0.1.0".to_owned(),
                git_sha: "0000000".to_owned(),
                format: moose_core::HostFormat::Vst3,
                host_name: "TestHost".to_owned(),
            },
        );
        let mut ed = MorfEditor::open(
            ParentWindow::Headless,
            320,
            200,
            1.0,
            "AsyncBlocked",
            StaticView,
        )
        .expect("open");
        let health_sink = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        ed.bind_diagnostics_session(guard.handle());
        ed.set_ui_health_test_sink(health_sink);

        // Initial frame builds and submits while attached/visible, with async GPU completion still in flight.
        ed.window
            .set_headless_visibility_snapshot(Some(visible_snap));
        assert!(ed.tick(0.016).expect("initial build"));
        let submit_at = Instant::now();
        ed.shown_frames = 0;
        ed.first_frame_present_ok_reported = false;
        ed.first_frame_submitted_reported = true;
        ed.first_frame_submitted_at = Some(submit_at);
        ed.first_visible_recheck = None;
        ed.last_confirmed_gpu_presents = 0;
        ed.test_confirmed_gpu_presents = Some(0);

        // Host detaches or shrinks the view to 1×1 before the async completion arrives.
        ed.window
            .set_headless_visibility_snapshot(Some(blocked_snap));
        ed.test_confirmed_gpu_presents = Some(1);
        ed.sync_confirmed_gpu_presents();

        assert!(
            !ed.has_shown_first_frame(),
            "{label}: async completion while blocked must not prematurely mark FirstFramePresentOk"
        );
        assert_eq!(
            ed.shown_frames, 0,
            "{label}: shown_frames must stay 0 while blocked"
        );
        assert_eq!(
            ed.last_confirmed_gpu_presents, 1,
            "{label}: stale async completion must be consumed so reattach cannot accept it before a fresh frame"
        );
        assert_eq!(
            ed.autonomous_wake_delay(
                submit_at + Duration::from_millis(10),
                Duration::from_millis(16)
            ),
            Some(DETACHED_ATTACH_RETRY),
            "{label}: recovery must remain active at 500 ms after blocked async completion"
        );

        // Once the host reattaches / resizes back to 320×200, syncing alone still does NOT accept
        // the already-consumed stale completion; a fresh render/completion completes first-present.
        ed.window
            .set_headless_visibility_snapshot(Some(visible_snap));
        ed.sync_confirmed_gpu_presents();
        assert!(
            !ed.has_shown_first_frame(),
            "{label}: reattaching alone must not accept consumed pre-block completion"
        );

        // Simulate the fresh post-recovery frame completing asynchronously on the visible view.
        ed.test_confirmed_gpu_presents = Some(2);
        ed.sync_confirmed_gpu_presents();
        assert!(
            ed.has_shown_first_frame(),
            "{label}: post-recovery async completion on visible view must complete FirstFramePresentOk"
        );
        assert_eq!(
            ed.autonomous_wake_delay(
                submit_at + Duration::from_millis(20),
                Duration::from_millis(16)
            ),
            None,
            "{label}: editor must settle back to 0 Hz idle after recovery succeeds"
        );

        // Also confirm real tick-driven unblock immediately renders when starting from blocked state.
        ed.shown_frames = 0;
        ed.first_frame_present_ok_reported = false;
        ed.was_startup_blocked = true;
        ed.test_confirmed_gpu_presents = None;
        assert!(
            ed.tick(0.016).expect("post-recovery tick"),
            "{label}: unblock transition must render immediately on next tick"
        );
        assert!(ed.has_shown_first_frame());

        ed.close();
        drop(guard);
    }
}

#[test]
fn d3d11_device_removed_reason_and_rebuild_retirement_are_surfaced_in_diagnostics() {
    use moose_core::diagnostics::{SessionGuard, SessionInfo};

    let _diag_lock = lock_unpoison(&DIAG_SESSION_TEST_LOCK);
    struct StaticView;
    impl View for StaticView {
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            block(320.0, 200.0)
        }
    }

    static NONCE: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "moose-morf-d3d11-removed-reason-{}-{}",
        std::process::id(),
        NONCE.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp diag dir");
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());

    let plugin_id = "com.matari.test.d3d11_removed_reason";
    let guard = SessionGuard::begin_in(
        &dir,
        SessionInfo {
            plugin_id: plugin_id.to_owned(),
            plugin_name: "D3d11Removed".to_owned(),
            plugin_version: "0.1.0".to_owned(),
            git_sha: "0000000".to_owned(),
            format: moose_core::HostFormat::Standalone,
            host_name: "Standalone".to_owned(),
        },
    );
    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        320,
        200,
        1.0,
        "D3d11Removed",
        StaticView,
    )
    .expect("open");
    let health_sink = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    ed.bind_diagnostics_session(guard.handle());
    ed.set_ui_health_test_sink(std::rc::Rc::clone(&health_sink));
    ed.presentation.surface = GpuSurfaceState::Attached;
    ed.presentation.gpu_state = GpuState::Active;

    let err = GpuSubmitError::Ffi(FfiError::D3d11DeviceRemoved {
        call: "IDXGISwapChain::Present",
        hresult: 0x887A_0005_u32 as i32,
        reason: 0x887A_0006_u32 as i32,
    });
    let action = ed.handle_gpu_submit_error(&err, Instant::now());
    assert_eq!(action, GpuRecoveryAction::RebuildDevice);

    let snap = guard.handle().snapshot();
    assert!(
        snap.breadcrumbs.iter().any(|b| {
            b.detail
                .contains("removed_reason=0x887A0006 (DXGI_ERROR_DEVICE_HUNG)")
                && b.detail.contains("IDXGISwapChain::Present")
        }),
        "diagnostics must record captured GetDeviceRemovedReason(): {:?}",
        snap.breadcrumbs
    );
    ed.close();
}

#[test]
fn clipboard_image_request_delivery_staleness_cap_and_popup_isolation() {
    let _diag_lock = lock_unpoison(&DIAG_SESSION_TEST_LOCK);
    use morf::{
        ClipboardImage, ClipboardImageDelivery, ClipboardImageOutcome, ClipboardImageRequestId,
    };

    #[derive(Default)]
    struct ImagePasteView {
        request_next: Option<usize>,
        pending_id: Option<ClipboardImageRequestId>,
        deliveries: Vec<ClipboardImageDelivery>,
        ctrl_v_triggers_image: bool,
    }

    impl View for ImagePasteView {
        fn claims_key(&self, key: &morf::Key, mods: morf::Mods) -> bool {
            (self.ctrl_v_triggers_image
                && matches!(key, morf::Key::Char('v' | 'V'))
                && mods.command())
                || matches!(key, morf::Key::Escape)
        }

        fn build(&mut self, ui: &mut Ui) -> morf::El {
            if let Some(delivery) = ui.take_clipboard_image() {
                self.deliveries.push(delivery);
            }
            if let Some(limit) = self.request_next.take() {
                self.pending_id = Some(ui.request_clipboard_image_with_limit(limit));
            }
            if self.ctrl_v_triggers_image
                && ui
                    .key_events()
                    .iter()
                    .any(|e| matches!(e.key, morf::Key::Char('v' | 'V')) && e.mods.command())
            {
                self.pending_id = Some(ui.request_clipboard_image());
            }
            block(120.0, 60.0)
        }
    }

    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        240,
        140,
        1.0,
        "ClipImgMain",
        ImagePasteView {
            ctrl_v_triggers_image: true,
            ..ImagePasteView::default()
        },
    )
    .expect("open");
    let _ = ed.tick(1.0 / 60.0).expect("initial tick");

    // 1. Zero background polling: idle frames never touch or deliver clipboard images.
    let png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 42, 43];
    ed.window_mut()
        .set_headless_clipboard_image(Some(ClipboardImage::Png(png.clone())));
    let _ = ed.tick(1.0 / 60.0).expect("idle tick");
    assert!(
        ed.driver().view().deliveries.is_empty(),
        "clipboard image must never be polled without an explicit request"
    );

    // 2. Explicit Ctrl/Cmd+V triggers typed image delivery with matching request ID.
    let mut cmd = NativeMods::default();
    if cfg!(target_os = "macos") {
        cmd.meta = true;
    } else {
        cmd.ctrl = true;
    }
    ed.handle_event(NativeEvent::KeyDown {
        key: NativeKey::Char('v'),
        code: Some(morf_os::PhysicalKey::KeyV),
        text: String::new(),
        mods: cmd,
        repeat: false,
    })
    .expect("key down");
    let _ = ed.tick(1.0 / 60.0).expect("request frame");
    let req_id_1 = ed
        .driver()
        .view()
        .pending_id
        .expect("Ctrl/Cmd+V must issue ClipboardImageRequestId");
    let _ = ed.tick(1.0 / 60.0).expect("delivery frame");
    assert_eq!(
        ed.driver().view().deliveries,
        vec![ClipboardImageDelivery {
            id: req_id_1,
            outcome: ClipboardImageOutcome::Image(ClipboardImage::Png(png.clone())),
        }]
    );

    // 3. Explicit limit enforces Oversized deterministically.
    ed.driver_mut().view_mut().deliveries.clear();
    ed.driver_mut().view_mut().request_next = Some(4);
    ed.driver_mut().mark_dirty();
    let _ = ed.tick(1.0 / 60.0).expect("capped request");
    let req_id_cap = ed.driver().view().pending_id.expect("id");
    let _ = ed.tick(1.0 / 60.0).expect("capped delivery");
    assert_eq!(
        ed.driver().view().deliveries,
        vec![ClipboardImageDelivery {
            id: req_id_cap,
            outcome: ClipboardImageOutcome::Oversized { limit_bytes: 4 },
        }]
    );

    // 4. Async staleness dropping on FocusChanged(false) and PointerCancel.
    ed.driver_mut().view_mut().deliveries.clear();
    let (tx_stale, rx_stale) = std::sync::mpsc::channel();
    ed.window_mut()
        .set_headless_pending_clipboard_image(Some(rx_stale));
    ed.driver_mut().view_mut().request_next = Some(morf::DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES);
    ed.driver_mut().mark_dirty();
    let _ = ed.tick(1.0 / 60.0).expect("arm async image job");
    // Focus loss before completion invalidates the in-flight image read.
    ed.handle_event(NativeEvent::FocusChanged(false))
        .expect("focus lost");
    tx_stale
        .send(ClipboardImageOutcome::Image(ClipboardImage::Png(vec![
            9, 9,
        ])))
        .expect("send late image");
    let _ = ed.tick(1.0 / 60.0).expect("post-focus-loss tick");
    assert!(
        ed.driver().view().deliveries.is_empty(),
        "stale async clipboard image after FocusChanged(false) must be dropped"
    );

    // Same for PointerCancel.
    let (tx_cancel, rx_cancel) = std::sync::mpsc::channel();
    ed.window_mut()
        .set_headless_pending_clipboard_image(Some(rx_cancel));
    ed.driver_mut().view_mut().request_next = Some(morf::DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES);
    ed.driver_mut().mark_dirty();
    let _ = ed.tick(1.0 / 60.0).expect("arm async image job 2");
    ed.handle_event(NativeEvent::PointerCancel)
        .expect("pointer cancel");
    tx_cancel
        .send(ClipboardImageOutcome::Image(ClipboardImage::Png(vec![
            8, 8,
        ])))
        .expect("send cancelled image");
    let _ = ed.tick(1.0 / 60.0).expect("post-cancel tick");
    assert!(
        ed.driver().view().deliveries.is_empty(),
        "stale async clipboard image after PointerCancel must be dropped"
    );

    // 4b. Synchronous delivery queued before FocusChanged(false) must be cleared and never
    //     surface on the next frame.
    ed.window_mut()
        .set_headless_clipboard_image(Some(ClipboardImage::Png(png.clone())));
    ed.driver_mut().view_mut().request_next = Some(morf::DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES);
    ed.driver_mut().mark_dirty();
    let _ = ed.tick(1.0 / 60.0).expect("queue synchronous delivery");
    // Focus loss lands before the next frame renders the queued synchronous delivery.
    ed.handle_event(NativeEvent::FocusChanged(false))
        .expect("focus lost after sync queue");
    let _ = ed.tick(1.0 / 60.0).expect("post-focus-loss sync tick");
    assert!(
        ed.driver().view().deliveries.is_empty(),
        "queued synchronous clipboard image delivery must be dropped on FocusChanged(false)"
    );

    // 4c. Superseded async delivery completing right before a replacement request is processed
    //     (e.g., old job becomes ready right as user presses Ctrl/Cmd+V again) must be dropped
    //     and never surface instead of the replacement request.
    let (tx_old, rx_old) = std::sync::mpsc::channel();
    ed.window_mut()
        .set_headless_pending_clipboard_image(Some(rx_old));
    ed.driver_mut().view_mut().request_next = Some(morf::DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES);
    ed.driver_mut().mark_dirty();
    let _ = ed.tick(1.0 / 60.0).expect("arm old async image job");
    let old_id = ed.driver().view().pending_id.expect("old id");

    // Old async job finishes right as the user triggers a new Ctrl/Cmd+V replacement request
    // (queued input defers pump_with delivery until after advance, right before the replacement
    // request is processed in advance_and_present).
    tx_old
        .send(ClipboardImageOutcome::Image(ClipboardImage::Png(vec![
            0xDE, 0xAD,
        ])))
        .expect("complete superseded async job");
    let (tx_new, rx_new) = std::sync::mpsc::channel();
    ed.window_mut()
        .set_headless_pending_clipboard_image(Some(rx_new));
    ed.handle_event(NativeEvent::KeyDown {
        key: NativeKey::Char('v'),
        code: Some(morf_os::PhysicalKey::KeyV),
        text: String::new(),
        mods: cmd,
        repeat: false,
    })
    .expect("replacement Ctrl/Cmd+V");
    let _ = ed
        .tick(1.0 / 60.0)
        .expect("frame issuing replacement async request");
    let replacement_id = ed.driver().view().pending_id.expect("replacement id");
    assert!(replacement_id > old_id);
    // Late manual delivery for the superseded ID must also be rejected at delivery time.
    assert!(
        !ed.driver_mut()
            .deliver_clipboard_image(ClipboardImageDelivery {
                id: old_id,
                outcome: ClipboardImageOutcome::Image(ClipboardImage::Png(vec![0xBA, 0xAD])),
            })
    );
    // Another tick while replacement is still pending must NOT surface the superseded old image.
    let _ = ed.tick(1.0 / 60.0).expect("pending replacement tick");
    assert!(
        ed.driver().view().deliveries.is_empty(),
        "superseded async delivery must not surface while replacement request is in flight"
    );
    // Completing the replacement delivers ONLY the replacement with matching ID.
    let replacement_png = vec![0x89, b'P', b'N', b'G', 0x55, 0x66];
    tx_new
        .send(ClipboardImageOutcome::Image(ClipboardImage::Png(
            replacement_png.clone(),
        )))
        .expect("complete replacement async job");
    let _ = ed.tick(1.0 / 60.0).expect("deliver replacement");
    let _ = ed.tick(1.0 / 60.0).expect("consume replacement");
    assert_eq!(
        ed.driver().view().deliveries,
        vec![ClipboardImageDelivery {
            id: replacement_id,
            outcome: ClipboardImageOutcome::Image(ClipboardImage::Png(replacement_png)),
        }]
    );
    ed.driver_mut().view_mut().deliveries.clear();

    // 4d. Same-batch invalidation: Ctrl/Cmd+V followed by Escape in a single tick must NOT
    //     resurrect the canceled clipboard image request or deliver a synchronous image.
    ed.window_mut()
        .set_headless_clipboard_image(Some(ClipboardImage::Png(png.clone())));
    ed.handle_event(NativeEvent::KeyDown {
        key: NativeKey::Char('v'),
        code: Some(morf_os::PhysicalKey::KeyV),
        text: String::new(),
        mods: cmd,
        repeat: false,
    })
    .expect("batch Ctrl/Cmd+V");
    ed.handle_event(NativeEvent::KeyDown {
        key: NativeKey::Escape,
        code: Some(morf_os::PhysicalKey::Escape),
        text: String::new(),
        mods: NativeMods::default(),
        repeat: false,
    })
    .expect("batch Escape");
    let _ = ed
        .tick(1.0 / 60.0)
        .expect("same-batch request + escape tick");
    let _ = ed
        .tick(1.0 / 60.0)
        .expect("follow-up tick after same-batch escape");
    assert!(
        ed.driver().view().deliveries.is_empty(),
        "clipboard image request canceled by Escape in the same batch must never be executed or delivered"
    );

    // 5. Popup child window opened via PluginWindowManager routes clipboard image strictly to popup.
    let popup_deliveries = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let popup_req_flag = std::rc::Rc::new(std::cell::Cell::new(true));

    struct PopupImgView {
        request_once: std::rc::Rc<std::cell::Cell<bool>>,
        deliveries: std::rc::Rc<std::cell::RefCell<Vec<ClipboardImageDelivery>>>,
    }
    impl View for PopupImgView {
        fn build(&mut self, ui: &mut Ui) -> morf::El {
            if let Some(d) = ui.take_clipboard_image() {
                self.deliveries.borrow_mut().push(d);
            }
            if self.request_once.replace(false) {
                let _ = ui.request_clipboard_image();
            }
            block(100.0, 60.0)
        }
    }

    let mut mgr = crate::PluginWindowManager::new(morf_os::WindowCaps {
        windows: true,
        ..morf_os::WindowCaps::default()
    });
    let popup_req = morf_os::WindowRequest {
        title: "PopupImg".into(),
        size: (180, 120),
        min_size: (100, 80),
        resizable: false,
        backdrop: morf_os::Backdrop::Opaque,
        placement: morf_os::Placement::Centered,
        focus: true,
    };
    let opened = mgr
        .open_with_view(
            ed.window(),
            popup_req,
            morf_os::UserIntent::from_input(1, 100),
            PopupImgView {
                request_once: std::rc::Rc::clone(&popup_req_flag),
                deliveries: std::rc::Rc::clone(&popup_deliveries),
            },
        )
        .expect("open popup");
    let popup_png = vec![0x89, b'P', b'N', b'G', 7, 7, 7];
    mgr.window_mut(opened.id)
        .expect("popup window")
        .set_headless_clipboard_image(Some(ClipboardImage::Png(popup_png.clone())));
    // First tick issues request_clipboard_image; second tick delivers to popup only.
    assert!(
        mgr.tick_all(1.0 / 60.0),
        "popup request tick must wake next frame"
    );
    let _ = mgr.tick_all(1.0 / 60.0);
    assert_eq!(
        popup_deliveries.borrow().len(),
        1,
        "popup window must receive its own clipboard image delivery"
    );
    assert_eq!(
        popup_deliveries.borrow()[0].outcome,
        ClipboardImageOutcome::Image(ClipboardImage::Png(popup_png))
    );
    assert!(
        ed.driver().view().deliveries.is_empty(),
        "popup clipboard image must never leak into main editor"
    );

    mgr.close_all();
    ed.close();
}

//! A gesture open when the view is cancelled (window close, `View::cancel`, a lost pointer) still
//! closes: every `begin` a bound control sends gets its `end`.

use morf::prelude::{El, Vec2, col, spacer};
use morf_kit::Tokens;
use morf_kit::testing::{Bench, Call, Recorder, centre};
use morf_kit_controls::{fader, knob, slider};

type Control = fn(&mut morf::Ui, &Tokens, &mut Recorder) -> El;

const CONTROLS: [(&str, Control); 3] = [
    ("knob", |ui, t, v| knob(ui, t, v).el()),
    ("slider", |ui, t, v| slider(ui, t, v).el()),
    ("fader", |ui, t, v| {
        fader(ui, t, v, spacer(), false).w(t.size.control).el()
    }),
];

/// Axiom: press and drag a control (one `begin`, some `set`s), cancel the `Ui` the way the host
/// does on close, then let a frame run: the bracket is closed with exactly one `end`.
#[test]
fn cancel_mid_drag_closes_every_bound_gesture() {
    let t = Tokens::default();
    for (name, control) in CONTROLS {
        let mut v = Recorder::new(name, 0.5);
        let mut b = Bench::new((t.size.knob * 6.0, t.size.knob * 6.0));
        let mut build =
            |ui: &mut morf::Ui| col([control(ui, &t, &mut v).h(t.size.knob * 2.0)]).pad(t.space.m);
        b.frame(Default::default(), &mut build);
        let r = b.rect(name);
        let at = centre(r);
        b.press(at, &mut build);
        b.move_held(
            Vec2::new(at.x + r.w / 4.0, at.y - r.h / 4.0),
            false,
            &mut build,
        );
        b.ui.cancel();
        b.frame(Default::default(), &mut build);
        b.frame(Default::default(), &mut build);
        drop(build);
        assert_eq!(
            v.count(|c| matches!(c, Call::Begin)),
            1,
            "{name}: one gesture opened: {:?}",
            v.calls
        );
        assert!(
            v.bracketed(),
            "{name}: cancel left the gesture open: {:?}",
            v.calls
        );
    }
}

/// Regression for `L5-01 + M-2`: unmounting a bound control mid-drag (for example on a tab
/// switch or conditional view removal) must still emit a terminal `End` during frame-end orphan
/// pruning, and remounting must start cleanly without a stale open drag or duplicate `End`.
#[test]
fn unmount_mid_drag_closes_bound_gesture_and_remount_starts_clean() {
    let t = Tokens::default();
    for (name, control) in CONTROLS {
        let mut v = Recorder::new(name, 0.5);
        let mounted = std::cell::Cell::new(true);
        let mut b = Bench::new((t.size.knob * 6.0, t.size.knob * 6.0));
        let mut build = |ui: &mut morf::Ui| {
            if mounted.get() {
                col([control(ui, &t, &mut v).h(t.size.knob * 2.0)]).pad(t.space.m)
            } else {
                col([spacer()]).pad(t.space.m)
            }
        };
        b.frame(Default::default(), &mut build);
        let r = b.rect(name);
        let at = centre(r);
        let moved = Vec2::new(at.x + r.w / 4.0, at.y - r.h / 4.0);
        b.press(at, &mut build);
        b.move_held(moved, false, &mut build);

        // Unmount the control while the primary button is still held.
        mounted.set(false);
        b.frame(Default::default(), &mut build);
        drop(build);
        v.sync();
        assert_eq!(
            v.count(|c| matches!(c, Call::Begin)),
            1,
            "{name}: expected 1 Begin before unmount: {:?}",
            v.all_calls()
        );
        assert_eq!(
            v.count(|c| matches!(c, Call::End)),
            1,
            "{name}: unmount mid-drag must emit exactly 1 End: {:?}",
            v.all_calls()
        );
        assert!(
            v.bracketed(),
            "{name}: unmount mid-drag left an unbalanced gesture: {:?}",
            v.all_calls()
        );

        // Remount cleanly: no extra End, and a second drag produces a second balanced bracket.
        mounted.set(true);
        let mut build2 =
            |ui: &mut morf::Ui| col([control(ui, &t, &mut v).h(t.size.knob * 2.0)]).pad(t.space.m);
        b.release(moved, &mut build2);
        b.press(at, &mut build2);
        b.move_held(moved, false, &mut build2);
        b.release(moved, &mut build2);
        drop(build2);
        v.sync();
        assert_eq!(
            v.count(|c| matches!(c, Call::Begin)),
            2,
            "{name}: expected 2 Begins after remount drag: {:?}",
            v.all_calls()
        );
        assert_eq!(
            v.count(|c| matches!(c, Call::End)),
            2,
            "{name}: expected 2 Ends after remount drag: {:?}",
            v.all_calls()
        );
        assert!(
            v.bracketed(),
            "{name}: remount drag must stay cleanly bracketed: {:?}",
            v.all_calls()
        );
    }
}

/// Regression for `L5-01`: tearing down `Ui` while a drag is active (without a follow-up frame)
/// must still close the active host edit via `Router::drop`.
#[test]
fn teardown_drop_mid_drag_closes_bound_gesture() {
    let t = Tokens::default();
    let mut v = Recorder::new("teardown_knob", 0.5);
    {
        let mut b = Bench::new((t.size.knob * 6.0, t.size.knob * 6.0));
        let mut build = |ui: &mut morf::Ui| {
            col([knob(ui, &t, &mut v).el().h(t.size.knob * 2.0)]).pad(t.space.m)
        };
        b.frame(Default::default(), &mut build);
        let r = b.rect("teardown_knob");
        let at = centre(r);
        b.press(at, &mut build);
        b.move_held(Vec2::new(at.x, at.y - r.h / 4.0), false, &mut build);
        // Drop Bench/Ui directly mid-drag without another frame.
    }
    v.sync();
    assert_eq!(v.count(|c| matches!(c, Call::Begin)), 1);
    assert_eq!(v.count(|c| matches!(c, Call::End)), 1);
    assert!(
        v.bracketed(),
        "teardown must close gesture: {:?}",
        v.all_calls()
    );
}

#[derive(moose::prelude::Params)]
struct HostTestParams {
    #[param(name = "Gain", range = "linear(0, 1)", default = 0.5)]
    gain: moose::prelude::FloatParam,
    #[param(name = "Mix", range = "linear(0, 1)", default = 0.25)]
    mix: moose::prelude::FloatParam,
}

type HParam = HostTestParamsParamId;

#[derive(Debug, Clone, Copy, PartialEq)]
enum HostEvent {
    Begin(u32),
    Set(u32, f64),
    End(u32),
}

#[derive(Default)]
struct RecordingHost {
    events: std::sync::Mutex<Vec<HostEvent>>,
}

impl RecordingHost {
    fn snapshot(&self) -> Vec<HostEvent> {
        self.events.lock().expect("lock poisoned").clone()
    }
    fn count_begin(&self, id: u32) -> usize {
        self.snapshot()
            .iter()
            .filter(|e| matches!(e, HostEvent::Begin(p) if *p == id))
            .count()
    }
    fn count_end(&self, id: u32) -> usize {
        self.snapshot()
            .iter()
            .filter(|e| matches!(e, HostEvent::End(p) if *p == id))
            .count()
    }
}

impl moose_core::editor::EditorBridge for RecordingHost {
    fn begin_edit(&self, id: u32) {
        self.events
            .lock()
            .expect("lock poisoned")
            .push(HostEvent::Begin(id));
    }
    fn set_param(&self, id: u32, normalized: f64) {
        self.events
            .lock()
            .expect("lock poisoned")
            .push(HostEvent::Set(id, normalized));
    }
    fn end_edit(&self, id: u32) {
        self.events
            .lock()
            .expect("lock poisoned")
            .push(HostEvent::End(id));
    }
    fn request_resize(&self, _w: u32, _h: u32) -> bool {
        true
    }
    fn get_param(&self, _id: u32) -> f64 {
        0.0
    }
    fn get_param_plain(&self, _id: u32) -> f64 {
        0.0
    }
    fn format_param(&self, _id: u32) -> String {
        String::new()
    }
    fn get_meter(&self, _id: u32) -> f32 {
        0.0
    }
    fn get_state(&self) -> Vec<u8> {
        Vec::new()
    }
    fn set_state(&self, _data: Vec<u8>) {}
    fn transport(&self) -> Option<moose_core::TransportInfo> {
        None
    }
}

impl moose_core::editor::HostContext for RecordingHost {}

fn make_attached_params() -> (
    std::sync::Arc<RecordingHost>,
    std::sync::Arc<std::sync::Mutex<moose_core::History>>,
    moose_morf::Params<HParam>,
) {
    let store: std::sync::Arc<dyn moose_params::Params> =
        std::sync::Arc::new(HostTestParams::default());
    let host = std::sync::Arc::new(RecordingHost::default());
    let ctx = moose_core::PluginContext::from_host(
        std::sync::Arc::clone(&host) as std::sync::Arc<dyn moose_core::editor::HostContext>,
        std::sync::Arc::clone(&store),
    );
    let history = std::sync::Arc::new(std::sync::Mutex::new(moose_core::History::default()));
    let params = moose_morf::Params::new(store, moose_morf::TypedBridge::new(0), Some(ctx))
        .with_history(std::sync::Arc::clone(&history));
    (host, history, params)
}

fn raw_frame(
    ui: &mut morf::Ui,
    input: morf::prelude::Input,
    build: impl FnOnce(&mut morf::Ui) -> El,
) {
    ui.begin_frame(input, morf::prelude::Size::new(240.0, 240.0), 1.0 / 60.0);
    let root = build(ui);
    let _ = ui.end_frame(root);
}

fn ptr_input(
    at: Vec2,
    down: bool,
    pressed: Option<morf::prelude::Button>,
    released: Option<morf::prelude::Button>,
) -> morf::prelude::Input {
    morf::prelude::PointerInput {
        pos: Some(at),
        down: morf::prelude::Buttons {
            primary: down,
            ..Default::default()
        },
        pressed,
        released,
        ..Default::default()
    }
    .into()
}

/// Regression for Finding 1 (`L5-01 / M-2` attached-host teardown):
/// Attached hosts begin through `PluginContext::begin_edit` (bypassing `TypedBridge`). When a
/// Regression for `L5-01 / M-2` (owner-backed attached-host teardown):
/// Unmounting the LAST bound control on a hover-only frame (zero subsequent `Params::bind` calls)
/// and dropping `Ui` mid-drag must immediately fire `PluginContext::end_edit`, clear held state,
/// and record undo via `#1660`'s owner-backed closer with zero TLS reconciliation.
#[test]
fn attached_host_unmount_and_drop_closes_original_sink_and_unblocks_undo() {
    use moose_morf::Param as _;
    use morf::prelude::Button;
    use morf_kit::Bind as _;

    let t = Tokens::default();
    let (host, history, mut params) = make_attached_params();
    let gain_id: u32 = HParam::Gain.into();
    let mix_id: u32 = HParam::Mix.into();

    // 1. Mid-drag unmount of the LAST bound control on a hover-only frame (no Params::bind after!).
    let mut ui = morf::Ui::default();
    raw_frame(&mut ui, Default::default(), |ui| {
        col([knob(ui, &t, &mut params.bind(HParam::Gain)).el()]).pad(t.space.m)
    });
    let r = ui.rect(HParam::Gain.id()).expect("gain rect");
    let at = centre(r);
    let moved = Vec2::new(at.x, at.y - 30.0);
    raw_frame(
        &mut ui,
        ptr_input(at, true, Some(Button::Primary), None),
        |ui| col([knob(ui, &t, &mut params.bind(HParam::Gain)).el()]).pad(t.space.m),
    );
    raw_frame(&mut ui, ptr_input(moved, true, None, None), |ui| {
        col([knob(ui, &t, &mut params.bind(HParam::Gain)).el()]).pad(t.space.m)
    });
    assert_eq!(host.count_begin(gain_id), 1);
    assert_eq!(host.count_end(gain_id), 0);

    // Frame 2 & 3: Gain unmounts completely — ONLY a non-param hover frame runs (no Params::bind).
    raw_frame(&mut ui, ptr_input(moved, true, None, None), |ui| {
        let _ = morf_kit::hover(ui, &t, "idle_tab");
        col([morf::prelude::block(40.0, 20.0).id("idle_tab")]).pad(t.space.m)
    });
    raw_frame(
        &mut ui,
        ptr_input(moved, false, None, Some(Button::Primary)),
        |ui| {
            let _ = morf_kit::hover(ui, &t, "idle_tab");
            col([morf::prelude::block(40.0, 20.0).id("idle_tab")]).pad(t.space.m)
        },
    );
    assert_eq!(
        host.count_end(gain_id),
        1,
        "hover-only frame after last control unmounted must immediately fire ctx.end_edit: {:?}",
        host.snapshot()
    );
    assert!(
        history.lock().expect("lock poisoned").can_undo(),
        "owner-backed closer must clear held state and record undo immediately"
    );

    // 2. Subsequent Mix drag + Router::drop mid-drag immediately fires ctx.end_edit (zero TLS).
    raw_frame(&mut ui, Default::default(), |ui| {
        col([knob(ui, &t, &mut params.bind(HParam::Mix)).el()]).pad(t.space.m)
    });
    let mix_r = ui.rect(HParam::Mix.id()).expect("mix rect");
    let mix_at = centre(mix_r);
    let mix_moved = Vec2::new(mix_at.x, mix_at.y - 30.0);
    raw_frame(
        &mut ui,
        ptr_input(mix_at, true, Some(Button::Primary), None),
        |ui| col([knob(ui, &t, &mut params.bind(HParam::Mix)).el()]).pad(t.space.m),
    );
    raw_frame(&mut ui, ptr_input(mix_moved, true, None, None), |ui| {
        col([knob(ui, &t, &mut params.bind(HParam::Mix)).el()]).pad(t.space.m)
    });
    assert_eq!(host.count_begin(mix_id), 1);
    assert_eq!(host.count_end(mix_id), 0);

    // Drop Ui mid-drag: Router::drop closes Mix immediately without any reconcile call!
    drop(ui);
    assert_eq!(
        host.count_end(mix_id),
        1,
        "Router::drop must immediately fire ctx.end_edit with zero TLS: {:?}",
        host.snapshot()
    );
}

/// Regression for Finding 2 (Production frame lifecycle reconciliation):
/// Even when the LAST behavior-driven control unmounts and no `Bench::frame` calls `prune_orphans`,
/// a normal kit call (`morf_kit::hover`) on a raw `Ui` reconciles the disappeared gesture.
#[test]
fn production_frame_lifecycle_prunes_last_control_without_bench() {
    use morf::prelude::Button;

    let t = Tokens::default();
    let mut v = Recorder::new("solo_knob", 0.5);
    let mut ui = morf::Ui::default();

    raw_frame(&mut ui, Default::default(), |ui| {
        col([knob(ui, &t, &mut v).el()]).pad(t.space.m)
    });
    let r = ui.rect("solo_knob").expect("solo_knob rect");
    let at = centre(r);
    raw_frame(
        &mut ui,
        ptr_input(at, true, Some(Button::Primary), None),
        |ui| col([knob(ui, &t, &mut v).el()]).pad(t.space.m),
    );
    raw_frame(
        &mut ui,
        ptr_input(Vec2::new(at.x, at.y - 24.0), true, None, None),
        |ui| col([knob(ui, &t, &mut v).el()]).pad(t.space.m),
    );
    assert_eq!(v.count(|c| matches!(c, Call::Begin)), 1);
    assert_eq!(v.count(|c| matches!(c, Call::End)), 0);

    // Unmount the last knob; only a non-behavior kit call (`hover`) runs on subsequent raw frames.
    raw_frame(&mut ui, Default::default(), |ui| {
        let _ = morf_kit::hover(ui, &t, "idle_btn");
        col([morf::prelude::block(40.0, 20.0).id("idle_btn")]).pad(t.space.m)
    });
    raw_frame(&mut ui, Default::default(), |ui| {
        let _ = morf_kit::hover(ui, &t, "idle_btn");
        col([morf::prelude::block(40.0, 20.0).id("idle_btn")]).pad(t.space.m)
    });

    v.sync();
    assert_eq!(
        v.count(|c| matches!(c, Call::End)),
        1,
        "production hover frame must prune disappeared last control: {:?}",
        v.all_calls()
    );
    assert!(v.bracketed());
}

/// Regression for Finding 3a (`store_id` isolation & strict `Some(new) != Some(old)` eviction):
/// Two distinct `Params<HParam>` stores of the same type have distinct monotonic `store_id`s,
/// never interfere on teardown, and evict on same-ID replacement only when `Some(new) != Some(old)`.
#[test]
fn second_store_of_same_type_never_collides_and_evicts_only_on_differing_key() {
    use moose_morf::Param as _;
    use morf::prelude::Button;
    use morf_kit::Bind as _;

    let t = Tokens::default();
    let (host_a, _hist_a, mut params_a) = make_attached_params();
    let (host_b, _hist_b, mut params_b) = make_attached_params();
    let gain_id: u32 = HParam::Gain.into();
    assert_ne!(
        params_a.store_id(),
        params_b.store_id(),
        "distinct Params stores of the same type must receive strictly distinct monotonic store_ids"
    );

    // 1. Start drags on both stores simultaneously; dropping store A's Ui closes ONLY store A
    // immediately and leaves store B's active drag completely untouched.
    let mut ui_a = morf::Ui::default();
    raw_frame(&mut ui_a, Default::default(), |ui| {
        col([knob(ui, &t, &mut params_a.bind(HParam::Gain)).el()]).pad(t.space.m)
    });
    let at_a = centre(ui_a.rect(HParam::Gain.id()).expect("a rect"));
    raw_frame(
        &mut ui_a,
        ptr_input(at_a, true, Some(Button::Primary), None),
        |ui| col([knob(ui, &t, &mut params_a.bind(HParam::Gain)).el()]).pad(t.space.m),
    );
    assert_eq!(host_a.count_begin(gain_id), 1);

    let mut ui_b = morf::Ui::default();
    raw_frame(&mut ui_b, Default::default(), |ui| {
        col([knob(ui, &t, &mut params_b.bind(HParam::Gain)).el()]).pad(t.space.m)
    });
    let at_b = centre(ui_b.rect(HParam::Gain.id()).expect("b rect"));
    raw_frame(
        &mut ui_b,
        ptr_input(at_b, true, Some(Button::Primary), None),
        |ui| col([knob(ui, &t, &mut params_b.bind(HParam::Gain)).el()]).pad(t.space.m),
    );
    assert_eq!(host_b.count_begin(gain_id), 1);

    // Drop ui_a -> host_a closes immediately; host_b stays open.
    drop(ui_a);
    assert_eq!(
        host_a.count_end(gain_id),
        1,
        "dropping ui_a must immediately close store A's Gain"
    );
    assert_eq!(
        host_b.count_end(gain_id),
        0,
        "dropping ui_a must never affect store B's active Gain drag"
    );

    // 2. Replace store B's Gain with store A's Gain on the SAME element ID mid-drag:
    // store_id differs (`Some(new_key) != Some(old_key)`), so store B closes immediately and
    // store A does NOT inherit the in-flight drag.
    let moved_b = Vec2::new(at_b.x, at_b.y - 30.0);
    raw_frame(&mut ui_b, ptr_input(moved_b, true, None, None), |ui| {
        col([knob(ui, &t, &mut params_a.bind(HParam::Gain)).el()]).pad(t.space.m)
    });
    raw_frame(
        &mut ui_b,
        ptr_input(moved_b, false, None, Some(Button::Primary)),
        |ui| col([knob(ui, &t, &mut params_a.bind(HParam::Gain)).el()]).pad(t.space.m),
    );
    assert_eq!(
        host_b.count_end(gain_id),
        1,
        "swapping to store A on the same hit ID must evict and close store B's Gain immediately"
    );
    assert_eq!(
        host_a.count_begin(gain_id),
        1,
        "store A must not inherit store B's in-flight drag"
    );
}

/// Regression for Finding 3b (Replacement binding reusing the same element ID):
/// Replacing one binding with another on the exact same hit ID mid-drag must immediately close
/// the previous binding and never leak the active drag onto the replacement binding.
#[test]
fn replacement_binding_reusing_element_id_closes_previous_edit() {
    let t = Tokens::default();
    let mut rec_a = Recorder::new("shared_slot", 0.5);
    let mut rec_b = Recorder::new("shared_slot", 0.25);
    let mut b = Bench::new((t.size.knob * 6.0, t.size.knob * 6.0));

    let mut build_a = |ui: &mut morf::Ui| col([knob(ui, &t, &mut rec_a).el()]).pad(t.space.m);
    b.frame(Default::default(), &mut build_a);
    let r = b.rect("shared_slot");
    let at = centre(r);
    let moved = Vec2::new(at.x, at.y - 25.0);
    b.press(at, &mut build_a);
    b.move_held(moved, false, &mut build_a);
    drop(build_a);
    assert_eq!(rec_a.count(|c| matches!(c, Call::Begin)), 1);
    assert_eq!(rec_a.count(|c| matches!(c, Call::End)), 0);

    // Replace rec_a with rec_b on the exact same element ID while dragging and releasing.
    let mut build_b = |ui: &mut morf::Ui| col([knob(ui, &t, &mut rec_b).el()]).pad(t.space.m);
    b.move_held(Vec2::new(at.x, at.y - 45.0), false, &mut build_b);
    b.release(Vec2::new(at.x, at.y - 45.0), &mut build_b);
    drop(build_b);

    rec_a.sync();
    rec_b.sync();
    assert_eq!(
        rec_a.count(|c| matches!(c, Call::End)),
        1,
        "replaced binding A must close immediately: {:?}",
        rec_a.all_calls()
    );
    assert!(rec_a.bracketed());
    assert!(
        rec_b.all_calls().is_empty(),
        "replacement binding B must not inherit A's in-flight drag: {:?}",
        rec_b.all_calls()
    );
}

/// Regression for Finding 4 (Downstream `Value` adapters via `with_param_begin_observer`):
/// A wrapper like a plugin's `SharedParam` that only forwards standard `Value` methods into
/// `Params::bind` (with `binding_key() == None` and `orphan_closer() == None`) must:
/// 1. Continue a multi-frame drag cleanly (never falsely evicted because `current_key` is `None`),
/// 2. Immediately emit `ctx.end_edit` and record undo on hover-only unmount, and
/// 3. Immediately emit `ctx.end_edit` on `Router::drop` with zero TLS leakage.
#[test]
fn downstream_value_adapter_without_orphan_hooks_closes_on_unmount_and_drop() {
    use std::cell::RefCell;

    use morf::prelude::Button;
    use morf_kit::{Bind as _, Value};

    struct SharedParam<'a, 'b>(&'b RefCell<&'a mut moose_morf::Params<HParam>>, HParam);

    impl Value for SharedParam<'_, '_> {
        fn id(&self) -> String {
            self.0.borrow_mut().bind(self.1).id()
        }
        fn name(&self) -> String {
            self.0.borrow_mut().bind(self.1).name()
        }
        fn hit_id(&self) -> morf::Id {
            self.0.borrow_mut().bind(self.1).hit_id()
        }
        fn norm(&self) -> f64 {
            self.0.borrow_mut().bind(self.1).norm()
        }
        fn default_norm(&self) -> f64 {
            self.0.borrow_mut().bind(self.1).default_norm()
        }
        fn steps(&self) -> usize {
            self.0.borrow_mut().bind(self.1).steps()
        }
        fn text(&self) -> String {
            self.0.borrow_mut().bind(self.1).text()
        }
        fn begin(&mut self) {
            self.0.borrow_mut().bind(self.1).begin();
        }
        fn set(&mut self, norm: f64) {
            self.0.borrow_mut().bind(self.1).set(norm);
        }
        fn end(&mut self) {
            self.0.borrow_mut().bind(self.1).end();
        }
    }

    let t = Tokens::default();
    let (host, history, mut params) = make_attached_params();
    let gain_id: u32 = HParam::Gain.into();
    let mix_id: u32 = HParam::Mix.into();
    let shared = RefCell::new(&mut params);
    let mut ui = morf::Ui::default();

    // 1. Multi-frame drag + hover-only unmount of the LAST control through SharedParam.
    raw_frame(&mut ui, Default::default(), |ui| {
        col([knob(ui, &t, &mut SharedParam(&shared, HParam::Gain)).el()]).pad(t.space.m)
    });
    let at = centre(
        ui.rect(moose_morf::Param::id(HParam::Gain))
            .expect("gain rect"),
    );
    let moved = Vec2::new(at.x, at.y - 30.0);
    raw_frame(
        &mut ui,
        ptr_input(at, true, Some(Button::Primary), None),
        |ui| col([knob(ui, &t, &mut SharedParam(&shared, HParam::Gain)).el()]).pad(t.space.m),
    );
    // Frame 2 continues drag: SharedParam::binding_key() is None, must NOT falsely evict!
    raw_frame(&mut ui, ptr_input(moved, true, None, None), |ui| {
        col([knob(ui, &t, &mut SharedParam(&shared, HParam::Gain)).el()]).pad(t.space.m)
    });
    assert_eq!(host.count_begin(gain_id), 1);
    assert_eq!(
        host.count_end(gain_id),
        0,
        "keyless adapter continuing its own drag must not be falsely evicted"
    );

    // Unmount Gain completely -> hover-only frame immediately closes Gain via owner-backed closer.
    raw_frame(&mut ui, ptr_input(moved, true, None, None), |ui| {
        let _ = morf_kit::hover(ui, &t, "idle");
        col([morf::prelude::block(40.0, 20.0).id("idle")]).pad(t.space.m)
    });
    raw_frame(
        &mut ui,
        ptr_input(moved, false, None, Some(Button::Primary)),
        |ui| {
            let _ = morf_kit::hover(ui, &t, "idle");
            col([morf::prelude::block(40.0, 20.0).id("idle")]).pad(t.space.m)
        },
    );
    assert_eq!(
        host.count_end(gain_id),
        1,
        "SharedParam unmount on hover-only frame must emit host end_edit for Gain: {:?}",
        host.snapshot()
    );
    assert!(history.lock().expect("lock poisoned").can_undo());

    // 2. Drop Ui mid-drag through SharedParam -> immediate close via Router::drop.
    raw_frame(&mut ui, Default::default(), |ui| {
        col([knob(ui, &t, &mut SharedParam(&shared, HParam::Mix)).el()]).pad(t.space.m)
    });
    let mix_at = centre(
        ui.rect(moose_morf::Param::id(HParam::Mix))
            .expect("mix rect"),
    );
    raw_frame(
        &mut ui,
        ptr_input(mix_at, true, Some(Button::Primary), None),
        |ui| col([knob(ui, &t, &mut SharedParam(&shared, HParam::Mix)).el()]).pad(t.space.m),
    );
    assert_eq!(host.count_begin(mix_id), 1);
    assert_eq!(host.count_end(mix_id), 0);
    drop(ui);
    assert_eq!(
        host.count_end(mix_id),
        1,
        "SharedParam Ui drop must immediately emit host end_edit for Mix: {:?}",
        host.snapshot()
    );
}

/// Regression for `L5-01.3`: a custom `Value` adapter that supplies its own stable [`BindingKey`]
/// AND delegates `begin()` to `Params::begin` must keep its own `binding_key` registered (while
/// still capturing the observed closer), so subsequent frames continue the drag uninterrupted
/// without false eviction and replacement emits exactly one `End`.
#[test]
fn keyed_custom_adapter_delegating_to_params_continues_drag_and_closes_once_on_replacement() {
    use std::any::TypeId;
    use std::cell::RefCell;

    use morf::prelude::Button;
    use morf_kit::{Bind as _, BindingKey, Value};

    struct KeyedAdapter<'a, 'b> {
        params: &'b RefCell<&'a mut moose_morf::Params<HParam>>,
        param: HParam,
        slot_id: u64,
        hit_id: &'static str,
    }

    impl Value for KeyedAdapter<'_, '_> {
        fn id(&self) -> String {
            self.hit_id.to_owned()
        }
        fn name(&self) -> String {
            self.params.borrow_mut().bind(self.param).name()
        }
        fn hit_id(&self) -> morf::Id {
            morf::Id::of(self.hit_id)
        }
        fn norm(&self) -> f64 {
            self.params.borrow_mut().bind(self.param).norm()
        }
        fn default_norm(&self) -> f64 {
            self.params.borrow_mut().bind(self.param).default_norm()
        }
        fn steps(&self) -> usize {
            self.params.borrow_mut().bind(self.param).steps()
        }
        fn text(&self) -> String {
            self.params.borrow_mut().bind(self.param).text()
        }
        fn begin(&mut self) {
            self.params.borrow_mut().bind(self.param).begin();
        }
        fn set(&mut self, norm: f64) {
            self.params.borrow_mut().bind(self.param).set(norm);
        }
        fn end(&mut self) {
            self.params.borrow_mut().bind(self.param).end();
        }
        fn binding_key(&self) -> Option<BindingKey> {
            // Custom discriminator (distinct from `BindingKey::moose`), exercising `binding_key.or(observed_key)`.
            Some(BindingKey {
                kind: TypeId::of::<KeyedAdapter<'static, 'static>>(),
                store: self.params.borrow().store_id(),
                item: self.slot_id,
            })
        }
    }

    let t = Tokens::default();
    let (host, _history, mut params) = make_attached_params();
    let gain_id: u32 = HParam::Gain.into();
    let shared = RefCell::new(&mut params);
    let mut ui = morf::Ui::default();

    let make = |param: HParam, slot_id: u64| KeyedAdapter {
        params: &shared,
        param,
        slot_id,
        hit_id: "keyed_slot",
    };

    raw_frame(&mut ui, Default::default(), |ui| {
        col([knob(ui, &t, &mut make(HParam::Gain, 1)).el()]).pad(t.space.m)
    });
    let at = centre(ui.rect("keyed_slot").expect("keyed_slot rect"));
    let mid = Vec2::new(at.x, at.y - 25.0);
    let far = Vec2::new(at.x, at.y - 50.0);

    // Frame 1: begin drag on Gain (slot 1).
    raw_frame(
        &mut ui,
        ptr_input(at, true, Some(Button::Primary), None),
        |ui| col([knob(ui, &t, &mut make(HParam::Gain, 1)).el()]).pad(t.space.m),
    );

    // Frame 2 & 3: continuing drag with the same custom BindingKey must NOT falsely evict.
    raw_frame(&mut ui, ptr_input(mid, true, None, None), |ui| {
        col([knob(ui, &t, &mut make(HParam::Gain, 1)).el()]).pad(t.space.m)
    });
    raw_frame(&mut ui, ptr_input(far, true, None, None), |ui| {
        col([knob(ui, &t, &mut make(HParam::Gain, 1)).el()]).pad(t.space.m)
    });

    let sets: Vec<f64> = host
        .snapshot()
        .into_iter()
        .filter_map(|e| match e {
            HostEvent::Set(p, v) if p == gain_id => Some(v),
            _ => None,
        })
        .collect();
    assert_eq!(host.count_begin(gain_id), 1);
    assert_eq!(
        host.count_end(gain_id),
        0,
        "unchanged keyed custom adapter must continue drag without false eviction: {:?}",
        host.snapshot()
    );
    assert!(
        sets.len() >= 2 && sets[0] > 0.5 && sets[sets.len() - 1] > sets[0] + 0.02,
        "drag must keep advancing host Set events across frames without eviction: sets={sets:?}"
    );

    // Frame 4: replace the same element ID with a different slot BindingKey (Mix, slot 2) ->
    // immediately emits exactly one End on Gain via the observed closer.
    raw_frame(&mut ui, ptr_input(far, true, None, None), |ui| {
        col([knob(ui, &t, &mut make(HParam::Mix, 2)).el()]).pad(t.space.m)
    });
    raw_frame(
        &mut ui,
        ptr_input(far, false, None, Some(Button::Primary)),
        |ui| col([knob(ui, &t, &mut make(HParam::Mix, 2)).el()]).pad(t.space.m),
    );
    drop(ui);

    assert_eq!(
        host.count_begin(gain_id),
        1,
        "Gain must have exactly one Begin: {:?}",
        host.snapshot()
    );
    assert_eq!(
        host.count_end(gain_id),
        1,
        "replacement of keyed custom adapter must emit exactly one End on Gain: {:?}",
        host.snapshot()
    );
}

/// Regression for Finding 5 (`L5-04` focus loss / `Blur` during drag):
/// Starting a drag on a previously unfocused knob works normally, and losing focus mid-drag
/// reverts the value and closes the gesture cleanly.
#[test]
fn focus_loss_mid_drag_cancels_and_restores_without_breaking_initial_drag() {
    let t = Tokens::default();
    let mut v = Recorder::new("blur_knob", 0.5);
    let mut b = Bench::new((t.size.knob * 6.0, t.size.knob * 6.0));
    let mut build = |ui: &mut morf::Ui| {
        col([
            knob(ui, &t, &mut v).el(),
            morf::prelude::block(40.0, 20.0)
                .control(morf::prelude::A11y::new("other", "button"))
                .id("other"),
        ])
        .pad(t.space.m)
    };

    // Start with focus on "other" so pressing "blur_knob" exercises normal pointer-down focus transfer.
    b.frame(Default::default(), &mut build);
    b.ui.focus("other");
    b.frame(Default::default(), &mut build);

    let r = b.rect("blur_knob");
    let at = centre(r);
    let moved = Vec2::new(at.x, at.y - 40.0);
    b.press(at, &mut build);
    b.move_held(moved, false, &mut build);
    drop(build);
    assert!(
        (v.norm - 0.5).abs() > 0.05,
        "drag must move normally after initial focus transfer, got {}",
        v.norm
    );
    assert_eq!(v.count(|c| matches!(c, Call::Begin)), 1);
    assert_eq!(v.count(|c| matches!(c, Call::End)), 0);

    // Focus moves away mid-drag while pointer remains held -> Blur cancels & restores 0.5.
    let mut build2 = |ui: &mut morf::Ui| {
        col([
            knob(ui, &t, &mut v).el(),
            morf::prelude::block(40.0, 20.0)
                .control(morf::prelude::A11y::new("other", "button"))
                .id("other"),
        ])
        .pad(t.space.m)
    };
    b.ui.focus("other");
    b.move_held(moved, false, &mut build2);
    b.release(moved, &mut build2);
    drop(build2);

    v.sync();
    assert!(
        (v.norm - 0.5).abs() < 1e-6,
        "Blur mid-drag must restore pre-drag value 0.5, got {}",
        v.norm
    );
    assert_eq!(v.count(|c| matches!(c, Call::End)), 1);
    assert!(v.bracketed());
}

/// Regression for Finding 8 (Degenerate 4 px Studio slider rail & NaN value):
/// A Studio slider compressed to a 4 px rail (where default thumb radius 3 px would reverse
/// `clamp(start + tr, end - tr)`) or fed NaN must paint without panicking.
#[test]
fn studio_slider_4px_rail_and_nan_do_not_panic() {
    let t = Tokens::studio();
    for (norm, size) in [
        (0.5, (4.0, 4.0)),
        (0.0, (4.0, 20.0)),
        (1.0, (20.0, 4.0)),
        (f64::NAN, (4.0, 4.0)),
    ] {
        let mut v = Recorder::new("tiny_slider", norm);
        let mut b = Bench::new((40.0, 40.0));
        let mut build = |ui: &mut morf::Ui| col([slider(ui, &t, &mut v).el().w(size.0).h(size.1)]);
        b.frame(Default::default(), &mut build);
        let _ = b.render(1.0);
    }
}

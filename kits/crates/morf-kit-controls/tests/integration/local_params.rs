//! A kit control bound to plugin state (moose `LocalParams`) through `moose_morf::Params::local`:
//! the store moves, each finished gesture commits once, and the host sees no edit.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use moose::prelude::*;
use moose_core::local_params::LocalParams;
use moose_morf::{ParamEdit, Params as Bound, TypedBridge};
use morf::prelude::{Align, El, col};
use morf_kit::testing::{Bench, centre};
use morf_kit::{Bind, Tokens};
use morf_kit_controls::{slider, toggle};

#[derive(Params)]
struct Settings {
    #[param(name = "Zoom", range = "linear(0, 10)", default = 2.0)]
    zoom: FloatParam,
    #[param(name = "Snap", default = false)]
    snap: BoolParam,
}

type S = SettingsParamId;

fn norm(store: &dyn moose_params::Params, p: S) -> f64 {
    store.get_normalized(p.into()).expect("param exists")
}

/// One slider drag (press, move right a quarter of its width, release) and one toggle click.
fn drive(t: &Tokens, p: &mut Bound<S>) {
    let mut b = Bench::new((t.size.knob * 8.0, t.size.knob * 4.0));
    let mut build = |ui: &mut morf::Ui| -> El {
        col([
            slider(ui, t, &mut p.bind(S::Zoom)).el(),
            toggle(ui, t, &mut p.bind(S::Snap)).el(),
        ])
        .align(Align::Stretch)
        .pad(t.space.m)
    };
    b.frame(Default::default(), &mut build);
    let (rail, sw) = (b.rect(&S::Zoom.id()), b.rect(&S::Snap.id()));
    let at = centre(rail);
    b.press(at, &mut build);
    b.move_held(
        morf::prelude::Vec2::new(at.x + rail.w / 4.0, at.y),
        false,
        &mut build,
    );
    b.release(
        morf::prelude::Vec2::new(at.x + rail.w / 4.0, at.y),
        &mut build,
    );
    b.click(centre(sw), &mut build);
}

use moose_morf::Param as _;

/// Axiom: bound to a local store, a drag moves the store's value the way the hand moved and a
/// click flips the switch; each finished gesture commits exactly once (a cancel takes a gesture
/// left open back); the bridge carries no host edit. Control: the same gestures on host params put whole brackets on the bridge.
#[test]
fn kit_controls_drive_local_params_without_host_edits() {
    let t = Tokens::default();
    let store = LocalParams::<Settings>::default();
    let (before, rev) = (norm(&**store.params(), S::Zoom), store.revision());
    let commits = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&commits);
    let mut local = Bound::local(&store, move || {
        counter.fetch_add(1, Ordering::SeqCst);
    });
    assert!(local.is_local());
    drive(&t, &mut local);

    let after = norm(&**store.params(), S::Zoom);
    assert!(
        after > before,
        "the drag moved zoom right: {before} -> {after}"
    );
    assert!(
        norm(&**store.params(), S::Snap) >= 0.5,
        "the click switched snap on"
    );
    assert!(
        store.revision() > rev,
        "writes went through the store handle"
    );
    assert_eq!(
        commits.load(Ordering::SeqCst),
        2,
        "one commit per finished gesture (drag, click)"
    );
    let mut edits = Vec::new();
    local.bridge().drain_edits(&mut edits);
    assert!(edits.is_empty(), "no host edit: {edits:?}");
    local.cancel();
    assert_eq!(
        commits.load(Ordering::SeqCst),
        2,
        "cancel with no gesture open commits nothing"
    );
    local.begin(S::Zoom);
    local.update(S::Zoom, 1.0);
    local.cancel();
    assert_eq!(commits.load(Ordering::SeqCst), 2, "cancel commits nothing");
    assert!(
        (norm(&**store.params(), S::Zoom) - after).abs() < 1e-9,
        "the open gesture's write goes back"
    );

    // Control: host params turn the same gestures into begin/set/end brackets.
    let host_store: Arc<dyn moose_params::Params> = Settings::new_arc();
    let mut host = Bound::new(Arc::clone(&host_store), TypedBridge::new(0), None);
    drive(&t, &mut host);
    host.bridge().drain_edits(&mut edits);
    let count = |want: fn(&ParamEdit<S>) -> bool| edits.iter().filter(|e| want(e)).count();
    let (begins, ends) = (
        count(|e| matches!(e, ParamEdit::Begin(_))),
        count(|e| matches!(e, ParamEdit::End(_))),
    );
    assert_eq!(
        (begins, ends),
        (2, 2),
        "host mode brackets each gesture: {edits:?}"
    );
    assert!(count(|e| matches!(e, ParamEdit::Set(..))) >= 2);
}

/// Axiom: a view cancel mid-drag (`Ui::cancel`, then `View::cancel` closing the params) puts the
/// start value back and commits nothing, nor does the next frame, where the control finds its
/// grip orphaned and ends it.
#[test]
fn view_cancel_mid_drag_takes_a_local_gesture_back() {
    let t = Tokens::default();
    let store = LocalParams::<Settings>::default();
    let commits = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&commits);
    let p = std::cell::RefCell::new(Bound::local(&store, move || {
        counter.fetch_add(1, Ordering::SeqCst);
    }));
    let mut b = Bench::new((t.size.knob * 8.0, t.size.knob * 4.0));
    let mut build = |ui: &mut morf::Ui| -> El {
        col([slider(ui, &t, &mut p.borrow_mut().bind(S::Zoom)).el()])
            .align(Align::Stretch)
            .pad(t.space.m)
    };
    b.frame(Default::default(), &mut build);
    let before = norm(&**store.params(), S::Zoom);
    let rail = b.rect(&S::Zoom.id());
    let at = centre(rail);
    b.press(at, &mut build);
    let to = morf::prelude::Vec2::new(at.x + rail.w / 4.0, at.y);
    b.move_held(to, false, &mut build);
    b.ui.cancel();
    p.borrow_mut().cancel();
    assert_eq!(
        commits.load(Ordering::SeqCst),
        0,
        "the cancel commits nothing"
    );
    assert!((norm(&**store.params(), S::Zoom) - before).abs() < 1e-9);
    b.frame(Default::default(), &mut build);
    b.frame(Default::default(), &mut build);
    let _ = build;
    assert_eq!(
        commits.load(Ordering::SeqCst),
        0,
        "the orphaned grip's end after a cancel commits nothing"
    );
}

/// Axiom: a host gesture reaches the host whenever it moves the param off the host's current
/// value. The host moves zoom (automation) after a gesture left it at `x`; a drag back to `x`
/// must still put `x` on the bridge, though the bridge last sent that same value.
#[test]
fn a_gesture_back_to_the_last_sent_value_after_automation_reaches_the_host() {
    let store: Arc<dyn moose_params::Params> = Settings::new_arc();
    let mut host = Bound::new(Arc::clone(&store), TypedBridge::new(0), None);
    let (sent, moved) = (0.75, 0.25);
    let mut edits = Vec::new();
    let sets = |edits: &[ParamEdit<S>]| {
        edits
            .iter()
            .filter_map(|e| match e {
                ParamEdit::Set(p, v) => Some((*p, f64::from(*v))),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    host.set(S::Zoom, sent);
    host.bridge().drain_edits(&mut edits);
    assert_eq!(sets(&edits), [(S::Zoom, sent)], "the first gesture is sent");
    // The host applies the edit, then automation moves the param elsewhere.
    store.set_normalized(S::Zoom.into(), moved);
    assert!((norm(&*store, S::Zoom) - moved).abs() < 1e-6);
    edits.clear();
    host.set(S::Zoom, sent);
    host.bridge().drain_edits(&mut edits);
    assert_eq!(
        sets(&edits),
        [(S::Zoom, sent)],
        "the gesture back to {sent} from the host's {moved} reaches the host: {edits:?}"
    );
}

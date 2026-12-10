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

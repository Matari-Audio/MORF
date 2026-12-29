//! A control reads its value's name and text only when it shows them (captions, a label, a readout) or an
//! accessibility client is attached (`Ui::accessibility`), and is described for one only then. Oracle: the value's own `name()` and `text()`, and a
//! wrapper that counts the calls.

use std::borrow::Cow;
use std::cell::Cell;

use morf::Id;
use morf::prelude::{El, Ui, block};
use morf_kit::testing::Recorder;
use morf_kit_controls::{KnobStyle, Tokens, Value, drag_value, fader, knob, slider, vslider};

/// A recorder that counts how often its name and text are read.
struct Counted {
    v: Recorder,
    names: Cell<usize>,
    texts: Cell<usize>,
}
impl Counted {
    fn new(id: &str) -> Self {
        Self {
            v: Recorder::new(id, 0.4),
            names: Cell::new(0),
            texts: Cell::new(0),
        }
    }
    fn reads(&self) -> (usize, usize) {
        (self.names.get(), self.texts.get())
    }
}
impl Value for Counted {
    fn id(&self) -> String {
        self.v.id()
    }
    fn name(&self) -> String {
        self.names.set(self.names.get() + 1);
        self.v.name()
    }
    fn hit_id(&self) -> Id {
        self.v.hit_id()
    }
    fn label(&self) -> Cow<'static, str> {
        self.names.set(self.names.get() + 1);
        self.v.label()
    }
    fn norm(&self) -> f64 {
        self.v.norm()
    }
    fn default_norm(&self) -> f64 {
        self.v.default_norm()
    }
    fn steps(&self) -> usize {
        self.v.steps()
    }
    fn text(&self) -> String {
        self.texts.set(self.texts.get() + 1);
        self.v.text()
    }
    fn begin(&mut self) {
        self.v.begin();
    }
    fn set(&mut self, norm: f64) {
        self.v.set(norm);
    }
    fn end(&mut self) {
        self.v.end();
    }
}

type Control = fn(&mut Ui, &Tokens, &mut Counted) -> El;

/// Each control, and whether it reads the name and the text without an accessibility client (a drag value keeps
/// its name, a borrowed one for a param, for `.labelled()`).
fn controls() -> Vec<(&'static str, Control, bool, bool)> {
    vec![
        ("knob, captions", |ui, t, v| knob(ui, t, v).el(), true, true),
        (
            "knob, bare",
            |ui, t, v| {
                knob(ui, t, v)
                    .style(KnobStyle {
                        captions: false,
                        ..KnobStyle::graphite()
                    })
                    .el()
            },
            false,
            false,
        ),
        ("slider", |ui, t, v| slider(ui, t, v).el(), false, false),
        ("vslider", |ui, t, v| vslider(ui, t, v).el(), false, false),
        (
            "fader",
            |ui, t, v| fader(ui, t, v, block(10.0, 10.0), false).el(),
            false,
            false,
        ),
        (
            "drag value",
            |ui, t, v| drag_value(ui, t, v).el(),
            true,
            true,
        ),
        (
            "drag value, labelled",
            |ui, t, v| drag_value(ui, t, v).labelled().el(),
            true,
            true,
        ),
    ]
}

#[test]
fn controls_read_name_and_text_only_to_show_them_or_for_accessibility() {
    let t = Tokens::default();
    for (what, control, shows_name, shows_text) in controls() {
        for on in [false, true] {
            let mut ui = Ui::default();
            ui.set_accessibility(on);
            let mut v = Counted::new("v");
            let el = control(&mut ui, &t, &mut v);
            let (names, texts) = v.reads();
            assert_eq!(
                names > 0,
                on || shows_name,
                "{what}, accessibility {on}: name read {names} times"
            );
            assert_eq!(
                texts > 0,
                on || shows_text,
                "{what}, accessibility {on}: text read {texts} times"
            );
            let want = on.then(|| (v.v.label().into_owned(), Some(v.v.text())));
            assert_eq!(
                el.a11y.map(|a| (a.name, a.value)),
                want,
                "{what}, accessibility {on}"
            );
        }
    }
}

//! A moose plugin param as a kit [`Value`]: name, steps, default and text come from the param,
//! and every gesture reaches the host through the param's `TypedBridge`, or a host-invisible
//! store for `Params::local`.

use moose_morf::{Param, Params};

use crate::value::{Value, Values};

/// One param of a plugin's [`Params`], borrowed for one control call.
#[derive(Debug)]
pub struct Bound<'a, P: Param> {
    params: &'a mut Params<P>,
    p: P,
}

/// Binds a param to a control: `knob(ui, t, &mut v.p.bind(P::Gain))`.
pub trait Bind<P: Param> {
    fn bind(&mut self, p: P) -> Bound<'_, P>;
}

impl<P: Param> Bind<P> for Params<P> {
    fn bind(&mut self, p: P) -> Bound<'_, P> {
        Bound { params: self, p }
    }
}

impl<P: Param + Copy> Values<P> for Params<P> {
    fn value(&mut self, p: P) -> impl Value {
        self.bind(p)
    }
}

impl<P: Param + Copy> Value for Bound<'_, P> {
    fn id(&self) -> String {
        self.p.id()
    }
    fn name(&self) -> String {
        self.params.name(self.p).to_owned()
    }
    fn hit_id(&self) -> morf::Id {
        self.params.id(self.p)
    }
    fn label(&self) -> std::borrow::Cow<'static, str> {
        self.params.name(self.p).into()
    }
    fn norm(&self) -> f64 {
        self.params.norm(self.p)
    }
    fn default_norm(&self) -> f64 {
        self.params.default_norm(self.p)
    }
    fn steps(&self) -> usize {
        self.params.step_count(self.p)
    }
    fn text(&self) -> String {
        self.params.text(self.p)
    }
    fn parse(&self, text: &str) -> Option<f64> {
        self.params.parse(self.p, text)
    }
    fn begin(&mut self) {
        self.params.begin(self.p);
    }
    fn set(&mut self, norm: f64) {
        self.params.update(self.p, norm);
    }
    fn end(&mut self) {
        self.params.end(self.p);
    }
}

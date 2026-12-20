#![forbid(unsafe_code)]
//! `morf-kit-controls`: parameter controls that read [`morf_kit::Tokens`] and drive a
//! [`morf_kit::Value`] — knobs, sliders, faders, drag values, buttons, toggles and segmented
//! choices. Every component automatically adapts to the active studio [`morf_kit::Family`].

mod button;
mod knob;
mod signal_glyph;
mod slider;

pub use button::{
    Button, Segmented, Toggle, ToggleStyle, Variant, button, icon_button, segmented, stepped,
    toggle,
};
pub use knob::{
    DialGlyph, Knob, KnobBody, KnobFace, KnobStyle, MAX_TICKS, Pointer, dial_capsule, knob,
    knob_face,
};
pub use morf_kit::{Dial, DialStyle, dial};
pub use morf_kit::{ModReach, ModSpan, Polarity, Tokens, Tone, Value};
pub use signal_glyph::{SignalGlyph, mod_iris, signal_glyph, signal_trace};
pub use slider::{
    DragValue, Fader, FaderMeter, FaderStyle, PanWedges, Slider, SliderFace, SliderStyle, Wedge,
    drag_value, fader, fader_meter, pan_wedges, slider, slider_face, vslider, wedge,
};

#![forbid(unsafe_code)]
//! `morf-kit-controls`: parameter controls that read [`morf_kit::Tokens`] and drive a
//! [`morf_kit::Value`] — knobs, sliders, faders, drag values, buttons, toggles and segmented
//! choices. Every component automatically adapts to the active studio [`morf_kit::Family`].
//!
//! Start with [`value()`] for one param, [`choice()`] for a pick, and [`knob_row`], [`param_strip`] or
//! [`control_grid`] for many. The free functions under them are for a control that needs its own style.

mod audio_glyph;
mod batch;
mod button;
mod choice;
mod info_strip;
mod knob;
mod param_menu;
mod signal_glyph;
mod slider;
mod studio_chrome;
mod value_control;

pub use audio_glyph::{AudioGlyph, audio_glyph};
pub use batch::{Cell, cell, control_grid, knob_row, param_strip};
pub use button::{
    Button, Segmented, Toggle, ToggleStyle, Variant, button, icon_button, segmented,
    segmented_with_ids, stepped, toggle,
};
pub use choice::{Choice, ChoiceOption, choice, choice_value, option};
pub use info_strip::{ParamHintFlags, ParamMeta, hover_tip_line, info_strip, report_hover};
pub use knob::{
    DialGlyph, Knob, KnobBody, KnobCaptions, KnobFace, KnobStyle, KnobValuePill, MAX_TICKS,
    Pointer, knob, knob_disabled, knob_face, knob_with,
};
pub use morf_kit::{Dial, DialStyle, dial};
pub use morf_kit::{ModReach, ModSpan, Polarity, Tokens, Tone, Value};
pub use morf_kit_data::{S2_ICONS_TTF, S2Icon, s2_icon_font};
pub use param_menu::{
    MidiLearnMenuState, ParamMenuAction, ParamMenuCaps, ParamModRoute, clear_param_clipboard,
    copied_param, copy_param, param_menu, param_menu_custom, param_menu_trigger,
};
pub use signal_glyph::{SignalGlyph, mod_iris, signal_glyph, signal_trace};
pub use slider::{
    Fader, FaderMeter, FaderStyle, PanBar, PanWedges, Readout, SendBar, Slider, SliderFace,
    SliderStyle, Wedge, drag_value, fader, fader_meter, pan_bar, pan_wedges, send_bar, slider,
    slider_face, vslider, wedge,
};
pub use studio_chrome::{
    audio_toggle_btn, close_btn, module_header, power_toggle_btn, refresh_btn, reset_btn, s2_glyph,
    s2_icon_btn, s2_toggle_btn, settings_btn,
};
pub use value_control::{
    ControlFace, ControlSize, EditTrigger, Modulation, ReadoutMode, ValueControl, bar_slider,
    drag_readout, stepper, value, vbar_slider,
};

//! Composable visual or functional level meter with an optional attached output-controls dock
//! (`Polarity` and single-button `Stereo / Mono` toggles).
//!
//! - Visual-only by default (read-only mono/stereo levels, peak hold, optional clip clear).
//! - Passing [`.gain(...)`](MeterBox::gain) makes the meter interactive along `Axis::Y`
//!   (vertical) or `Axis::X` (horizontal) via [`morf_kit::drive`], draws the handle line, reports
//!   live status to [`crate::info_strip`], and emits a floating [`AxisReadout`] while hovered or
//!   dragged.
//! - Horizontal orientation renders a bare strip with zero surrounding box/chrome when no dock
//!   buttons are attached.

use std::fmt;

use morf::prelude::{A11y, Align, Cursor, El, Id, Justify, Len, Ui, block, col, row, stack};
use morf_kit::{Axis, Tokens, Value, activated, drive};
use morf_kit_data::{
    AxisReadout, Ballistics, Meter, MeterChannels, MeterOrientation, MeterPalette, ReadoutAnchor,
};

use crate::audio_glyph::AudioGlyph;
use crate::info_strip::{ParamHintFlags, report_hover_str};
use crate::studio_chrome::{glyph_toggle, stereo_mono_toggle};

/// Laid-out [`MeterBox`] along with any active hover/drag readout pill and peak-clear signal.
#[derive(Debug)]
pub struct MeterBoxOutput {
    pub el: El,
    pub readout: Option<El>,
    pub cleared_peaks: bool,
}

/// Builder for a visual or functional level meter with optional attached monitoring controls.
#[must_use]
pub struct MeterBox<'a> {
    channels: MeterChannels,
    id: Option<Id>,
    orientation: MeterOrientation,
    palette: MeterPalette,
    muted: bool,
    bypassed: bool,
    db_scale: Option<bool>,
    width: Option<f32>,
    handle_thickness: Option<f32>,
    gain: Option<&'a mut dyn Value>,
    polarity: Option<&'a mut dyn Value>,
    mono: Option<&'a mut dyn Value>,
    clip: [bool; 2],
    readout_label: &'a str,
    readout_reserve: &'a str,
}

impl fmt::Debug for MeterBox<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MeterBox")
            .field("channels", &self.channels)
            .field("id", &self.id)
            .field("orientation", &self.orientation)
            .field("palette", &self.palette)
            .field("muted", &self.muted)
            .field("bypassed", &self.bypassed)
            .field("db_scale", &self.db_scale)
            .field("width", &self.width)
            .field("clip", &self.clip)
            .field("has_gain", &self.gain.is_some())
            .field("has_polarity", &self.polarity.is_some())
            .field("has_mono", &self.mono.is_some())
            .finish_non_exhaustive()
    }
}

/// Creates a [`MeterBox`] for `channels` using [`MeterOrientation::Vertical`] and
/// [`MeterPalette::Accent`].
pub fn meter_box<'a>(channels: MeterChannels) -> MeterBox<'a> {
    MeterBox::new(channels)
}

impl<'a> MeterBox<'a> {
    /// Creates a [`MeterBox`] for `channels`.
    pub const fn new(channels: MeterChannels) -> Self {
        Self {
            channels,
            id: None,
            orientation: MeterOrientation::Vertical,
            palette: MeterPalette::Accent,
            muted: false,
            bypassed: false,
            db_scale: None,
            width: None,
            handle_thickness: None,
            gain: None,
            polarity: None,
            mono: None,
            clip: [false, false],
            readout_label: "",
            readout_reserve: "-60.0 dB",
        }
    }

    /// Creates a mono [`MeterBox`].
    pub const fn mono_channel(b: Ballistics) -> Self {
        Self::new(MeterChannels::Mono(b))
    }

    /// Creates a stereo [`MeterBox`].
    pub const fn stereo(lr: [Ballistics; 2]) -> Self {
        Self::new(MeterChannels::Stereo(lr))
    }

    /// Sets the hit-test id used when no [`.gain(...)`](Self::gain) value is bound (visual-only
    /// click-to-clear). When `.gain(v)` is set, the meter uses `v.hit_id()`.
    pub fn id(mut self, id: impl Into<Id>) -> Self {
        self.id = Some(id.into());
        self
    }

    /// Vertical rail (default) or compact bare horizontal strip (no box/chrome).
    pub const fn orientation(mut self, orientation: MeterOrientation) -> Self {
        self.orientation = orientation;
        self
    }

    /// Token-driven colour palette for the meter ramp.
    pub const fn palette(mut self, palette: MeterPalette) -> Self {
        self.palette = palette;
        self
    }

    /// Dims the meter ramp, peak hold, and handle when muted.
    pub const fn muted(mut self, muted: bool) -> Self {
        self.muted = muted;
        self
    }

    /// Dims the meter ramp, peak hold, and handle when bypassed.
    pub const fn bypassed(mut self, bypassed: bool) -> Self {
        self.bypassed = bypassed;
        self
    }

    /// Shows or hides calibrated `0, -12, -24, -36, -48` dB ticks inside a vertical rail.
    /// Defaults to `true` on [`MeterOrientation::Vertical`] and `false` on
    /// [`MeterOrientation::Horizontal`].
    pub const fn db_scale(mut self, on: bool) -> Self {
        self.db_scale = Some(on);
        self
    }

    /// Explicit width for a vertical rail and its attached dock. Defaults to the exact flush width
    /// for two square dock buttons plus their inner gap (`2 * control + xs`).
    pub const fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }

    /// Stroke thickness of the functional gain handle line; defaults to `t.stroke.bold`.
    pub const fn handle_thickness(mut self, thickness: f32) -> Self {
        self.handle_thickness = Some(thickness);
        self
    }

    /// Binds an output gain [`Value`], making the meter interactive along its main axis with a
    /// handle line, hover/drag [`AxisReadout`], and [`crate::info_strip`] status reporting.
    pub fn gain(mut self, v: &'a mut dyn Value) -> Self {
        self.gain = Some(v);
        self
    }

    /// Attaches a `Polarity` (`Ø`) [`glyph_toggle`] button to the dock.
    pub fn polarity(mut self, v: &'a mut dyn Value) -> Self {
        self.polarity = Some(v);
        self
    }

    /// Attaches a single-button `Stereo / Mono` [`stereo_mono_toggle`] button to the dock.
    pub fn mono(mut self, v: &'a mut dyn Value) -> Self {
        self.mono = Some(v);
        self
    }

    /// Sets per-channel clip indicator latches (`[left, right]`). Clicking a visual-only meter or
    /// the active clip zone on a functional meter sets [`MeterBoxOutput::cleared_peaks`].
    pub const fn clip(mut self, clip: [bool; 2]) -> Self {
        self.clip = clip;
        self
    }

    /// Optional source name for gain readouts displayed over another component.
    pub const fn readout_label(mut self, label: &'a str) -> Self {
        self.readout_label = label;
        self
    }

    /// Widest readout string sample reserved for the floating hover/drag [`AxisReadout`].
    pub const fn readout_reserve(mut self, sample: &'a str) -> Self {
        self.readout_reserve = sample;
        self
    }

    /// Builds the meter (and optional dock) for this frame.
    #[must_use]
    pub fn show(self, ui: &mut Ui, t: &Tokens) -> MeterBoxOutput {
        let horizontal = self.orientation == MeterOrientation::Horizontal;
        let effective_muted = self.muted || self.bypassed;
        let show_scale = self.db_scale.unwrap_or(!horizontal);
        let width = self.width.unwrap_or(2.0 * t.size.control + t.space.xs);
        let handle_w = self.handle_thickness.unwrap_or(t.stroke.bold);
        let any_clip = match self.channels {
            MeterChannels::Mono(_) => self.clip[0],
            MeterChannels::Stereo(_) => self.clip[0] || self.clip[1],
        };

        let mut base = Meter::new(t, self.channels)
            .orientation(self.orientation)
            .palette(self.palette)
            .muted(effective_muted)
            .clip(self.clip);
        if !horizontal {
            base = base.width(width).db_scale(show_scale);
        }

        let mut cleared_peaks = false;
        let mut readout = None;

        let meter_el = if let Some(mut gain_v) = self.gain {
            let meter_id = gain_v.hit_id();
            let axis = if horizontal { Axis::X } else { Axis::Y };
            let gain_norm = drive(ui, &mut gain_v, axis, false) as f32;
            let label = gain_v.label();
            let desc = gain_v.description();
            let name = if label.is_empty() {
                "Output"
            } else {
                label.as_ref()
            };
            report_hover_str(
                ui,
                meter_id,
                name,
                desc.as_ref(),
                ParamHintFlags::FINE | ParamHintFlags::RESET | ParamHintFlags::MENU,
                |buf| buf.push_str(&gain_v.text()),
                None,
            );
            let used = ui.hovered(meter_id) || ui.active(meter_id);
            if used {
                readout = Some(
                    AxisReadout::new(t, self.readout_label, gain_v.text())
                        .reserve(self.readout_reserve)
                        .anchor(ReadoutAnchor::TopRight)
                        .el(),
                );
            }
            let cursor = if horizontal {
                Cursor::EwResize
            } else {
                Cursor::NsResize
            };
            let rail = base
                .handle(gain_norm, handle_w)
                .el()
                .cursor(cursor)
                .control(A11y::new(name, "slider"))
                .id(meter_id);
            let rail = if horizontal {
                rail.w(Len::Fill).h(Len::Fill)
            } else {
                rail.h(Len::Fill)
            };

            if any_clip {
                let clip_id = meter_id.join("clip");
                if activated(ui, clip_id) {
                    cleared_peaks = true;
                }
                let zone = if horizontal {
                    block(t.space.m, Len::Fill)
                        .anchor_xy(Align::End, Align::Start)
                        .cursor(Cursor::Pointer)
                        .control(A11y::new("Clear clip", "button"))
                        .id(clip_id)
                } else {
                    block(Len::Fill, t.space.m)
                        .anchor_xy(Align::Start, Align::Start)
                        .cursor(Cursor::Pointer)
                        .control(A11y::new("Clear clip", "button"))
                        .id(clip_id)
                };
                let stacked = stack([rail, zone]);
                if horizontal {
                    stacked.w(Len::Fill).h(Len::Fill)
                } else {
                    stacked.w(width).h(Len::Fill)
                }
            } else {
                rail
            }
        } else {
            let mut rail = base.el();
            if let Some(meter_id) = self.id {
                if any_clip {
                    if activated(ui, meter_id) {
                        cleared_peaks = true;
                    }
                    rail = rail
                        .cursor(Cursor::Pointer)
                        .control(A11y::new("Clear clip indicator", "button"));
                } else if ui.clicked(meter_id) {
                    cleared_peaks = true;
                }
                rail = rail.id(meter_id);
            }
            if horizontal {
                rail.w(Len::Fill).h(Len::Fill)
            } else {
                rail.h(Len::Fill)
            }
        };

        let mut dock_btns = Vec::with_capacity(2);
        if let Some(pol) = self.polarity {
            dock_btns.push(glyph_toggle(ui, t, pol, AudioGlyph::Polarity));
        }
        if let Some(mon) = self.mono {
            dock_btns.push(stereo_mono_toggle(ui, t, mon));
        }

        let el = if dock_btns.is_empty() {
            meter_el
        } else if horizontal {
            let dock = row(dock_btns).gap(t.space.xs).align(Align::Center).fixed();
            row([meter_el.grow(1.0).basis(0.0).min_w(0.0), dock])
                .gap(t.space.xs)
                .align(Align::Center)
                .w(Len::Fill)
        } else {
            let dock = row(dock_btns
                .into_iter()
                .map(|btn| btn.basis(0.0).grow(1.0).min_w(0.0)))
            .gap(t.space.xs)
            .align(Align::Center)
            .justify(Justify::Center)
            .w(width)
            .fixed();
            col([meter_el.grow(1.0).basis(0.0).min_h(0.0), dock])
                .gap(t.space.xs)
                .align(Align::Stretch)
                .w(width)
                .h(Len::Fill)
        };

        MeterBoxOutput {
            el,
            readout,
            cleared_peaks,
        }
    }
}

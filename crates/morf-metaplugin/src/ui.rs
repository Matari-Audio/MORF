#![forbid(unsafe_code)]

//! Kitchen-sink MORF 2 editor view for `morf-metaplugin`.
//!
//! Exercises every failure-prone MORF 2 subsystem inside one realistic audio plugin editor:
//! - Offset opacity layers with small `5x7` direct strokes, union strokes, and negative-origin
//!   clipped strokes (live regression guard for pass-local stroke coordinates).
//! - Scrollable `.scroll_y()` panel with `.wrap_text()` multi-paragraph text at fractional
//!   font sizes (`10.5`, `11.5`, `13.5`, `16.0` px) and dynamic live readouts.
//! - Rotary knobs, horizontal slider, toggles, stepped mode selector, tab bar, popover/modal
//!   overlay, focus + IME text input, and an animated stereo meter + waveform canvas.
//! - `ResizePolicy::Proportional` supporting rapid host size & DPI transitions (`1.0x..=2.0x`).

use std::f32::consts::PI;
use std::sync::Arc;

use moose_core::editor::PluginContext;
use moose_core::local_params::LocalParams;
use moose_morf::{Params as UiParams, PluginEditor, TypedBridge};
use morf::prelude::*;
use morf_geometry::Point;

use crate::params::{FilterMode, MetapluginParams, MetapluginParamsParamId as P};
use crate::presets::{FACTORY_PRESETS, apply_preset_from_ui};

/// Base 1x logical window dimensions for the metaplugin editor.
pub const DEFAULT_EDITOR_SIZE: (u32, u32) = (760, 520);
/// Minimum allowed logical window dimensions.
pub const MIN_EDITOR_SIZE: (u32, u32) = (560, 400);
/// Maximum allowed logical window dimensions.
pub const MAX_EDITOR_SIZE: (u32, u32) = (1600, 1100);

const KNOB_SENSITIVITY_PX: f32 = 140.0;
const TAB_TITLES: [&str; 3] = ["Main", "Strokes & Text", "Presets"];

/// Stateful MORF 2 `View` driving the `MORF Metaplugin` UI.
#[derive(Debug)]
pub struct MetapluginView {
    params: UiParams<P>,
    shared: Arc<MetapluginParams>,
    overlay_open: bool,
    ime_preedit: String,
    active_drag: Option<P>,
    slider_dragging: bool,
    meter_l: f32,
    meter_r: f32,
    anim_phase: f32,
    viewport_summary: String,
    last_tab: u32,
}

impl MetapluginView {
    /// Construct a host-connected view from a Moose [`PluginContext`] and shared parameter store.
    #[must_use]
    pub fn from_context(ctx: PluginContext, shared: Arc<MetapluginParams>) -> Self {
        let params = UiParams::new(shared.clone(), TypedBridge::new(0), Some(ctx));
        Self::new(params, shared)
    }

    /// Construct a standalone/headless view bound directly to `shared` without a live DAW host.
    #[must_use]
    pub fn headless(shared: Arc<MetapluginParams>) -> Self {
        let local = LocalParams::new(shared.clone());
        let params = UiParams::local(&local, || {});
        Self::new(params, shared)
    }

    fn new(params: UiParams<P>, shared: Arc<MetapluginParams>) -> Self {
        let last_tab = shared.active_tab_index();
        Self {
            params,
            shared,
            overlay_open: false,
            ime_preedit: String::new(),
            active_drag: None,
            slider_dragging: false,
            meter_l: 0.0,
            meter_r: 0.0,
            anim_phase: 0.0,
            viewport_summary: format!(
                "{}x{} @ 1.00x",
                DEFAULT_EDITOR_SIZE.0, DEFAULT_EDITOR_SIZE.1
            ),
            last_tab,
        }
    }

    /// Build the Moose [`PluginEditor`] wired with `ResizePolicy::Proportional`.
    #[must_use]
    pub fn plugin_editor(shared: Arc<MetapluginParams>) -> PluginEditor {
        PluginEditor::new(
            "MORF Metaplugin",
            DEFAULT_EDITOR_SIZE,
            MIN_EDITOR_SIZE,
            move |ctx| Self::from_context(ctx, shared.clone()),
        )
        .with_bounds(Self::bounds())
        .with_resize_policy(ResizePolicy::Proportional)
    }

    /// Declarative host bounds (`ResizePolicy::Proportional`).
    #[must_use]
    pub const fn bounds() -> HostBounds {
        HostBounds {
            min: MIN_EDITOR_SIZE,
            default: DEFAULT_EDITOR_SIZE,
            max: Some(MAX_EDITOR_SIZE),
            aspect_ratio: None,
            policy: ResizePolicy::Proportional,
            resize_grip: true,
        }
    }

    /// Current IME preedit text (exposed for stress assertions).
    #[must_use]
    pub fn ime_preedit(&self) -> &str {
        &self.ime_preedit
    }

    /// Whether the inspector popover overlay is currently open.
    #[must_use]
    pub const fn overlay_open(&self) -> bool {
        self.overlay_open
    }

    /// Current active tab index (`0..=2`).
    #[must_use]
    pub fn active_tab(&self) -> u32 {
        self.shared.active_tab_index()
    }

    /// Programmatically switch tab (also persists to `shared.active_tab`).
    pub fn set_active_tab(&mut self, tab: u32) {
        let clamped = tab.min(2);
        self.shared.set_active_tab_index(clamped);
        self.last_tab = clamped;
    }

    /// Programmatically toggle the inspector overlay.
    pub fn set_overlay_open(&mut self, open: bool) {
        self.overlay_open = open;
    }

    fn process_note_input(&mut self, ui: &mut Ui) {
        if !ui.focused("note_input") {
            return;
        }
        let mut current = self.shared.note_text_string();
        let mut modified = false;

        let keys = ui.keys().to_vec();
        for press in keys {
            match press.key {
                Key::Backspace => {
                    if current.pop().is_some() {
                        modified = true;
                    }
                }
                Key::Escape => {
                    self.ime_preedit.clear();
                }
                Key::Char('v' | 'V') if press.mods.ctrl || press.mods.meta => {
                    if let Some(pasted) = ui.take_paste().or_else(|| ui.clipboard_in()) {
                        current.extend(pasted.chars().filter(|c| !c.is_control()));
                        modified = true;
                    }
                }
                Key::Char('c' | 'C') if press.mods.ctrl || press.mods.meta => {
                    ui.set_clipboard(current.clone());
                }
                _ => {}
            }
        }

        if let Some(typed) = ui.take_text("note_input") {
            let clean: String = typed.chars().filter(|c| !c.is_control()).collect();
            if !clean.is_empty() {
                current.push_str(&clean);
                modified = true;
            }
        }
        if let Some(pasted) = ui.take_paste() {
            let clean: String = pasted.chars().filter(|c| !c.is_control()).collect();
            if !clean.is_empty() {
                current.push_str(&clean);
                modified = true;
            }
        }

        let ime_events: Vec<Ime> = ui.ime().to_vec();
        for ev in ime_events {
            match ev {
                Ime::Preedit(pre) => {
                    self.ime_preedit = pre;
                }
                // `Ui` already pushes `Ime::Commit` payloads into `take_text("note_input")`;
                // only clear the inline preedit string here to avoid duplicating committed text.
                Ime::Commit(_) | Ime::Clear => {
                    self.ime_preedit.clear();
                }
            }
        }

        if modified {
            // Keep persisted note text bounded for predictable rendering and state sizes.
            if current.len() > 256 {
                let mut end = 256;
                while !current.is_char_boundary(end) && end > 0 {
                    end -= 1;
                }
                current.truncate(end);
            }
            self.shared.set_note_text(current);
        }
    }

    fn build_knob(&mut self, ui: &mut Ui, id_str: &str, param: P, label: &str) -> El {
        let mut norm = self.params.norm(param) as f32;
        let active = ui.active(id_str);
        let hovered = ui.hovered(id_str);
        let dy = ui.drag_delta_px(id_str).y;
        let wheel = ui.wheel_over(id_str).y;

        if active && self.active_drag != Some(param) {
            if let Some(prev) = self.active_drag.replace(param) {
                self.params.end(prev);
            }
            self.params.begin(param);
        } else if !active && self.active_drag == Some(param) {
            self.params.end(param);
            self.active_drag = None;
        }

        if dy != 0.0 {
            norm = (norm - dy / KNOB_SENSITIVITY_PX).clamp(0.0, 1.0);
            self.params.update(param, f64::from(norm));
        } else if wheel != 0.0 {
            norm = (norm + wheel * 0.04).clamp(0.0, 1.0);
            self.params.set(param, f64::from(norm));
        } else if ui.clicked_with(id_str, Button::Secondary) {
            let def = self.params.default_norm(param);
            norm = def as f32;
            self.params.set(param, def);
        }

        let readout = self.params.text(param);
        let accent = if active {
            [0.98, 0.56, 0.22, 1.0]
        } else if hovered {
            [0.36, 0.80, 0.98, 1.0]
        } else {
            [0.24, 0.68, 0.92, 1.0]
        };

        let dial = canvas_sized(move |rect| {
            let cx = rect.w * 0.5;
            let cy = rect.h * 0.5;
            let r = (rect.w.min(rect.h) * 0.5 - 5.0).max(8.0);
            let start = 0.75 * PI;
            let sweep_total = 1.5 * PI;

            let mut track = Path::new();
            track.arc(Point::new(cx, cy), r, start, sweep_total);

            let mut value_arc = Path::new();
            value_arc.arc(Point::new(cx, cy), r, start, (sweep_total * norm).max(0.03));

            let angle = start + sweep_total * norm;
            let px = cx + angle.cos() * (r - 5.0);
            let py = cy + angle.sin() * (r - 5.0);
            let mut pointer = Path::new();
            pointer.move_to(Point::new(cx, cy));
            pointer.line_to(Point::new(px, py));

            vec![
                Draw::stroke(
                    track,
                    Paint::Solid([0.22, 0.25, 0.30, 1.0]),
                    StrokeStyle {
                        width: 3.5,
                        cap: Cap::Round,
                        ..StrokeStyle::default()
                    },
                ),
                Draw::stroke(
                    value_arc,
                    Paint::Solid(accent),
                    StrokeStyle {
                        width: 3.5,
                        cap: Cap::Round,
                        ..StrokeStyle::default()
                    },
                ),
                Draw::stroke(
                    pointer,
                    Paint::Solid([0.96, 0.97, 0.99, 1.0]),
                    StrokeStyle {
                        width: 2.0,
                        cap: Cap::Round,
                        ..StrokeStyle::default()
                    },
                ),
            ]
        })
        .size(56.0, 56.0)
        .radius(28.0)
        .fill(Role::Raised)
        .stroke(Role::Dim, 1.0)
        .focusable()
        .a11y(A11y::new(label, "slider"))
        .id(id_str);

        col![
            text(label).text_size(11.5).fill(Role::Dim),
            dial,
            text(readout).text_size(10.5).fill(Role::Ink),
        ]
        .gap(Xs)
        .center()
        .w(Len::Px(88.0))
    }

    fn build_horizontal_slider(&mut self, ui: &mut Ui) -> El {
        let id_str = "slider_drive";
        let mut norm = self.params.norm(P::Drive) as f32;
        let active = ui.active(id_str);
        let dx = ui.drag_delta_px(id_str).x;
        let wheel = ui.wheel_over(id_str).y;

        if active && !self.slider_dragging {
            self.slider_dragging = true;
            self.params.begin(P::Drive);
        } else if !active && self.slider_dragging {
            self.slider_dragging = false;
            self.params.end(P::Drive);
        }

        if dx != 0.0 {
            let track_w = ui.rect(id_str).map_or(200.0, |r| r.w).max(20.0);
            norm = (norm + dx / track_w).clamp(0.0, 1.0);
            self.params.update(P::Drive, f64::from(norm));
        } else if wheel != 0.0 {
            norm = (norm + wheel * 0.05).clamp(0.0, 1.0);
            self.params.set(P::Drive, f64::from(norm));
        }

        let readout = format!("Fine Drive {:.0}%", norm * 100.0);
        let slider_canvas = canvas_sized(move |rect| {
            let cy = rect.h * 0.5;
            let pad = 8.0;
            let usable = (rect.w - 2.0 * pad).max(4.0);
            let thumb_x = pad + usable * norm;

            let mut bg = Path::new();
            bg.move_to(Point::new(pad, cy));
            bg.line_to(Point::new(pad + usable, cy));

            let mut fill = Path::new();
            fill.move_to(Point::new(pad, cy));
            fill.line_to(Point::new(thumb_x.max(pad + 1.0), cy));

            let mut thumb = Path::new();
            thumb.arc(Point::new(thumb_x, cy), 6.0, 0.0, 2.0 * PI);

            vec![
                Draw::stroke(
                    bg,
                    Paint::Solid([0.20, 0.23, 0.28, 1.0]),
                    StrokeStyle {
                        width: 4.0,
                        cap: Cap::Round,
                        ..StrokeStyle::default()
                    },
                ),
                Draw::stroke(
                    fill,
                    Paint::Solid([0.92, 0.54, 0.20, 1.0]),
                    StrokeStyle {
                        width: 4.0,
                        cap: Cap::Round,
                        ..StrokeStyle::default()
                    },
                ),
                Draw::fill(thumb, Paint::Solid([0.96, 0.98, 1.0, 1.0])),
            ]
        })
        .h(24.0)
        .full_w()
        .radius(6.0)
        .fill(Role::Field)
        .stroke(Role::Dim, 1.0)
        .focusable()
        .a11y(A11y::new("Fine Drive Slider", "slider"))
        .id(id_str);

        col![
            row![
                text("Drive Slider").text_size(11.5).fill(Role::Dim),
                spacer(),
                text(readout).text_size(11.5).fill(Role::Ink),
            ]
            .align(Align::Center),
            slider_canvas,
        ]
        .gap(Xs)
        .grow(1.0)
    }

    fn build_mode_selector(&mut self, ui: &mut Ui) -> El {
        let modes = [
            (FilterMode::LowPass, "mode_lp", "LP"),
            (FilterMode::BandPass, "mode_bp", "BP"),
            (FilterMode::HighPass, "mode_hp", "HP"),
            (FilterMode::SoftClipOnly, "mode_sc", "Clip"),
        ];
        let current = self.shared.mode.value();
        let mut buttons = Vec::with_capacity(modes.len());
        for (idx, (mode, id_str, label)) in modes.into_iter().enumerate() {
            if ui.clicked(id_str) {
                let norm = idx as f64 / (modes.len() - 1) as f64;
                self.params.set(P::Mode, norm);
            }
            let selected = current == mode;
            let mut container = row![text(label).text_size(11.5).fill(Role::Ink)]
                .size(54.0, 26.0)
                .center()
                .fill(if selected {
                    Role::Primary
                } else {
                    Role::Raised
                })
                .radius(6.0)
                .stroke(Role::Dim, 1.0)
                .focusable()
                .a11y(A11y::new(label, "radio"))
                .id(id_str);
            if selected {
                container = container.stroke(Role::Accent, 1.5);
            }
            buttons.push(container);
        }

        col![
            text("Filter Mode").text_size(11.5).fill(Role::Dim),
            row(buttons).gap(Xs),
        ]
        .gap(Xs)
    }

    /// Offset opacity layers containing small `5x7` direct strokes, union strokes,
    /// and negative-origin clipped strokes — live regression guard for pass-local
    /// stroke coordinate encoding across Vulkan, Metal, and D3D11.
    fn build_stroke_regression_strip(&self, id: &str) -> El {
        let direct_5x7 = canvas_sized(|_rect| {
            // Non-overlapping 5x7 glyph-sized direct stroke path inside an offset opacity layer.
            let mut path = Path::new();
            path.move_to(Point::new(2.0, 2.0));
            path.line_to(Point::new(7.0, 2.0));
            path.move_to(Point::new(2.0, 5.5));
            path.line_to(Point::new(6.0, 5.5));
            path.move_to(Point::new(2.0, 9.0));
            path.line_to(Point::new(7.0, 9.0));
            vec![Draw::stroke(
                path,
                Paint::Solid([0.95, 0.82, 0.28, 1.0]),
                StrokeStyle {
                    width: 1.5,
                    cap: Cap::Round,
                    ..StrokeStyle::default()
                },
            )]
        })
        .size(20.0, 16.0)
        .fill(Role::Field)
        .radius(3.0);

        let union_stroke = canvas_sized(|rect| {
            // Self-intersecting X + loop forces `run.union = true` (two-pass coverage union).
            let w = rect.w.max(24.0);
            let h = rect.h.max(16.0);
            let pts = [
                Point::new(3.0, 3.0),
                Point::new(w - 3.0, h - 3.0),
                Point::new(w - 3.0, 3.0),
                Point::new(3.0, h - 3.0),
                Point::new(w * 0.5, 2.0),
                Point::new(w * 0.5, h - 2.0),
            ];
            vec![Draw::stroke(
                Path::polyline(&pts),
                Paint::Solid([0.32, 0.88, 0.72, 0.90]),
                StrokeStyle {
                    width: 2.5,
                    cap: Cap::Round,
                    join: Join::Round,
                    ..StrokeStyle::default()
                },
            )]
        })
        .size(48.0, 22.0)
        .fill(Role::Field)
        .radius(4.0);

        let neg_origin_clipped = canvas_sized(|rect| {
            // Starts at negative coordinates (-10, -8) inside a `.clip()` container so the
            // stroke bounding box straddles the clipped layer's top-left origin.
            let pts = [
                Point::new(-10.0, -8.0),
                Point::new(rect.w * 0.35, rect.h * 0.65),
                Point::new(rect.w * 0.70, -4.0),
                Point::new(rect.w + 8.0, rect.h * 0.80),
            ];
            vec![Draw::stroke(
                Path::polyline(&pts),
                Paint::Solid([0.96, 0.42, 0.54, 0.95]),
                StrokeStyle {
                    width: 2.25,
                    cap: Cap::Round,
                    join: Join::Round,
                    ..StrokeStyle::default()
                },
            )]
        })
        .size(56.0, 22.0)
        .clip()
        .fill(Role::Field)
        .radius(4.0);

        // Wrapped in an offset opacity layer (`opacity < 1.0`) positioned away from `(0, 0)`.
        row![
            text("Stroke Guard").text_size(10.5).fill(Role::Dim),
            direct_5x7,
            union_stroke,
            neg_origin_clipped,
        ]
        .gap(S)
        .pad(Padding::xy(S.px(), Xs.px()))
        .align(Align::Center)
        .fill(Role::Surface)
        .radius(6.0)
        .stroke(Role::Dim, 1.0)
        .opacity(0.86)
        .id(id)
    }

    fn build_meter_waveform_canvas(&self) -> El {
        let wave = self.shared.waveform.snapshot();
        let ml = self.meter_l.clamp(0.0, 1.0);
        let mr = self.meter_r.clamp(0.0, 1.0);
        let phase = self.anim_phase;

        canvas_sized(move |rect| {
            let mut draws = Vec::with_capacity(6);
            let w = rect.w.max(40.0);
            let h = rect.h.max(40.0);
            let meter_zone_w = 26.0;
            let wave_w = (w - meter_zone_w - 12.0).max(20.0);
            let mid_y = h * 0.5;

            // Center guide line.
            let mut guide = Path::new();
            guide.move_to(Point::new(6.0, mid_y));
            guide.line_to(Point::new(6.0 + wave_w, mid_y));
            draws.push(Draw::stroke(
                guide,
                Paint::Solid([0.24, 0.28, 0.34, 0.8]),
                StrokeStyle {
                    width: 1.0,
                    ..StrokeStyle::default()
                },
            ));

            // Live waveform polyline (blends real audio ring samples with a gentle idle trace).
            let mut pts = Vec::with_capacity(wave.len());
            for (i, &s) in wave.iter().enumerate() {
                let t = i as f32 / (wave.len().saturating_sub(1).max(1)) as f32;
                let x = 6.0 + t * wave_w;
                let idle = (t * 4.0 * PI + phase).sin() * 0.08;
                let amp = if s.abs() > 1.0e-4 { s } else { idle };
                let y = mid_y - amp.clamp(-1.0, 1.0) * (h * 0.38);
                pts.push(Point::new(x, y));
            }
            draws.push(Draw::stroke(
                Path::polyline(&pts),
                Paint::Solid([0.28, 0.78, 0.96, 1.0]),
                StrokeStyle {
                    width: 2.0,
                    cap: Cap::Round,
                    join: Join::Round,
                    ..StrokeStyle::default()
                },
            ));

            // Stereo L/R vertical peak meters.
            let bar_h = (h - 16.0).max(8.0);
            let base_x = wave_w + 14.0;
            for (idx, level) in [ml, mr].into_iter().enumerate() {
                let x = base_x + idx as f32 * 10.0;
                let mut track = Path::new();
                track.move_to(Point::new(x, 8.0));
                track.line_to(Point::new(x, 8.0 + bar_h));
                draws.push(Draw::stroke(
                    track,
                    Paint::Solid([0.16, 0.19, 0.24, 1.0]),
                    StrokeStyle {
                        width: 6.0,
                        cap: Cap::Round,
                        ..StrokeStyle::default()
                    },
                ));

                let filled_h = (bar_h * level.max(0.04)).min(bar_h);
                let mut bar = Path::new();
                bar.move_to(Point::new(x, 8.0 + bar_h));
                bar.line_to(Point::new(x, 8.0 + bar_h - filled_h));
                let color = if level > 0.85 {
                    [0.95, 0.32, 0.28, 1.0]
                } else {
                    [0.24, 0.86, 0.56, 1.0]
                };
                draws.push(Draw::stroke(
                    bar,
                    Paint::Solid(color),
                    StrokeStyle {
                        width: 6.0,
                        cap: Cap::Round,
                        ..StrokeStyle::default()
                    },
                ));
            }

            draws
        })
        .h(92.0)
        .full_w()
        .radius(8.0)
        .fill(Role::Field)
        .stroke(Role::Dim, 1.0)
        .id("meter_waveform_canvas")
    }

    fn build_scroll_status_panel(&self) -> El {
        let live_summary = format!(
            "Live State: Gain {} | Drive {} | Mix {} | Cutoff {} | Reso {} | Mode {} | Bypass {} | MIDI note {} (count {}) | Viewport {}",
            self.params.text(P::GainDb),
            self.params.text(P::Drive),
            self.params.text(P::Mix),
            self.params.text(P::CutoffHz),
            self.params.text(P::Resonance),
            self.params.text(P::Mode),
            if self.params.on(P::Bypass) {
                "ON"
            } else {
                "OFF"
            },
            self.shared.midi.last_note(),
            self.shared.midi.note_count(),
            self.viewport_summary,
        );

        col![
            text("MORF 2 Cross-Platform Stress Status (16.0 px)")
                .text_size(16.0)
                .fill(Role::Ink)
                .wrap_text(),
            text(live_summary)
                .text_size(13.5)
                .fill(Role::Accent)
                .wrap_text(),
            text(
                "Paragraph 1 (11.5 px): This scrollable panel exercises wrapped multi-paragraph \
                 text layout, fractional glyph rasterization, scissor clipping, and wheel scroll \
                 accumulation under dynamic host DPI scaling (1.0x, 1.25x, 1.5x, 2.0x)."
            )
            .text_size(11.5)
            .fill(Role::Ink)
            .wrap_text(),
            text(
                "Paragraph 2 (10.5 px): Offset opacity layers validate pass-local stroke \
                 coordinate transforms for small 5x7 direct strokes, overlapping two-pass union \
                 strokes, and negative-origin clipped strokes across Vulkan, Metal, D3D11, and \
                 the parallel CPU reference backend."
            )
            .text_size(10.5)
            .fill(Role::Dim)
            .wrap_text(),
            text(
                "Paragraph 3 (11.5 px): Audio processing stays 100% allocation-free and \
                 denormal-safe across block sizes 1..=4096 and sample rates 22050..=192000 Hz, \
                 handling NaN, Inf, subnormal inputs, MIDI note accents, and rapid automation."
            )
            .text_size(11.5)
            .fill(Role::Dim)
            .wrap_text(),
            text(
                "Paragraph 4 (10.5 px): Host state save/restore persists all automatable \
                 parameters plus active tab selection, preset index, and free-form note text \
                 edited through keyboard and IME composition pipelines."
            )
            .text_size(10.5)
            .fill(Role::Dim)
            .wrap_text(),
        ]
        .gap(S)
        .pad(M)
        .full_w()
        .h(126.0)
        .fill(Role::Field)
        .radius(8.0)
        .stroke(Role::Dim, 1.0)
        .scroll_y()
        .id("status_scroll_panel")
    }

    fn build_note_input_row(&mut self, ui: &mut Ui) -> El {
        self.process_note_input(ui);
        let focused = ui.focused("note_input");
        let base_text = self.shared.note_text_string();
        let display = if self.ime_preedit.is_empty() {
            if focused {
                format!("{base_text}|")
            } else {
                base_text
            }
        } else {
            format!("{base_text}[{}]", self.ime_preedit)
        };

        let field = row![text(display).text_size(13.5).fill(Role::Ink)]
            .pad(Padding::xy(S.px(), Xs.px()))
            .h(30.0)
            .grow(1.0)
            .align(Align::Center)
            .fill(Role::Field)
            .radius(6.0)
            .stroke(
                if focused { Role::Accent } else { Role::Dim },
                if focused { 1.5 } else { 1.0 },
            )
            .clip()
            .focusable()
            .a11y(A11y::new("Persisted Note Input", "textbox"))
            .id("note_input");

        row![text("Note / IME").text_size(11.5).fill(Role::Dim), field,]
            .gap(S)
            .align(Align::Center)
    }

    fn build_preset_strip(&mut self, ui: &mut Ui) -> El {
        let active_preset = self.shared.preset_index.load() as usize;
        let mut items = Vec::with_capacity(FACTORY_PRESETS.len());
        for (idx, preset) in FACTORY_PRESETS.iter().enumerate() {
            let id_str = match idx {
                0 => "preset_0",
                1 => "preset_1",
                _ => "preset_2",
            };
            if ui.clicked(id_str) {
                let _ = apply_preset_from_ui(&mut self.params, &self.shared, idx);
            }
            let selected = active_preset == idx;
            items.push(
                col![
                    text(preset.name).text_size(13.5).fill(Role::Ink),
                    text(preset.note)
                        .text_size(10.5)
                        .fill(Role::Dim)
                        .wrap_text(),
                ]
                .gap(Xs)
                .pad(S)
                .grow(1.0)
                .fill(if selected {
                    Role::Primary
                } else {
                    Role::Raised
                })
                .radius(8.0)
                .stroke(if selected { Role::Accent } else { Role::Dim }, 1.0)
                .focusable()
                .a11y(A11y::new(preset.name, "button"))
                .id(id_str),
            );
        }
        row(items).gap(S)
    }

    fn build_header(&mut self, ui: &mut Ui) -> El {
        let current_tab = self.shared.active_tab_index();
        let mut tab_els = Vec::with_capacity(TAB_TITLES.len());
        for (idx, label) in TAB_TITLES.iter().enumerate() {
            let id_str = match idx {
                0 => "tab_0",
                1 => "tab_1",
                _ => "tab_2",
            };
            if ui.clicked(id_str) {
                self.set_active_tab(idx as u32);
            }
            let active = current_tab == idx as u32;
            tab_els.push(
                row![text(*label).text_size(11.5).fill(Role::Ink)]
                    .pad(Padding::xy(M.px(), Xs.px()))
                    .fill(if active { Role::Primary } else { Role::Raised })
                    .radius(6.0)
                    .stroke(if active { Role::Accent } else { Role::Dim }, 1.0)
                    .focusable()
                    .a11y(A11y::new(*label, "tab"))
                    .id(id_str),
            );
        }

        if ui.clicked("toggle_overlay") {
            self.overlay_open = !self.overlay_open;
        }
        if ui.clicked("toggle_bypass") {
            let next = !self.params.on(P::Bypass);
            self.params.set(P::Bypass, if next { 1.0 } else { 0.0 });
        }

        let bypass_on = self.params.on(P::Bypass);
        let overlay_btn = row![text("Inspector").text_size(11.5).fill(Role::Ink)]
            .pad(Padding::xy(S.px(), Xs.px()))
            .fill(if self.overlay_open {
                Role::Accent
            } else {
                Role::Raised
            })
            .radius(6.0)
            .stroke(Role::Dim, 1.0)
            .focusable()
            .a11y(A11y::new("Inspector Overlay", "button"))
            .id("toggle_overlay");

        let bypass_btn = row![
            text(if bypass_on { "Bypassed" } else { "Active" })
                .text_size(11.5)
                .fill(Role::Ink)
        ]
        .pad(Padding::xy(S.px(), Xs.px()))
        .fill(if bypass_on {
            Role::Danger
        } else {
            Role::Success
        })
        .radius(6.0)
        .stroke(Role::Dim, 1.0)
        .focusable()
        .a11y(A11y::new("Bypass", "switch"))
        .id("toggle_bypass");

        row![
            text("MORF Metaplugin").text_size(16.0).fill(Role::Ink),
            row(tab_els).gap(Xs),
            spacer(),
            overlay_btn,
            bypass_btn,
        ]
        .gap(S)
        .pad(Padding::xy(M.px(), S.px()))
        .align(Align::Center)
        .fill(Role::Surface)
        .radius(8.0)
        .stroke(Role::Dim, 1.0)
    }

    fn build_overlay(&mut self, ui: &mut Ui) -> El {
        if self.overlay_open {
            if ui.clicked("overlay_close") {
                self.overlay_open = false;
            }
            let keys = ui.keys().to_vec();
            if keys.iter().any(|k| k.key == Key::Escape) && !ui.focused("note_input") {
                self.overlay_open = false;
            }
        }

        let card_body = col![
            row![
                text("Inspector Popover").text_size(13.5).fill(Role::Ink),
                spacer(),
                row![text("Close").text_size(11.5).fill(Role::Ink)]
                    .pad(Padding::xy(S.px(), Xs.px()))
                    .fill(Role::Raised)
                    .radius(4.0)
                    .stroke(Role::Dim, 1.0)
                    .focusable()
                    .a11y(A11y::new("Close Inspector", "button"))
                    .id("overlay_close"),
            ]
            .align(Align::Center),
            text(format!("Viewport: {}", self.viewport_summary))
                .text_size(11.5)
                .fill(Role::Accent),
            text(format!(
                "Active Tab: {} | Preset: {}",
                TAB_TITLES[self.shared.active_tab_index() as usize],
                FACTORY_PRESETS
                    .get(self.shared.preset_index.load() as usize)
                    .map_or("Custom", |p| p.name)
            ))
            .text_size(10.5)
            .fill(Role::Dim)
            .wrap_text(),
            text(format!(
                "Persisted Note: {}",
                self.shared.note_text_string()
            ))
            .text_size(10.5)
            .fill(Role::Ink)
            .wrap_text(),
        ]
        .gap(S)
        .pad(M)
        .w(Len::Px(280.0))
        .fill(Role::Raised)
        .radius(10.0)
        .stroke(Role::Accent, 1.5);

        popover(ui, "inspector_popover", self.overlay_open, card_body).overlay_at(240.0, 72.0)
    }
}

impl View for MetapluginView {
    fn build(&mut self, ui: &mut Ui) -> El {
        self.params.flush();
        let (peak_l, peak_r) = self.shared.waveform.peaks();
        self.meter_l = peak_l.max(self.meter_l * 0.85);
        self.meter_r = peak_r.max(self.meter_r * 0.85);
        self.anim_phase = (self.anim_phase + 0.08) % (2.0 * PI);
        self.last_tab = self.shared.active_tab_index();

        let header = self.build_header(ui);
        let stroke_guard = self.build_stroke_regression_strip("stroke_regression_layer");
        let note_row = self.build_note_input_row(ui);

        let body = match self.last_tab {
            0 => {
                let knobs = row![
                    self.build_knob(ui, "knob_gain", P::GainDb, "Gain"),
                    self.build_knob(ui, "knob_drive", P::Drive, "Drive"),
                    self.build_knob(ui, "knob_mix", P::Mix, "Mix"),
                    self.build_knob(ui, "knob_cutoff", P::CutoffHz, "Cutoff"),
                    self.build_knob(ui, "knob_reso", P::Resonance, "Resonance"),
                ]
                .gap(S)
                .justify(Justify::SpaceEvenly)
                .pad(S)
                .fill(Role::Surface)
                .radius(8.0)
                .stroke(Role::Dim, 1.0);

                let controls_row = row![
                    self.build_horizontal_slider(ui),
                    self.build_mode_selector(ui),
                ]
                .gap(M)
                .pad(S)
                .align(Align::Center)
                .fill(Role::Surface)
                .radius(8.0)
                .stroke(Role::Dim, 1.0);

                col![knobs, controls_row, self.build_meter_waveform_canvas(),].gap(S)
            }
            1 => col![
                self.build_scroll_status_panel(),
                self.build_meter_waveform_canvas(),
                // Additional offset opacity stroke panel at larger scale on Tab 1.
                row![
                    self.build_stroke_regression_strip("stroke_regression_layer_tab1"),
                    col![
                        text("Fractional Typography Check (13.5 px)")
                            .text_size(13.5)
                            .fill(Role::Ink),
                        text("10.5 px detail line / 11.5 px body / 16.0 px heading")
                            .text_size(10.5)
                            .fill(Role::Dim)
                            .wrap_text(),
                    ]
                    .gap(Xs)
                    .grow(1.0),
                ]
                .gap(M)
                .pad(S)
                .align(Align::Center)
                .fill(Role::Surface)
                .radius(8.0)
                .stroke(Role::Dim, 1.0)
                .opacity(0.92),
            ]
            .gap(S),
            _ => col![
                self.build_preset_strip(ui),
                self.build_scroll_status_panel(),
            ]
            .gap(S),
        };

        let base = col![header, stroke_guard, body, note_row,]
            .gap(S)
            .pad(M)
            .full()
            .fill(Role::Background);

        stack![base, self.build_overlay(ui)].full()
    }

    fn changed(&mut self) -> bool {
        self.last_tab != self.shared.active_tab_index()
    }

    fn wants_frame(&self) -> bool {
        self.meter_l > 0.005 || self.meter_r > 0.005 || self.shared.midi.active_notes() > 0
    }

    fn cancel(&mut self, _ui: &mut Ui) {
        if let Some(p) = self.active_drag.take() {
            self.params.end(p);
        }
        if self.slider_dragging {
            self.slider_dragging = false;
            self.params.end(P::Drive);
        }
        self.ime_preedit.clear();
        self.params.cancel();
    }

    fn host_bounds(&self) -> Option<HostBounds> {
        Some(Self::bounds())
    }

    fn viewport_changed(&mut self, viewport: &ViewportState) {
        self.viewport_summary = format!(
            "{:.0}x{:.0} @ {:.2}x (zoom {:.2}x)",
            viewport.host_logical.0,
            viewport.host_logical.1,
            viewport.os_dpi,
            viewport.effective_zoom()
        );
    }

    fn claims_key(&self, key: &Key, _mods: Mods) -> bool {
        matches!(key, Key::Escape) && self.overlay_open
    }
}

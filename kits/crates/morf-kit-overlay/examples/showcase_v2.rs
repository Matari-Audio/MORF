//! Renders the 2x HiDPI MORF Kit v2 3-Family Design System Showcase (`Studio`, `Graphite`, `Obsidian`)
//! plus bottom data-visualization strip (silky bilinear `256x96` Magma spectrogram, waveform,
//! filter curve, stereo meter + dB scale + bars) to a raw RGBA buffer (and converts to PNG).

use std::path::PathBuf;
use std::sync::Arc;

use morf::prelude::{Align, Color, El, Font, Justify, Len, Ui, block, col, row, spacer};
use morf_kit::testing::{Bench, centre};
use morf_kit::{
    Face, Faces, Family, Polarity, Ranged, Tokens, Tone, Type, ink_text, panel, rule, swatch,
};
use morf_kit_controls::{
    FaderStyle, ToggleStyle, Variant, button, drag_value, fader, fader_meter, knob, pan_wedges,
    segmented, slider, stepped, toggle, vslider, wedge,
};
use morf_kit_data::{
    Ballistics, Heat, Scroll, Span, bars, curve_filled, db_scale, heat_ramp_obsidian, heatmap,
    meter, stereo, waveform,
};
use morf_kit_entry::{EntryOpts, entry, param_field};
use morf_kit_overlay::select;

fn kit_assets_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../morf-kit-data/assets")
}

fn load_font(assets: &std::path::Path, file: &str, name: &str) -> Font {
    let path = assets.join(file);
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("read {file}: {e}"));
    Font::from_bytes(name, &bytes).unwrap_or_else(|e| panic!("parse font {file}: {e}"))
}

fn studio_faces(assets: &std::path::Path) -> Faces {
    Faces {
        body: Some(load_font(assets, "Barlow-Regular-latin.ttf", "Barlow")),
        head: Some(load_font(assets, "Barlow-SemiBold.ttf", "Barlow SemiBold")),
        brand: Some(load_font(assets, "Barlow-Bold.ttf", "Barlow Bold")),
        mono: Some(load_font(assets, "Barlow-Regular-latin.ttf", "Barlow")),
        icons: None,
        music: None,
    }
}

fn family_tokens(family: Family, faces: &Faces) -> Tokens {
    let mut t = Tokens::for_family(family);
    t.fonts = faces.clone();
    t.size.knob = 62.0;
    t.size.control = 24.0;
    t
}

fn make_spectrogram() -> Heat {
    let (cols, rows) = (256u32, 96u32);
    let heat = Heat::new(cols, rows, Scroll::Columns);
    let mut grid = vec![0.0f32; (cols * rows) as usize];
    for x in 0..cols {
        let tx = x as f32 / (cols - 1) as f32;
        // Musical chord progression + vibrato + formant sweep + rhythmic transient attacks
        let vib = (tx * 28.0).sin() * 0.012;
        let sweep = 0.20 + 0.50 * (0.5 - 0.5 * (tx * std::f32::consts::TAU * 1.1).cos());
        let env = (0.55 + 0.45 * (tx * std::f32::consts::PI).sin()).powf(0.8);
        let hit = [0.06, 0.31, 0.56, 0.78]
            .iter()
            .map(|&p| (-((tx - p) / 0.016).powi(2)).exp())
            .fold(0.0f32, f32::max);
        for y in 0..rows {
            // Top = high frequency (1.0), bottom = low frequency (0.0)
            let fy = 1.0 - y as f32 / (rows - 1) as f32;
            let mut amp = 0.04 * (1.0 - fy).powf(1.6);
            // 7 rich harmonic partials with vibrato & gentle spectral rolloff
            let f0 = 0.09 + 0.03 * (tx * 4.2).sin() + vib;
            for h in 1..=8 {
                let fh = f0 * h as f32;
                let bw = 0.015 + 0.004 * h as f32;
                let g = (-((fy - fh) / bw).powi(2)).exp();
                let formant = (-((fy - sweep) / 0.22).powi(2)).exp();
                let weight = (1.0 / (h as f32).powf(0.55)) * (0.42 + 0.85 * formant);
                amp += g * weight * env;
            }
            // Sub-bass warm band + crisp transient burst
            amp += 0.50 * (-((fy - 0.07) / 0.045).powi(2)).exp() * env;
            amp += 0.65 * hit * (1.0 - 0.35 * fy);
            grid[(y * cols + x) as usize] = amp.clamp(0.0, 1.0);
        }
    }
    heat.fill(&grid);
    heat
}

fn make_waveform() -> Arc<[Span]> {
    (0..160)
        .map(|i| {
            let x = i as f32 / 159.0;
            let attack = (x * 16.0).min(1.0);
            let decay = (-x * 2.2).exp();
            let burst = 0.35 * (-((x - 0.55) / 0.09).powi(2)).exp();
            let env = (attack * decay + burst).clamp(0.05, 0.96);
            let mod_l = (x * 47.0).sin().abs() * 0.22 + 0.78;
            let peak = (env * mod_l).clamp(0.04, 0.98);
            let rms = peak * 0.58;
            [-peak, peak, -rms, rms]
        })
        .collect::<Vec<_>>()
        .into()
}

fn make_filter_curve() -> Arc<[(f32, f32)]> {
    (0..128)
        .map(|i| {
            let x = i as f32 / 127.0;
            let cutoff = 0.56_f32;
            let res = 0.24 * (-((x - cutoff) / 0.075).powi(2)).exp();
            let lp = 1.0 / (1.0 + (x / cutoff).powf(5.5));
            let y = (0.14 + 0.58 * lp + res).clamp(0.04, 0.94);
            (x, y)
        })
        .collect::<Vec<_>>()
        .into()
}

struct FamilyState {
    tag: &'static str,
    title: &'static str,
    subtitle: &'static str,
    cutoff: f32,
    pan: f32,
    freq: f32,
    drive: f32,
    tilt: f32,
    width: f32,
    vlevel: f32,
    fader_v: f32,
    toggle_latch: f32,
    toggle_lamp: f32,
    seg: usize,
    sel: usize,
    param_hz: f32,
    mix_db: f32,
    oversample: f32,
    entry_text: String,
}

impl FamilyState {
    fn new(tag: &'static str, title: &'static str, subtitle: &'static str) -> Self {
        Self {
            tag,
            title,
            subtitle,
            cutoff: 72.0,
            pan: -42.0,
            freq: 440.0,
            drive: 62.0,
            tilt: -52.0,
            width: 60.0,
            vlevel: 72.0,
            fader_v: 68.0,
            toggle_latch: 1.0,
            toggle_lamp: 1.0,
            seg: 1,
            sel: 1,
            param_hz: 440.0,
            mix_db: -3.2,
            oversample: 0.5,
            entry_text: "Warm Tape Lead".into(),
        }
    }
}

fn section_head(t: &Tokens, title: &str) -> El {
    ink_text(t, title, Type::Micro, Face::Head, t.tone(Tone::Dim))
}

fn slider_row(t: &Tokens, label: &str, right: &str, ctrl: El) -> El {
    col([
        row([
            ink_text(t, label, Type::Micro, Face::Head, t.tone(Tone::Dim)),
            spacer(),
            ink_text(t, right, Type::Micro, Face::Mono, t.tone(Tone::Ink)),
        ])
        .align(Align::Center),
        ctrl,
    ])
    .gap(3.0)
    .align(Align::Stretch)
}

fn build_sliders_card(ui: &mut Ui, t: &Tokens, st: &mut FamilyState) -> El {
    let pfx = st.tag;
    let id = |s: &str| format!("{pfx}_{s}");
    // 2. Sliders (Uni + Mod, Bipolar -, Bipolar +) + Vertical Slider + Fader over Meter
    let mut s_uni = Ranged::new(id("s_uni"), &mut st.drive, 0.0..=100.0)
        .name("DRIVE")
        .unit("%");
    let mut s_bi_neg = Ranged::new(id("s_bineg"), &mut st.tilt, -100.0..=100.0)
        .name("TILT")
        .default(0.0)
        .unit("%");
    let mut s_bi_pos = Ranged::new(id("s_bipos"), &mut st.width, -100.0..=100.0)
        .name("WIDTH")
        .default(0.0)
        .unit("%");
    let mut s_vert = Ranged::new(id("s_vert"), &mut st.vlevel, 0.0..=100.0).name("SEND");
    let mut s_fader = Ranged::new(id("s_fader"), &mut st.fader_v, 0.0..=100.0).name("OUT");

    let ball = Ballistics {
        floor: -60.0,
        shown: -11.0,
        hold: -4.5,
        held: std::time::Instant::now(),
    };
    let under_meter = meter(t, ball).el();
    let fader_style = FaderStyle {
        marks: vec![(0.82, Tone::Warning)],
        ..FaderStyle::default()
    };

    if t.family() == Family::Graphite {
        let mut w_master = Ranged::new(id("w_master"), &mut st.vlevel, 0.0..=100.0)
            .name("MASTER")
            .default(50.0);
        let mut p_left = Ranged::new(id("p_left"), &mut st.tilt, -100.0..=100.0)
            .name("PAN")
            .default(0.0);
        let mut fm_live = Ranged::new(id("fm_live"), &mut st.fader_v, 0.0..=100.0)
            .name("CH 1")
            .default(83.3);
        let mut fm_mst = Ranged::new(id("fm_mst"), &mut st.cutoff, 0.0..=100.0)
            .name("MST")
            .default(83.3);
        panel(
            t,
            Tone::Surface,
            [
                section_head(t, "WEDGES · PAN · SLIDER · FADER-METER COMBO"),
                row([
                    col([
                        slider_row(
                            t,
                            "MASTER WEDGE",
                            "100% · 0.0 dB",
                            wedge(ui, t, &mut w_master).split(0.5).el().h(16.0),
                        ),
                        slider_row(
                            t,
                            "PAN WEDGES (BIPOLAR)",
                            "L52",
                            pan_wedges(ui, t, &mut p_left).el().h(16.0),
                        ),
                        slider_row(
                            t,
                            "DRIVE + MOD",
                            "62%",
                            slider(ui, t, &mut s_uni).modulation(0.22).el(),
                        ),
                    ])
                    .gap(10.0)
                    .align(Align::Stretch)
                    .grow(1.0)
                    .basis(0.0),
                    row([
                        col([
                            fader_meter(ui, t, &mut fm_live, [0.74, 0.62])
                                .el()
                                .w(28.0)
                                .grow(1.0),
                            ink_text(t, "CH 1", Type::Micro, Face::Mono, t.tone(Tone::Dim)),
                        ])
                        .gap(3.0)
                        .align(Align::Center)
                        .h(124.0),
                        col([
                            fader_meter(ui, t, &mut fm_mst, [0.0, 0.0])
                                .el()
                                .w(28.0)
                                .grow(1.0),
                            ink_text(t, "MST", Type::Micro, Face::Mono, t.tone(Tone::Dim)),
                        ])
                        .gap(3.0)
                        .align(Align::Center)
                        .h(124.0),
                    ])
                    .gap(10.0)
                    .align(Align::End),
                ])
                .gap(14.0)
                .align(Align::Stretch),
            ],
        )
    } else {
        panel(
            t,
            Tone::Surface,
            [
                section_head(t, "SLIDERS · UNI / BIPOLAR / VERTICAL / FADER"),
                row([
                    col([
                        slider_row(
                            t,
                            "DRIVE + MOD",
                            "62%",
                            slider(ui, t, &mut s_uni).modulation(0.22).el(),
                        ),
                        slider_row(
                            t,
                            "TILT (BIPOLAR −)",
                            "-52%",
                            slider(ui, t, &mut s_bi_neg)
                                .polarity(Polarity::Bipolar)
                                .el(),
                        ),
                        slider_row(
                            t,
                            "WIDTH (BIPOLAR +)",
                            "+60%",
                            slider(ui, t, &mut s_bi_pos)
                                .polarity(Polarity::Bipolar)
                                .el(),
                        ),
                    ])
                    .gap(8.0)
                    .align(Align::Stretch)
                    .grow(1.0)
                    .basis(0.0),
                    row([
                        col([
                            vslider(ui, t, &mut s_vert).el().w(20.0).grow(1.0),
                            ink_text(t, "V", Type::Micro, Face::Mono, t.tone(Tone::Dim)),
                        ])
                        .gap(3.0)
                        .align(Align::Center)
                        .h(124.0),
                        col([
                            fader(ui, t, &mut s_fader, under_meter, true)
                                .style(fader_style)
                                .w(22.0)
                                .el()
                                .grow(1.0),
                            ink_text(t, "M", Type::Micro, Face::Mono, t.tone(Tone::Dim)),
                        ])
                        .gap(3.0)
                        .align(Align::Center)
                        .h(124.0),
                    ])
                    .gap(10.0)
                    .align(Align::End),
                ])
                .gap(14.0)
                .align(Align::Stretch),
            ],
        )
    }
}

fn build_shared_card(ui: &mut Ui, t: &Tokens, st: &mut FamilyState) -> El {
    let pfx = st.tag;
    let id = |s: &str| format!("{pfx}_{s}");
    // 3. Token-styled shared components: buttons, toggles, segmented, select, param_field, entry
    let mut sw_latch = Ranged::new(id("sw_latch"), &mut st.toggle_latch, 0.0..=1.0).steps(1);
    let mut sw_lamp = Ranged::new(id("sw_lamp"), &mut st.toggle_lamp, 0.0..=1.0).steps(1);
    let mut pf_val = Ranged::new(id("pf"), &mut st.param_hz, 20.0..=20000.0)
        .name("FREQ")
        .default(440.0)
        .unit(" Hz");
    let mut dv_val = Ranged::new(id("dv"), &mut st.mix_db, -24.0..=12.0)
        .name("TRIM")
        .default(0.0)
        .unit(" dB");
    let mut step_val = Ranged::new(id("step"), &mut st.oversample, 0.0..=1.0)
        .name("OS")
        .steps(2);

    let sel_opts = ["LP 12dB", "LP 24dB Ladder", "BP 12dB", "Notch 24dB"];
    let sel_resp = select(ui, t, &id("sel"), &mut st.sel, &sel_opts);
    let pf_resp = param_field(ui, t, &mut pf_val, |s| s.parse::<f64>().ok());
    let entry_resp = entry(
        ui,
        t,
        &id("entry"),
        &mut st.entry_text,
        &EntryOpts {
            placeholder: "Preset name".into(),
            ..EntryOpts::default()
        },
    );
    let swatches = row([
        Tone::Well,
        Tone::Field,
        Tone::Surface,
        Tone::Raised,
        Tone::Accent,
        Tone::Success,
        Tone::Warning,
        Tone::Danger,
    ]
    .map(|tone| swatch(t, t.tone(tone))))
    .gap(4.0)
    .align(Align::Center);

    panel(
        t,
        Tone::Surface,
        [
            section_head(t, "TOKEN CHROME · BUTTONS / TOGGLES / SELECT / ENTRY"),
            if t.family() == Family::Graphite {
                row([
                    button(ui, t, id("b1"), "Edit All Groups")
                        .label("Edit All")
                        .variant(Variant::Soft)
                        .el(),
                    button(ui, t, id("b2"), "A/B: Edit")
                        .label("A/B: Edit")
                        .variant(Variant::Outline)
                        .el(),
                    button(ui, t, id("b3"), "Apply")
                        .label("Loaded")
                        .variant(Variant::Solid)
                        .el(),
                    button(ui, t, id("b4"), "Undo")
                        .label("Undo")
                        .variant(Variant::Ghost)
                        .el(),
                ])
            } else {
                row([
                    button(ui, t, id("b1"), "Apply")
                        .label("APPLY")
                        .variant(Variant::Solid)
                        .el(),
                    button(ui, t, id("b2"), "Bypass")
                        .label("BYPASS")
                        .variant(Variant::Soft)
                        .el(),
                    button(ui, t, id("b3"), "Sync")
                        .label("SYNC")
                        .variant(Variant::Outline)
                        .el(),
                    button(ui, t, id("b4"), "Reset")
                        .label("RESET")
                        .variant(Variant::Ghost)
                        .el(),
                ])
            }
            .gap(6.0)
            .align(Align::Center),
            if t.family() == Family::Graphite {
                row([
                    toggle(ui, t, &mut sw_latch)
                        .label("S")
                        .style(ToggleStyle::latch(Tone::Accent))
                        .w(24.0)
                        .el(),
                    toggle(ui, t, &mut sw_lamp)
                        .label("M")
                        .style(ToggleStyle::latch(Tone::Accent))
                        .w(24.0)
                        .el(),
                    spacer(),
                    segmented(
                        ui,
                        t,
                        &id("seg"),
                        &mut st.seg,
                        &["Rack", "Signal Flow", "Report"],
                    )
                    .tabs()
                    .el(),
                ])
                .gap(6.0)
                .align(Align::Center)
            } else {
                row([
                    toggle(ui, t, &mut sw_latch)
                        .label("LINK")
                        .style(ToggleStyle::latch(Tone::Accent))
                        .w(54.0)
                        .el(),
                    toggle(ui, t, &mut sw_lamp)
                        .label("HQ")
                        .style(ToggleStyle::lamp(Tone::Success))
                        .w(42.0)
                        .el(),
                    spacer(),
                    segmented(ui, t, &id("seg"), &mut st.seg, &["LP12", "LP24", "BP12"]).el(),
                ])
                .gap(6.0)
                .align(Align::Center)
            },
            row([
                sel_resp.el.w(168.0),
                pf_resp.el.w(94.0),
                entry_resp.el.grow(1.0).basis(0.0),
            ])
            .gap(8.0)
            .align(Align::Center),
            row([
                drag_value(ui, t, &mut dv_val)
                    .labelled()
                    .el()
                    .grow(1.0)
                    .basis(0.0),
                stepped(ui, t, &mut step_val, &["1× OS", "2× OS", "4× OS"]).el(),
            ])
            .gap(8.0)
            .align(Align::Center),
            row([
                ink_text(t, "PALETTE", Type::Micro, Face::Head, t.tone(Tone::Dim)),
                spacer(),
                swatches,
            ])
            .align(Align::Center)
            .pad((0.0, 4.0)),
            block(0.0, 20.0),
        ],
    )
}

fn family_column(ui: &mut Ui, t: &Tokens, st: &mut FamilyState) -> El {
    let pfx = st.tag;
    let id = |s: &str| format!("{pfx}_{s}");

    // 1. Knobs: Unipolar, Bipolar, Modulated
    let mut k_uni = Ranged::new(id("k_uni"), &mut st.cutoff, 0.0..=100.0)
        .name("CUTOFF")
        .unit("%");
    let mut k_bi = Ranged::new(id("k_bi"), &mut st.pan, -100.0..=100.0)
        .name("PAN")
        .default(0.0)
        .unit("%");
    let mut k_mod = Ranged::new(id("k_mod"), &mut st.freq, 20.0..=1200.0)
        .name("FREQ")
        .unit(" Hz");

    let knobs_card = panel(
        t,
        Tone::Surface,
        [
            section_head(t, "KNOBS · UNIPOLAR / BIPOLAR / MODULATED"),
            row([
                knob(ui, t, &mut k_uni).el(),
                spacer(),
                knob(ui, t, &mut k_bi).el(),
                spacer(),
                knob(ui, t, &mut k_mod).modulation(0.38).el(),
            ])
            .align(Align::Center)
            .pad((8.0, 4.0)),
        ],
    );

    let sliders_card = build_sliders_card(ui, t, st);
    let shared_card = build_shared_card(ui, t, st);

    // Column container in its own family Canvas surface
    let family_badge = row([ink_text(
        t,
        st.title,
        Type::Body,
        Face::Brand,
        t.tone(Tone::Ink),
    )])
    .align(Align::Center);
    let chip_ink = if t.chrome.gradient_accent {
        t.tone(Tone::Ink)
    } else {
        t.tone(Tone::OnAccent)
    };
    let chip_fill: morf::prelude::Fill = if t.chrome.gradient_accent {
        let acc = t.tone(Tone::Accent);
        morf_kit::paint::box_fade(90.0, acc.mix(t.tone(Tone::Well), 0.56), acc)
    } else {
        t.tone(Tone::Accent).into()
    };
    let mut accent_chip = row([ink_text(
        t,
        if t.chrome.gradient_accent {
            "OBSIDIAN · 0PX"
        } else if t.radius.control == 0.0 {
            "FLAT · 0PX"
        } else {
            "STUDIO · PILL"
        },
        Type::Micro,
        Face::Mono,
        chip_ink,
    )])
    .pad((7.0, 2.0))
    .radius(t.chrome.button.radius)
    .fill(chip_fill);
    if t.chrome.gradient_accent {
        accent_chip = accent_chip.stroke(t.tone(Tone::Accent).with_alpha(0.85), 1.0);
    }

    col([
        row([
            col([
                family_badge,
                ink_text(t, st.subtitle, Type::Micro, Face::Body, t.tone(Tone::Dim)),
            ])
            .gap(2.0),
            spacer(),
            accent_chip,
        ])
        .align(Align::Center),
        rule(t),
        knobs_card,
        sliders_card,
        shared_card,
    ])
    .gap(10.0)
    .pad(14.0)
    .align(Align::Stretch)
    .radius(t.chrome.panel.radius)
    .fill(t.tone(Tone::Canvas))
    .stroke(t.tone(Tone::Hairline), 1.0)
    .grow(1.0)
    .basis(0.0)
}

fn data_strip(t: &Tokens, heat: &Heat, spans: &Arc<[Span]>, pts: &Arc<[(f32, f32)]>) -> El {
    let spectro_box = col([
        row([
            ink_text(
                t,
                "SPECTROGRAM · 256×96 BILINEAR · GHOST RAMP",
                Type::Micro,
                Face::Head,
                t.tone(Tone::Dim),
            ),
            spacer(),
            ink_text(
                t,
                "20 Hz — 20 kHz",
                Type::Micro,
                Face::Mono,
                t.tone(Tone::Dim),
            ),
        ]),
        row([heatmap(t, heat).ramp(heat_ramp_obsidian()).el()])
            .grow(1.0)
            .basis(0.0)
            .w(Len::Fill)
            .stroke(t.tone(Tone::Hairline), 1.0),
    ])
    .gap(4.0)
    .align(Align::Stretch)
    .grow(2.3)
    .basis(0.0);

    let wave_box = col([
        ink_text(
            t,
            "WAVEFORM · PEAK + RMS",
            Type::Micro,
            Face::Head,
            t.tone(Tone::Dim),
        ),
        row([waveform(t, Arc::clone(spans)).el()])
            .grow(1.0)
            .basis(0.0)
            .w(Len::Fill)
            .fill(t.tone(Tone::Well))
            .stroke(t.tone(Tone::Hairline), 1.0),
    ])
    .gap(4.0)
    .align(Align::Stretch)
    .grow(1.2)
    .basis(0.0);

    let curve_box = col([
        ink_text(
            t,
            "FILTER CURVE · 24 dB/OCT",
            Type::Micro,
            Face::Head,
            t.tone(Tone::Dim),
        ),
        row([curve_filled(t, Arc::clone(pts), Tone::Accent, 2.0, 0.28)])
            .grow(1.0)
            .basis(0.0)
            .w(Len::Fill)
            .fill(t.tone(Tone::Well))
            .stroke(t.tone(Tone::Hairline), 1.0),
    ])
    .gap(4.0)
    .align(Align::Stretch)
    .grow(1.1)
    .basis(0.0);

    let now = std::time::Instant::now();
    let l = Ballistics {
        floor: -60.0,
        shown: -8.5,
        hold: -2.8,
        held: now,
    };
    let r = Ballistics {
        floor: -60.0,
        shown: -11.2,
        hold: -4.2,
        held: now,
    };
    let eq_bars = [
        (0.84, t.tone(Tone::Accent)),
        (0.66, t.tone(Tone::Success)),
        (0.54, t.tone(Tone::Warning)),
        (0.38, t.tone(Tone::Danger)),
    ];
    let meter_box = col([
        ink_text(
            t,
            "STEREO + dB + BARS",
            Type::Micro,
            Face::Head,
            t.tone(Tone::Dim),
        ),
        row([
            stereo(t, l, r, false),
            db_scale(t, &[0, -6, -12, -24, -48], -60.0),
            bars(t, &eq_bars, Tone::Well).grow(1.0).basis(0.0),
        ])
        .gap(6.0)
        .align(Align::Stretch)
        .grow(1.0)
        .basis(0.0)
        .pad(4.0)
        .fill(t.tone(Tone::Well))
        .stroke(t.tone(Tone::Hairline), 1.0),
    ])
    .gap(4.0)
    .align(Align::Stretch)
    .w(170.0);

    panel(
        t,
        Tone::Surface,
        [row([spectro_box, wave_box, curve_box, meter_box])
            .gap(12.0)
            .align(Align::Stretch)
            .grow(1.0)
            .basis(0.0)],
    )
    .grow(1.0)
    .basis(0.0)
}

fn write_raw(path: &str, px: &morf::prelude::Pixmap) {
    let (pw, ph) = (px.width(), px.height());
    let mut bytes = Vec::with_capacity(8 + px.data().len());
    bytes.extend_from_slice(&pw.to_le_bytes());
    bytes.extend_from_slice(&ph.to_le_bytes());
    bytes.extend_from_slice(px.data());
    std::fs::write(path, bytes).expect("write raw rgba");
    println!("Rendered {pw}x{ph} -> {path}");
}

fn render_obsidian_zoom(out_raw: &str, hovered: bool, faces: &Faces) {
    let mut t = family_tokens(Family::Obsidian, faces);
    t.size.knob = 120.0;
    let mut val = 72.0f32;
    let mut bench = Bench::new((180.0, 200.0));
    let mut build = |ui: &mut Ui| {
        let mut k = Ranged::new("g_zoom", &mut val, 0.0..=100.0)
            .name("CUTOFF")
            .unit("%");
        col([knob(ui, &t, &mut k).modulation(0.18).el()])
            .center()
            .w(Len::Fill)
            .h(Len::Fill)
            .fill(t.tone(Tone::Canvas))
    };
    bench.frame(Default::default(), &mut build);
    if hovered {
        let r = bench.rect("g_zoom");
        bench.hover(centre(r), &mut build);
        for _ in 0..20 {
            bench.hover(centre(r), &mut build);
        }
    }
    write_raw(out_raw, &bench.render(3.0));
}

fn render_single_family(out_raw: &str, family: Family, faces: &Faces) {
    let t = family_tokens(family, faces);
    let mut st = match family {
        Family::Studio => FamilyState::new(
            "st",
            "STUDIO",
            "Graphite · Floating Wedge Arcs · Pill Chrome",
        ),
        Family::Graphite => FamilyState {
            vlevel: 50.0,
            fader_v: 83.3,
            cutoff: 83.3,
            ..FamilyState::new("gr", "GRAPHITE", "Achromatic Graphite · Flat 0px · Clean")
        },
        Family::Obsidian => FamilyState::new(
            "ob",
            "OBSIDIAN",
            "Hollow Donut · Conic & Linear Gradients · 0px",
        ),
    };
    let mut bench = Bench::new((490.0, 680.0));
    let mut build = |ui: &mut Ui| {
        col([family_column(ui, &t, &mut st)])
            .pad(14.0)
            .align(Align::Stretch)
            .w(Len::Fill)
            .h(Len::Fill)
            .fill(Color::from_hex(0x0B0C12))
    };
    bench.frame(Default::default(), &mut build);
    write_raw(out_raw, &bench.render(2.0));
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let assets = kit_assets_dir();
    let faces = studio_faces(&assets);
    if args.len() == 2 && args[0].starts_with("--") {
        match args[0].as_str() {
            "--obsidian-idle" => return render_obsidian_zoom(&args[1], false, &faces),
            "--obsidian-hover" => return render_obsidian_zoom(&args[1], true, &faces),
            "--studio-family" => return render_single_family(&args[1], Family::Studio, &faces),
            "--graphite-family" => return render_single_family(&args[1], Family::Graphite, &faces),
            other => panic!("unknown flag {other}"),
        }
    }
    let out_raw = args.first().expect("pass output raw path");

    let t_studio = family_tokens(Family::Studio, &faces);
    let t_graphite = family_tokens(Family::Graphite, &faces);
    let t_obsidian = family_tokens(Family::Obsidian, &faces);

    let mut st_studio = FamilyState::new(
        "st",
        "STUDIO",
        "Graphite · Floating Wedge Arcs · Pill Chrome",
    );
    let mut st_graphite = FamilyState {
        vlevel: 50.0,
        fader_v: 83.3,
        cutoff: 83.3,
        ..FamilyState::new("gr", "GRAPHITE", "Achromatic Graphite · Flat 0px · Clean")
    };
    let mut st_obsidian = FamilyState::new(
        "ob",
        "OBSIDIAN",
        "Hollow Donut · Conic & Linear Gradients · 0px",
    );

    let heat = make_spectrogram();
    let spans = make_waveform();
    let pts = make_filter_curve();

    let (w, h) = (1380.0_f32, 852.0_f32);
    let mut bench = Bench::new((w, h));
    let mut build = |ui: &mut Ui| {
        let header = row([
            ink_text(
                &t_obsidian,
                "MORF KIT v2",
                Type::Title,
                Face::Brand,
                t_obsidian.tone(Tone::Ink),
            ),
            ink_text(
                &t_obsidian,
                "DESIGN SYSTEM SHOWCASE",
                Type::Label,
                Face::Head,
                t_obsidian.tone(Tone::Accent),
            ),
            spacer(),
            ink_text(
                &t_obsidian,
                "3 STUDIO FAMILIES · UNIFIED POLARITY + MODULATION · TOKEN CHROME · BILINEAR SPECTROGRAM",
                Type::Micro,
                Face::Mono,
                t_obsidian.tone(Tone::Dim),
            ),
        ])
        .gap(12.0)
        .align(Align::Center)
        .justify(Justify::Start)
        .h(26.0);

        let families = row([
            family_column(ui, &t_studio, &mut st_studio),
            family_column(ui, &t_graphite, &mut st_graphite),
            family_column(ui, &t_obsidian, &mut st_obsidian),
        ])
        .gap(14.0)
        .align(Align::Stretch);

        col([
            header,
            families,
            data_strip(&t_obsidian, &heat, &spans, &pts),
        ])
        .pad(20.0)
        .align(Align::Stretch)
        .w(Len::Fill)
        .h(Len::Fill)
        .fill(Color::from_hex(0x0B0C12))
    };

    // Frame 1: lay out, then click Obsidian's select trigger so its dropdown popup opens cleanly!
    bench.frame(Default::default(), &mut build);
    let ob_sel = bench.rect("ob_sel");
    bench.click(centre(ob_sel), &mut build);
    bench.frame(Default::default(), &mut build);

    let popup = bench.rect("ob_sel:menu");
    assert!(
        popup.w >= ob_sel.w - 0.5 && popup.w < w * 0.5,
        "showcase popup width check failed: popup={popup:?}, trigger={ob_sel:?}"
    );
    println!(
        "Opened Obsidian select: trigger=({:.1}x{:.1}) popup=({:.1}x{:.1} at {:.1},{:.1})",
        ob_sel.w, ob_sel.h, popup.w, popup.h, popup.x, popup.y
    );

    write_raw(out_raw, &bench.render(2.0));
}

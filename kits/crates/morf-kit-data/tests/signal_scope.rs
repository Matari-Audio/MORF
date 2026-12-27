//! Every look of the shared scope on both renderers: each draws the same scene by its own route, and
//! the pictures must agree. `SCOPE_DUMP=<folder>` also writes them there as `.ppm`.
#![cfg(target_os = "linux")]

use std::time::Instant;

use moose_morf::GpuSceneEncoder;
use morf::prelude::{Color, El, Input, Size, Ui, stack};
use morf::raw::{Pixmap, SoftwareRenderer};
use morf_hal_native::{
    AtlasTextureDesc, AtlasTextureId, FrameDamage, GpuActiveBackend, GpuFrame, GpuPresenter,
    ramp_atlas_uploads,
};
use morf_kit::{Tokens, Tone};
use morf_kit_data::signal_scope::{Glow, Line, Look, SignalScope, shade};
use morf_kit_data::trace::{Shape, Sound, Trace, View};

const SIZE: (f32, f32) = (640.0, 200.0);
const RATE: f64 = 48_000.0;

/// A plucked note with an edge, `turn` further in phase.
fn sound(seconds: f64, turn: f64) -> Vec<f32> {
    (0..(seconds * RATE) as usize)
        .map(|i| {
            let t = i as f64 / RATE;
            let beat = (t * 4.0).fract();
            let phase = std::f64::consts::TAU * 110.0 * t + turn;
            let tone = phase.sin() + 0.4 * (3.0 * phase).sin() + 0.2 * (7.0 * phase).cos();
            (0.6 * tone * (-6.0 * beat).exp()) as f32
        })
        .collect()
}

fn traces(seconds: f64, columns: usize) -> (View, Trace, Trace) {
    shaped(seconds, columns, Shape::Wave)
}

fn shaped(seconds: f64, columns: usize, shape: Shape) -> (View, Trace, Trace) {
    let (before, after) = (sound(1.0, 0.0), sound(1.0, 0.7));
    let view = View::new(0.55 * RATE, seconds * RATE, columns);
    let read = |samples: &[f32]| {
        let mut trace = Trace::default();
        trace.shape(Sound::samples(samples, 0), &view, shape, RATE);
        trace
    };
    (view, read(&before), read(&after))
}

/// All pictures of the test at `scale`.
fn pictures(t: &Tokens, scale: f32) -> Vec<(String, El)> {
    let ink = t.tone(Tone::Accent);
    let mut out = Vec::new();
    for (name, look) in [
        ("clean", Look::CLEAN),
        ("line", Look::LINE),
        ("studio", Look::STUDIO),
        (
            "glow",
            Look {
                glow: Glow::Both,
                ..Look::CLEAN
            },
        ),
        ("phosphor", Look::PHOSPHOR),
        ("bars", Look::BARS),
    ] {
        // The shader is the same at every scale but for its lengths: two looks show those.
        if scale > 1.0 && !["clean", "glow"].contains(&name) {
            continue;
        }
        for ms in [3.0, 40.0, 500.0] {
            let columns = SignalScope::columns(&look, SIZE.0, scale);
            let (view, trace, _) = traces(ms / 1_000.0, columns);
            let scope = SignalScope::new("one", view, look).line(Line::new(&trace, ink));
            out.push((format!("{name}-{ms}ms"), scope.el()));
        }
    }
    for ms in [3.0, 40.0, 500.0] {
        let columns = SignalScope::columns(&Look::CLEAN, SIZE.0, scale);
        let (view, before, after) = traces(ms / 1_000.0, columns);
        let scope = SignalScope::new("one", view, Look::CLEAN).before_after(t, &before, &after);
        out.push((format!("change-{ms}ms"), scope.el()));
    }
    let columns = SignalScope::columns(&Look::CLEAN, SIZE.0, scale);
    for (name, shape) in [("level", Shape::Level), ("body", Shape::Body)] {
        for ms in [40.0, 900.0] {
            let (view, before, after) = shaped(ms / 1_000.0, columns, shape);
            let one = SignalScope::new("one", view, Look::STUDIO)
                .shape(shape)
                .line(Line::new(&after, ink));
            out.push((format!("{name}-{ms}ms"), one.el()));
            let two = SignalScope::new("one", view, Look::CLEAN)
                .shape(shape)
                .before_after(t, &before, &after);
            out.push((format!("{name}-change-{ms}ms"), two.el()));
        }
    }
    {
        let (view, _, after) = shaped(0.9, columns, Shape::Body);
        let phosphor = SignalScope::new("one", view, Look::PHOSPHOR)
            .shape(Shape::Body)
            .line(Line::new(&after, ink));
        out.push(("body-phosphor-900ms".to_owned(), phosphor.el()));
    }
    for (ms, name) in [(1.0, "stems"), (400.0, "bars")] {
        let look = Look::SAMPLES.fit(SIZE.0, ms * 48.0);
        let count = SignalScope::columns(&look, SIZE.0, scale);
        let (view, trace, _) = traces(ms / 1_000.0, count);
        let scope = SignalScope::new("one", view, look).line(Line::new(&trace, ink));
        out.push((format!("samples-{name}"), scope.el()));
    }
    let (view, trace, other) = traces(0.4, columns);
    let halves: Vec<f32> = (0..view.len())
        .map(|i| {
            if i * 2 < view.len() {
                shade(1, 3)
            } else {
                -1.0
            }
        })
        .collect();
    let mut turned = SignalScope::new("one", view, Look::STUDIO).before_after(t, &other, &trace);
    turned.lines[1].tint = Some(&halves);
    turned.upright = true;
    let colors = [ink, t.tone(Tone::Warning), ink];
    out.push(("upright-palette".to_owned(), turned.palette(&colors).el()));
    let place: Vec<f32> = (0..view.len())
        .map(|i| i as f32 / view.len() as f32)
        .collect();
    let line = Line {
        tint: Some(&place),
        ..Line::new(&trace, ink)
    };
    let stops = [
        (0.0, t.tone(Tone::Danger)),
        (0.5, t.tone(Tone::Success)),
        (1.0, ink),
    ];
    let scope = SignalScope::new("one", view, Look::CLEAN)
        .line(line)
        .tint(stops);
    out.push(("colour-400ms".to_owned(), scope.el()));
    out
}

fn dump(name: &str, w: u32, h: u32, rgb: impl Iterator<Item = [u8; 3]>) {
    if let Some(to) = std::env::var_os("SCOPE_DUMP") {
        let mut file = format!("P6 {w} {h} 255\n").into_bytes();
        file.extend(rgb.flatten());
        std::fs::write(std::path::Path::new(&to).join(format!("{name}.ppm")), file)
            .expect("the dump folder is there");
    }
}

#[test]
fn every_look_is_the_same_on_both_renderers() {
    let mut p = GpuPresenter::probe();
    let gpu = p.capabilities().backend == GpuActiveBackend::Vulkan;
    assert!(
        gpu || std::env::var_os("MORF_REQUIRE_GPU").is_none(),
        "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
    );
    for desc in [
        AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP),
        AtlasTextureDesc::shader_data(AtlasTextureId::SHADER_DATA, 1024),
    ] {
        if gpu {
            p.register_atlas(desc).expect("atlas");
        }
    }
    let t = Tokens::default();
    let ground = t
        .tone(Tone::Ink)
        .mix(Color::oklcha(0.0, 0.0, 0.0, 1.0), 0.9);
    let clear = ground.to_linear_rgba().to_array();
    let mut ui = Ui::default();
    let mut enc = GpuSceneEncoder::new();
    let mut ramps = Vec::new();
    let mut wrong = Vec::new();
    for scale in [1.0_f32, 2.0] {
        let (w, h) = ((SIZE.0 * scale) as u32, (SIZE.1 * scale) as u32);
        for (name, el) in pictures(&t, scale) {
            let name = format!("{name}@{scale}x");
            ui.frame(
                stack([el]),
                Some(Size::new(SIZE.0, SIZE.1)),
                Input::default(),
                0.016,
            )
            .expect("frame");
            let mut cpu = SoftwareRenderer::new(w, h);
            cpu.set_clear_color(ground);
            let mut picture = Pixmap::new(w, h);
            let start = Instant::now();
            cpu.render_scene_scaled(ui.scene(), scale, &mut picture);
            let cpu_time = start.elapsed();
            let oracle = picture.data().as_chunks::<4>().0;
            dump(&name, w, h, oracle.iter().map(|c| [c[0], c[1], c[2]]));
            let back = ground.to_srgb_rgba8();
            let drawn = oracle.iter().filter(|c| c[..3] != back[..3]).count();
            assert!(drawn > w as usize, "{name}: {drawn} px drawn");
            if !gpu {
                // silent-skip-ok: no Vulkan 1.3 adapter here; MORF_REQUIRE_GPU=1 makes it a failure.
                eprintln!("{name}: CPU {cpu_time:?}, no GPU to compare with");
                continue;
            }

            let start = Instant::now();
            enc.encode(ui.scene(), scale, [w, h], Some(clear));
            assert!(enc.is_complete(), "{name}: {:?}", enc.fallback());
            let mut uploads =
                ramp_atlas_uploads(enc.ramp_atlas_mut(), AtlasTextureId::COLOR_RAMP, &mut ramps);
            uploads.extend(enc.data().uploads(AtlasTextureId::SHADER_DATA));
            let frame = GpuFrame {
                damage: FrameDamage::Full,
                prims: enc.prims(),
                styles: enc.styles(),
                atlas_uploads: &uploads,
                viewport: [w, h],
                clear_color: Some(clear),
                shaders: enc.shaders(),
            };
            assert!(p.submit_frame(&frame).expect("frame").hardware_dispatched);
            drop(uploads);
            enc.data_mut().sent();
            let got = p
                .vulkan_device_mut()
                .expect("vk")
                .read_target_linear()
                .expect("readback");
            let gpu_time = start.elapsed();
            let (mut worst, mut off, mut sum) = (0_u8, 0_usize, 0_u64);
            for (g, c) in got.iter().zip(oracle) {
                let g = [g[0], g[1], g[2]].map(morf::theme::oklch::linear_to_srgb_u8);
                let e = g.iter().zip(c).map(|(a, b)| a.abs_diff(*b)).max();
                let e = e.unwrap_or(0);
                worst = worst.max(e);
                off += usize::from(e > 3);
                sum += u64::from(e);
            }
            let mean = sum as f64 / got.len() as f64;
            eprintln!(
                "{name}: CPU {cpu_time:?}, GPU with readback {gpu_time:?}, worst {worst}, mean {mean:.3}, {off} px off"
            );
            // The GPU reads the data with 1/256 of its neighbours, so a steep edge may differ a
            // little. A gap in a line differs by the whole ink.
            if mean >= 0.5 || worst > 40 || off * 1_000 > got.len() {
                wrong.push(format!(
                    "{name}: mean {mean}, {off} px off by up to {worst}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The picture against the samples: along a line, the ink is where the sound is.
#[test]
fn the_line_is_where_the_sound_is() {
    let t = Tokens::default();
    let samples = sound(1.0, 0.0);
    let columns = SIZE.0 as usize;
    let (view, trace, _) = traces(0.04, columns);
    let scope =
        SignalScope::new("one", view, Look::LINE).line(Line::new(&trace, t.tone(Tone::Accent)));
    for scale in [1.0_f32, 2.0] {
        let mut ui = Ui::default();
        ui.frame(
            stack([scope.el()]),
            Some(Size::new(SIZE.0, SIZE.1)),
            Input::default(),
            0.016,
        )
        .expect("frame");
        let (w, h) = ((SIZE.0 * scale) as u32, (SIZE.1 * scale) as u32);
        let mut cpu = SoftwareRenderer::new(w, h);
        cpu.set_clear_color(Color::oklcha(0.0, 0.0, 0.0, 1.0));
        let mut picture = Pixmap::new(w, h);
        cpu.render_scene_scaled(ui.scene(), scale, &mut picture);
        for x in 0..w {
            let ink = |y: u32| f32::from(picture.pixel(x, y)[2]);
            let sum: f32 = (0..h).map(ink).sum();
            let middle = (0..h).map(|y| ink(y) * (y as f32 + 0.5)).sum::<f32>() / sum;
            let at = view.start() + (f64::from(x) + 0.5) / f64::from(w) * 0.04 * RATE;
            let half = 0.5 * h as f32;
            let want = half - samples[at.round() as usize] * half * scope.reach;
            assert!(
                (middle - want).abs() < 3.0 * scale,
                "{scale}x, column {x}: ink at {middle}, sound at {want}"
            );
        }
    }
}

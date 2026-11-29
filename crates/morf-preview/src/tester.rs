//! Automated gallery traversal over the real owned window / GPU path.
use super::*;
use morf_baseview::baseview::dpi::{LogicalSize, PhysicalSize};
use serde_json::{Value, json};
use std::fs::{self, File};
use std::io::Write;

const SIZES: [(u32, u32); 3] = [(1000, 680), (700, 900), (1280, 400)];
const STEPS: usize = 5;

pub(super) struct Tester {
    directory: PathBuf,
    journal: File,
    case: usize,
    step: usize,
    started: bool,
    deadline: Instant,
    presented: usize,
    capture: bool,
    waiting_capture: bool,
    error: Option<String>,
    resize_grace_until: Instant,
}

impl Tester {
    pub fn new() -> Result<Self, String> {
        let directory = std::env::var_os("MORF_TEST_RESULTS")
            .map_or_else(|| PathBuf::from("ui-results"), PathBuf::from);
        fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
        let journal = File::create(directory.join("events.jsonl")).map_err(|e| e.to_string())?;
        let mut tester = Self {
            directory,
            journal,
            case: 0,
            step: 0,
            started: false,
            deadline: Instant::now() + Duration::from_secs(60),
            presented: 0,
            capture: std::env::var_os("MORF_TEST_CAPTURE").is_some_and(|v| v == "1"),
            waiting_capture: false,
            error: None,
            resize_grace_until: Instant::now(),
        };
        tester.record(&json!({"event":"run_begin", "schema":1,
            "os":std::env::consts::OS, "arch":std::env::consts::ARCH,
            "revision":option_env!("MORF_BUILD_REVISION").unwrap_or("unknown"),
            "backend":std::env::var("WGPU_BACKEND").unwrap_or_default(),
            "scenes":scenes::all().iter().map(|s| s.name()).collect::<Vec<_>>(),
            "variants_per_scene":SIZES.len()*2, "steps_per_case":STEPS}))?;
        Ok(tester)
    }

    pub fn waiting_capture(&self) -> bool {
        self.waiting_capture
    }

    fn record(&mut self, value: &Value) -> Result<(), String> {
        serde_json::to_writer(&mut self.journal, value).map_err(|e| e.to_string())?;
        writeln!(self.journal).map_err(|e| e.to_string())?;
        // Keep the last stage through a native fault; exclude this from timings.
        self.journal.sync_data().map_err(|e| e.to_string())
    }

    fn fail(&mut self, cx: &WindowContext, error: String) {
        let _ = self.record(&json!({"event":"failed", "case":self.case,
            "step":self.step,"message":error}));
        eprintln!("MORF tester failed: {error}");
        self.error = Some(error);
        cx.request_close();
    }

    pub fn draw(&mut self, app: &mut App, cx: &WindowContext) {
        if let Err(error) = self.frame(app, cx) {
            self.fail(cx, error);
        } else {
            // Active traversal follows the native redraw path without a frame
            // cap. Screenshot acknowledgement is IPC polling and draws nothing.
            if self.waiting_capture {
                app.repaint_at = Some(Instant::now() + Duration::from_millis(25));
            } else {
                cx.request_redraw();
            }
        }
    }

    fn frame(&mut self, app: &mut App, cx: &WindowContext) -> Result<(), String> {
        let expected = app.scenes.len() * SIZES.len() * 2;
        if self.case == expected {
            cx.request_close();
            return Ok(());
        }
        if Instant::now() > self.deadline {
            return Err(format!(
                "case {} step {} did not complete before its deadline; actual {:?}",
                self.case,
                self.step,
                cx.size().physical
            ));
        }
        // CPU-first startup belongs outside the GPU gallery's qualified cases.
        // Every recorded scene/size/input step must use the requested renderer.
        if self.case == 0
            && !self.started
            && std::env::var("MORF_TEST_RENDERER").as_deref() == Ok("gpu")
        {
            let gpu = app.gpu.as_mut().ok_or("native window is required")?;
            gpu.update();
            if gpu.rendering_mode() != "gpu" {
                if let Some(error) = gpu.gpu_error() {
                    return Err(format!("required gallery GPU unavailable: {error}"));
                }
                let size = gpu.size();
                let scale = gpu.scale_factor();
                app.replay(size, scale);
                let _ = app.draw()?;
                return Ok(());
            }
        }
        let scene_index = self.case / (SIZES.len() * 2);
        let variant = self.case % (SIZES.len() * 2);
        let size = SIZES[variant / 2];
        if !self.started {
            app.cancel();
            app.ui.blur();
            app.selected = scene_index;
            app.light = variant % 2 == 1;
            app.frames = variant / 2 == 2;
            app.pan = Point::new(0., 0.);
            let gpu = app
                .gpu
                .as_ref()
                .ok_or("native GPU initialization is required")?;
            gpu.set_title("MORF tester");
            let logical = LogicalSize::new(f64::from(size.0), f64::from(size.1));
            cx.resize(logical)
                .map_err(|e| format!("resize to {logical:?}: {e}"))?;
            self.resize_grace_until = Instant::now() + Duration::from_millis(150);
            self.deadline = Instant::now() + Duration::from_secs(60);
            self.presented = 0;
            self.started = true;
            let requested = SIZES[variant / 2];
            self.record(&json!({"event":"case_begin", "case":self.case,
                "scene":app.scenes[scene_index].name(), "light":app.light,
                "requested_logical_size":[requested.0,requested.1], "logical_size":[logical.width,logical.height], "overlay":app.frames,
                "rendering_mode":gpu.rendering_mode(), "gpu_error":gpu.gpu_error(),
                "gpu":gpu.diagnostics().map(ToString::to_string)}))?;
            return Ok(());
        }
        if self.waiting_capture {
            let ack = self.directory.join(format!("capture-{}.ack", self.case));
            if !ack.is_file() {
                return Ok(());
            }
            fs::remove_file(ack).map_err(|e| e.to_string())?;
            self.waiting_capture = false;
            return self.complete_case();
        }
        let gpu = app.gpu.as_mut().ok_or("window GPU disappeared")?;
        let window_size = cx.size();
        let scale = window_size.scale_factor;
        let actual = window_size.physical;
        // Allow an asynchronous configure to arrive. A compositor may
        // constrain it; after the grace period use the actual size, which
        // is recorded for every frame along with its current scale.
        let wanted: PhysicalSize<u32> =
            LogicalSize::new(f64::from(size.0), f64::from(size.1)).to_physical(scale);
        if actual.width == 0
            || actual.height == 0
            || (actual != wanted && Instant::now() < self.resize_grace_until)
        {
            return Ok(());
        }
        gpu.try_resize(actual.width, actual.height)?;
        let physical = (actual.width, actual.height);
        let target = app.ui.scene().and_then(|scene| {
            let stage = scene.surface("stage")?.frame;
            scene
                .surfaces()
                .find(|s| s.focusable && !s.disabled && s.frame.x >= stage.x)
                .map(|s| {
                    (
                        s.key.to_string(),
                        Point::new(
                            s.frame.x + s.frame.size.width / 2.,
                            s.frame.y + s.frame.size.height / 2.,
                        ),
                    )
                })
        });
        if let Some((_, point)) = &target {
            let point = Point::new(
                (point.x + if self.step == 2 { 12. } else { 0. }) * scale,
                point.y * scale,
            );
            app.queue(
                Some(Some(point)),
                Some((Button::Primary, self.step == 1 || self.step == 2)),
            );
        }
        if self.step == 3 {
            app.wheel = Vec2::new(0., 24.);
            app.keys.push(KeyPress {
                key: morf::prelude::Key::Tab,
                mods: Mods::default(),
            });
            app.text.push_str("MORF");
            app.typed = Some('A');
        }
        app.frame_error = None;
        self.record(&json!({"event":"frame_begin", "case":self.case,
            "step":self.step,"target":target.as_ref().map(|t| &t.0)}))?;
        let start = Instant::now();
        app.replay(physical, scale);
        let resolve_ms = start.elapsed().as_secs_f64() * 1000.;
        if let Some(error) = app.frame_error.take() {
            return Err(error);
        }
        let start = Instant::now();
        let stats = app.draw()?;
        let submit_ms = start.elapsed().as_secs_f64() * 1000.;
        let current = app.gpu.as_ref().is_some_and(Gpu::frame_was_current);
        if stats.is_none() && !current {
            return Ok(());
        }
        self.presented += usize::from(stats.is_some());
        let scene = app.ui.scene().ok_or("frame resolved no scene")?;
        if scene.paint.len() <= 3 {
            return Err("gallery scene painted no specimen".into());
        }
        self.record(&json!({"event":"frame", "case":self.case, "step":self.step,
            "resolve_ms":resolve_ms,"submit_ms":submit_ms,"presented":stats.is_some(),
            "rendering_mode":app.gpu.as_ref().map(Gpu::rendering_mode),
            "current":current,"physical_size":[physical.0,physical.1],"scale":scale,
            "paint_items":scene.paint.len(),"surfaces":scene.surfaces().count(),
            "rendered_pixels":stats.map(|s|s.rendered_pixels),
            "texture_allocations":stats.map(|s|s.texture_allocations),
            "resident_texture_bytes":stats.map(|s|s.resident_texture_bytes),
            "peak_texture_bytes":stats.map(|s|s.peak_texture_bytes),
            "effect_draws":stats.map(|s|s.effect_draws)}))?;
        let stage = scene.surface("stage").map(|surface| surface.frame);
        app.publish();
        self.step += 1;
        if self.step == STEPS {
            if self.presented == 0 {
                return Err("case never submitted a frame to its native surface".into());
            }
            if self.capture {
                let stage = stage.ok_or("missing specimen stage")?;
                let request = json!({"case":self.case,"scene":app.scenes[scene_index].name(),
                    "stage":[stage.x*scale,stage.y*scale,stage.size.width*scale,stage.size.height*scale]});
                let pending = self.directory.join(format!("capture-{}.tmp", self.case));
                fs::write(
                    &pending,
                    serde_json::to_vec(&request).map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())?;
                fs::rename(
                    pending,
                    self.directory.join(format!("capture-{}.json", self.case)),
                )
                .map_err(|e| e.to_string())?;
                self.waiting_capture = true;
            } else {
                self.complete_case()?;
            }
        }
        Ok(())
    }

    fn complete_case(&mut self) -> Result<(), String> {
        self.record(&json!({"event":"case_end","case":self.case,"presented":self.presented}))?;
        self.case += 1;
        self.step = 0;
        self.started = false;
        Ok(())
    }

    pub fn finish(&mut self) -> Result<(), String> {
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        let expected = scenes::all().len() * SIZES.len() * 2;
        if self.case != expected {
            return Err(format!(
                "only {} of {expected} gallery cases completed",
                self.case
            ));
        }
        self.record(&json!({"event":"run_end","completed":self.case,"expected":expected}))
    }
}

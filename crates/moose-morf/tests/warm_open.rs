//! A slow driver must not hold the host's thread: the editor opens, draws on the CPU and closes while
//! a worker builds the pipelines, then moves to the GPU once.
#![cfg(all(target_os = "linux", feature = "vulkan-ffi"))]

use std::time::{Duration, Instant};

use moose_morf::editor::GpuActiveBackend;
use moose_morf::{MorfEditor, ParentWindow};
use morf::host::View;
use morf::prelude::block;
use morf::{El, Ui};
use morf_hal_native::CoreWarm;

struct Plain;
impl View for Plain {
    fn build(&mut self, _ui: &mut Ui) -> El {
        block(200.0, 120.0)
    }
}

fn open() -> MorfEditor<Plain> {
    MorfEditor::open(ParentWindow::X11(0), 400, 240, 1.0, "Warm", Plain).expect("open")
}

#[test]
fn a_slow_driver_never_holds_the_host_thread() {
    // anti-slop:allow-silent-return needs a live DISPLAY (run under xvfb-run)
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    let delay = Duration::from_secs(10);
    CoreWarm::set_test_delay(delay);

    let started = Instant::now();
    let mut closed_early = open();
    if closed_early.gpu_backend() != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan adapter"
        );
        // silent-skip-ok: no Vulkan adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        return;
    }
    closed_early.set_visible(true);
    closed_early.tick(0.0).expect("first frame");
    eprintln!("first picture after {:?}", started.elapsed());
    let closing = Instant::now();
    closed_early.close();
    eprintln!("closed in {:?}", closing.elapsed());
    assert!(
        started.elapsed() < delay,
        "opening, drawing and closing must not wait for the driver"
    );

    // The second editor joins the build that the first one started.
    let mut ed = open();
    let compute = ed.compute_handle();
    assert!(!compute.is_available());
    ed.set_visible(true);
    let (mut slowest, mut cpu_frames) = (Duration::ZERO, 0u32);
    while !ed.gpu_surface_attached() {
        assert!(started.elapsed() < delay * 3, "the GPU never took over");
        let frame = Instant::now();
        ed.tick(1.0 / 60.0).expect("tick");
        if !ed.gpu_surface_attached() {
            slowest = slowest.max(frame.elapsed());
            cpu_frames += 1;
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    assert_eq!(compute.is_available(), compute.capability().supported);
    assert!(started.elapsed() >= delay, "the build cannot end early");
    assert!(
        cpu_frames > 0 && slowest < Duration::from_millis(300),
        "slowest {slowest:?}"
    );

    for _ in 0..10 {
        ed.tick(1.0 / 60.0).expect("GPU tick");
        assert!(ed.gpu_surface_attached(), "the surface attaches once");
        std::thread::sleep(Duration::from_millis(8));
    }
    assert!(ed.last_gpu_receipt().is_some_and(|r| r.hardware_dispatched));
    assert_eq!(ed.fallback_counts().total(), 0, "warming is not a failure");
    eprintln!("slowest CPU frame {slowest:?} of {cpu_frames}");
    ed.close();
}

const EXIT_AFTER_MS: &str = "MORF_TEST_EXIT_AFTER_MS";

/// A host can quit at any moment of the build. Each run starts a cold build and ends the process at a
/// different point of it.
#[test]
fn the_host_can_quit_while_the_driver_compiles() {
    // anti-slop:allow-silent-return needs a live DISPLAY (run under xvfb-run)
    if std::env::var_os("DISPLAY").is_none() {
        return;
    }
    if let Some(ms) = std::env::var(EXIT_AFTER_MS)
        .ok()
        .and_then(|v| v.parse().ok())
    {
        let _ed = open();
        std::thread::sleep(Duration::from_millis(ms));
        std::process::exit(0);
    }
    let me = std::env::current_exe().expect("own path");
    for ms in (0..400).step_by(20) {
        let run = std::process::Command::new(&me)
            .args(["--exact", "the_host_can_quit_while_the_driver_compiles"])
            .env(EXIT_AFTER_MS, ms.to_string())
            .env("MORF_PIPELINE_CACHE_DIR", "")
            .env("MESA_SHADER_CACHE_DISABLE", "true")
            .output()
            .expect("run");
        assert!(
            run.status.success(),
            "quitting {ms} ms after the open: {}\n{}",
            run.status,
            String::from_utf8_lossy(&run.stderr)
        );
    }
}

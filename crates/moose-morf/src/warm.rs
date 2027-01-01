//! Builds the GPU pipelines away from the thread that the host waits for.

use std::panic::AssertUnwindSafe;
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError, channel};
use std::time::{Duration, Instant};

use morf_hal_native::GpuPresenter;
use morf_os::native_window::WakeHandle;

use crate::diagnostics;

/// How long an opening editor waits for the pipelines. Cached ones load in a few milliseconds, so
/// most opens go straight to the GPU; past this, the CPU draws until they are ready.
pub(crate) const OPEN_WAIT: Duration = Duration::from_millis(100);

/// Pipelines still being built. The worker owns everything it uses, so dropping this never waits.
#[derive(Debug)]
pub(crate) struct Warming(Receiver<()>);

impl Warming {
    /// Starts building the pipelines of `gpu`, and calls `wake` at the end. Returns `None` if they
    /// are ready within `wait`, or if no worker can run and the frame must build them.
    pub(crate) fn start(gpu: &GpuPresenter, wake: WakeHandle, wait: Duration) -> Option<Self> {
        let warmer = gpu.core_warmer()?;
        // The driver cannot be interrupted, so the worker may outlive the editor and the plugin.
        if !moose_core::tasks::pin_module_for_shared_workers() {
            return None;
        }
        let (building, built) = channel::<()>();
        std::thread::Builder::new()
            .name("morf-gpu-warm".into())
            .spawn(move || {
                let started = Instant::now();
                let result = std::panic::catch_unwind(AssertUnwindSafe(warmer));
                let ms = started.elapsed().as_millis();
                match result {
                    Ok(Ok(())) => {
                        diagnostics::log_event("info", "gpu.pipelines_ready", &format!("{ms} ms"));
                    }
                    Ok(Err(err)) => diagnostics::log_event(
                        "warn",
                        "gpu.pipelines_failed",
                        &format!("{err} after {ms} ms"),
                    ),
                    Err(_) => diagnostics::log_event(
                        "error",
                        "gpu.pipelines_failed",
                        &format!("panic after {ms} ms"),
                    ),
                }
                drop(building);
                wake.wake();
            })
            .ok()?;
        match built.recv_timeout(wait) {
            Err(RecvTimeoutError::Timeout) => Some(Self(built)),
            Ok(()) | Err(RecvTimeoutError::Disconnected) => None,
        }
    }

    /// Whether the worker has ended.
    pub(crate) fn is_finished(&self) -> bool {
        matches!(self.0.try_recv(), Err(TryRecvError::Disconnected))
    }
}

#![forbid(unsafe_code)]
//! Host-safe DAW callback panic containment (`catch_unwind`).

use std::{fmt, panic::UnwindSafe};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanicReport {
    pub context: &'static str,
    pub message: String,
}

impl fmt::Display for PanicReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "DAW callback panic in '{}': {}",
            self.context, self.message
        )
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CallbackGuard {
    pub panic_count: u64,
    pub last_panic: Option<PanicReport>,
}

impl CallbackGuard {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            panic_count: 0,
            last_panic: None,
        }
    }

    pub fn run_or<T>(
        &mut self,
        context: &'static str,
        fallback: T,
        f: impl FnOnce() -> T + UnwindSafe,
    ) -> T {
        moose_core::diagnostics::capture_panic_boundary_with(context, fallback, f, |msg| {
            self.panic_count = self.panic_count.saturating_add(1);
            self.last_panic = Some(PanicReport {
                context,
                message: msg.to_owned(),
            });
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_guard_caught_panic_records_to_diagnostics_session() {
        let _diag_lock = crate::editor::DIAG_SESSION_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        use moose_core::diagnostics::{
            ReportKind, SessionGuard, SessionInfo, take_pending_crash_reports_in,
            with_active_session,
        };
        use std::sync::atomic::{AtomicU64, Ordering};

        static NONCE: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "moose-morf-guard-panic-{}-{}",
            std::process::id(),
            NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp diag dir");
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());

        let plugin_id = "com.matari.test.callback_guard_panic";
        let session_guard = SessionGuard::begin_in(
            &dir,
            SessionInfo {
                plugin_id: plugin_id.to_owned(),
                plugin_name: "GuardTest".to_owned(),
                plugin_version: "0.1.0".to_owned(),
                git_sha: "0000000".to_owned(),
                format: moose_core::HostFormat::Standalone,
                host_name: "TestHost".to_owned(),
            },
        );
        let handle = session_guard.handle();

        let mut guard = CallbackGuard::new();
        let out = with_active_session(&handle, || {
            guard.run_or("ui.test_callback", 42u32, || {
                panic!("simulated UI callback boom");
            })
        });
        assert_eq!(out, 42);
        assert_eq!(guard.panic_count, 1);
        assert_eq!(
            guard.last_panic.as_ref().map(|p| p.message.as_str()),
            Some("simulated UI callback boom")
        );

        let reports = take_pending_crash_reports_in(&dir, plugin_id);
        let panic_report = reports
            .iter()
            .find(|r| {
                r.report.kind == ReportKind::Panic
                    && r.report
                        .panic
                        .as_ref()
                        .is_some_and(|p| p.action == "ui.test_callback")
            })
            .expect(
                "CallbackGuard panic must emit a DiagnosticsReport::Panic for ui.test_callback",
            );
        let detail = panic_report
            .report
            .panic
            .as_ref()
            .expect("panic detail populated");
        assert_eq!(detail.action, "ui.test_callback");
        assert!(detail.message.contains("simulated UI callback boom"));
    }
}

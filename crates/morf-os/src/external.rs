//! Process-wide sticky gate suppressing external OS side effects (browser launches,
//! file-manager reveals, native OS dialogs, update checks) during headless or automated
//! UI verification.

use std::sync::atomic::{AtomicBool, Ordering};

static DENIED: AtomicBool = AtomicBool::new(false);

/// Permanently denies external OS side effects for the remainder of this process.
///
/// Sticky and thread-safe: once called, [`denied`] returns `true` on every thread for
/// the lifetime of the process and cannot be unset.
pub fn deny() {
    DENIED.store(true, Ordering::Release);
}

/// Returns whether external OS side effects have been denied for this process via [`deny`].
#[inline]
#[must_use]
pub fn denied() -> bool {
    DENIED.load(Ordering::Acquire)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deny_is_initially_false_then_sticky_across_threads() {
        assert!(!denied(), "external side effects must start allowed");

        deny();
        assert!(denied(), "deny() must flip denied() to true");

        // Repeating deny() is idempotent and visible from freshly spawned threads.
        deny();
        let seen_on_worker = std::thread::spawn(denied)
            .join()
            .expect("worker thread completed");
        assert!(seen_on_worker, "denied() must be visible across threads");
    }
}

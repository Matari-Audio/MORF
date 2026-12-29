//! Hermetic private `Xvfb` bootstrap shared by `morf-os` Linux X11 integration tests.
//!
//! Launches one isolated `Xvfb -displayfd` process per test binary from a dedicated keeper thread
//! inside a [`OnceLock`] so:
//! - Tests never connect to a developer's live `:0` desktop or fail on unset/stale `DISPLAY`.
//! - Linux `PR_SET_PDEATHSIG(SIGTERM)` is bound to the long-lived `xvfb-keeper` thread (which
//!   parks until process exit) so multi-threaded `cargo test` never kills `Xvfb` when an
//!   individual worker test thread finishes, while an `atexit` hook synchronously sends `SIGTERM`
//!   and reaps `Xvfb` before the test binary exits (preventing test-runner process-group `SIGKILL`
//!   from racing `Xvfb` socket unlinking) and `PR_SET_PDEATHSIG(SIGTERM)` covers abrupt termination.

#![cfg(target_os = "linux")]
#![allow(unsafe_code)]

use std::ffi::{c_int, c_ulong};
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError, mpsc};
use std::time::{Duration, Instant};

const F_SETFD: c_int = 2;
const POLLIN: i16 = 1;
const PR_SET_PDEATHSIG: c_int = 1;
const SIGTERM: c_int = 15;

#[repr(C)]
struct PollFd {
    fd: c_int,
    events: i16,
    revents: i16,
}

unsafe extern "C" {
    fn atexit(cb: extern "C" fn()) -> c_int;
    fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
    fn poll(fds: *mut PollFd, nfds: c_ulong, timeout: c_int) -> c_int;
    fn prctl(option: c_int, ...) -> c_int;
    fn getppid() -> c_int;
    fn kill(pid: c_int, sig: c_int) -> c_int;
    fn _exit(status: c_int) -> !;
}

static XVFB_CHILD: Mutex<Option<Child>> = Mutex::new(None);

extern "C" fn cleanup_xvfb_atexit() {
    if let Ok(mut guard) = XVFB_CHILD.lock()
        && let Some(mut child) = guard.take()
    {
        terminate_xvfb(&mut child);
    }
}

/// Sends `SIGTERM` so `Xvfb` can unlink `/tmp/.X11-unix/X{n}` and `/tmp/.X{n}-lock`, waiting
/// briefly for clean exit before falling back to `SIGKILL`.
fn terminate_xvfb(child: &mut Child) {
    if child.try_wait().ok().flatten().is_some() {
        return;
    }
    if let Ok(pid) = c_int::try_from(child.id())
        && pid > 0
    {
        // SAFETY: `child` has not been reaped yet (`try_wait()` returned `None`), so `pid`
        // still uniquely identifies our child process and cannot have been recycled.
        unsafe {
            kill(pid, SIGTERM);
        }
    }
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        if child.try_wait().ok().flatten().is_some() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = child.kill();
    let _ = child.wait();
}

static XVFB_READY: OnceLock<bool> = OnceLock::new();

/// Ensures a live, isolated `Xvfb` display is configured in `DISPLAY` (with `WAYLAND_DISPLAY`
/// cleared) for the current test process.
///
/// Honors `MORF_USE_LIVE_DISPLAY=1` (or `true`) to opt out of launching a private `Xvfb`.
/// Returns `true` when an X11 display is available to connect to, or `false` only if `Xvfb` is
/// absent from `PATH` (or live-display opt-out is set) and `DISPLAY` is unset.
pub(crate) fn ensure_xvfb() -> bool {
    *XVFB_READY.get_or_init(init_private_xvfb)
}

/// Exclusive use of the test display, or `None` when no X11 display is available.
///
/// Suites sharing one process share one display, and focus, pointer grabs, root properties and
/// selection owners are display-wide, so X11 tests hold this for their whole body.
#[allow(dead_code)] // Suites with their own binary have the display to themselves.
pub(crate) fn x11_session() -> Option<MutexGuard<'static, ()>> {
    static DISPLAY_LOCK: Mutex<()> = Mutex::new(());
    // A failed test must not fail the ones after it.
    let guard = DISPLAY_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    ensure_xvfb().then_some(guard)
}

fn init_private_xvfb() -> bool {
    let use_live = std::env::var("MORF_USE_LIVE_DISPLAY")
        .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    if use_live {
        return std::env::var_os("DISPLAY").is_some();
    }

    let (tx, rx) = mpsc::sync_channel::<Option<(Child, String)>>(1);
    let spawn_res = std::thread::Builder::new()
        .name("xvfb-keeper".into())
        .spawn(move || {
            let Some((child, display)) = spawn_xvfb_child() else {
                let _ = tx.send(None);
                return;
            };
            let _ = tx.send(Some((child, display)));
            // Keep this spawning thread parked for the lifetime of the test process so Linux
            // `PR_SET_PDEATHSIG(SIGTERM)` does not fire early under multi-threaded `cargo test`,
            // yet signals `Xvfb` on abrupt process termination (`SIGKILL` / abort).
            loop {
                std::thread::park();
            }
        });
    assert!(
        spawn_res.is_ok(),
        "failed to spawn xvfb-keeper thread: {:?}",
        spawn_res.err()
    );

    match rx.recv() {
        Ok(Some((child, display))) => {
            if let Ok(mut guard) = XVFB_CHILD.lock() {
                *guard = Some(child);
            }
            // SAFETY: `cleanup_xvfb_atexit` is an `extern "C" fn()` that never panics, acquires
            // no locks held by `xvfb-keeper`, and synchronously sends `SIGTERM` + waits for `Xvfb`
            // to unlink `/tmp/.X11-unix/X{n}` and `/tmp/.X{n}-lock` before process exit.
            unsafe {
                atexit(cleanup_xvfb_atexit);
            }
            // SAFETY: Runs once inside `OnceLock::get_or_init` before any X11 client connection
            // in this test binary reads `DISPLAY` / `WAYLAND_DISPLAY`.
            unsafe {
                std::env::set_var("DISPLAY", &display);
                std::env::remove_var("WAYLAND_DISPLAY");
            }
            true
        }
        Ok(None) => std::env::var_os("DISPLAY").is_some(),
        Err(_) => panic!("xvfb-keeper thread terminated before reporting Xvfb readiness"),
    }
}

fn spawn_xvfb_child() -> Option<(Child, String)> {
    const DISPLAY_BASE: u32 = 99;
    const DISPLAY_SPAN: u32 = 501; // 99..=599 — never touch live :0..:98 displays

    let start_offset = std::process::id() % DISPLAY_SPAN;
    let mut last_err = String::new();

    for step in 0..DISPLAY_SPAN {
        let candidate = DISPLAY_BASE + ((start_offset + step) % DISPLAY_SPAN);
        let lock_path = format!("/tmp/.X{candidate}-lock");
        let sock_path = format!("/tmp/.X11-unix/X{candidate}");
        if std::fs::symlink_metadata(&lock_path).is_ok()
            || std::fs::symlink_metadata(&sock_path).is_ok()
        {
            continue;
        }

        let display_arg = format!(":{candidate}");
        let (mut reader, writer) = std::io::pipe().expect("create pipe for Xvfb -displayfd");
        let write_fd = writer.as_raw_fd();
        let parent_pid = std::process::id() as c_int;
        let mut cmd = Command::new("Xvfb");
        // Match Xvfb's built-in dummy RandR output (`1280x1024`) so root geometry and RandR CRTC
        // extents agree for EWMH dock/strut reservation tests, and pin the display to `99..=599`
        // so private test servers never probe or clobber live `:0..:98` Xorg/XWayland sockets.
        cmd.args([
            display_arg.as_str(),
            "-displayfd",
            &write_fd.to_string(),
            "-screen",
            "0",
            "1280x1024x24",
            "-noreset",
            "-nolisten",
            "tcp",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

        // SAFETY: `pre_exec` invokes only async-signal-safe syscalls (`prctl`, `getppid`, `_exit`,
        // `fcntl`) with plain integer arguments and no heap allocations or locks:
        // 1. `prctl(PR_SET_PDEATHSIG, SIGTERM, 0, 0, 0)` asks the Linux kernel to send `SIGTERM`
        //    to `Xvfb` when `xvfb-keeper` dies (process exit, panic, or `SIGKILL`) so `Xvfb`
        //    unlinks `/tmp/.X11-unix/X{n}` and `/tmp/.X{n}-lock` before exiting.
        // 2. Re-checking `getppid() != parent_pid` right after `prctl` closes the fork-to-prctl race
        //    if the parent process already exited, terminating the orphaned child via `_exit(1)`.
        // 3. `fcntl(write_fd, F_SETFD, 0)` clears `FD_CLOEXEC` so `Xvfb` inherits the `-displayfd`
        //    pipe write end.
        unsafe {
            cmd.pre_exec(move || {
                if prctl(
                    PR_SET_PDEATHSIG,
                    SIGTERM as c_ulong,
                    0 as c_ulong,
                    0 as c_ulong,
                    0 as c_ulong,
                ) == -1
                {
                    return Err(std::io::Error::last_os_error());
                }
                if getppid() != parent_pid {
                    _exit(1);
                }
                if fcntl(write_fd, F_SETFD, 0) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }

        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
            Err(e) => panic!("failed to spawn private Xvfb: {e}"),
        };
        drop(writer);

        let deadline = Instant::now() + Duration::from_secs(10);
        let mut line = Vec::with_capacity(16);
        let mut byte = [0u8; 1];
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                let mut err_out = String::new();
                terminate_xvfb(&mut child);
                if let Some(mut stderr) = child.stderr.take() {
                    let _ = stderr.read_to_string(&mut err_out);
                }
                panic!(
                    "timed out waiting for private Xvfb {display_arg} -displayfd readiness (stderr: {err_out})"
                );
            }
            let mut pfd = PollFd {
                fd: reader.as_raw_fd(),
                events: POLLIN,
                revents: 0,
            };
            let timeout_ms = remaining.as_millis().min(c_int::MAX as u128) as c_int;
            // SAFETY: `pfd` points to one valid `PollFd` wrapping `reader`'s open fd.
            let rc = unsafe { poll(&mut pfd, 1, timeout_ms) };
            if rc < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                panic!("poll on Xvfb -displayfd pipe failed: {err}");
            }
            if rc == 0 {
                continue;
            }
            match reader.read(&mut byte) {
                Ok(0) => break,
                Ok(_) => {
                    if byte[0] == b'\n' {
                        break;
                    }
                    line.push(byte[0]);
                    if line.len() >= 32 {
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => panic!("reading Xvfb -displayfd pipe failed: {e}"),
            }
        }

        let display_str = String::from_utf8_lossy(&line);
        if let Ok(display_num) = display_str.trim().parse::<u32>() {
            assert!(
                display_num >= DISPLAY_BASE,
                "private Xvfb must never claim display :{display_num} below :{DISPLAY_BASE}"
            );
            return Some((child, format!(":{display_num}")));
        }

        let mut err_out = String::new();
        terminate_xvfb(&mut child);
        if let Some(mut stderr) = child.stderr.take() {
            let _ = stderr.read_to_string(&mut err_out);
        }
        last_err = format!(
            "{display_arg} exited before readiness (got {display_str:?}, stderr={err_out})"
        );
    }

    panic!("failed to spawn private Xvfb on displays :{DISPLAY_BASE}..=599 ({last_err})");
}

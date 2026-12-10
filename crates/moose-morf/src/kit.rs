#![forbid(unsafe_code)]
//! Host helpers for plugin editors. Components, tokens, placement and meter ballistics live in
//! the `morf-kit` crates.

/// Opens `url` in the default browser.
pub fn open_url(url: &str) {
    #[cfg(target_os = "windows")]
    let (cmd, args): (_, &[&str]) = ("cmd", &["/C", "start", ""]);
    #[cfg(target_os = "macos")]
    let (cmd, args): (_, &[&str]) = ("open", &[]);
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let (cmd, args): (_, &[&str]) = ("xdg-open", &[]);
    let _ = std::process::Command::new(cmd).args(args).arg(url).spawn();
}

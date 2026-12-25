//! What the person asked of every program, in their system settings.

/// Whether the system asks for less motion. Read it once, when an editor opens.
///
/// Linux has no common setting, so this reads the two files that desktops keep in sync: GTK's
/// `settings.ini` and KDE's `kdeglobals`.
#[must_use]
pub fn prefers_reduced_motion() -> bool {
    #[cfg(target_os = "windows")]
    return crate::native_window::win32_reduced_motion();
    #[cfg(target_os = "macos")]
    return crate::native_window::macos_reduced_motion();
    #[cfg(target_os = "linux")]
    return any_desktop_setting(animations_off);
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    false
}

/// Whether the system asks for more contrast. Read it once, when an editor opens.
///
/// On Linux this is a high-contrast GTK theme or KDE colour scheme, from the same files.
#[must_use]
pub fn prefers_high_contrast() -> bool {
    #[cfg(target_os = "windows")]
    return crate::native_window::win32_high_contrast();
    #[cfg(target_os = "macos")]
    return crate::native_window::macos_high_contrast();
    #[cfg(target_os = "linux")]
    return any_desktop_setting(high_contrast_on);
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    false
}

/// Whether this is Windows as Wine or yabridge provides it (`ntdll.dll` exports `wine_get_version`).
#[must_use]
pub fn under_wine() -> bool {
    #[cfg(target_os = "windows")]
    return crate::native_window::win32_under_wine();
    #[cfg(not(target_os = "windows"))]
    false
}

#[cfg(target_os = "linux")]
fn any_desktop_setting(asks: fn(&str) -> bool) -> bool {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::home_dir().map(|h| h.join(".config")));
    let Some(config) = config else { return false };
    ["kdeglobals", "gtk-4.0/settings.ini", "gtk-3.0/settings.ini"]
        .iter()
        .filter_map(|file| std::fs::read_to_string(config.join(file)).ok())
        .any(|text| asks(&text))
}

#[cfg(target_os = "linux")]
fn animations_off(settings: &str) -> bool {
    settings
        .lines()
        .filter_map(|line| line.split_once('='))
        .any(|(key, value)| match (key.trim(), value.trim()) {
            ("gtk-enable-animations", v) => v == "0" || v.eq_ignore_ascii_case("false"),
            ("AnimationDurationFactor", v) => v.parse::<f64>() == Ok(0.0),
            _ => false,
        })
}

#[cfg(target_os = "linux")]
fn high_contrast_on(settings: &str) -> bool {
    settings
        .lines()
        .filter_map(|line| line.split_once('='))
        .any(|(key, value)| {
            matches!(key.trim(), "gtk-theme-name" | "ColorScheme")
                && value
                    .to_ascii_lowercase()
                    .replace([' ', '-'], "")
                    .contains("highcontrast")
        })
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    #[test]
    fn only_an_explicit_off_counts() {
        use super::animations_off;
        assert!(animations_off("[Settings]\ngtk-enable-animations=false"));
        assert!(animations_off("[KDE]\nAnimationDurationFactor=0"));
        assert!(!animations_off("[KDE]\nAnimationDurationFactor=0.5"));
        assert!(!animations_off("gtk-enable-animations = 1\ngarbage"));
    }

    #[test]
    fn a_high_contrast_theme_counts_whatever_its_exact_name() {
        use super::high_contrast_on;
        assert!(high_contrast_on("gtk-theme-name=HighContrastInverse"));
        assert!(high_contrast_on(
            "[General]\nColorScheme=Breeze High Contrast"
        ));
        assert!(!high_contrast_on(
            "gtk-theme-name=Adwaita\nNote=HighContrast"
        ));
    }
}

#![forbid(unsafe_code)]
//! Focused UX utilities: `TooltipController` and `AudioValueParser`.

/// Default hover duration before a cold tooltip appears (400 ms).
pub const DEFAULT_TOOLTIP_DELAY_SECS: f32 = 0.40;
/// Grace window after leaving a visible tooltip where hovering another control shows immediately.
pub const WARM_WINDOW_SECS: f32 = 0.25;

#[derive(Debug, Clone)]
pub struct TooltipController {
    delay_secs: f32,
    warm_window_secs: f32,
    hovered_id: Option<String>,
    active_text: Option<String>,
    hover_elapsed: f32,
    warm_remaining: f32,
    visible: bool,
}

impl Default for TooltipController {
    fn default() -> Self {
        Self::new()
    }
}

impl TooltipController {
    pub fn new() -> Self {
        Self {
            delay_secs: DEFAULT_TOOLTIP_DELAY_SECS,
            warm_window_secs: WARM_WINDOW_SECS,
            hovered_id: None,
            active_text: None,
            hover_elapsed: 0.0,
            warm_remaining: 0.0,
            visible: false,
        }
    }

    #[inline]
    pub fn hovered_id(&self) -> Option<&str> {
        self.hovered_id.as_deref()
    }

    #[inline]
    pub fn is_pending(&self) -> bool {
        self.hovered_id.is_some() && !self.visible
    }

    #[inline]
    pub fn remaining_delay_s(&self) -> Option<f32> {
        self.is_pending()
            .then(|| (self.delay_secs - self.hover_elapsed).max(0.0))
    }

    pub fn update(
        &mut self,
        hovered: Option<(&str, &str)>,
        dt: f32,
        pointer_down: bool,
    ) -> Option<&str> {
        let dt = dt.max(0.0);
        if pointer_down {
            (
                self.visible,
                self.hovered_id,
                self.active_text,
                self.hover_elapsed,
                self.warm_remaining,
            ) = (false, None, None, 0.0, 0.0);
            return None;
        }
        match hovered {
            None => {
                self.warm_remaining = (if self.visible {
                    self.warm_window_secs
                } else {
                    self.warm_remaining
                } - dt)
                    .max(0.0);
                (
                    self.visible,
                    self.hovered_id,
                    self.active_text,
                    self.hover_elapsed,
                ) = (false, None, None, 0.0);
                None
            }
            Some((id, text)) if self.hovered_id.as_deref() == Some(id) => {
                self.hover_elapsed += dt;
                if !self.visible && self.hover_elapsed >= self.delay_secs {
                    self.visible = true;
                }
                if self.visible {
                    if self.active_text.as_deref() != Some(text) {
                        self.active_text = Some(text.to_owned());
                    }
                    self.active_text.as_deref()
                } else {
                    None
                }
            }
            Some((id, text)) => {
                let warm = self.visible || self.warm_remaining > 0.0;
                (self.hovered_id, self.warm_remaining) = (Some(id.to_owned()), 0.0);
                if warm || dt >= self.delay_secs {
                    (self.visible, self.hover_elapsed, self.active_text) =
                        (true, self.delay_secs, Some(text.to_owned()));
                    self.active_text.as_deref()
                } else {
                    (self.visible, self.hover_elapsed, self.active_text) = (false, dt, None);
                    None
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct AudioValueParser;

impl AudioValueParser {
    /// Parses audio parameter text such as `"2.4k"`, `"2.4kHz"`, `"440 Hz"`, `"-6.5 dB"`, `"50%"`, `"120ms"`.
    pub fn parse(input: &str) -> Option<f64> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return None;
        }
        let (bytes, mut split, mut seen_dot) = (trimmed.as_bytes(), 0usize, false);
        while split < bytes.len() {
            let b = bytes[split];
            if b.is_ascii_digit() || ((b == b'+' || b == b'-') && split == 0) {
                split += 1;
            } else if b == b'.' && !seen_dot {
                (seen_dot, split) = (true, split + 1);
            } else {
                break;
            }
        }
        let num_str = &trimmed[..split];
        if num_str.is_empty() || matches!(num_str, "+" | "-" | ".") {
            return None;
        }
        let base: f64 = num_str.parse().ok()?;
        if !base.is_finite() {
            return None;
        }
        let scaled = match trimmed[split..].trim().to_ascii_lowercase().as_str() {
            "" | "hz" | "db" | "s" | "sec" => base,
            "k" | "khz" => base * 1_000.0,
            "m" | "mhz" => base * 1_000_000.0,
            "ms" => base * 0.001,
            "%" => base * 0.01,
            _ => return None,
        };
        scaled.is_finite().then_some(scaled)
    }
}

#[inline]
pub fn parse_audio_value(input: &str) -> Option<f64> {
    AudioValueParser::parse(input)
}

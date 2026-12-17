use morf::prelude::*;

#[test]
fn tooltip_hover_delay_warm_window_and_pointer_down() {
    let mut tip = TooltipController::new();
    assert_eq!(tip.update(Some(("cutoff", "Cutoff Hz")), 0.20, false), None);
    assert_eq!(
        tip.update(Some(("cutoff", "Cutoff Hz")), 0.20, false),
        Some("Cutoff Hz")
    );
    assert_eq!(
        tip.update(Some(("res", "Resonance")), 0.016, false),
        Some("Resonance")
    );
    assert_eq!(tip.update(None, 0.10, false), None);
    assert_eq!(
        tip.update(Some(("drive", "Drive dB")), 0.016, false),
        Some("Drive dB")
    );
    assert_eq!(tip.update(None, 0.30, false), None);
    assert_eq!(tip.update(Some(("cutoff", "Cutoff Hz")), 0.10, false), None);
    assert_eq!(tip.update(Some(("cutoff", "Cutoff Hz")), 0.35, true), None);
    assert_eq!(tip.update(Some(("cutoff", "Cutoff Hz")), 0.10, false), None);
}

#[test]
fn audio_value_parser_units() {
    assert_eq!(AudioValueParser::parse("2.4kHz"), Some(2400.0));
    assert_eq!(parse_audio_value("-6.5 dB"), Some(-6.5));
    assert_eq!(parse_audio_value("50%"), Some(0.5));
    assert_eq!(parse_audio_value("120ms"), Some(0.12));
}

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

#[test]
fn driver_wakes_on_pending_tooltip_delay_without_new_input() {
    struct TipView;
    impl View for TipView {
        fn build(&mut self, _ui: &mut Ui) -> El {
            block(80.0, 30.0).id("btn").tip("Helpful button tooltip")
        }
    }

    let mut driver = Driver::new(
        TipView,
        Ui::new(Look::default()),
        Size::new(200.0, 100.0),
        1.0,
    );
    let _ = driver.advance(0.016);
    assert!(driver.blink_wait_s().is_none());

    // Hover over "btn" and hold still: tooltip becomes pending and schedules a ~0.40s wakeup.
    driver.push_input(Input::from(PointerInput {
        pos: Some(Vec2::new(20.0, 15.0)),
        ..PointerInput::default()
    }));
    let first = driver.advance(0.016).expect("hover frame renders");
    assert!(first.tip.is_none());
    let wait = driver
        .blink_wait_s()
        .expect("pending tooltip schedules idle wakeup");
    assert!(
        (wait - f64::from(DEFAULT_TOOLTIP_DELAY_SECS)).abs() < 0.05,
        "unexpected tooltip wait {wait}"
    );

    // Advance after the scheduled delay with ZERO new pointer input: tooltip wakes & renders.
    let woke = driver
        .advance(wait + 0.02)
        .expect("driver wakes on tooltip deadline");
    assert_eq!(
        woke.tip.as_ref().map(|(t, _)| t.as_str()),
        Some("Helpful button tooltip")
    );
    // Once visible, no further timer wakeup is needed (returns to 0 Hz sleep).
    assert!(driver.blink_wait_s().is_none());
}

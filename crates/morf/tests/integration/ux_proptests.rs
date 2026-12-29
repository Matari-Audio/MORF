#![forbid(unsafe_code)]
//! Property-based invariants for `morf::parse_audio_value`.

use morf::prelude::parse_audio_value;
use proptest::prelude::*;

fn arb_unicode_string() -> impl Strategy<Value = String> {
    proptest::collection::vec(any::<char>(), 0..=32)
        .prop_map(|chars| chars.into_iter().collect::<String>())
}

fn audio_like_string() -> impl Strategy<Value = String> {
    let sign = prop_oneof![Just(""), Just("+"), Just("-")];
    let num = prop_oneof![
        (-1_000_000.0_f64..1_000_000.0_f64).prop_map(|v| format!("{v:.4}")),
        Just("0".to_owned()),
        Just(".".to_owned()),
        Just("1e308".to_owned()),
        Just("1e309".to_owned()),
        Just("nan".to_owned()),
        Just("inf".to_owned()),
    ];
    let ws = prop_oneof![Just(""), Just(" "), Just("\t")];
    let unit = prop_oneof![
        Just(""),
        Just("hz"),
        Just("Hz"),
        Just("k"),
        Just("kHz"),
        Just("M"),
        Just("MHz"),
        Just("ms"),
        Just("s"),
        Just("dB"),
        Just("%"),
        Just("bogus"),
    ];
    (sign, num, ws, unit).prop_map(|(s, n, w, u)| format!("{s}{n}{w}{u}"))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn prop_parse_audio_value_never_panics_on_arbitrary_strings(s in arb_unicode_string()) {
        if let Some(v) = parse_audio_value(&s) {
            prop_assert!(v.is_finite());
        }
    }

    #[test]
    fn prop_parse_audio_value_finite_on_structured_audio_strings(s in audio_like_string()) {
        if let Some(v) = parse_audio_value(&s) {
            prop_assert!(v.is_finite());
        }
    }
}

#![forbid(unsafe_code)]

use morf_core::{FrameDamage, Rect, Size, TripleBuffer, WidgetId};

#[test]
fn const_ids_are_deterministic_and_distinct() {
    const A: WidgetId = WidgetId::of("osc").slot(0).field("cutoff");
    const B: WidgetId = WidgetId::of("osc").slot(1).field("cutoff");
    const C: WidgetId = WidgetId::of("osc").slot(0).field("cutoff");
    assert_eq!(A, C);
    assert_ne!(A, B);
}

#[test]
fn rect_contains_and_union_preserve_bounds() {
    let a = Rect::new(10.0, 20.0, 30.0, 40.0);
    let b = Rect::new(25.0, 10.0, 20.0, 15.0);
    assert!(a.contains(10.0, 20.0));
    assert!(!a.contains(40.0, 60.0));
    assert_eq!(a.union(&b), Rect::new(10.0, 10.0, 35.0, 50.0));
    assert_eq!(Rect::default().union(&b), b);
    assert_eq!(Size::new(64.0, 32.0), Size { w: 64.0, h: 32.0 });
}

#[test]
fn frame_damage_validates_tiles() {
    assert_eq!(FrameDamage::from_tiles(&[]), Ok(FrameDamage::None));
    assert!(FrameDamage::from_tiles(&[[0, 0, 0, 10]]).is_err());
    let ok = FrameDamage::from_tiles(&[[4, 8, 16, 32]]).expect("valid tile");
    match ok {
        FrameDamage::Tiles { rects, len } => {
            assert_eq!(len, 1);
            assert_eq!(rects[0], [4, 8, 16, 32]);
        }
        other => panic!("expected Tiles, got {other:?}"),
    }
}

#[test]
fn triple_buffer_transfers_latest_frame_and_idles_when_clean() {
    let tb = TripleBuffer::<4>::new();
    let mut out = [0.0f32; 4];
    assert!(!tb.read_latest(&mut out));

    tb.publish(&[0.1, 0.2, 0.3, 0.4]);
    assert!(tb.read_latest(&mut out));
    assert_eq!(out, [0.1, 0.2, 0.3, 0.4]);
    // Second read with no new publish returns false -> 0 Hz idle.
    assert!(!tb.read_latest(&mut out));
}

#[test]
fn split_telemetry_never_mixes_concurrent_frames() {
    let (mut tx, mut rx) = TripleBuffer::<128>::new().split();
    let worker = std::thread::spawn(move || {
        for n in 1..=10000 {
            tx.publish(&[n as f32; 128]);
        }
    });
    let mut frame = [0.; 128];
    while !worker.is_finished() {
        if rx.read_latest(&mut frame) {
            assert!(frame.iter().all(|x| *x == frame[0]));
        }
    }
    worker.join().expect("telemetry writer");
    rx.read_latest(&mut frame);
    assert_eq!(frame, [10000.; 128]);
    assert!(!rx.read_latest(&mut frame));
}

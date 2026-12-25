#![forbid(unsafe_code)]

use morf_core::{Rect, Size};
use morf_layout::advanced::InsufficientSpace;
use morf_layout::motion::Spring;
use morf_layout::{LayoutStats, Pin, PinAlign, PinAnchor, PinEdge, resolve_pin_rect, snap_device};

#[test]
fn snap_device_and_layout_stats_preserve_scale_contract() {
    assert!((snap_device(10.3, 2.0) - 10.5).abs() < 1e-6);
    assert!((snap_device(10.3, 1.0) - 10.0).abs() < 1e-6);
    let stats = LayoutStats::default();
    assert_eq!(
        (stats.visited, stats.skipped_subtrees, stats.pins_resolved),
        (0, 0, 0)
    );
}

#[test]
fn insufficient_space_scale_factor_is_bounded() {
    let short = InsufficientSpace::new(Size::new(800.0, 600.0), Size::new(400.0, 600.0));
    assert!((short.host_scale_factor() - 0.5).abs() < 1e-6);
    assert!(InsufficientSpace::check(Size::new(200.0, 100.0), Size::new(200.0, 100.0)).is_ok());
    assert!(InsufficientSpace::check(Size::new(200.0, 100.0), Size::new(150.0, 100.0)).is_err());
}

#[test]
fn pin_at_point_flips_and_clamps_inside_viewport() {
    let vp = Size::new(400.0, 300.0);
    let menu = Size::new(120.0, 80.0);

    // Interior point: opens right at (100, 100) with zero gap.
    let p_mid = Pin::at((100.0, 100.0));
    let PinAnchor::Rect(anchor_mid) = p_mid.anchor else {
        panic!("Pin::at must produce PinAnchor::Rect");
    };
    assert_eq!(anchor_mid, Rect::new(100.0, 100.0, 0.0, 0.0));
    assert_eq!(p_mid.gap, 0.0);
    let r_mid = resolve_pin_rect(anchor_mid, menu, vp, p_mid.edge, p_mid.align, p_mid.gap);
    assert_eq!(r_mid, Rect::new(100.0, 100.0, 120.0, 80.0));

    // Near bottom-right corner: flips both above (270 - 80 = 190) and left (360 - 120 = 240).
    let p_br = Pin::at((360.0, 270.0));
    let PinAnchor::Rect(anchor_br) = p_br.anchor else {
        panic!("Pin::at must produce PinAnchor::Rect");
    };
    let r_br = resolve_pin_rect(anchor_br, menu, vp, p_br.edge, p_br.align, p_br.gap);
    assert_eq!(r_br, Rect::new(240.0, 190.0, 120.0, 80.0));

    // Tiny viewport where neither side fits: clamps cleanly to (0, 0).
    let p_clamp = Pin::at((50.0, 40.0));
    let PinAnchor::Rect(anchor_clamp) = p_clamp.anchor else {
        panic!("Pin::at must produce PinAnchor::Rect");
    };
    let r_clamp = resolve_pin_rect(
        anchor_clamp,
        menu,
        Size::new(100.0, 70.0),
        p_clamp.edge,
        p_clamp.align,
        p_clamp.gap,
    );
    assert_eq!(r_clamp, Rect::new(0.0, 0.0, 120.0, 80.0));
}

#[test]
fn pin_at_rect_preserves_gap_and_edge_flip() {
    let vp = Size::new(400.0, 300.0);
    let trigger = Rect::new(340.0, 250.0, 40.0, 24.0);
    let p = Pin::at_rect(trigger).below().align_start();
    assert_eq!(p.anchor, PinAnchor::Rect(trigger));
    assert_eq!(p.gap, 2.0);
    assert_eq!(p.edge, PinEdge::Bottom);
    assert_eq!(p.align, PinAlign::Start);

    // Below (250 + 24 + 2 + 80 = 356 > 300) flips above: 250 - 80 - 2 = 168.
    // Start (340 + 120 = 460 > 400) flips to align end: 340 + 40 - 120 = 260.
    let r = resolve_pin_rect(trigger, Size::new(120.0, 80.0), vp, p.edge, p.align, p.gap);
    assert_eq!(r, Rect::new(260.0, 168.0, 120.0, 80.0));
}

#[test]
fn analytical_spring_is_stable_for_huge_dt_retargets_and_settles() {
    let mut s = Spring::snappy(0.0);
    s.set_target(100.0);
    for _ in 0..5 {
        assert!(s.step(1.0 / 60.0));
    }
    assert!(s.velocity > 0.0);
    s.set_target(40.0);
    assert!(!s.step(10.0));
    assert_eq!((s.value, s.velocity), (40.0, 0.0));
}

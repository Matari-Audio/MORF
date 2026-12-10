#![forbid(unsafe_code)]

use morf_core::{Rect, Size};
use morf_layout::advanced::{
    Constraints, FitsCandidate, FixedLeaf, PinEdge, PinGraph, PinId, PinSpec, PinTarget,
    ReflowLeaf, StickyPin, Turn, WrapRow, cq,
};
use morf_layout::motion::Spring;
use morf_layout::{LayoutStats, snap_device};

#[test]
fn snap_device_and_layout_stats_preserve_scale_contract() {
    assert!((snap_device(10.3, 2.0) - 10.5).abs() < 1e-6);
    assert!((snap_device(10.3, 1.0) - 10.0).abs() < 1e-6);
    let stats = LayoutStats::default();
    assert_eq!((stats.visited, stats.skipped_subtrees, stats.pins_resolved), (0, 0, 0));
}

#[test]
fn wrap_fits_sticky_cq_turn_and_nested_pin_graph() {
    let a = FixedLeaf(Size::new(60.0, 20.0));
    let text = ReflowLeaf::new(200.0, 20.0);
    let row = WrapRow::new(10.0, 8.0).layout(&[&a, &text], Constraints::loose(Size::new(100.0, 500.0)));
    assert_eq!((row.line_count, row.frames[1].h), (2, 40.0));

    let fits = FitsCandidate::new(vec![FixedLeaf(Size::new(300.0, 40.0)), FixedLeaf(Size::new(120.0, 40.0))]);
    assert_eq!(fits.select(Constraints::loose(Size::new(200.0, 60.0))).expect("fit").index, 1);

    let sticky = StickyPin::new(Rect::new(0.0, 100.0, 200.0, 24.0), Rect::new(0.0, 100.0, 200.0, 120.0), 4.0);
    assert_eq!(sticky.resolve_vertical(Rect::new(0.0, 150.0, 200.0, 300.0)).y, 154.0);
    assert_eq!(cq(25.0).resolve_ancestors(&[Some(Size::new(400.0, 200.0)), None]), Some(100.0));
    assert_eq!(Turn::Ccw.transform_size(Size::new(80.0, 16.0)), Size::new(16.0, 80.0));

    // Nested pin: submenu (PinId 2) pinned to menu (PinId 1) added out of order!
    let mut g = PinGraph::default();
    g.push(PinSpec { id: PinId(2), target: PinTarget::Node(PinId(1)), size: Size::new(100.0, 80.0), edge: PinEdge::Right, gap: 4.0, flip_on_overflow: true });
    g.push(PinSpec { id: PinId(1), target: PinTarget::BaseRect(Rect::new(50.0, 50.0, 80.0, 24.0)), size: Size::new(120.0, 100.0), edge: PinEdge::Bottom, gap: 4.0, flip_on_overflow: true });
    let res = g.resolve(Rect::new(0.0, 0.0, 800.0, 600.0)).expect("pin dag");
    assert_eq!((res[&PinId(1)].rect.y, res[&PinId(2)].rect.x), (78.0, 174.0));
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

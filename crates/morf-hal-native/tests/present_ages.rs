//! `PresentAges` against a pixel model: every present image must show the current frame after its present,
//! multi-rect damage stays pairwise-disjoint and avoids diagonal bloat, and high-coverage frames escalate cleanly.

use morf_hal_native::{MAX_AGE_RECTS, PresentAges, PresentDamage};

/// Small deterministic generator (SplitMix64) so failures reproduce.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
}

fn assert_disjoint_and_clamped(rects: &[[u32; 4]], w: u32, h: u32, ctx: &str) {
    assert!(
        rects.len() <= MAX_AGE_RECTS,
        "{ctx}: len {} > {MAX_AGE_RECTS}",
        rects.len()
    );
    for (i, &[x, y, rw, rh]) in rects.iter().enumerate() {
        assert!(
            rw > 0 && rh > 0,
            "{ctx}: empty rect {i}: {:?}",
            [x, y, rw, rh]
        );
        assert!(
            x + rw <= w && y + rh <= h,
            "{ctx}: rect {i} {:?} outside {w}x{h}",
            [x, y, rw, rh]
        );
        for (j, &[bx, by, brw, brh]) in rects.iter().enumerate().skip(i + 1) {
            let disjoint = x + rw <= bx || bx + brw <= x || y + rh <= by || by + brh <= y;
            assert!(
                disjoint,
                "{ctx}: rects {i}={:?} and {j}={:?} overlap",
                [x, y, rw, rh],
                [bx, by, brw, brh]
            );
        }
    }
}

#[test]
fn present_rects_bring_every_image_up_to_date_and_redraw_only_what_it_missed() {
    let mut rng = Rng(7);
    for case in 0..200 {
        let (w, h) = (1 + rng.below(40) as u32, 1 + rng.below(30) as u32);
        let images = 1 + rng.below(4) as usize;
        let mut ages = PresentAges::default();
        ages.reset(images, [w, h]);
        let mut scene = vec![0u32; (w * h) as usize];
        let mut shown = vec![vec![u32::MAX; scene.len()]; images];
        let mut version = 0;
        for step in 0..60 {
            version += 1;
            let mut rects_buf = Vec::new();
            let is_full = match rng.below(10) {
                0 => true,
                1 => {
                    ages.invalidate();
                    true
                }
                2 => {
                    rects_buf.push([
                        rng.below(u64::from(w) + 5) as u32,
                        rng.below(u64::from(h) + 5) as u32,
                        0,
                        rng.below(4) as u32,
                    ]);
                    false
                }
                3..=5 => {
                    // Two disjoint/small edits per frame (tests opposite-corner multi-rect accumulation).
                    for _ in 0..2 {
                        rects_buf.push([
                            rng.below(u64::from(w)) as u32,
                            rng.below(u64::from(h)) as u32,
                            1 + rng.below((u64::from(w) / 4).max(1)) as u32,
                            1 + rng.below((u64::from(h) / 4).max(1)) as u32,
                        ]);
                    }
                    false
                }
                _ => {
                    rects_buf.push([
                        rng.below(u64::from(w)) as u32,
                        rng.below(u64::from(h)) as u32,
                        1 + rng.below(u64::from(w)) as u32,
                        1 + rng.below(u64::from(h)) as u32,
                    ]);
                    false
                }
            };
            if is_full {
                scene.fill(version);
            } else {
                for &[dx, dy, dw, dh] in &rects_buf {
                    for y in dy..dy.saturating_add(dh).min(h) {
                        for x in dx..dx.saturating_add(dw).min(w) {
                            scene[(y * w + x) as usize] = version;
                        }
                    }
                }
            }
            let image = rng.below(images as u64) as usize;
            let stale: Vec<usize> = (0..scene.len())
                .filter(|&i| shown[image][i] != scene[i])
                .collect();
            let dmg = ages.present_rects(image, (!is_full).then_some(rects_buf.as_slice()));
            match dmg {
                PresentDamage::Empty => {
                    assert!(
                        stale.is_empty(),
                        "case {case} step {step}: empty damage missed {} stale pixels",
                        stale.len()
                    );
                }
                PresentDamage::Full => {
                    shown[image].copy_from_slice(&scene);
                }
                PresentDamage::Rects { rects, len } => {
                    let slice = &rects[..len];
                    assert_disjoint_and_clamped(slice, w, h, &format!("case {case} step {step}"));
                    for &[x, y, rw, rh] in slice {
                        for py in y..y + rh {
                            for px in x..x + rw {
                                let i = (py * w + px) as usize;
                                shown[image][i] = scene[i];
                            }
                        }
                    }
                }
            }
            assert_eq!(
                shown[image], scene,
                "case {case} step {step}: image {image} still shows an old frame after its present"
            );
        }
    }
}

#[test]
fn opposite_corner_edits_stay_disjoint_without_diagonal_bloat() {
    let mut ages = PresentAges::default();
    ages.reset(3, [1280, 720]);
    // Frame 0 draws full scene on image 0; images 1 and 2 catch up on empty-diff frames.
    assert_eq!(ages.present_rects(0, None), PresentDamage::Full);
    assert_eq!(ages.present_rects(1, Some(&[])), PresentDamage::Full);
    assert_eq!(ages.present_rects(2, Some(&[])), PresentDamage::Full);
    // Frame N on image 0 dirties top-left 16x16.
    let d0 = ages.present_rects(0, Some(&[[0, 0, 16, 16]]));
    assert_eq!(d0.rects(), &[[0, 0, 16, 16]]);
    // Frame N+1 on image 1 dirties bottom-right 16x16; image 1 missed top-left AND got bottom-right!
    let d1 = ages.present_rects(1, Some(&[[1264, 704, 16, 16]]));
    let rects = d1.rects();
    assert_eq!(
        rects.len(),
        2,
        "opposite corners must stay 2 disjoint rects, got {rects:?}"
    );
    let total_area: u64 = rects
        .iter()
        .map(|r| u64::from(r[2]) * u64::from(r[3]))
        .sum();
    assert_eq!(
        total_area, 512,
        "area must be 2*16*16 = 512, NOT 1280*720 = 921600"
    );
    assert_disjoint_and_clamped(rects, 1280, 720, "opposite corners");
}

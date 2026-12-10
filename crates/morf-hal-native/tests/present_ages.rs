//! `PresentAges` against a pixel model: every present image must show the current frame after its present,
//! and the rect it redraws must be exactly the bounding box of the pixels that changed since its last present.

use morf_hal_native::PresentAges;

/// Small deterministic generator (SplitMix64) so failures reproduce.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 { self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15); let mut z = self.0; z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9); z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb); z ^ (z >> 31) }
    fn below(&mut self, n: u64) -> u64 { self.next() % n.max(1) }
}

#[test]
fn present_rects_bring_every_image_up_to_date_and_redraw_only_what_it_missed() {
    let mut rng = Rng(7);
    for case in 0..200 {
        let (w, h) = (1 + rng.below(40) as u32, 1 + rng.below(30) as u32);
        let images = 1 + rng.below(4) as usize;
        let mut ages = PresentAges::default();
        ages.reset(images, [w, h]);
        // The scene's version per pixel, each image's copy, and which pixels changed since each image's present.
        let mut scene = vec![0u32; (w * h) as usize];
        let mut shown = vec![vec![u32::MAX; scene.len()]; images];
        let mut version = 0;
        for _ in 0..60 {
            version += 1;
            let damage = match rng.below(10) {
                0 => None,
                1 => { ages.invalidate(); None }
                2 => Some([rng.below(u64::from(w) + 5) as u32, rng.below(u64::from(h) + 5) as u32, 0, rng.below(4) as u32]),
                _ => Some([rng.below(u64::from(w)) as u32, rng.below(u64::from(h)) as u32, 1 + rng.below(u64::from(w)) as u32, 1 + rng.below(u64::from(h)) as u32]),
            };
            let [dx, dy, dw, dh] = damage.unwrap_or([0, 0, w, h]);
            for y in dy..dy.saturating_add(dh).min(h) { for x in dx..dx.saturating_add(dw).min(w) { scene[(y * w + x) as usize] = version; } }
            let image = rng.below(images as u64) as usize;
            let stale: Vec<usize> = (0..scene.len()).filter(|&i| shown[image][i] != scene[i]).collect();
            let [x, y, rw, rh] = ages.present(image, damage);
            assert!(x + rw <= w && y + rh <= h, "case {case}: rect {:?} outside {w}x{h}", [x, y, rw, rh]);
            // Tight: the rect is the bounding box of the stale pixels (an invalidate makes them all stale).
            let bbox = stale.iter().fold(None, |b: Option<[u32; 4]>, &i| {
                let (px, py) = (i as u32 % w, i as u32 / w);
                Some(b.map_or([px, py, px + 1, py + 1], |b| [b[0].min(px), b[1].min(py), b[2].max(px + 1), b[3].max(py + 1)]))
            });
            assert_eq!(bbox.map_or([0; 4], |b| [b[0], b[1], b[2] - b[0], b[3] - b[1]]), [x, y, rw, rh], "case {case}: image {image}");
            for py in y..y + rh { for px in x..x + rw { let i = (py * w + px) as usize; shown[image][i] = scene[i]; } }
            assert_eq!(shown[image], scene, "case {case}: image {image} still shows an old frame after its present");
        }
    }
}

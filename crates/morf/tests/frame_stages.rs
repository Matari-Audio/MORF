//! `Ui::stages` times the parts of a frame. Oracle: a clock read around the whole `Ui::frame` call, which
//! contains every stage, so the stages can never add up to more than it; a tree with elements makes layout and
//! emit take measurable time.

use std::time::Instant;

use morf::prelude::{Ui, block, col, row};
use morf::{Input, Size};

#[test]
fn frame_stages_fit_inside_the_frame_they_time() {
    let mut ui = Ui::default();
    for f in 0..20u32 {
        let tree = col((0..40).map(|r| {
            row((0..12).map(|c| block(8.0 + ((r + c + f) % 5) as f32, 6.0).id(format!("b{r}-{c}"))))
                .gap(2.0)
        }))
        .gap(2.0);
        let t0 = Instant::now();
        ui.frame(
            tree,
            Some(Size::new(400.0, 600.0)),
            Input::default(),
            1.0 / 60.0,
        )
        .expect("frame");
        let whole = t0.elapsed();
        let st = ui.stages();
        assert!(
            st.scroll_keys + st.layout + st.emit <= whole,
            "frame {f}: stages {st:?} exceed the frame's {whole:?}"
        );
        assert!(
            !st.layout.is_zero() && !st.emit.is_zero(),
            "frame {f}: a 480-element frame timed no layout or emit: {st:?}"
        );
    }
}

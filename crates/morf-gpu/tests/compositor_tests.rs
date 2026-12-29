use morf_geometry::vector::{Cap, ColorStop, Draw, Gradient, Join, Paint, Path, StrokeStyle};
use morf_geometry::{Point, Rect};
use morf_gpu::compositor::{BlendMode, LinearFramebuffer, TileGrid, linear_to_srgb};
use morf_theme::LinearRgba;

#[test]
fn sdf_quad_smooth_aa_and_border() {
    let mut fb = LinearFramebuffer::new(32, 32);
    fb.clear([0.0, 0.0, 0.0, 1.0]);
    fb.composite_sdf_quad(
        [4.0, 4.0, 24.0, 24.0],
        6.0,
        [0.2, 0.6, 0.9, 1.0],
        [1.0, 0.2, 0.1, 1.0],
        2.0,
    );
    let (center, border) = (fb.pixel(16, 16), fb.pixel(16, 5));
    assert!((center[1] - 0.6).abs() < 1e-4 && (center[2] - 0.9).abs() < 1e-4);
    assert!((border[0] - 1.0).abs() < 1e-3 && border[2] < 0.2);
    assert_eq!(fb.pixel(0, 0), [0.0, 0.0, 0.0, 1.0]);
    let fb_ref = &fb;
    assert!(
        (4..10)
            .flat_map(|y| (4..10).map(move |x| fb_ref.pixel(x, y)[0]))
            .any(|r| r > 0.05 && r < 0.95)
    );
}

#[test]
fn glyph_bitmap_compositing_in_linear_light() {
    let mut fb = LinearFramebuffer::new(8, 8);
    fb.clear([0.0, 0.0, 0.0, 1.0]);
    let mask: [u8; 9] = [0, 128, 0, 128, 255, 128, 0, 128, 0];
    fb.composite_glyph_bitmap(2, 2, 3, 3, &mask, [1.0, 0.5, 0.25, 1.0]);
    assert_eq!(fb.pixel(2, 2), [0.0, 0.0, 0.0, 1.0]);
    let (full, half) = (fb.pixel(3, 3), fb.pixel(3, 2));
    assert!((full[0] - 1.0).abs() < 1e-5 && (full[1] - 0.5).abs() < 1e-5);
    assert!(
        (half[0] - 128.0 / 255.0).abs() < 1e-4 && (half[1] - 0.5 * (128.0 / 255.0)).abs() < 1e-4
    );
    fb.composite_glyph_bitmap(-1, -1, 3, 3, &mask, [1.0, 1.0, 1.0, 1.0]);
    assert!((fb.pixel(0, 0)[0] - 1.0).abs() < 1e-5);
}

#[test]
fn glyph_bitmap_clipped_and_glyph_run_respect_clip_rect() {
    let mut fb = LinearFramebuffer::new(16, 12);
    fb.clear([0.0, 0.0, 0.0, 1.0]);
    let (solid_mask, half_mask) = ([255u8; 16], [128u8; 16]);
    let clip = Rect {
        x: 4.0,
        y: 2.0,
        w: 6.0,
        h: 4.0,
    };
    fb.composite_glyph_bitmap_clipped(2, 1, 4, 4, &solid_mask, [1.0, 0.5, 0.25, 1.0], Some(clip));
    assert_eq!(fb.pixel(3, 3), [0.0, 0.0, 0.0, 1.0]);
    assert_eq!(fb.pixel(4, 1), [0.0, 0.0, 0.0, 1.0]);
    let inside = fb.pixel(4, 2);
    assert!((inside[0] - 1.0).abs() < 1e-5 && (inside[1] - 0.5).abs() < 1e-5);

    let run: [(i32, i32, u32, u32, &[u8]); 2] =
        [(6, 2, 4, 4, &half_mask), (8, 4, 4, 4, &solid_mask)];
    fb.composite_glyph_run(&run, [0.0, 1.0, 0.0, 1.0], Some(clip));
    assert!((fb.pixel(6, 2)[1] - 128.0 / 255.0).abs() < 1e-4);
    assert!((fb.pixel(9, 5)[1] - 1.0).abs() < 1e-5);
    assert_eq!(fb.pixel(10, 5), [0.0, 0.0, 0.0, 1.0]);
    assert_eq!(fb.pixel(9, 6), [0.0, 0.0, 0.0, 1.0]);
}

#[test]
fn stroked_gradient_cubic_bezier_and_hit_ignored() {
    let mut fb = LinearFramebuffer::new(64, 32);
    fb.clear([0.0, 0.0, 0.0, 1.0]);
    let mut path = Path::new();
    path.move_to(Point { x: 6.0, y: 16.0 }).cubic_to(
        Point { x: 22.0, y: 4.0 },
        Point { x: 42.0, y: 28.0 },
        Point { x: 58.0, y: 16.0 },
    );
    let grad = Gradient::Linear {
        start: Point { x: 6.0, y: 16.0 },
        end: Point { x: 58.0, y: 16.0 },
        stops: [
            ColorStop {
                offset: 0.0,
                rgba: [1.0, 0.0, 0.0, 1.0],
            },
            ColorStop {
                offset: 1.0,
                rgba: [0.0, 0.0, 1.0, 1.0],
            },
        ]
        .into(),
    };
    let style = StrokeStyle {
        width: 6.0,
        cap: Cap::Round,
        join: Join::Round,
        ..StrokeStyle::default()
    };
    let ops = vec![
        Draw::Stroke {
            path: path.clone(),
            paint: Paint::Gradient(grad),
            style,
        },
        Draw::Hit {
            path,
            tag: "curve".into(),
        },
    ];
    fb.composite_draw_list(&ops, None);
    let (left, right) = (fb.pixel(8, 16), fb.pixel(56, 16));
    assert!(left[0] > 0.7 && left[2] < 0.25);
    assert!(right[2] > 0.7 && right[0] < 0.25);
    assert_eq!(fb.pixel(0, 0), [0.0, 0.0, 0.0, 1.0]);
}

#[test]
fn clip_rect_culling_and_polygon_hole() {
    let mut fb = LinearFramebuffer::new(32, 32);
    fb.clear([0.0, 0.0, 0.0, 1.0]);
    let mut donut = Path::new();
    donut
        .rect(Rect {
            x: 2.0,
            y: 2.0,
            w: 28.0,
            h: 28.0,
        })
        .rect(Rect {
            x: 10.0,
            y: 10.0,
            w: 8.0,
            h: 8.0,
        });
    let ops = vec![Draw::Clip {
        rect: Rect {
            x: 4.0,
            y: 4.0,
            w: 20.0,
            h: 20.0,
        },
        ops: vec![Draw::fill_even_odd(
            donut,
            Paint::Solid([0.0, 1.0, 0.0, 1.0]),
        )],
    }];
    fb.composite_draw_list(&ops, None);
    assert!((fb.pixel(6, 6)[1] - 1.0).abs() < 1e-5);
    assert_eq!(fb.pixel(3, 3), [0.0, 0.0, 0.0, 1.0]);
    assert_eq!(fb.pixel(26, 26), [0.0, 0.0, 0.0, 1.0]);
    assert_eq!(fb.pixel(14, 14), [0.0, 0.0, 0.0, 1.0]);

    let mut touch = Path::new();
    touch
        .rect(Rect {
            x: 2.0,
            y: 2.0,
            w: 28.0,
            h: 28.0,
        })
        .move_to(Point { x: 2.0, y: 2.0 })
        .line_to(Point { x: 16.0, y: 6.0 })
        .line_to(Point { x: 6.0, y: 16.0 })
        .close();
    fb.clear([0.0, 0.0, 0.0, 1.0]);
    fb.composite_draw_list(
        &[Draw::fill_even_odd(
            touch,
            Paint::Solid([0.0, 1.0, 0.0, 1.0]),
        )],
        None,
    );
    assert_eq!(fb.pixel(7, 7), [0.0, 0.0, 0.0, 1.0]);
    assert!((fb.pixel(20, 20)[1] - 1.0).abs() < 1e-5);
}

#[test]
fn linear_to_srgb_accuracy_and_ign_dither() {
    let mut fb = LinearFramebuffer::new(8, 8);
    fb.clear([0.5, 0.5, 0.5, 1.0]);
    assert_eq!(&fb.to_srgb_rgba8(false)[0..4], &[188, 188, 188, 255]);
    let (mut saw_187, mut saw_188) = (false, false);
    for px in fb.to_srgb_rgba8(true).as_chunks::<4>().0 {
        assert!((187..=188).contains(&px[0]));
        assert_eq!(px[3], 255);
        saw_187 |= px[0] == 187;
        saw_188 |= px[0] == 188;
    }
    assert!(saw_187 && saw_188);
    assert_eq!(linear_to_srgb(0.0), 0.0);
    assert!((linear_to_srgb(1.0) - 1.0).abs() < 1e-6);

    let mut unbiased = LinearFramebuffer::new(64, 64);
    unbiased.clear([0.5, 0.5, 0.5, 1.0]);
    let dithered = unbiased.to_srgb_rgba8(true);
    let mean = dithered
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| p[0] as f64)
        .sum::<f64>()
        / 4096.0;
    let expected = (linear_to_srgb(0.5) * 255.0) as f64;
    assert!(
        (mean - expected).abs() < 0.05,
        "dither mean biased: {mean} vs {expected}"
    );

    let mut inf_fb = LinearFramebuffer::new(2, 1);
    inf_fb.pixels[0] = [f32::INFINITY, f32::NEG_INFINITY, f32::NAN, 1.0];
    assert_eq!(&inf_fb.to_srgb_rgba8(false)[0..4], &[255, 0, 0, 255]);
}

#[test]
fn sdf_quad_ex_per_corner_radii_and_squircle() {
    let mut fb = LinearFramebuffer::new(64, 64);
    fb.clear([0.0, 0.0, 0.0, 1.0]);
    fb.composite_sdf_quad_ex(
        [8.0, 8.0, 48.0, 48.0],
        [0.0, 16.0, 8.0, 4.0],
        4.0,
        LinearRgba::new(0.2, 0.8, 0.4, 1.0),
        Some((LinearRgba::new(1.0, 1.0, 1.0, 1.0), 1.5)),
    );
    assert!(fb.pixel(9, 9)[0] > 0.5 || fb.pixel(9, 9)[1] > 0.5);
    assert!(fb.pixel(54, 9)[1] < 0.05);

    let (mut fb_sq, mut fb_ci) = (
        LinearFramebuffer::new(64, 64),
        LinearFramebuffer::new(64, 64),
    );
    fb_sq.composite_sdf_quad_ex(
        [8.0, 8.0, 48.0, 48.0],
        [16.0; 4],
        4.0,
        LinearRgba::new(1.0, 1.0, 1.0, 1.0),
        None,
    );
    fb_ci.composite_sdf_quad_ex(
        [8.0, 8.0, 48.0, 48.0],
        [16.0; 4],
        2.0,
        LinearRgba::new(1.0, 1.0, 1.0, 1.0),
        None,
    );
    assert!(fb_sq.pixel(11, 11)[0] > 0.5 && fb_ci.pixel(11, 11)[0] < 0.1);
}

#[test]
fn analytical_drop_and_inset_shadow_respect_clip_rect() {
    let mut fb = LinearFramebuffer::new(64, 64);
    fb.clear([0.0, 0.0, 0.0, 0.0]);
    fb.set_clip_rect(Some(Rect {
        x: 0.0,
        y: 0.0,
        w: 50.0,
        h: 64.0,
    }));
    fb.composite_shadow(
        [16.0, 16.0, 24.0, 24.0],
        [4.0; 4],
        [0.0, 4.0],
        8.0,
        0.0,
        LinearRgba::new(0.0, 0.0, 0.0, 0.8),
        false,
    );
    let halo = fb.pixel(28, 46)[3];
    assert!(halo > 0.02 && halo < 0.75);
    assert_eq!(fb.pixel(51, 30)[3], 0.0);

    let mut fb_in = LinearFramebuffer::new(64, 64);
    fb_in.composite_shadow(
        [16.0, 16.0, 32.0, 32.0],
        [4.0; 4],
        [0.0, 2.0],
        6.0,
        0.0,
        LinearRgba::new(0.0, 0.0, 0.0, 0.8),
        true,
    );
    assert_eq!(fb_in.pixel(10, 32)[3], 0.0);
    assert!(fb_in.pixel(32, 17)[3] > fb_in.pixel(32, 32)[3]);
}

#[test]
fn weld_plates_creates_smooth_bridge_in_gap() {
    let mut fb = LinearFramebuffer::new(64, 40);
    fb.clear([0.0, 0.0, 0.0, 1.0]);
    let plates = [
        ([4.0, 10.0, 20.0, 20.0], 4.0),
        ([28.0, 10.0, 20.0, 20.0], 4.0),
    ];
    fb.composite_weld_plates(
        &plates,
        12.0,
        LinearRgba::new(0.2, 0.7, 1.0, 1.0),
        Some(&morf_geometry::Border::solid([1.0, 0.5, 0.0, 1.0], 1.5)),
    );
    assert!(fb.pixel(14, 20)[2] > 0.9 && fb.pixel(38, 20)[2] > 0.9);
    let bridge = fb.pixel(26, 20);
    assert!(bridge[2] > 0.5 || bridge[0] > 0.5);
    assert_eq!(fb.pixel(0, 0), [0.0, 0.0, 0.0, 1.0]);
}

#[test]
fn non_finite_inputs_never_poison_compositor_pixels() {
    let mut fb = LinearFramebuffer::new(32, 32);
    fb.clear([0.1, 0.2, 0.3, 1.0]);
    let baseline = fb.pixels.clone();
    let (red, blk) = (
        LinearRgba::new(1.0, 0.0, 0.0, 1.0),
        LinearRgba::new(0.0, 0.0, 0.0, 0.8),
    );

    fb.composite_sdf_quad_ex([f32::NAN, 4.0, 16.0, 16.0], [4.0; 4], 2.0, red, None);
    fb.composite_sdf_quad_ex([4.0, 4.0, f32::INFINITY, 16.0], [4.0; 4], 2.0, red, None);
    fb.composite_sdf_quad_ex(
        [4.0, 4.0, 16.0, 16.0],
        [4.0; 4],
        2.0,
        LinearRgba::new(1.0, 0.0, 0.0, f32::NAN),
        None,
    );
    fb.set_clip_rect(Some(Rect {
        x: f32::NAN,
        y: 0.0,
        w: 16.0,
        h: 16.0,
    }));
    fb.composite_sdf_quad_ex([4.0, 4.0, 16.0, 16.0], [4.0; 4], 2.0, red, None);
    fb.set_clip_rect(None);
    assert_eq!(fb.pixels, baseline);

    fb.composite_shadow(
        [f32::NAN, 4.0, 16.0, 16.0],
        [4.0; 4],
        [0.0, 2.0],
        6.0,
        0.0,
        blk,
        false,
    );
    fb.composite_shadow(
        [4.0, 4.0, 16.0, 16.0],
        [4.0; 4],
        [f32::INFINITY, 2.0],
        6.0,
        0.0,
        blk,
        false,
    );
    fb.composite_shadow(
        [4.0, 4.0, 16.0, 16.0],
        [4.0; 4],
        [0.0, 2.0],
        f32::NAN,
        0.0,
        blk,
        false,
    );
    fb.composite_shadow(
        [4.0, 4.0, 16.0, 16.0],
        [4.0; 4],
        [0.0, 2.0],
        6.0,
        f32::INFINITY,
        blk,
        true,
    );
    fb.composite_shadow(
        [4.0, 4.0, 16.0, 16.0],
        [4.0; 4],
        [0.0, 2.0],
        6.0,
        0.0,
        LinearRgba::new(0.0, 0.0, 0.0, f32::NAN),
        false,
    );
    assert_eq!(fb.pixels, baseline);

    let wht = LinearRgba::new(1.0, 1.0, 1.0, 1.0);
    let bad_plates = [
        ([f32::NAN, 4.0, 12.0, 12.0], 2.0),
        ([4.0, 4.0, f32::INFINITY, 12.0], 2.0),
        ([4.0, 4.0, 12.0, 12.0], f32::NAN),
    ];
    fb.composite_weld_plates(&bad_plates, 8.0, wht, None);
    fb.composite_weld_plates(&[([4.0, 4.0, 12.0, 12.0], 2.0)], f32::NAN, wht, None);
    fb.composite_weld_plates(&[([4.0, 4.0, 12.0, 12.0], 2.0)], f32::INFINITY, wht, None);
    fb.composite_weld_plates(
        &[([4.0, 4.0, 12.0, 12.0], 2.0)],
        4.0,
        LinearRgba::new(1.0, 1.0, 1.0, f32::NAN),
        None,
    );
    assert_eq!(fb.pixels, baseline);
    assert!(fb.pixels.iter().all(|px| px.iter().all(|c| c.is_finite())));
}

#[test]
fn write_srgb_rgba8_lut_accuracy_zero_alloc_and_parallel() {
    let mut fb = LinearFramebuffer::new(256, 32);
    for (i, px) in fb.pixels.iter_mut().enumerate() {
        let v = (i as f32) / 8191.0;
        *px = [v, 1.0 - v, 0.5 * v, 1.0];
    }
    let mut out = vec![0u8; fb.pixels.len() * 4];
    let (ptr, cap) = (out.as_ptr(), out.capacity());
    fb.write_srgb_rgba8(false, &mut out);
    assert_eq!((out.as_ptr(), out.capacity()), (ptr, cap));
    for (i, (&[r, g, b, _], chunk)) in fb
        .pixels
        .iter()
        .zip(out.as_chunks::<4>().0.iter())
        .enumerate()
    {
        let (er, eg, eb) = (
            (linear_to_srgb(r) * 255.0).round() as i16,
            (linear_to_srgb(g) * 255.0).round() as i16,
            (linear_to_srgb(b) * 255.0).round() as i16,
        );
        assert!((chunk[0] as i16 - er).abs() <= 1, "R mismatch at {i}");
        assert!((chunk[1] as i16 - eg).abs() <= 1, "G mismatch at {i}");
        assert!((chunk[2] as i16 - eb).abs() <= 1, "B mismatch at {i}");
        assert_eq!(chunk[3], 255);
    }

    let (mut stack_buf, mut small) = ([0u8; 16], LinearFramebuffer::new(2, 2));
    small.clear_parallel(LinearRgba::new(0.5, 0.5, 0.5, 1.0));
    small.write_srgb_rgba8(false, &mut stack_buf);
    assert_eq!(&stack_buf[0..4], &[188, 188, 188, 255]);

    let mut big = LinearFramebuffer::new(300, 256);
    big.clear_parallel(LinearRgba::new(0.5, 0.25, 0.75, 1.0));
    let mut big_out = vec![0u8; big.pixels.len() * 4];
    big.write_srgb_rgba8(false, &mut big_out);
    let exp = [
        (linear_to_srgb(0.5) * 255.0).round() as u8,
        (linear_to_srgb(0.25) * 255.0).round() as u8,
        (linear_to_srgb(0.75) * 255.0).round() as u8,
        255,
    ];
    assert_eq!(&big_out[0..4], &exp);
    assert_eq!(&big_out[big_out.len() - 4..], &exp);
}

#[test]
fn backdrop_blur_softens_internal_edge_and_preserves_outside() {
    let mut fb = LinearFramebuffer::new(48, 48);
    for y in 0..48u32 {
        for x in 0..48u32 {
            let v = if x < 24 { 0.0 } else { 1.0 };
            fb.pixels[(y * 48 + x) as usize] = [v, v, v, 1.0];
        }
    }
    fb.composite_backdrop_blur(
        [8.0, 8.0, 32.0, 32.0],
        [4.0; 4],
        6.0,
        LinearRgba::new(0.0, 0.0, 0.0, 0.0),
    );
    let (left_edge, right_edge) = (fb.pixel(23, 24)[0], fb.pixel(24, 24)[0]);
    assert!(left_edge > 0.1 && left_edge < 0.9);
    assert!(right_edge > 0.1 && right_edge < 0.9);
    assert_eq!(
        (fb.pixel(23, 2), fb.pixel(24, 2)),
        ([0.0, 0.0, 0.0, 1.0], [1.0, 1.0, 1.0, 1.0])
    );
}

#[test]
fn blend_modes_and_top_specular_pixel_math() {
    let mut fb = LinearFramebuffer::new(32, 32);
    fb.clear([0.5, 0.5, 0.5, 1.0]);
    fb.composite_sdf_quad_blend(
        [4.0, 4.0, 24.0, 24.0],
        [0.0; 4],
        2.0,
        LinearRgba::new(0.4, 0.4, 0.4, 1.0),
        None,
        BlendMode::Multiply,
    );
    assert!((fb.pixel(16, 16)[0] - 0.2).abs() < 1e-5);

    fb.clear([0.5, 0.5, 0.5, 1.0]);
    fb.composite_sdf_quad_blend(
        [4.0, 4.0, 24.0, 24.0],
        [0.0; 4],
        2.0,
        LinearRgba::new(0.4, 0.4, 0.4, 1.0),
        None,
        BlendMode::Screen,
    );
    assert!((fb.pixel(16, 16)[0] - 0.7).abs() < 1e-5);

    fb.clear([0.25, 0.75, 0.5, 1.0]);
    fb.composite_sdf_quad_blend(
        [4.0, 4.0, 24.0, 24.0],
        [0.0; 4],
        2.0,
        LinearRgba::new(0.5, 0.5, 0.5, 1.0),
        None,
        BlendMode::Overlay,
    );
    let ov = fb.pixel(16, 16);
    assert!((ov[0] - 0.25).abs() < 1e-5 && (ov[1] - 0.75).abs() < 1e-5);

    fb.clear([0.0, 0.0, 0.0, 1.0]);
    fb.composite_top_specular(
        [4.0, 4.0, 24.0, 24.0],
        [4.0; 4],
        LinearRgba::new(1.0, 1.0, 1.0, 0.5),
    );
    assert!(fb.pixel(16, 4)[0] > 0.4);
    assert_eq!(
        (fb.pixel(16, 16), fb.pixel(16, 27)),
        ([0.0, 0.0, 0.0, 1.0], [0.0, 0.0, 0.0, 1.0])
    );
}

#[test]
fn clear_rect_and_write_srgb_rgba8_rect_match_full_inside_rect_and_preserve_outside() {
    let mut fb = LinearFramebuffer::new(64, 48);
    fb.clear_parallel(LinearRgba::new(0.1, 0.2, 0.3, 1.0));
    fb.composite_sdf_quad(
        [8.0, 8.0, 48.0, 32.0],
        4.0,
        [0.8, 0.4, 0.2, 1.0],
        [0.0; 4],
        0.0,
    );
    let full = fb.to_srgb_rgba8(true);

    let sentinel = [0xAAu8, 0x55, 0x33, 0xFF];
    let mut partial: Vec<u8> = sentinel.iter().copied().cycle().take(64 * 48 * 4).collect();
    let rect = [12, 10, 20, 16];
    fb.write_srgb_rgba8_rect(rect, true, &mut partial);

    for y in 0..48u32 {
        for x in 0..64u32 {
            let i = ((y * 64 + x) * 4) as usize;
            let inside =
                x >= rect[0] && x < rect[0] + rect[2] && y >= rect[1] && y < rect[1] + rect[3];
            if inside {
                assert_eq!(&partial[i..i + 4], &full[i..i + 4]);
            } else {
                assert_eq!(&partial[i..i + 4], &sentinel);
            }
        }
    }

    fb.clear_rect_parallel([20, 14, 10, 8], LinearRgba::new(0.0, 1.0, 0.0, 1.0));
    assert!((fb.pixel(25, 18)[1] - 1.0).abs() < 1e-5);
    assert!(fb.pixel(19, 18)[0] > 0.5);
}

#[test]
fn clipped_solid_and_gradient_quads_match_unclipped_inside_clip() {
    let clip = Rect {
        x: 14.0,
        y: 12.0,
        w: 36.0,
        h: 28.0,
    };
    let rect = [4.0, 4.0, 56.0, 48.0];
    let radii = [8.0, 12.0, 6.0, 10.0];
    let border = Some((LinearRgba::new(1.0, 0.9, 0.2, 0.8), 2.0));

    for alpha in [1.0f32, 0.6] {
        let (mut unclipped, mut clipped) = (
            LinearFramebuffer::new(64, 56),
            LinearFramebuffer::new(64, 56),
        );
        unclipped.clear([0.1, 0.15, 0.2, 1.0]);
        clipped.clear([0.1, 0.15, 0.2, 1.0]);
        let fill = LinearRgba::new(0.25, 0.7, 0.4, alpha);
        unclipped.composite_sdf_quad_blend(rect, radii, 2.0, fill, border, BlendMode::SrcOver);
        clipped.set_clip_rect(Some(clip));
        clipped.composite_sdf_quad_blend(rect, radii, 2.0, fill, border, BlendMode::SrcOver);
        for y in 0..56u32 {
            for x in 0..64u32 {
                let inside = (x as f32 + 0.5) >= clip.x
                    && (x as f32 + 0.5) < clip.x + clip.w
                    && (y as f32 + 0.5) >= clip.y
                    && (y as f32 + 0.5) < clip.y + clip.h;
                let expected = if inside {
                    unclipped.pixel(x, y)
                } else {
                    [0.1, 0.15, 0.2, 1.0]
                };
                assert_eq!(clipped.pixel(x, y), expected);
            }
        }
    }

    for alpha in [1.0f32, 0.5] {
        let paint = Paint::Gradient(Gradient::Linear {
            start: Point { x: 4.0, y: 4.0 },
            end: Point { x: 60.0, y: 52.0 },
            stops: [
                ColorStop {
                    offset: 0.0,
                    rgba: [0.9, 0.2, 0.1, alpha],
                },
                ColorStop {
                    offset: 1.0,
                    rgba: [0.1, 0.4, 0.95, alpha],
                },
            ]
            .into(),
        });
        let (mut unclipped, mut clipped) = (
            LinearFramebuffer::new(64, 56),
            LinearFramebuffer::new(64, 56),
        );
        unclipped.clear([0.05, 0.1, 0.15, 1.0]);
        clipped.clear([0.05, 0.1, 0.15, 1.0]);
        let b = morf_geometry::Border::solid([1.0, 0.9, 0.2, 0.8], 2.0);
        unclipped.composite_sdf_quad_paint(rect, radii, 2.0, &paint, Some(&b));
        clipped.set_clip_rect(Some(clip));
        clipped.composite_sdf_quad_paint(rect, radii, 2.0, &paint, Some(&b));
        for y in 0..56u32 {
            for x in 0..64u32 {
                let inside = (x as f32 + 0.5) >= clip.x
                    && (x as f32 + 0.5) < clip.x + clip.w
                    && (y as f32 + 0.5) >= clip.y
                    && (y as f32 + 0.5) < clip.y + clip.h;
                let expected = if inside {
                    unclipped.pixel(x, y)
                } else {
                    [0.05, 0.1, 0.15, 1.0]
                };
                for (got, want) in clipped.pixel(x, y).iter().zip(expected) {
                    assert!((got - want).abs() < 1e-5);
                }
            }
        }
    }
}

#[test]
fn zero_div_write_srgb_rgba8_rect_and_opaque_fast_path() {
    let mut fb = LinearFramebuffer::new(300, 256);
    fb.clear_parallel(LinearRgba::new(0.5, 0.25, 0.75, 1.0));
    fb.pixels[1] = [0.25, 0.125, 0.375, 0.5];
    let full = fb.to_srgb_rgba8(true);
    let mut rect_out = vec![0u8; full.len()];
    fb.write_srgb_rgba8_rect([50, 40, 120, 90], true, &mut rect_out);
    for y in 40..130usize {
        for x in 50..170usize {
            let i = (y * 300 + x) * 4;
            assert_eq!(&rect_out[i..i + 4], &full[i..i + 4]);
        }
    }
    let no_dither = fb.to_srgb_rgba8(false);
    assert_eq!(&no_dither[0..3], &no_dither[4..7]);
    assert_eq!((no_dither[3], no_dither[7]), (255, 128));
}

#[test]
fn tile_grid_span_merging_blur_dilation_and_blit_rect_from() {
    let mut grid = TileGrid::new(300, 180);
    assert!(grid.is_empty() && grid.dirty_ratio() == 0.0);
    grid.mark_rect([10, 10, 20, 20]);
    grid.mark_rect([70, 10, 20, 20]);
    grid.mark_rect([260, 10, 30, 20]);
    assert_eq!(
        grid.iter_dirty_spans().collect::<Vec<_>>(),
        vec![[0, 0, 128, 64], [256, 0, 44, 64]]
    );
    assert!(grid.intersects_rect([64, 0, 10, 10]) && !grid.intersects_rect([130, 0, 50, 50]));

    grid.clear();
    assert!(grid.is_empty());
    grid.mark_rect([130, 70, 10, 10]);
    grid.dilate_for_blur(16);
    assert_eq!(
        grid.iter_dirty_spans().collect::<Vec<_>>(),
        vec![[64, 0, 192, 64], [64, 64, 192, 64], [64, 128, 192, 52]]
    );
    assert!((grid.dirty_ratio() - 9.0 / 15.0).abs() < 1e-5);

    let (mut src, mut dst) = (
        LinearFramebuffer::new(32, 24),
        LinearFramebuffer::new(32, 24),
    );
    for y in 0..24u32 {
        for x in 0..32u32 {
            src.pixels[(y * 32 + x) as usize] = [x as f32 / 32.0, y as f32 / 24.0, 0.5, 1.0];
        }
    }
    dst.clear([0.9, 0.1, 0.2, 1.0]);
    let r = [6, 4, 14, 10];
    dst.blit_rect_from(&src, r);
    for y in 0..24u32 {
        for x in 0..32u32 {
            let inside = x >= r[0] && x < r[0] + r[2] && y >= r[1] && y < r[1] + r[3];
            assert_eq!(
                dst.pixel(x, y),
                if inside {
                    src.pixel(x, y)
                } else {
                    [0.9, 0.1, 0.2, 1.0]
                }
            );
        }
    }

    let mut max_grid = TileGrid::new(u32::MAX, 64);
    max_grid.mark_rect([u32::MAX - 10, 0, 10, 10]);
    assert_eq!(
        max_grid.iter_dirty_spans().collect::<Vec<_>>(),
        vec![[u32::MAX - 63, 0, 63, 64]]
    );
}

#[test]
fn cpu_fill_exact_area_and_fill_rules() {
    use morf_geometry::vector::FillRule;
    // Exact-area subpixel coverage: a rect starting at x = 10.1 covers 0.9 of column 10 (impossible with 2x2 RGSS).
    let mut fb = LinearFramebuffer::new(32, 32);
    let mut frac = Path::new();
    frac.rect(Rect {
        x: 10.1,
        y: 10.0,
        w: 10.0,
        h: 10.0,
    });
    fb.composite_draw_list(
        &[Draw::fill(frac, Paint::Solid([1.0, 1.0, 1.0, 1.0]))],
        None,
    );
    assert!(
        (fb.pixel(10, 15)[3] - 0.9).abs() < 1e-4,
        "expected exact 0.9 coverage, got {}",
        fb.pixel(10, 15)[3]
    );
    assert!(
        (fb.pixel(20, 15)[3] - 0.1).abs() < 1e-4,
        "expected exact 0.1 coverage, got {}",
        fb.pixel(20, 15)[3]
    );

    // Same-winding concentric rects: NonZero keeps inner solid (winding = 2); EvenOdd cuts a hole.
    let mut concentric = Path::new();
    concentric
        .rect(Rect {
            x: 2.0,
            y: 2.0,
            w: 28.0,
            h: 28.0,
        })
        .rect(Rect {
            x: 10.0,
            y: 10.0,
            w: 12.0,
            h: 12.0,
        });
    fb.clear([0.0; 4]);
    fb.composite_draw_list(
        &[Draw::fill_with_rule(
            concentric.clone(),
            Paint::Solid([0.0, 1.0, 0.0, 1.0]),
            FillRule::NonZero,
        )],
        None,
    );
    assert!(
        (fb.pixel(16, 16)[1] - 1.0).abs() < 1e-5,
        "NonZero same-winding nested ring must stay filled"
    );
    fb.clear([0.0; 4]);
    fb.composite_draw_list(
        &[Draw::fill_with_rule(
            concentric,
            Paint::Solid([0.0, 1.0, 0.0, 1.0]),
            FillRule::EvenOdd,
        )],
        None,
    );
    assert_eq!(
        fb.pixel(16, 16)[3],
        0.0,
        "EvenOdd same-winding nested ring must cut hole"
    );
    assert!((fb.pixel(5, 5)[1] - 1.0).abs() < 1e-5);

    // Self-intersecting 5-point pentagram: center pentagon has winding 2 (NonZero filled, EvenOdd empty).
    let mut star = Path::new();
    let pts: Vec<Point> = (0..5)
        .map(|i| {
            let a =
                (i * 2 % 5) as f32 * core::f32::consts::TAU / 5.0 - core::f32::consts::FRAC_PI_2;
            Point {
                x: 16.0 + 13.0 * a.cos(),
                y: 16.0 + 13.0 * a.sin(),
            }
        })
        .collect();
    star.move_to(pts[0]);
    for &p in &pts[1..] {
        star.line_to(p);
    }
    star.close();
    fb.clear([0.0; 4]);
    fb.composite_draw_list(
        &[Draw::fill_with_rule(
            star.clone(),
            Paint::Solid([1.0, 0.0, 0.0, 1.0]),
            FillRule::NonZero,
        )],
        None,
    );
    assert!(
        (fb.pixel(16, 16)[0] - 1.0).abs() < 1e-5,
        "NonZero pentagram center must be filled"
    );
    fb.clear([0.0; 4]);
    fb.composite_draw_list(
        &[Draw::fill_with_rule(
            star,
            Paint::Solid([1.0, 0.0, 0.0, 1.0]),
            FillRule::EvenOdd,
        )],
        None,
    );
    assert_eq!(
        fb.pixel(16, 16)[3],
        0.0,
        "EvenOdd pentagram center must be empty"
    );
}

#[test]
fn tile_grid_extract_damage_rects_disjoint_bounded_and_full_threshold() {
    let overlaps = |a: [u32; 4], b: [u32; 4]| {
        a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3]
    };
    let verify = |inputs: &[[u32; 4]], out: &[[u32; 4]], max_rects: usize| {
        assert!(
            !out.is_empty() && out.len() <= max_rects,
            "len={} > {max_rects}",
            out.len()
        );
        for i in 0..out.len() {
            for j in (i + 1)..out.len() {
                assert!(
                    !overlaps(out[i], out[j]),
                    "overlapping damage rects {:?} vs {:?}",
                    out[i],
                    out[j]
                );
            }
        }
        for &r in inputs {
            // Every pixel in r must be covered by some output rect.
            for py in [r[1], r[1] + r[3] - 1] {
                for px in [r[0], r[0] + r[2] - 1] {
                    assert!(
                        out.iter().any(|o| px >= o[0]
                            && px < o[0] + o[2]
                            && py >= o[1]
                            && py < o[1] + o[3]),
                        "pixel ({px},{py}) of input {r:?} missed by {out:?}"
                    );
                }
            }
        }
    };

    // (a) 64 disjoint rects in an 8x8 grid inside 1920x1080 -> <= 16 disjoint covering rects.
    let mut grid = TileGrid::new(1920, 1080);
    let rects_64: Vec<[u32; 4]> = (0..64)
        .map(|i| [16 + (i % 8) * 130, 16 + (i / 8) * 130, 12, 12])
        .collect();
    for &r in &rects_64 {
        grid.mark_rect(r);
    }
    let mut out = Vec::new();
    assert!(grid.extract_damage_rects(16, 0.55, &mut out));
    verify(&rects_64, &out, 16);

    // (b) 20 rects in 2 vertical columns across 10 rows (X-banding beats Y-banding cleanly!).
    grid.clear();
    let cols_20: Vec<[u32; 4]> = (0..10)
        .flat_map(|row| [[10, 10 + row * 96, 16, 16], [1820, 10 + row * 96, 16, 16]])
        .collect();
    for &r in &cols_20 {
        grid.mark_rect(r);
    }
    assert!(grid.extract_damage_rects(16, 0.55, &mut out));
    verify(&cols_20, &out, 16);
    let area: u64 = out.iter().map(|r| u64::from(r[2]) * u64::from(r[3])).sum();
    assert!(
        area < 1920 * 1080 / 20,
        "two vertical columns must not bloat horizontally, area={area}"
    );

    // (c) >16 horizontal bands (20 disjoint rows) -> <= 16 disjoint strips.
    grid.resize(640, 2000);
    let stripes_20: Vec<[u32; 4]> = (0..20).map(|i| [20, 10 + i * 96, 80, 14]).collect();
    for &r in &stripes_20 {
        grid.mark_rect(r);
    }
    assert!(grid.extract_damage_rects(16, 0.55, &mut out));
    verify(&stripes_20, &out, 16);

    // (d) >55% dirty area triggers full-repaint fallback (returns false, clears out).
    grid.resize(1000, 1000);
    grid.mark_rect([0, 0, 600, 1000]); // 60% > 55%
    assert!(!grid.extract_damage_rects(16, 0.55, &mut out));
    assert!(out.is_empty());

    // (e) Blur dilation expands tight bounds across dilated tiles.
    grid.resize(300, 180);
    grid.mark_rect([130, 70, 10, 10]);
    grid.dilate_for_blur(16);
    assert!(grid.extract_damage_rects(16, 0.75, &mut out));
    verify(&[[64, 0, 192, 180]], &out, 16);

    // (f) T-shape / wide-over-split-row pattern must stay strictly pairwise disjoint.
    grid.resize(512, 512);
    let t_shape = [[0, 0, 192, 64], [0, 64, 64, 10], [128, 64, 128, 10]];
    for &r in &t_shape {
        grid.mark_rect(r);
    }
    assert!(grid.extract_damage_rects(16, 0.55, &mut out));
    verify(&t_shape, &out, 16);
}

#[test]
fn hoisted_arc_and_wedge_match_scalar_sd_oracle_and_scratch_resize_is_bit_exact() {
    use morf_gpu::fill::{composite_arc_into_masked, composite_wedge_into_masked};

    fn len2(x: f32, y: f32) -> f32 {
        (x * x + y * y).sqrt()
    }

    fn oracle_sd_arc(
        px: f32,
        py: f32,
        start: f32,
        sweep: f32,
        ra: f32,
        rb: f32,
        round_caps: bool,
    ) -> f32 {
        let (s, c) = (start + sweep * 0.5).sin_cos();
        let (sx, cy) = (sweep.abs() * 0.5)
            .clamp(1e-4, core::f32::consts::PI)
            .sin_cos();
        let (qx, qy) = ((px * s - py * c).abs(), px * c + py * s);
        if cy * qx > sx * qy {
            let (dx, dy) = (qx - sx * ra, qy - cy * ra);
            if round_caps {
                return len2(dx, dy) - rb;
            }
            return len2(
                ((dx * sx + dy * cy).abs() - rb).max(0.0),
                (dx * cy - dy * sx).max(0.0),
            );
        }
        (len2(qx, qy) - ra).abs() - rb
    }

    fn oracle_sd_wedge(px: f32, py: f32, start: f32, sweep: f32, r: f32) -> f32 {
        let ap = (sweep.abs() * 0.5).clamp(1e-4, core::f32::consts::PI);
        if ap >= core::f32::consts::PI - 1e-4 {
            return len2(px, py) - r;
        }
        let (s, c) = (start + sweep * 0.5).sin_cos();
        let (sx, cy) = ap.sin_cos();
        let (qx, qy) = ((px * s - py * c).abs(), px * c + py * s);
        let l = len2(qx, qy) - r;
        let proj = (qx * sx + qy * cy).clamp(0.0, r);
        let m = len2(qx - sx * proj, qy - cy * proj);
        let side = cy * qx - sx * qy;
        l.max(
            m * if side > 0.0 {
                1.0
            } else if side < 0.0 {
                -1.0
            } else {
                0.0
            },
        )
    }

    let (w, h) = (128u32, 128u32);
    let paint = Paint::Solid([0.3, 0.75, 0.95, 0.85]);
    for &round_caps in &[true, false] {
        let mut fast = LinearFramebuffer::new(w, h);
        fast.clear([0.05, 0.06, 0.08, 1.0]);
        let mut oracle = fast.clone();
        let (cx, cy, radius, start, sweep, thick) =
            (64.25f32, 63.75f32, 42.0f32, -2.1f32, 3.8f32, 5.5f32);
        composite_arc_into_masked(
            &mut fast.pixels,
            w,
            h,
            Point { x: cx, y: cy },
            radius,
            start,
            sweep,
            thick,
            round_caps,
            &paint,
            None,
            &[],
        );
        let (rb, weight, ra) = (thick.max(1.0) * 0.5, thick.min(1.0), radius.max(0.5));
        let pm = [0.3 * 0.85, 0.75 * 0.85, 0.95 * 0.85, 0.85];
        for py in 0..h as usize {
            for px in 0..w as usize {
                let cov = (0.5
                    - oracle_sd_arc(
                        px as f32 + 0.5 - cx,
                        py as f32 + 0.5 - cy,
                        start,
                        sweep,
                        ra,
                        rb,
                        round_caps,
                    ))
                .clamp(0.0, 1.0)
                    * weight;
                if cov > 0.0 {
                    let dst = &mut oracle.pixels[py * w as usize + px];
                    let inv = 1.0 - pm[3] * cov;
                    *dst = [
                        pm[0] * cov + dst[0] * inv,
                        pm[1] * cov + dst[1] * inv,
                        pm[2] * cov + dst[2] * inv,
                        pm[3] * cov + dst[3] * inv,
                    ];
                }
            }
        }
        for i in 0..fast.pixels.len() {
            for c in 0..4 {
                assert!(
                    (fast.pixels[i][c] - oracle.pixels[i][c]).abs() <= 1e-6,
                    "arc mismatch round_caps={round_caps} px={i} ch={c}"
                );
            }
        }
    }

    for &sweep in &[2.4f32, core::f32::consts::TAU] {
        let mut fast = LinearFramebuffer::new(w, h);
        fast.clear([0.05, 0.06, 0.08, 1.0]);
        let mut oracle = fast.clone();
        let (cx, cy, radius, start) = (64.0f32, 64.0f32, 44.0f32, -1.2f32);
        composite_wedge_into_masked(
            &mut fast.pixels,
            w,
            h,
            Point { x: cx, y: cy },
            radius,
            start,
            sweep,
            &paint,
            None,
            &[],
        );
        let pm = [0.3 * 0.85, 0.75 * 0.85, 0.95 * 0.85, 0.85];
        for py in 0..h as usize {
            for px in 0..w as usize {
                let cov = (0.5
                    - oracle_sd_wedge(
                        px as f32 + 0.5 - cx,
                        py as f32 + 0.5 - cy,
                        start,
                        sweep,
                        radius,
                    ))
                .clamp(0.0, 1.0);
                if cov > 0.0 {
                    let dst = &mut oracle.pixels[py * w as usize + px];
                    let inv = 1.0 - pm[3] * cov;
                    *dst = [
                        pm[0] * cov + dst[0] * inv,
                        pm[1] * cov + dst[1] * inv,
                        pm[2] * cov + dst[2] * inv,
                        pm[3] * cov + dst[3] * inv,
                    ];
                }
            }
        }
        for i in 0..fast.pixels.len() {
            for c in 0..4 {
                assert!(
                    (fast.pixels[i][c] - oracle.pixels[i][c]).abs() <= 1e-6,
                    "wedge mismatch sweep={sweep} px={i} ch={c}"
                );
            }
        }
    }

    // Reused scratch + in-place resize must match a fresh LinearFramebuffer bit-for-bit.
    let mut reused = LinearFramebuffer::new(160, 120);
    let draw_scene = |fb: &mut LinearFramebuffer| {
        fb.clear([0.04, 0.05, 0.06, 1.0]);
        let mut p = Path::new();
        p.move_to(Point { x: 10.0, y: 10.0 })
            .line_to(Point { x: 80.0, y: 20.0 })
            .line_to(Point { x: 50.0, y: 80.0 })
            .close();
        let ops = [
            Draw::fill(p.clone(), Paint::Solid([0.2, 0.5, 0.8, 0.7])),
            Draw::stroke(
                p,
                Paint::Solid([0.9, 0.8, 0.2, 1.0]),
                StrokeStyle {
                    width: 2.5,
                    cap: Cap::Round,
                    join: Join::Round,
                    ..StrokeStyle::default()
                },
            ),
            Draw::Polyline {
                points: vec![
                    (Point { x: 12.0, y: 70.0 }, 2.0),
                    (Point { x: 76.0, y: 40.0 }, 2.0),
                ],
                paint: Paint::Solid([0.9, 0.3, 0.4, 1.0]),
                cap: Cap::Round,
            },
        ];
        fb.composite_draw_list(&ops, None);
        fb.composite_backdrop_blur(
            [20.0, 20.0, 50.0, 50.0],
            [4.0; 4],
            4.0,
            LinearRgba::new(0.1, 0.1, 0.2, 0.3),
        );
    };
    draw_scene(&mut reused);
    let cap_before = reused.pixels.capacity();
    reused.resize(96, 96);
    assert!(
        reused.pixels.capacity() >= cap_before,
        "shrink resize must preserve pixel capacity"
    );
    assert!(
        reused.pixels.iter().all(|&p| p == [0.0; 4]),
        "resize must clear stale pixels to transparent black"
    );
    draw_scene(&mut reused);
    let mut fresh = LinearFramebuffer::new(96, 96);
    draw_scene(&mut fresh);
    assert_eq!(
        reused, fresh,
        "resized framebuffer with reused scratch must equal fresh framebuffer bit-for-bit"
    );
}

use morf_text::*;

#[test]
fn line_breaker_readout_and_bounded_lru_atlas() {
    let lines = break_lines("Hello\u{00A0}World 東京", 80.0, |_| 10.0);
    assert_eq!(lines.len(), 2);
    assert_eq!(
        break_lines("   ", 80.0, |_| 10.0),
        break_lines("", 80.0, |_| 10.0)
    );
    assert_eq!(caret_at_x("abcd", 16.0, |_| 10.0), 2);

    let mut r = LiveReadout::new(ReadoutAlign::End);
    r.reserve("-88.8 dB", |_| 8.0);
    assert!(r.set_text("-6.0 dB", |_| 8.0));
    assert!(!r.set_text("-6.0 dB", |_| 8.0));
    assert!((r.draw_offset_x() - 8.0).abs() < 1e-4);

    let mut atlas = GlyphAtlas::new(16, 16, 1, 512);
    for g in 0..8u32 {
        assert!(
            atlas
                .insert(
                    GlyphKey {
                        font_id: 1,
                        glyph_id: g,
                        size_q6: 16
                    },
                    12,
                    12,
                    &[1u8; 144]
                )
                .is_some()
        );
    }
    assert!(atlas.bytes_used() <= 512);
    assert!(atlas.evictions >= 1);
}

#[test]
fn arabic_letters_join_and_then_turn_around() {
    use morf_text::visual_order;
    // Meem initial, reh final, hah initial, beh medial, alef final.
    assert_eq!(
        visual_order("مرحبا"),
        "\u{FE8E}\u{FE92}\u{FEA3}\u{FEAE}\u{FEE3}"
    );
    // Lam and alef are one shape, joined to the seen before them; the meem after stands alone.
    assert_eq!(visual_order("سلام"), "\u{FEE1}\u{FEFC}\u{FEB3}");
    assert_eq!(visual_order("Bass 808"), "Bass 808");
}

#[test]
fn bidi_visual_and_unicode_cluster_widths() {
    assert_eq!(reorder_bidi_visual("שלום"), "םולש");
    assert_eq!(reorder_bidi_visual("שָׁלוֹם"), "םוֹלשָׁ");
    assert_eq!(reorder_bidi_visual("Gain: שלום 12dB"), "Gain: םולש 12dB");
    assert_eq!(reorder_bidi_visual("שלום 440Hz עולם"), "םלוע 440Hz םולש");
    let w_plain = measure_text_advance_px("שלום", 14.0);
    let w_niqqud = measure_text_advance_px("שָׁלוֹם", 14.0);
    let w_latin = measure_text_advance_px("test", 14.0);
    assert!((w_plain - w_latin).abs() < 1e-4 && (w_niqqud - w_plain).abs() < 1e-4);
    assert!((measure_text_advance_px("東京", 14.0) - 28.0).abs() < 1e-4);
    assert!((measure_text_advance_px("🎛️", 14.0) - 14.0).abs() < 1e-4);
    assert_eq!(reorder_bidi_visual("(שלום)"), "(םולש)");
    assert_eq!(reorder_bidi_visual("עוצמה -12.5 dB"), "-12.5 dB המצוע");
    assert_eq!(reorder_bidi_visual("مرحبا ١٢٣"), "١٢٣ ابحرم");
    assert_eq!(reorder_bidi_visual("مرحبا -١٢٣"), "-١٢٣ ابحرم");
    assert!(measure_text_advance_px("\u{05BE}", 14.0) > 0.0);
    assert!((measure_text_advance_px("ab\ncdef", 10.0) - 22.4).abs() < 1e-4);
}

#[test]
fn truncate_ellipsis_fits_and_truncates_on_char_boundary() {
    assert_eq!(truncate_ellipsis("hello", 50.0, |_| 10.0), "hello");
    assert_eq!(truncate_ellipsis("abcdef", 40.0, |_| 10.0), "abc\u{2026}");
    assert_eq!(truncate_ellipsis("héllo🎉", 30.0, |_| 10.0), "hé\u{2026}");
    assert_eq!(truncate_ellipsis("ab", 10.0, |_| 10.0), "\u{2026}");
    assert_eq!(truncate_ellipsis("ab", 5.0, |_| 10.0), "");
    assert_eq!(truncate_ellipsis("ab", f32::NAN, |_| 10.0), "");
    assert_eq!(truncate_ellipsis("", 10.0, |_| 10.0), "");
}

#[test]
fn wrap_lines_handles_hard_breaks_word_wrap_and_max_lines_ellipsis() {
    let meas = |s: &str| s.chars().count() as f32 * 10.0;
    assert_eq!(
        wrap_lines("one two three", 70.0, None, meas),
        vec!["one two", "three"]
    );
    assert_eq!(
        wrap_lines("alpha\nbeta\n\ngamma", 100.0, None, meas),
        vec!["alpha", "beta", "", "gamma"]
    );
    assert_eq!(
        wrap_lines("first line\nsecond line\nthird line", 200.0, Some(2), meas),
        vec!["first line", "second line\u{2026}"]
    );
    assert_eq!(
        wrap_lines("hello world extra", 50.0, Some(2), meas),
        vec!["hello", "worl\u{2026}"]
    );
    assert_eq!(
        wrap_lines("anything", 50.0, Some(0), meas),
        Vec::<String>::new()
    );
    assert_eq!(
        wrap_lines("ab cd", f32::NAN, None, meas),
        vec!["a", "b", "c", "d"]
    );
    assert_eq!(
        wrap_lines("ab cd", f32::INFINITY, None, meas),
        vec!["ab cd"]
    );
}

#[test]
fn raster_glyph_cache_hits_and_lru_evicts() {
    let mut cache = RasterGlyphCache::new(2);
    let mk = |gid: u16| RasterGlyphKey::new(0xDEAD_BEEF, gid, 16.0, 0, 0);
    let glyph = |w: usize| CachedGlyph {
        width: w,
        height: 8,
        bearing_x: 1,
        bearing_y: 7,
        alpha: vec![255; w * 8],
    };

    let mut calls = 0usize;
    let g1 = cache
        .get_or_rasterize(mk(1), || {
            calls += 1;
            Some(glyph(4))
        })
        .expect("g1");
    assert_eq!((g1.width, calls), (4, 1));
    let g1_hit = cache
        .get_or_rasterize(mk(1), || {
            calls += 1;
            Some(glyph(99))
        })
        .expect("g1 hit");
    assert_eq!((g1_hit.width, calls, cache.hits), (4, 1, 1));

    assert!(
        cache
            .get_or_rasterize(mk(2), || {
                calls += 1;
                Some(glyph(5))
            })
            .is_some()
    );
    assert!(cache.get(mk(1)).is_some());
    assert!(
        cache
            .get_or_rasterize(mk(3), || {
                calls += 1;
                Some(glyph(6))
            })
            .is_some()
    );
    assert_eq!((cache.len(), cache.evictions), (2, 1));
    assert!(cache.get(mk(2)).is_none() && cache.get(mk(1)).is_some() && cache.get(mk(3)).is_some());
}

#[test]
fn quantize_subpixel_x_phases_and_threshold() {
    assert_eq!(quantize_subpixel_x(10.0, 14.0), (10, 0));
    assert_eq!(quantize_subpixel_x(10.25, 14.0), (10, 1));
    assert_eq!(quantize_subpixel_x(10.50, 14.0), (10, 2));
    assert_eq!(quantize_subpixel_x(10.75, 14.0), (10, 3));
    assert_eq!(quantize_subpixel_x(10.90, 14.0), (11, 0));
    assert_eq!(quantize_subpixel_x(-0.25, 14.0), (-1, 3));
    assert_eq!(quantize_subpixel_x(-0.75, 14.0), (-1, 1));
    assert_eq!(quantize_subpixel_x(10.50, 48.0), (10, 2));
    assert_eq!(quantize_subpixel_x(10.25, 48.1), (10, 0));
    assert_eq!(quantize_subpixel_x(10.75, 64.0), (11, 0));
    assert_eq!(quantize_subpixel_x(f32::NAN, 16.0), (0, 0));
    assert_eq!(quantize_subpixel_x(f32::INFINITY, 16.0), (0, 0));
}

#[test]
fn raster_glyph_key_keeps_the_quarter_pixel_phase_and_quantize_saturates() {
    let k = |phase: u8| RasterGlyphKey::new(1, 1, 16.0, 0, phase);
    // Phases are 2 bits: 7 is phase 3, and each phase is its own bitmap.
    assert_eq!(k(7), k(3));
    assert!((0..4).all(|a| (0..4).all(|b| (a == b) == (k(a) == k(b)))));
    assert_eq!(quantize_subpixel_x(1e30, 16.0), (i32::MAX, 0));
    assert_eq!(quantize_subpixel_x(-1e30, 16.0), (i32::MIN, 0));
    assert_eq!(quantize_subpixel_x(i32::MAX as f32, 16.0), (i32::MAX, 0));
    assert_eq!(quantize_subpixel_x(i32::MIN as f32, 16.0), (i32::MIN, 0));
}

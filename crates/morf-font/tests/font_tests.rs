#![forbid(unsafe_code)]

use morf_font::{
    BBox, Contour, FontError, FontFace, GlyphOutline, GposTable, KernTable, Point, RasterScratch,
    Segment, rasterize_outline, rasterize_outline_subpixel,
};

fn pack_sfnt(ver: u32, tables: Vec<([u8; 4], Vec<u8>)>) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&ver.to_be_bytes());
    out.extend_from_slice(&(tables.len() as u16).to_be_bytes());
    out.extend_from_slice(&[0u8; 6]);
    let mut off = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        out.extend_from_slice(tag);
        for v in [0u32, off as u32, data.len() as u32] {
            out.extend_from_slice(&v.to_be_bytes());
        }
        off += (data.len() + 3) & !3;
    }
    for (_, data) in tables {
        out.extend_from_slice(&data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    out
}

fn base_tables(
    num_glyphs: u16,
    hmtx_entries: &[(u16, i16)],
    cmap: Vec<u8>,
) -> Vec<([u8; 4], Vec<u8>)> {
    let (mut head, mut hhea, mut maxp, mut hmtx) =
        (vec![0u8; 54], vec![0u8; 36], vec![0u8; 6], Vec::new());
    head[18..20].copy_from_slice(&1000u16.to_be_bytes());
    head[50..52].copy_from_slice(&1i16.to_be_bytes());
    hhea[4..6].copy_from_slice(&800i16.to_be_bytes());
    hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes());
    hhea[34..36].copy_from_slice(&(hmtx_entries.len() as u16).to_be_bytes());
    maxp[4..6].copy_from_slice(&num_glyphs.to_be_bytes());
    for &(adv, lsb) in hmtx_entries {
        hmtx.extend_from_slice(&adv.to_be_bytes());
        hmtx.extend_from_slice(&lsb.to_be_bytes());
    }
    vec![
        (*b"cmap", cmap),
        (*b"head", head),
        (*b"hhea", hhea),
        (*b"hmtx", hmtx),
        (*b"maxp", maxp),
    ]
}

fn build_cmap_fmt4_single(ch: u16, gid: u16) -> Vec<u8> {
    let mut sub = Vec::new();
    for v in [4u16, 32, 0, 4, 2, 0, 0, ch, 0xFFFF, 0, ch, 0xFFFF] {
        sub.extend_from_slice(&v.to_be_bytes());
    }
    sub.extend_from_slice(&(gid.wrapping_sub(ch) as i16).to_be_bytes());
    sub.extend_from_slice(&1i16.to_be_bytes());
    sub.extend_from_slice(&[0; 4]);
    let mut cmap = Vec::new();
    for v in [0u16, 1, 3, 1] {
        cmap.extend_from_slice(&v.to_be_bytes());
    }
    cmap.extend_from_slice(&12u32.to_be_bytes());
    cmap.extend_from_slice(&sub);
    cmap
}

fn build_cmap_fmt12(groups: &[(u32, u32, u32)]) -> Vec<u8> {
    let mut sorted = groups.to_vec();
    sorted.sort_unstable_by_key(|&(s, _, _)| s);
    let mut sub = Vec::new();
    for v in [12u16, 0] {
        sub.extend_from_slice(&v.to_be_bytes());
    }
    for v in [(16 + sorted.len() * 12) as u32, 0, sorted.len() as u32] {
        sub.extend_from_slice(&v.to_be_bytes());
    }
    for (s, e, g) in sorted {
        for v in [s, e, g] {
            sub.extend_from_slice(&v.to_be_bytes());
        }
    }
    let mut cmap = Vec::new();
    for v in [0u16, 1, 3, 10] {
        cmap.extend_from_slice(&v.to_be_bytes());
    }
    cmap.extend_from_slice(&12u32.to_be_bytes());
    cmap.extend_from_slice(&sub);
    cmap
}

fn build_triangle_glyf_loca(num_glyphs: u16) -> (Vec<u8>, Vec<u8>) {
    let mut g1 = Vec::new();
    for v in [1i16, 100, 0, 500, 800] {
        g1.extend_from_slice(&v.to_be_bytes());
    }
    for v in [2u16, 0] {
        g1.extend_from_slice(&v.to_be_bytes());
    }
    g1.extend_from_slice(&[0x01, 0x01, 0x01]);
    for v in [100i16, 400, -200, 0, 0, 800] {
        g1.extend_from_slice(&v.to_be_bytes());
    }
    while g1.len() % 4 != 0 {
        g1.push(0);
    }
    let mut loca = vec![0u8; 8];
    for _ in 1..num_glyphs {
        loca.extend_from_slice(&(g1.len() as u32).to_be_bytes());
    }
    (g1, loca)
}

fn cff_index(items: &[&[u8]]) -> Vec<u8> {
    let mut out = (items.len() as u16).to_be_bytes().to_vec();
    if items.is_empty() {
        return out;
    }
    out.push(2);
    let mut off = 1u16;
    out.extend_from_slice(&off.to_be_bytes());
    for it in items {
        off += it.len() as u16;
        out.extend_from_slice(&off.to_be_bytes());
    }
    for it in items {
        out.extend_from_slice(it);
    }
    out
}

fn cff_i16(v: i16) -> [u8; 3] {
    let b = v.to_be_bytes();
    [28, b[0], b[1]]
}

fn fixed(v: f32) -> [u8; 4] {
    ((v * 65536.0).round() as i32).to_be_bytes()
}

fn build_fvar(axes: &[([u8; 4], f32, f32, f32)]) -> Vec<u8> {
    let mut buf = Vec::new();
    for v in [1u16, 0, 16, 2, axes.len() as u16, 20, 0, 0] {
        buf.extend_from_slice(&v.to_be_bytes());
    }
    for &(tag, min, def, max) in axes {
        buf.extend_from_slice(&tag);
        for v in [min, def, max] {
            buf.extend_from_slice(&fixed(v));
        }
        buf.extend_from_slice(&[0, 0, 1, 0]);
    }
    buf
}

fn build_kern_fmt0(pairs: &[(u16, u16, i16)]) -> Vec<u8> {
    let mut buf = Vec::new();
    for v in [
        0u16,
        1,
        0,
        (14 + pairs.len() * 6) as u16,
        0x0001,
        pairs.len() as u16,
        0,
        0,
        0,
    ] {
        buf.extend_from_slice(&v.to_be_bytes());
    }
    for &(l, r, v) in pairs {
        buf.extend_from_slice(&l.to_be_bytes());
        buf.extend_from_slice(&r.to_be_bytes());
        buf.extend_from_slice(&v.to_be_bytes());
    }
    buf
}

#[test]
fn parses_real_sfnt_ttf_and_rasterizes_antialiased_glyph() {
    let mut tables = base_tables(2, &[(500, 0), (600, 40)], build_cmap_fmt4_single(65, 1));
    let (glyf, loca) = build_triangle_glyf_loca(2);
    tables.extend([(*b"glyf", glyf), (*b"loca", loca)]);
    let face = FontFace::parse(&pack_sfnt(0x0001_0000, tables)).expect("parse ttf");
    let rast = rasterize_outline(
        &face
            .outline_char('A')
            .expect("outline")
            .expect("'A' mapped"),
        24.0,
    );
    assert!(
        rast.width > 5
            && rast.height > 10
            && rast.bitmap.contains(&255)
            && rast.bitmap.iter().any(|&a| a > 0 && a < 255)
    );
}

#[test]
fn cmap_format12_resolves_supplementary_plane_codepoint() {
    let mut tables = base_tables(
        2,
        &[(500, 0), (800, 0)],
        build_cmap_fmt12(&[(0x1F3B5, 0x1F3B5, 1)]),
    );
    let (glyf, loca) = build_triangle_glyf_loca(2);
    tables.extend([(*b"glyf", glyf), (*b"loca", loca)]);
    let face = FontFace::from_bytes(&pack_sfnt(0x0001_0000, tables)).expect("parse cmap12");
    assert_eq!((face.glyph_id('\u{1F3B5}'), face.glyph_id('Z')), (1, 0));
}

#[test]
fn cff_otf_type2_charstring_parses_and_rasterizes() {
    let mut cs1 = Vec::new();
    for v in [100i16, 100] {
        cs1.extend_from_slice(&cff_i16(v));
    }
    cs1.push(21);
    for v in [400i16, 0] {
        cs1.extend_from_slice(&cff_i16(v));
    }
    cs1.push(5);
    for v in [100i16, 200, -100, 400, -200, 100] {
        cs1.extend_from_slice(&cff_i16(v));
    }
    cs1.extend_from_slice(&[8, 14]);
    let (name_idx, str_idx, gsubr_idx) = (cff_index(&[b"TestOTF"]), cff_index(&[]), cff_index(&[]));
    let cs_off = (4
        + name_idx.len()
        + cff_index(&[&[28, 0, 0, 17]]).len()
        + str_idx.len()
        + gsubr_idx.len()) as i16;
    let mut top_dict = cff_i16(cs_off).to_vec();
    top_dict.push(17);
    let mut cff = vec![1, 0, 4, 1];
    for part in [
        name_idx,
        cff_index(&[&top_dict]),
        str_idx,
        gsubr_idx,
        cff_index(&[&[14], &cs1]),
    ] {
        cff.extend_from_slice(&part);
    }
    let mut tables = base_tables(2, &[(500, 0), (600, 50)], build_cmap_fmt4_single(65, 1));
    tables.push((*b"CFF ", cff));
    let face = FontFace::from_bytes(&pack_sfnt(0x4F54_544F, tables)).expect("parse otf");
    let rast = rasterize_outline(&face.outline_char('A').expect("ok").expect("'A'"), 32.0);
    assert!(
        rast.width > 10
            && rast.height > 10
            && rast.bitmap.contains(&255)
            && rast.bitmap.iter().any(|&a| a > 0 && a < 255)
    );
}

#[test]
fn fvar_gvar_hvar_shifts_outline_and_advance_width_on_wght() {
    let mut fvar = Vec::new();
    for v in [1u16, 0, 16, 2, 1, 20, 0, 0] {
        fvar.extend_from_slice(&v.to_be_bytes());
    }
    fvar.extend_from_slice(b"wght");
    for v in [400.0f32, 400.0, 700.0] {
        fvar.extend_from_slice(&((v * 65536.0) as i32).to_be_bytes());
    }
    fvar.extend_from_slice(&[0; 4]);

    let tdata = [0x00u8, 6, 0, 120, 60, 0, 0, 0, 0, 0x86];
    let mut g1_var = Vec::new();
    for v in [1u16, 10, tdata.len() as u16, 0xA000, 0x4000] {
        g1_var.extend_from_slice(&v.to_be_bytes());
    }
    g1_var.extend_from_slice(&tdata);
    let mut gvar = Vec::new();
    for v in [1u16, 0, 1, 0] {
        gvar.extend_from_slice(&v.to_be_bytes());
    }
    gvar.extend_from_slice(&32u32.to_be_bytes());
    for v in [2u16, 1] {
        gvar.extend_from_slice(&v.to_be_bytes());
    }
    for v in [32u32, 0, 0, g1_var.len() as u32] {
        gvar.extend_from_slice(&v.to_be_bytes());
    }
    gvar.extend_from_slice(&g1_var);

    let mut hvar = Vec::new();
    for v in [1u16, 0] {
        hvar.extend_from_slice(&v.to_be_bytes());
    }
    for v in [20u32, 0, 0, 0] {
        hvar.extend_from_slice(&v.to_be_bytes());
    }
    hvar.extend_from_slice(&1u16.to_be_bytes());
    hvar.extend_from_slice(&12u32.to_be_bytes());
    hvar.extend_from_slice(&1u16.to_be_bytes());
    hvar.extend_from_slice(&22u32.to_be_bytes());
    for v in [1u16, 1, 0, 0x4000, 0x4000, 2, 1, 1, 0, 0, 150] {
        hvar.extend_from_slice(&v.to_be_bytes());
    }

    let mut tables = base_tables(2, &[(500, 0), (600, 40)], build_cmap_fmt4_single(65, 1));
    let (glyf, loca) = build_triangle_glyf_loca(2);
    tables.extend([
        (*b"glyf", glyf),
        (*b"loca", loca),
        (*b"fvar", fvar),
        (*b"gvar", gvar),
        (*b"HVAR", hvar),
    ]);
    let face = FontFace::from_bytes(&pack_sfnt(0x0001_0000, tables)).expect("parse var font");
    assert!(
        (face.advance_width_for_axes(1, &[("wght", 400.0)]) - 600.0).abs() < 1e-3
            && (face.advance_width_for_axes(1, &[("wght", 700.0)]) - 750.0).abs() < 1e-3
    );
    assert!(
        face.rasterize_glyph_with_axes(1, 50.0, &[("wght", 700.0)])
            .expect("r700")
            .width
            > face
                .rasterize_glyph_with_axes(1, 50.0, &[("wght", 400.0)])
                .expect("r400")
                .width
    );
}

#[test]
fn gsub_type4_substitutes_home_ligature_and_gpos_type2_kerns() {
    let cmap = build_cmap_fmt12(&[
        ('h' as u32, 'h' as u32, 1),
        ('o' as u32, 'o' as u32, 2),
        ('m' as u32, 'm' as u32, 3),
        ('e' as u32, 'e' as u32, 4),
        ('A' as u32, 'A' as u32, 6),
        ('V' as u32, 'V' as u32, 7),
    ]);
    let (mut gsub, mut gpos) = (Vec::new(), Vec::new());
    for v in [
        1u16, 0, 0, 0, 10, 1, 4, 4, 0, 1, 8, 1, 8, 1, 14, 1, 1, 1, 1, 4, 5, 4, 2, 3, 4,
    ] {
        gsub.extend_from_slice(&v.to_be_bytes());
    }
    for v in [
        1u16, 0, 0, 0, 10, 1, 4, 2, 0, 1, 8, 1, 12, 0x0004, 0, 1, 18, 1, 1, 6, 1, 7,
    ] {
        gpos.extend_from_slice(&v.to_be_bytes());
    }
    gpos.extend_from_slice(&(-80i16).to_be_bytes());

    let mut tables = base_tables(8, &[(500, 0); 8], cmap);
    let (glyf, loca) = build_triangle_glyf_loca(8);
    tables.extend([
        (*b"glyf", glyf),
        (*b"loca", loca),
        (*b"GSUB", gsub),
        (*b"GPOS", gpos),
    ]);
    let face = FontFace::from_bytes(&pack_sfnt(0x0001_0000, tables)).expect("parse gsub/gpos");

    assert_eq!(
        face.shape_ligatures(&[
            face.glyph_id('h'),
            face.glyph_id('o'),
            face.glyph_id('m'),
            face.glyph_id('e')
        ]),
        vec![5]
    );
    let shaped_icon = face.shape_text("home", 20.0, &[]);
    assert!(shaped_icon.len() == 1 && shaped_icon[0].glyph_id == 5 && face.kerning(6, 7) == -80);
    let shaped_av = face.shape_text("AV", 100.0, &[]);
    assert!(
        shaped_av.len() == 2
            && (shaped_av[0].x_advance - 42.0).abs() < 1e-4
            && (shaped_av[1].x_offset - 42.0).abs() < 1e-4
    );
}

#[test]
fn gpos_zero_vf_no_hang_and_fmt1_explicit_zero_overrides_fmt2_and_kern() {
    let (mut gpos_f1_hang, mut gpos_f2_hang) = (Vec::new(), Vec::new());
    for v in [1u16, 0, 0, 0, 10, 1, 4, 2, 0, 1, 8, 1, 10, 0, 0, 1, 1, 1, 6] {
        gpos_f1_hang.extend_from_slice(&v.to_be_bytes());
    }
    for v in [
        1u16, 0, 0, 0, 10, 1, 4, 2, 0, 1, 8, 2, 16, 0, 0, 20, 20, 65535, 65535, 1, 0, 1, 0, 0,
    ] {
        gpos_f2_hang.extend_from_slice(&v.to_be_bytes());
    }
    assert!(GposTable::parse(&gpos_f1_hang).is_ok() && GposTable::parse(&gpos_f2_hang).is_ok());

    let (mut gpos, mut kern) = (Vec::new(), Vec::new());
    for v in [
        1u16, 0, 0, 0, 10, 2, 6, 38, 2, 0, 1, 8, 1, 12, 0x0004, 0, 1, 18, 1, 1, 6, 1, 7, 0, 2, 0,
        1, 8, 2, 18, 0x0004, 0, 24, 24, 1, 1,
    ] {
        gpos.extend_from_slice(&v.to_be_bytes());
    }
    gpos.extend_from_slice(&(-120i16).to_be_bytes());
    for v in [1u16, 1, 6, 1, 0, 0] {
        gpos.extend_from_slice(&v.to_be_bytes());
    }
    for v in [0u16, 1, 0, 20, 0x0001, 1, 0, 0, 0, 6, 7] {
        kern.extend_from_slice(&v.to_be_bytes());
    }
    kern.extend_from_slice(&(-80i16).to_be_bytes());

    let mut tables = base_tables(9, &[(500, 0); 9], build_cmap_fmt4_single(65, 6));
    let (glyf, loca) = build_triangle_glyf_loca(9);
    tables.extend([
        (*b"glyf", glyf),
        (*b"loca", loca),
        (*b"GPOS", gpos),
        (*b"kern", kern),
    ]);
    let face = FontFace::from_bytes(&pack_sfnt(0x0001_0000, tables)).expect("parse");
    assert_eq!((face.kerning(6, 7), face.kerning(6, 8)), (0, -120));
}

#[test]
fn cff_rcurveline_rlinecurve_callsubr_and_adversarial_guards() {
    let mut cs1 = Vec::new();
    for v in [0i16, 0] {
        cs1.extend_from_slice(&cff_i16(v));
    }
    cs1.push(21);
    for v in [10i16, 20, 30, 40, 50, 0, 100, 0] {
        cs1.extend_from_slice(&cff_i16(v));
    }
    cs1.push(24);
    for v in [0i16, 100, -10, 20, -30, 40, -50, 0] {
        cs1.extend_from_slice(&cff_i16(v));
    }
    cs1.push(25);
    cs1.extend_from_slice(&cff_i16(-107));
    cs1.extend_from_slice(&[10, 14]);
    let mut lsubr0 = cff_i16(-100).to_vec();
    lsubr0.extend_from_slice(&[6, 11]);
    let (name_idx, str_idx, gsubr_idx, cs_idx, lsubr_idx) = (
        cff_index(&[b"T"]),
        cff_index(&[]),
        cff_index(&[]),
        cff_index(&[&[14], &cs1]),
        cff_index(&[&lsubr0]),
    );
    let priv_dict = [cff_i16(4)[0], cff_i16(4)[1], cff_i16(4)[2], 19];
    let cs_off =
        (4 + name_idx.len() + cff_index(&[&[0u8; 11]]).len() + str_idx.len() + gsubr_idx.len())
            as i16;
    let mut top_dict = Vec::new();
    top_dict.extend_from_slice(&cff_i16(cs_off));
    top_dict.push(17);
    top_dict.extend_from_slice(&cff_i16(priv_dict.len() as i16));
    top_dict.extend_from_slice(&cff_i16(cs_off + cs_idx.len() as i16));
    top_dict.push(18);
    let mut cff = vec![1, 0, 4, 1];
    for p in [
        name_idx,
        cff_index(&[&top_dict]),
        str_idx,
        gsubr_idx,
        cs_idx,
        priv_dict.to_vec(),
        lsubr_idx,
    ] {
        cff.extend_from_slice(&p);
    }
    let mut tables = base_tables(2, &[(500, 0), (600, 0)], build_cmap_fmt4_single(65, 1));
    tables.push((*b"CFF ", cff));
    let outline = FontFace::from_bytes(&pack_sfnt(0x4F54_544F, tables))
        .expect("parse cff ops")
        .outline_glyph(1)
        .expect("outline");
    assert!(outline.contours.len() == 1 && outline.contours[0].segments.len() >= 10);

    let mut bad_cs = vec![139u8; 49];
    bad_cs.push(14);
    let (mut bad_cff, ni) = (vec![1, 0, 4, 1], cff_index(&[b"B"]));
    let mut td = cff_i16((4 + ni.len() + cff_index(&[&[0u8; 4]]).len() + 4) as i16).to_vec();
    td.push(17);
    for p in [
        ni,
        cff_index(&[&td]),
        cff_index(&[]),
        cff_index(&[]),
        cff_index(&[&bad_cs]),
    ] {
        bad_cff.extend_from_slice(&p);
    }
    let mut t2 = base_tables(1, &[(500, 0)], build_cmap_fmt4_single(65, 0));
    t2.push((*b"CFF ", bad_cff));
    assert!(
        FontFace::from_bytes(&pack_sfnt(0x4F54_544F, t2))
            .expect("parse")
            .outline_glyph(0)
            .is_err()
    );
    let mut t_idx = base_tables(1, &[(500, 0)], build_cmap_fmt4_single(65, 0));
    t_idx.push((*b"CFF ", vec![1, 0, 4, 1, 0, 1, 1, 0, 1]));
    assert!(FontFace::from_bytes(&pack_sfnt(0x4F54_544F, t_idx)).is_err());

    let mut t3 = base_tables(
        2,
        &[(500, 0), (500, 0)],
        build_cmap_fmt12(&[(0x41, 0x45, u32::MAX)]),
    );
    let (glyf, loca) = build_triangle_glyf_loca(2);
    t3.extend([(*b"glyf", glyf), (*b"loca", loca)]);
    let f3 = FontFace::from_bytes(&pack_sfnt(0x0001_0000, t3)).expect("cmap12");
    let o3 = f3.outline_glyph(1).expect("o3");
    assert!(
        f3.glyph_index('B').is_none()
            && rasterize_outline(&o3, f32::NAN).width == 0
            && rasterize_outline(&o3, 5000.0).width == 0
    );
}

#[test]
fn shape_text_non_finite_px_size_returns_empty_and_content_hash_distinguishes_faces() {
    let (mut t1, mut t2) = (
        base_tables(2, &[(500, 0), (600, 40)], build_cmap_fmt4_single(65, 1)),
        base_tables(2, &[(500, 0), (700, 40)], build_cmap_fmt4_single(65, 1)),
    );
    let ((glyf1, loca1), (glyf2, loca2)) =
        (build_triangle_glyf_loca(2), build_triangle_glyf_loca(2));
    t1.extend([(*b"glyf", glyf1), (*b"loca", loca1)]);
    t2.extend([(*b"glyf", glyf2), (*b"loca", loca2)]);
    let bytes1 = pack_sfnt(0x0001_0000, t1);
    let (f1, f1_dup, f2) = (
        FontFace::parse(&bytes1).expect("parse f1"),
        FontFace::parse(&bytes1).expect("parse f1_dup"),
        FontFace::parse(&pack_sfnt(0x0001_0000, t2)).expect("parse f2"),
    );
    assert!(
        f1.content_hash() != 0
            && f1.content_hash() == f1_dup.content_hash()
            && f1.content_hash() != f2.content_hash()
    );
    for bad_px in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0, -12.0] {
        assert!(f1.shape_text("A", bad_px, &[]).is_empty());
    }
    assert_eq!(f1.shape_text("A", 16.0, &[]).len(), 1);
}

#[test]
fn subpixel_x_shift_produces_distinct_bitmaps_and_scratch_reuse_is_bit_exact() {
    let mut tables = base_tables(2, &[(500, 0), (600, 40)], build_cmap_fmt4_single(65, 1));
    let (glyf, loca) = build_triangle_glyf_loca(2);
    tables.extend([(*b"glyf", glyf), (*b"loca", loca)]);
    let face = FontFace::parse(&pack_sfnt(0x0001_0000, tables)).expect("parse ttf");
    let outline = face.outline_glyph(1).expect("outline");

    let mut scratch = RasterScratch::new();
    let shifts = [0.0f32, 0.25, 0.5, 0.75];
    let mut results = Vec::with_capacity(shifts.len());
    for &sx in &shifts {
        let reused = rasterize_outline_subpixel(&outline, 24.0, sx, &mut scratch);
        let mut fresh_scratch = RasterScratch::new();
        let fresh = rasterize_outline_subpixel(&outline, 24.0, sx, &mut fresh_scratch);
        assert_eq!(
            reused, fresh,
            "scratch reuse must match fresh rasterization at subpx_x={sx}"
        );
        results.push(reused);
    }
    assert_eq!(results[0], rasterize_outline(&outline, 24.0));
    for i in 0..results.len() {
        for j in (i + 1)..results.len() {
            assert_ne!(
                results[i].bitmap, results[j].bitmap,
                "shifts {} and {} should produce distinct bitmaps",
                shifts[i], shifts[j]
            );
        }
    }
    let via_face = face
        .rasterize_glyph_subpixel(1, 24.0, 0.5, &[], &mut scratch)
        .expect("face subpixel");
    assert_eq!(via_face, results[2]);
}

#[test]
fn edge_case_fixes_subpx_and_compound_var_bbox() {
    let mk_rect = |x0: f32, y0: f32, x1: f32, y1: f32| Contour {
        start: Point::new(x0, y0),
        segments: vec![
            Segment::Line {
                to: Point::new(x1, y0),
            },
            Segment::Line {
                to: Point::new(x1, y1),
            },
            Segment::Line {
                to: Point::new(x0, y1),
            },
            Segment::Line {
                to: Point::new(x0, y0),
            },
        ],
    };
    let mut scratch = RasterScratch::new();
    let unit = GlyphOutline {
        glyph_id: 1,
        units_per_em: 1000,
        contours: vec![mk_rect(100.0, 0.0, 500.0, 600.0)],
        bbox: BBox::default(),
        advance_width: 600,
        left_side_bearing: 100,
    };
    assert_eq!(
        rasterize_outline_subpixel(&unit, 24.0, 1e8, &mut scratch),
        rasterize_outline_subpixel(&unit, 24.0, 0.0, &mut scratch)
    );
    assert_eq!(
        rasterize_outline_subpixel(&unit, 24.0, 1.25, &mut scratch),
        rasterize_outline_subpixel(&unit, 24.0, 0.25, &mut scratch)
    );
    assert_eq!(
        rasterize_outline_subpixel(&unit, 24.0, -0.25, &mut scratch),
        rasterize_outline_subpixel(&unit, 24.0, 0.75, &mut scratch)
    );
    assert_eq!(
        rasterize_outline_subpixel(&unit, 24.0, f32::NAN, &mut scratch).width,
        0
    );

    let (mut glyf, _) = build_triangle_glyf_loca(2);
    let g1_len = glyf.len() as u32;
    for v in [-1i16, 100, 0, 500, 800] {
        glyf.extend_from_slice(&v.to_be_bytes());
    }
    for v in [0x0002u16, 1] {
        glyf.extend_from_slice(&v.to_be_bytes());
    }
    glyf.extend_from_slice(&[10u8, 0u8, 0, 0]);
    let g2_end = glyf.len() as u32;
    let mut loca = Vec::new();
    for off in [0u32, 0, g1_len, g2_end] {
        loca.extend_from_slice(&off.to_be_bytes());
    }
    let mut fvar = Vec::new();
    for v in [1u16, 0, 16, 2, 1, 20, 0, 0] {
        fvar.extend_from_slice(&v.to_be_bytes());
    }
    fvar.extend_from_slice(b"wght");
    for v in [400.0f32, 400.0, 700.0] {
        fvar.extend_from_slice(&((v * 65536.0) as i32).to_be_bytes());
    }
    fvar.extend_from_slice(&[0; 4]);
    let tdata = [0x00u8, 6, 0, 120, 60, 0, 0, 0, 0, 0x86];
    let mut g1_var = Vec::new();
    for v in [1u16, 10, tdata.len() as u16, 0xA000, 0x4000] {
        g1_var.extend_from_slice(&v.to_be_bytes());
    }
    g1_var.extend_from_slice(&tdata);
    let mut gvar = Vec::new();
    for v in [1u16, 0, 1, 0] {
        gvar.extend_from_slice(&v.to_be_bytes());
    }
    gvar.extend_from_slice(&36u32.to_be_bytes());
    for v in [3u16, 1] {
        gvar.extend_from_slice(&v.to_be_bytes());
    }
    for v in [36u32, 0, 0, g1_var.len() as u32, g1_var.len() as u32] {
        gvar.extend_from_slice(&v.to_be_bytes());
    }
    gvar.extend_from_slice(&g1_var);
    let mut tables = base_tables(
        3,
        &[(500, 0), (600, 100), (600, 100)],
        build_cmap_fmt4_single(65, 2),
    );
    tables.extend([
        (*b"glyf", glyf),
        (*b"loca", loca),
        (*b"fvar", fvar),
        (*b"gvar", gvar),
    ]);
    let face = FontFace::from_bytes(&pack_sfnt(0x0001_0000, tables)).expect("var compound font");
    let b400 = face
        .outline_glyph_with_axes(2, &[("wght", 400.0)])
        .expect("o400")
        .bbox;
    let b700 = face
        .outline_glyph_with_axes(2, &[("wght", 700.0)])
        .expect("o700")
        .bbox;
    assert_eq!(b400.x_max, 510);
    assert_eq!(b700.x_max, 630);
}

#[test]
fn kern_format0_parse_and_lookup() {
    let kern = KernTable::parse(&build_kern_fmt0(&[(36, 57, -80), (57, 36, -65)])).expect("kern");
    assert_eq!(
        (
            kern.kerning(36, 57),
            kern.kerning(57, 36),
            kern.kerning(36, 36)
        ),
        (-80, -65, 0)
    );
}

#[test]
fn font_face_fallback_chain_shapes_and_measures_missing_glyphs_from_secondary_face() {
    use std::sync::Arc;
    // Primary has ONLY 'F' (adv=600); fallback has ONLY '♯' (U+266F, adv=500) and '→' (U+2192, adv=700).
    let (g1, l1) = build_triangle_glyf_loca(2);
    let mut t_pri = base_tables(
        2,
        &[(400, 0), (600, 0)],
        build_cmap_fmt12(&[('F' as u32, 'F' as u32, 1)]),
    );
    t_pri.push((*b"glyf", g1));
    t_pri.push((*b"loca", l1));
    let primary = FontFace::parse(&pack_sfnt(0x0001_0000, t_pri)).expect("primary");

    let (g2, l2) = build_triangle_glyf_loca(3);
    let mut t_fb = base_tables(
        3,
        &[(400, 0), (500, 0), (700, 0)],
        build_cmap_fmt12(&[('→' as u32, '→' as u32, 2), ('♯' as u32, '♯' as u32, 1)]),
    );
    t_fb.push((*b"glyf", g2));
    t_fb.push((*b"loca", l2));
    let fallback = Arc::new(FontFace::parse(&pack_sfnt(0x0001_0000, t_fb)).expect("fallback"));

    let chained = primary.with_fallback(Arc::clone(&fallback));
    assert_ne!(chained.content_hash(), primary.content_hash());
    let shaped = chained.shape_text_with_fallbacks("F♯→", 20.0, &[]);
    assert_eq!(shaped.len(), 3);
    assert_eq!((shaped[0].0, shaped[0].1.glyph_id), (0, 1));
    assert_eq!((shaped[1].0, shaped[1].1.glyph_id), (1, 1));
    assert_eq!((shaped[2].0, shaped[2].1.glyph_id), (1, 2));
    // Independent oracle: (600 + 500 + 700) / 1000 * 20.0 == 36.0
    let w = chained.measure_text_width("F♯→", 20.0, &[]);
    assert!((w - 36.0).abs() < 1e-3, "expected width 36.0, got {w}");
    assert!(
        (shaped[2].1.x_offset - 22.0).abs() < 1e-3,
        "→ starts at (600+500)/1000*20 = 22.0"
    );
}

fn pack_sfnt_sorted(ver: u32, mut tables: Vec<([u8; 4], Vec<u8>)>) -> Vec<u8> {
    tables.sort_by_key(|(tag, _)| *tag);
    pack_sfnt(ver, tables)
}

fn valid_base_tables(
    num_glyphs: u16,
    hmtx_entries: &[(u16, i16)],
    cmap: Vec<u8>,
    is_cff: bool,
) -> Vec<([u8; 4], Vec<u8>)> {
    let mut head = vec![0u8; 54];
    head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes());
    head[18..20].copy_from_slice(&1000u16.to_be_bytes());
    head[36..38].copy_from_slice(&0i16.to_be_bytes());
    head[38..40].copy_from_slice(&(-200i16).to_be_bytes());
    head[40..42].copy_from_slice(&800i16.to_be_bytes());
    head[42..44].copy_from_slice(&800i16.to_be_bytes());
    head[50..52].copy_from_slice(&1i16.to_be_bytes());

    let mut hhea = vec![0u8; 36];
    hhea[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    hhea[4..6].copy_from_slice(&800i16.to_be_bytes());
    hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes());
    hhea[34..36].copy_from_slice(&(hmtx_entries.len() as u16).to_be_bytes());

    let mut maxp = vec![0u8; if is_cff { 6 } else { 32 }];
    maxp[0..4].copy_from_slice(
        &(if is_cff {
            0x0000_5000u32
        } else {
            0x0001_0000u32
        })
        .to_be_bytes(),
    );
    maxp[4..6].copy_from_slice(&num_glyphs.to_be_bytes());
    if !is_cff {
        maxp[6..8].copy_from_slice(&64u16.to_be_bytes());
        maxp[8..10].copy_from_slice(&8u16.to_be_bytes());
    }

    let mut hmtx = Vec::new();
    for &(adv, lsb) in hmtx_entries {
        hmtx.extend_from_slice(&adv.to_be_bytes());
        hmtx.extend_from_slice(&lsb.to_be_bytes());
    }
    vec![
        (*b"cmap", cmap),
        (*b"head", head),
        (*b"hhea", hhea),
        (*b"hmtx", hmtx),
        (*b"maxp", maxp),
    ]
}

fn encode_simple_glyf(contours: &[&[(i16, i16, bool)]]) -> Vec<u8> {
    let pts: Vec<(i16, i16, bool)> = contours.iter().flat_map(|c| c.iter().copied()).collect();
    let x_min = pts.iter().map(|p| p.0).min().unwrap_or(0);
    let y_min = pts.iter().map(|p| p.1).min().unwrap_or(0);
    let x_max = pts.iter().map(|p| p.0).max().unwrap_or(0);
    let y_max = pts.iter().map(|p| p.1).max().unwrap_or(0);
    let mut g = Vec::new();
    for v in [contours.len() as i16, x_min, y_min, x_max, y_max] {
        g.extend_from_slice(&v.to_be_bytes());
    }
    let mut end = 0u16;
    for c in contours {
        end += c.len() as u16;
        g.extend_from_slice(&(end - 1).to_be_bytes());
    }
    g.extend_from_slice(&0u16.to_be_bytes());
    g.extend(pts.iter().map(|p| u8::from(p.2)));
    let (mut px, mut py) = (0i16, 0i16);
    for p in &pts {
        g.extend_from_slice(&(p.0 - px).to_be_bytes());
        px = p.0;
    }
    for p in &pts {
        g.extend_from_slice(&(p.1 - py).to_be_bytes());
        py = p.1;
    }
    while g.len() % 4 != 0 {
        g.push(0);
    }
    g
}

fn assert_outline_finite(outline: &GlyphOutline) {
    assert!(outline.bbox.x_min <= outline.bbox.x_max && outline.bbox.y_min <= outline.bbox.y_max);
    for c in &outline.contours {
        assert!(c.start.x.is_finite() && c.start.y.is_finite());
        for seg in &c.segments {
            match *seg {
                Segment::Line { to } => assert!(to.x.is_finite() && to.y.is_finite()),
                Segment::Quad { ctrl, to } => assert!(
                    ctrl.x.is_finite()
                        && ctrl.y.is_finite()
                        && to.x.is_finite()
                        && to.y.is_finite()
                ),
            }
        }
    }
}

#[test]
fn outline_glyph_hinted_snaps_truetype_stems_preserves_linear_metrics_and_handles_edge_sizes() {
    fn assert_send_sync<T: Send + Sync + Clone + std::fmt::Debug>() {}
    assert_send_sync::<FontFace>();

    // Capital 'H' (height 723 font units so at 11..14 px its unhinted top lands off-grid: e.g. 723 * 12 / 1000 = 8.676 px),
    // capital 'O' (blue-zone round reference), and space ' ' (empty glyph).
    let glyph_h = encode_simple_glyf(&[&[
        (80, 0, true),
        (170, 0, true),
        (170, 320, true),
        (470, 320, true),
        (470, 0, true),
        (560, 0, true),
        (560, 723, true),
        (470, 723, true),
        (470, 410, true),
        (170, 410, true),
        (170, 723, true),
        (80, 723, true),
    ]]);
    let glyph_o = encode_simple_glyf(&[
        &[
            (320, 0, true),
            (600, 0, false),
            (600, 360, true),
            (600, 723, false),
            (320, 723, true),
            (40, 723, false),
            (40, 360, true),
            (40, 0, false),
        ],
        &[
            (320, 90, true),
            (130, 90, false),
            (130, 360, true),
            (130, 633, false),
            (320, 633, true),
            (510, 633, false),
            (510, 360, true),
            (510, 90, false),
        ],
    ]);
    let glyphs = [Vec::new(), glyph_h, glyph_o, Vec::new()];
    let mut loca_u32 = vec![0u32];
    for g in &glyphs {
        loca_u32.push(loca_u32.last().copied().unwrap_or(0) + g.len() as u32);
    }
    let loca: Vec<u8> = loca_u32.into_iter().flat_map(u32::to_be_bytes).collect();
    let cmap = build_cmap_fmt12(&[
        ('H' as u32, 'H' as u32, 1),
        ('O' as u32, 'O' as u32, 2),
        (' ' as u32, ' ' as u32, 3),
    ]);
    let mut tables = valid_base_tables(4, &[(500, 0), (640, 80), (640, 40), (260, 0)], cmap, false);
    tables.extend([(*b"glyf", glyphs.concat()), (*b"loca", loca)]);
    let face = FontFace::from_bytes(&pack_sfnt_sorted(0x0001_0000, tables)).expect("parse ttf");

    let unhinted_h = face.outline_glyph_with_axes(1, &[]).expect("unhinted H");
    let mut snapped_any_size = false;
    for px in [11.0f32, 12.0, 13.0, 14.0] {
        let hinted_h = face.outline_glyph_hinted(1, px, &[]).expect("hinted H");
        assert!(!hinted_h.contours.is_empty());
        assert_outline_finite(&hinted_h);
        assert_eq!(
            hinted_h.advance_width, unhinted_h.advance_width,
            "linear advance preserved at {px}px"
        );
        assert_eq!(hinted_h.units_per_em, face.units_per_em);

        // Cache hit must return bit-identical outline.
        let hinted_h_cached = face
            .outline_glyph_hinted(1, px, &[])
            .expect("cached hinted H");
        assert_eq!(hinted_h, hinted_h_cached);

        let scale = px / f32::from(face.units_per_em);
        let max_y_px = hinted_h
            .contours
            .iter()
            .flat_map(|c| {
                std::iter::once(c.start.y).chain(c.segments.iter().map(|s| match *s {
                    Segment::Line { to } | Segment::Quad { to, .. } => to.y,
                }))
            })
            .fold(f32::NEG_INFINITY, f32::max)
            * scale;
        let unhinted_max_y_px = 723.0 * scale;
        assert!(
            max_y_px > 0.0 && (max_y_px - unhinted_max_y_px).abs() < 2.0,
            "hinted cap-height must stay Y-up near {unhinted_max_y_px:.2}px, got {max_y_px:.2}px"
        );
        let snapped_err = (max_y_px - max_y_px.round()).abs();
        let unhinted_err = (unhinted_max_y_px - unhinted_max_y_px.round()).abs();
        if snapped_err < unhinted_err && snapped_err < 0.05 {
            snapped_any_size = true;
        }
    }
    assert!(
        snapped_any_size,
        "expected skrifa autohinter to snap horizontal cap-height stem at 11..14px"
    );

    // Space glyph stays empty and preserves advance.
    let space = face
        .outline_glyph_hinted(3, 12.0, &[])
        .expect("hinted space");
    assert!(space.contours.is_empty() && space.advance_width == 260);

    // Hero sizes (> 48 px) and invalid sizes cleanly fall back to unhinted outline.
    for fallback_px in [
        48.5,
        64.0,
        120.0,
        0.0,
        -12.0,
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
    ] {
        let out = face
            .outline_glyph_hinted(1, fallback_px, &[])
            .expect("fallback outline");
        assert_eq!(
            out, unhinted_h,
            "px={fallback_px} must match unhinted outline"
        );
    }

    // Invalid glyph id still returns InvalidGlyphId.
    assert_eq!(
        face.outline_glyph_hinted(99, 12.0, &[]),
        Err(FontError::InvalidGlyphId(99))
    );
}

#[test]
fn outline_glyph_hinted_handles_cff_otf_and_variable_ttf_fonts() {
    // 1. Valid CFF .otf font with cubic curve (rrcurveto) -> flattened to quads.
    let mut cs1 = Vec::new();
    for v in [100i16, 100] {
        cs1.extend_from_slice(&cff_i16(v));
    }
    cs1.push(21);
    for v in [400i16, 0] {
        cs1.extend_from_slice(&cff_i16(v));
    }
    cs1.push(5);
    for v in [100i16, 200, -100, 400, -200, 100] {
        cs1.extend_from_slice(&cff_i16(v));
    }
    cs1.extend_from_slice(&[8, 14]);
    let (name_idx, str_idx, gsubr_idx) = (cff_index(&[b"TestOTF"]), cff_index(&[]), cff_index(&[]));
    let cs_off = (4
        + name_idx.len()
        + cff_index(&[&[28, 0, 0, 17]]).len()
        + str_idx.len()
        + gsubr_idx.len()) as i16;
    let mut top_dict = cff_i16(cs_off).to_vec();
    top_dict.push(17);
    let mut cff = vec![1, 0, 4, 1];
    for part in [
        name_idx,
        cff_index(&[&top_dict]),
        str_idx,
        gsubr_idx,
        cff_index(&[&[14], &cs1]),
    ] {
        cff.extend_from_slice(&part);
    }
    let mut otf_tables = valid_base_tables(
        2,
        &[(500, 0), (600, 50)],
        build_cmap_fmt4_single(65, 1),
        true,
    );
    otf_tables.push((*b"CFF ", cff));
    let otf = FontFace::from_bytes(&pack_sfnt_sorted(0x4F54_544F, otf_tables)).expect("parse otf");
    let hinted_cff = otf.outline_glyph_hinted(1, 13.0, &[]).expect("hinted cff");
    assert!(!hinted_cff.contours.is_empty());
    assert_outline_finite(&hinted_cff);
    assert_eq!(hinted_cff.advance_width, 600);
    assert!(
        hinted_cff.contours[0]
            .segments
            .iter()
            .any(|s| matches!(s, Segment::Quad { .. })),
        "cubic must flatten to quads"
    );

    // 2. Valid variable TrueType font (fvar + gvar + HVAR): hinted outline responds to wght axis.
    let mut fvar = Vec::new();
    for v in [1u16, 0, 16, 2, 1, 20, 0, 0] {
        fvar.extend_from_slice(&v.to_be_bytes());
    }
    fvar.extend_from_slice(b"wght");
    for v in [400.0f32, 400.0, 700.0] {
        fvar.extend_from_slice(&((v * 65536.0) as i32).to_be_bytes());
    }
    fvar.extend_from_slice(&[0; 4]);

    let tdata = [0x00u8, 6, 0, 120, 60, 0, 0, 0, 0, 0x86];
    let mut g1_var = Vec::new();
    for v in [1u16, 10, tdata.len() as u16, 0xA000, 0x4000] {
        g1_var.extend_from_slice(&v.to_be_bytes());
    }
    g1_var.extend_from_slice(&tdata);
    let mut gvar = Vec::new();
    for v in [1u16, 0, 1, 0] {
        gvar.extend_from_slice(&v.to_be_bytes());
    }
    gvar.extend_from_slice(&32u32.to_be_bytes());
    for v in [2u16, 1] {
        gvar.extend_from_slice(&v.to_be_bytes());
    }
    for v in [32u32, 0, 0, g1_var.len() as u32] {
        gvar.extend_from_slice(&v.to_be_bytes());
    }
    gvar.extend_from_slice(&g1_var);

    let mut hvar = Vec::new();
    for v in [1u16, 0] {
        hvar.extend_from_slice(&v.to_be_bytes());
    }
    for v in [20u32, 0, 0, 0] {
        hvar.extend_from_slice(&v.to_be_bytes());
    }
    hvar.extend_from_slice(&1u16.to_be_bytes());
    hvar.extend_from_slice(&12u32.to_be_bytes());
    hvar.extend_from_slice(&1u16.to_be_bytes());
    hvar.extend_from_slice(&22u32.to_be_bytes());
    for v in [1u16, 1, 0, 0x4000, 0x4000, 2, 1, 1, 0, 0, 150] {
        hvar.extend_from_slice(&v.to_be_bytes());
    }

    let mut var_tables = valid_base_tables(
        2,
        &[(500, 0), (600, 40)],
        build_cmap_fmt4_single(65, 1),
        false,
    );
    let (glyf, loca) = build_triangle_glyf_loca(2);
    var_tables.extend([
        (*b"glyf", glyf),
        (*b"loca", loca),
        (*b"fvar", fvar),
        (*b"gvar", gvar),
        (*b"HVAR", hvar),
    ]);
    let var_face =
        FontFace::from_bytes(&pack_sfnt_sorted(0x0001_0000, var_tables)).expect("parse var ttf");

    let o400 = var_face
        .outline_glyph_hinted(1, 14.0, &[("wght", 400.0)])
        .expect("hinted 400");
    let o700 = var_face
        .outline_glyph_hinted(1, 14.0, &[("wght", 700.0)])
        .expect("hinted 700");
    assert!(!o400.contours.is_empty() && !o700.contours.is_empty());
    assert_outline_finite(&o400);
    assert_outline_finite(&o700);
    assert_eq!(o400.advance_width, 600);
    assert_eq!(o700.advance_width, 750);
    assert!(
        o700.bbox.x_max > o400.bbox.x_max,
        "bold wght=700 hinted glyph must be wider ({:?} vs {:?})",
        o700.bbox,
        o400.bbox
    );
}

#[test]
fn outline_glyph_hinted_real_system_truetype_font_if_present() {
    let Ok(bytes) = std::fs::read("/usr/share/fonts/TTF/DejaVuSans.ttf") else {
        return;
    };
    let face = FontFace::from_bytes(&bytes).expect("parse DejaVuSans.ttf");
    for ch in ['H', 'O', 'e', 'a'] {
        let gid = face.glyph_index(ch).expect("glyph present");
        let unhinted = face.outline_glyph_with_axes(gid, &[]).expect("unhinted");
        for px in [11.0f32, 12.0, 13.0, 14.0] {
            let hinted = face.outline_glyph_hinted(gid, px, &[]).expect("hinted");
            assert!(!hinted.contours.is_empty());
            assert_outline_finite(&hinted);
            assert_eq!(
                hinted.advance_width, unhinted.advance_width,
                "preserve linear advance for '{ch}' at {px}px"
            );
        }
        let hero = face.outline_glyph_hinted(gid, 64.0, &[]).expect("hero");
        assert_eq!(hero, unhinted);
    }
    let space_gid = face.glyph_index(' ').expect("space");
    assert!(
        face.outline_glyph_hinted(space_gid, 12.0, &[])
            .expect("space")
            .contours
            .is_empty()
    );
}

#[test]
fn hint_size_q6_represents_fractional_dpi_sizes_exactly_and_disables_hero_or_invalid() {
    for &px in &[9.5f32, 11.0, 11.875, 13.75, 14.25, 16.5, 48.0] {
        let q6 = morf_font::hint_size_q6(px);
        assert!(q6 > 0, "expected non-zero q6 for {px}");
        assert!(
            (morf_font::hint_px_from_q6(q6) - px).abs() < 1e-6,
            "fractional DPI size {px} must round-trip bit-exactly via q6={q6}"
        );
    }
    assert_eq!(morf_font::hint_size_q6(0.25), 64);
    assert_eq!(morf_font::hint_size_q6(48.01), 0);
    for bad in [0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(morf_font::hint_size_q6(bad), 0, "expected 0 for {bad}");
    }
}

#[test]
fn fractional_dpi_hinting_is_monotonic_with_zero_cap_slits_even_with_stub_prep_table() {
    // Synthetic TrueType font modeled after modern variable grotesks:
    // - cap height 700, x-height 486, head.yMax = 1081 > ascent = 984 (+10% overshoot), descent = -292
    // - includes a minimal 8-byte `prep` stub table (no fpgm/cvt/glyph instructions), verifying the
    //   vertical autohinter still runs instead of falling into an instruction-less native TT no-op.
    let glyph_t = encode_simple_glyf(&[&[
        (240, 0, true),
        (360, 0, true),
        (360, 590, true),
        (560, 590, true),
        (560, 700, true),
        (40, 700, true),
        (40, 590, true),
        (240, 590, true),
    ]]);
    let glyph_h = encode_simple_glyf(&[&[
        (80, 0, true),
        (190, 0, true),
        (190, 300, true),
        (450, 300, true),
        (450, 0, true),
        (560, 0, true),
        (560, 700, true),
        (450, 700, true),
        (450, 400, true),
        (190, 400, true),
        (190, 700, true),
        (80, 700, true),
    ]]);
    let glyph_o = encode_simple_glyf(&[
        &[
            (320, 0, true),
            (600, 0, false),
            (600, 350, true),
            (600, 700, false),
            (320, 700, true),
            (40, 700, false),
            (40, 350, true),
            (40, 0, false),
        ],
        &[
            (320, 100, true),
            (140, 100, false),
            (140, 350, true),
            (140, 600, false),
            (320, 600, true),
            (500, 600, false),
            (500, 350, true),
            (500, 100, false),
        ],
    ]);
    let glyphs = [Vec::new(), glyph_t, glyph_h, glyph_o];
    let mut loca_u32 = vec![0u32];
    for g in &glyphs {
        loca_u32.push(loca_u32.last().copied().unwrap_or(0) + g.len() as u32);
    }
    let loca: Vec<u8> = loca_u32.into_iter().flat_map(u32::to_be_bytes).collect();
    let cmap = build_cmap_fmt12(&[
        ('T' as u32, 'T' as u32, 1),
        ('H' as u32, 'H' as u32, 2),
        ('O' as u32, 'O' as u32, 3),
    ]);
    let mut tables =
        valid_base_tables(4, &[(500, 0), (600, 40), (640, 80), (640, 40)], cmap, false);
    // Patch head.yMin = -274, head.yMax = 1081 and hhea.ascent = 984, hhea.descent = -292.
    for (tag, data) in &mut tables {
        if tag == b"head" {
            data[38..40].copy_from_slice(&(-274i16).to_be_bytes());
            data[42..44].copy_from_slice(&1081i16.to_be_bytes());
        } else if tag == b"hhea" {
            data[4..6].copy_from_slice(&984i16.to_be_bytes());
            data[6..8].copy_from_slice(&(-292i16).to_be_bytes());
        }
    }
    // Add a stub `prep` table (PUSHW 511, SCANCTRL, PUSHB 1, SCANTYPE) with no fpgm/cvt.
    let prep = vec![0xB8, 0x01, 0xFF, 0x85, 0xB0, 0x01, 0x8D, 0x00];
    tables.extend([
        (*b"glyf", glyphs.concat()),
        (*b"loca", loca),
        (*b"prep", prep),
    ]);
    let face =
        FontFace::from_bytes(&pack_sfnt_sorted(0x0001_0000, tables)).expect("parse stub-prep ttf");
    assert_eq!(face.ascent, 984);
    assert_eq!(face.y_max, 1081);
    assert_eq!(face.ink_ascent(), 1081);

    let mut scratch = RasterScratch::new();
    let mut prev_cap_y = 0.0f32;
    for px in [9.5f32, 11.0, 11.875, 13.75, 14.25, 16.5] {
        let m = morf_font::placement::LineMetrics::for_face(Some(&face), px);
        let out_t =
            morf_font::placement::outline_for_render(&face, 1, m.hint_q6, m.outline_px, &[])
                .expect("hinted T");
        let out_h =
            morf_font::placement::outline_for_render(&face, 2, m.hint_q6, m.outline_px, &[])
                .expect("hinted H");
        let max_y = |out: &morf_font::GlyphOutline| {
            out.contours
                .iter()
                .flat_map(|c| {
                    std::iter::once(c.start.y).chain(c.segments.iter().map(|s| match *s {
                        Segment::Line { to } | Segment::Quad { to, .. } => to.y,
                    }))
                })
                .fold(f32::NEG_INFINITY, f32::max)
                * m.outline_scale
        };
        let ty = max_y(&out_t);
        let hy = max_y(&out_h);
        assert!(
            (ty - ty.round()).abs() < 0.01 && (hy - hy.round()).abs() < 0.01,
            "px={px}: cap-height must snap to integer grid, got T={ty:.4}, H={hy:.4}"
        );
        assert!(
            (ty - hy).abs() < 0.01,
            "px={px}: sibling caps T and H must share cap-height row ({ty:.3} vs {hy:.3})"
        );
        assert!(
            ty + 1e-4 >= prev_cap_y,
            "px={px}: cap-height dropped non-monotonically from {prev_cap_y:.3} to {ty:.3}"
        );
        prev_cap_y = ty;

        let rt = rasterize_outline_subpixel(&out_t, m.outline_px, 0.0, &mut scratch);
        let top_max = (0..rt.width).map(|x| rt.bitmap[x]).max().unwrap_or(0);
        assert!(
            top_max >= 200,
            "px={px}: flat cap top row must be crisp (>= 200/255, zero horizontal slit), got {top_max}"
        );
    }

    // Sibling baseline snapping stability near a half-pixel boundary.
    let m = morf_font::placement::LineMetrics::for_face(Some(&face), 11.875);
    let by_a = morf_font::placement::line_baseline(100.0 - 1e-5, 20.0, 100.0, 0, 1, &m);
    let by_b = morf_font::placement::line_baseline(100.0 + 1e-5, 20.0, 100.0, 0, 1, &m);
    assert_eq!(
        by_a, by_b,
        "sibling labels on the same row must never diverge by 1px"
    );
}

#[test]
fn head_ymax_overshoot_keeps_typographic_line_and_baseline_while_expanding_ink_bounds() {
    let build_face = |head_y_max: i16| {
        let mut tables = valid_base_tables(
            2,
            &[(500, 0), (600, 0)],
            build_cmap_fmt4_single(u16::from(b'H'), 1),
            false,
        );
        for (tag, data) in &mut tables {
            if tag == b"head" {
                data[18..20].copy_from_slice(&1000u16.to_be_bytes());
                data[38..40].copy_from_slice(&(-200i16).to_be_bytes());
                data[42..44].copy_from_slice(&head_y_max.to_be_bytes());
            } else if tag == b"hhea" {
                data[4..6].copy_from_slice(&1000i16.to_be_bytes());
                data[6..8].copy_from_slice(&(-200i16).to_be_bytes());
                data[8..10].copy_from_slice(&0i16.to_be_bytes());
            }
        }
        let (glyf, loca) = build_triangle_glyf_loca(2);
        tables.extend([(*b"glyf", glyf), (*b"loca", loca)]);
        FontFace::from_bytes(&pack_sfnt_sorted(0x0001_0000, tables)).expect("parse synthetic ttf")
    };

    let regular = build_face(1000);
    let overshoot = build_face(1200);
    assert_eq!(regular.ascent, 1000);
    assert_eq!(overshoot.ascent, 1000);
    assert_eq!(regular.ink_ascent(), 1000);
    assert_eq!(overshoot.ink_ascent(), 1200);

    let px = 15.0f32;
    let m_reg = morf_font::placement::LineMetrics::for_face(Some(&regular), px);
    let m_ov = morf_font::placement::LineMetrics::for_face(Some(&overshoot), px);

    // Typographic layout metrics and baselines MUST NOT shift when head.yMax > ascent.
    assert_eq!(m_reg.glyph_h, m_ov.glyph_h);
    assert_eq!(m_reg.line_h, m_ov.line_h);
    let rect = [10.0f32, 20.0, 120.0, 24.0];
    let top_reg = morf_font::placement::text_block_top_y(rect[1], rect[3], 1, &m_reg);
    let top_ov = morf_font::placement::text_block_top_y(rect[1], rect[3], 1, &m_ov);
    assert_eq!(top_reg, top_ov);
    assert_eq!(
        morf_font::placement::line_baseline(rect[1], rect[3], top_reg, 0, 1, &m_reg),
        morf_font::placement::line_baseline(rect[1], rect[3], top_ov, 0, 1, &m_ov),
    );
    let top2_reg = morf_font::placement::text_block_top_y(rect[1], rect[3], 2, &m_reg);
    let top2_ov = morf_font::placement::text_block_top_y(rect[1], rect[3], 2, &m_ov);
    assert_eq!(top2_reg, top2_ov);
    assert_eq!(
        morf_font::placement::line_baseline(rect[1], rect[3], top2_reg, 1, 2, &m_reg),
        morf_font::placement::line_baseline(rect[1], rect[3], top2_ov, 1, 2, &m_ov),
    );

    // Ink/damage bounds MUST still extend upward to cover head.yMax overshoot inside a tight box.
    let tight_rect = [10.0f32, 20.0, 120.0, m_reg.glyph_h];
    let ink_reg = morf_font::placement::text_ink_bounds(
        tight_rect,
        morf_font::placement::TextAlignMode::Start,
        false,
        40.0,
        1,
        Some(&regular),
        px,
    );
    let ink_ov = morf_font::placement::text_ink_bounds(
        tight_rect,
        morf_font::placement::TextAlignMode::Start,
        false,
        40.0,
        1,
        Some(&overshoot),
        px,
    );
    assert!(
        ink_ov[1] < ink_reg[1] - 2.5,
        "head.yMax=1200 must expand ink_bounds top upward vs head.yMax=1000 ({ink_ov:?} vs {ink_reg:?})"
    );

    // Faceless fallback measurement must clamp to 6.0 px (matching rasterization) so tiny labels never under-damage.
    let tiny_w =
        morf_font::placement::FallbackLineMetrics::measure_width("01234567890123456789", 4.0);
    let fm = morf_font::placement::FallbackLineMetrics::for_line(0.0, 4.0);
    assert!(
        (tiny_w - 20.0 * fm.adv).abs() < 1e-4 && tiny_w >= 67.0,
        "4px faceless fallback measure_width ({tiny_w}) must match 6px raster advance ({})",
        20.0 * fm.adv
    );
}

/// A collection is the usual form of a system font: the same tables behind one more header.
#[test]
fn a_collection_reads_as_its_first_font() {
    let Ok(bytes) = std::fs::read("/usr/share/fonts/TTF/DejaVuSans.ttf") else {
        return;
    };
    const HEADER: u32 = 16;
    let mut ttc = b"ttcf".to_vec();
    for word in [0x0001_0000, 1, HEADER] {
        ttc.extend(u32::to_be_bytes(word));
    }
    let tables = usize::from(u16::from_be_bytes([bytes[4], bytes[5]]));
    let mut font = bytes.clone();
    for record in 0..tables {
        let at = 12 + record * 16 + 8;
        let offset = u32::from_be_bytes(font[at..at + 4].try_into().expect("four bytes"));
        font[at..at + 4].copy_from_slice(&(offset + HEADER).to_be_bytes());
    }
    ttc.extend(font);
    let (one, many) = (
        FontFace::parse(&bytes).expect("font"),
        FontFace::parse(&ttc).expect("collection"),
    );
    let gid = one.glyph_id('A');
    assert_eq!(gid, many.glyph_id('A'));
    assert_eq!(
        one.outline_glyph(gid).expect("glyph"),
        many.outline_glyph(gid).expect("glyph")
    );
}

#[test]
fn ttc_face_index_distinguishes_content_hash_and_outlines() {
    let shift_sfnt_offsets = |sfnt: &[u8], delta: u32| -> Vec<u8> {
        let mut out = sfnt.to_vec();
        let tables = usize::from(u16::from_be_bytes([out[4], out[5]]));
        for record in 0..tables {
            let at = 12 + record * 16 + 8;
            let offset = u32::from_be_bytes(out[at..at + 4].try_into().expect("four bytes"));
            out[at..at + 4].copy_from_slice(&(offset + delta).to_be_bytes());
        }
        out
    };
    let build_face_sfnt = |adv: u16, lsb: i16, contour: &[(i16, i16, bool)]| {
        let g1 = encode_simple_glyf(&[contour]);
        let loca: Vec<u8> = [0u32, 0, g1.len() as u32]
            .into_iter()
            .flat_map(u32::to_be_bytes)
            .collect();
        let mut tables = valid_base_tables(
            2,
            &[(500, 0), (adv, lsb)],
            build_cmap_fmt4_single(u16::from(b'A'), 1),
            false,
        );
        tables.extend([(*b"glyf", g1), (*b"loca", loca)]);
        pack_sfnt_sorted(0x0001_0000, tables)
    };
    let sfnt0 = build_face_sfnt(
        600,
        100,
        &[(100, 0, true), (400, 0, true), (250, 700, true)],
    );
    let sfnt1 = build_face_sfnt(
        850,
        50,
        &[
            (50, 0, true),
            (750, 0, true),
            (750, 800, true),
            (50, 800, true),
        ],
    );
    // TTC v1 header: tag(4) + version(4) + numFonts(4) + 2 offsets(8) = 20 bytes.
    const HEADER: u32 = 20;
    let off0 = HEADER;
    let off1 = off0 + sfnt0.len() as u32;
    let mut ttc = b"ttcf".to_vec();
    for word in [0x0001_0000u32, 2, off0, off1] {
        ttc.extend(word.to_be_bytes());
    }
    ttc.extend(shift_sfnt_offsets(&sfnt0, off0));
    ttc.extend(shift_sfnt_offsets(&sfnt1, off1));

    let face0 = FontFace::parse_at(&ttc, 0).expect("face 0");
    let face1 = FontFace::parse_at(&ttc, 1).expect("face 1");
    assert_eq!(face0.face_index(), 0);
    assert_eq!(face1.face_index(), 1);
    assert_ne!(
        face0.content_hash(),
        face1.content_hash(),
        "distinct TTC faces sharing one backing buffer must have distinct content hashes"
    );
    assert_ne!(
        face0.advance_width_for_axes(face0.glyph_id('A'), &[]),
        face1.advance_width_for_axes(face1.glyph_id('A'), &[])
    );

    let o0 = face0.outline_glyph(face0.glyph_id('A')).expect("outline 0");
    let o1 = face1.outline_glyph(face1.glyph_id('A')).expect("outline 1");
    assert_outline_finite(&o0);
    assert_outline_finite(&o1);
    assert!(!o0.contours.is_empty() && !o1.contours.is_empty());
    assert_eq!(
        o0.bbox,
        BBox {
            x_min: 100,
            y_min: 0,
            x_max: 400,
            y_max: 700
        }
    );
    assert_eq!(
        o1.bbox,
        BBox {
            x_min: 50,
            y_min: 0,
            x_max: 750,
            y_max: 800
        }
    );
    assert_ne!(o0.contours, o1.contours);

    // Default parse resolves index 0 with identical hash and outline to parse_at(0).
    let default_face = FontFace::parse(&ttc).expect("default face");
    assert_eq!(default_face.face_index(), 0);
    assert_eq!(default_face.content_hash(), face0.content_hash());
    assert_eq!(
        default_face
            .outline_glyph(default_face.glyph_id('A'))
            .expect("default outline"),
        o0
    );
}

#[test]
fn variable_measure_shape_outline_and_hinted_agree_across_axes_and_invalid_values() {
    // Variable TTF with wght (400..700) + wdth (75..100..125), gvar deltas + HVAR deltas.
    let fvar = build_fvar(&[
        (*b"wght", 400.0, 400.0, 700.0),
        (*b"wdth", 75.0, 100.0, 125.0),
    ]);
    // Tuple 0: peak (wght=1.0, wdth=0.0) -> +120 x on pt1, +60 x on pt2
    let tdata = [0x00u8, 6, 0, 120, 60, 0, 0, 0, 0, 0x86];
    let mut g1_var = Vec::new();
    for v in [1u16, 12, tdata.len() as u16, 0xA000, 0x4000, 0x0000] {
        g1_var.extend_from_slice(&v.to_be_bytes());
    }
    g1_var.extend_from_slice(&tdata);
    let mut gvar = Vec::new();
    for v in [1u16, 0, 2, 0] {
        gvar.extend_from_slice(&v.to_be_bytes());
    }
    gvar.extend_from_slice(&32u32.to_be_bytes());
    for v in [2u16, 1] {
        gvar.extend_from_slice(&v.to_be_bytes());
    }
    for v in [32u32, 0, 0, g1_var.len() as u32] {
        gvar.extend_from_slice(&v.to_be_bytes());
    }
    gvar.extend_from_slice(&g1_var);

    // HVAR: 2 axes, 1 region [(0.0, 1.0, 1.0), (0.0, 0.0, 0.0)] -> +150 advance on gid 1 at wght=700.
    let mut hvar = Vec::new();
    for v in [1u16, 0] {
        hvar.extend_from_slice(&v.to_be_bytes());
    }
    for v in [20u32, 0, 0, 0] {
        hvar.extend_from_slice(&v.to_be_bytes());
    }
    hvar.extend_from_slice(&1u16.to_be_bytes());
    hvar.extend_from_slice(&12u32.to_be_bytes());
    hvar.extend_from_slice(&1u16.to_be_bytes());
    hvar.extend_from_slice(&28u32.to_be_bytes());
    for v in [
        2u16, 1, 0, 0x4000, 0x4000, 0, 0, 0, // region 0
        2, 1, 1, 0, 0, 150, // ItemVarData: 2 items (gid 0: 0, gid 1: +150)
    ] {
        hvar.extend_from_slice(&v.to_be_bytes());
    }

    let mut tables = valid_base_tables(
        2,
        &[(500, 0), (600, 100)],
        build_cmap_fmt4_single(u16::from(b'A'), 1),
        false,
    );
    let (glyf, loca) = build_triangle_glyf_loca(2);
    tables.extend([
        (*b"glyf", glyf),
        (*b"loca", loca),
        (*b"fvar", fvar),
        (*b"gvar", gvar),
        (*b"HVAR", hvar),
    ]);
    let face =
        FontFace::from_bytes(&pack_sfnt_sorted(0x0001_0000, tables)).expect("parse multi-axis var");

    let px = 20.0f32;
    let scale = px / f32::from(face.units_per_em);
    type AxisCase<'a> = (&'a [(&'a str, f32)], f32, i16);
    let cases: &[AxisCase<'_>] = &[
        (&[], 600.0, 500),
        (&[("wght", 400.0)], 600.0, 500),
        (&[("wght", 550.0)], 675.0, 560),
        (&[("wght", 700.0), ("wdth", 110.0)], 750.0, 620),
        // Out-of-range clamps to axis max (700)
        (&[("wght", 950.0)], 750.0, 620),
        // Non-finite axis coordinate is ignored safely (stays at default)
        (&[("wght", f32::NAN), ("wdth", f32::INFINITY)], 600.0, 500),
        // Unknown axis tag is ignored safely
        (&[("zzzz", 500.0)], 600.0, 500),
    ];

    for &(axes, want_adv, want_xmax) in cases {
        let adv = face.advance_width_for_axes(1, axes);
        assert!(
            (adv - want_adv).abs() < 1e-3,
            "axes={axes:?}: advance_width_for_axes expected {want_adv}, got {adv}"
        );
        let width = face.measure_text_width("AA", px, axes);
        assert!(
            (width - 2.0 * want_adv * scale).abs() < 1e-3,
            "axes={axes:?}: measure_text_width expected {}, got {width}",
            2.0 * want_adv * scale
        );
        let shaped = face.shape_text("AA", px, axes);
        assert_eq!(shaped.len(), 2);
        assert!((shaped[0].x_advance - want_adv * scale).abs() < 1e-3);
        assert!((shaped[1].x_offset - want_adv * scale).abs() < 1e-3);

        let outline = face.outline_glyph_with_axes(1, axes).expect("var outline");
        assert_outline_finite(&outline);
        assert_eq!(outline.advance_width, want_adv as u16);
        assert_eq!(outline.bbox.x_max, want_xmax, "axes={axes:?}");

        let hinted_ui = face
            .outline_glyph_hinted(1, 14.0, axes)
            .expect("hinted var ui");
        assert_outline_finite(&hinted_ui);
        assert_eq!(hinted_ui.advance_width, want_adv as u16);

        let hinted_hero = face
            .outline_glyph_hinted(1, 64.0, axes)
            .expect("hinted var hero");
        assert_eq!(hinted_hero, outline);
    }
}

#[test]
fn malformed_and_truncated_font_bytes_never_panic() {
    // 1. Empty, tiny, invalid magic, zero-font TTC, and truncated TTC headers.
    let bad_inputs: &[&[u8]] = &[
        b"",
        b"\x00",
        b"NOPE0123456789abcdef",
        b"ttcf\x00\x01\x00\x00\x00\x00\x00\x00",
        b"ttcf\x00\x01\x00\x00\x00\x00\x00\x01",
        b"\x00\x01\x00\x00\xFF\xFF\x00\x00\x00\x00\x00\x00",
    ];
    for bytes in bad_inputs {
        assert!(FontFace::parse(bytes).is_err());
        assert!(FontFace::parse_at(bytes, 1).is_err());
    }

    // 2. Prefix truncations of valid TTF and CFF OTF must cleanly reject truncated tables without panicking.
    let mut ttf_tables = valid_base_tables(
        2,
        &[(500, 0), (600, 100)],
        build_cmap_fmt4_single(65, 1),
        false,
    );
    let (glyf, loca) = build_triangle_glyf_loca(2);
    ttf_tables.extend([(*b"glyf", glyf.clone()), (*b"loca", loca.clone())]);
    let valid_ttf = pack_sfnt_sorted(0x0001_0000, ttf_tables);
    assert!(FontFace::parse(&valid_ttf).is_ok());
    // Every strict prefix before the final 4-byte alignment padding cuts at least one table and must return Err.
    for len in 0..valid_ttf.len().saturating_sub(3) {
        assert!(
            FontFace::parse(&valid_ttf[..len]).is_err(),
            "truncated TTF prefix len={len}/{} must return Err",
            valid_ttf.len()
        );
    }

    let mut cs1 = Vec::new();
    for v in [100i16, 100] {
        cs1.extend_from_slice(&cff_i16(v));
    }
    cs1.push(21);
    for v in [400i16, 0, 0, 400] {
        cs1.extend_from_slice(&cff_i16(v));
    }
    cs1.extend_from_slice(&[5, 14]);
    let (name_idx, str_idx, gsubr_idx) = (cff_index(&[b"T"]), cff_index(&[]), cff_index(&[]));
    let cs_off = (4
        + name_idx.len()
        + cff_index(&[&[28, 0, 0, 17]]).len()
        + str_idx.len()
        + gsubr_idx.len()) as i16;
    let mut top_dict = cff_i16(cs_off).to_vec();
    top_dict.push(17);
    let mut cff = vec![1, 0, 4, 1];
    for part in [
        name_idx,
        cff_index(&[&top_dict]),
        str_idx,
        gsubr_idx,
        cff_index(&[&[14], &cs1]),
    ] {
        cff.extend_from_slice(&part);
    }
    let mut otf_tables = valid_base_tables(
        2,
        &[(500, 0), (600, 50)],
        build_cmap_fmt4_single(65, 1),
        true,
    );
    otf_tables.push((*b"CFF ", cff));
    let valid_otf = pack_sfnt_sorted(0x4F54_544F, otf_tables);
    assert!(FontFace::parse(&valid_otf).is_ok());
    for len in 0..valid_otf.len().saturating_sub(3) {
        assert!(
            FontFace::parse(&valid_otf[..len]).is_err(),
            "truncated OTF prefix len={len}/{} must return Err",
            valid_otf.len()
        );
    }

    // 3. Invalid indexToLocFormat and truncated loca rejected eagerly at parse time.
    let mut bad_loca_fmt = valid_base_tables(
        2,
        &[(500, 0), (600, 100)],
        build_cmap_fmt4_single(65, 1),
        false,
    );
    for (tag, data) in &mut bad_loca_fmt {
        if tag == b"head" {
            data[50..52].copy_from_slice(&2i16.to_be_bytes());
        }
    }
    bad_loca_fmt.extend([(*b"glyf", glyf.clone()), (*b"loca", loca)]);
    assert_eq!(
        FontFace::parse(&pack_sfnt_sorted(0x0001_0000, bad_loca_fmt)).unwrap_err(),
        FontError::MalformedTable("indexToLocFormat")
    );

    let mut short_loca = valid_base_tables(
        2,
        &[(500, 0), (600, 100)],
        build_cmap_fmt4_single(65, 1),
        false,
    );
    short_loca.extend([(*b"glyf", glyf), (*b"loca", vec![0u8; 4])]);
    assert!(FontFace::parse(&pack_sfnt_sorted(0x0001_0000, short_loca)).is_err());

    // 4. Corrupted glyf contour stream and zero-axis gvar/HVAR never panic when outlining/shaping.
    let mut bad_glyf_tables = valid_base_tables(
        2,
        &[(500, 0), (600, 100)],
        build_cmap_fmt4_single(65, 1),
        false,
    );
    let corrupt_glyf = vec![0x00, 0x05, 0, 0, 0, 0, 0, 100, 0, 100, 0xFF, 0xFF];
    let corrupt_loca: Vec<u8> = [0u32, 0, corrupt_glyf.len() as u32]
        .into_iter()
        .flat_map(u32::to_be_bytes)
        .collect();
    let mut zero_gvar = Vec::new();
    for v in [1u16, 0, 0, u16::MAX] {
        zero_gvar.extend_from_slice(&v.to_be_bytes());
    }
    zero_gvar.extend_from_slice(&20u32.to_be_bytes());
    for v in [0u16, 0] {
        zero_gvar.extend_from_slice(&v.to_be_bytes());
    }
    zero_gvar.extend_from_slice(&22u32.to_be_bytes());
    zero_gvar.extend_from_slice(&0u16.to_be_bytes());

    let mut zero_hvar = Vec::new();
    for v in [1u16, 0] {
        zero_hvar.extend_from_slice(&v.to_be_bytes());
    }
    for v in [20u32, 0, 0, 0] {
        zero_hvar.extend_from_slice(&v.to_be_bytes());
    }
    zero_hvar.extend_from_slice(&1u16.to_be_bytes());
    zero_hvar.extend_from_slice(&8u32.to_be_bytes());
    for v in [0u16, 0, u16::MAX] {
        zero_hvar.extend_from_slice(&v.to_be_bytes());
    }

    bad_glyf_tables.extend([
        (*b"glyf", corrupt_glyf),
        (*b"loca", corrupt_loca),
        (*b"gvar", zero_gvar),
        (*b"HVAR", zero_hvar),
    ]);
    let face =
        FontFace::parse(&pack_sfnt_sorted(0x0001_0000, bad_glyf_tables)).expect("sfnt wrapper ok");
    // Corrupted glyf stream must either return Err or a safe empty/finite outline — never panic.
    if let Ok(out) = face.outline_glyph(1) {
        assert_outline_finite(&out);
        assert!(out.contours.is_empty());
    }
    if let Ok(out) = face.outline_glyph_hinted(1, 12.0, &[("wght", 700.0)]) {
        assert_outline_finite(&out);
        assert!(out.contours.is_empty());
    }
    assert_eq!(face.outline_glyph(99), Err(FontError::InvalidGlyphId(99)));
    assert_eq!(face.advance_width_for_axes(1, &[("wght", 700.0)]), 600.0);
    assert!(
        (face.measure_text_width("A", 16.0, &[("wght", 700.0)]) - 9.6).abs() < 1e-4,
        "fallback width must remain finite and match base advance"
    );
}

#[test]
fn sparse_gvar_iup_and_oversized_or_null_hvar_maps_via_public_api() {
    // 1. Sparse gvar IUP: 5-point pentagon where only pts 0 and 3 are touched in tuple 0
    //    (deltas (0,0) and (40,20)), plus tuple 1 referencing an out-of-bounds shared tuple (idx 5).
    let pentagon = encode_simple_glyf(&[&[
        (0, 0, true),
        (50, 25, true),
        (100, 0, true),
        (100, 100, true),
        (0, 100, true),
    ]]);
    let loca: Vec<u8> = [0u32, 0, pentagon.len() as u32]
        .into_iter()
        .flat_map(u32::to_be_bytes)
        .collect();
    let fvar = build_fvar(&[(*b"wght", 400.0, 400.0, 700.0)]);
    let (t0, t1) = ([2u8, 1, 0, 3, 1, 0, 40, 1, 0, 20], [0u8, 0, 99, 0, 99]);
    let mut g1_var = Vec::new();
    for v in [
        2u16,
        14,
        t0.len() as u16,
        0xA000,
        0x4000,
        t1.len() as u16,
        0x2005,
    ] {
        g1_var.extend_from_slice(&v.to_be_bytes());
    }
    g1_var.extend_from_slice(&t0);
    g1_var.extend_from_slice(&t1);
    let mut gvar = Vec::new();
    for v in [1u16, 0, 1, 0] {
        gvar.extend_from_slice(&v.to_be_bytes());
    }
    gvar.extend_from_slice(&32u32.to_be_bytes());
    for v in [2u16, 1] {
        gvar.extend_from_slice(&v.to_be_bytes());
    }
    for v in [32u32, 0, 0, g1_var.len() as u32] {
        gvar.extend_from_slice(&v.to_be_bytes());
    }
    gvar.extend_from_slice(&g1_var);

    // 2. Null ItemVariationData subtable in HVAR must cleanly yield zero advance delta.
    let mut hvar_null = Vec::new();
    for v in [1u16, 0] {
        hvar_null.extend_from_slice(&v.to_be_bytes());
    }
    for v in [20u32, 0, 0, 0] {
        hvar_null.extend_from_slice(&v.to_be_bytes());
    }
    hvar_null.extend_from_slice(&1u16.to_be_bytes());
    hvar_null.extend_from_slice(&12u32.to_be_bytes());
    hvar_null.extend_from_slice(&1u16.to_be_bytes());
    hvar_null.extend_from_slice(&0u32.to_be_bytes());
    for v in [1u16, 1, 0, 0x4000, 0x4000] {
        hvar_null.extend_from_slice(&v.to_be_bytes());
    }

    let mut tables = valid_base_tables(
        2,
        &[(500, 0), (600, 0)],
        build_cmap_fmt4_single(u16::from(b'A'), 1),
        false,
    );
    tables.extend([
        (*b"glyf", pentagon.clone()),
        (*b"loca", loca.clone()),
        (*b"fvar", fvar.clone()),
        (*b"gvar", gvar),
        (*b"HVAR", hvar_null.clone()),
    ]);
    let face = FontFace::from_bytes(&pack_sfnt_sorted(0x0001_0000, tables))
        .expect("parse sparse gvar + null HVAR font");
    assert_eq!(face.advance_width_for_axes(1, &[("wght", 700.0)]), 600.0);

    let out = face
        .outline_glyph_with_axes(1, &[("wght", 700.0)])
        .expect("sparse gvar IUP outline");
    assert_eq!(out.contours.len(), 1);
    let mut pts = vec![out.contours[0].start];
    for seg in &out.contours[0].segments {
        if let Segment::Line { to } = *seg {
            pts.push(to);
        }
    }
    // Untouched points 1, 2, 4 must interpolate linearly via IUP (+20/+5, +40/0, 0/+20); OOB tuple 1 adds 0.
    assert_eq!(
        &pts[..5],
        &[
            Point::new(0.0, 0.0),
            Point::new(70.0, 30.0),
            Point::new(140.0, 0.0),
            Point::new(140.0, 120.0),
            Point::new(0.0, 120.0),
        ]
    );

    // 3. Oversized DeltaSetIndexMap (u32::MAX entries) in HVAR must never OOM or panic.
    let mut hvar_oom = hvar_null;
    let map_off = hvar_oom.len() as u32;
    hvar_oom[8..12].copy_from_slice(&map_off.to_be_bytes());
    hvar_oom.extend_from_slice(&[1, 0x00, 0xFF, 0xFF, 0xFF, 0xFF]);
    let mut oom_tables = valid_base_tables(
        2,
        &[(500, 0), (600, 0)],
        build_cmap_fmt4_single(u16::from(b'A'), 1),
        false,
    );
    oom_tables.extend([
        (*b"glyf", pentagon),
        (*b"loca", loca),
        (*b"fvar", fvar),
        (*b"HVAR", hvar_oom),
    ]);
    let oom_face = FontFace::from_bytes(&pack_sfnt_sorted(0x0001_0000, oom_tables))
        .expect("oversized HVAR map must not fail SFNT wrapper or OOM");
    assert_eq!(
        oom_face.advance_width_for_axes(1, &[("wght", 700.0)]),
        600.0
    );
    assert!(
        oom_face
            .outline_glyph_with_axes(1, &[("wght", 700.0)])
            .is_ok()
    );
}

#[test]
fn gsub_type1_and_type6_chain_context_with_feature_selection() {
    // Glyph map: K=1, O=2, o_alt=3, a_low=4, A=5, A_alt=6, T=7, T_alt=8.
    let cmap = build_cmap_fmt12(&[
        ('K' as u32, 'K' as u32, 1),
        ('O' as u32, 'O' as u32, 2),
        ('a' as u32, 'a' as u32, 4),
        ('A' as u32, 'A' as u32, 5),
        ('T' as u32, 'T' as u32, 7),
    ]);

    let push_u16s = |buf: &mut Vec<u8>, vals: &[u16]| {
        for &v in vals {
            buf.extend_from_slice(&v.to_be_bytes());
        }
    };
    let cov1 = |gids: &[u16]| -> Vec<u8> {
        let mut b = Vec::new();
        push_u16s(&mut b, &[1, gids.len() as u16]);
        push_u16s(&mut b, gids);
        b
    };

    // Lookup 0: Type 1 SingleSubst Format 2 (O=2 -> o_alt=3, A=5 -> A_alt=6, T=7 -> T_alt=8)
    let mut lk0_sub = Vec::new();
    let lk0_cov = cov1(&[2, 5, 7]);
    push_u16s(&mut lk0_sub, &[2, 12, 3, 3, 6, 8]); // fmt=2, covOff=12, count=3, substs=[3,6,8]
    lk0_sub.extend_from_slice(&lk0_cov);
    let mut lk0 = Vec::new();
    push_u16s(&mut lk0, &[1, 0, 1, 8]); // type=1, flag=0, subCount=1, subOff=8
    lk0.extend_from_slice(&lk0_sub);

    // Lookup 1: Type 6 ChainContext Format 3 (ss03):
    //   Subtable 0 (ignore sub K O' a): bt=[K], in=[O], la=[a], seqLookups=[]
    //   Subtable 1 (sub K O' by o_alt): bt=[K], in=[O], la=[], seqLookups=[(0, 0)]
    let build_fmt3 =
        |bt: &[&[u16]], inp: &[&[u16]], la: &[&[u16]], seq: &[(u16, u16)]| -> Vec<u8> {
            let mut hdr = Vec::new();
            let mut covs = Vec::new();
            let hdr_size =
                2 + 2 + bt.len() * 2 + 2 + inp.len() * 2 + 2 + la.len() * 2 + 2 + seq.len() * 4;
            push_u16s(&mut hdr, &[3, bt.len() as u16]);
            for &g in bt {
                push_u16s(&mut hdr, &[(hdr_size + covs.len()) as u16]);
                covs.extend_from_slice(&cov1(g));
            }
            push_u16s(&mut hdr, &[inp.len() as u16]);
            for &g in inp {
                push_u16s(&mut hdr, &[(hdr_size + covs.len()) as u16]);
                covs.extend_from_slice(&cov1(g));
            }
            push_u16s(&mut hdr, &[la.len() as u16]);
            for &g in la {
                push_u16s(&mut hdr, &[(hdr_size + covs.len()) as u16]);
                covs.extend_from_slice(&cov1(g));
            }
            push_u16s(&mut hdr, &[seq.len() as u16]);
            for &(si, li) in seq {
                push_u16s(&mut hdr, &[si, li]);
            }
            hdr.extend_from_slice(&covs);
            hdr
        };
    let st_ignore = build_fmt3(&[&[1]], &[&[2]], &[&[4]], &[]);
    let st_ko = build_fmt3(&[&[1]], &[&[2]], &[], &[(0, 0)]);
    let mut lk1 = Vec::new();
    let st0_off = 10u16;
    let st1_off = st0_off + st_ignore.len() as u16;
    push_u16s(&mut lk1, &[6, 0, 2, st0_off, st1_off]);
    lk1.extend_from_slice(&st_ignore);
    lk1.extend_from_slice(&st_ko);

    // Lookup 2: Type 6 ChainContext Format 3 (calt): sub A' T by A_alt; sub A_alt T' by T_alt
    let st_at0 = build_fmt3(&[], &[&[5]], &[&[7]], &[(0, 0)]);
    let st_at1 = build_fmt3(&[&[6]], &[&[7]], &[], &[(0, 0)]);
    let mut lk2 = Vec::new();
    let a0_off = 10u16;
    let a1_off = a0_off + st_at0.len() as u16;
    push_u16s(&mut lk2, &[6, 0, 2, a0_off, a1_off]);
    lk2.extend_from_slice(&st_at0);
    lk2.extend_from_slice(&st_at1);

    // ScriptList: 1 script 'DFLT' -> defaultLangSys with features [0, 1]
    let mut sl = Vec::new();
    push_u16s(&mut sl, &[1]); // scriptCount=1
    sl.extend_from_slice(b"DFLT");
    push_u16s(&mut sl, &[8]); // scriptOff=8
    push_u16s(&mut sl, &[4, 0]); // Script: defaultLangSys=4, langSysCount=0
    push_u16s(&mut sl, &[0, 0xFFFF, 2, 0, 1]); // LangSys: order=0, req=None, count=2, feats=[0,1]

    // FeatureList: 0='calt' -> [2], 1='ss03' -> [1]
    let mut fl = Vec::new();
    push_u16s(&mut fl, &[2]); // featureCount=2
    fl.extend_from_slice(b"calt");
    push_u16s(&mut fl, &[14]); // off=14
    fl.extend_from_slice(b"ss03");
    push_u16s(&mut fl, &[20]); // off=20
    push_u16s(&mut fl, &[0, 1, 2]); // calt -> lookup [2]
    push_u16s(&mut fl, &[0, 1, 1]); // ss03 -> lookup [1]

    // LookupList: [lk0, lk1, lk2]
    let mut ll = Vec::new();
    let l0_off = 8u16;
    let l1_off = l0_off + lk0.len() as u16;
    let l2_off = l1_off + lk1.len() as u16;
    push_u16s(&mut ll, &[3, l0_off, l1_off, l2_off]);
    ll.extend_from_slice(&lk0);
    ll.extend_from_slice(&lk1);
    ll.extend_from_slice(&lk2);

    // GSUB header
    let sl_off = 10u16;
    let fl_off = sl_off + sl.len() as u16;
    let ll_off = fl_off + fl.len() as u16;
    let mut gsub = Vec::new();
    push_u16s(&mut gsub, &[1, 0, sl_off, fl_off, ll_off]);
    gsub.extend_from_slice(&sl);
    gsub.extend_from_slice(&fl);
    gsub.extend_from_slice(&ll);

    let mut tables = base_tables(9, &[(500, 0); 9], cmap);
    let (glyf, loca) = build_triangle_glyf_loca(9);
    tables.extend([(*b"glyf", glyf), (*b"loca", loca), (*b"GSUB", gsub)]);
    let face = FontFace::from_bytes(&pack_sfnt(0x0001_0000, tables)).expect("parse gsub 1/6");

    // Default (`calt` on, `ss03` off): AT substitutes both glyphs in-place; KO stays plain.
    let at_default: Vec<u16> = face
        .shape_text("AT", 20.0, &[])
        .iter()
        .map(|g| g.glyph_id)
        .collect();
    assert_eq!(at_default, vec![6, 8]);
    let ko_default: Vec<u16> = face
        .shape_text("KO", 20.0, &[])
        .iter()
        .map(|g| g.glyph_id)
        .collect();
    assert_eq!(ko_default, vec![1, 2]);

    // Turning `calt` off suppresses AT substitution.
    let at_off: Vec<u16> = face
        .shape_text_with_features("AT", 20.0, &[], &[(*b"calt", false)])
        .iter()
        .map(|g| g.glyph_id)
        .collect();
    assert_eq!(at_off, vec![5, 7]);

    // Turning `ss03` on activates K + O -> K + o_alt, while `ignore sub K O' a` protects "KOa".
    let ko_ss03: Vec<u16> = face
        .shape_text_with_features("KO", 20.0, &[], &[(*b"ss03", true)])
        .iter()
        .map(|g| g.glyph_id)
        .collect();
    assert_eq!(ko_ss03, vec![1, 3]);
    let koa_ss03: Vec<u16> = face
        .shape_text_with_features("KOa", 20.0, &[], &[(*b"ss03", true)])
        .iter()
        .map(|g| g.glyph_id)
        .collect();
    assert_eq!(koa_ss03, vec![1, 2, 4]);
}

#[test]
fn gsub_extension_single_format1_and_chain_format2_null_classdefs() {
    // Glyphs: 0=.notdef, 1='A', 2='B', 3='A.alt' (via SingleSubst Format1 delta +2), 4='B.alt'
    let cmap = build_cmap_fmt12(&[(b'A' as u32, b'B' as u32, 1)]);
    let push_u16s = |dst: &mut Vec<u8>, vals: &[u16]| {
        for &v in vals {
            dst.extend_from_slice(&v.to_be_bytes());
        }
    };
    let cov = |gids: &[u16]| -> Vec<u8> {
        let mut v = Vec::new();
        push_u16s(&mut v, &[1, gids.len() as u16]);
        push_u16s(&mut v, gids);
        v
    };

    // Lookup 0: LookupType 7 (ExtensionSubst) wrapping LookupType 1 Format 1 (delta = +2: 1 -> 3).
    let mut single_fmt1 = Vec::new();
    push_u16s(&mut single_fmt1, &[1, 6, 2u16]); // format=1, covOff=6, deltaGlyphID=+2
    single_fmt1.extend_from_slice(&cov(&[1]));
    let mut ext_sub = Vec::new();
    push_u16s(&mut ext_sub, &[1, 1]); // substFormat=1, extensionLookupType=1
    ext_sub.extend_from_slice(&8u32.to_be_bytes()); // extensionOffset=8
    ext_sub.extend_from_slice(&single_fmt1);
    let mut lk0 = Vec::new();
    push_u16s(&mut lk0, &[7, 0, 1, 8]);
    lk0.extend_from_slice(&ext_sub);

    // Lookup 1: LookupType 6 Format 2 with NULL backtrackClassDef (0) and NULL lookaheadClassDef (0).
    // inputClassDef assigns glyph 1 ('A') -> class 1, glyph 2 ('B') -> class 2.
    // Rule in ChainClassSet[1]: backtrack=[], input=[class 2], lookahead=[], seqLookup=(0 -> lk0).
    let cov_a = cov(&[1]);
    let mut in_class_def = Vec::new();
    // ClassDef Format 1: format=1, startGlyphID=1, glyphCount=2, classes=[1, 2]
    push_u16s(&mut in_class_def, &[1, 1, 2, 1, 2]);
    let mut rule = Vec::new();
    push_u16s(&mut rule, &[0, 2, 2, 0, 1, 0, 0]); // bt=0, inCount=2, inClass[1]=2, la=0, seqCount=1, (0, lk0)
    let mut rule_set = Vec::new();
    push_u16s(&mut rule_set, &[1, 4]);
    rule_set.extend_from_slice(&rule);

    // Header: format(2) + covOff(2) + btClassOff(2)=0 + inClassOff(2) + laClassOff(2)=0 + setCount(2)=2 + sets[2](4) = 16
    let cov_off = 16u16;
    let in_cls_off = cov_off + cov_a.len() as u16;
    let set1_off = in_cls_off + in_class_def.len() as u16;
    let mut chain_fmt2 = Vec::new();
    push_u16s(
        &mut chain_fmt2,
        &[2, cov_off, 0, in_cls_off, 0, 2, 0, set1_off],
    );
    chain_fmt2.extend_from_slice(&cov_a);
    chain_fmt2.extend_from_slice(&in_class_def);
    chain_fmt2.extend_from_slice(&rule_set);
    let mut lk1 = Vec::new();
    push_u16s(&mut lk1, &[6, 0, 1, 8]);
    lk1.extend_from_slice(&chain_fmt2);

    // ScriptList with empty DFLT (defaultLangSys=0, langSysCount=0) and populated `latn` (preferred).
    let mut sl = Vec::new();
    push_u16s(&mut sl, &[2]);
    sl.extend_from_slice(b"DFLT");
    push_u16s(&mut sl, &[14]); // empty ScriptTable at +14 (4 bytes)
    sl.extend_from_slice(b"latn");
    push_u16s(&mut sl, &[18]); // populated ScriptTable at +18
    // DFLT ScriptTable (4 bytes): defaultLangSys=0, langSysCount=0
    push_u16s(&mut sl, &[0, 0]);
    // latn ScriptTable (4 bytes): defaultLangSys=4, langSysCount=0
    push_u16s(&mut sl, &[4, 0]);
    // latn DefaultLangSys: lookupOrder=0, req=0xFFFF, featCount=1, featIdx=[0]
    push_u16s(&mut sl, &[0, 0xFFFF, 1, 0]);

    // FeatureList: 1 feature `calt` -> [lk1]
    let mut fl = Vec::new();
    push_u16s(&mut fl, &[1]);
    fl.extend_from_slice(b"calt");
    push_u16s(&mut fl, &[8]);
    push_u16s(&mut fl, &[0, 1, 1]);

    // LookupList: [lk0, lk1]
    let mut ll = Vec::new();
    let l0_off = 6u16;
    let l1_off = l0_off + lk0.len() as u16;
    push_u16s(&mut ll, &[2, l0_off, l1_off]);
    ll.extend_from_slice(&lk0);
    ll.extend_from_slice(&lk1);

    let sl_off = 10u16;
    let fl_off = sl_off + sl.len() as u16;
    let ll_off = fl_off + fl.len() as u16;
    let mut gsub = Vec::new();
    push_u16s(&mut gsub, &[1, 0, sl_off, fl_off, ll_off]);
    gsub.extend_from_slice(&sl);
    gsub.extend_from_slice(&fl);
    gsub.extend_from_slice(&ll);

    let mut tables = base_tables(5, &[(500, 0); 5], cmap);
    let (glyf, loca) = build_triangle_glyf_loca(5);
    tables.extend([(*b"glyf", glyf), (*b"loca", loca), (*b"GSUB", gsub)]);
    let face = FontFace::from_bytes(&pack_sfnt(0x0001_0000, tables)).expect("parse fmt2 + ext");

    // "AB" matches ChainContext Format 2 (with NULL backtrack/lookahead classDefs) -> Extension -> Single Format 1 (+2)
    let ab: Vec<u16> = face
        .shape_text("AB", 20.0, &[])
        .iter()
        .map(|g| g.glyph_id)
        .collect();
    assert_eq!(ab, vec![3, 2]);
    // "AA" does not match class 2 at input[1], so glyph 1 stays unchanged.
    let aa: Vec<u16> = face
        .shape_text("AA", 20.0, &[])
        .iter()
        .map(|g| g.glyph_id)
        .collect();
    assert_eq!(aa, vec![1, 1]);
}

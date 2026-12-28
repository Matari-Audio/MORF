#![forbid(unsafe_code)]

use morf_font::variable::ShapedGlyph as StackShapedGlyph;
use morf_font::{
    AxisTag, BBox, Contour, FontEntry, FontError, FontFace, FontStack, FvarTable, GlyphOutline,
    GposTable, GvarTable, HvarTable, KernTable, Point, RasterScratch, Segment,
    apply_variation_deltas, hint_ppem_for_px, rasterize_outline, rasterize_outline_sdf,
    rasterize_outline_subpixel,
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
fn rasterize_outline_sdf_inside_edge_outside_and_scratch_reuse() {
    let square = GlyphOutline {
        glyph_id: 1,
        units_per_em: 1000,
        contours: vec![Contour {
            start: Point::new(0.5, 0.5),
            segments: vec![
                Segment::Line {
                    to: Point::new(10.5, 0.5),
                },
                Segment::Line {
                    to: Point::new(10.5, 10.5),
                },
                Segment::Line {
                    to: Point::new(0.5, 10.5),
                },
                Segment::Line {
                    to: Point::new(0.5, 0.5),
                },
            ],
        }],
        bbox: BBox {
            x_min: 0,
            y_min: 0,
            x_max: 11,
            y_max: 11,
        },
        advance_width: 12,
        left_side_bearing: 0,
    };
    let spread = 4.0f32;
    let mut scratch = RasterScratch::new();
    let sdf = rasterize_outline_sdf(&square, 1000.0, spread, &mut scratch);
    let pad = spread.ceil() as usize;
    assert_eq!((sdf.width, sdf.height), (11 + 2 * pad, 11 + 2 * pad));

    let center = sdf.bitmap[(pad + 5) * sdf.width + (pad + 5)];
    let edge = sdf.bitmap[(pad + 5) * sdf.width + pad];
    let outside = sdf.bitmap[0];
    assert!(
        center > 128,
        "interior center should be > 128, got {center}"
    );
    assert!(
        (edge as i32 - 128).abs() <= 2,
        "edge pixel should be ~128, got {edge}"
    );
    assert!(
        outside < 128,
        "exterior corner should be < 128, got {outside}"
    );

    let mut tables = base_tables(2, &[(500, 0), (600, 40)], build_cmap_fmt4_single(65, 1));
    let (glyf, loca) = build_triangle_glyf_loca(2);
    tables.extend([(*b"glyf", glyf), (*b"loca", loca)]);
    let face = FontFace::parse(&pack_sfnt(0x0001_0000, tables)).expect("parse ttf");
    let tri_sdf_reused = face
        .rasterize_glyph_sdf(1, 32.0, 4.0, &[], &mut scratch)
        .expect("tri sdf");
    let mut fresh_scratch = RasterScratch::new();
    let tri_sdf_fresh = face
        .rasterize_glyph_sdf(1, 32.0, 4.0, &[], &mut fresh_scratch)
        .expect("tri sdf fresh");
    assert_eq!(tri_sdf_reused, tri_sdf_fresh);
    assert!(tri_sdf_reused.bitmap.iter().any(|&v| v > 160));
    assert!(
        tri_sdf_reused
            .bitmap
            .iter()
            .any(|&v| (v as i32 - 128).abs() <= 4)
    );
    assert!(tri_sdf_reused.bitmap.iter().any(|&v| v < 64));
}

#[test]
fn edge_case_fixes_sdf_bearings_zero_area_subpx_and_compound_var_bbox() {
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
    let extreme = GlyphOutline {
        glyph_id: 1,
        units_per_em: 1000,
        contours: vec![mk_rect(
            -2_147_483_648.0,
            2_147_483_264.0,
            -2_147_483_392.0,
            2_147_483_520.0,
        )],
        bbox: BBox::default(),
        advance_width: 0,
        left_side_bearing: 0,
    };
    let sdf_ext = rasterize_outline_sdf(&extreme, 1000.0, 160.0, &mut scratch);
    assert!(sdf_ext.width > 0 && sdf_ext.bearing_x == i32::MIN && sdf_ext.bearing_y == i32::MAX);

    let cancelling = GlyphOutline {
        glyph_id: 1,
        units_per_em: 1000,
        contours: vec![
            mk_rect(0.0, 0.0, 10.0, 10.0),
            Contour {
                start: Point::new(0.0, 0.0),
                segments: vec![
                    Segment::Line {
                        to: Point::new(0.0, 10.0),
                    },
                    Segment::Line {
                        to: Point::new(10.0, 10.0),
                    },
                    Segment::Line {
                        to: Point::new(10.0, 0.0),
                    },
                    Segment::Line {
                        to: Point::new(0.0, 0.0),
                    },
                ],
            },
        ],
        bbox: BBox::default(),
        advance_width: 0,
        left_side_bearing: 0,
    };
    assert_eq!(
        rasterize_outline_sdf(&cancelling, 1000.0, 4.0, &mut scratch).width,
        0
    );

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
        &[(500, 0), (600, 40), (600, 40)],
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
fn fvar_parse_and_normalize() {
    let fvar = FvarTable::parse(&build_fvar(&[
        (*b"wght", 100.0, 400.0, 900.0),
        (*b"wdth", 75.0, 100.0, 125.0),
    ]))
    .expect("fvar");
    let w = fvar.axis(AxisTag::WGHT).expect("wght");
    assert!(
        fvar.axes.len() == 2
            && (w.normalize(400.0) - 0.0).abs() < 1e-6
            && (w.normalize(700.0) - 0.6).abs() < 1e-6
    );
    assert!(
        (w.normalize(100.0) + 1.0).abs() < 1e-6
            && (w.normalize(50.0) + 1.0).abs() < 1e-6
            && (w.normalize(1000.0) - 1.0).abs() < 1e-6
    );
}

#[test]
fn variation_deltas_scale_outline_points() {
    let mut o = GlyphOutline {
        glyph_id: 1,
        units_per_em: 1000,
        bbox: BBox::default(),
        advance_width: 600,
        left_side_bearing: 0,
        contours: vec![Contour {
            start: Point::new(10.0, 20.0),
            segments: vec![
                Segment::Line {
                    to: Point::new(50.0, 20.0),
                },
                Segment::Quad {
                    ctrl: Point::new(60.0, 40.0),
                    to: Point::new(50.0, 80.0),
                },
            ],
        }],
    };
    apply_variation_deltas(
        &mut o,
        0.5,
        &[(10.0, 0.0), (20.0, 0.0), (20.0, 10.0), (10.0, 20.0)],
    );
    assert_eq!(
        (
            o.contours[0].start,
            o.contours[0].segments[0],
            o.contours[0].segments[1]
        ),
        (
            Point::new(15.0, 20.0),
            Segment::Line {
                to: Point::new(60.0, 20.0)
            },
            Segment::Quad {
                ctrl: Point::new(70.0, 45.0),
                to: Point::new(55.0, 90.0)
            }
        )
    );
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
fn font_stack_fallback_and_same_face_kerning() {
    let kern = KernTable::parse(&build_kern_fmt0(&[(36, 57, -80)])).expect("kern");
    let stack = FontStack::new(vec![
        FontEntry {
            id: 1,
            units_per_em: 1000,
            glyphs: vec![('A', 36, 600), ('V', 57, 600)],
            kern,
        },
        FontEntry {
            id: 2,
            units_per_em: 1000,
            glyphs: vec![('\u{2605}', 10, 800)],
            kern: KernTable::default(),
        },
    ]);
    assert_eq!(
        (
            stack.resolve_char('A'),
            stack.resolve_char('\u{2605}'),
            stack.resolve_char('Z')
        ),
        (Some((1, 36, 600, 1000)), Some((2, 10, 800, 1000)), None)
    );
    assert_eq!(
        stack.shape_line("AV\u{2605}A", 100.0),
        vec![
            StackShapedGlyph {
                font_id: 1,
                glyph_id: 36,
                x_offset_px: 0.0,
                advance_px: 52.0
            },
            StackShapedGlyph {
                font_id: 1,
                glyph_id: 57,
                x_offset_px: 52.0,
                advance_px: 60.0
            },
            StackShapedGlyph {
                font_id: 2,
                glyph_id: 10,
                x_offset_px: 112.0,
                advance_px: 80.0
            },
            StackShapedGlyph {
                font_id: 1,
                glyph_id: 36,
                x_offset_px: 192.0,
                advance_px: 60.0
            },
        ]
    );
}

#[test]
fn hvar_u32_max_map_rejects_oom_and_null_subtable_succeeds() {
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
    hvar.extend_from_slice(&0u32.to_be_bytes());
    for v in [1u16, 1, 0, 0x4000, 0x4000] {
        hvar.extend_from_slice(&v.to_be_bytes());
    }
    assert_eq!(
        HvarTable::parse(&hvar)
            .expect("null subtable allowed")
            .advance_width_delta(0, &[1.0]),
        0.0
    );

    let map_off = hvar.len() as u32;
    hvar[8..12].copy_from_slice(&map_off.to_be_bytes());
    hvar.extend_from_slice(&[1, 0x00, 0xFF, 0xFF, 0xFF, 0xFF]);
    assert!(HvarTable::parse(&hvar).is_err());
}

#[test]
fn gvar_sparse_iup_interpolates_untouched_and_oob_shared_tuple_is_zero() {
    let (t0, t1) = ([2u8, 1, 0, 3, 1, 0, 40, 1, 0, 20], [0u8, 0, 99, 0, 99]);
    let mut g0 = Vec::new();
    for v in [
        2u16,
        14,
        t0.len() as u16,
        0xA000,
        0x4000,
        t1.len() as u16,
        0x2005,
    ] {
        g0.extend_from_slice(&v.to_be_bytes());
    }
    g0.extend_from_slice(&t0);
    g0.extend_from_slice(&t1);
    let mut gvar = Vec::new();
    for v in [1u16, 0, 1, 0] {
        gvar.extend_from_slice(&v.to_be_bytes());
    }
    gvar.extend_from_slice(&28u32.to_be_bytes());
    for v in [1u16, 1] {
        gvar.extend_from_slice(&v.to_be_bytes());
    }
    for v in [28u32, 0, g0.len() as u32] {
        gvar.extend_from_slice(&v.to_be_bytes());
    }
    gvar.extend_from_slice(&g0);
    let d = GvarTable::parse(&gvar).expect("gvar").compute_deltas(
        0,
        &[0.0, 50.0, 100.0, 100.0, 0.0],
        &[0.0, 25.0, 0.0, 100.0, 100.0],
        &[4],
        &[1.0],
    );
    assert_eq!(
        d,
        vec![
            (0.0, 0.0),
            (20.0, 5.0),
            (40.0, 0.0),
            (40.0, 20.0),
            (0.0, 20.0)
        ]
    );
}

#[test]
fn font_stack_non_finite_shape_line_returns_empty() {
    let stack = FontStack::new(vec![FontEntry {
        id: 1,
        units_per_em: 1000,
        glyphs: vec![('A', 1, 600)],
        kern: KernTable::default(),
    }]);
    for bad_px in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0, -5.0] {
        assert!(stack.shape_line("A", bad_px).is_empty());
    }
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
fn hint_ppem_for_px_buckets_ui_sizes_and_disables_hero_or_invalid_sizes() {
    assert_eq!(hint_ppem_for_px(12.0), 24);
    assert_eq!(hint_ppem_for_px(10.5), 21);
    assert_eq!(hint_ppem_for_px(11.25), 23);
    assert_eq!(hint_ppem_for_px(0.25), 2);
    assert_eq!(hint_ppem_for_px(48.0), 96);
    assert_eq!(hint_ppem_for_px(48.01), 0);
    assert_eq!(hint_ppem_for_px(72.0), 0);
    for bad in [0.0, -1.0, -14.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(hint_ppem_for_px(bad), 0, "expected 0 for {bad}");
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
fn ttc_face_index_distinguishes_content_hash() {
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
    let with_glyf = |mut tables: Vec<([u8; 4], Vec<u8>)>| {
        tables.push((*b"glyf", vec![0u8; 4]));
        tables.push((*b"loca", vec![0u8; 12]));
        tables.sort_by_key(|(tag, _)| *tag);
        tables
    };
    let sfnt0 = pack_sfnt(
        0x0001_0000,
        with_glyf(base_tables(
            2,
            &[(500, 0), (600, 10)],
            build_cmap_fmt4_single(b'A' as u16, 1),
        )),
    );
    let sfnt1 = pack_sfnt(
        0x0001_0000,
        with_glyf(base_tables(
            2,
            &[(500, 0), (850, 20)],
            build_cmap_fmt4_single(b'A' as u16, 1),
        )),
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
    // Default parse resolves index 0 with the same hash as parse_at(0).
    let default_face = FontFace::parse(&ttc).expect("default face");
    assert_eq!(default_face.face_index(), 0);
    assert_eq!(default_face.content_hash(), face0.content_hash());
}

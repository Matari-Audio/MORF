#!/usr/bin/env python3
"""Build the bundled Apache-2.0 Adobe Spectrum 2 icon font for `morf-kit-data`.

Reads official Spectrum 2 SVGs from a local checkout of `@react-spectrum/s2`
and compiles a compact monochrome TrueType icon font mapped to Unicode Private
Use Area codepoints (`U+E000..`).

Usage:
    python3 frameworks/morf-kits/tools/build-s2-icons.py --s2-dir <path/to/@react-spectrum/s2>

Zero external paths are hardcoded. The output file defaults to
`frameworks/morf-kits/crates/morf-kit-data/assets/spectrum2-icons.ttf`.
"""

from __future__ import annotations

import argparse
import math
import pathlib
import sys
import xml.etree.ElementTree as ET
from typing import Iterable

from fontTools.fontBuilder import FontBuilder
from fontTools.pens.cu2quPen import Cu2QuPen
from fontTools.pens.recordingPen import RecordingPen
from fontTools.pens.transformPen import TransformPen
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.svgLib.path import SVGPath
from fontTools.ttLib.tables._g_l_y_f import GlyphCoordinates

UPM = 1000
ASCENDER = 850
DESCENDER = -150
PUA_START = 0xE000
KAPPA = 4.0 * (math.sqrt(2.0) - 1.0) / 3.0

# Curated studio icon set: (Rust enum variant, relative SVG path under @react-spectrum/s2, scale).
# Weight scale < 1.0 is used only for ui-icons sourced from smaller viewBoxes so stroke weight
# matches the 20x20 workflow icon family optically.
ICONS: list[tuple[str, str, float]] = [
    # Navigation & chrome
    ("Settings", "s2wf-icons/S2_Icon_Settings_20_N.svg", 1.0),
    ("Close", "s2wf-icons/S2_Icon_Close_20_N.svg", 1.0),
    ("CloseCircle", "s2wf-icons/S2_Icon_CloseCircle_20_N.svg", 1.0),
    ("Add", "s2wf-icons/S2_Icon_Add_20_N.svg", 1.0),
    ("AddCircle", "s2wf-icons/S2_Icon_AddCircle_20_N.svg", 1.0),
    ("Remove", "ui-icons/S2_DashSize100.svg", 0.78),
    ("RemoveCircle", "s2wf-icons/S2_Icon_RemoveCircle_20_N.svg", 1.0),
    ("Delete", "s2wf-icons/S2_Icon_Delete_20_N.svg", 1.0),
    ("Check", "s2wf-icons/S2_Icon_Checkmark_20_N.svg", 1.0),
    ("CheckCircle", "s2wf-icons/S2_Icon_CheckmarkCircle_20_N.svg", 1.0),
    ("Menu", "s2wf-icons/S2_Icon_MenuHamburger_20_N.svg", 1.0),
    ("More", "s2wf-icons/S2_Icon_More_20_N.svg", 1.0),
    ("MoreVertical", "s2wf-icons/S2_Icon_MoreVertical_20_N.svg", 1.0),
    ("ChevronLeft", "s2wf-icons/S2_Icon_ChevronLeft_20_N.svg", 1.0),
    ("ChevronRight", "s2wf-icons/S2_Icon_ChevronRight_20_N.svg", 1.0),
    ("ChevronUp", "s2wf-icons/S2_Icon_ChevronUp_20_N.svg", 1.0),
    ("ChevronDown", "s2wf-icons/S2_Icon_ChevronDown_20_N.svg", 1.0),
    ("ChevronDoubleLeft", "s2wf-icons/S2_Icon_ChevronDoubleLeft_20_N.svg", 1.0),
    ("ChevronDoubleRight", "s2wf-icons/S2_Icon_ChevronDoubleRight_20_N.svg", 1.0),
    ("Maximize", "s2wf-icons/S2_Icon_Maximize_20_N.svg", 1.0),
    ("Minimize", "s2wf-icons/S2_Icon_Minimize_20_N.svg", 1.0),
    ("OpenIn", "s2wf-icons/S2_Icon_OpenIn_20_N.svg", 1.0),
    ("Search", "s2wf-icons/S2_Icon_Search_20_N.svg", 1.0),
    ("Filter", "s2wf-icons/S2_Icon_Filter_20_N.svg", 1.0),
    ("Refresh", "s2wf-icons/S2_Icon_Refresh_20_N.svg", 1.0),
    # Editing & history
    ("Edit", "s2wf-icons/S2_Icon_Edit_20_N.svg", 1.0),
    ("Copy", "s2wf-icons/S2_Icon_Copy_20_N.svg", 1.0),
    ("Paste", "s2wf-icons/S2_Icon_Paste_20_N.svg", 1.0),
    ("Cut", "s2wf-icons/S2_Icon_Cut_20_N.svg", 1.0),
    ("Duplicate", "s2wf-icons/S2_Icon_Duplicate_20_N.svg", 1.0),
    ("Undo", "s2wf-icons/S2_Icon_Undo_20_N.svg", 1.0),
    ("Redo", "s2wf-icons/S2_Icon_Redo_20_N.svg", 1.0),
    ("Revert", "s2wf-icons/S2_Icon_Revert_20_N.svg", 1.0),
    ("Draw", "s2wf-icons/S2_Icon_Draw_20_N.svg", 1.0),
    ("VectorDraw", "s2wf-icons/S2_Icon_VectorDraw_20_N.svg", 1.0),
    ("Crop", "s2wf-icons/S2_Icon_Crop_20_N.svg", 1.0),
    # Files & presets
    ("File", "s2wf-icons/S2_Icon_File_20_N.svg", 1.0),
    ("FileText", "s2wf-icons/S2_Icon_FileText_20_N.svg", 1.0),
    ("FileAdd", "s2wf-icons/S2_Icon_FileAdd_20_N.svg", 1.0),
    ("Folder", "s2wf-icons/S2_Icon_Folder_20_N.svg", 1.0),
    ("FolderOpen", "s2wf-icons/S2_Icon_FolderOpen_20_N.svg", 1.0),
    ("FolderAdd", "s2wf-icons/S2_Icon_FolderAdd_20_N.svg", 1.0),
    ("Save", "s2wf-icons/S2_Icon_SaveFloppy_20_N.svg", 1.0),
    ("Export", "s2wf-icons/S2_Icon_Export_20_N.svg", 1.0),
    ("Import", "s2wf-icons/S2_Icon_Import_20_N.svg", 1.0),
    ("Upload", "s2wf-icons/S2_Icon_Upload_20_N.svg", 1.0),
    ("Download", "s2wf-icons/S2_Icon_Download_20_N.svg", 1.0),
    # Audio & studio controls
    ("AudioWave", "s2wf-icons/S2_Icon_AudioWave_20_N.svg", 1.0),
    ("MusicNote", "s2wf-icons/S2_Icon_MusicNote_20_N.svg", 1.0),
    ("VolumeOff", "s2wf-icons/S2_Icon_VolumeOff_20_N.svg", 1.0),
    ("VolumeLow", "s2wf-icons/S2_Icon_VolumeOne_20_N.svg", 1.0),
    ("VolumeHigh", "s2wf-icons/S2_Icon_VolumeTwo_20_N.svg", 1.0),
    ("Microphone", "s2wf-icons/S2_Icon_Microphone_20_N.svg", 1.0),
    ("MicrophoneOff", "s2wf-icons/S2_Icon_MicrophoneOff_20_N.svg", 1.0),
    ("Play", "s2wf-icons/S2_Icon_Play_20_N.svg", 1.0),
    ("Pause", "s2wf-icons/S2_Icon_Pause_20_N.svg", 1.0),
    ("Stop", "s2wf-icons/S2_Icon_StopProcessing_20_N.svg", 1.0),
    ("Keyboard", "s2wf-icons/S2_Icon_Keyboard_20_N.svg", 1.0),
    ("Link", "s2wf-icons/S2_Icon_Link_20_N.svg", 1.0),
    ("Unlink", "s2wf-icons/S2_Icon_UnLink_20_N.svg", 1.0),
    ("Lock", "s2wf-icons/S2_Icon_Lock_20_N.svg", 1.0),
    ("LockOpen", "s2wf-icons/S2_Icon_LockOpen_20_N.svg", 1.0),
    ("PinOn", "s2wf-icons/S2_Icon_PinOn_20_N.svg", 1.0),
    ("PinOff", "s2wf-icons/S2_Icon_PinOff_20_N.svg", 1.0),
    ("Grid", "s2wf-icons/S2_Icon_ViewGrid_20_N.svg", 1.0),
    ("GridsAndRulers", "s2wf-icons/S2_Icon_GridsAndRulers_20_N.svg", 1.0),
    ("PluginGear", "s2wf-icons/S2_Icon_PluginGear_20_N.svg", 1.0),
    ("SpeedFast", "s2wf-icons/S2_Icon_SpeedFast_20_N.svg", 1.0),
    ("Clock", "s2wf-icons/S2_Icon_Clock_20_N.svg", 1.0),
    ("Contrast", "s2wf-icons/S2_Icon_Contrast_20_N.svg", 1.0),
    ("Color", "s2wf-icons/S2_Icon_Color_20_N.svg", 1.0),
    ("ColorHarmony", "s2wf-icons/S2_Icon_ColorHarmony_20_N.svg", 1.0),
    ("Eyedropper", "s2wf-icons/S2_Icon_Eyedropper_20_N.svg", 1.0),
    ("Star", "s2wf-icons/S2_Icon_Star_20_N.svg", 1.0),
    ("StarFilled", "s2wf-icons/S2_Icon_StarFilled_20_N.svg", 1.0),
    ("Heart", "s2wf-icons/S2_Icon_Heart_20_N.svg", 1.0),
    ("HeartFilled", "s2wf-icons/S2_Icon_HeartFilled_20_N.svg", 1.0),
    ("Info", "s2wf-icons/S2_Icon_InfoCircle_20_N.svg", 1.0),
    ("Warning", "s2wf-icons/S2_Icon_AlertTriangle_20_N.svg", 1.0),
    ("Help", "s2wf-icons/S2_Icon_HelpCircle_20_N.svg", 1.0),
    ("Eye", "s2wf-icons/S2_Icon_Visibility_20_N.svg", 1.0),
    ("EyeOff", "s2wf-icons/S2_Icon_VisibilityOff_20_N.svg", 1.0),
    ("DragHandle", "ui-icons/S2_DragHandleSize200.svg", 0.88),
    ("Shuffle", "s2wf-icons/S2_Icon_Shuffle_20_N.svg", 1.0),
    ("RotateCcw", "s2wf-icons/S2_Icon_RotateCCW_20_N.svg", 1.0),
    ("RotateCw", "s2wf-icons/S2_Icon_RotateCW_20_N.svg", 1.0),
    ("ZoomIn", "s2wf-icons/S2_Icon_ZoomIn_20_N.svg", 1.0),
    ("ZoomOut", "s2wf-icons/S2_Icon_ZoomOut_20_N.svg", 1.0),
    ("ZoomFit", "s2wf-icons/S2_Icon_ZoomFitToScreen_20_N.svg", 1.0),
    ("FullScreen", "s2wf-icons/S2_Icon_FullScreen_20_N.svg", 1.0),
    ("FullScreenExit", "s2wf-icons/S2_Icon_FullScreenExit_20_N.svg", 1.0),
    ("Layers", "s2wf-icons/S2_Icon_Layers_20_N.svg", 1.0),
    ("ZoomFitToHeight", "s2wf-icons/S2_Icon_ZoomFitToHeight_20_N.svg", 1.0),
    ("ZoomFitToWidth", "s2wf-icons/S2_Icon_ZoomFitToWidth_20_N.svg", 1.0),
]


def _local_tag(tag: str) -> str:
    return tag.split("}", 1)[-1]


def _parse_float(elem: ET.Element, attr: str, default: float = 0.0) -> float:
    raw = elem.attrib.get(attr)
    return default if raw is None else float(raw)


def _draw_ellipse(pen, cx: float, cy: float, rx: float, ry: float) -> None:
    # Draw clockwise in SVG y-down coordinates so Y-flip yields TrueType CW outer contour.
    kx, ky = rx * KAPPA, ry * KAPPA
    pen.moveTo((cx, cy - ry))
    pen.curveTo((cx + kx, cy - ry), (cx + rx, cy - ky), (cx + rx, cy))
    pen.curveTo((cx + rx, cy + ky), (cx + kx, cy + ry), (cx, cy + ry))
    pen.curveTo((cx - kx, cy + ry), (cx - rx, cy + ky), (cx - rx, cy))
    pen.curveTo((cx - rx, cy - ky), (cx - kx, cy - ry), (cx, cy - ry))
    pen.closePath()


def _draw_rect(pen, x: float, y: float, w: float, h: float, rx: float, ry: float) -> None:
    if rx <= 0.0 and ry <= 0.0:
        pen.moveTo((x, y))
        pen.lineTo((x + w, y))
        pen.lineTo((x + w, y + h))
        pen.lineTo((x, y + h))
        pen.closePath()
        return
    if rx <= 0.0:
        rx = ry
    if ry <= 0.0:
        ry = rx
    rx = min(rx, w * 0.5)
    ry = min(ry, h * 0.5)
    kx, ky = rx * KAPPA, ry * KAPPA
    # Clockwise in SVG y-down coordinates.
    pen.moveTo((x + rx, y))
    pen.lineTo((x + w - rx, y))
    pen.curveTo((x + w - rx + kx, y), (x + w, y + ry - ky), (x + w, y + ry))
    pen.lineTo((x + w, y + h - ry))
    pen.curveTo((x + w, y + h - ry + ky), (x + w - rx + kx, y + h), (x + w - rx, y + h))
    pen.lineTo((x + rx, y + h))
    pen.curveTo((x + rx - kx, y + h), (x, y + h - ry + ky), (x, y + h - ry))
    pen.lineTo((x, y + ry))
    pen.curveTo((x, y + ry - ky), (x + rx - kx, y), (x + rx, y))
    pen.closePath()


def _parse_points(raw: str) -> list[tuple[float, float]]:
    nums = [float(tok) for tok in raw.replace(",", " ").split()]
    return [(nums[i], nums[i + 1]) for i in range(0, len(nums) - 1, 2)]


def _iter_visible_shapes(root: ET.Element) -> Iterable[ET.Element]:
    def walk(elem: ET.Element, parent_opacity: float) -> Iterable[ET.Element]:
        opacity = parent_opacity * _parse_float(elem, "opacity", 1.0)
        if opacity < 0.6:
            return
        if elem.attrib.get("fill", "").strip().lower() == "none":
            return
        tag = _local_tag(elem.tag)
        if tag in ("svg", "g"):
            for child in elem:
                yield from walk(child, opacity)
        elif tag in ("path", "rect", "circle", "ellipse", "polygon"):
            fill_opacity = _parse_float(elem, "fill-opacity", 1.0)
            if opacity * fill_opacity >= 0.6:
                yield elem

    yield from walk(root, 1.0)


def _svg_to_tt_glyph(svg_path: pathlib.Path, extra_scale: float) -> object:
    root = ET.parse(svg_path).getroot()
    vb = root.attrib.get("viewBox", "0 0 20 20").replace(",", " ").split()
    vb_x, vb_y, vb_w, vb_h = (float(vb[0]), float(vb[1]), float(vb[2]), float(vb[3]))

    # Map SVG viewBox centered into the 1000x1000 em box with Y flipped to font space.
    base_scale = (UPM / max(vb_w, vb_h)) * extra_scale
    cx_svg = vb_x + vb_w * 0.5
    cy_svg = vb_y + vb_h * 0.5
    cx_font = UPM * 0.5
    cy_font = (ASCENDER + DESCENDER) * 0.5
    tx = cx_font - cx_svg * base_scale
    ty = cy_font + cy_svg * base_scale
    matrix = (base_scale, 0.0, 0.0, -base_scale, tx, ty)

    tt_pen = TTGlyphPen(None)
    # reverse_direction=False preserves visually CW outers / CCW holes after Y-flip.
    cu2qu_pen = Cu2QuPen(tt_pen, max_err=1.0, reverse_direction=False)
    xform_pen = TransformPen(cu2qu_pen, matrix)

    shape_count = 0
    for elem in _iter_visible_shapes(root):
        tag = _local_tag(elem.tag)
        if tag == "path":
            d = elem.attrib.get("d", "").strip()
            if not d:
                continue
            svg_p = SVGPath.fromstring(f'<path d="{d}"/>')
            # Parse directly into a recording pen so we can keep every subpath cleanly.
            rec = RecordingPen()
            svg_p.draw(rec)
            rec.replay(xform_pen)
            shape_count += 1
        elif tag == "circle":
            _draw_ellipse(
                xform_pen,
                _parse_float(elem, "cx"),
                _parse_float(elem, "cy"),
                _parse_float(elem, "r"),
                _parse_float(elem, "r"),
            )
            shape_count += 1
        elif tag == "ellipse":
            _draw_ellipse(
                xform_pen,
                _parse_float(elem, "cx"),
                _parse_float(elem, "cy"),
                _parse_float(elem, "rx"),
                _parse_float(elem, "ry"),
            )
            shape_count += 1
        elif tag == "rect":
            _draw_rect(
                xform_pen,
                _parse_float(elem, "x"),
                _parse_float(elem, "y"),
                _parse_float(elem, "width"),
                _parse_float(elem, "height"),
                _parse_float(elem, "rx"),
                _parse_float(elem, "ry"),
            )
            shape_count += 1
        elif tag == "polygon":
            pts = _parse_points(elem.attrib.get("points", ""))
            if len(pts) >= 3:
                xform_pen.moveTo(pts[0])
                for pt in pts[1:]:
                    xform_pen.lineTo(pt)
                xform_pen.closePath()
                shape_count += 1

    if shape_count == 0:
        raise ValueError(f"no drawable shapes extracted from {svg_path}")

    glyph = tt_pen.glyph()
    if glyph.numberOfContours <= 0:
        raise ValueError(f"empty glyph generated from {svg_path}")

    # Round coordinates to integer font units and drop near-duplicate overlapping contours
    # (some upstream SVGs export stacked identical shapes that cancel under even-odd fills).
    coords, end_pts, flags = glyph.getCoordinates(None)
    new_coords: list[tuple[int, int]] = []
    new_flags: list[int] = []
    new_ends: list[int] = []
    kept_boxes: list[tuple[int, int, int, int]] = []
    start = 0
    for end in end_pts:
        c_pts = [(round(coords[i][0]), round(coords[i][1])) for i in range(start, end + 1)]
        c_flags = [flags[i] for i in range(start, end + 1)]
        start = end + 1
        xs = [p[0] for p in c_pts]
        ys = [p[1] for p in c_pts]
        box = (min(xs), min(ys), max(xs), max(ys))
        if any(all(abs(a - b) <= 5 for a, b in zip(box, prev)) for prev in kept_boxes):
            continue
        kept_boxes.append(box)
        new_coords.extend(c_pts)
        new_flags.extend(c_flags)
        new_ends.append(len(new_coords) - 1)

    glyph.numberOfContours = len(new_ends)
    glyph.coordinates = GlyphCoordinates(new_coords)
    glyph.endPtsOfContours = new_ends
    glyph.flags = bytearray(new_flags)
    return glyph


def build_font(s2_dir: pathlib.Path, out_path: pathlib.Path) -> None:
    glyph_order = [".notdef"] + [name for name, _, _ in ICONS]
    cmap: dict[int, str] = {}
    glyphs = {".notdef": TTGlyphPen(None).glyph()}
    metrics = {".notdef": (UPM, 0)}

    for idx, (name, rel, scale) in enumerate(ICONS):
        svg_path = s2_dir / rel
        if not svg_path.exists():
            raise FileNotFoundError(f"missing Spectrum 2 SVG for {name}: {svg_path}")
        glyph = _svg_to_tt_glyph(svg_path, scale)
        glyph.recalcBounds(glyphs)
        cp = PUA_START + idx
        cmap[cp] = name
        glyphs[name] = glyph
        metrics[name] = (UPM, glyph.xMin)

    fb = FontBuilder(UPM, isTTF=True)
    fb.setupGlyphOrder(glyph_order)
    fb.setupCharacterMap(cmap)
    fb.setupGlyf(glyphs)
    fb.setupHorizontalMetrics(metrics)
    fb.setupHorizontalHeader(ascent=ASCENDER, descent=DESCENDER, lineGap=0)
    fb.setupNameTable(
        {
            "familyName": "Spectrum 2 Icons",
            "styleName": "Regular",
            "uniqueFontIdentifier": "Spectrum2Icons-Regular",
            "fullName": "Spectrum 2 Icons",
            "version": "Version 1.0",
            "psName": "Spectrum2Icons-Regular",
            "licenseDescription": "Apache License 2.0",
        }
    )
    fb.setupOS2(
        sTypoAscender=ASCENDER,
        sTypoDescender=DESCENDER,
        sTypoLineGap=0,
        usWinAscent=ASCENDER,
        usWinDescent=abs(DESCENDER),
        achVendID="ADBE",
    )
    fb.setupPost()

    out_path.parent.mkdir(parents=True, exist_ok=True)
    fb.save(out_path)
    print(f"Wrote {out_path} ({len(ICONS)} icons, {out_path.stat().st_size} bytes)")


def main() -> int:
    repo_kits = pathlib.Path(__file__).resolve().parent.parent
    default_out = repo_kits / "crates" / "morf-kit-data" / "assets" / "spectrum2-icons.ttf"
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--s2-dir",
        type=pathlib.Path,
        required=True,
        help="Path to @react-spectrum/s2 containing s2wf-icons/ and ui-icons/",
    )
    parser.add_argument(
        "--out",
        type=pathlib.Path,
        default=default_out,
        help="Output TrueType font path",
    )
    args = parser.parse_args()
    build_font(args.s2_dir, args.out)
    return 0


if __name__ == "__main__":
    sys.exit(main())

#!/usr/bin/env python3
"""Comprehensive unittest suite for morf_doctor.py."""

from __future__ import annotations

import contextlib
import io
import tempfile
import unittest
from pathlib import Path

import morf_doctor


class TestMorfDoctorRules(unittest.TestCase):
    # ------------------------------------------------------------------
    # MORF001: Folded crate paths
    # ------------------------------------------------------------------

    def test_morf001_detects_and_fixes_folded_crates(self) -> None:
        src = (
            "use morf_material::{Capture, Material};\n"
            "use morf_motion::Spring;\n"
            "fn demo() {\n"
            "    let _ = morf_material::resize_capture();\n"
            "    let _ = morf_motion::Ease::Out;\n"
            "}\n"
        )
        diags = morf_doctor.analyze_source(Path("src/lib.rs"), src)
        codes = [d.code for d in diags]
        self.assertEqual(codes, ["MORF001", "MORF001", "MORF001", "MORF001"])
        self.assertTrue(all(d.severity == "error" for d in diags))

        fixed, count = morf_doctor.apply_fixes(src, diags)
        self.assertEqual(count, 4)
        expected = (
            "use morf_scene::material::{Capture, Material};\n"
            "use morf_layout::motion::Spring;\n"
            "fn demo() {\n"
            "    let _ = morf_scene::material::resize_capture();\n"
            "    let _ = morf_layout::motion::Ease::Out;\n"
            "}\n"
        )
        self.assertEqual(fixed, expected)
        # Idempotency check
        self.assertEqual(morf_doctor.analyze_source(Path("src/lib.rs"), fixed), [])

    def test_morf001_ignores_comments_strings_and_already_migrated_paths(self) -> None:
        src = (
            "// use morf_material::Capture;\n"
            "/* morf_motion::Spring */\n"
            'const DOC: &str = "morf_material::Material and morf_motion::Ease";\n'
            'const RAW: &str = r#"morf_material::Capture"#;\n'
            "use morf_scene::material::Capture;\n"
            "use morf_layout::motion::Spring;\n"
        )
        diags = morf_doctor.analyze_source(Path("src/lib.rs"), src)
        self.assertEqual(diags, [])

    # ------------------------------------------------------------------
    # MORF002: Magic pixel spacing
    # ------------------------------------------------------------------

    def test_morf002_detects_and_fixes_all_magic_spacing_values(self) -> None:
        src = (
            "fn layout() {\n"
            "    let _ = col![a, b]\n"
            "        .gap(4.)\n"
            "        .pad(8.0)\n"
            "        .gap(12)\n"
            "        .pad(16.)\n"
            "        .gap(24.0_f64);\n"
            "}\n"
        )
        diags = morf_doctor.analyze_source(Path("src/ui.rs"), src)
        self.assertEqual([d.code for d in diags], ["MORF002"] * 5)
        self.assertTrue(all(d.severity == "warning" for d in diags))

        fixed, count = morf_doctor.apply_fixes(src, diags)
        self.assertEqual(count, 5)
        self.assertIn(".gap(SpacingToken::Xs)", fixed)
        self.assertIn(".pad(SpacingToken::S)", fixed)
        self.assertIn(".gap(SpacingToken::M)", fixed)
        self.assertIn(".pad(SpacingToken::L)", fixed)
        self.assertIn(".gap(SpacingToken::Xl)", fixed)
        # Idempotency check
        self.assertEqual(morf_doctor.analyze_source(Path("src/ui.rs"), fixed), [])

    def test_morf002_tuple_pad_and_non_magic_values(self) -> None:
        src = (
            "fn layout() {\n"
            "    let _ = row![a, b].pad((8., 16.)).gap(10.).pad(SpacingToken::M);\n"
            "}\n"
        )
        diags = morf_doctor.analyze_source(Path("src/ui.rs"), src)
        self.assertEqual([d.code for d in diags], ["MORF002"])
        fixed, count = morf_doctor.apply_fixes(src, diags)
        self.assertEqual(count, 1)
        self.assertIn(".pad((SpacingToken::S, SpacingToken::L))", fixed)
        self.assertIn(".gap(10.)", fixed)
        self.assertIn(".pad(SpacingToken::M)", fixed)

    # ------------------------------------------------------------------
    # MORF003: Raw layout geometry & escape hatches
    # ------------------------------------------------------------------

    def test_morf003_flags_raw_w_h_offset_but_not_zero_or_pin(self) -> None:
        src = (
            "fn panel() {\n"
            "    let _ = block().w(120.).h(1.).offset(10., 20.).pin(Pin::to(\"k\")).w(0.).h(0);\n"
            "}\n"
        )
        diags = morf_doctor.analyze_source(Path("src/panel.rs"), src)
        self.assertEqual([d.code for d in diags], ["MORF003", "MORF003", "MORF003"])
        self.assertTrue(all(d.severity == "error" for d in diags))
        self.assertTrue(all(d.edit is None for d in diags))
        self.assertTrue(all("escape-hatch" in (d.note_text or "") for d in diags))

    def test_morf003_respects_escape_hatch_and_semantic_sizing(self) -> None:
        semantic_src = "fn panel() { let _ = block().w(ControlSize::Md).h(Hairline); }\n"
        self.assertEqual(morf_doctor.analyze_source(Path("src/panel.rs"), semantic_src), [])

        raw_src = "fn raw() { let _ = block().w(120.).h(48.).offset(4., 8.).pin(Pin::Top); }\n"
        # Escape-hatch directory
        self.assertEqual(morf_doctor.analyze_source(Path("src/escape_hatch/knob.rs"), raw_src), [])
        # File-level pragma
        pragma_src = "// morf-doctor: escape-hatch\n" + raw_src
        self.assertEqual(morf_doctor.analyze_source(Path("src/custom.rs"), pragma_src), [])
        # Line-level allow comment
        inline_src = "// morf-doctor: allow(MORF003)\nlet _ = block().w(120.);\n"
        self.assertEqual(morf_doctor.analyze_source(Path("src/custom.rs"), inline_src), [])

    # ------------------------------------------------------------------
    # MORF004: .union(Role::...|Fill::...) with ZERO false positives
    # ------------------------------------------------------------------

    def test_morf004_flags_role_and_fill_union_with_weld_guidance(self) -> None:
        src = (
            "fn shell() {\n"
            "    let a = row![x, y].union(Role::Surface);\n"
            "    let b = row![x, y].union(Fill::None);\n"
            "    let c = row![x, y].union(morf_scene::Role::Raised);\n"
            "}\n"
        )
        diags = morf_doctor.analyze_source(Path("src/shell.rs"), src)
        self.assertEqual([d.code for d in diags], ["MORF004", "MORF004", "MORF004"])
        self.assertTrue(all(d.severity == "warning" for d in diags))
        for d in diags:
            self.assertIn("CSG", d.help_text)
            self.assertIn(".weld(Weld::all())", d.help_text)
            self.assertIn(".unweld()", d.help_text)

    def test_morf004_zero_false_positives_on_rect_and_hashset_union(self) -> None:
        src = (
            "use std::collections::{BTreeSet, HashSet};\n"
            "fn geometry_and_sets(a: Rect, r: Rect, s1: &HashSet<i32>, s2: &HashSet<i32>, b1: &BTreeSet<i32>, b2: &BTreeSet<i32>) {\n"
            "    let _ = a.union(r);\n"
            "    let _ = Rect::union(a, r);\n"
            "    let _ = b.map_or(r, |b| b.union(r));\n"
            "    let _ = s1.union(s2);\n"
            "    let _ = HashSet::union(s1, s2);\n"
            "    let _ = s1.union(&other);\n"
            "    let _ = b1.union(b2);\n"
            "    // .union(Role::Surface) inside a comment\n"
            '    let _ = ".union(Fill::None)";\n'
            "}\n"
        )
        diags = morf_doctor.analyze_source(Path("src/geom.rs"), src)
        self.assertEqual(diags, [])


class TestMorfDoctorCli(unittest.TestCase):
    def _run_cli(self, argv: list[str]) -> tuple[int, str, str]:
        stdout = io.StringIO()
        stderr = io.StringIO()
        with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            rc = morf_doctor.run_cli(argv)
        return rc, stdout.getvalue(), stderr.getvalue()

    def test_cli_check_explain_dry_run_and_fix(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            target_file = repo / "src" / "plugin.rs"
            target_file.parent.mkdir(parents=True)
            original = (
                "use morf_material::Capture;\n"
                "use morf_motion::Spring;\n"
                "fn view() {\n"
                "    let _ = row![a, b].gap(8.).pad(16.).w(100.).union(Role::Surface);\n"
                "    let _ = rect.union(other_rect);\n"
                "    let _ = set_a.union(&set_b);\n"
                "}\n"
            )
            target_file.write_text(original, encoding="utf-8")

            # 1. --check --explain: exits non-zero (errors present) and prints rustc-style diagnostics
            rc, out, err = self._run_cli(["--check", "--explain", str(repo)])
            self.assertEqual(rc, 1)
            self.assertEqual(err, "")
            self.assertIn("error[MORF001]:", out)
            self.assertIn("warning[MORF002]:", out)
            self.assertIn("error[MORF003]:", out)
            self.assertIn("warning[MORF004]:", out)
            self.assertIn("-->", out)
            self.assertIn("= help:", out)
            self.assertIn("= note:", out)
            # File untouched by --check
            self.assertEqual(target_file.read_text(encoding="utf-8"), original)

            # 2. --fix --dry-run: prints unified diff preview without modifying file
            rc, out, err = self._run_cli(["--fix", "--dry-run", str(repo)])
            self.assertEqual(rc, 0)
            self.assertIn("--- a/", out)
            self.assertIn("+++ b/", out)
            self.assertIn("+use morf_scene::material::Capture;", out)
            self.assertIn("+use morf_layout::motion::Spring;", out)
            self.assertIn(".gap(SpacingToken::S).pad(SpacingToken::L)", out)
            self.assertEqual(target_file.read_text(encoding="utf-8"), original)

            # 3. --fix: writes auto-fixes in place
            rc, out, err = self._run_cli(["--fix", str(repo)])
            self.assertEqual(rc, 0)
            updated = target_file.read_text(encoding="utf-8")
            self.assertIn("use morf_scene::material::Capture;", updated)
            self.assertIn("use morf_layout::motion::Spring;", updated)
            self.assertIn(".gap(SpacingToken::S).pad(SpacingToken::L)", updated)
            # Untouched non-MORF union calls preserved verbatim
            self.assertIn("rect.union(other_rect)", updated)
            self.assertIn("set_a.union(&set_b)", updated)

            # 4. Second --fix --dry-run produces no diff (idempotent)
            rc, out, err = self._run_cli(["--fix", "--dry-run", str(repo)])
            self.assertEqual(rc, 0)
            self.assertNotIn("+++ b/", out)

    def test_cli_check_passes_when_only_warnings_or_clean(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            clean_file = repo / "clean.rs"
            clean_file.write_text(
                "use morf_scene::material::Capture;\n"
                "fn ok(a: Rect, b: Rect) { let _ = a.union(b); }\n",
                encoding="utf-8",
            )
            rc, out, _ = self._run_cli(["--check", str(repo)])
            self.assertEqual(rc, 0)
            self.assertIn("0 error(s), 0 warning(s)", out)

    def test_cli_skips_target_and_vendor_by_default(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            (repo / "target").mkdir()
            (repo / "vendor").mkdir()
            (repo / "target" / "gen.rs").write_text("use morf_material::Capture;\n", encoding="utf-8")
            (repo / "vendor" / "dep.rs").write_text("use morf_motion::Spring;\n", encoding="utf-8")

            rc, out, _ = self._run_cli(["--check", str(repo)])
            self.assertEqual(rc, 0)
            self.assertIn("scanned 0 file(s)", out)

            rc_v, out_v, _ = self._run_cli(["--check", "--include-vendored", str(repo)])
            self.assertEqual(rc_v, 1)
            self.assertIn("scanned 1 file(s)", out_v)


if __name__ == "__main__":
    unittest.main()

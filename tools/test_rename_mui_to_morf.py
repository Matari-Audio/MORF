#!/usr/bin/env python3
"""Comprehensive unittest suite for tools/rename_mui_to_morf.py."""

from __future__ import annotations

import contextlib
import io
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

# Ensure tools/ directory is importable regardless of working directory.
TOOLS_DIR = Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import rename_mui_to_morf as rmm


def _init_git_repo(root: Path) -> None:
    subprocess.run(["git", "init", "-q"], cwd=root, check=True)
    subprocess.run(["git", "config", "user.email", "test@matari-audio.com"], cwd=root, check=True)
    subprocess.run(["git", "config", "user.name", "Test Runner"], cwd=root, check=True)
    subprocess.run(["git", "add", "-A"], cwd=root, check=True)
    subprocess.run(["git", "-c", "core.hooksPath=/dev/null", "-c", "commit.gpgsign=false", "commit", "-q", "--no-verify", "-m", "Initial fixture"], cwd=root, check=True)


def _create_fixture_tree(root: Path) -> None:
    """Create a realistic miniature MUI workspace fixture."""
    (root / "Cargo.toml").write_text(
        '[workspace]\n'
        'members = ["crates/mui", "crates/mui-scene"]\n'
        'exclude = ["vendor/vello_cpu"]\n\n'
        '[workspace.dependencies]\n'
        'mui = { path = "crates/mui" }\n'
        'mui-scene = { path = "crates/mui-scene" }\n',
        encoding="utf-8",
    )

    scene_src = root / "crates" / "mui-scene" / "src"
    scene_src.mkdir(parents=True)
    (root / "crates" / "mui-scene" / "Cargo.toml").write_text(
        '[package]\nname = "mui-scene"\nversion = "0.4.2"\n',
        encoding="utf-8",
    )
    (scene_src / "lib.rs").write_text(
        'use mui_scene::node::MuiNode;\n'
        'pub struct MuiApp;\n'
        'pub const DIAG_CODE: &str = "MUI001";\n'
        'pub const PORTUGUESE_WORD: &str = "muito obrigado";\n'
        'pub const PERSON_NAME: &str = "John Muir";\n'
        'pub const ISLAND_NAME: &str = "samui";\n'
        'pub const REPO_URL: &str = "https://github.com/Matari-Audio/MUI";\n'
        'pub const EXT_URL: &str = "https://example.com/frameworks/mui/guide";\n',
        encoding="utf-8",
    )
    (scene_src / "mui_node.rs").write_text(
        "pub struct MuiNode { pub id: u32 }\n",
        encoding="utf-8",
    )

    # WGSL, YAML, Shell, Markdown, and Python files
    (root / "crates" / "mui-scene" / "shader.wgsl").write_text(
        "struct MuiUniforms { mui_scale: f32, }\n",
        encoding="utf-8",
    )
    (root / ".github" / "workflows").mkdir(parents=True)
    (root / ".github" / "workflows" / "mui-ci.yml").write_text(
        "name: MUI CI\non: [push]\njobs:\n  mui_check:\n    runs-on: ubuntu-latest\n",
        encoding="utf-8",
    )
    (root / "README.md").write_text(
        "# MUI\n"
        "[Playground](https://matari-audio.github.io/MUI/)\n"
        "See https://github.com/Matari-Audio/dsp-research/blob/main/frameworks/mui/notes.md\n"
        "Use `MuiApp` and error code `MUI001` (not muito).\n",
        encoding="utf-8",
    )

    # Vendor directory (must be completely untouched)
    vendor_dir = root / "vendor" / "vello_cpu"
    vendor_dir.mkdir(parents=True)
    (vendor_dir / "MUI-PATCHES.md").write_text(
        "# MUI patches for vello_cpu\nKeep mui_scene intact here.\n",
        encoding="utf-8",
    )
    (vendor_dir / "Cargo.toml").write_text(
        '[package]\nname = "vello_cpu"\n# mui vendor note\n',
        encoding="utf-8",
    )

    # Target directory (must be completely untouched)
    target_dir = root / "target" / "debug"
    target_dir.mkdir(parents=True)
    (target_dir / "mui-cache.rs").write_text("const MUI: &str = \"mui\";\n", encoding="utf-8")

    # Binary file with .rs extension (must be detected and skipped cleanly)
    (root / "crates" / "mui-scene" / "binary_blob.rs").write_bytes(
        b"\x00\x01\x02MUI\x00mui\xff\xfe"
    )


class TestTokenReplacement(unittest.TestCase):
    def test_case_preserving_tokens(self) -> None:
        cases = [
            ("MUI", "MORF"),
            ("Mui", "Morf"),
            ("mui", "morf"),
            ("mui-scene", "morf-scene"),
            ("mui_scene::", "morf_scene::"),
            ("MuiApp", "MorfApp"),
            ("MyMuiWidget", "MyMorfWidget"),
            ("MUI001", "MORF001"),
            ("ENABLE_MUI_GPU", "ENABLE_MORF_GPU"),
            ("crates/mui-scene", "crates/morf-scene"),
            ("muiApp", "morfApp"),
        ]
        for src, expected in cases:
            with self.subTest(src=src):
                actual, count = rmm.replace_tokens_in_text(src)
                self.assertEqual(actual, expected)
                self.assertGreaterEqual(count, 1)

    def test_non_matching_substrings_preserved(self) -> None:
        unchanged = [
            "muito",
            "muito obrigado",
            "John Muir",
            "samui",
            "SAMUI",
            "MUIR",
            "muid",
        ]
        for text in unchanged:
            with self.subTest(text=text):
                actual, count = rmm.replace_tokens_in_text(text)
                self.assertEqual(actual, text)
                self.assertEqual(count, 0)

    def test_urls_protected_by_default_and_repo_url_opt_in(self) -> None:
        line = (
            'repo = "https://github.com/Matari-Audio/MUI", '
            'pages = "https://matari-audio.github.io/MUI/", '
            'ssh = "git@github.com:Matari-Audio/MUI.git", '
            'ext = "https://github.com/Matari-Audio/dsp-research/blob/main/frameworks/mui/doc.md", '
            'other = "https://mui.com/material-ui/", '
            'crate = "mui-scene"'
        )
        # Default: URLs untouched, non-URL token replaced
        default_out, _ = rmm.replace_tokens_in_text(line, rewrite_repo_url=False)
        self.assertIn("https://github.com/Matari-Audio/MUI", default_out)
        self.assertIn("https://matari-audio.github.io/MUI/", default_out)
        self.assertIn("git@github.com:Matari-Audio/MUI.git", default_out)
        self.assertIn("frameworks/mui/doc.md", default_out)
        self.assertIn("https://mui.com/material-ui/", default_out)
        self.assertIn('crate = "morf-scene"', default_out)

        # With --repo-url: only Matari-Audio/MUI repo & pages URLs rewritten; unrelated URLs preserved
        repo_out, _ = rmm.replace_tokens_in_text(line, rewrite_repo_url=True)
        self.assertIn("https://github.com/Matari-Audio/MORF", repo_out)
        self.assertIn("https://matari-audio.github.io/MORF/", repo_out)
        self.assertIn("git@github.com:Matari-Audio/MORF.git", repo_out)
        self.assertIn("frameworks/mui/doc.md", repo_out)
        self.assertIn("https://mui.com/material-ui/", repo_out)
        self.assertIn('crate = "morf-scene"', repo_out)


class TestMigrationWorkflow(unittest.TestCase):
    def test_dry_run_is_default_and_leaves_disk_untouched(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _create_fixture_tree(root)

            cargo_before = (root / "Cargo.toml").read_text(encoding="utf-8")
            lib_before = (root / "crates" / "mui-scene" / "src" / "lib.rs").read_text(
                encoding="utf-8"
            )

            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                rc = rmm.main(["--root", str(root)])

            self.assertEqual(rc, 0)
            output = buf.getvalue()
            self.assertIn("DRY-RUN", output)
            self.assertIn("crates/mui-scene -> crates/morf-scene", output)
            self.assertIn("Summary:", output)

            # Nothing on disk should have changed
            self.assertTrue((root / "crates" / "mui-scene").is_dir())
            self.assertFalse((root / "crates" / "morf-scene").exists())
            self.assertEqual((root / "Cargo.toml").read_text(encoding="utf-8"), cargo_before)
            self.assertEqual(
                (root / "crates" / "mui-scene" / "src" / "lib.rs").read_text(encoding="utf-8"),
                lib_before,
            )

    def test_apply_in_git_repo_uses_git_mv_and_rewrites_codebase(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _create_fixture_tree(root)
            _init_git_repo(root)

            report = rmm.run_migration(root, apply=True, rewrite_repo_url=False)

            self.assertTrue(report.applied)
            self.assertGreater(report.used_git_mv, 0)
            self.assertEqual(report.used_os_rename, 0)

            # Directory & nested file renames (bottom-up worked cleanly)
            self.assertFalse((root / "crates" / "mui-scene").exists())
            self.assertTrue((root / "crates" / "morf-scene").is_dir())
            self.assertTrue((root / "crates" / "morf-scene" / "src" / "morf_node.rs").is_file())
            self.assertTrue((root / ".github" / "workflows" / "morf-ci.yml").is_file())

            # Cargo.toml & Rust import / identifier rewrites
            cargo_txt = (root / "Cargo.toml").read_text(encoding="utf-8")
            self.assertIn('"crates/morf-scene"', cargo_txt)
            self.assertIn('morf-scene = { path = "crates/morf-scene" }', cargo_txt)

            lib_txt = (root / "crates" / "morf-scene" / "src" / "lib.rs").read_text(
                encoding="utf-8"
            )
            self.assertIn("use morf_scene::node::MorfNode;", lib_txt)
            self.assertIn("pub struct MorfApp;", lib_txt)
            self.assertIn('pub const DIAG_CODE: &str = "MORF001";', lib_txt)
            # Non-matching words & URLs preserved
            self.assertIn('pub const PORTUGUESE_WORD: &str = "muito obrigado";', lib_txt)
            self.assertIn('pub const PERSON_NAME: &str = "John Muir";', lib_txt)
            self.assertIn('pub const ISLAND_NAME: &str = "samui";', lib_txt)
            self.assertIn('pub const REPO_URL: &str = "https://github.com/Matari-Audio/MUI";', lib_txt)
            self.assertIn('pub const EXT_URL: &str = "https://example.com/frameworks/mui/guide";', lib_txt)

            # WGSL & YAML rewritten
            wgsl_txt = (root / "crates" / "morf-scene" / "shader.wgsl").read_text(encoding="utf-8")
            self.assertIn("struct MorfUniforms { morf_scale: f32, }", wgsl_txt)

            # vendor/ and target/ completely preserved
            self.assertTrue((root / "vendor" / "vello_cpu" / "MUI-PATCHES.md").is_file())
            vendor_txt = (root / "vendor" / "vello_cpu" / "MUI-PATCHES.md").read_text(encoding="utf-8")
            self.assertIn("MUI patches", vendor_txt)
            self.assertIn("mui_scene", vendor_txt)
            self.assertTrue((root / "target" / "debug" / "mui-cache.rs").is_file())

            # Binary file skipped without corruption
            self.assertEqual(len(report.skipped_binary), 1)
            self.assertEqual(
                (root / "crates" / "morf-scene" / "binary_blob.rs").read_bytes(),
                b"\x00\x01\x02MUI\x00mui\xff\xfe",
            )

    def test_apply_without_git_falls_back_to_os_rename_and_repo_url_flag(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _create_fixture_tree(root)

            report = rmm.run_migration(root, apply=True, rewrite_repo_url=True)
            self.assertEqual(report.used_git_mv, 0)
            self.assertGreater(report.used_os_rename, 0)

            lib_txt = (root / "crates" / "morf-scene" / "src" / "lib.rs").read_text(
                encoding="utf-8"
            )
            self.assertIn('pub const REPO_URL: &str = "https://github.com/Matari-Audio/MORF";', lib_txt)
            self.assertIn('pub const EXT_URL: &str = "https://example.com/frameworks/mui/guide";', lib_txt)

            readme_txt = (root / "README.md").read_text(encoding="utf-8")
            self.assertIn("https://matari-audio.github.io/MORF/", readme_txt)
            self.assertIn("frameworks/mui/notes.md", readme_txt)
            self.assertIn("`MorfApp`", readme_txt)
            self.assertIn("`MORF001`", readme_txt)
            self.assertIn("(not muito)", readme_txt)

    def test_self_script_is_never_renamed_or_edited(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            tools = root / "tools"
            tools.mkdir()
            self_file = tools / "rename_mui_to_morf.py"
            self_file.write_text("# MUI -> MORF\n", encoding="utf-8")
            test_file = tools / "test_rename_mui_to_morf.py"
            test_file.write_text("# test MUI -> MORF\n", encoding="utf-8")

            report = rmm.run_migration(root, apply=True)
            self.assertEqual(report.total_renames, 0)
            self.assertEqual(len(report.file_edits), 0)
            self.assertTrue(self_file.is_file())
            self.assertTrue(test_file.is_file())

    def test_repo_commands_cli_flag(self) -> None:
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = rmm.main(["--repo-commands"])

        self.assertEqual(rc, 0)
        out = buf.getvalue()
        self.assertIn("gh repo rename MORF --repo Matari-Audio/MUI", out)
        self.assertIn("git remote set-url origin https://github.com/Matari-Audio/MORF.git", out)
        for downstream in ("moose", "KONTRA", "KURV", "BUFFR"):
            self.assertIn(downstream, out)


if __name__ == "__main__":
    unittest.main()

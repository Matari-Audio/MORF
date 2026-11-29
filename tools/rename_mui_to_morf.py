#!/usr/bin/env python3
"""Safely rename the MUI codebase to MORF.

Zero-dependency Python 3 tool supporting:
  --dry-run        (default) Preview planned renames, edits, and counts without modifying disk.
  --apply          Execute bottom-up renames (`git mv` in git repos, `os.rename` fallback)
                   and token-aware case-preserving content replacements.
  --repo-url       Also rewrite Matari-Audio/MUI repository URLs to Matari-Audio/MORF
                   (external/unrelated URLs are always preserved).
  --repo-commands  Print copy-paste GitHub, git remote, and downstream repo migration commands.
"""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys
from dataclasses import dataclass, field
from pathlib import Path
from typing import Iterable, List, Optional, Sequence, Tuple

SKIP_DIRS = frozenset({".git", "target", "vendor", "__pycache__", "node_modules"})

TARGET_EXTENSIONS = frozenset(
    {".rs", ".toml", ".md", ".wgsl", ".py", ".sh", ".yml", ".yaml"}
)

SELF_FILENAMES = frozenset({"rename_mui_to_morf.py", "test_rename_mui_to_morf.py"})

BINARY_SNIFF_BYTES = 8192

# URL span matcher: stops before whitespace or common enclosing punctuation.
URL_RE = re.compile(
    r"""(?:git\+)?(?:https?|ssh|ftp)://[^\s"'<>)\]}`,]+|git@[^\s"'<>)\]}`,]+"""
)

# Repository-specific URL patterns (only rewritten when --repo-url is passed).
REPO_URL_PATTERNS: Tuple[Tuple[re.Pattern[str], str], ...] = (
    (
        re.compile(r"(github\.com[/:]Matari-Audio/)MUI(?=$|[./#?])"),
        r"\1MORF",
    ),
    (
        re.compile(r"(matari-audio\.github\.io/)MUI(?=$|[/?#])"),
        r"\1MORF",
    ),
)

# Token-aware, case-preserving replacements:
# - MUI -> MORF : standalone or separated by non-letters (e.g. MUI, MUI001, MUI_GIT, ENABLE_MUI_GPU)
# - Mui -> Morf : PascalCase/camelCase token (e.g. MuiApp, MyMuiWidget, Mui2D, Mui) but not Muir/Muit
# - mui -> morf : snake/kebab/camel/standalone token (e.g. mui, mui-scene, mui_scene, muiApp) but not muito/samui
TOKEN_RE = re.compile(
    r"(?<![A-Za-z])MUI(?![A-Za-z])"
    r"|(?<![A-Z])Mui(?![a-z])"
    r"|(?<![A-Za-z])mui(?![a-z])"
)

TOKEN_MAP = {
    "MUI": "MORF",
    "Mui": "Morf",
    "mui": "morf",
}


@dataclass(frozen=True)
class RenameOp:
    src: Path
    dst: Path
    is_dir: bool


@dataclass(frozen=True)
class FileEdit:
    path: Path
    replacements: int
    sample_changes: Tuple[Tuple[int, str, str], ...] = ()


@dataclass
class RunReport:
    root: Path
    applied: bool
    used_git_mv: int = 0
    used_os_rename: int = 0
    dir_renames: List[RenameOp] = field(default_factory=list)
    file_renames: List[RenameOp] = field(default_factory=list)
    file_edits: List[FileEdit] = field(default_factory=list)
    skipped_binary: List[Path] = field(default_factory=list)

    @property
    def total_renames(self) -> int:
        return len(self.dir_renames) + len(self.file_renames)

    @property
    def total_replacements(self) -> int:
        return sum(e.replacements for e in self.file_edits)


def is_binary_file(path: Path) -> bool:
    """Return True if a file appears to be binary (contains NUL bytes or invalid UTF-8)."""
    try:
        with path.open("rb") as fh:
            chunk = fh.read(BINARY_SNIFF_BYTES)
    except OSError:
        return True
    if b"\x00" in chunk:
        return True
    try:
        path.read_text(encoding="utf-8")
    except (UnicodeDecodeError, OSError):
        return True
    return False


def _replace_in_url(url: str, rewrite_repo_url: bool) -> Tuple[str, int]:
    """Rewrite only Matari-Audio/MUI repository URLs if enabled; preserve all other URLs."""
    if not rewrite_repo_url:
        return url, 0
    updated = url
    total = 0
    for pattern, repl in REPO_URL_PATTERNS:
        updated, count = pattern.subn(repl, updated)
        total += count
    return updated, total


def replace_tokens_in_text(text: str, *, rewrite_repo_url: bool = False) -> Tuple[str, int]:
    """Apply token-aware case-preserving MUI->MORF replacements while protecting URLs."""
    out_parts: List[str] = []
    last_end = 0
    total_count = 0

    for match in URL_RE.finditer(text):
        start, end = match.span()
        if start > last_end:
            segment = text[last_end:start]
            replaced, count = TOKEN_RE.subn(lambda m: TOKEN_MAP[m.group(0)], segment)
            out_parts.append(replaced)
            total_count += count
        url_text = match.group(0)
        new_url, url_count = _replace_in_url(url_text, rewrite_repo_url)
        out_parts.append(new_url)
        total_count += url_count
        last_end = end

    if last_end < len(text):
        tail = text[last_end:]
        replaced, count = TOKEN_RE.subn(lambda m: TOKEN_MAP[m.group(0)], tail)
        out_parts.append(replaced)
        total_count += count

    return "".join(out_parts), total_count


def replace_tokens_in_name(name: str) -> str:
    """Apply token-aware case-preserving MUI->MORF replacement to a single path component."""
    return TOKEN_RE.sub(lambda m: TOKEN_MAP[m.group(0)], name)


def is_git_repo(root: Path) -> bool:
    """Return True if root is inside a git working tree."""
    try:
        proc = subprocess.run(
            ["git", "-C", str(root), "rev-parse", "--is-inside-work-tree"],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            check=False,
        )
        return proc.returncode == 0 and proc.stdout.strip() == "true"
    except FileNotFoundError:
        return False


def _git_mv(root: Path, src: Path, dst: Path) -> bool:
    """Attempt `git mv` for src -> dst. Returns True on success, False otherwise."""
    try:
        rel_src = str(src.relative_to(root))
        rel_dst = str(dst.relative_to(root))
        proc = subprocess.run(
            ["git", "-C", str(root), "mv", "--", rel_src, rel_dst],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            check=False,
        )
        return proc.returncode == 0
    except (FileNotFoundError, ValueError):
        return False


def _is_self_script(path: Path) -> bool:
    return path.name in SELF_FILENAMES


def collect_rename_ops(root: Path) -> List[RenameOp]:
    """Collect file and directory renames in safe bottom-up order (deepest first)."""
    ops: List[RenameOp] = []
    root = root.resolve()

    for dirpath_str, dirnames, filenames in os.walk(root, topdown=True):
        # Prune skipped directories in place so os.walk never descends into them.
        dirnames[:] = sorted(d for d in dirnames if d not in SKIP_DIRS)
        dirpath = Path(dirpath_str)

        for fname in sorted(filenames):
            fpath = dirpath / fname
            if _is_self_script(fpath):
                continue
            new_name = replace_tokens_in_name(fname)
            if new_name != fname:
                ops.append(RenameOp(src=fpath, dst=dirpath / new_name, is_dir=False))

        for dname in dirnames:
            dpath = dirpath / dname
            new_name = replace_tokens_in_name(dname)
            if new_name != dname:
                ops.append(RenameOp(src=dpath, dst=dirpath / new_name, is_dir=True))

    # Sort strictly bottom-up: deepest paths first, files before directories at equal depth.
    ops.sort(key=lambda op: (-len(op.src.parts), op.is_dir, str(op.src)))
    return ops


def iter_target_files(root: Path) -> Iterable[Path]:
    """Yield all non-skipped files with target text extensions under root."""
    root = root.resolve()
    for dirpath_str, dirnames, filenames in os.walk(root, topdown=True):
        dirnames[:] = sorted(d for d in dirnames if d not in SKIP_DIRS)
        dirpath = Path(dirpath_str)
        for fname in sorted(filenames):
            fpath = dirpath / fname
            if _is_self_script(fpath):
                continue
            if fpath.suffix.lower() in TARGET_EXTENSIONS:
                yield fpath


def _collect_sample_changes(
    original: str, updated: str, limit: int = 5
) -> Tuple[Tuple[int, str, str], ...]:
    samples: List[Tuple[int, str, str]] = []
    for lineno, (old_line, new_line) in enumerate(
        zip(original.splitlines(), updated.splitlines()), start=1
    ):
        if old_line != new_line:
            samples.append((lineno, old_line, new_line))
            if len(samples) >= limit:
                break
    return tuple(samples)


def run_migration(
    root: Path,
    *,
    apply: bool = False,
    rewrite_repo_url: bool = False,
    collect_samples: bool = False,
) -> RunReport:
    """Plan (dry-run) or execute (apply) the MUI -> MORF codebase migration."""
    root = root.resolve()
    report = RunReport(root=root, applied=apply)

    rename_ops = collect_rename_ops(root)
    in_git = is_git_repo(root) if apply else False

    for op in rename_ops:
        if op.is_dir:
            report.dir_renames.append(op)
        else:
            report.file_renames.append(op)

        if apply:
            if op.dst.exists():
                raise FileExistsError(
                    f"Refusing to overwrite existing destination path: {op.dst}"
                )
            if in_git and _git_mv(root, op.src, op.dst):
                report.used_git_mv += 1
            else:
                os.rename(op.src, op.dst)
                report.used_os_rename += 1

    for fpath in iter_target_files(root):
        if is_binary_file(fpath):
            report.skipped_binary.append(fpath)
            continue
        original = fpath.read_text(encoding="utf-8")
        updated, count = replace_tokens_in_text(
            original, rewrite_repo_url=rewrite_repo_url
        )
        if count > 0 and updated != original:
            samples = (
                _collect_sample_changes(original, updated) if collect_samples else ()
            )
            report.file_edits.append(
                FileEdit(path=fpath, replacements=count, sample_changes=samples)
            )
            if apply:
                fpath.write_text(updated, encoding="utf-8")

    return report


def format_report(report: RunReport, *, verbose: bool = False) -> str:
    """Format a human-readable summary of planned or applied operations."""
    mode = "APPLY" if report.applied else "DRY-RUN (no files modified)"
    lines: List[str] = [
        f"=== MUI -> MORF Rename ({mode}) ===",
        f"Root: {report.root}",
        "",
    ]

    if report.dir_renames:
        lines.append(f"Directory renames ({len(report.dir_renames)}):")
        for op in report.dir_renames:
            lines.append(
                f"  [dir]  {op.src.relative_to(report.root)} -> {op.dst.relative_to(report.root)}"
            )
        lines.append("")

    if report.file_renames:
        lines.append(f"File renames ({len(report.file_renames)}):")
        for op in report.file_renames:
            lines.append(
                f"  [file] {op.src.relative_to(report.root)} -> {op.dst.relative_to(report.root)}"
            )
        lines.append("")

    if report.file_edits:
        lines.append(
            f"File content edits ({len(report.file_edits)} files, "
            f"{report.total_replacements} replacements):"
        )
        for edit in report.file_edits:
            rel = edit.path.relative_to(report.root)
            lines.append(f"  [edit] {rel} ({edit.replacements} replacements)")
            if verbose and edit.sample_changes:
                for lineno, old_line, new_line in edit.sample_changes:
                    lines.append(f"    L{lineno} - {old_line}")
                    lines.append(f"    L{lineno} + {new_line}")
        lines.append("")

    lines.append("Summary:")
    lines.append(f"  Directory renames : {len(report.dir_renames)}")
    lines.append(f"  File renames      : {len(report.file_renames)}")
    lines.append(f"  Files edited      : {len(report.file_edits)}")
    lines.append(f"  Token replacements: {report.total_replacements}")
    lines.append(f"  Binary skipped    : {len(report.skipped_binary)}")
    if report.applied:
        lines.append(
            f"  Rename backend    : git mv={report.used_git_mv}, os.rename={report.used_os_rename}"
        )
    else:
        lines.append("  Next step         : re-run with --apply (and optionally --repo-url)")

    return "\n".join(lines)


def format_repo_commands() -> str:
    """Return exact copy-paste commands for GitHub, git remote, and downstream repos."""
    return """\
# ============================================================================
# 1. Rename the GitHub repository (Matari-Audio/MUI -> Matari-Audio/MORF)
# ============================================================================
gh repo rename MORF --repo Matari-Audio/MUI

# ============================================================================
# 2. Update local git remote URL in your MORF checkout
# ============================================================================
# HTTPS:
git remote set-url origin https://github.com/Matari-Audio/MORF.git
# Or SSH:
# git remote set-url origin git@github.com:Matari-Audio/MORF.git
git remote -v

# ============================================================================
# 3. Execute the codebase rename inside MORF and verify build
# ============================================================================
python3 tools/rename_mui_to_morf.py --dry-run
python3 tools/rename_mui_to_morf.py --apply --repo-url
cargo check --workspace

# ============================================================================
# 4. Migrate downstream Matari Audio repositories (moose, KONTRA, KURV, BUFFR)
# ============================================================================
# Assumes sibling checkouts alongside MORF (adjust paths if needed):
for repo in moose KONTRA KURV BUFFR; do
  echo "=== Migrating $repo ==="
  (
    cd "../$repo" || exit 1
    git checkout -b migrate/mui-to-morf
    python3 ../MORF/tools/rename_mui_to_morf.py --root . --dry-run --repo-url
    python3 ../MORF/tools/rename_mui_to_morf.py --root . --apply --repo-url
    cargo update
    cargo check --workspace
  )
done

# Per-repo individual commands (if migrating one repository at a time):
# -- moose --
cd ../moose && git checkout -b migrate/mui-to-morf && \\
  python3 ../MORF/tools/rename_mui_to_morf.py --root . --apply --repo-url && \\
  cargo update && cargo check --workspace

# -- KONTRA --
cd ../KONTRA && git checkout -b migrate/mui-to-morf && \\
  python3 ../MORF/tools/rename_mui_to_morf.py --root . --apply --repo-url && \\
  cargo update && cargo check --workspace

# -- KURV --
cd ../KURV && git checkout -b migrate/mui-to-morf && \\
  python3 ../MORF/tools/rename_mui_to_morf.py --root . --apply --repo-url && \\
  cargo update && cargo check --workspace

# -- BUFFR --
cd ../BUFFR && git checkout -b migrate/mui-to-morf && \\
  python3 ../MORF/tools/rename_mui_to_morf.py --root . --apply --repo-url && \\
  cargo update && cargo check --workspace
"""


def default_repo_root() -> Path:
    """Resolve repository root from script path (tools/rename_mui_to_morf.py -> repo root)."""
    script_dir = Path(__file__).resolve().parent
    if script_dir.name == "tools":
        return script_dir.parent
    return Path.cwd().resolve()


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="rename_mui_to_morf.py",
        description="Safely rename the MUI codebase to MORF (defaults to --dry-run).",
    )
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument(
        "--dry-run",
        action="store_true",
        default=False,
        help="Preview planned directory/file renames and content edits without modifying disk (default).",
    )
    mode.add_argument(
        "--apply",
        action="store_true",
        default=False,
        help="Execute bottom-up renames (git mv / os.rename) and token-aware replacements on disk.",
    )
    parser.add_argument(
        "--repo-url",
        action="store_true",
        default=False,
        help="Also rewrite Matari-Audio/MUI repository URLs to Matari-Audio/MORF (unrelated URLs remain untouched).",
    )
    parser.add_argument(
        "--repo-commands",
        action="store_true",
        default=False,
        help="Print exact copy-paste GitHub, git remote, and downstream (moose/KONTRA/KURV/BUFFR) migration commands.",
    )
    parser.add_argument(
        "--root",
        type=Path,
        default=None,
        help="Target repository root directory (defaults to parent of tools/ or CWD).",
    )
    parser.add_argument(
        "-v",
        "--verbose",
        action="store_true",
        default=False,
        help="Print sample before/after lines for each edited file.",
    )
    return parser


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)

    if args.repo_commands:
        print(format_repo_commands(), end="")
        return 0

    root = (args.root if args.root is not None else default_repo_root()).resolve()
    if not root.is_dir():
        print(f"Error: root directory does not exist: {root}", file=sys.stderr)
        return 2

    apply = bool(args.apply)
    report = run_migration(
        root,
        apply=apply,
        rewrite_repo_url=bool(args.repo_url),
        collect_samples=bool(args.verbose),
    )
    print(format_report(report, verbose=bool(args.verbose)))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

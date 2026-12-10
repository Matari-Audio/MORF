#!/usr/bin/env python3
"""MORF Next architectural & hygiene CI gate (pure Python 3 stdlib)."""

from __future__ import annotations

import argparse
from dataclasses import dataclass
from pathlib import Path
import re
import sys
import tomllib

BANNED_DEPS = frozenset({"wgpu", "winit"})
NO_UNSAFE_CRATES = frozenset({
    "morf-core", "morf-theme", "morf-geometry", "morf-weld", "morf-layout",
    "morf-text", "morf-font", "morf-interact", "morf-widgets",
    "moose-morf", "morf", "mui", "morf-access", "morf-native-dialog", "morf-headless", "morf-verify",
})
MAX_CRATE_LOC = 3_000
# User decision 2026-12-03: `morf` keeps the CPU rasterizer & DSL runtime (4,035 floor after #701); raised to 4,250.
# `morf-os` hosts all 4 OS backends (Wayland, X11, Win32, AppKit), cross-platform DnD, and native 4-OS desktop edge docking (~4,103 LOC).
# `moose-morf` hosts the full DAW editor bridge, plugin window lifecycle, and docked editor entry points (~3,058 LOC).
CRATE_LOC_OVERRIDES = {"morf": 4_250, "morf-os": 4_200, "moose-morf": 3_150}
# User decision 2026-12-03: 31,000 accommodates 3-OS native HAL (Vulkan + Metal #691 + D3D12 #699) and OS/dialogs (#690).
MAX_WORKSPACE_LOC = 31_000
# The kit tier (frameworks/morf-kits): components composed from core. Core never depends on it.
KIT_PREFIX = "morf-kit"
REQUIRED_EDITION = "2024"
REQUIRED_MSRV = "1.100"

UNSAFE_RE = re.compile(r"\bunsafe\b")
CFG_TEST_RE = re.compile(r"#\s*\[\s*cfg\s*\(\s*(?:test|all\s*\([^)]*\btest\b[^)]*\))\s*\)\s*\]")


@dataclass(frozen=True)
class CheckResult:
    gate: str
    target: str
    passed: bool
    detail: str


def strip_rust_non_code(src: str) -> list[str]:
    """Strip comments and string interiors while preserving line numbers."""
    out: list[str] = []
    i, n, block_depth = 0, len(src), 0
    while i < n:
        ch, nxt = src[i], (src[i + 1] if i + 1 < n else "")
        if block_depth > 0:
            if ch == "/" and nxt == "*":
                block_depth += 1
                i += 2
            elif ch == "*" and nxt == "/":
                block_depth -= 1
                i += 2
            else:
                if ch == "\n":
                    out.append("\n")
                i += 1
        elif ch == "/" and nxt == "/":
            while i < n and src[i] != "\n":
                i += 1
        elif ch == "/" and nxt == "*":
            block_depth = 1
            i += 2
        elif ch == '"' or (ch == "r" and (i == 0 or not (src[i - 1].isalnum() or src[i - 1] == "_"))):
            if ch == "r":
                j = i + 1
                while j < n and src[j] == "#":
                    j += 1
                if j < n and src[j] == '"':
                    end_seq = '"' + "#" * (j - i - 1)
                    k = src.find(end_seq, j + 1)
                    end = n if k == -1 else k + len(end_seq)
                    out.append('""' + "\n" * src[i:end].count("\n"))
                    i = end
                    continue
                out.append(ch)
                i += 1
            else:
                out.append('""')
                i += 1
                while i < n:
                    if src[i] == "\\" and i + 1 < n:
                        i += 2
                    elif src[i] == '"':
                        i += 1
                        break
                    else:
                        if src[i] == "\n":
                            out.append("\n")
                        i += 1
        else:
            out.append(ch)
            i += 1
    return "".join(out).splitlines()


def scan_crate_sources(crate_dir: Path, check_unsafe: bool) -> tuple[int, list[str]]:
    """Count non-empty code LOC under src/ and flag unsafe outside #[cfg(test)]."""
    src_dir = crate_dir / "src"
    if not src_dir.is_dir():
        return 0, []
    loc = 0
    unsafe_hits: list[str] = []
    for rs_file in sorted(src_dir.rglob("*.rs")):
        lines = strip_rust_non_code(rs_file.read_text(encoding="utf-8"))
        brace_depth, pending_cfg_test = 0, False
        test_brace_depth: int | None = None
        for lineno, line in enumerate(lines, start=1):
            if line.strip():
                loc += 1
            if CFG_TEST_RE.search(line):
                pending_cfg_test = True
            in_test = (test_brace_depth is not None) or pending_cfg_test
            if pending_cfg_test:
                if "{" in line:
                    test_brace_depth, pending_cfg_test = brace_depth, False
                elif ";" in line:
                    pending_cfg_test = False
            brace_depth += line.count("{") - line.count("}")
            if test_brace_depth is not None and brace_depth <= test_brace_depth:
                test_brace_depth = None
            if check_unsafe and not in_test and UNSAFE_RE.search(line):
                rel = rs_file.relative_to(crate_dir)
                unsafe_hits.append(f"{rel}:{lineno}")
    return loc, unsafe_hits


def collect_deps(manifest: dict) -> set[str]:
    """Collect all direct, dev, build, and target-specific dependency names."""
    tables = [manifest.get(k, {}) for k in ("dependencies", "dev-dependencies", "build-dependencies")]
    for target_cfg in manifest.get("target", {}).values():
        if isinstance(target_cfg, dict):
            tables.extend(target_cfg.get(k, {}) for k in ("dependencies", "dev-dependencies", "build-dependencies"))
    deps: set[str] = set()
    for table in tables:
        if not isinstance(table, dict):
            continue
        for name, spec in table.items():
            deps.add(name)
            if isinstance(spec, dict) and isinstance(spec.get("package"), str):
                deps.add(spec["package"])
    return deps


def resolve_pkg_field(pkg: dict, ws_pkg: dict, key: str) -> str | None:
    val = pkg.get(key)
    if isinstance(val, dict) and val.get("workspace") is True:
        ws_val = ws_pkg.get(key)
        return ws_val if isinstance(ws_val, str) else None
    return val if isinstance(val, str) else None


def audit_workspace(root: Path) -> list[CheckResult]:
    results: list[CheckResult] = []
    root_toml = root / "Cargo.toml"
    if not root_toml.is_file():
        return [CheckResult("WORKSPACE", str(root), False, "Missing root Cargo.toml")]

    root_manifest = tomllib.loads(root_toml.read_text(encoding="utf-8"))
    ws = root_manifest.get("workspace", {})
    ws_pkg = ws.get("package", {}) if isinstance(ws, dict) else {}
    ws_deps = collect_deps({"dependencies": ws.get("dependencies", {})}) if isinstance(ws, dict) else set()

    banned_ws = sorted(ws_deps & BANNED_DEPS)
    results.append(CheckResult(
        "DEPS", "workspace", not banned_ws,
        "clean (0 wgpu/winit)" if not banned_ws else f"banned: {', '.join(banned_ws)}",
    ))
    ws_ed, ws_msrv = ws_pkg.get("edition"), ws_pkg.get("rust-version")
    results.append(CheckResult(
        "TOOLCHAIN", "workspace", ws_ed == REQUIRED_EDITION and ws_msrv == REQUIRED_MSRV,
        f"edition={ws_ed!r}, rust-version={ws_msrv!r}",
    ))

    crates_dir = root / "crates"
    crate_dirs = sorted(p for p in crates_dir.iterdir() if p.is_dir() and (p / "Cargo.toml").is_file()) if crates_dir.is_dir() else []
    if not crate_dirs:
        results.append(CheckResult("WORKSPACE", str(crates_dir), False, "No crates found under crates/"))
        return results

    # A workspace sets its own budget: `[workspace.metadata.morf-doctor] max_total_loc = N`, and
    # `unsafe_free = "all"` checks every crate (the kits) rather than NO_UNSAFE_CRATES.
    doctor = ws.get("metadata", {}).get("morf-doctor", {}) if isinstance(ws, dict) else {}
    max_total = int(doctor.get("max_total_loc", MAX_WORKSPACE_LOC))
    all_safe = doctor.get("unsafe_free") == "all"
    total_loc = 0
    for crate_dir in crate_dirs:
        manifest = tomllib.loads((crate_dir / "Cargo.toml").read_text(encoding="utf-8"))
        pkg = manifest.get("package", {})
        name = pkg.get("name", crate_dir.name)

        banned = sorted(collect_deps(manifest) & BANNED_DEPS)
        results.append(CheckResult("DEPS", name, not banned, "ok" if not banned else f"banned: {', '.join(banned)}"))

        ed = resolve_pkg_field(pkg, ws_pkg, "edition")
        msrv = resolve_pkg_field(pkg, ws_pkg, "rust-version")
        tc_ok = ed == REQUIRED_EDITION and msrv == REQUIRED_MSRV
        results.append(CheckResult("TOOLCHAIN", name, tc_ok, f"edition={ed!r}, rust-version={msrv!r}"))

        kit = name.startswith(KIT_PREFIX)
        check_unsafe = all_safe or name in NO_UNSAFE_CRATES
        loc, unsafe_hits = scan_crate_sources(crate_dir, check_unsafe)
        total_loc += loc
        if not kit:
            on_kit = sorted(d for d in collect_deps(manifest) if d.startswith(KIT_PREFIX))
            results.append(CheckResult("TIER", name, not on_kit, "core: no kit deps" if not on_kit else f"core depends on kit: {', '.join(on_kit)}"))
        if check_unsafe:
            results.append(CheckResult(
                "UNSAFE", name, not unsafe_hits,
                "0 non-test unsafe" if not unsafe_hits else f"found at {', '.join(unsafe_hits[:5])}",
            ))
        cap = CRATE_LOC_OVERRIDES.get(name, MAX_CRATE_LOC)
        results.append(CheckResult("LOC", name, loc <= cap, f"{loc:,} / {cap:,} LOC"))

    results.append(CheckResult("LOC", "workspace-total", total_loc <= max_total, f"{total_loc:,} / {max_total:,} LOC"))
    return results


def print_report(results: list[CheckResult]) -> None:
    cols = ("GATE", "TARGET", "STATUS", "DETAIL")
    rows = [(r.gate, r.target, "PASS" if r.passed else "FAIL", r.detail) for r in results]
    widths = [max(len(cols[i]), *(len(row[i]) for row in rows)) for i in range(4)]
    fmt = f"  {{:<{widths[0]}}} | {{:<{widths[1]}}} | {{:<{widths[2]}}} | {{}}"
    sep = "-" * (sum(widths) + 11)
    print("\nMORF Doctor Architectural Audit\n" + sep)
    print(fmt.format(*cols))
    print(sep)
    for row in rows:
        print(fmt.format(*row))
    failed = sum(1 for r in results if not r.passed)
    print(f"{sep}\nSummary: {len(results) - failed}/{len(results)} checks passed, {failed} failed.\n")


def main() -> int:
    parser = argparse.ArgumentParser(description="MORF Next architectural & hygiene CI gate.")
    parser.add_argument("--root", type=Path, default=Path("."), help="Path to morf-next workspace root")
    args = parser.parse_args()
    results = audit_workspace(args.root)
    print_report(results)
    return 0 if all(r.passed for r in results) else 1


if __name__ == "__main__":
    sys.exit(main())

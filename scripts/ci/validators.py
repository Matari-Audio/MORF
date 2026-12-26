#!/usr/bin/env python3
"""Self-contained installer and fail-closed runner for official plugin validators.

Reads pinned commits and SHA-256 digests from `scripts/ci/validators.toml` inside
the public MORF repository.
"""

from __future__ import annotations

import argparse
import contextlib
import hashlib
import os
import platform
import select
import shutil
import stat
import subprocess
import sys
import tempfile
import tomllib
import urllib.request
import zipfile
from collections.abc import Iterator
from pathlib import Path
from typing import Any

MANIFEST_PATH = Path(__file__).resolve().with_name("validators.toml")


def normalize_os() -> str:
    raw = platform.system().strip().lower()
    if raw == "linux":
        return "Linux"
    if raw == "darwin":
        return "macOS"
    if raw in ("windows", "win32"):
        return "Windows"
    raise RuntimeError(f"Unsupported OS: {platform.system()!r}")


def load_manifest() -> dict[str, Any]:
    with MANIFEST_PATH.open("rb") as fh:
        data = tomllib.load(fh)
    if data.get("schema_version") != 1:
        raise ValueError(f"Unsupported schema_version in {MANIFEST_PATH}")
    return data


def exe_suffix(os_name: str) -> str:
    return ".exe" if os_name == "Windows" else ""


def run_cmd(cmd: list[str], cwd: Path | None = None, env: dict[str, str] | None = None) -> None:
    print("+", " ".join(cmd), flush=True)
    subprocess.run(cmd, cwd=cwd, env=env, check=True)


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 16), b""):
            h.update(chunk)
    return h.hexdigest()


def ensure_executable(path: Path) -> None:
    if normalize_os() != "Windows":
        mode = path.stat().st_mode
        path.chmod(mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


def install_clap_validator(cfg: dict[str, Any], dest_bin: Path, os_name: str) -> Path:
    target = dest_bin / f"clap-validator{exe_suffix(os_name)}"
    if target.is_file():
        return target
    root = dest_bin.parent
    run_cmd(
        [
            "cargo",
            "install",
            "--locked",
            "--git",
            cfg["repo"],
            "--rev",
            cfg["rev"],
            "--root",
            str(root),
            cfg["crate"],
        ]
    )
    if not target.is_file():
        raise FileNotFoundError(f"Expected clap-validator at {target}")
    ensure_executable(target)
    return target


def install_pluginval(cfg: dict[str, Any], dest_bin: Path, os_name: str) -> Path:
    target = (
        dest_bin / "pluginval.app/Contents/MacOS/pluginval"
        if os_name == "macOS"
        else dest_bin / f"pluginval{exe_suffix(os_name)}"
    )
    if target.is_file():
        return target

    zip_name = f"pluginval_{os_name}.zip"
    url = f"{cfg['release_base_url']}/{zip_name}"
    want_sha = cfg["sha256"][os_name]

    with tempfile.TemporaryDirectory(prefix="morf-pluginval-") as td:
        archive = Path(td) / zip_name
        print(f"Downloading {url}", flush=True)
        urllib.request.urlretrieve(url, archive)
        got_sha = sha256_file(archive)
        if got_sha != want_sha:
            raise RuntimeError(
                f"SHA-256 mismatch for {zip_name}: got {got_sha}, expected {want_sha}"
            )
        extract_dir = Path(td) / "extract"
        with zipfile.ZipFile(archive, "r") as zf:
            zf.extractall(extract_dir)

        if os_name == "macOS":
            app_src = next(extract_dir.rglob("pluginval.app"), None)
            if app_src is None:
                raise FileNotFoundError("pluginval.app not found in macOS archive")
            app_dst = dest_bin / "pluginval.app"
            if app_dst.exists():
                shutil.rmtree(app_dst)
            shutil.copytree(app_src, app_dst, symlinks=True)
            ensure_executable(target)
            # Clear quarantine attribute on macOS runners if present.
            subprocess.run(["xattr", "-dr", "com.apple.quarantine", str(app_dst)], check=False)
        else:
            bin_name = f"pluginval{exe_suffix(os_name)}"
            src = next(extract_dir.rglob(bin_name), None)
            if src is None:
                raise FileNotFoundError(f"{bin_name} not found in {zip_name}")
            shutil.copy2(src, target)
            ensure_executable(target)
    return target


def install_vst3validator(cfg: dict[str, Any], dest_bin: Path, os_name: str, jobs: int) -> Path:
    target = dest_bin / f"vst3validator{exe_suffix(os_name)}"
    if target.is_file():
        return target

    with tempfile.TemporaryDirectory(prefix="morf-vst3sdk-") as td:
        sdk = Path(td) / "vst3sdk"
        run_cmd(["git", "init", str(sdk)])
        run_cmd(["git", "remote", "add", "origin", cfg["repo"]], cwd=sdk)
        run_cmd(["git", "fetch", "--depth", "1", "origin", cfg["rev"]], cwd=sdk)
        run_cmd(["git", "checkout", "--detach", cfg["rev"]], cwd=sdk)
        run_cmd(
            [
                "git",
                "submodule",
                "update",
                "--init",
                "--depth",
                "1",
                "--",
                *cfg["submodules"],
            ],
            cwd=sdk,
        )

        build_dir = sdk / "build"
        cmake_args = [
            "cmake",
            "-S",
            str(sdk),
            "-B",
            str(build_dir),
            "-DCMAKE_BUILD_TYPE=Release",
            "-DSMTG_ENABLE_VSTGUI_SUPPORT=OFF",
            "-DSMTG_ENABLE_VST3_PLUGIN_EXAMPLES=OFF",
            "-DSMTG_ENABLE_VST3_HOSTING_EXAMPLES=OFF",
            "-DSMTG_RUN_VST_VALIDATOR=OFF",
        ]
        if shutil.which("ninja") and os_name != "Windows":
            cmake_args.extend(["-G", "Ninja"])
        run_cmd(cmake_args)
        run_cmd(
            [
                "cmake",
                "--build",
                str(build_dir),
                "--config",
                "Release",
                "--target",
                "validator",
                "--parallel",
                str(max(1, jobs)),
            ]
        )

        bin_name = f"validator{exe_suffix(os_name)}"
        candidates = sorted(p for p in build_dir.rglob(bin_name) if p.is_file())
        if not candidates:
            raise FileNotFoundError(f"Built VST3 validator binary `{bin_name}` not found under {build_dir}")
        shutil.copy2(candidates[0], target)
        ensure_executable(target)
    return target


def cmd_install(args: argparse.Namespace) -> int:
    os_name = normalize_os()
    manifest = load_manifest()["stable"]
    dest_bin = Path(args.dest).resolve() / "bin"
    dest_bin.mkdir(parents=True, exist_ok=True)

    clap = install_clap_validator(manifest["clap_validator"], dest_bin, os_name)
    pv = install_pluginval(manifest["pluginval"], dest_bin, os_name)
    vst3 = install_vst3validator(manifest["vst3sdk"], dest_bin, os_name, args.jobs)

    print(f"CLAP_VALIDATOR={clap}")
    print(f"VST3_VALIDATOR={vst3}")
    print(f"PLUGINVAL={pv}")

    if args.github_env:
        with Path(args.github_env).open("a", encoding="utf-8") as fh:
            fh.write(f"CLAP_VALIDATOR={clap}\n")
            fh.write(f"VST3_VALIDATOR={vst3}\n")
            fh.write(f"PLUGINVAL={pv}\n")
    if args.github_path:
        with Path(args.github_path).open("a", encoding="utf-8") as fh:
            fh.write(f"{dest_bin}\n")
    return 0


def resolve_tool(explicit: str | None, env_var: str, names: tuple[str, ...]) -> Path:
    for cand in (explicit, os.environ.get(env_var)):
        if cand:
            p = Path(cand)
            if p.is_file():
                return p
            found = shutil.which(cand)
            if found:
                return Path(found)
    for name in names:
        found = shutil.which(name)
        if found:
            return Path(found)
    raise FileNotFoundError(f"Required validator not found (checked {env_var} and {names})")


XVFB_DISPLAY_MIN = 99
XVFB_DISPLAY_MAX = 599
XVFB_DISPLAY_SPAN = XVFB_DISPLAY_MAX - XVFB_DISPLAY_MIN + 1


def _is_x11_display_slot_busy(display_num: int, tmp_dir: Path = Path("/tmp")) -> bool:
    """Return True if an X11 lock file or Unix domain socket exists for `display_num`."""
    lock_path = tmp_dir / f".X{display_num}-lock"
    sock_path = tmp_dir / ".X11-unix" / f"X{display_num}"
    return os.path.lexists(lock_path) or os.path.lexists(sock_path)


def _candidate_xvfb_displays(pid: int | None = None) -> list[int]:
    """Return candidate Xvfb display numbers in `99..=599` rotated by process ID."""
    start_offset = (os.getpid() if pid is None else pid) % XVFB_DISPLAY_SPAN
    return [
        XVFB_DISPLAY_MIN + ((start_offset + step) % XVFB_DISPLAY_SPAN)
        for step in range(XVFB_DISPLAY_SPAN)
    ]


def _terminate_xvfb(proc: subprocess.Popen[bytes]) -> None:
    """Stop an Xvfb process cleanly with SIGTERM + wait before SIGKILL fallback."""
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
    else:
        proc.wait()


def _read_temp_stderr(stderr_file: Any) -> str:
    """Read captured Xvfb stderr text from an open temporary file."""
    if stderr_file is None or stderr_file.closed:
        return ""
    stderr_file.flush()
    stderr_file.seek(0)
    return stderr_file.read().decode("utf-8", errors="replace").strip()


@contextlib.contextmanager
def shared_xvfb(enabled: bool) -> Iterator[None]:
    """Start one shared Xvfb pinned to `99..=599` via `-displayfd` (never probing `:0`)."""
    if not enabled:
        yield
        return

    proc: subprocess.Popen[bytes] | None = None
    stderr_file: Any = None
    old_display = os.environ.get("DISPLAY")
    last_err = ""
    try:
        for candidate in _candidate_xvfb_displays():
            if _is_x11_display_slot_busy(candidate):
                continue
            r_fd, w_fd = os.pipe()
            candidate_proc: subprocess.Popen[bytes] | None = None
            candidate_stderr: Any = None
            try:
                # Write Xvfb stderr to an unlinked temp file rather than a PIPE so repeated
                # client connect/disconnect cycles can never fill an unread pipe buffer and deadlock.
                candidate_stderr = tempfile.TemporaryFile(
                    mode="w+b", prefix="morf-xvfb-stderr-"
                )
                candidate_proc = subprocess.Popen(
                    [
                        "Xvfb",
                        f":{candidate}",
                        "-displayfd",
                        str(w_fd),
                        "-screen",
                        "0",
                        "1280x800x24",
                        "-noreset",
                        "-nolisten",
                        "tcp",
                    ],
                    stdin=subprocess.DEVNULL,
                    stdout=subprocess.DEVNULL,
                    stderr=candidate_stderr,
                    pass_fds=(w_fd,),
                )
                os.close(w_fd)
                w_fd = -1
                ready, _, _ = select.select([r_fd], [], [], 10.0)
                if not ready:
                    _terminate_xvfb(candidate_proc)
                    err_text = _read_temp_stderr(candidate_stderr)
                    raise RuntimeError(
                        f"Xvfb :{candidate} timed out waiting for -displayfd (stderr: {err_text})"
                    )
                with os.fdopen(r_fd, "r", encoding="utf-8") as rf:
                    r_fd = -1
                    display_num = rf.readline().strip()
                if not display_num:
                    # Bind race (e.g. another process claimed `:{candidate}` right before Xvfb bound it).
                    _terminate_xvfb(candidate_proc)
                    last_err = _read_temp_stderr(candidate_stderr)
                    continue
                if not display_num.isdigit():
                    _terminate_xvfb(candidate_proc)
                    raise RuntimeError(f"Xvfb reported invalid display number: {display_num!r}")
                reported = int(display_num)
                if reported < XVFB_DISPLAY_MIN:
                    _terminate_xvfb(candidate_proc)
                    raise RuntimeError(
                        f"Refusing Xvfb display :{reported} below minimum :{XVFB_DISPLAY_MIN}"
                    )
                proc = candidate_proc
                candidate_proc = None
                stderr_file = candidate_stderr
                candidate_stderr = None
                os.environ["DISPLAY"] = f":{reported}"
                print(f"Started shared Xvfb on DISPLAY=:{reported}", flush=True)
                break
            finally:
                if r_fd >= 0:
                    os.close(r_fd)
                if w_fd >= 0:
                    os.close(w_fd)
                if candidate_proc is not None:
                    _terminate_xvfb(candidate_proc)
                if candidate_stderr is not None and not candidate_stderr.closed:
                    candidate_stderr.close()
        if proc is None:
            raise RuntimeError(
                f"Failed to start Xvfb on any display in :{XVFB_DISPLAY_MIN}..:{XVFB_DISPLAY_MAX}: {last_err}"
            )
        yield
    finally:
        if old_display is None:
            os.environ.pop("DISPLAY", None)
        else:
            os.environ["DISPLAY"] = old_display
        if proc is not None:
            _terminate_xvfb(proc)
        if stderr_file is not None and not stderr_file.closed:
            stderr_file.close()


def verify_pluginval_report(
    report_dir: Path,
    *,
    require_gui: bool,
    label: str,
) -> tuple[bool, str]:
    """Audit pluginval's `--output-dir` report file(s) fail-closed.

    Closes the Windows GUI-subsystem blind spot where `pluginval.exe` exits 0
    with 0 bytes on stdout by reading the generated `.txt` report, printing a
    concise auditable summary, and verifying completed test + GUI evidence.
    """
    report_files = sorted(p for p in report_dir.rglob("*") if p.is_file())
    if not report_files:
        return (
            False,
            f"{label}: fail-closed — pluginval produced no report file in {report_dir}",
        )

    combined_lines: list[str] = []
    for rf in report_files:
        text = rf.read_text(encoding="utf-8", errors="replace")
        if text.strip():
            combined_lines.extend(text.splitlines())

    if not combined_lines:
        return (
            False,
            f"{label}: fail-closed — pluginval report file(s) in {report_dir} are empty",
        )

    completed = [line.strip() for line in combined_lines if "Completed tests in" in line]
    has_success = any(line.strip() == "SUCCESS" for line in combined_lines)
    editor_completed = [
        line
        for line in completed
        if "Editor" in line or "Open editor" in line
    ]
    error_lines = [
        line.strip()
        for line in combined_lines
        if "FAILED" in line or "!!! Test" in line
    ]

    names = ", ".join(rf.name for rf in report_files)
    print(
        f"[pluginval report] {label}: files=[{names}] "
        f"completed_suites={len(completed)} editor_suites={len(editor_completed)} "
        f"success={has_success}",
        flush=True,
    )
    for line in completed:
        print(f"  {line}", flush=True)
    for line in error_lines[:10]:
        print(f"  [error] {line}", flush=True)

    if not completed:
        return (
            False,
            f"{label}: fail-closed — pluginval report has 0 completed test suites",
        )
    if not has_success:
        return (
            False,
            f"{label}: fail-closed — pluginval report missing SUCCESS verdict",
        )
    if require_gui and not editor_completed:
        return (
            False,
            f"{label}: fail-closed — --gui enabled but report has no completed Editor test suites",
        )
    return (True, "")


def cmd_validate(args: argparse.Namespace) -> int:
    bundles_dir = Path(args.bundles_dir).resolve()
    if not bundles_dir.is_dir():
        raise FileNotFoundError(f"Bundles directory does not exist: {bundles_dir}")

    clap_bundles = sorted(bundles_dir.glob("*.clap"))
    vst3_bundles = sorted(bundles_dir.glob("*.vst3"))

    # Fail-closed count assertions: 0 bundles is always a hard failure.
    if not clap_bundles:
        raise RuntimeError(f"Fail-closed: expected >= 1 .clap bundle in {bundles_dir}, found 0")
    if not vst3_bundles:
        raise RuntimeError(f"Fail-closed: expected >= 1 .vst3 bundle in {bundles_dir}, found 0")

    clap_bin = resolve_tool(args.clap_validator, "CLAP_VALIDATOR", ("clap-validator",))
    vst3_bin = resolve_tool(args.vst3_validator, "VST3_VALIDATOR", ("vst3validator", "validator"))
    pv_bin = resolve_tool(args.pluginval, "PLUGINVAL", ("pluginval", "pluginval-1.0.4"))

    failures: list[str] = []

    def check(label: str, cmd: list[str], extra_env: dict[str, str] | None = None) -> bool:
        print(f"=== {label} ===", flush=True)
        print("+", " ".join(cmd), flush=True)
        env = os.environ.copy()
        if extra_env:
            env.update(extra_env)
        res = subprocess.run(cmd, env=env, check=False)
        if res.returncode != 0:
            failures.append(f"{label} (exit {res.returncode})")
            return False
        return True

    modes = [m.strip().lower() for m in args.gpu_modes.split(",") if m.strip()]
    if not modes:
        modes = ["default"]

    with shared_xvfb(args.xvfb):
        for b in clap_bundles:
            check(f"clap-validator {b.name}", [str(clap_bin), "validate", str(b)])

        for b in vst3_bundles:
            check(f"vst3validator {b.name}", [str(vst3_bin), str(b)])
            for mode in modes:
                extra_env: dict[str, str] = {}
                if mode == "software":
                    extra_env = {"MORF_ALLOW_SOFTWARE_GPU": "1"}
                elif mode == "cpu":
                    extra_env = {"MORF_FORCE_CPU": "1"}
                elif mode != "default":
                    raise ValueError(f"Unknown --gpu-modes entry: {mode!r}")

                with tempfile.TemporaryDirectory(prefix="morf-pluginval-report-") as report_tmp:
                    report_dir = Path(report_tmp)
                    pv_cmd = [
                        str(pv_bin),
                        "--strictness-level",
                        str(args.strictness),
                        "--validate-in-process",
                        "--timeout-ms",
                        str(args.timeout_ms),
                        "--output-dir",
                        str(report_dir),
                    ]
                    if not args.gui:
                        pv_cmd.append("--skip-gui-tests")
                    pv_cmd.extend(["--validate", str(b)])
                    label = f"pluginval ({'GUI' if args.gui else 'headless'}, mode={mode}) {b.name}"
                    cmd_ok = check(label, pv_cmd, extra_env=extra_env)
                    report_ok, report_err = verify_pluginval_report(
                        report_dir,
                        require_gui=args.gui,
                        label=label,
                    )
                    if cmd_ok and not report_ok:
                        failures.append(report_err)

        if args.auval:
            parts = args.auval.split()
            if len(parts) != 3:
                raise ValueError(f"--auval expects 'TYPE SUBT MANU', got {args.auval!r}")
            check(f"auval {' '.join(parts)}", ["auval", "-v", *parts])

    print(
        f"Validated {len(clap_bundles)} CLAP and {len(vst3_bundles)} VST3 bundle(s)"
        + (f" + auval ({args.auval})" if args.auval else ""),
        flush=True,
    )
    if failures:
        print("FAILURES:", file=sys.stderr)
        for f in failures:
            print(f"  - {f}", file=sys.stderr)
        return 1
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Pinned official plugin validators for MORF CI")
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_inst = sub.add_parser("install", help="Install pinned clap-validator, vst3validator, pluginval")
    p_inst.add_argument("--dest", required=True, help="Destination root directory")
    p_inst.add_argument("--jobs", type=int, default=4, help="Parallel build jobs for vst3validator")
    p_inst.add_argument("--github-env", help="Append tool paths to GITHUB_ENV")
    p_inst.add_argument("--github-path", help="Append bin dir to GITHUB_PATH")
    p_inst.set_defaults(func=cmd_install)

    p_val = sub.add_parser("validate", help="Validate packaged plugin bundles (fail-closed)")
    p_val.add_argument("--bundles-dir", required=True, help="Directory holding .clap/.vst3 bundles")
    p_val.add_argument("--strictness", type=int, default=5, help="pluginval strictness level")
    p_val.add_argument("--timeout-ms", type=int, default=120000, help="pluginval per-test timeout")
    p_val.add_argument("--gui", action="store_true", help="Run real pluginval GUI tests (no --skip-gui-tests)")
    p_val.add_argument("--xvfb", action="store_true", help="Start one shared Xvfb -displayfd around validation")
    p_val.add_argument(
        "--gpu-modes",
        default="default",
        help="Comma-separated pluginval GPU modes: default,software,cpu",
    )
    p_val.add_argument("--clap-validator", default=None)
    p_val.add_argument("--vst3-validator", default=None)
    p_val.add_argument("--pluginval", default=None)
    p_val.add_argument("--auval", default=None, help="Optional macOS auval triplet 'TYPE SUBT MANU'")
    p_val.set_defaults(func=cmd_validate)

    args = parser.parse_args(argv)
    try:
        return args.func(args)
    except Exception as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())

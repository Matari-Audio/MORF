#!/usr/bin/env python3
"""Self-contained cross-platform bundler for `morf-metaplugin`.

Produces standard CLAP, VST3, and (on macOS) AU v2 bundles without requiring
`cargo-moose`, so clean public `Matari-Audio/MORF` checkouts build and bundle
identically to the monorepo.

Bundle layouts:
  Linux:
    <out>/MORF Metaplugin.clap
    <out>/MORF Metaplugin.vst3/Contents/<arch>-linux/MORF Metaplugin.so
  Windows:
    <out>/MORF Metaplugin.clap
    <out>/MORF Metaplugin.vst3/Contents/<arch>-win/MORF Metaplugin.vst3
  macOS:
    <out>/MORF Metaplugin.clap/Contents/MacOS/MORF Metaplugin      (MH_BUNDLE + Info.plist + codesign)
    <out>/MORF Metaplugin.vst3/Contents/MacOS/MORF Metaplugin      (MH_BUNDLE + Info.plist + codesign)
    <out>/MORF Metaplugin.component/Contents/MacOS/MORF Metaplugin (MH_DYLIB + Info.plist + codesign)
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path
from xml.sax.saxutils import escape as xml_escape

PLUGIN_NAME = "MORF Metaplugin"
BUNDLE_ID = "morf-metaplugin"
VENDOR_NAME = "Matari Audio"
VENDOR_ID = "com.matariaudio"
AU_TYPE = "aumf"
AU_SUBTYPE = "MmpS"
AU_MANUFACTURER = "Mtri"
AU_TAG = "Effects"
CRATE_NAME = "morf-metaplugin"
LIB_STEM = "morf_metaplugin"

MACOS_CLAP_EXPORTS = ("_clap_entry",)
MACOS_VST3_EXPORTS = (
    "_GetPluginFactory",
    "_BundleEntry",
    "_bundleEntry",
    "_BundleExit",
    "_bundleExit",
    "_morf_metaplugin_contract_snapshot",
)
MACOS_FRAMEWORKS = (
    "AppKit",
    "Foundation",
    "CoreFoundation",
    "QuartzCore",
    "Metal",
    "AudioToolbox",
    "AVFAudio",
    "CoreAudio",
    "CoreMIDI",
    "CoreGraphics",
)


def normalize_os() -> str:
    sys_name = platform.system().lower()
    if sys_name == "linux":
        return "linux"
    if sys_name == "darwin":
        return "macos"
    if sys_name in ("windows", "win32"):
        return "windows"
    raise RuntimeError(f"Unsupported host OS: {platform.system()!r}")


def normalize_arch() -> str:
    m = platform.machine().lower()
    if m in ("x86_64", "amd64", "x64"):
        return "x86_64"
    if m in ("arm64", "aarch64"):
        return "aarch64"
    raise RuntimeError(f"Unsupported host arch: {platform.machine()!r}")


def cargo_target_dir(manifest_path: Path, explicit: str | None) -> Path:
    if explicit:
        return Path(explicit).resolve()
    env_dir = os.environ.get("CARGO_TARGET_DIR")
    if env_dir:
        return Path(env_dir).resolve()
    out = subprocess.check_output(
        [
            "cargo",
            "metadata",
            "--manifest-path",
            str(manifest_path),
            "--no-deps",
            "--format-version",
            "1",
        ],
        text=True,
    )
    return Path(json.loads(out)["target_directory"]).resolve()


def run_cmd(cmd: list[str], env: dict[str, str] | None = None) -> None:
    print("+", " ".join(cmd), flush=True)
    subprocess.run(cmd, env=env, check=True)


def build_format(
    manifest_path: Path,
    fmt: str,
    profile: str,
    target_dir: Path | None,
    locked: bool,
) -> None:
    cmd = [
        "cargo",
        "build",
        "--manifest-path",
        str(manifest_path),
        "-p",
        CRATE_NAME,
        "--no-default-features",
        "--features",
        fmt,
    ]
    if locked:
        cmd.append("--locked")
    if profile == "release":
        cmd.append("--release")
    elif profile != "debug":
        cmd.extend(["--profile", profile])

    env = os.environ.copy()
    if target_dir is not None:
        env["CARGO_TARGET_DIR"] = str(target_dir)
    if fmt == "au":
        env["MOOSE_AU_PLUGIN_ID"] = BUNDLE_ID
    run_cmd(cmd, env=env)


def cdylib_path(profile_dir: Path, host_os: str) -> Path:
    if host_os == "linux":
        return profile_dir / f"lib{LIB_STEM}.so"
    if host_os == "windows":
        return profile_dir / f"{LIB_STEM}.dll"
    if host_os == "macos":
        return profile_dir / f"lib{LIB_STEM}.dylib"
    raise RuntimeError(f"Unsupported OS: {host_os}")


def staticlib_path(profile_dir: Path) -> Path:
    return profile_dir / f"lib{LIB_STEM}.a"


def parse_ar_members(archive: Path) -> list[tuple[str, bytes]]:
    data = archive.read_bytes()
    if not data.startswith(b"!<arch>\n"):
        raise RuntimeError(f"Not a standard Unix ar archive: {archive}")
    pos = 8
    members: list[tuple[str, bytes]] = []
    gnu_longnames = b""
    while pos + 60 <= len(data):
        header = data[pos : pos + 60]
        pos += 60
        raw_name = header[0:16].decode("ascii", errors="replace").strip()
        size = int(header[48:58].decode("ascii").strip())
        body = data[pos : pos + size]
        pos += size
        if pos % 2 == 1:
            pos += 1

        name = raw_name
        if raw_name.startswith("#1/"):
            name_len = int(raw_name[3:])
            name = body[:name_len].rstrip(b"\x00").decode("utf-8", errors="replace")
            body = body[name_len:]
        elif raw_name == "//":
            gnu_longnames = body
            continue
        elif raw_name.startswith("/") and raw_name[1:].isdigit():
            off = int(raw_name[1:])
            end = gnu_longnames.find(b"/\n", off)
            if end == -1:
                end = gnu_longnames.find(b"\n", off)
            if end != -1:
                name = gnu_longnames[off:end].decode("utf-8", errors="replace")
        else:
            name = raw_name.rstrip("/")

        if not name or name.startswith("__.SYMDEF") or name == "/":
            continue
        members.append((name, body))
    return members


def dedupe_staticlib(archive: Path, tmp_dir: Path) -> Path:
    """Remove byte-identical duplicate object members before `clang -Wl,-all_load`."""
    seen: set[tuple[str, bytes]] = set()
    extracted: list[Path] = []
    for idx, (name, body) in enumerate(parse_ar_members(archive)):
        digest = hashlib.sha256(body).digest()
        key = (name, digest)
        if key in seen:
            continue
        seen.add(key)
        safe = "".join(c if (c.isalnum() or c in "._-") else "_" for c in Path(name).name)
        out_obj = tmp_dir / f"{idx:06d}_{safe or 'member.o'}"
        out_obj.write_bytes(body)
        extracted.append(out_obj)
    if not extracted:
        raise RuntimeError(f"No object members found in staticlib: {archive}")
    deduped = tmp_dir / "deduplicated.a"
    run_cmd(["ar", "-rcs", str(deduped), *[str(p) for p in extracted]])
    return deduped


def link_macos_mh_bundle(staticlib: Path, exports: tuple[str, ...], out_bin: Path, arch: str) -> None:
    clang_arch = "arm64" if arch == "aarch64" else "x86_64"
    deployment_target = os.environ.get("MACOSX_DEPLOYMENT_TARGET", "13.0")
    out_bin.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="morf-bundle-link-") as td:
        deduped = dedupe_staticlib(staticlib, Path(td))
        cmd = [
            "clang",
            "-bundle",
            "-arch",
            clang_arch,
            f"-mmacosx-version-min={deployment_target}",
            "-Wl,-undefined,dynamic_lookup",
            "-Wl,-all_load",
        ]
        for fw in MACOS_FRAMEWORKS:
            cmd.extend(["-framework", fw])
        cmd.append("-lc++")
        for sym in exports:
            cmd.append(f"-Wl,-exported_symbol,{sym}")
        cmd.extend(["-Wl,-dead_strip", str(deduped), "-o", str(out_bin)])
        run_cmd(cmd)


def macos_bundle_plist(bundle_id_suffix: str, extra_xml: str = "") -> str:
    return f"""<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key>
    <string>{xml_escape(PLUGIN_NAME)}</string>
    <key>CFBundleIdentifier</key>
    <string>{xml_escape(VENDOR_ID)}.{xml_escape(bundle_id_suffix)}</string>
    <key>CFBundleName</key>
    <string>{xml_escape(PLUGIN_NAME)}</string>
    <key>CFBundlePackageType</key>
    <string>BNDL</string>
    <key>CFBundleShortVersionString</key>
    <string>2.0.0</string>
    <key>CFBundleVersion</key>
    <string>1</string>{extra_xml}
</dict>
</plist>
"""


def codesign_adhoc(bundle: Path) -> None:
    run_cmd(["codesign", "--force", "--sign", "-", "--deep", str(bundle)])


def stage_clap(profile_dir: Path, out_dir: Path, host_os: str, arch: str) -> Path:
    bundle = out_dir / f"{PLUGIN_NAME}.clap"
    if bundle.exists():
        if bundle.is_dir():
            shutil.rmtree(bundle)
        else:
            bundle.unlink()

    if host_os == "macos":
        slib = staticlib_path(profile_dir)
        if not slib.exists():
            raise FileNotFoundError(f"Missing macOS staticlib for CLAP bundle: {slib}")
        link_macos_mh_bundle(slib, MACOS_CLAP_EXPORTS, bundle / "Contents/MacOS" / PLUGIN_NAME, arch)
        (bundle / "Contents/Info.plist").write_text(macos_bundle_plist(BUNDLE_ID), encoding="utf-8")
        codesign_adhoc(bundle)
    else:
        src = cdylib_path(profile_dir, host_os)
        if not src.exists():
            raise FileNotFoundError(f"Missing cdylib for CLAP bundle: {src}")
        shutil.copy2(src, bundle)
    return bundle


def stage_vst3(profile_dir: Path, out_dir: Path, host_os: str, arch: str) -> Path:
    bundle = out_dir / f"{PLUGIN_NAME}.vst3"
    if bundle.exists():
        shutil.rmtree(bundle)

    if host_os == "macos":
        slib = staticlib_path(profile_dir)
        if not slib.exists():
            raise FileNotFoundError(f"Missing macOS staticlib for VST3 bundle: {slib}")
        link_macos_mh_bundle(slib, MACOS_VST3_EXPORTS, bundle / "Contents/MacOS" / PLUGIN_NAME, arch)
        (bundle / "Contents/Info.plist").write_text(macos_bundle_plist(BUNDLE_ID), encoding="utf-8")
        codesign_adhoc(bundle)
    elif host_os == "linux":
        src = cdylib_path(profile_dir, host_os)
        if not src.exists():
            raise FileNotFoundError(f"Missing cdylib for VST3 bundle: {src}")
        inner_dir = bundle / "Contents" / f"{arch}-linux"
        inner_dir.mkdir(parents=True, exist_ok=True)
        shutil.copy2(src, inner_dir / f"{PLUGIN_NAME}.so")
    elif host_os == "windows":
        src = cdylib_path(profile_dir, host_os)
        if not src.exists():
            raise FileNotFoundError(f"Missing cdylib for VST3 bundle: {src}")
        inner_dir = bundle / "Contents" / f"{arch}-win"
        inner_dir.mkdir(parents=True, exist_ok=True)
        shutil.copy2(src, inner_dir / f"{PLUGIN_NAME}.vst3")
    else:
        raise RuntimeError(f"Unsupported OS for VST3: {host_os}")
    return bundle


def stage_au(profile_dir: Path, out_dir: Path, host_os: str) -> Path:
    if host_os != "macos":
        raise RuntimeError("AU v2 (.component) bundling is supported on macOS only")
    src = cdylib_path(profile_dir, host_os)
    if not src.exists():
        raise FileNotFoundError(f"Missing cdylib for AU v2 bundle: {src}")
    bundle = out_dir / f"{PLUGIN_NAME}.component"
    if bundle.exists():
        shutil.rmtree(bundle)
    macos_dir = bundle / "Contents/MacOS"
    macos_dir.mkdir(parents=True, exist_ok=True)
    shutil.copy2(src, macos_dir / PLUGIN_NAME)

    au_components_xml = f"""
    <key>AudioComponents</key>
    <array>
        <dict>
            <key>type</key>
            <string>{xml_escape(AU_TYPE)}</string>
            <key>subtype</key>
            <string>{xml_escape(AU_SUBTYPE)}</string>
            <key>manufacturer</key>
            <string>{xml_escape(AU_MANUFACTURER)}</string>
            <key>name</key>
            <string>{xml_escape(VENDOR_NAME)}: {xml_escape(PLUGIN_NAME)}</string>
            <key>description</key>
            <string>{xml_escape(PLUGIN_NAME)}</string>
            <key>version</key>
            <integer>131072</integer>
            <key>factoryFunction</key>
            <string>MooseAUFactory</string>
            <key>sandboxSafe</key>
            <true/>
            <key>tags</key>
            <array>
                <string>{xml_escape(AU_TAG)}</string>
            </array>
        </dict>
    </array>"""
    (bundle / "Contents/Info.plist").write_text(
        macos_bundle_plist(f"{BUNDLE_ID}.component", au_components_xml),
        encoding="utf-8",
    )
    codesign_adhoc(bundle)
    return bundle


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Build and bundle morf-metaplugin formats")
    parser.add_argument(
        "--out-dir",
        required=True,
        help="Output directory for packaged .clap / .vst3 / .component bundles",
    )
    parser.add_argument(
        "--formats",
        default=None,
        help="Comma-separated formats: clap,vst3[,au] (defaults to clap,vst3 plus au on macOS)",
    )
    parser.add_argument(
        "--profile",
        default="release",
        help="Cargo build profile (default: release)",
    )
    parser.add_argument(
        "--target-dir",
        default=None,
        help="Optional explicit CARGO_TARGET_DIR",
    )
    parser.add_argument(
        "--locked",
        action="store_true",
        help="Pass --locked to cargo build",
    )
    parser.add_argument(
        "--skip-build",
        action="store_true",
        help="Skip cargo build and package already-compiled artifacts",
    )
    args = parser.parse_args(argv)

    host_os = normalize_os()
    arch = normalize_arch()
    workspace_manifest = Path(__file__).resolve().parents[3] / "Cargo.toml"
    out_dir = Path(args.out_dir).resolve()
    out_dir.mkdir(parents=True, exist_ok=True)

    if args.formats:
        formats = [f.strip().lower() for f in args.formats.split(",") if f.strip()]
    else:
        formats = ["clap", "vst3", "au"] if host_os == "macos" else ["clap", "vst3"]

    tdir = cargo_target_dir(workspace_manifest, args.target_dir)
    profile_dir = tdir / ("debug" if args.profile in ("debug", "dev") else args.profile)

    staged: list[Path] = []
    for fmt in formats:
        if fmt not in ("clap", "vst3", "au"):
            raise ValueError(f"Unsupported format: {fmt!r}")
        if fmt == "au" and host_os != "macos":
            print(f"Skipping AU v2 on {host_os}", flush=True)
            continue
        if not args.skip_build:
            build_format(
                workspace_manifest,
                fmt,
                args.profile,
                Path(args.target_dir).resolve() if args.target_dir else None,
                args.locked,
            )
        if fmt == "clap":
            staged.append(stage_clap(profile_dir, out_dir, host_os, arch))
        elif fmt == "vst3":
            staged.append(stage_vst3(profile_dir, out_dir, host_os, arch))
        elif fmt == "au":
            staged.append(stage_au(profile_dir, out_dir, host_os))

    for p in staged:
        print(f"BUNDLED: {p}", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

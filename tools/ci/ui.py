#!/usr/bin/env python3
"""Run a bounded native UI child and retain evidence, including after crashes."""
import argparse
import json
import os
from pathlib import Path
import platform
import signal
import subprocess
import time


def read_events(path):
    events = []
    if path.exists():
        for line in path.read_text(errors="replace").splitlines():
            try:
                events.append(json.loads(line))
            except json.JSONDecodeError:
                break  # Preserve the last complete record after abrupt termination.
    return events


def presentation_matches(sequence, renderer):
    """GPU windows present a CPU first frame while the device initializes in the
    background: a CPU prefix is allowed, a fall back to CPU after GPU is not."""
    if renderer == "gpu":
        while sequence and sequence[0] == "cpu":
            sequence = sequence[1:]
    return bool(sequence) and all(mode == renderer for mode in sequence)


def gallery_summary(events, renderer=None):
    if not events or events[0].get("event") != "run_begin":
        raise ValueError("tester did not record startup")
    header = events[0]
    expected = len(header["scenes"]) * header["variants_per_scene"]
    cases = {e["case"]: e for e in events if e.get("event") == "case_begin"}
    ended = [e for e in events if e.get("event") == "case_end"]
    if sorted(e["case"] for e in ended) != list(range(expected)):
        raise ValueError("gallery cases are missing or duplicated")
    frames = [e for e in events if e.get("event") == "frame"]
    modes = sorted({f.get("rendering_mode", "unknown") for f in frames})
    if renderer is not None and any(
            f.get("rendering_mode", "unknown") != renderer for f in frames):
        raise ValueError(f"expected {renderer} presentation, observed {modes}")
    for case in range(expected):
        found = [f for f in frames if f["case"] == case]
        if sorted(f["step"] for f in found) != list(range(header["steps_per_case"])):
            raise ValueError(f"case {case} did not complete every input step")
        if not any(f["presented"] for f in found):
            raise ValueError(f"case {case} never submitted a frame")
    if events[-1] != {"event": "run_end", "completed": expected, "expected": expected}:
        raise ValueError("tester did not finish after native teardown")
    if set(cases) != set(range(expected)):
        raise ValueError("case metadata is incomplete")

    def distribution(values):
        values = sorted(values)
        return {"p50": values[(len(values) - 1) // 2],
                "p95": values[int((len(values) - 1) * .95)], "max": values[-1]}

    costs = {}
    for scene in header["scenes"]:
        selected = [f for f in frames if cases[f["case"]]["scene"] == scene]
        costs[scene] = {key: distribution([f[key] for f in selected])
                        for key in ("resolve_ms", "submit_ms")}
        costs[scene]["peak_texture_bytes"] = max(f.get("peak_texture_bytes") or 0 for f in selected)
    return {"cases": expected, "frames": len(frames), "rendering_modes": modes,
            "presented": sum(f["presented"] for f in frames), "scene_costs": costs,
            "timing_scope": "CPU resolve and submission calls; excludes journal I/O, not GPU execution or scanout"}


def verify_pixels(path, stage, reference=None):
    from PIL import Image, ImageChops
    with Image.open(path) as image:
        x, y, width, height = stage
        region = image.convert("RGB").crop((int(x), int(y), int(x + width), int(y + height)))
        if width <= 0 or height <= 0 or x < 0 or y < 0 or x + width > image.width + 1 or y + height > image.height + 1:
            raise ValueError("specimen stage is outside the captured native window")
        if max(high - low for low, high in region.getextrema()) < 4:
            raise ValueError("native specimen stage is blank or uniform")
        metadata = {"width": image.width, "height": image.height, "stage": stage}
        if reference is not None:
            with Image.open(reference) as expected:
                expected = expected.convert("RGBA")
                if expected.size != region.size:
                    raise ValueError("CPU reference and native specimen dimensions differ")
                # Fully opaque pixels need no premultiplication or window-background conversion.
                opaque = expected.getchannel("A").point(lambda alpha: 255 if alpha == 255 else 0)
                compared = opaque.histogram()[255]
                if not compared:
                    raise ValueError("CPU reference has no opaque pixels to compare")
                difference = ImageChops.difference(region, expected.convert("RGB"))
                difference = Image.composite(difference, Image.new("RGB", region.size), opaque)
                maximum = max(high for low, high in difference.getextrema())
                metadata.update(compared_pixels=compared, max_rgb_error=maximum, rgb_tolerance=4)
                if maximum > 4:
                    raise ValueError(f"native pixels differ from CPU reference (maximum RGB error {maximum})")
        return metadata


def gpui_summary(events, screenshots=None):
    if not events or events[0].get("event") != "run_begin" or not events[0].get("test_ui"):
        raise ValueError("GPUI tester did not record native test startup")
    completed = [event for event in events if event.get("event") == "test_complete"]
    if len(completed) != 1 or not completed[0].get("completed"):
        raise ValueError("GPUI tester did not complete its input/image/resize phases")
    completed = completed[0]
    extents = [completed.get("resize_from"), completed.get("resize_to")]
    if any(not isinstance(size, list) or len(size) != 2 or
           any(type(value) is not int or value <= 0 for value in size) for size in extents) or extents[0] == extents[1]:
        raise ValueError("GPUI native extent did not change")
    if not any(event.get("event") == "scripted_input_changed_image" for event in events):
        raise ValueError("GPUI scripted input did not change pixels")
    frames = [event for event in events if event.get("event") == "cpu_image_ready"]
    if len(frames) < 5 or completed.get("native_frame_callbacks", 0) < 5:
        raise ValueError("GPUI native image/callback evidence is incomplete")
    last = events[-1]
    boundary = last.get("event")
    if boundary not in ("run_end", "native_shutdown_hook") or not last.get("completed") or last.get("error"):
        raise ValueError("GPUI native shutdown evidence is missing or failed")
    if not last.get("probe_resources_dropped"):
        raise ValueError("GPUI shutdown did not release its owned resources")
    returned = last.get("native_application_returned") is True
    if boundary == "run_end" and not returned:
        raise ValueError("GPUI application return was not recorded")
    if boundary == "native_shutdown_hook" and (returned or last.get("shutdown_phase") != "after_gpui_window_clear_and_entity_flush"):
        raise ValueError("GPUI shutdown hook did not release its owned resources")
    if screenshots is not None and (screenshots != 5 or completed.get("native_capture_acknowledgements") != 5):
        raise ValueError("GPUI tester did not verify all five native screenshots")
    return {"changed_images": len(frames), "native_application_returned": returned,
            "shutdown_boundary": boundary, "native_gpu_submission_verified": False,
            "timing_scope": "CPU image preparation and native scheduling; excludes GPU completion/scanout"}


def capture(output, request):
    reference = request.get("reference")
    if reference is not None:
        if not isinstance(reference, str) or Path(reference).name != reference or not reference.endswith(".png"):
            raise ValueError("CPU reference must be a local PNG filename")
        reference = output / reference
    ids = subprocess.check_output(["xdotool", "search", "--onlyvisible", "--name", "^MORF tester$"], timeout=10, text=True).splitlines()
    if len(ids) != 1 or not ids[0].isdigit():
        raise ValueError("expected exactly one visible MORF tester window")
    target = output / "screenshots" / f'{request["case"]:04d}.png'
    target.parent.mkdir(exist_ok=True)
    # Allow asynchronous software-GPU submission to reach X11 before sampling.
    for attempt in range(8):
        time.sleep(.15)
        subprocess.run(["import", "-window", ids[0], str(target)], check=True, timeout=15)
        try:
            metadata = verify_pixels(target, request["stage"], reference)
            (target.with_suffix(".json")).write_text(json.dumps({**request, **metadata}, indent=2))
            return
        except ValueError:
            if attempt == 7:
                raise


def terminate(process):
    if process.poll() is not None:
        return
    if os.name == "nt":
        subprocess.run(["taskkill", "/PID", str(process.pid), "/T", "/F"], capture_output=True, timeout=15)
    else:
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass  # The child can exit between poll and kill.
    process.wait(timeout=15)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--timeout", type=int, default=1200)
    parser.add_argument("--gallery", action="store_true")
    parser.add_argument("--renderer", choices=("gpu", "cpu"), help="required gallery or native-window presentation mode")
    parser.add_argument("--record", action="store_true")
    parser.add_argument("--capture", action="store_true", help="verify native capture requests without gallery schema")
    parser.add_argument("--gpui", action="store_true", help="require GPUI input, resize and native shutdown evidence")
    parser.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    command = args.command[1:] if args.command[:1] == ["--"] else args.command
    if not command:
        parser.error("a child command is required")
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=True)
    env = os.environ.copy()
    captures = (args.gallery or args.capture) and platform.system() == "Linux"
    env.update(MORF_TEST_RESULTS=str(output), MORF_TEST_CAPTURE="1" if captures else "0",
               MORF_DIAGNOSTICS_DIR=str(output / "morf"), MORF_REPORTING_DISABLED="1", RUST_BACKTRACE="full",
               MORF_TEST_RENDERER=args.renderer or "")
    metadata = {"platform": platform.platform(), "machine": platform.machine(),
                "revision": env.get("GITHUB_SHA"), "command": command,
                "environment": {key: env.get(key) for key in ("WGPU_BACKEND", "MORF_RENDERER", "DISPLAY", "WINIT_X11_SCALE_FACTOR", "LIBGL_ALWAYS_SOFTWARE", "VK_ICD_FILENAMES")}}
    (output / "environment.json").write_text(json.dumps(metadata, indent=2))
    probes = {"Linux": [["glxinfo", "-B"], ["vulkaninfo", "--summary"]],
              "Windows": [["powershell", "-NoProfile", "-Command", "Get-CimInstance Win32_VideoController | Select-Object Name,DriverVersion,PNPDeviceID,AdapterRAM | ConvertTo-Json"]],
              "Darwin": [["system_profiler", "SPDisplaysDataType", "-json"]]}
    for index, probe in enumerate(probes.get(platform.system(), [])):
        with (output / f"graphics-{index}.log").open("w") as log:
            try:
                result = subprocess.run(probe, stdout=log, stderr=subprocess.STDOUT, env=env, timeout=30)
                log.write(f"\nprobe exit: {result.returncode}\n")
            except (OSError, subprocess.TimeoutExpired) as error:
                log.write(f"probe unavailable: {error}\n")
    started = time.monotonic()
    process = recorder = None
    result = {"status": "failed"}
    recorded = set()
    with (output / "stdout.log").open("w") as stdout, (output / "stderr.log").open("w") as stderr, (output / "recording.log").open("w") as recording:
        try:
            if args.record:
                recorder = subprocess.Popen(["ffmpeg", "-nostdin", "-y", "-f", "x11grab", "-video_size", "1600x1200", "-framerate", "2", "-i", env["DISPLAY"], "-c:v", "libx264", "-threads", "1", "-preset", "ultrafast", "-pix_fmt", "yuv420p", str(output / "screen.mp4")], stdout=recording, stderr=subprocess.STDOUT)
            process = subprocess.Popen(command, stdout=stdout, stderr=stderr, env=env, start_new_session=os.name != "nt")
            while process.poll() is None:
                if time.monotonic() - started > args.timeout:
                    raise TimeoutError(f"native child exceeded {args.timeout} seconds")
                if recorder is not None and recorder.poll() is not None:
                    raise RuntimeError("display recorder stopped before the UI child")
                if captures:
                    for request_file in sorted(output.glob("capture-*.json")):
                        if request_file.name in recorded:
                            continue
                        request = json.loads(request_file.read_text())
                        capture(output, request)
                        recorded.add(request_file.name)
                        request_file.with_suffix(".ack").touch()
                time.sleep(.05)
            if process.returncode:
                raise RuntimeError(f"native child returned {process.returncode}")
            stderr.flush()
            if "objc_disposeClassPair" in (output / "stderr.log").read_text(errors="replace"):
                raise RuntimeError("native teardown attempted to dispose a cached Objective-C class")
            if args.gallery:
                result["gallery"] = gallery_summary(read_events(output / "events.jsonl"), args.renderer)
                if captures and len(recorded) != result["gallery"]["cases"]:
                    raise ValueError("not every gallery case has a verified native screenshot")
            elif args.renderer:
                stdout.flush()
                frames = [line for line in (output / "stdout.log").read_text().splitlines()
                          if "Frame::Presented " in line]
                sequence = [line.split("renderer=", 1)[1].strip()
                            if "renderer=" in line else "unknown" for line in frames]
                modes = sorted(set(sequence))
                if not presentation_matches(sequence, args.renderer):
                    raise ValueError(f"expected {args.renderer} presentation, observed {modes}")
                result["native"] = {"presented": len(frames), "rendering_modes": modes}
            if args.capture and captures and not recorded:
                raise ValueError("native tester supplied no verified capture requests")
            if args.gpui:
                result["gpui"] = gpui_summary(read_events(output / "gpui-events.jsonl"), len(recorded) if captures else None)
            result["status"] = "passed"
        except Exception as error:
            result["error"] = str(error)
        finally:
            if process is not None:
                try:
                    terminate(process)
                except (OSError, subprocess.TimeoutExpired) as error:
                    result.update(status="failed", cleanup_error=str(error))
                result["exit_code"] = process.returncode
                if os.name == "nt" and process.returncode is not None:
                    result["windows_status"] = f"0x{process.returncode & 0xffffffff:08x}"
                elif process.returncode is not None and process.returncode < 0:
                    result["signal"] = signal.Signals(-process.returncode).name
            if recorder is not None:
                if recorder.poll() is None:
                    try:
                        recorder.send_signal(signal.SIGINT)
                    except ProcessLookupError:
                        pass
                try:
                    recorder.wait(timeout=15)
                except subprocess.TimeoutExpired:
                    recorder.kill()
                    recorder.wait()
            events = read_events(output / ("gpui-events.jsonl" if args.gpui else "events.jsonl"))
            result.update(elapsed_seconds=time.monotonic() - started, last_event=events[-1] if events else None, screenshots=len(recorded))
            (output / "result.json").write_text(json.dumps(result, indent=2))
    print(json.dumps(result, indent=2))
    return 0 if result["status"] == "passed" else 1


if __name__ == "__main__":
    raise SystemExit(main())

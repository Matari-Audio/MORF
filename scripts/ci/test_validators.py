#!/usr/bin/env python3
"""Unit and smoke tests for `validators.py` Xvfb display-slot isolation."""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import validators  # noqa: E402


class _FakeProc:
    def __init__(self, *, pid: int = 1234) -> None:
        self.pid = pid
        self.terminated = False
        self.killed = False
        self._returncode: int | None = None

    def poll(self) -> int | None:
        return self._returncode

    def terminate(self) -> None:
        self.terminated = True
        self._returncode = 0

    def kill(self) -> None:
        self.killed = True
        self._returncode = -9

    def wait(self, timeout: float | None = None) -> int:
        if self._returncode is None:
            self._returncode = 0
        return self._returncode


class SharedXvfbTests(unittest.TestCase):
    def test_candidate_displays_stay_in_safe_range(self) -> None:
        slots = validators._candidate_xvfb_displays(pid=42)
        self.assertEqual(len(slots), validators.XVFB_DISPLAY_SPAN)
        self.assertEqual(min(slots), 99)
        self.assertEqual(max(slots), 599)
        self.assertEqual(len(set(slots)), validators.XVFB_DISPLAY_SPAN)

    def test_slot_busy_detects_lock_and_socket(self) -> None:
        with tempfile.TemporaryDirectory(prefix="morf-xvfb-slot-") as td:
            root = Path(td)
            self.assertFalse(validators._is_x11_display_slot_busy(120, root))

            (root / ".X120-lock").write_text("1234\n", encoding="utf-8")
            self.assertTrue(validators._is_x11_display_slot_busy(120, root))

            (root / ".X11-unix").mkdir()
            (root / ".X11-unix" / "X121").write_bytes(b"")
            self.assertTrue(validators._is_x11_display_slot_busy(121, root))
            self.assertFalse(validators._is_x11_display_slot_busy(122, root))

    def test_shared_xvfb_retries_on_bind_race_and_rejects_low_display(self) -> None:
        attempts: list[list[str]] = []
        stderr_targets: list[object] = []
        procs: list[_FakeProc] = []

        def fake_popen(cmd: list[str], **kwargs: object) -> _FakeProc:
            attempts.append(cmd)
            stderr_obj = kwargs.get("stderr")
            stderr_targets.append(stderr_obj)
            w_fd = kwargs["pass_fds"][0]  # type: ignore[index]
            proc = _FakeProc()
            procs.append(proc)
            if len(attempts) == 1 and hasattr(stderr_obj, "write"):
                stderr_obj.write(b"Server is already active for display\n")  # type: ignore[union-attr]
            if len(attempts) > 1:
                os.write(w_fd, f"{cmd[1].lstrip(':')}\n".encode("ascii"))
            # First candidate writes nothing; parent closing w_fd yields immediate EOF (bind race).
            return proc

        old_display = os.environ.get("DISPLAY")
        with (
            mock.patch.object(validators, "_candidate_xvfb_displays", return_value=[105, 106]),
            mock.patch.object(validators, "_is_x11_display_slot_busy", return_value=False),
            mock.patch.object(validators.subprocess, "Popen", side_effect=fake_popen),
        ):
            with validators.shared_xvfb(True):
                self.assertEqual(os.environ.get("DISPLAY"), ":106")
        self.assertEqual(os.environ.get("DISPLAY"), old_display)
        self.assertEqual([a[1] for a in attempts], [":105", ":106"])
        for cmd in attempts:
            self.assertIn("-noreset", cmd)
        for stderr_obj in stderr_targets:
            self.assertNotEqual(stderr_obj, subprocess.PIPE)
            self.assertTrue(hasattr(stderr_obj, "fileno"))
            self.assertTrue(getattr(stderr_obj, "closed", False))
        self.assertTrue(all(p.terminated for p in procs))

        def low_display_popen(cmd: list[str], **kwargs: object) -> _FakeProc:
            w_fd = kwargs["pass_fds"][0]  # type: ignore[index]
            os.write(w_fd, b"0\n")
            return _FakeProc()

        with (
            mock.patch.object(validators, "_candidate_xvfb_displays", return_value=[105]),
            mock.patch.object(validators, "_is_x11_display_slot_busy", return_value=False),
            mock.patch.object(validators.subprocess, "Popen", side_effect=low_display_popen),
        ):
            with self.assertRaisesRegex(RuntimeError, "below minimum :99"):
                with validators.shared_xvfb(True):
                    pass

    @unittest.skipUnless(
        sys.platform.startswith("linux") and shutil.which("Xvfb") is not None,
        "requires Linux Xvfb binary",
    )
    def test_shared_xvfb_live_smoke(self) -> None:
        old_display = os.environ.get("DISPLAY")
        with validators.shared_xvfb(True):
            disp = os.environ.get("DISPLAY", "")
            self.assertTrue(disp.startswith(":"), f"unexpected DISPLAY={disp!r}")
            num = int(disp[1:])
            self.assertGreaterEqual(num, validators.XVFB_DISPLAY_MIN)
            self.assertLessEqual(num, validators.XVFB_DISPLAY_MAX)
        self.assertEqual(os.environ.get("DISPLAY"), old_display)


if __name__ == "__main__":
    unittest.main()

"""Phone UI automation for MIUI devices that block adb input injection.

Why this exists
---------------
MIUI (Android 12, Redmi 10X Pro / bomb) gates `InputManagerService.injectInputEvent`
behind `persist.security.adbinput`, which is only set when the user enables
"USB debugging (Security settings)" in Developer options. That toggle requires a
SIM card and a signed-in Mi Account, so on a SIM-less test phone every
`adb shell input tap` / uiautomator2 `.click()` raises:

    java.lang.SecurityException: Injecting to another application requires INJECT_EVENTS permission

Workaround (no root, no unlocked bootloader, no reflashing):
create a virtual touchscreen through `/dev/uinput` (the kernel `uinput` driver).
Events emitted by such a device travel as ordinary hardware input and are never
checked by MIUI's injection gate.

This module drives the helper binary built from `uinput_touch.c`:

  * tap / swipe / long-press -> `uinput_touch` (uinput virtual touchscreen)
  * text input              -> uiautomator2 `set_text` (AccessibilityNodeInfo,
                                no injection permission needed)
  * UI tree / screenshot    -> uiautomator2 `dump_hierarchy` / `screencap`

Usage
-----
    from phone_ui import PhoneUI
    ui = PhoneUI()
    ui.tap(540, 1548)
    ui.text("QX-PAIR-CODE")
    ui.dump()["nodes"]
"""

from __future__ import annotations

import os
import subprocess
import threading
import time
from typing import Any

ADB = os.environ.get("QX_ADB", r"D:\programs\android-sdk\platform-tools\adb.exe")
SERIAL = os.environ.get("QX_SERIAL", "dyt8wo4xz9of9tws")

DEVICE_BIN = "/data/local/tmp/qxtouch"

_HERE = os.path.dirname(os.path.abspath(__file__))
_SRC = os.path.join(_HERE, "uinput_touch.c")

_NDK_CANDIDATES = [
    r"D:\programs\android-sdk\ndk\28.2.13676358\toolchains\llvm\prebuilt\windows-x86_64\bin\aarch64-linux-android31-clang.cmd",
]


class PhoneUIError(RuntimeError):
    pass


def _adb(*args: str, timeout: int = 90, check: bool = False, serial: str | None = None) -> str:
    proc = subprocess.run(
        [ADB, "-s", serial or SERIAL, *args],
        capture_output=True,
        text=True,
        timeout=timeout,
    )
    out = (proc.stdout or "") + (proc.stderr or "")
    if check and proc.returncode != 0:
        raise PhoneUIError(f"adb {' '.join(args)} failed: {out.strip()}")
    return out.strip()


def _adb_bytes(*args: str, timeout: int = 90, serial: str | None = None) -> bytes:
    proc = subprocess.run(
        [ADB, "-s", serial or SERIAL, *args], capture_output=True, timeout=timeout
    )
    return proc.stdout


def _build_local_binary() -> str:
    """Compile uinput_touch.c with the Android NDK into .tmp/probe/."""
    out_dir = os.path.join(os.path.dirname(_HERE), "..", "..", ".tmp", "probe")
    out_dir = os.path.abspath(out_dir)
    os.makedirs(out_dir, exist_ok=True)
    out = os.path.join(out_dir, "qxtouch")
    compiler = next((c for c in _NDK_CANDIDATES if os.path.exists(c)), None)
    if compiler is None:
        raise PhoneUIError(
            "Android NDK clang not found; set QX_NDK or install ndk under "
            r"D:\programs\android-sdk\ndk"
        )
    proc = subprocess.run(
        [compiler, "-O2", "-o", out, _SRC],
        capture_output=True,
        text=True,
        timeout=300,
    )
    if proc.returncode != 0:
        raise PhoneUIError(f"ndk build failed: {proc.stderr[-1500:]}")
    return out


class PhoneUI:
    """Uinput-backed touch driver plus uiautomator2 helpers."""

    def __init__(self, serial: str = SERIAL, auto_start: bool = True):
        self.serial = serial
        self._u2 = None
        self._proc: subprocess.Popen | None = None
        self._lines: list[str] = []
        if auto_start:
            self.ensure_daemon()

    # ---------------------------------------------------------------- setup
    def ensure_daemon(self) -> None:
        """Make sure the uinput touchscreen exists on the device.

        The helper is driven through a long-lived `adb shell` stdin pipe: a
        device-side FIFO is not an option because SELinux denies `mkfifo` for
        the shell domain on this ROM.
        """
        local = _build_local_binary()
        _adb("push", local, DEVICE_BIN, check=True)
        _adb("shell", "chmod", "755", DEVICE_BIN, check=True)
        if self._proc is not None and self._proc.poll() is None:
            return
        self._proc = subprocess.Popen(
            [ADB, "-s", self.serial, "shell", DEVICE_BIN],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            bufsize=1,
        )
        self._lines = []

        def _reader() -> None:
            assert self._proc is not None and self._proc.stdout is not None
            for line in self._proc.stdout:
                self._lines.append(line.rstrip())

        threading.Thread(target=_reader, daemon=True).start()
        deadline = time.time() + 15
        while time.time() < deadline:
            if "READY" in self._lines:
                break
            time.sleep(0.3)
        else:
            raise PhoneUIError(
                "uinput helper did not start; output: " + " | ".join(self._lines)
            )
        time.sleep(0.8)
        if "qx-touch" not in _adb("shell", "dumpsys", "input"):
            raise PhoneUIError(
                "uinput virtual touchscreen did not register in InputReader"
            )

    # ---------------------------------------------------------------- touch
    def _send(self, cmd: str) -> str:
        if self._proc is None or self._proc.poll() is not None:
            self.ensure_daemon()
        assert self._proc is not None and self._proc.stdin is not None
        before = len(self._lines)
        self._proc.stdin.write(cmd + "\n")
        self._proc.stdin.flush()
        deadline = time.time() + 5
        while time.time() < deadline and len(self._lines) == before:
            time.sleep(0.05)
        return self._lines[-1] if self._lines else ""

    def tap(self, x: int, y: int, settle: float = 1.2) -> None:
        """Tap at raw device pixels (no density scaling)."""
        self._send(f"tap {int(x)} {int(y)}")
        time.sleep(settle)

    def swipe(self, x1: int, y1: int, x2: int, y2: int, ms: int = 300) -> None:
        self._send(f"swipe {int(x1)} {int(y1)} {int(x2)} {int(y2)} {int(ms)}")
        time.sleep(ms / 1000.0 + 0.6)

    def long_press(self, x: int, y: int, ms: int = 900) -> None:
        self._send(f"down {int(x)} {int(y)}")
        time.sleep(ms / 1000.0)
        self._send("up")
        time.sleep(0.8)

    # ------------------------------------------------------------------ ui
    @property
    def u2(self):
        if self._u2 is None:
            import uiautomator2 as u2

            self._u2 = u2.connect(self.serial)
        return self._u2

    def text(self, value: str, index: int = 0) -> None:
        """Type text into a focused field (no INJECT_EVENTS needed).

        `index` selects among the EditText nodes of the current screen; the
        field must already be focused (use `tap` first).
        """
        els = self.u2(className="android.widget.EditText")
        if els.count == 0:
            raise PhoneUIError("no EditText field found")
        if index >= els.count:
            raise PhoneUIError(
                f"EditText index {index} out of range (count={els.count})"
            )
        els[index].set_text(value)
        time.sleep(0.6)

    def dump(self) -> dict[str, Any]:
        return self.u2.dump_hierarchy(compressed=False)

    def screenshot(self, path: str) -> str:
        data = _adb_bytes("exec-out", "screencap", "-p")
        if not data:
            # MIUI sometimes reports "FB is protected: PERMISSION_DENIED" and
            # screencap yields an empty buffer. Retrying after a short pause
            # usually recovers it.
            raise PhoneUIError(
                "screencap returned 0 bytes (protected framebuffer); "
                "retry, or force-stop and relaunch the app first"
            )
        os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
        with open(path, "wb") as fh:
            fh.write(data)
        return path

    def tap_node(self, text: str | None = None, desc: str | None = None,
                 index: int = 0, settle: float = 1.2) -> None:
        """Tap a node found via uiautomator2, using its bounds centre."""
        if text is not None:
            sel = self.u2(text=text)
        elif desc is not None:
            sel = self.u2(description=desc)
        else:
            raise PhoneUIError("tap_node needs text or desc")
        node = sel[index]
        info = node.info
        left, top, right, bottom = info["bounds"]
        self.tap((left + right) // 2, (top + bottom) // 2, settle=settle)

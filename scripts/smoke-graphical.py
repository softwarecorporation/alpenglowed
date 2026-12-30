#!/usr/bin/env python3
"""Run under xvfb-run after building both default-feature debug binaries."""

import json
import os
import re
import socket
import subprocess
import tempfile
import time
from contextlib import ExitStack
from pathlib import Path

OUT = Path("target/graphical-smoke")


def swatches(frame):
    # Sample either side of the third, half and 60% splits, away from cursors.
    width, xs, ys = 1280, (200, 520, 700, 1080), (200, 600)
    if len(frame) == 80 * 100 * 3:
        width, xs, ys = 80, (4, 40, 76), (50,)
    elif len(frame) != 1280 * 800 * 3:
        return f"unexpected frame: {len(frame)} bytes"

    def color(x, y):
        offset = (y * width + x) * 3
        rgb = frame[offset:offset + 3]
        if max(rgb) < 96:
            return "."
        return "RGB"[rgb.index(max(rgb))] if max(rgb) - sorted(rgb)[1] > 64 else "?"

    return "/".join("".join(color(x, y) for x in xs) for y in ys)


def smoke(phase, runtime, cleanup):
    control = f"{runtime}/control.sock"
    env = dict(os.environ, XDG_RUNTIME_DIR=runtime, ALPENGLOW_SESSION_CONTROL=control,
               ALPENGLOWED_MODE="tiling", ALPENGLOWED_ROLE="desktop", RUST_LOG="info",
               LIBGL_ALWAYS_SOFTWARE="1", GALLIUM_DRIVER="llvmpipe", WINIT_X11_SCALE_FACTOR="1")
    for key in ("WAYLAND_DISPLAY", "WAYLAND_SOCKET", "RESOURCE_NAME", "ZED_HEADLESS"):
        env.pop(key, None)
    children = []

    def start(name, *args):
        with (OUT / f"{name}.log").open("wb") as log:
            child = cleanup.enter_context(subprocess.Popen(
                args, env=env, stdout=log, stderr=subprocess.STDOUT))
        cleanup.callback(child.kill)
        children.append(child)

    def wait(name, observe, expected, seconds=6):
        deadline = time.monotonic() + seconds
        matched = False
        while True:
            for child in children:
                if child.poll() is not None:
                    raise RuntimeError(f"{child.args} exited with {child.returncode} during {name}")
            actual = observe()
            # Don't accept a transient frame while clients are resizing.
            if matched and actual == expected:
                print(f"{name}: {actual}")
                return
            matched = actual == expected
            if time.monotonic() >= deadline:
                raise TimeoutError(f"{name}: expected {expected}, saw {actual}")
            time.sleep(0.1)

    def ipc(kind, **fields):
        request = json.dumps(dict(type=kind, **fields))
        with socket.socket(socket.AF_UNIX) as peer:
            peer.settimeout(2)
            peer.connect(control)
            peer.sendall((request + "\n").encode())
            reply = peer.makefile("rb").readline()
        print(request, reply)
        if reply != b"ok\n":
            raise RuntimeError(f"compositor rejected {request}: {reply!r}")

    name = f"{phase}-compositor"
    start(name, "target/debug/alpenglowed-comp")
    wait(name, lambda: b"alpenglowed compositor up" in (OUT / f"{name}.log").read_bytes(), True, 12)
    window = subprocess.check_output([
        "xdotool", "search", "--sync", "--onlyvisible", "--class", "^alpenglowed-comp$"
    ], text=True, timeout=5).strip()
    # Smithay starts at wayland-1 in a fresh XDG_RUNTIME_DIR. Only clients use it.
    env.pop("DISPLAY", None)
    env.update(WAYLAND_DISPLAY="wayland-1", WAYLAND_DEBUG="client")

    def frame(step):
        image = OUT / f"{step}.png"
        subprocess.run(["import", "-silent", "-window", window, image], check=True, timeout=4)
        return subprocess.check_output(["convert", image, "-depth", "8", "rgb:-"], timeout=4)

    if phase == "desktop":
        icd = next(Path("/usr/share/vulkan/icd.d").glob("lvp_icd*.json"))
        env.update(VK_DRIVER_FILES=str(icd), VK_ICD_FILENAMES=str(icd))
        start("gpui", "target/debug/alpenglowed", "--open-settings", "--demo-layout")

        def painted():
            red = frame("desktop-settings")[::3]
            log = (OUT / "gpui.log").read_bytes()
            return (b"alpenglowed-desktop" in log and b"alpenglowed-settings" in log
                    and len(set(red)) > 32 and max(red) > 160)

        wait("desktop-settings", painted, True, 20)
        return

    # An IPC acknowledgement precedes the client's resize and buffer commit.
    def expect(step, pattern):
        wait(step, lambda: swatches(frame(step)), pattern)

    def focus(window_id, label):
        log = OUT / f"{label}.log"
        offset = log.stat().st_size  # Ignore keyboard events from the initial mapping.
        ipc("focus_window", id=window_id)
        wait(f"keyboard-{label}", lambda: bool(re.search(
            rb"wl_keyboard.*\.enter\(", log.read_bytes()[offset:])), True)

    for label, color, pattern in [("red", "cc3333", "RRRR/RRRR"),
                                  ("green", "33cc33", "RRGG/RRGG"),
                                  ("blue", "3333cc", "RRGG/RRBB")]:
        start(label, "foot", "-a", f"smoke-{label}", "-o", "csd.preferred=none",
              "-o", f"colors.background={color}", "/usr/bin/sleep", "90")
        expect(f"mapped-{label}", pattern)

    ipc("set_window_mode", mode="niri_strip")
    focus(1, "red")
    expect("strip-first", "RRGG/RRGG")
    focus(3, "blue")
    expect("strip-last", "GGBB/GGBB")
    for action, step, pattern in [
        ("snap_left_half", "snap-half", "BBGG/BBGG"),
        ("snap_left_half", "snap-third", "BRGG/BRGG"),
        ("restore", "restored", "GGBB/GGBB"),
        ("enter_room_columns", "room-columns", "RGGB/RGGB"),
        ("cycle_room_layout", "room-grid", "RRGG/BB.."),
        ("enter_room_focus", "room-focus", "RRRG/RRRB"),
    ]:
        ipc("layout", action=action)
        expect(step, pattern)

    ipc("set_window_mode", mode="niri_strip")
    subprocess.run(["xdotool", "windowsize", "--sync", window, "80", "100"], check=True, timeout=5)
    expect("narrow-last", ".B.")
    focus(1, "red")
    expect("narrow-first", ".R.")


if __name__ == "__main__":
    OUT.mkdir(parents=True, exist_ok=True)
    for phase in ("layout", "desktop"):
        with tempfile.TemporaryDirectory(dir="/tmp") as runtime, ExitStack() as cleanup:
            try:
                smoke(phase, runtime, cleanup)
            except Exception:
                subprocess.run(["import", "-silent", "-window", "root", OUT / f"{phase}-failure.png"], timeout=4)
                raise

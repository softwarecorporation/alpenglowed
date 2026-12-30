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


def gpui_status(pixels, log, index, app_ids):
    # GPUI creates the fullscreen desktop first, then Settings or the launcher. Ignore cursor surfaces.
    roots = re.findall(rb"\.get_xdg_surface\([^,\n]+, wl_surface[@#](\d+)\)", log)
    keys = re.findall(rb"wl_keyboard[@#]\d+\.(enter|leave)\(\d+, wl_surface[@#](\d+)", log)
    identities = re.findall(rb'\.set_app_id\("([^"]+)"\)', log)
    red = pixels[::3]
    levels, peak = len(set(red)), max(red, default=0)
    if (all(app_id in identities for app_id in app_ids)
            and len(roots) == len(app_ids) and keys[-1:] == [(b"enter", roots[index])]
            and levels > 32 and peak > 160):
        return "painted"
    return f"apps={identities}, surfaces={roots}, keyboard={keys[-1:]}, red levels={levels}, peak={peak}"


def screen_words(step, threshold="35%"):
    # Isolate light lettering from dark panels and cyan borders for sparse OCR.
    ink = subprocess.check_output([
        "convert", OUT / f"{step}.png", "-channel", "R", "-separate", "+channel",
        "-resize", "250%", "-threshold", threshold, "-negate", "-depth", "8", "pgm:-"
    ], timeout=4)
    text = subprocess.check_output([
        "tesseract", "stdin", "stdout", "--psm", "11", "--dpi", "240"
    ], input=ink, env=dict(os.environ, OMP_THREAD_LIMIT="1"), timeout=15).decode()
    (OUT / f"{step}.txt").write_text(text)
    return set(re.findall(r"[a-z]+", text.lower()))


def smoke(phase, runtime, cleanup):
    control = f"{runtime}/control.sock"
    env = dict(os.environ, XDG_RUNTIME_DIR=runtime, ALPENGLOW_SESSION_CONTROL=control,
               ALPENGLOWED_MODE="tiling", ALPENGLOWED_ROLE="desktop", RUST_LOG="info",
               LIBGL_ALWAYS_SOFTWARE="1", GALLIUM_DRIVER="llvmpipe", WINIT_X11_SCALE_FACTOR="1")
    for key in ("WAYLAND_DISPLAY", "WAYLAND_SOCKET", "RESOURCE_NAME", "ZED_HEADLESS",
                "ALPENGLOWED_INSTALLER_TARGET", "ALPENGLOWED_BROWSER_CMD_BAR",
                "ALPENGLOWED_TERMINAL_DEMO"):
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

    if phase != "layout":
        icd = next(Path("/usr/share/vulkan/icd.d").glob("lvp_icd*.json"))
        env.update(VK_DRIVER_FILES=str(icd), VK_ICD_FILENAMES=str(icd))
        launcher = [b"alpenglowed-desktop", b"alpenglowed-launcher"]
        args, app_ids = {
            "desktop": (["--open-settings", "--demo-layout"], [b"alpenglowed-desktop", b"alpenglowed-settings"]),
            "launcher": (["--query=!shrug"], launcher),
            "exact": (["--query=open settings"], launcher),
            "dictionary": (["--query=define ephemeral"], launcher),
            "share": ([], launcher),
            "search": ([], launcher),
            "capture": (["--query=>' sleep 1; printf %s%s aur ora"], launcher),
            "terminal": (["--standalone-terminal"], [b"alpenglowed-terminal"]),
            "browser": (["--browser"], [b"alpenglowed-browser"]),
        }[phase]
        env.update(ALPENGLOWED_SHOW_APP_MENU="1" if phase in ("share", "search") else "0",
                   ALPENGLOWED_SHOW_ACTIONS="0")
        start(phase + "-gpui", "target/debug/alpenglowed", *args)
        log = OUT / f"{phase}-gpui.log"

        def capture(step, index, *expected):
            def observe():
                status = gpui_status(frame(step), log.read_bytes(), index, app_ids)
                if status != "painted":
                    return status
                # Keyboard focus can reach Settings before its first frame replaces the launcher.
                if app_ids[index] == b"alpenglowed-settings":
                    words = screen_words(step)
                    controls = {"split", "focus", "float", "move", "toggle", "cycle", "flip"}
                    if not words & {"windows", "system", "interface", "session"} or len(words & controls) < 2:
                        return f"unreadable Settings navigation or controls: {sorted(words)}"
                elif expected:
                    missing = set(expected) - screen_words(step)
                    if missing:
                        return f"missing text: {sorted(missing)}"
                return status

            wait(step, observe, "painted", 20)

        def keys(*names):
            subprocess.run(["xdotool", "windowfocus", "--sync", window, "key", "--delay", "90", *names],
                           check=True, timeout=5)

        if phase == "exact":
            capture("exact-command", 1)
            keys("Return")
            app_ids = [*launcher, b"alpenglowed-settings"]
            capture("exact-settings", 2)
            return

        if phase == "browser":
            capture("browser", 0)
            initial = frame("browser")
            # Prove the client receives keyboard input before checking disabled controls.
            keys("ctrl+k")
            wait("command bar", lambda: frame("browser-commands") != initial, True)
            keys("Escape", "ctrl+equal", "ctrl+Left", "ctrl+Right", "ctrl+r")
            wait("no simulated zoom or navigation", lambda: frame("browser-restored") == initial, True)
            return

        if phase == "terminal":
            capture("terminal-start", 0)
            if "linux" in screen_words("terminal-start"):
                raise RuntimeError("uname output already present before the command")
            keys(*"sleep", "space", "1", "semicolon", *"uname", "Return")
            capture("terminal-result", 0, "linux")
            keys(*"exit", "Return")
            capture("terminal-exit", 0, "shell", "exited")
            return

        if phase == "capture":
            capture("capture-query", 1)
            keys("Return")
            # The output is a single word that does not appear in the input. No further keypress.
            capture("capture-result", 1, "aurora")
            keys(*"uname")
            subprocess.run(["xdotool", "mousemove", "--window", window, "830", "611", "click", "1"],
                           check=True, timeout=5)
            capture("terminal-footer", 1, "linux")
            return

        if phase in ("share", "search"):
            capture(f"{phase}-app-menu", 1)
            keys("Down", "Down", "Return")
            capture(f"{phase}-quicklinks", 1)
            if phase == "search":
                keys("Down", "Return")
                app_ids = [*launcher, b"alpenglowed-browser"]
                capture("search-result", 2)
                return
            keys(*"reload", "Return")
            capture("quicklinks-reload", 1, "browser", "window")
            keys(*(["BackSpace"] * len("reload")), *"share")
        copies = {
            "launcher": "¯\\_(ツ)_/¯",
            "share": "https://docs.rs",
            "dictionary": "adj. Lasting for a very short time; transitory.",
        }
        if phase in copies:
            if phase == "dictionary":
                capture(phase, 1, "short", "time")
            else:
                capture(phase, 1)
            keys("Return")
            wait("copied", lambda: b".set_selection(" in log.read_bytes(), True)
            # Paste into a different Wayland client, not GPUI's own cached selection.
            pasted = Path(runtime) / "pasted"
            start(f"{phase}-paste", "foot", "-a", "smoke-paste", "-o", "csd.preferred=none",
                  "sh", "-c", 'stty raw -echo && exec cat > "$1"', "sh", pasted)
            wait("paste-ready", lambda: pasted.exists() and b".selection(wl_data_offer" in
                 (OUT / f"{phase}-paste.log").read_bytes(), True)
            keys("ctrl+shift+v")
            wait("pasted", pasted.read_bytes, copies[phase].encode())
            return

        # Settings must come forward on its own, not because the test raised it.
        capture("desktop-settings", 1)
        ipc("focus_window", id=1)
        capture("desktop", 0)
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
    for phase in ("layout", "desktop", "launcher", "exact", "dictionary", "browser", "share", "search", "capture", "terminal"):
        with tempfile.TemporaryDirectory(dir="/tmp") as runtime, ExitStack() as cleanup:
            try:
                smoke(phase, runtime, cleanup)
            except Exception:
                subprocess.run(["import", "-silent", "-window", "root", OUT / f"{phase}-failure.png"], timeout=4)
                raise

    # Defer static checks until both software renderers have stopped.
    desktop = screen_words("desktop")
    if len(desktop & {"workspace", "scratch", "shell", "inspector"}) < 3:
        raise RuntimeError(f"unreadable desktop pane titles: {sorted(desktop)}")
    browser = screen_words("browser", "23%")
    if not {"rendering", "not", "implemented"} <= browser:
        raise RuntimeError(f"missing Linux browser notice: {sorted(browser)}")
    commands = screen_words("browser-commands", "23%")
    if not {"switch", "tabs"} <= commands:
        raise RuntimeError(f"missing browser command picker: {sorted(commands)}")
    search = screen_words("search-result", "23%")
    if "duckduckgo" not in search:
        raise RuntimeError(f"Enter did not open the selected search engine: {sorted(search)}")

"""Publish two synthetic GDI windows from an isolated Windows desktop."""

import argparse
import ctypes
from ctypes import wintypes as w
import importlib.util
import json
import math
import mmap
import os
from pathlib import Path
import queue
import re
import struct
import sys
import threading
import time
import uuid

from producer import DesktopPublisher, IncompleteFrameError


WIDTH, HEIGHT = 800, 450
MAIN_RECT = (32, 32, 648, 376)
FRONT_RECT = (568, 310, 208, 116)
BACKGROUND = (21, 25, 35)
MAIN = (32, 54, 84)
FRONT = (22, 163, 148)
WM_QUIT = 0x0012


def load_probe():
    path = Path(__file__).resolve().parents[1] / "research" / "desktop-probe" / "probe.py"
    spec = importlib.util.spec_from_file_location("screencraft_desktop_probe", path)
    if spec is None or spec.loader is None:
        raise RuntimeError("Cannot load the local Win32 probe helpers")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def colorref(rgb):
    r, g, b = rgb
    return r | (g << 8) | (b << 16)


class FixturePainter:
    def __init__(self, probe, win):
        self.win = win
        self.counter = 0
        gdi = ctypes.WinDLL("gdi32", use_last_error=True)
        handle = w.HANDLE
        self.text_out = probe.api(gdi, "TextOutW", w.BOOL, w.HDC, ctypes.c_int,
                                  ctypes.c_int, w.LPCWSTR, ctypes.c_int)
        self.text_color = probe.api(gdi, "SetTextColor", w.DWORD, w.HDC, w.DWORD)
        self.background_mode = probe.api(gdi, "SetBkMode", ctypes.c_int, w.HDC, ctypes.c_int)
        self.create_font = probe.api(
            gdi, "CreateFontW", handle,
            ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int,
            w.DWORD, w.DWORD, w.DWORD, w.DWORD, w.DWORD, w.DWORD, w.DWORD, w.DWORD,
            w.LPCWSTR,
        )
        self.fonts = {}
        try:
            for key, size, weight in (("title", 24, 700), ("label", 15, 600), ("body", 15, 400),
                                      ("counter", 26, 700), ("front", 19, 700)):
                font = self.create_font(-size, 0, 0, 0, weight, 0, 0, 0, 1, 0, 0, 4, 0, "Segoe UI")
                if not font:
                    raise ctypes.WinError(ctypes.get_last_error())
                self.fonts[key] = font
        except BaseException:
            self.close()
            raise

    def fill(self, dc, left, top, right, bottom, rgb):
        brush = self.win.create_brush(colorref(rgb))
        if not brush:
            raise ctypes.WinError(ctypes.get_last_error())
        try:
            self.win.fill_rect(dc, ctypes.byref(w.RECT(left, top, right, bottom)), brush)
        finally:
            self.win.delete_object(brush)

    def text(self, dc, x, y, value, font="body", rgb=(220, 232, 247)):
        old = self.win.select_object(dc, self.fonts[font])
        self.background_mode(dc, 1)  # TRANSPARENT
        self.text_color(dc, colorref(rgb))
        try:
            self.text_out(dc, x, y, value, len(value))
        finally:
            if old:
                self.win.select_object(dc, old)

    def panel(self, dc):
        width, height = MAIN_RECT[2:]
        self.fill(dc, 0, 0, width, height, MAIN)
        self.fill(dc, 0, 0, width, 44, (26, 43, 68))
        self.fill(dc, 0, 43, width, 44, (75, 110, 150))
        self.text(dc, 24, 8, "ScreenCraft", "title", (246, 249, 253))
        self.text(dc, 402, 14, "PRIVATE DESKTOP  /  DEMO", "label", (170, 197, 226))
        self.text(dc, 24, 58, "Synthetic live workspace", "body")
        self.text(dc, 52, 80, "FRAME COUNTER", "label", (173, 198, 226))
        # This swatch contains desktop pixel (100,150), with a known changing R channel.
        self.fill(dc, 52, 100, 260, 134, (self.counter, 90, 160))
        self.text(dc, 278, 99, f"{self.counter:03}", "counter", (246, 249, 253))
        self.fill(dc, 52, 144, 300, 149, (19, 32, 50))
        self.fill(dc, 52, 144, 52 + self.counter * 248 // 255, 149, (103, 191, 255))
        self.text(dc, 24, 173, "COMPOSITION LAYERS", "label", (173, 198, 226))
        for x, label, detail, accent in (
            (24, "SOURCE", "GDI paint", (103, 191, 255)),
            (224, "CANVAS", "800 x 450", (196, 171, 255)),
            (424, "OUTPUT", "Local BGRA", (81, 206, 180)),
        ):
            self.fill(dc, x, 197, x + 184, 273, (42, 67, 100))
            self.fill(dc, x, 197, x + 184, 200, accent)
            self.text(dc, x + 14, 211, label, "label", (178, 204, 233))
            self.text(dc, x + 14, 236, detail, "body", (243, 250, 255))
        self.fill(dc, 24, 297, 624, 298, (66, 94, 128))
        self.text(dc, 24, 316, "Synthetic pixels only  |  private, non-input desktop", "body",
                  (167, 193, 221))

    def foreground(self, dc):
        width, height = FRONT_RECT[2:]
        self.fill(dc, 0, 0, width, height, FRONT)
        self.fill(dc, 0, 0, 5, height, (13, 118, 108))
        self.text(dc, 16, 10, "Foreground layer", "front", (246, 255, 253))
        # Sample points (600,350) and (730,350) lie in the unadorned middle band.
        self.fill(dc, 16, 62, width - 16, 63, (104, 221, 207))
        self.text(dc, 16, 75, "Overlaps the main panel", "body", (226, 255, 250))
        self.text(dc, 16, 94, "Window order: 02", "label", (212, 250, 245))

    def close(self):
        for font in self.fonts.values():
            self.win.delete_object(font)
        self.fonts.clear()


def pixel(reader, x, y, image_start=64):
    offset = image_start + (y * WIDTH + x) * 4
    b, g, r, a = reader[offset:offset + 4]
    return r, g, b, a


def verify_landmarks(reader, image_start):
    for (x, y), rgb in (
        ((4, 4), BACKGROUND), ((50, 90), MAIN),
        ((600, 350), FRONT), ((730, 350), FRONT),
    ):
        actual = pixel(reader, x, y, image_start)
        if actual != (*rgb, 255):
            raise RuntimeError(f"Fixture pixel mismatch at ({x},{y}): {actual}")
    counter = pixel(reader, 100, 150, image_start)
    if counter[1:] != (90, 160, 255):
        raise RuntimeError(f"Fixture counter swatch mismatch: {counter}")
    return counter[0]


def verify_picture(reader, expected_sequence):
    header = struct.unpack_from("<8sIIIIQQI", reader)
    if header[:5] != (b"SCPRIV01", WIDTH, HEIGHT, WIDTH * 4, os.getpid()):
        raise RuntimeError("Published frame header does not match the fixture")
    if header[5] != expected_sequence or header[7] != 1:
        raise RuntimeError("Published frame is inactive or its sequence is not sequential")
    return verify_landmarks(reader, 64)


def fixture(probe, desktop, seconds, fps):
    win = probe.Win32()
    initial_input = win.input_name()
    if not probe.is_probe_desktop(desktop) or win.thread_desktop_name() != desktop or initial_input == desktop:
        raise RuntimeError("Fixture must start on its own newly created non-input desktop")
    ui_tid = win.get_thread_id()
    user = ctypes.WinDLL("user32", use_last_error=True)
    post_thread_message = probe.api(user, "PostThreadMessageW", w.BOOL, w.DWORD, w.UINT, w.WPARAM, w.LPARAM)
    destroy_window = probe.api(user, "DestroyWindow", w.BOOL, w.HWND)
    kill_timer = probe.api(user, "KillTimer", w.BOOL, w.HWND, ctypes.c_size_t)
    painter = FixturePainter(probe, win)
    callbacks = []
    windows = []
    writer = None
    stopped = threading.Event()
    summary = {"frames": 0, "rejected_frames": 0, "distinct_counters": 0, "pixel_checks_passed": False}

    def make_window(label, rect, paint, animated):
        @probe.WNDPROC
        def wndproc(hwnd, msg, wp, lp):
            if msg == probe.WM_TIMER and animated:
                painter.counter = (painter.counter + 1) & 255
                win.invalidate(hwnd, None, False)
                win.update_window(hwnd)
                return 0
            if msg == probe.WM_PAINT:
                ps = probe.PAINTSTRUCT()
                dc = win.begin_paint(hwnd, ctypes.byref(ps))
                try:
                    paint(dc)
                    # The window's UI thread owns its GDI batch. Flush there before
                    # returning from WM_PAINT so PrintWindow cannot see partial painting.
                    win.gdi_flush()
                finally:
                    win.end_paint(hwnd, ctypes.byref(ps))
                return 0
            if msg == probe.WM_ERASEBKGND:
                return 1
            # Standard default window printing; no custom WM_PRINT/WM_PRINTCLIENT handler.
            return win.def_window_proc(hwnd, msg, wp, lp)

        callbacks.append(wndproc)
        name = desktop + label
        instance = win.get_module(None)
        cls = probe.WNDCLASS()
        cls.lpfnWndProc = ctypes.cast(wndproc, ctypes.c_void_p).value
        cls.hInstance = instance
        cls.lpszClassName = name
        if not win.register_class(ctypes.byref(cls)):
            raise ctypes.WinError(ctypes.get_last_error())
        hwnd = win.create_window(0, name, label, 0x90000000, *rect, None, None, instance, None)
        if not hwnd:
            raise ctypes.WinError(ctypes.get_last_error())
        windows.append(hwnd)
        win.update_window(hwnd)
        return hwnd

    def publish():
        counters = set()
        announced = False
        rejected_in_a_row = 0
        rejection_reason = None

        def validate(pixels):
            nonlocal rejection_reason
            try:
                verify_landmarks(pixels, 0)
                return True
            except RuntimeError as exc:
                rejection_reason = str(exc)
                return False

        try:
            # The writer thread is separate from the window and its message loop.
            with DesktopPublisher(WIDTH, HEIGHT) as publisher:
                name = "Local\\ScreenCraft.Desktop." + publisher.code
                with mmap.mmap(-1, 64 + WIDTH * HEIGHT * 4, tagname=name, access=mmap.ACCESS_READ) as reader:
                    start = None
                    interval = 1.0 / fps
                    next_attempt = time.monotonic()
                    while not stopped.is_set():
                        if stopped.wait(max(0.0, next_attempt - time.monotonic())):
                            break
                        attempt_started = time.monotonic()
                        if start is not None and attempt_started - start >= seconds:
                            break
                        rejection_reason = None
                        try:
                            if publisher.publish_windows(windows, validate=validate) != 2:
                                raise RuntimeError("Both test windows must have been composed")
                        except IncompleteFrameError as exc:
                            summary["rejected_frames"] += 1
                            rejected_in_a_row += 1
                            if rejected_in_a_row >= 5:
                                raise RuntimeError(
                                    f"Five consecutive incomplete frames: {rejection_reason or exc}"
                                ) from exc
                        else:
                            rejected_in_a_row = 0
                            summary["frames"] += 1
                            # Same writer thread, no intervening publisher write. Read using
                            # the SDK mutex as the external reader would.
                            with publisher._locked():
                                counters.add(verify_picture(reader, summary["frames"]))
                            if not announced:
                                print(publisher.code, flush=True)
                                announced = True
                                start = time.monotonic()
                        next_attempt += interval
                        now = time.monotonic()
                        if next_attempt <= now or now - attempt_started >= interval:
                            # Drop overdue slots after a slow/delayed render. Leave at least
                            # half an interval before trying again, while on-time attempts
                            # retain the nominal cadence.
                            earliest = now + interval * 0.5
                            missed = math.ceil((earliest - next_attempt) / interval)
                            next_attempt += missed * interval
                summary["pixel_checks_passed"] = len(counters) > 1
                if not summary["pixel_checks_passed"]:
                    raise RuntimeError("No dynamic counter change was captured")
        except Exception as exc:
            summary["error"] = str(exc)
        finally:
            summary["distinct_counters"] = len(counters)
            stopped.set()
            post_thread_message(ui_tid, WM_QUIT, 0, 0)

    try:
        main = make_window("Main", MAIN_RECT, painter.panel, True)
        make_window("Foreground", FRONT_RECT, painter.foreground, False)
        if not win.set_timer(main, 1, 33, None):
            raise ctypes.WinError(ctypes.get_last_error())
        writer = threading.Thread(target=publish, name="ScreenCraft synthetic publisher")
        writer.start()
        message = w.MSG()
        while win.get_message(ctypes.byref(message), None, 0, 0) > 0:
            win.translate_message(ctypes.byref(message))
            win.dispatch_message(ctypes.byref(message))
    finally:
        stopped.set()
        if writer is not None:
            writer.join(timeout=3)
            if writer.is_alive():
                summary["error"] = "Publisher did not stop in time"
        if windows:
            kill_timer(windows[0], 1)
        for hwnd in reversed(windows):
            destroy_window(hwnd)
        painter.close()
        summary["input_desktop_unchanged"] = win.input_name() == initial_input
    print(json.dumps(summary), flush=True)
    return 1 if "error" in summary else 0


def controller(probe, seconds, fps):
    win = probe.Win32()
    station = win.object_name(win.get_station())
    original_thread = win.thread_desktop_name()
    original_input = win.input_name()
    desktop_name = "ScreenCraftProbe-" + uuid.uuid4().hex
    desktop = win.create_desktop(desktop_name, None, None, 0,
                                 probe.DESKTOP_CREATEWINDOW | probe.DESKTOP_READOBJECTS |
                                 probe.DESKTOP_WRITEOBJECTS, None)
    if not desktop:
        raise ctypes.WinError(ctypes.get_last_error())
    child = None
    reader = None
    result = {"frames": 0, "rejected_frames": 0, "distinct_counters": 0,
              "input_desktop_unchanged": False, "desktop_handle_closed": False}
    responses = queue.Queue()
    try:
        if win.object_name(desktop) != desktop_name or desktop_name in (original_thread, original_input):
            raise RuntimeError("Private desktop identity could not be verified")
        executable = getattr(sys, "_base_executable", sys.executable)
        command = [executable, "-B", "-u", str(Path(__file__).resolve()), "--worker", desktop_name,
                   "--seconds", str(seconds), "--fps", str(fps)]
        child = probe.Child(win, command, station, desktop_name)

        def collect():
            for line in child.stdout:
                responses.put(line.rstrip("\r\n"))

        reader = threading.Thread(target=collect, daemon=True)
        reader.start()
        deadline = time.monotonic() + 10
        first = None
        while first is None and time.monotonic() < deadline:
            try:
                first = responses.get(timeout=0.1)
            except queue.Empty:
                if child.wait(0) is not None and not reader.is_alive():
                    break
        if first is None:
            raise RuntimeError("Fixture did not publish a valid first frame")
        if re.fullmatch(r"[0-9a-f]{32}", first):
            if win.input_name() != original_input:
                raise RuntimeError("Input desktop changed during fixture startup")
            print(first, flush=True)
        else:
            try:
                failed = json.loads(first)
            except json.JSONDecodeError:
                raise RuntimeError("Fixture failed before publishing a valid frame") from None
            if isinstance(failed, dict):
                result.update(failed)
            raise RuntimeError(result.get("error", "Fixture did not publish a valid first frame"))
        deadline = time.monotonic() + seconds + 8
        exit_code = None
        while exit_code is None and time.monotonic() < deadline:
            exit_code = child.wait(0.2)
        if exit_code is None:
            raise TimeoutError("Fixture exceeded its publishing deadline")
        reader.join(timeout=2)
        reports = []
        while not responses.empty():
            reports.append(responses.get_nowait())
        if not reports:
            raise RuntimeError("Fixture did not return its final summary")
        try:
            report = json.loads(reports[-1])
        except json.JSONDecodeError:
            raise RuntimeError("Fixture did not return a valid final summary") from None
        result.update(report)
        if exit_code:
            result.setdefault("error", f"Fixture exited with status {exit_code}")
    except KeyboardInterrupt:
        result["error"] = "Interrupted"
    except Exception as exc:
        result["error"] = str(exc)
    finally:
        try:
            if child is not None:
                child.close()
            if reader is not None:
                reader.join(timeout=2)
        except Exception as exc:
            result["cleanup_error"] = str(exc)
        result["desktop_handle_closed"] = bool(win.close_desktop(desktop))
        result["input_desktop_unchanged"] = (
            win.input_name() == original_input and win.thread_desktop_name() == original_thread
            and result.get("input_desktop_unchanged", True)
        )
    print(json.dumps(result), flush=True)
    return 1 if ("error" in result or "cleanup_error" in result or not result["desktop_handle_closed"]
                 or not result["input_desktop_unchanged"]) else 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--seconds", type=float, default=90, help="publishing duration (3–300)")
    parser.add_argument("--fps", type=int, default=30, help="publishing frames per second (1–60)")
    parser.add_argument("--worker", help=argparse.SUPPRESS)
    args = parser.parse_args()
    if os.name != "nt":
        parser.error("this demo requires Windows")
    if not 3 <= args.seconds <= 300 or not 1 <= args.fps <= 60:
        parser.error("seconds must be 3–300 and fps must be 1–60")
    try:
        probe = load_probe()
        if args.worker:
            return fixture(probe, args.worker, args.seconds, args.fps)
        return controller(probe, args.seconds, args.fps)
    except Exception as exc:
        print(json.dumps({"frames": 0, "rejected_frames": 0, "distinct_counters": 0,
                          "input_desktop_unchanged": False,
                          "desktop_handle_closed": False, "error": str(exc)}), flush=True)
        return 1


if __name__ == "__main__":
    sys.exit(main())

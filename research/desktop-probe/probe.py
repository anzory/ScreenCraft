"""Isolated Win32 desktop / PrintWindow experiment. Run only on Windows."""

import argparse
import ctypes
from ctypes import wintypes as w
import json
import os
import queue
import subprocess
import sys
import threading
import time
import uuid


WIDTH, HEIGHT = 320, 180
SENTINEL = (51, 102, 153)  # R, G, B
TIMER_MS = 16
DESKTOP_READOBJECTS = 0x0001
DESKTOP_CREATEWINDOW = 0x0002
DESKTOP_WRITEOBJECTS = 0x0080
WM_PAINT, WM_TIMER, WM_PRINT, WM_PRINTCLIENT = 0x000F, 0x0113, 0x0317, 0x0318
WM_ERASEBKGND = 0x0014
PW_CLIENTONLY = 1
UOI_NAME = 2
LRESULT = ctypes.c_ssize_t
WNDPROC = ctypes.WINFUNCTYPE(LRESULT, w.HWND, w.UINT, w.WPARAM, w.LPARAM) if os.name == "nt" else None


class WNDCLASS(ctypes.Structure):
    _fields_ = [
        ("style", w.UINT), ("lpfnWndProc", ctypes.c_void_p),
        ("cbClsExtra", ctypes.c_int), ("cbWndExtra", ctypes.c_int),
        ("hInstance", w.HANDLE), ("hIcon", w.HANDLE), ("hCursor", w.HANDLE),
        ("hbrBackground", w.HANDLE), ("lpszMenuName", w.LPCWSTR),
        ("lpszClassName", w.LPCWSTR),
    ]


class PAINTSTRUCT(ctypes.Structure):
    _fields_ = [
        ("hdc", w.HDC), ("fErase", w.BOOL), ("rcPaint", w.RECT),
        ("fRestore", w.BOOL), ("fIncUpdate", w.BOOL),
        ("rgbReserved", ctypes.c_ubyte * 32),
    ]


class BITMAPINFOHEADER(ctypes.Structure):
    _fields_ = [
        ("biSize", w.DWORD), ("biWidth", w.LONG), ("biHeight", w.LONG),
        ("biPlanes", w.WORD), ("biBitCount", w.WORD),
        ("biCompression", w.DWORD), ("biSizeImage", w.DWORD),
        ("biXPelsPerMeter", w.LONG), ("biYPelsPerMeter", w.LONG),
        ("biClrUsed", w.DWORD), ("biClrImportant", w.DWORD),
    ]


class SECURITY_ATTRIBUTES(ctypes.Structure):
    _fields_ = [
        ("nLength", w.DWORD), ("lpSecurityDescriptor", ctypes.c_void_p),
        ("bInheritHandle", w.BOOL),
    ]


class STARTUPINFO(ctypes.Structure):
    _fields_ = [
        ("cb", w.DWORD), ("lpReserved", w.LPWSTR), ("lpDesktop", w.LPWSTR),
        ("lpTitle", w.LPWSTR), ("dwX", w.DWORD), ("dwY", w.DWORD),
        ("dwXSize", w.DWORD), ("dwYSize", w.DWORD),
        ("dwXCountChars", w.DWORD), ("dwYCountChars", w.DWORD),
        ("dwFillAttribute", w.DWORD), ("dwFlags", w.DWORD),
        ("wShowWindow", w.WORD), ("cbReserved2", w.WORD),
        ("lpReserved2", ctypes.c_void_p), ("hStdInput", w.HANDLE),
        ("hStdOutput", w.HANDLE), ("hStdError", w.HANDLE),
    ]


class PROCESS_INFORMATION(ctypes.Structure):
    _fields_ = [
        ("hProcess", w.HANDLE), ("hThread", w.HANDLE),
        ("dwProcessId", w.DWORD), ("dwThreadId", w.DWORD),
    ]


def api(lib, name, result, *args):
    fn = getattr(lib, name)
    fn.restype = result
    fn.argtypes = args
    return fn


class Win32:
    def __init__(self):
        user = ctypes.WinDLL("user32", use_last_error=True)
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        gdi = ctypes.WinDLL("gdi32", use_last_error=True)
        handle, void = w.HANDLE, ctypes.c_void_p
        self.create_desktop = api(user, "CreateDesktopW", handle, w.LPCWSTR, w.LPCWSTR, void, w.DWORD, w.DWORD, void)
        self.close_desktop = api(user, "CloseDesktop", w.BOOL, handle)
        self.get_station = api(user, "GetProcessWindowStation", handle)
        self.get_thread_desktop = api(user, "GetThreadDesktop", handle, w.DWORD)
        self.get_thread_id = api(kernel, "GetCurrentThreadId", w.DWORD)
        self.open_input = api(user, "OpenInputDesktop", handle, w.DWORD, w.BOOL, w.DWORD)
        self.get_object_info = api(user, "GetUserObjectInformationW", w.BOOL, handle, ctypes.c_int, void, w.DWORD, ctypes.POINTER(w.DWORD))
        self.get_window_pid = api(user, "GetWindowThreadProcessId", w.DWORD, w.HWND, ctypes.POINTER(w.DWORD))
        self.get_window_text = api(user, "GetWindowTextW", ctypes.c_int, w.HWND, w.LPWSTR, ctypes.c_int)
        self.get_module = api(kernel, "GetModuleHandleW", handle, w.LPCWSTR)
        self.register_class = api(user, "RegisterClassW", w.WORD, ctypes.POINTER(WNDCLASS))
        self.create_window = api(user, "CreateWindowExW", w.HWND, w.DWORD, w.LPCWSTR, w.LPCWSTR, w.DWORD, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int, w.HWND, handle, handle, void)
        self.def_window_proc = api(user, "DefWindowProcW", LRESULT, w.HWND, w.UINT, w.WPARAM, w.LPARAM)
        self.get_message = api(user, "GetMessageW", ctypes.c_int, ctypes.POINTER(w.MSG), w.HWND, w.UINT, w.UINT)
        self.translate_message = api(user, "TranslateMessage", w.BOOL, ctypes.POINTER(w.MSG))
        self.dispatch_message = api(user, "DispatchMessageW", LRESULT, ctypes.POINTER(w.MSG))
        self.set_timer = api(user, "SetTimer", ctypes.c_size_t, w.HWND, ctypes.c_size_t, w.UINT, void)
        self.invalidate = api(user, "InvalidateRect", w.BOOL, w.HWND, ctypes.POINTER(w.RECT), w.BOOL)
        self.update_window = api(user, "UpdateWindow", w.BOOL, w.HWND)
        self.begin_paint = api(user, "BeginPaint", w.HDC, w.HWND, ctypes.POINTER(PAINTSTRUCT))
        self.end_paint = api(user, "EndPaint", w.BOOL, w.HWND, ctypes.POINTER(PAINTSTRUCT))
        self.fill_rect = api(user, "FillRect", ctypes.c_int, w.HDC, ctypes.POINTER(w.RECT), handle)
        self.create_brush = api(gdi, "CreateSolidBrush", handle, w.DWORD)
        self.delete_object = api(gdi, "DeleteObject", w.BOOL, handle)
        self.create_dc = api(gdi, "CreateCompatibleDC", w.HDC, w.HDC)
        self.delete_dc = api(gdi, "DeleteDC", w.BOOL, w.HDC)
        self.create_dib = api(gdi, "CreateDIBSection", handle, w.HDC, ctypes.POINTER(BITMAPINFOHEADER), w.UINT, ctypes.POINTER(void), handle, w.DWORD)
        self.select_object = api(gdi, "SelectObject", handle, w.HDC, handle)
        self.print_window = api(user, "PrintWindow", w.BOOL, w.HWND, w.HDC, w.UINT)
        self.desktop_window = api(user, "GetDesktopWindow", w.HWND)
        self.get_dc = api(user, "GetDC", w.HDC, w.HWND)
        self.release_dc = api(user, "ReleaseDC", ctypes.c_int, w.HWND, w.HDC)
        self.get_pixel = api(gdi, "GetPixel", w.DWORD, w.HDC, ctypes.c_int, ctypes.c_int)
        self.gdi_flush = api(gdi, "GdiFlush", w.BOOL)
        self.create_pipe = api(kernel, "CreatePipe", w.BOOL, ctypes.POINTER(handle), ctypes.POINTER(handle), ctypes.POINTER(SECURITY_ATTRIBUTES), w.DWORD)
        self.set_handle_information = api(kernel, "SetHandleInformation", w.BOOL, handle, w.DWORD, w.DWORD)
        self.close_handle = api(kernel, "CloseHandle", w.BOOL, handle)
        self.create_process = api(kernel, "CreateProcessW", w.BOOL, w.LPCWSTR, w.LPWSTR, void, void, w.BOOL, w.DWORD, void, w.LPCWSTR, ctypes.POINTER(STARTUPINFO), ctypes.POINTER(PROCESS_INFORMATION))
        self.wait_process = api(kernel, "WaitForSingleObject", w.DWORD, handle, w.DWORD)
        self.get_exit_code = api(kernel, "GetExitCodeProcess", w.BOOL, handle, ctypes.POINTER(w.DWORD))
        self.terminate_process = api(kernel, "TerminateProcess", w.BOOL, handle, w.UINT)

    def object_name(self, handle):
        if not handle:
            raise ctypes.WinError(ctypes.get_last_error())
        size = w.DWORD()
        self.get_object_info(handle, UOI_NAME, None, 0, ctypes.byref(size))
        if not size.value:
            raise ctypes.WinError(ctypes.get_last_error())
        name = ctypes.create_unicode_buffer(size.value // ctypes.sizeof(ctypes.c_wchar))
        if not self.get_object_info(handle, UOI_NAME, name, size, ctypes.byref(size)):
            raise ctypes.WinError(ctypes.get_last_error())
        return name.value

    def thread_desktop_name(self, tid=None):
        return self.object_name(self.get_thread_desktop(tid or self.get_thread_id()))

    def input_name(self):
        handle = self.open_input(0, False, DESKTOP_READOBJECTS)
        if not handle:
            raise ctypes.WinError(ctypes.get_last_error())
        try:
            return self.object_name(handle)
        finally:
            self.close_desktop(handle)


def colorref(rgb):
    r, g, b = rgb
    return r | (g << 8) | (b << 16)


def decode_sequence(rgb):
    r, g, b = rgb
    return r | (g << 8) | (b << 16)


def is_probe_desktop(name):
    prefix = "ScreenCraftProbe-"
    if not name or not name.startswith(prefix):
        return False
    suffix = name[len(prefix):]
    return len(suffix) == 32 and all(ch in "0123456789abcdef" for ch in suffix)


def fixture(args):
    win = Win32()
    if not is_probe_desktop(args.desktop) or win.thread_desktop_name() != args.desktop or win.input_name() == args.desktop:
        raise RuntimeError("Fixture was not started on its dedicated desktop")
    sequence = 1

    def fill(hdc, rect, rgb):
        brush = win.create_brush(colorref(rgb))
        if not brush:
            raise ctypes.WinError(ctypes.get_last_error())
        try:
            win.fill_rect(hdc, ctypes.byref(rect), brush)
        finally:
            win.delete_object(brush)

    def draw(hdc):
        fill(hdc, w.RECT(0, 0, WIDTH, HEIGHT), SENTINEL)
        rgb = (sequence & 255, (sequence >> 8) & 255, (sequence >> 16) & 255)
        fill(hdc, w.RECT(80, 40, 240, 140), rgb)

    @WNDPROC
    def wndproc(hwnd, msg, wp, lp):
        nonlocal sequence
        if msg == WM_TIMER:
            sequence = (sequence + 1) & 0xFFFFFF
            win.invalidate(hwnd, None, False)
            win.update_window(hwnd)
            return 0
        if not args.default_paint and msg in (WM_PRINT, WM_PRINTCLIENT):
            draw(wp)
            return 0
        if msg == WM_PAINT:
            paint = PAINTSTRUCT()
            dc = win.begin_paint(hwnd, ctypes.byref(paint))
            draw(dc)
            win.end_paint(hwnd, ctypes.byref(paint))
            return 0
        if msg == WM_ERASEBKGND:
            return 1
        return win.def_window_proc(hwnd, msg, wp, lp)

    instance = win.get_module(None)
    wc = WNDCLASS()
    wc.lpfnWndProc = ctypes.cast(wndproc, ctypes.c_void_p).value
    wc.hInstance = instance
    wc.lpszClassName = args.desktop
    if not win.register_class(ctypes.byref(wc)):
        raise ctypes.WinError(ctypes.get_last_error())
    # Borderless, exactly WIDTH x HEIGHT, visible only on the newly created desktop.
    hwnd = win.create_window(0, wc.lpszClassName, args.desktop, 0x90000000,
                             0, 0, WIDTH, HEIGHT, None, None, instance, None)
    if not hwnd or not win.set_timer(hwnd, 1, TIMER_MS, None):
        raise ctypes.WinError(ctypes.get_last_error())
    print(json.dumps({"hwnd": hwnd, "pid": os.getpid(),
                      "desktop": win.thread_desktop_name()}), flush=True)
    message = w.MSG()
    while win.get_message(ctypes.byref(message), None, 0, 0) > 0:
        win.translate_message(ctypes.byref(message))
        win.dispatch_message(ctypes.byref(message))


def capture(args):
    win = Win32()
    if not is_probe_desktop(args.desktop) or args.desktop == args.input_desktop:
        raise RuntimeError("The capture target must be an isolated probe desktop")
    caller_desktop = win.thread_desktop_name()
    if caller_desktop != args.caller_desktop:
        raise RuntimeError("Capture process started on an unexpected desktop")
    pid = w.DWORD()
    tid = win.get_window_pid(args.hwnd, ctypes.byref(pid))
    result = {
        "caller_desktop": caller_desktop,
        "fixture_desktop": args.desktop,
        "fixture_pid": args.pid,
        "identity_verified": bool(tid and pid.value == args.pid),
        "input_desktop_unchanged": win.input_name() == args.input_desktop,
        "samples": [],
    }
    if not result["identity_verified"]:
        result["error"] = "Could not verify the supplied fixture window identity"
        return result
    try:
        actual = win.thread_desktop_name(tid)
    except OSError as exc:
        result["error"] = f"Could not verify fixture desktop: {exc}"
        return result
    result["fixture_desktop_verified"] = actual == args.desktop
    if not result["fixture_desktop_verified"] or not result["input_desktop_unchanged"]:
        result["error"] = "Fixture desktop mismatch or input desktop changed"
        return result
    title = ctypes.create_unicode_buffer(128)
    if not win.get_window_text(args.hwnd, title, len(title)) or title.value != args.desktop:
        result["error"] = "Could not verify the supplied probe window title"
        return result
    dc = win.create_dc(None)
    if not dc:
        raise ctypes.WinError(ctypes.get_last_error())
    dib = old = None
    try:
        bmi = BITMAPINFOHEADER()
        bmi.biSize = ctypes.sizeof(bmi)
        bmi.biWidth, bmi.biHeight = WIDTH, -HEIGHT
        bmi.biPlanes, bmi.biBitCount = 1, 32
        pixels = ctypes.c_void_p()
        dib = win.create_dib(dc, ctypes.byref(bmi), 0, ctypes.byref(pixels), None, 0)
        if not dib or not pixels:
            raise ctypes.WinError(ctypes.get_last_error())
        old = win.select_object(dc, dib)
        if not old or old == ctypes.c_void_p(-1).value:
            raise ctypes.WinError(ctypes.get_last_error())
        buffer = (ctypes.c_ubyte * (WIDTH * HEIGHT * 4)).from_address(pixels.value)

        def rgb_at(x, y):
            i = (y * WIDTH + x) * 4
            return (buffer[i + 2], buffer[i + 1], buffer[i])

        def desktop_sentinels():
            # Only compare two fixed colors on our private desktop. No raw desktop
            # pixels leave this function, even when the OS returns an unrelated DC.
            if caller_desktop != args.desktop:
                return None
            window = win.desktop_window()
            screen = win.get_dc(window) if window else None
            if not screen:
                return "unavailable"
            try:
                pair = [win.get_pixel(screen, x, y) for x, y in ((10, 10), (310, 170))]
                if 0xFFFFFFFF in pair:
                    return "unavailable"
                return "match" if pair == [colorref(SENTINEL)] * 2 else "mismatch"
            finally:
                win.release_dc(window, screen)

        output = None
        if args.evidence:
            import av
            import numpy as np
            output = av.open(os.path.join(args.evidence, "fixture.mp4"), mode="w")
            video = output.add_stream("libx264", rate=args.fps)
            video.width, video.height, video.pix_fmt = WIDTH, HEIGHT, "yuv420p"
        start = time.perf_counter()
        interval = 1.0 / args.fps
        while time.perf_counter() - start < args.seconds:
            if win.input_name() != args.input_desktop:
                result["input_desktop_unchanged"] = False
                break
            current_pid = w.DWORD()
            if not win.get_window_pid(args.hwnd, ctypes.byref(current_pid)) or current_pid.value != args.pid:
                result["error"] = "Fixture window disappeared"
                break
            ctypes.memset(pixels, 0, len(buffer))
            before = time.perf_counter()
            ok = bool(win.print_window(args.hwnd, dc, PW_CLIENTONLY))
            win.gdi_flush()
            elapsed = time.perf_counter() - start
            valid = ok and rgb_at(10, 10) == SENTINEL and rgb_at(310, 170) == SENTINEL
            result["samples"].append({
                "elapsed_ms": round(elapsed * 1000, 3),
                "print_window_ms": round((time.perf_counter() - before) * 1000, 3),
                "success": ok, "fixture_pixels_valid": valid,
                "desktop_sentinels": desktop_sentinels(),
                "sequence": decode_sequence(rgb_at(160, 90)) if valid else None,
            })
            if valid and output:
                bgr = np.ctypeslib.as_array(buffer).reshape(HEIGHT, WIDTH, 4)[:, :, :3].copy()
                frame = av.VideoFrame.from_ndarray(bgr, format="bgr24")
                if len(result["samples"]) == 1:
                    png = av.CodecContext.create("png", "w")
                    png.width, png.height, png.pix_fmt = WIDTH, HEIGHT, "rgb24"
                    with open(os.path.join(args.evidence, "fixture.png"), "xb") as still:
                        for packet in png.encode(frame.reformat(format="rgb24")) + png.encode(None):
                            still.write(bytes(packet))
                for packet in video.encode(frame):
                    output.mux(packet)
            deadline = start + len(result["samples"]) * interval
            time.sleep(max(0.0, deadline - time.perf_counter()))
        elapsed = time.perf_counter() - start
        if output:
            for packet in video.encode(None):
                output.mux(packet)
            output.close()
        sequences = [s["sequence"] for s in result["samples"] if s["fixture_pixels_valid"]]
        result["elapsed_seconds"] = elapsed
        result["attempted_fps"] = len(result["samples"]) / elapsed
        result["valid_fps"] = len(sequences) / elapsed
        result["distinct_sequences"] = len(set(sequences))
        result["distinct_fps"] = len(set(sequences)) / elapsed
        result["dynamic_frames_verified"] = len(set(sequences)) >= 2
        result["input_desktop_unchanged"] &= win.input_name() == args.input_desktop
    finally:
        if old and old != ctypes.c_void_p(-1).value:
            win.select_object(dc, old)
        if dib:
            win.delete_object(dib)
        win.delete_dc(dc)
    return result


class Child:
    """CreateProcessW with an explicit startup desktop and a private output pipe."""

    def __init__(self, win, command, station, desktop):
        import msvcrt

        self.win = win
        self.process = None
        handles = []
        pipe_attrs = SECURITY_ATTRIBUTES(ctypes.sizeof(SECURITY_ATTRIBUTES), None, True)

        def pipe():
            read, write = w.HANDLE(), w.HANDLE()
            if not win.create_pipe(ctypes.byref(read), ctypes.byref(write), ctypes.byref(pipe_attrs), 0):
                raise ctypes.WinError(ctypes.get_last_error())
            handles.extend([read.value, write.value])
            return read.value, write.value

        try:
            stdout_read, stdout_write = pipe()
            stdin_read, stdin_write = pipe()
            for handle in (stdout_read, stdin_write):
                if not win.set_handle_information(handle, 1, 0):  # HANDLE_FLAG_INHERIT
                    raise ctypes.WinError(ctypes.get_last_error())
            startup = STARTUPINFO()
            startup.cb = ctypes.sizeof(startup)
            startup.lpDesktop = f"{station}\\{desktop}"
            startup.dwFlags = 0x100  # STARTF_USESTDHANDLES
            startup.hStdInput = stdin_read
            startup.hStdOutput = startup.hStdError = stdout_write
            info = PROCESS_INFORMATION()
            command_line = ctypes.create_unicode_buffer(subprocess.list2cmdline(command))
            if not win.create_process(command[0], command_line, None, None, True,
                                      0x08000000, None, None, ctypes.byref(startup), ctypes.byref(info)):
                raise ctypes.WinError(ctypes.get_last_error())
            self.process, self.pid = info.hProcess, info.dwProcessId
            win.close_handle(info.hThread)
            fd = msvcrt.open_osfhandle(stdout_read, os.O_RDONLY)
            handles.remove(stdout_read)
            self.stdout = os.fdopen(fd, "r", encoding="utf-8", errors="replace")
        except BaseException:
            if self.process:
                win.terminate_process(self.process, 1)
                win.wait_process(self.process, 5000)
                win.close_handle(self.process)
            raise
        finally:
            for handle in handles:
                win.close_handle(handle)

    def wait(self, seconds):
        result = self.win.wait_process(self.process, int(seconds * 1000))
        if result == 258:
            return None
        if result != 0:
            raise ctypes.WinError(ctypes.get_last_error())
        code = w.DWORD()
        if not self.win.get_exit_code(self.process, ctypes.byref(code)):
            raise ctypes.WinError(ctypes.get_last_error())
        return code.value

    def close(self):
        try:
            if self.wait(0) is None:
                self.win.terminate_process(self.process, 1)
                if self.wait(5) is None:
                    raise RuntimeError("Own probe child did not terminate")
        finally:
            self.win.close_handle(self.process)
            self.stdout.close()


def parent(args):
    win = Win32()
    station = win.object_name(win.get_station())
    original = win.thread_desktop_name()
    input_before = win.input_name()
    name = "ScreenCraftProbe-" + uuid.uuid4().hex
    desktop = win.create_desktop(name, None, None, 0,
                                 DESKTOP_CREATEWINDOW | DESKTOP_READOBJECTS | DESKTOP_WRITEOBJECTS, None)
    if not desktop:
        raise ctypes.WinError(ctypes.get_last_error())
    fixture_process = None
    result = {
        "desktop": name, "station": station, "original_thread_desktop": original,
        "original_input_desktop": input_before, "runs": {},
        "default_paint": args.default_paint,
    }
    script = os.path.abspath(__file__)
    # A Windows virtual environment uses a launcher whose PID differs from the actual
    # interpreter. Use the base interpreter directly so PID verification remains reliable.
    executable = getattr(sys, "_base_executable", sys.executable)
    try:
        if win.object_name(desktop) != name or name in (original, input_before):
            raise RuntimeError("New desktop identity was not verified")
        fixture_process = Child(
            win,
            [executable, "-u", script, "--worker", "fixture", "--desktop", name]
            + (["--default-paint"] if args.default_paint else []),
            station, name,
        )
        ready = queue.Queue(maxsize=1)
        threading.Thread(target=lambda: ready.put(fixture_process.stdout.readline()), daemon=True).start()
        try:
            line = ready.get(timeout=5)
        except queue.Empty:
            raise RuntimeError("Fixture startup exceeded five seconds") from None
        if not line:
            raise RuntimeError("Fixture exited before reporting its test window")
        identity = json.loads(line)
        if identity["pid"] != fixture_process.pid or identity["desktop"] != name:
            raise RuntimeError("Fixture process or desktop identity mismatch")
        if win.input_name() != input_before:
            raise RuntimeError("Input desktop changed during fixture startup")
        # Compare capture on the private desktop (positive control) with capture from the
        # original desktop. Neither child switches or changes the input desktop.
        for mode, caller in (("same_desktop", name), ("cross_desktop", original)):
            command = [
                executable, "-u", script, "--worker", "capture",
                "--desktop", name, "--caller-desktop", caller,
                "--input-desktop", input_before, "--hwnd", str(identity["hwnd"]),
                "--pid", str(identity["pid"]), "--seconds", str(args.seconds),
                "--fps", str(args.fps),
            ]
            if args.evidence and mode == "same_desktop":
                os.mkdir(args.evidence)
                command.extend(["--evidence", os.path.abspath(args.evidence)])
            child = Child(win, command, station, caller)
            response = queue.Queue(maxsize=1)
            reader = threading.Thread(target=lambda: response.put(child.stdout.read()), daemon=True)
            reader.start()
            try:
                exit_code = child.wait(args.seconds + 5)
                if exit_code is None:
                    result["runs"][mode] = {"timeout": True, "error": "Capture worker exceeded its deadline"}
                else:
                    raw = response.get(timeout=2)
                    if exit_code:
                        result["runs"][mode] = {"error": raw.strip(), "exit_code": exit_code}
                    else:
                        result["runs"][mode] = json.loads(raw)
            finally:
                child.close()
                reader.join(timeout=2)
            if win.input_name() != input_before:
                break
    except Exception as exc:
        result["error"] = str(exc)
    finally:
        try:
            if fixture_process is not None:
                fixture_process.close()
        except Exception as exc:
            result["cleanup_error"] = str(exc)
        result["desktop_handle_closed"] = bool(win.close_desktop(desktop))
        try:
            result["final_thread_desktop"] = win.thread_desktop_name()
            result["final_input_desktop"] = win.input_name()
        except OSError as exc:
            result["final_observation_error"] = str(exc)
        result["input_desktop_unchanged"] = (
            result.get("final_input_desktop") == input_before
            and result.get("final_thread_desktop") == original
            and all(run.get("input_desktop_unchanged", True) for run in result["runs"].values())
        )
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--seconds", type=float, default=3.0, help="sample duration per mode (1–30)")
    parser.add_argument("--fps", type=int, default=30, help="target PrintWindow requests per second (1–120)")
    parser.add_argument("--default-paint", action="store_true",
                        help="leave WM_PRINT and WM_PRINTCLIENT to DefWindowProc in the fixture")
    parser.add_argument("--evidence", help="write the verified fixture PNG and MP4 in a new directory (PyAV and NumPy)")
    parser.add_argument("--worker", choices=("fixture", "capture"), help=argparse.SUPPRESS)
    parser.add_argument("--desktop", help=argparse.SUPPRESS)
    parser.add_argument("--caller-desktop", help=argparse.SUPPRESS)
    parser.add_argument("--input-desktop", help=argparse.SUPPRESS)
    parser.add_argument("--hwnd", type=int, help=argparse.SUPPRESS)
    parser.add_argument("--pid", type=int, help=argparse.SUPPRESS)
    args = parser.parse_args()
    if os.name != "nt":
        parser.error("this experiment requires Windows")
    if not 1 <= args.seconds <= 30 or not 1 <= args.fps <= 120:
        parser.error("seconds must be 1–30 and fps must be 1–120")
    if args.worker == "fixture":
        fixture(args)
    else:
        result = capture(args) if args.worker == "capture" else parent(args)
        print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()

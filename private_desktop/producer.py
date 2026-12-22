"""Cooperative ScreenCraft source for a host running on its own private Win32 desktop.

Construct, publish and close DesktopPublisher on one dedicated writer thread, on the
same desktop as the host's UI threads. Supply only your own stable, explicitly
registered HWNDs (back-to-front order). No window discovery is performed. Keep the
windows alive for the duration of a publish: Win32 does not provide an atomic lifetime
pin between verifying a window's identity and PrintWindow.

PrintWindow is synchronous and may block indefinitely if a window's UI thread stops
pumping messages. This SDK does not interrupt that call. Some rendering technologies
do not support PrintWindow; a successful call with changed pixels is not a guarantee
that all window content was rendered correctly.
"""

import ctypes
from ctypes import wintypes as w
from contextlib import contextmanager
import mmap
import os
import struct
import uuid


_HEADER = struct.Struct("<8sIIIIQQI20x")
_MAGIC = b"SCPRIV01"
_MAX_PIXELS = 8_847_360
_MUTEX_TIMEOUT_MS = 500
_BACKGROUND = bytes((0x23, 0x19, 0x15, 0xFF))  # RGB #151923, stored as BGRA.
_UNPAINTED = bytes((0xBD, 0x2B, 0xE7, 0xA7))
_FORBIDDEN_DESKTOPS = {"default", "winlogon", "disconnect"}
_WAIT_OBJECT_0 = 0
_WAIT_ABANDONED = 0x80
_WAIT_TIMEOUT = 0x102
_ERROR_ALREADY_EXISTS = 183


class IncompleteFrameError(RuntimeError):
    """A window did not finish painting or the host rejected the composed pixels."""


def _validate_size(width, height):
    if any(type(n) is not int or n < 64 or n > 4096 or n % 2 for n in (width, height)):
        raise ValueError("Canvas dimensions must be even integers from 64 to 4096")
    if width * height > _MAX_PIXELS:
        raise ValueError("Canvas exceeds 8,847,360 pixels")


def _pack_header(width, height, pid, sequence, timestamp, active):
    return _HEADER.pack(_MAGIC, width, height, width * 4, pid, sequence, timestamp, active)


def _require_non_input_desktop(current, input_desktop):
    if (not current or not input_desktop
            or current.casefold() in _FORBIDDEN_DESKTOPS
            or current.casefold() == input_desktop.casefold()):
        raise PermissionError("Publisher requires its own non-input Win32 desktop")


def _clip(rect, width, height):
    """Intersection of desktop window rectangle and canvas; None for no overlap."""
    left, top, right, bottom = rect
    intersection = max(0, left), max(0, top), min(width, right), min(height, bottom)
    if intersection[0] >= intersection[2] or intersection[1] >= intersection[3]:
        return None
    return intersection


def _blit(canvas, canvas_width, rect, clipped, source):
    """Copy the visible part of one opaque top-down BGRA window onto the canvas."""
    left, top, right, bottom = rect
    source_stride = (right - left) * 4
    if len(source) != source_stride * (bottom - top):
        raise RuntimeError("Rendered window did not provide a complete BGRA buffer")
    x0, y0, x1, y1 = clipped
    row_bytes = (x1 - x0) * 4
    alpha = b"\xff" * (x1 - x0)
    for y in range(y0, y1):
        source_offset = (y - top) * source_stride + (x0 - left) * 4
        row = bytearray(source[source_offset:source_offset + row_bytes])
        # A returned success flag alone does not establish that the target painted.
        # Reject the visible region if any aligned pixel retains the prefill marker.
        offset = row.find(_UNPAINTED)
        while offset >= 0:
            if offset % 4 == 0:
                raise IncompleteFrameError("PrintWindow left unpainted pixels in the visible window")
            offset = row.find(_UNPAINTED, offset + 1)
        row[3::4] = alpha
        canvas_offset = (y * canvas_width + x0) * 4
        canvas[canvas_offset:canvas_offset + row_bytes] = row


def _hwnd_value(value):
    # ctypes HWNDs are returned as Python integers. Reject bools and arbitrary coercions.
    if (type(value) is not int or value <= 0
            or value > (1 << (ctypes.sizeof(ctypes.c_void_p) * 8)) - 1):
        raise ValueError("Registered HWND must be a nonzero native handle integer")
    return value


def _api(library, name, result, *args):
    function = getattr(library, name)
    function.restype = result
    function.argtypes = args
    return function


class _BitmapInfoHeader(ctypes.Structure):
    _fields_ = [
        ("biSize", w.DWORD), ("biWidth", w.LONG), ("biHeight", w.LONG),
        ("biPlanes", w.WORD), ("biBitCount", w.WORD), ("biCompression", w.DWORD),
        ("biSizeImage", w.DWORD), ("biXPelsPerMeter", w.LONG),
        ("biYPelsPerMeter", w.LONG), ("biClrUsed", w.DWORD), ("biClrImportant", w.DWORD),
    ]


class _Win32:
    def __init__(self):
        if os.name != "nt":
            raise OSError("Private desktop publishing requires Windows")
        user = ctypes.WinDLL("user32", use_last_error=True)
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        gdi = ctypes.WinDLL("gdi32", use_last_error=True)
        handle, void = w.HANDLE, ctypes.c_void_p
        self.get_thread_id = _api(kernel, "GetCurrentThreadId", w.DWORD)
        self.get_thread_desktop = _api(user, "GetThreadDesktop", handle, w.DWORD)
        self.open_input_desktop = _api(user, "OpenInputDesktop", handle, w.DWORD, w.BOOL, w.DWORD)
        self.close_desktop = _api(user, "CloseDesktop", w.BOOL, handle)
        self.get_object_info = _api(user, "GetUserObjectInformationW", w.BOOL, handle, ctypes.c_int,
                                    void, w.DWORD, ctypes.POINTER(w.DWORD))
        self.get_window_pid = _api(user, "GetWindowThreadProcessId", w.DWORD, w.HWND, ctypes.POINTER(w.DWORD))
        self.is_visible = _api(user, "IsWindowVisible", w.BOOL, w.HWND)
        self.is_minimized = _api(user, "IsIconic", w.BOOL, w.HWND)
        self.get_window_rect = _api(user, "GetWindowRect", w.BOOL, w.HWND, ctypes.POINTER(w.RECT))
        self.print_window = _api(user, "PrintWindow", w.BOOL, w.HWND, w.HDC, w.UINT)
        self.create_dc = _api(gdi, "CreateCompatibleDC", w.HDC, w.HDC)
        self.delete_dc = _api(gdi, "DeleteDC", w.BOOL, w.HDC)
        self.create_dib = _api(gdi, "CreateDIBSection", handle, w.HDC,
                               ctypes.POINTER(_BitmapInfoHeader), w.UINT, ctypes.POINTER(void), handle, w.DWORD)
        self.select_object = _api(gdi, "SelectObject", handle, w.HDC, handle)
        self.delete_object = _api(gdi, "DeleteObject", w.BOOL, handle)
        self.gdi_flush = _api(gdi, "GdiFlush", w.BOOL)
        self.create_mutex = _api(kernel, "CreateMutexW", handle, void, w.BOOL, w.LPCWSTR)
        self.wait_mutex = _api(kernel, "WaitForSingleObject", w.DWORD, handle, w.DWORD)
        self.release_mutex = _api(kernel, "ReleaseMutex", w.BOOL, handle)
        self.close_handle = _api(kernel, "CloseHandle", w.BOOL, handle)
        self.tick_count = _api(kernel, "GetTickCount64", ctypes.c_uint64)

    def object_name(self, handle):
        if not handle:
            raise ctypes.WinError(ctypes.get_last_error())
        size = w.DWORD()
        self.get_object_info(handle, 2, None, 0, ctypes.byref(size))  # UOI_NAME
        if not size.value:
            raise ctypes.WinError(ctypes.get_last_error())
        name = ctypes.create_unicode_buffer(size.value // ctypes.sizeof(ctypes.c_wchar))
        if not self.get_object_info(handle, 2, name, size, ctypes.byref(size)):
            raise ctypes.WinError(ctypes.get_last_error())
        return name.value

    def thread_desktop_name(self, tid):
        return self.object_name(self.get_thread_desktop(tid))

    def input_desktop_name(self):
        desktop = self.open_input_desktop(0, False, 0x0001)  # DESKTOP_READOBJECTS
        if not desktop:
            raise ctypes.WinError(ctypes.get_last_error())
        try:
            return self.object_name(desktop)
        finally:
            self.close_desktop(desktop)

    def window_identity(self, hwnd):
        pid = w.DWORD()
        tid = self.get_window_pid(hwnd, ctypes.byref(pid))
        return pid.value, tid

    def window_rect(self, hwnd):
        rect = w.RECT()
        if not self.get_window_rect(hwnd, ctypes.byref(rect)):
            raise ctypes.WinError(ctypes.get_last_error())
        return rect.left, rect.top, rect.right, rect.bottom

    def render(self, hwnd, width, height):
        """Print just a verified HWND to a memory DC; never read the desktop surface."""
        dc = self.create_dc(None)
        if not dc:
            raise ctypes.WinError(ctypes.get_last_error())
        dib = old = None
        invalid_object = ctypes.c_void_p(-1).value
        try:
            bmi = _BitmapInfoHeader()
            bmi.biSize = ctypes.sizeof(bmi)
            bmi.biWidth, bmi.biHeight = width, -height
            bmi.biPlanes, bmi.biBitCount = 1, 32
            pixels = ctypes.c_void_p()
            dib = self.create_dib(dc, ctypes.byref(bmi), 0, ctypes.byref(pixels), None, 0)
            if not dib or not pixels:
                raise ctypes.WinError(ctypes.get_last_error())
            old = self.select_object(dc, dib)
            if not old or old == invalid_object:
                raise ctypes.WinError(ctypes.get_last_error())
            count = width * height
            ctypes.memmove(pixels, _UNPAINTED * count, count * 4)
            if not self.print_window(hwnd, dc, 0):  # Full window, including nonclient area.
                raise IncompleteFrameError("PrintWindow failed for a registered window")
            self.gdi_flush()
            return ctypes.string_at(pixels, count * 4)
        finally:
            if old and old != invalid_object:
                self.select_object(dc, old)
            if dib:
                self.delete_object(dib)
            self.delete_dc(dc)


class DesktopPublisher:
    """Fixed-size, single-writer local frame source for an explicitly consenting host.

    Dimensions are even, 64–4096, with at most 8,847,360 pixels. The initial mapping
    is inactive with an opaque background. Each successful publish activates it
    and advances the sequence by one.
    Share .code only with the intended ScreenCraft reader.
    """

    def __init__(self, width, height):
        _validate_size(width, height)
        self.width, self.height = width, height
        self._size = width * height * 4
        self._api = _Win32()
        self._pid = os.getpid()
        self._tid = self._api.get_thread_id()
        self._desktop = self._api.thread_desktop_name(self._tid)
        _require_non_input_desktop(self._desktop, self._api.input_desktop_name())
        self.code = uuid.uuid4().hex
        self._name = "Local\\ScreenCraft.Desktop." + self.code
        self._mutex = None
        self._mapping = None
        self._sequence = 0
        self._closed = False
        try:
            ctypes.set_last_error(0)
            self._mutex = self._api.create_mutex(None, False, self._name + ".Mutex")
            error = ctypes.get_last_error()
            if not self._mutex:
                raise ctypes.WinError(error)
            if error == _ERROR_ALREADY_EXISTS:
                raise RuntimeError("Publisher capability name is already in use")
            self._mapping = mmap.mmap(-1, _HEADER.size + self._size, tagname=self._name,
                                      access=mmap.ACCESS_WRITE)
            with self._locked():
                self._check_desktop()
                self._mapping[_HEADER.size:] = _BACKGROUND * (width * height)
                self._mapping[:_HEADER.size] = _pack_header(
                    width, height, self._pid, 0, self._api.tick_count(), 0)
        except BaseException:
            self._release_handles()
            raise

    def __enter__(self):
        self._check_writer()
        return self

    def __exit__(self, exc_type, exc, traceback):
        self.close()

    def _check_writer(self):
        if self._closed:
            raise RuntimeError("DesktopPublisher is closed")
        if self._api.get_thread_id() != self._tid or os.getpid() != self._pid:
            raise RuntimeError("DesktopPublisher must be used by its creating writer thread")

    def _check_desktop(self):
        self._check_writer()
        current = self._api.thread_desktop_name(self._tid)
        _require_non_input_desktop(current, self._api.input_desktop_name())
        if current.casefold() != self._desktop.casefold():
            raise PermissionError("Publisher thread left its original desktop")

    def _window_thread(self, hwnd):
        pid, tid = self._api.window_identity(hwnd)
        if not tid or pid != self._pid:
            raise PermissionError("Registered HWND is invalid or does not belong to the publisher")
        if tid == self._tid:
            raise ValueError("Registered HWND must be on a different host UI thread")
        if self._api.thread_desktop_name(tid).casefold() != self._desktop.casefold():
            raise PermissionError("Registered HWND is on a different desktop")
        return tid

    @contextmanager
    def _locked(self):
        status = self._api.wait_mutex(self._mutex, _MUTEX_TIMEOUT_MS)
        if status == _WAIT_TIMEOUT:
            raise TimeoutError("DesktopPublisher mutex wait timed out")
        if status not in (_WAIT_OBJECT_0, _WAIT_ABANDONED):
            raise ctypes.WinError(ctypes.get_last_error())
        try:
            yield
        finally:
            if not self._api.release_mutex(self._mutex):
                raise ctypes.WinError(ctypes.get_last_error())

    def _commit(self, pixels):
        self._check_desktop()
        sequence = self._sequence + 1
        if sequence > 0xFFFFFFFFFFFFFFFF:
            raise OverflowError("DesktopPublisher sequence exhausted")
        with self._locked():
            # Reassess after any mutex wait, immediately before publishing.
            self._check_desktop()
            timestamp = self._api.tick_count()
            self._mapping[_HEADER.size:] = pixels
            self._mapping[:_HEADER.size] = _pack_header(
                self.width, self.height, self._pid, sequence, timestamp, 1)
            self._sequence = sequence

    def publish_bgra(self, pixels):
        """Publish the host's already composed, tightly packed top-down BGRA bytes."""
        self._check_desktop()
        if type(pixels) is not bytes or len(pixels) != self._size:
            raise ValueError("Expected exactly width * height * 4 BGRA bytes")
        # The published image is opaque regardless of the host renderer's alpha convention.
        if pixels[3::4] != b"\xff" * (self.width * self.height):
            opaque = bytearray(pixels)
            opaque[3::4] = b"\xff" * (self.width * self.height)
            pixels = opaque
        self._commit(pixels)

    def publish_windows(self, hwnds, *, validate=None):
        """Compose own windows supplied back-to-front, returning the number painted.

        Hidden, minimized and fully clipped windows are ignored. Oversized source windows
        (more than 8,847,360 pixels), failed renders and visible unpainted regions are errors.
        The optional validator receives immutable, fully composed BGRA bytes before commit.
        A false result raises IncompleteFrameError. A failed composition or validation leaves
        the previously published picture and sequence intact.
        """
        self._check_desktop()
        if type(hwnds) is not list:
            raise TypeError("Pass a list of explicitly registered HWND integers")
        if validate is not None and not callable(validate):
            raise TypeError("validate must be a callable or None")
        handles = [_hwnd_value(hwnd) for hwnd in hwnds]
        if len(set(handles)) != len(handles):
            raise ValueError("Duplicate HWND in the supplied composition order")
        # Validate all identities before issuing any window drawing requests.
        identities = [(hwnd, self._window_thread(hwnd)) for hwnd in handles]
        canvas = bytearray(_BACKGROUND * (self.width * self.height))
        painted = 0
        for hwnd, expected_tid in identities:
            self._check_desktop()
            if self._window_thread(hwnd) != expected_tid:
                raise PermissionError("Registered HWND identity changed")
            if not self._api.is_visible(hwnd) or self._api.is_minimized(hwnd):
                continue
            rect = self._api.window_rect(hwnd)
            clipped = _clip(rect, self.width, self.height)
            if clipped is None:
                continue
            width, height = rect[2] - rect[0], rect[3] - rect[1]
            if width * height > _MAX_PIXELS:
                raise ValueError("Registered window exceeds the render size limit")
            # Revalidate immediately before calling PrintWindow, after the geometry query.
            self._check_desktop()
            if self._window_thread(hwnd) != expected_tid:
                raise PermissionError("Registered HWND identity changed")
            source = self._api.render(hwnd, width, height)
            self._check_desktop()
            if self._window_thread(hwnd) != expected_tid or self._api.window_rect(hwnd) != rect:
                raise RuntimeError("Registered window changed during composition")
            _blit(canvas, self.width, rect, clipped, source)
            painted += 1
        if validate is not None:
            canvas = bytes(canvas)
            if not validate(canvas):
                raise IncompleteFrameError("Host rejected the incomplete composed frame")
        self._commit(canvas)
        return painted

    def _release_handles(self):
        try:
            if self._mapping is not None:
                self._mapping.close()
                self._mapping = None
        finally:
            if self._mutex is not None:
                self._api.close_handle(self._mutex)
                self._mutex = None
            self._closed = True

    def close(self):
        if self._closed:
            return
        self._check_writer()
        try:
            with self._locked():
                # Preserve the last complete frame and sequence for existing readers.
                self._mapping[40:44] = struct.pack("<I", 0)
        finally:
            self._release_handles()

import ctypes
import mmap
import os
import struct
import unittest

import producer


class CompositionTests(unittest.TestCase):
    def test_canvas_size_limits(self):
        for width, height in ((64, 64), (1920, 1080), (4096, 2160)):
            producer._validate_size(width, height)
        for width, height in (
            (63, 64), (65, 64), (64, 65), (4098, 64), (4096, 4096),
            (0, 64), (True, 64), (64.0, 64),
        ):
            with self.assertRaises(ValueError):
                producer._validate_size(width, height)

    def test_header_layout_and_padding(self):
        header = producer._pack_header(160, 100, 123, 42, 4567, 1)
        self.assertEqual(len(header), 64)
        self.assertEqual(struct.unpack_from("<8sIIIIQQI", header),
                         (b"SCPRIV01", 160, 100, 640, 123, 42, 4567, 1))
        self.assertEqual(header[44:], bytes(20))

    def test_negative_coordinates_occlusion_and_opaque_alpha(self):
        canvas_width, canvas_height = 4, 4
        canvas = bytearray(producer._BACKGROUND * (canvas_width * canvas_height))
        # A 5x3 window partially outside the left and top of the desktop.
        rect = (-2, -1, 3, 2)
        source = b"".join(bytes((x, y, 100, 0)) for y in range(3) for x in range(5))
        clipped = producer._clip(rect, canvas_width, canvas_height)
        self.assertEqual(clipped, (0, 0, 3, 2))
        producer._blit(canvas, canvas_width, rect, clipped, source)
        self.assertEqual(canvas[:4], bytes((2, 1, 100, 255)))
        self.assertEqual(canvas[8:12], bytes((4, 1, 100, 255)))
        self.assertEqual(canvas[12:16], producer._BACKGROUND)
        # The next window is in front and covers part of the first window.
        second = (1, 1, 5, 3)
        second_clip = producer._clip(second, canvas_width, canvas_height)
        self.assertEqual(second_clip, (1, 1, 4, 3))
        producer._blit(canvas, canvas_width, second, second_clip,
                       bytes((10, 20, 200, 1)) * 8)
        self.assertEqual(canvas[(1 * 4 + 1) * 4:(1 * 4 + 2) * 4], bytes((10, 20, 200, 255)))
        self.assertEqual(canvas[(1 * 4) * 4:(1 * 4 + 1) * 4], bytes((2, 2, 100, 255)))
        self.assertEqual(canvas[-4:], producer._BACKGROUND)
        self.assertIsNone(producer._clip((-10, -5, -1, 4), 4, 4))
        self.assertIsNone(producer._clip((4, 0, 10, 4), 4, 4))

    def test_unpainted_and_incomplete_buffers_are_rejected(self):
        target = bytearray(producer._BACKGROUND * 4)
        rect = (0, 0, 2, 2)
        with self.assertRaisesRegex(RuntimeError, "unpainted"):
            producer._blit(target, 2, rect, rect, producer._UNPAINTED * 4)
        with self.assertRaisesRegex(RuntimeError, "complete"):
            producer._blit(target, 2, rect, rect, bytes(4))

    def test_desktop_name_checks(self):
        producer._require_non_input_desktop("AppFixture", "Default")
        for desktop in ("", "Default", "wInLoGoN", "Disconnect", "ACTIVE"):
            with self.assertRaises(PermissionError):
                producer._require_non_input_desktop(desktop, "active")


class SyntheticApi:
    """Only synthetic metadata and pixels. No real window lookup or rendering."""

    def __init__(self):
        self.current_tid = 11
        self.current_desktop = "PrivateFixture"
        self.input_desktop = "Default"
        self.desktops = {11: self.current_desktop, 12: self.current_desktop,
                         13: "OtherDesktop"}
        self.pid = os.getpid()
        self.identities = {
            1: (self.pid, 12), 2: (self.pid + 1, 12),
            3: (self.pid, 11), 4: (self.pid, 13),
            5: (self.pid, 12), 6: (self.pid, 12), 7: (self.pid, 12),
            8: (self.pid, 12),
        }
        self.rectangles = {
            1: (-2, -1, 5, 4), 5: (2, 1, 7, 5), 6: (0, 0, 10, 10),
            7: (0, 0, 10, 10), 8: (65, 0, 80, 10),
        }
        self.hidden = {6}
        self.minimized = {7}
        self.rendered = []

    def get_thread_id(self):
        return self.current_tid

    def thread_desktop_name(self, tid):
        return self.desktops[tid]

    def input_desktop_name(self):
        return self.input_desktop

    def window_identity(self, hwnd):
        return self.identities.get(hwnd, (0, 0))

    def is_visible(self, hwnd):
        return hwnd not in self.hidden

    def is_minimized(self, hwnd):
        return hwnd in self.minimized

    def window_rect(self, hwnd):
        return self.rectangles[hwnd]

    def render(self, hwnd, width, height):
        self.rendered.append(hwnd)
        return bytes((hwnd, 10, 20, 0)) * (width * height)


def synthetic_publisher():
    # Bypass allocation solely for these metadata/composition tests.
    sdk = producer.DesktopPublisher.__new__(producer.DesktopPublisher)
    sdk._api = SyntheticApi()
    sdk.width = sdk.height = 64
    sdk._size = 64 * 64 * 4
    sdk._pid = os.getpid()
    sdk._tid = sdk._api.current_tid
    sdk._desktop = sdk._api.current_desktop
    sdk._closed = False
    published = []
    sdk._commit = lambda pixels: published.append(bytes(pixels))
    return sdk, published


class BoundaryTests(unittest.TestCase):
    def test_foreign_invalid_same_thread_and_other_desktop_rejected_before_render(self):
        sdk, published = synthetic_publisher()
        for handles in ([1, 2], [1, 4], [1, 999]):
            with self.assertRaises(PermissionError):
                sdk.publish_windows(handles)
        with self.assertRaises(ValueError):
            sdk.publish_windows([1, 3])
        for handles in ([1, 1], [True], [0], [-1], [1 << (ctypes.sizeof(ctypes.c_void_p) * 8)]):
            with self.assertRaises(ValueError):
                sdk.publish_windows(handles)
        with self.assertRaises(TypeError):
            sdk.publish_windows((1,))
        self.assertEqual(sdk._api.rendered, [])
        self.assertEqual(published, [])

    def test_render_order_and_ignored_windows(self):
        sdk, published = synthetic_publisher()
        self.assertEqual(sdk.publish_windows([1, 6, 7, 8, 5]), 2)
        self.assertEqual(sdk._api.rendered, [1, 5])
        self.assertEqual(len(published), 1)
        result = published[0]
        self.assertEqual(result[:4], bytes((1, 10, 20, 255)))
        i = (64 + 2) * 4
        self.assertEqual(result[i:i + 4], bytes((5, 10, 20, 255)))
        self.assertEqual(result[-4:], producer._BACKGROUND)

    def test_validator_receives_immutable_composition_and_rejects_without_commit(self):
        sdk, published = synthetic_publisher()
        observed = []

        def reject(pixels):
            self.assertIs(type(pixels), bytes)
            self.assertEqual(len(pixels), 64 * 64 * 4)
            self.assertEqual(pixels[:4], bytes((1, 10, 20, 255)))
            observed.append(pixels)
            return False

        with self.assertRaises(producer.IncompleteFrameError):
            sdk.publish_windows([1], validate=reject)
        self.assertEqual(len(observed), 1)
        self.assertEqual(published, [])
        self.assertEqual(sdk.publish_windows([1], validate=lambda pixels: pixels == observed[0]), 1)
        self.assertEqual(published, observed)

    def test_input_desktop_change_during_render_prevents_publication(self):
        sdk, published = synthetic_publisher()
        original_render = sdk._api.render

        def render(hwnd, width, height):
            data = original_render(hwnd, width, height)
            sdk._api.input_desktop = sdk._desktop
            return data

        sdk._api.render = render
        with self.assertRaises(PermissionError):
            sdk.publish_windows([1])
        self.assertEqual(published, [])
        with self.assertRaises(PermissionError):
            sdk.publish_bgra(bytes(sdk._size))

    def test_single_writer_and_invalid_bgra(self):
        sdk, published = synthetic_publisher()
        with self.assertRaises(ValueError):
            sdk.publish_bgra(bytes(1))
        with self.assertRaises(ValueError):
            sdk.publish_bgra(bytearray(sdk._size))
        sdk._api.current_tid = 22
        with self.assertRaises(RuntimeError):
            sdk.publish_bgra(bytes(sdk._size))
        self.assertEqual(published, [])

    def test_mutex_wait_is_bounded_and_abandoned_mutex_is_released(self):
        sdk, _ = synthetic_publisher()
        sdk._mutex = 123
        waits = []
        releases = []
        sdk._api.wait_mutex = lambda handle, timeout: (
            waits.append((handle, timeout)) or producer._WAIT_TIMEOUT)
        sdk._api.release_mutex = lambda handle: (releases.append(handle) or True)
        with self.assertRaises(TimeoutError):
            with sdk._locked():
                self.fail("timed-out mutex must not enter the critical section")
        self.assertEqual(waits, [(123, 500)])
        self.assertEqual(releases, [])
        sdk._api.wait_mutex = lambda handle, timeout: producer._WAIT_ABANDONED
        with sdk._locked():
            pass
        self.assertEqual(releases, [123])


@unittest.skipUnless(os.name == "nt", "Win32 named mapping integration")
class MappingTests(unittest.TestCase):
    def test_named_mapping_header_pixels_sequence_and_close(self):
        # Never publish on the input desktop, even in this synthetic pixel test.
        api = producer._Win32()
        try:
            producer._require_non_input_desktop(
                api.thread_desktop_name(api.get_thread_id()), api.input_desktop_name())
        except (PermissionError, OSError):
            self.skipTest("Run the mapping test on a non-input private desktop")
        source = producer.DesktopPublisher(64, 64)
        reader = None
        try:
            self.assertRegex(source.code, r"^[0-9a-f]{32}$")
            reader = mmap.mmap(-1, 64 + 64 * 64 * 4,
                               tagname="Local\\ScreenCraft.Desktop." + source.code,
                               access=mmap.ACCESS_READ)
            initial = producer._HEADER.unpack(reader[:64])
            self.assertEqual(initial[:6], (b"SCPRIV01", 64, 64, 256, os.getpid(), 0))
            self.assertEqual(initial[7], 0)
            self.assertEqual(reader[64:68], producer._BACKGROUND)
            source.publish_bgra(bytes((1, 2, 3, 0)) * (64 * 64))
            first = producer._HEADER.unpack(reader[:64])
            self.assertEqual(first[5], 1)
            self.assertGreaterEqual(first[6], initial[6])
            self.assertEqual(first[7], 1)
            self.assertEqual(reader[64:], bytes((1, 2, 3, 255)) * (64 * 64))
            before_rejection = reader[:]
            with self.assertRaises(producer.IncompleteFrameError):
                source.publish_windows([], validate=lambda pixels: False)
            self.assertEqual(reader[:], before_rejection)
            self.assertEqual(source.publish_windows([], validate=lambda pixels: True), 0)
            second = producer._HEADER.unpack(reader[:64])
            self.assertEqual(second[5], 2)
            self.assertEqual(second[7], 1)
            self.assertEqual(reader[64:], producer._BACKGROUND * (64 * 64))
            source.close()
            closed = producer._HEADER.unpack(reader[:64])
            self.assertEqual(closed[5:7], second[5:7])
            self.assertEqual(closed[7], 0)
            with self.assertRaises(RuntimeError):
                source.publish_bgra(bytes(64 * 64 * 4))
        finally:
            source.close()
            if reader is not None:
                reader.close()


if __name__ == "__main__":
    unittest.main()

import asyncio
from fractions import Fraction
import queue
import threading
import unittest
from urllib.parse import urlsplit

import aiohttp
import av
import numpy as np
from aiortc import RTCConfiguration, RTCPeerConnection, RTCSessionDescription

import viewer


class Fixture:
    def __init__(self, mode):
        self.stopped = threading.Event()
        self.ready = queue.Queue()
        self.errors = queue.Queue()
        self.frame_calls = 0
        self.originals = []
        self.audio_calls = 0
        self.mode = mode

    def video(self):
        self.frame_calls += 1
        pixels = np.zeros((48, 64, 3), dtype=np.uint8)
        # Alternate two easily distinguished colors so real decoded frames can be checked.
        pixels[:, :, 0 if self.frame_calls % 2 else 1] = 220
        frame = av.VideoFrame.from_ndarray(pixels, format="rgb24")
        frame.pts = 123456
        frame.time_base = Fraction(1, 1000)
        self.originals.append(frame)
        return frame

    def audio(self):
        self.audio_calls += 1
        t = np.arange(960, dtype=np.float32) / 48000
        return np.stack((0.3 * np.sin(2 * np.pi * 440 * t),
                         0.3 * np.sin(2 * np.pi * 660 * t)), axis=1)

    def run(self):
        try:
            viewer.serve(self.mode, self.video, self.audio, self.ready.put, self.stopped)
        except BaseException as exc:
            self.errors.put(exc)
            self.ready.put(None)

    def start(self):
        self.thread = threading.Thread(target=self.run, daemon=True)
        self.thread.start()
        url = self.ready.get(timeout=10)
        if url is None:
            raise self.errors.get()
        return url

    def close(self):
        self.stopped.set()
        self.thread.join(timeout=8)
        if self.thread.is_alive():
            raise AssertionError("Viewer did not stop")
        if not self.errors.empty():
            raise self.errors.get()
        for frame in self.originals:
            if frame.pts != 123456 or frame.time_base != Fraction(1, 1000):
                raise AssertionError("A shared source frame was mutated")


class ViewerTests(unittest.IsolatedAsyncioTestCase):
    async def open_fixture(self, mode):
        fixture = Fixture(mode)
        self.addCleanup(fixture.close)
        url = await asyncio.to_thread(fixture.start)
        parsed = urlsplit(url)
        self.assertEqual(parsed.hostname, "127.0.0.1")
        self.assertTrue(parsed.port)
        self.assertGreater(len(parsed.path.strip("/")), 24)
        return fixture, url

    async def check_page(self, client, url):
        async with client.get(url) as response:
            self.assertEqual(response.status, 200)
            self.assertEqual(response.headers.get("Cache-Control"), "no-store")
            self.assertEqual(response.headers.get("Referrer-Policy"), "no-referrer")
            self.assertIn("ScreenCraft live", await response.text())
        parsed = urlsplit(url)
        async with client.get(f"http://{parsed.netloc}/") as response:
            self.assertEqual(response.status, 404)
        async with client.get(url, headers={"Host": "invalid.local"}) as response:
            self.assertEqual(response.status, 403)

    async def test_mjpeg_real_frames_and_peer_limit(self):
        fixture, url = await self.open_fixture("mjpeg")
        async with aiohttp.ClientSession(timeout=aiohttp.ClientTimeout(total=10)) as client:
            await self.check_page(client, url)
            async with client.get(url + "mjpeg") as stream:
                self.assertEqual(stream.status, 200)
                self.assertIn("multipart/x-mixed-replace", stream.headers["Content-Type"])
                async with client.get(url + "mjpeg") as second:
                    self.assertEqual(second.status, 409)
                colors = []
                decoder = av.CodecContext.create("mjpeg", "r")
                for _ in range(4):
                    self.assertEqual(await stream.content.readline(), b"--frame\r\n")
                    self.assertEqual(await stream.content.readline(), b"Content-Type: image/jpeg\r\n")
                    length_header = (await stream.content.readline()).decode("ascii")
                    length = int(length_header.split(":", 1)[1])
                    self.assertEqual(await stream.content.readline(), b"\r\n")
                    jpeg = await stream.content.readexactly(length)
                    self.assertEqual(await stream.content.readline(), b"\r\n")
                    self.assertTrue(jpeg.startswith(b"\xff\xd8"))
                    decoded = decoder.decode(av.Packet(jpeg))
                    self.assertEqual(len(decoded), 1)
                    image = decoded[0].to_ndarray(format="rgb24")
                    self.assertEqual(image.shape, (48, 64, 3))
                    colors.append(int(image[24, 32].argmax()))
                self.assertEqual(set(colors), {0, 1})
                self.assertEqual(fixture.audio_calls, 0)

    async def test_webrtc_roundtrip_video_audio_and_peer_limit(self):
        fixture, url = await self.open_fixture("webrtc")
        pc = RTCPeerConnection(RTCConfiguration(iceServers=[]))
        tracks = {}

        @pc.on("track")
        def track_received(track):
            tracks[track.kind] = track

        pc.addTransceiver("video", direction="recvonly")
        pc.addTransceiver("audio", direction="recvonly")
        try:
            async with aiohttp.ClientSession(timeout=aiohttp.ClientTimeout(total=15)) as client:
                await self.check_page(client, url)
                await pc.setLocalDescription(await pc.createOffer())
                offer = {"sdp": pc.localDescription.sdp, "type": pc.localDescription.type}
                async with client.post(url + "offer", json=offer) as response:
                    self.assertEqual(response.status, 200)
                    answer = await response.json()
                await pc.setRemoteDescription(RTCSessionDescription(**answer))
                async with client.post(url + "offer", json=offer) as second:
                    self.assertEqual(second.status, 409)
                self.assertEqual(set(tracks), {"video", "audio"})
                colors = set()
                for _ in range(5):
                    frame = await asyncio.wait_for(tracks["video"].recv(), 10)
                    self.assertEqual((frame.width, frame.height), (64, 48))
                    image = frame.to_ndarray(format="rgb24")
                    colors.add(int(image[24, 32].argmax()))
                self.assertEqual(colors, {0, 1})
                peak = 0
                for _ in range(4):
                    frame = await asyncio.wait_for(tracks["audio"].recv(), 10)
                    self.assertEqual(frame.sample_rate, 48000)
                    self.assertEqual(len(frame.layout.channels), 2)
                    peak = max(peak, np.abs(frame.to_ndarray().astype(np.float32)).max())
                self.assertGreater(peak, 0)
                self.assertGreater(fixture.audio_calls, 0)
        finally:
            await pc.close()


if __name__ == "__main__":
    unittest.main()

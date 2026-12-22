"""Synthetic, local-only checks for the binary feed and PyAV publishers."""

import io
import json
import os
from pathlib import Path
import queue
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
import unittest

import av
import numpy as np

import worker


FPS = 12
WIDTH, HEIGHT = 96, 64
DURATION = 1.6


def config(mode="rtmp"):
    return {
        "mode": mode,
        "fps": FPS,
        "max_side": 128,
        "encoder": "libx264",
        "bitrate_kbps": 500,
    }


def pixels(channel, width=WIDTH, height=HEIGHT):
    image = np.zeros((height, width, 4), dtype=np.uint8)
    image[:, :, channel] = 220
    image[:, :, 3] = 255
    return image.tobytes()


def packet(kind, timestamp, a, b, payload):
    return struct.pack("<cIQII", kind, len(payload), timestamp, a, b) + payload


def audio_payload(samples):
    return np.asarray(samples, dtype="<f4").tobytes()


def synthetic_feed(mode):
    feed = worker.Feed(config(mode))
    feed.push(b"V", 0, WIDTH, HEIGHT, pixels(2))  # BGRA red
    t = np.arange(48000 * 2, dtype=np.float32) / 48000
    left = np.column_stack((0.6 * np.sin(2 * np.pi * 440 * t), np.zeros_like(t)))
    right = np.column_stack((np.zeros_like(t), 0.5 * np.sin(2 * np.pi * 660 * t)))
    feed.push(b"A", 0, 50, 0, audio_payload(left))
    feed.push(b"A", 0, 50, 0, audio_payload(right))
    return feed


def publish_synthetic(mode, url):
    feed = synthetic_feed(mode)
    events = []
    live = threading.Event()

    def ready(state, **fields):
        events.append(dict(state=state, **fields))
        if state == "live":
            live.set()

    def produce():
        # Network handshakes may take longer than a capture interval. Start the timed fixture
        # once encoding publishes its first video frame, with an absolute startup deadline.
        if not live.wait(10):
            feed.stopped.set()
            return
        started = time.monotonic()
        frame_number = 0
        while time.monotonic() - started < DURATION and not feed.stopped.is_set():
            elapsed = time.monotonic() - started
            channel = 2 if int(elapsed / 0.25) % 2 == 0 else 1
            feed.push(b"V", round(elapsed * 48000), WIDTH, HEIGHT, pixels(channel))
            frame_number += 1
            feed.stopped.wait(max(0.0, started + frame_number / 30 - time.monotonic()))
        feed.stopped.set()

    producer = threading.Thread(target=produce, daemon=True)
    producer.start()
    try:
        worker.publish(feed, url, ready)
    finally:
        feed.stopped.set()
        live.set()
        producer.join(timeout=3)
    if not events:
        raise RuntimeError("publisher never reported live")
    return {"events": events}


def summarize(url, mode):
    video_pts = []
    audio_pts = []
    colors = []
    audio = []
    video_frames = 0
    width = height = audio_rate = audio_channels = 0
    options = {"listen": "1", "timeout": "8"} if mode == "rtmp" else {}
    format_name = {"rtmp": "flv", "srt": "mpegts"}.get(mode)
    with av.open(url, "r", format=format_name, options=options, timeout=(10, 5)) as container:
        video_stream = container.streams.video[0]
        audio_stream = container.streams.audio[0]
        video_codec = video_stream.codec_context.name
        audio_codec = audio_stream.codec_context.name
        try:
            for encoded in container.demux(video_stream, audio_stream):
                if encoded.pts is not None and encoded.time_base is not None:
                    pts = float(encoded.pts * encoded.time_base)
                    (video_pts if encoded.stream.type == "video" else audio_pts).append(pts)
                for frame in encoded.decode():
                    if encoded.stream.type == "video":
                        video_frames += 1
                        width, height = frame.width, frame.height
                        rgb = frame.to_ndarray(format="rgb24")
                        colors.append(int(rgb[height // 2, width // 2].argmax()))
                    else:
                        audio_rate = frame.sample_rate
                        audio_channels = len(frame.layout.channels)
                        samples = frame.to_ndarray()
                        if not frame.format.is_planar:
                            samples = samples.reshape(-1, audio_channels).T
                        if np.issubdtype(samples.dtype, np.integer):
                            samples = samples.astype(np.float32) / np.iinfo(samples.dtype).max
                        audio.append(samples)
        except av.FFmpegError:
            # Closing the sending side can end a live RTMP/SRT connection as an I/O error
            # instead of a normal EOF. Require decoded data below rather than trusting it.
            if mode == "file" or not video_frames or not audio:
                raise
    if not audio:
        raise RuntimeError("receiver did not decode audio")
    samples = np.concatenate(audio, axis=1)
    # Distinct known stereo tones prove both input sources arrived in the intended channels.
    spectrum = np.abs(np.fft.rfft(samples, axis=1))
    spectrum[:, 0] = 0
    tones = (np.argmax(spectrum, axis=1) * audio_rate / samples.shape[1]).tolist()
    return {
        "video_codec": video_codec,
        "audio_codec": audio_codec,
        "video_frames": video_frames,
        "width": width,
        "height": height,
        "colors": sorted(set(colors)),
        "audio_rate": audio_rate,
        "audio_channels": audio_channels,
        "audio_samples": samples.shape[1],
        "audio_rms": np.sqrt(np.mean(samples ** 2, axis=1)).tolist(),
        "audio_tones": tones,
        "video_pts": video_pts,
        "audio_pts": audio_pts,
    }


def child_command(action, mode, url):
    # A Windows venv launcher can spawn a second Python process. Use its base interpreter
    # with this environment's import paths so killing a timed-out child kills the codec
    # process itself, not just the launcher.
    interpreter = getattr(sys, "_base_executable", sys.executable)
    command = [interpreter, "-B", str(Path(__file__).resolve()), "--child", action, mode, str(url)]
    env = os.environ.copy()
    env["PYTHONPATH"] = os.pathsep.join(os.path.abspath(p) for p in sys.path if p)
    return command, env


def run_child(action, mode, url):
    command, env = child_command(action, mode, url)
    completed = subprocess.run(command, env=env, capture_output=True, text=True, timeout=18)
    if completed.returncode:
        raise RuntimeError(f"{action} failed ({completed.returncode}): {completed.stdout} {completed.stderr}")
    return json.loads(completed.stdout)


def unused_local_port(mode):
    protocol = socket.SOCK_DGRAM if mode == "srt" else socket.SOCK_STREAM
    with socket.socket(socket.AF_INET, protocol) as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


def network_roundtrip(mode):
    port = unused_local_port(mode)
    if mode == "rtmp":
        receiver_url = sender_url = f"rtmp://127.0.0.1:{port}/live/test-fixture"
    else:
        receiver_url = f"srt://127.0.0.1:{port}?mode=listener&latency=120000"
        sender_url = f"srt://127.0.0.1:{port}?mode=caller&latency=120000"
    command, env = child_command("receive", mode, receiver_url)
    receiver = subprocess.Popen(command, env=env, stdout=subprocess.PIPE,
                                stderr=subprocess.PIPE, text=True)
    try:
        # FFmpeg opens the listener while processing av.open(), which waits for stream
        # metadata. Do not connect a second socket just to probe readiness: that would
        # consume the listener's only client.
        response = queue.Queue(maxsize=1)
        reader = threading.Thread(target=lambda: response.put(receiver.stdout.readline()), daemon=True)
        reader.start()
        if response.get(timeout=8).strip() != "opening":
            raise RuntimeError("receiver did not start")
        reader.join(timeout=1)
        time.sleep(0.5)
        sender_command, sender_env = child_command("publish", mode, sender_url)
        sender = subprocess.run(sender_command, env=sender_env, capture_output=True,
                                text=True, timeout=18)
        received, errors = receiver.communicate(timeout=12)
        output = json.loads(received) if received.strip() else {}
        if mode == "srt" and (
            output.get("unsupported")
            or "Protocol not found" in sender.stdout
            or "Protocol not found" in sender.stderr
        ):
            raise unittest.SkipTest("This PyAV/FFmpeg build does not provide SRT")
        if sender.returncode:
            raise RuntimeError(f"sender failed ({sender.returncode}): {sender.stdout} {sender.stderr}")
        if receiver.returncode:
            raise RuntimeError(f"receiver failed ({receiver.returncode}): {received} {errors}")
        self_report = json.loads(sender.stdout)
        return output, self_report
    finally:
        if receiver.poll() is None:
            receiver.kill()
            receiver.communicate(timeout=5)


class FeedTests(unittest.TestCase):
    def test_binary_packets_and_overwritten_frames(self):
        feed = worker.Feed(config())
        origin = 48_000
        capture = (
            packet(b"V", origin, WIDTH, HEIGHT, pixels(2))
            + packet(b"A", origin, 100, 0, audio_payload(np.full((960, 2), 0.25)))
            + packet(b"V", origin + 1600, WIDTH, HEIGHT, pixels(1))
        )
        feed.read(io.BytesIO(capture))
        self.assertTrue(feed.stopped.is_set())
        self.assertTrue(feed.first.is_set())
        self.assertEqual(feed.start, origin)
        self.assertEqual(feed.frames, 2)
        self.assertEqual(feed.overwritten, 1)
        frame = feed.video()
        self.assertEqual((frame.width, frame.height), (WIDTH, HEIGHT))
        self.assertEqual(frame.to_ndarray(format="rgb24")[32, 48].argmax(), 1)
        np.testing.assert_allclose(feed.audio(), np.full((960, 2), 0.25))
        feed.push(b"V", origin + 3200, WIDTH, HEIGHT, pixels(2))
        self.assertEqual(feed.overwritten, 1)  # previous picture was consumed
        feed.push(b"V", origin + 4800, WIDTH, HEIGHT, pixels(1))
        self.assertEqual(feed.overwritten, 2)
        self.assertIsNot(feed.video(), frame)

    def test_partial_packets_and_unknown_kind_rejected(self):
        for data, error in [
            (b"V", struct.error),
            (struct.pack("<cIQII", b"V", 12, 0, 1, 1) + b"short", EOFError),
            (struct.pack("<cIQII", b"V", 256 * 1024 * 1024 + 1, 0, 1, 1), ValueError),
            (packet(b"?", 0, 0, 0, b""), ValueError),
        ]:
            feed = worker.Feed(config())
            with self.assertRaises(error):
                feed.read(io.BytesIO(data))
            self.assertTrue(feed.stopped.is_set())
            self.assertTrue(feed.first.is_set())

    def test_mix_stereo_gain_overlap_clipping_and_ring_horizon(self):
        feed = worker.Feed(config())
        origin = 100_000
        feed.push(b"V", origin, WIDTH, HEIGHT, pixels(2))
        # Two sources overlap at the same timestamp; per-source gains apply independently.
        first = np.tile([0.8, -0.5], (960, 1))
        second = np.tile([0.8, 0.4], (960, 1))
        feed.push(b"A", origin, 100, 0, audio_payload(first))
        feed.push(b"A", origin, 50, 0, audio_payload(second))
        np.testing.assert_allclose(feed.audio(), np.tile([1.0, -0.3], (960, 1)), atol=1e-6)
        # Half this packet is already played and must be trimmed, with no stale samples
        # surviving in the cleared ring slots.
        feed.push(b"A", origin + 480, 100, 0, audio_payload(np.tile([0.3, -0.2], (960, 1))))
        next_block = feed.audio()
        np.testing.assert_allclose(next_block[:480], np.tile([0.3, -0.2], (480, 1)))
        np.testing.assert_allclose(next_block[480:], 0)
        feed.push(b"A", feed.audio_pos + len(feed.mix), 100, 0, audio_payload(second))
        np.testing.assert_allclose(feed.audio(), 0)


class PublisherTests(unittest.TestCase):
    def check_summary(self, result, report):
        self.assertEqual(result["video_codec"], "h264")
        self.assertEqual(result["audio_codec"], "aac")
        self.assertEqual((result["width"], result["height"]), (WIDTH, HEIGHT))
        self.assertGreaterEqual(result["video_frames"], 8)
        self.assertEqual(result["colors"], [0, 1])
        self.assertEqual(result["audio_rate"], 48000)
        self.assertEqual(result["audio_channels"], 2)
        self.assertGreater(result["audio_samples"], 24_000)
        for rms in result["audio_rms"]:
            self.assertGreater(rms, 0.03)
        for observed, expected in zip(result["audio_tones"], [440, 660]):
            self.assertAlmostEqual(observed, expected, delta=15)
        for pts in (result["video_pts"], result["audio_pts"]):
            self.assertGreater(len(pts), 5)
            self.assertEqual(pts, sorted(pts))
            self.assertGreater(pts[-1] - pts[0], 0.5)
        self.assertTrue(any(event["state"] == "live" for event in report["events"]))

    def test_local_flv_h264_aac(self):
        with tempfile.TemporaryDirectory(prefix="screencraft-stream-test-") as directory:
            path = Path(directory) / "fixture.flv"
            report = run_child("publish", "rtmp", path)
            result = run_child("receive", "file", path)
            self.check_summary(result, report)

    def test_rtmp_loopback(self):
        result, report = network_roundtrip("rtmp")
        self.check_summary(result, report)

    def test_srt_loopback_if_available(self):
        import imageio_ffmpeg
        port = unused_local_port("srt")
        with tempfile.TemporaryDirectory(prefix="screencraft-srt-") as directory:
            path = Path(directory) / "received.ts"
            command = [imageio_ffmpeg.get_ffmpeg_exe(), "-loglevel", "error",
                       "-i", f"srt://127.0.0.1:{port}?mode=listener&latency=120000&timeout=6000000",
                       "-map", "0", "-c", "copy", "-f", "mpegts", str(path)]
            receiver = subprocess.Popen(command, stderr=subprocess.PIPE, text=True)
            try:
                time.sleep(0.6)
                report = run_child("publish", "srt", f"srt://127.0.0.1:{port}")
                _, errors = receiver.communicate(timeout=10)
                self.assertTrue(path.is_file() and path.stat().st_size > 0, errors)
                self.check_summary(run_child("receive", "file", path), report)
            finally:
                if receiver.poll() is None:
                    receiver.kill()
                    receiver.communicate(timeout=5)


def child_main(action, mode, url):
    try:
        if action == "publish":
            result = publish_synthetic(mode, url)
        else:
            if mode != "file":
                print("opening", flush=True)
            result = summarize(url, mode)
        print(json.dumps(result), flush=True)
    except Exception as exc:
        message = str(exc)
        print(json.dumps({
            "error": message,
            "unsupported": "protocol not found" in message.lower()
        }), flush=True)
        sys.exit(1)


if __name__ == "__main__":
    if len(sys.argv) > 1 and sys.argv[1] == "--child":
        child_main(*sys.argv[2:])
    else:
        unittest.main()

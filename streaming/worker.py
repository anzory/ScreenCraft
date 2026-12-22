"""Private child of ScreenCraft. Binary input is inherited stdin, never a network listener."""
import json
import struct
import sys
import threading
import time
from fractions import Fraction
from urllib.parse import urlsplit

import av
import numpy as np


def notify(state, **fields):
    print(json.dumps(dict(state=state, **fields)), flush=True)


class Feed:
    """Keep only the latest picture and a bounded stereo mix on the shared recording clock."""

    def __init__(self, config):
        self.config = config
        self.lock = threading.Lock()
        self.stopped = threading.Event()
        self.first = threading.Event()
        self.latest = None
        self.frames = 0
        self.overwritten = 0
        self.read_index = 0
        self.start = None
        self.latest_time = 0
        self.audio_pos = None
        self.mix = np.zeros((48000 * 2, 2), dtype=np.float32)

    def push(self, kind, timestamp, a, b, payload):
        if kind == b"V":
            pixels = np.frombuffer(payload, dtype=np.uint8).reshape((b, a, 4))
            scale = min(1, self.config["max_side"] / max(a, b))
            width, height = (max(2, int(v * scale) & ~1) for v in (a, b))
            frame = av.VideoFrame.from_ndarray(pixels, format="bgra").reformat(
                width=width, height=height, format="yuv420p")
            with self.lock:
                if self.frames > self.read_index:
                    self.overwritten += 1
                self.latest = frame
                self.latest_time = timestamp
                self.frames += 1
                if self.start is None:
                    self.start = timestamp
                    self.audio_pos = timestamp
            self.first.set()
        elif kind == b"A":
            samples = np.frombuffer(payload, "<f4").reshape((-1, 2))
            with self.lock:
                if self.audio_pos is None:
                    return
                offset = max(0, self.audio_pos - timestamp)
                end = min(len(samples), self.audio_pos + len(self.mix) - timestamp)
                if end > offset:
                    slots = (timestamp + np.arange(offset, end)) % len(self.mix)
                    self.mix[slots] += samples[offset:end] * (a / 100)
        else:
            raise ValueError("unrecognized packet")

    def video(self):
        with self.lock:
            self.read_index = self.frames
            return self.latest

    def audio(self):
        with self.lock:
            if self.audio_pos is None:
                return None
            # A viewer can attach minutes after capture started. Follow the live clock.
            if self.latest_time - self.audio_pos > 24000:
                self.audio_pos = self.latest_time - 4800
                self.mix.fill(0)
            slots = (self.audio_pos + np.arange(960)) % len(self.mix)
            block = self.mix[slots]
            self.mix[slots] = 0
            self.audio_pos += 960
        return np.clip(block, -1, 1)

    def read(self, source):
        try:
            while not self.stopped.is_set():
                header = source.read(21)
                if not header:
                    return
                kind, length, timestamp, a, b = struct.unpack("<cIQII", header)
                if length > 256 * 1024 * 1024:
                    raise ValueError("oversized frame")
                payload = source.read(length)
                if len(payload) != length:
                    raise EOFError
                self.push(kind, timestamp, a, b, payload)
        finally:
            self.stopped.set()
            self.first.set()


def destination(config):
    import keyring
    mode = config["mode"]
    url = keyring.get_password("ScreenCraft.stream." + mode, config["name"])
    if not url or urlsplit(url).scheme != mode or not urlsplit(url).hostname:
        raise ValueError("missing destination")
    return url


def publish_srt(feed, url, ready):
    # The Windows PyAV wheel may omit libsrt. Only public host:port is passed in argv.
    import imageio_ffmpeg
    import subprocess
    target = urlsplit(url)
    if (target.scheme != "srt" or not target.hostname or not target.port or
            target.username is not None or target.query or target.fragment or target.path):
        raise ValueError("SRT requires srt://host:port")
    command = [imageio_ffmpeg.get_ffmpeg_exe(), "-hide_banner", "-loglevel", "error",
               "-stats_period", "0.1", "-analyzeduration", "150000", "-probesize", "8192", "-f", "mpegts", "-i", "pipe:0",
               "-map", "0", "-c", "copy", "-flush_packets", "1", "-muxdelay", "0", "-f", "mpegts",
               "-progress", "pipe:1", url + "?mode=caller&latency=120000&connect_timeout=4000"]
    child = subprocess.Popen(command, bufsize=0, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                             stderr=subprocess.DEVNULL, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    connected = threading.Event()

    def watch():
        for line in child.stdout:
            if line.startswith(b"frame=") and int(line.split(b"=")[1]) > 0:
                connected.set()

    reader = threading.Thread(target=watch, daemon=True)
    reader.start()
    try:
        def reported(state, **fields):
            if child.poll() is not None:
                raise RuntimeError("SRT transport exited")
            if connected.is_set():
                ready(state, **fields)
        encode(feed, child.stdin, reported)
        child.stdin.close()
        if child.wait(timeout=6):
            raise RuntimeError("SRT output failed")
        reader.join(timeout=1)
        if not connected.is_set():
            raise RuntimeError("No transmitted SRT frames")
    finally:
        if child.poll() is None:
            child.kill()
            child.wait()
        child.stdout.close()


def publish(feed, url, ready=notify):
    if feed.config["mode"] == "srt":
        return publish_srt(feed, url, ready)
    return encode(feed, url, ready)


def encode(feed, url, ready):
    c = feed.config
    fps = c["fps"]
    first = feed.video()
    container = "mpegts" if c["mode"] == "srt" else "flv"
    options = {"tls_verify": "1"} if c["mode"] == "rtmps" else {}
    if container == "mpegts":
        options.update(flush_packets="1", muxdelay="0")
    with av.open(url, "w", format=container, timeout=(6, 5), options=options, buffer_size=1316) as output:
        enc = output.add_stream(c["encoder"], rate=fps)
        enc.width, enc.height = first.width, first.height
        enc.pix_fmt = "yuv420p"
        enc.bit_rate = c["bitrate_kbps"] * 1000
        enc.codec_context.gop_size = 2 * fps
        enc.codec_context.max_b_frames = 0
        if c["encoder"] == "libx264":
            k = c["bitrate_kbps"]
            enc.options = {"preset": "veryfast", "tune": "zerolatency",
                           "x264-params": f"nal-hrd=cbr:vbv-maxrate={k}:vbv-bufsize={2*k}:scenecut=0"}
        sound = output.add_stream("aac", rate=48000)
        sound.layout = "stereo"
        sound.bit_rate = 128000
        output.start_encoding()
        start = last_report = time.monotonic()
        v = audio = skipped = total = 0
        while not feed.stopped.is_set():
            now = time.monotonic()
            elapsed = now - start
            if elapsed >= v / fps:
                due = int(elapsed * fps)
                skipped += max(0, due - v)
                v = max(v, due)
                pic = feed.video().reformat(width=enc.width, height=enc.height, format="yuv420p")
                pic.pts, pic.time_base = v, Fraction(1, fps)
                for packet in enc.encode(pic):
                    total += packet.size
                    output.mux(packet)
                if last_report == start:
                    ready("live")
                    last_report = time.monotonic()
                v += 1
            if elapsed >= audio / 48000:
                pcm = av.AudioFrame.from_ndarray(feed.audio().T.copy(), format="fltp", layout="stereo")
                pcm.sample_rate, pcm.pts, pcm.time_base = 48000, audio, Fraction(1, 48000)
                for packet in sound.encode(pcm):
                    output.mux(packet)
                audio += 960
            if now - last_report >= 1:
                ready("live", frames=v-skipped, dropped_frames=skipped + feed.overwritten,
                      bitrate_kbps=round(total * 8 / (now - last_report) / 1000))
                last_report, total = now, 0
            feed.stopped.wait(max(0, min(v / fps, audio / 48000) - (time.monotonic() - start)))
        for stream in (enc, sound):
            for packet in stream.encode(None):
                output.mux(packet)


def run():
    config = json.loads(sys.stdin.buffer.readline())
    feed = Feed(config)
    threading.Thread(target=feed.read, args=(sys.stdin.buffer,), daemon=True).start()
    if not feed.first.wait(8) or feed.stopped.is_set():
        raise RuntimeError("no picture")
    # Briefly accumulate overlapping audio from the microphone and the system.
    feed.stopped.wait(0.10)
    mode = config["mode"]
    if mode in ("webrtc", "mjpeg"):
        def ready(url):
            notify("live", viewer=url)
        serve(mode, feed.video, feed.audio, ready, feed.stopped)
    elif mode == "virtualcamera":
        import pyvirtualcam
        frame = feed.video()
        with pyvirtualcam.Camera(width=frame.width, height=frame.height, fps=config["fps"]) as camera:
            notify("live")
            while not feed.stopped.is_set():
                camera.send(feed.video().to_ndarray(format="rgb24"))
                camera.sleep_until_next_frame()
    else:
        url = destination(config)
        for retry in range(4):
            try:
                publish(feed, url)
                break
            except Exception:
                if not config["reconnect"] or retry == 3:
                    raise
                notify("reconnecting")
                if feed.stopped.wait(2 ** retry):
                    break
                with feed.lock:
                    feed.mix.fill(0)
                    feed.audio_pos = feed.latest_time


if __name__ == "__main__":
    try:
        run()
    except Exception as exc:
        # Never pass URLs, keys or library diagnostics to a control client.
        notify("failed", error=type(exc).__name__)
        sys.exit(1)

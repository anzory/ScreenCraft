"""Loopback-only HTTP viewer for live ScreenCraft video and optional audio.

The synchronous serve() entry point is suitable for a dedicated worker thread.
Input callbacks must be nonblocking and return independently owned/read-only snapshots.
"""

import asyncio
from fractions import Fraction
import secrets


_VIDEO_FPS = 30
_AUDIO_RATE = 48_000
_AUDIO_SAMPLES = 960
_MJPEG_FPS = 15
_MAX_PEERS = 1


_STYLE = """
html { color-scheme: dark; font-family: system-ui, sans-serif; background: #101319; }
body { margin: 0; min-height: 100vh; display: flex; flex-direction: column; }
header { padding: 14px 20px; display: flex; align-items: center; gap: 12px;
         border-bottom: 1px solid #29313e; }
strong { font-size: 15px; color: #eef3f8; }
#status { color: #a4b0bf; font-size: 13px; }
main { flex: 1; display: grid; place-items: center; min-height: 0; }
video, img { display: block; max-width: 100%; max-height: calc(100vh - 60px);
             object-fit: contain; background: #080a0e; }
button { margin-left: auto; padding: 6px 12px; color: #fff; background: #303e54;
         border: 1px solid #54637a; border-radius: 6px; cursor: pointer; }
"""

_WEBRTC_SCRIPT = """
const status = document.getElementById('status');
const video = document.getElementById('view');
const sound = document.getElementById('sound');
const pc = new RTCPeerConnection({iceServers: []});
const stream = new MediaStream();
video.srcObject = stream;
pc.addTransceiver('video', {direction: 'recvonly'});
pc.addTransceiver('audio', {direction: 'recvonly'});
pc.ontrack = event => {
    stream.addTrack(event.track);
    video.play().catch(() => {});
};
pc.onconnectionstatechange = () => {
    status.textContent = ({
        new: 'Connecting…', connecting: 'Connecting…', connected: 'Live',
        disconnected: 'Disconnected — reload to reconnect',
        failed: 'Connection failed — reload to retry', closed: 'Viewer closed'
    })[pc.connectionState] || pc.connectionState;
};
sound.onclick = () => {
    video.muted = !video.muted;
    sound.textContent = video.muted ? 'Enable audio' : 'Mute audio';
    video.play().catch(() => {});
};
function waitForIce() {
    if (pc.iceGatheringState === 'complete') return Promise.resolve();
    return new Promise((resolve, reject) => {
        const timer = setTimeout(() => {
            pc.removeEventListener('icegatheringstatechange', check);
            reject(new Error('ICE gathering timed out'));
        }, 8000);
        function check() {
            if (pc.iceGatheringState === 'complete') {
                clearTimeout(timer);
                pc.removeEventListener('icegatheringstatechange', check);
                resolve();
            }
        }
        pc.addEventListener('icegatheringstatechange', check);
        check();
    });
}
async function connect() {
    try {
        await pc.setLocalDescription(await pc.createOffer());
        await waitForIce();
        const reply = await fetch('offer', {
            method: 'POST', headers: {'Content-Type': 'application/json'},
            body: JSON.stringify(pc.localDescription)
        });
        if (reply.status === 409) throw new Error('Another viewer is connected');
        if (!reply.ok) throw new Error('Unable to connect');
        await pc.setRemoteDescription(await reply.json());
    } catch (error) {
        pc.close();
        status.textContent = error.message + ' — reload to retry';
    }
}
window.addEventListener('pagehide', () => pc.close());
connect();
"""

_MJPEG_SCRIPT = """
const status = document.getElementById('status');
const image = document.getElementById('view');
image.onload = () => { status.textContent = 'Live · video only'; };
image.onerror = () => { status.textContent = 'Disconnected — reload to reconnect'; };
"""


def _html(mode):
    if mode == "webrtc":
        media = '<video id="view" autoplay muted playsinline controls></video>'
        button = '<button id="sound" type="button">Enable audio</button>'
        script = _WEBRTC_SCRIPT
    else:
        media = '<img id="view" alt="Live screen" src="mjpeg">'
        button = ""
        script = _MJPEG_SCRIPT
    return f"""<!doctype html>
<html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>ScreenCraft live</title><style>{_STYLE}</style></head>
<body><header><strong>ScreenCraft live</strong><span id="status">Connecting…</span>
{button}</header><main>{media}</main><script>{script}</script></body></html>"""


class _Pacer:
    def __init__(self, fps):
        self.interval = 1.0 / fps
        self.next_time = None

    async def wait(self):
        now = asyncio.get_running_loop().time()
        if self.next_time is None or self.next_time < now - self.interval:
            self.next_time = now
        if self.next_time > now:
            await asyncio.sleep(self.next_time - now)
        self.next_time += self.interval


def _tracks(latest_video, audio_chunk, stopped):
    import av
    import numpy as np
    from aiortc import MediaStreamTrack
    from aiortc.mediastreams import MediaStreamError

    class Video(MediaStreamTrack):
        kind = "video"

        def __init__(self):
            super().__init__()
            self.pacer = _Pacer(_VIDEO_FPS)
            self.origin = None
            self.last_pts = -1

        async def recv(self):
            while not stopped.is_set() and self.readyState == "live":
                await self.pacer.wait()
                frame = latest_video()
                if frame is None:
                    continue
                width, height = frame.width & ~1, frame.height & ~1
                if width < 2 or height < 2:
                    continue
                # The input may be shared or delivered again. Own a separate AV frame before
                # setting RTP timestamps, even when reformat() would return the same object.
                source = frame.reformat(width=width, height=height, format="yuv420p")
                output = av.VideoFrame.from_ndarray(source.to_ndarray(format="yuv420p"), format="yuv420p")
                now = asyncio.get_running_loop().time()
                if self.origin is None:
                    self.origin = now
                self.last_pts = max(self.last_pts + 1, int((now - self.origin) * 90_000))
                output.pts = self.last_pts
                output.time_base = Fraction(1, 90_000)
                return output
            raise MediaStreamError

    class Audio(MediaStreamTrack):
        kind = "audio"

        def __init__(self):
            super().__init__()
            self.pacer = _Pacer(_AUDIO_RATE / _AUDIO_SAMPLES)
            self.pts = 0

        async def recv(self):
            if stopped.is_set() or self.readyState != "live":
                raise MediaStreamError
            await self.pacer.wait()
            chunk = audio_chunk()
            if chunk is None:
                pcm = np.zeros((_AUDIO_SAMPLES, 2), dtype=np.int16)
            else:
                chunk = np.asarray(chunk, dtype=np.float32)
                if chunk.shape != (_AUDIO_SAMPLES, 2):
                    raise ValueError("audio_chunk must contain 960 stereo sample frames")
                chunk = np.nan_to_num(chunk, nan=0.0, posinf=1.0, neginf=-1.0)
                pcm = (np.clip(chunk, -1.0, 1.0) * 32767).astype(np.int16)
            frame = av.AudioFrame.from_ndarray(pcm.reshape(1, -1), format="s16", layout="stereo")
            frame.sample_rate = _AUDIO_RATE
            frame.time_base = Fraction(1, _AUDIO_RATE)
            frame.pts = self.pts
            self.pts += _AUDIO_SAMPLES
            return frame

    return Video(), Audio()


class _JpegEncoder:
    def __init__(self):
        self.codec = None
        self.size = None
        self.pts = 0

    def encode(self, frame):
        import av

        width, height = frame.width & ~1, frame.height & ~1
        if width < 2 or height < 2:
            return None
        if self.size != (width, height):
            self.codec = av.CodecContext.create("mjpeg", "w")
            self.codec.width = width
            self.codec.height = height
            self.codec.pix_fmt = "yuvj420p"
            self.codec.time_base = Fraction(1, _MJPEG_FPS)
            self.size = (width, height)
            self.pts = 0
        # Use a new image even if the input is already yuvj420p.
        source = frame.reformat(width=width, height=height, format="rgb24")
        picture = av.VideoFrame.from_ndarray(source.to_ndarray(format="rgb24"), format="rgb24")
        picture = picture.reformat(format="yuvj420p")
        picture.pts = self.pts
        picture.time_base = self.codec.time_base
        self.pts += 1
        return b"".join(bytes(packet) for packet in self.codec.encode(picture))


async def _serve(mode, latest_video, audio_chunk, ready, stopped):
    from aiohttp import web

    token = secrets.token_urlsafe(32)
    prefix = f"/{token}/"
    peers = set()
    stream_clients = 0
    expected_host = None

    @web.middleware
    async def local_only(request, handler):
        if request.host != expected_host:
            return web.Response(status=403)
        response = await handler(request)
        if not response.prepared:
            response.headers["Cache-Control"] = "no-store"
            response.headers["Referrer-Policy"] = "no-referrer"
            response.headers["X-Content-Type-Options"] = "nosniff"
            response.headers["Content-Security-Policy"] = (
                "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; "
                "img-src 'self'; connect-src 'self'; media-src 'self' blob:; frame-ancestors 'none'"
            )
        return response

    app = web.Application(middlewares=[local_only], client_max_size=128 * 1024)

    async def page(_request):
        return web.Response(text=_html(mode), content_type="text/html")

    async def offer(request):
        from aiortc import RTCConfiguration, RTCPeerConnection, RTCSessionDescription

        if stopped.is_set():
            return web.Response(status=503)
        if len(peers) >= _MAX_PEERS:
            return web.Response(status=409)
        origin = request.headers.get("Origin")
        if origin is not None and origin != f"http://{expected_host}":
            return web.Response(status=403)
        try:
            params = await request.json()
            if not isinstance(params, dict) or params.get("type") != "offer" or not isinstance(params.get("sdp"), str):
                return web.Response(status=400)
        except (ValueError, web.HTTPException):
            return web.Response(status=400)
        # JSON parsing can yield to other requests. Recheck before reserving the only slot.
        if stopped.is_set():
            return web.Response(status=503)
        if len(peers) >= _MAX_PEERS:
            return web.Response(status=409)
        pc = RTCPeerConnection(RTCConfiguration(iceServers=[]))
        peers.add(pc)

        @pc.on("connectionstatechange")
        async def on_state_change():
            if pc.connectionState in ("failed", "disconnected", "closed"):
                if pc.connectionState != "closed":
                    await pc.close()
                peers.discard(pc)

        async def answer():
            await pc.setRemoteDescription(RTCSessionDescription(sdp=params["sdp"], type="offer"))
            video, audio = _tracks(latest_video, audio_chunk, stopped)
            pc.addTrack(video)
            pc.addTrack(audio)
            await pc.setLocalDescription(await pc.createAnswer())
            description = pc.localDescription
            return web.json_response({"sdp": description.sdp, "type": description.type})

        try:
            return await asyncio.wait_for(answer(), timeout=12)
        except asyncio.CancelledError:
            await pc.close()
            peers.discard(pc)
            raise
        except Exception:
            await pc.close()
            peers.discard(pc)
            return web.Response(status=400)

    async def mjpeg(request):
        nonlocal stream_clients
        if stopped.is_set():
            return web.Response(status=503)
        if stream_clients >= _MAX_PEERS:
            return web.Response(status=409)
        stream_clients += 1
        response = web.StreamResponse(headers={
            "Content-Type": "multipart/x-mixed-replace; boundary=frame",
            "Cache-Control": "no-store",
            "Referrer-Policy": "no-referrer",
            "X-Content-Type-Options": "nosniff",
        })
        encoder = _JpegEncoder()
        pacer = _Pacer(_MJPEG_FPS)
        try:
            await response.prepare(request)
            while not stopped.is_set():
                await pacer.wait()
                if request.transport is None or request.transport.is_closing():
                    break
                frame = latest_video()
                if frame is None:
                    continue
                jpeg = encoder.encode(frame)
                if jpeg:
                    header = f"--frame\r\nContent-Type: image/jpeg\r\nContent-Length: {len(jpeg)}\r\n\r\n"
                    await asyncio.wait_for(response.write(header.encode("ascii") + jpeg + b"\r\n"), timeout=2)
        except (ConnectionError, asyncio.TimeoutError):
            pass
        except Exception:
            # A failed image callback or encoder must close only this viewer, without
            # emitting a request traceback that could include its private capability URL.
            response.force_close()
        finally:
            stream_clients -= 1
        return response

    app.router.add_get(prefix, page)
    if mode == "webrtc":
        # Validate dependencies before advertising a ready URL.
        import aiortc  # noqa: F401
        import numpy  # noqa: F401
        app.router.add_post(prefix + "offer", offer)
    else:
        import av  # noqa: F401
        app.router.add_get(prefix + "mjpeg", mjpeg)

    runner = web.AppRunner(app, access_log=None, shutdown_timeout=2)
    await runner.setup()
    try:
        site = web.TCPSite(runner, "127.0.0.1", 0)
        await site.start()
        port = runner.addresses[0][1]
        expected_host = f"127.0.0.1:{port}"
        ready(f"http://{expected_host}{prefix}")
        while not stopped.is_set():
            await asyncio.sleep(0.05)
    finally:
        if peers:
            await asyncio.gather(*(pc.close() for pc in tuple(peers)), return_exceptions=True)
        await runner.cleanup()


def serve(mode, latest_video, audio_chunk, ready, stopped):
    """Listen on a random loopback port until stopped (threading.Event).

    ready(url) receives a private capability URL after the listener starts.
    latest_video() returns an av.VideoFrame or None; its frame is never mutated.
    audio_chunk() returns 960 stereo float32 samples at 48 kHz, or None for silence.
    One simultaneous viewer is allowed. MJPEG mode carries video only.
    """
    if mode not in ("webrtc", "mjpeg"):
        raise ValueError("mode must be webrtc or mjpeg")
    asyncio.run(_serve(mode, latest_video, audio_chunk, ready, stopped))

# Live output in the ScreenCraft fork

Use **Live…** on the recorder bar. The stream shares the selected source and active inputs.
**Also record a local project** keeps a separate editable recording. You can also attach
a stream during a recording. **Stop stream** and closing the Live window stop publishing.
The local project keeps recording until **Stop** on the recording bar. Stopping capture
ends both. Stream-only mode creates no project or input log.

## Optional runtime

The Rust app embeds the publisher source. It runs in a separate Python process with a
bounded queue and a private stdin pipe. Install the optional dependencies once.
For a source checkout on Windows, from the repository root:

```powershell
python -m venv target/stream-venv
target/stream-venv/Scripts/python.exe -m pip install --only-binary=:all: -r streaming/requirements.txt
```

For Unix use `python3 -m venv target/stream-venv` and `target/stream-venv/bin/python`.
For a packaged executable place `stream-venv` beside it or set
`SCREENCRAFT_STREAM_PYTHON` to an absolute, trusted interpreter path before launch.
The runtime is optional and is not included in the installer. Wheels and codecs vary by platform.
The checked Windows configuration uses Python 3.14. Normal recording and screenshots
do not launch Python. Do not redistribute FFmpeg or codecs without a separate license review.

## Profiles

Select the profile and edit its name, maximum long side and FPS. Video cannot gain source detail
above the recorder capture limit. During a stream, the Live window provides status and audio gains.
Camera bubble requires an enabled camera on a screen source. The optional pointer and click
overlays sample the current mouse state on Windows. Very short clicks may fall between samples.
These overlays do not change the recorded source. Windows window capture includes anything
covering the chosen rectangle. Move the Live controls and any local preview outside that region.

| Destination | Behavior |
| --- | --- |
| WebRTC | One viewer on this computer, stereo audio, video up to 30 FPS. Use **Open private local viewer** and enable audio in the browser. No external ICE servers. |
| MJPEG | One local browser viewer, video only, up to 15 FPS. |
| RTMPS / RTMP | H.264 and mixed AAC stereo in FLV. Prefer RTMPS. Plain RTMP is unencrypted. |
| SRT | H.264 and mixed AAC in MPEG-TS through the optional FFmpeg relay. Caller mode, public `srt://host:port` only. No secret parameters, encryption or stream IDs in this version. |
| Virtual camera | Video only. Requires a compatible virtual camera driver already installed for pyvirtualcam. |

Local viewer links contain an unpredictable token and expire on stop. HTTP binds to
127.0.0.1. Anyone who can reach the listener with its link may view the stream.
The encoder and bitrate controls apply to H.264 output. Select a hardware encoder only
if supported by the installed PyAV build, OS and GPU driver. If a network output fails,
automatic reconnect makes up to three additional attempts. Network errors do not stop
an accompanying local recording.

### Configure a network destination

Create a unique named profile (e.g. Studio) and set its protocol in the app. In a terminal run:

```powershell
target/stream-venv/Scripts/python.exe streaming/set_destination.py rtmps Studio
```

Enter the complete destination URL, including any key, in the hidden prompt. Use the same
case for the profile name. The value is stored under `ScreenCraft.stream.<protocol>`
in the configured system keyring. Changing the profile name or protocol requires configuring
the new destination. Remove old entries in your OS credential manager. ScreenCraft does
not accept a destination URL over MCP. The SRT relay process can see its public host and port.

## Automation

Enable **Allow agent recording** and separately authorize the selected profile in **Live…**.
The second permission is session-only. Editing or switching a profile clears it. Revoking
agent access ends an agent-controlled stream. A manually started stream cannot be stopped
or adjusted by a client. See [MCP tools](../mcp/README.md#live-output).

## Local verification

```powershell
target/stream-venv/Scripts/python.exe -B -m unittest discover -s streaming -v
$env:SCREENCRAFT_STREAM_PYTHON = (Resolve-Path target/stream-venv/Scripts/python.exe).Path
cargo test -p screencraft --lib streaming::tests -- --include-ignored
```

Tests use synthetic pixels and audio and loopback receivers. They do not publish to a service.

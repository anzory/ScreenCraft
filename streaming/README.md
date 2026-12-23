# Live output in the ScreenCraft fork

Use **Live…** on the recorder bar. The stream shares the selected source and active inputs.
**Also record a local project** keeps a separate editable recording. You can also attach
a stream during a recording. **Stop stream** and closing the Live window stop publishing.
The local project keeps recording until **Stop** on the recording bar. Stopping capture
ends both. Stream-only mode creates no project or input log.

## Installation

The Windows installer and portable ZIP include `screencraft-stream.exe`.
Keep it beside `ScreenCraft.exe`. No Python, pip, external FFmpeg executable or
additional service is needed. The recorder starts the publisher only for Live
output. Media travels over a private pipe with bounded queues.

From source, build the publisher in the same profile as the app.

```powershell
cargo build --locked --release -p screencraft-stream
```

Windows is the tested target. The macOS bundle includes the publisher and uses
VideoToolbox and Keychain. Virtual camera output currently requires Windows.
On Linux only the MJPEG viewer is supported in this build.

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
| SRT | H.264 and mixed AAC in MPEG-TS over a native SRT socket. Caller mode, public `srt://host:port` only. No secret parameters, encryption or stream IDs in this version. |
| Virtual camera | Video only. Requires the OBS Virtual Camera driver on Windows. Stop other producers first. |

Local viewer links contain an unpredictable token and expire on stop. HTTP binds to
127.0.0.1. Anyone who can reach the listener with its link may view the stream.
H.264 uses the OS encoder. Existing PyAV encoder selections (including NVENC,
QSV and AMF) migrate to `system`. Size, FPS and target bitrate are retained.
This build does not select a GPU vendor. If a network output fails,
automatic reconnect makes up to three additional attempts. Network errors do not stop
an accompanying local recording.

### Configure a network destination

Create a unique named profile (e.g. Studio) and set its protocol in the app. In a terminal run:

```powershell
& "$env:LOCALAPPDATA\Programs\ScreenCraft\screencraft-stream.exe" set-destination rtmps Studio
```

Enter the complete destination URL, including any key, in the hidden prompt. Use the same
case for the profile name. The publisher stores the value in the OS keyring. Use an RTMP(S)
URL with a host, application and stream key, or SRT with a host and port.
On Windows the target is `<profile>@ScreenCraft.stream.<protocol>`. Existing
service-only entries are read only for the matching profile. Renaming or
changing protocol requires configuring a destination again. Remove old
entries in the OS credential manager. URLs and keys are excluded from
arguments, preferences, logs and MCP.

## Automation

Enable **Allow agent recording** and separately authorize the selected profile in **Live…**.
The second permission is session-only. Editing or switching a profile clears it. Revoking
agent access ends an agent-controlled stream. A manually started stream cannot be stopped
or adjusted by a client. See [MCP tools](../mcp/README.md#live-output).

## Local verification

```powershell
cargo build --locked -p screencraft-stream
cargo test --locked -p screencraft-stream
cargo test --locked -p screencraft --lib streaming::tests -- --include-ignored
```

The optional network test uses an independent FFmpeg receiver with RTMP and SRT.
It checks both decoded colours and the two stereo tones. No external service is contacted.

```powershell
$env:SCREENCRAFT_TEST_FFMPEG = (Get-Command ffmpeg.exe).Source
cargo test --locked -p screencraft-stream network_loopback -- --ignored --nocapture
```

### Windows verification on 2026-12-23

- Edge displayed alternating synthetic colours through both local viewers.
  An independent WebRTC client decoded H.264 and 48 kHz stereo Opus.
  A second simultaneous viewer received HTTP 409.
- An independent receiver decoded local RTMP and SRT with distinct stereo tones.
  No external RTMPS endpoint or real stream key was used.
- DirectShow received 32 synthetic frames from the installed OBS Virtual Camera.
- A fresh Windows Sandbox with no Python on PATH and no system MSVC runtime
  installed the package, ran the recorder, CLI, desktop sample and local MJPEG
  viewer, and removed the installation. See the [installer test](../scripts/test-windows-installer.ps1).

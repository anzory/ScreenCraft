<p align="center">
  <img src="assets/icons/icon-1024.png" alt="ScreenCraft" width="128">
</p>

<h1 align="center">ScreenCraft</h1>

<p align="center">
  <b>Screen recording and video editing; an open-source, from-scratch alternative to Screen Studio, built in Rust.</b><br>
  Automatic zooms that follow your cursor and typing, a camera bubble, captions, annotations,<br>
  device frames, music and sound effects, and MP4 / GIF export, in one native Rust app (no web view).
</p>

<p align="center">
  <img alt="Rust" src="https://img.shields.io/badge/core-Rust-b7410e?style=flat-square&logo=rust">
  <img alt="macOS · Windows · Linux" src="https://img.shields.io/badge/macOS%20%C2%B7%20Windows%20%C2%B7%20Linux-native-0EA5C6?style=flat-square">
  <img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-3a3a3a?style=flat-square">
  <img alt="Version 0.5.0" src="https://img.shields.io/badge/version-0.5.0-5b6ee1?style=flat-square">
  <img alt="Windows Stable" src="https://img.shields.io/badge/Windows-stable-2f855a?style=flat-square">
  <img alt="Pure Rust engines" src="https://img.shields.io/badge/engines-Rust%20%2B%20wgpu-2f9a72?style=flat-square">
</p>

<p align="center">
  <a href="#windows-x64-stable"><b>Windows x64 Stable</b></a> ·
  <a href="mcp/README.md#windows">Codex setup</a> ·
  <a href="https://screencraft.mdnlabs.dev">Upstream website</a> ·
  <a href="CHANGELOG.md">Changelog</a>
</p>

<p align="center">
  <a href="#screenshots">Screenshots</a> ·
  <a href="#what-it-does">Features</a> ·
  <a href="#install">Install</a> ·
  <a href="#using-it">Using it</a> ·
  <a href="#shortcuts">Shortcuts</a> ·
  <a href="#how-it-is-built">How it is built</a> ·
  <a href="#development">Development</a> ·
  <a href="#license">License</a>
</p>

<br>

> **Not affiliated.** ScreenCraft is an independent, open project that is
> *inspired by* the idea behind [Screen Studio](https://screen.studio). It is not
> affiliated with, endorsed by, or connected to Screen Studio or its makers in any
> way. "Screen Studio" is a trademark of its respective owner. ScreenCraft contains no
> code, artwork or other assets from that product.

## Screenshots

The editor with a generated demo recording (a synthetic "app", not real footage): the Annotate panel,
and the six-track timeline (video, zoom, camera, notes, captions, music).

![The editor](docs/screenshots/editor.png)

Paused inside a zoom region; the cursor and click ripple are drawn by the same shader the exporter uses.

![Zoomed in the editor](docs/screenshots/editor-zoom.png)

Cursor and camera-motion settings:

![Cursor settings](docs/screenshots/editor-look.png)

## What it does

**Recording**
- Choose **Display**, **Window**, **Area** or **Camera** in the resizable recorder window.
  Resize it to wrap the controls into rows. In a short window, choose **More** for
  inputs, output quality and projects. Use **Back** or **Esc** to leave a picker.
  ScreenCraft remembers the window position and size. On Windows it checks the monitor's
  work area when restoring the window so the title bar stays accessible.
- In the Windows development build, click the eye beside **Record** to preview
  the selected source inside the recorder. Resize the panel for a larger view.
  The preview uses reduced resolution and shows the source before overlays.
  It does not record, start a stream, save frames or request audio.
  Choose **Back** or press **Esc** to return without clearing an area selection.
  Minimizing the recorder, hiding it in the tray or starting a recording closes
  the preview. If the selected window is minimized, restore it and reopen the preview.
- In **Window**, search by title, app or process ID. The list refreshes automatically.
  Click a row and choose **Select**, or double-click it. **Esc** keeps the previous source.
  Windows also lists inactive and minimized windows. Restore a minimized window manually
  before capture. In this development build, Windows Graphics Capture (WGC) follows the
  selected window even behind another app. Resizing fits the image into the original
  video dimensions with black bars when needed. Minimizing holds the last image while
  audio can continue. Closing the window ends capture. A separate dialog or pop-up
  may have its own window and be absent from the video. If WGC is unavailable,
  ScreenCraft reports an error without switching to desktop pixels.
  **0.5.0 Stable still records a fixed desktop rectangle.** Keep the window in place
  and uncovered when using that release.
- To capture one application's sound in the Windows development build, choose
  **Window**, select the window, then open the audio menu and choose **Selected app only**.
  Windows [process loopback](https://learn.microsoft.com/en-us/samples/microsoft/windows-classic-samples/applicationloopbackaudio-sample/)
  requires build 20348 or later. It includes the owning process and its children,
  so other tabs or windows sharing those processes can be audible. Audio rendered
  by an unrelated helper process may be absent. Toggle the microphone separately.
  The selected source feeds both recording and audio-capable live outputs.
  The editor uses the existing device-audio track. If capture fails, ScreenCraft
  stops without switching to all applications.
  Switching to a display or area with **App only** selected leaves device audio off.
  Choose **System audio** explicitly to capture all applications again.
- In **Area**, drag to select a rectangle. Press **Esc**, right-click or choose **Cancel**
  to dismiss the picker. Switching to another window also cancels the drag. After selection,
  press **Esc** in the idle recorder to clear the rectangle. Choose a new area before recording.
- **Stay on top** pins the recorder. **Compact** switches to a draggable panel during
  manual recording. Use the window icon beside the timer to expand or collapse it
  without interrupting capture. The **Stop** button saves the recording.
- MCP recordings always use a separate, visible recording indicator, regardless of these settings.
- System audio and the microphone as separate, time-aligned tracks; the camera is recorded to its own file.
- The pointer is not baked into the picture. Cursor motion, clicks and shortcuts are logged on the
  same clock so the editor can redraw, smooth and restyle them.
- Global shortcut: **⌘⇧R** on macOS, **Ctrl+Shift+R** elsewhere.

**Editing** (one window per project; unsaved edits are asked about before it closes)
- **Timeline:** video, zoom, camera, notes (annotations), captions and music tracks. Trim, split,
  reorder, duplicate, per-clip speed, idle fast-forward, speed ramps and freeze frames. Zooms are
  generated automatically the first time a recording opens.
- **Zoom and pan:** automatic regions from clicks and typing, or your own; follow the cursor or hold a point.
- **Cursor and motion:** size, four styles, smoothing, click effects, highlight, camera smoothness.
- **Appearance:** twelve procedural wallpapers (still or drifting / bokeh / waves / dust), gradient,
  colour or your own image, optional blur, padding, corners, shadow, watermark, and **device frames**
  (laptop, monitor, tablet, phone, browser).
- **Camera:** a bubble or side-by-side / large / camera-only layouts, changing over time in blocks.
- **Annotate:** text, arrows, boxes, circles, highlights, blur, pixelate and spotlight, dragged on
  the preview; on-screen **shortcut display**.
- **Captions:** on-device speech recognition with whisper.cpp (the model is downloaded once, audio
  never leaves the machine), SRT import / export, TikTok / classic / minimal styles.
- **Transitions** at cuts: dissolve, fade, flash, blur, slide, zoom.
- **Audio:** levels, **music** clips with fades and ducking under speech, and click / typing **sound effects**.
- **Crop, aspect ratio, presets, undo / redo and raw-file access.**
- **Laser pointer.** Choose **Laser** in the cursor panel and adjust its color and size.

**Export**
| Format | Video | Audio |
| --- | --- | --- |
| MP4 | H.264 through the operating system's own encoder (VideoToolbox on macOS, Media Foundation on Windows), or AV1 (rav1e) | Opus |
| WebM | AV1 (and VP9 when built with libvpx) | Opus |
| GIF | 15 fps, up to 540 px | none |

720p to 4K at 30 / 60 fps, four quality levels, optional motion blur and an optional **compress after
export** pass. A standalone **compressor** window re-encodes any H.264 MP4 smaller. Exports of the
software codecs are deterministic. ScreenCraft bundles **no H.264 codec**; see [COMPLIANCE.md](COMPLIANCE.md).

## Install

### Windows x64 Stable

Download [ScreenCraft 0.5.0 Stable for Windows 10 and 11 x64](https://github.com/anzory/ScreenCraft/releases/tag/v0.5.0)
from the fork's GitHub releases. The upstream website serves upstream builds.
The fork's Windows packages have the upstream update check disabled.

| File | Use |
| --- | --- |
| `ScreenCraft-0.5.0-Windows-x64.exe` | Per-user installer. The default destination is `%LOCALAPPDATA%\Programs\ScreenCraft`. SmartScreen may warn about the unsigned installer. |
| `ScreenCraft-0.5.0-Windows-x64-Portable.zip` | Extract all files into one directory and run `screencraft.exe` there. |
| SHA-256 in the release notes | Compare the package hashes against the results from PowerShell's `Get-FileHash -Algorithm SHA256`. |

Before upgrading from 0.5.0-rc.2, stop any recording or live stream and let
ScreenCraft finish saving. Choose **Exit ScreenCraft** in the system tray if
the running version has a tray icon, or quit from the recorder. Disconnect MCP
clients using the CLI before replacing the files. Update the desktop app and CLI
together, then reconnect the clients.

Both packages include the native CLI, publisher, private desktop demo, synthetic
benchmark helper and app-local x64 Visual C++ runtime. The live publisher runs
without Python or an external FFmpeg executable.

- Use the recorder and editor for display, window, area or camera capture and
  editable projects. In 0.5.0 Stable, screen capture uses DXGI Desktop Duplication and
  system audio uses WASAPI loopback. Ordinary window capture records the visible
  screen rectangle, including overlapping windows.
- Set up the installed CLI in Codex for capture controls, screenshots, markers,
  guided exports and synthetic checks. Recording requires explicit app permission.
  The Windows CLI lists [29 MCP tools](mcp/README.md#windows-app-controls).
  Check `get_capture_setup` before recording. Start and status return the
  [recording geometry](mcp/README.md#recording-geometry) resolved at startup.
  The synthetic Windows bench works while the app is closed and uses generated
  audio and optional loopback MJPEG. [Codex and MCP setup](mcp/README.md#windows)
- Connect a cooperating application on an inactive Win32 desktop. The experimental
  source receives only the published canvas and has no local audio or input
  overlays. MCP access requires a grant for the current connection.
  [Private desktop guide](private_desktop/README.md)
- Use **Live…** for single-viewer local WebRTC or MJPEG, RTMP(S), SRT caller
  output or the OBS Virtual Camera driver. SRT accepts a public host and port.
  MCP publishing requires a separate grant for the selected profile.
  [Live output guide](streaming/README.md)

### Windows source build

Build with Rust (MSVC toolchain, *Desktop development with C++*), CMake, LLVM and
NSIS. The development packaging script writes a per-user installer and an
adjacent portable ZIP. Use `-AppOnly` to build the app and native helpers without
packaging.

```powershell
powershell -ExecutionPolicy Bypass -File scripts\build-windows.ps1 -ReleaseDir dist
```

This creates a new `dist\0.5.0` directory with both packages and
`SHA256SUMS.txt`. Choose a different parent directory to keep multiple builds.

### Upstream macOS downloads

**One-line install (no macOS security prompt):**

```bash
curl -fsSL https://screencraft.mdnlabs.dev/install.sh | bash
```

Or download `screencraft_<version>.dmg` from the [upstream download page](https://screencraft.mdnlabs.dev/download),
open it and drag **ScreenCraft** onto **Applications**. The app is ad-hoc signed (not notarised), so
macOS blocks it the first time: **System Settings → Privacy & Security → Open Anyway**, or
`xattr -dr com.apple.quarantine /Applications/ScreenCraft.app`.

Requires macOS 15 (Sequoia) or newer; developed on Apple silicon.

| Permission | Why |
| --- | --- |
| Screen Recording | capturing the display, windows and areas (required) |
| Input Monitoring | noticing shortcuts and typing for auto-zoom (optional) |
| Accessibility | following the text caret while typing (optional) |
| Microphone / Camera | only when you turn them on |

macOS applies Screen Recording after a restart. The bundle is signed with a stable identity, so
permissions survive rebuilds.

### Linux source build

Build from source (needs `xdg-desktop-portal` with a ScreenCast backend and PipeWire at runtime):

```bash
sudo apt install build-essential cmake pkg-config libpipewire-0.3-dev libasound2-dev \
     libclang-dev libx11-dev libxtst-dev libxi-dev libwayland-dev libxkbcommon-dev
cargo build --locked --release -p screencraft -p screencraft-cli
./target/release/screencraft
```

The portal's own dialog picks the screen or window. Pointer position comes from the stream's cursor
metadata; clicks and key shortcuts are only available on X11 (Wayland has no global input hook for
normal applications), so click-based auto-zoom needs an X11 session.

### Build from source (macOS)

```bash
git clone --recurse-submodules https://github.com/anzory/ScreenCraft.git
cd ScreenCraft
./scripts/bundle.sh --install     # builds a release app and copies it to ~/Applications
open ~/Applications/ScreenCraft.app
```

Needs [Rust](https://rustup.rs), CMake and the Xcode command line tools. If `libvpx` is installed
(`brew install libvpx`) the bundle is built with VP9 export. `./scripts/dmg.sh` also builds the
installer, with the version in the filename.

## Using it

To let local MCP clients record with ScreenCraft, select **Allow agent recording**
in the recorder or in the editor's **Settings**. The native `screencraft-cli mcp`
uses the normal recorder and shows an MCP indicator with the recording controls.
See the [Windows, macOS and Linux setup instructions](mcp/README.md).

On Windows, [background checks over MCP](mcp/README.md#background-checks-on-windows)
work with the desktop app closed. They use synthetic audio data and optional
loopback MJPEG. Recorder and live streaming permissions stay unchanged.

Use the still camera button or **Ctrl+Shift+F8** to save a screenshot. An MCP client
can also [save a frame at a marker or export marked frames](mcp/README.md).
**Live…** shares the current capture with a local viewer or a configured destination,
with optional simultaneous recording. The Windows installer includes the
[native publisher](streaming/README.md). MCP streaming requires separate permission
for the selected profile.

On Windows, choose **Window → Private desktop…** to connect to a cooperating
application on an inactive Win32 desktop. The [two-window demo and integration guide](private_desktop/README.md)
explain how to share a canvas and record it without capturing local input.

1. Pick **Display / Window / Area**, choose the camera and audio inputs, press **Record** (or the
   shortcut). Press **Stop** in the bar, or use the shortcut again.
2. The recording normally opens in the editor with zooms generated from your clicks and typing.
   For [background recordings on Windows](#windows-system-tray), open **Recent projects** in the tray.
3. Adjust the look, trim and split, add annotations, captions and music, then **Export**.

Recordings live in `~/Movies/ScreenCraft` (`Videos\ScreenCraft` on Windows and Linux) as
`<name>.screencraft` folders; the location can be changed from the **Projects** menu. 0.3 recordings
open as they are.

### Windows system tray

Click the ScreenCraft icon near the clock to show or hide the recorder. Hover for
the capture source and status. The badge is white when idle, red for recording,
green for streaming, orange for both and yellow when the recorder needs attention.

Right-click to choose a **Capture source**, start or stop recording, take a screenshot,
open **Recent projects** or the recordings folder, or change **Allow agent recording**.
**Start stream (Live settings)…** opens the settings for review. **Stop stream** keeps
any local recording running. **Stop recording and stream** ends both.

Once a manual recording starts, you can hide the recorder without stopping it. MCP recordings
and live streams require visible controls. A recording started from the hidden recorder
shows the countdown and normally returns to the tray after saving, without opening the editor.

Right-click and choose **Settings…** to change these defaults. The settings
window opens from the tray and fits within the monitor's work area above the
taskbar.

- Under **System tray**, minimizing hides the recorder and closing an idle recorder
  quits. Enable **Close the recorder to the tray** to keep it running. You can also
  return to the tray when the last editor closes. To quit, stop any recording or
  stream, wait for saving to finish and choose **Exit ScreenCraft** in the tray.
- Under **Startup**, **Start with Windows** is off until you enable it for your
  account. **Start ScreenCraft in the system tray** separately controls whether the
  recorder starts hidden. `screencraft.exe --startup` uses that preference at sign-in.
  `screencraft.exe --tray` starts hidden. Both leave an existing instance as it is.
- **Allow only one instance of ScreenCraft** is on by default. Opening ScreenCraft
  again shows the existing recorder. Even if you allow more instances, only the
  first handles global shortcuts and [MCP commands](mcp/README.md#windows-app-controls).

The Windows app starts without a console in both debug and release builds.
For troubleshooting, open `%LOCALAPPDATA%\ScreenCraft\Logs\ScreenCraft.log`.
It records startup, shutdown and selected diagnostic events with UTC timestamps
and process IDs. Each file is limited to 1 MiB. The previous file is kept as
`ScreenCraft.previous.log`. ScreenCraft continues to run if the log is unavailable.
The MCP server keeps its standard input and output for the client.

### Shortcuts

`Space` play / pause (hold for 2×) · `S` split · `Z` add a zoom · `Delete` remove the selection ·
`⌘D` duplicate · `Q` / `E` start / end · `A` / `D` previous / next zoom · `←` `→` step a frame ·
`⌘Z` / `⇧⌘Z` undo / redo · `⌘S` save · `⌘E` export · `⌘A` select all zooms ·
`Ctrl/⌘ + scroll` zoom the timeline · `⌘⇧R` / `Ctrl+Shift+R` start / stop recording

## How it is built

| Crate | What it does |
| --- | --- |
| `screencraft-core` (`crates/core`) | Pure Rust: project model, spring physics, timeline mapping, auto-zoom generation, per-frame camera / cursor render track. |
| `screencraft-capture` | ScreenCaptureKit, Windows Graphics Capture for individual windows, DXGI Desktop Duplication for displays and areas, PipeWire + portal, constant-frame-rate resampler, cursor / click / key logging. |
| `screencraft-audio` | cpal microphone and loopback streams on a shared clock, and the pure `StreamAligner` that turns timestamped blocks into gap-free 48 kHz stereo. |
| `screencraft-encode` | Sans-I/O: BGRA to I420, AV1 / VP9 and Opus encoders, the operating system's H.264 (VideoToolbox / Media Foundation), MP4 and WebM muxers that emit `WriteAt` operations, an MP4 demuxer (including fragmented MP4) and the `Exporter` state machine. |
| `screencraft-render` | The wgpu compositor (WGSL), the CPU-side scene builder and the tiny-skia overlays (device frames, annotations, captions). Shared by the preview and the exporter. |
| `screencraft-engine` | The recording session (screen, audio, camera), project packages, frame / audio sources, the soundtrack mixer, and the export, GIF and compressor jobs. |
| `screencraft-desktop` | Cooperative Win32 desktop publisher SDK and two-window sample. |
| `screencraft-stream` | Isolated Rust live publisher with a bounded feed, local viewers and network outputs. |
| `screencraft-bench` | Resource-limited synthetic audio and MJPEG checks for Windows, accessible via CLI and MCP. |
| `screencraft` (`crates/app`) | The egui application, plus `screencraft-shot`, a headless screenshot tool. |

Things worth knowing:

- **One timeline.** Every stream is stamped on a single monotonic clock; time zero is the first
  video frame, and the audio aligners pad or trim to it.
- **Sans-I/O muxing.** `Exporter` takes frames and PCM and returns `WriteAt { offset, data }`
  operations. Files, memory buffers and threads belong to the caller (`FileSink`, `MemorySink`,
  `ThreadedExporter`), which is what makes the output reproducible and easy to test.
- **No web view.** The whole UI is egui; a worker thread decodes the recording and the compositor
  draws exactly what the exporter will.
- **No bundled H.264.** Encoding and decoding use the operating system's licensed codec.
- **Wallpapers and cursors** are generated procedurally; no third-party artwork is bundled.

A `.screencraft` package contains `screen.mp4` (H.264 video plus one Opus track per audio source),
`camera.mp4` (when the camera was on), `input.json` (cursor, clicks, keys), `project.json` and any
music files you added.

## Development

```bash
cargo test --workspace --release        # unit and end-to-end tests (needs a GPU adapter for render tests)
cargo build --release -p screencraft-stream -p screencraft-desktop  # native helpers
cargo run --release -p screencraft      # run the app
cargo run --release -p screencraft-engine --example make_demo -- /tmp/demo     # synthetic recording
cargo run --release -p screencraft --bin screencraft-shot -- out.png --open /tmp/demo/Demo.screencraft --dark
cargo run --release -p screencraft-engine --example export -- /tmp/demo/Demo.screencraft out.mp4 h264 1080 30
python3 scripts/gen-notices.py          # refresh THIRD-PARTY-NOTICES.md after dependency changes
```

Build with `--features vp9` (and `VPX_STATIC=1`, libvpx installed) to enable VP9.

Environment variables for testing: `SCREENCRAFT_RECORDINGS_DIR` (library folder),
`SCREENCRAFT_OPEN` (open a package at start), `SCREENCRAFT_AUTORECORD=<seconds>` (record the main
display, report, quit).

### Branches in this fork

In `anzory/ScreenCraft`, `main` mirrors the `main` branch of `MarshallNickolauson/ScreenCraft`.
Use `develop` for work on the fork, including MCP recording control and Windows fixes.
To bring in upstream changes, fast-forward `main` to `upstream/main`, then merge `main`
into `develop` and run the relevant tests. For an upstream pull request, start a topic
branch from `upstream/main` for the individual fix or feature.

## License

This project is licensed under the MIT License. By using this software, you agree that the authors are not liable for any issues, damages, or claims arising from its use.

See [LICENSE](LICENSE) for the full text, [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md) for the open-source
components ScreenCraft uses, and [COMPLIANCE.md](COMPLIANCE.md) for the legal and compliance guide. The
[website](https://screencraft.mdnlabs.dev) has the privacy policy, terms and cookie policy.

## Known limitations

- Windows and Linux are much less tested than macOS. The Windows H.264 path (Media Foundation) is new.
- Linux has no operating-system H.264, so recordings cannot be edited there yet; click and key
  logging works only on X11.
- HEVC export / compression is not built; the compressor reads H.264 MP4s and carries Opus audio only.
- Large sources (5K+) decode slower than real time when scrubbing.
- No code signing or notarisation; macOS and Windows will warn on first launch.

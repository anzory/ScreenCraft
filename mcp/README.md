# Control ScreenCraft from an MCP client

For [synthetic background checks on Windows](#background-checks-on-windows), start
only the MCP server. Before your first **recording**, choose the capture mode
(Display, Window, Area or Camera) and inputs in ScreenCraft. Select **Allow agent
recording** in the recorder or the editor's **Settings**. The permission is off
on a new installation and your choice is saved across restarts. Enabling it lets processes
running as your user control the recorder in the same desktop session on Windows, or via
your private local socket on macOS and Linux.

Configure your MCP client to launch the installed `screencraft-cli` executable with
the single argument `mcp`, using stdio. The two processes communicate locally. The
recording belongs to the desktop app and continues between calls and if the client exits.

## Windows

The [fork's Windows x64 Stable release](../README.md#windows-x64-stable)
ships the CLI beside ScreenCraft in both the per-user installer and portable ZIP.
Before upgrading, quit the app with **Exit ScreenCraft** from the tray when
available and disconnect clients using the old CLI. Replace the app and CLI
together, then reconnect the clients.

Register the installed CLI in Codex from PowerShell.

```powershell
$screenCraftCli = Join-Path $env:LOCALAPPDATA 'Programs\ScreenCraft\screencraft-cli.exe'
codex mcp add screencraft -- $screenCraftCli mcp
codex mcp get screencraft
```

For the portable ZIP, set `$screenCraftCli` to the absolute path of
`screencraft-cli.exe` in the extracted folder. Keep all the native helpers
beside it. If Codex already has a `screencraft` entry for another installation,
use a different server name or remove that entry before running `codex mcp add`.
Start a new Codex session after registration.

With the desktop app closed, ask Codex to call `list_bench_scenarios`, run
`start_bench` with `{"scenario":"audio","seconds":5}`, poll
`get_bench_status` with the returned ID, then retrieve `get_bench_report`.
For the optional synthetic video check, select `audio_mjpeg`. Both scenarios
run without recorder or stream permission.

For desktop capture with **0.6.0 Stable**, open ScreenCraft manually or use the
[app controls](#windows-app-controls), then enable **Allow agent recording**
on the recorder bar or in the tray.
Both [private desktop connections](#private-desktop-on-windows) and
[live profiles](#live-output) require separate grants.

For a source checkout, install the native prerequisites and run these commands
from the repository root. [Windows source build](../README.md#windows-source-build)

```powershell
powershell -ExecutionPolicy Bypass -File .\scripts\build-windows.ps1 -AppOnly
codex mcp add screencraft -- (Resolve-Path .\target\release\screencraft-cli.exe).Path mcp
```

### Windows app controls

Use the desktop app and CLI from the same **Windows 0.6.0 Stable** package in
one directory. Reconnect your MCP client after replacing the CLI. This CLI
always lists **29 tools**, even when ScreenCraft is closed or agent recording
is off. It checks support and access when you call a tool. Listing tools
doesn't start ScreenCraft or grant permission.

| Tool | Result |
| --- | --- |
| `get_app_status()` | Reports `running`, `tray_hidden`, `agent_recording_allowed` and `connected`, plus versions and control capabilities when known. |
| `launch_app()` | Starts the adjacent `ScreenCraft.exe --tray` and returns `started` and app status. An existing instance keeps its visibility. |
| `show_panel()` | Asks the running primary instance to show the recorder. This can change focus. `panel_requested` confirms the request only. |

Call `get_app_status` first. If the app is closed, call `launch_app`. If you
need to review inputs or enable **Allow agent recording**, use `show_panel`
or the [tray menu](../README.md#windows-system-tray). Only the primary instance
accepts MCP commands. These three tools work without recording permission.

Before capture, check that `connected` and `control_compatible` are true and
that `supported_desktop_tools` includes the command you need. A running app
can have recording disabled. Older apps may be undetectable with access off
and may report no tray state or version. Open those apps manually.

## macOS and Linux source setup

The macOS bundle ships the CLI at `ScreenCraft.app/Contents/MacOS/screencraft-cli`.
Grant Screen Recording permission to ScreenCraft. On Linux, complete the desktop
portal's source selection if prompted. For a source checkout on either platform:

```sh
cargo build --locked --release -p screencraft --bin screencraft -p screencraft-cli --bin screencraft-cli -p screencraft-stream
codex mcp add screencraft -- "$PWD/target/release/screencraft-cli" mcp
./target/release/screencraft
```

## Background checks on Windows

Start `screencraft-cli.exe mcp` over stdio. Keep the matching `screencraft-bench.exe`
beside the CLI. These tools are available with ScreenCraft closed or agent
recording disabled. No desktop permissions are needed or changed. The optional
`audio_mjpeg` scenario also requires the adjacent `screencraft-stream.exe`.

| Tool | Purpose |
| --- | --- |
| `list_bench_scenarios()` | Discover installed scenarios and duration limits. |
| `start_bench(scenario?, seconds?)` | Start a synthetic check asynchronously. Save the returned `run_id`. Defaults to `audio` and 5 simulated seconds per case. |
| `get_bench_status(run_id?)` | Poll stage, completed audio cases (0–4) and job measurements. Omit the ID for the latest run in this session or `idle`. |
| `stop_bench(run_id)` | Stop the latest run owned by this connection. Repeating the request for the same run returns its terminal state. |
| `get_bench_report(run_id)` | Retrieve a terminal run and its measurements. An interrupted run may have a null `report`. |
| `list_bench_reports(limit?)` | Read summaries, newest first. Defaults to 10, range 1–50. |

For example, send the following arguments to `start_bench` and poll
`get_bench_status` with the returned ID until the state leaves `running`.

```json
{"scenario":"audio_mjpeg","seconds":10}
```

`audio` runs four simulated sample-clock checks. `audio_mjpeg` follows them
with four test images through a private local viewer. The duration is 1–60
simulated seconds **per audio case**. The server accepts no external destinations,
file paths, device settings or limit overrides. The [bench](../crates/bench/README.md)
applies idle priority, a 10% CPU cap, a 256 MiB job memory limit and a 30-second
watchdog. Only one benchmark runs per Windows session. If the machine is busy,
the check can pause or end as `incomplete`.

Terminal states are `passed`, `failed`, `incomplete` and `stopped`. Closing the
stdio connection cancels its active benchmark. Existing desktop recordings and
streams continue. The CLI keeps up to 50 completed MCP runs under
`%LOCALAPPDATA%\ScreenCraft\bench-reports`. Other clients running as the same
Windows user may read these reports. If saving fails, `history_error` explains
why. Retrieve the latest result before starting another run or disconnecting.

## Recording

The **Windows 0.6.0 Stable CLI** keeps its [tool list](#windows-app-controls)
fixed. The **macOS and Linux CLIs** adjust the list to
the running app and notify clients when it changes. When the app is closed
or access is off, those CLIs still list the three basic recording commands.
An incompatible protocol hides desktop commands on those CLIs. Installed
Windows background checks work independently.

With any CLI, apps that predate capability discovery support only
`start_recording`, `get_recording_status` and `stop_recording` over MCP.

| Tool | Result |
| --- | --- |
| `get_capture_setup()` | Reads the selected mode and inputs, global logical bounds, display-relative physical pixels, scale and expected output dimensions. Check `source_error` and any `warning` before recording. |
| `take_screenshot(filename?, format?, return_preview?, include_cursor?)` | Saves a PNG or lossless WebP, returns its path, pixel dimensions and optional JPEG preview. Windows and macOS. |
| `preview_capture()` | Returns a JPEG image of the idle recorder’s selected picture, with native and preview dimensions. Windows and macOS. |
| `list_displays()` | Lists available displays with `display_id`, `name`, `width`, `height` in physical pixels, and `is_primary`. |
| `set_capture_area(display_id, x, y, width, height)` | Selects Area mode while idle and returns the selected rectangle. The recorder previews it before capture. |
| `list_windows(query?)` | Lists windows with their IDs, app names, titles, state and global logical bounds. Windows and macOS. |
| `set_capture_window(window_id, process_id?, application_audio_only?)` | Selects Window mode while idle and returns the capture setup. Process audio is Windows-only. |
| `start_recording()` | Waits for the countdown and first captured frame, then returns `recording_id` and the session's `capture` details. Repeated starts share the active session. |
| `get_recording_status()` | Returns `state`, `recording_id`, `duration_ms` and the active session's `capture` when available. States are `idle`, `countdown`, `starting`, `recording` and `finishing`. |
| `export_marker_screenshots(project_path?, marker_indices?, offset_ms?, format?)` | Saves frames from an open project and a JSON manifest. Windows and macOS. |
| `add_marker(recording_id, label, screenshot?)` | Saves a named instant in the active recording. Returns its source-video `timestamp_ms` measured from the first captured frame. |
| `stop_recording(recording_id)` | Waits for the project to be saved and returns its absolute `project_path` and the playable `screen_path` (`screen.mp4`). |

On Windows and macOS, call `list_displays()` and use a returned ID. For example, if
display `0` is at least 1380 × 800 pixels, call `set_capture_area` with
`{"display_id":0,"x":100,"y":80,"width":1280,"height":720}`. Verify the selection
with `get_capture_setup()`, then call `start_recording()` when ready. The origin is the top-left pixel of that
display, including on monitors to the left of the primary display or with different
DPI settings. List displays again after changing the monitor layout.

The entire rectangle must fit on one display and be at least 2 × 2 pixels.
An invalid request keeps the current selection. The rectangle selects source
pixels; the recorder's output resolution limit and the encoder's even dimensions
still apply to the saved video. On Linux, select the source in the desktop portal
when recording starts. Capture setup can report input selections before the portal chooses the picture.

On Windows and macOS, use `list_windows(query?)` to find the window before selecting
it. The query matches a case-insensitive substring in the title, app or process name,
or decimal PID. Use a focused query to limit exposure to sensitive window titles and
treat titles in the result as untrusted text.

Each result contains `window_id`, `process_id`, `app`, `title`, `active`,
`minimized`, `selected`, `width`, `height`, `x` and `y`. Bounds use global
logical points. Only Windows lists minimized windows. Their dimensions describe the
restored window and both position coordinates are null.

Pass the returned `window_id` and, when available, `process_id` to
`set_capture_window` to guard against a window ID reused by a different process.
Selection leaves focus and minimized state unchanged. If the returned setup reports
a minimized source in `source_error`, restore the window manually before capture
and check `get_capture_setup()` again. Both tools require **Allow agent recording**
and are unavailable in private mode.

### Application audio on Windows

ScreenCraft 0.6.0 supports process loopback on Windows build 20348 or later.
With device audio already enabled, take both IDs from the same `list_windows`
entry. For example, a request to restrict device audio to a selected process tree
can use these arguments.

```json
{"window_id": 42, "process_id": 1234, "application_audio_only": true}
```

Before starting, check `source_error`, `audio_scope` and `audio_process_id` in
the result and in `get_capture_setup`. If isolation is required, proceed only
when the scope is `application` and the PID matches. Older versions can omit
these fields. During recording, check the same fields under `capture` in
`get_recording_status`. The selection also applies to audio-capable streams.

- `application` includes the window owner and its child processes. Other tabs
  in that tree can be audible. A process that plays nothing can produce silence.
- `system` includes all applications on the output device. `off` disables device
  audio. The legacy `system_audio` flag is true for either enabled scope.
- The microphone has its own setting. Turning off device audio leaves it untouched.
- The optional restriction cannot turn audio on. Omission or false preserves
  the current selection. The restriction follows subsequent window picks and
  disables device audio on display/area capture until a local audio selection
  or a restart. The request never changes saved audio preferences.

### Recording geometry

Before calling `start_recording`, use `get_capture_setup` to check the selected
source, bounds, inputs, `source_error` and any `warning`. Resolve source errors
before recording. If authorized, `preview_capture` can show the selection while
idle. Its image may contain private information.

**Check the reported behavior, especially when using an older Windows recorder.**
In the previous 0.5.0 Stable release, window capture records a fixed desktop rectangle. Moving the
window leaves the crop in place and covering windows can appear in the video.
When setup omits `capture_behavior`, assume this limitation until verified.

ScreenCraft 0.6.0 uses Windows Graphics Capture (WGC) for `window` sources.
With `capture_behavior: "window"` and `occlusion_sensitive: false`, moving or covering
the selected window does not change the target. Separate dialog windows may be
excluded. Resizing fits the image into a fixed video canvas. Minimizing holds the
last picture while audio may continue. Closing the source ends capture. Check
`audio_scope` separately. WGC failure never switches the source to a desktop crop.

After the first frame, `capture` retains the source geometry at startup. Poll
`get_recording_status` for current window bounds. In this example the window
started on a monitor left of the primary display at 150% scaling, then moved.

```json
{
  "mode": "window",
  "window_id": 42,
  "window_title": "Editor",
  "audio_scope": "system",
  "display_id": 2,
  "bounds": {
    "x": -2400, "y": -240, "width": 1920, "height": 1080,
    "units": "physical_pixels", "origin": "virtual_desktop"
  },
  "logical_bounds": { "x": -1600, "y": -160, "width": 1280, "height": 720 },
  "display_pixel_area": { "display_id": 2, "x": 160, "y": 120, "width": 1920, "height": 1080 },
  "pixels_per_point": 1.5,
  "output": { "width": 960, "height": 540, "fps": 60 },
  "capture_behavior": "window",
  "occlusion_sensitive": false,
  "window_state": "available",
  "current_window_bounds": {
    "x": 20, "y": 40, "width": 1000, "height": 800,
    "units": "physical_pixels", "origin": "virtual_desktop"
  },
  "warning": "Windows Graphics Capture follows the window. Resizing preserves its aspect ratio within the fixed video size, adding black bars as needed. Minimizing pauses video updates while audio can continue. Closing the window ends capture. System audio includes other apps."
}
```

- `bounds` uses global Windows physical coordinates. The primary monitor starts at
  (0, 0). Right and bottom edges are exclusive. `display_pixel_area` uses the
  selected monitor's origin, just like `set_capture_area`. `logical_bounds` uses
  global logical points. `output` gives encoded dimensions and configured FPS.
- `current_window_bounds` is sampled at query time and can differ from the last
  delivered frame. It is omitted for `minimized` and `unavailable` window states.
  A window spanning monitors can have initial `bounds` without `display_pixel_area`.
- `mode` identifies a `display`, `area`, `window`, `camera` or `private_desktop`.
  A camera and a private desktop feed have no local screen rectangle. On macOS,
  window capture uses a window filter and logical bounds describe its initial
  position. On Linux, `portal` leaves the desktop source choice to the portal.
- `occlusion_sensitive` describes whether other windows can appear over the
  source. It does not detect current overlap. Unknown coordinates or sensitivity
  are null. The session keeps `capture` through finalization and drops it on stop.
  Older versions can omit `capture`. Never assume missing bounds mean full screen.

### Screenshots

The still camera button saves a PNG in **Screenshots** under the recording folder and copies it
to the clipboard. The default shortcut is Ctrl+Shift+F8 (Command+Shift+F8 on macOS).
Change `screenshot_hotkey` in settings.json with the app closed, or set it to an empty string
to disable it. MCP never changes the clipboard. For example, call `take_screenshot` with
`{"filename":"before-formatting","format":"png","return_preview":true}`.
Omit the name to generate a unique one. Existing files are never replaced. Idle shots bypass
the video size limit. During a recording the latest uncompressed source frame is saved at
capture resolution, with its own `frame_ms`. Editor effects are absent. On Windows,
`"include_cursor":true` adds the current pointer to a screen shot. It defaults to false.
WGC window screenshots use the selected window's own pixels. Display and area
screenshots include any windows covering the selected region.

The separate `preview_capture` tool uses the same capture backend, selected source and output size limit as recording. The longest side of the returned image is at most 800 pixels. It opens no audio streams and saves no package. The returned picture can contain the visible contents of the selected window or area.

Pass `screenshot: true` to `add_marker` to save a PNG immediately. Check the returned
`screenshot` and `screenshot_error` before retrying. If file writing fails the marker still exists.
For existing recordings open the saved project and call `export_marker_screenshots` with
`{}` or e.g. `{"marker_indices":[0,2],"offset_ms":-100,"format":"webp"}`.
Supply the absolute `project_path` if several are open. This uses the decoded original video,
before edits. Indices start at zero. Times are clamped to the first and last samples. Each
export creates a unique sibling directory with numbered images and a manifest of labels,
requested times, frame indices and actual sample timestamps.

Call `add_marker` when an event becomes visible, using the ID from `start_recording`. Each call adds one marker. The saved package keeps them in `project.json` under `markers` as `{ "timestampMs": 1234, "label": "Menu opened" }`. Cuts and playback speed changes preserve the original source times.

When an agent starts a recording, ScreenCraft switches to its MCP indicator for the
three-second countdown without requesting keyboard focus. It says that an agent
is using MCP and whether it will record the screen or the camera. Select **Cancel**
to cancel the pending start. After the first captured frame, the bar switches to a
panel with the MCP label, elapsed time and **Stop**. Select **Stop** to save.

The indicator requests an always-on-top window independently of the user's **Compact**
and **Stay on top** preferences. ScreenCraft keeps it visible until
saving finishes. ScreenCraft stops and saves if the controls no longer fit or the
desktop reports that the bar was minimized or fully covered. Window visibility reporting
depends on the desktop environment. Windows and macOS request exclusion of the
recorder window from screen capture. On Linux the bar can appear in a recording
of the entire display.

On Windows 0.6.0 Stable, a hidden recorder reappears for the countdown.
The tray cannot hide an MCP recording or a live stream. Clearing **Allow agent
recording** on the panel, in settings or in the Windows tray cancels an MCP
countdown, stops and saves an active MCP recording and ends agent streams.
A recording started by the user keeps its original controls when
a client queries or joins it.

The recording has no preset duration. After a manual Stop the same ID retrieves the
saved paths for the lifetime of the app instance, including while a newer session is
running. Discarded and unknown IDs return an error. When access is off or the app is
closed, the CLI reports how to enable it.

## Guided variants on Windows and macOS

Open a saved recording in ScreenCraft and keep **Allow agent recording** enabled.
`export_guided_variants` reads the saved project and media of an open editor and uses the
normal ScreenCraft compositor. If exactly one project is open, omit `source_project`.
Otherwise pass the absolute path of the intended open `.screencraft` folder. Choose
**Open project folder…** in **Projects** to open a package outside the recordings folder.

Example tool arguments for a recording longer than 5 seconds:

```json
{
  "output_name": "save-guide",
  "resolution": 720,
  "fps": 30,
  "variants": [
    {
      "locale": "en",
      "cues": [{
        "source_ms": 4000,
        "resume_ms": 5000,
        "anchor": {"x": 0.18, "y": 0.22},
        "cards": [
          {"text": "Open the File menu", "hold_ms": 1500},
          {"text": "Save the project", "key": "Ctrl + S", "hold_ms": 1800}
        ]
      }],
      "cover": {"cue_index": 0, "card_index": 1}
    },
    {
      "locale": "ru",
      "cues": [{
        "source_ms": 4000,
        "resume_ms": 5000,
        "anchor": {"x": 0.18, "y": 0.22},
        "cards": [
          {"text": "Откройте меню «Файл»", "hold_ms": 1700},
          {"text": "Сохраните проект", "key": "Ctrl + S", "hold_ms": 1800}
        ]
      }],
      "cover": {"cue_index": 0, "card_index": 1}
    }
  ]
}
```

Moving footage plays at 1.5×. At each `source_ms`, the recording holds on that source frame
while the cards replace one another in order. The anchor uses fractions of the original
recording from its upper-left corner. After the last card, playback resumes at `resume_ms`,
which defaults to `source_ms`. Set a later resume time to skip the wait between an action
and its result. Both times must be in the same enabled motion clip, with resume at or after
the cue. Cues must be in increasing source order and cannot overlap a previous cue's skip.
The cover selects one rendered video frame near the middle of the specified card. Both cover
indices are zero-based.

A successful call returns absolute paths to the output directory and to each `.screencraft`
package, H.264 `.mp4`, and lossless `.webp` cover. It also reports frame index, dimensions,
duration, and FPS. The output directory is created beside the source package and must be new.
`output_name` takes 1–64 ASCII letters, digits, hyphens or underscores and starts with a letter
or digit. The source and existing files stay intact. ScreenCraft removes its new outputs if
the export fails, the client cancels, or permission is revoked during export.

Each package has its own media and writable `project.json`. Open it through **Projects → Open
project folder…**. Select a guided card on the **Notes** track to edit its text, key label and
hold duration in **Annotate**. Drag the card in the preview to reposition the pointer. The
card's timing follows its associated **Freeze** clip. Re-export using the editor's **Export**
control after changes. In `project.json`, that association is `guideSliceId` on the `guide`
annotation. The freeze clip stores the exact held timestamp in `freezeSourceMs`; its output
length is `(sourceEndMs - sourceStartMs) / timeScale`.

The tool accepts up to four variants, up to 32 cues per variant, and up to four cards per cue.
A card holds for 250–30,000 milliseconds, contains up to 160 supported font characters across
up to four explicit lines, and has an optional key label of up to 24 characters. Each variant can contain up to five minutes of
holds and fifteen minutes of playback. The original recording can be up to fifteen minutes.
Export supports a shorter side of 360–1080 pixels and 24–60 FPS, defaulting to 720 pixels and
30 FPS. Only one guided export can run at a time.

## Private desktop on Windows

Connect a [private desktop publisher](../private_desktop/README.md) from
**Window → Private desktop…** in the desktop app. Enable both **Allow agent recording**
and the source-specific **Allow MCP capture of this source until disconnected**.
MCP cannot submit a session code, select a desktop by name or use `set_capture_area`
to switch this source to a visible display.

Check `get_capture_setup` for `mode: "private_desktop"`, a null display ID and
no source error. Use `preview_capture`, `take_screenshot`, `start_recording`,
`add_marker` and `stop_recording` as usual. Leave `include_cursor` off. Live
output requires the additional profile grant. Local audio and overlays are disabled.
If the publisher disconnects, ScreenCraft stops capture and saves the existing
recording. Reconnect in the app before starting another capture.

## Live output

The installer includes the [native publisher](../streaming/README.md). In addition to recording access, enable
**Allow MCP streaming with this profile until exit** in **Live…**. The client can only use
that selected profile. Authorization resets on a profile change or application exit.

| Tool | Purpose |
| --- | --- |
| `list_stream_profiles()` | Profiles and selected settings. No destination URLs or keys. |
| `get_stream_setup()` | Selected source and inputs, runtime presence and profile permission. |
| `start_stream(profile, record_locally?)` | Begin publishing, optionally creating a recording. Attaches to an active recording. Returns a stream ID and initial state. |
| `get_stream_status()` | Poll for `live`, `reconnecting`, `failed` or `stopped`. The start response alone does not confirm delivery. |
| `get_stream_preview(stream_id)` | JPEG preview of the source before live overlays and encoding. |
| `set_stream_audio(stream_id, microphone_percent, system_percent)` | Set both output gains from 0 to 100. Only already captured inputs can be heard. |
| `stop_stream(stream_id)` | End the authorized broadcast. Local recording, if any, continues. |

Start the default local profile with `{"profile":"Local","record_locally":true}`.
Wait for `live`, then use the returned recording ID for markers. Call `stop_stream`
and `stop_recording` separately. Viewer links are available only in the desktop app.

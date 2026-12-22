# Win32 private desktop source

ScreenCraft can record a canvas shared by an application on a separate, inactive
[Win32 desktop](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-createdesktopw).
This is an experimental Windows source. The application supplies its rendered
pixels or a list of its own windows. The publisher draws those windows onto a
canvas in the specified order. It does not mirror a whole desktop by name.
Win+Tab virtual desktops, attaching to unrelated processes and secure desktops
are outside this mode.

## Run the two-window demo

1. Build or run this branch's Windows ScreenCraft application.
2. From the repository root, open a terminal and run
   `python -B private_desktop/demo.py --seconds 90 --fps 30`.
   Use Windows Python 3.10+ with its standard library. The sample reuses the
   local [desktop lifecycle helpers](../research/desktop-probe/probe.py).
3. In ScreenCraft click **Window → Private desktop…**. Paste the 32-character
   code printed in the terminal. Click **Connect and preview**. Confirm that
   the two overlapping windows are visible and choose **Done**.
4. Save a PNG with the camera button or **Ctrl+Shift+F8**. Click **Record**,
   then **Stop** to open the editable project. The terminal prints a summary
   when the demo finishes. The source closes automatically. Ctrl+C ends it early.
5. For [MCP](../mcp/README.md#private-desktop-on-windows), enable **Allow agent
   recording** on the bar and **Allow MCP capture of this source until disconnected**
   in the connection window. The separate Live profile grant still applies.

The sample creates a uniquely named temporary desktop and starts only its own
GDI fixture there. No desktop switch or input simulation is used. It checks the
background, both windows, their overlap and an animated counter before and
after publishing each frame. It skips a rejected frame and retries at a later
interval. Five consecutive incomplete frames stop the demo.

## Integrating a desktop application

Ship `producer.py` with the application that owns the windows. Construct, use
and close one publisher on the same worker thread on that application's
non-input desktop. Keep the UI thread pumping messages. Use a fixed even
canvas size of 64–4096 pixels per side, up to 8,847,360 pixels in total.
After the first successful publication, show the code to the local operator.

```python
from producer import DesktopPublisher, IncompleteFrameError

def share(stop, back_to_front, show_code, valid_frame):
    with DesktopPublisher(1280, 720) as source:
        announced = False
        while not stop.is_set():
            try:
                source.publish_windows(back_to_front(), validate=valid_frame)
            except IncompleteFrameError:
                # The previous complete frame remains available.
                stop.wait(1 / 30)
                continue
            if not announced:
                show_code(source.code)
                announced = True
            stop.wait(1 / 30)
```

- `back_to_front()` returns a list of this process's stable HWND integers.
  Supply popups explicitly. Keep the windows alive during each call. Hidden
  and minimized windows are skipped. The origin is (0, 0) in the publisher's
  coordinates. Set the host's DPI awareness consistently before creating windows.
- `valid_frame(pixels)` receives immutable top-down BGRA bytes. Return false to
  reject incomplete rendering before publication. This optional check should
  use landmarks specific to your application. ScreenCraft cannot infer whether
  a partially painted application is correct from arbitrary pixels.
- [PrintWindow](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-printwindow)
  is synchronous. A hung window can block the writer. Keep it off the UI thread.
  Layered windows, shadows and hardware-accelerated surfaces may be incomplete.
  For an application with a renderer of its own, use
  `source.publish_bgra(pixels)` instead. Supply exactly `width * height * 4`
  bytes. The publisher converts the canvas to opaque alpha.
- Publish a heartbeat frame at least once per second even for an idle source.
  ScreenCraft rejects inactive or stale frames after two seconds without a
  fresh timestamp. A normal close sets the inactive flag immediately. A
  disconnected recording finalizes the frames already received. The
  application stays in private mode until a different source is chosen.
  Frame rate settings determine the video cadence. Repetition of the latest
  complete frame is possible when the producer is slower.
- The recording excludes the local cursor, keyboard, clicks, camera, microphone
  and system audio. Outputs that require an audio track can carry silence.
  The original input preferences are preserved for other sources.
- The reader opens only the local mapping selected by the user. Protect the
  session code like a private link. ScreenCraft keeps it in memory and omits
  it from project files, settings and MCP responses. Named objects inherit
  the producer's Windows access controls. Use this IPC mechanism only between
  applications you trust.

## Frame format

A local named file mapping `Local\ScreenCraft.Desktop.<code>` is protected by
a named mutex with the suffix `.Mutex`. The code is 32 lowercase hexadecimal
characters. Readers lock the mutex with a bounded wait, verify the header,
copy pixels, then release the mutex before scaling or encoding. All integers
are little endian. One complete image follows a 64-byte header.

| Offset | Type | Field |
| --- | --- | --- |
| 0 | 8 bytes | ASCII `SCPRIV01` |
| 8, 12, 16 | u32 each | Width, height, stride in bytes (width × 4) |
| 20 | u32 | Producer PID |
| 24 | u64 | Sequence from 1, advanced only after a complete frame |
| 32 | u64 | Producer GetTickCount64 in milliseconds |
| 40 | u32 | 1 while active, 0 before first frame and on close |
| 44 | 20 bytes | Reserved, zero |
| 64 | BGRA8 | Opaque canvas in row order from top to bottom |

## Tests

```powershell
python -B -m unittest discover -s private_desktop -v
cargo test --locked -p screencraft-capture --lib private_desktop
cargo test --locked -p screencraft --lib private_desktop -- --include-ignored --nocapture
```

The Python mapping test runs only on a non-input desktop. The Rust integration
test starts the demo itself, checks PNG pixels, records with the production
engine, decodes two marker images and verifies the absence of local input
and audio. It leaves artifacts under `target/private-evidence-*`.
Set `SCREENCRAFT_DESKTOP_PYTHON` to a trusted Python executable if needed.

### Windows verification on 2026-12-23

A 60-second run at a requested 30 FPS published 1,798 validated 800 × 450
frames. The counter cycled through all 256 values. The observed input desktop
did not change and the test desktop handle closed. In a separate run, the
host validator caught one partially painted image and kept it out of the
mapping. With two overlapping GDI windows, the last integration recording
decoded to 165 H.264 frames at 30 FPS, with no audio, no local input events,
and two exported marker images. The editor reopened it with the synthetic
cursor hidden. These measurements cover the sample on one Windows machine.
They do not guarantee frame rates or completeness for other renderers.

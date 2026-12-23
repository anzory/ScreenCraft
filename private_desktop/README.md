# Win32 private desktop source

ScreenCraft can record a canvas shared by an application on a separate, inactive
[Win32 desktop](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-createdesktopw).
This is an experimental Windows source. The application supplies its rendered
pixels or a list of its own windows. The publisher draws those windows onto a
canvas in the specified order. It does not mirror a whole desktop by name.
Win+Tab virtual desktops, attaching to unrelated processes and secure desktops
are outside this mode.

## Run the two-window demo

1. Install the Windows build or run `cargo build -p screencraft-desktop` from the repository root.
2. Run the following in PowerShell. For a debug build use
   `.\target\debug\screencraft-desktop.exe` instead.

   ```powershell
   & "$env:LOCALAPPDATA\Programs\ScreenCraft\screencraft-desktop.exe" --seconds 90 --fps 30
   ```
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

Add a Cargo path dependency on [`screencraft-desktop`](../crates/desktop). Construct, use
and close one publisher on the same worker thread on that application's
non-input desktop. Keep the UI thread pumping messages. Use a fixed even
canvas size of 64–4096 pixels per side, up to 8,847,360 pixels in total.
After the first successful publication, show the code to the local operator.

On the publishing thread, after the application has created its windows, call the
following code once. Keep the publisher alive and repeat the validated call at
the chosen frame rate.

```rust
use screencraft_desktop::{DesktopPublisher, PublishError};

let mut source = DesktopPublisher::new(1280, 720)?;
match source.publish_windows_validated(&back_to_front, valid_frame) {
    Ok(_) => show_code(source.code()),
    Err(PublishError::IncompleteFrame(_)) => {} // Retry on the next tick.
    Err(error) => return Err(error),
}
```

- Supply a slice of this process's stable `windows_sys::Win32::Foundation::HWND`
  handles in back-to-front order. Supply popups explicitly. Keep each window
  alive during each call. Hidden and minimized windows are skipped. The origin
  is (0, 0) in the publisher's coordinates. Set DPI awareness before creating windows.
- `valid_frame` receives an immutable slice of top-down BGRA bytes. Return false
  to reject incomplete rendering before publication. Use landmarks specific
  to your application. Call `publish_windows` to skip this optional check.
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
cargo build --locked -p screencraft-desktop
cargo test --locked -p screencraft-desktop
cargo test --locked -p screencraft-capture --lib private_desktop
cargo test --locked -p screencraft --lib private_desktop -- --include-ignored --nocapture
```

The Rust integration test starts the demo itself, checks PNG pixels, records with the production
engine, decodes two marker images and verifies the absence of local input
and audio. It leaves artifacts under `target/private-evidence-*`.

### Windows verification on 2026-12-23

At 800 × 450 and 30 FPS, the release fixture published 1,794 validated
frames in 60 seconds. Six incomplete images were rejected before publication.
The counter covered all 256 values, the input desktop stayed unchanged at each
check and the test handle closed. The separate recording test decoded 170
H.264 frames and verified the PNG and two marker exports. These results cover
the synthetic GDI windows on one machine.

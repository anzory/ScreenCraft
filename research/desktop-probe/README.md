# Win32 private-desktop capture probe

This historical Python experiment is separate from the product. For the shipped
Rust sample and SDK see [Private desktop](../../private_desktop/README.md).

This standalone experiment creates a randomly named desktop in the current window station and launches a small Python/GDI fixture window there. The fixture displays a changing sequence encoded as pixels and fixed sentinel pixels. It updates roughly every 16 ms. It responds explicitly to standard window-print messages by default. Add `--default-paint` to leave both print messages to `DefWindowProc` and draw only during normal paint events.

Run on an interactive Windows session with Python 3, as the same user as the current desktop:

```powershell
py -3 research/desktop-probe/probe.py --seconds 3 --fps 30
```

Run the default-handler check with `py -3 research/desktop-probe/probe.py --default-paint --seconds 2 --fps 15`.
For each sample on the private desktop, the worker also checks whether two fixed test colors
are readable on the desktop window's device context. It records only `match`, `mismatch`
or `unavailable`. It never uses the desktop device context as an image source for evidence.

With PyAV and NumPy installed, add `--evidence path-to-new-directory` to save a PNG and an H.264 MP4 from the synthetic window. Only frames passing the sentinel check are encoded. The clip plays at the requested FPS. Use the JSON sample times to assess pacing.

JSON metrics go to stdout. To retain a report, redirect stdout to a file of your choosing.

The probe runs two capture workers. The first is assigned to the private desktop at process startup and serves as a positive control. The second runs on the original thread desktop and attempts to print the same fixture window across desktop boundaries. Each worker verifies the fixture PID and its desktop name before capture. The private window is the only capture target. Each sample records `PrintWindow` success, sentinel validation, sequence value, elapsed time and capture latency. Summary counters include attempted FPS, valid FPS and distinct sequence FPS.

Neither worker calls `SwitchDesktop`, sends input, enumerates windows, or captures the visible desktop. The initial input desktop name is checked at fixture startup, during capture sampling and at cleanup. A slow or hung `PrintWindow` call is confined to a worker process, whose parent enforces an overall timeout of the requested duration plus five seconds. The private fixture process is terminated at cleanup, then the desktop handle is closed. No services or background tasks remain.

## Windows result, 2026-12-23

At 320 × 180 and 30 requests per second, the worker on the private desktop produced
90 verified, distinct frames in three seconds with evidence enabled. The PNG and MP4
decoded to one and 90 frames. Input desktop observations stayed unchanged. The worker
on Default could not confirm the fixture window identity and exited before printing it.
With `--default-paint`, the 15 FPS run produced 30 valid and distinct window frames
in two seconds. Desktop device context checks returned `unavailable` for all 30 samples.
A separate 30 FPS run with evidence enabled produced 90 valid frames with 57 distinct
sequence values. The saved PNG and MP4 decoded to one and 90 frames respectively.
Input desktop checks remained unchanged and desktop handles closed in both runs.

These results apply to the GDI fixture and this Windows session. They do not establish
capture of an entire inactive desktop or compatibility with GPU-rendered applications.
ScreenCraft now offers a [cooperative source](../../private_desktop/README.md) for
an application that explicitly publishes its own windows or rendered canvas.
The experiment does not establish a general desktop framebuffer.

## Interpreting results

- `dynamic_frames_verified` is true when at least two distinct valid sequence values were captured.
- `fixture_pixels_valid` requires both sentinel locations to match the synthetic fixture.
- The same-desktop test establishes whether the fixture and capture path work together. Cross-desktop capture can fail, time out or deliver invalid pixels independently.
- `input_desktop_unchanged` describes observations at check points. It does not continuously monitor other software or user activity.
- Startup, desktop-query or capture failures can depend on the session's window station, desktop security settings, Windows version or virtualization. Run with normal permissions. The probe makes no security-setting changes.

A positive result applies only to this cooperative GDI fixture and the tested Windows session. Real applications with accelerated rendering, different window-print behavior, or protected content can behave differently. The probe does not establish support for arbitrary applications, Windows Graphics Capture, DXGI Desktop Duplication or full interactive automation.

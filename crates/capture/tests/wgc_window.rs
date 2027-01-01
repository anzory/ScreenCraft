//! Run only with explicit approval. Set SCREENCRAFT_WGC_TEST=synthetic-windows
//! and run the compiled test with --ignored --exact window_survives_occlusion_and_resize.
//! Only the two test windows are manipulated. Audio requires the separate AV opt-in.
#![cfg(windows)]

use screencraft_audio::Clock;
use screencraft_capture::{
    capture_still, create_capturer, monitors, CaptureRequest, Event, Frame, Target,
};
use std::io::{BufRead, BufReader};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateSolidBrush, InvalidateRect, UpdateWindow};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::*;

// Keep the worker's reason for disconnect visible when the receiver closes.
struct Diagnostics;
impl log::Log for Diagnostics {
    fn enabled(&self, meta: &log::Metadata) -> bool {
        meta.target() == "screencraft"
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            eprintln!("{}", record.args());
        }
    }

    fn flush(&self) {}
}

// The test process cannot capture its own windows. Create the fixture in a
// separate process with its own message pump. Keep both HWNDs below other apps
// even when Windows adjusts their position on restore.
unsafe extern "system" fn paint_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_MOUSEACTIVATE {
            return LRESULT(MA_NOACTIVATEANDEAT as isize);
        }
        if msg == WM_WINDOWPOSCHANGING && lp.0 != 0 {
            let pos = &mut *(lp.0 as *mut WINDOWPOS);
            pos.flags |= SWP_NOACTIVATE;
            pos.hwndInsertAfter = HWND_BOTTOM;
        }
        if msg == WM_TIMER {
            let _ = InvalidateRect(Some(hwnd), None, true);
            return LRESULT(0);
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

fn rectangle(class: PCWSTR, color: u32, x: i32, y: i32, width: i32, height: i32) -> HWND {
    unsafe {
        let instance = GetModuleHandleW(None).unwrap().into();
        let wc = WNDCLASSW {
            hInstance: instance,
            lpszClassName: class,
            lpfnWndProc: Some(paint_proc),
            hbrBackground: CreateSolidBrush(COLORREF(color)),
            ..Default::default()
        };
        assert_ne!(RegisterClassW(&wc), 0);
        let hwnd = CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_APPWINDOW,
            class,
            class,
            WS_POPUP,
            x,
            y,
            width,
            height,
            None,
            None,
            Some(instance),
            None,
        )
        .unwrap();
        SetWindowPos(
            hwnd,
            Some(HWND_BOTTOM),
            x,
            y,
            width,
            height,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )
        .unwrap();
        let _ = UpdateWindow(hwnd);
        hwnd
    }
}

#[test]
#[ignore = "fixture subprocess for window_survives_occlusion_and_resize"]
fn wgc_fixture() {
    assert_eq!(
        std::env::var("SCREENCRAFT_WGC_TEST").as_deref(),
        Ok("synthetic-windows")
    );
    assert_eq!(std::env::var("SCREENCRAFT_WGC_CHILD").as_deref(), Ok("1"));
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let cover = rectangle(w!("ScreenCraftTestCover"), 0x0000ff, 260, 100, 256, 244);
        let target = rectangle(w!("ScreenCraftTestGreen"), 0x00ff00, 32, 132, 192, 108);
        assert_ne!(SetTimer(Some(target), 1, 100, None), 0);
        if std::env::var("SCREENCRAFT_WGC_AV").as_deref() == Ok("pulse") {
            let id = target.0 as usize;
            std::thread::spawn(move || av_pulse(id));
        }
        println!("\nTEST_HWND {} {}", target.0 as usize, cover.0 as usize);
        let mut msg = MSG::default();
        while IsWindow(Some(target)).as_bool() && GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            DispatchMessageW(&msg);
        }
        let _ = DestroyWindow(cover);
    }
}

// The parent arms this only after recording has started. A tall rectangle
// produces black side bars for the duration of a quiet, in-memory PCM tone.
fn av_pulse(id: usize) {
    #[link(name = "winmm")]
    unsafe extern "system" {
        fn PlaySoundW(sound: *const u8, module: usize, flags: u32) -> i32;
    }
    let mut command = String::new();
    if std::io::stdin().read_line(&mut command).is_err() || command.trim() != "pulse" {
        return;
    }
    let mut wav = b"RIFF".to_vec();
    wav.extend(96036u32.to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(48000u32.to_le_bytes());
    wav.extend(96000u32.to_le_bytes());
    wav.extend(2u16.to_le_bytes());
    wav.extend(16u16.to_le_bytes());
    wav.extend(b"data");
    wav.extend(96000u32.to_le_bytes());
    for i in 0..48000 {
        let level = i.min(47999 - i).min(240) as f32 / 240.;
        let sample = 300. * level * (std::f32::consts::TAU * i as f32 / 60.).sin();
        wav.extend((sample as i16).to_le_bytes());
    }
    let resize = |w, h| unsafe {
        let hwnd = HWND(id as *mut _);
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        assert_eq!(pid, std::process::id());
        SetWindowPos(hwnd, Some(HWND_BOTTOM), 32, 132, w, h, SWP_NOACTIVATE).unwrap();
    };
    resize(152, 190);
    // SND_MEMORY | SND_NODEFAULT, synchronous, so wav outlives playback.
    assert_ne!(unsafe { PlaySoundW(wav.as_ptr(), 0, 6) }, 0);
    resize(192, 108);
}

struct Fixture(Child);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn pixel(frame: &Frame, x: u32) -> &[u8] {
    let offset = ((frame.height / 2 * frame.width + x) * 4) as usize;
    &frame.bgra[offset..offset + 3]
}

fn green(frame: &Frame) -> bool {
    let center = pixel(frame, frame.width / 2);
    center[1] > 150 && center[2] < 100 && center[0] < 100
}

#[test]
#[ignore = "requires explicit approval to show and capture two non-activating synthetic windows"]
fn window_survives_occlusion_and_resize() {
    log::set_logger(&Diagnostics).unwrap();
    log::set_max_level(log::LevelFilter::Debug);
    assert_eq!(
        std::env::var("SCREENCRAFT_WGC_TEST").as_deref(),
        Ok("synthetic-windows")
    );
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let mut fixture = Fixture(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "wgc_fixture",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("SCREENCRAFT_WGC_CHILD", "1")
            .creation_flags(0x08000000) // CREATE_NO_WINDOW
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    // Keep the pipe open until the child test harness has printed its result.
    let mut output = BufReader::new(fixture.0.stdout.take().unwrap()).lines();
    let line = output
        .by_ref()
        .map(Result::unwrap)
        .find(|line| line.starts_with("TEST_HWND "))
        .unwrap();
    let mut handles = line
        .split_whitespace()
        .skip(1)
        .map(|id| id.parse::<u32>().unwrap());
    let id = handles.next().unwrap();
    let cover = handles.next().unwrap();
    std::thread::sleep(Duration::from_millis(550));
    let owner = Some(fixture.0.id());
    monitors::validate_window(id, owner).unwrap();
    monitors::validate_window(cover, owner).unwrap();
    let hwnd = HWND(id as usize as *mut _);
    let assert_inactive = || unsafe {
        let foreground = GetForegroundWindow();
        assert_ne!(foreground, hwnd);
        assert_ne!(foreground.0 as usize as u32, cover);
    };
    assert_inactive();
    let request = CaptureRequest {
        target: Target::Window(id),
        max_long_side: None,
        fps: 15,
        system_audio: false,
    };
    let mut source = create_capturer();
    let (tx, rx) = mpsc::sync_channel(3);
    if let Err(message) = screencraft_capture::screen_geometry(&request) {
        assert!(
            message.contains("Windows Graphics Capture is unavailable"),
            "{message}"
        );
        assert_eq!(
            source.start(&request, Clock::start(), tx).unwrap_err(),
            message
        );
        assert_eq!(capture_still(&request).err().unwrap(), message);
        assert!(matches!(
            rx.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
        println!("WGC unavailable: setup, video and screenshot rejected without desktop fallback");
        panic!("live WGC test requires a supported Windows session");
    }
    let original = monitors::window_status(id, owner).unwrap().unwrap();
    println!("initial target bounds {original:?}");
    let info = source.start(&request, Clock::start(), tx).unwrap();
    let size = (info.width, info.height);
    assert_eq!(info.source_pixels.unwrap().window_id, Some(id));
    let wait = |bars: bool| {
        let until = Instant::now() + Duration::from_secs(4);
        while Instant::now() < until {
            let Event::Frame(frame) = rx.recv_timeout(Duration::from_secs(2)).unwrap() else {
                panic!("capture stopped")
            };
            assert_eq!((frame.width, frame.height), size);
            assert!(
                green(&frame),
                "unexpected center pixel {:?}",
                pixel(&frame, frame.width / 2)
            );
            if (pixel(&frame, frame.width / 10) == [0, 0, 0]) == bars {
                return;
            }
        }
        panic!("no frame with expected aspect ratio");
    };
    wait(false);
    assert_inactive();
    println!("initial WGC frame {size:?}");
    let place = |w, h| unsafe {
        SetWindowPos(hwnd, Some(HWND_BOTTOM), 290, 130, w, h, SWP_NOACTIVATE).unwrap();
    };
    place(192, 108);
    std::thread::sleep(Duration::from_millis(300));
    let (x, y, w, h) = monitors::window_status(id, owner).unwrap().unwrap();
    assert_eq!((x, y, w, h), (290, 130, 192, 108));
    let (a, b, cw, ch) = monitors::window_status(cover, owner).unwrap().unwrap();
    assert!(a <= x && b <= y && a + cw >= x + w && b + ch >= y + h);
    assert_eq!(
        unsafe { GetWindow(hwnd, GW_HWNDPREV).unwrap() }.0 as usize as u32,
        cover
    );
    while rx.try_recv().is_ok() {}
    wait(false);
    let shot = capture_still(&request).unwrap();
    assert!(green(&shot));
    println!("moving and covering target preserved its video and screenshot");
    place(152, 190);
    wait(true);
    println!("resized content fitted into fixed video canvas");
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWMINNOACTIVE);
    }
    assert!(monitors::window_status(id, owner).unwrap().is_none());
    assert!(capture_still(&request).is_err());
    std::thread::sleep(Duration::from_millis(150));
    while rx.try_recv().is_ok() {}
    assert!(matches!(
        rx.recv_timeout(Duration::from_millis(150)),
        Err(RecvTimeoutError::Timeout)
    ));
    assert_inactive();
    println!("minimized target suspended video without disconnecting");
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    place(192, 108);
    wait(false);
    assert_inactive();
    println!("restored target resumed");
    unsafe {
        PostMessageW(Some(hwnd), WM_CLOSE, Default::default(), Default::default()).unwrap();
    }
    let until = Instant::now() + Duration::from_secs(3);
    loop {
        assert!(Instant::now() < until, "window closure did not end capture");
        if matches!(
            rx.recv_timeout(Duration::from_millis(100)),
            Err(RecvTimeoutError::Disconnected)
        ) {
            break;
        }
    }
    source.stop();
    assert!(fixture.0.wait().unwrap().success());
    println!("window closure disconnected the source");
}

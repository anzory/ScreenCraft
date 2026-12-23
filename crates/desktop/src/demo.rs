//! The executable runs only its own synthetic, two-window GDI fixture.
use crate::win::{current_desktop_name, input_desktop_name, object_name, wide, Handle};
use screencraft_desktop::{DesktopPublisher, PublishError, HEADER_SIZE, MAGIC};
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    collections::HashSet,
    fs::File,
    io::{self, BufRead, BufReader, Write},
    os::windows::{ffi::OsStrExt, io::FromRawHandle},
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;
use windows_sys::Win32::{
    Foundation::{
        SetHandleInformation, HANDLE_FLAG_INHERIT, HWND, LPARAM, LRESULT, RECT, WAIT_ABANDONED,
        WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM,
    },
    Graphics::Gdi::*,
    Security::SECURITY_ATTRIBUTES,
    System::{
        Console::{SetConsoleCtrlHandler, CTRL_BREAK_EVENT, CTRL_C_EVENT},
        LibraryLoader::GetModuleHandleW,
        Memory::{
            MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_READ,
            MEMORY_MAPPED_VIEW_ADDRESS,
        },
        Pipes::CreatePipe,
        StationsAndDesktops::{
            CloseDesktop, CreateDesktopW, GetProcessWindowStation, DESKTOP_CREATEWINDOW,
            DESKTOP_READOBJECTS, DESKTOP_WRITEOBJECTS, HDESK,
        },
        Threading::*,
    },
    UI::WindowsAndMessaging::*,
};

const WIDTH: u32 = 800;
const HEIGHT: u32 = 450;
const BG: [u8; 3] = [21, 25, 35];
const MAIN: [u8; 3] = [32, 54, 84];
const FRONT: [u8; 3] = [22, 163, 148];
const MAP_SIZE: usize = HEADER_SIZE + WIDTH as usize * HEIGHT as usize * 4;
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

fn last_error(operation: &str) -> String {
    format!("{operation}: {}", io::Error::last_os_error())
}
fn valid_code(s: &str) -> bool {
    s.len() == 32
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
fn valid_fixture_desktop(s: &str) -> bool {
    s.strip_prefix("ScreenCraftProbe-").is_some_and(valid_code)
}

struct Arguments {
    seconds: u32,
    fps: u32,
    worker: Option<String>,
}

fn parse() -> Result<Arguments, String> {
    let mut args = std::env::args().skip(1);
    let mut result = Arguments {
        seconds: 90,
        fps: 30,
        worker: None,
    };
    while let Some(arg) = args.next() {
        let value = args
            .next()
            .ok_or_else(|| format!("Missing value for {arg}"))?;
        match arg.as_str() {
            "--seconds" => {
                result.seconds = value.parse().map_err(|_| "seconds must be an integer")?
            }
            "--fps" => result.fps = value.parse().map_err(|_| "fps must be an integer")?,
            "--worker" if valid_fixture_desktop(&value) => result.worker = Some(value),
            _ => return Err(format!("Invalid argument {arg}")),
        }
    }
    if !(3..=300).contains(&result.seconds) || !(1..=60).contains(&result.fps) {
        return Err("seconds must be 3–300 and fps must be 1–60".into());
    }
    Ok(result)
}

pub(crate) fn main() -> i32 {
    if std::env::args().any(|a| a == "--help" || a == "-h") {
        println!("screencraft-desktop [--seconds 3..300] [--fps 1..60]");
        return 0;
    }
    match parse() {
        Ok(args) => {
            if let Some(desktop) = &args.worker {
                match fixture(desktop, args.seconds, args.fps) {
                    Ok(summary) => {
                        println!("{summary}");
                        i32::from(summary.get("error").is_some())
                    }
                    Err(error) => {
                        println!(
                            "{}",
                            json!({"frames":0,"rejected_frames":0,"distinct_counters":0,
                            "input_desktop_unchanged":false,"pixel_checks_passed":false,"error":error})
                        );
                        1
                    }
                }
            } else {
                let summary = controller(args.seconds, args.fps);
                println!("{summary}");
                i32::from(
                    summary.get("error").is_some()
                        || summary.get("cleanup_error").is_some()
                        || summary["desktop_handle_closed"] != true
                        || summary["input_desktop_unchanged"] != true,
                )
            }
        }
        Err(error) => {
            println!(
                "{}",
                json!({"frames":0,"rejected_frames":0,"distinct_counters":0,
                "input_desktop_unchanged":false,"desktop_handle_closed":false,"error":error})
            );
            1
        }
    }
}

fn colorref(rgb: [u8; 3]) -> u32 {
    u32::from(rgb[0]) | (u32::from(rgb[1]) << 8) | (u32::from(rgb[2]) << 16)
}

struct Font(HFONT);
impl Font {
    fn new(size: i32, weight: i32) -> Result<Self, String> {
        let font = unsafe {
            CreateFontW(
                -size,
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                1,
                0,
                0,
                4,
                0,
                wide("Segoe UI").as_ptr(),
            )
        };
        if font.is_null() {
            Err(last_error("CreateFontW"))
        } else {
            Ok(Self(font))
        }
    }
}
impl Drop for Font {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.0);
        }
    }
}

struct Painter {
    counter: u8,
    title: Font,
    label: Font,
    body: Font,
    number: Font,
    front: Font,
}
impl Painter {
    fn new() -> Result<Self, String> {
        Ok(Self {
            counter: 0,
            title: Font::new(24, 700)?,
            label: Font::new(15, 600)?,
            body: Font::new(15, 400)?,
            number: Font::new(26, 700)?,
            front: Font::new(19, 700)?,
        })
    }
    fn fill(dc: HDC, rect: (i32, i32, i32, i32), rgb: [u8; 3]) {
        let brush = unsafe { CreateSolidBrush(colorref(rgb)) };
        if !brush.is_null() {
            let r = RECT {
                left: rect.0,
                top: rect.1,
                right: rect.2,
                bottom: rect.3,
            };
            unsafe {
                FillRect(dc, &r, brush);
                DeleteObject(brush);
            }
        }
    }
    fn text(dc: HDC, x: i32, y: i32, text: &str, font: &Font, rgb: [u8; 3]) {
        let text = wide(text);
        unsafe {
            let old = SelectObject(dc, font.0);
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, colorref(rgb));
            TextOutW(dc, x, y, text.as_ptr(), (text.len() - 1) as i32);
            if !old.is_null() {
                SelectObject(dc, old);
            }
        }
    }
    fn panel(&self, dc: HDC) {
        Self::fill(dc, (0, 0, 648, 376), MAIN);
        Self::fill(dc, (0, 0, 648, 44), [26, 43, 68]);
        Self::fill(dc, (0, 43, 648, 44), [75, 110, 150]);
        Self::text(dc, 24, 8, "ScreenCraft", &self.title, [246, 249, 253]);
        Self::text(
            dc,
            402,
            14,
            "PRIVATE DESKTOP  /  DEMO",
            &self.label,
            [170, 197, 226],
        );
        Self::text(
            dc,
            24,
            58,
            "Synthetic live workspace",
            &self.body,
            [220, 232, 247],
        );
        Self::text(dc, 52, 80, "FRAME COUNTER", &self.label, [173, 198, 226]);
        Self::fill(dc, (52, 100, 260, 134), [self.counter, 90, 160]);
        Self::text(
            dc,
            278,
            99,
            &format!("{:03}", self.counter),
            &self.number,
            [246, 249, 253],
        );
        Self::fill(dc, (52, 144, 300, 149), [19, 32, 50]);
        Self::fill(
            dc,
            (52, 144, 52 + i32::from(self.counter) * 248 / 255, 149),
            [103, 191, 255],
        );
        Self::text(
            dc,
            24,
            173,
            "COMPOSITION LAYERS",
            &self.label,
            [173, 198, 226],
        );
        for (x, label, detail, accent) in [
            (24, "SOURCE", "GDI paint", [103, 191, 255]),
            (224, "CANVAS", "800 x 450", [196, 171, 255]),
            (424, "OUTPUT", "Local BGRA", [81, 206, 180]),
        ] {
            Self::fill(dc, (x, 197, x + 184, 273), [42, 67, 100]);
            Self::fill(dc, (x, 197, x + 184, 200), accent);
            Self::text(dc, x + 14, 211, label, &self.label, [178, 204, 233]);
            Self::text(dc, x + 14, 236, detail, &self.body, [243, 250, 255]);
        }
        Self::fill(dc, (24, 297, 624, 298), [66, 94, 128]);
        Self::text(
            dc,
            24,
            316,
            "Synthetic pixels only  |  private, non-input desktop",
            &self.body,
            [167, 193, 221],
        );
    }
    fn foreground(&self, dc: HDC) {
        Self::fill(dc, (0, 0, 208, 116), FRONT);
        Self::fill(dc, (0, 0, 5, 116), [13, 118, 108]);
        Self::text(dc, 16, 10, "Foreground layer", &self.front, [246, 255, 253]);
        Self::fill(dc, (16, 62, 192, 63), [104, 221, 207]);
        Self::text(
            dc,
            16,
            75,
            "Overlaps the main panel",
            &self.body,
            [226, 255, 250],
        );
        Self::text(dc, 16, 94, "Window order: 02", &self.label, [212, 250, 245]);
    }
}

thread_local! {
    static PAINTER: RefCell<Option<Painter>> = const { RefCell::new(None) };
}

unsafe extern "system" fn main_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_TIMER {
        PAINTER.with(|p| {
            if let Ok(mut p) = p.try_borrow_mut() {
                if let Some(p) = p.as_mut() {
                    p.counter = p.counter.wrapping_add(1);
                }
            }
        });
        unsafe {
            InvalidateRect(hwnd, null(), 0);
            UpdateWindow(hwnd);
        }
        return 0;
    }
    unsafe { paint_proc(hwnd, msg, wp, lp, true) }
}
unsafe extern "system" fn foreground_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe { paint_proc(hwnd, msg, wp, lp, false) }
}
unsafe fn paint_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, main: bool) -> LRESULT {
    if msg == WM_PAINT {
        let mut ps = PAINTSTRUCT::default();
        let dc = unsafe { BeginPaint(hwnd, &mut ps) };
        if !dc.is_null() {
            PAINTER.with(|p| {
                if let Ok(p) = p.try_borrow() {
                    if let Some(p) = p.as_ref() {
                        if main {
                            p.panel(dc);
                        } else {
                            p.foreground(dc);
                        }
                    }
                }
            });
            unsafe {
                GdiFlush();
                EndPaint(hwnd, &ps);
            }
        }
        return 0;
    }
    if msg == WM_ERASEBKGND {
        return 1;
    }
    // Let DefWindowProc perform standard WM_PRINT processing.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

struct Window {
    hwnd: HWND,
    class: Vec<u16>,
    instance: windows_sys::Win32::Foundation::HINSTANCE,
}
impl Window {
    fn create(
        desktop: &str,
        label: &str,
        rect: (i32, i32, i32, i32),
        proc: WNDPROC,
    ) -> Result<Self, String> {
        let class = wide(&format!("{desktop}{label}"));
        let instance = unsafe { GetModuleHandleW(null()) };
        let wc = WNDCLASSW {
            lpfnWndProc: proc,
            hInstance: instance,
            lpszClassName: class.as_ptr(),
            ..Default::default()
        };
        if unsafe { RegisterClassW(&wc) } == 0 {
            return Err(last_error("RegisterClassW"));
        }
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                wide(label).as_ptr(),
                WS_POPUP | WS_VISIBLE,
                rect.0,
                rect.1,
                rect.2,
                rect.3,
                null_mut(),
                null_mut(),
                instance,
                null(),
            )
        };
        if hwnd.is_null() {
            let error = last_error("CreateWindowExW");
            unsafe {
                UnregisterClassW(class.as_ptr(), instance);
            }
            return Err(error);
        }
        unsafe {
            UpdateWindow(hwnd);
        }
        Ok(Self {
            hwnd,
            class,
            instance,
        })
    }
}
impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            KillTimer(self.hwnd, 1);
            DestroyWindow(self.hwnd);
            UnregisterClassW(self.class.as_ptr(), self.instance);
        }
    }
}

fn pixel(data: &[u8], x: usize, y: usize) -> [u8; 4] {
    let offset = (y * WIDTH as usize + x) * 4;
    [
        data[offset + 2],
        data[offset + 1],
        data[offset],
        data[offset + 3],
    ]
}
fn landmarks(data: &[u8]) -> Result<u8, String> {
    for (x, y, rgb) in [
        (4, 4, BG),
        (50, 90, MAIN),
        (600, 350, FRONT),
        (730, 350, FRONT),
    ] {
        let actual = pixel(data, x, y);
        if actual != [rgb[0], rgb[1], rgb[2], 255] {
            return Err(format!("Fixture pixel mismatch at ({x},{y}): {actual:?}"));
        }
    }
    let p = pixel(data, 100, 150);
    if p[1..] != [90, 160, 255] {
        return Err(format!("Fixture counter swatch mismatch: {p:?}"));
    }
    Ok(p[0])
}

struct Reader {
    _map: Handle,
    mutex: Handle,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
}
impl Reader {
    fn open(code: &str) -> Result<Self, String> {
        let name = format!("Local\\ScreenCraft.Desktop.{code}");
        let map = Handle::new(unsafe { OpenFileMappingW(FILE_MAP_READ, 0, wide(&name).as_ptr()) })
            .map_err(|e| e.to_string())?;
        let mutex = Handle::new(unsafe {
            OpenMutexW(
                SYNCHRONIZATION_SYNCHRONIZE | MUTEX_MODIFY_STATE,
                0,
                wide(&format!("{name}.Mutex")).as_ptr(),
            )
        })
        .map_err(|e| e.to_string())?;
        let view = unsafe { MapViewOfFile(map.0, FILE_MAP_READ, 0, 0, MAP_SIZE) };
        if view.Value.is_null() {
            return Err(last_error("MapViewOfFile"));
        }
        Ok(Self {
            _map: map,
            mutex,
            view,
        })
    }
    fn verify(&self, sequence: u64) -> Result<u8, String> {
        match unsafe { WaitForSingleObject(self.mutex.0, 500) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => {}
            _ => return Err("Fixture reader mutex wait failed".into()),
        }
        let data = unsafe { std::slice::from_raw_parts(self.view.Value.cast::<u8>(), MAP_SIZE) };
        let u32_at = |i| u32::from_le_bytes(data[i..i + 4].try_into().unwrap());
        let u64_at = |i| u64::from_le_bytes(data[i..i + 8].try_into().unwrap());
        let result = if data[..8] != MAGIC
            || u32_at(8) != WIDTH
            || u32_at(12) != HEIGHT
            || u32_at(16) != WIDTH * 4
            || u32_at(20) != std::process::id()
            || u64_at(24) != sequence
            || u32_at(40) != 1
        {
            Err("Published frame header does not match the fixture".into())
        } else {
            landmarks(&data[HEADER_SIZE..])
        };
        unsafe {
            ReleaseMutex(self.mutex.0);
        }
        result
    }
}
impl Drop for Reader {
    fn drop(&mut self) {
        unsafe {
            UnmapViewOfFile(self.view);
        }
    }
}

fn publish(handles: [usize; 2], seconds: u32, fps: u32, stop: &AtomicBool) -> Value {
    let mut frames = 0u64;
    let mut rejected = 0u64;
    let mut counters = HashSet::new();
    let mut consecutive = 0;
    let result = (|| -> Result<(), String> {
        let mut publisher = DesktopPublisher::new(WIDTH, HEIGHT).map_err(|e| e.to_string())?;
        let reader = Reader::open(publisher.code())?;
        let hwnds = handles.map(|h| h as HWND);
        let interval = Duration::from_secs_f64(1.0 / f64::from(fps));
        let mut next = Instant::now();
        let mut start: Option<Instant> = None;
        while !stop.load(Ordering::Acquire) {
            thread::sleep(next.saturating_duration_since(Instant::now()));
            let attempted = Instant::now();
            if stop.load(Ordering::Acquire)
                || start.is_some_and(|s| {
                    attempted.duration_since(s) >= Duration::from_secs(seconds.into())
                })
            {
                break;
            }
            let mut reason = None;
            let result =
                publisher.publish_windows_validated(&hwnds, |pixels| match landmarks(pixels) {
                    Ok(_) => true,
                    Err(e) => {
                        reason = Some(e);
                        false
                    }
                });
            match result {
                Ok(2) => {
                    consecutive = 0;
                    frames += 1;
                    counters.insert(reader.verify(frames)?);
                    if start.is_none() {
                        println!("{}", publisher.code());
                        io::stdout().flush().map_err(|e| e.to_string())?;
                        start = Some(Instant::now());
                    }
                }
                Ok(_) => return Err("Both test windows must have been composed".into()),
                Err(PublishError::IncompleteFrame(e)) => {
                    rejected += 1;
                    consecutive += 1;
                    if consecutive >= 5 {
                        return Err(format!(
                            "Five consecutive incomplete frames: {}",
                            reason.unwrap_or(e)
                        ));
                    }
                }
                Err(e) => return Err(e.to_string()),
            }
            next += interval;
            let now = Instant::now();
            if next <= now || now.duration_since(attempted) >= interval {
                let earliest = now + interval / 2;
                let missed = (earliest.saturating_duration_since(next).as_secs_f64()
                    / interval.as_secs_f64())
                .ceil() as u32;
                next += interval * missed;
            }
        }
        if counters.len() <= 1 {
            return Err("No dynamic counter change was captured".into());
        }
        publisher.close().map_err(|e| e.to_string())
    })();
    let mut summary = json!({"frames":frames,"rejected_frames":rejected,
        "distinct_counters":counters.len(),"pixel_checks_passed":result.is_ok()});
    if let Err(e) = result {
        summary["error"] = json!(e);
    }
    summary
}

fn fixture(desktop: &str, seconds: u32, fps: u32) -> Result<Value, String> {
    let input_before = input_desktop_name().map_err(|e| e.to_string())?;
    if !valid_fixture_desktop(desktop)
        || current_desktop_name().map_err(|e| e.to_string())? != desktop
        || input_before.eq_ignore_ascii_case(desktop)
    {
        return Err("Fixture must start on its own newly created non-input desktop".into());
    }
    PAINTER.with(|p| Painter::new().map(|new| *p.borrow_mut() = Some(new)))?;
    let main = Window::create(desktop, "Main", (32, 32, 648, 376), Some(main_proc))?;
    let front = Window::create(
        desktop,
        "Foreground",
        (568, 310, 208, 116),
        Some(foreground_proc),
    )?;
    if unsafe { SetTimer(main.hwnd, 1, 33, None) } == 0 {
        return Err(last_error("SetTimer"));
    }
    let tid = unsafe { GetCurrentThreadId() };
    let handles = [main.hwnd as usize, front.hwnd as usize];
    let stop = Arc::new(AtomicBool::new(false));
    let worker_stop = stop.clone();
    let writer = thread::spawn(move || {
        let result = publish(handles, seconds, fps, &worker_stop);
        worker_stop.store(true, Ordering::Release);
        unsafe {
            PostThreadMessageW(tid, WM_QUIT, 0, 0);
        }
        result
    });
    let mut message = MSG::default();
    loop {
        let status = unsafe { GetMessageW(&mut message, null_mut(), 0, 0) };
        if status <= 0 {
            break;
        }
        unsafe {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    stop.store(true, Ordering::Release);
    let deadline = Instant::now() + Duration::from_secs(3);
    while !writer.is_finished() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    let mut result = if writer.is_finished() {
        writer.join().map_err(|_| "Publisher thread panicked")?
    } else {
        json!({"frames":0,"rejected_frames":0,"distinct_counters":0,
            "pixel_checks_passed":false,"error":"Publisher did not stop in time"})
    };
    drop(front);
    drop(main);
    PAINTER.with(|p| p.borrow_mut().take());
    result["input_desktop_unchanged"] =
        json!(input_desktop_name().is_ok_and(|s| s == input_before));
    Ok(result)
}

unsafe extern "system" fn console_handler(event: u32) -> i32 {
    if event == CTRL_C_EVENT || event == CTRL_BREAK_EVENT {
        INTERRUPTED.store(true, Ordering::Release);
        1
    } else {
        0
    }
}

struct Desktop(HDESK);
impl Desktop {
    fn close(&mut self) -> bool {
        if self.0.is_null() {
            return true;
        }
        let handle = self.0;
        self.0 = null_mut();
        unsafe { CloseDesktop(handle) != 0 }
    }
}
impl Drop for Desktop {
    fn drop(&mut self) {
        self.close();
    }
}

fn pipe() -> Result<(Handle, Handle), String> {
    let attrs = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: null_mut(),
        bInheritHandle: 1,
    };
    let (mut read, mut write) = (null_mut(), null_mut());
    if unsafe { CreatePipe(&mut read, &mut write, &attrs, 0) } == 0 {
        return Err(last_error("CreatePipe"));
    }
    Ok((Handle(read), Handle(write)))
}

struct Child {
    process: Handle,
    lines: mpsc::Receiver<String>,
    reader: Option<thread::JoinHandle<()>>,
}
impl Child {
    fn start(station: &str, desktop: &str, seconds: u32, fps: u32) -> Result<Self, String> {
        let (output_read, output_write) = pipe()?;
        let (input_read, input_write) = pipe()?;
        for h in [output_read.0, input_write.0] {
            if unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0) } == 0 {
                return Err(last_error("SetHandleInformation"));
            }
        }
        let executable = std::env::current_exe().map_err(|e| e.to_string())?;
        let path: Vec<u16> = executable
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect();
        let mut command = vec![b'"' as u16];
        command.extend(executable.as_os_str().encode_wide());
        command.extend(wide(&format!(
            "\" --worker {desktop} --seconds {seconds} --fps {fps}"
        )));
        let mut desktop_path = wide(&format!("{station}\\{desktop}"));
        let startup = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            lpDesktop: desktop_path.as_mut_ptr(),
            dwFlags: STARTF_USESTDHANDLES,
            hStdInput: input_read.0,
            hStdOutput: output_write.0,
            hStdError: output_write.0,
            ..Default::default()
        };
        let mut info = PROCESS_INFORMATION::default();
        if unsafe {
            CreateProcessW(
                path.as_ptr(),
                command.as_mut_ptr(),
                null(),
                null(),
                1,
                CREATE_NO_WINDOW,
                null(),
                null(),
                &startup,
                &mut info,
            )
        } == 0
        {
            return Err(last_error("CreateProcessW"));
        }
        let process = Handle(info.hProcess);
        drop(Handle(info.hThread));
        drop(output_write);
        drop(input_read);
        drop(input_write);
        let raw = output_read.0;
        std::mem::forget(output_read);
        let file = unsafe { File::from_raw_handle(raw) };
        let (tx, lines) = mpsc::channel();
        let reader = thread::spawn(move || {
            for line in BufReader::new(file).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            process,
            lines,
            reader: Some(reader),
        })
    }
    fn wait(&self, milliseconds: u32) -> Result<Option<u32>, String> {
        match unsafe { WaitForSingleObject(self.process.0, milliseconds) } {
            WAIT_TIMEOUT => Ok(None),
            WAIT_OBJECT_0 => {
                let mut code = 0;
                if unsafe { GetExitCodeProcess(self.process.0, &mut code) } == 0 {
                    Err(last_error("GetExitCodeProcess"))
                } else {
                    Ok(Some(code))
                }
            }
            _ => Err(last_error("WaitForSingleObject")),
        }
    }
    fn cleanup(&mut self) -> Result<(), String> {
        if self.wait(0)?.is_none() {
            if unsafe { TerminateProcess(self.process.0, 1) } == 0 && self.wait(0)?.is_none() {
                return Err(last_error("TerminateProcess"));
            }
            if self.wait(5000)?.is_none() {
                return Err("Own fixture did not terminate".into());
            }
        }
        if let Some(reader) = self.reader.take() {
            let deadline = Instant::now() + Duration::from_secs(2);
            while !reader.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(20));
            }
            if reader.is_finished() {
                let _ = reader.join();
            }
        }
        Ok(())
    }
}
impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.cleanup();
    }
}

fn controller(seconds: u32, fps: u32) -> Value {
    let mut summary = json!({"frames":0,"rejected_frames":0,"distinct_counters":0,
        "input_desktop_unchanged":false,"desktop_handle_closed":false});
    unsafe {
        SetConsoleCtrlHandler(Some(console_handler), 1);
    }
    let run = (|| -> Result<(), String> {
        let station =
            object_name(unsafe { GetProcessWindowStation() }).map_err(|e| e.to_string())?;
        let original = current_desktop_name().map_err(|e| e.to_string())?;
        let input = input_desktop_name().map_err(|e| e.to_string())?;
        let name = format!("ScreenCraftProbe-{}", Uuid::new_v4().simple());
        let raw = unsafe {
            CreateDesktopW(
                wide(&name).as_ptr(),
                null(),
                null(),
                0,
                DESKTOP_CREATEWINDOW | DESKTOP_READOBJECTS | DESKTOP_WRITEOBJECTS,
                null(),
            )
        };
        if raw.is_null() {
            return Err(last_error("CreateDesktopW"));
        }
        let mut desktop = Desktop(raw);
        let mut child = None;
        let mut child_input_unchanged = true;
        let session = (|| -> Result<(), String> {
            if object_name(desktop.0).map_err(|e| e.to_string())? != name
                || name == original
                || name == input
            {
                return Err("Private desktop identity could not be verified".into());
            }
            child = Some(Child::start(&station, &name, seconds, fps)?);
            let child = child.as_mut().unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            let first = loop {
                if INTERRUPTED.load(Ordering::Acquire) {
                    return Err("Interrupted".into());
                }
                match child.lines.recv_timeout(Duration::from_millis(100)) {
                    Ok(line) => break line,
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        return Err("Fixture exited before first frame".into())
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() >= deadline => {
                        return Err("Fixture did not publish a valid first frame".into())
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
            };
            if !valid_code(&first) {
                if let Ok(report) = serde_json::from_str::<Value>(&first) {
                    let err = report["error"]
                        .as_str()
                        .unwrap_or("Fixture did not publish a valid first frame")
                        .to_owned();
                    child_input_unchanged = report["input_desktop_unchanged"] == true;
                    summary = report;
                    return Err(err);
                }
                return Err("Fixture did not publish a valid first frame".into());
            }
            if input_desktop_name().map_err(|e| e.to_string())? != input {
                return Err("Input desktop changed during fixture startup".into());
            }
            println!("{first}");
            io::stdout().flush().map_err(|e| e.to_string())?;
            let deadline = Instant::now() + Duration::from_secs(u64::from(seconds) + 8);
            let exit_code = loop {
                if INTERRUPTED.load(Ordering::Acquire) {
                    return Err("Interrupted".into());
                }
                if Instant::now() >= deadline {
                    return Err("Fixture exceeded its publishing deadline".into());
                }
                if let Some(code) = child.wait(100)? {
                    break code;
                }
            };
            let mut report = None;
            while let Ok(line) = child.lines.recv_timeout(Duration::from_millis(500)) {
                if let Ok(value) = serde_json::from_str::<Value>(&line) {
                    report = Some(value);
                }
            }
            let report = report.ok_or("Fixture did not return its final summary")?;
            child_input_unchanged = report["input_desktop_unchanged"] == true;
            summary = report;
            if exit_code != 0 && summary.get("error").is_none() {
                return Err(format!("Fixture exited with status {exit_code}"));
            }
            Ok(())
        })();
        if let Some(mut child) = child.take() {
            if let Err(error) = child.cleanup() {
                summary["cleanup_error"] = json!(error);
            }
        }
        summary["desktop_handle_closed"] = json!(desktop.close());
        summary["input_desktop_unchanged"] = json!(
            child_input_unchanged
                && current_desktop_name().is_ok_and(|s| s == original)
                && input_desktop_name().is_ok_and(|s| s == input)
        );
        session
    })();
    unsafe {
        SetConsoleCtrlHandler(Some(console_handler), 0);
    }
    if let Err(error) = run {
        summary["error"] = json!(error);
    }
    summary
}

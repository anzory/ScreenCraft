//! Input tracker on Windows. The cursor position, buttons and cursor shape are polled
//! at ~120 Hz; keys come from a low-level keyboard hook (no permission needed); the
//! text caret is read from the focused thread's Win32 caret while typing. Positions
//! are mapped to the recording's logical coordinates.

mod window;
pub use window::WindowTarget;

use crate::monitors::Display;
use ::windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use ::windows::Win32::Graphics::Gdi::ClientToScreen;
use ::windows::Win32::System::LibraryLoader::GetModuleHandleW;
use ::windows::Win32::System::Threading::GetCurrentThreadId;
use ::windows::Win32::UI::Input::KeyboardAndMouse::*;
use ::windows::Win32::UI::WindowsAndMessaging::*;
use screencraft_core::input::{Button, CaretEvent, ClickEvent, CursorKind, InputLog, KeyEvent, MoveEvent};
use screencraft_core::project::Rect;
use std::cell::{OnceCell, RefCell};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[derive(Default)]
struct Buffers {
    moves: Vec<(Instant, f64, f64, CursorKind)>,
    clicks: Vec<(Instant, f64, f64, Button, bool)>,
    keys: Vec<(Instant, &'static str, u8, String)>,
    carets: Vec<(Instant, f64, f64, f64, f64)>,
}

/// Modifier bits currently held: 1 = windows, 2 = shift, 4 = alt, 8 = control.
fn held_mods() -> u8 {
    let down = |vk: VIRTUAL_KEY| unsafe { GetAsyncKeyState(vk.0 as i32) } as u16 & 0x8000 != 0;
    let mut m = 0u8;
    if down(VK_LWIN) || down(VK_RWIN) { m |= 1; }
    if down(VK_SHIFT) { m |= 2; }
    if down(VK_MENU) { m |= 4; }
    if down(VK_CONTROL) { m |= 8; }
    m
}

/// Printable name of a key for the on-screen shortcut display. Ordinary typing is never stored
/// as text: only shortcuts (windows / alt / control held) and non-character keys get one.
fn key_label(vk: u32, mods: u8) -> String {
    let v = vk as u16;
    let special = match VIRTUAL_KEY(v) {
        VK_RETURN => Some("Return"),
        VK_TAB => Some("Tab"),
        VK_ESCAPE => Some("Esc"),
        VK_BACK => Some("Backspace"),
        VK_DELETE => Some("Delete"),
        VK_LEFT => Some("←"),
        VK_RIGHT => Some("→"),
        VK_UP => Some("↑"),
        VK_DOWN => Some("↓"),
        VK_HOME => Some("Home"),
        VK_END => Some("End"),
        VK_PRIOR => Some("Page Up"),
        VK_NEXT => Some("Page Down"),
        _ => None,
    };
    if let Some(n) = special {
        return n.to_string();
    }
    if (0x70..=0x7B).contains(&v) {
        return format!("F{}", v - 0x6F);
    }
    if mods & (1 | 4 | 8) != 0 {
        if (0x30..=0x39).contains(&v) || (0x41..=0x5A).contains(&v) {
            return (v as u8 as char).to_string();
        }
        if v == VK_SPACE.0 {
            return "Space".to_string();
        }
    }
    String::new()
}

#[derive(Clone)]
struct Window {
    target: WindowTarget,
    bounds: Rect,
    output: (u32, u32),
    stop_time: Arc<OnceLock<u64>>,
}

enum Scope {
    Display(Display),
    Window(Window),
}

// WH_KEYBOARD_LL callbacks execute on the installing thread. Sharing a global
// buffer would allow one session's hook to write to another session's log.
struct Hook {
    buffers: Arc<Mutex<Buffers>>,
    window: Option<Window>,
    held: RefCell<HashSet<u32>>,
}

thread_local! {
    static HOOK: OnceCell<Hook> = const { OnceCell::new() };
}

pub struct InputTracker {
    stop: Arc<AtomicBool>,
    buffers: Arc<Mutex<Buffers>>,
    poll: Option<JoinHandle<()>>,
    hook: Option<(JoinHandle<()>, u32)>,
}

/// Windows virtual-key codes -> the macOS key codes the typing logic understands.
/// Everything that types a character becomes "0"; modifiers are ignored.
fn key_code(vk: u32) -> Option<&'static str> {
    let vk = VIRTUAL_KEY(vk as u16);
    Some(match vk {
        VK_SHIFT | VK_LSHIFT | VK_RSHIFT | VK_CONTROL | VK_LCONTROL | VK_RCONTROL | VK_MENU | VK_LMENU | VK_RMENU | VK_LWIN
        | VK_RWIN | VK_CAPITAL | VK_NUMLOCK | VK_SCROLL | VK_APPS => return None,
        VK_BACK => "51",
        VK_RETURN => "36",
        VK_TAB => "48",
        VK_ESCAPE => "53",
        VK_LEFT => "123",
        VK_RIGHT => "124",
        VK_DOWN => "125",
        VK_UP => "126",
        VK_DELETE => "117",
        _ => "0",
    })
}

unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        HOOK.with(|cell| {
            let Some(hook) = cell.get() else { return };
            if hook.window.as_ref().is_some_and(|w| w.stop_time.get().is_some() || !w.target.foreground()) {
                hook.held.borrow_mut().clear();
                return;
            }
            let vk = unsafe { (*(lparam.0 as *const KBDLLHOOKSTRUCT)).vkCode };
            match wparam.0 as u32 {
                WM_KEYDOWN | WM_SYSKEYDOWN if hook.held.borrow_mut().insert(vk) => {
                    if let Some(k) = key_code(vk) {
                        let mods = held_mods();
                        let label = key_label(vk, mods);
                        hook.buffers.lock().unwrap().keys.push((Instant::now(), k, mods, label));
                    }
                }
                WM_KEYUP | WM_SYSKEYUP => { hook.held.borrow_mut().remove(&vk); }
                _ => {}
            }
        });
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

fn hook_loop(ready: std::sync::mpsc::SyncSender<u32>, state: Hook) {
    HOOK.with(|cell| { let _ = cell.set(state); });
    unsafe {
        let module = GetModuleHandleW(None).ok();
        let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), module.map(Into::into), 0);
        let Ok(hook) = hook else {
            log::warn!(target: "screencraft", "keyboard hook unavailable");
            eprintln!("[screencraft] keyboard hook unavailable");
            return;
        };
        let mut msg = MSG::default();
        // Create the message queue before shutdown can post WM_QUIT.
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        if ready.send(GetCurrentThreadId()).is_err() {
            let _ = UnhookWindowsHookEx(hook);
            return;
        }
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = UnhookWindowsHookEx(hook);
    }
}

fn cursor_kinds() -> Vec<(isize, CursorKind)> {
    let pairs = [
        (IDC_ARROW, CursorKind::Arrow),
        (IDC_IBEAM, CursorKind::IBeam),
        (IDC_HAND, CursorKind::Pointer),
        (IDC_CROSS, CursorKind::Crosshair),
        (IDC_SIZEALL, CursorKind::OpenHand),
        (IDC_SIZEWE, CursorKind::ResizeLeftRight),
        (IDC_SIZENS, CursorKind::ResizeUpDown),
        (IDC_NO, CursorKind::NotAllowed),
    ];
    pairs
        .iter()
        .filter_map(|(id, k)| unsafe { LoadCursorW(None, *id).ok().map(|h| (h.0 as isize, *k)) })
        .collect()
}

fn current_cursor(kinds: &[(isize, CursorKind)]) -> CursorKind {
    unsafe {
        let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
        if GetCursorInfo(&mut ci).is_err() {
            return CursorKind::Arrow;
        }
        kinds.iter().find(|(h, _)| *h == ci.hCursor.0 as isize).map(|(_, k)| *k).unwrap_or(CursorKind::Arrow)
    }
}

/// The focused thread's caret in physical screen pixels, when the app has one.
fn caret(target: Option<WindowTarget>) -> Option<(f64, f64, f64, f64)> {
    unsafe {
        let fg = GetForegroundWindow();
        if target.is_some_and(|t| !t.owns(fg) || !t.foreground()) {
            return None;
        }
        let tid = GetWindowThreadProcessId(fg, None);
        let mut gui = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        GetGUIThreadInfo(tid, &mut gui).ok()?;
        if gui.hwndCaret == HWND::default() || target.is_some_and(|t| !t.owns(gui.hwndCaret)) {
            return None;
        }
        let r = gui.rcCaret;
        let mut p = POINT { x: r.left, y: r.top };
        if !ClientToScreen(gui.hwndCaret, &mut p).as_bool() {
            return None;
        }
        Some((p.x as f64, p.y as f64, (r.right - r.left).max(1) as f64, (r.bottom - r.top).max(1) as f64))
    }
}

struct Buttons {
    // Unknown on entry: a drag started elsewhere must not create a click.
    down: [Option<bool>; 2],
}

impl Buttons {
    fn sample(&mut self, b: &mut Buffers, now: Instant, point: Option<(f64, f64)>, down: [bool; 2]) {
        for (i, button) in [Button::Left, Button::Right].into_iter().enumerate() {
            if let Some((x, y)) = point {
                if self.down[i].is_some_and(|prev| prev != down[i]) {
                    b.clicks.push((now, x, y, button, down[i]));
                }
                if !down[i] || self.down[i].is_some() {
                    self.down[i] = Some(down[i]);
                }
            } else {
                // End our drag at the last in-window point, without logging
                // the location or timing of the actual release elsewhere.
                if self.down[i] == Some(true) {
                    if let Some(&(_, x, y, _)) = b.moves.last() {
                        b.clicks.push((now, x, y, button, false));
                    }
                }
                self.down[i] = None;
            }
        }
    }
}

fn poll_loop(stop: Arc<AtomicBool>, buffers: Arc<Mutex<Buffers>>, scope: Scope) {
    let kinds = cursor_kinds();
    let window = match &scope {
        Scope::Window(w) => Some(w.target),
        Scope::Display(_) => None,
    };
    let mut buttons = Buttons { down: [window.is_none().then_some(false); 2] };
    let mut last_pos = None;
    let mut kind = CursorKind::Arrow;
    let mut tick = 0u32;
    while !stop.load(Ordering::SeqCst) {
        let now = Instant::now();
        let mapping = match &scope {
            Scope::Window(w) if w.stop_time.get().is_some() => break,
            Scope::Window(w) => w.target.mapping(w.bounds, w.output),
            Scope::Display(_) => None,
        };
        let map = |x, y, w, h| match &scope {
            Scope::Display(display) => {
                let (lx, ly) = display.to_logical(x, y);
                Some((lx, ly, w / display.scale, h / display.scale))
            }
            Scope::Window(_) => mapping.as_ref()?.map(x, y, w, h),
        };
        let mut p = POINT::default();
        let pos = unsafe { if window.is_some() { GetPhysicalCursorPos(&mut p) } else { GetCursorPos(&mut p) } };
        let point = pos.ok().and_then(|_| match &scope {
            Scope::Display(display) => Some(display.to_logical(p.x as f64, p.y as f64)),
            Scope::Window(w) => mapping.as_ref()?.cursor(w.target, p),
        });
        if let Some((x, y)) = point {
            // cursor shape is comparatively expensive; refresh at ~30 Hz
            if tick % 4 == 0 || last_pos.is_none() {
                kind = current_cursor(&kinds);
            }
            let down = |vk: VIRTUAL_KEY| unsafe { GetAsyncKeyState(vk.0 as i32) } as u16 & 0x8000 != 0;
            let states = [down(VK_LBUTTON), down(VK_RBUTTON)];
            let mut b = buffers.lock().unwrap();
            let kind_changed = b.moves.last().map(|m| m.3 != kind).unwrap_or(true);
            if point != last_pos || kind_changed {
                b.moves.push((now, x, y, kind));
            }
            buttons.sample(&mut b, now, point, states);
            last_pos = point;
        } else if window.is_some() && last_pos.take().is_some() {
            buttons.sample(&mut buffers.lock().unwrap(), now, None, [false; 2]);
        }
        // while typing, follow the text caret (~16 Hz)
        if tick % 7 == 0 {
            let typing = buffers.lock().unwrap().keys.last().map(|k| now.duration_since(k.0) < Duration::from_secs(2)).unwrap_or(false);
            if typing {
                if let Some((x, y, w, h)) = caret(window).and_then(|(x, y, w, h)| map(x, y, w, h)) {
                    buffers.lock().unwrap().carets.push((now, x, y, w, h));
                }
            }
        }
        tick = tick.wrapping_add(1);
        thread::sleep(Duration::from_millis(8));
    }
}

impl InputTracker {
    /// Start logging; positions are mapped through `display`'s coordinate space.
    pub fn start(display: Display) -> Self {
        Self::spawn(Scope::Display(display))
    }

    pub fn start_window(target: WindowTarget, info: &crate::StartInfo, stop_time: Arc<OnceLock<u64>>) -> Self {
        Self::spawn(Scope::Window(Window { target, bounds: info.bounds, output: (info.width, info.height), stop_time }))
    }

    fn spawn(scope: Scope) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let buffers = Arc::new(Mutex::new(Buffers::default()));
        let window = match &scope { Scope::Window(w) => Some(w.clone()), Scope::Display(_) => None };
        let state = Hook { buffers: buffers.clone(), window, held: RefCell::default() };
        let (s, b) = (stop.clone(), buffers.clone());
        let poll = thread::Builder::new().name("screencraft-input".into()).spawn(move || poll_loop(s, b, scope)).ok();
        // A timeout must not leave a detached hook with no owner to stop it.
        let (tx, rx) = std::sync::mpsc::sync_channel(0);
        let hook = thread::Builder::new()
            .name("screencraft-keys".into())
            .spawn(move || hook_loop(tx, state))
            .ok()
            .and_then(|h| rx.recv_timeout(Duration::from_secs(2)).ok().map(|tid| (h, tid)));
        Self { stop, buffers, poll, hook }
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some((h, tid)) = self.hook.take() {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
            let _ = h.join();
        }
        if let Some(t) = self.poll.take() {
            let _ = t.join();
        }
    }

    /// Stop logging and convert the log to times relative to `zero`.
    pub fn finish(mut self, zero: Instant, bounds: Rect) -> InputLog {
        self.shutdown();
        let buf = std::mem::take(&mut *self.buffers.lock().unwrap());
        let rel = |at: Instant| at.saturating_duration_since(zero).as_secs_f64() * 1000.0;
        InputLog {
            bounds,
            moves: buf.moves.iter().map(|m| MoveEvent { t: rel(m.0), x: m.1, y: m.2, cursor: m.3 }).collect(),
            clicks: buf.clicks.iter().map(|c| ClickEvent { t: rel(c.0), x: c.1, y: c.2, button: c.3, down: c.4 }).collect(),
            keys: buf.keys.iter().map(|k| KeyEvent { t: rel(k.0), key: k.1.to_string(), down: true, mods: k.2, label: k.3.clone() }).collect(),
            carets: buf.carets.iter().map(|c| CaretEvent { t: rel(c.0), x: c.1, y: c.2, w: c.3, h: c.4 }).collect(),
        }
    }
}

impl Drop for InputTracker {
    fn drop(&mut self) {
        // Startup and encoder errors may bypass finish().
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_clicks_ignore_external_drag_and_end_at_last_visible_position() {
        let mut b = Buffers::default();
        let mut buttons = Buttons { down: [None; 2] };
        let now = Instant::now();
        let pos = Some((2.0, 3.0));
        buttons.sample(&mut b, now, pos, [true, false]);
        buttons.sample(&mut b, now, pos, [false, false]);
        assert!(b.clicks.is_empty());
        buttons.sample(&mut b, now, pos, [true, false]);
        b.moves.push((now, 7.0, 9.0, CursorKind::Arrow));
        buttons.sample(&mut b, now, None, [false; 2]);
        buttons.sample(&mut b, now, pos, [true, true]);
        buttons.sample(&mut b, now, pos, [false; 2]);
        assert_eq!(b.clicks, [(now, 2.0, 3.0, Button::Left, true), (now, 7.0, 9.0, Button::Left, false)]);
    }
}

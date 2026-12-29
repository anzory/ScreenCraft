//! The root window owns the notification icon. All shell calls and subclass
//! changes stay on its UI thread, including cleanup during window destruction.
use super::State;
use eframe::egui::{Context, ViewportId};
use image::{Rgba, RgbaImage};
use std::{cell::Cell, ptr::null_mut, rc::Rc, sync::mpsc};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        UI::{Shell::*, WindowsAndMessaging::*},
    },
};

const ICON_ID: u32 = 1;
const CALLBACK: u32 = WM_APP + 0x53;
const NIN_KEYSELECT: u32 = NIN_SELECT | NINF_KEY;
const SIZE: u32 = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Event {
    Toggle,
    Menu,
    Minimize,
    DisplaysChanged,
}

fn notification(param: LPARAM) -> Option<Event> {
    // Shell v4 sends semantic notifications in addition to raw mouse events.
    // Acting on both would toggle twice on a single click.
    if (param as u32 >> 16) != ICON_ID {
        return None;
    }
    match param as u32 & 0xffff {
        NIN_SELECT | NIN_KEYSELECT => Some(Event::Toggle),
        WM_CONTEXTMENU => Some(Event::Menu),
        _ => None,
    }
}

// eframe shows the root after the first frame. winit can also reapply
// WS_VISIBLE directly when changing other window flags.
fn hidden_position_flags(flags: u32) -> u32 {
    (flags & !SWP_SHOWWINDOW) | SWP_NOACTIVATE
}

fn hidden_style(index: i32, style: u32) -> u32 {
    match index {
        GWL_STYLE => style & !WS_VISIBLE,
        GWL_EXSTYLE => style | WS_EX_NOACTIVATE,
        _ => style,
    }
}

fn tooltip(text: &str) -> [u16; 128] {
    let mut buffer = [0; 128];
    let mut len = 0;
    for ch in text.chars() {
        if ch == '\0' || len + ch.len_utf16() >= buffer.len() {
            break;
        }
        len += ch.encode_utf16(&mut buffer[len..]).len();
    }
    buffer
}

struct Icon(HICON);

impl Icon {
    fn new(base: &RgbaImage, state: State) -> Result<Self, String> {
        let badge = Rgba(match state {
            State::Idle => [255, 255, 255, 255],
            State::Recording => [245, 52, 66, 255],
            State::Streaming => [31, 214, 119, 255],
            State::Both => [255, 132, 26, 255],
            State::Warning => [255, 219, 44, 255],
        });
        let mut pixels = base.clone();
        let mut mask = [0u8; (SIZE * SIZE / 8) as usize];
        for (x, y, pixel) in pixels.enumerate_pixels_mut() {
            let distance = x.abs_diff(24).pow(2) + y.abs_diff(24).pow(2);
            if distance <= 36 {
                *pixel = badge;
            } else if distance <= 56 {
                *pixel = Rgba([23, 24, 30, 255]);
            }
            if pixel[3] == 0 {
                mask[((y * SIZE + x) / 8) as usize] |= 0x80 >> (x % 8);
            }
            pixel.0.swap(0, 2); // CreateIcon expects BGRA.
        }
        // Both the 1-bit AND mask and 32-bit color rows are DWORD-aligned.
        let handle = unsafe {
            CreateIcon(
                null_mut(),
                SIZE as i32,
                SIZE as i32,
                1,
                32,
                mask.as_ptr(),
                pixels.as_ptr(),
            )
        };
        if handle.is_null() {
            return Err(format!(
                "Could not create tray icon: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(Self(handle))
    }
}

impl Drop for Icon {
    fn drop(&mut self) {
        unsafe { DestroyIcon(self.0) };
    }
}

struct Hook {
    ctx: Context,
    sender: mpsc::Sender<Event>,
    taskbar_created: u32,
    refresh: Cell<bool>,
    hidden: Cell<bool>,
    minimize: Cell<bool>,
    registered: Cell<bool>,
    detached: Cell<bool>,
}

impl Hook {
    fn detach(self: &Rc<Self>, hwnd: HWND) {
        if self.detached.replace(true) {
            return;
        }
        let id = Rc::as_ptr(self) as usize;
        // Only a successful removal releases the subclass's own strong reference.
        // Even a failed removal leaves a valid, inert callback.
        if unsafe { RemoveWindowSubclass(hwnd, Some(subclass), id) } != 0 {
            unsafe { drop(Rc::from_raw(id as *const Hook)) };
        }
        if self.registered.replace(false) {
            unsafe { Shell_NotifyIconW(NIM_DELETE, &identity(hwnd)) };
        }
    }
}

unsafe extern "system" fn subclass(
    hwnd: HWND,
    message: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    // The subclass owns one Rc until detach. Hold a separate reference across
    // reentrant calls, which can run WM_NCDESTROY or drop the application.
    let hook = unsafe {
        Rc::increment_strong_count(id as *const Hook);
        Rc::from_raw(id as *const Hook)
    };
    if !hook.detached.get() {
        match message {
            WM_NCDESTROY => hook.detach(hwnd),
            WM_DISPLAYCHANGE | WM_DPICHANGED => {
                let _ = hook.sender.send(Event::DisplaysChanged);
                hook.ctx.request_repaint_of(ViewportId::ROOT);
            }
            msg if msg == hook.taskbar_created => {
                hook.refresh.set(true);
                hook.ctx.request_repaint_of(ViewportId::ROOT);
            }
            CALLBACK => {
                if let Some(event) = notification(lp) {
                    let _ = hook.sender.send(event);
                    hook.ctx.request_repaint_of(ViewportId::ROOT);
                }
                return 0;
            }
            WM_SYSCOMMAND if wp as u32 & 0xfff0 == SC_MINIMIZE && hook.minimize.get() => {
                let _ = hook.sender.send(Event::Minimize);
                hook.ctx.request_repaint_of(ViewportId::ROOT);
                return 0;
            }
            WM_WINDOWPOSCHANGING if hook.hidden.get() && lp != 0 => {
                let pos = unsafe { &mut *(lp as *mut WINDOWPOS) };
                pos.flags = hidden_position_flags(pos.flags);
            }
            WM_STYLECHANGING if hook.hidden.get() && lp != 0 => {
                let style = unsafe { &mut *(lp as *mut STYLESTRUCT) };
                style.styleNew = hidden_style(wp as i32, style.styleNew);
            }
            _ => {}
        }
    }
    unsafe { DefSubclassProc(hwnd, message, wp, lp) }
}

fn identity(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ICON_ID,
        ..Default::default()
    }
}

pub(super) struct Tray {
    hwnd: HWND,
    hook: Rc<Hook>,
    events: mpsc::Receiver<Event>,
    base: RgbaImage,
    icon: Icon,
    state: State,
    tip: String,
    had_noactivate: bool,
}

impl Tray {
    pub(super) fn new(hwnd: isize, ctx: &Context, start_hidden: bool) -> Result<Self, String> {
        let hwnd = hwnd as HWND;
        let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        if hwnd.is_null() || taskbar_created == 0 {
            return Err("Could not register tray messages.".into());
        }
        let base = image::load_from_memory(include_bytes!("../../../icon.png"))
            .map_err(|e| e.to_string())?
            .thumbnail_exact(SIZE, SIZE)
            .into_rgba8();
        let icon = Icon::new(&base, State::Idle)?;
        let (sender, events) = mpsc::channel();
        let hook = Rc::new(Hook {
            ctx: ctx.clone(),
            sender,
            taskbar_created,
            refresh: Cell::new(false),
            hidden: Cell::new(false),
            minimize: Cell::new(false),
            registered: Cell::new(false),
            detached: Cell::new(false),
        });
        let id = Rc::into_raw(hook.clone()) as usize;
        if unsafe { SetWindowSubclass(hwnd, Some(subclass), id, 0) } == 0 {
            unsafe { drop(Rc::from_raw(id as *const Hook)) };
            return Err("Could not attach the tray to the recorder window.".into());
        }
        let mut tray = Self {
            hwnd,
            hook,
            events,
            base,
            icon,
            state: State::Idle,
            tip: String::new(),
            had_noactivate: false,
        };
        // Never hide the window until the icon can actually restore it.
        tray.update(State::Idle, "ScreenCraft", false)?;
        if start_hidden {
            tray.set_hidden(true);
        }
        Ok(tray)
    }

    pub(super) fn set_hidden(&mut self, hidden: bool) {
        if self.hook.detached.get() || self.hook.hidden.replace(hidden) == hidden {
            return;
        }
        unsafe {
            let style = GetWindowLongW(self.hwnd, GWL_EXSTYLE) as u32;
            if hidden {
                self.had_noactivate = style & WS_EX_NOACTIVATE != 0;
                SetWindowLongW(self.hwnd, GWL_EXSTYLE, (style | WS_EX_NOACTIVATE) as i32);
                if IsWindowVisible(self.hwnd) != 0 {
                    ShowWindow(self.hwnd, SW_HIDE);
                }
            } else {
                if !self.had_noactivate {
                    SetWindowLongW(self.hwnd, GWL_EXSTYLE, (style & !WS_EX_NOACTIVATE) as i32);
                }
                ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                self.hook.ctx.request_repaint_of(ViewportId::ROOT);
            }
        }
    }

    pub(super) fn hidden(&self) -> bool {
        self.hook.hidden.get()
    }

    pub(super) fn events(&self) -> impl Iterator<Item = Event> + '_ {
        self.events.try_iter()
    }

    pub(super) fn update(
        &mut self,
        state: State,
        tip: &str,
        minimize_to_tray: bool,
    ) -> Result<(), String> {
        if self.hook.detached.get() {
            return Err("The tray window was destroyed.".into());
        }
        self.hook.minimize.set(minimize_to_tray);
        let refresh = self.hook.refresh.replace(false);
        let registered = self.hook.registered.get();
        if registered && !refresh && self.state == state && self.tip == tip {
            return Ok(());
        }
        let changed_icon = self.state != state;
        if changed_icon {
            self.icon = Icon::new(&self.base, state)?;
            self.state = state;
        }
        let mut data = NOTIFYICONDATAW {
            uFlags: NIF_TIP | NIF_SHOWTIP,
            uCallbackMessage: CALLBACK,
            hIcon: self.icon.0,
            szTip: tooltip(tip),
            ..identity(self.hwnd)
        };
        // Updating an elapsed-time tooltip needn't copy or redraw the icon.
        if changed_icon || refresh {
            data.uFlags |= NIF_ICON;
        }
        // TaskbarCreated may mean Explorer restarted or just a DPI change.
        // Modify an existing icon first, then re-add if Explorer lost it.
        if !registered || unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) } == 0 {
            data.uFlags |= NIF_MESSAGE | NIF_ICON;
            if unsafe { Shell_NotifyIconW(NIM_ADD, &data) } == 0 {
                // A restart may race Explorer's notification area initialization.
                // Retry even if the cached tooltip hasn't changed.
                self.hook.refresh.set(true);
                return Err("Windows could not register the ScreenCraft tray icon.".into());
            }
            self.hook.registered.set(true);
            data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            if unsafe { Shell_NotifyIconW(NIM_SETVERSION, &data) } == 0 {
                unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
                self.hook.registered.set(false);
                return Err("Windows could not enable tray icon controls.".into());
            }
        }
        self.tip.clear();
        self.tip.push_str(tip);
        Ok(())
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        self.hook.detach(self.hwnd);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_hidden_guard_keeps_position_and_style_changes_without_showing() {
        assert_eq!(
            hidden_position_flags(SWP_SHOWWINDOW | SWP_NOMOVE),
            SWP_NOACTIVATE | SWP_NOMOVE,
        );
        assert_eq!(
            hidden_position_flags(SWP_HIDEWINDOW),
            SWP_NOACTIVATE | SWP_HIDEWINDOW,
        );
        assert_eq!(hidden_style(GWL_STYLE, WS_VISIBLE | WS_CAPTION), WS_CAPTION);
        assert_eq!(
            hidden_style(GWL_EXSTYLE, WS_EX_LAYERED),
            WS_EX_NOACTIVATE | WS_EX_LAYERED,
        );
    }

    #[test]
    fn tray_notification_handles_mouse_and_keyboard_once() {
        let event = |msg| notification(((ICON_ID << 16) | msg) as LPARAM);
        assert_eq!(event(NIN_SELECT), Some(Event::Toggle));
        assert_eq!(event(NIN_KEYSELECT), Some(Event::Toggle));
        assert_eq!(event(WM_CONTEXTMENU), Some(Event::Menu));
        assert_eq!(event(WM_LBUTTONUP), None);
        assert_eq!(event(WM_RBUTTONUP), None);
        assert_eq!(notification(NIN_SELECT as LPARAM), None);
    }

    #[test]
    fn tray_tooltip_preserves_complete_utf16_characters_and_terminator() {
        let tip = tooltip(&format!("{}🎥", "a".repeat(126)));
        assert_eq!(&tip[126..], &[0, 0]);
        let tip = tooltip(&format!("{}🎥x", "a".repeat(125)));
        assert!(String::from_utf16(&tip[..127]).unwrap().ends_with('🎥'));
        assert_eq!(tip[127], 0);
    }
}

//! A notification-area popup runs its own modal loop. Keep both that loop and
//! recent-project disk reads off the recorder's event thread.
use crate::recorder::{Mode, Phase};
use eframe::egui;
use screencraft_engine::package::list_packages;
use std::{
    io,
    path::PathBuf,
    ptr::{null, null_mut},
    sync::mpsc,
};
use windows_sys::{
    core::w,
    Win32::{Foundation::POINT, UI::WindowsAndMessaging::*},
};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Command {
    Show,
    Hide,
    Start,
    Stop,
    Screenshot,
    StartStream,
    StopStream,
    Source(Mode),
    Project(PathBuf),
    Folder,
    Consent(bool),
    Settings,
    Exit,
}

pub(super) struct Snapshot {
    pub hidden: bool,
    pub can_hide: bool,
    pub phase: Phase,
    pub stream_active: bool,
    pub stream_only: bool,
    pub mode: Mode,
    pub allowed: bool,
    pub primary: bool,
    pub recordings_dir: PathBuf,
    pub can_exit: bool,
    pub can_start: bool,
}

impl Snapshot {
    fn ready(&self) -> bool {
        self.can_start && self.phase == Phase::Idle && !self.stream_active && !self.stream_only
    }

    fn recording(&self) -> (&'static str, Option<Command>) {
        match self.phase {
            Phase::Idle => ("Start recording", self.ready().then_some(Command::Start)),
            Phase::Finishing => ("Finishing…", None),
            _ if self.stream_only => ("Start recording", None),
            Phase::Countdown if self.stream_active => {
                ("Cancel countdown and stream", Some(Command::Stop))
            }
            Phase::Countdown => ("Cancel countdown", Some(Command::Stop)),
            _ if self.stream_active => ("Stop recording and stream", Some(Command::Stop)),
            _ => ("Stop recording", Some(Command::Stop)),
        }
    }

    fn stream(&self) -> (&'static str, Option<Command>) {
        if self.stream_active {
            ("Stop stream", Some(Command::StopStream))
        } else {
            let enabled = self.ready() || (self.phase == Phase::Recording && !self.stream_only);
            (
                "Start stream (Live settings)…",
                enabled.then_some(Command::StartStream),
            )
        }
    }

    fn consent(&self) -> Option<Command> {
        // The primary instance can revoke access even during agent capture.
        (self.primary && (self.ready() || self.allowed)).then_some(Command::Consent(!self.allowed))
    }
}

pub(super) fn open(ctx: &egui::Context, snapshot: Snapshot) -> io::Result<mpsc::Receiver<Command>> {
    let (tx, rx) = mpsc::channel();
    let ctx = ctx.clone();
    std::thread::Builder::new()
        .name("tray-menu".into())
        .spawn(move || {
            match track(snapshot) {
                Ok(Some(command)) => {
                    let _ = tx.send(command);
                }
                Ok(None) => {}
                Err(error) => {
                    log::warn!(target: "screencraft", "tray menu failed, {:?}, OS code {:?}", error.kind(), error.raw_os_error());
                    eprintln!("ScreenCraft tray menu: {error}");
                }
            }
            // Wake a hidden recorder on dismissal, too, so it can retire the receiver.
            drop(tx);
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        })?;
    Ok(rx)
}

fn track(snapshot: Snapshot) -> io::Result<Option<Command>> {
    let mut point = POINT::default();
    // Sample the click position before reading the recordings directory.
    if unsafe { GetCursorPos(&mut point) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut commands = Vec::new();
    let menu = build(&snapshot, &mut commands)?;
    // SAFETY: this thread owns both handles. STATIC is a system class. The
    // owner is a hidden top-level tool window, independent of the recorder.
    let id = unsafe {
        let owner = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("STATIC"),
            null(),
            WS_POPUP,
            point.x,
            point.y,
            0,
            0,
            null_mut(),
            null_mut(),
            null_mut(),
            null(),
        );
        if owner.is_null() {
            return Err(io::Error::last_os_error());
        }
        // Tray menus need a foreground owner for outside-click dismissal.
        SetForegroundWindow(owner);
        let id = TrackPopupMenu(
            menu.0,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_WORKAREA,
            point.x,
            point.y,
            0,
            owner,
            null(),
        );
        PostMessageW(owner, WM_NULL, 0, 0);
        DestroyWindow(owner);
        id as usize
    };
    // 0 is cancellation. Only enabled items have nonzero command IDs.
    Ok(id
        .checked_sub(1)
        .and_then(|index| commands.into_iter().nth(index)))
}

fn build(state: &Snapshot, commands: &mut Vec<Command>) -> io::Result<Popup> {
    let root = Popup::new()?;
    let mut add = |menu: &Popup, label: &str, action: Option<Command>, checked: bool| {
        let mut flags = if checked { MF_CHECKED } else { MF_STRING };
        let id = if let Some(action) = action {
            commands.push(action);
            commands.len()
        } else {
            flags |= MF_GRAYED;
            0
        };
        menu.append(flags, id, label)
    };
    if state.hidden {
        add(&root, "Show recorder", Some(Command::Show), false)?;
    } else {
        add(
            &root,
            "Hide recorder",
            state.can_hide.then_some(Command::Hide),
            false,
        )?;
    }
    root.separator()?;
    let (label, action) = state.recording();
    add(&root, label, action, false)?;
    let ready = state.ready();
    let can_shoot =
        (ready && !(state.hidden && state.mode == Mode::Camera)) || state.phase == Phase::Recording;
    add(
        &root,
        "Take screenshot",
        can_shoot.then_some(Command::Screenshot),
        false,
    )?;
    let (label, action) = state.stream();
    add(&root, label, action, false)?;

    let sources = Popup::new()?;
    for (mode, label) in [
        (Mode::Display, "Display"),
        (Mode::Window, "Window"),
        (Mode::Area, "Area"),
        (Mode::Camera, "Camera"),
        (Mode::PrivateDesktop, "Private desktop"),
    ] {
        add(
            &sources,
            label,
            ready.then_some(Command::Source(mode)),
            state.mode == mode,
        )?;
    }
    root.submenu("Capture source", sources, ready)?;
    root.separator()?;
    let projects = Popup::new()?;
    if ready {
        let recent = list_packages(&state.recordings_dir);
        if recent.is_empty() {
            add(&projects, "No projects yet", None, false)?;
        }
        for (pkg, _) in recent.into_iter().take(8) {
            let title = pkg.load_project().ok().map(|p| p.name).unwrap_or_else(|| {
                pkg.dir
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            });
            add(
                &projects,
                &project_label(&title),
                Some(Command::Project(pkg.dir)),
                false,
            )?;
        }
    }
    root.submenu("Recent projects", projects, ready)?;
    add(
        &root,
        "Open recordings folder",
        Some(Command::Folder),
        false,
    )?;
    root.separator()?;
    add(
        &root,
        "Allow agent recording",
        state.consent(),
        state.allowed,
    )?;
    add(
        &root,
        "Settings…",
        ready.then_some(Command::Settings),
        false,
    )?;
    let exit = state.can_exit && state.phase == Phase::Idle && !state.stream_active;
    add(
        &root,
        "Exit ScreenCraft",
        exit.then_some(Command::Exit),
        false,
    )?;
    Ok(root)
}

fn project_label(title: &str) -> String {
    // A project title is data, never a Win32 mnemonic or shortcut column.
    let mut chars = title.trim().chars().map(|ch| match ch {
        '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => ' ',
        _ if ch.is_control() || ch.is_whitespace() => ' ',
        _ => ch,
    });
    let mut name: String = chars.by_ref().take(64).collect();
    if chars.next().is_some() {
        name.push('…');
    }
    if name.trim().is_empty() {
        "Untitled project".into()
    } else {
        name.trim().replace('&', "&&")
    }
}

struct Popup(HMENU);

impl Popup {
    fn new() -> io::Result<Self> {
        let handle = unsafe { CreatePopupMenu() };
        if handle.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(handle))
        }
    }

    fn append(&self, flags: MENU_ITEM_FLAGS, id: usize, label: &str) -> io::Result<()> {
        let wide: Vec<_> = label.encode_utf16().chain([0]).collect();
        // SAFETY: AppendMenuW copies the terminated label before returning.
        if unsafe { AppendMenuW(self.0, flags, id, wide.as_ptr()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn separator(&self) -> io::Result<()> {
        self.append(MF_SEPARATOR, 0, "")
    }

    fn submenu(&self, label: &str, child: Popup, enabled: bool) -> io::Result<()> {
        let flags = MF_POPUP | if enabled { MF_ENABLED } else { MF_GRAYED };
        self.append(flags, child.0 as usize, label)?;
        // DestroyMenu recursively owns attached submenus only after success.
        std::mem::forget(child);
        Ok(())
    }
}

impl Drop for Popup {
    fn drop(&mut self) {
        unsafe {
            DestroyMenu(self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_project_titles_are_bounded_literal_text() {
        assert_eq!(project_label("  A&B\tC\0D\nE "), "A&&B C D E");
        assert_eq!(project_label("\0\u{202e}\n"), "Untitled project");
        assert_eq!(
            project_label(&"🎬".repeat(65)),
            format!("{}…", "🎬".repeat(64))
        );
    }

    fn idle() -> Snapshot {
        Snapshot {
            hidden: false,
            can_hide: true,
            phase: Phase::Idle,
            stream_active: false,
            stream_only: false,
            mode: Mode::Display,
            allowed: false,
            primary: true,
            recordings_dir: PathBuf::new(),
            can_exit: true,
            can_start: true,
        }
    }

    #[test]
    fn tray_consent_is_primary_only_and_can_be_revoked_while_busy() {
        let mut state = idle();
        assert_eq!(state.consent(), Some(Command::Consent(true)));
        state.primary = false;
        assert_eq!(state.consent(), None);
        state.phase = Phase::Recording;
        state.allowed = true;
        assert_eq!(state.consent(), None);
        state.primary = true;
        assert_eq!(state.consent(), Some(Command::Consent(false)));
        state.allowed = false;
        assert_eq!(state.consent(), None);
    }

    #[test]
    fn tray_commands_distinguish_stream_and_recording_lifetimes() {
        let mut state = idle();
        assert_eq!(state.recording().1, Some(Command::Start));
        state.phase = Phase::Countdown;
        assert_eq!(state.recording(), ("Cancel countdown", Some(Command::Stop)));
        assert_eq!(state.stream().1, None);
        state.phase = Phase::Recording;
        assert_eq!(state.stream().1, Some(Command::StartStream));
        state.stream_active = true;
        assert_eq!(
            state.recording(),
            ("Stop recording and stream", Some(Command::Stop))
        );
        assert_eq!(state.stream().1, Some(Command::StopStream));
        state.stream_only = true;
        assert_eq!(state.recording().1, None);
        assert_eq!(state.stream().1, Some(Command::StopStream));
        state.phase = Phase::Finishing;
        state.stream_active = false;
        assert_eq!(state.recording().1, None);
        assert_eq!(state.stream().1, None);
    }
}

//! Windows tray policy and dispatch. The shell can outlive an egui UI pass, so
//! control, shortcut, and notification handling belongs in App::logic.
use super::*;
use menu::{Command, Snapshot as MenuSnapshot};
use native::{Event, Tray};
use policy::{may_hide, state, State};
use screencraft_control::instance::Instance;
use std::sync::mpsc::{Receiver, TryRecvError};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    IsIconic, IsWindowVisible, SetWindowPos, ShowWindow, HWND_TOP, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOOWNERZORDER, SWP_NOSIZE, SW_SHOWNOACTIVATE,
};

mod menu;
mod native;
mod policy;
pub(crate) mod startup;

#[derive(Default)]
pub(super) struct Desktop {
    pub(super) owner: Option<Instance>,
    icon: Option<Tray>,
    retry_at: Option<Instant>,
    menu: Option<Receiver<Command>>,
    pub(super) show_with_editor: bool,
    restored_frame: Option<u64>,
    return_to_tray: bool,
    exiting: bool,
}

impl Desktop {
    pub(super) fn primary(&self) -> bool {
        self.owner.is_some()
    }

    fn set_hidden(&mut self, hidden: bool) {
        if let Some(icon) = &mut self.icon {
            icon.set_hidden(hidden);
            if let Some(owner) = &self.owner {
                owner.set_hidden(icon.hidden());
            }
        }
    }

    pub(super) fn defer_dialogs(&self, ctx: &egui::Context) -> bool {
        // eframe 0.36 can paint a hidden Windows root directly from new_events,
        // outside the event-loop context needed to create an immediate viewport.
        // ShowWindow is synchronous, but only the next redraw is safe. A discarded
        // layout pass in the same frame must not open the dialog either.
        if self.restored_frame == Some(ctx.cumulative_frame_nr()) {
            ctx.request_repaint();
            return true;
        }
        false
    }
}

impl App {
    pub fn new_windows(
        cc: &eframe::CreationContext<'_>,
        owner: Option<Instance>,
        hidden: bool,
        background: bool,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let RawWindowHandle::Win32(handle) = cc.window_handle()?.as_raw() else {
            return Err("Missing Windows recorder handle".into());
        };
        let hwnd = handle.hwnd.get();
        let ctx = &cc.egui_ctx;
        // Install the guard before eframe shows the first rendered frame. In
        // particular a failed --tray request must never launch a visible recorder.
        let icon = match Tray::new(hwnd, ctx, hidden) {
            Err(error) if hidden && background => return Err(error.into()),
            result => result,
        };
        let mut app = Self::new_native(cc, owner.is_some(), !background && !hidden);
        app.tray.owner = owner;
        match icon {
            Ok(tray) => {
                app.tray.icon = Some(tray);
                app.tray.set_hidden(hidden);
            }
            Err(error) => app.rec.show_error(error),
        }
        if hidden {
            // Populate initial display geometry once, without starting input meters.
            app.rec.request_sources();
        }
        Ok(app)
    }

    pub(super) fn tray_hidden(&self) -> bool {
        self.tray.icon.as_ref().is_some_and(Tray::hidden)
    }

    pub(super) fn background_capture(&self) -> bool {
        self.tray_hidden() || self.tray.return_to_tray
    }

    fn panel_parked(&self) -> bool {
        self.rec.phase == Phase::Idle && !self.editors.is_empty() && !self.tray.show_with_editor
    }

    fn can_hide(&self) -> bool {
        self.tray.icon.is_some()
            && self.tray.retry_at.is_none()
            && self.window_picker.is_none()
            && self.area_picker.is_none()
            && !self.show_settings
            && !self.private.open
            && !self.show_permissions
            && !self.streams.open
            && self.compressor.is_none()
            && may_hide(
                self.rec.phase,
                self.rec.mcp_indicator(),
                self.streams.active,
            )
    }

    fn can_start(&self) -> bool {
        self.rec.phase == Phase::Idle
            && !self.streams.active
            && !self.shot_busy()
            && self.area_picker.is_none()
            && self.window_picker.is_none()
            && !self
                .preview_job
                .as_ref()
                .is_some_and(|job| !job.is_finished())
    }

    fn can_exit(&self) -> bool {
        self.can_start()
            && !self.export_busy()
            && self.compressor.is_none()
            && self.pending_open.is_empty()
    }

    fn hide_panel(&mut self, ctx: &egui::Context) -> bool {
        if !self.can_hide() {
            return false;
        }
        self.rec.close_menu();
        self.rec.close_source_preview();
        self.tray.show_with_editor = false;
        self.tray.set_hidden(true);
        ctx.request_repaint();
        self.tray_hidden()
    }

    pub(super) fn show_panel(&mut self, ctx: &egui::Context) {
        if self.tray_hidden() {
            self.tray.restored_frame = Some(ctx.cumulative_frame_nr());
        }
        self.tray.show_with_editor = !self.editors.is_empty();
        self.tray.return_to_tray = false;
        self.tray.set_hidden(false);
        if let Some(hwnd) = self.native_window {
            // A second launch can target an ordinary minimized or obscured
            // recorder. Bring it into view without taking keyboard focus.
            unsafe {
                if IsIconic(hwnd as _) != 0 {
                    self.tray.restored_frame = Some(ctx.cumulative_frame_nr());
                    ShowWindow(hwnd as _, SW_SHOWNOACTIVATE);
                }
                SetWindowPos(
                    hwnd as _,
                    HWND_TOP,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                );
            }
        }
        ctx.request_repaint_of(ViewportId::ROOT);
    }

    pub(super) fn close_to_tray(&mut self, ctx: &egui::Context) -> bool {
        if self.tray.exiting || self.autorecord.is_some() || self.shot.is_some() {
            return false;
        }
        if self.prefs.tray.close && self.tray.icon.is_some() && self.tray.retry_at.is_none() {
            if !self.hide_panel(ctx) {
                self.rec
                    .show_error("Finish the open dialog before hiding ScreenCraft.");
            }
            return true;
        }
        false
    }

    pub(super) fn editor_transition(&mut self, ctx: &egui::Context, had_editors: bool) {
        if had_editors && self.editors.is_empty() {
            self.tray.show_with_editor = false;
            if self.prefs.tray.after_editor && self.rec.phase == Phase::Idle {
                self.hide_panel(ctx);
            }
            ctx.request_repaint();
        }
    }

    pub(super) fn show_countdown_from_tray(&mut self, ctx: &egui::Context) {
        if self.tray_hidden() {
            self.show_panel(ctx);
            self.tray.return_to_tray = true;
        }
    }

    pub(super) fn indicator_visible(&self, ctx: &egui::Context) -> bool {
        !self.tray_hidden()
            && self.native_window.is_some_and(|hwnd| unsafe {
                IsWindowVisible(hwnd as _) != 0 && IsIconic(hwnd as _) == 0
            })
            && ctx.input(|i| i.viewport().visible() != Some(false))
    }

    fn open_tray_menu(&mut self, ctx: &egui::Context) {
        if self.tray.menu.is_some() {
            return;
        }
        let snapshot = MenuSnapshot {
            hidden: self.tray_hidden()
                || self.panel_parked()
                || ctx.input(|i| i.viewport().minimized == Some(true)),
            can_hide: self.can_hide(),
            phase: self.rec.phase,
            stream_active: self.streams.active,
            stream_only: self.streams.only,
            mode: self.rec.mode,
            allowed: self.rec.agent_recording_allowed,
            primary: self.tray.primary(),
            recordings_dir: self.prefs.recordings_dir.clone(),
            can_exit: self.can_exit(),
            can_start: self.can_start(),
        };
        match menu::open(ctx, snapshot) {
            Ok(rx) => self.tray.menu = Some(rx),
            Err(e) => self.rec.show_error(e.to_string()),
        }
    }

    pub(super) fn pump_tray(&mut self, ctx: &egui::Context) {
        if self
            .tray
            .owner
            .as_ref()
            .is_some_and(Instance::take_show_request)
        {
            self.show_panel(ctx);
        }
        let events: Vec<_> = self.tray.icon.iter().flat_map(Tray::events).collect();
        for event in events {
            match event {
                Event::DisplaysChanged => self.rec.request_sources(),
                Event::Menu => self.open_tray_menu(ctx),
                Event::Toggle
                    if self.tray_hidden()
                        || self.panel_parked()
                        || ctx.input(|i| i.viewport().minimized == Some(true)) =>
                {
                    self.show_panel(ctx)
                }
                Event::Toggle | Event::Minimize => {
                    self.hide_panel(ctx);
                }
            }
        }
        if let Some(rx) = &self.tray.menu {
            match rx.try_recv() {
                Ok(command) => {
                    self.tray.menu = None;
                    self.tray_command(ctx, command);
                }
                Err(TryRecvError::Disconnected) => self.tray.menu = None,
                Err(TryRecvError::Empty) => {}
            }
        }
    }

    fn tray_command(&mut self, ctx: &egui::Context, command: Command) {
        // The user can keep the popup open while MCP changes state. Recheck
        // authority and phase now, rather than trusting a stale menu snapshot.
        match command {
            Command::Show => self.show_panel(ctx),
            Command::Hide => {
                self.hide_panel(ctx);
            }
            Command::Start if self.can_start() => {
                if self.begin_recording(ctx, false).is_err() {
                    self.show_panel(ctx);
                }
            }
            Command::Stop if !self.streams.only && self.rec.phase != Phase::Idle => {
                self.finish_recording(ctx, false)
            }
            Command::Screenshot if self.can_start() || self.rec.phase == Phase::Recording => {
                self.screenshot(ctx, Default::default(), None)
            }
            Command::StartStream
                if !self.streams.active
                    && (self.can_start() || self.rec.phase == Phase::Recording) =>
            {
                self.show_panel(ctx);
                self.streams.open = true;
            }
            Command::StopStream if self.streams.active => self.stop_stream(ctx, None),
            Command::Source(mode) if self.can_start() => {
                self.show_panel(ctx);
                let action = self.rec.choose_mode(mode, 0., &mut self.prefs);
                self.handle_action(ctx, action);
            }
            Command::Project(dir) if self.can_start() => {
                self.show_panel(ctx);
                self.tray.show_with_editor = false;
                self.pending_open.push(dir);
            }
            Command::Folder => {
                let _ = crate::editor::open_url(&self.prefs.recordings_dir.to_string_lossy());
            }
            Command::Consent(value) if self.tray.primary() && (!value || self.can_start()) => {
                self.set_agent_recording_allowed(ctx, value);
            }
            Command::Settings if self.can_start() => {
                self.show_panel(ctx);
                self.show_settings = true;
            }
            Command::Exit if self.can_exit() && self.save_before_quit(ctx) => {
                self.tray.exiting = true;
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            _ => {}
        }
    }

    pub(super) fn update_tray(&mut self, ctx: &egui::Context) {
        // Global shortcuts and the cross-process "show" event must still work
        // without camera or meter callbacks driving repaints.
        ctx.request_repaint_after(Duration::from_millis(if self.tray_hidden() {
            350
        } else {
            650
        }));
        if self.rec.phase == Phase::Idle
            && self.tray.retry_at.is_none()
            && std::mem::take(&mut self.tray.return_to_tray)
        {
            self.hide_panel(ctx);
        }
        if self.tray_hidden() && self.rec.phase == Phase::Idle {
            // Drain late asynchronous device starts even on logic-only frames.
            self.rec.live.sync(
                &self.prefs,
                Phase::Idle,
                true,
                screencraft_capture::camera::CamPreset::Bubble,
            );
        }
        if self.tray.retry_at.is_some_and(|at| Instant::now() < at) {
            return;
        }
        let Some(icon) = &mut self.tray.icon else {
            return;
        };
        let phase = self.rec.phase;
        let warning = self
            .rec
            .error
            .as_ref()
            .is_some_and(|(_, time)| time.elapsed() < Duration::from_secs(9))
            || self.streams.status.error.is_some()
            || self.control_error.is_some();
        let badge = state(phase, self.streams.active, self.streams.only, warning);
        let seconds = (self.rec.elapsed_ms() / 1000.) as u64;
        let status = match (phase, badge) {
            (Phase::Countdown, _) => "Countdown",
            (Phase::Starting, _) => "Starting",
            (Phase::Finishing, _) => "Finishing",
            (_, State::Recording) => "Recording",
            (_, State::Streaming) => "Streaming",
            (_, State::Both) => "Recording + streaming",
            (_, State::Warning) => "Check recorder",
            _ => "Idle",
        };
        let mut tip = format!(
            "ScreenCraft · {status} · {}",
            self.rec.mode.name().replace('_', " ")
        );
        if phase != Phase::Idle {
            tip.push_str(&format!(" · {}:{:02}", seconds / 60, seconds % 60));
        }
        if self.streams.active {
            tip.push_str(&format!(" · Stream {}", self.streams.status.state));
        }
        if self.rec.mcp_indicator() || self.streams.agent {
            tip.push_str(" · MCP");
        }
        let intercept = self.prefs.tray.minimize || self.rec.mcp_indicator() || self.streams.active;
        if let Err(message) = icon.update(badge, &tip, intercept) {
            // Restarting Explorer must not expose an idle panel or wake its
            // camera and mic. A hidden recording, however, needs a Stop button.
            if phase != Phase::Idle && self.tray_hidden() {
                self.tray.set_hidden(false);
                self.tray.return_to_tray = true;
            }
            if self.tray.retry_at.is_none() {
                self.rec.show_error(message);
            }
            self.tray.retry_at = Some(Instant::now() + Duration::from_secs(2));
        } else {
            self.tray.retry_at = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restored_panel_waits_for_a_new_frame_before_creating_dialogs() {
        let ctx = egui::Context::default();
        let mut tray = Desktop::default();
        let mut passes = 0;
        let mut frame = ctx.run_ui(Default::default(), |ui| {
            if passes == 0 {
                assert!(!tray.defer_dialogs(ui.ctx()));
                tray.restored_frame = Some(ui.ctx().cumulative_frame_nr());
                ui.ctx().request_discard("second layout pass");
            }
            assert!(tray.defer_dialogs(ui.ctx()));
            passes += 1;
        });
        frame.textures_delta.clear();
        assert_eq!(passes, 2);
        let mut next = ctx.run_ui(Default::default(), |ui| {
            assert!(!tray.defer_dialogs(ui.ctx()));
        });
        next.textures_delta.clear();
    }
}

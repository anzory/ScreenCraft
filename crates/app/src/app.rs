//! The native recorder owns the event loop. Each project opens in its own editor window.

use crate::editor::EditorState;
use crate::prefs::Prefs;
use crate::recorder::{Action, Evt, Mode, Phase, Recorder};
use crate::recording_sessions::Sessions;
use screencraft_control::{Command, ControlCapabilities, GuidedExportParams, Listener, Reply, Request, Responder, Snapshot};
use eframe::egui::{self, Pos2, ViewportBuilder, ViewportCommand, ViewportId};
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use screencraft_core::project::Rect as PRect;
use screencraft_engine::Package;
use std::time::{Duration, Instant};

#[cfg(windows)]
fn set_transparent_window_background(handle: std::num::NonZeroIsize) {
    use windows_sys::Win32::Graphics::Gdi::{GetStockObject, InvalidateRect, BLACK_BRUSH};
    use windows_sys::Win32::UI::WindowsAndMessaging::GCLP_HBRBACKGROUND;

    // DWM composites the GPU surface over a GDI bitmap. Black leaves the desktop
    // visible through transparent pixels when Windows erases the client area.
    // The recorder and its overlays share this window class and the stock brush
    // is owned by Windows for the lifetime of the class.
    unsafe {
        let hwnd = handle.get() as _;
        let brush = GetStockObject(BLACK_BRUSH);
        #[cfg(target_pointer_width = "64")]
        windows_sys::Win32::UI::WindowsAndMessaging::SetClassLongPtrW(hwnd, GCLP_HBRBACKGROUND, brush as isize);
        #[cfg(target_pointer_width = "32")]
        windows_sys::Win32::UI::WindowsAndMessaging::SetClassLongW(hwnd, GCLP_HBRBACKGROUND, brush as i32);
        InvalidateRect(hwnd, std::ptr::null(), 1);
    }
}

#[cfg(windows)]
mod private_desktop;
mod recorder_window;
#[cfg(windows)]
pub(crate) mod settings_window;
#[cfg(windows)]
pub(crate) mod tray;
mod window_picker;
pub use recorder_window::recorder_viewport;
mod screenshots;
mod streams;

struct EditorWin {
    id: ViewportId,
    ed: Box<EditorState>,
    title: String,
}

pub struct App {
    prefs: Prefs,
    streams: streams::Streams,
    #[cfg(windows)]
    private: private_desktop::Panel,
    rec: Recorder,
    control: Option<Listener>,
    sessions: Sessions,
    guided_export: Option<std::thread::JoinHandle<()>>,
    stop_on_start: bool,
    preview_job: Option<std::thread::JoinHandle<()>>,
    preview_consent: std::sync::Arc<()>,
    show_settings: bool,
    #[cfg(windows)]
    settings_window: settings_window::SettingsWindow,
    control_error: Option<String>,
    last_consent_check: Instant,
    editors: Vec<EditorWin>,
    next_editor: u64,
    render_state: eframe::egui_wgpu::RenderState,
    _hotkeys: Option<GlobalHotKeyManager>,
    hotkey_id: Option<u32>,
    shot_key: Option<u32>,
    shot_job: Option<std::thread::JoinHandle<Result<(), String>>>,
    /// Developer hooks: open a package, seek and save a screenshot, then quit.
    shot: Option<Shot>,
    /// `SCREENCRAFT_AUTORECORD=<seconds>`: record the main display, stop, report, quit.
    autorecord: Option<f64>,
    autorecord_started: bool,
    /// Without a window (screenshots and tests): the editor draws inline.
    headless: bool,
    recorder_window: recorder_window::RecorderWindow,
    #[cfg(windows)]
    tray: tray::Desktop,
    window_picker: Option<window_picker::Picker>,
    pending_windows: Vec<Command>,
    area_picker: Option<crate::area::Picker>,
    show_permissions: bool,
    /// Highlight outline on the screen while hovering a window in the menu.
    hover_window: Option<screencraft_capture::WindowInfo>,
    compressor: Option<crate::compressor::Compressor>,
    pending_open: Vec<std::path::PathBuf>,
    /// Recordings just finished: their zooms are generated the first time they open.
    fresh: Vec<std::path::PathBuf>,
    discard_after_stop: bool,
    /// Native window handle (Windows), to keep the recording bar out of the capture.
    native_window: Option<isize>,
}

struct Shot {
    path: std::path::PathBuf,
    after_frames: u32,
    frame: u32,
    requested: bool,
}

#[cfg(not(windows))]
impl App {
    fn tray_hidden(&self) -> bool { false }
    fn background_capture(&self) -> bool { false }
    fn close_to_tray(&mut self, _: &egui::Context) -> bool { false }
    fn indicator_visible(&self,ctx:&egui::Context) -> bool {
        ctx.input(|i| i.viewport().visible() != Some(false))
    }
}

impl App {
    #[cfg(not(windows))]
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        Self::new_native(cc, true, true)
    }

    fn new_native(cc: &eframe::CreationContext<'_>, primary: bool, interactive: bool) -> Self {
        crate::theme::install(&cc.egui_ctx);
        let render_state = cc.wgpu_render_state.clone().expect("the wgpu renderer is required");
        let mut app = Self::build(&cc.egui_ctx, render_state, primary, interactive);
        if primary && app.rec.agent_recording_allowed {
            app.open_control(&cc.egui_ctx);
        }
        if primary && interactive {
            crate::updates::startup_check(cc.egui_ctx.clone());
        }
        app.show_permissions = cfg!(target_os = "macos") && !app.rec.permissions.screen;
        app
    }

    /// Without a window or global shortcuts: for the screenshot tool and tests.
    pub fn new_headless(ctx: &egui::Context, render_state: eframe::egui_wgpu::RenderState) -> Self {
        let mut a = Self::build(ctx, render_state, false, true);
        a.headless = true;
        a
    }

    pub fn open_package(&mut self, ctx: &egui::Context, dir: std::path::PathBuf) {
        // already open: nothing to do
        if self.editors.iter().any(|e| e.ed.package.dir == dir) {
            return;
        }
        match self.prepare_editor(ctx, dir) {
            Ok(editor) => self.editors.push(editor),
            Err(error) => self.rec.show_error(error),
        }
    }

    fn prepare_editor(&mut self, ctx: &egui::Context, dir: std::path::PathBuf) -> Result<EditorWin, String> {
        let mut ed = EditorState::open(Package::open(dir), ctx, self.render_state.clone())?;
        if let Some(i) = self.fresh.iter().position(|d| *d == ed.package.dir) {
            self.fresh.remove(i);
            if ed.project.media.camera_only {
                // a talking-head video opens with its pauses already switched off (they
                // stay on the timeline, greyed out, to adjust or turn back on)
                if ed.project.scene.slices.iter().all(|s| !s.disabled) {
                    let _ = ed.auto_jump_cuts(Default::default());
                }
            } else if ed.project.scene.zooms.is_empty() {
                ed.auto_zoom();
            }
            if ed.dirty {
                ed.save_now();
            }
        }
        self.next_editor += 1;
        let title = ed.project.name.clone();
        Ok(EditorWin { id: ViewportId::from_hash_of(("editor", self.next_editor)), ed: Box::new(ed), title })
    }

    fn export_busy(&self) -> bool {
        self.editors.iter().any(|w| w.ed.export.busy())
            || self.guided_export.as_ref().is_some_and(|job| !job.is_finished())
    }

    fn save_before_quit(&mut self, ctx: &egui::Context) -> bool {
        if self.export_busy() {
            self.rec.show_error("Wait for the export to finish before quitting.");
            return false;
        }
        for window in &mut self.editors {
            if window.ed.dirty && !window.ed.save_now() {
                ctx.request_repaint_of(window.id);
                return false;
            }
        }
        true
    }

    /// Show the compact recording bar as if a recording were running (screenshots only).
    pub fn dev_bar(&mut self) {
        self.rec.phase = Phase::Idle;
    }

    pub fn dev_hud(&mut self) {
        self.rec.phase = Phase::Recording;
        self.rec.started_at = Some(Instant::now() - Duration::from_secs(83));
    }

    pub fn dev_menu(&mut self, which: &str) {
        let items = match which {
            "quality" => self.rec.menu_for_dev(crate::recorder::MenuKind::Quality, &self.prefs),
            "sys" => self.rec.menu_for_dev(crate::recorder::MenuKind::Sys, &self.prefs),
            "folder" => self.rec.menu_for_dev(crate::recorder::MenuKind::Folder, &self.prefs),
            "camera" => self.rec.menu_for_dev(crate::recorder::MenuKind::Camera, &self.prefs),
            #[cfg(windows)]
            "private-desktop" => {
                self.rec.mode = Mode::PrivateDesktop;
                return;
            }
            "mode-camera" => {
                self.rec.mode = Mode::Camera;
                self.prefs.vertical = true;
                return;
            }
            _ => return,
        };
        self.rec.menu = Some(items);
    }

    pub fn dev_seek(&mut self, ms: f64) {
        if let Some(e) = self.editors.first_mut() {
            e.ed.seek(ms);
        }
    }

    pub fn dev_select(&mut self, what: Option<&str>) {
        if let Some(e) = self.editors.first_mut() {
            e.ed.apply_dev_selection(what);
        }
    }

    fn build(ctx: &egui::Context, render_state: eframe::egui_wgpu::RenderState, hotkeys: bool, developer_hooks: bool) -> Self {
        let mut prefs = Prefs::load();
        if prefs.stream_profiles.is_empty() { prefs.stream_profiles.push(Default::default()); }
        let (mgr, id) = match if hotkeys { GlobalHotKeyManager::new() } else { Err(global_hotkey::Error::AlreadyRegistered(HotKey::new(None, Code::KeyA))) } {
            Ok(m) => {
                let mods = if cfg!(target_os = "macos") { Modifiers::SUPER | Modifiers::SHIFT } else { Modifiers::CONTROL | Modifiers::SHIFT };
                let hk = HotKey::new(Some(mods), Code::KeyR);
                let id = hk.id();
                let ok = m.register(hk).is_ok();
                (Some(m), ok.then_some(id))
            }
            Err(_) => (None, None),
        };
        let shot_key = mgr.as_ref().and_then(|m| {
            let key = prefs.screenshot_hotkey.parse::<HotKey>().ok()?;
            m.register(key).ok().map(|_| key.id())
        });
        let mut rec = Recorder::new(ctx, &prefs);
        rec.agent_recording_allowed = Prefs::mcp_allowed();
        rec.permissions = screencraft_capture::permissions();
        let mut app = Self {
            rec,
            streams: Default::default(),
            #[cfg(windows)]
            private: Default::default(),
            control: None,
            sessions: Sessions::default(),
            guided_export: None,
            stop_on_start: false,
            preview_job: None,
            preview_consent: Default::default(),
            show_settings: false,
            #[cfg(windows)]
            settings_window: Default::default(),
            control_error: None,
            last_consent_check: Instant::now(),
            prefs,
            editors: Vec::new(),
            next_editor: 0,
            render_state,
            _hotkeys: mgr,
            hotkey_id: id,
            shot_key,
            shot_job: None,
            autorecord: developer_hooks.then(|| std::env::var("SCREENCRAFT_AUTORECORD").ok()).flatten().and_then(|v| v.parse().ok()),
            autorecord_started: false,
            headless: false,
            recorder_window: Default::default(),
            #[cfg(windows)]
            tray: Default::default(),
            window_picker: None,
            pending_windows: Vec::new(),
            area_picker: None,
            show_permissions: false,
            hover_window: None,
            compressor: None,
            pending_open: Vec::new(),
            fresh: Vec::new(),
            discard_after_stop: false,
            native_window: None,
            shot: developer_hooks.then(|| std::env::var_os("SCREENCRAFT_SHOT")).flatten().map(|p| Shot {
                path: p.into(),
                after_frames: std::env::var("SCREENCRAFT_SHOT_FRAMES").ok().and_then(|v| v.parse().ok()).unwrap_or(40),
                frame: 0,
                requested: false,
            }),
        };
        if !developer_hooks { return app; }
        if let Some(dir) = std::env::var_os("SCREENCRAFT_OPEN") {
            app.open_package(ctx, dir.into());
            if let Ok(ms) = std::env::var("SCREENCRAFT_SEEK").unwrap_or_default().parse::<f64>() {
                app.dev_seek(ms);
            }
            app.dev_select(std::env::var("SCREENCRAFT_SELECT").ok().as_deref());
        }
        app
    }

    /// Save a screenshot of the window to a PNG once things have settled (developer hook).
    fn dev_screenshot(&mut self, ctx: &egui::Context) {
        let Some(shot) = self.shot.as_mut() else { return };
        shot.frame += 1;
        ctx.request_repaint();
        if !shot.requested && shot.frame >= shot.after_frames {
            shot.requested = true;
            ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::UserData::default()));
        }
        let image = ctx.input(|i| {
            i.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(img) = image {
            let (w, h) = (img.width() as u32, img.height() as u32);
            let mut raw = Vec::with_capacity((w * h * 4) as usize);
            for c in &img.pixels {
                raw.extend_from_slice(&c.to_array());
            }
            if let Ok(f) = std::fs::File::create(&shot.path) {
                let mut enc = png::Encoder::new(std::io::BufWriter::new(f), w, h);
                enc.set_color(png::ColorType::Rgba);
                enc.set_depth(png::BitDepth::Eight);
                if let Ok(mut wr) = enc.write_header() {
                    let _ = wr.write_image_data(&raw);
                }
            }
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
    }

    // ---- recording flow ---------------------------------------------------------------------

    /// Press Record: checks, then the 3-2-1 countdown, then capture starts.
    fn begin_recording(&mut self, ctx: &egui::Context, from_mcp: bool) -> Result<(), &'static str> {
        if self.rec.phase != Phase::Idle {
            return Err("The recorder is busy");
        }
        if self.window_picker.is_some() { return Err("Finish choosing a window first"); }
        if self.shot_busy() { return Err("Wait for the screenshot to finish"); }
        if self.preview_job.as_ref().is_some_and(|job| !job.is_finished()) {
            return Err("Wait for the capture preview to finish");
        }
        // a talking-head video never looks at the screen
        if self.rec.mode != Mode::Camera && !self.rec.permissions.screen {
            self.show_permissions = true;
            return Err("Grant screen recording permission in ScreenCraft");
        }
        if from_mcp && !self.tray_hidden() && ctx.input(|i| i.viewport().minimized == Some(true)) {
            return Err("Restore the ScreenCraft recorder so its MCP recording indicator is visible");
        }
        #[cfg(windows)]
        if self.rec.mode.is_private() {
            if self.rec.private_source.is_none() {
                if !from_mcp { self.private.open = true; }
                return Err("Connect a private desktop publisher in Window first");
            }
            if self.rec.preview_request(&self.prefs)
                .and_then(|req| screencraft_capture::screen_geometry(&req)).is_err() {
                self.rec.show_error("Private desktop disconnected. Reconnect in Window.");
                return Err("Private desktop disconnected");
            }
        }
        if self.rec.mode == Mode::Camera && !self.prefs.camera {
            self.rec.show_error("Turn the camera on to record a talking-head video.");
            return Err("Turn the camera on in ScreenCraft to record a talking-head video");
        }
        if self.rec.mode == Mode::Window && self.rec.window.is_none() {
            self.rec.show_error("Choose a window to record (click Window).");
            return Err("Choose a window to record in ScreenCraft");
        }
        if self.rec.mode == Mode::Window {
            if let Err(message) = self.rec.capture_target(&self.prefs) {
                self.rec.show_error(message);
                return Err("Restore the selected window or choose another window before recording");
            }
            #[cfg(windows)]
            if let Err(message) = self.rec.device_audio(&self.prefs).and_then(|_| self.rec.preview_request(&self.prefs)).and_then(|req| screencraft_capture::screen_geometry(&req)) {
                self.rec.show_error(message);
                return Err("Window capture is unavailable. Check get_capture_setup for details.");
            }
        }
        if self.rec.mode == Mode::Area && (self.rec.area.is_none() || self.area_picker.is_some()) {
            if !from_mcp && self.area_picker.is_none() {
                self.pick_area(ctx);
            }
            return Err("Choose an area to record in ScreenCraft");
        }
        self.rec.close_menu();
        if self.rec.started_by_mcp && !from_mcp {
            ctx.send_viewport_cmd(ViewportCommand::Title("ScreenCraft".into()));
        }
        #[cfg(windows)]
        self.show_countdown_from_tray(ctx);
        self.rec.started_by_mcp = from_mcp;
        self.rec.mcp_banner_drawn = false;
        self.stop_on_start = false;
        self.discard_after_stop = false;
        if from_mcp {
            ctx.send_viewport_cmd(ViewportCommand::Title("ScreenCraft — MCP recording".into()));
        }
        #[cfg(windows)]
        self.rec.close_source_preview();
        self.rec.phase = Phase::Countdown;
        self.rec.countdown_at = Some(Instant::now());
        ctx.request_repaint();
        Ok(())
    }

    fn start_capture(&mut self, ctx: &egui::Context) {
        #[cfg(windows)]
        self.rec.close_source_preview();
        if (self.rec.mcp_indicator() && !self.rec.mcp_banner_drawn)
            || ((self.rec.mcp_indicator() || self.streams.active) && !self.indicator_visible(ctx)) {
            self.rec.phase = Phase::Idle;
            self.sessions.start_failed("ScreenCraft could not show the recording or streaming indicator");
            return;
        }
        match self.rec.build_options(&self.prefs, self.streams.only) {
            Ok(opts) => {
                self.prefs.save();
                self.rec.phase = Phase::Starting;
                self.rec.controller.start(opts, self.streams.only, self.rec.selected_window_title());
            }
            Err(e) => {
                self.rec.phase = Phase::Idle;
                self.sessions.start_failed(&e);
                self.rec.show_error(e);
            }
        }
        ctx.request_repaint();
    }

    fn finish_recording(&mut self, ctx: &egui::Context, discard: bool) {
        if self.streams.active { self.streams.end(None); }
        if self.rec.phase == Phase::Countdown { self.streams.only = false; }
        match self.rec.phase {
            Phase::Countdown => {
                self.rec.phase = Phase::Idle;
                self.sessions.start_failed("Recording countdown cancelled in ScreenCraft");
            }
            Phase::Starting => {
                let message = if discard {
                    "Recording cancelled in ScreenCraft during startup"
                } else {
                    "Recording stopped in ScreenCraft during startup"
                };
                self.sessions.start_failed(message);
                self.stop_on_start = true;
                self.discard_after_stop |= discard;
            }
            Phase::Recording | Phase::Confirm => {
                self.discard_after_stop = discard;
                self.sessions.finishing(self.rec.elapsed_ms());
                self.rec.phase = Phase::Finishing;
                self.rec.controller.stop();
            }
            _ => {}
        }
        ctx.request_repaint();
    }

    fn pick_area(&mut self, ctx: &egui::Context) {
        let displays = self.rec.displays().to_vec();
        let d = displays.iter().find(|d| Some(d.id) == self.rec.display).or(displays.first()).cloned();
        self.area_picker = Some(crate::area::Picker::new(d, self.prefs.vertical.then_some(9.0 / 16.0)));
        ctx.request_repaint();
    }

    fn cancel_area(&mut self, ctx: &egui::Context) {
        self.area_picker = None;
        // Never silently broaden a cancelled selection to the entire display.
        self.rec.area = None;
        // A child rendered this frame is removed on the next root pass.
        ctx.request_repaint_of(ViewportId::ROOT);
    }

    fn pump_events(&mut self, ctx: &egui::Context) {
        loop {
            let evt = match self.rec.controller.rx.try_recv() {
                Ok(evt) => evt,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => match self.rec.phase {
                    Phase::Starting => Evt::StartFailed("Recording controller closed during startup".into()),
                    Phase::Recording | Phase::Confirm | Phase::Finishing => Evt::Stopped(Err("Recording controller closed before saving".into())),
                    _ => break,
                },
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
            };
            match evt {
                Evt::Started { stats, capture, encoder, started_at } => {
                    self.rec.stats = Some(stats);
                    self.rec.started_at = Some(started_at);
                    self.rec.size = (capture.output.width, capture.output.height);
                    self.rec.encoder = encoder;
                    self.rec.phase = Phase::Recording;
                    if !self.streams.only { self.sessions.started(self.rec.elapsed_ms(), capture); }
                    self.attach_stream();
                    if std::mem::take(&mut self.stop_on_start) {
                        self.finish_recording(ctx, self.discard_after_stop);
                    }
                }
                Evt::StreamEnded => {
                    self.streams.only = false;
                    self.rec.phase = Phase::Idle;
                    self.rec.stats = None;
                    self.rec.started_at = None;
                }
                Evt::StartFailed(e) => {
                    self.streams.only = false;
                    if self.streams.active { self.streams.end(Some(e.clone())); }
                    self.rec.phase = Phase::Idle;
                    self.sessions.start_failed(&e);
                    self.rec.show_error(e);
                }
                Evt::Stopped(r) => {
                    self.streams.only = false;
                    self.rec.phase = Phase::Idle;
                    self.rec.stats = None;
                    self.rec.started_at = None;
                    let discard = std::mem::take(&mut self.discard_after_stop);
                    self.sessions.stopped(&r, discard);
                    if self.autorecord.is_some() {
                        match &r {
                            Ok(f) => {
                                log::info!(target: "screencraft", "autorecord finished, {} frames, {:.2}s", f.frames, f.duration_ms / 1000.0);
                                eprintln!("[autorecord] finished: {} frames, {:.2}s, encoder {}, package {}", f.frames, f.duration_ms / 1000.0, f.encoder, f.package.dir.display());
                            }
                            Err(e) => {
                                log::error!(target: "screencraft", "autorecord finalization failed");
                                eprintln!("[autorecord] failed: {e}");
                            }
                        }
                        ctx.send_viewport_cmd(ViewportCommand::Close);
                    }
                    match r {
                        Ok(f) if discard => {
                            let _ = std::fs::remove_dir_all(&f.package.dir);
                        }
                        Ok(f) => {
                            self.fresh.push(f.package.dir.clone());
                            // A background stop must not pop an editor over another application.
                            if !self.background_capture() {
                                self.pending_open.push(f.package.dir.clone());
                            }
                        }
                        Err(e) => self.rec.show_error(e),
                    }
                }
            }
        }
        if self.shot_job.as_ref().is_some_and(|job| job.is_finished()) {
            if let Err(e) = self.shot_job.take().unwrap().join().unwrap_or_else(|_| Err("Screenshot worker failed".into())) {
                self.rec.show_error(e);
            }
        }
        #[cfg(windows)]
        if matches!(self.rec.phase, Phase::Recording | Phase::Confirm)
            && self.rec.stats.as_ref().is_some_and(|s| s.source_finished.load(std::sync::atomic::Ordering::Acquire)
                || s.application_audio_failed.load(std::sync::atomic::Ordering::Acquire)) {
            if self.rec.mode == Mode::Window {
                // A minimized WGC source stays connected. Only a terminal event should
                // end the stream and finalize any local recording.
                let lost_audio = self.rec.stats.as_ref().is_some_and(|s| s.application_audio_failed.load(std::sync::atomic::Ordering::Acquire));
                self.finish_recording(ctx, false);
                self.rec.show_error(if lost_audio {
                    "Application audio ended. Capture stopped without switching to system audio."
                } else {
                    "Window capture ended. The window closed or became unavailable."
                });
            } else if self.rec.mode.is_private() {
                self.finish_recording(ctx, false);
                self.rec.show_error("Private desktop disconnected. Capture stopped.");
                self.rec.private_source = None;
                self.private = Default::default();
                self.streams.revoke();
            }
        }
        // Global shortcuts.
        if self._hotkeys.is_some() {
            while let Ok(ev) = GlobalHotKeyEvent::receiver().try_recv() {
                if ev.state != HotKeyState::Pressed || self.window_picker.is_some() { continue; }
                if Some(ev.id) == self.shot_key {
                    self.screenshot(ctx, Default::default(), None);
                } else if Some(ev.id) == self.hotkey_id {
                    match self.rec.phase {
                        Phase::Idle => {
                            if self.begin_recording(ctx, false).is_err() && self.tray_hidden() {
                                #[cfg(windows)]
                                self.show_panel(ctx);
                            }
                        }
                        Phase::Recording => self.finish_recording(ctx, false),
                        Phase::Countdown => self.finish_recording(ctx, false),
                        _ => {}
                    }
                }
            }
        }
        while let Some(cmd) = self.control.as_ref().and_then(|c| c.commands.try_recv().ok()) {
            self.handle_control(ctx, cmd);
        }
        // countdown done
        if self.rec.phase == Phase::Countdown {
            if self.rec.countdown_at.map(|t| t.elapsed() >= Duration::from_secs(3)).unwrap_or(false) {
                self.start_capture(ctx);
            }
        }
        if self.rec.phase == Phase::Idle && self.rec.started_by_mcp {
            self.rec.started_by_mcp = false;
            self.stop_on_start = false;
            ctx.send_viewport_cmd(ViewportCommand::Title("ScreenCraft".into()));
        }
    }

    fn open_control(&mut self, ctx: &egui::Context) {
        let ctx = ctx.clone();
        match Listener::spawn(move || ctx.request_repaint_of(ViewportId::ROOT)) {
            Ok(listener) => {
                self.control = Some(listener);
                self.control_error = None;
            }
            Err(e) => self.report_control_error(format!("Cannot start MCP recording control: {e}")),
        }
    }

    fn report_control_error(&mut self, message: String) {
        self.rec.show_error(message.clone());
        self.control_error = Some(message);
    }

    fn set_agent_recording_allowed(&mut self, ctx: &egui::Context, allowed: bool) {
        #[cfg(windows)]
        if !self.tray.primary() {
            self.rec.show_error("Change agent access in the first ScreenCraft instance.");
            return;
        }
        if !allowed {
            self.revoke_control(ctx);
        }
        match Prefs::set_mcp_allowed(allowed) {
            Ok(()) => {
                self.rec.agent_recording_allowed = allowed;
                self.control_error = None;
                if allowed && self.control.is_none() {
                    self.open_control(ctx);
                }
            }
            Err(e) => {
                self.rec.agent_recording_allowed = Prefs::mcp_allowed();
                self.report_control_error(format!("Cannot save MCP permission: {e}"));
            }
        }
    }

    fn revoke_control(&mut self, ctx: &egui::Context) {
        self.pending_windows.clear();
        self.streams.revoke();
        #[cfg(windows)]
        { self.private.allowed = false; }
        if self.streams.agent { self.stop_stream(ctx, None); }
        self.preview_consent = Default::default();
        self.control = None;
        if self.rec.mcp_indicator() {
            self.finish_recording(ctx, false);
        }
    }

    fn start_guided_export(&mut self, params: GuidedExportParams, send: Responder) {
        if !cfg!(any(windows, target_os = "macos")) {
            let _ = send.send(Reply::Error("Guided export needs a platform H.264 decoder.".into()));
            return;
        }
        let source = if let Some(path) = params.source_project.as_deref() {
            let requested = std::path::Path::new(path);
            self.editors.iter().find_map(|editor| {
                let absolute = std::path::absolute(&editor.ed.package.dir).ok()?;
                (absolute == requested).then_some(absolute)
            })
        } else if let [editor] = self.editors.as_slice() {
            std::path::absolute(&editor.ed.package.dir).ok()
        } else {
            None
        };
        let Some(source) = source else {
            let _ = send.send(Reply::Error("Open the saved ScreenCraft project in the desktop app. If multiple projects are open, supply the absolute path of the intended package.".into()));
            return;
        };
        if self.rec.phase != Phase::Idle || self.guided_export.as_ref().is_some_and(|job| !job.is_finished()) {
            let _ = send.send(Reply::Error("Wait for the current ScreenCraft recording or guided export to finish.".into()));
            return;
        }
        self.guided_export = Some(std::thread::spawn(move || {
            let running = || !send.is_closed() && Prefs::mcp_allowed();
            let result = crate::guided_export::export(&source, params, running);
            let _ = send.send(result.map_or_else(Reply::Error, Reply::GuidedExport));
        }));
    }

    fn camera_suspended(&self) -> bool {
        cfg!(windows) && self.rec.phase == Phase::Idle && self.rec.mode == Mode::Camera
            && (self.tray_hidden() || self.rec.parked)
    }

    fn handle_control(&mut self, ctx: &egui::Context, (request, send): Command) {
        if send.is_closed() {
            return;
        }
        if !Prefs::mcp_allowed() {
            let _ = send.send(Reply::Error("Allow agent recording is turned off in ScreenCraft".into()));
            self.rec.agent_recording_allowed = false;
            self.revoke_control(ctx);
            return;
        }
        #[cfg(windows)]
        if self.rec.mode.is_private() {
            if let Err(message) = self.private.check(&request) {
                let _ = send.send(Reply::Error(message.into()));
                return;
            }
        }
        let reply = match request {
            Request::SetCaptureArea(_) | Request::StartStream(_) | Request::TakeScreenshot(_)
            | Request::PreviewCapture | Request::GetStreamPreview(_) if self.window_picker.is_some() =>
                Reply::Error("Finish choosing a window first".into()),
            Request::GetStreamSetup | Request::ListStreamProfiles | Request::GetStreamStatus |
            Request::StartStream(_) | Request::StopStream(_) | Request::SetStreamAudio(_) |
            Request::GetStreamPreview(_) => return self.stream_control(ctx, request, send),
            Request::Start if self.streams.only => Reply::Error("Stop the stream-only session first".into()),
            Request::Status if self.streams.only => Reply::Ok(Snapshot {
                control: Some(ControlCapabilities::for_desktop()),
                ..self.sessions.status(Phase::Idle, 0.0)
            }),
            Request::GetCaptureSetup => Reply::Setup(self.rec.capture_setup(&self.prefs)),
            Request::ExportMarkerScreenshots(params) => return self.export_markers(params, send),
            Request::TakeScreenshot(params) => return self.screenshot(ctx, params, Some(send)),
            Request::PreviewCapture if self.camera_suspended() =>
                Reply::Error("Show the recorder before requesting a camera preview".into()),
            Request::PreviewCapture => {
                if !cfg!(any(windows, target_os = "macos")) {
                    Reply::Error("The desktop portal selects the source at recording time".into())
                } else if self.rec.phase != Phase::Idle || self.shot_busy() || self.preview_job.as_ref().is_some_and(|job| !job.is_finished()) {
                    Reply::Error("Preview requires an idle recorder".into())
                } else {
                    match self.rec.preview_request(&self.prefs) {
                        Err(e) => Reply::Error(e),
                        Ok(req) => {
                            let consent = std::sync::Arc::downgrade(&self.preview_consent);
                            let hub = self.rec.live.camera_source();
                            self.preview_job = Some(std::thread::spawn(move || {
                                if send.is_closed() || consent.upgrade().is_none() { return; }
                                let result = crate::control_preview::capture(req, hub);
                                if consent.upgrade().is_some() && Prefs::mcp_allowed() {
                                    let _ = send.send(result.map_or_else(Reply::Error, Reply::Preview));
                                }
                            }));
                            return;
                        }
                    }
                }
            }
            Request::ExportGuidedVariants(params) => return self.start_guided_export(params, send),
            Request::ListWindows(_) | Request::SetCaptureWindow(_) => {
                return self.queue_window_request(request, send);
            }
            Request::ListDisplays(_) => self.rec.control_displays().map_or_else(Reply::Error, Reply::Displays),
            Request::SetCaptureArea(area) => match self.rec.set_control_area(&area) {
                Ok(()) => {
                    self.area_picker = None;
                    self.hover_window = None;
                    ctx.request_repaint();
                    Reply::CaptureArea(area)
                }
                Err(error) => Reply::Error(error),
            },
            Request::Status => Reply::Ok(Snapshot {
                control: Some(ControlCapabilities::for_desktop()),
                ..self.sessions.control_status(&self.rec)
            }),
            Request::Start => match self.rec.phase {
                Phase::Idle => match self.begin_recording(ctx, true) {
                    Ok(()) => return self.sessions.wait_for_start(send),
                    Err(e) => Reply::Error(e.into()),
                },
                Phase::Starting if self.stop_on_start => Reply::Error("ScreenCraft is stopping the pending recording".into()),
                Phase::Countdown | Phase::Starting => return self.sessions.wait_for_start(send),
                Phase::Recording | Phase::Confirm => Reply::Ok(self.sessions.control_status(&self.rec)),
                Phase::Finishing => Reply::Error("ScreenCraft is finishing the current recording".into()),
            },
            Request::AddMarker(params) => match self.sessions.validate_marker(self.rec.phase, &params.recording_id, &params.label) {
                Ok(()) if params.screenshot => return self.mark_and_save(ctx, params, send),
                Ok(()) => return self.rec.controller.mark(params, send),
                Err(e) => Reply::Error(e),
            },
            Request::Stop { recording_id } => {
                if self.sessions.request_stop(&recording_id, send) {
                    self.finish_recording(ctx, false);
                }
                return;
            }
        };
        let _ = send.send(reply);
    }

    fn handle_action(&mut self, ctx: &egui::Context, a: Action) {
        match a {
            Action::None => {}
            #[cfg(windows)]
            Action::PrivateDesktop => {
                if self.rec.phase == Phase::Idle { self.private.open = true; }
            }
            Action::Live => self.streams.open = true,
            Action::Screenshot => self.screenshot(ctx, Default::default(), None),
            Action::Record => { let _ = self.begin_recording(ctx, false); }
            Action::Stop => self.finish_recording(ctx, false),
            Action::Cancel => self.finish_recording(ctx, true),
            Action::AskDiscard if self.streams.only => self.stop_stream(ctx, None),
            Action::AskDiscard => self.rec.phase = Phase::Confirm,
            Action::KeepRecording => self.rec.phase = Phase::Recording,
            Action::Discard => self.finish_recording(ctx, true),
            Action::OpenProject(dir) => self.pending_open.push(dir),
            Action::PickArea => self.pick_area(ctx),
            Action::ChooseWindow => self.open_window_picker(),
            Action::ShowPermissions => self.show_permissions = true,
            Action::SetAgentRecordingAllowed(allowed) => self.set_agent_recording_allowed(ctx, allowed),
        }
    }

}

impl eframe::App for App {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        #[cfg(windows)]
        if self.native_window.is_none() {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(h) = frame.window_handle() {
                if let RawWindowHandle::Win32(w) = h.as_raw() {
                    self.native_window = Some(w.hwnd.get());
                    set_transparent_window_background(w.hwnd);
                    screencraft_capture::set_excluded_from_capture(w.hwnd.get(), true);
                }
            }
        }
        #[cfg(not(windows))]
        let _ = frame;
        if self.last_consent_check.elapsed() >= Duration::from_secs(1) {
            self.last_consent_check = Instant::now();
            self.rec.agent_recording_allowed = Prefs::mcp_allowed();
            if self.control.is_some() && !self.rec.agent_recording_allowed {
                self.revoke_control(ctx);
            }
        }
        #[cfg(windows)]
        self.pump_tray(ctx);
        let close = ctx.input(|i| i.viewport().close_requested());
        #[cfg(windows)]
        if close || self.tray_hidden() || ctx.input(|i| i.viewport().minimized == Some(true)) {
            self.rec.close_source_preview();
        }
        if close && self.rec.phase == Phase::Idle && self.area_picker.is_some() {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.cancel_area(ctx);
        } else if close && self.rec.phase != Phase::Idle {
            // Never drop an in-flight capture or abandon the encoder on Alt+F4.
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.finish_recording(ctx, false);
        } else if close && (self.close_to_tray(ctx) || !self.save_before_quit(ctx)) {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
        }
        if self.rec.mcp_indicator() {
            let minimized = ctx.input(|i| i.viewport().minimized == Some(true));
            // Give the first countdown frame time to restore a parked indicator.
            let announced = self.rec.phase != Phase::Countdown || self.rec.mcp_banner_drawn;
            if minimized || (announced && !self.indicator_visible(ctx)) {
                if minimized { ctx.send_viewport_cmd(ViewportCommand::Minimized(false)); }
                self.finish_recording(ctx, false);
            }
        }
        // A stream attached to a manual session must retain a visible live
        // indicator too. End only the stream when the local recording is manual.
        if self.streams.active && !self.rec.mcp_indicator()
            && matches!(self.rec.phase, Phase::Starting | Phase::Recording | Phase::Confirm)
            && !self.indicator_visible(ctx) {
            self.stop_stream(ctx, Some("Live indicator was hidden".into()));
        }
        // Minimized recorders still run logic but may not draw any frames.
        self.rec.drain_probes(&self.prefs);
        self.finish_window_requests();
        self.pump_events(ctx);
        self.pump_stream(ctx);
        self.rec.streaming = self.streams.status.state == "live";
        self.rec.agent_stream = self.streams.agent;
        self.rec.stream_only = self.streams.only;
        #[cfg(windows)]
        self.update_tray(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.draw(ui);
    }

    fn on_exit(&mut self) {
        for e in &mut self.editors {
            e.ed.pause();
            if e.ed.dirty && !e.ed.save_now() {
                log::error!(target: "screencraft", "could not save project on exit");
                eprintln!("{}", e.ed.error.as_deref().unwrap_or("Could not save project."));
            }
        }
        self.prefs.save();
    }
}

impl App {
    /// One frame of the whole application UI.
    pub fn draw(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.dev_screenshot(&ctx);
        let had_editors = !self.editors.is_empty();
        self.rec.parked = had_editors;
        #[cfg(windows)]
        if self.tray.show_with_editor { self.rec.parked = false; }
        #[cfg(windows)]
        if self.rec.parked || self.area_picker.is_some() || self.window_picker.is_some() || self.private.open {
            self.rec.close_source_preview();
        }
        if self.headless { self.rec.drain_probes(&self.prefs); }
        if !self.tray_hidden() {
            self.rec.refresh(&self.prefs);
        } else if !had_editors && self.compressor.is_none() {
            // Hidden windows still get UI passes on some winit backends. Do not start
            // meters/camera, open viewports or poll sources while sitting in the tray.
            return;
        }
        if let Some(secs) = self.autorecord {
            match self.rec.phase {
                Phase::Idle if !self.autorecord_started => {
                    self.autorecord_started = true;
                    self.start_capture(&ctx);
                }
                Phase::Recording if self.rec.elapsed_ms() >= secs * 1000.0 => self.finish_recording(&ctx, false),
                _ => {}
            }
            if self.rec.error.is_some() && self.rec.phase == Phase::Idle && self.autorecord_started {
                log::error!(target: "screencraft", "autorecord stopped with an error");
                eprintln!("[autorecord] error: {}", self.rec.error.as_ref().map(|e| e.0.clone()).unwrap_or_default());
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if self.rec.phase == Phase::Idle && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            if self.window_picker.is_some() {
                self.window_picker = None;
            } else if self.rec.menu.is_some() {
                self.rec.close_menu();
            } else if self.rec.mode == Mode::Area && !self.rec.preview_open() {
                // The recorder can retain focus while the picker opens. The
                // click-through outline after a drag never owns keyboard focus.
                self.cancel_area(&ctx);
            }
        }
        let can_cancel = self.rec.phase == Phase::Countdown || (self.rec.phase == Phase::Starting && self.rec.started_by_mcp);
        if can_cancel && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.handle_action(&ctx, Action::Cancel);
        }

        if self.headless {
            // screenshots and tests: the first editor fills the window, else the bar is drawn on a backdrop
            if let Some(e) = self.editors.first_mut() {
                let _ = e.ed.ui(ui);
                return;
            }
            let rect = ui.max_rect();
            ui.painter().rect_filled(rect, 0.0, crate::theme::BG);
            let size = self.rec.window_size(rect.width(), self.prefs.camera);
            let bar_area = egui::Rect::from_min_size(Pos2::new(rect.center().x - size.x / 2.0, rect.max.y - 90.0 - size.y), size);
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(bar_area));
            let a = self.rec.show(&mut child, &mut self.prefs);
            self.handle_action(&ctx, a);
            return;
        }

        self.hover_window = None;
        if !self.tray_hidden() {
            let a = egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| {
                if self.window_picker.is_some() { ui.disable(); }
                self.rec.show(ui, &mut self.prefs)
            }).inner;
            self.handle_action(&ctx, a);
            self.recorder_window.update(&ctx, self.native_window, &self.rec, &mut self.prefs);
        }

        // editors, one window each
        let mut open_requests: Vec<std::path::PathBuf> = Vec::new();
        let mut compress_requests: Vec<std::path::PathBuf> = Vec::new();
        let mut i = 0;
        while i < self.editors.len() {
            let (id, title) = (self.editors[i].id, self.editors[i].title.clone());
            let builder = ViewportBuilder::default().with_title(title).with_inner_size([1440.0, 900.0]).with_min_inner_size([980.0, 620.0]);
            let mut close = false;
            {
                let ed = &mut self.editors[i].ed;
                ctx.show_viewport_immediate(id, builder, |ui, _class| {
                    ed.ui(ui);
                    if ui.ctx().input(|i| i.viewport().close_requested()) {
                        if ed.dirty {
                            ui.ctx().send_viewport_cmd(ViewportCommand::CancelClose);
                            ed.close_prompt = Some(crate::editor::CloseIntent::Window);
                        } else {
                            close = true;
                        }
                    }
                    if let Some(req) = ed.open_request.take() {
                        open_requests.push(req);
                    }
                    if let Some(req) = ed.compress_request.take() {
                        compress_requests.push(req);
                    }
                    if std::mem::take(&mut ed.recording_settings_request) {
                        self.show_settings = true;
                    }
                });
            }
            let title = format!("{}{}", self.editors[i].ed.project.name, if self.editors[i].ed.dirty { " *" } else { "" });
            if title != self.editors[i].title {
                self.editors[i].title = title;
            }
            // the answer to a save prompt
            if let Some(ans) = self.editors[i].ed.close_answer.take() {
                use crate::editor::{Answer, CloseIntent};
                let intent = self.editors[i].ed.close_prompt.take();
                let proceed = match ans {
                    Answer::Cancel => false,
                    Answer::Discard => true,
                    Answer::Save => self.editors[i].ed.save_now(),
                };
                if proceed {
                    match intent {
                        Some(CloseIntent::Window) => close = true,
                        Some(CloseIntent::Open(dir)) => {
                            self.editors[i].ed.close_after_open = Some(dir.clone());
                            open_requests.push(dir);
                        }
                        None => {}
                    }
                } else {
                    if let Some(CloseIntent::Open(dir)) = intent {
                        for window in &mut self.editors {
                            if window.ed.close_after_open.as_ref() == Some(&dir) {
                                window.ed.close_after_open = None;
                            }
                        }
                    }
                    if ans == Answer::Save {
                        close = false;
                        ctx.request_repaint_of(id);
                    }
                }
            }
            if close {
                let mut w = self.editors.remove(i);
                w.ed.pause();
            } else {
                i += 1;
            }
        }
        if let Some(p) = compress_requests.pop() {
            self.compressor = Some(crate::compressor::Compressor::new(Some(p)));
        }
        if let Some(mut c) = self.compressor.take() {
            if c.show(&ctx) {
                self.compressor = Some(c);
            }
        }
        open_requests.extend(std::mem::take(&mut self.pending_open));
        for dir in open_requests {
            // opening another project replaces the ones on screen, asking about unsaved edits first
            if self.editors.iter().any(|e| e.ed.package.dir == dir) {
                continue;
            }
            if let Some(e) = self.editors.iter_mut().find(|e| e.ed.dirty && e.ed.close_after_open.as_ref() != Some(&dir)) {
                e.ed.close_prompt = Some(crate::editor::CloseIntent::Open(dir));
                continue;
            }
            match self.prepare_editor(&ctx, dir) {
                Ok(editor) => {
                    for mut w in self.editors.drain(..) {
                        w.ed.pause();
                    }
                    self.editors.push(editor);
                }
                Err(error) => {
                    for window in &mut self.editors {
                        window.ed.close_after_open = None;
                    }
                    if let Some(window) = self.editors.last_mut() {
                        window.ed.error = Some(error);
                        ctx.request_repaint_of(window.id);
                    } else {
                        self.rec.show_error(error);
                    }
                }
            }
        }

        #[cfg(windows)]
        self.editor_transition(&ctx, had_editors);
        #[cfg(windows)]
        if self.tray_hidden() && self.show_settings { self.show_panel(&ctx); }
        if self.tray_hidden() { return; }
        #[cfg(windows)]
        if self.tray.defer_dialogs(&ctx) { return; }
        self.show_window_picker(&ctx);
        // area picker + frame outline
        if self.rec.mode != Mode::Area {
            self.area_picker = None;
        }
        if let Some(mut p) = self.area_picker.take() {
            match p.show(&ctx) {
                crate::area::Outcome::Pending => self.area_picker = Some(p),
                crate::area::Outcome::Picked(rect) => {
                    self.rec.area = Some(rect);
                    self.rec.mode = Mode::Area;
                    self.rec.display = p.display_id().or(self.rec.display);
                }
                crate::area::Outcome::Cancelled => self.cancel_area(&ctx),
            }
        }
        let outline: Option<(PRect, &'static str)> = match (self.rec.phase, self.rec.mode, self.rec.area, &self.hover_window) {
            (Phase::Recording | Phase::Countdown | Phase::Starting | Phase::Confirm, Mode::Area, Some(a), _) => Some((a, "rec")),
            // WGC supplies a border that follows the actual window. The picker snapshot
            // below would leave a ScreenCraft outline at its previous position.
            #[cfg(not(windows))]
            (Phase::Recording | Phase::Countdown | Phase::Starting | Phase::Confirm, Mode::Window, _, _) => self
                .rec
                .selected_window().filter(|w| !w.minimized)
                .map(|w| (PRect { x: w.x, y: w.y, width: w.width, height: w.height }, "rec")),
            (Phase::Recording | Phase::Countdown | Phase::Starting | Phase::Confirm, Mode::Display, _, _) => {
                let ds = self.rec.displays();
                self.rec
                    .display
                    .and_then(|id| ds.iter().find(|d| d.id == id))
                    .or_else(|| ds.iter().find(|d| d.is_main))
                    .or(ds.first())
                    .map(|d| (PRect { x: d.x, y: d.y, width: d.width, height: d.height }, "rec"))
            }
            (Phase::Idle, _, _, Some(w)) => Some((PRect { x: w.x, y: w.y, width: w.width, height: w.height }, "hl")),
            (Phase::Idle, Mode::Area, Some(a), _) if self.area_picker.is_none() && self.window_picker.is_none() => Some((a, "sel")),
            _ => None,
        };
        if let Some((rect, style)) = outline {
            // Displays with different DPI settings can overlap in logical coordinates.
            let frame_displays = match (self.rec.mode, self.rec.area_display()) {
                (Mode::Area, Some(display)) if style != "hl" => std::slice::from_ref(display),
                _ => self.rec.displays(),
            };
            crate::area::draw_frame(&ctx, rect, style, frame_displays);
        }
        #[cfg(windows)]
        self.private_window(&ctx);
        self.stream_window(&ctx);
        if self.show_permissions {
            self.show_permissions = crate::permissions::show(&ctx, &mut self.rec);
        }
        if self.show_settings {
            #[cfg(windows)]
            self.settings_window.prepare(&ctx, self.native_window, self.rec.parked, &self.prefs);
            let (open, change) = crate::permissions::recording_settings(
                &ctx, self.rec.agent_recording_allowed, self.control_error.as_deref(),
                #[cfg(windows)] &mut self.prefs,
                #[cfg(windows)] &mut self.settings_window,
                #[cfg(windows)] self.tray.primary(),
            );
            #[cfg(windows)]
            if !open { self.settings_window = Default::default(); }
            self.show_settings = open;
            if let Some(allowed) = change {
                self.set_agent_recording_allowed(&ctx, allowed);
            }
        }
    }
}

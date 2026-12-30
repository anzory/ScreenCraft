use super::*;
use crate::streaming::{runtime, Publisher};
use screencraft_control::{StartStream, StreamMode, StreamProfile, StreamSetup, StreamStatus};
use screencraft_engine::{LiveFrame, LiveSubscription};
use std::sync::{atomic::Ordering, mpsc};

type Pending =
    mpsc::Receiver<Option<(LiveFrame, LiveSubscription, screencraft_capture::StartInfo)>>;

#[derive(Default)]
pub(super) struct Streams {
    pub open: bool,
    pub only: bool,
    pub agent: bool,
    pub active: bool,
    pub status: StreamStatus,
    selected: usize,
    authorized: Option<StreamProfile>,
    save: bool,
    pending: Option<Pending>,
    publisher: Option<Publisher>,
    began: Option<Instant>,
    indicator_deadline: Option<Instant>,
    message: Option<String>,
}

impl Streams {
    pub fn revoke(&mut self) {
        self.authorized = None;
    }
    pub fn end(&mut self, error: Option<String>) {
        self.pending = None;
        self.publisher = None;
        self.active = false;
        self.agent = false;
        self.status.state = if error.is_some() { "failed" } else { "stopped" }.into();
        self.status.error = error;
        self.began = None;
        self.indicator_deadline = None;
    }
    fn check(&self, id: &str) -> Result<(), String> {
        if self.active && self.status.stream_id.as_deref() == Some(id) {
            Ok(())
        } else {
            Err("Unknown or inactive stream".into())
        }
    }
}

impl App {
    fn selected_profile(&self) -> StreamProfile {
        self.prefs
            .stream_profiles
            .get(self.streams.selected)
            .cloned()
            .unwrap_or_default()
    }

    fn stream_setup(&self) -> StreamSetup {
        let selected = self.selected_profile();
        let agent_allowed = self.streams.authorized.as_ref() == Some(&selected);
        #[cfg(windows)]
        let agent_allowed = agent_allowed && (!self.rec.mode.is_private() || self.private.allowed);
        StreamSetup {
            profiles: self.prefs.stream_profiles.clone(),
            agent_allowed,
            selected,
            runtime_available: runtime().is_some(),
            capture: self.rec.capture_setup(&self.prefs),
        }
    }

    fn start_stream(
        &mut self,
        ctx: &egui::Context,
        p: StartStream,
        agent: bool,
    ) -> Result<StreamStatus, String> {
        let selected = self.selected_profile();
        selected.validate()?;
        if self
            .prefs
            .stream_profiles
            .iter()
            .filter(|profile| profile.name == selected.name)
            .count()
            != 1
        {
            return Err("Choose a unique profile name".into());
        }
        if p.profile != selected.name
            || (agent && self.streams.authorized.as_ref() != Some(&selected))
        {
            return Err(
                "Select this profile and allow agent streaming in Live settings first".into(),
            );
        }
        if self.streams.active || !matches!(self.rec.phase, Phase::Idle | Phase::Recording) {
            return Err("A stream is active or capture is transitioning".into());
        }
        if runtime().is_none() {
            return Err("Missing screencraft-stream next to ScreenCraft".into());
        }
        let idle = self.rec.phase == Phase::Idle;
        if !idle && !self.indicator_visible(ctx) {
            return Err("Restore the recorder to show the live indicator".into());
        }
        if idle {
            self.begin_recording(ctx, agent)?;
        }
        self.streams.only = idle && !p.record_locally;
        self.streams.active = true;
        self.streams.agent = agent;
        if !agent {
            self.streams.open = true;
        } else if !idle {
            // Do not publish even one frame before the MCP indicator has appeared
            // on a manual recording. Layout can require an extra frame to resize.
            self.rec.mcp_banner_drawn = false;
            self.streams.indicator_deadline = Some(Instant::now() + Duration::from_secs(3));
        }
        self.streams.message = None;
        self.streams.status = StreamStatus {
            state: "starting".into(),
            profile: Some(selected.name),
            stream_id: Some(uuid::Uuid::new_v4().to_string()),
            microphone_percent: if self.rec.mode.is_private() { 0 } else { 100 },
            system_percent: if self.rec.mode.is_private() { 0 } else { 100 },
            ..Default::default()
        };
        if !idle && !agent {
            self.attach_stream();
        }
        Ok(self.streams.status.clone())
    }

    pub(super) fn attach_stream(&mut self) {
        if !self.streams.active {
            return;
        }
        self.streams.status.recording_id = self.sessions.status(self.rec.phase, 0.0).recording_id;
        let (tx, rx) = mpsc::channel();
        self.rec.controller.inspect(move |rec| {
            let _ = tx.send(rec.and_then(|rec| {
                let feed = rec.subscribe_live();
                Some((rec.latest_frame()?, feed, rec.info().clone()))
            }));
        });
        self.streams.pending = Some(rx);
    }

    pub(super) fn stop_stream(&mut self, ctx: &egui::Context, error: Option<String>) {
        let stop_source = self.streams.only;
        self.streams.end(error);
        if stop_source {
            if self.rec.phase == Phase::Starting {
                self.stop_on_start = true;
            } else {
                self.finish_recording(ctx, false);
            }
        }
        if self.rec.phase == Phase::Idle {
            self.streams.only = false;
        }
    }

    pub(super) fn pump_stream(&mut self, ctx: &egui::Context) {
        if !self.streams.active {
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(100));
        if self.streams.agent
            && (!Prefs::mcp_allowed()
                || self.streams.authorized.as_ref() != Some(&self.selected_profile()))
        {
            self.stop_stream(ctx, Some("Agent streaming permission was revoked".into()));
            return;
        }
        if self.rec.phase == Phase::Idle {
            self.stop_stream(ctx, Some("Capture did not start".into()));
            return;
        }
        if let Some(deadline) = self.streams.indicator_deadline {
            if self.rec.mcp_banner_drawn {
                self.streams.indicator_deadline = None;
                self.attach_stream();
            } else {
                if Instant::now() >= deadline {
                    self.stop_stream(ctx, Some("Could not display the agent streaming indicator".into()));
                }
                return;
            }
        } else if self.streams.agent && !self.rec.started_by_mcp && !self.rec.mcp_banner_drawn {
            self.stop_stream(ctx, Some("Agent streaming indicator was hidden".into()));
            return;
        }
        if let Some(rx) = &self.streams.pending {
            match rx.try_recv() {
                Ok(Some((first, feed, info))) => {
                    self.streams.pending = None;
                    let profile = self.selected_profile();
                    let screen = self.rec.mode != Mode::Camera && !self.rec.mode.is_private();
                    let overlay = crate::overlay::Overlay::new(
                        &info,
                        screen && profile.cursor,
                        screen && profile.clicks,
                        (screen && profile.camera_bubble && self.prefs.camera)
                            .then(|| self.rec.live.camera_source()),
                    );
                    match Publisher::spawn(&profile, first, feed, overlay) {
                        Ok(p) => self.streams.publisher = Some(p),
                        Err(e) => return self.stop_stream(ctx, Some(e)),
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {}
                _ => return self.stop_stream(ctx, Some("No live frame available".into())),
            }
        }
        if let Some(p) = self.streams.publisher.as_mut() {
            if let Err(e) = p.poll(&mut self.streams.status) {
                return self.stop_stream(ctx, Some(e));
            }
            if self.streams.status.state == "live" {
                self.streams.status.duration_ms = self
                    .streams
                    .began
                    .get_or_insert_with(Instant::now)
                    .elapsed()
                    .as_millis() as u64;
            }
        }
    }

    fn gains(&mut self, mic: u8, system: u8) -> Result<StreamStatus, String> {
        if self.rec.mode.is_private() {
            return Err("Private desktop capture has no local audio".into());
        }
        if mic > 100 || system > 100 {
            return Err("Use gains from 0 to 100".into());
        }
        let p = self
            .streams
            .publisher
            .as_ref()
            .ok_or("Publisher is not ready")?;
        p.mic.store(mic, Ordering::Relaxed);
        p.system.store(system, Ordering::Relaxed);
        self.streams.status.microphone_percent = mic;
        self.streams.status.system_percent = system;
        Ok(self.streams.status.clone())
    }

    pub(super) fn stream_control(
        &mut self,
        ctx: &egui::Context,
        request: Request,
        send: Responder,
    ) {
        let result = match request {
            Request::ListStreamProfiles | Request::GetStreamSetup => {
                Ok(Reply::StreamSetup(self.stream_setup()))
            }
            Request::GetStreamStatus => {
                let mut status = self.streams.status.clone();
                if status.state.is_empty() {
                    status.state = "idle".into()
                }
                Ok(Reply::StreamStatus(status))
            }
            Request::StartStream(p) => self.start_stream(ctx, p, true).map(Reply::StreamStatus),
            _ if !self.streams.agent => Err("This stream is not under agent control".into()),
            Request::StopStream(p) => self.streams.check(&p.stream_id).map(|_| {
                self.stop_stream(ctx, None);
                Reply::StreamStatus(self.streams.status.clone())
            }),
            Request::SetStreamAudio(p) => self
                .streams
                .check(&p.stream_id)
                .and_then(|_| self.gains(p.microphone_percent, p.system_percent))
                .map(Reply::StreamStatus),
            Request::GetStreamPreview(p) => {
                if let Err(e) = self.streams.check(&p.stream_id) {
                    Err(e)
                } else if self.streams.indicator_deadline.is_some() {
                    Err("Waiting for the agent streaming indicator".into())
                } else if self
                    .preview_job
                    .as_ref()
                    .is_some_and(|job| !job.is_finished())
                {
                    Err("Preview is busy".into())
                } else {
                    let consent = std::sync::Arc::downgrade(&self.preview_consent);
                    let (tx, rx) = mpsc::channel();
                    self.rec.controller.inspect(move |rec| {
                        let _ = tx.send(rec.and_then(|r| r.latest_frame()));
                    });
                    self.preview_job = Some(std::thread::spawn(move || {
                        let result = rx
                            .recv()
                            .ok()
                            .flatten()
                            .ok_or_else(|| "No stream frame yet".to_owned())
                            .and_then(|s| {
                                let f = &s.frame;
                                crate::control_preview::thumbnail(screencraft_capture::Frame {
                                    width: f.width,
                                    height: f.height,
                                    bgra: f.bgra.clone(),
                                    pts_ns: f.pts_ns,
                                })
                            });
                        if consent.upgrade().is_some() && Prefs::mcp_allowed() {
                            let _ = send.send(result.map_or_else(Reply::Error, Reply::Preview));
                        }
                    }));
                    return;
                }
            }
            _ => Err("Unknown stream command".into()),
        };
        let _ = send.send(result.unwrap_or_else(Reply::Error));
    }

    pub(super) fn stream_window(&mut self, ctx: &egui::Context) {
        if !self.streams.open {
            return;
        }
        let mut start = false;
        let mut stop = false;
        let mut profile = self.selected_profile();
        let mut selected = self.streams.selected;
        let mut close = false;
        let mut add = false;
        let mut allow = self.streams.authorized.as_ref() == Some(&profile);
        let mut changed_allow = false;
        let mut mic = self.streams.status.microphone_percent;
        let mut system = self.streams.status.system_percent;
        let active = self.streams.active;
        let builder = ViewportBuilder::default()
            .with_title("ScreenCraft · Live")
            .with_inner_size([460.0, 500.0])
            .with_resizable(true);
        let live_id = ViewportId::from_hash_of("live-settings");
        ctx.show_viewport_immediate(live_id, builder, |ui, _| {
            let frame = egui::Frame::new().fill(crate::theme::BG).inner_margin(18);
            egui::CentralPanel::default().frame(frame).show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    if active {
                        let status = &self.streams.status;
                        ui.heading(format!(
                            "{}  ·  {}",
                            status.state.to_uppercase(),
                            profile.name
                        ));
                        ui.label(if self.streams.only {
                            "Stream only"
                        } else {
                            "Streaming + local recording"
                        });
                        ui.label(format!(
                            "{:?}   ·   {:.1} s   ·   {} frames",
                            profile.mode,
                            status.duration_ms as f64 / 1000.,
                            status.frames
                        ));
                        if matches!(
                            profile.mode,
                            StreamMode::Rtmp | StreamMode::Rtmps | StreamMode::Srt
                        ) {
                            ui.label(format!(
                                "{} kbps  ·  {} dropped",
                                status.bitrate_kbps, status.dropped_frames
                            ));
                        }
                        if let Some(url) = self
                            .streams
                            .publisher
                            .as_ref()
                            .and_then(|p| p.viewer.as_ref())
                        {
                            if ui.button("Open private local viewer").clicked() {
                                let _ = crate::editor::open_url(url);
                            }
                            if ui.button("Copy local viewer link").clicked() {
                                ui.ctx().copy_text(url.clone());
                            }
                        }
                        if !self.rec.mode.is_private() && !matches!(profile.mode, StreamMode::Mjpeg | StreamMode::VirtualCamera) {
                            ui.add(egui::Slider::new(&mut mic, 0..=100).text("Microphone %"));
                            ui.add(egui::Slider::new(&mut system, 0..=100).text("System %"));
                        }
                        ui.separator();
                        stop = ui.button("Stop stream").clicked();
                        if self.streams.agent {
                            ui.label("Agent streaming via MCP");
                        }
                    } else {
                        ui.heading("Live output");
                        ui.horizontal(|ui| {
                            egui::ComboBox::from_id_salt("profiles")
                                .selected_text(&profile.name)
                                .show_ui(ui, |ui| {
                                    for (i, p) in self.prefs.stream_profiles.iter().enumerate() {
                                        ui.selectable_value(&mut selected, i, &p.name);
                                    }
                                });
                            add = ui.button("+ Profile").clicked();
                        });
                        ui.text_edit_singleline(&mut profile.name);
                        egui::ComboBox::from_label("Destination")
                            .selected_text(format!("{:?}", profile.mode))
                            .show_ui(ui, |ui| {
                                for (mode, label) in [
                                    (StreamMode::Webrtc, "WebRTC · local"),
                                    (StreamMode::Mjpeg, "MJPEG · local"),
                                    (StreamMode::Rtmps, "RTMPS"),
                                    (StreamMode::Rtmp, "RTMP"),
                                    (StreamMode::Srt, "SRT"),
                                    (StreamMode::VirtualCamera, "Virtual camera"),
                                ] {
                                    ui.selectable_value(&mut profile.mode, mode, label);
                                }
                            });
                        ui.add(
                            egui::Slider::new(&mut profile.max_side, 320..=3840).text("Max side (px)"),
                        );
                        ui.add(egui::Slider::new(&mut profile.fps, 1..=60).text("FPS limit"));
                        if self.rec.mode != Mode::Camera && !self.rec.mode.is_private() {
                            ui.horizontal_wrapped(|ui| {
                                #[cfg(windows)]
                                {
                                    ui.checkbox(&mut profile.cursor, "Cursor");
                                    ui.checkbox(&mut profile.clicks, "Clicks");
                                }
                                if self.prefs.camera {
                                    ui.checkbox(&mut profile.camera_bubble, "Camera bubble");
                                }
                            });
                        }
                        if matches!(
                            profile.mode,
                            StreamMode::Rtmp | StreamMode::Rtmps | StreamMode::Srt
                        ) {
                            ui.add(
                                egui::Slider::new(&mut profile.bitrate_kbps, 100..=50000).text("kbps"),
                            );
                            ui.label("H.264 · system encoder + AAC stereo");
                            ui.checkbox(&mut profile.reconnect, "Reconnect on failure");
                            ui.label("Use screencraft-stream set-destination to store the URL in the OS keyring.");
                        }
                        if self.rec.phase == Phase::Idle {
                            ui.checkbox(&mut self.streams.save, "Also record a local project");
                        }
                        if runtime().is_none() {
                            ui.label("Missing screencraft-stream. Reinstall ScreenCraft.");
                        }
                        start = ui.button("Start stream").clicked();
                        if let Some(msg) = self.streams.message.as_ref().or(self
                            .streams
                            .status
                            .error
                            .as_ref())
                        {
                            ui.colored_label(crate::theme::DANGER, msg);
                        }
                    }
                    ui.separator();
                    changed_allow = ui
                        .checkbox(
                            &mut allow,
                            "Allow MCP streaming with this profile until exit",
                        )
                        .changed();
                    if self.rec.mode.is_private() {
                        ui.label("Private desktop · video only. Local camera, audio and cursor overlays are disabled.");
                    } else if cfg!(windows) && self.rec.mode == Mode::Window {
                        ui.label("Follows the selected window. Minimizing freezes the image.");
                        match self.rec.device_audio(&self.prefs) {
                            Ok(audio) if audio.process_id().is_some() => { ui.label("Audio from the selected app and its child processes, including other tabs."); }
                            Ok(audio) if audio.enabled() => { ui.label("System audio includes other apps."); }
                            Err(message) => { ui.label(message); }
                            _ => {}
                        }
                    } else {
                        ui.label("Uses the recorder’s selected source and inputs.");
                    }
                });
            });
            close = ui.ctx().input(|i| i.viewport().close_requested());
        });
        if selected != self.streams.selected {
            self.streams.selected = selected;
            self.streams.authorized = None;
            return;
        }
        if add {
            self.prefs.stream_profiles.push(StreamProfile {
                name: format!("Profile {}", self.prefs.stream_profiles.len() + 1),
                ..Default::default()
            });
            self.streams.selected = self.prefs.stream_profiles.len() - 1;
            self.streams.authorized = None;
            return;
        }
        if profile != self.selected_profile() {
            self.streams.authorized = None;
            self.prefs.stream_profiles[selected] = profile.clone();
        }
        if changed_allow {
            self.streams.authorized = allow.then_some(profile.clone());
            if !allow && self.streams.agent {
                stop = true;
            }
        }
        if active
            && (mic != self.streams.status.microphone_percent
                || system != self.streams.status.system_percent)
        {
            let _ = self.gains(mic, system);
        }
        if start {
            self.prefs.save();
            let p = StartStream {
                profile: profile.name,
                record_locally: self.streams.save,
            };
            if let Err(e) = self.start_stream(ctx, p, false) {
                self.streams.message = Some(e);
            }
        }
        if stop || close && active {
            self.stop_stream(ctx, None);
        }
        if close {
            self.streams.open = false;
            self.prefs.save();
        }
    }
}

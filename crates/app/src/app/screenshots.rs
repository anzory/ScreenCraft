use super::*;
use crate::stills::{self, Agent, Shot};
use screencraft_control::ScreenshotParams;
use std::sync::Arc;

impl App {
    pub(super) fn shot_busy(&self) -> bool {
        self.shot_job.as_ref().is_some_and(|job| !job.is_finished())
    }

    pub(super) fn screenshot(
        &mut self,
        ctx: &egui::Context,
        params: ScreenshotParams,
        send: Option<Responder>,
    ) {
        let agent = send.map(|send| Agent {
            send,
            consent: Arc::downgrade(&self.preview_consent),
        });
        let capture = self.shot_source(agent.is_some(), params.include_cursor);
        let capture = match capture {
            Ok(capture) => capture,
            Err(error) => {
                if let Err(e) = stills::deliver(Err(error), agent) {
                    self.rec.show_error(e);
                }
                return;
            }
        };
        let dir = self.prefs.recordings_dir.join("Screenshots");
        let ctx = ctx.clone();
        self.shot_job = Some(std::thread::spawn(move || {
            let allowed = || agent.as_ref().is_none_or(Agent::allowed);
            if !allowed() {
                return Ok(());
            }
            let result = capture().and_then(|shot| {
                stills::save(&dir, params, shot, agent.is_none().then_some(&ctx), allowed)
            });
            let result = stills::deliver(result, agent);
            ctx.request_repaint();
            result
        }));
    }

    pub(super) fn mark_and_save(
        &mut self,
        ctx: &egui::Context,
        params: screencraft_control::MarkerParams,
        send: Responder,
    ) {
        use screencraft_control::MarkerResult;
        if self.shot_busy() {
            let _ = send.send(Reply::Error(
                "Wait for the previous screenshot before adding this marker".into(),
            ));
            return;
        }
        let dir = self.prefs.recordings_dir.join("Screenshots");
        let agent = Agent {
            send,
            consent: Arc::downgrade(&self.preview_consent),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        self.rec.controller.inspect(move |rec| {
            if !agent.allowed() {
                return;
            }
            let result = rec
                .ok_or_else(|| "No recording in progress".to_owned())
                .and_then(|rec| {
                    let frame = rec.latest_frame().ok_or("No captured frame yet")?;
                    let timestamp_ms = rec.add_marker(params.label.clone())?;
                    Ok((
                        frame,
                        MarkerResult {
                            recording_id: params.recording_id,
                            label: params.label,
                            timestamp_ms,
                            screenshot: None,
                            screenshot_error: None,
                        },
                    ))
                });
            let _ = tx.send((agent, result));
        });
        let ctx = ctx.clone();
        self.shot_job = Some(std::thread::spawn(move || {
            let Ok((agent, result)) = rx.recv() else {
                return Ok(());
            };
            let reply = match result {
                Err(e) => Reply::Error(e),
                Ok((frame, mut marker)) => {
                    let shot = Shot {
                        frame: frame.frame,
                        frame_ms: Some(frame.timestamp_ms),
                    };
                    let params = ScreenshotParams {
                        filename: Some(format!(
                            "marker-{}-{}",
                            marker.timestamp_ms,
                            uuid::Uuid::new_v4()
                        )),
                        ..Default::default()
                    };
                    match stills::save(&dir, params, shot, None, || agent.allowed()) {
                        Ok(shot) => marker.screenshot = Some(shot.saved),
                        Err(error) => marker.screenshot_error = Some(error),
                    }
                    Reply::Marker(marker)
                }
            };
            if agent.allowed() {
                let _ = agent.send.send(reply);
            }
            ctx.request_repaint();
            Ok(())
        }));
    }

    pub(super) fn export_markers(
        &mut self,
        params: screencraft_control::ExportMarkerParams,
        send: Responder,
    ) {
        let source = self
            .editors
            .iter()
            .filter_map(|ed| std::path::absolute(&ed.ed.package.dir).ok())
            .find(|path| {
                params
                    .project_path
                    .as_ref()
                    .map_or(self.editors.len() == 1, |requested| {
                        path == std::path::Path::new(requested)
                    })
            });
        let Some(source) = source else {
            let _ = send.send(Reply::Error("Open the saved project in ScreenCraft and supply project_path if more than one is open".into()));
            return;
        };
        if self.rec.phase != Phase::Idle
            || self
                .guided_export
                .as_ref()
                .is_some_and(|job| !job.is_finished())
        {
            let _ = send.send(Reply::Error(
                "Wait for recording and other exports to finish".into(),
            ));
            return;
        }
        let agent = Agent {
            send,
            consent: Arc::downgrade(&self.preview_consent),
        };
        self.guided_export = Some(std::thread::spawn(move || {
            let result = crate::marker_export::export(&source, params, || agent.allowed());
            if agent.allowed() {
                let _ = agent
                    .send
                    .send(result.map_or_else(Reply::Error, Reply::MarkerExport));
            }
        }));
    }

    fn shot_source(
        &self,
        agent: bool,
        cursor: bool,
    ) -> Result<Box<dyn FnOnce() -> Result<Shot, String> + Send>, String> {
        if self.shot_busy()
            || self
                .preview_job
                .as_ref()
                .is_some_and(|job| !job.is_finished())
        {
            return Err("Another screenshot or preview is running".into());
        }
        if self.camera_suspended() {
            return Err("Show the recorder before taking a camera screenshot".into());
        }
        if cursor && self.rec.mode.is_private() {
            return Err("The local cursor is not part of a private desktop".into());
        }
        let cursor = cursor && self.rec.mode != Mode::Camera;
        if cursor && !cfg!(windows) {
            return Err("The cursor overlay is available on Windows".into());
        }
        match self.rec.phase {
            Phase::Idle => {
                if agent && !cfg!(any(windows, target_os = "macos")) {
                    return Err("The desktop portal selects the source at capture time".into());
                }
                let mut req = self.rec.preview_request(&self.prefs)?;
                req.max_long_side = None;
                let hub = self.rec.live.camera_source();
                Ok(Box::new(move || {
                    #[cfg(windows)]
                    if !matches!(req.target, screencraft_capture::Target::Camera { .. }) {
                        let mut frame = screencraft_capture::capture_still(&req)?;
                        if cursor {
                            let geometry = screencraft_capture::screen_geometry(&req)?;
                            let info = screencraft_capture::StartInfo {
                                width: frame.width,
                                height: frame.height,
                                bounds: geometry.bounds,
                                display_id: geometry.display_id,
                                source_pixels: None,
                                provides_system_audio: false,
                            };
                            if let Some(pixels) =
                                crate::overlay::Overlay::new(&info, true, false, None).apply(&frame)
                            {
                                frame.bgra = pixels;
                            }
                        }
                        return Ok(Shot {
                            frame: Arc::new(frame),
                            frame_ms: None,
                        });
                    }
                    let frame = crate::control_preview::capture_frame(req, hub)?;
                    Ok(Shot {
                        frame: Arc::new(frame),
                        frame_ms: None,
                    })
                }))
            }
            Phase::Recording => {
                let (tx, rx) = std::sync::mpsc::channel();
                self.rec.controller.inspect(move |rec| {
                    let _ = tx.send(rec.and_then(|r| Some((r.latest_frame()?, r.info().clone()))));
                });
                Ok(Box::new(move || {
                    let (latest, info) = rx
                        .recv_timeout(Duration::from_secs(3))
                        .ok()
                        .flatten()
                        .ok_or("No captured frame yet")?;
                    let mut frame = latest.frame;
                    if cursor {
                        if let Some(bgra) =
                            crate::overlay::Overlay::new(&info, true, false, None).apply(&frame)
                        {
                            frame = Arc::new(screencraft_capture::Frame {
                                width: frame.width,
                                height: frame.height,
                                pts_ns: frame.pts_ns,
                                bgra,
                            });
                        }
                    }
                    Ok(Shot {
                        frame,
                        frame_ms: Some(latest.timestamp_ms),
                    })
                }))
            }
            _ => Err("Screenshots require an idle or recording source".into()),
        }
    }
}

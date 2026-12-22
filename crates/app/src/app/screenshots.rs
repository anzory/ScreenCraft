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
        let capture = self.shot_source(agent.is_some());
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

    fn shot_source(
        &self,
        agent: bool,
    ) -> Result<Box<dyn FnOnce() -> Result<Shot, String> + Send>, String> {
        if self.shot_busy()
            || self
                .preview_job
                .as_ref()
                .is_some_and(|job| !job.is_finished())
        {
            return Err("Another screenshot or preview is running".into());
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
                        let frame = screencraft_capture::capture_still(&req)?;
                        return Ok(Shot { frame: Arc::new(frame), frame_ms: None });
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
                    let _ = tx.send(rec.and_then(|r| r.latest_frame()));
                });
                Ok(Box::new(move || {
                    let latest = rx
                        .recv_timeout(Duration::from_secs(3))
                        .ok()
                        .flatten()
                        .ok_or("No captured frame yet")?;
                    Ok(Shot {
                        frame: latest.frame,
                        frame_ms: Some(latest.timestamp_ms),
                    })
                }))
            }
            _ => Err("Screenshots require an idle or recording source".into()),
        }
    }
}

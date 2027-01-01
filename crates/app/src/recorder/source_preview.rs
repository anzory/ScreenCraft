//! Local, opt-in preview. No encoder, project, input hooks or audio stream.
use super::{preview_view, Mode, Phase, Prefs, Recorder};
use eframe::egui::{self, Color32, ColorImage, TextureHandle, TextureOptions};
use screencraft_audio::Clock;
use screencraft_capture::{
    create_capturer, monitors, CameraCapturer, CaptureRequest, Capturer, Event, Frame, Target,
};
use std::sync::{mpsc, Arc, Mutex, Weak};
use std::time::{Duration, Instant};

const EDGE: u32 = 640;
const FPS: u32 = 8;
const POLL: Duration = Duration::from_millis(80);
const FIRST_FRAME: Duration = Duration::from_secs(5);

// Only the current page owns the mailbox. Closing it immediately discards
// pending pixels, even if a native backend is still returning from start().
type Mailbox = Mutex<Option<Result<ColorImage, String>>>;

pub(super) struct Preview {
    title: String,
    mode: Mode,
    latest: Arc<Mailbox>,
    texture: Option<TextureHandle>,
    error: Option<String>,
}

impl Recorder {
    pub(crate) fn close_source_preview(&mut self) {
        self.source_preview = None;
    }

    pub(super) fn open_source_preview(&mut self, prefs: &Prefs) {
        if self.phase != Phase::Idle || self.parked || self.preview_open() {
            return;
        }
        let title = match self.mode {
            Mode::Window => self
                .selected_window_title()
                .unwrap_or_else(|| "Window".into()),
            Mode::Display => self
                .area_display()
                .map(|d| d.name.clone())
                .unwrap_or_else(|| "Display".into()),
            Mode::Area => "Selected area".into(),
            Mode::Camera => {
                if prefs.camera_label.is_empty() {
                    "Camera".into()
                } else {
                    prefs.camera_label.clone()
                }
            }
            Mode::PrivateDesktop => "Private desktop".into(),
        };
        let latest = Arc::new(Mutex::new(None));
        let result = self.preview_request(prefs).and_then(|req| {
            if std::env::var_os("SCREENCRAFT_NO_LIVE").is_some() {
                return Err("Live capture is disabled in this session.".into());
            }
            let source: Box<dyn Capturer> = match req.target {
                Target::Camera { .. } => {
                    let hub = self.live.camera_source();
                    if hub.latest().is_none() {
                        return Err("Wait for the camera to be ready and retry.".into());
                    }
                    Box::new(CameraCapturer::new(hub))
                }
                _ => create_capturer(),
            };
            spawn(source, req, self.window_pid, self.ctx.clone(), &latest)
        });
        self.source_preview = Some(Preview {
            title,
            mode: self.mode,
            latest,
            texture: None,
            error: result.err(),
        });
        self.ctx.request_repaint();
    }

    pub(super) fn show_source_preview(&mut self, ui: &mut egui::Ui, prefs: &Prefs) -> bool {
        let Some(preview) = &mut self.source_preview else {
            return false;
        };
        if self.phase != Phase::Idle
            || self.parked
            || preview.mode != self.mode
            || self.menu.is_some()
            || (preview.error.is_none()
                && ((self.mode.is_private() && self.private_source.is_none())
                    || (self.mode == Mode::Camera && !prefs.camera)))
            || ui.input(|i| i.viewport().minimized == Some(true))
        {
            self.close_source_preview();
            return false;
        }
        let pending = preview.latest.lock().unwrap().take();
        match pending {
            Some(Ok(image)) => match &mut preview.texture {
                Some(texture) => texture.set(image, TextureOptions::LINEAR),
                None => {
                    preview.texture = Some(ui.ctx().load_texture(
                        "source-preview",
                        image,
                        TextureOptions::LINEAR,
                    ))
                }
            },
            Some(Err(message)) => {
                preview.texture = None;
                preview.error = Some(message);
            }
            None => {}
        }
        ui.painter()
            .rect_filled(ui.max_rect(), 0., crate::theme::BG);
        if preview_view::draw(
            ui,
            &preview.title,
            preview.texture.as_ref(),
            preview.error.as_deref(),
            preview.error.is_some(),
        ) || ui.input(|i| i.key_pressed(egui::Key::Escape))
        {
            self.close_source_preview();
            ui.ctx().request_repaint();
        }
        true
    }
}

fn spawn(
    mut source: Box<dyn Capturer>,
    mut req: CaptureRequest,
    pid: Option<u32>,
    ctx: egui::Context,
    latest: &Arc<Mailbox>,
) -> Result<(), String> {
    req.fps = FPS;
    req.system_audio = false;
    req.max_long_side = Some(
        req.max_long_side
            .filter(|n| *n > 0)
            .unwrap_or(EDGE)
            .min(EDGE),
    );
    let mailbox = Arc::downgrade(latest);
    std::thread::Builder::new()
        .name("source-preview".into())
        .spawn(move || {
            let result = receive(&mut *source, req, pid, &mailbox, &ctx);
            if let Err(message) = result {
                if let Some(slot) = mailbox.upgrade() {
                    *slot.lock().unwrap() = Some(Err(message));
                    ctx.request_repaint();
                }
            }
            // receive() has dropped the receiver, so a backend blocking on its
            // final send can exit. Never join a native capture thread on the UI.
            source.stop();
        })
        .map(|_| ())
        .map_err(|e| format!("Could not start preview: {e}"))
}

fn receive(
    source: &mut dyn Capturer,
    req: CaptureRequest,
    pid: Option<u32>,
    mailbox: &Weak<Mailbox>,
    ctx: &egui::Context,
) -> Result<(), String> {
    let check = || {
        if let Target::Window(id) = req.target {
            let pid = pid
                .filter(|p| *p != 0)
                .ok_or("Choose the window again to verify its owner.")?;
            monitors::validate_window(id, Some(pid))?;
        }
        Ok::<_, String>(())
    };
    if mailbox.strong_count() == 0 {
        return Ok(());
    }
    check()?;
    let (tx, rx) = mpsc::sync_channel(1);
    let info = source.start(&req, Clock::start(), tx)?;
    if let Target::Window(id) = req.target {
        if info.source_pixels.and_then(|p| p.window_id) != Some(id) {
            return Err("Window preview could not confirm the selected source.".into());
        }
    }
    let started = Instant::now();
    let mut last = None;
    while mailbox.strong_count() != 0 {
        let event = rx.recv_timeout(POLL);
        check()?;
        match event {
            Ok(Event::Frame(frame)) => {
                // Some backends (notably the camera hub) send faster than requested.
                if matches!(req.target, Target::Camera { .. })
                    && last.is_some_and(|t: Instant| {
                        t.elapsed() < Duration::from_millis(1000 / u64::from(FPS))
                    })
                {
                    continue;
                }
                let image = to_image(frame)?;
                let Some(slot) = mailbox.upgrade() else { break };
                *slot.lock().unwrap() = Some(Ok(image));
                last = Some(Instant::now());
                ctx.request_repaint();
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if last.is_none() && started.elapsed() > FIRST_FRAME {
                    return Err("No preview frame received. Check the source and retry.".into());
                }
                if matches!(req.target, Target::Camera { .. })
                    && last.is_some_and(|t| t.elapsed() > FIRST_FRAME)
                {
                    return Err("The camera stopped delivering frames.".into());
                }
            }
            Ok(Event::Ended(Some(message))) => return Err(message),
            Ok(Event::SystemAudio(_)) => return Err("Unexpected audio in preview.".into()),
            _ => return Err("The selected source closed or became unavailable.".into()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;

fn to_image(frame: Frame) -> Result<ColorImage, String> {
    let (w, h) = (frame.width, frame.height);
    if w == 0 || h == 0 || w.max(h) > EDGE || frame.bgra.len() != (w * h * 4) as usize {
        return Err("Invalid preview frame dimensions.".into());
    }
    // DXGI may leave alpha unused. Display the same opaque RGB as the encoder.
    let pixels = frame
        .bgra
        .chunks_exact(4)
        .map(|p| Color32::from_rgb(p[2], p[1], p[0]))
        .collect();
    Ok(ColorImage::new([w as usize, h as usize], pixels))
}

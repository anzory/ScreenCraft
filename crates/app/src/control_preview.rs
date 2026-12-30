use crate::{
    prefs::Prefs,
    recorder::{Mode, Recorder},
};
use base64::{engine::general_purpose::STANDARD, Engine};
use screencraft_audio::Clock;
use screencraft_capture::{
    camera::CameraHub, CameraCapturer, CaptureRequest, Capturer, Event, Frame, Target,
};
use screencraft_control::{CaptureArea, CapturePreview, CaptureSetup, LogicalBounds, VideoSize};
use std::{
    sync::{mpsc, Arc},
    time::Duration,
};

impl Recorder {
    pub(crate) fn preview_request(&self, prefs: &Prefs) -> Result<CaptureRequest, String> {
        Ok(CaptureRequest {
            target: self.capture_target(prefs)?,
            fps: prefs.fps,
            max_long_side: (prefs.max_long_side != 0).then_some(prefs.max_long_side),
            system_audio: false,
        })
    }

    pub(crate) fn selected_window_title(&self) -> Option<String> {
        if self.mode != Mode::Window || self.window.is_none() { return None; }
        Some(self.selected_window().filter(|w| !w.title.is_empty())
            .map_or_else(|| self.window_title.clone(), |w| w.title.clone()))
    }

    pub(crate) fn capture_setup(&self, prefs: &Prefs) -> CaptureSetup {
        let (behavior, occlusion_sensitive) = self.mode.capture_behavior();
        let selected = self.device_audio(prefs);
        let audio = selected.as_ref().copied().unwrap_or(screencraft_engine::DeviceAudio::Off);
        let mut setup = CaptureSetup {
            mode: self.mode.name().into(),
            audio_scope: selected.as_ref().ok().map(|a| a.scope().into()),
            audio_process_id: audio.process_id(),
            capture_behavior: Some(behavior.into()),
            occlusion_sensitive,
            window_id: (self.mode == Mode::Window).then_some(self.window).flatten(),
            window_title: self.selected_window_title(),
            display_id: None,
            logical_bounds: None,
            display_pixel_area: None,
            pixels_per_point: None,
            expected_video_pixels: None,
            fps: prefs.fps,
            microphone: prefs.microphone,
            microphone_id: prefs
                .microphone
                .then(|| prefs.microphone_id.clone())
                .flatten(),
            camera: prefs.camera,
            camera_id: prefs.camera.then(|| prefs.camera_id.clone()).flatten(),
            system_audio: audio.enabled(),
            source_error: None,
            warning: self.mode.capture_warning(audio),
        };
        if self.mode.is_private() {
            setup.microphone = false;
            setup.microphone_id = None;
            setup.camera = false;
            setup.camera_id = None;
            setup.system_audio = false;
        }
        let resolved = self.preview_request(prefs).and_then(|req| {
            if let Target::Camera { vertical } = req.target {
                let frame = self
                    .live
                    .camera_source()
                    .latest()
                    .ok_or("Waiting for the selected camera")?;
                let (width, height) = screencraft_capture::camera_capture::output_size(
                    frame.width,
                    frame.height,
                    vertical,
                    req.max_long_side,
                );
                return Ok(VideoSize { width, height });
            }
            let g = screencraft_capture::screen_geometry(&req)?;
            setup.display_id = g.display_id;
            let b = g.bounds;
            setup.logical_bounds = Some(LogicalBounds {
                x: b.x,
                y: b.y,
                width: b.width,
                height: b.height,
            });
            setup.pixels_per_point = Some(g.scale);
            setup.display_pixel_area =
                g.display_id
                    .zip(g.physical_area)
                    .map(|(display_id, (x, y, width, height))| CaptureArea {
                        display_id,
                        x,
                        y,
                        width,
                        height,
                    });
            Ok(VideoSize {
                width: g.output.0,
                height: g.output.1,
            })
        });
        match resolved {
            Ok(size) => {
                setup.expected_video_pixels = Some(size);
                setup.source_error = selected.err();
            }
            Err(error) => setup.source_error = Some(error),
        }
        setup
    }
}

pub(crate) fn capture(req: CaptureRequest, hub: Arc<CameraHub>) -> Result<CapturePreview, String> {
    capture_frame(req, hub).and_then(thumbnail)
}

pub(crate) fn capture_frame(req: CaptureRequest, hub: Arc<CameraHub>) -> Result<Frame, String> {
    let mut capturer: Box<dyn Capturer> = match req.target {
        Target::Camera { .. } => Box::new(CameraCapturer::new(hub)),
        _ => screencraft_capture::create_capturer(),
    };
    let (tx, rx) = mpsc::sync_channel(2);
    capturer.start(&req, Clock::start(), tx)?;
    let result = rx.recv_timeout(Duration::from_secs(5));
    drop(rx);
    capturer.stop();
    match result {
        Ok(Event::Frame(frame)) => Ok(frame),
        Ok(Event::Ended(Some(error))) => Err(error),
        _ => Err("The selected source did not deliver a preview frame".into()),
    }
}

pub(crate) fn thumbnail(frame: Frame) -> Result<CapturePreview, String> {
    let (source_width, source_height) = (frame.width, frame.height);
    let mut pixels = image::RgbaImage::from_raw(source_width, source_height, frame.bgra)
        .ok_or("Invalid capture frame dimensions")?;
    if source_width == 0 || source_height == 0 {
        return Err("Empty capture frame".into());
    }
    for pixel in pixels.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    let picture = image::DynamicImage::ImageRgba8(pixels);
    let picture = if source_width.max(source_height) > 800 {
        picture.thumbnail(800, 800)
    } else {
        picture
    };
    let rgb = picture.to_rgb8();
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 72)
        .encode_image(&rgb)
        .map_err(|e| e.to_string())?;
    if jpeg.len() > 730_000 {
        return Err("Preview exceeds the control connection size limit".into());
    }
    Ok(CapturePreview {
        jpeg_base64: STANDARD.encode(jpeg),
        width: rgb.width(),
        height: rgb.height(),
        source_width,
        source_height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preview_preserves_aspect_and_converts_bgra_to_rgb() {
        let frame = Frame {
            width: 1600,
            height: 900,
            bgra: [20, 40, 220, 255].repeat(1600 * 900),
            pts_ns: 0,
        };
        let p = thumbnail(frame).unwrap();
        assert_eq!(
            (p.width, p.height, p.source_width, p.source_height),
            (800, 450, 1600, 900)
        );
        let rgb = image::load_from_memory(&STANDARD.decode(p.jpeg_base64).unwrap())
            .unwrap()
            .to_rgb8();
        let channels = rgb.get_pixel(0, 0).0;
        assert!(channels[0] > 210 && channels[2] < 30);
    }
}

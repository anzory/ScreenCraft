//! One-shot capture and lossless stills shared by the recorder and local control.
use crate::{control_preview, prefs::Prefs};
use eframe::egui;
use screencraft_capture::Frame;
use screencraft_control::{
    Reply, Responder, SavedStill, ScreenshotParams, ScreenshotResult, StillFormat,
};
use std::{
    io::Write,
    path::Path,
    sync::{Arc, Weak},
};

pub(crate) struct Shot {
    pub frame: Arc<Frame>,
    pub frame_ms: Option<f64>,
}

pub(crate) struct Agent {
    pub send: Responder,
    pub consent: Weak<()>,
}

impl Agent {
    pub fn allowed(&self) -> bool {
        !self.send.is_closed() && self.consent.upgrade().is_some() && Prefs::mcp_allowed()
    }
}

pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && name.trim() == name
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | ' '))
        && !matches!(
            name.to_ascii_uppercase().as_str(),
            "AUX" | "CON" | "PRN" | "NUL"
        )
        && !["COM", "LPT"].iter().any(|prefix| {
            name.to_ascii_uppercase()
                .strip_prefix(prefix)
                .is_some_and(|tail| tail.chars().count() == 1 && tail.chars().all(char::is_numeric))
        })
}

pub(crate) fn save(
    folder: &Path,
    params: ScreenshotParams,
    shot: Shot,
    clipboard: Option<&egui::Context>,
    allowed: impl Fn() -> bool,
) -> Result<ScreenshotResult, String> {
    let name = params
        .filename
        .unwrap_or_else(|| format!("ScreenCraft-{}", uuid::Uuid::new_v4()));
    if !valid_name(&name) {
        return Err(
            "Use a short file name without extension, directories or reserved characters".into(),
        );
    }
    let frame = shot.frame;
    let (width, height) = (frame.width, frame.height);
    if width == 0
        || height == 0
        || (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            != Some(frame.bgra.len())
    {
        return Err("Invalid screenshot dimensions".into());
    }
    let preview = if params.return_preview {
        Some(control_preview::thumbnail(Frame {
            width,
            height,
            pts_ns: frame.pts_ns,
            bgra: frame.bgra.clone(),
        })?)
    } else {
        None
    };
    let mut rgba = frame.bgra.clone();
    for px in rgba.chunks_exact_mut(4) {
        px.swap(0, 2);
        px[3] = 255;
    }
    let (ext, format) = match params.format {
        StillFormat::Png => ("png", image::ImageFormat::Png),
        StillFormat::Webp => ("webp", image::ImageFormat::WebP),
    };
    let mut encoded = std::io::Cursor::new(Vec::new());
    image::write_buffer_with_format(
        &mut encoded,
        &rgba,
        width,
        height,
        image::ExtendedColorType::Rgba8,
        format,
    )
    .map_err(|e| e.to_string())?;
    if !allowed() {
        return Err("Screenshot cancelled".into());
    }
    std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
    let path = folder.join(format!("{name}.{ext}"));
    let mut out =
        std::fs::File::create_new(&path).map_err(|e| format!("Cannot create screenshot: {e}"))?;
    let write = out.write_all(encoded.get_ref()).and_then(|_| out.flush());
    drop(out);
    if write.is_err() || !allowed() {
        let _ = std::fs::remove_file(&path);
        write.map_err(|e| e.to_string())?;
        return Err("Screenshot cancelled".into());
    }
    if let Some(ctx) = clipboard {
        ctx.copy_image(egui::ColorImage::from_rgba_unmultiplied(
            [width as usize, height as usize],
            &rgba,
        ));
        ctx.request_repaint();
    }
    Ok(ScreenshotResult {
        saved: SavedStill {
            path,
            width,
            height,
            frame_ms: shot.frame_ms,
        },
        preview,
    })
}

pub(crate) fn deliver(
    result: Result<ScreenshotResult, String>,
    agent: Option<Agent>,
) -> Result<(), String> {
    if let Some(agent) = agent {
        if agent.allowed() {
            let _ = agent
                .send
                .send(result.map_or_else(Reply::Error, Reply::Screenshot));
        }
        Ok(())
    } else {
        result.map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_paths_and_device_names() {
        for name in [
            "", " ", "a/b", r"..\x", "NUL", "Com1", "x:secret", "a.", " LPT1",
        ] {
            assert!(!valid_name(name), "{name}");
        }
        assert!(valid_name("Тест 01-before"));
    }
    #[test]
    fn lossless_pixels_no_overwrites_or_cancelled_output() {
        let folder = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        for format in [StillFormat::Png, StillFormat::Webp] {
            let run = |allowed| {
                save(
                    &folder,
                    ScreenshotParams {
                        filename: Some("example".into()),
                        format,
                        return_preview: true,
                        include_cursor: false,
                    },
                    Shot {
                        frame: Arc::new(Frame {
                            width: 3,
                            height: 1,
                            bgra: [1, 15, 230, 0].repeat(3),
                            pts_ns: 0,
                        }),
                        frame_ms: Some(12.5),
                    },
                    None,
                    || allowed,
                )
            };
            assert!(run(false).is_err());
            let shot = run(true).unwrap();
            assert!(shot.preview.is_some());
            assert_eq!(shot.saved.frame_ms, Some(12.5));
            assert!(run(true).is_err());
            assert_eq!(
                image::open(&shot.saved.path)
                    .unwrap()
                    .to_rgba8()
                    .get_pixel(2, 0)
                    .0,
                [230, 15, 1, 255]
            );
            std::fs::remove_file(shot.saved.path).unwrap();
        }
        std::fs::remove_dir(folder).unwrap();
    }
}

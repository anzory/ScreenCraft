//! Small persistent preferences (recording folder, last-used capture options).

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub recorder_always_on_top: bool,
    pub recorder_compact: bool,
    pub recorder_window: Option<RecorderPlacement>,
    pub recordings_dir: PathBuf,
    pub fps: u32,
    pub screenshot_hotkey: String,
    pub stream_profiles: Vec<screencraft_control::StreamProfile>,
    pub max_long_side: u32,
    pub system_audio: bool,
    pub microphone: bool,
    pub microphone_id: Option<String>,
    pub microphone_name: String,
    /// "display", "window", "area" or "camera" (a window or area pick does not survive a restart).
    pub mode: String,
    /// 9:16: the area picker keeps that shape, and a camera-only video is cut to it.
    pub vertical: bool,
    pub camera: bool,
    pub camera_id: Option<String>,
    pub camera_label: String,
    pub export_dir: Option<PathBuf>,
    /// Notify-only update check at startup (default on).
    pub update_check: Option<bool>,
    pub dismissed_update: Option<String>,
}

/// Global physical origin and logical client size. Keep the system frame out of the saved size.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct RecorderPlacement {
    pub x: i32,
    pub y: i32,
    pub width: f32,
    pub height: f32,
}

impl Default for Prefs {
    fn default() -> Self {
        let base = dirs::video_dir().or_else(dirs::home_dir).unwrap_or_else(|| PathBuf::from("."));
        Self {
            recorder_always_on_top: false,
            recorder_compact: true,
            recorder_window: None,
            recordings_dir: base.join("ScreenCraft"),
            fps: 30,
            stream_profiles: vec![Default::default()],
            screenshot_hotkey: if cfg!(target_os = "macos") { "Super+Shift+F8" } else { "Control+Shift+F8" }.into(),
            max_long_side: 2560,
            system_audio: true,
            microphone: true,
            microphone_id: None,
            microphone_name: String::new(),
            mode: "display".into(),
            vertical: false,
            camera: false,
            camera_id: None,
            camera_label: String::new(),
            export_dir: None,
            update_check: None,
            dismissed_update: None,
        }
    }
}

fn path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("ScreenCraft").join("settings.json"))
}

impl Prefs {
    // Keep consent separate so a stale settings save from another window cannot restore it.
    pub fn mcp_allowed() -> bool {
        path().is_some_and(|p| p.with_file_name("allow-mcp-recording").is_file())
    }

    pub fn set_mcp_allowed(enabled: bool) -> std::io::Result<()> {
        let settings = path().ok_or_else(|| std::io::Error::other("No settings directory"))?;
        let flag = settings.with_file_name("allow-mcp-recording");
        if enabled {
            std::fs::create_dir_all(settings.parent().expect("settings directory"))?;
            std::fs::write(flag, b"")
        } else {
            match std::fs::remove_file(flag) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                result => result,
            }
        }
    }

    pub fn load() -> Self {
        let mut p: Self = path()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        if p.stream_profiles.is_empty() {
            p.stream_profiles.push(Default::default());
        }
        // Handy for tests and demos: point the library somewhere else without touching settings.
        if let Some(dir) = std::env::var_os("SCREENCRAFT_RECORDINGS_DIR") {
            p.recordings_dir = dir.into();
        }
        p
    }

    pub fn save(&self) {
        if let Some(p) = path() {
            if let Some(dir) = p.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Ok(json) = serde_json::to_vec_pretty(self) {
                let _ = std::fs::write(p, json);
            }
        }
    }
}

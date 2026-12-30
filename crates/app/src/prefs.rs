//! Small persistent preferences (recording folder, last-used capture options).

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    #[cfg(windows)]
    pub tray: TrayPrefs,
    pub recorder_always_on_top: bool,
    pub recorder_compact: bool,
    pub recorder_window: Option<RecorderPlacement>,
    pub recordings_dir: PathBuf,
    pub fps: u32,
    pub screenshot_hotkey: String,
    pub stream_profiles: Vec<screencraft_control::StreamProfile>,
    pub max_long_side: u32,
    pub system_audio: bool,
    /// Application-only mode never enables the legacy all-apps preference.
    #[cfg(windows)]
    pub application_audio: bool,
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

#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TrayPrefs {
    pub minimize: bool,
    pub close: bool,
    pub start_hidden: bool,
    pub after_editor: bool,
    pub single_instance: bool,
}

#[cfg(windows)]
impl Default for TrayPrefs {
    fn default() -> Self {
        Self {
            minimize: true,
            close: false,
            start_hidden: false,
            after_editor: false,
            single_instance: true,
        }
    }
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
            #[cfg(windows)]
            tray: TrayPrefs::default(),
            recorder_always_on_top: false,
            recorder_compact: true,
            recorder_window: None,
            recordings_dir: base.join("ScreenCraft"),
            fps: 30,
            stream_profiles: vec![Default::default()],
            screenshot_hotkey: if cfg!(target_os = "macos") { "Super+Shift+F8" } else { "Control+Shift+F8" }.into(),
            max_long_side: 2560,
            system_audio: true,
            #[cfg(windows)]
            application_audio: false,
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
    // Synthetic UI clicks can reach Prefs::save. Unit tests must not load or
    // overwrite the operator's settings or recording consent.
    if cfg!(test) { return None; }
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

    #[cfg(not(windows))]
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

#[cfg(windows)]
impl Prefs {
    pub fn save(&self) {
        if let Some(p) = path() {
            let _ = self.write_windows_settings(&p, None);
        }
    }

    pub fn save_tray(&mut self, requested: TrayPrefs) -> std::io::Result<()> {
        let p = path().ok_or_else(|| std::io::Error::other("No settings directory"))?;
        self.tray = self.write_windows_settings(&p, Some(requested))?;
        Ok(())
    }

    fn write_windows_settings(
        &self,
        p: &std::path::Path,
        requested: Option<TrayPrefs>,
    ) -> std::io::Result<TrayPrefs> {
        use std::{fs, io};
        fs::create_dir_all(p.parent().expect("settings directory"))?;
        // A second instance can save on exit while the first is changing a checkbox.
        // Serialize the read/merge/write without blocking the UI on another process.
        let lock = fs::File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(p.with_extension("lock"))?;
        lock.try_lock().map_err(io::Error::from)?;
        let latest = match fs::read(p) {
            Ok(data) => serde_json::from_slice(&data).unwrap_or_else(|_| self.clone()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => self.clone(),
            Err(e) => return Err(e),
        };
        let settings = self.for_save(latest, requested);
        let temp = p.with_extension("json.tmp");
        fs::write(&temp, serde_json::to_vec_pretty(&settings)?)?;
        fs::rename(temp, p)?;
        Ok(settings.tray)
    }

    fn for_save(&self, mut latest: Self, requested: Option<TrayPrefs>) -> Self {
        let Some(new) = requested else {
            // A routine save must preserve tray changes made by a different instance.
            return Self { tray: latest.tray, ..self.clone() };
        };
        let old = self.tray;
        let tray = &mut latest.tray;
        for (saved, before, after) in [
            (&mut tray.minimize, old.minimize, new.minimize),
            (&mut tray.close, old.close, new.close),
            (&mut tray.start_hidden, old.start_hidden, new.start_hidden),
            (&mut tray.after_editor, old.after_editor, new.after_editor),
            (&mut tray.single_instance, old.single_instance, new.single_instance),
        ] {
            if before != after {
                *saved = after;
            }
        }
        latest
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn tray_defaults_upgrade_legacy_and_partial_settings_without_startup_consent() {
        let legacy: Prefs = serde_json::from_str(r#"{"fps":60}"#).unwrap();
        assert_eq!(legacy.fps, 60);
        assert!(legacy.tray.minimize && legacy.tray.single_instance);
        assert!(!legacy.tray.close && !legacy.tray.start_hidden && !legacy.tray.after_editor);
        let partial: Prefs = serde_json::from_str(r#"{"tray":{"close":true,"startup":true}}"#).unwrap();
        assert_eq!(partial.tray, TrayPrefs { close: true, ..legacy.tray });
        assert!(serde_json::to_value(partial.tray).unwrap().get("startup").is_none());
    }

    #[test]
    fn tray_edits_survive_stale_saves_and_merge_only_explicit_changes() {
        let stale = Prefs::default();
        let mut latest = stale.clone();
        latest.tray.single_instance = false;
        latest.tray.start_hidden = true;
        latest.fps = 60;
        assert_eq!(stale.for_save(latest.clone(), None).tray, latest.tray);
        let requested = TrayPrefs { close: true, minimize: false, after_editor: true, ..stale.tray };
        let merged = stale.for_save(latest, Some(requested));
        assert_eq!(merged.fps, 60);
        assert_eq!(merged.tray, TrayPrefs { single_instance: false, start_hidden: true, ..requested });
    }
}

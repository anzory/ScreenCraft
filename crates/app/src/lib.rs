//! ScreenCraft application: egui / wgpu UI over the capture, render and encode engines.

pub mod app;
pub mod area;
pub mod compressor;
mod control_area;
mod control_preview;
mod stills;
mod streaming;
mod overlay;
mod marker_export;
#[cfg(all(test, any(windows, target_os = "macos")))]
#[path = "../../engine/tests/common/mod.rs"]
mod synthetic;
pub mod editor;
pub mod headless;
mod guided_export;
pub mod icons;
pub mod imgdata;
pub mod kit;
pub mod live;
pub mod music;
pub mod permissions;
pub mod prefs;
pub mod recorder;
mod recording_sessions;
pub mod srt;
pub mod whisper;
pub mod theme;
pub mod updates;

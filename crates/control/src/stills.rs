use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum StillFormat {
    #[default]
    Png,
    Webp,
}

#[derive(Default, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ScreenshotParams {
    /// Optional base name, without an extension or directories.
    pub filename: Option<String>,
    #[serde(default)]
    pub format: StillFormat,
    /// Also return a small JPEG to the caller.
    #[serde(default)]
    pub return_preview: bool,
    /// Draw the current pointer on Windows screen captures.
    #[serde(default)]
    pub include_cursor: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct SavedStill {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    /// Time of the source frame, relative to the recording. Absent for idle capture.
    pub frame_ms: Option<f64>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ScreenshotResult {
    pub saved: SavedStill,
    pub preview: Option<super::CapturePreview>,
}

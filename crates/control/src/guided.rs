use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct GuidedExportParams {
    /// Absolute path of an open saved .screencraft package. Omit if exactly one project is open.
    #[cfg_attr(feature = "schemars", schemars(length(min = 1, max = 4096)))]
    pub source_project: Option<String>,
    /// New directory beside the source package. Use letters, digits, hyphens or underscores.
    #[cfg_attr(feature = "schemars", schemars(length(min = 1, max = 64)))]
    pub output_name: String,
    #[cfg_attr(feature = "schemars", schemars(length(min = 1, max = 4)))]
    pub variants: Vec<GuidedVariant>,
    /// Shorter output side in pixels. Defaults to 720.
    #[cfg_attr(feature = "schemars", schemars(range(min = 360, max = 1080)))]
    pub resolution: Option<u32>,
    /// Output frames per second. Defaults to 30.
    #[cfg_attr(feature = "schemars", schemars(range(min = 24, max = 60)))]
    pub fps: Option<u32>,
}

#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct GuidedVariant {
    /// Unique language tag such as en, ru, or pt-BR.
    #[cfg_attr(feature = "schemars", schemars(length(min = 2, max = 24)))]
    pub locale: String,
    /// Holds ordered strictly by source time. Each hold has one or more successive cards.
    #[cfg_attr(feature = "schemars", schemars(length(min = 1, max = 32)))]
    pub cues: Vec<GuidedCue>,
    pub cover: GuidedCover,
}

#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct GuidedCue {
    /// Timestamp in milliseconds in the original screen recording.
    #[cfg_attr(feature = "schemars", schemars(range(min = 0, max = 900_000)))]
    pub source_ms: u32,
    /// Original playback resumes here after the last card. Defaults to source_ms.
    #[cfg_attr(feature = "schemars", schemars(range(min = 0, max = 900_000)))]
    pub resume_ms: Option<u32>,
    pub anchor: GuidedAnchor,
    #[cfg_attr(feature = "schemars", schemars(length(min = 1, max = 4)))]
    pub cards: Vec<GuidedCard>,
}

#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct GuidedAnchor {
    /// Horizontal fraction of the original recording, measured from its left edge.
    #[cfg_attr(feature = "schemars", schemars(range(min = 0.0, max = 1.0)))]
    pub x: f64,
    /// Vertical fraction of the original recording, measured from its top edge.
    #[cfg_attr(feature = "schemars", schemars(range(min = 0.0, max = 1.0)))]
    pub y: f64,
}

#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct GuidedCard {
    #[cfg_attr(feature = "schemars", schemars(length(min = 1, max = 160)))]
    pub text: String,
    /// Optional shortcut or key label displayed on its own keycap.
    #[cfg_attr(feature = "schemars", schemars(length(min = 1, max = 24)))]
    pub key: Option<String>,
    /// How long this card stays visible while playback is held.
    #[cfg_attr(feature = "schemars", schemars(range(min = 250, max = 30_000)))]
    pub hold_ms: u32,
}

#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct GuidedCover {
    /// Zero-based index of the cue whose rendered frame is used for the cover.
    #[cfg_attr(feature = "schemars", schemars(range(min = 0, max = 31)))]
    pub cue_index: usize,
    /// Zero-based index of the card shown in the cover.
    #[cfg_attr(feature = "schemars", schemars(range(min = 0, max = 3)))]
    pub card_index: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct GuidedExportResult {
    pub source_project: String,
    pub output_directory: String,
    pub variants: Vec<GuidedVariantResult>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct GuidedVariantResult {
    pub locale: String,
    pub project_path: String,
    pub video_path: String,
    pub cover_path: String,
    pub cover_frame: usize,
    pub duration_ms: u64,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

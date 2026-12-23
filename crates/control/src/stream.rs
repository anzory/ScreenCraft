use serde::{Deserialize, Serialize};

pub const STREAM_TOOLS: [&str; 7] = [
    "list_stream_profiles",
    "get_stream_setup",
    "start_stream",
    "get_stream_status",
    "stop_stream",
    "get_stream_preview",
    "set_stream_audio",
];

#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum StreamMode {
    Webrtc,
    Mjpeg,
    Rtmps,
    Rtmp,
    Srt,
    VirtualCamera,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct StreamProfile {
    pub name: String,
    pub mode: StreamMode,
    pub max_side: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub reconnect: bool,
    pub cursor: bool,
    pub clicks: bool,
    pub camera_bubble: bool,
    #[serde(deserialize_with = "read_encoder")]
    pub encoder: String,
}

// Migrate old PyAV profiles. No vendor-specific encoder is launched by the native publisher.
fn read_encoder<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let name = String::deserialize(d)?;
    Ok(match name.as_str() {
        "libx264" | "h264_nvenc" | "h264_qsv" | "h264_amf" | "h264_videotoolbox" => "system".into(),
        _ => name,
    })
}

impl Default for StreamProfile {
    fn default() -> Self {
        Self {
            name: "Local".into(),
            mode: StreamMode::Webrtc,
            max_side: 1280,
            fps: 30,
            bitrate_kbps: 4000,
            reconnect: true,
            cursor: false,
            clicks: false,
            camera_bubble: false,
            encoder: "system".into(),
        }
    }
}
impl StreamProfile {
    pub fn validate(&self) -> Result<(), String> {
        if self.name.trim().is_empty()
            || self.name.len() > 80
            || self
                .name
                .chars()
                .any(|c| !c.is_alphanumeric() && !matches!(c, ' ' | '_' | '-'))
        {
            return Err(
                "Choose a short profile name containing letters, digits, spaces or hyphens".into(),
            );
        }
        if !(2..=3840).contains(&self.max_side)
            || !(1..=60).contains(&self.fps)
            || !(100..=50000).contains(&self.bitrate_kbps)
            || self.encoder != "system"
        {
            return Err("Invalid stream size, frame rate, bitrate or encoder".into());
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct StartStream {
    pub profile: String,
    /// When idle, also record a local project. Existing recordings always continue.
    #[serde(default)]
    pub record_locally: bool,
}
#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct StreamId {
    pub stream_id: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct StreamAudio {
    pub stream_id: String,
    /// Output gain, 0 to mute or 100 for unity. Cannot enable an uncaptured input.
    pub microphone_percent: u8,
    pub system_percent: u8,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct StreamSetup {
    pub profiles: Vec<StreamProfile>,
    pub selected: StreamProfile,
    pub agent_allowed: bool,
    pub runtime_available: bool,
    pub capture: crate::CaptureSetup,
}

#[derive(Default, Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct StreamStatus {
    pub state: String,
    pub stream_id: Option<String>,
    pub profile: Option<String>,
    pub recording_id: Option<String>,
    pub duration_ms: u64,
    pub frames: u64,
    pub dropped_frames: u64,
    pub bitrate_kbps: u64,
    pub microphone_percent: u8,
    pub system_percent: u8,
    pub error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_profiles_are_accepted() {
        let valid: StartStream = serde_json::from_str(r#"{"profile":"Local"}"#).unwrap();
        assert!(!valid.record_locally);
        assert!(
            serde_json::from_str::<StartStream>(r#"{"profile":"Local","url":"rtmp://other"}"#)
                .is_err()
        );
        assert!(StreamProfile::default().validate().is_ok());
        let migrated: StreamProfile = serde_json::from_str(r#"{"encoder":"h264_nvenc"}"#).unwrap();
        assert_eq!(migrated.encoder, "system");
        assert!(StreamProfile {
            name: "../x".into(),
            ..Default::default()
        }
        .validate()
        .is_err());
    }
}

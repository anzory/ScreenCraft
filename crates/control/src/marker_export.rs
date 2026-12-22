use crate::StillFormat;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Default, Deserialize, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ExportMarkerParams {
    /// Path of an open saved .screencraft package. Omit if exactly one project is open.
    pub project_path: Option<String>,
    /// Time relative to each recording marker, in milliseconds. Negative values select earlier frames.
    #[serde(default)]
    pub offset_ms: i64,
    #[serde(default)]
    pub format: StillFormat,
    /// Zero-based indices in the saved marker list. Omit to export every marker.
    pub marker_indices: Option<Vec<usize>>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct MarkerExportResult {
    pub directory: PathBuf,
    pub count: usize,
    pub manifest_path: PathBuf,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn marker_export_defaults_and_selection() {
        let defaults: ExportMarkerParams = serde_json::from_value(json!({})).unwrap();
        assert!(defaults.project_path.is_none());
        assert_eq!(defaults.offset_ms, 0);
        assert!(matches!(defaults.format, StillFormat::Png));
        assert!(defaults.marker_indices.is_none());
        let selected: ExportMarkerParams = serde_json::from_value(json!({
            "offset_ms": -150,
            "format": "webp",
            "marker_indices": [0, 3],
        }))
        .unwrap();
        assert_eq!(selected.offset_ms, -150);
        assert!(matches!(selected.format, StillFormat::Webp));
        assert_eq!(selected.marker_indices.unwrap(), vec![0, 3]);
        assert!(
            serde_json::from_value::<ExportMarkerParams>(json!({"marker_indices": [-1]})).is_err()
        );
        assert!(
            serde_json::from_value::<ExportMarkerParams>(json!({"screen_path": "other.mp4"}))
                .is_err()
        );
    }
}

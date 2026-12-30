//! Export original capture frames at saved recording markers.

use screencraft_control::{ExportMarkerParams, MarkerExportResult, StillFormat};
use screencraft_core::project::Project;
use screencraft_encode::color::{default_threads, i420_to_rgba};
use screencraft_engine::VideoSource;
use serde::Serialize;
use std::{
    collections::HashSet,
    fs,
    io::{BufWriter, Write},
    path::{Component, Path, PathBuf},
};

#[derive(Serialize)]
struct Manifest {
    source_project: PathBuf,
    offset_ms: i64,
    format: StillFormat,
    screenshots: Vec<ManifestEntry>,
}

#[derive(Serialize)]
struct ManifestEntry {
    marker_index: usize,
    label: String,
    marker_timestamp_ms: u64,
    requested_timestamp_ms: f64,
    target_timestamp_ms: f64,
    frame_index: usize,
    frame_timestamp_ms: f64,
    width: u32,
    height: u32,
    /// Path relative to the manifest directory.
    path: String,
}

/// Keep track only of the files created by this export, so failed exports leave no partial results.
struct OutputDirectory {
    path: PathBuf,
    created: Vec<PathBuf>,
    finished: bool,
}

impl OutputDirectory {
    fn create(parent: &Path) -> Result<Self, String> {
        let path = parent.join(format!("Screenshots-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path)
            .map_err(|e| format!("Cannot create screenshot directory {}: {e}", path.display()))?;
        Ok(Self {
            path,
            created: Vec::new(),
            finished: false,
        })
    }

    fn create_file(&mut self, filename: &str) -> Result<fs::File, String> {
        let path = self.path.join(filename);
        let file = fs::File::create_new(&path)
            .map_err(|e| format!("Cannot create {}: {e}", path.display()))?;
        self.created.push(path);
        Ok(file)
    }
}

impl Drop for OutputDirectory {
    fn drop(&mut self) {
        if !self.finished {
            for path in &self.created {
                let _ = fs::remove_file(path);
            }
            let _ = fs::remove_dir(&self.path);
        }
    }
}

fn select_indices(count: usize, indices: Option<Vec<usize>>) -> Result<Vec<usize>, String> {
    let indices = indices.unwrap_or_else(|| (0..count).collect());
    if indices.is_empty() {
        return Err("Select at least one saved recording marker.".into());
    }
    let mut seen = HashSet::new();
    for &idx in &indices {
        if idx >= count {
            return Err(format!(
                "Marker index {idx} is out of range (there are {count} saved markers)."
            ));
        }
        if !seen.insert(idx) {
            return Err(format!("Marker index {idx} was selected more than once."));
        }
    }
    Ok(indices)
}

fn safe_filename(index: usize, label: &str, extension: &str) -> String {
    // A numeric prefix keeps names distinct and avoids Windows reserved device names.
    let mut safe = String::new();
    for ch in label.chars().take(48) {
        if ch.is_alphanumeric() {
            safe.push(ch);
        } else if !safe.is_empty() && !safe.ends_with('-') {
            safe.push('-');
        }
    }
    let safe = safe.trim_end_matches('-');
    let safe = if safe.is_empty() { "marker" } else { safe };
    format!("{:04}-{safe}.{extension}", index + 1)
}

fn package_file(root: &Path, name: &str) -> Result<PathBuf, String> {
    let relative = Path::new(name);
    if name.is_empty()
        || !relative.components().all(|component| match component {
            Component::Normal(value) => {
                let value = value.to_string_lossy();
                !value.contains([':', '\\']) && !value.ends_with(['.', ' '])
            }
            _ => false,
        })
    {
        return Err(format!("Invalid saved package file path: {name}"));
    }
    let file = root
        .join(relative)
        .canonicalize()
        .map_err(|e| format!("Cannot read saved package file {name}: {e}"))?;
    if !file.starts_with(root) || !file.is_file() {
        return Err(format!(
            "Saved package file {name} must be a file inside the package."
        ));
    }
    Ok(file)
}

pub(crate) fn export(
    source: &Path,
    params: ExportMarkerParams,
    running: impl Fn() -> bool,
) -> Result<MarkerExportResult, String> {
    let check_running = || {
        if running() {
            Ok(())
        } else {
            Err("Marker screenshot export cancelled.".to_string())
        }
    };
    check_running()?;
    let source = source
        .canonicalize()
        .map_err(|e| format!("Cannot open the saved package directory: {e}"))?;
    let project_path = package_file(&source, "project.json")?;
    let project: Project = serde_json::from_slice(
        &fs::read(project_path).map_err(|e| format!("Cannot read saved project: {e}"))?,
    )
    .map_err(|e| format!("Invalid saved project: {e}"))?;
    let indices = select_indices(project.markers.len(), params.marker_indices)?;
    let screen = package_file(&source, &project.media.screen)?;
    let mut video = VideoSource::open(&screen)?;
    if video.frame_count == 0 {
        return Err("The saved recording contains no video frames.".into());
    }
    let first_ms = video.pts_ms(0);
    let last_ms = video.pts_ms(video.frame_count - 1);
    if !first_ms.is_finite() || !last_ms.is_finite() || first_ms > last_ms {
        return Err("The saved recording has invalid frame timestamps.".into());
    }
    let (extension, format) = match params.format {
        StillFormat::Png => ("png", image::ImageFormat::Png),
        StillFormat::Webp => ("webp", image::ImageFormat::WebP),
    };
    check_running()?;
    let parent = source
        .parent()
        .ok_or("Cannot find the directory containing the saved package.")?;
    let mut output = OutputDirectory::create(parent)?;
    let count = indices.len();
    let mut manifest = Manifest {
        source_project: source,
        offset_ms: params.offset_ms,
        format: params.format,
        screenshots: Vec::with_capacity(count),
    };
    for index in indices {
        check_running()?;
        let marker = &project.markers[index];
        let requested_ms = (i128::from(marker.timestamp_ms) + i128::from(params.offset_ms)) as f64;
        let target_ms = requested_ms.clamp(first_ms, last_ms);
        let target_index = if target_ms >= last_ms {
            video.frame_count - 1
        } else {
            video.index_at(target_ms)
        };
        let (actual_index, frame) = video.frame_with_index(target_index)?;
        check_running()?;
        let size = (frame.width as usize)
            .checked_mul(frame.height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or("The decoded video frame is too large.")?;
        let mut rgba = vec![0u8; size];
        i420_to_rgba(&frame, &mut rgba, default_threads());
        let filename = safe_filename(index, &marker.label, extension);
        let mut writer = BufWriter::new(output.create_file(&filename)?);
        image::write_buffer_with_format(
            &mut writer,
            &rgba,
            frame.width,
            frame.height,
            image::ColorType::Rgba8,
            format,
        )
        .map_err(|e| format!("Cannot save screenshot {filename}: {e}"))?;
        writer
            .flush()
            .map_err(|e| format!("Cannot save screenshot {filename}: {e}"))?;
        manifest.screenshots.push(ManifestEntry {
            marker_index: index,
            label: marker.label.clone(),
            marker_timestamp_ms: marker.timestamp_ms,
            requested_timestamp_ms: requested_ms,
            target_timestamp_ms: target_ms,
            frame_index: actual_index,
            frame_timestamp_ms: video.pts_ms(actual_index),
            width: frame.width,
            height: frame.height,
            path: filename,
        });
    }
    check_running()?;
    let mut manifest_file = output.create_file("manifest.json")?;
    serde_json::to_writer_pretty(&mut manifest_file, &manifest)
        .map_err(|e| format!("Cannot write screenshot manifest: {e}"))?;
    drop(manifest_file);
    check_running()?;
    output.finished = true;
    Ok(MarkerExportResult {
        directory: output.path.clone(),
        count,
        manifest_path: output.path.join("manifest.json"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn saved_markers_export_real_moving_video_and_offsets() {
        use screencraft_engine::{Package, RecordOptions, Recording};
        use std::{
            sync::{atomic::AtomicBool, Arc},
            time::Duration,
        };
        let dir = std::env::temp_dir().join(format!("marker-test-{}", uuid::Uuid::new_v4()));
        let package = Package::open(dir.join("Source.screencraft"));
        let mut rec = Recording::start_with(
            RecordOptions {
                target: screencraft_capture::Target::Display(None),
                fps: 30,
                max_long_side: None,
                device_audio: screencraft_engine::DeviceAudio::Off,
                microphone: false,
                microphone_id: None,
                output: package.clone(),
                camera: None,
                bitrate_kbps: Some(4000),
                hardware: screencraft_encode::HwPreference::Software,
            },
            Box::new(crate::synthetic::Synthetic {
                stop: Arc::new(AtomicBool::new(false)),
                thread: None,
            }),
        )
        .unwrap();
        let live = rec.latest_frame().unwrap();
        assert_eq!((live.frame.width, live.frame.height), (320, 180));
        rec.add_marker("before".to_owned()).unwrap();
        std::thread::sleep(Duration::from_millis(450));
        rec.add_marker("after".to_owned()).unwrap();
        std::thread::sleep(Duration::from_millis(180));
        rec.stop().unwrap();
        let original = fs::read(package.project_path()).unwrap();
        let result = export(&package.dir, Default::default(), || true).unwrap();
        assert_eq!(result.count, 2);
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(result.manifest_path).unwrap()).unwrap();
        let entries = manifest["screenshots"].as_array().unwrap();
        assert!(entries[0]["frame_index"].as_u64() < entries[1]["frame_index"].as_u64());
        let x = |n: usize| {
            let frame = image::open(result.directory.join(entries[n]["path"].as_str().unwrap()))
                .unwrap()
                .to_rgb8();
            (0..320).find(|&x| frame.get_pixel(x, 90)[0] > 150).unwrap()
        };
        assert!(x(0) < x(1));
        let result = export(
            &package.dir,
            ExportMarkerParams {
                marker_indices: Some(vec![1]),
                offset_ms: -5000,
                format: StillFormat::Webp,
                ..Default::default()
            },
            || true,
        )
        .unwrap();
        assert_eq!(result.count, 1);
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(result.manifest_path).unwrap()).unwrap();
        assert_eq!(manifest["screenshots"][0]["frame_index"], 0);
        assert!(result.directory.join("0002-after.webp").is_file());
        assert_eq!(original, fs::read(package.project_path()).unwrap());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn defaults_to_all_markers_and_validates_explicit_selection() {
        assert_eq!(select_indices(3, None).unwrap(), vec![0, 1, 2]);
        assert_eq!(select_indices(3, Some(vec![2, 0])).unwrap(), vec![2, 0]);
        assert!(select_indices(0, None).is_err());
        assert!(select_indices(3, Some(vec![])).is_err());
        assert!(select_indices(3, Some(vec![3])).is_err());
        assert!(select_indices(3, Some(vec![0, 0])).is_err());
    }

    #[test]
    fn labels_are_safe_unique_filename_components() {
        assert_eq!(
            safe_filename(0, "../CON: \\ menu?", "png"),
            "0001-CON-menu.png"
        );
        assert_eq!(
            safe_filename(1, "Меню настройки", "webp"),
            "0002-Меню-настройки.webp"
        );
        assert_eq!(safe_filename(2, "...", "png"), "0003-marker.png");
    }

    #[test]
    fn a_failed_export_cleans_up_its_files_and_rejects_traversal() {
        let mut output = OutputDirectory::create(&std::env::temp_dir()).unwrap();
        let path = output.path.clone();
        let file = output.create_file("screen.mp4").unwrap();
        drop(file);
        let root = path.canonicalize().unwrap();
        assert_eq!(
            package_file(&root, "screen.mp4").unwrap(),
            root.join("screen.mp4")
        );
        assert!(package_file(&root, "../screen.mp4").is_err());
        assert!(package_file(&root, "C:/screen.mp4").is_err());
        assert!(package_file(&root, "screen.mp4:other").is_err());
        assert!(package_file(&root, "").is_err());
        assert!(output.create_file("screen.mp4").is_err());
        drop(output);
        assert!(!path.exists());
    }
}

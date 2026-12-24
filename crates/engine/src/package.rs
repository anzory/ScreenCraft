//! A `.screencraft` package: a folder holding `screen.mp4`, `input.json` and `project.json`.

use screencraft_core::input::InputLog;
use screencraft_core::project::{Project, PROJECT_VERSION};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

/// Exact bytes seen by this editor, including fields omitted by serde defaults.
/// A package may move (rename) without invalidating the revision.
pub struct ProjectRevision(Vec<u8>);

fn check_version(project: &Project) -> Result<(), String> {
    if project.version != PROJECT_VERSION {
        return Err(format!(
            "Unsupported project version '{}' (expected {PROJECT_VERSION}). Open it in the version that created it. The original was not changed.",
            project.version
        ));
    }
    Ok(())
}

fn editable(bytes: &[u8]) -> Result<Project, String> {
    // Forks can share the same version string while extending nested records.
    // Check serde's actual field consumption, including items inside arrays.
    let mut unknown = None;
    let mut decoder = serde_json::Deserializer::from_slice(bytes);
    let project: Project = serde_ignored::deserialize(&mut decoder, |path| {
        unknown.get_or_insert_with(|| path.to_string());
    }).map_err(|e| format!("Invalid project: {e}"))?;
    decoder.end().map_err(|e| format!("Invalid project: {e}"))?;
    if let Some(field) = unknown {
        return Err(format!(
            "Cannot edit this project without losing unsupported data at '{field}'. Open it in the app that created it. The original was not changed."
        ));
    }
    // Older documents omit slices. The editor reconstructs a single full-length
    // slice on open, but must never persist an accidentally emptied timeline.
    validate_project(&project, true)?;
    Ok(project)
}

fn validate_project(project: &Project, allow_legacy: bool) -> Result<(), String> {
    check_version(project)?;
    let duration = project.media.duration_ms;
    if !duration.is_finite() || duration <= 0.0 {
        return Err("Missing or invalid recording duration.".into());
    }
    if !allow_legacy && project.scene.slices.is_empty() {
        return Err("Cannot save an empty timeline. Restore a clip first.".into());
    }
    for slice in &project.scene.slices {
        // A hold's synthetic end encodes playback duration, not a second source frame.
        if !slice.source_start_ms.is_finite() || !slice.source_end_ms.is_finite()
            || slice.source_start_ms < 0.0 || slice.source_end_ms <= slice.source_start_ms
            || !slice.time_scale.is_finite() || slice.time_scale <= 0.0
            || (!slice.freeze && slice.source_end_ms > duration + 0.001)
            || (slice.freeze && !(0.0..=duration).contains(&slice.freeze_source_ms.unwrap_or(slice.source_start_ms)))
        {
            return Err(format!("Clip '{}' has an invalid source range or speed.", slice.id));
        }
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct Package {
    pub dir: PathBuf,
}

impl Package {
    pub fn open(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// Folder for a new recording inside `root`, named from the current time.
    pub fn create_in(root: &Path, stamp: &str) -> std::io::Result<Self> {
        let mut dir = root.join(format!("Recording {stamp}.screencraft"));
        let mut n = 2;
        while dir.exists() {
            dir = root.join(format!("Recording {stamp} {n}.screencraft"));
            n += 1;
        }
        std::fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    pub fn project_path(&self) -> PathBuf {
        self.dir.join("project.json")
    }

    /// Permissive read for metadata, never a basis for editing or copying a project.
    pub fn load_project(&self) -> Result<Project, String> {
        let bytes = std::fs::read(self.project_path()).map_err(|e| format!("cannot read project: {e}"))?;
        serde_json::from_slice(&bytes).map_err(|e| format!("invalid project: {e}"))
    }

    pub fn load_for_edit(&self) -> Result<(Project, ProjectRevision), String> {
        let bytes = std::fs::read(self.project_path()).map_err(|e| format!("Cannot read project: {e}"))?;
        Ok((editable(&bytes)?, ProjectRevision(bytes)))
    }

    /// For recorders and generators. An existing document must still be compatible.
    pub fn save_project(&self, project: &Project) -> Result<(), String> {
        self.write_project(project, None).map(|_| ())
    }

    pub fn save_revision(&self, project: &Project, revision: &mut ProjectRevision) -> Result<(), String> {
        revision.0 = self.write_project(project, Some(&revision.0))?;
        Ok(())
    }

    fn write_project(&self, project: &Project, expected: Option<&[u8]>) -> Result<Vec<u8>, String> {
        validate_project(project, false)?;
        let json = serde_json::to_vec_pretty(project).map_err(|e| e.to_string())?;
        let path = self.project_path();
        let tmp = self.dir.join("project.json.tmp");
        // Exclusive creation serializes writers from this app. Never truncate another
        // writer's temporary file, including a recovery file left by an interrupted save.
        let mut file = std::fs::File::create_new(&tmp).map_err(|e| {
            if e.kind() == ErrorKind::AlreadyExists {
                "Another save or recovery file exists (project.json.tmp). Check it before retrying.".to_owned()
            } else {
                format!("Cannot create temporary project file: {e}")
            }
        })?;
        let result = (|| {
            file.write_all(&json).and_then(|_| file.sync_all()).map_err(|e| format!("Cannot write project: {e}"))?;
            drop(file);
            match std::fs::read(&path) {
                Ok(bytes) => match expected {
                    Some(previous) if previous != bytes => {
                        return Err("Project changed on disk. Reopen it before saving. Your edits are still in this window.".to_owned());
                    }
                    Some(_) => {}
                    None => { editable(&bytes)?; }
                },
                Err(e) if e.kind() == ErrorKind::NotFound && expected.is_none() => {}
                Err(e) => return Err(format!("Cannot verify the original project: {e}")),
            }
            std::fs::rename(&tmp, &path).map_err(|e| format!("Cannot replace project: {e}"))
        })();
        if let Err(e) = result {
            let _ = std::fs::remove_file(tmp);
            return Err(e);
        }
        Ok(json)
    }

    pub fn load_input(&self, project: &Project) -> InputLog {
        let mut log: InputLog = std::fs::read(self.dir.join(&project.media.input))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        log.refine_carets();
        log
    }

    pub fn screen_path(&self, project: &Project) -> PathBuf {
        self.dir.join(&project.media.screen)
    }
}

/// Recordings in `root`, newest first: (package, modified seconds since epoch).
pub fn list_packages(root: &Path) -> Vec<(Package, u64)> {
    let mut out: Vec<(Package, u64)> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().map(|x| x == "screencraft").unwrap_or(false) && e.path().join("project.json").exists())
        .map(|e| {
            let m = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            (Package::open(e.path()), m)
        })
        .collect();
    out.sort_by_key(|(_, m)| std::cmp::Reverse(*m));
    out
}

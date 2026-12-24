use rmcp::serde_json::{self, Value};
use std::env;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_BYTES: u64 = 64 * 1024;
const RETAIN: usize = 50;
const METADATA_KEYS: [&str; 6] = [
    "run_id",
    "scenario",
    "seconds",
    "started_at_ms",
    "finished_at_ms",
    "state",
];
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

pub(super) struct History {
    root: PathBuf,
}

impl History {
    pub(super) fn for_user() -> Result<Self, String> {
        #[cfg(windows)]
        let base = env::var_os("LOCALAPPDATA").map(PathBuf::from);
        #[cfg(not(windows))]
        let base = env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")));

        let base = base
            .filter(|path| path.is_absolute())
            .ok_or("Could not locate the user data directory")?;
        Ok(Self {
            root: base.join("ScreenCraft").join("bench-reports"),
        })
    }

    pub(super) fn save(&self, report: &Value) -> Result<(), String> {
        let id = report["run_id"].as_str().filter(|id| valid_id(id));
        let id = id
            .filter(|id| valid_report(report, id))
            .ok_or("Invalid terminal benchmark report")?;
        let data = serde_json::to_vec(report).map_err(|err| err.to_string())?;
        if data.len() as u64 > MAX_BYTES {
            return Err("Benchmark report exceeds 64 KiB".into());
        }

        self.check_root(true).map_err(|err| err.to_string())?;
        let (temp_path, mut temp) = loop {
            let nonce = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
            let path = self
                .root
                .join(format!(".{id}.{}.{nonce}.tmp", std::process::id()));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => break (path, file),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err.to_string()),
            }
        };
        let written = temp.write_all(&data).and_then(|()| temp.sync_all());
        drop(temp);
        // Linking publishes the complete file atomically and fails if its name exists.
        let published = written.and_then(|()| fs::hard_link(&temp_path, self.path(id)));
        let _ = fs::remove_file(&temp_path);
        published.map_err(|err| err.to_string())?;
        self.scan(true)
            .map_err(|err| format!("Benchmark report saved, but history cleanup failed: {err}"))?;
        Ok(())
    }

    pub(super) fn get(&self, id: &str) -> Result<Value, String> {
        if !valid_id(id) {
            return Err("Invalid benchmark run ID".into());
        }
        if self.check_root(false).map_err(|err| err.to_string())? {
            if let Ok(report) = self.read(id) {
                return Ok(report);
            }
        }
        Err("Benchmark report unavailable".into())
    }

    pub(super) fn list(&self, limit: usize) -> Result<Vec<Value>, String> {
        let mut summaries = self.scan(false).map_err(|err| err.to_string())?;
        summaries.truncate(limit);
        Ok(summaries)
    }

    fn path(&self, id: &str) -> PathBuf {
        self.root.join(format!("{id}.json"))
    }

    fn check_root(&self, create: bool) -> io::Result<bool> {
        let mut dirs: Vec<_> = self.root.ancestors().collect();
        dirs.reverse();
        for dir in dirs {
            if !dir.has_root() {
                continue;
            }
            let metadata = match fs::symlink_metadata(dir) {
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    if !create {
                        return Ok(false);
                    }
                    match fs::create_dir(dir) {
                        Ok(()) => (),
                        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => (),
                        Err(err) => return Err(err),
                    }
                    fs::symlink_metadata(dir)?
                }
                result => result?,
            };
            if is_link(&metadata) || !metadata.is_dir() {
                return Err(io::Error::other("Unsafe benchmark history directory"));
            }
        }
        Ok(true)
    }

    fn read(&self, id: &str) -> io::Result<Value> {
        let path = self.path(id);
        check_file(&fs::symlink_metadata(&path)?)?;
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
            options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        let file: File = options.open(path)?;
        check_file(&file.metadata()?)?;
        let mut data = Vec::new();
        file.take(MAX_BYTES + 1).read_to_end(&mut data)?;
        if data.len() as u64 > MAX_BYTES {
            return Err(io::Error::other("Benchmark report exceeds 64 KiB"));
        }
        let report = serde_json::from_slice(&data)?;
        if !valid_report(&report, id) {
            return Err(io::Error::other("Invalid terminal benchmark report"));
        }
        Ok(report)
    }

    fn scan(&self, prune: bool) -> io::Result<Vec<Value>> {
        let mut retained = Vec::new();
        if !self.check_root(false)? {
            return Ok(retained);
        }
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".json")) else {
                continue;
            };
            if !valid_id(id) {
                continue;
            }
            let Ok(report) = self.read(id) else {
                continue;
            };
            let summary = Value::Object(
                METADATA_KEYS
                    .into_iter()
                    .map(|key| (key.to_owned(), report[key].clone()))
                    .collect(),
            );
            let index = retained.partition_point(|other| sort_key(other) > sort_key(&summary));
            retained.insert(index, summary);
            if retained.len() > RETAIN {
                let oldest = retained.pop().expect("retention exceeded");
                if prune {
                    let id = oldest["run_id"].as_str().expect("validated run ID");
                    let path = self.path(id);
                    if self.read(id).is_ok() {
                        match fs::remove_file(path) {
                            Ok(()) => (),
                            Err(err) if err.kind() == io::ErrorKind::NotFound => (),
                            Err(err) => return Err(err),
                        }
                    }
                }
            }
        }
        Ok(retained)
    }
}

fn is_link(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    metadata.file_type().is_symlink()
}

fn check_file(metadata: &Metadata) -> io::Result<()> {
    if is_link(metadata) || !metadata.is_file() || metadata.len() > MAX_BYTES {
        return Err(io::Error::other("Unsafe benchmark history file"));
    }
    Ok(())
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn valid_report(report: &Value, id: &str) -> bool {
    report.as_object().is_some_and(|fields| {
        fields.get("run_id").and_then(Value::as_str) == Some(id)
            && matches!(report["scenario"].as_str(), Some("audio" | "audio_mjpeg"))
            && matches!(report["seconds"].as_u64(), Some(1..=60))
            && fields
                .get("started_at_ms")
                .and_then(Value::as_u64)
                .is_some()
            && fields
                .get("finished_at_ms")
                .and_then(Value::as_u64)
                .is_some()
            && matches!(
                fields.get("state").and_then(Value::as_str),
                Some("passed" | "failed" | "incomplete" | "stopped")
            )
            && fields
                .get("report")
                .is_some_and(|value| value.is_null() || value.is_object())
            && fields.get("error").is_none_or(Value::is_string)
    })
}

fn sort_key(summary: &Value) -> (u64, &str) {
    (
        summary["finished_at_ms"].as_u64().unwrap_or_default(),
        summary["run_id"].as_str().unwrap_or_default(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::serde_json::json;

    struct TestHistory(History);

    impl TestHistory {
        fn new() -> Self {
            let base = env::temp_dir().canonicalize().unwrap();
            loop {
                let nonce = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
                let root = base.join(format!(
                    "screencraft-history-{}-{nonce}",
                    std::process::id()
                ));
                match fs::create_dir(&root) {
                    Ok(()) => return Self(History { root }),
                    Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(err) => panic!("{err}"),
                }
            }
        }
    }

    impl Drop for TestHistory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0.root);
        }
    }

    fn report(index: u64) -> Value {
        json!({
            "run_id": format!("{index:032x}"),
            "scenario": "audio",
            "seconds": 1,
            "started_at_ms": index,
            "finished_at_ms": index + 1,
            "state": "failed",
            "report": {"result": "synthetic"},
            "error": "synthetic test failure",
        })
    }

    #[test]
    fn persists_full_reports_and_lists_only_metadata() {
        let dir = TestHistory::new();
        let report = report(1);
        let id = report["run_id"].as_str().unwrap();
        dir.0.save(&report).unwrap();
        let reopened = History {
            root: dir.0.root.clone(),
        };
        assert_eq!(reopened.get(id).unwrap(), report);
        let mut other = report.clone();
        other["state"] = json!("passed");
        assert!(reopened.save(&other).is_err());
        assert_eq!(reopened.get(id).unwrap(), report);
        let summaries = reopened.list(1).unwrap();
        let keys = summaries[0].as_object().unwrap();
        assert_eq!(keys.len(), METADATA_KEYS.len());
        assert!(METADATA_KEYS.iter().all(|key| keys.contains_key(*key)));
    }

    #[test]
    fn prunes_valid_reports_in_timestamp_order_and_keeps_other_files() {
        let dir = TestHistory::new();
        let foreign = dir.0.root.join("notes.json");
        let malformed = dir.0.path("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        fs::write(&foreign, b"{}").unwrap();
        fs::write(&malformed, b"{}").unwrap();
        // Write most files directly so the test needs only one durable publish.
        for index in (1..=RETAIN as u64).rev() {
            let report = report(index);
            let path = dir.0.path(report["run_id"].as_str().unwrap());
            fs::write(path, serde_json::to_vec(&report).unwrap()).unwrap();
        }
        let newest = report(RETAIN as u64 + 1);
        dir.0.save(&newest).unwrap();
        let summaries = dir.0.list(usize::MAX).unwrap();
        assert_eq!(summaries.len(), RETAIN);
        assert_eq!(summaries[0]["run_id"], newest["run_id"]);
        assert_eq!(summaries[RETAIN - 1]["run_id"], report(2)["run_id"]);
        assert!(!dir.0.path(report(1)["run_id"].as_str().unwrap()).exists());
        assert!(foreign.is_file());
        assert!(malformed.is_file());
    }

    #[test]
    fn rejects_invalid_ids_nonterminal_reports_and_oversized_files() {
        let dir = TestHistory::new();
        assert!(dir.0.get("../notes").is_err());
        assert!(dir.0.get("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA").is_err());
        let mut report = report(1);
        report["state"] = json!("running");
        assert!(dir.0.save(&report).is_err());
        report["state"] = json!("failed");
        report["error"] = json!("x".repeat(MAX_BYTES as usize));
        assert!(dir.0.save(&report).is_err());
        let id = report["run_id"].as_str().unwrap();
        fs::write(dir.0.path(id), serde_json::to_vec(&report).unwrap()).unwrap();
        assert!(dir.0.get(id).is_err());
        assert!(dir.0.list(10).unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn ignores_symlink_reports_and_rejects_symlink_directories() {
        use std::os::unix::fs::symlink;

        let dir = TestHistory::new();
        let report = report(1);
        let id = report["run_id"].as_str().unwrap();
        let foreign = dir.0.root.join("foreign");
        fs::write(&foreign, serde_json::to_vec(&report).unwrap()).unwrap();
        symlink(&foreign, dir.0.path(id)).unwrap();
        assert!(dir.0.get(id).is_err());
        assert!(dir.0.list(10).unwrap().is_empty());
        assert!(dir.0.save(&report).is_err());
        let link = dir.0.root.join("link");
        symlink(&dir.0.root, &link).unwrap();
        assert!(History { root: link }.list(10).is_err());
    }
}

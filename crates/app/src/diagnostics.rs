//! Local diagnostics for the Windows GUI only. Other binaries keep their own stdio.
use log::{Level, LevelFilter, Log, Metadata, Record};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{mpsc, OnceLock},
    time::Duration,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ};

const LOG: &str = "ScreenCraft.log";
const PREVIOUS: &str = "ScreenCraft.previous.log";
const MAX_BYTES: u64 = 1024 * 1024;
static LOGGER: OnceLock<GuiLog> = OnceLock::new();

enum Entry {
    Line(String),
    Flush(mpsc::SyncSender<()>),
}

struct GuiLog(mpsc::SyncSender<Entry>);

impl GuiLog {
    fn open(directory: PathBuf) -> io::Result<Self> {
        fs::create_dir_all(&directory)?;
        // Audio errors can arrive in bursts on a device callback. Never block that
        // callback on disk or let repeated errors allocate an unbounded queue.
        let (send, receive) = mpsc::sync_channel(128);
        std::thread::Builder::new()
            .name("diagnostics".into())
            .spawn(move || {
                for entry in receive {
                    match entry {
                        Entry::Line(line) => {
                            // Diagnostics are best effort, including on full or read-only disks.
                            let _ = append(&directory, &line);
                        }
                        Entry::Flush(done) => {
                            let _ = done.send(());
                        }
                    }
                }
            })?;
        Ok(Self(send))
    }
}

impl Log for GuiLog {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        // Only explicitly selected events are safe to persist. Third-party logs
        // and raw stderr can contain paths, window titles, URLs or stream keys.
        metadata.target() == "screencraft" && metadata.level() <= Level::Info
    }

    fn log(&self, record: &Record<'_>) {
        if self.enabled(record.metadata()) {
            let line = format!(
                "{} pid={} {} {}\n",
                time::OffsetDateTime::now_utc(),
                std::process::id(),
                record.level(),
                record.args()
            );
            let _ = self.0.try_send(Entry::Line(line));
        }
    }

    fn flush(&self) {
        let (send, receive) = mpsc::sync_channel(1);
        if self.0.try_send(Entry::Flush(send)).is_ok() {
            let _ = receive.recv_timeout(Duration::from_secs(1));
        }
    }
}

fn append(directory: &Path, line: &str) -> io::Result<()> {
    if line.len() as u64 > MAX_BYTES {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    let path = directory.join(LOG);
    // Allow readers and rotation, but don't race another instance's size check.
    // Windows denies concurrent writers until this short-lived handle closes.
    let open = || {
        OpenOptions::new()
            .create(true)
            .append(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
            .open(&path)
    };
    let mut file = open()?;
    if file.metadata()?.len().saturating_add(line.len() as u64) > MAX_BYTES {
        fs::rename(&path, directory.join(PREVIOUS))?;
        file = open()?;
    }
    file.write_all(line.as_bytes())
}

pub(super) fn start() {
    let Some(base) = dirs::data_local_dir() else {
        return;
    };
    let Ok(logger) = GuiLog::open(base.join("ScreenCraft").join("Logs")) else {
        return;
    };
    if log::set_logger(LOGGER.get_or_init(|| logger)).is_err() {
        return;
    }
    log::set_max_level(LevelFilter::Info);
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // Panic payloads may include arbitrary user data. Keep only the code location.
        if let Some(at) = info.location() {
            let file = Path::new(at.file()).file_name().unwrap_or_default();
            log::error!(target: "screencraft", "panic at {}:{}:{}", file.to_string_lossy(), at.line(), at.column());
        } else {
            log::error!(target: "screencraft", "panic at unknown location");
        }
        log::logger().flush();
        previous(info);
    }));
    log::info!(target: "screencraft", "ScreenCraft {} starting", env!("CARGO_PKG_VERSION"));
}

pub(super) fn failure_reason(error: &eframe::Error) -> String {
    let stage = match error {
        eframe::Error::AppCreation(source) => {
            if let Some(e) = source.downcast_ref::<io::Error>() {
                return match e.raw_os_error() {
                    Some(code) => format!("startup failed, {:?}, OS code {code}", e.kind()),
                    None => format!("startup failed, {:?}", e.kind()),
                };
            }
            "application creation"
        }
        eframe::Error::Winit(_) => "window creation",
        eframe::Error::WinitEventLoop(_) => "window event loop",
        eframe::Error::Wgpu(_) => "graphics initialization",
    };
    format!("{stage} failed")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn directory() -> PathBuf {
        std::env::temp_dir().join(format!("screencraft-log-{}", uuid::Uuid::new_v4()))
    }

    #[test]
    fn startup_errors_preserve_os_codes_but_not_private_context() {
        let private = io::Error::new(io::ErrorKind::NotFound, "personal folder name");
        let reason = failure_reason(&eframe::Error::AppCreation(private.into()));
        assert_eq!(reason, "startup failed, NotFound");
        let denied = io::Error::from_raw_os_error(5);
        let reason = failure_reason(&eframe::Error::AppCreation(denied.into()));
        assert_eq!(reason, "startup failed, PermissionDenied, OS code 5");
    }

    #[test]
    fn only_explicit_events_are_written_and_flushed() {
        let dir = directory();
        let logger = GuiLog::open(dir.clone()).unwrap();
        for (target, level, text) in [
            ("unrelated", Level::Error, "private data"),
            ("screencraft", Level::Debug, "details"),
            ("screencraft", Level::Warn, "проверка"),
            ("screencraft", Level::Error, "second"),
        ] {
            logger.log(
                &Record::builder()
                    .level(level)
                    .target(target)
                    .args(format_args!("{text}"))
                    .build(),
            );
        }
        logger.flush();
        let text = fs::read_to_string(dir.join(LOG)).unwrap();
        assert_eq!(text.lines().count(), 2);
        assert!(text.contains(&format!("pid={} WARN проверка\n", std::process::id())));
        assert!(text.ends_with("ERROR second\n"));
        assert!(!text.contains("private") && !text.contains("details"));
        fs::remove_file(dir.join(LOG)).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn rotation_respects_utf8_byte_limit_and_keeps_one_archive() {
        let dir = directory();
        fs::create_dir(&dir).unwrap();
        let full = "x".repeat(MAX_BYTES as usize - 2);
        for mark in ["я", "ю"] {
            fs::write(dir.join(LOG), &full).unwrap();
            append(&dir, mark).unwrap();
            assert_eq!(fs::metadata(dir.join(LOG)).unwrap().len(), MAX_BYTES);
            append(&dir, "next\n").unwrap();
            assert_eq!(
                fs::read_to_string(dir.join(PREVIOUS)).unwrap(),
                format!("{full}{mark}")
            );
            assert_eq!(fs::read_to_string(dir.join(LOG)).unwrap(), "next\n");
        }
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        fs::remove_file(dir.join(LOG)).unwrap();
        fs::remove_file(dir.join(PREVIOUS)).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn unavailable_log_does_not_replace_an_existing_file() {
        let path = directory();
        fs::write(&path, "original").unwrap();
        assert!(GuiLog::open(path.clone()).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "original");
        fs::remove_file(path).unwrap();
    }
}

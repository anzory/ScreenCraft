//! A slow or unreachable publisher must never backpressure a local recording.
use screencraft_control::{StreamProfile, StreamStatus};
use screencraft_engine::{LiveFrame, LiveSubscription};
use serde::Deserialize;
use std::{
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering::Relaxed},
        mpsc, Arc,
    },
    time::{Duration, Instant},
};

const SCRIPT: &str = concat!(
    include_str!("../../../streaming/viewer.py"),
    "\n",
    include_str!("../../../streaming/worker.py")
);

pub(crate) fn runtime() -> Option<PathBuf> {
    let relative = if cfg!(windows) {
        "stream-venv/Scripts/python.exe"
    } else {
        "stream-venv/bin/python"
    };
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let configured = std::env::var_os("SCREENCRAFT_STREAM_PYTHON").map(PathBuf::from);
    let mut candidates = vec![dir.join(relative)];
    // Look in target/ only for source builds. Never search the caller's working directory.
    if matches!(dir.file_name()?.to_str()?, "debug" | "release") {
        candidates.push(dir.parent()?.join(relative));
    }
    configured
        .into_iter()
        .chain(candidates)
        .find(|p| p.is_absolute() && p.is_file())
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Update {
    state: String,
    viewer: Option<String>,
    frames: u64,
    dropped_frames: u64,
    bitrate_kbps: u64,
}

pub(crate) struct Publisher {
    child: Child,
    updates: mpsc::Receiver<Update>,
    pub viewer: Option<String>,
    pub mic: Arc<AtomicU8>,
    pub system: Arc<AtomicU8>,
    frames: Arc<AtomicU64>,
    closed: Arc<AtomicBool>,
    last_update: Instant,
}

impl Drop for Publisher {
    fn drop(&mut self) {
        self.closed.store(true, Relaxed);
        // Close stdin even when a Windows venv launcher owns the real Python process.
        let until = Instant::now() + Duration::from_millis(300);
        while Instant::now() < until {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn packet(
    out: &mut impl Write,
    kind: u8,
    pts: u64,
    a: u32,
    b: u32,
    bytes: &[u8],
) -> std::io::Result<()> {
    out.write_all(&[kind])?;
    out.write_all(&(bytes.len() as u32).to_le_bytes())?;
    out.write_all(&pts.to_le_bytes())?;
    out.write_all(&a.to_le_bytes())?;
    out.write_all(&b.to_le_bytes())?;
    out.write_all(bytes)
}

impl Publisher {
    pub fn spawn(
        config: &StreamProfile,
        first: LiveFrame,
        feed: LiveSubscription,
        overlay: crate::overlay::Overlay,
    ) -> Result<Self, String> {
        Self::launch(
            runtime().ok_or("Install the optional streaming runtime")?,
            config,
            first,
            feed,
            Some(overlay),
        )
    }

    fn launch(
        python: PathBuf,
        config: &StreamProfile,
        first: LiveFrame,
        feed: LiveSubscription,
        mut overlay: Option<crate::overlay::Overlay>,
    ) -> Result<Self, String> {
        config.validate()?;
        let mut command = Command::new(python);
        command
            .args([
                "-I",
                "-u",
                "-c",
                "import sys;exec(sys.stdin.buffer.read(int(sys.stdin.buffer.readline())))",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        let mut child = command
            .spawn()
            .map_err(|e| format!("Cannot launch the streaming runtime: {e}"))?;
        let mut input = child.stdin.take().unwrap();
        let output = child.stdout.take().unwrap();
        let (tx, updates) = mpsc::channel();
        let mic = Arc::new(AtomicU8::new(100));
        let system = Arc::new(AtomicU8::new(100));
        let frames = Arc::new(AtomicU64::new(0));
        let closed = Arc::new(AtomicBool::new(false));
        let publisher = Self {
            child,
            updates,
            closed: closed.clone(),
            viewer: None,
            mic: mic.clone(),
            system: system.clone(),
            frames: frames.clone(),
            last_update: Instant::now(),
        };
        std::thread::Builder::new()
            .name("stream-events".into())
            .spawn(move || {
                for line in BufReader::new(output).lines().map_while(Result::ok) {
                    if let Ok(update) = serde_json::from_str::<Update>(&line) {
                        if tx.send(update).is_err() {
                            break;
                        }
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        let config = config.clone();
        std::thread::Builder::new()
            .name("stream-sender".into())
            .spawn(move || -> std::io::Result<()> {
                writeln!(input, "{}", SCRIPT.len())?;
                input.write_all(SCRIPT.as_bytes())?;
                writeln!(input, "{}", serde_json::to_string(&config)?)?;
                let mut write_video = |out: &mut std::process::ChildStdin, frame: LiveFrame| {
                    let f = frame.frame;
                    let pixels = overlay.as_mut().and_then(|overlay| overlay.apply(&f));
                    packet(
                        out,
                        b'V',
                        (frame.timestamp_ms * 48.0).round() as u64,
                        f.width,
                        f.height,
                        pixels.as_deref().unwrap_or(&f.bgra),
                    )?;
                    frames.fetch_add(1, Relaxed);
                    Ok::<_, std::io::Error>(())
                };
                let mut last = first.timestamp_ms;
                write_video(&mut input, first)?;
                while !closed.load(Relaxed) {
                    // Capture also produces idle repeats. Drain audio even in the absence of video.
                    let next = feed.frames.recv_timeout(Duration::from_millis(10));
                    for block in feed.audio.try_iter().take(64) {
                        let volume = match block.source {
                            screencraft_audio::Source::Microphone => mic.load(Relaxed),
                            screencraft_audio::Source::System => system.load(Relaxed),
                        };
                        if volume > 0 {
                            let data: Vec<_> =
                                block.pcm.iter().flat_map(|x| x.to_le_bytes()).collect();
                            packet(&mut input, b'A', block.start_frame, volume as u32, 0, &data)?;
                        }
                    }
                    match next {
                        Ok(frame) => {
                            let latest = feed.frames.try_iter().take(3).last().unwrap_or(frame);
                            if latest.timestamp_ms - last >= 970.0 / config.fps as f64 {
                                last = latest.timestamp_ms;
                                write_video(&mut input, latest)?;
                            }
                        }
                        Err(e) if e.is_disconnected() => break,
                        _ => {}
                    }
                }
                Ok(())
            })
            .map_err(|e| e.to_string())?;
        Ok(publisher)
    }

    pub fn poll(&mut self, status: &mut StreamStatus) -> Result<(), String> {
        if status.bitrate_kbps == 0 {
            status.frames = self.frames.load(Relaxed);
        }
        for event in self.updates.try_iter() {
            self.last_update = Instant::now();
            if event.state == "failed" {
                return Err(
                    "Publisher failed. Check destination, codec, driver and runtime.".into(),
                );
            }
            if let Some(url) = event.viewer.filter(|v| v.starts_with("http://127.0.0.1:")) {
                self.viewer = Some(url);
            }
            status.state = event.state;
            if event.frames != 0 {
                status.frames = event.frames;
            }
            status.dropped_frames = event.dropped_frames;
            status.bitrate_kbps = event.bitrate_kbps;
        }
        if self.child.try_wait().map_err(|e| e.to_string())?.is_some() {
            return Err("Publisher disconnected or the capture ended".into());
        }
        if status.state != "live" && self.last_update.elapsed() > Duration::from_secs(20) {
            return Err("Stream startup timed out".into());
        }
        Ok(())
    }
}

#[cfg(all(test, any(windows, target_os = "macos")))]
mod tests {
    use super::*;
    use screencraft_control::StreamMode;
    use screencraft_engine::{Package, RecordOptions, Recording};

    fn synthetic(only: bool) -> (Recording, PathBuf) {
        let path =
            std::env::temp_dir().join(format!("sc-live-{}.screencraft", uuid::Uuid::new_v4()));
        let opts = RecordOptions {
            target: screencraft_capture::Target::Display(None),
            fps: 30,
            max_long_side: None,
            system_audio: true,
            microphone: false,
            microphone_id: None,
            output: Package::open(&path),
            camera: None,
            bitrate_kbps: Some(4000),
            hardware: screencraft_encode::HwPreference::Software,
        };
        let source = Box::new(crate::synthetic::Synthetic {
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
        });
        let rec = if only {
            Recording::start_live_with(opts, source)
        } else {
            Recording::start_with(opts, source)
        }
        .unwrap();
        (rec, path)
    }

    #[test]
    fn stream_only_delivers_media_without_files() {
        let (rec, path) = synthetic(true);
        assert!(rec.stream_only());
        let feed = rec.subscribe_live();
        let first = feed.frames.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(first.frame.width, 320);
        assert!(!feed
            .audio
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .pcm
            .is_empty());
        drop(rec);
        assert!(!path.exists());
    }

    #[test]
    #[ignore = "requires SCREENCRAFT_STREAM_PYTHON with the optional dependencies"]
    fn real_publisher_stops_without_interrupting_a_recording() {
        let python = runtime().unwrap();
        for only in [false, true] {
            let (rec, path) = synthetic(only);
            let mode = if only {
                StreamMode::Webrtc
            } else {
                StreamMode::Mjpeg
            };
            let profile = StreamProfile {
                mode,
                ..Default::default()
            };
            let feed = rec.subscribe_live();
            let mut publisher =
                Publisher::launch(python.clone(), &profile, rec.latest_frame().unwrap(), feed, None)
                    .unwrap();
            let mut status = StreamStatus::default();
            let deadline = Instant::now() + Duration::from_secs(15);
            while status.state != "live" {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(50));
                publisher.poll(&mut status).unwrap();
            }
            let url = publisher.viewer.clone().unwrap();
            let agent = ureq::AgentBuilder::new()
                .timeout(Duration::from_secs(3))
                .build();
            let page = agent
                .get(&url)
                .call()
                .expect("local viewer unavailable")
                .into_string()
                .unwrap();
            assert!(page.contains("ScreenCraft live"));
            let t = rec.latest_frame().unwrap().timestamp_ms;
            drop(publisher);
            std::thread::sleep(Duration::from_millis(350));
            assert!(agent.get(&url).call().is_err());
            assert!(rec.latest_frame().unwrap().timestamp_ms > t);
            if only {
                drop(rec);
                assert!(!path.exists());
            } else {
                let done = rec.stop().unwrap();
                assert!(done.frames > 5);
                assert!(done.package.screen_path(&done.project).is_file());
                std::fs::remove_dir_all(path).unwrap();
            }
        }
    }
}

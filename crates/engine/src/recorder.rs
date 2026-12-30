//! One recording session.
//!
//! ```text
//!  capture backend ──frames──┐                    ┌─ video: BGRA → I420 → CFR → encoder
//!  system audio (SCK) ───────┼──► worker thread ──┤
//!  microphone / loopback ────┘   (one timeline)   └─ audio: align → 48 kHz → Opus
//!  input tracker (cursor, clicks, keys) ───────────────► input.json
//! ```
//!
//! Everything is stamped on one `Clock`; time zero is the first video frame.

use crate::package::Package;
use crossbeam_channel::{bounded, select, unbounded, Receiver, Sender, TrySendError};
use screencraft_audio::{AudioBlock, AudioCapture, CaptureConfig, Clock, Source, StreamAligner};
use screencraft_capture::cfr::Cfr;
use screencraft_capture::input::InputTracker;
use screencraft_capture::pixels::crop_scale;
use screencraft_capture::{create_capturer, CameraCapturer, CaptureRequest, Capturer, Event, Frame, StartInfo, Target};
use screencraft_core::project::{Media, Project, RecordingMarker, Rect};
use screencraft_encode::color::{default_threads, to_i420, PixelOrder};
use screencraft_encode::{
    AudioConfig, Container, Effort, ExportSettings, FileSink, HwPreference, ThreadedExporter, VideoCodec, VideoConfig, I420,
};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Exactly one source may feed the project's device-audio track. An application
/// selection must never open the default output loopback, including on failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceAudio {
    Off,
    System,
    #[cfg(windows)]
    Application(u32),
}

impl DeviceAudio {
    pub fn enabled(self) -> bool { self != Self::Off }

    pub fn scope(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::System => "system",
            #[cfg(windows)]
            Self::Application(_) => "application",
        }
    }

    pub fn process_id(self) -> Option<u32> {
        #[cfg(windows)]
        if let Self::Application(pid) = self { return Some(pid); }
        None
    }
}

#[derive(Clone, Debug)]
pub struct RecordOptions {
    pub target: Target,
    pub fps: u32,
    pub max_long_side: Option<u32>,
    pub device_audio: DeviceAudio,
    pub microphone: bool,
    pub microphone_id: Option<String>,
    pub output: Package,
    pub camera: Option<CameraSpec>,
    /// `None` picks a bitrate from the resolution. Recordings are an editing master, so this
    /// is intentionally high.
    pub bitrate_kbps: Option<u32>,
    pub hardware: HwPreference,
}

impl RecordOptions {
    /// A talking-head video: the camera is the picture and there is no screen.
    pub fn camera_only(&self) -> bool {
        matches!(self.target, Target::Camera { .. })
    }
}

/// The camera bubble: the hub that fans the live camera out, shared with the recorder's preview.
#[derive(Clone)]
pub struct CameraSpec {
    pub id: Option<String>,
    pub hub: Arc<screencraft_capture::camera::CameraHub>,
}

impl std::fmt::Debug for CameraSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CameraSpec({:?})", self.id)
    }
}

/// Counters the UI can poll while recording.
#[derive(Default)]
pub struct LiveStats {
    #[cfg(windows)]
    pub application_audio_failed: Arc<std::sync::atomic::AtomicBool>,
    pub frames: AtomicU64,
    pub repeated_frames: AtomicU64,
    pub source_finished: std::sync::atomic::AtomicBool,
    mic_peak: AtomicU32,
    system_peak: AtomicU32,
}

impl LiveStats {
    pub fn mic_peak(&self) -> f32 {
        f32::from_bits(self.mic_peak.load(Ordering::Relaxed))
    }
    pub fn system_peak(&self) -> f32 {
        f32::from_bits(self.system_peak.load(Ordering::Relaxed))
    }
    fn set_peak(slot: &AtomicU32, v: f32) {
        // Fast attack, slow release, so meters are readable at UI frame rates.
        let old = f32::from_bits(slot.load(Ordering::Relaxed));
        let new = if v > old { v } else { old * 0.92 + v * 0.08 };
        slot.store(new.to_bits(), Ordering::Relaxed);
    }
}

pub struct Finished {
    pub package: Package,
    pub project: Project,
    pub duration_ms: f64,
    pub encoder: String,
    pub frames: u64,
}

/// One captured BGRA frame on the recording timeline, shared with the recorder.
#[derive(Clone)]
pub struct LiveFrame {
    pub frame: Arc<Frame>,
    pub timestamp_ms: f64,
}

/// Interleaved 48 kHz stereo audio on the recording timeline, independently aligned per source.
pub struct LiveAudio {
    pub source: Source,
    /// Index of the first stereo sample frame relative to the first captured video frame.
    pub start_frame: u64,
    pub pcm: Vec<f32>,
}

/// Best-effort live delivery. Slow consumers may miss frames or audio blocks, as indicated by
/// their timestamps. Each receiver is bounded and disconnects when the recording ends or another
/// consumer subscribes.
pub struct LiveSubscription {
    pub frames: Receiver<LiveFrame>,
    pub audio: Receiver<LiveAudio>,
}

struct LiveSenders {
    frames: Option<Sender<LiveFrame>>,
    audio: Option<Sender<LiveAudio>>,
}

#[derive(Default)]
struct LiveState {
    closed: bool,
    subscriber: Option<LiveSenders>,
}

#[derive(Default)]
struct LiveFeed {
    latest: Mutex<Option<LiveFrame>>,
    state: Mutex<LiveState>,
}

impl LiveFeed {
    fn latest_frame(&self) -> Option<LiveFrame> {
        self.latest.lock().unwrap().clone()
    }

    fn subscribe(&self) -> LiveSubscription {
        let (frame_tx, frames) = bounded(3);
        let (audio_tx, audio) = bounded(64);
        let mut state = self.state.lock().unwrap();
        if !state.closed {
            state.subscriber = Some(LiveSenders { frames: Some(frame_tx), audio: Some(audio_tx) });
        }
        LiveSubscription { frames, audio }
    }

    fn publish_frame(&self, frame: Frame, origin_ns: u64) -> LiveFrame {
        let timestamp_ms = frame.pts_ns.saturating_sub(origin_ns) as f64 / 1e6;
        let live = LiveFrame { frame: Arc::new(frame), timestamp_ms };
        *self.latest.lock().unwrap() = Some(live.clone());
        let Ok(mut state) = self.state.try_lock() else { return live };
        let Some(subscriber) = &mut state.subscriber else { return live };
        if let Some(tx) = &subscriber.frames {
            if let Err(TrySendError::Disconnected(_)) = tx.try_send(live.clone()) {
                subscriber.frames = None;
            }
        }
        live
    }

    fn publish_audio(&self, source: Source, start_frame: u64, pcm: &[f32]) {
        let Ok(mut state) = self.state.try_lock() else { return };
        let Some(subscriber) = &mut state.subscriber else { return };
        let Some(tx) = &subscriber.audio else { return };
        if !tx.is_full() {
            let block = LiveAudio { source, start_frame, pcm: pcm.to_vec() };
            if let Err(TrySendError::Disconnected(_)) = tx.try_send(block) {
                subscriber.audio = None;
            }
        }
    }

    fn close(&self) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        state.subscriber = None;
    }
}

enum Ctl {
    Stop { end_ns: u64 },
}

pub struct Recording {
    camera: Option<crate::camera_rec::CameraRecorder>,
    capturer: Box<dyn Capturer>,
    audio: Option<AudioCapture>,
    #[cfg(windows)]
    application_audio: Option<screencraft_audio::process::ProcessAudio>,
    tracker: Option<InputTracker>,
    ctl: Sender<Ctl>,
    worker: Option<JoinHandle<Result<WorkerResult, String>>>,
    clock: Clock,
    info: StartInfo,
    pub stats: Arc<LiveStats>,
    stop_time: Arc<OnceLock<u64>>,
    started_unix_ms: f64,
    opts: RecordOptions,
    stream_only: bool,
    first_frame: Arc<Mutex<Option<u64>>>,
    live: Arc<LiveFeed>,
    encoder_name: String,
    markers: Vec<RecordingMarker>,
}

struct WorkerResult {
    frames: u64,
    duration_ms: f64,
    origin_ns: u64,
}

struct Tracks {
    system: Option<usize>,
    mic: Option<usize>,
}

fn unix_ms() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0)
}

impl Recording {
    /// Start capturing. Returns once frames are flowing (or an error explains why not).
    pub fn start(opts: RecordOptions) -> Result<Self, String> {
        Self::start_mode(opts, false)
    }

    /// Use the same capture and audio clock without creating a project or logging input.
    pub fn start_live(opts: RecordOptions) -> Result<Self, String> {
        Self::start_mode(opts, true)
    }

    pub fn stream_only(&self) -> bool { self.stream_only }

    fn start_mode(opts: RecordOptions, stream_only: bool) -> Result<Self, String> {
        let capturer: Box<dyn Capturer> = match &opts.target {
            Target::Camera { .. } => {
                let hub = opts.camera.as_ref().map(|c| c.hub.clone()).ok_or("turn the camera on to record a talking-head video")?;
                Box::new(CameraCapturer::new(hub))
            }
            _ => create_capturer(),
        };
        if stream_only { Self::start_inner(opts, capturer, true, false) } else { Self::start_package(opts, capturer, true) }
    }

    /// Record a caller-supplied source without installing desktop input hooks.
    /// Synthetic and isolated backends do not own the active desktop.
    pub fn start_with(opts: RecordOptions, capturer: Box<dyn Capturer>) -> Result<Self, String> {
        Self::start_package(opts, capturer, false)
    }

    fn start_package(opts: RecordOptions, capturer: Box<dyn Capturer>, track_input: bool) -> Result<Self, String> {
        let dir = opts.output.dir.clone();
        let r = Self::start_inner(opts, capturer, false, track_input);
        if r.is_err() {
            // Don't leave an empty package folder behind after a failed start.
            let _ = std::fs::remove_file(dir.join("screen.mp4"));
            let _ = std::fs::remove_dir(&dir);
        }
        r
    }

    /// Headless live-only session using a caller-supplied capture backend.
    pub fn start_live_with(opts: RecordOptions, capturer: Box<dyn Capturer>) -> Result<Self, String> {
        Self::start_inner(opts, capturer, true, false)
    }

    fn start_inner(mut opts: RecordOptions, mut capturer: Box<dyn Capturer>, stream_only: bool, track_input: bool) -> Result<Self, String> {
        let camera_only = matches!(opts.target, Target::Camera { .. });
        let private = opts.target.private_desktop();
        let window = cfg!(windows) && matches!(opts.target, Target::Window(_));
        if private {
            // The producer owns the entire picture. Local input and audio
            // belong to a different desktop and must never be attached.
            opts.device_audio = DeviceAudio::Off;
            opts.microphone = false;
            opts.microphone_id = None;
            opts.camera = None;
        }
        if camera_only {
            // nothing plays "on the computer" in a talking-head video
            opts.device_audio = DeviceAudio::Off;
        }
        #[cfg(windows)]
        let application = match opts.device_audio {
            DeviceAudio::Application(pid) => {
                let Target::Window(id) = opts.target else {
                    return Err("Application audio requires a selected window".into());
                };
                screencraft_capture::monitors::validate_window(id, Some(pid))?;
                screencraft_audio::process::check_support()?;
                Some((id, pid))
            }
            _ => None,
        };
        if !stream_only { std::fs::create_dir_all(&opts.output.dir).map_err(|e| e.to_string())?; }
        let clock = Clock::start();
        let stop_time = Arc::new(OnceLock::new());
        let window_end = window.then(|| (clock.clone(), stop_time.clone()));
        let (cap_tx, cap_rx) = crossbeam_channel::bounded::<Event>(24);
        // The capture API wants a std sync sender; bridge it to crossbeam.
        let (std_tx, std_rx) = std::sync::mpsc::sync_channel::<Event>(24);
        let bridge = std::thread::Builder::new()
            .name("screencraft-bridge".into())
            .spawn(move || {
                while let Ok(ev) = std_rx.recv() {
                    if cap_tx.send(ev).is_err() {
                        break;
                    }
                }
                // A window can close without a Stop command. Timestamp the
                // disconnect before dropping cap_tx so the CFR tail includes
                // the time the last (possibly static) image was on screen.
                if let Some((clock, stop_time)) = window_end {
                    let _ = stop_time.set(clock.now_ns());
                }
            })
            .map_err(|e| e.to_string())?;
        let _ = bridge;

        let req = CaptureRequest {
            target: opts.target.clone(),
            fps: opts.fps,
            max_long_side: opts.max_long_side,
            system_audio: opts.device_audio == DeviceAudio::System,
        };
        // Pin the owner before opening WGC. If it disappears we must never
        // fall back to logging the desktop or a new window reusing its HWND.
        #[cfg(windows)]
        let window_target = match &opts.target {
            Target::Window(id) if track_input => screencraft_capture::input::WindowTarget::new(*id),
            _ => None,
        };
        let tracker = (track_input && !private && !camera_only && !window).then(|| {
            InputTracker::start(match &opts.target {
                Target::Display(d) => *d,
                Target::Area { display, .. } => *display,
                #[cfg(windows)]
                Target::PrivateDesktop(_) => None,
                Target::Window(_) | Target::Camera { .. } => None,
            })
        });
        let info = match capturer.start(&req, clock.clone(), std_tx) {
            Ok(i) => i,
            Err(e) => {
                // Drop the tracker's threads cleanly.
                if let Some(t) = tracker {
                    let _ = t.finish(clock.epoch(), Rect::default());
                }
                return Err(e);
            }
        };
        #[cfg(windows)]
        let tracker = tracker.or_else(|| window_target.map(|t| InputTracker::start_window(t, &info, stop_time.clone())));

        // Audio devices: the microphone everywhere; loopback where the capture API can't.
        let (audio_tx, audio_rx) = unbounded::<AudioBlock>();
        let (a_std_tx, a_std_rx) = std::sync::mpsc::channel::<AudioBlock>();
        let _ = std::thread::Builder::new().name("screencraft-audio-bridge".into()).spawn(move || {
            while let Ok(b) = a_std_rx.recv() {
                if audio_tx.send(b).is_err() {
                    break;
                }
            }
        });
        #[cfg(windows)]
        let application_audio = if let Some((id, pid)) = application {
            if info.provides_system_audio || info.source_pixels.and_then(|p| p.window_id) != Some(id) {
                capturer.stop();
                return Err("Application audio requires an isolated window source".into());
            }
            // Revalidate after both asynchronous operations. A stale HWND must
            // never select another application's audio or a system-wide mix.
            let open = || {
                screencraft_capture::monitors::validate_window(id, Some(pid))?;
                let stream = screencraft_audio::process::ProcessAudio::start(pid, clock.clone(), a_std_tx.clone())?;
                screencraft_capture::monitors::validate_window(id, Some(pid))?;
                Ok::<_, String>(stream)
            };
            match open() {
                Ok(stream) => Some(stream),
                Err(error) => { capturer.stop(); return Err(error); }
            }
        } else { None };
        let want_loopback = opts.device_audio == DeviceAudio::System && !info.provides_system_audio;
        let audio = if opts.microphone || want_loopback {
            let cfg = CaptureConfig {
                microphone: opts.microphone_id.clone(),
                use_microphone: opts.microphone,
                system: None,
                use_system: want_loopback,
            };
            match AudioCapture::start(&cfg, &clock, a_std_tx) {
                Ok(a) => Some(a),
                Err(e) => {
                    capturer.stop();
                    if let Some(t) = tracker {
                        let _ = t.finish(clock.epoch(), Rect::default());
                    }
                    return Err(e);
                }
            }
        } else {
            None
        };

        // Encoder: H.264 master with short GOPs so the editor can seek quickly.
        let (w, h) = (info.width, info.height);
        let mut video = VideoConfig::new(VideoCodec::H264, w, h, opts.fps);
        video.bitrate_kbps = opts.bitrate_kbps.unwrap_or_else(|| {
            // Roughly 1.5x the delivery bitrate: an editing master.
            (screencraft_encode::default_bitrate_kbps(w, h, opts.fps) * 3 / 2).min(100_000)
        });
        video.keyint = (opts.fps / 2).max(1);
        video.hardware = opts.hardware;
        video.effort = Effort::Fast;
        let wants_system = opts.device_audio.enabled();
        let wants_mic = opts.microphone;
        let mut audio_cfg = Vec::new();
        let mut tracks = Tracks { system: None, mic: None };
        if wants_system {
            tracks.system = Some(audio_cfg.len());
            audio_cfg.push(AudioConfig::default());
        }
        if wants_mic {
            tracks.mic = Some(audio_cfg.len());
            audio_cfg.push(AudioConfig::default());
        }
        let (exporter, encoder_name) = if stream_only {
            (None, "Live".into())
        } else {
            let screen_path = opts.output.dir.join("screen.mp4");
            let sink = FileSink::create(&screen_path).map_err(|e| e.to_string())?;
            let exporter = ThreadedExporter::spawn(
                ExportSettings { container: Container::Mp4, video: video.clone(), audio: audio_cfg },
                Box::new(sink),
            )
            .map_err(|e| e.to_string())?;
            let encoder_name = screencraft_encode::create_video_encoder(&video)
                .map(|e| e.name().to_string())
                .unwrap_or_else(|_| "H.264".into());
            (Some(exporter), encoder_name)
        };

        let stats = Arc::new(LiveStats {
            #[cfg(windows)]
            application_audio_failed: application_audio.as_ref().map(|s| s.failure_flag()).unwrap_or_default(),
            ..Default::default()
        });
        let first_frame = Arc::new(Mutex::new(None));
        let live = Arc::new(LiveFeed::default());
        let (ctl_tx, ctl_rx) = unbounded::<Ctl>();
        let worker = {
            let (stats, first) = (stats.clone(), first_frame.clone());
            let stop_time = stop_time.clone();
            let live = live.clone();
            let fps = opts.fps;
            let (cw, ch) = (info.width, info.height);
            std::thread::Builder::new()
                .name("screencraft-record".into())
                .spawn(move || {
                    let result = worker_loop(cap_rx, audio_rx, ctl_rx, exporter, tracks, fps, (cw, ch), stats.clone(), first, stop_time, &live);
                    stats.source_finished.store(true, Ordering::Release);
                    live.close();
                    result
                })
                .map_err(|e| e.to_string())?
        };

        let camera = opts.camera.as_ref().filter(|_| !camera_only && !stream_only).and_then(|c| {
            match crate::camera_rec::CameraRecorder::start(c.hub.clone(), opts.output.dir.join("camera.mp4"), clock.clone(), opts.hardware) {
                Ok(r) => Some(r),
                Err(e) => {
                    log::warn!(target: "screencraft", "camera recorder could not start");
                    eprintln!("[screencraft] camera not recorded: {e}");
                    None
                }
            }
        });
        let mut rec = Self {
            camera,
            capturer,
            audio,
            #[cfg(windows)]
            application_audio,
            tracker,
            ctl: ctl_tx,
            worker: Some(worker),
            clock,
            info,
            stats,
            started_unix_ms: unix_ms(),
            opts,
            stream_only,
            first_frame,
            live,
            stop_time,
            encoder_name,
            markers: Vec::new(),
        };

        // Wait for the first frame so the caller knows capture is really running.
        let deadline = std::time::Instant::now() + Duration::from_secs(6);
        while rec.first_frame.lock().unwrap().is_none() {
            if (private || window) && rec.stats.source_finished.load(Ordering::Acquire) {
                // A short-lived source may have published its first frame and
                // closed between the loop condition and the completion flag.
                if rec.first_frame.lock().unwrap().is_some() {
                    break;
                }
                let _ = rec.abort();
                if window {
                    return Err("The selected window closed before the first frame".into());
                }
                return Err("Private desktop disconnected before the first frame".into());
            }
            if std::time::Instant::now() > deadline {
                let _ = rec.abort();
                return Err("screen capture produced no frames (check the Screen Recording permission)".into());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(rec)
    }

    pub fn info(&self) -> &StartInfo {
        &self.info
    }

    pub fn encoder(&self) -> &str {
        &self.encoder_name
    }

    pub fn elapsed_ms(&self) -> f64 {
        match *self.first_frame.lock().unwrap() {
            Some(t0) => self.clock.now_ns().saturating_sub(t0) as f64 / 1e6,
            None => 0.0,
        }
    }

    /// Returns the newest captured pixels and their matching recording-relative timestamp.
    /// Reading does not consume the frame or clone its pixel buffer.
    pub fn latest_frame(&self) -> Option<LiveFrame> {
        self.live.latest_frame()
    }

    /// Subscribe to future captured frames and aligned audio. Replaces the previous consumer,
    /// if any. Delivery is best-effort; recording continues regardless of consumer speed.
    pub fn subscribe_live(&self) -> LiveSubscription {
        self.live.subscribe()
    }

    pub fn add_marker(&mut self, label: String) -> Result<u64, String> {
        if self.markers.len() >= 10_000 {
            return Err("This recording already contains 10,000 markers".into());
        }
        let timestamp_ms = self.elapsed_ms() as u64;
        self.markers.push(RecordingMarker { label, timestamp_ms });
        Ok(timestamp_ms)
    }

    fn abort(&mut self) -> Result<(), String> {
        #[cfg(windows)]
        drop(self.application_audio.take());
        if let Some(c) = self.camera.take() {
            let _ = c.finish(0);
            let _ = std::fs::remove_file(self.opts.output.dir.join("camera.mp4"));
        }
        self.capturer.stop();
        if let Some(a) = self.audio.take() {
            a.stop();
        }
        let end_ns = self.clock.now_ns();
        let _ = self.ctl.send(Ctl::Stop { end_ns });
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
        if let Some(t) = self.tracker.take() {
            let _ = t.finish(self.clock.epoch(), Rect::default());
        }
        Ok(())
    }

    /// Stop, flush everything to disk and write the project.
    pub fn stop(mut self) -> Result<Finished, String> {
        if self.stream_only { return Err("A stream-only capture has no project".into()); }
        // Stopping the capture backend may close its frame channel before the Stop command.
        let end_ns = *self.stop_time.get_or_init(|| self.clock.now_ns());
        #[cfg(windows)]
        drop(self.application_audio.take());
        self.capturer.stop();
        if let Some(a) = self.audio.take() {
            a.stop();
        }
        // A worker that already finished still owns the authoritative muxer result.
        let _ = self.ctl.send(Ctl::Stop { end_ns });
        let result = self
            .worker
            .take()
            .ok_or("already stopped")?
            .join()
            .map_err(|_| "recorder thread panicked".to_string())??;

        let camera_done = self.camera.take().and_then(|c| c.finish(result.origin_ns));
        let zero = self.clock.epoch() + Duration::from_nanos(result.origin_ns);
        let log = self.tracker.take().map(|t| t.finish(zero, self.info.bounds)).unwrap_or_default();
        let json = serde_json::to_vec(&log).map_err(|e| e.to_string())?;
        std::fs::write(self.opts.output.dir.join("input.json"), json).map_err(|e| e.to_string())?;

        let (mut sys_track, mut mic_track) = (None, None);
        let mut next = 0u32;
        if self.opts.device_audio.enabled() {
            sys_track = Some(next);
            next += 1;
        }
        if self.opts.microphone {
            mic_track = Some(next);
        }
        let media = Media {
            duration_ms: result.duration_ms,
            width: self.info.width,
            height: self.info.height,
            bounds: self.info.bounds,
            has_system_audio: self.opts.device_audio.enabled(),
            has_microphone: self.opts.microphone,
            system_track: sys_track,
            mic_track,
            camera: camera_done.as_ref().map(|_| "camera.mp4".to_string()),
            camera_offset_ms: camera_done.unwrap_or(0.0),
            ..Media::default()
        };
        let stem = self
            .opts
            .output
            .dir
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Recording".into());
        let mut project = if self.opts.camera_only() { Project::talking_head(&stem, media) } else { Project::from_recording(&stem, media) };
        // With no input track the editor would otherwise place its default
        // pointer at the center of the producer's picture.
        if self.opts.target.private_desktop()
            || (cfg!(windows) && matches!(self.opts.target, Target::Window(_)) && log.moves.is_empty())
        {
            project.config.cursor.hide = true;
        }
        project.id = format!("{:x}", self.started_unix_ms as u64);
        project.created_at = format!("{}", self.started_unix_ms as u64);
        project.markers = std::mem::take(&mut self.markers);
        self.opts.output.save_project(&project)?;
        Ok(Finished {
            package: self.opts.output.clone(),
            project,
            duration_ms: result.duration_ms,
            encoder: self.encoder_name.clone(),
            frames: result.frames,
        })
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        if self.worker.is_some() {
            let _ = self.abort();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn worker_loop(
    cap_rx: Receiver<Event>,
    audio_rx: Receiver<AudioBlock>,
    ctl_rx: Receiver<Ctl>,
    exporter: Option<ThreadedExporter>,
    tracks: Tracks,
    fps: u32,
    size: (u32, u32),
    stats: Arc<LiveStats>,
    first_frame: Arc<Mutex<Option<u64>>>,
    stop_time: Arc<OnceLock<u64>>,
    live: &LiveFeed,
) -> Result<WorkerResult, String> {
    let threads = default_threads();
    let mut cfr: Cfr<Arc<I420>> = Cfr::new(fps);
    let mut origin: Option<u64> = None;
    let mut aligners: Vec<(Source, StreamAligner)> = Vec::new();
    let mut held_audio: Vec<AudioBlock> = Vec::new();
    let mut frames_sent = 0u64;
    let mut end_ns: Option<u64> = None;

    let track_of = |s: Source| match s {
        Source::System => tracks.system,
        Source::Microphone => tracks.mic,
    };

    // Feed one audio block through its aligner into the right encoder track.
    let feed = |aligners: &mut Vec<(Source, StreamAligner)>, b: AudioBlock, origin_ns: u64| -> Result<(), String> {
        let Some(track) = track_of(b.source) else { return Ok(()) };
        let peak = screencraft_audio::mix::peak(&b.data);
        match b.source {
            Source::Microphone => LiveStats::set_peak(&stats.mic_peak, peak),
            Source::System => LiveStats::set_peak(&stats.system_peak, peak),
        }
        let idx = match aligners.iter().position(|(s, _)| *s == b.source) {
            Some(i) => i,
            None => {
                aligners.push((b.source, StreamAligner::new(origin_ns, b.sample_rate, b.channels)));
                aligners.len() - 1
            }
        };
        let start_frame = aligners[idx].1.frames_emitted();
        let out = aligners[idx].1.push(b.pts_ns, &b.data);
        if !out.is_empty() {
            live.publish_audio(b.source, start_frame, &out);
            if let Some(exporter) = &exporter {
                exporter.push_audio(track, out).map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    };

    let mut handle_frame = |cfr: &mut Cfr<Arc<I420>>,
                            origin: &mut Option<u64>,
                            f: Frame|
     -> Result<(), String> {
        let pts_ns = f.pts_ns;
        let captured = live.publish_frame(f, origin.unwrap_or(pts_ns));
        let Some(exporter) = &exporter else {
            if origin.is_none() {
                *origin = Some(pts_ns);
                *first_frame.lock().unwrap() = Some(pts_ns);
            }
            stats.frames.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        };
        let f = &captured.frame;
        let (w, h) = (f.width, f.height);
        let yuv = if (w, h) == size {
            to_i420(&f.bgra, w, h, w as usize * 4, PixelOrder::Bgra, threads)
        } else {
            // The source changed size mid-recording (window resized): fit it to the master size.
            let scaled = crop_scale(&f.bgra, w as usize * 4, (0, 0, w, h), size);
            to_i420(&scaled, size.0, size.1, size.0 as usize * 4, PixelOrder::Bgra, threads)
        };
        if origin.is_none() {
            *origin = Some(f.pts_ns);
            *first_frame.lock().unwrap() = Some(f.pts_ns);
        }
        let ready = cfr.push(f.pts_ns, Arc::new(yuv));
        for (slot, frame) in ready {
            let pts = cfr.slot_pts_us(slot);
            exporter.push_video(frame, pts).map_err(|e| e.to_string())?;
            frames_sent += 1;
        }
        stats.frames.store(frames_sent, Ordering::Relaxed);
        Ok(())
    };

    loop {
        select! {
            recv(cap_rx) -> ev => match ev {
                Ok(Event::Frame(f)) => handle_frame(&mut cfr, &mut origin, f)?,
                Ok(Event::SystemAudio(b)) => match origin {
                    Some(o) => feed(&mut aligners, b, o)?,
                    None => held_audio.push(b),
                },
                Ok(Event::Ended(Some(error))) => return Err(error),
                Ok(Event::Ended(None)) | Err(_) => break,
            },
            recv(audio_rx) -> b => if let Ok(b) = b {
                match origin {
                    Some(o) => feed(&mut aligners, b, o)?,
                    None => held_audio.push(b),
                }
            },
            recv(ctl_rx) -> c => match c {
                Ok(Ctl::Stop { end_ns: e }) => { end_ns = Some(e); break; }
                Err(_) => break,
            },
        }
        // Audio that arrived before the first frame can be released now.
        if let Some(o) = origin {
            if !held_audio.is_empty() {
                for b in std::mem::take(&mut held_audio) {
                    feed(&mut aligners, b, o)?;
                }
            }
        }
    }

    // Drain whatever the producers queued before they were stopped.
    while let Ok(ev) = cap_rx.try_recv() {
        match ev {
            Event::Frame(f) => handle_frame(&mut cfr, &mut origin, f)?,
            Event::SystemAudio(b) => {
                if let Some(o) = origin {
                    feed(&mut aligners, b, o)?;
                }
            }
            Event::Ended(_) => {}
        }
    }
    while let Ok(b) = audio_rx.try_recv() {
        if let Some(o) = origin {
            feed(&mut aligners, b, o)?;
        }
    }

    let Some(origin_ns) = origin else {
        return Err("no frames were captured".into());
    };
    let Some(exporter) = exporter else {
        return Ok(WorkerResult { frames: stats.frames.load(Ordering::Relaxed), duration_ms: 0.0, origin_ns });
    };
    let end = end_ns.or_else(|| stop_time.get().copied()).unwrap_or(origin_ns + (frames_sent * 1_000_000_000 / fps as u64));
    for (slot, frame) in cfr.finish(end) {
        let pts = cfr.slot_pts_us(slot);
        exporter.push_video(frame, pts).map_err(|e| e.to_string())?;
        frames_sent += 1;
    }
    // Pad every audio stream to the length of the video.
    let video_end_ns = origin_ns + cfr.slots() * 1_000_000_000 / fps as u64;
    for (src, al) in aligners.iter_mut() {
        let start_frame = al.frames_emitted();
        let tail = al.finish(video_end_ns);
        if let (Some(t), false) = (track_of(*src), tail.is_empty()) {
            live.publish_audio(*src, start_frame, &tail);
            exporter.push_audio(t, tail).map_err(|e| e.to_string())?;
        }
    }
    let duration_ms = cfr.slots() as f64 * 1000.0 / fps as f64;
    exporter.finish().map_err(|e| e.to_string())?;
    Ok(WorkerResult { frames: frames_sent, duration_ms, origin_ns })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(pts_ns: u64) -> Frame {
        Frame { width: 1, height: 1, bgra: vec![1, 2, 3, 255], pts_ns }
    }

    #[test]
    fn latest_frame_shares_capture_buffer_and_timestamp() {
        let live = LiveFeed::default();
        let subscription = live.subscribe();
        let origin_ns = 100_000_000;
        assert!(live.latest_frame().is_none());
        let first = frame(origin_ns);
        let pixels = first.bgra.as_ptr();
        let published = live.publish_frame(first, origin_ns);
        let latest = live.latest_frame().unwrap();
        let streamed = subscription.frames.try_recv().unwrap();
        assert_eq!(latest.timestamp_ms, 0.0);
        assert_eq!(latest.frame.bgra.as_ptr(), pixels);
        assert!(Arc::ptr_eq(&published.frame, &latest.frame));
        assert!(Arc::ptr_eq(&latest.frame, &streamed.frame));
        live.publish_frame(frame(origin_ns + 12_500_000), origin_ns);
        let latest = live.latest_frame().unwrap();
        assert_eq!(latest.timestamp_ms, 12.5);
        assert_eq!(streamed.timestamp_ms, 0.0);
    }

    #[test]
    fn slow_consumer_does_not_limit_latest_frame_or_other_delivery() {
        let live = LiveFeed::default();
        let subscription = live.subscribe();
        for i in 0..100 {
            live.publish_frame(frame(i * 1_000_000), 0);
            live.publish_audio(Source::Microphone, i * 48, &[0.2, 0.3]);
        }
        assert_eq!(subscription.frames.len(), 3);
        assert_eq!(subscription.audio.len(), 64);
        assert_eq!(live.latest_frame().unwrap().timestamp_ms, 99.0);
        assert_eq!(subscription.frames.try_recv().unwrap().timestamp_ms, 0.0);
        for i in 0..64 {
            let block = subscription.audio.try_recv().unwrap();
            assert_eq!(block.source, Source::Microphone);
            assert_eq!(block.start_frame, i * 48);
            assert_eq!(block.pcm, [0.2, 0.3]);
        }
        live.publish_audio(Source::System, 100 * 48, &[0.5, 0.5]);
        assert_eq!(subscription.audio.try_recv().unwrap().start_frame, 100 * 48);
        live.publish_frame(frame(100_000_000), 0);
        assert_eq!(subscription.frames.try_iter().last().unwrap().timestamp_ms, 100.0);
    }

    #[test]
    fn disconnected_and_replaced_consumers_do_not_interrupt_capture() {
        let live = LiveFeed::default();
        let old = live.subscribe();
        let subscription = live.subscribe();
        assert!(matches!(old.frames.try_recv(), Err(crossbeam_channel::TryRecvError::Disconnected)));
        assert!(matches!(old.audio.try_recv(), Err(crossbeam_channel::TryRecvError::Disconnected)));
        drop(subscription);
        live.publish_frame(frame(0), 0);
        live.publish_audio(Source::System, 0, &[0.0, 0.0]);
        assert!(live.latest_frame().is_some());
        let new = live.subscribe();
        live.publish_frame(frame(1_000_000), 0);
        assert_eq!(new.frames.try_recv().unwrap().timestamp_ms, 1.0);
        live.close();
        assert!(matches!(new.frames.try_recv(), Err(crossbeam_channel::TryRecvError::Disconnected)));
        assert!(matches!(new.audio.try_recv(), Err(crossbeam_channel::TryRecvError::Disconnected)));
        assert!(matches!(live.subscribe().frames.try_recv(), Err(crossbeam_channel::TryRecvError::Disconnected)));
    }
}

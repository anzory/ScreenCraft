use crate::recorder::{Mode, Phase, Recorder};
use screencraft_capture::{StartInfo, Target};
use screencraft_control::{
    CaptureArea, CaptureBounds, LogicalBounds, RecordingCapture, RecordingOutput, Reply, Responder,
    Snapshot,
};
use screencraft_engine::{DeviceAudio, Finished};
use std::collections::HashMap;

#[cfg(all(test, windows))]
pub(crate) mod wgc_recording;
#[cfg(all(test, windows))]
mod wgc_stream_probe;

fn desktop_bounds(x: i32, y: i32, width: u32, height: u32) -> CaptureBounds {
    CaptureBounds {
        x,
        y,
        width,
        height,
        units: "physical_pixels".into(),
        origin: "virtual_desktop".into(),
    }
}

/// Preserve the source geometry resolved by the backend at startup. The
/// window may already have moved by the time the first frame arrives.
pub(crate) fn capture(
    target: &Target,
    window_title: Option<String>,
    fps: u32,
    info: &StartInfo,
    audio: DeviceAudio,
) -> RecordingCapture {
    let mode = match target {
        Target::Display(_) => Mode::Display,
        Target::Area { .. } => Mode::Area,
        Target::Window(_) => Mode::Window,
        Target::Camera { .. } => Mode::Camera,
        #[cfg(windows)]
        Target::PrivateDesktop(_) => Mode::PrivateDesktop,
    };
    let (behavior, occlusion_sensitive) = mode.capture_behavior();
    let portal = behavior == "portal";
    let pixels = info.source_pixels;
    let area = pixels.and_then(|p| p.area);
    let bounds = pixels.and_then(|p| {
        #[cfg(windows)]
        if let Some((x, y, width, height)) = p.window_bounds {
            return Some(desktop_bounds(x, y, width, height));
        }
        let (left, top) = p.display_origin?;
        let (x, y, width, height) = area?;
        Some(desktop_bounds(
            left.checked_add_unsigned(x)?,
            top.checked_add_unsigned(y)?,
            width,
            height,
        ))
    });
    let window_id = match target {
        Target::Window(id) if !portal => Some(*id),
        _ => None,
    };
    let b = info.bounds;
    RecordingCapture {
        mode: if portal { "portal" } else { mode.name() }.into(),
        audio_scope: Some(audio.scope().into()),
        audio_process_id: audio.process_id(),
        window_id,
        window_title: window_id.and(window_title),
        current_window_bounds: None,
        window_state: None,
        display_id: info.display_id,
        bounds,
        logical_bounds: pixels.map(|_| LogicalBounds {
            x: b.x,
            y: b.y,
            width: b.width,
            height: b.height,
        }),
        display_pixel_area: info
            .display_id
            .zip(area)
            .map(|(display_id, (x, y, width, height))| CaptureArea {
                display_id,
                x,
                y,
                width,
                height,
            }),
        pixels_per_point: pixels.map(|p| p.scale),
        output: RecordingOutput {
            width: info.width,
            height: info.height,
            fps,
        },
        capture_behavior: behavior.into(),
        occlusion_sensitive,
        warning: mode.capture_warning(audio),
    }
}

#[cfg(windows)]
fn update_window_status(
    capture: &mut RecordingCapture,
    status: Result<Option<(i32, i32, i32, i32)>, String>,
) {
    let (state, bounds) = match status {
        Ok(Some((x, y, w, h))) if w > 0 && h > 0 => {
            ("available", Some(desktop_bounds(x, y, w as u32, h as u32)))
        }
        Ok(None) => ("minimized", None),
        _ => ("unavailable", None),
    };
    capture.window_state = Some(state.into());
    capture.current_window_bounds = bounds;
}

struct ActiveRecording {
    id: String,
    capture: RecordingCapture,
}

/// Owned by the UI thread, alongside the recorder. IDs become visible at the first frame.
#[derive(Default)]
pub(crate) struct Sessions {
    current: Option<ActiveRecording>,
    finishing_ms: u64,
    start_waiters: Vec<Responder>,
    stop_waiters: Vec<Responder>,
    // Keep every terminal result for this app instance, including manual stops and discards.
    history: HashMap<String, Reply>,
}

impl Sessions {
    fn current_id(&self) -> Option<&str> {
        self.current.as_ref().map(|session| session.id.as_str())
    }

    pub fn status(&self, phase: Phase, elapsed_ms: f64) -> Snapshot {
        let state = match phase {
            Phase::Idle => "idle",
            Phase::Countdown => "countdown",
            Phase::Starting => "starting",
            Phase::Recording | Phase::Confirm => "recording",
            Phase::Finishing => "finishing",
        };
        Snapshot {
            state,
            recording_id: self.current_id().map(String::from),
            capture: self.current.as_ref().map(|session| session.capture.clone()),
            duration_ms: if phase == Phase::Finishing {
                self.finishing_ms
            } else {
                elapsed_ms as u64
            },
            project_path: None,
            screen_path: None,
            control: None,
        }
    }

    pub fn control_status(&self, rec: &Recorder) -> Snapshot {
        let status = self.status(rec.phase, rec.elapsed_ms());
        #[cfg(windows)]
        {
            let mut status = status;
            if let Some(capture) = status.capture.as_mut() {
                if let Some(id) = capture.window_id {
                    let live = screencraft_capture::monitors::window_status(id, rec.window_pid);
                    update_window_status(capture, live);
                }
            }
            status
        }
        #[cfg(not(windows))]
        status
    }

    pub fn validate_marker(&self, phase: Phase, id: &str, label: &str) -> Result<(), String> {
        if !matches!(phase, Phase::Recording | Phase::Confirm) || self.current_id() != Some(id) {
            return Err("A marker requires the ID of the active recording".into());
        }
        if label.trim().is_empty() || label.chars().count() > 256 {
            return Err("Marker label must contain 1 to 256 characters".into());
        }
        Ok(())
    }

    pub fn wait_for_start(&mut self, send: Responder) {
        self.start_waiters.push(send);
    }

    pub fn started(&mut self, elapsed_ms: f64, capture: RecordingCapture) {
        self.current = Some(ActiveRecording {
            id: uuid::Uuid::new_v4().to_string(),
            capture,
        });
        let reply = Reply::Ok(self.status(Phase::Recording, elapsed_ms));
        respond(&mut self.start_waiters, &reply);
    }

    pub fn start_failed(&mut self, error: &str) {
        respond(&mut self.start_waiters, &Reply::Error(error.into()));
    }

    /// Only a match against the live session can reach the GUI's Stop handler.
    pub fn request_stop(&mut self, id: &str, send: Responder) -> bool {
        if self.current_id() == Some(id) {
            self.stop_waiters.push(send);
            return true;
        }
        let reply = self.history.get(id).cloned().unwrap_or_else(|| {
            Reply::Error("Unknown recording ID in this ScreenCraft instance".into())
        });
        let _ = send.send(reply);
        false
    }

    pub fn finishing(&mut self, elapsed_ms: f64) {
        self.finishing_ms = elapsed_ms as u64;
    }

    pub fn stopped(&mut self, result: &Result<Finished, String>, discard: bool) {
        let Some(ActiveRecording { id, .. }) = self.current.take() else {
            return;
        };
        let reply = match result {
            Err(error) => Reply::Error(error.clone()),
            Ok(_) if discard => Reply::Error("The recording was discarded in ScreenCraft".into()),
            Ok(f) => match std::path::absolute(&f.package.dir) {
                Ok(project_path) => Reply::Ok(Snapshot {
                    state: "saved",
                    recording_id: Some(id.clone()),
                    duration_ms: f.duration_ms as u64,
                    screen_path: Some(project_path.join(&f.project.media.screen)),
                    project_path: Some(project_path),
                    capture: None,
                    control: None,
                }),
                Err(error) => Reply::Error(format!("Cannot resolve saved recording path: {error}")),
            },
        };
        respond(&mut self.stop_waiters, &reply);
        self.history.insert(id, reply);
    }
}

fn respond(waiters: &mut Vec<Responder>, reply: &Reply) {
    for waiter in waiters.drain(..) {
        let _ = waiter.send(reply.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use screencraft_core::project::Rect;
    use screencraft_core::project::{Media, Project};
    use screencraft_engine::Package;
    use tokio::sync::oneshot;

    fn camera() -> RecordingCapture {
        let info = StartInfo {
            width: 720,
            height: 1280,
            bounds: Rect {
                x: 0.0,
                y: 0.0,
                width: 720.0,
                height: 1280.0,
            },
            display_id: None,
            source_pixels: None,
            provides_system_audio: false,
        };
        capture(&Target::Camera { vertical: true }, None, 30, &info, DeviceAudio::Off)
    }

    #[cfg(windows)]
    #[test]
    fn window_status_tracks_moves_and_minimization_without_changing_start_or_output() {
        let mut info = StartInfo {
            width: 960,
            height: 540,
            bounds: Rect {
                x: -1600.0,
                y: -160.0,
                width: 1280.0,
                height: 720.0,
            },
            display_id: Some(2),
            source_pixels: Some(screencraft_capture::SourcePixels {
                scale: 1.5,
                window_id: Some(42),
                window_bounds: Some((-2400, -240, 1920, 1080)),
                area: Some((160, 120, 1920, 1080)),
                display_origin: Some((-2560, -360)),
            }),
            provides_system_audio: false,
        };
        let target = Target::Window(42);
        let first = capture(&target, Some("Editor".into()), 60, &info, DeviceAudio::System);
        let mut s = Sessions::default();
        let (send, mut start) = oneshot::channel();
        s.wait_for_start(send);
        assert!(s.status(Phase::Starting, 0.0).capture.is_none());
        s.started(0.0, first);
        let Reply::Ok(started) = start.try_recv().unwrap() else {
            panic!("no start")
        };
        let initial = started.capture.unwrap();
        assert_eq!(initial.mode, "window");
        assert_eq!(initial.window_id, Some(42));
        assert_eq!(initial.window_title.as_deref(), Some("Editor"));
        assert_eq!(initial.capture_behavior, "window");
        assert_eq!(initial.occlusion_sensitive, Some(false));
        let warning = initial.warning.as_ref().unwrap();
        assert!(warning.contains("Minimizing") && warning.contains("System audio"));
        let bounds = initial.bounds.as_ref().unwrap();
        assert_eq!(
            (bounds.x, bounds.y, bounds.width, bounds.height),
            (-2400, -240, 1920, 1080)
        );
        assert_eq!(initial.logical_bounds.as_ref().unwrap().width, 1280.0);
        assert_eq!(initial.pixels_per_point, Some(1.5));
        let area = initial.display_pixel_area.unwrap();
        assert_eq!((area.display_id, area.x, area.y), (2, 160, 120));
        assert_eq!(
            (
                initial.output.width,
                initial.output.height,
                initial.output.fps
            ),
            (960, 540, 60)
        );

        // A spanning window has no display-local rectangle, but still has desktop bounds.
        info.source_pixels.as_mut().unwrap().area = None;
        let spanning = capture(&target, None, 60, &info, DeviceAudio::Application(1234));
        assert_eq!(spanning.audio_scope.as_deref(), Some("application"));
        assert_eq!(spanning.audio_process_id, Some(1234));
        assert!(spanning.warning.as_deref().unwrap().contains("children"));
        assert!(spanning.display_pixel_area.is_none());
        assert_eq!(spanning.bounds.unwrap().x, bounds.x);

        let mut live = s.status(Phase::Recording, 10.0).capture.unwrap();
        update_window_status(&mut live, Ok(Some((-100, 0, 640, 800))));
        assert_eq!(live.window_state.as_deref(), Some("available"));
        let current = live.current_window_bounds.as_ref().unwrap();
        assert_eq!((current.x, current.y, current.width, current.height), (-100, 0, 640, 800));
        assert_eq!(live.bounds.as_ref().unwrap().x, -2400);
        assert_eq!((live.output.width, live.output.height), (960, 540));
        update_window_status(&mut live, Ok(None));
        assert_eq!(live.window_state.as_deref(), Some("minimized"));
        assert!(live.current_window_bounds.is_none());
        update_window_status(&mut live, Ok(Some((20, 40, 1000, 800))));
        assert_eq!(live.current_window_bounds.as_ref().unwrap().x, 20);
        update_window_status(&mut live, Err("Reused handle".into()));
        assert_eq!(live.window_state.as_deref(), Some("unavailable"));
        assert!(live.current_window_bounds.is_none());
        for phase in [Phase::Recording, Phase::Confirm, Phase::Finishing] {
            let status = s.status(phase, 20.0);
            assert_eq!(status.recording_id, started.recording_id);
            assert_eq!(
                serde_json::to_value(status.capture).unwrap(),
                serde_json::to_value(&initial).unwrap()
            );
        }
        s.stopped(&Err("discard".into()), true);
        assert!(s.status(Phase::Idle, 0.0).capture.is_none());
        s.started(0.0, camera());
        let next = s.status(Phase::Recording, 0.0).capture.unwrap();
        assert_eq!(next.mode, "camera");
        assert!(next.bounds.is_none() && next.logical_bounds.is_none() && next.warning.is_none());
    }

    #[cfg(windows)]
    #[test]
    fn display_and_area_use_the_resolved_source_instead_of_the_requested_size() {
        let info = StartInfo {
            width: 800,
            height: 600,
            bounds: Rect::default(),
            display_id: Some(4),
            source_pixels: Some(screencraft_capture::SourcePixels {
                scale: 1.0,
                window_id: None,
                window_bounds: None,
                area: Some((0, 0, 801, 601)),
                display_origin: Some((0, 0)),
            }),
            provides_system_audio: false,
        };
        for (target, mode) in [
            (Target::Display(None), "display"),
            (
                Target::Area {
                    display: None,
                    rect: Rect::default(),
                },
                "area",
            ),
        ] {
            let c = capture(&target, None, 30, &info, DeviceAudio::Off);
            assert_eq!(c.mode, mode);
            assert_eq!(c.capture_behavior, "fixed_screen_region");
            assert_eq!(c.occlusion_sensitive, Some(true));
            assert!(c.window_state.is_none() && c.current_window_bounds.is_none());
            assert_eq!(c.display_id, Some(4));
            assert_eq!(c.bounds.unwrap().width, 801);
            assert_eq!(c.output.width, 800);
            assert!(c.window_id.is_none() && c.warning.is_none());
        }
    }

    #[test]
    fn markers_belong_only_to_the_live_session() {
        let mut s = Sessions::default();
        assert!(s.validate_marker(Phase::Idle, "", "Menu").is_err());
        s.started(0.0, camera());
        let id = s.current_id().unwrap().to_owned();
        assert!(s.validate_marker(Phase::Recording, &id, "Menu").is_ok());
        assert!(s.validate_marker(Phase::Confirm, &id, "Menu").is_ok());
        assert!(s.validate_marker(Phase::Recording, &id, " ").is_err());
        assert!(s
            .validate_marker(Phase::Recording, &id, &"x".repeat(257))
            .is_err());
        assert!(s.validate_marker(Phase::Finishing, &id, "Menu").is_err());
        s.stopped(&Err("discard".into()), true);
        s.started(0.0, camera());
        assert!(s.validate_marker(Phase::Recording, &id, "Menu").is_err());
    }

    #[test]
    fn manual_stop_remains_addressable_while_the_next_session_records() {
        let mut sessions = Sessions::default();
        let (send, mut start) = oneshot::channel();
        sessions.wait_for_start(send);
        assert!(start.try_recv().is_err());
        sessions.started(12.0, camera());
        let Reply::Ok(first) = start.try_recv().unwrap() else {
            panic!("start failed")
        };
        let first = first.recording_id.unwrap();
        let package = Package::open(std::env::temp_dir().join("manual.screencraft"));
        let path = package.dir.clone();
        let finished = Finished {
            package,
            project: Project::from_recording("manual", Media::default()),
            duration_ms: 1250.0,
            frames: 38,
            encoder: "test".into(),
        };
        sessions.stopped(&Ok(finished), false); // UI Stop, with no waiting MCP client.
        sessions.started(0.0, camera());
        let next = sessions
            .status(Phase::Recording, 10.0)
            .recording_id
            .unwrap();
        assert_ne!(first, next);
        let (send, mut previous) = oneshot::channel();
        assert!(!sessions.request_stop(&first, send));
        let Reply::Ok(saved) = previous.try_recv().unwrap() else {
            panic!("saved result missing")
        };
        assert_eq!(saved.project_path.as_ref(), Some(&path));
        assert_eq!(saved.screen_path, Some(path.join("screen.mp4")));
        assert_eq!(saved.duration_ms, 1250);
        assert!(saved.capture.is_none());
        assert_eq!(sessions.current_id(), Some(next.as_str()));
        let (send, mut pending) = oneshot::channel();
        assert!(sessions.request_stop(&next, send));
        assert!(pending.try_recv().is_err());
        sessions.stopped(&Err("disk full".into()), false);
        assert!(matches!(pending.try_recv(), Ok(Reply::Error(e)) if e == "disk full"));
    }

    #[test]
    fn cancelled_countdown_answers_all_start_callers() {
        let mut sessions = Sessions::default();
        let (one, mut first) = oneshot::channel();
        let (two, mut second) = oneshot::channel();
        sessions.wait_for_start(one);
        sessions.wait_for_start(two);
        sessions.start_failed("cancelled");
        for result in [first.try_recv(), second.try_recv()] {
            assert!(matches!(result, Ok(Reply::Error(e)) if e == "cancelled"));
        }
        assert!(sessions.current.is_none());
    }
}

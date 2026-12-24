use crate::recorder::{Mode, Phase};
use screencraft_capture::{StartInfo, Target};
use screencraft_control::{
    CaptureArea, CaptureBounds, LogicalBounds, RecordingCapture, RecordingOutput, Reply, Responder,
    Snapshot,
};
use screencraft_engine::Finished;
use std::collections::HashMap;

/// Use the backend's resolved crop. Re-querying a window here could already
/// describe a different rectangle from the one delivering frames.
pub(crate) fn capture(
    target: &Target,
    window_title: Option<String>,
    fps: u32,
    info: &StartInfo,
) -> RecordingCapture {
    let mode = match target {
        Target::Display(_) => Mode::Display,
        Target::Area { .. } => Mode::Area,
        Target::Window(_) => Mode::Window,
        Target::Camera { .. } => Mode::Camera,
        #[cfg(windows)]
        Target::PrivateDesktop(_) => Mode::PrivateDesktop,
    };
    let portal = cfg!(target_os = "linux") && mode != Mode::Camera;
    let (behavior, occlusion_sensitive) = match mode {
        Mode::Camera => ("camera", Some(false)),
        #[cfg(windows)]
        Mode::PrivateDesktop => ("published_canvas", Some(false)),
        _ if portal => ("portal", None),
        Mode::Window if cfg!(target_os = "macos") => ("window", Some(false)),
        _ => ("fixed_screen_region", Some(true)),
    };
    let pixels = info.source_pixels;
    let area = pixels.and_then(|p| p.area);
    let bounds = pixels.and_then(|p| {
        let (left, top) = p.display_origin?;
        let (x, y, width, height) = area?;
        Some(CaptureBounds {
            x: left.checked_add_unsigned(x)?,
            y: top.checked_add_unsigned(y)?,
            width,
            height,
            units: "physical_pixels".into(),
            origin: "virtual_desktop".into(),
        })
    });
    let window_id = match target {
        Target::Window(id) if !portal => Some(*id),
        _ => None,
    };
    let b = info.bounds;
    RecordingCapture {
        mode: if portal { "portal" } else { mode.name() }.into(),
        window_id,
        window_title: window_id.and(window_title),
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
        warning: mode.capture_warning(),
    }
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
        capture(&Target::Camera { vertical: true }, None, 30, &info)
    }

    #[cfg(windows)]
    #[test]
    fn frozen_windows_crop_is_shared_by_start_and_status_until_stop() {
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
                area: Some((160, 120, 1920, 1080)),
                display_origin: Some((-2560, -360)),
            }),
            provides_system_audio: false,
        };
        let target = Target::Window(42);
        let first = capture(&target, Some("Editor".into()), 60, &info);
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
        assert_eq!(initial.capture_behavior, "fixed_screen_region");
        assert_eq!(initial.occlusion_sensitive, Some(true));
        assert!(initial.warning.as_ref().unwrap().contains("Overlapping"));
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

        // A subsequent lookup can see a different position. The session must not.
        info.source_pixels.as_mut().unwrap().area = Some((0, 0, 1920, 1080));
        let moved = capture(&target, None, 60, &info);
        assert_ne!(moved.bounds.unwrap().x, bounds.x);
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
            let c = capture(&target, None, 30, &info);
            assert_eq!(c.mode, mode);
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

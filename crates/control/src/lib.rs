//! Each local connection carries one newline-delimited JSON request and reply.
//! All recording decisions run on the desktop UI thread.
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{io, path::PathBuf, sync::mpsc, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::oneshot;

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub mod instance;

mod stream;
pub use stream::*;
mod marker_export;
pub use marker_export::*;
mod stills;
pub use stills::*;
mod guided;
pub use guided::*;

const MAX_FRAME: u64 = 1024 * 1024;
const OPEN_TIMEOUT: Duration = Duration::from_secs(2);
const CLOSED_APP: &str =
    "Cannot connect to ScreenCraft. Open the desktop app and select \"Allow agent recording\" on the recorder bar.";

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Start,
    Status,
    AddMarker(MarkerParams),
    Stop {
        recording_id: String,
    },
    ListStreamProfiles,
    GetStreamSetup,
    GetStreamStatus,
    StartStream(StartStream),
    StopStream(StreamId),
    SetStreamAudio(StreamAudio),
    GetStreamPreview(StreamId),
    GetCaptureSetup,
    PreviewCapture,
    TakeScreenshot(ScreenshotParams),
    ExportMarkerScreenshots(ExportMarkerParams),
    ListDisplays(ListDisplaysParams),
    SetCaptureArea(CaptureArea),
    ListWindows(ListWindowsParams),
    SetCaptureWindow(CaptureWindow),
    ExportGuidedVariants(GuidedExportParams),
}

#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ListDisplaysParams {}

#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ListWindowsParams {
    /// Case-insensitive substring in the window title, app or process name, or decimal PID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct CaptureWindow {
    /// Window ID returned by list_windows.
    #[cfg_attr(feature = "schemars", schemars(range(min = 0, max = 4_294_967_295u32)))]
    pub window_id: u32,
    /// Send the PID from list_windows when available to guard against reused window IDs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schemars", schemars(range(min = 0, max = 4_294_967_295u32)))]
    pub process_id: Option<u32>,
    /// Windows only. Restrict already enabled device audio to this process tree.
    /// Requires process_id. False or omitted leaves the current scope unchanged.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub application_audio_only: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct LogicalBounds { pub x: f64, pub y: f64, pub width: f64, pub height: f64 }

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct VideoSize { pub width: u32, pub height: u32 }

/// Physical source pixels, including negative offsets on a multi-monitor desktop.
/// The right and bottom edges are exclusive.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct CaptureBounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub units: String,
    pub origin: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct RecordingOutput {
    pub width: u32,
    pub height: u32,
    /// Configured recording cadence, independent of source frame arrival times.
    pub fps: u32,
}

/// Geometry at start and fixed encoder output, plus optional live Windows window status.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct RecordingCapture {
    pub mode: String,
    /// Device audio at start: off, system or application. Independent of microphone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_scope: Option<String>,
    /// Root of the captured process tree for application audio on Windows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_process_id: Option<u32>,
    pub window_id: Option<u32>,
    pub window_title: Option<String>,
    pub display_id: Option<u32>,
    /// Physical pixels from the virtual desktop origin on Windows at start.
    pub bounds: Option<CaptureBounds>,
    /// Current physical window bounds at query time, not the timestamp of a video frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_window_bounds: Option<CaptureBounds>,
    /// Windows window source: available, minimized, or unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_state: Option<String>,
    /// Global logical desktop points at start, when available.
    pub logical_bounds: Option<LogicalBounds>,
    /// Physical pixels relative to the selected display's top-left corner.
    pub display_pixel_area: Option<CaptureArea>,
    pub pixels_per_point: Option<f64>,
    /// Encoded video dimensions after scaling.
    pub output: RecordingOutput,
    pub capture_behavior: String,
    /// Whether other windows covering this source can appear in the recording.
    pub occlusion_sensitive: Option<bool>,
    pub warning: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct CaptureSetup {
    pub mode: String,
    /// Device audio selection: off, system or application. Independent of microphone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_scope: Option<String>,
    /// Root of the selected process tree, including child processes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_process_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_behavior: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occlusion_sensitive: Option<bool>,
    pub window_id: Option<u32>,
    pub window_title: Option<String>,
    pub display_id: Option<u32>,
    /// Global logical desktop points.
    pub logical_bounds: Option<LogicalBounds>,
    /// Physical pixels relative to this display's top-left corner.
    pub display_pixel_area: Option<CaptureArea>,
    pub pixels_per_point: Option<f64>,
    pub expected_video_pixels: Option<VideoSize>,
    pub fps: u32,
    pub microphone: bool,
    pub microphone_id: Option<String>,
    pub camera: bool,
    pub camera_id: Option<String>,
    /// Whether a device-audio track is enabled. Check audio_scope for its source.
    pub system_audio: bool,
    /// Why the selected source geometry is unavailable, e.g. no window has been selected.
    pub source_error: Option<String>,
    /// Source-specific caveat to consider before recording.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CapturePreview {
    pub jpeg_base64: String,
    pub width: u32,
    pub height: u32,
    pub source_width: u32,
    pub source_height: u32,
}

#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct MarkerParams {
    pub recording_id: String,
    /// Nonempty label, up to 256 characters.
    pub label: String,
    /// Save a lossless still of the current source alongside the marker.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub screenshot: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct MarkerResult {
    pub recording_id: String,
    pub label: String,
    /// Milliseconds since the first video frame.
    pub timestamp_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot: Option<SavedStill>,
    /// A failed screenshot does not roll back an already created marker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot_error: Option<String>,
}

/// A rectangle in physical pixels relative to the selected display's top-left corner.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct CaptureArea {
    /// Display ID returned by list_displays.
    #[cfg_attr(feature = "schemars", schemars(range(min = 0, max = 4_294_967_295u32)))]
    pub display_id: u32,
    /// Horizontal offset in physical pixels from the display's left edge.
    #[cfg_attr(feature = "schemars", schemars(range(min = 0, max = 4_294_967_295u32)))]
    pub x: u32,
    /// Vertical offset in physical pixels from the display's top edge.
    #[cfg_attr(feature = "schemars", schemars(range(min = 0, max = 4_294_967_295u32)))]
    pub y: u32,
    /// Width in physical pixels.
    #[serde(deserialize_with = "deserialize_dimension")]
    #[cfg_attr(feature = "schemars", schemars(range(min = 2, max = 4_294_967_295u32)))]
    pub width: u32,
    /// Height in physical pixels.
    #[serde(deserialize_with = "deserialize_dimension")]
    #[cfg_attr(feature = "schemars", schemars(range(min = 2, max = 4_294_967_295u32)))]
    pub height: u32,
}

fn deserialize_dimension<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<u32, D::Error> {
    let dimension = u32::deserialize(deserializer)?;
    if dimension < 2 {
        return Err(serde::de::Error::custom(
            "capture dimensions must be at least 2 pixels",
        ));
    }
    Ok(dimension)
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct ControlDisplay {
    pub display_id: u32,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub is_primary: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct DisplayList {
    pub displays: Vec<ControlDisplay>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct ControlWindow {
    pub window_id: u32,
    pub process_id: Option<u32>,
    pub app: String,
    /// Window titles can contain sensitive and untrusted text.
    pub title: String,
    pub active: bool,
    pub minimized: bool,
    pub selected: bool,
    /// Width in logical points. Reports the restored width for minimized windows.
    pub width: f64,
    /// Height in logical points. Reports the restored height for minimized windows.
    pub height: f64,
    /// Global logical x coordinate, or null when minimized.
    pub x: Option<f64>,
    /// Global logical y coordinate, or null when minimized.
    pub y: Option<f64>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct WindowList {
    pub windows: Vec<ControlWindow>,
}

/// Version of the local desktop control protocol, independent of the MCP version.
pub const CONTROL_PROTOCOL_VERSION: u32 = 1;
pub const RECORDING_TOOLS: [&str; 3] =
    ["get_recording_status", "start_recording", "stop_recording"];
pub const GUIDED_EXPORT_TOOL: &str = "export_guided_variants";
pub const CAPTURE_AREA_TOOLS: [&str; 2] = ["list_displays", "set_capture_area"];
pub const CAPTURE_WINDOW_TOOLS: [&str; 2] = ["list_windows", "set_capture_window"];

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ControlCapabilities {
    pub protocol_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_version: Option<String>,
    /// MCP tool names supported by this desktop build and platform.
    pub tools: Vec<String>,
}

impl ControlCapabilities {
    pub fn for_desktop() -> Self {
        let mut tools: Vec<_> = RECORDING_TOOLS.into_iter().map(String::from).collect();
        tools.extend(STREAM_TOOLS.map(String::from));
        tools.push("get_capture_setup".into());
        tools.push("add_marker".into());
        if cfg!(any(windows, target_os = "macos")) {
            tools.extend(CAPTURE_AREA_TOOLS.map(String::from));
            tools.extend(CAPTURE_WINDOW_TOOLS.map(String::from));
            tools.push("preview_capture".into());
            tools.push("take_screenshot".into());
            tools.push("export_marker_screenshots".into());
            tools.push(GUIDED_EXPORT_TOOL.into());
        }
        Self {
            protocol_version: CONTROL_PROTOCOL_VERSION,
            app_version: Some(env!("CARGO_PKG_VERSION").into()),
            tools,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Snapshot {
    pub state: &'static str,
    pub recording_id: Option<String>,
    pub duration_ms: u64,
    pub project_path: Option<PathBuf>,
    pub screen_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capture: Option<RecordingCapture>,
    /// Only the read-only status query carries capability discovery.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub control: Option<ControlCapabilities>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    Ok(Snapshot),
    Setup(CaptureSetup),
    StreamSetup(StreamSetup),
    StreamStatus(StreamStatus),
    Preview(CapturePreview),
    Screenshot(ScreenshotResult),
    MarkerExport(MarkerExportResult),
    Marker(MarkerResult),
    Displays(DisplayList),
    Windows(WindowList),
    CaptureArea(CaptureArea),
    GuidedExport(GuidedExportResult),
    Error(String),
}

pub type Responder = oneshot::Sender<Reply>;
pub type Command = (Request, Responder);

pub struct Listener {
    pub commands: mpsc::Receiver<Command>,
    shutdown: Option<oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<io::Result<()>>>,
}

impl Listener {
    pub fn spawn(wake_ui: impl Fn() + Send + Sync + 'static) -> io::Result<Self> {
        let (send, commands) = mpsc::channel();
        let (shutdown, done) = oneshot::channel();
        let (ready, started) = mpsc::sync_channel(1);
        let dispatch: Dispatch = std::sync::Arc::new(move |command| {
            send.send(command)
                .map_err(|_| io::Error::other("ScreenCraft closed"))?;
            wake_ui();
            Ok(())
        });
        let thread = std::thread::Builder::new()
            .name("screencraft-control".into())
            .spawn(move || {
                let run = || -> io::Result<()> {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()?;
                    runtime.block_on(async {
                        let ready = move || {
                            let _ = ready.send(());
                        };
                        #[cfg(windows)]
                        let accept = windows::listen(dispatch, ready);
                        #[cfg(unix)]
                        let accept = unix::listen(dispatch, ready);
                        tokio::select! { result = accept => result, _ = done => Ok(()) }
                    })
                };
                let result = run();
                if let Err(e) = &result {
                    log::error!(target: "screencraft", "local recording control unavailable, {:?}, OS code {:?}", e.kind(), e.raw_os_error());
                    eprintln!("ScreenCraft local recording control unavailable: {e}");
                }
                result
            })?;
        if started.recv().is_err() {
            return Err(match thread.join() {
                Ok(Err(error)) => error,
                _ => io::Error::other("ScreenCraft control listener exited during startup"),
            });
        }
        Ok(Self {
            commands,
            shutdown: Some(shutdown),
            thread: Some(thread),
        })
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        // Wait for the worker to drop its runtime, including outstanding connections.
        // This releases the endpoint before a replacement listener is started.
        self.shutdown.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

type Dispatch = std::sync::Arc<dyn Fn(Command) -> io::Result<()> + Send + Sync>;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ClientReply<T> {
    Ok(T),
    Setup(T),
    StreamSetup(T),
    StreamStatus(T),
    Preview(T),
    Screenshot(T),
    MarkerExport(T),
    Marker(T),
    Displays(T),
    Windows(T),
    CaptureArea(T),
    GuidedExport(T),
    Error(String),
}

/// Submit a request to the same-user desktop app. Dropping this future closes its connection.
/// A pending response may take as long as it takes the desktop app to save the recording.
pub async fn request<T: DeserializeOwned>(request: &Request) -> io::Result<T> {
    #[cfg(windows)]
    let stream = windows::connect();
    #[cfg(unix)]
    let stream = unix::connect();
    let mut stream = tokio::time::timeout(OPEN_TIMEOUT, stream)
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, CLOSED_APP))??;
    let frame = encode_frame(request)?;
    tokio::time::timeout(OPEN_TIMEOUT, stream.write_all(&frame))
        .await
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::TimedOut,
                "ScreenCraft did not accept the request",
            )
        })??;
    let data = read_frame(&mut BufReader::new(stream.take(MAX_FRAME + 1))).await?;
    match serde_json::from_slice::<ClientReply<T>>(&data)? {
        ClientReply::Ok(data) | ClientReply::StreamSetup(data) | ClientReply::StreamStatus(data) | ClientReply::MarkerExport(data) | ClientReply::Screenshot(data) | ClientReply::GuidedExport(data) | ClientReply::Marker(data) | ClientReply::Preview(data) | ClientReply::Setup(data) | ClientReply::Displays(data) | ClientReply::Windows(data) | ClientReply::CaptureArea(data) => {
            Ok(data)
        }
        ClientReply::Error(error) => Err(io::Error::other(error)),
    }
}

fn encode_frame(value: &impl Serialize) -> io::Result<Vec<u8>> {
    let mut data = serde_json::to_vec(value)?;
    data.push(b'\n');
    if data.len() as u64 > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "ScreenCraft control frame is too large",
        ));
    }
    Ok(data)
}

async fn read_frame(reader: &mut (impl tokio::io::AsyncBufRead + Unpin)) -> io::Result<Vec<u8>> {
    let mut line = Vec::new();
    reader.read_until(b'\n', &mut line).await?;
    if line.len() as u64 > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "ScreenCraft control frame is too large",
        ));
    }
    if !line.ends_with(b"\n") {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "ScreenCraft closed the connection before sending a complete message",
        ));
    }
    Ok(line)
}

async fn serve(mut stream: impl AsyncRead + AsyncWrite + Unpin, dispatch: Dispatch) {
    let mut reader = BufReader::new((&mut stream).take(MAX_FRAME + 1));
    let Ok(Ok(line)) = tokio::time::timeout(Duration::from_secs(5), read_frame(&mut reader)).await
    else {
        return;
    };
    let reply = match serde_json::from_slice::<Request>(&line) {
        Ok(request) => {
            let (send, receive) = oneshot::channel();
            tokio::select! {
                biased;
                // This connection carries just one request. EOF drops the queued responder.
                _ = reader.read_u8() => return,
                reply = async {
                    dispatch((request, send)).ok()?;
                    receive.await.ok()
                } => match reply {
                    Some(answer) => answer,
                    None => return,
                },
            }
        }
        Err(e) => Reply::Error(format!("Invalid ScreenCraft request: {e}")),
    };
    if let Ok(bytes) = encode_frame(&reply) {
        let _ = tokio::time::timeout(OPEN_TIMEOUT, stream.write_all(&bytes)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn status_advertises_platform_tools_in_a_legacy_readable_reply() {
        let reply = Reply::Ok(Snapshot {
            state: "idle",
            recording_id: None,
            duration_ms: 0,
            project_path: None,
            screen_path: None,
            capture: None,
            control: Some(ControlCapabilities::for_desktop()),
        });
        let wire = encode_frame(&reply).unwrap();
        #[derive(Deserialize)]
        struct LegacyStatus {
            state: String,
            duration_ms: u64,
        }
        let ClientReply::Ok(legacy) =
            serde_json::from_slice::<ClientReply<LegacyStatus>>(&wire).unwrap()
        else {
            panic!("expected a status reply");
        };
        assert_eq!((legacy.state.as_str(), legacy.duration_ms), ("idle", 0));
        let wire: serde_json::Value = serde_json::from_slice(&wire).unwrap();
        let advertised: ControlCapabilities =
            serde_json::from_value(wire["ok"]["control"].clone()).unwrap();
        assert_eq!(advertised.protocol_version, CONTROL_PROTOCOL_VERSION);
        assert!(RECORDING_TOOLS
            .iter()
            .all(|tool| advertised.tools.iter().any(|name| name == tool)));
        for tool in CAPTURE_AREA_TOOLS {
            assert_eq!(
                advertised.tools.iter().any(|name| name == tool),
                cfg!(any(windows, target_os = "macos"))
            );
        }
    }

    #[test]
    fn guided_export_deserializes_nested_request_and_rejects_unknown_card_fields() {
        let advertises = ControlCapabilities::for_desktop().tools.iter().any(|t| t == GUIDED_EXPORT_TOOL);
        assert_eq!(advertises, cfg!(any(windows, target_os = "macos")));
        let mut wire = json!({
            "command": "export_guided_variants", "output_name": "Guides", "variants": [{
                "locale": "en", "cues": [{"source_ms": 600, "resume_ms": 800,
                    "anchor": {"x": 0.2, "y": 0.5}, "cards": [{"text": "Save", "hold_ms": 750}]}],
                "cover": {"cue_index": 0, "card_index": 0}
            }]
        });
        let Request::ExportGuidedVariants(request) = serde_json::from_value(wire.clone()).unwrap() else {
            panic!("expected a guided export request");
        };
        assert_eq!(request.variants[0].cues[0].resume_ms, Some(800));
        wire["variants"][0]["cues"][0]["cards"][0]["unsafe"] = json!(true);
        assert!(serde_json::from_value::<Request>(wire).is_err());
    }

    #[test]
    fn window_requests_use_flat_arguments_and_reject_invalid_fields() {
        let list = json!({"command": "list_windows", "query": "Editor"});
        assert_eq!(
            serde_json::to_value(Request::ListWindows(ListWindowsParams {
                query: Some("Editor".into()),
            }))
            .unwrap(),
            list
        );
        assert!(matches!(
            serde_json::from_value(list).unwrap(),
            Request::ListWindows(ListWindowsParams { query: Some(query) }) if query == "Editor"
        ));
        assert!(matches!(
            serde_json::from_value(json!({"command": "list_windows"})).unwrap(),
            Request::ListWindows(ListWindowsParams { query: None })
        ));

        let window = CaptureWindow {
            window_id: 42,
            process_id: Some(81),
            application_audio_only: false,
        };
        let select = json!({"command": "set_capture_window", "window_id": 42, "process_id": 81});
        assert_eq!(
            serde_json::to_value(Request::SetCaptureWindow(window)).unwrap(),
            select
        );
        assert!(matches!(
            serde_json::from_value(select).unwrap(),
            Request::SetCaptureWindow(decoded) if decoded == window
        ));
        assert!(matches!(
            serde_json::from_value(json!({"command": "set_capture_window", "window_id": 42})).unwrap(),
            Request::SetCaptureWindow(CaptureWindow { window_id: 42, process_id: None, application_audio_only: false })
        ));
        let isolated = CaptureWindow { application_audio_only: true, ..window };
        let wire = serde_json::to_value(Request::SetCaptureWindow(isolated)).unwrap();
        assert_eq!(wire["application_audio_only"], true);
        assert!(matches!(serde_json::from_value(wire).unwrap(), Request::SetCaptureWindow(w) if w == isolated));

        for invalid in [
            json!({"command": "list_windows", "query": 81}),
            json!({"command": "list_windows", "title": "Editor"}),
            json!({"command": "set_capture_window", "process_id": 81}),
            json!({"command": "set_capture_window", "window_id": -1}),
            json!({"command": "set_capture_window", "window_id": 42, "process_id": "81"}),
            json!({"command": "set_capture_window", "window_id": 42, "process_id": 4_294_967_296u64}),
            json!({"command": "set_capture_window", "window_id": 42, "focus": true}),
            json!({"command": "set_capture_window", "window_id": 42, "application_audio_only": "yes"}),
        ] {
            assert!(serde_json::from_value::<Request>(invalid).is_err());
        }
    }

    #[test]
    fn window_list_wire_preserves_minimized_geometry_and_identity() {
        let result = serde_json::to_value(Reply::Windows(WindowList {
            windows: vec![ControlWindow {
                window_id: 42,
                process_id: Some(81),
                app: "Example".into(),
                title: "Editor".into(),
                active: false,
                minimized: true,
                selected: true,
                width: 640.5,
                height: 480.0,
                x: None,
                y: None,
            }],
        }))
        .unwrap();
        assert_eq!(
            result,
            json!({"windows": {"windows": [{
                "window_id": 42, "process_id": 81, "app": "Example", "title": "Editor",
                "active": false, "minimized": true, "selected": true,
                "width": 640.5, "height": 480.0, "x": null, "y": null
            }]}})
        );
        assert!(matches!(
            serde_json::from_value::<ClientReply<WindowList>>(result).unwrap(),
            ClientReply::Windows(decoded) if decoded.windows[0].process_id == Some(81)
        ));
    }

    #[test]
    fn window_tools_are_advertised_on_windows_and_macos() {
        let capabilities = ControlCapabilities::for_desktop();
        for name in CAPTURE_WINDOW_TOOLS {
            assert_eq!(
                capabilities.tools.iter().any(|tool| tool == name),
                cfg!(any(windows, target_os = "macos"))
            );
        }
    }

    #[test]
    fn capture_area_wire_round_trip_preserves_the_rectangle() {
        let area = CaptureArea {
            display_id: 42,
            x: 0,
            y: 120,
            width: 640,
            height: 480,
        };
        let expected = json!({
            "command": "set_capture_area", "display_id": 42, "x": 0, "y": 120,
            "width": 640, "height": 480
        });
        assert_eq!(
            serde_json::to_value(Request::SetCaptureArea(area)).unwrap(),
            expected
        );
        assert!(matches!(
            serde_json::from_value(expected).unwrap(),
            Request::SetCaptureArea(decoded) if decoded == area
        ));
        let result = serde_json::to_value(Reply::CaptureArea(area)).unwrap();
        assert!(matches!(
            serde_json::from_value::<ClientReply<CaptureArea>>(result).unwrap(),
            ClientReply::CaptureArea(decoded) if decoded == area
        ));
    }

    #[test]
    fn capture_area_wire_rejects_invalid_values_and_unknown_fields() {
        let valid = json!({
            "command": "set_capture_area", "display_id": 42, "x": 0, "y": 120,
            "width": 640, "height": 480
        });
        for (field, value) in [
            ("display_id", json!(-1)),
            ("x", json!(1.5)),
            ("y", json!(u64::from(u32::MAX) + 1)),
            ("width", json!(1)),
            ("height", json!(0)),
            ("other", json!(true)),
        ] {
            let mut invalid = valid.clone();
            invalid[field] = value;
            assert!(
                serde_json::from_value::<Request>(invalid).is_err(),
                "{field}"
            );
        }
    }

    #[test]
    fn display_list_wire_has_no_arguments_and_returns_display_dimensions() {
        let expected = json!({"command": "list_displays"});
        assert_eq!(
            serde_json::to_value(Request::ListDisplays(ListDisplaysParams {})).unwrap(),
            expected
        );
        assert!(matches!(
            serde_json::from_value(expected).unwrap(),
            Request::ListDisplays(_)
        ));
        assert!(serde_json::from_value::<Request>(
            json!({"command": "list_displays", "other": true})
        )
        .is_err());
        let result = serde_json::to_value(Reply::Displays(DisplayList {
            displays: vec![ControlDisplay {
                display_id: 42,
                name: "Example".into(),
                width: 1920,
                height: 1080,
                is_primary: true,
            }],
        }))
        .unwrap();
        assert_eq!(
            result,
            json!({"displays": {"displays": [{
                "display_id": 42, "name": "Example", "width": 1920,
                "height": 1080, "is_primary": true
            }]}})
        );
        assert!(matches!(
            serde_json::from_value::<ClientReply<DisplayList>>(result).unwrap(),
            ClientReply::Displays(decoded) if decoded.displays[0].display_id == 42
        ));
    }
}

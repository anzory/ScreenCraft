#[cfg(windows)]
mod app_tools;
mod bench;

use rmcp::{
    handler::server::wrapper::Parameters,
    model::{
        Implementation, ListToolsResult, PaginatedRequestParams,
        ServerCapabilities, ServerConfig, Tool,
    },
    service::RequestContext,
    tool, tool_handler, tool_router, ErrorData, Json, RoleServer, ServerHandler, ServiceExt,
};
#[cfg(not(windows))]
use rmcp::{model::{CacheScope, ProtocolVersion}, Peer};
use schemars::JsonSchema;
use screencraft_control::{
    CaptureArea, CaptureSetup, CaptureWindow, ControlCapabilities, DisplayList, GuidedExportParams,
    GuidedExportResult, ListDisplaysParams, ListWindowsParams, RecordingCapture, Request, WindowList,
    GUIDED_EXPORT_TOOL,
    CONTROL_PROTOCOL_VERSION, RECORDING_TOOLS,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::{
    process::ExitCode,
    sync::LazyLock,
    time::Duration,
};
#[cfg(not(windows))]
use std::sync::Arc;
#[cfg(not(windows))]
use tokio::sync::Mutex;

const USAGE: &str = "Usage: screencraft-cli mcp";
const PROBE_TIMEOUT: Duration = Duration::from_secs(1);
#[cfg(not(windows))]
const PROBE_INTERVAL: Duration = Duration::from_secs(2);
static TOOL_CATALOG: LazyLock<Vec<Tool>> = LazyLock::new(|| {
    let mut tools = RecordingServer::server_router().list_all();
    tools.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    tools
});

#[derive(Clone, Default)]
struct RecordingServer {
    #[cfg(not(windows))]
    last_tools: Arc<Mutex<Option<Vec<&'static str>>>>,
    bench: bench::Manager,
}

#[derive(Deserialize, Serialize, JsonSchema)]
struct RecordingStatus {
    state: String,
    recording_id: Option<String>,
    duration_ms: u64,
    project_path: Option<String>,
    screen_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    capture: Option<RecordingCapture>,
}

#[derive(Deserialize)]
struct DesktopStatus {
    #[serde(flatten)]
    recording: RecordingStatus,
    control: Option<ControlCapabilities>,
}

enum ControlAccess {
    Connected(DesktopStatus),
    Unavailable(String),
    Incompatible(ControlCapabilities),
}

impl ControlAccess {
    fn from_status(status: DesktopStatus) -> Self {
        if let Some(control) = &status.control {
            if control.protocol_version != CONTROL_PROTOCOL_VERSION {
                return Self::Incompatible(control.clone());
            }
        }
        Self::Connected(status)
    }

    fn offers(&self, name: &str) -> bool {
        match self {
            Self::Connected(DesktopStatus {
                control: Some(control),
                ..
            }) => control.tools.iter().any(|tool| tool == name),
            Self::Connected(_) | Self::Unavailable(_) => RECORDING_TOOLS.contains(&name),
            Self::Incompatible(_) => false,
        }
    }

    #[cfg(not(windows))]
    fn visible(&self, name: &str, platform_tools: &[String], has_bench: bool) -> bool {
        if bench::TOOLS.contains(&name) {
            has_bench
        } else {
            platform_tools.iter().any(|tool| tool == name) && self.offers(name)
        }
    }

    fn require(self, name: &str) -> Result<RecordingStatus, String> {
        let offered = self.offers(name);
        match self {
            Self::Connected(status) if offered => Ok(status.recording),
            Self::Connected(_) => Err(format!(
                "The running ScreenCraft desktop app does not support {name}. Check the desktop app version and platform."
            )),
            Self::Unavailable(error) => Err(error),
            Self::Incompatible(control) => Err(format!(
                "The ScreenCraft desktop app uses control protocol {}, but this CLI supports {CONTROL_PROTOCOL_VERSION}. Use matching versions of ScreenCraft and screencraft-cli.",
                control.protocol_version,
            )),
        }
    }
}

async fn probe_control() -> ControlAccess {
    match tokio::time::timeout(PROBE_TIMEOUT, screencraft_control::request(&Request::Status)).await {
        Ok(Ok(status)) => ControlAccess::from_status(status),
        Ok(Err(error)) => ControlAccess::Unavailable(error.to_string()),
        Err(_) => ControlAccess::Unavailable(
            "ScreenCraft did not answer the control status request. Open the desktop app and select \"Allow agent recording\" on the recorder bar."
                .into(),
        ),
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct StopParams {
    /// The ID returned by ScreenCraft, including a session already stopped in the app.
    #[schemars(length(min = 1))]
    recording_id: String,
}

#[tool_router]
impl RecordingServer {
    /// List installed synthetic checks. No desktop app, capture devices or recording permission needed.
    #[tool(annotations(read_only_hint = true, open_world_hint = false))]
    async fn list_bench_scenarios(&self) -> Result<Json<bench::Scenarios>, String> {
        bench::scenarios().map(Json)
    }

    /// Start a bounded background check. Defaults to audio. Poll get_bench_status with the returned run_id.
    #[tool(annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = false))]
    async fn start_bench(&self, Parameters(p): Parameters<bench::Start>) -> Result<Json<bench::Status>, String> {
        self.bench.start(p).await.map(Json)
    }

    /// Get a benchmark stage, audio case progress and the latest resource measurements.
    #[tool(annotations(read_only_hint = true, open_world_hint = false))]
    async fn get_bench_status(&self, Parameters(p): Parameters<bench::Query>) -> Result<Json<bench::Status>, String> {
        self.bench.status(p.run_id).await.map(Json)
    }

    /// Stop only the run started by this MCP session. Other recordings and streams are unaffected.
    #[tool(annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false))]
    async fn stop_bench(&self, Parameters(p): Parameters<bench::ById>) -> Result<Json<bench::Status>, String> {
        self.bench.stop(&p.run_id).await.map(Json)
    }

    /// Retrieve a completed, stopped or incomplete benchmark by run_id, including its measurements.
    #[tool(annotations(read_only_hint = true, open_world_hint = false))]
    async fn get_bench_report(&self, Parameters(p): Parameters<bench::ById>) -> Result<Json<bench::Run>, String> {
        self.bench.report(p.run_id).await.map(Json)
    }

    /// List saved benchmark summaries on this computer, newest first.
    #[tool(annotations(read_only_hint = true, open_world_hint = false))]
    async fn list_bench_reports(&self, Parameters(p): Parameters<bench::List>) -> Result<Json<bench::Reports>, String> {
        bench::list(p).await.map(Json)
    }

    /// Before starting, call get_capture_setup to check the source, bounds, source_error and warning.
    /// On Windows, capture_behavior "window" follows the selected window even when covered.
    /// With older apps, missing behavior may mean a fixed desktop crop. Area mode records
    /// everything visible in a fixed region. Check audio_scope before recording. "application"
    /// includes the window owner's process tree, "system" includes other applications.
    /// Check that the source is safe to record. This tool waits for the first frame and returns
    /// the recording ID and initial geometry when available. Repeated starts share the active session.
    #[tool(annotations(
        destructive_hint = true,
        idempotent_hint = true,
        open_world_hint = false
    ))]
    async fn start_recording(
        &self,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<RecordingStatus>, String> {
        run_request("start_recording", Request::Start, context).await
    }

    /// Get the current recording state, recording ID, elapsed duration, and any saved paths.
    /// In capture, bounds and display information describe the start. Output dimensions stay fixed.
    /// For window capture on Windows, check window_state and current_window_bounds at query time.
    /// audio_scope and audio_process_id describe the audio source selected at start.
    /// Minimized windows pause video updates while audio can continue. Closing the window ends capture.
    #[tool(annotations(read_only_hint = true, open_world_hint = false))]
    async fn get_recording_status(
        &self,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<RecordingStatus>, String> {
        tokio::select! {
            biased;
            _ = context.ct.cancelled() => Err("The MCP request was cancelled.".into()),
            access = probe_control() => access.require("get_recording_status").map(Json),
        }
    }

    /// Mark an event on the active source-video timeline. Each call creates a marker in the saved project.
    #[tool(annotations(destructive_hint = false, idempotent_hint = false, open_world_hint = false))]
    async fn add_marker(
        &self,
        Parameters(params): Parameters<screencraft_control::MarkerParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<screencraft_control::MarkerResult>, String> {
        run_request("add_marker", Request::AddMarker(params), context).await
    }

    /// Stop this session or retrieve its saved result. Returns the project directory and screen.mp4 paths.
    #[tool(annotations(
        destructive_hint = true,
        idempotent_hint = true,
        open_world_hint = false
    ))]
    async fn stop_recording(
        &self,
        Parameters(StopParams { recording_id }): Parameters<StopParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<RecordingStatus>, String> {
        if recording_id.trim().is_empty() {
            return Err("recording_id must contain a recording ID.".into());
        }
        run_request("stop_recording", Request::Stop { recording_id }, context).await
    }

    /// List available profiles without endpoints or credentials.
    #[tool(annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false))]
    async fn list_stream_profiles(&self, ctx: RequestContext<RoleServer>) -> Result<Json<screencraft_control::StreamSetup>, String> {
        run_request("list_stream_profiles", Request::ListStreamProfiles, ctx).await
    }

    /// Inspect the selected streaming profile, capture settings and separate agent permission.
    #[tool(annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false))]
    async fn get_stream_setup(&self, ctx: RequestContext<RoleServer>) -> Result<Json<screencraft_control::StreamSetup>, String> {
        run_request("get_stream_setup", Request::GetStreamSetup, ctx).await
    }

    /// Read live output status. Starting and reconnecting are not live yet.
    #[tool(annotations(read_only_hint = true, destructive_hint = false, open_world_hint = false))]
    async fn get_stream_status(&self, ctx: RequestContext<RoleServer>) -> Result<Json<screencraft_control::StreamStatus>, String> {
        run_request("get_stream_status", Request::GetStreamStatus, ctx).await
    }

    /// Start the explicitly authorized profile. Poll get_stream_status for live or failed.
    #[tool(annotations(read_only_hint = false, destructive_hint = true, open_world_hint = true))]
    async fn start_stream(&self, Parameters(p): Parameters<screencraft_control::StartStream>, ctx: RequestContext<RoleServer>) -> Result<Json<screencraft_control::StreamStatus>, String> {
        run_request("start_stream", Request::StartStream(p), ctx).await
    }

    /// Stop this stream. A local recording continues until stopped separately.
    #[tool(annotations(read_only_hint = false, destructive_hint = true, open_world_hint = false))]
    async fn stop_stream(&self, Parameters(p): Parameters<screencraft_control::StreamId>, ctx: RequestContext<RoleServer>) -> Result<Json<screencraft_control::StreamStatus>, String> {
        run_request("stop_stream", Request::StopStream(p), ctx).await
    }

    /// Set live gains of already captured inputs. The recording is unchanged.
    #[tool(annotations(read_only_hint = false, destructive_hint = true, open_world_hint = false))]
    async fn set_stream_audio(&self, Parameters(p): Parameters<screencraft_control::StreamAudio>, ctx: RequestContext<RoleServer>) -> Result<Json<screencraft_control::StreamStatus>, String> {
        run_request("set_stream_audio", Request::SetStreamAudio(p), ctx).await
    }

    /// Preview the latest uncompressed source of the active stream.
    #[tool(annotations(read_only_hint = true, open_world_hint = false))]
    async fn get_stream_preview(&self, Parameters(p): Parameters<screencraft_control::StreamId>, ctx: RequestContext<RoleServer>) -> Result<rmcp::model::CallToolResult, String> {
        use rmcp::model::{CallToolResult, ContentBlock};
        let Json(preview): Json<screencraft_control::CapturePreview> = run_request("get_stream_preview", Request::GetStreamPreview(p), ctx).await?;
        Ok(CallToolResult::success(vec![ContentBlock::image(preview.jpeg_base64,"image/jpeg")]))
    }

    /// Before starting, inspect the selected source, logical and physical bounds, output size,
    /// input settings and warning. Resolve any source_error before starting.
    /// On Windows, capture_behavior "window" follows the selected window and excludes covering windows.
    /// Resizing preserves aspect ratio with black bars as needed. A fixed_screen_region includes
    /// whatever covers it. Use get_recording_status for active geometry. With audio_scope
    /// "application", audio_process_id and its child processes can include other windows and tabs.
    /// The microphone is independent. A missing audio_scope does not guarantee isolation.
    #[tool(annotations(read_only_hint = true, open_world_hint = false))]
    async fn get_capture_setup(&self, context: RequestContext<RoleServer>) -> Result<Json<screencraft_control::CaptureSetup>, String> {
        run_request("get_capture_setup", Request::GetCaptureSetup, context).await
    }

    /// Take one JPEG preview of the selected source while idle, without audio or a recording project.
    /// The image may contain private content. Display and area previews include covering windows.
    /// Check the selection with get_capture_setup before requesting the image.
    #[tool(annotations(read_only_hint = true, open_world_hint = false))]
    async fn preview_capture(&self, context: RequestContext<RoleServer>) -> Result<rmcp::model::CallToolResult, String> {
        use rmcp::model::{CallToolResult, ContentBlock};
        let Json(p): Json<screencraft_control::CapturePreview> = run_request("preview_capture", Request::PreviewCapture, context).await?;
        Ok(CallToolResult::success(vec![
            ContentBlock::text(format!("Source {} × {} pixels. Preview {} × {} pixels.", p.source_width, p.source_height, p.width, p.height)),
            ContentBlock::image(p.jpeg_base64, "image/jpeg"),
        ]))
    }

    /// Export source video frames for all or selected markers of an open saved project. Returns the new folder and JSON manifest.
    #[tool(annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = false))]
    async fn export_marker_screenshots(
        &self,
        Parameters(params): Parameters<screencraft_control::ExportMarkerParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<screencraft_control::MarkerExportResult>, String> {
        run_request("export_marker_screenshots", Request::ExportMarkerScreenshots(params), context).await
    }

    /// Save a full-size PNG or lossless WebP in the ScreenCraft Screenshots folder. During recording uses the latest uncompressed capture frame.
    #[tool(annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = false))]
    async fn take_screenshot(
        &self,
        Parameters(params): Parameters<screencraft_control::ScreenshotParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<rmcp::model::CallToolResult, String> {
        use rmcp::model::{CallToolResult, ContentBlock};
        let Json(shot): Json<screencraft_control::ScreenshotResult> =
            run_request("take_screenshot", Request::TakeScreenshot(params), context).await?;
        let data = rmcp::serde_json::json!(shot.saved);
        let mut content = vec![ContentBlock::text(data.to_string())];
        if let Some(p) = shot.preview {
            content.push(ContentBlock::image(p.jpeg_base64, "image/jpeg"));
        }
        let mut result = CallToolResult::success(content);
        result.structured_content = Some(data);
        Ok(result)
    }

    /// Create editable guided variants from a saved project and render each to H.264 MP4 and a WebP cover.
    #[tool(annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = false))]
    async fn export_guided_variants(
        &self,
        Parameters(params): Parameters<GuidedExportParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<GuidedExportResult>, String> {
        run_request(GUIDED_EXPORT_TOOL, Request::ExportGuidedVariants(params), context).await
    }

    /// List connected displays with their IDs and physical pixel dimensions.
    #[tool(annotations(read_only_hint = true, open_world_hint = false))]
    async fn list_displays(
        &self,
        Parameters(params): Parameters<ListDisplaysParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<DisplayList>, String> {
        run_request("list_displays", Request::ListDisplays(params), context).await
    }

    /// Set a rectangle for the next recording while the recorder is idle. Use physical pixels relative to the selected display's top-left corner.
    #[tool(annotations(
        read_only_hint = false,
        destructive_hint = true,
        idempotent_hint = true,
        open_world_hint = false
    ))]
    async fn set_capture_area(
        &self,
        Parameters(area): Parameters<CaptureArea>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<CaptureArea>, String> {
        run_request("set_capture_area", Request::SetCaptureArea(area), context).await
    }

    /// List windows on Windows and macOS with IDs and global logical bounds. Use a query to limit exposure to sensitive, untrusted window titles. Minimized windows are listed on Windows only. Requires agent-recording consent and is unavailable in private mode.
    #[tool(annotations(read_only_hint = true, open_world_hint = false))]
    async fn list_windows(
        &self,
        Parameters(params): Parameters<ListWindowsParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<WindowList>, String> {
        run_request("list_windows", Request::ListWindows(params), context).await
    }

    /// Select a window while idle. Send its PID when available to guard against reused IDs.
    /// On Windows, application_audio_only=true and process_id restrict enabled device audio
    /// to the selected process tree until a local audio change or restart. This cannot unmute
    /// audio. Check audio_scope, audio_process_id and source_error before recording.
    /// Selection leaves focus and minimized state unchanged. Restore a minimized window manually
    /// and check source_error before capture. Windows Graphics Capture follows the window without
    /// falling back to desktop capture. Requires agent-recording consent and is unavailable in private mode.
    #[tool(annotations(
        read_only_hint = false,
        destructive_hint = true,
        idempotent_hint = true,
        open_world_hint = false
    ))]
    async fn set_capture_window(
        &self,
        Parameters(window): Parameters<CaptureWindow>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<CaptureSetup>, String> {
        let reply: Json<CaptureSetup> = run_request("set_capture_window", Request::SetCaptureWindow(window), context).await?;
        if window.application_audio_only && (reply.0.audio_scope.as_deref() != Some("application")
            || window.process_id.is_none() || reply.0.audio_process_id != window.process_id) {
            return Err("ScreenCraft did not confirm the requested audio process. Do not start capture.".into());
        }
        Ok(reply)
    }
}

impl RecordingServer {
    #[cfg(not(windows))]
    async fn refresh_tools(&self, peer: &Peer<RoleServer>) -> Vec<&'static Tool> {
        // Serialize observations so a slower probe cannot overwrite a newer tool set.
        let mut last_tools = self.last_tools.lock().await;
        let access = probe_control().await;
        let platform_tools = ControlCapabilities::for_desktop().tools;
        let has_bench = bench::available();
        let tools: Vec<_> = TOOL_CATALOG
            .iter()
            .filter(|tool| access.visible(&tool.name, &platform_tools, has_bench))
            .collect();
        let names = tools.iter().map(|tool| tool.name.as_ref()).collect();
        let changed = last_tools.as_ref().is_some_and(|last| *last != names);
        *last_tools = Some(names);
        drop(last_tools);
        if changed {
            let _ = peer.notify_tool_list_changed().await;
        }
        tools
    }

    #[cfg(not(windows))]
    async fn watch_tools(&self, peer: &Peer<RoleServer>) {
        loop {
            tokio::time::sleep(PROBE_INTERVAL).await;
            self.refresh_tools(peer).await;
        }
    }
}

#[tool_handler(router = Self::server_router())]
impl ServerHandler for RecordingServer {
    fn get_info(&self) -> ServerConfig {
        let capabilities = ServerCapabilities::builder().enable_tools();
        #[cfg(not(windows))]
        let capabilities = capabilities.enable_tool_list_changed();
        let instructions = "Control recording and export guided edits in the desktop app. Before recording, use \
            get_capture_setup when available to check bounds, audio_scope, source_error and warning. After start, \
            check get_recording_status for current_window_bounds when available. The capture.bounds \
            field describes the initial geometry. Installed Windows bench checks work \
            independently with synthetic data.";
        #[cfg(windows)]
        let instructions = format!(
            "{instructions} Tools stay listed when the app is closed. Check get_app_status for readiness. \
             launch_app starts ScreenCraft in the tray without granting recording permission. \
             Only use show_panel when the user wants the recorder displayed."
        );
        ServerConfig::new(capabilities.build())
            .with_server_info(Implementation::new(
                "screencraft-cli",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(instructions)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        #[cfg(windows)]
        {
            let _ = context;
            Ok(ListToolsResult::with_all_items(TOOL_CATALOG.clone()))
        }
        #[cfg(not(windows))]
        {
            let tools = self.refresh_tools(&context.peer).await;
            let mut result = ListToolsResult::with_all_items(tools.into_iter().cloned().collect());
            if context
                .protocol_version()
                .is_some_and(|version| version >= ProtocolVersion::V_2026_07_28)
            {
                result.ttl_ms = Some(0);
                result.cache_scope = Some(CacheScope::Private);
            }
            Ok(result)
        }
    }
}

impl RecordingServer {
    fn server_router() -> rmcp::handler::server::router::tool::ToolRouter<Self> {
        let router = Self::tool_router();
        #[cfg(windows)]
        let router = {
            let mut router = router;
            router.merge(Self::app_router());
            router
        };
        router
    }
}

async fn run_request<T: DeserializeOwned>(
    tool: &str,
    request: Request,
    context: RequestContext<RoleServer>,
) -> Result<Json<T>, String> {
    tokio::select! {
        biased;
        _ = context.ct.cancelled() => Err("The MCP request was cancelled.".into()),
        result = async {
            probe_control().await.require(tool)?;
            screencraft_control::request(&request)
                .await
                .map(Json)
                .map_err(|error| error.to_string())
        } => result,
    }
}

async fn serve_mcp() -> Result<(), Box<dyn std::error::Error>> {
    let server = RecordingServer::default();
    let running = server.clone().serve(rmcp::transport::stdio()).await?;
    #[cfg(windows)]
    let result = running.waiting().await;
    #[cfg(not(windows))]
    let result = {
        let peer = running.peer().clone();
        tokio::select! {
            result = running.waiting() => result,
            _ = server.watch_tools(&peer) => unreachable!(),
        }
    };
    server.bench.shutdown().await;
    result?;
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        [arg] if arg == "mcp" => match serve_mcp().await {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("ScreenCraft MCP: {error}");
                ExitCode::FAILURE
            }
        },
        [arg] if arg == "--help" || arg == "-h" => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        [command, arg] if command == "mcp" && (arg == "--help" || arg == "-h") => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        [arg] if arg == "--version" || arg == "-V" => {
            println!("screencraft-cli {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::serde_json::json;

    fn desktop_status(control: Option<ControlCapabilities>) -> DesktopStatus {
        let mut status = json!({
            "state": "idle",
            "recording_id": null,
            "duration_ms": 0,
            "project_path": null,
            "screen_path": null
        });
        if let Some(control) = control {
            status["control"] = json!(control);
        }
        rmcp::serde_json::from_value(status).unwrap()
    }

    #[test]
    fn legacy_apps_and_offline_sessions_offer_the_three_recording_tools() {
        let legacy = ControlAccess::from_status(desktop_status(None));
        let offline = ControlAccess::Unavailable("Open the desktop app.".into());
        for access in [&legacy, &offline] {
            let names: Vec<_> = RecordingServer::tool_router()
                .list_all()
                .into_iter()
                .filter(|tool| access.offers(&tool.name))
                .map(|tool| tool.name)
                .collect();
            assert_eq!(names.len(), 3);
            assert!(names
                .iter()
                .all(|name| RECORDING_TOOLS.contains(&name.as_ref())));
        }
        let legacy_status = legacy.require("start_recording").unwrap();
        assert!(legacy_status.capture.is_none());
        let serialized = rmcp::serde_json::to_value(legacy_status).unwrap();
        assert!(serialized.get("capture").is_none());
        assert_eq!(
            offline.require("list_displays").err().unwrap(),
            "Open the desktop app."
        );
    }

    #[test]
    fn advertised_names_filter_the_router_and_gate_stale_calls() {
        let access = ControlAccess::from_status(desktop_status(Some(ControlCapabilities {
            protocol_version: CONTROL_PROTOCOL_VERSION,
            app_version: None,
            tools: ["get_recording_status", "list_displays", "future_tool"]
                .map(String::from)
                .to_vec(),
        })));
        let names: Vec<_> = RecordingServer::tool_router()
            .list_all()
            .into_iter()
            .filter(|tool| access.offers(&tool.name))
            .map(|tool| tool.name)
            .collect();
        assert_eq!(names.len(), 2);
        assert!(names.iter().any(|name| name == "get_recording_status"));
        assert!(names.iter().any(|name| name == "list_displays"));
        assert!(access
            .require("set_capture_area")
            .err()
            .unwrap()
            .contains("does not support set_capture_area"));
    }

    #[test]
    fn incompatible_protocol_does_not_fall_back_to_legacy() {
        let access = ControlAccess::from_status(desktop_status(Some(ControlCapabilities {
            protocol_version: 99,
            app_version: None,
            tools: RECORDING_TOOLS.map(String::from).to_vec(),
        })));
        assert!(!access.offers("start_recording"));
        assert!(access
            .require("start_recording")
            .err()
            .unwrap()
            .contains("control protocol 99"));
    }

    #[test]
    fn start_and_status_preserve_recording_capture() {
        let response = json!({
            "state": "recording",
            "recording_id": "test-recording",
            "duration_ms": 42,
            "project_path": null,
            "screen_path": null,
            "capture": {
                "mode": "window",
                "window_id": 7,
                "window_title": "Test Window",
                "display_id": 2,
                "bounds": {
                    "x": -1360,
                    "y": 120,
                    "width": 640,
                    "height": 480,
                    "units": "physical_pixels",
                    "origin": "virtual_desktop"
                },
                "logical_bounds": { "x": -1360.0, "y": 120.0, "width": 640.0, "height": 480.0 },
                "display_pixel_area": { "display_id": 2, "x": 560, "y": 120, "width": 640, "height": 480 },
                "pixels_per_point": 1.0,
                "output": { "width": 640, "height": 480, "fps": 30 },
                "capture_behavior": "window",
                "occlusion_sensitive": false,
                "warning": "Minimizing pauses video updates."
            }
        });
        let started: RecordingStatus = rmcp::serde_json::from_value(response.clone()).unwrap();
        let mut moved = response.clone();
        moved["capture"]["audio_scope"] = json!("application");
        moved["capture"]["audio_process_id"] = json!(1234);
        moved["capture"]["window_state"] = json!("available");
        moved["capture"]["current_window_bounds"] = json!({
            "x": 180, "y": -100, "width": 900, "height": 700,
            "units": "physical_pixels", "origin": "virtual_desktop"
        });
        let mut desktop_response = moved.clone();
        desktop_response["control"] = json!(ControlCapabilities {
            protocol_version: CONTROL_PROTOCOL_VERSION,
            app_version: None,
            tools: RECORDING_TOOLS.map(String::from).to_vec(),
        });
        let desktop = rmcp::serde_json::from_value(desktop_response).unwrap();
        let status = ControlAccess::from_status(desktop)
            .require("get_recording_status")
            .unwrap();

        use rmcp::handler::server::tool::IntoCallToolResult;
        for (reply, expected) in [(started, response), (status, moved)] {
            let rmcp::model::CallToolResponse::Complete(result) = Json(reply).into_call_tool_result().unwrap() else {
                panic!("expected a completed recording response");
            };
            let wire = rmcp::serde_json::to_value(result).unwrap();
            assert_eq!(wire["structuredContent"], expected);
            let text = wire["content"][0]["text"].as_str().unwrap();
            assert_eq!(rmcp::serde_json::from_str::<rmcp::serde_json::Value>(text).unwrap(), expected);
        }
    }

    #[test]
    fn recording_tools_have_structured_results() {
        let router = RecordingServer::tool_router();
        let setup = router.get("get_capture_setup").unwrap();
        for field in ["warning", "capture_behavior", "occlusion_sensitive", "audio_scope", "audio_process_id"] {
            assert!(setup.output_schema.as_ref().unwrap()["properties"].get(field).is_some());
        }
        let start = router.get("start_recording").unwrap().description.as_deref().unwrap();
        assert!(start.contains("get_capture_setup") && start.contains("follows the selected window"));
        let status = router.get("get_recording_status").unwrap().description.as_deref().unwrap();
        assert!(status.contains("current_window_bounds") && status.contains("window_state"));
        assert_eq!(router.get("preview_capture").unwrap().annotations.as_ref().unwrap().read_only_hint, Some(true));
        assert!(router.get("add_marker").unwrap().output_schema.as_ref().unwrap()["properties"].get("timestamp_ms").is_some());
        assert!(router.get("take_screenshot").is_some());
        assert!(router.get("export_marker_screenshots").is_some());
        for name in screencraft_control::STREAM_TOOLS { assert!(router.get(name).is_some()); }
        assert_eq!(
            router.list_all().len(),
            9 + screencraft_control::CAPTURE_AREA_TOOLS.len()
                + screencraft_control::CAPTURE_WINDOW_TOOLS.len()
                + screencraft_control::STREAM_TOOLS.len()
                + bench::TOOLS.len()
        );
        for name in ["start_recording", "get_recording_status", "stop_recording"] {
            let tool = router.get(name).unwrap();
            let output = tool.output_schema.as_ref().unwrap();
            for field in [
                "state",
                "recording_id",
                "duration_ms",
                "project_path",
                "screen_path",
                "capture",
            ] {
                assert!(output["properties"].get(field).is_some());
            }
            assert!(!output["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|field| field == "capture"));
        }
        let stop = router.get("stop_recording").unwrap();
        assert_eq!(stop.input_schema["required"][0], "recording_id");
        assert_eq!(
            stop.input_schema["properties"]["recording_id"]["minLength"],
            1
        );
    }

    #[test]
    fn local_checks_do_not_depend_on_desktop_permissions_or_protocol() {
        let router = RecordingServer::tool_router();
        let offline = ControlAccess::Unavailable("closed".into());
        for name in bench::TOOLS {
            let tool = router.get(name).unwrap();
            assert!(tool.output_schema.is_some());
            assert!(!offline.offers(name));
        }
        assert_eq!(router.get("start_bench").unwrap().input_schema["additionalProperties"], false);
    }

    #[cfg(windows)]
    #[test]
    fn windows_catalog_is_independent_of_desktop_and_benchmark_availability() {
        let offline = ControlAccess::Unavailable("closed".into());
        let online = ControlAccess::from_status(desktop_status(Some(ControlCapabilities::for_desktop())));
        assert!(offline.require("start_stream").is_err());
        assert!(online.require("start_stream").is_ok());

        let mut expected = ControlCapabilities::for_desktop().tools;
        expected.extend(bench::TOOLS.map(String::from));
        expected.extend(["get_app_status", "launch_app", "show_panel"].map(String::from));
        expected.sort_unstable();
        let names: Vec<_> = TOOL_CATALOG.iter().map(|tool| tool.name.as_ref()).collect();
        assert_eq!(names.len(), 29);
        assert_eq!(names, expected);
        assert_eq!(RecordingServer::default().get_info().capabilities.tools.unwrap().list_changed, None);
    }

    #[cfg(not(windows))]
    #[test]
    fn non_windows_catalog_excludes_unsupported_tools() {
        let platform_tools = ControlCapabilities::for_desktop().tools;
        let mut advertised = platform_tools.clone();
        advertised.extend(["launch_app", "show_panel"].map(String::from));
        let access = ControlAccess::from_status(desktop_status(Some(ControlCapabilities {
            protocol_version: CONTROL_PROTOCOL_VERSION,
            app_version: None,
            tools: advertised,
        })));
        assert!(access.visible("start_stream", &platform_tools, false));
        assert!(!access.visible("launch_app", &platform_tools, false));
        assert!(!access.visible("list_bench_scenarios", &platform_tools, false));
        assert_eq!(access.visible("list_windows", &platform_tools, false), cfg!(target_os = "macos"));
    }

    #[test]
    fn window_tools_describe_their_arguments_results_and_effects() {
        let router = RecordingServer::tool_router();
        let list = router.get("list_windows").unwrap();
        assert_eq!(list.input_schema["additionalProperties"], false);
        assert!(!list.input_schema.contains_key("required"));
        assert!(list.input_schema["properties"].get("query").is_some());
        let annotations = list.annotations.as_ref().unwrap();
        assert_eq!(annotations.read_only_hint, Some(true));
        assert_eq!(annotations.open_world_hint, Some(false));
        let output = list.output_schema.as_ref().unwrap();
        assert_eq!(output["properties"]["windows"]["type"], "array");

        let select = router.get("set_capture_window").unwrap();
        assert_eq!(select.input_schema["additionalProperties"], false);
        assert_eq!(select.input_schema["required"], rmcp::serde_json::json!(["window_id"]));
        assert_eq!(select.input_schema["properties"]["window_id"]["type"], "integer");
        assert!(select.input_schema["properties"].get("process_id").is_some());
        assert_eq!(select.input_schema["properties"]["application_audio_only"]["type"], "boolean");
        let annotations = select.annotations.as_ref().unwrap();
        assert_eq!(annotations.read_only_hint, Some(false));
        assert_eq!(annotations.destructive_hint, Some(true));
        assert_eq!(annotations.idempotent_hint, Some(true));
        assert_eq!(annotations.open_world_hint, Some(false));
        let output = select.output_schema.as_ref().unwrap();
        assert!(output["properties"].get("source_error").is_some());
    }

    #[test]
    fn capture_area_tools_describe_their_arguments_results_and_effects() {
        let router = RecordingServer::tool_router();
        let displays = router.get("list_displays").unwrap();
        assert_eq!(displays.input_schema["additionalProperties"], false);
        let display_annotations = displays.annotations.as_ref().unwrap();
        assert_eq!(display_annotations.read_only_hint, Some(true));
        assert_eq!(display_annotations.open_world_hint, Some(false));
        let displays_schema = displays.output_schema.as_ref().unwrap();
        assert_eq!(displays_schema["properties"]["displays"]["type"], "array");

        let area = router.get("set_capture_area").unwrap();
        let area_annotations = area.annotations.as_ref().unwrap();
        assert_eq!(area_annotations.read_only_hint, Some(false));
        assert_eq!(area_annotations.destructive_hint, Some(true));
        assert_eq!(area_annotations.idempotent_hint, Some(true));
        assert_eq!(area_annotations.open_world_hint, Some(false));
        assert_eq!(area.input_schema["additionalProperties"], false);
        let required = area.input_schema["required"].as_array().unwrap();
        let output = area.output_schema.as_ref().unwrap();
        for (field, minimum) in [
            ("display_id", 0.0),
            ("x", 0.0),
            ("y", 0.0),
            ("width", 2.0),
            ("height", 2.0),
        ] {
            let property = &area.input_schema["properties"][field];
            assert!(required.iter().any(|name| name == field));
            assert_eq!(property["type"], "integer");
            assert_eq!(property["minimum"].as_f64(), Some(minimum));
            assert_eq!(property["maximum"].as_f64(), Some(f64::from(u32::MAX)));
            assert_eq!(output["properties"][field]["type"], "integer");
        }
    }
}

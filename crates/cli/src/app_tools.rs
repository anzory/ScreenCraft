use super::{probe_control, ControlAccess, RecordingServer};
use rmcp::{handler::server::wrapper::Parameters, tool, tool_router, Json};
use schemars::JsonSchema;
use screencraft_control::{instance, RECORDING_TOOLS};
use serde::{Deserialize, Serialize};
use std::{
    os::windows::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};
use tokio::{sync::Mutex, time::Instant};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(5);
static LAUNCH_LOCK: Mutex<()> = Mutex::const_new(());

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NoArguments {}

#[derive(Serialize, JsonSchema)]
struct AppStatus {
    running: bool,
    connected: bool,
    tray_hidden: Option<bool>,
    cli_version: &'static str,
    desktop_version: Option<String>,
    agent_recording_allowed: bool,
    control_protocol: Option<u32>,
    control_compatible: Option<bool>,
    supported_desktop_tools: Option<Vec<String>>,
}

impl AppStatus {
    fn observed(running: bool, hidden: Option<bool>, allowed: bool, access: ControlAccess) -> Self {
        let (connected, capabilities, compatible) = match access {
            ControlAccess::Connected(status) => (true, status.control, Some(true)),
            ControlAccess::Incompatible(control) => (true, Some(control), Some(false)),
            ControlAccess::Unavailable(_) => (false, None, None),
        };
        let supported_desktop_tools = match (&capabilities, compatible) {
            (Some(control), Some(true)) => Some(control.tools.clone()),
            (None, Some(true)) => Some(RECORDING_TOOLS.map(String::from).to_vec()),
            _ => None,
        };
        Self {
            running: running || connected,
            connected,
            tray_hidden: hidden,
            cli_version: env!("CARGO_PKG_VERSION"),
            desktop_version: capabilities
                .as_ref()
                .and_then(|control| control.app_version.clone()),
            agent_recording_allowed: allowed || connected,
            control_protocol: capabilities
                .as_ref()
                .map(|control| control.protocol_version),
            control_compatible: compatible,
            supported_desktop_tools,
        }
    }
}

#[derive(Serialize, JsonSchema)]
struct LaunchResult {
    /// True if this request started a desktop process.
    started: bool,
    #[serde(flatten)]
    status: AppStatus,
}

#[derive(Serialize, JsonSchema)]
struct ShowPanelResult {
    panel_requested: bool,
}

#[tool_router(router = app_router, vis = "pub(super)")]
impl RecordingServer {
    /// Check whether ScreenCraft is running, hidden in the tray, and connected for agent control.
    /// Version and tray state may be unknown for older apps or while agent recording is disabled.
    #[tool(annotations(read_only_hint = true, open_world_hint = false))]
    async fn get_app_status(
        &self,
        Parameters(_): Parameters<NoArguments>,
    ) -> Result<Json<AppStatus>, String> {
        read_status().await.map(Json)
    }

    /// Start the installed ScreenCraft desktop app hidden in the Windows tray.
    /// An existing instance keeps its current visibility. Recording permissions stay under user control.
    #[tool(annotations(
        read_only_hint = false,
        destructive_hint = false,
        idempotent_hint = true,
        open_world_hint = false
    ))]
    async fn launch_app(
        &self,
        Parameters(_): Parameters<NoArguments>,
    ) -> Result<Json<LaunchResult>, String> {
        launch().await.map(Json)
    }

    /// Ask an already running ScreenCraft to show its recorder panel. This can change window focus.
    #[tool(annotations(
        read_only_hint = false,
        destructive_hint = false,
        idempotent_hint = true,
        open_world_hint = false
    ))]
    async fn show_panel(
        &self,
        Parameters(_): Parameters<NoArguments>,
    ) -> Result<Json<ShowPanelResult>, String> {
        if !is_running()? {
            return Err("The ScreenCraft tray instance is unavailable. Use launch_app if ScreenCraft is closed, or open the recorder panel from the desktop app.".into());
        }
        instance::show_panel().map_err(|error| {
            format!("Could not ask ScreenCraft to show its recorder panel: {error}")
        })?;
        Ok(Json(ShowPanelResult {
            panel_requested: true,
        }))
    }
}

fn is_running() -> Result<bool, String> {
    instance::running()
        .map_err(|error| format!("Could not check the ScreenCraft desktop instance: {error}"))
}

fn is_hidden() -> Result<bool, String> {
    instance::hidden()
        .map_err(|error| format!("Could not check the ScreenCraft tray state: {error}"))
}

async fn read_status() -> Result<AppStatus, String> {
    let running = is_running()?;
    let hidden = running.then(is_hidden).transpose()?;
    let allowed = instance::allowed();
    // Older apps do not expose instance signals. Probe their recording endpoint
    // so a connected legacy app can still be detected.
    let access = if allowed || !running {
        probe_control().await
    } else {
        ControlAccess::Unavailable("Agent recording permission is disabled.".into())
    };
    Ok(AppStatus::observed(running, hidden, allowed, access))
}

fn tray_command(cli_exe: &Path) -> Command {
    let mut command = Command::new(cli_exe.with_file_name("ScreenCraft.exe"));
    command
        .arg("--tray")
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // An MCP user's environment may include development hooks that change the
    // app's startup behavior, including hooks that initiate capture.
    for (name, _) in std::env::vars_os() {
        if name
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("SCREENCRAFT_")
        {
            command.env_remove(name);
        }
    }
    command
}

async fn launch() -> Result<LaunchResult, String> {
    let _launch = LAUNCH_LOCK.lock().await;
    let status = read_status().await?;
    if status.running {
        return Ok(LaunchResult {
            started: false,
            status,
        });
    }

    let cli_exe = std::env::current_exe()
        .map_err(|error| format!("Could not locate screencraft-cli.exe: {error}"))?;
    let mut child = tray_command(&cli_exe).spawn().map_err(|error| {
        format!("Could not start ScreenCraft.exe next to screencraft-cli.exe: {error}")
    })?;
    let deadline = Instant::now() + LAUNCH_TIMEOUT;
    loop {
        // The singleton can exist before tray registration. Wait for the hidden
        // signal so failure to initialize the tray cannot look like success.
        if is_hidden()? {
            let status = read_status().await?;
            return Ok(LaunchResult {
                started: true,
                status,
            });
        }
        if let Some(exit) = child
            .try_wait()
            .map_err(|error| format!("Could not check ScreenCraft startup: {error}"))?
        {
            if is_running()? && exit.success() {
                let status = read_status().await?;
                return Ok(LaunchResult {
                    started: false,
                    status,
                });
            }
            return Err(format!("ScreenCraft exited before its tray session was ready ({exit}). Use a matching desktop app and CLI."));
        }
        if Instant::now() >= deadline {
            return Err("ScreenCraft started but did not report a ready tray session within five seconds. Check get_app_status before retrying.".into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::serde_json::{self, json};
    use screencraft_control::{ControlCapabilities, CONTROL_PROTOCOL_VERSION};
    use std::ffi::OsStr;

    #[tokio::test(flavor = "current_thread")]
    async fn tray_tools_dispatch_through_the_server_without_contacting_the_desktop() {
        use rmcp::{
            model::{CallToolRequestParams, CallToolResponse, NumberOrString},
            service::{serve_directly, RequestContext},
            RoleServer, ServerHandler,
        };
        // Force rejection at argument parsing, before any real IPC or launch.
        let invalid = json!({"unexpected": true});
        assert!(serde_json::from_value::<NoArguments>(invalid.clone()).is_err());
        let (io, _client) = tokio::io::duplex(1024);
        let running =
            serve_directly::<RoleServer, _, _, _, _>(RecordingServer::default(), io, None);
        let context = || RequestContext::new(NumberOrString::Number(1), running.peer().clone());
        let tools = running
            .service()
            .list_tools(None, context())
            .await
            .unwrap()
            .tools;
        assert_eq!(tools.len(), 29);
        for name in ["get_app_status", "launch_app", "show_panel"] {
            let tool = tools.iter().find(|t| t.name == name).unwrap();
            assert_eq!(tool.input_schema["additionalProperties"], false);
            let request = CallToolRequestParams::new(name)
                .with_arguments(invalid.as_object().unwrap().clone());
            let response = running
                .service()
                .call_tool(request, context())
                .await
                .unwrap();
            let CallToolResponse::Complete(result) = response else {
                panic!("{name} did not return a validation result");
            };
            assert_eq!(result.is_error, Some(true));
            assert!(result.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("unknown field"));
        }
        running.cancel().await.unwrap();
    }

    #[test]
    fn status_keeps_process_readiness_separate_from_agent_permission() {
        let status = AppStatus::observed(
            true,
            Some(true),
            false,
            ControlAccess::Unavailable("permission disabled".into()),
        );
        assert!(status.running && status.tray_hidden == Some(true));
        assert!(!status.connected && !status.agent_recording_allowed);
        assert!(status.desktop_version.is_none());
    }

    #[test]
    fn incompatible_and_legacy_status_replies_only_expose_app_metadata() {
        let incompatible = AppStatus::observed(
            false,
            None,
            false,
            ControlAccess::Incompatible(ControlCapabilities {
                protocol_version: CONTROL_PROTOCOL_VERSION + 1,
                app_version: Some("99.0.0".into()),
                tools: vec!["future_tool".into()],
            }),
        );
        assert!(incompatible.running && incompatible.connected);
        assert_eq!(incompatible.control_compatible, Some(false));
        assert_eq!(incompatible.desktop_version.as_deref(), Some("99.0.0"));
        assert!(incompatible.supported_desktop_tools.is_none());

        let legacy = serde_json::from_value(json!({
            "state": "recording",
            "recording_id": "private",
            "duration_ms": 80,
            "project_path": "private",
            "screen_path": "private",
        }))
        .unwrap();
        let status = AppStatus::observed(false, None, false, ControlAccess::Connected(legacy));
        assert!(status.running && status.connected && status.agent_recording_allowed);
        assert_eq!(
            status.supported_desktop_tools.unwrap(),
            RECORDING_TOOLS.map(String::from)
        );
        let wire = serde_json::to_value(incompatible).unwrap();
        for field in [
            "recording_id",
            "state",
            "duration_ms",
            "project_path",
            "screen_path",
        ] {
            assert!(wire.get(field).is_none());
        }
    }

    #[test]
    fn app_tools_reject_arguments_and_use_fixed_tray_command() {
        for name in ["get_app_status", "launch_app", "show_panel"] {
            let router = RecordingServer::app_router();
            let tool = router.get(name).unwrap();
            assert_eq!(tool.input_schema["additionalProperties"], false);
            assert!(tool.output_schema.is_some());
        }
        assert!(serde_json::from_value::<NoArguments>(json!({})).is_ok());
        assert!(serde_json::from_value::<NoArguments>(json!({"path": "other.exe"})).is_err());
        let command = tray_command(Path::new(r"C:\installed\screencraft-cli.exe"));
        assert_eq!(
            command.get_program(),
            OsStr::new(r"C:\installed\ScreenCraft.exe")
        );
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [OsStr::new("--tray")]
        );
    }
}

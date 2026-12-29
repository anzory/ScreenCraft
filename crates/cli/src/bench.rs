//! Local synthetic checks are independent of the desktop control channel.
mod history;

use history::History;
use rmcp::serde_json::{self, Value};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    process::Stdio,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    process::{Child, Command},
    sync::{oneshot, watch, Mutex},
};

pub const TOOLS: [&str; 6] = [
    "list_bench_scenarios",
    "start_bench",
    "get_bench_status",
    "stop_bench",
    "get_bench_report",
    "list_bench_reports",
];

fn executable() -> Result<PathBuf, String> {
    if cfg!(windows) {
        if let Ok(path) = std::env::current_exe() {
            let bench = path.with_file_name("screencraft-bench.exe");
            if bench.is_file() {
                return Ok(bench);
            }
        }
    }
    Err("Install the matching Windows bench next to screencraft-cli.exe.".into())
}

#[cfg(not(windows))]
pub fn available() -> bool {
    executable().is_ok()
}

#[derive(Clone, Copy, Default, Deserialize, Serialize, JsonSchema, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Scenario {
    /// Simulate audio clock drift and jitter at 44.1 and 48 kHz.
    #[default]
    Audio,
    /// Run the audio checks and then decode four synthetic MJPEG frames on loopback.
    AudioMjpeg,
}

#[derive(Serialize, JsonSchema)]
pub struct Scenarios {
    scenarios: Vec<Scenario>,
    default_seconds: u32,
    max_seconds: u32,
}

pub fn scenarios() -> Result<Scenarios, String> {
    let exe = executable()?;
    let mut scenarios = vec![Scenario::Audio];
    if exe.with_file_name("screencraft-stream.exe").is_file() {
        scenarios.push(Scenario::AudioMjpeg);
    }
    Ok(Scenarios {
        scenarios,
        default_seconds: 5,
        max_seconds: 60,
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Start {
    #[serde(default)]
    scenario: Scenario,
    /// Simulated seconds per audio case. Defaults to 5.
    #[schemars(range(min = 1, max = 60))]
    seconds: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Query {
    /// Omit to poll this session's latest run, or receive idle if none.
    pub run_id: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ById {
    /// Opaque identifier returned by start_bench.
    #[schemars(length(min = 32, max = 32))]
    pub run_id: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct List {
    /// Maximum number of terminal runs, newest first. Defaults to 10.
    #[schemars(range(min = 1, max = 50))]
    limit: Option<usize>,
}

#[derive(Serialize, JsonSchema)]
pub struct Reports {
    reports: Vec<Value>,
}

pub async fn list(params: List) -> Result<Reports, String> {
    executable()?;
    let n = params.limit.unwrap_or(10);
    if !(1..=50).contains(&n) {
        return Err("limit must be 1..50".into());
    }
    let reports = tokio::task::spawn_blocking(move || History::for_user()?.list(n))
        .await
        .map_err(|e| e.to_string())??;
    Ok(Reports { reports })
}

#[derive(Clone, Default, Deserialize, Serialize, JsonSchema)]
pub struct Status {
    /// idle, running, passed, failed, stopped or incomplete.
    state: String,
    run_id: Option<String>,
    scenario: Option<Scenario>,
    seconds: Option<u32>,
    started_at_ms: Option<u64>,
    finished_at_ms: Option<u64>,
    stage: Option<String>,
    /// Number of finished audio cases, out of four.
    completed_cases: usize,
    /// Latest sampled job CPU time, peak committed memory, elapsed time and limits.
    resources: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    history_error: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct Run {
    #[serde(flatten)]
    status: Status,
    report: Option<Value>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

// A caller can only stop the child owned by this stdio server. Never store a PID
// in history or use a user-provided path to locate an executable or report.
struct Session {
    updates: watch::Receiver<Run>,
    cancel: Option<oneshot::Sender<()>>,
}

#[derive(Clone, Default)]
pub struct Manager(Arc<Mutex<Option<Session>>>);

impl Manager {
    pub async fn start(&self, params: Start) -> Result<Status, String> {
        let seconds = params.seconds.unwrap_or(5);
        if !(1..=60).contains(&seconds) {
            return Err("seconds must be 1..60".into());
        }
        if !scenarios()?.scenarios.contains(&params.scenario) {
            return Err("The MJPEG scenario requires the adjacent screencraft-stream.exe.".into());
        }
        let mut slot = self.0.lock().await;
        if slot
            .as_ref()
            .is_some_and(|s| s.updates.borrow().status.finished_at_ms.is_none())
        {
            return Err("A benchmark is already running. Poll get_bench_status.".into());
        }
        let mut cmd = Command::new(executable()?);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        if params.scenario == Scenario::AudioMjpeg {
            cmd.arg("--stream");
        }
        let child = cmd
            .args(["--events", "--seconds"])
            .arg(seconds.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("Cannot launch benchmark: {e}"))?;
        let status = Status {
            state: "running".into(),
            stage: Some("starting".into()),
            run_id: Some(uuid::Uuid::new_v4().simple().to_string()),
            scenario: Some(params.scenario),
            seconds: Some(seconds),
            started_at_ms: Some(now_ms()),
            ..Status::default()
        };
        let (publish, updates) = watch::channel(Run {
            status: status.clone(),
            report: None,
        });
        let (stop, cancel) = oneshot::channel();
        *slot = Some(Session {
            updates,
            cancel: Some(stop),
        });
        tokio::spawn(supervise(child, publish, cancel));
        Ok(status)
    }

    async fn lookup(&self, id: Option<String>) -> Result<Run, String> {
        if let Some(session) = self.0.lock().await.as_ref() {
            let current = session.updates.borrow();
            if id.is_none() || current.status.run_id == id {
                return Ok(current.clone());
            }
        }
        executable()?;
        match id {
            None => Ok(Run {
                status: Status {
                    state: "idle".into(),
                    ..Status::default()
                },
                report: None,
            }),
            Some(id) => tokio::task::spawn_blocking(move || {
                let value = History::for_user()?.get(&id)?;
                serde_json::from_value(value).map_err(|_| "Invalid stored benchmark report".into())
            })
            .await
            .map_err(|e| e.to_string())?,
        }
    }

    pub async fn status(&self, id: Option<String>) -> Result<Status, String> {
        Ok(self.lookup(id).await?.status)
    }

    pub async fn report(&self, id: String) -> Result<Run, String> {
        let run = self.lookup(Some(id)).await?;
        if run.status.finished_at_ms.is_none() {
            return Err("The benchmark is still running. Poll get_bench_status.".into());
        }
        Ok(run)
    }

    pub async fn stop(&self, id: &str) -> Result<Status, String> {
        let mut updates = {
            let mut slot = self.0.lock().await;
            let session = slot
                .as_mut()
                .filter(|s| s.updates.borrow().status.run_id.as_deref() == Some(id))
                .ok_or("This session does not own that benchmark.")?;
            if let Some(cancel) = session.cancel.take() {
                let _ = cancel.send(());
            }
            session.updates.clone()
        };
        let done = updates
            .wait_for(|r| r.status.finished_at_ms.is_some())
            .await
            .map_err(|_| "Lost benchmark worker")?;
        Ok(done.status.clone())
    }

    pub async fn shutdown(&self) {
        let id = self
            .0
            .lock()
            .await
            .as_ref()
            .and_then(|s| s.updates.borrow().status.run_id.clone());
        if let Some(id) = id {
            let _ = self.stop(&id).await;
        }
    }
}

async fn collect(child: &mut Child, tx: &watch::Sender<Run>) -> Result<Value, String> {
    let pipe = child.stdout.take().ok_or("Missing benchmark stdout")?;
    // Cap the entire event stream, including a malformed unterminated line.
    let mut lines = BufReader::new(pipe.take(64 * 1024)).lines();
    let mut result = None;
    while let Some(line) = lines.next_line().await.map_err(|e| e.to_string())? {
        let event: Value = serde_json::from_str(&line).map_err(|_| "Invalid benchmark event")?;
        if result.is_some() {
            return Err("Unexpected trailing benchmark data".into());
        }
        if event.get("status").is_some() {
            result = Some(event);
        } else {
            let stage = match event["stage"].as_str() {
                Some(s @ ("audio" | "mjpeg")) => s,
                _ => return Err("Unknown benchmark stage".into()),
            };
            let n = event["completed_cases"]
                .as_u64()
                .filter(|n| *n <= 4)
                .ok_or("Invalid progress")?;
            tx.send_modify(|r| {
                r.status.stage = Some(stage.to_string());
                r.status.completed_cases = n as usize;
                r.status.resources = Some(event["resources"].clone());
            });
        }
    }
    let code = child.wait().await.map_err(|e| e.to_string())?.code();
    let report = result.ok_or("Benchmark exited without a report")?;
    let state = report["status"].as_str();
    if report["schema_version"] != 1
        || !matches!(
            (code, state),
            (Some(0), Some("passed")) | (Some(1), Some("failed")) | (Some(2), Some("incomplete"))
        )
    {
        return Err("Benchmark exit code and report disagree".into());
    }
    Ok(report)
}

async fn supervise(mut child: Child, tx: watch::Sender<Run>, cancel: oneshot::Receiver<()>) {
    let result = tokio::select! {
        biased;
        report = collect(&mut child, &tx) => Some(report),
        _ = cancel => None,
        _ = tokio::time::sleep(Duration::from_secs(35)) => Some(Err("Benchmark timed out".into())),
    };
    let mut run = tx.borrow().clone();
    if !matches!(result, Some(Ok(_))) {
        // The bench owns a kill-on-close Windows job covering its publisher.
        let _ = child.kill().await;
    }
    let status = &mut run.status;
    match result {
        Some(Ok(report)) => {
            status.state = report["status"].as_str().unwrap().into();
            status.error = report["error"].as_str().map(String::from);
            if let Some(stats) = report.get("resources") {
                status.resources = Some(stats.clone());
            }
            run.report = Some(report);
        }
        Some(Err(e)) => {
            status.state = "incomplete".into();
            status.error = Some(e);
        }
        None => status.state = "stopped".into(),
    }
    status.finished_at_ms = Some(now_ms());
    let value = serde_json::to_value(&run);
    let saved = tokio::task::spawn_blocking(move || {
        History::for_user()?.save(&value.map_err(|e| e.to_string())?)
    })
    .await;
    run.status.history_error = match saved {
        Ok(r) => r.err(),
        Err(e) => Some(e.to_string()),
    };
    tx.send_replace(run);
}

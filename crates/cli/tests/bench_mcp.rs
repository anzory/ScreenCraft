#![cfg(windows)]

use rmcp::serde_json::{self, json, Value};
use std::{
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, SyncSender},
    thread,
    time::{Duration, Instant},
};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("screencraft-mcp-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Client {
    child: Child,
    requests: Option<SyncSender<Vec<u8>>>,
    replies: Receiver<Result<Value, String>>,
    next_id: u64,
    deadline: Instant,
    _data: TempDir,
}

impl Client {
    fn spawn(exe: &Path) -> Self {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
        let data = TempDir::new();
        let mut child = Command::new(exe)
            .arg("mcp")
            .env("LOCALAPPDATA", &data.0)
            .creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (requests, outgoing) = mpsc::sync_channel::<Vec<u8>>(2);
        let (incoming, replies) = mpsc::sync_channel(8);
        let client = Self {
            child,
            requests: Some(requests),
            replies,
            next_id: 0,
            deadline: Instant::now() + Duration::from_secs(40),
            _data: data,
        };
        thread::spawn(move || {
            for bytes in outgoing {
                if stdin.write_all(&bytes).is_err() {
                    break;
                }
            }
        });
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout.take(256 * 1024));
            let mut line = Vec::new();
            loop {
                line.clear();
                let reply = match reader.read_until(b'\n', &mut line) {
                    Ok(0) => break,
                    Ok(_) if line.ends_with(b"\n") => {
                        serde_json::from_slice(&line).map_err(|err| err.to_string())
                    }
                    Ok(_) => Err("Unterminated MCP message or output limit exceeded".into()),
                    Err(err) => Err(err.to_string()),
                };
                let invalid = reply.is_err();
                if incoming.send(reply).is_err() || invalid {
                    break;
                }
            }
        });
        client
    }

    fn send(&self, message: Value) {
        let mut bytes = serde_json::to_vec(&message).unwrap();
        bytes.push(b'\n');
        self.requests.as_ref().unwrap().try_send(bytes).unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let deadline = self.deadline.min(Instant::now() + Duration::from_secs(8));
        loop {
            let response = self
                .replies
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|err| panic!("{method} did not receive an MCP response: {err}"))
                .unwrap_or_else(|err| panic!("{method} received invalid MCP output: {err}"));
            if response.get("id").is_none() && response["method"].is_string() {
                continue;
            }
            assert_eq!(response["id"], id, "{method}: {response}");
            return response["result"]
                .as_object()
                .map(|_| response["result"].clone())
                .unwrap_or_else(|| panic!("{method} failed: {response}"));
        }
    }

    fn tool(&mut self, name: &str, arguments: Value) -> Value {
        let result = self.request("tools/call", json!({"name": name, "arguments": arguments}));
        assert_ne!(result["isError"], true, "{name}: {result}");
        let data = &result["structuredContent"];
        assert!(data.is_object(), "{name}: {result}");
        data.clone()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // EOF lets the server cancel any benchmark it still owns before exiting.
        self.requests.take();
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) => thread::sleep(Duration::from_millis(25)),
                Err(_) => break,
            }
        }
        if self.child.kill().is_ok() {
            let _ = self.child.wait();
        }
    }
}

#[test]
#[ignore = "requires matching screencraft-bench.exe and screencraft-stream.exe beside the CLI"]
fn synthetic_bench_over_stdio() {
    let exe = Path::new(env!("CARGO_BIN_EXE_screencraft-cli"));
    for name in ["screencraft-bench.exe", "screencraft-stream.exe"] {
        assert!(
            exe.with_file_name(name).is_file(),
            "missing adjacent {name}"
        );
    }
    let mut client = Client::spawn(exe);
    let init = client.request(
        "initialize",
        json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "bench-regression", "version": "1"}
        }),
    );
    assert_eq!(init["serverInfo"]["name"], "screencraft-cli");
    client.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));

    let discovery = client.request("tools/list", json!({}));
    let tools = discovery["tools"].as_array().unwrap();
    for name in [
        "list_bench_scenarios",
        "start_bench",
        "get_bench_status",
        "stop_bench",
        "get_bench_report",
        "list_bench_reports",
    ] {
        assert!(
            tools.iter().any(|tool| tool["name"] == name),
            "missing {name}"
        );
    }
    let scenarios = client.tool("list_bench_scenarios", json!({}));
    assert_eq!(scenarios["scenarios"], json!(["audio", "audio_mjpeg"]));
    let initial = client.tool("list_bench_reports", json!({}));
    assert_eq!(initial["reports"], json!([]));

    let start = json!({"scenario": "audio_mjpeg", "seconds": 1});
    let started = client.tool("start_bench", start.clone());
    assert_eq!(started["state"], "running", "{started}");
    let run = json!({"run_id": started["run_id"]});
    let terminal = loop {
        assert!(Instant::now() < client.deadline, "benchmark did not finish");
        let status = client.tool("get_bench_status", run.clone());
        if status["state"] != "running" {
            break status;
        }
        thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(terminal["state"], "passed", "{terminal}");
    assert_eq!(terminal["completed_cases"], 4);
    assert!(terminal["history_error"].is_null(), "{terminal}");

    let completed = client.tool("get_bench_report", run.clone());
    assert_eq!(
        completed["report"]["mjpeg"]["verified_frames"], 4,
        "{completed}"
    );

    let second = client.tool("start_bench", start);
    assert_eq!(second["state"], "running", "{second}");
    assert_ne!(second["run_id"], run["run_id"]);
    let stopped = client.tool("stop_bench", json!({"run_id": second["run_id"]}));
    assert_eq!(stopped["run_id"], second["run_id"]);
    assert_eq!(stopped["state"], "stopped", "{stopped}");
    assert!(stopped["history_error"].is_null(), "{stopped}");

    assert_eq!(client.tool("get_bench_report", run.clone()), completed);
    let history = client.tool("list_bench_reports", json!({"limit": 2}));
    let reports = history["reports"].as_array().unwrap();
    assert_eq!(reports.len(), 2, "{history}");
    for (id, state) in [(&stopped["run_id"], "stopped"), (&run["run_id"], "passed")] {
        assert!(reports
            .iter()
            .any(|entry| &entry["run_id"] == id && entry["state"] == state));
    }
    assert!(reports.iter().all(|entry| entry.get("report").is_none()));
}

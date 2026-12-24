// Never allocate a console when launched from Explorer or a scheduler.
// The CLI writes to redirected stdout and/or the explicitly requested report.
#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

#[cfg(any(windows, test))]
mod audio;
#[cfg(windows)]
mod limits;
#[cfg(any(windows, test))]
mod stream;

use serde_json::{json, Value};
use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

const HELP: &str = "screencraft-bench [--seconds 1..60] [--stream] [--report FILE] [--events]
  Windows background checks, synthetic inputs only. No device capture.
  --seconds N    Simulated seconds per audio case (default 5)
  --stream       Also verify the adjacent screencraft-stream.exe on loopback
  --report FILE  Additionally save the JSON result to a new file
  --events       Write progress and final result as newline-delimited JSON
  Exit codes     0 pass, 1 check failed, 2 unavailable or invalid invocation";

#[derive(Debug)]
struct Options {
    seconds: u32,
    stream: bool,
    events: bool,
    report: Option<PathBuf>,
}

fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Option<Options>, String> {
    let (mut seconds, mut stream, mut report) = (None, false, None);
    let mut events = false;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => return Ok(None),
            Some("--seconds") if seconds.is_none() => {
                let n = args
                    .next()
                    .and_then(|s| s.to_str()?.parse::<u32>().ok())
                    .filter(|n| (1..=60).contains(n))
                    .ok_or("expected 1..60 simulated seconds")?;
                seconds = Some(n);
            }
            Some("--stream") if !stream => stream = true,
            Some("--events") if !events => events = true,
            Some("--report") if report.is_none() => {
                let name = args
                    .next()
                    .filter(|s| !s.is_empty() && !s.to_string_lossy().starts_with('-'))
                    .ok_or("expected a new report filename")?;
                report = Some(PathBuf::from(name));
            }
            _ => return Err("unknown or duplicate argument (see --help)".into()),
        }
    }
    Ok(Some(Options {
        seconds: seconds.unwrap_or(5),
        stream,
        events,
        report,
    }))
}

#[cfg(windows)]
fn run(opts: &Options) -> Result<Value, String> {
    let mut limits = limits::Limits::install()?;
    let mut last = None;
    let mut checkpoint = |stage: &'static str, completed: usize| -> Result<(), String> {
        limits.checkpoint()?;
        if opts.events
            && last.is_none_or(|(s, n, t): (&str, usize, std::time::Instant)| {
                s != stage || n != completed || t.elapsed().as_millis() >= 250
            })
        {
            let progress =
                json!({"stage":stage, "completed_cases":completed, "resources":limits.stats()?});
            writeln!(std::io::stdout(), "{progress}").map_err(|e| e.to_string())?;
            last = Some((stage, completed, std::time::Instant::now()));
        }
        Ok(())
    };
    let audio = audio::run(opts.seconds, &mut |n| checkpoint("audio", n))?;
    let video = if opts.stream {
        Some(stream::run(&mut || checkpoint("mjpeg", 4))?)
    } else {
        None
    };
    let passed = audio["passed"] == true && video.as_ref().is_none_or(|v| v["passed"] == true);
    Ok(json!({
        "status": if passed { "passed" } else { "failed" },
        "audio": audio, "mjpeg": video, "resources": limits.stats()?
    }))
}

#[cfg(not(windows))]
fn run(_: &Options) -> Result<Value, String> {
    Err("background limits require Windows Job Objects".into())
}

fn outcome(result: Result<Value, String>) -> (u8, Value) {
    let (code, mut report) = match result {
        Ok(value) if value["status"] == "passed" => (0, value),
        Ok(value) => (1, value),
        Err(reason) => (2, json!({"status":"incomplete", "error":reason})),
    };
    report["schema_version"] = json!(1);
    report["version"] = json!(env!("CARGO_PKG_VERSION"));
    (code, report)
}

fn main() -> ExitCode {
    let opts = parse(std::env::args_os().skip(1));
    let (result, file, events) = match opts {
        Ok(None) => {
            println!("{HELP}");
            return ExitCode::SUCCESS;
        }
        Ok(Some(opts)) => (run(&opts), opts.report, opts.events),
        Err(e) => (Err(e), None, false),
    };
    let (code, report) = outcome(result);
    let text = format!("{report:#}\n");
    if let Some(path) = file {
        if let Err(e) =
            std::fs::File::create_new(path).and_then(|mut f| f.write_all(text.as_bytes()))
        {
            eprintln!("Could not create report: {e}");
            return ExitCode::from(2);
        }
    }
    let output = if events { format!("{report}\n") } else { text };
    if std::io::stdout().write_all(output.as_bytes()).is_err() {
        return ExitCode::from(2);
    }
    ExitCode::from(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn options(args: &str) -> Result<Option<Options>, String> {
        parse(args.split_whitespace().map(OsString::from))
    }

    #[test]
    fn local_default_and_bounded_inputs() {
        let opts = options("").unwrap().unwrap();
        assert_eq!(opts.seconds, 5);
        assert!(!opts.stream && opts.report.is_none());
        let opts = options("--seconds 60 --stream --report тест.json")
            .unwrap()
            .unwrap();
        assert_eq!(opts.report.unwrap(), PathBuf::from("тест.json"));
        assert!(opts.stream);
        for invalid in [
            "--seconds 0",
            "--seconds 61",
            "--seconds -2",
            "--report --stream",
            "--stream --stream",
            "--url",
            "--camera",
            "--no-limits",
        ] {
            assert!(options(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn failures_and_incomplete_runs_do_not_pass() {
        assert_eq!(outcome(Ok(json!({"status":"failed"}))).0, 1);
        assert_eq!(outcome(Err("busy".into())).0, 2);
    }
}

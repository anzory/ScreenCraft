# screencraft-bench

Short Windows background checks with synthetic inputs. The Windows package includes
this standalone tool beside the CLI. It requires no Python, GUI, recording
permissions, screen, microphone, camera, input hooks, GPU renderer or stream key.

## Use

In an **existing PowerShell** in the extracted directory, run one of the following.
Piping the output makes PowerShell wait for the Windows executable, which has no
console window of its own. Double-clicking it will not display results.

```powershell
.\screencraft-bench.exe | Out-Host
.\screencraft-bench.exe --seconds 10 --stream --report result.json | Out-Host
$LASTEXITCODE
```

The JSON report goes to stdout. An optional report path must be new. Use a local
folder. Exit code 0 means all requested checks passed, 1 means a measurement
failed, and 2 means an incomplete run, invalid invocation or report error. A hard
timeout can terminate the program without a report. Treat missing JSON as an
incomplete run.

The [MCP tools](../../mcp/README.md#background-checks-on-windows) run the same
binary with `--events`. This flag changes stdout to newline-delimited JSON.
Progress events carry `stage`, `completed_cases` and sampled `resources`.
The last line contains the final result with `status`. The usual `--report` file
format stays unchanged. MCP manages its own history independently of CLI files.

- **Audio** runs the real sample clock and stream aligner with in-memory data.
  Each of four cases simulates 1–60 seconds (default 5), combining 44.1 and
  48 kHz with ±200 ppm device clock error and up to 4 ms callback jitter.
  The probe checks timestamp monotonicity, deviation from the simulated clock,
  output length, drift, inserted silence and discarded frames. The JSON includes
  the thresholds. No sound is played or recorded.
- **Optional MJPEG** starts the adjacent trusted `screencraft-stream.exe` after the
  audio checks. It sends four different 16×16 BGRA images to the publisher at
  successive 48 kHz timestamps. A private HTTP viewer on 127.0.0.1 decodes the JPEG
  frames, checks color and order, and counts duplicates. The first latency includes
  startup. Later latencies include the publisher's 4 fps cadence. Sustained
  throughput and end-to-end A/V sync need separate tests.

These checks do not run the recorder, produce a video file, test physical devices
or start a public stream. The recording engine can track local input even when
its video source is synthetic.

## Limits

One run per Windows session. The benchmark and its children share an idle-priority
Job Object with a 10% CPU hard cap and a 256 MiB committed-memory cap. The job
terminates its children when the benchmark exits. If Windows refuses to install
the limits the check stops. The report measures aggregate CPU time and peak job
commit, which differs from resident memory.

At checkpoints the producer pauses if sampled system CPU usage is at least 70%
or physical memory load is at least 85%. The publisher can repeat its last image
while the producer waits. The pause budget is five seconds. There is also a
30-second wall-clock watchdog for the whole run, including pipe I/O.

## Development

Use a warm Rust MSVC build cache. From the repository root, with low priority
and resource limits in place, use the scoped commands below. Defer a cold,
resource-intensive build per [AGENTS.md](../../AGENTS.md).

```powershell
cargo build --locked --offline -j 1 -p screencraft-bench
cargo test --locked --offline -j 1 -p screencraft-bench -- --test-threads=1
```

Only the benchmark is built. For the optional loopback check stage it in a
separate folder alongside the matching publisher and runtime DLLs from the
Windows portable build. Do not overwrite the user's installed applications.

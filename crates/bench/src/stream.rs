use serde_json::{json, Value};
use std::{
    io::{self, BufRead, BufReader, Cursor, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use zune_jpeg::JpegDecoder;

const SIDE: u16 = 16;
const FPS: u32 = 4;
const RGB_MARKERS: [[u8; 3]; 4] = [
    [36, 75, 110],
    [86, 111, 139],
    [140, 154, 175],
    [206, 223, 240],
];
const IO_SLICE: Duration = Duration::from_millis(100);
const MAX_JPEG_BYTES: usize = 16 * 1024;
const PROFILE: &[u8] = b"{\"name\":\"Bench\",\"mode\":\"mjpeg\",\"fps\":4,\"max_side\":16}\n";

pub(crate) fn run(checkpoint: &mut dyn FnMut() -> Result<(), String>) -> Result<Value, String> {
    checkpoint()?;
    let publisher = std::env::current_exe()
        .map_err(|_| "could not locate the benchmark executable")?
        .with_file_name("screencraft-stream.exe");
    if !publisher.is_file() {
        return Err("screencraft-stream.exe is required next to the benchmark executable".into());
    }
    let mut command = Command::new(publisher);
    command
        .arg("--publish")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    let mut child = Publisher(
        command
            .spawn()
            .map_err(|_| "could not start the publisher")?,
    );
    let mut input = child
        .0
        .stdin
        .take()
        .ok_or("publisher stdin was unavailable")?;
    let output = child
        .0
        .stdout
        .take()
        .ok_or("publisher stdout was unavailable")?;
    let (frames, queued_frames) = mpsc::sync_channel(1);
    let (status, live) = mpsc::sync_channel(1);
    let started = Instant::now();
    thread::Builder::new()
        .spawn(move || {
            let mut control = BufReader::new(output);
            let startup = (|| {
                input
                    .write_all(PROFILE)
                    .map_err(|_| "could not configure the publisher")?;
                send_frame(&mut input, 0).map_err(|_| "could not feed the first frame")?;
                let line = bounded_line(&mut control, 1024)
                    .map_err(|_| "could not read the publisher event")?;
                parse_event(&line).ok_or("publisher did not start a local MJPEG viewer")
            })();
            let ready = startup.is_ok();
            if status.send(startup).is_err() || !ready {
                return;
            }
            for frame in queued_frames {
                if send_frame(&mut input, frame).is_err() {
                    break;
                }
            }
        })
        .map_err(|_| "could not start publisher pipe handling")?;

    let startup_deadline = started + Duration::from_secs(9);
    let (port, token) = loop {
        checkpoint()?;
        if Instant::now() >= startup_deadline {
            return Err("publisher startup timed out".into());
        }
        match live.recv_timeout(IO_SLICE) {
            Ok(result) => break result?,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err("publisher exited during startup".into())
            }
        }
    };
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut socket = TcpStream::connect_timeout(&addr, Duration::from_secs(1))
        .map_err(|_| "could not connect to the local MJPEG viewer")?;
    socket
        .set_write_timeout(Some(IO_SLICE))
        .map_err(|_| "could not bound the HTTP request")?;
    socket
        .set_read_timeout(Some(IO_SLICE))
        .map_err(|_| "could not bound the HTTP response")?;
    // HTTP/1.0 streams the multipart body directly, without HTTP chunk framing.
    write!(
        socket,
        "GET /{token}/mjpeg HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    )
    .map_err(|_| "could not request the local MJPEG stream")?;

    let mut buffered = BufReader::new(TimedSocket {
        socket,
        deadline: Instant::now() + Duration::from_secs(3),
        checkpoint,
        cancellation: None,
    });
    let result = verify_frames(&mut buffered, frames, started);
    let report = buffered.into_inner().cancellation.map_or(result, Err)?;
    // Dropping the frame sender closes the input pipe. Verify the normal EOF
    // path, reserving forced shutdown for failed or stalled publishers.
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Some(status) = child
            .0
            .try_wait()
            .map_err(|_| "could not wait for publisher")?
        {
            return if status.success() {
                Ok(report)
            } else {
                Err("publisher exited unsuccessfully".into())
            };
        }
        if Instant::now() >= deadline {
            return Err("publisher shutdown timed out".into());
        }
        thread::sleep(Duration::from_millis(20));
    }
}

struct Publisher(Child);

impl Drop for Publisher {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn parse_event(line: &str) -> Option<(u16, String)> {
    let event: Value = serde_json::from_str(line).ok()?;
    if event["state"] != "live" {
        return None;
    }
    let url = event["viewer"]
        .as_str()?
        .strip_prefix("http://127.0.0.1:")?;
    let (port, path) = url.split_once('/')?;
    let port_number = port.parse::<u16>().ok()?;
    let token = path.strip_suffix('/')?;
    (port_number != 0
        && port_number.to_string() == port
        && token.len() == 64
        && token.bytes().all(|byte| byte.is_ascii_hexdigit()))
    .then(|| (port_number, token.to_owned()))
}

fn send_frame(out: &mut impl Write, frame: usize) -> io::Result<()> {
    let [r, g, b] = RGB_MARKERS[frame];
    let pixels = [b, g, r, 255].repeat(usize::from(SIDE).pow(2));
    let pts = frame as u64 * 48_000 / u64::from(FPS);
    let mut packet = Vec::with_capacity(21 + pixels.len());
    packet.push(b'V');
    packet.extend_from_slice(&(pixels.len() as u32).to_le_bytes());
    packet.extend_from_slice(&pts.to_le_bytes());
    packet.extend_from_slice(&u32::from(SIDE).to_le_bytes());
    packet.extend_from_slice(&u32::from(SIDE).to_le_bytes());
    packet.extend_from_slice(&pixels);
    out.write_all(&packet)
}

struct TimedSocket<'a> {
    socket: TcpStream,
    deadline: Instant,
    checkpoint: &'a mut dyn FnMut() -> Result<(), String>,
    cancellation: Option<String>,
}

impl Read for TimedSocket<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if let Err(reason) = (self.checkpoint)() {
                self.cancellation = Some(reason);
                return Err(io::Error::other("benchmark interrupted"));
            }
            if Instant::now() >= self.deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            match self.socket.read(buf) {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                    ) =>
                {
                    continue
                }
                result => return result,
            }
        }
    }
}

fn bounded_line(reader: impl BufRead, limit: u64) -> io::Result<String> {
    let mut line = String::new();
    reader.take(limit).read_line(&mut line)?;
    if !line.ends_with('\n') {
        return Err(io::Error::other("missing line terminator"));
    }
    Ok(line)
}

fn http_headers(reader: &mut impl BufRead) -> Result<(), &'static str> {
    let line = bounded_line(&mut *reader, 256).map_err(|_| "could not read the HTTP response")?;
    if line != "HTTP/1.0 200 OK\r\n" {
        return Err("MJPEG viewer returned an unexpected HTTP status");
    }
    let mut multipart = false;
    for _ in 0..16 {
        let line =
            bounded_line(&mut *reader, 256).map_err(|_| "could not read the HTTP headers")?;
        if line == "\r\n" && multipart {
            return Ok(());
        }
        let (key, value) = line
            .split_once(':')
            .ok_or("invalid MJPEG response header")?;
        if key.eq_ignore_ascii_case("transfer-encoding")
            || key.eq_ignore_ascii_case("content-length")
        {
            return Err("unexpected HTTP body framing");
        }
        if key.eq_ignore_ascii_case("content-type") {
            if multipart || value.trim() != "multipart/x-mixed-replace; boundary=frame" {
                return Err("unexpected HTTP content type");
            }
            multipart = true;
        }
    }
    Err("too many MJPEG response headers")
}

fn read_jpeg(reader: &mut impl BufRead) -> Result<Vec<u8>, &'static str> {
    let boundary =
        bounded_line(&mut *reader, 32).map_err(|_| "could not read the frame boundary")?;
    let mime = bounded_line(&mut *reader, 64).map_err(|_| "could not read the frame type")?;
    let length = bounded_line(&mut *reader, 64).map_err(|_| "could not read the frame length")?;
    let end = bounded_line(&mut *reader, 8).map_err(|_| "could not read the frame header")?;
    if boundary != "--frame\r\n" || mime != "Content-Type: image/jpeg\r\n" || end != "\r\n" {
        return Err("invalid MJPEG frame envelope");
    }
    let length = length
        .strip_prefix("Content-Length: ")
        .and_then(|n| n.strip_suffix("\r\n"))
        .filter(|n| n.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|n| n.parse::<usize>().ok())
        .filter(|n| (1..=MAX_JPEG_BYTES).contains(n))
        .ok_or("invalid MJPEG frame length")?;
    let mut jpeg = vec![0; length];
    reader
        .read_exact(&mut jpeg)
        .map_err(|_| "could not read the JPEG payload")?;
    let mut end = [0; 2];
    reader
        .read_exact(&mut end)
        .map_err(|_| "could not read the JPEG terminator")?;
    if end != *b"\r\n" {
        return Err("invalid JPEG terminator");
    }
    Ok(jpeg)
}

fn identify_frame(jpeg: &[u8]) -> Result<Option<usize>, &'static str> {
    let mut decoder = JpegDecoder::new(Cursor::new(jpeg));
    decoder
        .decode_headers()
        .map_err(|_| "invalid JPEG header")?;
    let info = decoder.info().ok_or("missing JPEG dimensions")?;
    if info.width != SIDE || info.height != SIDE {
        return Ok(None);
    }
    let rgb = decoder.decode().map_err(|_| "could not decode JPEG")?;
    if rgb.len() != 3 * usize::from(SIDE).pow(2) {
        return Ok(None);
    }
    Ok(RGB_MARKERS.iter().position(|marker| {
        rgb.chunks_exact(3).all(|pixel| {
            pixel
                .iter()
                .zip(marker)
                .all(|(&actual, &expected)| actual.abs_diff(expected) <= 8)
        })
    }))
}

fn verify_frames(
    reader: &mut BufReader<TimedSocket<'_>>,
    frames: mpsc::SyncSender<usize>,
    started: Instant,
) -> Result<Value, String> {
    http_headers(reader)?;
    let mut submitted = 1;
    let mut verified = 0;
    let mut duplicates = 0;
    let mut latency_ms = Vec::new();
    let mut submitted_at = started;
    for _ in 0..(RGB_MARKERS.len() + 12) {
        let observed = identify_frame(&read_jpeg(reader)?)?;
        if observed == Some(verified) {
            latency_ms.push(submitted_at.elapsed().as_millis() as u64);
            verified += 1;
            if verified == RGB_MARKERS.len() {
                break;
            }
            submitted_at = Instant::now();
            frames
                .try_send(verified)
                .map_err(|_| "publisher could not accept the next frame")?;
            submitted += 1;
            reader.get_mut().deadline = submitted_at + Duration::from_secs(3);
        } else if verified
            .checked_sub(1)
            .is_some_and(|last| observed == Some(last))
        {
            duplicates += 1;
        } else {
            break;
        }
    }

    Ok(json!({
        "passed": verified == RGB_MARKERS.len(),
        "submitted_frames": submitted,
        "verified_frames": verified,
        "duplicate_frames": duplicates,
        "frame_latency_ms": latency_ms,
        "first_frame_latency_includes_startup": true,
        "width": SIDE,
        "height": SIDE,
        "fps": FPS
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_only_literal_local_viewer_capabilities() {
        let token = "ba".repeat(32);
        let event = |url: String| json!({"state":"live","viewer":url}).to_string();
        let valid = format!("http://127.0.0.1:12345/{token}/");
        assert!(parse_event(&event(valid.clone())).is_some_and(|(port, _)| port == 12345));
        for url in [
            valid.replace("127.0.0.1", "localhost"),
            valid.replace("127.0.0.1", "127.0.0.10"),
            valid.replace("12345", "0"),
            valid.replace("12345", "65536"),
            valid.replace("12345", "012345"),
            valid.replace("http:", "https:"),
            valid.replace(&token, &"g".repeat(64)),
            format!("{valid}mjpeg"),
            format!("{valid}?x=1"),
        ] {
            assert!(parse_event(&event(url)).is_none());
        }
        assert!(parse_event(r#"{"state":"failed"}"#).is_none());
    }

    #[test]
    fn rejects_invalid_http_and_multipart_framing() {
        let ok =
            b"HTTP/1.0 200 OK\r\nContent-Type: multipart/x-mixed-replace; boundary=frame\r\n\r\n";
        assert!(http_headers(&mut &ok[..]).is_ok());
        let chunked = b"HTTP/1.0 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
        assert!(http_headers(&mut &chunked[..]).is_err());
        let good = b"--frame\r\nContent-Type: image/jpeg\r\nContent-Length: 3\r\n\r\nabc\r\n";
        assert_eq!(read_jpeg(&mut &good[..]).unwrap(), b"abc");
        assert!(read_jpeg(&mut &good[..good.len() - 1]).is_err());
        let oversized = b"--frame\r\nContent-Type: image/jpeg\r\nContent-Length: 9999999\r\n\r\n";
        assert!(read_jpeg(&mut &oversized[..]).is_err());
    }
}

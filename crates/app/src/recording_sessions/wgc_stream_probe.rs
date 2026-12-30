use screencraft_control::{StreamMode, StreamProfile, StreamStatus};
use screencraft_engine::LiveSubscription;
use std::{
    io::{self, BufRead, BufReader, Cursor, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

const WIDTH: u32 = 192;
const HEIGHT: u32 = 108;
const IO_SLICE: Duration = Duration::from_millis(100);

pub(super) fn probe(feed: LiveSubscription) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_millis(3500);
    let executable = std::env::var_os("SCREENCRAFT_WGC_PUBLISHER")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or("SCREENCRAFT_WGC_PUBLISHER must specify an absolute publisher path")?;
    let profile = StreamProfile {
        mode: StreamMode::Mjpeg,
        max_side: WIDTH,
        fps: 15,
        ..Default::default()
    };
    let first = feed
        .frames
        .recv_timeout(Duration::from_secs(1))
        .map_err(|error| format!("Could not receive the covered WGC window frame: {error}"))?;
    let mut publisher =
        crate::streaming::Publisher::launch(executable, &profile, first, feed, None)?;
    let mut status = StreamStatus::default();
    let viewer = loop {
        publisher.poll(&mut status)?;
        if status.state == "live" {
            if let Some(viewer) = &publisher.viewer {
                break viewer;
            }
        }
        if Instant::now() >= deadline {
            return Err("MJPEG publisher did not start before the probe deadline".into());
        }
        thread::sleep(Duration::from_millis(10));
    };
    receive_frames(viewer, deadline).map_err(|error| format!("MJPEG loopback probe: {error}"))
}

fn receive_frames(viewer: &str, deadline: Instant) -> io::Result<()> {
    let (port, token) = viewer
        .strip_prefix("http://127.0.0.1:")
        .and_then(|path| path.strip_suffix('/'))
        .and_then(|path| path.split_once('/'))
        .and_then(|(port, token)| Some((port.parse::<u16>().ok()?, token)))
        .filter(|(port, token)| {
            *port != 0 && token.len() == 64 && token.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
        .ok_or_else(|| io::Error::other("Invalid local viewer URL"))?;
    let mut socket = TcpStream::connect_timeout(
        &SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        remaining(deadline)?,
    )?;
    socket.set_write_timeout(Some(remaining(deadline)?))?;
    // HTTP/1.0 carries the multipart stream without HTTP chunk framing.
    write!(
        socket,
        "GET /{token}/mjpeg HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    )?;
    socket.set_read_timeout(Some(IO_SLICE))?;
    let mut reader = BufReader::new(DeadlineSocket { socket, deadline });
    if read_line(&mut reader)? != "HTTP/1.0 200 OK\r\n" {
        return Err(io::Error::other("Viewer did not return HTTP 200"));
    }
    let mut multipart = false;
    loop {
        let header = read_line(&mut reader)?;
        if header == "\r\n" {
            break;
        }
        multipart |= header
            .eq_ignore_ascii_case("Content-Type: multipart/x-mixed-replace; boundary=frame\r\n");
    }
    if !multipart {
        return Err(io::Error::other("Viewer did not return an MJPEG stream"));
    }

    for _ in 0..3 {
        if read_line(&mut reader)? != "--frame\r\n"
            || read_line(&mut reader)? != "Content-Type: image/jpeg\r\n"
        {
            return Err(io::Error::other("Invalid MJPEG frame header"));
        }
        let length = read_line(&mut reader)?
            .strip_prefix("Content-Length: ")
            .and_then(|value| value.trim_end().parse::<usize>().ok())
            .filter(|length| (1..=64 * 1024).contains(length))
            .ok_or_else(|| io::Error::other("Invalid JPEG length"))?;
        if read_line(&mut reader)? != "\r\n" {
            return Err(io::Error::other("Missing MJPEG frame header terminator"));
        }
        let mut jpeg = vec![0; length];
        reader.read_exact(&mut jpeg)?;
        if read_line(&mut reader)? != "\r\n" {
            return Err(io::Error::other("Missing MJPEG frame terminator"));
        }
        verify_green(&jpeg)?;
    }
    Ok(())
}

fn read_line(reader: &mut impl BufRead) -> io::Result<String> {
    let mut line = String::new();
    reader.take(1024).read_line(&mut line)?;
    if !line.ends_with("\r\n") {
        return Err(io::Error::other("Missing MJPEG line terminator"));
    }
    Ok(line)
}

fn verify_green(jpeg: &[u8]) -> io::Result<()> {
    use image::{codecs::jpeg::JpegDecoder, DynamicImage, ImageDecoder};

    let decoder = JpegDecoder::new(Cursor::new(jpeg)).map_err(io::Error::other)?;
    if decoder.dimensions() != (WIDTH, HEIGHT) {
        return Err(io::Error::other(format!(
            "Unexpected MJPEG frame dimensions {:?}",
            decoder.dimensions()
        )));
    }
    let rgb = DynamicImage::from_decoder(decoder)
        .map_err(io::Error::other)?
        .into_rgb8();
    let center = rgb.get_pixel(WIDTH / 2, HEIGHT / 2);
    if center[0] >= 100 || center[1] <= 150 || center[2] >= 100 {
        return Err(io::Error::other(format!(
            "MJPEG frame center was not green: {:?}",
            center.0
        )));
    }
    if rgb
        .pixels()
        .any(|pixel| pixel[0] > 150 && pixel[1] < 100 && pixel[2] < 100)
    {
        return Err(io::Error::other(
            "MJPEG frame contained red from the cover window",
        ));
    }
    Ok(())
}

fn remaining(deadline: Instant) -> io::Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|duration| !duration.is_zero())
        .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "Probe deadline expired"))
}

struct DeadlineSocket {
    socket: TcpStream,
    deadline: Instant,
}

impl Read for DeadlineSocket {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            remaining(self.deadline)?;
            match self.socket.read(buf) {
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                    ) => {}
                result => return result,
            }
        }
    }
}

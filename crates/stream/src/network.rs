use crate::{feed::Feed, notify, rtmp::Rtmp, ts, Video};
use anyhow::Result;
use screencraft_control::{StreamMode, StreamProfile};
use serde_json::json;
use std::time::{Duration, Instant};
use tokio::time::{sleep, timeout};
use url::Url;
use zvidlib_core::{
    AudioBuffer, AudioEncoderConfig, AudioEncoderFactory, Codec, CodecProfile, FrameIndex, Limits,
    SampleRange,
};

enum Output {
    Flv(Box<Rtmp>),
    Ts(ts::Sender),
}

pub async fn publish(feed: &Feed, config: &StreamProfile, url: &Url) -> Result<()> {
    for attempt in 0..4 {
        if feed.stopped() {
            break;
        }
        match session(feed, config, url).await {
            Ok(()) => break,
            Err(e) if attempt == 3 || !config.reconnect => return Err(e),
            Err(_) => {
                notify(json!({"state":"reconnecting"}));
                sleep(Duration::from_secs(1 << attempt)).await;
                feed.resync();
            }
        }
    }
    Ok(())
}

async fn session(feed: &Feed, c: &StreamProfile, url: &Url) -> Result<()> {
    let mut output = timeout(Duration::from_secs(8), async {
        if c.mode == StreamMode::Srt {
            ts::Sender::connect(url).await.map(Output::Ts)
        } else {
            Rtmp::connect(url).await.map(|r| Output::Flv(Box::new(r)))
        }
    })
    .await??;
    let mut video = Video::new(c, &feed.video())?;
    let limits = Limits::default();
    let mut aac = zvidlib_aac_encoder::native_aac_audio_encoder_factory().create(
        &AudioEncoderConfig {
            codec: Codec::Aac,
            profile: CodecProfile::AacLowComplexity,
            sample_rate: 48000,
            channels: 2,
            timescale: 48000,
            configuration: 128000u32.to_be_bytes().to_vec(),
        },
        &limits,
    )?;
    let start = Instant::now();
    let mut report = start;
    let (mut slot, mut frames, mut bytes, mut sample, mut sent) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let fps = c.fps as u64;
    let limit = Duration::from_secs(5);
    while !feed.stopped() {
        let us = start.elapsed().as_micros() as u64;
        if us >= slot * 1_000_000 / fps {
            slot = slot.max(us * fps / 1_000_000);
            for packet in video.encode(&feed.video(), (slot * 1_000_000 / fps) as i64)? {
                let t = packet.pts_us.max(0) as u64;
                bytes += packet.data.len() as u64;
                match &mut output {
                    Output::Flv(r) => {
                        timeout(
                            limit,
                            r.video((t / 1000) as u32, packet.key, &video.avcc(), &packet.data),
                        )
                        .await??
                    }
                    Output::Ts(s) => {
                        timeout(limit, s.send(true, packet.key, t, &video.annex_b(&packet)?))
                            .await??
                    }
                }
                frames += 1;
                if frames == 1 {
                    notify(json!({"state":"live"}));
                }
            }
            slot += 1;
        }
        if us >= sample * 1_000_000 / 48000 {
            let buffer = AudioBuffer::new(
                SampleRange::new(sample, sample + 1024)?,
                48000,
                2,
                feed.audio(1024),
                &limits,
            )?;
            for packet in aac.encode(FrameIndex(sample / 1024), buffer).await? {
                let t = sent * 1_000_000 / 48000;
                bytes += packet.data.len() as u64;
                match &mut output {
                    Output::Flv(r) => {
                        timeout(limit, r.audio((t / 1000) as u32, &packet.data)).await??
                    }
                    Output::Ts(s) => {
                        timeout(limit, s.send(false, false, t, &packet.data)).await??
                    }
                }
                sent += 1024;
            }
            sample += 1024;
        }
        if frames > 0 && report.elapsed() >= Duration::from_secs(1) {
            let kbps = bytes * 8000 / report.elapsed().as_micros() as u64;
            notify(
                json!({"state":"live","frames":frames,"dropped_frames":slot.saturating_sub(frames)+feed.dropped(),"bitrate_kbps":kbps}),
            );
            report = Instant::now();
            bytes = 0;
        }
        let due = (slot * 1_000_000 / fps).min(sample * 1_000_000 / 48000);
        let wait = Duration::from_micros(due).saturating_sub(start.elapsed());
        match &mut output {
            Output::Flv(r) => timeout(limit, r.receive("", wait)).await??,
            Output::Ts(_) => sleep(wait).await,
        }
    }
    Ok(())
}

#[cfg(all(test, any(windows, target_os = "macos")))]
mod tests {
    use super::*;
    use std::{
        process::{Command, Stdio},
        sync::Arc,
    };

    fn packet(k: u8, t: u64, a: u32, b: u32, data: &[u8]) -> Vec<u8> {
        [
            &[k][..],
            &(data.len() as u32).to_le_bytes(),
            &t.to_le_bytes(),
            &a.to_le_bytes(),
            &b.to_le_bytes(),
            data,
        ]
        .concat()
    }
    fn generate(feed: Arc<Feed>) {
        let start = Instant::now();
        for n in 0..180 {
            let t = n * 960;
            if n % 4 == 0 {
                let color = if n % 40 < 20 {
                    [0, 0, 240, 255]
                } else {
                    [0, 240, 0, 255]
                };
                feed.read(
                    &packet(b'V', t, 320, 180, &color.repeat(320 * 180))[..],
                    320,
                )
                .unwrap();
            }
            let mut pcm = Vec::new();
            for pos in t..t + 960 {
                for hz in [440., 660.] {
                    pcm.extend(
                        (0.3 * (pos as f32 * std::f32::consts::TAU * hz / 48000.).sin())
                            .to_le_bytes(),
                    );
                }
            }
            feed.read(&packet(b'A', t, 100, 0, &pcm)[..], 320).unwrap();
            std::thread::sleep(Duration::from_millis((n + 1) * 20).saturating_sub(start.elapsed()));
        }
        feed.stop();
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "set SCREENCRAFT_TEST_FFMPEG to an independent FFmpeg receiver with SRT"]
    async fn network_loopback() {
        let ffmpeg = std::env::var_os("SCREENCRAFT_TEST_FFMPEG").unwrap();
        for mode in [StreamMode::Rtmp, StreamMode::Srt] {
            let tcp = mode == StreamMode::Rtmp;
            let port = if tcp {
                std::net::TcpListener::bind("127.0.0.1:0")
                    .unwrap()
                    .local_addr()
                    .unwrap()
                    .port()
            } else {
                std::net::UdpSocket::bind("127.0.0.1:0")
                    .unwrap()
                    .local_addr()
                    .unwrap()
                    .port()
            };
            let url = if tcp {
                format!("rtmp://127.0.0.1:{port}/live/fixture")
            } else {
                format!("srt://127.0.0.1:{port}")
            };
            let mut cmd = Command::new(&ffmpeg);
            cmd.args(["-nostdin", "-loglevel", "error"]);
            if tcp {
                cmd.args(["-listen", "1", "-timeout", "8"]);
            }
            let dst = std::env::temp_dir().join(format!("sc-{}.mkv", uuid::Uuid::new_v4()));
            let input = if tcp {
                url.clone()
            } else {
                format!("{url}?mode=listener&latency=120000&timeout=6000000&listen_timeout=8000000")
            };
            let mut receiver = cmd
                .args(["-i", &input, "-c", "copy"])
                .arg(&dst)
                .stdin(Stdio::null())
                .spawn()
                .unwrap();
            sleep(Duration::from_millis(650)).await;
            let f = Arc::new(Feed::new());
            let writer = f.clone();
            let sender = std::thread::spawn(move || generate(writer));
            sleep(Duration::from_millis(140)).await;
            let c = StreamProfile {
                mode,
                fps: 12,
                reconnect: false,
                ..Default::default()
            };
            let result = publish(&f, &c, &Url::parse(&url).unwrap()).await;
            f.stop();
            sender.join().unwrap();
            let until = Instant::now() + Duration::from_secs(8);
            while receiver.try_wait().unwrap().is_none() && Instant::now() < until {
                sleep(Duration::from_millis(50)).await;
            }
            let _ = receiver.kill();
            let _ = receiver.wait();
            result.unwrap();
            let decode = |args: &[&str]| {
                let output = Command::new(&ffmpeg)
                    .args(["-nostdin", "-loglevel", "error", "-i"])
                    .arg(&dst)
                    .args(args)
                    .arg("-")
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                output.stdout
            };
            let video = decode(&[
                "-an",
                "-vf",
                "scale=1:1",
                "-pix_fmt",
                "rgb24",
                "-f",
                "rawvideo",
            ]);
            let audio = decode(&["-vn", "-ac", "2", "-ar", "48000", "-f", "f32le"]);
            eprintln!(
                "{mode:?}: {} decoded frames and {} stereo samples",
                video.len() / 3,
                audio.len() / 8
            );
            assert!(
                video.len() >= 25 * 3
                    && video.chunks_exact(3).any(|p| p[0] > 180)
                    && video.chunks_exact(3).any(|p| p[1] > 180)
            );
            assert!(audio.len() > 8 * 48000 * 2);
            for (ch, hz) in [440., 660.].into_iter().enumerate() {
                let tone = |freq: f64| {
                    let (mut x, mut y) = (0., 0.);
                    for (n, p) in audio.chunks_exact(8).enumerate() {
                        let a = n as f64 * std::f64::consts::TAU * freq / 48000.;
                        let s = f32::from_le_bytes(p[4 * ch..][..4].try_into().unwrap()) as f64;
                        x += a.sin() * s;
                        y += a.cos() * s;
                    }
                    x.hypot(y) / (audio.len() / 8) as f64
                };
                assert!(tone(hz) > 0.03 && tone(hz) > 3. * tone(1100. - hz));
            }
            std::fs::remove_file(dst).unwrap();
        }
    }
}

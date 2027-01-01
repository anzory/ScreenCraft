#![cfg(windows)]

use screencraft_audio::{process::ProcessAudio, AudioBlock, Clock, OUT_CHANNELS, OUT_RATE};
use std::f64::consts::TAU;
use std::io::{Read, Write};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

const OPT_IN: &str = "SCREENCRAFT_TEST_PROCESS_ISOLATION";
const CHILD_TONE: &str = "SCREENCRAFT_TEST_PROCESS_ISOLATION_CHILD_TONE";
const TONES: [u32; 2] = [530, 970];
const PLAY_MS: u32 = 2400;
const POLL: Duration = Duration::from_millis(10);
const EXIT_TIMEOUT: Duration = Duration::from_secs(2);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const IDLE_PRIORITY_CLASS: u32 = 0x0000_0040;

#[link(name = "winmm")]
extern "system" {
    fn PlaySoundW(sound: *const u16, module: *mut core::ffi::c_void, flags: u32) -> i32;
}

#[test]
#[ignore = "plays two quiet synthetic tones through the Windows default audio output"]
fn process_isolation() {
    assert_eq!(std::env::var(OPT_IN).as_deref(), Ok("1"));
    let args: Vec<_> = std::env::args().skip(1).collect();
    assert!(args.iter().any(|arg| arg == "--ignored"));
    assert!(args.iter().any(|arg| arg == "--exact"));
    assert!(args.iter().any(|arg| arg == "process_isolation"));

    if let Some(frequency) = std::env::var_os(CHILD_TONE) {
        let frequency = frequency.to_str().unwrap().parse().unwrap();
        assert!(TONES.contains(&frequency));
        play_child(frequency);
        return;
    }

    let clock = Clock::start();
    // On unwind, terminate tone children before dropping the capture workers.
    let streams;
    let mut children = TONES.map(ToneProcess::spawn);
    streams = children.each_ref().map(|child| {
        let (tx, rx) = mpsc::channel();
        let capture = ProcessAudio::start(child.0.id(), clock.clone(), tx).unwrap();
        (capture, rx)
    });
    for child in &mut children {
        child.0.stdin.as_mut().unwrap().write_all(b"P").unwrap();
    }

    let mut captured = [Captured::default(), Captured::default()];
    let capture_deadline = Instant::now() + Duration::from_millis(u64::from(PLAY_MS) + 650);
    while Instant::now() < capture_deadline {
        for ((stream, rx), capture) in streams.iter().zip(&mut captured) {
            assert!(!stream.failure_flag().load(Ordering::Acquire));
            while Instant::now() < capture_deadline {
                match rx.try_recv() {
                    Ok(block) => capture.push(block),
                    Err(TryRecvError::Empty) => break,
                    Err(error) => panic!("capture stopped before its child exited: {error}"),
                }
            }
        }
        thread::sleep(POLL);
    }

    let first = captured[0].verify(0);
    let second = captured[1].verify(1);
    let overlap = first.1.min(second.1).saturating_sub(first.0.max(second.0));
    println!("Simultaneous tone coverage: {} ms", overlap / 1_000_000);
    assert!(overlap >= 1_000_000_000, "tone overlap was {overlap} ns");

    for (index, child) in children.iter_mut().enumerate() {
        let (stream, rx) = &streams[index];
        let failed = stream.failure_flag();
        assert!(!failed.load(Ordering::Acquire));
        // Closing the pipe releases the child after its finite synchronous playback.
        drop(child.0.stdin.take());
        let deadline = Instant::now() + EXIT_TIMEOUT;
        let status = loop {
            if let Some(status) = child.0.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "tone child {index} did not exit");
            thread::sleep(POLL);
        };
        assert!(status.success(), "tone child {index} failed: {status}");
        loop {
            assert!(Instant::now() < deadline, "capture {index} did not stop");
            match rx.try_recv() {
                Err(TryRecvError::Disconnected) if failed.load(Ordering::Acquire) => break,
                Ok(_) => continue,
                Err(_) => thread::sleep(POLL),
            }
        }
        if index == 0 {
            assert!(!streams[1].0.failure_flag().load(Ordering::Acquire));
        }
    }
}

struct ToneProcess(Child);

impl ToneProcess {
    fn spawn(frequency: u32) -> Self {
        Self(
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--ignored",
                    "--exact",
                    "process_isolation",
                    "--test-threads=1",
                ])
                .env(CHILD_TONE, frequency.to_string())
                .creation_flags(CREATE_NO_WINDOW | IDLE_PRIORITY_CLASS)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("start tone child"),
        )
    }
}

impl Drop for ToneProcess {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        if let Ok(Some(_)) = self.0.try_wait() {
            return;
        }
        let _ = self.0.kill();
        let deadline = Instant::now() + EXIT_TIMEOUT;
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.0.try_wait() {
                return;
            }
            thread::sleep(POLL);
        }
    }
}

fn play_child(frequency: u32) {
    let mut input = std::io::stdin().lock();
    let mut command = [0];
    input
        .read_exact(&mut command)
        .expect("playback authorization");
    assert_eq!(command, *b"P");
    let wave = tone_wave(frequency);
    // Use synchronous memory playback with the default-sound fallback disabled.
    const SND_MEMORY: u32 = 0x0004;
    const SND_NODEFAULT: u32 = 0x0002;
    let played = unsafe {
        PlaySoundW(
            wave.as_ptr().cast(),
            std::ptr::null_mut(),
            SND_MEMORY | SND_NODEFAULT,
        )
    };
    assert_ne!(played, 0, "WinMM could not play the test tone");
    assert_eq!(
        input.read(&mut command).unwrap(),
        0,
        "expected parent to close pipe"
    );
}

fn tone_wave(frequency: u32) -> Vec<u8> {
    let frames = OUT_RATE * PLAY_MS / 1000;
    let block_bytes = 4_u16;
    let data_bytes = frames * u32::from(block_bytes);
    let mut wave = Vec::with_capacity(44 + data_bytes as usize);
    wave.extend_from_slice(b"RIFF");
    wave.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    wave.extend_from_slice(b"WAVEfmt ");
    wave.extend_from_slice(&16_u32.to_le_bytes());
    wave.extend_from_slice(&1_u16.to_le_bytes()); // PCM
    wave.extend_from_slice(&2_u16.to_le_bytes()); // stereo
    wave.extend_from_slice(&OUT_RATE.to_le_bytes());
    wave.extend_from_slice(&(OUT_RATE * u32::from(block_bytes)).to_le_bytes());
    wave.extend_from_slice(&block_bytes.to_le_bytes());
    wave.extend_from_slice(&16_u16.to_le_bytes());
    wave.extend_from_slice(b"data");
    wave.extend_from_slice(&data_bytes.to_le_bytes());
    for frame in 0..frames {
        let phase = TAU * f64::from(frequency) * f64::from(frame) / f64::from(OUT_RATE);
        // A 10 ms fade at either end limits clicks. 327 / 32768 is below 0.01.
        let fade = frame.min(frames - 1 - frame).min(OUT_RATE / 100);
        let sample = (327.0 * phase.sin() * f64::from(fade) / f64::from(OUT_RATE / 100)) as i16;
        let bytes = sample.to_le_bytes();
        wave.extend_from_slice(&bytes);
        wave.extend_from_slice(&bytes);
    }
    wave
}

#[derive(Default)]
struct Captured {
    samples: Vec<f32>,
    packet_starts: Vec<(usize, u64)>,
}

impl Captured {
    fn push(&mut self, block: AudioBlock) {
        assert_eq!(block.sample_rate, OUT_RATE);
        assert_eq!(usize::from(block.channels), OUT_CHANNELS);
        assert_eq!(block.data.len() % OUT_CHANNELS, 0);
        assert!(!block.data.is_empty());
        assert!(block.data.iter().all(|sample| sample.is_finite()));
        if let Some(&(_, previous_pts)) = self.packet_starts.last() {
            assert!(
                block.pts_ns > previous_pts,
                "capture timestamps did not increase"
            );
        }
        assert!(self.samples.len() + block.data.len() <= OUT_RATE as usize * OUT_CHANNELS * 10);
        self.packet_starts.push((self.samples.len(), block.pts_ns));
        self.samples.extend(block.data);
    }

    fn verify(&self, index: usize) -> (u64, u64) {
        const WINDOW_NS: u64 = 100_000_000;
        let window_samples = OUT_RATE as usize / 10 * OUT_CHANNELS;
        let mut run = None;
        let mut longest = (0, 0, 0);
        let mut peaks = [0f64; 2];
        for (window, samples) in self.samples.chunks_exact(window_samples).enumerate() {
            let offset = window * window_samples;
            let packet = self
                .packet_starts
                .partition_point(|&(start, _)| start <= offset)
                - 1;
            let (start, packet_pts) = self.packet_starts[packet];
            let frame_offset = (offset - start) / OUT_CHANNELS;
            let pts = packet_pts + frame_offset as u64 * 1_000_000_000 / u64::from(OUT_RATE);
            let expected = spectral_amplitude(samples, TONES[index]);
            let rejected = spectral_amplitude(samples, TONES[1 - index]);
            peaks[0] = peaks[0].max(expected);
            peaks[1] = peaks[1].max(rejected);
            assert!(expected.is_finite() && rejected.is_finite());
            assert!(
                rejected <= 0.000_03_f64.max(expected * 0.1),
                "{} Hz leaked into capture {}: expected amplitude {expected}, rejected {rejected}",
                TONES[1 - index],
                index
            );
            if expected < 0.000_1 {
                run = None;
                continue;
            }
            let (first, windows) = run
                .filter(|&(_, previous_end, _): &(u64, u64, usize)| {
                    previous_end.abs_diff(pts) <= 25_000_000
                })
                .map_or((pts, 1), |(first, _, windows)| (first, windows + 1));
            let end = pts + WINDOW_NS;
            run = Some((first, end, windows));
            if windows > longest.2 {
                longest = (first, end, windows);
            }
        }
        println!(
            "{} Hz: peak {:.8}, other frequency peak {:.8}",
            TONES[index], peaks[0], peaks[1]
        );
        assert!(
            longest.2 >= 12,
            "{} Hz was not sustained in capture {index}: {longest:?}",
            TONES[index]
        );
        (longest.0, longest.1)
    }
}

#[test]
fn spectral_probe_distinguishes_the_two_reference_tones() {
    for (index, frequency) in TONES.into_iter().enumerate() {
        let wav = tone_wave(frequency);
        let pcm: Vec<_> = wav[44..]
            .chunks_exact(2)
            .map(|pair| i16::from_le_bytes([pair[0], pair[1]]) as f32 / 32768.)
            .collect();
        assert!(pcm.iter().all(|s| s.abs() <= 0.01));
        let samples = &pcm[9600..19200];
        assert!(spectral_amplitude(samples, frequency) > 0.009);
        assert!(spectral_amplitude(samples, TONES[1 - index]) < 0.00001);
        let captured = Captured {
            samples: pcm,
            packet_starts: vec![(0, 0)],
        };
        assert_eq!(captured.verify(index), (0, 2_400_000_000));
    }
}

#[test]
#[should_panic(expected = "970 Hz leaked into capture 0")]
fn spectral_probe_rejects_mixed_audio() {
    let [a, b] = TONES.map(tone_wave);
    let samples = a[44..]
        .chunks_exact(2)
        .zip(b[44..].chunks_exact(2))
        .map(|(a, b)| {
            let sample = |s: &[u8]| i16::from_le_bytes([s[0], s[1]]) as f32 / 32768.;
            sample(a) + sample(b)
        })
        .collect();
    Captured {
        samples,
        packet_starts: vec![(0, 0)],
    }
    .verify(0);
}

fn spectral_amplitude(samples: &[f32], frequency: u32) -> f64 {
    let mut projection = [(0.0, 0.0); OUT_CHANNELS];
    let radians_per_frame = TAU * f64::from(frequency) / f64::from(OUT_RATE);
    for (frame, stereo) in samples.chunks_exact(OUT_CHANNELS).enumerate() {
        let (sin, cos) = (radians_per_frame * frame as f64).sin_cos();
        for (&sample, (real, imag)) in stereo.iter().zip(&mut projection) {
            *real += f64::from(sample) * cos;
            *imag += f64::from(sample) * sin;
        }
    }
    let normalization = 2.0 * OUT_CHANNELS as f64 / samples.len() as f64;
    projection
        .into_iter()
        .map(|(real, imag)| normalization * real.hypot(imag))
        .fold(0.0, f64::max)
}

use crate::clock::Clock;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, StreamConfig};
use std::sync::mpsc::Sender;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    Microphone,
    System,
}

/// Backend error descriptions can include device names. Keep them out of persistent logs.
pub fn stream_error_kind(error: &cpal::StreamError) -> &'static str {
    match error {
        cpal::StreamError::DeviceNotAvailable => "device unavailable",
        cpal::StreamError::StreamInvalidated => "stream invalidated",
        cpal::StreamError::BufferUnderrun => "buffer underrun or overrun",
        cpal::StreamError::BackendSpecific { .. } => "audio backend failure",
    }
}

/// A block as the device delivered it.
#[derive(Debug)]
pub struct AudioBlock {
    pub source: Source,
    /// Capture time of the first frame, on the shared `Clock`.
    pub pts_ns: u64,
    pub sample_rate: u32,
    pub channels: u16,
    pub data: Vec<f32>,
}

#[derive(Clone, Debug, Default)]
pub struct CaptureConfig {
    /// `DeviceInfo::id` of a microphone; `None` for the default input.
    pub microphone: Option<String>,
    pub use_microphone: bool,
    /// Loopback device id, or `None` for the default output (Windows) / nothing elsewhere.
    pub system: Option<String>,
    pub use_system: bool,
}

pub struct AudioCapture {
    streams: Vec<cpal::Stream>,
    pub microphone_format: Option<(u32, u16)>,
    pub system_format: Option<(u32, u16)>,
}

// Adjacent callbacks can differ by up to 40 ms with ±20 ms of jitter. Leave room
// for that swing without masking a roughly 100 ms interruption plus jitter.
const GAP_THRESHOLD_NS: u64 = 55_000_000;

/// Estimates the first sample's timestamp from a device frame count and callback time.
pub struct SampleClock {
    rate: u32,
    segment: Option<ClockSegment>,
}

#[derive(Default)]
struct ClockSegment {
    start_ns: u64,
    frames: u64,
    previous_arrival_ns: u64,
    filtered_error_ns: f64,
    adjustment_ns: f64,
}

fn sample_duration_ns(frames: u64, rate: u32) -> u64 {
    let ns = u128::from(frames) * 1_000_000_000 / u128::from(rate);
    ns.min(u128::from(u64::MAX)) as u64
}

impl SampleClock {
    /// Creates a clock for the nominal device sample rate in frames per second.
    pub fn new(rate: u32) -> Self {
        Self { rate: rate.max(1), segment: None }
    }

    /// Stamps the first frame on the callback's monotonic timebase, in nanoseconds.
    /// Empty callbacks return `None` and leave the clock unchanged.
    pub fn stamp(&mut self, frames: u64, arrival_ns: u64) -> Option<u64> {
        if frames == 0 {
            return None;
        }
        let duration = sample_duration_ns(frames, self.rate);
        let observed_start = arrival_ns.saturating_sub(duration);
        let segment = self.segment.get_or_insert(ClockSegment {
            start_ns: observed_start,
            previous_arrival_ns: arrival_ns,
            ..Default::default()
        });
        let mut pts = segment.start_ns.saturating_add(sample_duration_ns(segment.frames, self.rate))
            .saturating_add_signed(segment.adjustment_ns.round() as i64);
        let gap = observed_start.saturating_sub(segment.previous_arrival_ns);
        if gap >= GAP_THRESHOLD_NS && observed_start.saturating_sub(pts) >= GAP_THRESHOLD_NS {
            // A real interruption advances both clocks. Do not accumulate delay
            // from the same interruption twice when callbacks arrive in a burst.
            pts = observed_start;
            *segment = ClockSegment { start_ns: pts, ..Default::default() };
        } else {
            // Track persistent device drift, not individual callback timestamps.
            // Smooth over two seconds, then slew at most 1 ms per second, within
            // StreamAligner's continuous resampling range (3 ms per second).
            let dt = duration as f64;
            let error = (observed_start as i128 - pts as i128) as f64;
            segment.filtered_error_ns += (error - segment.filtered_error_ns) * dt / (2e9 + dt);
            segment.adjustment_ns += dt * (segment.filtered_error_ns / 4e9).clamp(-0.001, 0.001);
        }
        segment.frames = segment.frames.saturating_add(frames);
        segment.previous_arrival_ns = arrival_ns;
        Some(pts)
    }
}

fn build(
    device: &cpal::Device,
    config: cpal::SupportedStreamConfig,
    source: Source,
    clock: Clock,
    tx: Sender<AudioBlock>,
) -> Result<cpal::Stream, String> {
    let rate = config.sample_rate();
    let channels = config.channels();
    let sc: StreamConfig = config.config();
    macro_rules! stream {
        ($t:ty, $conv:expr) => {{
            let clock = clock.clone();
            let tx = tx.clone();
            let mut sample_clock = SampleClock::new(rate);
            device.build_input_stream(
                &sc,
                move |data: &[$t], _| {
                    let frames = data.len() / channels.max(1) as usize;
                    let Some(pts_ns) = sample_clock.stamp(frames as u64, clock.now_ns()) else {
                        return;
                    };
                    let conv: fn($t) -> f32 = $conv;
                    let _ = tx.send(AudioBlock {
                        source,
                        pts_ns,
                        sample_rate: rate,
                        channels,
                        data: data.iter().map(|&s| conv(s)).collect(),
                    });
                },
                move |e| {
                    log::warn!(target: "screencraft", "audio input {source:?}, {}", stream_error_kind(&e));
                    eprintln!("audio stream error ({source:?}): {e}");
                },
                None,
            )
        }};
    }
    let s = match config.sample_format() {
        SampleFormat::F32 => stream!(f32, |s| s),
        SampleFormat::I16 => stream!(i16, |s| s as f32 / 32768.0),
        SampleFormat::U16 => stream!(u16, |s| (s as f32 - 32768.0) / 32768.0),
        SampleFormat::I32 => stream!(i32, |s| s as f32 / 2_147_483_648.0),
        other => return Err(format!("unsupported sample format {other:?}")),
    }
    .map_err(|e| e.to_string())?;
    Ok(s)
}

impl AudioCapture {
    /// Open and start the requested devices. Blocks are sent on `tx` from the audio threads.
    pub fn start(cfg: &CaptureConfig, clock: &Clock, tx: Sender<AudioBlock>) -> Result<Self, String> {
        let host = cpal::default_host();
        let mut streams = Vec::new();
        let mut microphone_format = None;
        let mut system_format = None;

        if cfg.use_microphone {
            // The chosen microphone may be unplugged, switched off or renumbered since it was
            // saved; rather than failing, fall back to one that works (the system default first).
            let chosen = cfg.microphone.as_ref().and_then(|id| id.parse::<cpal::DeviceId>().ok()).and_then(|i| host.device_by_id(&i));
            let device = chosen
                .or_else(|| host.default_input_device())
                .or_else(|| host.input_devices().ok().and_then(|mut it| it.find(|d| d.default_input_config().is_ok())))
                .ok_or_else(|| "no microphone found".to_string())?;
            let conf = device.default_input_config().map_err(|e| format!("microphone: {e}"))?;
            microphone_format = Some((conf.sample_rate(), conf.channels()));
            streams.push(build(&device, conf, Source::Microphone, clock.clone(), tx.clone())?);
        }

        if cfg.use_system {
            // Windows: an output device opened as input is WASAPI loopback. Linux: a monitor
            // source is a normal input. macOS has no cpal loopback; ScreenCaptureKit supplies it.
            let by_id = cfg.system.as_ref().and_then(|id| id.parse::<cpal::DeviceId>().ok()).and_then(|i| host.device_by_id(&i));
            #[cfg(windows)]
            let found = by_id.or_else(|| host.default_output_device()).map(|d| {
                let c = d.default_output_config();
                (d, c)
            });
            #[cfg(not(windows))]
            let found = by_id.or_else(|| {
                host.input_devices().ok().and_then(|mut it| {
                    it.find(|d| d.description().map(|x| x.name().to_lowercase().contains("monitor")).unwrap_or(false))
                })
            }).map(|d| {
                let c = d.default_input_config();
                (d, c)
            });
            match found {
                Some((device, Ok(conf))) => {
                    system_format = Some((conf.sample_rate(), conf.channels()));
                    streams.push(build(&device, conf, Source::System, clock.clone(), tx.clone())?);
                }
                Some((_, Err(e))) => return Err(format!("system audio: {e}")),
                None => return Err("no system-audio loopback device on this platform".into()),
            }
        }

        for s in &streams {
            s.play().map_err(|e| e.to_string())?;
        }
        Ok(Self { streams, microphone_format, system_format })
    }

    pub fn stop(self) {
        drop(self.streams);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{StreamAligner, OUT_RATE};

    #[test]
    fn callback_jitter_does_not_insert_silence_or_drop_samples() {
        const ORIGIN: u64 = 1_000_000_000;
        const JITTER_MS: [i64; 8] = [0, 17, -11, 20, -8, 3, -18, 8];
        const BLOCK_SIZES: [u64; 5] = [479, 311, 1008, 517, 960];
        for rate in [44_100, 48_000] {
            let mut clock = SampleClock::new(rate);
            let mut aligner = StreamAligner::new(ORIGIN, rate, 2);
            let samples = vec![0.25; 2 * 1008];
            let mut counted = 0;
            let mut arrival = ORIGIN;
            for block in 0..1800 {
                let frames = BLOCK_SIZES[block % BLOCK_SIZES.len()];
                let nominal_end = ORIGIN + sample_duration_ns(counted + frames, rate);
                let jitter_ns = JITTER_MS[block % JITTER_MS.len()] * 1_000_000;
                arrival = arrival.max(nominal_end.saturating_add_signed(jitter_ns));
                let pts = clock.stamp(frames, arrival).unwrap();
                assert!(pts.abs_diff(ORIGIN + sample_duration_ns(counted, rate)) < 8_000_000);
                aligner.push(pts, &samples[..frames as usize * 2]);
                counted += frames;
            }
            assert_eq!(aligner.stats.silence_inserted, 0);
            assert_eq!(aligner.stats.frames_dropped, 0);
            let expected_out = counted * u64::from(OUT_RATE) / u64::from(rate);
            assert!(aligner.frames_emitted().abs_diff(expected_out) < u64::from(OUT_RATE) / 100);
        }
    }

    #[test]
    fn long_sessions_keep_fractional_frames_without_overflow() {
        const RATE: u32 = 44_100;
        const FRAMES_PER_MINUTE: u64 = RATE as u64 * 60;
        // Test a count beyond the range of u64 multiplication by 1e9.
        const MINUTES: u64 = 14_400;
        const MINUTE_NS: u64 = 60_000_000_000;
        let mut clock = SampleClock::new(RATE);
        assert_eq!(clock.stamp(0, 200_000_000), None);
        assert_eq!(clock.stamp(FRAMES_PER_MINUTE, MINUTE_NS), Some(0));
        for minute in 1..MINUTES {
            let arrival = (minute + 1) * MINUTE_NS;
            assert_eq!(clock.stamp(FRAMES_PER_MINUTE, arrival), Some(minute * MINUTE_NS));
        }

        let elapsed = MINUTES * MINUTE_NS;
        let arrival = elapsed;
        for n in 0..500 {
            let end_ns = (n + 1) * 1_000_000_000 / u64::from(RATE);
            let start_ns = n * 1_000_000_000 / u64::from(RATE);
            assert_eq!(clock.stamp(1, arrival + end_ns), Some(elapsed + start_ns));
        }
    }

    #[test]
    fn slow_and_fast_device_clocks_stay_near_the_video_clock() {
        for ppm in [-200i64, 200] {
            let mut clock = SampleClock::new(48_000);
            let mut aligner = StreamAligner::new(0, 48_000, 1);
            let interval_ns = (10_000_000 + 10 * ppm) as u64;
            for i in 0..6_000 {
                let stamp = clock.stamp(480, (i + 1) * interval_ns).unwrap();
                assert!(stamp.abs_diff(i * interval_ns) < 2_000_000);
                aligner.push(stamp, &[0.25; 480]);
            }
            assert_eq!(aligner.stats.frames_dropped, 0);
            assert_eq!(aligner.stats.silence_inserted, 0);
            assert!(aligner.stats.max_drift_ms < 2.);
            assert!(aligner.frames_emitted().abs_diff(6_000 * interval_ns * 48_000 / 1_000_000_000) < 96);
        }
    }

    #[test]
    fn forward_gap_resyncs_once_even_when_callbacks_catch_up() {
        const RATE: u32 = 48_000;
        const FRAMES: u64 = 480;
        const MS: u64 = 1_000_000;
        let mut clock = SampleClock::new(RATE);
        let mut aligner = StreamAligner::new(0, RATE, 1);
        let block = [0.25; FRAMES as usize];
        // After the interruption, callbacks arrive at the same time and then resume cadence.
        for (arrival_ms, expected_ms) in [(10, 0), (20, 10), (130, 120), (130, 130), (130, 140), (150, 150)] {
            let pts = clock.stamp(FRAMES, arrival_ms * MS).unwrap();
            assert!(pts.abs_diff(expected_ms * MS) < 10_000);
            aligner.push(pts, &block);
        }
        assert!((4_800..4_820).contains(&aligner.stats.silence_inserted));
        assert_eq!(aligner.stats.frames_dropped, 0);
    }
}

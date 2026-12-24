use screencraft_audio::capture::SampleClock;
use screencraft_audio::{StreamAligner, OUT_CHANNELS, OUT_RATE};
use serde_json::{json, Value};

const ORIGIN_NS: u64 = 1_000_000_000;
const NS_PER_SECOND: u64 = 1_000_000_000;
const BLOCK_NS: u64 = 10_000_000;
const BLOCKS_PER_SECOND: u32 = (NS_PER_SECOND / BLOCK_NS) as u32;
const JITTER_NS: [i64; 8] = [
    0, 4_000_000, -3_000_000, 2_000_000, -4_000_000, 3_000_000, -2_000_000, 0,
];
const MAX_PTS_ERROR_NS: u64 = 2_000_000;
const MAX_ALIGNER_DRIFT_MS: f64 = 3.0;
const MAX_FRAME_ERROR: u64 = (OUT_RATE / 1000) as u64 * 3;

pub(crate) fn run(
    seconds: u32,
    checkpoint: &mut dyn FnMut(usize) -> Result<(), String>,
) -> Result<Value, String> {
    if !(1..=60).contains(&seconds) {
        return Err("audio probe duration must be between 1 and 60 seconds".into());
    }

    let mut cases = Vec::with_capacity(4);
    for rate in [44_100, 48_000] {
        for rate_offset_ppm in [-200, 200] {
            let completed = cases.len();
            cases.push(run_case(seconds, rate, rate_offset_ppm, &mut || {
                checkpoint(completed)
            })?);
        }
    }
    checkpoint(cases.len())?;
    Ok(json!({
        "passed": cases.iter().all(|case| case["passed"] == true),
        "simulated_seconds_per_case": seconds,
        "limits": {
            "max_pts_error_ns": MAX_PTS_ERROR_NS,
            "max_aligner_drift_ms": MAX_ALIGNER_DRIFT_MS,
            "max_output_frame_error": MAX_FRAME_ERROR,
            "max_silence_inserted_frames": 0,
            "max_dropped_frames": 0
        },
        "cases": cases
    }))
}

fn run_case(
    seconds: u32,
    rate: u32,
    rate_offset_ppm: i32,
    checkpoint: &mut dyn FnMut() -> Result<(), String>,
) -> Result<Value, String> {
    let mut clock = SampleClock::new(rate);
    let mut aligner = StreamAligner::new(ORIGIN_NS, rate, 1);
    let frames_per_block = u64::from(rate / BLOCKS_PER_SECOND);
    let marker = vec![0.25; frames_per_block as usize];
    let block_count = seconds * BLOCKS_PER_SECOND;
    // Positive ppm means a faster device and a shorter elapsed time for the same frame count.
    let elapsed_ns =
        |block: u32| u64::from(block) * BLOCK_NS * 1_000_000 / (1_000_000 + rate_offset_ppm) as u64;
    let mut max_pts_error_ns = 0;
    let mut returned_frames = 0;
    let mut previous_pts = None;
    let mut nonincreasing_pts = 0;
    for block in 0..block_count {
        if block % 5 == 0 {
            checkpoint()?;
        }
        let jitter_ns = JITTER_NS[block as usize % JITTER_NS.len()];
        let arrival_ns = (ORIGIN_NS + elapsed_ns(block + 1)).saturating_add_signed(jitter_ns);
        let ideal_pts_ns = ORIGIN_NS + elapsed_ns(block);
        let pts_ns = clock
            .stamp(frames_per_block, arrival_ns)
            .ok_or_else(|| "sample clock did not stamp a nonempty block".to_string())?;
        max_pts_error_ns = max_pts_error_ns.max(pts_ns.abs_diff(ideal_pts_ns));
        if previous_pts.is_some_and(|previous| pts_ns <= previous) {
            nonincreasing_pts += 1;
        }
        previous_pts = Some(pts_ns);

        let output = aligner.push(pts_ns, &marker);
        returned_frames += (output.len() / OUT_CHANNELS) as u64;
    }

    // Measure the raw aligned length before any padding can conceal a timing error.
    let expected_output_frames = elapsed_ns(block_count) * u64::from(OUT_RATE) / NS_PER_SECOND;
    let output_frame_error = returned_frames.abs_diff(expected_output_frames);
    let stats = aligner.stats;
    let passed = max_pts_error_ns <= MAX_PTS_ERROR_NS
        && nonincreasing_pts == 0
        && stats.max_drift_ms <= MAX_ALIGNER_DRIFT_MS
        && output_frame_error <= MAX_FRAME_ERROR
        && returned_frames == stats.frames_out
        && stats.silence_inserted == 0
        && stats.frames_dropped == 0;

    Ok(json!({
        "passed": passed,
        "sample_rate_hz": rate,
        "sample_rate_offset_ppm": rate_offset_ppm,
        "callback_jitter_peak_ns": 4_000_000,
        "blocks": block_count,
        "max_pts_error_ns": max_pts_error_ns,
        "nonincreasing_pts": nonincreasing_pts,
        "max_aligner_drift_ms": stats.max_drift_ms,
        "expected_output_frames": expected_output_frames,
        "output_frames": returned_frames,
        "reported_output_frames": stats.frames_out,
        "output_frame_error": output_frame_error,
        "silence_inserted_frames": stats.silence_inserted,
        "dropped_frames": stats.frames_dropped
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_rate_and_drift_combinations_pass() {
        let mut progress = Vec::new();
        let report = run(1, &mut |n| {
            progress.push(n);
            Ok(())
        })
        .unwrap();
        progress.dedup();
        assert_eq!(progress, [0, 1, 2, 3, 4]);
        assert_eq!(report["passed"], true, "{report:#}");
        let cases = report["cases"].as_array().unwrap();
        let expected = [(44_100, -200), (44_100, 200), (48_000, -200), (48_000, 200)];
        assert_eq!(cases.len(), expected.len());
        for (case, (rate, ppm)) in cases.iter().zip(expected) {
            assert_eq!(case["sample_rate_hz"], rate);
            assert_eq!(case["sample_rate_offset_ppm"], ppm);
            assert!(case["max_pts_error_ns"].as_u64().unwrap() > 0);
            assert_eq!(case["silence_inserted_frames"], 0);
            assert_eq!(case["dropped_frames"], 0);
        }
    }

    #[test]
    fn cancelled_during_a_case() {
        let mut calls = 0;
        let result = run(1, &mut |_| {
            calls += 1;
            if calls == 2 {
                return Err("stopped".into());
            }
            Ok(())
        });
        assert_eq!(result.unwrap_err(), "stopped");
        assert_eq!(calls, 2);
    }
}

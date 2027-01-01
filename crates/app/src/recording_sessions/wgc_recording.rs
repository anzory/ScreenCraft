//! Opt-in Windows test. Supply the compiled wgc_window integration test as
//! SCREENCRAFT_WGC_FIXTURE and the local screencraft-stream.exe as
//! SCREENCRAFT_WGC_PUBLISHER. Set SCREENCRAFT_WGC_TEST=synthetic-windows.
//! Run only this ignored test with explicit permission and a process-tree timeout.
use super::{capture, wgc_stream_probe, Mode, Phase, Recorder, Sessions};
use screencraft_audio::{AudioBlock, Clock, Source};
use screencraft_capture::{
    create_capturer, monitors, CaptureRequest, Capturer, Event, StartInfo, Target,
};
use screencraft_encode::{mp4read::Mp4File, HwPreference};
use screencraft_engine::{AudioSource, Package, RecordOptions, Recording, VideoSource};
use std::io::{BufRead, BufReader};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::{atomic::Ordering, mpsc, Arc};
use std::thread::{self, sleep};
use std::time::{Duration, Instant};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub(crate) struct Fixture(pub(crate) Child);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Scratch(Package);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0.dir);
    }
}

// Forward real WGC frames. Only synthetic PCM reaches the recorder. Tying
// the PCM sender to the frame receiver preserves the source-close signal.
struct WithTone(Box<dyn Capturer>, u32);
impl Capturer for WithTone {
    fn start(
        &mut self,
        req: &CaptureRequest,
        clock: Clock,
        tx: mpsc::SyncSender<Event>,
    ) -> Result<StartInfo, String> {
        let Target::Window(id) = req.target else {
            panic!("expected test window")
        };
        monitors::validate_window(id, Some(self.1))?;
        let (frames, rx) = mpsc::sync_channel(3);
        let mut info = self.0.start(req, clock.clone(), frames)?;
        info.provides_system_audio = true;
        thread::spawn(move || {
            let mut start = clock.now_ns();
            loop {
                match rx.recv_timeout(Duration::from_millis(10)) {
                    Ok(frame) => {
                        if tx.send(frame).is_err() {
                            break;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    _ => {}
                }
                while start + 20_000_000 <= clock.now_ns() {
                    let data = (0..960)
                        .flat_map(|i| [0.4 * (std::f32::consts::TAU * i as f32 / 48.).sin(); 2])
                        .collect();
                    if tx
                        .send(Event::SystemAudio(AudioBlock {
                            source: Source::System,
                            pts_ns: start,
                            sample_rate: 48000,
                            channels: 2,
                            data,
                        }))
                        .is_err()
                    {
                        return;
                    }
                    start += 20_000_000;
                }
            }
        });
        Ok(info)
    }
    fn stop(&mut self) {
        self.0.stop();
    }
}

pub(crate) fn fixture(audio: bool) -> (Fixture, Vec<u32>, BufReader<std::process::ChildStdout>) {
    use windows_sys::Win32::UI::HiDpi::{
        SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    assert_eq!(
        std::env::var("SCREENCRAFT_WGC_TEST").as_deref(),
        Ok("synthetic-windows")
    );
    // The test executable has no winit event loop to enable physical coordinates.
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let mut child = Fixture(
        Command::new(std::env::var_os("SCREENCRAFT_WGC_FIXTURE").unwrap())
            .args([
                "--ignored",
                "--exact",
                "wgc_fixture",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("SCREENCRAFT_WGC_CHILD", "1")
            .env("SCREENCRAFT_WGC_AV", if audio { "pulse" } else { "" })
            .creation_flags(0x08000000)
            .stdin(if audio { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut output = BufReader::new(child.0.stdout.take().unwrap());
    let line = (&mut output)
        .lines()
        .map(Result::unwrap)
        .find(|s| s.starts_with("TEST_HWND "))
        .unwrap();
    let ids: Vec<u32> = line
        .split_whitespace()
        .skip(1)
        .map(|s| s.parse().unwrap())
        .collect();
    let pid = child.0.id();
    assert_eq!(ids.len(), 2);
    sleep(Duration::from_millis(450));
    for &h in &ids {
        monitors::validate_window(h, Some(pid)).unwrap();
    }
    (child, ids, output)
}

#[test]
#[ignore = "requires approval for two test windows, a quiet tone and a temporary MP4"]
fn application_audio_sync() {
    use std::io::Write;
    assert_eq!(
        std::env::var("SCREENCRAFT_TEST_PROCESS_ISOLATION").as_deref(),
        Ok("1")
    );
    let (mut child, ids, _output) = fixture(true);
    let pid = child.0.id();
    let scratch = Scratch(
        Package::create_in(&std::env::temp_dir(), &uuid::Uuid::new_v4().to_string()).unwrap(),
    );
    let rec = Recording::start_with(
        RecordOptions {
            target: Target::Window(ids[0]),
            fps: 30,
            max_long_side: None,
            device_audio: screencraft_engine::DeviceAudio::Application(pid),
            microphone: false,
            microphone_id: None,
            output: scratch.0.clone(),
            camera: None,
            bitrate_kbps: Some(500),
            hardware: HwPreference::Software,
        },
        create_capturer(),
    )
    .unwrap();
    sleep(Duration::from_millis(650));
    writeln!(child.0.stdin.take().unwrap(), "pulse").unwrap();
    sleep(Duration::from_millis(1900));
    assert!(!ids.contains(&(unsafe { GetForegroundWindow() } as usize as u32)));
    monitors::validate_window(ids[0], Some(pid)).unwrap();
    unsafe {
        assert_ne!(PostMessageW(ids[0] as usize as *mut _, WM_CLOSE, 0, 0), 0);
    }
    assert!(child.0.wait().unwrap().success());
    let until = Instant::now() + Duration::from_secs(3);
    while !rec.stats.source_finished.load(Ordering::Acquire) {
        assert!(
            Instant::now() < until,
            "recording continued after source closed"
        );
        sleep(Duration::from_millis(20));
    }
    let done = rec.stop().unwrap();
    let path = done.package.screen_path(&done.project);
    let mut video = VideoSource::open(&path).unwrap();
    let mut bars = Vec::new();
    for i in 0..video.frame_count {
        let frame = video.frame(i).unwrap();
        assert!(frame.y[54 * 192 + 96] > 130);
        if frame.y[54 * 192 + 12] < 40 {
            bars.push(i as f64 * 1000. / 30.);
        }
    }
    let mut audio = AudioSource::open(Arc::new(Mp4File::open(&path).unwrap()), 0).unwrap();
    let samples = audio.read(0., (done.duration_ms * 48.) as usize).unwrap();
    let tone: Vec<_> = samples
        .chunks_exact(960)
        .enumerate()
        .filter(|(_, s)| s.iter().map(|x| x * x).sum::<f32>() / 960. > 0.000001)
        .map(|(i, _)| i as f64 * 10.)
        .collect();
    println!(
        "video bars {:?}..{:?} ms, audio {:?}..{:?} ms, {} frames",
        bars.first(),
        bars.last(),
        tone.first(),
        tone.last(),
        video.frame_count
    );
    assert!(
        (85..=112).contains(&tone.len()),
        "expected one second of tone"
    );
    assert!((22..=40).contains(&bars.len()), "missing visual pulse");
    // Allow output device latency, 30 fps quantization and WGC resize latency.
    let onset = tone[0] - bars[0];
    let end = tone.last().unwrap() + 10. - (bars.last().unwrap() + 1000. / 30.);
    println!("Audio minus video: onset {onset:.1} ms, end {end:.1} ms");
    assert!(onset.abs() < 150. && end.abs() < 150.);
}

#[test]
#[ignore = "requires approval for two non-activating windows, local MJPEG and temporary MP4"]
fn wgc_package_and_loopback() {
    let (mut child, ids, _output) = fixture(false);
    let pid = child.0.id();
    let id = ids[0];
    let hwnd = id as usize as *mut _;
    let prefs = crate::prefs::Prefs::default();
    let mut panel = Recorder::new(&Default::default(), &prefs);
    panel.mode = Mode::Window;
    panel.window = Some(id);
    panel.window_pid = Some(pid);
    let setup = panel.capture_setup(&prefs);
    assert_eq!(setup.capture_behavior.as_deref(), Some("window"));
    assert_eq!(setup.occlusion_sensitive, Some(false));
    assert!(setup.source_error.is_none(), "{:?}", setup.source_error);
    // Validate the actual HWND/PID binding without opening a device. The
    // recording below still uses only the synthetic tone.
    if screencraft_audio::process::check_support().is_ok() {
        let isolated = crate::prefs::Prefs {
            application_audio: true,
            system_audio: false,
            microphone: false,
            camera: false,
            ..prefs.clone()
        };
        let selected = panel.capture_setup(&isolated);
        assert_eq!(selected.audio_scope.as_deref(), Some("application"));
        assert_eq!(selected.audio_process_id, Some(pid));
        assert!(selected.source_error.is_none());
        assert_eq!(
            panel.build_options(&isolated, true).unwrap().device_audio,
            screencraft_engine::DeviceAudio::Application(pid)
        );
        panel.window_pid = Some(std::process::id());
        assert!(panel.capture_setup(&isolated).source_error.is_some());
        assert!(panel.build_options(&isolated, true).is_err());
        panel.window_pid = Some(pid);
        println!("Application audio follows the fixture PID and rejects a different owner");
    }
    let scratch = Scratch(
        Package::create_in(&std::env::temp_dir(), &uuid::Uuid::new_v4().to_string()).unwrap(),
    );
    let target = Target::Window(id);
    let rec = Recording::start_with(
        RecordOptions {
            target: target.clone(),
            fps: 15,
            max_long_side: None,
            device_audio: screencraft_engine::DeviceAudio::System,
            microphone: false,
            microphone_id: None,
            output: scratch.0.clone(),
            camera: None,
            bitrate_kbps: Some(500),
            hardware: HwPreference::Software,
        },
        Box::new(WithTone(create_capturer(), pid)),
    )
    .unwrap();
    let mut sessions = Sessions::default();
    sessions.started(
        0.,
        capture(
            &target,
            None,
            15,
            rec.info(),
            screencraft_engine::DeviceAudio::System,
        ),
    );
    panel.phase = Phase::Recording;
    let check = |expected: Option<(i32, i32, u32, u32)>| {
        let status = sessions.control_status(&panel);
        let c = status.capture.unwrap();
        assert_eq!(
            c.window_state.as_deref(),
            Some(if expected.is_some() {
                "available"
            } else {
                "minimized"
            })
        );
        let b = c
            .current_window_bounds
            .map(|b| (b.x, b.y, b.width, b.height));
        println!("status {:?} {:?}", c.window_state, b);
        assert_eq!(b, expected);
        assert_eq!(c.bounds.unwrap().x, 32);
        assert_eq!((c.output.width, c.output.height), (192, 108));
        assert!(!ids.contains(&(unsafe { GetForegroundWindow() } as usize as u32)));
    };
    let place = |w, h| unsafe {
        monitors::validate_window(id, Some(pid)).unwrap();
        assert_ne!(
            SetWindowPos(hwnd, HWND_BOTTOM, 290, 130, w, h, SWP_NOACTIVATE),
            0
        );
        sleep(Duration::from_millis(380));
        check(Some((290, 130, w as u32, h as u32)));
        assert_eq!(GetWindow(hwnd, GW_HWNDPREV) as usize as u32, ids[1]);
    };
    check(Some((32, 132, 192, 108)));
    place(192, 108);
    wgc_stream_probe::probe(rec.subscribe_live()).unwrap();
    println!("MJPEG received while recording");
    place(152, 190);
    unsafe {
        ShowWindow(hwnd, SW_SHOWMINNOACTIVE);
    }
    sleep(Duration::from_millis(340));
    check(None);
    unsafe {
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    place(192, 108);
    unsafe {
        assert_ne!(PostMessageW(hwnd, WM_CLOSE, 0, 0), 0);
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while !rec.stats.source_finished.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline, "no source close");
        sleep(Duration::from_millis(30));
    }
    assert!(child.0.wait().unwrap().success());
    let done = rec.stop().unwrap();
    let path = done.package.screen_path(&done.project);
    let mut video = VideoSource::open(&path).unwrap();
    assert_eq!(video.frame_count as u64, done.frames);
    assert!(done.frames > 12);
    let mut bars = 0;
    for i in 0..video.frame_count {
        let frame = video.frame(i).unwrap();
        assert_eq!((frame.width, frame.height), (192, 108));
        assert!(
            frame.y[54 * 192 + 96] > 130 && frame.v[27 * 96 + 48] < 90,
            "non-green center at {i}"
        );
        if frame.y[54 * 192 + 12] < 40 {
            bars += 1;
        }
    }
    assert!(bars > 0 && bars < done.frames);
    let mut audio = AudioSource::open(Arc::new(Mp4File::open(&path).unwrap()), 0).unwrap();
    for at in [250., done.duration_ms - 250.] {
        let peak = audio
            .read(at, 2400)
            .unwrap()
            .iter()
            .fold(0f32, |p, s| p.max(s.abs()));
        assert!((0.2..0.65).contains(&peak), "tone at {at}: {peak}");
    }
    println!(
        "MP4 decoded {} frames, {bars} fitted, {} ms with synthetic audio",
        done.frames, done.duration_ms
    );
}

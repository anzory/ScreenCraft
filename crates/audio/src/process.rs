//! WASAPI loopback restricted to one process tree.

use crate::{AudioBlock, Clock, Source, OUT_RATE};
use std::mem::{size_of, ManuallyDrop};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;
use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, BLOB, COINIT_MULTITHREADED};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows::Win32::System::Threading::{
    CreateEventW, OpenProcess, WaitForMultipleObjects, WaitForSingleObject, PROCESS_SYNCHRONIZE,
};
use windows::Win32::System::Variant::VT_BLOB;
use windows_core::{implement, Interface, Ref, HRESULT, PCWSTR};

const MIN_BUILD: u32 = 20348;
const CHANNELS: u16 = crate::OUT_CHANNELS as u16;
const BLOCK_BYTES: u16 = CHANNELS * size_of::<f32>() as u16;
const ACTIVATE_TIMEOUT: Duration = Duration::from_millis(1500);
const START_TIMEOUT: Duration = Duration::from_secs(2);
const WAIT_MS: u32 = 25;

/// Check the Windows version without opening any capture devices.
pub fn check_support() -> Result<(), String> {
    let mut version = OSVERSIONINFOW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    // RtlGetVersion reports the real build without depending on the app manifest.
    let status = unsafe { RtlGetVersion(&mut version) };
    if status.0 < 0 {
        return Err(format!(
            "Could not check Windows version (0x{:08X})",
            status.0
        ));
    }
    if version.dwMajorVersion >= 10 && version.dwBuildNumber >= MIN_BUILD {
        Ok(())
    } else {
        Err(format!(
            "Application audio requires Windows build {MIN_BUILD} or later"
        ))
    }
}

pub struct ProcessAudio {
    stop: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl ProcessAudio {
    pub fn start(pid: u32, clock: Clock, tx: Sender<AudioBlock>) -> Result<Self, String> {
        if pid == 0 {
            return Err("Application audio requires a nonzero process ID".into());
        }
        check_support()?;
        let stop = Arc::new(AtomicBool::new(false));
        let failed = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::channel();
        let worker_stop = Arc::clone(&stop);
        let worker_failed = Arc::clone(&failed);
        let thread = thread::Builder::new()
            .name("process-audio".into())
            .spawn(move || {
                let mut ready = Some(ready_tx);
                if let Err(error) = run(pid, clock, tx, &worker_stop, &mut ready) {
                    if let Some(ready) = ready {
                        let _ = ready.send(Err(error));
                    } else if !worker_stop.load(Ordering::Acquire) {
                        worker_failed.store(true, Ordering::Release);
                        log::warn!(target: "screencraft", "Application audio capture stopped");
                    }
                }
            })
            .map_err(|error| format!("Could not start application audio worker: {error}"))?;

        match ready_rx.recv_timeout(START_TIMEOUT) {
            Ok(Ok(())) => Ok(Self {
                stop,
                failed,
                thread: Some(thread),
            }),
            Ok(Err(error)) => {
                let _ = thread.join();
                Err(error)
            }
            Err(error) => {
                // Native COM calls cannot be interrupted. A late worker observes stop before
                // capture or stops as soon as its current call returns.
                stop.store(true, Ordering::Release);
                Err(format!("Application audio worker did not start: {error}"))
            }
        }
    }

    pub fn failure_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.failed)
    }
}

impl Drop for ProcessAudio {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct SharedHandle(HANDLE);

impl Drop for SharedHandle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

struct ComApartment;

impl ComApartment {
    fn enter() -> windows_core::Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok()?;
        Ok(Self)
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

// The callback can run on any COM thread. Its only state is a thread-safe sender.
#[implement(IActivateAudioInterfaceCompletionHandler)]
struct ActivationCompleted(Sender<()>);

impl IActivateAudioInterfaceCompletionHandler_Impl for ActivationCompleted_Impl {
    fn ActivateCompleted(
        &self,
        _operation: Ref<'_, IActivateAudioInterfaceAsyncOperation>,
    ) -> windows_core::Result<()> {
        let _ = self.0.send(());
        Ok(())
    }
}

fn loopback_params(pid: u32) -> AUDIOCLIENT_ACTIVATION_PARAMS {
    AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            },
        },
    }
}

fn activate(pid: u32) -> Result<IAudioClient, String> {
    let mut params = loopback_params(pid);
    // The blob borrows stack data. windows-rs normally calls PropVariantClear
    // on drop, which would try to release that pointer with CoTaskMemFree.
    // Only the activation API may copy these bytes, never transfer ownership.
    let prop = ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                        pBlobData: ptr::from_mut(&mut params).cast(),
                    },
                },
                ..Default::default()
            }),
        },
    });
    let (complete_tx, complete_rx) = mpsc::channel();
    let callback: IActivateAudioInterfaceCompletionHandler =
        ActivationCompleted(complete_tx).into();
    let operation = unsafe {
        ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*prop),
            &callback,
        )
    }
    .map_err(|error| format!("Could not activate process loopback: {error}"))?;
    complete_rx
        .recv_timeout(ACTIVATE_TIMEOUT)
        .map_err(|error| format!("Process loopback activation did not complete: {error}"))?;
    let mut result = HRESULT(0);
    let mut interface = None;
    unsafe { operation.GetActivateResult(&mut result, &mut interface) }
        .and_then(|()| result.ok())
        .map_err(|error| format!("Process loopback activation failed: {error}"))?;
    interface
        .ok_or_else(|| "Process loopback returned no audio interface".to_string())?
        .cast()
        .map_err(|error| format!("Process loopback returned an invalid interface: {error}"))
}

struct StartedClient<'a>(&'a IAudioClient);

impl Drop for StartedClient<'_> {
    fn drop(&mut self) {
        let _ = unsafe { self.0.Stop() };
    }
}

fn target_alive(target: HANDLE) -> Result<(), String> {
    match unsafe { WaitForSingleObject(target, 0) } {
        WAIT_TIMEOUT => Ok(()),
        WAIT_OBJECT_0 => Err("The application selected for audio capture has exited".into()),
        _ => Err("Could not check the application selected for audio capture".into()),
    }
}

fn run(
    pid: u32,
    clock: Clock,
    tx: Sender<AudioBlock>,
    stop: &AtomicBool,
    ready: &mut Option<Sender<Result<(), String>>>,
) -> Result<(), String> {
    let _apartment =
        ComApartment::enter().map_err(|error| format!("Application audio COM: {error}"))?;
    // Retaining the process object keeps its PID from being reused during activation or capture.
    let target = SharedHandle(
        unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }.map_err(|error| {
            format!("Could not open the application selected for audio capture: {error}")
        })?,
    );
    target_alive(target.0)?;
    let event = SharedHandle(
        unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
            .map_err(|error| format!("Could not create application audio event: {error}"))?,
    );
    let client = activate(pid)?;
    // Keep the mixer and the editor on floating-point PCM. A conversion to
    // 16-bit integers can introduce dither even for a silent process.
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
        nChannels: CHANNELS,
        nSamplesPerSec: OUT_RATE,
        wBitsPerSample: 32,
        nBlockAlign: BLOCK_BYTES,
        nAvgBytesPerSec: OUT_RATE * u32::from(BLOCK_BYTES),
        cbSize: 0,
    };
    let flags = AUDCLNT_STREAMFLAGS_LOOPBACK
        | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM;
    let (reader, max_frames) = unsafe {
        client
            .Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 0, 0, &format, None)
            .and_then(|()| client.SetEventHandle(event.0))
            .and_then(|()| {
                Ok((
                    client.GetService::<IAudioCaptureClient>()?,
                    client.GetBufferSize()?,
                ))
            })
    }
    .map_err(|error| format!("Could not configure process loopback: {error}"))?;
    let mut time = PacketClock::new(&clock);
    target_alive(target.0)?;
    if stop.load(Ordering::Acquire) {
        return Ok(());
    }
    unsafe { client.Start() }
        .map_err(|error| format!("Could not start process loopback: {error}"))?;
    let _started = StartedClient(&client);
    if ready
        .take()
        .expect("startup has a ready channel")
        .send(Ok(()))
        .is_err()
    {
        return Ok(());
    }

    let handles = [target.0, event.0];
    while !stop.load(Ordering::Acquire) {
        match unsafe { WaitForMultipleObjects(&handles, false, WAIT_MS) }.0 {
            0 => return Err("The application selected for audio capture has exited".into()),
            1 => {
                while !stop.load(Ordering::Acquire) {
                    target_alive(target.0)?;
                    let Some(block) = read_packet(&reader, max_frames, &mut time, &clock)? else {
                        break;
                    };
                    if tx.send(block).is_err() {
                        return Ok(());
                    }
                }
            }
            n if n == WAIT_TIMEOUT.0 => {}
            _ => return Err("Application audio wait failed".into()),
        }
    }
    Ok(())
}

fn read_packet(
    reader: &IAudioCaptureClient,
    max_frames: u32,
    time: &mut PacketClock,
    clock: &Clock,
) -> Result<Option<AudioBlock>, String> {
    if unsafe { reader.GetNextPacketSize() }.map_err(packet_error)? == 0 {
        return Ok(None);
    }
    let (mut data, mut frames, mut flags, mut qpc) = (ptr::null_mut(), 0, 0, 0);
    unsafe { reader.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc)) }
        .map_err(packet_error)?;
    if frames == 0 {
        return Ok(None);
    }
    let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
    let byte_count = frames
        .checked_mul(u32::from(BLOCK_BYTES))
        .filter(|&bytes| bytes <= isize::MAX as u32 && frames <= max_frames);
    let samples = byte_count.and_then(|bytes| {
        if silent {
            return Some(vec![0.0; bytes as usize / size_of::<f32>()]);
        }
        if data.is_null() {
            return None;
        }
        // The acquired packet holds frames * block alignment bytes until ReleaseBuffer.
        let pcm = unsafe { std::slice::from_raw_parts(data, bytes as usize) };
        Some(decode_pcm(pcm))
    });
    unsafe { reader.ReleaseBuffer(frames) }.map_err(packet_error)?;
    let data =
        samples.ok_or_else(|| "Process loopback returned an invalid audio packet".to_string())?;
    Ok(Some(AudioBlock {
        source: Source::System,
        pts_ns: time.stamp(frames, flags, qpc, clock.now_ns()),
        sample_rate: OUT_RATE,
        channels: CHANNELS,
        data,
    }))
}

fn decode_pcm(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(4)
        .map(|word| {
            let value = f32::from_le_bytes([word[0], word[1], word[2], word[3]]);
            if value.is_finite() {
                value
            } else {
                0.0
            }
        })
        .collect()
}

fn packet_error(error: windows_core::Error) -> String {
    format!("Could not read application audio: {error}")
}

struct PacketClock {
    qpc_origin_ns: Option<i128>,
    previous_end: Option<u64>,
}

impl PacketClock {
    fn new(clock: &Clock) -> Self {
        let (mut frequency, mut ticks) = (0, 0);
        let qpc_origin_ns = (unsafe {
            QueryPerformanceFrequency(&mut frequency)
                .and_then(|()| QueryPerformanceCounter(&mut ticks))
        }
        .is_ok()
            && frequency > 0)
            .then(|| {
                i128::from(ticks) * 1_000_000_000 / i128::from(frequency)
                    - i128::from(clock.now_ns())
            });
        Self {
            qpc_origin_ns,
            previous_end: None,
        }
    }

    fn stamp(&mut self, frames: u32, flags: u32, qpc_100ns: u64, now_ns: u64) -> u64 {
        let duration = u64::from(frames) * 1_000_000_000 / u64::from(OUT_RATE);
        // WASAPI supplies absolute QPC time in 100 ns units. Map it to the shared epoch.
        // If a discontinuity also invalidates the timestamp, resume from observed arrival.
        let observed_start = now_ns.saturating_sub(duration);
        let timestamp_ok =
            qpc_100ns != 0 && flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 == 0;
        let predicted = if flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0 {
            observed_start
        } else {
            self.previous_end.unwrap_or(observed_start)
        };
        let start = self
            .qpc_origin_ns
            .filter(|_| timestamp_ok)
            .and_then(|origin| u64::try_from((i128::from(qpc_100ns) * 100 - origin).max(0)).ok())
            .filter(|&stamp| stamp <= now_ns)
            .unwrap_or(predicted);
        self.previous_end = Some(start.saturating_add(duration));
        start
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stereo_float_packets_preserve_order_and_silence() {
        let pcm: Vec<_> = [0.0_f32, 0.0, -0.75, 0.125, f32::NAN, 1.0]
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .collect();
        assert_eq!(pcm.len(), 3 * BLOCK_BYTES as usize);
        assert_eq!(decode_pcm(&pcm), [0., 0., -0.75, 0.125, 0., 1.]);
    }

    #[test]
    fn activation_includes_only_target_tree() {
        let params = loopback_params(123);
        assert_eq!(
            params.ActivationType,
            AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK
        );
        let scope = unsafe { params.Anonymous.ProcessLoopbackParams };
        assert_eq!(scope.TargetProcessId, 123);
        assert_eq!(
            scope.ProcessLoopbackMode,
            PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE
        );
    }

    #[test]
    fn zero_pid_is_rejected_before_activation() {
        let (tx, _) = mpsc::channel();
        assert!(
            matches!(ProcessAudio::start(0, Clock::start(), tx), Err(error) if error.contains("nonzero"))
        );
    }

    #[test]
    fn timestamp_error_uses_frame_count_and_discontinuity_resets_from_arrival() {
        let mut clock = PacketClock {
            qpc_origin_ns: Some(1_000_000_000),
            previous_end: None,
        };
        let timestamp_error = AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32;
        let discontinuity = AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32;
        assert_eq!(clock.stamp(480, 0, 11_000_000, 112_000_000), 100_000_000);
        assert_eq!(
            clock.stamp(480, timestamp_error, 1, 142_000_000),
            110_000_000
        );
        assert_eq!(
            clock.stamp(480, timestamp_error | discontinuity, 1, 190_000_000),
            180_000_000
        );
    }

    #[test]
    #[ignore = "opens a real process-loopback stream restricted to this silent test process"]
    fn silent_self_loopback() {
        assert_eq!(
            std::env::var("SCREENCRAFT_PROCESS_AUDIO_TEST").as_deref(),
            Ok("self-silent")
        );
        let (tx, rx) = mpsc::channel();
        let stream = ProcessAudio::start(std::process::id(), Clock::start(), tx).unwrap();
        thread::sleep(Duration::from_millis(150));
        assert!(!stream.failure_flag().load(Ordering::Acquire));
        drop(stream);
        let mut frames = 0;
        let mut peak = 0.0_f32;
        for packet in rx.try_iter() {
            assert_eq!(packet.sample_rate, OUT_RATE);
            assert_eq!(packet.channels, CHANNELS);
            peak = packet.data.iter().fold(peak, |v, s| v.max(s.abs()));
            frames += packet.data.len() / CHANNELS as usize;
        }
        println!("Self-only process stream started and stopped, {frames} frames, peak {peak}");
        assert_eq!(peak, 0.0);
    }
}

//! Camera capture through the operating system's camera API (AVFoundation, Media Foundation or
//! Video4Linux), used for the live preview in the recorder and for recording the camera bubble.

use nokhwa::pixel_format::RgbFormat;
use nokhwa::utils::{ApiBackend, CameraIndex, RequestedFormat, RequestedFormatType, Resolution};
use nokhwa::Camera;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, Weak};
use std::time::Instant;

/// Fans one camera stream out to the live preview and (while recording) the recorder.
#[derive(Default)]
pub struct CameraHub {
    subs: Mutex<Vec<CameraSubscriber>>,
    latest: Mutex<Option<Arc<CamFrame>>>,
}

struct CameraSubscriber {
    token: Option<Arc<()>>,
    sender: SyncSender<Arc<CamFrame>>,
}

/// Detaches one receiver from the camera hub when dropped.
pub struct CameraSubscription {
    hub: Weak<CameraHub>,
    token: Arc<()>,
}

impl Drop for CameraSubscription {
    fn drop(&mut self) {
        if let Some(hub) = self.hub.upgrade() {
            // Publishing uses the same lock, so the receiver can drain a finite queue
            // once its sole sender has been removed.
            hub.subs.lock().unwrap().retain(|sub| {
                !sub.token.as_ref().is_some_and(|token| Arc::ptr_eq(token, &self.token))
            });
        }
    }
}

impl CameraHub {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn publish(&self, f: CamFrame) {
        let f = Arc::new(f);
        *self.latest.lock().unwrap() = Some(f.clone());
        // a slow subscriber drops frames rather than stalling the camera
        self.subs.lock().unwrap().retain(|sub| {
            !matches!(sub.sender.try_send(f.clone()), Err(TrySendError::Disconnected(_)))
        });
    }

    pub fn latest(&self) -> Option<Arc<CamFrame>> {
        self.latest.lock().unwrap().clone()
    }

    pub fn clear(&self) {
        *self.latest.lock().unwrap() = None;
    }

    pub fn subscribe(&self, capacity: usize) -> Receiver<Arc<CamFrame>> {
        let (sender, rx) = mpsc::sync_channel(capacity);
        self.subs.lock().unwrap().push(CameraSubscriber { token: None, sender });
        rx
    }

    /// Dropping the subscription closes the channel and leaves queued frames ready to receive.
    pub fn subscribe_scoped(self: &Arc<Self>, capacity: usize) -> (CameraSubscription, Receiver<Arc<CamFrame>>) {
        let (sender, rx) = mpsc::sync_channel(capacity);
        let token = Arc::new(());
        self.subs.lock().unwrap().push(CameraSubscriber { token: Some(token.clone()), sender });
        (CameraSubscription { hub: Arc::downgrade(self), token }, rx)
    }
}

pub struct CamFrame {
    pub width: u32,
    pub height: u32,
    /// Packed RGB8.
    pub rgb: Vec<u8>,
    pub at: Instant,
}

/// What the camera is for, which decides how sharp a picture to ask it for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CamPreset {
    /// The small bubble over a screen recording: 720p is plenty.
    #[default]
    Bubble,
    /// A talking-head video in landscape: as sharp as 1080p.
    TalkingHead,
    /// A vertical (9:16) talking-head video cut from the picture: as sharp as the camera allows
    /// (up to 4K), because a 9:16 column of a 1080p picture is only 608 px wide.
    TalkingHeadVertical,
}

/// Cameras as (id, name). On macOS the id is the device's unique id, so a phone used as a camera
/// (iPhone through Continuity Camera over USB or Wi-Fi, an Android phone in USB webcam mode, or a
/// virtual camera app such as Camo or DroidCam) is listed and opens like any other camera. Elsewhere
/// it is the device index as a string.
pub fn list() -> Vec<(String, String)> {
    #[cfg(target_os = "macos")]
    {
        request_access_blocking();
        let found = mac_devices();
        if !found.is_empty() {
            return found;
        }
    }
    nokhwa::query(ApiBackend::Auto)
        .map(|v| v.into_iter().map(|i| (i.index().as_index().map(|n| n.to_string()).unwrap_or_default(), i.human_name())).collect())
        .unwrap_or_default()
}

/// Every video device AVFoundation knows, including Continuity Camera phones and external (UVC)
/// cameras, which nokhwa's own list leaves out.
#[cfg(target_os = "macos")]
fn mac_devices() -> Vec<(String, String)> {
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::{NSArray, NSString};
    let Some(cls) = AnyClass::get(c"AVCaptureDeviceDiscoverySession") else { return Vec::new() };
    let types: Vec<Retained<NSString>> = [
        "AVCaptureDeviceTypeBuiltInWideAngleCamera",
        "AVCaptureDeviceTypeContinuityCamera",
        "AVCaptureDeviceTypeExternal",
        "AVCaptureDeviceTypeExternalUnknown",
    ]
    .iter()
    .map(|t| NSString::from_str(t))
    .collect();
    let types = NSArray::from_retained_slice(&types);
    let media = NSString::from_str("vide");
    unsafe {
        let session: Option<Retained<AnyObject>> = msg_send![cls, discoverySessionWithDeviceTypes: &*types, mediaType: &*media, position: 0isize];
        let Some(session) = session else { return Vec::new() };
        let devices: Retained<NSArray<AnyObject>> = msg_send![&*session, devices];
        let mut out: Vec<(String, String)> = Vec::new();
        for d in devices.iter() {
            let uid: Retained<NSString> = msg_send![&*d, uniqueID];
            let name: Retained<NSString> = msg_send![&*d, localizedName];
            let (uid, name) = (uid.to_string(), name.to_string());
            if !out.iter().any(|(i, _)| *i == uid) {
                out.push((uid, name));
            }
        }
        out
    }
}

#[cfg(target_os = "macos")]
fn request_access_blocking() {
    let (tx, rx) = std::sync::mpsc::channel();
    nokhwa::nokhwa_initialize(move |ok| {
        let _ = tx.send(ok);
    });
    let _ = rx.recv_timeout(std::time::Duration::from_secs(30));
}

pub struct CameraStream {
    stop: Arc<AtomicBool>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl CameraStream {
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for CameraStream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

/// Open camera `id` (None = the first one) and call `on_frame` for every frame on a worker thread.
/// Returns once the stream is running or the reason it could not.
pub fn start(id: Option<&str>, preset: CamPreset, mut on_frame: impl FnMut(CamFrame) + Send + 'static) -> Result<CameraStream, String> {
    // a number is a device index; anything else is a device's unique id (macOS)
    let index = match id {
        Some(s) => s.parse::<u32>().map(CameraIndex::Index).unwrap_or_else(|_| CameraIndex::String(s.to_string())),
        None => CameraIndex::Index(0),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
    let stop2 = stop.clone();
    let join = std::thread::Builder::new()
        .name("screencraft-camera".into())
        .spawn(move || {
            // Not every camera offers the exact format, so try a few ways of asking.
            let sizes: &[(u32, u32)] = match preset {
                CamPreset::Bubble => &[(1280, 720)],
                CamPreset::TalkingHead => &[(1920, 1080), (1280, 720)],
                CamPreset::TalkingHeadVertical => &[(3840, 2160), (2560, 1440), (1920, 1080), (1280, 720)],
            };
            let mut tries: Vec<RequestedFormatType> = sizes.iter().map(|&(w, h)| RequestedFormatType::HighestResolution(Resolution::new(w, h))).collect();
            tries.push(RequestedFormatType::AbsoluteHighestFrameRate);
            tries.push(RequestedFormatType::None);
            let mut opened = None;
            let mut last = String::new();
            // another app (or an earlier session of this one) may still be letting go of the camera:
            // "Lock Rejected" usually clears within a second, so try a few times before giving up
            'attempts: for attempt in 0..4 {
                if attempt > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(600));
                }
                for t in tries.iter().cloned() {
                    match Camera::new(index.clone(), RequestedFormat::new::<RgbFormat>(t)) {
                        Ok(c) => {
                            opened = Some(c);
                            break 'attempts;
                        }
                        Err(e) => last = e.to_string(),
                    }
                }
            }
            let mut cam = match opened {
                Some(c) => c,
                None => {
                    let msg = if last.contains("Lock Rejected") { "the camera is in use by another app. Close it there and try again".to_string() } else { format!("could not open the camera: {last}") };
                    let _ = ready_tx.send(Err(msg));
                    return;
                }
            };
            if let Err(e) = cam.open_stream() {
                let _ = ready_tx.send(Err(format!("could not start the camera: {e}")));
                return;
            }
            let _ = ready_tx.send(Ok(()));
            while !stop2.load(Ordering::SeqCst) {
                match cam.frame() {
                    Ok(buf) => {
                        let at = Instant::now();
                        if let Ok(img) = buf.decode_image::<RgbFormat>() {
                            on_frame(CamFrame { width: img.width(), height: img.height(), rgb: img.into_raw(), at });
                        }
                    }
                    Err(_) => std::thread::sleep(std::time::Duration::from_millis(5)),
                }
            }
            let _ = cam.stop_stream();
        })
        .map_err(|e| e.to_string())?;
    match ready_rx.recv_timeout(std::time::Duration::from_secs(20)) {
        Ok(Ok(())) => Ok(CameraStream { stop, join: Some(join) }),
        Ok(Err(e)) => Err(e),
        Err(_) => Err("the camera did not start in time".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn frame(value: u8) -> CamFrame {
        CamFrame { width: 1, height: 1, rgb: vec![value; 3], at: Instant::now() }
    }

    #[test]
    fn scoped_subscription_drains_while_camera_keeps_publishing() {
        let hub = CameraHub::new();
        let (recording, recorded) = hub.subscribe_scoped(8);
        for value in 0..8 {
            hub.publish(frame(value));
        }
        let preview = hub.subscribe(1);
        let (_other, other) = hub.subscribe_scoped(1);
        let (stop, running) = mpsc::channel::<()>();
        let publisher_hub = hub.clone();
        let publisher = std::thread::spawn(move || {
            while running.try_recv() == Err(mpsc::TryRecvError::Empty) {
                publisher_hub.publish(frame(8));
                std::thread::yield_now();
            }
        });
        let timeout = Duration::from_secs(5);
        assert_eq!(preview.recv_timeout(timeout).unwrap().rgb[0], 8);

        drop(recording);
        for value in 0..8 {
            assert_eq!(recorded.recv_timeout(timeout).unwrap().rgb[0], value);
        }
        assert!(matches!(recorded.recv_timeout(timeout), Err(mpsc::RecvTimeoutError::Disconnected)));
        assert_eq!(other.recv_timeout(timeout).unwrap().rgb[0], 8);
        assert_eq!(preview.recv_timeout(timeout).unwrap().rgb[0], 8);
        assert_eq!(hub.latest().unwrap().rgb[0], 8);
        drop(stop);
        publisher.join().unwrap();
    }
}

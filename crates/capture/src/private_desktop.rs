//! Opt-in, local, read-only frame source. No access to screen DCs or desktop handles.
//! See private_desktop/README.md for the producer and layout.
use crate::{even, pixels::crop_scale, Event, Frame, ScreenGeometry, StartInfo};
use screencraft_audio::Clock;
use screencraft_core::project::Rect;
use std::{
    fmt,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{SyncSender, TrySendError},
        Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::{
    core::HSTRING,
    Win32::{
        Foundation::{CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0},
        System::{
            Memory::{
                MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_READ,
                MEMORY_MAPPED_VIEW_ADDRESS,
            },
            SystemInformation::GetTickCount64,
            Threading::{
                OpenMutexW, ReleaseMutex, WaitForSingleObject, MUTEX_MODIFY_STATE,
                SYNCHRONIZATION_SYNCHRONIZE,
            },
        },
    },
};

const HEADER: usize = 64;
const STALE_MS: u64 = 2000;
const LOST: &str = "Private desktop is offline. Start its publisher and reconnect in Window.";
const BAD: &str = "Invalid private desktop frame header";

#[derive(Clone, Copy, PartialEq, Debug)]
struct Identity {
    width: u32,
    height: u32,
    pid: u32,
}

impl Identity {
    fn bytes(self) -> usize {
        self.width as usize * self.height as usize * 4
    }
}

fn parse(h: &[u8; HEADER], now: u64) -> Result<(Identity, u64), String> {
    let u32_at = |n: usize| u32::from_le_bytes(h[n..n + 4].try_into().unwrap());
    let u64_at = |n: usize| u64::from_le_bytes(h[n..n + 8].try_into().unwrap());
    let (width, height, stride, pid) = (u32_at(8), u32_at(12), u32_at(16), u32_at(20));
    if &h[..8] != b"SCPRIV01"
        || ![width, height]
            .iter()
            .all(|n| (64..=4096).contains(n) && n % 2 == 0)
        || width * height > 8_847_360
        || stride != width * 4
        || pid == 0
    {
        return Err(BAD.into());
    }
    let seq = u64_at(24);
    if seq == 0 || u32_at(40) != 1 || now.checked_sub(u64_at(32)).is_none_or(|age| age > STALE_MS) {
        return Err(LOST.into());
    }
    Ok((Identity { width, height, pid }, seq))
}

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
struct Lock<'a>(&'a Handle);
impl Drop for Lock<'_> {
    fn drop(&mut self) {
        unsafe {
            let _ = ReleaseMutex(self.0 .0);
        }
    }
}
impl Handle {
    fn lock(&self) -> Result<Lock<'_>, String> {
        match unsafe { WaitForSingleObject(self.0, 100) } {
            WAIT_OBJECT_0 => Ok(Lock(self)),
            WAIT_ABANDONED => {
                drop(Lock(self));
                Err(LOST.into())
            }
            _ => Err("Private desktop publisher is not responding".into()),
        }
    }
}

struct View(MEMORY_MAPPED_VIEW_ADDRESS);
impl Drop for View {
    fn drop(&mut self) {
        unsafe {
            let _ = UnmapViewOfFile(self.0);
        }
    }
}
impl View {
    fn map(file: &Handle, len: usize) -> Result<Self, String> {
        let v = unsafe { MapViewOfFile(file.0, FILE_MAP_READ, 0, 0, len) };
        if v.Value.is_null() {
            return Err(BAD.into());
        }
        Ok(Self(v))
    }
    fn header(&self, _lock: &Lock<'_>) -> Result<(Identity, u64), String> {
        let mut h = [0; HEADER];
        // All views have at least HEADER bytes. Parse a private snapshot, never
        // trust a shared length for indexing the view.
        unsafe {
            std::ptr::copy_nonoverlapping(self.0.Value.cast::<u8>(), h.as_mut_ptr(), HEADER);
            parse(&h, GetTickCount64())
        }
    }
}

/// A session code is never logged, serialized, persisted, or exposed to MCP.
#[derive(Clone)]
pub struct Source {
    code: String,
    id: Identity,
}
impl fmt::Debug for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("PrivateDesktop").field(&self.id).finish()
    }
}

struct Reader {
    gate: Handle,
    view: View,
    id: Identity,
    last: u64,
}
impl Reader {
    fn open(code: &str, expected: Option<Identity>) -> Result<Self, String> {
        if code.len() != 32 || !code.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err(
                "Paste the 32 hexadecimal characters from the private desktop publisher".into(),
            );
        }
        let name = format!(r"Local\ScreenCraft.Desktop.{code}");
        let gate = Handle(
            unsafe {
                OpenMutexW(
                    MUTEX_MODIFY_STATE | SYNCHRONIZATION_SYNCHRONIZE,
                    false,
                    &HSTRING::from(format!("{name}.Mutex")),
                )
            }
            .map_err(|_| LOST)?,
        );
        let file = Handle(
            unsafe { OpenFileMappingW(FILE_MAP_READ.0, false, &HSTRING::from(name)) }
                .map_err(|_| LOST)?,
        );
        let lock = gate.lock()?;
        let (id, _) = View::map(&file, HEADER)?.header(&lock)?;
        if expected.is_some_and(|e| e != id) {
            return Err(LOST.into());
        }
        let view = View::map(&file, HEADER + id.bytes())?;
        drop(lock);
        Ok(Self {
            gate,
            view,
            id,
            last: 0,
        })
    }

    fn read(&mut self, size: (u32, u32)) -> Result<Frame, String> {
        let mut pixels = vec![0u8; self.id.bytes()];
        {
            let lock = self.gate.lock()?;
            let (id, seq) = self.view.header(&lock)?;
            if id != self.id || seq < self.last {
                return Err(LOST.into());
            }
            self.last = seq;
            // The mapping has the original verified byte count even if the
            // producer later modifies the header or stops while we are reading.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    self.view.0.Value.cast::<u8>().add(HEADER),
                    pixels.as_mut_ptr(),
                    pixels.len(),
                );
            }
        }
        let (w, h) = (self.id.width, self.id.height);
        let bgra = if size == (w, h) {
            pixels
        } else {
            crop_scale(&pixels, w as usize * 4, (0, 0, w, h), size)
        };
        Ok(Frame {
            width: size.0,
            height: size.1,
            bgra,
            pts_ns: 0,
        })
    }
}

impl Source {
    pub fn connect(code: &str) -> Result<Self, String> {
        let code = code.trim().to_ascii_lowercase();
        let id = Reader::open(&code, None)?.id;
        Ok(Self { code, id })
    }
    pub fn size(&self) -> (u32, u32) {
        (self.id.width, self.id.height)
    }
    pub fn pid(&self) -> u32 {
        self.id.pid
    }
    fn output(&self, cap: Option<u32>) -> (u32, u32) {
        let (w, h) = self.size();
        let ratio = cap
            .filter(|v| *v > 0)
            .map(|v| (v as f64 / w.max(h) as f64).min(1.0))
            .unwrap_or(1.0);
        (even(w as f64 * ratio), even(h as f64 * ratio))
    }
    pub fn still(&self, cap: Option<u32>) -> Result<Frame, String> {
        Reader::open(&self.code, Some(self.id))?.read(self.output(cap))
    }
    pub(crate) fn geometry(&self, cap: Option<u32>) -> Result<ScreenGeometry, String> {
        Reader::open(&self.code, Some(self.id))?;
        let (w, h) = self.size();
        Ok(ScreenGeometry {
            bounds: Rect {
                x: 0.,
                y: 0.,
                width: w as f64,
                height: h as f64,
            },
            display_id: None,
            scale: 1.,
            output: self.output(cap),
            physical_area: None,
        })
    }

    pub(crate) fn spawn(
        &self,
        cap: Option<u32>,
        fps: u32,
        clock: Clock,
        tx: SyncSender<Event>,
        stop: Arc<AtomicBool>,
    ) -> Result<(StartInfo, JoinHandle<()>), String> {
        let geo = self.geometry(cap)?;
        let size = geo.output;
        let info = StartInfo {
            width: size.0,
            height: size.1,
            bounds: geo.bounds,
            display_id: None,
            source_pixels: None,
            provides_system_audio: false,
        };
        let source = self.clone();
        let period = Duration::from_secs_f64(1.0 / fps.clamp(1, 120) as f64);
        let thread = thread::Builder::new()
            .name("screencraft-private-desktop".into())
            .spawn(move || {
                // Keep handles and mapped views exclusively on this thread. Ending
                // the channel finalizes the existing recording on producer loss.
                let Ok(mut reader) = Reader::open(&source.code, Some(source.id)) else {
                    return;
                };
                let mut due = Instant::now();
                while !stop.load(Ordering::Acquire) {
                    let Ok(mut frame) = reader.read(size) else {
                        break;
                    };
                    frame.pts_ns = clock.now_ns();
                    if let Err(TrySendError::Disconnected(_)) = tx.try_send(Event::Frame(frame)) {
                        return;
                    }
                    due += period;
                    let now = Instant::now();
                    if due > now {
                        thread::park_timeout(due - now);
                    } else {
                        due = now;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok((info, thread))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn header() -> [u8; HEADER] {
        let mut h = [0; HEADER];
        h[..8].copy_from_slice(b"SCPRIV01");
        for (off, value) in [
            (8, 800u32),
            (12, 450),
            (16, 3200),
            (20, 123),
            (24, 1),
            (32, 1000),
            (40, 1),
        ] {
            h[off..off + 4].copy_from_slice(&value.to_le_bytes());
        }
        h
    }

    #[test]
    fn checks_shape_before_mapping_pixels() {
        let h = header();
        assert_eq!(parse(&h, 1100).unwrap().0.bytes(), 1_440_000);
        for (off, value) in [
            (8, 0u32),
            (8, u32::MAX),
            (12, 451),
            (12, 4098),
            (16, 3199),
            (20, 0),
            (24, 0),
            (40, 0),
            (40, 2),
        ] {
            let mut bad = h;
            bad[off..off + 4].copy_from_slice(&value.to_le_bytes());
            assert!(parse(&bad, 1100).is_err());
        }
        let mut huge = h;
        for (off, value) in [(8, 4096u32), (12, 4096), (16, 16384)] {
            huge[off..off + 4].copy_from_slice(&value.to_le_bytes());
        }
        assert!(parse(&huge, 1100).is_err());
        assert!(parse(&h, 999).is_err());
        assert!(parse(&h, 3001).is_err());
        assert!(parse(&[0; HEADER], 1100).is_err());
    }

    #[test]
    fn source_is_redacted_and_does_not_accept_names_or_paths() {
        for code in [
            "Default",
            "Winlogon",
            r"Local\Other",
            "../path",
            "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz",
        ] {
            assert!(Source::connect(code).is_err());
        }
        let source = Source {
            code: "0123456789abcdef0123456789abcdef".into(),
            id: parse(&header(), 1250).unwrap().0,
        };
        assert!(!format!("{source:?}").contains(&source.code));
        assert_eq!(source.output(Some(640)), (640, 360));
        assert_eq!(source.output(Some(2560)), (800, 450));
    }
}

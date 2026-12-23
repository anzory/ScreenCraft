//! Windows OBS Virtual Camera producer. Shared layout documented by
//! https://github.com/obsproject/obs-studio/blob/master/plugins/win-dshow/shared-memory-queue.c
//! No driver or service installation. Refuse to replace an active producer.
use crate::{feed::Feed, notify};
use anyhow::{ensure, Result};
use screencraft_encode::I420;
use std::{
    io,
    ptr::null,
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, GetLastError, SetLastError, ERROR_ALREADY_EXISTS, HANDLE, INVALID_HANDLE_VALUE,
    },
    System::{Memory::*, Registry::*},
};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

struct Camera {
    handle: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    offsets: [usize; 3],
    size: usize,
    sequence: u32,
}

impl Camera {
    fn open(name: &str, w: u32, h: u32, fps: u32) -> Result<Self> {
        ensure!(
            (2..=3840).contains(&w)
                && (2..=3840).contains(&h)
                && w % 2 == 0
                && h % 2 == 0
                && fps > 0
        );
        let size = (w * h * 3 / 2) as usize;
        let slot = (size + 32).next_multiple_of(32);
        let len = 96 + 3 * slot;
        let name = wide(name);
        let (handle, view) = unsafe {
            SetLastError(0);
            let handle = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                null(),
                PAGE_READWRITE,
                0,
                len as u32,
                name.as_ptr(),
            );
            let status = GetLastError();
            if handle.is_null() {
                return Err(io::Error::from_raw_os_error(status as i32).into());
            }
            if status == ERROR_ALREADY_EXISTS {
                CloseHandle(handle);
                anyhow::bail!("camera is already in use");
            }
            let view = MapViewOfFile(handle, FILE_MAP_WRITE, 0, 0, len);
            if view.Value.is_null() {
                let e = io::Error::last_os_error();
                CloseHandle(handle);
                return Err(e.into());
            }
            (handle, view)
        };
        let offsets = [96, 96 + slot, 96 + 2 * slot];
        let camera = Self {
            handle,
            view,
            offsets,
            size,
            sequence: 0,
        };
        unsafe {
            // The mapping is initially zero. Fill the immutable queue description
            // before publishing the first frame. Word 6 = video, word 9 = padding.
            let p = view.Value.cast::<u32>();
            for (i, offset) in offsets.iter().enumerate() {
                p.add(i + 3).write(*offset as u32);
            }
            p.add(7).write(w);
            p.add(8).write(h);
            p.add(10).cast::<u64>().write(10_000_000 / fps as u64);
        }
        camera.store(2, 1);
        Ok(camera)
    }

    fn store(&self, index: usize, value: u32) {
        // The indices and queue state are aligned 32-bit words in the fixed header.
        assert!(index < 3);
        unsafe {
            (*self.view.Value.cast::<AtomicU32>().add(index)).store(value, Ordering::Release);
        }
    }

    fn send(&mut self, frame: I420, ns: u64) {
        let n = frame.y.len();
        assert_eq!(n * 3 / 2, self.size);
        assert_eq!((frame.u.len(), frame.v.len()), (n / 4, n / 4));
        self.sequence = self.sequence.wrapping_add(1);
        self.store(0, self.sequence);
        let offset = self.offsets[self.sequence as usize % 3];
        // Use the writer's private offsets and lengths, never values from mapped memory.
        unsafe {
            let slot = self.view.Value.cast::<u8>().add(offset);
            slot.cast::<u64>().write(ns);
            let buf = std::slice::from_raw_parts_mut(slot.add(32), self.size);
            buf[..n].copy_from_slice(&frame.y);
            for (uv, (u, v)) in buf[n..]
                .chunks_exact_mut(2)
                .zip(frame.u.into_iter().zip(frame.v))
            {
                uv.copy_from_slice(&[u, v]);
            }
        }
        self.store(1, self.sequence);
        self.store(2, 2);
    }
}
impl Drop for Camera {
    fn drop(&mut self) {
        self.store(2, 3);
        unsafe {
            UnmapViewOfFile(self.view);
            CloseHandle(self.handle);
        }
    }
}

pub fn publish(feed: &Feed, fps: u32) -> Result<()> {
    let path = wide(r"CLSID\{A3FCE0F5-3493-419F-958A-ABA1250EC20B}\InprocServer32");
    let mut key = std::ptr::null_mut();
    ensure!(unsafe { RegOpenKeyExW(HKEY_CLASSES_ROOT, path.as_ptr(), 0, KEY_READ, &mut key) } == 0);
    unsafe {
        RegCloseKey(key);
    }
    let picture = feed.video();
    let mut camera = Camera::open("OBSVirtualCamVideo", picture.width, picture.height, fps)?;
    let start = Instant::now();
    let period = Duration::from_secs_f64(1. / fps as f64);
    let mut next = start;
    while !feed.stopped() {
        camera.send(feed.video().i420(), start.elapsed().as_nanos() as u64);
        if next == start {
            notify(serde_json::json!({"state":"live"}));
        }
        next = (next + period).max(Instant::now());
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nv12_layout_and_single_writer() {
        let name = format!("ScreenCraftTest-{}", uuid::Uuid::new_v4());
        let mut writer = Camera::open(&name, 4, 4, 25).unwrap();
        assert!(Camera::open(&name, 4, 4, 25).is_err());
        let mut f = I420::new(4, 4);
        f.u.fill(222);
        f.v.fill(33);
        writer.send(f, 789);
        let reader = unsafe { MapViewOfFile(writer.handle, FILE_MAP_READ, 0, 0, 0) };
        assert!(!reader.Value.is_null());
        unsafe {
            let p = reader.Value.cast::<u32>();
            assert_eq!(p.add(2).read(), 2);
            assert_eq!(p.add(1).read(), 1);
            assert_eq!(p.add(10).cast::<u64>().read(), 400_000);
            let slot = reader.Value.cast::<u8>().add(p.add(4).read() as usize);
            assert_eq!(slot.cast::<u64>().read(), 789);
            assert_eq!(
                std::slice::from_raw_parts(slot.add(48), 8),
                [222, 33, 222, 33, 222, 33, 222, 33]
            );
            drop(writer);
            assert_eq!(p.add(2).read(), 3);
            UnmapViewOfFile(reader);
        }
    }
}

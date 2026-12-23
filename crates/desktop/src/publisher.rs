use crate::win::{current_desktop_name, input_desktop_name, thread_desktop_name, wide, Handle};
use crate::{
    blit, desktop_allowed, header, incomplete, invalid, permission, validate_size, PublishError,
    Rect, Result, BACKGROUND, HEADER_SIZE, UNPAINTED,
};
use std::{
    collections::HashSet,
    io,
    ptr::{copy_nonoverlapping, null, null_mut},
};
use uuid::Uuid;
use windows_sys::Win32::{
    Foundation::{
        GetLastError, SetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND, INVALID_HANDLE_VALUE, RECT,
        WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    Graphics::Gdi::*,
    Storage::Xps::PrintWindow,
    System::{
        Memory::{
            CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, FILE_MAP_WRITE,
            MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
        },
        SystemInformation::GetTickCount64,
        Threading::{
            CreateMutexW, GetCurrentProcessId, GetCurrentThreadId, ReleaseMutex,
            WaitForSingleObject,
        },
    },
    UI::WindowsAndMessaging::{GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible},
};

const MUTEX_TIMEOUT_MS: u32 = 500;

fn win_error(operation: &'static str) -> PublishError {
    PublishError::Win32(operation, io::Error::last_os_error())
}
fn wrap(operation: &'static str, error: io::Error) -> PublishError {
    PublishError::Win32(operation, error)
}

struct Locked(HANDLE);
impl Locked {
    fn new(handle: HANDLE) -> Result<Self> {
        match unsafe { WaitForSingleObject(handle, MUTEX_TIMEOUT_MS) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Self(handle)),
            WAIT_TIMEOUT => Err(PublishError::MutexTimeout),
            _ => Err(win_error("WaitForSingleObject")),
        }
    }
}
impl Drop for Locked {
    fn drop(&mut self) {
        unsafe {
            ReleaseMutex(self.0);
        }
    }
}

struct Mapping {
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    _handle: Handle,
}
impl Mapping {
    fn new(name: &str, len: usize) -> Result<Self> {
        unsafe {
            SetLastError(0);
        }
        let raw = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                null(),
                PAGE_READWRITE,
                0,
                len as u32,
                wide(name).as_ptr(),
            )
        };
        let error = unsafe { GetLastError() };
        let handle = Handle::new(raw).map_err(|e| wrap("CreateFileMappingW", e))?;
        if error == ERROR_ALREADY_EXISTS {
            return Err(invalid("Publisher capability mapping already exists"));
        }
        let view = unsafe { MapViewOfFile(handle.0, FILE_MAP_WRITE, 0, 0, len) };
        if view.Value.is_null() {
            return Err(win_error("MapViewOfFile"));
        }
        Ok(Self {
            view,
            _handle: handle,
        })
    }
    fn write(&self, offset: usize, bytes: &[u8]) {
        // All callers hold the named mutex and supply checked, in-bounds slices.
        unsafe {
            copy_nonoverlapping(
                bytes.as_ptr(),
                self.view.Value.cast::<u8>().add(offset),
                bytes.len(),
            );
        }
    }
}
impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe {
            UnmapViewOfFile(self.view);
        }
    }
}

/// One fixed-size publisher, constructed and used only on its dedicated writer thread.
///
/// The UI HWNDs must belong to this process, reside on the same non-input desktop, and
/// be kept stable by the application throughout each publish. PrintWindow is synchronous
/// and cannot be time-bounded by this SDK. A false return or an unpainted region rejects
/// the frame; a successful PrintWindow alone does not establish complete visual content.
pub struct DesktopPublisher {
    width: u32,
    height: u32,
    size: usize,
    code: String,
    pid: u32,
    tid: u32,
    desktop: String,
    sequence: u64,
    mapping: Option<Mapping>,
    mutex: Option<Handle>,
}

impl DesktopPublisher {
    /// Allocates the mapping with sequence zero and inactive state. The first successful
    /// publication advances to sequence one and activates the source.
    pub fn new(width: u32, height: u32) -> Result<Self> {
        let size = validate_size(width, height)?;
        let pid = unsafe { GetCurrentProcessId() };
        let tid = unsafe { GetCurrentThreadId() };
        let desktop = current_desktop_name().map_err(|e| wrap("GetThreadDesktop", e))?;
        let input = input_desktop_name().map_err(|e| wrap("OpenInputDesktop", e))?;
        desktop_allowed(&desktop, &input)?;
        let code = Uuid::new_v4().simple().to_string();
        let name = format!("Local\\ScreenCraft.Desktop.{code}");
        let mutex_name = wide(&format!("{name}.Mutex"));
        unsafe {
            SetLastError(0);
        }
        let raw = unsafe { CreateMutexW(null(), 0, mutex_name.as_ptr()) };
        let error = unsafe { GetLastError() };
        let mutex = Handle::new(raw).map_err(|e| wrap("CreateMutexW", e))?;
        if error == ERROR_ALREADY_EXISTS {
            return Err(invalid("Publisher capability mutex already exists"));
        }
        let mapping = Mapping::new(&name, HEADER_SIZE + size)?;
        let result = Self {
            width,
            height,
            size,
            code,
            pid,
            tid,
            desktop,
            sequence: 0,
            mapping: Some(mapping),
            mutex: Some(mutex),
        };
        {
            let _guard = Locked::new(result.mutex.as_ref().unwrap().0)?;
            result.check_desktop()?;
            let m = result.mapping.as_ref().unwrap();
            m.write(HEADER_SIZE, &BACKGROUND.repeat(size / 4));
            m.write(
                0,
                &header(width, height, pid, 0, unsafe { GetTickCount64() }, false),
            );
        }
        Ok(result)
    }

    /// Share the random code only with the intended local ScreenCraft reader.
    pub fn code(&self) -> &str {
        &self.code
    }
    pub fn width(&self) -> u32 {
        self.width
    }
    pub fn height(&self) -> u32 {
        self.height
    }
    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    fn check_writer(&self) -> Result<()> {
        if self.mapping.is_none() {
            return Err(invalid("DesktopPublisher is closed"));
        }
        if unsafe { GetCurrentThreadId() } != self.tid
            || unsafe { GetCurrentProcessId() } != self.pid
        {
            return Err(invalid(
                "DesktopPublisher must be used by its creating writer thread",
            ));
        }
        Ok(())
    }

    fn check_desktop(&self) -> Result<()> {
        self.check_writer()?;
        let current = current_desktop_name().map_err(|e| wrap("GetThreadDesktop", e))?;
        let input = input_desktop_name().map_err(|e| wrap("OpenInputDesktop", e))?;
        desktop_allowed(&current, &input)?;
        if current.to_lowercase() != self.desktop.to_lowercase() {
            return Err(permission("Publisher thread left its original desktop"));
        }
        Ok(())
    }

    fn window_thread(&self, hwnd: HWND) -> Result<u32> {
        let mut pid = 0;
        let tid = unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if tid == 0 || pid != self.pid {
            return Err(permission(
                "Registered HWND is invalid or does not belong to the publisher",
            ));
        }
        if tid == self.tid {
            return Err(invalid(
                "Registered HWND must be on a different host UI thread",
            ));
        }
        let desktop = thread_desktop_name(tid).map_err(|e| wrap("GetThreadDesktop", e))?;
        if desktop.to_lowercase() != self.desktop.to_lowercase() {
            return Err(permission("Registered HWND is on a different desktop"));
        }
        Ok(tid)
    }

    fn window_rect(hwnd: HWND) -> Result<Rect> {
        let mut r = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut r) } == 0 {
            return Err(win_error("GetWindowRect"));
        }
        Ok(Rect {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        })
    }

    fn commit(&mut self, pixels: &[u8]) -> Result<()> {
        self.check_desktop()?;
        if pixels.len() != self.size {
            return Err(invalid("Expected exactly width * height * 4 BGRA bytes"));
        }
        let sequence = self
            .sequence
            .checked_add(1)
            .ok_or_else(|| invalid("Publisher sequence exhausted"))?;
        let _guard = Locked::new(self.mutex.as_ref().unwrap().0)?;
        self.check_desktop()?;
        let m = self.mapping.as_ref().unwrap();
        m.write(HEADER_SIZE, pixels);
        m.write(
            0,
            &header(
                self.width,
                self.height,
                self.pid,
                sequence,
                unsafe { GetTickCount64() },
                true,
            ),
        );
        self.sequence = sequence;
        Ok(())
    }

    /// Publish an already composed, tightly packed top-down BGRA image from the host.
    /// Alpha is normalized to opaque.
    pub fn publish_bgra(&mut self, pixels: &[u8]) -> Result<()> {
        self.check_desktop()?;
        if pixels.len() != self.size {
            return Err(invalid("Expected exactly width * height * 4 BGRA bytes"));
        }
        if pixels.chunks_exact(4).all(|p| p[3] == 255) {
            self.commit(pixels)
        } else {
            let mut opaque = pixels.to_vec();
            for p in opaque.chunks_exact_mut(4) {
                p[3] = 255;
            }
            self.commit(&opaque)
        }
    }

    /// Composite explicitly supplied own-process windows in back-to-front order.
    /// Hidden, minimized and fully clipped windows are ignored.
    pub fn publish_windows(&mut self, hwnds: &[HWND]) -> Result<usize> {
        self.publish_windows_validated(hwnds, |_| true)
    }

    /// Inspect immutable composed pixels before committing. A false result gives
    /// IncompleteFrame and leaves the prior mapping and sequence completely intact.
    pub fn publish_windows_validated(
        &mut self,
        hwnds: &[HWND],
        validate: impl FnOnce(&[u8]) -> bool,
    ) -> Result<usize> {
        self.check_desktop()?;
        let mut seen = HashSet::new();
        let mut identities = Vec::with_capacity(hwnds.len());
        for &hwnd in hwnds {
            if hwnd.is_null() || !seen.insert(hwnd as usize) {
                return Err(invalid(
                    "Null or duplicate HWND in supplied composition order",
                ));
            }
            identities.push((hwnd, self.window_thread(hwnd)?));
        }
        let mut canvas = BACKGROUND.repeat(self.size / 4);
        let mut painted = 0;
        for (hwnd, tid) in identities {
            self.check_desktop()?;
            if self.window_thread(hwnd)? != tid {
                return Err(permission("Registered HWND identity changed"));
            }
            if unsafe { IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 } {
                continue;
            }
            let rect = Self::window_rect(hwnd)?;
            let Some(clipped) = rect.clip(self.width, self.height) else {
                continue;
            };
            let (width, height) = rect.dimensions()?;
            self.check_desktop()?;
            if self.window_thread(hwnd)? != tid {
                return Err(permission("Registered HWND identity changed"));
            }
            // The caller must stabilize these HWNDs. Win32 does not provide an atomic
            // lifetime pin between verifying a handle and PrintWindow.
            let source = render(hwnd, width, height)?;
            self.check_desktop()?;
            if self.window_thread(hwnd)? != tid || Self::window_rect(hwnd)? != rect {
                return Err(invalid("Registered window changed during composition"));
            }
            blit(&mut canvas, self.width, rect, clipped, &source)?;
            painted += 1;
        }
        if !validate(&canvas) {
            return Err(incomplete("Host rejected the incomplete composed frame"));
        }
        self.commit(&canvas)?;
        Ok(painted)
    }

    /// Mark the source inactive and release the mapping/mutex. A timed-out mutex
    /// still causes local handles to close; existing readers can reject stale timestamps.
    pub fn close(&mut self) -> Result<()> {
        if self.mapping.is_none() {
            return Ok(());
        }
        self.check_writer()?;
        let result = Locked::new(self.mutex.as_ref().unwrap().0).map(|_guard| {
            self.mapping
                .as_ref()
                .unwrap()
                .write(40, &0u32.to_le_bytes());
        });
        self.mapping.take();
        self.mutex.take();
        result
    }
}

impl Drop for DesktopPublisher {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

struct MemoryDc(HDC);
impl Drop for MemoryDc {
    fn drop(&mut self) {
        unsafe {
            DeleteDC(self.0);
        }
    }
}
struct Bitmap(HBITMAP);
impl Drop for Bitmap {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.0);
        }
    }
}
struct Selected(HDC, HGDIOBJ);
impl Drop for Selected {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.0, self.1);
        }
    }
}

fn render(hwnd: HWND, width: usize, height: usize) -> Result<Vec<u8>> {
    let dc = unsafe { CreateCompatibleDC(null_mut()) };
    if dc.is_null() {
        return Err(win_error("CreateCompatibleDC"));
    }
    let dc = MemoryDc(dc);
    let mut bmi = BITMAPINFO::default();
    bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bmi.bmiHeader.biWidth = width as i32;
    bmi.bmiHeader.biHeight = -(height as i32);
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB;
    let mut pixels = null_mut();
    let bitmap =
        unsafe { CreateDIBSection(dc.0, &bmi, DIB_RGB_COLORS, &mut pixels, null_mut(), 0) };
    if bitmap.is_null() {
        return Err(win_error("CreateDIBSection"));
    }
    let bitmap = Bitmap(bitmap);
    if pixels.is_null() {
        return Err(win_error("CreateDIBSection pixels"));
    }
    let old = unsafe { SelectObject(dc.0, bitmap.0) };
    if old.is_null() || old == INVALID_HANDLE_VALUE {
        return Err(win_error("SelectObject"));
    }
    let _selected = Selected(dc.0, old);
    let size = width * height * 4;
    {
        let data = unsafe { std::slice::from_raw_parts_mut(pixels.cast::<u8>(), size) };
        for pixel in data.chunks_exact_mut(4) {
            pixel.copy_from_slice(&UNPAINTED);
        }
    }
    if unsafe { PrintWindow(hwnd, dc.0, 0) } == 0 {
        return Err(incomplete("PrintWindow failed for a registered window"));
    }
    if unsafe { GdiFlush() } == 0 {
        return Err(incomplete("PrintWindow GDI batch did not complete"));
    }
    // GDI may have written through its own pointer; create a fresh slice after the
    // synchronous rendering and flush have finished.
    Ok(unsafe { std::slice::from_raw_parts(pixels.cast::<u8>(), size) }.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_mutex_wait_and_abandonment() {
        let handle = Handle::new(unsafe { CreateMutexW(null(), 0, null()) }).unwrap();
        let raw = handle.0 as usize;
        let (ready, wait) = std::sync::mpsc::channel();
        let (exit, hold) = std::sync::mpsc::channel();
        let owner = std::thread::spawn(move || {
            assert_eq!(
                unsafe { WaitForSingleObject(raw as HANDLE, 1000) },
                WAIT_OBJECT_0
            );
            ready.send(()).unwrap();
            hold.recv().unwrap();
            // Exit while owning the mutex, simulating a dead reader.
        });
        wait.recv().unwrap();
        assert!(matches!(
            Locked::new(handle.0),
            Err(PublishError::MutexTimeout)
        ));
        exit.send(()).unwrap();
        owner.join().unwrap();
        drop(Locked::new(handle.0).unwrap());
        std::thread::spawn(move || drop(Locked::new(raw as HANDLE).unwrap()))
            .join()
            .unwrap();
    }

    #[test]
    fn mapping_commits_only_validated_complete_frames() {
        use windows_sys::Win32::System::StationsAndDesktops::*;
        let name = wide(&format!("ScreenCraftTest-{}", Uuid::new_v4().simple()));
        let desktop = unsafe {
            CreateDesktopW(
                name.as_ptr(),
                null(),
                null(),
                0,
                DESKTOP_CREATEWINDOW | DESKTOP_READOBJECTS | DESKTOP_WRITEOBJECTS,
                null(),
            )
        };
        assert!(!desktop.is_null(), "{}", io::Error::last_os_error());
        // Only the fresh worker changes its association. Closing an HDESK before
        // the last thread using it exits would fail.
        let handle = desktop as usize;
        let result = std::thread::spawn(move || {
            assert_ne!(unsafe { SetThreadDesktop(handle as HDESK) }, 0);
            verify_mapping();
        })
        .join();
        assert_ne!(unsafe { CloseDesktop(desktop) }, 0);
        result.unwrap();
    }

    fn verify_mapping() {
        let mut publisher = DesktopPublisher::new(64, 64).unwrap();
        assert_eq!(publisher.sequence(), 0);
        assert_eq!(publisher.code().len(), 32);
        let snapshot = |p: &DesktopPublisher| {
            let _guard = Locked::new(p.mutex.as_ref().unwrap().0).unwrap();
            unsafe {
                std::slice::from_raw_parts(
                    p.mapping.as_ref().unwrap().view.Value.cast::<u8>(),
                    HEADER_SIZE + p.size,
                )
                .to_vec()
            }
        };
        assert_eq!(&snapshot(&publisher)[40..44], &[0; 4]);
        publisher
            .publish_bgra(&[1, 2, 3, 0].repeat(64 * 64))
            .unwrap();
        let old = snapshot(&publisher);
        assert_eq!(&old[64..68], &[1, 2, 3, 255]);
        assert!(matches!(
            publisher.publish_windows_validated(&[], |_| false),
            Err(PublishError::IncompleteFrame(_))
        ));
        assert_eq!(snapshot(&publisher), old);
        assert_eq!(publisher.sequence(), 1);
        assert!(publisher.publish_windows(&[null_mut()]).is_err());
        assert_eq!(snapshot(&publisher), old);
        assert!(publisher.publish_bgra(&[0; 4]).is_err());
        assert_eq!(snapshot(&publisher), old);
        publisher.publish_windows(&[]).unwrap();
        assert_eq!(publisher.sequence(), 2);
        let view = unsafe {
            MapViewOfFile(
                publisher.mapping.as_ref().unwrap()._handle.0,
                FILE_MAP_WRITE,
                0,
                0,
                HEADER_SIZE,
            )
        };
        assert!(!view.Value.is_null());
        publisher.close().unwrap();
        unsafe {
            assert_eq!(view.Value.cast::<u32>().add(10).read(), 0);
            UnmapViewOfFile(view);
        }
        assert!(publisher.publish_bgra(&[]).is_err());
    }
}

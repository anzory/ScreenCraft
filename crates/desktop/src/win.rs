//! Small Win32 handle and desktop-name helpers, shared with the private fixture.

use std::{io, ptr::null_mut};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE},
    System::{
        StationsAndDesktops::{
            CloseDesktop, GetThreadDesktop, GetUserObjectInformationW, OpenInputDesktop,
            DESKTOP_READOBJECTS, UOI_NAME,
        },
        Threading::GetCurrentThreadId,
    },
};

pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

pub(crate) struct Handle(pub(crate) HANDLE);

impl Handle {
    pub(crate) fn new(raw: HANDLE) -> io::Result<Self> {
        if raw.is_null() || raw == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(raw))
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

pub(crate) fn object_name(handle: HANDLE) -> io::Result<String> {
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    let mut bytes = 0;
    unsafe {
        GetUserObjectInformationW(handle, UOI_NAME, null_mut(), 0, &mut bytes);
    }
    if bytes == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut text = vec![0u16; bytes as usize / 2];
    if unsafe {
        GetUserObjectInformationW(
            handle,
            UOI_NAME,
            text.as_mut_ptr().cast(),
            bytes,
            &mut bytes,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let end = text.iter().position(|&x| x == 0).unwrap_or(text.len());
    Ok(String::from_utf16_lossy(&text[..end]))
}

pub(crate) fn thread_desktop_name(tid: u32) -> io::Result<String> {
    // GetThreadDesktop's returned handle is owned by the thread and must not be closed.
    object_name(unsafe { GetThreadDesktop(tid) })
}

pub(crate) fn current_desktop_name() -> io::Result<String> {
    thread_desktop_name(unsafe { GetCurrentThreadId() })
}

pub(crate) fn input_desktop_name() -> io::Result<String> {
    let desktop = unsafe { OpenInputDesktop(0, 0, DESKTOP_READOBJECTS) };
    if desktop.is_null() {
        return Err(io::Error::last_os_error());
    }
    let result = object_name(desktop);
    unsafe {
        CloseDesktop(desktop);
    }
    result
}

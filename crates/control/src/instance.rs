//! Windows session lifecycle independent of recording consent. These events can only
//! reveal whether the panel is present/hidden or ask the owner to show it. Recording
//! commands still require the authenticated, consent-gated control pipe.
use std::{
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::null,
};
use windows_sys::Win32::{
    Foundation::{
        GetLastError, SetLastError, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS,
        WAIT_OBJECT_0,
    },
    System::Threading::{
        CreateEventW, OpenEventW, ResetEvent, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE,
        SYNCHRONIZATION_SYNCHRONIZE,
    },
};

fn name(kind: &str) -> io::Result<Vec<u16>> {
    #[cfg(not(test))]
    let key = {
        let (sid, session) = super::windows::identity()?;
        format!(r"Local\ScreenCraft.{sid}.{session}.{kind}")
    };
    // Keep unit tests isolated from the desktop app and parallel test processes.
    #[cfg(test)]
    let key = format!(r"Local\ScreenCraft.Test.{}.{kind}", std::process::id());
    Ok(key.encode_utf16().chain([0]).collect())
}

fn create(kind: &str, manual: bool) -> io::Result<(OwnedHandle, bool)> {
    let key = name(kind)?;
    unsafe {
        // A successful open reports ERROR_ALREADY_EXISTS. Discard any stale
        // error first and capture this call's status before wrapping the handle.
        SetLastError(ERROR_SUCCESS);
        let handle = CreateEventW(null(), manual.into(), 0, key.as_ptr());
        let code = GetLastError();
        if handle.is_null() {
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        Ok((
            OwnedHandle::from_raw_handle(handle),
            code == ERROR_ALREADY_EXISTS,
        ))
    }
}

fn open(kind: &str, access: u32) -> io::Result<Option<OwnedHandle>> {
    let key = name(kind)?;
    unsafe {
        let handle = OpenEventW(access, 0, key.as_ptr());
        if !handle.is_null() {
            return Ok(Some(OwnedHandle::from_raw_handle(handle)));
        }
        let e = io::Error::last_os_error();
        if e.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) {
            Ok(None)
        } else {
            Err(e)
        }
    }
}

pub struct Instance {
    show: OwnedHandle,
    hidden: OwnedHandle,
}

impl Instance {
    /// Creating the auto-reset event atomically elects the owner, even on concurrent starts.
    pub fn claim() -> io::Result<Option<Self>> {
        let (show, existing) = create("Show", false)?;
        if existing {
            return Ok(None);
        }
        let (hidden, _) = create("Hidden", true)?;
        let owner = Self { show, hidden };
        owner.set_hidden(false);
        Ok(Some(owner))
    }

    pub fn take_show_request(&self) -> bool {
        unsafe { WaitForSingleObject(self.show.as_raw_handle(), 0) == WAIT_OBJECT_0 }
    }

    pub fn set_hidden(&self, hidden: bool) {
        unsafe {
            if hidden {
                SetEvent(self.hidden.as_raw_handle());
            } else {
                ResetEvent(self.hidden.as_raw_handle());
            }
        }
    }
}

pub fn running() -> io::Result<bool> {
    Ok(open("Show", SYNCHRONIZATION_SYNCHRONIZE)?.is_some())
}

pub fn hidden() -> io::Result<bool> {
    Ok(
        open("Hidden", SYNCHRONIZATION_SYNCHRONIZE)?.is_some_and(|event| unsafe {
            WaitForSingleObject(event.as_raw_handle(), 0) == WAIT_OBJECT_0
        }),
    )
}

pub fn show_panel() -> io::Result<()> {
    let event = open("Show", EVENT_MODIFY_STATE)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "ScreenCraft is not running"))?;
    if unsafe { SetEvent(event.as_raw_handle()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn allowed() -> bool {
    dirs::config_dir().is_some_and(|dir| {
        dir.join("ScreenCraft")
            .join("allow-mcp-recording")
            .is_file()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_instance_elects_one_owner_and_resets_events_on_drop() -> io::Result<()> {
        assert!(!running()?);
        assert!(!hidden()?);
        assert_eq!(show_panel().unwrap_err().kind(), io::ErrorKind::NotFound);

        let owner = Instance::claim()?.expect("first owner");
        assert!(running()?);
        assert!(Instance::claim()?.is_none());
        assert!(!owner.take_show_request());
        assert!(!hidden()?);

        owner.set_hidden(true);
        assert!(hidden()?);
        show_panel()?;
        assert!(owner.take_show_request());
        assert!(!owner.take_show_request());
        assert!(hidden()?);
        owner.set_hidden(false);
        assert!(!hidden()?);

        // Neither the manual-reset state nor a pending request can leak to a new owner.
        owner.set_hidden(true);
        show_panel()?;
        drop(owner);
        assert!(!running()?);
        assert!(!hidden()?);
        let next = Instance::claim()?.expect("replacement owner");
        assert!(running()?);
        assert!(!hidden()?);
        assert!(!next.take_show_request());
        drop(next);
        assert!(!running()?);
        Ok(())
    }
}

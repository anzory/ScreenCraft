//! User-scoped startup is independent of settings.json. Never restore a Run entry
//! from a stale preferences file or rewrite it at startup.
use std::{
    ffi::OsString,
    io,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::Path,
    ptr::null_mut,
};
use windows_sys::{
    core::w,
    Win32::{Foundation::ERROR_FILE_NOT_FOUND, System::Registry::*},
};

const RUN: *const u16 = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const NAME: *const u16 = w!("ScreenCraft");

fn command(exe: &Path) -> Vec<u16> {
    "\"".encode_utf16()
        .chain(exe.as_os_str().encode_wide())
        .chain("\" --startup".encode_utf16())
        .chain([0])
        .collect()
}

fn owns_entry(data: &[u16], exe: &Path) -> bool {
    // The CLI and the installer may spell ScreenCraft.exe with different casing.
    // Compare the entire command, including the switch and terminating NUL.
    OsString::from_wide(data).eq_ignore_ascii_case(&OsString::from_wide(&command(exe)))
}

fn enabled() -> io::Result<bool> {
    let mut buffer = vec![0u16; 32768];
    let mut bytes = (buffer.len() * 2) as u32;
    // Only the literal REG_SZ written below is ours. Don't expand another entry's variables.
    let code = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN,
            NAME,
            RRF_RT_REG_SZ | RRF_NOEXPAND,
            null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    match code {
        ERROR_FILE_NOT_FOUND => Ok(false),
        0 if owns_entry(&buffer[..bytes as usize / 2], &std::env::current_exe()?) => Ok(true),
        0 => Err(io::Error::other(
            "The ScreenCraft startup entry points to a different command.",
        )),
        _ => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

fn set(value: bool) -> io::Result<()> {
    // Recheck ownership on click. The dialog's cached value might be stale.
    if enabled()? == value {
        return Ok(());
    }
    let code = if value {
        let data = command(&std::env::current_exe()?);
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN,
                NAME,
                REG_SZ,
                data.as_ptr().cast(),
                (data.len() * 2) as u32,
            )
        }
    } else {
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, NAME) }
    };
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code as i32))
    }
}

#[derive(Default)]
pub(crate) struct Startup {
    current: Option<Result<bool, String>>,
    pub(crate) save_error: Option<String>,
}

impl Startup {
    pub(crate) fn ui(&mut self, ui: &mut eframe::egui::Ui) {
        let entry = self
            .current
            .get_or_insert_with(|| enabled().map_err(|e| e.to_string()));
        match entry {
            Ok(value) => {
                if ui.checkbox(value, "Start with Windows").changed() {
                    if let Err(e) = set(*value) {
                        *entry = Err(e.to_string());
                    }
                }
            }
            Err(e) => {
                ui.colored_label(
                    crate::theme::DANGER,
                    format!("Start with Windows is unavailable. {e}"),
                );
                if ui.button("Check again").clicked() {
                    self.current = None;
                    ui.ctx().request_repaint();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tray_startup_quotes_the_executable_and_has_no_capture_flags() {
        let data = command(Path::new(r"C:\Мои приложения\ScreenCraft.exe"));
        assert_eq!(
            String::from_utf16(&data).unwrap(),
            "\"C:\\Мои приложения\\ScreenCraft.exe\" --startup\0"
        );
    }

    #[test]
    fn tray_startup_ignores_other_installations_and_modified_commands() {
        let exe = Path::new(r"C:\Apps\ScreenCraft.exe");
        assert!(owns_entry(
            &command(Path::new(r"C:\Apps\screencraft.exe")),
            exe
        ));
        assert!(!owns_entry(
            &command(Path::new(r"D:\Apps\ScreenCraft.exe")),
            exe
        ));
        let mut modified = command(exe);
        modified.pop();
        modified.extend(" --tray\0".encode_utf16());
        assert!(!owns_entry(&modified, exe));
    }
}

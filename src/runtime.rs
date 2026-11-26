use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Instant;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE};

pub struct Instance(HANDLE);

impl Instance {
    pub fn acquire() -> windows::core::Result<Option<Self>> {
        let handle = unsafe { CreateMutexW(None, false, w!("Local\\iPhoneMirror-8D692895"))? };
        let instance = Self(handle);
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            unsafe {
                if let Ok(window) = FindWindowW(PCWSTR::null(), w!("iPhone Mirror")) {
                    if IsIconic(window).as_bool() {
                        let _ = ShowWindow(window, SW_RESTORE);
                    }
                    let _ = SetForegroundWindow(window);
                }
            }
            return Ok(None);
        }
        Ok(Some(instance))
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        unsafe { let _ = CloseHandle(self.0); }
    }
}

pub fn local_data_root() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

pub fn data_dir() -> PathBuf {
    local_data_root().join("Device Mirror")
}

pub fn legacy_data_dir() -> PathBuf {
    local_data_root().join("Mirror USB")
}

struct Log(Mutex<std::fs::File>, Instant);

impl log::Log for Log {
    fn enabled(&self, message: &log::Metadata<'_>) -> bool {
        message.level() <= log::Level::Info
    }

    fn log(&self, message: &log::Record<'_>) {
        if self.enabled(message.metadata()) {
            if let Ok(mut file) = self.0.lock() {
                let _ = writeln!(file, "{:8.3}s {} {}",
                    self.1.elapsed().as_secs_f64(), message.level(), message.args());
            }
        }
    }

    fn flush(&self) {}
}

pub fn init_log() {
    let folder = data_dir();
    if std::fs::create_dir_all(&folder).is_ok() {
        let path = folder.join("iphone-mirror.log");
        let _ = std::fs::rename(&path, folder.join("iphone-mirror.prev.log"));
        if let Ok(file) = std::fs::File::create(path) {
            let logger = Box::leak(Box::new(Log(Mutex::new(file), Instant::now())));
            let _ = log::set_logger(logger);
            log::set_max_level(log::LevelFilter::Info);
        }
    }
}

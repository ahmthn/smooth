//! Scoped single-instance & capture guards for Smooth integrated UltraSS tools.
//! Never collides with standalone UltraSS mutexes.

use crate::ipc::instance_scope;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use windows::core::HSTRING;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Threading::{CreateMutexW, OpenMutexW, MUTEX_MODIFY_STATE};

pub fn tool_ui_mutex_name() -> String {
    format!(r"Local\Smooth_UltraSS_Tool_UI_{}", instance_scope())
}

pub fn tool_capture_mutex_name() -> String {
    #[cfg(test)]
    return format!(
        r"Local\Smooth_UltraSS_Tool_Capture_Test_{}",
        std::process::id()
    );
    #[cfg(not(test))]
    format!(r"Local\Smooth_UltraSS_Tool_Capture_{}", instance_scope())
}

/// Ensures at most one `smooth.exe --tool` UI process runs per Smooth scope.
pub struct ToolInstanceGuard {
    _handle: OwnedHandle,
}

impl ToolInstanceGuard {
    pub fn acquire() -> Option<Self> {
        unsafe {
            let name = HSTRING::from(tool_ui_mutex_name());
            let handle = CreateMutexW(None, false, &name).ok()?;
            let exists = GetLastError() == ERROR_ALREADY_EXISTS;
            if exists {
                let _ = CloseHandle(handle);
                return None;
            }
            Some(Self {
                _handle: OwnedHandle::from_raw_handle(handle.0),
            })
        }
    }
}

/// Session-wide non-owned mutex marking an active screen capture.
/// Windows automatically releases the handle even if the tool process crashes.
pub struct CaptureGuard {
    _handle: OwnedHandle,
}

impl CaptureGuard {
    pub fn busy() -> bool {
        unsafe {
            let name = HSTRING::from(tool_capture_mutex_name());
            if let Ok(h) = OpenMutexW(MUTEX_MODIFY_STATE, false, &name) {
                let _ = CloseHandle(h);
                return true;
            }
            false
        }
    }

    pub fn acquire() -> Option<Self> {
        unsafe {
            let name = HSTRING::from(tool_capture_mutex_name());
            let handle = CreateMutexW(None, false, &name).ok()?;
            let exists = GetLastError() == ERROR_ALREADY_EXISTS;
            if exists {
                let _ = CloseHandle(handle);
                return None;
            }
            Some(Self {
                _handle: OwnedHandle::from_raw_handle(handle.0),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mutex_names_are_scoped_and_distinct_from_standalone() {
        let ui = tool_ui_mutex_name();
        let cap = tool_capture_mutex_name();
        assert!(ui.starts_with(r"Local\Smooth_UltraSS_Tool_UI_"));
        assert!(cap.starts_with(r"Local\Smooth_UltraSS_Tool_Capture_"));
        assert!(!ui.contains("UltraSS_SingleInstance"));
        assert!(!cap.contains("UltraSS_Capture_"));
    }

    #[test]
    fn capture_guard_blocks_other_threads_until_release() {
        let first = CaptureGuard::acquire().unwrap();
        std::thread::spawn(|| {
            assert!(CaptureGuard::busy());
            assert!(CaptureGuard::acquire().is_none());
        })
        .join()
        .unwrap();
        drop(first);
        assert!(!CaptureGuard::busy());
        assert!(CaptureGuard::acquire().is_some());
    }
}

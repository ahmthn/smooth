//! Reliable Win32 clipboard writing (CF_DIB and CF_UNICODETEXT) with retry & proper HGLOBAL ownership.

use crate::PlatformError;
use std::cell::Cell;
use std::thread;
use std::time::Duration;
use windows::core::w;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardSequenceNumber, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{CF_DIB, CF_UNICODETEXT};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, IsWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
};

thread_local! {
    static CLIP_OWNER: Cell<isize> = const { Cell::new(0) };
}

/// Returns a valid thread-local message-only HWND to own the clipboard during `EmptyClipboard` + `SetClipboardData`.
pub(crate) fn clipboard_owner_hwnd() -> Option<HWND> {
    CLIP_OWNER.with(|slot| unsafe {
        let cur = HWND(slot.get() as *mut _);
        if !cur.is_invalid() && IsWindow(Some(cur)).as_bool() {
            return Some(cur);
        }
        if let Ok(h) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!(""),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        ) {
            slot.set(h.0 as isize);
            return Some(h);
        }
        None
    })
}

fn write_clipboard_raw(format: u32, bytes: &[u8]) -> Result<u32, PlatformError> {
    unsafe {
        let owner = clipboard_owner_hwnd();
        let mut opened = false;
        for _ in 0..12 {
            if OpenClipboard(owner).is_ok() {
                opened = true;
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }
        if !opened {
            return Err(PlatformError::Message("Pano açılamadı (başka bir uygulama kilitli tutuyor).".into()));
        }

        let res = (|| -> Result<u32, PlatformError> {
            EmptyClipboard()?;
            let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
            let ptr = GlobalLock(hmem);
            if ptr.is_null() {
                let _ = GlobalFree(Some(hmem));
                return Err(PlatformError::Message("Pano belleği kilitlenemedi.".into()));
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
            let _ = GlobalUnlock(hmem);

            // Once SetClipboardData succeeds, Windows owns `hmem` — do NOT free it!
            if let Err(e) = SetClipboardData(format, Some(HANDLE(hmem.0))) {
                let _ = GlobalFree(Some(hmem));
                return Err(PlatformError::Windows(e));
            }
            Ok(GetClipboardSequenceNumber())
        })();

        let _ = CloseClipboard();
        res
    }
}

pub fn copy_dib(dib_bytes: &[u8]) -> Result<u32, PlatformError> {
    write_clipboard_raw(CF_DIB.0 as u32, dib_bytes)
}

pub fn copy_text(text: &str) -> Result<u32, PlatformError> {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    let bytes: &[u8] = unsafe {
        std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2)
    };
    write_clipboard_raw(CF_UNICODETEXT.0 as u32, bytes)
}

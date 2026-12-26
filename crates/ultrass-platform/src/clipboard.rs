//! Reliable Win32 clipboard writing (CF_DIB and CF_UNICODETEXT) with retry & proper HGLOBAL ownership.

use crate::PlatformError;
use std::cell::Cell;
use std::thread;
use std::time::Duration;
use windows::core::w;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, GetClipboardSequenceNumber, OpenClipboard, RegisterClipboardFormatW, SetClipboardData};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{CF_DIB, CF_UNICODETEXT};
use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, IsWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE};

pub const CAPTURE_MARKER_FORMAT: &str = "Smooth.Capture.v1";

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
        if let Ok(h) = CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!(""), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, None, None) {
            slot.set(h.0 as isize);
            return Some(h);
        }
        None
    })
}

/// Own the allocation until Windows accepts it, including on partial failure.
struct Block(HGLOBAL);

impl Block {
    fn new(bytes: &[u8]) -> Result<Self, PlatformError> {
        unsafe {
            let block = Self(GlobalAlloc(GMEM_MOVEABLE, bytes.len())?);
            let ptr = GlobalLock(block.0);
            if ptr.is_null() {
                return Err(PlatformError::Message("Pano belleği kilitlenemedi.".into()));
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast(), bytes.len());
            let _ = GlobalUnlock(block.0);
            Ok(block)
        }
    }

    fn publish(self, format: u32) -> Result<(), PlatformError> {
        let memory = self.0;
        unsafe { SetClipboardData(format, Some(HANDLE(memory.0)))? };
        std::mem::forget(self);
        Ok(())
    }
}

impl Drop for Block {
    fn drop(&mut self) {
        let _ = unsafe { GlobalFree(Some(self.0)) };
    }
}

fn write_clipboard_raw(format: u32, bytes: &[u8], marker: Option<(u32, Block)>) -> Result<u32, PlatformError> {
    // Prepare the potentially large DIB before taking the clipboard lock.
    let content = Block::new(bytes)?;
    unsafe {
        let owner = clipboard_owner_hwnd().ok_or_else(|| PlatformError::Message("Pano sahibi oluşturulamadı.".into()))?;
        let mut opened = false;
        for _ in 0..12 {
            if OpenClipboard(Some(owner)).is_ok() {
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
            content.publish(format)?;
            if let Some((marker_format, block)) = marker {
                block.publish(marker_format)?;
            }
            Ok(GetClipboardSequenceNumber())
        })();

        let _ = CloseClipboard();
        res
    }
}

pub fn copy_dib(dib_bytes: &[u8]) -> Result<u32, PlatformError> {
    write_clipboard_raw(CF_DIB.0 as u32, dib_bytes, None)
}

pub fn copy_dib_shot(dib_bytes: &[u8], capture_id: u64) -> Result<(), PlatformError> {
    let format = unsafe { RegisterClipboardFormatW(w!("Smooth.Capture.v1")) };
    if format == 0 {
        return Err(PlatformError::Message(format!("{CAPTURE_MARKER_FORMAT} pano biçimi kaydedilemedi.")));
    }
    let marker = Block::new(&capture_id.to_le_bytes())?;
    write_clipboard_raw(CF_DIB.0 as u32, dib_bytes, Some((format, marker))).map(|_| ())
}

pub fn copy_text(text: &str) -> Result<u32, PlatformError> {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    let bytes: &[u8] = unsafe { std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2) };
    write_clipboard_raw(CF_UNICODETEXT.0 as u32, bytes, None)
}

//! Shared embedded application icon loader (resource ID 1) for Win32 windows & taskbar.

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, LoadImageW, SendMessageW, HICON, ICON_BIG, ICON_SMALL, IMAGE_ICON,
    LR_DEFAULTCOLOR, LR_SHARED, SM_CXICON, SM_CXSMICON, SM_CYICON, SM_CYSMICON, WM_SETICON,
};

/// Loads the embedded UltraSS icon (resource ID 1) in large (taskbar/Alt+Tab) and small (caption) sizes.
/// Uses `LR_SHARED` so Windows manages handle lifetime cleanly without leaks.
pub fn load_app_icons() -> (HICON, HICON) {
    unsafe {
        let Ok(hinst) = GetModuleHandleW(None) else {
            return (HICON::default(), HICON::default());
        };
        let big_w = GetSystemMetrics(SM_CXICON).max(32);
        let big_h = GetSystemMetrics(SM_CYICON).max(32);
        let sm_w = GetSystemMetrics(SM_CXSMICON).max(16);
        let sm_h = GetSystemMetrics(SM_CYSMICON).max(16);

        let flags = LR_DEFAULTCOLOR | LR_SHARED;
        let big = LoadImageW(
            Some(hinst.into()),
            PCWSTR(1 as *const u16),
            IMAGE_ICON,
            big_w,
            big_h,
            flags,
        )
        .map(|h| HICON(h.0))
        .unwrap_or_default();

        let small = LoadImageW(
            Some(hinst.into()),
            PCWSTR(1 as *const u16),
            IMAGE_ICON,
            sm_w,
            sm_h,
            flags,
        )
        .map(|h| HICON(h.0))
        .unwrap_or(big);

        (big, small)
    }
}

/// Applies the embedded UltraSS icon to a Win32 HWND via `WM_SETICON` (`ICON_BIG` & `ICON_SMALL`).
pub fn apply_window_icon(hwnd: HWND) {
    let (big, small) = load_app_icons();
    unsafe {
        if !big.is_invalid() {
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_BIG as usize)),
                Some(LPARAM(big.0 as isize)),
            );
        }
        if !small.is_invalid() {
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_SMALL as usize)),
                Some(LPARAM(small.0 as isize)),
            );
        }
    }
}

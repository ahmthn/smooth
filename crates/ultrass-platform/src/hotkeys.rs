//! Global Win32 RegisterHotKey manager for the resident tray daemon.

use ultrass_storage::{parse_win32_hotkey, Settings};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_NOREPEAT,
};

pub const HK_ID_REGION: i32 = 1;
pub const HK_ID_FULL: i32 = 2;
pub const HK_ID_WINDOW: i32 = 3;
pub const HK_ID_COLOR: i32 = 4;
pub const HK_ID_SCROLL: i32 = 5;

pub struct HotkeyManager {
    hwnd: HWND,
    registered: Vec<i32>,
}

impl HotkeyManager {
    pub fn new(hwnd: HWND) -> Self {
        Self {
            hwnd,
            registered: Vec::new(),
        }
    }

    pub fn unregister_all(&mut self) {
        unsafe {
            for id in self.registered.drain(..) {
                let _ = UnregisterHotKey(Some(self.hwnd), id);
            }
        }
    }

    pub fn apply_settings(&mut self, settings: &Settings) {
        self.unregister_all();
        let entries = [
            (
                HK_ID_REGION,
                settings.hk_region_enabled,
                settings.hk_region.as_str(),
            ),
            (
                HK_ID_FULL,
                settings.hk_full_enabled,
                settings.hk_full.as_str(),
            ),
            (
                HK_ID_WINDOW,
                settings.hk_window_enabled,
                settings.hk_window.as_str(),
            ),
            (
                HK_ID_COLOR,
                settings.hk_color_enabled,
                settings.hk_color.as_str(),
            ),
            (
                HK_ID_SCROLL,
                settings.hk_scroll_enabled,
                settings.hk_scroll.as_str(),
            ),
        ];
        for (id, enabled, raw) in entries {
            if !enabled {
                continue;
            }
            if let Some(spec) = parse_win32_hotkey(raw) {
                unsafe {
                    if RegisterHotKey(
                        Some(self.hwnd),
                        id,
                        HOT_KEY_MODIFIERS(spec.modifiers) | MOD_NOREPEAT,
                        spec.vk,
                    )
                    .is_ok()
                    {
                        self.registered.push(id);
                    }
                }
            }
        }
    }
}

impl Drop for HotkeyManager {
    fn drop(&mut self) {
        self.unregister_all();
    }
}

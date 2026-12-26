//! Windows system tray icon (Shell_NotifyIconW) with full Turkish context menu.

use std::mem::size_of;
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::*;

pub const WM_TRAY_ICON: u32 = WM_APP + 100;
const TRAY_UID: u32 = 1;

pub const IDM_SHOW: u32 = 1001;
pub const IDM_REGION: u32 = 1002;
pub const IDM_FULLSCREEN: u32 = 1003;
pub const IDM_WINDOW: u32 = 1004;
pub const IDM_SCROLL: u32 = 1005;
pub const IDM_COLOR: u32 = 1006;
pub const IDM_OCR: u32 = 1007;
pub const IDM_CLIPBOARD: u32 = 1008;
pub const IDM_KEYBOARD: u32 = 1009;
pub const IDM_FOLDER: u32 = 1010;
pub const IDM_UPDATE: u32 = 1011;
pub const IDM_EXIT: u32 = 1012;
pub const IDM_MEDIA: u32 = 1013;

pub struct TrayIcon {
    hwnd: HWND,
    icon: HICON,
    owns_icon: bool,
    tooltip: String,
    added: bool,
}

impl TrayIcon {
    pub fn new(hwnd: HWND, tooltip: &str) -> Result<Self, windows::core::Error> {
        unsafe {
            let hinst = GetModuleHandleW(None)?;
            let sm_w = GetSystemMetrics(SM_CXSMICON).max(16);
            let sm_h = GetSystemMetrics(SM_CYSMICON).max(16);
            // Load embedded icon resource ID 1, fallback to standard shared application icon
            let (icon, owns_icon) = match LoadImageW(
                Some(hinst.into()),
                PCWSTR(1 as *const u16),
                IMAGE_ICON,
                sm_w,
                sm_h,
                LR_DEFAULTCOLOR,
            ) {
                Ok(h) => (HICON(h.0), true),
                Err(_) => (LoadIconW(None, IDI_APPLICATION).unwrap_or_default(), false),
            };

            let mut tray = Self {
                hwnd,
                icon,
                owns_icon,
                tooltip: tooltip.to_string(),
                added: false,
            };
            tray.readd();
            Ok(tray)
        }
    }

    pub fn readd(&mut self) {
        unsafe {
            let mut nid = NOTIFYICONDATAW {
                cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: TRAY_UID,
                uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
                uCallbackMessage: WM_TRAY_ICON,
                hIcon: self.icon,
                ..Default::default()
            };
            let wide: Vec<u16> = self.tooltip.encode_utf16().take(127).collect();
            nid.szTip[..wide.len()].copy_from_slice(&wide);
            self.added = Shell_NotifyIconW(NIM_ADD, &nid).as_bool();
        }
    }

    pub fn show_context_menu(hwnd: HWND, clipboard_enabled: bool, media_enabled: bool) -> Option<u32> {
        unsafe {
            let menu = CreatePopupMenu().ok()?;
            let add = |id: u32, label: &str| {
                let text = HSTRING::from(label);
                let _ = AppendMenuW(menu, MF_STRING, id as usize, &text);
            };
            let sep = || {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            };

            add(IDM_SHOW, "UltraSS'i Göster");
            sep();
            add(IDM_REGION, "Bölge Seç");
            add(IDM_FULLSCREEN, "Tam Ekran Yakala");
            add(IDM_WINDOW, "Aktif Pencereyi Yakala");
            add(IDM_SCROLL, "Kaydırmalı Yakalama");
            add(IDM_COLOR, "Renk Seçici");
            add(IDM_OCR, "Metin Yakala (OCR)");
            sep();
            if clipboard_enabled {
                add(IDM_CLIPBOARD, "Pano Geçmişi (Win+V)");
            }
            add(IDM_KEYBOARD, "Tuş Eşleme");
            let media = HSTRING::from("Medya kontrolü (Ctrl + ses tekeri)");
            let mark = if media_enabled { MF_CHECKED } else { MF_UNCHECKED };
            let _ = AppendMenuW(menu, MF_STRING | mark, IDM_MEDIA as usize, &media);
            add(IDM_FOLDER, "Kayıt Klasörünü Aç");
            add(IDM_UPDATE, "Güncelleme Denetle");
            sep();
            add(IDM_EXIT, "Çıkış");

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                pt.x,
                pt.y,
                Some(0),
                hwnd,
                None,
            );
            let _ = DestroyMenu(menu);
            if cmd.0 > 0 {
                Some(cmd.0 as u32)
            } else {
                None
            }
        }
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        unsafe {
            if self.added {
                let nid = NOTIFYICONDATAW {
                    cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                    hWnd: self.hwnd,
                    uID: TRAY_UID,
                    ..Default::default()
                };
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            }
            if self.owns_icon && !self.icon.is_invalid() {
                let _ = DestroyIcon(self.icon);
            }
        }
    }
}

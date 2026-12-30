//! Non-activating Smooth glass floating pill toast notification.

use crate::compositor::GlassSurface;
use smooth_compose::{Align, Gfx, TextStyle};
use smooth_shapes::color::Palette;
use smooth_shapes::rect;
use std::rc::Rc;
use std::sync::Once;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

static REGISTER_TOAST_CLASS: Once = Once::new();
const TOAST_CLASS: PCWSTR = w!("UltraSS_SmoothToast");

unsafe extern "system" fn toast_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER => {
            let _ = KillTimer(Some(hwnd), 1);
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn ensure_toast_class() {
    REGISTER_TOAST_CLASS.call_once(|| unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(toast_wndproc),
            hInstance: hinst.into(),
            lpszClassName: TOAST_CLASS,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
    });
}

pub struct GlassToast {
    pub hwnd: HWND,
    pub surface: GlassSurface,
}

impl GlassToast {
    pub fn show(
        gfx: &Rc<Gfx>,
        palette: &Palette,
        title: &str,
        detail: &str,
        duration_ms: u32,
    ) -> Result<Self, windows::core::Error> {
        ensure_toast_class();
        let logical_w = 340.0f32;
        let logical_h = 68.0f32;

        let hwnd = unsafe {
            let hinst = GetModuleHandleW(None)?;
            CreateWindowExW(
                WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE
                    | WS_EX_TRANSPARENT
                    | WS_EX_LAYERED
                    | WS_EX_NOREDIRECTIONBITMAP,
                TOAST_CLASS,
                w!(""),
                WS_POPUP,
                0,
                0,
                400,
                120,
                None,
                None,
                Some(hinst.into()),
                None,
            )?
        };

        let surface = GlassSurface::attach(gfx, hwnd, logical_w, logical_h, 16.0, palette)?;
        let (win_w, win_h) = surface.total_window_px();

        // Position bottom-right of cursor monitor work area
        unsafe {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let (rx, by) = if GetMonitorInfoW(mon, &mut mi).as_bool() {
                (mi.rcWork.right, mi.rcWork.bottom)
            } else {
                (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN))
            };
            let margin = (14.0 * surface.scale) as i32;
            let x = rx - win_w + surface.shadow_margin as i32 - margin;
            let y = by - win_h + surface.shadow_margin as i32 - margin;
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                win_w,
                win_h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }

        let pal = *palette;
        surface.layer.paint(logical_w, logical_h, surface.scale, |p| {
            let icon_box = rect(14.0, 16.0, 36.0, 36.0);
            p.fill(icon_box, 10.0, pal.accent.alpha(if pal.dark { 0.22 } else { 0.16 }));
            p.icon('\u{E722}', icon_box, 18.0, pal.accent);
            p.text(
                title,
                rect(62.0, 14.0, logical_w - 76.0, 20.0),
                TextStyle {
                    size: 13.0,
                    weight: 600,
                    align: Align::Left,
                    color: pal.text,
                    wrap: false,
                },
            );
            p.text(
                detail,
                rect(62.0, 35.0, logical_w - 76.0, 18.0),
                TextStyle {
                    size: 11.5,
                    weight: 400,
                    align: Align::Left,
                    color: pal.dim,
                    wrap: false,
                },
            );
        })?;

        unsafe {
            SetTimer(Some(hwnd), 1, duration_ms.max(800), None);
        }
        Ok(Self { hwnd, surface })
    }

    pub fn is_alive(&self) -> bool {
        unsafe { IsWindow(Some(self.hwnd)).as_bool() }
    }
}

impl Drop for GlassToast {
    fn drop(&mut self) {
        unsafe {
            if IsWindow(Some(self.hwnd)).as_bool() {
                let _ = KillTimer(Some(self.hwnd), 1);
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

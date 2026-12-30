use crate::{BgraImage, ImagingError};
use std::mem::size_of;
use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Debug)]
pub struct MonitorInfo {
    pub index: usize,
    pub label: String,
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub is_primary: bool,
    pub dpi: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct VirtualRect {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Debug)]
pub struct WindowInfo {
    pub hwnd: isize,
    pub title: String,
    pub rect: (i32, i32, i32, i32),
}

pub fn virtual_screen_rect() -> VirtualRect {
    unsafe {
        VirtualRect {
            left: GetSystemMetrics(SM_XVIRTUALSCREEN),
            top: GetSystemMetrics(SM_YVIRTUALSCREEN),
            width: GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
            height: GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
        }
    }
}

pub fn enumerate_monitors() -> Vec<MonitorInfo> {
    unsafe extern "system" fn callback(
        hmon: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let list = &mut *(data.0 as *mut Vec<MonitorInfo>);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut info).as_bool() {
            let mut dpi_x = 96u32;
            let mut dpi_y = 96u32;
            let _ = GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
            let w = info.rcMonitor.right - info.rcMonitor.left;
            let h = info.rcMonitor.bottom - info.rcMonitor.top;
            let is_primary = (info.dwFlags & MONITORINFOF_PRIMARY) != 0;
            let idx = list.len() + 1;
            let label = format!(
                "Ekran {}{} ({}×{})",
                idx,
                if is_primary { " · Ana" } else { "" },
                w,
                h
            );
            list.push(MonitorInfo {
                index: idx,
                label,
                left: info.rcMonitor.left,
                top: info.rcMonitor.top,
                width: w,
                height: h,
                is_primary,
                dpi: dpi_x,
            });
        }
        BOOL(1)
    }

    let mut list: Vec<MonitorInfo> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(callback),
            LPARAM(&mut list as *mut _ as isize),
        );
    }
    if list.is_empty() {
        let vr = virtual_screen_rect();
        list.push(MonitorInfo {
            index: 1,
            label: format!("Ekran 1 ({}×{})", vr.width, vr.height),
            left: vr.left,
            top: vr.top,
            width: vr.width,
            height: vr.height,
            is_primary: true,
            dpi: 96,
        });
    }
    list
}

/// Captures a desktop rectangle (supports negative virtual screen coordinates).
pub fn capture_rect(left: i32, top: i32, width: i32, height: i32) -> Result<BgraImage, ImagingError> {
    if width <= 0 || height <= 0 {
        return Err(ImagingError::Process("Geçersiz yakalama boyutu.".into()));
    }
    let w = width as u32;
    let h = height as u32;
    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return Err(ImagingError::Process("Ekran DC alınamadı.".into()));
        }
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        if mem_dc.is_invalid() {
            let _ = ReleaseDC(None, screen_dc);
            return Err(ImagingError::Process("Bellek DC oluşturulamadı.".into()));
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let hbmp = CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0);
        let result = match hbmp {
            Ok(bmp) if !bits.is_null() => {
                let old = SelectObject(mem_dc, HGDIOBJ(bmp.0));
                let blt_ok = BitBlt(
                    mem_dc,
                    0,
                    0,
                    width,
                    height,
                    Some(screen_dc),
                    left,
                    top,
                    SRCCOPY | CAPTUREBLT,
                );
                let byte_len = (w as usize) * (h as usize) * 4;
                let out = if blt_ok.is_ok() {
                    let mut data = vec![0u8; byte_len];
                    std::ptr::copy_nonoverlapping(bits as *const u8, data.as_mut_ptr(), byte_len);
                    for px in data.chunks_exact_mut(4) {
                        px[3] = 255;
                    }
                    Ok(BgraImage { width: w, height: h, data })
                } else {
                    Err(ImagingError::Process("BitBlt başarısız oldu.".into()))
                };
                SelectObject(mem_dc, old);
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                out
            }
            Ok(bmp) => {
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                Err(ImagingError::Process("DIB bellek adresi alınamadı.".into()))
            }
            Err(e) => Err(ImagingError::Windows(e)),
        };

        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);
        result
    }
}

pub fn capture_virtual_screen() -> Result<(BgraImage, VirtualRect), ImagingError> {
    let vr = virtual_screen_rect();
    let img = capture_rect(vr.left, vr.top, vr.width, vr.height)?;
    Ok((img, vr))
}

fn is_window_cloaked(hwnd: HWND) -> bool {
    let mut cloaked: u32 = 0;
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut _,
            size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
    }
}

pub fn extended_frame_bounds(hwnd: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    unsafe {
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut r as *mut RECT as *mut _,
            size_of::<RECT>() as u32,
        )
        .is_ok()
            && r.right > r.left
            && r.bottom > r.top
        {
            return Some(r);
        }
        if GetWindowRect(hwnd, &mut r).is_ok() && r.right > r.left && r.bottom > r.top {
            return Some(r);
        }
    }
    None
}

pub fn list_open_windows(exclude_hwnd: isize) -> Vec<WindowInfo> {
    struct Ctx {
        exclude: isize,
        out: Vec<WindowInfo>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut Ctx);
        if hwnd.0 as isize == ctx.exclude {
            return BOOL(1);
        }
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return BOOL(1);
        }
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
            return BOOL(1);
        }
        if is_window_cloaked(hwnd) {
            return BOOL(1);
        }
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return BOOL(1);
        }
        let mut buf = vec![0u16; (len + 1) as usize];
        let got = GetWindowTextW(hwnd, &mut buf);
        if got <= 0 {
            return BOOL(1);
        }
        let title = String::from_utf16_lossy(&buf[..got as usize]).trim().to_string();
        if title.is_empty() || title == "Program Manager" {
            return BOOL(1);
        }
        if let Some(r) = extended_frame_bounds(hwnd) {
            if (r.right - r.left) >= 40 && (r.bottom - r.top) >= 40 {
                ctx.out.push(WindowInfo {
                    hwnd: hwnd.0 as isize,
                    title,
                    rect: (r.left, r.top, r.right, r.bottom),
                });
            }
        }
        BOOL(1)
    }

    let mut ctx = Ctx { exclude: exclude_hwnd, out: Vec::new() };
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut _ as isize));
    }
    ctx.out
}

pub fn foreground_window_hwnd() -> isize {
    unsafe { GetForegroundWindow().0 as isize }
}

/// Captures a window via PrintWindow(PW_RENDERFULLCONTENT), falling back to screen BitBlt.
pub fn capture_window(hwnd_raw: isize) -> Result<BgraImage, ImagingError> {
    let hwnd = HWND(hwnd_raw as *mut _);
    let ext = extended_frame_bounds(hwnd)
        .ok_or_else(|| ImagingError::Process("Hedef pencere sınırları okunamadı.".into()))?;
    let mut wr = RECT::default();
    let _ = unsafe { GetWindowRect(hwnd, &mut wr) };

    let full_w = (wr.right - wr.left).max(ext.right - ext.left);
    let full_h = (wr.bottom - wr.top).max(ext.bottom - ext.top);
    if full_w <= 0 || full_h <= 0 {
        return Err(ImagingError::Process("Geçersiz pencere boyutu.".into()));
    }

    let printed = unsafe {
        let screen_dc = GetDC(None);
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: full_w,
                biHeight: -full_h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let res = match CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(bmp) if !bits.is_null() => {
                let old = SelectObject(mem_dc, HGDIOBJ(bmp.0));
                // PW_RENDERFULLCONTENT = 2
                let ok = PrintWindow(hwnd, mem_dc, PRINT_WINDOW_FLAGS(2)).as_bool();
                let out = if ok {
                    let len = (full_w as usize) * (full_h as usize) * 4;
                    let mut data = vec![0u8; len];
                    std::ptr::copy_nonoverlapping(bits as *const u8, data.as_mut_ptr(), len);
                    let has_pixels = data.iter().any(|&b| b != 0);
                    if has_pixels {
                        for px in data.chunks_exact_mut(4) {
                            px[3] = 255;
                        }
                        Some(BgraImage { width: full_w as u32, height: full_h as u32, data })
                    } else {
                        None
                    }
                } else {
                    None
                };
                SelectObject(mem_dc, old);
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                out
            }
            Ok(bmp) => {
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                None
            }
            Err(_) => None,
        };
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);
        res
    };

    if let Some(img) = printed {
        // Crop away invisible DWM shadow border if GetWindowRect > extended bounds
        let dx = (ext.left - wr.left).max(0) as u32;
        let dy = (ext.top - wr.top).max(0) as u32;
        let cw = (ext.right - ext.left).max(1) as u32;
        let ch = (ext.bottom - ext.top).max(1) as u32;
        if dx > 0 || dy > 0 || cw < img.width || ch < img.height {
            if let Ok(cropped) = img.crop(dx, dy, cw, ch) {
                return Ok(cropped);
            }
        }
        return Ok(img);
    }

    capture_rect(ext.left, ext.top, ext.right - ext.left, ext.bottom - ext.top)
}

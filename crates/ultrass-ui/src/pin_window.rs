//! Frameless always-on-top floating Pin Image window: drag to move, wheel zoom, Ctrl+wheel opacity, right-click menu.

use std::cell::RefCell;
use std::collections::HashMap;
use std::mem::size_of;
use std::sync::Once;
use ultrass_imaging::superres::{cf_dib_byte_len, write_bgra_to_cf_dib};
use ultrass_imaging::BgraImage;
use ultrass_platform::clipboard::copy_dib_with;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, ReleaseCapture, VK_CONTROL};
use windows::Win32::UI::WindowsAndMessaging::*;

static REGISTER_PIN_CLASS: Once = Once::new();
const PIN_CLASS: PCWSTR = w!("UltraSS_PinImage");

struct PinState {
    image: BgraImage,
    zoom: f32,
    alpha: u8,
}

thread_local! {
    static PIN_MAP: RefCell<HashMap<isize, PinState>> = RefCell::new(HashMap::new());
}

fn ensure_pin_class() {
    REGISTER_PIN_CLASS.call_once(|| unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let cursor = LoadCursorW(None, IDC_SIZEALL).unwrap_or_default();
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(pin_wndproc),
            hInstance: hinst.into(),
            hCursor: cursor,
            lpszClassName: PIN_CLASS,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
    });
}

unsafe extern "system" fn pin_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let key = hwnd.0 as isize;
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            PIN_MAP.with_borrow(|map| {
                if let Some(st) = map.get(&key) {
                    let mut rc = windows::Win32::Foundation::RECT::default();
                    let _ = GetClientRect(hwnd, &mut rc);
                    let dw = (rc.right - rc.left).max(1);
                    let dh = (rc.bottom - rc.top).max(1);
                    let bmi = BITMAPINFO {
                        bmiHeader: BITMAPINFOHEADER {
                            biSize: size_of::<BITMAPINFOHEADER>() as u32,
                            biWidth: st.image.width as i32,
                            biHeight: -(st.image.height as i32),
                            biPlanes: 1,
                            biBitCount: 32,
                            biCompression: BI_RGB.0,
                            ..Default::default()
                        },
                        ..Default::default()
                    };
                    let _ = SetStretchBltMode(hdc, HALFTONE);
                    let _ = StretchDIBits(
                        hdc,
                        0,
                        0,
                        dw,
                        dh,
                        0,
                        0,
                        st.image.width as i32,
                        st.image.height as i32,
                        Some(st.image.data.as_ptr() as *const _),
                        &bmi,
                        DIB_RGB_COLORS,
                        SRCCOPY,
                    );
                }
            });
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let _ = ReleaseCapture();
            SendMessageW(hwnd, WM_NCLBUTTONDOWN, Some(WPARAM(HTCAPTION as usize)), Some(LPARAM(0)));
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as f32;
            let ctrl = (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
            PIN_MAP.with_borrow_mut(|map| {
                if let Some(st) = map.get_mut(&key) {
                    if ctrl {
                        let next = (st.alpha as i32 + if delta > 0.0 { 20 } else { -20 }).clamp(75, 255) as u8;
                        st.alpha = next;
                        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), st.alpha, LWA_ALPHA);
                    } else {
                        let factor = if delta > 0.0 { 1.12 } else { 1.0 / 1.12 };
                        st.zoom = (st.zoom * factor).clamp(0.2, 4.0);
                        let nw = ((st.image.width as f32 * st.zoom).round() as i32).max(48);
                        let nh = ((st.image.height as f32 * st.zoom).round() as i32).max(48);
                        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, nw, nh, SWP_NOMOVE | SWP_NOACTIVATE);
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            });
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            if let Ok(menu) = CreatePopupMenu() {
                let _ = AppendMenuW(menu, MF_STRING, 1, &HSTRING::from("Panoya Kopyala"));
                let _ = AppendMenuW(menu, MF_STRING, 2, &HSTRING::from("Kapat"));
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let _ = SetForegroundWindow(hwnd);
                let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, Some(0), hwnd, None);
                let _ = DestroyMenu(menu);
                match cmd.0 {
                    1 => {
                        PIN_MAP.with_borrow(|map| {
                            if let Some(st) = map.get(&key) {
                                let len = cf_dib_byte_len(st.image.width, st.image.height);
                                let _ = copy_dib_with(len, |dst| write_bgra_to_cf_dib(&st.image, dst));
                            }
                        });
                    }
                    2 => {
                        let _ = DestroyWindow(hwnd);
                    }
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 as u32 == 0x1B {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            PIN_MAP.with_borrow_mut(|map| {
                map.remove(&key);
            });
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

pub fn open_pin_window(image: BgraImage) -> Option<HWND> {
    ensure_pin_class();
    unsafe {
        let sw = GetSystemMetrics(SM_CXSCREEN).max(640) as f32;
        let sh = GetSystemMetrics(SM_CYSCREEN).max(480) as f32;
        let mut zoom = 1.0f32;
        if image.width as f32 > sw * 0.55 || image.height as f32 > sh * 0.55 {
            zoom = ((sw * 0.55) / image.width as f32).min((sh * 0.55) / image.height as f32);
        }
        let nw = ((image.width as f32 * zoom).round() as i32).max(64);
        let nh = ((image.height as f32 * zoom).round() as i32).max(64);
        let hinst = GetModuleHandleW(None).ok()?;
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
            PIN_CLASS,
            w!("UltraSS Sabit Görsel"),
            WS_POPUP | WS_BORDER | WS_VISIBLE,
            100,
            100,
            nw,
            nh,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .ok()?;
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
        PIN_MAP.with_borrow_mut(|map| {
            map.insert(hwnd.0 as isize, PinState { image, zoom, alpha: 255 });
        });
        let _ = InvalidateRect(Some(hwnd), None, false);
        Some(hwnd)
    }
}

pub fn has_open_pin_windows() -> bool {
    PIN_MAP.with_borrow(|map| !map.is_empty())
}

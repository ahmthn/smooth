//! Full virtual-screen opaque Color Picker overlay with 15x15 10x pixel loupe and HEX/RGB pill.

use smooth_shapes::color::Palette;
use std::cell::RefCell;
use std::mem::size_of;
use std::sync::Once;
use ultrass_imaging::capture::VirtualRect;
use ultrass_imaging::BgraImage;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::*;

static REGISTER_PICK_CLASS: Once = Once::new();
const PICK_CLASS: PCWSTR = w!("UltraSS_ColorPicker");

struct PickState {
    frozen: BgraImage,
    palette: Palette,
    cursor: (i32, i32),
    picked: Option<(String, (u8, u8, u8))>,
}

thread_local! {
    static ACTIVE_PICK: RefCell<Option<PickState>> = const { RefCell::new(None) };
}

fn ensure_pick_class() {
    REGISTER_PICK_CLASS.call_once(|| unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let cursor = LoadCursorW(None, IDC_CROSS).unwrap_or_default();
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(pick_wndproc),
            hInstance: hinst.into(),
            hCursor: cursor,
            lpszClassName: PICK_CLASS,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
    });
}

fn pixel_rgb(img: &BgraImage, x: i32, y: i32) -> (u8, u8, u8) {
    let px = x.clamp(0, img.width as i32 - 1) as usize;
    let py = y.clamp(0, img.height as i32 - 1) as usize;
    let o = (py * img.width as usize + px) * 4;
    (img.data[o + 2], img.data[o + 1], img.data[o])
}

fn paint_picker(hwnd: HWND, st: &PickState) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        let w = st.frozen.width as i32;
        let h = st.frozen.height as i32;

        let mem_dc = CreateCompatibleDC(Some(hdc));
        let mem_bmp = CreateCompatibleBitmap(hdc, w, h);
        let old_bmp = SelectObject(mem_dc, HGDIOBJ(mem_bmp.0));

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let _ = StretchDIBits(
            mem_dc,
            0,
            0,
            w,
            h,
            0,
            0,
            w,
            h,
            Some(st.frozen.data.as_ptr() as *const _),
            &bmi,
            DIB_RGB_COLORS,
            SRCCOPY,
        );

        let (cx, cy) = st.cursor;
        let (r, g, b) = pixel_rgb(&st.frozen, cx, cy);
        let hex = format!("#{r:02X}{g:02X}{b:02X}");

        let patch = 15i32;
        let loupe = 150i32;
        let card_h = 52i32;
        let lx = if cx + loupe + 30 < w {
            cx + 24
        } else {
            cx - loupe - 24
        }
        .clamp(8, w - loupe - 8);
        let ly = if cy + loupe + card_h + 30 < h {
            cy + 24
        } else {
            cy - loupe - card_h - 24
        }
        .clamp(8, h - loupe - card_h - 8);

        let sx = (cx - patch / 2).clamp(0, (w - patch).max(0));
        let sy = (cy - patch / 2).clamp(0, (h - patch).max(0));
        let _ = SetStretchBltMode(mem_dc, COLORONCOLOR);
        let _ = StretchDIBits(
            mem_dc,
            lx,
            ly,
            loupe,
            loupe,
            sx,
            h - (sy + patch),
            patch,
            patch,
            Some(st.frozen.data.as_ptr() as *const _),
            &bmi,
            DIB_RGB_COLORS,
            SRCCOPY,
        );

        let bg_cr = COLORREF(
            ((st.palette.solid.r * 255.0) as u32)
                | (((st.palette.solid.g * 255.0) as u32) << 8)
                | (((st.palette.solid.b * 255.0) as u32) << 16),
        );
        let acc_cr = COLORREF(
            ((st.palette.accent.r * 255.0) as u32)
                | (((st.palette.accent.g * 255.0) as u32) << 8)
                | (((st.palette.accent.b * 255.0) as u32) << 16),
        );
        let txt_cr = COLORREF(
            ((st.palette.text.r * 255.0) as u32)
                | (((st.palette.text.g * 255.0) as u32) << 8)
                | (((st.palette.text.b * 255.0) as u32) << 16),
        );

        // Loupe border + center pixel box
        let pen = CreatePen(PS_SOLID, 2, acc_cr);
        let op = SelectObject(mem_dc, HGDIOBJ(pen.0));
        let ob = SelectObject(mem_dc, GetStockObject(NULL_BRUSH));
        let _ = Rectangle(mem_dc, lx, ly, lx + loupe, ly + loupe);
        let cell = loupe / patch;
        let mid_x = lx + (patch / 2) * cell;
        let mid_y = ly + (patch / 2) * cell;
        let _ = Rectangle(mem_dc, mid_x, mid_y, mid_x + cell, mid_y + cell);
        SelectObject(mem_dc, ob);
        SelectObject(mem_dc, op);
        let _ = DeleteObject(HGDIOBJ(pen.0));

        // Info pill below loupe
        let info_br = CreateSolidBrush(bg_cr);
        let info_pen = CreatePen(PS_SOLID, 1, acc_cr);
        let op2 = SelectObject(mem_dc, HGDIOBJ(info_pen.0));
        let ob2 = SelectObject(mem_dc, HGDIOBJ(info_br.0));
        let _ = RoundRect(
            mem_dc,
            lx,
            ly + loupe + 4,
            lx + loupe,
            ly + loupe + card_h,
            12,
            12,
        );
        SelectObject(mem_dc, ob2);
        SelectObject(mem_dc, op2);
        let _ = DeleteObject(HGDIOBJ(info_br.0));
        let _ = DeleteObject(HGDIOBJ(info_pen.0));

        // Live color swatch
        let sw_br = CreateSolidBrush(COLORREF(
            (r as u32) | ((g as u32) << 8) | ((b as u32) << 16),
        ));
        let sw_rc = RECT {
            left: lx + 10,
            top: ly + loupe + 14,
            right: lx + 38,
            bottom: ly + loupe + 42,
        };
        FillRect(mem_dc, &sw_rc, sw_br);
        let _ = DeleteObject(HGDIOBJ(sw_br.0));

        SetBkMode(mem_dc, TRANSPARENT);
        SetTextColor(mem_dc, txt_cr);
        let mut hex_w: Vec<u16> = hex.encode_utf16().collect();
        let mut r1 = RECT {
            left: lx + 46,
            top: ly + loupe + 10,
            right: lx + loupe - 6,
            bottom: ly + loupe + 28,
        };
        DrawTextW(
            mem_dc,
            &mut hex_w,
            &mut r1,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );

        let rgb_str = format!("{r}, {g}, {b}");
        let mut rgb_w: Vec<u16> = rgb_str.encode_utf16().collect();
        let mut r2 = RECT {
            left: lx + 46,
            top: ly + loupe + 28,
            right: lx + loupe - 6,
            bottom: ly + loupe + 46,
        };
        DrawTextW(
            mem_dc,
            &mut rgb_w,
            &mut r2,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );

        let _ = BitBlt(hdc, 0, 0, w, h, Some(mem_dc), 0, 0, SRCCOPY);
        SelectObject(mem_dc, old_bmp);
        let _ = DeleteObject(HGDIOBJ(mem_bmp.0));
        let _ = DeleteDC(mem_dc);
        let _ = EndPaint(hwnd, &ps);
    }
}

unsafe extern "system" fn pick_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let x = (lparam.0 & 0xFFFF) as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            ACTIVE_PICK.with_borrow(|slot| {
                if let Some(st) = slot.as_ref() {
                    paint_picker(hwnd, st);
                }
            });
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            ACTIVE_PICK.with_borrow_mut(|slot| {
                if let Some(st) = slot.as_mut() {
                    st.cursor = (x, y);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            ACTIVE_PICK.with_borrow_mut(|slot| {
                if let Some(st) = slot.as_mut() {
                    let (r, g, b) = pixel_rgb(&st.frozen, x, y);
                    let hex = format!("#{r:02X}{g:02X}{b:02X}");
                    st.picked = Some((hex, (r, g, b)));
                }
            });
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_RBUTTONDOWN | WM_RBUTTONUP => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 as u32 == 0x1B {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

pub fn run_color_picker(
    frozen: BgraImage,
    v_rect: VirtualRect,
    palette: Palette,
) -> Option<(String, (u8, u8, u8))> {
    ensure_pick_class();
    ACTIVE_PICK.with_borrow_mut(|slot| {
        *slot = Some(PickState {
            frozen,
            palette,
            cursor: (v_rect.width / 2, v_rect.height / 2),
            picked: None,
        });
    });

    let hwnd = unsafe {
        let hinst = GetModuleHandleW(None).ok()?;
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            PICK_CLASS,
            w!("UltraSS Renk Seçici"),
            WS_POPUP | WS_VISIBLE,
            v_rect.left,
            v_rect.top,
            v_rect.width,
            v_rect.height,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .ok()?
    };

    unsafe {
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
        let mut msg = MSG::default();
        while IsWindow(Some(hwnd)).as_bool() && GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    ACTIVE_PICK.with_borrow_mut(|slot| slot.take().and_then(|s| s.picked))
}

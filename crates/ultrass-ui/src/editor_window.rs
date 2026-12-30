//! Smooth-styled Annotation Editor Window backed by `EditHistory` (arrow, rect, freehand,
//! highlight, black mask, mosaic, text via native Win32 Unicode EDIT, crop, undo/redo/reset).

use smooth_shapes::color::Palette;
use std::cell::RefCell;
use std::mem::size_of;
use std::sync::Once;
use ultrass_imaging::editor_model::{Edit, EditHistory, EditTool};
use ultrass_imaging::superres::{cf_dib_byte_len, write_bgra_to_cf_dib};
use ultrass_imaging::BgraImage;
use ultrass_platform::clipboard::copy_dib_with;
use ultrass_platform::icons::{apply_window_icon, load_app_icons};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL,
};
use windows::Win32::UI::WindowsAndMessaging::*;

static REGISTER_ED_CLASS: Once = Once::new();
const ED_CLASS: PCWSTR = w!("UltraSS_AnnotationEditor");
const ROW_H: i32 = 42;

const SWATCHES: &[[u8; 4]] = &[
    [0x44, 0x44, 0xEF, 255], // Red
    [0x15, 0xCC, 0xFA, 255], // Yellow
    [0x5E, 0xC5, 0x22, 255], // Green
    [0xF6, 0x82, 0x3B, 255], // Blue
    [0xFF, 0xFF, 0xFF, 255], // White
    [0x00, 0x00, 0x00, 255], // Black
];

#[derive(Clone, Copy)]
enum EdAction {
    Tool(EditTool),
    Color(usize),
    Undo,
    Redo,
    Reset,
    Copy,
    Done,
}

struct EdBtn {
    rect: RECT,
    label: &'static str,
    action: EdAction,
}

struct EditorState {
    history: EditHistory,
    palette: Palette,
    tool: EditTool,
    color_idx: usize,
    stroke_w: i32,
    dragging: bool,
    points: Vec<(i32, i32)>,
    canvas_rect: RECT,
    scale: f32,
    buttons: Vec<EdBtn>,
    toolbar_h: i32,
    copying: Option<crate::jobs::Job<()>>,
    copy_label: Option<&'static str>,
    text_edit: Option<(HWND, (i32, i32))>,
    saved_output: Option<BgraImage>,
}

thread_local! {
    static ACTIVE_ED: RefCell<Option<EditorState>> = const { RefCell::new(None) };
}

fn ensure_ed_class() {
    REGISTER_ED_CLASS.call_once(|| unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        let (big, small) = load_app_icons();
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(ed_wndproc),
            hInstance: hinst.into(),
            hIcon: big,
            hIconSm: small,
            hCursor: cursor,
            lpszClassName: ED_CLASS,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
    });
}

fn colorref_s(c: smooth_shapes::color::Color) -> COLORREF {
    let r = (c.r.clamp(0.0, 1.0) * 255.0).round() as u32;
    let g = (c.g.clamp(0.0, 1.0) * 255.0).round() as u32;
    let b = (c.b.clamp(0.0, 1.0) * 255.0).round() as u32;
    COLORREF(r | (g << 8) | (b << 16))
}

fn build_ed_buttons(win_w: i32) -> (Vec<EdBtn>, i32) {
    let mut y = 10;
    let mut btns = Vec::new();
    let mut x = 12;
    let items: &[(&str, i32, EdAction)] = &[
        ("Ok", 40, EdAction::Tool(EditTool::Arrow)),
        ("Kutu", 48, EdAction::Tool(EditTool::Rect)),
        ("Çiz", 42, EdAction::Tool(EditTool::Freehand)),
        ("Vurgu", 54, EdAction::Tool(EditTool::Highlight)),
        ("Maske", 56, EdAction::Tool(EditTool::Mask)),
        ("Mozaik", 58, EdAction::Tool(EditTool::Mosaic)),
        ("Yazı", 46, EdAction::Tool(EditTool::Text)),
        ("Kırp", 46, EdAction::Tool(EditTool::Crop)),
    ];
    for &(lbl, w, act) in items {
        if x + w > win_w - 12 {
            x = 12;
            y += ROW_H;
        }
        btns.push(EdBtn {
            rect: RECT {
                left: x,
                top: y,
                right: x + w,
                bottom: y + 30,
            },
            label: lbl,
            action: act,
        });
        x += w + 5;
    }
    x += 8;
    if win_w < 940 {
        x = 12;
        y += ROW_H;
    }
    for i in 0..SWATCHES.len() {
        btns.push(EdBtn {
            rect: RECT {
                left: x,
                top: y + 4,
                right: x + 22,
                bottom: y + 26,
            },
            label: "",
            action: EdAction::Color(i),
        });
        x += 26;
    }
    // Right-aligned controls
    let mut rx = win_w - 12;
    let actions = [
        ("Tamam", 68, EdAction::Done),
        ("Kopyala", 68, EdAction::Copy),
        ("Sıfırla", 58, EdAction::Reset),
        ("Yinele", 56, EdAction::Redo),
        ("Geri", 48, EdAction::Undo),
    ];
    let group_w = actions.iter().map(|(_, w, _)| w + 6).sum::<i32>() - 6;
    if rx - group_w < x {
        y += ROW_H;
    }
    for (lbl, w, act) in actions {
        if rx - w < 12 {
            rx = win_w - 12;
            y += ROW_H;
        }
        rx -= w;
        btns.push(EdBtn {
            rect: RECT {
                left: rx,
                top: y,
                right: rx + w,
                bottom: y + 30,
            },
            label: lbl,
            action: act,
        });
        rx -= 6;
    }
    (btns, y + 42)
}

fn screen_to_img(st: &EditorState, x: i32, y: i32) -> (i32, i32) {
    let ix = ((x - st.canvas_rect.left) as f32 / st.scale).round() as i32;
    let iy = ((y - st.canvas_rect.top) as f32 / st.scale).round() as i32;
    (
        ix.clamp(0, st.history.image.width as i32 - 1),
        iy.clamp(0, st.history.image.height as i32 - 1),
    )
}

fn commit_inline_text(st: &mut EditorState) {
    if let Some((eh, pos)) = st.text_edit.take() {
        unsafe {
            let len = GetWindowTextLengthW(eh);
            if len > 0 {
                let mut buf = vec![0u16; (len + 1) as usize];
                let got = GetWindowTextW(eh, &mut buf);
                let txt = String::from_utf16_lossy(&buf[..got.max(0) as usize])
                    .trim()
                    .to_string();
                if !txt.is_empty() {
                    let font_px =
                        ((st.history.image.width.min(st.history.image.height) / 22) as i32).max(20);
                    st.history.commit(Edit {
                        tool: EditTool::Text,
                        points: vec![pos],
                        color: SWATCHES[st.color_idx],
                        width: font_px,
                        text: txt,
                    });
                }
            }
            let _ = DestroyWindow(eh);
        }
    }
}

fn paint_editor(hwnd: HWND, st: &mut EditorState) {
    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let cw = (rc.right - rc.left).max(1);
        let ch = (rc.bottom - rc.top).max(1);
        (st.buttons, st.toolbar_h) = build_ed_buttons(cw);

        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        let mem_dc = CreateCompatibleDC(Some(hdc));
        let mem_bmp = CreateCompatibleBitmap(hdc, cw, ch);
        let old_bmp = SelectObject(mem_dc, HGDIOBJ(mem_bmp.0));

        let bg_cr = colorref_s(st.palette.solid);
        let acc_cr = colorref_s(st.palette.accent);
        let on_acc_cr = colorref_s(st.palette.on_accent);
        let txt_cr = colorref_s(st.palette.text);

        let bg_br = CreateSolidBrush(bg_cr);
        FillRect(mem_dc, &rc, bg_br);
        let _ = DeleteObject(HGDIOBJ(bg_br.0));

        // Toolbar buttons
        let mut face = [0u16; 32];
        for (i, u) in "Segoe UI".encode_utf16().enumerate() {
            face[i] = u;
        }
        let lf = LOGFONTW {
            lfHeight: -13,
            lfWeight: FW_SEMIBOLD.0 as i32,
            lfFaceName: face,
            ..Default::default()
        };
        let font = CreateFontIndirectW(&lf);
        let old_font = SelectObject(mem_dc, HGDIOBJ(font.0));
        SetBkMode(mem_dc, TRANSPARENT);

        for b in &st.buttons {
            match b.action {
                EdAction::Color(idx) => {
                    let c = SWATCHES[idx];
                    let cr = COLORREF((c[2] as u32) | ((c[1] as u32) << 8) | ((c[0] as u32) << 16));
                    let br = CreateSolidBrush(cr);
                    let pen = CreatePen(
                        PS_SOLID,
                        if idx == st.color_idx { 2 } else { 1 },
                        if idx == st.color_idx { acc_cr } else { txt_cr },
                    );
                    let op = SelectObject(mem_dc, HGDIOBJ(pen.0));
                    let ob = SelectObject(mem_dc, HGDIOBJ(br.0));
                    let _ = Ellipse(mem_dc, b.rect.left, b.rect.top, b.rect.right, b.rect.bottom);
                    SelectObject(mem_dc, ob);
                    SelectObject(mem_dc, op);
                    let _ = DeleteObject(HGDIOBJ(br.0));
                    let _ = DeleteObject(HGDIOBJ(pen.0));
                }
                _ => {
                    let active = matches!(b.action, EdAction::Tool(t) if t == st.tool)
                        || matches!(b.action, EdAction::Done);
                    let fill_cr = if active {
                        acc_cr
                    } else {
                        colorref_s(st.palette.solid.mix(st.palette.text, 0.12))
                    };
                    let br = CreateSolidBrush(fill_cr);
                    let pen = CreatePen(PS_NULL, 0, COLORREF(0));
                    let op = SelectObject(mem_dc, HGDIOBJ(pen.0));
                    let ob = SelectObject(mem_dc, HGDIOBJ(br.0));
                    let _ = RoundRect(
                        mem_dc,
                        b.rect.left,
                        b.rect.top,
                        b.rect.right,
                        b.rect.bottom,
                        12,
                        12,
                    );
                    SelectObject(mem_dc, ob);
                    SelectObject(mem_dc, op);
                    let _ = DeleteObject(HGDIOBJ(br.0));
                    let _ = DeleteObject(HGDIOBJ(pen.0));
                    SetTextColor(mem_dc, if active { on_acc_cr } else { txt_cr });
                    let mut tr = b.rect;
                    let label = if matches!(b.action, EdAction::Copy) {
                        st.copy_label.unwrap_or(b.label)
                    } else {
                        b.label
                    };
                    let mut wide: Vec<u16> = label.encode_utf16().collect();
                    DrawTextW(
                        mem_dc,
                        &mut wide,
                        &mut tr,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                    );
                }
            }
        }
        SelectObject(mem_dc, old_font);
        let _ = DeleteObject(HGDIOBJ(font.0));

        // Compute centered canvas rect for image
        let avail_w = (cw - 24).max(1) as f32;
        let avail_h = (ch - st.toolbar_h - 16).max(1) as f32;
        let iw = st.history.image.width.max(1) as f32;
        let ih = st.history.image.height.max(1) as f32;
        st.scale = (avail_w / iw).min(avail_h / ih).min(1.0);
        let dw = (iw * st.scale).round() as i32;
        let dh = (ih * st.scale).round() as i32;
        let ox = (cw - dw) / 2;
        let oy = st.toolbar_h + ((ch - st.toolbar_h - dh) / 2).max(4);
        st.canvas_rect = RECT {
            left: ox,
            top: oy,
            right: ox + dw,
            bottom: oy + dh,
        };

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: st.history.image.width as i32,
                biHeight: -(st.history.image.height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let _ = SetStretchBltMode(mem_dc, HALFTONE);
        let _ = StretchDIBits(
            mem_dc,
            ox,
            oy,
            dw,
            dh,
            0,
            0,
            st.history.image.width as i32,
            st.history.image.height as i32,
            Some(st.history.image.data.as_ptr() as *const _),
            &bmi,
            DIB_RGB_COLORS,
            SRCCOPY,
        );

        // Live drag preview
        if st.dragging && st.points.len() >= 2 {
            let p0 = st.points[0];
            let p1 = *st.points.last().unwrap();
            let sx0 = ox + (p0.0 as f32 * st.scale).round() as i32;
            let sy0 = oy + (p0.1 as f32 * st.scale).round() as i32;
            let sx1 = ox + (p1.0 as f32 * st.scale).round() as i32;
            let sy1 = oy + (p1.1 as f32 * st.scale).round() as i32;
            let pen = CreatePen(PS_SOLID, 2, acc_cr);
            let op = SelectObject(mem_dc, HGDIOBJ(pen.0));
            let ob = SelectObject(mem_dc, GetStockObject(NULL_BRUSH));
            match st.tool {
                EditTool::Arrow => {
                    let _ = MoveToEx(mem_dc, sx0, sy0, None);
                    let _ = LineTo(mem_dc, sx1, sy1);
                }
                EditTool::Freehand | EditTool::Highlight => {
                    for seg in st.points.windows(2) {
                        let ax = ox + (seg[0].0 as f32 * st.scale).round() as i32;
                        let ay = oy + (seg[0].1 as f32 * st.scale).round() as i32;
                        let bx = ox + (seg[1].0 as f32 * st.scale).round() as i32;
                        let by = oy + (seg[1].1 as f32 * st.scale).round() as i32;
                        let _ = MoveToEx(mem_dc, ax, ay, None);
                        let _ = LineTo(mem_dc, bx, by);
                    }
                }
                _ => {
                    let _ = Rectangle(
                        mem_dc,
                        sx0.min(sx1),
                        sy0.min(sy1),
                        sx0.max(sx1),
                        sy0.max(sy1),
                    );
                }
            }
            SelectObject(mem_dc, ob);
            SelectObject(mem_dc, op);
            let _ = DeleteObject(HGDIOBJ(pen.0));
        }

        let _ = BitBlt(hdc, 0, 0, cw, ch, Some(mem_dc), 0, 0, SRCCOPY);
        SelectObject(mem_dc, old_bmp);
        let _ = DeleteObject(HGDIOBJ(mem_bmp.0));
        let _ = DeleteDC(mem_dc);
        let _ = EndPaint(hwnd, &ps);
    }
}

unsafe extern "system" fn ed_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let x = (lparam.0 & 0xFFFF) as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    match msg {
        WM_GETMINMAXINFO => {
            if lparam.0 != 0 {
                let info = &mut *(lparam.0 as *mut MINMAXINFO);
                info.ptMinTrackSize.x = 384;
                info.ptMinTrackSize.y = 340;
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == 1 => {
            ACTIVE_ED.with_borrow_mut(|slot| {
                let Some(st) = slot else { return };
                if let Some(job) = &st.copying {
                    if let Some(result) = job.poll() {
                        st.copy_label = Some(if result.is_ok() { "Panoda ✓" } else { "Hata" });
                        st.copying = None;
                        SetTimer(Some(hwnd), 1, 1400, None);
                    } else {
                        return;
                    }
                } else {
                    let _ = KillTimer(Some(hwnd), 1);
                    st.copy_label = None;
                }
                let _ = InvalidateRect(Some(hwnd), None, false);
            });
            LRESULT(0)
        }
        WM_SIZE => {
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            ACTIVE_ED.with_borrow_mut(|slot| {
                if let Some(st) = slot.as_mut() {
                    paint_editor(hwnd, st);
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let mut close = false;
            ACTIVE_ED.with_borrow_mut(|slot| {
                if let Some(st) = slot.as_mut() {
                    if y < st.toolbar_h {
                        commit_inline_text(st);
                        for b in &st.buttons {
                            if x >= b.rect.left
                                && x < b.rect.right
                                && y >= b.rect.top
                                && y < b.rect.bottom
                            {
                                match b.action {
                                    EdAction::Tool(t) => st.tool = t,
                                    EdAction::Color(i) => st.color_idx = i,
                                    EdAction::Undo => {
                                        st.history.undo();
                                    }
                                    EdAction::Redo => {
                                        st.history.redo();
                                    }
                                    EdAction::Reset => {
                                        st.history.commit(Edit {
                                            tool: EditTool::Reset,
                                            points: vec![],
                                            color: [0; 4],
                                            width: 1,
                                            text: String::new(),
                                        });
                                    }
                                    EdAction::Copy => {
                                        if st.copying.is_none() {
                                            let image = st.history.image.clone();
                                            st.copy_label = Some("…");
                                            st.copying = Some(crate::jobs::spawn(move || {
                                                let len = cf_dib_byte_len(image.width, image.height);
                                                copy_dib_with(len, |dst| write_bgra_to_cf_dib(&image, dst))
                                                    .map(|_| ())
                                                    .map_err(|e| e.to_string())
                                            }));
                                            SetTimer(Some(hwnd), 1, 80, None);
                                        }
                                    }
                                    EdAction::Done => {
                                        if st.copying.is_some() {
                                            return;
                                        }
                                        st.saved_output = Some(st.history.image.clone());
                                        close = true;
                                    }
                                }
                                let _ = InvalidateRect(Some(hwnd), None, false);
                                return;
                            }
                        }
                        return;
                    }

                    // Canvas click
                    if x >= st.canvas_rect.left
                        && x < st.canvas_rect.right
                        && y >= st.canvas_rect.top
                        && y < st.canvas_rect.bottom
                    {
                        commit_inline_text(st);
                        let pt = screen_to_img(st, x, y);
                        if st.tool == EditTool::Text {
                            if let Ok(hinst) = GetModuleHandleW(None) {
                                if let Ok(eh) = CreateWindowExW(
                                    WS_EX_CLIENTEDGE,
                                    w!("EDIT"),
                                    w!(""),
                                    WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                                    x,
                                    y,
                                    200,
                                    28,
                                    Some(hwnd),
                                    None,
                                    Some(hinst.into()),
                                    None,
                                ) {
                                    let _ = SetFocus(Some(eh));
                                    st.text_edit = Some((eh, pt));
                                }
                            }
                        } else {
                            st.dragging = true;
                            st.points = vec![pt, pt];
                            SetCapture(hwnd);
                        }
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            });
            if close {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            ACTIVE_ED.with_borrow_mut(|slot| {
                if let Some(st) = slot.as_mut() {
                    if st.dragging {
                        let pt = screen_to_img(st, x, y);
                        match st.tool {
                            EditTool::Freehand | EditTool::Highlight => st.points.push(pt),
                            _ => {
                                if st.points.len() >= 2 {
                                    st.points[1] = pt;
                                }
                            }
                        }
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            ACTIVE_ED.with_borrow_mut(|slot| {
                if let Some(st) = slot.as_mut() {
                    if st.dragging {
                        st.dragging = false;
                        let _ = ReleaseCapture();
                        if st.points.len() >= 2 {
                            let pts = std::mem::take(&mut st.points);
                            let w = ((st.history.image.width.min(st.history.image.height) / 160)
                                as i32)
                                .max(st.stroke_w);
                            st.history.commit(Edit {
                                tool: st.tool,
                                points: pts,
                                color: SWATCHES[st.color_idx],
                                width: w,
                                text: String::new(),
                            });
                        }
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            });
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u32;
            let ctrl = (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
            let mut close = false;
            ACTIVE_ED.with_borrow_mut(|slot| {
                if let Some(st) = slot.as_mut() {
                    if vk == 0x0D && st.text_edit.is_some() {
                        commit_inline_text(st);
                        let _ = InvalidateRect(Some(hwnd), None, false);
                        return;
                    }
                    if vk == 0x1B {
                        if let Some((eh, _)) = st.text_edit.take() {
                            let _ = DestroyWindow(eh);
                        } else {
                            close = true;
                        }
                    } else if ctrl && vk == b'Z' as u32 {
                        st.history.undo();
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    } else if ctrl && vk == b'Y' as u32 {
                        st.history.redo();
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            });
            if close {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

pub fn run_annotation_editor(image: BgraImage, palette: Palette) -> Result<Option<BgraImage>, String> {
    ensure_ed_class();
    let sw = unsafe { GetSystemMetrics(SM_CXSCREEN).max(800) };
    let sh = unsafe { GetSystemMetrics(SM_CYSCREEN).max(600) };
    let win_w = ((sw as f32 * 0.82) as i32).clamp(780, 1120);
    let win_h = ((sh as f32 * 0.80) as i32).clamp(520, 760);

    ACTIVE_ED.with_borrow_mut(|slot| {
        *slot = Some(EditorState {
            history: EditHistory::new(image),
            palette,
            tool: EditTool::Arrow,
            color_idx: 0,
            stroke_w: 4,
            dragging: false,
            points: Vec::new(),
            canvas_rect: RECT::default(),
            scale: 1.0,
            buttons: Vec::new(),
            toolbar_h: 0,
            copying: None,
            copy_label: None,
            text_edit: None,
            saved_output: None,
        });
    });

    let hwnd = match unsafe {
        GetModuleHandleW(None).and_then(|hinst| {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                ED_CLASS,
                w!("UltraSS — Görüntü Düzenleyici"),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                (sw - win_w) / 2,
                (sh - win_h) / 2,
                win_w,
                win_h,
                None,
                None,
                Some(hinst.into()),
                None,
            )
        })
    } {
        Ok(hwnd) => hwnd,
        Err(e) => {
            ACTIVE_ED.with_borrow_mut(|slot| *slot = None);
            return Err(e.to_string());
        }
    };
    apply_window_icon(hwnd);

    unsafe {
        let _ = SetForegroundWindow(hwnd);
        let mut msg = MSG::default();
        while IsWindow(Some(hwnd)).as_bool() {
            let ret = GetMessageW(&mut msg, None, 0, 0).0;
            if ret <= 0 {
                break;
            }
            let handled = if msg.message == WM_KEYDOWN
                && (msg.wParam.0 == 0x0D || msg.wParam.0 == 0x1B)
            {
                ACTIVE_ED.with_borrow_mut(|slot| {
                    let Some(st) = slot.as_mut() else {
                        return false;
                    };
                    let Some((eh, _)) = st.text_edit else {
                        return false;
                    };
                    if msg.hwnd != eh {
                        return false;
                    }
                    if msg.wParam.0 == 0x0D {
                        commit_inline_text(st);
                    } else if let Some((h, _)) = st.text_edit.take() {
                        let _ = DestroyWindow(h);
                    }
                    let _ = InvalidateRect(Some(hwnd), None, false);
                    true
                })
            } else {
                false
            };
            if !handled {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    Ok(ACTIVE_ED.with_borrow_mut(|slot| slot.take().and_then(|s| s.saved_output)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toolbar_fits_and_wraps_without_overlapping() {
        for width in 320..=1400 {
            let (buttons, h) = build_ed_buttons(width);
            assert_eq!(buttons.len(), 8 + SWATCHES.len() + 5);
            if width >= 940 {
                assert_eq!(h, 52, "width={width}");
            } else if width >= 510 {
                assert_eq!(h, 94, "width={width}");
            }
            for (i, b) in buttons.iter().enumerate() {
                let r = b.rect;
                assert!(r.left >= 0 && r.right <= width && r.bottom <= h);
                for other in &buttons[..i] {
                    let a = other.rect;
                    assert!(
                        a.right <= r.left
                            || a.left >= r.right
                            || a.bottom <= r.top
                            || a.top >= r.bottom,
                        "width={width}"
                    );
                }
            }
        }
    }
}

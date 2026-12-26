//! Windows 11 Snipping Tool style interactive OCR text-selection overlay (Smooth Glass).
//! - Renders the captured image with selectable word/line bounding boxes.
//! - Supports single-click word select, click-drag reading-order range select,
//!   empty-space marquee drag select, double-click line select, Ctrl+A, Ctrl+C, Esc.
//! - Never modifies the Windows clipboard until the user explicitly copies.

use crate::compositor::{window_scale, GlassSurface};
use crate::ocr_selection::{rect_contains, DragMode, OcrSelection};
use smooth_compose::{Align, Bitmap, Gfx, TextStyle};
use smooth_shapes::color::{Color, Palette};
use smooth_shapes::{rect, Rect};
use std::cell::RefCell;
use std::mem::size_of;
use std::rc::Rc;
use std::sync::Once;
use ultrass_imaging::ocr::OcrOutcome;
use ultrass_imaging::BgraImage;
use ultrass_platform::icons::{apply_window_icon, load_app_icons};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL,
};
use windows::Win32::UI::WindowsAndMessaging::*;

static REGISTER_OCR_CLASS: Once = Once::new();
const OCR_CLASS: PCWSTR = w!("UltraSS_SmoothOcrOverlay");

const TOP_BAR_H: f32 = 54.0;
const FOOTER_H: f32 = 28.0;
const PAD: f32 = 16.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OcrBtnAction {
    DragWindow,
    CopyAll,
    CopySelected,
    ClearSelection,
    Close,
}

struct OcrWinState {
    surface: GlassSurface,
    palette: Palette,
    bmp: Rc<Bitmap>,
    draw_rect: Rect,
    selection: OcrSelection,
    copying: Option<crate::jobs::Job<String>>,
    hover: Option<(f32, f32)>,
    hits: Vec<(Rect, OcrBtnAction)>,
    feedback: Option<String>,
    last_copied: Option<String>,
}

thread_local! {
    static ACTIVE_OCR: RefCell<Option<OcrWinState>> = const { RefCell::new(None) };
}

fn ensure_ocr_class() {
    REGISTER_OCR_CLASS.call_once(|| unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        let (big, small) = load_app_icons();
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(ocr_wndproc),
            hInstance: hinst.into(),
            hIcon: big,
            hIconSm: small,
            hCursor: cursor,
            lpszClassName: OCR_CLASS,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
    });
}

impl OcrWinState {
    fn copy_selected_or_all(&mut self, force_all: bool) {
        if self.copying.is_some() {
            return;
        }
        let text = self.selection.copy_content(force_all);
        if !text.is_empty() {
            self.copying = Some(crate::jobs::copy_text(text));
            self.feedback = Some("Kopyalanıyor…".into());
        }
    }

    fn paint(&mut self) {
        self.hits.clear();
        let pal = self.palette;
        let w = self.surface.logical_w;
        let h = self.surface.logical_h;
        let hover = self.hover;
        let hovered_word = self.selection.hovered_word;
        let draw_rect = self.draw_rect;
        let bmp = self.bmp.clone();
        let words = &self.selection.words;
        let selected = &self.selection.selected;
        let sel_count = self.selection.selected_count();
        let total_words = self.selection.words.len();
        let feedback = self.feedback.clone();
        let marquee = self.selection.marquee();
        let mut hits: Vec<(Rect, OcrBtnAction)> = Vec::new();

        let _ = self.surface.layer.paint(w, h, self.surface.scale, |p| {
            let is_hov = |r: Rect| hover.is_some_and(|(x, y)| rect_contains(r, x, y));

            // Top drag strip
            hits.push((rect(0.0, 0.0, w - 46.0, TOP_BAR_H), OcrBtnAction::DragWindow));

            // Header icon + title
            let icon_box = rect(16.0, 12.0, 30.0, 30.0);
            p.fill(icon_box, 9.0, pal.accent.alpha(if pal.dark { 0.22 } else { 0.16 }));
            p.icon('\u{E8D2}', icon_box, 15.0, pal.accent);

            p.text(
                "Metin yakala (OCR)",
                rect(54.0, 12.0, 180.0, 28.0),
                TextStyle { size: 15.0, weight: 700, align: Align::Left, color: pal.text, wrap: false },
            );

            // Top-right action pills (right to left)
            let cls_r = rect(w - 42.0, 13.0, 28.0, 28.0);
            hits.push((cls_r, OcrBtnAction::Close));
            if is_hov(cls_r) {
                p.fill(cls_r, 8.0, pal.bad.alpha(0.25));
            }
            p.icon('\u{E8BB}', cls_r, 11.0, pal.dim);

            let mut rx = cls_r.x - 10.0;

            let copy_all_w = 136.0;
            let copy_all_r = rect(rx - copy_all_w, 13.0, copy_all_w, 28.0);
            hits.push((copy_all_r, OcrBtnAction::CopyAll));
            let all_hov = is_hov(copy_all_r);
            let all_primary = sel_count == 0;
            p.fill(
                copy_all_r,
                14.0,
                if all_primary {
                    if all_hov { pal.accent.mix(Color::WHITE, 0.10) } else { pal.accent }
                } else if all_hov {
                    pal.raised
                } else {
                    pal.track
                },
            );
            if !all_primary {
                p.stroke(copy_all_r, 14.0, 1.0, pal.line);
            }
            p.text(
                "Tüm metni kopyala",
                copy_all_r,
                TextStyle {
                    size: 12.0,
                    weight: 600,
                    align: Align::Center,
                    color: if all_primary { pal.on_accent } else { pal.text },
                    wrap: false,
                },
            );
            rx = copy_all_r.x - 8.0;

            if sel_count > 0 {
                let sel_lbl = format!("Seçileni kopyala ({sel_count})");
                let sel_w = (p.measure(&sel_lbl, 12.0, 600) + 26.0).clamp(132.0, 200.0);
                let sel_r = rect(rx - sel_w, 13.0, sel_w, 28.0);
                hits.push((sel_r, OcrBtnAction::CopySelected));
                let hov = is_hov(sel_r);
                p.fill(
                    sel_r,
                    14.0,
                    if hov { pal.accent.mix(Color::WHITE, 0.10) } else { pal.accent },
                );
                p.text(
                    &sel_lbl,
                    sel_r,
                    TextStyle {
                        size: 12.0,
                        weight: 600,
                        align: Align::Center,
                        color: pal.on_accent,
                        wrap: false,
                    },
                );
                rx = sel_r.x - 8.0;

                let clr_w = 68.0;
                let clr_r = rect(rx - clr_w, 13.0, clr_w, 28.0);
                hits.push((clr_r, OcrBtnAction::ClearSelection));
                p.fill(clr_r, 14.0, if is_hov(clr_r) { pal.raised } else { pal.track });
                p.stroke(clr_r, 14.0, 1.0, pal.line);
                p.text(
                    "Temizle",
                    clr_r,
                    TextStyle { size: 11.5, weight: 500, align: Align::Center, color: pal.text, wrap: false },
                );
            }

            // Separator
            p.fill(rect(16.0, TOP_BAR_H - 1.0, w - 32.0, 1.0), 0.0, pal.line);

            // Canvas backdrop card
            let frame_r = rect(PAD, TOP_BAR_H + 8.0, w - PAD * 2.0, h - TOP_BAR_H - FOOTER_H - 14.0);
            p.fill(frame_r, 12.0, if pal.dark { Color::BLACK.alpha(0.32) } else { Color::BLACK.alpha(0.06) });
            p.stroke(frame_r, 12.0, 1.0, pal.line);

            // Draw captured image
            p.image_fit(&bmp, draw_rect, 1.0);
            // Subtle dim scrim so recognized text blocks pop like Windows 11 Snipping Tool
            p.fill(draw_rect, 2.0, Color::BLACK.alpha(0.16));

            // Draw word bounding boxes
            for (i, wd) in words.iter().enumerate() {
                let is_sel = selected.get(i).copied().unwrap_or(false);
                let is_h = hovered_word == Some(i);
                let box_r = rect(wd.rect.x - 1.5, wd.rect.y - 1.0, wd.rect.w + 3.0, wd.rect.h + 2.0);

                if is_sel {
                    p.fill(box_r, 4.0, pal.accent.alpha(0.45));
                    p.stroke(box_r, 4.0, 1.5, pal.accent);
                } else if is_h {
                    p.fill(box_r, 4.0, pal.accent.alpha(0.24));
                    p.stroke(box_r, 4.0, 1.0, pal.accent.alpha(0.75));
                } else {
                    p.fill(box_r, 3.0, Color::WHITE.alpha(0.14));
                    p.stroke(box_r, 3.0, 1.0, pal.accent.alpha(0.32));
                }
            }

            // Marquee drag box
            if let Some(mr) = marquee {
                p.fill(mr, 4.0, pal.accent.alpha(0.18));
                p.stroke(mr, 4.0, 1.25, pal.accent.alpha(0.85));
            }

            // Footer status / hint
            let footer_text = if let Some(ref fb) = feedback {
                fb.clone()
            } else if sel_count > 0 {
                format!("{sel_count} / {total_words} kelime seçili · Ctrl+C: Kopyala · Çift tık: Satır · Esc: Kapat")
            } else {
                format!("{total_words} kelime algılandı · Sürükleyerek seç · Çift tık: Satır · Ctrl+A: Tümü · Esc: Kapat")
            };
            let footer_col = if feedback.is_some() { pal.good } else { pal.dim };
            p.text(
                &footer_text,
                rect(PAD + 2.0, h - FOOTER_H + 3.0, w - PAD * 2.0, 20.0),
                TextStyle { size: 11.5, weight: 500, align: Align::Left, color: footer_col, wrap: false },
            );
        });

        self.hits = hits;
    }
}

unsafe extern "system" fn ocr_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let px = (lparam.0 & 0xFFFF) as i16 as i32;
    let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;

    match msg {
        WM_DPICHANGED => {
            if let Some(scale) = crate::compositor::suggested_dpi(hwnd, wparam, lparam) {
                ACTIVE_OCR.with_borrow_mut(|slot| {
                    if let Some(st) = slot {
                        if st.surface.apply_dpi(scale).is_ok() {
                            st.hover = None;
                            st.selection.hovered_word = None;
                            st.paint();
                        }
                    }
                });
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let cursor_kind = ACTIVE_OCR.with_borrow_mut(|slot| {
                let Some(st) = slot.as_mut() else { return 0u8 };
                let (lx, ly) = st.surface.client_to_logical(px, py);
                st.hover = Some((lx, ly));
                st.selection.pointer(lx, ly);
                let on_btn = st
                    .hits
                    .iter()
                    .rev()
                    .find(|(r, _)| rect_contains(*r, lx, ly))
                    .is_some_and(|(_, act)| !matches!(act, OcrBtnAction::DragWindow));
                let on_word = st.selection.hovered_word.is_some()
                    || matches!(st.selection.drag_mode, DragMode::WordRange(_));

                st.paint();
                if on_btn {
                    1
                } else if on_word {
                    2
                } else {
                    0
                }
            });

            let cur_id = match cursor_kind {
                1 => IDC_HAND,
                2 => IDC_IBEAM,
                _ => IDC_ARROW,
            };
            if let Ok(c) = LoadCursorW(None, cur_id) {
                SetCursor(Some(c));
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let mut start_drag_win = false;
            let mut capture = false;
            let mut close_win = false;

            ACTIVE_OCR.with_borrow_mut(|slot| {
                let Some(st) = slot.as_mut() else { return };
                let (lx, ly) = st.surface.client_to_logical(px, py);

                if let Some((_, act)) = st
                    .hits
                    .iter()
                    .rev()
                    .find(|(r, _)| rect_contains(*r, lx, ly))
                    .copied()
                {
                    match act {
                        OcrBtnAction::DragWindow => start_drag_win = true,
                        OcrBtnAction::CopyAll => {
                            st.copy_selected_or_all(true);
                            st.paint();
                        }
                        OcrBtnAction::CopySelected => {
                            st.copy_selected_or_all(false);
                            st.paint();
                        }
                        OcrBtnAction::ClearSelection => {
                            st.selection.clear_selection();
                            st.feedback = None;
                            st.paint();
                        }
                        OcrBtnAction::Close => close_win = true,
                    }
                    return;
                }

                st.feedback = None;
                if rect_contains(st.draw_rect, lx, ly) {
                    st.selection.begin(lx, ly, false);
                    capture = true;
                } else {
                    st.selection.clear_selection();
                }
                st.paint();
            });

            if capture {
                SetCapture(hwnd);
            }
            if start_drag_win {
                let _ = ReleaseCapture();
                SendMessageW(
                    hwnd,
                    WM_NCLBUTTONDOWN,
                    Some(WPARAM(HTCAPTION as usize)),
                    Some(LPARAM(GetMessagePos() as isize)),
                );
            } else if close_win {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            ACTIVE_OCR.with_borrow_mut(|slot| {
                let Some(st) = slot.as_mut() else { return };
                let (lx, ly) = st.surface.client_to_logical(px, py);
                if let Some(idx) = st.selection.find_word_at(lx, ly, 4.0) {
                    let line_idx = st.selection.words[idx].line_idx;
                    st.selection.select_line(line_idx);
                    st.feedback = None;
                    st.paint();
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_CANCELMODE | WM_CAPTURECHANGED => {
            let release = ACTIVE_OCR.with_borrow_mut(|slot| {
                let Some(st) = slot else { return false };
                if st.selection.drag_mode == DragMode::None {
                    return false;
                }
                if msg == WM_LBUTTONUP {
                    let (x, y) = st.surface.client_to_logical(px, py);
                    st.selection.pointer(x, y);
                }
                st.selection.drag_mode = DragMode::None;
                st.paint();
                true
            });
            if release && msg != WM_CAPTURECHANGED {
                let _ = ReleaseCapture();
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u32;
            let ctrl = (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
            let mut close_win = false;

            ACTIVE_OCR.with_borrow_mut(|slot| {
                let Some(st) = slot.as_mut() else { return };
                if vk == 0x1B {
                    close_win = true;
                } else if ctrl && vk == b'A' as u32 {
                    st.selection.select_all();
                    st.feedback = None;
                    st.paint();
                } else if ctrl && vk == b'C' as u32 {
                    st.copy_selected_or_all(false);
                    st.paint();
                }
            });

            if close_win {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Runs the Windows 11 style interactive OCR selection window modally.
/// Returns `Some(copied_text)` if the user copied text during the session, or `None` if closed without copying.
pub fn run_ocr_overlay(
    gfx: &Rc<Gfx>,
    image: BgraImage,
    outcome: OcrOutcome,
    palette: Palette,
) -> Option<String> {
    ensure_ocr_class();

    let orig_w = image.width.max(1) as f32;
    let orig_h = image.height.max(1) as f32;
    let bmp = Bitmap::new(image.width, image.height, image.data);

    // Determine work area on cursor's monitor
    let (work_left, work_top, work_w_px, work_h_px) = unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(mon, &mut mi).as_bool() {
            (
                mi.rcWork.left,
                mi.rcWork.top,
                (mi.rcWork.right - mi.rcWork.left).max(640),
                (mi.rcWork.bottom - mi.rcWork.top).max(480),
            )
        } else {
            (
                0,
                0,
                GetSystemMetrics(SM_CXSCREEN).max(640),
                GetSystemMetrics(SM_CYSCREEN).max(480),
            )
        }
    };

    let hwnd = unsafe {
        let hinst = GetModuleHandleW(None).ok()?;
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_NOREDIRECTIONBITMAP,
            OCR_CLASS,
            w!("UltraSS — Metin Yakala (OCR)"),
            WS_POPUP | WS_CLIPCHILDREN,
            work_left + 40,
            work_top + 40,
            720,
            520,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .ok()?
    };
    apply_window_icon(hwnd);

    let scale = window_scale(hwnd).max(1.0);
    let max_logical_w = ((work_w_px as f32 / scale) * 0.86).clamp(580.0, 1180.0);
    let max_logical_h = ((work_h_px as f32 / scale) * 0.86).clamp(360.0, 820.0);

    let max_canvas_w = (max_logical_w - PAD * 2.0 - 16.0).max(200.0);
    let max_canvas_h = (max_logical_h - TOP_BAR_H - FOOTER_H - 30.0).max(160.0);

    let k = (max_canvas_w / orig_w).min(max_canvas_h / orig_h).min(2.2);
    let disp_w = (orig_w * k).round();
    let disp_h = (orig_h * k).round();

    let logical_w = (disp_w + PAD * 2.0 + 16.0).clamp(580.0, max_logical_w);
    let logical_h = (disp_h + TOP_BAR_H + FOOTER_H + 30.0).clamp(360.0, max_logical_h);

    let Ok(surface) = GlassSurface::attach(gfx, hwnd, logical_w, logical_h, 16.0, &palette) else {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        return None;
    };

    let (win_w, win_h) = surface.total_window_px();
    unsafe {
        let x = work_left + ((work_w_px - win_w) / 2).max(0);
        let y = work_top + ((work_h_px - win_h) / 2).max(0);
        let _ = SetWindowPos(hwnd, None, x, y, win_w, win_h, SWP_SHOWWINDOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
    }

    let frame_r = rect(
        PAD,
        TOP_BAR_H + 8.0,
        logical_w - PAD * 2.0,
        logical_h - TOP_BAR_H - FOOTER_H - 14.0,
    );
    let inner_r = frame_r.inset(8.0, 8.0);
    let final_k = (inner_r.w / orig_w).min(inner_r.h / orig_h).min(2.2);
    let draw_rect = inner_r.center(orig_w * final_k, orig_h * final_k);

    let selection = OcrSelection::new(outcome, (draw_rect.x, draw_rect.y), final_k);
    let mut state = OcrWinState {
        surface,
        palette,
        bmp,
        draw_rect,
        selection,
        copying: None,
        hover: None,
        hits: Vec::new(),
        feedback: None,
        last_copied: None,
    };
    state.paint();

    ACTIVE_OCR.with_borrow_mut(|slot| {
        *slot = Some(state);
    });

    unsafe {
        let mut msg = MSG::default();
        while IsWindow(Some(hwnd)).as_bool() && GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
            ACTIVE_OCR.with_borrow_mut(|slot| {
                let Some(st) = slot else { return };
                if let Some(res) = st.copying.as_ref().and_then(crate::jobs::Job::poll) {
                    st.copying = None;
                    st.feedback = Some(match res {
                        Ok(text) => {
                            st.last_copied = Some(text);
                            "Kopyalandı ✓".into()
                        }
                        Err(e) => e,
                    });
                    st.paint();
                }
            });
        }
    }

    ACTIVE_OCR.with_borrow_mut(|slot| slot.take().and_then(|s| s.last_copied))
}

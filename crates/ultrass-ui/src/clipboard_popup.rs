//! Smooth Glass Win+V Clipboard History Popup with native Win32 Unicode EDIT search box
//! (full Turkish IME / AltGr / ğüşiöçıİ support) rendered above `DesktopWindowTarget(hwnd, false)`.

use crate::compositor::GlassSurface;
use smooth_compose::{Align, Gfx, TextStyle};
use smooth_shapes::color::{Color, Palette};
use smooth_shapes::{rect, Rect};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Once;
use ultrass_imaging::codecs::format_file_size;
use ultrass_platform::clipboard_history::ClipboardEntrySummary;
use ultrass_platform::icons::{apply_window_icon, load_app_icons};
use ultrass_platform::ipc::{daemon_pipe_name, send_request, IpcCommand, IpcResponse};
use ultrass_storage::Settings;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontIndirectW, CreateSolidBrush, DeleteObject, GetMonitorInfoW, MonitorFromPoint,
    SetBkColor, SetTextColor, FW_NORMAL, HBRUSH, HDC, HGDIOBJ, LOGFONTW, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;

unsafe extern "system" fn edit_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    parent: usize,
) -> LRESULT {
    match msg {
        WM_KEYDOWN if matches!(wp.0, 0x26 | 0x28 | 0x0d | 0x1b) => {
            return SendMessageW(HWND(parent as *mut _), WM_KEYDOWN, Some(wp), Some(lp));
        }
        // TranslateMessage may already have queued a character for Enter/Esc.
        WM_CHAR if matches!(wp.0, 0x0d | 0x1b) => return LRESULT(0),
        WM_NCDESTROY => {
            let _ = RemoveWindowSubclass(hwnd, Some(edit_proc), id);
        }
        _ => {}
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}

static REGISTER_CLIP_CLASS: Once = Once::new();
const CLIP_CLASS: PCWSTR = w!("UltraSS_SmoothClipboardPopup");
const EDIT_ID: usize = 5001;

#[derive(Clone, Debug)]
pub enum ClipEv {
    DpiChanged(f32),
    MouseMove(i32, i32),
    MouseDown(i32, i32),
    Wheel(i32),
    KeyDown(u32),
    SearchChanged,
    Deactivated,
    Closed,
}

thread_local! {
    static CLIP_EVS: RefCell<Vec<ClipEv>> = const { RefCell::new(Vec::new()) };
    static EDIT_COLORS: RefCell<(COLORREF, COLORREF, HBRUSH)> = RefCell::new((COLORREF(0x0016161A), COLORREF(0x00F6F6F8), HBRUSH::default()));
}

fn push_ev(e: ClipEv) {
    CLIP_EVS.with_borrow_mut(|q| q.push(e));
}

pub fn drain_clip_events() -> Vec<ClipEv> {
    CLIP_EVS.with_borrow_mut(std::mem::take)
}

fn colorref(c: Color) -> COLORREF {
    let r = (c.r.clamp(0.0, 1.0) * 255.0).round() as u32;
    let g = (c.g.clamp(0.0, 1.0) * 255.0).round() as u32;
    let b = (c.b.clamp(0.0, 1.0) * 255.0).round() as u32;
    COLORREF(r | (g << 8) | (b << 16))
}

unsafe extern "system" fn clip_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let x = (lparam.0 & 0xFFFF) as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    match msg {
        WM_DPICHANGED => {
            if let Some(scale) = crate::compositor::suggested_dpi(hwnd, wparam, lparam) {
                push_ev(ClipEv::DpiChanged(scale));
                let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            push_ev(ClipEv::MouseMove(x, y));
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            push_ev(ClipEv::MouseDown(x, y));
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as i32;
            push_ev(ClipEv::Wheel(delta));
            LRESULT(0)
        }
        WM_KEYDOWN => {
            push_ev(ClipEv::KeyDown(wparam.0 as u32));
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = wparam.0 & 0xFFFF;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            if id == EDIT_ID && code == EN_CHANGE {
                push_ev(ClipEv::SearchChanged);
            }
            LRESULT(0)
        }
        WM_CTLCOLOREDIT => {
            let hdc = HDC(wparam.0 as *mut _);
            let brush = EDIT_COLORS.with_borrow(|(bg, fg, br)| {
                SetBkColor(hdc, *bg);
                SetTextColor(hdc, *fg);
                *br
            });
            LRESULT(brush.0 as isize)
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                push_ev(ClipEv::Deactivated);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            push_ev(ClipEv::Closed);
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn ensure_clip_class() {
    REGISTER_CLIP_CLASS.call_once(|| unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        let (big, small) = load_app_icons();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(clip_wndproc),
            hInstance: hinst.into(),
            hIcon: big,
            hIconSm: small,
            hCursor: cursor,
            lpszClassName: CLIP_CLASS,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
    });
}

#[derive(Clone, Debug)]
enum ClipHit {
    ToggleHidePinned,
    ClearUnpinned,
    Close,
    SelectItem(usize),
    PinItem(u64),
    DeleteItem(u64),
}

pub struct ClipboardPopup {
    pub hwnd: HWND,
    pub edit_hwnd: HWND,
    pub edit_font: HGDIOBJ,
    pub surface: GlassSurface,
    pub palette: Palette,
    pub target_hwnd: isize,
    pub hide_pinned: bool,
    pub query: String,
    pub items: Vec<ClipboardEntrySummary>,
    pub selected: usize,
    pub scroll: usize,
    pub hover: Option<(f32, f32)>,
    hits: Vec<(Rect, ClipHit)>,
    pub should_close: bool,
}

impl ClipboardPopup {
    pub fn open(
        gfx: &Rc<Gfx>,
        palette: Palette,
        settings: &Settings,
        target_hwnd: isize,
    ) -> Result<Self, windows::core::Error> {
        ensure_clip_class();
        let wide = settings.clipboard_size.eq_ignore_ascii_case("Geniş");
        let logical_w = if wide { 440.0 } else { 364.0 };
        let logical_h = if wide { 540.0 } else { 460.0 };

        // Update native EDIT colors to match Smooth palette
        unsafe {
            EDIT_COLORS.with_borrow_mut(|slot| {
                if !slot.2.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(slot.2 .0));
                }
                let bg = colorref(palette.solid);
                let fg = colorref(palette.text);
                let br = CreateSolidBrush(bg);
                *slot = (bg, fg, br);
            });
        }

        let hwnd = unsafe {
            let hinst = GetModuleHandleW(None)?;
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_NOREDIRECTIONBITMAP,
                CLIP_CLASS,
                w!("UltraSS Pano Geçmişi"),
                WS_POPUP | WS_CLIPCHILDREN,
                100,
                100,
                500,
                600,
                None,
                None,
                Some(hinst.into()),
                None,
            )?
        };
        apply_window_icon(hwnd);

        let surface = GlassSurface::attach(gfx, hwnd, logical_w, logical_h, 16.0, &palette)?;
        let (win_w, win_h) = surface.total_window_px();

        // Position near cursor, clamped to monitor work area
        unsafe {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let (wx, wy, wr, wb) = if GetMonitorInfoW(mon, &mut mi).as_bool() {
                (
                    mi.rcWork.left,
                    mi.rcWork.top,
                    mi.rcWork.right,
                    mi.rcWork.bottom,
                )
            } else {
                (
                    0,
                    0,
                    GetSystemMetrics(SM_CXSCREEN),
                    GetSystemMetrics(SM_CYSCREEN),
                )
            };
            let x = (pt.x - win_w / 2).clamp(wx, (wr - win_w).max(wx));
            let y = (pt.y - 40).clamp(wy, (wb - win_h).max(wy));
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, win_w, win_h, SWP_SHOWWINDOW);
            let _ = SetForegroundWindow(hwnd);
        }

        // Create native Win32 Unicode EDIT search box inside Smooth glass header
        let edit_hwnd = unsafe {
            let hinst = GetModuleHandleW(None)?;
            let eh_win = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                w!(""),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                0,
                0,
                0,
                0,
                Some(hwnd),
                Some(HMENU(EDIT_ID as *mut _)),
                Some(hinst.into()),
                None,
            )?;
            if !SetWindowSubclass(eh_win, Some(edit_proc), EDIT_ID, hwnd.0 as usize).as_bool() {
                let err = windows::core::Error::from_thread();
                let _ = DestroyWindow(hwnd);
                return Err(err);
            }
            eh_win
        };

        let mut popup = Self {
            hwnd,
            edit_hwnd,
            edit_font: HGDIOBJ::default(),
            surface,
            palette,
            target_hwnd,
            hide_pinned: settings.clipboard_hide_pinned,
            query: String::new(),
            items: Vec::new(),
            selected: 0,
            scroll: 0,
            hover: None,
            hits: Vec::new(),
            should_close: false,
        };
        popup.layout_edit();
        unsafe {
            let _ = SetFocus(Some(edit_hwnd));
        }
        popup.refresh_items();
        popup.paint();
        Ok(popup)
    }

    fn layout_edit(&mut self) {
        let scale = self.surface.scale;
        let margin = self.surface.shadow_margin as i32;
        let px = |dip: f32| (dip * scale).round() as i32;
        let mut lf = LOGFONTW {
            lfHeight: -px(13.5),
            lfWeight: FW_NORMAL.0 as i32,
            ..Default::default()
        };
        for (dest, ch) in lf.lfFaceName.iter_mut().zip("Segoe UI".encode_utf16()) {
            *dest = ch;
        }
        unsafe {
            let _ = SetWindowPos(
                self.edit_hwnd,
                None,
                margin + px(22.0),
                margin + px(52.0),
                px(self.surface.logical_w - 44.0),
                px(24.0),
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
            let font = CreateFontIndirectW(&lf);
            if !font.is_invalid() {
                SendMessageW(
                    self.edit_hwnd,
                    WM_SETFONT,
                    Some(WPARAM(font.0 as usize)),
                    Some(LPARAM(1)),
                );
                if !self.edit_font.is_invalid() {
                    let _ = DeleteObject(self.edit_font);
                }
                self.edit_font = HGDIOBJ(font.0);
            }
        }
    }

    pub fn refresh_items(&mut self) {
        if let Some(IpcResponse::ClipboardList { items }) = send_request(
            &daemon_pipe_name(),
            &IpcCommand::GetClipboardList {
                hide_pinned: self.hide_pinned,
                query: self.query.clone(),
            },
        ) {
            self.items = items;
            if self.selected >= self.items.len() {
                self.selected = self.items.len().saturating_sub(1);
            }
        }
    }

    fn read_search_text(&self) -> String {
        unsafe {
            let len = GetWindowTextLengthW(self.edit_hwnd);
            if len <= 0 {
                return String::new();
            }
            let mut buf = vec![0u16; (len + 1) as usize];
            let got = GetWindowTextW(self.edit_hwnd, &mut buf);
            String::from_utf16_lossy(&buf[..got.max(0) as usize])
        }
    }

    fn activate_selected(&mut self) {
        if let Some(item) = self.items.get(self.selected) {
            let id = item.id;
            let target = self.target_hwnd;
            self.should_close = true;
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
            let _ = send_request(
                &daemon_pipe_name(),
                &IpcCommand::PasteClipboardItem {
                    id,
                    target_hwnd: target,
                },
            );
        }
    }

    fn visible_count(&self) -> usize {
        let list_y = 90.0;
        let row_h = 64.0;
        ((self.surface.logical_h - list_y - 28.0) / row_h)
            .floor()
            .max(1.0) as usize
    }

    pub fn handle_event(&mut self, ev: ClipEv) {
        match ev {
            ClipEv::DpiChanged(scale) => {
                if self.surface.apply_dpi(scale).is_ok() {
                    self.hover = None;
                    self.layout_edit();
                    self.paint();
                }
            }
            ClipEv::MouseMove(px, py) => {
                self.hover = Some(self.surface.client_to_logical(px, py));
                self.paint();
            }
            ClipEv::MouseDown(px, py) => {
                let (lx, ly) = self.surface.client_to_logical(px, py);
                if let Some((_, hit)) = self
                    .hits
                    .iter()
                    .rev()
                    .find(|(r, _)| lx >= r.x && lx < r.right() && ly >= r.y && ly < r.bottom())
                    .cloned()
                {
                    match hit {
                        ClipHit::ToggleHidePinned => {
                            self.hide_pinned = !self.hide_pinned;
                            self.refresh_items();
                            self.paint();
                        }
                        ClipHit::ClearUnpinned => {
                            let _ = send_request(
                                &daemon_pipe_name(),
                                &IpcCommand::ClearClipboardHistory,
                            );
                            self.refresh_items();
                            self.paint();
                        }
                        ClipHit::Close => {
                            self.should_close = true;
                            unsafe {
                                let _ = DestroyWindow(self.hwnd);
                            }
                        }
                        ClipHit::PinItem(id) => {
                            let _ = send_request(
                                &daemon_pipe_name(),
                                &IpcCommand::ToggleClipboardPin { id },
                            );
                            self.refresh_items();
                            self.paint();
                        }
                        ClipHit::DeleteItem(id) => {
                            let _ = send_request(
                                &daemon_pipe_name(),
                                &IpcCommand::DeleteClipboardItem { id },
                            );
                            self.refresh_items();
                            self.paint();
                        }
                        ClipHit::SelectItem(idx) => {
                            self.selected = idx;
                            self.activate_selected();
                        }
                    }
                }
            }
            ClipEv::Wheel(delta) => {
                let vis = self.visible_count();
                if delta < 0 && self.scroll + vis < self.items.len() {
                    self.scroll += 1;
                } else if delta > 0 && self.scroll > 0 {
                    self.scroll -= 1;
                }
                self.paint();
            }
            ClipEv::KeyDown(vk) => match vk {
                0x1B => {
                    self.should_close = true;
                    unsafe {
                        let _ = DestroyWindow(self.hwnd);
                    }
                }
                0x26 => {
                    if self.selected > 0 {
                        self.selected -= 1;
                        if self.selected < self.scroll {
                            self.scroll = self.selected;
                        }
                        self.paint();
                    }
                }
                0x28 => {
                    let vis = self.visible_count();
                    if self.selected + 1 < self.items.len() {
                        self.selected += 1;
                        if self.selected >= self.scroll + vis {
                            self.scroll = self.selected.saturating_sub(vis.saturating_sub(1));
                        }
                        self.paint();
                    }
                }
                0x0D => self.activate_selected(),
                _ => {}
            },
            ClipEv::SearchChanged => {
                self.query = self.read_search_text();
                self.scroll = 0;
                self.selected = 0;
                self.refresh_items();
                self.paint();
            }
            ClipEv::Deactivated | ClipEv::Closed => {
                self.should_close = true;
                unsafe {
                    if IsWindow(Some(self.hwnd)).as_bool() {
                        let _ = DestroyWindow(self.hwnd);
                    }
                }
            }
        }
    }

    pub fn paint(&mut self) {
        self.hits.clear();
        let pal = self.palette;
        let w = self.surface.logical_w;
        let h = self.surface.logical_h;
        let hover = self.hover;
        let hide_pinned = self.hide_pinned;
        let items = self.items.clone();
        let selected = self.selected;
        let scroll = self.scroll;
        let mut hits = Vec::new();

        let _ = self.surface.layer.paint(w, h, self.surface.scale, |p| {
            let is_hov = |r: Rect| {
                hover.is_some_and(|(x, y)| x >= r.x && x < r.right() && y >= r.y && y < r.bottom())
            };

            // Header
            p.text(
                "Pano geçmişi",
                rect(16.0, 12.0, 160.0, 24.0),
                TextStyle {
                    size: 15.5,
                    weight: 700,
                    align: Align::Left,
                    color: pal.text,
                    wrap: false,
                },
            );

            let hide_btn = rect(w - 190.0, 12.0, 88.0, 24.0);
            hits.push((hide_btn, ClipHit::ToggleHidePinned));
            p.fill(
                hide_btn,
                12.0,
                if hide_pinned {
                    pal.accent
                } else if is_hov(hide_btn) {
                    pal.raised
                } else {
                    pal.track
                },
            );
            p.text(
                if hide_pinned {
                    "Pin gizli"
                } else {
                    "Pin göster"
                },
                hide_btn,
                TextStyle {
                    size: 11.0,
                    weight: 600,
                    align: Align::Center,
                    color: if hide_pinned { pal.on_accent } else { pal.text },
                    wrap: false,
                },
            );

            let clr_btn = rect(w - 96.0, 12.0, 58.0, 24.0);
            hits.push((clr_btn, ClipHit::ClearUnpinned));
            p.fill(
                clr_btn,
                12.0,
                if is_hov(clr_btn) {
                    pal.raised
                } else {
                    pal.track
                },
            );
            p.text(
                "Temizle",
                clr_btn,
                TextStyle {
                    size: 11.0,
                    weight: 500,
                    align: Align::Center,
                    color: pal.text,
                    wrap: false,
                },
            );

            let cls_btn = rect(w - 32.0, 12.0, 24.0, 24.0);
            hits.push((cls_btn, ClipHit::Close));
            if is_hov(cls_btn) {
                p.fill(cls_btn, 8.0, pal.bad.alpha(0.25));
            }
            p.icon('\u{E8BB}', cls_btn, 10.0, pal.dim);

            // Search box chrome around native EDIT HWND
            let search_r = rect(14.0, 44.0, w - 28.0, 36.0);
            p.fill(search_r, 10.0, pal.solid);
            p.stroke(search_r, 10.0, 1.0, pal.accent.alpha(0.45));

            // Virtualized item cards
            let list_y = 90.0;
            let row_h = 64.0;
            let visible_count = ((h - list_y - 28.0) / row_h).floor().max(1.0) as usize;

            if items.is_empty() {
                p.text(
                    "Kayıtlı pano öğesi yok.",
                    rect(16.0, list_y + 40.0, w - 32.0, 24.0),
                    TextStyle {
                        size: 13.0,
                        weight: 500,
                        align: Align::Center,
                        color: pal.dim,
                        wrap: false,
                    },
                );
            } else {
                for (slot, (idx, item)) in items
                    .iter()
                    .enumerate()
                    .skip(scroll)
                    .take(visible_count)
                    .enumerate()
                {
                    let y = list_y + slot as f32 * row_h;
                    let card_r = rect(14.0, y, w - 28.0, row_h - 8.0);
                    let is_sel = idx == selected;
                    let hov = is_hov(card_r);
                    let bg = if is_sel {
                        pal.accent.alpha(if pal.dark { 0.22 } else { 0.16 })
                    } else if hov {
                        pal.raised
                    } else {
                        pal.card
                    };
                    p.fill(card_r, 12.0, bg);
                    p.stroke(
                        card_r,
                        12.0,
                        1.0,
                        if is_sel {
                            pal.accent.alpha(0.55)
                        } else {
                            pal.line
                        },
                    );
                    hits.push((card_r, ClipHit::SelectItem(idx)));

                    let glyph = if item.format == "text" {
                        '\u{E8D2}'
                    } else {
                        '\u{EB9F}'
                    };
                    p.icon(
                        glyph,
                        rect(card_r.x + 10.0, card_r.y + 10.0, 22.0, 22.0),
                        15.0,
                        pal.accent,
                    );

                    p.text(
                        &item.preview,
                        rect(card_r.x + 38.0, card_r.y + 8.0, card_r.w - 104.0, 20.0),
                        TextStyle {
                            size: 12.5,
                            weight: 600,
                            align: Align::Left,
                            color: pal.text,
                            wrap: false,
                        },
                    );
                    let meta = format!(
                        "{} · {}{}",
                        item.format.to_uppercase(),
                        format_file_size(item.byte_len as u64),
                        if item.pinned { " · Sabitli" } else { "" }
                    );
                    p.text(
                        &meta,
                        rect(card_r.x + 38.0, card_r.y + 30.0, card_r.w - 104.0, 16.0),
                        TextStyle {
                            size: 10.5,
                            weight: 400,
                            align: Align::Left,
                            color: pal.dim,
                            wrap: false,
                        },
                    );

                    // Pin & Delete action buttons
                    let pin_r = rect(card_r.right() - 58.0, card_r.y + 14.0, 24.0, 26.0);
                    let del_r = rect(card_r.right() - 30.0, card_r.y + 14.0, 24.0, 26.0);
                    hits.push((pin_r, ClipHit::PinItem(item.id)));
                    hits.push((del_r, ClipHit::DeleteItem(item.id)));
                    if is_hov(pin_r) {
                        p.fill(pin_r, 7.0, pal.glow);
                    }
                    p.icon(
                        '\u{E718}',
                        pin_r,
                        12.5,
                        if item.pinned { pal.accent } else { pal.dim },
                    );
                    if is_hov(del_r) {
                        p.fill(del_r, 7.0, pal.bad.alpha(0.22));
                    }
                    p.icon('\u{E74D}', del_r, 12.5, pal.dim);
                }
            }

            // Footer hint
            p.text(
                &format!("{} öğe · Enter: Yapıştır · Esc: Kapat", items.len()),
                rect(16.0, h - 24.0, w - 32.0, 16.0),
                TextStyle {
                    size: 10.5,
                    weight: 400,
                    align: Align::Left,
                    color: pal.faint,
                    wrap: false,
                },
            );
        });

        self.hits = hits;
    }
}

impl Drop for ClipboardPopup {
    fn drop(&mut self) {
        unsafe {
            if IsWindow(Some(self.hwnd)).as_bool() {
                let _ = DestroyWindow(self.hwnd);
            }
            if !self.edit_font.is_invalid() {
                let _ = DeleteObject(self.edit_font);
            }
        }
    }
}

#[test]
fn edit_forwards_navigation_to_parent_and_keeps_text_input() {
    ensure_clip_class();
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap();
        let parent = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLIP_CLASS,
            w!(""),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinst.into()),
            None,
        )
        .unwrap();
        let edit = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("EDIT"),
            w!(""),
            WS_CHILD,
            0,
            0,
            100,
            24,
            Some(parent),
            Some(HMENU(EDIT_ID as *mut _)),
            Some(hinst.into()),
            None,
        )
        .unwrap();
        assert!(SetWindowSubclass(edit, Some(edit_proc), EDIT_ID, parent.0 as usize).as_bool());
        SendMessageW(edit, WM_CHAR, Some(WPARAM(0x41)), Some(LPARAM(1)));
        assert_eq!(GetWindowTextLengthW(edit), 1);
        drain_clip_events();
        for vk in [0x26, 0x28, 0x0d, 0x1b] {
            SendMessageW(edit, WM_KEYDOWN, Some(WPARAM(vk)), Some(LPARAM(1)));
            assert!(
                matches!(drain_clip_events().as_slice(),[ClipEv::KeyDown(key)] if *key == vk as u32)
            );
        }
        DestroyWindow(parent).unwrap();
    }
}

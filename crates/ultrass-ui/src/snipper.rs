//! Full virtual-screen opaque Region Snipper overlay with Direct2D/DirectWrite Smooth Glass
//! anti-aliased floating toolbar, cached persistent DIB backbuffer, live dimension badge,
//! pixel magnifier (M), and right-click / Esc cancellation.

use crate::jobs::{self, Job};
use crate::ocr_selection::{DragMode, OcrSelection};
use smooth_compose::{Align, Gfx, TextStyle};
use smooth_shapes::color::{Color, Palette};
use smooth_shapes::{rect, Rect};
use std::cell::RefCell;
use std::mem::size_of;
use std::rc::Rc;
use std::sync::Once;
use std::time::{Duration, Instant};
use ultrass_imaging::capture::VirtualRect;
use ultrass_imaging::ocr::{recognize_text, OcrOutcome};
use ultrass_imaging::superres::{effective_scale_for, ScaleMode};
use ultrass_imaging::BgraImage;
use ultrass_storage::{OcrMode, Settings};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, GetKeyState, VK_CONTROL};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;

static REGISTER_SNIP_CLASS: Once = Once::new();
const SNIP_CLASS: PCWSTR = w!("UltraSS_RegionSnipper");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnipMode {
    Capture,
    Ocr,
    Scroll,
}

#[derive(Clone, Debug)]
pub enum SnipResult {
    Capture(BgraImage, ScaleMode),
    Scroll(i32, i32, i32, i32),
    Ocr(Result<usize, String>),
}

// Each crop owns its own receivers. Going back drops them, so a late result
// cannot overwrite a newer selection or start a clipboard write.
struct InPlaceOcr {
    bounds: RECT,
    scan: Option<Job<OcrOutcome>>,
    selection: Option<OcrSelection>,
    copying: Option<Job<String>>,
    feedback: Option<(&'static str, Instant)>,
}

impl InPlaceOcr {
    fn count(&self) -> usize {
        self.selection
            .as_ref()
            .map_or(0, OcrSelection::selected_count)
    }

    fn copy(&mut self, all: bool) {
        if self.copying.is_some() {
            return;
        }
        if let Some(selection) = &self.selection {
            let text = selection.copy_content(all);
            if !text.is_empty() {
                self.copying = Some(jobs::copy_text(text));
            }
        }
    }

    fn poll(&mut self, direct: bool) -> Option<Result<usize, String>> {
        if let Some(res) = self.scan.as_ref().and_then(Job::poll) {
            self.scan = None;
            let outcome = match res {
                Err(e) => return Some(Err(e)),
                Ok(o) if o.text.trim().is_empty() => {
                    return Some(Err("Okunabilir metin bulunamadı.".into()))
                }
                Ok(o) => o,
            };
            if direct {
                self.copying = Some(jobs::copy_text(outcome.text));
            } else {
                self.selection = Some(OcrSelection::new(
                    outcome,
                    (self.bounds.left as f32, self.bounds.top as f32),
                    1.0,
                ));
            }
        }
        if let Some(result) = self.copying.as_ref().and_then(Job::poll) {
            self.copying = None;
            if direct {
                return Some(result.map(|s| s.chars().count()));
            }
            let label = if result.is_ok() {
                "Kopyalandı ✓"
            } else {
                "Pano hatası"
            };
            self.feedback = Some((label, Instant::now()));
        }
        if self
            .feedback
            .is_some_and(|(_, t)| t.elapsed() >= Duration::from_millis(1300))
        {
            self.feedback = None;
        }
        None
    }

    fn label(&self) -> Option<&'static str> {
        if self.scan.is_some() {
            Some("Metin taranıyor…")
        } else if self.copying.is_some() {
            Some("Kopyalanıyor…")
        } else {
            self.feedback.map(|(s, _)| s)
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ToolbarBtnKind {
    Scale(ScaleMode),
    Ocr,
    Scroll,
    Magnifier,
    Back,
    CopyAll,
    CopySelected,
    Clear,
    Close,
}

struct ToolbarBtn {
    /// Pixel rect in snipper overlay coordinates (hit-testing).
    px_rect: RECT,
    /// Logical rect inside toolbar texture coordinates (Direct2D drawing).
    dip_rect: Rect,
    kind: ToolbarBtnKind,
    label: &'static str,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ToolbarCacheKey {
    scale_mode: ScaleMode,
    mode: SnipMode,
    magnifier: bool,
    hovered_idx: Option<usize>,
    count: usize,
    feedback: Option<&'static str>,
}

struct CachedTexture {
    w: u32,
    h: u32,
    bgra: Vec<u8>,
}

struct Backbuffer {
    dc: HDC,
    bmp: HBITMAP,
    old_bmp: HGDIOBJ,
    bits: *mut u8,
    width: i32,
    height: i32,
}

impl Backbuffer {
    fn new(width: i32, height: i32) -> Option<Self> {
        unsafe {
            let screen_dc = GetDC(None);
            let dc = CreateCompatibleDC(Some(screen_dc));
            let _ = ReleaseDC(None, screen_dc);
            if dc.is_invalid() {
                return None;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let Ok(bmp) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            else {
                let _ = DeleteDC(dc);
                return None;
            };
            if bits.is_null() {
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                let _ = DeleteDC(dc);
                return None;
            }
            let old_bmp = SelectObject(dc, HGDIOBJ(bmp.0));
            Some(Self {
                dc,
                bmp,
                old_bmp,
                bits: bits as *mut u8,
                width,
                height,
            })
        }
    }

    fn as_slice_mut(&mut self) -> &mut [u8] {
        let len = (self.width as usize) * (self.height as usize) * 4;
        unsafe { std::slice::from_raw_parts_mut(self.bits, len) }
    }
}

impl Drop for Backbuffer {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old_bmp);
            let _ = DeleteObject(HGDIOBJ(self.bmp.0));
            let _ = DeleteDC(self.dc);
        }
    }
}

struct SnipState {
    gfx: Rc<Gfx>,
    frozen: BgraImage,
    dimmed: Vec<u8>,
    backbuffer: Option<Backbuffer>,
    v_rect: VirtualRect,
    palette: Palette,
    scale_mode: ScaleMode,
    mode: SnipMode,
    magnifier: bool,
    dragging: bool,
    start: (i32, i32),
    curr: (i32, i32),
    cursor: (i32, i32),
    toolbar: ToolbarLayout,
    toolbar_cache: Option<(ToolbarCacheKey, CachedTexture)>,
    badge_cache: Option<(String, CachedTexture)>,
    result: Option<SnipResult>,
    done: bool,
    direct: bool,
    ocr: Option<InPlaceOcr>,
}

thread_local! {
    static ACTIVE_SNIP: RefCell<Option<SnipState>> = const { RefCell::new(None) };
}

fn ensure_snip_class() {
    REGISTER_SNIP_CLASS.call_once(|| unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let cursor = LoadCursorW(None, IDC_CROSS).unwrap_or_default();
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(snip_wndproc),
            hInstance: hinst.into(),
            hCursor: cursor,
            lpszClassName: SNIP_CLASS,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
    });
}

fn colorref_from_smooth(c: Color) -> COLORREF {
    let r = (c.r.clamp(0.0, 1.0) * 255.0).round() as u32;
    let g = (c.g.clamp(0.0, 1.0) * 255.0).round() as u32;
    let b = (c.b.clamp(0.0, 1.0) * 255.0).round() as u32;
    COLORREF(r | (g << 8) | (b << 16))
}

/// Premultiplied-alpha Porter-Duff SRC_OVER composite onto an opaque 32bpp BGRA backbuffer.
fn alpha_blend_bgra(dst: &mut [u8], dst_w: i32, dst_h: i32, dx: i32, dy: i32, tex: &CachedTexture) {
    let src = &tex.bgra;
    let sw = tex.w as i32;
    let sh = tex.h as i32;
    let x0 = dx.max(0);
    let y0 = dy.max(0);
    let x1 = (dx + sw).min(dst_w);
    let y1 = (dy + sh).min(dst_h);
    if x0 >= x1 || y0 >= y1 {
        return;
    }

    for y in y0..y1 {
        let sy = (y - dy) as usize;
        let dst_row = (y as usize) * (dst_w as usize) * 4;
        let src_row = sy * (sw as usize) * 4;
        for x in x0..x1 {
            let sx = (x - dx) as usize;
            let si = src_row + sx * 4;
            let sa = src[si + 3] as u32;
            if sa == 0 {
                continue;
            }
            let di = dst_row + (x as usize) * 4;
            if sa == 255 {
                dst[di] = src[si];
                dst[di + 1] = src[si + 1];
                dst[di + 2] = src[si + 2];
                dst[di + 3] = 255;
            } else {
                let inv = 255 - sa;
                dst[di] = src[si].saturating_add(((dst[di] as u32 * inv + 127) / 255) as u8);
                dst[di + 1] =
                    src[si + 1].saturating_add(((dst[di + 1] as u32 * inv + 127) / 255) as u8);
                dst[di + 2] =
                    src[si + 2].saturating_add(((dst[di + 2] as u32 * inv + 127) / 255) as u8);
                dst[di + 3] = 255;
            }
        }
    }
}

struct ToolbarLayout {
    dpi_scale: f32,
    toolbar_rect: RECT,
    tex_origin: (i32, i32),
    tex_size: (u32, u32),
    pill_dip: Rect,
    sep_x_dip: f32,
    buttons: Vec<ToolbarBtn>,
}

fn build_toolbar(v_rect: VirtualRect, ocr: bool) -> ToolbarLayout {
    let (mon_x, mon_y, mon_w, dpi_scale) = unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut dpi_x = 96u32;
        let mut dpi_y = 96u32;
        let scale = if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok()
            && dpi_x > 0
        {
            (dpi_x as f32 / 96.0).clamp(1.0, 3.0)
        } else {
            1.0
        };
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(mon, &mut mi).as_bool() {
            (
                mi.rcMonitor.left - v_rect.left,
                mi.rcMonitor.top - v_rect.top,
                mi.rcMonitor.right - mi.rcMonitor.left,
                scale,
            )
        } else {
            (0, 0, v_rect.width, scale)
        }
    };

    let scale_items: &[(ToolbarBtnKind, &str, f32)] = &[
        (ToolbarBtnKind::Scale(ScaleMode::Original1x), "1×", 38.0),
        (ToolbarBtnKind::Scale(ScaleMode::Sharp2x), "2×", 38.0),
        (ToolbarBtnKind::Scale(ScaleMode::UltraSharp4x), "4×", 38.0),
        (ToolbarBtnKind::Scale(ScaleMode::ExtraSharp8x), "8×", 38.0),
        (
            ToolbarBtnKind::Scale(ScaleMode::Nearest4x),
            "4× Piksel",
            76.0,
        ),
    ];
    let tool_items: &[(ToolbarBtnKind, &str, f32)] = &[
        (ToolbarBtnKind::Ocr, "OCR", 52.0),
        (ToolbarBtnKind::Scroll, "Kaydır", 62.0),
        (ToolbarBtnKind::Magnifier, "Büyüteç", 72.0),
    ];

    let scale_items = if ocr {
        &[(ToolbarBtnKind::Back, "←", 36.0)][..]
    } else {
        scale_items
    };
    let tool_items = if ocr {
        &[
            (ToolbarBtnKind::CopyAll, "Tüm metni kopyala", 152.0),
            (ToolbarBtnKind::CopySelected, "Seçileni kopyala", 186.0),
            (ToolbarBtnKind::Clear, "Temizle", 72.0),
            (ToolbarBtnKind::Close, "×", 34.0),
        ][..]
    } else {
        tool_items
    };

    let shadow_pad = 12.0f32;
    let pad_x = 8.0f32;
    let gap = 4.0f32;
    let sep_gap = 13.0f32;
    let bar_h = 46.0f32;
    let btn_h = 32.0f32;
    let btn_y_in_pill = (bar_h - btn_h) / 2.0;

    let scale_w: f32 = scale_items.iter().map(|(_, _, w)| *w).sum::<f32>()
        + gap * (scale_items.len() as f32 - 1.0);
    let tool_w: f32 =
        tool_items.iter().map(|(_, _, w)| *w).sum::<f32>() + gap * (tool_items.len() as f32 - 1.0);
    let bar_w = pad_x * 2.0 + scale_w + sep_gap + tool_w;

    let tex_w_dip = bar_w + shadow_pad * 2.0;
    let tex_h_dip = bar_h + shadow_pad * 2.0;
    let dpi_scale = dpi_scale.min(mon_w as f32 / tex_w_dip);
    let tex_w_px = (tex_w_dip * dpi_scale).ceil() as u32;
    let tex_h_px = (tex_h_dip * dpi_scale).ceil() as u32;

    let bar_w_px = (bar_w * dpi_scale).round() as i32;
    let bar_h_px = (bar_h * dpi_scale).round() as i32;
    let bar_x_px = mon_x + (mon_w - bar_w_px) / 2;
    let bar_y_px = mon_y + (18.0 * dpi_scale).round() as i32;

    let tex_x_px = bar_x_px - (shadow_pad * dpi_scale).round() as i32;
    let tex_y_px = bar_y_px - (shadow_pad * dpi_scale).round() as i32;

    let pill_dip = rect(shadow_pad, shadow_pad, bar_w, bar_h);
    let mut buttons = Vec::with_capacity(scale_items.len() + tool_items.len());
    let mut cx_dip = shadow_pad + pad_x;

    let sep_x_dip = cx_dip + scale_w + sep_gap * 0.5;
    for (idx, &(kind, label, bw)) in scale_items.iter().chain(tool_items).enumerate() {
        if idx == scale_items.len() {
            cx_dip += sep_gap - gap;
        }
        let dip_r = rect(cx_dip, shadow_pad + btn_y_in_pill, bw, btn_h);
        buttons.push(ToolbarBtn {
            px_rect: RECT {
                left: tex_x_px + (dip_r.x * dpi_scale).round() as i32,
                top: tex_y_px + (dip_r.y * dpi_scale).round() as i32,
                right: tex_x_px + (dip_r.right() * dpi_scale).round() as i32,
                bottom: tex_y_px + (dip_r.bottom() * dpi_scale).round() as i32,
            },
            dip_rect: dip_r,
            kind,
            label,
        });
        cx_dip += bw + gap;
    }

    ToolbarLayout {
        dpi_scale,
        toolbar_rect: RECT {
            left: bar_x_px,
            top: bar_y_px,
            right: bar_x_px + bar_w_px,
            bottom: bar_y_px + bar_h_px,
        },
        tex_origin: (tex_x_px, tex_y_px),
        tex_size: (tex_w_px, tex_h_px),
        pill_dip,
        sep_x_dip,
        buttons,
    }
}

fn pt_in_rect(r: RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

fn ensure_toolbar_texture(st: &mut SnipState) -> Option<&CachedTexture> {
    let hovered_idx = st
        .toolbar
        .buttons
        .iter()
        .position(|b| pt_in_rect(b.px_rect, st.cursor.0, st.cursor.1));
    let key = ToolbarCacheKey {
        scale_mode: st.scale_mode,
        mode: st.mode,
        magnifier: st.magnifier,
        hovered_idx,
        count: st.ocr.as_ref().map_or(0, InPlaceOcr::count),
        feedback: st.ocr.as_ref().and_then(InPlaceOcr::label),
    };

    if st.toolbar_cache.as_ref().is_some_and(|(k, _)| *k == key) {
        return st.toolbar_cache.as_ref().map(|(_, t)| t);
    }

    let (tw, th) = st.toolbar.tex_size;
    let pal = st.palette;
    let pill = st.toolbar.pill_dip;
    let sep_x = st.toolbar.sep_x_dip;
    let scale_mode = st.scale_mode;
    let mode = st.mode;
    let magnifier = st.magnifier;

    let bgra = st
        .gfx
        .offscreen(tw, th, st.toolbar.dpi_scale, |p| {
            // Soft 3-layer anti-aliased drop shadow
            p.fill(
                rect(pill.x - 5.0, pill.y - 2.0, pill.w + 10.0, pill.h + 10.0),
                27.0,
                Color::BLACK.alpha(0.08),
            );
            p.fill(
                rect(pill.x - 2.5, pill.y, pill.w + 5.0, pill.h + 6.0),
                25.0,
                Color::BLACK.alpha(0.14),
            );
            p.fill(
                rect(pill.x - 1.0, pill.y + 1.0, pill.w + 2.0, pill.h + 3.0),
                24.0,
                Color::BLACK.alpha(0.20),
            );

            // Smooth frosted glass pill body + subtle top sheen
            let body_top = pal
                .solid
                .mix(Color::WHITE, if pal.dark { 0.05 } else { 0.14 })
                .alpha(0.92);
            let body_bot = pal.solid.alpha(0.94);
            p.fill_gradient(
                pill,
                pill.h / 2.0,
                &[(0.0, body_top), (1.0, body_bot)],
                false,
            );
            p.stroke(
                pill,
                pill.h / 2.0,
                1.0,
                pal.accent
                    .mix(pal.text, 0.45)
                    .alpha(if pal.dark { 0.36 } else { 0.28 }),
            );

            // Vertical divider between scale modes and tools
            p.fill(
                rect(sep_x, pill.y + 11.0, 1.0, pill.h - 22.0),
                0.5,
                pal.line,
            );

            // Buttons
            for (idx, btn) in st.toolbar.buttons.iter().enumerate() {
                let active = match btn.kind {
                    ToolbarBtnKind::Scale(m) => mode == SnipMode::Capture && scale_mode == m,
                    ToolbarBtnKind::Ocr => mode == SnipMode::Ocr,
                    ToolbarBtnKind::Scroll => mode == SnipMode::Scroll,
                    ToolbarBtnKind::Magnifier => magnifier,
                    ToolbarBtnKind::CopySelected => key.count > 0,
                    ToolbarBtnKind::CopyAll => key.count == 0,
                    _ => false,
                };
                if btn.kind == ToolbarBtnKind::Clear && key.count == 0 {
                    continue;
                }
                let disabled = btn.kind == ToolbarBtnKind::CopySelected && key.count == 0;
                let hovered = !disabled && hovered_idx == Some(idx);

                if active {
                    let top = pal.accent.mix(Color::WHITE, 0.08);
                    let bot = pal.accent.mix(Color::BLACK, 0.08);
                    p.fill_gradient(
                        btn.dip_rect,
                        btn.dip_rect.h / 2.0,
                        &[(0.0, top), (1.0, bot)],
                        false,
                    );
                } else if hovered {
                    p.fill(btn.dip_rect, btn.dip_rect.h / 2.0, pal.glow);
                }

                let fg = if disabled {
                    pal.dim.alpha(0.65)
                } else if active {
                    pal.on_accent
                } else if hovered {
                    pal.text
                } else {
                    pal.text.alpha(0.88)
                };
                let selected_label;
                let label = match btn.kind {
                    ToolbarBtnKind::CopyAll => key.feedback.unwrap_or(btn.label),
                    ToolbarBtnKind::CopySelected => {
                        selected_label = format!("{} ({})", btn.label, key.count);
                        &selected_label
                    }
                    _ => btn.label,
                };
                p.text(
                    label,
                    btn.dip_rect,
                    TextStyle {
                        size: 13.0,
                        weight: if active { 600 } else { 500 },
                        align: Align::Center,
                        color: fg,
                        wrap: false,
                    },
                );
            }
        })
        .ok()?;

    st.toolbar_cache = Some((key, CachedTexture { w: tw, h: th, bgra }));
    st.toolbar_cache.as_ref().map(|(_, t)| t)
}

fn ensure_badge_texture<'a>(st: &'a mut SnipState, text: &str) -> Option<&'a CachedTexture> {
    if st.badge_cache.as_ref().is_some_and(|(t, _)| t == text) {
        return st.badge_cache.as_ref().map(|(_, tex)| tex);
    }

    let text_w = st.gfx.shared.measure(text, 12.0, 600, None).0;
    let pill_w = (text_w + 22.0).max(76.0);
    let pill_h = 26.0f32;
    let pad = 4.0f32;
    let tw = ((pill_w + pad * 2.0) * st.toolbar.dpi_scale).ceil() as u32;
    let th = ((pill_h + pad * 2.0) * st.toolbar.dpi_scale).ceil() as u32;
    let pal = st.palette;

    let bgra = st
        .gfx
        .offscreen(tw, th, st.toolbar.dpi_scale, |p| {
            let r = rect(pad, pad, pill_w, pill_h);
            p.fill(
                rect(r.x - 1.0, r.y + 1.0, r.w + 2.0, r.h + 2.0),
                14.0,
                Color::BLACK.alpha(0.24),
            );
            p.fill(r, pill_h / 2.0, pal.solid.alpha(0.92));
            p.stroke(r, pill_h / 2.0, 1.0, pal.accent.alpha(0.55));
            p.text(
                text,
                r,
                TextStyle {
                    size: 12.0,
                    weight: 600,
                    align: Align::Center,
                    color: pal.text,
                    wrap: false,
                },
            );
        })
        .ok()?;

    st.badge_cache = Some((text.to_string(), CachedTexture { w: tw, h: th, bgra }));
    st.badge_cache.as_ref().map(|(_, tex)| tex)
}

// OCR coordinates are already mapped to the original crop by the imaging crate.
// Clip every span before indexing the full virtual-screen backbuffer.
fn paint_highlights(
    dst: &mut [u8],
    width: i32,
    bounds: RECT,
    selection: &OcrSelection,
    accent: Color,
) {
    let rgb = [accent.b, accent.g, accent.r].map(|c| (c * 255.0) as u32);
    let mut highlight = |r: Rect, opacity: u32, edge: u32| {
        let x0 = (r.x.floor() as i32).max(bounds.left);
        let x1 = (r.right().ceil() as i32).min(bounds.right);
        let y0 = (r.y.floor() as i32).max(bounds.top);
        let y1 = (r.bottom().ceil() as i32).min(bounds.bottom);
        for y in y0..y1 {
            for x in x0..x1 {
                let a = if x == x0 || x == x1 - 1 || y == y0 || y == y1 - 1 {
                    edge
                } else {
                    opacity
                };
                let off = (y as usize * width as usize + x as usize) * 4;
                for c in 0..3 {
                    dst[off + c] = ((dst[off + c] as u32 * (256 - a) + rgb[c] * a) >> 8) as u8;
                }
            }
        }
    };
    for (i, word) in selection.words.iter().enumerate() {
        let (fill, line) = if selection.selected[i] {
            (115, 255)
        } else if selection.hovered_word == Some(i) {
            (72, 210)
        } else {
            (22, 110)
        };
        highlight(word.rect, fill, line);
    }
    if let Some(r) = selection.marquee() {
        highlight(r, 35, 225);
    }
}

fn paint_snipper(hwnd: HWND, st: &mut SnipState) {
    let w = st.frozen.width as i32;
    let h = st.frozen.height as i32;

    if st.backbuffer.is_none() {
        st.backbuffer = Backbuffer::new(w, h);
    }

    // Prepare cached anti-aliased textures before borrowing backbuffer mutably
    let hide_bar = st.dragging
        && st.curr.1 < st.toolbar.toolbar_rect.bottom + (24.0 * st.toolbar.dpi_scale) as i32;
    if !hide_bar {
        let _ = ensure_toolbar_texture(st);
    }

    let sel_info = if let Some(ocr) = &st.ocr {
        let r = ocr.bounds;
        Some((r.left, r.top, r.right, r.bottom))
    } else if st.dragging {
        let x1 = st.start.0.min(st.curr.0).clamp(0, w);
        let y1 = st.start.1.min(st.curr.1).clamp(0, h);
        let x2 = st.start.0.max(st.curr.0).clamp(0, w);
        let y2 = st.start.1.max(st.curr.1).clamp(0, h);
        let sw = x2 - x1;
        let sh = y2 - y1;
        if sw > 0 && sh > 0 {
            let factor = effective_scale_for(sw as u32, sh as u32, st.scale_mode);
            let badge_text = match st.mode {
                SnipMode::Ocr => format!("OCR  {}×{}", sw, sh),
                SnipMode::Scroll => format!("Kaydır  {}×{}", sw, sh),
                SnipMode::Capture => {
                    if factor > 1 {
                        format!(
                            "{}×{} → {}×{} ({}×)",
                            sw,
                            sh,
                            sw * factor as i32,
                            sh * factor as i32,
                            factor
                        )
                    } else {
                        format!("{}×{}", sw, sh)
                    }
                }
            };
            let _ = ensure_badge_texture(st, &badge_text);
            Some((x1, y1, x2, y2))
        } else {
            None
        }
    } else {
        None
    };

    let Some(ref mut bb) = st.backbuffer else {
        unsafe {
            let _ = ValidateRect(Some(hwnd), None);
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        return;
    };

    // 1. Copy dimmed full screen into persistent backbuffer
    let dst = bb.as_slice_mut();
    dst.copy_from_slice(&st.dimmed);

    // 2. Copy undimmed selection rows directly from frozen image
    if let Some((x1, y1, x2, y2)) = sel_info {
        let row_bytes = ((x2 - x1) as usize) * 4;
        let stride = (w as usize) * 4;
        for y in y1..y2 {
            let off = (y as usize) * stride + (x1 as usize) * 4;
            dst[off..off + row_bytes].copy_from_slice(&st.frozen.data[off..off + row_bytes]);
        }

        // Composite anti-aliased Smooth dimension badge
        if let Some(ocr) = &st.ocr {
            if let Some(selection) = &ocr.selection {
                paint_highlights(dst, w, ocr.bounds, selection, st.palette.accent);
            }
        } else if let Some((_, ref tex)) = st.badge_cache {
            let bw = tex.w as i32;
            let bh = tex.h as i32;
            let bx = (x1 - 4).clamp(6, (w - bw - 6).max(6));
            let by = if y1 >= bh + 6 { y1 - bh - 4 } else { y2 + 4 }.clamp(6, (h - bh - 6).max(6));
            alpha_blend_bgra(dst, w, h, bx, by, tex);
        }
    }

    // 3. Composite anti-aliased Smooth floating toolbar
    if !hide_bar {
        if let Some((_, ref tex)) = st.toolbar_cache {
            alpha_blend_bgra(
                dst,
                w,
                h,
                st.toolbar.tex_origin.0,
                st.toolbar.tex_origin.1,
                tex,
            );
        }
    }

    unsafe {
        let mem_dc = bb.dc;
        let accent_cr = colorref_from_smooth(st.palette.accent);

        // Crisp 2px accent selection rectangle
        if let Some((x1, y1, x2, y2)) = sel_info {
            let pen = CreatePen(PS_SOLID, 2, accent_cr);
            let old_pen = SelectObject(mem_dc, HGDIOBJ(pen.0));
            let old_brush = SelectObject(mem_dc, GetStockObject(NULL_BRUSH));
            let _ = Rectangle(mem_dc, x1, y1, x2, y2);
            SelectObject(mem_dc, old_brush);
            SelectObject(mem_dc, old_pen);
            let _ = DeleteObject(HGDIOBJ(pen.0));
        }

        // 4. Optional pixel magnifier loupe near cursor (M key — intentionally crisp nearest-neighbor)
        if st.magnifier && st.ocr.is_none() {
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
            let patch = 25i32;
            let zoom_px = (150.0 * st.toolbar.dpi_scale).round() as i32;
            let (cx, cy) = st.cursor;
            let lx = if cx + zoom_px + 28 < w {
                cx + 22
            } else {
                cx - zoom_px - 22
            }
            .clamp(8, (w - zoom_px - 8).max(8));
            let ly = if cy + zoom_px + 28 < h {
                cy + 22
            } else {
                cy - zoom_px - 22
            }
            .clamp(8, (h - zoom_px - 8).max(8));
            let sx = (cx - patch / 2).clamp(0, (w - patch).max(0));
            let sy = (cy - patch / 2).clamp(0, (h - patch).max(0));
            let _ = SetStretchBltMode(mem_dc, COLORONCOLOR);
            let _ = StretchDIBits(
                mem_dc,
                lx,
                ly,
                zoom_px,
                zoom_px,
                sx,
                h - (sy + patch),
                patch,
                patch,
                Some(st.frozen.data.as_ptr() as *const _),
                &bmi,
                DIB_RGB_COLORS,
                SRCCOPY,
            );
            let pen = CreatePen(PS_SOLID, 2, accent_cr);
            let op = SelectObject(mem_dc, HGDIOBJ(pen.0));
            let ob = SelectObject(mem_dc, GetStockObject(NULL_BRUSH));
            let _ = Rectangle(mem_dc, lx, ly, lx + zoom_px, ly + zoom_px);
            let _ = MoveToEx(mem_dc, lx + zoom_px / 2, ly, None);
            let _ = LineTo(mem_dc, lx + zoom_px / 2, ly + zoom_px);
            let _ = MoveToEx(mem_dc, lx, ly + zoom_px / 2, None);
            let _ = LineTo(mem_dc, lx + zoom_px, ly + zoom_px / 2);
            SelectObject(mem_dc, ob);
            SelectObject(mem_dc, op);
            let _ = DeleteObject(HGDIOBJ(pen.0));
        }

        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        let _ = BitBlt(hdc, 0, 0, w, h, Some(mem_dc), 0, 0, SRCCOPY);
        let _ = EndPaint(hwnd, &ps);
    }
}

/// Prepared off the UI thread, without any compositor or window handles.
pub struct SnipFrame {
    frozen: BgraImage,
    dimmed: Vec<u8>,
    v_rect: VirtualRect,
}

impl SnipFrame {
    pub fn new(frozen: BgraImage, v_rect: VirtualRect) -> Self {
        // Precompute dimmed background once (~55% brightness)
        let mut dimmed = frozen.data.clone();
        for px in dimmed.as_chunks_mut::<4>().0 {
            px[0] = ((px[0] as u16 * 140) >> 8) as u8;
            px[1] = ((px[1] as u16 * 140) >> 8) as u8;
            px[2] = ((px[2] as u16 * 140) >> 8) as u8;
            px[3] = 255;
        }

        Self {
            frozen,
            dimmed,
            v_rect,
        }
    }
}

impl SnipState {
    fn new(
        gfx: &Rc<Gfx>,
        frame: SnipFrame,
        palette: Palette,
        settings: &Settings,
        initial_mode: SnipMode,
    ) -> Self {
        let SnipFrame {
            frozen,
            dimmed,
            v_rect,
        } = frame;
        Self {
            gfx: gfx.clone(),
            frozen,
            dimmed,
            v_rect,
            palette,
            backbuffer: None,
            scale_mode: ScaleMode::from_setting_str(&settings.scale),
            mode: initial_mode,
            magnifier: settings.magnifier,
            direct: settings.ocr_mode == OcrMode::Direct,
            ocr: None,
            dragging: false,
            start: (0, 0),
            curr: (0, 0),
            cursor: (0, 0),
            toolbar: build_toolbar(v_rect, false),
            toolbar_cache: None,
            badge_cache: None,
            result: None,
            done: false,
        }
    }

    fn layout(&mut self) {
        let mut l = build_toolbar(self.v_rect, self.ocr.is_some());
        // Keep top-row words reachable when the crop crosses the toolbar.
        if let Some(o) = &self.ocr {
            let bar = l.toolbar_rect;
            if o.bounds.top < bar.bottom
                && o.bounds.bottom > bar.top
                && o.bounds.left < bar.right
                && o.bounds.right > bar.left
            {
                let gap = (10.0 * l.dpi_scale) as i32;
                let dy = o.bounds.bottom + gap - bar.top;
                if bar.bottom + dy + gap <= self.v_rect.height {
                    l.toolbar_rect.top += dy;
                    l.toolbar_rect.bottom += dy;
                    l.tex_origin.1 += dy;
                    for b in &mut l.buttons {
                        b.px_rect.top += dy;
                        b.px_rect.bottom += dy;
                    }
                }
            }
        }
        self.toolbar = l;
        self.toolbar_cache = None;
        self.badge_cache = None;
    }

    fn button(&mut self, kind: ToolbarBtnKind) {
        match kind {
            ToolbarBtnKind::Scale(scale) => {
                self.scale_mode = scale;
                self.mode = SnipMode::Capture;
            }
            ToolbarBtnKind::Ocr => {
                self.mode = if self.mode == SnipMode::Ocr {
                    SnipMode::Capture
                } else {
                    SnipMode::Ocr
                }
            }
            ToolbarBtnKind::Scroll => {
                self.mode = if self.mode == SnipMode::Scroll {
                    SnipMode::Capture
                } else {
                    SnipMode::Scroll
                }
            }
            ToolbarBtnKind::Magnifier => self.magnifier = !self.magnifier,
            ToolbarBtnKind::Close => self.done = true,
            ToolbarBtnKind::Back => {
                self.ocr = None;
                self.layout();
            }
            ToolbarBtnKind::CopyAll | ToolbarBtnKind::CopySelected | ToolbarBtnKind::Clear => {
                let Some(o) = &mut self.ocr else { return };
                if kind == ToolbarBtnKind::CopyAll {
                    o.copy(true);
                } else if o.count() > 0 {
                    if kind == ToolbarBtnKind::Clear {
                        if let Some(sel) = &mut o.selection {
                            sel.clear_selection();
                        }
                    } else {
                        o.copy(false);
                    }
                }
            }
        }
    }

    fn pointer_down(&mut self, x: i32, y: i32, double: bool) -> bool {
        if pt_in_rect(self.toolbar.toolbar_rect, x, y) {
            if let Some(btn) = self
                .toolbar
                .buttons
                .iter()
                .find(|b| pt_in_rect(b.px_rect, x, y))
            {
                self.button(btn.kind);
            }
            return false;
        }
        if let Some(o) = &mut self.ocr {
            if let Some(sel) = &mut o.selection {
                if pt_in_rect(o.bounds, x, y) {
                    sel.begin(x as f32, y as f32, double);
                    return sel.drag_mode != DragMode::None;
                }
                sel.clear_selection();
            }
            return false;
        }
        self.dragging = true;
        self.start = (x, y);
        self.curr = (x, y);
        true
    }

    fn pointer_up(&mut self, x: i32, y: i32) {
        if let Some(sel) = self.ocr.as_mut().and_then(|o| o.selection.as_mut()) {
            if sel.drag_mode != DragMode::None {
                sel.pointer(x as f32, y as f32);
                sel.drag_mode = DragMode::None;
            }
            return;
        }
        if !self.dragging {
            return;
        }
        self.dragging = false;
        let left = self.start.0.min(x).clamp(0, self.frozen.width as i32);
        let top = self.start.1.min(y).clamp(0, self.frozen.height as i32);
        let right = self.start.0.max(x).clamp(0, self.frozen.width as i32);
        let bottom = self.start.1.max(y).clamp(0, self.frozen.height as i32);
        let (w, h) = (right - left, bottom - top);
        if w < 4 || h < 4 {
            return;
        }
        if self.mode == SnipMode::Scroll {
            self.result = Some(SnipResult::Scroll(
                self.v_rect.left + left,
                self.v_rect.top + top,
                w,
                h,
            ));
            self.done = true;
            return;
        }
        let Ok(img) = self
            .frozen
            .crop(left as u32, top as u32, w as u32, h as u32)
        else {
            return;
        };
        if self.mode == SnipMode::Capture {
            self.result = Some(SnipResult::Capture(img, self.scale_mode));
            self.done = true;
        } else {
            self.ocr = Some(InPlaceOcr {
                bounds: RECT {
                    left,
                    top,
                    right,
                    bottom,
                },
                scan: Some(jobs::spawn(move || {
                    recognize_text(&img).map_err(|e| e.to_string())
                })),
                selection: None,
                copying: None,
                feedback: None,
            });
            self.layout();
        }
    }

    fn key(&mut self, vk: u32, ctrl: bool) {
        if vk == 0x1b {
            self.done = true;
            return;
        }
        if let Some(o) = &mut self.ocr {
            if ctrl && vk == b'A' as u32 {
                if let Some(sel) = &mut o.selection {
                    sel.select_all();
                }
            } else if ctrl && vk == b'C' as u32 {
                o.copy(false);
            }
            return;
        }
        match vk {
            0x31..=0x35 | 0x61..=0x65 => {
                let idx = (vk & 0xf) as usize - 1;
                self.button(ToolbarBtnKind::Scale(ScaleMode::ALL[idx]));
            }
            0x4f => self.button(ToolbarBtnKind::Ocr),
            0x53 => self.button(ToolbarBtnKind::Scroll),
            0x4d => self.button(ToolbarBtnKind::Magnifier),
            _ => {}
        }
    }
}

fn finished() -> bool {
    ACTIVE_SNIP.with_borrow(|slot| slot.as_ref().is_none_or(|st| st.done))
}

unsafe fn close_snipper(hwnd: HWND) {
    if !IsWindow(Some(hwnd)).as_bool() {
        return;
    }
    let _ = ShowWindow(hwnd, SW_HIDE);
    if GetCapture() == hwnd {
        let _ = ReleaseCapture();
    }
    // Only remove messages for this hidden overlay. Never consume other
    // windows' input, IPC wakeups or the thread's quit signal.
    let mut pending = MSG::default();
    let _ = ValidateRect(Some(hwnd), None);
    // Paint/timer messages can be synthesized repeatedly, so drain only queued
    // input and put a hard bound on teardown even under continuous input.
    for _ in 0..64 {
        if !PeekMessageW(
            &mut pending,
            Some(hwnd),
            WM_KEYFIRST,
            WM_MOUSELAST,
            PM_REMOVE,
        )
        .as_bool()
        {
            break;
        }
        if pending.message == WM_QUIT {
            PostQuitMessage(pending.wParam.0 as i32);
            break;
        }
    }
    let _ = DestroyWindow(hwnd);
}

unsafe extern "system" fn snip_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let x = (lparam.0 & 0xffff) as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xffff) as i16 as i32;
    match msg {
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            ACTIVE_SNIP.with_borrow_mut(|slot| {
                if let Some(st) = slot {
                    paint_snipper(hwnd, st);
                }
            });
            return LRESULT(0);
        }
        WM_MOUSEMOVE => {
            let cursor = ACTIVE_SNIP.with_borrow_mut(|slot| {
                let Some(st) = slot else { return IDC_ARROW };
                st.cursor = (x, y);
                if st.dragging {
                    st.curr = (x, y);
                }
                let bar = !st.dragging && pt_in_rect(st.toolbar.toolbar_rect, x, y);
                if let Some(o) = &mut st.ocr {
                    if let Some(sel) = &mut o.selection {
                        sel.pointer(x as f32, y as f32);
                        if !bar
                            && (sel.hovered_word.is_some()
                                || matches!(sel.drag_mode, DragMode::WordRange(_)))
                        {
                            return IDC_IBEAM;
                        }
                    }
                    if !bar {
                        return IDC_ARROW;
                    }
                }
                if bar {
                    IDC_HAND
                } else {
                    IDC_CROSS
                }
            });
            if let Ok(c) = LoadCursorW(None, cursor) {
                SetCursor(Some(c));
            }
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let capture = ACTIVE_SNIP.with_borrow_mut(|slot| {
                slot.as_mut()
                    .is_some_and(|st| st.pointer_down(x, y, msg == WM_LBUTTONDBLCLK))
            });
            if capture && GetCapture() != hwnd {
                SetCapture(hwnd);
            }
        }
        WM_LBUTTONUP => {
            ACTIVE_SNIP.with_borrow_mut(|slot| {
                if let Some(st) = slot {
                    st.pointer_up(x, y);
                }
            });
            // ReleaseCapture synchronously re-enters via WM_CAPTURECHANGED.
            // The RefCell borrow must be gone by then.
            if GetCapture() == hwnd {
                let _ = ReleaseCapture();
            }
        }
        WM_CAPTURECHANGED | WM_CANCELMODE => {
            ACTIVE_SNIP.with_borrow_mut(|slot| {
                if let Some(st) = slot {
                    st.dragging = false;
                    if let Some(sel) = st.ocr.as_mut().and_then(|o| o.selection.as_mut()) {
                        sel.drag_mode = DragMode::None;
                    }
                }
            });
            if msg == WM_CANCELMODE && GetCapture() == hwnd {
                let _ = ReleaseCapture();
            }
            let _ = InvalidateRect(Some(hwnd), None, false);
            return LRESULT(0);
        }
        WM_RBUTTONUP | WM_CLOSE => ACTIVE_SNIP.with_borrow_mut(|slot| {
            if let Some(st) = slot {
                st.done = true;
            }
        }),
        WM_KEYDOWN | WM_SYSKEYDOWN if msg == WM_KEYDOWN || wparam.0 == 0x1b => {
            ACTIVE_SNIP.with_borrow_mut(|slot| {
                if let Some(st) = slot {
                    st.key(wparam.0 as u32, GetKeyState(VK_CONTROL.0 as i32) < 0);
                }
            });
        }
        _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
    }
    if finished() {
        close_snipper(hwnd);
    } else {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
    LRESULT(0)
}

/// Runs a modal region selection overlay over the entire virtual screen and returns the cropped image.
pub fn run_region_snipper(
    gfx: &Rc<Gfx>,
    frame: SnipFrame,
    palette: Palette,
    settings: &Settings,
    initial_mode: SnipMode,
) -> Option<SnipResult> {
    if ACTIVE_SNIP.with_borrow(Option::is_some) {
        return None;
    }
    ensure_snip_class();

    let v_rect = frame.v_rect;
    ACTIVE_SNIP.with_borrow_mut(|slot| {
        *slot = Some(SnipState::new(gfx, frame, palette, settings, initial_mode));
    });

    let hwnd = unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            SNIP_CLASS,
            w!("UltraSS Bölge Seçici"),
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
    };
    let Ok(hwnd) = hwnd else {
        ACTIVE_SNIP.with_borrow_mut(Option::take);
        return None;
    };

    unsafe {
        let _ = SetForegroundWindow(hwnd);
        let _ = UpdateWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
        let mut msg = MSG::default();
        while IsWindow(Some(hwnd)).as_bool() && !finished() {
            let (redraw, waiting) = ACTIVE_SNIP.with_borrow_mut(|slot| {
                let Some(st) = slot else {
                    return (false, false);
                };
                let Some(ocr) = &mut st.ocr else {
                    return (false, false);
                };
                let before = ocr.label();
                if let Some(res) = ocr.poll(st.direct) {
                    st.result = Some(SnipResult::Ocr(res));
                    st.done = true;
                }
                (before != ocr.label(), ocr.label().is_some())
            });
            if finished() {
                break;
            }
            if redraw {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            if PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    PostQuitMessage(msg.wParam.0 as i32);
                    break;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            } else if !finished() && IsWindow(Some(hwnd)).as_bool() {
                MsgWaitForMultipleObjectsEx(
                    None,
                    if waiting { 80 } else { u32::MAX },
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                );
            }
        }
        if IsWindow(Some(hwnd)).as_bool() {
            close_snipper(hwnd);
        }
    }

    ACTIVE_SNIP.with_borrow_mut(|slot| slot.take().and_then(|s| s.result))
}

#[test]
fn closing_overlay_preserves_unrelated_thread_messages() {
    unsafe {
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!(""),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        )
        .unwrap();
        let tid = windows::Win32::System::Threading::GetCurrentThreadId();
        PostThreadMessageW(tid, WM_APP + 77, WPARAM(5), LPARAM(0)).unwrap();
        PostMessageW(Some(hwnd), WM_MOUSEMOVE, WPARAM(0), LPARAM(0)).unwrap();
        close_snipper(hwnd);
        assert!(!IsWindow(Some(hwnd)).as_bool());
        let mut msg = MSG::default();
        assert!(PeekMessageW(&mut msg, None, WM_APP + 77, WM_APP + 77, PM_REMOVE).as_bool());
        assert_eq!(msg.wParam.0, 5);
    }
}

#[test]
fn native_overlay_handles_capture_loss_cancel_and_all_exit_paths() {
    use crate::compositor::UiRuntime;
    let rt = UiRuntime::new().unwrap();
    ensure_snip_class();
    let palette = Palette::new(true, smooth_shapes::color::rgb(0x7aa2f7), 0.5);
    let vr = VirtualRect {
        left: -320,
        top: -240,
        width: 320,
        height: 240,
    };
    let xy = |x: i32, y: i32| LPARAM((x | (y << 16)) as isize);
    for end in [WM_LBUTTONUP, WM_RBUTTONUP, WM_KEYDOWN] {
        let frame = SnipFrame::new(BgraImage::new_solid(320, 240, 24, 48, 80, 255), vr);
        let state = SnipState::new(
            &rt.gfx,
            frame,
            palette,
            &Settings::default(),
            SnipMode::Capture,
        );
        ACTIVE_SNIP.with_borrow_mut(|slot| *slot = Some(state));
        unsafe {
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                SNIP_CLASS,
                w!(""),
                WS_POPUP,
                0,
                0,
                320,
                240,
                None,
                None,
                Some(GetModuleHandleW(None).unwrap().into()),
                None,
            )
            .unwrap();
            for cancel in [WM_CANCELMODE, WM_CAPTURECHANGED] {
                SendMessageW(hwnd, WM_LBUTTONDOWN, None, Some(xy(10, 180)));
                assert!(ACTIVE_SNIP.with_borrow(|s| s.as_ref().unwrap().dragging));
                if cancel == WM_CAPTURECHANGED {
                    // ReleaseCapture delivers WM_CAPTURECHANGED synchronously.
                    ReleaseCapture().unwrap();
                } else {
                    SendMessageW(hwnd, cancel, None, None);
                }
                assert!(!ACTIVE_SNIP.with_borrow(|s| s.as_ref().unwrap().dragging));
            }
            SendMessageW(hwnd, WM_LBUTTONDOWN, None, Some(xy(10, 180)));
            assert!(
                ACTIVE_SNIP.with_borrow(|s| s.as_ref().unwrap().dragging),
                "end={end}"
            );
            SendMessageW(hwnd, end, Some(WPARAM(0x1b)), Some(xy(110, 220)));
            assert!(
                finished(),
                "end={end}, dragging={}, captured={:?}",
                ACTIVE_SNIP.with_borrow(|s| s.as_ref().unwrap().dragging),
                GetCapture()
            );
            assert!(!IsWindow(Some(hwnd)).as_bool());
        }
        let state = ACTIVE_SNIP.with_borrow_mut(Option::take).unwrap();
        match state.result {
            Some(SnipResult::Capture(img, _)) => {
                assert_eq!(end, WM_LBUTTONUP);
                assert_eq!((img.width, img.height), (100, 40));
            }
            None => assert_ne!(end, WM_LBUTTONUP),
            _ => panic!("unexpected capture result"),
        }
    }
    rt.shutdown();
}

#[test]
fn interactive_ocr_switches_toolbar_without_starting_a_copy() {
    use crate::compositor::UiRuntime;
    use ultrass_imaging::ocr::{OcrBackend, OcrLine, OcrRect, OcrWord};
    let rt = UiRuntime::new().unwrap();
    let vr = VirtualRect {
        left: -400,
        top: 0,
        width: 400,
        height: 300,
    };
    let frame = SnipFrame::new(BgraImage::new_solid(400, 300, 45, 45, 45, 255), vr);
    let palette = Palette::new(true, smooth_shapes::color::rgb(0x7aa2f7), 0.5);
    let mut st = SnipState::new(&rt.gfx, frame, palette, &Settings::default(), SnipMode::Ocr);
    let scan = jobs::spawn(|| {
        let r = OcrRect {
            x: 12.,
            y: 4.,
            w: 16.,
            h: 14.,
        };
        let word = OcrWord {
            text: "test".into(),
            rect: r,
        };
        let line = OcrLine {
            words: vec![word],
            text: "test".into(),
            rect: r,
        };
        Ok(OcrOutcome {
            text: "test".into(),
            lines: vec![line],
            angle: 0.,
            backend: OcrBackend::NativeWinRt,
        })
    });
    st.ocr = Some(InPlaceOcr {
        bounds: RECT {
            left: 44,
            top: 235,
            right: 300,
            bottom: 295,
        },
        scan: Some(scan),
        selection: None,
        copying: None,
        feedback: None,
    });
    st.layout();
    assert_eq!(st.toolbar.buttons.len(), 5);
    assert_eq!(st.ocr.as_ref().unwrap().label(), Some("Metin taranıyor…"));
    assert!(ensure_toolbar_texture(&mut st).is_some());
    let o = st.ocr.as_mut().unwrap();
    let start = Instant::now();
    while o.scan.is_some() {
        assert!(o.poll(false).is_none());
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::yield_now();
    }
    assert!(st.pointer_down(60, 243, false));
    st.pointer_up(60, 243);
    assert_eq!(st.ocr.as_ref().unwrap().count(), 1);
    assert!(ensure_toolbar_texture(&mut st).is_some());
    st.button(ToolbarBtnKind::Clear);
    assert_eq!(st.ocr.as_ref().unwrap().count(), 0);
    st.button(ToolbarBtnKind::CopySelected);
    assert!(st.ocr.as_ref().unwrap().copying.is_none());
    st.button(ToolbarBtnKind::Back);
    assert!(st.ocr.is_none() && !st.done);
    assert_eq!(st.toolbar.buttons.len(), 8);
    drop(st);
    rt.shutdown();
}

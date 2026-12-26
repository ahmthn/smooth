//! Smooth Glass Main Dashboard (Yakalama, Geçmiş, Ayarlar) with live Smooth theme customizer.

use crate::capture_controller::Request;
use crate::compositor::GlassSurface;
use crate::editor_window::run_annotation_editor;
use crate::pin_window::open_pin_window;
use crate::theme::{ThemeState, PRESETS};
use crate::widgets::{rect_has, HitAction, HitZone, PrefToggle, UiCtx};
use smooth_compose::{Bitmap, Gfx};
use smooth_shapes::{rect, Rect};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::Once;
use ultrass_imaging::capture::{enumerate_monitors, MonitorInfo};
use ultrass_imaging::codecs::{
    format_file_size, list_recent_captures, CaptureFormat, RecentCapture,
};
use ultrass_imaging::superres::ScaleMode;
use ultrass_imaging::BgraImage;
use ultrass_platform::icons::{apply_window_icon, load_app_icons};
use ultrass_platform::shell_helpers::{open_in_shell, pick_folder_dialog};
use ultrass_protocol::ToolCommand;
use ultrass_storage::{OcrMode, Settings};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
use windows::Win32::UI::WindowsAndMessaging::*;

static REGISTER_DASH_CLASS: Once = Once::new();
const DASH_CLASS: PCWSTR = w!("UltraSS_SmoothDashboard");

pub const DASH_LOGICAL_W: f32 = 940.0;
pub const DASH_LOGICAL_H: f32 = 620.0;
const SIDEBAR_W: f32 = 192.0;

const DELAYS: &[&str] = &["0 sn (Anında)", "3 sn", "5 sn", "10 sn"];
const DELAY_LABELS: &[&str] = &["Anında", "3 sn", "5 sn", "10 sn"];

#[derive(Clone, Debug)]
pub enum DashEvent {
    DpiChanged(f32),
    MouseMove(i32, i32),
    MouseLeave,
    MouseDown(i32, i32),
    MouseUp(i32, i32),
    SettingChange,
    Closed,
}

thread_local! {
    static LIVE_WINDOW: RefCell<std::rc::Weak<RefCell<DashboardWindow>>> = const { RefCell::new(std::rc::Weak::new()) };
    static DASH_EVENTS: RefCell<Vec<DashEvent>> = const { RefCell::new(Vec::new()) };
}

fn push_dash_ev(ev: DashEvent) {
    DASH_EVENTS.with_borrow_mut(|q| q.push(ev));
}

pub fn drain_dash_events() -> Vec<DashEvent> {
    DASH_EVENTS.with_borrow_mut(std::mem::take)
}

unsafe extern "system" fn dash_wndproc(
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
                if let Some(window) = LIVE_WINDOW.with_borrow(|w| w.upgrade()) {
                    if let Ok(mut live) = window.try_borrow_mut() {
                        if live.hwnd == hwnd {
                            live.handle_event(DashEvent::DpiChanged(scale));
                            return LRESULT(0);
                        }
                    }
                }
                push_dash_ev(DashEvent::DpiChanged(scale));
                let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            use windows::Win32::UI::Input::KeyboardAndMouse::{
                TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
            };
            let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                ..Default::default()
            });
            push_dash_ev(DashEvent::MouseMove(x, y));
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            push_dash_ev(DashEvent::MouseLeave);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            push_dash_ev(DashEvent::MouseDown(x, y));
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            push_dash_ev(DashEvent::MouseUp(x, y));
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            push_dash_ev(DashEvent::SettingChange);
            LRESULT(0)
        }
        WM_CLOSE => {
            push_dash_ev(DashEvent::Closed);
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn ensure_dash_class() {
    REGISTER_DASH_CLASS.call_once(|| unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        let (big, small) = load_app_icons();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(dash_wndproc),
            hInstance: hinst.into(),
            hIcon: big,
            hIconSm: small,
            hCursor: cursor,
            lpszClassName: DASH_CLASS,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
    });
}

fn option_hint(action: &HitAction) -> Option<&'static str> {
    Some(match action {
        HitAction::SelectScale(i) => match ScaleMode::ALL.get(*i)? {
            ScaleMode::Original1x => "Orijinal boyutu korur. En hızlı seçenektir.",
            ScaleMode::Sharp2x => "Bikübik filtreyle 2 kat büyütür ve keskinleştirir.",
            ScaleMode::UltraSharp4x => "Yakınlaştırmada net yazı için 4 kat büyütür. Önerilen.",
            ScaleMode::ExtraSharp8x => "Küçük ayrıntıları 8 kat büyütür. Dosya boyutu artar.",
            ScaleMode::Nearest4x => "Piksel sanatı için pikselleri yumuşatmadan büyütür.",
        },
        HitAction::SelectFormat(i) => match CaptureFormat::ALL.get(*i)? {
            CaptureFormat::Png => "Kayıpsız sıkıştırma. Ekran görüntüleri için önerilir.",
            CaptureFormat::Bmp => "Sıkıştırmasız ham görüntü. Daha fazla yer kaplar.",
            CaptureFormat::Tiff => "Arşiv ve baskı için kayıpsız görüntü saklar.",
            CaptureFormat::Svg => "PNG görüntüsünü SVG içine gömer. Pikseller korunur.",
        },
        _ => return None,
    })
}

pub struct DashboardWindow {
    pub hwnd: HWND,
    pub surface: GlassSurface,
    pub gfx: Rc<Gfx>,
    pub settings: Settings,
    pub theme: ThemeState,
    pub active_tab: usize, // 0=Yakalama, 1=Geçmiş, 2=Ayarlar
    pub status_text: String,
    pub status_ok: bool,
    pub hover: Option<(f32, f32)>,
    pub hits: Vec<HitZone>,
    pub dragging_slider: bool,
    pub slider_rect: Rect,
    pub monitors: Vec<MonitorInfo>,
    pub monitor_idx: usize, // 0 = Tüm Ekranlar, 1.. = individual monitors
    pub recent: Vec<RecentCapture>,
    pub last_image: Option<Arc<BgraImage>>,
    pub last_preview: Option<Rc<Bitmap>>,
    pub last_saved_path: Option<PathBuf>,
    pub pending: Option<Request>,
    pub should_close: bool,
    pub settings_dirty: bool,
}

impl DashboardWindow {
    pub fn into_live(self) -> Rc<RefCell<Self>> {
        let window = Rc::new(RefCell::new(self));
        LIVE_WINDOW.with_borrow_mut(|slot| *slot = Rc::downgrade(&window));
        window
    }

    pub fn open(gfx: &Rc<Gfx>, settings: Settings) -> Result<Self, windows::core::Error> {
        ensure_dash_class();
        let theme = ThemeState::from_settings(&settings);

        let hwnd = unsafe {
            let hinst = GetModuleHandleW(None)?;
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_NOREDIRECTIONBITMAP,
                DASH_CLASS,
                w!("UltraSS"),
                WS_POPUP | WS_CLIPCHILDREN,
                120,
                80,
                1000,
                680,
                None,
                None,
                Some(hinst.into()),
                None,
            )?
        };
        apply_window_icon(hwnd);

        let surface = GlassSurface::attach(
            gfx,
            hwnd,
            DASH_LOGICAL_W,
            DASH_LOGICAL_H,
            18.0,
            &theme.palette,
        )?;
        let (win_w, win_h) = surface.total_window_px();

        // Center on primary monitor
        unsafe {
            let sw = GetSystemMetrics(SM_CXSCREEN);
            let sh = GetSystemMetrics(SM_CYSCREEN);
            let x = ((sw - win_w) / 2).max(0);
            let y = ((sh - win_h) / 2).max(0);
            let _ = SetWindowPos(hwnd, None, x, y, win_w, win_h, SWP_SHOWWINDOW);
            let _ = SetForegroundWindow(hwnd);
        }

        let recent = list_recent_captures(&PathBuf::from(&settings.folder), 12);
        let monitors = enumerate_monitors();

        let mut dash = Self {
            hwnd,
            surface,
            gfx: gfx.clone(),
            settings,
            theme,
            active_tab: 0,
            status_text: "Hazır · Smooth Ekran Araçları".to_string(),
            status_ok: true,
            hover: None,
            hits: Vec::new(),
            dragging_slider: false,
            slider_rect: rect(0.0, 0.0, 0.0, 0.0),
            monitors,
            monitor_idx: 0,
            recent,
            last_image: None,
            last_preview: None,
            last_saved_path: None,
            pending: None,
            should_close: false,
            settings_dirty: false,
        };
        dash.paint();
        Ok(dash)
    }

    pub fn bring_to_front(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOW);
            let _ = SetForegroundWindow(self.hwnd);
        }
    }

    pub fn save_settings(&mut self) {
        if self.settings.save_default().is_ok() {
            self.settings_dirty = true;
        }
    }

    pub fn set_status(&mut self, msg: impl Into<String>, ok: bool) {
        self.status_text = msg.into();
        self.status_ok = ok;
    }

    pub(crate) fn update_preview_shared(
        &mut self,
        img: Arc<BgraImage>,
        thumb: BgraImage,
        path: Option<PathBuf>,
    ) {
        self.last_preview = Some(Bitmap::new(thumb.width, thumb.height, thumb.data));
        self.last_image = Some(img);
        self.last_saved_path = path;
    }

    pub fn handle_event(&mut self, ev: DashEvent) {
        match ev {
            DashEvent::DpiChanged(scale) => {
                if self.surface.apply_dpi(scale).is_ok() {
                    self.hover = None;
                    self.paint();
                }
            }
            DashEvent::MouseMove(px, py) => {
                let (lx, ly) = self.surface.client_to_logical(px, py);
                self.hover = Some((lx, ly));
                if self.dragging_slider && self.slider_rect.w > 1.0 {
                    let t = ((lx - self.slider_rect.x) / self.slider_rect.w).clamp(0.0, 1.0);
                    let strength = 0.30 + t * 0.65;
                    if (strength - self.settings.glass_strength).abs() > 0.01 {
                        self.settings.glass_strength = strength;
                        self.theme.recompute(&self.settings);
                        let _ = self.surface.update_palette(&self.gfx, &self.theme.palette);
                    }
                }
                // Update cursor
                let hand = self
                    .hits
                    .iter()
                    .rev()
                    .find(|z| rect_has(z.rect, lx, ly))
                    .is_some_and(|z| z.hand_cursor);
                unsafe {
                    if let Ok(c) = LoadCursorW(None, if hand { IDC_HAND } else { IDC_ARROW }) {
                        SetCursor(Some(c));
                    }
                }
                self.paint();
            }
            DashEvent::MouseLeave => {
                self.hover = None;
                self.paint();
            }
            DashEvent::MouseDown(px, py) => {
                let (lx, ly) = self.surface.client_to_logical(px, py);
                if let Some(hit) = self
                    .hits
                    .iter()
                    .rev()
                    .find(|z| rect_has(z.rect, lx, ly))
                    .cloned()
                {
                    match hit.action {
                        HitAction::DragWindow => unsafe {
                            let _ = ReleaseCapture();
                            let _ = PostMessageW(
                                Some(self.hwnd),
                                WM_NCLBUTTONDOWN,
                                WPARAM(HTCAPTION as usize),
                                LPARAM(GetMessagePos() as isize),
                            );
                        },
                        HitAction::GlassStrengthSlider => {
                            self.dragging_slider = true;
                            let t = ((lx - self.slider_rect.x) / self.slider_rect.w.max(1.0))
                                .clamp(0.0, 1.0);
                            self.settings.glass_strength = 0.30 + t * 0.65;
                            self.theme.recompute(&self.settings);
                            let _ = self.surface.update_palette(&self.gfx, &self.theme.palette);
                            self.paint();
                        }
                        action => self.execute_action(action),
                    }
                }
            }
            DashEvent::MouseUp(_, _) => {
                if self.dragging_slider {
                    self.dragging_slider = false;
                    self.save_settings();
                }
            }
            DashEvent::SettingChange => {
                self.theme.refresh_wallpaper(&self.settings);
                let _ = self.surface.update_palette(&self.gfx, &self.theme.palette);
                self.paint();
            }
            DashEvent::Closed => {
                self.should_close = true;
            }
        }
    }

    fn execute_action(&mut self, action: HitAction) {
        match action {
            HitAction::MinimizeToTray => {
                self.should_close = true;
                unsafe {
                    let _ = DestroyWindow(self.hwnd);
                }
            }
            HitAction::QuitApp => {
                self.should_close = true;
                unsafe {
                    let _ = DestroyWindow(self.hwnd);
                }
            }
            HitAction::NavTab(idx) => {
                self.active_tab = idx;
                if idx == 1 {
                    self.recent = list_recent_captures(&PathBuf::from(&self.settings.folder), 12);
                }
                self.paint();
            }
            HitAction::ToolOcr => self.pending = Some(Request::Capture(ToolCommand::StartOcrSnip)),
            HitAction::ToolFolder => {
                let p = PathBuf::from(&self.settings.folder);
                let _ = std::fs::create_dir_all(&p);
                open_in_shell(&p);
            }
            HitAction::CaptureRegion => {
                self.pending = Some(Request::Capture(ToolCommand::StartRegionSnip))
            }
            HitAction::CaptureFullscreen => {
                self.pending = Some(Request::Capture(ToolCommand::CaptureFullscreen))
            }
            HitAction::CaptureWindow => {
                self.pending = Some(Request::Capture(ToolCommand::CaptureActiveWindow {
                    target_hwnd: 0,
                }))
            }
            HitAction::CaptureScroll => {
                self.pending = Some(Request::Capture(ToolCommand::StartScrollingCapture))
            }
            HitAction::ColorPicker => {
                self.pending = Some(Request::Capture(ToolCommand::OpenColorPicker))
            }
            HitAction::CaptureImport => {
                self.active_tab = 1;
                self.recent = list_recent_captures(&PathBuf::from(&self.settings.folder), 12);
                self.paint();
            }
            HitAction::EditLast => {
                if let Some(img) = self.last_image.clone() {
                    if let Some(edited) = run_annotation_editor((*img).clone(), self.theme.palette)
                    {
                        self.pending = Some(Request::Edited(edited));
                    }
                    self.paint();
                }
            }
            HitAction::PinLast => {
                if let Some(img) = self.last_image.clone() {
                    let _ = open_pin_window((*img).clone());
                    self.set_status(
                        "Görsel ekrana sabitlendi (Tekerlek: Zoom, Ctrl+Tekerlek: Opaklık).",
                        true,
                    );
                    self.paint();
                }
            }
            HitAction::CopyLast => self.pending = self.last_image.clone().map(Request::Copy),
            HitAction::SaveLastAs => self.pending = self.last_image.clone().map(Request::Save),
            HitAction::OpenLastViewer => {
                if let Some(ref p) = self.last_saved_path {
                    open_in_shell(p);
                } else {
                    let p = PathBuf::from(&self.settings.folder);
                    open_in_shell(&p);
                }
            }
            HitAction::OcrLast => self.pending = self.last_image.clone().map(Request::PreviewOcr),
            HitAction::SelectScale(idx) => {
                if let Some(&m) = ScaleMode::ALL.get(idx) {
                    self.settings.scale = m.setting_str().to_string();
                    self.save_settings();
                    self.paint();
                }
            }
            HitAction::SelectFormat(idx) => {
                if let Some(&f) = CaptureFormat::ALL.get(idx) {
                    self.settings.fmt = f.setting_str().to_string();
                    self.save_settings();
                    self.paint();
                }
            }
            HitAction::SelectDelay(idx) => {
                if let Some(&d) = DELAYS.get(idx) {
                    self.settings.delay = d.to_string();
                    self.save_settings();
                    self.paint();
                }
            }
            HitAction::CycleMonitor => {
                let total = self.monitors.len() + 1;
                self.monitor_idx = (self.monitor_idx + 1) % total;
                self.paint();
            }
            HitAction::OpenRecent(idx) => {
                if let Some(item) = self.recent.get(idx) {
                    open_in_shell(&item.path);
                }
            }
            HitAction::CopyRecent(idx) => {
                self.pending = self
                    .recent
                    .get(idx)
                    .map(|item| Request::Recent(item.path.clone()));
            }
            HitAction::SetAppearance(idx) => {
                self.settings.appearance = match idx {
                    0 => "system",
                    2 => "light",
                    _ => "dark",
                }
                .to_string();
                self.theme.recompute(&self.settings);
                let _ = self.surface.update_palette(&self.gfx, &self.theme.palette);
                self.save_settings();
                self.paint();
            }
            HitAction::SetAccentSource(idx) => {
                self.settings.accent_source =
                    if idx == 0 { "wallpaper" } else { "preset" }.to_string();
                self.theme.recompute(&self.settings);
                let _ = self.surface.update_palette(&self.gfx, &self.theme.palette);
                self.save_settings();
                self.paint();
            }
            HitAction::SelectPreset(idx) => {
                if let Some(p) = PRESETS.get(idx) {
                    self.settings.accent_source = "preset".to_string();
                    self.settings.glass_theme = p.name.to_string();
                    self.theme.recompute(&self.settings);
                    let _ = self.surface.update_palette(&self.gfx, &self.theme.palette);
                    self.save_settings();
                    self.paint();
                }
            }
            HitAction::TogglePref(pref) => {
                match pref {
                    PrefToggle::Clipboard => self.settings.clipboard = !self.settings.clipboard,
                    PrefToggle::Autosave => self.settings.autosave = !self.settings.autosave,
                    PrefToggle::HideOnCapture => self.settings.hide = !self.settings.hide,
                    PrefToggle::Sound => self.settings.sound = !self.settings.sound,
                    PrefToggle::Magnifier => self.settings.magnifier = !self.settings.magnifier,
                }
                self.save_settings();
                self.paint();
            }
            HitAction::SetOcrMode(idx) => {
                self.settings.ocr_mode = if idx == 1 {
                    OcrMode::Direct
                } else {
                    OcrMode::Interactive
                };
                self.save_settings();
                self.paint();
            }
            HitAction::ChooseFolder => {
                if let Some(dir) = pick_folder_dialog(self.hwnd, "UltraSS Kayıt Klasörü Seç") {
                    self.settings.folder = dir.to_string_lossy().into_owned();
                    self.recent = list_recent_captures(&dir, 12);
                    self.save_settings();
                    self.paint();
                }
            }
            HitAction::DragWindow | HitAction::GlassStrengthSlider => {}
        }
    }

    pub fn paint(&mut self) {
        self.hits.clear();
        let pal = self.theme.palette;
        let hover = self.hover;
        let active_tab = self.active_tab;
        let settings = self.settings.clone();
        let status_text = self.status_text.clone();
        let status_ok = self.status_ok;
        let recent = self.recent.clone();
        let preview = self.last_preview.clone();
        let has_image = self.last_image.is_some();
        let monitor_label = if self.monitor_idx == 0 {
            format!("Tüm Ekranlar ({})", self.monitors.len())
        } else {
            self.monitors
                .get(self.monitor_idx - 1)
                .map(|m| m.label.clone())
                .unwrap_or_else(|| "Tüm Ekranlar".into())
        };

        let mut hits = Vec::new();
        let mut slider_rect_out = rect(0.0, 0.0, 0.0, 0.0);

        let _ = self
            .surface
            .layer
            .paint(DASH_LOGICAL_W, DASH_LOGICAL_H, self.surface.scale, |p| {
                let mut ui = UiCtx {
                    p,
                    c: pal,
                    hover,
                    hits: &mut hits,
                };

                // Top invisible drag strip (excludes window buttons on far right)
                ui.add_hit(
                    rect(0.0, 0.0, DASH_LOGICAL_W - 88.0, 46.0),
                    HitAction::DragWindow,
                    false,
                );

                // Sidebar glass separator
                let side = rect(0.0, 0.0, SIDEBAR_W, DASH_LOGICAL_H);
                ui.p.fill(
                    side,
                    0.0,
                    if pal.dark {
                        smooth_shapes::color::Color::BLACK.alpha(0.14)
                    } else {
                        smooth_shapes::color::Color::WHITE.alpha(0.20)
                    },
                );
                ui.p.fill(
                    rect(SIDEBAR_W, 12.0, 1.0, DASH_LOGICAL_H - 24.0),
                    0.0,
                    pal.line,
                );

                // Brand header
                let logo_box = rect(18.0, 18.0, 32.0, 32.0);
                ui.p.fill(logo_box, 10.0, pal.accent);
                ui.p.icon('\u{E722}', logo_box, 17.0, pal.on_accent);
                ui.text(
                    "UltraSS",
                    rect(58.0, 16.0, 110.0, 22.0),
                    17.0,
                    700,
                    pal.text,
                );
                ui.text(
                    "v2.0 · Rust",
                    rect(58.0, 36.0, 110.0, 15.0),
                    10.5,
                    500,
                    pal.dim,
                );

                // Navigation tabs
                let nav_items = [
                    ('\u{E722}', "Yakalama"),
                    ('\u{E81C}', "Geçmiş"),
                    ('\u{E713}', "Ayarlar"),
                ];
                for (i, (glyph, label)) in nav_items.iter().enumerate() {
                    ui.sidebar_item(
                        rect(12.0, 72.0 + i as f32 * 42.0, SIDEBAR_W - 24.0, 38.0),
                        *glyph,
                        label,
                        active_tab == i,
                        HitAction::NavTab(i),
                        false,
                    );
                }

                // Divider + Tools
                ui.p.fill(rect(18.0, 210.0, SIDEBAR_W - 36.0, 1.0), 0.0, pal.line);
                ui.text(
                    "ARAÇLAR",
                    rect(22.0, 222.0, SIDEBAR_W - 36.0, 16.0),
                    10.5,
                    600,
                    pal.faint,
                );
                let tools: [(char, &str, HitAction); 2] = [
                    ('\u{E8D2}', "Metin yakala (OCR)", HitAction::ToolOcr),
                    ('\u{E8B7}', "Kayıt klasörü", HitAction::ToolFolder),
                ];
                for (i, (glyph, label, act)) in tools.into_iter().enumerate() {
                    ui.sidebar_item(
                        rect(12.0, 244.0 + i as f32 * 38.0, SIDEBAR_W - 24.0, 34.0),
                        glyph,
                        label,
                        false,
                        act,
                        false,
                    );
                }

                // Bottom sidebar controls
                ui.sidebar_item(
                    rect(12.0, DASH_LOGICAL_H - 92.0, SIDEBAR_W - 24.0, 36.0),
                    '\u{E921}',
                    "Tepsiye al",
                    false,
                    HitAction::MinimizeToTray,
                    false,
                );
                ui.sidebar_item(
                    rect(12.0, DASH_LOGICAL_H - 50.0, SIDEBAR_W - 24.0, 36.0),
                    '\u{E7E8}',
                    "Çıkış",
                    false,
                    HitAction::QuitApp,
                    true,
                );

                // Top-right window chrome coordinates (drawn after tab content so always topmost)
                let min_btn = rect(DASH_LOGICAL_W - 82.0, 14.0, 32.0, 28.0);
                let cls_btn = rect(DASH_LOGICAL_W - 44.0, 14.0, 32.0, 28.0);
                let header_right = min_btn.x - 16.0;

                // Main content area
                let content = rect(
                    SIDEBAR_W + 24.0,
                    18.0,
                    DASH_LOGICAL_W - SIDEBAR_W - 48.0,
                    DASH_LOGICAL_H - 56.0,
                );

                match active_tab {
                    0 => {
                        // === YAKALAMA TAB ===
                        ui.text(
                            "Ekran yakalama",
                            rect(content.x, content.y + 2.0, 230.0, 32.0),
                            22.0,
                            700,
                            pal.text,
                        );

                        // Delay pills (safely left of window chrome controls with 16 DIP clearance)
                        let delay_idx = DELAYS
                            .iter()
                            .position(|&d| d == settings.delay)
                            .unwrap_or(0);
                        let pill_w = 56.0;
                        let pill_gap = 6.0;
                        let group_w = DELAY_LABELS.len() as f32 * pill_w
                            + (DELAY_LABELS.len().saturating_sub(1)) as f32 * pill_gap;
                        let mut dx = header_right - group_w;
                        for (i, &lbl) in DELAY_LABELS.iter().enumerate() {
                            ui.pill_button(
                                rect(dx, content.y + 6.0, pill_w, 26.0),
                                lbl,
                                delay_idx == i,
                                HitAction::SelectDelay(i),
                            );
                            dx += pill_w + pill_gap;
                        }

                        // Hero "Bölge seç" + 2x2 Quick Actions
                        let row1_y = content.y + 48.0;
                        let hero_w = 276.0;
                        let hero_h = 128.0;
                        ui.hero_capture_card(
                            rect(content.x, row1_y, hero_w, hero_h),
                            "",
                            HitAction::CaptureRegion,
                        );

                        let qx = content.x + hero_w + 14.0;
                        let qw = (content.w - hero_w - 26.0) / 2.0;
                        let qh = 58.0;
                        ui.action_card(
                            rect(qx, row1_y, qw, qh),
                            '\u{E7F4}',
                            "Tam ekran",
                            "Seçili monitörü yakala",
                            HitAction::CaptureFullscreen,
                        );
                        ui.action_card(
                            rect(qx + qw + 12.0, row1_y, qw, qh),
                            '\u{E737}',
                            "Aktif pencere",
                            "Öndeki pencereyi al",
                            HitAction::CaptureWindow,
                        );
                        ui.action_card(
                            rect(qx, row1_y + qh + 12.0, qw, qh),
                            '\u{EF3C}',
                            "Renk seçici",
                            "Büyüteçle HEX kopyala",
                            HitAction::ColorPicker,
                        );
                        ui.action_card(
                            rect(qx + qw + 12.0, row1_y + qh + 12.0, qw, qh),
                            '\u{E8D2}',
                            "Metin (OCR)",
                            "Bölgeden yazı çıkar",
                            HitAction::ToolOcr,
                        );

                        // Options glass card (Scale + Format + Monitor)
                        let opt_y = row1_y + hero_h + 14.0;
                        let opt_r = rect(content.x, opt_y, content.w, 86.0);
                        ui.card(opt_r, 14.0);

                        ui.text(
                            "Ölçek",
                            rect(opt_r.x + 14.0, opt_r.y + 11.0, 56.0, 24.0),
                            12.0,
                            600,
                            pal.dim,
                        );
                        let cur_scale = ScaleMode::from_setting_str(&settings.scale);
                        let mut sx = opt_r.x + 74.0;
                        for (i, m) in ScaleMode::ALL.iter().enumerate() {
                            let bw = if i == 4 { 74.0 } else { 44.0 };
                            ui.pill_button(
                                rect(sx, opt_r.y + 10.0, bw, 26.0),
                                m.short_label(),
                                cur_scale == *m,
                                HitAction::SelectScale(i),
                            );
                            sx += bw + 6.0;
                        }
                        ui.pill_button(
                            rect(opt_r.right() - 186.0, opt_r.y + 10.0, 172.0, 26.0),
                            &monitor_label,
                            false,
                            HitAction::CycleMonitor,
                        );

                        ui.text(
                            "Biçim",
                            rect(opt_r.x + 14.0, opt_r.y + 49.0, 56.0, 24.0),
                            12.0,
                            600,
                            pal.dim,
                        );
                        let cur_fmt = CaptureFormat::from_setting_str(&settings.fmt);
                        let mut fx = opt_r.x + 74.0;
                        for (i, f) in CaptureFormat::ALL.iter().enumerate() {
                            ui.pill_button(
                                rect(fx, opt_r.y + 48.0, 56.0, 26.0),
                                f.short_label(),
                                cur_fmt == *f,
                                HitAction::SelectFormat(i),
                            );
                            fx += 62.0;
                        }

                        // Preview Glass Card
                        let prev_y = opt_y + 100.0;
                        let prev_h = (content.bottom() - prev_y).max(160.0);
                        let prev_r = rect(content.x, prev_y, content.w, prev_h);
                        ui.card(prev_r, 16.0);

                        if let Some(ref bmp) = preview {
                            let img_r = rect(
                                prev_r.x + 14.0,
                                prev_r.y + 14.0,
                                prev_r.w - 28.0,
                                prev_r.h - 62.0,
                            );
                            ui.p.image_fit(bmp, img_r, 1.0);
                            if has_image {
                                let by = prev_r.bottom() - 38.0;
                                ui.pill_button(
                                    rect(prev_r.x + 14.0, by, 96.0, 26.0),
                                    "Kopyala",
                                    true,
                                    HitAction::CopyLast,
                                );
                                ui.pill_button(
                                    rect(prev_r.x + 118.0, by, 78.0, 26.0),
                                    "Kaydet",
                                    false,
                                    HitAction::SaveLastAs,
                                );
                                ui.pill_button(
                                    rect(prev_r.x + 204.0, by, 80.0, 26.0),
                                    "Düzenle",
                                    false,
                                    HitAction::EditLast,
                                );
                                ui.pill_button(
                                    rect(prev_r.x + 292.0, by, 76.0, 26.0),
                                    "Sabitle",
                                    false,
                                    HitAction::PinLast,
                                );
                                ui.pill_button(
                                    rect(prev_r.x + 376.0, by, 74.0, 26.0),
                                    "OCR",
                                    false,
                                    HitAction::OcrLast,
                                );
                                ui.pill_button(
                                    rect(prev_r.x + 458.0, by, 94.0, 26.0),
                                    "Klasörde aç",
                                    false,
                                    HitAction::OpenLastViewer,
                                );
                            }
                        } else {
                            ui.p.icon(
                                '\u{EB9F}',
                                rect(prev_r.cx() - 20.0, prev_r.cy() - 34.0, 40.0, 40.0),
                                30.0,
                                pal.accent.alpha(0.75),
                            );
                            ui.text_center(
                                "İlk çekiminiz burada görünecek",
                                rect(prev_r.x, prev_r.cy() + 12.0, prev_r.w, 22.0),
                                13.0,
                                500,
                                pal.dim,
                            );
                        }
                    }
                    1 => {
                        // === GEÇMİŞ TAB ===
                        ui.text(
                            "Son yakalamalar",
                            rect(content.x, content.y + 2.0, 260.0, 32.0),
                            22.0,
                            700,
                            pal.text,
                        );
                        ui.pill_button(
                            rect(header_right - 118.0, content.y + 5.0, 118.0, 28.0),
                            "Klasörü aç",
                            false,
                            HitAction::ToolFolder,
                        );

                        let list_y = content.y + 50.0;
                        if recent.is_empty() {
                            let empty_r = rect(content.x, list_y, content.w, 200.0);
                            ui.card(empty_r, 16.0);
                            ui.text_center(
                                "Kayıt klasöründe henüz ekran görüntüsü yok.",
                                empty_r,
                                13.5,
                                500,
                                pal.dim,
                            );
                        } else {
                            for (i, item) in recent.iter().take(9).enumerate() {
                                let ry = list_y + i as f32 * 52.0;
                                let row_r = rect(content.x, ry, content.w, 44.0);
                                ui.card(row_r, 11.0);
                                ui.p.icon(
                                    '\u{EB9F}',
                                    rect(row_r.x + 12.0, row_r.y, 24.0, row_r.h),
                                    16.0,
                                    pal.accent,
                                );
                                ui.text(
                                    &item.name,
                                    rect(row_r.x + 44.0, row_r.y + 4.0, row_r.w - 220.0, 20.0),
                                    12.5,
                                    600,
                                    pal.text,
                                );
                                ui.text(
                                    &format_file_size(item.size_bytes),
                                    rect(row_r.x + 44.0, row_r.y + 23.0, 140.0, 16.0),
                                    11.0,
                                    400,
                                    pal.dim,
                                );
                                ui.pill_button(
                                    rect(row_r.right() - 158.0, row_r.y + 9.0, 72.0, 26.0),
                                    "Kopyala",
                                    false,
                                    HitAction::CopyRecent(i),
                                );
                                ui.pill_button(
                                    rect(row_r.right() - 78.0, row_r.y + 9.0, 66.0, 26.0),
                                    "Aç",
                                    false,
                                    HitAction::OpenRecent(i),
                                );
                            }
                        }
                    }
                    _ => {
                        // === AYARLAR TAB ===
                        ui.text(
                            "Ayarlar",
                            rect(content.x, content.y + 2.0, 220.0, 32.0),
                            22.0,
                            700,
                            pal.text,
                        );

                        // 1. Smooth Theme Card
                        let t_r = rect(content.x, content.y + 44.0, content.w, 166.0);
                        ui.card(t_r, 15.0);
                        ui.text(
                            "Smooth Cam Teması",
                            rect(t_r.x + 16.0, t_r.y + 10.0, 220.0, 22.0),
                            14.0,
                            600,
                            pal.text,
                        );

                        // Appearance pills
                        let app_idx = match settings.appearance.as_str() {
                            "system" => 0,
                            "light" => 2,
                            _ => 1,
                        };
                        ui.pill_button(
                            rect(t_r.x + 16.0, t_r.y + 38.0, 68.0, 26.0),
                            "Sistem",
                            app_idx == 0,
                            HitAction::SetAppearance(0),
                        );
                        ui.pill_button(
                            rect(t_r.x + 90.0, t_r.y + 38.0, 62.0, 26.0),
                            "Koyu",
                            app_idx == 1,
                            HitAction::SetAppearance(1),
                        );
                        ui.pill_button(
                            rect(t_r.x + 158.0, t_r.y + 38.0, 62.0, 26.0),
                            "Açık",
                            app_idx == 2,
                            HitAction::SetAppearance(2),
                        );

                        // Accent source pills
                        let src_idx = if settings.accent_source == "wallpaper" {
                            0
                        } else {
                            1
                        };
                        ui.pill_button(
                            rect(t_r.x + 250.0, t_r.y + 38.0, 114.0, 26.0),
                            "Duvar kâğıdı",
                            src_idx == 0,
                            HitAction::SetAccentSource(0),
                        );
                        ui.pill_button(
                            rect(t_r.x + 370.0, t_r.y + 38.0, 96.0, 26.0),
                            "Hazır renk",
                            src_idx == 1,
                            HitAction::SetAccentSource(1),
                        );

                        // Color swatches (12 presets)
                        for (i, preset) in PRESETS.iter().enumerate() {
                            let cx = t_r.x + 28.0 + i as f32 * 34.0;
                            let cy = t_r.y + 88.0;
                            let hit_r = rect(cx - 13.0, cy - 13.0, 26.0, 26.0);
                            ui.add_hit(hit_r, HitAction::SelectPreset(i), true);
                            let is_sel = settings.accent_source == "preset"
                                && settings.glass_theme.eq_ignore_ascii_case(preset.name);
                            if is_sel {
                                ui.p.circle(cx, cy, 13.0, pal.text.alpha(0.9));
                            }
                            ui.p.circle(cx, cy, 10.0, smooth_shapes::color::rgb(preset.hex));
                        }

                        // Glass opacity slider
                        ui.text(
                            &format!(
                                "Cam yoğunluğu · {}%",
                                (settings.glass_strength * 100.0).round() as i32
                            ),
                            rect(t_r.x + 16.0, t_r.y + 124.0, 220.0, 20.0),
                            12.0,
                            500,
                            pal.dim,
                        );
                        let sl = rect(t_r.x + 200.0, t_r.y + 126.0, t_r.w - 220.0, 18.0);
                        slider_rect_out = sl;
                        ui.add_hit(sl, HitAction::GlassStrengthSlider, true);
                        let track = rect(sl.x, sl.cy() - 3.0, sl.w, 6.0);
                        ui.p.fill(track, 3.0, pal.track);
                        let t = ((settings.glass_strength - 0.30) / 0.65).clamp(0.0, 1.0);
                        ui.p.fill(rect(track.x, track.y, track.w * t, 6.0), 3.0, pal.accent);
                        ui.p.circle(track.x + track.w * t, track.cy(), 8.0, pal.text);

                        // 2. Preferences + Hotkeys & OCR side-by-side
                        let bot_y = t_r.bottom() + 14.0;
                        let bot_h = (content.bottom() - bot_y).max(260.0);
                        let col_w = (content.w - 14.0) / 2.0;

                        let pref_r = rect(content.x, bot_y, col_w, bot_h);
                        ui.card(pref_r, 15.0);
                        ui.text(
                            "Tercihler",
                            rect(pref_r.x + 16.0, pref_r.y + 12.0, 160.0, 20.0),
                            14.0,
                            600,
                            pal.text,
                        );
                        let prefs = [
                            ("Panoya otomatik kopyala", settings.clipboard, PrefToggle::Clipboard),
                            ("Otomatik kaydet", settings.autosave, PrefToggle::Autosave),
                            ("Yakalarken pencereyi gizle", settings.hide, PrefToggle::HideOnCapture),
                            ("Deklanşör sesi", settings.sound, PrefToggle::Sound),
                            ("Bölge büyüteci (M)", settings.magnifier, PrefToggle::Magnifier),
                        ];
                        for (i, (lbl, val, toggle)) in prefs.iter().enumerate() {
                            ui.toggle_row(
                                rect(
                                    pref_r.x + 8.0,
                                    pref_r.y + 38.0 + i as f32 * 32.0,
                                    pref_r.w - 16.0,
                                    28.0,
                                ),
                                lbl,
                                *val,
                                HitAction::TogglePref(*toggle),
                            );
                        }

                        let hk_r = rect(content.x + col_w + 14.0, bot_y, col_w, bot_h);
                        ui.card(hk_r, 15.0);
                        ui.text(
                            "OCR & Kayıt Klasörü",
                            rect(hk_r.x + 16.0, hk_r.y + 12.0, 220.0, 20.0),
                            14.0,
                            600,
                            pal.text,
                        );
                        ui.text(
                            "Metin yakala (OCR) modu",
                            rect(hk_r.x + 16.0, hk_r.y + 44.0, hk_r.w - 32.0, 18.0),
                            12.0,
                            600,
                            pal.dim,
                        );
                        let half_btn = (hk_r.w - 40.0) / 2.0;
                        ui.pill_button(
                            rect(hk_r.x + 16.0, hk_r.y + 68.0, half_btn, 28.0),
                            "Seçerek kopyala",
                            settings.ocr_mode == OcrMode::Interactive,
                            HitAction::SetOcrMode(0),
                        );
                        ui.pill_button(
                            rect(hk_r.x + 24.0 + half_btn, hk_r.y + 68.0, half_btn, 28.0),
                            "Doğrudan kopyala",
                            settings.ocr_mode == OcrMode::Direct,
                            HitAction::SetOcrMode(1),
                        );

                        let fld_sep_y = hk_r.y + 114.0;
                        ui.p.fill(
                            rect(hk_r.x + 16.0, fld_sep_y, hk_r.w - 32.0, 1.0),
                            0.0,
                            pal.line,
                        );
                        ui.text(
                            "Kayıt klasörü",
                            rect(hk_r.x + 16.0, fld_sep_y + 10.0, hk_r.w - 32.0, 18.0),
                            12.0,
                            600,
                            pal.dim,
                        );
                        ui.text(
                            &settings.folder,
                            rect(hk_r.x + 16.0, fld_sep_y + 32.0, hk_r.w - 32.0, 18.0),
                            11.0,
                            400,
                            pal.dim,
                        );
                        ui.pill_button(
                            rect(hk_r.x + 16.0, fld_sep_y + 60.0, 140.0, 28.0),
                            "Klasör değiştir",
                            false,
                            HitAction::ChooseFolder,
                        );
                    }
                }

                // Top-right window chrome controls (painted last so always topmost & never overlapped)
                if ui.add_hit(min_btn, HitAction::MinimizeToTray, true) {
                    ui.p.fill(min_btn, 8.0, pal.glow);
                }
                ui.p.icon('\u{E921}', min_btn, 11.0, pal.dim);
                if ui.add_hit(cls_btn, HitAction::MinimizeToTray, true) {
                    ui.p.fill(cls_btn, 8.0, pal.bad.alpha(0.25));
                }
                ui.p.icon('\u{E8BB}', cls_btn, 11.0, pal.dim);

                // Status footer
                let dot_col = if status_ok { pal.good } else { pal.bad };
                ui.p.circle(SIDEBAR_W + 30.0, DASH_LOGICAL_H - 18.0, 4.0, dot_col);
                ui.text(
                    &status_text,
                    rect(
                        SIDEBAR_W + 42.0,
                        DASH_LOGICAL_H - 28.0,
                        DASH_LOGICAL_W - SIDEBAR_W - 60.0,
                        20.0,
                    ),
                    11.5,
                    500,
                    pal.dim,
                );
                if let Some((anchor, text)) = ui
                    .hits
                    .iter()
                    .rev()
                    .filter(|z| ui.is_hovered(z.rect))
                    .find_map(|z| option_hint(&z.action).map(|text| (z.rect, text)))
                {
                    let width = (ui.p.measure(text, 12.5, 500).ceil() + 32.0)
                        .clamp(206.0, DASH_LOGICAL_W - 24.0);
                    let x = (anchor.x + anchor.w * 0.5 - width * 0.5)
                        .clamp(12.0, DASH_LOGICAL_W - width - 12.0);
                    let y = (anchor.y - 46.0).clamp(8.0, DASH_LOGICAL_H - 46.0);
                    let bubble = rect(x, y, width, 38.0);
                    ui.p.fill(
                        rect(x - 2.0, y + 2.0, width + 4.0, 40.0),
                        13.0,
                        smooth_shapes::color::Color::BLACK.alpha(0.15),
                    );
                    ui.p.fill(bubble, 11.0, pal.solid.mix(pal.accent, 0.06).alpha(0.99));
                    ui.p.stroke(bubble, 11.0, 1.0, pal.accent.alpha(0.5));
                    ui.text_center(text, bubble.inset(8.0, 3.0), 12.5, 500, pal.text);
                }
            });

        self.hits = hits;
        self.slider_rect = slider_rect_out;
    }
}

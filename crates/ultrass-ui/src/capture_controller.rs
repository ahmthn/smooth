//! Capture lifecycle independent of the dashboard. HWNDs and composition stay on the UI thread.
use crate::color_picker::run_color_picker;
use crate::dashboard::DashboardWindow;
use crate::editor_window::run_annotation_editor;
use crate::jobs::{self, Job};
use crate::ocr_window::run_ocr_overlay;
use crate::snipper::{run_region_snipper, SnipFrame, SnipMode, SnipResult};
use crate::theme::ThemeState;
use crate::toast::GlassToast;
use smooth_compose::Gfx;
use smooth_shapes::color::Palette;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use ultrass_imaging::capture::{
    capture_rect, capture_virtual_screen, capture_window, list_open_windows, MonitorInfo,
    VirtualRect,
};
use ultrass_imaging::codecs::{
    list_recent_captures, load_capture_bgra, save_capture_atomic, CaptureFormat, RecentCapture,
};
use ultrass_imaging::ocr::{recognize_text, OcrOutcome};
use ultrass_imaging::stitch::capture_scrolling_region;
use ultrass_imaging::superres::{
    cf_dib_byte_len, process_super_resolution, write_bgra_to_cf_dib, ScaleMode,
};
use ultrass_imaging::BgraImage;
use ultrass_platform::clipboard::{copy_dib_shot_with, copy_dib_with, copy_text};
use ultrass_platform::shell_helpers::pick_image_file_dialog;
use ultrass_platform::single_instance::CaptureGuard;
use ultrass_platform::sound::play_shutter_sound;
use ultrass_protocol::{NoticeKind, ToolCommand};
use ultrass_storage::{OcrMode, Settings};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, RegisterHotKey, UnregisterHotKey, MOD_NOREPEAT, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::*;

/// RAII permit held only while the raw screen bitmap is being acquired.
/// Dropping it notifies Smooth Shell to restore hidden overlays.
pub struct CapturePermit {
    on_drop: Option<Box<dyn FnOnce() + Send>>,
}

impl CapturePermit {
    pub fn noop() -> Self {
        Self { on_drop: None }
    }

    pub fn with_cleanup(f: impl FnOnce() + Send + 'static) -> Self {
        Self {
            on_drop: Some(Box::new(f)),
        }
    }
}

impl Drop for CapturePermit {
    fn drop(&mut self) {
        if let Some(f) = self.on_drop.take() {
            f();
        }
    }
}

pub trait CaptureCoordinator: Send + Sync {
    fn prepare(&self) -> Result<CapturePermit, String>;

    fn handles_notifications(&self) -> bool {
        false
    }

    fn notify(
        &self,
        _id: u64,
        _title: &str,
        _detail: &str,
        _kind: NoticeKind,
        _duration_ms: u32,
    ) -> bool {
        false
    }

    fn clear_toast(&self, _id: u64) {}
}

pub struct NoopCoordinator;

impl CaptureCoordinator for NoopCoordinator {
    fn prepare(&self) -> Result<CapturePermit, String> {
        Ok(CapturePermit::noop())
    }
}

fn unique_capture_path(dir: &std::path::Path, ext: &str) -> PathBuf {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let base = dir.join(format!("UltraSS_{ms}.{ext}"));
    if !base.exists() {
        return base;
    }
    for n in 2..1000u32 {
        let cand = dir.join(format!("UltraSS_{ms}_{n}.{ext}"));
        if !cand.exists() {
            return cand;
        }
    }
    base
}

type Dashboard = Rc<RefCell<DashboardWindow>>;
const ESC_ID: i32 = 0x5142;

pub enum Request {
    Capture(ToolCommand),
    OpenEditor,
    Edited(BgraImage),
    PreviewOcr(Arc<BgraImage>),
    Save(Arc<BgraImage>),
    Copy(Arc<BgraImage>),
    Recent(PathBuf),
}

enum Output {
    Snip(SnipMode, SnipFrame),
    Picker(BgraImage, VirtualRect),
    Raw(BgraImage, ScaleMode),
    Image {
        image: BgraImage,
        thumb: BgraImage,
        path: Option<PathBuf>,
        recent: Option<Vec<RecentCapture>>,
        detail: String,
        ok: bool,
        shot_id: Option<u64>,
    },
    Saved(PathBuf, Vec<RecentCapture>),
    Preview(BgraImage, OcrOutcome),
    Notice(&'static str, String, NoticeKind),
}

fn save(img: &BgraImage, settings: &Settings) -> Result<(PathBuf, Vec<RecentCapture>), String> {
    let fmt = CaptureFormat::from_setting_str(&settings.fmt);
    let dir = PathBuf::from(&settings.folder);
    let path = unique_capture_path(&dir, fmt.extension());
    save_capture_atomic(img, &path, fmt, 96).map_err(|e| format!("Kaydetme hatası: {e}"))?;
    Ok((path, list_recent_captures(&dir, 12)))
}

fn next_capture_id() -> u64 {
    static SEQ: AtomicU32 = AtomicU32::new(1);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed) as u64;
    ((std::process::id() as u64) << 32) | seq
}

fn next_toast_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn process(img: BgraImage, mode: ScaleMode, settings: Settings) -> Result<Output, String> {
    let out = process_super_resolution(&img, mode).map_err(|e| e.to_string())?;
    let mut detail = format!(
        "{}×{} → {}×{} ({}×)",
        img.width, img.height, out.image.width, out.image.height, out.effective_factor
    );
    drop(img);
    let mut ok = true;
    let mut shot_id = None;
    if settings.clipboard {
        let cid = next_capture_id();
        let len = cf_dib_byte_len(out.image.width, out.image.height);
        if copy_dib_shot_with(len, cid, |dst| write_bgra_to_cf_dib(&out.image, dst)).is_ok() {
            shot_id = Some(cid);
            detail.push_str(" · Panoda");
        } else {
            detail.push_str(" · Pano hatası");
            ok = false;
        }
    }
    let mut path = None;
    let mut recent = None;
    if settings.autosave || !settings.clipboard {
        match save(&out.image, &settings) {
            Ok((p, list)) => {
                path = Some(p);
                recent = Some(list);
                detail.push_str(if settings.autosave {
                    " · Kaydedildi"
                } else {
                    " · Pano kapalı, kaydedildi"
                });
            }
            Err(_) => {
                detail.push_str(" · Kayıt hatası");
                ok = false;
            }
        }
    }
    if settings.sound {
        play_shutter_sound();
    }
    let thumb = out.image.downscale_box(760, 420);
    Ok(Output::Image {
        image: out.image,
        thumb,
        path,
        recent,
        detail,
        ok,
        shot_id,
    })
}

fn acquire_frame(
    cmd: ToolCommand,
    monitor: Option<MonitorInfo>,
    mode: ScaleMode,
    coordinator: &dyn CaptureCoordinator,
) -> Result<Output, String> {
    let _permit = coordinator.prepare()?;
    // Synchronize with DWM after hiding the dashboard/countdown without sleeping on the UI.
    unsafe {
        let _ = DwmFlush();
    }
    match cmd {
        ToolCommand::CaptureFullscreen => {
            let image = match monitor {
                Some(m) => capture_rect(m.left, m.top, m.width, m.height),
                None => capture_virtual_screen().map(|(img, _)| img),
            }
            .map_err(|e| e.to_string())?;
            Ok(Output::Raw(image, mode))
        }
        ToolCommand::CaptureActiveWindow { target_hwnd } => {
            if target_hwnd == 0 || !unsafe { IsWindow(Some(HWND(target_hwnd as *mut _))).as_bool() }
            {
                return Err("Hedef pencere bulunamadı.".into());
            }
            capture_window(target_hwnd)
                .map(|img| Output::Raw(img, mode))
                .map_err(|e| e.to_string())
        }
        _ => {
            let (img, vr) = capture_virtual_screen().map_err(|e| e.to_string())?;
            let mode = match cmd {
                ToolCommand::OpenColorPicker => return Ok(Output::Picker(img, vr)),
                ToolCommand::StartOcrSnip => SnipMode::Ocr,
                ToolCommand::StartScrollingCapture => SnipMode::Scroll,
                ToolCommand::StartRegionSnip => SnipMode::Capture,
                _ => return Err("Geçersiz yakalama isteği.".into()),
            };
            Ok(Output::Snip(mode, SnipFrame::new(img, vr)))
        }
    }
}

struct Countdown {
    timer: usize,
    hotkey: bool,
    deadline: Instant,
    shown: u64,
    toast_id: u64,
    cmd: ToolCommand,
}

impl Drop for Countdown {
    fn drop(&mut self) {
        unsafe {
            let _ = KillTimer(None, self.timer);
            if self.hotkey {
                let _ = UnregisterHotKey(None, ESC_ID);
            }
        }
    }
}

struct Session {
    _guard: CaptureGuard,
    settings: Settings,
    monitor: Option<MonitorInfo>,
    hidden: Option<HWND>,
}

impl Session {
    fn restore(&mut self) {
        if let Some(hwnd) = self.hidden.take() {
            unsafe {
                if IsWindow(Some(hwnd)).as_bool() {
                    let _ = ShowWindow(hwnd, SW_SHOW);
                    let _ = SetForegroundWindow(hwnd);
                }
            }
        }
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.restore();
    }
}

pub struct CaptureController {
    gfx: Rc<Gfx>,
    coordinator: Arc<dyn CaptureCoordinator>,
    palette: Option<Palette>,
    session: Option<Session>,
    countdown: Option<Countdown>,
    job: Option<Job<Output>>,
    toast: Option<GlassToast>,
    last_image: Option<Arc<BgraImage>>,
}

impl CaptureController {
    pub fn new(gfx: &Rc<Gfx>) -> Self {
        Self::with_coordinator(gfx, Arc::new(NoopCoordinator))
    }

    pub fn with_coordinator(gfx: &Rc<Gfx>, coordinator: Arc<dyn CaptureCoordinator>) -> Self {
        Self {
            gfx: gfx.clone(),
            coordinator,
            palette: None,
            session: None,
            countdown: None,
            job: None,
            toast: None,
            last_image: None,
        }
    }

    pub fn active(&self) -> bool {
        self.session.is_some()
            || self.job.is_some()
            || jobs::active_jobs() > 0
            || self.toast.as_ref().is_some_and(GlassToast::is_alive)
    }

    /// Opens the annotation editor on `--file`, the last captured image in this session,
    /// or a user-chosen image file via native file picker.
    pub fn open_editor(&mut self, file: Option<PathBuf>, dash: Option<&Dashboard>) {
        if self.session.is_some() {
            self.status_kind(
                dash,
                "Düzenleyici",
                "Başka bir yakalama işlemi sürüyor.",
                false,
                NoticeKind::Warning,
                3000,
            );
            return;
        }
        let Some(guard) = CaptureGuard::acquire() else {
            self.status_kind(
                dash,
                "Düzenleyici",
                "Başka bir yakalama işlemi sürüyor.",
                false,
                NoticeKind::Warning,
                3000,
            );
            return;
        };
        let (palette, dash_img, owner) = if let Some(d) = dash {
            let d = d.borrow();
            (d.theme.palette, d.last_image.clone(), Some(d.hwnd))
        } else {
            let s = Settings::load_default();
            (ThemeState::from_settings(&s).palette, None, None)
        };
        self.palette = Some(palette);

        let image = if let Some(path) = file {
            match load_capture_bgra(&path) {
                Ok(img) => Some(img),
                Err(e) => {
                    self.status_kind(
                        dash,
                        "Düzenleyici",
                        &format!("Görsel açılamadı: {e}"),
                        false,
                        NoticeKind::Error,
                        4000,
                    );
                    return;
                }
            }
        } else if let Some(img) = dash_img.or_else(|| self.last_image.clone()) {
            Some((*img).clone())
        } else if let Some(path) = pick_image_file_dialog(owner, "Düzenlenecek görseli seç") {
            match load_capture_bgra(&path) {
                Ok(img) => Some(img),
                Err(e) => {
                    self.status_kind(
                        dash,
                        "Düzenleyici",
                        &format!("Görsel açılamadı: {e}"),
                        false,
                        NoticeKind::Error,
                        4000,
                    );
                    return;
                }
            }
        } else {
            None
        };

        if let Some(img) = image {
            match run_annotation_editor(img, palette) {
                Ok(Some(edited)) => {
                    self.start(Request::Edited(edited), dash, Some(guard));
                }
                Ok(None) => {}
                Err(e) => {
                    self.status_kind(
                        dash,
                        "Düzenleyici",
                        &format!("Düzenleyici açılamadı: {e}"),
                        false,
                        NoticeKind::Error,
                        4000,
                    );
                }
            }
        }
    }

    pub fn notify(&mut self, title: &str, detail: &str) {
        self.notify_kind(next_toast_id(), title, detail, NoticeKind::Info, 2600);
    }

    fn notify_kind(
        &mut self,
        id: u64,
        title: &str,
        detail: &str,
        kind: NoticeKind,
        duration_ms: u32,
    ) {
        if self.coordinator.handles_notifications() {
            self.coordinator.notify(id, title, detail, kind, duration_ms);
            self.toast = None;
            return;
        }
        let palette = self
            .palette
            .get_or_insert_with(|| ThemeState::from_settings(&Settings::load_default()).palette);
        self.toast = GlassToast::show(&self.gfx, palette, title, detail, duration_ms.max(800)).ok();
    }

    fn status_kind(
        &mut self,
        dash: Option<&Dashboard>,
        title: &str,
        detail: &str,
        ok: bool,
        kind: NoticeKind,
        duration_ms: u32,
    ) {
        if let Some(d) = dash {
            let mut d = d.borrow_mut();
            self.palette = Some(d.theme.palette);
            d.set_status(detail, ok);
            d.paint();
        }
        if !title.is_empty() {
            self.notify_kind(next_toast_id(), title, detail, kind, duration_ms);
        }
    }

    pub fn start(
        &mut self,
        req: Request,
        dash: Option<&Dashboard>,
        reserved: Option<CaptureGuard>,
    ) {
        if self.session.is_some() {
            return;
        }
        let Some(guard) = reserved.or_else(CaptureGuard::acquire) else {
            return;
        };
        let (settings, monitor, owner) = if let Some(d) = dash {
            let d = d.borrow();
            self.palette = Some(d.theme.palette);
            (
                d.settings.clone(),
                d.monitor_idx
                    .checked_sub(1)
                    .and_then(|i| d.monitors.get(i))
                    .cloned(),
                Some(d.hwnd),
            )
        } else {
            let settings = Settings::load_default();
            self.palette = Some(ThemeState::from_settings(&settings).palette);
            (settings, None, None)
        };
        self.toast = None;
        let hidden = owner.filter(|_| matches!(req, Request::Capture(_)) && settings.hide);
        self.session = Some(Session {
            _guard: guard,
            settings: settings.clone(),
            monitor,
            hidden,
        });
        match req {
            Request::OpenEditor => {
                self.session = None;
                self.open_editor(None, dash);
            }
            Request::Capture(mut cmd) => {
                // A dashboard click has no daemon target. Resolve the top eligible
                // application before hiding the dashboard or displaying a countdown.
                if let ToolCommand::CaptureActiveWindow { target_hwnd } = &mut cmd {
                    if *target_hwnd == 0 {
                        let own = owner.map_or(0, |h| h.0 as isize);
                        *target_hwnd = list_open_windows(own).first().map_or(0, |w| w.hwnd);
                    }
                }
                if let Some(hwnd) = hidden {
                    unsafe {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                }
                let delay = if matches!(cmd, ToolCommand::OpenColorPicker | ToolCommand::StartOcrSnip)
                {
                    0
                } else {
                    settings.delay_seconds()
                };
                if delay == 0 {
                    self.capture(cmd);
                    return;
                }
                let timer = unsafe { SetTimer(None, 0, 40, None) };
                if timer == 0 {
                    self.session = None;
                    self.status_kind(
                        dash,
                        "Yakalama",
                        "Geri sayım başlatılamadı.",
                        false,
                        NoticeKind::Error,
                        4000,
                    );
                    return;
                }
                let hotkey = unsafe {
                    RegisterHotKey(None, ESC_ID, MOD_NOREPEAT, VK_ESCAPE.0 as u32).is_ok()
                };
                let toast_id = next_toast_id();
                self.countdown = Some(Countdown {
                    timer,
                    hotkey,
                    deadline: Instant::now() + Duration::from_secs(delay),
                    shown: delay,
                    toast_id,
                    cmd,
                });
                self.notify_kind(
                    toast_id,
                    "Ekran yakalama",
                    &format!("{delay} sn · Esc ile iptal"),
                    NoticeKind::Countdown,
                    1500,
                );
            }
            Request::Edited(img) => {
                self.job = Some(jobs::spawn(move || {
                    process(img, ScaleMode::Original1x, settings)
                }))
            }
            Request::Copy(img) => {
                self.job = Some(jobs::spawn(move || {
                    let len = cf_dib_byte_len(img.width, img.height);
                    copy_dib_with(len, |dst| write_bgra_to_cf_dib(&img, dst))
                        .map_err(|e| e.to_string())?;
                    Ok(Output::Notice(
                        "Pano",
                        "Son yakalama panoya kopyalandı.".into(),
                        NoticeKind::Success,
                    ))
                }))
            }
            Request::Save(img) => {
                self.job = Some(jobs::spawn(move || {
                    let (path, list) = save(&img, &settings)?;
                    Ok(Output::Saved(path, list))
                }))
            }
            Request::Recent(path) => {
                self.job = Some(jobs::spawn(move || {
                    let image = load_capture_bgra(&path).map_err(|e| e.to_string())?;
                    let len = cf_dib_byte_len(image.width, image.height);
                    copy_dib_with(len, |dst| write_bgra_to_cf_dib(&image, dst))
                        .map_err(|e| e.to_string())?;
                    Ok(Output::Image {
                        thumb: image.downscale_box(760, 420),
                        image,
                        path: Some(path),
                        recent: None,
                        detail: "Görsel panoya kopyalandı.".into(),
                        ok: true,
                        shot_id: None,
                    })
                }))
            }
            Request::PreviewOcr(img) => {
                self.status_kind(dash, "", "Metin taranıyor…", true, NoticeKind::Info, 0);
                self.job = Some(jobs::spawn(move || {
                    let result = recognize_text(&img).map_err(|e| e.to_string())?;
                    if result.text.trim().is_empty() {
                        return Err("Okunabilir metin bulunamadı.".into());
                    }
                    if settings.ocr_mode == OcrMode::Direct {
                        copy_text(&result.text).map_err(|e| e.to_string())?;
                        Ok(Output::Notice(
                            "Metin (OCR)",
                            format!("{} karakter kopyalandı.", result.text.chars().count()),
                            NoticeKind::Success,
                        ))
                    } else {
                        let mut image = Arc::unwrap_or_clone(img);
                        for px in image.data.as_chunks_mut::<4>().0 {
                            px[3] = 255;
                        }
                        Ok(Output::Preview(image, result))
                    }
                }));
            }
        }
    }

    fn capture(&mut self, cmd: ToolCommand) {
        let session = self.session.as_mut().unwrap();
        let monitor = session.monitor.take();
        let mode = ScaleMode::from_setting_str(&session.settings.scale);
        let coordinator = self.coordinator.clone();
        self.job = Some(jobs::spawn(move || {
            acquire_frame(cmd, monitor, mode, coordinator.as_ref())
        }));
    }

    pub fn message(&mut self, msg: &MSG, dash: Option<&Dashboard>) {
        let Some(c) = &mut self.countdown else { return };
        let tick = msg.message == WM_TIMER && msg.hwnd.is_invalid() && msg.wParam.0 == c.timer;
        let cancel = (msg.message == WM_HOTKEY && msg.wParam.0 == ESC_ID as usize)
            || (msg.message == WM_KEYDOWN && msg.wParam.0 == VK_ESCAPE.0 as usize)
            || (tick && unsafe { GetAsyncKeyState(VK_ESCAPE.0 as i32) < 0 });
        if cancel {
            let toast_id = c.toast_id;
            self.countdown = None;
            self.coordinator.clear_toast(toast_id);
            self.toast = None;
            self.session = None;
            self.status_kind(dash, "", "Yakalama iptal edildi.", true, NoticeKind::Info, 0);
        } else if tick {
            let left = c
                .deadline
                .saturating_duration_since(Instant::now())
                .as_secs_f64()
                .ceil() as u64;
            if left == 0 {
                let cmd = c.cmd.clone();
                let toast_id = c.toast_id;
                self.countdown = None;
                self.coordinator.clear_toast(toast_id);
                self.toast = None;
                self.capture(cmd);
            } else if c.shown != left {
                c.shown = left;
                let toast_id = c.toast_id;
                self.notify_kind(
                    toast_id,
                    "Ekran yakalama",
                    &format!("{left} sn · Esc ile iptal"),
                    NoticeKind::Countdown,
                    1500,
                );
            }
        }
    }

    pub fn poll(&mut self, dash: Option<&Dashboard>) {
        if self.toast.as_ref().is_some_and(|t| !t.is_alive()) {
            self.toast = None;
        }
        let Some(result) = self.job.as_ref().and_then(Job::poll) else {
            return;
        };
        self.job = None;
        let session = self.session.as_mut().unwrap();
        let settings = session.settings.clone();
        let palette = self.palette.expect("capture session has a palette");
        let (title, detail, ok, kind, duration_ms) = match result {
            Err(e) => ("İşlem tamamlanamadı", e, false, NoticeKind::Error, 4000),
            Ok(Output::Notice(title, detail, kind)) => (title, detail, true, kind, 2600),
            Ok(Output::Picker(img, vr)) => {
                if let Some((hex, (r, g, b))) = run_color_picker(img, vr, palette) {
                    session.restore();
                    self.job = Some(jobs::spawn(move || {
                        copy_text(&hex).map_err(|e| e.to_string())?;
                        Ok(Output::Notice(
                            "Renk panoya kopyalandı",
                            format!("{hex} · rgb({r}, {g}, {b})"),
                            NoticeKind::Color,
                        ))
                    }));
                    return;
                }
                ("", "Renk seçimi iptal edildi.".into(), true, NoticeKind::Info, 0)
            }
            Ok(Output::Snip(mode, frame)) => {
                match run_region_snipper(&self.gfx, frame, palette, &settings, mode) {
                    Some(SnipResult::Capture(img, scale)) => {
                        session.restore();
                        if let Some(d) = dash {
                            d.borrow_mut().settings.scale = scale.setting_str().into();
                        }
                        self.job = Some(jobs::spawn(move || process(img, scale, settings)));
                        return;
                    }
                    Some(SnipResult::Scroll(x, y, w, h)) => {
                        let coordinator = self.coordinator.clone();
                        self.job = Some(jobs::spawn(move || {
                            let _permit = coordinator.prepare()?;
                            unsafe {
                                let _ = DwmFlush();
                            }
                            capture_scrolling_region(x, y, w, h, 35)
                                .map(|img| Output::Raw(img, ScaleMode::Original1x))
                                .map_err(|e| e.to_string())
                        }));
                        return;
                    }
                    Some(SnipResult::Ocr(Ok(n))) => (
                        "Metin (OCR)",
                        format!("{n} karakter kopyalandı."),
                        true,
                        NoticeKind::Success,
                        2600,
                    ),
                    Some(SnipResult::Ocr(Err(e))) => {
                        ("Metin (OCR)", e, false, NoticeKind::Error, 4000)
                    }
                    None => ("", "Seçim kapatıldı.".into(), true, NoticeKind::Info, 0),
                }
            }
            Ok(Output::Raw(img, scale)) => {
                session.restore();
                self.job = Some(jobs::spawn(move || process(img, scale, settings)));
                return;
            }
            Ok(Output::Image {
                image,
                thumb,
                path,
                recent,
                detail,
                ok,
                shot_id,
            }) => {
                let shared = Arc::new(image);
                self.last_image = Some(shared.clone());
                if let Some(d) = dash {
                    let mut d = d.borrow_mut();
                    d.update_preview_shared(shared, thumb, path);
                    if let Some(list) = recent {
                        d.recent = list;
                    }
                }
                if !ok {
                    ("Yakalama uyarısı", detail, false, NoticeKind::Warning, 4000)
                } else if shot_id.is_some() && self.coordinator.handles_notifications() {
                    // Smooth Shell already displays Pill::Shot for marked clipboard shots.
                    ("", detail, true, NoticeKind::Success, 0)
                } else {
                    ("Ekran görüntüsü alındı", detail, true, NoticeKind::Success, 2600)
                }
            }
            Ok(Output::Saved(path, list)) => {
                let detail = format!(
                    "Kaydedildi: {}",
                    path.file_name().unwrap_or_default().to_string_lossy()
                );
                if let Some(d) = dash {
                    let mut d = d.borrow_mut();
                    d.last_saved_path = Some(path);
                    d.recent = list;
                }
                ("Dosya", detail, true, NoticeKind::Success, 2600)
            }
            Ok(Output::Preview(img, outcome)) => {
                if let Some(text) = run_ocr_overlay(&self.gfx, img, outcome, palette) {
                    (
                        "Metin (OCR)",
                        format!("{} karakter kopyalandı.", text.chars().count()),
                        true,
                        NoticeKind::Success,
                        2600,
                    )
                } else {
                    ("", "OCR seçimi kapatıldı.".into(), true, NoticeKind::Info, 0)
                }
            }
        };
        self.session = None;
        self.status_kind(dash, title, &detail, ok, kind, duration_ms);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compositor::UiRuntime;
    use windows::Win32::Foundation::WPARAM;

    #[test]
    fn escape_cancels_pending_timer_before_capture() {
        let rt = UiRuntime::new().unwrap();
        let mut controller = CaptureController::new(&rt.gfx);
        let timer = unsafe { SetTimer(None, 0, 1000, None) };
        assert_ne!(timer, 0);
        controller.countdown = Some(Countdown {
            timer,
            hotkey: false,
            deadline: Instant::now() + Duration::from_secs(3),
            shown: 3,
            toast_id: 1,
            cmd: ToolCommand::CaptureFullscreen,
        });
        controller.message(
            &MSG {
                message: WM_KEYDOWN,
                wParam: WPARAM(VK_ESCAPE.0 as usize),
                ..Default::default()
            },
            None,
        );
        assert!(controller.countdown.is_none());
        controller.message(
            &MSG {
                message: WM_TIMER,
                wParam: WPARAM(timer),
                ..Default::default()
            },
            None,
        );
        assert!(controller.job.is_none());
        drop(controller);
        rt.shutdown();
    }

    #[test]
    fn worker_builds_scaled_preview_without_clipboard_or_disk() {
        let temp_dir = std::env::temp_dir().join(format!("smooth_ultrass_test_{}", std::process::id()));
        let settings = Settings {
            clipboard: false,
            autosave: false,
            sound: false,
            folder: temp_dir.to_string_lossy().into_owned(),
            ..Settings::default()
        };
        let worker = jobs::spawn(move || {
            process(
                BgraImage::new_solid(8, 6, 32, 16, 0, 255),
                ScaleMode::ExtraSharp8x,
                settings,
            )
        });
        let start = Instant::now();
        loop {
            if let Some(output) = worker.poll() {
                let Output::Image {
                    image,
                    thumb,
                    path,
                    ok,
                    ..
                } = output.unwrap()
                else {
                    panic!("missing image")
                };
                assert_eq!((image.width, image.height), (64, 48));
                assert_eq!((thumb.width, thumb.height), (64, 48));
                // P1 safety guarantee: when both clipboard and autosave are off, fallback saves to disk.
                assert!(ok && path.as_ref().is_some_and(|p| p.is_file()));
                let _ = std::fs::remove_dir_all(&temp_dir);
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::yield_now();
        }
    }

    #[test]
    fn coordinator_routes_notifications_and_deduplicates_marked_shots() {
        use std::sync::Mutex;

        #[derive(Default)]
        struct RecordingCoordinator {
            notices: Mutex<Vec<(u64, String, String, NoticeKind, u32)>>,
            cleared: Mutex<Vec<u64>>,
        }
        impl CaptureCoordinator for RecordingCoordinator {
            fn prepare(&self) -> Result<CapturePermit, String> {
                Ok(CapturePermit::noop())
            }
            fn handles_notifications(&self) -> bool {
                true
            }
            fn notify(
                &self,
                id: u64,
                title: &str,
                detail: &str,
                kind: NoticeKind,
                duration_ms: u32,
            ) -> bool {
                self.notices.lock().unwrap().push((
                    id,
                    title.to_string(),
                    detail.to_string(),
                    kind,
                    duration_ms,
                ));
                true
            }
            fn clear_toast(&self, id: u64) {
                self.cleared.lock().unwrap().push(id);
            }
        }

        let rt = UiRuntime::new().unwrap();
        let coord = Arc::new(RecordingCoordinator::default());
        let mut controller = CaptureController::with_coordinator(&rt.gfx, coord.clone());

        // 1) Direct notify routes to coordinator and never spawns a GlassToast.
        controller.notify("Metin (OCR)", "42 karakter kopyalandı.");
        assert!(controller.toast.is_none());
        assert_eq!(coord.notices.lock().unwrap().len(), 1);

        // 2) Esc-cancelled countdown clears its matching toast id.
        let timer = unsafe { SetTimer(None, 0, 1000, None) };
        controller.countdown = Some(Countdown {
            timer,
            hotkey: false,
            deadline: Instant::now() + Duration::from_secs(3),
            shown: 3,
            toast_id: 77,
            cmd: ToolCommand::CaptureFullscreen,
        });
        controller.message(
            &MSG {
                message: WM_KEYDOWN,
                wParam: WPARAM(VK_ESCAPE.0 as usize),
                ..Default::default()
            },
            None,
        );
        assert_eq!(*coord.cleared.lock().unwrap(), vec![77]);
        assert!(controller.toast.is_none());

        // 3) Marked clipboard shot with ok=true suppresses duplicate success toast.
        let before = coord.notices.lock().unwrap().len();
        controller.palette = Some(ThemeState::from_settings(&Settings::default()).palette);
        controller.session = Some(Session {
            _guard: CaptureGuard::acquire().unwrap(),
            settings: Settings::default(),
            monitor: None,
            hidden: None,
        });
        controller.job = Some(jobs::spawn(|| {
            let img = BgraImage::new_solid(4, 4, 0, 0, 0, 255);
            Ok(Output::Image {
                thumb: img.clone(),
                image: img,
                path: None,
                recent: None,
                detail: "4×4 · Panoda".into(),
                ok: true,
                shot_id: Some(99),
            })
        }));
        let start = Instant::now();
        while controller.job.is_some() {
            controller.poll(None);
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::yield_now();
        }
        assert_eq!(coord.notices.lock().unwrap().len(), before);
        assert!(controller.toast.is_none());

        // 4) Marked clipboard shot with ok=false (e.g. autosave error) still emits Warning.
        controller.session = Some(Session {
            _guard: CaptureGuard::acquire().unwrap(),
            settings: Settings::default(),
            monitor: None,
            hidden: None,
        });
        controller.job = Some(jobs::spawn(|| {
            let img = BgraImage::new_solid(4, 4, 0, 0, 0, 255);
            Ok(Output::Image {
                thumb: img.clone(),
                image: img,
                path: None,
                recent: None,
                detail: "4×4 · Kayıt hatası".into(),
                ok: false,
                shot_id: Some(100),
            })
        }));
        let start = Instant::now();
        while controller.job.is_some() {
            controller.poll(None);
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::yield_now();
        }
        let notices = coord.notices.lock().unwrap();
        assert_eq!(notices.len(), before + 1);
        assert_eq!(notices.last().unwrap().3, NoticeKind::Warning);
        assert!(controller.toast.is_none());

        drop(notices);
        drop(controller);
        rt.shutdown();
    }
}

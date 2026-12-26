//! Smooth Glass Keyboard Manager window for viewing, toggling, adding, and deleting key remappings.

use crate::compositor::GlassSurface;
use smooth_compose::{Align, Gfx, TextStyle};
use smooth_shapes::color::Palette;
use smooth_shapes::{rect, Rect};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Once;
use ultrass_platform::icons::{apply_window_icon, load_app_icons};
use ultrass_platform::ipc::{daemon_pipe_name, send_command, IpcCommand};
use ultrass_storage::{format_hotkey_label, KeyboardMapping, Settings};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
use windows::Win32::UI::WindowsAndMessaging::*;

static REGISTER_KM_CLASS: Once = Once::new();
const KM_CLASS: PCWSTR = w!("UltraSS_SmoothKeyboardManager");

#[derive(Clone, Debug)]
pub enum KmEv {
    DpiChanged(f32),
    MouseMove(i32, i32),
    MouseDown(i32, i32),
    KeyDown(u32),
    Closed,
}

thread_local! {
    static LIVE_WINDOW: RefCell<std::rc::Weak<RefCell<KeyboardManagerWindow>>> = const { RefCell::new(std::rc::Weak::new()) };
    static KM_EVS: RefCell<Vec<KmEv>> = const { RefCell::new(Vec::new()) };
}

fn push_km_ev(e: KmEv) {
    KM_EVS.with_borrow_mut(|q| q.push(e));
}

pub fn drain_km_events() -> Vec<KmEv> {
    KM_EVS.with_borrow_mut(std::mem::take)
}

unsafe extern "system" fn km_wndproc(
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
                            live.handle_event(KmEv::DpiChanged(scale));
                            return LRESULT(0);
                        }
                    }
                }
                push_km_ev(KmEv::DpiChanged(scale));
                let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            push_km_ev(KmEv::MouseMove(x, y));
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            push_km_ev(KmEv::MouseDown(x, y));
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            push_km_ev(KmEv::KeyDown(wparam.0 as u32));
            LRESULT(0)
        }
        WM_CLOSE => {
            push_km_ev(KmEv::Closed);
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn ensure_km_class() {
    REGISTER_KM_CLASS.call_once(|| unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        let (big, small) = load_app_icons();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(km_wndproc),
            hInstance: hinst.into(),
            hIcon: big,
            hIconSm: small,
            hCursor: cursor,
            lpszClassName: KM_CLASS,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
    });
}

fn vk_to_token(vk: u32) -> Option<String> {
    let tok = match vk {
        0x6D => "<subtract>",
        0x6B => "<add>",
        0x6A => "<multiply>",
        0x6F => "<divide>",
        0x6E => "<decimal>",
        0x2C => "<print_screen>",
        0x2D => "<insert>",
        0x2E => "<delete>",
        0x24 => "<home>",
        0x23 => "<end>",
        0x21 => "<page_up>",
        0x22 => "<page_down>",
        0x20 => "<space>",
        0x09 => "<tab>",
        0x0D => "<enter>",
        0x08 => "<backspace>",
        0x26 => "<up>",
        0x28 => "<down>",
        0x25 => "<left>",
        0x27 => "<right>",
        0x70..=0x7B => return Some(format!("<f{}>", vk - 0x6F)),
        0x60..=0x69 => return Some(format!("<num{}>", vk - 0x60)),
        0x30..=0x39 | 0x41..=0x5A => {
            let ch = (vk as u8 as char).to_ascii_lowercase();
            return Some(ch.to_string());
        }
        _ => return None,
    };
    Some(tok.to_string())
}

#[derive(Clone, Debug)]
enum KmHit {
    Drag,
    Close,
    ToggleMaster,
    StartRecord,
    ToggleRule(usize),
    DeleteRule(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RecordStage {
    Idle,
    WaitingSource,
    WaitingDest(String),
}

pub struct KeyboardManagerWindow {
    pub hwnd: HWND,
    pub surface: GlassSurface,
    pub palette: Palette,
    pub settings: Settings,
    pub hover: Option<(f32, f32)>,
    hits: Vec<(Rect, KmHit)>,
    record: RecordStage,
    pub should_close: bool,
}

impl KeyboardManagerWindow {
    pub fn into_live(self) -> Rc<RefCell<Self>> {
        let window = Rc::new(RefCell::new(self));
        LIVE_WINDOW.with_borrow_mut(|slot| *slot = Rc::downgrade(&window));
        window
    }

    pub fn open(
        gfx: &Rc<Gfx>,
        palette: Palette,
        settings: Settings,
    ) -> Result<Self, windows::core::Error> {
        ensure_km_class();
        let logical_w = 500.0;
        let logical_h = 440.0;
        let hwnd = unsafe {
            let hinst = GetModuleHandleW(None)?;
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_NOREDIRECTIONBITMAP,
                KM_CLASS,
                w!("UltraSS Tuş Eşleme"),
                WS_POPUP | WS_CLIPCHILDREN,
                160,
                120,
                560,
                500,
                None,
                None,
                Some(hinst.into()),
                None,
            )?
        };
        apply_window_icon(hwnd);
        let surface = GlassSurface::attach(gfx, hwnd, logical_w, logical_h, 16.0, &palette)?;
        let (win_w, win_h) = surface.total_window_px();
        unsafe {
            let sw = GetSystemMetrics(SM_CXSCREEN);
            let sh = GetSystemMetrics(SM_CYSCREEN);
            let _ = SetWindowPos(
                hwnd,
                None,
                ((sw - win_w) / 2).max(0),
                ((sh - win_h) / 2).max(0),
                win_w,
                win_h,
                SWP_SHOWWINDOW,
            );
            let _ = SetForegroundWindow(hwnd);
        }

        let mut win = Self {
            hwnd,
            surface,
            palette,
            settings,
            hover: None,
            hits: Vec::new(),
            record: RecordStage::Idle,
            should_close: false,
        };
        win.paint();
        Ok(win)
    }

    fn save_and_reload(&self) {
        let _ = self.settings.save_default();
        send_command(&daemon_pipe_name(), &IpcCommand::ReloadSettings);
    }

    pub fn handle_event(&mut self, ev: KmEv) {
        match ev {
            KmEv::DpiChanged(scale) => {
                if self.surface.apply_dpi(scale).is_ok() {
                    self.hover = None;
                    self.paint();
                }
            }
            KmEv::MouseMove(px, py) => {
                self.hover = Some(self.surface.client_to_logical(px, py));
                self.paint();
            }
            KmEv::MouseDown(px, py) => {
                let (lx, ly) = self.surface.client_to_logical(px, py);
                if let Some((_, hit)) = self
                    .hits
                    .iter()
                    .rev()
                    .find(|(r, _)| lx >= r.x && lx < r.right() && ly >= r.y && ly < r.bottom())
                    .cloned()
                {
                    match hit {
                        KmHit::Drag => unsafe {
                            let _ = ReleaseCapture();
                            let _ = PostMessageW(
                                Some(self.hwnd),
                                WM_NCLBUTTONDOWN,
                                WPARAM(HTCAPTION as usize),
                                LPARAM(GetMessagePos() as isize),
                            );
                        },
                        KmHit::Close => {
                            if self.record != RecordStage::Idle {
                                send_command(
                                    &daemon_pipe_name(),
                                    &IpcCommand::PauseKeyboardManager { paused: false },
                                );
                            }
                            self.should_close = true;
                            unsafe {
                                let _ = DestroyWindow(self.hwnd);
                            }
                        }
                        KmHit::ToggleMaster => {
                            self.settings.keyboard_manager_enabled =
                                !self.settings.keyboard_manager_enabled;
                            self.save_and_reload();
                            self.paint();
                        }
                        KmHit::StartRecord => {
                            if self.record == RecordStage::Idle {
                                self.record = RecordStage::WaitingSource;
                                send_command(
                                    &daemon_pipe_name(),
                                    &IpcCommand::PauseKeyboardManager { paused: true },
                                );
                            } else {
                                self.record = RecordStage::Idle;
                                send_command(
                                    &daemon_pipe_name(),
                                    &IpcCommand::PauseKeyboardManager { paused: false },
                                );
                            }
                            self.paint();
                        }
                        KmHit::ToggleRule(idx) => {
                            if let Some(m) = self.settings.keyboard_mappings.get_mut(idx) {
                                m.enabled = !m.enabled;
                                self.save_and_reload();
                                self.paint();
                            }
                        }
                        KmHit::DeleteRule(idx) => {
                            if idx < self.settings.keyboard_mappings.len() {
                                self.settings.keyboard_mappings.remove(idx);
                                self.save_and_reload();
                                self.paint();
                            }
                        }
                    }
                }
            }
            KmEv::KeyDown(vk) => {
                if vk == 0x1B {
                    if self.record != RecordStage::Idle {
                        self.record = RecordStage::Idle;
                        send_command(
                            &daemon_pipe_name(),
                            &IpcCommand::PauseKeyboardManager { paused: false },
                        );
                        self.paint();
                    } else {
                        self.should_close = true;
                        unsafe {
                            let _ = DestroyWindow(self.hwnd);
                        }
                    }
                    return;
                }
                if let Some(tok) = vk_to_token(vk) {
                    match self.record.clone() {
                        RecordStage::WaitingSource => {
                            self.record = RecordStage::WaitingDest(tok);
                            self.paint();
                        }
                        RecordStage::WaitingDest(src) => {
                            if src != tok {
                                self.settings.keyboard_mappings.push(KeyboardMapping {
                                    src,
                                    dst: tok,
                                    enabled: true,
                                });
                                self.save_and_reload();
                            }
                            self.record = RecordStage::Idle;
                            send_command(
                                &daemon_pipe_name(),
                                &IpcCommand::PauseKeyboardManager { paused: false },
                            );
                            self.paint();
                        }
                        RecordStage::Idle => {}
                    }
                }
            }
            KmEv::Closed => {
                if self.record != RecordStage::Idle {
                    send_command(
                        &daemon_pipe_name(),
                        &IpcCommand::PauseKeyboardManager { paused: false },
                    );
                }
                self.should_close = true;
            }
        }
    }

    pub fn paint(&mut self) {
        self.hits.clear();
        let pal = self.palette;
        let w = self.surface.logical_w;
        let h = self.surface.logical_h;
        let hover = self.hover;
        let enabled = self.settings.keyboard_manager_enabled;
        let rules = self.settings.keyboard_mappings.clone();
        let record = self.record.clone();
        let mut hits = Vec::new();

        let _ = self.surface.layer.paint(w, h, self.surface.scale, |p| {
            let is_hov = |r: Rect| {
                hover.is_some_and(|(x, y)| x >= r.x && x < r.right() && y >= r.y && y < r.bottom())
            };
            hits.push((rect(0.0, 0.0, w - 44.0, 44.0), KmHit::Drag));

            p.text(
                "Tuş eşleme yöneticisi",
                rect(18.0, 14.0, 260.0, 26.0),
                TextStyle {
                    size: 17.0,
                    weight: 700,
                    align: Align::Left,
                    color: pal.text,
                    wrap: false,
                },
            );
            let cls = rect(w - 38.0, 12.0, 26.0, 26.0);
            hits.push((cls, KmHit::Close));
            if is_hov(cls) {
                p.fill(cls, 8.0, pal.bad.alpha(0.25));
            }
            p.icon('\u{E8BB}', cls, 11.0, pal.dim);

            // Master toggle + Add rule button
            let bar = rect(18.0, 52.0, w - 36.0, 44.0);
            p.fill(bar, 12.0, pal.card);
            p.stroke(bar, 12.0, 1.0, pal.line);

            let master_r = rect(bar.x + 12.0, bar.y + 8.0, 190.0, 28.0);
            hits.push((master_r, KmHit::ToggleMaster));
            p.text(
                if enabled {
                    "Motor etkin"
                } else {
                    "Motor kapalı"
                },
                rect(master_r.x + 44.0, master_r.y, 140.0, 28.0),
                TextStyle {
                    size: 13.0,
                    weight: 600,
                    align: Align::Left,
                    color: pal.text,
                    wrap: false,
                },
            );
            let sw = rect(master_r.x, master_r.y + 4.0, 36.0, 20.0);
            p.fill(sw, 10.0, if enabled { pal.accent } else { pal.track });
            p.circle(
                if enabled {
                    sw.right() - 10.0
                } else {
                    sw.x + 10.0
                },
                sw.cy(),
                7.0,
                if enabled { pal.on_accent } else { pal.text },
            );

            let rec_btn = rect(bar.right() - 154.0, bar.y + 8.0, 142.0, 28.0);
            hits.push((rec_btn, KmHit::StartRecord));
            let rec_active = record != RecordStage::Idle;
            p.fill(
                rec_btn,
                14.0,
                if rec_active { pal.warn } else { pal.accent },
            );
            let rec_lbl = match &record {
                RecordStage::Idle => "+ Yeni kural ekle",
                RecordStage::WaitingSource => "Kaynak tuşa basın...",
                RecordStage::WaitingDest(_) => "Hedef tuşa basın...",
            };
            p.text(
                rec_lbl,
                rec_btn,
                TextStyle {
                    size: 12.0,
                    weight: 600,
                    align: Align::Center,
                    color: pal.on_accent,
                    wrap: false,
                },
            );

            // Rules list
            let list_y = 110.0;
            if rules.is_empty() {
                p.text(
                    "Henüz tuş eşleme kuralı eklenmedi.",
                    rect(18.0, list_y + 40.0, w - 36.0, 24.0),
                    TextStyle {
                        size: 13.0,
                        weight: 500,
                        align: Align::Center,
                        color: pal.dim,
                        wrap: false,
                    },
                );
            } else {
                for (i, rule) in rules.iter().take(6).enumerate() {
                    let y = list_y + i as f32 * 50.0;
                    let rr = rect(18.0, y, w - 36.0, 42.0);
                    p.fill(rr, 11.0, pal.card);
                    p.stroke(rr, 11.0, 1.0, pal.line);

                    let lbl = format!(
                        "{}   →   {}",
                        format_hotkey_label(&rule.src),
                        format_hotkey_label(&rule.dst)
                    );
                    p.text(
                        &lbl,
                        rect(rr.x + 14.0, rr.y, rr.w - 110.0, rr.h),
                        TextStyle {
                            size: 13.0,
                            weight: 600,
                            align: Align::Left,
                            color: if rule.enabled { pal.text } else { pal.dim },
                            wrap: false,
                        },
                    );

                    let tog_r = rect(rr.right() - 82.0, rr.y + 11.0, 36.0, 20.0);
                    hits.push((tog_r, KmHit::ToggleRule(i)));
                    p.fill(
                        tog_r,
                        10.0,
                        if rule.enabled { pal.accent } else { pal.track },
                    );
                    p.circle(
                        if rule.enabled {
                            tog_r.right() - 10.0
                        } else {
                            tog_r.x + 10.0
                        },
                        tog_r.cy(),
                        7.0,
                        if rule.enabled {
                            pal.on_accent
                        } else {
                            pal.text
                        },
                    );

                    let del_r = rect(rr.right() - 36.0, rr.y + 8.0, 26.0, 26.0);
                    hits.push((del_r, KmHit::DeleteRule(i)));
                    if is_hov(del_r) {
                        p.fill(del_r, 7.0, pal.bad.alpha(0.22));
                    }
                    p.icon('\u{E74D}', del_r, 13.0, pal.dim);
                }
            }

            let hint = match &record {
                RecordStage::Idle => "Esc: Kapat · Kurallar anında arka planda uygulanır.",
                RecordStage::WaitingSource => {
                    "Değiştirmek istediğiniz KAYNAK tuşa basın (Esc iptal)."
                }
                RecordStage::WaitingDest(src) => {
                    p.text(
                        &format!(
                            "Kaynak: {} → Şimdi HEDEF tuşa basın (Esc iptal).",
                            format_hotkey_label(src)
                        ),
                        rect(18.0, h - 28.0, w - 36.0, 18.0),
                        TextStyle {
                            size: 11.0,
                            weight: 500,
                            align: Align::Left,
                            color: pal.accent,
                            wrap: false,
                        },
                    );
                    return;
                }
            };
            p.text(
                hint,
                rect(18.0, h - 28.0, w - 36.0, 18.0),
                TextStyle {
                    size: 11.0,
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

impl Drop for KeyboardManagerWindow {
    fn drop(&mut self) {
        unsafe {
            if IsWindow(Some(self.hwnd)).as_bool() {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

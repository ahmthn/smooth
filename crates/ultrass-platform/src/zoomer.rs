//! Native Rust SmoothScreenZoomer: WH_MOUSE_LL Shift+Wheel cursor-centered GPU magnification
//! via Windows `Magnification.dll` (`MagSetFullscreenTransform`). Zero CPU when zoom == 1.0!

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use ultrass_storage::Settings;
use windows::Win32::Foundation::{LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_SHIFT};
use windows::Win32::UI::Magnification::{
    MagInitialize, MagSetFullscreenTransform, MagUninitialize,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetCursorPos, GetMessageW, GetSystemMetrics,
    PostThreadMessageW, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, HHOOK, MSG,
    MSLLHOOKSTRUCT, SM_CXSCREEN, SM_CYSCREEN, WH_MOUSE_LL, WM_MOUSEWHEEL, WM_QUIT,
};

struct ZoomInner {
    target_zoom: f32,
    current_zoom: f32,
    anchor_x: f32,
    anchor_y: f32,
    shutdown: bool,
}

struct SharedZoom {
    enabled: AtomicBool,
    follow_cursor: AtomicBool,
    inner: Mutex<ZoomInner>,
    cv: Condvar,
}

static ZOOM_STATE: OnceLock<Arc<SharedZoom>> = OnceLock::new();

unsafe extern "system" fn mouse_hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && wparam.0 as u32 == WM_MOUSEWHEEL {
        if let Some(st) = ZOOM_STATE.get() {
            if st.enabled.load(Ordering::Relaxed)
                && (GetAsyncKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0
            {
                let ms = &*(lparam.0 as *const MSLLHOOKSTRUCT);
                let delta = ((ms.mouseData >> 16) as i16) as f32;
                let notches = delta / 120.0;
                if let Ok(mut g) = st.inner.lock() {
                    if notches > 0.0 {
                        if g.current_zoom <= 1.001 && g.target_zoom <= 1.001 {
                            g.anchor_x = ms.pt.x as f32;
                            g.anchor_y = ms.pt.y as f32;
                        }
                        g.target_zoom = (g.target_zoom * 1.065_f32.powf(notches)).min(5.0);
                        st.cv.notify_one();
                        return LRESULT(1);
                    } else if notches < 0.0 && (g.target_zoom > 1.0 || g.current_zoom > 1.001) {
                        let nz = g.target_zoom * 1.065_f32.powf(notches);
                        g.target_zoom = if nz < 1.015 { 1.0 } else { nz };
                        st.cv.notify_one();
                        return LRESULT(1);
                    }
                }
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

pub struct SmoothScreenZoomer {
    state: Arc<SharedZoom>,
    hook_tid: Arc<AtomicIsize>,
    hook_thread: Option<JoinHandle<()>>,
    anim_thread: Option<JoinHandle<()>>,
}

impl SmoothScreenZoomer {
    pub fn start(settings: &Settings) -> Self {
        let state = ZOOM_STATE
            .get_or_init(|| {
                Arc::new(SharedZoom {
                    enabled: AtomicBool::new(settings.shift_wheel_zoom),
                    follow_cursor: AtomicBool::new(settings.shift_wheel_zoom_follow),
                    inner: Mutex::new(ZoomInner {
                        target_zoom: 1.0,
                        current_zoom: 1.0,
                        anchor_x: 0.0,
                        anchor_y: 0.0,
                        shutdown: false,
                    }),
                    cv: Condvar::new(),
                })
            })
            .clone();

        state
            .enabled
            .store(settings.shift_wheel_zoom, Ordering::Relaxed);
        state
            .follow_cursor
            .store(settings.shift_wheel_zoom_follow, Ordering::Relaxed);

        let hook_tid = Arc::new(AtomicIsize::new(0));
        let tid_bg = hook_tid.clone();
        let hook_thread = thread::spawn(move || unsafe {
            tid_bg.store(GetCurrentThreadId() as isize, Ordering::Relaxed);
            let hook: HHOOK = match SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook_proc), None, 0) {
                Ok(h) => h,
                Err(_) => return,
            };
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let _ = UnhookWindowsHookEx(hook);
        });

        let anim_state = state.clone();
        let anim_thread = thread::spawn(move || {
            let mut mag_ready = false;
            loop {
                let (target, mut curr, mut ax, mut ay, follow) = {
                    let mut g = anim_state.inner.lock().unwrap();
                    while !g.shutdown
                        && g.target_zoom <= 1.001
                        && g.current_zoom <= 1.001
                    {
                        if mag_ready {
                            unsafe {
                                let _ = MagSetFullscreenTransform(1.0, 0, 0);
                                let _ = MagUninitialize();
                            }
                            mag_ready = false;
                        }
                        g = anim_state.cv.wait(g).unwrap();
                    }
                    if g.shutdown {
                        break;
                    }
                    (
                        g.target_zoom,
                        g.current_zoom,
                        g.anchor_x,
                        g.anchor_y,
                        anim_state.follow_cursor.load(Ordering::Relaxed),
                    )
                };

                if !mag_ready {
                    unsafe {
                        mag_ready = MagInitialize().as_bool();
                    }
                    if !mag_ready {
                        thread::sleep(Duration::from_millis(100));
                        continue;
                    }
                }

                // Exponential ease toward target zoom
                let diff = target - curr;
                if diff.abs() < 0.004 {
                    curr = target;
                } else {
                    curr += diff * 0.28;
                }

                unsafe {
                    if follow && curr > 1.001 {
                        let mut pt = POINT::default();
                        if GetCursorPos(&mut pt).is_ok() {
                            ax += (pt.x as f32 - ax) * 0.22;
                            ay += (pt.y as f32 - ay) * 0.22;
                        }
                    }
                    let sw = GetSystemMetrics(SM_CXSCREEN).max(1) as f32;
                    let sh = GetSystemMetrics(SM_CYSCREEN).max(1) as f32;
                    if curr <= 1.001 {
                        curr = 1.0;
                        let _ = MagSetFullscreenTransform(1.0, 0, 0);
                    } else {
                        let view_w = sw / curr;
                        let view_h = sh / curr;
                        let ox = (ax - (ax / sw) * view_w).clamp(0.0, (sw - view_w).max(0.0)) as i32;
                        let oy = (ay - (ay / sh) * view_h).clamp(0.0, (sh - view_h).max(0.0)) as i32;
                        let _ = MagSetFullscreenTransform(curr, ox, oy);
                    }
                }

                {
                    let mut g = anim_state.inner.lock().unwrap();
                    g.current_zoom = curr;
                    g.anchor_x = ax;
                    g.anchor_y = ay;
                }

                if (curr - target).abs() < 0.004 && !follow && curr > 1.001 {
                    // Park briefly while zoomed statically
                    let g = anim_state.inner.lock().unwrap();
                    let _ = anim_state.cv.wait_timeout(g, Duration::from_millis(60));
                } else {
                    thread::sleep(Duration::from_millis(8)); // ~120 Hz smooth easing
                }
            }

            if mag_ready {
                unsafe {
                    let _ = MagSetFullscreenTransform(1.0, 0, 0);
                    let _ = MagUninitialize();
                }
            }
        });

        Self {
            state,
            hook_tid,
            hook_thread: Some(hook_thread),
            anim_thread: Some(anim_thread),
        }
    }

    pub fn apply_settings(&self, settings: &Settings) {
        self.state
            .enabled
            .store(settings.shift_wheel_zoom, Ordering::Relaxed);
        self.state
            .follow_cursor
            .store(settings.shift_wheel_zoom_follow, Ordering::Relaxed);
        if !settings.shift_wheel_zoom {
            if let Ok(mut g) = self.state.inner.lock() {
                g.target_zoom = 1.0;
            }
            self.state.cv.notify_one();
        }
    }
}

impl Drop for SmoothScreenZoomer {
    fn drop(&mut self) {
        if let Ok(mut g) = self.state.inner.lock() {
            g.target_zoom = 1.0;
            g.shutdown = true;
        }
        self.state.cv.notify_all();
        let t = self.hook_tid.load(Ordering::Relaxed) as u32;
        if t != 0 {
            unsafe {
                let _ = PostThreadMessageW(t, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(h) = self.hook_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.anim_thread.take() {
            let _ = h.join();
        }
    }
}

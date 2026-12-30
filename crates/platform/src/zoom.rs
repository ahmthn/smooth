//! Shift + wheel magnification. Only the animation thread touches Magnification.dll.
use std::cell::OnceCell;
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use windows::Win32::Foundation::{LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_SHIFT};
use windows::Win32::UI::Magnification::{MagInitialize, MagSetFullscreenTransform, MagUninitialize};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetCursorPos, GetMessageW, GetSystemMetrics, PeekMessageW, PostThreadMessageW, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, MSG, MSLLHOOKSTRUCT,
    PM_NOREMOVE, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WH_MOUSE_LL, WM_MOUSEWHEEL, WM_QUIT,
};

/// Mag offsets are relative to the primary monitor. Keep the anchor fixed:
/// (anchor - offset) * zoom = anchor, including on displays left of or above it.
pub fn compute_transform(anchor_x: f32, anchor_y: f32, zoom: f32, virt_x: i32, virt_y: i32, virt_w: i32, virt_h: i32) -> (i32, i32) {
    if zoom <= 1.0 || virt_w <= 0 || virt_h <= 0 {
        return (0, 0);
    }
    let offset = |anchor: f32, origin: i32, size: i32| {
        let start = origin as f32;
        (anchor.clamp(start, start + size as f32) * (1.0 - zoom.recip())).round() as i32
    };
    (offset(anchor_x, virt_x, virt_w), offset(anchor_y, virt_y, virt_h))
}

struct State {
    enabled: bool,
    follow_cursor: bool,
    paused: bool,
    reset_pending: bool,
    shutdown: bool,
    target_zoom: f32,
    current_zoom: f32,
    anchor: (f32, f32),
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

// A low-level mouse callback runs on the installing thread. A fresh hook
// therefore cannot inherit an earlier Zoomer's state after a game or restart.
thread_local! {
    static HOOK: OnceCell<Arc<Shared>> = const { OnceCell::new() };
}

unsafe extern "system" fn mouse_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && wparam.0 as u32 == WM_MOUSEWHEEL && GetAsyncKeyState(VK_SHIFT.0 as i32) < 0 {
        let mouse = &*(lparam.0 as *const MSLLHOOKSTRUCT);
        if HOOK.with(|slot| slot.get().is_some_and(|shared| shared.wheel(mouse))) {
            return LRESULT(1);
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

impl Shared {
    fn wheel(&self, mouse: &MSLLHOOKSTRUCT) -> bool {
        let Ok(mut s) = self.state.lock() else { return false };
        if !s.enabled || s.shutdown {
            return false;
        }
        if s.paused || s.reset_pending {
            return true;
        }
        let delta = (mouse.mouseData >> 16) as i16;
        let idle = s.target_zoom == 1.0 && s.current_zoom == 1.0;
        if delta == 0 || (idle && delta < 0) {
            return false;
        }
        if idle {
            s.anchor = (mouse.pt.x as f32, mouse.pt.y as f32);
        }
        let next = s.target_zoom * 1.065_f32.powf(delta as f32 / 120.0);
        s.target_zoom = if delta < 0 && next < 1.015 { 1.0 } else { next.min(5.0) };
        self.wake.notify_one();
        true
    }

    fn animate(&self) {
        let mut s = self.state.lock().unwrap();
        let mut last_applied: Option<(f32, i32, i32)> = None;
        loop {
            if s.reset_pending || s.shutdown {
                drop(s);
                unsafe {
                    let _ = MagSetFullscreenTransform(1.0, 0, 0);
                }
                last_applied = Some((1.0, 0, 0));
                s = self.state.lock().unwrap();
                s.reset_pending = false;
                self.wake.notify_all();
                if s.shutdown {
                    return;
                }
                continue;
            }
            if s.current_zoom == s.target_zoom && (s.current_zoom == 1.0 || !s.follow_cursor) {
                s = self.wake.wait(s).unwrap();
                continue;
            }

            let diff = s.target_zoom - s.current_zoom;
            let zoom_moving = diff.abs() >= 0.004;
            s.current_zoom = if !zoom_moving { s.target_zoom } else { s.current_zoom + diff * 0.28 };
            let zoom = s.current_zoom;
            let follow = s.follow_cursor;
            let (mut x, mut y) = s.anchor;
            // Never hold the hook's mutex across a Windows call.
            drop(s);
            let mut cursor_moving = false;
            unsafe {
                let mut pt = POINT::default();
                if follow && zoom > 1.0 && GetCursorPos(&mut pt).is_ok() {
                    let (dx, dy) = (pt.x as f32 - x, pt.y as f32 - y);
                    if dx.abs() >= 0.5 || dy.abs() >= 0.5 {
                        cursor_moving = true;
                        x += dx * 0.22;
                        y += dy * 0.22;
                    } else {
                        x = pt.x as f32;
                        y = pt.y as f32;
                    }
                }
                let (ox, oy) =
                    compute_transform(x, y, zoom, GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN), GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN));
                let next = (zoom, ox, oy);
                if last_applied != Some(next) {
                    let _ = MagSetFullscreenTransform(zoom, ox, oy);
                    last_applied = Some(next);
                }
            }
            s = self.state.lock().unwrap();
            if !s.reset_pending && !s.shutdown {
                if zoom > 1.0 {
                    s.anchor = (x, y);
                }
                let sleep_ms = if zoom_moving || cursor_moving { 8 } else { 25 };
                s = self.wake.wait_timeout(s, Duration::from_millis(sleep_ms)).unwrap().0;
            }
        }
    }
}

pub struct Zoomer {
    shared: Arc<Shared>,
    hook_tid: Option<u32>,
    hook: Option<JoinHandle<()>>,
    animation: Option<JoinHandle<()>>,
}

impl Zoomer {
    pub fn start(enabled: bool, follow_cursor: bool) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State { enabled, follow_cursor, paused: false, reset_pending: false, shutdown: false, target_zoom: 1.0, current_zoom: 1.0, anchor: (0.0, 0.0) }),
            wake: Condvar::new(),
        });
        let worker = shared.clone();
        let (ready, init) = mpsc::sync_channel(1);
        let animation = thread::spawn(move || unsafe {
            if MagInitialize().as_bool() {
                let _ = ready.send(());
                worker.animate();
                let _ = MagUninitialize();
            }
        });
        let mut zoomer = Self { shared: shared.clone(), hook_tid: None, hook: None, animation: Some(animation) };
        if init.recv().is_err() {
            return zoomer;
        }
        let (ready, tid) = mpsc::sync_channel(1);
        zoomer.hook = Some(thread::spawn(move || unsafe {
            HOOK.with(|slot| {
                let _ = slot.set(shared.clone());
            });
            let mut msg = MSG::default();
            // Create the queue before Drop can post WM_QUIT.
            let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
            let Ok(hook) = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), None, 0) else { return };
            let _ = ready.send(GetCurrentThreadId());
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                // A full queue can reject WM_QUIT during shutdown.
                if shared.state.lock().unwrap().shutdown {
                    break;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let _ = UnhookWindowsHookEx(hook);
        }));
        zoomer.hook_tid = tid.recv().ok();
        zoomer
    }

    pub fn configure(&self, enabled: bool, follow_cursor: bool) {
        let mut s = self.shared.state.lock().unwrap();
        s.enabled = enabled;
        s.follow_cursor = follow_cursor;
        if enabled {
            self.shared.wake.notify_one();
        } else {
            self.reset(s);
        }
    }

    pub fn pause_for_capture(&self) {
        let mut s = self.shared.state.lock().unwrap();
        s.paused = true;
        self.reset(s);
    }

    fn reset(&self, mut s: std::sync::MutexGuard<'_, State>) {
        s.target_zoom = 1.0;
        s.current_zoom = 1.0;
        if self.hook_tid.is_some() {
            // A frame may already be in flight. Acknowledge only after the
            // animation thread has applied identity after that frame.
            s.reset_pending = true;
            self.shared.wake.notify_all();
            drop(self.shared.wake.wait_while(s, |s| s.reset_pending).unwrap());
        }
    }

    pub fn resume_after_capture(&self) {
        self.shared.state.lock().unwrap().paused = false;
    }
}

impl Drop for Zoomer {
    fn drop(&mut self) {
        self.shared.state.lock().unwrap().shutdown = true;
        self.shared.wake.notify_all();
        if let Some(tid) = self.hook_tid {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        for worker in [self.hook.take(), self.animation.take()].into_iter().flatten() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::compute_transform;

    #[test]
    fn left_and_upper_displays_keep_negative_offsets() {
        assert_eq!(compute_transform(-960.0, -540.0, 2.0, -1920, -1080, 3840, 2160), (-480, -270));
        assert_eq!(compute_transform(0.0, 0.0, 2.0, -1920, 0, 3840, 1080), (0, 0));
    }

    #[test]
    fn right_display_is_not_clipped_to_primary() {
        assert_eq!(compute_transform(2880.0, 540.0, 2.0, 0, 0, 3840, 1080), (1440, 270));
        assert_eq!(compute_transform(5000.0, 540.0, 2.0, -1920, 0, 5760, 1080), (1920, 270));
    }

    #[test]
    fn identity_has_no_virtual_origin_offset() {
        assert_eq!(compute_transform(-1200.0, 720.0, 1.0, -1920, -720, 3840, 1800), (0, 0));
    }
}

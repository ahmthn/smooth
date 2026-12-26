//! Low-level WH_KEYBOARD_LL engine running on a dedicated thread:
//! - Zero blocking work inside the hook callback.
//! - Intercepts Win+V to open UltraSS Smooth Glass clipboard popup.
//! - Applies user key remappings (`settings.keyboard_mappings`, e.g. `<multiply>` -> `<delete>`).

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::thread::{self, JoinHandle};
use ultrass_storage::hotkeys::{MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN};
use ultrass_storage::{parse_win32_hotkey, Settings};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
    VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetForegroundWindow, GetMessageW, PostMessageW,
    PostThreadMessageW, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, HHOOK,
    KBDLLHOOKSTRUCT, LLKHF_INJECTED, MSG, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_QUIT,
    WM_SYSKEYDOWN, WM_SYSKEYUP,
};

#[derive(Clone, Debug)]
struct CompiledRule {
    src_vk: u32,
    src_mods: u32,
    dst_vk: u32,
    dst_mods: u32,
}

struct SharedHookState {
    enabled: AtomicBool,
    clipboard_enabled: AtomicBool,
    paused: AtomicBool,
    daemon_hwnd: AtomicIsize,
    open_clip_msg: u32,
    win_v_down: AtomicBool,
    rules: RwLock<Vec<CompiledRule>>,
}

static HOOK_STATE: OnceLock<Arc<SharedHookState>> = OnceLock::new();

fn compile_rules(settings: &Settings) -> Vec<CompiledRule> {
    let mut out = Vec::new();
    for m in &settings.keyboard_mappings {
        if !m.enabled {
            continue;
        }
        if let (Some(src), Some(dst)) = (parse_win32_hotkey(&m.src), parse_win32_hotkey(&m.dst)) {
            out.push(CompiledRule {
                src_vk: src.vk,
                src_mods: src.modifiers & (MOD_CONTROL | MOD_SHIFT | MOD_ALT | MOD_WIN),
                dst_vk: dst.vk,
                dst_mods: dst.modifiers & (MOD_CONTROL | MOD_SHIFT | MOD_ALT | MOD_WIN),
            });
        }
    }
    out
}

unsafe fn current_mods_mask() -> u32 {
    let down = |vk: i32| (GetAsyncKeyState(vk) as u16 & 0x8000) != 0;
    let mut m = 0u32;
    if down(VK_CONTROL.0 as i32) {
        m |= MOD_CONTROL;
    }
    if down(VK_SHIFT.0 as i32) {
        m |= MOD_SHIFT;
    }
    if down(VK_MENU.0 as i32) {
        m |= MOD_ALT;
    }
    if down(VK_LWIN.0 as i32) || down(VK_RWIN.0 as i32) {
        m |= MOD_WIN;
    }
    m
}

unsafe fn send_vk(vk: u32, mods: u32, is_down: bool) {
    let make = |k: u16, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(k),
                dwFlags: if up { KEYEVENTF_KEYUP } else { Default::default() },
                ..Default::default()
            },
        },
    };

    let mut seq = Vec::with_capacity(8);
    if is_down {
        if (mods & MOD_CONTROL) != 0 { seq.push(make(VK_CONTROL.0, false)); }
        if (mods & MOD_SHIFT) != 0 { seq.push(make(VK_SHIFT.0, false)); }
        if (mods & MOD_ALT) != 0 { seq.push(make(VK_MENU.0, false)); }
        if (mods & MOD_WIN) != 0 { seq.push(make(VK_LWIN.0, false)); }
        seq.push(make(vk as u16, false));
    } else {
        seq.push(make(vk as u16, true));
        if (mods & MOD_WIN) != 0 { seq.push(make(VK_LWIN.0, true)); }
        if (mods & MOD_ALT) != 0 { seq.push(make(VK_MENU.0, true)); }
        if (mods & MOD_SHIFT) != 0 { seq.push(make(VK_SHIFT.0, true)); }
        if (mods & MOD_CONTROL) != 0 { seq.push(make(VK_CONTROL.0, true)); }
    }
    let _ = SendInput(&seq, std::mem::size_of::<INPUT>() as i32);
}

unsafe extern "system" fn kb_hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        if let Some(st) = HOOK_STATE.get() {
            let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
            let msg = wparam.0 as u32;
            // Some keyboards emit injected volume keys as well as HID reports.
            if (kb.flags.0 & LLKHF_INJECTED.0 == 0 || matches!(kb.vkCode, 0xad..=0xaf))
                && matches!(msg, WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP)
                && crate::media::key(kb.vkCode, matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN))
            {
                return LRESULT(1);
            }
            // Ignore synthetic/injected events to prevent recursion
            if (kb.flags.0 & LLKHF_INJECTED.0) == 0 {
                let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
                let is_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
                let vk = kb.vkCode;

                // 1. Win+V clipboard history interception (only when clipboard history is enabled & not paused)
                if st.clipboard_enabled.load(Ordering::Relaxed)
                    && !st.paused.load(Ordering::Relaxed)
                    && vk == b'V' as u32
                {
                    let mods = current_mods_mask();
                    if is_down && mods == MOD_WIN {
                        if !st.win_v_down.swap(true, Ordering::Relaxed) {
                            let fg = GetForegroundWindow().0 as isize;
                            let dh = st.daemon_hwnd.load(Ordering::Relaxed);
                            if dh != 0 {
                                let _ = PostMessageW(
                                    Some(HWND(dh as *mut _)),
                                    st.open_clip_msg,
                                    WPARAM(fg as usize),
                                    LPARAM(0),
                                );
                            }
                        }
                        return LRESULT(1);
                    } else if is_up && st.win_v_down.swap(false, Ordering::Relaxed) {
                        return LRESULT(1);
                    }
                }

                // 2. User key remapping rules
                if st.enabled.load(Ordering::Relaxed)
                    && !st.paused.load(Ordering::Relaxed)
                    && (is_down || is_up)
                {
                    if let Ok(rules) = st.rules.try_read() {
                        let mods = current_mods_mask();
                        for r in rules.iter() {
                            if r.src_vk == vk && (r.src_mods == 0 || r.src_mods == mods) {
                                send_vk(r.dst_vk, r.dst_mods, is_down);
                                return LRESULT(1);
                            }
                        }
                    }
                }
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

pub struct KeyboardManager {
    state: Arc<SharedHookState>,
    tid: Arc<AtomicIsize>,
    thread: Option<JoinHandle<()>>,
}

impl KeyboardManager {
    pub fn start(daemon_hwnd: HWND, open_clip_msg: u32, settings: &Settings) -> Self {
        let state = HOOK_STATE
            .get_or_init(|| {
                Arc::new(SharedHookState {
                    enabled: AtomicBool::new(settings.keyboard_manager_enabled),
                    clipboard_enabled: AtomicBool::new(settings.clipboard_history_enabled),
                    paused: AtomicBool::new(false),
                    daemon_hwnd: AtomicIsize::new(daemon_hwnd.0 as isize),
                    open_clip_msg,
                    win_v_down: AtomicBool::new(false),
                    rules: RwLock::new(compile_rules(settings)),
                })
            })
            .clone();

        state
            .daemon_hwnd
            .store(daemon_hwnd.0 as isize, Ordering::Relaxed);
        state
            .enabled
            .store(settings.keyboard_manager_enabled, Ordering::Relaxed);
        state
            .clipboard_enabled
            .store(settings.clipboard_history_enabled, Ordering::Relaxed);
        if !settings.clipboard_history_enabled {
            state.win_v_down.store(false, Ordering::Relaxed);
        }
        if let Ok(mut w) = state.rules.write() {
            *w = compile_rules(settings);
        }

        let tid = Arc::new(AtomicIsize::new(0));
        let tid_bg = tid.clone();
        let thread = thread::spawn(move || unsafe {
            tid_bg.store(GetCurrentThreadId() as isize, Ordering::Relaxed);
            let hook: HHOOK = match SetWindowsHookExW(WH_KEYBOARD_LL, Some(kb_hook_proc), None, 0) {
                Ok(h) => h,
                Err(_) => return,
            };
            let mut msg = MSG::default();
            crate::media::start();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                crate::media::message(&msg);
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let _ = UnhookWindowsHookEx(hook);
            crate::media::stop();
        });

        Self {
            state,
            tid,
            thread: Some(thread),
        }
    }

    pub fn apply_settings(&self, settings: &Settings) {
        self.state
            .enabled
            .store(settings.keyboard_manager_enabled, Ordering::Relaxed);
        self.state
            .clipboard_enabled
            .store(settings.clipboard_history_enabled, Ordering::Relaxed);
        if !settings.clipboard_history_enabled {
            self.state.win_v_down.store(false, Ordering::Relaxed);
        }
        if let Ok(mut w) = self.state.rules.write() {
            *w = compile_rules(settings);
        }
    }

    pub fn set_media(&self, enabled: bool) -> bool {
        let tid = self.tid.load(Ordering::Relaxed) as u32;
        tid != 0 && unsafe {
            PostThreadMessageW(tid, crate::media::TOGGLE, WPARAM(enabled as usize), LPARAM(0)).is_ok()
        }
    }

    pub fn set_paused(&self, paused: bool) {
        self.state.paused.store(paused, Ordering::Relaxed);
    }
}

impl Drop for KeyboardManager {
    fn drop(&mut self) {
        let t = self.tid.load(Ordering::Relaxed) as u32;
        if t != 0 {
            unsafe {
                let _ = PostThreadMessageW(t, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

//! Suppresses native Windows toast notification banners without disabling
//! `UserNotificationListener` or modifying system registry settings.
//!
//! Only cloaks/hides the `Windows.UI.Core.CoreWindow` toast banner hosted by
//! `ShellExperienceHost.exe` / `ShellHost.exe` and restores cloak state on stop.
use std::collections::HashSet;
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::sync::Mutex;
use windows::core::BOOL;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CLOAK};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::*;

static THREAD: AtomicU32 = AtomicU32::new(0);
static CLOAKED: Mutex<Option<HashSet<isize>>> = Mutex::new(None);

const TOAST_TITLES: &[&str] = &[
    "new notification",
    "yeni bildirim",
    "nowe powiadomienie",
    "neue benachrichtigung",
    "nouvelle notification",
    "nueva notificación",
    "nuova notifica",
    "nova notificação",
    "новое уведомление",
    "新通知",
    "新しい通知",
    "새 알림",
];

fn is_toast_banner(hwnd: HWND) -> bool {
    unsafe {
        let mut cls = [0u16; 64];
        let clen = GetClassNameW(hwnd, &mut cls);
        if clen <= 0 || String::from_utf16_lossy(&cls[..clen as usize]) != "Windows.UI.Core.CoreWindow" {
            return false;
        }
        let mut title = [0u16; 128];
        let tlen = GetWindowTextW(hwnd, &mut title);
        if tlen <= 0 {
            return false;
        }
        let t = String::from_utf16_lossy(&title[..tlen as usize]).trim().to_lowercase();
        if !TOAST_TITLES.iter().any(|k| *k == t) {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let Some(path) = crate::util::process_path(pid) else { return false };
        let lower = path.to_lowercase();
        lower.ends_with("\\shellexperiencehost.exe") || lower.ends_with("\\shellhost.exe")
    }
}

fn suppress(hwnd: HWND) {
    unsafe {
        let on: u32 = 1;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_CLOAK, &on as *const u32 as *const _, size_of::<u32>() as u32);
        let _ = ShowWindowAsync(hwnd, SW_HIDE);
        let mut set = CLOAKED.lock().unwrap();
        set.get_or_insert_with(HashSet::new).insert(crate::util::id(hwnd));
    }
}

fn uncloak_all() {
    let list: Vec<isize> = CLOAKED.lock().unwrap().take().into_iter().flatten().collect();
    let off: u32 = 0;
    for id in list {
        let h = crate::util::hwnd(id);
        unsafe {
            if IsWindow(Some(h)).as_bool() {
                let _ = DwmSetWindowAttribute(h, DWMWA_CLOAK, &off as *const u32 as *const _, size_of::<u32>() as u32);
            }
        }
    }
}

unsafe extern "system" fn on_event(_hook: HWINEVENTHOOK, _event: u32, hwnd: HWND, id_object: i32, _id_child: i32, _thread: u32, _time: u32) {
    if id_object != OBJID_WINDOW.0 || hwnd.0.is_null() {
        return;
    }
    if is_toast_banner(hwnd) {
        suppress(hwnd);
    }
}

unsafe extern "system" fn enum_existing(hwnd: HWND, _lparam: LPARAM) -> BOOL {
    if IsWindowVisible(hwnd).as_bool() && is_toast_banner(hwnd) {
        suppress(hwnd);
    }
    TRUE
}

pub fn set(on: bool) {
    if on {
        start();
    } else {
        stop();
    }
}

fn start() {
    if THREAD.load(SeqCst) != 0 {
        return;
    }
    crate::util::thread("banner", move || unsafe {
        let tid = GetCurrentThreadId();
        if THREAD.compare_exchange(0, tid, SeqCst, SeqCst).is_err() {
            return;
        }
        let _ = EnumWindows(Some(enum_existing), LPARAM(0));
        let hook = SetWinEventHook(EVENT_OBJECT_CREATE, EVENT_OBJECT_LOCATIONCHANGE, None, Some(on_event), 0, 0, WINEVENT_OUTOFCONTEXT);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if !hook.is_invalid() {
            let _ = UnhookWinEvent(hook);
        }
        THREAD.compare_exchange(tid, 0, SeqCst, SeqCst).ok();
        uncloak_all();
    });
}

pub fn stop() {
    let tid = THREAD.swap(0, SeqCst);
    if tid != 0 {
        unsafe {
            let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
    uncloak_all();
}

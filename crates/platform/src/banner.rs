//! Suppresses native Windows toast notification banners without disabling
//! `UserNotificationListener` or modifying system registry settings.
//!
//! Only cloaks/hides the `Windows.UI.Core.CoreWindow` toast banner hosted by
//! `ShellExperienceHost.exe` / `ShellHost.exe` and restores cloak state on stop.
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::sync::mpsc::Sender;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::core::BOOL;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CLOAK};
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
use windows::Win32::System::Threading::{GetCurrentThreadId, GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::*;

static LIFECYCLE: Mutex<()> = Mutex::new(());
static GEN: AtomicU32 = AtomicU32::new(0);
static THREAD: AtomicU32 = AtomicU32::new(0);
static CLOAKED: Mutex<Option<HashSet<isize>>> = Mutex::new(None);
static NOTIFY: Mutex<Option<Sender<crate::notify::Cmd>>> = Mutex::new(None);

const STILL_ACTIVE_CODE: u32 = 259;
const SHELL_REFRESH_MS: u32 = 15_000;
const LOOK_DEBOUNCE: Duration = Duration::from_millis(250);

// UTF-16 for "Windows.UI.Core.CoreWindow" (zero-allocation class check).
const CORE_WINDOW: &[u16] = &[
    b'W' as u16, b'i' as u16, b'n' as u16, b'd' as u16, b'o' as u16, b'w' as u16, b's' as u16,
    b'.' as u16, b'U' as u16, b'I' as u16, b'.' as u16, b'C' as u16, b'o' as u16, b'r' as u16, b'e' as u16,
    b'.' as u16, b'C' as u16, b'o' as u16, b'r' as u16, b'e' as u16, b'W' as u16, b'i' as u16, b'n' as u16, b'd' as u16, b'o' as u16, b'w' as u16,
];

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

thread_local! {
    static PID_CACHE: RefCell<HashMap<u32, bool>> = RefCell::new(HashMap::new());
    static SHELL_HOOKS: RefCell<HashMap<u32, HWINEVENTHOOK>> = RefCell::new(HashMap::new());
    static LAST_LOOK: RefCell<HashMap<isize, Instant>> = RefCell::new(HashMap::new());
}

fn is_core_window(cls: &[u16]) -> bool {
    cls == CORE_WINDOW
}

fn is_toast_title(title: &str) -> bool {
    let t = title.trim().to_lowercase();
    TOAST_TITLES.iter().any(|k| *k == t)
}

fn is_shell_exe_name(name: &str) -> bool {
    name.eq_ignore_ascii_case("shellexperiencehost.exe") || name.eq_ignore_ascii_case("shellhost.exe")
}

fn is_shell_pid(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    PID_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        if let Some(&hit) = cache.get(&pid) {
            return hit;
        }
        if cache.len() >= 256 {
            cache.clear();
        }
        let ok = crate::util::process_path(pid).is_some_and(|path| {
            let lower = path.to_lowercase();
            lower.ends_with("\\shellexperiencehost.exe") || lower.ends_with("\\shellhost.exe")
        });
        cache.insert(pid, ok);
        ok
    })
}

fn pid_alive(pid: u32) -> bool {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
        let mut code = 0u32;
        let ok = GetExitCodeProcess(h, &mut code).is_ok() && code == STILL_ACTIVE_CODE;
        let _ = CloseHandle(h);
        ok
    }
}

fn find_shell_pids() -> Vec<u32> {
    let mut out = vec![];
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                if is_shell_exe_name(&name) {
                    out.push(entry.th32ProcessID);
                }
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    out
}

fn attach_shell_pid(pid: u32) {
    if pid == 0 {
        return;
    }
    SHELL_HOOKS.with(|m| {
        let mut map = m.borrow_mut();
        if map.contains_key(&pid) {
            return;
        }
        unsafe {
            let h = SetWinEventHook(
                EVENT_OBJECT_LOCATIONCHANGE,
                EVENT_OBJECT_LOCATIONCHANGE,
                None,
                Some(on_event),
                pid,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            );
            if !h.is_invalid() {
                map.insert(pid, h);
            }
        }
    });
}

fn refresh_shell_hooks(force_scan: bool) {
    let mut need_scan = force_scan;
    SHELL_HOOKS.with(|m| {
        let mut map = m.borrow_mut();
        let dead: Vec<u32> = map.keys().copied().filter(|&pid| !pid_alive(pid)).collect();
        for pid in dead {
            if let Some(h) = map.remove(&pid) {
                unsafe {
                    let _ = UnhookWinEvent(h);
                }
            }
            PID_CACHE.with(|c| c.borrow_mut().remove(&pid));
            need_scan = true;
        }
        if map.is_empty() {
            need_scan = true;
        }
    });
    if need_scan {
        for pid in find_shell_pids() {
            PID_CACHE.with(|c| c.borrow_mut().insert(pid, true));
            attach_shell_pid(pid);
        }
    }
}

fn unhook_shell_hooks() {
    SHELL_HOOKS.with(|m| {
        for (_, h) in m.borrow_mut().drain() {
            unsafe {
                let _ = UnhookWinEvent(h);
            }
        }
    });
    PID_CACHE.with(|c| c.borrow_mut().clear());
    LAST_LOOK.with(|c| c.borrow_mut().clear());
}

fn toast_banner_pid(hwnd: HWND) -> Option<u32> {
    unsafe {
        let mut cls = [0u16; 64];
        let clen = GetClassNameW(hwnd, &mut cls);
        if clen <= 0 || !is_core_window(&cls[..clen as usize]) {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if !is_shell_pid(pid) {
            return None;
        }
        let mut title = [0u16; 128];
        let tlen = GetWindowTextW(hwnd, &mut title);
        if tlen <= 0 {
            return None;
        }
        let t = String::from_utf16_lossy(&title[..tlen as usize]);
        is_toast_title(&t).then_some(pid)
    }
}

fn notify_look(id: isize) {
    let should_send = LAST_LOOK.with(|m| {
        let mut map = m.borrow_mut();
        let now = Instant::now();
        if map.get(&id).is_some_and(|prev| now.duration_since(*prev) < LOOK_DEBOUNCE) {
            return false;
        }
        if map.len() >= 128 {
            map.retain(|_, t| now.duration_since(*t) < Duration::from_secs(60));
        }
        map.insert(id, now);
        true
    });
    if should_send {
        if let Some(tx) = NOTIFY.lock().unwrap().as_ref() {
            let _ = tx.send(crate::notify::Cmd::Look);
        }
    }
}

fn suppress(hwnd: HWND, event: u32) {
    unsafe {
        if event == EVENT_OBJECT_LOCATIONCHANGE && !IsWindowVisible(hwnd).as_bool() {
            return;
        }
        let on: u32 = 1;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_CLOAK, &on as *const u32 as *const _, size_of::<u32>() as u32);
        let _ = ShowWindowAsync(hwnd, SW_HIDE);
        let id = crate::util::id(hwnd);
        {
            let mut set = CLOAKED.lock().unwrap();
            set.get_or_insert_with(HashSet::new).insert(id);
        }
        notify_look(id);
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

unsafe extern "system" fn on_event(_hook: HWINEVENTHOOK, event: u32, hwnd: HWND, id_object: i32, _id_child: i32, _thread: u32, _time: u32) {
    if id_object != OBJID_WINDOW.0 || hwnd.0.is_null() {
        return;
    }
    if event == EVENT_OBJECT_DESTROY {
        let id = crate::util::id(hwnd);
        if let Some(set) = CLOAKED.lock().unwrap().as_mut() {
            set.remove(&id);
        }
        LAST_LOOK.with(|m| {
            m.borrow_mut().remove(&id);
        });
        return;
    }
    if let Some(pid) = toast_banner_pid(hwnd) {
        if event != EVENT_OBJECT_LOCATIONCHANGE {
            attach_shell_pid(pid);
        }
        suppress(hwnd, event);
    }
}

unsafe extern "system" fn enum_existing(hwnd: HWND, _lparam: LPARAM) -> BOOL {
    if IsWindowVisible(hwnd).as_bool() {
        if let Some(pid) = toast_banner_pid(hwnd) {
            attach_shell_pid(pid);
            suppress(hwnd, EVENT_OBJECT_SHOW);
        }
    }
    TRUE
}

pub fn set(on: bool, notify: Option<Sender<crate::notify::Cmd>>) {
    let _guard = LIFECYCLE.lock().unwrap();
    *NOTIFY.lock().unwrap() = if on { notify } else { None };
    if on {
        start_locked();
    } else {
        stop_locked();
    }
}

fn start_locked() {
    if THREAD.load(SeqCst) != 0 {
        return;
    }
    let gen = GEN.fetch_add(1, SeqCst) + 1;
    crate::util::thread("banner", move || unsafe {
        if GEN.load(SeqCst) != gen {
            return;
        }
        let tid = GetCurrentThreadId();
        if THREAD.compare_exchange(0, tid, SeqCst, SeqCst).is_err() {
            return;
        }
        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        let global_hooks = [
            SetWinEventHook(EVENT_OBJECT_CREATE, EVENT_OBJECT_CREATE, None, Some(on_event), 0, 0, flags),
            SetWinEventHook(EVENT_OBJECT_SHOW, EVENT_OBJECT_SHOW, None, Some(on_event), 0, 0, flags),
            SetWinEventHook(EVENT_OBJECT_UNCLOAKED, EVENT_OBJECT_UNCLOAKED, None, Some(on_event), 0, 0, flags),
            SetWinEventHook(EVENT_OBJECT_DESTROY, EVENT_OBJECT_DESTROY, None, Some(on_event), 0, 0, flags),
        ];
        refresh_shell_hooks(true);
        let _ = EnumWindows(Some(enum_existing), LPARAM(0));
        let timer = SetTimer(None, 0, SHELL_REFRESH_MS, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_TIMER && msg.hwnd.0.is_null() {
                refresh_shell_hooks(false);
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if timer != 0 {
            let _ = KillTimer(None, timer);
        }
        for h in global_hooks {
            if !h.is_invalid() {
                let _ = UnhookWinEvent(h);
            }
        }
        unhook_shell_hooks();
        THREAD.compare_exchange(tid, 0, SeqCst, SeqCst).ok();
        if GEN.load(SeqCst) == gen {
            uncloak_all();
        }
    });
}

fn stop_locked() {
    GEN.fetch_add(1, SeqCst);
    let tid = THREAD.swap(0, SeqCst);
    if tid != 0 {
        unsafe {
            let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
    uncloak_all();
}

pub fn stop() {
    let _guard = LIFECYCLE.lock().unwrap();
    *NOTIFY.lock().unwrap() = None;
    stop_locked();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_core_window_utf16() {
        let ok: Vec<u16> = "Windows.UI.Core.CoreWindow".encode_utf16().collect();
        let no: Vec<u16> = "Shell_TrayWnd".encode_utf16().collect();
        assert!(is_core_window(&ok));
        assert!(!is_core_window(&no));
    }

    #[test]
    fn matches_toast_titles_and_shell_exes() {
        assert!(is_toast_title("Yeni bildirim"));
        assert!(is_toast_title("  New Notification "));
        assert!(!is_toast_title("Settings"));
        assert!(is_shell_exe_name("ShellExperienceHost.exe"));
        assert!(is_shell_exe_name("shellhost.exe"));
        assert!(!is_shell_exe_name("explorer.exe"));
    }
}

use super::Action;
use std::mem::size_of;
use std::sync::mpsc::Receiver;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as Manager,
};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WPARAM};
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

fn spotify(manager: &mut Option<Manager>) -> windows::core::Result<Option<Session>> {
    if manager.is_none() {
        *manager = Some(Manager::RequestAsync()?.join()?);
    }
    let sessions = manager.as_ref().unwrap().GetSessions()?;
    for i in 0..sessions.Size()? {
        let session = sessions.GetAt(i)?;
        if session
            .SourceAppUserModelId()?
            .to_string_lossy()
            .to_ascii_lowercase()
            .contains("spotify")
        {
            return Ok(Some(session));
        }
    }
    Ok(None)
}
fn control(session: Session, a: Action) -> windows::core::Result<bool> {
    match a {
        Action::Next => session.TrySkipNextAsync()?,
        Action::Prev => session.TrySkipPreviousAsync()?,
        Action::PlayPause => session.TryTogglePlayPauseAsync()?,
    }
    .join()
}

// Preserve Spotify priority even when Windows hasn't published its session yet.
unsafe fn spotify_window(a: Action) -> Option<bool> {
    let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
    let mut p = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut ids = Vec::new();
    let mut more = Process32FirstW(snapshot, &mut p);
    while more.is_ok() {
        let n = p
            .szExeFile
            .iter()
            .position(|&ch| ch == 0)
            .unwrap_or(p.szExeFile.len());
        if String::from_utf16_lossy(&p.szExeFile[..n]).eq_ignore_ascii_case("spotify.exe") {
            ids.push(p.th32ProcessID);
        }
        more = Process32NextW(snapshot, &mut p);
    }
    let _ = CloseHandle(snapshot);
    if ids.is_empty() {
        return None;
    }
    struct Search {
        ids: Vec<u32>,
        hwnd: Option<HWND>,
    }
    unsafe extern "system" fn visit(hwnd: HWND, data: LPARAM) -> windows::core::BOOL {
        let search = &mut *(data.0 as *mut Search);
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if search.ids.contains(&pid)
            && IsWindowVisible(hwnd).as_bool()
            && GetWindow(hwnd, GW_OWNER).is_err()
        {
            search.hwnd = Some(hwnd);
            return false.into();
        }
        true.into()
    }
    let mut search = Search { ids, hwnd: None };
    let _ = EnumWindows(Some(visit), LPARAM((&mut search as *mut Search) as isize));
    let cmd = match a {
        Action::Next => 11,
        Action::Prev => 12,
        Action::PlayPause => 14,
    };
    Some(search.hwnd.is_some_and(|h| {
        PostMessageW(Some(h), WM_APPCOMMAND, WPARAM(0), LPARAM(cmd << 16)).is_ok()
    }))
}
unsafe fn media_key(a: Action) -> bool {
    let vk = match a {
        Action::Next => VK_MEDIA_NEXT_TRACK,
        Action::Prev => VK_MEDIA_PREV_TRACK,
        Action::PlayPause => VK_MEDIA_PLAY_PAUSE,
    };
    let inputs = [
        KEYEVENTF_EXTENDEDKEY,
        KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP,
    ]
    .map(|flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: flags,
                ..Default::default()
            },
        },
    });
    SendInput(&inputs, size_of::<INPUT>() as i32) == 2
}

pub(super) fn start(rx: Receiver<(Action, &'static str)>, raw: bool, hotkeys: usize) {
    std::thread::spawn(move || {
        let initialized = unsafe { RoInitialize(RO_INIT_MULTITHREADED).is_ok() };
        let mut manager = None;
        let ready = initialized && matches!(spotify(&mut manager), Ok(Some(_)));
        let header = format!("UltraSS raw={raw} hotkeys={hotkeys}/6 Spotify={ready}\n");
        let path = ultrass_storage::settings::app_data_dir().join("media.log");
        let mut log = std::collections::VecDeque::new();
        let _ = std::fs::write(&path, &header);
        for (action, source) in rx {
            let result =
                spotify(&mut manager).and_then(|s| s.map(|s| control(s, action)).transpose());
            let (via, ok) = if matches!(result, Ok(Some(true))) {
                ("Spotify", true)
            } else {
                if result.is_err() {
                    manager = None;
                }
                match unsafe { spotify_window(action) } {
                    Some(ok) => ("SpotifyWindow", ok),
                    None => ("MediaKey", unsafe { media_key(action) }),
                }
            };
            if log.len() >= 30 {
                log.pop_front();
            }
            log.push_back(format!("{source} {action:?} via={via} ok={ok}\n"));
            let _ = std::fs::write(
                &path,
                header.clone() + &log.iter().cloned().collect::<String>(),
            );
        }
        drop(manager);
        if initialized {
            unsafe {
                RoUninitialize();
            }
        }
    });
}

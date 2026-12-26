//! Scoped Named Pipe JSON-line IPC for Smooth integrated UltraSS tools.
//! Uses user + Windows session + normalized data root scope so it never collides
//! with a standalone UltraSS installation.

use serde::de::DeserializeOwned;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Read};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use ultrass_protocol::{CaptureMessage, ToolCommand, ToolResponse};
use ultrass_storage::data_root;
use windows::core::HSTRING;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, HANDLE, INVALID_HANDLE_VALUE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FlushFileBuffers, ReadFile, WriteFile, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
    FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId,
    SetNamedPipeHandleState, WaitNamedPipeW, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::GetCurrentProcessId;

/// Computes a deterministic, filesystem/pipe-safe scope hash from username,
/// Windows session ID, and normalized Smooth data root.
pub fn instance_scope() -> String {
    let user = std::env::var("USERNAME").unwrap_or_else(|_| "user".into());
    let mut session_id: u32 = 0;
    unsafe {
        let _ = ProcessIdToSessionId(GetCurrentProcessId(), &mut session_id);
    }
    let root = data_root()
        .to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase();
    let mut hasher = Sha256::new();
    hasher.update(user.to_ascii_lowercase().as_bytes());
    hasher.update(b"|");
    hasher.update(session_id.to_le_bytes());
    hasher.update(b"|");
    hasher.update(root.as_bytes());
    let digest = hasher.finalize();
    format!(
        "{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7]
    )
}

pub fn tool_ui_pipe_name() -> String {
    format!(r"\\.\pipe\smooth_ultrass_tool_ui_{}", instance_scope())
}

pub fn tool_shell_pipe_name() -> String {
    format!(r"\\.\pipe\smooth_ultrass_tool_shell_{}", instance_scope())
}

/// Checks whether a named pipe server is currently listening (non-blocking / short wait).
pub fn pipe_exists(pipe_name: &str) -> bool {
    let wide = HSTRING::from(pipe_name);
    unsafe {
        if WaitNamedPipeW(&wide, 10).as_bool() {
            return true;
        }
        GetLastError() == ERROR_PIPE_BUSY
    }
}

/// Sends a single JSON-line message and reads back a JSON-line response within `timeout`.
pub fn send_json_request<Req: Serialize, Res: DeserializeOwned>(
    pipe_name: &str,
    req: &Req,
    timeout: Duration,
) -> Option<Res> {
    let mut line = serde_json::to_string(req).ok()?;
    line.push('\n');
    let deadline = Instant::now() + timeout;
    let wide = HSTRING::from(pipe_name);

    loop {
        let handle = unsafe {
            CreateFileW(
                &wide,
                (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                Default::default(),
                None,
            )
        };
        match handle {
            Ok(h) if !h.is_invalid() => {
                let res = exchange_over_handle(h, line.as_bytes());
                unsafe {
                    let _ = CloseHandle(h);
                }
                return res;
            }
            _ => {
                let err = unsafe { GetLastError() };
                if Instant::now() >= deadline {
                    return None;
                }
                if err == ERROR_PIPE_BUSY {
                    let rem = deadline
                        .saturating_duration_since(Instant::now())
                        .as_millis()
                        .min(200) as u32;
                    unsafe {
                        let _ = WaitNamedPipeW(&wide, rem.max(10));
                    }
                } else {
                    std::thread::sleep(Duration::from_millis(25));
                }
            }
        }
    }
}

fn exchange_over_handle<Res: DeserializeOwned>(h: HANDLE, payload: &[u8]) -> Option<Res> {
    unsafe {
        let mode = PIPE_READMODE_BYTE;
        let _ = SetNamedPipeHandleState(h, Some(&mode), None, None);
        let mut written = 0u32;
        if WriteFile(h, Some(payload), Some(&mut written), None).is_err() {
            return None;
        }
        let _ = FlushFileBuffers(h);
        let mut buf = [0u8; 16384];
        let mut read = 0u32;
        if ReadFile(h, Some(&mut buf), Some(&mut read), None).is_ok() && read > 0 {
            let text = std::str::from_utf8(&buf[..read as usize]).ok()?;
            let first = text.lines().next()?;
            return serde_json::from_str(first).ok();
        }
        None
    }
}

pub fn send_tool_command(pipe_name: &str, cmd: &ToolCommand, timeout: Duration) -> Option<ToolResponse> {
    send_json_request(pipe_name, cmd, timeout)
}

pub fn try_send_tool_command_once(pipe_name: &str, cmd: &ToolCommand) -> bool {
    send_json_request::<ToolCommand, ToolResponse>(pipe_name, cmd, Duration::from_millis(80)).is_some()
}

pub fn send_capture_message(
    pipe_name: &str,
    msg: &CaptureMessage,
    timeout: Duration,
) -> Option<CaptureMessage> {
    send_json_request(pipe_name, msg, timeout)
}

/// Runs a JSON-line Named Pipe server with per-connection worker threads so one slow
/// client cannot stall other requests. Stops when `stop` is set or `on_msg` returns `keep_running = false`.
pub fn serve_json_pipe<Req, Res, F>(
    pipe_name: String,
    stop: Arc<AtomicBool>,
    on_msg: Arc<F>,
) where
    Req: DeserializeOwned + Send + 'static,
    Res: Serialize + Send + 'static,
    F: Fn(Req, u32) -> (Res, bool) + Send + Sync + 'static,
{
    let wide = HSTRING::from(pipe_name.as_str());
    while !stop.load(Ordering::Relaxed) {
        let handle: HANDLE = unsafe {
            CreateNamedPipeW(
                &wide,
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                16,
                65536,
                16384,
                0,
                None,
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_invalid() {
            std::thread::sleep(Duration::from_millis(60));
            continue;
        }
        let connected = unsafe {
            ConnectNamedPipe(handle, None).is_ok() || GetLastError() == ERROR_PIPE_CONNECTED
        };
        if !connected {
            unsafe {
                let _ = CloseHandle(handle);
            }
            continue;
        }
        if stop.load(Ordering::Relaxed) {
            unsafe {
                let _ = DisconnectNamedPipe(handle);
                let _ = CloseHandle(handle);
            }
            break;
        }
        let raw_handle = handle.0 as isize;
        let stop_ref = stop.clone();
        let handler = on_msg.clone();
        std::thread::spawn(move || {
            let h = HANDLE(raw_handle as *mut _);
            let mut client_pid = 0u32;
            unsafe {
                let _ = GetNamedPipeClientProcessId(h, &mut client_pid);
            }
            let mut buf = [0u8; 16384];
            let mut read = 0u32;
            let ok = unsafe { ReadFile(h, Some(&mut buf), Some(&mut read), None).is_ok() && read > 0 };
            if ok {
                let slice = &buf[..read as usize];
                let reader = BufReader::new(slice);
                for line in reader.lines().map_while(Result::ok) {
                    if let Ok(req) = serde_json::from_str::<Req>(&line) {
                        let (resp, keep_running) = handler(req, client_pid);
                        if let Ok(mut out) = serde_json::to_string(&resp) {
                            out.push('\n');
                            let mut written = 0u32;
                            unsafe {
                                let _ = WriteFile(h, Some(out.as_bytes()), Some(&mut written), None);
                                let _ = FlushFileBuffers(h);
                            }
                        }
                        if !keep_running {
                            stop_ref.store(true, Ordering::Relaxed);
                            break;
                        }
                    }
                }
            }
            unsafe {
                let _ = DisconnectNamedPipe(h);
                let _ = CloseHandle(h);
            }
        });
    }
}

/// Wakes a blocking `ConnectNamedPipe` loop after `stop` is set to `true`.
pub fn poke_pipe(pipe_name: &str) {
    let wide = HSTRING::from(pipe_name);
    unsafe {
        if let Ok(h) = CreateFileW(
            &wide,
            (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            Default::default(),
            None,
        ) {
            let _ = CloseHandle(h);
        }
    }
}

// Keep unused imports clean for std::io::Read when needed
#[allow(dead_code)]
fn _keep_read_trait<R: Read>(_: R) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoped_pipe_names_do_not_collide_with_standalone_ultrass() {
        let ui = tool_ui_pipe_name();
        let shell = tool_shell_pipe_name();
        assert!(ui.starts_with(r"\\.\pipe\smooth_ultrass_tool_ui_"));
        assert!(shell.starts_with(r"\\.\pipe\smooth_ultrass_tool_shell_"));
        assert_ne!(ui, shell);
        assert!(!ui.contains("UltraSS_UI_"));
        assert!(!shell.contains("UltraSS_Daemon_"));
    }
}

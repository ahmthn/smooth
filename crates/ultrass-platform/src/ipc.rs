//! Scoped Named Pipe JSON-line IPC for Smooth integrated UltraSS tools.
//! Uses user + Windows session + normalized data root scope so it never collides
//! with a standalone UltraSS installation.

use serde::de::DeserializeOwned;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::cell::UnsafeCell;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use ultrass_protocol::{CaptureMessage, ToolCommand, ToolResponse};
use ultrass_storage::data_root;
use windows::core::HSTRING;
use windows::Win32::Foundation::{GetLastError, ERROR_IO_PENDING, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Storage::FileSystem::{CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, WaitNamedPipeW, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE, PIPE_WAIT};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{CreateEventW, GetCurrentProcessId, WaitForSingleObject, INFINITE};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

const WORKER_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_LINE: usize = 64 * 1024;

struct Pipe(OwnedHandle);

impl Pipe {
    fn raw(&self) -> HANDLE {
        HANDLE(self.0.as_raw_handle())
    }

    fn server(name: &HSTRING) -> Option<Self> {
        unsafe {
            let h = CreateNamedPipeW(name, PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED, PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT, 16, 65536, 16384, 0, None);
            (!h.is_invalid()).then(|| Self(OwnedHandle::from_raw_handle(h.0)))
        }
    }

    fn client(name: &HSTRING) -> windows::core::Result<Self> {
        unsafe {
            let h = CreateFileW(name, (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0, FILE_SHARE_NONE, None, OPEN_EXISTING, FILE_FLAG_OVERLAPPED, None)?;
            Ok(Self(OwnedHandle::from_raw_handle(h.0)))
        }
    }

    fn connect(&self, stop: &AtomicBool) -> bool {
        let Some(op) = Operation::new(Vec::new()) else { return false };
        let result = unsafe { ConnectNamedPipe(self.raw(), Some(op.ov.get())) };
        if result.as_ref().is_err_and(|e| e.code() == ERROR_PIPE_CONNECTED.to_hresult()) {
            return true;
        }
        op.complete(self, result, Wait::Accept(stop)).is_some()
    }

    fn read_line<T: DeserializeOwned>(&self, deadline: Instant) -> Option<T> {
        let mut line = Vec::new();
        while line.len() < MAX_LINE {
            let mut chunk = self.read((MAX_LINE - line.len()).min(16384), deadline)?;
            if let Some(end) = chunk.iter().position(|&b| b == b'\n') {
                line.extend_from_slice(&chunk[..end]);
                return serde_json::from_slice(&line).ok();
            }
            line.append(&mut chunk);
        }
        None
    }

    fn read(&self, size: usize, deadline: Instant) -> Option<Vec<u8>> {
        if Instant::now() >= deadline {
            return None;
        }
        let mut op = Operation::new(vec![0; size])?;
        let result = unsafe { ReadFile(self.raw(), Some(&mut op.bytes), None, Some(op.ov.get())) };
        let (mut bytes, n) = op.complete(self, result, Wait::Until(deadline))?;
        bytes.truncate(n);
        (!bytes.is_empty()).then_some(bytes)
    }

    fn write_line(&self, value: &impl Serialize, deadline: Instant) -> Option<()> {
        let mut bytes = serde_json::to_vec(value).ok()?;
        bytes.push(b'\n');
        if bytes.len() > MAX_LINE || Instant::now() >= deadline {
            return None;
        }
        let op = Operation::new(bytes)?;
        let result = unsafe { WriteFile(self.raw(), Some(&op.bytes), None, Some(op.ov.get())) };
        let (bytes, n) = op.complete(self, result, Wait::Until(deadline))?;
        (n == bytes.len()).then_some(())
    }
}

enum Wait<'a> {
    Accept(&'a AtomicBool),
    Until(Instant),
}

impl Wait<'_> {
    fn signaled(&self, event: HANDLE) -> bool {
        loop {
            let ms = match self {
                Self::Accept(stop) if stop.load(Ordering::Relaxed) => return false,
                Self::Accept(_) => 100,
                Self::Until(deadline) => {
                    let Some(left) = deadline.checked_duration_since(Instant::now()) else { return false };
                    left.as_millis().clamp(1, (INFINITE - 1) as u128) as u32
                }
            };
            match unsafe { WaitForSingleObject(event, ms) } {
                WAIT_OBJECT_0 => return true,
                WAIT_TIMEOUT => continue,
                _ => return false,
            }
        }
    }
}

// Each submission owns its event, stable OVERLAPPED address and buffer until
// completion, including the race between a deadline and kernel cancellation.
struct Operation {
    // Windows updates the status fields while we wait on the event.
    ov: UnsafeCell<OVERLAPPED>,
    event: OwnedHandle,
    bytes: Vec<u8>,
}

impl Operation {
    fn new(bytes: Vec<u8>) -> Option<Box<Self>> {
        unsafe {
            let event = CreateEventW(None, true, false, None).ok()?;
            let ov = OVERLAPPED { hEvent: event, ..Default::default() };
            Some(Box::new(Self { ov: UnsafeCell::new(ov), event: OwnedHandle::from_raw_handle(event.0), bytes }))
        }
    }

    fn complete(self: Box<Self>, pipe: &Pipe, result: windows::core::Result<()>, wait: Wait<'_>) -> Option<(Vec<u8>, usize)> {
        if let Err(e) = result {
            if e.code() != ERROR_IO_PENDING.to_hresult() {
                return None;
            }
            let event = HANDLE(self.event.as_raw_handle());
            if !wait.signaled(event) {
                unsafe {
                    let _ = CancelIoEx(pipe.raw(), Some(self.ov.get()));
                    if WaitForSingleObject(event, 0) != WAIT_OBJECT_0 {
                        self.retire();
                    }
                }
                return None;
            }
        }
        let mut count = 0;
        unsafe { GetOverlappedResult(pipe.raw(), self.ov.get(), &mut count, false).ok()? };
        Some((self.bytes, count as usize))
    }

    fn retire(self: Box<Self>) {
        // CancelIoEx only requests cancellation. Never block the caller or free
        // kernel-owned memory early, even if spawning the cleanup thread fails.
        let event = self.event.as_raw_handle() as usize;
        let address = Box::into_raw(self) as usize;
        let _ = std::thread::Builder::new().spawn(move || unsafe {
            if WaitForSingleObject(HANDLE(event as *mut _), INFINITE) == WAIT_OBJECT_0 {
                drop(Box::from_raw(address as *mut Operation));
            }
        });
    }
}

/// Computes a deterministic, filesystem/pipe-safe scope hash from username,
/// Windows session ID, and normalized Smooth data root.
pub fn instance_scope() -> String {
    let user = std::env::var("USERNAME").unwrap_or_else(|_| "user".into());
    let mut session_id: u32 = 0;
    unsafe {
        let _ = ProcessIdToSessionId(GetCurrentProcessId(), &mut session_id);
    }
    let root = data_root().to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_ascii_lowercase();
    let mut hasher = Sha256::new();
    hasher.update(user.to_ascii_lowercase().as_bytes());
    hasher.update(b"|");
    hasher.update(session_id.to_le_bytes());
    hasher.update(b"|");
    hasher.update(root.as_bytes());
    let digest = hasher.finalize();
    format!("{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}", digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7])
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

/// A single budget covers connection retries and both directions of the exchange.
pub fn send_json_request<Req: Serialize, Res: DeserializeOwned>(pipe_name: &str, req: &Req, timeout: Duration) -> Option<Res> {
    let deadline = Instant::now().checked_add(timeout)?;
    let wide = HSTRING::from(pipe_name);
    while Instant::now() < deadline {
        match Pipe::client(&wide) {
            Ok(pipe) => {
                pipe.write_line(req, deadline)?;
                return pipe.read_line(deadline);
            }
            Err(e) => {
                let remaining = deadline.checked_duration_since(Instant::now())?;
                if e.code() == ERROR_PIPE_BUSY.to_hresult() {
                    let ms = remaining.as_millis().clamp(1, 200) as u32;
                    unsafe {
                        let _ = WaitNamedPipeW(&wide, ms);
                    }
                } else {
                    std::thread::sleep(remaining.min(Duration::from_millis(25)));
                }
            }
        }
    }
    None
}

pub fn send_tool_command(pipe_name: &str, cmd: &ToolCommand, timeout: Duration) -> Option<ToolResponse> {
    send_json_request(pipe_name, cmd, timeout)
}

pub fn try_send_tool_command_once(pipe_name: &str, cmd: &ToolCommand) -> bool {
    send_json_request::<ToolCommand, ToolResponse>(pipe_name, cmd, Duration::from_millis(80)).is_some()
}

pub fn send_capture_message(pipe_name: &str, msg: &CaptureMessage, timeout: Duration) -> Option<CaptureMessage> {
    send_json_request(pipe_name, msg, timeout)
}

/// Runs a JSON-line Named Pipe server with per-connection worker threads so one slow
/// client cannot stall other requests. Stops when `stop` is set or `on_msg` returns `keep_running = false`.
pub fn serve_json_pipe<Req, Res, F>(pipe_name: String, stop: Arc<AtomicBool>, on_msg: Arc<F>)
where
    Req: DeserializeOwned + Send + 'static,
    Res: Serialize + Send + 'static,
    F: Fn(Req, u32) -> (Res, bool) + Send + Sync + 'static,
{
    let wide = HSTRING::from(pipe_name.as_str());
    while !stop.load(Ordering::Relaxed) {
        let Some(pipe) = Pipe::server(&wide) else {
            std::thread::sleep(Duration::from_millis(60));
            continue;
        };
        if !pipe.connect(&stop) || stop.load(Ordering::Relaxed) {
            continue;
        }
        let stop = stop.clone();
        let handler = on_msg.clone();
        std::thread::spawn(move || {
            let mut client_pid = 0;
            unsafe {
                let _ = GetNamedPipeClientProcessId(pipe.raw(), &mut client_pid);
            }
            let Some(req) = pipe.read_line::<Req>(Instant::now() + WORKER_TIMEOUT) else { return };
            let (resp, keep_running) = handler(req, client_pid);
            if !keep_running {
                stop.store(true, Ordering::Relaxed);
            }
            let deadline = Instant::now() + WORKER_TIMEOUT;
            if pipe.write_line(&resp, deadline).is_some() {
                // One request per connection. Let the peer consume the response
                // and close, without an unbounded flush or discarding unread data.
                let _ = pipe.read(1, deadline);
            }
        });
    }
}

pub fn poke_pipe(pipe_name: &str) {
    let _ = Pipe::client(&HSTRING::from(pipe_name));
}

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

    fn test_pipe(label: &str) -> (String, Pipe) {
        let name = format!(r"\\.\pipe\smooth_ipc_test_{}_{label}", std::process::id());
        let server = Pipe::server(&HSTRING::from(name.as_str())).unwrap();
        (name, server)
    }

    const BUDGET: Duration = Duration::from_millis(120);

    fn assert_timed_out(elapsed: Duration) {
        assert!(elapsed >= BUDGET && elapsed < Duration::from_secs(1), "elapsed {elapsed:?}");
    }

    #[test]
    fn stalled_server_cannot_block_request() {
        let (name, server) = test_pipe("silent_server");
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let worker = std::thread::spawn(move || {
            assert!(server.connect(&stopping));
            assert_eq!(server.read_line::<u32>(Instant::now() + WORKER_TIMEOUT), Some(42));
            let _ = wait.recv_timeout(WORKER_TIMEOUT);
        });
        let start = Instant::now();
        let reply = send_json_request::<_, u32>(&name, &42, BUDGET);
        let elapsed = start.elapsed();
        stop.store(true, Ordering::Relaxed);
        drop(release);
        worker.join().unwrap();
        assert!(reply.is_none());
        assert_timed_out(elapsed);
    }

    #[test]
    fn stalled_client_cannot_block_worker_read_or_write() {
        for write in [false, true] {
            let (name, server) = test_pipe(if write { "blocked_write" } else { "blocked_read" });
            let _client = Pipe::client(&HSTRING::from(name.as_str())).unwrap();
            assert!(server.connect(&AtomicBool::new(false)));
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let payload = "x".repeat(MAX_LINE - 3);
                let start = Instant::now();
                let deadline = start + BUDGET;
                if write {
                    // The outbound quota is advisory. Keep the same deadline
                    // even if Windows buffers more than one complete line.
                    while server.write_line(&payload, deadline).is_some() {}
                } else {
                    assert!(server.read_line::<u32>(deadline).is_none());
                }
                tx.send(start.elapsed()).unwrap();
            });
            assert_timed_out(rx.recv_timeout(WORKER_TIMEOUT).unwrap());
        }
    }

    #[test]
    fn overlapped_request_round_trip() {
        let name = format!(r"\\.\pipe\smooth_ipc_test_{}_roundtrip", std::process::id());
        let stop = Arc::new(AtomicBool::new(false));
        let server_name = name.clone();
        let stopping = stop.clone();
        let worker = std::thread::spawn(move || {
            serve_json_pipe(server_name, stopping, Arc::new(|n: u32, pid| ((n + 1, pid), false)));
        });
        let reply = send_json_request::<_, (u32, u32)>(&name, &41, WORKER_TIMEOUT);
        stop.store(true, Ordering::Relaxed);
        poke_pipe(&name);
        worker.join().unwrap();
        assert_eq!(reply, Some((42, std::process::id())));
    }
}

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
use windows::Win32::Foundation::{GetLastError, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_SEM_TIMEOUT, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Storage::FileSystem::{CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, WaitNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{CreateEventW, GetCurrentProcessId, SetEvent, WaitForMultipleObjects, WaitForSingleObject, INFINITE};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

const WORKER_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_LINE: usize = 64 * 1024;

/// One-shot shutdown shared by the listener, its workers and the owner.
#[derive(Clone)]
pub struct PipeStop(Arc<PipeStopInner>);

struct PipeStopInner {
    stopped: AtomicBool,
    event: OwnedHandle,
}

impl PipeStop {
    pub fn new() -> Self {
        let event = unsafe { CreateEventW(None, true, false, None) }
            .expect("failed to create pipe stop event");
        Self(Arc::new(PipeStopInner {
            stopped: AtomicBool::new(false),
            event: unsafe { OwnedHandle::from_raw_handle(event.0) },
        }))
    }

    pub fn signal(&self) {
        self.0.stopped.store(true, Ordering::Release);
        unsafe {
            let _ = SetEvent(self.raw_event());
        }
    }

    pub fn is_stopped(&self) -> bool {
        self.0.stopped.load(Ordering::Acquire)
    }

    fn raw_event(&self) -> HANDLE {
        HANDLE(self.0.event.as_raw_handle())
    }
}

impl Default for PipeStop {
    fn default() -> Self {
        Self::new()
    }
}

struct Pipe(OwnedHandle);

impl Pipe {
    fn raw(&self) -> HANDLE {
        HANDLE(self.0.as_raw_handle())
    }

    fn server(name: &HSTRING) -> Option<Self> {
        unsafe {
            let create = |access| CreateNamedPipeW(name, PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED, PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS, 16, 65536, 16384, 0, access);
            #[cfg(not(test))]
            let h = create(None);
            #[cfg(test)]
            let h = tests::local_pipe(create);
            (!h.is_invalid()).then(|| Self(OwnedHandle::from_raw_handle(h.0)))
        }
    }

    fn client(name: &HSTRING) -> windows::core::Result<Self> {
        unsafe {
            let h = CreateFileW(name, (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0, FILE_SHARE_NONE, None, OPEN_EXISTING, FILE_FLAG_OVERLAPPED, None)?;
            Ok(Self(OwnedHandle::from_raw_handle(h.0)))
        }
    }

    fn connect(&self, stop: &PipeStop) -> bool {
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
    Accept(&'a PipeStop),
    Until(Instant),
}

impl Wait<'_> {
    fn signaled(&self, event: HANDLE) -> bool {
        match self {
            Self::Accept(stop) => unsafe {
                WaitForMultipleObjects(&[event, stop.raw_event()], false, INFINITE) == WAIT_OBJECT_0
            },
            Self::Until(deadline) => loop {
                let Some(left) = deadline.checked_duration_since(Instant::now()) else { return false };
                let ms = left.as_millis().clamp(1, (INFINITE - 1) as u128) as u32;
                match unsafe { WaitForSingleObject(event, ms) } {
                    WAIT_OBJECT_0 => return true,
                    WAIT_TIMEOUT => continue,
                    _ => return false,
                }
            },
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
        matches!(GetLastError(), ERROR_PIPE_BUSY | ERROR_SEM_TIMEOUT)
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
    let wide = HSTRING::from(pipe_name);
    let connect_deadline = Instant::now() + Duration::from_millis(80);
    let pipe = loop {
        match Pipe::client(&wide) {
            Ok(pipe) => break pipe,
            Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => return false,
            Err(e) if e.code() == ERROR_PIPE_BUSY.to_hresult() => {
                let ms = connect_deadline.saturating_duration_since(Instant::now()).as_millis() as u32;
                // Zero asks Windows to use the server's default timeout.
                if ms == 0 || !unsafe { WaitNamedPipeW(&wide, ms) }.as_bool() {
                    return false;
                }
            }
            Err(_) => return false,
        }
    };
    let deadline = Instant::now() + Duration::from_millis(200);
    pipe.write_line(cmd, deadline).is_some() && pipe.read_line::<ToolResponse>(deadline).is_some()
}

pub fn send_capture_message(pipe_name: &str, msg: &CaptureMessage, timeout: Duration) -> Option<CaptureMessage> {
    send_json_request(pipe_name, msg, timeout)
}

/// Runs a JSON-line Named Pipe server with per-connection worker threads so one slow
/// client cannot stall other requests. Stops when `stop` is set or `on_msg` returns `keep_running = false`.
pub fn serve_json_pipe<Req, Res, F>(pipe_name: String, stop: PipeStop, on_msg: Arc<F>)
where
    Req: DeserializeOwned + Send + 'static,
    Res: Serialize + Send + 'static,
    F: Fn(Req, u32) -> (Res, bool) + Send + Sync + 'static,
{
    let wide = HSTRING::from(pipe_name.as_str());
    while !stop.is_stopped() {
        let Some(pipe) = Pipe::server(&wide) else {
            if unsafe { WaitForSingleObject(stop.raw_event(), 60) } != WAIT_TIMEOUT {
                break;
            }
            continue;
        };
        if !pipe.connect(&stop) || stop.is_stopped() {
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
                stop.signal();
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
    use windows::Win32::Security::*;

    // A restricted test runner may create a pipe whose default ACL denies its own client writes.
    // Give just this logon session access to the temporary test endpoint.
    pub(super) fn local_pipe(create: impl FnOnce(Option<*const SECURITY_ATTRIBUTES>) -> HANDLE) -> HANDLE {
        use windows::Win32::System::SystemServices::SECURITY_DESCRIPTOR_REVISION;
        use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
        unsafe {
            let mut token = HANDLE::default();
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).unwrap();
            let token = windows::core::Owned::new(token);
            if IsTokenRestricted(*token).is_err() {
                return create(None);
            }
            let mut groups = [0usize; 32];
            GetTokenInformation(*token, TokenLogonSid, Some(groups.as_mut_ptr().cast()), size_of_val(&groups) as u32, &mut 0).unwrap();
            let logon = &*groups.as_ptr().cast::<TOKEN_GROUPS>();
            assert_eq!(logon.GroupCount, 1);
            let mut storage = [0u32; 32];
            let acl = storage.as_mut_ptr().cast::<ACL>();
            InitializeAcl(acl, size_of_val(&storage) as u32, ACL_REVISION).unwrap();
            AddAccessAllowedAce(acl, ACL_REVISION, (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0, logon.Groups[0].Sid).unwrap();
            let mut descriptor = SECURITY_DESCRIPTOR::default();
            let sd = PSECURITY_DESCRIPTOR((&raw mut descriptor).cast());
            InitializeSecurityDescriptor(sd, SECURITY_DESCRIPTOR_REVISION).unwrap();
            SetSecurityDescriptorDacl(sd, true, Some(acl), false).unwrap();
            let access = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd.0, ..Default::default() };
            create(Some(&access))
        }
    }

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
    fn missing_tool_pipe_returns_immediately() {
        let name = format!(r"\\.\pipe\smooth_ipc_test_{}_missing", std::process::id());
        let start = Instant::now();
        assert!(!try_send_tool_command_once(&name, &ToolCommand::Ping));
        let elapsed = start.elapsed();
        assert!(elapsed < Duration::from_millis(25), "elapsed {elapsed:?}");
    }

    #[test]
    fn signal_stops_idle_listener_without_poke() {
        let name = format!(r"\\.\pipe\smooth_ipc_test_{}_idle", std::process::id());
        let wide = HSTRING::from(name.as_str());
        let stop = PipeStop::new();
        let stopping = stop.clone();
        let (done, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            serve_json_pipe(name, stopping, Arc::new(|n: u32, _| (n, true)));
            done.send(()).unwrap();
        });

        // Wait for a pending accept without opening a client connection.
        let ready_by = Instant::now() + WORKER_TIMEOUT;
        while !unsafe { WaitNamedPipeW(&wide, 10) }.as_bool() {
            if Instant::now() >= ready_by {
                stop.signal();
                panic!("listener did not become ready");
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let limit = Duration::from_millis(500);
        let start = Instant::now();
        stop.signal();
        rx.recv_timeout(limit).expect("listener did not stop");
        worker.join().unwrap();
        let elapsed = start.elapsed();
        assert!(elapsed < limit, "elapsed {elapsed:?}");
    }

    #[test]
    fn stalled_server_cannot_block_request() {
        let (name, server) = test_pipe("silent_server");
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let stop = PipeStop::new();
        let stopping = stop.clone();
        let worker = std::thread::spawn(move || {
            assert!(server.connect(&stopping));
            assert_eq!(server.read_line::<u32>(Instant::now() + WORKER_TIMEOUT), Some(42));
            let _ = wait.recv_timeout(WORKER_TIMEOUT);
        });
        let start = Instant::now();
        let reply = send_json_request::<_, u32>(&name, &42, BUDGET);
        let elapsed = start.elapsed();
        stop.signal();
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
            assert!(server.connect(&PipeStop::new()));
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
        let stop = PipeStop::new();
        let server_name = name.clone();
        let stopping = stop.clone();
        let (done, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            serve_json_pipe(server_name, stopping, Arc::new(|n: u32, pid| ((n + 1, pid), false)));
            done.send(()).unwrap();
        });
        let reply = send_json_request::<_, (u32, u32)>(&name, &41, WORKER_TIMEOUT);
        assert_eq!(reply, Some((42, std::process::id())));
        assert!(stop.is_stopped());
        rx.recv_timeout(WORKER_TIMEOUT).expect("handler did not stop listener");
        worker.join().unwrap();
    }
}

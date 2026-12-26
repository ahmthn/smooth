use crate::jobs::{Link, Msg};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};

pub const LEASE_DURATION: Duration = Duration::from_secs(5);
const WATCH_POLL_MS: u32 = 150;

#[derive(Debug)]
pub struct CaptureLease {
    pub id: u64,
    pub pid: u32,
    pub deadline: Instant,
    watcher_cancel: Option<Arc<AtomicBool>>,
}

impl CaptureLease {
    pub fn set_watcher_cancel(&mut self, cancel: Option<Arc<AtomicBool>>) {
        if let Some(prev) = self.watcher_cancel.replace(cancel.unwrap_or_else(|| Arc::new(AtomicBool::new(true)))) {
            prev.store(true, Ordering::Relaxed);
        }
    }
}

impl Drop for CaptureLease {
    fn drop(&mut self) {
        if let Some(cancel) = self.watcher_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

pub fn try_begin(slot: &mut Option<CaptureLease>, id: u64, pid: u32, now: Instant) -> bool {
    if slot.as_ref().is_some_and(|lease| now < lease.deadline) {
        return false;
    }
    *slot = Some(CaptureLease { id, pid, deadline: now + LEASE_DURATION, watcher_cancel: None });
    true
}

pub fn renew(slot: &mut Option<CaptureLease>, pid: u32, id: u64, now: Instant) -> bool {
    let Some(lease) = slot else { return false };
    if lease.pid != pid || lease.id != id || now >= lease.deadline {
        return false;
    }
    lease.deadline = now + LEASE_DURATION;
    true
}

fn matches_lease(lease: &CaptureLease, pid: u32, id: u64) -> bool {
    lease.id == id && (pid == 0 || lease.pid == 0 || lease.pid == pid)
}

pub fn finish(slot: &mut Option<CaptureLease>, pid: u32, id: u64) -> bool {
    slot.take_if(|lease| matches_lease(lease, pid, id)).is_some()
}

pub fn disconnect(slot: &mut Option<CaptureLease>, pid: u32, id: u64) -> bool {
    finish(slot, pid, id)
}

pub fn expire_if_due(slot: &mut Option<CaptureLease>, now: Instant) -> bool {
    slot.take_if(|lease| now >= lease.deadline).is_some()
}

/// Watches `pid` until it exits or the returned cancel flag is set, preventing
/// thread/HANDLE accumulation across repeated captures in a long-lived Dashboard.
pub fn spawn_process_watcher(pid: u32, id: u64, link: Link) -> Option<Arc<AtomicBool>> {
    if pid == 0 {
        return None;
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_bg = cancel.clone();
    std::thread::spawn(move || {
        let mut exited = true;
        unsafe {
            if let Ok(process) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
                exited = false;
                loop {
                    if cancel_bg.load(Ordering::Relaxed) {
                        break;
                    }
                    let wait = WaitForSingleObject(process, WATCH_POLL_MS);
                    if wait == WAIT_OBJECT_0 {
                        exited = true;
                        break;
                    }
                    if wait != WAIT_TIMEOUT {
                        exited = true;
                        break;
                    }
                }
                let _ = CloseHandle(process);
            }
        }
        if exited && !cancel_bg.load(Ordering::Relaxed) {
            link.send(Msg::ToolDisconnected { id, pid });
        }
    });
    Some(cancel)
}

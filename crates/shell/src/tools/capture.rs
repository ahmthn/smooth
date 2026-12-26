use crate::jobs::{Link, Msg};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{OpenProcess, WaitForSingleObject, INFINITE, PROCESS_SYNCHRONIZE};

pub const LEASE_DURATION: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureLease {
    pub id: u64,
    pub pid: u32,
    pub deadline: Instant,
}

pub fn try_begin(slot: &mut Option<CaptureLease>, id: u64, pid: u32, now: Instant) -> bool {
    if slot.as_ref().is_some_and(|lease| now < lease.deadline) {
        return false;
    }
    *slot = Some(CaptureLease { id, pid, deadline: now + LEASE_DURATION });
    true
}

pub fn finish(slot: &mut Option<CaptureLease>, id: u64) -> bool {
    slot.take_if(|lease| lease.id == id).is_some()
}

pub fn disconnect(slot: &mut Option<CaptureLease>, id: u64) -> bool {
    finish(slot, id)
}

pub fn expire_if_due(slot: &mut Option<CaptureLease>, now: Instant) -> bool {
    slot.take_if(|lease| now >= lease.deadline).is_some()
}

pub fn spawn_process_watcher(pid: u32, id: u64, link: Link) {
    if pid == 0 {
        return;
    }
    std::thread::spawn(move || {
        // A tool that exited before OpenProcess is already disconnected.
        unsafe {
            if let Ok(process) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
                let _ = WaitForSingleObject(process, INFINITE);
                let _ = CloseHandle(process);
            }
        }
        link.send(Msg::ToolDisconnected { id });
    });
}

//! Compx mouse batteries. Only a matching vendor collection ever receives a report.
use crate::{util, Post};
pub use smooth_core::bluetooth::HidDevice;
use smooth_core::bluetooth::{DeviceKind, Transport};
use std::collections::BTreeMap;
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};
use windows::core::{Owned, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Devices::HumanInterfaceDevice::*;
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::UI::WindowsAndMessaging::*;

const ONLINE: u8 = 3;
const BATTERY: u8 = 4;
const TIMEOUT: Duration = Duration::from_millis(150);
const KEEP: Duration = Duration::from_secs(180);
type Report = [u8; 17];

fn checksum(frame: &Report) -> u8 {
    frame[..16].iter().fold(0x55u8, |sum, b| sum.wrapping_sub(*b))
}

fn request(op: u8) -> Report {
    let mut frame = [0; 17];
    frame[..2].copy_from_slice(&[8, op]);
    frame[16] = checksum(&frame);
    frame
}

fn response(bytes: &[u8], op: u8) -> Option<&Report> {
    let frame: &Report = bytes.try_into().ok()?;
    (frame[..2] == [8, op] && frame[16] == checksum(frame)).then_some(frame)
}

fn online(bytes: &[u8]) -> Option<bool> {
    match response(bytes, ONLINE)?[6] {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

fn battery(bytes: &[u8]) -> Option<(u8, bool)> {
    let frame = response(bytes, BATTERY)?;
    let percent = frame[6];
    let voltage_mv = u16::from_be_bytes([frame[8], frame[9]]);
    (percent <= 100 && (percent != 0 || voltage_mv != 0)).then_some((percent, frame[7] != 0))
}

fn reading(mut ask: impl FnMut(u8) -> Option<Report>) -> Option<(u8, bool)> {
    if !online(&ask(ONLINE)?)? {
        return None;
    }
    battery(&ask(BATTERY)?)
}

// The event, OVERLAPPED and frame must all outlive a pending operation, even after cancellation.
fn transfer(file: HANDLE, frame: &mut Report, write: bool, until: Instant) -> Option<()> {
    if Instant::now() >= until {
        return None;
    }
    unsafe {
        let event = Owned::new(CreateEventW(None, true, false, None).ok()?);
        let mut overlapped = OVERLAPPED { hEvent: *event, ..Default::default() };
        let mut n = 0;
        let op = &raw mut overlapped;
        let result = if write { WriteFile(file, Some(frame), None, Some(op)) } else { ReadFile(file, Some(frame), None, Some(op)) };
        if let Err(e) = result {
            if e.code() != ERROR_IO_PENDING.to_hresult() {
                return None;
            }
            let ms = until.saturating_duration_since(Instant::now()).as_millis() as u32;
            if WaitForSingleObject(*event, ms) != WAIT_OBJECT_0 {
                let _ = CancelIoEx(file, Some(op));
                let _ = GetOverlappedResult(file, op, &mut n, true);
                return None;
            }
        }
        GetOverlappedResult(file, op, &mut n, true).ok()?;
        (n == 17).then_some(())
    }
}

fn matching(op: u8, mut read: impl FnMut() -> Option<Report>) -> Option<Report> {
    // Up to three queued reports may belong to a previous request.
    for _ in 0..=3 {
        let frame = read()?;
        if frame[..2] == [8, op] {
            return Some(frame);
        }
    }
    None
}

fn query(file: HANDLE, op: u8) -> Option<Report> {
    let until = Instant::now() + TIMEOUT;
    transfer(file, &mut request(op), true, until)?;
    matching(op, || {
        let mut frame = [0; 17];
        transfer(file, &mut frame, false, until)?;
        Some(frame)
    })
}

fn supported(vid: u16, caps: &HIDP_CAPS) -> bool {
    vid == 0x3554 && caps.UsagePage == 0xff02 && caps.Usage == 2 && caps.InputReportByteLength == 17 && caps.OutputReportByteLength == 17
}

fn transport(pid: u16, name: &str) -> Transport {
    let name = name.to_ascii_lowercase().replace(' ', "");
    if pid == 0xfb36 || (!name.contains("2.4g") && (name.contains("wired") || name.contains("usb"))) {
        Transport::Wired
    } else {
        Transport::Wireless24
    }
}

fn inspect(id: &str, path: PCWSTR) -> Option<HidDevice> {
    unsafe {
        let file = Owned::new(CreateFileW(path, (GENERIC_READ | GENERIC_WRITE).0, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_FLAG_OVERLAPPED, None).ok()?);
        let mut info = HIDD_ATTRIBUTES { Size: size_of::<HIDD_ATTRIBUTES>() as u32, ..Default::default() };
        let mut data = PHIDP_PREPARSED_DATA::default();
        if !HidD_GetAttributes(*file, &mut info) || info.VendorID != 0x3554 || !HidD_GetPreparsedData(*file, &mut data) {
            return None;
        }
        let mut caps = HIDP_CAPS::default();
        let status = HidP_GetCaps(data, &mut caps);
        HidD_FreePreparsedData(data);
        if status != HIDP_STATUS_SUCCESS || !supported(info.VendorID, &caps) {
            return None;
        }
        let mut buf = [0u16; 126];
        let mut name = String::new();
        if HidD_GetProductString(*file, buf.as_mut_ptr().cast(), size_of_val(&buf) as u32) {
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            name = String::from_utf16_lossy(&buf[..end]).trim().to_owned();
        }
        if name.is_empty() {
            name = "Wireless Mouse".into();
        }
        let transport = transport(info.ProductID, &name);
        let sample = reading(|op| query(*file, op));
        let (battery, charging) = sample.unzip();
        Some(HidDevice { id: id.into(), name, kind: DeviceKind::Mouse, transport, connected: sample.is_some(), battery, charging })
    }
}

/// A missing sample can be a short nap. A missing interface means the receiver is gone.
struct Entry {
    device: HidDevice,
    valid_until: Instant,
    next: Instant,
}

#[derive(Default)]
struct Cache(BTreeMap<String, Entry>);

impl Cache {
    fn update(&mut self, d: HidDevice, now: Instant) {
        let entry = self.0.entry(d.id.clone()).or_insert_with(|| Entry { device: d.clone(), valid_until: now, next: now });
        let seconds = if d.battery.is_some() {
            let seconds = if d.charging == Some(true) { 30 } else { 120 };
            entry.device = d;
            entry.valid_until = now + KEEP;
            seconds
        } else {
            60
        };
        entry.next = now + Duration::from_secs(seconds);
    }

    fn visible(&self, now: Instant) -> Vec<HidDevice> {
        self.0.values().filter(|e| now < e.valid_until).map(|e| e.device.clone()).collect()
    }

    fn deadline(&self, now: Instant) -> Option<Instant> {
        self.0.values().map(|e| if e.valid_until > now { e.next.min(e.valid_until) } else { e.next }).min()
    }

    fn unplugged(&mut self, present: &[String]) {
        self.0.retain(|id, _| present.contains(id));
    }

    fn poll(&mut self, force: bool) {
        let now = Instant::now();
        if !force && self.0.values().all(|e| e.next > now) {
            return; // Only the grace period expired.
        }
        let mut present = vec![];
        unsafe {
            let guid = HidD_GetHidGuid();
            let Ok(set) = SetupDiGetClassDevsW(Some(&guid), None, None, DIGCF_PRESENT | DIGCF_DEVICEINTERFACE) else {
                for e in self.0.values_mut() {
                    e.next = now + Duration::from_secs(60);
                }
                return;
            };
            let set = Owned::new(set);
            for i in 0.. {
                let mut interface = SP_DEVICE_INTERFACE_DATA { cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32, ..Default::default() };
                if SetupDiEnumDeviceInterfaces(*set, None, &guid, i, &mut interface).is_err() {
                    break;
                }
                let mut bytes = 0;
                let _ = SetupDiGetDeviceInterfaceDetailW(*set, &interface, None, 0, Some(&mut bytes), None);
                if bytes < size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32 {
                    continue;
                }
                // DWORD alignment for the header followed by a variable length, nul-terminated UTF-16 path.
                let mut storage = vec![0u32; (bytes as usize).div_ceil(4)];
                let detail = storage.as_mut_ptr().cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
                (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
                if SetupDiGetDeviceInterfaceDetailW(*set, &interface, Some(detail), bytes, None, None).is_err() {
                    continue;
                }
                let path = PCWSTR((&raw const (*detail).DevicePath).cast());
                let Ok(id) = path.to_string() else { continue };
                let id = id.to_ascii_lowercase();
                if !id.contains("vid_3554") {
                    continue;
                }
                let known = self.0.get(&id);
                if force || known.is_none_or(|e| e.next <= now) {
                    if let Some(device) = inspect(&id, path) {
                        self.update(device, Instant::now());
                    } else if let Some(entry) = self.0.get_mut(&id) {
                        // An interface can be temporarily busy even though the receiver is still there.
                        entry.next = now + Duration::from_secs(60);
                    }
                }
                present.push(id);
            }
        }
        self.unplugged(&present);
    }
}

// Unlike drives, HID interfaces need explicit notification registration on the host window.
fn watch(host: isize) -> Option<Owned<HDEVNOTIFY>> {
    unsafe {
        let filter = DEV_BROADCAST_DEVICEINTERFACE_W {
            dbcc_size: size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>() as u32,
            dbcc_devicetype: DBT_DEVTYP_DEVICEINTERFACE.0,
            dbcc_classguid: HidD_GetHidGuid(),
            ..Default::default()
        };
        Some(Owned::new(RegisterDeviceNotificationW(HANDLE(util::hwnd(host).0), (&raw const filter).cast(), DEVICE_NOTIFY_WINDOW_HANDLE).ok()?))
    }
}

pub enum Cmd {
    SetActive(bool),
    Refresh,
}

pub fn start(host: isize, post: Post<Vec<HidDevice>>) -> Sender<Cmd> {
    let (tx, rx) = channel();
    util::thread("hid-battery", move || {
        let mut cache = Cache::default();
        let mut last = vec![];
        let mut active = false;
        let mut notifications = None;
        let mut deadline: Option<Instant> = None;
        loop {
            let cmd = match deadline {
                Some(at) => rx.recv_timeout(at.saturating_duration_since(Instant::now())),
                None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match cmd {
                Err(RecvTimeoutError::Disconnected) => break,
                Ok(Cmd::SetActive(on)) => {
                    active = on;
                    notifications = if on { watch(host) } else { None };
                }
                _ => {}
            }
            if active {
                cache.poll(cmd.is_ok());
                let now = Instant::now();
                let visible = cache.visible(now);
                if visible != last {
                    last = visible;
                    post(last.clone());
                }
                deadline = cache.deadline(now);
            } else {
                deadline = None;
            }
        }
        drop(notifications);
    });
    tx
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(op: u8, value: u8, flag: u8) -> Report {
        let mut frame = request(op);
        frame[6] = value;
        frame[7] = flag;
        frame[16] = checksum(&frame);
        frame
    }

    #[test]
    fn compx_queries_and_replies() {
        assert_eq!(request(ONLINE), [8, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x4a]);
        assert_eq!(request(BATTERY), [8, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x49]);
        assert_eq!(online(&reply(ONLINE, 1, 0)), Some(true));
        assert_eq!(online(&reply(ONLINE, 0, 0)), Some(false));
        assert_eq!(online(&reply(ONLINE, 2, 0)), None);
        assert_eq!(battery(&reply(BATTERY, 1, 0)), Some((1, false)));
        let full = reply(BATTERY, 100, 1);
        assert_eq!(full[16], 0xe4);
        assert_eq!(battery(&full), Some((100, true)));
        assert_eq!(battery(&reply(BATTERY, 80, 255)), Some((80, true)));
        for percent in [0, 101, 255] {
            assert_eq!(battery(&reply(BATTERY, percent, 1)), None);
        }
        let mut empty = reply(BATTERY, 0, 0);
        empty[8..10].copy_from_slice(&3300u16.to_be_bytes());
        empty[16] = checksum(&empty);
        assert_eq!(battery(&empty), Some((0, false)));
    }

    #[test]
    fn reject_bad_checksums_lengths_and_headers() {
        for op in [ONLINE, BATTERY] {
            let frame = reply(op, 1, 0);
            for len in 0..17 {
                assert!(response(&frame[..len], op).is_none());
            }
            assert!(response(&[frame.as_slice(), &[0]].concat(), op).is_none());
            for i in 0..17 {
                let mut bad = frame;
                bad[i] ^= 1;
                assert!(response(&bad, op).is_none());
            }
            let mut wrong = frame;
            wrong[0] = 7;
            wrong[16] = checksum(&wrong);
            assert!(response(&wrong, op).is_none());
            assert!(response(&frame, op + 1).is_none());
        }
    }

    #[test]
    fn sleeping_mouse_is_never_asked_for_charge_and_drain_is_bounded() {
        for status in [0, 1, 2] {
            let mut ops = vec![];
            let level = reading(|op| {
                ops.push(op);
                Some(if op == ONLINE { reply(op, status, 0) } else { reply(op, 58, 0) })
            });
            if status == 1 {
                assert_eq!(ops, [ONLINE, BATTERY]);
                assert_eq!(level, Some((58, false)));
            } else {
                assert_eq!(ops, [ONLINE]);
                assert_eq!(level, None);
            }
        }
        for stale in [0, 3, 4] {
            let mut frames = std::iter::repeat_n(request(ONLINE), stale).chain([request(BATTERY)]);
            assert_eq!(matching(BATTERY, || frames.next()).is_some(), stale <= 3);
            assert_eq!(frames.count(), usize::from(stale == 4));
        }
    }

    #[test]
    fn only_verified_collections_and_transport() {
        let caps = HIDP_CAPS { UsagePage: 0xff02, Usage: 2, InputReportByteLength: 17, OutputReportByteLength: 17, ..Default::default() };
        assert!(supported(0x3554, &caps));
        assert!(!supported(0x3555, &caps));
        for other in [HIDP_CAPS { UsagePage: 1, ..caps }, HIDP_CAPS { Usage: 3, ..caps }, HIDP_CAPS { InputReportByteLength: 16, ..caps }, HIDP_CAPS { OutputReportByteLength: 18, ..caps }] {
            assert!(!supported(0x3554, &other));
        }
        assert_eq!(transport(0xfb35, "USB FLOW PRO_2.4G"), Transport::Wireless24);
        assert_eq!(transport(0xfb36, "FLOW PRO"), Transport::Wired);
        assert_eq!(transport(1, "Flow_wired"), Transport::Wired);
        assert_eq!(transport(1, "Flow_usb"), Transport::Wired);
        assert_eq!(transport(1, "Wireless Mouse"), Transport::Wireless24);
    }

    #[test]
    fn naps_expire_without_extending_the_last_sample_and_unplug_parks() {
        let mut cache = Cache::default();
        let now = Instant::now();
        let at = |s| now + Duration::from_secs(s);
        let mut d = HidDevice { id: "one".into(), name: "Mouse".into(), kind: DeviceKind::Mouse, transport: Transport::Wireless24, connected: true, battery: Some(70), charging: Some(false) };
        assert_eq!(cache.deadline(now), None);
        cache.update(d.clone(), now);
        assert_eq!(cache.deadline(now), Some(at(120)));
        let mut sleeping = HidDevice { connected: false, battery: None, charging: None, ..d.clone() };
        cache.update(sleeping.clone(), at(120));
        assert_eq!(cache.deadline(at(120)), Some(at(180)));
        assert_eq!(cache.visible(at(179)), [d.clone()]);
        cache.update(sleeping.clone(), at(180));
        assert!(cache.visible(at(180)).is_empty());
        assert_eq!(cache.deadline(at(180)), Some(at(240)));
        d.charging = Some(true);
        cache.update(d.clone(), at(240));
        assert_eq!(cache.deadline(at(240)), Some(at(270)));
        sleeping.id = "two".into();
        cache.update(sleeping, at(240));
        assert_eq!(cache.visible(at(241)), [d]);
        cache.unplugged(&["two".into()]);
        assert!(cache.visible(at(242)).is_empty());
        cache.unplugged(&[]);
        assert_eq!(cache.deadline(at(242)), None);
    }
}

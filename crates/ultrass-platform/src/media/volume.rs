//! Sample only outside Ctrl gestures. Never apply an old endpoint's level
//! to a newly connected headset or update the baseline mid-gesture.
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};
use windows::Win32::Media::Audio::{
    eConsole, eRender, Endpoints::IAudioEndpointVolume, IMMDeviceEnumerator, MMDeviceEnumerator,
};
use windows::Win32::System::Com::*;
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL};

enum Cmd {
    Hold(bool, bool),
    Restore(u64),
    Reset,
}
pub(super) struct Guard(Sender<Cmd>);
impl Guard {
    pub(super) fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || unsafe {
            if RoInitialize(RO_INIT_MULTITHREADED).is_ok() {
                run(rx);
                RoUninitialize();
            }
        });
        Self(tx)
    }
    pub(super) fn hold(&self, held: bool, solo: bool) {
        let _ = self.0.send(Cmd::Hold(held, solo));
    }
    pub(super) fn restore(&self, ms: u64) {
        let _ = self.0.send(Cmd::Restore(ms));
    }
    pub(super) fn reset(&self) {
        let _ = self.0.send(Cmd::Reset);
    }
}

#[derive(Default)]
struct Endpoint {
    devices: Option<IMMDeviceEnumerator>,
    endpoint: Option<(String, IAudioEndpointVolume)>,
    baseline: Option<(f32, bool)>,
}
impl Endpoint {
    unsafe fn sample(&mut self, restore: bool) -> windows::core::Result<()> {
        if self.devices.is_none() {
            self.devices = Some(CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?);
        }
        let device = self
            .devices
            .as_ref()
            .unwrap()
            .GetDefaultAudioEndpoint(eRender, eConsole)?;
        let id = device.GetId()?;
        let name = id.to_string();
        CoTaskMemFree(Some(id.0.cast()));
        let name = name?;
        if self.endpoint.as_ref().is_none_or(|(n, _)| *n != name) {
            self.baseline = None;
            self.endpoint = Some((name, device.Activate(CLSCTX_ALL, None)?));
        }
        let volume = &self.endpoint.as_ref().unwrap().1;
        let level = volume.GetMasterVolumeLevelScalar()?;
        let mute = volume.GetMute()?.as_bool();
        if !restore {
            if GetAsyncKeyState(VK_CONTROL.0 as i32) >= 0 {
                self.baseline = Some((level, mute));
            }
        } else if let Some((saved, muted)) = self.baseline {
            if (level - saved).abs() > 0.0001 {
                volume.SetMasterVolumeLevelScalar(saved, std::ptr::null())?;
            }
            if muted != mute {
                volume.SetMute(muted, std::ptr::null())?;
            }
        }
        Ok(())
    }
}

unsafe fn run(rx: mpsc::Receiver<Cmd>) {
    let mut endpoint = Endpoint::default();
    let mut held = false;
    let mut freeze = Instant::now();
    let mut next = freeze;
    let mut restore_until: Option<Instant> = None;
    loop {
        let now = Instant::now();
        if now >= next {
            let restoring = restore_until.is_some();
            let failed =
                (restoring || (!held && now >= freeze)) && endpoint.sample(restoring).is_err();
            if failed {
                endpoint = Endpoint::default();
            }
            if restore_until.is_some_and(|until| until <= now) {
                restore_until = None;
            }
            next = match restore_until {
                Some(end) => end.min(now + Duration::from_millis(45)),
                None => now + Duration::from_millis(if failed { 1000 } else { 100 }),
            };
        }
        match rx.recv_timeout(next.saturating_duration_since(Instant::now())) {
            Ok(Cmd::Hold(down, solo)) => {
                held = down;
                if !down && solo {
                    freeze = Instant::now() + Duration::from_millis(super::DELAY + 150);
                }
            }
            Ok(Cmd::Restore(ms)) => {
                let now = Instant::now();
                restore_until = restore_until.max(Some(now + Duration::from_millis(ms)));
                next = next.min(now + Duration::from_millis(45));
            }
            Ok(Cmd::Reset) => {
                held = false;
                freeze = Instant::now();
                restore_until = None;
                next = freeze;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

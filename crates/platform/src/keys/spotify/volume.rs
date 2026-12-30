//! Sample only outside Ctrl gestures. Never apply an old endpoint's level
//! to a newly connected headset or update the baseline mid-gesture.
#![allow(non_snake_case)]
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};
use windows::core::{implement, Result, PCWSTR};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::Endpoints::{
    IAudioEndpointVolume, IAudioEndpointVolumeCallback, IAudioEndpointVolumeCallback_Impl,
};
use windows::Win32::Media::Audio::{
    eConsole, eRender, EDataFlow, ERole, IMMDeviceEnumerator, IMMNotificationClient,
    IMMNotificationClient_Impl, MMDeviceEnumerator, AUDIO_VOLUME_NOTIFICATION_DATA, DEVICE_STATE,
};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL};
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL};

enum Cmd {
    Hold(bool, bool),
    Restore(u64),
    Refresh,
    Shutdown,
}

#[implement(IAudioEndpointVolumeCallback, IMMNotificationClient)]
struct Listener(Sender<Cmd>);
impl IAudioEndpointVolumeCallback_Impl for Listener_Impl {
    fn OnNotify(&self, _: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> Result<()> {
        let _ = self.0.send(Cmd::Refresh);
        Ok(())
    }
}
impl IMMNotificationClient_Impl for Listener_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> Result<()> {
        let _ = self.0.send(Cmd::Refresh);
        Ok(())
    }
    fn OnDeviceAdded(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn OnDeviceRemoved(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, _: &PCWSTR) -> Result<()> {
        if flow == eRender && role == eConsole {
            let _ = self.0.send(Cmd::Refresh);
        }
        Ok(())
    }
    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> Result<()> {
        Ok(())
    }
}

pub(super) struct Guard(Sender<Cmd>);
impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.send(Cmd::Shutdown);
    }
}
impl Guard {
    pub(super) fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        let own = tx.clone();
        std::thread::spawn(move || unsafe {
            if RoInitialize(RO_INIT_MULTITHREADED).is_ok() {
                run(own, rx);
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
}

struct Endpoint {
    devices: Option<IMMDeviceEnumerator>,
    endpoint: Option<(String, IAudioEndpointVolume)>,
    baseline: Option<(f32, bool)>,
    on_volume: IAudioEndpointVolumeCallback,
    on_device: IMMNotificationClient,
}
impl Endpoint {
    fn new(tx: Sender<Cmd>) -> Self {
        Self {
            devices: None,
            endpoint: None,
            baseline: None,
            on_volume: Listener(tx.clone()).into(),
            on_device: Listener(tx).into(),
        }
    }

    unsafe fn cleanup(&mut self) {
        if let Some((_, vol)) = self.endpoint.take() {
            let _ = vol.UnregisterControlChangeNotify(&self.on_volume);
        }
        if let Some(dev) = self.devices.take() {
            let _ = dev.UnregisterEndpointNotificationCallback(&self.on_device);
        }
        self.baseline = None;
    }

    unsafe fn sample(&mut self, restore: bool) -> Result<()> {
        if self.devices.is_none() {
            let dev: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let _ = dev.RegisterEndpointNotificationCallback(&self.on_device);
            self.devices = Some(dev);
        }
        let device = self.devices.as_ref().unwrap().GetDefaultAudioEndpoint(eRender, eConsole)?;
        let id = device.GetId()?;
        let name = id.to_string();
        CoTaskMemFree(Some(id.0.cast()));
        let name = name?;
        if self.endpoint.as_ref().is_none_or(|(n, _)| *n != name) {
            if let Some((_, old)) = self.endpoint.take() {
                let _ = old.UnregisterControlChangeNotify(&self.on_volume);
            }
            self.baseline = None;
            let vol: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None)?;
            let _ = vol.RegisterControlChangeNotify(&self.on_volume);
            self.endpoint = Some((name, vol));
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

const MAX_RETRIES: u8 = 5;

unsafe fn run(own: Sender<Cmd>, rx: mpsc::Receiver<Cmd>) {
    let mut endpoint = Endpoint::new(own);
    let mut held = false;
    let mut freeze: Option<Instant> = None;
    let mut stale_baseline = false;
    let mut restore_until: Option<Instant> = None;
    let mut next_restore: Option<Instant> = None;
    let mut retry_at: Option<Instant> = None;
    let mut retry_count: u8 = 0;

    if endpoint.sample(false).is_err() {
        endpoint.cleanup();
        retry_count = 1;
        retry_at = Some(Instant::now() + Duration::from_secs(1));
    }

    loop {
        let can_retry = !held && freeze.is_none() && restore_until.is_none();
        let wake = [
            next_restore,
            if (stale_baseline || retry_at.is_some()) && !held { freeze } else { None },
            if can_retry { retry_at } else { None },
        ]
        .into_iter()
        .flatten()
        .min();

        let mut got_refresh = false;
        let mut shutdown = false;
        let first = match wake {
            Some(deadline) => match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(cmd) => Some(cmd),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            },
            None => match rx.recv() {
                Ok(cmd) => Some(cmd),
                Err(_) => break,
            },
        };

        let mut apply_cmd = |cmd: Cmd| {
            let now = Instant::now();
            match cmd {
                Cmd::Hold(down, solo) => {
                    held = down;
                    if !down && solo {
                        freeze = Some(now + Duration::from_millis(super::DELAY + 150));
                    } else if !down {
                        freeze = None;
                    }
                }
                Cmd::Restore(ms) => {
                    let until = now + Duration::from_millis(ms);
                    restore_until = restore_until.max(Some(until));
                    next_restore = Some(until.min(now + Duration::from_millis(45)));
                    retry_count = 0;
                }
                Cmd::Refresh => {
                    got_refresh = true;
                }
                Cmd::Shutdown => {
                    shutdown = true;
                }
            }
        };

        if let Some(cmd) = first {
            apply_cmd(cmd);
        }
        while let Ok(cmd) = rx.try_recv() {
            apply_cmd(cmd);
        }
        if shutdown {
            break;
        }

        let now = Instant::now();
        if freeze.is_some_and(|f| now >= f) {
            freeze = None;
        }

        let restoring = restore_until.is_some();
        let restore_due = next_restore.is_some_and(|t| now >= t) || (restoring && got_refresh);
        let retry_due = retry_at.is_some_and(|t| now >= t);
        let baseline_due = !restoring
            && !held
            && freeze.is_none()
            && (got_refresh || stale_baseline || retry_due);

        if retry_due && !baseline_due && !restore_due {
            retry_at = Some(now + Duration::from_secs(1));
        }

        if got_refresh && !restoring && (held || freeze.is_some()) {
            stale_baseline = true;
        }

        if restore_due || baseline_due {
            let do_restore = restore_due && restoring;
            match endpoint.sample(do_restore) {
                Ok(()) => {
                    retry_at = None;
                    retry_count = 0;
                    if !do_restore {
                        stale_baseline = false;
                    }
                }
                Err(_) => {
                    endpoint.cleanup();
                    retry_count = retry_count.saturating_add(1);
                    retry_at = if retry_count <= MAX_RETRIES {
                        Some(now + Duration::from_secs(1))
                    } else {
                        None
                    };
                }
            }
        }

        if let Some(until) = restore_until {
            if now >= until {
                restore_until = None;
                next_restore = None;
            } else if restore_due {
                next_restore = Some(until.min(now + Duration::from_millis(45)));
            }
        } else {
            next_restore = None;
        }
    }

    endpoint.cleanup();
}

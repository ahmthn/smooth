//! Keyboard volume knob and Spotify controls. All input state lives on the
//! existing keyboard thread. Audio, WinRT and file I/O never run in the hook.
use std::cell::RefCell;
use std::mem::size_of;
use std::sync::mpsc::{self, Sender};
use std::time::Instant;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Input::*;
use windows::Win32::UI::WindowsAndMessaging::*;

mod playback;
mod volume;

const DELAY: u64 = 450;
const GRACE: u64 = 220;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Next,
    Prev,
    PlayPause,
}

pub(super) const HOTKEYS: [(HOT_KEY_MODIFIERS, u16, Action); 6] = [
    (HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0), VK_RIGHT.0, Action::Next),
    (HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0), VK_LEFT.0, Action::Prev),
    (HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0), VK_SPACE.0, Action::PlayPause),
    (MOD_ALT, VK_NUMPAD6.0, Action::Next),
    (MOD_ALT, VK_NUMPAD4.0, Action::Prev),
    (MOD_ALT, VK_NUMPAD5.0, Action::PlayPause),
];

#[derive(Default)]
struct Chord {
    held: u8,
    solo: bool,
    released: Option<u64>,
    grace: u64,
    last_knob: Option<u64>,
    wheel_ready: u64,
    press_ready: u64,
    hotkey_ready: u64,
}

#[derive(Debug, PartialEq, Eq, Default)]
struct Decision {
    consume: bool,
    action: Option<Action>,
    restore_ms: u64,
}

impl Chord {
    fn key(&mut self, vk: u16, down: bool, now: u64) -> Decision {
        let bit = match VIRTUAL_KEY(vk) {
            VK_LCONTROL => 1,
            VK_RCONTROL => 2,
            _ => {
                if down {
                    self.solo = false;
                    self.released = None;
                }
                return Decision::default();
            }
        };
        if down {
            if self.held == 0 {
                self.solo = true;
                self.released = None;
            }
            self.held |= bit;
        } else if self.held & bit != 0 {
            self.held &= !bit;
            if self.held == 0 {
                self.released = self.solo.then_some(now);
                self.solo = false;
                if self.last_knob.take().is_some_and(|t| now - t < 600) {
                    self.grace = now + GRACE;
                    return Decision { restore_ms: GRACE, ..Default::default() };
                }
            }
        }
        Decision::default()
    }

    fn knob(&mut self, action: Action, ctrl: bool, now: u64) -> Decision {
        let delayed = !ctrl && action != Action::PlayPause && self.released.is_some_and(|t| now.saturating_sub(t) <= DELAY);
        if !ctrl && !delayed {
            return Decision { consume: now < self.grace, ..Default::default() };
        }
        if delayed {
            self.grace = now + GRACE;
        } else {
            self.last_knob = Some(now);
            self.grace = 0;
        }
        let (ready, cooldown) = if action == Action::PlayPause {
            self.solo = false;
            (&mut self.press_ready, 250)
        } else {
            (&mut self.wheel_ready, 350)
        };
        let fire = now >= *ready;
        if fire {
            *ready = now + cooldown;
        }
        Decision { consume: true, action: fire.then_some(action), restore_ms: if delayed { 260 } else { 90 } }
    }
}

fn parse_hid(data: &[u8], mut emit: impl FnMut(Action)) {
    let Some(h) = data.get(..8) else { return };
    let stride = u32::from_le_bytes(h[..4].try_into().unwrap()) as usize;
    let count = u32::from_le_bytes(h[4..].try_into().unwrap()) as usize;
    if !matches!(stride, 2 | 3) || count > (data.len() - 8) / stride {
        return;
    }
    for report in data[8..].chunks_exact(stride).take(count) {
        match u16::from_le_bytes([report[stride - 2], report[stride - 1]]) {
            0xe9 => emit(Action::Next),
            0xea => emit(Action::Prev),
            0xe2 => emit(Action::PlayPause),
            _ => {}
        }
    }
}

#[derive(Default)]
struct Input {
    hwnd: HWND,
    enabled: bool,
    restore_volume: bool,
    raw: bool,
    chord: Chord,
    swallowed: u8,
    actions: Option<Sender<Action>>,
    audio: Option<volume::Guard>,
}

thread_local! {
    static INPUT_STATE: RefCell<Input> = RefCell::new(Input::default());
    static START: Instant = Instant::now();
}

fn now_ms() -> u64 {
    START.with(|t| t.elapsed().as_millis() as u64)
}

impl Input {
    fn apply(&self, d: Decision) -> bool {
        if let Some(audio) = &self.audio {
            if d.restore_ms != 0 {
                audio.restore(d.restore_ms);
            }
        }
        if let (Some(action), Some(tx)) = (d.action, &self.actions) {
            let _ = tx.send(action);
        }
        d.consume
    }

    fn knob(&mut self, action: Action) -> bool {
        let now = now_ms();
        let phys_ctrl = unsafe { GetAsyncKeyState(VK_CONTROL.0 as i32) < 0 };
        // Resync stale tracked Ctrl bits if a key-up was missed (e.g., UAC/elevated window),
        // while still preserving Everest's 450 ms solo-Ctrl release tolerance.
        if !phys_ctrl && self.chord.held != 0 {
            self.chord.held = 0;
            if self.chord.solo {
                self.chord.released = Some(now);
                self.chord.solo = false;
            }
        }
        let d = self.chord.knob(action, phys_ctrl, now);
        self.apply(d)
    }

    fn update(&mut self) {
        if !self.enabled || self.hwnd.is_invalid() {
            if self.raw {
                raw_device(HWND::default(), false);
                self.raw = false;
            }
            self.chord = Chord::default();
            self.actions = None;
            self.audio = None;
            // A key-down consumed before reconfiguration still owns its matching key-up.
            return;
        }
        if !self.raw {
            self.raw = raw_device(self.hwnd, true);
        }
        if self.actions.is_none() {
            let (tx, rx) = mpsc::channel();
            playback::start(rx);
            self.actions = Some(tx);
        }
        if self.restore_volume {
            self.audio.get_or_insert_with(volume::Guard::new);
        } else {
            self.audio = None;
        }
    }
}

fn raw_device(hwnd: HWND, enable: bool) -> bool {
    let device = RAWINPUTDEVICE { usUsagePage: 12, usUsage: 1, dwFlags: if enable { RIDEV_INPUTSINK } else { RIDEV_REMOVE }, hwndTarget: hwnd };
    unsafe { RegisterRawInputDevices(&[device], size_of::<RAWINPUTDEVICE>() as u32).is_ok() }
}

/// The shell posts configuration changes to the hook thread, which owns the window.
pub fn configure(enabled: bool, restore_volume: bool) {
    INPUT_STATE.with_borrow_mut(|s| {
        s.enabled = enabled;
        s.restore_volume = restore_volume;
        s.update();
    });
}

pub fn init_window(hwnd: HWND) {
    INPUT_STATE.with_borrow_mut(|s| {
        if s.hwnd != hwnd && s.raw {
            raw_device(HWND::default(), false);
            s.raw = false;
        }
        s.hwnd = hwnd;
        s.update();
    });
}

pub fn shutdown(hwnd: HWND) {
    INPUT_STATE.with_borrow_mut(|s| {
        if s.hwnd == hwnd {
            if s.raw {
                raw_device(HWND::default(), false);
            }
            *s = Input::default();
        }
    });
}

pub fn handle_hotkey(id: i32) -> bool {
    let Some(index) = id.checked_sub(super::hotkeys::SPOTIFY_BASE) else { return false };
    let Some(&(_, _, action)) = HOTKEYS.get(index as usize) else { return false };
    INPUT_STATE.with_borrow_mut(|s| {
        let Some(tx) = &s.actions else { return false };
        let now = now_ms();
        if now >= s.chord.hotkey_ready {
            s.chord.hotkey_ready = now + 200;
            let _ = tx.send(action);
        }
        true
    })
}

/// Some consumer keyboards report the same step via injected VK_VOLUME and raw HID.
pub fn on_ll_key(vk: u32, down: bool, injected: bool) -> bool {
    INPUT_STATE.with(|cell| {
        let Ok(mut s) = cell.try_borrow_mut() else { return false };
        let (bit, action) = match VIRTUAL_KEY(vk as u16) {
            VK_VOLUME_UP => (1, Action::Next),
            VK_VOLUME_DOWN => (2, Action::Prev),
            VK_VOLUME_MUTE => (4, Action::PlayPause),
            _ => {
                if !injected && s.actions.is_some() {
                    let held = s.chord.held;
                    let d = s.chord.key(vk as u16, down, now_ms());
                    if held != s.chord.held {
                        if let Some(audio) = &s.audio {
                            audio.hold(s.chord.held != 0, s.chord.released.is_some());
                        }
                    }
                    s.apply(d);
                }
                return false;
            }
        };
        if !down {
            let consumed = s.swallowed & bit != 0;
            s.swallowed &= !bit;
            return consumed;
        }
        if s.actions.is_some() && s.knob(action) {
            s.swallowed |= bit;
        }
        s.swallowed & bit != 0
    })
}

// Volume restoration uses the audio worker's own clock, never a timer in the hook.
pub fn handle_message(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> bool {
    if msg != WM_INPUT {
        return false;
    }
    INPUT_STATE.with_borrow_mut(|s| {
        if !s.raw || s.hwnd != hwnd {
            return false;
        }
        let mut buf = [0u64; 128];
        let mut n = size_of_val(&buf) as u32;
        let header = size_of::<RAWINPUTHEADER>();
        let read = unsafe { GetRawInputData(HRAWINPUT(lparam.0 as *mut _), RID_INPUT, Some(buf.as_mut_ptr().cast()), &mut n, header as u32) } as usize;
        if read >= header + 8 && read <= size_of_val(&buf) && buf[0] as u32 == 2 {
            let data = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), read) };
            parse_hid(&data[header..], |a| {
                s.knob(a);
            });
        }
        // Foreground RIM_INPUT must reach DefWindowProcW for cleanup.
        wparam.0 & 0xff != 0
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use Action::*;

    #[test]
    fn injected_volume_uses_physical_ctrl_and_owns_release_after_disable() {
        let (tx, rx) = mpsc::channel();
        INPUT_STATE.set(Input { actions: Some(tx), ..Input::default() });
        assert!(!on_ll_key(VK_LCONTROL.0.into(), true, true));
        assert_eq!(INPUT_STATE.with_borrow(|s| s.chord.held), 0);
        assert!(!on_ll_key(VK_LCONTROL.0.into(), true, false));
        assert!(on_ll_key(VK_VOLUME_UP.0.into(), true, true));
        assert_eq!(rx.try_recv(), Ok(Next));
        configure(false, false);
        assert!(on_ll_key(VK_VOLUME_UP.0.into(), false, true));
        assert!(!on_ll_key(VK_VOLUME_UP.0.into(), false, true));
    }

    #[test]
    fn spotify_dispatch_uses_the_registered_ids_only() {
        let (tx, rx) = mpsc::channel();
        for (i, expected) in [Next, Prev, PlayPause, Next, Prev, PlayPause].into_iter().enumerate() {
            INPUT_STATE.set(Input { actions: Some(tx.clone()), ..Input::default() });
            assert!(handle_hotkey(0x6100 + i as i32));
            assert_eq!(rx.try_recv(), Ok(expected));
        }
        assert!(!handle_hotkey(0x6106));
        assert!(!handle_hotkey(0x6200));
        shutdown(HWND::default());
        assert!(!handle_hotkey(0x6100));
    }

    #[test]
    fn everest_press_release_and_combined_reports() {
        let mut events = Vec::new();
        let data = [3, 0, 0, 0, 5, 0, 0, 0, 1, 233, 0, 1, 0, 0, 1, 234, 0, 1, 226, 0, 1, 0, 0];
        for len in 0..data.len() {
            parse_hid(&data[..len], |a| events.push(a));
        }
        assert!(events.is_empty());
        parse_hid(&data, |a| events.push(a));
        parse_hid(&[2, 0, 0, 0, 1, 0, 0, 0, 234, 0], |a| events.push(a));
        assert_eq!(events, [Next, Prev, PlayPause, Prev]);
    }
    #[test]
    fn both_sides_match_delayed_reports_only_inside_450ms() {
        for k in [VK_LCONTROL, VK_RCONTROL] {
            for delay in [0, 7, 8, 9, 449, 450, 451, 2000] {
                let mut c = Chord::default();
                c.key(k.0, true, 10);
                c.key(k.0, false, 6100);
                let r = c.knob(Next, false, 6100 + delay);
                assert_eq!(r.action, (delay <= 450).then_some(Next));
                assert_eq!(r.consume, delay <= 450);
                assert_eq!(r.restore_ms, if delay <= 450 { 260 } else { 0 });
            }
        }
    }
    #[test]
    fn normal_volume_copy_and_mute_do_not_arm_track_switch() {
        let mut c = Chord::default();
        for a in [Next, Prev, PlayPause] {
            assert_eq!(c.knob(a, false, 500), Decision::default());
        }
        c.key(VK_LCONTROL.0, true, 600);
        c.key(b'C' as u16, true, 650);
        c.key(VK_LCONTROL.0, false, 690);
        assert_eq!(c.knob(Next, false, 698), Decision::default());
        c.key(VK_LCONTROL.0, true, 700);
        assert_eq!(c.knob(PlayPause, true, 722).action, Some(PlayPause));
        assert_eq!(c.key(VK_LCONTROL.0, false, 765).restore_ms, 220);
        assert_eq!(c.knob(Next, false, 776).action, None);
        assert_eq!(c.knob(Prev, false, 1000), Decision::default());
    }
    #[test]
    fn duplicate_hook_and_raw_restore_but_do_not_skip_twice() {
        let mut c = Chord::default();
        c.key(VK_RCONTROL.0, true, 1);
        assert_eq!(c.knob(Prev, true, 100).action, Some(Prev));
        let duplicate = c.knob(Prev, true, 108);
        assert!(duplicate.consume && duplicate.restore_ms > 0 && duplicate.action.is_none());
        assert_eq!(c.knob(Next, true, 449).action, None);
        assert_eq!(c.knob(Next, true, 450).action, Some(Next));
        assert_eq!(c.knob(PlayPause, true, 455).action, Some(PlayPause));
        assert_eq!(c.knob(PlayPause, true, 460).action, None);
    }
    #[test]
    fn hotkeys_match_legacy_bindings() {
        let actual = HOTKEYS.map(|(mods, vk, a)| (mods.0, vk, a));
        assert_eq!(actual, [(3, 0x27, Next), (3, 0x25, Prev), (3, 0x20, PlayPause), (1, 0x66, Next), (1, 0x64, Prev), (1, 0x65, PlayPause)]);
    }
}

//! Keyboard volume knob and Spotify controls. All input state lives on the
//! existing keyboard thread. Audio, WinRT and file I/O never run in the hook.
use std::cell::RefCell;
use std::mem::size_of;
use std::sync::mpsc::{self, Sender};
use std::time::Instant;
use windows::core::w;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Input::*;
use windows::Win32::UI::WindowsAndMessaging::*;

mod playback;
#[cfg(test)]
mod tests;
mod volume;

const DELAY: u64 = 450;
const GRACE: u64 = 220;
pub(super) const TOGGLE: u32 = WM_APP + 451;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Next,
    Prev,
    PlayPause,
}

const HOTKEYS: [(HOT_KEY_MODIFIERS, u16, Action); 6] = [
    (
        HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0),
        VK_RIGHT.0,
        Action::Next,
    ),
    (
        HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0),
        VK_LEFT.0,
        Action::Prev,
    ),
    (
        HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0),
        VK_SPACE.0,
        Action::PlayPause,
    ),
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
                    return Decision {
                        restore_ms: GRACE,
                        ..Default::default()
                    };
                }
            }
        }
        Decision::default()
    }

    fn knob(&mut self, action: Action, ctrl: bool, now: u64) -> Decision {
        let delayed = !ctrl
            && action != Action::PlayPause
            && self
                .released
                .is_some_and(|t| now.saturating_sub(t) <= DELAY);
        if !ctrl && !delayed {
            return Decision {
                consume: now < self.grace,
                ..Default::default()
            };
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
        Decision {
            consume: true,
            action: fire.then_some(action),
            restore_ms: if delayed { 260 } else { 90 },
        }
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

struct Input {
    hwnd: HWND,
    chord: Chord,
    swallowed: u8,
    start: Instant,
    actions: Sender<(Action, &'static str)>,
    audio: volume::Guard,
    raw: bool,
    active: bool,
    registered: Vec<i32>,
}

thread_local! {static INPUT_STATE: RefCell<Option<Input>>=const {RefCell::new(None)};}

impl Input {
    fn apply(&self, d: Decision, source: &'static str) -> bool {
        if d.restore_ms != 0 {
            self.audio.restore(d.restore_ms);
        }
        if let Some(a) = d.action {
            let _ = self.actions.send((a, source));
        }
        d.consume
    }
    fn knob(&mut self, a: Action, source: &'static str) -> bool {
        let ctrl = self.chord.held != 0 || unsafe { GetAsyncKeyState(VK_CONTROL.0 as i32) < 0 };
        let d = self
            .chord
            .knob(a, ctrl, self.start.elapsed().as_millis() as u64);
        self.apply(d, source)
    }
    fn set_enabled(&mut self, on: bool) {
        self.active = on;
        self.chord = Chord::default();
        self.audio.reset();
        unsafe {
            for id in self.registered.drain(..) {
                let _ = UnregisterHotKey(Some(self.hwnd), id);
            }
            if on {
                for (i, (mods, vk, _)) in HOTKEYS.iter().enumerate() {
                    if RegisterHotKey(Some(self.hwnd), i as i32 + 1, *mods, *vk as u32).is_ok() {
                        self.registered.push(i as i32 + 1);
                    }
                }
            }
        }
    }
}

fn raw_device(hwnd: HWND, enable: bool) -> bool {
    let device = RAWINPUTDEVICE {
        usUsagePage: 12,
        usUsage: 1,
        dwFlags: if enable {
            RIDEV_INPUTSINK
        } else {
            RIDEV_REMOVE
        },
        hwndTarget: hwnd,
    };
    unsafe { RegisterRawInputDevices(&[device], size_of::<RAWINPUTDEVICE>() as u32).is_ok() }
}

pub(super) fn start() {
    if std::env::var("ULTRASS_TEST_MODE").as_deref() == Ok("1") {
        return;
    }
    // The Everest consumer collection requires a hidden top-level target.
    let Ok(hwnd) = (unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("STATIC"),
            w!("UltraSS Media Input"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            None,
            None,
        )
    }) else {
        return;
    };
    let (actions, rx) = mpsc::channel();
    let mut input = Input {
        hwnd,
        chord: Chord::default(),
        swallowed: 0,
        start: Instant::now(),
        actions,
        audio: volume::Guard::new(),
        raw: raw_device(hwnd, true),
        active: false,
        registered: Vec::new(),
    };
    input.set_enabled(true);
    playback::start(rx, input.raw, input.registered.len());
    INPUT_STATE.with_borrow_mut(|s| *s = Some(input));
}

pub(super) fn stop() {
    if let Some(mut state) = INPUT_STATE.with_borrow_mut(Option::take) {
        state.set_enabled(false);
        if state.raw {
            raw_device(HWND::default(), false);
        }
        unsafe {
            let _ = DestroyWindow(state.hwnd);
        }
    }
}

pub(super) fn key(vk: u32, down: bool) -> bool {
    INPUT_STATE.with(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else {
            return false;
        };
        let Some(s) = slot.as_mut() else { return false };
        let (bit, action) = match VIRTUAL_KEY(vk as u16) {
            VK_VOLUME_UP => (1, Action::Next),
            VK_VOLUME_DOWN => (2, Action::Prev),
            VK_VOLUME_MUTE => (4, Action::PlayPause),
            _ => {
                if s.active {
                    let held = s.chord.held;
                    let d = s
                        .chord
                        .key(vk as u16, down, s.start.elapsed().as_millis() as u64);
                    if held != s.chord.held {
                        s.audio.hold(s.chord.held != 0, s.chord.released.is_some());
                    }
                    s.apply(d, "Ctrl");
                }
                return false;
            }
        };
        if !down {
            let consumed = s.swallowed & bit != 0;
            s.swallowed &= !bit;
            return consumed;
        }
        if s.active && s.knob(action, "VolumeKey") {
            s.swallowed |= bit;
            return true;
        }
        false
    })
}

pub(super) fn message(msg: &MSG) {
    if !matches!(msg.message, WM_INPUT | WM_HOTKEY | TOGGLE) {
        return;
    }
    INPUT_STATE.with_borrow_mut(|slot| {
        let Some(s) = slot.as_mut() else { return };
        if msg.message == TOGGLE {
            s.set_enabled(msg.wParam.0 != 0);
            return;
        }
        if !s.active || msg.hwnd != s.hwnd {
            return;
        }
        if msg.message == WM_HOTKEY {
            if let Some((_, _, a)) = HOTKEYS.get(msg.wParam.0.wrapping_sub(1)) {
                let now = s.start.elapsed().as_millis() as u64;
                if now >= s.chord.hotkey_ready {
                    s.chord.hotkey_ready = now + 200;
                    let _ = s.actions.send((*a, "Hotkey"));
                }
            }
            return;
        }
        let mut buf = [0u64; 128];
        let mut n = size_of_val(&buf) as u32;
        let header = size_of::<RAWINPUTHEADER>();
        let read = unsafe {
            GetRawInputData(
                HRAWINPUT(msg.lParam.0 as *mut _),
                RID_INPUT,
                Some(buf.as_mut_ptr().cast()),
                &mut n,
                header as u32,
            )
        } as usize;
        if read >= header + 8 && read <= size_of_val(&buf) && buf[0] as u32 == 2 {
            let data = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), read) };
            parse_hid(&data[header..], |a| {
                s.knob(a, "RawHID");
            });
        }
    });
}

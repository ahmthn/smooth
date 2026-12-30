//! The keyboard thread receives compiled rules on reconfiguration. No locks or
//! string parsing in the low-level hook. The settings UI can pause it directly.
use super::hotkeys::{parse_hotkey, HotkeySpec};
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use windows::Win32::UI::Input::KeyboardAndMouse::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemapRule {
    pub src: String,
    pub dst: String,
    pub enabled: bool,
}

#[derive(Clone, Copy)]
struct Rule {
    src: HotkeySpec,
    dst: HotkeySpec,
}

fn compile(enabled: bool, rules: &[RemapRule]) -> Vec<Rule> {
    let chord = |raw: &str| {
        let mut spec = parse_hotkey(raw)?;
        spec.modifiers &= !MOD_NOREPEAT.0;
        Some(spec)
    };
    rules
        .iter()
        .filter(|r| enabled && r.enabled)
        .filter_map(|r| {
            let (src, dst) = (chord(&r.src)?, chord(&r.dst)?);
            (src != dst).then_some(Rule { src, dst })
        })
        .collect()
}

const MODIFIERS: [(u32, VIRTUAL_KEY, VIRTUAL_KEY); 4] =
    [(MOD_CONTROL.0, VK_LCONTROL, VK_RCONTROL), (MOD_SHIFT.0, VK_LSHIFT, VK_RSHIFT), (MOD_ALT.0, VK_LMENU, VK_RMENU), (MOD_WIN.0, VK_LWIN, VK_RWIN)];

#[derive(Default)]
struct Held {
    mask: u32,
    sides: [[bool; 2]; 4],
}

impl Held {
    fn read(is_down: impl Fn(VIRTUAL_KEY) -> bool) -> Self {
        let mut held = Self::default();
        for (i, (flag, left, right)) in MODIFIERS.into_iter().enumerate() {
            held.sides[i] = [is_down(left), is_down(right)];
            if held.sides[i].contains(&true) {
                held.mask |= flag;
            }
        }
        held
    }
}

fn input(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    let mut flags = if up { KEYEVENTF_KEYUP } else { Default::default() };
    if matches!(vk, VK_DELETE | VK_INSERT | VK_HOME | VK_END | VK_PRIOR | VK_NEXT | VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_DIVIDE | VK_SNAPSHOT | VK_RCONTROL | VK_RMENU | VK_LWIN | VK_RWIN) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, dwFlags: flags, dwExtraInfo: crate::keys::OURS, ..Default::default() } } }
}

// Preserve ordinary key holds. When changing modifiers, emit the whole shortcut
// in one batch so synthetic Ctrl/Alt/Shift/Win never leak into the next key.
#[derive(Clone, Copy)]
enum Active {
    Key(VIRTUAL_KEY),
    Shortcut(Rule),
}

fn shortcut(rule: Rule, held: &Held, send: impl FnOnce(&[INPUT]) -> bool) -> bool {
    let mut sequence = [INPUT::default(); 18];
    let mut n = 0;
    for (i, (flag, left, right)) in MODIFIERS.into_iter().enumerate() {
        if rule.dst.modifiers & flag != 0 {
            if held.mask & flag == 0 {
                sequence[n] = input(left, false);
                n += 1;
            }
        } else if rule.src.modifiers & flag != 0 {
            for (key, down) in [left, right].into_iter().zip(held.sides[i]) {
                if down {
                    sequence[n] = input(key, true);
                    n += 1;
                }
            }
        }
    }
    let dst = VIRTUAL_KEY(rule.dst.vk as u16);
    sequence[n] = input(dst, false);
    sequence[n + 1] = input(dst, true);
    for i in 0..n {
        let key = unsafe { sequence[n - 1 - i].Anonymous.ki };
        sequence[n + 2 + i] = input(key.wVk, !key.dwFlags.contains(KEYEVENTF_KEYUP));
    }
    send(&sequence[..n * 2 + 2])
}

struct Remapper {
    rules: Vec<Rule>,
    active: [Option<Active>; 256],
}

impl Remapper {
    const fn new() -> Self {
        Self { rules: Vec::new(), active: [None; 256] }
    }

    fn step(&mut self, vk: u32, down: bool, paused: bool, held: impl FnOnce() -> Held, send: impl FnOnce(&[INPUT]) -> bool) -> bool {
        let Some(slot) = self.active.get_mut(vk as usize) else { return false };
        // The original mapping owns its release, even after pause or a rule edit.
        if !down {
            let Some(active) = slot.take() else { return false };
            if let Active::Key(key) = active {
                send(&[input(key, true)]);
            }
            return true;
        }
        if paused || self.rules.is_empty() {
            return slot.is_some();
        }
        if let Some(active) = *slot {
            match active {
                Active::Key(key) => send(&[input(key, false)]),
                Active::Shortcut(rule) => shortcut(rule, &held(), send),
            };
            return true;
        }
        let mut candidates = self.rules.iter().filter(|r| r.src.vk == vk).peekable();
        if candidates.peek().is_none() {
            return false;
        }
        let held = held();
        // A bare key retains physical modifiers, but an exact chord takes priority.
        let matches = candidates.filter(|r| r.src.modifiers == 0 || r.src.modifiers == held.mask);
        let Some(&rule) = matches.min_by_key(|r| r.src.modifiers != held.mask) else { return false };
        let key = VIRTUAL_KEY(rule.dst.vk as u16);
        if rule.src.modifiers == rule.dst.modifiers {
            if !send(&[input(key, false)]) {
                return false;
            }
            *slot = Some(Active::Key(key));
        } else {
            if !shortcut(rule, &held, send) {
                return false;
            }
            *slot = Some(Active::Shortcut(rule));
        }
        true
    }
}

thread_local! {
    static STATE: RefCell<Remapper> = const { RefCell::new(Remapper::new()) };
}
static PAUSED: AtomicBool = AtomicBool::new(false);

pub fn configure(enabled: bool, paused: bool, rules: &[RemapRule]) {
    let compiled = compile(enabled, rules);
    STATE.with_borrow_mut(|s| s.rules = compiled);
    set_paused(paused);
}

/// Releases any currently held remapped target keys before unhooking.
pub fn release_all() {
    STATE.with_borrow_mut(|s| {
        for slot in &mut s.active {
            if let Some(Active::Key(key)) = slot.take() {
                unsafe {
                    let _ = SendInput(&[input(key, true)], size_of::<INPUT>() as i32);
                }
            }
        }
    });
}

pub fn set_paused(paused: bool) {
    PAUSED.store(paused, Relaxed);
}

pub fn on_ll_key(vk: u32, down: bool, injected: bool) -> bool {
    if injected {
        return false;
    }
    STATE.with(|cell| {
        let Ok(mut state) = cell.try_borrow_mut() else { return false };
        state.step(
            vk,
            down,
            PAUSED.load(Relaxed),
            || Held::read(|key| unsafe { GetAsyncKeyState(key.0 as i32) < 0 }),
            |batch| unsafe { SendInput(batch, size_of::<INPUT>() as i32) as usize == batch.len() },
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(src: &str, dst: &str) -> RemapRule {
        RemapRule { src: src.into(), dst: dst.into(), enabled: true }
    }

    fn feed(s: &mut Remapper, key: VIRTUAL_KEY, down: bool, paused: bool, modifiers: &[VIRTUAL_KEY]) -> (bool, Vec<(VIRTUAL_KEY, bool)>) {
        let mut events = vec![];
        let consumed = s.step(
            key.0.into(),
            down,
            paused,
            || Held::read(|k| modifiers.contains(&k)),
            |batch| {
                for event in batch {
                    let k = unsafe { event.Anonymous.ki };
                    assert_eq!(k.dwExtraInfo, crate::keys::OURS);
                    if k.wVk == VK_DELETE {
                        assert!(k.dwFlags.contains(KEYEVENTF_EXTENDEDKEY));
                    }
                    events.push((k.wVk, k.dwFlags.contains(KEYEVENTF_KEYUP)));
                }
                true
            },
        );
        (consumed, events)
    }

    #[test]
    fn multiply_to_delete_owns_release_across_reconfigure() {
        let mut s = Remapper::new();
        s.rules = compile(true, &[rule("<multiply>", "<delete>")]);
        assert_eq!(feed(&mut s, VK_MULTIPLY, true, false, &[]), (true, vec![(VK_DELETE, false)]));
        s.rules.clear();
        assert_eq!(feed(&mut s, VK_MULTIPLY, false, true, &[]), (true, vec![(VK_DELETE, true)]));
        assert!(!feed(&mut s, VK_MULTIPLY, false, false, &[]).0);
    }

    #[test]
    fn disabled_paused_invalid_and_injected_pass_through() {
        let mut s = Remapper::new();
        let mut r = rule("<multiply>", "<delete>");
        s.rules = compile(false, std::slice::from_ref(&r));
        assert!(!feed(&mut s, VK_MULTIPLY, true, false, &[]).0);
        s.rules = compile(true, std::slice::from_ref(&r));
        assert!(!feed(&mut s, VK_MULTIPLY, true, true, &[]).0);
        r.enabled = false;
        assert!(compile(true, &[r, rule("bad", "a"), rule("a", "a")]).is_empty());
        assert!(!on_ll_key(VK_MULTIPLY.0.into(), true, true));
    }

    #[test]
    fn explicit_chord_wins_and_restores_physical_side() {
        let mut s = Remapper::new();
        s.rules = compile(true, &[rule("A", "B"), rule("<ctrl>+a", "<shift>+c")]);
        let (consumed, events) = feed(&mut s, VK_A, true, false, &[VK_RCONTROL]);
        assert!(consumed);
        assert_eq!(events, [(VK_RCONTROL, true), (VK_LSHIFT, false), (VK_C, false), (VK_C, true), (VK_LSHIFT, true), (VK_RCONTROL, false)]);
        assert_eq!(feed(&mut s, VK_A, false, false, &[]), (true, vec![]));
        assert_eq!(feed(&mut s, VK_A, true, false, &[]), (true, vec![(VK_B, false)]));
    }
}

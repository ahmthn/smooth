//! One registration table for the keyboard thread's hidden window.
use super::spotify;
use std::sync::Mutex;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

pub(super) const SPOTIFY_BASE: i32 = 0x6100;
const TOOL_BASE: i32 = 0x6200;
static CONFLICTS: Mutex<Vec<String>> = Mutex::new(Vec::new());

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolHotkey {
    Region,
    Fullscreen,
    ActiveWindow(isize),
    ColorPicker,
    Scroll,
    Ocr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotkeyEvent {
    Spotify(i32),
    Tool(ToolHotkey),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HotkeyBindings {
    pub spotify_enabled: bool,
    pub region: Option<String>,
    pub fullscreen: Option<String>,
    pub window: Option<String>,
    pub color: Option<String>,
    pub scroll: Option<String>,
    pub ocr: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HotkeySpec {
    pub modifiers: u32,
    pub vk: u32,
}

fn virtual_key(token: &str) -> Option<u32> {
    if let [b] = token.as_bytes() {
        if b.is_ascii_alphanumeric() {
            return Some(b.to_ascii_uppercase().into());
        }
    }
    let key = match token {
        "subtract" | "kp_subtract" | "numpad_sub" | "-" | "numpad-" => VK_SUBTRACT,
        "add" | "kp_add" | "numpad_add" => VK_ADD,
        "multiply" | "kp_multiply" | "numpad_mul" | "*" | "numpad*" => VK_MULTIPLY,
        "divide" | "kp_divide" | "numpad_div" | "/" | "numpad/" => VK_DIVIDE,
        "decimal" | "kp_decimal" => VK_DECIMAL,
        "printscreen" | "print_screen" | "print screen" | "prtsc" | "prtscr" | "prtscn" | "snapshot" => VK_SNAPSHOT,
        "scroll_lock" | "scrolllock" => VK_SCROLL,
        "pause" => VK_PAUSE,
        "insert" | "ins" => VK_INSERT,
        "delete" | "del" => VK_DELETE,
        "home" => VK_HOME,
        "end" => VK_END,
        "page_up" | "pageup" | "pgup" => VK_PRIOR,
        "page_down" | "pagedown" | "pgdn" => VK_NEXT,
        "space" => VK_SPACE,
        "tab" => VK_TAB,
        "enter" | "return" => VK_RETURN,
        "esc" | "escape" => VK_ESCAPE,
        "backspace" => VK_BACK,
        "up" => VK_UP,
        "down" => VK_DOWN,
        "left" => VK_LEFT,
        "right" => VK_RIGHT,
        _ => {
            if let Some(n) = token.strip_prefix('f') {
                let n = n.parse::<u32>().ok()?;
                return (1..=24).contains(&n).then(|| u32::from(VK_F1.0) + n - 1);
            }
            let digit = token.strip_prefix("numpad").or_else(|| token.strip_prefix("num"))?;
            let [b'0'..=b'9'] = digit.as_bytes() else { return None };
            return Some(u32::from(VK_NUMPAD0.0) + u32::from(digit.as_bytes()[0] - b'0'));
        }
    };
    Some(key.0.into())
}

/// Keep the legacy MOD_NOREPEAT bit in the parsed spec. Reject malformed chords
/// instead of registering a partial shortcut (e.g. an unmodified letter).
pub fn parse_hotkey(raw: &str) -> Option<HotkeySpec> {
    let mut modifiers = MOD_NOREPEAT.0;
    let mut vk = None;
    for part in raw.split('+') {
        let part = part.trim().to_ascii_lowercase();
        let token = match part.strip_prefix('<') {
            Some(inner) => inner.strip_suffix('>')?,
            None => part.as_str(),
        };
        let modifier = match token {
            "control" | "ctrl" => MOD_CONTROL,
            "alt" => MOD_ALT,
            "shift" => MOD_SHIFT,
            "win" | "cmd" | "super" => MOD_WIN,
            _ if vk.is_none() => {
                vk = Some(virtual_key(token)?);
                continue;
            }
            _ => return None,
        };
        if modifiers & modifier.0 != 0 {
            return None;
        }
        modifiers |= modifier.0;
    }
    Some(HotkeySpec { modifiers, vk: vk? })
}

pub fn last_conflicts() -> Vec<String> {
    CONFLICTS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

struct Binding {
    id: i32,
    spec: HotkeySpec,
    event: HotkeyEvent,
    label: String,
}

impl HotkeyBindings {
    fn plan(&self) -> (Vec<Binding>, Vec<String>) {
        let mut entries = Vec::<Binding>::new();
        let mut conflicts = Vec::new();
        let mut add = |id, spec: Option<HotkeySpec>, event, label| {
            if let Some(spec) = spec.filter(|s| !entries.iter().any(|b| b.spec == *s)) {
                entries.push(Binding { id, spec, event, label });
            } else {
                conflicts.push(label);
            }
        };
        if self.spotify_enabled {
            let names = ["Ctrl+Alt+Right", "Ctrl+Alt+Left", "Ctrl+Alt+Space", "Alt+Num6", "Alt+Num4", "Alt+Num5"];
            for (i, (mods, vk, _)) in spotify::HOTKEYS.iter().enumerate() {
                let id = SPOTIFY_BASE + i as i32;
                let spec = HotkeySpec { modifiers: mods.0 | MOD_NOREPEAT.0, vk: (*vk).into() };
                add(id, Some(spec), HotkeyEvent::Spotify(id), format!("Spotify ({})", names[i]));
            }
        }
        let tools = [
            (&self.region, ToolHotkey::Region, "Bölge"),
            (&self.fullscreen, ToolHotkey::Fullscreen, "Tam ekran"),
            (&self.window, ToolHotkey::ActiveWindow(0), "Aktif pencere"),
            (&self.color, ToolHotkey::ColorPicker, "Renk seçici"),
            (&self.scroll, ToolHotkey::Scroll, "Kaydırmalı yakalama"),
            (&self.ocr, ToolHotkey::Ocr, "OCR"),
        ];
        for (i, (raw, tool, name)) in tools.into_iter().enumerate() {
            if let Some(raw) = raw {
                add(TOOL_BASE + i as i32, parse_hotkey(raw), HotkeyEvent::Tool(tool), format!("{name} ({raw})"));
            }
        }
        (entries, conflicts)
    }
}

pub struct HotkeyManager {
    hwnd: HWND,
    registered: Vec<Binding>,
}

impl HotkeyManager {
    pub fn new(hwnd: HWND) -> Self {
        Self { hwnd, registered: Vec::new() }
    }

    pub fn apply(&mut self, bindings: &HotkeyBindings) -> Vec<String> {
        let (entries, mut conflicts) = bindings.plan();
        self.unregister_all();
        for entry in entries {
            let mods = HOT_KEY_MODIFIERS(entry.spec.modifiers) | MOD_NOREPEAT;
            if unsafe { RegisterHotKey(Some(self.hwnd), entry.id, mods, entry.spec.vk) }.is_ok() {
                self.registered.push(entry);
            } else {
                conflicts.push(entry.label);
            }
        }
        CONFLICTS.lock().unwrap_or_else(|e| e.into_inner()).clone_from(&conflicts);
        conflicts
    }

    pub fn unregister_all(&mut self) {
        for entry in self.registered.drain(..) {
            let _ = unsafe { UnregisterHotKey(Some(self.hwnd), entry.id) };
        }
    }

    pub fn dispatch(&self, id: i32) -> Option<HotkeyEvent> {
        let event = self.registered.iter().find(|b| b.id == id)?.event;
        Some(match event {
            HotkeyEvent::Tool(ToolHotkey::ActiveWindow(_)) => HotkeyEvent::Tool(ToolHotkey::ActiveWindow(unsafe { GetForegroundWindow() }.0 as isize)),
            other => other,
        })
    }
}

impl Drop for HotkeyManager {
    fn drop(&mut self) {
        self.unregister_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_hotkey_legacy_and_plain_names() {
        for (text, key) in
            [("<subtract>", VK_SUBTRACT), ("<multiply>", VK_MULTIPLY), ("<delete>", VK_DELETE), ("PrintScreen", VK_SNAPSHOT), ("<print_screen>", VK_SNAPSHOT), ("Num4", VK_NUMPAD4), ("F24", VK_F24)]
        {
            assert_eq!(parse_hotkey(text), Some(HotkeySpec { modifiers: MOD_NOREPEAT.0, vk: key.0.into() }));
        }
        let full = HotkeySpec { modifiers: MOD_CONTROL.0 | MOD_SHIFT.0 | MOD_NOREPEAT.0, vk: b'F'.into() };
        assert_eq!(parse_hotkey("<ctrl>+<shift>+f"), Some(full));
        assert_eq!(parse_hotkey(" Control + shift + F "), Some(full));
        for invalid in ["", "Ctrl", "<bad>+a", "Ctrl++A", "a+b", "F25", "Num10", "<ctrl>+Ctrl+F"] {
            assert_eq!(parse_hotkey(invalid), None);
        }
    }

    #[test]
    fn disjoint_ids_even_with_all_bindings() {
        let bindings = HotkeyBindings {
            spotify_enabled: true,
            region: Some("<subtract>".into()),
            fullscreen: Some("Ctrl+Shift+F".into()),
            window: Some("Ctrl+Shift+W".into()),
            color: Some("Ctrl+Shift+C".into()),
            scroll: Some("Ctrl+Shift+S".into()),
            ocr: Some("Ctrl+Shift+O".into()),
        };
        let (entries, conflicts) = bindings.plan();
        assert!(conflicts.is_empty());
        assert_eq!(entries.iter().map(|b| b.id).collect::<Vec<_>>(), (0x6100..0x6106).chain(0x6200..0x6206).collect::<Vec<_>>());
        assert!(entries.iter().all(|b| b.spec.modifiers & MOD_NOREPEAT.0 != 0));
    }

    #[test]
    fn bindings_report_invalid_and_duplicate_chords_without_renumbering() {
        assert!(HotkeyBindings::default().plan().0.is_empty());
        let bindings = HotkeyBindings {
            spotify_enabled: true,
            region: Some("<alt>+<num6>".into()),
            window: Some("Ctrl+invalid".into()),
            color: Some("PrintScreen".into()),
            ocr: Some("<prtsc>".into()),
            ..Default::default()
        };
        let (entries, conflicts) = bindings.plan();
        assert_eq!(conflicts.len(), 3);
        assert_eq!(entries.len(), 7);
        assert_eq!(entries[6].id, TOOL_BASE + 3);
        assert_eq!(entries[6].event, HotkeyEvent::Tool(ToolHotkey::ColorPicker));
    }
}

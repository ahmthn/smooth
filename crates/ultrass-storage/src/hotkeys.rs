//! Hotkey string normalization & Win32 RegisterHotKey parsing compatible with ekran_yakala.py.

pub const MOD_ALT: u32 = 0x0001;
pub const MOD_CONTROL: u32 = 0x0002;
pub const MOD_SHIFT: u32 = 0x0004;
pub const MOD_WIN: u32 = 0x0008;
pub const MOD_NOREPEAT: u32 = 0x4000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotkeySpec {
    pub modifiers: u32,
    pub vk: u32,
}

fn special_token_vk(tok: &str) -> Option<u32> {
    match tok {
        "<subtract>" | "<kp_subtract>" | "<numpad_sub>" => Some(0x6D), // VK_SUBTRACT
        "<add>" | "<kp_add>" | "<numpad_add>" => Some(0x6B),           // VK_ADD
        "<multiply>" | "<kp_multiply>" | "<numpad_mul>" => Some(0x6A), // VK_MULTIPLY
        "<divide>" | "<kp_divide>" | "<numpad_div>" => Some(0x6F),     // VK_DIVIDE
        "<decimal>" | "<kp_decimal>" => Some(0x6E),                    // VK_DECIMAL
        "<print_screen>" | "<prtsc>" | "<snapshot>" => Some(0x2C),     // VK_SNAPSHOT
        "<scroll_lock>" => Some(0x91),
        "<pause>" => Some(0x13),
        "<insert>" | "<ins>" => Some(0x2D),
        "<delete>" | "<del>" => Some(0x2E),
        "<home>" => Some(0x24),
        "<end>" => Some(0x23),
        "<page_up>" | "<pgup>" => Some(0x21),
        "<page_down>" | "<pgdn>" => Some(0x22),
        "<space>" => Some(0x20),
        "<tab>" => Some(0x09),
        "<enter>" | "<return>" => Some(0x0D),
        "<esc>" | "<escape>" => Some(0x1B),
        "<backspace>" => Some(0x08),
        "<up>" => Some(0x26),
        "<down>" => Some(0x28),
        "<left>" => Some(0x25),
        "<right>" => Some(0x27),
        "<f1>" => Some(0x70),
        "<f2>" => Some(0x71),
        "<f3>" => Some(0x72),
        "<f4>" => Some(0x73),
        "<f5>" => Some(0x74),
        "<f6>" => Some(0x75),
        "<f7>" => Some(0x76),
        "<f8>" => Some(0x77),
        "<f9>" => Some(0x78),
        "<f10>" => Some(0x79),
        "<f11>" => Some(0x7A),
        "<f12>" => Some(0x7B),
        "<num0>" | "<numpad0>" => Some(0x60),
        "<num1>" | "<numpad1>" => Some(0x61),
        "<num2>" | "<numpad2>" => Some(0x62),
        "<num3>" | "<numpad3>" => Some(0x63),
        "<num4>" | "<numpad4>" => Some(0x64),
        "<num5>" | "<numpad5>" => Some(0x65),
        "<num6>" | "<numpad6>" => Some(0x66),
        "<num7>" | "<numpad7>" => Some(0x67),
        "<num8>" | "<numpad8>" => Some(0x68),
        "<num9>" | "<numpad9>" => Some(0x69),
        _ => None,
    }
}

pub fn normalize_hotkey_string(raw: &str, default: &str) -> String {
    let trimmed = raw.trim().to_lowercase();
    if trimmed.is_empty() {
        return default.to_string();
    }
    let parts: Vec<String> = trimmed
        .split('+')
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .map(|p| match p {
            "ctrl" | "control" | "<control>" => "<ctrl>".to_string(),
            "shift" => "<shift>".to_string(),
            "alt" => "<alt>".to_string(),
            "win" | "cmd" | "super" => "<win>".to_string(),
            "-" | "subtract" | "numpad-" => "<subtract>".to_string(),
            "*" | "multiply" | "numpad*" => "<multiply>".to_string(),
            other => other.to_string(),
        })
        .collect();
    if parts.is_empty() {
        default.to_string()
    } else {
        parts.join("+")
    }
}

pub fn parse_win32_hotkey(hk_str: &str) -> Option<HotkeySpec> {
    let norm = normalize_hotkey_string(hk_str, "");
    if norm.is_empty() {
        return None;
    }
    let mut mods = MOD_NOREPEAT;
    let mut vk: Option<u32> = None;

    for part in norm.split('+') {
        match part {
            "<ctrl>" => mods |= MOD_CONTROL,
            "<shift>" => mods |= MOD_SHIFT,
            "<alt>" => mods |= MOD_ALT,
            "<win>" | "<cmd>" => mods |= MOD_WIN,
            tok => {
                if let Some(v) = special_token_vk(tok) {
                    vk = Some(v);
                } else if tok.len() == 1 {
                    let b = tok.as_bytes()[0].to_ascii_uppercase();
                    if b.is_ascii_alphanumeric() {
                        vk = Some(b as u32);
                    }
                } else if let Some(inner) = tok.strip_prefix('<').and_then(|s| s.strip_suffix('>')) {
                    if let Some(num) = inner.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()) {
                        if (1..=24).contains(&num) {
                            vk = Some(0x6F + num);
                        }
                    }
                }
            }
        }
    }

    vk.map(|v| HotkeySpec { modifiers: mods, vk: v })
}

pub fn format_hotkey_label(hk_str: &str) -> String {
    let norm = normalize_hotkey_string(hk_str, "");
    if norm.is_empty() {
        return "Atanmadı".to_string();
    }
    norm.split('+')
        .map(|p| match p {
            "<ctrl>" => "Ctrl".to_string(),
            "<shift>" => "Shift".to_string(),
            "<alt>" => "Alt".to_string(),
            "<win>" | "<cmd>" => "Win".to_string(),
            "<subtract>" => "Num −".to_string(),
            "<add>" => "Num +".to_string(),
            "<multiply>" => "Num ×".to_string(),
            "<divide>" => "Num ÷".to_string(),
            "<print_screen>" => "PrtSc".to_string(),
            "<delete>" => "Del".to_string(),
            "<insert>" => "Ins".to_string(),
            "<space>" => "Space".to_string(),
            "<enter>" => "Enter".to_string(),
            "<esc>" => "Esc".to_string(),
            other => other
                .trim_start_matches('<')
                .trim_end_matches('>')
                .to_uppercase(),
        })
        .collect::<Vec<_>>()
        .join(" + ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_legacy_hotkeys() {
        let sub = parse_win32_hotkey("<subtract>").unwrap();
        assert_eq!(sub.vk, 0x6D);
        assert_eq!(sub.modifiers, MOD_NOREPEAT);

        let full = parse_win32_hotkey("<ctrl>+<shift>+f").unwrap();
        assert_eq!(full.vk, b'F' as u32);
        assert_eq!(full.modifiers, MOD_NOREPEAT | MOD_CONTROL | MOD_SHIFT);

        assert_eq!(format_hotkey_label("<subtract>"), "Num −");
        assert_eq!(format_hotkey_label("<ctrl>+<shift>+f"), "Ctrl + Shift + F");
    }
}

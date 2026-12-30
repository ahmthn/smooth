//! Configuration sections for Smooth's integrated screen capture, keyboard remapping,
//! Spotify knob/hotkey controls, and screen zoomer.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyMapRule {
    pub src: String,
    pub dst: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CaptureCfg {
    pub enabled: bool,
    pub scale: String,
    pub format: String,
    pub delay_secs: u64,
    pub clipboard: bool,
    pub autosave: bool,
    pub hide_dashboard: bool,
    pub sound: bool,
    pub magnifier: bool,
    /// `"interactive"` or `"direct"`.
    pub ocr_mode: String,
    /// Empty means `<data_dir>\tools\ultrass\Kayitlar`.
    pub folder: String,
    pub hk_region_enabled: bool,
    pub hk_region: String,
    pub hk_full_enabled: bool,
    pub hk_full: String,
    pub hk_window_enabled: bool,
    pub hk_window: String,
    pub hk_color_enabled: bool,
    pub hk_color: String,
    pub hk_scroll_enabled: bool,
    pub hk_scroll: String,
    pub hk_ocr_enabled: bool,
    pub hk_ocr: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeyboardCfg {
    pub enabled: bool,
    pub mappings: Vec<KeyMapRule>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpotifyCfg {
    pub enabled: bool,
    pub restore_volume: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ZoomCfg {
    pub enabled: bool,
    pub follow_cursor: bool,
}

fn default_true() -> bool {
    true
}

impl Default for CaptureCfg {
    fn default() -> Self {
        Self {
            enabled: true,
            scale: "4x Ultra Keskin (Zoomda Bulanıklaşmaz - Önerilen)".into(),
            format: "PNG (Kayıpsız Deflate)".into(),
            delay_secs: 0,
            clipboard: true,
            autosave: false,
            hide_dashboard: true,
            sound: true,
            magnifier: false,
            ocr_mode: "interactive".into(),
            folder: String::new(),
            hk_region_enabled: true,
            hk_region: "<subtract>".into(),
            hk_full_enabled: false,
            hk_full: "<ctrl>+<shift>+f".into(),
            hk_window_enabled: false,
            hk_window: "<ctrl>+<shift>+w".into(),
            hk_color_enabled: false,
            hk_color: "<ctrl>+<shift>+c".into(),
            hk_scroll_enabled: false,
            hk_scroll: "<ctrl>+<shift>+s".into(),
            hk_ocr_enabled: false,
            hk_ocr: "<ctrl>+<shift>+o".into(),
        }
    }
}

impl Default for KeyboardCfg {
    fn default() -> Self {
        Self {
            enabled: true,
            mappings: Vec::new(),
        }
    }
}

impl Default for SpotifyCfg {
    fn default() -> Self {
        Self {
            enabled: true,
            restore_volume: true,
        }
    }
}

impl Default for ZoomCfg {
    fn default() -> Self {
        Self {
            enabled: true,
            follow_cursor: false,
        }
    }
}

impl CaptureCfg {
    pub fn repair(&mut self) {
        self.delay_secs = self.delay_secs.min(10);
        if !matches!(self.ocr_mode.as_str(), "interactive" | "direct") {
            self.ocr_mode = "interactive".into();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn tools_sections_roundtrip_in_config_toml() {
        let mut cfg = Config::default();
        cfg.capture.delay_secs = 3;
        cfg.capture.ocr_mode = "direct".into();
        cfg.capture.hk_ocr_enabled = true;
        cfg.keyboard.mappings.push(KeyMapRule {
            src: "<multiply>".into(),
            dst: "<delete>".into(),
            enabled: true,
        });
        cfg.spotify.restore_volume = false;
        cfg.zoom.follow_cursor = true;

        let text = toml::to_string_pretty(&cfg).unwrap();
        let parsed = Config::parse(&text);
        assert_eq!(parsed.capture.delay_secs, 3);
        assert_eq!(parsed.capture.ocr_mode, "direct");
        assert!(parsed.capture.hk_ocr_enabled);
        assert_eq!(parsed.keyboard.mappings.len(), 1);
        assert_eq!(parsed.keyboard.mappings[0].src, "<multiply>");
        assert!(!parsed.spotify.restore_volume);
        assert!(parsed.zoom.follow_cursor);
    }

    #[test]
    fn bad_ocr_mode_and_delay_are_repaired() {
        let cfg = Config::parse("[capture]\ndelay_secs = 99\nocr_mode = \"invalid\"\n");
        assert_eq!(cfg.capture.delay_secs, 10);
        assert_eq!(cfg.capture.ocr_mode, "interactive");
    }
}

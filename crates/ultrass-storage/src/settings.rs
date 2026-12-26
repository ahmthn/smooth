use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use thiserror::Error;

static DATA_ROOT: OnceLock<PathBuf> = OnceLock::new();

/// Sets the Smooth data directory root (called by `smooth` / `ultrass-runtime` at startup).
/// UltraSS tool files live under `<root>\tools\ultrass\`.
pub fn set_data_root(root: PathBuf) {
    let _ = DATA_ROOT.set(root);
}

pub fn data_root() -> PathBuf {
    if let Some(root) = DATA_ROOT.get() {
        return root.clone();
    }
    if let Some(home) = std::env::var_os("SMOOTH_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home);
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(local).join("Smooth");
    }
    PathBuf::from(".")
}

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("IO hatası: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON ayrıştırma hatası: {0}")]
    Json(#[from] serde_json::Error),
    #[cfg(feature = "pins-sqlite")]
    #[error("SQLite hatası: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum OcrMode {
    #[default]
    Interactive,
    Direct,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct KeyboardMapping {
    pub src: String,
    pub dst: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}
fn default_false() -> bool {
    false
}
fn default_fmt() -> String {
    "PNG (Kayıpsız Deflate)".to_string()
}
fn default_scale() -> String {
    "4x Ultra Keskin (Zoomda Bulanıklaşmaz - Önerilen)".to_string()
}
fn default_delay() -> String {
    "0 sn (Anında)".to_string()
}
fn default_mon() -> String {
    "Tüm Ekranlar".to_string()
}
fn default_hk_region() -> String {
    "<subtract>".to_string()
}
fn default_hk_full() -> String {
    "<ctrl>+<shift>+f".to_string()
}
fn default_hk_window() -> String {
    "<ctrl>+<shift>+w".to_string()
}
fn default_hk_color() -> String {
    "<ctrl>+<shift>+c".to_string()
}
fn default_hk_scroll() -> String {
    "<ctrl>+<shift>+s".to_string()
}
fn default_glass_theme() -> String {
    "Orman".to_string()
}
fn default_clipboard_size() -> String {
    "Geniş".to_string()
}
fn default_appearance() -> String {
    "dark".to_string()
}
fn default_accent_source() -> String {
    "wallpaper".to_string()
}
fn default_accent_custom() -> String {
    "#4ade80".to_string()
}
fn default_glass_strength() -> f32 {
    0.72
}

pub fn default_captures_dir() -> String {
    app_data_dir()
        .join("Kayitlar")
        .to_string_lossy()
        .into_owned()
}

pub fn app_data_dir() -> PathBuf {
    data_root().join("tools").join("ultrass")
}

pub fn settings_path() -> PathBuf {
    app_data_dir().join("ayarlar.json")
}

pub fn pins_db_path() -> PathBuf {
    app_data_dir().join("pano.sqlite3")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default = "default_fmt")]
    pub fmt: String,
    #[serde(default = "default_scale")]
    pub scale: String,
    #[serde(default = "default_delay")]
    pub delay: String,
    #[serde(default = "default_mon")]
    pub mon: String,

    #[serde(default = "default_true")]
    pub clipboard: bool,
    #[serde(default = "default_true")]
    pub clipboard_history_enabled: bool,
    #[serde(default)]
    pub ocr_mode: OcrMode,
    #[serde(default = "default_false")]
    pub autosave: bool,
    #[serde(default = "default_true")]
    pub hide: bool,
    #[serde(default = "default_true")]
    pub sound: bool,
    #[serde(default = "default_false")]
    pub auto_edit: bool,
    #[serde(default = "default_true")]
    pub flash: bool,
    #[serde(default = "default_false")]
    pub magnifier: bool,

    #[serde(default = "default_true")]
    pub shift_wheel_zoom: bool,
    #[serde(default = "default_false")]
    pub shift_wheel_zoom_follow: bool,
    #[serde(default = "default_true")]
    pub keyboard_manager_enabled: bool,

    #[serde(default = "default_true")]
    pub hk_region_enabled: bool,
    #[serde(default = "default_false")]
    pub hk_full_enabled: bool,
    #[serde(default = "default_false")]
    pub hk_window_enabled: bool,
    #[serde(default = "default_false")]
    pub hk_color_enabled: bool,
    #[serde(default = "default_false")]
    pub hk_scroll_enabled: bool,
    #[serde(default = "default_true")]
    pub clipboard_hide_pinned: bool,

    #[serde(default = "default_hk_region")]
    pub hk_region: String,
    #[serde(default = "default_hk_full")]
    pub hk_full: String,
    #[serde(default = "default_hk_window")]
    pub hk_window: String,
    #[serde(default = "default_hk_color")]
    pub hk_color: String,
    #[serde(default = "default_hk_scroll")]
    pub hk_scroll: String,

    #[serde(default)]
    pub keyboard_mappings: Vec<KeyboardMapping>,

    #[serde(default = "default_captures_dir")]
    pub folder: String,
    #[serde(default = "default_glass_theme")]
    pub glass_theme: String,
    #[serde(default = "default_clipboard_size")]
    pub clipboard_size: String,

    // Smooth-inspired theme extensions (backward-compatible)
    #[serde(default = "default_appearance")]
    pub appearance: String,
    #[serde(default = "default_accent_source")]
    pub accent_source: String,
    #[serde(default = "default_accent_custom")]
    pub accent_custom: String,
    #[serde(default = "default_glass_strength")]
    pub glass_strength: f32,
    #[serde(default = "default_true")]
    pub animations: bool,
    #[serde(default = "default_true")]
    pub auto_update_check: bool,

    /// Preserves any unknown fields from older or newer UltraSS versions.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            fmt: default_fmt(),
            scale: default_scale(),
            delay: default_delay(),
            mon: default_mon(),
            clipboard: true,
            clipboard_history_enabled: true,
            ocr_mode: OcrMode::Interactive,
            autosave: false,
            hide: true,
            sound: true,
            auto_edit: false,
            flash: true,
            magnifier: false,
            shift_wheel_zoom: true,
            shift_wheel_zoom_follow: false,
            keyboard_manager_enabled: true,
            hk_region_enabled: true,
            hk_full_enabled: false,
            hk_window_enabled: false,
            hk_color_enabled: false,
            hk_scroll_enabled: false,
            clipboard_hide_pinned: true,
            hk_region: default_hk_region(),
            hk_full: default_hk_full(),
            hk_window: default_hk_window(),
            hk_color: default_hk_color(),
            hk_scroll: default_hk_scroll(),
            keyboard_mappings: Vec::new(),
            folder: default_captures_dir(),
            glass_theme: default_glass_theme(),
            clipboard_size: default_clipboard_size(),
            appearance: default_appearance(),
            accent_source: default_accent_source(),
            accent_custom: default_accent_custom(),
            glass_strength: default_glass_strength(),
            animations: true,
            auto_update_check: true,
            extra: Map::new(),
        }
    }
}

impl Settings {
    pub fn load_default() -> Self {
        let p = settings_path();
        if p.is_file() {
            if let Ok(s) = Self::load_from(&p) {
                return s;
            }
        }
        Self::default()
    }

    pub fn load_from(path: &Path) -> Result<Self, StorageError> {
        let text = std::fs::read_to_string(path)?;
        let mut s: Settings = serde_json::from_str(&text)?;
        s.glass_strength = s.glass_strength.clamp(0.30, 0.95);
        Ok(s)
    }

    pub fn save_default(&self) -> Result<(), StorageError> {
        self.save_to(&settings_path())
    }

    pub fn save_to(&self, path: &Path) -> Result<(), StorageError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut cloned = self.clone();
        cloned.glass_strength = cloned.glass_strength.clamp(0.30, 0.95);
        let json = serde_json::to_string_pretty(&cloned)?;
        let fname = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("ayarlar.json");
        let tmp = path.with_file_name(format!("{fname}.{}.tmp", std::process::id()));
        std::fs::write(&tmp, json.as_bytes())?;
        // Safe replace on Windows without deleting existing file before replacement succeeds
        if std::fs::rename(&tmp, path).is_err() {
            let copy_res = std::fs::copy(&tmp, path);
            let _ = std::fs::remove_file(&tmp);
            copy_res?;
        }
        Ok(())
    }

    pub fn delay_seconds(&self) -> u64 {
        self.delay
            .split_whitespace()
            .next()
            .and_then(|n| n.parse::<u64>().ok())
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_legacy_ayarlar_json_and_preserves_fields() {
        let sample = r#"{
            "glass_theme": "Orman",
            "hk_region": "<subtract>",
            "clipboard_size": "Geniş",
            "keyboard_mappings": [
                { "src": "<multiply>", "dst": "<delete>", "enabled": true }
            ]
        }"#;
        let tmp_in = std::env::temp_dir().join("ultrass_test_ayarlar_in.json");
        std::fs::write(&tmp_in, sample).unwrap();
        let mut s = Settings::load_from(&tmp_in).expect("parse sample ayarlar.json");
        let _ = std::fs::remove_file(&tmp_in);
        assert_eq!(s.glass_theme, "Orman");
        assert_eq!(s.hk_region, "<subtract>");
        assert_eq!(s.clipboard_size, "Geniş");
        assert_eq!(s.keyboard_mappings.len(), 1);
        assert_eq!(s.keyboard_mappings[0].src, "<multiply>");
        assert_eq!(s.keyboard_mappings[0].dst, "<delete>");
        assert!(s.keyboard_mappings[0].enabled);

        // Unknown extra field preservation test
        s.extra
            .insert("future_custom_key".to_string(), Value::String("keep_me".to_string()));
        let tmp = std::env::temp_dir().join("ultrass_test_ayarlar_roundtrip.json");
        s.save_to(&tmp).expect("save roundtrip");
        let reloaded = Settings::load_from(&tmp).expect("reload roundtrip");
        let _ = std::fs::remove_file(&tmp);

        assert_eq!(reloaded.glass_theme, "Orman");
        assert_eq!(reloaded.hk_region, "<subtract>");
        assert_eq!(reloaded.keyboard_mappings, s.keyboard_mappings);
        assert_eq!(
            reloaded.extra.get("future_custom_key"),
            Some(&Value::String("keep_me".to_string()))
        );
    }

    #[test]
    fn clipboard_history_and_ocr_mode_defaults_and_roundtrip() {
        let mut s = Settings::default();
        assert!(s.clipboard_history_enabled);
        assert_eq!(s.ocr_mode, OcrMode::Interactive);

        s.clipboard_history_enabled = false;
        s.ocr_mode = OcrMode::Direct;

        let tmp = std::env::temp_dir().join("ultrass_test_clip_ocr_roundtrip.json");
        s.save_to(&tmp).expect("save roundtrip");
        let reloaded = Settings::load_from(&tmp).expect("reload roundtrip");
        let _ = std::fs::remove_file(&tmp);

        assert!(!reloaded.clipboard_history_enabled);
        assert_eq!(reloaded.ocr_mode, OcrMode::Direct);
    }

    #[test]
    fn auto_update_check_defaults_true_and_roundtrips() {
        let mut s = Settings::default();
        assert!(s.auto_update_check);
        s.auto_update_check = false;

        let tmp = std::env::temp_dir().join("ultrass_test_auto_update_roundtrip.json");
        s.save_to(&tmp).expect("save roundtrip");
        let reloaded = Settings::load_from(&tmp).expect("reload roundtrip");
        let _ = std::fs::remove_file(&tmp);

        assert!(!reloaded.auto_update_check);
    }
}

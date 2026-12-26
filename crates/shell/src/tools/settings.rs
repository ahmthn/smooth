//! Import legacy values once, then mirror Smooth's tool settings to the tool process.
use smooth_core::config::Config;
use smooth_core::tools_config::{CaptureCfg, KeyMapRule, KeyboardCfg, ZoomCfg};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, OnceLock};
use ultrass_platform::ipc::{tool_ui_pipe_name, try_send_tool_command_once};
use ultrass_protocol::ToolCommand;
use ultrass_storage::{KeyboardMapping, OcrMode, Settings, StorageError};

fn runtime_path(dir: &Path) -> PathBuf {
    dir.join("tools").join("ultrass").join("ayarlar.json")
}

fn default_folder(dir: &Path) -> PathBuf {
    dir.join("tools").join("ultrass").join("Kayitlar")
}

fn marker(dir: &Path) -> PathBuf {
    dir.join("tools").join("settings_migrated.v1")
}

pub fn mark_settings_migrated(data_dir: &Path) {
    if let Err(e) = fs::create_dir_all(data_dir.join("tools")).and_then(|_| fs::write(marker(data_dir), b"1\n")) {
        eprintln!("Ayar aktarımı işaretlenemedi: {e}");
    }
}

pub fn migrate_legacy_settings(cfg: &mut Config, data_dir: &Path) -> bool {
    let legacy = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()).map(|dir| PathBuf::from(dir).join("UltraSS").join("ayarlar.json"));
    migrate_from(cfg, data_dir, legacy.as_deref())
}

fn migrate_from(cfg: &mut Config, dir: &Path, legacy: Option<&Path>) -> bool {
    if marker(dir).exists() {
        return false;
    }
    // load_from fills absent keys. Retain the actual key set so a missing MVP
    // key falls through, while an explicitly stored false or empty list wins.
    let runtime = runtime_path(dir);
    let sources: Vec<_> = [Some(runtime.as_path()), legacy]
        .into_iter()
        .flatten()
        .filter_map(|path| {
            let settings = Settings::load_from(path).ok()?;
            let keys = serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(&fs::read(path).ok()?).ok()?;
            Some((settings, keys))
        })
        .collect();
    if sources.is_empty() {
        return false;
    }
    let defaults = Config::default();
    macro_rules! import {
        ($section:ident.$field:ident, $key:ident, $s:ident => $value:expr) => {
            if cfg.$section.$field == defaults.$section.$field {
                if let Some(($s, _)) = sources.iter().find(|(_, keys)| keys.contains_key(stringify!($key))) {
                    cfg.$section.$field = $value;
                }
            }
        };
        ($section:ident.$field:ident, $key:ident) => {
            import!($section.$field, $key, s => s.$key.clone());
        };
    }
    import!(capture.scale, scale);
    import!(capture.format, fmt);
    import!(capture.delay_secs, delay, s => s.delay_seconds().min(10));
    import!(capture.clipboard, clipboard);
    import!(capture.autosave, autosave);
    import!(capture.hide_dashboard, hide);
    import!(capture.sound, sound);
    import!(capture.magnifier, magnifier);
    import!(capture.ocr_mode, ocr_mode, s => match s.ocr_mode {
        OcrMode::Direct => "direct".into(),
        OcrMode::Interactive => "interactive".into(),
    });
    // Smooth represents its portable default directory as an empty string.
    import!(capture.folder, folder, s => if Path::new(&s.folder) == default_folder(dir) { String::new() } else { s.folder.clone() });
    import!(capture.hk_region, hk_region);
    import!(capture.hk_region_enabled, hk_region_enabled);
    import!(capture.hk_full, hk_full);
    import!(capture.hk_full_enabled, hk_full_enabled);
    import!(capture.hk_window, hk_window);
    import!(capture.hk_window_enabled, hk_window_enabled);
    import!(capture.hk_color, hk_color);
    import!(capture.hk_color_enabled, hk_color_enabled);
    import!(capture.hk_scroll, hk_scroll);
    import!(capture.hk_scroll_enabled, hk_scroll_enabled);
    import!(keyboard.enabled, keyboard_manager_enabled);
    import!(keyboard.mappings, keyboard_mappings, s => s.keyboard_mappings.iter().map(|m| KeyMapRule { src: m.src.clone(), dst: m.dst.clone(), enabled: m.enabled }).collect());
    import!(zoom.enabled, shift_wheel_zoom);
    import!(zoom.follow_cursor, shift_wheel_zoom_follow);
    true
}

/// Imports capture preferences saved by the UltraSS Dashboard back into Smooth's
/// `Config` without triggering an echo sync. Returns `true` only if any field changed.
pub fn import_runtime_settings(cfg: &mut Config, data_dir: &Path) -> bool {
    let Ok(s) = Settings::load_from(&runtime_path(data_dir)) else { return false };
    let before = cfg.capture.clone();
    cfg.capture.scale = s.scale.clone();
    cfg.capture.format = s.fmt.clone();
    cfg.capture.delay_secs = s.delay_seconds().min(10);
    cfg.capture.clipboard = s.clipboard;
    cfg.capture.autosave = s.autosave;
    cfg.capture.hide_dashboard = s.hide;
    cfg.capture.sound = s.sound;
    cfg.capture.magnifier = s.magnifier;
    cfg.capture.ocr_mode = match s.ocr_mode {
        OcrMode::Direct => "direct".into(),
        OcrMode::Interactive => "interactive".into(),
    };
    cfg.capture.folder = if Path::new(&s.folder) == default_folder(data_dir) { String::new() } else { s.folder };
    cfg.capture != before
}

struct Update {
    dir: PathBuf,
    capture: CaptureCfg,
    keyboard: KeyboardCfg,
    zoom: ZoomCfg,
}

impl Update {
    fn save(self) -> Result<(), StorageError> {
        let path = runtime_path(&self.dir);
        let mut settings = match Settings::load_from(&path) {
            Ok(settings) => settings,
            Err(StorageError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
            Err(e) => return Err(e), // Never overwrite an unreadable file with defaults.
        };
        let c = self.capture;
        settings.scale = c.scale;
        settings.fmt = c.format;
        settings.delay = match c.delay_secs {
            0 => "0 sn (Anında)".into(),
            n => format!("{n} sn"),
        };
        settings.clipboard = c.clipboard;
        settings.autosave = c.autosave;
        settings.hide = c.hide_dashboard;
        settings.sound = c.sound;
        settings.magnifier = c.magnifier;
        settings.ocr_mode = if c.ocr_mode == "direct" { OcrMode::Direct } else { OcrMode::Interactive };
        settings.folder = if c.folder.is_empty() { default_folder(&self.dir).to_string_lossy().into_owned() } else { c.folder };
        settings.hk_region = c.hk_region;
        settings.hk_region_enabled = c.hk_region_enabled;
        settings.hk_full = c.hk_full;
        settings.hk_full_enabled = c.hk_full_enabled;
        settings.hk_window = c.hk_window;
        settings.hk_window_enabled = c.hk_window_enabled;
        settings.hk_color = c.hk_color;
        settings.hk_color_enabled = c.hk_color_enabled;
        settings.hk_scroll = c.hk_scroll;
        settings.hk_scroll_enabled = c.hk_scroll_enabled;
        settings.keyboard_manager_enabled = self.keyboard.enabled;
        settings.keyboard_mappings = self.keyboard.mappings.into_iter().map(|m| KeyboardMapping { src: m.src, dst: m.dst, enabled: m.enabled }).collect();
        settings.shift_wheel_zoom = self.zoom.enabled;
        settings.shift_wheel_zoom_follow = self.zoom.follow_cursor;
        settings.save_to(&path)
    }
}

// Serialize read-modify-write and reloads. Concurrent save_to calls in a single
// process would use the same temporary filename and could reorder updates.
pub fn sync_runtime_settings(cfg: &Config, data_dir: &Path) {
    sync_with(cfg, data_dir, |dir| {
        ultrass_storage::set_data_root(dir);
        let _ = try_send_tool_command_once(&tool_ui_pipe_name(), &ToolCommand::ReloadSettings);
    });
}

fn sync_with(cfg: &Config, data_dir: &Path, notify: impl FnOnce(PathBuf) + Send + 'static) {
    type Job = Box<dyn FnOnce() + Send>;
    static QUEUE: OnceLock<mpsc::Sender<Job>> = OnceLock::new();
    let queue = QUEUE.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Job>();
        std::thread::spawn(move || {
            for job in rx {
                job();
            }
        });
        tx
    });
    let dir = data_dir.to_path_buf();
    let update = Update { dir: dir.clone(), capture: cfg.capture.clone(), keyboard: cfg.keyboard.clone(), zoom: cfg.zoom.clone() };
    if queue
        .send(Box::new(move || match update.save() {
            Ok(()) => notify(dir),
            Err(e) => eprintln!("Araç ayarları kaydedilemedi: {e}"),
        }))
        .is_err()
    {
        eprintln!("Araç ayarları kuyruğu kapalı.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("smooth_settings_{}_{label}_{}", std::process::id(), smooth_platform::util::now()));
        fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn precedence_is_per_field() {
        let dir = temp_dir("precedence");
        let old = dir.join("legacy.json");
        let mut cfg = Config::parse("[capture]\nscale = 'toml'\n[keyboard]\nenabled = false\n");
        assert!(!migrate_from(&mut cfg, &dir, Some(&old)));
        fs::write(
            &old,
            json!({
                "scale":"old", "fmt":"old", "sound":false, "delay":"5 sn", "ocr_mode":"direct",
                "keyboard_mappings":[{"src":"<multiply>", "dst":"<delete>","enabled":false}],
                "shift_wheel_zoom_follow":true, "hk_full_enabled":true
            })
            .to_string(),
        )
        .unwrap();
        fs::create_dir_all(dir.join("tools/ultrass")).unwrap();
        fs::write(runtime_path(&dir), json!({"scale":"mvp","fmt":"mvp","sound":true,"keyboard_manager_enabled":true}).to_string()).unwrap();
        assert!(migrate_from(&mut cfg, &dir, Some(&old)));
        assert_eq!(cfg.capture.scale, "toml");
        assert_eq!(cfg.capture.format, "mvp");
        assert!(cfg.capture.sound);
        assert_eq!(cfg.capture.delay_secs, 5);
        assert_eq!(cfg.capture.ocr_mode, "direct");
        assert!(cfg.capture.hk_full_enabled);
        assert_eq!(cfg.capture.hk_region, CaptureCfg::default().hk_region);
        assert!(!cfg.keyboard.enabled);
        assert!(!cfg.keyboard.mappings[0].enabled);
        assert!(cfg.zoom.follow_cursor);
        assert!(!marker(&dir).exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn mark_settings_migrated_is_idempotent() {
        let dir = temp_dir("marker");
        let mut cfg = Config::default();
        let old = dir.join("legacy.json");
        fs::write(&old, "{}").unwrap();
        assert!(migrate_from(&mut cfg, &dir, Some(&old)));
        mark_settings_migrated(&dir);
        mark_settings_migrated(&dir);
        fs::write(&old, r#"{"sound":false}"#).unwrap();
        assert!(!migrate_from(&mut cfg, &dir, Some(&old)));
        assert!(cfg.capture.sound);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sync_creates_portable_defaults_and_preserves_unreadable_settings() {
        let dir = temp_dir("portable");
        let path = runtime_path(&dir);
        let update = || Update { dir: dir.clone(), capture: CaptureCfg::default(), keyboard: KeyboardCfg::default(), zoom: ZoomCfg::default() };
        update().save().unwrap();
        let saved = Settings::load_from(&path).unwrap();
        assert_eq!(Path::new(&saved.folder), default_folder(&dir));
        let mut imported = Config::default();
        assert!(migrate_from(&mut imported, &dir, None));
        assert_eq!(imported.capture, CaptureCfg::default());
        fs::write(&path, b"{broken").unwrap();
        assert!(update().save().is_err());
        assert_eq!(fs::read(&path).unwrap(), b"{broken");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sync_runtime_settings_round_trip_preserves_extra() {
        let dir = temp_dir("sync");
        let path = runtime_path(&dir);
        let mut settings = Settings { flash: false, ..Settings::default() };
        settings.extra.insert("future".into(), json!({"theme":[1,2,3]}));
        settings.save_to(&path).unwrap();
        let mut cfg = Config::default();
        cfg.capture.delay_secs = 3;
        cfg.capture.ocr_mode = "direct".into();
        cfg.capture.hide_dashboard = false;
        cfg.capture.folder = "D:\\Screens".into();
        cfg.capture.hk_scroll_enabled = true;
        cfg.keyboard.mappings.push(KeyMapRule { src: "a".into(), dst: "b".into(), enabled: false });
        cfg.zoom.follow_cursor = true;
        let (tx, rx) = mpsc::channel();
        sync_with(&cfg, &dir, move |root| {
            let _ = tx.send(root);
        });
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), dir);
        let saved = Settings::load_from(&path).unwrap();
        assert_eq!(saved.extra, settings.extra);
        assert!(!saved.flash);
        let mut imported = Config::default();
        assert!(migrate_from(&mut imported, &dir, None));
        assert_eq!(imported.capture, cfg.capture);
        assert_eq!(imported.keyboard, cfg.keyboard);
        assert_eq!(imported.zoom, cfg.zoom);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn import_runtime_settings_syncs_dashboard_edits_without_loop() {
        let dir = temp_dir("import_runtime");
        let path = runtime_path(&dir);
        let mut settings = Settings::default();
        settings.clipboard = false;
        settings.autosave = true;
        settings.sound = false;
        settings.magnifier = true;
        settings.ocr_mode = OcrMode::Direct;
        settings.fmt = "BMP (Ham Piksel - Sıkıştırmasız)".into();
        settings.folder = default_folder(&dir).to_string_lossy().into_owned();
        settings.save_to(&path).unwrap();

        let mut cfg = Config::default();
        assert!(import_runtime_settings(&mut cfg, &dir));
        assert!(!cfg.capture.clipboard);
        assert!(cfg.capture.autosave);
        assert!(!cfg.capture.sound);
        assert!(cfg.capture.magnifier);
        assert_eq!(cfg.capture.ocr_mode, "direct");
        assert_eq!(cfg.capture.format, "BMP (Ham Piksel - Sıkıştırmasız)");
        assert!(cfg.capture.folder.is_empty());
        // Verify TOML persistence preserves imported settings and unrelated config.
        let toml_path = dir.join("config.toml");
        cfg.general.name = "Suleyman".into();
        cfg.save(&toml_path).unwrap();
        let reloaded = Config::parse(&fs::read_to_string(&toml_path).unwrap());
        assert_eq!(reloaded.general.name, "Suleyman");
        assert_eq!(reloaded.capture, cfg.capture);
        // Second call with identical file is a no-op (prevents echo loop).
        assert!(!import_runtime_settings(&mut cfg, &dir));
        fs::remove_dir_all(dir).unwrap();
    }
}

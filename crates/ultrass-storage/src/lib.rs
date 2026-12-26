pub mod hotkeys;
pub mod settings;

pub use hotkeys::{format_hotkey_label, normalize_hotkey_string, parse_win32_hotkey, HotkeySpec};
pub use settings::{data_root, set_data_root, KeyboardMapping, OcrMode, Settings, StorageError};

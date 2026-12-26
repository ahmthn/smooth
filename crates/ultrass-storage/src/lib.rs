pub mod hotkeys;
#[cfg(feature = "pins-sqlite")]
pub mod pins;
pub mod settings;

pub use hotkeys::{format_hotkey_label, normalize_hotkey_string, parse_win32_hotkey, HotkeySpec};
#[cfg(feature = "pins-sqlite")]
pub use pins::{delete_pin, insert_pin, load_pin_headers, read_pin_blob, PinHeader};
pub use settings::{data_root, set_data_root, KeyboardMapping, OcrMode, Settings, StorageError};

//! Windows HKCU Run registry autostart helper.

use windows::core::HSTRING;
use windows::Win32::System::Registry::*;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "UltraSS";

pub fn is_autostart_enabled() -> bool {
    unsafe {
        let subkey = HSTRING::from(RUN_KEY);
        let val = HSTRING::from(VALUE_NAME);
        let mut size = 0u32;
        RegGetValueW(
            HKEY_CURRENT_USER,
            &subkey,
            &val,
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut size),
        )
        .is_ok()
            && size > 0
    }
}

pub fn set_autostart(enable: bool) -> bool {
    unsafe {
        let subkey = HSTRING::from(RUN_KEY);
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, &subkey, Some(0), KEY_SET_VALUE, &mut hkey).is_err() {
            return false;
        }
        let val = HSTRING::from(VALUE_NAME);
        let ok = if enable {
            if let Ok(exe) = std::env::current_exe() {
                let cmd = format!("\"{}\" --tray", exe.to_string_lossy());
                let wide: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
                let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
                RegSetValueExW(hkey, &val, Some(0), REG_SZ, Some(bytes)).is_ok()
            } else {
                false
            }
        } else {
            RegDeleteValueW(hkey, &val).is_ok()
        };
        let _ = RegCloseKey(hkey);
        ok
    }
}

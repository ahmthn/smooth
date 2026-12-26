//! Subtle non-blocking shutter sound feedback.

use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::UI::WindowsAndMessaging::MB_OK;

pub fn play_shutter_sound() {
    unsafe {
        let _ = MessageBeep(MB_OK);
    }
}

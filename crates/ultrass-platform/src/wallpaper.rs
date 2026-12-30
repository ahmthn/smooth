//! Wallpaper accent extraction (IDesktopWallpaper + WIC -> Smooth accent) and Windows dark/light detection.

use smooth_shapes::color::{accent, rgb, Color};
use std::path::Path;
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::UI::Shell::{DesktopWallpaper, IDesktopWallpaper};

/// Returns true if Windows system apps theme is Dark.
pub fn system_prefers_dark() -> bool {
    unsafe {
        let mut val: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        let subkey = HSTRING::from(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
        let name = HSTRING::from("AppsUseLightTheme");
        let st = RegGetValueW(
            HKEY_CURRENT_USER,
            &subkey,
            &name,
            RRF_RT_REG_DWORD,
            None,
            Some(&mut val as *mut u32 as *mut _),
            Some(&mut size),
        );
        if st.is_ok() {
            val == 0
        } else {
            true
        }
    }
}

fn current_wallpaper_path() -> Option<String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let wp: IDesktopWallpaper = CoCreateInstance(&DesktopWallpaper, None, CLSCTX_ALL).ok()?;
        let pwstr = wp.GetWallpaper(PCWSTR::null()).ok()?;
        let path = pwstr.to_string().unwrap_or_default();
        CoTaskMemFree(Some(pwstr.0 as *const _));
        if !path.is_empty() && Path::new(&path).is_file() {
            return Some(path);
        }
        if let Some(appdata) = std::env::var_os("APPDATA") {
            let transcoded = Path::new(&appdata).join(r"Microsoft\Windows\Themes\TranscodedWallpaper");
            if transcoded.is_file() {
                return Some(transcoded.to_string_lossy().into_owned());
            }
        }
        None
    }
}

fn load_scaled_rgba_wic(path: &str, max_w: u32, max_h: u32) -> Option<Vec<u8>> {
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let hpath = HSTRING::from(path);
        let decoder = factory
            .CreateDecoderFromFilename(
                &hpath,
                None,
                windows::Win32::Foundation::GENERIC_READ,
                WICDecodeMetadataCacheOnDemand,
            )
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let (mut w, mut h) = (0u32, 0u32);
        frame.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 {
            return None;
        }
        let scale = (max_w as f64 / w as f64).min(max_h as f64 / h as f64).min(1.0);
        let tw = ((w as f64 * scale).round() as u32).max(1);
        let th = ((h as f64 * scale).round() as u32).max(1);

        let scaler = factory.CreateBitmapScaler().ok()?;
        scaler
            .Initialize(&frame, tw, th, WICBitmapInterpolationModeFant)
            .ok()?;

        let converter = factory.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &scaler,
                &GUID_WICPixelFormat32bppRGBA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;

        let stride = tw * 4;
        let mut buf = vec![0u8; (stride * th) as usize];
        converter.CopyPixels(std::ptr::null(), stride, &mut buf).ok()?;
        Some(buf)
    }
}

/// Extracts Smooth's vivid accent color from the user's Windows desktop wallpaper.
pub fn wallpaper_accent() -> Color {
    if let Some(path) = current_wallpaper_path() {
        if let Some(rgba) = load_scaled_rgba_wic(&path, 320, 180) {
            if let Some(c) = accent(&rgba) {
                return c;
            }
        }
    }
    rgb(0x4ade80) // Smooth green fallback
}

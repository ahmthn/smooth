//! Smooth-faithful theme engine: wallpaper accent, 8 Smooth presets + 4 UltraSS presets, dark/light glass.

use smooth_shapes::color::{rgb, vivid, Color, Palette};
use ultrass_platform::wallpaper::{system_prefers_dark, wallpaper_accent};
use ultrass_storage::Settings;

#[derive(Clone, Copy, Debug)]
pub struct ThemePreset {
    pub name: &'static str,
    pub hex: u32,
}

pub const PRESETS: &[ThemePreset] = &[
    // Legacy UltraSS presets
    ThemePreset { name: "Orman", hex: 0x5ccba5 },
    ThemePreset { name: "Grafit", hex: 0x99b6ae },
    ThemePreset { name: "Gece", hex: 0x8eaee6 },
    ThemePreset { name: "Kum", hex: 0xd8a875 },
    // Smooth's 8 signature presets
    ThemePreset { name: "Mavi", hex: 0x7aa2f7 },
    ThemePreset { name: "Mor", hex: 0xa78bfa },
    ThemePreset { name: "Pembe", hex: 0xf472b6 },
    ThemePreset { name: "Mercan", hex: 0xfb7185 },
    ThemePreset { name: "Turuncu", hex: 0xfb923c },
    ThemePreset { name: "Sarı", hex: 0xfacc15 },
    ThemePreset { name: "Yeşil", hex: 0x4ade80 },
    ThemePreset { name: "Turkuaz", hex: 0x2dd4bf },
];

#[derive(Clone, Debug)]
pub struct ThemeState {
    pub palette: Palette,
    pub accent: Color,
    pub wallpaper_color: Color,
    pub dark: bool,
    pub strength: f32,
}

impl ThemeState {
    pub fn from_settings(settings: &Settings) -> Self {
        let wp = wallpaper_accent();
        let mut st = Self {
            palette: Palette::new(true, wp, settings.glass_strength),
            accent: wp,
            wallpaper_color: wp,
            dark: true,
            strength: settings.glass_strength.clamp(0.30, 0.95),
        };
        st.recompute(settings);
        st
    }

    pub fn refresh_wallpaper(&mut self, settings: &Settings) {
        self.wallpaper_color = wallpaper_accent();
        self.recompute(settings);
    }

    pub fn recompute(&mut self, settings: &Settings) {
        self.dark = match settings.appearance.as_str() {
            "light" => false,
            "system" => system_prefers_dark(),
            _ => true,
        };
        self.strength = settings.glass_strength.clamp(0.30, 0.95);
        self.accent = match settings.accent_source.as_str() {
            "custom" => Color::parse(&settings.accent_custom)
                .map(vivid)
                .unwrap_or(self.wallpaper_color),
            "preset" => PRESETS
                .iter()
                .find(|p| p.name.eq_ignore_ascii_case(&settings.glass_theme))
                .map(|p| vivid(rgb(p.hex)))
                .unwrap_or(self.wallpaper_color),
            _ => self.wallpaper_color,
        };
        self.palette = Palette::new(self.dark, self.accent, self.strength);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smooth_palette_presets_and_contrast() {
        let mut s = Settings::default();
        s.accent_source = "preset".into();
        s.glass_theme = "Mavi".into();
        s.appearance = "dark".into();
        let mut st = ThemeState {
            palette: Palette::new(true, rgb(0x7aa2f7), 0.72),
            accent: rgb(0x7aa2f7),
            wallpaper_color: rgb(0x4ade80),
            dark: true,
            strength: 0.72,
        };
        st.recompute(&s);
        assert!(st.palette.dark);
        assert!(st.palette.text.contrast(st.palette.solid) >= 7.0);

        s.appearance = "light".into();
        st.recompute(&s);
        assert!(!st.palette.dark);
        assert!(st.palette.text.contrast(st.palette.solid) >= 7.0);
    }
}

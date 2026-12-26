//! Immediate-mode Smooth-styled UI primitives + hit-zone registry.

use smooth_compose::{Align, Painter, TextStyle};
use smooth_shapes::color::{Color, Palette};
use smooth_shapes::{rect, Rect};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrefToggle {
    Clipboard,
    Autosave,
    HideOnCapture,
    Sound,
    Magnifier,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HitAction {
    DragWindow,
    MinimizeToTray,
    QuitApp,
    NavTab(usize),
    ToolOcr,
    ToolFolder,
    CaptureRegion,
    CaptureFullscreen,
    CaptureWindow,
    CaptureScroll,
    ColorPicker,
    CaptureImport,
    CopyLast,
    SaveLastAs,
    OpenLastViewer,
    OcrLast,
    EditLast,
    PinLast,
    SelectScale(usize),
    SelectFormat(usize),
    SelectDelay(usize),
    CycleMonitor,
    OpenRecent(usize),
    CopyRecent(usize),
    SetAppearance(usize),   // 0=system, 1=dark, 2=light
    SetAccentSource(usize), // 0=wallpaper, 1=preset
    SelectPreset(usize),
    GlassStrengthSlider,
    TogglePref(PrefToggle),
    SetOcrMode(usize), // 0=interactive, 1=direct
    ChooseFolder,
}

#[derive(Clone, Debug)]
pub struct HitZone {
    pub rect: Rect,
    pub action: HitAction,
    pub hand_cursor: bool,
}

pub struct UiCtx<'a, 'b> {
    pub p: &'a mut Painter<'b>,
    pub c: Palette,
    pub hover: Option<(f32, f32)>,
    pub hits: &'a mut Vec<HitZone>,
}

pub fn rect_has(r: Rect, x: f32, y: f32) -> bool {
    x >= r.x && x < r.right() && y >= r.y && y < r.bottom()
}

impl<'a, 'b> UiCtx<'a, 'b> {
    pub fn is_hovered(&self, r: Rect) -> bool {
        self.hover.is_some_and(|(x, y)| rect_has(r, x, y))
    }

    pub fn add_hit(&mut self, r: Rect, action: HitAction, hand_cursor: bool) -> bool {
        let h = self.is_hovered(r);
        self.hits.push(HitZone { rect: r, action, hand_cursor });
        h
    }

    pub fn text(&self, s: &str, r: Rect, size: f32, weight: u16, color: Color) {
        self.p.text(
            s,
            r,
            TextStyle { size, weight, align: Align::Left, color, wrap: false },
        );
    }

    pub fn text_center(&self, s: &str, r: Rect, size: f32, weight: u16, color: Color) {
        self.p.text(
            s,
            r,
            TextStyle { size, weight, align: Align::Center, color, wrap: false },
        );
    }

    pub fn text_right(&self, s: &str, r: Rect, size: f32, weight: u16, color: Color) {
        self.p.text(
            s,
            r,
            TextStyle { size, weight, align: Align::Right, color, wrap: false },
        );
    }

    pub fn card(&self, r: Rect, radius: f32) {
        self.p.fill(r, radius, self.c.card);
        self.p.stroke(r, radius, 1.0, self.c.line);
    }

    pub fn sidebar_item(&mut self, r: Rect, glyph: char, label: &str, active: bool, action: HitAction, danger: bool) {
        let hovered = self.add_hit(r, action, true);
        if active {
            self.p.fill(r, 10.0, self.c.accent.alpha(if self.c.dark { 0.22 } else { 0.16 }));
            self.p.stroke(r, 10.0, 1.0, self.c.accent.alpha(0.35));
            self.p.fill(rect(r.x + 2.0, r.y + 9.0, 3.0, r.h - 18.0), 1.5, self.c.accent);
        } else if hovered {
            let bg = if danger { self.c.bad.alpha(0.18) } else { self.c.glow };
            self.p.fill(r, 10.0, bg);
        }
        let fg = if active {
            self.c.text
        } else if danger && hovered {
            self.c.bad
        } else if hovered {
            self.c.text
        } else {
            self.c.dim
        };
        let icon_col = if active { self.c.accent } else { fg };
        self.p.icon(glyph, rect(r.x + 11.0, r.y, 20.0, r.h), 15.0, icon_col);
        self.text(label, rect(r.x + 38.0, r.y, r.w - 44.0, r.h), 13.0, if active { 600 } else { 500 }, fg);
    }

    pub fn pill_button(&mut self, r: Rect, label: &str, active: bool, action: HitAction) {
        let hovered = self.add_hit(r, action, true);
        let bg = if active {
            self.c.accent
        } else if hovered {
            self.c.raised
        } else {
            self.c.track
        };
        let fg = if active { self.c.on_accent } else { self.c.text };
        self.p.fill(r, r.h / 2.0, bg);
        if !active {
            self.p.stroke(r, r.h / 2.0, 1.0, self.c.line);
        }
        self.text_center(label, r, 12.0, if active { 600 } else { 500 }, fg);
    }

    pub fn action_card(&mut self, r: Rect, glyph: char, title: &str, subtitle: &str, action: HitAction) {
        let hovered = self.add_hit(r, action, true);
        let bg = if hovered { self.c.raised } else { self.c.card };
        self.p.fill(r, 13.0, bg);
        self.p.stroke(r, 13.0, 1.0, if hovered { self.c.accent.alpha(0.45) } else { self.c.line });
        let icon_box = rect(r.x + 12.0, r.y + (r.h - 32.0) / 2.0, 32.0, 32.0);
        self.p.fill(icon_box, 9.0, self.c.accent.alpha(if self.c.dark { 0.16 } else { 0.13 }));
        self.p.icon(glyph, icon_box, 15.0, self.c.accent);
        self.text(title, rect(r.x + 54.0, r.y + 10.0, r.w - 62.0, 20.0), 13.0, 600, self.c.text);
        self.text(subtitle, rect(r.x + 54.0, r.y + 30.0, r.w - 62.0, 16.0), 11.0, 400, self.c.dim);
    }

    pub fn hero_capture_card(&mut self, r: Rect, shortcut_label: &str, action: HitAction) {
        let hovered = self.add_hit(r, action, true);
        let top = if hovered {
            self.c.accent.mix(Color::WHITE, 0.14)
        } else {
            self.c.accent
        };
        let bot = self.c.accent.mix(Color::BLACK, 0.18);
        self.p.fill_gradient(r, 16.0, &[(0.0, top), (1.0, bot)], true);
        self.p.stroke(r, 16.0, 1.0, Color::WHITE.alpha(0.28));

        let ink = self.c.on_accent;
        // Subtle decorative rings on the right
        self.p.circle(r.right() - 28.0, r.cy(), 46.0, ink.alpha(0.08));
        self.p.circle(r.right() - 28.0, r.cy(), 26.0, ink.alpha(0.10));
        self.p.icon('\u{E722}', rect(r.right() - 52.0, r.cy() - 22.0, 44.0, 44.0), 26.0, ink);

        self.p.icon('\u{F407}', rect(r.x + 18.0, r.y + 16.0, 26.0, 26.0), 22.0, ink);
        self.text("Bölge seç", rect(r.x + 18.0, r.bottom() - 58.0, r.w - 110.0, 28.0), 21.0, 700, ink);
        let pill_txt = if shortcut_label.is_empty() {
            "Sürükleyerek seç"
        } else {
            shortcut_label
        };
        let pw = (self.p.measure(pill_txt, 11.5, 600) + 18.0).min(r.w - 110.0);
        let badge = rect(r.x + 18.0, r.bottom() - 28.0, pw, 20.0);
        self.p.fill(badge, 10.0, ink.alpha(0.15));
        self.text_center(pill_txt, badge, 11.5, 600, ink);
    }

    pub fn toggle_row(&mut self, r: Rect, label: &str, checked: bool, action: HitAction) {
        let hovered = self.add_hit(r, action, true);
        if hovered {
            self.p.fill(r, 8.0, self.c.glow);
        }
        self.text(label, rect(r.x + 10.0, r.y, r.w - 64.0, r.h), 12.5, 500, self.c.text);
        let sw = rect(r.right() - 44.0, r.cy() - 10.0, 36.0, 20.0);
        let track = if checked { self.c.accent } else { self.c.track };
        self.p.fill(sw, 10.0, track);
        let kx = if checked { sw.right() - 10.0 } else { sw.x + 10.0 };
        self.p.circle(kx, sw.cy(), 7.0, if checked { self.c.on_accent } else { self.c.text.alpha(0.85) });
    }
}

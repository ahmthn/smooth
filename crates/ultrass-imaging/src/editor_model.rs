//! Full-resolution annotation editing & replay-based EditHistory (port of goruntu_duzenleme.py).
//! Stores only the source image + edit commands so undo/redo never keeps N full-res bitmaps in RAM.

use crate::BgraImage;
use std::mem::size_of;
use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditTool {
    Arrow,
    Rect,
    Freehand,
    Highlight,
    Mask,
    Mosaic,
    Text,
    Crop,
    Reset,
}

#[derive(Clone, Debug)]
pub struct Edit {
    pub tool: EditTool,
    pub points: Vec<(i32, i32)>,
    /// BGRA color
    pub color: [u8; 4],
    pub width: i32,
    pub text: String,
}

impl Edit {
    fn normalized_box(&self, max_w: i32, max_h: i32) -> Option<(i32, i32, i32, i32)> {
        if self.points.len() < 2 {
            return None;
        }
        let (x0, y0) = self.points[0];
        let (x1, y1) = self.points[1];
        let lx = x0.min(x1).clamp(0, max_w);
        let ty = y0.min(y1).clamp(0, max_h);
        let rx = (x0.max(x1) + 1).clamp(0, max_w);
        let by = (y0.max(y1) + 1).clamp(0, max_h);
        if rx > lx && by > ty {
            Some((lx, ty, rx, by))
        } else {
            None
        }
    }

    pub fn apply(&self, img: &mut BgraImage) {
        let w = img.width as i32;
        let h = img.height as i32;
        match self.tool {
            EditTool::Arrow => {
                if self.points.len() >= 2 {
                    let (x0, y0) = self.points[0];
                    let (x1, y1) = self.points[1];
                    let dx = (x1 - x0) as f64;
                    let dy = (y1 - y0) as f64;
                    let dist = dx.hypot(dy);
                    if dist < 1.0 {
                        return;
                    }
                    let ang = dy.atan2(dx);
                    let len = dist.min((self.width * 4).max(14) as f64);
                    let end_x = (x1 as f64 - len * 0.6 * ang.cos()).round() as i32;
                    let end_y = (y1 as f64 - len * 0.6 * ang.sin()).round() as i32;
                    draw_thick_line(img, x0, y0, end_x, end_y, self.width, self.color, 255);
                    let p_a = (
                        (x1 as f64 - len * (ang - 0.45).cos()).round() as i32,
                        (y1 as f64 - len * (ang - 0.45).sin()).round() as i32,
                    );
                    let p_b = (
                        (x1 as f64 - len * (ang + 0.45).cos()).round() as i32,
                        (y1 as f64 - len * (ang + 0.45).sin()).round() as i32,
                    );
                    fill_triangle(img, (x1, y1), p_a, p_b, self.color);
                }
            }
            EditTool::Rect => {
                if let Some((x0, y0, x1, y1)) = self.normalized_box(w, h) {
                    let t = self.width.max(1);
                    for i in 0..t {
                        draw_hline(img, x0, x1 - 1, y0 + i, self.color, 255);
                        draw_hline(img, x0, x1 - 1, y1 - 1 - i, self.color, 255);
                        draw_vline(img, x0 + i, y0, y1 - 1, self.color, 255);
                        draw_vline(img, x1 - 1 - i, y0, y1 - 1, self.color, 255);
                    }
                }
            }
            EditTool::Freehand => {
                for seg in self.points.windows(2) {
                    draw_thick_line(img, seg[0].0, seg[0].1, seg[1].0, seg[1].1, self.width, self.color, 255);
                }
            }
            EditTool::Highlight => {
                for seg in self.points.windows(2) {
                    draw_thick_line(img, seg[0].0, seg[0].1, seg[1].0, seg[1].1, self.width.max(14), self.color, 95);
                }
            }
            EditTool::Mask => {
                if let Some((x0, y0, x1, y1)) = self.normalized_box(w, h) {
                    for y in y0..y1 {
                        for x in x0..x1 {
                            let o = ((y as usize) * (w as usize) + (x as usize)) * 4;
                            img.data[o..o + 4].copy_from_slice(&[0, 0, 0, 255]);
                        }
                    }
                }
            }
            EditTool::Mosaic => {
                if let Some((x0, y0, x1, y1)) = self.normalized_box(w, h) {
                    let blk = self.width.max(8);
                    let mut by = y0;
                    while by < y1 {
                        let by_end = (by + blk).min(y1);
                        let mut bx = x0;
                        while bx < x1 {
                            let bx_end = (bx + blk).min(x1);
                            let mut sb = 0u64;
                            let mut sg = 0u64;
                            let mut sr = 0u64;
                            let mut n = 0u64;
                            for y in by..by_end {
                                for x in bx..bx_end {
                                    let o = ((y as usize) * (w as usize) + (x as usize)) * 4;
                                    sb += img.data[o] as u64;
                                    sg += img.data[o + 1] as u64;
                                    sr += img.data[o + 2] as u64;
                                    n += 1;
                                }
                            }
                            if n > 0 {
                                let avg = [(sb / n) as u8, (sg / n) as u8, (sr / n) as u8, 255];
                                for y in by..by_end {
                                    for x in bx..bx_end {
                                        let o = ((y as usize) * (w as usize) + (x as usize)) * 4;
                                        img.data[o..o + 4].copy_from_slice(&avg);
                                    }
                                }
                            }
                            bx += blk;
                        }
                        by += blk;
                    }
                }
            }
            EditTool::Text => {
                if let Some(&(px, py)) = self.points.first() {
                    if !self.text.is_empty() {
                        draw_gdi_text(img, px, py, &self.text, self.width.max(18), self.color);
                    }
                }
            }
            EditTool::Crop | EditTool::Reset => {}
        }
    }
}

fn blend_pixel(img: &mut BgraImage, x: i32, y: i32, bgra: [u8; 4], alpha: u8) {
    if x < 0 || y < 0 || x >= img.width as i32 || y >= img.height as i32 {
        return;
    }
    let o = ((y as usize) * (img.width as usize) + (x as usize)) * 4;
    if alpha == 255 {
        img.data[o] = bgra[0];
        img.data[o + 1] = bgra[1];
        img.data[o + 2] = bgra[2];
        img.data[o + 3] = 255;
    } else {
        let a = alpha as u32;
        let inv = 255 - a;
        img.data[o] = ((bgra[0] as u32 * a + img.data[o] as u32 * inv) / 255) as u8;
        img.data[o + 1] = ((bgra[1] as u32 * a + img.data[o + 1] as u32 * inv) / 255) as u8;
        img.data[o + 2] = ((bgra[2] as u32 * a + img.data[o + 2] as u32 * inv) / 255) as u8;
        img.data[o + 3] = 255;
    }
}

fn draw_disc(img: &mut BgraImage, cx: i32, cy: i32, r: i32, color: [u8; 4], alpha: u8) {
    let r2 = r * r;
    for dy in -r..=r {
        for dx in -r..=r {
            if dx * dx + dy * dy <= r2 {
                blend_pixel(img, cx + dx, cy + dy, color, alpha);
            }
        }
    }
}

fn draw_thick_line(img: &mut BgraImage, x0: i32, y0: i32, x1: i32, y1: i32, width: i32, color: [u8; 4], alpha: u8) {
    let r = (width / 2).max(1);
    let steps = (x1 - x0).abs().max((y1 - y0).abs()).max(1);
    for i in 0..=steps {
        let t = i as f64 / steps as f64;
        let x = (x0 as f64 + (x1 - x0) as f64 * t).round() as i32;
        let y = (y0 as f64 + (y1 - y0) as f64 * t).round() as i32;
        draw_disc(img, x, y, r, color, alpha);
    }
}

fn draw_hline(img: &mut BgraImage, x0: i32, x1: i32, y: i32, color: [u8; 4], alpha: u8) {
    for x in x0..=x1 {
        blend_pixel(img, x, y, color, alpha);
    }
}

fn draw_vline(img: &mut BgraImage, x: i32, y0: i32, y1: i32, color: [u8; 4], alpha: u8) {
    for y in y0..=y1 {
        blend_pixel(img, x, y, color, alpha);
    }
}

fn fill_triangle(img: &mut BgraImage, a: (i32, i32), b: (i32, i32), c: (i32, i32), color: [u8; 4]) {
    let min_x = a.0.min(b.0).min(c.0).max(0);
    let max_x = a.0.max(b.0).max(c.0).min(img.width as i32 - 1);
    let min_y = a.1.min(b.1).min(c.1).max(0);
    let max_y = a.1.max(b.1).max(c.1).min(img.height as i32 - 1);
    let edge = |p0: (i32, i32), p1: (i32, i32), p: (i32, i32)| -> i64 {
        (p.0 - p0.0) as i64 * (p1.1 - p0.1) as i64 - (p.1 - p0.1) as i64 * (p1.0 - p0.0) as i64
    };
    for y in min_y..=max_y {
        for x in min_x..=max_x {
            let e1 = edge(a, b, (x, y));
            let e2 = edge(b, c, (x, y));
            let e3 = edge(c, a, (x, y));
            if (e1 >= 0 && e2 >= 0 && e3 >= 0) || (e1 <= 0 && e2 <= 0 && e3 <= 0) {
                blend_pixel(img, x, y, color, 255);
            }
        }
    }
}

fn draw_gdi_text(img: &mut BgraImage, x: i32, y: i32, text: &str, font_px: i32, bgra: [u8; 4]) {
    unsafe {
        let w = img.width as i32;
        let h = img.height as i32;
        let screen_dc = GetDC(None);
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        if let Ok(bmp) = CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            if !bits.is_null() {
                std::ptr::copy_nonoverlapping(img.data.as_ptr(), bits as *mut u8, img.data.len());
                let old_bmp = SelectObject(mem_dc, HGDIOBJ(bmp.0));
                let mut face = [0u16; 32];
                for (i, u) in "Segoe UI".encode_utf16().enumerate() {
                    face[i] = u;
                }
                let lf = LOGFONTW {
                    lfHeight: -font_px,
                    lfWeight: FW_BOLD.0 as i32,
                    lfFaceName: face,
                    ..Default::default()
                };
                let font = CreateFontIndirectW(&lf);
                let old_font = SelectObject(mem_dc, HGDIOBJ(font.0));
                SetBkMode(mem_dc, TRANSPARENT);
                let mut wide: Vec<u16> = text.encode_utf16().collect();
                let shadow = if bgra[0] == 0 && bgra[1] == 0 && bgra[2] == 0 {
                    COLORREF(0x00FFFFFF)
                } else {
                    COLORREF(0x00000000)
                };
                SetTextColor(mem_dc, shadow);
                for &(dx, dy) in &[(-1, -1), (1, -1), (-1, 1), (1, 1)] {
                    let mut rc = RECT { left: x + dx, top: y + dy, right: w, bottom: h };
                    DrawTextW(mem_dc, &mut wide, &mut rc, DT_LEFT | DT_TOP | DT_NOPREFIX);
                }
                let fg = COLORREF((bgra[2] as u32) | ((bgra[1] as u32) << 8) | ((bgra[0] as u32) << 16));
                SetTextColor(mem_dc, fg);
                let mut rc = RECT { left: x, top: y, right: w, bottom: h };
                DrawTextW(mem_dc, &mut wide, &mut rc, DT_LEFT | DT_TOP | DT_NOPREFIX);

                std::ptr::copy_nonoverlapping(bits as *const u8, img.data.as_mut_ptr(), img.data.len());
                for px in img.data.chunks_exact_mut(4) {
                    px[3] = 255;
                }
                SelectObject(mem_dc, old_font);
                let _ = DeleteObject(HGDIOBJ(font.0));
                SelectObject(mem_dc, old_bmp);
            }
            let _ = DeleteObject(HGDIOBJ(bmp.0));
        }
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);
    }
}

pub struct EditHistory {
    pub source: BgraImage,
    pub image: BgraImage,
    pub done: Vec<Edit>,
    pub undone: Vec<Edit>,
}

impl EditHistory {
    pub fn new(source: BgraImage) -> Self {
        let image = source.clone();
        Self {
            source,
            image,
            done: Vec::new(),
            undone: Vec::new(),
        }
    }

    fn apply_one(&mut self, edit: &Edit) {
        match edit.tool {
            EditTool::Reset => {
                self.image = self.source.clone();
            }
            EditTool::Crop => {
                if let Some((x0, y0, x1, y1)) =
                    edit.normalized_box(self.image.width as i32, self.image.height as i32)
                {
                    if let Ok(c) = self.image.crop(x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32) {
                        self.image = c;
                    }
                }
            }
            _ => edit.apply(&mut self.image),
        }
    }

    pub fn commit(&mut self, edit: Edit) {
        self.apply_one(&edit);
        self.done.push(edit);
        self.undone.clear();
    }

    pub fn undo(&mut self) -> bool {
        let Some(last) = self.done.pop() else {
            return false;
        };
        self.undone.push(last);
        self.image = self.source.clone();
        let start = self
            .done
            .iter()
            .rposition(|e| e.tool == EditTool::Reset)
            .map(|i| i + 1)
            .unwrap_or(0);
        let replay: Vec<Edit> = self.done[start..].to_vec();
        for e in &replay {
            self.apply_one(e);
        }
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(edit) = self.undone.pop() else {
            return false;
        };
        self.apply_one(&edit);
        self.done.push(edit);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_history_commit_undo_redo_crop_reset() {
        let src = BgraImage::new_solid(120, 80, 255, 255, 255, 255);
        let mut hist = EditHistory::new(src.clone());

        hist.commit(Edit {
            tool: EditTool::Rect,
            points: vec![(10, 10), (50, 40)],
            color: [0, 0, 255, 255],
            width: 3,
            text: String::new(),
        });
        assert_ne!(hist.image.data, src.data);

        hist.commit(Edit {
            tool: EditTool::Crop,
            points: vec![(10, 10), (69, 49)],
            color: [0, 0, 0, 255],
            width: 1,
            text: String::new(),
        });
        assert_eq!(hist.image.width, 60);
        assert_eq!(hist.image.height, 40);

        assert!(hist.undo());
        assert_eq!(hist.image.width, 120);
        assert_eq!(hist.image.height, 80);

        assert!(hist.redo());
        assert_eq!(hist.image.width, 60);

        hist.commit(Edit {
            tool: EditTool::Reset,
            points: vec![],
            color: [0, 0, 0, 255],
            width: 1,
            text: String::new(),
        });
        assert_eq!(hist.image.width, 120);
        assert_eq!(hist.image.data, src.data);
    }
}

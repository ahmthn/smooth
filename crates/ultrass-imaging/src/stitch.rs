//! Pure-Rust scrolling capture stitcher porting `_ScrollStitcher` from `ekran_ekstralar.py`
//! using 1D vertical normalized cross-correlation (TM_CCOEFF_NORMED) — zero OpenCV!

use crate::capture::capture_rect;
use crate::{BgraImage, ImagingError};
use std::thread;
use std::time::Duration;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_WHEEL, MOUSEINPUT,
    VK_ESCAPE, VK_RBUTTON,
};
use windows::Win32::UI::WindowsAndMessaging::SetCursorPos;

pub struct ScrollStitcher {
    width: usize,
    height: usize,
    too_small: bool,
    seam_y: usize,
    header_guard: usize,
    x0: usize,
    x1: usize,
    tpl_h: usize,
    strips: Vec<Vec<u8>>, // each strip is N rows of width*4 BGRA bytes
    last_valid: BgraImage,
    last_gray: Vec<u8>,
}

fn to_gray_strip(img: &BgraImage, x0: usize, x1: usize) -> Vec<u8> {
    let gw = x1 - x0;
    let h = img.height as usize;
    let w = img.width as usize;
    let mut out = Vec::with_capacity(gw * h);
    for y in 0..h {
        let row = &img.data[y * w * 4..(y + 1) * w * 4];
        for x in x0..x1 {
            let o = x * 4;
            let luma = (row[o] as u32 * 29 + row[o + 1] as u32 * 150 + row[o + 2] as u32 * 77) >> 8;
            out.push(luma as u8);
        }
    }
    out
}

fn slice_std(gray: &[u8], gw: usize, y0: usize, rows: usize) -> f64 {
    let slice = &gray[y0 * gw..(y0 + rows) * gw];
    let n = slice.len().max(1) as f64;
    let mean = slice.iter().map(|&v| v as f64).sum::<f64>() / n;
    let var = slice.iter().map(|&v| {
        let d = v as f64 - mean;
        d * d
    }).sum::<f64>() / n;
    var.sqrt()
}

/// 1D vertical Normalized Cross-Correlation (`TM_CCOEFF_NORMED`) between template `(tpl_y..tpl_y+tpl_h)`
/// in `prev_gray` and every row `y in 0..=search_end - tpl_h` in `curr_gray`.
fn match_vertical_ncc(
    prev_gray: &[u8],
    curr_gray: &[u8],
    gw: usize,
    tpl_y: usize,
    tpl_h: usize,
    search_end: usize,
) -> (usize, f64) {
    let tpl = &prev_gray[tpl_y * gw..(tpl_y + tpl_h) * gw];
    let n = tpl.len() as f64;
    let tpl_mean = tpl.iter().map(|&v| v as f64).sum::<f64>() / n;
    let mut tpl_zero: Vec<f64> = Vec::with_capacity(tpl.len());
    let mut tpl_norm_sq = 0.0f64;
    for &v in tpl {
        let d = v as f64 - tpl_mean;
        tpl_zero.push(d);
        tpl_norm_sq += d * d;
    }
    if tpl_norm_sq < 1e-6 {
        return (0, 0.0);
    }

    let max_y = search_end.saturating_sub(tpl_h);
    let mut best_y = 0usize;
    let mut best_ncc = -1.0f64;

    for cy in 0..=max_y {
        let cand = &curr_gray[cy * gw..(cy + tpl_h) * gw];
        let c_mean = cand.iter().map(|&v| v as f64).sum::<f64>() / n;
        let mut num = 0.0f64;
        let mut c_norm_sq = 0.0f64;
        for (i, &cv) in cand.iter().enumerate() {
            let cd = cv as f64 - c_mean;
            num += tpl_zero[i] * cd;
            c_norm_sq += cd * cd;
        }
        let denom = (tpl_norm_sq * c_norm_sq).sqrt();
        let ncc = if denom > 1e-6 { num / denom } else { 0.0 };
        if ncc > best_ncc {
            best_ncc = ncc;
            best_y = cy;
        }
    }
    (best_y, best_ncc)
}

impl ScrollStitcher {
    pub fn new(first: BgraImage) -> Self {
        let w = first.width as usize;
        let h = first.height as usize;
        let too_small = h < 60 || w < 60;
        let seam_y = (h * 85) / 100;
        let header_guard = (h * 16) / 100;
        let x0 = (w / 10).min(24);
        let x1 = (w.saturating_sub((w / 15).max(28))).max((x0 + 16).min(w));
        let tpl_h = (h / 10).clamp(24, 80).min(seam_y.saturating_sub(header_guard).max(1));

        let last_gray = if too_small {
            Vec::new()
        } else {
            to_gray_strip(&first, x0, x1)
        };
        let strips = if too_small {
            Vec::new()
        } else {
            vec![first.data[..seam_y * w * 4].to_vec()]
        };

        Self {
            width: w,
            height: h,
            too_small,
            seam_y,
            header_guard,
            x0,
            x1,
            tpl_h,
            strips,
            last_valid: first,
            last_gray,
        }
    }

    pub fn add_frame(&mut self, frame: BgraImage) -> bool {
        if self.too_small || frame.width as usize != self.width || frame.height as usize != self.height {
            return false;
        }
        let gw = self.x1 - self.x0;
        let curr_gray = to_gray_strip(&frame, self.x0, self.x1);

        // Mean absolute diff in [header_guard..seam_y]
        let start_idx = self.header_guard * gw;
        let end_idx = self.seam_y * gw;
        let mid_len = (end_idx - start_idx).max(1) as f64;
        let mid_diff: f64 = curr_gray[start_idx..end_idx]
            .iter()
            .zip(&self.last_gray[start_idx..end_idx])
            .map(|(&a, &b)| (a as i32 - b as i32).abs() as f64)
            .sum::<f64>()
            / mid_len;
        if mid_diff < 1.2 {
            return false;
        }

        let mut tpl_y1 = self.seam_y.saturating_sub(self.tpl_h).max(self.header_guard);
        let mut tpl_std = slice_std(&self.last_gray, gw, tpl_y1, self.tpl_h);

        if tpl_std < 2.0 {
            let y_start = ((self.height * 45) / 100)
                .min(self.seam_y.saturating_sub(self.tpl_h).max(self.header_guard));
            let y_end = self.seam_y.saturating_sub(self.tpl_h).max(y_start);
            let mut best_y = tpl_y1;
            let mut best_std = tpl_std;
            let mut cy = y_start;
            while cy <= y_end {
                let s = slice_std(&self.last_gray, gw, cy, self.tpl_h);
                if s > best_std {
                    best_std = s;
                    best_y = cy;
                }
                cy += 16;
            }
            tpl_y1 = best_y;
            tpl_std = best_std;
        }

        let search_end = (tpl_y1 + self.tpl_h).saturating_sub(4).min(self.height);
        if search_end <= self.tpl_h {
            return false;
        }

        let (match_y, max_val) = match_vertical_ncc(
            &self.last_gray,
            &curr_gray,
            gw,
            tpl_y1,
            self.tpl_h,
            search_end,
        );
        let shift_y = tpl_y1 as isize - match_y as isize;
        if shift_y >= 8 && (max_val >= 0.60 || tpl_std < 2.5) {
            let shift = shift_y as usize;
            let cut_y1 = self.seam_y.saturating_sub(shift);
            if cut_y1 < self.seam_y {
                let row_bytes = self.width * 4;
                self.strips
                    .push(frame.data[cut_y1 * row_bytes..self.seam_y * row_bytes].to_vec());
                self.last_valid = frame;
                self.last_gray = curr_gray;
                return true;
            }
        }
        false
    }

    pub fn finalize(mut self) -> BgraImage {
        if self.too_small {
            return self.last_valid;
        }
        let row_bytes = self.width * 4;
        self.strips
            .push(self.last_valid.data[self.seam_y * row_bytes..].to_vec());
        let total_bytes: usize = self.strips.iter().map(|s| s.len()).sum();
        let total_h = total_bytes / row_bytes;
        let mut data = Vec::with_capacity(total_bytes);
        for s in self.strips {
            data.extend_from_slice(&s);
        }
        BgraImage {
            width: self.width as u32,
            height: total_h as u32,
            data,
        }
    }
}

/// Captures a scrolling region by sending downward mouse wheel events and stitching frames live.
pub fn capture_scrolling_region(
    left: i32,
    top: i32,
    width: i32,
    height: i32,
    max_frames: usize,
) -> Result<BgraImage, ImagingError> {
    let first = capture_rect(left, top, width, height)?;
    let mut stitcher = ScrollStitcher::new(first);

    let cx = left + width / 2;
    let cy = top + height / 2;
    unsafe {
        let _ = SetCursorPos(cx, cy);
    }

    let mut unchanged = 0usize;
    for _ in 0..max_frames {
        unsafe {
            if (GetAsyncKeyState(VK_ESCAPE.0 as i32) as u16 & 0x8000) != 0
                || (GetAsyncKeyState(VK_RBUTTON.0 as i32) as u16 & 0x8000) != 0
            {
                break;
            }
            let input = INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dwFlags: MOUSEEVENTF_WHEEL,
                        mouseData: (-360i32) as u32, // 3 wheel notches down
                        ..Default::default()
                    },
                },
            };
            let _ = SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        }
        thread::sleep(Duration::from_millis(240));
        let Ok(frame) = capture_rect(left, top, width, height) else {
            break;
        };
        if stitcher.add_frame(frame) {
            unchanged = 0;
        } else {
            unchanged += 1;
            if unchanged >= 3 {
                break;
            }
        }
    }

    Ok(stitcher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stitches_scrolled_frames_with_fixed_header_and_footer() {
        let w = 200u32;
        let body_h = 700u32;
        let view_h = 300u32;
        let header_h = 30u32;
        let footer_h = 30u32;

        // Build synthetic tall content with unique non-repeating stripes
        let mut content = vec![0u8; (w * body_h * 4) as usize];
        for y in 0..body_h {
            for x in 0..w {
                let o = ((y * w + x) * 4) as usize;
                let r = ((y.wrapping_mul(37) ^ x.wrapping_mul(13)) & 0xFF) as u8;
                let g = ((y.wrapping_mul(17) + x.wrapping_mul(7)) & 0xFF) as u8;
                let b = (((y / 7).wrapping_mul(53) ^ x) & 0xFF) as u8;
                content[o] = b;
                content[o + 1] = g;
                content[o + 2] = r;
                content[o + 3] = 255;
            }
        }

        let make_frame = |scroll_y: u32| -> BgraImage {
            let mut data = vec![255u8; (w * view_h * 4) as usize];
            for y in 0..view_h {
                for x in 0..w {
                    let dst = ((y * w + x) * 4) as usize;
                    if y < header_h {
                        data[dst..dst + 4].copy_from_slice(&[40, 40, 40, 255]);
                    } else if y >= view_h - footer_h {
                        data[dst..dst + 4].copy_from_slice(&[20, 20, 20, 255]);
                    } else {
                        let sy = scroll_y + (y - header_h);
                        let src = ((sy * w + x) * 4) as usize;
                        data[dst..dst + 4].copy_from_slice(&content[src..src + 4]);
                    }
                }
            }
            BgraImage { width: w, height: view_h, data }
        };

        let mut stitcher = ScrollStitcher::new(make_frame(0));
        let mut added = 0;
        for step in [80u32, 160, 240, 320, 400] {
            if stitcher.add_frame(make_frame(step)) {
                added += 1;
            }
        }
        assert_eq!(added, 5);
        let stitched = stitcher.finalize();
        // Initial 300 + 5 * 80 = 700 px tall!
        assert_eq!(stitched.width, w);
        assert_eq!(stitched.height, 700);
    }
}

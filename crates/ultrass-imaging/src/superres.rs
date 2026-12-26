//! OpenCV-compatible SIMD Super-Resolution (1x, 2x, 4x, 8x, 4x Nearest)
//! with row-banded separable Gaussian unsharp mask + 4% contrast and direct CF_DIB output.

use crate::{BgraImage, ImagingError};
use fast_image_resize::images::{Image, ImageRef};
use fast_image_resize::{Filter, FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScaleMode {
    Original1x,
    Sharp2x,
    UltraSharp4x,
    ExtraSharp8x,
    Nearest4x,
}

impl ScaleMode {
    pub const ALL: [ScaleMode; 5] = [
        ScaleMode::Original1x,
        ScaleMode::Sharp2x,
        ScaleMode::UltraSharp4x,
        ScaleMode::ExtraSharp8x,
        ScaleMode::Nearest4x,
    ];

    pub fn from_setting_str(s: &str) -> Self {
        let lower = s.to_lowercase();
        if lower.contains("nearest") || lower.contains("keskin piksel") || lower.contains("piksel") && lower.starts_with('4') {
            ScaleMode::Nearest4x
        } else if lower.starts_with('8') {
            ScaleMode::ExtraSharp8x
        } else if lower.starts_with('4') {
            ScaleMode::UltraSharp4x
        } else if lower.starts_with('2') {
            ScaleMode::Sharp2x
        } else {
            ScaleMode::Original1x
        }
    }

    pub fn setting_str(self) -> &'static str {
        match self {
            ScaleMode::Original1x => "1x Orijinal (Ham Piksel)",
            ScaleMode::Sharp2x => "2x Ultra Keskin (2 Kat Çözünürlük)",
            ScaleMode::UltraSharp4x => "4x Ultra Keskin (Zoomda Bulanıklaşmaz - Önerilen)",
            ScaleMode::ExtraSharp8x => "8x Ekstra Keskin (Küçük Yazılar İçin Maksimum)",
            ScaleMode::Nearest4x => "4x Keskin Piksel (Nearest - Bulanıklıksız Ham Kare)",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            ScaleMode::Original1x => "1×",
            ScaleMode::Sharp2x => "2×",
            ScaleMode::UltraSharp4x => "4×",
            ScaleMode::ExtraSharp8x => "8×",
            ScaleMode::Nearest4x => "4× Piksel",
        }
    }

    pub fn requested_factor(self) -> u32 {
        match self {
            ScaleMode::Original1x => 1,
            ScaleMode::Sharp2x => 2,
            ScaleMode::UltraSharp4x | ScaleMode::Nearest4x => 4,
            ScaleMode::ExtraSharp8x => 8,
        }
    }

    pub fn is_nearest(self) -> bool {
        matches!(self, ScaleMode::Nearest4x)
    }
}

/// Exact match to Python's `effective_scale_for`:
/// caps max edge at 16,384 px and total pixels at 48,000,000.
pub fn effective_scale_for(w: u32, h: u32, mode: ScaleMode) -> u32 {
    let mut factor = mode.requested_factor();
    while factor > 1
        && (w.max(h).saturating_mul(factor) > 16_384
            || (w as u64) * (h as u64) * (factor as u64) * (factor as u64) > 48_000_000)
    {
        factor /= 2;
    }
    factor
}

/// OpenCV INTER_CUBIC kernel (a = -0.75, support = 2.0).
fn opencv_bicubic_filter(x: f64) -> f64 {
    let x = x.abs();
    const A: f64 = -0.75;
    if x < 1.0 {
        ((A + 2.0) * x - (A + 3.0)) * x * x + 1.0
    } else if x < 2.0 {
        (((A * x - 5.0 * A) * x) + 8.0 * A) * x - 4.0 * A
    } else {
        0.0
    }
}

pub fn resize_bgra_fast(
    src: &BgraImage,
    dst_w: u32,
    dst_h: u32,
    nearest: bool,
) -> Result<BgraImage, ImagingError> {
    let src_img = ImageRef::new(src.width, src.height, &src.data, PixelType::U8x4)
        .map_err(|e| ImagingError::Process(format!("Kaynak görüntü hatası: {e}")))?;
    let mut dst_img = Image::new(dst_w, dst_h, PixelType::U8x4);

    let alg = if nearest {
        ResizeAlg::Nearest
    } else {
        let custom = Filter::new("OpenCvBicubic", opencv_bicubic_filter, 2.0)
            .map_err(|e| ImagingError::Process(format!("Filtre hatası: {e}")))?;
        ResizeAlg::Convolution(FilterType::Custom(custom))
    };

    let mut resizer = Resizer::new();
    let opts = ResizeOptions::new().resize_alg(alg);
    resizer
        .resize(&src_img, &mut dst_img, Some(&opts))
        .map_err(|e| ImagingError::Process(format!("Ölçekleme hatası: {e}")))?;

    let mut data = dst_img.into_vec();
    for px in data.chunks_exact_mut(4) {
        px[3] = 255;
    }
    Ok(BgraImage { width: dst_w, height: dst_h, data })
}

pub struct SuperResOutput {
    pub image: BgraImage,
    pub dib: Vec<u8>,
    pub effective_factor: u32,
}

/// Builds a 24-bit bottom-up CF_DIB (40-byte BITMAPINFOHEADER + 4-byte aligned BGR rows).
pub fn bgra_to_cf_dib(img: &BgraImage) -> Vec<u8> {
    let w = img.width as usize;
    let h = img.height as usize;
    let stride = (w * 3 + 3) & !3;
    let byte_count = stride * h;
    let mut dib = vec![0u8; 40 + byte_count];

    // BITMAPINFOHEADER (40 bytes, little-endian)
    dib[0..4].copy_from_slice(&40u32.to_le_bytes());
    dib[4..8].copy_from_slice(&(img.width as i32).to_le_bytes());
    dib[8..12].copy_from_slice(&(img.height as i32).to_le_bytes()); // positive = bottom-up
    dib[12..14].copy_from_slice(&1u16.to_le_bytes()); // planes
    dib[14..16].copy_from_slice(&24u16.to_le_bytes()); // 24 bpp BGR
    dib[16..20].copy_from_slice(&0u32.to_le_bytes()); // BI_RGB
    dib[20..24].copy_from_slice(&(byte_count as u32).to_le_bytes());
    dib[24..28].copy_from_slice(&3780i32.to_le_bytes()); // 96 DPI
    dib[28..32].copy_from_slice(&3780i32.to_le_bytes());
    // biClrUsed = 0, biClrImportant = 0 already zeroed

    let src_stride = w * 4;
    for y in 0..h {
        let src_row = &img.data[y * src_stride..(y + 1) * src_stride];
        let dst_y = h - 1 - y;
        let dst_row = &mut dib[40 + dst_y * stride..40 + (dst_y + 1) * stride];
        for x in 0..w {
            let s = x * 4;
            let d = x * 3;
            dst_row[d] = src_row[s]; // B
            dst_row[d + 1] = src_row[s + 1]; // G
            dst_row[d + 2] = src_row[s + 2]; // R
        }
    }
    dib
}

fn gaussian_kernel_1d(sigma: f32) -> Vec<f32> {
    let radius = (3.0 * sigma).ceil().max(1.0) as isize;
    let len = (2 * radius + 1) as usize;
    let mut k = Vec::with_capacity(len);
    let denom = 2.0 * sigma * sigma;
    let mut sum = 0.0f32;
    for i in -radius..=radius {
        let v = (-(i * i) as f32 / denom).exp();
        k.push(v);
        sum += v;
    }
    for v in &mut k {
        *v /= sum;
    }
    k
}

/// Applies row-banded separable Gaussian unsharp mask + 4% contrast IN-PLACE on a BGRA image
/// using only a `(2*radius + 1)`-row sliding ring buffer (avoids allocating a full second image).
fn apply_unsharp_contrast_in_place(
    img: &mut BgraImage,
    sigma: f32,
    amount: f32,
    mean_luma: f32,
) {
    let w = img.width as usize;
    let h = img.height as usize;
    if w == 0 || h == 0 {
        return;
    }

    let kernel = gaussian_kernel_1d(sigma);
    let r = kernel.len() / 2;
    let klen = kernel.len();
    let row_floats = w * 3;

    // Horizontal pass helper for a single source row y (clamped to 0..h-1 for BORDER_REPLICATE).
    let horiz_pass = |src: &[u8], y: usize, out: &mut [f32]| {
        let row = &src[y * w * 4..(y + 1) * w * 4];
        for x in 0..w {
            let mut sb = 0.0f32;
            let mut sg = 0.0f32;
            let mut sr = 0.0f32;
            for (ki, &kw) in kernel.iter().enumerate() {
                let sx = (x as isize + ki as isize - r as isize).clamp(0, (w - 1) as isize) as usize;
                let off = sx * 4;
                sb += row[off] as f32 * kw;
                sg += row[off + 1] as f32 * kw;
                sr += row[off + 2] as f32 * kw;
            }
            let d = x * 3;
            out[d] = sb;
            out[d + 1] = sg;
            out[d + 2] = sr;
        }
    };

    // Ring buffer of klen horizontally-blurred rows.
    let mut ring = vec![vec![0.0f32; row_floats]; klen];
    for i in 0..klen {
        let sy = (i as isize - r as isize).clamp(0, (h - 1) as isize) as usize;
        horiz_pass(&img.data, sy, &mut ring[i]);
    }

    let alpha_orig = (1.0 + amount) * 1.04;
    let alpha_blur = -amount * 1.04;
    let bias = -0.04 * mean_luma;

    // Output rows lag by `r` so we never overwrite a source row still needed by the ring buffer.
    let mut pending_rows: Vec<Vec<u8>> = Vec::with_capacity(r + 1);
    let mut ring_head = 0usize; // index in `ring` corresponding to (y - r)

    for y in 0..h {
        let mut out_row = vec![255u8; w * 4];
        let orig_row = &img.data[y * w * 4..(y + 1) * w * 4];
        for x in 0..w {
            let d = x * 3;
            let mut bb = 0.0f32;
            let mut bg = 0.0f32;
            let mut br = 0.0f32;
            for (ki, &kw) in kernel.iter().enumerate() {
                let r_row = &ring[(ring_head + ki) % klen];
                bb += r_row[d] * kw;
                bg += r_row[d + 1] * kw;
                br += r_row[d + 2] * kw;
            }
            let o = x * 4;
            let fb = (orig_row[o] as f32 * alpha_orig + bb * alpha_blur + bias).round().clamp(0.0, 255.0) as u8;
            let fg = (orig_row[o + 1] as f32 * alpha_orig + bg * alpha_blur + bias).round().clamp(0.0, 255.0) as u8;
            let fr = (orig_row[o + 2] as f32 * alpha_orig + br * alpha_blur + bias).round().clamp(0.0, 255.0) as u8;
            out_row[o] = fb;
            out_row[o + 1] = fg;
            out_row[o + 2] = fr;
        }
        pending_rows.push(out_row);

        // Once we have processed `r` rows ahead of `write_y`, we can safely overwrite `write_y` in `img.data`.
        if pending_rows.len() > r {
            let write_y = y - r;
            let finished = pending_rows.remove(0);
            img.data[write_y * w * 4..(write_y + 1) * w * 4].copy_from_slice(&finished);
        }

        // Advance ring buffer for next row (y + 1 + r)
        if y + 1 < h {
            let next_src_y = (y + 1 + r).min(h - 1);
            horiz_pass(&img.data, next_src_y, &mut ring[ring_head]);
            ring_head = (ring_head + 1) % klen;
        }
    }

    // Flush remaining buffered rows
    let start_y = h - pending_rows.len();
    for (i, finished) in pending_rows.into_iter().enumerate() {
        let write_y = start_y + i;
        img.data[write_y * w * 4..(write_y + 1) * w * 4].copy_from_slice(&finished);
    }
}

pub fn process_super_resolution(src: &BgraImage, mode: ScaleMode) -> Result<SuperResOutput, ImagingError> {
    let factor = effective_scale_for(src.width, src.height, mode);
    if factor == 1 {
        let dib = bgra_to_cf_dib(src);
        return Ok(SuperResOutput {
            image: src.clone(),
            dib,
            effective_factor: 1,
        });
    }

    let dst_w = src.width * factor;
    let dst_h = src.height * factor;
    let nearest = mode.is_nearest();
    let mut scaled = resize_bgra_fast(src, dst_w, dst_h, nearest)?;

    if !nearest {
        let pixel_count = (src.width as usize) * (src.height as usize);
        let mut sum_b = 0u64;
        let mut sum_g = 0u64;
        let mut sum_r = 0u64;
        for px in src.data.chunks_exact(4) {
            sum_b += px[0] as u64;
            sum_g += px[1] as u64;
            sum_r += px[2] as u64;
        }
        let n = pixel_count.max(1) as f64;
        let mean_luma = (0.114 * (sum_b as f64 / n)
            + 0.587 * (sum_g as f64 / n)
            + 0.299 * (sum_r as f64 / n)) as f32;

        let large = (dst_w as u64) * (dst_h as u64) > 16_000_000;
        let amount = if large { 1.7 } else { 2.4 };
        let sigma = if large {
            1.5
        } else if factor >= 4 {
            1.4
        } else {
            1.0
        };
        apply_unsharp_contrast_in_place(&mut scaled, sigma, amount, mean_luma);
    }

    let dib = bgra_to_cf_dib(&scaled);
    Ok(SuperResOutput {
        image: scaled,
        dib,
        effective_factor: factor,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effective_scale_caps_match_python() {
        assert_eq!(effective_scale_for(100, 100, ScaleMode::Original1x), 1);
        assert_eq!(effective_scale_for(100, 100, ScaleMode::Sharp2x), 2);
        assert_eq!(effective_scale_for(100, 100, ScaleMode::UltraSharp4x), 4);
        assert_eq!(effective_scale_for(100, 100, ScaleMode::ExtraSharp8x), 8);
        assert_eq!(effective_scale_for(100, 100, ScaleMode::Nearest4x), 4);

        // 1920x1080 * 8x = 15360x8640 = 132.7M > 48M -> halves to 4x (33.1M <= 48M)
        assert_eq!(effective_scale_for(1920, 1080, ScaleMode::ExtraSharp8x), 4);
        // 3840x2160 * 4x = 15360x8640 > 48M -> halves to 2x (33.1M <= 48M)
        assert_eq!(effective_scale_for(3840, 2160, ScaleMode::UltraSharp4x), 2);
        // 9000x100 * 2x = 18000 > 16384 -> halves to 1x
        assert_eq!(effective_scale_for(9000, 100, ScaleMode::Sharp2x), 1);
    }

    #[test]
    fn super_resolution_modes_and_dib_alignment() {
        // Odd width (13x7) tests 4-byte DIB row stride alignment: 13*3=39 -> padded to 40
        let mut src = BgraImage::new_solid(13, 7, 40, 120, 200, 255);
        // Add a high-contrast vertical stripe so unsharp has real edges
        for y in 0..7 {
            for x in 5..8 {
                let o = (y * 13 + x) * 4;
                src.data[o] = 240;
                src.data[o + 1] = 240;
                src.data[o + 2] = 240;
            }
        }

        for mode in ScaleMode::ALL {
            let out = process_super_resolution(&src, mode).expect("superres");
            let f = mode.requested_factor();
            assert_eq!(out.effective_factor, f);
            assert_eq!(out.image.width, 13 * f);
            assert_eq!(out.image.height, 7 * f);

            let expected_stride = ((out.image.width as usize) * 3 + 3) & !3;
            assert_eq!(out.dib.len(), 40 + expected_stride * out.image.height as usize);
            assert_eq!(u32::from_le_bytes(out.dib[0..4].try_into().unwrap()), 40);
            assert_eq!(i32::from_le_bytes(out.dib[4..8].try_into().unwrap()), out.image.width as i32);
            assert_eq!(i32::from_le_bytes(out.dib[8..12].try_into().unwrap()), out.image.height as i32);
            assert_eq!(u16::from_le_bytes(out.dib[14..16].try_into().unwrap()), 24);
        }
    }
}

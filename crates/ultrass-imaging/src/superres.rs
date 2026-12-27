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
    pub effective_factor: u32,
}

fn cf_dib_stride(width: u32) -> usize {
    (width as usize * 3 + 3) & !3
}

/// 40-byte BITMAPINFOHEADER followed by DWORD-aligned 24-bit BGR rows.
pub fn cf_dib_byte_len(width: u32, height: u32) -> usize {
    40 + cf_dib_stride(width) * height as usize
}

/// Writes a bottom-up CF_DIB, leaving any bytes beyond the DIB untouched.
pub fn write_bgra_to_cf_dib(img: &BgraImage, dst: &mut [u8]) {
    let len = cf_dib_byte_len(img.width, img.height);
    assert!(dst.len() >= len, "CF_DIB destination too small");
    let dib = &mut dst[..len];
    let w = img.width as usize;
    let h = img.height as usize;
    let stride = cf_dib_stride(img.width);
    let byte_count = len - 40;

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
    dib[32..40].fill(0); // biClrUsed, biClrImportant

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
        dst_row[w * 3..].fill(0);
    }
}

pub fn bgra_to_cf_dib(img: &BgraImage) -> Vec<u8> {
    let mut dib = vec![0; cf_dib_byte_len(img.width, img.height)];
    write_bgra_to_cf_dib(img, &mut dib);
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
/// using fixed rings for horizontally blurred rows and delayed output rows.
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
    let row_bytes = w * 4;
    let slots = r + 1;
    let mut pending_rows = vec![255u8; slots * row_bytes];
    let flush_row = |data: &mut [u8], pending: &[u8], y: usize| {
        let start = (y % slots) * row_bytes;
        data[y * row_bytes..(y + 1) * row_bytes]
            .copy_from_slice(&pending[start..start + row_bytes]);
    };
    let mut ring_head = 0usize; // index in `ring` corresponding to (y - r)

    for y in 0..h {
        let start = (y % slots) * row_bytes;
        let out_row = &mut pending_rows[start..start + row_bytes];
        let orig_row = &img.data[y * row_bytes..(y + 1) * row_bytes];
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

        // The next iteration reuses the slot just flushed.
        if y >= r {
            flush_row(&mut img.data, &pending_rows, y - r);
        }

        // Advance ring buffer for next row (y + 1 + r)
        if y + 1 < h {
            let next_src_y = (y + 1 + r).min(h - 1);
            horiz_pass(&img.data, next_src_y, &mut ring[ring_head]);
            ring_head = (ring_head + 1) % klen;
        }
    }

    // Flush remaining buffered rows
    for y in h.saturating_sub(r)..h {
        flush_row(&mut img.data, &pending_rows, y);
    }
}

pub fn process_super_resolution(src: &BgraImage, mode: ScaleMode) -> Result<SuperResOutput, ImagingError> {
    let factor = effective_scale_for(src.width, src.height, mode);
    if factor == 1 {
        return Ok(SuperResOutput {
            image: src.clone(),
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

    Ok(SuperResOutput {
        image: scaled,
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
    fn super_resolution_modes() {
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

            assert_eq!(out.image.data.len(), (13 * 7 * f * f * 4) as usize);
            if f == 1 {
                assert_eq!(out.image.data, src.data);
            }
        }
    }

    #[test]
    fn direct_dib_matches_owned_dib_and_zeroes_padding() {
        // Cover every padding length and use distinct colors for top and bottom.
        for (width, stride) in [(1, 4), (2, 8), (3, 12), (4, 12), (13, 40)] {
            let mut img = BgraImage::new_solid(width, 2, 1, 2, 3, 99);
            let w = width as usize;
            for px in img.data[w * 4..].chunks_exact_mut(4) {
                px.copy_from_slice(&[4, 5, 6, 77]);
            }
            let len = cf_dib_byte_len(width, 2);
            assert_eq!(len, 40 + 2 * stride);
            let mut dst = vec![0xab; len + 1];
            write_bgra_to_cf_dib(&img, &mut dst);
            assert_eq!(&dst[..len], bgra_to_cf_dib(&img).as_slice());
            assert_eq!(dst[len], 0xab);
            assert_eq!(&dst[..4], &40u32.to_le_bytes());
            assert_eq!(&dst[4..8], &width.to_le_bytes());
            assert_eq!(&dst[8..12], &2i32.to_le_bytes());
            assert_eq!(&dst[12..16], &[1, 0, 24, 0]);
            assert_eq!(&dst[20..24], &((len - 40) as u32).to_le_bytes());
            assert_eq!(&dst[32..40], &[0; 8]);
            let colors = [[4u8, 5, 6], [1, 2, 3]];
            for (row, bgr) in dst[40..len].chunks_exact(stride).zip(colors) {
                assert_eq!(&row[..w * 3], bgr.repeat(w).as_slice());
                assert!(row[w * 3..].iter().all(|&b| b == 0));
            }
        }
    }

    #[test]
    #[should_panic(expected = "CF_DIB destination too small")]
    fn direct_dib_rejects_short_buffer() {
        let img = BgraImage::new_solid(1, 1, 1, 2, 3, 255);
        write_bgra_to_cf_dib(&img, &mut [0; 43]);
    }

    #[test]
    fn unsharp_flushes_short_images_and_reused_slots_in_order() {
        // With zero sharpening, the 4% contrast change rounds away near the mean.
        for height in [1, 3, 5, 6, 19] {
            let mut img = BgraImage::new_solid(2, height, 128, 129, 130, 0);
            for (y, row) in img.data.chunks_exact_mut(8).enumerate() {
                row[0] = 119 + y as u8;
                row[6] = 137 - y as u8;
            }
            let mut expected = img.data.clone();
            for px in expected.chunks_exact_mut(4) {
                px[3] = 255;
            }
            apply_unsharp_contrast_in_place(&mut img, 1.5, 0.0, 128.0);
            assert_eq!(img.data, expected);
        }
    }
}

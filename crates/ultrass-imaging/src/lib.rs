pub mod capture;
pub mod codecs;
pub mod editor_model;
pub mod ocr;
pub mod stitch;
pub mod superres;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum ImagingError {
    #[error("Win32/WinRT hatası: {0}")]
    Windows(#[from] windows::core::Error),
    #[error("IO hatası: {0}")]
    Io(#[from] std::io::Error),
    #[error("Görüntü işleme hatası: {0}")]
    Process(String),
}

/// Top-down 32-bit BGRA image buffer (4 bytes per pixel: B, G, R, A).
#[derive(Clone, Debug)]
pub struct BgraImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl BgraImage {
    pub fn new_solid(width: u32, height: u32, b: u8, g: u8, r: u8, a: u8) -> Self {
        let count = (width as usize).saturating_mul(height as usize);
        let mut data = Vec::with_capacity(count * 4);
        for _ in 0..count {
            data.extend_from_slice(&[b, g, r, a]);
        }
        Self { width, height, data }
    }

    pub fn crop(&self, x: u32, y: u32, w: u32, h: u32) -> Result<Self, ImagingError> {
        if w == 0 || h == 0 || x >= self.width || y >= self.height {
            return Err(ImagingError::Process("Geçersiz kırpma alanı.".into()));
        }
        let cw = w.min(self.width - x);
        let ch = h.min(self.height - y);
        let mut out = vec![0u8; (cw as usize) * (ch as usize) * 4];
        let src_stride = (self.width as usize) * 4;
        let dst_stride = (cw as usize) * 4;
        for row in 0..ch as usize {
            let s_off = (y as usize + row) * src_stride + (x as usize) * 4;
            let d_off = row * dst_stride;
            out[d_off..d_off + dst_stride]
                .copy_from_slice(&self.data[s_off..s_off + dst_stride]);
        }
        Ok(Self { width: cw, height: ch, data: out })
    }

    pub fn to_rgb_bytes(&self) -> Vec<u8> {
        let pixels = (self.width as usize) * (self.height as usize);
        let mut rgb = Vec::with_capacity(pixels * 3);
        for px in self.data.chunks_exact(4) {
            rgb.push(px[2]); // R
            rgb.push(px[1]); // G
            rgb.push(px[0]); // B
        }
        rgb
    }

    pub fn from_rgb_bytes(width: u32, height: u32, rgb: &[u8]) -> Self {
        let mut data = Vec::with_capacity((width as usize) * (height as usize) * 4);
        for px in rgb.chunks_exact(3) {
            data.push(px[2]); // B
            data.push(px[1]); // G
            data.push(px[0]); // R
            data.push(255);
        }
        Self { width, height, data }
    }

    /// Downscale cleanly for UI preview thumbnails.
    pub fn downscale_box(&self, max_w: u32, max_h: u32) -> Self {
        if self.width <= max_w && self.height <= max_h {
            return self.clone();
        }
        let scale = (max_w as f64 / self.width as f64).min(max_h as f64 / self.height as f64);
        let nw = ((self.width as f64 * scale).round() as u32).max(1);
        let nh = ((self.height as f64 * scale).round() as u32).max(1);
        superres::resize_bgra_fast(self, nw, nh, false).unwrap_or_else(|_| self.clone())
    }
}

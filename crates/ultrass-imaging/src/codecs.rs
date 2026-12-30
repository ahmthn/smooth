//! Atomic capture file codecs (PNG, BMP, TIFF, SVG-embedded-PNG) matching goruntu_dosyalari.py.

use crate::superres::bgra_to_cf_dib;
use crate::{BgraImage, ImagingError};
use base64::Engine;
use std::fs::File;
use std::io::{BufWriter, Cursor, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureFormat {
    Png,
    Bmp,
    Tiff,
    Svg,
}

impl CaptureFormat {
    pub const ALL: [CaptureFormat; 4] = [
        CaptureFormat::Png,
        CaptureFormat::Bmp,
        CaptureFormat::Tiff,
        CaptureFormat::Svg,
    ];

    pub fn from_setting_str(s: &str) -> Self {
        let up = s.to_uppercase();
        if up.starts_with("BMP") {
            CaptureFormat::Bmp
        } else if up.starts_with("TIF") {
            CaptureFormat::Tiff
        } else if up.starts_with("SVG") {
            CaptureFormat::Svg
        } else {
            CaptureFormat::Png
        }
    }

    pub fn setting_str(self) -> &'static str {
        match self {
            CaptureFormat::Png => "PNG (Kayıpsız Deflate)",
            CaptureFormat::Bmp => "BMP (Ham Piksel - Sıkıştırmasız)",
            CaptureFormat::Tiff => "TIFF (Kayıpsız Raw)",
            CaptureFormat::Svg => "SVG (Gömülü PNG)",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            CaptureFormat::Png => "PNG",
            CaptureFormat::Bmp => "BMP",
            CaptureFormat::Tiff => "TIFF",
            CaptureFormat::Svg => "SVG",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            CaptureFormat::Png => "png",
            CaptureFormat::Bmp => "bmp",
            CaptureFormat::Tiff => "tiff",
            CaptureFormat::Svg => "svg",
        }
    }

    pub fn from_path(path: &Path) -> Result<Self, ImagingError> {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        match ext.as_str() {
            "png" => Ok(CaptureFormat::Png),
            "bmp" => Ok(CaptureFormat::Bmp),
            "tif" | "tiff" => Ok(CaptureFormat::Tiff),
            "svg" => Ok(CaptureFormat::Svg),
            _ => Err(ImagingError::Process(
                "Dosya adı .png, .bmp, .tif, .tiff veya .svg ile bitmelidir.".into(),
            )),
        }
    }
}

pub fn encode_png_bytes(img: &BgraImage, dpi: u32) -> Result<Vec<u8>, ImagingError> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, img.width, img.height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let ppm = ((dpi as f64) / 0.0254).round() as u32;
        encoder.set_pixel_dims(Some(png::PixelDimensions {
            xppu: ppm,
            yppu: ppm,
            unit: png::Unit::Meter,
        }));
        let mut writer = encoder
            .write_header()
            .map_err(|e| ImagingError::Process(format!("PNG başlık hatası: {e}")))?;
        let rgb = img.to_rgb_bytes();
        writer
            .write_image_data(&rgb)
            .map_err(|e| ImagingError::Process(format!("PNG yazma hatası: {e}")))?;
    }
    Ok(out)
}

pub fn save_capture_atomic(
    img: &BgraImage,
    path: &Path,
    fmt: CaptureFormat,
    dpi: u32,
) -> Result<(), ImagingError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let ts = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = path.with_file_name(format!(
        ".UltraSS-{}-{}.tmp",
        std::process::id(),
        ts
    ));

    let write_res = (|| -> Result<(), ImagingError> {
        let file = File::create(&tmp)?;
        let mut writer = BufWriter::new(file);
        match fmt {
            CaptureFormat::Png => {
                let bytes = encode_png_bytes(img, dpi)?;
                writer.write_all(&bytes)?;
            }
            CaptureFormat::Bmp => {
                let dib = bgra_to_cf_dib(img);
                let file_size = (14 + dib.len()) as u32;
                let mut hdr = [0u8; 14];
                hdr[0] = b'B';
                hdr[1] = b'M';
                hdr[2..6].copy_from_slice(&file_size.to_le_bytes());
                hdr[10..14].copy_from_slice(&54u32.to_le_bytes());
                writer.write_all(&hdr)?;
                writer.write_all(&dib)?;
            }
            CaptureFormat::Tiff => {
                let rgb = img.to_rgb_bytes();
                let mut tiff_enc = tiff::encoder::TiffEncoder::new(&mut writer)
                    .map_err(|e| ImagingError::Process(format!("TIFF başlık hatası: {e}")))?;
                tiff_enc
                    .write_image::<tiff::encoder::colortype::RGB8>(img.width, img.height, &rgb)
                    .map_err(|e| ImagingError::Process(format!("TIFF yazma hatası: {e}")))?;
            }
            CaptureFormat::Svg => {
                let png_bytes = encode_png_bytes(img, dpi)?;
                let b64 = base64::engine::general_purpose::STANDARD.encode(&png_bytes);
                write!(
                    writer,
                    "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{}\" height=\"{}\" viewBox=\"0 0 {} {}\">\n  <image width=\"{}\" height=\"{}\" href=\"data:image/png;base64,{}\"/>\n</svg>\n",
                    img.width, img.height, img.width, img.height, img.width, img.height, b64
                )?;
            }
        }
        writer.flush()?;
        Ok(())
    })();

    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }

    if std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(path);
        if let Err(e) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(ImagingError::Io(e));
        }
    }
    Ok(())
}

pub fn decode_png_bytes(bytes: &[u8]) -> Result<BgraImage, ImagingError> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|e| ImagingError::Process(format!("PNG okuma hatası: {e}")))?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| ImagingError::Process(format!("PNG kare hatası: {e}")))?;
    let raw = &buf[..info.buffer_size()];
    let mut data = Vec::with_capacity((info.width as usize) * (info.height as usize) * 4);
    match info.color_type {
        png::ColorType::Rgb => {
            for px in raw.chunks_exact(3) {
                data.extend_from_slice(&[px[2], px[1], px[0], 255]);
            }
        }
        png::ColorType::Rgba => {
            for px in raw.chunks_exact(4) {
                data.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
            }
        }
        png::ColorType::Grayscale => {
            for &g in raw {
                data.extend_from_slice(&[g, g, g, 255]);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for px in raw.chunks_exact(2) {
                data.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
        }
        _ => return Err(ImagingError::Process("Desteklenmeyen PNG renk tipi.".into())),
    }
    Ok(BgraImage { width: info.width, height: info.height, data })
}

pub fn load_capture_bgra(path: &Path) -> Result<BgraImage, ImagingError> {
    let fmt = CaptureFormat::from_path(path)?;
    match fmt {
        CaptureFormat::Png => {
            let bytes = std::fs::read(path)?;
            decode_png_bytes(&bytes)
        }
        CaptureFormat::Bmp => {
            let bytes = std::fs::read(path)?;
            if bytes.len() < 54 || &bytes[0..2] != b"BM" {
                return Err(ImagingError::Process("Geçersiz BMP dosyası.".into()));
            }
            let data_off = u32::from_le_bytes(bytes[10..14].try_into().unwrap()) as usize;
            let width = i32::from_le_bytes(bytes[18..22].try_into().unwrap());
            let height_raw = i32::from_le_bytes(bytes[22..26].try_into().unwrap());
            let bpp = u16::from_le_bytes(bytes[28..30].try_into().unwrap());
            if width <= 0 || height_raw == 0 || (bpp != 24 && bpp != 32) {
                return Err(ImagingError::Process("Desteklenmeyen BMP biçimi.".into()));
            }
            let w = width as usize;
            let h = height_raw.unsigned_abs() as usize;
            let top_down = height_raw < 0;
            let bytes_per_px = (bpp / 8) as usize;
            let stride = (w * bytes_per_px + 3) & !3;
            if data_off + stride * h > bytes.len() {
                return Err(ImagingError::Process("Eksik BMP piksel verisi.".into()));
            }
            let mut out = vec![255u8; w * h * 4];
            for y in 0..h {
                let src_y = if top_down { y } else { h - 1 - y };
                let src_row = &bytes[data_off + src_y * stride..data_off + (src_y + 1) * stride];
                let dst_row = &mut out[y * w * 4..(y + 1) * w * 4];
                for x in 0..w {
                    let s = x * bytes_per_px;
                    let d = x * 4;
                    dst_row[d] = src_row[s];
                    dst_row[d + 1] = src_row[s + 1];
                    dst_row[d + 2] = src_row[s + 2];
                    dst_row[d + 3] = if bytes_per_px == 4 { src_row[s + 3] } else { 255 };
                }
            }
            Ok(BgraImage { width: w as u32, height: h as u32, data: out })
        }
        CaptureFormat::Tiff => {
            let file = File::open(path)?;
            let mut decoder = tiff::decoder::Decoder::new(file)
                .map_err(|e| ImagingError::Process(format!("TIFF açma hatası: {e}")))?;
            let (w, h) = decoder
                .dimensions()
                .map_err(|e| ImagingError::Process(format!("TIFF boyut hatası: {e}")))?;
            let img = decoder
                .read_image()
                .map_err(|e| ImagingError::Process(format!("TIFF okuma hatası: {e}")))?;
            match img {
                tiff::decoder::DecodingResult::U8(v) => {
                    let expected_rgb = (w as usize) * (h as usize) * 3;
                    let expected_rgba = (w as usize) * (h as usize) * 4;
                    if v.len() == expected_rgb {
                        Ok(BgraImage::from_rgb_bytes(w, h, &v))
                    } else if v.len() == expected_rgba {
                        let mut data = Vec::with_capacity(expected_rgba);
                        for px in v.chunks_exact(4) {
                            data.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
                        }
                        Ok(BgraImage { width: w, height: h, data })
                    } else {
                        Err(ImagingError::Process("Desteklenmeyen TIFF kanal sayısı.".into()))
                    }
                }
                _ => Err(ImagingError::Process("Desteklenmeyen TIFF bit derinliği.".into())),
            }
        }
        CaptureFormat::Svg => {
            let text = std::fs::read_to_string(path)?;
            const PREFIX: &str = "href=\"data:image/png;base64,";
            let start = text
                .find(PREFIX)
                .ok_or_else(|| ImagingError::Process("UltraSS gömülü PNG içermeyen SVG.".into()))?
                + PREFIX.len();
            let rest = &text[start..];
            let end = rest
                .find('"')
                .ok_or_else(|| ImagingError::Process("SVG href sonu bulunamadı.".into()))?;
            let b64 = &rest[..end];
            let png_bytes = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .map_err(|e| ImagingError::Process(format!("SVG Base64 hatası: {e}")))?;
            decode_png_bytes(&png_bytes)
        }
    }
}

#[derive(Clone, Debug)]
pub struct RecentCapture {
    pub path: PathBuf,
    pub name: String,
    pub size_bytes: u64,
    pub modified: SystemTime,
}

pub fn list_recent_captures(dir: &Path, limit: usize) -> Vec<RecentCapture> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut items: Vec<RecentCapture> = rd
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            if !path.is_file() {
                return None;
            }
            let ext = path.extension()?.to_str()?.to_ascii_lowercase();
            if !matches!(ext.as_str(), "png" | "bmp" | "tif" | "tiff" | "svg" | "jpg" | "jpeg") {
                return None;
            }
            let meta = e.metadata().ok()?;
            Some(RecentCapture {
                name: path.file_name()?.to_string_lossy().into_owned(),
                path,
                size_bytes: meta.len(),
                modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            })
        })
        .collect();
    items.sort_by(|a, b| b.modified.cmp(&a.modified));
    items.truncate(limit);
    items
}

pub fn format_file_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_all_four_formats() {
        let mut img = BgraImage::new_solid(17, 11, 30, 140, 210, 255);
        img.data[0] = 10;
        img.data[1] = 20;
        img.data[2] = 30;

        let dir = std::env::temp_dir().join("ultrass_codec_test");
        let _ = std::fs::create_dir_all(&dir);

        for fmt in CaptureFormat::ALL {
            let p = dir.join(format!("sample.{}", fmt.extension()));
            save_capture_atomic(&img, &p, fmt, 96).expect("save");
            let loaded = load_capture_bgra(&p).expect("load");
            assert_eq!(loaded.width, img.width);
            assert_eq!(loaded.height, img.height);
            assert_eq!(loaded.data, img.data, "pixel mismatch for {:?}", fmt);
            let _ = std::fs::remove_file(&p);
        }
        let _ = std::fs::remove_dir(&dir);
    }
}

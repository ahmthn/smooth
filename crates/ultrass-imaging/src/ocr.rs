//! Native WinRT OCR (Windows.Media.Ocr) with word/line bounding boxes and PowerShell fallback.

use crate::codecs::encode_png_bytes;
use crate::superres::resize_bgra_fast;
use crate::{BgraImage, ImagingError};
use base64::Engine;
use serde::Deserialize;
use std::os::windows::process::CommandExt;
use std::process::Command;
use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OcrBackend {
    NativeWinRt,
    PowerShellFallback,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct OcrRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Clone, Debug)]
pub struct OcrWord {
    pub text: String,
    pub rect: OcrRect,
}

#[derive(Clone, Debug)]
pub struct OcrLine {
    pub text: String,
    pub rect: OcrRect,
    pub words: Vec<OcrWord>,
}

#[derive(Clone, Debug)]
pub struct OcrOutcome {
    pub text: String,
    pub lines: Vec<OcrLine>,
    pub angle: f64,
    pub backend: OcrBackend,
}

fn union_word_rects(words: &[OcrWord]) -> OcrRect {
    if words.is_empty() {
        return OcrRect::default();
    }
    let mut min_x = f32::MAX;
    let mut min_y = f32::MAX;
    let mut max_x = f32::MIN;
    let mut max_y = f32::MIN;
    for w in words {
        min_x = min_x.min(w.rect.x);
        min_y = min_y.min(w.rect.y);
        max_x = max_x.max(w.rect.x + w.rect.w);
        max_y = max_y.max(w.rect.y + w.rect.h);
    }
    OcrRect {
        x: min_x,
        y: min_y,
        w: (max_x - min_x).max(0.0),
        h: (max_y - min_y).max(0.0),
    }
}

fn scale_lines_to_original(lines: &mut [OcrLine], scale_x: f32, scale_y: f32) {
    for line in lines.iter_mut() {
        for w in &mut line.words {
            w.rect.x *= scale_x;
            w.rect.y *= scale_y;
            w.rect.w *= scale_x;
            w.rect.h *= scale_y;
        }
        line.rect = union_word_rects(&line.words);
    }
}

pub fn recognize_text(img: &BgraImage) -> Result<OcrOutcome, ImagingError> {
    if img.width < 2 || img.height < 2 {
        return Err(ImagingError::Process(
            "OCR için geçerli bir görsel bulunamadı.".into(),
        ));
    }

    let max_dim = OcrEngine::MaxImageDimension().unwrap_or(2600).max(512);

    // Upscale small crops 2x for accuracy, and downscale images exceeding WinRT MaxImageDimension.
    let owned;
    let work = if img.width > max_dim || img.height > max_dim {
        let ratio = (max_dim as f32 / img.width as f32).min(max_dim as f32 / img.height as f32);
        let nw = ((img.width as f32 * ratio).floor() as u32).max(2);
        let nh = ((img.height as f32 * ratio).floor() as u32).max(2);
        owned = resize_bgra_fast(img, nw, nh, false)?;
        &owned
    } else if img.width < 160 || img.height < 60 {
        let nw = (img.width * 2).min(max_dim);
        let nh = (img.height * 2).min(max_dim);
        owned = resize_bgra_fast(img, nw, nh, false)?;
        &owned
    } else {
        img
    };

    let scale_x = img.width as f32 / work.width as f32;
    let scale_y = img.height as f32 / work.height as f32;

    let mut outcome = match recognize_winrt(work) {
        Ok((text, lines, angle)) => OcrOutcome {
            text,
            lines,
            angle,
            backend: OcrBackend::NativeWinRt,
        },
        Err(_winrt_err) => {
            let (text, lines, angle) = recognize_powershell_fallback(work)?;
            OcrOutcome {
                text,
                lines,
                angle,
                backend: OcrBackend::PowerShellFallback,
            }
        }
    };

    scale_lines_to_original(&mut outcome.lines, scale_x, scale_y);
    Ok(outcome)
}

fn recognize_winrt(img: &BgraImage) -> Result<(String, Vec<OcrLine>, f64), ImagingError> {
    let engine = match OcrEngine::TryCreateFromUserProfileLanguages() {
        Ok(e) => e,
        Err(_) => {
            let langs = OcrEngine::AvailableRecognizerLanguages()?;
            if langs.Size()? == 0 {
                return Err(ImagingError::Process(
                    "Windows OCR dil paketi bulunamadı.".into(),
                ));
            }
            let first = langs.GetAt(0)?;
            OcrEngine::TryCreateFromLanguage(&first)?
        }
    };

    let writer = DataWriter::new()?;
    writer.WriteBytes(&img.data)?;
    let buffer = writer.DetachBuffer()?;
    let bmp = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        img.width as i32,
        img.height as i32,
        BitmapAlphaMode::Premultiplied,
    )?;

    let res = engine.RecognizeAsync(&bmp)?.join()?;
    let angle = res
        .TextAngle()
        .ok()
        .and_then(|r| r.Value().ok())
        .unwrap_or(0.0);

    let winrt_lines = res.Lines()?;
    let count = winrt_lines.Size()?;
    let mut out_text = Vec::with_capacity(count as usize);
    let mut out_lines = Vec::with_capacity(count as usize);

    for i in 0..count {
        let line = winrt_lines.GetAt(i)?;
        let line_text = line.Text()?.to_string_lossy();
        out_text.push(line_text.clone());

        let winrt_words = line.Words()?;
        let wcount = winrt_words.Size()?;
        let mut words = Vec::with_capacity(wcount as usize);
        for j in 0..wcount {
            let w = winrt_words.GetAt(j)?;
            let wtext = w.Text()?.to_string_lossy();
            let br = w.BoundingRect()?;
            words.push(OcrWord {
                text: wtext,
                rect: OcrRect {
                    x: br.X,
                    y: br.Y,
                    w: br.Width,
                    h: br.Height,
                },
            });
        }
        let rect = union_word_rects(&words);
        out_lines.push(OcrLine {
            text: line_text,
            rect,
            words,
        });
    }

    let _ = bmp.Close();
    Ok((out_text.join("\r\n").trim().to_string(), out_lines, angle))
}

const CREATE_NO_WINDOW: u32 = 0x08000000;

const WINRT_OCR_PS: &str = r#"
$ProgressPreference = 'SilentlyContinue'
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$asTaskGeneric = (
    [System.WindowsRuntimeSystemExtensions].GetMethods() |
    Where-Object {
        $_.Name -eq 'AsTask' -and
        $_.GetParameters().Count -eq 1 -and
        $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1'
    }
)[0]
function Await($WinRtTask, $ResultType) {
    $asTask = $asTaskGeneric.MakeGenericMethod($ResultType)
    $netTask = $asTask.Invoke($null, @($WinRtTask))
    $netTask.Wait(-1) | Out-Null
    $netTask.Result
}
[Windows.Storage.StorageFile, Windows.Storage, ContentType=WindowsRuntime] | Out-Null
[Windows.Graphics.Imaging.BitmapDecoder, Windows.Graphics.Imaging, ContentType=WindowsRuntime] | Out-Null
[Windows.Graphics.Imaging.SoftwareBitmap, Windows.Graphics.Imaging, ContentType=WindowsRuntime] | Out-Null
[Windows.Media.Ocr.OcrEngine, Windows.Foundation, ContentType=WindowsRuntime] | Out-Null
$engine = [Windows.Media.Ocr.OcrEngine]::TryCreateFromUserProfileLanguages()
if (-not $engine) {
    $lang = [Windows.Media.Ocr.OcrEngine]::AvailableRecognizerLanguages | Select-Object -First 1
    if ($lang) { $engine = [Windows.Media.Ocr.OcrEngine]::TryCreateFromLanguage($lang) }
}
if (-not $engine) { [Console]::Error.WriteLine('NO_OCR_LANG'); exit 2 }
$file = Await ([Windows.Storage.StorageFile]::GetFileFromPathAsync($env:ULTRASS_OCR_FILE)) ([Windows.Storage.StorageFile])
$stream = Await ($file.OpenAsync([Windows.Storage.FileAccessMode]::Read)) ([Windows.Storage.Streams.IRandomAccessStream])
try {
    $decoder = Await ([Windows.Graphics.Imaging.BitmapDecoder]::CreateAsync($stream)) ([Windows.Graphics.Imaging.BitmapDecoder])
    $bmp = Await ($decoder.GetSoftwareBitmapAsync()) ([Windows.Graphics.Imaging.SoftwareBitmap])
    try {
        $res = Await ($engine.RecognizeAsync($bmp)) ([Windows.Media.Ocr.OcrResult])
        $angle = if ($null -ne $res.TextAngle) { [double]$res.TextAngle } else { 0.0 }
        $linesOut = @()
        foreach ($ln in $res.Lines) {
            $wordsOut = @()
            foreach ($w in $ln.Words) {
                $r = $w.BoundingRect
                $wordsOut += [ordered]@{
                    text = $w.Text
                    x = [double]$r.X
                    y = [double]$r.Y
                    w = [double]$r.Width
                    h = [double]$r.Height
                }
            }
            $linesOut += [ordered]@{
                text = $ln.Text
                words = $wordsOut
            }
        }
        [ordered]@{ angle = $angle; lines = $linesOut } | ConvertTo-Json -Depth 6 -Compress
    } finally { $bmp.Dispose() }
} finally { $stream.Dispose() }
"#;

#[derive(Deserialize)]
struct PsOcrPayload {
    #[serde(default)]
    angle: f64,
    #[serde(default)]
    lines: Vec<PsOcrLine>,
}

#[derive(Deserialize)]
struct PsOcrLine {
    #[serde(default)]
    text: String,
    #[serde(default)]
    words: Vec<PsOcrWord>,
}

#[derive(Deserialize)]
struct PsOcrWord {
    #[serde(default)]
    text: String,
    #[serde(default)]
    x: f32,
    #[serde(default)]
    y: f32,
    #[serde(default)]
    w: f32,
    #[serde(default)]
    h: f32,
}

fn recognize_powershell_fallback(img: &BgraImage) -> Result<(String, Vec<OcrLine>, f64), ImagingError> {
    let png_bytes = encode_png_bytes(img, 96)?;
    let tmp = std::env::temp_dir().join(format!(
        "UltraSS_ocr_{}_{}.png",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::write(&tmp, &png_bytes)?;

    let utf16: Vec<u8> = WINRT_OCR_PS
        .encode_utf16()
        .flat_map(|u| u.to_le_bytes())
        .collect();
    let encoded = base64::engine::general_purpose::STANDARD.encode(utf16);

    let output = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded])
        .env("ULTRASS_OCR_FILE", &tmp)
        .creation_flags(CREATE_NO_WINDOW)
        .output();

    let _ = std::fs::remove_file(&tmp);

    let out = output?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        if err.contains("NO_OCR_LANG") {
            return Err(ImagingError::Process(
                "Windows OCR dil paketi bulunamadı.".into(),
            ));
        }
        return Err(ImagingError::Process(format!(
            "OCR çalıştırılamadı: {}",
            err.trim()
        )));
    }

    let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if raw.is_empty() {
        return Ok((String::new(), Vec::new(), 0.0));
    }

    if let Ok(parsed) = serde_json::from_str::<PsOcrPayload>(&raw) {
        let mut lines = Vec::with_capacity(parsed.lines.len());
        let mut texts = Vec::with_capacity(parsed.lines.len());
        for ln in parsed.lines {
            texts.push(ln.text.clone());
            let words: Vec<OcrWord> = ln
                .words
                .into_iter()
                .map(|w| OcrWord {
                    text: w.text,
                    rect: OcrRect {
                        x: w.x,
                        y: w.y,
                        w: w.w,
                        h: w.h,
                    },
                })
                .collect();
            let rect = union_word_rects(&words);
            lines.push(OcrLine {
                text: ln.text,
                rect,
                words,
            });
        }
        return Ok((texts.join("\r\n").trim().to_string(), lines, parsed.angle));
    }

    Ok((raw, Vec::new(), 0.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::size_of;
    use windows::Win32::Foundation::{COLORREF, RECT};
    use windows::Win32::Graphics::Gdi::*;

    /// Renders crisp text into a BGRA bitmap using GDI so we can test OCR deterministically.
    fn render_test_text_bitmap(text: &str) -> BgraImage {
        let w = 640i32;
        let h = 140i32;
        unsafe {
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
            let bmp = CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                .expect("dib");
            let old_bmp = SelectObject(mem_dc, HGDIOBJ(bmp.0));

            let white_brush = CreateSolidBrush(COLORREF(0x00FFFFFF));
            let mut rc = RECT { left: 0, top: 0, right: w, bottom: h };
            FillRect(mem_dc, &rc, white_brush);
            let _ = DeleteObject(HGDIOBJ(white_brush.0));

            let mut face = [0u16; 32];
            for (i, u) in "Segoe UI".encode_utf16().enumerate() {
                face[i] = u;
            }
            let lf = LOGFONTW {
                lfHeight: -48,
                lfWeight: FW_BOLD.0 as i32,
                lfFaceName: face,
                ..Default::default()
            };
            let font = CreateFontIndirectW(&lf);
            let old_font = SelectObject(mem_dc, HGDIOBJ(font.0));
            SetBkMode(mem_dc, TRANSPARENT);
            SetTextColor(mem_dc, COLORREF(0x00000000));
            let mut wide: Vec<u16> = text.encode_utf16().collect();
            DrawTextW(mem_dc, &mut wide, &mut rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);

            let len = (w as usize) * (h as usize) * 4;
            let mut data = vec![0u8; len];
            std::ptr::copy_nonoverlapping(bits as *const u8, data.as_mut_ptr(), len);
            for px in data.chunks_exact_mut(4) {
                px[3] = 255;
            }

            SelectObject(mem_dc, old_font);
            let _ = DeleteObject(HGDIOBJ(font.0));
            SelectObject(mem_dc, old_bmp);
            let _ = DeleteObject(HGDIOBJ(bmp.0));
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);

            BgraImage { width: w as u32, height: h as u32, data }
        }
    }

    #[test]
    fn ocr_recognizes_rendered_text() {
        let img = render_test_text_bitmap("UltraSS Test 2026");
        let res = recognize_text(&img).expect("OCR should succeed");
        println!(
            "OCR backend={:?}, lines={}, text={:?}",
            res.backend,
            res.lines.len(),
            res.text
        );
        let lower = res.text.to_lowercase();
        assert!(
            lower.contains("ultrass") || lower.contains("test") || lower.contains("2026"),
            "Unexpected OCR output: {:?}",
            res.text
        );
        assert!(!res.lines.is_empty(), "Expected OCR lines with bounding boxes");
        assert!(!res.lines[0].words.is_empty(), "Expected OCR words with bounding boxes");
        for w in &res.lines[0].words {
            assert!(w.rect.w > 0.0 && w.rect.h > 0.0, "Word rect should be non-empty: {:?}", w.rect);
            assert!(
                w.rect.x >= 0.0
                    && w.rect.y >= 0.0
                    && w.rect.x + w.rect.w <= img.width as f32 + 2.0
                    && w.rect.y + w.rect.h <= img.height as f32 + 2.0,
                "Word rect out of image bounds: {:?}",
                w.rect
            );
        }
    }
}

//! Reading and writing the clipboard. Anything a password manager marks as secret is ignored.
use crate::image::Pixels;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Ole::*;
use windows::Win32::UI::Shell::*;

#[derive(Clone, Debug, PartialEq)]
pub enum Clip {
    Text(String),
    Files(Vec<String>),
    Image(Pixels),
    /// A picture as a PNG file has it, with whatever is transparent in it.
    Png(Vec<u8>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReadClip {
    pub clip: Clip,
    pub shot_id: Option<u64>,
}

struct Open;
impl Open {
    fn new(owner: isize) -> Option<Open> {
        // Another program may be holding it for a moment.
        for _ in 0..8 {
            if unsafe { OpenClipboard(Some(crate::util::hwnd(owner))) }.is_ok() {
                return Some(Open);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        None
    }
}
impl Drop for Open {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

/// The window that last put something in.
pub fn owner() -> isize {
    unsafe { GetClipboardOwner() }.map_or(0, crate::util::id)
}
/// The program that window belongs to, if it can be told.
pub fn owner_program() -> Option<String> {
    let h = unsafe { GetClipboardOwner() }.ok()?;
    crate::util::process_path(crate::wins::pid(h))
}
/// Ask to be told, through `WM_CLIPBOARDUPDATE`, when the clipboard changes.
pub fn watch(h: isize) {
    unsafe {
        let _ = AddClipboardFormatListener(crate::util::hwnd(h));
    }
}

/// More than this is not something to keep a note of.
const LONGEST: usize = 200_000;
/// The name under which programs leave a picture as a PNG file.
const PNG: PCWSTR = w!("PNG");

/// Text in a block of memory that another program filled, with or without a zero at its end.
/// # Safety
/// `g` must be a live handle.
pub unsafe fn text_in(g: HGLOBAL) -> Option<String> {
    let b = unsafe { copy(g) }?;
    let t = crate::util::text(&b.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect::<Vec<_>>());
    (!t.trim().is_empty() && t.len() < LONGEST).then_some(t)
}
fn bytes(format: u32) -> Option<Vec<u8>> {
    unsafe { copy(HGLOBAL(GetClipboardData(format).ok()?.0)) }
}
unsafe fn with_bytes<T>(format: u32, f: impl FnOnce(&[u8]) -> Option<T>) -> Option<T> {
    let g = HGLOBAL(GetClipboardData(format).ok()?.0);
    let p = GlobalLock(g) as *const u8;
    if p.is_null() {
        return None;
    }
    let out = f(std::slice::from_raw_parts(p, GlobalSize(g)));
    let _ = GlobalUnlock(g);
    out
}
unsafe fn copy(g: HGLOBAL) -> Option<Vec<u8>> {
    unsafe {
        let p = GlobalLock(g) as *const u8;
        if p.is_null() {
            return None;
        }
        let v = std::slice::from_raw_parts(p, GlobalSize(g)).to_vec();
        let _ = GlobalUnlock(g);
        Some(v)
    }
}

pub fn read(owner: isize) -> Option<Clip> {
    read_changed(owner, &mut 0)
}

/// Several notifications may refer to the same clipboard contents. Check while
/// open, before copying or decoding a potentially large bitmap. Zero is unknown.
pub fn read_changed(owner: isize, last: &mut u32) -> Option<Clip> {
    read_changed_meta(owner, last).map(|r| r.clip)
}

/// Read both formats under the same clipboard lock and sequence number.
pub fn read_changed_meta(owner: isize, last: &mut u32) -> Option<ReadClip> {
    unsafe {
        let _open = Open::new(owner)?;
        let sequence = GetClipboardSequenceNumber();
        if sequence != 0 && sequence == *last {
            return None;
        }
        let clip = read_open()?;
        *last = GetClipboardSequenceNumber();
        Some(clip)
    }
}

fn read_open() -> Option<ReadClip> {
    // Privacy exclusions apply to the whole item, including its capture ID.
    let clip = read_content()?;
    let shot_id = capture_marker();
    Some(ReadClip { clip, shot_id })
}

fn capture_marker() -> Option<u64> {
    unsafe {
        let format = RegisterClipboardFormatW(w!("Smooth.Capture.v1"));
        if format == 0 || IsClipboardFormatAvailable(format).is_err() {
            return None;
        }
        let handle = HGLOBAL(GetClipboardData(format).ok()?.0);
        if GlobalSize(handle) != size_of::<u64>() {
            return None;
        }
        Some(u64::from_le_bytes(copy(handle)?.try_into().ok()?))
    }
}

fn read_content() -> Option<Clip> {
    unsafe {
        let has = |f: u32| IsClipboardFormatAvailable(f).is_ok();
        for name in [w!("ExcludeClipboardContentFromMonitorProcessing"), w!("Clipboard Viewer Ignore")] {
            if has(RegisterClipboardFormatW(name)) {
                return None;
            }
        }
        let history = RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory"));
        if has(history) && bytes(history).is_some_and(|b| b.first() == Some(&0)) {
            return None;
        }
        if has(CF_HDROP.0 as u32) {
            let d = HDROP(GetClipboardData(CF_HDROP.0 as u32).ok()?.0);
            return Some(Clip::Files(dropped(d))).filter(|c| *c != Clip::Files(vec![]));
        }
        if has(CF_UNICODETEXT.0 as u32) {
            return text_in(HGLOBAL(GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?.0)).map(Clip::Text);
        }
        // The usual bitmap knows nothing of transparency.
        let png = RegisterClipboardFormatW(PNG);
        if let Some(b) = has(png).then(|| bytes(png)).flatten().filter(|b| b.starts_with(b"\x89PNG\r\n\x1a\n")) {
            return Some(Clip::Png(b));
        }
        if has(CF_DIB.0 as u32) {
            return with_bytes(CF_DIB.0 as u32, decode_dib).map(Clip::Image);
        }
        None
    }
}

/// Paths carried by a drag or a file copy.
pub fn dropped(d: HDROP) -> Vec<String> {
    unsafe {
        (0..DragQueryFileW(d, u32::MAX, None).min(500))
            .map(|i| {
                let mut b = vec![0u16; DragQueryFileW(d, i, None) as usize + 1];
                DragQueryFileW(d, i, Some(&mut b));
                crate::util::text(&b)
            })
            .collect()
    }
}

/// Packed clipboard DIBs, including the masks embedded in V4 and V5 headers.
pub(crate) fn decode_dib(b: &[u8]) -> Option<Pixels> {
    unsafe {
        if b.len() < size_of::<BITMAPINFOHEADER>() {
            return None;
        }
        let h = std::ptr::read_unaligned(b.as_ptr() as *const BITMAPINFOHEADER);
        let (w, rows) = (h.biWidth, h.biHeight.unsigned_abs());
        if !matches!(h.biSize, 40 | 52 | 56 | 108 | 124) || h.biPlanes != 1 || w <= 0 || rows == 0 || w > 20_000 || rows > 20_000 || !matches!(h.biBitCount, 8 | 16 | 24 | 32) {
            return None;
        }
        if !matches!(BI_COMPRESSION(h.biCompression), BI_RGB | BI_BITFIELDS) || h.biClrUsed > 256 {
            return None;
        }
        let colors = if h.biBitCount == 8 && h.biClrUsed == 0 { 256 } else { h.biClrUsed };
        let masks = if h.biCompression == BI_BITFIELDS.0 && h.biSize == 40 { 12 } else { 0 };
        let start = (h.biSize as usize).checked_add(masks)?.checked_add(colors as usize * 4)?;
        let stride = (w as usize).checked_mul(h.biBitCount as usize)?.div_ceil(32).checked_mul(4)?;
        let pixel_bytes = stride.checked_mul(rows as usize)?;
        if b.len() < start.checked_add(pixel_bytes)? {
            return None;
        }
        // Fast direct decode for standard uncompressed 24/32-bit BI_RGB DIBs without GDI HBITMAP roundtrip.
        if h.biCompression == BI_RGB.0 && matches!(h.biBitCount, 24 | 32) {
            let w_usize = w as usize;
            let h_usize = rows as usize;
            let top_down = h.biHeight < 0;
            let mut bgra = vec![0u8; w_usize.checked_mul(h_usize)?.checked_mul(4)?];
            let src = &b[start..start + pixel_bytes];
            for y in 0..h_usize {
                let src_y = if top_down { y } else { h_usize - 1 - y };
                let srow = &src[src_y * stride..src_y * stride + stride];
                let drow = &mut bgra[y * w_usize * 4..(y + 1) * w_usize * 4];
                if h.biBitCount == 24 {
                    for x in 0..w_usize {
                        let s = x * 3;
                        let d = x * 4;
                        drow[d] = srow[s];
                        drow[d + 1] = srow[s + 1];
                        drow[d + 2] = srow[s + 2];
                        drow[d + 3] = 255;
                    }
                } else {
                    drow.copy_from_slice(&srow[..w_usize * 4]);
                    for px in drow.chunks_exact_mut(4) {
                        px[3] = 255;
                    }
                }
            }
            return Some(Pixels { w: w as u32, h: rows, bgra });
        }
        let dc = GetDC(None);
        // V4/V5 headers contain masks beyond the first 40 bytes. Pass the full header.
        let bmp = CreateDIBitmap(dc, Some(b.as_ptr().cast()), CBM_INIT as u32, Some(b.as_ptr().add(start).cast()), Some(b.as_ptr().cast()), DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        let pixels = crate::image::from_hbitmap(bmp);
        let _ = DeleteObject(bmp.into());
        let mut p = pixels?;
        p.bgra.as_chunks_mut::<4>().0.iter_mut().for_each(|q| q[3] = 255);
        Some(p)
    }
}

/// The picture on white paper, from the bottom row up.
fn as_dib(p: &Pixels) -> Vec<u8> {
    let h = BITMAPINFOHEADER { biSize: 40, biWidth: p.w as i32, biHeight: p.h as i32, biPlanes: 1, biBitCount: 32, ..Default::default() };
    let mut b = Vec::with_capacity(40 + p.bgra.len());
    b.extend_from_slice(unsafe { std::slice::from_raw_parts(&h as *const _ as *const u8, 40) });
    for row in p.bgra.chunks_exact(p.w as usize * 4).rev() {
        b.extend(row.as_chunks::<4>().0.iter().flat_map(|q| {
            let rest = 255 - q[3];
            [q[0].saturating_add(rest), q[1].saturating_add(rest), q[2].saturating_add(rest), 255]
        }));
    }
    b
}
fn put(format: u32, data: &[u8]) -> bool {
    unsafe {
        let Ok(g) = GlobalAlloc(GMEM_MOVEABLE, data.len()) else { return false };
        let p = GlobalLock(g) as *mut u8;
        if p.is_null() {
            return false;
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
        let _ = GlobalUnlock(g);
        SetClipboardData(format, Some(HANDLE(g.0))).is_ok()
    }
}
pub fn write(owner: isize, c: &Clip) -> bool {
    unsafe {
        let Some(_open) = Open::new(owner) else { return false };
        let _ = EmptyClipboard();
        match c {
            Clip::Text(t) => put(CF_UNICODETEXT.0 as u32, &t.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect::<Vec<_>>()),
            Clip::Files(f) => {
                // DROPFILES: offset 20, unicode names, a double zero at the end.
                let mut b = vec![0u8; 20];
                b[0] = 20;
                b[16] = 1;
                b.extend(f.iter().flat_map(|f| f.encode_utf16().chain([0])).chain([0]).flat_map(u16::to_le_bytes));
                put(CF_HDROP.0 as u32, &b)
            }
            Clip::Image(p) => put(CF_DIB.0 as u32, &as_dib(p)),
            // Both, because half of all programs know only one of them.
            Clip::Png(b) => {
                let plain = crate::image::decode(b, 0).is_ok_and(|p| put(CF_DIB.0 as u32, &as_dib(&p)));
                put(RegisterClipboardFormatW(PNG), b) || plain
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn transparent_pictures_lie_on_white() {
        // Clear, half red (premultiplied), solid blue, above a row of black.
        let top = [[0, 0, 0, 0], [0, 0, 128, 128], [255, 0, 0, 255]];
        let p = Pixels { w: 3, h: 2, bgra: top.into_iter().chain([[0, 0, 0, 255]; 3]).flatten().collect() };
        let back = decode_dib(&as_dib(&p)).unwrap();
        let want = [[255, 255, 255, 255], [127, 127, 255, 255], [255, 0, 0, 255]];
        assert_eq!((back.w, back.h), (3, 2));
        assert_eq!(back.bgra, want.into_iter().chain([[0, 0, 0, 255]; 3]).flatten().collect::<Vec<u8>>());
    }

    fn make_24bit_dib(w: i32, h: i32, rows_bgr: &[&[[u8; 3]]]) -> Vec<u8> {
        let stride = (w as usize * 3 + 3) & !3;
        let hdr = BITMAPINFOHEADER {
            biSize: 40,
            biWidth: w,
            biHeight: h,
            biPlanes: 1,
            biBitCount: 24,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let mut out = vec![0u8; 40 + stride * rows_bgr.len()];
        out[..40].copy_from_slice(unsafe { std::slice::from_raw_parts(&hdr as *const _ as *const u8, 40) });
        for (y, row) in rows_bgr.iter().enumerate() {
            let dst = &mut out[40 + y * stride..40 + (y + 1) * stride];
            for (x, px) in row.iter().enumerate() {
                dst[x * 3..x * 3 + 3].copy_from_slice(px);
            }
        }
        out
    }

    #[test]
    fn decode_dib_24bit_bottom_up_and_top_down_with_padding() {
        let r0 = [[10, 20, 30], [40, 50, 60], [70, 80, 90]];
        let r1 = [[1, 2, 3], [4, 5, 6], [7, 8, 9]];
        // Bottom-up: row 0 in DIB is bottom row (r1), row 1 in DIB is top row (r0).
        let dib_bu = make_24bit_dib(3, 2, &[&r1, &r0]);
        let p_bu = decode_dib(&dib_bu).unwrap();
        assert_eq!((p_bu.w, p_bu.h), (3, 2));
        assert_eq!(
            p_bu.bgra,
            vec![
                10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255,
                1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255,
            ]
        );

        // Top-down: negative biHeight, row 0 in DIB is top row (r0).
        let dib_td = make_24bit_dib(3, -2, &[&r0, &r1]);
        let p_td = decode_dib(&dib_td).unwrap();
        assert_eq!(p_td.bgra, p_bu.bgra);

        // Truncated buffer must be rejected.
        assert!(decode_dib(&dib_bu[..dib_bu.len() - 1]).is_none());
    }
}

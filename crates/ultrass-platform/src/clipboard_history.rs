//! Low-RAM Clipboard History Store for the resident tray daemon.
//! - Loads pinned item headers from `%LOCALAPPDATA%\UltraSS\pano.sqlite3` lazily (no eager image blobs!)
//! - Caps in-memory unpinned payloads at 3 MiB, spilling larger unpinned images to temp files deleted on drop.
//! - Supports reading/writing Unicode text (+ HTML), PNG, CF_DIB, CF_DIBV5 and pasting to target HWND.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};
use ultrass_storage::pins::{delete_pin, insert_pin, load_pin_headers, read_pin_blob};
use ultrass_storage::settings::pins_db_path;
use windows::core::HSTRING;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows::Win32::System::Ole::{CF_DIB, CF_DIBV5, CF_UNICODETEXT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
    VIRTUAL_KEY, VK_CONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_RMENU, VK_RSHIFT, VK_RWIN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE,
};

const MAX_UNPINNED_ITEMS: usize = 100;
const MAX_RAM_BYTES: usize = 3 * 1024 * 1024; // 3 MiB in-RAM budget
const INLINE_THRESHOLD: usize = 256 * 1024; // >256 KiB unpinned spills to temp file
const MAX_SINGLE_ITEM_BYTES: usize = 48 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClipboardEntrySummary {
    pub id: u64,
    pub format: String,
    pub preview: String,
    pub byte_len: usize,
    pub pinned: bool,
}

#[derive(Clone, Debug)]
enum Payload {
    Inline(Vec<u8>),
    SpillFile(PathBuf),
    PinnedDb(i64),
}

struct ClipEntry {
    id: u64,
    format: String,
    preview: String,
    byte_len: usize,
    html: Option<Vec<u8>>,
    hash: Vec<u8>,
    pin_id: Option<i64>,
    payload: Payload,
}

pub struct ClipboardStore {
    db_path: PathBuf,
    spill_dir: PathBuf,
    next_id: u64,
    ram_bytes: usize,
    last_seq: u32,
    entries: Vec<ClipEntry>,
    fmt_html: u32,
    fmt_png: u32,
}

impl ClipboardStore {
    pub fn new() -> Self {
        let db_path = pins_db_path();
        let spill_dir = std::env::temp_dir().join(format!("UltraSS_Clip_{}", std::process::id()));
        let fmt_html = unsafe { RegisterClipboardFormatW(&HSTRING::from("HTML Format")) };
        let fmt_png = unsafe { RegisterClipboardFormatW(&HSTRING::from("PNG")) };
        let last_seq = unsafe { GetClipboardSequenceNumber() };

        let mut store = Self {
            db_path,
            spill_dir,
            next_id: 1,
            ram_bytes: 0,
            last_seq,
            entries: Vec::new(),
            fmt_html,
            fmt_png,
        };
        store.load_pins();
        store
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn load_pins(&mut self) {
        let Ok(headers) = load_pin_headers(&self.db_path) else {
            return;
        };
        for h in headers {
            let id = self.alloc_id();
            let preview = if h.format == "text" {
                let s = h
                    .text_data
                    .as_deref()
                    .map(|b| String::from_utf8_lossy(b).into_owned())
                    .unwrap_or_default();
                make_text_preview(&s)
            } else {
                format!("Görsel ({})", h.format.to_uppercase())
            };
            let hash = h.data_hash.unwrap_or_else(|| {
                if let Some(ref td) = h.text_data {
                    Sha256::digest(td).to_vec()
                } else {
                    format!("pin:{}", h.id).into_bytes()
                }
            });
            let payload = if h.format == "text" {
                if let Some(td) = h.text_data {
                    Payload::Inline(td)
                } else {
                    Payload::PinnedDb(h.id)
                }
            } else {
                Payload::PinnedDb(h.id)
            };
            self.entries.push(ClipEntry {
                id,
                format: h.format,
                preview,
                byte_len: h.byte_len,
                html: h.html,
                hash,
                pin_id: Some(h.id),
                payload,
            });
        }
    }

    /// Reads the current Windows clipboard and records it if new.
    pub fn on_clipboard_update(&mut self) {
        let seq = unsafe { GetClipboardSequenceNumber() };
        if seq == self.last_seq {
            return;
        }
        self.last_seq = seq;

        if let Some((format, data, html)) = self.read_clipboard_now() {
            self.remember_item(format, data, html);
        }
    }

    fn read_clipboard_now(&self) -> Option<(String, Vec<u8>, Option<Vec<u8>>)> {
        unsafe {
            let mut opened = false;
            for _ in 0..8 {
                if OpenClipboard(Some(HWND::default())).is_ok() {
                    opened = true;
                    break;
                }
                thread::sleep(Duration::from_millis(12));
            }
            if !opened {
                return None;
            }

            let result = (|| {
                // Priority 1: Unicode Text (+ optional HTML Format)
                if IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_ok() {
                    if let Some(raw) = read_format_bytes(CF_UNICODETEXT.0 as u32, 4 * 1024 * 1024) {
                        let u16s: Vec<u16> = raw
                            .chunks_exact(2)
                            .map(|c| u16::from_le_bytes([c[0], c[1]]))
                            .take_while(|&u| u != 0)
                            .collect();
                        let text = String::from_utf16_lossy(&u16s);
                        if !text.is_empty() {
                            let html = if self.fmt_html != 0
                                && IsClipboardFormatAvailable(self.fmt_html).is_ok()
                            {
                                read_format_bytes(self.fmt_html, 2 * 1024 * 1024)
                            } else {
                                None
                            };
                            return Some(("text".to_string(), text.into_bytes(), html));
                        }
                    }
                }
                // Priority 2: PNG
                if self.fmt_png != 0 && IsClipboardFormatAvailable(self.fmt_png).is_ok() {
                    if let Some(png) = read_format_bytes(self.fmt_png, MAX_SINGLE_ITEM_BYTES) {
                        return Some(("png".to_string(), png, None));
                    }
                }
                // Priority 3: CF_DIB
                if IsClipboardFormatAvailable(CF_DIB.0 as u32).is_ok() {
                    if let Some(dib) = read_format_bytes(CF_DIB.0 as u32, MAX_SINGLE_ITEM_BYTES) {
                        return Some(("dib".to_string(), dib, None));
                    }
                }
                // Priority 4: CF_DIBV5
                if IsClipboardFormatAvailable(CF_DIBV5.0 as u32).is_ok() {
                    if let Some(dib5) = read_format_bytes(CF_DIBV5.0 as u32, MAX_SINGLE_ITEM_BYTES) {
                        return Some(("dibv5".to_string(), dib5, None));
                    }
                }
                None
            })();

            let _ = CloseClipboard();
            result
        }
    }

    fn first_unpinned_index(&self) -> usize {
        self.entries
            .iter()
            .position(|e| e.pin_id.is_none())
            .unwrap_or(self.entries.len())
    }

    pub fn remember_item(&mut self, format: String, data: Vec<u8>, html: Option<Vec<u8>>) {
        if data.is_empty() {
            return;
        }
        let hash = Sha256::digest(&data).to_vec();
        // Deduplicate: if an unpinned identical item exists, move it to top of unpinned
        if let Some(pos) = self
            .entries
            .iter()
            .position(|e| e.format == format && e.hash == hash)
        {
            if self.entries[pos].pin_id.is_some() {
                return; // already pinned
            }
            let item = self.entries.remove(pos);
            let idx = self.first_unpinned_index();
            self.entries.insert(idx, item);
            return;
        }

        let id = self.alloc_id();
        let byte_len = data.len();
        let preview = if format == "text" {
            make_text_preview(&String::from_utf8_lossy(&data))
        } else {
            format!("Görsel ({})", format.to_uppercase())
        };

        let payload = if byte_len <= INLINE_THRESHOLD && self.ram_bytes + byte_len <= MAX_RAM_BYTES {
            self.ram_bytes += byte_len;
            Payload::Inline(data)
        } else {
            let _ = std::fs::create_dir_all(&self.spill_dir);
            let p = self.spill_dir.join(format!("item_{id}.bin"));
            if std::fs::write(&p, &data).is_ok() {
                Payload::SpillFile(p)
            } else {
                self.ram_bytes += byte_len;
                Payload::Inline(data)
            }
        };

        let idx = self.first_unpinned_index();
        self.entries.insert(
            idx,
            ClipEntry {
                id,
                format,
                preview,
                byte_len,
                html,
                hash,
                pin_id: None,
                payload,
            },
        );

        // Enforce max unpinned count
        let mut unpinned_count = self.entries.iter().filter(|e| e.pin_id.is_none()).count();
        while unpinned_count > MAX_UNPINNED_ITEMS {
            if let Some(pos) = self.entries.iter().rposition(|e| e.pin_id.is_none()) {
                let removed = self.entries.remove(pos);
                self.release_entry_resources(&removed);
                unpinned_count -= 1;
            } else {
                break;
            }
        }
    }

    fn release_entry_resources(&mut self, entry: &ClipEntry) {
        match &entry.payload {
            Payload::Inline(v) => {
                if entry.pin_id.is_none() {
                    self.ram_bytes = self.ram_bytes.saturating_sub(v.len());
                }
            }
            Payload::SpillFile(p) => {
                let _ = std::fs::remove_file(p);
            }
            Payload::PinnedDb(_) => {}
        }
    }

    fn load_entry_bytes(&self, entry: &ClipEntry) -> Option<Vec<u8>> {
        match &entry.payload {
            Payload::Inline(v) => Some(v.clone()),
            Payload::SpillFile(p) => std::fs::read(p).ok(),
            Payload::PinnedDb(pin_id) => read_pin_blob(&self.db_path, *pin_id).ok().flatten(),
        }
    }

    pub fn list_items(&self, hide_pinned: bool, query: &str) -> Vec<ClipboardEntrySummary> {
        let q = query.trim().to_lowercase();
        self.entries
            .iter()
            .filter(|e| !(hide_pinned && e.pin_id.is_some()))
            .filter(|e| {
                q.is_empty()
                    || e.preview.to_lowercase().contains(&q)
                    || e.format.to_lowercase().contains(&q)
            })
            .map(|e| ClipboardEntrySummary {
                id: e.id,
                format: e.format.clone(),
                preview: e.preview.clone(),
                byte_len: e.byte_len,
                pinned: e.pin_id.is_some(),
            })
            .collect()
    }

    pub fn toggle_pin(&mut self, entry_id: u64) -> bool {
        let Some(pos) = self.entries.iter().position(|e| e.id == entry_id) else {
            return false;
        };
        if let Some(pid) = self.entries[pos].pin_id {
            // Unpin: read payload & materialize inline/spill BEFORE deleting from SQLite to prevent data loss
            let Some(raw) = self.load_entry_bytes(&self.entries[pos]) else {
                return false;
            };
            let (new_payload, added_ram) =
                if raw.len() <= INLINE_THRESHOLD && self.ram_bytes + raw.len() <= MAX_RAM_BYTES {
                    let len = raw.len();
                    (Payload::Inline(raw), len)
                } else {
                    if std::fs::create_dir_all(&self.spill_dir).is_err() {
                        return false;
                    }
                    let p = self.spill_dir.join(format!("item_{}.bin", self.entries[pos].id));
                    if std::fs::write(&p, &raw).is_err() {
                        return false;
                    }
                    (Payload::SpillFile(p), 0)
                };

            if delete_pin(&self.db_path, pid).is_err() {
                if let Payload::SpillFile(ref p) = new_payload {
                    let _ = std::fs::remove_file(p);
                }
                return false;
            }
            let mut item = self.entries.remove(pos);
            item.pin_id = None;
            item.payload = new_payload;
            self.ram_bytes += added_ram;
            let idx = self.first_unpinned_index();
            self.entries.insert(idx, item);
            true
        } else {
            let Some(raw) = self.load_entry_bytes(&self.entries[pos]) else {
                return false;
            };
            let fmt = self.entries[pos].format.clone();
            let html = self.entries[pos].html.clone();
            let Ok((pin_id, hash)) = insert_pin(&self.db_path, &fmt, &raw, html.as_deref()) else {
                return false;
            };
            let mut item = self.entries.remove(pos);
            self.release_entry_resources(&item);
            item.pin_id = Some(pin_id);
            item.hash = hash;
            item.payload = if item.format == "text" {
                Payload::Inline(raw)
            } else {
                Payload::PinnedDb(pin_id)
            };
            self.entries.insert(0, item);
            true
        }
    }

    pub fn delete_entry(&mut self, entry_id: u64) -> bool {
        let Some(pos) = self.entries.iter().position(|e| e.id == entry_id) else {
            return false;
        };
        if let Some(pid) = self.entries[pos].pin_id {
            let _ = delete_pin(&self.db_path, pid);
        }
        let removed = self.entries.remove(pos);
        self.release_entry_resources(&removed);
        true
    }

    pub fn clear_unpinned(&mut self) {
        let mut kept = Vec::new();
        let old = std::mem::take(&mut self.entries);
        for e in old {
            if e.pin_id.is_some() {
                kept.push(e);
            } else {
                self.release_entry_resources(&e);
            }
        }
        self.entries = kept;
    }

    pub fn paste_entry(&mut self, entry_id: u64, target_hwnd: isize) -> bool {
        let Some(entry) = self.entries.iter().find(|e| e.id == entry_id) else {
            return false;
        };
        let Some(raw) = self.load_entry_bytes(entry) else {
            return false;
        };
        let fmt = entry.format.clone();
        let html = entry.html.clone();

        let wrote = self.write_to_clipboard(&fmt, &raw, html.as_deref());
        if !wrote {
            return false;
        }
        self.last_seq = unsafe { GetClipboardSequenceNumber() };

        if target_hwnd != 0 {
            thread::spawn(move || {
                paste_into_target_hwnd(target_hwnd);
            });
        }
        true
    }

    fn write_to_clipboard(&self, fmt: &str, data: &[u8], html: Option<&[u8]>) -> bool {
        unsafe {
            let owner = crate::clipboard::clipboard_owner_hwnd();
            let mut opened = false;
            for _ in 0..10 {
                if OpenClipboard(owner).is_ok() {
                    opened = true;
                    break;
                }
                thread::sleep(Duration::from_millis(15));
            }
            if !opened {
                return false;
            }
            let ok = (|| {
                if EmptyClipboard().is_err() {
                    return false;
                }
                match fmt {
                    "text" => {
                        let s = String::from_utf8_lossy(data);
                        let mut wide: Vec<u16> = s.encode_utf16().collect();
                        wide.push(0);
                        let bytes = std::slice::from_raw_parts(
                            wide.as_ptr() as *const u8,
                            wide.len() * 2,
                        );
                        if !set_clipboard_format_bytes(CF_UNICODETEXT.0 as u32, bytes) {
                            return false;
                        }
                        if let Some(h) = html {
                            if self.fmt_html != 0 {
                                let _ = set_clipboard_format_bytes(self.fmt_html, h);
                            }
                        }
                        true
                    }
                    "png" if self.fmt_png != 0 => set_clipboard_format_bytes(self.fmt_png, data),
                    "dib" => set_clipboard_format_bytes(CF_DIB.0 as u32, data),
                    "dibv5" => set_clipboard_format_bytes(CF_DIBV5.0 as u32, data),
                    _ => false,
                }
            })();
            let _ = CloseClipboard();
            ok
        }
    }
}

impl Drop for ClipboardStore {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.spill_dir);
    }
}

fn make_text_preview(s: &str) -> String {
    let cleaned: String = s
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    let mut out: String = cleaned.chars().take(120).collect();
    if cleaned.chars().count() > 120 {
        out.push('…');
    }
    if out.is_empty() {
        "(Boş metin)".to_string()
    } else {
        out
    }
}

unsafe fn read_format_bytes(format: u32, max_bytes: usize) -> Option<Vec<u8>> {
    let handle = GetClipboardData(format).ok()?;
    let hglobal = HGLOBAL(handle.0);
    let size = GlobalSize(hglobal);
    if size == 0 || size > max_bytes {
        return None;
    }
    let ptr = GlobalLock(hglobal);
    if ptr.is_null() {
        return None;
    }
    let mut out = vec![0u8; size];
    std::ptr::copy_nonoverlapping(ptr as *const u8, out.as_mut_ptr(), size);
    let _ = GlobalUnlock(hglobal);
    Some(out)
}

unsafe fn set_clipboard_format_bytes(format: u32, bytes: &[u8]) -> bool {
    let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes.len()) else {
        return false;
    };
    let ptr = GlobalLock(hmem);
    if ptr.is_null() {
        let _ = GlobalFree(Some(hmem));
        return false;
    }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
    let _ = GlobalUnlock(hmem);
    if SetClipboardData(format, Some(HANDLE(hmem.0))).is_err() {
        let _ = GlobalFree(Some(hmem));
        return false;
    }
    true
}

/// Restores focus to `target_hwnd`, waits briefly for modifier keys to be released, and sends Ctrl+V.
pub fn paste_into_target_hwnd(target_hwnd: isize) {
    unsafe {
        let hwnd = HWND(target_hwnd as *mut _);
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
        let focus_deadline = Instant::now() + Duration::from_millis(160);
        let mut focused = GetForegroundWindow() == hwnd;
        while !focused && Instant::now() < focus_deadline {
            thread::sleep(Duration::from_millis(12));
            focused = GetForegroundWindow() == hwnd;
        }
        if !focused {
            return;
        }
        let deadline = Instant::now() + Duration::from_millis(180);
        let mods = [
            VK_LWIN.0 as i32,
            VK_RWIN.0 as i32,
            VK_LMENU.0 as i32,
            VK_RMENU.0 as i32,
            VK_LSHIFT.0 as i32,
            VK_RSHIFT.0 as i32,
        ];
        while Instant::now() < deadline {
            if mods.iter().all(|&vk| (GetAsyncKeyState(vk) as u16 & 0x8000) == 0) {
                break;
            }
            thread::sleep(Duration::from_millis(12));
        }
        thread::sleep(Duration::from_millis(30));

        let key = |vk: u16, up: bool| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    dwFlags: if up { KEYEVENTF_KEYUP } else { Default::default() },
                    ..Default::default()
                },
            },
        };
        let inputs = [
            key(VK_CONTROL.0, false),
            key(b'V' as u16, false),
            key(b'V' as u16, true),
            key(VK_CONTROL.0, true),
        ];
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

pub fn ensure_spill_dir_clean(path: &Path) {
    let _ = std::fs::remove_dir_all(path);
}

//! Read-only migration of UltraSS pins. Keep the same newest-first order as
//! the old clipboard window. The caller owns persistence and migration markers.
use crate::clipboard::decode_dib;
use crate::image::Pixels;
use crate::sqlite::{Db, RawRow};
use std::ffi::CStr;
use std::path::Path;

#[derive(Clone, Debug, PartialEq)]
pub enum LegacyPinKind {
    Text(String),
    Png(Vec<u8>),
    Image(Pixels),
}

#[derive(Clone, Debug, PartialEq)]
pub struct LegacyPin {
    pub kind: LegacyPinKind,
    /// Zero means the legacy schema did not store a timestamp.
    pub at: i64,
}

fn select_pins(columns: &[Vec<String>]) -> Option<&'static CStr> {
    let has = |name: &str| columns.iter().any(|row| row.get(1).is_some_and(|col| col.eq_ignore_ascii_case(name)));
    let dated = has("created_at");
    if has("format") && has("data") {
        // UltraSS uses id INTEGER PRIMARY KEY, format, data, html and optionally data_hash.
        Some(if dated { c"SELECT format, data, created_at FROM pins ORDER BY id DESC" } else { c"SELECT format, data, 0 FROM pins ORDER BY id DESC" })
    } else if has("kind") && has("text_val") && has("blob_val") {
        Some(if dated {
            c"SELECT kind, CASE WHEN lower(kind)='text' THEN text_val ELSE blob_val END, created_at FROM pins ORDER BY rowid DESC"
        } else {
            c"SELECT kind, CASE WHEN lower(kind)='text' THEN text_val ELSE blob_val END, 0 FROM pins ORDER BY rowid DESC"
        })
    } else {
        None
    }
}

fn decode_pin(row: RawRow) -> Option<LegacyPin> {
    let [Some(format), Some(data), timestamp]: [_; 3] = row.try_into().ok()? else { return None };
    if data.is_empty() {
        return None;
    }
    let kind = match format.to_ascii_lowercase().as_slice() {
        b"text" => LegacyPinKind::Text(String::from_utf8(data).ok()?),
        b"png" => LegacyPinKind::Png(data),
        b"dib" | b"dibv5" => LegacyPinKind::Image(decode_dib(&data)?),
        _ => return None,
    };
    let at = timestamp.as_deref().and_then(|bytes| std::str::from_utf8(bytes).ok()?.parse().ok()).unwrap_or(0);
    Some(LegacyPin { kind, at })
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LegacyPinLoad {
    pub pins: Vec<LegacyPin>,
    pub failed: usize,
}

pub fn load_legacy_pins_checked(db_path: &Path) -> std::result::Result<LegacyPinLoad, &'static str> {
    if !db_path.is_file() {
        return Ok(LegacyPinLoad::default());
    }
    let db = Db::open(db_path).ok_or("failed to open legacy pins db")?;
    let columns = db.rows(c"PRAGMA table_info(pins)", 0).ok_or("failed to inspect legacy pins schema")?;
    if columns.is_empty() {
        return Ok(LegacyPinLoad::default());
    }
    let Some(sql) = select_pins(&columns) else {
        return Err("unknown legacy pins schema");
    };
    let rows = db.raw_rows(sql, 0).ok_or("failed to query legacy pins")?;
    let mut pins = Vec::with_capacity(rows.len());
    let mut failed = 0usize;
    for row in rows {
        match decode_pin(row) {
            Some(pin) => pins.push(pin),
            None => failed += 1,
        }
    }
    Ok(LegacyPinLoad { pins, failed })
}

pub fn load_legacy_pins(db_path: &Path) -> Vec<LegacyPin> {
    load_legacy_pins_checked(db_path).map(|r| r.pins).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    // Use a CTE in the read-only, in-memory database, exercising the real
    // projection, ORDER BY and binary conversion without a user database.
    fn fixture(columns: &[&str], values: &str) -> Vec<LegacyPin> {
        let db = Db::open(Path::new(":memory:")).unwrap();
        let schema = columns.iter().map(|name| vec![String::new(), name.to_string()]).collect::<Vec<_>>();
        let select = select_pins(&schema).unwrap().to_str().unwrap();
        let sql = CString::new(format!("WITH pins({}) AS (VALUES {values}) {select}", columns.join(","))).unwrap();
        db.raw_rows(&sql, 0).unwrap().into_iter().filter_map(decode_pin).collect()
    }

    #[test]
    fn ultrass_preserves_descending_ids_and_binary_data() {
        let pins = fixture(&["id", "format", "data", "html"], "(1,'text','İş',NULL),(4,'text',x'ff',NULL),(2,'dib',x'01',NULL),(5,'png',x'89504e470d0a1a0a00ff',NULL),(3,'text',NULL,NULL)");
        assert_eq!(pins, [LegacyPin { kind: LegacyPinKind::Png(b"\x89PNG\r\n\x1a\n\0\xff".to_vec()), at: 0 }, LegacyPin { kind: LegacyPinKind::Text("İş".into()), at: 0 },]);
    }

    #[test]
    fn split_columns_and_missing_table() {
        assert!(select_pins(&[]).is_none());
        assert!(load_legacy_pins(Path::new("")).is_empty());
        let pins = fixture(&["rowid", "kind", "text_val", "blob_val", "created_at"], "(2,'text','Kayıt',NULL,1710000000),(1,'other',NULL,x'00',0)");
        assert_eq!(pins, [LegacyPin { kind: LegacyPinKind::Text("Kayıt".into()), at: 1710000000 }]);
    }

    #[test]
    fn packed_dib_and_v5_use_their_own_header_size() {
        for (format, size) in [("dib", 40u32), ("dibv5", 124)] {
            let mut data = vec![0; size as usize];
            data[..4].copy_from_slice(&size.to_le_bytes());
            data[4..8].copy_from_slice(&1i32.to_le_bytes());
            data[8..12].copy_from_slice(&(-1i32).to_le_bytes());
            data[12..14].copy_from_slice(&1u16.to_le_bytes());
            data[14..16].copy_from_slice(&32u16.to_le_bytes());
            if size == 124 {
                data[56..60].copy_from_slice(&0x73524742u32.to_le_bytes()); // LCS_sRGB
            }
            data.extend_from_slice(&[255, 0, 0, 255]);
            let pin = decode_pin(vec![Some(format.as_bytes().to_vec()), Some(data), None]).unwrap();
            assert_eq!(pin.kind, LegacyPinKind::Image(Pixels { w: 1, h: 1, bgra: vec![255, 0, 0, 255] }));
        }
    }
}

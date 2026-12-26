//! 100% schema-compatible SQLite storage for `%LOCALAPPDATA%\UltraSS\pano.sqlite3`.
//! Binary image blobs are NEVER eagerly loaded into RAM — only metadata headers are queried.

use crate::StorageError;
use rusqlite::{params, Connection};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::path::Path;

#[derive(Clone, Debug)]
pub struct PinHeader {
    pub id: i64,
    pub format: String,
    pub text_data: Option<Vec<u8>>,
    pub byte_len: usize,
    pub html: Option<Vec<u8>>,
    pub data_hash: Option<Vec<u8>>,
}

fn ensure_pins_schema(conn: &Connection) -> Result<(), StorageError> {
    conn.execute(
        "CREATE TABLE IF NOT EXISTS pins (
            id INTEGER PRIMARY KEY,
            format TEXT,
            data BLOB,
            html BLOB,
            data_hash BLOB
        )",
        [],
    )?;
    let mut stmt = conn.prepare("PRAGMA table_info(pins)")?;
    let cols: HashSet<String> = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .filter_map(|r| r.ok())
        .collect();
    if !cols.contains("data_hash") {
        conn.execute("ALTER TABLE pins ADD COLUMN data_hash BLOB", [])?;
    }
    Ok(())
}

pub fn load_pin_headers(db_path: &Path) -> Result<Vec<PinHeader>, StorageError> {
    if !db_path.is_file() {
        return Ok(Vec::new());
    }
    let conn = Connection::open(db_path)?;
    let mut col_stmt = conn.prepare("PRAGMA table_info(pins)")?;
    let cols: HashSet<String> = col_stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .filter_map(|r| r.ok())
        .collect();
    if cols.is_empty() {
        return Ok(Vec::new());
    }
    let sql = if cols.contains("data_hash") {
        "SELECT id, format, CASE WHEN format='text' THEN data ELSE NULL END, LENGTH(data), html, data_hash FROM pins ORDER BY id DESC"
    } else {
        "SELECT id, format, CASE WHEN format='text' THEN data ELSE NULL END, LENGTH(data), html, NULL FROM pins ORDER BY id DESC"
    };
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map([], |row| {
        let id: i64 = row.get(0)?;
        let format: String = row.get(1)?;
        let text_data: Option<Vec<u8>> = row.get(2)?;
        let byte_len: i64 = row.get::<_, Option<i64>>(3)?.unwrap_or(0);
        let html: Option<Vec<u8>> = row.get(4)?;
        let data_hash: Option<Vec<u8>> = row.get(5)?;
        Ok(PinHeader {
            id,
            format,
            text_data,
            byte_len: byte_len.max(0) as usize,
            html,
            data_hash,
        })
    })?;
    let mut out = Vec::new();
    for r in rows.flatten() {
        if matches!(r.format.as_str(), "text" | "png" | "dib" | "dibv5") {
            out.push(r);
        }
    }
    Ok(out)
}

pub fn read_pin_blob(db_path: &Path, pin_id: i64) -> Result<Option<Vec<u8>>, StorageError> {
    if !db_path.is_file() {
        return Ok(None);
    }
    let conn = Connection::open(db_path)?;
    let mut stmt = conn.prepare("SELECT data FROM pins WHERE id = ?1")?;
    let mut rows = stmt.query(params![pin_id])?;
    if let Some(row) = rows.next()? {
        Ok(row.get::<_, Option<Vec<u8>>>(0)?)
    } else {
        Ok(None)
    }
}

pub fn insert_pin(
    db_path: &Path,
    format: &str,
    data: &[u8],
    html: Option<&[u8]>,
) -> Result<(i64, Vec<u8>), StorageError> {
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let conn = Connection::open(db_path)?;
    conn.execute_batch("PRAGMA secure_delete = ON;")?;
    ensure_pins_schema(&conn)?;
    let hash = Sha256::digest(data).to_vec();
    conn.execute(
        "INSERT INTO pins (format, data, html, data_hash) VALUES (?1, ?2, ?3, ?4)",
        params![format, data, html, &hash],
    )?;
    Ok((conn.last_insert_rowid(), hash))
}

pub fn delete_pin(db_path: &Path, pin_id: i64) -> Result<(), StorageError> {
    if !db_path.is_file() {
        return Ok(());
    }
    let conn = Connection::open(db_path)?;
    conn.execute_batch("PRAGMA secure_delete = ON;")?;
    conn.execute("DELETE FROM pins WHERE id = ?1", params![pin_id])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_roundtrip_and_migration() {
        let tmp = std::env::temp_dir().join(format!("ultrass_pins_test_{}.sqlite3", std::process::id()));
        let _ = std::fs::remove_file(&tmp);

        // Simulate legacy DB without data_hash
        {
            let conn = Connection::open(&tmp).unwrap();
            conn.execute(
                "CREATE TABLE pins (id INTEGER PRIMARY KEY, format TEXT, data BLOB, html BLOB)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO pins (format, data, html) VALUES ('text', ?1, NULL)",
                params![b"Merhaba \xc4\x9f\xc3\xbc\xc5\x9fi\xc3\xb6\xc3\xa7".as_slice()],
            )
            .unwrap();
        }

        let headers = load_pin_headers(&tmp).unwrap();
        assert_eq!(headers.len(), 1);
        assert_eq!(headers[0].format, "text");
        assert!(headers[0].data_hash.is_none());

        // Insert binary PNG pin -> triggers migration + SHA-256
        let fake_png = vec![0x89, b'P', b'N', b'G', 1, 2, 3, 4, 5, 6];
        let (pin_id, hash) = insert_pin(&tmp, "png", &fake_png, None).unwrap();
        assert_eq!(hash.len(), 32);

        let headers2 = load_pin_headers(&tmp).unwrap();
        assert_eq!(headers2.len(), 2);
        // Most recent first (ORDER BY id DESC)
        assert_eq!(headers2[0].id, pin_id);
        assert_eq!(headers2[0].format, "png");
        assert!(headers2[0].text_data.is_none(), "binary blob must not be loaded in header");
        assert_eq!(headers2[0].byte_len, fake_png.len());
        assert_eq!(headers2[0].data_hash.as_deref(), Some(hash.as_slice()));

        let blob = read_pin_blob(&tmp, pin_id).unwrap().unwrap();
        assert_eq!(blob, fake_png);

        delete_pin(&tmp, pin_id).unwrap();
        assert_eq!(load_pin_headers(&tmp).unwrap().len(), 1);
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn real_user_pano_sqlite3_headers_load_safely() {
        let p = crate::settings::pins_db_path();
        if p.is_file() {
            let headers = load_pin_headers(&p).expect("load real pano.sqlite3 headers");
            println!("Real pano.sqlite3 pin headers loaded: {}", headers.len());
        }
    }
}

use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::error::CoreResult;

/// Parsing lifecycle state stored per indexed file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParseStatus {
    Pending,
    Indexed,
    Skipped,
    Failed,
}

impl ParseStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            ParseStatus::Pending => "pending",
            ParseStatus::Indexed => "indexed",
            ParseStatus::Skipped => "skipped",
            ParseStatus::Failed => "failed",
        }
    }

    pub fn from_db(value: &str) -> Self {
        match value {
            "indexed" => ParseStatus::Indexed,
            "skipped" => ParseStatus::Skipped,
            "failed" => ParseStatus::Failed,
            _ => ParseStatus::Pending,
        }
    }
}

/// File metadata tracked in SQLite WAL storage for incremental updates and deduplication.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileMeta {
    pub path: String,
    pub file_id: Option<String>,
    pub volume_serial: Option<u64>,
    pub last_usn: Option<i64>,
    pub size: u64,
    pub mtime: i64,
    pub content_hash: String,
    pub parse_status: ParseStatus,
    pub error_msg: Option<String>,
    pub updated_at: i64,
}

/// Aggregate index metadata statistics.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MetadataStats {
    pub total_files: u64,
    pub indexed_files: u64,
    pub skipped_files: u64,
    pub failed_files: u64,
    pub pending_files: u64,
    pub total_bytes: u64,
    pub last_usn: Option<i64>,
}

/// SQLite-backed metadata store configured with WAL mode for concurrent read + single writer.
pub struct MetadataStore {
    conn: Connection,
}

impl MetadataStore {
    pub fn open(db_path: &Path) -> CoreResult<Self> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let conn = Connection::open(db_path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "busy_timeout", 5000)?;

        let store = Self { conn };
        store.init_schema()?;
        Ok(store)
    }

    fn init_schema(&self) -> CoreResult<()> {
        self.conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS files (
                path          TEXT PRIMARY KEY,
                file_id       TEXT,
                volume_serial INTEGER,
                last_usn      INTEGER,
                size          INTEGER NOT NULL,
                mtime         INTEGER NOT NULL,
                content_hash  TEXT NOT NULL,
                parse_status  TEXT NOT NULL,
                error_msg     TEXT,
                updated_at    INTEGER NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_files_file_id
                ON files (volume_serial, file_id);

            CREATE INDEX IF NOT EXISTS idx_files_status
                ON files (parse_status);

            CREATE TABLE IF NOT EXISTS journal_state (
                volume_serial INTEGER PRIMARY KEY,
                journal_id    INTEGER NOT NULL,
                last_usn      INTEGER NOT NULL,
                updated_at    INTEGER NOT NULL
            );
            "#,
        )?;
        Ok(())
    }

    pub fn upsert_file(&self, meta: &FileMeta) -> CoreResult<()> {
        self.conn.execute(
            r#"
            INSERT INTO files (
                path, file_id, volume_serial, last_usn, size, mtime,
                content_hash, parse_status, error_msg, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
            ON CONFLICT(path) DO UPDATE SET
                file_id       = excluded.file_id,
                volume_serial = excluded.volume_serial,
                last_usn      = excluded.last_usn,
                size          = excluded.size,
                mtime         = excluded.mtime,
                content_hash  = excluded.content_hash,
                parse_status  = excluded.parse_status,
                error_msg     = excluded.error_msg,
                updated_at    = excluded.updated_at
            "#,
            params![
                meta.path,
                meta.file_id,
                meta.volume_serial.map(|v| v as i64),
                meta.last_usn,
                meta.size as i64,
                meta.mtime,
                meta.content_hash,
                meta.parse_status.as_str(),
                meta.error_msg,
                meta.updated_at,
            ],
        )?;
        Ok(())
    }

    pub fn get_file(&self, path: &str) -> CoreResult<Option<FileMeta>> {
        let row = self
            .conn
            .query_row(
                r#"
                SELECT path, file_id, volume_serial, last_usn, size, mtime,
                       content_hash, parse_status, error_msg, updated_at
                FROM files WHERE path = ?1
                "#,
                params![path],
                |r| {
                    let volume_serial: Option<i64> = r.get(2)?;
                    let size: i64 = r.get(4)?;
                    let status_str: String = r.get(7)?;
                    Ok(FileMeta {
                        path: r.get(0)?,
                        file_id: r.get(1)?,
                        volume_serial: volume_serial.map(|v| v as u64),
                        last_usn: r.get(3)?,
                        size: size.max(0) as u64,
                        mtime: r.get(5)?,
                        content_hash: r.get(6)?,
                        parse_status: ParseStatus::from_db(&status_str),
                        error_msg: r.get(8)?,
                        updated_at: r.get(9)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn delete_file(&self, path: &str) -> CoreResult<bool> {
        let affected = self
            .conn
            .execute("DELETE FROM files WHERE path = ?1", params![path])?;
        Ok(affected > 0)
    }

    /// Returns true if the file needs re-indexing based on size and modification time.
    pub fn needs_reindex(&self, path: &str, size: u64, mtime: i64) -> CoreResult<bool> {
        match self.get_file(path)? {
            Some(existing) => Ok(existing.size != size
                || existing.mtime != mtime
                || existing.parse_status == ParseStatus::Pending),
            None => Ok(true),
        }
    }

    /// Saves the latest NTFS USN Journal checkpoint for a volume.
    pub fn save_journal_state(
        &self,
        volume_serial: u64,
        journal_id: u64,
        last_usn: i64,
        updated_at: i64,
    ) -> CoreResult<()> {
        self.conn.execute(
            r#"
            INSERT INTO journal_state (volume_serial, journal_id, last_usn, updated_at)
            VALUES (?1, ?2, ?3, ?4)
            ON CONFLICT(volume_serial) DO UPDATE SET
                journal_id = excluded.journal_id,
                last_usn   = excluded.last_usn,
                updated_at = excluded.updated_at
            "#,
            params![volume_serial as i64, journal_id as i64, last_usn, updated_at],
        )?;
        Ok(())
    }

    /// Loads the saved `(journal_id, last_usn)` checkpoint for a volume.
    pub fn load_journal_state(&self, volume_serial: u64) -> CoreResult<Option<(u64, i64)>> {
        let row = self
            .conn
            .query_row(
                "SELECT journal_id, last_usn FROM journal_state WHERE volume_serial = ?1",
                params![volume_serial as i64],
                |r| {
                    let jid: i64 = r.get(0)?;
                    let usn: i64 = r.get(1)?;
                    Ok((jid as u64, usn))
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn stats(&self) -> CoreResult<MetadataStats> {
        let mut s = MetadataStats::default();
        self.conn.query_row(
            r#"
            SELECT
                COUNT(*),
                SUM(CASE WHEN parse_status = 'indexed' THEN 1 ELSE 0 END),
                SUM(CASE WHEN parse_status = 'skipped' THEN 1 ELSE 0 END),
                SUM(CASE WHEN parse_status = 'failed'  THEN 1 ELSE 0 END),
                SUM(CASE WHEN parse_status = 'pending' THEN 1 ELSE 0 END),
                COALESCE(SUM(size), 0),
                MAX(last_usn)
            FROM files
            "#,
            [],
            |r| {
                s.total_files = r.get::<_, i64>(0)?.max(0) as u64;
                s.indexed_files = r.get::<_, Option<i64>>(1)?.unwrap_or(0).max(0) as u64;
                s.skipped_files = r.get::<_, Option<i64>>(2)?.unwrap_or(0).max(0) as u64;
                s.failed_files = r.get::<_, Option<i64>>(3)?.unwrap_or(0).max(0) as u64;
                s.pending_files = r.get::<_, Option<i64>>(4)?.unwrap_or(0).max(0) as u64;
                s.total_bytes = r.get::<_, i64>(5)?.max(0) as u64;
                s.last_usn = r.get(6)?;
                Ok(())
            },
        )?;
        Ok(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn wal_store_roundtrip() {
        let dir = tempdir().unwrap();
        let store = MetadataStore::open(&dir.path().join("meta.db")).unwrap();

        let meta = FileMeta {
            path: "C:\\docs\\hello.txt".to_string(),
            file_id: Some("0001000000001234".to_string()),
            volume_serial: Some(0x1234_5678),
            last_usn: Some(4096),
            size: 128,
            mtime: 1_700_000_000,
            content_hash: "deadbeef".to_string(),
            parse_status: ParseStatus::Indexed,
            error_msg: None,
            updated_at: 1_700_000_001,
        };
        store.upsert_file(&meta).unwrap();
        assert!(!store.needs_reindex(&meta.path, 128, 1_700_000_000).unwrap());
        assert!(store.needs_reindex(&meta.path, 256, 1_700_000_000).unwrap());

        let stats = store.stats().unwrap();
        assert_eq!(stats.indexed_files, 1);
        assert_eq!(stats.total_bytes, 128);
        assert_eq!(stats.last_usn, Some(4096));

        assert!(store.delete_file(&meta.path).unwrap());
        assert!(store.get_file(&meta.path).unwrap().is_none());
    }
}

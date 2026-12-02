use crate::crypto::SecretBox;
use crate::data_dir::{DB_FILE, DataDirSource, RetrievalMode};
use crate::migrations::run_migrations;
use anyhow::{Context, Result, anyhow};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectDto {
    pub id: i64,
    pub name: String,
    pub created_at: i64,
    pub folders_updated_at: i64,
    pub last_synced_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchedFolderDto {
    pub id: i64,
    pub project_id: i64,
    pub path: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageStatsDto {
    pub data_dir: String,
    pub db_path: String,
    pub db_bytes: u64,
    pub wal_bytes: u64,
    pub shm_bytes: u64,
    pub models_bytes: u64,
    pub backups_bytes: u64,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactResultDto {
    pub before_bytes: u64,
    pub after_bytes: u64,
    pub reclaimed_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageStatusDto {
    pub data_dir: String,
    pub db_path: String,
    pub source: DataDirSource,
    pub retrieval_mode: RetrievalMode,
    pub migrations_applied: usize,
    pub project_count: i64,
    pub document_count: i64,
    pub chunk_count: i64,
    pub total_bytes: u64,
}

pub struct RocketDb {
    conn: Connection,
    data_dir: PathBuf,
    db_path: PathBuf,
    source: DataDirSource,
    retrieval_mode: RetrievalMode,
    migrations_applied: usize,
    secrets: Option<SecretBox>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Applies staged `.import-pending` swap before opening SQLite (matches `src/db/client.ts`).
fn apply_pending_import(db_path: &Path) -> Result<()> {
    let pending = PathBuf::from(format!("{}.import-pending", db_path.display()));
    if !pending.is_file() {
        return Ok(());
    }
    if db_path.is_file() {
        let backup = PathBuf::from(format!("{}.bak-{}", db_path.display(), now_ms()));
        fs::rename(db_path, &backup)
            .with_context(|| format!("backing up {} before import swap", db_path.display()))?;
    }
    for suffix in ["-wal", "-shm"] {
        let sidecar = PathBuf::from(format!("{}{suffix}", db_path.display()));
        let _ = fs::remove_file(sidecar);
    }
    fs::rename(&pending, db_path)
        .with_context(|| format!("activating imported DB {}", db_path.display()))?;
    Ok(())
}

impl RocketDb {
    /// Opens `<data_dir>/rocket-rag.db` with strict lightweight memory PRAGMAs
    /// (8 MB page cache cap, `mmap_size = 0`, WAL mode, FK enforcement) and runs
    /// Drizzle-compatible migrations `0000`–`0023` + `chunks_fts`.
    pub fn open(
        data_dir: PathBuf,
        source: DataDirSource,
        retrieval_mode: RetrievalMode,
    ) -> Result<Self> {
        fs::create_dir_all(&data_dir)
            .with_context(|| format!("creating data directory {}", data_dir.display()))?;
        let db_path = data_dir.join(DB_FILE);
        apply_pending_import(&db_path)?;

        let mut conn = Connection::open(&db_path)
            .with_context(|| format!("opening SQLite DB {}", db_path.display()))?;

        // Lightweight RAM & concurrency discipline:
        // - WAL mode for concurrent reads (e.g., rocket-mcp / rocket-embed)
        // - 8 MB page cache cap (-8000 KiB) and mmap_size = 0 to prevent RSS bloat
        // - temp_store = FILE so large sorts stay off heap
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 30000;
             PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA cache_size = -8000;
             PRAGMA mmap_size = 0;
             PRAGMA temp_store = FILE;",
        )
        .context("applying SQLite pragmas")?;

        let migrations_applied = run_migrations(&mut conn)?;

        let db = Self {
            conn,
            data_dir,
            db_path,
            source,
            retrieval_mode,
            migrations_applied,
            secrets: None,
        };

        // Record chosen retrieval mode in app_settings if absent.
        if db.get_setting("retrieval_mode")?.is_none() {
            db.set_setting("retrieval_mode", retrieval_mode.as_str())?;
        }
        Ok(db)
    }

    /// Lightweight WAL connection to an already-migrated database.
    /// Executes zero DDL or write statements so concurrent readers never contend
    /// with a background sync transaction.
    pub fn open_existing(
        data_dir: PathBuf,
        source: DataDirSource,
        retrieval_mode: RetrievalMode,
    ) -> Result<Self> {
        let db_path = data_dir.join(DB_FILE);
        let conn = Connection::open(&db_path)
            .with_context(|| format!("opening SQLite DB {}", db_path.display()))?;
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 30000;
             PRAGMA synchronous = NORMAL;
             PRAGMA cache_size = -8000;
             PRAGMA mmap_size = 0;
             PRAGMA temp_store = FILE;",
        )
        .context("applying SQLite read/write pragmas")?;

        Ok(Self {
            conn,
            data_dir,
            db_path,
            source,
            retrieval_mode,
            migrations_applied: 0,
            secrets: None,
        })
    }

    pub fn coords(&self) -> (PathBuf, DataDirSource, RetrievalMode) {
        (self.data_dir.clone(), self.source, self.retrieval_mode)
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    pub fn conn_mut(&mut self) -> &mut Connection {
        &mut self.conn
    }

    pub fn secrets(&mut self) -> Result<&SecretBox> {
        if self.secrets.is_none() {
            self.secrets = Some(SecretBox::open_for_dir(&self.data_dir)?);
        }
        Ok(self.secrets.as_ref().unwrap())
    }

    pub fn status(&self) -> Result<StorageStatusDto> {
        let project_count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM projects", [], |r| r.get(0))?;
        let document_count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM documents WHERE deleted_at IS NULL",
            [],
            |r| r.get(0),
        )?;
        let chunk_count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM chunks c JOIN documents d ON d.id = c.document_id WHERE d.deleted_at IS NULL",
            [],
            |r| r.get(0),
        )?;
        let stats = self.storage_stats();
        Ok(StorageStatusDto {
            data_dir: self.data_dir.to_string_lossy().into_owned(),
            db_path: self.db_path.to_string_lossy().into_owned(),
            source: self.source,
            retrieval_mode: self.retrieval_mode,
            migrations_applied: self.migrations_applied,
            project_count,
            document_count,
            chunk_count,
            total_bytes: stats.total_bytes,
        })
    }

    pub fn storage_stats(&self) -> StorageStatsDto {
        let db_bytes = file_len(&self.db_path);
        let wal_bytes = file_len(&PathBuf::from(format!("{}-wal", self.db_path.display())));
        let shm_bytes = file_len(&PathBuf::from(format!("{}-shm", self.db_path.display())));
        let models_bytes = dir_size(&self.data_dir.join("models"));
        let backups_bytes = backups_size(&self.data_dir, DB_FILE);
        let total_bytes = db_bytes + wal_bytes + shm_bytes + models_bytes + backups_bytes;
        StorageStatsDto {
            data_dir: self.data_dir.to_string_lossy().into_owned(),
            db_path: self.db_path.to_string_lossy().into_owned(),
            db_bytes,
            wal_bytes,
            shm_bytes,
            models_bytes,
            backups_bytes,
            total_bytes,
        }
    }

    pub fn compact(&self) -> Result<CompactResultDto> {
        let before = self.storage_stats();
        let before_bytes = before.db_bytes + before.wal_bytes + before.shm_bytes;
        self.conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM;")
            .context("compacting SQLite database")?;
        let after = self.storage_stats();
        let after_bytes = after.db_bytes + after.wal_bytes + after.shm_bytes;
        Ok(CompactResultDto {
            before_bytes,
            after_bytes,
            reclaimed_bytes: before_bytes.saturating_sub(after_bytes),
        })
    }

    // ---- app_settings ----

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT value FROM app_settings WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()
            .context("reading app_settings")
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO app_settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )
            .context("writing app_settings")?;
        Ok(())
    }

    pub fn delete_setting(&self, key: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM app_settings WHERE key = ?1", params![key])
            .context("deleting app_settings")?;
        Ok(())
    }

    // ---- projects ----

    pub fn list_projects(&self) -> Result<Vec<ProjectDto>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, created_at, folders_updated_at, last_synced_at
             FROM projects ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(ProjectDto {
                id: r.get(0)?,
                name: r.get(1)?,
                created_at: r.get(2)?,
                folders_updated_at: r.get(3)?,
                last_synced_at: r.get(4)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .context("listing projects")
    }

    pub fn create_project(&self, name: &str) -> Result<ProjectDto> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(anyhow!("Project name cannot be empty"));
        }
        let now = now_ms();
        self.conn.execute(
            "INSERT INTO projects (name, created_at, folders_updated_at) VALUES (?1, ?2, ?2)",
            params![trimmed, now],
        )?;
        let id = self.conn.last_insert_rowid();
        Ok(ProjectDto {
            id,
            name: trimmed.to_owned(),
            created_at: now,
            folders_updated_at: now,
            last_synced_at: None,
        })
    }

    pub fn rename_project(&self, id: i64, name: &str) -> Result<bool> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(anyhow!("Project name cannot be empty"));
        }
        let changed = self.conn.execute(
            "UPDATE projects SET name = ?1 WHERE id = ?2",
            params![trimmed, id],
        )?;
        Ok(changed > 0)
    }

    pub fn delete_project(&self, id: i64) -> Result<bool> {
        let changed = self
            .conn
            .execute("DELETE FROM projects WHERE id = ?1", params![id])?;
        Ok(changed > 0)
    }

    // ---- watched_folders ----

    pub fn list_watched_folders(&self, project_id: i64) -> Result<Vec<WatchedFolderDto>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, project_id, path, created_at
             FROM watched_folders WHERE project_id = ?1 ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![project_id], |r| {
            Ok(WatchedFolderDto {
                id: r.get(0)?,
                project_id: r.get(1)?,
                path: r.get(2)?,
                created_at: r.get(3)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .context("listing watched folders")
    }

    pub fn add_watched_folder(&self, project_id: i64, folder_path: &str) -> Result<WatchedFolderDto> {
        let trimmed = folder_path.trim();
        if trimmed.is_empty() || !Path::new(trimmed).is_dir() {
            return Err(anyhow!("Folder does not exist: {trimmed}"));
        }
        let now = now_ms();
        self.conn.execute(
            "INSERT OR IGNORE INTO watched_folders (project_id, path, created_at) VALUES (?1, ?2, ?3)",
            params![project_id, trimmed, now],
        )?;
        self.conn.execute(
            "UPDATE projects SET folders_updated_at = ?1 WHERE id = ?2",
            params![now, project_id],
        )?;
        self.conn
            .query_row(
                "SELECT id, project_id, path, created_at FROM watched_folders WHERE project_id = ?1 AND path = ?2",
                params![project_id, trimmed],
                |r| {
                    Ok(WatchedFolderDto {
                        id: r.get(0)?,
                        project_id: r.get(1)?,
                        path: r.get(2)?,
                        created_at: r.get(3)?,
                    })
                },
            )
            .context("fetching added watched folder")
    }

    pub fn remove_watched_folder(&self, folder_id: i64) -> Result<bool> {
        let project_id: Option<i64> = self
            .conn
            .query_row(
                "SELECT project_id FROM watched_folders WHERE id = ?1",
                params![folder_id],
                |r| r.get(0),
            )
            .optional()?;
        let changed = self
            .conn
            .execute("DELETE FROM watched_folders WHERE id = ?1", params![folder_id])?;
        if changed > 0 {
            if let Some(pid) = project_id {
                let _ = self.conn.execute(
                    "UPDATE projects SET folders_updated_at = ?1 WHERE id = ?2",
                    params![now_ms(), pid],
                );
            }
        }
        Ok(changed > 0)
    }

    // ---- symmetric project_links ----

    pub fn list_project_links(&self, project_id: i64) -> Result<Vec<i64>> {
        let mut stmt = self.conn.prepare(
            "SELECT linked_project_id FROM project_links WHERE project_id = ?1 ORDER BY linked_project_id ASC",
        )?;
        let rows = stmt.query_map(params![project_id], |r| r.get(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .context("listing project links")
    }

    pub fn set_project_links(&mut self, project_id: i64, linked_ids: &[i64]) -> Result<Vec<i64>> {
        let now = now_ms();
        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM project_links WHERE project_id = ?1 OR linked_project_id = ?1",
            params![project_id],
        )?;
        let mut unique: Vec<i64> = linked_ids
            .iter()
            .copied()
            .filter(|&id| id != project_id)
            .collect();
        unique.sort_unstable();
        unique.dedup();
        for other in &unique {
            tx.execute(
                "INSERT OR IGNORE INTO project_links (project_id, linked_project_id, created_at) VALUES (?1, ?2, ?3)",
                params![project_id, other, now],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO project_links (project_id, linked_project_id, created_at) VALUES (?1, ?2, ?3)",
                params![other, project_id, now],
            )?;
        }
        tx.commit()?;
        Ok(unique)
    }
}

fn file_len(path: &Path) -> u64 {
    fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

fn dir_size(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            total = total.saturating_add(dir_size(&path));
        } else if let Ok(meta) = entry.metadata() {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

fn backups_size(dir: &Path, db_file: &str) -> u64 {
    let prefix = format!("{db_file}.bak-");
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
        .filter_map(|e| e.metadata().ok().map(|m| m.len()))
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rocket-storage-db-{name}-{}-{}",
            std::process::id(),
            now_ms()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn opens_migrates_compacts_and_runs_crud() {
        let dir = temp_dir("crud");
        let mut db = RocketDb::open(dir.clone(), DataDirSource::Bootstrap, RetrievalMode::FtsOnly).unwrap();
        assert_eq!(db.status().unwrap().migrations_applied, 24);

        let p1 = db.create_project("Alpha").unwrap();
        let p2 = db.create_project("Beta").unwrap();
        assert_eq!(db.list_projects().unwrap().len(), 2);

        let folder = db.add_watched_folder(p1.id, &dir.to_string_lossy()).unwrap();
        assert_eq!(db.list_watched_folders(p1.id).unwrap().len(), 1);
        assert!(db.remove_watched_folder(folder.id).unwrap());

        db.set_project_links(p1.id, &[p2.id]).unwrap();
        assert_eq!(db.list_project_links(p1.id).unwrap(), vec![p2.id]);
        assert_eq!(db.list_project_links(p2.id).unwrap(), vec![p1.id]);

        let compact = db.compact().unwrap();
        assert!(compact.after_bytes > 0);

        let enc = db.secrets().unwrap().encrypt("token-abc").unwrap();
        assert_eq!(db.secrets().unwrap().decrypt(&enc).unwrap(), "token-abc");

        drop(db);
        let _ = fs::remove_dir_all(&dir);
    }
}

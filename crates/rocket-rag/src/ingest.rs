use crate::parse::{
    MAX_CODE_BYTES, ParsedDocument, ParsedLink, is_code_ext, is_markdown_ext, parse_code,
    parse_markdown,
};
use anyhow::{Context, Result};
use rocket_storage::RocketDb;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use walkdir::{DirEntry, WalkDir};

const EXCLUDED_DIRS: &[&str] = &[
    "node_modules",
    ".git",
    ".next",
    "dist",
    "dist-electron",
    "build",
    "out",
    ".turbo",
    "drizzle",
    "target",
    ".venv",
    "venv",
    "__pycache__",
    "coverage",
    ".cache",
    ".qa",
];

const EXCLUDED_FILES: &[&str] = &["package-lock.json", "routeTree.gen.ts"];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncResultDto {
    pub project_id: i64,
    pub files_scanned: usize,
    pub documents_indexed: usize,
    pub documents_skipped: usize,
    pub documents_tombstoned: usize,
    pub chunks_indexed: usize,
    pub links_resolved: usize,
    pub elapsed_ms: u64,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub fn is_virtual_path(path: &str) -> bool {
    path.starts_with("github://") || path.starts_with("terminal://")
}

fn should_descend(entry: &DirEntry) -> bool {
    if entry.depth() == 0 {
        return true;
    }
    if !entry.file_type().is_dir() {
        return true;
    }
    let name = entry.file_name().to_string_lossy();
    if name.starts_with('.') {
        return false;
    }
    !EXCLUDED_DIRS.contains(&name.as_ref())
}

fn normalize_doc_path(p: &Path) -> String {
    let canonical = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let s = canonical.to_string_lossy().into_owned();
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_owned()
}

fn normalize_key(s: &str) -> String {
    s.trim()
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

#[derive(Clone)]
struct ExistingDoc {
    id: i64,
    path: String,
    content_hash: String,
    deleted_at: Option<i64>,
}

struct PendingDocLinks {
    doc_path: String,
    chunk_ids: Vec<i64>,
    links: Vec<ParsedLink>,
}

/// Synchronously indexes all watched folders for `project_id` into SQLite + FTS5
/// (Phase 1 fast path: 0 ML RAM, SHA-256 short-circuit, project-scoped link resolution).
pub fn sync_project(db: &mut RocketDb, project_id: i64) -> Result<SyncResultDto> {
    let started = std::time::Instant::now();
    let folders = db.list_watched_folders(project_id)?;

    let mut discovered: Vec<(PathBuf, String, bool)> = Vec::new(); // (path, ext, is_md)
    let mut seen_paths: HashSet<String> = HashSet::new();

    for folder in &folders {
        let root = Path::new(&folder.path);
        if !root.is_dir() {
            continue;
        }
        for entry in WalkDir::new(root)
            .follow_links(false)
            .into_iter()
            .filter_entry(should_descend)
            .flatten()
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let file_name = entry.file_name().to_string_lossy();
            if EXCLUDED_FILES.contains(&file_name.as_ref()) || file_name.contains(".min.") {
                continue;
            }
            let ext = entry
                .path()
                .extension()
                .and_then(|s| s.to_str())
                .map(|s| s.to_lowercase())
                .unwrap_or_default();
            let is_md = is_markdown_ext(&ext);
            let is_code = !is_md && is_code_ext(&ext);
            if !is_md && !is_code {
                continue;
            }
            if is_code {
                if let Ok(meta) = entry.metadata() {
                    if meta.len() > MAX_CODE_BYTES {
                        continue;
                    }
                }
            }
            let norm = normalize_doc_path(entry.path());
            if seen_paths.insert(norm) {
                discovered.push((entry.path().to_path_buf(), ext, is_md));
            }
        }
    }

    // Load existing docs for this project.
    let existing_docs: Vec<ExistingDoc> = {
        let mut stmt = db.conn().prepare(
            "SELECT id, path, content_hash, deleted_at FROM documents WHERE project_id = ?1",
        )?;
        let rows = stmt.query_map(params![project_id], |r| {
            Ok(ExistingDoc {
                id: r.get(0)?,
                path: r.get(1)?,
                content_hash: r.get(2)?,
                deleted_at: r.get(3)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let existing_by_path: HashMap<String, ExistingDoc> = existing_docs
        .iter()
        .cloned()
        .map(|d| (d.path.clone(), d))
        .collect();

    let mut documents_indexed = 0usize;
    let mut documents_skipped = 0usize;
    let mut chunks_indexed = 0usize;
    let mut pending_links: Vec<PendingDocLinks> = Vec::new();
    let mut active_local_paths: HashSet<String> = HashSet::new();

    for (file_path, ext, is_md) in &discovered {
        let doc_path = normalize_doc_path(file_path);
        active_local_paths.insert(doc_path.clone());

        let Ok(raw) = fs::read_to_string(file_path) else {
            continue;
        };
        let content_hash = sha256_hex(&raw);
        if let Some(ex) = existing_by_path.get(&doc_path) {
            if ex.deleted_at.is_none() && ex.content_hash == content_hash {
                documents_skipped += 1;
                continue;
            }
        }

        let file_name = file_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("document");
        let parsed: ParsedDocument = if *is_md {
            parse_markdown(&raw, file_name)
        } else {
            parse_code(&raw, file_name, ext)
        };

        let chunk_ids = upsert_document(
            db,
            project_id,
            &doc_path,
            &content_hash,
            &parsed,
            existing_by_path.get(&doc_path).map(|e| e.id),
        )?;
        chunks_indexed += chunk_ids.len();
        documents_indexed += 1;
        pending_links.push(PendingDocLinks {
            doc_path,
            chunk_ids,
            links: parsed.links,
        });
    }

    // Tombstone missing non-virtual local docs and drop their FTS entries.
    let mut documents_tombstoned = 0usize;
    let now = now_ms();
    {
        let tx = db.conn_mut().transaction()?;
        for ex in &existing_docs {
            if ex.deleted_at.is_some() || is_virtual_path(&ex.path) {
                continue;
            }
            if !active_local_paths.contains(&ex.path) {
                tx.execute(
                    "DELETE FROM chunks_fts WHERE rowid IN (SELECT id FROM chunks WHERE document_id = ?1)",
                    params![ex.id],
                )?;
                tx.execute(
                    "UPDATE documents SET deleted_at = ?1, updated_at = ?1 WHERE id = ?2",
                    params![now, ex.id],
                )?;
                documents_tombstoned += 1;
            }
        }
        tx.commit()?;
    }

    let links_resolved = resolve_pending_links(db, project_id, &pending_links)?;

    db.conn().execute(
        "UPDATE projects SET last_synced_at = ?1 WHERE id = ?2",
        params![now_ms(), project_id],
    )?;

    Ok(SyncResultDto {
        project_id,
        files_scanned: discovered.len(),
        documents_indexed,
        documents_skipped,
        documents_tombstoned,
        chunks_indexed,
        links_resolved,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

fn upsert_document(
    db: &mut RocketDb,
    project_id: i64,
    doc_path: &str,
    content_hash: &str,
    parsed: &ParsedDocument,
    existing_id: Option<i64>,
) -> Result<Vec<i64>> {
    let now = now_ms();
    let tx = db.conn_mut().transaction()?;

    let doc_id = if let Some(id) = existing_id {
        tx.execute(
            "DELETE FROM chunks_fts WHERE rowid IN (SELECT id FROM chunks WHERE document_id = ?1)",
            params![id],
        )?;
        tx.execute("DELETE FROM chunks WHERE document_id = ?1", params![id])?;
        tx.execute(
            "UPDATE documents
             SET title = ?1, content_hash = ?2, frontmatter = ?3, q_value = ?4,
                 access_count = ?5, updated_at = ?6, deleted_at = NULL
             WHERE id = ?7",
            params![
                parsed.title,
                content_hash,
                parsed.frontmatter_json,
                parsed.q_value,
                parsed.access_count,
                now,
                id
            ],
        )?;
        id
    } else {
        tx.execute(
            "INSERT INTO documents (project_id, path, title, content_hash, frontmatter, q_value, access_count, updated_at, deleted_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL)",
            params![
                project_id,
                doc_path,
                parsed.title,
                content_hash,
                parsed.frontmatter_json,
                parsed.q_value,
                parsed.access_count,
                now
            ],
        )
        .with_context(|| format!("inserting document {doc_path}"))?;
        tx.last_insert_rowid()
    };

    let mut chunk_ids = Vec::with_capacity(parsed.chunks.len());
    for chunk in &parsed.chunks {
        tx.execute(
            "INSERT INTO chunks (document_id, heading_path, order_index, content) VALUES (?1, ?2, ?3, ?4)",
            params![doc_id, chunk.heading_path, chunk.order_index as i64, chunk.content],
        )?;
        let cid = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO chunks_fts (rowid, content) VALUES (?1, ?2)",
            params![cid, chunk.content],
        )?;
        chunk_ids.push(cid);
    }

    tx.commit()?;
    Ok(chunk_ids)
}

fn resolve_pending_links(
    db: &mut RocketDb,
    project_id: i64,
    pending: &[PendingDocLinks],
) -> Result<usize> {
    if pending.is_empty() {
        return Ok(0);
    }

    // Build project-scoped lookup maps (strictly within project_id).
    let mut by_exact_lower: HashMap<String, i64> = HashMap::new();
    let mut by_norm_key: HashMap<String, i64> = HashMap::new();
    {
        let mut stmt = db.conn().prepare(
            "SELECT id, path, title FROM documents WHERE project_id = ?1 AND deleted_at IS NULL",
        )?;
        let rows = stmt.query_map(params![project_id], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
        })?;
        for row in rows.flatten() {
            let (id, path, title) = row;
            by_exact_lower.insert(path.replace('\\', "/").to_lowercase(), id);
            if let Some(stem) = Path::new(&path).file_stem().and_then(|s| s.to_str()) {
                by_norm_key.entry(normalize_key(stem)).or_insert(id);
            }
            if let Some(fname) = Path::new(&path).file_name().and_then(|s| s.to_str()) {
                by_norm_key.entry(normalize_key(fname)).or_insert(id);
            }
            by_norm_key.entry(normalize_key(&title)).or_insert(id);
        }
    }

    let mut resolved_count = 0usize;
    let tx = db.conn_mut().transaction()?;
    for entry in pending {
        let base_dir = Path::new(&entry.doc_path).parent();
        for link in &entry.links {
            let Some(&source_chunk_id) = entry.chunk_ids.get(link.chunk_index) else {
                continue;
            };
            let target_doc_id = resolve_target_id(
                base_dir,
                &link.target,
                &by_exact_lower,
                &by_norm_key,
            );
            if target_doc_id.is_some() {
                resolved_count += 1;
            }
            tx.execute(
                "INSERT INTO links (source_chunk_id, target_path, target_document_id, link_type, raw_text)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    source_chunk_id,
                    link.target,
                    target_doc_id,
                    link.link_type,
                    link.raw_text
                ],
            )?;
        }
    }
    tx.commit()?;
    Ok(resolved_count)
}

fn resolve_target_id(
    base_dir: Option<&Path>,
    target: &str,
    by_exact_lower: &HashMap<String, i64>,
    by_norm_key: &HashMap<String, i64>,
) -> Option<i64> {
    if let Some(dir) = base_dir {
        if target.contains('/') || target.contains('\\') || target.contains('.') {
            let candidate = dir.join(target);
            for try_path in [
                candidate.clone(),
                candidate.with_extension("md"),
                candidate.with_extension("ts"),
                candidate.with_extension("tsx"),
                candidate.with_extension("rs"),
            ] {
                let norm = normalize_doc_path(&try_path).replace('\\', "/").to_lowercase();
                if let Some(&id) = by_exact_lower.get(&norm) {
                    return Some(id);
                }
            }
        }
    }
    let stem = Path::new(target)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(target);
    by_norm_key
        .get(&normalize_key(stem))
        .or_else(|| by_norm_key.get(&normalize_key(target)))
        .copied()
}

/// Ensures FTS5 row count matches live chunks (safety net matching `documentStore.ts`).
pub fn rebuild_fts_if_needed(db: &mut RocketDb) -> Result<bool> {
    let fts_count: i64 = db
        .conn()
        .query_row("SELECT COUNT(*) FROM chunks_fts", [], |r| r.get(0))
        .optional()?
        .unwrap_or(0);
    let live_count: i64 = db.conn().query_row(
        "SELECT COUNT(*) FROM chunks c JOIN documents d ON d.id = c.document_id WHERE d.deleted_at IS NULL",
        [],
        |r| r.get(0),
    )?;
    if fts_count >= live_count {
        return Ok(false);
    }
    let tx = db.conn_mut().transaction()?;
    tx.execute("DELETE FROM chunks_fts", [])?;
    tx.execute(
        "INSERT INTO chunks_fts (rowid, content)
         SELECT c.id, c.content
         FROM chunks c JOIN documents d ON d.id = c.document_id
         WHERE d.deleted_at IS NULL",
        [],
    )?;
    tx.commit()?;
    Ok(true)
}

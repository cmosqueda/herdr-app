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
use std::path::{Component, Path, PathBuf};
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
    ".expo",
    ".nuxt",
    ".svelte-kit",
    ".parcel-cache",
    "storybook-static",
    "android",
    "ios",
];

const EXCLUDED_FILES: &[&str] = &[
    "package-lock.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "bun.lock",
    "Cargo.lock",
    "routeTree.gen.ts",
];

/// Batch size per SQLite WAL transaction so large repos commit in a handful of
/// fast transactions instead of one fsync per file.
const TX_BATCH_SIZE: usize = 250;

/// Hard safety cap so indexing a huge accidental directory never stalls for minutes.
pub const MAX_FILES_PER_SYNC: usize = 5_000;

/// Returns true if `path` is a filesystem root, OS directory, or the user's home
/// directory — folders that should never be indexed as a single project.
pub fn is_unsafe_root_dir(path: &Path) -> bool {
    let norm = canonical_root(path);
    if norm.parent().is_none() {
        return true; // e.g. C:\ or /
    }
    let norm_lower = norm.to_string_lossy().replace('\\', "/").to_lowercase();
    let trimmed = norm_lower.trim_end_matches('/');
    if matches!(
        trimmed,
        "c:/users" | "c:/windows" | "c:/program files" | "c:/program files (x86)" | "/users" | "/home"
    ) {
        return true;
    }
    for key in ["USERPROFILE", "HOME"] {
        if let Some(home) = std::env::var_os(key) {
            let h = canonical_root(Path::new(&home))
                .to_string_lossy()
                .replace('\\', "/")
                .to_lowercase();
            if trimmed == h.trim_end_matches('/') {
                return true;
            }
        }
    }
    false
}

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

/// Canonicalizes a root folder once (stripping Windows `\\?\` prefix).
fn canonical_root(p: &Path) -> PathBuf {
    let c = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let s = c.to_string_lossy();
    if let Some(stripped) = s.strip_prefix(r"\\?\") {
        PathBuf::from(stripped)
    } else {
        c
    }
}

/// Pure in-memory lexical path normalization (resolves `.` and `..`, zero filesystem syscalls).
fn lexical_clean(path: &Path) -> String {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    let s = out.to_string_lossy();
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

struct PreparedDoc {
    doc_path: String,
    content_hash: String,
    existing_id: Option<i64>,
    parsed: ParsedDocument,
}

struct PendingDocLinks {
    doc_path: String,
    chunk_ids: Vec<i64>,
    links: Vec<ParsedLink>,
}

/// Synchronously indexes all watched folders for `project_id` into SQLite + FTS5.
/// Uses canonicalized roots + lexical path joining (zero per-file Win32 canonicalize),
/// SHA-256 skip, and batched WAL transactions (250 docs/tx) for sub-second monorepo syncs.
pub fn sync_project(db: &mut RocketDb, project_id: i64) -> Result<SyncResultDto> {
    let started = std::time::Instant::now();
    let folders = db.list_watched_folders(project_id)?;

    // 1. Discover files (canonicalize each root once; no per-file canonicalize syscalls).
    let mut discovered: Vec<(PathBuf, String, String, bool)> = Vec::new(); // (full_path, doc_path, ext, is_md)
    let mut seen_paths: HashSet<String> = HashSet::new();

    for folder in &folders {
        let raw_root = Path::new(&folder.path);
        if !raw_root.is_dir() || is_unsafe_root_dir(raw_root) {
            continue;
        }
        let root = canonical_root(raw_root);
        for entry in WalkDir::new(&root)
            .follow_links(false)
            .into_iter()
            .filter_entry(should_descend)
            .flatten()
        {
            if discovered.len() >= MAX_FILES_PER_SYNC {
                break;
            }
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
            let doc_path = entry.path().to_string_lossy().into_owned();
            if seen_paths.insert(doc_path.clone()) {
                discovered.push((entry.path().to_path_buf(), doc_path, ext, is_md));
            }
        }
    }

    // 2. Load existing docs for SHA-256 short-circuit.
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

    // 3. Read, hash, and parse changed files outside any SQLite transaction.
    let mut prepared: Vec<PreparedDoc> = Vec::new();
    let mut documents_skipped = 0usize;
    let mut active_local_paths: HashSet<String> = HashSet::with_capacity(discovered.len());

    for (file_path, doc_path, ext, is_md) in &discovered {
        active_local_paths.insert(doc_path.clone());
        let Ok(raw) = fs::read_to_string(file_path) else {
            continue;
        };
        let content_hash = sha256_hex(&raw);
        if let Some(ex) = existing_by_path.get(doc_path) {
            if ex.deleted_at.is_none() && ex.content_hash == content_hash {
                documents_skipped += 1;
                continue;
            }
        }
        let file_name = file_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("document");
        let parsed = if *is_md {
            parse_markdown(&raw, file_name)
        } else {
            parse_code(&raw, file_name, ext)
        };
        prepared.push(PreparedDoc {
            doc_path: doc_path.clone(),
            content_hash,
            existing_id: existing_by_path.get(doc_path).map(|e| e.id),
            parsed,
        });
    }

    // 4. Write documents + chunks + FTS5 in fast batched transactions (250 docs/tx).
    let documents_indexed = prepared.len();
    let mut chunks_indexed = 0usize;
    let mut pending_links: Vec<PendingDocLinks> = Vec::with_capacity(prepared.len());
    let now = now_ms();

    for batch in prepared.chunks(TX_BATCH_SIZE) {
        let tx = db.conn_mut().transaction()?;
        {
            let mut del_fts = tx.prepare_cached(
                "DELETE FROM chunks_fts WHERE rowid IN (SELECT id FROM chunks WHERE document_id = ?1)",
            )?;
            let mut del_chunks = tx.prepare_cached("DELETE FROM chunks WHERE document_id = ?1")?;
            let mut upd_doc = tx.prepare_cached(
                "UPDATE documents
                 SET title = ?1, content_hash = ?2, frontmatter = ?3, q_value = ?4,
                     access_count = ?5, updated_at = ?6, deleted_at = NULL
                 WHERE id = ?7",
            )?;
            let mut ins_doc = tx.prepare_cached(
                "INSERT INTO documents (project_id, path, title, content_hash, frontmatter, q_value, access_count, updated_at, deleted_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL)",
            )?;
            let mut ins_chunk = tx.prepare_cached(
                "INSERT INTO chunks (document_id, heading_path, order_index, content) VALUES (?1, ?2, ?3, ?4)",
            )?;
            let mut ins_fts =
                tx.prepare_cached("INSERT INTO chunks_fts (rowid, content) VALUES (?1, ?2)")?;

            for item in batch {
                let doc_id = if let Some(id) = item.existing_id {
                    del_fts.execute(params![id])?;
                    del_chunks.execute(params![id])?;
                    upd_doc.execute(params![
                        item.parsed.title,
                        item.content_hash,
                        item.parsed.frontmatter_json,
                        item.parsed.q_value,
                        item.parsed.access_count,
                        now,
                        id
                    ])?;
                    id
                } else {
                    ins_doc
                        .execute(params![
                            project_id,
                            item.doc_path,
                            item.parsed.title,
                            item.content_hash,
                            item.parsed.frontmatter_json,
                            item.parsed.q_value,
                            item.parsed.access_count,
                            now
                        ])
                        .with_context(|| format!("inserting document {}", item.doc_path))?;
                    tx.last_insert_rowid()
                };

                let mut chunk_ids = Vec::with_capacity(item.parsed.chunks.len());
                for chunk in &item.parsed.chunks {
                    ins_chunk.execute(params![
                        doc_id,
                        chunk.heading_path,
                        chunk.order_index as i64,
                        chunk.content
                    ])?;
                    let cid = tx.last_insert_rowid();
                    ins_fts.execute(params![cid, chunk.content])?;
                    chunk_ids.push(cid);
                }
                chunks_indexed += chunk_ids.len();
                if !item.parsed.links.is_empty() {
                    pending_links.push(PendingDocLinks {
                        doc_path: item.doc_path.clone(),
                        chunk_ids,
                        links: item.parsed.links.clone(),
                    });
                }
            }
        }
        tx.commit()?;
    }

    // 5. Tombstone missing non-virtual local docs in one transaction.
    let mut documents_tombstoned = 0usize;
    let to_tombstone: Vec<i64> = existing_docs
        .iter()
        .filter(|ex| {
            ex.deleted_at.is_none()
                && !is_virtual_path(&ex.path)
                && !active_local_paths.contains(&ex.path)
        })
        .map(|ex| ex.id)
        .collect();
    if !to_tombstone.is_empty() {
        let tx = db.conn_mut().transaction()?;
        {
            let mut del_fts = tx.prepare_cached(
                "DELETE FROM chunks_fts WHERE rowid IN (SELECT id FROM chunks WHERE document_id = ?1)",
            )?;
            let mut tomb = tx.prepare_cached(
                "UPDATE documents SET deleted_at = ?1, updated_at = ?1 WHERE id = ?2",
            )?;
            for id in to_tombstone {
                del_fts.execute(params![id])?;
                tomb.execute(params![now, id])?;
                documents_tombstoned += 1;
            }
        }
        tx.commit()?;
    }

    // 6. Resolve links in memory (zero filesystem syscalls) and insert in one transaction.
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

fn resolve_pending_links(
    db: &mut RocketDb,
    project_id: i64,
    pending: &[PendingDocLinks],
) -> Result<usize> {
    if pending.is_empty() {
        return Ok(0);
    }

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
    {
        let mut ins = tx.prepare_cached(
            "INSERT INTO links (source_chunk_id, target_path, target_document_id, link_type, raw_text)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;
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
                ins.execute(params![
                    source_chunk_id,
                    link.target,
                    target_doc_id,
                    link.link_type,
                    link.raw_text
                ])?;
            }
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
                let norm = lexical_clean(&try_path).replace('\\', "/").to_lowercase();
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

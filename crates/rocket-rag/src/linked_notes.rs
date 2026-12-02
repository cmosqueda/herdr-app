//! Lightweight Linked Notes & 2-Hop Neighbor List — replaces the heavy
//! force-directed Knowledge Graph canvas with zero-overhead SQLite queries.

use crate::search::{SearchScope, resolve_scope_ids};
use anyhow::{Context, Result, anyhow};
use rocket_storage::RocketDb;
use rusqlite::{params, params_from_iter};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkedNoteSummaryDto {
    pub id: i64,
    pub title: String,
    pub path: String,
    pub kind: String, // "doc" | "code" | "github" | "anti-pattern"
    pub q_value: f64,
    pub access_count: i64,
    pub chunk_count: i64,
    pub outgoing_count: i64,
    pub incoming_count: i64,
    pub project_id: i64,
    pub project_name: String,
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NeighborItemDto {
    pub id: i64,
    pub title: String,
    pub path: String,
    pub kind: String,
    pub q_value: f64,
    pub hop: u8,
    pub direction: String, // "outgoing" | "incoming" | "two_hop"
    pub link_type: String,
    pub via_id: Option<i64>,
    pub via_title: Option<String>,
    pub project_id: i64,
    pub project_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteNeighborsDto {
    pub note: LinkedNoteSummaryDto,
    pub outgoing: Vec<NeighborItemDto>,
    pub incoming: Vec<NeighborItemDto>,
    pub two_hop: Vec<NeighborItemDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChunkDto {
    pub id: i64,
    pub heading_path: String,
    pub order_index: i64,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentDetailDto {
    pub id: i64,
    pub project_id: i64,
    pub project_name: String,
    pub title: String,
    pub path: String,
    pub kind: String,
    pub q_value: f64,
    pub access_count: i64,
    pub updated_at: i64,
    pub chunks: Vec<ChunkDto>,
}

pub fn classify_kind(path: &str, frontmatter: &str) -> &'static str {
    if path.starts_with("github://") {
        return "github";
    }
    let lower_path = path.to_lowercase();
    if lower_path.contains("anti-patterns") || frontmatter.contains("anti-pattern") {
        return "anti-pattern";
    }
    if frontmatter.contains("\"sourceType\":\"code\"")
        || matches!(
            std::path::Path::new(path)
                .extension()
                .and_then(|s| s.to_str())
                .map(|s| s.to_lowercase())
                .as_deref(),
            Some("ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "py" | "go" | "rs" | "sql")
        )
    {
        return "code";
    }
    "doc"
}

fn scope_clause(scope_ids: &Option<Vec<i64>>, col: &str) -> (String, Vec<rusqlite::types::Value>) {
    match scope_ids {
        None => ("1 = 1".to_owned(), Vec::new()),
        Some(ids) if ids.is_empty() => ("1 = 0".to_owned(), Vec::new()),
        Some(ids) => {
            let placeholders = vec!["?"; ids.len()].join(", ");
            let vals = ids
                .iter()
                .map(|&id| rusqlite::types::Value::Integer(id))
                .collect();
            (format!("{col} IN ({placeholders})"), vals)
        }
    }
}

fn truncate_snippet(raw: &str, max_chars: usize) -> String {
    let flat = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = flat.chars().take(max_chars).collect();
    if flat.chars().count() > max_chars {
        out.push('…');
    }
    out
}

/// Lists documents in scope ranked by link connectivity + `q_value` for the Linked Notes view.
pub fn list_notes(
    db: &RocketDb,
    project_id: Option<i64>,
    scope: SearchScope,
    filter: Option<&str>,
    limit: usize,
) -> Result<Vec<LinkedNoteSummaryDto>> {
    let limit = limit.clamp(1, 500);
    let scope_ids = resolve_scope_ids(db, project_id, scope)?;
    let (scope_sql, mut params) = scope_clause(&scope_ids, "d.project_id");

    let filter_clause = if let Some(f) = filter.map(str::trim).filter(|s| !s.is_empty()) {
        let pat = format!("%{}%", f.to_lowercase());
        params.push(rusqlite::types::Value::Text(pat.clone()));
        params.push(rusqlite::types::Value::Text(pat));
        "AND (LOWER(d.title) LIKE ? OR LOWER(d.path) LIKE ?)"
    } else {
        ""
    };
    params.push(rusqlite::types::Value::Integer(limit as i64));

    let sql = format!(
        "WITH
            scoped_docs AS (
                SELECT d.id, d.title, d.path, d.frontmatter, d.q_value, d.access_count,
                       d.updated_at, d.project_id, p.name AS project_name
                FROM documents d
                JOIN projects p ON p.id = d.project_id
                WHERE d.deleted_at IS NULL AND {scope_sql} {filter_clause}
            ),
            out_deg AS (
                SELECT c.document_id AS doc_id, COUNT(DISTINCT l.target_document_id) AS cnt
                FROM scoped_docs sd
                JOIN chunks c ON c.document_id = sd.id
                JOIN links l ON l.source_chunk_id = c.id
                WHERE l.target_document_id IS NOT NULL AND l.target_document_id != sd.id
                GROUP BY c.document_id
            ),
            in_deg AS (
                SELECT sd.id AS doc_id, COUNT(DISTINCT c.document_id) AS cnt
                FROM scoped_docs sd
                JOIN links l ON l.target_document_id = sd.id
                JOIN chunks c ON c.id = l.source_chunk_id
                WHERE c.document_id != sd.id
                GROUP BY sd.id
            ),
            chunk_cnt AS (
                SELECT c.document_id AS doc_id, COUNT(*) AS cnt
                FROM scoped_docs sd
                JOIN chunks c ON c.document_id = sd.id
                GROUP BY c.document_id
            )
         SELECT
            sd.id, sd.title, sd.path, sd.frontmatter, sd.q_value, sd.access_count,
            sd.project_id, sd.project_name,
            COALESCE(cc.cnt, 0) AS chunk_count,
            COALESCE(od.cnt, 0) AS out_cnt,
            COALESCE(idg.cnt, 0) AS in_cnt,
            COALESCE((SELECT content FROM chunks c WHERE c.document_id = sd.id ORDER BY c.order_index ASC LIMIT 1), '') AS first_chunk
         FROM scoped_docs sd
         LEFT JOIN chunk_cnt cc ON cc.doc_id = sd.id
         LEFT JOIN out_deg od ON od.doc_id = sd.id
         LEFT JOIN in_deg idg ON idg.doc_id = sd.id
         ORDER BY (COALESCE(od.cnt, 0) + COALESCE(idg.cnt, 0)) DESC, sd.q_value DESC, sd.updated_at DESC
         LIMIT ?"
    );

    let mut stmt = db.conn().prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(params), |r| {
        let path: String = r.get(2)?;
        let fm: String = r.get(3)?;
        let raw_chunk: String = r.get(11)?;
        Ok(LinkedNoteSummaryDto {
            id: r.get(0)?,
            title: r.get(1)?,
            kind: classify_kind(&path, &fm).to_owned(),
            path,
            q_value: r.get(4)?,
            access_count: r.get(5)?,
            project_id: r.get(6)?,
            project_name: r.get(7)?,
            chunk_count: r.get(8)?,
            outgoing_count: r.get(9)?,
            incoming_count: r.get(10)?,
            snippet: truncate_snippet(&raw_chunk, 200),
        })
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .context("listing linked notes")
}

fn fetch_note_summary(db: &RocketDb, document_id: i64) -> Result<LinkedNoteSummaryDto> {
    db.conn()
        .query_row(
            "SELECT
                d.id, d.title, d.path, d.frontmatter, d.q_value, d.access_count,
                d.project_id, p.name,
                (SELECT COUNT(*) FROM chunks c WHERE c.document_id = d.id),
                (SELECT COUNT(DISTINCT l.target_document_id)
                 FROM links l JOIN chunks c ON c.id = l.source_chunk_id
                 WHERE c.document_id = d.id AND l.target_document_id IS NOT NULL AND l.target_document_id != d.id),
                (SELECT COUNT(DISTINCT c.document_id)
                 FROM links l JOIN chunks c ON c.id = l.source_chunk_id
                 WHERE l.target_document_id = d.id AND c.document_id != d.id),
                COALESCE((SELECT content FROM chunks c WHERE c.document_id = d.id ORDER BY c.order_index ASC LIMIT 1), '')
             FROM documents d
             JOIN projects p ON p.id = d.project_id
             WHERE d.id = ?1 AND d.deleted_at IS NULL",
            params![document_id],
            |r| {
                let path: String = r.get(2)?;
                let fm: String = r.get(3)?;
                let raw_chunk: String = r.get(11)?;
                Ok(LinkedNoteSummaryDto {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    kind: classify_kind(&path, &fm).to_owned(),
                    path,
                    q_value: r.get(4)?,
                    access_count: r.get(5)?,
                    project_id: r.get(6)?,
                    project_name: r.get(7)?,
                    chunk_count: r.get(8)?,
                    outgoing_count: r.get(9)?,
                    incoming_count: r.get(10)?,
                    snippet: truncate_snippet(&raw_chunk, 240),
                })
            },
        )
        .map_err(|_| anyhow!("Document {document_id} not found"))
}

/// Returns a note's 1-hop outgoing links, 1-hop incoming backlinks, and 2-hop neighbors.
pub fn get_note_neighbors(
    db: &RocketDb,
    document_id: i64,
    scope: SearchScope,
) -> Result<NoteNeighborsDto> {
    let note = fetch_note_summary(db, document_id)?;
    let scope_ids = resolve_scope_ids(db, Some(note.project_id), scope)?;
    let (scope_sql, scope_params) = scope_clause(&scope_ids, "d.project_id");

    // 1. Outgoing 1-hop links
    let out_sql = format!(
        "SELECT d.id, d.title, d.path, d.frontmatter, d.q_value, MIN(l.link_type), d.project_id, p.name
         FROM links l
         JOIN chunks c ON c.id = l.source_chunk_id
         JOIN documents d ON d.id = l.target_document_id
         JOIN projects p ON p.id = d.project_id
         WHERE c.document_id = ? AND d.deleted_at IS NULL AND d.id != ? AND {scope_sql}
         GROUP BY d.id
         ORDER BY d.q_value DESC, d.title ASC"
    );
    let mut out_params = vec![
        rusqlite::types::Value::Integer(document_id),
        rusqlite::types::Value::Integer(document_id),
    ];
    out_params.extend(scope_params.clone());
    let outgoing: Vec<NeighborItemDto> = {
        let mut stmt = db.conn().prepare(&out_sql)?;
        let rows = stmt.query_map(params_from_iter(out_params), |r| {
            let path: String = r.get(2)?;
            let fm: String = r.get(3)?;
            Ok(NeighborItemDto {
                id: r.get(0)?,
                title: r.get(1)?,
                kind: classify_kind(&path, &fm).to_owned(),
                path,
                q_value: r.get(4)?,
                hop: 1,
                direction: "outgoing".to_owned(),
                link_type: r.get(5)?,
                via_id: None,
                via_title: None,
                project_id: r.get(6)?,
                project_name: r.get(7)?,
            })
        })?;
        rows.flatten().collect()
    };

    // 2. Incoming 1-hop backlinks
    let in_sql = format!(
        "SELECT d.id, d.title, d.path, d.frontmatter, d.q_value, MIN(l.link_type), d.project_id, p.name
         FROM links l
         JOIN chunks c ON c.id = l.source_chunk_id
         JOIN documents d ON d.id = c.document_id
         JOIN projects p ON p.id = d.project_id
         WHERE l.target_document_id = ? AND d.deleted_at IS NULL AND d.id != ? AND {scope_sql}
         GROUP BY d.id
         ORDER BY d.q_value DESC, d.title ASC"
    );
    let mut in_params = vec![
        rusqlite::types::Value::Integer(document_id),
        rusqlite::types::Value::Integer(document_id),
    ];
    in_params.extend(scope_params.clone());
    let incoming: Vec<NeighborItemDto> = {
        let mut stmt = db.conn().prepare(&in_sql)?;
        let rows = stmt.query_map(params_from_iter(in_params), |r| {
            let path: String = r.get(2)?;
            let fm: String = r.get(3)?;
            Ok(NeighborItemDto {
                id: r.get(0)?,
                title: r.get(1)?,
                kind: classify_kind(&path, &fm).to_owned(),
                path,
                q_value: r.get(4)?,
                hop: 1,
                direction: "incoming".to_owned(),
                link_type: r.get(5)?,
                via_id: None,
                via_title: None,
                project_id: r.get(6)?,
                project_name: r.get(7)?,
            })
        })?;
        rows.flatten().collect()
    };

    // 3. 2-hop neighbors (excluding self and 1-hop nodes)
    let mut hop1_set: HashSet<i64> = HashSet::new();
    hop1_set.insert(document_id);
    let mut hop1_seeds: Vec<(i64, String)> = Vec::new();
    for item in outgoing.iter().chain(incoming.iter()) {
        if hop1_set.insert(item.id) {
            hop1_seeds.push((item.id, item.title.clone()));
        }
    }

    let mut two_hop_map: HashMap<i64, NeighborItemDto> = HashMap::new();
    for (via_id, via_title) in hop1_seeds.into_iter().take(12) {
        let hop2_sql = format!(
            "SELECT DISTINCT d.id, d.title, d.path, d.frontmatter, d.q_value, d.project_id, p.name
             FROM documents d
             JOIN projects p ON p.id = d.project_id
             WHERE d.deleted_at IS NULL AND {scope_sql} AND (
                 d.id IN (
                     SELECT l.target_document_id FROM links l
                     JOIN chunks c ON c.id = l.source_chunk_id
                     WHERE c.document_id = ? AND l.target_document_id IS NOT NULL
                 )
                 OR d.id IN (
                     SELECT c.document_id FROM links l
                     JOIN chunks c ON c.id = l.source_chunk_id
                     WHERE l.target_document_id = ?
                 )
             )
             ORDER BY d.q_value DESC
             LIMIT 10"
        );
        let mut h2_params = scope_params.clone();
        h2_params.push(rusqlite::types::Value::Integer(via_id));
        h2_params.push(rusqlite::types::Value::Integer(via_id));
        let mut stmt = db.conn().prepare(&hop2_sql)?;
        let rows = stmt.query_map(params_from_iter(h2_params), |r| {
            let id: i64 = r.get(0)?;
            let path: String = r.get(2)?;
            let fm: String = r.get(3)?;
            Ok(NeighborItemDto {
                id,
                title: r.get(1)?,
                kind: classify_kind(&path, &fm).to_owned(),
                path,
                q_value: r.get(4)?,
                hop: 2,
                direction: "two_hop".to_owned(),
                link_type: "2-hop".to_owned(),
                via_id: Some(via_id),
                via_title: Some(via_title.clone()),
                project_id: r.get(5)?,
                project_name: r.get(6)?,
            })
        })?;
        for item in rows.flatten() {
            if !hop1_set.contains(&item.id) {
                two_hop_map.entry(item.id).or_insert(item);
            }
        }
    }

    let mut two_hop: Vec<NeighborItemDto> = two_hop_map.into_values().collect();
    two_hop.sort_by(|a, b| b.q_value.total_cmp(&a.q_value).then_with(|| a.title.cmp(&b.title)));
    two_hop.truncate(24);

    Ok(NoteNeighborsDto {
        note,
        outgoing,
        incoming,
        two_hop,
    })
}

/// Fetches a full non-deleted document with all ordered chunks.
pub fn get_document_detail(db: &RocketDb, document_id: i64) -> Result<DocumentDetailDto> {
    let (project_id, project_name, title, path, fm, q_value, access_count, updated_at): (
        i64,
        String,
        String,
        String,
        String,
        f64,
        i64,
        i64,
    ) = db
        .conn()
        .query_row(
            "SELECT d.project_id, p.name, d.title, d.path, d.frontmatter, d.q_value, d.access_count, d.updated_at
             FROM documents d JOIN projects p ON p.id = d.project_id
             WHERE d.id = ?1 AND d.deleted_at IS NULL",
            params![document_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                ))
            },
        )
        .map_err(|_| anyhow!("Document {document_id} not found"))?;

    let mut stmt = db.conn().prepare(
        "SELECT id, heading_path, order_index, content FROM chunks WHERE document_id = ?1 ORDER BY order_index ASC",
    )?;
    let chunks = stmt
        .query_map(params![document_id], |r| {
            Ok(ChunkDto {
                id: r.get(0)?,
                heading_path: r.get(1)?,
                order_index: r.get(2)?,
                content: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    Ok(DocumentDetailDto {
        id: document_id,
        project_id,
        project_name,
        title,
        kind: classify_kind(&path, &fm).to_owned(),
        path,
        q_value,
        access_count,
        updated_at,
        chunks,
    })
}

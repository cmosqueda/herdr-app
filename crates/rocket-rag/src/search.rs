use anyhow::Result;
use rocket_storage::RocketDb;
use rusqlite::params_from_iter;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

const RRF_K: f64 = 60.0;
const Q_LAMBDA: f64 = 0.5;
const HOP1_DECAY: f64 = 0.6;
const HOP2_DECAY: f64 = 0.35;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchScope {
    Project,
    Linked,
    All,
}

impl SearchScope {
    pub fn from_str_lossy(s: Option<&str>, default: Self) -> Self {
        match s.map(str::trim) {
            Some("project") => Self::Project,
            Some("linked") => Self::Linked,
            Some("all") => Self::All,
            _ => default,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchHitDto {
    pub chunk_id: i64,
    pub document_id: i64,
    pub document_title: String,
    pub document_path: String,
    pub heading_path: String,
    pub content: String,
    pub score: f64,
    pub q_value: f64,
    pub hop: u8,
    pub project_id: i64,
    pub project_name: String,
}

/// Resolves `SearchScope` into an optional list of allowed project IDs (`None` = all projects).
pub fn resolve_scope_ids(
    db: &RocketDb,
    project_id: Option<i64>,
    scope: SearchScope,
) -> Result<Option<Vec<i64>>> {
    if scope == SearchScope::All {
        return Ok(None);
    }
    let Some(pid) = project_id else {
        return Ok(None);
    };
    let mut ids = vec![pid];
    if scope == SearchScope::Linked {
        let mut linked = db.list_project_links(pid)?;
        ids.append(&mut linked);
        ids.sort_unstable();
        ids.dedup();
    }
    Ok(Some(ids))
}

fn sanitize_fts_query(query: &str) -> Option<String> {
    let tokens: Vec<String> = query
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .take(16)
        .map(|t| format!("{t}*"))
        .collect();
    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(" OR "))
    }
}

fn cosine_similarity(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let (mut dot, mut na, mut nb) = (0.0f64, 0.0f64, 0.0f64);
    for (&x, &y) in a.iter().zip(b.iter()) {
        let (xf, yf) = (f64::from(x), f64::from(y));
        dot += xf * yf;
        na += xf * xf;
        nb += yf * yf;
    }
    let denom = na.sqrt() * nb.sqrt();
    if denom <= 1e-12 { 0.0 } else { dot / denom }
}

fn blob_to_f32_vec(blob: &[u8]) -> Vec<f32> {
    blob.chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

fn compress_two_hop(heading: &str, content: &str) -> String {
    let cleaned = content.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    let mut sentences = 0;
    for ch in cleaned.chars() {
        out.push(ch);
        if matches!(ch, '.' | '!' | '?') {
            sentences += 1;
            if sentences >= 3 {
                break;
            }
        }
        if out.chars().count() >= 260 {
            out.push('…');
            break;
        }
    }
    let label = if heading.is_empty() {
        "summary"
    } else {
        heading
    };
    format!("[2-hop summary · {label}] {out}")
}

fn scope_clause(scope_ids: &Option<Vec<i64>>, col: &str) -> (String, Vec<rusqlite::types::Value>) {
    match scope_ids {
        None => ("1 = 1".to_owned(), Vec::new()),
        Some(ids) if ids.is_empty() => ("1 = 0".to_owned(), Vec::new()),
        Some(ids) => {
            let placeholders = vec!["?"; ids.len()].join(", ");
            let vals = ids.iter().map(|&id| rusqlite::types::Value::Integer(id)).collect();
            (format!("{col} IN ({placeholders})"), vals)
        }
    }
}

/// Runs hybrid search (FTS5 BM25 + optional vector cosine + RRF + Q-value boost + 2-hop link expansion).
pub fn hybrid_search(
    db: &RocketDb,
    project_id: Option<i64>,
    scope: SearchScope,
    query: &str,
    limit: usize,
    query_vector: Option<&[f32]>,
    embedding_model: Option<&str>,
) -> Result<Vec<SearchHitDto>> {
    let limit = limit.clamp(1, 50);
    let pool_size = limit * 2;
    let scope_ids = resolve_scope_ids(db, project_id, scope)?;
    let (scope_sql, scope_params) = scope_clause(&scope_ids, "d.project_id");

    // 1. FTS5 BM25 ranking
    let mut fts_ranks: HashMap<i64, usize> = HashMap::new();
    if let Some(fts_q) = sanitize_fts_query(query) {
        let sql = format!(
            "SELECT c.id, bm25(chunks_fts) AS rank
             FROM chunks_fts
             JOIN chunks c ON c.id = chunks_fts.rowid
             JOIN documents d ON d.id = c.document_id
             WHERE chunks_fts MATCH ? AND d.deleted_at IS NULL AND {scope_sql}
             ORDER BY rank ASC
             LIMIT ?"
        );
        let mut params = vec![rusqlite::types::Value::Text(fts_q)];
        params.extend(scope_params.clone());
        params.push(rusqlite::types::Value::Integer(pool_size as i64));

        if let Ok(mut stmt) = db.conn().prepare(&sql) {
            if let Ok(rows) = stmt.query_map(params_from_iter(params), |r| r.get::<_, i64>(0)) {
                for (idx, cid) in rows.flatten().enumerate() {
                    fts_ranks.insert(cid, idx + 1);
                }
            }
        }
    }

    // 2. Optional vector cosine ranking (0 RAM overhead when query_vector is None)
    let mut vec_ranks: HashMap<i64, usize> = HashMap::new();
    if let (Some(qvec), Some(model)) = (query_vector, embedding_model) {
        let dim = qvec.len() as i64;
        let sql = format!(
            "SELECT e.chunk_id, e.vector
             FROM embeddings e
             JOIN chunks c ON c.id = e.chunk_id
             JOIN documents d ON d.id = c.document_id
             WHERE e.model = ? AND e.dim = ? AND d.deleted_at IS NULL AND {scope_sql}"
        );
        let mut params = vec![
            rusqlite::types::Value::Text(model.to_owned()),
            rusqlite::types::Value::Integer(dim),
        ];
        params.extend(scope_params.clone());
        let mut scored: Vec<(i64, f64)> = Vec::new();
        if let Ok(mut stmt) = db.conn().prepare(&sql) {
            if let Ok(rows) = stmt.query_map(params_from_iter(params), |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?))
            }) {
                for (cid, blob) in rows.flatten() {
                    let v = blob_to_f32_vec(&blob);
                    let sim = cosine_similarity(qvec, &v);
                    if sim > 0.0 {
                        scored.push((cid, sim));
                    }
                }
            }
        }
        scored.sort_by(|a, b| b.1.total_cmp(&a.1));
        for (idx, (cid, _)) in scored.into_iter().take(pool_size).enumerate() {
            vec_ranks.insert(cid, idx + 1);
        }
    }

    // 3. Fuse via RRF (k = 60)
    let mut candidate_ids: HashSet<i64> = HashSet::new();
    candidate_ids.extend(fts_ranks.keys().copied());
    candidate_ids.extend(vec_ranks.keys().copied());
    if candidate_ids.is_empty() {
        return Ok(Vec::new());
    }

    let max_rrf = 2.0 / (RRF_K + 1.0);
    let mut hits: Vec<SearchHitDto> = Vec::new();
    for cid in candidate_ids {
        let fr = fts_ranks.get(&cid).map(|&r| 1.0 / (RRF_K + r as f64)).unwrap_or(0.0);
        let vr = vec_ranks.get(&cid).map(|&r| 1.0 / (RRF_K + r as f64)).unwrap_or(0.0);
        let rrf_score = (fr + vr) / max_rrf;
        if let Some(mut hit) = fetch_chunk_hit(db, cid, rrf_score, 0)? {
            hit.score *= 1.0 + Q_LAMBDA * hit.q_value;
            hits.push(hit);
        }
    }
    hits.sort_by(|a, b| b.score.total_cmp(&a.score));

    // 4. 2-Hop Link Expansion (top 2 seed docs -> hop 1 (0.6) -> up to 5 -> hop 2 (0.35))
    expand_two_hops(db, &scope_ids, &mut hits)?;

    hits.sort_by(|a, b| b.score.total_cmp(&a.score));
    hits.truncate(limit);
    Ok(hits)
}

/// Deduplicates `hybrid_search` results to the top-scoring chunk per document.
pub fn search_by_document(
    db: &RocketDb,
    project_id: Option<i64>,
    scope: SearchScope,
    query: &str,
    limit: usize,
    query_vector: Option<&[f32]>,
    embedding_model: Option<&str>,
) -> Result<Vec<SearchHitDto>> {
    let raw = hybrid_search(
        db,
        project_id,
        scope,
        query,
        (limit * 3).max(30),
        query_vector,
        embedding_model,
    )?;
    let mut seen_docs = HashSet::new();
    let mut out = Vec::with_capacity(limit);
    for hit in raw {
        if seen_docs.insert(hit.document_id) {
            out.push(hit);
            if out.len() >= limit {
                break;
            }
        }
    }
    Ok(out)
}

fn fetch_chunk_hit(
    db: &RocketDb,
    chunk_id: i64,
    score: f64,
    hop: u8,
) -> Result<Option<SearchHitDto>> {
    let mut stmt = db.conn().prepare(
        "SELECT c.id, d.id, d.title, d.path, c.heading_path, c.content, d.q_value, d.project_id, p.name
         FROM chunks c
         JOIN documents d ON d.id = c.document_id
         JOIN projects p ON p.id = d.project_id
         WHERE c.id = ?1 AND d.deleted_at IS NULL",
    )?;
    let mut rows = stmt.query_map([chunk_id], |r| {
        Ok(SearchHitDto {
            chunk_id: r.get(0)?,
            document_id: r.get(1)?,
            document_title: r.get(2)?,
            document_path: r.get(3)?,
            heading_path: r.get(4)?,
            content: r.get(5)?,
            score,
            q_value: r.get(6)?,
            hop,
            project_id: r.get(7)?,
            project_name: r.get(8)?,
        })
    })?;
    Ok(rows.next().transpose()?)
}

fn first_chunk_for_doc(db: &RocketDb, doc_id: i64, score: f64, hop: u8) -> Result<Option<SearchHitDto>> {
    let cid: Option<i64> = db
        .conn()
        .query_row(
            "SELECT id FROM chunks WHERE document_id = ?1 ORDER BY order_index ASC LIMIT 1",
            [doc_id],
            |r| r.get(0),
        )
        .ok();
    match cid {
        Some(id) => fetch_chunk_hit(db, id, score, hop),
        None => Ok(None),
    }
}

fn neighbor_doc_ids(
    db: &RocketDb,
    doc_id: i64,
    scope_ids: &Option<Vec<i64>>,
) -> Result<Vec<(i64, f64)>> {
    let (scope_sql, scope_params) = scope_clause(scope_ids, "d.project_id");
    // Both outgoing (`source_chunk -> target_document_id`) and incoming (`target_document_id = doc_id`).
    let sql = format!(
        "SELECT DISTINCT d.id, d.q_value
         FROM documents d
         WHERE d.deleted_at IS NULL AND d.id != ? AND {scope_sql} AND (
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
         )"
    );
    let mut params = vec![rusqlite::types::Value::Integer(doc_id)];
    params.extend(scope_params);
    params.push(rusqlite::types::Value::Integer(doc_id));
    params.push(rusqlite::types::Value::Integer(doc_id));

    let mut stmt = db.conn().prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(params), |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?))
    })?;
    Ok(rows.flatten().collect())
}

fn expand_two_hops(
    db: &RocketDb,
    scope_ids: &Option<Vec<i64>>,
    hits: &mut Vec<SearchHitDto>,
) -> Result<()> {
    let mut seeds: Vec<(i64, f64)> = Vec::new();
    let mut seen_seed = HashSet::new();
    for h in hits.iter() {
        if seen_seed.insert(h.document_id) {
            seeds.push((h.document_id, h.score));
            if seeds.len() >= 2 {
                break;
            }
        }
    }

    let mut best_by_doc: HashMap<i64, usize> = HashMap::new();
    for (idx, h) in hits.iter().enumerate() {
        best_by_doc.entry(h.document_id).or_insert(idx);
    }

    let mut hop1_docs: Vec<(i64, f64)> = Vec::new();
    for (seed_id, seed_score) in &seeds {
        for (nid, nq) in neighbor_doc_ids(db, *seed_id, scope_ids)? {
            let gscore = seed_score * HOP1_DECAY * (1.0 + Q_LAMBDA * nq);
            if let Some(&idx) = best_by_doc.get(&nid) {
                if gscore > hits[idx].score {
                    hits[idx].score = gscore;
                }
            } else if let Some(h) = first_chunk_for_doc(db, nid, gscore, 1)? {
                let idx = hits.len();
                hits.push(h);
                best_by_doc.insert(nid, idx);
            }
            hop1_docs.push((nid, gscore));
        }
    }

    hop1_docs.sort_by(|a, b| b.1.total_cmp(&a.1));
    hop1_docs.truncate(5);

    let hop2_ratio = HOP2_DECAY / HOP1_DECAY;
    for (h1_id, h1_score) in hop1_docs {
        for (n2id, n2q) in neighbor_doc_ids(db, h1_id, scope_ids)? {
            if seen_seed.contains(&n2id) {
                continue;
            }
            let gscore = h1_score * hop2_ratio * (1.0 + Q_LAMBDA * n2q);
            if let Some(&idx) = best_by_doc.get(&n2id) {
                if gscore > hits[idx].score {
                    hits[idx].score = gscore;
                }
            } else if let Some(mut h) = first_chunk_for_doc(db, n2id, gscore, 2)? {
                h.content = compress_two_hop(&h.heading_path, &h.content);
                let idx = hits.len();
                hits.push(h);
                best_by_doc.insert(n2id, idx);
            }
        }
    }
    Ok(())
}

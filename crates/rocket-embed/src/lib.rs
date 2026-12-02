//! Ephemeral embedding primitives and worker protocol.
//!
//! Designed so the GUI process NEVER loads ML runtimes: when vector search or
//! indexing is needed, `rocket-embed` is spawned on demand and exits cleanly
//! after `idle_secs` (default 60 s), returning 100% of worker RAM to the OS.

use anyhow::Result;
use rocket_storage::RocketDb;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

pub const DEFAULT_LIGHT_MODEL: &str = "rocket-hash-384";
pub const DEFAULT_DIM: usize = 384;

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum WorkerRequest {
    Ping,
    EmbedQuery {
        text: String,
    },
    EmbedPending {
        data_dir: String,
        #[serde(default = "default_batch")]
        batch: usize,
    },
    Shutdown,
}

fn default_batch() -> usize {
    16
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerResponse {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vector: Option<Vec<f32>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub embedded: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Fast, deterministic L2-normalized 384-d word + character trigram feature vector
/// (0 MB external weights; same wire contract as optional ONNX/fastembed backends).
pub fn embed_text_384(text: &str) -> Vec<f32> {
    let mut vec = vec![0.0f32; DEFAULT_DIM];
    let lower = text.to_lowercase();
    for token in lower
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|t| t.len() >= 2)
    {
        add_hashed_feature(&mut vec, token, 1.0);
        // Character 3-grams give fuzzy/morphological matching across paraphrases.
        let chars: Vec<char> = token.chars().collect();
        if chars.len() >= 3 {
            for win in chars.windows(3) {
                let gram: String = win.iter().collect();
                add_hashed_feature(&mut vec, &gram, 0.35);
            }
        }
    }
    let norm: f32 = vec.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 1e-8 {
        for x in &mut vec {
            *x /= norm;
        }
    }
    vec
}

fn add_hashed_feature(vec: &mut [f32], feat: &str, weight: f32) {
    let mut h = DefaultHasher::new();
    feat.hash(&mut h);
    let hash = h.finish();
    let idx = (hash as usize) % vec.len();
    let sign = if (hash >> 63) == 0 { 1.0 } else { -1.0 };
    vec[idx] += sign * weight;
}

pub fn f32_vec_to_blob(vec: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(vec.len() * 4);
    for &f in vec {
        out.extend_from_slice(&f.to_le_bytes());
    }
    out
}

/// Embeds up to `batch` unembedded visible chunks (Markdown prioritized before code)
/// and returns `(embedded_now, remaining_pending)`.
pub fn embed_pending_chunks(db: &mut RocketDb, batch: usize) -> Result<(usize, i64)> {
    let batch = batch.clamp(1, 128);
    let rows: Vec<(i64, String)> = {
        let mut stmt = db.conn().prepare(
            "SELECT c.id, c.content
             FROM chunks c
             JOIN documents d ON d.id = c.document_id
             LEFT JOIN embeddings e ON e.chunk_id = c.id AND e.model = ?1
             WHERE d.deleted_at IS NULL AND e.chunk_id IS NULL
             ORDER BY CASE WHEN d.path LIKE '%.md' OR d.path LIKE '%.mdx' THEN 0 ELSE 1 END, c.id ASC
             LIMIT ?2",
        )?;
        let mapped = stmt.query_map(params![DEFAULT_LIGHT_MODEL, batch as i64], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?;
        mapped.collect::<rusqlite::Result<Vec<_>>>()?
    };

    let embedded = rows.len();
    if embedded > 0 {
        let tx = db.conn_mut().transaction()?;
        for (cid, content) in rows {
            let v = embed_text_384(&content);
            let blob = f32_vec_to_blob(&v);
            tx.execute(
                "INSERT INTO embeddings (chunk_id, vector, model, dim) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(chunk_id) DO UPDATE SET vector = excluded.vector, model = excluded.model, dim = excluded.dim",
                params![cid, blob, DEFAULT_LIGHT_MODEL, DEFAULT_DIM as i64],
            )?;
        }
        tx.commit()?;
    }

    let remaining: i64 = db.conn().query_row(
        "SELECT COUNT(*)
         FROM chunks c
         JOIN documents d ON d.id = c.document_id
         LEFT JOIN embeddings e ON e.chunk_id = c.id AND e.model = ?1
         WHERE d.deleted_at IS NULL AND e.chunk_id IS NULL",
        params![DEFAULT_LIGHT_MODEL],
        |r| r.get(0),
    )?;

    Ok((embedded, remaining))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embeddings_are_unit_normalized_and_similar_for_overlap() {
        let a = embed_text_384("AES-256-GCM encryption at rest for API tokens");
        let b = embed_text_384("encryption of stored API keys using AES-256-GCM");
        let c = embed_text_384("banana smoothie recipe with strawberries");
        assert_eq!(a.len(), DEFAULT_DIM);
        let norm: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-4);
        let sim_ab: f32 = a.iter().zip(b.iter()).map(|(x, y)| x * y).sum();
        let sim_ac: f32 = a.iter().zip(c.iter()).map(|(x, y)| x * y).sum();
        assert!(sim_ab > sim_ac + 0.2, "expected sim_ab ({sim_ab}) > sim_ac ({sim_ac})");
    }
}

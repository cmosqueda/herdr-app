use anyhow::{Context, Result};
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};

pub struct Migration {
    pub tag: &'static str,
    pub when: i64,
    pub sql: &'static str,
}

/// Exact migration sequence from `drizzle/meta/_journal.json` (`0000`–`0023`).
/// Embedded at compile time so the single binary carries zero external migration files.
pub const MIGRATIONS: &[Migration] = &[
    Migration { tag: "0000_boring_meteorite", when: 1786851547167, sql: include_str!("../migrations/0000_boring_meteorite.sql") },
    Migration { tag: "0001_supreme_wildside", when: 1786852980953, sql: include_str!("../migrations/0001_supreme_wildside.sql") },
    Migration { tag: "0002_polite_luke_cage", when: 1786870954450, sql: include_str!("../migrations/0002_polite_luke_cage.sql") },
    Migration { tag: "0003_noisy_justin_hammer", when: 1786962786803, sql: include_str!("../migrations/0003_noisy_justin_hammer.sql") },
    Migration { tag: "0004_ancient_wasp", when: 1786968205258, sql: include_str!("../migrations/0004_ancient_wasp.sql") },
    Migration { tag: "0005_fix_answers_conversation_cascade", when: 1786971600000, sql: include_str!("../migrations/0005_fix_answers_conversation_cascade.sql") },
    Migration { tag: "0006_nosy_gorilla_man", when: 1788612428770, sql: include_str!("../migrations/0006_nosy_gorilla_man.sql") },
    Migration { tag: "0007_slim_sprite", when: 1795446370854, sql: include_str!("../migrations/0007_slim_sprite.sql") },
    Migration { tag: "0008_fair_whizzer", when: 1795448823919, sql: include_str!("../migrations/0008_fair_whizzer.sql") },
    Migration { tag: "0009_bitter_shadowcat", when: 1795497928117, sql: include_str!("../migrations/0009_bitter_shadowcat.sql") },
    Migration { tag: "0010_mean_abomination", when: 1795500196888, sql: include_str!("../migrations/0010_mean_abomination.sql") },
    Migration { tag: "0011_acoustic_cable", when: 1795502142995, sql: include_str!("../migrations/0011_acoustic_cable.sql") },
    Migration { tag: "0012_bizarre_reaper", when: 1795502704214, sql: include_str!("../migrations/0012_bizarre_reaper.sql") },
    Migration { tag: "0013_nappy_maximus", when: 1795503546668, sql: include_str!("../migrations/0013_nappy_maximus.sql") },
    Migration { tag: "0014_cool_fallen_one", when: 1795504314384, sql: include_str!("../migrations/0014_cool_fallen_one.sql") },
    Migration { tag: "0015_unusual_meggan", when: 1795516364892, sql: include_str!("../migrations/0015_unusual_meggan.sql") },
    Migration { tag: "0016_slippery_praxagora", when: 1795518376487, sql: include_str!("../migrations/0016_slippery_praxagora.sql") },
    Migration { tag: "0017_tidy_daredevil", when: 1795519010577, sql: include_str!("../migrations/0017_tidy_daredevil.sql") },
    Migration { tag: "0018_futuristic_loners", when: 1795519210187, sql: include_str!("../migrations/0018_futuristic_loners.sql") },
    Migration { tag: "0019_uneven_black_widow", when: 1795519996766, sql: include_str!("../migrations/0019_uneven_black_widow.sql") },
    Migration { tag: "0020_lean_natasha_romanoff", when: 1795523648828, sql: include_str!("../migrations/0020_lean_natasha_romanoff.sql") },
    Migration { tag: "0021_tough_the_hand", when: 1795530564562, sql: include_str!("../migrations/0021_tough_the_hand.sql") },
    Migration { tag: "0022_task_risk_factors", when: 1795852800000, sql: include_str!("../migrations/0022_task_risk_factors.sql") },
    Migration { tag: "0023_policy_evidence", when: 1795852900000, sql: include_str!("../migrations/0023_policy_evidence.sql") },
];

fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Applies all unapplied Drizzle migrations (`0000`–`0023`) using Drizzle ORM's
/// exact `__drizzle_migrations` watermark protocol, then ensures `chunks_fts` exists.
pub fn run_migrations(conn: &mut Connection) -> Result<usize> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS "__drizzle_migrations" (
            id SERIAL PRIMARY KEY,
            hash text NOT NULL,
            created_at numeric
        );
        "#,
    )
    .context("creating __drizzle_migrations table")?;

    let last_created_at: Option<i64> = conn
        .query_row(
            r#"SELECT CAST(created_at AS INTEGER) FROM "__drizzle_migrations" ORDER BY created_at DESC LIMIT 1"#,
            [],
            |row| row.get(0),
        )
        .ok();

    let mut applied = 0usize;
    for m in MIGRATIONS {
        if last_created_at.is_some_and(|last| last >= m.when) {
            continue;
        }
        let toggles_fk = m.sql.contains("PRAGMA foreign_keys");
        let statements: Vec<&str> = m
            .sql
            .split("--> statement-breakpoint")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();

        if toggles_fk {
            // SQLite ignores PRAGMA foreign_keys inside transactions; execute outside TX.
            for stmt in &statements {
                conn.execute_batch(stmt)
                    .with_context(|| format!("applying migration {} statement", m.tag))?;
            }
            conn.execute_batch("PRAGMA foreign_keys = ON;")?;
            conn.execute(
                r#"INSERT INTO "__drizzle_migrations" ("hash", "created_at") VALUES (?1, ?2)"#,
                params![sha256_hex(m.sql), m.when],
            )
            .with_context(|| format!("recording migration {}", m.tag))?;
        } else {
            let tx = conn.transaction()?;
            for stmt in &statements {
                tx.execute_batch(stmt)
                    .with_context(|| format!("applying migration {} statement", m.tag))?;
            }
            tx.execute(
                r#"INSERT INTO "__drizzle_migrations" ("hash", "created_at") VALUES (?1, ?2)"#,
                params![sha256_hex(m.sql), m.when],
            )
            .with_context(|| format!("recording migration {}", m.tag))?;
            tx.commit()?;
        }
        applied += 1;
    }

    conn.execute_batch(
        "CREATE VIRTUAL TABLE IF NOT EXISTS chunks_fts USING fts5(content, tokenize = 'porter unicode61');
         CREATE INDEX IF NOT EXISTS links_source_chunk_idx ON links (source_chunk_id);
         CREATE INDEX IF NOT EXISTS links_target_doc_idx ON links (target_document_id);
         CREATE INDEX IF NOT EXISTS chunks_doc_order_idx ON chunks (document_id, order_index);",
    )
    .context("ensuring chunks_fts and performance indexes")?;

    Ok(applied)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_all_24_migrations_and_is_idempotent() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();

        let first = run_migrations(&mut conn).unwrap();
        assert_eq!(first, 24);

        let second = run_migrations(&mut conn).unwrap();
        assert_eq!(second, 0);

        // Verify representative tables across early and latest migrations + FTS5
        for table in [
            "projects",
            "documents",
            "chunks",
            "chunks_fts",
            "embeddings",
            "links",
            "spaces",
            "orchestrators",
            "tasks",
            "policy_decisions",
            "policy_outcomes",
            "policy_evaluations",
            "project_links",
            "checkpoints",
        ] {
            let exists: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE name = ?1",
                    params![table],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(exists >= 1, "expected table {table} to exist");
        }
    }
}

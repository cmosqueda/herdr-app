pub mod ask;
pub mod ingest;
pub mod linked_notes;
pub mod parse;
pub mod search;

pub use ask::{
    AskResultDto, CitationDto, ConversationDto, TurnDto, ask_question, delete_conversation,
    get_conversation_turns, list_conversations,
};
pub use ingest::{SyncResultDto, is_unsafe_root_dir, rebuild_fts_if_needed, sync_project};
pub use linked_notes::{
    ChunkDto, DocumentDetailDto, LinkedNoteSummaryDto, NeighborItemDto, NoteNeighborsDto,
    get_document_detail, get_note_neighbors, list_notes,
};
pub use parse::{ParsedChunk, ParsedDocument, ParsedLink, parse_code, parse_markdown};
pub use search::{SearchHitDto, SearchScope, hybrid_search, resolve_scope_ids, search_by_document};

#[cfg(test)]
mod tests {
    use super::*;
    use rocket_storage::{DataDirSource, RetrievalMode, RocketDb};
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn end_to_end_ingest_search_two_hop_and_linked_notes() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("rocket-rag-e2e-{}-{nanos}", std::process::id()));
        let docs_dir = root.join("docs");
        fs::create_dir_all(&docs_dir).unwrap();

        fs::write(
            docs_dir.join("architecture.md"),
            "---\ntitle: Architecture\nq_value: 0.9\n---\n# Architecture\nRocket ADE uses [[auth-flow]] for local security.\n",
        )
        .unwrap();
        fs::write(
            docs_dir.join("auth-flow.md"),
            "---\ntitle: Auth Flow\nq_value: 0.8\n---\n# Auth Flow\nBearer tokens protect loopback routes. See [[encryption-rules]].\n",
        )
        .unwrap();
        fs::write(
            docs_dir.join("encryption-rules.md"),
            "---\ntitle: Encryption Rules\nq_value: 0.85\n---\n# Encryption Rules\nAES-256-GCM protects stored API keys at rest.\n",
        )
        .unwrap();

        let mut db = RocketDb::open(root.join("data"), DataDirSource::Bootstrap, RetrievalMode::FtsOnly).unwrap();
        let proj = db.create_project("TestRepo").unwrap();
        db.add_watched_folder(proj.id, &docs_dir.to_string_lossy()).unwrap();

        let sync = sync_project(&mut db, proj.id).unwrap();
        assert_eq!(sync.documents_indexed, 3);
        assert_eq!(sync.links_resolved, 2);

        // Second sync short-circuits via SHA-256 hash
        let sync2 = sync_project(&mut db, proj.id).unwrap();
        assert_eq!(sync2.documents_indexed, 0);
        assert_eq!(sync2.documents_skipped, 3);

        // Search for "Architecture" should pull 1-hop "Auth Flow" and 2-hop "Encryption Rules"!
        let hits = search_by_document(&db, Some(proj.id), SearchScope::Project, "Architecture", 10, None, None).unwrap();
        assert!(hits.iter().any(|h| h.document_title == "Architecture" && h.hop == 0));
        assert!(hits.iter().any(|h| h.document_title == "Auth Flow" && h.hop == 1));
        assert!(hits.iter().any(|h| h.document_title == "Encryption Rules" && h.hop == 2));

        // Linked Notes / 2-Hop Neighbor List check
        let notes = list_notes(&db, Some(proj.id), SearchScope::Project, None, 20).unwrap();
        assert_eq!(notes.len(), 3);
        let arch = notes.iter().find(|n| n.title == "Architecture").unwrap();
        let neighbors = get_note_neighbors(&db, arch.id, SearchScope::Project).unwrap();
        assert_eq!(neighbors.outgoing.len(), 1);
        assert_eq!(neighbors.outgoing[0].title, "Auth Flow");
        assert_eq!(neighbors.two_hop.len(), 1);
        assert_eq!(neighbors.two_hop[0].title, "Encryption Rules");
        assert_eq!(neighbors.two_hop[0].via_title.as_deref(), Some("Auth Flow"));

        drop(db);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    #[ignore = "local benchmark against ROCKET_BENCH_FOLDER"]
    fn bench_real_folder_sync() {
        let folder = std::env::var("ROCKET_BENCH_FOLDER").expect("set ROCKET_BENCH_FOLDER");
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let data_dir = std::env::temp_dir().join(format!("rocket-bench-sync-{}-{nanos}", std::process::id()));
        let mut db = RocketDb::open(data_dir.clone(), DataDirSource::Bootstrap, RetrievalMode::FtsOnly).unwrap();
        let proj = db.create_project("Bench").unwrap();
        db.add_watched_folder(proj.id, &folder).unwrap();
        let res1 = sync_project(&mut db, proj.id).unwrap();
        let res2 = sync_project(&mut db, proj.id).unwrap();
        let t_notes = std::time::Instant::now();
        let notes = list_notes(&db, Some(proj.id), SearchScope::Project, None, 60).unwrap();
        let notes_ms = t_notes.elapsed().as_millis();
        let t_search = std::time::Instant::now();
        let hits = search_by_document(&db, Some(proj.id), SearchScope::Project, "auth", 20, None, None).unwrap();
        let search_ms = t_search.elapsed().as_millis();
        println!(
            "COLD: scanned={} indexed={} chunks={} links={} elapsed_ms={}",
            res1.files_scanned, res1.documents_indexed, res1.chunks_indexed, res1.links_resolved, res1.elapsed_ms
        );
        println!(
            "WARM: scanned={} skipped={} elapsed_ms={}",
            res2.files_scanned, res2.documents_skipped, res2.elapsed_ms
        );
        println!("QUERY: list_notes={} ({}ms) search_hits={} ({}ms)", notes.len(), notes_ms, hits.len(), search_ms);
        drop(db);
        let _ = fs::remove_dir_all(&data_dir);
    }
}

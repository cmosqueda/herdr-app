use rocket_embed::{
    DEFAULT_LIGHT_MODEL, WorkerRequest, WorkerResponse, embed_pending_chunks, embed_text_384,
};
use rocket_storage::{DataDirSource, RetrievalMode, RocketDb};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn main() {
    let idle_secs: u64 = std::env::var("ROCKET_EMBED_IDLE_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(60)
        .max(1);

    let last_activity = Arc::new(AtomicU64::new(now_secs()));
    let watch = last_activity.clone();
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_millis(500));
        let last = watch.load(Ordering::Relaxed);
        if now_secs().saturating_sub(last) >= idle_secs {
            std::process::exit(0);
        }
    });

    let stdin = io::stdin();
    let mut stdout = io::stdout();
    for line in stdin.lock().lines() {
        let Ok(raw) = line else { break };
        let trimmed = raw.trim().trim_start_matches('\u{feff}');
        if trimmed.is_empty() {
            continue;
        }
        last_activity.store(now_secs(), Ordering::Relaxed);

        let resp = match serde_json::from_str::<WorkerRequest>(trimmed) {
            Ok(WorkerRequest::Ping) => WorkerResponse {
                ok: true,
                model: Some(DEFAULT_LIGHT_MODEL.to_owned()),
                vector: None,
                embedded: None,
                remaining: None,
                error: None,
            },
            Ok(WorkerRequest::Shutdown) => {
                let _ = writeln!(stdout, r#"{{"ok":true}}"#);
                let _ = stdout.flush();
                break;
            }
            Ok(WorkerRequest::EmbedQuery { text }) => WorkerResponse {
                ok: true,
                model: Some(DEFAULT_LIGHT_MODEL.to_owned()),
                vector: Some(embed_text_384(&text)),
                embedded: None,
                remaining: None,
                error: None,
            },
            Ok(WorkerRequest::EmbedPending { data_dir, batch }) => {
                match RocketDb::open(
                    PathBuf::from(data_dir),
                    DataDirSource::Bootstrap,
                    RetrievalMode::HybridLight,
                )
                .and_then(|mut db| embed_pending_chunks(&mut db, batch))
                {
                    Ok((embedded, remaining)) => WorkerResponse {
                        ok: true,
                        model: Some(DEFAULT_LIGHT_MODEL.to_owned()),
                        vector: None,
                        embedded: Some(embedded),
                        remaining: Some(remaining),
                        error: None,
                    },
                    Err(e) => WorkerResponse {
                        ok: false,
                        model: None,
                        vector: None,
                        embedded: None,
                        remaining: None,
                        error: Some(e.to_string()),
                    },
                }
            }
            Err(e) => WorkerResponse {
                ok: false,
                model: None,
                vector: None,
                embedded: None,
                remaining: None,
                error: Some(format!("invalid request: {e}")),
            },
        };

        if let Ok(json) = serde_json::to_string(&resp) {
            let _ = writeln!(stdout, "{json}");
            let _ = stdout.flush();
        }
    }
}

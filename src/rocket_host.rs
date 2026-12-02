//! In-process Rust `HostModule` (`import * as rocket from "rocket"`) backed by
//! `rocket-storage`, `rocket-rag`, and on-demand `rocket-embed`. Zero HTTP server,
//! zero WebSockets, zero Node.js.

use crate::mods::{from_host, to_host};
use anyhow::{Result, anyhow};
use herdr_shell::{HostError, HostModule, HostValue};
use rocket_embed::{DEFAULT_LIGHT_MODEL, WorkerRequest, WorkerResponse};
use rocket_rag::{
    SearchScope, ask_question, delete_conversation, get_conversation_turns, get_document_detail,
    get_note_neighbors, is_unsafe_root_dir, list_conversations, list_notes, search_by_document,
    sync_project,
};
use rocket_storage::{
    BootstrapConfig, DataDirSource, RetrievalMode, RocketDb, StorageStatusDto, SystemPaths,
    check_writable, resolve_data_dir, write_bootstrap,
};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, OnceLock};

static STORE: OnceLock<Mutex<Option<RocketDb>>> = OnceLock::new();
static EMBED_WORKER: OnceLock<Mutex<Option<EmbedClient>>> = OnceLock::new();

fn store() -> &'static Mutex<Option<RocketDb>> {
    STORE.get_or_init(|| Mutex::new(None))
}

fn embed_slot() -> &'static Mutex<Option<EmbedClient>> {
    EMBED_WORKER.get_or_init(|| Mutex::new(None))
}

struct EmbedClient {
    child: Child,
}

impl EmbedClient {
    fn binary_path() -> Option<PathBuf> {
        let exe = std::env::current_exe().ok()?;
        let dir = exe.parent()?;
        let name = if cfg!(windows) {
            "rocket-embed.exe"
        } else {
            "rocket-embed"
        };
        let candidate = dir.join(name);
        candidate.is_file().then_some(candidate)
    }

    fn spawn() -> Option<Self> {
        let bin = Self::binary_path()?;
        let mut cmd = Command::new(bin);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let child = cmd.spawn().ok()?;
        Some(Self { child })
    }

    fn call(&mut self, req: &WorkerRequest) -> Option<WorkerResponse> {
        // If worker already self-exited after idle timeout, respawn lazily.
        if self.child.try_wait().ok().flatten().is_some() {
            *self = Self::spawn()?;
        }
        let stdin = self.child.stdin.as_mut()?;
        let line = serde_json::to_string(req).ok()?;
        writeln!(stdin, "{line}").ok()?;
        stdin.flush().ok()?;
        let stdout = self.child.stdout.as_mut()?;
        let mut reader = BufReader::new(stdout);
        let mut resp_line = String::new();
        reader.read_line(&mut resp_line).ok()?;
        serde_json::from_str::<WorkerResponse>(resp_line.trim()).ok()
    }
}

/// Calls the ephemeral `rocket-embed` worker if `retrieval_mode != fts_only`.
/// Never spawns a worker in `fts_only` mode (0 MB ML RAM).
fn embed_query_if_enabled(mode: RetrievalMode, query: &str) -> Option<(Vec<f32>, &'static str)> {
    if mode == RetrievalMode::FtsOnly {
        return None;
    }
    let mut guard = embed_slot().lock().ok()?;
    if guard.is_none() {
        *guard = EmbedClient::spawn();
    }
    let client = guard.as_mut()?;
    let resp = client.call(&WorkerRequest::EmbedQuery {
        text: query.to_owned(),
    })?;
    if resp.ok {
        resp.vector.map(|v| (v, DEFAULT_LIGHT_MODEL))
    } else {
        None
    }
}

fn kick_embed_pending_if_enabled(mode: RetrievalMode, data_dir: String) {
    if mode == RetrievalMode::FtsOnly {
        return;
    }
    std::thread::spawn(move || {
        let Ok(mut guard) = embed_slot().lock() else {
            return;
        };
        if guard.is_none() {
            *guard = EmbedClient::spawn();
        }
        let Some(client) = guard.as_mut() else {
            return;
        };
        let _ = client.call(&WorkerRequest::EmbedPending {
            data_dir,
            batch: 32,
        });
    });
}

/// Initializes the shared `RocketDb` using the 4-tier `resolve_data_dir()` contract.
pub fn init_from_resolved() -> Result<StorageStatusDto> {
    let res = resolve_data_dir();
    if let Some(ref w) = res.warning {
        tracing::warn!("rocket-storage: {w}");
    }
    init_with(res.dir, res.source, res.retrieval_mode)
}

/// Opens (or re-opens) the shared `RocketDb` at `data_dir` and returns its status.
pub fn init_with(
    data_dir: PathBuf,
    source: DataDirSource,
    retrieval_mode: RetrievalMode,
) -> Result<StorageStatusDto> {
    let db = RocketDb::open(data_dir, source, retrieval_mode)?;
    let status = db.status()?;
    let mut guard = store()
        .lock()
        .map_err(|_| anyhow!("rocket storage lock poisoned"))?;
    *guard = Some(db);
    tracing::info!(
        "rocket-storage ready: dir={} projects={} docs={} migrations_applied={}",
        status.data_dir,
        status.project_count,
        status.document_count,
        status.migrations_applied
    );
    Ok(status)
}

fn with_db<T>(f: impl FnOnce(&mut RocketDb) -> Result<T>) -> std::result::Result<T, HostError> {
    let mut guard = store()
        .lock()
        .map_err(|_| HostError::new("rocket storage lock poisoned"))?;
    let db = guard
        .as_mut()
        .ok_or_else(|| HostError::new("rocket storage is not initialized yet"))?;
    f(db).map_err(|e| HostError::new(e.to_string()))
}

fn arg_i64(v: Option<&HostValue>, name: &str) -> std::result::Result<i64, HostError> {
    match v {
        Some(HostValue::Number(n)) if n.is_finite() => Ok(*n as i64),
        _ => Err(HostError::new(format!("missing numeric argument `{name}`"))),
    }
}

fn opt_i64(v: Option<&HostValue>) -> Option<i64> {
    match v {
        Some(HostValue::Number(n)) if n.is_finite() => Some(*n as i64),
        _ => None,
    }
}

fn opt_str(v: Option<&HostValue>) -> Option<String> {
    match v {
        Some(HostValue::Str(s)) if !s.trim().is_empty() => Some(s.clone()),
        _ => None,
    }
}

fn to_json_host<T: serde::Serialize>(val: &T) -> std::result::Result<HostValue, HostError> {
    let v = serde_json::to_value(val).map_err(|e| HostError::new(e.to_string()))?;
    Ok(to_host(&v))
}

/// Builds the `"rocket"` native Rust host module injected into `herdr-shell`.
pub fn module() -> HostModule {
    HostModule::new("rocket")
        .function("status", |_| {
            let guard = store()
                .lock()
                .map_err(|_| HostError::new("rocket storage lock poisoned"))?;
            match guard.as_ref() {
                None => Ok(to_host(&json!({ "ready": false }))),
                Some(db) => {
                    let s = db.status().map_err(|e| HostError::new(e.to_string()))?;
                    let mut v = serde_json::to_value(&s).map_err(|e| HostError::new(e.to_string()))?;
                    if let Value::Object(ref mut m) = v {
                        m.insert("ready".into(), Value::Bool(true));
                    }
                    Ok(to_host(&v))
                }
            }
        })
        .function("storageStats", |_| {
            let stats = with_db(|db| Ok(db.storage_stats()))?;
            to_json_host(&stats)
        })
        .function("compactStorage", |_| {
            let res = with_db(|db| db.compact())?;
            to_json_host(&res)
        })
        .function("listProjects", |_| {
            let projects = with_db(|db| db.list_projects())?;
            to_json_host(&projects)
        })
        .function("createProject", |a| {
            let name = a.string(0)?.to_owned();
            let p = with_db(|db| db.create_project(&name))?;
            to_json_host(&p)
        })
        .function("renameProject", |a| {
            let id = arg_i64(a.get(0), "id")?;
            let name = a.string(1)?.to_owned();
            let ok = with_db(|db| db.rename_project(id, &name))?;
            Ok(HostValue::Bool(ok))
        })
        .function("deleteProject", |a| {
            let id = arg_i64(a.get(0), "id")?;
            let ok = with_db(|db| db.delete_project(id))?;
            Ok(HostValue::Bool(ok))
        })
        .function("listFolders", |a| {
            let project_id = arg_i64(a.get(0), "projectId")?;
            let folders = with_db(|db| db.list_watched_folders(project_id))?;
            to_json_host(&folders)
        })
        .function("addFolder", |a| {
            let project_id = arg_i64(a.get(0), "projectId")?;
            let path = a.string(1)?.to_owned();
            let folder = with_db(|db| db.add_watched_folder(project_id, &path))?;
            to_json_host(&folder)
        })
        .function("removeFolder", |a| {
            let folder_id = arg_i64(a.get(0), "folderId")?;
            let ok = with_db(|db| db.remove_watched_folder(folder_id))?;
            Ok(HostValue::Bool(ok))
        })
        .function("listProjectLinks", |a| {
            let project_id = arg_i64(a.get(0), "projectId")?;
            let ids = with_db(|db| db.list_project_links(project_id))?;
            to_json_host(&ids)
        })
        .function("setProjectLinks", |a| {
            let project_id = arg_i64(a.get(0), "projectId")?;
            let ids: Vec<i64> = a
                .get(1)
                .map(from_host)
                .and_then(|v| v.as_array().cloned())
                .unwrap_or_default()
                .into_iter()
                .filter_map(|v| v.as_i64())
                .collect();
            let saved = with_db(|db| db.set_project_links(project_id, &ids))?;
            to_json_host(&saved)
        })
        .function("getSetting", |a| {
            let key = a.string(0)?.to_owned();
            let val = with_db(|db| db.get_setting(&key))?;
            Ok(val.map(HostValue::from).unwrap_or(HostValue::Null))
        })
        .function("setSetting", |a| {
            let key = a.string(0)?.to_owned();
            let val = a.string(1)?.to_owned();
            with_db(|db| db.set_setting(&key, &val))?;
            Ok(HostValue::Null)
        })
        .function("setDataDir", |a| {
            let raw_dir = a.string(0)?.to_owned();
            let mode = opt_str(a.get(1))
                .map(|s| RetrievalMode::from_str_lossy(&s))
                .unwrap_or_else(|| resolve_data_dir().retrieval_mode);
            let verified = check_writable(Path::new(&raw_dir)).map_err(HostError::new)?;
            let sys = SystemPaths::from_env();
            write_bootstrap(
                &sys,
                &BootstrapConfig {
                    data_dir: Some(verified.to_string_lossy().into_owned()),
                    setup_done: true,
                    retrieval_mode: mode,
                },
            )
            .map_err(HostError::new)?;
            let status = init_with(verified, DataDirSource::Bootstrap, mode)
                .map_err(|e| HostError::new(e.to_string()))?;
            to_json_host(&status)
        })
        .async_function("pickFolder", |a| {
            let prompt = opt_str(a.get(0)).unwrap_or_else(|| "Choose folder".to_owned());
            let picked = herdr_shell::with_current_app(|cx| {
                cx.prompt_for_paths(gpui::PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: Some(prompt.into()),
                })
            });
            Ok(async move {
                let Some(rx) = picked else {
                    return Ok(HostValue::Null);
                };
                match rx.await {
                    Ok(Ok(Some(paths))) => Ok(paths
                        .into_iter()
                        .next()
                        .map(|p| HostValue::from(p.to_string_lossy().into_owned()))
                        .unwrap_or(HostValue::Null)),
                    _ => Ok(HostValue::Null),
                }
            })
        })
        // ---- Phase 2: Lightweight RAG, Linked Notes & Ask (all non-blocking WAL background tasks) ----
        .async_function("ensureProjectForFolder", |a| {
            let raw_folder = a.string(0)?.to_owned();
            let coords = with_db(|db| Ok(db.coords()))?;
            let (tx, rx) = async_channel::bounded(1);
            std::thread::spawn(move || {
                let (data_dir, source, mode) = coords;
                let res = (|| -> std::result::Result<Value, HostError> {
                    let p = Path::new(&raw_folder);
                    if !p.is_dir() {
                        return Err(HostError::new(format!("Folder does not exist: {raw_folder}")));
                    }
                    if is_unsafe_root_dir(p) {
                        return Ok(json!({
                            "skipped": true,
                            "reason": "Open or cd into a project folder (home and drive roots are skipped)."
                        }));
                    }
                    let norm = std::fs::canonicalize(p)
                        .unwrap_or_else(|_| p.to_path_buf())
                        .to_string_lossy()
                        .trim_start_matches(r"\\?\")
                        .to_owned();
                    let norm_lower = norm.replace('\\', "/").to_lowercase();

                    let bg_db = RocketDb::open_existing(data_dir, source, mode)
                        .map_err(|e| HostError::new(e.to_string()))?;
                    for project in bg_db.list_projects().map_err(|e| HostError::new(e.to_string()))? {
                        for f in bg_db
                            .list_watched_folders(project.id)
                            .map_err(|e| HostError::new(e.to_string()))?
                        {
                            if f.path.replace('\\', "/").to_lowercase() == norm_lower {
                                return serde_json::to_value(&project)
                                    .map_err(|e| HostError::new(e.to_string()));
                            }
                        }
                    }
                    let name = Path::new(&norm)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or("Workspace")
                        .to_owned();
                    let created = bg_db
                        .create_project(&name)
                        .map_err(|e| HostError::new(e.to_string()))?;
                    bg_db
                        .add_watched_folder(created.id, &norm)
                        .map_err(|e| HostError::new(e.to_string()))?;
                    serde_json::to_value(&created).map_err(|e| HostError::new(e.to_string()))
                })();
                let _ = tx.send_blocking(res);
            });
            Ok(async move {
                let val = rx
                    .recv()
                    .await
                    .map_err(|e| HostError::new(e.to_string()))??;
                Ok(to_host(&val))
            })
        })
        .async_function("syncProject", |a| {
            let project_id = arg_i64(a.get(0), "projectId")?;
            let coords = with_db(|db| Ok(db.coords()))?;
            let (tx, rx) = async_channel::bounded(1);
            std::thread::spawn(move || {
                let (data_dir, source, mode) = coords;
                let dir_str = data_dir.to_string_lossy().into_owned();
                let res = RocketDb::open_existing(data_dir, source, mode)
                    .and_then(|mut bg_db| sync_project(&mut bg_db, project_id))
                    .map(|sync| (sync, mode, dir_str))
                    .map_err(|e| HostError::new(e.to_string()));
                let _ = tx.send_blocking(res);
            });
            Ok(async move {
                let res = rx
                    .recv()
                    .await
                    .map_err(|e| HostError::new(e.to_string()))??;
                let (sync, mode, data_dir) = res;
                kick_embed_pending_if_enabled(mode, data_dir);
                to_json_host(&sync)
            })
        })
        .async_function("search", |a| {
            let project_id = opt_i64(a.get(0));
            let query = a.string(1)?.to_owned();
            let scope = SearchScope::from_str_lossy(opt_str(a.get(2)).as_deref(), SearchScope::Linked);
            let limit = opt_i64(a.get(3)).unwrap_or(20).clamp(1, 50) as usize;
            let coords = with_db(|db| Ok(db.coords()))?;
            let (tx, rx) = async_channel::bounded(1);
            std::thread::spawn(move || {
                let (data_dir, source, mode) = coords;
                let qvec = embed_query_if_enabled(mode, &query);
                let res = RocketDb::open_existing(data_dir, source, mode)
                    .and_then(|bg_db| {
                        search_by_document(
                            &bg_db,
                            project_id,
                            scope,
                            &query,
                            limit,
                            qvec.as_ref().map(|(v, _)| v.as_slice()),
                            qvec.as_ref().map(|(_, m)| *m),
                        )
                    })
                    .map_err(|e| HostError::new(e.to_string()));
                let _ = tx.send_blocking(res);
            });
            Ok(async move {
                let hits = rx
                    .recv()
                    .await
                    .map_err(|e| HostError::new(e.to_string()))??;
                to_json_host(&hits)
            })
        })
        .async_function("listNotes", |a| {
            let project_id = opt_i64(a.get(0));
            let scope = SearchScope::from_str_lossy(opt_str(a.get(1)).as_deref(), SearchScope::Project);
            let filter = opt_str(a.get(2));
            let limit = opt_i64(a.get(3)).unwrap_or(60).clamp(1, 300) as usize;
            let coords = with_db(|db| Ok(db.coords()))?;
            let (tx, rx) = async_channel::bounded(1);
            std::thread::spawn(move || {
                let (data_dir, source, mode) = coords;
                let res = RocketDb::open_existing(data_dir, source, mode)
                    .and_then(|bg_db| list_notes(&bg_db, project_id, scope, filter.as_deref(), limit))
                    .map_err(|e| HostError::new(e.to_string()));
                let _ = tx.send_blocking(res);
            });
            Ok(async move {
                let notes = rx
                    .recv()
                    .await
                    .map_err(|e| HostError::new(e.to_string()))??;
                to_json_host(&notes)
            })
        })
        .async_function("noteNeighbors", |a| {
            let doc_id = arg_i64(a.get(0), "documentId")?;
            let scope = SearchScope::from_str_lossy(opt_str(a.get(1)).as_deref(), SearchScope::Project);
            let coords = with_db(|db| Ok(db.coords()))?;
            let (tx, rx) = async_channel::bounded(1);
            std::thread::spawn(move || {
                let (data_dir, source, mode) = coords;
                let res = RocketDb::open_existing(data_dir, source, mode)
                    .and_then(|bg_db| get_note_neighbors(&bg_db, doc_id, scope))
                    .map_err(|e| HostError::new(e.to_string()));
                let _ = tx.send_blocking(res);
            });
            Ok(async move {
                let neighbors = rx
                    .recv()
                    .await
                    .map_err(|e| HostError::new(e.to_string()))??;
                to_json_host(&neighbors)
            })
        })
        .async_function("getDocument", |a| {
            let doc_id = arg_i64(a.get(0), "documentId")?;
            let coords = with_db(|db| Ok(db.coords()))?;
            let (tx, rx) = async_channel::bounded(1);
            std::thread::spawn(move || {
                let (data_dir, source, mode) = coords;
                let res = RocketDb::open_existing(data_dir, source, mode)
                    .and_then(|bg_db| get_document_detail(&bg_db, doc_id))
                    .map_err(|e| HostError::new(e.to_string()));
                let _ = tx.send_blocking(res);
            });
            Ok(async move {
                let detail = rx
                    .recv()
                    .await
                    .map_err(|e| HostError::new(e.to_string()))??;
                to_json_host(&detail)
            })
        })
        .async_function("ask", |a| {
            let project_id = arg_i64(a.get(0), "projectId")?;
            let question = a.string(1)?.to_owned();
            let scope = SearchScope::from_str_lossy(opt_str(a.get(2)).as_deref(), SearchScope::Linked);
            let conversation_id = opt_i64(a.get(3));
            let coords = with_db(|db| Ok(db.coords()))?;
            let (tx, rx) = async_channel::bounded(1);
            std::thread::spawn(move || {
                let (data_dir, source, mode) = coords;
                let res = (|| -> std::result::Result<rocket_rag::AskResultDto, HostError> {
                    let qvec = embed_query_if_enabled(mode, &question);
                    let mut bg_db = RocketDb::open_existing(data_dir, source, mode)
                        .map_err(|e| HostError::new(e.to_string()))?;
                    ask_question(
                        &mut bg_db,
                        project_id,
                        scope,
                        &question,
                        conversation_id,
                        qvec.as_ref().map(|(v, _)| v.as_slice()),
                        qvec.as_ref().map(|(_, m)| *m),
                    )
                    .map_err(|e| HostError::new(e.to_string()))
                })();
                let _ = tx.send_blocking(res);
            });
            Ok(async move {
                let answer = rx
                    .recv()
                    .await
                    .map_err(|e| HostError::new(e.to_string()))??;
                to_json_host(&answer)
            })
        })
        .function("listConversations", |a| {
            let project_id = arg_i64(a.get(0), "projectId")?;
            let convs = with_db(|db| list_conversations(db, project_id))?;
            to_json_host(&convs)
        })
        .function("getConversationTurns", |a| {
            let conv_id = arg_i64(a.get(0), "conversationId")?;
            let turns = with_db(|db| get_conversation_turns(db, conv_id))?;
            to_json_host(&turns)
        })
        .function("deleteConversation", |a| {
            let conv_id = arg_i64(a.get(0), "conversationId")?;
            let ok = with_db(|db| delete_conversation(db, conv_id))?;
            Ok(HostValue::Bool(ok))
        })
}

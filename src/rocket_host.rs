//! In-process Rust `HostModule` (`import * as rocket from "rocket"`) backed by
//! `rocket-storage`. Zero HTTP server, zero WebSockets, zero Node.js.

use crate::mods::{from_host, to_host};
use anyhow::{Result, anyhow};
use herdr_shell::{HostError, HostModule, HostValue};
use rocket_storage::{
    BootstrapConfig, DataDirSource, RetrievalMode, RocketDb, StorageStatusDto, SystemPaths,
    check_writable, resolve_data_dir, write_bootstrap,
};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

static STORE: OnceLock<Mutex<Option<RocketDb>>> = OnceLock::new();

fn store() -> &'static Mutex<Option<RocketDb>> {
    STORE.get_or_init(|| Mutex::new(None))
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
            let mode = a
                .get(1)
                .and_then(|v| match v {
                    HostValue::Str(s) => Some(RetrievalMode::from_str_lossy(s)),
                    _ => None,
                })
                .unwrap_or_else(|| resolve_data_dir().retrieval_mode);
            let verified = check_writable(std::path::Path::new(&raw_dir))
                .map_err(HostError::new)?;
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
            let prompt = a
                .get(0)
                .and_then(|v| match v {
                    HostValue::Str(s) if !s.trim().is_empty() => Some(s.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| "Choose folder".to_owned());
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
}

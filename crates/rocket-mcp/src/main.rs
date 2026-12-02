//! Native Rust stdio MCP server (`rocket-mcp`) for coding agent CLIs.
//! Opens the local SQLite database directly via `rocket-storage` + `rocket-rag`
//! and delegates terminal tools to `hc` (`herdr-core`). stdout is strictly
//! reserved for JSON-RPC 2.0 MCP frames; diagnostics go to stderr.

use anyhow::{Result, anyhow};
use rocket_rag::{
    SearchScope, get_document_detail, get_note_neighbors, hybrid_search, list_notes,
};
use rocket_storage::{RocketDb, resolve_data_dir};
use rusqlite::params;
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn hc_binary() -> PathBuf {
    if let Ok(bin) = std::env::var("HC_BIN") {
        let trimmed = bin.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    #[cfg(windows)]
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let candidate = PathBuf::from(local)
            .join("Programs")
            .join("herdr-core")
            .join("hc.exe");
        if candidate.is_file() {
            return candidate;
        }
    }
    PathBuf::from("hc")
}

fn run_hc(args: &[String]) -> Result<String> {
    let session = std::env::var("HC_SESSION").unwrap_or_else(|_| "rocket".to_owned());
    let mut cmd = Command::new(hc_binary());
    cmd.args(args).env("HC_SESSION", session);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output()?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
    if !out.status.success() {
        return Err(anyhow!(
            "hc {:?} failed: {}",
            args,
            if stderr.is_empty() { stdout } else { stderr }
        ));
    }
    Ok(if stdout.is_empty() { "(ok)".to_owned() } else { stdout })
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "rag_list_projects",
            "description": "List local knowledge-base projects (id and name).",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "rag_search",
            "description": "Hybrid (FTS5 + RRF + Q-value + 2-hop link expansion) search over indexed docs and source code.",
            "inputSchema": {
                "type": "object",
                "required": ["query"],
                "properties": {
                    "query": { "type": "string" },
                    "project_id": { "type": "integer" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 20 },
                    "scope": { "type": "string", "enum": ["project", "linked", "all"] }
                }
            }
        },
        {
            "name": "rag_get_document",
            "description": "Fetch the full ordered chunks of an indexed document by document_id.",
            "inputSchema": {
                "type": "object",
                "required": ["document_id"],
                "properties": {
                    "document_id": { "type": "integer" },
                    "project_id": { "type": "integer" }
                }
            }
        },
        {
            "name": "rag_linked_notes",
            "description": "List top linked notes or inspect 1-hop outgoing, 1-hop backlinks, and 2-hop neighbors for a document_id.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "document_id": { "type": "integer" },
                    "project_id": { "type": "integer" },
                    "scope": { "type": "string", "enum": ["project", "linked", "all"] },
                    "filter": { "type": "string" }
                }
            }
        },
        {
            "name": "term_list",
            "description": "List active herdr-core terminals.",
            "inputSchema": {
                "type": "object",
                "properties": { "all": { "type": "boolean" } }
            }
        },
        {
            "name": "term_run",
            "description": "Start a command or shell in herdr-core.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "command": { "type": "array", "items": { "type": "string" } },
                    "cwd": { "type": "string" },
                    "name": { "type": "string" },
                    "keep": { "type": "boolean" }
                }
            }
        },
        {
            "name": "term_send",
            "description": "Send input text to a herdr-core terminal.",
            "inputSchema": {
                "type": "object",
                "required": ["terminal", "text"],
                "properties": {
                    "terminal": { "type": "string" },
                    "text": { "type": "string" }
                }
            }
        },
        {
            "name": "term_read",
            "description": "Read screen text/history from a herdr-core terminal.",
            "inputSchema": {
                "type": "object",
                "required": ["terminal"],
                "properties": {
                    "terminal": { "type": "string" },
                    "tail": { "type": "integer" }
                }
            }
        },
        {
            "name": "term_wait",
            "description": "Wait for a terminal to finish or match output.",
            "inputSchema": {
                "type": "object",
                "required": ["terminal"],
                "properties": {
                    "terminal": { "type": "string" },
                    "timeout": { "type": "integer" }
                }
            }
        },
        {
            "name": "term_interrupt",
            "description": "Send Ctrl+C to a terminal.",
            "inputSchema": {
                "type": "object",
                "required": ["terminal"],
                "properties": { "terminal": { "type": "string" } }
            }
        },
        {
            "name": "term_kill",
            "description": "Kill a herdr-core terminal.",
            "inputSchema": {
                "type": "object",
                "required": ["terminal"],
                "properties": { "terminal": { "type": "string" } }
            }
        },
        {
            "name": "task_list",
            "description": "List tasks in the project orchestration graph.",
            "inputSchema": {
                "type": "object",
                "properties": { "project_id": { "type": "integer" } }
            }
        },
        {
            "name": "task_create",
            "description": "Create a task in SQLite with optional dependency task IDs.",
            "inputSchema": {
                "type": "object",
                "required": ["title"],
                "properties": {
                    "title": { "type": "string" },
                    "description": { "type": "string" },
                    "role": { "type": "string" },
                    "depends_on": { "type": "array", "items": { "type": "integer" } },
                    "project_id": { "type": "integer" }
                }
            }
        },
        {
            "name": "task_complete",
            "description": "Mark a task completed and unblock satisfied downstream tasks.",
            "inputSchema": {
                "type": "object",
                "required": ["task_id", "summary"],
                "properties": {
                    "task_id": { "type": "integer" },
                    "summary": { "type": "string" }
                }
            }
        }
    ])
}

fn default_project_id(db: &RocketDb, given: Option<i64>) -> Result<Option<i64>> {
    if let Some(id) = given {
        return Ok(Some(id));
    }
    Ok(db.list_projects()?.first().map(|p| p.id))
}

fn call_tool(db: &mut RocketDb, name: &str, args: &Value) -> Result<String> {
    match name {
        "rag_list_projects" => {
            let projects = db.list_projects()?;
            if projects.is_empty() {
                return Ok("No projects yet.".to_owned());
            }
            Ok(projects
                .iter()
                .map(|p| format!("{}: {}", p.id, p.name))
                .collect::<Vec<_>>()
                .join("\n"))
        }
        "rag_search" => {
            let query = args["query"]
                .as_str()
                .ok_or_else(|| anyhow!("missing query"))?;
            let pid = default_project_id(db, args["project_id"].as_i64())?;
            if pid.is_none() {
                return Ok("No projects yet.".to_owned());
            }
            let limit = args["limit"].as_u64().unwrap_or(6) as usize;
            let scope = SearchScope::from_str_lossy(args["scope"].as_str(), SearchScope::Linked);
            let hits = hybrid_search(db, pid, scope, query, limit, None, None)?;
            if hits.is_empty() {
                return Ok("No matching passages.".to_owned());
            }
            Ok(hits
                .iter()
                .enumerate()
                .map(|(i, h)| {
                    let hop = if h.hop > 0 {
                        format!(" [{}-hop link]", h.hop)
                    } else {
                        String::new()
                    };
                    let heading = if h.heading_path.is_empty() {
                        "(intro)"
                    } else {
                        &h.heading_path
                    };
                    format!(
                        "[{}] ({}) {} — {}{} (Q: {:.2})\nsource: {} (document_id {}, score {:.3})\n{}",
                        i + 1,
                        h.project_name,
                        h.document_title,
                        heading,
                        hop,
                        h.q_value,
                        h.document_path,
                        h.document_id,
                        h.score,
                        h.content
                    )
                })
                .collect::<Vec<_>>()
                .join("\n\n---\n\n"))
        }
        "rag_get_document" => {
            let doc_id = args["document_id"]
                .as_i64()
                .ok_or_else(|| anyhow!("missing document_id"))?;
            let doc = get_document_detail(db, doc_id)?;
            let body = doc
                .chunks
                .iter()
                .map(|c| c.content.as_str())
                .collect::<Vec<_>>()
                .join("\n\n");
            Ok(format!(
                "# {}\nproject: {}\nsource: {}\n\n{}",
                doc.title, doc.project_name, doc.path, body
            ))
        }
        "rag_linked_notes" => {
            let scope = SearchScope::from_str_lossy(args["scope"].as_str(), SearchScope::Linked);
            if let Some(doc_id) = args["document_id"].as_i64() {
                let n = get_note_neighbors(db, doc_id, scope)?;
                let mut lines = vec![format!(
                    "# {} (id {}, Q: {:.2})\nsource: {}",
                    n.note.title, n.note.id, n.note.q_value, n.note.path
                )];
                lines.push("\nOutgoing (1-hop):".to_owned());
                if n.outgoing.is_empty() {
                    lines.push("  (none)".to_owned());
                } else {
                    for x in &n.outgoing {
                        lines.push(format!("  -> {} (id {}, {}, Q: {:.2})", x.title, x.id, x.link_type, x.q_value));
                    }
                }
                lines.push("\nBacklinks (1-hop):".to_owned());
                if n.incoming.is_empty() {
                    lines.push("  (none)".to_owned());
                } else {
                    for x in &n.incoming {
                        lines.push(format!("  <- {} (id {}, {}, Q: {:.2})", x.title, x.id, x.link_type, x.q_value));
                    }
                }
                lines.push("\n2-Hop Neighbors:".to_owned());
                if n.two_hop.is_empty() {
                    lines.push("  (none)".to_owned());
                } else {
                    for x in &n.two_hop {
                        lines.push(format!(
                            "  ~> {} (id {}, via {}, Q: {:.2})",
                            x.title,
                            x.id,
                            x.via_title.as_deref().unwrap_or("?"),
                            x.q_value
                        ));
                    }
                }
                Ok(lines.join("\n"))
            } else {
                let pid = default_project_id(db, args["project_id"].as_i64())?;
                let notes = list_notes(db, pid, scope, args["filter"].as_str(), 30)?;
                if notes.is_empty() {
                    return Ok("No indexed notes.".to_owned());
                }
                Ok(notes
                    .iter()
                    .map(|n| {
                        format!(
                            "#{}: {} [{}] (out:{}, in:{}, Q:{:.2}) — {}",
                            n.id, n.title, n.kind, n.outgoing_count, n.incoming_count, n.q_value, n.path
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n"))
            }
        }
        "term_list" => {
            let mut cmd_args = vec!["ls".to_owned()];
            if args["all"].as_bool().unwrap_or(false) {
                cmd_args.push("--all".to_owned());
            }
            run_hc(&cmd_args)
        }
        "term_run" => {
            let mut cmd_args = vec!["run".to_owned()];
            if args["keep"].as_bool().unwrap_or(false) {
                cmd_args.push("--keep".to_owned());
            }
            if let Some(cwd) = args["cwd"].as_str() {
                cmd_args.extend(["--cwd".to_owned(), cwd.to_owned()]);
            }
            if let Some(n) = args["name"].as_str() {
                cmd_args.extend(["--name".to_owned(), n.to_owned()]);
            }
            if let Some(arr) = args["command"].as_array() {
                cmd_args.push("--".to_owned());
                for item in arr {
                    if let Some(s) = item.as_str() {
                        cmd_args.push(s.to_owned());
                    }
                }
            }
            run_hc(&cmd_args)
        }
        "term_send" => {
            let t = args["terminal"].as_str().ok_or_else(|| anyhow!("missing terminal"))?;
            let text = args["text"].as_str().ok_or_else(|| anyhow!("missing text"))?;
            run_hc(&["send".to_owned(), t.to_owned(), text.to_owned()])
        }
        "term_read" => {
            let t = args["terminal"].as_str().ok_or_else(|| anyhow!("missing terminal"))?;
            let mut cmd_args = vec!["read".to_owned(), t.to_owned()];
            if let Some(tail) = args["tail"].as_i64() {
                cmd_args.extend(["--tail".to_owned(), tail.to_string()]);
            }
            run_hc(&cmd_args)
        }
        "term_wait" => {
            let t = args["terminal"].as_str().ok_or_else(|| anyhow!("missing terminal"))?;
            let mut cmd_args = vec!["wait".to_owned(), t.to_owned()];
            if let Some(to) = args["timeout"].as_i64() {
                cmd_args.extend(["--timeout".to_owned(), to.to_string()]);
            }
            run_hc(&cmd_args)
        }
        "term_interrupt" => {
            let t = args["terminal"].as_str().ok_or_else(|| anyhow!("missing terminal"))?;
            run_hc(&["interrupt".to_owned(), t.to_owned()])
        }
        "term_kill" => {
            let t = args["terminal"].as_str().ok_or_else(|| anyhow!("missing terminal"))?;
            run_hc(&["kill".to_owned(), t.to_owned()])
        }
        "task_list" => {
            let Some(pid) = default_project_id(db, args["project_id"].as_i64())? else {
                return Ok("No projects yet.".to_owned());
            };
            let mut stmt = db.conn().prepare(
                "SELECT id, status, role, title FROM tasks WHERE project_id = ?1 ORDER BY id ASC",
            )?;
            let rows: Vec<String> = stmt
                .query_map(params![pid], |r| {
                    Ok(format!(
                        "#{} [{}] ({}) {}",
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?.to_uppercase(),
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?
                    ))
                })?
                .flatten()
                .collect();
            Ok(if rows.is_empty() {
                "No tasks in project graph.".to_owned()
            } else {
                rows.join("\n")
            })
        }
        "task_create" => {
            let Some(pid) = default_project_id(db, args["project_id"].as_i64())? else {
                return Ok("No projects yet.".to_owned());
            };
            let title = args["title"].as_str().ok_or_else(|| anyhow!("missing title"))?;
            let desc = args["description"].as_str().unwrap_or("");
            let role = args["role"].as_str().unwrap_or("coder");
            let deps: Vec<i64> = args["depends_on"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_i64).collect())
                .unwrap_or_default();
            let status = if deps.is_empty() { "pending" } else { "blocked" };
            let now = now_ms();
            let tx = db.conn_mut().transaction()?;
            tx.execute(
                "INSERT INTO tasks (project_id, title, description, status, role, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                params![pid, title, desc, status, role, now],
            )?;
            let tid = tx.last_insert_rowid();
            for dep in deps {
                tx.execute(
                    "INSERT INTO task_edges (from_task_id, to_task_id, edge_type, created_at)
                     VALUES (?1, ?2, 'blocks', ?3)",
                    params![dep, tid, now],
                )?;
            }
            tx.commit()?;
            Ok(format!("Task created: #{tid} [{status}] {title}"))
        }
        "task_complete" => {
            let tid = args["task_id"].as_i64().ok_or_else(|| anyhow!("missing task_id"))?;
            let summary = args["summary"].as_str().unwrap_or("");
            let now = now_ms();
            let tx = db.conn_mut().transaction()?;
            tx.execute(
                "UPDATE tasks SET status = 'completed', output_summary = ?1, updated_at = ?2 WHERE id = ?3",
                params![summary, now, tid],
            )?;
            // Unblock downstream tasks whose blocking prerequisites are all completed.
            tx.execute(
                "UPDATE tasks SET status = 'pending', updated_at = ?1
                 WHERE status = 'blocked'
                   AND id IN (SELECT to_task_id FROM task_edges WHERE from_task_id = ?2 AND edge_type = 'blocks')
                   AND NOT EXISTS (
                       SELECT 1 FROM task_edges e
                       JOIN tasks req ON req.id = e.from_task_id
                       WHERE e.to_task_id = tasks.id AND e.edge_type = 'blocks' AND req.status != 'completed'
                   )",
                params![now, tid],
            )?;
            tx.commit()?;
            Ok(format!("Task #{tid} marked complete. Downstream tasks evaluated."))
        }
        other => Err(anyhow!("Unknown tool: {other}")),
    }
}

fn handle_request(db: &mut RocketDb, req: &Value) -> Option<Value> {
    let id = req.get("id").cloned();
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    if method.starts_with("notifications/") || id.is_none() {
        return None;
    }
    let id = id.unwrap();
    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": "2024-11-05",
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "rocket-mcp", "version": "0.1.0" }
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_definitions() })),
        "tools/call" => {
            let params = req.get("params").unwrap_or(&Value::Null);
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").unwrap_or(&Value::Null);
            match call_tool(db, name, args) {
                Ok(text) => Ok(json!({ "content": [{ "type": "text", "text": text }] })),
                Err(e) => Ok(json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": e.to_string() }]
                })),
            }
        }
        other => Err(format!("Method not found: {other}")),
    };

    Some(match result {
        Ok(res) => json!({ "jsonrpc": "2.0", "id": id, "result": res }),
        Err(msg) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": msg } }),
    })
}

fn main() {
    let res = resolve_data_dir();
    let mut db = match RocketDb::open(res.dir, res.source, res.retrieval_mode) {
        Ok(db) => db,
        Err(e) => {
            eprintln!("[rocket-mcp] fatal opening DB: {e:#}");
            std::process::exit(1);
        }
    };

    let stdin = io::stdin();
    let mut stdout = io::stdout();
    for line in stdin.lock().lines() {
        let Ok(raw) = line else { break };
        let trimmed = raw.trim().trim_start_matches('\u{feff}');
        if trimmed.is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if let Some(resp) = handle_request(&mut db, &req) {
            if let Ok(text) = serde_json::to_string(&resp) {
                let _ = writeln!(stdout, "{text}");
                let _ = stdout.flush();
            }
        }
    }
}

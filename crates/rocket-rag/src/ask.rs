//! Grounded Q&A over retrieved passages with conversation persistence and
//! support for API providers (Groq, OpenAI, Anthropic, Ollama) + local CLI harness.

use crate::search::{SearchHitDto, SearchScope, hybrid_search};
use anyhow::{Context, Result, anyhow};
use rocket_storage::RocketDb;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::Write as _;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const NO_EVIDENCE_ANSWER: &str =
    "I couldn't find any indexed passages matching that question in the current project scope. Try indexing your project folder or broadening the scope.";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CitationDto {
    pub index: usize,
    pub chunk_id: i64,
    pub document_id: i64,
    pub document_title: String,
    pub document_path: String,
    pub heading_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AskResultDto {
    pub answer: String,
    pub conversation_id: i64,
    pub citations: Vec<CitationDto>,
    pub backend_used: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationDto {
    pub id: i64,
    pub project_id: i64,
    pub title: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnDto {
    pub id: i64,
    pub question: String,
    pub answer: String,
    pub created_at: i64,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn truncate_title(q: &str) -> String {
    let flat = q.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = flat.chars().take(60).collect();
    if flat.chars().count() > 60 {
        out.push('…');
    }
    out
}

pub fn list_conversations(db: &RocketDb, project_id: i64) -> Result<Vec<ConversationDto>> {
    let mut stmt = db.conn().prepare(
        "SELECT id, project_id, title, created_at, updated_at
         FROM conversations WHERE project_id = ?1 ORDER BY updated_at DESC LIMIT 50",
    )?;
    let rows = stmt.query_map(params![project_id], |r| {
        Ok(ConversationDto {
            id: r.get(0)?,
            project_id: r.get(1)?,
            title: r.get(2)?,
            created_at: r.get(3)?,
            updated_at: r.get(4)?,
        })
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .context("listing conversations")
}

pub fn get_conversation_turns(db: &RocketDb, conversation_id: i64) -> Result<Vec<TurnDto>> {
    let mut stmt = db.conn().prepare(
        "SELECT id, question, answer, created_at
         FROM answers WHERE conversation_id = ?1 ORDER BY id ASC",
    )?;
    let rows = stmt.query_map(params![conversation_id], |r| {
        Ok(TurnDto {
            id: r.get(0)?,
            question: r.get(1)?,
            answer: r.get(2)?,
            created_at: r.get(3)?,
        })
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .context("loading conversation turns")
}

pub fn delete_conversation(db: &RocketDb, conversation_id: i64) -> Result<bool> {
    let changed = db
        .conn()
        .execute("DELETE FROM conversations WHERE id = ?1", params![conversation_id])?;
    Ok(changed > 0)
}

fn build_grounded_prompt(question: &str, hits: &[SearchHitDto]) -> (String, String) {
    let system = "You are Rocket ADE's grounded local assistant. Answer ONLY from the numbered context passages below. Cite supporting claims inline with [1], [2], etc. If the passages do not answer the question, state clearly what is missing without inventing details.".to_owned();
    let mut ctx = String::new();
    for (idx, hit) in hits.iter().enumerate() {
        let heading = if hit.heading_path.is_empty() {
            "(intro)"
        } else {
            &hit.heading_path
        };
        ctx.push_str(&format!(
            "[{}] {} — {} ({})\n{}\n\n",
            idx + 1,
            hit.document_title,
            heading,
            hit.document_path,
            hit.content
        ));
    }
    let user = format!("Context passages:\n\n{ctx}\nQuestion: {question}");
    (system, user)
}

fn call_ai(db: &mut RocketDb, system: &str, user: &str) -> Result<(String, String)> {
    let backend = db
        .get_setting("ai_backend")?
        .unwrap_or_else(|| "auto".to_owned());
    let provider = db
        .get_setting("ai_provider")?
        .or_else(|| std::env::var("ROCKET_RAG_AI_PROVIDER").ok())
        .unwrap_or_else(|| "groq".to_owned());
    let model = db
        .get_setting("ai_model")?
        .or_else(|| std::env::var("ROCKET_RAG_AI_MODEL").ok())
        .unwrap_or_else(|| "llama-3.3-70b-versatile".to_owned());
    let base_url = db
        .get_setting("ai_base_url")?
        .or_else(|| std::env::var("ROCKET_RAG_AI_BASE_URL").ok())
        .unwrap_or_default();

    let api_key = match db.get_setting("ai_api_key_encrypted")? {
        Some(enc) if !enc.trim().is_empty() => db.secrets()?.decrypt(&enc).unwrap_or_default(),
        _ => std::env::var("ROCKET_RAG_AI_API_KEY").unwrap_or_default(),
    };

    if let Some(cli_id) = backend.strip_prefix("cli:") {
        let answer = run_cli_answer(cli_id, system, user)?;
        return Ok((answer, format!("cli:{cli_id}")));
    }

    let has_api = !api_key.trim().is_empty() || provider == "ollama";
    if backend == "auto" && !has_api {
        for cli in ["claude", "codex", "gemini"] {
            if let Ok(answer) = run_cli_answer(cli, system, user) {
                return Ok((answer, format!("cli:{cli}")));
            }
        }
    }

    if !has_api {
        return Err(anyhow!(
            "No AI API key configured and no local CLI (claude/codex/gemini) available. Configure an API key or install a supported CLI."
        ));
    }

    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(90))
        .build()?;

    let answer = match provider.as_str() {
        "anthropic" => {
            let url = if base_url.trim().is_empty() {
                "https://api.anthropic.com/v1/messages".to_owned()
            } else {
                format!("{}/v1/messages", base_url.trim_end_matches('/'))
            };
            let body = json!({
                "model": model,
                "max_tokens": 1024,
                "system": system,
                "messages": [{ "role": "user", "content": user }]
            });
            let resp = client
                .post(&url)
                .header("x-api-key", api_key.trim())
                .header("anthropic-version", "2023-06-01")
                .header("content-type", "application/json")
                .body(body.to_string())
                .send()
                .context("calling Anthropic API")?;
            let status = resp.status();
            let text = resp.text()?;
            if !status.is_success() {
                return Err(anyhow!("Anthropic API error ({status}): {text}"));
            }
            let val: Value = serde_json::from_str(&text)?;
            val["content"][0]["text"]
                .as_str()
                .unwrap_or("")
                .trim()
                .to_owned()
        }
        "ollama" => {
            let base = if base_url.trim().is_empty() {
                "http://127.0.0.1:11434"
            } else {
                base_url.trim_end_matches('/')
            };
            let body = json!({
                "model": model,
                "stream": false,
                "messages": [
                    { "role": "system", "content": system },
                    { "role": "user", "content": user }
                ]
            });
            let resp = client
                .post(format!("{base}/api/chat"))
                .header("content-type", "application/json")
                .body(body.to_string())
                .send()
                .context("calling Ollama API")?;
            let status = resp.status();
            let text = resp.text()?;
            if !status.is_success() {
                return Err(anyhow!("Ollama error ({status}): {text}"));
            }
            let val: Value = serde_json::from_str(&text)?;
            val["message"]["content"]
                .as_str()
                .unwrap_or("")
                .trim()
                .to_owned()
        }
        _ => {
            // Groq / OpenAI / OpenAI-compatible
            let base = if !base_url.trim().is_empty() {
                base_url.trim_end_matches('/').to_owned()
            } else if provider == "openai" {
                "https://api.openai.com/v1".to_owned()
            } else {
                "https://api.groq.com/openai/v1".to_owned()
            };
            let body = json!({
                "model": model,
                "temperature": 0.1,
                "messages": [
                    { "role": "system", "content": system },
                    { "role": "user", "content": user }
                ]
            });
            let resp = client
                .post(format!("{base}/chat/completions"))
                .header("authorization", format!("Bearer {}", api_key.trim()))
                .header("content-type", "application/json")
                .body(body.to_string())
                .send()
                .context("calling OpenAI-compatible API")?;
            let status = resp.status();
            let text = resp.text()?;
            if !status.is_success() {
                return Err(anyhow!("AI API error ({status}): {text}"));
            }
            let val: Value = serde_json::from_str(&text)?;
            val["choices"][0]["message"]["content"]
                .as_str()
                .unwrap_or("")
                .trim()
                .to_owned()
        }
    };

    Ok((answer, format!("api:{provider}/{model}")))
}

/// Safe read-only local CLI invocation matching `src/lib/ai/cli.ts`:
/// prompt over stdin, tools disabled / read-only sandbox, isolated temp cwd.
fn run_cli_answer(cli_id: &str, system: &str, user: &str) -> Result<String> {
    let temp = std::env::temp_dir().join(format!("rocket-cli-{}-{}", std::process::id(), now_ms()));
    std::fs::create_dir_all(&temp)?;

    let (program, args): (&str, Vec<&str>) = match cli_id {
        "claude" => (
            "claude",
            vec![
                "-p",
                "--tools",
                "",
                "--no-session-persistence",
                "--disable-slash-commands",
            ],
        ),
        "codex" => (
            "codex",
            vec!["exec", "--skip-git-repo-check", "--sandbox", "read-only"],
        ),
        "gemini" => (
            "gemini",
            vec!["-p", "Follow the instructions provided on stdin."],
        ),
        _ => {
            let _ = std::fs::remove_dir_all(&temp);
            return Err(anyhow!("Unsupported CLI backend: {cli_id}"));
        }
    };

    let mut cmd = Command::new(program);
    cmd.args(&args)
        .current_dir(&temp)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&temp);
            return Err(anyhow!("CLI `{program}` unavailable: {e}"));
        }
    };

    if let Some(mut stdin) = child.stdin.take() {
        let prompt = format!("{system}\n\n{user}\n");
        let _ = stdin.write_all(prompt.as_bytes());
    }
    let output = child.wait_with_output();
    let _ = std::fs::remove_dir_all(&temp);
    let output = output?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(anyhow!("CLI `{program}` failed: {}", err.trim()));
    }
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if stdout.is_empty() {
        return Err(anyhow!("CLI `{program}` returned empty output"));
    }
    Ok(stdout)
}

/// Runs grounded Ask and persists `conversations`, `answers`, and `answer_citations` on completion.
pub fn ask_question(
    db: &mut RocketDb,
    project_id: i64,
    scope: SearchScope,
    question: &str,
    conversation_id: Option<i64>,
    query_vector: Option<&[f32]>,
    embedding_model: Option<&str>,
) -> Result<AskResultDto> {
    let q = question.trim();
    if q.is_empty() {
        return Err(anyhow!("Question cannot be empty"));
    }

    let hits = hybrid_search(db, Some(project_id), scope, q, 8, query_vector, embedding_model)?;
    let citations: Vec<CitationDto> = hits
        .iter()
        .enumerate()
        .map(|(i, h)| CitationDto {
            index: i + 1,
            chunk_id: h.chunk_id,
            document_id: h.document_id,
            document_title: h.document_title.clone(),
            document_path: h.document_path.clone(),
            heading_path: h.heading_path.clone(),
        })
        .collect();

    let (answer, backend_used) = if hits.is_empty() {
        (NO_EVIDENCE_ANSWER.to_owned(), "none".to_owned())
    } else {
        let (sys, usr) = build_grounded_prompt(q, &hits);
        call_ai(db, &sys, &usr)?
    };

    let now = now_ms();
    let tx = db.conn_mut().transaction()?;
    let conv_id = if let Some(cid) = conversation_id {
        tx.execute(
            "UPDATE conversations SET updated_at = ?1 WHERE id = ?2",
            params![now, cid],
        )?;
        cid
    } else {
        tx.execute(
            "INSERT INTO conversations (project_id, title, created_at, updated_at) VALUES (?1, ?2, ?3, ?3)",
            params![project_id, truncate_title(q), now],
        )?;
        tx.last_insert_rowid()
    };

    tx.execute(
        "INSERT INTO answers (project_id, conversation_id, question, answer, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![project_id, conv_id, q, answer, now],
    )?;
    let answer_id = tx.last_insert_rowid();

    for c in &citations {
        tx.execute(
            "INSERT INTO answer_citations (answer_id, chunk_id, document_id, document_title, document_path, heading_path)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                answer_id,
                c.chunk_id,
                c.document_id,
                c.document_title,
                c.document_path,
                c.heading_path
            ],
        )?;
    }
    tx.commit()?;

    Ok(AskResultDto {
        answer,
        conversation_id: conv_id,
        citations,
        backend_used,
    })
}

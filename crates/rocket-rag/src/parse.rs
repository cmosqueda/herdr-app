use regex::Regex;
use serde_json::{Map, Value, json};
use std::path::Path;
use std::sync::OnceLock;

pub const MAX_CHUNK_CHARS: usize = 1800;
pub const OVERLAP_CHARS: usize = 200;
pub const MAX_CODE_BYTES: u64 = 128 * 1024;

pub const CODE_EXTENSIONS: &[&str] = &[
    "ts", "tsx", "js", "jsx", "mjs", "cjs", "py", "go", "rs", "sql",
];

#[derive(Debug, Clone)]
pub struct ParsedLink {
    pub chunk_index: usize,
    pub target: String,
    pub link_type: &'static str, // "md_link" | "wikilink" | "frontmatter_related"
    pub raw_text: String,
}

#[derive(Debug, Clone)]
pub struct ParsedChunk {
    pub heading_path: String,
    pub order_index: usize,
    pub content: String,
}

#[derive(Debug, Clone)]
pub struct ParsedDocument {
    pub title: String,
    pub frontmatter_json: String,
    pub q_value: f64,
    pub access_count: i64,
    pub chunks: Vec<ParsedChunk>,
    pub links: Vec<ParsedLink>,
}

pub fn is_markdown_ext(ext: &str) -> bool {
    matches!(ext, "md" | "mdx")
}

pub fn is_code_ext(ext: &str) -> bool {
    CODE_EXTENSIONS.contains(&ext)
}

pub fn parse_q_value(v: Option<&Value>) -> f64 {
    let raw = match v {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.trim().parse::<f64>().ok(),
        _ => None,
    };
    match raw {
        Some(x) if x.is_finite() => x.clamp(0.0, 1.0),
        _ => 0.5,
    }
}

pub fn parse_access_count(v: Option<&Value>) -> i64 {
    let raw = match v {
        Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Some(Value::String(s)) => s.trim().parse::<i64>().ok(),
        _ => None,
    };
    raw.unwrap_or(0).max(0)
}

/// Splits a string into UTF-8 safe slices of at most `MAX_CHUNK_CHARS` chars with `OVERLAP_CHARS` overlap.
pub fn split_with_overlap(text: &str) -> Vec<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= MAX_CHUNK_CHARS {
        return vec![trimmed.to_owned()];
    }
    let mut parts = Vec::new();
    let step = MAX_CHUNK_CHARS.saturating_sub(OVERLAP_CHARS).max(1);
    let mut start = 0;
    while start < chars.len() {
        let mut end = (start + MAX_CHUNK_CHARS).min(chars.len());
        if end < chars.len() {
            // Try to break cleanly on a newline or space in the last 250 chars.
            let search_from = end.saturating_sub(250).max(start + 1);
            if let Some(pos) = (search_from..end).rev().find(|&i| chars[i] == '\n') {
                end = pos;
            } else if let Some(pos) = (search_from..end).rev().find(|&i| chars[i].is_whitespace()) {
                end = pos;
            }
        }
        let slice: String = chars[start..end].iter().collect();
        let s = slice.trim();
        if !s.is_empty() {
            parts.push(s.to_owned());
        }
        if end >= chars.len() {
            break;
        }
        start = end.saturating_sub(OVERLAP_CHARS).max(start + 1).min(start + step);
    }
    parts
}

/// Lightweight YAML frontmatter extractor handling scalars, inline arrays (`[a, b]`), and bullet lists.
fn extract_frontmatter(raw: &str) -> (Map<String, Value>, &str) {
    let normalized = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let Some(rest) = normalized
        .strip_prefix("---\r\n")
        .or_else(|| normalized.strip_prefix("---\n"))
    else {
        return (Map::new(), normalized);
    };

    let mut offset = 0;
    let mut fm_end = None;
    let mut body_start = 0;
    for line in rest.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed == "---" || trimmed == "..." {
            fm_end = Some(offset);
            body_start = offset + line.len();
            break;
        }
        offset += line.len();
    }
    let Some(end) = fm_end else {
        return (Map::new(), normalized);
    };
    let fm_text = &rest[..end];
    let body = &rest[body_start..];
    let mut map = Map::new();
    let mut current_list_key: Option<String> = None;

    for raw_line in fm_text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(item) = line.strip_prefix("- ") {
            if let Some(ref key) = current_list_key {
                let val = unquote(item.trim());
                if let Some(Value::Array(arr)) = map.get_mut(key) {
                    arr.push(Value::String(val));
                }
            }
            continue;
        }
        current_list_key = None;
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_owned();
            let val = v.trim();
            if val.is_empty() {
                map.insert(key.clone(), Value::Array(Vec::new()));
                current_list_key = Some(key);
            } else if val.starts_with('[') && val.ends_with(']') {
                let inner = &val[1..val.len() - 1];
                let items: Vec<Value> = inner
                    .split(',')
                    .map(|s| unquote(s.trim()))
                    .filter(|s| !s.is_empty())
                    .map(Value::String)
                    .collect();
                map.insert(key, Value::Array(items));
            } else if let Ok(i) = val.parse::<i64>() {
                map.insert(key, Value::Number(i.into()));
            } else if let Ok(f) = val.parse::<f64>() {
                if let Some(n) = serde_json::Number::from_f64(f) {
                    map.insert(key, Value::Number(n));
                } else {
                    map.insert(key, Value::String(unquote(val)));
                }
            } else if val == "true" {
                map.insert(key, Value::Bool(true));
            } else if val == "false" {
                map.insert(key, Value::Bool(false));
            } else {
                map.insert(key, Value::String(unquote(val)));
            }
        }
    }
    (map, body)
}

fn unquote(s: &str) -> String {
    let s = s.trim();
    if (s.starts_with('"') && s.ends_with('"') && s.len() >= 2)
        || (s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2)
    {
        s[1..s.len() - 1].to_owned()
    } else {
        s.to_owned()
    }
}

fn wikilink_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[\[([^\[\]]+)\]\]").unwrap())
}

fn md_link_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[([^\]]+)\]\(([^)\s]+)(?:\s+[^\)]*)?\)").unwrap())
}

fn heading_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(#{1,6})\s+(.+?)\s*#*\s*$").unwrap())
}

fn code_symbol_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?x)
            ^(?:export\s+(?:default\s+)?)?
            (?:pub(?:\([^)]*\))?\s+)?
            (?:async\s+)?
            (?:
                (?:function|class|interface|type|enum|struct|trait|impl|fn|def|func)\s+([A-Za-z_][A-Za-z0-9_:]*)
                | (?:const|let|var)\s+([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(?:async\s*)?(?:\([^)]*\)\s*=>|function\b)
                | (?i:CREATE\s+(?:VIRTUAL\s+)?(?:TABLE|VIEW|INDEX)\s+(?:IF\s+NOT\s+EXISTS\s+)?[`'\x22]?([A-Za-z_][A-Za-z0-9_.]*)[`'\x22]?)
            )",
        )
        .unwrap()
    })
}

fn code_import_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?:from\s+['"](\.[^'"]+)['"]|require\(\s*['"](\.[^'"]+)['"]\s*\)|import\s+['"](\.[^'"]+)['"])"#)
            .unwrap()
    })
}

fn extract_markdown_links(chunk_index: usize, text: &str, out: &mut Vec<ParsedLink>) {
    for cap in wikilink_re().captures_iter(text) {
        let raw = cap[1].trim();
        let target = raw.split('|').next().unwrap_or(raw).split('#').next().unwrap_or(raw).trim();
        if !target.is_empty() {
            out.push(ParsedLink {
                chunk_index,
                target: target.to_owned(),
                link_type: "wikilink",
                raw_text: cap[0].to_owned(),
            });
        }
    }
    for cap in md_link_re().captures_iter(text) {
        let target_raw = cap[2].trim();
        if target_raw.starts_with("http://")
            || target_raw.starts_with("https://")
            || target_raw.starts_with("mailto:")
            || target_raw.starts_with('#')
        {
            continue;
        }
        let target = target_raw.split('#').next().unwrap_or(target_raw).trim();
        if !target.is_empty() {
            out.push(ParsedLink {
                chunk_index,
                target: target.to_owned(),
                link_type: "md_link",
                raw_text: cap[1].to_owned(),
            });
        }
    }
}

/// Parses Markdown into heading-scoped overlapping chunks, frontmatter metadata, and links.
pub fn parse_markdown(raw: &str, file_name: &str) -> ParsedDocument {
    let (mut fm, body) = extract_frontmatter(raw);
    let q_value = parse_q_value(fm.get("q_value").or_else(|| fm.get("qValue")));
    let access_count = parse_access_count(fm.get("access_count").or_else(|| fm.get("accessCount")));

    let mut first_h1: Option<String> = None;
    let mut heading_stack: Vec<(usize, String)> = Vec::new();
    let mut sections: Vec<(String, String)> = Vec::new();
    let mut current_heading = String::new();
    let mut current_lines: Vec<&str> = Vec::new();
    let mut in_fence = false;

    for line in body.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            current_lines.push(line);
            continue;
        }
        if !in_fence {
            if let Some(cap) = heading_re().captures(trimmed) {
                let text_so_far = current_lines.join("\n").trim().to_owned();
                if !text_so_far.is_empty() {
                    sections.push((current_heading.clone(), text_so_far));
                }
                current_lines.clear();

                let level = cap[1].len();
                let heading_text = cap[2].trim().to_owned();
                if level == 1 && first_h1.is_none() {
                    first_h1 = Some(heading_text.clone());
                }
                while heading_stack.last().is_some_and(|(l, _)| *l >= level) {
                    heading_stack.pop();
                }
                heading_stack.push((level, heading_text));
                current_heading = heading_stack
                    .iter()
                    .map(|(_, h)| h.as_str())
                    .collect::<Vec<_>>()
                    .join(" > ");
                current_lines.push(line);
                continue;
            }
        }
        current_lines.push(line);
    }
    let tail = current_lines.join("\n").trim().to_owned();
    if !tail.is_empty() {
        sections.push((current_heading, tail));
    }

    let mut chunks = Vec::new();
    let mut links = Vec::new();

    for (heading, content) in sections {
        let parts = split_with_overlap(&content);
        let multi = parts.len() > 1;
        for (i, part) in parts.into_iter().enumerate() {
            let hp = if multi {
                if heading.is_empty() {
                    format!("(part {})", i + 1)
                } else {
                    format!("{heading} (part {})", i + 1)
                }
            } else {
                heading.clone()
            };
            let idx = chunks.len();
            extract_markdown_links(idx, &part, &mut links);
            chunks.push(ParsedChunk {
                heading_path: hp,
                order_index: idx,
                content: part,
            });
        }
    }

    if chunks.is_empty() {
        let fallback = body.trim();
        chunks.push(ParsedChunk {
            heading_path: String::new(),
            order_index: 0,
            content: if fallback.is_empty() {
                file_name.to_owned()
            } else {
                fallback.to_owned()
            },
        });
    }

    // Frontmatter `related` links attach to chunk 0.
    if let Some(Value::Array(rel)) = fm.get("related") {
        for item in rel {
            if let Some(target) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                links.push(ParsedLink {
                    chunk_index: 0,
                    target: target.to_owned(),
                    link_type: "frontmatter_related",
                    raw_text: target.to_owned(),
                });
            }
        }
    }

    fm.entry("sourceType".to_owned())
        .or_insert_with(|| Value::String("doc".to_owned()));

    let stem = Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_name)
        .to_owned();
    let title = fm
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or(first_h1)
        .unwrap_or(stem);

    ParsedDocument {
        title,
        frontmatter_json: Value::Object(fm).to_string(),
        q_value,
        access_count,
        chunks,
        links,
    }
}

/// Parses source code into symbol-scoped chunks (`Symbol (Lstart-Lend)`) + relative import links.
pub fn parse_code(raw: &str, file_name: &str, ext: &str) -> ParsedDocument {
    let lines: Vec<&str> = raw.lines().collect();
    let sym_re = code_symbol_re();
    let imp_re = code_import_re();

    // Find top-level symbol boundaries (column 0 or minimal indent for TS/Rust/Go/Py/SQL).
    let mut starts: Vec<(usize, String)> = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        if line.starts_with(' ') || line.starts_with('\t') {
            continue;
        }
        if let Some(cap) = sym_re.captures(line) {
            let name = cap
                .get(1)
                .or_else(|| cap.get(2))
                .or_else(|| cap.get(3))
                .map(|m| m.as_str().to_owned())
                .unwrap_or_else(|| format!("Symbol{}", idx + 1));
            starts.push((idx, name));
        }
    }

    let mut sections: Vec<(String, String)> = Vec::new();
    if starts.is_empty() {
        sections.push(("Module".to_owned(), raw.to_owned()));
    } else {
        if starts[0].0 > 0 {
            let header = lines[..starts[0].0].join("\n");
            if !header.trim().is_empty() {
                sections.push((format!("Module Header (L1-L{})", starts[0].0), header));
            }
        }
        for i in 0..starts.len() {
            let (s_line, ref name) = starts[i];
            let e_line = starts.get(i + 1).map(|(n, _)| *n).unwrap_or(lines.len());
            let body = lines[s_line..e_line].join("\n");
            if !body.trim().is_empty() {
                sections.push((format!("{name} (L{}-L{})", s_line + 1, e_line), body));
            }
        }
    }

    let mut chunks = Vec::new();
    let mut links = Vec::new();
    for (heading, body) in sections {
        let parts = split_with_overlap(&body);
        let multi = parts.len() > 1;
        for (i, part) in parts.into_iter().enumerate() {
            let hp = if multi {
                format!("{heading} (part {})", i + 1)
            } else {
                heading.clone()
            };
            let idx = chunks.len();
            for cap in imp_re.captures_iter(&part) {
                if let Some(m) = cap.get(1).or_else(|| cap.get(2)).or_else(|| cap.get(3)) {
                    links.push(ParsedLink {
                        chunk_index: idx,
                        target: m.as_str().to_owned(),
                        link_type: "md_link",
                        raw_text: m.as_str().to_owned(),
                    });
                }
            }
            chunks.push(ParsedChunk {
                heading_path: hp,
                order_index: idx,
                content: part,
            });
        }
    }

    if chunks.is_empty() {
        chunks.push(ParsedChunk {
            heading_path: "Module".to_owned(),
            order_index: 0,
            content: file_name.to_owned(),
        });
    }

    let fm = json!({
        "sourceType": "code",
        "language": ext,
        "parser": "structural"
    });

    ParsedDocument {
        title: file_name.to_owned(),
        frontmatter_json: fm.to_string(),
        q_value: 0.5,
        access_count: 0,
        chunks,
        links,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_frontmatter_headings_and_links() {
        let md = r#"---
title: Auth Architecture
q_value: 0.85
access_count: 7
related: [security-rules, token-flow]
---
# Overview
See [[token-flow|Token Flow]] and [Security](./security.md).

## Enforcement
Bearer tokens are verified in `auth.ts`.
"#;
        let doc = parse_markdown(md, "auth.md");
        assert_eq!(doc.title, "Auth Architecture");
        assert!((doc.q_value - 0.85).abs() < 1e-6);
        assert_eq!(doc.access_count, 7);
        assert_eq!(doc.chunks.len(), 2);
        assert_eq!(doc.chunks[0].heading_path, "Overview");
        assert_eq!(doc.chunks[1].heading_path, "Overview > Enforcement");
        assert!(doc.links.iter().any(|l| l.link_type == "wikilink" && l.target == "token-flow"));
        assert!(doc.links.iter().any(|l| l.link_type == "md_link" && l.target == "./security.md"));
        assert!(doc.links.iter().any(|l| l.link_type == "frontmatter_related" && l.target == "security-rules"));
    }

    #[test]
    fn parses_code_symbols_and_relative_imports() {
        let code = r#"import { foo } from "./helper";

export function verifyToken(raw: string) {
  return foo(raw);
}

export class AuthGuard {
  check() { return true; }
}
"#;
        let doc = parse_code(code, "auth.ts", "ts");
        assert_eq!(doc.title, "auth.ts");
        assert!(doc.chunks.iter().any(|c| c.heading_path.starts_with("verifyToken")));
        assert!(doc.chunks.iter().any(|c| c.heading_path.starts_with("AuthGuard")));
        assert!(doc.links.iter().any(|l| l.target == "./helper"));
    }
}

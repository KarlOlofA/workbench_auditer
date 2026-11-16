//! Satisfaction check (PRO-222): does this node's code do what its description says?
//!
//! One model call per node, with the node's files numbered by line. The answer is only trusted
//! as far as it can be verified: a cited contradiction whose quote is not on the cited line is
//! dropped, and a "drifted" answer left without evidence becomes "uncertain".

use std::path::Path;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use workbench_graph::{Node, Rule};
use workbench_llm::{JsonRequest, LlmError, Model};

use crate::Evidence;

/// Part of every cache key. Change it whenever the prompt or schema changes.
pub const PROMPT_VERSION: &str = "satisfaction-v1";
pub const CACHE_DIR: &str = ".workbench/.check-cache";
const MAX_TOKENS: u32 = 16_000;
/// How far a cited line may be from the line where the quote really is.
const LINE_TOLERANCE: usize = 3;
const SKIPPED_DIRS: [&str; 3] = ["target", "node_modules", "dist"];

const SYSTEM: &str = "You verify that source code still does what an architecture description claims. \
You are a gate in CI: a wrong \"drifted\" verdict blocks a team's merge, so only report drift you can prove from the code shown.\n\n\
Verdicts:\n\
- \"satisfied\": every concrete claim in the description is implemented by the code shown. Extra code, helpers, refactors, renamed \
internals and details the description does not mention are NOT drift.\n\
- \"drifted\": at least one concrete claim is contradicted by the code, or is no longer implemented anywhere in the files shown. \
List each such claim. For a contradiction, cite the file path, the 1-based line number and the exact text of that line.\n\
- \"uncertain\": a claim depends on code that is not shown, or the description is too vague to check.\n\n\
Missing detail, style, naming, code quality and project-rule violations are not drift. When in doubt, answer \"uncertain\".";

#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    Satisfied,
    Drifted(Vec<Evidence>),
    Uncertain(String),
}

/// What the model said about one node, after verification.
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub verdict: Verdict,
    pub summary: String,
    pub cached: bool,
}

pub struct SourceFile {
    pub path: String,
    pub text: String,
}

/// Reads every file the node owns (directories recursively, in name order). Returns the reason
/// to skip the node instead when its source is larger than `max_bytes`: the check never
/// truncates, because a verdict on half the code is not a verdict.
pub fn gather_source(root: &Path, node: &Node, max_bytes: usize) -> Result<Vec<SourceFile>, String> {
    let mut paths = Vec::new();
    for f in &node.files {
        collect(root, f.trim_end_matches('/'), &mut paths);
    }
    paths.sort();
    paths.dedup();
    let mut files = Vec::new();
    let mut total = 0;
    for path in paths {
        let Ok(text) = std::fs::read_to_string(root.join(&path)) else { continue }; // binary or unreadable
        total += text.len();
        if total > max_bytes {
            return Err(format!("its files are larger than max_node_bytes ({max_bytes} bytes); split the node or raise the limit"));
        }
        files.push(SourceFile { path, text });
    }
    if files.is_empty() {
        return Err("none of its files could be read as text".into());
    }
    Ok(files)
}

fn collect(root: &Path, rel: &str, out: &mut Vec<String>) {
    let full = root.join(rel);
    if full.is_file() {
        out.push(rel.to_string());
        return;
    }
    let Ok(entries) = std::fs::read_dir(&full) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || SKIPPED_DIRS.contains(&name.as_str()) {
            continue;
        }
        collect(root, &format!("{rel}/{name}"), out);
    }
}

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "verdict": { "type": "string", "enum": ["satisfied", "drifted", "uncertain"] },
            "summary": { "type": "string" },
            "claims": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "claim": { "type": "string" },
                        "status": { "type": "string", "enum": ["contradicted", "missing"] },
                        "path": { "type": "string" },
                        "line": { "type": "integer" },
                        "quote": { "type": "string" },
                        "explanation": { "type": "string" }
                    },
                    "required": ["claim", "status", "path", "line", "quote", "explanation"],
                    "additionalProperties": false
                }
            }
        },
        "required": ["verdict", "summary", "claims"],
        "additionalProperties": false
    })
}

/// Builds the model request for one node. `neighbours` are the titles of linked nodes, given as
/// context only. `missing` are files the node lists that are not in the repository; the
/// structure layer already reports them, so the model must not count them as drift.
pub fn request(node: &Node, rules: &[&Rule], neighbours: &[String], source: &[SourceFile], missing: &[String]) -> JsonRequest {
    let mut p = format!(
        "Node `{}` — {} (kind: {})\n\nDescription (the intent to verify):\n<description>\n{}\n</description>\n",
        node.id,
        node.title,
        if node.kind.is_empty() { "unspecified" } else { &node.kind },
        node.description.trim()
    );
    if !neighbours.is_empty() {
        p.push_str(&format!("\nThis node calls or depends on: {}.\n", neighbours.join(", ")));
    }
    if !rules.is_empty() {
        p.push_str("\nProject rules (context only; violations are not drift):\n");
        for r in rules {
            p.push_str(&format!("- {} {}\n", r.title.trim(), r.body.trim()));
        }
    }
    if !missing.is_empty() {
        // Only added when files are missing, so the prompt (and cache key) of every other node
        // is unchanged.
        p.push_str(&format!(
            "\nThese files listed for this node are not in the repository and are not shown: {}. \
Their absence is reported separately. Do not report a claim as drifted only because these files are gone; \
judge the remaining claims on the files shown.\n",
            missing.iter().map(|m| format!("`{m}`")).collect::<Vec<_>>().join(", ")
        ));
    }
    p.push_str("\nSource files, each line prefixed with its 1-based line number:\n");
    for f in source {
        p.push_str(&format!("\n<file path=\"{}\">\n", f.path));
        for (i, line) in f.text.lines().enumerate() {
            p.push_str(&format!("{:>5}| {line}\n", i + 1));
        }
        p.push_str("</file>\n");
    }
    p.push_str("\nAnswer with the verdict JSON. For \"missing\" claims use an empty path, line 0 and an empty quote.");
    JsonRequest { system: SYSTEM.into(), prompt: p, schema: schema(), max_tokens: MAX_TOKENS }
}

pub fn cache_key(model: &str, effort: &str, request: &JsonRequest) -> String {
    let mut h = Sha256::new();
    for part in [PROMPT_VERSION, model, effort, &request.system, &request.prompt] {
        h.update(part.as_bytes());
        h.update([0]);
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Asks the model, or reuses the cached answer for exactly the same request.
pub fn check(root: &Path, model: &dyn Model, effort: &str, request: &JsonRequest, source: &[SourceFile]) -> Result<Outcome, LlmError> {
    let dir = root.join(CACHE_DIR);
    let file = dir.join(format!("{}.json", cache_key(model.id(), effort, request)));
    let cached: Option<Value> = std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str(&t).ok());
    let (answer, was_cached) = match cached {
        Some(answer) => (answer, true),
        None => (model.complete_json(request)?, false),
    };
    if !was_cached {
        // The cache is an optimisation; failing to write it must not fail the check.
        let _ =
            std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(dir.join(".gitignore"), "*\n")).and_then(|_| std::fs::write(&file, answer.to_string()));
    }
    let (verdict, summary) = interpret(&answer, source).map_err(LlmError::BadOutput)?;
    Ok(Outcome { verdict, summary, cached: was_cached })
}

/// Turns the model's answer into a verdict, keeping only evidence that checks out.
pub fn interpret(answer: &Value, source: &[SourceFile]) -> Result<(Verdict, String), String> {
    let summary = answer["summary"].as_str().unwrap_or_default().trim().to_string();
    let verdict = match answer["verdict"].as_str() {
        Some("satisfied") => Verdict::Satisfied,
        Some("uncertain") => Verdict::Uncertain(summary.clone()),
        Some("drifted") => {
            let claims = answer["claims"].as_array().cloned().unwrap_or_default();
            let evidence: Vec<Evidence> = claims.iter().filter_map(|c| verified(c, source)).collect();
            if evidence.is_empty() {
                Verdict::Uncertain(format!("the model reported drift but its evidence could not be verified: {summary}"))
            } else {
                Verdict::Drifted(evidence)
            }
        }
        other => return Err(format!("unknown verdict {other:?}")),
    };
    Ok((verdict, summary))
}

fn verified(claim: &Value, source: &[SourceFile]) -> Option<Evidence> {
    let text = |k: &str| claim[k].as_str().unwrap_or_default().trim().to_string();
    let explanation = format!("{} — {}", text("claim"), text("explanation"));
    match claim["status"].as_str() {
        Some("missing") => Some(Evidence { path: None, line: None, quote: None, explanation }),
        Some("contradicted") => {
            let path = text("path");
            let file = source.iter().find(|f| f.path == path)?;
            let line = claim["line"].as_u64()? as usize;
            let quote = normalise(text("quote").lines().find(|l| !l.trim().is_empty())?);
            let lines: Vec<&str> = file.text.lines().collect();
            let lo = line.saturating_sub(LINE_TOLERANCE).max(1);
            let hi = (line + LINE_TOLERANCE).min(lines.len());
            let found = (lo..=hi).find(|&n| normalise(lines[n - 1]).contains(&quote))?;
            Some(Evidence { path: Some(path), line: Some(found as u32), quote: Some(lines[found - 1].trim().to_string()), explanation })
        }
        _ => None,
    }
}

fn normalise(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source() -> Vec<SourceFile> {
        vec![SourceFile { path: "src/retry.rs".into(), text: "fn send() {\n    let attempts = 1;\n    post(attempts)\n}\n".into() }]
    }

    fn drifted(path: &str, line: u64, quote: &str) -> Value {
        json!({
            "verdict": "drifted",
            "summary": "retries removed",
            "claims": [{ "claim": "retries 3 times", "status": "contradicted", "path": path, "line": line, "quote": quote, "explanation": "only one attempt" }]
        })
    }

    #[test]
    fn keeps_contradictions_whose_quote_is_on_the_cited_line() {
        let (verdict, _) = interpret(&drifted("src/retry.rs", 2, "let attempts = 1;"), &source()).unwrap();
        let Verdict::Drifted(evidence) = verdict else { panic!("expected drift") };
        assert_eq!(evidence[0].line, Some(2));
    }

    #[test]
    fn tolerates_a_nearby_line_number() {
        let (verdict, _) = interpret(&drifted("src/retry.rs", 4, "let   attempts = 1;"), &source()).unwrap();
        assert!(matches!(verdict, Verdict::Drifted(_)));
    }

    #[test]
    fn drops_unverifiable_evidence_to_uncertain() {
        let (verdict, _) = interpret(&drifted("src/retry.rs", 2, "let attempts = 3;"), &source()).unwrap();
        assert!(matches!(verdict, Verdict::Uncertain(_)));
        let (verdict, _) = interpret(&drifted("src/other.rs", 2, "let attempts = 1;"), &source()).unwrap();
        assert!(matches!(verdict, Verdict::Uncertain(_)));
    }

    #[test]
    fn cache_key_changes_with_model_and_prompt() {
        let node = Node { id: "n".into(), title: "N".into(), description: "d".into(), ..Default::default() };
        let req = request(&node, &[], &[], &source(), &[]);
        let a = cache_key("m1", "medium", &req);
        assert_eq!(a, cache_key("m1", "medium", &req));
        assert_ne!(a, cache_key("m2", "medium", &req));
        let other = request(&node, &[], &[], &[SourceFile { path: "x".into(), text: "y".into() }], &[]);
        assert_ne!(a, cache_key("m1", "medium", &other));
    }
}

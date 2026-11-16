//! Renders a `Report` for a terminal, a PR comment, or a machine.

use crate::config::Mode;
use crate::{Finding, NodeCheck, Report, Severity};

/// The first line of every PR comment, so the Action can find and update its own comment.
pub const COMMENT_MARKER: &str = "<!-- workbench-check -->";

fn short(commit: &str) -> &str {
    &commit[..commit.len().min(10)]
}

fn status(r: &Report) -> String {
    let warn_mode = if r.mode == Mode::Warn && r.errors() > 0 { " (warn mode: not failing the build)" } else { "" };
    match (r.errors(), r.warnings()) {
        (0, 0) => "No drift: the code matches the committed intent.".into(),
        (0, w) => format!("No drift. {w} warning(s)."),
        (e, w) => format!("Drift found: {e} error(s), {w} warning(s){warn_mode}."),
    }
}

fn location(f: &Finding) -> String {
    match (&f.node, &f.path) {
        (Some(node), Some(path)) => format!("{node} ({path})"),
        (Some(node), None) => node.to_string(),
        (None, Some(path)) => path.clone(),
        (None, None) => "graph".into(),
    }
}

fn kind(f: &Finding) -> String {
    serde_json::to_value(f.kind).expect("kind serialises").as_str().unwrap_or_default().to_string()
}

/// Why a node was not sent to the model, as " (reason)", or "" when it was or with --no-llm.
fn skip_note(n: &NodeCheck) -> String {
    if n.verdict == "not_checked" && !n.summary.is_empty() { format!(" ({})", n.summary) } else { String::new() }
}

pub fn text(r: &Report) -> String {
    let mut out = format!("workbench check {} → {}\n", short(&r.base), short(&r.head));
    out.push_str(&format!("{} changed file(s), {} node(s) in scope\n\n", r.changed_files.len(), r.nodes.len()));
    for n in &r.nodes {
        let cached = if n.cached { " (cached)" } else { "" };
        out.push_str(&format!("  {:<11} {} — {}{cached}{}\n", n.verdict, n.node, n.title, skip_note(n)));
    }
    if !r.nodes.is_empty() {
        out.push('\n');
    }
    for f in &r.findings {
        let level = if f.severity == Severity::Error { "error" } else { "warning" };
        out.push_str(&format!("{level}[{}] {}: {}\n", kind(f), location(f), f.message));
        for e in &f.evidence {
            match (&e.path, e.line, &e.quote) {
                (Some(path), Some(line), Some(quote)) => out.push_str(&format!("    {path}:{line}: {quote}\n      {}\n", e.explanation)),
                _ => out.push_str(&format!("    {}\n", e.explanation)),
            }
        }
    }
    out.push_str(&format!("\n{}\n", status(r)));
    out
}

pub fn markdown(r: &Report) -> String {
    let icon = if r.errors() > 0 {
        "❌"
    } else if r.warnings() > 0 {
        "⚠️"
    } else {
        "✅"
    };
    let mut out = format!("{COMMENT_MARKER}\n### {icon} Workbench intent check\n\n{}\n\n", status(r));
    out.push_str(&format!(
        "Compared `{}` → `{}`: {} changed file(s), {} node(s) in scope.\n\n",
        short(&r.base),
        short(&r.head),
        r.changed_files.len(),
        r.nodes.len()
    ));
    let section = |out: &mut String, title: &str, findings: Vec<&Finding>| {
        if findings.is_empty() {
            return;
        }
        out.push_str(&format!("#### {title}\n\n"));
        for f in findings {
            out.push_str(&format!("- **{}** `{}` — {}\n", kind(f), location(f), f.message));
            for e in &f.evidence {
                match (&e.path, e.line, &e.quote) {
                    (Some(path), Some(line), Some(quote)) => out.push_str(&format!("  - `{path}:{line}` `{quote}` — {}\n", e.explanation)),
                    _ => out.push_str(&format!("  - {}\n", e.explanation)),
                }
            }
        }
        out.push('\n');
    };
    section(&mut out, "Errors", r.findings.iter().filter(|f| f.severity == Severity::Error).collect());
    section(&mut out, "Warnings", r.findings.iter().filter(|f| f.severity == Severity::Warning).collect());
    if !r.nodes.is_empty() {
        out.push_str("<details><summary>Nodes in scope</summary>\n\n| Node | Verdict | Why in scope |\n|---|---|---|\n");
        for n in &r.nodes {
            let verdict = format!("{}{}", n.verdict, skip_note(n)).replace('|', "\\|");
            out.push_str(&format!("| `{}` {} | {verdict} | {} |\n", n.node, n.title.replace('|', "\\|"), n.reasons.join("; ").replace('|', "\\|")));
        }
        out.push_str("\n</details>\n\n");
    }
    out.push_str("<sub>A red check means code and committed intent disagree. Fix the code, or update the node's description in `.workbench/graph.json` if the intent really changed.</sub>\n");
    out
}

pub fn json(r: &Report) -> String {
    let mut s = serde_json::to_string_pretty(r).expect("report serialises");
    s.push('\n');
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::OnLlmError;
    use crate::{Evidence, Kind};
    use workbench_graph::NodeKey;

    fn report() -> Report {
        Report {
            schema_version: 1,
            tool_version: "0.1.0".into(),
            base: "aaaaaaaaaaaaaaaa".into(),
            head: "bbbbbbbbbbbbbbbb".into(),
            mode: Mode::Fail,
            on_llm_error: OnLlmError::Fail,
            model: None,
            prompt_version: "v".into(),
            changed_files: vec!["src/a.rs".into()],
            nodes: vec![],
            findings: vec![Finding {
                severity: Severity::Error,
                kind: Kind::Drifted,
                node: Some(NodeKey::new(None, "a")),
                path: None,
                message: "code no longer matches".into(),
                evidence: vec![Evidence {
                    path: Some("src/a.rs".into()), line: Some(3), quote: Some("let x = 1;".into()), explanation: "claim — why".into()
                }],
            }],
        }
    }

    #[test]
    fn text_lists_errors_with_evidence() {
        let t = text(&report());
        assert!(t.contains("error[drifted] a: code no longer matches"));
        assert!(t.contains("src/a.rs:3: let x = 1;"));
        assert!(t.contains("Drift found: 1 error(s)"));
    }

    #[test]
    fn markdown_starts_with_marker() {
        assert!(markdown(&report()).starts_with(COMMENT_MARKER));
    }

    #[test]
    fn exit_codes_follow_mode() {
        let mut r = report();
        assert_eq!(r.exit_code(), crate::EXIT_DRIFT);
        r.mode = Mode::Warn;
        assert_eq!(r.exit_code(), crate::EXIT_CLEAN);
        r.mode = Mode::Fail;
        r.findings[0].kind = Kind::LlmError;
        assert_eq!(r.exit_code(), crate::EXIT_INFRA);
    }
}

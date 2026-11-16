//! `.workbench/check.toml`. Every field is optional; a repo without the file gets the defaults.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::Kind;

pub const CONFIG_FILE: &str = ".workbench/check.toml";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Report findings but always exit 0. For the first weeks of a rollout.
    Warn,
    /// Exit 1 when a finding of a `fail_on` kind is present. The default.
    Fail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnLlmError {
    /// Exit 3 when the model could not give a verdict (fail closed).
    Fail,
    /// Record a warning and carry on (fail open).
    Warn,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub mode: Mode,
    pub model: String,
    /// `low`, `medium`, `high`, `xhigh` or `max`.
    pub effort: String,
    /// Changed files outside `include`, or inside `exclude`, are ignored. Patterns without a `/`
    /// match the file name in any directory.
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub fail_on: Vec<Kind>,
    pub on_llm_error: OnLlmError,
    /// Most nodes sent to the model in one run; the rest are reported as skipped.
    pub max_llm_nodes: usize,
    /// Largest amount of source sent for one node. Larger nodes are skipped, never truncated.
    pub max_node_bytes: usize,
    /// Descriptions shorter than this are too vague to verify.
    pub min_description_words: usize,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            mode: Mode::Fail,
            model: "claude-sonnet-5-5".into(),
            effort: "medium".into(),
            include: vec!["**".into()],
            exclude: [".workbench/**", ".github/**", "*.md", "*.lock", "package-lock.json", "LICENSE*", ".gitignore"].map(String::from).to_vec(),
            fail_on: vec![Kind::Drifted, Kind::MissingFile, Kind::DanglingLink],
            on_llm_error: OnLlmError::Fail,
            max_llm_nodes: 20,
            max_node_bytes: 200_000,
            min_description_words: 12,
        }
    }
}

impl Config {
    pub fn load(root: &Path) -> Result<Config, String> {
        match std::fs::read_to_string(root.join(CONFIG_FILE)) {
            Ok(text) => toml::from_str(&text).map_err(|e| format!("{CONFIG_FILE}: {e}")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(format!("{CONFIG_FILE}: {e}")),
        }
    }

    /// Whether a changed file takes part in the check at all.
    pub fn considers(&self, path: &str) -> bool {
        self.include.iter().any(|p| glob_match(p, path)) && !self.exclude.iter().any(|p| glob_match(p, path))
    }
}

/// Gitignore-style matching: `*` and `?` stay inside one path segment, `**` crosses segments,
/// and a pattern without `/` matches the file name anywhere.
pub fn glob_match(pattern: &str, path: &str) -> bool {
    if !pattern.contains('/') && pattern != "**" {
        let name = path.rsplit('/').next().unwrap_or(path);
        return matches(pattern.as_bytes(), name.as_bytes());
    }
    matches(pattern.as_bytes(), path.as_bytes())
}

fn matches(p: &[u8], s: &[u8]) -> bool {
    if let Some(rest) = p.strip_prefix(b"**/") {
        return matches(rest, s) || s.iter().position(|&c| c == b'/').is_some_and(|i| matches(p, &s[i + 1..]));
    }
    if let Some(rest) = p.strip_prefix(b"**") {
        return (0..=s.len()).any(|i| matches(rest, &s[i..]));
    }
    match p.first() {
        None => s.is_empty(),
        Some(b'*') => {
            for i in 0..=s.len() {
                if matches(&p[1..], &s[i..]) {
                    return true;
                }
                if i < s.len() && s[i] == b'/' {
                    return false;
                }
            }
            false
        }
        Some(b'?') => s.first().is_some_and(|&c| c != b'/') && matches(&p[1..], &s[1..]),
        Some(&c) => s.first() == Some(&c) && matches(&p[1..], &s[1..]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_rules() {
        assert!(glob_match("**", "src/a/b.rs"));
        assert!(glob_match("*.md", "docs/guide/README.md"));
        assert!(glob_match(".github/**", ".github/workflows/ci.yml"));
        assert!(glob_match("src/*.rs", "src/main.rs"));
        assert!(!glob_match("src/*.rs", "src/a/main.rs"));
        assert!(glob_match("src/**/*.rs", "src/main.rs"));
        assert!(glob_match("src/**/*.rs", "src/a/b/main.rs"));
        assert!(!glob_match("*.md", "src/main.rs"));
    }

    #[test]
    fn default_config_ignores_docs_and_workbench_files() {
        let c = Config::default();
        assert!(c.considers("src/main.rs"));
        assert!(!c.considers("README.md"));
        assert!(!c.considers(".workbench/graph.json"));
        assert!(!c.considers("Cargo.lock"));
    }

    #[test]
    fn parses_partial_toml() {
        let c: Config = toml::from_str("mode = \"warn\"\nfail_on = [\"drifted\"]").unwrap();
        assert_eq!(c.mode, Mode::Warn);
        assert_eq!(c.fail_on, vec![Kind::Drifted]);
        assert_eq!(c.max_llm_nodes, 20);
    }
}

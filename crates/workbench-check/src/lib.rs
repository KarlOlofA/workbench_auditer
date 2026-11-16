//! `workbench check`: compares the code in a change with the intent committed in
//! `.workbench/graph.json` and reports drift.
//!
//! The check runs in three layers, cheapest and most certain first:
//! 1. structural: files and links the graph names must exist (no model),
//! 2. description lint: descriptions must be specific enough to verify (no model),
//! 3. satisfaction: for each node the change touched, a model reads the node's files and says
//!    whether they still do what the description claims, citing lines that are then verified.
#![forbid(unsafe_code)]

pub mod config;
pub mod git;
pub mod lint;
pub mod report;
pub mod satisfaction;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use workbench_graph::{ChangeKind, GRAPH_FILE, Graph, Node, NodeKey};
use workbench_llm::Model;

use config::{Config, Mode, OnLlmError};
use satisfaction::Verdict;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// The model showed that code no longer does what the node's description says.
    Drifted,
    /// A node names a file that this change deleted.
    MissingFile,
    /// A node links to a node id that does not exist in its network.
    DanglingLink,
    /// A flow lists a node id that does not exist in its network.
    DanglingFlowNode,
    /// The model could not decide, or its evidence did not check out.
    Uncertain,
    /// A node names a file that is not in the repository and was not deleted by this change
    /// (often a file the program creates at run time, or breakage that predates this change).
    UntrackedFile,
    /// A description is too vague to verify.
    VagueDescription,
    /// A changed file that no node owns.
    UnmappedChange,
    /// A node that should have been checked by the model but was not.
    Skipped,
    /// The model could not be reached or gave unusable output.
    LlmError,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Evidence {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quote: Option<String>,
    pub explanation: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Finding {
    pub severity: Severity,
    pub kind: Kind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<NodeKey>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub message: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<Evidence>,
}

/// One node the change touched, and what the check concluded about it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NodeCheck {
    pub node: NodeKey,
    pub title: String,
    /// Why the node is in scope (its files changed, its intent changed, ...).
    pub reasons: Vec<String>,
    /// `satisfied`, `drifted`, `uncertain`, or `not_checked` when the model was not asked.
    pub verdict: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub summary: String,
    pub cached: bool,
}

/// The full result of one run. Contains no timestamps, so the same inputs give the same bytes.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Report {
    pub schema_version: u32,
    pub tool_version: String,
    pub base: String,
    pub head: String,
    pub mode: Mode,
    pub on_llm_error: OnLlmError,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub prompt_version: String,
    pub changed_files: Vec<String>,
    pub nodes: Vec<NodeCheck>,
    pub findings: Vec<Finding>,
}

pub const EXIT_CLEAN: i32 = 0;
pub const EXIT_DRIFT: i32 = 1;
pub const EXIT_CONFIG: i32 = 2;
pub const EXIT_INFRA: i32 = 3;

impl Report {
    pub fn errors(&self) -> usize {
        self.findings.iter().filter(|f| f.severity == Severity::Error).count()
    }

    pub fn warnings(&self) -> usize {
        self.findings.len() - self.errors()
    }

    /// 0 clean (or warn mode), 1 drift, 3 the model failed and `on_llm_error = "fail"`.
    pub fn exit_code(&self) -> i32 {
        if self.mode == Mode::Warn {
            return EXIT_CLEAN;
        }
        let is_error = |f: &&Finding| f.severity == Severity::Error;
        if self.findings.iter().filter(is_error).any(|f| f.kind != Kind::LlmError) {
            return EXIT_DRIFT;
        }
        if self.findings.iter().filter(is_error).any(|f| f.kind == Kind::LlmError) {
            return EXIT_INFRA;
        }
        EXIT_CLEAN
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// Only nodes whose files or intent the change touched. The default.
    Changed,
    /// Every node in the graph.
    All,
}

pub struct Options {
    pub root: PathBuf,
    /// Branch or commit to compare with; the check uses its merge base with HEAD.
    pub base: String,
    pub scope: Scope,
    pub use_llm: bool,
    /// Overrides `mode` from the config file.
    pub mode: Option<Mode>,
}

/// Runs the check. `connect` is only called when some node needs the model.
/// An `Err` is a usage or configuration problem (exit code 2).
pub fn run(opts: &Options, connect: impl FnOnce(&Config) -> Result<Box<dyn Model>, String>) -> Result<Report, String> {
    let root = &opts.root;
    let config = Config::load(root)?;
    let graph = workbench_graph::load(root)?.ok_or_else(|| format!("{GRAPH_FILE} not found in {}", root.display()))?;
    let base = git::merge_base(root, &opts.base).map_err(|e| {
        format!("{e}\ncould not compare with `{}`: pass --base, and in CI fetch full history (actions/checkout with fetch-depth: 0)", opts.base)
    })?;
    let head = git::commit_of(root, "HEAD")?;
    let base_graph = match git::show(root, &base, GRAPH_FILE)? {
        Some(text) => workbench_graph::parse(&text).unwrap_or_default(),
        None => Graph::default(),
    };
    let changed: Vec<git::ChangedFile> = git::changed_files(root, &base)?.into_iter().filter(|f| config.considers(&f.path)).collect();
    let deleted: BTreeSet<&str> = changed.iter().filter(|f| f.deleted).map(|f| f.path.as_str()).collect();

    let intent_changes = workbench_graph::diff(&base_graph, &graph);
    let removed: BTreeSet<NodeKey> = intent_changes.iter().filter(|c| c.kind == ChangeKind::Removed).map(|c| c.key.clone()).collect();
    let affected = affected_nodes(&graph, &intent_changes, &changed, opts.scope);

    let mut findings = Vec::new();
    let finding = |kind: Kind, node: Option<&NodeKey>, path: Option<&str>, message: String| Finding {
        severity: if config.fail_on.contains(&kind) { Severity::Error } else { Severity::Warning },
        kind,
        node: node.cloned(),
        path: path.map(String::from),
        message,
        evidence: Vec::new(),
    };

    // Layer 1: structure.
    for (key, node) in graph.all_nodes() {
        let in_scope = affected.contains_key(&key);
        if in_scope && !node.is_reference() {
            for f in node.files.iter().filter(|f| !root.join(f).exists()) {
                // Only breakage this change caused is an error; anything else predates it or is
                // created at run time.
                if deleted.contains(f.as_str()) || git::exists(root, &base, f)? {
                    findings.push(finding(Kind::MissingFile, Some(&key), Some(f), format!("`{f}` was deleted in this change, but the node still claims it")));
                } else {
                    let message = format!("`{f}` is not in the repository; fine if the program creates it at run time");
                    findings.push(finding(Kind::UntrackedFile, Some(&key), Some(f), message));
                }
            }
        }
        let net = graph.net(key.scope.as_deref()).expect("node comes from this graph");
        for link in node.links.iter().filter(|l| net.node(l).is_none()) {
            let target = NodeKey::new(key.scope.as_deref(), link);
            if in_scope || removed.contains(&target) || opts.scope == Scope::All {
                findings.push(finding(Kind::DanglingLink, Some(&key), None, format!("links to `{link}`, which is not a node in this network")));
            }
        }
    }
    for (scope, net) in graph.nets() {
        for flow in &net.flows {
            for id in flow.nodes.iter().filter(|id| net.node(id).is_none()) {
                if removed.contains(&NodeKey::new(scope, id)) || opts.scope == Scope::All {
                    let message = format!("flow `{}` lists `{id}`, which is not a node in this network", flow.name);
                    findings.push(finding(Kind::DanglingFlowNode, None, None, message));
                }
            }
        }
    }
    for f in changed.iter().filter(|f| !f.deleted) {
        if !graph.all_nodes().iter().any(|(_, n)| owns(n, &f.path)) {
            findings.push(finding(Kind::UnmappedChange, None, Some(&f.path), format!("`{}` changed, but no node owns it", f.path)));
        }
    }

    // Layers 2 and 3: lint, then the model for nodes that pass.
    let rules = workbench_graph::load_rules(root)?;
    let mut model: Option<Box<dyn Model>> = None;
    let mut connect = Some(connect);
    let mut sent = 0;
    let mut nodes = Vec::new();
    for (key, reasons) in &affected {
        let node = graph.find(key).expect("affected nodes come from this graph");
        let mut check = NodeCheck {
            node: key.clone(),
            title: node.title.clone(),
            reasons: reasons.clone(),
            verdict: "not_checked".into(),
            summary: String::new(),
            cached: false,
        };
        let skip_reason = if node.is_reference() {
            Some("reference nodes describe another project".to_string())
        } else if node.is_attachment() {
            Some("attachment nodes stand in for a module; its own nodes are checked".to_string())
        } else if node.files.is_empty() {
            Some("it owns no files in this repository".to_string())
        } else if node.files.iter().all(|f| missing_of(&findings, key).contains(&f.as_str())) {
            Some("all of its files are missing".to_string())
        } else if let Some(problem) = lint::problem(node, config.min_description_words) {
            findings.push(finding(Kind::VagueDescription, Some(key), None, problem));
            Some("its description is too vague to verify".to_string())
        } else {
            None
        };
        if let Some(reason) = skip_reason {
            check.summary = format!("not sent to the model: {reason}");
            nodes.push(check);
            continue;
        }
        if !opts.use_llm {
            nodes.push(check);
            continue;
        }
        if sent == config.max_llm_nodes {
            findings.push(finding(Kind::Skipped, Some(key), None, format!("not checked: more than max_llm_nodes ({}) nodes changed", config.max_llm_nodes)));
            nodes.push(check);
            continue;
        }
        let source = match satisfaction::gather_source(root, node, config.max_node_bytes) {
            Ok(source) => source,
            Err(reason) => {
                findings.push(finding(Kind::Skipped, Some(key), None, format!("not checked: {reason}")));
                nodes.push(check);
                continue;
            }
        };
        if model.is_none() {
            let connect = connect.take().expect("connect is only taken once");
            model = Some(connect(&config)?);
        }
        let model = model.as_deref().expect("model was just connected");
        let net = graph.net(key.scope.as_deref()).expect("node comes from this graph");
        let neighbours: Vec<String> = node.links.iter().filter_map(|l| net.node(l)).map(|n| n.title.clone()).collect();
        // Files that are gone are already reported by the structure layer. The rest of the node
        // is still checked, so a deleted file cannot hide a behaviour change in the others.
        let missing: Vec<String> = missing_of(&findings, key).into_iter().map(String::from).collect();
        let request = satisfaction::request(node, &workbench_graph::rules_for(&rules, &node.id), &neighbours, &source, &missing);
        sent += 1;
        match satisfaction::check(root, model, &config.effort, &request, &source) {
            Ok(outcome) => {
                check.cached = outcome.cached;
                check.summary = outcome.summary;
                match outcome.verdict {
                    Verdict::Satisfied => check.verdict = "satisfied".into(),
                    Verdict::Drifted(evidence) => {
                        check.verdict = "drifted".into();
                        let mut f = finding(Kind::Drifted, Some(key), None, format!("code no longer matches the description: {}", check.summary));
                        f.evidence = evidence;
                        findings.push(f);
                    }
                    Verdict::Uncertain(reason) => {
                        check.verdict = "uncertain".into();
                        findings.push(finding(Kind::Uncertain, Some(key), None, reason));
                    }
                }
            }
            Err(e) => {
                let mut f = finding(Kind::LlmError, Some(key), None, e.to_string());
                f.severity = if config.on_llm_error == OnLlmError::Fail { Severity::Error } else { Severity::Warning };
                findings.push(f);
            }
        }
        nodes.push(check);
    }

    findings.sort_by(|a, b| (a.severity, a.kind, &a.node, &a.path, &a.message).cmp(&(b.severity, b.kind, &b.node, &b.path, &b.message)));
    Ok(Report {
        schema_version: 1,
        tool_version: env!("CARGO_PKG_VERSION").into(),
        base,
        head,
        mode: opts.mode.unwrap_or(config.mode),
        on_llm_error: config.on_llm_error,
        model: model.map(|m| m.id().to_string()),
        prompt_version: satisfaction::PROMPT_VERSION.into(),
        changed_files: changed.iter().map(|f| f.path.clone()).collect(),
        nodes,
        findings,
    })
}

/// The files of `key` that the structure layer found missing (deleted or never tracked).
fn missing_of<'a>(findings: &'a [Finding], key: &NodeKey) -> Vec<&'a str> {
    findings
        .iter()
        .filter(|f| matches!(f.kind, Kind::MissingFile | Kind::UntrackedFile) && f.node.as_ref() == Some(key))
        .filter_map(|f| f.path.as_deref())
        .collect()
}

/// Whether `node` claims `path`, directly or through a directory it lists.
pub fn owns(node: &Node, path: &str) -> bool {
    node.files.iter().any(|f| {
        let f = f.trim_end_matches('/');
        path == f || path.strip_prefix(f).is_some_and(|rest| rest.starts_with('/'))
    })
}

/// Nodes in scope, each with the reasons it is in scope, in a stable order.
fn affected_nodes(graph: &Graph, intent_changes: &[workbench_graph::Change], changed: &[git::ChangedFile], scope: Scope) -> BTreeMap<NodeKey, Vec<String>> {
    let mut affected: BTreeMap<NodeKey, Vec<String>> = BTreeMap::new();
    for c in intent_changes {
        let reason = match &c.kind {
            ChangeKind::Added => "node added to the graph".to_string(),
            ChangeKind::Modified(fields) => {
                let names: Vec<String> =
                    fields.iter().map(|f| serde_json::to_value(f).expect("field serialises").as_str().unwrap_or_default().to_string()).collect();
                format!("intent changed: {}", names.join(", "))
            }
            ChangeKind::Removed => continue,
        };
        affected.entry(c.key.clone()).or_default().push(reason);
    }
    for (key, node) in graph.all_nodes() {
        let touched: Vec<&str> = changed.iter().filter(|f| owns(node, &f.path)).map(|f| f.path.as_str()).collect();
        if !touched.is_empty() {
            let more = if touched.len() > 5 { format!(" and {} more", touched.len() - 5) } else { String::new() };
            let list: Vec<&str> = touched.into_iter().take(5).collect();
            affected.entry(key.clone()).or_default().push(format!("files changed: {}{more}", list.join(", ")));
        }
        if scope == Scope::All {
            affected.entry(key).or_default().push("full scan".into());
        }
    }
    affected
}

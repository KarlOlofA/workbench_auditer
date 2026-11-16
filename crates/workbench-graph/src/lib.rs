//! The Workbench architecture graph (`.workbench/graph.json`) and project rules
//! (`.workbench/rules.json`), as the desktop app writes them.
//!
//! Ported from `workbench_native/src/graph.rs` and `src/rules.rs` without the layout and UI
//! parts. Unknown fields such as `pos` are ignored on read, so this crate only ever reads graphs.
#![forbid(unsafe_code)]

use std::path::Path;

use serde::{Deserialize, Serialize};

pub const GRAPH_FILE: &str = ".workbench/graph.json";
pub const RULES_FILE: &str = ".workbench/rules.json";
pub const REFERENCE_KIND: &str = "reference";

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RefNode {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
}

/// Points at a node in another project's graph.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Reference {
    #[serde(default)]
    pub source: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<RefNode>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Node {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub description: String,
    /// Repo-relative paths (files or directories) that implement this node.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// Ids of nodes in the same network that this node calls or depends on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<String>,
    /// Set on attachment nodes: the id of the module this node stands for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<Reference>,
}

impl Node {
    /// Reference nodes describe code in another project, so they own no files here.
    pub fn is_reference(&self) -> bool {
        self.reference.is_some() || self.kind.trim().eq_ignore_ascii_case(REFERENCE_KIND)
    }

    /// Attachment nodes stand in for a module; the module's own nodes own the code.
    pub fn is_attachment(&self) -> bool {
        self.module.is_some()
    }
}

/// An isolated feature with its own node network.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Module {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(flatten)]
    pub net: Graph,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Flow {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub nodes: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Graph {
    #[serde(default)]
    pub nodes: Vec<Node>,
    #[serde(default)]
    pub flows: Vec<Flow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modules: Vec<Module>,
}

/// Where a node lives: the main network (`scope: None`) or a module's network.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct NodeKey {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    pub id: String,
}

impl NodeKey {
    pub fn new(scope: Option<&str>, id: &str) -> Self {
        NodeKey { scope: scope.map(String::from), id: id.to_string() }
    }
}

impl std::fmt::Display for NodeKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.scope {
            Some(scope) => write!(f, "{scope}/{}", self.id),
            None => write!(f, "{}", self.id),
        }
    }
}

impl Graph {
    pub fn node(&self, id: &str) -> Option<&Node> {
        self.nodes.iter().find(|n| n.id == id)
    }

    pub fn module(&self, id: &str) -> Option<&Module> {
        self.modules.iter().find(|m| m.id == id)
    }

    /// The main network for `None`, or the network of the module with that id.
    pub fn net(&self, scope: Option<&str>) -> Option<&Graph> {
        match scope {
            None => Some(self),
            Some(id) => self.module(id).map(|m| &m.net),
        }
    }

    /// The main network followed by every module network.
    pub fn nets(&self) -> Vec<(Option<&str>, &Graph)> {
        let mut out = vec![(None, self)];
        out.extend(self.modules.iter().map(|m| (Some(m.id.as_str()), &m.net)));
        out
    }

    pub fn all_nodes(&self) -> Vec<(NodeKey, &Node)> {
        self.nets().into_iter().flat_map(|(scope, net)| net.nodes.iter().map(move |n| (NodeKey::new(scope, &n.id), n))).collect()
    }

    pub fn find(&self, key: &NodeKey) -> Option<&Node> {
        self.net(key.scope.as_deref()).and_then(|net| net.node(&key.id))
    }
}

pub fn parse(text: &str) -> Result<Graph, String> {
    serde_json::from_str(text).map_err(|e| format!("{GRAPH_FILE}: {e}"))
}

/// Reads the graph of the repo at `root`. `Ok(None)` when the repo has no graph.
pub fn load(root: &Path) -> Result<Option<Graph>, String> {
    match std::fs::read_to_string(root.join(GRAPH_FILE)) {
        Ok(text) => parse(&text).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{GRAPH_FILE}: {e}")),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Field {
    Title,
    Kind,
    Description,
    Files,
    Links,
    Module,
    Reference,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Added,
    Removed,
    Modified(Vec<Field>),
}

/// One node whose intent differs between two graphs.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub key: NodeKey,
    pub kind: ChangeKind,
}

/// Node-level intent changes from `base` to `cur`, across the main network and all modules.
/// Unlike the desktop app's diff, a change to `files` counts too, because it moves which code a
/// node claims.
pub fn diff(base: &Graph, cur: &Graph) -> Vec<Change> {
    let empty = Graph::default();
    let mut scopes: Vec<Option<&str>> = vec![None];
    scopes.extend(cur.modules.iter().map(|m| Some(m.id.as_str())));
    scopes.extend(base.modules.iter().map(|m| Some(m.id.as_str())).filter(|s| cur.net(*s).is_none()));
    let mut out = Vec::new();
    for scope in scopes {
        let b = base.net(scope).unwrap_or(&empty);
        let c = cur.net(scope).unwrap_or(&empty);
        out.extend(diff_net(b, c, scope));
    }
    out
}

fn diff_net(base: &Graph, cur: &Graph, scope: Option<&str>) -> Vec<Change> {
    let mut out = Vec::new();
    for after in &cur.nodes {
        let key = NodeKey::new(scope, &after.id);
        match base.node(&after.id) {
            None => out.push(Change { key, kind: ChangeKind::Added }),
            Some(before) => {
                let fields = changed_fields(before, after);
                if !fields.is_empty() {
                    out.push(Change { key, kind: ChangeKind::Modified(fields) });
                }
            }
        }
    }
    for before in base.nodes.iter().filter(|n| cur.node(&n.id).is_none()) {
        out.push(Change { key: NodeKey::new(scope, &before.id), kind: ChangeKind::Removed });
    }
    out
}

fn changed_fields(before: &Node, after: &Node) -> Vec<Field> {
    let mut fields = Vec::new();
    if before.title.trim() != after.title.trim() {
        fields.push(Field::Title);
    }
    if before.kind.trim() != after.kind.trim() {
        fields.push(Field::Kind);
    }
    if before.description.trim() != after.description.trim() {
        fields.push(Field::Description);
    }
    if sorted(&before.files) != sorted(&after.files) {
        fields.push(Field::Files);
    }
    if sorted(&before.links) != sorted(&after.links) {
        fields.push(Field::Links);
    }
    if before.module != after.module {
        fields.push(Field::Module);
    }
    if before.reference != after.reference {
        fields.push(Field::Reference);
    }
    fields
}

fn sorted(v: &[String]) -> Vec<&String> {
    let mut s: Vec<&String> = v.iter().collect();
    s.sort();
    s.dedup();
    s
}

/// A project rule from `.workbench/rules.json`. `scope` limits it to one node id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Default, Deserialize)]
struct RulesFile {
    #[serde(default)]
    rules: Vec<Rule>,
}

pub fn load_rules(root: &Path) -> Result<Vec<Rule>, String> {
    match std::fs::read_to_string(root.join(RULES_FILE)) {
        Ok(text) => serde_json::from_str::<RulesFile>(&text).map(|f| f.rules).map_err(|e| format!("{RULES_FILE}: {e}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("{RULES_FILE}: {e}")),
    }
}

/// Enabled, non-empty rules that apply to node `id` (unscoped rules apply everywhere).
pub fn rules_for<'a>(rules: &'a [Rule], id: &str) -> Vec<&'a Rule> {
    rules
        .iter()
        .filter(|r| r.enabled && !(r.title.trim().is_empty() && r.body.trim().is_empty()))
        .filter(|r| r.scope.as_deref().is_none_or(|s| s == id))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, description: &str, files: &[&str]) -> Node {
        Node {
            id: id.into(),
            title: id.into(),
            kind: "service".into(),
            description: description.into(),
            files: files.iter().map(|f| f.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn diff_reports_added_removed_and_modified_fields() {
        let base = Graph { nodes: vec![node("a", "old", &["a.rs"]), node("gone", "x", &[])], ..Default::default() };
        let cur = Graph { nodes: vec![node("a", "new", &["a.rs", "b.rs"]), node("fresh", "y", &[])], ..Default::default() };
        let changes = diff(&base, &cur);
        assert_eq!(changes.len(), 3);
        assert_eq!(changes[0], Change { key: NodeKey::new(None, "a"), kind: ChangeKind::Modified(vec![Field::Description, Field::Files]) });
        assert_eq!(changes[1].kind, ChangeKind::Added);
        assert_eq!(changes[2], Change { key: NodeKey::new(None, "gone"), kind: ChangeKind::Removed });
    }

    #[test]
    fn diff_covers_module_networks() {
        let module = |d: &str| Module {
            id: "m".into(),
            title: "M".into(),
            description: String::new(),
            net: Graph { nodes: vec![node("inner", d, &[])], ..Default::default() },
        };
        let base = Graph { modules: vec![module("before")], ..Default::default() };
        let cur = Graph { modules: vec![module("after")], ..Default::default() };
        let changes = diff(&base, &cur);
        assert_eq!(changes, vec![Change { key: NodeKey::new(Some("m"), "inner"), kind: ChangeKind::Modified(vec![Field::Description]) }]);
    }

    #[test]
    fn parses_graph_with_unknown_fields() {
        let g = parse(r#"{"nodes":[{"id":"a","title":"A","pos":[1.0,2.0],"files":["x"]}],"flows":[]}"#).unwrap();
        assert_eq!(g.nodes[0].files, vec!["x"]);
    }

    #[test]
    fn rules_for_respects_scope_and_enabled() {
        let rule = |id: &str, enabled: bool, scope: Option<&str>| Rule {
            id: id.into(),
            title: "t".into(),
            body: String::new(),
            enabled,
            scope: scope.map(String::from),
        };
        let rules = vec![rule("r1", true, None), rule("r2", false, None), rule("r3", true, Some("a")), rule("r4", true, Some("b"))];
        let ids: Vec<&str> = rules_for(&rules, "a").iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, vec!["r1", "r3"]);
    }
}

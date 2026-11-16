//! Description lint (PRO-223): a description must be specific enough to verify against code.
//! Nodes that fail are reported and never sent to the model, because a vague claim can only
//! produce a noisy verdict.

use workbench_graph::Node;

const VAGUE_OPENERS: [&str; 9] = ["handles", "manages", "deals with", "takes care of", "responsible for", "various", "misc", "utilities", "helpers"];
/// A vague opener is fine when the rest of the description is long enough to be concrete.
const VAGUE_OPENER_LIMIT: usize = 20;

/// Why the node's description is too vague to check, or `None` when it passes.
/// Nodes that own no files are not linted; there is no code to verify them against.
pub fn problem(node: &Node, min_words: usize) -> Option<String> {
    let description = node.description.trim();
    let words = description.split_whitespace().count();
    if words < min_words {
        return Some(format!("description has {words} words; at least {min_words} are needed to name inputs, outputs and behaviour"));
    }
    let lower = description.to_lowercase();
    if words < VAGUE_OPENER_LIMIT
        && let Some(opener) = VAGUE_OPENERS.iter().find(|o| lower.starts_with(*o))
    {
        return Some(format!("description starts with \"{opener}\" and is short; say what goes in, what comes out and one concrete behaviour"));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(description: &str, files: &[&str]) -> Node {
        Node { id: "n".into(), title: "N".into(), description: description.into(), files: files.iter().map(|f| f.to_string()).collect(), ..Default::default() }
    }

    #[test]
    fn flags_short_and_vague_descriptions() {
        assert!(problem(&node("Handles billing.", &["a.rs"]), 12).is_some());
        assert!(problem(&node("Handles billing for all customers across every plan type we sell today.", &["a.rs"]), 12).is_some());
    }

    #[test]
    fn accepts_concrete_descriptions() {
        let d = "Reads .workbench/rules.json, drops disabled or empty rules and returns the rules that apply to one node id.";
        assert_eq!(problem(&node(d, &["src/rules.rs"]), 12), None);
    }
}

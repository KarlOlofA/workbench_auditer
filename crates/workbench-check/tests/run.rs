//! End-to-end: a real git repo in a temp dir, a fake model, and `run`.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;

use serde_json::{Value, json};
use workbench_check::{EXIT_CLEAN, EXIT_DRIFT, EXIT_INFRA, Kind, Options, Scope, run};
use workbench_llm::{JsonRequest, LlmError, Model};

struct FakeModel {
    answer: Result<Value, LlmError>,
    calls: Rc<Cell<usize>>,
    prompts: Prompts,
}

impl Model for FakeModel {
    fn id(&self) -> &str {
        "fake"
    }
    fn complete_json(&self, request: &JsonRequest) -> Result<Value, LlmError> {
        self.calls.set(self.calls.get() + 1);
        self.prompts.borrow_mut().push(request.prompt.clone());
        self.answer.clone()
    }
}

const DESCRIPTION: &str = "Sends an order to the payment provider and retries a failed request three times before giving up with an error.";

fn git(root: &Path, args: &[&str]) {
    let ok = Command::new("git").arg("-C").arg(root).args(args).output().unwrap().status.success();
    assert!(ok, "git {args:?} failed");
}

fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A repo with one commit: a graph with a `payments` node and its file.
fn repo(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("workbench-check-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["config", "user.email", "test@example.com"]);
    git(&root, &["config", "user.name", "test"]);
    let graph = json!({
        "nodes": [
            { "id": "payments", "title": "Payments", "kind": "service", "description": DESCRIPTION, "files": ["src/pay.rs"], "links": ["db"] },
            { "id": "db", "title": "Database", "kind": "db", "description": "Stores orders.", "files": ["src/db.rs"] }
        ],
        "flows": []
    });
    write(&root, ".workbench/graph.json", &graph.to_string());
    write(&root, "src/pay.rs", "fn pay() {\n    for _ in 0..3 {\n        send();\n    }\n}\n");
    write(&root, "src/db.rs", "fn save() {}\n");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "init"]);
    root
}

fn options(root: &Path, use_llm: bool) -> Options {
    Options { root: root.to_path_buf(), base: "HEAD".into(), scope: Scope::Changed, use_llm, mode: None }
}

/// Every prompt the fake model was sent.
type Prompts = Rc<RefCell<Vec<String>>>;

type Connect = Box<dyn FnOnce(&workbench_check::config::Config) -> Result<Box<dyn Model>, String>>;

/// A model that always gives `answer`, and a counter of how often it was asked.
fn fake(answer: Result<Value, LlmError>) -> (Rc<Cell<usize>>, Connect) {
    let (calls, _, connect) = recording(answer);
    (calls, connect)
}

/// Like `fake`, and also keeps every prompt the model was sent.
fn recording(answer: Result<Value, LlmError>) -> (Rc<Cell<usize>>, Prompts, Connect) {
    let calls = Rc::new(Cell::new(0));
    let prompts = Rc::new(RefCell::new(Vec::new()));
    let (counter, sent) = (calls.clone(), prompts.clone());
    let connect: Connect =
        Box::new(move |_: &workbench_check::config::Config| Ok(Box::new(FakeModel { answer, calls: counter, prompts: sent }) as Box<dyn Model>));
    (calls, prompts, connect)
}

#[test]
fn no_changes_means_nothing_in_scope_and_no_model_call() {
    let root = repo("clean");
    let (calls, connect) = fake(Ok(json!({ "verdict": "satisfied", "summary": "", "claims": [] })));
    let report = run(&options(&root, true), connect).unwrap();
    assert!(report.nodes.is_empty());
    assert_eq!(report.exit_code(), EXIT_CLEAN);
    assert_eq!(calls.get(), 0);
}

#[test]
fn verified_drift_fails_and_is_cached() {
    let root = repo("drift");
    write(&root, "src/pay.rs", "fn pay() {\n    send();\n}\n");
    let answer = json!({
        "verdict": "drifted",
        "summary": "the retry loop is gone",
        "claims": [{ "claim": "retries three times", "status": "contradicted", "path": "src/pay.rs", "line": 2, "quote": "send();", "explanation": "sends once" }]
    });
    let (calls, connect) = fake(Ok(answer.clone()));
    let report = run(&options(&root, true), connect).unwrap();
    assert_eq!(report.exit_code(), EXIT_DRIFT);
    let drift = report.findings.iter().find(|f| f.kind == Kind::Drifted).expect("drift finding");
    assert_eq!(drift.evidence[0].line, Some(2));
    assert_eq!(calls.get(), 1);

    let (calls, connect) = fake(Ok(answer));
    let again = run(&options(&root, true), connect).unwrap();
    assert_eq!(calls.get(), 0, "second run must come from the cache");
    assert_eq!(workbench_check::report::json(&again).replace("\"cached\": true", "\"cached\": false"), workbench_check::report::json(&report));
}

#[test]
fn deleted_file_still_claimed_is_an_error_without_a_model() {
    let root = repo("deleted");
    std::fs::remove_file(root.join("src/pay.rs")).unwrap();
    let (_, connect) = fake(Err(LlmError::Unavailable("not used".into())));
    let report = run(&options(&root, false), connect).unwrap();
    let missing = report.findings.iter().find(|f| f.kind == Kind::MissingFile).expect("missing file finding");
    assert!(missing.message.contains("deleted in this change"));
    assert_eq!(report.exit_code(), EXIT_DRIFT);
}

#[test]
fn vague_description_is_linted_not_sent() {
    let root = repo("vague");
    write(&root, "src/db.rs", "fn save() { write(); }\n");
    let (calls, connect) = fake(Ok(json!({ "verdict": "satisfied", "summary": "", "claims": [] })));
    let report = run(&options(&root, true), connect).unwrap();
    assert!(report.findings.iter().any(|f| f.kind == Kind::VagueDescription));
    assert_eq!(calls.get(), 0);
    assert_eq!(report.exit_code(), EXIT_CLEAN, "lint findings are warnings by default");
}

#[test]
fn unmapped_change_is_a_warning() {
    let root = repo("unmapped");
    write(&root, "src/new.rs", "fn x() {}\n");
    git(&root, &["add", "src/new.rs"]);
    let (_, connect) = fake(Err(LlmError::Unavailable("not used".into())));
    let report = run(&options(&root, false), connect).unwrap();
    assert!(report.findings.iter().any(|f| f.kind == Kind::UnmappedChange && f.path.as_deref() == Some("src/new.rs")));
    assert_eq!(report.exit_code(), EXIT_CLEAN);
}

#[test]
fn model_outage_exits_with_infra_code() {
    let root = repo("outage");
    write(&root, "src/pay.rs", "fn pay() {\n    send();\n}\n");
    let (_, connect) = fake(Err(LlmError::Unavailable("timeout".into())));
    let report = run(&options(&root, true), connect).unwrap();
    assert_eq!(report.exit_code(), EXIT_INFRA);
}

#[test]
fn never_tracked_file_is_only_a_warning() {
    let root = repo("untracked");
    let graph = std::fs::read_to_string(root.join(".workbench/graph.json")).unwrap();
    write(&root, ".workbench/graph.json", &graph.replace("\"src/db.rs\"", "\"src/db.rs\",\"data/runtime.json\""));
    let (_, connect) = fake(Err(LlmError::Unavailable("not used".into())));
    let report = run(&options(&root, false), connect).unwrap();
    assert!(report.findings.iter().any(|f| f.kind == Kind::UntrackedFile && f.path.as_deref() == Some("data/runtime.json")));
    assert_eq!(report.exit_code(), EXIT_CLEAN);
}

/// The payments node owns two files; the commit is the new base.
fn two_file_repo(name: &str) -> PathBuf {
    let root = repo(name);
    let graph = std::fs::read_to_string(root.join(".workbench/graph.json")).unwrap();
    write(&root, ".workbench/graph.json", &graph.replace("\"src/pay.rs\"", "\"src/pay.rs\",\"src/pay_test.rs\""));
    write(&root, "src/pay_test.rs", "#[test]\nfn retries() {}\n");
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "tests"]);
    root
}

#[test]
fn deleted_file_does_not_hide_drift_in_the_remaining_files() {
    let root = two_file_repo("partly-deleted");
    std::fs::remove_file(root.join("src/pay_test.rs")).unwrap();
    write(&root, "src/pay.rs", "fn pay() {\n    send();\n}\n");
    let answer = json!({
        "verdict": "drifted",
        "summary": "the retry loop is gone",
        "claims": [{ "claim": "retries three times", "status": "contradicted", "path": "src/pay.rs", "line": 2, "quote": "send();", "explanation": "sends once" }]
    });
    let (calls, prompts, connect) = recording(Ok(answer));
    let report = run(&options(&root, true), connect).unwrap();
    assert_eq!(calls.get(), 1, "the node is still sent to the model");
    let prompt = &prompts.borrow()[0];
    assert!(prompt.contains("`src/pay_test.rs`") && prompt.contains("not in the repository"), "the prompt names the missing file");
    assert!(prompt.contains("<file path=\"src/pay.rs\">"));
    assert!(report.findings.iter().any(|f| f.kind == Kind::MissingFile));
    assert!(report.findings.iter().any(|f| f.kind == Kind::Drifted), "the behaviour change is reported too");
}

#[test]
fn node_with_every_file_missing_is_not_sent_and_says_why() {
    let root = repo("all-deleted");
    std::fs::remove_file(root.join("src/pay.rs")).unwrap();
    let (calls, connect) = fake(Ok(json!({ "verdict": "satisfied", "summary": "", "claims": [] })));
    let report = run(&options(&root, true), connect).unwrap();
    assert_eq!(calls.get(), 0);
    let text = workbench_check::report::text(&report);
    assert!(text.contains("not_checked payments — Payments (not sent to the model: all of its files are missing)"), "{text}");
}

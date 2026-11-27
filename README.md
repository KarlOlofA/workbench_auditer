# THIS IS NOT READY FOR USE!!!

# GENUINLY IGNORE THIS PROJECT FOR NOW!!!

# USE WORKBENCH EDITOR INSTEAD

# workbench check

A CI gate that fails the build when code stops doing what its committed intent says.

Workbench keeps an architecture graph in `.workbench/graph.json`. Each node names the files
that implement it and describes, in plain sentences, what those files must do. That graph is
the intent. `workbench check` runs on every pull request and reports, node by node, where the
code and the intent disagree. It runs without the Workbench desktop app, so it checks code from
any agent or any person: GitHub agents, Claude Code in a terminal, or a human.

## The loop

1. A person edits intent: a node's description in `.workbench/graph.json`, committed like code.
2. Workbench diffs that against the baseline and turns the change into a scoped work order.
3. An agent (or a person) changes the code.
4. `workbench check` verifies that every touched node's code still satisfies its description.
5. On green, the change merges and the intent is absorbed; on red, the PR shows exactly which claim broke.

```mermaid
flowchart LR
    A[Edit intent<br/>graph.json] --> B[Diff vs baseline]
    B --> C[Scoped work order]
    C --> D[Agent implements]
    D --> E{workbench check}
    E -- drift --> F[Red build +<br/>PR comment with evidence]
    F --> D
    E -- clean --> G[Merge: intent absorbed]
```

## Adopt it: one YAML snippet

```yaml
# .github/workflows/workbench.yml
name: Workbench
on: pull_request
permissions:
  contents: read
  pull-requests: write
jobs:
  intent:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
        with:
          fetch-depth: 0 # the check compares with the PR's merge base
      - uses: OWNER/workbench-auditer/action@v0.1.0
        with:
          anthropic-api-key: ${{ secrets.ANTHROPIC_API_KEY }}
```

The action downloads the release binary, restores the verdict cache, runs the check, writes
the report to the job summary, keeps **one** PR comment up to date (it never posts a comment
for a clean PR that has none yet), and fails the job with the check's exit code. Without an API
key it runs only the checks that need no model.

Locally:

```sh
cargo install --path crates/workbench-cli   # or download a release binary
workbench check --base origin/main          # compares the working tree with the merge base
workbench check --no-llm --all              # structure and lint for every node, no model
```

## What it checks

The check runs in three layers, cheapest and most certain first. Only nodes the change touched
are in scope: nodes whose files changed, and nodes whose intent changed in `graph.json`
(`--all` checks every node).

| Layer | Needs a model | Finds |
|---|---|---|
| Structure | no | files a node claims that this change deleted, links and flow entries pointing at nodes that no longer exist, changed files no node owns |
| Description lint | no | descriptions too vague to verify (too short, or a short "handles X"); these nodes are reported and not sent to the model |
| Satisfaction | yes | for each in-scope node, the model reads all of the node's files and says whether they still do what the description claims |

The model's answer is trusted only as far as it can be checked. Every contradiction must cite a
file, a line and the exact text of that line, and the check confirms the text is really there
(within three lines). A "drifted" answer whose evidence does not check out is downgraded to
"uncertain", which is a warning. Verdicts are cached by a hash of the prompt version, model,
effort and the full prompt (description plus file contents), so re-running a commit gives the
same report and costs nothing.

## Configuration

`.workbench/check.toml` (every field is optional):

```toml
mode = "fail"                 # "warn" reports but always exits 0
model = "claude-sonnet-5-5"
effort = "medium"             # low | medium | high | xhigh | max
include = ["**"]
exclude = [".workbench/**", ".github/**", "*.md", "*.lock", "package-lock.json", "LICENSE*", ".gitignore"]
fail_on = ["drifted", "missing_file", "dangling_link"]
on_llm_error = "fail"         # "warn" lets the build pass when the model is unreachable
max_llm_nodes = 20            # nodes beyond this are reported as skipped
max_node_bytes = 200000       # larger nodes are skipped, never truncated
min_description_words = 12
```

Finding kinds: `drifted`, `missing_file`, `dangling_link`, `dangling_flow_node`, `uncertain`,
`untracked_file`, `vague_description`, `unmapped_change`, `skipped`, `llm_error`. Kinds in
`fail_on` are errors; the rest are warnings.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | No errors, or `mode = "warn"` |
| 1 | Drift: at least one finding of a `fail_on` kind |
| 2 | Usage or configuration error (no graph, bad config, base not found, no API key when the model is needed) |
| 3 | The model could not give a verdict and `on_llm_error = "fail"` |

`--format json` prints a machine-readable report (`schema_version: 1`) with the base and head
commits, model, prompt version, every node in scope with its verdict, and every finding with its
evidence. It is shaped to become an evidence record later.

## Rolling it out: warn, then fail

1. Week 1–2: add the action with `mode: warn`. Every PR gets the report; nothing is blocked.
   Fix the graph where the check is right, and report every false positive (see below).
2. Fix warnings that mean the graph is stale: `unmapped_change` (give the file to a node) and
   `vague_description` (say what goes in, what comes out, one concrete behaviour).
3. Switch to `mode: fail` (the default). A red build now means code and intent disagree: fix the
   code, or edit the node's description if the intent really changed.

## Known blind spots

- **Only touched nodes are checked.** A change can break a node whose files did not change (for
  example by changing a callee's contract). Run `--all` on a schedule to catch those.
- **The model sees one node at a time.** A claim that depends on code in another node is
  answered "uncertain", not "drifted".
- **Absence is not quoted.** A claim the code no longer implements ("missing") has no line to
  quote, so it cannot be verified the way a contradiction is. It still fails the build.
- **Runtime behaviour is out of reach.** Code and description can agree while production does
  not; that needs runtime evidence (planned as the Sentry leg in Phase B).
- **Big nodes are skipped**, not truncated: split nodes larger than `max_node_bytes`.
- Files created at run time (not in git) are reported as `untracked_file` warnings, not errors.

## Example of caught drift

TODO: replace with a real case from `eval/` once it has run with a model. Seeded case
`drift-save-noop` makes `rules::save` in the Workbench desktop app a no-op while the
`rules-model` node still says it "provides load and save"; the expected report is:

```text
error[drifted] rules-model: code no longer matches the description: ...
    src/rules.rs:42: Ok(())
      Provides load and save — save returns Ok without writing the rules file
```

## Measuring precision

False positives get a gate uninstalled, so they are the primary defect.

```sh
ANTHROPIC_API_KEY=... eval/run.sh    # cases in eval/cases/<name>/{case.toml,change.patch}
```

Each case names a repo, a revision, a patch and the expected result (`drift` or `clean`). A drift
case can also set `expect_kind` (for example `"drifted"`): it then only counts as caught when the
report has a finding of that kind, so an unrelated structure error cannot pass it. The
runner reports true and false positives and negatives, timing per case, and exits non-zero on any
false positive. Add every false positive you meet in the wild as a `clean` case.

## Layout

| Path | What |
|---|---|
| `crates/workbench-graph` | Graph and rules types, loading and intent diff (shared with the desktop app) |
| `crates/workbench-check` | Structure, lint, satisfaction, cache, reports |
| `crates/workbench-llm` | `Model` trait and the Anthropic Messages client |
| `crates/workbench-cli` | The `workbench` binary |
| `action/` | The GitHub Action |
| `eval/` | Precision harness and cases |

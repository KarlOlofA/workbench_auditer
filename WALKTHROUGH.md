# Walkthrough: `workbench check`

This walkthrough explains what this repository is, how the pieces fit, and how to use it. You can
use it with or without the Workbench desktop app. The README is the reference; this file is the
tour.

## 1. What it is, in one paragraph

`workbench_auditer` builds one binary, `workbench`, with one command, `workbench check`. It
reads the architecture graph in `.workbench/graph.json`. Each node in the graph lists files and
gives a plain-English description of what those files must do. The check compares the code with
those descriptions and reports where they disagree ("drift"). It is meant to run as a CI gate on
pull requests, but it works the same on your own machine.

The binary is the only thing it ships. It does not call the Workbench backend, and the native
app does not call it. Its only outside dependencies are `git` and, for the model layer, the
Anthropic API.

## 2. Can it be used without the native app or the UI?

Yes. It was built for that.

| Needs | Required? | Notes |
|---|---|---|
| `workbench_native` (desktop app) | No | The app is one way to write `graph.json`. You can also write it by hand or with any agent. |
| `workbench_backend` | No | Nothing in this repo calls the backend. |
| A git repository with at least one commit | Yes | The check always compares with a base commit, even with `--all`. |
| `.workbench/graph.json` | Yes | Without it the check exits with code 2. |
| `ANTHROPIC_API_KEY` | Only for the model layer | Use `--no-llm` to run without a key. |

What you lose without the app: you write and update `graph.json` yourself, and nothing makes
work orders from intent edits (step 2 of the loop in the README). The check itself works the
same either way.

## 3. How the pieces fit

```
workbench (crates/workbench-cli)        parses flags, picks the base, prints the report, sets the exit code
  └─ workbench-check                    the check itself
       ├─ config.rs     .workbench/check.toml, with defaults for every field
       ├─ git.rs        merge base, changed files, file contents at a commit (runs the git binary)
       ├─ lib.rs        decides which nodes are in scope, runs the structure checks
       ├─ lint.rs       rejects descriptions too vague to check
       ├─ satisfaction.rs  one model call per node, verifies the quoted evidence, caches verdicts
       └─ report.rs     text, Markdown (PR comment) or JSON output
  ├─ workbench-graph                    serde types for graph.json, and the intent diff
  └─ workbench-llm                      Model trait and the Anthropic Messages client
action/action.yml                       GitHub Action that wraps the binary
eval/                                   precision tests on seeded drift and clean cases
```

One run does this:

1. Find the merge base of `--base` and `HEAD`.
2. List changed files (working tree compared with the base) and diff `graph.json` with the
   version at the base.
3. Put a node in scope if one of its files changed or its graph entry changed. `--all` puts every
   node in scope.
4. **Structure** (no model): files a node lists that are gone, links to nodes that no longer
   exist, changed files that no node owns.
5. **Lint** (no model): descriptions that are too short or vague are reported and not sent on.
6. **Satisfaction** (model): for each remaining node, the model reads the description and every
   file the node owns, and answers "satisfied", "drifted" or "uncertain". A "drifted" answer
   must quote a real line. If the quote is not found within three lines of the cited line, the
   answer becomes "uncertain" (a warning, not an error).
7. Print the report and exit: 0 clean, 1 drift, 2 config or usage error, 3 model unavailable.

Verdicts are cached in `.workbench/.check-cache/`, keyed by a hash of the prompt and model. A
second run on the same code costs nothing.

## 4. Try it locally

### Build

```sh
cd workbench_auditer
cargo build --release              # binary at target/release/workbench
# or install it on your PATH:
cargo install --path crates/workbench-cli
```

### First run without a model (free)

This repository has no commits yet, and the check needs a base commit. Commit first, then:

```sh
workbench check --no-llm --all --base HEAD
```

You can run it against any repository that has a graph, for example the native app:

```sh
workbench check --repo ../workbench_native --no-llm --all --base HEAD
```

I ran both. Each gave "No drift" and exit code 0. The native repo has one warning:
`.workbench/github.json` is listed in the graph but not tracked in git.

### Check a change

Edit some code, then compare with the branch you will merge into:

```sh
workbench check --no-llm --base main      # structure and lint only
```

A file that no node owns is reported as `unmapped_change`. A file a node lists that you deleted
is reported as `missing_file` (an error).

### Turn on the model

```sh
export ANTHROPIC_API_KEY=sk-ant-...
workbench check --base main               # only the nodes this change touched
workbench check --base main --all         # every node (good as a nightly job)
```

Optional: `ANTHROPIC_BASE_URL` points the client at a proxy or gateway.

### Useful flags

| Flag | What it does |
|---|---|
| `--repo <path>` | Check another repository (default `.`) |
| `--base <ref>` | Branch or commit to compare with. Default: `origin/$GITHUB_BASE_REF` in a PR, otherwise `HEAD~1` |
| `--all` | Check every node, not only the changed ones |
| `--no-llm` | Run only structure and lint |
| `--mode warn` | Report, but always exit 0 |
| `--format text\|md\|json` | Output format. JSON has `schema_version: 1` |
| `--md-out <file>` | Also write the Markdown report to a file |

## 5. Use it on another project (no Workbench app)

1. **Write `.workbench/graph.json`.** The smallest useful graph:

   ```json
   {
     "nodes": [
       {
         "id": "api-users",
         "title": "Users endpoint",
         "kind": "endpoint",
         "description": "GET /users returns a JSON array of users from the users table, sorted by creation date, newest first. It returns 401 when the request has no valid session token.",
         "files": ["src/routes/users.ts"],
         "links": []
       }
     ],
     "flows": []
   }
   ```

   Write descriptions that can be checked: what goes in, what comes out, and one concrete
   behaviour. The lint rejects descriptions under 12 words, and short ones that start with
   "handles" or "manages".

2. **Optional: add `.workbench/check.toml`** to change the mode, model, excluded files or limits.
   See this repo's own file as an example.

3. **Run it locally** with `--no-llm` first. Fix `unmapped_change` warnings by giving each file
   to a node, or by adding it to `exclude`.

4. **Add it to CI.** Use the workflow snippet in the README. Replace `OWNER/workbench-auditer`
   with the real GitHub repository once this repo is pushed and a `v*` tag has been released
   (`.github/workflows/release.yml` builds Linux and macOS binaries on each tag). Until then, a
   CI job can run `cargo install --git <repo-url> workbench-cli` and call the binary directly.

5. **Start with `mode = "warn"`**, then switch to `"fail"` when the false positives are gone.
   The README section "Rolling it out" describes this.

## 6. Where it fits with the native app

When you do use the desktop app, the work is split like this:

- **The native app** writes and edits `graph.json`. It keeps `graph.baseline.json` and turns
  intent edits into work orders for agents. `crates/workbench-graph` is a read-only port of the
  app's graph types, so both read the same file format.
- **`workbench check`** runs after the code changes, on any machine or CI runner, and confirms
  the code still matches the graph. It does not care who wrote the code: the app, Claude Code,
  a GitHub agent or a person.

## 7. Limits to know

- Only nodes touched by the change are checked. Run `--all` on a schedule to find breakage
  through contracts with other nodes.
- The model sees one node at a time. A claim that depends on another node's code comes back
  "uncertain".
- Nodes larger than `max_node_bytes` (200 KB) are skipped, not truncated.
- At most `max_llm_nodes` (20) nodes go to the model in one run. The rest are reported as
  `skipped`.
- The README's "Example of caught drift" is still a placeholder. `eval/run.sh` has not yet been
  run with a model.

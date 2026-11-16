#!/usr/bin/env bash
# Precision harness for `workbench check` (PRO-208).
#
# Each case in eval/cases/<name>/ has a case.toml (repo, rev, expect, needs_llm and optionally
# expect_kind) and a change.patch. The runner clones the repo at rev into a temp dir, applies and commits the
# patch, runs `workbench check --base <rev> --format json`, and compares the exit code with
# the expectation: 1 = drift found, 0 = clean. With expect_kind, a drift case also needs a
# finding of that kind in the report, so another error cannot make it pass by accident.
#
# A false positive (expect = "clean" but the check failed) is the primary defect: the script
# exits non-zero when there is any. Cases that need the model are skipped without
# ANTHROPIC_API_KEY.
#
# Usage: eval/run.sh [path/to/workbench]   (default: target/release/workbench, built if missing)
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
root="$(dirname "$here")"
bin="${1:-$root/target/release/workbench}"
if [[ ! -x "$bin" ]]; then
  cargo build --release --manifest-path "$root/Cargo.toml" >&2
fi
results="$(mktemp -d)"
field() { sed -n "s/^$1 *= *\"\{0,1\}\([^\"]*\)\"\{0,1\} *$/\1/p" "$2"; }

tp=0 tn=0 fp=0 fn=0 skipped=0 errors=0
printf '%-30s %-6s %-8s %-6s %s\n' CASE EXPECT RESULT SECS NOTE
for dir in "$here"/cases/*/; do
  name="$(basename "$dir")"
  repo="$(field repo "$dir/case.toml")"
  rev="$(field rev "$dir/case.toml")"
  expect="$(field expect "$dir/case.toml")"
  needs_llm="$(field needs_llm "$dir/case.toml")"
  expect_kind="$(field expect_kind "$dir/case.toml")"
  [[ "$repo" == ../* || "$repo" == ./* ]] && repo="$root/$repo"
  if [[ "$needs_llm" == "true" && -z "${ANTHROPIC_API_KEY:-}" ]]; then
    printf '%-30s %-6s %-8s %-6s %s\n' "$name" "$expect" SKIP - "needs ANTHROPIC_API_KEY"
    skipped=$((skipped + 1)); continue
  fi
  work="$results/$name"
  git clone -q "$repo" "$work"
  git -C "$work" checkout -q "$rev"
  git -C "$work" apply --index "$dir/change.patch"
  git -C "$work" -c user.name=eval -c user.email=eval@example.invalid commit -q -m "eval: $name"
  flags=(--repo "$work" --base "$rev" --format json --mode fail)
  [[ "$needs_llm" == "true" ]] || flags+=(--no-llm)
  start=$(date +%s)
  set +e; "$bin" check "${flags[@]}" > "$results/$name.json" 2> "$results/$name.err"; code=$?; set -e
  secs=$(( $(date +%s) - start ))
  case "$expect:$code" in
    drift:1)
      if [[ -n "$expect_kind" ]] && ! grep -q "\"kind\": \"$expect_kind\"" "$results/$name.json"; then
        result=FN; fn=$((fn + 1)); echo "no $expect_kind finding" >> "$results/$name.err"
      else
        result=TP; tp=$((tp + 1))
      fi ;;
    clean:0) result=TN; tn=$((tn + 1)) ;;
    clean:1) result=FP; fp=$((fp + 1)) ;;
    drift:0) result=FN; fn=$((fn + 1)) ;;
    *) result="ERR($code)"; errors=$((errors + 1)) ;;
  esac
  printf '%-30s %-6s %-8s %-6s %s\n' "$name" "$expect" "$result" "$secs" "$(head -c 120 "$results/$name.err")"
done

echo
echo "TP=$tp TN=$tn FP=$fp FN=$fn skipped=$skipped errors=$errors  (reports in $results)"
if (( tn + fp > 0 )); then
  echo "false positive rate: $fp/$((tn + fp))"
fi
(( fp == 0 && errors == 0 ))

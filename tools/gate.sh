#!/usr/bin/env bash
# make gate — the checks of `make lint test` with short output: one line per step, the lines that tell what failed,
# and the full output of every step in build/gate/<step>.log. Every step runs, even after a failure, so one run
# shows every problem — except after a failed static step (a name ending in -static: fmt, clippy, compile, docs): the
# steps after it are skipped, because tests of code that does not build or is not formatted only cost time (fail fast).
#
# Why: a tool's output stays in an agent's context and is read again at every later step of its session. Read the
# logs with grep or tail when the excerpt is not enough — never print a whole log.
#
#   tools/gate.sh                    all steps of make lint test (rust-static and rust-tests: the Rust workspace)
#   tools/gate.sh unit-go lint-go    only these Makefile targets
set -euo pipefail

ROOT=${GATE_ROOT:-$(cd "$(dirname "$0")/.." && pwd)}   # the repository (tests: a directory with a fake Makefile)
LOGS=${GATE_LOG_DIR:-$ROOT/build/gate}                 # where the full logs go
MAX_LINES=${GATE_MAX_LINES:-25}                        # at most this many lines of a failed step are shown
STEPS=(check-generated lint-shell lint-go lint-docs unit-go)
if grep -q '^[[:space:]]*rust-static:' "$ROOT/Makefile"; then   # the Rust workspace's checks, the static part first
  STEPS+=(rust-static rust-tests)
elif grep -q '^[[:space:]]*rust:' "$ROOT/Makefile"; then         # a Makefile without the split (make rust)
  STEPS+=(rust)
fi
if (($# > 0)); then STEPS=("$@"); fi

# excerpt step log — the lines of a failed step's log that tell what failed, by the tool behind the step
excerpt() {
  case $1 in
    unit-go)   # failed tests with their messages, panics, compile errors — not the passing tests
      awk '/^--- FAIL|^panic:|^FAIL|^[^ \t].*\.go:[0-9]+:[0-9]+: / { print; inblk = ($0 ~ /^--- FAIL/); next }
           /^(=== |--- PASS|--- SKIP|ok )/ { inblk = 0; next }
           inblk { print }' "$2" ;;
    lint-go | lint-docs) # findings ("file:line:col: message") and the summary, without the code snippets
      { grep -E '^[^[:space:]].*:[0-9]+(:[0-9]+)?: |^[0-9]+ issues?|undocumented declarations' "$2" || (($? == 1)); } ;;
    lint-shell) # where (file and line) and what (the SC code and message); bash -n syntax errors
      { grep -E '^In .* line [0-9]+:|^[[:space:]]*\^-- SC[0-9]+|: line [0-9]+: ' "$2" || (($? == 1)); } ;;
    rust | rust-static | rust-tests) # compiler and clippy diagnostics with their location, rustfmt diffs, failed tests and panics, the summary;
          # of cargo-nextest: the FAIL/TIMEOUT/SIGSEGV/SIGABRT line of a test, the header of its output, the summary
      { grep -E '^(error|warning)(\[[A-Z][0-9]+\])?: |^[[:space:]]*--> |^Diff in |^test .* FAILED$|^---- .* ----$|panicked at |^test result: FAILED|^[[:space:]]*(FAIL|TIMEOUT|SIGSEGV|SIGABRT) \[|^--- (STDOUT|STDERR): |^[[:space:]]*Summary \[' "$2" || (($? == 1)); } ;;
    *) tail -n "$MAX_LINES" "$2" ;;
  esac | sed -n "1,${MAX_LINES}p" | sed 's/^/  /'   # sed reads to the end: no SIGPIPE for the writer
}

mkdir -p "$LOGS"
echo "gate: ${#STEPS[@]} steps, full logs in ${LOGS#"$ROOT"/}/"
failed=()
stopped=""   # the failed static step after which the remaining steps are skipped; empty while none failed
for step in "${STEPS[@]}"; do
  log=$LOGS/$step.log
  if [[ -n $stopped ]]; then
    printf 'skip  %-16s       (%s failed)\n' "$step" "$stopped"
    continue
  fi
  start=$SECONDS
  rc=0
  make -s -C "$ROOT" "$step" > "$log" 2>&1 || rc=$?
  # tools/test-lock.sh refused (exit 75, which make reports as 2): the lock is busy and nothing was checked — say so
  # with the refusal's own exit code, not as a failed step
  if ((rc != 0)) && grep -q 'another tests are running now - please wait before you try again' "$log"; then
    printf 'busy  %-16s %4ss  %s\n' "$step" $((SECONDS - start)) "${log#"$ROOT"/}"
    sed -n "1,${MAX_LINES}p" "$log" | sed 's/^/  /'
    exit 75
  fi
  if ((rc == 0)); then
    printf 'ok    %-16s %4ss\n' "$step" $((SECONDS - start))
    if [[ $step == rust || $step == rust-tests ]]; then   # every nextest summary line of the passing run: the daemon counts them, a second one is refused
      { grep -E '^[[:space:]]*Summary \[' "$log" || (($? == 1)); } | sed 's/^/  /'
    fi
  else
    printf 'FAIL  %-16s %4ss  %s\n' "$step" $((SECONDS - start)) "${log#"$ROOT"/}"
    excerpt "$step" "$log"
    failed+=("$step")
    if [[ $step == *-static ]]; then stopped=$step; fi
  fi
done
if ((${#failed[@]} == 0)); then
  echo "gate: all ${#STEPS[@]} steps passed"
  exit 0
fi
echo "gate: ${#failed[@]} of ${#STEPS[@]} steps failed (${failed[*]}) — more: grep -n <pattern> ${LOGS#"$ROOT"/}/<step>.log"
exit 1

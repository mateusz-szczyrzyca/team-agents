---
name: team-agents-develop
description: Explains how to change the team-agents code base so that the gate, the harness's checks before review, and the reviewers accept the change. Covers where each kind of change goes in the Rust workspace (agent-core, agent-runtime, agent, agent-web), agentbus (Go) and the prompts catalog, the gate (make gate, agent gate, the test lock), test-first commits (RED/GREEN/TEST-FIX), the never-rules, the PR-1 size count, per-item publication (changes/next.md instead of version bumps) and the docs that must change with the code. Use it before you plan, write, review or hand over a change to the team-agents repository, and when the gate, the commit hook or the pre-review checks refuse a round.
---

# Developing team-agents

team-agents is a Rust workspace (`crates/`) plus a Go MCP server (`agentbus/`) plus Markdown prompts (`prompts/`).
`AGENTS.md` is binding and every agent gets it; this skill is a checklist over it, a map of where changes go, and
the mistakes the harness and the reviewers catch most often. When this skill and `AGENTS.md` differ, `AGENTS.md`
wins. The developer rules (rule IDs `GEN-*`, `TDD-*`, `TYP-*`, `ERR-*`, `API-*`, `DOC-*`, `PR-*` ...) are in
`prompts/agent/rust-developer.md` (a worker gets `prompts/worker-agent/rust-developer.md`); reviewers use
`prompts/investigator/code-review.md`.

## First steps

1. Read `AGENTS.md` whole ("Never", "Workflow and checks", "Rust", "Tests", "Commits and pull requests").
2. Read `docs/architecture.md` "Layout" (lines 11-135) before touching `crates/`; grep it for the module you change.
3. Find your kind of change in [references/change-map.md](references/change-map.md): it names the files and the
   tests to look at, and the docs that must change in the same PR.
4. Estimate the size (section "Size") before the first line. Above 1500 lines outside tests: split first.
5. Find out how the PR is published: in an agent run, `AGENT_PUBLICATION=per-item` in the environment means
   per-item mode (section "Versions and WhatsNew"). Outside a team, the integration rules of `AGENTS.md` hold.
6. Before you hand over, go through [references/review-findings.md](references/review-findings.md).

## Where code goes

| Layer | Holds | Rule |
|---|---|---|
| `crates/agent-core` | ids, kinds, config parsing, `State` and its schema, the socket protocol, the prompt catalog, every decision (`src/decide/`), `LogEvent` | pure: no `std::fs`, `std::process`, `std::net`, no `tokio`; clock and RNG come in as arguments |
| `crates/agent-runtime` | the state store, processes, git, GitHub, agentbus calls, prompt loading, the history database and its migrations (`src/history/`), CLI adapters (`src/cli/`) | carries decisions out; depends on agent-core, never the reverse |
| `crates/agent` | the `agent` binary: `src/main.rs` (clap), `src/commands/`, the daemon (`src/daemon/`, the owner in `src/daemon/owner.rs`, rounds in `src/daemon/owner/rounds/`) | thin; logic that can be pure goes to agent-core |
| `crates/agent-web` | the dashboard binary | reads the daemon through the socket |
| `agentbus/` | Go, standard library only; errors from `agentbus/errors.json` | change only when the task asks; then also `make gate-full` |
| `prompts/` | every text a model or the human reads, as `{{variable}}` templates | never prompt text in a `.rs` file; every file is a catalog entry |

Put a decision in agent-core as a pure function with unit tests, and the effect in agent-runtime or the daemon.
A reviewer flags I/O in agent-core and a decision buried in the daemon.

## The never-rules (summary of AGENTS.md "Never")

- [ ] No existing test changed, removed, renamed, skipped or weakened (`tests.rs`, `*_tests.rs`, `crates/*/tests/**`,
      `crates/**/tests/`, `*_test.go`, fixtures and goldens included). Adding lines and new tests is fine.
- [ ] No change to `AGENTS.md`, `CLAUDE.md`, `.github/workflows/`. Suggest changes in the report or PR description.
- [ ] Never stop, restart, pause or reinstall the running installation; never edit its `AGENTS_HOME`; never run real
      model CLIs. Tests make their own temporary `AGENTS_HOME`.
- [ ] No hand edit of `agentbus/errors_gen.go` (`make generate`), of `Cargo.lock`, or of generated files.
- [ ] No new crate, Go module or system package without the human. The approved crates are listed in
      `docs/architecture.md`, "Rules of the plan".
- [ ] No secrets, real host names or e-mail addresses; test data uses `example.com` and invented names.
- [ ] No silent compatibility break of `state.json`, `history.db`, task files, the bus state, the socket protocol,
      the `agent` CLI, `agents.toml`/`secrets.toml` keys, MCP tools, log event names: old data still loads, a fixture
      of the old format and a test prove it, `README.long.md` says it.

When the task needs one of these, stop and ask the human in your questions file. A path the task must change
anyway (a test, a protected file) can be allowed beforehand by an `Allow: PATH` header of the task list
(`docs/task-list.md`); it never covers `AGENTS.md`, `CLAUDE.md` or `.github/workflows/`, lint suppressions, skips
or missing tests.

## The gate

```sh
agent gate              # inside a task worktree: the only gate the harness records
make gate               # anywhere else (your own clone): rust-static, then rust-tests
GATE_WAIT=1 make gate   # wait in line for the machine's test lock instead of being refused
make gate-full          # only when agentbus/ or tools/ changed: adds Go lints, doccheck, go test
```

- Run the gate once, on the commit you hand over (and again after each fix). While working, run single tests:
  `make test-one CRATE=agent-core TEST=<filter>` (under the test lock; a bare `cargo test` adds load beside a
  running gate) and `cargo clippy -p <crate> --all-targets --all-features --locked -- -D warnings`.
- Output: one line per step (`ok`, `FAIL`, `skip`, `busy`), an excerpt of a failure, full logs in
  `build/gate/<step>.log`. Read them with `grep -n` or `tail`, never whole. A failed `rust-static` skips `rust-tests`.
- `busy ... another tests are running now - please wait before you try again` and exit 75: nothing was checked.
  Wait and retry, or use `GATE_WAIT=1`. Never run the tests around the lock.
- `agent gate [TASK]` queues the gate in the daemon (one at a time on the machine), writes the output to
  `$AGENTS_HOME/tasks/<task>/gate-<n>.log` and the record to `$AGENTS_HOME/tasks/<task>/gate.json`. If your
  shell tool times out, the gate goes on: read `gate.json`. Only a pass on a **clean** tree counts; files a gate
  leaves must be git-ignored. Outside a task worktree with no task named, `agent gate` fails at once.
- `gate: not run again: ...` — the same commit with the same command already passed, or failed twice in a row.
  Make a new commit to be gated again.
- A gate failure outside your change (a broken tool, a flaky test): do not work around it or re-run until green;
  report it with the log line and ask.

## Tests first

The cycle is `docs/tdd.md` and TDD-1/TDD-14. In short:

1. `RED: <what>` — the new tests plus compiling stubs that return a **wrong value** (accept all, refuse all, empty).
   Never `todo!()`. The message ends with the test command and its failing lines. Only the new tests fail.
2. `GREEN: <what>` — the least code that passes. It touches no test file.
3. Refactor commits — tests unchanged and green.

- A committed test is frozen. To fix a wrong test: a commit of test files only, subject `TEST-FIX: <what was wrong>`,
  the reason in the body. The harness lists it under `## Tests changed after RED` itself; you do not edit the PR.
- Unit tests of a new module go to its own `tests.rs` (`#[cfg(test)] mod tests;`); process tests to
  `crates/*/tests/` with the fake CLIs and the fake GitHub, a temporary `AGENTS_HOME`, no sleeps, no network.
- No test possible (wording of a prompt, layout, one configuration line): put
  `Test-First: not possible — <reason>` in the commit message.
- The `commit-msg` hook of an agent's run (`agent guard-commit`) refuses, with status 86, a commit that takes lines
  out of a test a `RED:` commit froze unless it is such a `TEST-FIX:`; it also asks for a `Step: N.M` trailer when
  the task's `.agent/plan.md` has `For:` lines. Read its message and make the commit it asks for.

## Size

PR-1: plan at most **1500** changed lines outside tests, never pass **2000**; split before coding (PR-2, PR-4).
The harness writes the PR's `Size` section itself with `[repo] size_exclude` and `[repo.checks] test_paths`; its
number is the one reviewers use. Estimate yours with the PR-1 command of `prompts/agent/rust-developer.md` §16
(copied here; that file wins if they differ):

```sh
git diff -U100000 <base>...HEAD -- . ':!*Cargo.lock' ':!*.snap' \
    ':!tests/*' ':!*/tests/*' ':!*/tests.rs' ':!benches/*' ':!*/benches/*' |
awk '
  /^diff --git / { hdr = 1; test = 0; armed = 0; next }
  hdr            { if (/^@@/) hdr = 0; next }
                 { s = substr($0, 2) }
  !test && s ~ /^#\[cfg\(test\)\]/ { armed = 1; next }
  !test && armed && s != "" && s !~ /^[ #)]/ {
      if (s ~ /^(pub(\([a-z]+\))? +)?mod +[A-Za-z0-9_]+ *\{/) test = 1
      armed = 0
  }
  !test && !armed && /^[+-]/ { n++ }
  END { print n + 0 }'
```

This repository's test paths also include `*_tests.rs` and `*_test.go` (`config/rules.example.toml`); add
`':!*_tests.rs' ':!*_test.go'` for a closer estimate. A task file or the operator may set a smaller limit: it wins.

## Versions and WhatsNew

- **Per-item mode** (`publication = "per-item"`, this repository's mode): do not touch any `version =` line,
  the version lines of `Cargo.lock`, or `WhatsNew.md`. Write the release lines to `changes/next.md`:

  ```markdown
  ### Bug fixes
  - [agent] [agent-core] A lead is woken at most twice for the same message, also after a restart.

  ### Configuration
  - [agent-core] new: `[limits] wake_ups_per_message` (default `2`) — how many runs one unread message wakes.
  ```

  Headings only `### New features`, `### Bug fixes`, `### Enhancements`, `### Configuration`; each line starts
  with the tags of exactly the crates whose code changed, in the order `[agent]`, `[agent-core]`,
  `[agent-runtime]`, `[agent-web]`, `[agentbus]`. Every added, changed or removed `agents.toml`/`secrets.toml`
  key gets a `### Configuration` line (`new`/`changed`/`removed`, key with section, default, meaning). A
  change the human must act on starts with `**Action:**` after the tags.
  A branch that changes the code of **no** versioned crate (docs, prompts, tools, tests only) carries **no**
  fragment: the round is sent back with "remove the fragment". At merge the harness raises the versions, updates
  `Cargo.lock`, writes `WhatsNew.md` with the real PR number and deletes the fragment
  (`README.long.md`, "Versions and WhatsNew in the per-item mode").
- **Integration team or a PR outside a team:** raise each changed crate's version by `0.1.0` from `main`, with
  `Cargo.lock`, and add the `WhatsNew.md` entry yourself (`AGENTS.md`, "Commits and pull requests").
- Style of the lines: plain words for the human who restarts the daemon; no rule IDs, function or file names.

## Docs that change with the code

- `README.long.md` for every user-visible change: commands, flags, output lines, files, keys, MCP tools, log
  events, exit codes. `README.md` only for a major feature, a new CLI, a changed install step, a roadmap item.
- A configuration key: `config/agents.example.toml` (a test loads it) and `docs/configuration.md`; a project key
  also `config/rules.example.toml` and the list in `docs/rules-keys.md`.
- A state field: `docs/state.md`. A socket command or reply: `docs/state.md`, "Control protocol".
- A log event: `docs/log.md` row and `docs/history.schema.sql`. A new prompt: its catalog entry.

## The checks before review, and the human's question

Before reviewers see a round, the daemon checks its diff with git (`docs/architecture.md`, "Round checks before
the review"). What the team can fix comes back to the lead as reasons (`prompts/harness/checks/issue-*.md`), at
most `[review] check_passes` times. What only the human may allow — an existing test changed other than by added
lines, removed, renamed or its mode changed; a protected path changed; a frozen test edited outside a listed
`TEST-FIX:`; a test of the base gone — becomes a `[checks:v1]` questions file for the human, at once.

- The lead is told to change nothing, not to touch the questions file, and to end with `STATUS: QUESTIONS`.
- The human answers each group with `allow`, `refuse`, or `allow except <path> <path> ...` (`ok` is invalid here).
- Allowed: change nothing, end with `STATUS: DONE`; the checks run again. Refused: undo the refused change on
  the branch, `agent gate`, `STATUS: DONE`. A refused **commit** cannot be undone: change nothing for it.
- A lint suppression, a skip or test-detection code passes when the PR description names its file and the reason;
  a skip also goes under `## Skipped tests`. In a team the lead writes the description to
  `$AGENTS_HOME/tasks/<lead>/description-<item>.md` (the run prompt names the path); edits on GitHub are overwritten.

## When something fails

- Gate red on your change: fix the cause, commit, run the gate once more. Clippy: fix the code; a suppression is
  `#[expect(lint, reason = "...")]` on the smallest item, named in the PR.
- An existing test fails: your code is wrong until proven otherwise. If the task really changes the behaviour
  that test pins, ask the human; do not edit the test.
- Round sent back by the checks: read every reason, settle all of them in one pass, gate, `STATUS: DONE`.
- The task does not fit 1500 lines, or needs a dependency or a never-rule exception: stop and say so with a
  proposed split or the question, before writing code.

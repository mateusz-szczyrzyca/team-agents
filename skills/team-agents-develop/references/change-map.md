# Change map: "I want to change X" → files, tests, docs

Read this when you plan a change and need to know which files it touches. Every path is relative to the
repository root. The newest example of each kind is the best template: find it with
`git log --format='%h %s' -S'<a name>' -- <path>` and read its RED and GREEN commits.

A warning that holds for several rows: many tests match an enum **exhaustively** or count its variants. Adding a
variant (`Command`, `Reply`, `LogEvent`, a status) can need a **changed** line in an existing test, not only an
added one (example: adding `accept` changed `(0..15)` to `(0..16)` in
`crates/agent-core/tests/control_authorization.rs`). A changed line of an existing test is for the human to allow.
Plan for it: ask for an `Allow: <test path>` header in the task list, or expect a `[checks:v1]` question.

## A command of `agent` that asks the daemon (a socket command)

Template: `agent accept` (`git log --format='%h %s' -- crates/agent/src/commands/accept.rs`).

| What | Where |
|---|---|
| request and its fields | `crates/agent-core/src/protocol/request.rs` (`enum Command`, a `*Request` struct), re-export in `crates/agent-core/src/protocol.rs` |
| reply | `crates/agent-core/src/protocol/reply.rs` (`enum Reply`) |
| who may send it | `crates/agent-core/src/decide/control.rs`, `asks_own_gate`: an exhaustive match, so every new command needs an explicit decision (a run may only ask for its own gate) |
| refusal logging name | `crates/agent/src/daemon/access.rs`, `command_name` |
| dispatch | `crates/agent/src/daemon/owner.rs` (two matches on `Command`: the owner's handler and the "not answered from the state" arm); logic in a module under `crates/agent/src/daemon/owner/` |
| client side | `crates/agent/src/commands/<name>.rs` + `crates/agent/src/commands.rs`; clap args and the `Steer` enum and `execute_steer` in `crates/agent/src/main.rs` |
| tests | `crates/agent-core/tests/protocol_<name>.rs` (wire form), `crates/agent/src/tests/steer_commands.rs` (command line), daemon tests under `crates/agent/src/daemon/owner/rounds/tests/` (rig: `rig.rs`), authorization in `crates/agent-core/tests/control_authorization.rs` |
| docs | `docs/state.md` "Control protocol" → "Requests" table; `README.long.md` "Usage" and the commands table; `changes/next.md` |

A change of a message that older peers cannot read raises the protocol version: add a negotiated
`*_PROTOCOL_VERSION` constant in `crates/agent-core/src/protocol.rs`, keep older versions readable, and test with the
recorded frames `crates/agent-core/tests/fixtures/protocol-v*-requests.jsonl` / `-frames.jsonl`.

## A command of `agent` that does not ask the daemon

Examples: `agent log`, `agent checkpoints`, `agent debug` (they read `history.db` directly). In
`crates/agent/src/main.rs` add a name constant and an `*_ABOUT` text, a `.subcommand(...)` in `fn command()`
(`.hide(true)` for a command only the harness calls), a variant of `enum Invocation` and a branch in
`parse_invocation`. Do not add a variant to `enum Command` of `main.rs`: the command-line tests match it exhaustively
(see the comment above `enum Parsed`). Tests: `crates/agent/src/tests/<name>_command.rs`, process tests in
`crates/agent/tests/`. Docs: `README.long.md` "Usage".

## A field of the state (`state.json`)

- Types: `crates/agent-core/src/state.rs` and `crates/agent-core/src/state/<area>.rs`. Reading is strict
  (`deny_unknown_fields`, a private serde mirror type), so an old file must still be accepted.
- An **optional** field old files lack: `#[serde(default, skip_serializing_if = ...)]`, no schema change. Add a
  fixture of the old format, `crates/agent-core/tests/fixtures/state-before-<feature>.json`, and a test that loads
  it and writes it back byte for byte (example: `a_state_without_acceptance_loads_and_saves_byte_for_byte` in
  `crates/agent-core/src/state/tests.rs`).
- A change old files do not satisfy (a required field, a renamed field, a stricter check of an old value): raise
  `SCHEMA_VERSION` in `crates/agent-core/src/state.rs` (and the versions listed in its `UnsupportedSchema` message),
  add the migration to `crates/agent-core/src/state/migrate.rs`, a fixture of the old version, tests of both.
- Docs: `docs/state.md` ("Reading and its rules" names the written version; "What it holds" the fields).
  Other files of a task (`checks.json`, `gate.json`, request workspaces) are in `docs/state.md` too, with the same
  rule: old files still load.

## A log event

1. A variant of `LogEvent` in `crates/agent-core/src/log.rs` (comment, level in `level`, and `level_for` if the
   level depends on fields); its row in `crates/agent-core/src/log/tests.rs` (an added line).
2. A history migration: `crates/agent-runtime/src/history/NNN-<name>-event.sql` (next number, rebuilds
   `daemon_logs` with the event in its `CHECK` list; copy the last one) and its `Migration { version, sql }` entry in
   `crates/agent-runtime/src/history/schema.rs`.
3. `docs/history.schema.sql` (the event lists) and the row in `docs/log.md`, "Events": level, meaning, fields,
   "Stored in daemon history from schema NNN".
4. Event names are an interface (dashboards, alerts): never rename one.

## A table or column of the history (`history.db`)

A new `crates/agent-runtime/src/history/NNN-*.sql` migration and its `schema.rs` entry; shipped migrations are never
edited. Test the upgrade from a dump of the old schema: `crates/agent-runtime/tests/fixtures/history-before-<x>.sql`
loaded by a `crates/agent-runtime/tests/history_<x>_upgrade.rs`. Docs: `docs/history.md` "Tables",
`docs/history.schema.sql`.

## A prompt text

Never write model- or human-facing text in a `.rs` file. Add the file and its catalog entry (path, `Audience`,
variables); the catalog test of that directory fails until both exist and match.

| Directory | Catalog | Catalog test (`crates/agent-core/tests/`) |
|---|---|---|
| `prompts/*.md`, `prompts/agent/`, `prompts/worker-agent/`, `prompts/investigator/` | `PromptId`, `crates/agent-core/src/prompt.rs` | `prompt_catalog.rs` |
| `prompts/harness/run/` | `HarnessPrompt`, `src/prompt/harness.rs` | `harness_prompt_catalog.rs` |
| `prompts/harness/team/` | `TeamPrompt`, `src/prompt/team.rs` | `harness_team_prompts.rs` |
| `prompts/harness/checks/` | `ChecksPrompt`, `src/prompt/checks.rs` | `harness_checks_prompts.rs` |
| `prompts/harness/pr/`, `prompts/harness/review/` | `AutopilotPrompt`, `src/prompt/autopilot.rs` | `harness_autopilot_prompts.rs` |
| `prompts/harness/questions/` | `QuestionsPrompt`, `src/prompt/questions.rs` | `harness_questions_prompts.rs` |
| `prompts/harness/guard/` | `GuardPrompt`, `src/prompt/guard.rs` | `guard_prompt_catalog.rs` |

The runtime loads them through `crates/agent-runtime/src/*prompts.rs`. A changed wording may break a golden test
(`*_matches_golden`, goldens in `crates/*/tests/fixtures/` and `crates/agent/tests/golden/`): a golden is an
existing test file, so changing it needs the human or an `Allow:` line. Keep the texts of one audience
consistent (`AGENTS.md`, "Prompts"). A prompt-only change usually has `Test-First: not possible — <reason>`.

## A configuration key

- Parsing: a `Raw*` struct and its checked type, in `crates/agent-core/src/config.rs` (`RawConfig`) or a section
  module `crates/agent-core/src/config/<section>.rs` with its `tests.rs` (example: `[control] require_token`,
  `crates/agent-core/src/config/control.rs`). Parsing is strict: an unknown key is an error, so a human's file with
  the new key fails on an older daemon; say so in `README.long.md`.
- `agents.toml` only, or also the rules file? A project key may also be set in `$AGENTS_HOME/rules/<repo>.toml`:
  add it to `SECTION_RULES` in `crates/agent-core/src/config/rules.rs` (tests in `config/rules/tests.rs`) and to
  `config/rules.example.toml`. A machine-wide key (accounts, binaries, sandbox, ...) stays in `agents.toml`.
  `docs/configuration.md`, "Project rules", explains the overlay and the "set in two places" refusal.
- Always: `config/agents.example.toml` (loaded by `crates/agent-core/tests/config.rs` and others),
  `docs/configuration.md` (the table of its section), `docs/rules-keys.md` (which file, where read), a
  `### Configuration` line in `changes/next.md`.

## A decision, a check before review, a CLI adapter, the dashboard

- A decision: a pure function under `crates/agent-core/src/decide/` with its unit tests; the daemon calls it.
- A rule of the checks before review: `crates/agent-core/src/decide/checks.rs` (and `checks/`), the reason text
  `prompts/harness/checks/issue-<name>.md` with a `ChecksPrompt` entry; docs in `docs/architecture.md`, "Round
  checks before the review".
- A model CLI's output: `crates/agent-runtime/src/cli/<cli>.rs`; recorded outputs in
  `crates/agent-runtime/tests/fixtures/cli/<cli>/` (provenance in its `README.md`). Add a new recording; do not
  change an existing one.
- The dashboard: `crates/agent-web/src/<page>.rs` and `<page>/`, tests in `crates/agent-web/tests/`.

## `agentbus` (Go)

Only when the task asks. Follow `AGENTS.md` "Go" and "Adding an MCP tool (checklist)": causes in
`agentbus/errors.json` then `make generate`; the daemon parses subcommand output and exit codes, so keep them;
`agentbus/testdata/state-legacy.json` must keep loading. Run `make gate-full`, not only `make gate`.

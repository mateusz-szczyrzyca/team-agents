# Checklist before the review

A worker runs this list on a round's diff before the review. For each check, list every place that misses it as
one line: the check's number, `file:line`, and what is missing. Flag only what the diff shows; do not judge the
design or the tests.

1. A new or changed key of `agents.toml` (a field of a `Raw*` struct in `crates/agent-core/src/config.rs` or
   `crates/agent-core/src/config/`) is also in `config/agents.example.toml` and `docs/configuration.md`, and has a
   line under `### Configuration` in `changes/next.md`.
2. A new variant of `LogEvent` (`crates/agent-core/src/log.rs`) has its row in `docs/log.md`, its name in a new
   migration under `crates/agent-runtime/src/history/` and in `docs/history.schema.sql`.
3. A new or changed command, flag, output line, file of `AGENTS_HOME` or configuration key comes with a change of
   `README.long.md` in the same diff.
4. A new file under `prompts/` is named in `crates/agent-core/src/prompt.rs` or `crates/agent-core/src/prompt/`.
5. `changes/next.md` is changed; its headings are only `### New features`, `### Bug fixes`, `### Enhancements`
   and `### Configuration` (the last); every line starts with the tags of the crates whose code the diff changes,
   in the order `[agent]`, `[agent-core]`, `[agent-runtime]`, `[agent-web]`, `[agentbus]`.
6. No `version =` line of a `Cargo.toml`, no version line of `Cargo.lock` and no line of `WhatsNew.md` changes.
7. No added line outside the tests holds `todo!(`, `unimplemented!(`, `dbg!(`, `println!(`, `eprintln!(` or
   `#[allow(`.
8. A changed or removed line of an existing test file (`tests.rs`, `crates/*/tests/`, `*_test.go`) is listed, so
   that the lead can name it in the PR.

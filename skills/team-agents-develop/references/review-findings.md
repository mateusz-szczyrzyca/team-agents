# Common findings: what sends a round back

Read this before you hand over a round, and when the harness or a reviewer sent one back. Three judges, in order:
the gate, the checks before review (the daemon, by git, no model), and the reviewers. Sources:
`docs/review-checklist.md` (the worker's pre-review checklist), `prompts/harness/checks/issue-*.md` (every reason
the checks give), `prompts/investigator/code-review.md` §4 (severities by rule ID).

## The checks before review (by the daemon)

| Finding | Reason text | Who settles it |
|---|---|---|
| an existing test file loses or changes lines, is deleted, renamed, or its mode changes | `issue-test-edited`, `-deleted`, `-renamed`, `-mode`, `-binary` | the human |
| a test the merge base had is gone (the test census) | `issue-removed-test` | the human |
| a protected path changed (in the example rules: `.github/`, `AGENTS.md`, `CLAUDE.md`, `Makefile`, `tools/gate.sh`, `tools/test-lock.sh`, `Cargo.toml` at any depth, `clippy.toml`, `rustfmt.toml`, `rust-toolchain.toml`) | `issue-protected` | the human |
| a test a `RED:` commit froze loses lines in a later commit that is not a test-only `TEST-FIX:` | `issue-red-edited` | the human (the commit stays) |
| production code changed, no line added to any test file, no `Test-First: not possible — ...` line | `issue-no-tests` | team or human |
| production code committed before the `RED:` commit of its test | `issue-code-before-red` | team |
| an added line skips a test, suppresses a lint (`#[allow(...)]` and `#[expect(...)]` alike), checks `cfg!(test)`, hides a test module behind another `cfg`, or exits the process in a test, and the PR description does not name the file with a reason | `issue-skips-test`, `-suppresses-lint`, `-checks-under-test`, `-hides-tests`, `-exits-the-process` | team |
| a build script added or changed | `issue-build-script` | team |
| per-item: fragment missing, invalid, wrong tags, present without crate code change; a version line, `Cargo.lock` version or `WhatsNew.md` touched | `issue-release-*` | team |
| integration: version not raised, or raised with only tests changed | `issue-version-*` | team |

A file under a test path (`**/tests/`, `**/tests.rs`, `*_tests.rs`, `*_test.go` in the example rules) is a test
even if it is also under a code path. A `#[cfg(test)] mod tests { }` inside a source file is not a test file for
these checks (the size count leaves it out, but lines added there do not satisfy `issue-no-tests`), so put new unit
tests in `tests.rs`.

## The worker's checklist (`docs/review-checklist.md`)

A worker runs it on the diff before review. The same misses are the most common doc findings:

1. A new or changed `agents.toml` key missing from `config/agents.example.toml`, `docs/configuration.md`, or the
   `### Configuration` part of `changes/next.md`.
2. A new `LogEvent` without its `docs/log.md` row, its history migration, or `docs/history.schema.sql`.
3. A new command, flag, output line, `AGENTS_HOME` file or key without a `README.long.md` change.
4. A new file under `prompts/` that no catalog names.
5. `changes/next.md` with a wrong heading or tags out of order.
6. A changed `version =` line, `Cargo.lock` version line or `WhatsNew.md` line (per-item).
7. `todo!(`, `unimplemented!(`, `dbg!(`, `println!(`, `eprintln!(` or `#[allow(` in added non-test lines.
8. A changed or removed line of an existing test file.

## Reviewers (rule IDs from the developer rules)

The usual `[BLOCKER]`s: a red gate; a RED commit that does not build or whose test passes against its stub; an
existing test changed without the human; more than 2000 lines outside tests.
The usual `[MAJOR]`s, by what to search the added lines for before you hand over:

| Search the added lines for | Rule |
|---|---|
| `unwrap(`, `expect(`, `panic!`, `[i]` indexing, ` as ` casts in production code | ERR-3, TYP-8, TYP-9 |
| `let _ =`, `.ok()`, `unwrap_or`, `if let Ok(`, `Err(_)`, `map_err(\|_\|` that drop an error | ERR-1, ERR-2 |
| `_ =>` on an enum of this workspace | TYP-6 |
| `bool` parameters, strings for states or kinds | TYP-4 |
| assertions on `Display`/`Debug` text, bare `assert!(r.is_err())` | TDD-7 |
| `sleep`, wall clock, fixed ports, shared statics in tests | TDD-8 |
| a test edited after its RED commit without a listed `TEST-FIX:` | TDD-14 |
| a `pub` item, const, field or variant without a doc comment; `pub fn` returning `Result` without `# Errors` | DOC-1, DOC-2, ERR-13 |
| `pub` where `pub(crate)` would do | API-3 |
| reformatted untouched code, drive-by fixes, features nobody asked for | PR-7 |
| mechanical and behavioural changes in one PR | PR-4 |
| a new dependency, a changed toolchain, edition or lint configuration | DEP-1, DEP-3, LINT-4 (needs the human) |

The developer rules' §2 step 6 has the full search list; run it on `git diff <base>...HEAD` yourself.

## The PR description

In a team the harness writes the PR description: its header, `Size`, `Gate`, `## Tests changed after RED` (from
your `TEST-FIX:` commit messages) and `## Allowed beforehand`. Your part is the lead's file
`tasks/<lead>/description-<item>.md` under `$AGENTS_HOME` (the run prompt names it): what and why, how it was
tested, compatibility notes (rule 9), every lint suppression with its file and reason, `## Skipped tests` with
reasons, and deviations from the developer rules. A statement that is not true is a PR-9 finding.

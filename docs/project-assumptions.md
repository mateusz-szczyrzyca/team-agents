# What the harness assumes about a project

Base commit: `94fbf0a52216acbdaefd345dcc875a69e2764fb3` (main, agent 0.195.0 era, after PR #482). Every `file:line` below
was read at this commit. Item 1.1 (`docs/guardrails.md`) is not merged at this base, so guardrails are named by
`file:line`, not by `G-` ID.

This document lists what in the harness is wrong or blocking for a project that is not this repository. It states facts
with evidence. It proposes nothing.

## The two example projects

- **(T)** A TypeScript front end in git. It uses npm, has its own unit and end-to-end test suites and ESLint.
- **(D)** A set of documents in git: Markdown or LaTeX sources and the PDFs built from them. They are checked by their
  size, by text they must or must not contain and by a structure linter. The project has no tests and no code. Its author
  does not know Rust.

Both go through rounds, the gate, a pull request and reviews as this repository does.

## Words used in the last two columns

- `fine`: it works as it is, or it never fires for this project.
- `wrong`: it runs, and what it says or counts is wrong for this project.
- `blocks`: a round or a task cannot go on, or is sent back without end, until the human acts.

## The table

| ID | What | Where | Assumes | For (T) | For (D) |
|---|---|---|---|---|---|
| A-01 | The rules prompt of a developer role (solo, coordinator, member, worker) is `agent/rust-developer.md` | `crates/agent-runtime/src/run/compose/mod.rs:343-356`, used at `:192`; `prompts/agent/rust-developer.md:1` | Every developer writes Rust | wrong: the TypeScript developer is told to use `thiserror`, ban `unwrap`, run `cargo clippy`, and cites rule IDs that do not exist for TypeScript | wrong: the author's agents get 468 lines of Rust rules, almost none of which apply to documents |
| A-02 | The rules prompt of a reviewer is `investigator/code-review.md`, "Rust code review rules" | `crates/agent-runtime/src/run/compose/mod.rs:345`; `prompts/investigator/code-review.md:1,3` | Every pull request is Rust and is judged by the Rust rule IDs | wrong: a reviewer checks a TypeScript pull request against `ERR-3`, `TYP-*` and `cargo clippy`, and its sweep command filters `'*.rs'` (`:25`, `:51`) | wrong: a reviewer of a document change has no rule that fits and still reports against Rust rule IDs |
| A-03 | The review report format starts with a gate line `fmt, clippy, test, doc` and quotes `cargo test` as the check of a finding | `prompts/investigator/code-review.md:72-74,289-297` | The gate has four Rust steps | wrong: the report names steps that the gate of a TypeScript project does not have | wrong: the report names steps (clippy, test, doc) that a document project does not have |
| A-04 | A worker, an investigator and a worker-tier developer get the same Rust rules, in their own copies | `crates/agent-runtime/src/run/compose/mod.rs:347-355`; `prompts/investigator/rust-developer.md:1`; `prompts/worker-agent/rust-developer.md:1` | Every delegated step is Rust | wrong: same as A-01 | wrong: same as A-01 |
| A-05 | The rules name the repository's own documents as the place where project specifics override them: `AGENTS.md`, `CONTRIBUTING.md`, CI configuration | `prompts/agent/rust-developer.md:7`; `prompts/investigator/code-review.md:19` | The project has an `AGENTS.md` that relaxes the Rust rules explicitly | fine: an `AGENTS.md` of the project can say which rules do not apply, but the Rust rules are still given first | wrong: the project has no `AGENTS.md`, so nothing relaxes any rule, and the reviewer is told to read a file that is not there |
| A-06 | When the repository defines no gate, the rules give the Rust gate: `cargo fmt`, `cargo clippy`, `cargo test`, `cargo doc` | `prompts/agent/rust-developer.md:44-53`; same lines in `prompts/worker-agent/rust-developer.md:47-50` | The gate is cargo | wrong: an agent that finds no gate text in the project is told to run cargo commands | wrong: same, and the project has nothing for cargo to run |
| A-07 | The rules tell the PR size limit: at most 1500 lines, never 2000, tests not counted, with an `awk` command that excludes `Cargo.lock`, `*.snap`, `tests/`, `tests.rs`, `benches/` and a trailing `#[cfg(test)] mod` block | `prompts/agent/rust-developer.md:18,336-354,405` | Size is measured in changed lines, and tests live in the places Rust puts them | wrong: the command counts `package-lock.json`, `*.test.ts`, `*.spec.ts`, `e2e/` and `__snapshots__` only by the `*.snap` rule | wrong: a limit of changed lines says nothing about a document project whose size is in bytes, pages or words |
| A-08 | The size the harness counts for a pull request excludes `*Cargo.lock`, `*.snap`, `tests/*`, `tests.rs`, `*/tests/*`, `*/tests.rs`, `benches/*`, `*/benches/*` | `crates/agent-runtime/src/git/size.rs:25-32` | Test code is in `tests/` or `tests.rs`, the lock file is `Cargo.lock` | wrong: `package-lock.json`, `*.test.ts`, `*.spec.ts`, `__tests__/`, `e2e/` and `cypress/` are counted as production lines; `__snapshots__/*.snap` is excluded | wrong: nothing here is a test; the whole text of Markdown and LaTeX sources counts |
| A-09 | A change of a binary file counts no line: the diff of a binary file has no `@@` hunk, and every line before the first hunk is skipped | `crates/agent-runtime/src/git/size.rs:44-52` | Size is in text lines | fine: images and fonts add no lines | wrong: a change of PDFs only has the size 0, whatever their size in bytes or pages (read in the code, and seen with `git diff -U100000` of a changed `.pdf`: one `Binary files differ` line, no `+` or `-` line) |
| A-10 | A block `#[cfg(test)] mod x {` that ends a file is left out of the count | `crates/agent-runtime/src/git/size.rs:55-66` | Unit tests are inline modules of a Rust file | fine: it matches no line of a TypeScript file, so tests written next to code count | fine: it matches nothing |
| A-11 | The harness writes the size into the description of every pull request: "N changed lines outside tests (PR-1)" | `prompts/harness/pr/size.md:3`; measured at `crates/agent/src/daemon/owner/rounds/publish.rs:1168` | The number is the PR-1 count of A-08 | wrong: the number includes the tests of the project (see A-08) | wrong: the number is 0 for a PDF-only change (see A-09) |
| A-12 | The split limit is counted in lines: `[split] part_limit` is 1500, and the split prompt tells the investigator `estimate.unit: "lines"` and "at most N lines outside tests", whatever `[split] unit` says | `crates/agent-core/src/config/split.rs:8-15`; `crates/agent-core/src/decide/split/approval.rs:125-130`; `prompts/harness/run/role-investigation-split.md:14-16`; `config/agents.example.toml:208-209` | Parts are measured in lines of code | fine: lines are a usable unit; `part_limit` can be set | wrong: `unit` may be set to `pages`, but the split prompt still asks for `"lines"` and the limit text says "lines outside tests", and nothing measures pages |
| A-13 | The words `RED:`, `TEST-FIX:` and `Test-First: not possible` are read from commit subjects and bodies; the heading `## Tests changed after RED` is read from the description | `crates/agent-core/src/decide/checks.rs:42-51,564-567` | The project works test first | fine: a TypeScript project with unit suites can write them | fine: never fire, because no commit has a `RED:` subject (the prompts that ask for them are in A-17, A-18) |
| A-14 | The markers of a weakened test, added to an allowed test file: `#[ignore`, `#[cfg(`, `return;`, `return Ok(())`, `should_panic` | `crates/agent-core/src/decide/checks.rs:100-116` | Test files are Rust | wrong: none of them is a TypeScript marker; an added `it.skip(` does not stop an allowance for an existing test file from holding | fine: there are no test files |
| A-15 | The table of markers by file extension: skip, lint suppression and "asks whether it runs under test", for `go`, `rs`, `sh`, `bash`, `bats`, `py`, `js`, `jsx`, `ts`, `tsx`, `mjs`, `cjs`; the added lines of every other extension are not read | `crates/agent-core/src/decide/checks/markers.rs:48-193,195` | The project's files have one of these extensions | fine: `it.skip(`, `xit(`, `@ts-ignore`, `eslint-disable`, `NODE_ENV === 'test'` are in the table (`:100`, `:149`, `:188`); Playwright's `test.fixme(` and `.only(` are not | wrong: `.md`, `.tex`, `.yml` and `.json` are not scanned, so a line that switches off the structure linter is never seen |
| A-16 | A round that changes production code and adds no line to a test file is sent back as `NoTests`; production code is a path of `code_paths` that is not a test | `crates/agent-core/src/decide/checks.rs:579-597`; `prompts/harness/checks/issue-no-tests.md:1` | The project has production code and tests | fine: `code_paths = ["src/"]` and `test_paths` for the suites make the rule work as here | blocks if the sources are listed in `code_paths`: every round changes them and adds no test, so it is sent back `check_passes` times and then asked to the human; fine if `code_paths` is empty, and then the rule never fires |
| A-17 | The three role prompts carry the paragraph on frozen tests: "A test is frozen once its `RED:` commit exists … a `TEST-FIX:` commit" | `prompts/harness/run/role-solo.md:30`; `prompts/harness/run/role-member.md:28`; `prompts/harness/run/role-coordinator.md:32` | The project has tests | fine: the paragraph is true for it | wrong: the author is told about tests that do not exist |
| A-18 | Texts that ask for a test-first commit and mention Rust debugging: "a new test that fails goes in as its `RED:` commit", "Never commit debug output (`eprintln!`, `dbg!`)" | `prompts/harness/team/commit-remind.md:1`; `prompts/harness/team/context-remind.md:1`; `prompts/harness/run/commit-refused.md:1,7`; `prompts/harness/run/commit-refused-mixed.md:1`; `prompts/harness/run/commit-refused-whole.md:1` | The project has tests and is written in Rust | wrong: `eprintln!` and `dbg!` are not TypeScript (`console.log` is) | wrong: the reminder tells a document author to commit failing tests |
| A-19 | The texts of the check issues talk about tests, skips, lint suppression, production code and "the code runs under test" | `prompts/harness/checks/issue-skips-test.md:1`; `prompts/harness/checks/issue-suppresses-lint.md:1`; `prompts/harness/checks/issue-checks-under-test.md:1`; `prompts/harness/checks/issue-test-binary.md:1`; `prompts/harness/checks/issue-test-mode.md:1` | The project has tests and production code | fine: the texts fit | wrong: a document project that lists its text sources as code gets texts about tests it does not have |
| A-20 | The check lists of a repository: `test_paths`, `code_paths`, `protected_paths`; without the table `[repos.NAME.checks]` a round goes straight to review | `crates/agent-core/src/config.rs:338,444-452`; `config/agents.example.toml:405-422` | The human lists the paths of the project | fine: list `**/*.test.ts`, `e2e/`, `src/`, `.eslintrc*`, `package.json` | fine: leave the table out (a round then goes straight to review with no check), or give it with empty `test_paths` and `code_paths` and the linter's configuration under `protected_paths`; the marker rule still reads the added lines of every file with a known extension (`crates/agent-core/src/decide/checks.rs:647-690`) |
| A-21 | A task may not allow a change of `AGENTS.md`, `CLAUDE.md` or `.github/workflows/`: an `Allow:` pattern that could match one is refused; the three names are fixed and are not the `protected_paths` of the repository | `crates/agent-core/src/task_allowance.rs:16`; `crates/agent-core/src/repo_path.rs:266-274` | The rules of the project are in these three places | fine: GitHub workflows and `AGENTS.md` are common | wrong: if the rules of the project are in other files, the refusal does not cover them |
| A-22 | The role prompts say that the human is asked directly only for leave to change an existing test, `AGENTS.md`, `CLAUDE.md`, `.github/workflows/` or to add a dependency | `prompts/harness/run/role-solo.md:14-15`; `prompts/harness/run/role-member.md:12-13`; `prompts/harness/run/role-coordinator.md:16-17` | These files and "a dependency" are what needs the human | fine: they fit | wrong: the author has none of these files; what needs the human for a PDF set (a size limit, a text rule) is not named |
| A-23 | The crate version rule: a round that changes the code of a versioned directory raises the `version` of its `Cargo.toml` by one minor; the file name is fixed and the line read is `version = "X.Y.Z"` in `[package]`. It is off while `versioned_dirs` is empty | `crates/agent-core/src/decide/checks/versions.rs:15,56`; `crates/agent-core/src/config.rs:342-344`; `config/agents.example.toml:412-417` | Versions are in `Cargo.toml` | wrong: the version of `package.json` is not read, so the rule cannot be used for npm; it is off by default | fine: off by default |
| A-24 | The texts of the version issues name `{{dir}}/Cargo.toml` and "the lock file" | `prompts/harness/checks/issue-version-not-raised.md:1`; `prompts/harness/checks/issue-version-raised-without-change.md:1` | A versioned directory is a Cargo crate | wrong: only if the rule is on, and then it can never be satisfied for npm (see A-23) | fine: the rule is off |
| A-25 | The merge-conflict prompt: "raising by `0.1.0` the version of each crate", "updating `Cargo.lock`", "the entry at the top of `WhatsNew.md`" | `prompts/harness/pr/merge-conflict.md:9-12` | The rules of the repository ask for crate versions, a lock file and `WhatsNew.md` | wrong: the example names crates and `Cargo.lock`; the lock file of the project is `package-lock.json` | wrong: the example names files that the project does not have |
| A-26 | The review prompts show a finding as `[MAJOR] ERR-3 <path>:<line> — problem → fix` and ask for a rule ID after the severity | `prompts/harness/review/request.md:22,30`; `prompts/harness/review/verification.md:24`; `prompts/harness/review/findings-invalid.md:8` | The reviewer has a catalogue of rule IDs (the Rust rules) | wrong: the catalogue is the Rust one (A-02) | wrong: there is no catalogue of rule IDs for documents |
| A-27 | The review gate text: "Do not run the gate. Run single tests when a finding needs them" | `prompts/harness/review/gate.md:8` | There are tests to run | fine | wrong: there are no tests to run; the reviewer cannot re-check a finding about a PDF this way |
| A-28 | The description asked from the lead: "tests and their results, deviations, out of scope, skipped tests and lint suppressions with their paths and reasons"; a marker in a file is excused only if the description names the file | `prompts/harness/pr/lead-description.md:4-5` | The change has tests, skips and lint suppressions | fine | wrong: the author is asked for sections that have nothing to say |
| A-29 | The gate command is one program with arguments, never a shell line, run in the worktree with a time limit; the example is `["make", "gate"]` | `crates/agent-core/src/config.rs:330-336`; `config/agents.example.toml:393-399` | One command checks the project | fine: `["npm", "run", "gate"]` runs lint, unit and e2e | wrong: size, text and structure checks of a document project have to be one command; its verdict is the only one the harness sees |
| A-30 | The gate always gets `TEST_LOCK_WAIT=1`, and an exit code 75 is read as "the machine's test lock was busy": it ran no check and does not count as a failed gate | `crates/agent/src/daemon/gate.rs:44-46,138,274-276,635-640` | The project's gate script is `tools/test-lock.sh` of this repository | fine: the variable is ignored when no script reads it; a gate that exits 75 for another reason is not counted as failed | fine: same |
| A-31 | Every agent run and every gate gets `CARGO_INCREMENTAL` (`0` unless `[build] incremental` is true) | `crates/agent-runtime/src/run/launch.rs:205-206`; `crates/agent/src/daemon/gate.rs:635-640`; `crates/agent/src/daemon/owner/plan.rs:1058-1059`; `crates/agent-core/src/config.rs:76-82` | Builds are cargo builds | fine: the variable does nothing; `[build]` means nothing for npm | fine: same |
| A-32 | Plan checks that run `agent gate` or `make gate` are refused; the list is `[plan] check_refuse` | `crates/agent-core/src/config.rs:859-861`; `config/agents.example.toml:183` | The gate of the project is started as `make gate` | wrong: a step check `npm run gate` is not refused unless the human adds it | wrong: the gate script of the project is not refused unless the human adds it |
| A-33 | When the disk runs short, the daemon removes the `target/` directory of a worktree and nothing else of a build | `crates/agent-runtime/src/disk.rs:271-280,312`; `crates/agent/src/daemon/owner/disk.rs:136-142` | The build output is `target/` | wrong: `node_modules/` and `dist/` are not removed, so the disk stays short | wrong: a build directory of LaTeX or PDFs is not removed |
| A-34 | The example of a plan with a step check uses `make check-examples` and `docs/guide.md` | `prompts/harness/run/plan.md:19-27` | Checks are make targets | fine: only an example of the form | fine: only an example of the form |

## Files under `prompts/` that name Rust, cargo, crates or `tests.rs`

K2 lists them with `grep -rlE -i "rust|cargo|crates?|tests\.rs|clippy|rustfmt" prompts/`. The result is eleven files:

| File | Row |
|---|---|
| `prompts/agent/rust-developer.md` | A-01, A-05, A-06, A-07 |
| `prompts/investigator/rust-developer.md` | A-04 |
| `prompts/worker-agent/rust-developer.md` | A-04, A-06 |
| `prompts/investigator/code-review.md` | A-02, A-03, A-05 |
| `prompts/harness/pr/merge-conflict.md` | A-25 |
| `prompts/harness/checks/issue-version-not-raised.md` | A-24 |
| `prompts/harness/checks/issue-version-raised-without-change.md` | A-24 |
| `prompts/harness/review/request.md` | A-26 |
| `prompts/harness/review/verification.md` | A-26 |
| `prompts/harness/review/findings-invalid.md` | A-26 |
| `prompts/harness/run/briefing.md` | none: the line (`:104`) holds the word "Trust", not Rust |

## What (D) needs that the harness has no place for

One line per rule the author of a PDF project would want to enforce. The closest guardrail or check of today is named
by `file:line`.

- **A size limit per file** (bytes of a PDF or of a source). The closest is the PR size of A-08, which counts lines of
  text and skips binary files (`crates/agent-runtime/src/git/size.rs:25-32,44-52`), and `[split] part_limit`, which
  compares the estimates of a coordinator's proposal and measures nothing (`crates/agent-core/src/decide/split/approval.rs:125-130`).
- **Text that must appear, or must not appear, in a file.** The closest is the table of markers: fixed texts per file
  extension in the added lines, for skips, lint suppressions and "runs under test" (`crates/agent-core/src/decide/checks/markers.rs:64-193`).
  The table is built in, has no extension for `.md` or `.tex` and no marker for a required text.
- **The verdict of a structure linter.** The closest is the gate command of the repository: one program, its exit code
  and its log are the verdict (`crates/agent-core/src/config.rs:330-336`, `crates/agent/src/daemon/gate.rs:274-276`).
- **A page count.** There is none. The closest is `[split] unit`, which may be set to `pages`; estimates in that unit are
  compared with `part_limit`, and nothing counts pages (`config/agents.example.toml:208-209`,
  `crates/agent-core/src/decide/split/approval.rs:125-130`).
- **A change of a PDF is a change.** The closest is the check that production code has a test (A-16), which asks for a
  test file; there is no check that a source change comes with a rebuilt PDF, or the other way round (`crates/agent-core/src/decide/checks.rs:579-597`).

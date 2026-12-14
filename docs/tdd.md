# Test first — how agents (and people) change code here

Every change of behaviour starts with a test that fails for the right reason. That gives two things: the reviewer
reads the tests as the specification before the code, and the history shows that each test really guarded the
behaviour it claims to guard (it failed before the code existed).

The worked example is the round size counter, `agentbus/roundsize.go` and `agentbus/roundsize_test.go`. Read its
history in order — `git log --reverse --format='%h %s%n%b' -- agentbus/roundsize*.go`:

| Commit | What it shows |
|---|---|
| *Round size counter: tests first (red)* | the specification as tests; signatures with zero-value bodies; the failing run in the message |
| *…: the simplest code that passes (green)* | just enough code; the passing run in the message |
| *…: name the pattern kinds (refactor)* | better code (a typed enum instead of string checks), the test file untouched |
| *Round size of a repository: tests first (red)* | the second cycle, for the thin layer that runs git — including a bug found while thinking about the code (a base starting with `-`), written as a test first |
| *Round size of a repository and agentbus round-size (green)* | the implementation |

## The cycle

1. **RED.** Write the test. Run it; it must fail on an assertion about the behaviour. Commit the test (with whatever
   bare signatures it needs) on its own. The commit message ends with the failing run:

   ```
   RED: go test -run 'Numstat|CountRound' ./agentbus
   --- FAIL: TestCountRound (0.00s)
       roundsize_test.go:142: countRound: got {…} want {…}
   ```

2. **GREEN.** The simplest code that makes the test pass — no more. Commit it; the message ends with
   `GREEN: <command>` and the passing lines.
3. **REFACTOR.** Improve names, types, structure. The tests do not change (check:
   `git diff --stat -- '*_test.go'` is empty) and still pass.

The RED commit is the one commit allowed to fail — only on its new tests; everything else builds.

## In Go

- **Signature first, zero-value body.** `func countRound(...) RoundSize { return RoundSize{} }` compiles, so the test
  fails on an assertion. A compile error proves nothing about the behaviour, and `panic("TODO")` aborts the whole
  test binary instead of failing one test.
- **One rule per test, stated in its name and comment** (`// Rule: excluded and binary files are listed, not
  counted.`). Table-driven cases for the variations of that rule.
- **Errors by their cause, never by their message:**

  ```go
  var e *CmdRoundSizeError
  if !errors.As(err.asError(), &e) || e.Cause != CmdRoundSizeBadNumstat { … }
  ```

  The cause enum and the error type come from `errors.json` (`make generate`); add the cause in the RED commit, so
  the test compiles.
- **A pure core, a thin shell.** The counter is a function of git's output (bytes in, a value out) and is tested
  without git. Only the thin layer runs git — once, in a temporary repository, isolated from the user's
  configuration (`GIT_CONFIG_GLOBAL=/dev/null`, `commit.gpgsign=false`): a signing key or a hook on the machine must
  not decide whether a test passes.
- **Fakes at process boundaries.** Calls of external programs go through a seam the tests replace (a fake CLI, a
  fake GitHub server on loopback), so no test can run the real installation by accident.
- **Never the real `~/agents`.** `t.TempDir()`, `newBus(t)`, `httptest` servers on loopback.
- **A bug you notice becomes a test first** — then the fix.
- **Concurrency:** run `go test -race`.

## In Rust (`crates/`)

The developer rules each role is given say it in full (TDD-1 to TDD-14). What differs from Go:

- **The stub returns a wrong value** — accept everything, refuse everything, an empty collection — never `todo!()`:
  a panic in the stub fails the test for the wrong reason. A new test that passes against the stub has not been red.
- **The commit subjects start with `RED:` and `GREEN:`.** A GREEN commit does not touch the tests.
- **A test is frozen once its RED commit exists** (TDD-14). Later commits add tests; they do not edit, remove,
  `#[ignore]` or loosen one. A test that was itself wrong is corrected by a commit of its own that touches tests
  only — `TEST-FIX: <what was wrong>` — listed in the PR under `## Tests changed after RED`. Check it:
  `git diff <red> HEAD -- <its test files>` shows added lines only, or the lines of a listed `TEST-FIX`.
- **Every change to a test after its `RED:` commit is a `TEST-FIX:` commit of its own** — also formatting, a refactor, a
  removed debug line — with test files only. The `commit-msg` hook of an agent's runs refuses a commit that takes lines out
  of such a test and is not one, and says how to make the right commit; the checks before the review find what slipped
  through and ask the human, because the published commit cannot be undone.
- **The unit tests of a new module live in its `tests.rs`** (`#[cfg(test)] mod tests;`), so a change of the tests is
  a change of test files. An inline `mod tests { }` that is already there stays and may grow.

## How the tests of the Rust workspace run

The gate (`make rust`, `agent gate`) runs them with [cargo-nextest](https://nexte.st), which `make tools` installs:
every test of every binary in one pool, **one process per test**, configured in `.config/nextest.toml` (no retries,
every failure reported, a test slower than a minute flagged, and one still running after eight minutes stopped as
failed, so that one test that never ends cannot hold the machine's test lock). Doctests run afterwards with `cargo test --doc`, because nextest
does not run them. A test must therefore not rely on state shared with other tests of its binary — a `static`
filled by an earlier test, a `Mutex` that serialises tests, a counter. A `static` that only caches something
expensive (like the `agentbus` binary) is fine: each process builds its own copy, or, under the gate, uses the one named
in `AGENTBUS_UNDER_TEST`. While you work, `cargo test -p <crate> <name>` or `cargo nextest run -p <crate> <name>`
runs single tests; one run of tests at a time on the machine (`tools/test-lock.sh`).

## When a test first is not possible

Layout and CSS, prompt wording, a line of configuration, a fix of a race in an existing test. Say so in the commit
message — `Test-First: not possible — <reason>` — so the reviewer does not have to guess. A change of behaviour with
neither a test commit before it nor that line is a **major** review finding.

## Skipped tests

A skipped test is an exception, never a placeholder:

- **No tests ahead of their round.** A test is written in the round that implements its behaviour — RED, then
  GREEN. A stub for a later round has no test yet: nothing reaches it.
- **A skip needs a reason outside the code** — a missing tool or device, another operating system — written into
  the skip itself, and the test with that reason in a `## Skipped tests` section of the PR description. The script
  sends a round back while a skip it adds is missing there; "implemented later" is a major review finding.
- **Every run's prompt lists the repository's skipped tests.** Fill each one whose functionality exists now; the
  round that implements a placeholder's functionality replaces it with a real test (the one exception to
  "existing tests are not yours to change").
- **No idea for a meaningful test?** Ask an investigator what to test — do not skip, do not test nothing.

What counts as a skip: a statement that starts its line, per kind of test file — `<receiver>.Skip(…)`,
`.Skipf(…)`, `.SkipNow()` in `*_test.go`; `skip` in `*.bats`; `pytest.skip(…)`, `@pytest.mark.skip`,
`@unittest.skip`, `self.skipTest(…)` in Python tests; `it.skip(…)`, `test.skip(…)`, `describe.skip(…)`, `xit(…)`
in `*.test.*` / `*.spec.*`; `#[ignore]` in Rust. Assertions, comments and strings that only mention a skip, code
of another language inside a test (a heredoc, a fixture) and Markdown do not count.

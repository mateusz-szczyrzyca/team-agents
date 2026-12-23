# What a supervisor may allow on existing tests

An existing test may only gain lines (AGENTS.md "Never", rule 1). The precheck before review sends a round back when
an existing test loses or changes a line, and asks the human with a `[checks:v1]` question. The owner delegates only
the kinds below. Everything else goes to the owner.

| Kind | What | Example | Yours? |
|---|---|---|---|
| 1 | what a test is fed or how it waits — not what it asserts | a fixture gains an explicit key (`on_fail = "notify"`) that the new default would otherwise change; a bare sleep replaced by waiting for a state | yes |
| 2 | a golden file regenerated for an intended text change | a prompt's golden output after the task changed that prompt | yes |
| 3 | a skipped placeholder test replaced by the real test, in the round that implements it | | yes |
| 4 | mechanical: forced by the compiler, no assertion or expected value moves | a new required struct field initialised (`acceptance: None`), an import widened, a new enum variant added to an exhaustive match | yes |
| 5 | a change the task file's `Allow:` line names, as the task's rules describe it | | yes |
| — | a change of what a test checks: an expected value, an assertion, a count, a removed case, a renamed test | `assert_eq!(requests().len(), 1)` → `3` | **owner** |

How to decide:

1. Read the question: which paths, how many lines removed or replaced.
2. Look at every removed line in the worktree: `git diff <base>..HEAD -- <path> | grep '^-[^-]'`.
3. All removed lines are kind 1–5 → `allow`. Write the decision (what you verified) in the decision log.
4. Any line of the last row → not `allow`. Usually a design change avoids it: a plan question with an option that
   keeps the test (keep the old behaviour where the test pins it; follow the existing naming convention; validate
   an answer against the options its question offered). Choose that option and say why.
5. Only when no such design exists, ask the owner and notify them.

Watch for a plan question that asks to change a test "to match the requirement": the requirement may be yours to
reinterpret (you wrote the task file), the test is not yours to change.

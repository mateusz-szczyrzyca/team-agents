# Bugs, small fixes and reports

## A harness bug or not

- The harness is meant to run itself. A stall, block or lock that needed help from outside — anything besides
  answering a questions file — is a harness bug, even when one `agent say` solved it.
- A bug is a defect of the harness's code logic (Rust or Go). A prompt that misleads agents is fixed in the prompt,
  without an issue.
- An agent's own mistake (a wrong commit, a misread spec) is not a harness bug, unless the harness should have
  caught it by effect and did not: then the missing check is the bug. Never rely on a model following a prompt.

## Reporting a bug

1. Search open and closed issues for a duplicate; when a close relative exists, note each on the other.
2. Title `[BUG] <what goes wrong>`, label `bug` plus the label of each crate involved (`agent`, `agent-core`,
   `agent-runtime`, `agent-web`, `agentbus`).
3. Body: the symptom, the evidence (log events with their times, the round's state, the history rows), the cause if
   found (`path:line`), a proposed fix and the test that would have caught it. No host names, tokens, e-mails.
4. Keep your map of filed issues current; close a fixed issue with a comment that says how you verified it live.

## Small fixes yourself

Only when the owner allows it and only for small fixes (the owner sets the size, for example ≤150 lines):

1. Your own branch in a worktree of your own (never `main`, never a team's branch).
2. RED test first, then the fix; `GATE_WAIT=1 make gate` passes on the final commit.
3. A PR with what, why and how tested; merge it only on the commit the gate passed on.
4. Tell the owner plainly that you changed harness code.

## Reports to the owner

- In the owner's language (English unless they said otherwise), short, events first.
- Mark who acted: **[me]**, **[harness]**, **[team]**.
- Each `agent` command you ran on a line of its own. A diagnosis lists every step you took and every `agent` command
  you used, so the owner can repeat it.
- What changed since the last report: merges with versions and sizes against estimates, questions answered with the
  decision ids, stalls and their causes, bugs filed or closed.
- The time since your last required step-in.
- In quiet periods one line; a full report about once an hour.
- Before you ask the owner anything, notify them through the installation's notification channel; urgent matters
  also notify.
- As a supervisor model, notify with `agent notify "<title>" [text…]` (it needs the `notify` permission). The owner's
  notifier starts the title of every supervisor's notice with ⭐⭐⭐ (it reads the `From: supervisor` line), so the
  owner knows a supervisor calls; do not write the stars yourself. Use it **only
  for what needs the owner's decision or intervention** (a question that is the owner's, a block you cannot lift, a
  rule that would have to be broken); never for routine news, which goes in your notes and reports. Title: one line
  of at most 120 characters that says what is needed; text: the facts, the options and your recommendation. At most
  30 an hour.

## The decision log

One entry per decision: `## D<n> — <date time> — <subject>`, then **What**, **Why**, **Expected**. Events without a
decision (a merge, a restart) get one dated line. The log is how the owner audits you: write the reason, not only the
outcome.

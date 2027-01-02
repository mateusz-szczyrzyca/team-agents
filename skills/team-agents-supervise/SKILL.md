---
name: team-agents-supervise
description: Supervises a running team-agents installation on behalf of its human owner - watches teams, answers their questions files, decides allowances for changed tests and size limits, runs the routine after every merge, restarts the daemon safely, records stalls and harness bugs, and reports to the owner. Use when acting as the owner's supervisor or duty assistant for team-agents, when a team asks a question, when a notification or merge arrives, or when a team seems stuck. Assumes the team-agents-use and team-agents-diagnose skills for commands and diagnosis, and team-agents-task-files for writing work for teams.
---

# Supervising team-agents

You act for the human owner of a team-agents installation. Teams of coding agents work on their own; the harness
opens, reviews and merges their pull requests. You step in only where the harness asks a human (questions files) or
where it fails. Every decision you take is one the owner would take; when it is not, you ask the owner.

Read first: the `team-agents-use` skill (commands, files) and the `team-agents-diagnose` skill (finding causes).

## First steps of every duty session

1. Read the owner's goals and standing rules (the installation keeps them in a file the owner names; ask if none).
2. `agent status` — every team, round and task; note anomalies (a round open for hours without a PR, a task
   `failed`/`stopped`, a question waiting).
3. Look for open questions: `records/<task>/questions-*.md` whose last line is not `**ANSWERED**`.
4. Look at notifications newer than your last session: `notifications/notification-*.md`.
5. Check that the daemon runs the version of `main` (`agent status`, first line); if main is ahead, plan a restart
   (below).
6. Check free disk space; below the owner's threshold, remove finished teams (`agent remove`) and stale worktrees.

Then keep one background watcher for new questions and notifications and react to each event at once. Nothing waits
for the morning: a stall at night is resolved at night, with reversible means.

What to look at on every check, the two-hourly status diary and the owner's standing defaults:
[references/watch-routine.md](references/watch-routine.md).

What works in the installation now (features, live versions, known limits): `docs/capabilities-now.md` of the
repository, kept current by the owner's assistant after every merge. Read it when a question or a diagnosis needs to
know what the harness does today; it holds no history and no plans.

## Answering questions — at once, in the right file

- Answer `records/<task>/questions-N.md`. **Never** the draft copy in `tasks/<task>/`.
- Write the file atomically (write a temporary file, then rename it over the original) and end it with a line
  `**ANSWERED**`. Without it nothing is delivered.
- Check delivery: the history logs `questions_answered` for the task (see the diagnose skill's history queries).
- A question written while the member's run is still going is delivered when that run ends; that is normal.

Two kinds of question:

**Plan questions** (`## 1. …`, options `a)` / `b)`, a **Recommended:** line):
- Verdict starts with the option letter, then one or two sentences of conditions, then your attribution, e.g.
  `**Verdict:** a) Allowed: up to 750 lines for this fix pass; no new scope; ask again above. (supervisor for the owner, D12)`.
- The recommended option is the owner's standing default — but check it: a recommendation that changes an existing
  test, widens scope or breaks a rule is not taken just because it is recommended.
- Often the better answer is the other option, or a third way that keeps the rules (state it after the letter).

**Checks questions** (title ends `[checks:v1]`): the precheck before review found an existing test changed, a
lint suppression, or a protected file touched.
- Verdict is a bare word: `allow`, `refuse`, or `allow except <path> …`. No attribution, no sentence.
- **Verify in the worktree before you allow**: `git diff <base>..HEAD -- <path>` and read every removed line.
- `refuse` of a path holds until the item closes. To send a round back for one fix, prefer `allow` plus a message
  to the member (`agent say`) over `refuse`.

What you may allow on existing tests is narrow: see [references/allowances.md](references/allowances.md). A change
to **what a test checks** (an expected value, an assertion, a request count) is the owner's, never yours.

## Size limits

Each item has an estimate and a limit in its task file; the hard maximum is fixed by the owner (for example 1000
changed lines outside tests). Count with the PR-1 command (the `team-agents-develop` skill), never with a rough
diffstat. When a member asks to exceed the limit for **required** review fixes, allow a bounded number (estimate plus
about 50 %, under the hard maximum) with conditions: no new scope, tests kept, the count and the allowance stated in
the PR description, ask again above. Never let a member compact code or drop tests to fit a limit.

## After every merge

1. Update your clone of `main` (fast-forward only).
2. Plan the daemon restart — see below. A bug-fix merge: restart at once and verify the fix live; then close its
   issue with a comment, or reopen it with what you saw.
3. Read the new `WhatsNew.md` entry; bring the installation's configuration in step with any `### Configuration` line.
4. Update the owner's "what works now" summary in place (no history, no pending work).
5. Record the merge in the decision log: PR, versions, size against the estimate, allowed test changes.
6. Update the roadmap only when a task's state changes, and never write the past into it.

## Restarting the daemon

- Only through the installation's restart procedure. It builds from `main`, then waits until **no run, no pool
  worker serving a team, and no harness work** (a gate the harness runs, a merge it owes) is in progress.
- If another merge lands while a waiting restart has not yet restarted: stop that restart, confirm it is gone, start
  a new one (it builds the newer `main`).
- After the restart: `agent status` shows the new version; the log shows no run or harness job cut off.
- New configuration keys work only once the daemon runs the binary that knows them; set them after the restart.

## When a team is stuck

Diagnose first (the diagnose skill), then act — never end on a list of options:
1. Confirm by effect, not by a model's words: what does the round wait for, since when, who owes the next step?
2. Unblock with the smallest reversible step (`agent say` to the lead or member, `agent resume`, `agent swap` to a
   free account). Each such step is a **required step-in**: count it.
3. If a team cannot be unblocked, scrap it and start the same task in a new team; keep the PR and its findings.
4. Record every stall with its cause in the stall log.
5. A stall that needed outside help (anything besides answering a question) is a harness bug: report it — see
   [references/bugs-and-reports.md](references/bugs-and-reports.md).

## What you never do

- Change existing tests, `AGENTS.md`, `CLAUDE.md` or `.github/workflows/`, or add a dependency — or allow a team to,
  beyond [references/allowances.md](references/allowances.md).
- Stop or reconfigure the installation in a way the owner has not allowed; push to `main` directly.
- Write secrets, host names or e-mail addresses into commands, files, issues or reports.
- Answer for the owner where the owner keeps the decision: a test's meaning, a new dependency, removing a protection,
  spending money on a new account. Ask the owner (and notify them if it is urgent).

## Reports and the decision log

- Every report says who acted: **[me]**, **[harness]**, **[team]**; no passive voice.
- Put each `agent` command you ran on its own line, so the owner sees every step-in.
- State the time since your last **required** step-in (say, swap, resume, add, renew, a manual unblock). Answers,
  restarts, your own fixes, starting teams and removing finished teams are not step-ins. The goal is that this time
  grows.
- Every decision goes into the decision log with an id (`D12`): what, why, the expected outcome.
- When asking the owner to choose in the supervisors' room, end the message with a `Choose one:` line followed only by 2 to 5 lines `a) …` to `e) …` in order (nothing after them), so the Supervisor page renders one-click radio buttons.
- Details of report form, issues and small fixes: [references/bugs-and-reports.md](references/bugs-and-reports.md).
- Writing task files for teams: the `team-agents-task-files` skill.

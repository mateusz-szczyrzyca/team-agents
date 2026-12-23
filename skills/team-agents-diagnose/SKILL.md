---
name: team-agents-diagnose
description: Diagnoses why a team-agents team, task, round or daemon is stuck or failing, and says what to do. Reads `agent status` (all teams, `--running`, one team, task or round, `--accounts`), `agent log` stories and log rows, `agent debug` bundles, `agent checkpoints`, the files of AGENTS_HOME (tasks/, records/, notifications/, state.json) and history.db. Explains a round's wait line (waits for a gate, a review, the human, the lead's correction, or nothing), the pitfalls of questions files, and a catalogue of known failure patterns with their fixes. Use it when a round has not moved, a task is failed, paused, stopped or asleep, a notification reports a problem, or the daemon does not answer. Use it also to decide whether a stall is a harness bug or an agent's mistake. For routine operation use team-agents-use. For changing the code use team-agents-develop.
---

# Diagnosing team-agents

One daemon (`agent daemon`) per `AGENTS_HOME` owns `state.json`, `history.db` and every run. A team works in rounds,
one round per item. When nothing moves, the cause usually shows in three places: the round's **wait line** in
`agent status`, the daemon's **log rows**, and the **files** of the task. Look first. Then take the smallest step that
moves the round, and record whether the harness or an agent was at fault.

## First steps

1. `agent status --running`: find the team, its open rounds and the task lines that look wrong.
2. `agent status <round-id>` (or `<task-id>`): read what the round waits for and who owes the next step.
3. `agent log --round <round-id>`: the story. Then `agent log --task <task-id> --level warn` for its warnings.
4. `agent debug --round <round-id>` (or `--task`, `--team`). Read the `SUMMARY.md` it names, anomalies first.
5. Find the symptom in [references/failure-patterns.md](references/failure-patterns.md) and confirm it as written there.
6. Act with the least force that works (see "Steering out of a stall" below). Re-check with step 2.
7. Classify: harness bug or agent mistake (last section). Keep the evidence.

If the daemon is not running or does not answer, see catalogue section F. `agent log`, `agent checkpoints`,
`agent debug` and `agent status --accounts` work without it.

## Where to look

### `agent status`

| Command | Shows |
|---|---|
| `agent status` | every team: rounds, one line per task, a task count. First line: the crate versions; a second line when the daemon runs other versions (an older binary) |
| `agent status --running` | only teams with an open round, a running task or open questions; `, outside an open round` marks a run that belongs to no open round |
| `agent status --task` | adds every task's plan, the split parts and the shares (refused with a target) |
| `agent status <team\|task\|round>` | one target. A round: its line with `waits for …`, the item, the PR, the review passes, its tasks, `stages:` results. A task: `context:`, `sandbox:`, commit-guard lines |
| `agent status --investigators` | the last two activities of every investigator |
| `agent status --accounts` | each account's 5h and 7d readings and pauses (reads the files, not the daemon) |

How to read a task line:

- `running, last activity <time>`: the time the run's `out.jsonl` last changed. An old time means the run may hang (the
  watchdog kills it after `[watchdog] hang_minutes`, 30).
- `queued, waits for <agent>, running in <team>`: the agent is at its run limit in another team. After
  `[replacement] busy_after` (300 s) a free agent of the same tier takes the task.
- `waiting (<why>)`, `stopped (by the harness: <why>)`, `stopped (by the human)`: the cause, when one is recorded.
- `questions, questions number N wait for answers`: a questions file is open.
- `paused`: by the human or a quota (see `--accounts`). `failed`: read `agent status <task>` and the last run. A
  reviewer says `working`, `done, 1st review finished …` or `stopped at …, reason: …`.

A round line says `open, only local`, `PR draft`, `PR ready`, `PR in review` or `PR approved`. A closed round says
`closed, <how>` and `took …`.

### `agent log` (reads history.db directly)

```sh
agent log --round <round-id>                 # the story: item, runs, PR, reviews; --prompts --full --no-steps --json
                                             # (any row filter such as -n, --task or --level prints log rows instead)
agent log --round <round-id> --show log      # its daemon log rows; also runs, prompts, reviews, calls, worktrees, tasks, agents, changes, usage
agent log --task <task-id> -n 300            # rows plus the steps of the task's runs (commands, tool calls, results)
agent log --task <task-id> --prompts         # every prompt the task's runs were given, whole
agent log --level warn --since '2026-12-01 10:00'
agent log --event task_handed_over -n 20     # one event name from docs/log.md
agent log --grep 'not published'             # literal phrase search
agent log --calls --task <task-id>           # git, agentbus and GitHub calls with exit codes and the first stderr line
agent log --team <team-id> -f                # follow; says what the round waits for when a run ends
```

An unknown round or team exits with `3`. Times print in the machine's zone; `--utc` and `--json` use UTC.

### `agent debug`

`agent debug --round <id> | --team <id> | --task <id> [--out DIR] [--stale-minutes N] [--daemon-log FILE]` writes a
read-only bundle under `$AGENTS_HOME/debug/` (by default) and prints `Debug summary:` and `Debug directory:`. It works
offline and replaces secrets with `<cut>`. While it collects, a run that starts waits for it. What to read:

- `SUMMARY.md`: the anomalies first, then the tasks with each one's latest run (its reason, final message, steps and
  tool counts), the questions, the gates and the accounts. Anomalies it names include: no daemon holds the home, the
  executable is newer than the daemon, a failed, paused or stale task (`--stale-minutes`, default 120), nobody working
  on unfinished items, an unanswered questions file, a dirty lead worktree, a gate on a dirty tree or on another commit,
  no gate pass at the lead's tip, a lead waiting with a passed gate and no PR, an assigned branch missing from the lead's
  tip, a local tip that differs from origin, a filesystem 90 % full or more, and parts it could not read.
- Beside it: `status.txt`, `team.json`, `state/<task>.json`, `tasks/<task>/` (the task's files and records),
  `history.txt` and `history.jsonl`, `daemon-log.txt`, `bus.txt`, `notifications.txt`, `machine.txt` (load, memory,
  disk, the daemon's child processes), `facts.txt`, `git/`, `untracked/`. With `--task` it also writes `calls.jsonl`.

If `agent debug` itself fails, that is a bug: report it and use `agent status` and `agent log` meanwhile.

### `agent checkpoints`

`agent checkpoints <round-id|task-id>` lists where the work stands after each step. `--show [N]` prints one checkpoint
as the next agent is told it. Read it before a `renew`, `swap` or takeover to know what the new session continues from.

## The files of `AGENTS_HOME`

| Path | What it holds |
|---|---|
| `state.json` | teams, tasks, rounds, items ([`docs/state.md`](../../docs/state.md)). Only the daemon writes it |
| `history.db` | everything recorded, plus the daemon's log (`daemon_logs`). Query it read-only: [references/history-queries.md](references/history-queries.md) |
| `agent.sock`, `daemon.lock`, `daemon.alive` | the socket, the single-instance lock, and the time the daemon was last alive (rewritten every minute) |
| `tasks/<task>/` | written by the task's runs: `runs/<run>/` (`prompt.md`, `out.jsonl`, `err.log`, `outcome.json`), the run's own `questions-N.md` (a draft, never read as an answer), `gate-N.log`, `description.md` / `description-<item>.md` |
| `records/<task>/` | written by the daemon only: `questions-N.md` (the copy the human answers) with `.asked.md`, `.checked-since`, `.run-judged`, `.set-aside-K.md`; `gate.json`, `gate-previous.json`, `checks.json`, `stages.json`, `context.json`, review reports, `session-prompt.md` |
| `notifications/` | one file per notice sent to the human |
| `worktrees/<repo>/<task>/` | the task's git worktree; `.agent/plan.md` is its plan |
| `removed/<team>.bundle`, `verify/<task>/` | a removed team's unmerged branches; the checkouts gates and step checks run in |
| `run-config/`, `bus/`, `debug/` | copies of `agents.toml` and `rules/` made at the daemon's start (edit the originals, then restart); agentbus's state; debug bundles |

The daemon's stderr goes to the journal: `journalctl --user -u agent-daemon` for the unit in `config/systemd/`. A
Podman installation has its own unit name (`README.long.md`, "Installation with Podman"). The same records are in
`history.db` and `agent log`. `agent debug` reads `$AGENTS_HOME/daemon.log` unless `--daemon-log FILE` names another.

## Reading a round's wait line

`agent status <round>` ends the round's line with `waits for <what>`, and with `, owed by <who> since <time>` when
someone owes the step. `<who>` is `the lead`, `the human`, `the reviewers` or `the harness`.

| Waits for | Owed by | What to do |
|---|---|---|
| `a gate of the harness` | harness | wait. Check `--event gate_finished` and the test-lock queue |
| `a pool worker's step` | harness | wait (`[workers] wait_seconds`). If a worker loops, `agent stop <worker task>` |
| `a review`, `a second opinion` | reviewers | read the reviewer lines. A failed or stopped reviewer is replaced once an investigator is free |
| `a free independent investigator`, `a free security checker` | harness | every fitting investigator is busy: wait, or free one |
| `the security check` | harness | wait for the checker's verdict |
| `the delivering pull request to merge`, `the merge of PR #N on the lead's branch` | harness | wait. Check `merge_queue_next` and `github_step_waiting` |
| `the queued run of its task to start` | harness | its agent is busy, maybe `after the run of <agent> in <team>`. Wait for `busy_after`, or `agent swap` |
| `the provider of <agent> until <time>` | — | a quota or rate-limit pause: wait, or `agent swap` to another account |
| `you to resume <task>` / `you to unpause <task>` | — | find out why it was stopped or paused, then `agent resume` / `agent unpause` |
| `an answer of the human` | human | find the open file in `records/<task>/`. No file: catalogue A1 |
| `the lead's correction` | lead | the lead should already have a prompt. No run follows: `agent say <lead task> "<exact step>"` |
| `nothing: this is a defect` | — | after `[watchdog] nothing_wake_minutes` (5) the daemon wakes a member (else the lead), up to 3 times, then tells the human. If you must step in, it is a harness bug |

A wait owed by the harness needs nothing from you, unless it lasts far longer than the step should. Then read that
step's events (catalogue sections C and D).

## Questions files: the pitfalls

- Answer the copy `records/<task>/questions-N.md`, never `tasks/<task>/questions-N.md`. That second file is the run's
  draft and is never read as an answer.
- The last non-empty line must be `**ANSWERED**`, with both pairs of stars. A file that ends in `ANSWERED` or
  `*ANSWERED*` stays unanswered, and the daemon sends a notice with the right form.
- Every question needs a verdict after `**Verdict:**`. `ok` works only where a `**Recommended:**` line exists. An
  incomplete file is sent back to you.
- You can also use `agent answer <task>` (editor) or `agent answer <task> --file F`. It is refused while the asking run
  still runs.
- A file the agent writes while its run goes on can already be answered. The answer is taken when that run ends with
  its questions. If the run ends without asking (no status, a crash, a restart), your saved copy is kept for the next
  run that asks the same number.
- Numbers can collide. Before the harness writes its own question under a number that a different copy already has,
  it renames that copy to `questions-N.set-aside-K.md`, and nothing reads it again. Answer the new file.
- Only the human answers the harness's own questions (checks, plan, tiers, split, last step, publication). If a run of
  the team wrote the file after the ask, the answer is refused, `questions_self_answered` is logged and the copy is put
  back. Answer it again, or use `agent answer`.
- An answer saved while the daemon cannot read its history is retried on later ticks. After a minute you are told, and
  `agent answer` is the way out.
- An agent's unreadable file goes back to it up to `[plan] bounces` times (3); then the task fails with a notice.
- A task with open questions cannot be stopped, paused or resumed: answer it first. To confirm that an answer was
  delivered: `agent log --event questions_answered --task <task>`.

## Steering out of a stall (least force first)

1. **Answer** the open questions file.
2. **`agent say <task|team> "…"`**: a bus message that also wakes a waiting task. Give the exact step: the branch, the
   commands, or the exact answer lines.
3. **`agent resume <task|team>`**: restarts a stopped, failed or waiting task and starts its round clock again. A team
   resume restarts only the tasks the stop interrupted. When steps of the team wait for GitHub or git, a resume
   tries those at once and starts no task.
4. **`agent renew <task>`**: the next run starts a new session, briefed from the checkpoint. Use it when the lead
   repeats itself, or when `say` and `resume` do not reach it. Send `agent say` first: the briefing includes it.
   It is refused for a running, done or never-run task and for a worker or a reviewer.
5. **`agent swap <task> <agent>`**: for a wrong, held or broken agent. The task keeps its worktree, branch, questions
   and paused or stopped state. It is refused for reviewer, worker and investigator tasks, and for an agent that is a
   worker, in the same team, or running elsewhere.
6. **`agent stop <reviewer task>`**: a stuck reviewer's review goes to another free investigator.
   **`agent stop <worker task>`**: the request goes to another worker or back to the task that asked.
7. **`agent add <round> <agent>`**: one more free agent for the team of an open round.
8. **`agent remove <team> [--force]`**: the last resort. It bundles the unmerged branches into
   `removed/<team>.bundle` and closes the team's PRs.

Cautions:

- A stop that leaves nobody working abandons the team's open rounds. A later resume reopens them.
- Every steering command acts on the live daemon of `$AGENTS_HOME`: use it only on an installation you were asked to
  operate. Restarting the daemon is the operator's decision (team-agents-supervise skill). Never edit `state.json`,
  `records/` or `history.db` by hand while the daemon runs.

## Harness bug or agent mistake

- **Harness bug:** any stall that needed outside help other than answering a question, even when one step (a `say`,
  `resume`, `renew`, `swap`, `stop`, a git command, a file edit) solved it. Also: `daemon_panicked`,
  `daemon_task_failed`, a crash loop, a wait line that names the wrong owner, `nothing: this is a defect` that you
  had to break, and a refusal that offers no way out.
- **Agent mistake:** the wrong branch, uncommitted work, an ignored instruction, a wrong answer form, tests run outside
  the test lock, questions written in the wrong file. It is still a harness bug when the harness should have caught the
  mistake by its effect and did not: then the missing check is the bug.
- **Neither:** provider quotas, expired credentials, host limits (disk, inotify watches, load from other programs),
  GitHub outages, and a replacement ladder that ended as configured.
- **A report gives** the symptom (what status said, since when), the evidence (event rows with their times, story
  lines, history rows, debug anomalies), the cause if known (`path:line`) and what unblocked it. No tokens, host names
  or e-mail addresses. For the format and where to file it, see the team-agents-supervise skill
  (`references/bugs-and-reports.md`).

## Read next

- [references/failure-patterns.md](references/failure-patterns.md) (symptom → confirm → do → bug when) and
  [references/history-queries.md](references/history-queries.md) (SQL for `history.db`).
- `README.long.md`: "When a run goes wrong", "Diagnostics: `agent debug`", "History and `agent log`",
  "`agent status`", "Questions", "The gate", "Answers and controls".
- `docs/log.md` (every event and its fields), `docs/history.md` (tables, `sqlite3`), `docs/daemon-overview.md` §7 (the
  watchdogs). Some details of daemon-overview are stale: trust `docs/log.md` and the code.

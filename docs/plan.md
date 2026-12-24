# The plan of a task

Every task keeps a plan of its steps in its worktree, at **`.agent/plan.md`**: what the task is for, the stages it is
done in, and the steps, each with the check that shows it is done. A plan belongs to the task, not to the harness: the
agent keeps it up to date, so an interrupted task can start again from what the plan says is left. The reader is [`parse_plan`](../crates/agent-core/src/plan.rs); what
the daemon does with the file is in [The daemon and the plan](#the-daemon-and-the-plan).

The plan is not only for code. A team may write a document or make a set of images, and the three examples below show
one of each.

Before an item's first run, the daemon seeds a plan from its task list's `Worker steps:` block.
It writes the intent `Item <item>: <title>. Add your own stages after stage 1.`, followed by stage
`1. Worker steps`. Each `W<n>` becomes pending step `1.<n>` with its title, `Files:`, `Check:` and
`By: worker`; `After:` references become plan step numbers. The holder adds its own stages after stage 1. A run given this seeded plan is told to keep
stage `1. Worker steps` and its step IDs, then add its own stages.
On the task's first item scope, an existing plan is preserved, including when earlier runs had no assigned item. On the first run for another item, the daemon
atomically replaces the earlier item's plan. Later parts of the same split item write nothing.
A fix pass or return to an item already run keeps the plan byte for byte, and never recreates
a missing plan. An item without a worker block leaves the plan untouched.
A malformed block in an already running team is left as text and logged once as `worker_steps_unread`.

For example, `W2` with `After: W1` in the [task-list block](task-list.md#the-lines) becomes:

```text
[ ] 1.2 Add the two keys to the example configuration
    Files: config/agents.example.toml
    Check: grep -q steps_per_task config/agents.example.toml
    By: worker
    After: 1.1
```

Keep this generated stage and add the holder's own work in stage 2 or later. To give up a seeded step, keep its
number and title, mark it `[-]`, and write the reason in its note.

## Format

```text
Finish the guide, then publish it.           the intent: every line before the first stage

1. Draft                                    a stage: "N. Title" at column 0
[ ] 1.1 Write the outline                   a step: "[mark] N.M Title"
    Files: docs/plan.md, src/a.rs            at most one: the paths the step is about
    Check: exists docs/plan.md              at most one: how it is shown to be done
    For: R1, K2                             at most one: the requirements of the item the step serves
    Start with the audience.                the rest of the text is the step's note
[>] 1.2 Write the first draft
2. Publish
[x] 2.1 Add the guide to the release
    Check: cargo test -p agent-core
[-] 2.2 Translate it                        given up: its note must say why
    Nobody asked for a translation.
```

The lines follow the [task list](task-list.md)'s format, read in a plan mode: what the task list calls a feature is a
stage here, and what it calls an item is a step. A plan has no `Coordinator:` or `Allow:` header — a `Coordinator:` or
`Allow:` line at column 0 inside a stage is text at column 0, which the format refuses there.

### The lines

- **The intent** — every line before the first stage, without the blank lines at its start and end, and otherwise
  kept as written, indentation included. A plan may have none.
- **A stage** — `N. Title` at column 0: a number from 1 to 65535 without leading zeros, a `.`, a space or tab, a
  title. Numbers are unique, but a plan need not number its stages 1, 2, 3 — a stage number must not be reused by a
  later stage. **A numbered line at column 0 therefore starts a stage even in prose**: indent a numbered list in the
  intent, or use `-`.
- **A step** — `[mark] N.M Title` at column 0, in the stage whose number is `N`: a mark, a space, a step ID (two
  numbers without leading zeros), a space, a title. A step's ID is what names it for ever: a later version of the
  plan never gives an ID to another step, and a step that is no longer done is `[-]`, not a line that disappears.
- **The state of a step** — the mark:

  | Mark | State | Means |
  |---|---|---|
  | `[ ]` | to do | not started |
  | `[>]` | in hand | being worked on; **at most one step of the whole plan** |
  | `[x]` or `[X]` | done | finished, and its check shows it |
  | `[-]` | given up | not done and not to be done: the note says why |

- **The text of a step** — the indented lines after the step's line, until the next line at column 0. Its smallest
  indentation is removed; relative indentation, blank lines inside and non-ASCII text are kept.
- **`Files:`** — at most one line of the text, `Files:` and then the paths the step is about, separated by commas; the
  list does not go on to the next line, which would be note text. Every entry is a path: `Files:` with nothing after
  it, or an empty entry (`a.rs,,b.rs`, a comma at the end), is refused. A path is relative to the repository's root, by the
  rules of the task list's `Allow:` paths without globs: no absolute path, no empty segment, no `.` or `..` segment, no
  control character; `*` and `?` are characters of a file's name, not patterns. `Files:` and `Check:` count only at
  the start of a line of the text, after its indentation.
- **`Check:`** — at most one line of the text: exactly one of the three below. A step without a `Check:` line is
  valid — a step whose being done nobody can show by a machine or by a path is written without it.
- **The note** — every other line of the step's text. A `[-]` step needs a note that is not blank: its reason. A note
  that is only a `Files:` line or a `Check:` line is no reason, and is refused as none.
- **`By: worker`** — a line of the note that asks the harness to give the step to a worker automatically. Name
  its `Files:`, a `Check:` a machine runs and, when needed, `After:` dependencies. Only the exact line
  `By: worker` is the mark; any other line that starts with `By:` is an ordinary note. The mark stays in the note
  and is written back. Use `delegate` yourself only for look-ups or a step you did not mark.
- **`For:`** — at most one line of the text: `For:` and then the requirements of the task's item that the step serves,
  separated by commas (`For: R1, K2`). The harness numbers them when it gives the item to an agent: the top-level
  bullets of the item's `Expected result:` are `R1`, `R2`, ... and the lines of its `Checks:` keep their `K1`, `K2`, ...
  (a check line with no number gets the next free one; an item with neither part has one requirement, `R1`, its
  title). `For:` stays in the note, so the plan writes it back; a `For:` line with nothing after it, or with a word that
  is no `R<n>` or `K<n>`, is an error of the plan. `Item::requirements()` lists them.

- **`After:`** — at most one line of the note, naming existing step IDs separated by commas (`After: 1.2, 2.1`).
  Every named step must be `[x]` before the harness may give this step to a worker; without this line there is no
  dependency to wait for. An empty list, an invalid or unknown ID, the step's own ID, or a second `After:` line is
  refused with its line number. A valid line stays in the note and is written back unchanged.

The harness gives out only `[ ]` worker steps with `Files:` and a machine check, after every `After:` dependency
is `[x]`. It skips steps with an outstanding bus request or a previous hand-back, gives out at most one per task
per look and respects `[workers] steps_per_task`. It tells the holder when a worker takes a step; leave that
step's files alone while the request is queued, starting or running. The commit guard refuses commits touching
those files. When no worker takes the step before the waiting deadline, or its worker tries fail, the harness
tells the holder to finish it and never gives it out automatically again. A result the harness asked for, brought in
or passed on as a report, is rated `used` by the harness, so a later step is not held back by `unrated_result`. See
[Requests to workers](../README.long.md#requests-to-workers) for records, recovery and settings.

Two words of a `Check:` line are not commands, and how a command is told from them:

| `Check:` line | The check |
|---|---|
| `reviewer` exactly, with nothing after it | a judgement: a person reads the result and says whether the step is done. Never a command |
| `exists PATH`, with a path after it | the path is there when the step is done; `PATH` follows the rules of a `Files:` path |
| `exists` with nothing after it | refused (`ExistsWithoutPath`) |
| any other line, `existsX` included | a command, run later by the daemon in the task's worktree; one line |

The line after `Check:` is trimmed and then told apart: `reviewer` counts only when it is the whole line, so
`reviewer` followed by anything — `reviewer says it is fine` — is a command; `exists` counts when it is the whole line
or the first word, followed by a space or a tab and the path, which may itself contain spaces. A command is one line: there is no way to write a check of several lines.

Line ends may be `\n` or `\r\n`, the last line needs no newline, and a byte order mark at the start of the file is
ignored. A plan may be 1 MiB at most, the task list's limit — as it is written and as it is written back: the
harness writes a plan back with the text of its steps indented by four spaces, and a plan whose text written back
would pass 1 MiB is refused, so that every plan read can be written back and read again.

## Errors

The first fault in the text is the one reported, and every error but the empty text and the two over the size limit
names the number of its line, counted from 1 over the whole file (the byte order mark, blank lines and the intent
included). A fault in the text of a step is reported before a broken line below it: the plan is read in the order of
its faults.

Unknown `After:` references are checked after the plan's syntax, once forward references can be resolved.

| Error | When |
|---|---|
| `Empty` | nothing in the text but blank lines |
| `TooLarge` | the text is over 1 MiB |
| `TooLargeWrittenBack` | the text is within 1 MiB, but the plan written back is over it |
| `StageNumber` | the number of a stage is `0`, has a leading zero, or is over 65535 |
| `StageWithoutTitle` | `N.` with no title |
| `DuplicateStage` | a stage number is used again (the first line is in the error) |
| `MalformedStep` | a step line whose mark is not one of the four, whose mark is not followed by a space, whose ID is invalid or whose title is missing |
| `StepBeforeStage` | a step before the first stage |
| `StepInOtherStage` | a step whose number is not that of the stage it is under |
| `DuplicateStep` | a step ID is used again (the first line is in the error) |
| `TwoInHand` | a second step is in hand (the first one's line is in the error) |
| `TextBeforeStep` | an indented line in a stage before its first step |
| `UnexpectedLine` | a line at column 0 inside a stage that is not a stage or a step |
| `GivenUpWithoutReason` | a `[-]` step whose note is blank |
| `BadFile` | a `Files:` path that is empty, absolute, has `..`, or is otherwise invalid (the cause in the error) |
| `DuplicatePart` | a second `Files:`, `Check:`, `For:` or `After:` line (the line of the second) |
| `EmptyAfter` | an `After:` line with no dependency |
| `BadAfter` | a dependency is not a step ID (the cause in the error) |
| `UnknownAfter` | a dependency names no step in this plan |
| `SelfAfter` | a step names itself as a dependency |
| `EmptyCheck` | a `Check:` line with nothing after it |
| `ExistsWithoutPath` | `Check: exists` with no path after it |
| `BadCheck` | an `exists` check whose path is invalid (the cause in the error) |

## Comparing two versions

Two plans are compared step by step, **by ID and never by text**: a step that keeps its ID is the same step, whatever
its title says, and a title it takes on is reported on its own. `Plan::compare` gives five things:

- the steps **added** — their IDs are in the newer version and were not in the older one;
- the steps whose **state changed**, with the state before and after;
- the steps that **disappeared** — the older version had their ID and the newer one does not. A step is never to
  disappear: the answer to it is to give it up (`[-]`) with its reason, and a comparison that reports one is telling
  the reader that the plan broke this rule;
- the steps whose ID the newer version uses for **another title**;
- by `is_empty`, whether none of these happened, and by `loses_a_step`, whether a step disappeared or its ID got
  another title.

## The daemon and the plan

**Read and kept.** At the end of every run of a task — whatever its role and however the run ended — the daemon reads
`.agent/plan.md` of the task's worktree and keeps what it found in the history ([`history.md`](history.md)): a version
of the plan, as written, when it differs from the task's last one; a missing file; a file that does not parse, with the
error. An unchanged plan makes no new record. Correction prompts and checkpoint messages explain the existing rule
and, for a fault on one line, include its number and quote that line. A trailing slash, such as `Files: docs/`, names the
path and explains that it must name a file, not a directory. The gate refusal text and the accepted path syntax,
including globs, are unchanged.

**The plan belongs to the item.** A task that works through several items one after the other keeps one
`.agent/plan.md`, but the plan is judged within one item. The first run of a task for another item — the next item of a
member, or the next part of a split item — is a first plan: the daemon does not compare it with the versions of the
item before, so a step that item had and this one does not is not a lost step, and the send-backs already spent and a
"go on" the human gave in the item before start again from zero. The versions of the item before stay in the history.
The run is told so in its prompt. When the harness seeded worker steps, it instead tells the run to keep
stage 1 and extend that plan. A run that goes on with the same item keeps the count: a fix pass, a send-back, a run
after an answer, a new session, a take-over and a restart of the daemon. A coordinator, whose runs list all the rounds it
has open, is never taken to start another item while its rounds only grow. A step is also not reported as renamed when
an earlier version of the same item gave its ID that title: restoring the title a send-back asked to change is no rename.

## Judging done steps

After reading the plan at every run's end, the daemon judges steps marked done, for every role and outcome,
including tasks created before plan enforcement. It judges a newly done step, a changed step (title, check, files
or notes), a previous mismatch, or a step with no previous judgement. An unchanged confirmed or declared step is
not checked again. Steps to do, in hand or given up are never judged.

| Check | Settlement in this release |
|---|---|
| no `Check:` line | `declared` |
| `reviewer` | `declared`; a later item will connect a reviewer's verdict to a step |
| `exists PATH` | `confirmed` when a file or directory resolves inside the task's worktree; `mismatch` when absent, inaccessible, or resolving outside it |
| a command | `confirmed` when the command exits with `0` within `[plan] check_seconds`; `mismatch` when it exits non-zero, is ended by a signal, runs past `check_seconds`, or cannot be started; `declared` when `check_seconds = 0` or when it runs past `check_seconds` while its last output lines are only Cargo build lines (reason `not judged: the build ran past <N> seconds; the gate judges the commit`) or the command matches a prefix in `[plan] check_refuse` |

Existence checks use asynchronous filesystem operations and follow symlinks only to targets inside the worktree.
The runtime provides `execute_command_check` for executing command checks in the task's worktree with agent environment
variables, closed stdin, complete output logs saved to `tasks/<task>/checks/<run_id>/<step_id>.log` (with trailing
lines lossy-decoded as UTF-8 for diagnostic notices), and a timeout set by `[plan] check_seconds` (default 120; `0` disables
commands and keeps them declared; commands matching prefixes in `[plan] check_refuse` are refused and declared). In the
running daemon, the command of a done step runs in the background when its run ends: one batch per run, the commands of a
batch one after another, with the agent's environment (its secrets, `PATH`, `AGENTS_HOME`, `CARGO_INCREMENTAL` from `[build]`, and commit identity; the
notification secrets are not given, nor the CLI's own variables or the commit guard hooks). While a batch runs the
daemon serves its requests; the run is finished with the plan's decision when the batch ends. The process group ID and kernel start time of the
running command are recorded in `tasks/<task>/checks/running` (`<pid> <start_ticks>`) and removed when it ends: a daemon that stops ends it, and
a daemon that starts after a crash ends the group the record names when its start time still matches. While command checks or plan settlement run for a
finished CLI run, `state.json` keeps the unsettled finished run on the task's member (`running_check`, saved before the batch starts): a daemon that
restarts ends any leftover check process group first, re-runs any check not yet judged in `history.db` for that run (each command's judgement is persisted before the next command starts), and
settles the finished run once without starting a second CLI run or writing a duplicate judgement.
Each judgement records the task, run, step ID, check, state, reason, output path, and duration in
[`history.db`](history.md#step_judgements).
Judgements are acknowledged by the history writer before run settlement continues.

`agent status <task>` and `agent status <round>` show the plan's step marks and the settlement of done steps,
for example `[x] 1.1 Write the guide (confirmed)` or `[x] 1.2 Add images (mismatch: …)`.
The daemon serves cached snapshots so status requests do not read plans or SQLite. A task without a readable
plan keeps its previous status format.

## Enforcing the plan

**Sent back.** A run of a role named in [`[plan] roles`](configuration.md#plan) (default: solo, member, coordinator)
that ends `STATUS: DONE` goes back to the same agent, in the same session, when its plan says it is not done. There are
the following reasons, each with its own text of the catalog (`prompts/harness/run/plan-*.md`):

| Reason | When | The agent is told |
|---|---|---|
| missing | there is no `.agent/plan.md` | to write it, with every step marked as it is |
| unreadable | it does not parse | the error with its line, as the table of [Errors](#errors) gives it |
| worker step dropped | a step actually seeded from the task file no longer has its original number and title | "Step 1.2 came from the task file: keep it, or give it up with `[-]` and the reason", then the title the harness seeded for it, to copy word for word |
| lost step | a step that any version kept from an earlier run had is gone, or its ID names another step than in the newest of them — so the same plan handed in again after a send-back for a lost step goes back again | the step IDs, each with the title the last version that had it gave it (kept in the state with the send-back, as `lost_titles` of the plan keeping), and that a step is given up, never deleted |
| unfinished | a step is to do (`[ ]`) or in hand (`[>]`) | the step IDs, and to finish them or give them up with a reason |
| no requirement | a step that is not given up has no `For:` line, or names a requirement the item does not have | the step IDs of each kind and the requirements the item has |

Seeded worker steps are checked before lost steps, unfinished steps and requirement ties, including at the end of
the first run, before any earlier plan snapshot exists. A run that ends otherwise than `STATUS: DONE` is not judged;
a step dropped while the holder sleeps is never given to a worker, and is sent back at the run that reports `DONE`.
Keeping the original number and title preserves the step;
`[x]` or `[-]` with a reason satisfies it, while `[ ]` and `[>]` remain unfinished under the usual policy. The
obligation survives daemon restarts. It ends when the task moves on to another item: a later return to an earlier
item seeds nothing, and dropped steps of that item are not checked. An existing plan that the harness never seeded
has no such obligation, even when the item's task file declares worker steps. The normal bounce limit and human
release still apply.

The "no requirement" send-back is for a task of an item whose first run started under numbered requirements (the marker
`requirements_tied` of its plan in `state.json`). A task whose first run started before is checked only once a step of its plan has a
`For:` line; a plan with no `For:` line, written before this rule, reads as before: its steps count as "not tied to a
requirement". The task-file worker steps the harness seeds into stage 1 are the task author's and need no `For:` line: a
step is one of them when its number and title are the seeded ones (#1115).

**Commits name their step.** In the worktree of a lead, a member or a solo agent whose plan has `For:` lines, the commit
hook (`agent guard-commit`, [`docs/architecture.md`](architecture.md)) refuses a commit whose message has no `Step: N.M`
line of its own naming a step of the plan, and tells the agent what to add (`prompts/harness/run/commit-refused-step.md`).
`RED:`, `GREEN:`, `TEST-FIX:` and merge commits name a step as well; commits the harness makes itself are not checked. The message ends
with the trailer: the last paragraph holds trailers only (`Token: value`, a folded value may go on indented), so a `Step:` line that
the body goes on after is none. What `git commit -v` shows under its scissors line is not part of the message. Git runs the hook only for the commits it asks a message
for — a plain cherry-pick, revert or rebase replays commits without it, and the agent is asked where it makes the commit itself
(the resolution of a conflict, a reworded commit).

A run that ends with another status is recorded and never sent back for its plan. **A coordinator** also ends a turn
with `STATUS: DONE` after it integrated one member while others work: its `DONE` is judged by its plan only when no
item of its team waits to be given or is with a member still working on it (a member that waits after a `DONE` has
handed its item over); until then its steps for the other items are not a fault. A task is sent back at most
`[plan] bounces` times in a row: once a run's plan is accepted at `DONE`,
the next send-back (for example in a fix pass after review) starts a new count, and send-backs the human granted
before no longer count (default 3; `0` sends nothing back and still records the plan). The count is kept in
`state.json` with the task ([`state.md`](state.md)), and so is the reason of a send-back until the next run starts: a
restart of the daemon loses neither.

**A failed step check.** A run that ends done while a step it marked done fails its check (a `mismatch`, see above) is
sent back with that step: the correction names the step, its title, its check, the reason and the last lines of the
check's output (at most 40). It counts against `[plan] bounces` like any other send-back. When an unfinished or lost-step
plan fault and a mismatch come together, the run goes back once with both corrections (consuming one bounce of
`[plan] bounces`). A run that ends another way, a role outside `[plan] roles`, a task created before plans, and a task
created before the daemon first ran step judging (`#163`, without the `plan_judging` marker) are never sent back for a
mismatch.

**A refused gate command.** A step whose check is `[plan] check_refuse` (the gate) stays `declared`, and the next run is
told once, in its prompt, that the gate is never a step's check. The notice is kept in the task's plan in
`state.json` until a run starts with it; a run that is started after a restart gets it only if it was not yet started.

**The human, after the limit.** A run that ends done against its plan once more is not sent back: the daemon writes
the task's next questions file itself, quoting what the agent was told the last time, and the human is told as for any
questions. Two answers: `a)` (or `ok`) goes on as it is — the plan is released and the task is never sent back for it
again; any other answer sends the run back once more, granting and counting one more send-back. Either way the task
goes on with the answers, as after any questions; with `a)` the agent's next `STATUS: DONE` is taken as it is.

**Who is told.** The first prompt of a task gets the rules of the plan — write it before the first change, keep one
step in hand, mark a step done when it is, give a step up with its reason instead of deleting it, and the form with an
example (`prompts/harness/run/plan.md`) — when its role is in `[plan] roles` and `bounces` is above 0: the harness asks
for a plan where it holds runs to one.

**Never sent back:** a role outside `[plan] roles` (a worker, a reviewer, an investigator — none needs a plan, and one
it writes is recorded all the same), and a task created before the daemon first ran this version (0.35.0): its agent was
never told. Such a task has no `plan` field in `state.json`; every task made since has one. **Going back** to 0.34.0
after this version made a task is not possible as it is: 0.34.0 refuses a member with a `plan` field (a member's fields
are strict) and a history of version 13 (newer than it reads); keep a copy of `state.json` and `history.db` from before
the upgrade to go back.

**Not in the delivery.** The plan is the task's working file. When the daemon makes the worktrees of a team, it adds
`/.agent/plan.md` to the repository's `info/exclude`, which every worktree shares, so `git add -A` does not take it. A
plan committed all the same (`git add -f`) is taken out of the branch at the end of the run of a solo agent, a
coordinator or a member, by a commit of the agent's identity, "Keep the plan out of the delivery"; the file stays in the
worktree. The pull request, the checks before the review and the count of changed lines therefore never see it. The commit
moves the tip past the gate the run recorded, so the gate is to be run again before the round goes on, as for any
commit after a gate. With other changes staged the daemon leaves the branch as it is and the plan stays in it. A
repository whose base branch tracks `.agent/plan.md` itself keeps it: the daemon never takes it out of a branch then
(the decision is logged), and every task branch has the repository's file.

## The three examples

Each example below is a file of `crates/agent-core/tests/fixtures/` and a test there reads this page: the fenced
`text` block of each example appears here as it is in the fixture, and both parse.

### A code change

```text
Make the validator refuse empty names, and say which line of a settings file is wrong.

1. Parse
[x] 1.1 Read the settings into a typed value
    Files: crates/settings/src/parse.rs
    The parser returns a value whose fields cannot be invalid.
    Check: cargo test -p settings parse
[>] 1.2 Report the line of a bad value
    Files: crates/settings/src/parse.rs, crates/settings/src/parse/tests.rs
    The error carries the line, not only the value.
    Check: reviewer
2. Publish
[ ] 2.1 Raise the crate's version and say what changed
    Files: Cargo.toml, Cargo.lock, WhatsNew.md
    Check: cargo test -p settings --locked
[ ] 2.2 Run the gate on the final commit
    Check: make gate
```

### A document

```text
Write the operator's guide for the new daemon settings: one page a reader can follow from a fresh checkout to a
running daemon.

1. Draft
[x] 1.1 List the questions a new operator asks
    Check: reviewer
[>] 1.2 Write the walkthrough
    Files: docs/operator-guide.md
    One section per question, each with the commands to type and what they print.
    Check: exists docs/operator-guide.md
[ ] 1.3 Check every command on a fresh machine
    Files: docs/operator-guide.md
    Check: reviewer
2. Review
[ ] 2.1 Have somebody who did not write it follow it
    Check: reviewer
[-] 2.2 Translate it into German
    The human asked for English only for now.
    Check: reviewer
```

### A set of images

```text
Make the six screenshots of the dashboard the README shows, in the dark theme and at 1440 pixels wide.

1. Capture
[x] 1.1 Start the dashboard from the example configuration
    Files: config/agents.example.toml
    Check: exists config/agents.example.toml
[>] 1.2 Capture the six screens
    Files: docs/images/dashboard.png, docs/images/dashboard-teams.png, docs/images/dashboard-rounds.png, docs/images/dashboard-history.png, docs/images/dashboard-notebook.png, docs/images/dashboard-settings.png
    No window border, no cursor, the same browser window each time.
    Check: reviewer
[ ] 1.3 Check the text on each image is readable without zooming
    Check: reviewer
2. Publish
[ ] 2.1 Put the images in the README next to what they show
    Files: README.md, docs/images/dashboard.png, docs/images/dashboard-teams.png
    Check: reviewer
```

With history disabled or unavailable, checks still update the current in-memory status. Their settlements cannot survive a restart, so recovery shows the plan without a durable settlement and the next run judges it again. Any judgement write failure is logged through the existing history diagnostics; the task continues with its in-memory settlements.

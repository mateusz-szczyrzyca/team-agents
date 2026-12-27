# The history of the Rust `agent`

The state file says what is; the history says what happened. It is one SQLite database, `history.db` in `AGENTS_HOME`,
written by the daemon and read by anyone: who was chosen and how, every prompt, every step and change of every run. The
state file (`state.json`), the questions files, the worktrees and the files of a gate's output stay where they are
([`state.md`](state.md), [`architecture.md`](architecture.md)).

This page is the reference of the schema — the checkpoint after item 8.4 of the plan: read it, then ask the database of
one round with `sqlite3` (the queries are below). The schema is expensive to change once an installation has a history.
The pinned text of the schema is [`history.schema.sql`](history.schema.sql); a test compares it with a fresh database.

The records are the types of [`agent_core::history`](../crates/agent-core/src/history.rs), the schema and its migrations are in
[`schema.rs`](../crates/agent-runtime/src/history/schema.rs) (the one module with `CREATE TABLE`), the writer, the database and
the reader in [`agent_runtime::history`](../crates/agent-runtime/src/history.rs); the daemon and the run engine record.

## What is recorded

Each record has its time. Everything is keyed by its team and, where it has one, its round.

| Record | When | Tables |
|---|---|---|
| a **team** starting | `agent run` is carried out: the task list as given, the repository and its base branch, the merge mode, and the **plan** — every participant with its role and how it got it | `teams`, `plan` |
| a **round** opening | an item is given to a member for the first time (and for each item given when the team starts), or a list without items starts: the item in full — title, description, expected result, checks — or the brief | `rounds` |
| a **run** starting | the owner makes the run ready: its task, agent (name, tier, CLI, model), role and rounds; why it starts; the whole prompt; the worktree, the branch; the session | `runs`, `run_rounds` |
| the **launch** of its process | the engine starts the CLI: the command line the CLI saw, the directory, the commit the worktree was at, the *names* — never the values — of the environment variables the daemon set | `launches` |
| a **step** | every event of the CLI's output, as the activity log gets it: a message, a command, a file edit, a bus call, another tool call, an error, information about the run, and a control of the human used while the run goes — numbered in the run | `steps` |
| a **session** observed | a CLI announces a session that differs from the one already known; the original launch session remains in `runs.session` | `run_sessions` |
| the **end** of a run | how it ended, the agent's final message whole | `run_ends` |
| what a run **changed** | the process is gone: from git, the commits between the two heads (hash, subject, author time), the files that differ (added, deleted, modified, renamed from where; lines added and removed; binary or not), and what it left uncommitted in the worktree | `run_changes`, `commits`, `changed_files` |
| an **event** of a round | a gate, the checks before a review, a pull request opened, pushed, marked ready, reviewed, approved, merged, handed to the human or closed, a fix pass, a question asked or answered, a control of the human, a notification, the end of a round or of a team — each with its time, team and rounds, see [Events](#events) | `history_records` |
| the **daemon's own log** | what the daemon did, what went wrong, and why a decision was taken ([`log.md`](log.md)) | `daemon_logs`, `daemon_log_rounds` |

Every domain record above, whatever its kind, also has a row in the **ledger** (`history_records`, with `history_record_rounds`):
its place in the order everything was written in, its time, its team and the rounds it belongs to. The story of a round
is made from the ledger ([`log.md`](log.md)).

**Not here** (later items of the plan): questions to the history, search and what is deleted
and when (8.7); tokens (11.1).

### Why a run starts

`runs.why` is one of these; the columns beside it say more:

| `why` | The run starts because | More |
|---|---|---|
| `first_run` | it is the first run of the task | |
| `item` | the task is given an item (a member, or a solo agent's next item) | `why_item` |
| `wake_up` | a message or a board item woke the task | |
| `request` | a worker serves a request | `why_asked_by`: the run that asked (its task's latest run when the request was served) |
| `fix_pass` | the reviewers asked for changes and the lead fixes | `why_pass`: the number of the fix pass of the item, from 1 |
| `second_opinion` | an investigator checks one disputed blocker | `why_pr`; `why_pass`: the fix pass requesting the opinion |
| `review` | a reviewer reviews a pull request — also again after a fix pass | `why_pr`; `why_pass`: how many fix passes the item had when the review was asked, `0` for the first |
| `ask_human` | the fix passes are used up and the lead puts the question to the human | |
| `verdict_missing` | a reviewer's report had no verdict and is asked for again | |
| `checks` | the checks before a review sent the round back or put a question to the human | |
| `answers` | the human answered the task's questions | |
| `resumed_by_human` | the human stopped the task and let it go on (`agent resume`, `unpause`) | |
| `turn_limit` | the preceding run exhausted its turn budget; this run resumes that session | |
| `continuation` | the task goes on after a restart of the daemon, a hang or a limit | |

### How a participant got its role

`plan.how`: `named` (on the command line, nothing else decided the role: a solo agent, a member), `named_by_flag`
(`--coordinator`), `named_by_line` (the `Coordinator:` line of the task list), `drawn` (the coordinator, drawn at random
among `drawn_among`: the investigators of the team, or when it has none every agent that takes items), `configured_order`
(a worker: it serves requests in the order of the configuration). The flag wins over the line.

## The file

`history.db` is a SQLite 3 database (3.54, built into the binary: `rusqlite` with `bundled`). It is **append only**: the daemon
inserts and never deletes a row (item 8.7 decides what is deleted, and when), and the only column it ever updates is
`history_records.at` of a `changes` row when its `run_ends` row is written after it (`run_changes` has no timestamp of its own,
so its ledger row starts with `runs.at` and takes `run_ends.at` once the end is recorded). Its pragmas:

| Pragma | Value | Why |
|---|---|---|
| `journal_mode` | `WAL` (kept in the file) | a reader never waits for the writer and sees a whole snapshot |
| `synchronous` | `NORMAL` | in WAL mode a crash may lose the last commits, never corrupt the file |
| `foreign_keys` | `ON` (each connection of the writer) | the rows of one record hold together |
| `busy_timeout` | 5 seconds | a person with `sqlite3` open does not make the writer lose a batch at once |
| `user_version` | the version of the schema, `39` | forward-only migrations (below) |

Every ordinary table is `STRICT` (FTS5 manages its virtual and shadow tables): a column holds the type it says. The `CHECK`s of the schema repeat the rules of the typed records
(a step of the kind `message` has a text and no path), so a row that something else wrote is refused by SQLite or, if
the checks were switched off, by the reading API.

Foreign keys join the rows of **one record** (a run and its steps, a team and its plan). `team`, `task` and `round` in
`runs` and `rounds` are plain columns: a history that starts after its team did — the file was deleted, the daemon was
upgraded in the middle of a team — records what happens from then on, and a query joins by the ID.

### Times, IDs and texts

- **Times** are UTC text with nine digits of a second: `2026-11-14T08:13:10.000000000Z`. They sort as times and read back
  as the same `Timestamp`. Two rows of the same time are in the order they were written: `rowid` for `runs` and `rounds`,
  the number (`n`, `position`) for the rest.
- **IDs** (`team`, `round`, `task`, `run`) are the text the state has: `team-20261114-081310-k3x9`. A commit is its 40 or 64
  hexadecimal digits.
- **Texts** that a model or a person wrote are cut at `[history] max_text_bytes` (default 1 MiB) at a character boundary,
  and the `cut` column of their row names the fields that were cut — comma separated, sorted, `''` when none: `'prompt'`.
  A text of exactly the limit is kept whole. The fields are: `teams.task_list`; `rounds.title`, `description`,
  `expected_result`, `checks`, `brief`; `runs.prompt`; `launches.args` (each argument); `steps.text`, `path`, `tool`,
  `detail`; `run_ends.final_message`; `commits.subject`.
- **Lists** (`plan.drawn_among`, `launches.args`, `launches.env_names`) are JSON arrays of texts.

## Tables

### `teams`

One row for each team started: its task and how it was asked for.

| Column | Type | Meaning |
|---|---|---|
| `team` | TEXT, key | the team's ID |
| `at` | TEXT | when it started |
| `repo` | TEXT | the repository, as `[repos.NAME]` of `agents.toml` |
| `base_branch` | TEXT | the branch the team's branches start from |
| `merge_mode` | TEXT | `autopilot` or `no_merge` (`--no-merge`) |
| `task_list` | TEXT | the task list as it was given |
| `cut` | TEXT | the fields that were cut |

### `plan`

Every participant of a team: who, in which role, how it got it. Key `(team, position)`, `WITHOUT ROWID`.

| Column | Type | Meaning |
|---|---|---|
| `team` | TEXT | the team (foreign key to `teams`) |
| `position` | INTEGER ≥ 1 | the place on the command line: `agent run a b c` has `a` at 1; the agents named on the command line are this table in this order |
| `agent` | TEXT | the agent's name |
| `role` | TEXT | `solo`, `coordinator`, `member` or `worker` |
| `how` | TEXT | how it got the role: `named`, `named_by_flag`, `named_by_line`, `drawn`, `configured_order` |
| `drawn_among` | TEXT, JSON array | for `drawn`: the candidates, in the order named; `NULL` otherwise |

### `rounds`

One row for each round opened: one team's work on one item, from its start to its merge.

| Column | Type | Meaning |
|---|---|---|
| `round` | TEXT, key | the round's ID |
| `team` | TEXT | its team |
| `at` | TEXT | when it opened |
| `item` | TEXT | the item's number (`1.1`); `NULL` for the one round of a list without items |
| `title`, `description` | TEXT | the item's title and what to do; `NULL` without an item |
| `expected_result`, `checks` | TEXT | the reviewers' standard and what anyone can run; `NULL` when the item has none |
| `brief` | TEXT | the brief of a list without items; `NULL` for an item |
| `cut` | TEXT | the fields that were cut |

### `runs`

One row for each run: what the owner decided when it made the run ready. Its process is in `launches`, its end in
`run_ends`, its changes in `run_changes`.

| Column | Type | Meaning |
|---|---|---|
| `run` | TEXT, key | the run's ID |
| `team`, `task` | TEXT | the team and the task of the run |
| `at` | TEXT | when it started |
| `agent` | TEXT | the agent's name |
| `tier` | TEXT | `normal`, `worker` or `investigator` |
| `cli` | TEXT | `claude`, `codex`, `gemini` or `opencode` |
| `model` | TEXT | the model, `NULL` for the CLI's default |
| `role` | TEXT | the role of the task: `solo`, `coordinator`, `member`, `worker`, `reviewer`, `investigator` or `security` |
| `why` | TEXT | why it starts; see "Why a run starts" |
| `why_item`, `why_asked_by`, `why_pass`, `why_pr` | TEXT, TEXT, INTEGER, INTEGER | the details of `why`; `NULL` where the reason has none |
| `prompt` | TEXT | the whole prompt |
| `worktree` | TEXT | the worktree the CLI runs in |
| `branch` | TEXT | the branch the worktree is on |
| `session` | TEXT | the session the run begins with, when it is known before the CLI starts (a resumed one; a Claude Code session the harness names) |
| `cut` | TEXT | the fields that were cut |

A pool worker's run has `role = 'worker'`, `why = 'request'` and the requester's team.

### `run_sessions`

Sessions learned from CLI output are appended immediately, including notifications that have no activity event.
Repeated notifications of the same session are recorded once; a changed session gets the next number.

| Column | Type | Meaning |
|---|---|---|
| `run` | TEXT | the run; foreign key to `runs.run` |
| `n` | INTEGER | positive observation number within the run |
| `at` | TEXT | time of observation from the injected clock |
| `session` | TEXT | validated CLI session identifier |

The primary key is `(run, n)`; the table is `STRICT, WITHOUT ROWID`. Query a run's observations with
`SELECT n, at, session FROM run_sessions WHERE run = :run ORDER BY n;`. The initial session remains in `runs.session`; an echo of the session supplied at launch is not a new observation.

### `history_records` and `history_record_rounds`

The ledger, added by migration `3`: one row for every record, in the order it was written. The row of a record that has
tables of its own (everything above) says which record it is, and its tables hold the values; the row of an event holds
the event, as JSON.

#### `history_records`

| Column | Type | Meaning |
|---|---|---|
| `sequence` | INTEGER, the rowid | the place in the order of writes, counted from 1 over the whole history; what orders records of the same time |
| `kind` | TEXT | the keyword of the record: `team`, `round`, `run`, `launch`, `step`, `run_end`, `changes`, `session`, or of an event ([Events](#events)) |
| `key` | TEXT | what makes the record the same record when it is written twice (a run's ID, `run/n` for a step or a session, `pr 7` for a pull request); `NULL` for an event that can happen again |
| `at` | TEXT | when the record happened, as the other columns of time; for `changes`, when the run ended |
| `team` | TEXT | the team the record belongs to |
| `payload` | TEXT | the JSON of an event; `NULL` for the records that have tables of their own |
| `cut` | TEXT | the fields of the payload whose text was cut; empty when there is no payload |

`kind` is one of the keywords; a `payload` is present exactly for the kinds of events, is a JSON object, and its `event`
member is the `kind`; a record is the same record when `(kind, team, key)` is: the unique index `history_records_by_key`
refuses the second one and the writer does not write it. The table is `STRICT`.

#### `history_record_rounds`

The rounds a record belongs to, oldest first. Key `(sequence, position)`; `UNIQUE (sequence, round)`.

| Column | Type | Meaning |
|---|---|---|
| `sequence` | INTEGER | the record (foreign key to `history_records`) |
| `position` | INTEGER ≥ 1 | its place in the list |
| `round` | TEXT | the round |

A round opening belongs to its round; the records of a run — its start, launch, steps, sessions, end and changes — to the
rounds the run works for; an event to the rounds it names. The start of a team belongs to no round: the story of a round
prints it as the round's team.

### `run_rounds`

The rounds a run works for, oldest first. Key `(run, position)`; `UNIQUE (run, round)`: a run names a round once.

| Column | Type | Meaning |
|---|---|---|
| `run` | TEXT | the run (foreign key to `runs`) |
| `position` | INTEGER ≥ 1 | its place in the list |
| `round` | TEXT | the round |

### `launches`

How the engine started the process of a run. One row for each run whose process started.

| Column | Type | Meaning |
|---|---|---|
| `run` | TEXT, key | the run (foreign key to `runs`) |
| `at` | TEXT | when the process started |
| `program` | TEXT | the program, as it was run |
| `args` | TEXT, JSON array | its arguments, in order: what the CLI saw. The prompt is one of them, unless it travelled in a file |
| `working_dir` | TEXT | the directory it ran in: the worktree |
| `head` | TEXT | the commit the worktree was at when the run started; `NULL` when git could not say |
| `env_names` | TEXT, JSON array | the names, sorted, of the environment variables the daemon set — `AGENTS_HOME`, `PATH`, the variables of `[agent_env]` of `secrets.toml`. **Never their values** |
| `prompt_in_file` | INTEGER | `1` when the prompt was too long for a command line and travelled in a file (`runs.prompt` has it whole; the last argument points to the file) |
| `cut` | TEXT | the fields that were cut |

### `steps`

Every step of a run, in order. Key `(run, n)`, `WITHOUT ROWID`. A step has the columns of its kind and no others.

| Column | Type | Meaning |
|---|---|---|
| `run` | TEXT | the run (foreign key to `runs`) |
| `n` | INTEGER ≥ 1 | the step's number in the run: 1, 2, 3, … A missing number is a record that was lost |
| `at` | TEXT | when it was seen |
| `kind` | TEXT | see below |
| `text` | TEXT | `message`, `command`, `error`, `info`: the text, the command line, the error, the information |
| `path` | TEXT | `file_edit`: the file, as the CLI names it |
| `tool`, `detail` | TEXT | `bus_call`, `tool_call`: the tool and, in `detail`, the arguments of a bus call or what another tool is asked to do |
| `action`, `client`, `login` | TEXT | `control`: what the human did (`stop`, `pause`, `unpause`, `resume`, `say`, `renew`), through which client (`cli` or `dashboard`) and, for the dashboard, the Tailscale login |
| `text` (of a `result`) | TEXT | `result`: the call, shortened to a line, so that the result tells which call it is |
| `detail` (of a `result`) | TEXT | `result`: the first line of the error or output of a failed call, when the CLI gave one |
| `call` | INTEGER ≥ 1 | `result`: the number `n` of the step that shows the call |
| `outcome` | TEXT | `result`: `ok` or `failed` |
| `exit_code` | INTEGER | `result`: the exit code of a command, only when the CLI recorded one (Codex does; the others do not, and the column stays empty) |
| `duration_ms` | INTEGER ≥ 0 | `result`: how long the call took in milliseconds, only when the CLI recorded it |
| `cut` | TEXT | the fields that were cut |

`kind`: `message`, `command`, `file_edit`, `bus_call`, `tool_call`, `error`, `info` (the model and the end of the run),
`control` and `result` (how a command or a tool call ended: a step of its own, with the next number of the run when the CLI
records the end, so a call that is still going has no result yet and one that never ends never gets one; a history
written before version 62 has none and its steps read as they did). A control used while a run goes (a stop, a pause, a `say`) is a step of that run; one used on a task that has no
run going (a resume, an unpause) is in the activity log of the task, not in a run.

### `run_ends`

How a run ended: what the owner recorded. A run the daemon did not see end — it was killed with `SIGKILL` — gets its row
when the next daemon finds it going and ends it with no status.

| Column | Type | Meaning |
|---|---|---|
| `run` | TEXT, key | the run (foreign key to `runs`) |
| `at` | TEXT | when it ended; never before `runs.at` |
| `how` | TEXT | `reported` (the agent's last line was `STATUS: …`), `no_status`, `quota_exhausted`, `rate_limited`, `turn_limit` (the CLI turn budget), `hung` (the watchdog), `stopped` (the human or harness; see `run_stop_causes`) |
| `outcome` | TEXT | for `reported`: `DONE`, `QUESTIONS`, `FAILED`, `SLEEPING` or `EXCLUDED` |
| `exit_code` | INTEGER | for `no_status`: the CLI's exit code; `NULL` when a signal ended it (or the daemon was killed) |
| `resets_at` | TEXT | for `quota_exhausted`: when the CLI says the quota is back, if it says |
| `final_message` | TEXT | the agent's final message, whole; `NULL` when the run ended without one |
| `cut` | TEXT | the fields that were cut |

### `run_stop_causes`

Why the harness stopped a run, recorded beside its `run_ends` row from migration 66 onward. A run without a row
was stopped by the human, ended otherwise, or was recorded before migration 66; upgrading does not invent a cause.
The task story, `agent debug` and failed investigations show a recorded cause as "stopped by the harness: <cause>".

| Column | Type | Meaning |
|---|---|---|
| `run` | TEXT, key | the run (foreign key to `runs`) |
| `cause` | TEXT | `commit_cut`, `round_overdue`, `lead_shift`, `swap`, `outside_round`, `silent_opinion`, `investigation` or `worker_seconds` |

`run_stop_causes`: `WITHOUT ROWID`.

### `run_usage`

What a run's stream told of its context and cost, written when the run ended. Kept outside the ledger, like judgements:
it is informational and does not enter the event order. One row for a run whose CLI told any of it; a run with no row
— every run of a history of version 20 or older — is "not told". Each figure is `NULL` where the CLI does not tell it:
nothing is estimated.

| `run_usage` column | Type | Meaning |
|---|---|---|
| `run` | TEXT, key | the run (foreign key to `runs`) |
| `first_context` | INTEGER | tokens of the context of the run's first model call; `NULL` when the stream does not show it |
| `last_context` | INTEGER | tokens of the context of the run's last model call; `NULL` when not shown |
| `tokens_written` | INTEGER | output tokens the model wrote over the run; `NULL` when any call does not tell it |
| `cost_usd` | REAL | the cost in US dollars the CLI reported; `NULL` when the CLI reports none |

Per CLI: Claude Code gives the context of each assistant message (input, cache read and cache creation) and the cost of
the run; opencode gives the tokens and cost of each step; Antigravity gives the tokens of each step; Codex gives the
output tokens of each turn and no context size, so its context is `NULL`.

`run_usage`: `WITHOUT ROWID`.

### `run_exits`

How a run's process ended, written when the process was gone. Kept outside the ledger, like `run_usage`: it is
informational and does not enter the event order. One row for each run whose process the engine saw end, whatever the
run reported — a run that said `STATUS: DONE` and exited with 1 has a row with code 1 — written once (the first write of a
run stays). A run that was cancelled has no row, since the engine stopped its process; a run of a history of version 41 or
older has none either, and reads as "not told". The row is expired with its run.

| `run_exits` column | Type | Meaning |
|---|---|---|
| `run` | TEXT, key | the run (foreign key to `runs`) |
| `code` | INTEGER | the exit code, when the process returned one; `NULL` when a signal ended it |
| `signal` | INTEGER | the number of the signal that ended the process; `NULL` when it returned a code |

Exactly one of `code` and `signal` is set: a row with both or neither is refused by the table, and by the reader.

`run_exits`: `WITHOUT ROWID`.

**Downgrade.** An older daemon refuses a history of version 43, as it refuses any history of a newer schema (`OpenError::Newer`,
`ReadError::Newer`). Keep a backup of `history.db` before upgrading if you may return to an older daemon.

### `run_changes`, `commits` and `changed_files`

What a run changed, read from git when its process was gone — also for a run that was stopped. One row of `run_changes` for
each run whose worktree git could read.

| `run_changes` column | Type | Meaning |
|---|---|---|
| `run` | TEXT, key | the run (foreign key to `runs`) |
| `head_before` | TEXT | the commit the worktree was at when the run started (`launches.head`); `NULL` when unknown |
| `head_after` | TEXT | the commit it was at when the process ended |

Between two heads: the commits `head_before..head_after` and the files that differ. Without `head_before` nothing is known
between the heads, and both are empty.

`commits`: key `(run, n)`, `WITHOUT ROWID`.

| Column | Type | Meaning |
|---|---|---|
| `run` | TEXT | the run (foreign key to `run_changes`) |
| `n` | INTEGER ≥ 1 | the order, oldest first; a merge after the commits it brought in |
| `hash` | TEXT | the commit |
| `subject` | TEXT | the first line of its message |
| `authored_at` | TEXT | when it was authored |
| `cut` | TEXT | the fields that were cut |

`changed_files`: key `(run, scope, path)`, `WITHOUT ROWID`.

| Column | Type | Meaning |
|---|---|---|
| `run` | TEXT | the run (foreign key to `run_changes`) |
| `scope` | TEXT | `committed`: differs between the two heads; `uncommitted`: the worktree has it and no commit does — a changed, new or deleted file, binary files included, files the repository ignores not |
| `path` | TEXT | the file, in the repository; for a deleted file, where it was |
| `change` | TEXT | `added`, `deleted`, `modified` or `renamed` |
| `renamed_from` | TEXT | for `renamed`: where it was |
| `is_binary` | INTEGER | `1` for a binary file: git counts no lines |
| `lines_added`, `lines_removed` | INTEGER | the lines it added and took away (a replaced line counts once in each); `NULL` for a binary file |

The files are read through an index of a scratch directory, so reading them changes nothing in the repository: the files of
`uncommitted` are changed or untracked files, with the lines counted by `git diff -M`. The snapshot disables configured
clean/process filters and filesystem monitors: it observes worktree bytes without running those external commands. A
repository whose clean filter transforms content can therefore show differences that its normal filtered `git diff` hides.

### `daemon_logs` and `daemon_log_rounds`

The daemon's own log, added by migration `4` ([`log.md`](log.md)): one row per logged event, with repeated identical
warnings coalesced into one row (`count` incremented, `first_at` kept at the earliest timestamp and `at` at the latest,
independently of enqueue order).

#### `daemon_logs`

| Column | Type | Meaning |
|---|---|---|
| `id` | INTEGER, key | the rowid in write order |
| `first_at` | TEXT | when the entry was first seen |
| `at` | TEXT | when the entry was most recently seen (`first_at <= at`) |
| `level` | TEXT | `error`, `warn`, `info` or `debug` |
| `module` | TEXT, nonempty | the Rust module that emitted the event |
| `event` | TEXT | the event keyword (`agent_core::log::LogEvent`) |
| `team` | TEXT | the team from the active span; `NULL` for a daemon-wide event |
| `task` | TEXT | the task from the active span; `NULL` when not in a task |
| `run` | TEXT | the run from the active span; `NULL` when not in a run (`run IS NULL OR task IS NOT NULL`) |
| `message` | TEXT | the redacted, truncated message |
| `fields` | TEXT, JSON object | the redacted, truncated structured fields |
| `count` | INTEGER ≥ 1 | how many times an identical warning happened (`1` for `error`, `info` and `debug`) |
| `cut` | TEXT | the fields that were cut (`message`, `fields`) |

#### `daemon_log_rounds`

The rounds a daemon log entry belongs to, oldest first. Key `(log, position)`, `WITHOUT ROWID`; `UNIQUE (log, round)`.

| Column | Type | Meaning |
|---|---|---|
| `log` | INTEGER | the log entry (foreign key to `daemon_logs`) |
| `position` | INTEGER ≥ 1 | its place in the list |
| `round` | TEXT | the round |

### `snapshots`

The snapshots of worktrees ([`architecture.md`](architecture.md), "Snapshots"): one row per snapshot a task's worktree got,
added by migration `12`. The daemon takes one of every task of an open round whose last run did not end when it starts;
`agent status <round>` shows the last one of each task. The commit that holds a snapshot is kept under
`refs/agents/snapshots/<round>/<task>/<n>` in the repository. The daemon keeps the newest `[snapshot] keep` (default `3`) of
each task in a round and removes the references of the older ones when it takes a new snapshot, and every one of a round
when the round is merged; migration `63` marks the row of a removed snapshot with when and why. The row stays: a record
that names a removed snapshot is a snapshot that was pruned, and `agent status` shows it so.

| Column | Type | Meaning |
|---|---|---|
| `round` | TEXT, key | the round the snapshot is kept under; a plain column, the round may be unknown to the history |
| `task` | TEXT, key | the task whose worktree is kept |
| `n` | INTEGER, key | the number of the snapshot among its task's, counted from 1 |
| `at` | TEXT | when it was taken |
| `commit_id` | TEXT | the commit that holds the snapshot's tree |
| `head` | TEXT | the head of the worktree the snapshot stands on (its parent) |
| `bytes` | INTEGER | the bytes of the files the snapshot holds |
| `pruned_at` | TEXT, optional | when the daemon removed the snapshot's reference; absent while the reference is there, and in every row written before migration `63` |
| `prune_reason` | TEXT, optional | why: `beyond_keep` (a newer snapshot of the task was taken and this was beyond `[snapshot] keep`), `round_merged` (the round was merged), `merged_earlier` (the round had been merged before this version; found when the daemon started); set with `pruned_at` |

The rows are not in the ledger: a snapshot is a fact about a worktree, not a happening of a round. A snapshot handed in
twice is one row: the key is the first write's.

### `plan_versions`

The versions of a task's plan ([`plan.md`](plan.md)) the daemon kept, and what it read when it read none. A row is
written at the end of a run of a task, when what was read differs from the task's last row: a version whose text is
the same as the last one is not written again.

| Column | Type | Meaning |
|---|---|---|
| `id` | INTEGER key | the order the versions were written in, counted from 1 |
| `task` | TEXT | the task whose plan it is |
| `team` | TEXT | the task's team |
| `run` | TEXT, nullable | the run at whose end it was read; `NULL` when the daemon read it outside a run |
| `at` | TEXT | when it was read |
| `kind` | `version` \| `missing` \| `unreadable` | a plan as written, a task with no `.agent/plan.md`, or a file that does not parse |
| `text` | TEXT, nullable | the plan as written, for `version` |
| `line` | INTEGER ≥ 1, nullable | the line of the fault, counted from 1, for an `unreadable` plan whose reader names one; `NULL` for a fault of the whole text, and for every other kind |
| `detail` | TEXT, nullable | what is wrong, in a line, for `unreadable` |

`(kind = 'version')` is exactly `text` not `NULL`, and `(kind = 'unreadable')` is exactly `detail` not `NULL`; only an
`unreadable` row has a `line`.

### `step_judgements`

The judgements of done plan steps ([`plan.md`](plan.md)) at the end of runs, added by migration `17`.
A row is written for every step judged at the end of a run. These rows are stored separately from the general
ledger and are available through `Reader::step_judgements` and `Reader::latest_judgements`.
The daemon waits for the history writer to acknowledge the transaction before settling the run.

| Column | Type | Meaning |
|---|---|---|
| `id` | INTEGER key | the order the judgements were written in, counted from 1 |
| `task` | TEXT | the task whose step was judged |
| `team` | TEXT | the task's team |
| `run` | TEXT, nullable | the run at whose end the judgement was made |
| `at` | TEXT | when the judgement was made |
| `step` | TEXT | the step identifier (e.g. item ID) |
| `state` | `confirmed` \| `declared` \| `mismatch` | the judgement result |
| `check_line` | TEXT, nullable | the check command or instruction line |
| `reason` | TEXT, nullable | explanation of the judgement, required for mismatch |
| `duration_ms` | INTEGER ≥ 0 | how long check execution took in milliseconds |
| `output_path` | TEXT, nullable | task-relative path to command-output file (e.g. `checks/<run_id>/<step_id>.log`); `NULL` when no output file was written |

## Indexes

| Index | On | For |
|---|---|---|
| `rounds_by_team` | `rounds (team, at)` | the rounds of a team, oldest first |
| `runs_by_team` | `runs (team, at)` | the runs of a team |
| `runs_by_task` | `runs (task, at)` | the runs of a task |
| `run_rounds_by_round` | `run_rounds (round, run)` | the runs of a round, and the prompts of a round |
| `history_records_by_key` | `history_records (kind, team, key)`, where `key` is not `NULL` | a record that is written twice is one record |
| `history_records_by_team` | `history_records (team, sequence)` | the records of a team, in the order of writes |
| `history_record_rounds_by_round` | `history_record_rounds (round, sequence)` | the records of a round |
| `daemon_logs_by_team` | `daemon_logs (team, id)`, where `team` is not `NULL` | the daemon log entries of a team |
| `daemon_logs_by_task` | `daemon_logs (task, id)`, where `task` is not `NULL` | the daemon log entries of a task |
| `daemon_logs_by_run` | `daemon_logs (run, id)`, where `run` is not `NULL` | the daemon log entries of a run |
| `daemon_logs_by_level` | `daemon_logs (level, id)` | the daemon log entries of a severity level |
| `daemon_logs_warn_coalescing` | `daemon_logs (event, team, task, run, message, fields, cut)`, where `level` is `warn` | indexed lookup of a repeated warning; the writer also compares its ordered round list exactly |
| `daemon_log_rounds_by_round` | `daemon_log_rounds (round, log)` | the daemon log entries of a round |
| `plan_versions_by_task` | `plan_versions (task, id)` | the plan versions of a task, in the order they were read |
| `plan_versions_by_team` | `plan_versions (team, id)` | the plan versions of a team, in the order they were read |
| `step_judgements_by_task` | `step_judgements (task, id)` | the step judgements of a task, in the order they were made |
| `step_judgements_by_team` | `step_judgements (team, id)` | the step judgements of a team, in the order they were made |

The key of each table is an index too: `WITHOUT ROWID` tables are stored in the order of their key.

## Events

An event is the payload of a row of the ledger: a JSON object whose `event` member is the `kind` of the row. The payload
is a format that old data must read: a name or a field of one is never changed, only added. The time of the record is
the time of the happening, the team is the team, and the rounds are the rounds the event is about (`team_ended` is
linked to every round of its team; a team-wide control or loss note when no round applies has none).

| `kind` | When | Fields of the payload | `key` |
|---|---|---|---|
| `gate` | a gate ran for a task; `at` is when it ended | `task`, `started_at`, `record` (`tree`, `result`: `head`, `finished_at`, `outcome`, `log`) | — |
| `checked` | the checks before a review found issues | `pr`, `head`, `issues` (a line each), `outcome`: `sent_back` (`pass`, `of`), `asked_human` (`reason`, `question`) or `allowed` | — |
| `pull_opened` | a pull request was opened | `number`, `branch`, `head`, `title`, `body` whole | `pr N` |
| `pull_pushed` | the branch was pushed | `pr`, `head` | `pr N head H` |
| `pull_ready` | the pull request was marked ready | `pr` | `pr N` |
| `review_asked` | a reviewer was asked | `pr`, `pass` (`0` is the first review), `head`, `reviewer`, `task`, optional `among` (the draw candidates) | `pr N pass P reviewer R` |
| `review_submitted` | a reviewer submitted | `pr`, `pass`, `reviewer`, `task`, `verdict`, `report` whole | `pr N pass P reviewer R` |
| `second_opinion_asked`, `finding_confirmed`, `finding_not_confirmed` | an assigned second opinion or its outcome | `pr`, `number`, `pass`, `by`, `why` | finding number, investigator and reason/evidence |
| `second_opinion_ended` | an unsuccessful independent assignment | `pr`, `number`, `pass`, `by`, `why`, `attempt` | finding, failed investigator, cause and assignment number |
| `finding_explained`, `finding_accepted`, `finding_rejected`, `finding_raised` | a lead explanation or verifier decision | `pr`, `number`, `pass`, `by`, `why` | finding number, actor and evidence |
| `fix_pass_started` | the reviews asked for changes | `pr`, `pass` (from 1), `of`, `findings` whole | `pr N fix pass P` |
| `pull_approved` | both reviews approved | `pr` | `pr N` |
| `pull_merged` | the pull request was merged | `pr`, `commit` (`null` when the remote did not say) | `pr N` |
| `pull_handed_over` | an approved pull request was left to the human (`--no-merge`) | `pr` | `pr N` |
| `pull_closed` | an approved pull request was seen closed without a merge while merging or watching `--no-merge` | `pr` | `pr N` |
| `question_asked` | a task asked the human | `task`, `number`, `text` whole | `task T questions N` |
| `question_answered` | the human, a supervisor or a run answered | `task`, `number`, `text` whole (every verdict), `via`, optional `by` (absent: the human) | `task T questions N` |
| `controlled` | the human, a supervisor or a run controlled a task or a team | `action`, `target`, `by`, `tasks` reached, optional `decided_by` (absent: the human) | — |
| `notified` | a notification was sent | `task`, `title`, `body` | — |
| `round_closed` | a round closed | `round`, `end` | `round R` |
| `team_ended` | a team ended | — | `team` |
| `checkpoint` | a point of a round to go on from, taken right after a step of the round or a local commit | `round`, optional `item`, `task` (the holder whose worktree it keeps), `job`, `tier`, `cause`, optional `pull_request`, optional `head` (the branch tip), `draft`, `phase`, optional `review_pass`, optional `fix_pass`, optional `snapshot` (the ref of the worktree's snapshot, `refs/agents/snapshots/<round>/<task>/c<n>`), optional `content` (`meant`, `done`, `left`: what is to be done, what is done per requirement and what is left; each list is cut at 40 lines; `done` starts with a `Totals: <commits> commits, <steps> steps` line and `left` with `Totals: <steps> steps, <findings> findings`; absent in a checkpoint of an older version) | — |
| `lost` | a record was refused by the database or could not be captured (starting head, changes, gate, questions file, event clock, daemon event) while the history could be written to | `what` (the `kind` of the missing record), `cause` (`write_disk_full`, `capture_head`, `capture_changes`, `capture_gate`, `capture_questions`, `capture_clock`, `capture_event`, ...), `detail`, optional `task` | — |

The `job` of a `checkpoint` is `item` (the checkpoints of a round's own work), `worker_request`, `review` or `investigation`; a record written before the jobs has no `job` and reads as `item`. The causes of a job are `request_started`, `request_checked`, `review_started`, `findings_written`, `investigation_started` and `investigation_answered`, besides `commit`, `run_ended`, `review_submitted`, `holder_changed` and `daemon_started`. Nothing of the schema changed: the record is JSON, and no migration was needed.

A `checkpoint` is read through the history's queries (`checkpoints_of_round`) and by the replacement of a holder; the told
story of a round does not print it, or the step it follows would be told twice after every step of the round.

For `checked`, an `allowed` outcome carries exactly the issues the human allowed, including when other issues in a
mixed answer were refused and sent back separately. A `review_submitted` is retained even when it arrives after its
review pass was already decided; it remains linked to that pass and round.

Free texts (`issues`, `title`, `body`, `report`, `findings`, `text`, `detail`) are cut at the limit and redacted like every text of
the history ([What is never in it](#what-is-never-in-it)); `cut` names the fields cut. The review `pass` of the payload
counts from `0`; the human text of a story counts review passes from `1`.

## Who decided: the `DecidedBy` type

Two history events record who made a decision: `QuestionAnswered.by` (who answered the questions) and
`Controlled.decided_by` (who decided to send a control command). Both are optional and omitted when the human decided,
so a human's row is byte for byte as it was before these fields existed, and an old row without the field reads as
`DecidedBy::Human`.

`DecidedBy` is serialized as an object tagged by `kind`:

- `{"kind":"human"}`: the human, from the command line or the dashboard
- `{"kind":"supervisor","name":"alpha"}`: a configured supervisor
- `{"kind":"run","task":"task-…"}`: a live run, on behalf of its own task

## What happens when the history cannot be written

Ordinary history records do not wait in the work path. The daemon is its one writer, on a thread of its own behind a queue of 4,096
records; it writes what is queued, up to 256 records in one transaction, and when a batch is refused it tries its records
one by one, so a record that cannot be written loses only itself.

When an ordinary record cannot be kept — the queue is full, the file or the disk cannot be written, the database cannot be opened —
the work goes on, the failure goes to the standard error of the daemon (the journal of the unit) **once for each cause**
(`queue_full`, `unavailable`, `capture_head`, `capture_changes`, `capture_event`, `write_disk_full`, `write_read_only`, `write_io`, `write_corrupt`, `write_refused`, `secret_identity`, …), the
records lost are counted, and `agent status` shows the count. A failed starting-head lookup counts one incomplete launch; a failed change snapshot counts one missing changes record. When history is unavailable, the engine counts the skipped changes record without running Git for it. Disabled history neither captures nor counts records.

Automatic idle removal is a required-write exception: before destructive work, `persist_log` waits for the writer
to commit the decision snapshot. This uses the existing redaction and transaction path and adds no schema version.
If enabled history cannot acknowledge the write, the team remains and its persisted refusal suppresses repeat
notifications until new activity. `[history] enabled = false` explicitly opts out. Ordinary run records continue
to use the nonblocking queue.

The human authorized a bounded capture exception for item `8.4`: before launching a CLI and after it exits, the engine
awaits a best-effort Git snapshot so a subsequent run cannot overwrite uncommitted changes before attribution. Each
boundary has one absolute `15`-second budget shared by all Git commands, including scratch-index commands and executable
startup retries. On timeout the process group is killed; reaping the leader has a separate `1`-second bound. A timeout
counts an incomplete launch or missing changes record and the run continues. Successful captures retain exact attribution.
These are cooperative runtime deadlines, not hard real-time guarantees for kernel scheduling or filesystem operations.
SQLite writes remain asynchronous and cannot hold up the run.

For example:

```text
history: not written: cannot open the history database "/home/you/agents/history.db": …; 12 records lost
```

| Situation | What the daemon does |
|---|---|
| `[history] enabled = false` | records nothing, loses nothing, `agent status` does not mention it |
| `history.db` is a directory, the home is read-only, the file is not a database | says so at its start, runs without a history; every record handed in is counted as lost |
| the database is of a **newer version** than the build writes | says so at its start, does not write to it (the file is left byte for byte as it was), runs without a history |
| the queue is full | drops the records that do not fit and counts them; goes on when there is room |
| a write fails (disk full, I/O error) | counts the records of the batch; the next batch is tried |
| a record the database refuses (a step of a run that has no row) | counts it; the others are written |
| the daemon is killed (`SIGKILL`) | what was queued is lost; the file opens, passes `PRAGMA integrity_check`, holds whole records only (a record or batch is one transaction); the next daemon records the end of the runs it finds going |

**Noting what is missing.** The count says how many records were lost, not where the gap is. A record the database refuses
when it is written alone (the writer tries the records of a refused batch one by one) or that could not be captured while the
history is writable (starting head, changes, gate, questions file, event clock, daemon event) is noted: the writer records a `lost`
event for it, with the kind of the missing record, the cause, what went wrong, and the team and rounds it belonged to — those of its
run, when the writer saw the run start. An unbuildable `fix_pass_started` uses `capture_event`, links to the task and round, and
says which daemon state was missing. A story prints the note in the place of the record (for `capture_head` and `changes`, inline on
the run's launch and `changes:` lines with the cause and detail). The note is a best effort: a record of a run the writer never saw
start has no place to be noted, a record dropped because the queue was full or held a credential is counted and not noted, and what
a history that cannot be written at all loses is not noted either. Waiting notes are tried separately after a successful write. A
transient failure keeps a note waiting (at most 256 of them); a note the history refuses permanently is dropped with a warning and a
cumulative dropped-note count so it cannot block later notes. The loss it described was already counted. A story then says what it
can see: a run that ended with no `changes: ...` and no loss note says `changes: not recorded`, a launch whose commit could not be
read and has no loss note says `unknown (git could not say)`, and a round with no pull request says so.

A history that starts after its team (a deleted `history.db`) loses the records that hang on a row it does not have — the steps
of a run that started before — and counts them.

## Versions and migrations

Migration `89` admits the `plan_check_not_judged` warn event alongside `round_nothing_woken`, preserving log IDs, round links, search entries and cursors. It adds no table or column.
Migration `88` admits the `round_nothing_woken` warning, preserving log IDs, round links, search entries and cursors. It adds no table or column.

Migration `87` admits the `verify_checkout_removed` info event while retaining the earlier log events, preserving log IDs, round links, search entries and cursors. It adds no table or column.
Migration `86` admits the `worker_deprioritised` and `worker_restored` info events, preserving log IDs, round links, search entries and cursors. It adds no table or column.
Migration `85` admits the `review_checklist_asked` and `review_checklist_ended` info events, preserving log IDs, round links, search entries and cursors.
Migration `84` admits the `gate_triage_asked` info event and the `gate_triage_not_asked` warn event, preserving log IDs, round links, search entries and cursors.
Migration `83` admits the `worker_result_rated` info event while retaining `owner_busy` and preserving log IDs, round links, search entries and cursors.
Migration `82` admits the `owner_busy` warn event while retaining `member_finished_repeat` and preserving log IDs, round links, search entries and cursors.
Migration `81` admits the `member_finished_repeat` info event while retaining `cli_settings_changed` and preserving log IDs, round links, search entries and cursors.

Migration `73` admits the `gate_lock_wait_expired` warn event; it preserves existing log IDs, round links, search entries and cursors.

Migration `79` admits the `gate_dropped` info event while retaining `gate_finished` and preserving log IDs, round links, search entries and cursors.

Migration `78` admits the `gate_finished` info event while retaining `base_ref_moved` and preserving log IDs, round links, search entries and cursors.

Migration `77` admits the `base_ref_moved` warn event while retaining `acceptance_copy_unread` and preserving log IDs, round links, search entries and cursors.

Migration `76` admits the `acceptance_copy_unread` warn event; it preserves existing log IDs, round links, search entries and cursors.

Migration `67` admits the `sandbox_applied` info event and the `sandbox_unavailable` error event; it preserves existing log IDs, round links, search entries and cursors.

Migration `65` admits the `serena_reminder_refused` warn event; it preserves existing log IDs, round links, search entries and cursors.

Migration `64` admits the `daemon_outage_recorded` info event. It preserves existing log IDs, round links,
search entries and cursors.

Migration `63` adds the columns `pruned_at` and `prune_reason` to `snapshots` ([above](#snapshots)). The rows keep everything
they had and are not marked: a history of version 62 or older reads as having no pruned snapshot.

Migration `62` makes `steps` again, with the kind `result` and the columns `call`, `outcome`, `exit_code` and `duration_ms`
([above](#steps)). The rows keep their numbers and their order; a history of version 61 or older reads as it did, and the
reader gives its steps no result.

Migration `61` admits the `plan_seeded` info event and `worker_steps_unread` warning event.
It preserves existing log IDs, round links, search entries and cursors.

Migration `58` admits the `worker_step_handed_back` info event. It preserves existing log IDs,
round links, search entries and cursors, including histories written with schema `57`.

Migration `33` admits the `investigator` run role and preserves existing runs, related records,
log IDs, round links, search entries and cursors.

Migration `101` admits the `security` run role, the run of a security checker, and preserves existing runs and the
records that refer to them. Before it, every run of a security checker was refused and counted as lost (#1211).

Migration `35` admits `investigation_started`, `investigation_answered`, `investigation_kind_unknown`, `investigation_requeued` and
`investigation_failed` with their daemon emitters. It preserves existing log IDs, round links, search entries and cursors.

`PRAGMA user_version` is the number of the last migration applied. The schema is the result of the migrations of
`schema.rs` applied in order to an empty database — a new database and an old one end up the same. A migration is never
edited once it has shipped; a change of the schema is a new migration, forward only, each in a transaction of its own
together with the update of `user_version`: one that fails leaves the database at the version before it.

A daemon that opens a database of a version newer than its own does not write to it (above); `Reader::open` refuses it
too. A database of version `0` holds no history yet. Migration `2` adds `run_sessions` without changing existing rows. Migration
`3` adds the ledger and gives every record the database already has a row in it, ordered by time, and for a time that two
records share by kind (team, round, run, launch, step, end, changes, session) and key: the order the records were written
in at the same time was not kept before the ledger, and the migration does not claim to know it. Only records written after
migration `3` have their true order.
The read-only API accepts version `1` and `2` histories: it returns an empty session-observation list for version `1`, and
it gives a file without a ledger the same records the migration would, through two temporary views of the connection that
change nothing in the file; opening one for writing applies the migrations. A preserved version `1` fixture verifies that the upgrade retains existing runs.
Migration `11` rebuilds `daemon_logs` with a `CHECK` that lists every event of the daemon: `github_step_waiting`,
`github_step_resumed`, and `build_directory_removed`, which an edit of migration `4` gave only to new files. The rows keep
their ids, rounds and search entries; the table's indexes and triggers are made again.
Migration `12` adds `snapshots` ([above](#snapshots)) and rebuilds `daemon_logs` with the two snapshot warnings,
`snapshot_failed` and `snapshot_large`, the same way migration `11` did. `snapshots` is not in the ledger, so a version `11`
history gains the table and keeps every record, its order, its log rows and its search entries as they were.
Migration `13` adds `plan_versions` ([above](#plan_versions)) and changes no row the history already has: the plans of the runs
that ended before it were not read, and the migration does not invent them.

## Asking with `sqlite3`

A reader opens the file read-only and needs no daemon: `sqlite3 -readonly`. The IDs below are the ones `agent status` and
`agent run` print; `.parameter set` binds them.

```sh
sqlite3 -readonly -header -column "$AGENTS_HOME/history.db"
sqlite> .parameter set :round 'round-20261114-081310-k3x9'
```

The runs of a round, with agent and role and why each started:

```sql
-- runs of a round
SELECT r.at, r.run, r.agent, r.role, r.why
FROM run_rounds AS rr
JOIN runs AS r ON r.run = rr.run
WHERE rr.round = :round
ORDER BY r.at, r.rowid;
```

The whole prompt of one run (`.parameter set :run 'run-…'`), and whether it was cut:

```sql
-- the prompt of a run
SELECT prompt, cut FROM runs WHERE run = :run;
```

The prompts of a round, with who got them:

```sql
-- the prompts of a round
SELECT r.run, r.agent, r.role, r.prompt
FROM run_rounds AS rr
JOIN runs AS r ON r.run = rr.run
WHERE rr.round = :round
ORDER BY r.at, r.rowid;
```

The command line the CLI saw and what the daemon set in its environment:

```sql
-- the launch of a run
SELECT program, args, working_dir, head, env_names FROM launches WHERE run = :run;
```

The steps of a run, in order:

```sql
-- the steps of a run
SELECT n, at, kind, coalesce(text, path, tool || ' ' || detail, action) AS what
FROM steps
WHERE run = :run
ORDER BY n;
```

The files a run changed — committed and not — and its commits:

```sql
-- the files a run changed
SELECT scope, change, path, renamed_from, is_binary, lines_added, lines_removed
FROM changed_files
WHERE run = :run
ORDER BY scope, path;
```

```sql
-- the commits of a run
SELECT n, hash, subject, authored_at FROM commits WHERE run = :run ORDER BY n;
```

How each participant of a team got its role (`.parameter set :team 'team-…'`):

```sql
-- the plan of a team
SELECT position, agent, role, how, drawn_among FROM plan WHERE team = :team ORDER BY position;
```

The item of a round in full:

```sql
-- the item of a round
SELECT item, title, description, expected_result, checks, brief FROM rounds WHERE round = :round;
```

How the runs of a team ended:

```sql
-- how the runs of a team ended
SELECT r.run, r.agent, e.how, e.outcome, e.exit_code
FROM runs AS r
LEFT JOIN run_ends AS e ON e.run = r.run
WHERE r.team = :team
ORDER BY r.at, r.rowid;
```

A run with no row in `run_ends` is going — or the daemon was killed before it recorded the end.

## The reading API

`Reader::sessions(run)` returns validated session observations in sequence order.

`agent_runtime::history::Reader` opens the file read-only (`Reader::open(path)`) and gives typed answers, each read in one
snapshot — never a record the writer is in the middle of:

`team`, `rounds_of_team`, `round`, `runs_of_team`, `runs_of_round`, `run` (each with its start, launch and end), `steps`,
`changes`, `prompts_of_round` and `schema` (what `docs/history.schema.sql` pins). Every record returned by these table queries
is wrapped in `Stored<T>`: the value and the set of its fields that were cut.

For stories and `--json`, `team_records` and `round_records` return `Vec<SequencedRecord>`: every record of a team, or of a
round together with the start of its team, in the order it was written, each `SequencedRecord` carrying its `sequence`, `at`,
`team`, `rounds`, `record` and `cut`. A round no record is linked to has none.

`round_facts_between(from, to)` returns `Vec<agent_core::model_profile::RoundFacts>` for closed rounds whose
opening is in the half-open interval, ordered by opening time. Ownership is the first member, worker or solo
run by start time, falling back to the first coordinator; rounds without an eligible run are omitted.
Facts include all owner runs (unfinished runs have no end), cost only when every owner run reports it,
first PR times, the first review at the lowest pass, fix passes, owner-task gates failed before the first
pass, checks with issues, owner-task questions and controls. Handovers match the owner's task and agent
between opening and closure, including both boundaries; DONE must precede the handover.
Malformed payload JSON and handover fields omit only that fact without logging; unknown round endings
produce `ReadError::Value`. All facts come from one snapshot without changing the schema or database.

`run_facts_between(from, to)` returns `Vec<agent_core::model_profile::RunFact>` for runs started in the
half-open interval that have an end, ordered by start time. Each fact includes agent, role, end kind,
optional written tokens and last context, and counts of tool calls, outcomes, failed outcomes and commit
cuts. Calls are `command`, `file_edit`, `bus_call` and `tool_call` steps; outcomes also count separate
`result` steps. Commit cuts match the run's task and its inclusive start-to-end interval, even when the
cut occurs after `to`. All tables are read in one snapshot without per-run queries. Histories without
usage keep unknown usage; those without step outcomes or daemon logs return zero corresponding counts.
Invalid selected values produce `ReadError::Value`; this API never migrates or writes the database.

For the daemon's own log, `daemon_logs`, `daemon_logs_for_team`, `daemon_logs_for_round`, `daemon_logs_for_task` and
`daemon_logs_for_run` return `Vec<LogEntry>` in write order (`id ASC`), validated against the rules of `daemon_logs` and
`daemon_log_rounds`. Databases before migration `4` return an empty vector without modifying the file.

Every row is read through the checks of
its types and the rules of its record — an ID that is not an ID, a step of a kind that lacks its text, a run that ends before
it starts, a `cut` that names no field — and a row that breaks one is `ReadError::Value` with the table and the column. A
file whose version is newer than the build reads is `ReadError::Newer`; one no daemon has written to, `ReadError::Empty`.

## What is never in it

The launch records environment variable names, never their values. Before a record reaches SQLite, the writer
replaces occurrences of known secret values with `[REDACTED]` in free text, including prompts, command arguments,
activity payloads, final messages and commit subjects. Known values are the GitHub token and every value in
`[agent_env]` and `[notification_env]` of `secrets.toml`. Overlapping matches are removed together, before text truncation.
The original prompt and arguments delivered to the CLI are unchanged. This is an explicit exception to byte-for-byte
history recording, authorized for item `8.4`.

A credential inside a structured identity (for example a session, branch or Git path) cannot be replaced without
misrepresenting it. The writer omits that record, increments the lost count and reports `secret_identity` once without
the value. A replacement marker that itself contains a configured secret also causes omission. Writer error details
are redacted before reporting. Tests inspect both database and live WAL bytes after a merged round whose CLI echoes
a configured credential.

Unknown credentials, encoded or transformed values, and the separate raw CLI/activity files are outside this exact-value
history redaction. `History::start_with_secrets` provides the protection; direct `Store` callers must supply safe records.

## Search index

Migration `5` indexes existing and future ledger text and daemon messages with FTS5. Queries bind a quoted phrase, escaping quotes; operator words are literal words. The Unicode tokenizer preserves diacritics. Triggers update the index in the same transaction as its source rows.

### `history_search`

The FTS5 virtual table: `sequence` identifies a ledger entry, `log` a daemon row, `run` and `task` connect a match to its log rows, and `body` contains searchable text. Managed by SQLite; applications do not modify these internal representations.

### `history_search_data`

FTS5 segment blocks: `id` identifies the `block` blob. Managed by SQLite; applications do not modify these internal representations.

### `history_search_idx`

FTS5 segment lookup: `segid`, `term` and `pgno` identify term pages. Managed by SQLite; applications do not modify these internal representations.

### `history_search_content`

FTS5 stored documents: `id` is the document identifier; `c0`, `c1`, `c2`, `c3`, `c4` store sequence, log, run, task and body respectively. Managed by SQLite; applications do not modify these internal representations.

### `history_search_docsize`

FTS5 document lengths: `id` identifies the document and `sz` stores token counts. Managed by SQLite; applications do not modify these internal representations.

### `history_search_config`

FTS5 configuration: `k` and `v` are internal keys and values. Managed by SQLite; applications do not modify these internal representations.

The indexes `daemon_logs_by_event`, `runs_by_agent` and `daemon_logs_by_time` support event, agent and normalized timestamp filters.

### `history_cursors`

Migration `6` keeps the durable daemon-log cursor. `name` identifies `daemon_logs`; `value` is the greatest inserted
ID. Retention never deletes this row, so a follower can resume after its last ID even if every log row was deleted.

### `outside_calls`

Schema 52 adds `outside_calls` without changing existing rows. It records the daemon's git and agentbus subcommands
and its GitHub API attempts, independently of `log.level`. Older histories migrate forward to an empty table. Older
binaries refuse schema 52, so retain a database backup before upgrading to allow downgrade.

| Columns | Meaning |
|---|---|
| `id`, `at` | increasing row ID and completion timestamp |
| `tool`, `operation` | `git`, `agentbus` or `github`, and its operation label |
| `args`, `dir` | JSON argument array and optional working directory; no environment |
| `team`, `task`, `run` | enclosing span identifiers; a run requires a task |
| `duration_ms`, `code`, `outcome` | elapsed milliseconds, optional exit/HTTP code (absent for a signal, or when no answer arrived), and `ok`, `failed` or `error` |
| `stdout`, `stderr` | bounded lossy UTF-8 output, with configured secrets and URL user information redacted |
| `stdout_bytes`, `stderr_bytes` | full lengths in bytes before cutting |

Git arguments include the handle's `-c` options. Agentbus arguments start with the subcommand. A `github` row has
`args` of `["<METHOD>", "<path with query>"]`, `code` the HTTP status, `stdout` the response body and `stderr` the
request body (empty when the request has none). Each attempt is its own row; from the second attempt on, the operation
ends in ` #<attempt>`. The base URL, the token and the headers are never recorded. A failed attempt keeps the status
and the bytes it received before it failed. An answer announced over the size limit is not read, so its `stdout` is
empty and `stdout_bytes` is `0`; one that grows over the limit while it streams keeps the bytes read up to the limit,
and `stdout_bytes` is that count, not the full length. Indexes cover
`outside_calls_by_task` on `(task, id)` for scoped calls and `outside_calls_by_at` on `at` for retention.
`[log] call_output_bytes` defaults to `4096` (`0` keeps no output). The daily pass deletes calls strictly older than `[log] calls_keep_days` (default `14`), even for an
open round. The existing debug-only `outside_call_completed` event and `daemon_logs` are unchanged.

## Retention and task activity

The daemon is still the only writer. It schedules retention through the same bounded history queue at startup
and once per day, using the injected clock. `[history] keep_days = 0` and `[log] keep_days = 0` disable their
respective policies; otherwise their cutoffs are exclusive UTC instants. Only a persisted `round_closed` event
makes a round eligible. An open round of any age stays. A team with any remaining round stays.

An immediate transaction selects expired rounds, removes their records, run children, search documents and log
links, and removes now-empty teams. Records shared with a surviving round stay, with their surviving links
renumbered. Unscoped log retention is independent. Concurrent readers keep their old snapshot until they finish;
subsequent reads see the complete committed result. The durable log cursor never goes backwards.

Gate output is removed before the database transaction commits. Paths must stay beneath `AGENTS_HOME`; directory
components are opened without following symlinks. Missing output is accepted for crash recovery. Another file error
rolls back the database deletion and is reported once per cause without stopping work. Files already removed before
an error or crash remain absent, and the next scheduled pass can finish the deletion. Database and filesystem
changes cannot be one atomic transaction.

The writer enables `auto_vacuum = FULL`; an older database without it is vacuumed when opened for writing.
Freed pages are reclaimed at commit; WAL checkpointing makes the smaller logical database visible in the main file.
`agent log --stats` counts every table in one snapshot and reports logical database bytes and the oldest timestamp.

Migration `4` added daemon logs. Migration `5` adds indexes and the FTS5 table, backfills existing searchable records,
and installs insert/update/delete triggers. Migration `6` adds the persistent daemon-log high-water mark. Ordinary
tables remain `STRICT`; the explicitly listed FTS5 virtual and shadow tables use SQLite's FTS storage format.
Read-only readers still accept older versions without migrating them; an older database has no searchable index
until opened by the daemon. The populated version `4` migration test checks preservation and indexed search.

Rust tasks no longer write `activity.jsonl`. Their steps are recorded once in the history; `Reader::steps_of_task`
returns the task's steps across its runs in run order and step order. Existing activity consumers and their tests
now use that API. Legacy activity paths may remain on disk and are not read or migrated. Raw CLI output files are
unchanged and have a separate confidentiality contract. Disabling history consequently disables stored task steps.

Schema `7` adds `turn_limit` to run endings and run-start reasons through a forward migration. Existing histories
retain all run IDs, links, records and search entries. The reason has no associated fields; the ending has no
outcome, exit code or reset timestamp. SQL constraints and the reading API both reject those extra fields.

History schema 8 adds these four finding-decision keywords. Migration 008 rebuilds the record constraint while
preserving records, linked facts and full-text search. A populated schema-7 fixture verifies that upgrade.

History schema 9 admits run reason `second_opinion` and events `second_opinion_asked`, `finding_confirmed`,
`finding_not_confirmed`. Migration 009 rebuilds the run and event keyword constraints, preserving existing
records, round links and indexed search. The schema-8 fixture is loaded, populated with old-format records,
and migrated by the compatibility test. No daemon emits these records until the lifecycle is activated.


History schema 10 adds `second_opinion_ended`. Migration 010 preserves records, round links and indexed
search while extending the event constraint; a populated schema-9 database verifies the upgrade.
`second_opinion_asked` records each selected investigator and the request's reason, keyed by pull request,
finding, pass and investigator. Legacy requests naming the lead remain readable. An unsuccessful assignment
records the same context in `second_opinion_ended`, with its one-based `attempt` and catalogued cause in
`why`. The story calls the first two failures “second opinion replaced” and the third “second opinion
exhausted”, naming the unsuccessful investigator and the first cause line. Confirmed and not-confirmed
events retain the accepted investigator and evidence. Complete evidence remains below each story entry.

History version 14 admits the `delivery_closed` warning. Its migration preserves existing daemon logs, round
links, search entries and cursors from version 12. The schema-14 state remains unchanged apart from an optional
round timestamp; see [state.md](state.md).

History version 15 admits `split_decision` event records. The migration preserves existing
records, round links, search entries and log cursors. The event keeps the task, parent item, outcome
(`approved`, `corrected`, `asked`), correction count, optional question number and reason. The previous schema
is retained as `crates/agent-runtime/tests/fixtures/history-before-split-decisions.sql` and tested on upgrade.

History version 16 admits the `task_handed_over` event of the daemon's log. Its migration preserves existing daemon
logs, their links, search entries and cursors. The previous schema is retained as
`crates/agent-runtime/tests/fixtures/history-before-handover-events.sql` and tested on upgrade.
History version 17 adds `step_judgements` ([above](#step_judgements)). The migration preserves existing
records, round links, search entries and log cursors. The previous schema is retained as
`crates/agent-runtime/tests/fixtures/history-before-step-judgements.sql` and tested on upgrade.

History version 18 admits the `task_waits_for_agent` event of the daemon's log. Its migration (`018-wait-events.sql`)
preserves existing daemon logs, their links, search entries and cursors. The previous schema is retained as
`crates/agent-runtime/tests/fixtures/history-before-wait-events.sql` and tested on upgrade.

History version 19 admits the `worker_request_damaged` event of the daemon's log (a warning). Its migration
(`019-worker-request-damaged.sql`) preserves existing daemon logs, their links, search entries and cursors. The previous schema
is retained as `crates/agent-runtime/tests/fixtures/history-before-worker-request-damaged.sql` (the version-17 dump with migration
18 applied) and tested on upgrade.

History version 20 admits the `team_removed` information event. Its migration (`020-team-removed.sql`)
preserves the existing logs, their links, search entries and cursors. The version-19 fixture
`crates/agent-runtime/tests/fixtures/history-before-team-removal.sql` verifies upgrading a history with an existing log.
Removing a team leaves its history available after its live state and local files have been removed.

History version 21 admits the `run_no_tool_retry` information event and the `run_no_tool_failed` warning. Its forward
migration (`021-no-tool-events.sql`) preserves existing daemon logs, round links, search text and the log cursor.
The populated version-20 fixture `crates/agent-runtime/tests/fixtures/history-before-no-tool-events.sql` and its
upgrade regression verify that old events remain readable alongside the new ones. Back up the history before
upgrading if you need to return to an older daemon: older versions refuse a history newer than their supported schema.

History version 23 admits the `serena_reminded` record and the `serena_reminded` event of the daemon's log
([`log.md`](log.md)). The record is the event of a run with Serena that was told, once in its session, to find code
with Serena: it keeps the `task`, the `run` it was told in, the count of `searches` of code without Serena the session
had made, the number of the run's `step` at which it was told (the calls of Serena after it are the ones from that step
on) and the model `cli`. It has no key: a session is reminded once, and the engine writes one record per reminder. A
resumed session reads that record back to learn that it was reminded and how many searches it had counted, so that a
restart of the daemon does not remind it again. `agent debug` reads the same record next to a run's tool counts. The
migration (`023-serena-reminded.sql`) preserves the existing daemon logs, records, round links, search entries and
cursors. The version-22 dump `crates/agent-runtime/tests/fixtures/history-before-serena-reminded.sql` is loaded and
upgraded by a test. Back up the history before upgrading if you need to return to an older daemon: older versions
refuse a history newer than their supported schema.

The summary of a tool step of a CLI's own search (`Grep`, `grep`) that was given a path or a filter is the files it
searches, followed by ` (path)`: the path under each filter of a known kind (`src/*.rs (path)` for `src` with the glob
`*.rs`), or the path alone (`src (path)`). A `Grep` with only a pattern keeps the pattern as its summary, and a pattern that
itself ends in ` (path)` gets ` (pattern)` after it. The summary of a `Glob` is its pattern under its path
(`src/**/*.rs`). The harness reads the mark to tell a path from a pattern when it counts searches of code, and a history
written before it has none: such a summary is read as a pattern, which searches the whole repository. The format of the
table is unchanged.

History version 26 admits the `worker_request_returned` and `worker_request_requeued` information events.
Its migration (`026-worker-request-recovery.sql`) preserves existing daemon logs, round links, search entries and
cursors. The populated version-25 fixture `crates/agent-runtime/tests/fixtures/history-before-worker-recovery.sql`
verifies that earlier log records remain readable with the recovery events. Older daemons refuse the upgraded
history; keep a backup before upgrading if you need to return to an older daemon.

History version 28 admits the `worker_wait_returned` information event. Its migration (`028-worker-wait.sql`) preserves
existing daemon logs. Older daemons refuse the upgraded history; keep a backup before upgrading if you need to return to an older
daemon.

History version 29 admits the `worker_request_ended` information event. Its migration (`029-worker-request-ended.sql`) preserves
existing daemon logs. Older daemons refuse the upgraded history; keep a backup before upgrading if you need to return to an older
daemon.

History version 30 admits the `worktree_switched` information event and the `worktree_switch_refused` warning. Its migration
(`030-worktree-switch.sql`) preserves existing daemon logs. Older daemons refuse the upgraded history; keep a backup before
upgrading if you need to return to an older daemon.

History version 32 admits the `publish_off_branch` warning. Its migration (`032-publish-off-branch.sql`) preserves existing daemon
logs. Older daemons refuse the upgraded history; keep a backup before upgrading if you need to return to an older daemon.

History version 34 admits the `checkpoint` record and the `checkpoint_failed` warning. Its migration (`034-checkpoints.sql`) preserves existing records,
round links, search entries and daemon logs. Older daemons refuse the upgraded history; keep a backup before upgrading if you need to return to an older
daemon.

History version 36 admits the `merge_conflict_investigated` information event. Its migration (`036-merge-conflict-investigated.sql`) preserves daemon logs, round links, search entries and cursors. Older daemons refuse the upgraded history; keep a backup before upgrading if you need to return to an older daemon.

History version 37 admits `findings_shown` (info) and `findings_unavailable` (warn). Its forward-only migration preserves daemon logs, round links, search entries and cursors. Older daemons refuse the upgraded history; keep a backup before upgrading if you need to return to an older daemon.

History version 38 admits `shift_no_free_agent` (info). Its forward-only migration preserves log IDs, round links,
search entries and cursors. Older daemons refuse the upgraded history; keep a backup before upgrading if you
need to return to an older daemon.

History version 39 admits `publish_skipped` (info). Its forward-only migration preserves existing log IDs, round
links, search entries and cursors. Older daemons refuse the upgraded history; keep a backup before upgrading if
you need to return to an older daemon.

History version 40 admits `investigation_undelivered` (warn). Its forward-only migration preserves log IDs, round
links, search entries and cursors. Older daemons refuse the upgraded history; keep a backup before upgrading if
you need to return to an older daemon.

History version 41 admits `members_traded` (info). Its forward-only migration preserves log IDs, round
links, search entries and cursors while allowing the daemon to record repaired bus task bindings.

History version 42 adds the table `run_exits` (above) and changes no existing row or table.

History version 43 admits `itemless_work_unpublished` (warn). Its forward-only migration preserves log IDs, round

History version 44 admits `plan_unreadable_told` (warn). Its forward-only migration preserves log IDs, round
links, search entries and cursors. Older daemons refuse the upgraded history; keep a backup before upgrading if
you need to return to an older daemon.

History version 45 admits `split_refused_solo` (warn). Its forward-only migration preserves log IDs, round
links, search entries and cursors. Older daemons refuse the upgraded history; keep a backup before upgrading if
you need to return to an older daemon.

History version 46 admits `gate_plan_unreadable` (warn). Its forward-only migration preserves log IDs, round links, search entries and cursors. Older daemons refuse the upgraded history; keep a backup before upgrading if you need to return to an older daemon.

History version 47 admits `share_given` and `share_reminded` (info), `share_returned` (warn) and `share_dropped` (info), the events of the shares of an item. Its forward-only migration preserves log IDs, round links, search entries and cursors. Older daemons refuse the upgraded history; keep a backup before upgrading if you need to return to an older daemon.

History migration `59` admits `commit_refused_worker_step` at warn level. It preserves log IDs,
round links, search entries and cursors from schema `58`. Older daemons refuse this newer schema;
keep a pre-upgrade backup if a downgrade is needed.

Schema 70 admits the `test_census_mismatch` warning while preserving log IDs, round links, search entries and the log cursor. The daemon upgrades older histories when it opens them for writing. Older daemons refuse the newer schema; restore a pre-upgrade backup before downgrading.

Schema 90 admits the `worker_seconds` stop cause in `run_stop_causes` while preserving every recorded stop cause. Older daemons refuse the newer schema; restore a pre-upgrade backup before downgrading.

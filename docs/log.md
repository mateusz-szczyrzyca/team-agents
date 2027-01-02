# `agent log`: the story of a round and the daemon's own log

The history file and the `--json` of `agent log` hold UTC: every time is RFC 3339 with `Z`. The text that `agent log`
prints for a person is local time: the times are written in the zone of the machine (the `TZ` variable, else the system's
zone) with the offset valid at each moment, as `date` shows it, in the form `2026-11-21 17:29:53`; the offset itself is not written. A zone that
cannot be found is shown as UTC, marked `UTC`. `agent log --utc` prints the times of the files (RFC 3339, `Z`) instead.

`agent log` tells what happened from [the history](history.md). It opens `history.db` read-only and asks no daemon, so it
works when the daemon is stopped, crashed or never started. Without arguments it prints the newest `100` daemon log
rows, in write order. A single round or team argument retains the story described below. Search, following,
focused views, statistics and retention use the same database.
The exception is a supervisor whose environment names `AGENT_SUPERVISOR_DIR` and whose home has no `history.db`: every view of `agent log` is served through the daemon — the rows by the read-only `history` command, the rest by the read-only `history_view` command. The row queries (bare `agent log`, row filters and `--show log`) come with the same filters, text and JSON rows, and `--follow` pages (polling the daemon every two seconds and hiding its own `history` audit rows). The story is answered too: the daemon renders it, byte for byte the file's output for the same options and zone. The supervisor sends its current local UTC offset, so a time on the other side of a daylight-saving change is shown at today's offset; `--utc` is exact. The daemon reads at most four times the answer budget of records for one view and at most 10,000 runs for a run scope, so a very large team must be read with `--round` or the rows. The other `--show` views and `--stats` are answered by the daemon too, with the same options and zone. The `--show calls` view is served like the others, and so are the flags `--calls`, `--models` and `--reminders`; `--calls -f` polls the daemon every two seconds.

```sh
agent log --round round-20261114-164520-ab12        # one round, from its item to its end
agent log --team  team-20261114-164000-cd34         # the stories of the team's rounds, in order
agent log --round <id> --prompts                    # every prompt whole, not its first lines
agent log --round <id> --no-steps                   # without the steps of the runs
agent log --task <id> --full                        # steps and results with no cut at all
agent log --round <id> --json                       # the records as JSON lines
agent log --json                                   # the newest daemon log rows as JSON lines
agent log --round <id> --show log                   # only this round's daemon log rows
agent log --team <id> --level warn -n 20            # this team's newest 20 warning rows
agent log --supervisor alpha                        # everything the supervisor alpha asked the daemon
agent log --reminders --days 7                      # the reminders of the harness, agent by agent
agent log --models --days 7                         # delivery, time per item, tokens and problems, model by model
```

A lone `--round` or `--team`, with only `--prompts`, `--no-steps`, `--full` or `--json`, prints the existing story.
`--prompts`, `--no-steps` and `--full` change its text only. No scope, both scopes together, `--show log`, or any row filter
selects daemon log rows instead. Row filters are `--task`, `--run`, `--agent`, `--level`, `--event`, `--since`,
`--until`, `--grep`, `-n` and `-f`. Tests of the round and team
filters use explicit `--show log` so they compare the same kind of rows.
The row filters also include `--supervisor NAME`: only `supervisor_requested` rows whose `name` field is `NAME`, every request that supervisor's token carried, served or refused, without the requests that carried no token and without the `vote` requests, which carry no `name` (a supervisor reading the history must not link a voter to an open proposal).

`--reminders [--days N]` (`7` days by default) prints a table instead: one line for each agent and model with the
count of `commit_reminded` (`commit`), `context_reminded` (`context`), `commit_followed` (`followed`) and `commit_cut`
(`cuts`) rows of the last `N` days, and the median of the `minutes` of the followed rows (`median`; of an even count the
lower of the two middle values, `-` for none). The agent is the `agent` field of the row, the model that of the run's
record (`-` when it has none). The columns are separated by two spaces and padded; with no rows the command prints
`no reminders in the last 7 days`, also for a history written before these events. It takes no round, team, row
filter or `--json`, and exits with `1` when given one.

```text
agent     model       commit  context  followed  median  cuts
claude-1  sonnet-5-5  3       1        2         9 min   1
```

`--models [--days N]` prints the four tables of the Stats page’s "Models" section for the last `N` local calendar days (`7` by default), with one aligned line per agent and role and `—` for missing values. With no runs it prints `No runs in the last N days.`. `--json` prints one object per row, with snake_case fields and `null` for missing values. It takes no round, team, task or row filter, and cannot be combined with `--reminders`.

Filters intersect. `--level` matches exactly one severity; `--agent` matches the agent of the associated run.
`--since` and `--until` are inclusive timestamps: one with its zone (`Z` or an offset) is read as written, one without
is read in the zone of the machine (see the top of this page), also with `--utc` or `--json`. `-n 0` prints no rows; the default is `100`.
The newest matching rows are printed oldest first by database insertion ID. Row-mode `--json` prints each log's
`id`, `first_at`, `at`, `level`, `event`, `module`, `team`, `rounds`, `task`, `run`, `message`, `fields`, `count`
and `cut`. A filter that matches nothing succeeds with empty output. Older schemas without daemon logs also
produce empty row output, without changing the database.

| Exit | Meaning |
|---|---|
| `0` | the story or matching log rows were printed |
| `1` | the history cannot be read (no file, a newer version, a row that breaks its rules), or the output cannot be written |
| `2` | command-line parsing fails, for example an invalid ID, an unrecognised option or `--show` without a scope |
| `3` | story mode or focused view (`--show`): the history has no such round or team |

## Search, following and focused views

```sh
agent log --grep 'Zażółć AND OR NEAR "quoted" % *' --json
agent log --round <id> --show prompts
agent log --team <id> --show agents
agent log --event run_started -n 0 -f
agent log --stats
```

`--grep TEXT` searches the FTS5 index of prompts, step text and tool details, final messages, review reports,
questions, answers and log messages. It returns matching log rows and rows associated with a matching run or task;
round-wide events match the round's log rows. Text is a literal token phrase, never an FTS expression: quotes are
escaped, `AND`, `OR` and `NEAR` are ordinary words, and `%` and `*` are not wildcards. Unicode tokenisation handles
Polish letters. Punctuation alone has no searchable token and returns no rows. The index contains the same bounded,
redacted text as the history. A read-only pre-search database returns no search matches until the daemon migrates it.

`-f` prints the initial newest matching rows and then new rows in insertion order, each ID once. `-n 0 -f` starts
with future rows only. The reader polls every `100` ms without contacting the daemon, so a daemon restart does not
interrupt following. The durable cursor survives retention even when every log row is deleted. Updates to an existing
coalesced warning are not new rows and are not printed again. Stop following with Ctrl-C.
A supervisor's row query polled through the daemon follows over its socket connection every two seconds and stops if the connection closes.

### Lines of the rows, and the steps of the runs

In text, every line of a row says what happened and to whom: the time, the level and event, the task with the agent of
its run in brackets, the team and rounds, the run, then the message. A few events have words instead of the constant
text, for example `task_status_changed` (`queued ← waiting`), `run_started` (`run started by claude-1`, and why it started), `run_ended`
(`ended reported DONE`) and `item_phase_changed` (`item 1.1 in review ← in progress after a review verdict`); the other
events print their fields as `key=value` after the message. A value over `120` characters is cut and ends with `…`.
`--json` is unchanged.

A scope that names a run, a task or an agent (`--run`, `--task`, `--agent`) prints, with its rows, the steps of the runs it
covers: the messages of the agent (the first line of each), its commands, tool calls and edits, and the results the CLI
recorded, one line each. A command is printed whole on one line, its line breaks shown as `\n`; only above `2000`
characters it is cut, and the line ends with `… (N characters left out)`. A message of the agent is its first line, cut
after `120` characters; `--full` prints every step, result and message with no cut at all (it cannot be given with
`--no-steps`). They are the steps the story of a round numbers, read from the same history,
so a value the history masks is masked here. The rows and the steps are one text of the newest `-n` lines (`100` unless
given), in the order of their times; a run is told once before its first line, with its agent, task, team and round, and a
line names its agent when the scope covers more than one agent. `--agent` covers every run of that agent, in every team.
`--no-steps` leaves the steps out. `--round` and `--team` with `-f` cover the runs of the round or of the team. The steps obey
the filters of the rows that can apply to them: `--since` and `--until` by the time of the step, `--grep` by a case-insensitive
search of the phrase in what the step says; `--level` and `--event` name only the daemon's rows, so with either no step is printed.

#### How a call ended

The CLI records the end of a call apart from the call. The harness keeps it as a step of its own, of the kind `result`,
right after the steps that came before it, with the number of the step of its call, so that a follow prints the call
when it begins and its end when it is recorded. The line tells which call it is:

```text
2026-12-07 12:50:03 #1 command: cargo test
2026-12-07 12:50:09 result: exit 0 in 5.9s — #1 command: cargo test
2026-12-07 12:50:12 result: failed, exit 101: error: could not compile — #3 command: cargo build
2026-12-07 12:50:15 result: failed: not found — #5 tool call: Read /w/a.rs
2026-12-07 12:50:16 result: ok in 250ms — #7 tool call: Read /w/b.rs
```

What a result says is what the CLI recorded, and no more: a code the CLI did not record is never made up. `#N` is the
number of the step of the call, which every line of a call carries too, so that two calls with the same text are told
apart when they end in the other order. The call after it is cut after `80` characters with the number
left out, whole with `--full`. A call of which the log has the beginning and not the end is shown as started and its end
is printed when it is recorded. When the run is over, each call that never ended has an `info` step, `the call of step N
never ended`. An end whose call the stream never showed (Codex, Claude Code) is recorded after a step that tells the call
as far as the end does. `--grep` looks in the whole line of a result, its exit code and word included.

| CLI | Exit code of a command | Failed or not | How long | First line of the error |
|---|---|---|---|---|
| Claude Code | no | yes (`is_error` of the `tool_result`) | no | yes |
| Codex | yes, also `0` | yes (a code other than `0`, or none recorded and a `status` other than `completed`) | no | yes, of the output of a failed command |
| OpenCode | no | yes (the `status` of the call) | yes, when the call records its start and end | yes |
| Antigravity | no | yes (the state of the step) | yes (`duration_seconds`) | yes |

With `--json` the result carries these as fields: `kind` `result`, `call` (the number of the step of the call), `label`,
`outcome` (`ok` or `failed`), `exit_code` (`null` when the CLI records none), `duration_ms` and `failure`. The history
keeps them as columns of the step ([history.md](history.md)); a history written before them has no result and reads as it
did.

`-f` with such a scope prints the newest lines, then, as they are recorded, the new rows and the new steps of the runs of
the scope, each once: a row by its ID, a step by its number in its run. A run that starts later is followed from its first
step. After the row of a run that ended, a line tells what its round waits for, as `agent status <round>` does (it asks
the daemon; when the daemon cannot be asked the line says so and the follow goes on).

`--show` takes exactly one view and requires a round or team. Row filters apply to `--show log`; another
view selects its full scoped projection. `--json` makes their structured output JSON lines.

| View | Contents |
|---|---|
| `tasks` | each recorded task's latest role, agent and run status |
| `agents` | participants and reviewers, roles, and how they were chosen |
| `worktrees` | each task's latest path, branch and recorded head |
| `runs` | run starts, including identity, reason and scope |
| `prompts` | the whole stored prompt of each run, with run, task and agent |
| `changes` | recorded commits, changed paths and uncommitted changes |
| `reviews` | review requests and submitted reports |
| `log` | scoped daemon log rows |
| `usage` | one row for each run that has usage (`run`, `task`, `agent`, `first_context`, `last_context`, `tokens_written`, `cost_usd`; `null` for a part its CLI did not tell); the notice that tokens are not recorded yet (`11.1`) when no run has any |

`--stats` prints a JSON object with `bytes` (logical database pages times page size), `tables` (the count of every
ordinary, virtual and shadow table), and `oldest` (the oldest record timestamp, or `null` for empty history).
It uses one read snapshot and works without a daemon. WAL and shared-memory sidecars are not included in `bytes`.

## Retention

Set `[history] keep_days` for closed rounds and `[log] keep_days` for log rows belonging to no round. Both default
to `0`, which disables that policy. At startup and every `24` hours, the daemon removes rounds closed strictly
before the configured cutoff, their owned records and gate-output files, and teams whose rounds are all gone.
An open round is never removed. A shared run remains while any of its rounds remains. Log retention does not trim
rows of a surviving round. Readers see complete database snapshots while deletion commits; `auto_vacuum = FULL`
reclaims freed pages. A failed deletion is reported without stopping work; the next scheduled pass retries it.

Daemon git and agentbus subcommands and GitHub API attempts are also kept in `outside_calls`, independently of `log.level`.
`[log] calls_keep_days` (default `14`, range `1`–`365`) removes calls strictly older than its cutoff during the
same daily pass, including calls of open rounds. `[log] call_output_bytes` (default `4096`, range `0`–`65536`)
limits each output; full byte lengths remain available. Arguments and outputs are redacted before storage.
This does not change standard error or the debug-only `outside_call_completed` entries in `daemon_logs`.

See [history retention](history.md#retention-and-task-activity) for the file-cleanup contract.

## The text

A story is made by `agent_core::story::render`, a pure function from the records of the round (or team) to lines; nothing
else is read. Its parts, in the order of time (records with the same time keep the order they were written in):

1. the round and its team, with its item in full;
2. the agents by role, and how each was chosen;
3. every run: who, in which role and why it started, its task, worktree and branch, how long it took, its prompt (the
   first lines and the size, or whole with `--prompts`), its command line, its steps numbered with kind and time, and how it
   ended with its final message;
4. after each run, its changes: the commits, the files added, deleted, modified and renamed with their lines, and what was
   left uncommitted;
5. the gates and the checks before a review; the pull request from opening to merge or hand-over (the body whole); every
   review pass with the reviewers' runs, each verdict and report whole; every fix pass with the findings it sent the team; the
   questions asked and the answers; the notifications; the controls; the end of the round.

Text has one ordering exception, in two parts: an uninterrupted group of reviewer run blocks for the same team, pull
request and review pass follows the order of its first recorded review requests, and the review reports of that pass
(`review_submitted`) follow all the runs of the pass, in their recorded order, so that a report recorded before the other
reviewer's run began does not split the runs. Repeated runs of a reviewer task retain their relative order. If any request
is missing, the whole group keeps its original order. Every other event stays in place, each run keeps all its timestamps
and contents, and `--json` keeps chronological record order.

A team's story is the stories of its rounds, in the order of their records, followed by a `Team events` section when the team
has records that belong to no single round (such as a coordinator run started while more than one round is open, a team-wide
control or notification, or `team_ended`). Because `team_ended` is linked to every round of its team, in a team of one or
several rounds every round's story (`agent log --round <id>`) ends with the team's end, which happens after the last round, while
`agent log --team <id>` prints `team ended` once at the end of the team's story. `agent log --round <id>` prints only the records
linked to `<id>` (and the start of its team), so team-wide records with no round appear in `agent log --team <id>` and not in
`agent log --round <id>`.

A record the database refused has a best-effort loss note: where it would stand, the story says that it was lost, what
it was and why (the cause the writer gave). The note needs a subsequent successful write; permanent storage failure
cannot leave a durable explanation. A permanently invalid note is warned about and dropped so it cannot block later
notes; the loss it described was already counted. Queue and capture losses are counted by `agent status`; a run without its end or
changes also has a missing-record notice in its story. A text cut at the history limit says so after it.

## Story-mode `--json`

One JSON object a line, each record of the round exactly once, ordered by its time and then by its write sequence:

```json
{"sequence":41,"at":"2026-11-14T16:45:20Z","team":"team-…","rounds":["round-…"],"kind":"review_submitted","cut":[],"record":{"…":"…"}}
```

`kind` is the kind of the record: `team`, `round`, `run`, `launch`, `step`, `run_end`, `changes`, `session` or one of
the kinds of an [event](history.md#events). `record` holds every field whole; `--prompts` and `--no-steps` do not apply.
`agent log --round <id> --json | wc -l` is the number of the round's records in the database
(`SELECT count(*) FROM history_record_rounds WHERE round = '<id>'`, plus the one record of its team, the start of the team).

The text of a story is pinned by golden files under `crates/agent/tests/golden/`, each made by a daemon run with fake CLIs and
a fake GitHub server, IDs and times normalised.

## The daemon's own log

`agent daemon` runs unattended under `systemd --user`. When something goes wrong inside the daemon itself — a model CLI
prints a line that is not JSON, a `git` or GitHub call fails, `agentbus` is unreachable, a gate times out, or a task
panics — the daemon records a structured log entry in two places at once:

1. **Standard error (`stderr`)** — one human-readable line per event, captured by the `systemd` journal
   (`journalctl --user -u agent-daemon`).
2. **`history.db` (`daemon_logs` and `daemon_log_rounds`)** — a structured row in the same SQLite database that holds
   the history of teams, rounds, and runs ([`history.md`](history.md)), carrying the `team`, open `rounds`, `task`, and
   `run` from the enclosing `tracing` spans so a failure can be queried alongside the work that was running when it
   happened.

### Configuration (`[log]`)

In `agents.toml` ([`configuration.md`](configuration.md)):

```toml
[log]
level = "info"
```

`level` sets the lowest severity kept by both `stderr` and `history.db`:

| Level | Keeps | Default | What it records |
|---|---|---|---|
| `error` | `error` | no | unrecoverable daemon errors: state save failures, missing configured names, panics |
| `warn` | `error`, `warn` | no | every degraded condition, retry, invalid client request, or abnormal run stop |
| `info` | `error`, `warn`, `info` | **yes** | every lifecycle change of a team, round, item, task, or run — and nothing on an idle tick |
| `debug` | `error`, `warn`, `info`, `debug` | no | every decision of `agent_core::decide` that takes action (`input` and `result`) and every outside call (`git`, `agentbus`, GitHub API, model CLI) with its duration and outcome |

When `[history] enabled = false`, the daemon still writes its log to `stderr` at the configured `[log] level`, and
opens no `history.db`.

### Spans and scope

Every unit of work in the daemon runs inside a `tracing` span that carries its identifiers:

- `team` (`TeamId`) and `round` (`RoundId`, or comma-separated open rounds when a team has more than one open round)
  around team, round, check, publication, review, and merge operations;
- `task` (`TaskId`) around task lifecycle, gate, and worktree operations;
- `run` (`RunId`) around each model CLI invocation.

The tracing layer walks the active span stack from root to leaf (and any explicit `team`, `round`, `rounds`, `task`, or
`run` fields on the event itself) and attaches them to the `LogRecord`:

- `team` and `rounds` are stored in `daemon_logs.team` and `daemon_log_rounds(log, round)` (strictly ascending, never
  present without a `team`);
- `task` and `run` are stored in `daemon_logs.task` and `daemon_logs.run` (`run` is never present without a `task`).

An event emitted outside any team or task (such as a refused client request or a startup check) has `team = NULL`, no
`daemon_log_rounds` rows, `task = NULL`, and `run = NULL`.

### Coalescing repeated warnings

A broken external dependency (`agentbus` down, a failing `git` remote, a rate-limited GitHub endpoint) can fail on every
tick while a team waits. Instead of writing thousands of identical rows:

- When a `warn` event has the same `(event, team, rounds, task, run, message, fields)` as an existing `warn` row in
  `daemon_logs`, the writer increments `count` by `1`, sets `first_at` to the earliest timestamp and `at` to the latest,
  regardless of the order in which concurrent producers enqueue their events.
- `error`, `info`, and `debug` rows never coalesce (`count` is always `1` and `first_at == at`).

### Automatic idle removal records

Before attempting automatic removal, the daemon writes a required `decision_taken` entry directly to enabled
history, independently of `[log] level`. Its fields contain `decision = "idle_removal"`, `outcome = "attempt"`,
`reason`, `last_activity`, `items`, `rounds`, `splits`, `next_parts` and `branches`. The timestamp and team scope
identify the decision even when no round is open. A refusal records `outcome = "refused"` when history is available;
the retained state and one notification also name the refusal. An unavailable enabled history prevents deletion.
Retries occur at most once per minute while the team remains eligible, recording a fresh attempt before removal.
The persisted refusal suppresses duplicate refusal records and notifications, including after restart.

Successful removal uses the existing `team_removed` event and notification, with the idle reason, bundle path,
freed bytes and cleanup leftovers. Teams protected by activity or a hold produce no idle decision record. No `team_restarted` event is emitted
in this removal-only release. Explicitly disabled history omits the required snapshot.

### Decisions and outside calls (`debug`)

At `level = "debug"`:

- `decision_taken` is emitted whenever a pure decision function in `agent_core::decide` takes action (forming a team,
  assigning an item, starting or advancing a round, acting on a run outcome, scheduling a retry or pause, evaluating
  round checks, or choosing a merge or merge-conflict action). Its `fields` carry `decision`, `input`, and `result`. A decision check on
  an idle team or task that produces no action logs nothing. The plan of a task ([`plan.md`](plan.md)) has four:
  `plan` (a run that ended accepted, sent back or asked about), `plan_check` (a done step's check judged `confirmed`,
  `declared` or `mismatch`, with its reason and output path), `plan_answer` (what the human's answer about a plan
  did) and `plan_out_of_delivery` (whether a plan committed by mistake was taken out of the branch). A plan that cannot
  be taken out of the branch is a `git_call_failed` warning; a question about a plan that cannot be written, a
  `questions_file_invalid` warning.
  Split proposal approval emits `split_proposal`, with task, item and correction count as input, and the
  approved, corrected or asked outcome and its reason as result.
  Bounded publication retries emit `publish_tries_step` (with current tries count, limit, and the resulting step)
  and `publish_answer` (with task and answer result).
  Conflict pass publication emits `account_conflict_pass` (with the pull request number, publication result and accounting state as input, and the accounting step as result)
  and `recover_exhausted_split_round` (with the pull request number and split pull status as input, and the recovery action as result).
  Split part assignment decisions emit `who_gets_part` (with team, item, part, required tier and replacement mode as input, and agent, choice and reason as result).
- `outside_call_completed` is emitted whenever an external call (`git`, `agentbus`, the GitHub API, or a model CLI
  process) finishes, with `tool`, `operation`, `duration_ms`, `outcome`, and, when available, `exit_code` in `fields`.
  For a GitHub call, `exit_code` is the actual HTTP response status.

### What only `stderr` has

Every event of the daemon has one of the names above and goes to both places, with these exceptions, which go to `stderr`
only:

- a failure of the history itself (the writer cannot keep a record, a loss note cannot be written, the writer does not
  close cleanly): a failure to write the log is never logged into the history, so that it cannot loop;
- an event of a time the clock cannot give: it has no time to be stored with;
- `trace` events, which no `[log] level` keeps in the history;
- the note of the GitHub client that it left out what accounts that are not trusted wrote, which no call of the daemon
  makes yet.

Events from before the history is open (such as `restart_corrected` for an unknown time zone at the start of `agent daemon`)
and after it is closed are on `stderr` only.

### Panic hook

When the daemon starts, it installs a panic hook before spawning its tasks. If any thread or task panics, the hook emits
a `daemon_panicked` (`error`) event with the redacted panic message and `location` (`file:line:column`) so both `stderr`
and `history.db` record the fault before unwinding.

### Redaction, bounds, and storage failures

- **No secrets.** Before any line is written to `stderr` or queued for `history.db`, every configured secret from
  `secrets.toml` (`github_token`, `[agent_env]`, and `[notification_env]`) is replaced with `[REDACTED]` in the event's
  `message`, structured `fields`, and span fields.
- **Size bounds.** `message` and `fields` are bounded by `[history] max_text_bytes`. A longer `message` is cut at a
  UTF-8 character boundary and `"message"` is recorded in `cut`; a `fields` JSON object whose serialized form exceeds
  `max_text_bytes` is replaced with `{"truncated":true}` and `"fields"` is recorded in `cut`.
- **Non-blocking and non-looping.** If `history.db` cannot be opened or written, or if the writer queue is full, the
  event still goes to `stderr`, the writer prints a rate-limited line (`the history cannot keep a log entry`) directly
  to `stderr` without re-entering `tracing`, and the daemon continues its work.

## Bus task trade event

The bus writes `members_traded` at `info` after a successful `team-trade` transaction. Fields: `team`,
`a`, `b`, `a_task`, `b_task`; the task fields hold the bindings after the trade. A refused or failed
trade emits no success event. This bus diagnostic does not enter the daemon's history database.

## Events (`agent_core::log::LogEvent`)

Every daemon log entry uses one of the fixed `LogEvent` names below. A test compares this table against
`LogEvent::ALL` and `LogEvent::level`.

| Event | Level | Meaning |
|---|---|---|
| `cli_output_unreadable` | `warn` | A line of a model CLI's output cannot be read as its event format. |
| `run_ended_without_status` | `warn` | A model CLI run cannot start, ends without reporting a status or a reviewer's verdict, or fails. When the run hit a configured cgroup limit (`memory.events` `oom_kill` or `pids.events` `max`), carries `reason` (`the run went over its memory limit of <n> MiB` or `the run reached its limit of <n> processes`). |
| `run_no_tool_retry` | `info` | The first failed run of a session called no tool and is retried once in a new session (`task`, `agent`, `cli`, `model`). |
| `run_no_tool_failed` | `warn` | The retry also failed without a tool call; check this agent's CLI and model configuration before giving it more work (`task`, `agent`, `cli`, `model`). |
| `run_hung` | `warn` | The hang watchdog stops a silent run, or process cleanup cannot kill or reap a process so that its end is known; also logged with `cause = "repeated_failure"`, `label` and `failures` when a run repeats one failing call `[watchdog] loop_failures` times. |
| `run_quota_exhausted` | `warn` | A run stops because its model quota is exhausted. |
| `run_rate_limited` | `warn` | A run stops because of a rate limit. |
| `bus_down` | `warn` | An `agentbus` operation fails and what waits for it is retried or dropped; also a member that did not read the message it was woken for `limits.wake_ups_per_message` times is not woken for it again (`task`, `message_id`, `from`, `wake_ups`). |
| `bus_host_failed` | `error` | The daemon cannot host the run's bus or its hosted process fails (`task`, `run`, `socket`, `error`); the relay reports that the bus is unavailable. |
| `git_call_failed` | `warn` | A `git` call, worktree operation or branch operation fails or is retried; also a run that starts without the hook that refuses a commit of a frozen test outside a `TEST-FIX:` commit, because its checkout cannot be given hooks (the checks before the review look at its commits instead); also the note `commit-guard-off` or `commit-guard-bypassed` of a run that cannot be written, or the note `commit-refused-foreign-merge` that cannot be read back or holds a line no refusal can be read from (no `git` call failed: the run and the checks before the review go on without it). |
| `git_boundary_refused` | `warn` | A daemon Git operation refuses missing creation records or changed task/verification Git metadata. Fields: `task`, `worktree`, `issue`. The owning task fails with its worktree and the refusal reason; the daemon does not repair metadata or use the refused command's result. |
| `github_call_failed` | `warn` | A GitHub API call, a publication or a merge fails or is retried, or the home has no GitHub token. |
| `gate_cannot_start` | `warn` | A gate command cannot start or be recorded. |
| `gate_plan_unreadable` | `warn` | The worktree plan cannot parse, so the gate is refused before running or recording anything (`task`, `error`); a file-read failure warns and allows the gate to proceed. |
| `gate_timed_out` | `warn` | A gate command exceeds its timeout and is killed. |
| `gate_lock_wait_expired` | `warn` | A gate waited for the machine test lock in one stretch longer than the limit (`task`, `waited_ms`); it is stopped and recorded as a busy lock (exit 75), which is not a failure of the commit. |
| `gate_dirty_tree` | `warn` | A gate runs on or leaves a dirty worktree or moves `HEAD`. |
| `gate_log_copy_failed` | `warn` | A full log of a failed gate step cannot be copied to `tasks/<task>/gate-N.<step>.log` (`task`, `path`, `error`); the gate's outcome is not changed. |
| `gate_started` | `info` | A recorded gate started running for a task at a commit. Fields: `task`, `head`. Stored in daemon history from schema 99. |
| `gate_finished` | `info` | A gate ended. Fields: `task`, `team`, `head`, `outcome`, `log`. |
| `gate_dropped` | `info` | A queued gate was not run because the reviewer's or investigator's run that asked for it has ended; fields: `task`, `team`. |
| `state_save_failed` | `error` | The daemon's state file cannot be saved. |
| `questions_file_invalid` | `warn` | A questions file is missing or not valid, or cannot be prepared, watched or opened; a chat text cannot be rendered. |
| `configuration_name_missing` | `error` | An agent, investigator, or repository named in the state or a request is no longer in `agents.toml`. |
| `restart_corrected` | `warn` | A start or restart of the daemon found an interrupted run or a host fallback and corrected it. |
| `snapshot_failed` | `warn` | A snapshot of a task's worktree cannot be taken, or an old snapshot cannot be pruned (its reference stays and the next prune tries again); the daemon goes on without it. |
| `snapshot_large` | `warn` | A snapshot of a task's worktree is bigger than `[snapshot] warn_mb`; it is kept, and its size is logged. |
| `request_refused` | `warn` | A client connection, subscription or request cannot be accepted or is refused; also a `SPLIT:` line of a coordinator that the daemon refuses, with `team`, `task`, `item`, `refused` (how many times in a row), `told` and the `reason`; also a share answer in a member's final message that names a share not given to that member, or given to another task, which is not read, with `team`, `task`, `share` and the `reason`; also a supervisor-socket request without a configured supervisor's token or a supervisor's token on the owner's control socket, with `listener` (`supervisor` or `control`), `command`, the `reason` and, for a known supervisor on the control socket, `name`; |
| `control_refused` | `warn` | A request of the command line or the dashboard, or of an agent's run, is refused before the daemon does anything with it: a request without the owner's token while `[control] require_token` is `true`, a request with a wrong or ended token, or a run's request for anything but the gate of its own task. Fields: `command` (the request's name) and, for a run's credential, `task` and `run`. Never the credential. |
| `daemon_panicked` | `error` | A task or thread in the daemon panicked, with its message and location. |
| `daemon_task_failed` | `error` | A task of the daemon (a side task or the task of a client connection) ends with an error it does not handle, such as a panic, with `error`. With `operation=round_wait` it is an idle open round whose next action the harness has lost; a round whose task waits to be started waits for its run and is not such a round. With `operation=serena_reminder` (at `warn`) the reminder of Serena of a run cannot be rendered or addressed, or was not delivered after its attempts (`attempts`), and the end of its run tries once more; or the mark that keeps it from going out twice cannot be made or given back (`error`): the reminder is then not put on the bus; a mark that cannot be looked for is logged at `warn` and the claim of the reminder, which is made atomically, decides. |
| `team_not_started` | `error` | A team that was formed is not started because of a fault of the daemon (the state refuses it, its events cannot be made, or forming it failed inside); the client is told to see this log. |
| `notification_failed` | `error` | A notification for the human cannot be made, timed, queued or delivered. |
| `history_record_incomplete` | `warn` | A record of the history cannot be made as it should: it is left out, counted as lost, or made with a fallback (such as a run's reason recorded as a continuation). The warning that the history cannot keep some records (the reporter's line, counted as lost in `agent status`) is such a record, with its time; it is told on standard error only and never enters the history, which it reports as failing. Plan snapshot recovery also uses this event when retained judgements or plan versions cannot be read, with the task and error cause chain; check output is never logged whole. Supervisor socket action retention failures also use this event; a late failure preserves the command's actual result because the command may already have taken effect. |
| `team_changed` | `info` | A team is started, closed or accepting (`change=accepting`, its `before_task_closes` checks run), or enters a capability wait (`kind=tier_wait`, `item`, `required_tier`). Each retained wait is logged once, including across restarts. |
| `members_traded` | `info` | The daemon repaired an exact crossed pair at a shift or startup. Fields: `team`, `a`, `b`. The bus also logs its transaction with the resulting task IDs, as described above. |
| `split_refused_solo` | `warn` | A solo task ended with `SPLIT: <item>` for an item of its list. A solo task cannot split: the human is notified once for each task and item, also across a restart of the daemon (the history holds the record, which is read back), and the run's end is handled as before. Fields: `task`, `item`. |
| `plan_unreadable_told` | `warn` | A task (a member, a coordinator or a solo task) was told, at a checkpoint, that its plan `.agent/plan.md` does not read; told once for each text of the plan, and again after a restart of the daemon. Fields: `task`, `error` (the parser's message with its line). |
| `itemless_work_unpublished` | `warn` | A team on a list without items closed with commits on its lead's branch, which nothing publishes as a pull request; the human is told. Fields: `team`, `task`, `branch`, `commits` (a number, or `an unknown number of` when git could not count). |
| `coordinator_work_unpublished` | `warn` | A per-item coordinator that holds no item has unpublished commits on its branch; it is told on the bus. Fields: `team`, `task`, `ahead` (commit count ahead of the base). |
| `team_removed` | `info` | A team was removed. Fields: `team`, `reason`, `bundle` (`none` when absent), `freed_bytes`, `tasks`, `bundled`, and `left_behind` counts. |
| `round_changed` | `info` | A round is opened, closed or reopened (`change=reopened`, with the same `round` ID). Checked delivery changes carry `change=delivery_accepted` or `delivery_merged` at `info`, and `delivery_refused` or `delivery_poll_failed` as a `warn` record of the same event. A reopening that a resume cannot apply is a `warn` record with `change=reopen_failed`; the resume is still answered as applied. A merged round whose snapshots are removed is logged with `change=snapshots_pruned` at `info`, with `count` (the snapshots removed) and `reason` (`round_merged`, or `merged_earlier` at the start of the daemon). Records name `team`, the known `round` and `pr`, and an `error` cause chain for failed checks or observations. |
| `round_nothing_woken` | `warn` | The daemon woke a member of a round that waited for nothing. Fields: `team`, `round`, `task`, `count`. |
| `delivery_closed` | `warn` | An accepted delivery PR was observed closed without merging; the claim ends and the item returns to its member. Fields: `team`, `round`, `pr`. |
| `item_phase_changed` | `info` | An item's phase changes. |
| `task_status_changed` | `info` | A task's status changes. A move to `stopped` or `waiting` carries the field `cause` (the names of `IdleCause`, e.g. `outside_round`, `sleeping`); other moves have none. |
| `run_started` | `info` | A model CLI run starts. A run that the bus's wake-up starts also has `why` (`wake_up`), `message_id`, `from` and `wake_ups` (the number of this wake-up for that message). |
| `run_ended` | `info` | A model CLI run ends, including a pool worker interrupted by the harness. A stopped run carries the field `cause` — `human`, `commit_cut`, `round_overdue`, `lead_shift`, `swap`, `outside_round`, `silent_opinion`, `investigation` or `worker_seconds`. When the run hit its configured cgroup memory or process limit, carries `limit_hit` (`the run went over its memory limit of <n> MiB` or `the run reached its limit of <n> processes`). |
| `daemon_started` | `info` | The daemon has opened its state and its history and serves its socket, with `home`. |
| `daemon_outage_recorded` | `info` | At the start of the daemon: it was not running from `from` to `to` (`minutes`); the round clock leaves this time out. |
| `records_moved` | `info` | At the start of the daemon, the records a task had in its task directory (`gate.json`, `checks.json`, the review reports, `context.json`, the worker ledgers) were moved into `records/<task>/`; fields: `task`, `files` (the names moved). Once per task. |
| `daemon_stop_requested` | `info` | A signal asks the daemon to stop, with `signal` (`SIGTERM` or `SIGINT`). |
| `daemon_stopped` | `info` | Everything of the daemon but its history has ended, with `outcome`: the last record of a daemon that ended; its absence after a `daemon_started` means the daemon was killed. |
| `request_delegated` | `info` | A request for a worker is given to a worker, with `request` and `worker`; also the result of a worker is settled (`request`, `worker`, `requester`, `step`, `outcome`, `run_seconds`). |
| `questions_answered` | `info` | The open questions of a task are answered, with `number` and `channel` (`agent answer`, `a saved file`, `the dashboard`, or `the bus, while the run goes` when the answers are sent to a run that still goes). |
| `control_used` | `info` | The human used a control (stop, pause, unpause, resume), with `action` and the number of `tasks` it reached. For `agent unhold`, `action` is `unhold`, with the `name` given, the `agents` whose provider hold was lifted and `account_pause_ended`. |
| `serena_reminded` | `info` | A run with Serena made `serena.remind_after` searches of code without calling Serena, and was told once in its session to find code with Serena; logged once per session with the task, the run, the step, the count of searches and the CLI. |
| `serena_reminder_refused` | `warn` | The bus refused the reminder of Serena for `task` and `run` (`error`); it is dropped and not tried again. Stored in daemon history from schema 65. |
| `checks_decided` | `info` | The checks before a review send a round back to its team, ask the human, or take the human's answer, with `outcome`; an approved pull request whose `after_pr_published` checks failed at the fix-pass limit has `outcome = "stage_limit_held"`, with `team`, `task` (the lead), `pr`, `stage`, `checks` and `commit`, once per task and tip in a daemon's life, and the merge waits; `asked_human` also says in `commits` how many findings about commits the question names. A done lead waiting for unfinished member work has `outcome = "waits_for_member"`, with `team`, `task` (the lead), `item` and `member` (the holder task), once per lead and item until the next lead run starts. Publication uses `publish_failed_lead` when the configured retry limit releases the lead once, and `publish_failed_human` when further failures ask the human in a questions file. A gate answered without running, because it passed on the same clean commit with the same command (in a gate of this task or of another task of its team) or failed there twice in a row, is `gate_reused`, with `task`, `from_task` (the other task whose pass answered it; empty for the task's own gate), `head`, `gate` (`passed`, `failed`, `timed_out` or `test_census_mismatch`) and `failures`. |
| `acceptance_copy_unread` | `warn` | The human's copy of a questions file of a round could not be read while the lead's answer was checked; that copy names no accepted finding, and the lead's `ACCEPTED` line for it is sent back for correction. Fields: `task` (the task that answered the questions), `path`, `error`. |
| `plan_check_lock_busy` | `info` | A step check was refused by the busy test lock and is run again after a wait (the 20th refusal is the last: the step is then judged failed), with `task`, `step` and `attempt` (how many times it has been refused in a row). |
| `plan_check_not_judged` | `warn` | A step check waited in line for the test lock longer than the limit and was stopped without a judgement; the wait is not a failed check. Fields: `task`, `step`, `waited_seconds`. |
| `reviews_requested` | `info` | The reviews of a pull request are asked for, with `pr` and the number of `reviewers`; also when the review of a reviewer that cannot work, or that its provider refused and whose agent the refusal rule changes, is given to another investigator (`gone`, `gone_task`, `reviewer`). At `warn` level it says that a reviewer cannot work and no investigator is free to take its review (`team`, `pr`, `reviewer`, `task`; `status` for a reviewer that failed or was stopped, `provider` for one its provider refused): the human is told once, and a refused reviewer's notice is not told again after a restart of the daemon. |
| `security_check_started` | `info` | An investigator starts the security check of an approved pull request. Fields: `team`, `round`, `task`, `agent`, `pr`, `tip`. Stored in daemon history from schema 92. |
| `security_check_skipped` | `info` | With `[security] check = "paths"`, the diff of an approved pull request touches no path of `[security] paths`: the check is skipped for that tip. Fields: `team`, `round`, `pr`, `tip`. |
| `security_check_ended` | `info` | The answer of a security checker is read and acted on, or a missing threat document holds the check. The level is fixed; the `verdict` field tells the outcomes apart. Fields: `team`, `round`, `task`, `agent`, `pr`, `tip`, `verdict` (`pass`, `ask_human`, `block`, `unreadable`, `document_missing`), `findings` (the number of findings of a `block` or `ask_human`, otherwise `0`). For `document_missing` the `task` and `agent` are the checker's: its run never starts, and its task holds the question. |
| `review_report_late` | `info` | A reviewer's report comes when no review waits for it: it is kept or left out, and changes nothing. |
| `notification_sent` | `info` | A notification for the human is delivered, with the `file` it was written to. |
| `questions_file_opened` | `info` | A new questions file is opened in the editor, or is not because the editor is not there, with `outcome`. |
| `build_directory_removed` | `info` | A build directory of a worktree was removed to release disk space, with `task` and `bytes`. |
| `disk_reclaimed` | `info` | What a low-space crossing freed: `freed_bytes`, `build_dirs` and `teams` removed, logged once when its work has ended. |
| `verify_checkout_removed` | `info` | A checkout under `verify/<task>/` was removed: a leftover checkout of a step check or gate cut off by a daemon stop, at the daemon's start, or the task's whole verify directory when the task ends, with `task`, `path`, `bytes` and `reason` (`startup` or `task_ended`). |
| `decision_taken` | `debug` | A pure decision of `agent_core::decide` takes action, with `decision`, `input`, and `result`. A human message ending a gate hold has `decision = "gate_hold"`, the lead `task`, and `result = "cleared: the human said something to the lead"`. A task that waits while a restart drain holds the runs is `decision` `drain_for_restart` with `result = "wait"`, once per task and wait. A run cut by the daemon going down that goes on in a new session is `decision` `restart`, with the task as `input` and `NewSession` as `result`. The ladder of a task whose run went bad is `decision` `ladder`: `input` names the trouble (`NoStatus`, `Hang`, `TurnLimit`), the count, the role and the new sessions used and allowed; `result` is `SameSession`, `NewSession` or `GiveUp`. A run refused by its provider is `decision` `limit`: `refusals` in a row for the task, the `agent`, `return_at` when it is free again, and `result` is `pause` (tried again after the pause) or `change_agent` (its retries are used up or its reset is too far away; not acted on before a later change). The pause of an account is `decision` `account`: `account`, `agents` (its agents, comma separated), `until`, `reason` (`quota` or `rate_limit`) and `tasks` (how many tasks it paused), and `result` is `pause` when the first refused run of the account pauses it, `resume` when its pause ends at the reset. A task whose agent has another account than the one its session began under is `decision` `session_account`: `input` names the task and the account before and now (`none` for no account), `result` is `NewSession`. A queued task whose account has its `max_runs` going is `decision` `account_slot`: `account`, `task`, `running`, `max_runs`, and `result` is `wait`; it is logged once while the task waits. An account held at its `hold_at` is `decision` `account_held` when the hold begins (`account`, `window` `five-hour` or `seven-day`, `used`, `hold_at` and `agents`, `until` the reset, `result` `hold`) and `account_released` when it ends (`account`, `result` `release`); a restart of the daemon neither logs nor tells a hold that began before it. |
| `outside_call_completed` | `debug` | An outside call (`git`, `agentbus`, GitHub API, model CLI) completes, with `tool`, `operation`, `duration_ms`, `outcome`, and, when available, `exit_code`. |
| `peer_gone` | `debug` | The other end of an answer (a client of the socket, or a task of the daemon) was gone before the answer. |
| `github_step_waiting` | `warn` | A step of a round that calls GitHub or git fails and waits: once when it starts to wait, with `team`, `operation`, `pr`, `outlook` (`may_pass` or `will_not_pass`), `next_try` (empty for a refusal) and the `detail` line `agent status` shows. |
| `github_step_resumed` | `info` | A step of a round that waited for GitHub goes through, once, with `team` and `operation`. |
| `task_agent_changed` | `info` | A task whose provider refused its agent is handed over once to another provider; fields: `team`, `task`, `refused_agent`, `refused_provider`, `return_at` and `new_agent`. |
| `task_handed_over` | `info` | A task whose runs went bad after its last new session is handed over (`[replacement]`), with `team`, `task`, `from` (the agent that held it) and `to`: the agent that holds it now, or `lead` when a member's work goes to its team's lead. A task that waited `[replacement] busy_after` seconds for its busy agent is handed over with `reason = "busy"`; a task the human moved with `agent swap` is logged with the message `a task is handed over by the human's swap` and `reason = "swap"`; every other hand-over names its trouble in `reason` too, `round_overdue` for a round over `[limits] round_minutes`. |
| `task_wait_for_free_agent` | `info` | No suitable agent is free after a provider refusal; recorded once per wait with `team`, `task`, `agent`, `refused_provider` and `return_at`. |
| `task_waits_for_agent` | `info` | A queued task waits, not failed, because its agent runs another task at its limit of `limits.runs_per_agent` or `limits.runs_per_worker`; logged once per wait, with the task and the run it waits for. |
| `worker_request_damaged` | `warn` | What the daemon keeps for a worker's request cannot be used: its file is cut short, has an unknown field, holds another request than its name says or cannot be read, a stage cannot be written, or the removal of the file, the output of its check or the wording of its answer fails. The file is set aside as `<name>.damaged` and the request is settled as a wrong result (`team`, `task`, `file`, `kept_as`, `request`, `error`), or the answer falls back; the daemon goes on. |
| `worker_request_returned` | `info` | An interrupted worker request exhausted its three-return recovery budget and is returned to the requester, with `request` and `run`. |
| `worker_request_requeued` | `info` | An interrupted worker request retains its workspace for another execution, with `request` and `run`. |
| `commit_reminded` | `info` | A run with `[commit_reminder] lines` uncommitted lines and no commit for `[commit_reminder] minutes` minutes was told once on the bus to commit; with `task`, `run`, `agent`, `lines` and `minutes`. |
| `commit_followed` | `info` | A run that was reminded to commit has a new commit at the first look after the reminder; with `task`, `run`, `agent` and the `minutes` since the reminder. The run is armed again. |
| `context_reminded` | `info` | A session whose context reached `[commit_reminder] context_percent` of its bound was told once on the bus to commit and to write down where it is; with `task`, `run`, `agent`, `context` (tokens) and `bound` (tokens). |
| `commit_cut` | `info` | A run that ignored the reminder to commit for `[commit_reminder] cut_after` minutes was stopped and queued to resume in its session with the order to commit; with `task`, `run`, `agent`, `lines` (the lines uncommitted) and `minutes` since the reminder. |
| `worker_wait_returned` | `info` | A request that no worker of the pool took for `[workers] wait_seconds` was failed and returned to its requester, who does the step itself; with `request`, `task` (the requester's), `step` (`step N` or `no step`) and `seconds` waited. Stored in daemon history from schema 28. |
| `worker_step_given` | `info` | A step marked `By: worker` in a plan was automatically assigned to a worker, with `task`, `step` and `request`. Stored in daemon history from schema 57. |
| `plan_seeded` | `info` | The initial plan was seeded from the task file before the item's first CLI run, replacing an earlier item's plan when the worktree is reused, with `team`, `task`, `item` and `steps`. Stored in daemon history from schema 61. |
| `worker_steps_unread` | `warn` | A malformed worker block in an existing team's list was left as text, with `team`, `task`, `item` and `error` (line and reason). Logged once for the item's first run; no plan is written. Stored in daemon history from schema 61. |
| `worker_step_waiting` | `info` | A marked plan step could not be queued, with `task`, `step` and the bus `cause`. Transient refusals are logged once per step and cause; other refusals once until the plan text changes. Stored in daemon history from schema 57. |
| `worker_step_handed_back` | `info` | A waiting deadline or exhausted worker tries returned a marked step to its holder, with `task`, `step` and `why`. Returned steps stay with their holder after a restart. Stored in daemon history from schema 58. |
| `worker_result_rated` | `info` | The harness rated `used` the result of a worker's step it asked for, when the result was brought in or passed on as a report, with `task` and `request`. A rating the holder gave first is kept and not logged. Stored in daemon history from schema 83. |
| `worker_request_ended` | `info` | A worker's request ended: one record at every write of the settlement of a result (`report`, `brought`, `conflict`, `again`, `returned`) and at each end of an interruption (`worker_request_requeued`, `worker_request_returned`), never twice for one end. The record belongs to the requester's team and round and has `request`, `task` (the requester's), `requester`, `step` (`N` or empty), `worker`, `worker_task`, `try`, `outcome`, `started` (when the worker got the request), `seconds` (how long its run lasted) and `cost_usd` (of the worker's last run; empty when the CLI did not tell). Stored in daemon history from schema 29. |
| `worker_deprioritised` | `info` | The pool serves this worker last from now on: among its latest judged results too many were bad; fields `worker`, `bad`, `judged`. |
| `worker_restored` | `info` | The pool serves this worker in its turn again; fields `worker`, `bad`, `judged`. |
| `gate_triage_asked` | `info` | A worker was asked to read the log of a failed gate; fields `task`, `request`, `head`, `log`. Stored in daemon history from schema 84. |
| `gate_triage_not_asked` | `warn` | A failed gate was not given to a worker because the bus refused or failed (fields `task`, `head`, `error`; the holder is woken with the usual text), or a triage answer came back with no member waiting for it (field `error`; nothing is sent). Stored in daemon history from schema 84. |
| `review_checklist_asked` | `info` | A worker was asked to run the repository's checklist on a round's diff before the review; fields `task`, `request`, `items`, `stage`. Stored in daemon history from schema 85. |
| `review_checklist_ended` | `info` | The checklist of a round ended, was not waited for or could not be asked; the round goes on; fields `task`, `request` (absent when not asked), `outcome` (`reported`, `failed`, `timed_out`, `not_asked`), `error` (with `not_asked`). Stored in daemon history from schema 85. |
| `worktree_switched` | `info` | Before a run, the task's worktree had another branch (or a detached HEAD) out and a clean tree, and the daemon switched it to the branch of the item the run works on; with `task`, `from` (the branch that was out, or `a detached HEAD`) and `to`. Also before a reviewer's run: the reviewer's worktree had moved away from the commit the review was asked for and a clean tree, and the daemon restored it to that head; `to` names the reviewed commit. Stored in daemon history from schema 30. |
| `worktree_switch_refused` | `warn` | Before a run, the worktree was not put on the branch of the item: it has uncommitted changes to tracked files, or `git switch` failed. The run starts anyway, and its prompt tells the lead to commit and switch; with `task`, `from`, `to` and, when the switch failed, `error`. Stored in daemon history from schema 30. |
| `publish_off_branch` | `warn` | The harness was to publish an item's branch, but the task's worktree had another branch out and no gate had passed at the tip of the item's branch: nothing was pushed, and the lead was sent back to switch to the branch and run the gate. Fields: `team`, `task`, `branch`, `checked_out`. |
| `publish_foreign_commits` | `warn` | A `PerItem` branch carried commits from another item or a merge of a branch other than the base: nothing was pushed, and the holder was sent back to remove them. Fields: `team`, `item`, `from_items`, `merges`. |
| `publish_skipped` | `info` | GitHub reports that a fix-pass pull request is merged or closed, so publication makes no push, description update or comment. Fields: `team`, `pr`, `reason` (`pull_request_not_open`). |
| `investigation_started` | `info` | A queued request starts a new investigator task: `id`, `investigator`, `task`, `from_task`. |
| `investigation_answered` | `info` | A completed answer is saved and delivered: `id`, `investigator`, `chars`. Automatic conflict answers are consumed by the merge round and do not emit this event; their requests emit `merge_conflict_investigated`. |
| `investigation_undelivered` | `warn` | A refused answer or failure notice is retained for retry: `team`, `id`, `to_task`, `error`. Warned once per entry until restart; `dropped: true` means its requester ended and the notice was discarded. |
| `merge_conflict_investigated` | `info` | The daemon files a conflict investigation after the lead passes are spent: `item`, `id`. |
| `merge_queue_next` | `info` | The daemon selected the next pull request to merge from the queue, following oldest-approved-first ordering with lower PR number as tiebreaker. It is logged when the choice of a repository changes, not at every look. Fields: `repo` (repository name), `pr` (pull request number being merged), `waiting` (count of pull requests still waiting in queue). |
| `merge_base_updated` | `info` | The daemon merged the current base into an approved per-item pull request and pushed the merge commit to its branch; the gate of the harness then runs on the new head before the merge. Fields: `team`, `pr`, `base` (the base branch), `old_head` (the head before the merge), `head` (the merge commit), `cleared` (`revert` or `cherry-pick` when a finished pick the holder left in its worktree was cleared before the merge, else empty). |
| `merge_base_gate_failed` | `warn` | The gate of the harness did not pass on the head of an approved per-item pull request after its base merge: its items go back to the holder as a base-gate fix, or the human is asked once the lead has used up its send-backs. Fields: `team`, `task`, `head`. |
| `release_commit_made` | `info` | The daemon wrote the release commit of an approved per-item pull request in a repository with a `[repos.NAME.release]` table: it raised the versions of the changed crates, updated `Cargo.lock`, wrote the WhatsNew entry, removed the fragment and pushed the commit; the gate of the harness runs on it next. Fields: `team`, `pr`, `commit` (the release commit), `crates` (the raised crates with their new versions). |
| `release_conflict_resolved` | `info` | A merge of the base into a per-item pull request's branch conflicted only in files the harness owns (version lines, the WhatsNew file); the daemon took the base's side and committed the merge. Fields: `team`, `pr`, `files` (the resolved files). |
| `investigation_kind_unknown` | `warn` | An unsupported request kind is failed without starting a task, once per request: `id`, `kind`. |
| `investigation_requeued` | `info` | An unsuccessful attempt is requeued privately: `id`, `investigator`, `reason`. |
| `investigation_failed` | `info` | A request ends unsuccessfully: `id`, `reason`. |
| `checkpoint_failed` | `warn` | A checkpoint of a round could not be taken or recorded (the snapshot of the worktree failed, the worktree is gone, the history refused the record, the commits of the branch cannot be read for its content): the round goes on, and the record is written without a snapshot where it can be. Fields: `round`, `task`, `cause` (the step), `error`. Also logged once, with `cause` `history_stalled` and no `task`, when the history's writer did not answer in 2 seconds: the daemon does not wait for it again until it answers. Also logged once, with `cause` `commit` and the error "the worktree of the job is gone", when the once-a-minute look at a job (a worker's request, a review, an investigation) finds its worktree gone: the job is forgotten and not looked at again. Stored in daemon history from schema 33. |

The bus/tracing diagnostic `worker_result_dropped` reports stale or replayed owned request transitions
with `request`, `worker`, `task`, `run` and `outcome`. The bus writes it at `warn` to its JSON logs and
journal. The daemon emits late observations, stale pending results and settlement replay to tracing
stderr/journal (replay at `info`). These diagnostics are not daemon history database events.

The bus event `wait_ended_member_out` (`info`) reports that a `wait_for_message` or a `reserve` with a wait ended at
once because the member waited for is out of its team (`done`, `stopped`, `hung` or `excluded`): `agent` is the caller,
`team`, `from` the member (the sender, or the holder of the resource) and `state` its state. It is not a daemon history
database event.

The daemon also emits tracing diagnostics `worker_request_requeued` and `worker_request_returned` at `info`,
with `request` and `run`, after replaying the bus update for an interruption. The first keeps the workspace
for another execution; the second reports exhaustion of the three-return budget. Replaying startup repair may
repeat these diagnostics, but never the final requester notice. They are stored in daemon history from schema 26.

Capability staffing questions use the existing question lifecycle events and question history records. A retained
`tier_wait` triggers at most one question until that wait ends, even after an answer or daemon restart; answers
queue the lead with the human's instructions while the item stays blocked on its required capability.

The no-tool events above require history schema 21. Opening a version-20 history migrates it forward, preserving
existing events, round links, search entries and the log cursor. Older daemons refuse the newer history; retain a
backup before upgrading if a downgrade is needed. The event names and levels are stable monitoring interfaces.

### Findings delivery events

At the start of each new or resumed run, the daemon may emit structured log events about findings from other tasks
that were shown to the agent. These events are recorded in both the daemon's stderr log and in `history.db`.

| Event | Level | Meaning |
|---|---|---|
| `findings_shown` | `info` | Records which findings from other tasks were shown at the start of a run. Fields: `task` (the task ID that was shown the findings), `ids` (JSON-array text of finding IDs such as `["F-3", "F-8"]`), `scores` (JSON-array text of relevance scores for each finding, matching the order of `ids`). |
| `findings_unavailable` | `warn` | Indicates that findings from other tasks could not be retrieved or processed for display. Fields: `task` (the task that was affected), `error` (a description of what went wrong). The run continues normally without the findings section. |

### Lead shift events

| Event | Level | Meaning |
|---|---|---|
| `shift_no_free_agent` | `info` | A lead task reached its shift boundary but no eligible replacement agent was free; logged once per shift with `task`, `holder` and `worked_minutes`. |
| `share_given` | `info` | A free member of a team was given a share of an item (`<item>#<n>`, a part of the item's work): it answers in its share file, and the holder is told. Fields: `team`, `share`, `item`, `member`, `task`. |
| `share_reminded` | `info` | A member that holds a share was reminded once to answer it, one share answer period after the hand-out. Fields: `team`, `share`, `task`. |
| `share_returned` | `warn` | A share went back to the holder of its item, for one of two reasons given in `why`: no member was free within one share answer period, or its member did not answer within two. A share of a member that failed or stopped goes back to waiting with no event of its own. Fields: `team`, `share`, `why`. |
| `share_dropped` | `info` | A waiting share was dropped because its item left the phases that take shares (it went to review or was done). Fields: `team`, `share`. |
| `run_outside_round` | `info` | The daemon refused to start, or stopped, the run of a task that is in no open round and is not its team's coordinator, so that nothing runs that `agent status --running` does not show. The task becomes `stopped`, and the human gets one notification per task until it runs again inside an open round. Fields: `task`, `team`, `agent`, `rounds` (the rounds the run was to work for, comma-separated, empty when none), `when` (`start` for a run that was about to start, `running` for a run that was going). |
| `commit_guard_off` | `warn` | A run started without a working commit guard. The `reason` field says why: `disabled` (the repository's `commit_guard` is off), `no_binary` (the `agent` binary is not at its expected path or is not executable), or `no_hooks` (the hooks directory could not be created). The `detail` field carries a path or an error chain when there is one. Fields: `task`, `run`, `reason`, `detail`. |
| `commit_guard_bypassed` | `warn` | A run of a task made a commit or changed a file that would have been refused by the guard had it worked. The `commit` field is the hash of the commit; `paths` lists the file paths of the commit that are test files. Fields: `task`, `run`, `commit`, `paths`. |
| `commit_refused_foreign_merge` | `warn` | The commit guard of a run refused a merge that would have brought in a commit no part of `origin/<base>` has (the run of a team that publishes every item from its own branch; the agent keeps the merge in progress until it runs `git merge --abort`). `merged` is the commit the merge would have brought in, `base` the branch that may be merged instead. The hook process cannot log itself, so the event is written when the run's process is gone, from the note the refusal left in the run's directory. Fields: `task`, `run`, `merged`, `base`. |
| `commit_refused_worker_step` | `warn` | A holder tried to commit a staged path equal to a `Files:` entry of a step out with a worker. Fields: `task`, `run`, `step`, `request`, `path`. The hook writes `commit-refused-worker-step.jsonl` in the run directory; the daemon logs each refusal when the run ends. Missing notes mean no refusal; unreadable or malformed notes produce `git_call_failed`. Stored from history schema 59. |
| `questions_self_answered` | `warn` | A run of the team wrote the answers of a checks questions file itself, so the answers were not taken and the file was restored to the text the harness asked. `run` is the run that wrote, `at` the time of the step and `evidence` the path or the command line (cut to 200 characters); `history unreadable` means the history could not be read, so nothing was taken and nobody was told. Fields: `task`, `run`, `at`, `evidence`. |
| `excluded_not_on_bus` | `warn` | A run reported `STATUS: EXCLUDED` although the bus does not show its member as excluded (or the run is not a member's), so the run ended with no status. `bus_state` is the member's state on the bus (`active`, `sleeping`, ...), `absent` when the run is not a member's or the bus does not list the member, or `unreadable` when the bus cannot be read (then `cause` says why). Fields: `task`, `run`, `role`, `bus_state`, `cause`. |
| `sandbox_applied` | `info` | A sandboxed run started or a verification gate finished with Landlock protections active. Run fields: `task`, `run`, `agent`, `mode` (`writes` or `full`), `status` (the formatted status line, e.g. `sandbox: full (files, signals, abstract_sockets)`). Gate fields: `task`, `head`, `mode` (`writes`), `log`; command output remains in the gate log and its sandbox mode is also saved in `gate-<n>.verification.json`. Stored in daemon history from schema 67. |
| `strict_reader_skipped` | `warn` | A strict split investigation keeps ordinary grants because its CLI has no reader profile. Fields: `task`, `cli`, `reason`; emitted once per run. |
| `reader_program_missing` | `warn` | A reader program is absent from the run PATH and is omitted. Fields: `task`, `program`; emitted once per distinct missing name per run. |
| `sandbox_unavailable` | `error` | A sandboxed run or verification gate could not start because the kernel or system lacks the required Landlock level; it never runs unrestricted. Run fields: `task`, `run`, `agent`, `mode`, `error`. Gate fields: `task`, `cause` (`sandbox_unavailable`), `error`; the gate is refused before its command starts. Stored in daemon history from schema 67. |
| `packed_refs_not_relocated` | `warn` | `<common>/packed-refs` could not be relocated into `<common>/packed-refs.d/` before starting a sandboxed run; the run proceeds anyway (git may still print `packed-refs.lock: Permission denied`). Fields: `task`, `run`, `common`, `reason` (`busy`, `unexpected`, `io_error`, or `task_failed`), and optionally `operation` and `error`. Stored in daemon history from schema 69. |
| `cli_settings_changed` | `error` | Protected CLI settings changed during a sandboxed run or before its launch and were repaired; the run fails and the human receives a notification naming the agent and affected paths. Fields: `task`, `run`, `agent`, `files`. Stored in daemon history from schema 80. |
| `base_ref_moved` | `warn` | The cached base ref differed from the remote base and was not one of its ancestors (a cache only behind the remote is updated without this event), and was set back. Fields: `repo`, `base`, `found`, `remote`, `task` (the task that last ran in the repository, including settled pool workers, when known). Stored in daemon history from schema 76. |

### Gate test census

| Event | Level | Meaning |
|---|---|---|
| `test_census_mismatch` | `warn` | The gate ran a different number of tests than the tip commit lists, or its captured output has no unique nextest summary. Fields: `task`, `listed` (non-ignored tests in the tip inventory), `ran` (tests run), `skipped` (tests skipped), `log` (the gate log). Counts are numeric; `ran` and `skipped` are absent when the summary is missing or ambiguous. |

### Member notice events

| Event | Level | Meaning |
|---|---|---|
| `member_finished_repeat` | `info` | A member reported DONE again at a tip its coordinator was already told of; no notice was sent. Fields: `team`, `task`, `item`, `head`. Stored in daemon history from schema 81. |

### Owner loop events

| Event | Level | Meaning |
|---|---|---|
| `owner_busy` | `warn` | One step of the daemon's owner took longer than 10 seconds; socket requests such as `agent status` waited meanwhile. Fields: `step` (`pass`, `tick`, `request`, `answer`, `subscribe`, `git_refusals`, `gate_answer`, `stage_answer`, `census`, `run_end`, `report`, `disk_job`, `check_batch`, `request_check`), `command` (for `request` only: the command's protocol name, e.g. `status`), `seconds`. Stored in daemon history from schema 82. |
| `run_limits_applied` | `info` | Per-run cgroup v2 resource limits (`[limits] run_*`) were set up at daemon start. Fields: `base` (cgroup tree base directory), `limits` (summary of active limits). Stored in daemon history from schema 91. |
| `run_limits_not_applied` | `warn` | Per-run cgroup v2 resource limits were configured but could not be set up at daemon start (e.g. read-only `/sys/fs/cgroup`, missing controller, or shared cgroup); runs start without cgroup limits and one notification is sent per start. Fields: `limits`, `reason`. Stored in daemon history from schema 91. |
| `run_cgroup_failed` | `warn` | Cleaning up a run's cgroup directory, reading its event files, or updating a cgroup status file failed; logged without changing the run's result on teardown. Fields: `task`, `run` (when per-run), `path` (when file-specific), `error`. Stored in daemon history from schema 91. |
| `rules_entry_ignored` | `warn` | A rules directory entry that is not a `.toml` file was ignored, or an agent stage check cannot be asked because it names no checklist or because its checklist was not read at start. Fields: `path` for an ignored entry; `team`, `task`, `check` and, when the check names one, `checklist` for an agent stage check. Stored in daemon history from schema 95. |
| `stage_check_finished` | `warn` | A stage check finished and its result was recorded. The fixed level is `warn`; a record is recorded at `info` for `passed` and at `warn` for `failed` or `timed_out`. Fields: `team`, `task`, `stage`, `check`, `commit`, `outcome`, `exit_code` (when failed), `log`. Stored in daemon history from schema 96. |
| `resource_device_missing` | `warn` | A device of a `[resources.NAME]` rules entry does not exist when the daemon starts; the resource is unusable until its path exists. Fields: `resource`, `path`. Stored in daemon history from schema 97. |
| `resource_acquired` | `info` | A caller got the lock of a shared resource and its command or stage check started. Fields: `resource`, `task`, `command` (for `agent resource run`) or `check` (for a stage check with `needs`). Stored in daemon history from schema 98. |
| `resource_released` | `info` | The lock of a shared resource was freed when its command ended. Fields: `resource`, `task`, `held_seconds`. Stored in daemon history from schema 98. |
| `resource_wait_refused` | `warn` | A caller waited for a shared resource's lock longer than its `wait_minutes` and was refused. Fields: `resource`, `task`, `wait_minutes`. Stored in daemon history from schema 98. |
| `supervisor_requested` | `info` | Every request that reached the daemon through `supervisor.sock`, refused ones too, so the human can audit a supervisor with `agent log`. Fields: `command` (the request's name), `outcome` (`served`, `refused_without_a_token`, `refused_permission`, `refused_human_only`, `refused`), and `name` (the configured supervisor whose token carried the request; absent without one, and always absent for a `vote`, so that the complete history does not link a voter to an open proposal). Stored in daemon history from schema 102. |
| `room_posted` | `info` | A global supervisors room entry; `entry` holds its complete redacted value, without team, task or run scope. Stored from schema 103, under history retention. |
| `proposal_opened` | `info` | A supervisor's proposal was saved and the other supervisors woken: `proposal` (its `P-N` id), `by` and `command`. Stored from schema 105, under history retention. |
| `proposal_voted` | `info` | A vote on a saved proposal was recorded, by a supervisor or by the human (`by` is then `human`): `proposal`, `by` and `yes`. A supervisor's vote that leaves the proposal open is logged with `proposal` only: the voter and side are hidden from every history query until the proposal is resolved. A vote that resolves the proposal is logged with its voter and side only after its room entry is written; a vote whose room entry fails is refused and logs no row. Stored from schema 105, under history retention. |
| `proposal_resolved` | `info` | A proposal was settled: `proposal` and `outcome` (`run`, `rejected` by the human, or `dropped` when its target or its proposer's permission was gone, or when its proposer or the lead is no longer a configured supervisor). Stored from schema 105, under history retention. |

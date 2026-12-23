# Queries on `history.db` for diagnosis

Open the file read-only. No daemon is needed, and the writer is not disturbed. Bind IDs with `.parameter set`:

```sh
sqlite3 -readonly -header -column "$AGENTS_HOME/history.db"
sqlite> .parameter set :task 'task-20261111-153001-k3x9'
sqlite> .parameter set :round 'round-20261111-153001-q1w2'
sqlite> .parameter set :team 'team-20261111-153000-t5m8'
```

Times are UTC text (`2026-11-14T08:13:10.000000000Z`): compare with UTC prefixes such as `'2026-12-22T10:00'`. For the
runs, prompts, steps, commits and changed files of a run or round, and every table, see `docs/history.md`, "Asking with
`sqlite3`". `agent log` prints most of this without SQL.

`daemon_logs` has the columns `id`, `first_at`, `at`, `level`, `module`, `event`, `team`, `task`, `run`, `message`,
`fields` (a JSON object), `count` (identical warnings are coalesced: `first_at` is the first time, `at` the last) and
`cut`. `daemon_log_rounds (log, position, round)` links a row to its rounds.

```sql
-- warnings and errors of a task, newest first
SELECT at, level, event, count, message, fields FROM daemon_logs
WHERE task = :task AND level IN ('warn', 'error') ORDER BY id DESC LIMIT 50;

-- every log row of a round
SELECT l.at, l.level, l.event, l.task, l.message FROM daemon_log_rounds AS r
JOIN daemon_logs AS l ON l.id = r.log WHERE r.round = :round ORDER BY l.id;

-- how the runs of a task ended (add e.final_message for the last words);
-- a stopped run with no stop-cause row was stopped by the human (or is from an older history)
SELECT r.at, r.run, r.agent, r.role, r.why, e.how, e.outcome, e.exit_code, c.cause
FROM runs AS r LEFT JOIN run_ends AS e ON e.run = r.run LEFT JOIN run_stop_causes AS c ON c.run = r.run
WHERE r.task = :task ORDER BY r.at, r.rowid;

-- hand-overs in a team: who held the task before, who holds it now, and why
SELECT at, task, json_extract(fields, '$.from') AS from_agent, json_extract(fields, '$.to') AS to_agent,
       json_extract(fields, '$.reason') AS reason
FROM daemon_logs WHERE event = 'task_handed_over' AND team = :team ORDER BY id;

-- the gates of a task: head, outcome, log file
SELECT at, json_extract(fields, '$.head') AS head, json_extract(fields, '$.outcome') AS outcome,
       json_extract(fields, '$.log') AS log
FROM daemon_logs WHERE event = 'gate_finished' AND task = :task ORDER BY id DESC LIMIT 20;

-- what the harness decided about a team's rounds (sent_back, asked_human, gate_reused, team_asleep, member_stuck, ...)
SELECT at, task, json_extract(fields, '$.outcome') AS outcome, message FROM daemon_logs
WHERE event = 'checks_decided' AND team = :team ORDER BY id DESC LIMIT 30;

-- questions, answers and notices of a task
SELECT at, event, message, fields FROM daemon_logs
WHERE task = :task AND event IN ('questions_answered', 'questions_file_invalid', 'questions_self_answered',
                                 'notification_sent') ORDER BY id;

-- the daemon's life: starts, stops, crashes, outages, slow steps
SELECT at, event, message, fields FROM daemon_logs
WHERE event IN ('daemon_started', 'daemon_stopped', 'daemon_panicked', 'daemon_task_failed', 'state_save_failed',
                'daemon_outage_recorded', 'owner_busy') ORDER BY id DESC LIMIT 40;

-- the most frequent warnings since a time
SELECT event, sum(count) AS n FROM daemon_logs
WHERE level = 'warn' AND at >= '2026-12-22T00:00' GROUP BY event ORDER BY n DESC;

-- failed git, agentbus and GitHub calls of a task (code = exit code or HTTP status)
SELECT at, tool, operation, code, outcome, substr(stderr, 1, 160) AS error FROM outside_calls
WHERE task = :task AND outcome <> 'ok' ORDER BY id DESC LIMIT 20;
```

Retention can remove old rows: `[history] keep_days` (closed rounds), `[log] keep_days` (log rows of no round) and
`[log] calls_keep_days` (outside calls, 14 days by default). A row that is missing may have expired.

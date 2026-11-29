# Task: a team simulator — fake agents, fake GitHub, a fake clock, every fault

Status: plan, not started. Decisions of the human of 29.11.2026; the order is: after the fixes of #410 and #412.

## Why

Most of the bugs of the last weeks (#407, #410, #412, the handovers, the replacements) appear only when a whole team
runs for hours: a shift after a fix pass, a 409 on a merge, an agent busy elsewhere, a restart in the middle of a
run. Today they are found on the live installation, at the price of real runs, real quota and hours of waiting, and
proven afterwards by a process test written by hand. The simulator runs the real daemon with fake agents, a fake
GitHub and a fake clock, so that the same situations are produced in seconds, on purpose, as often as needed — and
a situation that shows a bug becomes a frozen regression test.

## Decisions (made; not to be reopened)

- D1 **Two ways to drive it.** A live sandbox — its own `AGENTS_HOME`, its own daemon — in which faults and human
  actions are injected by command while one watches `agent status` and `agent log`; and scenario files, which are the
  same commands in a file, with `wait` and `expect` lines, played to the end with a pass/fail result.
- D2 **A fake clock that jumps by command.** The sandbox's time stands still; `agent _sim time +2h` moves it, and the
  daemon then does what it would do at that moment. It never goes back.
- D3 **agentbus follows the same clock** when the sandbox gives it one; without it agentbus keeps real time, as now.
  This task asks for `agentbus/` changes: those PRs pass `make gate-full`.
- D4 **Every kind of fault**: the agent CLI, GitHub, the daemon and the host, and the human's actions.
- D5 **A fake agent with the full protocol**: it commits and pushes, calls the real agentbus tools through the MCP
  configuration the daemon gives it, opens and reviews pull requests on the fake GitHub, writes questions files, and
  logs every step so that `agent log` shows it.
- D6 **In the repository, hidden**: hidden `agent _sim ...` subcommands and a second binary `agent-sim-cli` in the
  `agent` crate, documented in `README.long.md` in a section for developers. Not in `agent --help`.
- D7 **Never the live installation** (rules S1–S6 below hold in every PR).

## Safety rules (every PR, tested)

- S1 `agent _sim` works only on an `AGENTS_HOME` that `agent _sim up` created: it has `sim/marker` with the sandbox's
  ID. Any other home is refused, naming it — also when `AGENTS_HOME` is unset.
- S2 `agent _sim up` refuses a home whose `agent.sock` answers (a daemon it did not start lives there).
- S3 The configuration `agent _sim up` writes has: every `[binaries]` CLI pointing at `agent-sim-cli`, no
  `notifications.command` (no ntfy, no call to the human's phone), `github.api_base` on `127.0.0.1`, a token that is
  not a token (`sim-not-a-token`), `[repos.sim-repo] gate` = the simulated gate. `_sim up` and `_sim play` refuse a
  sandbox whose configuration was changed to name any other CLI binary.
- S4 No systemd unit. The sandbox daemon is a child of `agent _sim up`; its PID and the fake GitHub's PID are in
  `sim/pids`; `agent _sim down` and the fault `daemon kill` signal only those PIDs, after checking that each is still
  the process it recorded (its start time).
- S5 The simulated gate never takes the machine's test lock (`/tmp/.make.command.lck`); "lock busy" is simulated by
  the simulated gate's answer, not by holding the real lock.
- S6 No network beyond loopback; the bare repository and every file are under the sandbox's directory.

## Design

### The sandbox (`agent _sim up DIR [--agents N] [--investigators N] [--workers N]`)

- Creates `DIR` as an `AGENTS_HOME`: `agents.toml` (S3), `secrets.toml` with the fake token, `sim/marker`,
  `sim/clock` (D2), a bare repository `DIR/remote/sim-repo.git` with one commit (a `Makefile`, a `README.md`, a
  `src/` file), and a checkout `DIR/work/sim-repo` to run `agent run` in.
- The checkout's `origin` is a GitHub URL of the fake slug, mapped to the bare repository by git's
  `url.<bare>.insteadOf` in the checkout's and the sandbox's git configuration (as the process tests do it — verify).
- Starts the fake GitHub on a free loopback port and the daemon (`agent _sim daemon`, the same daemon as `agent daemon`
  with the sim clock injected — the daemon already takes a `SharedClock`), waits until both answer, prints the line
  `export AGENTS_HOME=DIR` and the agents' names.
- Agents get names that say what they stand for: `fake-claude-1`, `fake-codex-1`, `fake-inv-1`, `fake-worker-1`;
  their `cli` is the CLI they imitate (`claude` first; `opencode` for the workers).
- `agent _sim down DIR` stops both (S4) and leaves the directory for reading.

### The fake GitHub

- Starts from the fake of the tests (`crates/agent/src/daemon/owner/rounds/tests/fake_github.rs`, 597 lines: pulls,
  reviews, merge into the bare repository, GraphQL, comments) — **copied** into `crates/agent/src/sim/github.rs`; the
  test fake stays as it is (rule 1). A later dedupe is a separate decision of the human.
- Adds: a state file `sim/github.json` (open pulls, reviews, merges) so `agent _sim github` can print it; the faults
  of GitHub (below) read from `sim/faults.jsonl`.

### The fake agent (`agent-sim-cli`)

- Accepts the argument vector the daemon gives the CLI it imitates (claude first: the prompt, `--output-format
  stream-json`, `--mcp-config FILE`, `--resume ID`, ...) and writes the same stream format the daemon parses (the
  session record, tool-use lines, the final message with the `STATUS:` line).
- Plays a **script**: `sim/scripts/<agent>.toml`, a list of runs; each run a list of actions; the n-th run of a task
  takes the n-th entry, the last one repeats (as `team-cli.sh --scenario` does). A fault injected for the agent
  replaces its next action.
- Actions, first version:
  - outcomes: `done`, `fail`, `nostatus`, `sleep`, `questions` (writes the questions file in the daemon's format), `hang` (silent until killed);
  - work: `commit N` (N files of a few lines), `push`, `gate` (runs `agent gate`);
  - bus (D5): `bus TOOL JSON`, a call of any agentbus tool through the MCP server of `--mcp-config`, with
    shorthands for the usual ones: `board-claim`, `board-done`, `say AGENT TEXT`, `read`, `verdict approve|changes`
    for a reviewer, `delegate`;
  - provider faults: `rate-limit` (a 429 record), `overload`, `session-lost`.
- Every action writes one line to `sim/agent-log.jsonl` (time of the sim clock, agent, task, run, action, result);
  `agent _sim log` prints them, merged by time with the daemon's events.

### The fake clock (D2, D3)

- `sim/clock` holds the sandbox's time (RFC 3339, UTC, whole seconds). `SimClock` implements the daemon's `Clock`
  by reading it; `agent _sim daemon` gives it to the daemon instead of `SystemClock`. `agent daemon` is not changed.
- `agent _sim time +DURATION | AT` writes the new time (forward only; refused otherwise) and waits until the daemon
  has run one tick with it (the daemon writes `sim/clock.seen`), so that a scenario's next line sees its effects.
- What must follow the sim clock, beyond the `Timestamp::now(clock)` calls: every **duration that decides** something
  — the watchdog's silence, `round_minutes`, `lead_shift_minutes`, `replace_after_minutes`, `answer_minutes`, the
  wait before a handover, the gate's timeout. What stays real time: short polls and retry pauses, HTTP and process
  timeouts that protect against a hung helper. The PR lists every `Instant::now` / sleep / interval it keeps real and why.
- agentbus: `AGENTBUS_CLOCK_FILE` (set by the sim daemon in the environment of `agentbus serve` and of the subcommands
  it calls) makes agentbus read its time from that file: `Now()` (`agentbus/types.go:262`) and every `time.Now()` of
  a deadline (reservations, `wait_for_message`, consults, the lead registry). The pauses of its polls stay real.
  Without the variable nothing changes.

### Faults (D4) — `agent _sim fault TARGET FAULT [--times N]`

| Target | Faults |
|---|---|
| `agent NAME` | any action above as its next action (`fail`, `hang`, `rate-limit`, `session-lost`, ...) |
| `github merge\|pulls\|reviews\|graphql\|comments` | `status 409\|422\|500\|502` (409 with GitHub's "Head branch was modified" body), `delay SECS`, `closed` (the PR is closed on GitHub), `merged-elsewhere` |
| `git push` | `refused` (a pre-receive hook in the bare repository, removed after `--times`) |
| `daemon` | `kill` (SIGKILL, S4), `restart` (stop and start as the owner's restart does), `kill-during-run AGENT` |
| `gate` | `fail`, `slow SECS`, `lock-busy` (the busy answer, exit 75), `timeout` |
| `disk` | `low` (the sandbox's `[disk] min_free_gb` above the free space, then a daemon restart) |

Human actions are the real commands against the sandbox — `agent run`, `stop`, `resume`, `renew`, `swap`, `add`,
`answer` — so the simulator tests the CLI the human uses, not a copy of it.

### Scenarios (`agent _sim play FILE.sim`)

- One step per line: `up ...`, `run AGENTS... -f FILE`, `agent ARGS...`, `fault ...`, `time +D`, `wait COND [within D]`
  (D of the sim clock; the real time it may take is bounded by `--real-timeout`, default 120 s), `expect COND`,
  `down`. `#` starts a comment.
- Conditions, first version: `task ROLE@AGENT status S`, `team items done N`, `event NAME [count N]` (the daemon's log
  events), `pr N merged|open|closed`, `question open AGENT`.
- Ends with `PASS` or `FAIL <line>: <condition> — <what was seen>` and exit 0 / 1; the sandbox stays for reading.
- Shipped scenarios (`sims/`): `merge-409.sim` (#410), `shift-after-fix-pass.sim` (#412), `handover-busy-agent.sim`,
  `member-fails-after-work.sim`. Each is also a process test (`crates/agent/tests/sim_scenarios.rs`) that plays it.

## Pull requests (estimates: my estimate + 50 %; tests not counted)

| PR | What | Depends on | Lines |
|---|---|---|---|
| 1 | sandbox `_sim up/down/daemon`, S1–S6, the fake GitHub copied and served, the sim gate | — | ~1350 |
| 2 | `agent-sim-cli`: claude stream format, scripts, outcome and work actions, `sim/agent-log.jsonl`, `_sim log` | 1 | ~1200 |
| 3 | `agent-sim-cli` bus actions through the MCP configuration (an MCP client over stdio) | 2 | ~1050 |
| 4 | `SimClock`, `_sim time`, the deciding durations moved to the clock (list in the PR) | 1 (‖ 2) | ~900 |
| 5 | agentbus `AGENTBUS_CLOCK_FILE` (Go; `make gate-full`) | 4 | ~600 |
| 6 | `_sim fault`: GitHub, git push, daemon, gate, disk; the opencode format for workers | 2 | ~1350 |
| 7 | `_sim play`, the conditions, the four scenarios as process tests, `README.long.md` section | 3, 4, 5, 6 | ~1200 |

Versions: each PR raises the crates it changes (`agent` in every PR; `agent-runtime` / `agent-core` only where the
clock or a shared type changes; agentbus has no crate version). `WhatsNew.md` under `### New features`, tagged.

## Tests (each PR, written first)

- PR 1: `_sim` refuses a home without the marker (S1) and one whose socket answers (S2); the written `agents.toml`
  names only the sim CLI and no notification command (S3); `up` then `agent status` answers in the sandbox; `down`
  leaves no process of the sandbox alive; `_sim up` with a changed binary path is refused.
- PR 2: a script `done` gives a done solo task; `commit 2` + `push` + `done` leaves two commits on the task's branch in
  the bare repository; the n-th run takes the n-th entry and the last repeats; every action has its line in the log.
- PR 3: `board-claim` / `board-done` in a two-agent team ends with the item done in the bus; `say` reaches the other
  agent's `read`; a reviewer's `verdict approve` makes the fake GitHub's PR approved and merged.
- PR 4: `time +2h` makes `lead_shift_minutes = 120` due (`task_handed_over` with reason shift) without real waiting;
  `time -1m` is refused; `_sim time` returns only after `sim/clock.seen` has the new time; `agent daemon` still uses
  the system clock.
- PR 5 (Go): with the variable, `reserve` with `wait_seconds` expires when the file's time passes the deadline; without
  it, behaviour unchanged (the existing tests pass untouched); an unreadable file fails the operation with its storage
  cause, never silently with real time.
- PR 6: one test per fault row; `daemon kill` refuses a PID whose start time changed (S4).
- PR 7: each shipped scenario passes on `main` (after the fixes of #410 and #412); a scenario with a false `expect`
  ends `FAIL` with its line number.

## Open points for the human (none blocks PR 1)

- O1 The precheck before a review flags "production code that looks at whether it runs under test" (rule 6 of the
  precheck). The sim clock, `agent-sim-cli` and `AGENTBUS_CLOCK_FILE` are production code on purpose (D6). Each PR
  names it in its description; the check's question is answered "allow" with this decision.
- O2 A dedupe of the two fake GitHubs (tests vs `src/sim/`) changes a test helper — only with the human's word.


# Task: a team simulator — fake agents, fake GitHub, a fake clock, every fault

Status: verified implementation plan, not implemented.
Baseline: `main` at `7c3dbe47f23eba3ee808e751ff0b4d0d18dbedee`, 29.11.2026.
Final branch alignment: `main` at `8cfca3bf549bc11202c175b74faa83c1d19a62f7`; its allowance-retention fix does not change this design.
Start implementation after the fixes of #410 and #412; neither fix belongs to this plan.
The research changes only this document; no simulator behaviour has been run.

## Why

Run the real daemon with fake agents, a fake GitHub and a shared logical clock.
Reproduce whole-team failures without real providers, accounts, repositories or hours of waiting.
Turn each reproduced failure into a frozen regression test.
Keep the live sandbox and the scenario runner on the same implementation.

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

S1–S6 hold in every PR (D7). A PR that adds an entry point — a command, a binary, a hook, a server — tests each rule that entry point could break.

- S1 Create a new, private directory with `agent _sim up DIR`; refuse an existing nonempty directory.
  Bind `sim/marker` to the canonical root, owner and a random sandbox ID; version the marker format.
  Refuse absent, malformed, foreign, symlinked or mismatched markers before opening state or signalling a process.
  Require an explicit sandbox home; never fall back to the installation's default home.
  Revalidate the marker for every `_sim` entry point, the fake CLI and the git hook.
- S2 Refuse a responding `agent.sock` before writing a home, and refuse a held home lock even if its socket is absent.
  Acquire ownership atomically; two concurrent `up` commands must not both succeed.
  Never unlink another daemon's socket or repair an unmarked directory.
- S3 Pin every provider binary to the built `agent-sim-cli`; instantiate only supported Claude/opencode agents.
  Pin `agentbus`, the harness executable and the simulated gate to their validated binaries.
  Disable external notification commands, editors, real Serena, skills and real provider accounts.
  Leave Serena absent by default; reminder scenarios may name only the validated inert simulator shim.
  Use only the fake GitHub's numeric loopback endpoint and `sim-not-a-token`.
  Validate all executable, configuration, repository and MCP paths, not only the provider paths.
  Refuse a changed executable, escaping symlink, gate command, endpoint, remote or account configuration.
  Validate at startup and before starting another process; configuration tampering is a failure, not a fallback.
- S4 Keep a foreground supervisor for `up`; print the environment for use in a second terminal.
  The supervisor owns and waits for the daemon, fake GitHub, MCP servers, agents and gate processes it starts.
  `play` owns the same supervisor; neither mode creates a systemd unit or an unowned background task.
  Record sandbox ID, role, PID, process start identity and executable identity in `sim/pids`.
  Authenticate `down`, `kill` and `restart` against those identities; never signal a reused PID or a foreign group.
  Enable Linux child-subreaper ownership before spawning; use the existing rustix process API.
  After daemon death, join adopted descendants as well as direct children; do not race their normal owners.
  Bound shutdown, reap descendants, and retain the directory and failure logs.
  Recover after supervisor death only from validated ownership records; refuse ambiguous ownership.
- S5 Invoke the simulated gate through Rust, never through this repository's Makefile or `tools/test-lock.sh`.
  Simulate exit 75 without opening, waiting on or holding `/tmp/.make.command.lck`.
  Keep the real `agent gate` client and daemon gate record path; do not forge `gate.json`.
- S6 Confine writes, sockets, logs, temporary files, repositories and all scenario paths to the canonical sandbox.
  Reject absolute paths, traversal, escaping symlinks and git remotes that escape it.
  Permit network connections only to the fake GitHub's bound loopback address; refuse redirects elsewhere.
  Permit git's local file transport only; map the synthetic HTTPS origin before transport selection.
  Read installed binaries and OS process identity where necessary; never modify the installation or user files.
- S7 Start children with a controlled environment, isolated `HOME`, XDG directories and `TMPDIR` under the sandbox.
  Clear inherited provider credentials, proxy settings, SSH agent, editor and arbitrary git environment overrides.
  Use an isolated `GIT_CONFIG_GLOBAL`, `GIT_CONFIG_NOSYSTEM=1`, explicit invented identity and local URL mapping.
  Refuse `[git] signing_key`; disable inherited signing, credential helpers, hooks and git include files.
  Set `TEST_LOCK_FILE` inside the sandbox as defence in depth; the simulated gate still never takes a lock.
  Preserve the required sandbox variables when the fake CLI starts MCP; never inherit the human's MCP servers.
  Store mappings in the isolated config file: the run launcher itself sets `GIT_CONFIG_COUNT` for commit identity/hooks.
- S8 Constrain notification output directories, question/editor configuration and every `agent_path` entry.
  Do not rely on changing `AGENTS_HOME` to redirect `~/.claude`, other provider homes, `/tmp` or editor discovery.
  Disable agentbus's journald destination explicitly; it otherwise writes `/run/systemd/journal/socket` outside the home.
  Apply the same isolation to the human command wrapper and to daemon restarts.
- S9 Serialize clock advances, fault consumption and run counters across processes.
  Use bounded, versioned records with atomic replacement; retain prior readable formats once shipped.
  Count a fault once at its named request/action boundary; persist remaining uses before reporting consumption.
  Refuse malformed state and clock regressions; never silently use the real clock.
- S10 Keep scenario commands and fake-agent actions typed and allowlisted; provide no arbitrary shell action.
  A fixture script is evidence of behaviour, not permission to execute its shell text in the simulator.
  Use a Rust dispatch mode of `agent-sim-cli` for the bare repository's pre-receive hook; add no shell script.

## Design

### Boundaries and availability

Put pure script, fault and condition types/parsers in `agent-core/src/sim/`.
Put filesystem, git, HTTP, MCP and child-process effects shared by both binaries in `agent-runtime/src/sim/`.
Keep daemon startup and hidden command wiring in `agent/src/sim/`.
Add `agent/src/bin/agent-sim-cli.rs` as a thin second binary; preserve `agent` as the default binary.
Use the existing serde/TOML dependencies in core and serde/JSON/Tokio in runtime; add no dependency.
Use existing Tokio networking; declare runtime's required `net` feature explicitly instead of relying on feature unification.
The agent binary already enables it; do not add an HTTP-server dependency.
Add hidden commands through the existing explicit clap builder and test that ordinary `agent --help` omits them.
Keep unfinished library slices unreachable from commands; do not expose an unsafe partial `up`.
Apply the repository's scoped, reasoned PR-5 dead-code expectation only where necessary; list it in that PR.
Do not change existing test helpers or fixtures; new characterization and simulator tests use new files.
Document each newly exposed interface in `README.long.md` in its own implementation PR.

### The sandbox (`agent _sim up DIR [--agents N] [--investigators N] [--workers N]`)

Create `agents.toml`, fake mode-0600 `secrets.toml`, `sim/marker`, `sim/clock` and isolated home/config/temp directories.
Copy the repository prompt catalog into `DIR/prompts`; guard-commit loads it there even with a daemon prompt override.
Validate the socket pathname, including its temporary bind path, against the platform limit before starting.
Find `agent-sim-cli` next to `std::env::current_exe()` (the same directory as `agent`); refuse `up` when it is absent, naming the path.
The documented install copies only `target/release/agent`: the developer section of `README.long.md` adds `install -m 755 target/release/agent-sim-cli ~/.local/bin/agent-sim-cli` after `cargo build --release --locked -p agent`; tests find the binary in the cargo target directory.
Create a local bare repository at `DIR/remote/sim-repo.git` and checkout at `DIR/work/sim-repo`.
Seed and push `main`, one commit, a README and a source file; use invented identities.
Set `[repos.sim-repo]` to that base; verify its local and remote tips agree before admitting a run.
Use `[disk] low_free_gb = 0` and `min_free_gb = 0` normally; inject the low-space fault separately.
Use `[plan] bounces = 0` for basic orchestration scripts; dedicated plan scenarios supply valid plans and enable checks.
Set origin to `https://example.com/org/sim-repo.git` and map that exact URL to the bare repository.
Install the mapping in the checkout and the isolated global git config, so worktrees and new checkouts resolve it.
The process tests establish the checkout-local mapping; the isolated global mapping is additional simulator work.
Name agents `fake-claude-1`, investigators `fake-inv-1` and opencode workers `fake-worker-1`.
Default to three normal agents, two investigators outside the team and one opencode worker.
List spare normal agents in `[replacement] agents`; validate the reviewer count against the requested team.
Do not advertise a fake Codex or Antigravity agent before its stream protocol exists.
Start the fake GitHub on `127.0.0.1:0`; record the chosen address before starting the daemon.
Start `_sim daemon` through the normal startup path with an injected clock, timing policy and isolated environment.
Wait for readiness by observable socket/server state, with a bounded real timeout.
Print the canonical home, agent names and the isolated command invocation for a second terminal.
`_sim down DIR` stops only the recorded sandbox tree and leaves files for inspection.

### The fake GitHub

Use the 597-line test fake as a behavioural reference; leave it unchanged.
Port its behaviour into runtime modules with typed errors, bounded input and owned async tasks.
Do not copy its ignored errors, unchecked JSON access, synchronous git calls inside handlers or abort-only cleanup.
Persist pulls, reviews, comments, stable IDs, heads and merge results in versioned `sim/github.json`.
Record requests and fault consumption with deterministic sequence numbers.
Implement these routes against one repository slug:

| Harness route | Required behaviour |
|---|---|
| `GET /repos/{slug}/pulls?state=open&head=...` | Filter state and head; return repository/base/head identity, draft and merged state. |
| `POST /repos/{slug}/pulls` | Create a pull and stable node ID; reject invalid/duplicate heads as specified. |
| `GET/PATCH /repos/{slug}/pulls/{n}` | Read current head; update title/body/state; handle closed and reopened pulls. |
| `PUT /repos/{slug}/pulls/{n}/merge` | Check the supplied head SHA; perform the merge in the bare repository; report the resulting SHA. |
| `POST/GET /repos/{slug}/pulls/{n}/reviews` | Preserve author, commit and APPROVED/CHANGES_REQUESTED/COMMENTED state; list reviews. |
| `POST/GET /repos/{slug}/issues/{n}/comments` | Preserve author and stable comment ID; list comments. |
| `PATCH /repos/{slug}/issues/comments/{id}` | Edit the requested comment, not only comment 1. |
| `POST /graphql` | Handle `markPullRequestReadyForReview` and clear draft state. |

Support the client's pagination and trusted-author filtering, including empty and multiple pages.
The test fake lacks the GET review/comment collections and general comment-ID editing; add these explicitly.
Model a changed head independently from a merge refusal; repeated reads must see the new head.
For #410 return `{"message":"Head branch was modified. Review and try the merge again."}` with status 409.
Do not implement the production fix here; the regression scenario requires that fix first.
`_sim github` prints the persisted world; it does not query real GitHub.

### The fake agent (`agent-sim-cli`)

Accept these actual argument orders; optional groups appear only when supplied:

```text
claude: -p --output-format stream-json --verbose --dangerously-skip-permissions
        --mcp-config FILE --max-turns N --strict-mcp-config
        --disallowedTools LIST --disable-slash-commands --settings FILE
        [--model MODEL] (--session-id ID | --resume ID) EXTRA_ARGS... PROMPT
opencode: run --standalone --format json --auto [-m MODEL] EXTRA_ARGS...
          [--session ID] -- PROMPT
```

Accept the adapter's full disallowed-tools value; do not infer run identity from a nonexistent `AGENT_NAME` variable.
Read the prompt argument, including the long-prompt indirection to the run's `prompt.md`; stdin is null for agent runs.
Read Claude MCP from `--mcp-config`; read opencode MCP from `OPENCODE_CONFIG_CONTENT`.
Opencode also receives `OPENCODE_DISABLE_AUTOUPDATE=1` and `OPENCODE_EXPERIMENTAL_BASH_DEFAULT_TIMEOUT_MS=600000`.
The launcher adds `AGENTS_HOME`, PATH, account/provider variables and git identity/hooks; the process sets PWD to the worktree.
Bind fake identity through validated simulator extra arguments and the run's MCP/task context, including MCP-free reviews.
Reject an unsupported provider mode rather than accidentally invoking a real CLI.

Emit Claude `system/init` session/model, assistant/user text and tool blocks, and `result` final/session/error records.
Cover assistant message IDs and per-call usage, result output/cost totals, `error_max_turns`, tool-result errors and stderr.
Emit `rate_limit_event.rate_limit_info` with status and `unifiedWindows` (`five_hour`, `seven_day`, utilization, resetsAt).
A bare invented HTTP 429 record is not the provider protocol; reproduce the records the refusal classifier consumes.
Emit opencode `sessionID`, `text.part.text`, `tool_use.part`, `step_start`, `step_finish` IDs/tokens/reason and `error`.
Cover a final text-only stream, interrupted streams, duplicate usage IDs, changed sessions and missing final status.
Use typed emitters for common records and a bounded JSONL fixture action for malformed/unusual streams.
Log each action to `sim/agent-log.jsonl` with sim timestamp, stable sequence, agent, task, run, action and result.
Merge by timestamp and sequence in `_sim log`; keep model-visible output separate from simulator diagnostics.

Store scripts as `sim/scripts/<agent>.toml`; each run contains an ordered list of typed actions.
Select runs by a persisted task/agent attempt counter; define replacement/resume semantics and test restart recovery.
Repeat the last entry when exhausted; reject an empty script.
The old fixture counts attempts in a worktree's `.fake-runs`, not in a global agent counter.
Consume an injected agent fault at the next action boundary, including a barrier that is already waiting.

| Action family | First-version primitives |
|---|---|
| Outcome | `done`, `fail`, `nostatus`, `sleep` (= STATUS: SLEEPING), `exit CODE`, `hang`, `hang-before-session`, `fail-before-session`, explicit final report. |
| Questions | Write a valid numbered questions file; separately model absent, malformed, already-answered and repeated questions. |
| Files | Confined write/remove/append and atomic publish; dirty tracked/untracked/ignored files; released write barriers. |
| Git | `commit N` means N commits, one generated file each; push, switch/merge/cherry-pick named sandbox branches, inspect clean/head state. |
| Gate | Call the real `agent gate` client; leave a stale gate by committing afterwards; simulate gate source failure through the gate service. |
| Reports | Structured findings, FIXED answers, VERDICT/DELIVERED/RETURNED/SPLIT lines and arbitrary bounded final text. |
| Coordination | Wait for a named barrier, prompt predicate, state/event or logical time; ignore/read messages deliberately. |
| MCP | `bus TOOL JSON`; typed shorthands for claim/done/message/read/delegate/investigation/quiz/consult. |
| GitHub | Typed create/review/comment actions against the sandbox API when the script explicitly models an agent doing so. |
| Provider | Stream/tool/search activity, context/usage, quotas/reset, limit windows, max-turns, overload, session loss and tool/error-tail records. |

Independent first/opinion reviewers receive no MCP server.
A reviewer emits a verdict/report; the daemon posts its review to GitHub.
Do not implement `verdict approve` as an imaginary agentbus tool.

### Fixture coverage and deliberate limits

The current fixture has 117 action case arms, 128 alternative patterns, plus prompt/deaf transformations; not 68 actions.
Use the following crosswalk when adding scenario tests; do not port its shell interpreter:

| Fixture families (line anchors in `team-cli.sh`) | Simulator coverage |
|---|---|
| Investigations/conflicts/splits/retries, 325–390 | MCP requests, branch/file changes, reports, barriers and persisted run scripts. |
| Opencode/startup/provider/turn-limit/quota, 398–461 | Both protocol emitters, context/usage/reset records and explicit failures. |
| Review/opinion/retry/verify/partial findings, 465–647 | Structured reports, gate/work actions, prompt checks and state barriers. |
| Delivery/adoption/return/integration, 669–698, 898–925, 1063–1102, 1235–1265 | Typed git operations, bus calls, DELIVERED/RETURNED reports and ownership assertions. |
| Dirty/clean/deaf/hold/replacement/session/tool errors, 711–896 | Confined file primitives, message policy, barriers, session IDs and tool records. |
| Fix/answer/work/gate, 929–1062 | Scripted fix passes, commit/gate ordering, answers and changes to the sandbox source. |
| Streams/questions/briefing/split/worker, 1104–1265 | JSONL records, question files, prompt predicates, split reports and delegation. |

Replace `slowdone`/`slowfail` sleeps with logical-time or state barriers.
Replace arbitrary `script:*` shell bodies with the typed primitives needed by each scenario.
Keep execution of arbitrary shell fixture scripts, real Serena, real providers and remote multi-node services under Later.
Do not claim byte-for-byte equivalence with every fixture action; add a named regression case before claiming coverage.

### MCP over stdio

Spawn only the validated `agentbus` server declared in the run's MCP configuration.
Claude's shape is `mcpServers.agentbus.{command,args}`; opencode uses `mcp.agentbus.command` as an argv array.
The daemon supplies `serve --agent NAME --task TASK --task-dir DIR --repo REPO --worktree DIR --branch BRANCH`
plus `--team TEAM --home HOME --dir BUS`, optional `--workers LIST`, and the plan/tier/role flags.
The plan flags include `--tier`, `--role`, `--investigations`, and where applicable `--plan PATH --agent-cmd agent`.
Preserve the sandbox environment, including the clock file, when spawning the server.
Perform newline-delimited JSON-RPC initialize, initialized notification, tools/call and response-ID correlation.
Use the protocol version accepted by the existing handshake fixture (`2024-11-05`).
Handle JSON-RPC errors, tool `isError`, malformed/truncated output, EOF, stderr and child exit explicitly.
Bound request/response size, pending calls, startup and teardown; cancel and join every owned task/process.
The workspace has one-shot test writers, not a reusable response-reading Rust MCP client.
Implement the client with existing Tokio and serde_json; do not add a crate or invoke agentbus via a shell shortcut.

### The fake clock (D2, D3)

Store whole-second RFC 3339 UTC in `sim/clock`; initialize it once and never move it backwards.
Serialize advances and publish atomically; validate overflow, invalid text, missing files and backwards input.
`agent _sim time +DURATION | AT` returns after publication, not after all consequences have settled.
Delete the proposed `sim/clock.seen` promise: one owner-loop iteration does not drain queued team work.
Use `wait COND` after a jump; the supervisor bounds the real time it may take.
Use a short sandbox tick (target 100 ms) without changing production defaults.

Factor daemon command startup once; keep signals, log setup, recovery and shutdown on the normal path.
Inject `SharedClock` and a separate elapsed-deadline policy through additive entry points.
Preserve existing constructors, struct literals and defaults used by frozen tests.
`Clock::now()` is infallible and synchronous: use a validated cached value, refreshed by an owned async watcher.
Fail startup on an unreadable/invalid clock; after startup freeze the last valid value while reporting a fatal health failure.
Stop admitting work and shut down the owned sandbox on that failure; a frozen cache is not successful recovery.
Fail scenario waits on unhealthy clock state; never disguise that failure as a successful advance or use real time.
Use the sandbox clock for status ages, log reminders and debug ages as well as daemon decisions.
Use an environment-aware clock factory and additive debug entry point; ordinary homes retain SystemClock.

Already clock-based: round limits, lead shifts, replacements, investigation answers, handover busy deadlines,
worker runtime/pool waits, asleep/idle checks, quota/rate-limit wakes, history retention and timestamped events.
Do not rewrite these decisions merely to make time injectable.
Move only the sandbox's real-time deciders onto the logical elapsed source:

- Watchdog silence: observe output activity and hold/release transitions and stamp them with logical time.
  Do not subtract real file mtimes from logical time; handle truncation and activity at the jump boundary.
  Preserve hold semantics while a gate queues/runs and reset silence correctly on release.
- Gate timeout: arm a cancellable logical deadline; a forward jump must wake the timeout check.
  Retain the existing real-time policy for ordinary daemon entry points and existing tests.

Keep protective process/HTTP/git/MCP timeouts, stop grace, retry pauses and polling on real time.
Keep real `Instant` measurements that describe latency; do not use them to decide simulated business deadlines.
Document the retained reads in the audit below.
Timestamp every sandbox git commit producer at execution time: seed, fake agent, fake GitHub merge and daemon merge/bring-over.
Do not set commit dates only once in the supervisor's environment; later clock jumps must affect later commits.
Git commit times feed idle detection and commit reminders; stale real dates after a jump are not harmless.
History rows and configured daemon log timestamps already receive the shared clock; retain their existing formats.

### agentbus clock

Set `AGENTBUS_CLOCK_FILE` in the isolated daemon environment; its subcommands and fake-CLI MCP children inherit it.
Without the variable retain existing behaviour and exit codes.
Validate the clock before serving requests or executing a timestamped subcommand; propagate typed startup errors.
Keep one documented process-owned clock source; `Now()` retains its infallible signature and whole-second precision.
Refresh safely outside a bus-state lock; on later read failure freeze, warn once and stop accepting clock-dependent calls.
Expose that failure to the supervisor and terminate the owned server; never acknowledge a successful operation on a failed read.
Preserve the legacy local-time timestamp encoding; convert the UTC file value to local time before formatting.
Do not change old persisted Timestamp values or reject legacy state.
Stamp bus log records with the logical clock too; slog supplies wall-clock record times outside explicit `time.Now` calls.
Add a documented file-only log destination setting for sandbox processes; retain file-plus-journal as the ordinary default.
Route reservation/message deadlines, consult expiry and quiz age through the same clock as `Now()`.
Keep real polling pauses and diagnostic duration measurements.
Audit direct registry timestamp reads too; do not let a clock-enabled agentbus command silently use another logical clock.
Keep remote multi-node simulation out of v1; do not launch those services in the sandbox.
Add any operation error causes to `errors.json`, generate errors, and run `make gate-full` for these PRs.

### Faults (D4) — `agent _sim fault TARGET FAULT [--times N]`

Validate positive bounded counts and selectors before storing a fault.
Scope agent faults by agent/task/run/action and GitHub faults by method/route/PR when needed.
Specify precedence for overlapping faults; persist consumption so restart cannot replay a spent fault.
A delayed action/request waits for logical time or a release barrier, under a real safety timeout.
Use separate malformed/disconnected responses to exercise transport failures; do not conflate them with HTTP status.

| Target | Faults and observable proof |
|---|---|
| `agent NAME` | Any typed action; missing/changed session, failed tool after dirty/committed work, missing status, quota/overload/max-turns, hang; assert run outcome, retained work and usage. |
| `github merge/pulls/reviews/graphql/comments` | 409/422/500/502, logical delay, malformed body, disconnect, closed/reopened, head changed, merged elsewhere; assert request count, body, SHA and final PR state. |
| `git push` | Refused N times by the confined Rust pre-receive hook, then allowed; assert remote refs and consumed count. |
| `daemon` | Kill, graceful restart, kill-during-run at an observable action barrier; assert recovered tasks, work, ownership and no duplicate run. |
| `gate` | Fail, logical slow, exit-75 lock-busy, timeout, then recovery; assert gate result/head/cleanliness and process cleanup. |
| `disk` | Low-space report and recovery through injected surroundings at restart; assert pause/question/resume without filling any disk. |

Human actions remain the real `run`, `stop`, `pause`, `unpause`, `resume`, `say`, `renew`, `swap`, `remove` and `answer` commands.
There is no `agent add` command on main; remove it from the proposed interface and do not invent it here.
Use an isolated environment wrapper for them; do not implement alternate copies of command logic.

### Scenarios (`agent _sim play FILE.sim`)

One typed step per line: `up`, `run`, `agent ARGS...`, `fault`, `time`, `wait`, `expect`, `down`; `#` starts a comment.
Parse quoting, comments, Unicode, missing arguments and invalid selectors explicitly; never evaluate shell syntax.
Confine included briefs/scripts to the sandbox or copy validated inputs into it before running.
`wait COND [within D]` observes state/events; D is a logical deadline and does not automatically advance the clock.
A wait also has a real safety timeout; the default for a whole interactive scenario is 120 s, not 120 s per step.
Conditions include task/agent/role status, run/attempt, item counts, scoped event counts, PR state/head,
open questions, task holder, notification text/count, agent action/barrier, git head/cleanliness, gate result and pending/consumed fault count.
Resolve team/task IDs from `run` results; do not rely on random IDs or globally ambiguous agent names.
Return `PASS`/0 or `FAIL <line>: <condition> — <observed>`/1, preserving logs and the sandbox.
On any failure or interruption stop only owned processes and report cleanup failure too.

Ship `merge-409.sim`, `shift-after-fix-pass.sim`, `handover-busy-agent.sim` and `member-fails-after-work.sim`.
Play those files from new process tests in `crates/agent/tests/sim_scenarios.rs`.
Add focused scenarios for the production gaps identified in V13; do not duplicate the scenario engine in tests.
Do not claim the #410/#412 scenarios pass on this research baseline; their fixes are prerequisites.

## Pull requests (base estimate + 50%; tests not counted)

The original seven slices omitted isolation, protocol breadth and production adaptation costs.
Use the following smaller slices; each remains independently buildable and keeps unfinished commands unreachable.
Estimates count additions and deletions, documentation and hand-written scenario files; exclude only PR-1 exemptions.
Re-estimate before each slice; split again before coding if its base-plus-reserve exceeds 1500.

| PR | Deliverable and files | Depends on | Base + 50% |
|---|---|---|---|
| 1 | Pure sandbox/script/action IDs, bounds, errors and TOML parsing; `agent-core/src/sim/`, core export, docs | — | 500 + 250 = 750 |
| 2 | Confined filesystem/environment/git setup and simulated gate entry; `agent-runtime/src/sim/sandbox/`, `agent/src/sim/guard.rs` | 1 | 800 + 400 = 1200 |
| 3 | Fake GitHub transport, persisted world and read routes; `agent-runtime/src/sim/github/` | 1, 2 | 900 + 450 = 1350 |
| 4 | Fake GitHub writes, review/comment semantics and real local merges; same module split by domain | 3 | 750 + 375 = 1125 |
| 5 | Claude stream emitter, script attempts/outcomes/logging and second binary; `agent-runtime/src/sim/cli/`, `agent/src/bin/agent-sim-cli.rs`, Cargo metadata | 1, 2 | 900 + 450 = 1350 |
| 6 | Confined work/git/gate/question/report/barrier actions and GitHub actions; `agent-runtime/src/sim/actions/` | 4, 5 | 900 + 450 = 1350 |
| 7 | Stdio MCP client and bus actions; `agent-runtime/src/sim/mcp/`, action dispatch | 5 | 750 + 375 = 1125 |
| 8 | Opencode argv/config/stream support and provider failure records; `agent-runtime/src/sim/cli/opencode.rs` | 5 | 650 + 325 = 975 |
| 9 | Clock file/cache/health, daemon startup factoring and human display clocks; runtime sim clock, agent sim clock command, `commands/daemon.rs`, `environment.rs`, status/log/debug | 1, 2 | 900 + 450 = 1350 |
| 10 | Logical watchdog/gate deadlines, hold activity and all commit dates; `run.rs`, `run/hold.rs`, `process.rs`, daemon gate/startup, git and sim actions | 6, 9 | 900 + 450 = 1350 |
| 11 | agentbus clock source, typed startup failures, deadline/registry/log timestamps, file-only logging and legacy fixtures; `agentbus/clock.go`, timestamp/deadline callers, errors and logs | 9 | 900 + 450 = 1350 |
| 12 | Safe `up/down/daemon`, supervisor/readiness/recovery and command environment wrapper; `agent/src/sim/`, hidden CLI wiring | 2, 4, 6, 7, 8, 10, 11 | 900 + 450 = 1350 |
| 13 | GitHub faults, git refusal hook, durable consumption and `_sim github`; sim GitHub/fault/hook modules | 4, 12 | 800 + 400 = 1200 |
| 14 | Agent/daemon/gate/disk faults and restart injection; sim supervisor/fault modules, additive surroundings entry | 10, 12, 13 | 850 + 425 = 1275 |
| 15 | Scenario parser, condition evaluator, bounded player and diagnostics; core scenario types, runtime player, hidden command | 7, 9, 11, 14 | 900 + 450 = 1350 |
| 16 | Shipped scenarios, operator examples and final coverage audit; `sims/`, new process tests, `README.long.md` | 15; #410/#412 fixed | 700 + 350 = 1050 |

PR 11 runs both the recorded Rust gate and `make gate-full`; other slices run the recorded Rust gate.
A later slice touching agentbus or tools also runs `make gate-full`.
Raise only crates whose code a slice changes, by minor +1 from main; update Cargo.lock through Cargo.
Core/runtime-only slices do not automatically raise agent; docs/tests-only slices raise no crate.
Add WhatsNew entries and configuration documentation when required by repository policy, in the same slice.
Keep existing public CLI/socket/state formats compatible; version new simulator files from their first release.
Add pre-change fixtures before changing any persisted format; do not change existing legacy fixtures.

### Size evidence and allocation

`wc -l` on main: fake GitHub 597; Claude adapter 588; opencode adapter 555; team fixture 1266;
GitHub client 1934; agent main 1394; daemon startup 85; daemon module 589; run engine 1139; gate service 813.
These are source sizes, not proposed changed-line counts; port only the required behaviour and edit narrow seams.
PRs 3–4 budget separately for transport/store/errors (about 500), read/identity/pagination (about 300),
mutation/merge semantics (about 500), and docs/wiring/format handling (about 350), before the 50% reserve.
PRs 5–8 split stream adapters, scheduler/logs, action interpreter and MCP instead of treating a full fake CLI as one slice.
PRs 9–10 separate clock transport/display/startup from elapsed decisions and git dates; do not rewrite the owner.
PR 11 includes typed error plumbing and startup validation, not just replacing `time.Now()` tokens.
PR 12 budgets lifecycle and validation independently of repository setup and fake GitHub code.
Each estimate includes roughly 100 lines for documentation, version/wiring and errors beyond its main implementation.

### Steps a worker can do

Each row names self-contained implementation tasks after its types and acceptance tests are agreed.
Workers commit their own step; never delegate a design choice or a change to another step's uncommitted work.
Commands below are planned checks, not commands run in this research task; test runs obey the machine lock.

| PR | Worker steps (files; check) |
|---|---|
| 1 | Parse bounded scripts (`agent-core/src/sim/script/`; `cargo test -p agent-core sim::script`); implement typed IDs (`sim/ids/`; `cargo test -p agent-core sim::ids`). |
| 2 | Create isolated git config (`agent-runtime/src/sim/sandbox/git/`; `cargo test -p agent-runtime sim::sandbox::git`); validate confined paths (`sim/sandbox/paths/`; `cargo test -p agent-runtime sim::sandbox::paths`); simulated gate result emitter (`sim/gate/`; `cargo test -p agent-runtime sim::gate`). |
| 3 | HTTP framing (`sim/github/http/`; `cargo test -p agent-runtime sim::github::http`); world persistence (`sim/github/store/`; `cargo test -p agent-runtime sim::github::store`); read routes (`sim/github/read/`; `cargo test -p agent-runtime sim::github::read`). |
| 4 | Reviews/comments (`sim/github/reviews/`, `comments/`; `cargo test -p agent-runtime sim::github`); merge SHA checks (`sim/github/merge/`; `cargo test -p agent-runtime sim::github::merge`). |
| 5 | Claude emitter (`sim/cli/claude/`; `cargo test -p agent-runtime sim::cli::claude`); attempt persistence (`sim/cli/scripts/`; `cargo test -p agent-runtime sim::cli::scripts`); thin binary argv dispatch (`agent/src/bin/agent-sim-cli.rs`; `cargo check -p agent --bin agent-sim-cli`). |
| 6 | Confined file/git actions (`sim/actions/work/`; `cargo test -p agent-runtime sim::actions::work`); question/report actions (`sim/actions/reports/`; `cargo test -p agent-runtime sim::actions::reports`); barriers (`sim/actions/barriers/`; `cargo test -p agent-runtime sim::actions::barriers`). |
| 7 | Handshake/correlation (`sim/mcp/client/`; `cargo test -p agent-runtime sim::mcp::client`); config decoding (`sim/mcp/config/`; `cargo test -p agent-runtime sim::mcp::config`). |
| 8 | Opencode emitter (`sim/cli/opencode/`; `cargo test -p agent-runtime sim::cli::opencode`); provider record fixtures (new simulator tests; `cargo test -p agent-runtime sim::cli`). |
| 9 | Clock store/cache (`sim/clock/`; `cargo test -p agent-runtime sim::clock`); startup factoring (`commands/daemon.rs`; `cargo clippy -p agent --all-targets --all-features --locked -- -D warnings`); display clock selection (status/log new tests; `cargo test -p agent sim_clock`). |
| 10 | Logical gate deadline (daemon gate additive module; `cargo test -p agent daemon::gate`); watchdog activity (runtime run additive module; `cargo test -p agent-runtime sim_watchdog`); commit dates (runtime git/sim git; `cargo test -p agent-runtime sim_commit_time`). |
| 11 | Clock reader/start validation (`agentbus/clock.go`, errors.json; `make generate` and `make unit-go`); deadline/legacy cases (new Go tests; `make unit-go`). |
| 12 | Readiness/cleanup (`agent/src/sim/supervisor/`; `cargo test -p agent sim::supervisor`); hidden CLI/help (`main.rs`, new tests; `cargo test -p agent sim_help`); isolated command wrapper (`sim/command/`; `cargo test -p agent sim::command`). |
| 13 | GitHub fault matching (`runtime sim/faults/github/`; `cargo test -p agent-runtime sim::faults::github`); Rust receive hook (`sim/faults/push/`; `cargo test -p agent-runtime sim::faults::push`). |
| 14 | Ownership/restart cases (`agent sim/faults/daemon/`; `cargo test -p agent sim::faults::daemon`); gate/disk fault cases (`sim/faults/host/`; `cargo test -p agent sim::faults::host`). |
| 15 | Scenario parser (`core sim/scenario/`; `cargo test -p agent-core sim::scenario`); conditions (`runtime sim/scenario/conditions/`; `cargo test -p agent-runtime sim::scenario::conditions`); failure diagnostics (`sim/scenario/player/`; `cargo test -p agent-runtime sim::scenario::player`). |
| 16 | Write merge/handover scenarios (`sims/`; `cargo test -p agent --test sim_scenarios`); write failure/recovery scenarios (same; same check); developer usage examples (`README.long.md`; `rg -n 'agent _sim (up|play)' README.long.md`, which fails on `main` until the section exists). |

## Clock audit on main

Classify the call, not the name of its module: **injected**, **logical change**, or **real protection/diagnostics**.
The following references use the baseline above; test-only modules and inline test blocks are excluded.
`Timestamp::now` delegates to `Clock::now` at `crates/agent-core/src/state/values.rs:74`.
ID generation also uses the supplied clock at `crates/agent-core/src/ids.rs:512`.
The only runtime wall-clock implementation is `crates/agent-runtime/src/clock.rs:16`.
All production `Timestamp::now` calls in `daemon/owner.rs`, its submodules, `daemon/team/form.rs`,
`daemon/gate.rs`, runtime `run.rs` and `history/handle.rs` use supplied clocks; retain that injection.
Status's stored clock is supplied internally, but currently constructed as SystemClock; correct its factory below.

| Time read or timer | Classification and implementation consequence |
|---|---|
| `crates/agent/src/daemon/owner.rs:910`, `crates/agent-runtime/src/run.rs:710` | Real polling; a tick samples the injected clock. Keep short bounded sandbox polls. |
| `crates/agent-runtime/src/run.rs:876`, `crates/agent-runtime/src/process.rs:338` | Logical change: watchdog now and initial activity; replace only the sandbox elapsed policy. |
| `crates/agent-runtime/src/process.rs:457`, `crates/agent-runtime/src/run/activity.rs:30` | Filesystem activity time; observe changes and record logical activity instead of comparing mtime to sim time. |
| `crates/agent-runtime/src/run/hold.rs:61`, `crates/agent-runtime/src/run/hold.rs:73` | Logical change: held/released silence reference must share the watchdog policy. |
| `crates/agent/src/daemon/gate.rs:644` | Logical change: a real sleep currently decides gate timeout; a clock jump does not wake it. |
| `crates/agent-runtime/src/process.rs:349`, `crates/agent-runtime/src/process.rs:353`, `crates/agent-runtime/src/process.rs:355` | Real protection: retry an executable that is temporarily busy. |
| `crates/agent-runtime/src/process.rs:486`, `crates/agent-runtime/src/process.rs:507` | Real protection: termination grace and reap bound. |
| `crates/agent-runtime/src/process.rs:678`, `crates/agent-runtime/src/process.rs:688`, `crates/agent-runtime/src/process.rs:721`, `crates/agent-runtime/src/process.rs:723`, `crates/agent-runtime/src/process.rs:742` | Real protection: helper spawning/execution/deadline/reaping. |
| `crates/agent-runtime/src/run.rs:749`, `crates/agent-runtime/src/run.rs:858`, `crates/agent-runtime/src/git.rs:1614` | Real protection: bounded history capture and git helper deadline. |
| `crates/agent-runtime/src/github.rs:1483`, `crates/agent-runtime/src/github.rs:1493` | Real protection: retry backoff and HTTP timeout; injected response delays themselves use sim time. |
| `crates/agent-runtime/src/plan/check.rs:330` | Real protection: external board check command; simulate its result instead of waiting out a hung check. |
| `crates/agent-runtime/src/history/handle.rs:887` | Real protection: history writer response deadline. |
| `crates/agent/src/client.rs:125`, `crates/agent/src/client.rs:364` | Real protection: socket connect and conversation bounds. |
| `crates/agent/src/daemon/server.rs:178`, `crates/agent/src/commands/log/rows.rs:173`, `crates/agent/src/commands/log/rows.rs:204` | Real polling: listener retry and log follow. |
| `crates/agent-runtime/src/run.rs:568`, `crates/agent/src/daemon/gate.rs:632`, `crates/agent-runtime/src/github.rs:1426`, `crates/agent-runtime/src/git.rs:1618`, `crates/agent-runtime/src/agentbus.rs:1841` | Real diagnostic latency only. |
| `crates/agent-runtime/src/plan/check.rs:218`, `crates/agent-runtime/src/plan/check.rs:782` | Real diagnostic command duration only. |
| `crates/agent/src/commands/daemon.rs:74` | Injection seam: factor normal startup and supply the sandbox SharedClock. |
| `crates/agent/src/commands/status.rs:104`, `crates/agent/src/commands/status.rs:610`, `crates/agent/src/main.rs:1072`, `crates/agent-runtime/src/debug.rs:299` | Logical display: select the validated sandbox clock for ages/reminders/debug. |
| `crates/agent-runtime/src/history/log.rs:163`, `crates/agent/src/daemon/mod.rs:464` | Real bootstrap clock is replaced by the daemon's supplied clock before configured logging. |
| `agentbus/types.go:262` and all `Now()` callers | Logical change centrally; retain whole-second precision and legacy encoding. |
| `agentbus/main.go:720`, `agentbus/main.go:749` | Logical change: reservation wait deadline and expiry. |
| `agentbus/team.go:577`, `agentbus/team.go:611` | Logical change: message wait deadline and expiry. |
| `agentbus/consult.go:175`, `agentbus/collab.go:205` | Logical change: consult expiry and quiz elapsed age. |
| `agentbus/lead_controls.go:146`, `agentbus/lead_controls.go:229`, `agentbus/lead_operations.go:13`, `agentbus/lead_operations.go:14`, `agentbus/lead_sync.go:206`, `agentbus/node_client.go:100` | Logical registry timestamps when a clock is supplied; remote-node scenarios remain Later. |
| `agentbus/lead_notify.go:72` | Logical timestamp in notification text; delivery is disabled in the sandbox. |
| `agentbus/main.go:752`, `agentbus/team.go:615`, `agentbus/consult.go:202`, `agentbus/collab.go:319` | Real polling pauses; expiry reads logical time on the next poll. |
| `agentbus/lead_server.go:63`, `agentbus/remote_member.go:688`, `agentbus/remote_member.go:739` | Real service polling/keepalive/reconnect; these remote services are not launched by v1. |
| `agentbus/main.go:949`, `agentbus/main.go:954` | Real MCP latency diagnostic, not an expiry decision. |
| `agentbus/logging.go:91`, `agentbus/logging.go:128` | Logical log timestamp: slog supplies the record's real time implicitly; stamp it from the supplied clock. |

The `Now()` call sites are in `agentbus/normalize.go:79`, `agentbus/invest.go:103`, `agentbus/collab.go:228`, `agentbus/team.go:853`,
`agentbus/findings.go:199`, `agentbus/main.go:408` and `agentbus/consult.go:92`; route every call in those files through the central source.
No production Rust `thread::sleep` was found; source matches inside process/store/owner fixtures are test-only.
Do not rewrite filesystem mtimes used only for editor discovery or debug display; editors are disabled.

### Which jumps reach a decision

| Decision | Current trigger and evidence | Sandbox treatment |
|---|---|---|
| Round budget | Team polling, `crates/agent/src/daemon/owner/round_limit.rs:137` | Already injected; jump then wait for the round outcome. |
| Lead shift | Team polling, `crates/agent/src/daemon/owner/shift.rs:42` | Already injected; assert shift only when its other eligibility predicates hold. |
| Replacement | Review/team polling, `crates/agent/src/daemon/owner/rounds/replace.rs:95` | Already injected; test before/at/after the configured threshold. |
| Investigation answer | Owner work, `crates/agent/src/daemon/owner/investigations.rs:572` | Already injected; assert cancellation/retry state after the next processing pass. |
| Handover wait | Busy-deadline decision, `crates/agent/src/daemon/owner/takeover.rs:586`, `crates/agent-core/src/decide/busy.rs:106` | Already injected; no separate long real timer to replace. |
| Worker run/pool wait | Owner work, `crates/agent/src/daemon/owner/worker_result.rs:152`, `crates/agent/src/daemon/owner/pool_wait.rs:128` | Already injected; add deadline/reassignment scenarios. |
| Sleep/idle | Owner/team polling, `crates/agent/src/daemon/owner/rounds/asleep.rs:355`, `crates/agent/src/daemon/owner/idle.rs:22` | Already injected; activity inputs must also use logical time. |
| Quota/account wake | Owner pass, `crates/agent/src/daemon/owner.rs:3258` | Already injected; provider reset records must use the same epoch. |
| History retention | Owner maintenance, `crates/agent/src/daemon/history.rs:184` | Already injected; advance past retention and assert row state. |
| Commit reminder | Owner pass, `crates/agent/src/daemon/owner/commit_reminder.rs:245`, `crates/agent/src/daemon/owner/commit_reminder.rs:322` | Injected now, but git `%cI` is external; stamp all commit producers. |
| Watchdog silence | Run poll reads SystemTime, `crates/agent-runtime/src/run.rs:874` | A shared-clock jump currently has no effect; add logical activity/deadline policy. |
| Gate timeout | Armed real sleep, `crates/agent/src/daemon/gate.rs:644` | A shared-clock jump currently has no effect; add a logical deadline wake. |
| Bus reserve/message/consult/quiz | Polls compare direct wall time at the sites above | Recheck logical time on poll; permit bounded real polling latency. |

A daemon tick queues team inspection at `crates/agent/src/daemon/owner/teams.rs:484`;
the work is processed by the owner loop at `crates/agent/src/daemon/owner.rs:915`.
A tick acknowledgement is not a promise that the handover, subprocess or GitHub mutation has completed.
Use state barriers, not a single clock.seen file, to establish that promise.

## Tests for the implementation slices

These are required future tests, not tests executed during this documentation review.
Write new tests first and commit RED before implementation; leave every existing test/helper unchanged.
Use temporary homes, invented identity, local bare repositories and deterministic scripted barriers.
Inject IDs/randomness where assertions need stable values; otherwise capture returned IDs rather than guessing them.
Unit-test protective timers with the existing paused Tokio clock; advance logical deadlines explicitly.
Process tests wait for state, output records, socket readiness or action barriers; never sleep to make a decision happen.
Use real time only to bound a failure to make progress, not as the condition being tested.
Cap each process scenario at 20 real seconds plus 5 seconds of owned cleanup.
Cap the complete added scenario test group at 180 real seconds including cleanup; do not multiply the interactive 120-second default by steps.
On timeout report the last observed state/action and stop all owned children; a timeout is a test failure.
Measure the group at implementation time; split coverage into fast unit tests if it cannot meet that bound.

| PR | Required new acceptance tests |
|---|---|
| 1 | Script/action round-trip and Unicode; empty/exhausted runs; zero/max/overflow counts; unknown enums; invalid duration/path/ID and duplicate keys. |
| 2 | Marker/home/config/path safety below; isolated git origin fetch/push; Rust gate success/failure/75 without opening the real lock; no inherited credentials or hooks. |
| 3 | Every read route, empty/multiple pages and filtering; bounded/truncated/invalid HTTP; invalid persisted world and old-version fixture; listener/task cleanup. |
| 4 | Create/edit/close/reopen, draft GraphQL, review states/authors, comment IDs/edits, fresh heads, expected-SHA mismatch and successful local merge; errors leave consistent state. |
| 5 | `agent-sim-cli` refuses a home without a valid marker before it writes or prints anything (S1); real Claude adapter parses emitted sessions, tools, final statuses, max-turns, usage and limits; task-local attempts/repeat-last/restart; every action logged once. |
| 6 | N commits means N remote commits after push; confined dirty/clean/untracked work, stale gate, valid/missing/malformed questions, report parsing, barrier cancellation and prompt checks. |
| 7 | Initialize/initialized/call/response sequence; ID correlation; tool error vs RPC error; malformed/oversized/EOF/nonzero-exit; environment propagation; child reaping; real bus claim/done/message flows. |
| 8 | Real opencode adapter parses config/argv/session/tool/text-only/final/error/usage records; malformed records and duplicate usage do not fabricate progress or usage. |
| 9 | Atomic forward advance and same-time publication; backward/invalid/unreadable/overflow refusal; watcher failure is fatal; status/log/debug use sandbox time; normal startup keeps SystemClock. |
| 10 | Before/at/after watchdog and gate deadlines; output activity at a jump, hold/release, truncation and restart; every git commit producer uses current logical time; fixed-clock real gate tests still pass untouched. |
| 11 | Reserve, message wait, quiz, consult and registry expiry across jumps; no-variable behaviour unchanged; invalid/missing/disappearing clock fails closed; UTC/local encoding and old bus state still load; paused polls never hold flock. |
| 12 | Complete up/status/down, startup failure rollback, responding socket and held lock, concurrent up, killed supervisor recovery, PID reuse/executable mismatch refusal, no orphan process; all human commands below. |
| 13 | Every GitHub status/transport/state fault on each supported route, count N then recovery, overlap precedence, restart durability; refused push N times then remote ref advances; the hook refuses a home without a valid marker (S1). |
| 14 | Every agent/daemon/gate/disk fault below, stable-point kill/restart, retained work and no duplicate run; restoration after failure and invalid selector/count refusal. |
| 15 | Grammar errors and Unicode, scoped conditions, logical wait expiry, real safety timeout, cancellation, false expect with exact source line, cleanup failure and missing prerequisites. |
| 16 | Execute the shipped files themselves; assert history, bus, git, PR state and consumed faults for each scenario; #410/#412 cases run only after their independent fixes land. |

### Isolation proofs (S1–S10)

- S1–S2: reject unset home, missing/wrong/version-invalid marker, symlink escape, occupied socket and occupied lock before any write.
  Race two creators and assert one owner; preserve a canary beside the sandbox unchanged.
- S3: mutate each binary, `agent_path`, account, gate command, API URL and MCP command in turn; refuse the next spawn.
  Use a harmless recording executable in the outer temporary fixture; assert it was never invoked.
- S4: exercise normal shutdown, partial startup failure, cancellation and every kill/restart fault.
  Substitute a foreign PID/start identity and assert no signal; assert all owned descendants are reaped.
- S5: substitute an injected lock accessor that fails if called, and assert the simulated gate never calls it.
  Do not take or modify `/tmp/.make.command.lck` merely to test isolation.
- S6–S8: seed hostile git/global config, credentials, proxies, HOME/XDG/TMPDIR, editor and notification paths.
  Assert child environment/config/argv and every observed connection/write stay within the approved sandbox surface.
  Reject non-loopback redirects, unapproved loopback ports, alternate remotes, hooks and path traversal.
  Assert Serena, notification, editor and systemd launch recorders receive no invocation.
  Assert the bus's journal connector is never called in file-only mode; never connect to the real journal in the test.
- S9: race advances/consumers, interrupt an atomic update, restart and prove no backwards time or double fault use.
  Reject corrupt/truncated/unknown-version state and retain a fixture for every changed on-disk format.
- S10: reject shell metacharacters as executable syntax, unsupported actions and oversized raw streams.
  Test hook dispatch directly and through a real local git push; no shell script is generated.

### Fault assertions

Test each status code, not one representative GitHub status, and each method/route selector that accepts it.
For 409 assert the exact message, fresh head reread and eventual merge after the independent #410 fix.
For 422/500/502 assert the production client's distinct refusal/retry behaviour, bounded requests and recovery.
For delay/disconnect/malformed/closed/reopened/merged-elsewhere assert the resulting state and recorded request sequence.
For agent faults assert the final STATUS/refusal, retained commits/dirty files, session and usage accounting.
Distinguish a blocked run before its first session record from one with an established session.
For daemon kill-during-run wait for a named committed action before the kill; restart and assert recovery without duplicate work.
For gate fail/slow/75/timeout assert head-bound gate records and child cleanup; prove a later successful gate is possible.
Exit 75 emits the existing busy-lock answer and must not consume the per-commit failed-gate budget.
For disk low/recovery assert the disk question/pause and resumed admission; never fill disk or modify another home.
For every fault assert one-shot and N-shot consumption, invalid input, restart persistence and cleared-fault behaviour.

## Human commands in the sandbox

Run commands through the isolated environment wrapper printed by `up`; a bare `export AGENTS_HOME` is insufficient isolation.
Keep their existing CLI and socket protocol unchanged; the wrapper supplies environment and working directory only.
Use the canonical absolute home and the same built agent executable as the daemon.
Resolve actual task/team IDs from the command response and retain them for subsequent steps.

| Command | Preparation and assertion |
|---|---|
| `run` | Run in `DIR/work/sim-repo`; origin basename must match `[repos.sim-repo]` and yield a valid owner/repository slug. Seed/push the configured base and provide enough investigators. Assert base-fetch/unknown-agent/busy-agent/disk refusals as well as acceptance. |
| `stop`, `pause`, `unpause`, `resume`, `say` | Supply an existing task/team ID; observe the specified state/message transition. Questions-state tasks are not ordinary stopped tasks; answer their question instead. |
| `renew` | Use a solo/coordinator/member task with a previous run in Waiting, Stopped or Failed; assert a new session and briefing. Also assert refusal for an ineligible task. |
| `swap` | Supply a configured normal/investigator spare outside the team and outside any active run; assert holder, briefing and unchanged worktree/branch ownership. Assert worker, in-team and busy-target refusals. |
| `answer TASK -f FILE` | Write a complete answer file under the sandbox and point at the open question; assert verdict ingestion and the next run. Do not launch an interactive editor. |
| `remove` | Use only a captured sandbox team ID; assert local archival, fake-PR closure and owned worktree cleanup. |
| `add` | Unsupported on this baseline; assert ordinary CLI rejection if a scenario asks for it. No simulator alias or new production command. |

Test unpushed-base refusal with a deliberate local-only base commit; test `--allow-unpushed-base` separately.
Test missing base, malformed origin, insufficient investigators and a consumed replacement pool without reaching the network.
Use an absolute, sufficiently short root for both `agent.sock` and the temporary socket bind path.
Keep notification files under `DIR/notifications` so scenarios can assert their contents without sending anything externally.

## Production-driven scenarios

Use the issue's actual sequence of actions, not only its final status, when building its reproducer.
Open-issue reproducers may correctly report FAIL until their separate fix lands; do not claim the simulator fixes them.
Cover the primitives in passing simulator tests; promote the behavioural reproducer to a passing frozen regression with its fix.
The four required shipped passing scenarios depend on the #410/#412 fixes named at the start.

| Evidence from issue investigation | Required sequence or additional capability |
|---|---|
| #410, merge head changed | Refuse one merge with the exact 409 body, change/read the head, then permit merge; assert retry without daemon restart. |
| #412, continuation retains closed rounds | Two items, review changes, FIXED report and fix continuation; merge A while B opens; jump past shift and assert the new task holder. |
| #387 and #345, stop before session initialization | Block before emitting session/init, stop or kill, renew/swap/restart and inspect the next prompt/session. |
| #382 and PR #392, sleeping while investigation runs | Request investigation, keep investigator active across the asleep threshold, and assert notification text/count and wake count. |
| #379, reviewer/investigator Serena reminder | Configure only the inert fake Serena path, emit repeated Grep/Glob tool events and assert reminder handling; never start real Serena. |
| #293 and PRs #378/#375/#361, quota/account holds | Emit explicit reset time and five-hour/seven-day utilization windows; exercise hold, wake, resume and recurrence at controlled times. |
| #291, commit cut resets round budget | Leave dirty work and emit context usage/max-turn records; cross commit-cut and original round deadlines; assert handover keeps the original budget. |
| #330, ignored split proposal | Write the bounded split proposal file, emit SPLIT plus SLEEPING and assert question/decision handling. |
| #373, human merges a round's PR | Merge in fake GitHub before the next owner poll; assert closure of the round without demanding another commit. |
| #395/#370/#307/#280 and #406/#393/#305, integration and descriptions | Switch/merge named sandbox branches, write task/item description files and FIXED reports, and assert preserved work through fix/publication. |

Use scoped task-holder conditions after swaps/shifts; `ROLE@AGENT` alone stops identifying the same task after a handover.
Keep provider account names and reset timestamps invented; no real account is required for hold scenarios.

## Later

- Real provider execution, complete Codex/Antigravity streams and real Serena services; v1 imitates Claude and opencode.
- Arbitrary shell fixture scripts and unbounded user programs; extend typed actions when a concrete scenario needs one.
- Remote multi-node orchestration; still route clock-enabled registry operations through the supplied clock.
- #329: concurrent deletion during the background disk-usage walk; add a deterministic filesystem fault seam separately.
- #386: installed-binary mtime/version comparisons in `agent debug`; keep this out of the sandbox's team state model.
- #269: non-UTF-8 paths and orphan leaks outside the sandbox's owned process tree; do not claim host-wide cleanup coverage.
- O2: deduplicate the production/test fake GitHubs only with explicit human permission to change the existing helper.

## Precheck and compatibility

O1 is not blanket permission to modify tests or bypass the precheck.
Runtime sandbox selection is an explicit supported mode, not `cfg!(test)` or a test-framework probe.
The current Rust/Go test-probe markers are in `crates/agent-core/src/decide/checks/markers.rs:151`.
Describe the production simulator mode in each PR; if precheck nevertheless asks for an allowance, wait for the human.
Do not insert an Allow line or treat an autopilot answer as permission.
Keep existing tests frozen; use additive entry points for timing policy, fake-server tests and normal daemon startup.
Preserve existing CLI, socket and persisted state contracts; document new hidden commands and environment settings when exposed.

## Review (29.11.2026)

Baseline: main `8cfca3bf549bc11202c175b74faa83c1d19a62f7` (the research baseline was `7c3dbe47f`; line references were re-checked against this one).
M1 and final editing: inv-astra, as reassigned by the human; M2: inv-claude-sonnet; M3: inv-gemini-argon.
All shares answered; none was completed by the lead as a timeout fallback.
The original appendix is preserved in the first commit; D1–D7 retain their full original text.
No BLOCKER against D1–D7 was found; the implementation needs more, smaller PRs than the original estimate.

### V1 — Time reads

Verdict: corrected
Changed in: Clock audit on main; The fake clock (D2, D3).
Replace the blanket duration rewrite with the classified Clock audit and the smaller logical-deadline changes.
Evidence: `crates/agent-core/src/state/values.rs:74` delegates timestamps to Clock; `crates/agent-runtime/src/clock.rs:16` is SystemClock.
Evidence: `crates/agent-runtime/src/run.rs:876`, `crates/agent-runtime/src/run/hold.rs:61` and `crates/agent/src/daemon/gate.rs:644` still decide with real time.
Evidence: `agentbus/types.go:262`, `agentbus/collab.go:205`, `agentbus/main.go:720` and `agentbus/team.go:577` read real time for state/deadlines.
Evidence: `agentbus/logging.go:91` preserves slog's implicitly real timestamp; include log stamping as well as explicit reads.
Evidence: source search `rg -n 'Timestamp::now|Instant::now|SystemTime::now|thread::sleep|tokio::time' crates/*/src` plus imported timeout searches;
`rg -n 'time\.(Now|Since|Sleep|NewTicker)|Now\(' agentbus -g '*.go' -g '!**/*_test.go'` produced the classified sites above.
Exclude inline/test-only hits after checking module declarations; no production Rust thread::sleep was found.

### V2 — Jumps reach decisions

Verdict: corrected
Changed in: Which jumps reach a decision; The fake clock (D2, D3).
Keep the already injected policy comparisons; replace watchdog activity and the armed gate deadline only in sandbox timing mode.
Evidence: `crates/agent/src/daemon/owner/shift.rs:42`, `crates/agent/src/daemon/owner/round_limit.rs:137`,
`crates/agent/src/daemon/owner/investigations.rs:572`, `crates/agent/src/daemon/owner/pool_wait.rs:128` and `crates/agent/src/daemon/owner/takeover.rs:586` use supplied now/deadlines.
Evidence: `crates/agent/src/daemon/owner.rs:910` polls; `crates/agent/src/daemon/owner/teams.rs:484` queues team work.
Evidence: `crates/agent/src/daemon/gate.rs:644` arms a real sleep; `crates/agent-runtime/src/run.rs:876` compares SystemTime.
Remove the clock.seen settlement promise; wait for observable consequences after publication.

### V3 — Clock injection

Verdict: corrected
Changed in: The fake clock (D2, D3); Boundaries and availability.
Factor startup, use a validated async cache and inject elapsed policy through additive APIs; preserve normal constructors.
Evidence: `crates/agent/src/commands/daemon.rs:39` owns startup/signals and `crates/agent/src/commands/daemon.rs:74` constructs SharedClock(SystemClock).
Evidence: `crates/agent/src/daemon/mod.rs:93`, `crates/agent/src/daemon/mod.rs:377` and `crates/agent/src/daemon/mod.rs:464` carry/configure the supplied clock.
Evidence: `crates/agent-core/src/ids.rs:258` defines synchronous infallible Clock; disk I/O cannot simply be put in now().
Evidence: `crates/agent/src/commands/status.rs:104`, `crates/agent/src/main.rs:1072` and `crates/agent-runtime/src/debug.rs:299` independently select SystemClock.
Evidence: `crates/agent/src/daemon/gate/tests.rs:113` uses a fixed clock; `crates/agent/src/daemon/gate/tests.rs:324` requires a real 300-ms timeout without advancing it.

### V4 — Other processes and timestamps

Verdict: corrected
Changed in: The fake clock (D2, D3); agentbus clock; Clock audit on main.
Propagate the clock to all bus processes, stamp all git commit producers per operation and keep protective helper timeouts real.
Evidence: `crates/agent-runtime/src/agentbus.rs:1830` constructs bus command environment; `crates/agent/src/daemon/owner/start.rs:792` constructs MCP commands.
Evidence: `crates/agent-runtime/src/git/activity.rs:28` reads commit dates; `crates/agent/src/daemon/owner/commit_reminder.rs:322` consumes them.
Evidence: `crates/agent-runtime/src/history/handle.rs:596`, `crates/agent-runtime/src/history/handle.rs:675` and `crates/agent-runtime/src/history/handle.rs:745` receive shared clock timestamps.
Evidence: `crates/agent/src/commands/board_done_check.rs:92` reads gate/worktree state, not a fresh deadline; `crates/agent/src/daemon/gate.rs:385` stamps gate records with the shared clock.
Evidence: `agentbus/lead_operations.go:13`, `agentbus/lead_controls.go:146` and `agentbus/node_client.go:100` contain additional registry clock reads.

### V5 — Fake agent interface

Verdict: corrected
Changed in: The fake agent (`agent-sim-cli`); Fixture coverage and deliberate limits.
Replace guessed argv/429 output with both adapters' actual protocols; add the action crosswalk, session barriers and reports.
Evidence: `crates/agent-runtime/src/cli/claude.rs:131` builds Claude argv; `crates/agent-runtime/src/cli/claude.rs:482` parses records.
Evidence: `crates/agent-runtime/src/cli/opencode.rs:241` builds opencode argv; `crates/agent-runtime/src/cli/opencode.rs:479` parses records.
Evidence: `crates/agent-runtime/src/run/launch.rs:221` passes long prompts by file indirection; `crates/agent-runtime/src/run/launch.rs:345` builds environment; `crates/agent-runtime/src/process.rs:310` inherits ambient environment.
Evidence: `crates/agent/tests/fixtures/team-cli.sh:171` counts attempts per worktree; `crates/agent/tests/fixtures/team-cli.sh:856` intentionally omits a questions file.
Evidence: counting top-level action case arms after `case $action in` gives 117 arms and 128 alternative patterns, not 68; the crosswalk names their line ranges.
The shell escape, real providers, real Serena and remote services are explicitly Later; no complete fixture-equivalence claim is made.

### V6 — Bus through MCP

Verdict: corrected
Changed in: MCP over stdio; Boundaries and availability.
Specify both config shapes, complete server argv, missing-MCP review roles and a new bounded response-reading client without a new crate.
Evidence: `crates/agent/src/daemon/owner/start.rs:792` builds server arguments; `crates/agent/src/daemon/owner/start.rs:851` excludes independent reviews/opinions.
Evidence: `crates/agent/src/daemon/owner/start/plan_flag.rs:31` adds tier/role/investigation/plan flags.
Evidence: `crates/agent-runtime/src/cli.rs:219` serializes Claude command/args; `crates/agent-runtime/src/cli/opencode.rs:98` embeds opencode's command vector.
Evidence: `crates/agent-runtime/tests/agentbus.rs:1084` writes requests without reading responses; `crates/agent/tests/delegation_process.rs:69` is another one-shot writer.
Evidence: `agentbus/main.go:1217` handles initialize/tool calls and `agentbus/main.go:1379` reads newline frames.
Evidence: `Cargo.toml:38`, `crates/agent-runtime/Cargo.toml:15` and `crates/agent/Cargo.toml:27` provide serde_json/Tokio/net already.

### V7 — Fake GitHub

Verdict: corrected
Changed in: The fake GitHub.
Port the test fake's behaviour safely; add missing collections/general comment editing and verified local-origin setup.
Evidence: `crates/agent-runtime/src/github.rs:1053`, `crates/agent-runtime/src/github.rs:1192` and `crates/agent-runtime/src/github.rs:1277` start the create/read/review/comment route families.
Evidence: `crates/agent/src/daemon/owner/rounds/tests/fake_github.rs:376` and `crates/agent/src/daemon/owner/rounds/tests/fake_github.rs:465` show supported routes; GET review/comment collections are absent.
Evidence: `crates/agent/src/daemon/owner/rounds/tests/fake_github.rs:271` performs synchronous git with discarded errors; `crates/agent/src/daemon/owner/rounds/tests/fake_github.rs:538` needs production error/cleanup adaptation.
Evidence: `crates/agent/tests/team_process.rs:139` maps a synthetic HTTPS origin to the local bare repository with checkout-local insteadOf.
Evidence: `gh issue view 410 --json number,title,body` returned “A merge refused with 409 (head moved) is never tried again until the daemon restarts” and the body “Head branch was modified. Review and try the merge again.”
Evidence: `crates/agent-runtime/src/github.rs:1641` decodes message; `crates/agent-runtime/src/github/merge_refusal.rs:21` currently classifies refusals. The #410 fix stays separate.

### V8 — Safety holes

Verdict: corrected
Changed in: Safety rules (every PR, tested); Isolation proofs (S1–S10).
Strengthen S1–S6 and add S7–S10 with isolation proofs (sections `## Safety rules`, `### Isolation proofs`); the heading is restored to D7's "every PR" and each PR tests the rules its entry points could break (PR 5: the fake CLI, PR 13: the git hook); disable journald, signing/editors and inherited execution paths.
Evidence: `crates/agent/src/daemon/mod.rs:348` opens the home lock; socket absence alone does not prove the home is free.
Evidence: `crates/agent-runtime/src/process.rs:310` inherits environment and `crates/agent-runtime/src/process.rs:321` creates separate process groups; daemon SIGKILL alone cannot reap them.
Evidence: `Cargo.toml:31` already enables rustix process support; the dependency-source command
`rg -n 'pub fn set_child_subreaper' ~/.cargo/registry/src/*/rustix-1.1.6/src/process/prctl.rs`
returned `866:pub fn set_child_subreaper(pid: Option<Pid>) -> io::Result<()> {`; this is dependency evidence, not a path on main.
Evidence: `crates/agent-runtime/src/git.rs:1566` constructs git settings without global-config isolation; `crates/agent-runtime/src/run/launch.rs:105` sets its own GIT_CONFIG_COUNT.
Evidence: `crates/agent-runtime/src/notify.rs:214`, `crates/agent/src/daemon/mod.rs:568`, `crates/agent-core/src/config.rs:488` and `crates/agent-runtime/src/run/launch.rs:242` expose notification/editor/binary/PATH surfaces.
Evidence: `agentbus/logging.go:102`, `agentbus/logging.go:120` and `agentbus/logging.go:209` connect to the host journal independently of AGENTS_HOME.
Evidence: `tools/test-lock.sh:27` defaults to the host lock; `crates/agent-runtime/src/debug.rs:265` uses the ambient temporary directory.

### V9 — Repository rules

Verdict: corrected
Changed in: Boundaries and availability; Precheck and compatibility; Human commands in the sandbox.
Keep pure types in core, effects in runtime and thin binaries; preserve tests, compatibility and per-slice documentation/version rules.
Evidence: `docs/architecture.md:37`, `docs/architecture.md:40` and `docs/architecture.md:42` define these boundaries; `crates/agent/src/main.rs:207` demonstrates hidden clap commands.
Evidence: `AGENTS.md:55` freezes existing tests, `AGENTS.md:72` forbids unapproved dependencies, and `AGENTS.md:74` requires compatibility.
Evidence: `AGENTS.md:278` requires same-PR user documentation; `AGENTS.md:300` raises only changed crates.
Evidence: `cmp AGENTS.md CLAUDE.md` exited 0; both carry the same rules.
Evidence: `crates/agent-core/src/decide/checks/markers.rs:151` enumerates production test probes; `AGENTS.md:47` reserves precheck allowances for the human.
Correct O1: the design decision is not a blanket precheck allowance. Keep O2 deferred.

### V10 — PR table

Verdict: corrected
Changed in: Pull requests; Size evidence and allocation; Steps a worker can do.
Replace seven underestimated bundles with sixteen dependency-ordered slices, each base estimate plus 50% at or below 1350 lines.
Add 2–3 self-contained worker steps and named checks for each slice; assemble the safe public entry points only after prerequisites.
Evidence: `wc -l` on the main files gives fake_github.rs 597, claude.rs 588, opencode.rs 555, team-cli.sh 1266,
github.rs 1934, main.rs 1394, commands/daemon.rs 85, daemon/mod.rs 589, run.rs 1139 and daemon/gate.rs 813.
Evidence: `crates/agent/src/daemon/owner/rounds/tests/fake_github.rs:271` and `crates/agent-runtime/src/cli/opencode.rs:479` show adaptation/protocol work omitted from a simple copy estimate.
Evidence: `docs/architecture.md:1509` and `AGENTS.md:239` require bounded independent PRs; the table counts documentation and wiring as well as code.
These are implementation estimates, not measured future diffs; re-estimate each slice before coding.

### V11 — Tests

Verdict: corrected
Changed in: Tests for the implementation slices; Isolation proofs (S1–S10); Fault assertions.
Replace the sparse tests with per-slice acceptance, S1–S10 isolation proofs and every fault variant/count/recovery path.
Require state/logical-clock barriers, 20-second scenario plus 5-second cleanup limits and a 180-second added scenario-group bound.
Evidence: `crates/agent/src/daemon/mod.rs:74` uses a five-second tick; `crates/agent-runtime/src/run.rs:66` defines real poll defaults; `crates/agent/src/daemon/owner/rounds/tests/rig.rs:292` supplies faster timings.
Evidence: `crates/agent-core/src/config.rs:846` defaults plan bounces; `crates/agent/tests/team_process.rs:128` disables them for a basic process rig.
Evidence: `crates/agent/src/daemon/gate.rs:469` handles busy gates; `crates/agent/src/daemon/gate/tests.rs:324` fixes the existing real-time timeout contract.
Not verified: future simulator execution times; no implementation exists and this research ran no simulator or targeted tests.
Measure the stated budget when implementing; do not present the investigator's suggested unloaded-host timings as results.

### V12 — Human commands

Verdict: corrected
Changed in: Human commands in the sandbox.
Remove nonexistent agent add; specify isolated command environment, repository/base, prompts, secrets permissions, pools and command preconditions.
Evidence: `crates/agent/src/main.rs:440` lists steering commands with no Add; `crates/agent-core/src/protocol/request.rs:86` lists socket commands.
Evidence: `crates/agent/src/environment.rs:110`, `crates/agent-runtime/src/store.rs:165` and `crates/agent/src/daemon/server.rs:82` resolve home and socket paths.
Evidence: `crates/agent/src/commands/guard.rs:300` loads home/prompts; `crates/agent-runtime/src/settings.rs:88` loads the protected secrets file.
Evidence: `crates/agent/src/commands/run.rs:529`, `crates/agent/src/daemon/owner/teams.rs:342` and `crates/agent-runtime/src/git.rs:1514` discover origin and fetch/check the base.
Evidence: `crates/agent-core/src/config.rs:595` defaults disk thresholds; `crates/agent-core/src/decide/team.rs:226` checks available investigators.
Evidence: `crates/agent/src/daemon/owner/controls.rs:355`, `crates/agent/src/daemon/owner/swap.rs:19` and `crates/agent/src/commands/answer.rs:178` enforce renew/swap/answer conditions.

### V13 — Production coverage

Verdict: added
Changed in: Production-driven scenarios; Later.
Add the production-driven scenario crosswalk, pre-session barriers, notification/holder conditions, quota windows and Later list.
Evidence: `gh issue list --label bug --state all --limit 60 --json number,title,state` returned the bugs inspected by M3;
relevant titles include #387 “A swap or renew briefing is used up by a run stopped before its session”,
#382 “A lead waiting for its own running investigation is taken for a sleeping team”,
and #291 “A commit-reminder cut restarts the round_minutes clock”.
Evidence: `gh issue view` for 412, 410, 407, 393, 387, 382, 379, 345, 307, 293 and 291 supplied the sequences in the crosswalk.
Evidence: `WhatsNew.md:72`, `WhatsNew.md:92`, `WhatsNew.md:109` and `WhatsNew.md:125` describe investigation sleep and account/window fixes.
Evidence: `crates/agent-runtime/src/cli/claude.rs:72` identifies max-turns and `crates/agent-runtime/src/cli/claude.rs:214` defines quota-window records needed to reproduce them.
No claim is made that still-open production bugs pass on this baseline; their fixes remain separate work.

### Open questions for the human

1. Accept 16 slices, or trim the first version to about seven PRs? The human planned "about seven"; the code needs 16 (the original table underestimated the files, the production adaptation of the test fake and the clock/agentbus work; every slice is at most 1350 lines with the +50 % reserve).
   Recommended: accept the 16 slices. The table sums to 19500 lines with the +50 % reserve (13000 base); seven PRs of at most 1500 lines hold 10500, so seven PRs would break PR-1 or drop parts of D1–D7. Each slice is small, builds alone and keeps unfinished work unreachable.

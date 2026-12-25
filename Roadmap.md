# Roadmap team-agents

What is being built now, what comes next and what is only an idea. Merged work leaves this file; it is described in
[`WhatsNew.md`](WhatsNew.md).

# In progress

## One PR per item

Since 06.12 the repository runs with `publication = "per-item"`:
- every item of a task list is its own PR;
- the harness raises the versions and writes `WhatsNew.md` right before the merge;
- a team writes only its lines in `changes/next.md` (AGENTS.md, PR #633).

## Agent isolation, layers A–E

| Layer | What it does | State |
|---|---|---|
| A — Landlock | every run is confined to its own worktree and the paths it needs | live (`sandbox = "full"`) |
| E — Podman | the daemon and all agents run in a container | live since 10.12 |
| B — control socket tokens | a run may ask the daemon only for its own task's gate; daemon records and question answers are out of a run's reach (#835, #838, #839) | done |
| A, narrowed | private build caches, own git refs only, base always fetched from GitHub, CLI settings checked and restored, own temporary directory without the sockets of `/tmp` (last part PR #881) | done |
| C — scoped GitHub tokens | agents get read-only GitHub access or none; only the daemon pushes, with its own token | live since 17.12 (`agent_access = "read"`) |
| D — per-run resource limits | the daemon gives each run its own cgroup (no systemd) with limits of memory, CPU and processes; a run killed by a limit says so | live since 19.12 (PRs #1003, #1005, #1008; `[limits] run_*`) |

- `[control] require_token = true` is live since 01:55 on 20.12, and `[verify] census = "nextest"` since 13:47 on 20.12,
  each after 8 hours without a stall: the isolation steps are complete.

## Lifecycle stages of a task

- plan: `plan-external-rules.md`, "Stage 5"; three tasks, the first two (all six stages, the *accepting* state, follow-up tasks, `## Acceptance`) in `WhatsNew.md`;
- the rules file of a project lists checks for six stages: `before_task_starts`, `before_pr_published`,
  `after_pr_published`, `before_pr_merged`, `after_pr_merged`, `before_task_closes`;
- a `before_*` stage can stop its event; an `after_*` stage only reacts (a follow-up task, a question, a notification);
- a check is a command judged by its exit code, or (task 3) an agent with a checklist; no JUnit XML parser (21.12);
- a stage left out works as today; proven on a project that is not Rust, then on a live pilot repository;
- team-agents' own rules file runs a check in each of the six stages: every team of this repository proves the pass paths.

| Task | What | State |
|---|---|---|
| 3 | agent and observation checks; shared devices (`[resources]`: one run at a time reaches a board such as an RP2350, through the harness); a non-Rust fixture project; a live pilot | team jg1g, started 24.12; item 1.1 (agent checks read and validated) merged in PR #1112, item 2.1 (`[resources.NAME]` read and validated) in PR #1114, item 1.2 (a worker's checklist verdict read) in PR #1122, item 2.2 (`agent status` shows the shared devices, `--devices`) in PR #1128, item 1.3 (agent checks done by a pool worker with a checklist) in PR #1133, part 2.3a (`agent resource run <name> -- <command…>`: a run reaches a shared device through the harness) in PR #1139, part 2.3b (the lock events `resource_acquired`, `resource_released`, `resource_wait_refused`) in PR #1147, item 3.1 (observation checks: `observe_minutes` and `every_minutes`, kept across a restart) in PR #1144, item 2.4 (stage checks with `needs = [...]`: a check reaches shared devices) in PR #1150, item 5.1 (a documents repository goes from `agent run` to done through a passing check in each of the six stages) in PR #1167 |

## Supervisor outside the daemon

One or more strong models do the owner's duty — watch the teams, unblock them, answer questions, keep the roadmap and
the bug fixes, report to the human — without becoming a hole:
- the model runs sandboxed in a container of its own, with no host shell and no owner token;
- it talks to the daemon only through `supervisor.sock` with a token of its own; the daemon allows only the commands
  its permission keys name and records who decided every answer, allowance and control;
- some decisions stay the human's (security questions, protected paths, removed tests, markers);
- what must touch the host (restart, rebuild, revive) is `agent hostctl`, a small host service with fixed verbs and
  no model;
- several supervisors agree before they act (`lead`, `consensus_or_human`, `majority`), each voting blind;
- the human and every supervisor share one room: a message is answered by the supervisors one after another, each
  seeing the earlier replies and what they did; the room is on the dashboard page `/supervisor`, where the human can
  write to them.

- task files: `task-supervisor-plan.md` and `task-supervisor-1-identity.md` … `task-supervisor-5-room.md`; the skills a
  supervisor reads are in `skills/`;
- comes before "Autonomy level".

| Task | What | State |
|---|---|---|
| 1 | who decided, supervisor tokens, `supervisor.sock`, the permission table | team 0mvy, started 24.12, removed 25.12 with only part 4.1b left (its split asked for an investigator no team member could be, #1154); part 4.1b (a supervisor answers only changed tests, with `checks = "test_changes"`, and the human is told) in team yc9j since 25.12; items 1.1 (who decided, PR #1111), 1.2 (`agent status` names who answered, PR #1119) and 2.1 (`[supervisors.NAME]`, PR #1109) merged; part 3.1a (supervisor token files under `AGENTS_HOME/supervisors/`) in PR #1130, part 3.1b (`supervisor.sock` with the supervisor's own token) in PR #1135, item 3.2 (the permission table) in PR #1138, part 4.1a (a supervisor cannot answer a security question) in PR #1143 |
| 2 | `agent restart-check`, the host helper `agent hostctl` | team 2a51, started 24.12; item 1.1 (`agent restart-check`) merged in PR #1110, part 2.1a (`hostctl.toml`) in PR #1127, part 2.1b (`agent hostctl status`) in PR #1131, part 2.1c (`agent hostctl serve`) in PR #1134, part 2.1d (`hostctl serve` runs `notify`) in PR #1141, item 2.2 (`restart`: waits for the blockers, restarts the units, revives a dead daemon) in PR #1148 |
| 3–5 | the supervisor runner, agreement of several supervisors with blind votes, the supervisors' room and the `/supervisor` page | after 1 and 2 |

# Planned

- **Order:** the entries below start from top to bottom.
- **Priority:** the harness carries the work by itself, from a written task and a started team.
- **The human:** is asked only through question files.
- **Step-ins are bugs:** every manual step-in needed to keep a team going (`agent say`, `agent resume`, ...) is
  treated as a harness bug.

## `agent test`

- task file: `task-daemon-runs-focused-tests.md` (2 items, ~700 lines);
- `agent test <name>`: the daemon runs chosen tests of a run in its own checkout;
- in the gate queue: one test run at a time on the machine (#781);
- without the nested sandbox that breaks process tests inside agent runs today.

## Security level `strict`

- one key, `[security] level`: `normal` (the default) is today's harness, for whoever has no time to tune security;
  `strict` turns on every policy below;
- deny-first: a run may start only the programs allowed to it, and the kernel (Landlock) refuses every other one,
  whichever CLI the agent uses and however the command is built (`sh -c`, `xargs`, `find -exec`);
- agents reach git and cargo only through layers of the harness, which runs fixed verbs with a fixed configuration
  (no hooks, no `git -c`, no `cargo install`, no `RUSTFLAGS`) and logs every request;
- a census of the runs' commands (24.12: 4,486 commands, 87 programs) set the first lists.

| Task | What `strict` adds | For | State |
|---|---|---|---|
| 1 | programs allowed by name, program folders closed to reading, no removing | coordinators, investigators | task file `task-security-strict-1-readers.md` (4 items, ~1350 lines) |
| 2 | the git layer: `git` in a run is a shim of the harness | every role | after 1 |
| 3 | the cargo layer: its own sandbox, the test lock, a warm shared target; reviewers' mutation checks go through it | every role | after 2 and `agent test` |
| 4 | a tool table in a project's rules file, for other projects' tools | every role | after 3 |

## Remaining bugs

| Group | Issues |
|---|---|
| Diagnostics and documentation | #386, #329, #388, #194, #195, #1081 |
| Runs and takeovers | #473, #293, #201, #226, #216 |
| Rounds | #462, #418, #407, #466, #202, #204, #454, #1074, #1079 |
| Questions | #211 (two parts), #298, #199 |
| To close after a live check | #509 (PR #693, #701), #847 (a live step check that reuses the warm build), #1007 (PR #1010: an item change gives its worker steps) |

# Future

## Terminal console

- task file: `task-console.md` (ratatui + crossterm);
- `agent console`, read-only, with tabs Teams, Accounts, Models, Log;
- the chat with a supervisor comes later.

## Autonomy level

- task file: `task-autonomy-level.md` (10 items, ~1470 lines);
- the key `[autonomy] level` decides who answers the questions: the human or an investigator;
- with `never` the investigator answers all;
- starts after the harness is hardened and after the supervisor.

## Team simulator

- postponed;
- a sandbox with its own daemon, fake agents, a fake GitHub and a clock moved by a command;
- replays failures at no cost.

## A team without work gets a replacement

- after an idle team is removed, the harness starts a new one with the same task list;
- the new team starts from the first unmerged item, with other agents;
- task file to be written (~1250 lines, two parts).

## A round continued by other agents

- task files: `task-task-has-holders.md` (3 items: 600, 650 and 250 lines), then `task-continue-round.md` (3 items,
  550 + 550 for `--continue`);
- a round outlives its team;
- it can be handed to new agents (`agent run --continue`) with its branch, PR and review history.

## Fewer gates and tests at once

- a `[limits] gates_per_round` limit;
- a lock for full `cargo test` runs next to the test lock;
- maybe one more gate allowed after two failures;
- no task file yet.

## Container per run (layer F) and macOS

- a container per run, once there are several machines;
- macOS: Seatbelt in place of Landlock, iOS apps.

## Ideas without a task file

- a member does not rewrite its history;
- a foreign commit on a round's branch;
- fewer interventions, parts 1b–2b;
- the second part of the network fix;
- the bus frees the reservations of a removed team;
- a team remembers its repository path;
- retiring the `checkpoint` tool;
- `agents.toml` changes without a daemon restart;
- the daemon updates itself after a merge;
- resolving deadlocks between two live models;
- diversity of reviewers;
- version numbers given at the merge;
- work on several machines.

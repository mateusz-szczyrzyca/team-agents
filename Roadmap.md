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

- plan: `plan-external-rules.md`, "Stage 5"; three tasks, all three in `WhatsNew.md` (the last, task 3, finished 25.12); the stages count as done after the live pilot;
- the rules file of a project lists checks for six stages: `before_task_starts`, `before_pr_published`,
  `after_pr_published`, `before_pr_merged`, `after_pr_merged`, `before_task_closes`;
- a `before_*` stage can stop its event; an `after_*` stage only reacts (a follow-up task, a question, a notification);
- a check is a command judged by its exit code, or (task 3) an agent with a checklist; no JUnit XML parser (21.12);
- a stage left out works as today; proven on a project that is not Rust, then on a live pilot repository;
- team-agents' own rules file runs a check in each of the six stages: every team of this repository proves the pass paths.

| Task | What | State |
|---|---|---|
| pilot | one task of a small separate repository of the human (documents or TypeScript) with its own rules file, from `agent run` to *done* with no step-in; the RP2350 board as a second pilot of the shared devices | waits for the human to name the repository; task 3 (agent and observation checks, shared devices, stage tokens, the documents-repository proof) is in `WhatsNew.md`, PRs #1112–#1180 |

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

- task files: `task-supervisor-plan.md` and `task-supervisor-2-hostctl.md` … `task-supervisor-5-agreement.md` (task 1, who decided, tokens, `supervisor.sock` and the permission table, task 2, `agent restart-check` and the host helper `agent hostctl`, and task 3, the runner `agent supervise`, and task 4, the supervisors' room, their turns one after another, their socket and `hostctl` actions in the room and the `/supervisor` page, and task 4b, the carrying run's authority over its room part, are in `WhatsNew.md`); the skills a
  supervisor reads are in `skills/`;
- comes before "Autonomy level".

| Task | What | State |
|---|---|---|
| pilot | one supervisor on its own subscription answers the teams' questions and posts in the room, its decisions compared with the human's helper's; asks `agent hostctl` for the rebuild after a team's merge, removes finished teams and may revive a silent daemon | in progress: live since 30.12; next: it writes a task file and starts a team, after the human's helper has read the file |
| 5 | agreement of several supervisors with blind votes, shown in the room | in progress: team since 30.12; proposals merged, the votes in work |

## A supervisor reads every history view through the daemon

- comes right after "Supervisor outside the daemon" (owner 01.01); team t40m since 31.12, from the pilot supervisor's
  own task file, 3 items;
- item 1.1 (PR #1331, in work): story views (`--team`/`--round` without a row flag) through the daemon, every read
  bounded by byte budgets and checked by the security checker; the owner allowed it up to 1400 lines, and it also fixes
  #1344;
- then the other `--show` views, `--stats`, `--calls`, `--models` and `--reminders`; until then a supervisor gets an
  error naming the row form (item 2.2, #1221, sent the row queries, follow and `--show log`).

## A task list produced by an item

- task file: `task-research-produces-task-list.md` (4 items in 2 features; owner 27.12); team cgjh since 31.12;
- a vague task goes to an investigator, whose item writes the task list (`Produces: task-list PATH`); the harness checks
  the list with `agent run`'s own rules before review (`agent run --check -f FILE` too); after the merge you are asked
  (`a`, `run: <agents>`, `b`): items 1.1, 1.2 and 2.1 are in `WhatsNew.md` (PRs #1330, #1333, #1340, #1341);
- left: item 2.2, on approval the list starts as a new team.

# Planned

- **Order:** the entries below start from top to bottom.
- **Priority:** the harness carries the work by itself, from a written task and a started team.
- **The human:** is asked only through question files.
- **Step-ins are bugs:** every manual step-in needed to keep a team going (`agent say`, `agent resume`, ...) is
  treated as a harness bug.

## What the host looks like, for a supervisor

- task file: `task-hostctl-host-facts.md` (3 items); starts when a team's slot frees;
- `agent hostctl host`: load, CPU split, memory, disk and the services, then the busiest processes (by name and task
  only) and whether the live image matches `main`; a supervisor sees what the human's helper sees on the host.

## The `/supervisor` page

- task file: `task-supervisor-page-fixes.md` (3 items);
- the room loads only new entries instead of the whole page every 2 s; a message sent during a slow daemon is kept and
  never posted twice (#1343); a supervisor's "a) or b)" question gets buttons to answer with one click.

## Changing a running team's task list

- task file: `task-edit-running-task-list.md` (3 items in 2 features, ~1,150 lines with the +50 %; owner 27.12);
- `agent edit <team> -f FILE` (`--check` to preview) changes only items no work has touched; the header, `Allow:`,
  the brief, `## Acceptance` and every started item stay as they are;
- a supervisor permission `edit`; a coordinator proposes with `EDIT: task-list`, approved by an answer (`a` / `b <reason>`).

## Board items that are watched and rated

- task file: `task-board-deadlines-and-ratings.md` (3 items in 2 features, ~1,000 lines with the +50 %; owner 27.12);
- claims of a member that stopped, failed, was replaced or left go back to the board (live: two claims open for 32 and
  40 days, seven items reserved for members who left);
- `[limits] board_claim_minutes`: one reminder, then back to the board; the poster rates a result with `board_feedback`.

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
| 1 | programs allowed by name, program folders closed to reading, no removing | split investigations on Codex first (coordinators, other investigations and other CLIs later) | in main since 26.12 (PRs #1176, #1186, #1193, #1197); off on the live installation until the owner sets `level = "strict"` |
| 2 | the git layer: `git` in a run is a shim of the harness | every role | after 1 |
| 3 | the cargo layer: its own sandbox, the test lock, a warm shared target; reviewers' mutation checks go through it | every role | after 2 and `agent test` |
| 4 | a tool table in a project's rules file, for other projects' tools | every role | after 3 |

## Provider holds that check themselves

- approved by the owner on 26.12, after OpenRouter agents stayed held for days past a raised spending limit (#1203);
- today a hold lasts until the reset the provider named, and `agent unhold <agent|account>` (#1204) is the manual way
  out;
- the plan: a hold is capped at a few hours, with a new key `[limits] provider_hold_max_hours`. When the cap ends, the
  harness tries one real run. If the provider accepts it, the hold is gone; if not, the agent is held again;
- task file to be written.

## Remaining bugs

| Group | Issues |
|---|---|
| Diagnostics and documentation | #386, #329, #388, #194, #195, #1081 |
| Runs and takeovers | #473, #293, #201, #226, #216 |
| Rounds | #462, #418, #407, #466, #202, #204, #454, #1074, #1079 |
| Questions | #211 (two parts), #298, #199 |
| Found 01.01 | #1339 (the owner loop waits on GitHub calls), #1342 (a `hostctl` request is logged only when it ends), #1343 (a room post past its deadline is written anyway), #1345 (a sleeping team's wake count survives review cycles), #1152 (a stage log that is a link is followed; the human's helper fixes it) |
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

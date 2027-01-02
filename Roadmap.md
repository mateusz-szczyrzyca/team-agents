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

- task files: `task-supervisor-plan.md` and `task-supervisor-2-hostctl.md` … `task-supervisor-5-agreement.md` (task 1, who decided, tokens, `supervisor.sock` and the permission table, task 2, `agent restart-check` and the host helper `agent hostctl`, and task 3, the runner `agent supervise`, and task 4, the supervisors' room, their turns one after another, their socket and `hostctl` actions in the room and the `/supervisor` page, and task 4b, the carrying run's authority over its room part, and task 5, agreement of several supervisors with blind votes, are in `WhatsNew.md`); the skills a
  supervisor reads are in `skills/`;
- comes before "Autonomy level".

| Task | What | State |
|---|---|---|
| pilot | one supervisor on its own subscription answers the teams' questions and posts in the room, its decisions compared with the human's helper's; asks `agent hostctl` for the rebuild after a team's merge, removes finished teams and may revive a silent daemon; it wrote the task file of team t40m and started it | in progress: live since 30.12; since 02.01 with a second supervisor, `astra` (Codex on another subscription, `agreement = "lead"`, owner 01.01): the pilot leads, astra may object to each of its proposals; the first ten proposals ran from proposal to vote to execution (answers and team removals); next: a duplicate proposal must not reach the human (#1366), and rebuilds that wait behind working teams (#1328, team nki9) |

## What the host looks like, for a supervisor

- task file: `task-hostctl-host-facts.md` (3 items); team e4ac since 01.01;
- item 1.1 is in `WhatsNew.md` (PR #1359): `agent hostctl host` shows load, CPU busy/idle/disk wait, memory and swap,
  free disk and the daemon's services, also while a rebuild waits;
- item 2.1 is in `WhatsNew.md` (PR #1360): it also lists the busiest processes by CPU and disk writes, with their task;
- in work: whether the live image matches `main`, the test lock and the big directories (item 3.1).

## Restarts that drain the daemon; reviews keep their head

- task file: `task-bugs-1328-1364-drain-and-review-head.md` (3 items); team nki9 since 02.01;
- items 1.1 and 3.1 are in `WhatsNew.md` (PR #1371: a reviewer whose run was cut is told the pull request's head
  again; PR #1375: a rebuild keeps one deadline across its start-overs);
- in work: a restart asks the daemon to start no new run while it waits, so a rebuild behind working teams lands
  (#1328, item 2.1, PR #1374).

# Planned

- **Order:** the entries below start from top to bottom.
- **Priority:** the harness carries the work by itself, from a written task and a started team.
- **The human:** is asked only through question files.
- **Step-ins are bugs:** every manual step-in needed to keep a team going (`agent say`, `agent resume`, ...) is
  treated as a harness bug.

## The Supervisor page: Markdown, links, unread count, who is writing

- the owner's request of 02.01 (D887); task files drafted by the supervisor pilot, waiting for the owner's review;
  no team yet;
- `task-room-markdown.md` (3 items): the room renders full Markdown with `pulldown-cmark` and GitHub tables (1.1),
  the old subset renderer goes (1.2), code blocks and inline code get their own style with a copy button, no syntax
  colours (2.1);
- `task-room-links.md` (4 items): task, round and team IDs and their short forms link to their pages, `M-N` and `P-N`
  to their room entries, repository paths, commits and `#N` to GitHub, config keys to `docs/configuration.md`;
- `task-supervisor-unread.md` (1 item): the Supervisor menu link shows how many room messages are unread;
- `task-supervisor-writing.md` (1 item): while a room turn is open, the page shows which supervisor is writing and
  who waits, from the daemon's turn;
- still to be written: a read-only preview of local Markdown files from an allow-list of directories, and images
  pasted into the room (its size is estimated in the room first).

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
| Found 01.01 | #1339 (the owner loop waits on GitHub calls), #1342 (a `hostctl` request is logged only when it ends), #1345 (a sleeping team's wake count survives review cycles), #1349 (a security checker that has settled is named the round's only hold), #1350 (`agent run` says nothing while the team's start check runs, so a retry makes a second team) |
| Found 02.01 | #1365 (a flaky history test under load), #1366 (a duplicate proposal goes to the human after the first one ran), #1368 (`agent status` in a supervisor's run opens `history.db` for the draft-PR line), #1369 (`agent log --models` through the daemon is refused beyond one day), #1373 (`agent status` shows a member's previous round's stages under its new round), #1376 (a supervisor's `hostctl status` takes the one request slot, so another supervisor's rebuild is refused) |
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

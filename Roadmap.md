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

- The 8-hour watch after D runs with the bugfix team below, the first team under the limits.

## Bugfix team: #734, #879, #1012

| Item | Issue | What changes |
|---|---|---|
| 1.1 | #734 | a round that waits for a gate the harness runs itself is not taken for asleep: no lead wake-ups, no false notice |
| 2.1 | #879 | the human's "stop" answer after a member's last step gives its work to the lead only where the lead can use it |
| 3.1 | #1012 | a team's removal also deletes the task directories of the pool workers that worked for it |

## Security check before the merge

- an optional review step (`[security] check`, off by default, since it costs tokens): when a pull request has all
  its reviewer approvals, one more investigator from outside the team checks it for security before the merge;
- it reads a threat document kept outside every other run's reach and answers PASS (merge), BLOCK (a fix pass with
  the findings) or ASK HUMAN (a question; the merge waits);
- the verdict is bound to the reviewed commit and is redone whenever the approval is;
- five items in three parts: settings and state, the verdict parser and texts, the daemon's run and merge hold.

# Planned

- **Order:** the entries below start from top to bottom.
- **Priority:** the harness carries the work by itself, from a written task and a started team.
- **The human:** is asked only through question files.
- **Step-ins are bugs:** every manual step-in needed to keep a team going (`agent say`, `agent resume`, ...) is
  treated as a harness bug.

## Isolation: `require_token` and `census` after D

- each step starts after the previous one is merged, live and has run 8 hours without a stall;
- everything is off by default and is turned on one by one.

| Step | Task file | Size | What it does |
|---|---|---|---|
| then | — | configuration | `[verify] require_token` and `[verify] census = "nextest"` turned on |

## Project rules in their own file

- task file: `task-rules-per-project.md` (5 parts, 10 items, ≤500 lines each), right after the isolation steps;
- `AGENTS_HOME/rules/<repo>.toml` holds the values by which the harness judges and leads the rounds of that repository:
  round limit, lead change, fix passes, split, what the PR size leaves out, build directories, the rules text of every
  role;
- the code stays, only the values move; without the file everything works as today;
- machine settings (accounts, programs, disk, sandbox) stay in `agents.toml`;
- agents may read the file and may not change it;
- the first item refreshes the catalogue `docs/guardrails.md` (written at agent 0.196.0).

## Lifecycle stages of a task (after project rules)

- plan: `plan-external-rules.md`, "Stage 5"; three tasks, written after the project rules are merged;
- the rules file of a project lists checks for six stages: `before_task_starts`, `before_pr_published`,
  `after_pr_published`, `before_pr_merged`, `after_pr_merged`, `before_task_closes`;
- a `before_*` stage can stop its event; an `after_*` stage only reacts (a follow-up task, a question, a notification);
- a task is done only when `before_task_closes` passes: the result is checked after the last merge;
- a stage left out works as today; proven on a project that is not Rust, then on a live pilot repository.

## `agent test`

- task file: `task-daemon-runs-focused-tests.md` (2 items, ~700 lines);
- `agent test <name>`: the daemon runs chosen tests of a run in its own checkout;
- in the gate queue: one test run at a time on the machine (#781);
- without the nested sandbox that breaks process tests inside agent runs today.

## Remaining bugs

| Group | Issues |
|---|---|
| Diagnostics and documentation | #386, #329, #388, #194, #195 |
| Runs and takeovers | #473, #293, #201, #226, #216 |
| Rounds | #462, #418, #407, #466, #202, #204, #454 |
| Questions | #211 (two parts), #298, #199 |
| To close after a live check | #509 (PR #693, #701), #847 (a live step check that reuses the warm build), #1007 (PR #1010: an item change gives its worker steps) |

# Future

## Supervisor outside the daemon

One or more strong models work outside the daemon:
- they know the project's goals, watch the teams, unblock them, answer questions, keep the roadmap and the bug fixes,
  and report to the human;
- several supervisors agree on one approach before they speak to the human; the way of agreeing is configurable
  (`lead`, `consensus_or_human`, `majority`);
- a systemd service of its own, independent of the daemon (it may bring the daemon up);
- permissions as keys in `agents.toml`, models from a `[supervisors]` list;
- the chat with a supervisor lives in the terminal console (below), over `agent.sock`, not on the dashboard (writes
  through the web are a risk).

- task file to be written; comes before "Autonomy level".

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

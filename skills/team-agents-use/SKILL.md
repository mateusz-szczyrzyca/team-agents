---
name: team-agents-use
description: Operates a team-agents installation as its human operator does - configures AGENTS_HOME (agents.toml, secrets.toml, tiers, the per-repository rules file rules/<repo>.toml and its [repo.stages] checks), starts solo tasks and teams with `agent run` and a task file, watches them with `agent status` and `agent log`, answers questions files and checks questions, reads notifications, and steers with `agent say`, `pause`, `stop`, `resume`, `renew`, `swap`, `add`, `remove` and `accept`. Use it when asked to start, watch, answer or steer work in team-agents, to write a task file, or to explain what the daemon, a team, a round, an item or the per-item publication mode means. For failures in depth use team-agents-diagnose; for changing the code use team-agents-develop.
---

# Using team-agents

team-agents runs headless coding agents (Claude Code, Codex, Antigravity, OpenCode) on a Linux host under one
daemon per home directory, `$AGENTS_HOME`. You give it a task file; it makes a team, a git worktree and branch per
task, runs the agents' CLIs, opens pull requests, has investigators review them and merges them. You answer its
questions and steer. The commands talk to the daemon through `$AGENTS_HOME/agent.sock`; `agent log`,
`agent checkpoints` and `agent status --accounts` read the files directly and work without it.

## First steps

1. Make sure `AGENTS_HOME` is set (an absolute path) in your shell: every command needs it.
2. Run `agent status`. Its first line gives the crate versions; a second line warns when the daemon runs other
   versions than the command (restart the daemon after installing a new binary).
3. If it says `the daemon is not running`, start it (`agent daemon`, or the user service) — see "Install".
4. Read `docs/concepts.md` once: it defines every word below in one page.
5. If you are an agent running *inside* this installation: never stop, restart or reconfigure it, never edit
   its `$AGENTS_HOME`, and never start real agent CLIs unless the human asked (AGENTS.md, "Never").

## The words

- **Team** — what one `agent run` makes from one task list. Solo: one agent. A crew: one **coordinator** (lead)
  and **members**. **Workers** (`[tiers] workers`) are a shared pool outside every crew, never named on the
  command line; agents send them small steps (`delegate`). **Investigators** (`[investigators.NAME]`) review every
  pull request from outside the team (`[review] min_first_full_reviews`, default 2), may answer investigations and
  may lead a team.
- **Task** — one agent's place in a team (`task-YYYYMMDD-HHMMSS-xxxx`): worktree, branch, plan, runs, directory
  `tasks/<task>/`. Statuses include `queued`, `running`, `waiting`, `questions`, `done`, `failed`, `stopped`.
- **Feature / item** — the task list's units: `N. Title` holds items `[ ] N.M Title`. One item ends in one pull
  request (per-item mode). Item phases: `pending → in_progress → in_review ⇄ fixing → approved → done`.
- **Round** — one item's way from its start to merge (`round-…`): `open`, then closed `merged`, `approved` or
  `abandoned`.
- **Run** — one start of an agent CLI; it ends with `STATUS: DONE | QUESTIONS | FAILED | SLEEPING`.
- **Gate** — the repository's check (`[repos.NAME] gate`), run by agents as `agent gate`; only a recorded pass at
  the tip, on a clean tree, lets work be published.

## Install and configure

Build and lay out a home (README.long.md, "Installation"; Podman: "Installation with Podman"):

```sh
cargo build --release --locked -p agent
(cd agentbus && go build -o ~/.local/bin/agentbus .)
install -m 755 target/release/agent ~/.local/bin/agent
export AGENTS_HOME=~/agents-rs
mkdir -p -m 700 "$AGENTS_HOME"
cp config/agents.example.toml "$AGENTS_HOME/agents.toml"
cp -r prompts "$AGENTS_HOME/prompts"        # or: agent daemon --prompts-dir <checkout>/prompts
```

Then start the daemon by hand (`agent daemon`, logs on stderr) or as a user service from
`config/systemd/agent-daemon.service` (`systemctl --user enable --now agent-daemon`).

The files of `$AGENTS_HOME` (reference: `docs/configuration.md`):

| File | Holds |
|---|---|
| `agents.toml` | `[agents.NAME]` (`cli` = `claude`/`codex`/`gemini`/`opencode`, `model`, `args`, `account`, `sandbox`), `[investigators.NAME]`, `[tiers] normal`/`workers`, `[accounts.NAME]`, `[repos.NAME]` (`base_branch`, `gate`, `publication`), limits, notifications |
| `secrets.toml` | mode `0600`: `github_token`, `github_read_token`, `[agent_env]`, `[notification_env]`, `[account_env.NAME]` |
| `rules/<repo>.toml` | optional project keys of one `[repos.<repo>]`: `[repo]`, `[repo.checks]`, `[repo.release]`, `[repo.stages]`, `[repo.prompts]` and per-project keys of `[limits]`, `[review]`, `[plan]`, ... |

Rules that bite:

- Parsing is strict: an unknown key is an error naming its line. Paths are absolute; no `~`, no `$VARS`.
- Every `[agents.NAME]` must be in exactly one of `[tiers] normal` or `[tiers] workers`; an investigator in neither.
- A `[repo]` key goes in `agents.toml` *or* the rules file, never both ("set in two places"). `[repo.stages]` is
  accepted only in the rules file. Examples: `config/rules.example.toml`; key list: `docs/rules-keys.md`.
- An agent with `account = "X"` must be named `<owner>-…` after `[accounts.X] owner`. Extra subscriptions:
  `docs/accounts.md`; check them with `agent status --accounts`.
- The daemon reads all of this **once, at its start**, and copies it to `run-config/` — never edit `run-config/`.
  After an edit, restart the daemon (`systemctl --user restart agent-daemon`; it resumes cut runs, but restart
  when no run is going if you can).
- Lifecycle checks (`[repo.stages]`): `before_task_starts`, `before_pr_published`, `after_pr_published`,
  `before_pr_merged`, `after_pr_merged`, `before_task_closes`; each a list of `{ name, run = [...],
  timeout_minutes }`, plus `wait` (start only), `on_fail` (closing and after-merge only) and `follow_up`. The
  table also takes `retry_minutes` and `task_checks`. Details: README.long.md, "Rules of a project".

## Start work

Run `agent run` inside a git checkout whose `origin` names a configured `[repos.NAME]`:

```sh
agent run claude-1 "Fix the typo in the README title."            # solo task, text
agent run claude-1 --short-desc "Fix README typo" "Fix the typo…"   # with its one-line description
agent run claude-1 codex-1 gemini-1 -f tasks.md                    # a team from a task file
agent run claude-1 codex-1 -f tasks.md --coordinator claude-1 --no-merge
```

- One agent is a solo task; more agents are a team. The coordinator is `--coordinator`, else the file's
  `Coordinator:` line (it must be one of the named agents), else an investigator of the team, else a drawn normal
  agent. A team that leaves fewer than `[review] min_first_full_reviews` investigators outside it is refused.
- `--no-merge` stops before the merge of an approved pull request and hands it to you.
- Write the task file as `references/task-file.md` says: features, `[ ] 1.1` items, `Depends on:`,
  `Worker steps:`, `Allow:`, `## Acceptance`. `agent run` refuses a list with item-looking headings
  (`## [ ] 1.1 …`) and creates nothing.
- `agent run` prints the team, its tasks and rounds, every `Allow:` line, and a line for each agent that is also in
  another open team.

When `agent run` refuses:

| Message says | Do |
|---|---|
| the local base has unpublished commits | push them; or start with `--allow-unpushed-base` on purpose |
| `check <name> of before_task_starts failed` | fix what the check reports (last lines shown), run again |
| `the repository has no remote named origin` / no `[repos.NAME]` | add the remote or the table, restart the daemon |
| `the task is not a valid task list` + a line | fix that line (`docs/task-list.md`, "Errors") |
| `--short-desc is for a task given as text` | put `Short desc:` in the file instead |

## Watch

```sh
agent status                     # every team: rounds, a line per task, a count; the workers' pool
agent status --running           # only teams with open rounds, running tasks or questions; worker requests
agent status --task              # plus every task's plan, the parts of a split, the shares of items
agent status team-20261111-153000-t5m8   # one team; also a task-… or a round-… ID
agent status --accounts          # paused accounts and 5h/7d limit readings (reads files, no daemon)
agent status --investigators     # what each investigator does now
agent status --json              # the teams as one JSON array (UTC times)
```

Read a task line: `running, last activity …` is the time its CLI output last changed — a task that stays
unchanged for long may hang. `questions, questions number 2 wait for answers` means you must answer.
`stopped (by the harness: …)` or `waiting (…)` says why. A round line says where its work is: `only local`,
`PR draft`, `PR ready`, `PR in review`, `PR approved`.

`agent status <task>` shows one task in detail (context of its last run, sandbox, commit guard). There is no
`agent show`.

The story and the logs, from `history.db` (works without the daemon):

```sh
agent log --team team-20261111-153000-t5m8      # the rounds of a team, in order
agent log --round round-20261111-153001-q1w2    # one round: item, agents, runs, PR, reviews
agent log --task task-20261111-153001-k3x9 -n 50   # daemon log rows of one task; -f follows
agent log --level warn --since "2026-11-21 17:00"  # filter rows; also --event, --grep, --agent, --run
agent checkpoints task-20261111-153001-k3x9 --show # where a task stands, as an agent is told it
```

Files to read when you need them: `tasks/<task>/runs/<run>/out.jsonl` (raw CLI output),
`tasks/<task>/gate-<n>.log` (a gate's output), `records/<task>/` (the copies the daemon owns: questions, gate
record, stage results). When something looks wrong, run `agent debug --team|--round|--task <id>` and follow
the team-agents-diagnose skill.

## Answer the human-in-the-loop

You are told through **notifications**: files `notification-<UTC time>-<n>.md` in `$AGENTS_HOME/notifications/`
(or `[notifications] directory`), first line the title; `[notifications] command` also pushes them.

A task with status `questions` waits for you. Answer the copy the daemon owns,
`$AGENTS_HOME/records/<task>/questions-<n>.md` — never the run's own file in `tasks/<task>/`:

```sh
agent answer task-20261111-153002-k3x9               # opens your editor; closing it sends the answers
agent answer task-20261111-153002-k3x9 -f answers.md # sends the verdicts from a filled-in file
```

Or edit the records copy: write each `**Verdict:**`, put `**ANSWERED**` (both pairs of stars) on the last line and
save. `ok` accepts the recommendation. Questions from the checks before review (`[checks:v1]` in the title) take
only `allow`, `refuse` or `allow except <path> …` — `ok` is refused there. Format and every verdict form:
`references/questions-file.md`.

If `agent answer` refuses: a task still `running` must end its run first; `not waiting for answers` means there
is nothing to answer; incomplete or invalid verdicts are named — fix them and run it again.

## Steer

| Command | Effect |
|---|---|
| `agent say <task\|team> words…` | a message on the bus; read at the agent's next look, a waiting task is woken |
| `agent pause <task\|team>` / `agent unpause …` | hold it; go on in the same session |
| `agent stop <task\|team>` / `agent resume …` | end the run; nothing starts until resumed. `resume` also restarts failed or waiting tasks |
| `agent renew <task>` | next run starts a new session, briefed from checkpoint, commits and unread messages |
| `agent swap <task> <agent>` | give the task to another configured non-worker agent; worktree, branch, questions stay |
| `agent add <round> <agent>` | add a free agent to the team owning an open round; it takes the next ready item |
| `agent remove <team> [--force]` | bundle unmerged branches to `removed/<team>.bundle`, close open PRs, delete worktrees; `--force` ends running work first |
| `agent accept <team>` | close a team whose closing checks are failing or running as done |
| `agent unhold <agent\|account>` | lift a provider's hold (after the human raised a limit): the agents take new runs at once |

- A refusal exits 1 and says why on stderr (a done task: `it has nothing left to do`); clap usage errors exit 2.
- A task that waits for answers is not stopped, paused or resumed: answer it first.
- A worker's task while it serves a request: `agent stop` stops that run (the request goes to another worker);
  `status`, `swap`, `renew`, `pause`, `say` and `resume` refuse it.
- `the daemon does not know swap; restart it with this version` means the daemon runs an older binary.
- Idle teams (no run or commit for `[limits] idle_team_minutes`, default 120) are removed automatically, with
  the same bundle; an unanswered question does not protect a team. Set it to `0` to keep them.
- Restore removed work: `git fetch $AGENTS_HOME/removed/<team>.bundle refs/heads/<branch>:refs/heads/recovered-work`.

## Publication and merging

`[repos.NAME] publication` (or `[repo]` of the rules file) is read when a team is created; a running team keeps
its mode.

- `integration` (default): the coordinator takes members' work into its branch and publishes it; items may share
  a pull request.
- `per-item`: each item is a pull request of its own from its holder's branch; the holder keeps the item through
  review and fixes until it merges. Item N.2 of a feature, and any feature with `Depends on:`, wait for the
  earlier merge. The daemon merges one approved PR per repository per look, after merging the base into the branch
  and gating that head.
- With `[repos.NAME.release]` (`whatsnew`, `fragment`, `tags`) in per-item mode the harness owns versions: a PR
  writes its notes to the fragment (for example `changes/next.md`) and must not touch version lines, `Cargo.lock`
  versions or the WhatsNew file; right before the merge the harness raises changed crates by `0.1.0`, writes the
  WhatsNew entry with the real PR number and removes the fragment. README.long.md, "Versions and WhatsNew in the
  per-item mode".
- Without `--no-merge` approved PRs merge by themselves (autopilot); with it, you merge. A PR merged by hand on
  GitHub also completes its item.

## Read next

- `references/task-file.md` — writing a task file. Read before every `agent run -f`.
- `references/questions-file.md` — answering questions, checks questions and the harness's own questions.
- README.long.md, "Answers and controls", "`agent status`", "Removing a team", "Swapping the agent of a task".
- Diagnosing a stuck or failed team: the team-agents-diagnose skill. Changing team-agents itself: the
  team-agents-develop skill.

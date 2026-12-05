# Concepts — what the words mean and how the parts relate

This page explains the words the harness uses — task, item, round, plan, run and the others — and how they fit
together. It is written for someone who reads `agent status`, a notification or a log and wants to know what each
word stands for. It defines; it does not repeat the details. Each entry links to the document that holds them:
[`task-list.md`](task-list.md), [`plan.md`](plan.md), [`state.md`](state.md), [`daemon-overview.md`](daemon-overview.md),
[`checkpoints.md`](checkpoints.md) and the full guide [`README.long.md`](../README.long.md).

## The picture

```
AGENTS_HOME ── one daemon ── state.json, history.db, tasks/, worktrees/
   │
   └── team  (agent run …, from one task list)
         ├── crew: coordinator (lead) + members        workers: a shared pool, outside the crew
         ├── task list ── features ── items ── (shares, split parts)
         ├── tasks: one per agent of the crew ── worktree + branch + plan (.agent/plan.md)
         │      └── runs ── one session, resumed run after run
         └── rounds: one per item ── one pull request ── gate → prechecks → review passes → merge
                                                           reviewers: investigators outside the team
```

In one sentence: a **team** works through the **items** of its **task list**; each item is done in one **round**,
which ends in one **pull request**; the item is done by an agent's **task**, which keeps a **plan** of steps and moves
forward through **runs** of the agent's CLI.

## Where the work comes from

**Task list.** The text given to `agent run` (`-f tasks.md` or inline). It has an optional header (`Coordinator:`,
`Short desc:`, `Allow:` lines), a **brief** that every member reads, and numbered **features** that hold the items. A
plain text without items is valid too: it becomes one round for the whole work, with no pull request.
[`task-list.md`](task-list.md).

**Brief.** Everything before the first feature, without the header lines: the context every agent of the team reads.

**Feature.** A group of items, `N. Title` at column 0. A feature may say `Depends on:` other features; its items
start only after those have merged.

**Item.** One `[ ] N.M Title` line with its indented description: one unit of work that ends in **one pull request**.
An item may name a minimum `Tier:`, the result the reviewers check (`Expected result:`, numbered `R1`, `R2`, …) and
the commands that show it works (`Checks:`, `K1`, `K2`, …). Its progress is its **phase**:
`pending → in_progress → in_review ⇄ fixing → approved → done`. `[x]` in the list means done from the start.

**Share.** A `Share: …` line inside an item: a piece of the item's work that a free member does for the member that
holds the item (for example, checking facts or writing named tests). Shares are named `ITEM#N` (`2.1#2`) and answered
in a file. The item stays with its holder. [README.long.md, "Shares of an item"](../README.long.md#shares-of-an-item).

**Split and parts.** When an item is too big, the coordinator may propose to split it (`SPLIT:`). The human approves
the whole plan; each **part** gets a letter, its own branch and its own pull request, and opens when the parts it
depends on have merged. [`task-list.md`, "Approved split plans"](task-list.md#approved-split-plans-core-format).

`Allow:` lines allow named paths in advance for the prechecks (never `AGENTS.md`, `CLAUDE.md`,
`.github/workflows/`).

## Who does the work

**Agent.** A named entry of `agents.toml`: a CLI (Claude Code, Codex, Antigravity, OpenCode), a model and an
**account** (the subscription or provider key it spends). An agent has one run at a time over the whole installation.

**Tier.** The capability class of an agent: `investigator` > `normal` > `worker`. Items, takeovers and reviews choose
agents by tier.

**Team.** What `agent run` creates from one task list. A **solo** team is one agent doing the whole list; a real team
has a **crew**: one **coordinator** and at least one **member**. A team works in one repository, either in
**autopilot** (approved pull requests merge by themselves) or with `--no-merge` (the human merges).

**Coordinator (lead).** The agent that leads the team: it gives guidance, plans, splits, answers questions and
delegates. In the default `integration` publication mode it takes members' finished work into its own branch,
publishes it and answers the review. In `per-item` mode (`[repos.NAME] publication`) it never merges, cherry-picks
or copies a member's branch: each item is published from its holder's branch. It takes an item itself only when no
member meets the item's tier.
"The lead" of a round is the agent whose branch the pull request is made from — the coordinator in an integration
team, the item holder in a per-item team, or the agent itself in a solo team. With `[limits] lead_shift_minutes`
the lead role passes between agents in turns.

**Member.** An agent of the crew that does items. The daemon gives each free member the next item it may take; a
member does one item at a time and reports `DONE` when its gate passed. In `per-item` mode it keeps the item through
review and approval until the pull request merges or closes; review fixes return to that holder on the PR branch.

**Worker.** An agent of the `[tiers] workers` pool. Workers are not in any crew and are not named on the command line:
a solo agent, member or coordinator sends a **request** to the pool (`delegate`), naming a step of its plan, the files,
a check and what to do. A worker does it in a worktree of its own and returns the result. Cheap models do small,
checkable steps this way.

**Investigator.** A strong agent (`investigator` tier). Investigators review pull requests as **reviewers** (always
from outside the team), answer the team's technical questions in an **investigation**, and may also lead or join a
team.

**Reviewer.** An investigator asked to review a pull request. At least two review each pull request; the daemon
creates a task for each.

**Human.** The owner. Answers questions files, allows what only the human may allow, and steers with `agent say`,
`stop`, `resume`, `swap`, `add`, `remove`.

## How the work is carried

**Task.** One agent's place in a team: the coordinator's task, each member's task, each reviewer's task, each worker
request's task. A task has an ID (`task-YYYYMMDD-HHMMSS-xxxx`), a **status** (`queued`, `running`, `waiting`,
`questions`, `done`, `failed`, `stopped`, …), a git **worktree** with its own **branch**, a directory
`tasks/<task>/` with its files, and a series of runs. A member's task lives through several items, one after another;
its branch for an item is named after the item (`…-2.1`). A task can change hands (**takeover**, **swap**, **renew**):
it keeps its worktree, branch and plan, and the new agent is briefed.

**Run.** One start of the agent's CLI for a task. The daemon builds the prompt, starts the CLI, records every step in
the history, and acts on the `STATUS:` line of the final message: `DONE`, `QUESTIONS`, `FAILED` or `SLEEPING` (a
team agent waiting for its bus). A member may also end `EXCLUDED`, and a lead `RETURNED: <item>`.

**Session.** The CLI's conversation. The runs of a task resume the same session until the daemon starts a new one
(its context grew too large, it went wrong, the task changed hands); a new session gets the whole prompt and a briefing
from the checkpoint.

**Plan.** The task's own list of steps, kept by the agent in its worktree at `.agent/plan.md`: the intent, **stages**
(`N. Title`) and **steps** (`[ ] N.M Title`, with `Files:`, `Check:` and `For: R1, K2`). The plan has the task list's
form, one level down: a stage is to a plan what a feature is to a task list, and a step what an item is. The daemon
reads the plan after every run, keeps its versions in the history, judges the steps marked done by their checks, and
sends a run back when the plan is missing, unreadable or loses steps. The plan belongs to the **item**: the first run
for the next item starts a new plan. [`plan.md`](plan.md).

**Checkpoint.** The daemon's written account of where a task stands — what is to be done, what is done, what is left,
and a `next:` line — taken when something happens, together with a **snapshot** of the worktree. A new session or a new
agent starts from its **briefing**. The plan feeds it; the checkpoint is the harness's, the plan is the agent's.
[`checkpoints.md`](checkpoints.md).

**Snapshot.** A copy of a worktree's uncommitted files, stored as a git ref (`refs/agents/snapshots/…`), so that the
work of a cut run is not lost.

**Bus (`agentbus`).** The MCP server every run talks to: messages between the agents of a team, reservations of
shared resources (for example `rust-tests`), the team's board, worker requests, investigations and the per-repository
**notebook** of things learned.

## How the work is delivered

**Round.** The work of a team on **one item**, from the moment the item is first given to a member to its merge (or
its approval with `--no-merge`). In `integration` mode the coordinator publishes member work from its integration
branch; several items can share a pull request. In `per-item` mode each item has **one pull request** of its own. The
round's branch is the item holder's branch, and that agent keeps the item until its pull request merges or closes.
Under `--no-merge`, approval does not release the next item of the feature: it waits for the human
to merge. A round is `open`, or `closed` as `merged`, `approved` or `abandoned`; a closed round does not reopen (an
abandoned one may, under strict rules). Each
run names the rounds it works for. With `[limits] round_minutes` set, an agent that works on a round that long
without its pull request in review is stopped and the task handed over. "Round" means only this: questions files
are numbered, and the reviews of one head are a review pass.
[`state.md`, "Rounds"](state.md#rounds).

**Gate.** The repository's check command (`make gate` here), run through `agent gate` so that its result is
recorded with the commit and whether the tree was clean. Only a recorded pass at the tip, on a clean tree, lets the
work be published. A gate run any other way does not count.

**Prechecks.** What the daemon checks in the round's diff before the review: existing tests changed, protected files
changed, frozen tests edited outside a `TEST-FIX:` commit, code without tests, unexplained suppressions. Some findings
go back to the team; some only the human may allow, in a **checks questions file**.

**Pull request (PR).** Opened by the daemon from the coordinator's integration branch for member work in
`integration` mode, or from the item holder's own branch with no other item in `per-item` mode: first as a draft, then
ready once the prechecks pass. Its description is the lead's `description.md` plus the harness's sections
(gate, size, allowances).

**Review pass.** The reviews asked for one head of a pull request. The first pass is independent: the reviewers do not
see each other until all have reported. Each report has a `VERDICT:` (`APPROVE` or `REQUEST_CHANGES`) and numbered
**findings** (`BLOCKER`, `MAJOR`, `MINOR`).

**Fix pass.** The lead's answer to a pass that asked for changes: each finding `FIXED` or `EXPLAINED`, with commits.
Later passes verify the answers against the diff since the last reviewed head. The item is `fixing` meanwhile.

**Merge.** When every review of a pass approves, the daemon merges the pull request at the reviewed head (autopilot).
A conflict sends the lead a **conflict pass**: merge the base, no rebase. After the merge the item is `done`, the round
is closed and the next item starts.

**Send-back.** Any time the harness returns work to an agent instead of taking it: a gate that did not pass, a plan
that does not read, a precheck finding, a report without a verdict. Send-backs are counted; past the limit the human
is asked.

## The human in the loop

**Questions file.** `tasks/<task>/questions-N.md`: numbered questions an agent (or the harness) puts to the human,
each with options and a recommendation. The human writes a `**Verdict:**`, then `**ANSWERED**`, or runs
`agent answer`; the task waits meanwhile. A **checks** questions file (`[checks:v1]`) asks only `allow`, `refuse` or
`allow except …` about precheck findings, and only the human may answer it. [`state.md`, "Questions
files"](state.md#questions-files).

**Notification.** A file in `notifications/` (and a message, where configured) when the human should know or act:
questions, merges, failures, stops.

## The words side by side

| Word | Belongs to | One of it holds | Ends with |
|---|---|---|---|
| team | `AGENTS_HOME` | one task list, a crew, tasks, rounds | all items done, or removal |
| task list | team | brief, features, items | — |
| feature | task list | items | all its items done |
| item | feature | a description, requirements, checks, shares | `done` (merged) |
| split part | item | a part of an item's work | its own merged pull request |
| share | item | a piece of work for a free member | an answer file |
| task | team | worktree, branch, plan, runs | `done`, `failed`, `stopped` |
| plan | task (per item) | intent, stages, steps | every step done or given up |
| step | plan | `Files:`, `Check:`, `For:` | `[x]` with its check passing |
| run | task | one CLI start, many recorded steps | a `STATUS:` line |
| session | task | the CLI's conversation | a new session |
| round | team, for one item | `integration`: coordinator's branch; `per-item`: holder's branch and own PR | `merged`, `approved` or `abandoned` |
| review pass | pull request | the reviews of one head | all approve, or a fix pass |
| fix pass | round | answers to findings, commits | the next review pass |
| questions file | task | numbered questions | `**ANSWERED**` |

Two pairs are easy to mix up: a **task** is an agent's place and lasts through several items, while a **round** is one
item's way to a merge. In `integration` mode a member does the work and the coordinator publishes it; in `per-item`
mode the holder's task both does the work and supplies the publication branch. And a
**step** of a plan is the agent's own unit of progress, while an **item** of the task list is the unit the human
planned and the reviewers judge.

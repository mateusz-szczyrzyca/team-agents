# Failure patterns

The bold title is the symptom; then **Confirm** (what proves it), **Do**, and **Bug when** (report it as a harness
bug). Generalized from real stalls; fixed bugs are left out. Where this list and the code disagree, trust the code and
`docs/log.md` (every event name and its fields).

## A. Questions and answers

**A1. The round waits for an answer of the human, but you see no question.**
- Confirm: list `records/<task>/questions-*.md` for every task of the round and open the newest; check `notifications/`
  for its notice; check for a `.set-aside-K.md` beside it. Read every task line: a stopped or paused member shows
  `you to resume …` / `you to unpause …` instead.
- Do: answer the newest file. If a member is stopped, read why (`agent status <task>`) before `agent resume`.
- Bug when: no open file, no notice and no stopped task explain the wait.

**A2. An answer was saved, but the task does not go on.**
- Confirm: the last line is not exactly `**ANSWERED**`; you edited `tasks/` and not `records/`; a verdict is blank or
  `ok` has no recommendation; the asking run still runs; `questions_file_invalid` or `questions_self_answered` in
  `agent log --task <task> --level warn`; no `questions_answered` row.
- Do: fix the file, or `agent answer <task> --file <file>`. A checks question accepts only `allow`, `refuse` or
  `allow except <paths>`, never `ok`.
- Bug when: a correct records copy, a running daemon, and still no `questions_answered` a minute later.

**A3. A task failed after `STATUS: QUESTIONS`.** The notice says the questions file is missing or invalid
(`questions_file_invalid`), and the `[plan] bounces` were used up. Do: `agent say <task> "<the answer, or what to ask
and in which file>"`, then `agent resume <task>`. Bug when: the agent wrote a valid file where it was told to.

## B. Reviews and fix passes

**B1. The lead's fix response is refused ("CORRECT YOUR FIX RESPONSE", then a notice "lead's fix response was refused").**
- Confirm: the refused line is quoted in the notice and in the lead's next prompt (`agent log --task <lead> --prompts`).
  Usual causes: a form the parser does not read, an unknown number, an answer to a closed finding, an EXPLAINED for a
  BLOCKER, a second explanation of one finding.
- Do: `agent say <lead task>` with the exact lines: `FINDING 3: FIXED` or `FINDING 4: EXPLAINED — why`. Resume it if
  it was held.
- Bug when: a form that `README.long.md` ("Pull requests, reviews and merges") says is read is refused, or the
  correction lists no allowed answer.

**B2. "A finding answered FIXED needs a commit": the tip is still the reviewed commit.**
- Confirm: the fix was made only outside the branch.
- Do: commit the fix and run `agent gate`. A fix of the PR text goes into the item's `description-<item>.md` during
  the pass (the verifiers check it); for a MAJOR, EXPLAINED once is allowed. After 3 corrections a notice names
  `agent say <task> <instructions>`.
- Bug when: a change of the item's description file in the pass is still refused.

**B3. The review does not move.**
- Confirm: the reviewer lines in `agent status <round>` say `failed`, `stopped` or `paused`; the wait line says
  `a free independent investigator`; `agent status --investigators`.
- Do: a failed or stopped reviewer is replaced as soon as an investigator is free. A paused one is replaced after
  `[review] replace_after_minutes` (15). To force it, `agent stop <reviewer task>`, or `agent resume <reviewer task>`
  to restart that reviewer.
- Bug when: a free investigator exists and nothing is asked of it for more than a few minutes.

**B4. The fix passes or the checks before the review are used up, and the human is asked.** The PR used up
`[review] fix_passes` (5), or the checks sent the round back `check_passes` (2) times (`checks_decided`,
`outcome = "asked_human"`). Answer it; for checks, judge the listed paths against the task's allowances. Bug when: the
checks ask again about a path you already allowed in this round.

## C. Publication, branches and merges

**C1. The lead or the holder says DONE, and nothing is published.**
- Confirm: `publish_off_branch` (the worktree has another branch out, with no gate at the item's tip),
  `publish_foreign_commits` (a per-item branch carries another item's commits, or a merge of a non-base branch),
  `worktree_switch_refused` (uncommitted tracked changes). `git -C <worktree> status` and `git -C <worktree> branch`.
- Do: `agent say <task> "switch to <item branch>, commit or stash, agent gate, then STATUS: DONE"`.
- Bug when: the holder was never told why, or the harness itself switched the branch wrongly.

**C2. The member's work is missing from the lead's branch.**
- Confirm: the lead got the `member-work-lacks` message (which commits and files); a second DONE without them asks the
  human (`notice-member-work-left`).
- Do: `agent say <lead task> "merge <member branch>, agent gate, DONE"`.
- Bug when: the work is in the lead's tip and the harness still holds the item.

**C3. A team on a list without items closed, and no PR was opened.**
- Confirm: the round said `open, only local`; `itemless_work_unpublished` names the branch and the commits.
- Do: open a PR from that branch yourself, or run the list again with numbered items (`[ ] 1.1 …`; see
  `docs/task-list.md` and the team-agents-task-files skill). This is a task-file mistake, not a bug.

**C4. An approved PR is not merged.**
- Confirm: `github_step_waiting` (its `outlook` is `may_pass` or `will_not_pass`), `github_call_failed`,
  `merge_base_gate_failed` (the items go back to the holder), conflict passes, and the merge queue
  (`merge_queue_next`: the oldest approval goes first).
- Do: wait for `may_pass`. Fix what `will_not_pass` names. A conflict goes to the lead's passes, then an
  investigator, then the human. `agent resume <team>` retries waiting GitHub steps at once.
- Bug when: GitHub has answered well again and the step still waits, or a resolved conflict stays held.

**C5. Every GitHub call fails (401 Bad credentials in `agent log --calls`).** The human puts a new `github_token` in
`secrets.toml` (and in any copy the installation keeps, such as a Podman secret). The daemon reads secrets only at its
start, so the operator restarts it; then `agent resume <team>`. Not a bug.

## D. Gates and tests

**D1. A test run is refused: `another tests are running now` (exit 75), or a gate waits long.**
- Confirm: the message names who holds the machine's test lock. A refusal is neither a pass nor a failure. A gate the
  daemon runs waits in line for the lock; one wait over 90 minutes is stopped and recorded as such a refusal
  (`gate_lock_wait_expired`).
- Do: wait; run your own test commands as `GATE_WAIT=1 make …` so they wait in line. A long queue is normal:
  `[verify] gates_at_once` (default 1) gates run at once, and the harness's own merge gates go first.

**D2. `gate: not run again: …` on the last line of `gate-N.log`.**
- Confirm: the gate failed twice in a row on the same clean commit with the same command.
- Do: fix the failure and commit. If the failure is not caused by the change, the agent says so in its questions
  file; after the human's answer the next gate runs.

**D3. The gate fails on tests that the change does not touch.**
- Confirm: the same test passes alone, or on `main`; `machine.txt` in the debug bundle shows high load, many leftover
  processes or a nearly full disk; other teams' gates fail the same way. Host limits (inotify watches, pipe buffers,
  programs outside the installation) cause such failures too: those are not harness bugs.
- Do: one more gate when the machine is quiet (through the questions answer). Report a flaky test as a bug. Its fix
  changes an existing test, which only the human allows (`AGENTS.md`, rule 1).

**D4. Other gate events.** `gate_plan_unreadable`: `.agent/plan.md` does not parse; fix it, run `agent gate` again.
`gate_timed_out`: a hanging test held the slot for `gate_timeout_minutes` (30). `plan_check_lock_busy` /
`plan_check_not_judged`: a step check waited for the lock; after `[plan] bounces` send-backs a plan question comes.
`test_census_mismatch`: the gate ran another number of tests than the tip lists.

## E. Runs, sessions and agents

**E1. A run hangs or loops.** `last activity` is old; `run_hung` (also with `cause = "repeated_failure"` after
`[watchdog] loop_failures` failed calls in a row). The run is resumed, then the ladder below takes over. Do nothing,
unless the same task hangs again in a new session.

**E2. Runs end without a STATUS line.** `run_ended_without_status`. The task resumes twice, then gets one new session,
then another agent of `[replacement] agents`, then the lead (for a member) or the human. `run_no_tool_failed` means the CLI or model
is broken (not logged in, model gone): `agent swap`, and fix that agent's configuration.

**E3. Quota or rate limit.** `run_quota_exhausted`, `run_rate_limited`, `task_wait_for_free_agent`, `paused`; the wait
line says `the provider of <agent> until <time>`. Check `agent status --accounts`. Do: wait, or `agent swap <task>
<agent of another account>` (a quota-paused task is queued at once when the new account is free). Not a bug.

**E4. The round limit cut the task (`round_overdue`).** `task_handed_over` with `reason = "round_overdue"`, or the
task `failed` when nobody could take it. The clock (`[limits] round_minutes`) leaves out question waits, gates, DONE
waits and daemon outages. Do: `agent resume <task>` (it restarts the clock), or `agent swap`. Think about splitting
the item. Bug when: the cut came during a gate, a question wait or an outage.

**E5. The ladder ended.** `[replacement] new_sessions` and `replacements` are used up, and the human is asked `a` (one
more new session) or `b`. Do: answer, or `agent resume`. Raise the keys if it happens often. Not a bug.

**E6. The lead cannot take a member's work.** In a per-item team, or with a sandboxed lead, the lead cannot write the
member's worktree. A member that went bad with no free replacement fails, and you are told. An overdue member gets one
new session of its own instead; a second overdue in the same round stops it and asks you `a` (one more session) or
`b`. Do: answer, or `agent swap <member task> <free agent>`, then `agent resume <member task>`.

**E7. `stopped (by the harness: outside an open round)`.** `run_outside_round`. The task has no open round. It is
usually harmless: its work sits in another round's PR, or its next item is not open yet. Leave it; resume it when its
round opens. Bug when: it holds the only copy of an item's work and nothing will ever reopen it.

**E8. The team is asleep.** Every task sleeps with work unfinished. After `[watchdog] asleep_minutes` (5) the lead is
woken, twice; then the human gets a "team asleep" notice. Do: `agent say <lead task>` with the next concrete step
(for example "integrate item 2.1 from <branch>"). Bug when: the harness had what it needed to wake the right task.

**E9. Queued behind a busy agent.** `queued, waits for <agent>, running in <team>`; `task_waits_for_agent`. After
`[replacement] busy_after` a free agent of the same tier takes it. With no free agent it waits. Do: `agent swap`.

**E10. A sandboxed run fails at its start.** `sandbox_unavailable` (the kernel lacks Landlock), `cli_settings_changed`
(protected CLI settings changed), or `permission denied` in `err.log` on a path outside the worktree (the CLI's own
state directory). Check the `sandbox:` line of `agent status <task>`. Do: swap to an agent with another CLI meanwhile.
Bug when: the harness should grant that path.

**E11. Resource limits.** `the run went over its memory limit of <n> MiB` or `the run reached its limit of <n>
processes`. Raise `[limits] run_memory_max_mib` / `run_tasks_max`, or ask for fewer parallel build jobs.

**E12. A pool worker is stuck.** The wait line says `a pool worker's step`. `[workers] seconds` caps a run;
`worker_wait_returned` hands the step back to the holder. Do: `agent stop <worker task>`.

## F. Daemon and host

**F1. The daemon is not running.** `the daemon is not running (nothing listens on …)`; `daemon.alive` is old. In the
journal or `agent log --event daemon_stopped`, read the `outcome`. A `daemon_started` with no `daemon_stopped` after it
means a crash; also look for `daemon_panicked`. `state_save_failed` stops the daemon by design (the unit restarts it).
The same error at every start is a crash loop on something saved in the state: back up `state.json` and report it.
The operator restarts the daemon. Any crash is a bug.

**F2. The daemon answers slowly.** `the daemon did not answer within 30s`; `owner_busy` rows name the slow `step`.
Check the load in `machine.txt`. Bug when: it recurs on a machine that is not overloaded.

**F3. A fix is merged but the behaviour has not changed.** The second line of `agent status` says the daemon runs
other versions, or the debug summary says the executable is newer than the daemon. The daemon still runs the old
code until the operator restarts it.

**F4. A configuration change broke things.** The daemon reads `agents.toml` only at its start (`run-config/` holds
the copy). An agent in neither tier list gives ``agent <name> is in neither list: add it to `normal` or to `workers` ``,
and unknown keys are refused, also new keys under an older binary. Do: restore the backup and check the
file before the next restart.

**F5. Disk.** Below `[disk] low_free_gb` (100) a notice lists the largest worktrees. Below `min_free_gb` (20) no run
starts and `agent run` is refused. The debug bundle's anomalies flag a filesystem 90 % full. Do: remove finished teams
(`agent remove`) and clones of your own. Never delete a live task's worktree.

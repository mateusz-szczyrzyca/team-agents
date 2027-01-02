# What is new in `agent`

Newest first. One entry per version, written by the pull request that raises it — the rule and the form are in
[`AGENTS.md`](AGENTS.md), "Commits and pull requests". Every line names in brackets the crates or modules the
change is in: `[agent]`, `[agent-core]`, `[agent-runtime]`, `[agent-web]`, `[agentbus]`. The entries start with
0.16.0; what came before is in the merged pull requests.

From PR #271 every crate has a version of its own: a pull request raises by `0.1.0` the version of each crate whose
code it changes, and only those, and the heading names them (`## agent 0.109.0 · agent-core 0.109.0 — ...`). Until
0.108.0 the four crates shared one version, and the heading gave that one.

## agent 0.527.0 · agent-core 0.441.0 — 02.01.2027 — PR #1374

### Bug fixes
- [agent] [agent-core] A rebuild or restart that waits no longer waits for hours behind working teams: while it waits, the daemon starts no new run and wakes no one, the runs in flight end, and the restart comes at the first empty moment. Gates, stage checks and merges go on.

## agent 0.526.0 · agent-core 0.440.0 · agent-runtime 0.333.0 — 02.01.2027 — PR #1361

### New features
- [agent] [agent-core] [agent-runtime] `agent hostctl host` also tells which commit runs live and whether `main` is ahead, who holds the machine's test lock and for how long, and the size of the build directories and of the history.

## agent 0.525.0 · agent-core 0.439.0 — 02.01.2027 — PR #1377

### New features
- [agent] [agent-core] `agent hostctl rebuild --force` builds the image of `origin/main` and restarts at once, without waiting for running runs, so a merged bug fix is live now; like `restart --force` it is refused unless `allow_force` is set. A rebuild without `--force` is sent as before, so an older host helper still accepts it.

## agent 0.524.0 — 02.01.2027 — PR #1375

### Bug fixes
- [agent] A rebuild that starts over because main moved keeps the deadline of its first wait, so it holds the host helper at most `wait_minutes`, not that many minutes for each start-over.

## agent 0.523.0 · agent-core 0.438.0 · agent-runtime 0.332.0 — 02.01.2027 — PR #1360

### New features
- [agent] [agent-core] [agent-runtime] `agent hostctl host` also lists the five processes that used the most CPU and the five that wrote the most to disk in the last second, with the task they belong to.

## agent 0.522.0 — 02.01.2027 — PR #1371

### Bug fixes
- [agent] A reviewer whose run was cut is told the pull request's head again when it goes on, not the commit it had checked out itself, and its worktree is put back at that head.

## agent-web 0.166.0 — 02.01.2027 — PR #1367

### Enhancements
- [agent-web] The room on `/supervisor` reads like a messenger: the human's messages sit on the right, the supervisors' and the daemon's on the left, and the daemon's entries (proposals, votes, actions) are green.

## agent 0.521.0 — 02.01.2027 — PR #1363

### Bug fixes
- [agent] `agent hostctl host` names the version of the agent binary on its agent-hostctl line; before, it showed agent-core's version after the word "agent".

## agent 0.520.0 · agent-core 0.437.0 · agent-runtime 0.331.0 — 02.01.2027 — PR #1356

### New features
- [agent] [agent-core] [agent-runtime] A supervisor without a local history reads --calls (also -f), --models and --reminders through the daemon; agent log never sends it to the row form.

## agent 0.519.0 · agent-core 0.436.0 · agent-runtime 0.330.0 — 02.01.2027 — PR #1359

### New features
- [agent] [agent-core] [agent-runtime] `agent hostctl host` shows the host to a supervisor or the human: load and CPU (busy, idle, waiting on disk), memory and swap, free disk, and whether the daemon's services run; it answers also while a rebuild waits.

## agent 0.518.0 · agent-core 0.435.0 · agent-web 0.165.0 — 02.01.2027 — PR #1358

### New features
- [agent] [agent-core] [agent-web] When a supervisor asks you to choose (a line "Choose one:" followed by "a) …", "b) …"), the Supervisor page shows the choices as buttons: pick one and press Send, no typing; the answer goes to that supervisor as a reply to its message.

## agent 0.517.0 — 01.01.2027 — PR #1355

### New features
- [agent] Under agreement "lead", the lead's own proposal now runs when its objection time ends without a no vote, once, also after a restart of the daemon; one whose target is gone by then is dropped. Before, it waited for a vote.

## agent 0.516.0 · agent-core 0.434.0 · agent-runtime 0.329.0 · agent-web 0.164.0 — 01.01.2027 — PR #1353

### Bug fixes
- [agent] [agent-core] [agent-runtime] [agent-web] A message to the supervisors that the daemon is slow to take is no longer shown as failed, and sending it again does not write it twice.

## agent 0.515.0 · agent-core 0.433.0 · agent-runtime 0.328.0 — 01.01.2027 — PR #1351

### New features
- [agent] [agent-core] [agent-runtime] A supervisor without a local history reads the --show views and --stats of agent log through the daemon.

## agent-web 0.163.0 — 01.01.2027 — PR #1352

### Enhancements
- [agent-web] The Supervisor page no longer redraws the whole room every two seconds: it adds only the new entries when the room changes, and an entry you opened stays open.

## agent 0.514.0 · agent-core 0.432.0 · agent-runtime 0.327.0 — 01.01.2027 — PR #1335

### New features
- [agent] [agent-core] [agent-runtime] A supervisor's proposal that the supervisors cannot agree on by its deadline is sent to you once, with every vote and the command to decide it: `agent vote P-N yes` or `agent vote P-N no`.
- [agent] [agent-core] A supervisor's vote on a proposal that was sent to you is recorded and runs nothing: you decide it with `agent vote P-N yes` or `agent vote P-N no`.
- [agent] [agent-core] An agreed proposal runs as its proposer asked; one the supervisors cannot agree on is sent to you, and one whose target is gone is dropped.

## agent 0.513.0 · agent-core 0.431.0 · agent-runtime 0.326.0 — 01.01.2027 — PR #1347

### New features
- [agent] [agent-core] [agent-runtime] Answering `a` or `run: <agents>` on a post-merge produced-list question starts the produced task list as a new team at or after the merge commit, and re-asks with the reason if the start is refused.

## agent 0.512.0 · agent-core 0.430.0 · agent-runtime 0.325.0 · agent-web 0.162.0 — 01.01.2027 — PR #1331

### New features
- [agent] [agent-core] [agent-runtime] [agent-web] A supervisor without a local history reads the story of a round or a team (agent log --round/--team) through the daemon.

## agent 0.511.0 — 01.01.2027 — PR #1348

### Bug fixes
- [agent] A failed stage check's log is read back only when it is a regular file of its own: a link to another file or a named pipe in its place is refused, so a run can no longer make the daemon quote a file it may not read, or hang on the log.

## agent 0.510.0 · agent-core 0.429.0 · agent-runtime 0.324.0 — 01.01.2027 — PR #1341

### New features
- [agent] [agent-core] [agent-runtime] When the PR of an item that produces a task list merges, you are asked whether to start that list as a new team (`a`, `run: <agents>`, `b`).

## agent-core 0.428.0 · agent-runtime 0.323.0 — 01.01.2027 — PR #1340

### Enhancements
- [agent-core] [agent-runtime] Add produced-list question types, verdict parser (`a`, `run: <agents>`, `b`), prompt template, and `produced-lists.json` sidecar storage.

## agent 0.509.0 — 31.12.2026 — PR #1333

### New features
- [agent] A round whose item produces a task list goes back to its team when the list is missing or would be refused by `agent run`.

## agent-core 0.427.0 — 01.01.2027 — PR #1337

### Bug fixes
- [agent-core] A `STATUS:` line that an agent only quotes inside a code block no longer counts as its status: an answer that showed another agent's `STATUS: SLEEPING` step and ended `STATUS: DONE` was taken as sleeping, and its investigation failed.

## agent 0.508.0 · agent-core 0.426.0 — 31.12.2026 — PR #1327

### New features
- [agent] [agent-core] An agreed proposal runs as its proposer asked; one the supervisors cannot agree on is sent to you, and one whose target is gone is dropped.

## agent 0.507.0 · agent-core 0.425.0 — 31.12.2026 — PR #1330

### New features
- [agent] [agent-core] An item can name the task list it produces (`Produces: task-list PATH`); `agent run --check -f FILE` checks a task list without starting it.

## agent 0.506.0 — 31.12.2026 — PR #1332

### Bug fixes
- [agent] A supervisor's status request that reaches a busy daemon no longer makes a second, identical room entry: the host helper took the daemon's late answer for a lost entry and wrote the next identical status again.

## agent 0.505.0 — 31.12.2026 — PR #1329

### Bug fixes
- [agent] A supervisor's repeated status requests to the host helper now really write one room entry until the outcome changes; before, the helper took the daemon's acknowledgement for a failure, wrote every request and logged "room audit failed" each time.

## agent 0.504.0 · agent-core 0.424.0 — 31.12.2026 — PR #1326

### New features
- [agent] [agent-core] The room shows each proposal when it opens and every vote and reason once it is resolved; under "lead" the lead answers first.

## agent 0.503.0 · agent-core 0.423.0 — 31.12.2026 — PR #1324

### New features
- [agent] `agent vote P-N yes|no --reason "..."` and `agent proposals`: supervisors vote blind on each other's proposals; your own vote decides one at once.
- [agent-core] Supervisors can vote on proposals and see their own votes before a decision; the human can see every vote.

## agent 0.502.0 — 31.12.2026 — PR #1323

### Bug fixes
- [agent] A supervisor's repeated status requests to the host helper no longer flood the room: one entry is written when the outcome changes.

## agent 0.501.0 · agent-core 0.422.0 — 31.12.2026 — PR #1309

### Bug fixes
- [agent] [agent-core] A human answer to a member's questions is also sent to the team's coordinator, with the questions and the verdicts; before, the coordinator never saw it and asked the human again.

## agent 0.500.0 — 31.12.2026 — PR #1321

### Bug fixes
- [agent] `agent answer` takes the answer to the question whether a member stopped for its overdue round gets one more session; before, it refused the stopped task, so a supervisor could not answer that question at all.

## agent 0.499.0 — 31.12.2026 — PR #1322

### Bug fixes
- [agent] A supervisor no longer restarts a daemon that is only busy: `agent hostctl status` reports a daemon that does not answer within 10 s as alive but busy (exit 0), and only a daemon that is not running counts as silent.

## agent 0.498.0 · agent-core 0.421.0 — 31.12.2026 — PR #1320

### New features
- [agent] [agent-core] With several supervisors a change one of them asks for becomes a proposal the others vote on.

## agent 0.497.0 · agent-core 0.420.0 · agent-runtime 0.322.0 — 31.12.2026 — PR #1318

### New features
- [agent] [agent-core] [agent-runtime] Below `disk.low_free_gb` with `disk.reclaim` on (the default), the daemon releases the build directory of every reviewer task whose run has ended at the crossing itself, once per crossing, and the low-space notice says what was reclaimed with one line `Reclaimed: <N> GB from <K> build directories, <T> teams removed` (or `Reclaimed: nothing`); `disk_reclaimed` is logged with `freed_bytes`, `build_dirs` and `teams`. With `reclaim = false` the crossing keeps today's behaviour byte for byte, the notice included.

## agent 0.496.0 · agent-web 0.161.0 — 31.12.2026 — PR #1312

### Enhancements
- [agent] A supervisor answering in the room is given only the room's history of the last 24 hours; older entries stay in the room and on the page.
- [agent-web] The Supervisor page opens at the newest entry (the oldest are at the top), and every new entry brings the view down to it; a refresh with nothing new leaves the view where you scrolled.

## agent 0.495.0 · agent-core 0.419.0 — 31.12.2026 — PR #1317

### New features
- [agent] [agent-core] Below `disk.low_free_gb` with `disk.reclaim` on, the idle scan removes a finished team at once with the reason `low disk space`, even when `idle_team_minutes` is `0`; unfinished or held teams stay, and `reclaim = false` keeps the old idle wait.

### Configuration
- [agent] [agent-core] changed: `[limits] idle_team_minutes` (default `120`) — setting it to `0` no longer retains finished teams indefinitely when `[disk] reclaim` is on and free space is below `disk.low_free_gb`; such a team without a hold is removed at once, so set `[disk] reclaim = false` as well to retain teams indefinitely.

## agent-core 0.418.0 — 30.12.2026 — PR #1316

### Configuration
- [agent-core] new: `[supervision] agreement` (default `"lead"`), `objection_minutes` (default `15`, 1–240), `lead_hours` (default `24`, 1–168) — how several supervisors agree before a change runs.

## agent-core 0.417.0 — 30.12.2026 — PR #1315

### New features
- [agent-core] Proposals are decided by the agreement you chose: the lead decides, all agree, or a majority.

## agent 0.494.0 — 30.12.2026 — PR #1310

### Enhancements
- [agent] A supervisor's runner asks the daemon much less: its status every 5 minutes instead of every 30 seconds, and its check for stalled rounds every 5 minutes instead of every 2. A question still wakes the supervisor at once, a new notification now within 5 seconds (it took up to 30), a message in the room within 30 seconds as before, and a daemon that stops answering is still noticed after 2 minutes.

## agent 0.493.0 · agent-core 0.416.0 — 30.12.2026 — PR #1298

### Bug fixes
- [agent] [agent-core] An answer saved in the questions file of a task whose run is still going is sent to that run on the bus at once; before, the run that asked and went on working saw it only after it ended.

## agent-core 0.415.0 — 30.12.2026 — PR #1308

### Configuration
- [agent-core] new: `[disk] reclaim` (default `true`) — whether the daemon frees disk space itself below `low_free_gb`. This version adds only the key; it changes nothing yet.

## agent 0.492.0 · agent-web 0.160.0 — 30.12.2026 — PR #1303

### Enhancements
- [agent-web] The Supervisor page's message form has no `To:` choice any more: a post always goes to every configured supervisor, and the form names them (`To: all supervisors (pilot)`).
- [agent-web] Room entries show numbered (`1. `) and `* ` lists as lists, besides paragraphs, line breaks, `- ` lists, bold, code and headings.
- [agent] A supervisor is told that the room shows Markdown, and to write its posts with real line breaks, lists and bold where that makes them clearer.

### Bug fixes
- [agent-web] An open dashboard page no longer asks the server for its menu counts nonstop (about 190 requests a second); the counts reload once per state change, and the live blocks, the Supervisor room among them, update at once again.

## agent 0.491.0 · agent-core 0.414.0 — 30.12.2026 — PR #1302

### Bug fixes
- [agent] [agent-core] The PR description lists, under "Allowed by the human", the files and kinds the human allowed in answer to the checks, so the security checker no longer blocks a change for an approval the human already gave.

## agent 0.490.0 — 30.12.2026 — PR #1307

### New features
- [agent] A supervisor can notify the human from its run: `agent notify "<title>" [text…]` (with the `notify` permission). Before, it had no command for it. The notice's second line, `From: supervisor <name>`, lets a notification command mark it; the installation's ntfy script starts such a title with ⭐⭐⭐.

### Bug fixes
- [agent] The host helper (`agent hostctl serve`) refused every request once a project's keys had moved into its rules file ("missing field `base_branch`"); it now reads `agents.toml` together with the rules files, as the daemon does.

## agent-web 0.159.0 — 30.12.2026 — PR #1300

### New features
- [agent-web] The Supervisor page shows the teams' questions among the room's entries, at the time they were asked: one folded line with the task, its first question's title and `open` or `answered` (and by which supervisor); the arrow opens the whole file with its verdicts.
- [agent-web] A supervisor's answer in the room no longer reads only `supervisor:pilot answer task-… questions-1: accepted`: it shows `supervisor pilot (claude opus) answered question 1 of task-…: <title>` and the outcome, with the questions and their verdicts behind the arrow.

## agent 0.489.0 — 30.12.2026 — PR #1299

### Bug fixes
- [agent] Removing a team ends its worker requests and frees their workers, and a request whose task no longer exists is failed instead of being queued again; before, such a request blocked the worker queue of every other team.

## agent 0.488.0 · agent-core 0.413.0 — 30.12.2026 — PR #1301

### Bug fixes
- [agent] [agent-core] A security block whose fix changed only the PR description is checked again once the reviewers approve the fix; before, the item waited for the human with no question to answer.

## agent-core 0.412.0 · agent-web 0.158.0 — 30.12.2026 — PR #1295

### New features
- [agent-core] [agent-web] A tagged Tailscale device can answer and post on the dashboard: list its tag in `[web] allowed_tags`, for example `["tag:trusted"]`. `tailscale serve` gives tagged devices no login, so before only untagged devices of a listed login could post. The dashboard asks the local tailscaled which device sent the request, and the answer is recorded as `<device>@<tag>`.

### Configuration
- [agent-core] new: `[web] allowed_tags` (default `[]`) — Tailscale tags whose devices may answer on the dashboard. **Action:** the dashboard must read `/var/run/tailscale/tailscaled.sock`; in a container, mount it.

## agent-web 0.157.0 — 30.12.2026 — PR #1294

### Enhancements
- [agent-web] The Supervisor page names what a supervisor runs after its name, for example `supervisor pilot (claude opus)`, and shows a supervisor's entries in yellow, so it is clear who speaks in the room.

## agent 0.487.0 — 30.12.2026 — PR #1293

### Bug fixes
- [agent] A running supervisor no longer loses the daemon when the daemon restarts: it reads its new token itself, instead of having every request refused until the supervisor is restarted.

## agent 0.486.0 · agent-runtime 0.321.0 — 30.12.2026 — PR #1292

### Bug fixes
- [agent] [agent-runtime] `agent status`, `--running`, `--investigators` and `agent status <id>` work inside a supervisor's run, where the secrets, the state file and the bus cannot be read; what cannot be read there is named in one line instead of failing the command.

## agent 0.485.0 — 30.12.2026 — PR #1289

### Bug fixes
- [agent] While the harness lists the tests of a round before its review, `agent status` says the round waits for "a gate of the harness, owed by the harness", no longer for an answer of the human that nobody asked for.

## agent 0.484.0 — 30.12.2026 — PR #1288

### Bug fixes
- [agent] `agent remove` no longer holds the daemon while a team's files are deleted: other commands are answered meanwhile, and the command waits for the end instead of giving up after 30 seconds.

## agent 0.483.0 — 30.12.2026 — PR #1286

### Bug fixes
- [agent] A supervisor running in its own container no longer loses the daemon after every daemon restart: the daemon keeps the supervisors' socket directory the container mounts and replaces only the socket in it.

## agent 0.482.0 — 30.12.2026 — PR #1284

### Bug fixes
- [agent] A supervisor's model run can read the `hostctl.toml` it was started with, so `agent hostctl` works from a supervisor: before, every call failed with "Permission denied".

## agent-runtime 0.320.0 — 30.12.2026 — PR #1280

### Bug fixes
- [agent-runtime] A run no longer fails to start when one of its directories is created at the moment its places are checked, and a place that cannot be checked is named in the error.

## agent 0.481.0 · agent-core 0.411.0 — 30.12.2026 — PR #1275

### Bug fixes
- [agent] [agent-core] Reviewers of one part of a split item are told which part they review and which parts come later, so they no longer report the later parts as missing.

## agent-runtime 0.319.0 — 30.12.2026 — PR #1278

### Bug fixes
- [agent-runtime] A short-lived process in the daemon's cgroup at its start, such as a `podman exec` into its container, no longer leaves every run without its memory, CPU and task limits until the next restart.

## agent 0.480.0 · agent-core 0.410.0 · agent-runtime 0.318.0 — 29.12.2026 — PR #1274

### Bug fixes
- [agent] [agent-core] [agent-runtime] A supervisor's part of a room turn is completed only by the run that answers it, also after a daemon restart.

## agent 0.479.0 — 29.12.2026 — PR #1272

### Bug fixes
- [agent] The next part of a split item gets its worker steps again: before, a step was never given to a worker when an earlier part had used its number.

## agent 0.478.0 · agent-core 0.409.0 · agent-runtime 0.317.0 — 29.12.2026 — PR #1269

### New features
- [agent] [agent-core] [agent-runtime] An authenticated supervisor's hostctl action, including `status`, `notify`, `restart` and `rebuild` outcomes, is written in the room for everyone to see.

### Enhancements
- [agent] [agent-core] [agent-runtime] Action: Upgrade and restart the host `agent-hostctl.service` before restarting supervisor clients and containers; old tokenless clients fail when supervisors exist, and older services reject the new `token` field.

## agent 0.477.0 — 29.12.2026 — PR #1268

### Bug fixes
- [agent] A member's DONE is no longer lost when it is woken afterwards for a message about another item: the round goes on instead of waiting for a correction.

## agent 0.476.0 · agent-runtime 0.316.0 — 29.12.2026 — PR #1264

### New features
- [agent] [agent-runtime] What each supervisor does through the daemon socket — including refused changes — is written in the room for everyone to see.

## agent-core 0.408.0 — 29.12.2026 — PR #1265

### Bug fixes
- [agent-core] A fix pass no longer loops on an empty "confirmed blockers" message after you accept a confirmed blocker as a known limitation in your answer to a question.

## agent 0.475.0 · agent-core 0.407.0 · agent-runtime 0.315.0 — 29.12.2026 — PR #1258

### New features
- [agent] [agent-core] [agent-runtime] Your supervisors answer one after another, and each sees what the ones before it said and did.

### Configuration
- [agent] changed: `[supervision] turn_minutes` (default `10`, 1–60) — starts at the launch of the run carrying the part, excluding queued time.
- [agent] changed: `[supervision] posts_per_hour` (default `6`, 1–60) — limits posts outside a supervisor's part; replies in its part do not count.

## agent-web 0.156.0 — 29.12.2026 — PR #1257

### New features
- [agent-web] Write to your supervisors from the Supervisor page, to all of them or to one; only the logins of `[web] allowed_logins` can.

## agent-web 0.155.0 — 29.12.2026 — PR #1249

### New features
- [agent-web] The dashboard has a Supervisor page: the whole room — your messages, every supervisor's replies and actions.

## agent 0.474.0 · agent-runtime 0.314.0 — 29.12.2026 — PR #1253

### Enhancements
- [agent] [agent-runtime] Prepare complete retained room context for future supervisor wakes; current wakes are unchanged.

## agent-core 0.406.0 — 28.12.2026 — PR #1246

### Enhancements
- [agent-core] Preserve supervisor declaration order when reading configuration.

## agent-web 0.154.0 — 28.12.2026 — PR #1245

### New features
- [agent-web] Supervisors' replies are shown with code blocks, bold text, lists, headings and web links; anything else stays plain text.

## agent 0.473.0 · agent-core 0.405.0 · agent-runtime 0.313.0 — 28.12.2026 — PR #1239

### New features
- [agent] [agent-core] [agent-runtime] Talk with your supervisors in one room: `agent say --to-supervisor "…"`, and read it with `agent room`.

## agent-core 0.404.0 — 28.12.2026 — PR #1241

### Bug fixes
- [agent-core] A coordinator of a per-item team is told that it never hands out items of the task list on the board or in a message, and its members never start an item on a branch of their own: before, a coordinator could send a member to an item out of dependency order.

## agent-core 0.403.0 · agent-runtime 0.312.0 — 28.12.2026 — PR #1237

### Enhancements
- [agent-core] [agent-runtime] Keeps recent supervisor room entries in state and redacted entries in history.

### Configuration
- [agent-core] new: `[supervision] turn_minutes` (default `10`, 1–60), `posts_per_hour` (default `6`, 1–60), `room_keep` (default `200`, 20–2000) — the supervisors' room.

## agent 0.472.0 · agent-core 0.402.0 — 28.12.2026 — PR #1235

### New features
- [agent] A supervisor with the permission `revive` restarts a daemon that stays silent, through the host helper, and always tells you.

### Configuration
- [agent-core] changed: `[supervisors.NAME] permissions` (default empty) also takes `revive` — lets the supervisor restart a silent daemon through the host helper.

## agent 0.471.0 · agent-core 0.401.0 — 28.12.2026 — PR #1226

### New features
- [agent] [agent-core] A supervisor's `wake.md` lists the human's documents with their first heading, size and changed mark, reading a project's documents from its clone.

### Configuration
- [agent-core] new: `[repo] supervisor_documents` (default empty) in a rules file and `[supervisors.NAME] documents` (default empty) — Markdown files your supervisors read besides `AGENTS_HOME/supervision/documents/`.

## agent 0.470.0 · agent-core 0.400.0 · agent-runtime 0.311.0 — 27.12.2026 — PR #1221

### New features
- [agent] [agent-core] [agent-runtime] `agent log --supervisor NAME` shows everything a supervisor asked, and a supervisor reads the history through the daemon.

## agent 0.469.0 · agent-core 0.399.0 — 27.12.2026 — PR #1227

### New features
- [agent] [agent-core] An investigator with `security_only = true` is only ever a security checker: never a reviewer, an investigator of a question, a member or coordinator of a team, or a stand-in; `agent run` refuses it.

### Configuration
- [agent-core] new: `[investigators.NAME] security_only` (default `false`) — `true` keeps the investigator for the security check before a merge alone; it does not count toward `[review] min_first_full_reviews`, must not be in `[replacement] agents`, and must be named by `[security] agents` when that list is not empty.

## agent 0.468.0 · agent-core 0.398.0 · agent-runtime 0.310.0 — 27.12.2026 — PR #1222

### New features
- [agent] [agent-core] [agent-runtime] A supervisor's model runs in the full sandbox with the team-agents skills, your documents and its own notes and decision log.

### Enhancements
- [agent] [agent-runtime] `agent supervise --cgroup-base DIR` selects the cgroup v2 base of its model runs; a base without `cgroup.controllers` is refused.

### Configuration
- [agent] [agent-runtime] changed: `[limits] run_memory_max_mib`, `[limits] run_cpu_percent` and `[limits] run_tasks_max` (default `0`) — they now also bound each supervisor model run, and `agent supervise` refuses to start when its cgroup base or tree cannot be set up.

## agent 0.467.0 · agent-core 0.397.0 · agent-runtime 0.309.0 — 27.12.2026 — PR #1214

### New features
- [agent] [agent-core] [agent-runtime] A supervisor reports to you with notifications of its own (From: supervisor NAME), limited to 30 an hour per supervisor.

## agent 0.466.0 · agent-core 0.396.0 — 27.12.2026 — PR #1210

### New features
- [agent] `agent supervise --name NAME --hostctl FILE` runs a configured supervisor: it wakes on questions, merged rounds, notification files, a silent daemon and every hour, and tells the human once when its hourly limit holds the queue back.

### Configuration
- [agent-core] new: `[supervisors.NAME] stall_minutes` (default `30`), `runs_per_hour` (default `6`) and `run_minutes` (default `20`), each at least 1 — when a supervisor is woken about an idle round, how many runs an hour it may make and how long one may last.

## agent 0.465.0 — 27.12.2026 — PR #1215

### Enhancements
- [agent] A team whose pull requests were squash-merged is seen as merged: removing it bundles nothing and refuses nothing for work that is already in the base.

## agent-runtime 0.308.0 — 27.12.2026 — PR #1212

### Bug fixes
- [agent-runtime] The runs of a security checker are kept in the history. Before, the history refused each one and `agent status` counted it as lost (`history: written; 166 records lost`), so `agent debug` and the dashboard could not show what a security checker did.

## agent 0.464.0 · agent-core 0.395.0 · agent-runtime 0.307.0 — 27.12.2026 — PR #1209

### Enhancements
- [agent] [agent-core] [agent-runtime] Delivery and publication recognize work squash-merged through a recorded pull request of the same team, while keeping later commits open.

## agent 0.463.0 · agent-core 0.394.0 — 26.12.2026 — PR #1202

### Enhancements
- [agent] [agent-core] The harness retains the final pull-request head and reported merge commit on completed items and rounds, including intermediate split parts and pull requests merged outside the harness.

## agent 0.462.0 · agent-core 0.393.0 — 26.12.2026 — PR #1177

### New features
- [agent] [agent-core] `agent hostctl rebuild` builds the image from `origin/main` of the pinned origin, tags it `latest` (the old one `previous`), restarts the daemon safely and removes old images.

## agent 0.461.0 · agent-core 0.392.0 — 26.12.2026 — PR #1204

### New features
- [agent] [agent-core] `agent unhold <agent|account>` lifts the hold a provider put on an agent, or on every agent of an account, once you raised its limit: the agents take new runs at once instead of waiting for the reset the provider named (`agent unhold openrouter-key`).

## agent 0.460.0 · agent-core 0.391.0 — 26.12.2026 — PR #1200

### Configuration
- [agent] [agent-core] new: merge_method in [repos.NAME] or [repo] of rules/<repo>.toml (default "merge") — "squash" makes the harness squash-merge a team's pull requests, titled "<PR title> (#N)"; read when a team is created.

## agent 0.459.0 · agent-core 0.390.0 — 26.12.2026 — PR #1190

### Bug fixes
- [agent] [agent-core] In a sandboxed run the commit guard again refuses a commit over the files of a step given to a worker; before, it could not read the bus and let every such commit through with a warning.

## agent 0.458.0 · agent-core 0.389.0 · agent-runtime 0.306.0 — 26.12.2026 — PR #1197

### New features
- [agent] [agent-core] [agent-runtime] Under the strict level a split investigation on Codex is told which programs it may run, and `agent status` shows its run as `strict: reader` (or `strict: not reader (<cli>)`).

## agent-core 0.388.0 · agent-runtime 0.305.0 — 26.12.2026 — PR #1195

### Bug fixes
- [agent-core] [agent-runtime] A sandboxed run can run tests that start a daemon: its temporary directory is short enough for the daemon's sockets.

## agent 0.457.0 · agent-core 0.387.0 · agent-runtime 0.304.0 — 26.12.2026 — PR #1193

### New features
- [agent] [agent-core] [agent-runtime] With `[security] level = "strict"`, a split investigation on Codex can run only the programs you allow through execve/execveat, with a read-only worktree. Allowed programs can still load readable code, including files the run writes.

### Configuration
- [agent] [agent-core] [agent-runtime] changed: `[security] level` (default `"normal"`) — `"strict"` now selects the reader filesystem profile for Codex split investigations; other runs keep their usual rules.
- [agent] [agent-core] [agent-runtime] changed: `[security] reader_programs` (default `["sh", "cat", "head", "tail", "grep", "rg", "ls", "wc", "cut", "sort", "uniq", "nl", "tr", "diff", "find", "sed", "od", "date", "git"]`) — supplies the reader's execve/execveat allowlist alongside Codex helpers and required loaders.

## agent-runtime 0.303.0 — 26.12.2026 — PR #1194

### Bug fixes
- [agent-runtime] A run checked by `agent gate` has room for a test daemon's socket: the gate's checkout under `/tmp` has a shorter name (`/tmp/vXXXXXX` instead of `/tmp/agent-verify-XXXXXX`).

## agent-core 0.386.0 · agent-runtime 0.302.0 — 26.12.2026 — PR #1189

### Enhancements
- [agent-core] [agent-runtime] Internal version-2 sandbox rules can grant creation and writing without granting execution or removal rights; file contents can still be overwritten or truncated.

## agent 0.456.0 · agent-core 0.385.0 · agent-runtime 0.301.0 — 26.12.2026 — PR #1188

### Bug fixes
- [agent] [agent-core] [agent-runtime] A member that sleeps while its own gate runs is no longer reported stuck: nobody is woken and the human is not told the team sleeps.

## agent-core 0.384.0 · agent-runtime 0.300.0 — 26.12.2026 — PR #1186

### Enhancements
- [agent-core] [agent-runtime] Version 2 sandbox rules can limit a process and its children to an explicit list of program files; older rules retain their existing permissions.

## agent 0.455.0 — 26.12.2026 — PR #1185

### Bug fixes
- [agent] When a review used up the fix passes, the lead is now woken to ask you even when its last run started in the same second as the review; before, the harness took that run for one that had seen the review, told you directly and never woke the lead.

## agent 0.454.0 · agent-core 0.383.0 — 25.12.2026 — PR #1176

### Enhancements
- [agent] `agent status` and `agent status --running` show `security: strict` when strict security is configured.

### Configuration
- [agent-core] new: `[security] level` (default `"normal"`; `"strict"` turns on the security level's policies, needs `[sandbox] mode = "full"`) and `[security] reader_programs` (the programs coordinators and investigators may run under `strict`).

## agent 0.453.0 · agent-core 0.382.0 · agent-runtime 0.299.0 — 25.12.2026 — PR #1162

### Configuration
- [agent] [agent-core] new: `[repo.stages]` check key `token` — an after-merge or closing check gets the named secret as `AGENT_STAGE_TOKEN`.
- [agent-core] [agent-runtime] new: `[stage_tokens]` table of `secrets.toml` — named tokens for stage checks.

## agent 0.452.0 · agent-core 0.381.0 — 25.12.2026 — PR #1159

### New features
- [agent] [agent-core] Supervisors with `checks = "test_changes"` may answer checks questions about changed tests only. Each accepted allowance names its supervisor in `agent status` and notifies the human.

### Configuration
- [agent] [agent-core] changed: `[supervisors.NAME] checks` (default `"none"`) — `"test_changes"` now permits answers to checks questions containing changed tests only; each allowance notifies the human.

## agent 0.451.0 · agent-core 0.380.0 — 25.12.2026 — PR #1148

### New features
- [agent] [agent-core] `agent hostctl restart` restarts the daemon once nothing would be cut (or at once when it does not answer), at most `restarts_per_hour` times an hour, and tells you.

## agent 0.450.0 · agent-core 0.379.0 · agent-runtime 0.298.0 — 25.12.2026 — PR #1150

### Configuration
- [agent] [agent-core] [agent-runtime] new: `[repo.stages]` check key `needs` (resource names) — the check takes those shared devices before it runs and frees them after.

## agent 0.449.0 · agent-core 0.378.0 — 25.12.2026 — PR #1158

### Enhancements
- [agent] [agent-core] A security check's verdict is now posted on the pull request as a comment of its own, `### 🛡️ Security review by <checker>` with `SECURITY PASS`, `SECURITY BLOCK` or `SECURITY: ASK HUMAN` and the checker's report, and its findings are listed as `security T13` rather than `T13`: a security review is no longer mistaken for one of the reviews.

## agent 0.448.0 · agent-core 0.377.0 · agent-runtime 0.297.0 — 25.12.2026 — PR #1144

### Configuration
- [agent] [agent-core] [agent-runtime] new: `[repo.stages]` check keys `observe_minutes` (1–1440) and `every_minutes` (default 5, 1–60) — an after-merge or closing check runs again until it passes or the time is up.

## agent 0.447.0 — 25.12.2026 — PR #1156

### Enhancements
- [agent] Workers are told that the working directory a request names is the requester's, to read only: their changes and commits go to their own worktree. Before, some workers wrote there, were refused by the sandbox and handed back a plan instead of a commit.

## agent 0.446.0 · agent-core 0.376.0 — 25.12.2026 — PR #1143

### New features
- [agent] [agent-core] A supervisor cannot answer a security question or a checks question, so a protected file, a removed test or a marker stays the human's to allow. A supervisor's allowance of a changed test with `checks = "test_changes"` comes in a later release.

## agent 0.445.0 · agent-runtime 0.296.0 — 25.12.2026 — PR #1153

### Bug fixes
- [agent] [agent-runtime] An approved pull request no longer waits forever when its holder left a finished cherry-pick or revert in its worktree: the harness clears it before merging the base into the branch, as it does before the next item, and `merge_base_updated` says so in `cleared`.

## agent 0.444.0 · agent-core 0.375.0 · agent-runtime 0.295.0 — 25.12.2026 — PR #1147

### New features
- [agent] [agent-core] `agent resource run <name> -- <command>` runs a command with a shared device, one task at a time, under the lock of the harness.

### Enhancements
- [agent] [agent-core] [agent-runtime] Record `resource_acquired`, `resource_released` (with `held_seconds`), and `resource_wait_refused` in daemon history (migration 098) and document them under `Shared devices` in `README.long.md`.

## agent 0.443.0 — 25.12.2026 — PR #1141

### New features
- [agent] `agent hostctl notify --config hostctl.toml --title T --text X` sends a notification through the host service; the owner's notify command gets the file with the title and the text. At most 30 an hour; a title of more than 120 characters or a text of more than 8192 bytes is refused.

## agent 0.442.0 · agent-core 0.374.0 · agent-runtime 0.294.0 — 25.12.2026 — PR #1139

### New features
- [agent] [agent-core] [agent-runtime] `agent resource run <name> -- <command>` runs a command with a shared device, one task at a time, under the lock of the harness.

## agent 0.441.0 · agent-core 0.373.0 · agent-runtime 0.293.0 — 25.12.2026 — PR #1133

### New features
- [agent] [agent-core] [agent-runtime] A stage check can be done by a pool worker with a checklist (`kind = "agent"`): it answers PASS or FAIL, and a FAIL acts like a failed command check.

## agent 0.440.0 · agent-core 0.372.0 — 25.12.2026 — PR #1138

### New features
- [agent] [agent-core] A supervisor may send only the commands its `permissions` name; status, show and subscribe are always allowed, a gate never.

## agent 0.439.0 — 25.12.2026 — PR #1134

### New features
- [agent] `agent hostctl serve --config hostctl.toml` runs the host service on a private unix socket: it answers `status` requests with the daemon's report, serves one request at a time and refuses the next while one runs, and records every request in `hostctl.log` beside the socket.

## agent 0.438.0 · agent-core 0.371.0 · agent-runtime 0.292.0 — 24.12.2026 — PR #1135

### New features
- [agent] [agent-core] [agent-runtime] A configured supervisor gets a token of its own and talks to the daemon only through `supervisor.sock`, which refuses every other credential.

## agent-core 0.370.0 — 25.12.2026 — PR #1136

### Bug fixes
- [agent-core] Your answer to a checks question is no longer refused as written by the agent when the agent's run only read the questions file on a line such as `cat … 2>/dev/null; echo ---`: a `2>/dev/null` or `2>&1` right before a `;` or a `|` no longer counts as a write.

## agent 0.437.0 · agent-core 0.369.0 — 24.12.2026 — PR #1128

### New features
- [agent] [agent-core] `agent status` lists each shared device with its holder and the callers waiting for it.
- [agent] `agent status --devices` prints only the shared devices, one line each; with `--json` it prints `{"resources": [...]}`.

## agent-runtime 0.291.0 — 24.12.2026 — PR #1130

### New features
- [agent-runtime] The runtime can store supervisor tokens on disk in one private directory per supervisor under `AGENTS_HOME/supervisors/`, with each token file replaced atomically and the directory of a supervisor no longer configured removed.

## agent 0.436.0 — 24.12.2026 — PR #1131

### New features
- [agent] `agent hostctl status --config hostctl.toml` asks the daemon of the home the file names for its versions and for what a restart would cut now; it exits `1` when the daemon does not answer. It changes nothing and needs no service.

## agent-core 0.368.0 — 24.12.2026 — PR #1127

### Enhancements
- [agent-core] Groundwork for `agent hostctl` (not a command yet): its configuration `hostctl.toml` is read strictly, and its requests, notification bounds and hourly limit are defined. Nothing you run changes.

## agent-core 0.367.0 — 24.12.2026 — PR #1129

### Bug fixes
- [agent-core] A run is no longer sent back for its plan because the worker steps the harness wrote into it from the task file have no `For:` line; only the agent's own steps need one.

## agent 0.435.0 · agent-core 0.366.0 — 24.12.2026 — PR #1119

### Enhancements
- [agent] [agent-core] `agent status <task>` says who answered each question and who allowed each change the checks found, when it was not you.

## agent-core 0.365.0 — 24.12.2026 — PR #1122

### Enhancements
- [agent-core] The harness can read a worker's PASS or FAIL verdict on a stage checklist (used by agent checks).

## agent 0.434.0 · agent-core 0.364.0 — 24.12.2026 — PR #1110

### New features
- [agent] [agent-core] `agent restart-check` lists what a restart of the daemon would cut now — runs, pool workers, gates and merges the harness owes — and exits 0 when nothing.

## agent 0.433.0 · agent-core 0.363.0 · agent-runtime 0.290.0 — 24.12.2026 — PR #1114

### Configuration
- [agent] [agent-core] [agent-runtime] new: `[resources.NAME]` in a rules file — devices (paths), hold_minutes (default 30, 1–240), wait_minutes (default 60, 1–1440): a device only the harness reaches; used by agent resource run with a later version.

## agent-core 0.362.0 — 24.12.2026 — PR #1109

### Configuration
- [agent-core] new: `[supervisors.NAME]` (default none) — a supervisor: the keys of an investigator plus `permissions` (default `[]`, read only) and `checks` (`"none"` or `"test_changes"`, default `"none"`); requires `[control] require_token = true` and `[sandbox] mode = "full"`.

## agent 0.432.0 · agent-core 0.361.0 · agent-runtime 0.289.0 — 24.12.2026 — PR #1112

### Configuration
- [agent] [agent-core] [agent-runtime] new: `[repo.stages]` check keys `kind` (`"command"`, default, or `"agent"`) and `checklist` (a file of `rules/<repo>/`) — an agent check is read and validated; it runs with a later version.

## agent 0.431.0 · agent-core 0.360.0 — 24.12.2026 — PR #1111

### Enhancements
- [agent] [agent-core] The history records who answered a question or controlled a task: the human, a supervisor or a run.

## agent 0.430.0 · agent-core 0.359.0 — 24.12.2026 — PR #1116

### Bug fixes
- [agent] [agent-core] A run sent back because its plan lost a step is now told each lost step's title as well as its number, so the agent can put the step back instead of stopping to ask you for it.

## agent 0.429.0 — 24.12.2026 — PR #1107

### Bug fixes
- [agent] A restart right after a team finished no longer marks that team's lead as failed with a false "failed while it ran" notice when the daemon runs the missing after-merge checks.

## agent 0.428.0 · agent-core 0.358.0 — 24.12.2026 — PR #1104

### New features
- [agent] [agent-core] A failed `after_pr_merged` check can now ask you (`on_fail = "ask_human"`) or start a follow-up team (`on_fail = "follow_up_task"`); in the questions about a failed check, `c <text>` starts a follow-up team whose task is your text.

## agent 0.427.0 · agent-core 0.357.0 · agent-runtime 0.288.0 — 24.12.2026 — PR #1103

### New features
- [agent] [agent-core] [agent-runtime] A failed `after_pr_merged` check can now ask you (`on_fail = "ask_human"`): the lead's questions offer `a)` to run the failed checks again and `b)` to do nothing. Until `c <text>` is added, `follow_up_task` acts as `notify`.

## agent 0.426.0 · agent-core 0.356.0 — 23.12.2026 — PR #1099

### New features
- [agent] [agent-core] In the question about a failed `before_task_closes` check, answering `c <text>` starts a follow-up team whose task is your text; the source team closes as accepted by that follow-up.

## agent-core 0.355.0 — 23.12.2026 — PR #1101

### Bug fixes
- [agent-core] An answer you save in a questions file right after a team asked is no longer refused as written by the team: the run's own draft of the questions in `tasks/` no longer counts as a write of your answer file in `records/`.

## agent 0.425.0 · agent-core 0.354.0 — 23.12.2026 — PR #1095

### New features
- [agent] [agent-core] A failed `before_task_closes` check with `on_fail = "follow_up_task"` starts a new team in the same repository with the same agents, whose task list is the file named by `follow_up` with the check's output quoted; the accepting team is then done.
- [agent] [agent-core] A follow-up team starts from the base commit whose checks failed, not from the stale base branch of the checkout.
- [agent] [agent-core] A failed closing check on a follow-up team asks you instead of starting another follow-up, and a follow-up that cannot be started asks you with the reason.

## agent 0.424.0 · agent-core 0.353.0 — 23.12.2026 — PR #1094

### Enhancements
- [agent] [agent-core] `agent status` shows an accepting team with its checks, and under each round the last result of every stage check, for example `stages: before_pr_merged build-pdf passed at 1a2b3c4`

## agent 0.423.0 · agent-core 0.352.0 — 23.12.2026 — PR #1093

### New features
- [agent] [agent-core] A task file may end with an `## Acceptance` section of lines `- <name>: <command>`: they are checks of that team before it is done, run after those of the rules file; `[repo.stages] task_checks = false` refuses them.

## agent 0.422.0 · agent-core 0.351.0 · agent-runtime 0.287.0 — 22.12.2026 — PR #1092

### New features
- [agent] [agent-core] [agent-runtime] A failed `before_task_closes` check with `on_fail = "ask_human"` (the default) asks you in the lead's questions file: answer `a` to run the failed checks again, `b` to accept the team as done.

## agent 0.421.0 · agent-core 0.350.0 — 22.12.2026 — PR #1088

### New features
- [agent] [agent-core] A `before_task_starts` check with `wait = true` does not refuse `agent run`: the team is created and waits, its check runs again every `retry_minutes`, and the work starts when it passes; `agent status` shows what the team waits for.

## agent 0.420.0 · agent-core 0.349.0 — 22.12.2026 — PR #1090

### New features
- [agent] [agent-core] `agent accept <team>` closes a team that is accepting as done, as if its checks had passed; the history records that you accepted it.

## agent 0.419.0 · agent-core 0.348.0 — 22.12.2026 — PR #1087

### New features
- [agent] [agent-core] When every item of a team is merged and its repository has `[repo.stages] before_task_closes` checks, the team is accepting instead of done: the checks run on the base branch, and the team is done only when they pass; a failed check is told to you and runs again when the base branch moves.

## agent 0.418.0 — 22.12.2026 — PR #1086

### New features
- [agent] The checks of `[repo.stages] before_task_starts` run when you start a task with `agent run`, on the tip of the base branch; a failed check refuses the run with its name and the last lines of its output, and nothing is created.

## agent 0.417.0 — 22.12.2026 — PR #1085

### Enhancements
- [agent] A stage check that failed can be run again at the same commit; its new result replaces the old one (used by the task stages to come).

## agent-core 0.347.0 · agent-runtime 0.286.0 — 22.12.2026 — PR #1084

### Configuration
- [agent-core] [agent-runtime] new: `[repo.stages] before_task_starts` and `before_task_closes` (lists of checks, default empty), the check keys `wait` (default `false`), `on_fail` (`notify`, `ask_human` or `follow_up_task`) and `follow_up` (a file of `rules/<repo>/`), and `[repo.stages] retry_minutes` (default `10`) and `task_checks` (default `true`), in the rules file only; the daemon reads them and does not act on them yet.

## agent 0.416.0 — 22.12.2026 — PR #1080

### New features
- [agent] The checks of `[repo.stages] before_pr_merged` run right before the harness merges a pull request, on the commit that will be merged (in a per-item team the base merged into the branch); a failed check stops the merge and sends the round to a fix pass.

## agent 0.415.0 · agent-core 0.346.0 · agent-runtime 0.285.0 — 22.12.2026 — PR #1078

### New features
- [agent] [agent-core] [agent-runtime] When a failed `[repo.stages] after_pr_published` check holds an approved pull request at the fix-pass limit, the lead's questions file asks you whether to merge it: answer `a` to allow the merge, `b` to refuse it. A refusal sends the items back to fix with the check's output and renews the fix-pass limit once.

## agent 0.414.0 · agent-core 0.345.0 — 21.12.2026 — PR #1077

### New features
- [agent] [agent-core] The checks of `[repo.stages] after_pr_published` run on each tip pushed to a pull request, while it is reviewed; the merge waits for them at the approved tip, and a failed check sends the round to a fix pass with the check's output as its finding.

## agent 0.413.0 · agent-core 0.344.0 · agent-runtime 0.284.0 — 21.12.2026 — PR #1076

### Enhancements
- [agent] [agent-core] [agent-runtime] Every check of a stage logs `stage_check_finished` with its stage, name, commit, outcome and log file, so `agent log` and the history show it.

## agent 0.412.0 · agent-core 0.343.0 — 21.12.2026 — PR #1075

### New features
- [agent] [agent-core] The checks of `[repo.stages] after_pr_merged` run on the merge commit right after the harness merges a pull request, sandboxed like the gate; a failed check is told to the human in a notification and nothing is undone.

## agent 0.411.0 — 21.12.2026 — PR #1073

### Enhancements
- [agent] Stage checks run through the gate service's own lane, each in one detached verification checkout with the gate's sandbox, per-check timeouts and stage logs; finished checks are saved to `records/<task>/stages.json` so a check with a recorded result is skipped at the same commit.

## agent 0.410.0 · agent-core 0.342.0 · agent-runtime 0.283.0 — 21.12.2026 — PR #1070

### New features
- [agent] [agent-core] [agent-runtime] The checks of `[repo.stages] before_pr_published` run inside every gate, after the repository's gate command passed and in the same checkout; the first failed check fails the gate, and `agent gate` names it.

## agent-core 0.341.0 · agent-runtime 0.282.0 — 21.12.2026 — PR #1071

### Enhancements
- [agent-core] [agent-runtime] Stage check results of the lifecycle stages are recorded atomically in `records/<task>/stages.json`.

## agent-core 0.340.0 — 21.12.2026 — PR #1066

### New features
- [agent-core] A repository's rules file can list checks for four stages of a pull request, `[repo.stages] before_pr_published`, `after_pr_published`, `before_pr_merged` and `after_pr_merged`: each check is a command with a name and a timeout, judged by its exit code. This version only reads and checks them; they run from the next versions.

## agent 0.409.0 · agent-runtime 0.281.0 — 21.12.2026 — PR #1067

### Enhancements
- [agent] [agent-runtime] A member or worker stopped because it has no round of its own yet (its item waits for another to be merged) no longer calls you: the notice is still written to the notifications directory, but the notification command is not run for it. A stop that names the rounds a run was to work for still calls you.

## agent 0.408.0 — 21.12.2026 — PR #1064

### Bug fixes
- [agent] A finished team is removed also when no worktree of its repository is left (its repository's last team finished): the daemon reaches the repository through the checkout it saved; before, the idle scan refused with "no worktree survives to reach its local branches" and the team stayed.

## agent 0.407.0 · agent-runtime 0.280.0 — 20.12.2026 — PR #1047

### Enhancements
- [agent] [agent-runtime] A repository's `[plan]`, `[split]`, `[workers]` (all keys but `judge_last` and `poor_percent`), `[replacement]` (all keys but `agents`, `limit_retries` and `limit_wait_minutes`), `[commit_reminder]`, `[serena]` and `[investigations]` keys are read from its `rules/<repo>.toml` for the decisions of that repository: the checklist wait, the pool wait and the workers' run bound and tries, the automatic worker steps and the gate triage, the replacement policy and the plan bounces and check bounds, the split proposal policy, the reminders of a run and the answer deadline of its investigations, and the hand-over advisory of `agent run`. Keys that name an agent or judge the one shared pool stay machine-wide, as the reference documents.

## agentbus — 20.12.2026 — PR #1057

### Bug fixes
- [agentbus] The bus reads and writes task files also inside a sandboxed run, where the filesystem root itself cannot be opened; before, every task file read failed there and tests that start the bus failed in agent runs.

## agent 0.406.0 · agent-core 0.339.0 — 20.12.2026 — PR #1055

### Bug fixes
- [agent] [agent-core] When the harness approves a split by itself, the coordinator, and the member of the item when it asked for the split, are told at once which parts the item has and that part a is the work of the open round; before, nobody was told and the team slept or guessed.

## agent 0.405.0 — 20.12.2026 — PR #1054

### Bug fixes
- [agent] An answer that accepts "findings 2 and 3" (or "findings 2, 3", "findings 2-3") now accepts each of them; before, only "finding N" or "#N" named a finding and the lead's ACCEPTED answer was refused.

## agent 0.404.0 · agent-core 0.338.0 · agent-runtime 0.279.0 — 20.12.2026 — PR #1046

### New features
- [agent] [agent-core] [agent-runtime] A repository's rules can set `size_exclude` in `[repo]` (or `[repos.<repo>]` in `agents.toml`) to choose the path patterns left out of the pull request size count shown in the description, in addition to `[checks] test_paths`.

### Configuration
- [agent] [agent-core] [agent-runtime] new: `[repos.<repo>] size_exclude` (also `[repo] size_exclude` in `rules/<repo>.toml`; default `["*Cargo.lock", "*.snap", "**/tests/", "tests.rs", "**/benches/"]`) — path patterns left out of the pull request size count, in addition to `[repos.<repo>.checks] test_paths`.

## agent 0.403.0 · agent-core 0.337.0 · agent-runtime 0.278.0 — 20.12.2026 — PR #1049

### New features
- [agent] [agent-core] [agent-runtime] A repository can choose the directories of a worktree that the cleanup removes in `[repo] build_dirs` of `rules/<repo>.toml` (or `[repos.<repo>]` in `agents.toml`): each a relative path with no `..`; the default keeps `["target"]`, and `[]` removes nothing.

### Configuration
- [agent-core] new: `[repo] build_dirs` (also `[repos.<repo>]` in `agents.toml`; default `["target"]`) — relative directories of a worktree that the round-close and low-disk cleanup removes; each a relative path with no `.` or `..` segment; `[]` removes nothing.

## agent 0.402.0 · agent-core 0.336.0 · agent-runtime 0.277.0 — 20.12.2026 — PR #1048

### New features
- [agent] [agent-core] [agent-runtime] A repository can name its developer and reviewer rules texts in `[repo.prompts]` of `rules/<repo>.toml`: `developer_rules` and `reviewer_rules` are file names under `rules/<repo>/`, passed to the developer roles (investigators and the security checker included) and reviewers verbatim without template rendering; absent keys keep the built-in texts.
- [agent] [agent-runtime] The daemon copies the named rules texts into `run-config/rules/<repo>/` at its start and refuses to start when a named file is missing or not UTF-8.

### Configuration
- [agent-core] new: `[repo.prompts] developer_rules` (also `[repos.<repo>.prompts]` in `agents.toml`; default: built-in developer rules) — bare file name under `rules/<repo>/` whose text replaces the developer rules for the repository's developer roles, investigators and security checker.
- [agent-core] new: `[repo.prompts] reviewer_rules` (also `[repos.<repo>.prompts]` in `agents.toml`; default: built-in review rules) — bare file name under `rules/<repo>/` whose text replaces the review rules for the repository's reviewers.

## agent 0.401.0 — 20.12.2026 — PR #1045

### New features
- [agent] Review, merge, publication, findings and security decisions of a team use the effective configuration of its repository from `rules/<repo>.toml`: the keys of `[review]`, `[merge]`, `[publish]`, `[findings]` and the project keys of `[security]` (`check`, `paths` and `document`) can differ per repository; `[security] agents` stays machine-wide and a repository without a rules file keeps the settings in `agents.toml`.

## agent 0.400.0 · agent-runtime 0.276.0 · agent-web 0.153.0 — 20.12.2026 — PR #1044

### New features
- [agent] [agent-runtime] [agent-web] Repository rules files in `AGENTS_HOME/rules/<repo>.toml` now drive the `[limits]` project keys, `[restart] session` and `[session] max_context` for that repository's teams, tasks and runs: round limits, lead shifts, idle teams and runs, wake-ups, share answer periods, turn-limit resumes, restarts, session bounds, `max_turns` and the dashboard and `agent status` lead-shift display; machine-wide limits stay global.

## agent 0.399.0 · agent-core 0.335.0 · agent-runtime 0.275.0 · agent-web 0.152.0 — 20.12.2026 — PR #1041

### New features
- [agent] [agent-core] [agent-runtime] [agent-web] Repository rules files in `AGENTS_HOME/rules/<repo>.toml` are now read at the daemon's start, validated strictly and laid over `agents.toml` per repository; the daemon copies them to `run-config/rules/` for in-run checks, `_delegation-check` uses the repository's `[plan] check_refuse`, `agent debug` copies the rules files into its bundle, and the `[repo]` keys take effect through the global configuration. The other project keys are accepted but not used by daemon decisions yet.

## agent-core 0.334.0 — 20.12.2026 — PR #1040

### New features
- [agent-core] The configuration parser validates a repository's rules file (`AGENTS_HOME/rules/<repo>.toml`) and lays it over `agents.toml` key by key, keeping one effective configuration per repository; the daemon does not read `rules/` at runtime yet.

### Configuration
- [agent-core] changed: in the effective configuration, `[repos.NAME] base_branch` and `gate` may come from either `agents.toml` or `[repo]` of `rules/<repo>.toml`; a key set in both files is refused, and a key set in neither is refused as before (the daemon does not read `rules/` yet).

## agent 0.398.0 · agent-core 0.333.0 — 20.12.2026 — PR #1036

### New features
- [agent] [agent-core] A security check that blocks a pull request sends it back to its team as a fix pass with the checker's findings; one that asks you sends a question, and the merge waits for your answer. A refused answer sends the pull request back to its team too.
- [agent] A checker run that fails is replaced by another agent; a report the checker cannot make readable is asked for once more before you are asked.
- [agent] [agent-core] With this version the security check is complete, so `[security] check = "always"` or `"paths"` may be turned on; put the threat document at `[security] document` first. The advice of 0.397.0 to keep it `"off"` no longer applies.

## agent 0.397.0 · agent-core 0.332.0 · agent-runtime 0.274.0 — 19.12.2026 — PR #1032

### New features
- [agent] [agent-core] [agent-runtime] **Action:** keep `[security] check = "off"` until the version that sends a blocked pull request back to its team with its findings is delivered. Until then, a security check that blocks a pull request holds its merge and tells you; one that has doubts, or a threat document that is missing, asks you in a question file, and the merge waits for your answer.

## agent 0.396.0 · agent-core 0.331.0 · agent-runtime 0.273.0 — 19.12.2026 — PR #1030

### New features
- [agent] [agent-core] `agent status` shows a round's security check: running, passed, blocked, waiting for you, or waiting for a free checker.
- [agent] [agent-core] [agent-runtime] With `[security] check = "paths"`, an approved pull request whose diff touches no path of `[security] paths` is not sent to a security checker: the log says so with `security_check_skipped`.

### Configuration
- [agent] [agent-core] changed: `[security] check = "paths"` (default `"off"`) — an approved pull request is checked only when its diff touches a path of `[security] paths`; before, `"paths"` checked every approved pull request.

## agent 0.395.0 · agent-core 0.330.0 · agent-runtime 0.272.0 — 19.12.2026 — PR #1028

### New features
- [agent] [agent-core] [agent-runtime] With `[security] check = "always"`, the daemon starts an investigator from outside the team on an approved pull request to check it for security, and a check cut by a restart starts again. This version does not act on the checker's verdict yet, so keep `check` at its default `"off"`.

## agent 0.394.0 · agent-core 0.329.0 · agent-runtime 0.271.0 · agent-web 0.151.0 — 19.12.2026 — PR #1025

### New features
- [agent-core] An item's progress keeps the security check of the item's reviewed tip: the checker's task and agent and the state of the check (`running`, `passed`, `skipped`, `blocked`, `asking_human` with its question for the human, `allowed`, `refused`); reopening a review or starting a fix pass clears the check.
- [agent] [agent-core] [agent-runtime] [agent-web] The security checker has a role of its own, `security`: its task is not one of the round's reviews and its verdict is not one of the approvals. An older `state.json` has no recorded check and loads as "no check"; with the default `[security] check = "off"` nothing is asked and approved items merge as before.

## agent 0.393.0 · agent-core 0.328.0 — 19.12.2026 — PR #1019

### Bug fixes
- [agent] [agent-core] Stopping a member after its last step in a one-PR-per-item team, or with a sandboxed lead, no longer hands its work to a lead that cannot use it; the task is stopped and the item waits for the human.

## agent 0.392.0 — 19.12.2026 — PR #1017

### Bug fixes
- [agent] Removing a team, by `agent remove` or as idle, also deletes the task directories of the pool workers that worked for it; before, they stayed in `tasks/` for good.

## agent-core 0.327.0 — 19.12.2026 — PR #1020

### Enhancements
- [agent-core] The harness reads a security checker's answer in a fixed form — `SECURITY VERDICT: PASS`, `ASK HUMAN` or `BLOCK`, each finding as `FINDING S<n> [T<n>] <file>:<line>` — and has the texts of the security check's request, correction and question; no run is asked for a security check by this version.

## agent-core 0.326.0 — 19.12.2026 — PR #1021

### Configuration
- [agent-core] new: `[security] check` (default `"off"`) — `"always"` or `"paths"` asks one investigator to check an approved pull request for security before the merge.
- [agent-core] new: `[security] paths` (default: the sandbox, container, control-socket, GitHub, secrets, git-boundary, judges, bus, prompts and build-time paths) — with `check = "paths"`, only a pull request touching one of them is checked.
- [agent-core] new: `[security] agents` (default empty: any free investigator) — the agents that may do the security check.
- [agent-core] new: `[security] document` (default `security/security-threats.md` under AGENTS_HOME) — the threat document the security checker reads.

## agent 0.391.0 — 19.12.2026 — PR #1016

### Bug fixes
- [agent] A team whose round waits for a gate the harness runs itself is no longer taken for asleep: its lead is not woken and the human is not told that nothing happens.

## agent 0.390.0 · agent-core 0.325.0 — 19.12.2026 — PR #1010

### Bug fixes
- [agent] [agent-core] When a task moves on to its next item, the worker requests of the earlier item no longer keep the new item's steps of the same number from the workers: before, a finished request for step 1.1 of item 1.2 meant step 1.1 of item 1.3 was never given to a worker and the holder waited for it.

## agent 0.389.0 · agent-core 0.324.0 · agent-runtime 0.270.0 — 19.12.2026 — PR #1008

### Enhancements
- [agent] [agent-core] [agent-runtime] A run killed for going over its memory limit, or stopped by its process limit, now says so in its task's notice, `agent status` and the log, instead of a bare signal.

## agent 0.388.0 · agent-core 0.323.0 · agent-runtime 0.269.0 — 19.12.2026 — PR #1005

### New features
- [agent] [agent-core] [agent-runtime] Each agent's run can be given its own memory, CPU and process limits in a cgroup of its own, so one runaway run cannot slow or kill the others; it works in the Podman container and on the host.

### Configuration
- [agent-core] new: `[limits] run_memory_max_mib` (default `0`, no limit) — the most memory of one run, in MiB.
- [agent-core] new: `[limits] run_cpu_percent` (default `0`, no limit) — the most CPU of one run, `100` = one CPU.
- [agent-core] new: `[limits] run_tasks_max` (default `0`, no limit) — the most processes and threads of one run.

## agent 0.387.0 · agent-core 0.322.0 · agent-runtime 0.268.0 — 18.12.2026 — PR #1003

### Enhancements
- [agent] [agent-core] [agent-runtime] `agent sandbox-exec` takes `--cgroup <dir>`: it moves itself into that cgroup before it applies its rules and starts the program, and fails without starting it when it cannot.

## agent 0.386.0 — 18.12.2026 — PR #999

### Bug fixes
- [agent] `agent stop <task>` of a worker's task stops the worker's run and its request goes to another worker or back to its requester; before, the command answered that the task is a worker's task and did nothing.

## agent 0.385.0 · agent-core 0.321.0 · agent-runtime 0.267.0 — 18.12.2026 — PR #997

### Bug fixes
- [agent] [agent-core] [agent-runtime] A worker's run that lasts past `[workers] seconds` is stopped when it gets there and its request goes to another worker; before, the limit was only judged after the run ended, so a run that never ended was never stopped.

### Configuration
- [agent] [agent-core] [agent-runtime] changed: `[workers] seconds` (default `0`, no limit) — a worker's run that reaches the limit is stopped while it runs and counts as a wrong result; before, the limit was only judged after the run ended.

## agent-core 0.320.0 · agent-runtime 0.266.0 — 18.12.2026 — PR #996

### Bug fixes
- [agent-core] [agent-runtime] A run that repeats one failing call (the same edit, command or tool call failing 30 times in a row with nothing succeeding in between) is stopped like a hung run, instead of looping until the human kills it; a worker's request then goes to another worker.

### Configuration
- [agent-core] new: `[watchdog] loop_failures` (default `30`) — failed ends of one same call in a row, with no call succeeding in between, after which a run is stopped as hung; `0` turns the check off.

## agent 0.384.0 — 18.12.2026 — PR #995

### Bug fixes
- [agent] `agent swap` of a task paused for its account's limit to an agent of another, free account starts it at once; before, the task stayed paused until `agent unpause`.

## agent 0.383.0 — 18.12.2026 — PR #991

### Bug fixes
- [agent] A member or lead whose account is held or paused for longer than `[replacement] limit_wait_minutes` is handed over to a free agent of another account, as a refused one is, instead of waiting for days; reviewers were already replaced this way.

## agent 0.382.0 — 18.12.2026 — PR #990

### Bug fixes
- [agent] An answer that names a file or identifier containing "split" (like `split_execution.rs`), or a member's answer with the word, is no longer reported as a refused split approval.

## agent 0.381.0 — 18.12.2026 — PR #992

### Bug fixes
- [agent] Three texts say what happened: `agent status <task>` no longer prints `not told tokens`, `agent stop` or `agent pause` of a finished task no longer says `is done` twice, and the log of a task the human swapped no longer says its runs went bad.

## agent 0.380.0 — 18.12.2026 — PR #988

### Bug fixes
- [agent] `agent run` refuses a coordinator or member whose account is held or paused for longer than `[replacement] limit_wait_minutes`, and names the account and the end of its hold, so a team no longer starts with a member that cannot run for days.

## agentbus — 18.12.2026 — PR #987

### Bug fixes
- [agentbus] A lead that reads its messages with `read_messages` and a history is no longer woken a second time for each message it was already shown; a history too short to show an unread message still leaves it unread.

## agent 0.379.0 · agent-core 0.319.0 — 18.12.2026 — PR #985

### Bug fixes
- [agent] [agent-core] A finding fixed only in the pull request's description (for example a lint suppression or a test-first exception it must name) is accepted as FIXED without an empty commit; the verifiers check the new description.

## agent 0.378.0 · agent-core 0.318.0 — 18.12.2026 — PR #984

### Bug fixes
- [agent] [agent-core] Reviewers and verifiers are shown the human's answers to the questions the item's members asked in the round, so an explanation that rests on the human's approval is no longer rejected because the reviewer could not read it.

## agent 0.377.0 — 18.12.2026 — PR #982

### Bug fixes
- [agent] Removing an idle team no longer freezes the daemon for up to two minutes: `agent status` and the other teams' requests are answered while the team's files are deleted.

## agent 0.376.0 · agent-core 0.317.0 — 18.12.2026 — PR #977

### Bug fixes
- [agent] [agent-core] A member that sleeps while a pool worker does its step no longer makes the daemon wake the lead as if the whole team slept, and `agent status` says the round waits for the worker.

## agent 0.375.0 — 18.12.2026 — PR #976

### Bug fixes
- [agent] The daemon writes down when a look at the worktree of a task finished, and the test of the reminder to commit waits for that look instead of racing with it; before, it failed now and then.

## agent 0.374.0 · agent-core 0.316.0 · agent-runtime 0.265.0 — 18.12.2026 — PR #975

### Bug fixes
- [agent] [agent-core] [agent-runtime] A step check of a plan now waits in line for the machine's test lock like a gate does, and the wait does not count against its time; before, it lost the lock to every queued gate and after 10 minutes was judged failed, sending the round back to the lead.

## agent 0.373.0 · agent-core 0.315.0 · agent-runtime 0.264.0 — 18.12.2026 — PR #974

### Bug fixes
- [agent] [agent-core] [agent-runtime] A round that waits for nothing (no run going, nobody owes a step) is woken by the daemon after 5 minutes instead of standing still until the human steps in.

### Configuration
- [agent] [agent-core] new: `[watchdog] nothing_wake_minutes` (default `5`) — how long a round that waits for nothing stands before the daemon wakes a sleeping member of it (else its lead).

## agent 0.372.0 · agent-core 0.314.0 · agent-runtime 0.263.0 — 18.12.2026 — PR #970

### Bug fixes
- [agent] [agent-core] [agent-runtime] A check or gate checkout cut off by a daemon stop no longer stays in the agents' home for good (5–12 GB each): the daemon removes it at its next start, and a task's checkouts go when the task ends.

## agent-core 0.313.0 — 17.12.2026 — PR #968

### Bug fixes
- [agent-core] A checks answer saved right after a run read the questions file with `cat` (or with `2>&1`, `2>/dev/null`, `cd` on the same line) is taken; before, it was refused as the run's own answer and had to be saved again.

## agentbus — 17.12.2026 — PR #966

### Bug fixes
- [agentbus] A reservation freed in one team now wakes every task, in any team, that was refused it while it was held, with the message `rust-tests is free now`. Before, only the holder's own team heard of the release, and a member of another team slept until it was woken by hand.

## agent 0.371.0 · agent-core 0.312.0 · agent-runtime 0.262.0 — 17.12.2026 — PR #969

### Bug fixes
- [agent] [agent-core] [agent-runtime] Saving `agents.toml` with an editor no longer breaks the commit guard of running agents ("Permission denied"); runs now judge commits by the configuration the daemon runs with, which changes at the daemon's next start.

## agent 0.370.0 — 17.12.2026 — PR #967

### Bug fixes
- [agent] A plan with a line the harness cannot parse no longer switches the commit guard off: a commit that changes a frozen test is still refused, and the agent is told that only the steps of its commit were not judged. Before, every commit was made unjudged until the plan was fixed.

## agent 0.369.0 — 17.12.2026 — PR #964

### Bug fixes
- [agent] A member of a per-item team is told which file holds its item's part of the pull request description, in its run and in its fix pass. Before, only the coordinator was told, and the member's PR got no description of its own.

## agent 0.368.0 — 17.12.2026 — PR #962

### Bug fixes
- [agent] The daemon no longer stalls for many seconds every minute while it checks which teams are idle; `agent status` answers at once again.

## agent 0.367.0 — 17.12.2026 — PR #961

### Bug fixes
- [agent] A finished team whose members the harness stopped is removed when idle, like any other; before, only the human could remove it.

## agent-web 0.150.0 — 17.12.2026 — PR #960

### New features
- [agent-web] The dashboard's round page and team page show how much of a round's coding time workers did.

## agent 0.366.0 — 17.12.2026 — PR #957

### Bug fixes
- [agent] A team that sleeps on a new item gets its lead woken again before the human is told; before, wakes from an earlier item were counted.

## agent 0.365.0 · agent-core 0.311.0 · agent-runtime 0.261.0 — 17.12.2026 — PR #952

### New features
- [agent] [agent-core] [agent-runtime] `agent status` shows how much of an open round's coding time workers did, e.g. `, workers 6m of 48m (12%)`.

## agent-runtime 0.260.0 — 17.12.2026 — PR #951

### Bug fixes
- [agent-runtime] A run of a task whose branch is not on GitHub yet no longer logs a failed git fetch at its start.

## agent 0.364.0 — 17.12.2026 — PR #954

### Bug fixes
- [agent] A gate asked for with a plan that does not parse is refused at once, not after waiting minutes in the gate queue.

## agent 0.363.0 · agent-core 0.310.0 — 17.12.2026 — PR #955

### New features
- [agent] [agent-core] A plan step that changes only documentation files goes to a worker by itself, without "By: worker"; the files are set by the repository's worker_paths.

### Configuration
- [agent-core] new: `[repos.<name>.checks] worker_paths` (default `[]`, off) — path patterns of the files a worker may change alone; a plan step whose files all match is given to a worker even without "By: worker".

## agent-core 0.309.0 — 17.12.2026 — PR #949

### Bug fixes
- [agent-core] Agents are told to give a worker's RED step a check that passes on the RED commit (for example `cargo test -p <crate> --no-run`). Before, they named the new tests, which fail on that commit by design, so a correct result was refused and given to a second worker.

## agent 0.362.0 · agent-core 0.308.0 — 17.12.2026 — PR #947

### Bug fixes
- [agent] [agent-core] A member stopped for running outside a round takes another member's shares again; giving it a share starts it.

## agent 0.361.0 · agent-core 0.307.0 — 17.12.2026 — PR #945

### Bug fixes
- [agent] [agent-core] A member with no item no longer works for long at team start: its first run with no round is stopped after 5 minutes, and it is woken when a round of its own opens.

### Configuration
- [agent-core] new: `[limits] idle_run_minutes` (default `5`) — how long a member's or worker's first run may go on with no round of its own while the team has an open round; `0` gives no bound (the behaviour before).

## agent-runtime 0.259.0 — 17.12.2026 — PR #944

### Bug fixes
- [agent-runtime] A sandboxed run no longer loses the right to commit when another team's branch is deleted: the agent's branch directories are kept, so the run does not have to ask you.

## agent 0.360.0 · agent-core 0.306.0 · agent-runtime 0.258.0 — 17.12.2026 — PR #943

### Enhancements
- [agent] The pool serves last the workers whose recent results failed their checks or were corrected or discarded by their holders; they still get work when no other worker is free.
- [agent-core] The daemon can log when a pool worker is served last or restored to its normal turn.
- [agent-runtime] Existing histories retain their records when upgraded to store the pool worker judgement events.

## agent-core 0.305.0 · agent-runtime 0.257.0 — 17.12.2026 — PR #942

### New features
- [agent-runtime] Worker-request outcomes can now be read from history in write order, skipping incomplete records without changing the database.

### Configuration
- [agent-core] new: `[workers] judge_last` (default `10`) — how many of a worker's latest results the pool looks at to tell whether it works well; `0` turns the judgement off.
- [agent-core] new: `[workers] poor_percent` (default `50`, from `1` to `100`) — a worker with at least this share of bad results among those is served only when no other worker fits.

## agent 0.359.0 · agent-runtime 0.256.0 — 17.12.2026 — PR #941

### Enhancements
- [agent-runtime] The daemon pushes with its own `github_token` when it has one, so it no longer needs the user's `gh` login and the token can be a fine-grained one.
- [agent] Repository checks before a team starts and task Git operations use the daemon's configured GitHub credential.

## agent 0.358.0 · agent-core 0.304.0 · agent-runtime 0.255.0 — 17.12.2026 — PR #940

### New features
- [agent] [agent-core] [agent-runtime] Before a round goes to its review, a worker can check its diff against the repository's checklist and tell the lead what is missing, such as a config key without its docs.

### Configuration
- [agent-core] new: `[repos.<name>.checks] worker_checklist` (no default; absent = off) — a file of the repository with the checklist a worker runs on a round's diff before the review.
- [agent-core] new: `[workers] checklist_minutes` (default `15`) — how long publication waits for the checklist report before it goes on without it.

## agent 0.357.0 · agent-core 0.303.0 · agent-runtime 0.254.0 · agent-web 0.149.0 — 17.12.2026 — PR #937

### New features
- [agent-core] [agent-runtime] The agents' runs can be given read-only GitHub access, or none: they can no longer push or write on GitHub with the harness's token.
- [agent] Command checks use the same GitHub access policy as agent runs.
- [agent-runtime] Debug summaries show agent GitHub access and warn when agents inherit the daemon's token.
- [agent-web] Configuration status explains when read-only GitHub access is missing its token.

### Configuration
- [agent-core] new: `[github] agent_access` (default `"inherit"`) — `"read"` gives runs only `github_read_token` and no credentials of the user, `"none"` no GitHub token at all.
- [agent-core] new: `github_read_token` in secrets.toml — the read-only token runs get with `agent_access = "read"`.

## agent 0.356.0 · agent-core 0.302.0 — 17.12.2026 — PR #938

### Bug fixes
- [agent] [agent-core] The checks no longer ask again about a test file the human allowed when a fix pass only reworks the round's own lines in it: they ask again only when another line of main is taken out or a test is weakened.

## agent 0.355.0 · agent-core 0.301.0 · agent-runtime 0.253.0 — 17.12.2026 — PR #934

### New features
- [agent] [agent-core] [agent-runtime] A gate that fails after a member's run has ended can be read by a worker first: the worker reports the failing tests and checks, and the member is told to wait for that report instead of reading the whole log.

### Configuration
- [agent-core] new: `[workers] gate_triage` (default `false`) — when `true`, a worker reads the log of a failed gate that ended after its member's run and reports the failures to the member.

## agent 0.354.0 — 17.12.2026 — PR #935

### Bug fixes
- [agent] A questions file that is not in the questions form, written by a run that then ended `DONE` or `SLEEPING`, is
  no longer dropped silently: the agent is sent back to rewrite it in the form, instead of waiting for an answer nobody
  was asked for.

## agent 0.353.0 · agent-runtime 0.252.0 · agent-web 0.148.0 — 16.12.2026 — PR #932

### Enhancements
- [agent] [agent-runtime] [agent-web] The dashboard shows each worker task's step and rating, the pool workers free or serving on the main page, and a pool worker's tasks on its model page.

## No crate raised — 17.12.2026 — PR #931

### Enhancements
- [agent] Members, solo tasks and coordinators send a simple read-only question with one checkable answer ("is this
  used anywhere?", "which test pins this?") to a pool worker first, as a step of their plan, and ask an investigator
  only when the answer needs judgment.

## agent 0.352.0 · agent-core 0.300.0 · agent-runtime 0.251.0 — 16.12.2026 — PR #925

### Bug fixes
- [agent] [agent-core] [agent-runtime] [agentbus] Worker steps the harness gives out no longer wait 30 minutes and go back to the member when an earlier worker result is not rated: the harness rates the results of the steps it gave out itself.

## agent 0.351.0 · agent-web 0.147.0 — 16.12.2026 — PR #929

### Enhancements
- [agent] [agent-web] The dashboard shows the pool workers' tasks within their team, round and task pages; a worker task's page no longer answers 404.

## No crate raised — 16.12.2026 — PR #924

### Enhancements
- [agent] Members, solo tasks and coordinators now mark the simple steps of their plans `By: worker` and leave them to
  the pool workers first: tests from a description that names their cases, documentation and `changes/next.md` lines,
  renames and other mechanical edits. They rate each result of their own `delegate` requests at once; their next
  request waits until they do.

## agent 0.350.0 — 16.12.2026 — PR #927

### Bug fixes
- [agent] A member given an item again whose branch is still in its worktree now goes on on that branch with its commits; before, the item waited for ever on `a branch named … already exists`.

## agent 0.349.0 · agent-core 0.299.0 — 16.12.2026 — PR #921

### Bug fixes
- [agent] [agent-core] A fix pass after a review no longer asks you about the plan at its first send-back: once a run's plan was accepted at `DONE`, the next send-back starts a new count of `[plan] bounces`.

## agent-runtime 0.250.0 — 16.12.2026 — PR #922

### Bug fixes
- [agent-runtime] Codex runs are no longer failed a minute after start because the Codex CLI downloads OpenAI's curated plugins into its own cache; that cache is left to the CLI, while `config.toml` stays protected.

## agent-core 0.298.0 — 16.12.2026 — PR #920

### Bug fixes
- [agent-core] A fix response that also answers a finding that needs no answer now (resolved, accepted, or waiting for an opinion) is no longer refused as an unknown number: that line is ignored.

## agent 0.348.0 · agent-core 0.297.0 — 16.12.2026 — PR #919

### Bug fixes
- [agent] [agent-core] A plan sent back for a dropped task-file step now shows the step's seeded title to copy, so the agent no longer guesses it.

## agent 0.347.0 · agent-runtime 0.249.0 — 16.12.2026 — PR #913

### Bug fixes
- [agent] [agent-runtime] The checks of a plan's steps and of a worker's steps no longer build from nothing every time: each task keeps one build directory for its checks, so a `cargo test` check no longer runs out of `[plan] check_seconds` while it compiles.

## agent 0.346.0 · agent-runtime 0.248.0 — 16.12.2026 — PR #912

### Bug fixes
- [agent] [agent-runtime] A step check that runs out of `[plan] check_seconds` while its output shows only build lines (`Compiling ...`) no longer sends the run back: it is recorded as declared, "not judged: the build ran past 120 seconds; the gate judges the commit".

## agent 0.345.0 · agent-runtime 0.247.0 — 16.12.2026 — PR #909

### Bug fixes
- [agent] [agent-runtime] An approved item's merge gate no longer waits behind every other gate: the daemon runs the harness's own gates first, then the gates of members, coordinators and solo tasks, then those of reviewers and investigators, each in the order asked.

## agent-core 0.296.0 — 16.12.2026 — PR #910

### Bug fixes
- [agent-core] A lead's fix response written in Markdown is read: answers such as `- FINDING 3: FIXED. reason` or `- **FINDING 5 (BLOCKER): FIXED.**` used to be ignored, so the lead was refused three times and you were asked to decide on work that was right.

## agent 0.344.0 · agent-core 0.295.0 · agent-runtime 0.246.0 — 16.12.2026 — PR #904

### Enhancements
- [agent] [agent-core] [agent-runtime] A step of the daemon that takes longer than 10 seconds is now logged as `owner_busy` with the step's name (for example `step=pass` or `step=request command=status`), so a slow `agent status` shows its cause in `agent log` and `agent debug`.

## agent 0.343.0 — 16.12.2026 — PR #906

### Bug fixes
- [agent] `agent status` no longer times out while the daemon looks at many teams: it reads the base branch from GitHub once per look at the teams, not once per decision.

## agent 0.342.0 · agent-core 0.294.0 — 16.12.2026 — PR #903

### Enhancements
- [agent] [agent-core] With `[verify] gates_at_once` above 1, a gate no longer waits for another gate's tests before it starts: it builds and lints beside it, and a gate that fails formatting or lints is answered at once.

### Configuration
- [agent-core] new: `[verify] gates_at_once` (default `1`, 1 to 3) — how many gates of different tasks the daemon runs at once; their tests still run one at a time on the machine.

## agent-core 0.293.0 — 16.12.2026 — PR #905

### Enhancements
- [agent-core] An agent in a sandboxed run is told that the `packed-refs.lock: Permission denied` line git prints after a successful commit or checkout is harmless, so it checks its commit and goes on instead of stopping to ask.

## agent-runtime 0.245.0 — 16.12.2026 — PR #902

### Bug fixes
- [agent-runtime] An agent in a sandboxed run can again run the gate's tests itself: the run now has its own test lock in its temporary directory; before, those tests failed with "Permission denied" on `/tmp/.make.command.lck`.

## agent 0.341.0 — 16.12.2026 — PR #899

### Bug fixes
- [agent] An approved pull request whose agent merged `main` into it and ended DONE is pushed and merged also when a message wakes the agent right after; before, the harness took the pass for one without a result and the agent asked the human.

## agent 0.340.0 · agent-core 0.292.0 · agent-runtime 0.244.0 — 16.12.2026 — PR #881

### Enhancements
- [agent-core] [agent-runtime] A sandboxed agent keeps its temporary files and Serena's data in its own task: it can no longer read or change other agents' temporary files or connect to sockets in /tmp.

## agent 0.339.0 · agent-core 0.291.0 · agent-runtime 0.243.0 — 16.12.2026 — PR #896

### Bug fixes
- [agent] [agent-core] [agent-runtime] A member that reports DONE again without new commits no longer wakes its coordinator each time; a DONE after new commits still does.

## agent 0.338.0 — 15.12.2026 — PR #895

### Bug fixes
- [agent] The daemon no longer warns `base_ref_moved` and blames an unrelated task after every merge: a base cache that is only behind the server is updated silently.

## agent 0.337.0 · agent-core 0.290.0 · agent-runtime 0.242.0 — 15.12.2026 — PR #885

### Enhancements
- [agent] [agent-core] You get a notification naming the agent and the files when a sandboxed run changed its CLI's settings.
- [agent-runtime] Existing history databases retain their logs and searches when upgraded to store CLI settings change events.

## agent 0.336.0 — 15.12.2026 — PR #883

### Bug fixes
- [agent] A member's DONE is no longer lost when a wake-up for an older message runs it again and it goes back to sleep; its item is published as it should be.

## agent-runtime 0.241.0 — 15.12.2026 — PR #893

### Bug fixes
- [agent-runtime] `agent status` no longer loses the `sandbox:` line of a task while its next run starts.

## agent 0.335.0 — 15.12.2026 — PR #891

### Bug fixes
- [agent] An answer you saved in a questions file while the run was still going is no longer deleted when that run ends without asking (no status, a crash, a restart): it is kept and taken when the next run asks the same question.

## agent 0.334.0 · agent-core 0.289.0 — 15.12.2026 — PR #888

### Bug fixes
- [agent] [agent-core] A gate that fails because the sandbox refused a file or a directory now says so at the end of its log: which access was refused and that the gate's sandbox rules are the daemon's, not the branch's, so the agent fixes the code or asks instead of looking for a bug in its tests.

## agent-core 0.288.0 · agent-runtime 0.240.0 — 15.12.2026 — PR #887

### Bug fixes
- [agent-core] [agent-runtime] A sandboxed `agy` agent starts again: it may write `~/.gemini`, where agy always keeps its login and sessions, and its account no longer needs a variable. Before, its task failed with `GEMINI_CLI_HOME` missing, or agy stopped at once with `permission denied` on its installation ID. Every other CLI still may not write `~/.gemini`.

### Configuration
- [agent-core] changed: `[accounts.<name>.env] GEMINI_CLI_HOME` — no longer required for a sandboxed `agy` agent, and ignored by the sandbox: agy cannot move its state, so all agy accounts of a host share `~/.gemini`. An account that still sets it loads as before.

## agent-runtime 0.239.0 — 15.12.2026 — PR #886

### Bug fixes
- [agent-runtime] OpenCode runs no longer fail at start with "settings contain a symlink": the package folder OpenCode installs into its configuration directory (`node_modules`, with npm's links) is left to the CLI; its `package.json` stays protected.

## agent-runtime 0.238.0 — 15.12.2026 — PR #884

### Bug fixes
- [agent-runtime] Two runs of one Claude account no longer stop each other with `cli_settings_changed` on `plugins`: the marks a Claude session leaves on the plugins it uses while it runs are no longer taken for a settings change.

## agent 0.333.0 — 15.12.2026 — PR #877

### Enhancements
- [agent] A gate passed on a commit now answers the gates of the other tasks of the same team on that same commit with the same command, without running again: a reviewer or a task taken over no longer waits for a full gate the team just passed. The log ends with `gate: not run again: ... in the gate of task <task>`. A failure is still answered only to the task that failed.

## agent-runtime 0.237.0 — 15.12.2026 — PR #869

### Enhancements
- [agent-runtime] A sandboxed run that changes its CLI's settings, hooks or MCP servers is stopped as failed and the change is undone.
- [agent-runtime] **Action:** To change an account's protected CLI settings intentionally, finish all runs using those settings, remove their matching JSON records under `records/cli-settings-trusted/` (each names its settings root), then edit the settings before starting another sandboxed run.
- [agent-runtime] Ordinary Claude synchronization no longer fails settings checks: five documented sync and cache paths are left untouched, while neighboring plugin and skill files remain protected. Partial repair shares the settings scan limits across children and stops on comparison errors.

## agent 0.332.0 · agent-core 0.287.0 · agent-runtime 0.236.0 — 15.12.2026 — PR #873

### Bug fixes
- [agent] [agent-core] [agent-runtime] A gate asked for by a reviewer or an investigator whose run has already ended is no longer run; the gates of working agents behind it start sooner.

## agent 0.331.0 · agent-core 0.286.0 — 15.12.2026 — PR #867

### Bug fixes
- [agent] [agent-core] Answers you save in a questions file while the daemon starts are no longer lost: the daemon reads them again a few seconds later, and tells you once if it still cannot.

## agent 0.330.0 — 15.12.2026 — PR #872

### Bug fixes
- [agent] A task started in a fresh session is told again every answer the human gave to its earlier questions. Before, the list was always empty, and agents asked again about what had been decided.

## agent-core 0.285.0 · agent-runtime 0.235.0 — 15.12.2026 — PR #859

### Enhancements
- [agent-core] [agent-runtime] **Action:** a sandboxed agent no longer uses the CLI's default directory (e.g. `~/.claude`): set `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `GEMINI_CLI_HOME` or, for opencode, `XDG_CONFIG_HOME`, `XDG_DATA_HOME` and `XDG_STATE_HOME` in `[accounts.NAME.env]` and log in there once; without it the agent's task does not start.

## agent 0.329.0 · agent-core 0.284.0 · agent-runtime 0.234.0 — 15.12.2026 — PR #866

### Bug fixes
- [agent] [agent-core] [agent-runtime] A gate that ends after the agent that asked for it went to sleep now wakes that agent with the result; before, a failed gate left the round waiting with nobody to act, and `agent status` blamed the lead.

## agent 0.328.0 — 15.12.2026 — PR #870

### Bug fixes
- [agent] Reviewers of a pull request in a per-item team no longer run the whole gate again: their request now shows the gate the member already passed at the reviewed commit. Before, both reviewers of every such pull request queued a full gate of their own, about a third of the gate queue's time.

## agent 0.327.0 · agent-core 0.283.0 · agent-runtime 0.233.0 — 15.12.2026 — PR #857

### Bug fixes
- [agent] [agent-runtime] The checks before review, the base update and the start of a new item take the base from GitHub itself, so an agent that moves the local copy of the base can no longer shrink a round's diff; a moved copy is set back and logged.
- [agent-core] A warning records both commits when the local copy of the base differs from the remote.

## agent-core 0.282.0 · agent-runtime 0.232.0 — 15.12.2026 — PR #864

### Bug fixes
- [agent-core] [agent-runtime] After `agent swap`, the new agent's sandboxed run can now really commit to the task's branch, which stays named after the first agent: the fix of 0.231.0 was dropped by the sandbox's check of configured paths whenever the repository's `.git` lies inside its checkout, the usual case.

## agent-runtime 0.231.0 — 15.12.2026 — PR #861

### Bug fixes
- [agent-runtime] After `agent swap`, the new agent's sandboxed run can commit again. Before, every commit failed on the ref lock, because the task's branch stays under the first agent's name.

## agent 0.326.0 · agent-core 0.281.0 · agent-runtime 0.230.0 — 15.12.2026 — PR #856

### New features
- [agent] [agent-core] [agent-runtime] A finding that you accepted as a known limitation in your answer to a questions file can now be answered as accepted by the lead (`FINDING 3: ACCEPTED — questions-2: why`); it no longer holds the pull request.

## agent 0.325.0 · agent-core 0.280.0 · agent-runtime 0.229.0 — 15.12.2026 — PR #852

### Bug fixes
- [agent] [agent-core] [agent-runtime] A sandboxed agent can no longer move another team's branch, the base branch's ref or the harness's own refs; the harness fetches the base before each of its runs.

## agent 0.324.0 — 14.12.2026 — PR #854

### Bug fixes
- [agent] A save of a questions file made while the daemon refreshes it with the run's new text is no longer overwritten.

## agent 0.323.0 — 14.12.2026 — PR #855

### Bug fixes
- [agent] A member whose runs went bad is no longer handed to a lead that cannot write its worktree (a per-item team, or a lead with its sandbox on): the task fails and you are told, instead of the lead being told to commit where it cannot.

## agent 0.322.0 · agent-core 0.279.0 · agent-runtime 0.228.0 — 14.12.2026 — PR #845

### Bug fixes
- [agent] Removing a task also removes read-only Go module-cache directories without changing files reached through cache symlinks.
- [agent-runtime] Debug bundles preserve run logs and questions when task build caches are large, and refuse symlinked toolchain files.
- [agent-runtime] Toolchain diagnostics distinguish custom names and other hosts from the requested installed toolchain without installing anything.

### Enhancements
- [agent-core] [agent-runtime] A sandboxed agent builds with caches of its own task (cargo, Go and the cache directory) and can no longer change the shared ones that other teams, the gate and the human build with.

## agent 0.321.0 · agent-core 0.278.0 — 14.12.2026 — PR #851

### Bug fixes
- [agent] [agent-core] A SPLIT of an item whose pull request is in review or in a fix pass is now refused with that reason and what to do instead, not with "the item has no open round".

## agent 0.320.0 — 14.12.2026 — PR #843

### Bug fixes
- [agent] The daemon no longer exits at start when the tasks directory holds a directory whose name is not a task; it skips it and logs a warning.

## agent 0.319.0 — 14.12.2026 — PR #848

### Bug fixes
- [agent] `agent gate` now names the gate log in the task's directory (`tasks/<task>/gate-N.log`) on its first line, not the record in `records/`: a sandboxed run whose command was cut short could not read the record and stopped with a question to the human.

## agent 0.318.0 — 14.12.2026 — PR #844

### Bug fixes
- [agent] An approved pull request that waits in the merge queue is shown as waiting for its merge, not for an answer of the human.

## agent 0.317.0 · agent-runtime 0.227.0 — 14.12.2026 — PR #839

### Enhancements
- [agent] [agent-runtime] The daemon keeps the session prompt, the fix-pass findings and the PR description of a task in `AGENTS_HOME/records/`: a run reads its session prompt and findings from copies, and the daemon takes the description's text only from its copy, taken when the run ends. A description that cannot be read is left out of the copy and reported by the publication, and the run goes on. Existing tasks are moved at the first start, and their descriptions are taken then.

## agent 0.316.0 · agent-core 0.277.0 · agent-runtime 0.226.0 — 14.12.2026 — PR #838

### Enhancements
- [agent] [agent-runtime] **Action:** the questions you answer are now in `AGENTS_HOME/records/<task>/questions-N.md` (the notification names the file); an agent's run cannot write there, so it can no longer answer its own questions.
- [agent-core] a question's file is now the copy under `records/<task>/`; the state keeps the same question, and nothing changes in the state file's format.

## agent 0.315.0 · agent-core 0.276.0 · agent-runtime 0.225.0 — 14.12.2026 — PR #835

### Enhancements
- [agent] [agent-core] [agent-runtime] The daemon keeps gate results, checks, review reports, context snapshots and worker records in `AGENTS_HOME/records/`, outside an agent run's writable places; existing records move there at the first upgraded start.

## agent 0.314.0 · agent-core 0.275.0 — 13.12.2026 — PR #827

### New features
- [agent] [agent-core] Answering `a` (or `ok`) to the question whether an overdue team member gets one more session of its round starts that session on its own worktree; any other answer leaves the task stopped.

## agent 0.313.0 · agent-core 0.274.0 — 13.12.2026 — PR #825

### Bug fixes
- [agent] [agent-core] A team member whose round went past `[limits] round_minutes` a second time in the same round, with no `[replacement]` agent free, is no longer handed to its lead, which cannot write its worktree in a `per-item` team or under a sandbox: the task is stopped and its questions file asks you whether the same agent gets one more session or the task stays stopped.

## agent 0.312.0 · agent-core 0.273.0 — 13.12.2026 — PR #823

### Bug fixes
- [agent] [agent-core] An overdue team member that no `[replacement]` agent can take is no longer handed to its lead when the lead cannot use the work (a `per-item` team, or `[sandbox] mode` other than `off`): it gets one new session of its own, on its own worktree, briefed that its round went over `[limits] round_minutes`.
- [agent] [agent-core] A briefing of a new session given for an overdue round names the round, its item and the limit it went past.

## agent-core 0.272.0 · agent-runtime 0.224.0 — 13.12.2026 — PR #824

### Bug fixes
- [agent-core] [agent-runtime] Clean merges of the base branch no longer report incoming changes as edits of frozen tests, even when the round changed the same test file.

## agent 0.311.0 — 13.12.2026 — PR #822

### Bug fixes
- [agent] At its start, the daemon no longer logs `snapshot_failed` "missing record" for an old worktree made before identity records existed. The merged snapshots are pruned through a recorded worktree or the saved checkout of the repository instead.

## agent 0.310.0 — 12.12.2026 — PR #818

### Enhancements
- [agent] Add regression coverage for the snapshot checkout lookup fix shipped in 0.307.0 (#812), checking worktrees with and without identity records.

## agent 0.309.0 — 12.12.2026 — PR #819

### Bug fixes
- [agent] The round limit (`[limits] round_minutes`) no longer stops a task while its gate is queued or running, nor while its team's lead has a question open for the member's round: that time is left out of the round's clock, so a task is not cut while its gate runs.

## agent 0.308.0 · agent-core 0.271.0 · agent-runtime 0.223.0 — 12.12.2026 — PR #810

### Bug fixes
- [agent] [agent-core] [agent-runtime] A failed gate keeps the full logs of its steps next to its gate log (gate-N.rust-tests.log), so the cause of a failed test can still be read after the gate's checkout is removed.

## agent 0.307.0 — 12.12.2026 — PR #812

### Bug fixes
- [agent] Idle housekeeping and team removal no longer mark finished tasks as failed for worktrees created before 0.304.0, and do not create identity records for those worktrees.

## agent 0.306.0 · agent-core 0.270.0 · agent-runtime 0.222.0 — 12.12.2026 — PR #813

### Bug fixes
- [agent] [agent-core] [agent-runtime] A gate that waits in line for the test lock no longer times out for it: the timeout counts only the gate's own work, and a gate that waited too long is ended as "test lock busy", not as a failure that blocks the next gate.

## agent 0.305.0 · agent-core 0.269.0 · agent-runtime 0.221.0 — 12.12.2026 — PR #801

### Enhancements
- [agent-core] The checks before review now also stop a test that ends the process itself, tests hidden by a `cfg` on their module, and a new or changed build script, unless the PR names them and why.
- [agent] The team gets the text of each of these three checks when the round goes back to it.
- [agent-runtime] The checks before review read the `Cargo.toml` files of a round as well, so a new `[build-dependencies]` section or `proc-macro = true` in one is stopped unless the PR names it.

## agent 0.304.0 · agent-core 0.268.0 · agent-runtime 0.220.0 — 12.12.2026 — PR #800

### Bug fixes
- [agent] [agent-core] [agent-runtime] A sandboxed agent can no longer make the daemon run its code by changing its worktree's .git: the daemon's git follows only the git directory it created, and a changed one fails the task.

## agent 0.303.0 · agent-core 0.267.0 · agent-runtime 0.219.0 — 12.12.2026 — PR #799

### New features
- [agent] [agent-runtime] An agent's run may ask the daemon only for the gate of its own task: any other request from a run (stop, say, answer, remove, another task's gate) is refused and logged.

### Enhancements
- [agent-runtime] A run's token is removed from its raw output, its error output and its outcome when the run ends: each occurrence is replaced by `[REDACTED]`, so a debug bundle holds no run token.
- [agent] [agent-runtime] A daemon that died during a run no longer leaves the run's token in its output: its next start replaces the token with `[REDACTED]` and removes the file `AGENTS_HOME/run-tokens/<run>.token`, which holds the token only while the run goes.
- [agent-runtime] `agent debug` holds the run-token lock while it collects: a run that starts during a collection waits until the bundle is written, so its output is never in a bundle without its token cut.
- [agent] [agent-runtime] `agent debug` says whether `[control] require_token` is on and how many run tokens are live, never a token.

### Configuration
- [agent-core] new: `[control] require_token` (default `false`) — `true` refuses requests of the command line and the dashboard that do not carry the owner's token from `AGENTS_HOME/control.token`.

## agent 0.302.0 · agent-core 0.266.0 — 12.12.2026 — PR #795

### New features
- [agent] [agent-core] A round that removes a test its merge base had is sent back to the team with the name of each removed test; only the human can allow it, as for a changed test. The base's tests are listed once per commit, with `[verify] census = "nextest"`.

### Configuration
- [agent] changed: `[verify] census = "nextest"` also compares the tests of the merge base with the tip: a removed test sends the round back.

## agent 0.301.0 · agent-runtime 0.218.0 — 12.12.2026 — PR #794

### Enhancements
- [agent] [agent-runtime] The checks of the task list and of the workers' steps run like the gate: on a fresh checkout of the commit they judge, in the sandbox.

## agent 0.300.0 · agent-runtime 0.217.0 — 11.12.2026 — PR #789

### Enhancements
- [agent] [agent-runtime] Debug bundles hide the owner's token from `control.token`. `agent debug` now stops with an error when `control.token` exists but cannot be read, or is larger than 4096 bytes.

## agent-runtime 0.216.0 — 11.12.2026 — PR #793

### Enhancements
- [agent-runtime] Add checks for Git commands to use recorded worktree directories and refuse changed Git metadata; daemon integration follows separately.

## agent 0.299.0 · agent-core 0.265.0 · agent-runtime 0.215.0 — 11.12.2026 — PR #787

### New features
- [agent] [agent-core] The gate counts the tests: a round whose test run count differs from its non-ignored tests is sent back with the counts.
- [agent-runtime] **Action:** the history database is upgraded when the daemon starts and an older daemon cannot open it afterwards: back it up first.

### Configuration
- [agent-core] new: `[verify] census` (default `"off"`) — `"nextest"` compares the non-ignored tests listed at the tip with the tests the gate ran.

## agent-runtime 0.214.0 — 11.12.2026 — PR #786

### Bug fixes
- [agent-runtime] The verification checkout's SQLite temporary files go to its own temporary directory, as its other temporary files do, instead of `/var/tmp`, which the sandbox refuses. Verification runs of history databases no longer fail with "unable to open database file".

## agent 0.298.0 · agent-core 0.264.0 · agent-runtime 0.213.0 — 11.12.2026 — PR #779

### Enhancements
- [agent] [agent-runtime] The gate runs on a fresh checkout of the commit it judges, in the sandbox: files outside the commit, a build left by an earlier commit, or a change of the worktree during the gate no longer change its result.

### Configuration
- [agent-core] new: `[verify] sandbox` (default `true`) — run the gate and the checks in the sandbox.
- [agent-core] new: `[verify] keep_target` (default `false`) — keep one build directory per task between its gates.

## agent-core 0.263.0 — 11.12.2026 — PR #782

### Enhancements
- [agent-core] A shared authorization policy prepares daemon requests for owner and run credentials; daemon enforcement follows separately.

## agent 0.297.0 · agent-web 0.146.0 — 11.12.2026 — PR #778

### Enhancements
- [agent] [agent-web] The `agent` commands and the dashboard send the owner's token from `control.token` when the daemon wrote one; inside an agent's run the `agent` commands send that run's token instead.

## agent 0.296.0 · agent-core 0.262.0 · agent-runtime 0.212.0 — 11.12.2026 — PR #777

### Enhancements
- [agent-core] The requests to the daemon can carry the owner's token or a run's token; nothing checks them yet.
- [agent] [agent-runtime] Requests from an agent's run are recorded as command-line activity and answers.

## agent 0.295.0 — 10.12.2026 — PR #775

### Bug fixes
- [agent] In a team with one pull request per item, the member that publishes an item is now told why the checks sent its round back, instead of the round waiting for a correction nobody was told about.

## agent-core 0.261.0 · agent-runtime 0.211.0 — 10.12.2026 — PR #773

### Bug fixes
- [agent-core] [agent-runtime] A RED commit whose test is in the test module at the end of a Rust file is no longer sent back as code committed before its test.

## agent 0.294.0 · agent-core 0.260.0 — 10.12.2026 — PR #774

### Bug fixes
- [agent] [agent-core] A coordinator's `SPLIT:` line naming a part (`SPLIT: 1.1d`) is now answered — "item 1.1 is already split", or "no such item" — instead of being ignored while the team slept.

## agent-runtime 0.210.0 — 10.12.2026 — PR #772

### Bug fixes
- [agent-runtime] Tests an agent runs itself under the sandbox (`writes` or `full`) can open SQLite databases again:
  before, they failed with "unable to open database file" because the run had no `TMPDIR` and SQLite chose `/var/tmp`,
  which the sandbox does not let the run write. A sandboxed run now gets `TMPDIR` set to its writable temp directory
  (a value you set in `[agent_env]` is kept).

## agent-runtime 0.209.0 — 10.12.2026 — PR #770

### Bug fixes
- [agent-runtime] git works again in runs with `sandbox = "full"`: before, every git command in the agent's shell
  failed with exit 128 because `~/.gitconfig` is not readable there. A `full` run now gets `GIT_CONFIG_GLOBAL=/dev/null`
  (a value you set in `[agent_env]` is kept); `writes` and `off` still use your `~/.gitconfig`.

## agent-core 0.259.0 · agent-runtime 0.208.0 — 10.12.2026 — PR #767

### Bug fixes
- [agent-core] [agent-runtime] A commit, merge, rebase or branch deletion in a sandboxed run no longer fails or prints `packed-refs.lock: Permission denied`: the repository's packed-refs file moves into a directory the sandbox can write.

## agent 0.293.0 — 10.12.2026 — PR #768

### Bug fixes
- [agent] The end of a sandboxed run no longer makes the daemon panic in its logging and report the run's bus as failed; such runs are no longer failed or retried because of it.

## agent 0.292.0 · agent-core 0.258.0 · agent-runtime 0.207.0 — 10.12.2026 — PR #753

### Enhancements
- [agent] [agent-core] [agent-runtime] The bus of a sandboxed agent now runs outside its sandbox, started by the daemon; the agent reaches it through a socket of its own.
- [agent] A bus that stops answering with an error ends only its own connection, and the next connection gets a fresh bus; a socket left by a killed daemon no longer blocks the next start of the run.
- [agent] **Action:** a worktree created before this version has no protected record, so every run in it, also one started after the upgrade, starts without a hosted bus; the human is told with the notice of a run without tools, and restarting such a run does not restore it. For such a task, start a new task or a new pool worker to get a hosted bus. Only worktrees created by this version (new tasks, pool workers, reviewer worktrees) get one.

## agent 0.291.0 — 10.12.2026 — PR #755

### Bug fixes
- [agent] A member whose worktree still had a finished revert or cherry-pick no longer waits forever for its next item: the daemon clears it and warns once when it cannot.

## agent-runtime 0.206.0 — 10.12.2026 — PR #752

### Enhancements
- [agent-runtime] A finished revert or cherry-pick left in a worktree can now be cleared without losing its commits; the daemon does not use this yet.

## No crate raised — 10.12.2026 — PR #750

### Enhancements
- [agent] The Podman chapter now says what a gate inside the daemon container needs: a git identity set once in the
  container's home (`podman exec team-agents-daemon git config --global user.name "Gate"`, the same for
  `user.email`), `/tmp` on tmpfs, and that the daemon logs to journald (`journalctl --user -u team-agents-daemon`).

## No crate raised — 10.12.2026 — PR #748

### Bug fixes
- [agent] **Action:** the Podman daemon unit now mounts `/tmp` as tmpfs (`Tmpfs=/tmp:rw,exec,mode=1777`). Before, a
  gate inside the container failed three tests that set file times past the year 2446, which `/tmp` on overlay
  could not keep. Copy the new line into your installed `team-agents-daemon.container` and restart the unit.

## agent 0.290.0 · agent-core 0.257.0 · agent-runtime 0.205.0 — 10.12.2026 — PR #746

### Enhancements
- [agent] [agent-core] [agent-runtime] Add connect-only sandbox socket permissions and an internal stdio relay in preparation for a daemon-hosted bus.

## agent 0.289.0 · agent-runtime 0.204.0 — 10.12.2026 — PR #738

### Enhancements
- [agent] [agent-runtime] Prepare restricted Git reads, executable selection and an environment without inherited secrets for a future bus hosted by the daemon; bus launches keep their current behavior.

## No crate raised — 10.12.2026 — PR #745

### Enhancements
- [agent-core] The Podman chapter of `README.long.md` now says how to mount the login directory of a second Claude or
  Codex account (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`) into the daemon container, at the same path as on the host.

## No crate raised — 10.12.2026 — PR #742

### Bug fixes
- [agent-core] `agent gate` now works in a run inside the Podman daemon container: the image carries `cargo-nextest`,
  `python3` and the pinned linters, which were missing before.
- [agent-core] The daemon container no longer fills up with dead `git` processes until new processes fail: it runs
  under Podman's init (`RunInit=true`), so after updating the unit files you need Podman's `catatonit` on the host.

## No crate raised — 10.12.2026 — PRs #733, #735, #737

### New features
- [agent-core] `make container-build` builds the rootless Podman image of the daemon and the dashboard from the new
  `Containerfile` (PR #733).
- [agent-core] `README.long.md` has a chapter "Installation with Podman": installing the two containers, updating them
  and moving an installation to another machine (PR #735).

### Enhancements
- [agent-core] Gates and tests run in the daemon container and on the host now wait for each other: the container
  shares the host's test lock, and a lock holder whose process cannot be seen from the waiter is never stopped as
  hung (PR #737).

## agentbus — 09.12.2026 — PR #732

### Bug fixes
- [agentbus] The bus no longer follows symlinks when it opens task files (investigation records, long-run notices,
  workspace requests, activity copies): an agent can no longer point one of them at a file of the host to have the bus
  write to it or read it back.

### Enhancements
- [agentbus] `agentbus serve` takes `--agent-program`, `--git-program` and `--setsid-program`, absolute paths used as
  they are, with no search of `PATH`. Without them nothing changes. They prepare a bus started by the daemon outside the
  sandbox; on their own they do not move it there.

## agent-core 0.256.0 — 09.12.2026 — PR #729

### New features
- [agent-core] The daemon and the dashboard can run as two rootless Podman containers from one image: the Quadlet units in `config/quadlet/` and `team-agents.target` start both with `systemctl --user enable --now team-agents.target`. The daemon mounts one `Volume=` per repository of `agents.toml`, takes its git token from a mounted Podman secret file, and the dashboard is reachable on `127.0.0.1:8787`. The image (`Containerfile`, PR #733) and the "Installation with Podman" chapter of `README.long.md` (PR #735) came after this entry.

### Enhancements
- [agent-core] A `full` sandbox no longer grants the whole of `/run`: it grants only its useful subdirectories (`/run/systemd`, `/run/resolvconf`, `/run/NetworkManager`, `/run/dbus`, `/run/lock`) and never `/run/secrets` (only `/run/user` is left out of the default grants), so the git token the container installation mounts as a Podman secret stays unreadable to agents.

## agent 0.288.0 · agent-runtime 0.203.0 — 09.12.2026 — PR #731

### Configuration
- [agent] [agent-runtime] `AGENTS_PROMPTS_DIR` chooses the directory of the prompt files for `agent daemon` (overridden by `--prompts-dir`), `agent guard-commit`, and `agent checkpoints` (default `$AGENTS_HOME/prompts`; relative paths are refused), and the daemon passes the resolved directory to every run as `AGENTS_PROMPTS_DIR`.

## agent 0.287.0 — 09.12.2026 — PR #725

### New features
- [agent] `agent log --models [--days N]` prints, per agent and role, the items it delivered alone and its score, its median times per item, its tokens per run and its problems for the last N days (7 by default); `--json` gives one object per row.

## agent 0.286.0 · agent-core 0.255.0 · agent-runtime 0.202.0 — 09.12.2026 — PR #722

### New features
- [agent] [agent-core] [agent-runtime] An agent whose sandbox is `"writes"` or `"full"` now runs so that its CLI and everything it starts write (and in full mode read) only in its task's places (Linux Landlock); `agent status <task>` and `agent debug` show which protections hold.
- [agent] [agent-core] [agent-runtime] A sandboxed agent on a kernel or system without the needed Landlock does not start: its task fails with a message that says what is missing and how to turn the sandbox off for that agent.
- [agent] Added the opt-in `agentbus serve --skip-workspace-scan` flag (passed by the daemon only in `full` sandbox mode) so plan-step `delegate` skips scanning `AGENTS_HOME/tasks/*/request-workspace-*.json` while keeping bus-state checks and `--tasks-dir` for investigations; default behavior without the flag is unchanged.

## agent-runtime 0.201.0 · agent-web 0.145.0 — 09.12.2026 — PR #721

### New features
- [agent-web] The Stats page shows "Models": per agent and role, the items it delivered alone and its score, its median time to a draft PR, from review to approval and to merge, its tokens per run (average and median), and its own and its provider's problems.
- [agent-runtime] Read-only model profile queries can include run identity, start time and the recorded CLI, including runs that end after their start day.

## agent-runtime 0.200.0 — 09.12.2026 — PR #720

### Enhancements
- [agent-runtime] Read model run facts from history, including reported usage, tool outcomes and commit cuts, without changing the database.

## agent-core 0.254.0 · agent-runtime 0.199.0 · agent-web 0.144.0 — 09.12.2026 — PR #719

### Configuration
- [agent-core] new: `[sandbox] mode` (default `"off"`) — `"writes"` lets an agent's run write only in its task's places, `"full"` also read only there (Linux Landlock); read and checked at load, the daemon does not apply it yet.
- [agent-core] [agent-runtime] [agent-web] new: `[sandbox] extra_writable` (default `[]`) — more paths, absolute or under `~`, a sandboxed run may write; a path that does not exist is refused at load.
- [agent-core] [agent-runtime] [agent-web] new: `[sandbox] extra_readable` (default `[]`) — more paths a run in full mode may read; a path that does not exist is refused at load.
- [agent-core] new: `[agents.NAME] sandbox` (also `[investigators.NAME]`, default: `[sandbox] mode`) — the sandbox mode of one agent.

## agent-runtime 0.198.0 — 09.12.2026 — PR #718

### Enhancements
- [agent-runtime] Read closed-round model profile facts from history, including ownership, handovers, PR times, work, costs and problems.

## agent-web 0.143.0 — 09.12.2026 — PR #706

### Enhancements
- [agent-web] Running tasks are listed first in Teams now and on the team page, then the others by when they last ended, newest first.
- [agent-web] Each role has its own colour; a waiting task is shown in orange and a task with questions in yellow (paused is now grey).

## agent 0.285.0 · agent-runtime 0.197.0 — 09.12.2026 — PR #715

### New features
- [agent] [agent-runtime] The `agent` binary can restrict a program it starts so that it writes, and if asked reads, only in the places a rules file lists (Linux Landlock); the daemon does not start agents through it yet.

## agent 0.284.0 — 09.12.2026 — PR #717

### Bug fixes
- [agent] A pull request whose holder committed after its approval is reviewed once more and then merged. Before, every new approval sent it back to review again, without end.

## agent-core 0.253.0 — 09.12.2026 — PR #713

### Enhancements
- [agent-core] Add shared model-profile calculations for delivery, time per item, reported tokens and problems, keeping provider limits separate from a model's own failures.

## agent-web 0.142.0 — 09.12.2026 — PR #714

### Bug fixes
- [agent-web] The dashboard's Teams now table says why a task is stopped or waiting, as `agent status` does.

## agent 0.283.0 · agent-core 0.252.0 — 09.12.2026 — PR #703

### Bug fixes
- [agent] [agent-core] `agent status` says why a task is stopped or waiting, for example "stopped (by the harness: outside an open round)" or "waiting (its run slept: for messages or a worker)".

## agent 0.282.0 · agent-runtime 0.196.0 — 08.12.2026 — PR #707

### Bug fixes
- [agent] [agent-runtime] [agentbus] A step of a member's plan no longer goes to two workers at once: when the member asks for a step the harness has just given out for it, or the other way round, the second request is refused with the request that has it (`step 1.3 is with H85 already`), and the harness leaves the step to that request.

## agent-web 0.141.0 — 08.12.2026 — PR #705

### Enhancements
- [agent-web] The header row of every table on the dashboard has its own background colour and a bold font, so it no longer looks like the data under it.

## agent 0.281.0 · agent-core 0.251.0 · agent-runtime 0.195.0 · agent-web 0.140.0 — 08.12.2026 — PR #701

### Bug fixes
- [agent] [agent-core] [agent-runtime] [agent-web] The story of a task, `agent debug` and a failed investigation say why the harness stopped a run instead of "stopped by the human".

## agent 0.280.0 · agent-core 0.250.0 — 08.12.2026 — PR #696

### Bug fixes
- [agent] [agent-core] A run stopped before its model started no longer leaves a session that does not exist: the next run starts fresh, and the briefing after a swap or renew is not lost.

## agent-web 0.139.0 — 08.12.2026 — PR #700

### Enhancements
- [agent-web] The dashboard's main page shows only the gauges and the teams now; running now, current teams, pauses, shifts and model actions moved to the new Activity page.

## agent 0.279.0 · agent-core 0.249.0 — 08.12.2026 — PR #693

### Bug fixes
- [agent] [agent-core] `agent log` no longer says "stopped by the human" for a run the harness stopped; it names why, for example "stopped by the harness: round_overdue".

## agent-web 0.138.0 — 08.12.2026 — PR #694

### New features
- [agent-web] The dashboard's main page shows the open teams as tables, like `agent status --running`: the team and its counts, its open rounds and its tasks with the command each running one runs now.

## agent 0.278.0 — 08.12.2026 — PR #695

### Bug fixes
- [agent] A model no longer has its plan sent back again and again for shortening the title of a worker step the harness put into its plan: the notice and the send-back now say to keep those titles word for word.

## agent 0.277.0 · agent-core 0.248.0 — 08.12.2026 — PR #691

### Bug fixes
- [agent] [agent-core] Two pull requests no longer ship under the same version: a release made before a failed merge gate is reverted and made again on the new base.

## agent 0.276.0 · agent-core 0.247.0 · agent-runtime 0.194.0 — 08.12.2026 — PR #689

### Bug fixes
- [agent] [agent-core] [agent-runtime] Reminders and other harness messages now reach reviewers and investigators; a reminder the bus refuses is logged once instead of ten "bus down" lines.

## agent 0.275.0 — 08.12.2026 — PR #686, PR #687

### Bug fixes
- [agent] A fix pass is no longer lost when the holder was woken between two reviews: the holder is started for the fix once the last review decides it.
- [agent] The coordinator is no longer woken as if the team slept while a review runs or right after an investigation ended.

## agent 0.274.0 — 08.12.2026 — PR #685

### Bug fixes
- [agent] A reviewer whose run ends without a status is run once more when no other investigator is free, instead of stopping the pull request until you act.
- [agent] Resuming a reviewer that exited without a status starts a fresh session; reviews interrupted by the daemon keep their existing session.

## agent 0.273.0 · agent-core 0.246.0 — 08.12.2026 — PR #683

### Bug fixes
- [agent] [agent-core] A questions file in the wrong format no longer fails the task: the agent is sent back to rewrite it, and you are told only when it keeps failing.

## agent 0.272.0 · agent-core 0.245.0 · agent-runtime 0.193.0 — 08.12.2026 — PR #682

### Bug fixes
- [agent] [agent-core] [agent-runtime] A restart after the daemon was down no longer hands a task over as overdue: the time the daemon was not running is not counted in `[limits] round_minutes`.

## agent 0.271.0 — 08.12.2026 — PR #681

### Bug fixes
- [agent] Questions you answered while the agent's run still went no longer send you a "waiting for answers" notification when the run ends.

## agent 0.270.0 · agent-core 0.244.0 · agent-runtime 0.192.0 — 07.12.2026 — PR #678

### New features
- [agent] [agent-core] [agent-runtime] The daemon removes old snapshots of a task's worktree, so a repository no longer grows without bound: after each new snapshot of a task only the newest `[snapshot] keep` (default `3`) of that task in the round stay. **Action:** the snapshots of rounds merged before this version are removed once, at the first start of the daemon, and the log says how many; who wants more than three per task sets `[snapshot] keep`.
- [agent] [agent-runtime] When a round is merged, every snapshot of it is removed. A round closed in another way (abandoned, stopped, its team failed) keeps all of its snapshots, since they may hold the only copy of uncommitted work.
- [agent] [agent-runtime] `agent status <task>` says how many snapshots the task has, kept and pruned, e.g. `snapshots: 3 kept, 5 pruned`; `agent status <round>` shows a pruned last snapshot as `pruned (round_merged)` or `pruned (beyond_keep)`.

### Enhancements
- [agent] A snapshot that cannot be removed is logged as `snapshot_failed` and tried again at the next snapshot of the task or the next start of the daemon; it never fails a run, a merge or the start of the daemon.
- [agent] At every start of the daemon the open rounds are trimmed to `[snapshot] keep` too, so a removal that failed is tried again without a new snapshot. A repository whose worktrees were all removed before this version keeps the snapshots of its merged rounds: the start logs `snapshot_failed` for it.
- [agent] The snapshots that a bringing over of a worker's result or a worker's recovery takes are pruned like the others, after they are taken.

### Configuration
- [agent-core] new: `[snapshot] keep` (default `3`) — how many of the newest snapshots of a task stay in a round; the older ones are removed. `0` is refused when the configuration is read, because a briefing is built from the newest snapshot.

## agent 0.269.0 — 07.12.2026 — PR #680

### Bug fixes
- [agent] A task that moves to its next item no longer carries the previous item's worker steps along: a new item's
  step with the same number was handed back to the holder at once, or never given to a worker.

## agent 0.268.0 · agent-core 0.243.0 · agent-runtime 0.191.0 — 07.12.2026 — PR #674

### Bug fixes
- [agent-runtime] Git initialization and cloning inside an agent run no longer print repository errors from the commit guard.
- [agent-runtime] A commit guard that does not answer within five seconds allows the commit with a warning instead of blocking the run.
- [agent] A sleeping lead receives the reason for a refused split in its next prompt when the bus cannot deliver it.
- [agent] `agent status --running` also lists teams waiting for human answers when they have no open round.
- [agent] [agent-core] Plan correction prompts and checkpoint messages name the offending line and explain the rule it breaks.

### Enhancements
- [agent-runtime] Run hooks discover their repository and its original hook with one git call instead of two.

## agent 0.267.0 — 07.12.2026 — PR #677

### Bug fixes
- [agent] An investigation asked for by a member whose work moved to its item branch no longer stops the daemon (which then stopped again at every restart): the investigator starts at the branch the member has out, and a request whose branch cannot be found fails alone, with the reason told to the member.

## agent 0.266.0 · agent-core 0.242.0 — 07.12.2026 — PR #673

### Bug fixes
- [agent] [agent-core] A branch that changes only documents, prompts or tools but carries a release fragment is now told to remove the fragment, instead of being sent back again and again to correct its tags, which no edit could do; before, allowing it would have stopped its merge.

## agent 0.265.0 · agent-core 0.241.0 · agent-runtime 0.190.0 · agent-web 0.137.0 — 07.12.2026 — PR #668

### New features
- [agent] [agent-core] [agent-runtime] `agent log` shows how every command and tool call ended, on a line after the call: the exit code of a command, also `0`, or `failed` with the first line of the error. Example: `result: exit 0 in 5.9s — command: cargo test`, `result: failed, exit 101: error: could not compile — command: cargo build`, and, for a CLI that records no code, `result: ok — tool call: Read /w/a.rs`. Only Codex records an exit code; the others say `ok` or `failed`. A result names the step of its call (`— #3 command: cargo build`), so that two calls with the same text are told apart, and `--grep` finds a result by its code or its word.
- [agent] [agent-runtime] A call that was shown as started and never ended is told when its run is over, as `the call of step N never ended`; an end whose start the CLI did not show is recorded with its call.
- [agent] `agent log --full` prints steps, their results and the messages of the agent with no cut at all.

### Enhancements
- [agent] [agent-core] The line of a command or a tool call in `agent log` carries the number of its step (`#1 command: cargo test`), and the line of its result names the same number, so that two equal commands that end in the other order are told apart.
- [agent-runtime] The arguments of a tool call are no longer cut when the run records them, so `agent log --full` shows them whole and a masked value cannot be cut in half before it is masked.
- [agent] [agent-core] A command in `agent log`, in the story of a round and in `agent debug` is printed whole on one line, its line breaks shown as `\n`; it is cut only above 2000 characters, and the line says how many were left out.
- [agent] [agent-core] [agent-runtime] `agent log --round … --json` carries a result as fields: `call`, `outcome`, `exit_code` (empty when the CLI records none), `duration_ms` and `failure`. A history written before this version reads as it did, without results.
- [agent-web] The web views of what a run does now count the end of a call as a step of its own (`result`) instead of failing to know it.

## agent 0.264.0 · agent-core 0.240.0 — 07.12.2026 — PR #670

### Enhancements
- [agent] [agent-core] A run that drops or renames a worker step seeded from its task file goes back to the same agent with a reminder to keep it or give it up with a reason.

## agent 0.263.0 · agent-core 0.239.0 · agent-runtime 0.189.0 — 07.12.2026 — PR #665

### New features
- [agent] [agent-core] An item's first run starts with its task-authored worker steps in `.agent/plan.md`, ready for workers. A new item replaces the earlier item's plan; later parts of the same split item, fix passes and returns to an earlier item preserve the current plan. A run given a seeded plan is told to keep the worker stage and add its own stages.

### Enhancements
- [agent] [agent-runtime] Plan creation and unread worker blocks are recorded in the daemon history; older histories upgrade without losing records.

## agent 0.262.0 — 07.12.2026 — PR #669

### Bug fixes
- [agent] A team member whose replacement also goes bad in the same round now hands its work to the team's lead, as a first takeover does, instead of failing and asking you; a solo task, a coordinator, or a member whose lead cannot take the work still asks you.

### Configuration
- [agent] changed: `[replacement] replacements` (default `1`) — still counts the takeovers in a task's round; past it, a member's work now goes to its lead (modes `auto` and `lead`) instead of failing, and only other tasks fail and ask you.

## agent-core 0.238.0 — 07.12.2026 — PR #663

### Bug fixes
- [agent-core] An investigator that finished its review in one team and sits idle there is free again for reviews and second opinions of other teams; before, it counted as busy until that team ended, and a second opinion could wait for hours.

## agent 0.261.0 · agent-core 0.237.0 · agent-runtime 0.188.0 — 07.12.2026 — PR #658

### Bug fixes
- [agent] [agent-core] [agent-runtime] A per-item coordinator that holds no item is no longer sent to fix plan steps of its members' items; it is told when its own commits would reach no pull request.

## agent 0.260.0 · agent-core 0.236.0 — 07.12.2026 — PR #662

### Enhancements
- [agent] [agent-core] `agent run` checks task-file `Worker steps:` blocks before starting a team and reports malformed steps with their task-list line numbers.

## agent 0.259.0 · agent-core 0.235.0 · agent-runtime 0.187.0 — 07.12.2026 — PR #657

### Enhancements
- [agent] [agent-core] [agent-runtime] The holder cannot commit the files of a step that is out with a worker; the commit is refused and names the step.

## agent 0.258.0 · agent-core 0.234.0 — 07.12.2026 — PR #655

### Bug fixes
- [agent] [agent-core] After a failed merge gate the checks before the review no longer ask the team to undo the harness's own release commit.

## agent 0.257.0 · agent-core 0.233.0 · agent-runtime 0.186.0 — 07.12.2026 — PR #656

### Bug fixes
- [agent] [agent-core] Worker-step hand-back respects the holder's current plan and explicit worker requests.

### Enhancements
- [agent] [agent-core] A worker step that waits 30 minutes for a free worker, or whose two tries failed, goes back to its holder with the reason.
- [agent-runtime] History retains existing records while adding the event for a worker step returned to its holder.

## agent 0.256.0 — 07.12.2026 — PR #649

### Bug fixes
- [agent] `agent status` no longer says an approved item waits for the human while the harness runs its merge gate on the member that holds it.

## agent 0.255.0 · agent-core 0.232.0 · agent-runtime 0.185.0 — 07.12.2026 — PR #651

### New features
- [agent] [agent-core] [agent-runtime] The harness now gives a plan step marked `By: worker` to a free worker itself, at most one per task per look, and tells the holder.

## agent 0.254.0 · agent-core 0.231.0 — 07.12.2026 — PR #650

### Bug fixes
- [agent] [agent-core] An investigation is no longer given to an investigator that is busy as the coordinator or member of another working team.

## agent-core 0.230.0 — 06.12.2026 — PR #647

### Enhancements
- [agent-core] A plan step can name the steps it waits for with an `After:` line.

### Configuration
- [agent-core] new: `[workers] steps_per_task` (default `2`) — how many `By: worker` steps of one task are out with workers at once; `0` turns the harness's giving out off.
- [agent-core] new: `[workers] step_wait_minutes` (default `30`) — how long a step waits for a free worker before it goes back to its holder; `0` never.

## agent 0.253.0 — 06.12.2026 — PR #635

### Enhancements
- [agent] Plan steps that name the same check command are judged by one run of it at a run's end, not one run per step.

## agent-runtime 0.184.0 — 06.12.2026 — PR #639

### Enhancements
- [agent-runtime] The daemon can hand a plan step, with its files and its check, to a worker through the bus.

## agent 0.252.0 · agent-core 0.229.0 — 06.12.2026 — PR #638

### Bug fixes
- [agent] [agent-core] A member taken over on an earlier item is no longer failed when the round limit cuts it on a later item; past the cap of takeovers in its round, the task fails as before.

## agent 0.251.0 · agent-core 0.228.0 — 06.12.2026 — PR #632

### New features
- [agent] [agent-core] Code that was pushed before its failing test is not sent back when a `RED:` commit with the test comes after it: a pushed branch is not rewritten, so that is the way out.

## agent 0.250.0 · agent-core 0.227.0 · agent-runtime 0.183.0 — 06.12.2026 — PR #629

### New features
- [agent] [agent-core] [agent-runtime] Before merging an approved per-item PR, the daemon writes and pushes its release commit from the current base versions, then gates and merges that exact commit. If the base advances, it restores the fragment and writes a fresh release after merging the base.
- [agent] [agent-core] In a per-item team the harness raises the versions of the crates a PR changes, updates Cargo.lock and writes the WhatsNew entry with the PR's number when it merges the PR; the PR only carries its lines in changes/next.md.

### Enhancements
- [agent] [agent-core] [agent-runtime] The daemon resolves base-merge conflicts confined to release notes or owned version lines automatically. Other conflicts go to the holder with instructions to leave versions and release notes to the harness.
- [agent] [agent-runtime] A release that fails midway puts the files it wrote back and asks the human, instead of leaving a dirty worktree that the daemon waits on forever; a branch with a fragment but no changed crate is refused the same way.
- [agent-runtime] Existing history databases retain their log entries when upgraded to record release commits and automatic release conflict resolutions.

### Configuration
- [agent] changed: `[repos.NAME.release]` (default: absent, disabled) — enabling the table now makes the daemon write releases before the merge gate for per-item teams; `whatsnew`, `fragment` and `tags` keep their existing meanings and have no defaults.
- [agent-core] new: [repos.NAME.release] whatsnew, fragment, tags (no default; the table is off when absent) — the harness owns the versions and the WhatsNew file of the repository's per-item PRs.

## agent 0.249.0 · agent-core 0.226.0 — 06.12.2026 — PR #628

### New features
- [agent] [agent-core] A round whose code was committed before its failing test goes back to the team before review.

### Bug fixes
- [agent] [agent-core] A review or a taken-over task is no longer given to an agent that still holds a waiting task in another team.
- [agent] [agent-core] Items that the description of a merged pull request lists as done close with it, also when nobody had started them.

## agent-core 0.225.0 — 06.12.2026 — PR #627

### Enhancements
- [agent-core] Added the resolver for merge conflicts in the files the release owns (versions, `Cargo.lock`, WhatsNew); not used by the daemon yet.

## agent 0.248.0 · agent-core 0.224.0 · agent-runtime 0.182.0 — 06.12.2026 — PR #623

### New features
- [agent] [agent-core] A repository can have a `[repos.NAME.release]` table. For a per-item team's pull request the harness then asks for the WhatsNew lines in a fragment file (`changes/next.md`), checks its form and its crate tags against the crates the PR changed, and refuses a PR that edits the versions, `Cargo.lock` or the WhatsNew file itself. Nothing writes the release yet; that is the next part, so the table stays off by default.
- [agent-core] The pure edits of a release: raising a crate's version in its manifest and in `Cargo.lock`, and writing a WhatsNew entry in the repository's tag order.
- [agent-core] [agent-runtime] The decisions and git calls the merge of such a PR needs: when to make the release commit, when to revert it after the base moved, and which commits and files belong to the harness.

### Configuration
- [agent-core] new: `[repos.NAME.release]` `whatsnew`, `fragment`, `tags` (no default; the table is off when absent) — the repository's WhatsNew file, the fragment a per-item PR carries its lines in, and the order of the crate tags.

## agent 0.247.0 · agent-core 0.223.0 — 06.12.2026 — PR #624

### Bug fixes
- [agent] [agent-core] A coordinator that proposed to split an item that had not started yet stopped the whole daemon, and the daemon stopped again at every start. Such a `SPLIT:` is now refused and the coordinator is told to propose it once the item's round is open; a saved proposal that cannot be used is dropped, and the daemon goes on.

## agent 0.246.0 · agent-core 0.222.0 · agent-runtime 0.181.0 — 06.12.2026 — PR #620

### Bug fixes
- [agent] [agent-core] [agent-runtime] A lead that rewrote commits it had already pushed is no longer stuck at "remote has diverged": the harness puts its work back on top of the pushed branch and publishes it.
- [agent] A lead that changed the tree of a commit it had already pushed still gets a refusal, now with its own message that says to put the rewritten commits back on top of the pushed head and never to force-push.

### Enhancements
- [agent] [agent-core] The lead and developer prompts now say never to rewrite commits that were already pushed.

## agent 0.245.0 — 06.12.2026 — PR #617

### Bug fixes
- [agent] A member that finished every step of its plan is no longer reported as stuck, and a stuck member is announced to you once per item.

## agent 0.244.0 · agent-core 0.221.0 — 06.12.2026 — PR #616

### Bug fixes
- [agent] [agent-core] The correction of a fix response no longer asks about findings it then refuses as unknown.
- [agent] [agent-core] Your answers are no longer refused as written by the agent when its run only read the questions file.

## agent 0.243.0 · agent-core 0.220.0 · agent-runtime 0.180.0 · agent-web 0.136.0 — 06.12.2026 — PR #615

### Bug fixes
- [agent] Two teams started in the same second no longer clash on their IDs: the second `agent run` is no longer refused with "the new team does not fit the state".
- [agent] agent run prints the team as it was started: a round a member opened in the meantime is no longer listed as one the team starts with.
- [agent] [agent-core] agent status no longer says a round waits at its provider while its task still runs.
- [agent-runtime] The prompt and the configuration files of a run are written whole: a CLI that reads one early no longer finds it empty.
- [agent-runtime] On a busy machine the history no longer loses what a run changed: git gets 15 s instead of 2 s. The warning about lost history records now has a time and the event `history_record_incomplete`.

### Enhancements
- [agent-web] The dashboard's tests no longer fail on a busy machine: each server keeps its own port, and the answer form's deadline is tested on a real clock.

## agent 0.242.0 · agent-core 0.219.0 — 05.12.2026 — PR #614

### Bug fixes
- [agent] [agent-core] A crate's required version raise is no longer sent to you as a change of a protected file.
- [agent] [agent-core] A reviewer whose account is held for longer than the wait limit is replaced at once: the review no longer waits days for the quota.

### Configuration
- [agent] [agent-core] changed: `[replacement] limit_wait_minutes` (default `60`) — also limits how long a queued or paused reviewer waits for an account hold before another provider takes its review.

## agent 0.241.0 — 05.12.2026 — PR #613

### Bug fixes
- [agent] A merge conflict that waited for you clears when the lead resolves it itself: the pull request is merged instead of waiting for an answer that is no longer needed.

## agent 0.240.0 — 05.12.2026 — PR #612

### Bug fixes
- [agent] A task you paused stays paused after a restart of the daemon, also when its last run hit a provider limit.

## agent 0.239.0 · agent-runtime 0.179.0 — 05.12.2026 — PR #611

### Bug fixes
- [agent] [agent-runtime] When a merged pull request carries the work of other items of the team, those items close with it: no new round and no empty pull request for them.

## agent 0.238.0 · agent-core 0.218.0 — 05.12.2026 — PR #608

### Bug fixes
- [agent] [agent-core] An answer such as "ok — a) go on as it is" to the question about a plan now means a), instead of sending the run back once more.

## agent 0.237.0 · agent-core 0.217.0 · agent-runtime 0.178.0 — 05.12.2026 — PR #600

### New features
- [agent] [agent-core] In a per-item team the harness merges one approved PR per repository at a time: the one approved first (the lower number when two were approved together), across all per-item teams of the repository. The others wait for the next look, and `merge_queue_next` is logged with the repository, the PR and how many wait. Integration teams are merged as before.
- [agent] [agent-core] Before it merges an approved per-item PR, the harness merges the base into the PR's branch itself, pushes that merge, runs the gate on the new head and merges exactly what passed. Nobody is asked to bring the branch up to date; `merge_base_updated` is logged with the old and the new head. While the holder works or has changes in its tree nothing is merged. GitHub is asked to merge exactly the head the gate passed on. A base that does not merge cleanly goes to the conflict flow with the holder, and the branch is left as it was.
- [agent] [agent-core] If the gate fails after the base merge, the item goes back to its holder with the failed steps (`prompts/harness/pr/base-gate-failed.md`), is fixed on the same branch and reviewed again; `merge_base_gate_failed` is logged. After three such send-backs the human is asked.
- [agent] [agent-core] [agent-runtime] An approval stays valid across the harness's own base merge only: a commit the holder adds after the approval, a merge of the base that carries a change of its own, or an approval whose reviewed head is not kept, sends the item back to review instead of being merged.
- [agent] [agent-core] The harness also refuses to merge the base into a branch that carries commits of another item or a merge of anything but the base (`publish_foreign_commits`); the human is asked.

### Bug fixes
- [agent] A gate that passed on a worktree that was not clean no longer makes the whole merge look fail; the human is asked.

### Enhancements
- [agent] The queue's choice (`merge_queue_next`) is logged when it changes instead of at every look, and a PR that waits for the human or for a conflict pass no longer holds the queue.
- [agent-core] [agent-runtime] The history database is upgraded to version 55 without losing history: it records the new events `merge_queue_next`, `merge_base_updated` and `merge_base_gate_failed`.
- [agent-core] The persisted item state can record that a fix pass was caused by a failed base gate (`base_gate_fix_passes`, empty in old state files, which load unchanged).

## agent 0.236.0 — 05.12.2026 — PR #605

### Bug fixes
- [agent] Answering a) to the question about a plan now counts the run as done at once, as the question says: no new run is started, and the lead is told.
- [agent] An answer that a run of the team writes into any question the harness asked you (plan, tiers, split, last step, publication) is refused and the file put back, as for the checks.

## agent-web 0.135.0 — 05.12.2026 — PR #606

### New features
- [agent-web] The start page shows **Running now** above the current teams: every model at work, its model name, its task and the whole command it is running, never cut; it refreshes every 2 seconds.

## agent 0.235.0 · agent-runtime 0.177.0 — 05.12.2026 — PR #602

### Bug fixes
- [agent] [agent-runtime] The harness no longer writes its own question over an agent's questions file of the same number: that file is kept as `questions-<n>.set-aside-<k>.md` beside it.

## agent 0.234.0 — 05.12.2026 — PR #601

### Bug fixes
- [agent] A run that writes its questions file but ends with DONE or SLEEPING now has its questions put to you instead of losing them, and a lead that does not put the checks question when woken for it has it put to you at the end of that run, without being woken twice more.

## agent 0.233.0 · agent-core 0.216.0 · agent-runtime 0.176.0 — 05.12.2026 — PR #598

### Enhancements
- [agent] [agent-core] [agent-runtime] In a per-item team the harness refuses to publish a branch that carries another item's commits or a merge of anything but the base, and the agent's git refuses such a merge at once.

## agent 0.232.0 · agent-core 0.215.0 · agent-runtime 0.175.0 — 05.12.2026 — PR #595

### Enhancements
- [agent] [agent-core] A team in the per-item mode gives each agent one open item at a time, sends the fix of a PR to the agent who made it, and tells the coordinator not to merge members' branches.
- [agent-core] Members and coordinators in per-item teams keep their open item through review and approval before taking another.
- [agent] [agent-core] Review fixes in per-item teams stay with the item's holder on its existing pull request branch, including after an agent handover.
- [agent-core] The next item of a feature in a per-item team waits for its predecessor to merge, also under `--no-merge`.
- [agent] In per-item teams the coordinator is not woken again when a member's item waits, a `DELIVERED: #N` claim is refused, and no send-back for an unjoined branch is made.
- [agent] [agent-core] [agent-runtime] Per-item teams get their own role, assignment, context, team-items, lead-briefing and finished-member texts; integration teams keep the old ones.
- [agent] Debug decisions explain per-item holder retention, fix routing and the wait for a predecessor's merge.

## agent 0.231.0 — 05.12.2026 — PR #592

### Enhancements
- [agent] A team in the per-item publication mode now opens one pull request for each finished item, from the item's own branch. The mode is still off by default and not to be used yet; nothing changes for other teams.

## agent 0.230.0 · agent-core 0.214.0 · agent-runtime 0.174.0 — 05.12.2026 — PR #594

### Bug fixes
- [agent] [agent-runtime] A pull request now lists the items whose work its branch carries as equivalent commits, not only as merged branches.
- [agent] [agent-core] A member's item whose work went into main with another round's pull request is closed as merged with it; the lead is no longer sent back and held for you with nothing to publish.

## agent 0.229.0 · agent-core 0.213.0 — 04.12.2026 — PR #587

### Bug fixes
- [agent] [agent-core] A member the harness closed as taken over by its lead no longer shows its round as waiting for you to resume it.
- [agent] `agent resume` of a team no longer restarts reviewers whose review is finished or a member its lead took over.
- [agent] A reviewer replaced during its pause is closed and no longer restarts when its pause ends.
- [agent] Two rounds whose branches point at the same commit are published as one pull request, not two.

## agent 0.228.0 · agent-core 0.212.0 — 04.12.2026 — PR #585

### Configuration
- [agent] [agent-core] new: `[repos.NAME] publication` (default `"integration"`) — `"per-item"` will publish every item of a team as its own pull request; do not set it before the version that completes it says so.

## agent 0.227.0 · agent-core 0.211.0 — 04.12.2026 — PR #584

### Bug fixes
- [agent] [agent-core] A round whose task you paused with `agent pause` no longer says it waits for an answer of the human: `waits for you to unpause task-20261204-074919-a68c (paused at 13:22)`, also after a restart of the daemon.

## agent 0.226.0 · agent-core 0.210.0 · agent-runtime 0.173.0 — 04.12.2026 — PR #574

### Bug fixes
- [agent] A merged pull request no longer removes the build directory of a lead that still leads other open rounds of its team; it is removed with the team's last round.
- [agent] [agent-runtime] When the daemon is told to stop, it no longer waits for GitHub calls and their retries; the steps they were for are tried again after the next start.
- [agent] A member that reported DONE with a passing gate at its tip is no longer failed by `round_minutes` when a message wakes it while it waits for its lead.
- [agent] [agent-core] [agent-runtime] A member the harness stopped because it ran outside every open round is resumed when its team gives it the next item; a member you stopped with `agent stop` stays stopped. This also holds after a restart of the daemon, also when the notice file cannot be changed.

## agent 0.225.0 · agent-core 0.209.0 · agent-runtime 0.172.0 — 04.12.2026 — PR #577

### New features
- [agent] [agent-runtime] `agent log --calls` prints the git, agentbus and GitHub calls the daemon made, one line each, oldest first, with time, tool, operation, task, code, outcome, duration and arguments; a failed call adds the first line of its stderr. It takes `--task`, `--run`, `--since`, `--until`, `-n`, `-f`, `--utc` and `--json`, and conflicts with `--round`, `--team`, `--show`, `--grep`, `--level`, `--event` and `--reminders`.
- [agent] [agent-core] `agent log --round R --show calls` prints the calls of the round's tasks, from the round's opening to the round's close; a round still open has no end.
- [agent] [agent-runtime] `agent debug --task` adds `calls.jsonl` with the newest 500 calls of the task, and says their number in the facts and in `SUMMARY.md`.

## agent 0.224.0 · agent-runtime 0.171.0 — 04.12.2026 — PR #582

### Enhancements
- [agent] [agent-runtime] Looking at an unchanged pull request no longer recomputes its commits and changed files: the daemon remembers them per commit until it restarts, which makes it and the test suite much lighter.
- [agent] Looking at an unchanged pull request no longer recounts its size or relists its files: the daemon remembers them per commit until it restarts.

## agent 0.223.0 — 04.12.2026 — PR #579

### Bug fixes
- [agent] A lead that ends DONE is no longer sent back, and held for you, for an item a member is still doing; it waits for the member's delivery.
- [agent] agent say to a lead held for you after its send-backs now ends the hold and wakes the lead.

## agent-runtime 0.170.0 — 04.12.2026 — PR #573

### New features
- [agent-runtime] The history now records every GitHub API attempt the daemon makes in `outside_calls`, one row per attempt (a retry is its own row): the method and path, the HTTP status, the response body and the request body, with the same redaction and cut as the git calls. The base URL, the token and the headers are never recorded.

## agent-web 0.134.0 — 04.12.2026 — PR #572

### New features
- [agent-web] The Stats page charts the input tokens of the first model call as the CLIs reported them: per role and day, the average over the runs that have a value, with how many of the role's runs had one (for example `35000 / 2 of 3 runs`). The role and CLI filters apply to it.

## agent 0.222.0 · agent-core 0.208.0 · agent-runtime 0.169.0 — 04.12.2026 — PR #563

### New features
- [agent] [agent-runtime] The history now records every daemon git call and agentbus subcommand, with arguments, scope, outcome and bounded, redacted output, even at the default log level.

### Configuration
- [agent-core] new: `[log] call_output_bytes` (default `4096`, range `0`–`65536`) — bytes kept from each output of a daemon call; `0` keeps only arguments and full output lengths.
- [agent-core] new: `[log] calls_keep_days` (default `14`, range `1`–`365`) — days to keep daemon calls, including those of open rounds.

## agent-core 0.207.0 · agent-web 0.133.0 — 04.12.2026 — PR #570

### New features
- [agent-core] [agent-web] The Stats page also charts the sections of the prompts by local day: the eight largest sections of the range, and the rest as "Other" (their characters per run that holds one of them), and a card with a characters and an estimated-tokens chart for each of the 24 largest sections, for example "The plan of steps". The role and CLI filters apply to them too; a section keeps its colour when a filter is set.

## agent-web 0.132.0 — 03.12.2026 — PR #566

### New features
- [agent-web] The Stats page (`/stats`) charts average prompt size per role by local day, separately in characters and estimated tokens. Filter by days, role and CLI; hover over a day or open its table to see the average, run count and longest prompt. Closed days stay cached, and the current day refreshes at most once per minute.

## agent 0.221.0 · agent-core 0.206.0 · agent-runtime 0.168.0 — 03.12.2026 — PR #561

### Bug fixes
- [agent] A step check that the busy test lock refuses (`another tests are running now`) is no longer judged failed: it runs again after 30 seconds, at most 20 runs (10 minutes in all). When the 20th run is refused too, the step is judged failed with the reason `the test lock stayed busy for 10 minutes`. Any other failure is judged at once, as before.
- [agent-core] [agent-runtime] New log event `plan_check_lock_busy` records each refused attempt, with `task`, `step` and `attempt`. The history moves to version 51 to store it; an older history is migrated on the first start, keeping its rows.
- [agent] When a pull request of the lead's branch merges, each member that finished on another open round is reported to the lead once again, waking the lead for the waiting work.
- [agent] [agent-core] An idle round whose member finished while a pull request of the lead's branch is in review or approved now waits for that pull request to merge (`waits for the merge of PR #<n> on the lead's branch`), instead of seeming to wait for the lead.

## agent 0.220.0 · agent-core 0.205.0 — 03.12.2026 — PR #562

### Bug fixes
- [agent] [agent-core] A lead sent back because its fix answer `FINDING n: FIXED` has no commit may correct that answer in the same fix pass (for example `FINDING n: EXPLAINED <why>`); the corrected answer is read and the round goes on to its review instead of asking you. A repeated `FIXED` in the same pass no longer fails as an unknown number.

## agent-runtime 0.167.0 — 03.12.2026 — PR #560

### Enhancements
- [agent-runtime] The history reader can list the runs that started in a time range with their prompts, roles and CLI kinds, and their recorded usage, oldest first. Nothing changes for the daemon or the CLI yet; the `/stats` page will read it.

## agent-core 0.204.0 — 03.12.2026 — PR #556

### Enhancements
- [agent-core] A new prompt statistics module counts the characters of a prompt per Markdown section and per day (runs, characters, longest, per role, per CLI kind and per section), with an estimate of the tokens (characters divided by four). Nothing changes for the daemon or the CLI yet; the `/stats` page will read it.

## agent 0.219.0 — 03.12.2026 — PR #558

### Bug fixes
- [agent] A member or worker that started working with no round of its own while its team had an open round is no longer stopped when a daemon restart resumes it. Before, the restart left it `stopped`, its work sat in its worktree, and only `agent resume` brought it back.

## agent 0.218.0 · agent-core 0.203.0 — 03.12.2026 — PR #554

### Bug fixes
- [agent] A member woken by a message while its item waits for review or merge now runs for the round its earlier run recorded while that round is open, instead of being stopped outside every round; a round that has closed still stops the run.
- [agent] [agent-core] A run stopped with no round of its own is told with a notice of its own, and `run_outside_round` logs `rounds=none` instead of the empty value.

## agent-web 0.131.0 — 03.12.2026 — PR #549

### New features
- [agent-web] `/task/<id>` opens with what the task is: its short description in bold, the part of its brief before the first heading, and the whole task list in a fold "Whole task list".
- [agent-web] The Branch fact of a task page links to the diff page (`/diff/<id>`) when the worktree of its newest run is on disk. When origin has the branch, an "on GitHub" link points to the GitHub comparison with `main`.
- [agent-web] The Worktree size fact on a task page shows the size of the task's worktree, as the worktrees page does: `(measuring…)` while the first measurement runs, `(not on disk)` when the directory is gone, and `none` for a task that has not run. The page does not wait for the measurement.
- [agent-web] The task page has a folded `Log` below its runs. Opening it shows `agent log --task <id> -n 100000 -f` and follows the new lines while the fold stays open; closing it, or leaving the page, stops the log. At most four logs follow at once: a fifth one waits with a 503 answer (`too many logs followed, close one`) until one closes.

## agent 0.217.0 — 03.12.2026 — PR #552

### Bug fixes
- [agent] A conflict pass that preserves the approved work and passes its gate is pushed for another merge attempt even when `main` moved again. A repeated conflict starts the next pass while passes remain; unchanged or rewritten tips still require your answer.

## agent 0.216.0 — 03.12.2026 — PR #550

### Bug fixes
- [agent] A member's round clock leaves out the wait after reporting DONE until its next run, so a late message from the lead no longer stops it for time spent waiting for publication.

## agent 0.215.0 — 03.12.2026 — PR #548

### Bug fixes
- [agent] After a restart with many idle teams, each scan attempts at most three removals, the idlest untried teams first. Refused teams take turns retrying so they cannot block other teams. The remaining teams wait for later scans, shortening the time that `agent status` and other decisions wait for cleanup.

## agent-web 0.130.0 — 03.12.2026 — PR #547

### Enhancements
- [agent-web] Team item numbers link to the member or worker task working on them, or to their newest round. Each item row also has its own anchor for direct links.

## agent 0.214.0 · agent-core 0.202.0 · agent-runtime 0.166.0 — 03.12.2026 — PR #541

### Bug fixes
- [agent] [agent-core] The first plan of a task's next item (or the next part of a split item) is judged as a first plan: it is no longer sent back three times for the steps of the item before and then handed to you. The send-backs already spent and a "go on" you gave in the item before start again from zero, so the plan of the third item is judged again.
- [agent-core] A step restored to its original title after a send-back for renaming it is no longer reported as renamed again: a step is renamed only when no earlier version of the item gave its ID that title.

### Enhancements
- [agent] [agent-runtime] The prompt of the first run for another item says that the plan of the item before is closed and that `.agent/plan.md` is written anew; the plan rule says that a step is never deleted or given another ID within one item.

## agent-web 0.129.0 — 03.12.2026 — PR #544

### New features
- [agent-web] The start page shows five gauges above Current teams — Rounds, Teams, Tasks, Models and Worktrees: each
  is a small speedometer with the number of its menu badge against a scale (for example `2 of 7` tasks of the open
  teams), links to its page and refreshes live.

## agent-web 0.128.0 — 03.12.2026 — PR #539

### New features
- [agent-web] Answer dashboard questions with recommended options or your own text. Allowed Tailscale logins submit through the daemon; refusals keep the form filled for correction.
- [agent-web] The questions list refreshes by itself when the state changes; a form you are filling in keeps your choices and text until its file is answered.
- [agent-web] When an answer cannot be sent (nothing chosen for a question, the file already answered, the daemon not running, a login that may not answer), the reason appears in the form above the button.

## agent 0.213.0 — 03.12.2026 — PR #540

### Bug fixes
- [agent] `agent remove` and the removal of idle teams no longer refuse a finished team whose worktrees the cleanup after a merge has already deleted ("no worktree survives to reach its local branches"): its branches are reached through another worktree of the same repository, bundled when unmerged and deleted, and the team leaves `agent status` and the dashboard.

## agent-web 0.127.0 — 03.12.2026 — PR #538

### Enhancements
- [agent-web] Every dashboard page shows the ms-ai-agents robot as its browser-tab icon.

## agent-web 0.126.0 — 03.12.2026 — PR #537

### New features
- [agent-web] Every dashboard POST requires an allowed Tailscale login and an Origin matching the request Host. Allowed requests to `POST /answer/<task>/<number>` return `501 not implemented` until answering is added. Pages remain open for reading and show `signed in as <login>` for allowed accounts.
- [agent-web] The navigation menu shows round blue count badges next to Teams (open teams with a running task), Tasks (running tasks of open teams, workers included), Rounds (open rounds of open teams), Models (distinct running agents), Worktrees (worktrees of running tasks) and Instances (answering hosts). Zero badges stay hidden, the badges stay visible on the icons when the menu is folded, and the Questions badge stays red. When `state.json` cannot be read, the counts that come from it show `?` instead of a zero.

### Enhancements
- [agent-web] Task states and team activity words now share one colour across every dashboard page in both light and dark themes: green for `running`, red for `stopped` and `failed`, orange for `questions` and `asking`, blue for `done`, yellow for `paused`, and the body text colour for `queued` and `waiting`.
- [agent-web] On `/rounds` and each round page, a merged outcome links to its pull request when the repository is known.
- [agent-web] On `/teams`, each item count above zero links to the team's items table; zero counts stay plain text.

### Configuration
- [agent-web] changed: `[web] allowed_logins` (default `[]`) — the logins that may answer questions on the dashboard; an empty list turns answering off.

## agent 0.212.0 · agent-core 0.201.0 · agent-runtime 0.165.0 — 03.12.2026 — PR #535

### New features
- [agent] A checks answer that a run of the team wrote itself (`**ANSWERED**` and `allow` saved into the questions file by an agent) is refused: it is not taken, the file is restored to the text the harness asked, and the human is told which run wrote it and how. Only the human's answer counts (`agent answer`, the dashboard, or the file saved by the human). Logged as `questions_self_answered`.
- [agent] A run that reports `STATUS: EXCLUDED` while the bus does not show the member as excluded ends with no status instead of `Done`, and logs `excluded_not_on_bus`. A run of a non-member task (solo, reviewer, investigator) that reports `STATUS: EXCLUDED` also ends with no status.
- [agent-core] The new log events `questions_self_answered` and `excluded_not_on_bus` (both warn).

### Bug fixes
- [agent-core] The `STATUS:` line of an agent's final message is also read after a list, quote or heading mark: `- STATUS: DONE`, `> STATUS: DONE` and `## STATUS: DONE` give `DONE`, as `- **STATUS:** DONE` does.

### Enhancements
- [agent] When the harness asks the checks, it also keeps the asked text in `questions-N.asked.md`, the time of the ask in `questions-N.checked-since` and, once the run that put the questions was looked at, `questions-N.run-judged` in the task's directory.
- [agent-runtime] The history database is migrated to version 50: the `daemon_logs` table accepts the two new events.

## agent-web 0.125.0 — 03.12.2026 — PR #534

### New features
- [agent-web] The start page lists the lead shifts going on: each lead task with the time it has worked of its limit, the same numbers `agent status` shows, for example `1h55m of 2h worked`. Shifts are off with `lead_shift_minutes = 0`, and the section says so.
- [agent-web] Within the last ten minutes of a shift the start page says `planned: hands over at <time> to <agent>` with the agent the daemon would pick, `planned: no free agent`, or `no agent chosen yet` while the lead's round has no pull request; once the limit is reached it says `due now`.

## agent-web 0.124.0 — 02.12.2026 — PR #533

### Enhancements
- [agent-web] A command a model ran is shown in a monospace font, white on black, in "Current model actions" on `/` and on the team pages.

## agent-web 0.123.0 — 02.12.2026 — PR #530

### Enhancements
- [agent-web] An opencode model without a live reading shows `pay per use, no 5h/7d windows` on `/models` and `/model/<name>` instead of `5h —, 7d —`.

## agent 0.211.0 · agent-core 0.200.0 · agent-runtime 0.164.0 — 02.12.2026 — PR #528

### New features
- [agent-runtime] A commit that got past the commit guard (`git commit --no-verify`, `git -c core.hooksPath= commit`, a cleaned environment) is found when the run ends: every commit of the run is judged again, and each one that edits a frozen test is logged as `commit_guard_bypassed` (with `task`, `run`, `commit` and `paths`) and listed in `commit-guard-bypassed` in the run's directory. Nothing is reverted; the checks before the review still send the round back.
- [agent-core] [agent-runtime] A run that starts without a working guard (`disabled`, `no_binary` or `no_hooks`) logs `commit_guard_off` once as a warning and leaves the note `commit-guard-off` in its run directory; `no_binary` also covers an `agent` file that is not executable, and for `no_hooks` the note and the log line carry the error.
- [agent] `agent status <task>` says it under its `context:` line: `commit guard: off in the last run (no_binary: /path/agent)` or `commit guard: 2 commit(s) past the guard in the last run: 86a69aa crates/a/tests.rs, ...`. A task whose newest run left no note shows nothing new.
- [agent-runtime] Every call of a run's `commit-msg` hook leaves a line (`guard 86`, `skipped other-repo` or `skipped no-agent`) in `commit-guard-calls` in the run's directory, as evidence when a commit gets past the guard.

### Bug fixes
- [agent] A solo task whose plan does not read is now told so on the bus at once, once for the same text, as a member of a team is; before it learned it only when it said DONE.
- [agent-runtime] The size of a round and of the published pull request leaves out the files the repository's `[checks] test_paths` names, so a sibling `a_tests.rs` is no longer counted as code.

### Configuration
- [agent-runtime] changed: `[repos.NAME.checks] test_paths` (default `[]`, unchanged) — the example now lists `"*_tests.rs"`, and the size count of a round leaves out what the list names. **Action:** add `"*_tests.rs"` to your own `agents.toml`.

## agent-web 0.122.0 — 02.12.2026 — PR #527

### New features
- [agent-web] A new page `/diff/<task>` shows what the branch of a worktree changed since `main`: the list of files with their counts, then the patch with added lines on green, removed lines on red. A patch over 2 MiB is cut and says so.
- [agent-web] Each branch on `/worktrees` and in the worktrees of `/info` has a `diff` link to that page and, when the branch is pushed, a `GitHub` link to its comparison with `main`. A detached worktree has no links.

### Enhancements
- [agent-web] The branch name on `/worktrees` is plain text now: the link to GitHub moved to the `GitHub` link beside it.

## agent 0.210.0 — 02.12.2026 — PR #526

### Bug fixes
- [agent] A team member that reported its item done and then slept again after a message is no longer taken for stuck: it is not woken, its lead is not told and you get no "stuck" notice while the lead takes its work in. A member whose work the lead sends back is still watched as before.

## agent-web 0.121.0 — 02.12.2026 — PR #524

### New features
- [agent-web] The start page has a `Current pauses` section, between the current teams and the current model actions. It lists each account whose pause or hold has not ended, with its reason and the agents of the account, and each paused task with what keeps it waiting: its account's pause or hold, or `paused by the human`. It refreshes with the teams.

## agent 0.209.0 · agent-core 0.199.0 — 02.12.2026 — PR #523

### Bug fixes
- [agent] [agent-core] An agent or investigator renamed or removed in `agents.toml` no longer stays on `agent status` as "refused by their provider": the daemon forgets such refusals when it starts.

## agent-core 0.198.0 — 02.12.2026 — PR #521

### Enhancements
- [agent-core] A team member whose work runs into tests it may not change now asks you at the first run that shows it, with the failing tests, instead of measuring the conflict until its round runs out of time.

## agent 0.208.0 · agent-core 0.197.0 · agent-runtime 0.163.0 — 02.12.2026 — PR #522

### New features
- [agent] [agent-core] [agent-runtime] Nothing runs that `agent status --running` does not show: the daemon starts no run of a task that is in no open round, and stops one that goes on after its round closed. The coordinator may run to plan rounds; teams with no round history keep their earlier behavior, and investigators inherit their requester’s eligibility. An itemless open round covers every non-reviewer task. Idle members and workers may run once to become available while a round remains open; that first run stops when the last round closes. The task becomes `stopped`, its work stays on its branch, you get one notification, and the log has one `run_outside_round` record with the task, team, agent, rounds and `start` or `running`.
- [agent] [agent-core] `agent resume` of a task that was stopped for having no open round stops it again at once and says so: `task task-20261125-011514-t9vs has no open round: it was stopped again`. The extra reply is negotiated before the command is sent; older clients keep the usual reply. Notice suppression survives daemon restarts and resets only after an actual run inside an open round.

## agent 0.207.0 — 02.12.2026 — PR #519

### Bug fixes
- [agent] `agent status --running` shows teams with running tasks even without an open round. It prints `no open round` for such a team and marks each running task outside all open rounds with `, outside an open round`.

## agent-runtime 0.162.0 · agent-web 0.120.0 — 02.12.2026 — PR #516

### New features
- [agent-runtime] [agent-web] The daemon logs page (`/demon-logs`) shows the daemon's log records, newest first, 200 a page: `/demon-logs?level=warn&q=bus` keeps warnings and errors that contain `bus`, and `Older` goes to the page before. A repeated record shows `×3`, the level has a colour, the team and the task are links, and the newest page refreshes by itself every 2 s. Until now the page was a placeholder.
- [agent-web] The dashboard refreshes by itself: when `state.json` changes, the current teams and the questions show the change within a few seconds, and the live blocks reload every 2 seconds, without a reload of the page.
- [agent-web] A dot in the top bar shows the live connection: green when the page is connected, grey with `reconnecting` while it is not.

### Enhancements
- [agent-web] Stopping the dashboard server no longer waits for connected browsers: the open live streams end first, and a browser that has stopped reading holds the shutdown for at most 5 seconds, after which its connection is closed.
- [agent-web] The dashboard now writes its warnings to standard error, where the service manager keeps them; for example `state.json changes are not seen` when the file watch cannot start (the pages then refresh on their ticks only); the warning names the system's reason, such as `Permission denied`.

## agent-web 0.119.0 — 02.12.2026 — PR #514

### New features
- [agent-web] The info page lists each worktree of a repository with its size, largest first, with their count and total.
- [agent-web] A team's page shows the current model actions of that team.
- [agent-web] On the worktrees page a branch that is on GitHub links to its comparison with `main`.

### Enhancements
- [agent-web] Sizes on the worktrees and info pages are shown as `KiB`, `MiB` or `GiB` instead of raw bytes.
- [agent-web] Smaller text (14 px), table headings on one line, and the model actions in a monospace font.

## agent 0.206.0 · agent-core 0.196.0 — 02.12.2026 — PR #513

### New features
- [agent] [agent-core] `agent status --task` lists the shares of each item under its parts, one line per share in the order they were opened, for example `    share 1.1#2  given to claude-haiku 14:10 (reminded)`; the states are waiting, given (with `(reminded)` after the reminder), answered, returned (with the reason in brackets) and dropped.
- [agent] [agent-core] Status replies carry the shares of each team in protocol 11. A status command asks a daemon that speaks protocol 11 for them after its protocol-8 answer; an older daemon, or an older client, gets the status as before, without the shares.

## agent 0.205.0 · agent-core 0.195.0 — 02.12.2026 — PR #505

### New features
- [agent] [agent-core] A member that does a share writes its answer to `share-<item>-<n>.md` in its task directory and ends its final message with `SHARE: <item>#<n>`. The daemon passes the answer to the holder of the item, in a chat that names the file; when no one holds the item (for example while it is in review), the coordinator gets it. If the line is there but the file is missing, empty, not text or longer than 96 KiB, the member is told once and the share stays open. An answer for a share that is not given to its member, or is given to another task, is refused and logged as `request_refused` at `warn`.

## agent 0.204.0 — 02.12.2026 — PR #512

### Bug fixes
- [agent] A queued task whose agent is busy in another team is handed to a free agent of its tier after `busy_after` also when the harness took it over before; until now one earlier takeover used up `[replacement] replacements` and the task waited until the other team let its agent go.

### Configuration
- [agent] changed: `[replacement] replacements` (default `1`) — limits only the takeovers of tasks whose runs went bad; busy hand-overs no longer count against it.

## agent-runtime 0.161.0 · agent-web 0.118.0 — 02.12.2026 — PR #510

### New features
- [agent-web] The dashboard has a page `/info`: the versions of this build's four crates (`agent-web`, `agent-core`, `agent-runtime` and `agent`, the last read from its manifest when the dashboard is built; the version of the running daemon is not shown, since the daemon writes it nowhere the dashboard reads), every repository whose worktrees are on disk with its path, the size of its `.git` directory and its local branches, newest first, and what GitHub says of it: its remote branches and open pull requests. GitHub is asked once a minute per repository; a missing token or a GitHub that does not answer is one line on the page, and the page still answers 200. A repository that git cannot read shows one line in its place; the others are still shown.
- [agent-runtime] The GitHub client lists the open pull requests and the branches of a repository, every page of each.

## agent-web 0.117.0 — 01.12.2026 — PR #507

### New features
- [agent-web] The dashboard has a page `/instances`: this host's name, uptime, load, CPU use (from two readings one second apart, taken by a background task), memory and swap, the size of `AGENTS_HOME` and every mounted file system that is not virtual (the desktop's `fuse.portal` and file systems with no blocks are left out), with its size, use and free space. The size of `AGENTS_HOME` is measured in the background and cached for five minutes; the page says `measuring` until the first measurement is there.

### Bug fixes
- [agent-web] `agent-web` now stops on SIGTERM or SIGINT after it has answered the requests in flight, and the CPU sampler of the `/instances` page starts with the server and is waited for at that stop, so a failure of the sampler is reported instead of lost.

## agent-web 0.116.0 — 01.12.2026 — PR #502

### New features
- [agent-web] The dashboard has a Bus logs page (`/bus-logs`): the bus messages of the teams that are not closed and the agentbus log records, newest first, 200 a page; `?team=<id>` keeps one team. Times are shown in the machine's zone, teams link to their page and members to their model page, long messages wrap, and only the last 8 MiB of each file is read. A bus file that cannot be read is one error line above the lists.

## agent-core 0.194.0 — 01.12.2026 — PR #503

### Bug fixes
- [agent-core] A coordinator told that a member reported DONE now merges the member's branch into its own: the team rules no longer read as forbidding it, so the member's item is published instead of the coordinator being sent back with "the branch has no commit of its own".

## agent 0.203.0 · agent-core 0.193.0 · agent-runtime 0.160.0 — 01.12.2026 — PR #487

### New features
- [agent] [agent-core] A team's item can have shares: an indented `Share:` line under the item in the task list is a part of the item's work that a free member does. The daemon gives each share to a free member of the team, tells the member the share, the item and the file `share-<item>-<n>.md` it writes its answer to, and tells the holder of the item who does it. A member is reminded once after one period without an answer; a share that is not answered after two periods, or that no free member takes in one period, goes back to the holder. The answers themselves are not read yet. See [Shares of an item](README.long.md#shares-of-an-item).

- [agent] [agent-runtime] **Action:** the history database moves to version 47 by itself, and an older version of the daemon refuses a database of version 47: do not start an older version on this `AGENTS_HOME`. The daemon's log records the share steps: `share_given`, `share_reminded` and `share_dropped` at `info`, `share_returned` at `warn`, keeping the log IDs.

### Configuration
- [agent-core] changed: `[limits] share_answer_minutes` (default `60`, `0` gives no deadline) is read by the daemon now: the minutes a member has to answer a share, after which the share is reminded (one period) and returned to the holder (two periods).

## agent-web 0.115.0 — 01.12.2026 — PR #483

### New features
- [agent-web] The dashboard has a Models page (`/models`) listing every configured agent and investigator, the ones running now first, with CLI, model, tier, account, the task each works on now and its account's limits line. `/model/<name>` shows one agent's configuration without its arguments or any environment value, its account, its shifts and its last 20 tasks. An unknown name is a 404.
- [agent-web] The questions page `/questions` lists the questions files of the teams: unanswered ones first, newest first, then the answered ones. A file shows its task, team, number, time and status, and its text, open when it is unanswered.
- [agent-web] The Questions entry of the menu has a red badge with the number of unanswered questions files; it is hidden at zero and is read when a page loads (it does not update on an open page).

## agent 0.202.0 · agent-core 0.192.0 — 01.12.2026 — PR #499

### Bug fixes
- [agent] [agent-core] A questions file saved with `ANSWERED` on its last line, without the stars of `**ANSWERED**`, no longer waits in silence: the daemon still does not read the answers, but tells you in a notification which file it is and how to write the marker.

## agent 0.201.0 · agent-core 0.191.0 · agent-runtime 0.159.0 — 01.12.2026 — PR #492

### Bug fixes
- [agent] [agent-core] `agent gate` now refuses a task whose `.agent/plan.md` cannot parse, including a solo task, and gives the parser's line and reason. Fix the plan and run the gate again; the previous gate result is kept.
- [agent-runtime] History version 46 records `gate_plan_unreadable` warnings while preserving existing history. Older daemons refuse the upgraded history.

## agent 0.200.0 — 01.12.2026 — PR #497

### Bug fixes
- [agent] `agent status` no longer says `working` for a reviewer whose task is paused (for example by a quota), failed or stopped: its line, and its line in `agent status --investigators`, now say `paused`, `failed` or `stopped`.
- [agent] A queued task whose account is held at its `hold_at` no longer says `queued` (or `working` for a reviewer): it says `paused due to second-openai's 5h hold until 18:56`.

## agent-web 0.114.0 — 01.12.2026 — PR #493

### New features
- [agent-web] The dashboard has a page `/worktrees`: every worktree under the worktrees directory and every worktree the state names, with its task, agent, team, branch, last commit, last change, size on disk and whether the task is closed. A directory no task names is marked `orphan`. Running tasks come first.
- [agent-web] Sizes and times on `/worktrees` are measured in the background, one directory after another and at most every five minutes, and cached; the page shows the cached size and its age, `measuring` until the first measurement is there, and the kind of failure when a measurement fails. A file that disappears during a measurement is not counted, and git has a time limit of 30 s.

## agent 0.199.0 — 01.12.2026 — PR #496

### Bug fixes
- [agent] A daemon start no longer logs a false `bus_down` warning for every open solo team.

## agent 0.198.0 · agent-core 0.190.0 · agent-runtime 0.158.0 — 01.12.2026 — PR #495

### Bug fixes
- [agent] [agent-core] [agent-runtime] A round whose branch is behind a `main` that already raised a crate's version is no
  longer told to use a version `main` has: the version is raised from the newer of the branch's starting point and
  `main`'s tip (`main` at `0.6.0` → the round needs `0.7.0`).

## agent-runtime 0.157.0 · agent-web 0.113.0 — 01.12.2026 — PR #486

### New features
- [agent-web] `/tasks` lists the tasks of every team that is not closed, with their agent, role, state and last activity: the time the output of the task's runs last changed; active tasks first.
- [agent-web] `/task/<id>` shows one task: its facts, its whole plan with each step's state and the current step marked, its questions and its run records, newest first, 100 a page with `?before=<seq>`; an unknown task is 404 and a `before` that is not a number is 400.

### Enhancements
- [agent-runtime] [agent-web] The task page reads only the run records of its own task, a page at a time, instead of the whole history of its team.

## agent 0.197.0 · agent-core 0.189.0 — 01.12.2026 — PR #491

### Bug fixes
- [agent] [agent-core] A lead shift no longer hands a coordinator or solo task to an agent whose account is paused or held; it takes the next free agent, or the holder keeps the task when nobody is free. Before, the task could wait `queued` until the pause ended.

## agent-runtime 0.156.0 · agent-web 0.112.0 — 01.12.2026 — PR #485

### New features
- [agent-web] The start page shows the current model actions below the teams: one row per running run, with its team, round, item, agent, role, time, newest tool call and that call's result, newest first. The rows are also at `/fragment/current-actions`.
- [agent-runtime] [agent-web] The start page reads only the running runs and the newest tool call of each, so its refresh every two seconds no longer reads every run of the open teams with its prompt. When the history cannot be read, the block shows `history unavailable` with the reason, and the rest of the page still loads.

## agent 0.196.0 · agent-core 0.188.0 · agent-runtime 0.155.0 — 01.12.2026 — PR #482

### New features
- [agent] [agent-core] [agent-runtime] The checks before a review can hold a round to the version rule: with `versioned_dirs` set, a round that changes the code of a crate without raising its `version` by one minor (`0.5.3` to `0.6.0`), or raises a version and changes nothing else in the crate but tests, goes back to the team with the crate, the version it had and the version expected. The rule is off by default.

### Configuration
- [agent-core] new: `[repos.NAME.checks] versioned_dirs` (default `[]`, the rule is off) — the directories, as path patterns (`["crates/*"]`), whose crates' versions a round that changes their code must raise by one minor.

## agent 0.195.0 · agent-core 0.187.0 · agent-runtime 0.154.0 — 01.12.2026 — PR #480

### Bug fixes
- [agent] [agent-core] [agent-runtime] A message an agent sends to `human` on the bus now reaches you: each one is a notification, `Message from <agent> (<team>)` and its text (cut to 2000 characters), sent once, also across a restart of the daemon. Before, such a message stayed in the bus's log and nobody read it (#192). The team in the title is the only open team of the sender. A notification that cannot be written is sent at the next look, not lost. Messages written before this version are not sent.

## agent-core 0.186.0 — 01.12.2026 — PR #478

### Configuration
- [agent-core] new: `[limits] share_answer_minutes` (default `60`) — minutes a member has to answer a share of its item's work; `0` gives no deadline. Nothing reads it yet: the harness starts giving shares out in a later release.

## agent 0.194.0 · agent-core 0.185.0 · agent-runtime 0.153.0 — 01.12.2026 — PR #476

### Bug fixes
- [agent] [agent-core] [agent-runtime] A solo task that ends with `SPLIT: 1.1` is no longer dropped without a word: a solo task cannot split, so the daemon now logs `split_refused_solo` and sends you one notification for each task and item, saying to run the list as a team or answer the task. The run's end is handled as before.

### Enhancements
- [agent-core] A solo task is told in its prompt that it cannot split an item and should say in a questions file that an item is too big for one pull request.

## agent 0.193.0 · agent-core 0.184.0 · agent-runtime 0.152.0 — 01.12.2026 — PR #474

### Bug fixes
- [agent] [agent-core] [agent-runtime] A member or coordinator whose plan `.agent/plan.md` does not read (for instance `Check: exists /abs/path`) is told on the bus at the first checkpoint that finds it, with the parser's message and line, and no longer only when it says DONE (#460). It is told once for each text of the plan: the same text is not told again, a changed text that still does not read is, and the first unreadable checkpoint after a restart of the daemon tells once more. The log has a `plan_unreadable_told` record for each. A solo task is told at DONE as before.

## agent 0.192.0 · agent-core 0.183.0 · agent-runtime 0.151.0 — 01.12.2026 — PR #472

### Bug fixes
- [agent] [agent-core] [agent-runtime] A team on a task list without items that says DONE with commits on its lead's branch no longer closes in silence: the human gets a notification naming the branch and the number of commits, and the log has an `itemless_work_unpublished` record. The branch and the lead's worktree are kept; such work is still not published as a pull request.
- [agent] When git cannot count the commits, the notification says "an unknown number of" commits and the failure is logged as `git_call_failed`.

## agent-web 0.111.0 — 01.12.2026 — PR #458

### New features
- [agent-web] `/teams` lists every team with whether it is open or closed, the counts of its items by status, its newest open round, its members and its creation time: a moment of today as its clock, any other in full. A team is closed when its work is over: its items are done and its members are done, stopped or failed (an itemless team also needs its lead to have said `DONE`). Open teams come first and closed teams last.
- [agent-web] `/team/<id>` shows one team: its people with their roles, states and first unfinished task plan steps, every item of its task list with its status, description and pull request, and its rounds with their pull request (`local only` when none). A pull request links to GitHub and says `(draft)` when it is one. An unknown team is answered 404.
- [agent-web] The dashboard lists the current teams in activity order, with links to their team, coordinator task and GitHub pull request. Each row shows the newest open round's item and its holder's first unfinished plan step when available.
- [agent-web] The rounds page `/rounds` lists every round of the teams: open rounds first, then the closed ones, newest first, fifty to a page (`/rounds?page=2`). A row shows the round, its item, team, holder, start, duration, pull request and outcome.
- [agent-web] The round page `/round/<id>` shows the facts of one round, with links to its team, and its story as `agent log --round` prints it. An unknown round is a 404.

### Enhancements
- [agent-web] A state or history that cannot be read now gives the same `503` page on every dashboard page, with the reason and no path. Before, `/teams`, `/team/<id>` and the dashboard answered `500` and the rounds pages `503`.

## agent-core 0.182.0 — 01.12.2026 — PR #468

### Enhancements
- [agent-core] Groundwork for shares: the decision of what to do with each share at one look of a team (open, give, remind, return, requeue, drop) is in place. Nothing changes for the daemon yet; the harness starts giving shares out in a later release.

## agent 0.191.0 · agent-core 0.181.0 — 01.12.2026 — PR #469

### Bug fixes
- [agent] [agent-core] `agent run` refuses a task list with an item written as a heading (`## [ ] 1.1 Title`) or a bullet (`- [ ] 1.1 Title`), which was read as text and started a team with no work; it names every such line and creates nothing.

## agent 0.190.0 — 30.11.2026 — PR #465

### Bug fixes
- [agent] `agent status <task>`, `agent swap <task> <agent>`, `agent renew|stop|pause|say|resume <task>` no longer call a pool worker's task non-existent while its request is served. The answer is now "<task> is a worker's task (request H1 of claude-1): see `agent status --running`"; the exit code is the same.

## agent-core 0.180.0 — 30.11.2026 — PR #461

### Enhancements
- [agent-core] A team's state records each share of its items' `Share:` lines as waiting, given, answered, returned or dropped, and moves it only along the allowed transitions. Nothing is handed to members yet.
- [agent-core] **Action:** a state with shares cannot be read by an older version of `agent`; keep a backup of the state file before a downgrade. A state without shares reads as before.

## agent 0.189.0 — 30.11.2026 — PR #464

### Bug fixes
- [agent] A worker's request that ended `done` no longer leaves its job to be looked at for ever. Before, after a restart of the daemon the finished job came back and, with its worktree gone, logged a `git_call_failed` (`checkpoint_look`) warning every minute. Now the job ends with a `run_ended` checkpoint when the workspace is released, and a job whose worktree is gone is dropped at its next look with one `checkpoint_failed` warning.

## agent 0.188.0 — 30.11.2026 — PR #463

### Bug fixes
- [agent] A solo task is now told what happens to its requests to workers: a result, a failure, or a request given to another worker. Before, the bus refused these notices for a solo task (it is in no team on the bus) and the daemon dropped them with a `bus_down` entry; a solo task that waited for a worker's result was not woken either. It is now woken as for an investigator's answer.

## agent 0.187.0 · agent-core 0.179.0 — 30.11.2026 — PR #459

### Bug fixes
- [agent] [agent-core] A request to a worker for a step whose check is `reviewer` is now refused (`CheckRefused`, "step 1.2 is checked by the reviewer: do it yourself"), also when the request brings a command check of its own. Before, the worker took a step that only a reviewer can judge.

## agent-core 0.178.0 — 30.11.2026 — PR #456

### Enhancements
- [agent-core] The task list reads an indented `Share: TEXT` line inside an item as one share of that item.

## agent 0.186.0 — 30.11.2026 — PR #455

### Bug fixes
- [agent] A pool worker that only reads or runs commands for a request that names files no longer has its correct answer thrown away because it committed nothing: when it ends `STATUS: DONE`, the request's check passes and no named file is left uncommitted, its final message reaches the requester as a report.

## agent-core 0.177.0 — 30.11.2026 — PR #453

### Bug fixes
- [agent-core] An agent's plan prompt now says that `Check: exists PATH` takes a path from the repository's root. Agents wrote absolute paths there, and the daemon could not read their plan for the rest of the round.

## agent-web 0.110.0 — 30.11.2026 — PR #451

### Enhancements
- [agent-web] The dashboard menu folds to an icon rail on desktop and opens from a hamburger on phones, remembering the desktop choice. Pages reflow on rotation, follow the system's dark appearance and show small-screen tables as cards.

## agent-runtime 0.150.0 — 30.11.2026 — PR #450

### New features
- [agent-runtime] A Codex run now leaves its limit readings. Codex keeps them in its session file, not in its output, so after a
  run the daemon reads the newest 5-hour and 7-day readings from that file in the Codex home of the account (its `CODEX_HOME`,
  else `~/.codex`), and `agent status` shows them.

## agent 0.185.0 — 30.11.2026 — PR #444

### New features
- [agent] `agent status --accounts` prints only the lines of the paused accounts and of the limit readings, for example `test-claude: 5h 12% (resets 18:30, read 3 min ago), 7d 28% (resets 2026-12-04 20:00, read 3 min ago)`. It reads the files of the home and does not need the daemon; it prints `no account or limit reading` when there is nothing to show.

### Enhancements
- [agent] Each reading line shows both the 5-hour and the 7-day window, with a dash for a window that has no live reading, and every account of `agents.toml` has a line even without a reading, so `agent status` lists the subscriptions as they are configured. A reading of an owner that `agents.toml` no longer names is no longer shown.

## agent 0.184.0 — 30.11.2026 — PR #445

### New features
- [agent] A team member that sleeps with its item unfinished while the lead or another member works is no longer left alone: after `[watchdog] asleep_minutes` the daemon tells it how every task of the crew stands (so two members that wait for each other, or one that waits for a failed teammate, learn it), then tells its lead, and then tells you once with `Team <team>: <member> is stuck with item <item>`.

## agent-web 0.109.0 — 30.11.2026 — PR #446

### New features
- [agent-web] `agent-web serve` starts the read-only dashboard with its navigation menu; the menu's pages are placeholders in this version. Static assets are bundled, so no CDN is needed.

### Configuration
- [agent-web] changed: `[web] listen` (default `127.0.0.1:8787`) — now selects the dashboard server's loopback address and nonzero port.
- [agent-web] changed: `[web] allowed_logins` (default `[]`) — not checked in this version: the dashboard answers every request regardless of the list.

## agent-core 0.176.0 — 30.11.2026 — PR #443

### Enhancements
- [agent-core] The decision that a team member sleeps on its unfinished item although the team does not (two members waiting for each other, or one waiting for a failed teammate) exists, with the three texts it uses: the member, then its lead, then the human are told. The daemon acts on it from agent 0.184.0 (PR #445). `state.json` may now hold `escalations.stuck_wakes`, a count per member task; the schema is unchanged.

## agent 0.183.0 — 30.11.2026 — PR #441

### Bug fixes
- [agent] Restarting the daemon preserves gate send-backs and holds, split refusals, asleep-team wake counts and merge refusals, so retries no longer start over and refused merges stay stopped.

## agentbus — 30.11.2026 — PR #442

### Bug fixes
- [agentbus] `wait_for_message` for a teammate whose task failed, finished, was stopped, hung or was excluded no longer waits up to 600 s: it returns at once and says that member will not write.
- [agentbus] `reserve` with `wait_seconds` answers `TAKEN` at once, naming the state, when the holder is such a teammate; the resource is never taken from it.

## agent 0.182.0 · agent-core 0.175.0 · agent-runtime 0.149.0 — 30.11.2026 — PR #440

### New features
- [agent] [agent-core] [agent-runtime] `agent log --round` and `--team` tell how each run's process ended in its "ended:" line, for example `ended: reported DONE (exit code 2)` or `ended: stopped by the human (signal 15)`; a run that said `DONE` but exited with 2 now shows it. A run without a record of its exit, as in a history from before schema 42, is told as before.

## agent-runtime 0.148.0 — 30.11.2026 — PR #436

### New features
- [agent-runtime] The history now keeps how each run's process ended — its exit code, or the signal that ended it — also for a run that reported a `STATUS:`; a run that said `DONE` and exited with 1 can now be told from a clean one. A cancelled run has none. History schema 42 adds the table `run_exits`; **Action:** keep a backup of `history.db` before upgrading if you may return to an older daemon, which refuses a history of schema 42.

## agent-core 0.174.0 — 30.11.2026 — PR #437

### Enhancements
- [agent-core] The state can retain gate send-backs and holds, split refusals, asleep-team wake counts and merge refusals across restarts. The daemon does not use them in this version.

## agent 0.181.0 · agent-core 0.173.0 · agent-runtime 0.147.0 — 30.11.2026 — PR #435

### Bug fixes
- [agent] [agent-core] [agent-runtime] Lead shifts now swap the bus's task records before claiming the new lead, so messages wake the right task. Startup repairs exact crossed pairs left by older daemons. Obsolete replacements between current team holders are cleared, and other refused replacements warn once until restart. History schema 41 preserves existing logs and records successful repairs as `members_traded`.

## agent-runtime 0.146.0 — 30.11.2026 — PR #434

### Bug fixes
- [agent-runtime] [agentbus] `agentbus team-trade --team ID --a NAME --b NAME` swaps two members' tasks, branches and worktrees together, so messages wake their new tasks. The daemon's bus wrapper can call the trade.

## agent 0.180.0 · agent-core 0.172.0 · agent-runtime 0.145.0 — 30.11.2026 — PR #432

### Bug fixes
- [agent] [agent-core] [agent-runtime] When the bus refuses an investigation answer or failure notice, the daemon keeps running and saves the message for retry on every tick, also after a restart. A pending message warns once until restart and is dropped when its requesting task has ended. History schema 40 keeps existing logs and records the new warning.

## agent 0.179.0 · agent-core 0.171.0 · agent-runtime 0.144.0 — 30.11.2026 — PR #431

### New features
- [agent] [agent-core] [agent-runtime] `agent add <round> <agent>` on a solo task makes it the team's coordinator: the task keeps its worktree, branch, round, pull request and session, and the added agent joins as a member. Example: `gemini-1 joined team-… as task-… (round-…; claude-1 now coordinates)`. The team's bus gets the solo task's agent as lead and one message saying the solo task became a team.
- [agent] [agent-runtime] The coordinator's role instructions reach a solo that became a coordinator with its next run after it reported, once. After a daemon restart the first reported resume of each coordinator repeats them.

## agent 0.178.0 — 30.11.2026 — PR #429

### New features
- [agent] New `agent add <round> <agent>` adds a free agent to the team that owns an open round: it prints the joined line on success (`<agent> joined <team> as <task> (<round>)`, or `; <lead> now coordinates` when a solo team grew into a team), or the refusal line with exit status 1. An older daemon is answered with `the daemon does not know add; restart it with this version`.

## agent 0.177.0 · agent-core 0.170.0 — 30.11.2026 — PR #428

### New features
- [agent] [agent-core] The daemon adds a free agent to the team of an open round: the agent gets its own task, worktree and branch, the team is told on the bus, and the team's next ready item goes to it at once. The refusals are answered with one line each, for example `<agent> runs <task> now: add it when it is free`. The `agent add` command line comes in a later version, so the request is sent through the daemon's socket only.

## agent 0.176.0 · agent-core 0.169.0 — 29.11.2026 — PR #427

### Enhancements
- [agent] [agent-core] Groundwork for `agent add <round> <agent>`, which adds a free agent to the team of an open round. A team takes the new member at its end; a solo task becomes a team with its agent as coordinator, keeping its task, worktree, branch and runs. The daemon does not answer the command yet, so no change is visible in this version.

## agent 0.175.0 — 29.11.2026 — PR #426

### Bug fixes
- [agent] A soloist or a coordinator that reports `STATUS: FAILED` after a tool call is no longer failed at once: it gets a new session, then another agent of `[replacement] agents` in the same worktree, and you are asked only after that. A lead that fails in a merge conflict pass keeps the conflict escalation as before. `[replacement] mode = "off"` keeps the failure final.

## agent-runtime 0.143.0 — 29.11.2026 — PR #425

### New features
- [agent-runtime] [agentbus] New `agentbus team-add --team T --agent A --member JSON` adds an agent with its own task to an open team. The team is told with a `member_added` notice, and the new member reads from it on. It prints `ADDED A`. Nothing in the daemon calls it yet.


## agent 0.174.0 · agent-core 0.168.0 — 29.11.2026 — PR #422

### Enhancements
- [agent] [agent-core] When no investigator of `[replacement] agents` is free, a soloist's or coordinator's task of an investigator goes to the first free normal agent of the list, never to a worker. Before, it went to you.

## agent-core 0.167.0 — 29.11.2026 — PR #421

### Bug fixes
- [agent-core] A coordinator whose own pull request is under review is shifted to the next agent when its shift is over, also while a member works on a newer round. Before, the member's round without a pull request kept the shift from ever being due (a coordinator worked 11h30m of a 2h shift).

## agent 0.173.0 — 29.11.2026 — PR #420

### Bug fixes
- [agent] A run that follows up after your answers, a gate, a sleep or a restart no longer records a round that has already been merged: a coordinator's run records every round open then, a member's the round of its item (a coordinator kept recording a merged round for hours, so its shift never came).

## agent 0.172.0 · agent-runtime 0.142.0 — 29.11.2026 — PR #419

### Bug fixes
- [agent] [agent-runtime] An approved pull request whose merge GitHub refuses with 409 "Head branch was modified" is retried automatically at the next look after re-reading the fresh head, up to three times in a row before notifying the human.

## agent 0.171.0 — 29.11.2026 — PR #417

### Bug fixes
- [agent] A gate that failed twice on a commit is run again once the human answered a question of the task: `agent gate` no longer answers with the old failure, and the next gate runs and is recorded.

## agent 0.170.0 · agent-core 0.166.0 — 29.11.2026 — PR #411

### Bug fixes
- [agent] [agent-core] Resuming a stopped task reopens its unfinished round with the same ID, so the task can publish its work. Completed deliveries and finished rounds stay closed; the round clock starts again with the resumed run.

## agent 0.169.0 · agent-core 0.165.0 — 29.11.2026 — PR #413

### Bug fixes
- [agent] [agent-core] An allowance you gave for a test file holds while a fix pass only adds lines to that file: the checks no longer ask you about it again. A change that takes a line out, renames, deletes or binary-changes the file, or adds a line that skips, compiles out, returns early from or makes a test panic (`#[ignore`, `#[cfg(`, `return;`, `return Ok(())`, `should_panic`), is still asked again.

## agent 0.168.0 · agent-core 0.164.0 — 29.11.2026 — PR #404

### Bug fixes
- [agent] [agent-core] A worker's or member's `board_done` is refused until a gate passed at its last commit; before, every result went through without a gate.

## agent-core 0.163.0 — 29.11.2026 — PR #409

### Bug fixes
- [agent-core] A solo lead is relieved at its shift even when the free agents still have stopped tasks in old teams;
  before, those agents were never picked and the lead kept working.

## agent 0.167.0 — 29.11.2026 — PR #406

### Bug fixes
- [agent] A lead publishing several PRs keeps a separate description for each item, so one PR no longer receives another item's description. Tasks started with a shared description file still publish it when no item file exists.

## agent 0.166.0 — 29.11.2026 — PR #403

### Bug fixes
- [agent] A completed lead whose branch contains only the latest remote base is sent back for having no commit of its own instead of repeatedly trying to open an empty pull request. Publication fetches the base first and retries if that fetch fails.

## agent 0.165.0 — 29.11.2026 — PR #398

### Bug fixes
- [agent] A task queued first is no longer started after a task queued behind it when a finished removal of its build directory had not been collected yet.

## agent 0.164.0 · agent-core 0.162.0 · agent-runtime 0.141.0 — 29.11.2026 — PR #399

### Bug fixes
- [agent] [agent-runtime] Fix runs receive their findings in a file specific to the pull request and review pass before starting, with the complete findings also in the prompt. Older findings files remain readable.
- [agent] [agent-core] A lead fixes one pull request at a time, starting with the oldest request. Its prompt, branch, response and publication stay with that pull request; other fixes and its unrelated work in progress wait until it returns to review or ends.

## agent 0.163.0 · agent-core 0.161.0 · agent-runtime 0.140.0 — 28.11.2026 — PR #397

### Bug fixes
- [agent] [agent-core] [agent-runtime] A fix pass no longer pushes to or comments on a merged or closed pull request. The history records why publication was skipped, and a merged pull request is checked for completion immediately.

## agent 0.162.0 — 28.11.2026 — PR #395

### Bug fixes
- [agent] A coordinator assigned its own item publishes the branch where it committed the work, including after an earlier item merged, instead of being sent back for having no work on the task branch.

## agent 0.161.0 — 28.11.2026 — PR #384

### Bug fixes
- [agent] `agent log --task T --show prompts` and `agent log --task T --prompts` show the prompts of that task only; before, the first was refused and the second printed none.

## agent 0.160.0 · agent-core 0.160.0 — 28.11.2026 — PR #394

### Bug fixes
- [agent] [agent-core] A pull request that is merged on GitHub while in review or during a fix pass completes its items, closes their rounds as merged, and announces the merge.

## agent 0.159.0 · agent-core 0.159.0 — 28.11.2026 — PR #392

### Bug fixes
- [agent] [agent-core] A solo agent that ended its turn asleep (`STATUS: SLEEPING`) was never woken again: neither `agent say` nor the answer of its investigation reached it. Now such a message wakes it, also when it arrives while the agent is still at work, and the agent is told to read its messages first.
- [agent] A solo task that waits for the answer of an investigation is no longer told that nobody in its team works while the investigator is still at work.
- [agent] The answer of an investigation, or its failure, goes to the agent that holds the task when it arrives, also after a shift or a swap gave the task to another agent.

### Enhancements
- [agent] [agentbus] A solo agent can ask an investigator (`request_investigation`) and is told to do so before it writes a technical question to the human, as the coordinator and the members already are; it asks the human directly only for scope, leave to change a test or a protected file, a dependency, or a decision the task leaves to the human.

## agent 0.158.0 · agent-core 0.158.0 · agent-runtime 0.139.0 — 28.11.2026 — PR #380

### New features
- [agent] [agent-core] [agent-runtime] The daemon rotates a coordinator or solo task to the next free agent after its worked-time limit. Team agents trade coordinator and member tasks, keeping each task's worktree, branch, pull request and checkpoint; both continue in new sessions. A running gate may finish first, for up to 15 minutes. Shifts do not use the replacement allowance.
- [agent] [agent-core] Status shows a lead's worked time, for example `shift: 1h40m of 2h worked`. If no agent is free, the holder continues, the log records `shift_no_free_agent` once, and later minute ticks try again.
- [agent-runtime] **Action:** History upgrades to schema 38 to record shifts without losing existing records. Keep a backup before upgrading if you need to return to an older daemon.

### Configuration
- [agent] changed: `[limits] lead_shift_minutes` (default `0`, disabled; `1`–`1440`) — now enables automatic daemon rotation on minute ticks once the round has a pull request. The example remains `120`; rounds without a pull request stay under `round_minutes`.

## agent 0.157.0 · agent-core 0.157.0 — 28.11.2026 — PR #378

### New features
- [agent] [agent-core] An account can be held before its limit is reached: with `hold_at = 0.9` in `[accounts.NAME]`, no new run of the account starts once a window is 90% used, until that window resets. Running runs finish, queued tasks wait and nothing fails, and no investigator of the account is picked for a review or a request meanwhile. You get one notification, `Account comp-claude is held until 15:30`. The hold lasts until the window resets even if a lower reading follows, and a restart of the daemon keeps it.
- [agent] The log says `account_held` when a hold begins and `account_released` when it ends.

### Configuration
- [agent-core] new: `[accounts.NAME] hold_at` (no default: no hold) — a number from 0 to 1, the share of a limit window from which no new run of the account starts until the window resets; a value outside 0 to 1 is refused, naming the account.

## agent 0.156.0 · agent-core 0.156.0 — 28.11.2026 — PR #376

### Enhancements
- [agent] [agent-core] Tasks keep the current holder's worked seconds across restarts and recognize the `shift` briefing reason. Lead rotation can select the next free agent after a worked-time limit; automatic daemon shifts follow in a later release.

### Configuration
- [agent-core] new: `[limits] lead_shift_minutes` (default `0`, disabled; `1`–`1440`) — worked minutes per coordinator or solo holder before selecting the next free agent, once the round has a pull request. The example uses `120`; this release provides selection and accounting, with automatic shifts to follow.

## agent 0.155.0 · agent-core 0.155.0 · agent-runtime 0.138.0 — 28.11.2026 — PR #375

### New features
- [agent] `agent status` shows how much of each rate-limit window an account has used: `comp-claude: 5h 62% (resets 15:30, read 3 min ago), 7d 41% (...)`. An agent without an account has a line of its own. A line goes when its window has reset.
- [agent] [agent-core] [agent-runtime] The daemon keeps the newest reading of each window that a run of Claude Code showed, with the account of the agent that ran, and a restart of the daemon keeps it.

## agent 0.154.0 · agent-core 0.154.0 — 28.11.2026 — PR #371

### New features
- [agent] `agent swap <task> <agent>` gives a task to another configured agent: an ongoing run is ended first, the task is handed over with reason `swap`, and its next run starts in a new session in the same worktree and branch.

### Bug fixes
- [agent] [agent-core] Human swaps preserve the automatic replacement allowance while retaining every past holder.
- [agent] A run ended by a swap records the human who stopped it in its steps and history.
- [agent-core] An inconsistent state whose human swap count exceeds its holder history is refused.

## agent 0.153.0 · agent-core 0.153.0 — 28.11.2026 — PR #372

### New features
- [agent] [agent-core] An account can have a limit of runs: with `max_runs = 1` in `[accounts.comp-claude]`, the agents of that account never have more than one run going at once. A task beyond the limit stays queued, is not failed, and starts when one of the runs ends.
- [agent] `agent status` says why such a task waits: `queued, waiting for account comp-claude (1/1 runs)`.
- [agent] A request for a worker waits in the queue, not failed, while every pool worker that could take it has an account with its `max_runs` going; before, such a worker started a run beside the others.

### Configuration
- [agent-core] new: `[accounts.NAME] max_runs` (no default: without the key the account has no limit; `0` is refused) — the most runs the agents of the account have going at once, over all teams.

## agent 0.152.0 · agent-core 0.152.0 · agent-runtime 0.137.0 — 28.11.2026 — PR #368

### New features
- [agent] [agent-core] `agent status` writes the account in brackets after an agent that has one: `comp-claude-1 [comp-claude]`. The same goes for the tasks of `agent status <round>`. The line of an agent without an account is as before.
- [agent-core] [agent-runtime] `agent debug` has an `## Accounts` section in its summary: each account with its owner, its agents and investigators, and the names — never the values — of its `env` and secret variables. A configuration that is missing or does not load is reported there as unreadable.

## agent 0.151.0 · agent-core 0.151.0 — 28.11.2026 — PR #364

### New features
- [agent] [agent-core] While an account is paused, none of its agents is picked: not an investigator for a review or an investigation, not a replacement for a waiting task, not a worker for a request. Another account of the same owner and agents without an account are picked as before; when only agents of a paused account could be picked, the work waits in the queue, not failed, until the reset.

### Bug fixes
- [agent] A request kept by a restart of the daemon was given again to a worker of a paused account, and a worker's recount of runs could lift its exclusion within one pass; both now keep it out. A team's workers of a paused account take no request, on the first or the second try, a task refused by its provider is not handed to an agent or investigator of a paused account, and the lead of a paused account is not given a member's work: when the lead is the only one left to take it, the member's task is paused until the reset and carries on then, not failed — also when the daemon restarts in between, and a task held for its own account is woken at the end of its own account's pause, not its lead's.
- [agent-core] `state.json` keeps, for a task that waits for its lead's paused account, when it is woken (`account_waits`, written only when there are any); a state without it loads as before.

## agent 0.150.0 · agent-core 0.150.0 · agent-runtime 0.136.0 — 28.11.2026 — PR #362

### New features
- [agent] [agent-core] [agent-runtime] A session belongs to its account: when the account of an agent changes while its task is open, the next run starts a new session from the briefing of `agent renew`, with the reason `account_changed`, instead of resuming the old one. No new session is counted against the task. An investigator, which works for no round, is told in its prompt that the account changed, and given the plan its session before saved in its worktree.
- [agent-core] `state.json` keeps the account each task's session began under (`session_accounts`, written only when there are any); a state without it loads as before.

## agent 0.149.0 · agent-core 0.149.0 — 28.11.2026 — PR #363

### New features
- [agent] [agent-core] A human's swap skips only the tier rule, allowing tasks to be handed over to any configured tier except workers, with new socket command `Swap` on protocol 10, trouble reason `swap`, and typed refusal causes. An older daemon cannot read a state holding `swap`.

## agent 0.148.0 · agent-core 0.148.0 — 27.11.2026 — PR #361

### New features
- [agent] [agent-core] When a provider refuses a run of an agent that has an account (quota or rate limit), every task of every agent of that account is paused at once until the same reset, without a run of its own, and you get one notification (`Account comp-claude is paused until ...`, naming its agents) instead of one per task. At the reset all of them are queued again. Agents of other accounts, also of another account of the same owner, run on; agents without an account are judged one by one, as before.
- [agent] `agent status` shows a line per paused account: `account comp-claude paused until 15:30 (quota)`.
- [agent-core] `state.json` keeps which tasks the pause of an account holds (`account_held_tasks`, written only when there are any), so that a restart of the daemon keeps the pause and its reset and never wakes a task you paused yourself.

## agent-core 0.147.0 — 27.11.2026 — PR #360

### Enhancements
- [agent-core] Agents are told when to leave a finding about files and when to resolve one.

## agent 0.147.0 · agent-core 0.146.0 · agent-runtime 0.135.0 — 27.11.2026 — PR #357

### New features
- [agent] [agent-runtime] An agent that works on files another agent left a finding about (a flaky test, a trap in the code, a tool's behaviour) is shown it once, at the start of its run.

## agent 0.146.0 · agent-runtime 0.134.0 — 27.11.2026 — PR #358

### New features
- [agent] [agent-runtime] A run of an agent that names an account gets the account's variables in its environment: the daemon's, `[agent_env]`, the account's `env`, the account's `[account_env.NAME]` — the later wins. Two agents of one CLI with two accounts in one team each see only their own account's login. An agent without an account runs as before. The quota of an account is not shared between its agents yet.

## agent-core 0.145.0 — 27.11.2026 — PR #359

### Enhancements
- [agent-core] The state can hold the pause of an account (`accounts` in `state.json`, written only when an account is paused), and a new rule says when a refused run pauses its account: the first refused run pauses it until the reset (or the configured pause), a later one finds it paused, an old pause is expired. Nothing records a pause yet, so no run changes.

## agent-core 0.144.0 · agent-runtime 0.133.0 — 27.11.2026 — PR #355

### Enhancements
- [agent-core] [agent-runtime] A Claude Code run's `rate_limit_event` records are read into readings of the five-hour and the seven-day window (how much is used, when it resets); the newest record of each window wins, and a record of another shape gives no reading and no error. Nothing stores or shows the readings in this version.

## agent-runtime 0.132.0 — 27.11.2026 — PR #353

### Bug fixes
- [agent-runtime] opencode agents work in their own worktree again. Before, every opencode run started in the
  directory the daemon was started from (`AGENTS_HOME`), because the daemon passed its own `PWD` to the agent; one
  worker ran `git init` and `git config --global` there.

## agent-core 0.143.0 · agent-runtime 0.131.0 — 27.11.2026 — PR #350

### New features
- [agent-core] `agents.toml` can define accounts — `[accounts.comp-claude]` with an `owner` and an optional `env` — and an agent or an investigator can name one with `account = "comp-claude"`; a variable of the account's secrets goes to `[account_env.comp-claude]` of `secrets.toml`. This version only reads and checks them; no run uses them yet, and a home without accounts behaves as before.
- [agent-core] An agent or an investigator with an account must be named `<owner>-…` (`comp-inv-opus` for owner `comp`); an agent that names a missing account, an account nobody names, a bad owner and a name without its owner are refused when the configuration loads, each error naming the account.
- [agent-core] [agent-runtime] A home whose `secrets.toml` has an `[account_env.NAME]` of an unknown account, or a variable that the account's `env` sets too, is refused, naming the account and the variable and never a value.

### Enhancements
- [agent-runtime] The values of `[account_env.NAME]` are cut from `agent debug` bundles and from the history, like every secret.

### Configuration
- [agent-core] new: `[accounts.NAME] owner` (required, a lowercase word of letters and digits, such as `comp`) — whose subscription or key the account is.
- [agent-core] new: `[accounts.NAME.env]` (default none) — variables of the environment of a run with the account that are not secret.
- [agent-core] new: `[agents.NAME] account` and `[investigators.NAME] account` (default none) — the account the agent runs with.
- [agent-core] new: `[account_env.NAME]` of `secrets.toml` (default none) — the secret variables of the account `NAME`.

## agent 0.145.0 — 27.11.2026 — PR #349

### Bug fixes
- [agent] A gate that finds the machine's test lock held by another test run now waits in line for it. Before, it was refused at once ("another tests are running now"), was recorded as a failed gate, and its round waited until the agent asked again.
- [agent] A process that a test left behind no longer keeps the machine's test lock after its test run or gate is over. Before, it held every later gate, for example after a daemon restart stopped a gate halfway.

## agent-core 0.142.0 — 27.11.2026 — PR #342

### Enhancements
- [agent-core] Repository findings can be matched to a run's paths, including long paths and names with spaces, and prepared as a bounded prompt section with one line per finding; the daemon does not send them to runs in this version.

### Configuration
- [agent-core] new: `[findings] keep_days` (default `30`) — how many days a finding is shown.
- [agent-core] new: `[findings] max_shown` (default `8`) — findings in one run's message.
- [agent-core] new: `[findings] max_chars` (default `3000`) — their texts' length in one message.

## agent 0.144.0 · agent-core 0.141.0 · agent-runtime 0.130.0 — 27.11.2026 — PR #346

### Bug fixes
- [agent] [agent-core] [agent-runtime] A step given back after one worker's wrong result now says "the worker's result does not serve step 5.3"; before, it said "neither result" and "do not send it a third time". A step whose two results were both wrong keeps the old words.
- [agent-core] A worker commits the files of its request also when the request says not to commit, and says so in its notes; before, it obeyed, and its work was thrown away. Members, coordinators and solo agents are told never to ask a worker for uncommitted edits.

## agent 0.143.0 · agent-core 0.140.0 · agent-runtime 0.129.0 — 27.11.2026 — PR #338

### New features
- [agent] [agent-core] [agent-runtime] A worker's request, a review and an investigation now keep checkpoints like a round's own work: what is meant, what is done in relation to it and what is left, taken after each step, each local commit, the end of a run and the start of the daemon.
- [agent] [agent-core] [agent-runtime] A worker's request that goes back to the queue, a reviewer that is replaced and an investigation tried a second time start from the last checkpoint of the one before: the commits are in the worktree, the findings so far are the new reviewer's leads, and the pass keeps its number.
- [agent] [agent-core] A job that passes to another holder leaves a `holder_changed` checkpoint of the new holder, and a run is briefed from the checkpoint of its own task only: two reviewers of one pass that run side by side are no longer told one replaces the other.
- [agent] [agent-core] After a restart of the daemon the next checkpoint of a worker's request still tells how its check last ran.
- [agent] [agent-runtime] A reviewer is told to write each finding to a findings file of its own for the pull request and the pass (`review-pr<n>-pass<p>-findings.md` in its task directory); a new checkpoint `findings_written` follows when it changes.
- [agent] `agent checkpoints <task>` works for the task of a worker, a reviewer and an investigator, and the line of such a checkpoint ends with its job (`job review`).

### Enhancements
- [agent-core] A checkpoint written by an earlier version, with no job, is read as the checkpoint of an item.

## agentbus — 27.11.2026 — PR #341

### New features
- [agentbus] Agents can record findings about repository files with `finding_add`, close them with `finding_resolve`, and list open notes with `agentbus findings --repo <repo> --json`.

## agent 0.142.0 · agent-core 0.139.0 · agent-runtime 0.128.0 — 27.11.2026 — PR #339

### Enhancements
- [agent] [agent-core] [agent-runtime] After the lead's conflict passes, the daemon asks an investigator for a resolution and gives the lead one extra pass before asking the human.

### Configuration
- [agent-core] new: `[merge] investigator_pass` (default `true`) — ask an investigator once per item and pull request head after the ordinary conflict passes; `false` keeps the direct human fallback.

## agent-runtime 0.127.0 — 27.11.2026 — PR #337

### Enhancements
- [agent-runtime] [agentbus] The daemon can file a conflict investigation for an item with `agentbus inv-add --kind conflict --item 2.3`.

## agent-runtime 0.126.0 — 27.11.2026 — PR #336

### Enhancements
- [agent-runtime] Every agent is told to read code, diffs and logs in small parts (line ranges, git diff --stat first, one dump per command), so that less output fills its context.

## agent 0.141.0 · agent-core 0.138.0 · agent-runtime 0.125.0 — 27.11.2026 — PR #334

### New features
- [agent] [agent-core] [agent-runtime] A new session of a task now opens with the last checkpoint of its round: what is to be done, what is done per requirement and what is left, then "Go on from it: do what is left, do not do again what is done." This holds for `agent renew`, an agent replaced because it was busy or failed, a round the round limit cut, a restart of the daemon or of the machine, and a session that ended without a status.
- [agent] [agent-core] A lead that is given the work of a member that went bad is told the member's last checkpoint as well.

### Enhancements
- [agent] [agent-runtime] The briefing of a new session keeps the snapshot of the last checkpoint when the worktree has not changed since, and takes no new snapshot reference.

### Bug fixes
- [agent-runtime] A checkpoint whose texts the history cut (`[history] max_text_bytes`) can be read again, so that a new session starts.

## agent 0.140.0 · agent-core 0.137.0 · agent-runtime 0.124.0 — 27.11.2026 — PR #335

### Enhancements
- [agent] [agent-core] [agent-runtime] A run that resumes its session after a report (the checks, a fix pass, a continuation) is sent only what happened since, not its whole task again; the first prompt of each session is kept in the task's directory as session-prompt.md.

## agent 0.139.0 · agent-core 0.136.0 · agent-runtime 0.123.0 — 27.11.2026 — PR #332

### New features
- [agent] [agent-core] [agent-runtime] Coordinators can request a conflict investigation with `kind: "conflict"` and an item. The investigator works locally at the current pull request tip and returns resolution commands, resolved hunks and the version to set without pushing.

## agent 0.138.0 · agent-core 0.135.0 · agent-runtime 0.122.0 — 27.11.2026 — PR #331

### New features
- [agent] `agent checkpoints <round|task>` lists the checkpoints of a round or a task, oldest first, one line each; `--show [N]` prints one checkpoint in full (the last without N) and `--json` prints them as JSON lines.
- [agent] [agent-core] [agent-runtime] Every checkpoint now says what is meant (the task, the item and its numbered requirements), what is done per requirement (its state, its steps and the commits with their `Step:` trailer, the findings resolved, the review passes passed) and what is left (the requirements not met, the open findings and what to do next).

### Enhancements
- [agent-core] [agent-runtime] A checkpoint of a task with a plan that has no `For:` lines lists its steps and its commits under "not tied to a requirement".

## agent 0.137.0 · agent-core 0.134.0 · agent-runtime 0.121.0 — 27.11.2026 — PR #328

### New features
- [agent] [agent-core] [agent-runtime] Coordinators can ask an investigator for a complete split proposal with `kind: "split"` and `item`, then submit the returned JSON through the normal split checks.
- [agentbus] Investigation requests accept an optional kind and item; split and conflict requests require the team's coordinator and an item.

## agent 0.136.0 · agent-core 0.133.0 · agent-runtime 0.120.0 — 27.11.2026 — PR #324

### New features
- [agent-core] [agent-runtime] The requirements of an item are numbered when the item is given to an agent: the bullets of its `Expected result:` are `R1`, `R2`, ... and its checks `K1`, `K2`, ...; an item with neither has one requirement, `R1`, its title. The prompt shows each with its number.
- [agent-core] [agent-runtime] A step of the plan can say which requirements it serves with a line `For: R1, K2`.
- [agent] [agent-core] A run on an item whose plan has a step that names no requirement, or one the item does not have, is sent back for its plan. A plan of an older task with no `For:` line is read as before.
- [agent] [agent-core] [agent-runtime] In the worktree of a task whose plan has `For:` lines, a commit with no `Step: N.M` line naming a step of the plan is refused with what to add (merge, `RED:` and `TEST-FIX:` commits too).

### Enhancements
- [agent-core] `state.json` can hold a plan reason `no_requirement` and a `requirements_tied` marker of a plan; older states load unchanged, and an older `agent` cannot read a state that has them.

## agent-core 0.132.0 — 27.11.2026 — PR #327

### Enhancements
- [agent-core] Coordinators and members ask an investigator before they ask you a technical question.

## agent 0.135.0 · agent-core 0.131.0 · agent-runtime 0.119.0 — 27.11.2026 — PR #321

### New features
- [agent] Team investigation requests now start a free investigator in a separate worktree at the requester's branch tip. Completed answers are saved and sent directly to the requester, waking its task; investigation work stays local.
- [agent-core] [agent-runtime] Investigation starts, answers and unknown request kinds are recorded in the daemon log and history. Existing history is preserved on upgrade.

### Bug fixes
- [agent] Failed investigations retry with another investigator once, keep unfinished text private, and notify the requester after a second failure, timeout or human stop. Requests from ended tasks are closed without a message; active assignments recover after restart.
- [agent] A failed investigation with no eligible replacement now notifies its requester. Worktree setup no longer consumes the answer deadline, and failure cleanup and notice delivery can resume after restart.
- [agent-core] Investigators at a provider's limit wait for their cooldown before receiving another request.

### Configuration
- [agent-core] new: `[investigations] answer_minutes` (default `30`, range `10..=1440`) — maximum time for an investigator's current attempt, excluding time in the queue.

## agent 0.134.0 · agent-core 0.130.0 · agent-runtime 0.118.0 — 26.11.2026 — PR #319

### New features
- [agent] [agent-core] [agent-runtime] After every step of a round the daemon records a `checkpoint` in the history and keeps a snapshot of the holder's worktree under `refs/agents/snapshots/<round>/<task>/c<n>`: each local commit (also one that is never pushed), the pull request opened, pushed, ready, checked, approved, merged or closed, every review, fix pass and answer to a finding, a question and its answer, a merge refused for a conflict, the end of a run, a round cut by `[limits] round_minutes` (before the task is taken over), a hand-over, a renewal or a new session, and the start of the daemon. An agent cut before it pushed can be replaced from its last local commit. A snapshot of an unchanged worktree is reused; the references of a round are removed when it is merged or closed.

### Enhancements
- [agent-core] [agent-runtime] `history.db` is upgraded to schema 34 at the first start (old records load unchanged): it admits the `checkpoint` record and the `checkpoint_failed` log event.
- [agent] [agent-runtime] The daemon waits at most 2 seconds for the history to have a checkpoint's record: a history that is stuck (a database another process holds) is logged once and no longer holds a round up.
- [agent] A checkpoint that cannot be taken (the worktree is gone, git or the disk fails) is logged as `checkpoint_failed` and recorded without a snapshot; the round goes on.

## agent 0.133.0 — 26.11.2026 — PR #322

### Enhancements
- [agent] [agentbus] Investigation tools are available only to team coordinators and members, including those using investigator-tier agents; other tasks and pool workers cannot call them.
- [agentbus] `agentbus serve --investigations=off|on` controls investigation access; omitting it preserves compatibility with older daemons.

### Bug fixes
- [agentbus] Investigation requests now ask agents to wait with `STATUS: SLEEPING`, so an answer message can wake them.

## agent 0.132.0 · agent-core 0.129.0 · agent-runtime 0.117.0 — 26.11.2026 — PR #316

### Enhancements
- [agent] [agent-core] Team state and activity history can retain investigator tasks separately from reviews; older state still loads.
- [agent-core] The texts of an investigation request and of its answer are in the prompt catalog; nothing sends them in this version.
- [agent-runtime] History accepts investigator runs while preserving existing records.
- [agent-runtime] [agentbus] `agentbus inv-next --task TASK` can select requests from specific tasks without claiming another team's requests; repeat the option for more tasks.

## agent 0.131.0 · agent-core 0.128.0 — 26.11.2026 — PR #315

### Bug fixes
- [agent] [agent-core] A round is no longer stopped and handed over for the time it waited for your answer: `round_minutes` counts only the time the agent could work.

### Configuration
- [agent] [agent-core] changed: `[limits] round_minutes` (default `0`, off) — time waiting for your answer is excluded from the round's time limit.

## agent 0.130.0 · agent-core 0.127.0 · agent-runtime 0.116.0 — 26.11.2026 — PR #313

### Bug fixes
- [agent] [agent-core] [agent-runtime] A replacement takes the old agent's place on the team bus before its first run, so team messages and Serena reminders reach it. If the bus is unavailable, the daemon saves the change and retries it before starting the replacement, including after a restart. Busy hand-overs use the same process; solo hand-overs make no bus change. Hand-overs saved by older daemons are recovered before launch, and missing or closed teams keep the replacement pending.

## agent 0.129.0 · agent-core 0.126.0 · agent-runtime 0.115.0 — 26.11.2026 — PR #314

### Enhancements
- [agent] [agent-core] [agent-runtime] The briefing of a new session (after `agent renew`, a takeover or a busy hand-over) now has a section "The pull request and its review": the pull request of the task's item, where its review stands (in review, fix pass `n` of the limit, waiting for the human, approved) and the findings by number with their status (`open`, `resolved`, `not confirmed`). The new session is told to go on in that pull request and fix the open findings, not to start the item again.

## agent 0.128.0 · agent-core 0.125.0 — 26.11.2026 — PR #312

### New features
- [agent] [agent-core] `agent renew <task>` starts the next run of a task as a new session, briefed from its checkpoint, its commits and its unread messages: the way out when a lead repeats itself or cannot be reached, without removing the team. Say what you want with `agent say <task> "..."` first; the new session reads it before anything else. It prints `Renewed <task>: its next run starts a new session`, works for a lead or a member (solo or in a team), and is not counted against `[replacement] new_sessions`. A task that is running, done, never run, a worker or a reviewer is refused with the reason.
- [agent] The notice of a round that waits for your instruction after "not published" names `agent renew <task>`.

## agent-core 0.124.0 — 26.11.2026 — PR #311

### Bug fixes
- [agent-core] Replacement and busy hand-over now select only an agent of the same tier: a normal agent for a normal agent, an investigator for an investigator.

### Configuration
- [agent-core] changed: `[replacement] agents` (default `[]`) — only an agent of the same tier as the one it replaces is taken.

## agent 0.127.0 — 26.11.2026 — PR #310

### Bug fixes
- [agent] Answers saved in the questions file while the run that asked was still going (with **ANSWERED** on the last line) are now taken up when that run ends with its questions; before, the task waited for ever for a save that had already happened. An incomplete file tells you what is missing, and `agent answer` for a task that is still running says to save the answers in the file.

## agent-core 0.123.0 — 26.11.2026 — PR #308

### Bug fixes
- [agent-core] The story of a review pass tells the runs of both reviewers together, in the order they were requested, before their reports; a report recorded before the other reviewer's run had begun no longer splits the two runs.

## agent 0.126.0 · agent-core 0.122.0 — 26.11.2026 — PR #304

### Bug fixes
- [agent] [agent-core] A file you refused at the checks before the review no longer stays refused for good after the team changes it again: a commit to the file made after the refusal lifts the refusal, and you are asked about the file again (`allow` starts the review, `refuse` sends the round back once more). A refused file with no later commit is sent back and not asked, as before.

## agentbus — 26.11.2026 — PR #302

### New features
- [agentbus] `agentbus team-replace --team ID --from OLD --to NEW` moves a member, the board work they claimed and their unread team messages to the replacement, and informs the team.

## agent 0.125.0 — 26.11.2026 — PR #300

### Bug fixes
- [agent] A gate that the busy test lock refused (exit 75, "another tests are running now") no longer counts as a failure of the commit: it did not run the checks, so two refusals no longer make the gate answer "not run again" for a commit that never failed.

## agent 0.124.0 · agent-core 0.121.0 — 26.11.2026 — PR #297

### Enhancements
- [agent] [agent-core] The times `agent status`, `agent log`, the notifications, the prompts and the pull request descriptions show no longer end with the offset: `2026-11-21 17:29:53` instead of `2026-11-21 17:29:53 +01:00`. A time that cannot be shown in the local zone is still written in UTC with `UTC` after it, and `agent log --utc` still prints RFC 3339 with `Z`.

## agent 0.123.0 · agent-core 0.120.0 — 26.11.2026 — PR #294

### Bug fixes
- [agent] [agent-core] A request to a worker whose check goes on as a sentence (`grep -n x README.md shows the line`) is refused at once, with the word that starts the sentence, instead of going to two workers whose results then fail that check.

## agent 0.122.0 · agent-core 0.119.0 — 26.11.2026 — PR #292

### Bug fixes
- [agent] [agent-core] `[limits] round_minutes` now stops an agent that never commits: before, each cut for an order to commit started the clock of the round again, so the limit never came.

## agent 0.121.0 · agent-runtime 0.114.0 — 26.11.2026 — PR #289

### Bug fixes
- [agent] A pool worker's run is now recorded in the history: `agent log --task <worker task>` shows its start, end and steps instead of nothing, and the steps are no longer lost.
- [agent-runtime] `agent debug` now covers a team's pool workers: `--task` accepts a worker task and writes its team's bundle, and every team bundle holds the workers' `context.json`, the output of their last three runs and a `workers:` list in the summary. Before, a worker task failed with `unknown diagnostic target` and the bundle left the workers out.

## agent 0.120.0 · agent-core 0.118.0 · agent-runtime 0.113.0 — 26.11.2026 — PR #287

### New features
- [agent-runtime] The bus library adds typed wrappers for `inv-next`, `inv-set`, `inv-get` and `inv-list`.

### Enhancements
- [agent] [agent-core] The daemon picks randomly among investigators tied on oldest activity.

## agent 0.119.0 — 26.11.2026 — PR #288

### Enhancements
- [agent] `agent status` and `agent status --running` keep listing a team's reviewers after their review, with when it finished, as they list its workers.

## agent 0.118.0 · agent-core 0.117.0 · agent-runtime 0.112.0 — 26.11.2026 — PR #284

### Bug fixes
- [agent] [agent-core] [agent-runtime] An item's pull request is now judged and pushed from the tip of the item's own branch, whatever branch the lead's worktree has out: the checks, the gate match and the push no longer see another item's commits. When no gate passed at the item's tip and the worktree has another branch out, nothing is pushed and the lead is sent back to run `git switch <branch>` and `agent gate` (`publish_off_branch` in `agent log`).

## agent 0.117.0 · agent-core 0.116.0 · agent-runtime 0.111.0 — 25.11.2026 — PR #283

### Enhancements
- [agent] Solo tasks, members and leads whose provider still refuses their retry move to a free agent of another provider, keeping their worktree, branch and briefing. With nobody free, they wait for capacity or their provider’s return.
- [agent] [agent-core] [agent-runtime] You are notified once when a task waits for a replacement or changes agent; its history names the provider, full return time and replacement.

### Configuration
- [agent] changed: `[replacement] agents` (default `[]`) — now drives refusal takeovers, trying the list then the tier `normal`; a lead goes to an investigator.

## agent 0.116.0 — 25.11.2026 — pushed to main

### Bug fixes
- [agent] A worker's result is accepted again: workers were told to commit only when the request said so, so they left their work uncommitted and every result was refused ("the worker committed nothing"). A worker is now told to commit the files a request names in its own worktree, and to do the job there even when the requester's worktree seems to have it already.

## agent 0.115.0 · agent-core 0.115.0 · agent-runtime 0.110.0 — 25.11.2026 — PR #281

### Bug fixes
- [agent] [agent-core] [agent-runtime] A run for an item of a task that works several items now starts with the worktree on the item's branch: a clean tree is switched (`worktree_switched` in `agent log`); a tree with uncommitted changes is left alone (`worktree_switch_refused`) and the lead is told to commit them and run `git switch <branch>` itself.

## agent 0.114.0 · agent-core 0.114.0 — 25.11.2026 — pushed to main

### New features
- [agent] [agent-core] An agent that works on an item longer than `[limits] round_minutes` (e.g. `120`) without its pull request in review is stopped, and its task is handed over at once to the first fitting agent of `[replacement] agents`, which is briefed in a new session on the same branch, or to the team's lead. With nobody to take it over, the task fails and you are notified with the round, the item and the minutes. No `agent swap` is needed. The clock starts again after a hand-over and when you stop and resume the task.

### Enhancements
- [agent] Every `task_handed_over` log record names why the task was handed over in `reason`, e.g. `reason = "round_overdue"` or `reason = "hang"`.

### Configuration
- [agent-core] **Action:** new: `[limits] round_minutes` (default `0`, off) — minutes an agent may work on an item without its pull request in review before its task is handed over; add `round_minutes = 120` to `[limits]` to turn it on.

## agent 0.113.0 · agent-core 0.113.0 — 25.11.2026 — PR #279

### Bug fixes
- [agent] [agent-core] A round whose task (a reviewer, a member, a lead or a solo task) is paused because its provider refused its run no longer says in `agent status` that it waits for an answer of the human when no question is open. It says whose provider and until when: `waits for the provider of inv-gemini-argon until 10:07` (local time, no offset; with the date when the return is more than a day away). An open question, or a pause you asked for with `agent pause`, still says the human.
- [agent] [agent-core] A round whose only wait is a task you stopped with `agent stop` no longer says it waits for an answer of the human: `waits for you to resume task-20261125-161204-67e1 (stopped at 17:12)`.
- [agent] The line of a provider's wait is written from one look at the clock, so a refusal that ends while `agent status` is being answered no longer leaves `{{agent}}` in it.

## agent 0.112.0 · agent-core 0.112.0 · agent-runtime 0.109.0 — 25.11.2026 — PR #278

### Enhancements
- [agent] [agent-core] The notice of a provider's refusal says what the provider said: the kind (an overload, a rate limit or a quota), the status, the message and the provider's code, for example `an overload: 429 · Model busy, retry later · engine_overloaded`, instead of the raw JSON line cut off. The raw line stays in the run's files.
- [agent] The resume time of a paused task in its notice uses the same local minute format and offset as its header, instead of UTC.
- [agent] [agent-core] [agent-runtime] A Claude run that its account's rate-limit window refused resumes at the window's own reset time (`resetsAt`), not at the time its text names, also when the text says a quota was hit. The notice gives that reset in the host's zone, for example `… · resets 2026-11-12T12:00:00+01:00`.

## agent 0.111.0 · agent-core 0.111.0 — 25.11.2026 — PR #273

### Enhancements
- [agent] [agent-core] A reviewer whose agent the refusal rule changes (its provider refused it again after its retry, or the first time when `[replacement] limit_retries` is `0` or a quota's reset is further away than `[replacement] limit_wait_minutes`) is replaced at once by a free investigator of another provider, not after `replace_after_minutes`. On 23.11 a review waited 35 minutes behind such a reviewer while other investigators were free. A reviewer refused once is kept and tried again after its pause, in the same session.
- [agent] With no investigator of another provider free, the review waits for the first that is, or for the refused reviewer's return, and you get one notification naming the provider and the time (also after a restart of the daemon). You are also told once when a refused reviewer is replaced.

### Configuration
- [agent] [agent-core] changed: `[review] replace_after_minutes` (default `15`, unchanged) — a reviewer refused by its provider after `[replacement] limit_retries` no longer waits for it; it still bounds a reviewer that is paused for any other reason.

## agent 0.110.0 · agent-core 0.110.0 — 25.11.2026 — PR #277

### Bug fixes
- [agent] [agent-core] A worker whose last request brought no usable result is no longer given the next request while another worker is free. Before, the first worker of a provider in `[tiers] workers` got every request of that provider, failed or not: on 25.11 `openrouter-minimax` failed three steps in a row of one task while four other workers stood idle.

### Enhancements
- [agent] [agent-core] The workers of one provider now take turns: with `deepinfra-qwen` and `deepinfra-glm` in `[tiers] workers`, DeepInfra's requests go to one and then the other, instead of always to `deepinfra-qwen` while it is free.

## agent-core 0.109.0 — 25.11.2026 — PR #275

### New features
- [agent-core] A pure function chooses the agent that takes over a task whose provider refused it (rate limit, overload or quota): from `[replacement] agents` — of another provider, not in the task's team, not busy and not refused — then from the tier `normal` in its order. A coordinator's task goes to an investigator; a member's task never goes to a worker. When no agent fits, the earliest time a refused agent returns is given so the daemon knows when to try again. The daemon is wired in a later release; this one provides the choice.

### Configuration
- [agent-core] changed: `[replacement] agents` (default `[]`) — the list now also serves a refused-provider takeover: each candidate is tried in order, skipping a name in the task's team, a busy one, a refused one or one of the refused provider; then the tier `normal` is tried in its order (for a coordinator, the investigators); a member never goes to a worker. The daemon is wired in a later release.

## agent 0.109.0 — 25.11.2026 — PR #271

### Enhancements
- [agent] Each crate now has its own version: `agent status` shows `agent 0.109.0 · agent-core 0.108.0 · ...`, and a version goes up only when that crate's code changed; a lead that resolves a merge conflict is told to raise only the versions of the crates its branch changes.
- [agent] A gate asked again on a clean commit where it already passed, with the same command, is answered with that pass at once instead of running again; one that failed twice in a row on the same commit is answered with its last failure, and its log ends with `gate: not run again: ...` and what to do (fix and commit, or ask in the questions file). A new commit or a changed tree runs the gate. On 25.11 such repeats took 2 of the day's 6 hours of gates.
- [agent] Each gate answered that way is logged as `checks_decided` with `outcome` `gate_reused`. After a restart of the daemon the first gate of every task runs again.

## 0.108.0 — 25.11.2026 — PR #270

### Bug fixes
- [agent] A daemon that is stopping or restarting no longer starts a queued task on the agent a stopped run has just freed. Before, such a run was cut a moment later, counted as a run that ended without a status and cost the task one of its retries (or failed it at the last one).

## 0.107.0 — 25.11.2026 — PR #266

### Enhancements
- [agent] In `agent status --running` the line of a worker under its team is laid out as the lines of the tasks: the worker's task first, then `worker`, the worker with its step, what became of the result and when it ran — `  task-20261125-095910-qlb9  worker       openrouter-minimax  step 4.2  failed, 2026-11-25 10:59–11:00 +01:00`. The request's bus number (`H5`) is no longer shown; look the worker up by its task.

## 0.106.0 — 25.11.2026 — PR #268

### Enhancements
- [agent-runtime] A Claude Code run no longer reads your own auto memory (`~/.claude/projects/<repo>/memory/`) or your claude.ai connectors: its settings carry `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1` and `ENABLE_CLAUDEAI_MCP_SERVERS=false`, so the run starts with less context.

## 0.105.0 — 25.11.2026 — PR #267

### Enhancements
- [agent-runtime] Every Claude Code run is started with only agentbus and Serena: none of your own MCP servers or claude.ai connectors, no skills and none of 18 built-in tools it cannot use (`Workflow`, `CronCreate`, `RemoteTrigger`, ...) — the run starts with far less context.

## 0.104.0 — 25.11.2026 — PR #264

### New features
- [agent] [agent-core] The description of a pull request lists the steps whose request came back to the requester, with the first line of the worker's summary: `- step 1.3 of claude-1's plan — returned to claude-1 (H5): Result: the file is not written.`

## 0.103.0 — 25.11.2026 — PR #262

### Enhancements
- [agent] [agent-core] A provider that refused a run (rate limit, overload or quota) keeps its agent out of new tasks, solo tasks queued for it that have not run yet, reviews, takeovers and team dispatch until the time it returns; `agent status` shows the agent as refused until then. The agent comes back by itself, with no change of `agents.toml`.
- [agent] [agent-core] A task paused by a provider's refusal before this version keeps its agent out after a restart of the daemon, as a task paused now does.
- [agent] [agent-core] A refusal is counted per task: a good run between refusals clears the count. The rule's answer for each refusal is written to the daemon's log at debug level as a `decision_taken` event with `decision` `limit`; the change of agent after the retries is not acted on yet, so a refused task still waits out its pause.

**Action:** none is needed. Both keys are optional and have defaults; add them to `agents.toml` only to change them. Until the next version acts on the rule, their values change only the decision that is logged.

### Configuration
- [agent-core] new: `[replacement] limit_retries` (default `1`, `0` to `10`) — how many times a task is tried again in the same session after a pause for a refusal; when the retries are used up the rule answers "change agent". Until the replacement of an agent on a refusal is in place, the task keeps its pause.
- [agent-core] new: `[replacement] limit_wait_minutes` (default `60`; `0` never waits) — a quota whose reset is named further away than this answers "change agent" at once, because a retry before the reset is certain to be refused.

## 0.102.0 — 25.11.2026 — PR #263

### New features
- [agent] [agent-core] [agent-runtime] Every end of a request to a worker is one record of the history, `worker_request_ended`, under the requester's team and round: who asked, which worker served, the try, how it ended (`brought`, `again`, `returned`, `conflict`, `report`, or an interrupted request requeued or returned), when it started, how many seconds the worker's run took and what it cost. Example fields: `request H3, step 2.1, worker glm-1, try 1, outcome brought, seconds 90, cost_usd 0.0123`.

### Enhancements
- [agent-runtime] A history of version 28 is read and upgraded to version 29, which admits the new log event.

## 0.101.0 — 25.11.2026 — PR #258

### New features
- [agent] [agent-core] [agent-runtime] A request that no worker of the pool takes for `[workers] wait_seconds` (default 10 minutes) is answered `failed` and returned to its requester with the words `Nobody took your request H3 (step 2) for 10 minutes: no worker of the pool was free. Do the step yourself now.` The log event is `worker_wait_returned`.
- [agent] `agent status` shows since when a queued request waits: `request H3  step 2  no worker yet  queued  waiting since 21:10 (12 min)`.

### Enhancements
- [agent-runtime] A history of version 27 is read and upgraded to version 28, which admits the new log event.

### Configuration
- [agent-core] new: `[workers] wait_seconds` (default `600`) — how long a request waits in the queue for a free worker of the pool, in seconds; `0` waits for ever. A file without the key gets the default.

## 0.100.0 — 25.11.2026 — PR #260

### Enhancements
- [agent] [agent-core] [agent-runtime] `agent status --running` lists under each team every worker that took a request of the team, with the worker's task, its step, when it started and ended and whether its work was accepted: `worker H4  glm-1  task-20261125-075745-w8vj  step 6.1  2026-11-25 08:57–08:59 +01:00  accepted`.
- [agent] `agent status --running` no longer lists free workers: its `pool:` section shows only the busy workers of teams not listed above.

## 0.99.0 — 25.11.2026 — PR #255

### Bug fixes
- [agent] A restart after a worker result was recorded but before its pending result was saved now finishes the request and tells the requester once who served it.
- [agent] [agent-core] [agent-runtime] Recovery uses one retained-workspace context for startup and dispatch, preserving the failed provider preference across queued restarts.

### Enhancements
- [agent-core] [agent-runtime] Worker request returns and requeues are typed log events stored in history; a history of version 26 is upgraded to version 27 automatically while preserving its records.

## 0.98.0 — 25.11.2026 — PR #254

### New features
- [agent] [agent-core] [agent-runtime] `agent log --reminders [--days N]` shows, agent by agent and model by model, how the reminders work over the last `N` days (default `7`): how many reminders to commit and context reminders were given, how many commit reminders were followed and the median minutes until the commit, and how many runs were cut. With nothing to show it says `no reminders in the last 7 days`. It reads the history without the daemon.

## 0.97.0 — 25.11.2026 — PR #253

### New features
- [agent] [agent-core] [agent-runtime] A run that was reminded to commit and has not committed 20 minutes later is stopped, and its session is resumed at once with the order to commit what is finished first. It is never cut while a gate (`agent gate`) or a test run of its worktree holds the test lock. The cut counts as no retry, turn, rejection or replacement of the task, and what the run left in its worktree is snapshotted first. Each cut is the log event `commit_cut`.

### Enhancements
- [agent-runtime] A history of version 25 is read and upgraded to version 26, which admits the new log event.

### Configuration
- [agent-core] new: `[commit_reminder] cut_after` (default `20`) — the minutes after the reminder to commit at which a run that has not committed is cut and resumed with the order to commit; `0` turns the cut off.

## 0.96.0 — 25.11.2026 — PR #252

### Bug fixes
- [agent] [agent-runtime] Requests interrupted by a missing worker result or a daemon restart resume in the same worker workspace, preserving partial work and snapshots without spending a wrong-result try. Provider failures prefer a free worker of another provider; requests stay queued while no compatible worker is free.
- [agent] [agent-core] [agent-runtime] After three returns to the queue, another interruption returns the step to its requester with all recorded causes. Replayed and late results cannot deliver a second final answer.
- [agentbus] New requests with required capabilities use the same interruption recovery as other requests; requests saved before recovery was enabled keep their earlier rules.
- [agent] Final failure notices arrive after retry metadata is removed; the durable settlement remains available until delivery completes.

## 0.95.0 — 25.11.2026 — PR #251

### New features
- [agent] [agent-core] [agent-runtime] A session whose context reaches 80% of its bound is told once, on the bus, to commit what is finished and to write in its report where it is and what is next, before the next run may start a new session. A resumed session is told once, a new one anew; a session with no bound is never told, and neither is a Codex session, which tells no context. Each reminder is the log event `context_reminded`.

### Enhancements
- [agent-runtime] While a run goes on, its context is kept in `tasks/<task>/context.json`, written whole and only when it changes.
- [agent-runtime] A history of version 24 is read and upgraded to version 25, which admits the new log event.

### Configuration
- [agent-core] new: `[commit_reminder] context_percent` (default `80`) — the percent of its bound (`[session] max_context`, or the agent's own) at which a session is reminded once to commit and to write down where it is; `0` turns the reminder off, and a value above `100` is refused when the file is loaded.

## 0.94.0 — 25.11.2026 — PR #250

### New features
- [agent] [agent-core] [agent-runtime] A solo agent, a coordinator or a member that holds 300 or more uncommitted lines and has made no commit for 30 minutes is told once, on the bus, to commit what is finished. A commit re-arms the reminder; a reviewer or a worker is never reminded, and the daemon never touches the files of the agent. Each reminder is the log event `commit_reminded`, and `commit_followed` says when the run committed after it.

### Enhancements
- [agent-runtime] A history of version 23 is read and upgraded to version 24, which admits the two new log events.

### Configuration
- [agent-core] new: `[commit_reminder] lines` (default `300`) — the uncommitted lines (added plus removed) at which a run is reminded to commit; `0` turns the reminder off. A file without `[commit_reminder]` keeps the defaults.
- [agent-core] new: `[commit_reminder] minutes` (default `30`) — the minutes without a commit (from the later of the last commit and the start of the run) at which a run is reminded; `0` turns the reminder off.

## 0.93.0 — 25.11.2026 — PR #246

### New features
- [agent] [agent-core] [agent-runtime] A run that has Serena and searches code without it past a bound is told once to find code with Serena, while it goes on: the reminder reaches the agent on the bus and the run is not stopped. The shell's `grep`, `rg`, `sed -n`, `cat`, `head`, `tail` and `find` over a file or a directory of code count, and so do `Grep`, `Glob` and `Read` of the CLI; The line of the shell is read command by command, so a search's pattern is never taken for a directory, `rg x src | sort` counts and `git log | grep x` does not; a search filtered to Markdown or another text (`rg --glob '*.md'`) and `sed -i` never count. Markdown, TOML, logs and diffs never count, and neither does a run that called Serena.
- [agent] [agent-core] [agent-runtime] Each reminder is the log event `serena_reminded` and a record of the history with the task, the run, the count and the CLI. `agent debug` tells next to a run's tool count whether it was reminded and how many calls of Serena it made after.

### Enhancements
- [agent-runtime] A session that goes on after a restart of the daemon keeps its count and its reminder, and is never told twice, also when the bound was lowered since its earlier runs. A history of version 22 is read and upgraded to version 23, which admits the new record and log event.
- [agent-core] [agent-runtime] A CLI's `Grep` and `Glob` are told by what they were given: with no path a `Grep` searches the whole repository (also for a pattern such as `docs (path)`), with `docs` or `config` it searches text, and with a glob, `include` or `type` filter it searches the files the filter names — `Grep` of `src` limited to `*.md` is no search of code, a `Glob` of `*.rs` under `src` is. The history keeps the files as `src/*.rs (path)`. A search filtered to Markdown and Rust together counts, and so does `rg --files src`. A `Glob` with a brace group (`*.{ts,tsx}`) counts by each alternative; a search over the absolute path of the repository root is not counted — search `.` or give no path.
- [agent] A reminder of Serena that the engine recorded just before the daemon went down is put on the bus once when the daemon starts; the file `serena-reminder-told` in the run's directory, made before the bus is asked, keeps a reminder from going out twice: it goes out at most once per session, and one whose mark cannot be made is not sent, and a mark that cannot be looked for is logged and left to that claim.
- [agent] A reminder of Serena that the bus refuses, or that cannot be rendered or addressed, is tried again at the next turns of the daemon and at the end of its run, not lost.

### Configuration
- [agent-core] new: `[serena] remind_after` (default `40`; `0` turns the reminder off) — the count of searches of code without Serena at which a run with Serena is reminded once; a file without `[serena]` keeps the default.

## 0.92.0 — 24.11.2026 — PR #247

### Bug fixes
- [agent] [agent-runtime] [agentbus] A late or repeated worker result can no longer settle a newer attempt or send a second final notice, including after a daemon restart. The final notice names the worker that served the request.
- [agent] [agent-runtime] Workers that declare FAILED or QUESTIONS get another try, preferring another provider. Rejected work is saved before handoff, and a pool with one eligible worker can use its second try.

- [agent] Failed worker preparation leaves requests ready to dispatch again and preserves running workspaces.
- [agentbus] Replaying worker notices reads only newly appended messages after the first scan and preserves concurrent bus updates.

### Configuration
- [agent] [agent-runtime] changed: `[workers] tries` (default `2`) — new local requests count declared FAILED and QUESTIONS endings as wrong-result tries, even without file changes. Existing open requests keep their previous handling.

## 0.91.0 — 24.11.2026 — PR #244

### Enhancements
- [agent-core] [agent-runtime] Prepare a recovery policy and an opt-in durable journal for worker requests, retaining workspace and snapshot identities, run ownership and separate retry counters. Automatic recovery is not enabled in this version; existing requests keep their previous handling.

## 0.90.0 — 24.11.2026 — PR #243

### New features
- [agent] [agent-core] [agent-runtime] [agentbus] Teams and solo tasks can delegate to the installation's configured workers without adding them to their crew. Requests alternate providers, skipping busy providers; second tries prefer another eligible provider and can reuse the only eligible worker. Workers use isolated worktrees at the requester's commit.
- [agent] `agent status` shows each pool worker's requester and step, or whether it is free. Workers awaiting workspace release and workers in active legacy crews stay unavailable.

### Bug fixes
- [agent] [agentbus] Legacy crew requests keep their own workers without consuming unrelated pool capacity or changing the configured provider order.
- [agent] Pool runs share worker limits, the global run ceiling and disk checks with ordinary runs, including after their requester is removed. Failed preparation leaves the provider's turn available.
- [agent] `agent status --running` keeps workers assigned to active legacy crews even when those crews have no open rounds.

### Configuration
- [agent-core] new: `[agents.NAME] capabilities` and `[investigators.NAME] capabilities` (default `[]`) — capabilities matched against worker request `requires`, written as `<namespace>:<value>` with namespaces `os`, `arch`, `build`, `test`, `hw`, `net`.

## 0.89.0 — 24.11.2026 — PR #242

### Bug fixes
- [agent] [agent-core] A reviewer that its provider refuses run after run (a rate limit or a used-up quota) is now given to another investigator once `[review] replace_after_minutes` have passed since the review was asked. Before, every refused run started the wait anew, so short rate limits a few minutes apart kept the review, and the team, waiting until the human stopped the reviewer. A reviewer that did work since the request still waits the full time from its last real run.

### Configuration
- [agent-core] changed: `[review] replace_after_minutes` (default `15`) — counted from the reviewer's last run that its provider did not refuse, never before the review was asked; before, from its last run of any kind.

## 0.88.0 — 24.11.2026 — PR #241

### New features
- [agent-core] [agent-runtime] A run that has Serena is told in its first prompt how to find code with it. Find a symbol with `find_symbol`, its callers with `find_referencing_symbols` and a file's declarations with `get_symbols_overview`, and read only the body you need; `grep` and `rg` stay for text that is not a symbol. Every role gets it, a worker with the others, and so does a new session; a resumed session does not repeat it.
- [agent] [agent-core] [agent-runtime] `agent debug` counts each run's tool calls, Serena's and the shell's among them, as `tools: 214 (serena 12, shell 160, other 42)` — or `tools: none recorded`. Each earlier run of a task has its own count on a line of its own. With `[binaries] serena` set, you can see whether the agents reach it or grep the code.

### Enhancements
- [agent-runtime] An `agents.toml` without `serena` runs as before, and its prompts are byte for byte as before.

## 0.87.0 — 24.11.2026 — PR #240

### Enhancements
- [agent-runtime] Prepares a worker's task, branch and worktree at the requester's committed base, keeping the requester's uncommitted files untouched. Dispatch does not use it in this version.
- [agent] Settles recorded worker requests outside the team crew: checks the result in its own worktree, brings over a valid commit, retries a wrong result, and releases the workspace. Failed cleanup is retried; malformed results are retained for inspection.

## 0.86.0 — 24.11.2026 — PR #239

### Bug fixes
- [agent] [agent-core] A team no longer waits behind a member that failed after it called a bus tool when its lead already holds the member's work: once the lead ends `STATUS: DONE` with a passed gate and the member's branch is in the lead's branch (and no uncommitted file of the member's worktree is new to the lead), the member is closed as taken over and the pull request is opened, with no `agent stop` by hand. A member that failed without a single tool call still holds the round and the human is still told.
- [agent] [agent-core] [agent-runtime] Work of a failed or stopped member that the lead's branch lacks is never dropped: the lead is told once, in one message for all members, which commits and files; a file whose contents changed after the lead was told of it is told again; if the lead ends `STATUS: DONE` again without the commits, the human is asked once, with the list, also after a restart of the daemon.
- [agent] [agent-core] A member the human stops after it was once started in a new session is looked at like any other stopped member: its uncommitted files are told to the lead before the round is published. Only a member the ladder gave to its lead is skipped, and only until it runs again: a hand-over member that is resumed and stopped again is looked at; the state records that as `renewals.given_to_lead` (optional, absent in older states).

## 0.85.0 — 24.11.2026 — PR #238

### New features
- [agent] [agent-core] A team member that reports `STATUS: FAILED` after it called a bus tool no longer ends its task at once. The task is started once more in a new session, briefed with the reason `failed` and the words its agent last wrote; if that fails too, another agent of `[replacement] agents` or the team's lead takes it over (the lead may use the member's worktree and branch), and the human is asked only when no rung is left. `[replacement] mode = "off"` keeps the failure final, as before.
- [agent] **Action:** an installation with no `[replacement]` section now gets this too (a solo task or a coordinator that declares itself failed still ends failed) (defaults: `mode = "auto"`, `new_sessions = 1`, `agents = []`, so a new session and then the lead); add `mode = "off"` under `[replacement]` to keep a failed member failed at once.

### Configuration
- [agent-core] changed: `[replacement] mode` (default `"auto"`, unchanged) — it now also decides what follows a member's `STATUS: FAILED` after it used a bus tool: `auto` and `lead` climb the ladder, `off` fails the task at once, as before.
- [agent-core] changed: `[replacement] new_sessions` (default `1`, unchanged) — the new session after a declared failure is counted here too; `0` skips it.
- [agent-core] changed: `[replacement] replacements` (default `1`, unchanged) and `[replacement] agents` (default `[]`, unchanged) — a member that declared itself failed is handed to the first fitting agent of `agents`, as many times as `replacements` allows, and then to the lead.

## 0.84.0 — 24.11.2026 — PR #236

### New features
- [agent] [agent-core] [agent-runtime] An agent or investigator of `agents.toml` may carry `context`, its model's context window in tokens. For an opencode agent whose model is registered under `deepinfra/` or `openrouter/`, the generated configuration then gives the model a `limit` with that `context` and the agent's `output` (opencode's schema requires both; without `output` it is `0`, which makes opencode use its fallback of 32000 output tokens instead of the model catalogue's), and a codex agent gets `-c model_context_window=N`; the CLI then compacts the session itself before the provider refuses it. Without the key nothing changes; claude and agy are left as they were.

### Configuration
- [agent-core] new: `[agents.NAME] context` and `[investigators.NAME] context` (default: none) — the model's context window in tokens, given to the opencode configuration or the codex command line of that agent only. `0` is refused at load; a value below `max_context` is accepted.
- [agent-core] new: `[agents.NAME] output` and `[investigators.NAME] output` (default: none) — the most tokens the model writes in one answer, written next to `context` in the opencode configuration (without it opencode is told `0`, its fallback). `0` and a value above `context` are refused at load; other CLIs ignore it.

## 0.83.0 — 24.11.2026 — PR #235

### Enhancements
- [agent-core] Adds the decision that shares the agents of `[tiers] workers` as one installation-wide pool; nothing on a serving path uses it in this version.

## 0.82.0 — 24.11.2026 — PR #231

### New features
- [agent] [agent-core] A session whose context grew above its agent's bound is no longer resumed: the task's next run starts a new session, whose prompt opens with the size that ended the old one and then the briefing of the checkpoint (what was to be done, what is done, what is left). A size the CLI did not tell resumes the session as before.

### Enhancements
- [agent] [agent-core] The briefing of a new session ends with the agent's own last final message, whole.
- [agent-runtime] Each run leaves `outcome.json` in its own directory: the context of its last model call and its final message, whole. The bound of a session and the briefing of the next session read it first.
- [agent-core] The role texts tell every agent, in one sentence, to keep what the next session will need in `.agent/plan.md` and in the notebook.
- [agent] [agent-core] **Action:** a session above its agent's bound starts anew after this version; a session with a context the CLI tells and below the bound is resumed as before. The new session is not counted against `[replacement] new_sessions`.

### Configuration
- [agent-core] changed: `[session] max_context` (default `150000`) — the bound in tokens of a session's context for an agent without its own `max_context`; a session whose last run reached more tokens is no longer resumed; `0` switches the bound off, as before.
- [agent-core] changed: `agents.NAME.max_context` (default: the `[session]` bound) — this agent's own bound in tokens; above it the agent's next run starts a new session; `0` switches it off.
- [agent-core] changed: `investigators.NAME.max_context` (default: the `[session]` bound) — the bound of this investigator's session, as `agents.NAME.max_context` does for an agent; `0` switches it off.

## 0.81.0 — 23.11.2026 — PR #232

### Bug fixes
- [agent] [agent-runtime] The harness tests wait for complete records and saved state, so a loaded build no longer makes them read unfinished fake CLI files or miss a round transition.
- [agent-runtime] Restarting a daemon with a pending command check no longer fails when an unrelated process exits during recovery; malformed process records still report their cause.

## 0.80.0 — 23.11.2026 — PR #227

### New features
- [agent] [agent-runtime] `agent status <task>` gives the context of the task's last run: the size of the context at its first and its last model call, as the CLI told them. A CLI that tells no size shows `context: not told`, never a guess.
- [agent] [agent-core] [agent-runtime] `agent log` tells each run's usage at the run's own end, naming the run: its context, the output tokens it wrote and its cost in US dollars, each part "not told" where the CLI did not tell it. `agent log --task` and `--run` tell the same line after the `run_ended` row of each run, and `--show usage` gives a row of numbers per run.
- [agent] [agent-runtime] `agent debug` puts a team's series of run contexts into its summary and names each session whose context is above its bound.

### Enhancements
- [agent-runtime] **Action:** history schema 22 adds the table `run_usage` for the usage of each run; an existing history is upgraded in place and its runs read as "not told". Keep a history backup if you need to downgrade.
- [agent-runtime] The usage of a run that its CLI reports (Claude Code, Codex, Antigravity, opencode) is read from the CLI's output and written to the history after the run ends; a refused write is logged as `history_record_incomplete` and the run ends as before.

### Configuration
- [agent-core] new: `[session] max_context` (default `150000`) — the bound in tokens of a session's context for an agent without its own bound; `0` switches it off. `agent debug` names a session above it. Nothing resumes or stops a session by it yet.
- [agent-core] new: `agents.NAME.max_context` (optional, default: the `[session]` bound) — this agent's own bound in tokens, and that of `[investigators.NAME]`; `0` switches it off.

## 0.79.0 — 23.11.2026 — PR #224

### New features
- [agent] [agent-core] A task that fails twice at startup without calling a tool shows the reason in `agent status`; the human notice names the agent, CLI and model and advises checking its configuration before giving it more work.

### Bug fixes
- [agent] [agent-core] [agent-runtime] A first run that reports failure without calling a tool is retried once in a new session, for every role, including after a CLI change. The retry remains bounded after a daemon restart.
- [agent] Every failed team member tells and wakes its coordinator, with its actual run ending, item and last words when available, so the coordinator can wait for the human or take over when its role permits it.

### Enhancements
- [agent-core] **Action:** state schema 15 preserves earlier tasks and runs while recording tool use and startup failure reasons. Keep a backup before upgrading if you need to downgrade.
- [agent] [agent-core] [agent-runtime] **Action:** history schema 21 preserves existing events, round links, search and cursors while adding `run_no_tool_retry` at info and `run_no_tool_failed` at warn, with the task, agent, CLI and model. Keep a history backup if you need to downgrade.

### Configuration
- [agent-core] changed: `[replacement] new_sessions` (default `1`) — the startup retry always runs, even at `0`, and consumes one session of this shared recovery budget; at the default, a later hang or missing status gets no further recovery session.

## 0.78.0 — 23.11.2026 — PR #225

### Enhancements
- [agent] The release changes nothing the daemon does; it adds tests of a restart that cuts a run where no session is left to resume: a run whose CLI never reported a session still goes on in a new, briefed session; a run of a round that is already closed is resumed in its own session as before; a member of a state written by an older version begins a `daemon_down` session after a crash, and its reviewer does not; an older state without the renewal of a stop resumes the cut run as that version did.

## 0.77.0 — 23.11.2026 — PR #223

### New features
- [agent] [agent-core] **Action:** after a restart of the daemon, a run that was cut (the daemon stopped or crashed while it worked) goes on in a **new session** of the same agent, in the same worktree, whose first prompt is the briefing with the reason `daemon_down`: it lists the files the run left uncommitted, who worked on the task, the plan's steps as the harness judged them and your answers. The files stay in the worktree as they were, the round keeps its pull request and its review passes, and the cut counts as no retry. Set `[restart] session = "same"` in `agents.toml` to resume the old session as before.

### Enhancements
- [agent] [agent-core] A task started in a new session is briefed with more of what its earlier runs left: who worked on it and how each run ended (`DONE`, `QUESTIONS`, `no status`, `hang`, `turn limit`, `stopped`, `failed`, or cut before its end was recorded), the newest ten runs.
- [agent] [agent-core] The steps of the plan in that briefing are grouped as confirmed (the check passed), declared (no check ran, or a reviewer decides), mismatch (the check failed) and not done, so the new session checks the declared steps and repairs the mismatched ones first.
- [agent] [agent-core] The briefing lists the human's answers to the questions of the task with their verdicts, the newest ten, and says when older runs or answers are left out.
- [agent] [agent-core] The briefing tells the new session to find the real state first (the commits, the uncommitted files, the gate) before it goes on.

### Configuration
- [agent-core] new: `[restart] session` (default `"new"`) — `"new"`: a run cut by a restart of the daemon goes on in a new session with a briefing; `"same"`: it resumes the session it was cut in, as before 0.77.0.

## 0.76.0 — 23.11.2026 — PR #222

### Enhancements
- [agent-core] Add the internal foundation for restarting removed teams: saved replacement identities, bounded restart accounting and preserved merged items and split parts. Repeating a saved replacement leaves its current work intact. The daemon still removes idle teams without starting replacements; automatic restart will be activated separately.

## 0.75.0 — 23.11.2026 — PR #221

### New features
- [agent] [agent-core] **Action:** The daemon removes teams with no work for two hours, checking at startup and once a minute. This release removes idle teams without starting replacements. Set `[limits] idle_team_minutes = 0` to keep the previous behavior. Running or queued work, rounds waiting for a free investigator, human pause or stop, provider reset waits and another team's pull-request merge protect a team; a sleeping team waiting for review verdicts or an open human question alone does not.
- [agent] [agent-runtime] Before automatic removal, history records the last activity, items, split parts, round states and branches. Removal keeps the command's bundle safeguards and notification. A refusal keeps the team and names its branches in one notification; the daemon retries once a minute while the team remains idle, without repeating the refusal notice.

### Enhancements
- [agent] [agent-core] Idle observations survive a daemon restart. Removal counts from the later of recorded activity and current daemon startup, so downtime never counts and an old team gets a full configured idle interval after restart. Keep a state backup before upgrading if you need to return to an older daemon, which does not recognize the new observation field.

### Configuration
- [agent-core] new: `[limits] idle_team_minutes` (default `120`) — minutes without work while the current daemon is running before automatic removal; downtime does not count and `0` disables it.
- [agent-core] new: `[limits] idle_team_restarts` (default `1`) — a limit of replacements of a removed team; it has no effect in this release.

## 0.74.0 — 23.11.2026 — PR #220

### New features
- [agent] [agent-core] [agent-runtime] `agent remove <team> [--force]` removes a team's local work and takes it out of status. Before deletion, unmerged branches and detached commits are saved in `AGENTS_HOME/removed/<team>.bundle`, and open pull requests are closed with a reason; history, notifications and GitHub branches stay. `--force` first ends active work. The output names tracked uncommitted changes, the bundle, freed bytes and anything left behind, and a notification records the removal.
- [agent] Bus wake-ups are neither read nor cleaned, and reservations remain until released or expired; removal reports the available wake-budget records and known reservations. A team without a surviving worktree is refused with recovery instructions.

### Enhancements
- [agent] Removal also cleans up document and artwork directories when the team has no Git worktrees, including their sizes in the freed-byte total.
- [agent-runtime] **Action:** On the first start, the daemon migrates `history.db` to schema 20 to record team removals, preserving existing history. Older daemons refuse this newer schema; keep a backup before upgrading if you need to return to an older daemon.

## 0.73.0 — 23.11.2026 — PR #217 (continues #190)

### New features
- [agent] [agent-core] A queued task that waits longer than `[replacement] busy_after` (default `300` seconds; `0` never hands it over) for an agent running in another team is handed over to a free agent from `[replacement] agents` of the same or higher tier outside its team, choosing the one whose CLI has the fewest runs going at that moment; an empty `[replacement] agents` list performs no hand-over for a busy agent and the task keeps waiting for its own agent. The new holder starts from a briefing in the same worktree and on the same branch, the team is told on the bus, and the log records `task_handed_over` with `reason = "busy"`. Only a review on one of the waiting task's own recorded rounds prevents a busy hand-over; another member's review does not.
- [agent] `agent status` shows how many runs each configured CLI has going when at least one run is active, for example `runs: claude 1, codex 2, gemini 0`. It reads the configuration asynchronously and reports a file it cannot read or parse instead of dropping the error.
- [agent] `agent run` that starts a task for an agent already in another open team says that its task here waits while its run there goes on, or goes to another agent when `[replacement] agents` is non-empty and `busy_after` is above `0`.

### Bug fixes
- [agent-core] Pausing or stopping a queued task ends its busy wait; after resuming, it waits a fresh `busy_after` interval before a hand-over.
- [agent] A passing gate completed while the daemon checks a resolved merge conflict is recognized immediately, instead of unnecessarily asking the human to intervene.

### Enhancements
- [agent-core] The text story shows adjacent reviewer runs of the same team, pull request and pass in review-request order, keeping parallel reviews consistent; missing requests preserve the original order, and JSON stays chronological.
- [agent] [agent-core] The time a queued task has waited for its busy agent is kept in `state.json` (`waiting_since`) and survives a restart of the daemon; when the task is handed over before its first run, the first holder is not woken for it when its other run finishes.
- [agent] [agent-core] A busy hand-over's obligation to tell the whole team who holds each item is persisted as `busy_notice_owed`, rebuilt after restart and retried after transient bus failures. Permanent bus refusals and rendering failures are logged and drop the affected notice; the obligation clears once all notices are accepted or dropped. The coordinator and peers receive the item, branch, task and both holders instead of only the replaced member being addressed.

### Configuration
- [agent-core] **Action:** new: `[replacement] busy_after` (default `300`) — seconds a queued task waits for its busy agent before a free agent of `[replacement] agents` of the same or higher tier outside the team takes it over; `0` never hands a task over for this reason, and an empty `[replacement] agents` list performs no hand-over for a busy agent either.

## 0.72.0 — 22.11.2026 — PR #189

### New features
- [agent] [agent-core] [agent-runtime] A wrong result of a worker is tried once elsewhere: the request goes to a free worker of another CLI (of the same CLI when no other is free), whose prompt says who served it before and why that result did not serve, and the requester is told it went again. A second wrong result returns the step to the requester with the reasons of both results, and no third worker starts. `[workers] tries = 1` never gives a request to a second worker.
- [agent] [agent-runtime] A daemon that stops while a request waits for its second worker goes on from the file of the first result; the try is kept in `tasks/<worker task>/worker-try-<n>.json`.

### Bug fixes
- [agent] A file of a request that holds another request than its name says now answers the request it holds too, once.
- [agent] A request running for a worker whose task the bus has not recorded yet is the worker's by its name; a result already checked is not brought over for a request the bus has forgotten.
- [agent] A worker is no longer held busy for ever by the file of a request that was answered and cannot be removed.

### Enhancements
- [agent] [agent-core] [agent-runtime] The damage of a worker's request file is logged as `worker_request_damaged` (history migration 19, a warning) with the file's name; the log calls of the result of a worker that had no event now carry one (`bus_down`, `request_delegated`, `worker_request_damaged`).

### Configuration
- [agent-core] changed: `[workers] tries` (default `2`) is applied now to the result of a run that ended `STATUS: DONE`: a wrong first result goes to a second worker. `1` never gives a request to a second worker; a value above `2` behaves as `2` (a request gets one second try at most). A run that ends otherwise than DONE is still answered as failed at once.

## 0.71.0 — 22.11.2026 — PR #188

### Bug fixes
- [agent] [agent-core] A split no longer stops silently when its previous member is stopped, failed or handed over: the next part goes to a qualified configured replacement or the lead, or asks the human once when nobody can take it. Splits already waiting for a holder resume after an upgrade or daemon restart.
- [agent] [agent-core] A lead can report a split part delivered with `DELIVERED: #N` when its pull request was merged outside the harness. The next part opens, and the last part closes the item and team; unrelated, open or unmerged pull requests are refused.
- [agent] [agent-core] An outside replacement starts its own CLI session and failure history when taking over a task, instead of resuming the previous holder's session; the earlier runs remain in history.
- [agent] [agent-core] A later split part accepts a merged pull request from its parent task branch as well as its current part branch, including after the lead takes over.
- [agent] [agent-core] A replacement starts only after its new split round opens; a branch collision keeps the old holder stopped until the round can open. A replacement can also continue a stopped lead's task.

### Configuration
- [agent] [agent-core] changed: `[replacement] mode` (default `"auto"`) also controls who takes the next split part when its previous holder cannot continue; `auto` tries configured replacements then the lead, `lead` tries the lead, and `off` asks the human.
- [agent] [agent-core] changed: `[replacement] agents` (default `[]`) also orders the qualified replacements considered for the next split part; an empty list leaves the lead as the automatic fallback.

## 0.70.0 — 22.11.2026 — PR #187

### New features
- [agent] [agent-runtime] A worker's result is checked before it reaches your branch: when a worker's run ends `STATUS: DONE`, the request's check runs in the worker's worktree, and only when it passes is the worker's commit brought to the requester's branch, after a snapshot of the requester's worktree; the requester's uncommitted and untracked files stay as they were.
- [agent] The requester is told what became of the result: the step, the commit, the files and the end of the check's output when the commit is on its branch; the files in conflict, or in the way, when it is not applied; the reasons when the result is wrong (the check failed or ran past its limit, a file outside the request's `files` was changed, nothing was committed, the run lasted past `[workers] seconds`). A request answered that way ends `failed`, and `agent status` shows `request H1  step 1.1  worker glm-1  failed`.
- [agent] When a commit is brought over, the step of the requester's plan is recorded `confirmed` in the history, with the worker's name and the commit.
- [agent] [agent-runtime] A daemon that stops while a worker's result is being settled goes on from the stage it reached: the check runs once and a commit is brought over once. The stage is kept in `tasks/<worker task>/worker-request-<n>.json`.

### Bug fixes
- [agent] [agent-runtime] Only what the worker committed since its request is brought over, not the commits its branch already had from earlier requests.
- [agent] A result the daemon cannot judge (the starting commit or the worker's files cannot be read, a requested file was left uncommitted) is returned to the requester and never brought over.
- [agent] [agent-runtime] A worker whose result is being checked is no longer given the next request in the same worktree; it is busy until its result is settled.
- [agent] A request is answered once: a file of a request the bus has answered already, one that holds another request than its name says, or one that cannot be written back is no longer settled again at every look, and the answer of the bus is not overwritten.
- [agent] A long check no longer stops the daemon from serving other tasks: it runs in the background.
- [agent] [agent-runtime] A worker's request file that is cut short, has an unknown field, holds another request than its name says, cannot be read or cannot be written no longer stops the daemon: the file is kept aside as `worker-request-<n>.json.damaged`, logged as `restart_corrected` with its name, the requester is told that the result could not be judged, and the other requests go on; a restart does not meet the file again.
- [agent] A request the bus no longer knows has its file removed; an answer the bus cannot take now is tried again at the next look.
- [agent] A result of a worker for a request that names files and a check is no longer given to the requester unchecked as `done`; a worker that commits nothing for such a request has its step returned.

### Configuration
- [agent-core] changed: `[workers] seconds` (default `0`, no limit) is applied now: a worker's run that lasts longer is a wrong result and the step is returned to the requester. `tries` is applied with the second try of a request, in the next version.

## 0.69.0 — 22.11.2026 — PR #185

### New features
- [agent] [agent-core] An agent has one run at a time over all its teams and solo tasks. A task queued for an agent that runs another task waits, queued, and starts when that run ends; it is never failed. `agent status` shows it as `queued, waits for claude-1, running in team-…`.
- [agent] [agent-core] The round's wait line says which run a queued task waits for, after the run of its agent in another team.
- [agent] `agent run` that starts a task for an agent already in another open team says that its task here waits while its run there goes on.
- [agent-core] `[limits] runs_per_agent` and `runs_per_worker` set how many runs an agent (normal agent or investigator, and worker) may have going at once: default `1`, `0` is no limit.
- [agent] [agent-core] **Action:** the default is one run at a time per agent; set `runs_per_agent = 0` (and `runs_per_worker = 0` for workers) under `[limits]` in `agents.toml` to keep the old behaviour where an agent runs two tasks at once.

### Bug fixes
- [agent] Two tasks of one agent no longer run side by side in two teams; the second one waits for the first.

### Enhancements
- [agent] [agent-core] [agent-runtime] A queued task that waits for its agent is recorded once in the log as `task_waits_for_agent`.

## 0.68.0 — 22.11.2026 — PR #186

### Enhancements
- [agent-runtime] The harness can now name the files a worker's commit changes, tell which of them the request's `files` do not name, and bring the commit to the requester's branch after a snapshot of the requester's worktree: the requester's uncommitted and untracked files stay as they were, a commit that conflicts, one that cannot be written because the requester changed the same files, or one made while the requester committed meanwhile applies nothing and is returned or refused with the files named. The daemon does not use it yet.

## 0.67.0 — 22.11.2026 — PR #184

### New features
- [agentbus] The bus keeps, next to the step of a request for a worker, the paths the worker may write, the request's check and what to do (`files`, `check`, `doing` in the bus state); a request in the old form has none, and a bus state written before loads as it was. The daemon does not read them yet.
- [agent-core] `[workers]` in `agents.toml` says how many tries a request for a worker gets and how long its run may last — `tries = 2` and `seconds = 0` (no limit) unless you set them; `tries = 0` is refused. A file without `[workers]` keeps these defaults. The daemon does not apply the keys yet.

### Enhancements
- [agent-core] The harness decides, in one pure decision, whether a worker's result serves the request: accept it, give the request once more to a free worker of another CLI (of the same CLI when no other is free), or return the step to the requester with every reason. The requester is told each of those in its own text; the daemon uses them from the version that wires them.

## 0.66.0 — 22.11.2026 — PR #182

### New features
- [agent] [agent-core] [agent-runtime] A run of a role in `[plan] roles` that ends `STATUS: DONE` while a step it marked done fails its check (`mismatch`) now goes back to the same agent with the step, its check, the reason and up to 40 trailing lines of the check's output (counting against `[plan] bounces`, and combined in one send-back when an unfinished or lost step is present at the same time); after `[plan] bounces` send-backs you are asked once, in the task's questions file, whether to go on as it is or send it back once more.
- [agent] [agent-core] A step whose check matches `[plan] check_refuse` (`agent gate`, `make gate`) stays `declared`, and the task's next run is told once in its prompt that the gate is never a step's check.
- [agent] [agent-core] **Action:** the first run after this update may send a `STATUS: DONE` run back for a failed step check (up to `[plan] bounces`, default `3`); set `[plan] check_seconds = 0` in `agents.toml` to disable command checks, or `[plan] bounces = 0` to record plans and judgements without sending runs back.

## 0.65.0 — 22.11.2026 — PR #183

### New features
- [agent] [agent-core] [agentbus] The member, the coordinator and the solo agent, and an investigator through the bus, are told when to give a step to a worker and when not to: a step with one result, named files and a check a machine runs, never a decision, a design or a step a reviewer judges; a refused or failed request they do themselves.
- [agent-core] A plan can mark a step for a worker with the line `By: worker` in its text; plans without it read as before.
- [agent] [agent-runtime] [agentbus] `agent status <task>` lists the task's requests for workers under its plan, for example `request H3  step 1.2  worker glm-1  done`.
- [agent] The description of a pull request gets a section of the harness, "Steps done by a worker", for example `- step 1.2 of claude-1's plan — done by glm-1 (H3)`.

## 0.64.0 — 22.11.2026 — PR #181

### Bug fixes
- [agent] [agent-core] A failed publication of a merge conflict resolution no longer consumes a conflict pass or refunds an earlier published pass. Retries and daemon restarts count each published result once.
- [agent] [agent-core] Exhausted split rounds with valid gated work that never reached the pull request branch now resume publication and merging; legitimately spent passes and open human questions are preserved.
- [agent] Errors while reading changes after publication now follow the retry limit, lead notice and human question flow instead of retrying indefinitely.

## 0.63.0 — 22.11.2026 — PR #180

### New features
- [agent] [agent-core] [agentbus] An agent that keeps a plan names its work when it asks a worker: `delegate` takes `for` (a step of its plan still to do or in hand), `files`, `check` (a command or `exists PATH`, never `reviewer` or the gate) and `do`. A request that lacks one, names a step the plan does not have or that is done, a path outside the repository or a refused check is refused with words that say what to add, and no worker starts.
- [agent] [agentbus] The worker's prompt quotes the step of the requester's plan in full, then the request's files, check and what to do, and tells the worker to return a request that needs a decision with its question.
- [agentbus] In a team, a request for a step is refused at once when no worker of the team waits for work, so that the requester does the step itself.
- [agentbus] An investigator may now ask a worker too; a worker still may not.

### Enhancements
- [agentbus] Agents without a plan, such as a worker, a reviewer, an investigator answering an investigation request or a run whose worktree has no plan yet, still send the old form of a request, for look-ups. A bus state from before still loads.

## 0.62.0 — 22.11.2026 — PR #177

### New features
- [agent] [agent-core] [agent-runtime] When a run ends with a step of its plan newly marked done (`[x]`), changed while done or previously mismatched, the daemon now runs that step's command check in the task's worktree in the background, one command at a time for a task and without blocking other tasks or `agent status`. A command that exits `0` within `[plan] check_seconds` (default `120`) marks the step `confirmed`, and a command that exits non-zero, is ended by a signal or runs past `check_seconds` marks it `mismatch` with its reason and saves its output under the task's `checks/<run>/<step>.log`. Commands that match `[plan] check_refuse` (`agent gate`, `make gate`) are not run and stay `declared`.
- [agent] [agent-core] **Action:** command checks in `.agent/plan.md` now run automatically at the end of a run; set `[plan] check_seconds = 0` in `agents.toml` if you want command checks disabled while keeping `exists` checks active.
- [agent] [agent-core] [agent-runtime] Stopping or pausing a task, or stopping or restarting the daemon while a step's command check runs, ends the check's process group (validated by its kernel start time) and loses no finished run or completed judgement: a restarted daemon re-runs only the command checks not yet persisted for that run and settles the run once without starting a second agent CLI run.

## 0.61.0 — 22.11.2026 — PR #179

### New features
- [agent] [agent-core] [agent-runtime] The daemon counts how often a team's lead sends an item's work back to the member. The lead says so with a line `RETURNED: 1.1` beside `STATUS:` in its final message (its role text prescribes it); the daemon counts the line only when the member's last run on the item ended `DONE` and the member is started again for it, and keeps what the lead told the member after the hand-over, whole, as the reason. A part of a split item is returned as `RETURNED: 1.1a` and has its own count; a return is saved with the end of the lead's run. An answer to a question, a bounce of the plan, a refused gate and a lead that writes no such line are never counted.
- [agent] [agent-core] `agent status` shows the count on the member's line, `claude-1  waiting, returned 3 of 5`, and on the round's line when one more return reaches the limit. The count survives a restart; a state written before it loads with none.
- [agent] [agent-core] **Action:** `[replacement] rejections = 5` is the limit the count is shown against; `0` shows the count with no limit. This version only counts and shows: it does not replace the agent at the limit.

## 0.60.0 — 22.11.2026 — PR #178

### Enhancements
- [agent] `agent status` and `agent status --running` again list who is in each team and what each one does: a line for the coordinator, the members, the workers and the reviewers whose review is not over, between the team's rounds and its count of tasks — for example `task-…  member  claude-1  running, last activity 2026-11-22 10:15:42 +01:00`. A reviewer that gave its report or was stopped is only counted in the `tasks:` line. The plans of the tasks and the parts of a split stay behind `--task`.

## 0.59.0 — 22.11.2026 — PR #176

### New features
- [agent] [agent-core] A `SPLIT: <item>` line the daemon cannot take (the item is split already, or the team has no such item) is no longer dropped without a word: it is recorded in the log and the history with its reason, and the coordinator is told on the bus what was refused, why and what to do instead (deliver the part of its round, describe the rest as a task of its own). The message wakes a coordinator that sleeps; the status the run ended with (`DONE`, `QUESTIONS`) is acted on as before. A coordinator that repeats the line is told as many times as a proposal is corrected (`[split] corrections`, two), and then only its own status counts. A line that is not `SPLIT:` and an item number (`SPLIT: none`) asks nothing.
- [agent] [agent-core] The first prompt of a fix pass writes its findings to `fix-pass-<n>-findings.md` in the lead's task directory, and the line that says the pass is still open and the request to correct a response name that file when it is there, so a lead that lost the findings reads them again instead of asking you.

### Enhancements
- [agent] [agent-core] Every wait line of a round (`agent status`, `agent status --json`) now says who owes it and since when: `an answer of the human, owed by the human since 2026-11-22T03:59:28Z` (the `waiting` field is the same, with longer text; `agent status` shows the time in your zone). The start is the question's for your answer and the end of the round's last run otherwise.
- [agent-core] A lead's response is judged only when it was given in a run that started at or after the review's verdict, never a message from before the review.
## 0.58.0 — 22.11.2026 — PR #175

### New features
- [agent] `agent status` and `agent status --running` print each team with its rounds and a count of its tasks by what they do: `tasks: 1 running, 1 waiting, 1 with questions; questions number 1 wait for answers (claude-1, task-…)`. A task that waits for the human's answer is named with the number of its questions file.
- [agent] [agent-core] [agent-runtime] [agent-web] Every list of `agent status` starts with the versions of the four crates, `agent 0.58.0 · agent-core 0.58.0 · agent-runtime 0.58.0 · agent-web 0.58.0`. When the daemon runs another build, a second line shows its versions and says that they differ; a daemon that tells none is shown as `daemon: version unknown`.
- [agent] `agent status --task` (and `agent status --running --task`) prints the task lines, their plans and their parts, as `agent status` printed them before.
- [agent] **Action:** a script that reads the text of `agent status` or `agent status --running` for the task lines must add `--task`; `agent status --json` is unchanged.
- [agent] `agent status --task` is refused with a team, a task or a round, which already show their tasks, and with `--investigators`; with `--json` it is accepted and changes nothing.

## 0.57.0 — 22.11.2026 — PR #174

### New features
- [agent] [agent-core] [agent-runtime] A commit that takes lines out of a test its `RED:` commit froze is now refused while it can still be undone: the `git` of every run an agent starts has a `commit-msg` hook that tells the agent the rule, which file and which `RED:` commit, and to make a `TEST-FIX:` commit of the test files instead. It costs no question to you, works for every CLI that commits through `git`, reads the branch and changes nothing (a commit that is already made is never touched), and keeps the repository's own hooks running. The hook reaches the run through its environment: nothing is written into the repository, and a commit the agent makes in another repository during a run runs that repository's own hooks. `commit_guard = false` under `[repos.NAME.checks]` turns the refusal off for a repository (the checks before a review stay); a repository without the table is not judged.
- [agent-core] The roles of a member, a coordinator and a solo agent say in one line that every change to a test after its `RED:` commit — also formatting, a refactor, a removed debug line — is a `TEST-FIX:` commit of its own, test files only.
## 0.56.0 — 22.11.2026 — PR #173

### Bug fixes
- [agent] [agent-core] Rejected publication no longer retries forever without an explanation: after `[publish] tries` failures (default 3), the lead gets one correction pass, then the human gets a question to retry or stop. Conflict publication now observes the same retry backoff.
- [agent] [agent-core] Publication questions notify the human and enter the questions status directly, without recording a run that never happened. Another failed publication waits while the lead already has a question open.
- [agent] [agent-core] [agent-runtime] A restart no longer loses publication retry counts or question identity. Interrupted question creation preserves existing questions and answers, adopts an answer already saved, and clears retry backoff only for the publication that was answered.

## 0.55.0 — 22.11.2026 — PR #172

### New features
- [agent] [agent-core] `agent status` writes every time in the zone of this machine, with the date and the offset valid at that moment, in the same form as `agent log` (`2026-11-21 17:28:53 +01:00 command: git status` instead of `2026-11-21T16:28:53Z command: git status`): `started 2026-11-21 13:29 +01:00` instead of `started 21-11-2026 13:29`, `last activity 2026-11-21 17:28:53 +01:00`, and in `agent status <round>` the round, run and snapshot times (`opened 2026-11-21 13:29:09 +01:00`). `agent status --json` and the files of the harness stay in UTC (RFC 3339).
- [agent] [agent-core] Every notification's `Time:` line and a waiting step's `next try` time are written in the daemon's local time zone with the offset of that moment: `Time: 2026-11-21 17:30 +01:00` instead of `Time: 2026-11-21 16:30`.
- [agent] [agent-core] [agent-runtime] `agent debug` writes every timestamp in `SUMMARY.md` and in the task bundle texts (`end.md`, `questions.md`, `gate.md`) in the zone of this machine (`2026-11-21 17:28:53 +01:00`) instead of UTC with the local time in brackets.
- [agent] **Action:** a script that reads the text of `agent status`, `agent debug` or the `Time:` line of a notification must read the new form; use `agent status --json` for machine-readable UTC status.

## 0.54.0 — 21.11.2026 — PR #171

### New features
- [agent] [agent-core] [agent-runtime] When a commit took lines out of a test that its `RED:` commit froze (and is not a `TEST-FIX:` commit of test files only), the checks before a review ask you about it at once, all such commits of the round in one question: each commit with its subject, its author and the lines it added and took out. What you answer is kept for the item until it is closed, by the commit and the path, also through fix passes, merges of `main`, the parts of a split (a new commit in a later part is asked alone) and a restart of the daemon. A new commit is a new question, which says what was allowed before. `refuse` is kept as well, also across the parts of a split, and sends nothing back to the team, which cannot undo a commit. A file you allowed or refused with an earlier version covers the commits that were in the round then, and no later one.

### Bug fixes
- [agent] [agent-core] The checks sent a round back to its team for a commit that was already in the branch, which the team could not repair, and asked you about the same commits again after every fix pass. Now the round is not sent back for it and no pass is counted; a commit you allowed or refused is never asked again.

## 0.53.0 — 21.11.2026 — PR #170

### New features
- [agent] [agent-core] `agent log` writes its times as a person reads them: in the zone of this machine, with its offset at that moment, in one form. For example `2026-11-21 17:28:53 +01:00 command: git status` instead of `2026-11-21T16:28:53Z command: git status`. The rows, steps, story and follow all show the same moment the same way; `--json` and the files of the harness stay in UTC (RFC 3339).
- [agent] `agent log --utc` prints the times as the files hold them, RFC 3339 with `Z`, as before this version.
- [agent] [agent-core] A `--since` or `--until` without a zone is read in the zone of this machine: `agent log --round <round> --since "2026-11-21 17:29"`. With `Z` or an offset it is read as written.
- [agent] **Action:** a script that reads the text of `agent log` must read the new form, or use `agent log --utc` to keep the old text.

## 0.52.0 — 21.11.2026 — PR #169

### Bug fixes
- [agent] [agent-core] [agent-runtime] A split pull request kept a stale gate commit after a conflict pass, and a checked-out part branch or detached worktree caused publication to fail or switch branches: publication now pushes the passing gated commit directly to the pull request branch without forcing or changing worktree checkouts, and refuses diverged remote branches.
- [agent] Harness prompts and documentation instruct agents and leads not to switch branches in their worktrees during round execution.
- [agent] The harness waits for its running gate to finish before reading the result; previously a stale record could send the lead back before that gate finished.

## 0.51.0 — 21.11.2026 — PR #168

### New features
- [agent] [agent-core] A task file can say what it is in one line: `Short desc: Fix the typo in the README`, among the `Allow:` lines before the brief (at most 70 characters, once; a longer, an empty or a second one refuses the file with its line number and what to do). `agent run --short-desc "Fix the typo" claude-1 "..."` gives it to a task given as text. A task without it has a description derived from its brief: its first sentence cut to 70 characters with a `…`.
- [agent] [agent-core] Every notification about a task or a team says in words what the task is: `Task:` with the description and `Task ID:` on a line of its own, the item's number and title after the fields when the notification concerns an item (the part's title for a split part), and at the end a block `TASK (<task>):` with the first sentences of the task's brief. For example:

  ```text
  Repo: team-agents
  Time: 2026-11-21 16:30
  Task: Notifications name the task in words; `Short desc:` in task files
  Agent: inv-claude-sonnet (claude, sonnet)
  Task ID: task-20261121-132909-y6mz
  Team: team-20261121-132909-4qem
  Status: ❓ waiting for answers
  Note: inv-claude-sonnet has questions (task-20261121-132909-y6mz)

  1.1 The daemon runs the command check of a step that became done, one at a time for a task, without blocking

  Questions number 4 of task task-20261121-132909-y6mz wait for your answers in /home/…/questions-4.md.

  TASK (task-20261121-132909-y6mz):
  The first sentences of the task's description.
  ```
- [agent] [agent-core] `agent status` ends the line of each team with its description in quotes, `agent status --json` prints the teams as a JSON array with each team's `short_desc`, and the summary of a team that the daemon sends carries it as the optional field `short_desc`.

### Enhancements
- [agent] [agent-core] **Action:** the text of the notifications changed (new order of the fields, new lines): a script that reads them must follow. The socket protocol only gained the optional field `short_desc` in version 6, which older negotiated protocols do not carry; replace the CLI together with the daemon.

### Bug fixes
- [agent-core] A team started before 0.51.0 from a task file that already had a `Short desc:` line was named with the label in notifications and in `agent status` (`Task: Short desc: Checks ask…`): now only the description is shown (`Task: Checks ask…`), and the excerpt under `TASK` no longer repeats the line.

## 0.50.0 — 21.11.2026 — PR #167

### New features
- [agent] [agent-core] [agent-runtime] `agent log --follow` with `--task`, `--agent`, `--run`, `--round` or `--team` now shows the work, not only the daemon's records: the agent's messages, commands and tool calls as they are recorded, across runs and restarts of the daemon, after the newest lines of the scope (`-n`, default 100; `-n 0` shows only what comes). When a run ends it says how, and what the round waits for next. `--no-steps` leaves the steps out. For example:

  ```text
  2026-11-21T12:50:00Z run run-…-2fqp started by inv-claude-sonnet on task task-…-8cgk of team team-…-4qem (solo) in round round-…-q1w2
  2026-11-21T12:50:03Z command: cargo test -p agent-core
  2026-11-21T12:50:41Z The tests pass; I run the gate.…
  2026-11-21T12:52:10Z info run_ended task-…-8cgk (inv-claude-sonnet) team team-…-4qem rounds round-…-q1w2 run run-…-2fqp: ended reported DONE
  round round-…-q1w2 waits for the delivering pull request to merge
  ```
- [agent] `agent log --agent <agent>`, `--task <task>` and `--run <run>` without `--follow` print the steps of the runs they cover between the daemon's records, the newest `-n` lines of both together; `--agent` covers every run of that agent, in every team.

### Enhancements
- [agent] [agent-core] **Action:** the text of `agent log` lines changed (`--json` did not): every line of a record now says what happened and to whom — the task and the agent, the team and rounds, the run, and in words for the common events (`queued ← waiting`, `run started by claude-1`, `ended reported DONE`, `item 1.1 in review ← in progress after a review verdict`) or as `key=value` for the others, with long values cut. A program that reads the text should read `--json`.

## 0.49.0 — 21.11.2026 — PR #166

### Bug fixes
- [agent] `agent status --running` showed the parts of a split that were already merged as `to do` and the parts after them as `waiting for`, while `agent status` showed them `done`. Every view now prints the same state for a part, and the running view leaves out the parts of an item whose parts are all merged.
- [agent] [agent-core] Opening the round of the next part right after a merge no longer writes `daemon_task_failed` for `round_wait` into the daemon's log: a round whose run is queued waits for that run, and only a round that waits for nothing is still reported.

## 0.48.0 — 21.11.2026 — PR #165

### New features
- [agent-core] [agent-runtime] `[plan] check_seconds` (default 120; `0` disables commands) and `[plan] check_refuse` (default `["agent gate", "make gate"]`) prepare plan step command limits and gate refusals. In the daemon, commands remain declared while existence checks continue.

### Enhancements
- [agent-runtime] Command-check output starts fresh on each attempt; preparation failures no longer name missing output files, and cleanup or output-read errors remain visible in mismatch diagnostics.

## 0.47.0 — 21.11.2026 — PR #164

### New features
- [agent] [agent-core] The pull request of each part of a split now says which split it belongs to: the original item and the part's letter, the other parts with their pull requests so far, who approved the split (the harness or you), and the tier the part asked for with the agent it was given. `agent status` shows the same in one line per part; what an old split did not record is shown as `not recorded`.
- [agent] [agent-core] When the team has no agent of the tier an item or a part asks for, you are asked once, in a questions file of the lead's task. A restart of the daemon, an answer or free text never asks again for the same wait; the question comes back only if the wait ends and a new one begins. An answer never lowers the tier.

### Enhancements
- [agent] [agent-core] The assigned agent of a part is kept across reviews and restarts, and the status reply carries it, with the waits for a missing tier and the asked marker, under a new socket protocol 6 that the CLI and the daemon negotiate (6, then 5, 4 and 3 as before): an older `agent` CLI keeps working against this daemon and only misses the new lines.
- [agent] [agent-core] The status replies of protocols 4 and 5 no longer carry the waits for a missing tier of 0.46.0, which an older CLI could not read.

## 0.46.0 — 21.11.2026 — PR #162

### New features
- [agent] [agent-core] An item and every part of a split are now given only to an agent of at least the tier they ask for (investigators above normal agents above workers; no `Tier:` and no tier in the split means normal). The first part of a split is handed to a fitting agent as well, not only to whoever was already running the item. A part for an investigator in a team with one investigator and one normal agent goes to the investigator, and a part for a normal agent never starts a worker.
- [agent] [agent-core] When the team has no agent of the tier an item or a part asks for, it waits and nothing is given lower. The wait is kept across a restart of the daemon, is logged once as a `team_changed` event with `kind = tier_wait`, and `agent status` shows it. The one-time question to you about it follows in the next version.
- [agent-core] The assignment text now says which tier was asked for and why this agent was chosen.

### Enhancements
- [agent] [agent-core] A fix pass after a review that asks for changes goes to an agent of at least the tier of its item or part, too: the coordinator keeps it when it qualifies, otherwise a qualified member does it on the same pull request and round, and with nobody qualified the item waits. `agent status` shows the wait of a ready later part before its round opens.
- [agent] A coordinator that is not of the tier of a part is no longer told to take that part over, and an unassigned coordinator is not given the delivery scope of a part.

## 0.45.0 — 21.11.2026 — PR #163

### New features
- [agent] [agent-core] [agent-runtime] `agent status <task>` and `agent status <round>` show plan steps with their marks and a done step's settlement: `confirmed`, `declared` or `mismatch`. The daemon checks `exists PATH` inside the worktree and retains judgements across restarts; steps without checks, reviewer checks and command checks remain declared.
- [agent-runtime] **Action:** history upgrades automatically to schema 17 while retaining older records. Keep a backup before upgrading if you may need to return to an older binary.

### Enhancements
- [agent] [agent-core] Plan status uses socket protocol 5. Older `agent` CLIs using protocols 3 and 4 still talk to the new daemon, without plan summaries; the new CLI falls back when talking to older daemons.


## 0.44.0 — 21.11.2026 — PR #161

### New features
- [agent] [agent-core] When the agent that took a task over goes bad too, or a lead given a member's work does, you are asked once in the task's questions file instead of the task just failing: answer `a` to start it once more in a new session, briefed; `b`, `ok` or anything else stops it — a member's work then goes to its lead. `[replacement] mode = "off"` asks nothing.
- [agent] [agent-core] [agent-runtime] Every hand-over of a task is logged as `task_handed_over`, with the agent it was taken from and the one that holds it now, for example `agent log --event task_handed_over`.

### Enhancements
- [agent] A restart of the daemon after a task was taken over goes on with the agent that took it, in its own session.
- [agent] [agent-core] A lead given a stopped member's work is told of it even when the daemon restarts, or the bus fails, before the lead was told.

## 0.43.0 — 21.11.2026 — PR #158

### New features
- [agent-core] A task-list item can name the kind of agent it needs with a line `Tier:` (`investigator`, `normal` or `worker`; an item without one asks for `normal`). An unknown tier is refused at its line. A list without `Tier:` lines reads as before. Nothing gives items out by tier yet.
- [agent-core] The choice of an agent by tier exists: it never picks an agent of a lower tier than asked (investigators above normal agents above workers), prefers a fitting member, takes the coordinator only when no member fits, and says when nobody fits. The daemon does not use it yet.

### Enhancements
- [agent-core] A recorded split plan can keep who approved it, the harness or you. **Action:** a plan written with this field cannot be read by an older `agent`, so keep a backup of `state.json` from before the upgrade; plans without the field load as before.

## 0.42.0 — 21.11.2026 — PR #160

### New features
- [agent] [agent-core] **Action:** a task whose new session goes bad too can now be taken over by another agent: list them in `[replacement] agents = ["claude-2", "inv-opus"]`. The first one that is free, not in the task's team and of the same or a higher place carries on in the same worktree and on the same branch, briefed on where the work stands, under the same name on the team's bus. `[replacement] replacements = 1` says how many times a task may be taken over.
- [agent] [agent-core] **Action:** a team member whose new session goes bad too, with no listed agent that fits — also when you list none — now stops, and the team's lead gets its work in a message on the bus, with its branch, its worktree and a briefing of what its runs left; the item is published when the lead ends `DONE`. Before, the member failed and you were asked. `[replacement] mode = "lead"` gives the work to the lead at once; `mode = "off"` keeps the old behaviour.
- [agent] [agent-core] `agent status` says from whom a task was taken over, for example `claude-2  queued, for claude-1`.


## 0.41.0 — 21.11.2026 — PR #159

### New features
- [agent-core] A pure table decides who takes over a task whose own agent cannot go on: the first idle agent of the same or a higher place (`[replacement] agents`, in the order you name them), otherwise the team's lead, otherwise you. The place of an agent is its tier: a worker below a normal agent below an investigator.
- [agent-core] The state keeps who held a task before the agent that holds it now, with the time, so that a task given to another agent still shows whose work it is. This part only decides and records; nothing acts on it yet. No migration: an older `state.json` loads as before.


## 0.40.0 — 20.11.2026 — PR #156

### New features
- [agent] [agent-core] [agent-runtime] A task whose session went bad goes on in a new session of the same agent: after the two retries of a run that ended without a `STATUS:` line, after the watchdog's last strike for a hung run and after the last turn-limit resume, the task is started once more in a fresh session instead of failing. Its first prompt is a briefing: why it was started anew, the task's whole prompt, the commits of its branch, the files it left uncommitted (kept in a snapshot first), its plan of steps and the messages of its team it had not read. When the new session goes bad too, the task fails as before.
- [agent-core] The new key `[replacement] new_sessions` says how many such new sessions a task gets: `1` by default, `0` keeps the old behaviour. The count is kept in `state.json`, so a restart of the daemon does not reset it.
- [agent] [agent-core] `agent status` says it on the task's line: `claude-1   queued, in a new session`.

### Bug fixes
- [agent] An item no longer stands behind a member the human stopped: when the lead ends `STATUS: DONE` with a passed gate, the item is published with the lead's branch.


## 0.39.0 — 20.11.2026 — PR #154

### New features
- [agent] [agent-core] [agent-runtime] When GitHub refuses to merge an approved pull request because it conflicts with its base, the lead of the round is sent to merge the base into its branch, not told to you at once. The result is gated and pushed, and the merge is tried again; a change to files the task does not allow is verified by the reviewers first, and `agent status` shows `waits for the lead's correction` while the pass is idle. The new `[merge] conflict_passes` setting (default `3`) limits these passes per round; when they are used up, or the lead gives no result, the lead asks you once in its questions file. `conflict_passes = 0` keeps the old behaviour.

### Enhancements
- [agent-runtime] A refused merge is told apart as a conflict or another refusal from GitHub's answer; a rate limit or a failing GitHub is still retried, not told.

## 0.38.0 — 20.11.2026 — PR #157

### New features
- [agent] [agent-core] [agent-runtime] A coordinator now proposes a split itself: it writes `split-proposal-<item>.json` in its task directory (the parts with their checks, dependencies, an estimate and a tier, and whether the scope changes) and ends its run with the line `SPLIT: 1.1`. A proposal that reads, has checks on every part, has no dependency cycle, stays within the size limit and keeps the scope is approved at once with no questions file, and its parts are recorded whole; the round goes on as the first part.
- [agent] [agent-core] A proposal with a fault goes back to the coordinator with its own text naming the part (does not read, a part without checks, a cycle, a part above the limit), at most `[split] corrections` times (default 2).
- [agent] [agent-core] You are asked once, in the task's questions file, when a proposal changes the scope and when the corrections are used up; the question says which condition failed and holds the proposal as the example of the verdict. A verdict `split` with the plan, as before, still works.
- [agent] A member that finds its item too big tells its coordinator, not you.
- [agent-core] New key `[split] unit` (default `"lines"`): the unit the size limit `part_limit` is applied to. Use `pages` or `images` for work that is not code. **Action:** none, the default is today's behaviour.

### Enhancements
- [agent-core] [agent-runtime] The history keeps a record of every decision on a split proposal. **Action:** the history database migrates to version 15 on the next daemon start; an older `agent` cannot read it, so keep a backup from before the upgrade.
- [agent] A restart of the daemon between a proposal and its decision, or between a correction and the next proposal, loses neither.

## 0.37.0 — 20.11.2026 — PR #155

### New features
- [agent-core] A split can now be written as a proposal: for each part its title, what it delivers, its checks, its dependencies, an estimate (a number and its unit, for example `900 lines`) and the tier of agent it asks for (`investigator`, `normal` or `worker`; none means `normal`), and whether the split changes the scope of the item. The approving verdict of today, without the new fields, is still read as before.
- [agent-core] The decision on a proposal exists: approve it with no human, send it back with the fault named by part (it does not read, a part without checks, a dependency cycle, a part above the limit), or ask the human when it changes the scope or the corrections are used up. The daemon does not use it yet.
- [agent-core] New keys `[split] part_limit` (the largest estimate a part may have, default 1500, `0` checks no limit) and `[split] corrections` (how many times a proposal goes back, default 2) in `agents.toml`; a file without `[split]` gets the defaults.

### Enhancements
- [agent-core] A proposal and its corrections are kept in `state.json` with the item, so a restart loses neither. The schema number stays 14 and the new fields are optional, so a stored split plan written by 0.36.0 loads, with its parts asking for `normal`. **Action:** a plan written by this version has fields an older `agent` rejects, so keep a backup of `state.json` from before the upgrade.

## 0.36.0 — 20.11.2026 — PR #153

### New features
- [agent] [agent-core] The coordinator's prompt now tells a lead when and how to report an item as delivered by another pull request of its team: the line `DELIVERED: #N` before the final `STATUS: DONE`, what the harness checks, and what a refusal means. A member is told what it means for its item.
- [agent] [agent-core] [agent-runtime] When the pull request named in an accepted report is closed without a merge, the item no longer waits for ever: the lead is told, the item goes back to its member in a new round and is published by its own pull request. `agent status` shows the old round as closed and the new one as open. A pull request that is closed and opened again before the daemon saw it closed is still waited for; one the daemon saw closed stays closed. A restart of the daemon at any point of this goes on from where it was. The returned item is published on a branch of its own, so it does not wait for the closed pull request.
- [agent] A failure to send the lead's notice no longer stops the daemon: it is logged as `bus_down` and sent at the next poll.

### Enhancements
- [agent-core] [agent-runtime] A closed delivering pull request is logged with its own `delivery_closed` warning event. **Action:** the history database migrates to version 14 on the next daemon start; an older `agent` cannot read it, so keep a backup from before the upgrade.

## 0.35.0 — 20.11.2026 — PR #152

### New features
- [agent] [agent-core] [agent-runtime] The daemon reads the plan a task keeps in `.agent/plan.md` at the end of every run and keeps each new version in the history; a missing plan and one that does not parse are recorded too.
- [agent] [agent-core] A solo agent, a member or a coordinator that ends `STATUS: DONE` while its plan is missing, does not parse, has a step still to do or in hand, or lost a step goes back to the same agent with the reason, at most `[plan] bounces` times per task (default 3, `0` only records).
- [agent] After that limit you are asked once, in the task's questions file, whether to go on as it is (`a` or `ok`) or send the run back once more.
- [agent] The first prompt of a solo agent, a member and a coordinator says how to keep the plan and its form, for example one step in hand and a step given up with its reason instead of deleted.

### Enhancements
- [agent] [agent-runtime] The plan stays out of git and out of the pull request: new worktrees ignore it, and a plan an agent commits by mistake is taken out of its branch by a commit "Keep the plan out of the delivery".
- [agent] Tasks that were open before this version are never sent back for their plan; their plan is recorded all the same.
- [agent-runtime] The history database migrates automatically to version 13 on the next daemon start.

## 0.34.0 — 20.11.2026 — PR #151

### New features
- [agent] [agent-core] [agent-runtime] The harness can check a coordinator's report that an item is delivered by
  another pull request of its team (`DELIVERED: #N`). It accepts it only when that pull request belongs to the team and
  the item's branch holds nothing outside it or the base branch; otherwise the lead is told why. An accepted item opens
  no pull request, `agent status` shows `delivered by PR #N, waits for its merge`, and when #N is merged the item is
  done as `done, delivered by PR #N`. A stop and a resume of the team in between change nothing: the item still
  waits, opens no second pull request and closes at the merge, also when it is a part of a split item. Coordinators are not told about the report yet:
  that and the return to work when #N is closed without a merge come in the next version.

### Enhancements
- [agent-core] The state file is now schema 14 and still reads every state written by earlier versions; an older `agent`
  cannot read a state written by this one, so keep a backup from before the upgrade.

## 0.33.0 — 20.11.2026 — PR #150

### New features
- [agent] [agent-runtime] When the daemon starts, every task whose run was cut by a crash or a stop of the daemon gets a snapshot of its worktree if its round is still open: all uncommitted, staged, deleted and untracked files (binary ones too; ignored files are left out) are kept as a commit under `refs/agents/snapshots/<round>/<task>/<n>`, without changing the worktree, its index or its files.
- [agent] `agent status <round>` shows the last snapshot of each task at the end of the round view, for example `snapshot task-… number 1 at 14:05:10, 4096 bytes`.
- [agent-core] [agent-runtime] The new optional `[snapshot] warn_mb` setting (default `200`) sets the size in megabytes above which a snapshot is logged with a `snapshot_large` warning, and the history database migrates automatically to version 12 on the next daemon start.

### Enhancements
- [agent-runtime] Snapshots are recorded in the history database (`snapshots`) and can be read back by round.

## 0.32.0 — 20.11.2026 — PR #149

### Enhancements
- [agent-core] The core can now read, write back and compare the plan of steps a task will keep in its worktree;
  nothing the daemon or the CLI does changes yet.

## 0.31.0 — 20.11.2026 — PR #148

### New features
- [agent] [agent-core] An explicit split approval records every part together. Each part gets its own round and pull
  request when its dependencies have merged; the item stays open until its last part merges, also after a restart.
- [agent] [agent-core] `agent answer` reports which split parts were recorded or why approval was refused, and
  `agent status` shows each part as done, in progress, waiting for a dependency, or to do.

### Enhancements
- [agent] [agent-core] The CLI negotiates socket protocol 4 for split details. Older clients keep protocol 3, and
  the new CLI falls back to protocol 3 when talking to an older daemon.

## 0.30.0 — 20.11.2026 — PR #147

### Bug fixes
- [agent] [agent-runtime] [agentbus] An agent that works in two open teams gets a message from a team, and wakes for
  it, only in that team: its session in the other team no longer reads it and acts on it, and reading in one team
  no longer marks the other team's messages as read. A running or configured agent is no exception.
- [agent] [agent-runtime] [agentbus] `agent say <task>` to a solo task reaches that task's session only, also when the
  agent is in an open team.
- [agentbus] A reservation belongs to the task that took it: the same agent's run in another team can no longer
  release it or free it when that run ends.

### Enhancements
- [agent] [agent-core] `agent run` says which of its agents are also in another open team, for example
  `codex-1 is also in the open team team-… (task task-…): its messages there do not reach this team`.
- [agent] [agentbus] A message from a team to a name that is not in that team is refused with the list of the team's
  members. The history of `read_messages` and `read_message` show a session nothing of the agent's other teams.
- [agent] Team members are told that only their own worktree and branch are theirs to change, and that a message
  naming another task's branch is not for them.

## 0.29.0 — 20.11.2026 — PR #146

### Enhancements
- [agent-core] Team state can retain complete split plans with lettered parts, deliverables, checks and dependencies.
  In this version nothing runs those parts and answers do not activate splits.
- [agent-core] **Action:** State files now use schema 13 and older states migrate automatically without changing
  their history. Keep a backup before upgrading: older binaries cannot read the upgraded state.

## 0.28.0 — 20.11.2026 — PR #145

### Bug fixes
- [agent] [agent-core] When a round has findings only you may allow and findings the team can fix, you are asked
  about your part before the team starts its next pass. Your question uses no team pass and does not give the team
  more passes than it had.
- [agent] [agent-core] What you allowed for a file is asked about again when the team changes that file afterwards.
  Allowing a protected file no longer allows a lint suppression or another finding of the team's added to it.

## 0.27.0 — 20.11.2026 — PR #143

### Bug fixes
- [agent] [agent-core] [agent-runtime] A pause of the network or of GitHub no longer stops the daemon: the round waits
  and the step is tried again by itself, 30 seconds after the failed call, then after a pause that doubles up to 10
  minutes, while the other teams go on.
- [agent] A failure of git while the daemon reads a worktree's commit (before a merge, after a fix, or the commit a
  reviewer verified) or prepares a second opinion no longer stops the daemon: the step waits.
- [agent-runtime] **Action:** The history learns the daemon's newest log events (it refused them before, and
  `build_directory_removed` on histories made before 0.19.0); `history.db` is migrated to version 11 at the start of
  the daemon.

### New features
- [agent] [agent-core] `agent status` says what a round waits for at GitHub, for example `waits for GitHub: refresh the
  description of the pull requests, tried 4 times, next try 01:07`; the log has one `github_step_waiting` warning when
  a step starts to wait and one `github_step_resumed` when it goes through.
- [agent] When GitHub or git refuses a step for good (a 404, a token that may not do it) you are told once while it
  waits, and `agent resume <team>` tries it again at once without starting any task of the team.

## 0.26.0 — 20.11.2026 — PR #142

### New features
- [agent] [agent-core] `agent run --allow-unpushed-base` permits an unpublished base explicitly, prints its
  commit count and first commit, and retains that evidence across daemon restarts in every pull request.

### Bug fixes
- [agent] [agent-runtime] `agent run` fetches the base from origin before starting and refuses unpublished
  commits or a failed fetch, so teams no longer inherit unpushed commits silently.

## 0.25.0 — 20.11.2026 — PR #141

### Enhancements
- [agent] **Action:** The first implementation is removed from the repository: the Bash `agent`, its unfinished Go
  version, the terminal panel and the old web interface (`agent live`, `agent web`), their tests and the installer.
  The Rust `agent` and `agentbus` are what is left. An installation of the old version can no longer be installed
  or updated from this repository; git's history has it.
- [agent] `make gate-full` checks `agentbus` and the Rust workspace only. `make unit-bats` does nothing and stays
  until the CI workflow stops calling it.
- [agent] The README describes the Rust `agent` alone: how to build it, set up its home and start the daemon.

## 0.24.0 — 20.11.2026 — PR #139

### Bug fixes
- [agent] A coordinator or member whose run sleeps can review another team while remaining excluded from its own.
- [agent-core] Reviewer stories no longer claim that deterministic assignments were random.

### Enhancements
- [agent] [agent-core] Reviews, verifications and second opinions choose investigators in a fixed order: first those who have not worked for the team, then those asked longest ago, with work for other teams breaking ties.
- [agent] [agent-core] A round without enough reviewers, a second opinion nobody can take or a failed reviewer nobody can replace says it waits for a free independent investigator.

## 0.23.0 — 20.11.2026 — PR #140

### New features
- [agent] [agent-core] `agent status --investigators` lists every configured investigator with its last two activities in the teams that are not closed, newest first, for example `task-…  reviewer  inv-opus  for team-…  done at 12:15:15, 2nd review finished`; one with nothing to do shows `free, no activity in an open team`.

### Enhancements
- [agent] [agent-core] A reviewer's line in `agent status` and `agent status --running` no longer says `waiting` between reviews: it says `working`, `done, 1st review finished 12:08:17`, or `stopped at 12:10:00, reason: the human stopped it`.

## 0.22.0 — 19.11.2026 — PR #137

### New features
- [agent] [agent-core] The daemon remembers each investigator's work for a team: crew membership, reviews, verifications and second opinions, including when they were requested, reported, stopped or failed.

### Enhancements
- [agent-core] **Action:** state files move to schema 11. Older files migrate automatically, rebuilding investigator activity history from the crew, reviews, fix passes and second opinions they retain.

## 0.21.0 — 19.11.2026 — PR #132

### New features
- [agent] [agent-core] When free disk space falls below `disk.low_free_gb` (default 100 GB), `agent status` shows one line with the free space and the limit, and you get one notification listing the five largest worktrees.
- [agent] [agent-core] **Action:** a new optional `[disk]` section with `low_free_gb` and `min_free_gb`; without it the defaults apply. When free disk space falls below `min_free_gb` (default 20 GB), `agent run` is refused with the free space and what to remove; queued rounds wait and go on by themselves when space is back.

### Bug fixes
- [agent] When the state cannot be saved, the daemon first runs the notification command with the reason, then stops as before; before, it stopped without telling anyone.

### Enhancements
- [agent] [agent-runtime] Build directories (`target/`) are removed when their round closes, and a reviewer's is removed at the end of its run when free space is low, so builds no longer fill the disk.
- [agent] The findings comment of a pull request is a list with counters, and closed findings are folded in one block, instead of a table.

## 0.20.0 — 19.11.2026 — PR #136

### Bug fixes
- [agent] A reviewer's report that is right for one item of a pull request and wrong for another no longer stops the
  daemon: the report goes back to the reviewer with the refused line and the answers allowed there, and nothing of it
  is recorded.
- [agent] A lead's explanation of a finding is kept for every item of the pull request, also for an item that joined
  it later; before, it was kept for one item only and the verifiers' answers were refused for the other.
- [agent] [agent-core] At its start the daemon repairs a state in which the items of one pull request disagree on a
  finding, and logs each repaired finding as `restart_corrected`.
- [agent] After a restart, a reviewer whose report was not taken is asked again, and a round no longer says it
  waits for an answer of the human because a reviewer that was replaced had failed.

### Enhancements
- [agent] [agent-core] The verifier's brief names beside each open finding the answers it may get, for example
  `ANSWER: FINDING 28: ACCEPTED — why or REJECTED — why or RAISED [BLOCKER] — why`, and the report is read by the
  same list.

## 0.19.0 — 19.11.2026 — PR #134

### New features
- [agent] [agent-core] A task list can start with lines `Allow: <path or glob>`, for example
  `Allow: tests/golden/*.txt`. The checks before a review no longer ask you about changes to those paths.
  `AGENTS.md`, `CLAUDE.md` and `.github/workflows/` can never be allowed this way: `agent run` refuses such a task list
  and starts nothing.
- [agent] `agent run` prints the allowances when the team starts, and the pull request lists what the round changed
  under them in `## Allowed beforehand`.

### Enhancements
- [agent-core] Moving a file from one protected place to another now asks about both places, not only the old one.
- [agent-core] The state file is migrated to the new version when it is read; a brief that started with an `Allow:`
  line before is kept as it was.

## 0.18.0 — 19.11.2026 — PR #133

### New features
- [agent-core] `[build] incremental = true` in the configuration turns incremental compilation back on for agents
  and the gate.

### Enhancements
- [agent] [agent-core] [agent-runtime] [agent-web] The build directory of a task's worktree is about three times
  smaller (13 GB → 4 GB after one gate): less debug information in development and test builds.
- [agent] [agent-runtime] Agents and the gate build without incremental compilation.

## 0.17.0 — 19.11.2026 — PR #131

### Bug fixes
- [agent] A message sent to a lead during a fix pass no longer loses the lead's fix response.
- [agent] [agent-core] A lead is woken at most twice for the same message, also after a restart of the daemon.

## 0.16.0 — 19.11.2026 — PR #130

### Bug fixes
- [agent-core] A reason after `RESOLVED` or `FIXED` is accepted, for example `FINDING 3: FIXED — moved the check`;
  before, such a line was refused and the round stood still.
- [agent-core] A lead's answer to a finding that does not block (`[MINOR]`) is accepted instead of refused.

### Enhancements
- [agent] [agent-core] A correction sent to an agent quotes the refused line and says what is wrong with it.

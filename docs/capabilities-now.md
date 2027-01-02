# team-agents — capabilities now

Live = main f14b687d9 (agent 0.525.0 · agent-core 0.439.0 · agent-runtime 0.332.0 · agent-web 0.166.0) since 16:51 CET 02.01; the host helper and both supervisor containers run the same version. New live: #1377 (`agent hostctl rebuild --force` builds the image of `origin/main` and restarts at once, without waiting for running runs; refused unless the helper's `allow_force` is set, which it is here. It replaces, for a merged bug fix, the old way of a normal rebuild, a wait and then `restart --force`: the supervisors now ask `rebuild --force` once right after a bug fix merges; any other merge still gets a normal rebuild, forced only after the 30-minute wait, and a daemon that is only slow is never forced); #1375 (#1328 point 4: a rebuild that starts over because main moved keeps the deadline of its first wait, so it holds the helper at most `wait_minutes` in all, not per start-over). Also live: #1360 (`agent hostctl host` also lists the five processes that used the most CPU and the five that wrote the most to disk in the last second, with the task each belongs to); #1371 (#1364: a reviewer whose run was cut is told the pull request's head again when it goes on, and its worktree is put back at that head). Still true: a normal hostctl rebuild waits behind working teams and rarely finds a quiet moment; the drain (#1328, item 2.1, PR #1374) is not live. Also live: #1367 (the /supervisor room reads like a messenger: the human's entries on the right, supervisors', daemon's and questions on the left; the daemon's entries green); #1363 (`agent hostctl host` names the agent binary's version, #1362 fixed); #1356 (t40m item 1.3: a supervisor reads `agent log --calls` (-f), `--models`, `--reminders` through the daemon — verified from astra; a view over 4 MiB is refused with 'narrow it: a smaller --days'). Open: #1366 (a duplicate proposal of the same command and target goes to the human after the first ran). Supervisors now: pilot (Claude opus, test-claude) and astra (Codex gpt-6-astra, std-openai, own container team-agents-supervisor-astra, netblocked, no GitHub token), `[supervision] agreement = "lead"`, objection 15 min, lead 24 h in table order (the pilot leads first after every daemon start): a changing request of one becomes a proposal; another's vote decides, a lead's own proposal runs at the end of its objection time without a no (seen live: P-1 on the lead's yes; P-2, P-3, P-4 at their deadlines — so every pilot answer waits the full 15 min). Main 1649076d5 (agent 0.520.0 · agent-core 0.437.0 · agent-runtime 0.331.0) adds #1356 (t40m item 1.3, merged 10:36, live after the next rebuild: a supervisor without a local history reads `--calls` (also `-f`), `--models` and `--reminders` of `agent log` through the daemon, with bounded reads; every `agent log` view now works for a supervisor). Live now: #1359 (e4ac item 1.1, merged 07:57: `agent hostctl host --config <hostctl.toml>` — and a supervisor's `agent hostctl host` — shows load, CPU busy/idle/disk wait, memory and swap, free disk and the daemon's services, also while a rebuild waits; its last line names agent-core's version as the agent's, #1362, my fix in work); #1358 (rpge item 3.1, merged 03:21: a supervisor's question with "Choose one:" and a)/b) lines shows radio buttons on /supervisor; one click answers it as a reply); #1355 (772j item 3.1c, merged 00:17: the lead's own proposal runs when its objection time ends without a no vote, once, also after a restart; one whose target is gone is dropped; task 5 complete); #1353 (rpge item 2.1, merged 23:41: a room post carries a request id, so a retry after a slow daemon writes no second entry and a late post is not reported as failed; fixes #1343); #1351 (t40m item 1.2, merged 21:43: a supervisor without a local history reads the `--show` views and `--stats` of `agent log` through the daemon; `--calls`, `--models`, `--reminders` follow with #1356); #1352 (rpge item 1.1, merged 18:29: the /supervisor page loads the room once, then appends only new entries; an opened entry stays open); #1335 (772j item 3.1 parts b+c, merged 18:01: a proposal the supervisors cannot agree on by its deadline goes to the human once, with every vote and `agent vote P-N yes|no`; votes stay blind in the history until resolution — no voter name in vote audit rows; history migration 105 with proposal_opened/voted/resolved log events); #1347 (cgjh item 2.2: answering `a` or `run: <agents>` on the post-merge produced-list question starts the produced task list as a new team at or after the merge commit); #1331 (t40m item 1.1: a supervisor reads the story of a round or team, `agent log --round/--team`, through the daemon, with byte budgets; fixes #1344); earlier: #1348 (#1152: a failed stage check's log is read back only from a regular file of its own — no symlink, hard link or FIFO); #1341 (cgjh item 2.1: when the PR of an item that produces a task list merges, the human is asked whether to start it as a new team: `a`, `run: <agents>`, `b`); #1346 (Roadmap). Both containers reject private networks (LAN, tailnet, host bridges; D839). Earlier: #1340 (cgjh item 2.1 part a: the question types, answer parser and store for a produced task list; no behaviour yet, the rest of 2.1 in work); #1333 (an item that produces a task list goes back to its team when the list is missing or `agent run` would refuse it); #1337 (my fix: a STATUS line an agent only quotes inside a code block no longer counts as its status; the first one outside fences wins, a fenced one only as fallback); #1327 (task 5 item 3.1 part a: an agreed proposal runs as its proposer asked, one the supervisors cannot agree on goes to the human, one whose target is gone is dropped; part b in work); #1330 (an item can name the task list it produces, `Produces: task-list PATH`; `agent run --check -f FILE` checks a task list without starting it or asking the daemon); #1332 (my fix: a host action the busy daemon read but acknowledged after the helper's 10 s counts as written, so the next identical status is not written again); #1329 (my fix: the host helper reads the daemon's acknowledgement of a room entry, so a supervisor's repeated status answers write one room entry until the outcome changes; before, each was written and logged as a failed audit); the pilot writes a task file in its work/tasks-drafted/ and, after the assistant's review, starts the team itself (first: t40m, 31.12 19:25); #1326 772j task 5 item 4.1 (the room shows each proposal when it opens, and every vote with its reason once it is resolved; under agreement "lead" the lead answers first), #1324 772j item 1.3 (`agent vote P-N yes|no --reason "..."` and `agent proposals`: supervisors vote blind and see only their own votes until a decision; the human sees every vote and the human's vote decides at once; no execution of an agreed proposal yet — item 3.1); the pilot answers checks questions whose every issue is a changed existing test (`checks = "test_changes"`, D810). A normal hostctl rebuild waits up to `wait_minutes` (30 on this helper until the drain is live) for no run to be cut and never fires while a team keeps working; its start-overs after origin/main moves share that one deadline (up to 3 passes, #1375), and meanwhile a supervisor's `hostctl status` is refused (the helper serves one request at a time; #1376). Before that, live since 14:14: #1323 (one room entry per change of a supervisor's status outcome), #1309 (#1223: an answer to a member's questions is also sent to the team's coordinator), and before them, live since 11:55,  agent 0.500.0 · agent-core 0.421.0 · agent-runtime 0.322.0 · agent-web 0.161.0 since 11:55 CET 31.12 (my --force restart; the host helper agent-hostctl.service runs the host binary ~/.local/bin/agent 0.499.0 since 11:53). Since 31.12 08:40 the pilot asks for the rebuild after a team merge (D782); since 31.12 ~12:00 the pilot also has `revive` (restarts a daemon still silent 2 min after systemd's own restart; a busy daemon is alive, #1322); a rebuild that waits for quiet runs gives up after origin/main moved 3 times. Live since 11:55: #1321 (#1314: `agent answer` takes the open round-overdue question of a stopped task, so a supervisor can answer it), #1296 (supervise skill: watch routine, notify; docs/capabilities-now.md, listed in supervisors' wake.md via `[repo] supervisor_documents`), #1322 otqk 1.1 (#1313: `agent hostctl status` reports a daemon that does not answer in 10 s as alive but busy, exit 0; only a daemon that is not running or closes the connection is silent, so a supervisor's watch never restarts a busy daemon — host binary reinstalled 11:53), #1320 772j task 5 item 1.2 (with two or more supervisors a changing request of one of them — an answer included — becomes a stored proposal and wakes the others; at most 128 proposals and 1 MiB, past that the request is refused; no voting or execution yet), #1318 a95h 3.1 (below `low_free_gb` with `[disk] reclaim` the daemon releases the build directories of ended reviewer runs once per crossing and the low-space notice says `Reclaimed: <N> GB from <K> build directories, <T> teams removed`), #1317 a95h 2.1 (below `low_free_gb` with `[disk] reclaim` the idle scan removes a finished team at once), #1312 (a supervisor's room turn carries only the last 24 h of the room; the /supervisor page opens at, and follows, the newest entry, oldest at the top), #1315/#1316 772j task 5 items 2.1/1.1 (pure `decide::agreement`, the agreement keys + proposal state, no behaviour yet), #1319 tests only (#1304 closed). Live: #1310 supervisor runner asks status every 5 min, scans notifications every 5 s, stall poll every 5 min; the pilot answers team questions itself through `agent answer` (4 delivered 30–31.12) and leaves checks questions to the assistant (#1298 ia5c 1.1 = #1191: an answer saved while the asking run goes is sent to that run on the bus at once; #1308 a95h 1.1 `[disk] reclaim` key, default true, behaviour comes with items 2.1/3.1; #1303 room: no To field, Markdown lists, supervisors told to format; #1302 #1232 allowances in the PR description; live `[verify] gates_at_once = 1` since 20:30 (load); pilot supervisor WITHOUT `revive` since 20:56 (#1313: its runner restarted a busy daemon), `agent notify` and `agent hostctl status` work for it; a supervisor cannot answer a question of a stopped task (#1314); #1307 agent notify + hostctl rules files, 17:4xZ 30.12; #1305 hdv8 2.1 four flaky tests; #1300 room questions, 15:3xZ 30.12; #1299 hdv8 1.1 = #1218 fix, 14:16Z; #1301 2c7i 1.1 = #1233 fix, 13:23Z 30.12; #1295 my [web] allowed_tags, 12:0xZ 30.12; #1294 supervisor label + yellow, 11:5xZ; #1293 my fix of #1291, 08:23Z 30.12; #1292 jghf item 1.1 = #1283 fix, 08:02Z; #1290 jghf item 2.1 = #1287 test fix, 06:35Z; #1289 my fix of #1069, 06:07Z; #1288 8eot item 3.1 = #978 fix, 05:39Z; #1281 8eot item 2.1 = #1270 test fix, 04:31Z; #1286 my fix of #1285, 04:13Z; #1284 my fix of #1282, 03:39Z; #1280 8eot item 1.1 = #1271 fix, 03:04Z; #1279 supervisor container template Exec fix; #1275 3yas item 3.1 = #1247 fix, 02:01Z 30.12; #1278 my fix of #1277, 00:39Z; Roadmap #1276; #1274 supervisor task 4b, team j66c, squash-merged by the harness 23:18Z 29.12; #1272 3yas 2.1 = #1261 fix 21:06Z; #1269 2.2b 20:19Z; #1268 #1255 fix 17:45Z; #1264 2.2a; #1265 my #1266 fix), agent 0.490.0 · agent-core 0.413.0 · agent-runtime 0.321.0 · agent-web 0.159.0 — live runs the same since 17:5xZ 30.12; a supervisor with `notify` sends the human a notification with `agent notify "<title>" [text…]` (the live ntfy script starts a supervisor's title with ⭐⭐⭐), and the host helper authenticates with agents.toml plus the rules files (#1307); removing a team ends its worker requests and a request whose requester is gone fails instead of being requeued (#1218, PR #1299, team hdv8); the Supervisor page shows each team questions file as a collapsed room entry (`question`, task, title, open/answered and who answered; the arrow opens the whole file with its verdicts), and a supervisor's `answer` action entry names the question it answered (#1300); the supervisor pilot has every daemon permission (answer … run, notify, revive) and GH_TOKEN (write; main held by the protect-main ruleset); the host helper `agent hostctl serve` runs on the host (~/.config/team-agents/hostctl.toml: restart + rebuild from the public https origin, allow_force); a security check that blocked a round is checked again after the round's fix pass, also when the tip did not move (#1233, PR #1301, team 2c7i); the text forms of `agent status` work where secrets, state and bus cannot be read (a supervisor's run): the pool section becomes one `pool: not readable here (…)` line (#1283); a running supervisor reads its token again after a daemon restart and goes on without being restarted (#1291, verified 09:26); web POSTs (answers, room) are let in for a listed login (`[web] allowed_logins`, untagged devices) or a device carrying a tag of `[web] allowed_tags` (tagged devices get no login from tailscale serve; the dashboard asks the local tailscaled's whois for the last X-Forwarded-For address and acts as `<device>@<tag>`; the web container mounts tailscaled.sock) — live `allowed_tags = ["tag:trusted"]` (#1295); the Supervisor room names a supervisor with its cli and model (`supervisor pilot (claude opus)`) and shows its entries in yellow (#1294); a round whose test census is still listing shows "a gate of the harness, owed by the harness", no longer a false "owed by the human" (#1069); `agent remove` deletes the files in a background job and answers when they are gone, the CLI waits without the 30 s limit; the inline half (measuring, bundle, PRs) still holds the daemon for seconds (8 s for a 16-task team) (#978); a supervisor's run can read its hostctl.toml (#1282); the daemon keeps supervisor-socket/ across its restarts so a supervisor container keeps its mount (#1285, verified 06:42); text `agent status` fails in a supervisor run, use --json (#1283); a run's place that appears while it is resolved is retried (3 attempts), and an unresolvable place is named in the error (#1271); reviewers and second opinions of a split part are told the part, its deliverable and checks, and the merged, open and later parts, the model-written fields as JSON data (#1247); a short-lived process in the daemon's cgroup at start no longer costs the run limits (#1277); the next part of a split item gets its worker steps again (#1261); a supervisor's hostctl calls need its own token once supervisors are configured (tokenless only without supervisors; upgrade the host hostctl service first) and are written in the room (2.2b); a member's DONE for a round stands until a send-back (#1255); supervisors' socket actions, refused ones too, are written in the room (2.2a); a confirmed blocker the human accepted in a questions answer is settled (#1266); supervisor tasks 4 and 4b are complete (teams tezo and j66c removed); the supervisor pilot is LIVE since 03:06 CET 30.12: `[supervisors.pilot]` (claude opus, account test-claude, permissions ["answer"], checks "none") in container team-agents-supervisor-pilot.service, subscribed to supervisor.sock; it may answer plan questions and post in the room; no hostctl (no agent-hostctl.service on this host), no GitHub token; test-claude agents stay out of new teams while it runs. Three bug teams running since 11:21 CET 30.12: 2c7i (#1233, #1232), ia5c (#1191, #1223), hdv8 (#1218, flaky #1251 #1224 #1157 #1201). Supervisors answer a room message one after another, each seeing the earlier replies and actions; a part is completed while it runs (`turn_minutes` from the run's launch, queued time excluded); (on main, #1274) the acknowledgement that starts a part issues a per-run credential, delivered as `AGENT_ROOM_TURN` only to the carrying run and masked in the room; only a post or pass carrying it completes the part, also after a daemon restart; a repeated acknowledgement discloses nothing, so a lost first reply leaves the part open until `turn_minutes`; a legacy running part without a credential still completes by name. Room text is masked for every secrets.toml value and both tokens (#1243); the dashboard's Supervisor page shows the whole room (#1249) and lets an `allowed_logins` user write to all supervisors or one (`POST /supervisor/say`, 16 KiB, #1257); `[supervisors.NAME]` tables keep their order from agents.toml (#1246); a supervisor's wake prompt carries the room's context (#1253). Security paths include the dashboard's write code (D690). New `[supervision] turn_minutes` (10), `posts_per_hour` (6), `room_keep` (200); the human writes to the supervisors with `agent say --to-supervisor "…"` and reads the room with `agent room` (supervisors: `agent room post|pass`) (#1237, #1239). A per-item coordinator is told not to hand out task-list items on the board (prompt, #1241); nothing in code stops it (#1240). history version 103 on main (102 live). A supervisor's `wake.md` lists the human's documents (`AGENTS_HOME/supervision/documents/`, `[repo] supervisor_documents`, `[supervisors.NAME] documents`) with first heading, size and changed mark (#1226). A security BLOCK fixed without a new commit is never rechecked at the same tip and asks no question (#1233): clear it by hand. `agent supervise` runs its model in the full sandbox with a cgroup of its own (#1222); a supervisor reads history rows, follow and `--show log` through the daemon — the story and other `--show` views, `--stats`, `--calls`, `--models`, `--reminders` still need the local file (#1221). `[investigators.NAME] security_only = true` makes an investigator a security checker only: never a reviewer, an investigation answerer or a team member (#1227). A supervisor holding the `notify` permission can file a notice to the human through the daemon, at most 30 an hour; every supervisor request, refused ones too, is in the history as `supervisor_requested` (#1214). New teams merge by squash (`merge_method = "squash"` in rules/team-agents.toml; team 74zz predates it and still merge-commits). Delivery and publication count a recorded squash merge as merged (#1209); security checker runs are kept in the history (#1212). `agent hostctl rebuild` exists (#1177); merged items and rounds record their final head and merge commit (#1202). `agent unhold <agent|account>` lifts a provider hold at once, human only (#1204). Since 0.456.0: the gate checkout is /tmp/vXXXXXX (#1194); `[security] level = "strict"` gives Codex split investigations the reader profile (#1193, #1197) — strict is OFF live; every run's TMPDIR is its private /tmp/tam/<task> (#1195); the commit guard asks the daemon for worker requests in sandboxed runs (#1190, #1174). Known: `agent status` can time out for ~30 s while a slow owner pass runs (#994).

Every guardrail of the harness (trigger, action, key or fixed constant, decide/act `file:line`, test) is catalogued in `docs/guardrails.md` (#484); use it to answer "what does the harness do when ...". What in the harness assumes a Rust code repository (36 rows, for a TypeScript and a PDF project) is in `docs/project-assumptions.md` (#488).

Only what works now; no history.

## 0. Quick facts

- **A task moves to another agent without `agent remove`.** It keeps its worktree, branch, PR, review state and
  findings. The daemon does it by itself when an agent is busy elsewhere (`[replacement] busy_after`), a provider
  refuses a run, `[limits] round_minutes` passes without a PR in review, or a member fails. A new session of the
  same agent follows a context bound or a daemon restart. Either way the run is briefed from the last checkpoint.
- **A soloist or coordinator that reports `STATUS: FAILED` after a tool call climbs the ladder** (agent 0.175.0, #426):
  a new session, then another agent of `[replacement] agents` in the same worktree, then the human. A lead failing in
  a merge conflict pass keeps the conflict escalation; `[replacement] mode = "off"` keeps the failure final.
- **An investigator's solo or coordinator task can go to a normal agent** (agent 0.174.0, #422): when no investigator of
  `[replacement] agents` is free, the ladder hands it to the first free normal agent of the list (never a worker);
  before, it went to the human.
- **`agent swap <task> <agent>`** is the human's lever. It hands a solo, coordinator or member task to any configured
  agent of any tier except a worker. An ongoing run is ended first, and the next run is a new session in the same
  worktree and branch. Since agent-runtime 0.232.0 (PR #864, after the incomplete #861; #860) a sandboxed run on a branch of the first agent
  (`agents/<old agent>/...`) is also granted that agent's ref and reflog directories, so it can commit.
- **`agent add <round> <agent>`** (agent 0.178.0, #428/#429; solo → team agent 0.179.0, #431) adds a free agent to the team that owns an open round: own
  task, worktree and branch; the team is told on the bus; the team's next ready item goes to it. Prints
  `<agent> joined <team> as <task> (<round>)`, or one refusal line with exit 1. On a solo task the solo becomes the coordinator
  (same task, worktree, branch, round, PR and session; prints `(<round>; <agent> now coordinates)`), and gets the coordinator's
  role text once, with its next run after it reports (again once after a daemon restart).
- **`agent renew <task>`** keeps the agent and starts a new briefed session.
- A run that ends before its CLI made a session (a void run) forgets that session: the next run starts a new one instead of resuming a session that does not exist. Its briefing and renewal are not used up (PR #696).
- **A refused investigation answer or failure notice does not stop the daemon** (agent 0.180.0, #432): the bus's
  refusal is logged once (`investigation_undelivered`, warn), the message is kept in `state.json`
  (`pending_investigation_deliveries`, omitted when empty) and retried on every tick and after a restart; it is
  dropped when the requesting task has ended. Other bus failures of those sends (bus down, unclassified) still stop it.
- **An investigation starts at the branch the requester has out** (agent 0.267.0, #675): after a per-item rename too; when the branch cannot be read, the registered one is used; a request whose branch names no commit fails alone and the daemon goes on.
- **Commit guard stays quiet and quick** (agent-runtime 0.191.0, #674): `git init`/`git clone` inside a run print no
  repository errors from the guard; a guard that does not answer within 5 s allows the commit with a warning.
- **`agent status --running` lists teams waiting for human answers** even without an open round (agent 0.268.0, #674).
- **Plan correction prompts and checkpoint messages name the offending line and the rule** (agent-core 0.243.0, #674);
  the `agent gate` refusal text is unchanged, and globs in plan paths stay accepted.
- **A SPLIT of an item whose PR is in review, in a fix pass or approved is refused with that reason** and what to do
  instead, not with "the item has no open round" (agent 0.321.0, #840).
- **A refused split's reason reaches a sleeping lead** in its next prompt when the bus cannot deliver it (agent 0.268.0, #674).
- **Worker-step records belong to one item** (agent 0.269.0, #680): a run that starts another item than the task's last
  run with a round removes them; the old plan left in the worktree is refused until the holder rewrites it or the new
  item's steps replace it. Fix passes, resumes and split parts of the same item keep them.
- **Lead shifts** (`[limits] lead_shift_minutes`, 0 = off; live: 120): once a round has a PR, a coordinator or solo
  holder past its worked minutes is handed over on the minute tick to the next free agent — in a team the next agent in
  `agent run` order (the two trade the coordinator and member tasks), solo the next free one of `[replacement] agents`
  not holding a live task (queued, running, waiting, asking, paused) in another team — stopped, failed or done tasks
  there do not block it (#409). No agent of a paused or held account is picked, solo or team (0.197.0, #491). A running `agent gate` finishes first (at most 15 min). None free → the holder goes on and
  `shift_no_free_agent` is logged once. Status shows `shift: 1h40m of 2h worked`. Rounds without a PR stay under
  `round_minutes`. A follow-up run (after answers, a gate, a sleep or a restart) records only rounds still open: a
  coordinator's every open round, a member's its item's round (0.173.0, #412), so a merged round no longer holds off the shift. A coordinator
  whose own PR is under review is shifted when due, also while a member works on a newer round without a PR (agent-core 0.167.0, #421).
- **Does not exist:** `agent reassign`, `agent move`; `agent run --autopilot` (the PR flow just needs a
  `github_token` in `secrets.toml`); a command to list findings; a gate-guard
  reset; a configuration dry-run; translations (`prompts/lang/` is absent).
- **`agent-web serve`** (agent-web 0.130.0, #446, #451, #458, #485, #486, #493, #483, #502, #507, #510, #514, #516, #524, #527, #530, #533, #534, #537, #538, #539, #544, #547) serves the dashboard on `[web] listen`
  (default `127.0.0.1:8787`, loopback only), pages open for reading, with htmx bundled (no CDN). Pages: the dashboard `/` (since agent-web 0.139.0, #700: only the gauges and Teams now), `/activity` (running now,
  current teams in activity order with links to team, coordinator task and PR, pauses, shifts, model actions), `/teams` (open/closed, item counts, newest open round,
  members; below the teams, the current model actions: one row per running run with team, round, item, agent, role,
  time, newest tool call and its result, also at `/fragment/current-actions`; `history unavailable` with the reason when
  the history cannot be read, #485), `/team/<id>` (people, plan steps, items — each item number links to the member or worker task on it, or its newest round, and each item row has its own anchor (#547) —, rounds with PRs), `/rounds` (50 a page) and `/round/<id>` (facts and
  its `agent log --round` story), `/tasks` (tasks of every open team: agent, role, state, last output change; active first)
  and `/task/<id>` (facts, the whole plan with step states and the current step, questions, run records 100 a page
  with `?before=<seq>`; unknown task 404; #486; it opens with the task's short description in bold, its brief before the first heading and the whole task list folded; Worktree size fact (`(measuring…)`, `(not on disk)`, `none`); Branch fact links to `/diff/<id>` and, when pushed, `on GitHub`; a folded `Log` below the runs follows `agent log --task <id> -f` while open, at most four at once — a fifth gets 503 `too many logs followed, close one`; #549), `/worktrees` (every worktree on disk or in the state: task, agent, team,
  branch, last commit, last change, size, closed; directories no task names marked `orphan`; sizes measured in the
  background at most every 5 min and cached; #493), `/models` (every configured agent and investigator, running ones first: CLI, model, tier, account, current task, account limits line; an opencode model without a live reading shows `pay per use, no 5h/7d windows`, #530) and `/model/<name>` (configuration without arguments or environment values, account, shifts, last 20 tasks; unknown 404), `/questions` (questions files of the teams, unanswered first, then newest; each unanswered question shows its options with the recommended one marked, a text field and "Submit answer": allowed Tailscale logins answer through the daemon, a refusal is shown above the button and keeps the form filled; the list refreshes on state changes and keeps a form being filled, #539) with a red unanswered count on the Questions menu entry, read at page load (#483); `/bus-logs` (bus messages of the teams not closed and the agentbus log records, newest first, 200 a page, `?team=<id>` for one team, only the last 8 MiB of each file read; an unreadable bus file is one error line, #502); `/instances` (host name, uptime, load, CPU from a background sampler, memory and swap, size of `AGENTS_HOME`, real mounted file systems, #507); `/info` (versions of agent-web, agent-core, agent-runtime and agent from the build — not the running daemon's; per repository with worktrees: path, `.git` size, local branches newest first, GitHub's remote branches and open PRs asked once a minute; a missing token, a silent GitHub or an unreadable checkout is one line, #510; each worktree with its size, largest first, count and total, sizes shared with `/worktrees`, #514); sizes on `/worktrees` and `/info` in KiB/MiB/GiB; each branch on `/worktrees` and in `/info`'s worktrees has a `diff` link to `/diff/<task>` (files changed since `main` with counts, then the patch coloured; patch cut at 2 MiB; git that fails or is too slow gives `503`) and, when pushed, a `GitHub` link to `compare/main...<branch>` — the branch name itself is plain text; a detached worktree has no links (#527); a team page carries that team's current model actions (`/fragment/current-actions?team=<id>`), 14 px font, headings on one line, actions in monospace (#514); a command a model ran shows in its action as `command: ` followed by the command in monospace, white on black, in both colour schemes (#533); `agent-web` stops gracefully on SIGTERM/SIGINT (#507); `/demon-logs` (the daemon log, newest first, 200 a page, `?level=`/`?q=` filters, `Older`, repeats as `×N`, newest page refreshes every 2 s, #516); live refresh by server-sent events (`/events`: teams and questions follow `state.json` within seconds, live blocks every 2 s; a top-bar dot green when connected, grey `reconnecting` otherwise; shutdown waits at most 5 s for a stalled browser, #516); a `Current pauses` section on the start page (between current teams and current model actions: each account whose pause or hold has not ended with its reason and agents, each paused task with what keeps it waiting — its account's pause/hold or `paused by the human`; refreshed with the teams, #524); a `Current shifts` section on the start page (each lead task with its worked time of its limit as `agent status` shows it, e.g. `1h55m of 2h worked`; in the last 10 minutes `planned: hands over at <time> to <agent>`, `planned: no free agent` or `no agent chosen yet` while the round has no PR; `due now` at the limit; `lead_shift_minutes = 0` → the section says shifts are off, #534); task states and activity words share one colour on every page in both themes (green running, red stopped/failed, blue done, orange waiting, yellow questions, grey paused, #537, #706); each role has its own colour (lead purple, member teal, worker grey, reviewer pink, investigator indigo) and running tasks are listed first in Teams now and on the team page, then by last end, newest first (#706); blue count badges in the menu next to Teams, Tasks, Rounds, Models, Worktrees, Instances (zero hidden, `?` when the state cannot be read; Questions stays red, #537); a merged outcome on `/rounds` and a round page links to its PR; item counts above zero on `/teams` link to the team's items table (#537); every page has the ms-ai-agents robot as its browser-tab icon (`/static/favicon.png`, also `/favicon.ico`, #538); five gauges at the top of the start page above Current teams — active rounds, teams, tasks, models, worktrees — as blue arcs on a grey track in one row, refreshed live (`/fragment/gauges`, #544); a `Running now` section between the gauges and Current teams: one row per running run of an open team — agent (link to its model page), configured model or `<cli>, default model`, task link, time, and the newest tool call whole (a command in monospace, never cut; else `file edit:`/`bus call:`/`tool call:` text, `starting` before the first call; `No model is running.` when none), refreshed every 2 s (`/fragment/running-now`, agent-web 0.135.0, #606); an unreadable state or history gives one `503` page. Login: every POST needs a Tailscale login listed in `[web] allowed_logins` (empty list = answering off) and an Origin matching the Host; allowed pages show `signed in as <login>`; `POST /answer/<task>/<number>` returns `501 not implemented` — answering on the dashboard does not work yet (#537). The other menu entries are placeholders. No arguments still
  prints the help. Runs on this host as the Podman container `team-agents-web` (`team-agents-web.service`, image `localhost/team-agents:latest`, the daemon's image) on `127.0.0.1:8787` (also on the tailnet through
  Tailscale serve); the old `agentweb.service` (agentlive) is disabled. A hostctl rebuild/restart (`units` = daemon, web and both supervisor containers) and the container restart script restart it with the daemon, so agent-web goes live with every rebuild.
  The layout is responsive (#451): on desktop the menu folds to an icon rail (the choice is remembered), on phones it
  opens from a hamburger; dark appearance follows the system; small-screen tables show as cards.
- The gate can count the tests (#787, #795; agent 0.302.0 · agent-core 0.266.0 once the daemon restarts): with `[verify] census = "nextest"` a round whose test run count differs from the non-ignored tests listed at its tip is sent back with the counts, and a round that removes a test its merge base had is sent back with the removed names (only the human can allow it). Default `"off"`; live is still `off` (switched on after item 1.2 and #730 merge, D29). 0.299.0 upgraded history.db; an older daemon cannot open it.
- The daemon's git in a task's worktree is bound to the git directory recorded when it made the worktree (agent 0.304.0 · agent-core 0.268.0 · agent-runtime 0.220.0, #800; #793 for the commands): a redirected `.git`, `commondir` or `config.worktree` is refused, the task fails and the refusal is logged as `git_boundary_refused`. A worktree with no record (made before this version) is refused too.
- Control-socket tokens (agent 0.296.0, #777; agent 0.297.0 · agent-web 0.146.0, #778; agent 0.300.0 · agent-runtime 0.217.0, #789): `agent` commands and the dashboard send the owner's token from `control.token`, `agent` inside a run sends its run's token; the daemon keeps a token per live run, redacts run tokens and the owner's token from its outputs and debug bundles (`agent debug` stops when `control.token` exists but is unreadable or larger than 4096 bytes). Since agent 0.303.0 · agent-core 0.267.0 · agent-runtime 0.219.0 (#799, 1.3c; live since 12.12 12:58) the daemon checks them: a run's token allows only the gate of its own task, every other request of a run (answer, say, stop, ...) is refused and logged as `control_refused`; `[control] require_token` (default `false`; **live `true` since 20.12 01:55**, D453) also refuses requests without the owner's token (CLI via `podman exec` and the dashboard verified working after the switch).
- Daemon calls in the history (agent 0.222.0, #563): every git call and agentbus subcommand of the daemon goes to the `outside_calls` table of `history.db` (schema 52) with arguments, scope, outcome and bounded, redacted output, at any log level; `[log] call_output_bytes` (4096) and `[log] calls_keep_days` (14). Since agent-runtime 0.170.0 (#573) also every GitHub API attempt (method, path, HTTP status, redacted request/response bodies; never the token or headers), one row per attempt. Read them with `agent log --calls` (`--task`, `--run`, `--since`, `--until`, `-n`, `-f`, `--utc`, `--json`; a failed call shows its first stderr line), `agent log --round R --show calls`, and `calls.jsonl` (newest 500) in `agent debug --task` (agent 0.225.0 · agent-core 0.209.0 · agent-runtime 0.172.0, #577).
- **Teams now** on `/` (agent-web 0.138.0, #694): below the gauges, for every open team three bordered tables like `agent status --running` — the team (counters, autopilot ON/OFF), its open rounds with their PR, and its tasks (role, model, state, current command up to 50 characters).
- **Pool workers on the dashboard** (agent 0.351.0 · agent-web 0.147.0, #929, part of #783): a worker run is recorded in the history with its requester's round; Teams now lists a team's worker tasks (running or ended in the last 2 h) as `worker (pool)`, the team page has a **Pool workers** table, the round page lists the worker tasks of its runs (new runs only), `/tasks` lists them, and `/task/<worker task>` and its log answer 200 from the history (before: 404). A history read error adds one line and never fails the page. Step, rating and the pool block come with item 2.1.
- **Worker checklist before the review** (agent 0.358.0 · agent-core 0.304.0 · agent-runtime 0.255.0, #940; live ON since 17.12 09:04, first used for #943's two reviews): with `[repos.<name>.checks] worker_checklist` set to a file of the repository (team-agents has `docs/review-checklist.md`), publication of a round waits until a pool worker checked the round's diff against it once per pass and told the lead what is missing; `[workers] checklist_minutes` (default 15) bounds the wait. Off when the key is absent (live: off).
- **Workers judged by recent results** (agent 0.360.0 · agent-core 0.306.0 · agent-runtime 0.258.0, #942, #943): before serving the pool the daemon reads each worker's last `[workers] judge_last` (10) step outcomes from the history; a worker with more than `poor_percent` (50) failed, corrected or discarded results is served last (still served when no other worker is free); logs `worker_deprioritised` / `worker_restored` (history migration widens the event list).
- **RED steps for workers get a check that passes on the RED commit** (agent-core 0.309.0, PR #949): the role texts tell planners to check a `By: worker` RED step with e.g. `cargo test -p <crate> --no-run`; the harness runs the step's check on the worker's commit, so a check running the new tests would refuse a correct RED result.
- **Documentation steps go to workers by themselves** (agent 0.363.0 · agent-core 0.310.0, PR #955): a `[ ]` plan step whose `Files:` all match `[repos.<name>.checks] worker_paths` (and has a `Check:`) is given to a pool worker as if marked `By: worker`; the holder's commit of those files is refused while the worker has them. Default `[]` = off (live: `["README.md", "README.long.md", "docs/", "changes/"]` from 17.12 after the restart).
- **The pool on the dashboard** (agent-web 0.148.0, #932, closes #783): each worker task's page shows its step and rating; the main page shows the pool workers, free or serving; a pool worker's model page lists its tasks. The dashboard reads the bus files and the history read-only and creates nothing in the home.
- **Worker time on the dashboard** (agent-web 0.150.0, PR #960): the round page and the team page show how much of a round's coding time workers did, as `agent status --running` does.
- Table header rows on every dashboard page have their own blue-grey background (`--header-bg`, #dde5f0 light, #2b3a55 dark) and a bold font (agent-web 0.141.0, #705).
- `/stats` (agent-web 0.134.0, #566, #570, #572): average prompt size per role by local day, in characters and estimated tokens (server-drawn SVG), filters for days, role and CLI, a hover tooltip and a table per day with the average, the run count and the longest prompt; a chart per prompt section by local day (the eight largest sections of the range, the rest as "Other") with a card of characters and estimated tokens (xmrh items 2.2–2.3); a chart of the input tokens of the first model call as the CLIs reported them, per role and day, with how many runs had a value (e.g. `35000 / 2 of 3 runs`).
- `/stats` "Models" section (agent-web 0.145.0, #721): per agent and role — items delivered alone and score, median time to draft PR, review to approval, to merge, tokens per run (average and median), own and provider problems. `agent log --models` not yet (cq3t item 2.2).
- `agent log --models [--days N] [--json]` (agent 0.287.0, #725): the four tables of the `/stats` "Models" section in the terminal — delivery, time per item, runs and tokens, problems — one line per agent and role for the last N local days (default 7); `--json` one object per row; no other filters, not with `--reminders`.
- **Accounts act on runs:** a run gets its account's environment and secrets; a provider refusal pauses every agent
  of the account until the reset; a paused account's agents are never picked; `max_runs` caps the account's runs at
  once; `agent status` and `agent debug` show accounts; at start the daemon forgets provider refusals of agent names `agents.toml` no longer has (`restart_corrected`, agent 0.209.0, #523); a queued task of a held account says `paused due to <account>'s 5h hold until HH:MM`, and a reviewer or investigator whose task is paused, failed or stopped says so instead of `working` (0.200.0, #497). Live setup: two Anthropic subscriptions as two accounts,
  `std-claude` (default `~/.claude`) and `test-claude` (`CLAUDE_CONFIG_DIR=/home/dev/.claude-test`), each `max_runs 2`,
  `hold_at 0.95`, each with its own haiku, inv-opus and inv-claude-sonnet; teams use both at once.
  Since 01.12 also two OpenAI subscriptions: `std-openai` (default `~/.codex`; `std-codex`, `std-inv-astra`) and
  `second-openai` (`CODEX_HOME=/home/dev/.codex-second`; `second-codex`, `second-inv-astra`), each `max_runs 2`,
  `hold_at 0.98`. Codex limit readings are read from each account's rollout files, so `hold_at` acts on them.
  How to attach another subscription step by step: `docs/accounts.md` (#477).
- **Findings reach runs.** An agent working on files that have an open finding is shown it once, at the start of
  its run. The prompts tell agents to use `finding_add` and `finding_resolve`.
- **Parsed but without effect:** `[limits] idle_team_restarts` (idle teams are removed, never restarted),
  `[replacement] rejections` (counted and shown, never acted on), `[web]`.
- **Not enforced by code, only by reviewers and prompts:** the PR size of 1500/2000 lines (only written into the PR's
  Size section), the `## Skipped tests` section and `WhatsNew.md`. Version bumps are checked before review when `[repos.NAME.checks] versioned_dirs` is set (live: `["crates/*"]`, #482).
- **Lost on a daemon restart:** the gate's reuse record and failure count per commit (a restart allows another run),
  the gate queue, publish send-back counts, GitHub waits, round-limit timers, reminders.
- **Questions never time out.** An unanswered question does not keep a team from being removed as idle.
- **Claude's 5h and 7d limits are shown, and act only through `hold_at`.** At the end of each Claude Code run the
  daemon keeps the newest reading of each window (from `rate_limit_event`), per account, and `agent status` shows it.
  An account with `[accounts.NAME] hold_at` is held once a reading reaches it (see §6); without `hold_at` a reading
  holds nothing, and a limit is acted on only when a run is refused.
- **Plan questions** ("still not right after N corrections"): only a bare `ok`, or a verdict that starts with `a`,
  means go on.

`main` is protected by the GitHub ruleset `protect-main` (09.12): no direct push, no force push, no deletion; changes only through a PR (0 approvals). `ms-ai-agents` has write access only, so it cannot bypass the ruleset; harness merges through the API still work (#718).

## 1. The system

- A Rust daemon, `agent daemon`: one per `AGENTS_HOME`, under `systemd --user`
  (`config/systemd/agent-daemon.service`). It starts headless agent CLIs: Claude Code (`cli = "claude"`), Codex
  (`"codex"`), Antigravity/Gemini (`"gemini"`, binary `agy`), OpenCode (`"opencode"`, e.g. OpenRouter or DeepInfra).
- It runs them alone (a solo task) or as teams (a coordinator, members, pool workers), each task in its own git
  worktree on its own branch, `agents/<agent>/<task>`.
- It owns `state.json` (schema 15), `history.db` (SQLite; newest migration `038-shift-no-free-agent.sql`) and `agent.sock`
  (protocol versions 3 to 10; `Swap` needs 10).
- Escalation counters (gate send-backs and holds, split refusals, wake-ups of an asleep team, merge refusals) are kept in
  `state.json` (`escalations`) and survive a daemon restart (#437, #441).
- A team's count of wake-ups while asleep is cleared when one of its PRs opens or merges, so a sleep on a new item wakes the lead before the human is told (agent 0.366.0, PR #957, #802).
- A sandboxed run's bus is hosted by the daemon outside the sandbox (agent 0.292.0 · agent-core 0.258.0 · agent-runtime 0.207.0, #753): the agent reaches it through its own socket; a failing bus ends only its connection. Only worktrees created by 0.292.0+ get a hosted bus; older worktrees run without one (a new task or pool worker fixes it).
- Every run gets an MCP server, `agentbus serve` (Go, standard library only). It provides messages, reservations,
  investigations, a quiz, a board, a notebook, checkpoints, findings, consults and delegation to workers.
- `wait_for_message` on a teammate who is out (done, failed, stopped, hung, excluded) returns at once, and
  `reserve` with `wait_seconds` answers `TAKEN` at once naming that state when such a teammate holds the resource (#442).
- A reservation freed (by `release` or by the end of the holder's run) wakes every task, in any team, that was refused it
  while it was held, with a direct `<resource> is free now` message (agentbus, PR #966, live after the 17.12 ~23:50 restart).
- With a `github_token` in `secrets.toml`, a round goes gate → PR → reviews by investigators from outside the team →
  fix passes → merge → next item. Without the token the work stays local.
- The human is reached through questions files and notifications. Since agent 0.316.0 (PR #838, live 14.12 ~14:05) the file the human answers is `records/<task>/questions-<n>.md`, out of a run's reach; the run writes its own `tasks/<task>/questions-<n>.md`, which the daemon copies to the records and sets aside. Since agent 0.324.0 (PR #854, #841 closed) the daemon refreshes the copy by an atomic swap and puts the human's text back if the human saved meanwhile, so a save is never lost.
- A run that wrote its questions file (or a lead woken for the checks question it did not put) but ended DONE or
  SLEEPING has the question put to the human at the end of that run (agent 0.234.0, PR #601).
- The harness never writes its question over an agent's questions file of the same number: that file is kept as
  `questions-<n>.set-aside-<k>.md` (agent 0.235.0, PR #602).
- A plan question answered a) counts the run as done at once: no new run, the lead is told (agent 0.236.0, PR #605, #515).
- `prompts/` holds 318 Markdown files. Each one is an entry of the catalog (`PromptId`).

## 2. CLI commands

Most commands talk to the daemon over `agent.sock`. `log` and `checkpoints` (read `history.db`) and `debug` (writes a
bundle) work without it. Targets are `team-…`, `task-…` and `round-…`.

Socket commands: Run, Status, Show, Answer, Stop, Pause, Unpause, Resume, Renew, Say, Gate, Subscribe (no CLI),
Remove, Swap. Bounds: 16 agent names per `agent run`, 256 answers, 64 KiB per `say`.

### Exit codes

| Code | When |
|---|---|
| 0 | success, `--help`, `--version` |
| 1 | a generic failure: the daemon refused, the socket is missing, invalid input; `gate` failed, timed out or was refused |
| 2 | a clap usage error (unknown option, conflicting options, missing argument) |
| 3 | `log`: unknown round or team; `checkpoints`: unknown round or task; `debug`: unknown target |
| 75 | not from `agent`: the machine's test lock (`tools/test-lock.sh`) is busy |
| 86 | `agent guard-commit` refused a commit |

### `agent daemon [--prompts-dir DIR]`
- Runs in the foreground. The prompts directory: `--prompts-dir`, else the environment variable `AGENTS_PROMPTS_DIR` (absolute; a relative one is refused), else `prompts/` in `AGENTS_HOME`. The daemon passes the resolved directory to every run as `AGENTS_PROMPTS_DIR`; `agent guard-commit` and `agent checkpoints` read the same variable.
- Watches questions files: a save whose last line is `**ANSWERED**` sends the answers; a last line of the bare word (`ANSWERED`, `*ANSWERED*`) is not read, and the daemon sends a notification with the file and the right form (0.202.0).

### `agent run <AGENTS...> <TASK>` or `agent run <AGENTS...> -f FILE`

| Option | Meaning |
|---|---|
| `AGENTS...` | names from `agents.toml`: one name = a solo task, two or more = a team; at most 16 |
| `TASK` | the task text, as the last positional argument; or `-f/--file FILE`, a task list (§4) |
| `--coordinator NAME` | the coordinator; wins over a `Coordinator:` line; must also be named in AGENTS |
| `--short-desc TEXT` | at most 70 characters, one line; refused with `-f` (use a `Short desc:` line) |
| `--no-merge` | stop before merging the approved PR and hand it to the human |
| `--allow-unpushed-base` | accept a local base with unpublished commits; every PR gets `## Unpushed base` |

Before it starts, `agent run`:
- must run inside a git checkout with an `origin` remote. The repository name is the last part of the origin URL
  without `.git`, and it must have a `[repos.NAME]` table;
- fetches the base first. It refuses a local base ahead of origin (it prints the count and the first commit), unless
  `--allow-unpushed-base` is given;
- refuses when free disk is below `[disk] min_free_gb`.

Planning refusals, in order: UnknownAgent, WorkerCoordinator (a worker cannot coordinate), CoordinatorNotRequested,
OnlyWorkers, NoMember, TooManyInvestigators (fewer than `min_first_full_reviews` would be left to review),
TooFewInvestigators.

The coordinator: `--coordinator`, else the `Coordinator:` line, else an investigator of the team (drawn among two or
more), else a normal agent, drawn.

Workers never coordinate and never take items. Pool workers come from `[tiers] workers`, for all teams, and are never
named on the command line.

It prints the team ID and merge mode, the `Allow:` lines, one line per task (role, agent, worktree, item), the
rounds, and a warning for an agent that is also in another open team (allowed).

### `agent status [TARGET] [--running] [--task] [--investigators] [--json]`
- Without a target: all teams.
- An open round's line shows how much of its coding time workers did, e.g. `, workers 6m of 48m (12%)` (agent 0.365.0, PR #952).
- `--running`: teams with an open round or any running task (agent 0.207.0, #519). A team without an open round
  shows `no open round` and its running tasks; a running task outside every open round ends with
  `, outside an open round`. Conflicts with TARGET.
- A member the daemon stopped for running outside every open round is resumed when its team gives it the next item; a member stopped with `agent stop` stays stopped, also across a restart (agent 0.226.0, #559). A member that reported DONE with a passing gate at its tip is not failed by `round_minutes` while it waits for its lead (#501). A merged round keeps the build directory of a lead that leads other open rounds (#567). After SIGTERM the daemon makes no GitHub call or retry and stops at once (#568).
- A round held only by a task the human paused with `agent pause` says `waits for you to unpause <task> (paused at HH:MM)`, also after a daemon restart (the pause is read back from the history); a failed task or an open question still says `an answer of the human` (agent 0.227.0, #583). Gap: a restart can still wake a human-paused task whose last run hit a provider limit (#586).
- agent 0.253.0 (PR #635): plan steps of one batch that name the same `Check:` command are judged by one run of it; each step keeps its own record, `plan_check` line and history row.
- agent-runtime 0.184.0 (PR #639): the runtime can hand a plan step (files + check) to a worker through the bus; the daemon does not yet give steps out by itself (items 1.2+ of team 4ocq).
- First per-item merge 06.12.2026 21:01 (PR #638): the harness wrote the release commit (versions, Cargo.lock, WhatsNew entry with the real PR) and removed `changes/next.md`. Known gaps: #641 (coordinator work on an unheld item is not published), #642 (status says "waits for the human" during the member's merge gate), #643 (after a failed merge gate the checks flag the release commit and the PR is reviewed again).
- `[repos.NAME] publication` exists (default `"integration"`); every publication records its publisher. LIVE since 06.12.2026 15:29: `[repos.team-agents] publication = "per-item"` + `[repos.team-agents.release]` (whatsnew `WhatsNew.md`, fragment `changes/next.md`, tags agent…agentbus). Every team created since then is per-item (teams 4ocq, be0k); AGENTS.md tells per-item PRs to write `changes/next.md` only (PR #633). Gap #634: a prompts-only or agentbus-only PR cannot tag its crate in the fragment.
- Rounds whose branches point at the same commit are published as one PR; a member taken over by its lead no longer holds its round; `agent resume` of a team restarts only what it stopped; a reviewer replaced during its pause stays closed (agent 0.229.0, PR #587).
- Items whose work a PR carries as equivalent commits (cherry-picked or rebased) are listed in it, and such a member item closes as merged with that PR instead of holding the lead (agent 0.230.0, PR #594); an item whose branch the merged PR carries as the same commits closes with it too, with no new round (agent 0.239.0, PR #611). Items that the description of a merged PR lists as done close with it, also when nobody had started them, so no new round and no empty PR (agent 0.249.0, PR #628, #609 closed)
- The per-item publication mode (`publication = "per-item"`) now has its dispatch, fix routing and agent texts (agent 0.232.0, PR #595), and the harness refuses to publish an item branch that carries another item's commits or a merge of anything but the base; the agent's git refuses such a merge at once (agent 0.233.0, PR #598). Off by default; live since 06.12 15:29.
- Per-item merge queue (agent 0.237.0, PR #600): one approved per-item PR per repository is merged at a time, the oldest approval first, across all per-item teams; before merging, the harness merges the base into the PR branch itself, pushes, gates the new head and merges exactly what passed (`merge_base_updated`); a failed base gate sends the item back to its holder (`merge_base_gate_failed`, prompt `harness/pr/base-gate-failed.md`); an approval survives only the harness's own clean base merge; a branch with another item's commits is refused (`publish_foreign_commits`). History schema 55. Still part of the per-item mode, off by default until part 5.
- `--task`: every task with its plan steps, worker requests and split parts. Conflicts with TARGET and
  `--investigators`.
- `--investigators`: two lines per investigator. Conflicts with TARGET.
- `--json`: a bare array of teams, UTC times, no versions line. Conflicts with `--running` and `--investigators`.
- More in §11.

### `agent answer <TASK> [-f FILE]`
- Sends the answers of a questions file (the text after `**Verdict:**`). A checks answer written by a run of the team itself is refused: the file is restored to the asked text and the human told which run wrote it (`questions_self_answered`); only the human's answer counts; the same holds for every question the harness asks (plan, tiers, split, last step, publication — agent 0.236.0, PR #605, #532). The asked text is kept in `questions-N.asked.md`, with `questions-N.checked-since` and `questions-N.run-judged` beside it (#535). History schema 50.
  A run that only read the questions file (provable read-only commands) does not make the human's answer a self-answer (agent 0.244.0, PR #616). Since agent-core 0.313.0 (PR #968, #926) `cat`, `cd` and descriptor redirections (`2>&1`, `2>/dev/null`) on the same line count as reads too.
- Without `-f` it opens an editor: `[questions] editor`, else `$VISUAL`, else `$EDITOR`.
- Refused for a task that is not waiting for answers.
- For a running task it says to save the file instead.
- A split approval verdict is `split` plus a fenced JSON block (2–26 parts, keyed `1.1a`…).
- A coordinator's `SPLIT:` is taken only for an item in progress in its open round; any other is refused and the coordinator told (`split-refused-not-working`); a saved proposal that cannot be activated is dropped — a split never stops the daemon (agent 0.247.0, PR #624, #622).

### `agent stop | pause | unpause | resume <team|task>`

| State | stop | pause | unpause | resume |
|---|---|---|---|---|
| queued | → stopped | → paused | "not paused" | "already going" |
| running | the run halts → stopped | the run halts → paused | "not paused" | "already going" |
| waiting | → stopped | → paused | "not paused" | → queued |
| paused | → stopped | "already paused" | → queued | "use `agent unpause`" |
| stopped | "already stopped" | skipped (inactive) | "not paused" | → queued |
| failed | → stopped | skipped (inactive) | "not paused" | → queued |
| questions | "answer them with `agent answer`" | same | "not paused" | same |
| done | "it is done" | same | same | same |

- `unpause` goes on in the same session.
- `resume` of a team with steps waiting for GitHub or git first retries those steps at once, and starts no task if
  any of them ran.
- A stop that abandons the task's unfinished round no longer loses it: when the stopped (or failed and stopped) task runs
  again, the round is reopened with the same ID and the task can publish; finished rounds and completed deliveries stay
  closed, and the round clock starts again with the resumed run (0.170.0).
- A round is a target only for `status`, `log`, `checkpoints` and `debug`.
- A team member whose work runs into frozen tests asks the human at the first run that shows it, with the failing tests (agent-core 0.198.0, #521).
- `resume` of a task that is in no open round stops it again at once: `task … has no open round: it was stopped again` (agent 0.208.0, #522).

### `agent renew <TASK>`
- The next run is a new session of the same agent. It is briefed from its checkpoint, commits and unread messages,
  with reason `human`.
- Not counted against `[replacement] new_sessions`.
- Prints `Renewed <task>: its next run starts a new session`.
- Refused for a running task ("stop it first with `agent stop`"), a done task, a worker, reviewer or investigator
  ("only a lead or a member can be renewed"), a task with no run yet, and any state `resume` skips (queued, paused,
  questions). So it works for waiting, stopped and failed tasks.
- `agent stop <worker task>` (agent 0.386.0, PR #999) stops the worker's run; its request goes to another worker or back to the requester.
- A pool worker's task given to `status`, `swap`, `renew`, `pause`, `say` or `resume` is answered with
  "<task> is a worker's task (request H1 of claude-1): see `agent status --running`", not "there is no task"
  (agent 0.190.0, #465); the exit code is unchanged.

### `agent swap <TASK> <AGENT>`
- Gives a solo, coordinator or member task to another configured agent.
- Refusals, in order: an agent not in `agents.toml`; a worker; an unknown task; a worker, reviewer or investigator
  task; a done task or one of a closed team; the agent that holds it; an agent already in the task's team or among
  its reviewers; an agent with a run going in any team.
- It skips only the tier rule, so a lower tier is allowed.
- A running task is stopped first; the stop records the human client. A task stopped this way is queued again.
- The hand-over reason is `swap`.
- Prints `<task>: <old> → <new>`, plus ` (run stopped)` when it stopped a run.
- An older daemon answers "does not know swap; restart it with this version".

### `agent say <team|task> <WORDS...>`
- Puts the words on the bus (at most 64 KiB). They are read at the task's next look at its messages, and first after a
  `renew`.
- A waiting task is woken for them, a solo task too (within `[limits] wake_ups_per_message`, while the words stay
  unread; a word sent before a daemon restart does not wake a solo task after it).

### `agent gate [TASK]`
- Runs `[repos.NAME] gate` in the task's worktree (or in the worktree it is called from) and records the result.
- In a worktree it must be used instead of `make gate`. §6.4 has the details.
- The repository's gate runs the workspace tests in one cargo-nextest pool (doctests apart); `make tools` installs
  cargo-nextest. The rust step takes about 170 s on an idle machine (0.224.0, #582).
- The daemon's records of a task (gate results, checks, review reports, context snapshots, worker records) live in
  `AGENTS_HOME/records/<task>/`, outside a run's writable places (#835; agent 0.315.0 · agent-core 0.276.0 ·
  agent-runtime 0.225.0). Live since 14.12 10:51: the records of 644 tasks were moved and history.db is at version 75.
  The questions files the human answers are there too (#838, 0.316.0), and so are the session prompt, the fix-pass
  findings and the PR description: a run reads copies, and the daemon takes the description only from its own copy
  (#839, agent 0.317.0 · agent-runtime 0.227.0, live 14.12 14:45).
- The first line of `agent gate` sends a run to `tasks/<task>/gate-N.log`, which a sandboxed run can read, and names
  `records/<task>/gate.json` only as the harness's copy it cannot read; a run whose shell cuts the command short waits
  for the log's last line instead of asking for the gate again (#846, agent 0.319.0, live 14.12 18:10). A gate that
  ends after the task that asked for it went to sleep is logged and wakes that task with the result when it must act;
  while it runs, `agent status` shows it as the round's wait (#850, agent 0.329.0, PR #866).
- A reviewer or verifier gets the gate that any task of its team recorded at the reviewed commit (a pass first), so reviewers of a per-item PR use the member's gate and do not queue one of their own (#853 cause 1, agent 0.328.0, PR #870). A gate asked again at a head another task already passed still runs (reuse is per task, #853 open).
- A directory in `tasks/` whose name is not a task no longer stops the daemon at start: it is skipped with a warning
  (#776, agent 0.320.0, live 14.12 18:48). That race was the cause of the sandbox delegate test's 60 s timeouts in gates.
- A test still running after eight minutes is stopped as TIMEOUT and fails the gate (`.config/nextest.toml`
  `terminate-after = 8`, #837), so one hanging test no longer holds the machine's test lock for 30 minutes.
- The gate fails fast (#808, tools only): `make gate` runs `rust-static` (fmt, clippy, the test builds, `cargo doc`;
  no test lock) and then `rust-tests` (nextest and doctests, under the test lock). A failed static step ends the gate at
  once, and the tests are skipped. A refusal by a busy test lock ends the gate with exit 75 (`busy  <step>`). The lock's label is now `rust-tests`.
- A failed recorded gate keeps the full step logs next to its gate log in `tasks/<task>/` (`gate-<n>.rust-tests.log`, ...),
  so they survive the removal of the verification checkout. A failed copy is recorded as `gate_log_copy_failed`
  (0.308.0, #810/#792).
- The daemon remembers per commit, until it restarts, the git results of a look at an unchanged PR: merge base, round
  facts, size, origin URL, tree listing (0.224.0, #582).

### `agent log [filters]`

| Option | Meaning |
|---|---|
| (none) | the newest 100 daemon log rows |
| `-f/--follow` | follow; with a scope it shows the work |
| `--grep TEXT` | FTS5, literal |
| `--stats` | statistics |
| `--task`, `--run`, `--agent`, `--level error\|warn\|info\|debug`, `--event NAME` | filters |
| `--since`, `--until` | RFC 3339 or local `2026-11-21 17:29` |
| `-n N` | rows (100) |
| `--show tasks\|agents\|worktrees\|runs\|prompts\|changes\|reviews\|log\|usage` | views |
| `--round ID`, `--team ID` | scope; an unknown ID exits 3 |
| `--prompts`, `--no-steps` | include prompts; leave out steps |
| `--json`, `--utc` | format |
| `--reminders [--days N]` | the table of commit, context and Serena reminders; `--days` (7) only with it |
| `--full` | steps, results and agent messages with no cut (agent 0.265.0, #668) |

A run the harness stopped is shown as "stopped by the harness: <cause>" (e.g. `round_overdue`), not "stopped by the human" (agent 0.279.0, #693, #509 part 1). The same cause is in the story of a task, in `agent debug` and in a failed investigation (agent 0.281.0, #701, #509 part 2).

- Results of calls (agent 0.265.0, #668): each command/tool call line carries its step number (`#1 command: …`); a `result:` line after it gives the exit code (also 0) or `failed` + first error line, with the duration; a call never ended is told at run end (`the call of step N never ended`). Commands printed whole on one line (`\n` shown), cut only above 2000 chars. `--round … --json` has fields `call`, `outcome`, `exit_code`, `duration_ms`, `failure`. History schema 62; older history reads as before.

### `agent checkpoints <round-…|task-…> [--show [N] | --json]`
- Lists the checkpoints.
- `--show [N]` prints one: N = 1 is the oldest, the default is the last. It conflicts with `--json`.
- An unknown target exits 3. With none it prints "No checkpoints for <target>." and exits 0.
- Job tasks are listed too: worker requests, reviews, investigations.

### `agent debug (--round ID | --team ID | --task ID) [--out DIR] [--stale-minutes N] [--daemon-log FILE]`
- Exactly one target.
- Defaults: `--out` `<home>/debug/`, `--stale-minutes` 120, `--daemon-log` `<home>/daemon.log`.
- A worker task is accepted. An unknown target exits 3.
- §11 has the bundle.

### `agent remove <TEAM> [--force]`
- A team only; there is no removal of one task.
- A team with none of its own worktrees left (the usual end of a finished team) is removed through any other
  worktree of the same repository; it refuses only when no worktree of the repository exists at all (#540).
- Refused while runs, gates or worker checks are active, unless `--force`, which ends them first.
- It bundles unmerged branches and HEADs into `AGENTS_HOME/removed/<team>.bundle` (restore with
  `git fetch <bundle> refs/heads/<branch>:refs/heads/recovered-work`; detached HEADs are under
  `refs/agent-removed/<task>`), names worktrees with uncommitted tracked changes, closes open PRs with a comment
  (remote branches stay), deletes worktrees, branches and task directories (history kept), notifies, and logs
  `team_removed`.
- It does not clean the team's bus messages or reservations.

### Hidden commands
- `agent guard-commit <message_file>`: the `commit-msg` hook (§8). It exits 86 to refuse.
- `agent _delegation-check`: called by `agentbus delegate`. It refuses delegated checks listed in
  `[plan] check_refuse`.
- `agent sandbox-exec --rules FILE -- PROGRAM ARGS…` (#715): runs a program under Linux Landlock, writing (and in full mode reading) only where the rules file lists. The daemon uses it for every run whose agent's sandbox mode is not `off` (#722).
- `agent sandbox-exec --cgroup DIR [--rules FILE] -- PROGRAM ARGS…` (agent 0.387.0, PR #1003): moves itself into the cgroup DIR first (writes `0` to its `cgroup.procs`, raises its own `oom_score_adj` to 500), then applies the rules and execs; a failed join exits 1 without running the program. The daemon passes `--cgroup` when a `[limits] run_*` key is set (agent 0.388.0, PR #1005).
- The gate, the plan checks and the workers' checks run on a fresh verification checkout of the judged commit, in the sandbox (`[verify] sandbox`, default `true`; `[verify] keep_target`, default `false`) — #779, #794. A plan check judges the run's last commit; when the live worktree has uncommitted changes, its result names them as "uncommitted, not judged: <paths>" (#794); its tests pass there since #786 (SQLite temp files and fixtures under the checkout's TMPDIR, path-independent story goldens).
- The gate can count the tests (#787, agent 0.299.0): `[verify] census = "nextest"` (default `"off"`) compares the non-ignored tests listed at the tip with the tests the gate ran; a round whose count differs is sent back with both counts. The daemon 0.299.0 upgrades `history.db` at start; an older daemon cannot open it afterwards (backup taken 11.12 20:13).
- A sandboxed run builds with caches of its own task (cargo, Go, the cache directory) and cannot change the shared ones
  the gate, other teams and the human use (agent 0.322.0, PR #845, item 1.1 of task-sandbox-places-narrowed). Removing a
  task removes read-only Go module-cache directories too. Debug bundles keep run logs and questions when build caches are
  large; toolchain diagnostics tell a custom or foreign toolchain from the requested one.
- `[sandbox] mode` (`off`/`writes`/`full`), `extra_writable`, `extra_readable`, `[agents.NAME] sandbox` and `[investigators.NAME] sandbox` (#719, #722): the daemon applies them at the start of a run (writes `tasks/<task>/sandbox-rules.json`, logs `sandbox_applied`, fails the task with `sandbox_unavailable` when the kernel lacks Landlock — never runs it unrestricted); `full` also passes `agentbus serve --skip-workspace-scan` (a plan-step `delegate` waits for a worker instead of a refusal). Settings are read only when the daemon starts: a changed `sandbox` key needs a daemon restart. The bus runs inside the run's sandbox with `AGENTS_HOME/bus/` writable (to be fixed: `task-bus-outside-sandbox.md`). Live: everything `off` except the pilot `writes` on test-inv-claude-sonnet (key set 16:29 09.12, effective after the next restart).
- Podman Quadlet units (#729): `config/quadlet/` holds `team-agents-daemon.container`, `team-agents-web.container` and three volumes (home, local, cargo); `config/systemd/team-agents.target` groups them; `systemctl --user enable --now team-agents.target` starts both (one `Volume=` per repository, git token from a mounted Podman secret, dashboard on 127.0.0.1:8787). The image: `make container-build [IMAGE=<tag>]` (#733) builds `localhost/team-agents:latest` from `Containerfile` with rootless Podman under the test lock. A `full` sandbox grants only `/run/systemd`, `/run/resolvconf`, `/run/NetworkManager`, `/run/dbus`, `/run/lock`, never `/run/secrets`. The "Installation with Podman" chapter of `README.long.md` (#735) walks through it: build, secrets, volumes, migration from a host install (backup, rollback), what was not run on a live host. Gates in the daemon container and on the host share one test lock (#737: the container mounts `/tmp/.make.command.lck*`; a holder in a PID namespace the waiter cannot see is never stopped as hung). The image carries `cargo-nextest`, `python3` and the pinned linters, and the daemon container runs under Podman's init (`RunInit=true`, needs `catatonit`) (#742), so `agent gate` works in a containerized run. Piloted on this machine since 10.12 (separate AGENTS_HOME `~/agents-podman-pilot`, `sandbox = "writes"`; `sandbox_applied`, bus and shared lock verified). The live daemon container is bounded as a whole since 11.12 (unit `MemoryMax=48G`, `MemorySwapMax=0`, `TasksMax=10000`, `PidsLimit=8192`; not yet per run). Caveat: two containers' `pasta` helpers can push the user over `fs.pipe-user-pages-soft`, which makes host process tests hang (#741); keep one container up or raise the sysctl.
- The image carries `sqlite3` and `psmisc` (`pstree`, `killall`) for agents' diagnostics (#788), besides rg, jq, python3, git, gh, make, node, Go, Rust, cargo-nextest and the linters. Not in it: serena, ping/dig/ss, strace, systemctl.
- A member's worktree left in a finished `git revert` or cherry-pick no longer blocks its next item (#752, #755; agent 0.291.0): the daemon clears the finished state before switching the branch; an unfinished one is refused with one warning per task (not every look), and the refusal resets when the task moves on.
- In `full` runs the worktree's `packed-refs` lives behind a symlink `packed-refs.d/packed-refs` and auto-maintenance is off (#760, #767; agent-core 0.259.0, agent-runtime 0.208.0), so git can rewrite refs under Landlock; a worktree it cannot relocate logs `packed_refs_not_relocated`.
- Every ref and reflog directory a sandboxed run is granted holds an empty `.keep` directory (#944, agent-runtime 0.259.0, fixes #939): git never removes it, so the Landlock grant (bound to the inode) survives branch deletion, `pack-refs --prune` and `reflog expire` by other teams. `git fsck` / `git refs verify` still report the `packed-refs` symlink (#760, commented 17.12).
- In `full` runs git's global configuration is `GIT_CONFIG_GLOBAL=/dev/null` (#766, #770; agent-runtime 0.209.0); a value set in `secrets.toml` `[agent_env]` is kept. `writes`/`off` keep `~/.gitconfig`.
- A `SPLIT:` line naming a part (`SPLIT: 1.1d`) is refused (already split / no such item) instead of dropped (#757, #774; agent-core 0.260.0, live 10.12 22:37).
- A `RED:` commit whose test is in the trailing `#[cfg(test)] mod` block of a `.rs` file counts as RED for the checks (#754, #773; agent-core 0.261.0, live 10.12 23:17).
- In per-item mode a member whose round the checks sent back gets the send-back reason in its prompt (#699, #775; agent 0.295.0, live 11.12 01:21).
- The live install in Podman with `sandbox = "full"` carries a team from round to merge with no step-in (Stage 6 step 9, team 63st, PRs #773 and #775).
- In `writes` and `full` runs `TMPDIR` names the writable temp dir (#771, #772; agent-runtime 0.210.0, live since 10.12 22:08); a `TMPDIR` set in `[agent_env]` is kept. Agents' own SQLite/history tests work without `TMPDIR=/tmp`.
- The daemon container should run on `Network=slirp4netns` (#769): a `pasta` container exhausts the user's pipe pages (#741) and host process tests and gates then time out at 30 s. The live dashboard container (`team-agents-web`) runs on `Network=host` (no pasta, since 12.12 06:30, D65) and is up again at http://127.0.0.1:8787/ (tailnet :8787); `~/projects/team-agents-container-restart.sh` restarts it with the daemon (`WEB=0` skips it). The repo template still says pasta (its test asserts it). The host's `fs.pipe-user-pages-soft` is 65536 since 12.12 (persistent in /etc/sysctl.d/90-pipe-pages.conf).

## 3. Commands and features that do not exist

| Wanted | Reality |
|---|---|
| `agent reassign`, `agent move` | `agent swap <task> <agent>`; no move of a task to another team |
| `agent run --autopilot` | none; the PR flow runs when a `github_token` is set |
| list or show findings | none in `agent`; `agentbus findings --repo <repo> --json` |
| reset the gate guard | none; a new commit or a daemon restart clears it |
| `agent gate --wait`, `agent gate-status` | none; the gate itself waits in line for the test lock |
| `agent config check` or any dry-run | none; the configuration is checked when it loads |
| `agent restart`, `agent daemon stop` | none; systemd only |
| `agent web`, a dashboard | `agent-web serve` (dashboard, teams, team, rounds, round, tasks, task, worktrees, models, model, questions, bus-logs, demon-logs, instances and info pages; live refresh) |
| `agent cancel`, `agent delete <task>` | none; `stop` a task, `remove` a team |
| `agent split`, `agent approve`, `agent merge`, `agent edit` | none; split approval is an `agent answer` verdict; merge is automatic or `--no-merge` |
| `agent accounts`, `agent limits` | none; accounts show in `status` and `debug` |
| clean the bus of a removed team | none |
| translations | none; `prompts/lang/` is absent |

## 4. Task lists (`agent run … -f FILE`; `docs/task-list.md`)

- At most 1 MiB, UTF-8; a BOM is ignored.
- Examples: `docs/examples/task-list-code.md`, `docs/examples/task-list-research.md`.
- `agent run` refuses a list with a column-0 line that would be an item without a leading `#`-run or `-`/`*`
  bullet (`## [ ] 1.1 Title`, `- [ ] 1.1 Title`): it names every such line and creates nothing (agent 0.191.0, #469).
  An indented line stays text.

Header (no other directives):
- `Coordinator: NAME`: the first non-blank line only.
- `Short desc: TEXT`: at most 70 characters, once.
- `Allow: PATH`: a path or glob the prechecks let the round change.
  - Globs: `*`, `?`, `**`; at most four wildcards and 512 bytes.
  - Refused: empty, absolute, `..`, patterns that reach `AGENTS.md`, `CLAUDE.md` or `.github/workflows/`, and broad
    ones (`*`, `**`, `*.md`, `tests/**`).
  - `agent run` prints them. They are written into the PR (`## Allowed beforehand`).
  - An allowed file is asked about again only when a later change takes out another line of `main` or adds a weakening line; reworking the round's own lines keeps the allowance (#207, agent 0.356.0).

Body:
- A free brief.
- Features: `N. Title` at column 0 (N = 1–65535, no leading zeros). Trap: a numbered list at column 0 in the brief
  starts a feature.
- `Depends on: none` or `Depends on: 1, 2`: right after the feature line, earlier features only.
- Items: `[ ] N.M Title`; done is `[x]` or `[X]`.
- `Tier: investigator|normal|worker` at column 0 inside an item. The description is indented.
- `Share: TEXT` indented inside an item: one share of that item. The state records each share as waiting, given,
  answered, returned or dropped. The daemon gives each share to a free member of the team (agent 0.203.0, #487): it
  tells the member the share, the item and the file `share-<item>-<n>.md` for its answer, and tells the item's holder who
  does it. `[limits] share_answer_minutes` (default 60, `0` = no deadline): one period without an answer → one reminder;
  two periods unanswered, or one period with no free member taking it → back to the holder. Log events `share_given`,
  `share_reminded`, `share_dropped` (info), `share_returned` (warn). The answers are read (agent 0.205.0, #505): the member
  writes `share-<item>-<n>.md` and ends with `SHARE: <item>#<n>`; the daemon passes it in a chat to the item's holder (the
  coordinator when nobody holds it); a missing, empty, non-text or >96 KiB file → the member is told once, the share stays
  open; an answer for a share not given to that task is refused (`request_refused`, warn). `agent status --task` lists
  each item's shares under its parts (`share 1.1#2  given to claude-haiku 14:10 (reminded)`; agent 0.206.0, #513;
  socket protocol 11, older clients/daemons get the status without shares). History
  database version 47 (an older daemon refuses it). A state with shares cannot be read by an older `agent`.
- `Expected result:` and `Checks:` alone on a line. Their bullets are numbered R1… and K1….

Errors: Empty, TooLarge, InvalidTier, DuplicateTier, InvalidAllowance, ShortDescEmpty, ShortDescTooLong,
ShortDescTwice, InvalidCoordinator, FeatureNumber, FeatureWithoutTitle, DuplicateFeature, MalformedItem (BadMark,
NoSpaceAfterMark, BadId, MissingTitle), ItemBeforeFeature, ItemInOtherFeature, DuplicateItem, MalformedDependsOn,
UnknownDependency, MisplacedDependsOn, TextBeforeItem, UnexpectedLine, DuplicatePart, EmptyPart.

One agent name runs the whole list solo. Two or more make a team whose coordinator hands the items out by tier. When
no agent of an item's tier is free, the human is asked.

## 5. Runs

Roles: `solo`, `coordinator`, `member`, `worker`, `reviewer`, `investigator`.

The prompt and configuration files of a run are written to a temporary file and renamed (never read half-written). The history's git capture of a run's changes gets 15 s; a lost record warns with `history_record_incomplete` (agent-runtime 0.180.0, PR #615). Two teams started in the same second get distinct IDs; `agent run` prints only the rounds the team was formed with (agent 0.243.0).

No run outside an open round (agent 0.208.0, #522): the daemon starts no run of a task in no open round and stops one
that goes on after its round closed → `stopped`, work stays on its branch, one notification (a stop with no round of its own, `rounds=none`, is only filed in notifications/, not pushed — PR #1067), one `run_outside_round`
log record (`start` or `running`). Allowed anyway: the coordinator; every task of a team that never had a round; an
investigator in the rounds of the task that asked it (a worker in those of its requester); every non-reviewer task of
a team whose itemless round is open; the first run of an idle member or worker while its team has an open round (stopped
when the last round closes). That first run is also stopped after `[limits] idle_run_minutes` (default 5; 0 = no bound; agent 0.361.0, #945, fixes #936); a member so stopped stays `stopped` but is free for waiting shares: giving it a share resumes it (agent 0.362.0, #947, fixes #946); a member stopped by the human or any other cause gets none. Runs started for shares record no round (as share runs of waiting members). A member whose rounds all closed (the t9vs case) is stopped. History schema 48.
A member woken by a message while its item waits for review or merge runs for the round its last run recorded while
that round is open (agent 0.218.0, #529); with no round left the notice says `none` and the log `rounds=none`. A first idle
run that a daemon restart killed is resumed under the same first-run admission (agent 0.219.0, #557).
Tiers, from low to high: worker < normal < investigator.

The final message:
- Every run ends with `STATUS: DONE|QUESTIONS|FAILED|SLEEPING`. Internally there is also `EXCLUDED`. The `STATUS:` line is also read after a list, quote or heading mark (`- STATUS: DONE`, `> STATUS: DONE`, `## STATUS: DONE`, #535). A run reporting `STATUS: EXCLUDED` while the bus does not show the member excluded — or any non-member task — ends with no status (`excluded_not_on_bus`, #535).
- Other lines: `RETURNED: <item>` (the lead gives an item back; counted against `[replacement] rejections`, nothing
  at the limit); `SPLIT: <item>` plus `split-proposal-<item>.json`; `DELIVERED: #N` (delivered by another PR,
  checked); `VERDICT: APPROVE|REQUEST_CHANGES`; `FINDING n: FIXED|EXPLAINED|SECOND OPINION|RESOLVED|OPEN|ACCEPTED|
  REJECTED|RAISED`; `OPINION: CONFIRMED|NOT CONFIRMED`.
- Task states: `queued`, `running`, `waiting`, `questions`, `paused`, `stopped`, `failed`, `done`.
- Item states: `pending`, `in_progress`, `in_review`, `approved`, `done`.

The plan, `.agent/plan.md`, is read at every run. `[plan] roles` (solo, member, coordinator) must keep one.
- Step marks: `[ ]` to do, `[>]` in hand, `[x]` done, `[-]` given up.
- Step lines: `Files:`, `Check:` (a command the daemon runs within `[plan] check_seconds`, or `exists PATH` with PATH relative to the repository root — an absolute path makes the plan unreadable; the plan prompt says so since #453),
  `For: R1, K2`, `By: worker`, `After: 1.2, 1.3` (the step waits for those steps; agent-core 0.230.0).
- The commands in `[plan] check_refuse` are refused as step checks, so the gate is never a step check.
- A step check waits in line for the machine's test lock like a gate does; the wait does not count towards `[plan] check_seconds`. A wait over 60 minutes ends the check as not judged (declared), never failed, logged as warn `plan_check_not_judged` (task, step, waited_seconds; history v89) (agent 0.374.0, PR #975, #972; replaces the 30 s / 20-refusals polling of #553).
- An unreadable plan of a team member or coordinator is told on the bus at the first checkpoint that finds it, with the
  parser's message and line, once per text of the plan (again after a daemon restart); log `plan_unreadable_told`
  (agent 0.193.0, #474); a solo task is told the same way, at once, once per text (agent 0.211.0, #528).
- Check logs: `tasks/<task>/checks/<run>/<step>.log`.
- Status shows each step as confirmed, declared or mismatch. A mismatch is sent back, up to `[plan] bounces`. The count starts again after a run's plan is accepted at `DONE`, so a fix pass after review does not ask the human at its first send-back (agent-core 0.299.0, #916, PR #921).
- **An item given again to a member whose branch is still in its worktree goes on on that branch** with its commits; before, it waited for ever on `a branch named … already exists` (agent 0.350.0, #908, PR #927).
- **Members, solo tasks and coordinators leave simple plan steps to the pool workers first** (`By: worker`: tests from named cases, doc and `changes/next.md` lines, renames, mechanical edits) and rate each result of their own `delegate` requests at once; the next `delegate` waits until they do (prompts, PR #924).
- **A simple read-only question goes to a pool worker first** (PR #931): "is X used anywhere?", "which test pins Y?" — the run adds a plan step and `delegate`s it with `for`, `files` and a read-only `check` (a no-step `delegate` is refused while the run has `.agent/plan.md`); an investigator only when the answer needs judgment. Prompts only; live after the next restart.
- **The harness rates the results of the worker steps it gave out** (agent 0.352.0 · agent-core 0.300.0 · agent-runtime 0.251.0, #925, fixes #918): a result of a harness plan step whose check passed and that was brought into the holder's branch, or passed on as a report, is rated `used` by the harness (log `worker_result_rated`), so the holder's next harness step is no longer refused as `unrated_result` (before: it waited 30 min and went back to the holder). A rating the holder gave first is kept; requests without a plan step are still rated only by their requester.
- The first run of another item (or split part) closes the plan of the item before: the new plan is judged as a first plan, the send-backs spent and a human's "go on" start from zero, and the prompt says `.agent/plan.md` is written anew. A step restored to its earlier title is not a rename (a rename only when no earlier version of the item gave its ID that title). (#541)
- When the plan has `For:` lines, every commit needs a `Step: N.M` trailer.
- A plan committed by mistake is ta- `[limits] run_memory_max_mib` (memory.max in MiB, swap off when set), `run_cpu_percent` (`100` = one CPU), `run_tasks_max` (pids.max): defaults `0` = no limit. **Live since 19.12 ~03:40: 12288 MiB, 1600 %, 4096** (D430). When one is set the daemon makes a cgroup of its own for each run under its own cgroup v2 tree and starts the CLI through `agent sandbox-exec --cgroup` (agent 0.388.0, PR #1005). In Podman the unit needs `PodmanArgs=--cgroupns=private` and `Unmask=/sys/fs/cgroup` (live unit has both since 19.12); without them runs start without limits and a notice says so once per start. A run killed by its memory limit, or stopped by its process limit, says so in its task's notice, `agent status <task>` (`limit:` line) and the log (`run_ended` field `limit_hit`) (agent 0.389.0, PR #1008).ce per start). A run killed by its limit is not yet told so (step D item 1.3).
- `[limits] runs_per_agent` and `runs_per_worker` (1 each; 0 = no limit) runs at once per agent.
- `[accounts.NAME] max_runs` caps runs at once over an account.
- `[limits] max_turns` (300) per CLI invocation, then up to `turn_limit_resumes` (3) automatic resumes.
- The watchdog: `[watchdog] hang_minutes` (30) × `hang_strikes` (3). A gap of `asleep_minutes` (5) counts as a host
  sleep, not a hang.
- A run whose same call (command, file edit or tool call) fails `[watchdog] loop_failures` (30, 0 = off) times in a row with no call ending well between is stopped as hung (`run_hung` with `cause="repeated_failure"`); a worker's request then goes to another worker (agent-core 0.320.0 · agent-runtime 0.266.0, PR #996, #993).
- A session is bounded by `[session] max_context` (150000 tokens) or the agent's own `max_context`. Past it, the next
  run is a new session (`context_bound`).

Claude runs get `--strict-mcp-config` (only agentbus and Serena), `--disable-slash-commands`, a `--disallowedTools`
list, `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1` and `ENABLE_CLAUDEAI_MCP_SERVERS=false`.

The environment of a run, a later source winning: the daemon's, `[agent_env]`, the account's `env`,
`[account_env.NAME]`. Its `PATH` is `[binaries] agent_path`, with the daemon executable's directory put first.

Files under `AGENTS_HOME/tasks/<task>/`: `prompt.md`, `session-prompt.md` (what a resumed run is given), `final.md`,
`questions-<n>.md`, `gate.json`, `gate-<n>.log`, `gate-previous.json`, `context.json`, `outcome.json`,
`description.md` (the lead's PR description), `fix-pass-<n>-findings.md`, `review-pr<n>-pass<p>-findings.md`,
`worker-request-<n>.json` (`.damaged`), `worker-try-<n>.json`, `worker-wait-<n>.json`, `request-workspace-<n>.json`,
`checks/…`.

## 6. Flows

### 6.1 Solo task
- One agent, one worktree, one branch.
- With a `github_token` it goes through gate → PR → review → fix passes → merge, like a round.
- A solo task that fails after using tools climbs the ladder of §0 (new session, another agent of `[replacement] agents`, then the human; #426).

### 6.2 Team
- A coordinator (the lead) and members, with the pool workers available. Items are handed out by tier.
- A coordinator may take an item itself; its PR is published from the branch it committed the item on (0.162.0).
- Rounds: one per item, or one for the whole list (`round-…`).
- The lead is woken at most `[limits] wake_ups_per_message` (2) times for one message.
- When the whole team has been asleep for `[watchdog] asleep_minutes`, the lead is woken, at most twice in a row. Then
  the human gets a team-asleep notice.
- A round that waits for nothing (no run going, nobody owes a step) stands `[watchdog] nothing_wake_minutes` (5): a sleeping member of the round is woken (else the lead), again every 10 minutes, at most 3 times, then the human is told once; logged `round_nothing_woken` (agent 0.373.0, PR #974, #956).
- A member that sleeps with its item unfinished while the lead or another member works is found after
  `[watchdog] asleep_minutes`: it is told how every task of the crew stands, then its lead, then the human once
  (`Team <team>: <member> is stuck with item <item>`) (agent 0.184.0, PR #445); a member that ended a run with `STATUS: DONE` for its item after the item was last sent back (fix pass or lead's return) is not taken for stuck (agent 0.210.0, #526).
  A member whose plan steps are all done is not taken for stuck, and a stuck member is announced once per item (agent 0.245.0, PR #617).
- Team messages are isolated per team. An agent in two teams uses `--for-task`, `--task` or `--team`.

### 6.3 Split
1. The coordinator writes `SPLIT: <item>` and `split-proposal-<item>.json`.
2. The daemon checks `[split] part_limit` (1500, in `unit`, "lines") and sends the proposal back up to
   `corrections` (2) times.
3. A complete valid plan that keeps the item's scope is approved by the daemon itself. A scope change, or corrections
   used up, asks the human once (verdict `split` plus JSON). A coordinator may also ask an investigator of
   `kind=split` for help first.
4. The parts get rounds of their own. The history records `split_decision`; a refusal logs `request_refused`.
5. After a failed part, the next part goes to a configured replacement.
6. A solo task cannot split: its `SPLIT:` is refused with `split_refused_solo` and one notification per task and
   item (agent 0.194.0, #476); its prompt says to ask in a questions file instead.

### 6.4 Gate
- `agent gate` goes through the daemon's queue: one gate at a time, at most 16 waiting, the next one refused.
- A gate asked for with a plan that does not parse is refused at once, before it joins the queue (agent 0.364.0, PR #954, #710).
- Timeout: `[repos.NAME] gate_timeout_minutes` (30) counts only the gate's own work, not its wait for the test lock (agent 0.306.0, #813); a gate that waited too long ends as "test lock busy", not as a failure that blocks the next gate.
- The gate waits in line for the machine's test lock (`TEST_LOCK_WAIT=1`). A process a test left behind does not keep
  the lock.
- A pass counts only on a clean tree. A PR is opened only for a branch whose recorded gate passed at its tip.
- Reuse: at the same clean HEAD with the same command, a pass, or two failures in a row, is the answer. The output
  ends `gate: not run again: …` and logs `checks_decided outcome=gate_reused`. The record is kept in
  memory only. Two failures are no longer the answer once the human has answered a question of the task after
  them: the next gate runs again and is recorded (0.171.0).
- If the lead is DONE and there is no gate record, the harness runs the gate itself. A failure at the tip is retried
  once (`gate_retried`), then sent back.
- A round with no commit of its own is sent back. After 3 send-backs the human is told.
- When a PR of the lead's branch merges, each member that finished on another open round is reported to the lead again, which wakes it; an idle round whose member finished while such a PR is in review shows `waits for the merge of PR #<n> on the lead's branch` (agent 0.221.0, #555).
- A member's item is published only through its lead's branch: the team rules tell the lead that merging a member's branch after its DONE is reading it, not changing it (agent-core 0.194.0, #503); before that, a lead could refuse the merge and the item was sent back as "no commit of its own".
- Events: `gate_dirty_tree`, `gate_cannot_start`, `gate_timed_out`.

### 6.5 Prechecks before review (no model)
- They need a `[repos.NAME.checks]` table. Without it, a round goes straight to review.
- They find:
  - an existing test changed, removed or renamed (human only);
  - a protected path changed (human only); a moved protected file asks about both places; a crate manifest whose only change is the required version raise is not asked (agent 0.242.0, PR #614);
  - a frozen RED test edited outside a test-only `TEST-FIX:` commit listed under `## Tests changed after RED` (human
    only);
    a merge counts only what it changes against git's automatic merge of its two parents, so a clean merge of `main` never counts, even when the round changed the same test file; a conflicted path is judged against the first parent (agent-core 0.272.0 · agent-runtime 0.224.0, PR #824, #811);
  - production code with no added test and no `Test-First: not possible — <reason>`;
  - code committed before its `RED:` commit (CodeBeforeRed, agent 0.249.0, PR #628): sent back to the team naming the code commit. Exception (agent 0.251.0, PR #632): code the harness already pushed passes when a later `RED:` commit with test lines follows it, since a pushed branch is never rewritten;
  - a skip, a lint suppression or a test-detection marker in a file the PR description does not name.
  - a test that ends the process itself, tests hidden by a `cfg` on their module, and a new or changed build script
    (also a new `[build-dependencies]` section or `proc-macro = true` in a `Cargo.toml`), unless the PR names them and
    why; the team gets the text of each finding (agent 0.305.0, PR #801).
  - with `versioned_dirs` set (e.g. `["crates/*"]`; default `[]`, off): a crate whose code changed without its
    `version` raised by one minor from the newer of the merge base and the target branch tip (since PR #495), or a version raised with nothing but tests changed in the crate
    (sent back with the directory, the old and the expected version; #482).
- Human-only findings ask the human at once. The others go back to the team up to `[review] check_passes` (2), then to
  the human.
- Verdicts: `allow`, `refuse`, `allow except <paths>`, in a question titled `[checks:v1]`. Each finding is asked
  once; answers are kept per item in `checks.json`. A refusal is lifted by a later commit
  (`conclude_checks lifted=<n>`).
- There is no check of `## Skipped tests` and no check of the PR size.

### 6.6 PR and review (needs `github_token`)
1. The harness publishes the gated commit to the PR branch without switching branches (`publish_off_branch`). It tries
   `[publish] tries` (3) times, then tells the lead, then the human.
2. The PR description is `tasks/<lead>/description.md` plus Size, Gate, `## Tests changed after RED`,
   `## Allowed beforehand`, `## Unpushed base`, `## Steps done by a worker`, `## Steps returned to their requesters`.
3. The reviewers are `[review] min_first_full_reviews` (2) investigators from outside the team, never one holding a task that is not done, stopped or failed in another unfinished team (agent 0.249.0, PR #628; takeovers skip such agents too). They get no
   investigation tools. A pass is decided only when every review asked for is in; the same reviewer twice is
   refused; reports are cut at 20000 characters.
4. Findings are `[BLOCKER]`, `[MAJOR]` or `[MINOR]`, each with a rule ID and a `CHECK:` line, posted as one numbered
   comment.
5. A reviewer is replaced at once when it failed, was stopped or was refused by its provider, and after
   `replace_after_minutes` (15) when it is paused by a quota or rate limit that is not a provider refusal; a reviewer paused by a provider refusal the rule answers with a pause (no reset time, retries left) is kept until its retry, and the patience does not apply (#834).
6. `[github] trusted_accounts` lists whose PR comments count as instructions.
7. GitHub steps retry with a backoff from 30 s, doubling up to 10 min (`github_step_waiting` / `github_step_resumed`).
   `agent resume <team>` retries at once.

### 6.7 Fix passes and merge
- Fix passes: up to `[review] fix_passes` (5), then the human. The findings file is specific to the PR and the review pass, and the complete findings are also in the prompt (0.164.0).
- A lead fixes one PR at a time, the oldest request first. Its prompt, branch, response and publication stay with that PR; other fixes and the lead's unrelated work wait until it is back in review or ended (0.164.0).
- A PR that is merged or closed is never pushed to or commented on by a fix pass; the history records `publish_skipped`, and a merged PR completes its items at once (0.163.0).
- A FIXED answer with no new commit sends the lead back; in the same fix pass the lead may correct that answer (e.g. to `EXPLAINED <why>`), and the corrected answer is read, so the round goes on to its review instead of asking the human. A repeated `FIXED` in the same pass is no longer refused as an unknown number (0.220.0). Corrections share the publish send-back count (3).
- Since 0.379.0 (#985, fixes #393): a FIXED answer on an unchanged tip is not sent back when the lead's `description-<item>.md` changed at or after the start of the run judged as the response and every open blocker without a pending explanation is answered FIXED; the verifiers check the newly published description. Without a description change the old send-back stays.
- Second opinion on a BLOCKER: on when `[review] allow_second_opinion_on_blocker` (true); at most 3 assignments.
- The merge happens when every reviewer approves, unless `--no-merge` (`pull_handed_over`). It is done at the head
  GitHub carries.
- A merge GitHub refuses with 409 "Head branch was modified" is retried at the next poll with the fresh head, up to
  three times in a row, then the human is notified (0.172.0).
- On a merge conflict: `[merge] conflict_passes` (3) lead passes; then, with `investigator_pass` (true), one
  `kind=conflict` investigation and one more lead pass (`merge_conflict_investigated`); then the human.
- A conflict pass that keeps the approved work and passes its gate is pushed for another merge attempt even when
  `main` moved again meanwhile; a repeated conflict starts the next pass while passes remain. Only an unchanged or
  rewritten tip asks the human (#552).
- A lead that rewrote commits it had already pushed has its work re-grafted on top of the pushed branch and published
  (no more "remote has diverged"); a changed tree of a pushed commit is refused with its own message: re-apply on top of
  the pushed head, never force-push (agent 0.246.0, PR #620).

### 6.8 Workers (delegation)
- The pool is `[tiers] workers`: one for the whole installation, shared by all teams. Providers take turns, and a
  failing worker is not reused.
- An agent's `capabilities` are matched against a request's `requires`.
- Normal agents call `delegate` with `for`, `files`, `check` and `do` (plus `goal`, `steps`, …).
- Refusal causes: NoSuchStep, StepClosed, PathOutside, CheckRefused, PlanUnreadable, MissingFor, MissingFiles,
  MissingCheck, MissingDo, CheckFailed, NoFreeWorker.
- A step whose plan check is `reviewer` is never delegated (CheckRefused, also when the request brings its own
  command check; #449, agent 0.187.0).
- The worker runs in a worktree of its own, made from the requester's committed end, and always commits the named
  files. The result check runs before its commit is brought over. A read-only job (reads or runs commands, commits
  nothing) that ends DONE with its check passed is passed on as a report, not thrown away (#448, agent 0.186.0).
- A solo task gets the notices about its workers (a result, a failure, a request given to another worker) and is woken
  for them, as a coordinator is (#274, agent 0.188.0).
- Settings: `[workers] tries` (2; 0 refused), `seconds` (0 = no limit; since agent 0.385.0 a worker's run that reaches it is stopped while it runs and counts as a wrong result — before, only judged after the run ended; live 2700), `wait_seconds` (600 in the queue). Since agent-core 0.230.0 (PR #647): `steps_per_task` (2; how many `By: worker` steps of one task are out with workers at once, 0 = the harness gives none out) and `step_wait_minutes` (30; a step waiting that long for a free worker goes back to its holder, 0 = never). A plan step may name the steps it waits for with `After: <ids>`.
- After 3 returns with no result, the step goes back to the requester.
- A request waits in the queue while every worker that could take it is on an account at its `max_runs`, or on a
  paused account.
- Interrupted requests resume after a daemon restart.
- A human's stop of a worker answers its request as failed.
- Events: `request_delegated`, `worker_request_ended` (report, brought, conflict, again, returned),
  `worker_request_requeued`, `worker_request_returned`, `worker_wait_returned`, `worker_request_damaged`.

### 6.9 Investigations
- An agent asks with `request_investigation(kind=question|split|conflict)`. Investigators are asked before the human.
- Coordinators, members and solo tasks may ask (`--investigations on`); workers, reviewers and investigators may not.
- The answer or the failure goes to the agent that holds the asking task when it arrives (after a shift or a swap too).
  A waiting solo task is woken for it and told first to call `read_messages`. While an investigator of the team
  works, the asleep watchdog does not count the team as asleep.
- An investigator answers within `[investigations] answer_minutes` (30; 10–1440), in a worktree of its own.
- Choice: a fixed order, with a random tie-break on the oldest activity. Investigators of a paused account are not
  picked.
- Events: `investigation_started`, `investigation_answered`, `investigation_requeued`, `investigation_failed`,
  `investigation_kind_unknown`.

### 6.10 Repository findings
- `finding_add(kind, paths, text)`: `kind` is `flaky_test`, `trap` or `environment`; at most 10 paths; a text of
  1–600 characters; at most 10 open per task per repository. It answers `ADDED F-<n>`.
- `finding_resolve` answers `RESOLVED` or `ALREADY RESOLVED`.
- Stored in `notebooks/<repo>/findings.jsonl`. Read with `agentbus findings --repo <repo> --json`.
- Before a run starts, the daemon picks the open findings about the run's paths (a task's branch changes, a
  worker's step files, an investigation's original task). At most `[findings] max_shown` (8) findings within `max_chars` (3000), from the last `keep_days` (30; 0 = none).
  Each finding is shown once; the IDs shown are saved.

### 6.11 Accounts
- Declared in `agents.toml` as `[accounts.NAME]` with `owner` (required) and an optional `[accounts.NAME.env]`. An
  agent or investigator names one with `account = "NAME"`. Secret variables go into `[account_env.NAME]` of
  `secrets.toml`.
- Checked at load: an agent with an account must be named `<owner>-…`; a missing account, an account nobody names, a
  bad owner, an unknown `[account_env.NAME]`, and a variable set in both `env` and `account_env` are refused.
- A run gets its account's variables (§5). Two agents of one CLI on two accounts each see only their own login.
- **A refusal pauses the account.** A provider refusal (quota or rate limit) of an agent that has an account pauses
  every task of every agent of that account until the same reset. One notification (`Account <name> is paused until
  …`, naming its agents); `agent status` shows `account <name> paused until HH:MM (<reason>)`; at the reset all are
  queued again. Other accounts, also of the same owner, run on.
- **A paused account's agents are never picked**: not an investigator, not a replacement, not a worker. When only
  they could take the work, it waits (it does not fail) until the reset.
  - A member whose lead's account is paused waits for that reset, also across a daemon restart.
  - A task the human paused with `agent pause` stays paused after a daemon restart, also when its last run hit a provider limit: the restart schedules no wake for it (agent 0.240.0, PR #612).
  - A merge conflict the harness asked the human about clears by itself when the lead resolves it and ends DONE: the PR merges without waiting for the answer (agent 0.241.0, PR #613).
- **`max_runs`**: the agents of the account never have more runs at once. A task beyond the limit stays queued
  (`queued, waiting for account <name> (1/1 runs)`).
- **A session belongs to its account.** When an agent's account changes while its task is open, the next run is a new
  session from the `renew` briefing, with reason `account_changed`. It is not counted against `new_sessions`.
- **Shown:** `agent status` writes `<agent> [<account>]`; `agent debug` has an `## Accounts` section (owner, agents,
  variable names, never values).
- `state.json` keeps `accounts`, `account_held_tasks`, `account_waits`, `session_accounts`, `limit_readings` and
  `account_holds`,
  each only when non-empty.
- **Limit readings.** Claude Code writes `rate_limit_event` records: how much of the 5-hour and the 7-day window of
  its login is used, and when each resets.
  - At the end of each run the daemon keeps the newest reading of each window, under the account of the agent that
    ran, or under the agent itself when it has no account. Of two readings, the one read later wins.
  - `agent status` shows one line per account (and per agent without one), after the pause lines:
    `comp-claude: 5h 62% (resets 15:30, read 3 min ago), 7d 41% (resets 2026-12-01 09:05, read 3 min ago)`.
    The age counts from the end of the run. The reset shows its date when it is a day or more away.
  - Both windows are always shown, `—` for a window without a live reading, and every account of `agents.toml` has a
    line even without a reading; a reading of an owner that `agents.toml` no longer names is not shown (0.185.0).
  - `agent status --accounts` prints only the pause and reading lines; it reads the home's files and needs no daemon;
    `no account or limit reading` when there is nothing (agent 0.185.0, PR #444).
  - A reading is dropped when its window resets. The others survive a daemon restart (`limit_readings`).
  - Only the Claude CLI gives readings. Another CLI, or a record of another shape, gives none and no error.
  - Without `hold_at` a reading only informs: it pauses nothing and holds no run.
- **Hold before the limit (`[accounts.NAME] hold_at`, 0–1, no default = never held).** When a reading of either window
  reaches the share, no new run of the account starts until that window resets: running runs finish, queued tasks
  wait, nothing fails, and no investigator of the account is picked for a review or a request.
  - One notification: `Account comp-claude is held until 15:30`. Log events `account_held` and `account_released`.
  - A later, lower reading does not end the hold; a daemon restart keeps it (`account_holds` in `state.json`).
  - `agent run` refuses an agent of a held or paused account (#711). A member or lead waiting on a hold or pause longer than `[replacement] limit_wait_minutes` is handed to a free agent of another account (agent 0.383.0, PR #991); `agent swap` of such a paused task to a free account starts it at once (agent 0.384.0, PR #995).
  - Only accounts get it (an agent with no account is never held), and only Claude and Codex CLIs give readings (Codex: read after the run from the newest
    `rollout-*.jsonl` of its session under the account's `CODEX_HOME`, else `~/.codex`; agent-runtime 0.150.0, #450).

## 7. Hand-overs and recovery

The reasons (`Trouble`):

| Reason | Meaning |
|---|---|
| `no_status` | the run ended without a `STATUS:` line |
| `hang` | the watchdog killed it |
| `turn_limit` | it ran out of turns |
| `no_tool_call` | `FAILED` with no bus tool call |
| `busy` | it waited for an agent busy elsewhere |
| `daemon_down` | the daemon went down during the run |
| `context_bound` | the session outgrew its bound |
| `failed` | `FAILED` after using tools |
| `round_overdue` | `[limits] round_minutes` passed without a PR in review |
| `human` | `agent renew` |
| `swap` | `agent swap` |
| `account_changed` | the agent's account changed while the task was open |

### The ladder (`SameSession` → `NewSession` → `GiveUp`)
- No status: the run resumes in the same session up to 2 times. Then it gets a new briefed session of the same agent,
  up to `[replacement] new_sessions` (1; 0–10). The last hang strike and the last turn-limit resume go the same way.
- The first run of a session that fails with no tool call is retried once in a new session (`run_no_tool_retry` /
  `run_no_tool_failed`).
- A member that fails after a tool call goes to the first that can take it: a new session (`failed`); an idle agent
  of `[replacement] agents` of the same tier (at most `[replacement] replacements`, 1; 0–10, per task — counted in the
  task's current round only, agent 0.252.0, PR #638; human hand-overs never count); the team's lead; the human.
  Past `replacements` a member's work goes to its lead when the lead can take it (waits while the lead's account is
  paused); only a member whose lead's tier is below the item's fails and asks the human (agent 0.262.0, PR #669).
- `[replacement] mode`: `auto` (default) as above; `lead` the lead at once; `off` the human.
- A solo task or a coordinator that fails after a tool call stays failed.
- Workers, reviewers and investigators are outside the ladder. Reviewers are replaced by their own rule (§6.6).
- If the lead already holds the member's work, the member is closed.

### What a hand-over keeps
- The holder's in-progress and fixing items move to the new agent, on the same branches, in the same worktree.
- The new agent gets a new briefed session and a `holder_changed` checkpoint.
- Its bus membership is moved before its first run (`agentbus team-replace`, bus event `member_replaced`).
- **A lead shift in a team keeps the bus records straight** (agent 0.181.0, #434/#435): the daemon calls `agentbus
  team-trade` (swaps the two members' task, branch and worktree, prints `TRADED a b`) before the lead claim; at startup
  it trades exact crossed pairs left by older daemons. History event `members_traded`. A legacy replacement between
  current holders is not queued; another refused replacement warns once until restart.
- The tier rule: the harness picks an agent of the same tier and never gives a task to a lower tier. A human's swap
  skips that rule, but never gives a task to a worker.
- The candidates leave out the holder, the team's members and reviewers, refused agents and agents of a paused
  account.
- Logged as `task_handed_over` with the reason word; `to` is an agent or `lead`. A provider refusal logs
  `task_agent_changed`.

### Busy hand-over
- A queued task waits for its agent: "queued, waits for X, running in team-…" (`task_waits_for_agent`).
- After `[replacement] busy_after` (300 s; 0 = never), it goes to a free agent of `[replacement] agents` of the same
  tier, the one whose CLI has the fewest runs (`task_handed_over reason=busy`); not limited by `replacements`,
  so a task taken over before is handed over again (#512).
- Never handed over this way: running tasks, tasks waiting for the human or a review, a coordinator while a member
  runs, reviewers and workers.

### Round limit (`[limits] round_minutes`; default 0 = off)
- After that many minutes without the round's PR in review, the run is cut, a `RoundOverdue` checkpoint is taken and
  the task is handed to another agent, or to the lead.
- It does not run while the PR is in review, approved or being fixed. Time waiting for the human is not counted.
- An agent that never commits is cut too.
- A member's clock leaves out the wait after it reported DONE until its next run, so a late message from the lead
  does not cut a member that finished and waits for publication (#550).
- The clock also stops while the task's gate is queued or running, and while the lead has a question open for the
  member's round (agent 0.309.0, #819).
- An overdue member whom no `[replacement]` agent can take, in a team whose lead cannot use its work (`per-item`, or
  `[sandbox] mode` not `off`), gets one new session of its own on its own worktree instead of a hand-over to the lead;
  its briefing names the round, its item and the limit (agent 0.312.0 · agent-core 0.273.0, PR #823, #756 part 1).
- A second overdue in the same round, with no `[replacement]` agent free, stops the task instead: its questions
  file asks the human whether the same agent gets one more session or the task stays stopped (agent 0.313.0 ·
  agent-core 0.274.0, PR #825, #756 part 2). The answer `a` (or `ok`) starts that one more session on its own
  worktree, with a briefing that says the round is overdue; any other answer leaves the task stopped; a third
  overdue asks again (agent 0.314.0 · agent-core 0.275.0, PR #827).

### Provider refusals (rate limit, quota)
1. The task pauses until the provider's reset (`resetsAt`), or for `[limits] rate_limit_pause_minutes` (5) or
   `quota_pause_minutes` (30). The agent is kept out of new tasks, reviews and takeovers until then.
2. It retries in the same session `[replacement] limit_retries` (1) times.
3. When those are used up, or the reset is later than `limit_wait_minutes` (60), the task moves to a free agent of
   another provider, first from `[replacement] agents`, then from `[tiers] normal`; a lead goes to a free
   investigator (`decision_taken decision=limit`, `task_agent_changed`). It counts against `replacements`.
   A queued or paused reviewer whose account hold outlasts `limit_wait_minutes` is replaced at once the same way (agent 0.242.0, PR #614).
4. With nobody free it logs `task_wait_for_free_agent`. Status says "waits for the provider of X until …".
- A member whose runs went bad (FAILED, no status, hang, turn limit, retries exhausted at restart) is not handed to a lead
  that cannot write its worktree: in a per-item team, or with the lead's sandbox on, the member's task fails and the human
  gets a notice. Integration teams without a sandbox keep the hand-over (agent 0.323.0, PR #855, #756 closed).
- An agent that has an account pauses its whole account instead (§6.11).

### The briefing of a new session (`prompts/harness/run/briefing.md`)
- The last checkpoint ("Go on from it…").
- The PR and its review: the number, the review state, the findings by number, and the order to keep the same PR and
  fix the open findings.
- The commits, uncommitted files, run endings, the plan, the newest 10 answers and the unread messages.
- A resumed run (same session) gets only what changed (`session-prompt.md`).

### Daemon restart
- `[restart] session = "new"` (the default): a run cut by the restart goes on in a new briefed session, reason
  `daemon_down`, not counted as a retry. `"same"` resumes the cut session.
- Stop: SIGTERM, then SIGKILL after 10 s (`KillMode=mixed`).
- What is lost is in §12.

### Snapshots and checkpoints
- Worktree snapshots, taken at daemon start: `refs/agents/snapshots/<round>/<task>/<n>`; checkpoint snapshots
  `…/c<n>`. Restore with `git checkout <ref> -- .`. Above `[snapshot] warn_mb` (200): `snapshot_large`; a failure:
  `snapshot_failed`. Snapshots of cut runs are never pruned.
- A checkpoint is a `checkpoint` history record: what is meant (the R/K requirements), what is done (met, partly met,
  not started), what is left, with a `next` line.
- Causes: RoundOpened, Commit (looked at once a minute), PullOpened, PullPushed, PullReady, Checked, SplitDecided,
  ReviewSubmitted, FixPassStarted, FindingAnswered, FindingJudged, WaitsForHuman, QuestionAsked, QuestionAnswered,
  PullApproved, MergeRefused, PullMerged, PullHandedOver, PullClosed, RunEnded, RoundOverdue, HolderChanged,
  DaemonStarted, RequestStarted, RequestChecked, ReviewStarted, FindingsWritten, InvestigationStarted,
  InvestigationAnswered.
- Jobs with checkpoints: an item, a worker request, a review, an investigation.
- A failure logs `checkpoint_failed` (also with `cause=history_stalled`).
- The agent's own tool is `checkpoint(summary, next_steps)` (not for investigators).

### Idle teams
- A team is removed after `[limits] idle_team_minutes` (120; 0 = off). One scan removes at most 3 teams, the idlest untried first; refused teams take turns (#548). Since 0.377.0 (#978) the sizes and the deletion run in a background job: `agent status` keeps answering during a removal, and `team_removed` is logged when the files are gone. A removal (idle or `agent remove`) deletes the task directories of the coordinator, members and reviewers only; the pool workers' task directories stay in `tasks/` (#1012).
- It is kept while a task or a check runs, work is queued, the human paused or stopped a task, a provider limit has
  not reset, or a round waits for another team's PR to merge. Unanswered questions do not keep it.
  A member stopped by the harness (outside an open round, idle-run bound) does not keep it; one stopped by the human,
  or any stopped member while a round is open, does (agent 0.367.0, #961, fixes #959).
- The minute scan runs no git for a team it cannot remove (a run going, a hold), reads each branch tip once per team and
  saves `state.json` once per scan, so `agent status` no longer stalls (agent 0.368.0, #962, fixes #958).
- No replacement team is started.
- Worktrees from before identity records (pre-0.304.0) no longer block idle housekeeping or team removal: they are read
  through the saved checkout, with no git run inside them (0.307.0, #812). Snapshot pruning skips them too and works
  through a recorded worktree or the saved checkout (0.311.0, #822).

### Reminders and cuts
- After `[commit_reminder] lines` (300) uncommitted lines or `minutes` (30): `commit_reminded`. Then `commit_followed`,
  or `commit_cut` after `cut_after` (20 min).
- At `context_percent` (80) of the context: `context_reminded`.
- After `[serena] remind_after` (40) code searches without Serena: `serena_reminded`.

### Disk
- Below `[disk] low_free_gb` (100): a warning, and the reviewers' `target/` is cleaned (`build_directory_removed`).
- Below `min_free_gb` (20): no new runs, and `agent run` is refused.
- Check and gate checkouts under `verify/<task>/` cut off by a daemon stop are removed at the daemon's next start, and a task's checkouts go when the task ends (agent 0.372.0, PR #970, #953; verified 18.12 01:27: 246 leftover directories removed, only `verify/check-build/` kept).

## 8. Rules enforced in code, and rules that are not

Enforced in code:
- **The commit-msg hook** (`agent guard-commit`). It is installed per run through `GIT_CONFIG_KEY_n` /
  `core.hooksPath`; nothing is written into the repository.
  - It refuses (exit 86) a commit that removes or replaces lines of a test frozen by a `RED:` commit, unless the
    subject starts with `TEST-FIX:`.
  - A `TEST-FIX:` commit that touches other files is refused.
  - When the plan has `For:` lines, every commit needs a `Step: N.M` trailer.
  - A plan it cannot read or parse skips only the `Step:` check, with the warning `the steps of this commit were not
    judged (…); other commit checks still apply`; frozen tests and foreign merges are still judged (agent 0.370.0, #965).
  - Any other failure of the hook lets the commit through.
  - It loads its refusal texts from `AGENTS_PROMPTS_DIR`, which the daemon sets for every run to its own prompts directory; without the variable, from `$AGENTS_HOME/prompts` (on this installation a symlink to the checkout's `prompts/`).
  - It does not check GREEN/REFACTOR subjects or the subject length.
  - A sandboxed run's guard and other in-run commands read the daemon's own copy of `agents.toml` from a granted directory, so saving the live file with an editor (write to a temporary file, then rename) no longer breaks them; they keep the configuration the daemon started with until its next start (agent 0.371.0, #950).
  - It is on by default; `[repos.NAME.checks] commit_guard = false` turns it off.
  - Every call of the hook leaves a line in `commit-guard-calls` of the run's directory (`guard 86`, `skipped other-repo`, `skipped no-agent`); a run that starts without a working guard (`disabled`, `no_binary`, `no_hooks`) logs `commit_guard_off` once and leaves `commit-guard-off`; when a run ends every commit of it is judged again, and one that got past the guard (`--no-verify`, `core.hooksPath=`, cleaned environment) and edits a frozen test is logged `commit_guard_bypassed` and listed in `commit-guard-bypassed` — nothing is reverted, the checks before the review still send it back; `agent status <task>` shows both under `context:` (agent 0.211.0 · agent-runtime 0.164.0, #528).
- The prechecks (§6.5). The `Allow:` validation (§4).
- `agent run`: unpushed base commits and low disk are refused.
- The gate (§6.4): one at a time, a pass only on a clean tree, a PR only with a pass at the tip.
- The review: a pass waits for every review asked for; the same reviewer twice is refused; reports are cut at 20000
  characters.
- Plan step checks are run; gate-like commands are refused as checks.
- The worker request contract and the result check before bring-over.
- The split `part_limit`.
- The tier rule on hand-over. `max_runs` and account pauses.
- The Claude flag set (§5).
- The configuration:
  - every table denies unknown keys;
  - `secrets.toml` must have no group or other permission bits and be at most 64 KiB.
- The bus:
  - coordinator-only tools (`quiz_start`, `quiz_results`, `team_exclude`, `handover_lead`, split and conflict
    requests) are checked at runtime;
  - reviewers get no investigation tools;
  - workers get no delegation tools.
- Secrets are cut: `[REDACTED]` in the history and the log, `<cut>` in debug bundles.

Not enforced in code, only by reviewers and prompts:
- The PR size of 1500/2000 lines. The PR-1 diff size is measured and written into the description. The only 1500 in
  the code is `[split] part_limit`.
- The `WhatsNew.md` entry (the version bump per crate is checked through `versioned_dirs`, #482).
- The `## Skipped tests` section.
- The RED/GREEN order, beyond the frozen-test guard and the "no added test" precheck.
- README updates.
- Who may lead. For example, "deepseek models only as workers" is the owner's policy, not a rule in the code.

## 9. agentbus

### MCP tools: 37

Counted from `toolDefs`, `invToolDefs`, `teamToolDefs`, `collabToolDefs`, `delegationToolDefs` and
`consultToolDefs`.

| Group | Tools (arguments) |
|---|---|
| Messages (6) | `list_agents`, `send_message(to, text, wake)`, `read_messages(history)`, `read_message(id)`, `set_status`, `wait_for_message(from, timeout_seconds ≤600, include_broadcast)` |
| Reservations (3) | `reserve(resource, note, wait_seconds ≤600)`, `release`, `list_reservations` |
| Investigations (3) | `request_investigation(question, kind=question\|split\|conflict, item, context, wait_if_full)`, `record_decision(investigation_id, decision, justification)`, `investigation_status` |
| Quiz (4) | `quiz_start`, `quiz_answer`, `quiz_results(wait)`, `team_exclude(agent, reason)` |
| Consult (3) | `consult_start(text, minutes)`, `consult_reply(id, text)`, `consult_results(id, wait)` |
| Team (3) | `team_status`, `claim_lead`, `handover_lead(to)` |
| Board (6) | `board_add(title, details, level easy\|normal, for)`, `board_list`, `board_claim`, `board_done(id, result, gate_exception)`, `board_release(id, note)`, `board_progress(id, note)` |
| Notebook (3) | `notebook_read(section, last, search)`, `notebook_append(text, tag)`, `notebook_write_section(name, text)` |
| Checkpoint (1) | `checkpoint(summary, next_steps)` |
| Findings (2) | `finding_add(kind, paths, text)`, `finding_resolve` |
| Delegation (3) | `delegate(goal, workdir, steps, returns, terms, requires, answers_to, answers, for, files, check, do)`, `delegation_status`, `delegation_feedback(id, verdict used\|corrected\|discarded, note)` |

Which runs get which tools:
- `agentbus serve --investigations=off|on`: the daemon passes `off` for reviewers.
- Investigators get no quiz, board, consult or checkpoint tools.
- The worker tier gets no delegation tools.
- A run with no team gets the base, wait, findings, notebook, checkpoint and delegation tools only.
- A remote member (`--relay`) loses `reserve`, `release`, `claim_lead`, `handover_lead`, `delegate`,
  `request_investigation` and `wait_for_message`.
- `board_done` of a worker or member is refused until a gate passed at its last commit (`agent _board_done_check`, #404); `gate_exception` passes it without one.

### CLI subcommands: 48

The daemon calls them with a 15 s timeout and parses their output and exit codes.
- `serve`, `send`, `log`, `status`, `release`, `normalize`, `delegate`
- `inv-next`, `inv-set`, `inv-get`, `inv-pending`, `inv-list`, `inv-add`, `cancel-pending`
- `checkpoint-get`, `findings`, `notes`, `round-size`
- `board-release-agent`, `board-dump`, `board-add`, `board-claim`, `claim-lead`
- `team-create`, `team-set`, `team-replace`, `team-trade`, `team-done`, `team-get`, `team-list`, `team-waiting`
- `lead`, `lead-cancel`, `lead-answer`, `lead-kick`, `lead-member`
- `node-checkout`, `node-request`, `node-doorbell`
- `helper-next`, `helper-owned`, `helper-set`, `helper-get`, `helper-dump`, `helper-list`
- `helper-remote-list`, `helper-remote-prepare`, `helper-remote-finish`

The state lives in the bus directory under `flock`. `agentbus/testdata/state-legacy.json` must keep loading.

Remote/multi-node code exists (`lead_http.go`, `job_registry.go`, `node-*`, `helper-remote-*`). It is not documented
in README.long.md, and whether the daemon drives it is unverified.

## 10. Configuration

`agents.toml`:
- Every table is optional and denies unknown keys. At most 1 MiB.
- Required: `cli` (agents and investigators), `owner` (accounts), `base_branch` and `gate` (repos).
- `Minutes` keys must be ≥ 1. Most plain-integer keys take 0 = off.
- There is no `[daemon]`, `[ntfy]`, `[providers]` or `[gate]` table.
- `config/agents.example.toml` is the template, and a test reads it. It sets `round_minutes = 120`; the default is 0.

| Section | Keys (default) |
|---|---|
| top level | `language` ("English"; for texts only the human reads) |
| `[agents.NAME]`, `[investigators.NAME]` | `cli` (required: `claude`\|`codex`\|`gemini`\|`opencode`), `model` (the CLI's default), `args` ([], at most 64), `max_context` (from `[session]`; 0 off), `context` (>0), `output` (>0, ≤ `context`), `capabilities` ([]; `os\|arch\|build\|test\|hw\|net:value`), `account` (none). Names `[a-z][a-z0-9-]*`, at most 32 bytes, not in both lists. |
| `[accounts.NAME]` | `owner` (required, lowercase letters and digits), `env` sub-table ({}), `max_runs` (none = no limit; 0 refused), `hold_at` (none = never held; 0–1, else refused naming the account). NAME at most 64 bytes. |
| `[tiers]` | `normal`, `workers` ([]). Every agent is in exactly one list. |
| `[build]` | `incremental` (false; sets `CARGO_INCREMENTAL`) |
| `[binaries]` | `claude`, `codex`, `agy`, `opencode`, `agentbus` (bare names, looked up in PATH), `serena` (none = no Serena), `agent_path` (`/usr/local/bin`, `/usr/bin`, `/bin`; the daemon's directory is put first) |
| `[watchdog]` | `hang_minutes` (30), `hang_strikes` (3), `asleep_minutes` (5) |
| `[limits]` | `idle_team_minutes` (120; 0 off), `idle_team_restarts` (1; no effect), `max_turns` (300), `turn_limit_resumes` (3), `quota_pause_minutes` (30), `rate_limit_pause_minutes` (5), `tail_lines` (30), `wake_ups_per_message` (2), `runs_per_agent` (1; 0 no limit), `runs_per_worker` (1; 0 no limit), `round_minutes` (0 = off), `lead_shift_minutes` (0 = off; 1–1440; counted, no shift made) |
| `[investigations]` | `answer_minutes` (30; 10–1440) |
| `[disk]` | `low_free_gb` (100), `min_free_gb` (20) |
| `[snapshot]` | `warn_mb` (200) |
| `[restart]` | `session` ("new"\|"same"; "new") |
| `[session]` | `max_context` (150000; 0 off) |
| `[publish]` | `tries` (3) |
| `[merge]` | `conflict_passes` (3), `investigator_pass` (true) |
| `[review]` | `allow_second_opinion_on_blocker` (true), `min_first_full_reviews` (unset → 2; when set it must be ≥ 2 and within the investigator roster), `fix_passes` (5), `check_passes` (2), `replace_after_minutes` (15) |
| `[plan]` | `roles` (solo, member, coordinator), `bounces` (3), `check_seconds` (120; 0 = no checks run), `check_refuse` (`agent gate`, `make gate`) |
| `[workers]` | `tries` (2; 0 refused), `seconds` (0 = no limit), `wait_seconds` (600), `steps_per_task` (2), `step_wait_minutes` (30) |
| `[split]` | `part_limit` (1500; 0 off), `corrections` (2; 0 = the human at the first fault), `unit` ("lines") |
| `[replacement]` | `new_sessions` (1; 0–10), `agents` ([]), `mode` ("auto"\|"lead"\|"off"; "auto"), `replacements` (1; 0–10), `rejections` (5; 0–10; shown only), `busy_after` (300 s; 0 never), `limit_retries` (1; 0–10), `limit_wait_minutes` (60) |
| `[git]` | `name` ("{agent} (team-agents)"), `email` (a `.invalid` template per agent), `signing_key` (none = unsigned) |
| `[github]` | `trusted_accounts` ([]), `api_base` (the public API; http only to loopback), `agent_access` ("inherit"\|"read"\|"none"; "inherit" — the GitHub access a run and a command check get; "read" needs `github_read_token`, refused at load without it; #937) |
| `[notifications]` | `command` (none = files only), `directory` (`AGENTS_HOME/notifications/`) |
| `[questions]` | `open` ("off"\|"vscode"; "off"), `vscode_server_dirs` ([]), `editor` ($VISUAL, then $EDITOR) |
| `[history]` | `enabled` (true), `max_text_bytes` (1048576), `keep_days` (0 = keep all) |
| `[log]` | `level` ("info"), `keep_days` (0) |
| `[web]` | `listen` (127.0.0.1:8787), `allowed_logins` ([]); parsed, no server |
| `[serena]` | `remind_after` (40; 0 off) |
| `[commit_reminder]` | `lines` (300), `minutes` (30), `cut_after` (20), `context_percent` (80; ≤ 100) |
| `[findings]` | `keep_days` (30; 0–365, 0 = none shown), `max_shown` (8; 1–20), `max_chars` (3000; 500–10000) |
| `[repos.NAME]` | `base_branch` (required), `gate` (required; an argv, not a shell line), `gate_timeout_minutes` (30) |
| `[repos.NAME.checks]` | `test_paths`, `code_paths`, `protected_paths`, `versioned_dirs` ([] each, at most 256 patterns), `commit_guard` (true) |

Keys that do not exist: any limit on the number of teams.

`secrets.toml` (key names only):
- `github_token`;
- `github_read_token` — read-only token given to runs (as `GH_TOKEN`/`GITHUB_TOKEN`, no user `gh` login) with `[github] agent_access = "read"` (#937);
- `[agent_env]` VAR → secret, for every model CLI run;
- `[account_env.NAME]` VAR → secret, for one account (VAR may not also be in that account's `env`);
- `[notification_env]` VAR → secret, for the notification command only.

The file must have no group or other permission bits, be at most 64 KiB, and has no unknown keys.

## 11. Observability

### `agent status`
- A versions line, `agent X · agent-core X · agent-runtime X · agent-web X`, plus `daemon: … (differs from this
  command)` or `daemon: version unknown`.
- A line per paused account: `account <name> paused until HH:MM (<reason>)`.
- A line per account (or per agent without one) with a limit reading:
  `<account>: 5h 62% (resets 15:30, read 3 min ago), 7d 41% (…)` (§6.11).
- Per team: `<team> <repo> <merge> N pending, N in progress, N in review, N approved, N done "<desc>"`.
- Per round:
  - its state: `only local`, `PR draft`, `PR ready`, `PR in review`, `PR approved`, `delivered by PR #N, waits for its
    merge`, `closed, <how>`;
  - what it waits for, and since when;
  - `nothing: this is a defect` logs `daemon_task_failed operation=round_wait`.
- Per member (the coordinator, members, workers, reviewers):
  - `<agent> [<account>]`;
  - what it does: `waits for <agent>, running in <team>`, `in a new session`, `for <held>`,
    `queued, waiting for account <name> (n/m runs)`;
  - `last activity HH:MM`, `waiting since … (N min)`;
  - the reviewers' `working` / `done, 1st review finished …`.
- Trailer lines: `runs: claude N, codex N`; `refused by their provider, kept out …: A until T`; `pool:` with each
  worker `free` or `<team> (step N)`; the history health line; `disk: N GB free, limit N GB`.
- A round target adds the PR, the open findings by severity, the review passes, and the tasks with worktree, branch,
  runs and snapshots.
- A task target adds `context: first N tokens, last N tokens`.

### `agent debug` bundle
- It goes into `<out>/debug-<id>-<unix>-XXXX` (mode 0700). The command prints the directory and `SUMMARY.md`.
- Contents:
  - `SUMMARY.md` (under 100 KB): Anomalies, … , `## Accounts`, … , Machine;
  - `facts.txt`, `team.json`, `status.txt`, `state/<task>.json`;
  - `tasks/<task>/…` with the last 3 `gate-*.log`;
  - `git/<task>.txt`, `git/<task>-commits.txt`, `git/removed-worktrees.txt`, `untracked/<task>.txt`;
  - `history.txt` and `.jsonl`, `daemon-process.txt`, `daemon-log.txt`;
  - `bus.txt`, `notifications.txt`, `machine.txt`;
  - `agents.toml`, and `secrets.toml` with names only;
  - tool counts (Serena, shell, other) and the pool workers.
- Secrets are cut as `<cut>`: the values of `secrets.toml` (also `[account_env]`), and env vars ending in TOKEN,
  SECRET, PASSWORD or KEY.
- Anomalies: NoDaemon, NewerExecutable, VersionMismatch, FailedTask, PausedTask, StaleTask, NobodyWorking,
  UnansweredQuestions, DirtyLead, DirtyGate, GateAtOtherCommit, NoGatePassAtTip, WaitingWithoutPr, UnmergedBranch,
  OriginDiffers, FullFilesystem (≥ 90%), Unreadable.

### Log events
76 `LogEvent` variants (`crates/agent-core/src/log.rs`), each with a fixed level; the list is in `docs/log.md`. The
names to search for:
- Runs: `run_started`, `run_ended`, `run_ended_without_status`, `run_hung`, `run_quota_exhausted`, `run_rate_limited`,
  `run_no_tool_retry`, `run_no_tool_failed`, `cli_output_unreadable`
- Hand-overs: `task_handed_over`, `task_agent_changed`, `task_wait_for_free_agent`, `task_waits_for_agent`,
  `decision_taken`
- Teams and rounds: `team_changed`, `team_removed`, `team_not_started`, `round_changed`, `item_phase_changed`,
  `task_status_changed`, `delivery_closed`
- Gate and review: `gate_cannot_start`, `gate_timed_out`, `gate_dirty_tree`, `checks_decided`, `reviews_requested`,
  `review_report_late`, `publish_off_branch`, `worktree_switched`, `worktree_switch_refused`
- Outside calls: `github_step_waiting`, `github_step_resumed`, `github_call_failed`, `git_call_failed`, `bus_down`,
  `outside_call_completed`, `peer_gone`
- Workers: `request_delegated`, `worker_request_ended`, `worker_request_returned`, `worker_request_requeued`,
  `worker_wait_returned`, `worker_request_damaged`
- Investigations: `investigation_started`, `investigation_answered`, `investigation_requeued`, `investigation_failed`,
  `investigation_kind_unknown`, `merge_conflict_investigated`
- Reminders: `commit_reminded`, `commit_followed`, `commit_cut`, `context_reminded`, `serena_reminded`
- Daemon: `daemon_started`, `daemon_stop_requested`, `daemon_stopped`, `daemon_panicked`, `daemon_task_failed`,
  `state_save_failed`, `restart_corrected`, `configuration_name_missing`
- Human: `questions_answered`, `questions_file_opened`, `questions_file_invalid`, `control_used`,
  `notification_sent`, `notification_failed`
- Other: `snapshot_failed`, `snapshot_large`, `checkpoint_failed`, `history_record_incomplete`,
  `build_directory_removed`, `request_refused`

agentbus has its own log (`agentbus log`) and bus events (`member_replaced`, …), with the same record schema.

### History (`history.db`, `docs/history.md`)
- Records: `team`, `round`, `run`, `launch`, `session`, `step`, `run_end`, `changes`, `snapshot`, `event`, `plan`,
  `judgement`.
- Events (30): `split_decision`, `gate`, `checked`, `pull_opened`, `pull_pushed`, `pull_ready`, `pull_approved`,
  `pull_merged`, `pull_handed_over`, `pull_closed`, `review_asked`, `review_submitted`, `fix_pass_started`,
  `finding_explained`, `finding_accepted`, `finding_rejected`, `finding_raised`, `second_opinion_asked`,
  `second_opinion_ended`, `finding_confirmed`, `finding_not_confirmed`, `question_asked`, `question_answered`,
  `controlled`, `serena_reminded`, `notified`, `round_closed`, `team_ended`, `checkpoint`, `lost`.
- Run reasons: `first_run`, `item`, `wake_up`, `request`, `fix_pass`, `second_opinion`, `review`, `ask_human`,
  `verdict_missing`, `checks`, `answers`, `resumed_by_human`, `turn_limit`, `continuation` (unverified).
- Run end `how`: `reported`, `no_status`, `quota_exhausted`, `rate_limited`, `turn_limit`, `hung`, `stopped`
  (unverified).
- Usage per run: the table `run_usage` (`agent log --show usage`).
- Exit per run: the table `run_exits` (history schema 42, #436) keeps each run's exit code or signal, also after a `STATUS:`;
  `agent log --round/--team` shows it in the "ended:" line, e.g. `ended: reported DONE (exit code 2)`,
  `ended: stopped by the human (signal 15)` (#440). Runs from before schema 42 are told as before.

### Notifications
- Files `notification-<UTC stamp>-<n>.md` (mode 0600; line 1 is the title, at most 200 bytes; a body of at most
  64 KiB) in `[notifications] directory`.
- `[notifications] command` runs with the file's path as its last argument, a 30 s timeout and `[notification_env]`.
  It logs `notification_sent` or `notification_failed` and writes the history event `notified`.
- There is no built-in ntfy. The hook examples are `examples/notify/ntfy.sh` and `examples/notify/pushsafer.sh`.
- Kinds (26): Questions, QuestionsMissing, Incomplete, Hung, TurnLimitExhausted, TurnLimitNoSession, Paused, Failed,
  FailedNoTool, NoStatus, NoStatusSignal, StartFailed, RunFailed, Decision, NotAsked, Opinion, NoVerdict, Approved,
  MergeFailed, Closed, PublishFailed, Merged, TeamAsleep, TeamDone, AgentChanged, NoFreeAgent.
- Plus the account-paused notice, and prompt templates for disk, removal, split, tier, a GitHub refusal and a held
  hand-over.
- A team on a list without items that closes with commits on its lead's branch gets one notice "Work of a list without
  items is not published" (team, task, branch, number of commits) and a `warn` `itemless_work_unpublished` (agent 0.192.0, #472).
  The work itself is still not published as a PR.

## 12. Kept in memory only (lost on a daemon restart)

- The gate's reuse record and its failure count per commit. A restarted daemon runs the next gate of every task.
- The gate queue. A gate whose client went away is not noticed.
- Publish send-back counts and the gate hold after three.
- Split refusal and bounce counts.
- Merges GitHub refused, and the count of 409 "Head branch was modified" refusals per PR (0.172.0).
- The count of the asleep team's lead wake-ups.
- The round-limit cut and timers (they are cut again after a restart).
- The idle clock of a team.
- GitHub waits.
- Reminders.
- Notices still in the outbox, and why a queued run starts (it starts as a plain continuation).

Kept across a restart (`state.json`):
- account pauses and their held tasks;
- account waits;
- session accounts;
- the newest limit reading of each window, per account (until its window resets);
- interrupted worker requests;
- the tasks, rounds and holders.

## 13. Other limits in the code

- The daemon waits for GitHub and git calls (at most 30 s per GitHub attempt, a push at most 10 min, an agentbus call
  at most 15 s). A hang leaves the socket unanswered that long.
- A review that cannot be posted counts and is only logged.
- A solo agent that takes its next item while the first is in review switches branches by what the prompt says, not
  by the daemon.
- Wake-ups are bounded; an agent that never reads its messages is woken at most `wake_ups_per_message` times.
- There is no same-vendor rule for reviewers.
- `docs/architecture.md` says a failed or stopped reviewer is not replaced; the code replaces it
  (`decide/reviewer.rs`).
- `config/agents.example.toml` `[repos.team-agents.checks]` still lists `bin/`, `live/` and `*.bats`, which were
  removed.
- `CLAUDE.md` speaks of "an `--autopilot` decision"; there is no such flag.
- A stale module comment in `crates/agent/src/main.rs` says "other commands arrive with later items".

## 14. Known bugs

- A finished worker job is no longer looked at: its job ends when the workspace is released, and a job whose worktree is gone is dropped at its next look with one `checkpoint_failed` warning (#374, agent 0.189.0).
- Limitation: a round whose PR the human merged on GitHub stays open, and the lead is sent back with "no commit of its
  own" (#373).
- Limitation: a lead given an item works on the item branch, but publication checks the lead's task branch (#370).
- A queued task starts in queue order also when a finished build-directory removal has not been collected yet (0.165.0).
- A plan question answered "ok — a) …" means a) (agent 0.238.0, PR #608, #356).
- Limitation: a run stopped before its CLI made a session is resumed with that session after a restart, and fails
  (#345).
- Limitation: a solo task's `SPLIT:` is ignored silently (#330).
- Limitation: `agent stop` of a failed solo task abandons its round, and the resumed task never opens one again
  (#318).
- `make test-one CRATE=<crate> [TEST=<filter>]` runs one crate's tests under the machine's test lock (`GATE_WAIT=1` waits in line). Without `CRATE` it fails at once with a usage line (exit 2).
- The test lock lets a holder past `TEST_LOCK_STALE_MIN` keep the lock while its run still uses CPU; only a holder
  with no progress is taken over as hung (PR #402, `tools/test-lock.sh`).
- Limitation: `publish_off_branch` is logged every 5 s while a round waits (#307).
- Each PR's body comes from its item's own `tasks/<holder>/description-<item>.md`; the prompt of whoever holds the PR
  names the file — a coordinator, a solo task, and in a per-item team also the member that holds the item, in its run
  and its fix pass (agent 0.369.0, #963). A missing item file falls back to `description.md`, an empty one does not
  (0.167.0, #305).
- Limitation: a provider refusal cannot be lifted, and a paused task brings it back at every start (#293).
- Limitation: a fix pass on a merged PR posts its comment in a loop (#256).
- A done lead whose branch holds only the newest remote base is sent back ("no commit of its own") instead of an empty PR
  being asked for again and again; publication fetches the base first and tries again if the fetch fails (0.166.0).
- A team none of whose own worktrees survives is removed through another worktree of the same repository, or, with no worktree of the repository left at all, through the checkout saved in `snapshot-checkouts/<repo>`; refused only when neither exists (#540/#230, #1064/#1063).
- Limitation: an agent can delete worktrees, and the daemon fails a task whose worktree is missing (#226).
- Limitation: a task resumed with another CLI fails with the old CLI's session ID (#216).
- Limitation: a checks question for a task that starts a new run in the same second cannot be answered (#213).
- Limitation: overwriting an answered questions file loses the answer (#211).
- Limitation: every second item's plan bounces (#210).
- Limitation: an item whose work the lead put into another round's PR stays open after that merge; the lead is sent back 3× "no commit of its own" and held for the human; only `agent remove` of the team clears it (#531).
- Limitation: a checks question for the human is taken as answered from any save of its file marked **ANSWERED**, also one an agent's run wrote; nothing checks who wrote it (#532).
- The size of a round and of a published PR leaves out every file `[checks] test_paths` names; the live rules list `"*_tests.rs"` and, since 29.12 (D706), `"**/*_tests/"` (the child modules of a `*_tests.rs`) there (#528). Rules edits reach the commit guard only after a daemon restart: runs read the copy in `run-config/rules/` that the daemon writes at start (D708).
- An allowance for a test file holds while a fix pass only adds lines to it. Taking a line out, renaming, deleting or a binary change, or an added skip, `#[cfg(`, early return or `should_panic`, is asked again (0.169.0).
- Limitation: rejections are counted, never answered with a replacement (#204).
- Limitation: `agent unpause` queues tasks that were waiting before the pause (#201).
- A bare `ANSWERED` is not taken as the marker: the file stays unanswered and the human gets a notification (0.202.0, #196 fixed).
- Limitation: the worktrees of a merged team are kept (#194).
- An agent's bus message to `human` becomes a notification `Message from <agent> (<team>)` with its text (cut to
  2000 characters), sent once, also across a restart; messages from before agent 0.195.0 are not sent (#480).
- A lead that ended DONE is not sent back (and held) for an item a member is still doing; `agent say` to a lead held after its send-backs ends the hold and wakes it (agent 0.223.0, #579).

### Release table (per-item PRs; agent 0.248.0, PR #623)
- `[repos.NAME.release]` (`whatsnew`, `fragment`, `tags`; off when absent — set live since 06.12 15:29): a per-item team's PR must carry its WhatsNew lines in the fragment (`changes/next.md`), checked for form and crate tags against the crates it changed (a branch that changes no versioned crate's code and carries a fragment is told to remove it — agent-core 0.242.0, #673); a PR that edits versions, `Cargo.lock` or the WhatsNew file is refused. Since agent 0.250.0 (PR #629) the daemon writes the release commit itself before the merge gate of an approved per-item PR (versions of the changed crates from the current base, `Cargo.lock`, the WhatsNew entry with the PR number), pushes it, gates and merges that exact commit; on a base advance it restores the fragment and writes a fresh release; conflicts confined to release notes or owned version lines are resolved by the daemon, others go to the holder; a failed release restores its files and asks the human. Release commits are recognised by subject + holder author + owned paths only (follow-up: make it unforgeable).
- **An investigation is not given to an investigator busy in another working team** (agent 0.254.0, #650): an
  investigator that is the coordinator or a member with unfinished work in another working team is not chosen for a
  team's investigation request.
- **The harness hands `By: worker` plan steps to free workers itself** (agent 0.255.0, #651): at most one step per
  task per look, to a free worker of `[tiers] workers`, and the holder is told on the bus.
- **One step, one worker, between harness and member** (agent 0.282.0 · agent-runtime 0.196.0, #704, PR #707): the bus
  refuses (`StepOut`, `step 1.3 is with H85 already`) a request for a step that an unfinished request of the same task
  holds when one of the two is the harness's (`by_harness` in the bus state); the harness then leaves the step to that
  request. Two requests of the member itself for one step are still served.
- **`agent status` shows an approved item's merge gate as the harness's work** (agent 0.256.0, #649): while the harness
  runs the merge gate on the member that holds the item, the round no longer says it waits for the human.
- **A worker step goes back to its holder** (agent 0.257.0, #656): after 30 minutes without a free worker or after two
  failed tries, the harness returns the `By: worker` step to the holder with the reason.
- **The holder cannot commit the files of a step out with a worker** (agent 0.259.0, #657): the commit guard refuses
  the commit and names the step.
- **Role prompts tell holders that the harness gives `By: worker` steps out itself** (#659, prompts only, 07.12): the
  holder marks the step and the daemon delegates it; `docs/plan.md` explains it.
- **`agent run` checks a task file's `Worker steps:` blocks before it starts the team** (agent 0.260.0, #662) and
  names malformed steps with their task-list line numbers.
- **An item's first run starts with its `Worker steps:` written into `.agent/plan.md`** (agent 0.263.0, #665): a plan
  left by an earlier item is replaced; the item's own plan is never overwritten (fix passes, later split parts, returns
  to an earlier item keep it). Plan creation and unread worker blocks are recorded in the history.
- **A run that drops or renames a seeded worker step is sent back to the same agent** (agent 0.264.0, #670) with a
  reminder to keep the step or give it up with a reason; judged at DONE ends only.
- **The seeding notice and the send-back tell the agent to keep seeded step titles word for word** (agent 0.278.0, #695),
  with notes on a line of their own under the step.
- **The send-back for a dropped seeded step also shows the step's seeded title to copy** (agent 0.348.0, #907, PR #919).
- **A lead's fix answer that also answers a known finding needing no answer (an opinion, a dispute, one already settled) is read, not refused** (agent-core 0.298.0, #874, PR #920).
- **A Codex run may write its own plugin cache** (`plugins/cache`, `plugins/.remote-plugin-install-staging`, `plugins/.marketplace-plugin-source-staging` under CODEX_HOME): the CLI-settings check neither reports nor repairs them; `config.toml` and the rest stay protected (agent-runtime 0.250.0, #900, PR #922).
- **A per-item coordinator holding no item is not sent to fix its members' plan steps**; it is told when its own commits
  would reach no PR (agent 0.261.0, #658, #641).
- **An investigator whose reviewer task in another team is idle is free for reviews and second opinions** (agent-core
  0.238.0, #663, #653); only a reviewer task with work (queued, running, paused, asking, review/opinion pending) holds it.
- **A failed merge gate does not send the round back over the release commit** (agent 0.258.0, #655): the checks before
  the review ignore the harness's own release commit.
- **Worktree snapshots are pruned** (agent 0.270.0 · agent-core 0.244.0 · agent-runtime 0.192.0, #678): only the newest `[snapshot] keep` (default 3) snapshots per task stay under `refs/agents/snapshots/`; all of a task's snapshots go when its round merges; `agent status <task>` shows how many it has.
- **An answered questions file sends no "waiting for answers" notice** (agent 0.271.0, #681): questions the human answers while the run still goes are taken when the run ends, with no notification.
- **Daemon outages are not round time** (agent 0.272.0 · agent-core 0.245.0 · agent-runtime 0.193.0, #682): the daemon rewrites `AGENTS_HOME/daemon.alive` every minute; at start the gap since it is recorded in `state.json` `outages` (newest 50), logged as `daemon_outage_recorded`, and left out of `[limits] round_minutes`.
- **A questions file in the wrong format is sent back, not fatal** (agent 0.273.0 · agent-core 0.246.0, #683): the agent gets the parse error and rewrites the file; the human is told only when it keeps failing.
- **A reviewer that ends without a status gets one more run** (agent 0.274.0, #685): when no other investigator is free it is run again in a fresh session instead of stopping the PR for the human.
- #686 (08.12 07:10, agent 0.275.0): the sleeping-team watchdog counts running reviewers and investigators as busy and measures quiet time from the last run of any task of the team (pool workers not seen).
- #687 (08.12 07:51, agent 0.275.0): a fix pass decided by a later approval is given to its holder even if the holder was woken between the two reviews (#684).
- #689 (08.12 09:20, agent 0.276.0): reminders and harness messages reach reviewers and investigators via their task; a refused reminder is logged once (serena_reminder_refused) and dropped (#379).
- 08.12 10:15 PR #690: the agent debug process test waits for a quiet home before its snapshot (#688); gates no longer fail on it.
- `agent status` says why a task is stopped or waiting, e.g. "stopped (by the harness: outside an open round)" (PR #703); the dashboard's Teams now table too (PR #714); tasks stopped before 09.12 02:02 show no reason.
- A sandboxed agent can no longer move another team's branch, the base ref or the harness refs. The harness fetches the base before each run (agent 0.325.0 · agent-core 0.280.0 · agent-runtime 0.229.0, PR #852, item 2.1). The checks before review, the base update and the start of an item take the base from GitHub itself, so a run that moves the local base copy cannot shrink a round's diff; the moved copy is set back and logged (agent 0.327.0 · agent-core 0.283.0 · agent-runtime 0.233.0, PR #857, item 3.1).
- A finding that the human accepted as a known limitation in an answer to a questions file can be answered by the lead with `FINDING n: ACCEPTED — questions-K: why`; it no longer holds the PR (agent 0.326.0 · agent-core 0.281.0 · agent-runtime 0.230.0, PR #856, #842); the human's answer names findings singly (`finding 2`, `#2`) or as a list or range (`findings 2 and 3`, `findings 2, 3`, `findings 2-4`; agent 0.405.0, PR #1054, #1034).

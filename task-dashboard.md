Allow: Cargo.toml
Allow: crates/*/Cargo.toml
Allow: Cargo.lock
Allow: WhatsNew.md
Allow: README.long.md
Allow: README.md
Allow: docs/configuration.md
Allow: config/agents.example.toml
Allow: config/systemd/agent-web.service
Allow: Makefile
Allow: tools/web-e2e/e2e.mjs
Short desc: The agent-web dashboard: live, read-only, for phone and desktop

Implementation task for the Rust `agent-web` (`crates/agent-web/`). Every item is one pull request, written test-first.
Every design decision is made below (the human, 30.11.2026). Where the code makes one impossible as written, ask the
human in your questions file before you write code. This replaces item 9.1 of `rust-agent-plan.md` for the first
version: **read-only, no login check**; the answer form, the controls and the Tailscale login check are a later task.

Why: the human watches the teams from a phone. `agent status --running` is the only view today, and only in a terminal.

Start every item from `origin/main`.

Baseline: every `path:line` below was read on main `d5d1de0ef` (agent 0.183.0 · agent-core 0.175.0 · agent-runtime
0.149.0 · agent-web 0.108.0). If a line moved, find it by the name given; if the code does what is described no
longer, ask before you change anything.

## Today

- `agent-web` is a stub: `crates/agent-web/src/main.rs` (149 lines) answers `--help` and `--version`; `src/lib.rs`
  holds only `VERSION`, which `agent` uses (`crates/agent/src/versions.rs:12`). Its dependencies: `clap`, `thiserror`.
- `[web] listen` (default `127.0.0.1:8787`, loopback only, port not 0) and `allowed_logins` are parsed
  (`docs/configuration.md:490–491`); nothing uses them.
- Approved dependencies (`rust-agent-plan.md:43–45`): `axum` is on the list; `tokio`, `notify`, `serde_json`, `time`,
  `rustix`, `rusqlite`, `reqwest` are in the workspace (`Cargo.toml` `[workspace.dependencies]`). **No other crate**:
  no template engine, no `tower-http`, no `sysinfo`. A crate that seems needed is a question for the human.
- What the pages read, all read-only, from `AGENTS_HOME`:
  - the state: `Store::load` (`crates/agent-runtime/src/store.rs:600`), the file `state.json`, written atomically by
    the daemon;
  - the configuration: `Settings::load(home)` (`crates/agent-runtime/src/settings.rs:90`);
  - the history: `history::Reader::open(path)` (`crates/agent-runtime/src/history/reader.rs:244`), `history.db`. It
    holds the runs' records and the daemon's logs (`DAEMON_LOGS_VERSION`, `history/db.rs:167`). The story of a round
    is rendered by `crates/agent-core/src/story/text.rs`, as `agent log --round` prints it
    (`crates/agent/src/commands/log.rs:147`);
  - a task's questions files: `Store::task_dir(task)/questions-<n>.md` (`store.rs:269`);
  - the bus: the directory `bus/`.
- The view facts that `agent status` computes (shift worked, last activity, readings lines) live in the `agent` binary
  (`crates/agent/src/commands/status.rs`, 1689 lines) and cannot be used from `agent-web`, because `agent` depends on
  `agent-web`. Item 1.1 says what to do about that.

## The design (decided, 30.11.2026)

- **Process:** `agent-web serve` serves; `--help` and `--version` stay, and no arguments still prints the help (the existing test `no_arguments_print_the_help_and_succeed` stays). It finds `AGENTS_HOME` the way
  `agent` does and listens on `[web] listen`. The human reaches it with `tailscale serve --bg 8787`. Every request is
  answered; there is no login check in this task. A systemd user unit `config/systemd/agent-web.service`, like
  `agent-daemon.service`.
- **No daemon socket:** the pages read the files above, read-only. `agent-web` never writes in `AGENTS_HOME` and never
  locks `state.json` or `history.db` (SQLite opened read-only).
- **Pages:** server-rendered HTML from axum handlers. HTML is built in Rust with one small builder of our own that
  escapes every text it is given (`Html::text`, `Html::attr`); a string never goes into a page unescaped. No template
  engine.
- **Live:** htmx 2 and its SSE extension, **vendored** under `crates/agent-web/static/` with their version and licence
  in a `VENDORED.md`, embedded in the binary (`include_bytes!`). No CDN, no build step, no npm. `/events` is a
  server-sent events stream: `state` when `state.json` changes (watched with `notify`), `tick` every 2 s. Each live
  block of a page is a fragment `GET /fragment/<name>?…` that reloads on `sse:state` (lists from the state) or
  `sse:tick` (logs, the host, actions). New data shows within 1–3 s, without a page reload.
- **Layout:** a left menu with an icon and a text for each page. Wide screens (≥ 1024 px): the menu is open and can be
  folded to a rail of icons; the choice is kept in `localStorage`. Narrow screens and phones in either orientation:
  the menu is hidden behind a hamburger button in a top bar, slides over the page, and closes on a link, a tap beside
  it or Escape. The page reflows on rotation (CSS only: grid and media queries, `env(safe-area-inset-*)`). Light and
  dark follow `prefers-color-scheme`. Tables turn into stacked cards below 640 px. Icons: one inline SVG sprite of our
  own drawing or from a set with a permissive licence named in `VENDORED.md`.
- **Menu entries, in this order:** Dashboard `/`, Teams `/teams`, Tasks `/tasks`, Rounds `/rounds`, Models `/models`,
  Questions `/questions` (with a red badge: the number of unanswered questions files, hidden at 0, live), Worktrees
  `/worktrees`, Instances `/instances`, Daemon logs `/demon-logs`, Bus logs `/bus-logs`, Info `/info`. A page not built
  yet answers 404 with the layout and the line `This page comes in a later item`.
- **Sorting, every list:** active first (running, then asking, then waiting, then paused), then the rest; inside each
  group the newest first. Times are shown in the machine's zone as `YYYY-MM-DD HH:MM:SS`, today's as `HH:MM:SS`.
- **Links:** a team ID links to `/team/<id>`, a task ID or a short description to `/task/<id>` (the team's
  coordinator task, or the solo task), a round ID to `/round/<id>`, an agent name to `/model/<name>`, a PR to its
  GitHub URL (`https://github.com/<owner>/<repo>/pull/<n>`, from the repository's configuration) as `PR #<n>`, with
  `(draft)` when it is one. A round with no PR shows `local only`.

## Frontend tests (decided, 30.11.2026)

- **In the gate (Rust):** the handler tests of each item, and from item 1.1 on a **link crawler** test
  (`crates/agent-web/tests/crawl.rs`): it starts the server on a test home, follows every `href` under `/` reachable
  from `/` (and from every page an item adds), and fails on any answer other than 200, on an `id` used twice in one
  page, and on a tag the HTML builder left open. Each item's pages join it by being linked.
- **Outside the gate (end to end):** `make web-e2e` runs `tools/web-e2e/e2e.mjs` with the host's `node` (≥ 22) and
  `chromium`, **no npm package**: the script starts `chromium --headless=new --remote-debugging-port=0` and drives it
  over the DevTools protocol with node's own `WebSocket`. It starts `agent-web` on a temporary `AGENTS_HOME` that it
  fills itself, runs its checks at three viewports — `390x844` (phone portrait, touch), `844x390` (phone landscape,
  touch), `1280x800` (desktop) — and saves one PNG per page and viewport in `build/web-e2e/`. It holds the test lock
  (`tools/test-lock.sh`) and finishes in under 2 minutes. A missing `node` or `chromium` stops it with exit 75 and a
  line naming what is missing. Each check prints one line `ok <name>` or `FAIL <name>: <why>`; any FAIL exits 1.
- **Every dashboard PR** runs `make web-e2e` on its last commit, pastes the `ok`/`FAIL` lines into the PR description
  and names the screenshots' directory; a PR with a FAIL is not handed over. The human's assistant looks at the
  screenshots before the merge.

## Rules for every item

- **Read first:** this file's "Today" and "The design"; the files named in the item.
- **Size:** each item is planned for the lines given, tests not counted (CSS and JS count; the vendored files do not).
  Above 400 lines, ask before coding. Tests are never cut for the size. A round reaches its PR within 2 hours: commit
  RED early, then GREEN.
- **Tests first:** the RED commit holds the new tests and compiling stubs that return a wrong value, never `todo!()`.
  Handlers are tested in-process (axum `Router` with `tower::ServiceExt::oneshot` only if `tower` comes with `axum`
  already; otherwise a real listener on `127.0.0.1:0`) against a temporary `AGENTS_HOME` with a `state.json`, an
  `agents.toml` and a `history.db` written by the test. Assert on the HTML by the `id`s and `data-*` attributes the
  item names, never on whole pages.
- **Existing tests never change.** `crates/agent-web/tests/version.rs` must keep passing.
- **Versions:** raise by `0.1.0` only the crates whose code the PR changes, from `main` when the PR is opened —
  normally `agent-web` alone; `agent-runtime` or `agent-core` too when an item moves code there. When main moved, merge
  `origin/main`; never rebase or force-push. `Cargo.lock` in the same commit. Tags `[agent-core]`, `[agent-runtime]`,
  `[agent-web]`, in this order, only those that apply.
- **Docs:** each page gets its lines in `README.long.md` under a new section "The dashboard" (what it shows, how it
  sorts). Item 1.1 writes the section with the start-up and `tailscale serve`.
- **PR description:** each PR says `Part of the dashboard task (task-dashboard.md, item N.M)`.


1. The server and the layout
Depends on: none
[ ] 1.1 `agent-web` serves the layout with the menu
    Expected result: about 390 lines (measured: ~110 server and routes, ~90 the escaping builder, ~70 the layout and
    the menu, ~40 the icon sprite, ~20 the unit, ~30 `README.long.md`, +50% over 260).
    - **Change:** the server of "The design" with routes `/` (the layout with an empty main area `id="dashboard"`),
      `/static/<file>` (the embedded files, `Cache-Control: max-age=86400` and the crate version in their URL), and the
      404 page. The 11 menu entries with `data-page="<path>"` and the badge element `id="questions-badge"` (empty for
      now). `config/systemd/agent-web.service`.
    - **View facts:** what pages need from the state is computed in `agent-web` itself, from the public types of
      `agent-core`. Do not move code out of `crates/agent/src/commands/status.rs` in this task; where a fact (shift
      worked, last activity) already has a public function in `agent-core` (`agent_core::decide::shift::worked_secs`),
      use it.
    - **Tests** (`crates/agent-web/src/server/tests.rs` and `src/html/tests.rs`):
      - `text_is_escaped`: `Html::text("<a href=\"x\">&'")` gives `&lt;a href=&quot;x&quot;&gt;&amp;&#39;`.
      - `attribute_is_escaped` likewise for `Html::attr`.
      - `the_start_page_has_the_menu_in_order`: `GET /` is 200, `text/html; charset=utf-8`, and has the 11 `data-page`
        values in the order of "The design".
      - `a_page_not_built_yet_is_404_with_the_layout`: `GET /teams` → 404 with the menu and the line.
      - `static_files_are_served_with_their_type`: `htmx.min.js` → `text/javascript`, `app.css` → `text/css`.
      - `a_missing_agents_home_is_an_error_at_start`: the process exits non-zero with a message naming the path.
      - `listen_comes_from_the_configuration`: `[web] listen = "127.0.0.1:<free port>"` → the server answers there.
      - `crates/agent-web/tests/crawl.rs` as "Frontend tests" says; with 1.1 it crawls `/` and the menu (the pages not
        built yet are left out by a list in the test that later items shrink).
    - **Steps a worker can do:** the escaping builder and its tests; the icon sprite; the systemd unit; the README
      section; the crawler.

[ ] 1.2 The menu folds, hides and follows the screen
    Expected result: about 380 lines (measured: ~200 `app.css`, ~50 `app.js`, ~5 layout changes, +50% over 255).
    - **Change:** the CSS and the small script of "Layout" in "The design": the open menu, the rail, the hamburger
      with the sliding menu and its backdrop, Escape and link closing, the kept fold, rotation, safe areas, dark mode,
      tables as cards below 640 px. The script has no dependency and runs without htmx.
    - **Tests:** `the_layout_has_the_hamburger_and_the_backdrop` (`id="menu-toggle"` with `aria-controls="menu"` and
      `aria-expanded="false"`, `id="menu-backdrop"`); `the_viewport_meta_allows_the_safe_areas`
      (`viewport-fit=cover`); `the_css_has_the_breakpoints` (`app.css` contains `@media (min-width: 1024px)` and
      `@media (max-width: 640px)`).
    - **End to end — this item writes `tools/web-e2e/e2e.mjs` and `make web-e2e`** (about 250 more lines, counted
      apart from the item's 380; ask if the sum passes 700), with these checks:
      - `phone-portrait-menu-hidden`, `phone-landscape-menu-hidden`: `#menu` is outside the viewport, `#menu-toggle`
        visible.
      - `phone-hamburger-opens`: a tap on `#menu-toggle` → `#menu` inside the viewport within 500 ms,
        `aria-expanded="true"`; a tap on `#menu-backdrop` closes it; Escape closes it; a tap on a menu link closes it
        and navigates.
      - `desktop-menu-open`, `desktop-menu-folds`: `#menu` visible with its texts; the fold button leaves a rail with
        icons only; the fold survives a reload.
      - `rotate-reflows`: portrait → landscape → portrait without a reload: the menu stays hidden and
        `document.documentElement.scrollWidth <= innerWidth` at each size.
      - `no-horizontal-scroll` on every crawled page at every viewport.
      - `dark-mode`: with `prefers-color-scheme: dark` emulated, the `body` background differs from the light one.
    - **Steps a worker can do:** the CSS of the cards and of dark mode; the DevTools client part of `e2e.mjs`
      (launch, connect, `Emulation.setDeviceMetricsOverride`, `Input.dispatchTouchEvent`, `Page.captureScreenshot`).

[ ] 1.3 Live refresh by server-sent events
    Expected result: about 300 lines (measured: ~120 the `/events` stream and the watch, ~50 the fragment route
    frame, ~30 the connection dot, +50% over 200).
    - **Change:** `/events` of "Live"; one watch of `state.json` shared by every client (`tokio::sync::broadcast`), a
      `tick` every 2 s, a comment line every 15 s to keep proxies open; `GET /fragment/<name>` routing with a 404 for
      an unknown name. A dot in the top bar `id="live"`: green while the stream is open, grey with `reconnecting` when
      it is not (the SSE extension reconnects by itself).
    - **Tests:** `events_stream_has_the_event_stream_type`; `a_change_of_the_state_sends_a_state_event_within_3_s`
      (the test rewrites `state.json` atomically); `ticks_come_every_2_s` (two ticks within 5 s);
      `an_unknown_fragment_is_404`; `two_clients_both_get_the_state_event`.
    - **End to end:** `live-dot-green` (`#live` is green after load); `live-reconnects` (the script stops and starts
      `agent-web`; `#live` turns grey, then green again within 10 s).
    - **Steps a worker can do:** the connection dot; the tests.

2. The dashboard page
Depends on: 1
[ ] 2.1 Current teams
    Expected result: about 375 lines (measured: ~150 the team rows and their sort, ~60 the links, ~40 the fragment,
    +50% over 250).
    - **Change:** the block `id="current-teams"` on `/`, fragment `current-teams`, reloaded on `sse:state`. One row per
      team that is not closed, in the order of "Sorting": `<team link> running at <short desc link>, <item> <step>,
      <PR link or local only>`. `<item>` is the item of the team's open round (`item 1.1`); `<step>` is the current
      step of the plan of the round's holder (`task_plans`, the first step not done), omitted when there is none. A
      team with no open round says `waiting` (or its paused/asking state) instead of the item.
    - **Tests:** a state with three teams — one running a round with a PR, one running a local round, one closed —
      gives two rows, the running one with a PR first; the PR link has the GitHub URL; the local round says `local
      only`; the short description links `/task/<coordinator task>`; a team ID links `/team/<id>`; a paused team comes
      after a running one; the text of a short description with `<` is escaped.
    - **End to end:** `current-teams-live`: the script adds a team to `state.json` (atomic rewrite) and its row
      appears in `#current-teams` within 3 s, without a page load (`performance.getEntriesByType("navigation")` count
      unchanged).
    - **Steps a worker can do:** the sort function and its tests (pure, from the state).

    Every later item adds to `e2e.mjs`: its pages to the crawl and to the screenshots, and one live check where its
    page has a live block.

[ ] 2.2 Current model actions
    Expected result: about 390 lines (measured: ~140 reading the last action of each running run from the history,
    ~90 the rows, ~30 the fragment, +50% over 260).
    - **Change:** the block `id="current-actions"` on `/`, fragment `current-actions`, reloaded on `sse:tick`. One row
      per running run: `<team link>, <round link>, <item>, <agent link>, <role>, <time> <last action>, <result>`. The
      role is the task's kind (`coordinator`, `member`, `solo`, `worker`, `reviewer`, `investigator`). The last action
      and its result are the newest tool call of the run in the history and its outcome, as `agent log --task` names
      them, each cut to 120 characters with `…`. The agent name links `/model/<name>`; the time links
      `/task/<task>#actions`.
    - **Tests:** a history with two runs, one ended: only the running one has a row; its last action is the newest
      record, not the first; a long command is cut to 120 characters; a run with no tool call yet shows `starting`;
      the rows follow "Sorting".
    - **Steps a worker can do:** the history query and its tests.

3. Teams and tasks
Depends on: 1
[ ] 3.1 `/teams` and `/team/<id>`
    Expected result: about 380 lines.
    - **Change:** `/teams`: every team with its state, item counts, open round, members, created time, sorted. `/team/<id>`:
      what `agent status <team> --task` prints — the coordinator, members, workers and reviewers with their state and
      links, every item of the task list with its status and plan, the rounds with their PRs. 404 for an unknown ID.
    - **Tests:** the list order; a team's page lists every member with a link; an unknown ID is 404; a closed team is
      at the bottom.
[ ] 3.2 `/tasks` and `/task/<id>`
    Expected result: about 400 lines.
    - **Change:** `/tasks`: every task of a team that is not closed, with its agent, role, state, last activity. `/task/<id>`:
      the task's facts (agent, account, team, round, worktree, branch, shift, session), its plan, its questions files,
      and `id="actions"`: its run records newest first, as `agent log --task <id> --show prompts` gives them, 100 a
      page with `?before=<seq>` paging, the prompts folded (`<details>`).
    - **Tests:** the order of the actions; paging; a prompt is in a `<details>`; an unknown ID is 404.

4. Rounds
Depends on: 1
[ ] 4.1 `/rounds` and `/round/<id>`
    Expected result: about 300 lines.
    - **Change:** `/rounds`: open rounds first, then the closed ones newest first, 50 a page: item, team, holder,
      start, duration, PR, outcome. `/round/<id>`: the round's story rendered by `agent-core`'s story text as `agent log
      --round` prints it, in a `<pre>`, plus the facts above with links.
    - **Tests:** the story on the page equals what the story renderer gives for the same history; the order of the list;
      unknown ID 404.

5. Models
Depends on: 1
[ ] 5.1 `/models` and `/model/<name>`
    Expected result: about 380 lines.
    - **Change:** `/models`: every configured agent and investigator — running now first — with its CLI, model, tier,
      account, what it does now (link to its task) and its account's limits line. `/model/<name>`: its configuration
      (without `args` and without any `env` value: names only), its account with `max_runs`, `hold_at`, the live
      readings of both windows and any hold or pause; its shifts worked; its current and last 20 tasks with links;
      refusals by its provider.
    - **Tests:** an `env` value of an account never appears in the page; the running agent is first; an unknown name is 404;
      the limits line shows both windows.

6. Questions
Depends on: 1
[ ] 6.1 `/questions` and the badge
    Expected result: about 300 lines.
    - **Change:** `/questions`: every questions file of every task of a team not closed and of the last 7 days of closed
      ones: unanswered first (newest on top), then answered (newest on top); each with its task, team, number, time,
      and the text of its questions rendered as preformatted text in a `<details>` that is open for an unanswered one.
      The menu badge `id="questions-badge"`: the number of unanswered files, a fragment reloaded on `sse:state`.
      An unanswered file is one without the `ANSWERED` marker the daemon reads (use the parser of `agent-core`; ask if
      none is public).
    - **Tests:** order; the badge count with two unanswered and one answered; badge hidden at 0; the text is escaped.

7. Worktrees
Depends on: 1
[ ] 7.1 `/worktrees`
    Expected result: about 350 lines.
    - **Change:** every worktree under `AGENTS_HOME/worktrees/` and in the state: path, task and agent (link), team,
      branch, last commit time, last change time of a file, size on disk, and whether its task is closed. Sizes are
      computed in the background at most every 5 minutes and cached; the page shows the cached size and its age.
      Sorted: worktrees of running tasks first, then by last activity, newest first. A worktree on disk that no task
      names is marked `orphan`.
    - **Tests:** the orphan mark; the size of a known tree; the order; the cache is not recomputed within 5 minutes.

8. Logs
Depends on: 1
[ ] 8.1 `/demon-logs`
    Expected result: about 300 lines.
    - **Change:** the daemon's log records from the history (`DAEMON_LOGS_VERSION`), newest first, 200 a page, with a
      filter by level (`warn` and up, `info` and up, all) and by text; a level shown by its colour; new records come in
      at the top on `sse:tick` when the page shows the newest.
    - **Tests:** order; level filter; text filter; paging.
[ ] 8.2 `/bus-logs`
    Expected result: about 300 lines.
    - **Change:** the bus's messages of the teams not closed (from the bus state in `bus/`, read-only, without its
      lock: copy-read and parse; an unreadable file is shown as an error line, never a failed page) and the agentbus log
      records, newest first, 200 a page, filter by team.
    - **Tests:** order; team filter; an unreadable bus file gives an error line and a 200 page.

9. The host and the system
Depends on: 1
[ ] 9.1 `/instances`
    Expected result: about 300 lines.
    - **Change:** this host: name, uptime, load, CPU use (from two reads of `/proc/stat` 1 s apart, kept by the
      background tick), memory and swap (`/proc/meminfo`), every mounted file system that is not virtual with its size,
      use and free space (`rustix` `statvfs`), the size of `AGENTS_HOME` (cached as in 7.1). Built as a list of hosts with
      one entry, so that more hosts can come later.
    - **Tests:** the parsers of `/proc/stat` and `/proc/meminfo` on fixed texts; virtual file systems are left out.
[ ] 9.2 `/info`
    Expected result: about 350 lines.
    - **Change:** the versions of the four crates of `agent-web`'s build and the daemon's (from the state or the
      history, as `agent status` shows them), the repository's path, its `.git` size, its local branches with their
      last commit, newest first, and its remote branches and open PRs from GitHub (through the GitHub client of
      `agent-runtime`, cached 60 s; GitHub not reachable gives a line, never a failed page).
    - **Tests:** the branch order; a GitHub error gives the line; the cache is used within 60 s.

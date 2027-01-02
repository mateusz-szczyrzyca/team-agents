# team-agents — the full guide

The short introduction is in [README.md](README.md). This guide describes every command, option and behaviour of
the daemon.

Run a crew of headless LLM coding agents on your own Linux machine and let them work on your repositories
in parallel — alone or as teams — while you watch, answer their questions and review their pull requests.

team-agents does not implement an agent loop itself. It orchestrates existing agent CLIs —
**Claude Code**, **Codex CLI**, **Antigravity CLI (`agy`)** and **OpenCode** (for any API provider such as
OpenRouter or DeepInfra) — and adds what they lack when several of them work unattended on one host:

- **Isolation:** every task runs in its own git worktree and branch.
- **One daemon:** `agent daemon` owns the state and every model run; it survives its own restart and resumes what
  was going from the sessions of the CLIs.
- **Communication:** a small MCP server (`agentbus`, Go standard library only) gives all agents a shared message
  bus, resource reservations, a per-repository notebook and checkpoints.
- **Human in the loop:** agents never guess; they write questions to a Markdown file, the task waits, you answer
  with `agent answer <task>` and the agent goes on in the same session.
- **Teams and rounds:** a coordinator and its members deliver the items of a task list one pull request at a time;
  the harness checks each round, runs the repository's gate, asks investigators for independent reviews, takes the
  pull request through its fix passes and, in autopilot, merges it.
- **Plans of steps:** every solo agent, coordinator and member keeps the plan of its task in `.agent/plan.md`; the
  daemon checks the steps it can check and sends back a `DONE` whose plan is not finished.
- **A pool of workers:** cheap agents of `[tiers] workers` take single steps that an agent delegates, in worktrees of
  their own; the daemon checks each result before it brings the commit to the requester's branch.
- **Recovery:** a run that hangs, fails, ends without a status or is cut by a restart goes on in a new session with a
  briefing built from facts, or is handed to another agent; snapshots keep the work of a cut run.
- **Load spread across providers:** agents of different CLIs and tiers work side by side, so the load and the
  token usage are distributed over several providers and accounts.
- **Observability:** `agent status`, a history of every run and step (`agent log`), a diagnostic bundle
  (`agent debug`) and notifications.

The harness is written in Rust (`crates/`). Its first implementation — a Bash script, a rewrite of it in Go, a
terminal panel and a web interface in Go — was removed in 0.25.0; `agentbus` is the one Go program left. There is no
terminal panel now. The new [dashboard](#the-dashboard) starts with a read-only menu; `agent status`,
`agent log -f` and notifications still show the runs.

> **Security warning.** Agents run with their CLIs' permission prompts and sandboxes **disabled**. They can run
> any command as the user they run under, push to your repositories and use every credential that user can read.
> Read the [Security](#security) section before installing.

## Contents

- [How it works](#how-it-works)
- [Security](#security)
- [Supervisors](#supervisors)
- [Security level](#security-level)
- [Requirements](#requirements)
- [Installation](#installation)
- [Configuration](#configuration)
  - [Rules of a project](#rules-of-a-project)
- [Shared devices](#shared-devices)
- [Usage](#usage)
- [The dashboard](#the-dashboard)
- [What the daemon does](#what-the-daemon-does)
  - [Runs and sessions](#runs-and-sessions) · [Agents, workers and busy hand-overs](#agents-workers-and-busy-hand-overs) ·
    [Serena and the reminders](#serena-and-the-reminders) · [The plan of a task](#the-plan-of-a-task) ·
    [When a run goes wrong](#when-a-run-goes-wrong) · [Snapshots, restarts and disk](#snapshots-restarts-and-disk) ·
    [Investigators, tiers and splits](#investigators-tiers-and-splits) · [`agent debug`](#diagnostics-agent-debug) ·
    [History and `agent log`](#history-and-agent-log) · [Answers and controls](#answers-and-controls) ·
    [Removing a team](#removing-a-team) · [`agent status`](#agent-status) · [Questions](#questions) ·
    [Pull requests, reviews and merges](#pull-requests-reviews-and-merges) ·
    [Checks before the review](#checks-before-the-review) · [The gate](#the-gate) ·
    [Compatibility and upgrades](#compatibility-and-upgrades)
- [MCP tools available to agents](#mcp-tools-available-to-agents)
  - [Requests to workers](#requests-to-workers) · [An agent in two teams](#an-agent-in-two-teams)
- [Development and tests](#development-and-tests)
- [License](#license)

## How it works

One daemon per home directory (`AGENTS_HOME`) owns `state.json`, the history (`history.db`) and every run. The
other commands talk to it through a socket in that home. `agent run` creates a task, or a team from a task list
([`docs/task-list.md`](docs/task-list.md)), with a git worktree and a branch for each task. For every run the daemon
builds the prompt from `prompts/`, starts the agent's CLI with an MCP configuration that spawns `agentbus serve`,
records what the CLI does and acts on the `STATUS:` line of the agent's final message: done, questions for the
human, failed, sleeping.

Files in `AGENTS_HOME` include:

- `daemon.alive` — the time the daemon was last seen running, rewritten every minute.
- `run-config/agents.toml` — the copy of `agents.toml` the daemon wrote at its start; the commit guard and the
  other in-run checks read it; do not edit it — edit `agents.toml` and restart the daemon.
- `run-config/rules/<repo>.toml` — the copies of the repository rules files the daemon wrote at its start; the
  in-run checks read them; do not edit them — edit `rules/<repo>.toml` and restart the daemon.
- `run-config/rules/<repo>/<name>` — the copies of the rules texts a repository names in `[repo.prompts]`, written at
  the daemon's start together with the rules file; do not edit them — edit the files under `rules/<repo>/` and restart
  the daemon.
- `verify/<task>/` — the checkouts the step checks and gates of a task run in (see "The gate"): one directory per gate, `verify/<task>/<n>/<task>/`, and one per check, `verify/<task>/check-<pid>-<n>/<task>/`. The daemon removes them when the check has ended, and the task's verify directory together with its build directory when the task is done, stopped or failed; it also removes at its start the checkouts a previous daemon left behind.
- `verify/census/` — the cached test listings of the round check, `verify/census/<commit>.json` (see "The gate"); a cache, kept for later rounds.

With `[limits] lead_shift_minutes` enabled, a team's coordinator task passes between its agents in turns.
The outgoing coordinator takes the incoming agent's member task; each task keeps its worktree, branch and
checkpoint, and both agents continue in new sessions. See lead rotation below for eligibility and timing.

The documents: [`docs/concepts.md`](docs/concepts.md) (what task, item, round, plan, run and the other words mean,
and how they relate), [`docs/architecture.md`](docs/architecture.md) (the layout and the process model),
[`docs/configuration.md`](docs/configuration.md), [`docs/state.md`](docs/state.md) (what is kept and how old states
are read), [`docs/history.md`](docs/history.md), [`docs/log.md`](docs/log.md), [`docs/task-list.md`](docs/task-list.md),
[`docs/plan.md`](docs/plan.md) (the form and verification of a task's plan of steps), [`docs/tdd.md`](docs/tdd.md),
[`docs/daemon-overview.md`](docs/daemon-overview.md) (what the daemon watches and when it acts),
[`docs/checkpoints.md`](docs/checkpoints.md) (how work survives a lost session).
[`WhatsNew.md`](WhatsNew.md) says what each version brought.

## Security

team-agents gives AI models a shell without supervision. Treat the agents' user as untrusted: anything it can
read, the agents can read — and possibly leak, if a prompt injection (instructions hidden in a web page, an issue,
a dependency's README, a file in the repository) convinces an agent to do so. Design the setup so that a
compromised or confused agent can do as little damage as possible.

### Where to run it

- **Linux only.**
- **A dedicated machine or VM** — a small server, a Raspberry Pi, a VPS or a local VM — with nothing else of value
  on it: no personal files, no production credentials, no browser sessions, no password manager.
- **A dedicated, unprivileged user** for the agents, never your own login user. Keep its `AGENTS_HOME` at mode
  `700`.
- **No sudo by default.** Passwordless sudo lets the agents install missing tools on their own, but it also lets
  them run anything as root: give it **at your own risk**, and preferably only on a disposable VM.
- **Nothing irreplaceable on the host.** Back up `agents.toml` and `secrets.toml`; be ready to rebuild the machine
  from scratch.

### Repositories and GitHub

Give the agents **their own GitHub account** ("machine user", allowed by GitHub's terms: one per person). Their
commits, pushes, pull requests and reviews then appear under that account instead of yours, their access can be
revoked in one place, and you can review and approve their PRs (an author cannot approve their own). How to grant
it access depends on who owns the repositories, because fine-grained tokens cannot be used for repositories where
their owner is only a collaborator:

- **Repositories in an organization (recommended).** Create a free organization for the projects, add the agents'
  account as a member with write access to the chosen repositories, and create a **fine-grained token** for that
  account with the organization as resource owner, only those repositories, Contents and Pull requests:
  read/write, Metadata: read, **no Workflows**, and an expiry date.
- **Repositories in your personal account.** Add the agents' account as a collaborator to the chosen repositories
  and create a **classic token** for it with the `repo` scope and **without** the `workflow` scope. A classic token
  is not limited per repository, but the account itself can reach only the repositories you shared with it.
- **No separate account.** A fine-grained token of your own account, limited as above. Commits still carry the
  agent's name ([`docs/configuration.md`](docs/configuration.md)), but pushes, PRs and reviews appear as you.

Put the token into `secrets.toml` ([`docs/configuration.md`](docs/configuration.md#secretstoml)). In every variant:

- **No permission to change workflows** (Workflows / `workflow` scope), so the agents cannot touch
  `.github/workflows/`: a modified workflow runs with your CI secrets.
- For git over SSH use an SSH key of the agents' account, or a **deploy key** per repository — never your
  personal key.
- **Protect the main branch**: require a pull request with your review before merging, block force pushes and
  deletions. The agents open PRs; merging stays with you. Consider CODEOWNERS for sensitive paths.
- Do not give agents repositories with secrets in their history or committed `.env` files; treat everything an
  agent can read as potentially public.

### Other hosts (Ansible, test servers, devices)

- When agents work on infrastructure (for example an Ansible repository tested against a VPS), generate a
  **separate SSH key for them**, used for nothing else, and authorise it **only on test hosts** — never on
  production. Restrict it in `authorized_keys` where you can (`from="<agent host>"`, `restrict`), and remove it when
  the work is done.
- Prefer **disposable test hosts** (VMs or VPS instances you can rebuild from a snapshot) over long-lived servers.
- Devices attached to the host (debug probes, serial ports) can be flashed and reconfigured by the agents: connect
  only development boards, never devices in production use.

### Network

- Keep the agents' host **off the public internet**: no open inbound ports. A mesh VPN such as **Tailscale** (or
  WireGuard) is a good fit — and use its **ACLs** to limit what the agents' host may reach: the test hosts it needs,
  not your NAS, your laptop or the rest of your network (for example a `tag:agents` that can only reach
  `tag:test-hosts`).
- Optionally restrict outbound traffic with an egress firewall (nftables, OpenSnitch) to the providers, GitHub,
  package registries and the test hosts.

### Secrets and providers

- Create **separate API keys and tokens for the agents** in every service — Anthropic, OpenAI, Google, OpenRouter,
  DeepInfra, GitHub, the notification service — never reuse your personal or production keys. Separate keys can be
  revoked without collateral damage and show the agents' usage on their own.
- Set **spending limits and usage alerts** at the pay-per-token providers (OpenRouter lets you set a credit limit
  per key; check what budget or limit settings your other providers offer) so a runaway loop cannot run up a
  large bill.
- Remember that `secrets.toml` and the CLIs' login files are **readable by the agents** — they run as the same user.
  Keep the scopes small and **rotate** the keys regularly, and immediately after anything suspicious.
- The notification command (`notifications.command`) runs as the same user: give it a token that can only send
  notifications.

### The sandbox of an agent (Landlock)

On Linux, the daemon can restrict each agent CLI and every child process it starts with kernel **Landlock** (no root
required; once applied it cannot be lifted). Configure it under `[sandbox]` (`mode`, `extra_writable`,
`extra_readable`) and override it per agent or investigator with `sandbox = "off" | "writes" | "full"`. Directory
resolution tolerates a directory created during the check, makes at most three attempts for that prefix, refuses dangling
symlinks, and names the unresolved place or program in a launch error.

The machine-wide `[security] level` selects the run policy. See [Security level](#security-level) for the
strict Codex split reader profile, its program list and its limits. Existing configurations default to `normal`.

The `[security] check`, `paths` and `document` settings may be overridden in `rules/<repo>.toml`. The `agents`,
`level` and `reader_programs` keys stay machine-wide.

- **Three modes.** `off` (default, no restriction), `writes` (writes only in the run's places, reads unchanged), and
  `full` (writes as in `writes`, and reads/executes only in the run's readable places). Turn it on in steps: enable
  `writes` for all agents first, then enable `full` for one agent at a time.
- **Writable places (`writes` and `full`).** The task's worktree; the task's directory (`tasks/<task>/`); of the
  repository's git common directory only `objects/`, the agent's own branch directories `refs/heads/agents/<agent>/`
  and `logs/refs/heads/agents/<agent>/`, and `worktrees/<name>/` (never `config`, `hooks/`, `info/`, `packed-refs.d/`,
  `refs/` or `logs/` as a whole, or its top level). A sandboxed run cannot move another agent's branch, the base's
  `refs/remotes/origin/*` or the harness's own refs, and it cannot delete a branch (git locks `packed-refs` for every
  deletion). Before each sandboxed start the daemon creates the agent's branch directories and makes an empty directory `.keep` in each, so that git never removes them while a run holds the grant, and fetches the base and the
  checked-out branch into `refs/remotes/`; a failed fetch is logged as a warning and the run starts with the refs of its
  last fetch. The checked-out branch is fetched only when `origin` has it, so a branch that was never pushed logs no failure.
  The daemon moves `packed-refs` into `<common>/packed-refs.d/` behind a relative symlink so that the top
  level stays read-only: `packed-refs.d/` is not writable for a sandboxed run, so a run cannot rewrite packed refs or
  delete a branch, and it can only read them in `full` (`git fsck` reports `badRefFiletype` for that symlink;
  `git config fsck.badRefFiletype ignore` silences it). Git in a sandboxed run gets `maintenance.auto=false` because
  automatic maintenance would write `packed-refs` at that top level (run `git maintenance` or `git gc` outside the
  sandbox if you want it). Also writable: the run's private temporary and socket directory `/tmp/tam/<task>`; private build caches and Serena's home under `tasks/<task>/cache/`; the CLI's session/login directories named by its variables in the account environment (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, or for opencode `XDG_CONFIG_HOME`, `XDG_DATA_HOME` and `XDG_STATE_HOME`), for `agy` its fixed `~/.gemini`, `/dev/null`, `/dev/tty`, and terminal devices; and
  `[sandbox] extra_writable`. A sandboxed run never writes the CLI's default directory (`~/.claude`, `~/.claude.json`, `~/.codex`, `~/.gemini`, `~/.config/opencode`, `~/.local/share/opencode`, `~/.local/state/opencode`, `~/.opencode`), which holds the human's own sessions and settings: an account of a sandboxed `claude`, `codex` or `opencode` agent that does not set its variable makes the agent's task fail before the CLI starts, and the failure names the variable. The one exception is `~/.gemini` for `agy` (`cli = "gemini"`): agy has no variable that moves its state, so its own runs (and no other CLI's) may write `~/.gemini`, all agy accounts of a host share that directory and its login, and `GEMINI_CLI_HOME` is not needed — an account that still sets it loads as before and the sandbox ignores it. `~/.opencode` (the opencode binary) is readable in `full` and never writable. A variable, an extra path or a symbolic link that leads into one of these directories is refused or not granted.
- **Private build caches.** Before each sandboxed start the daemon creates `cache/cargo`, `cache/go`,
  `cache/go/pkg/mod`, `cache/go-build` and `cache/xdg` in the task's directory and sets `CARGO_HOME`, `GOPATH`,
  `GOMODCACHE`, `GOCACHE` and `XDG_CACHE_HOME` to those paths, overriding both account and secret environment values.
  The shared `~/.cargo`, `~/.rustup`, `~/go` and `~/.cache` cannot be made writable through `extra_writable` or CLI
  directory overrides. In `full`, `~/.cargo` and `~/.rustup` stay readable for rustup's proxies and installed
  toolchains. A missing toolchain cannot be installed by a sandboxed run: cargo fails with rustup's error. Install
  it outside the sandbox; `agent debug` reports the channel requested by `rust-toolchain.toml` and whether it is
  installed. Mode `off` keeps its existing environment and shared caches. Gate and plan checks retain their own
  verification caches. Debug bundles omit task build caches so cached dependencies cannot crowd out run logs
  and questions; task removal also handles read-only Go module-cache directories. A writable path that reaches a
  shared cache through an alias makes sandbox setup fail.
- **Temporary files and Serena (item 7.1).** Before each sandboxed start the daemon creates the run's private
  directory `/tmp/tam/<task>` (mode `0700`, refused when another user owns it) and `cache/serena/` in the task's
  directory, and gives the run `TMPDIR`, `TMP` and `TEMP` set to `/tmp/tam/<task>`, `TEST_LOCK_FILE` set to
  `tasks/<task>/tmp/.make.command.lck` and `SERENA_HOME` set to `tasks/<task>/cache/serena/`, overriding account and
  secret values of the same names. A strict Codex split investigation is the exception: its reader rules grant no
  write outside the task folder, so it keeps `TMPDIR`, `TMP` and `TEMP` in `tasks/<task>/tmp` and gets no directory
  under `/tmp/tam`. For every other sandboxed run `/tmp/tam/<task>` is the only place of `/tmp` it is granted: the
  shared `/tmp` and `~/.serena`
  are not writable for a sandboxed run, and in `full` not readable either, so a run cannot read or change another
  task's temporary files or another task's directory under `/tmp/tam`, nor leave text that another Serena reads. The
  directory is short enough for tests that start a daemon inside a run: a daemon home under it plus
  `home/sockets/bus-<task>.sock` fits the 107-byte socket path limit, and a run whose temporary directory plus 64
  bytes would exceed 107 bytes is refused with the path when the run is laid down. `claude` and `opencode` bind
  their sockets under `/tmp` whatever `TMPDIR` says, so the directory is also named in `XDG_RUNTIME_DIR` (claude) and
  `OPENCODE_PTY_SOCKET_DIR` (opencode); `codex` and `agy` need no CLI-specific variable. The test lock in the task's
  `tmp/` lets the tests an agent starts itself open a lock it may write; `agent gate` runs outside the sandbox and
  queues on the machine's `/tmp/.make.command.lck` as before. A new Serena home starts with a copy of
  `~/.serena/serena_config.yml` when that file exists; an existing file is never replaced. The root `/tmp/tam` is the
  daemon's temporary directory plus `tam`, so with a different `TMPDIR` the directory is `$TMPDIR/tam/<task>`. The
  run's private directory `/tmp/tam/<task>` holds the run's temporary files and is not removed with the task yet; its
  contents remain in `/tmp` until they are cleaned separately. `make` targets that take the test lock need its three
  paths granted by name: `[sandbox] extra_writable = ["/tmp/.make.command.lck",
  "/tmp/.make.command.lck.queue", "/tmp/.make.command.lck.progress"]` (a file entry is granted as one file; the queue
  is a directory).
- **CLI settings repair.** Before each sandboxed run, the daemon copies executable CLI settings to
  `records/<task>/runs/<run>/cli-settings/`, outside the writable task directory. Backup files have mode `0600`.
  A retained baseline for each settings root is kept in `records/cli-settings-trusted/` (directories `0700`,
  files `0600`). Short locks serialize baseline capture, checking and repair; runs sharing an account can execute
  concurrently against the same trusted baseline. Before each launch, the daemon checks that baseline again;
  late writes from detached processes are repaired and that launch fails before starting its CLI. These baselines
  survive daemon restarts. The check is a point-in-time comparison: a detached process that survives its run
  retains its sandbox write permissions and can change settings after the check but before the next CLI reads
  them. The daemon does not contain all descendants with a PID namespace or subreaper, so settings repair
  does not prevent that race.
  To authorize intentional settings changes, finish all runs using those roots, remove
  their retained baseline records (each JSON record names its root), and then edit the settings before launching
  another sandboxed run. Do not remove a record while its run is active.
  After the CLI stops, including cancellation or a process failure, changed settings are restored, new settings
  are removed, and the run fails with `cli_settings_changed` and the affected paths in its failure reason.
  Each such failure, including a refused launch after repairing late writes, records an error-level
  `cli_settings_changed` log event with `task`, `run`, `agent` and `files`. The human receives one notification
  naming the agent and the affected settings paths, with the usual failed status, repository, task title,
  event time and team context. It tells the human to check the agent and resume with `agent resume <task>`.
  This replaces the generic settings-failure notice; if a Git boundary refusal replaces that failure, the
  refusal receives its own notice. A run that leaves these settings unchanged produces neither the settings
  event nor its notification.
  Claude protects `settings.json`, `settings.local.json`, `CLAUDE.md`, hooks, commands, agents, plugins and skills;
  `.claude.json` protects only `mcpServers` and `projects.*.mcpServers`, retaining other session metadata.
  These five paths relative to the effective Claude configuration directory are excluded:
  `plugins/synced`, `plugins/store`, `plugins/.last_inuse_sweep`,
  `plugins/plugin-directory-cache-v2.json` and `skills/synced`. Files under these paths are neither compared
  nor repaired, including when neighboring protected files are repaired. The in-use markers of a plugin version,
  `plugins/cache/<marketplace>/<plugin>/<version>/.in_use`, are left to the CLI as well: every Claude session
  writes one there at start and removes it at exit, so runs of one account can overlap. A `.in_use` name at any
  other place stays protected. A run can leave content there;
  `skills/synced` holds skills the CLI loads. This accepted gap allows ordinary Claude synchronization;
  separating synced state from trusted inputs belongs to a later item. Every other plugin and skill path
  remains protected. Existing retained baseline records remain readable without rewriting them.
  Codex protects `config.toml`, `AGENTS.md`, rules, skills, prompts, hooks and plugins. Three trees under
  `plugins` are left to the CLI: `plugins/cache`, `plugins/.remote-plugin-install-staging` and
  `plugins/.marketplace-plugin-source-staging`, where Codex (0.166 and later) syncs OpenAI's curated plugins by
  itself, which would otherwise fail every Codex run. Files there are neither compared nor repaired, so a run can
  leave content there; `config.toml`, which enables a plugin, stays protected. Gemini protects
  `settings.json`, `GEMINI.md`, extensions, commands, hooks, policies, skills and agents. OpenCode protects
  its XDG configuration directory, plus `OPENCODE_CONFIG_DIR` and `OPENCODE_CONFIG` when set. The `node_modules`
  directory in each OpenCode configuration directory is left to the CLI: OpenCode installs its plugin SDK's
  dependencies there, with npm's executable links in `node_modules/.bin`, which would otherwise fail every run.
  Files there are neither compared nor repaired, so a run can leave content there that later OpenCode runs load
  (the same accepted gap as Claude's synced plugins). `package.json` beside it, which names what the CLI installs,
  stays protected.
  Account directory overrides use trimmed, non-empty absolute paths, matching the sandbox. Invalid optional
  OpenCode overrides are ignored. With `CLAUDE_CONFIG_DIR` set to an absolute path, only that directory's
  `.claude.json` is protected; the human's `~/.claude.json` is left alone. Empty Claude MCP server maps
  are equivalent to absent maps, including within project entries.
  Session files outside these roots are retained, and `off` does not
  copy, compare or restore settings. Baseline settings containing symlinks or exceeding 64 MiB, 8192 entries or
  32 directory levels refuse launch. Whole-root oversized or unreadable additions are restored from the original copy.
  Partial plugin and skill repair shares these limits and stops on comparison errors; launches require a clean baseline check.
- **Readable places (`full` only, besides writable places).** System directories (`/usr`, `/bin`, `/sbin`, `/lib*`,
  `/etc`, `/opt`, `/proc`, `/sys`, `/dev`, `/var`, `/snap` where present) and the useful subdirectories of `/run`
  (`/run/systemd`, `/run/resolvconf`, `/run/NetworkManager`, `/run/dbus`, `/run/lock`; `/run` as a whole and
  `/run/secrets` are never granted, and `/run/user` is only left out of the default grants, not forbidden — an
  explicit `[sandbox] extra_readable` adds it); every directory of the run's `PATH`
  and the resolved directories (and parents) of configured binaries (`[binaries]`); other task directories and
  worktrees of the same team (or, for a pool worker, its requester's worktree); the direct entries of the other
  tasks' directories of the same team (or, for a pool worker, of its requester's task directory), listed when the run
  starts, never the `tmp` and `cache` directories of a task, and never a link: an entry that a teammate replaced with a
  link after the listing is skipped, so nothing is granted for it and the run still starts; `[git] signing_key`
  and its `.pub`; the exact entries of `AGENTS_HOME` that in-run commands read (`run-config/`, `agent.sock`,
  `prompts/`) — the configuration they read is the copies the daemon wrote at its start, in `run-config/agents.toml`
  and `run-config/rules/`, so an edit of `agents.toml` or a rules file cannot take them away; and
  `[sandbox] extra_readable`.
- **Never readable (`full`).** `secrets.toml`, `/run/secrets` (the token the container installation mounts as a Podman
  secret), `~/.ssh` (other than `[git] signing_key` and its `.pub`), `~/.gnupg`,
  `~/.config/gh`, the repository's own checkout outside its git directory, and other teams' task directories and
  worktrees.
  `~/.gitconfig` is not readable either, so git in a `full` run gets `GIT_CONFIG_GLOBAL=/dev/null` (git would exit
  128 on an unreadable global configuration); the run's identity, signing and hooks come through its environment as
  in every run. A `GIT_CONFIG_GLOBAL` you set in `secrets.toml` `[agent_env]` is kept — grant its file in
  `[sandbox] extra_readable`. `writes` and `off` keep your `~/.gitconfig`.
  `[github] agent_access` defaults to `"inherit"`, which preserves configured and inherited GitHub credentials and
  the user's `gh` login. With `"read"`, runs and command checks (including checks of worker requests) receive only
  `github_read_token` from `secrets.toml`
  as `GH_TOKEN` and `GITHUB_TOKEN`; this fine-grained token needs read-only Contents, Pull requests, Issues and
  Metadata permissions. `"read"` without this secret is refused when configuration loads. `"none"` removes both
  token variables. Restricted modes clear Git credential helpers, discard `GIT_CONFIG_PARAMETERS`, and give `gh`
  an empty task-local configuration directory before every launch.

  These settings control the supplied HTTPS and `gh` credentials. An SSH remote still uses the user's keys. In
  `off` or `writes`, a run can still read `~/.config/gh/hosts.yml` and, in the container installation,
  `/run/secrets/team-agents-gh-token`; use sandbox `full` to make those paths unreadable.

  In `writes` and `full` a run's `TMPDIR`, `TMP` and `TEMP` name its own private directory `/tmp/tam/<task>`: without
  them SQLite and other programs choose `/var/tmp`, which the sandbox does not let them write. A `TMPDIR`, `TMP` or
  `TEMP` set in an account's or a secret's variables does not win; the run's temporary files stay in its private
  directory.
- **Signals, sockets, and privileges.** Where the kernel supports the Landlock scopes, a sandboxed run cannot signal
  processes outside it nor connect to external abstract UNIX sockets. `DBUS_SESSION_BUS_ADDRESS` is always removed from
  the run's environment. When the kernel lacks pathname UNIX socket restrictions (`unix_paths`), the user's systemd
  remains reachable through `/run/user/<uid>/bus`. Landlock sets `no_new_privs`, so `sudo` and other setuid programs do
  not work inside a sandboxed run.
- **Connect-only socket places.** The internal sandbox rules format accepts an optional `connectable` list of
  absolute socket paths. When `unix_paths` is active, each grants only permission to connect, in both
  `writes` and `full`; it grants no file read, write or execute rights. `writes` keeps pathname socket connections
  unrestricted; adding a connect-only place does not activate `unix_paths` there. Old rules files without the list
  still load. Sandboxed runs connect to their daemon-owned bus socket through this list.
- **A CLI's own fixed state.** The internal sandbox rules format also accepts an optional `cli_state` list: the
  protected CLI directories that the run may write because its CLI cannot move them (only `~/.gemini` for `agy`).
  The daemon writes it only for an `agy` run; old rules files without it still load.
- **Executable file restrictions (version 2).** The internal sandbox rules format version 2 accepts an optional
  `executable` list of absolute regular-file paths. When present (including empty), it grants Execute exactly to
  listed files and nowhere else, including writable paths; missing listed files or directories are refused. When
  absent, it preserves old Execute grants. Dynamic loaders must be listed when needed. The builder switches to
  version 2 when an executable list or a nonempty `writable_no_remove` list is attached.
- **Writes without removal (version 2).** The internal sandbox rules format accepts an optional
  `writable_no_remove` list of absolute paths, empty by default. These places grant reading, creation, writing and
  truncation, without granting Execute, RemoveFile or RemoveDir. In `writes` mode without an `executable` list,
  Execute is unhandled, so a file written there can still run. Execution denial requires `full` mode or an explicit
  `executable` list that excludes the target. Unlink, directory removal and renames requiring removal
  are denied unless another grant supplies the missing right. Grants are additive: keep these places outside
  ordinary writable grants and their descendants when removal must be denied. Contents can still be overwritten
  or truncated. Old version-1 and version-2 documents keep loading, and ordinary `writable` rights are unchanged.
  The builder selects version 2 for a nonempty list and omits an empty list from JSON.
- **Strict Codex split investigations.** With `[security] level = "strict"`, only a Codex split investigation
  receives the independent reader profile. Coordinators, reviewers, conflict and question investigations keep their
  usual rules, as do all runs under `normal`. A split investigation on another CLI keeps its usual rules and logs
  `strict_reader_skipped` once for that run.
  The reader can read its worktree and git storage but cannot write them. Its task folder permits creating, writing
  and truncating files without removing them; Codex's own state keeps its usual rights. Its temporary files stay in
  the task's `tmp` directory (`TMPDIR`, `TMP`, `TEMP`) instead of `/tmp/tam/<task>`, because this profile grants no
  write outside the task folder. Ordinary extra read/write grants do not widen this profile. The bus stays reachable through `sockets/bus-<task>.sock`; no bus write grant is added.
  The execve/execveat allowlist contains `[security] reader_programs`, Codex's own program, `codex-code-mode-host`,
  `codex-exec-server`, `agentbus`, the snapshot helpers `env`, `awk`, `sed`, `wc`, `tr`, and required ELF loaders.
  Names resolve on the run's PATH to canonical regular executable files. A missing name is logged once as
  `reader_program_missing` and omitted; a canonical executable inside a writable place refuses the run's rules.
  History schema 100 admits both warnings while preserving existing rows, round links, search and cursors.
  Older daemons refuse this schema; restore a pre-upgrade history backup before downgrading.
  Program folders, every PATH folder, and the Rust and Go toolchains receive no broad read grant: only listed
  program files are readable there. Shared libraries are readable without execution rights, except required loaders.
  Library discovery uses standard Linux roots and absolute directory lines in `/etc/ld.so.conf` and
  `/etc/ld.so.conf.d/*.conf`; it does not follow arbitrary include layouts or discover private RUNPATH directories.
  **This is a filesystem restriction and an execve/execveat allowlist.** What is unreadable cannot be loaded;
  anything readable, including a file the run writes, can be loaded or interpreted by an allowed program.
  `rust-coreutils` is one multicall file: allowing `ls` allows its other applets through the same inode, each still
  subject to file and execution rights. Codex's code-mode host embeds V8. Truncate denial alone cannot prevent
  overwriting through an open file. These rules restrict filesystem access, not operations the daemon or bus
  performs when asked through its sockets.
- **Never a silent unrestricted fallback.** If the host OS is not Linux, or the kernel lacks the Landlock level needed
  for `writes` (or for `full`), the run does not start: the task fails with a message naming what is missing and how to
  set `sandbox = "off"` for that agent. A missing optional scope does not stop the run; `agent status <task>` and
  `agent debug` show which protections hold (for example `sandbox: full (files, signals, abstract_sockets)`).
- **Recognising and fixing a refused access.** A blocked read or write fails with `Permission denied` on a path outside
  the allowed places. Add the needed path to `[sandbox] extra_writable` or `[sandbox] extra_readable` (an absolute path
  or a path under `~`; the path must exist when the configuration is loaded).
- **Task files in a sandboxed run.** The bus opens a task directory with `openat2(2)` and `RESOLVE_NO_SYMLINKS`, so it
  reads and writes task files in `full` mode even though the sandbox does not allow opening `/`; a symlink anywhere in
  a task path is refused. On a kernel without `openat2(2)` the bus falls back to walking from `/`, which needs `/` to
  be readable; on such a kernel task-file operations still fail in `full` mode, and the bus needs `writes` or `off`
  (or a newer kernel) there.
- **What is not sandboxed and known limits.** Gates and the checks of plans and workers' steps use their own verification sandbox and checkout (see "The gate" and the checks paragraph below it).
  The daemon keeps its records of a task in `AGENTS_HOME/records/<task>/`, outside a run's writable places and, in
  `full`, its readable places: gate results, checks, review reports, context snapshots, worker ledgers, the session
  prompt and the fix-pass findings. A run reads the session prompt and the fix-pass findings through disposable copies
  in its task directory, which the daemon never reads back. A run's PR description (`description.md`,
  `description-<item>.md`) is copied into the records when the run ends, and the daemon takes its text only from that copy. With no copy, publication opens the live file only to report a refusal.
  The review findings are not copied: the checkpoints of a review read them live, to tell that they changed, and no
  decision reads them. Extra places and teammate directories cannot grant access to `records/`. The first upgraded
  start moves existing records there before tasks resume; a protected record wins a collision and the old file is kept
  as `<name>.old` in the task directory. `records_moved` logs each migrated task and its files. Each category has its
  own once-only marker, and the descriptions of the tasks are taken once at that first start, so later starts do not
  import files that a run has written since. A run's description that cannot be read (not UTF-8, larger than 1 MiB, or
  not a file) is refused alone: its copy is dropped, the run goes on, and publication reports the description. Removing
  a task removes its records. Questions files keep their location.
  The daemon hosts each sandboxed run's bus outside Landlock; the run cannot write the bus directory or read it
  in `full`. Workspace scanning remains enabled, so delegation refuses immediately when no worker is free.
  The daemon's git in a task's worktree or a verification checkout follows only the gitdir recorded at creation
  (a missing creation record is refused, never inferred); a changed `.git`, `commondir`, reverse `gitdir` pointer,
  or `config.worktree` logs `git_boundary_refused` and fails the task (and any running gate).
  macOS is not supported yet (non-`off` modes fail to start there).

### Control-socket authorization policy

The authorization policy distinguishes the owner's credential, tokenless human clients, live run credentials and the
supervisors' credentials, which only `supervisor.sock` accepts. The daemon checks every request against it before
dispatch, `Subscribe` included. The owner's token is written to `AGENTS_HOME/control.token` at each start; a run's
token is valid only while its run goes, and a run is served only the gate of its own task. The details, the key
`[control] require_token` and the log event of a refusal are in
[What an agent's run may ask the daemon](#what-an-agents-run-may-ask-the-daemon) and
[Supervisor tokens](#supervisor-tokens). Registered runtime credentials are redacted from history and logs,
including late output after a run ends; `agent debug` also cuts the contents of an existing `control.token` and of
every live run token from collected data.

### What an agent's run may ask the daemon

The daemon writes the owner's token to `AGENTS_HOME/control.token` at each start, with mode `0600`, and removes it at
a clean shutdown. A new token is written at every restart, so a token copied before a restart stops working. The
`agent` command line and the dashboard read that file at each request and send the token with it.

Every run of an agent receives its own token in `AGENT_RUN_TOKEN`, with its task in `AGENT_RUN_TASK`. The token is
valid only while that run goes: after the run ends, or after a restart of the daemon, it is refused. A run is served
the `gate` and the `worker_requests` of its own task; the second is what the commit guard of the run asks for the
files of a step given to a worker. Its lookup runs outside the owner loop as a job: a slow or contended bus cannot
keep stop, status or gate traffic waiting, and queries that arrive while one is out for the same task are answered
from that one. Every other request from a run — `stop`, `say`, `answer`, `remove`, `swap`,
`run`, `status`, the gate of another task — is refused with a message that names the run's task, and the daemon logs
it as `control_refused` with the command, the task and the run. A refused request changes nothing.

The key `[control] require_token` (default `false`) decides what happens to a request of the command line or the
dashboard without a valid owner's token. With `false` such a request is served as before, so older scripts keep
working. With `true` it is refused, which protects the daemon from a process of the same user that does not read the
token file. The protection of a run is complete only when the run cannot read `control.token`: the sandbox in `full`
mode makes it unreadable to a run; without the sandbox a run that reads the file can use the owner's token.

The tokens are never written to the log, the history, the debug bundle or the screen: the daemon redacts them like the
other secrets.

While a run goes, its token is also kept in `AGENTS_HOME/run-tokens/<run>.token`: the directory has mode `0700`, the
file mode `0600`, and the file holds the token alone. The daemon writes it before the run's CLI starts and removes it
once the run's output is clean of the token. A daemon that died during a run leaves that file behind; the next start
replaces the token in the run's `out.jsonl` and `outcome.json` with `[REDACTED]`, even when the CLI printed it bare,
and removes the file. A file that cannot be cleaned stays for the next start, and a warning says why. `agent debug`
cuts every live token from its bundle and does not copy this directory. A run that starts while `agent debug`
collects waits for the collection, as described in [Diagnostics](#diagnostics-agent-debug). In `full` sandbox mode a run cannot read or
write it. Nothing read these files before this version: no older tool depends on them.

When a run ends, the daemon removes its token from the run's raw output (`out.jsonl`) and its outcome (`outcome.json`):
each occurrence is replaced by `[REDACTED]`, and the file is rewritten only when the token occurs in it. A run that
prints its own environment therefore leaves no token in its debug bundle. If a file cannot be cleaned, the daemon logs
it as `history_record_incomplete` and the run still ends.

### Supervisor tokens

The daemon writes a new token for each configured supervisor to `AGENTS_HOME/supervisors/<name>/token` at each
start, like the owner's token: a token stops working when the daemon restarts. A running `agent supervise` reads the
file again before each new connection and every 30 seconds, so it goes on after a restart of the daemon without being
restarted itself. Writing the current configuration
removes the directory of a supervisor that is no longer configured, so a removed supervisor's token does not stay on
disk. The `supervisors` directory and each supervisor's directory in it have mode `0700`, and the token file has mode
`0600`: only the user of the daemon can read a supervisor's token.

Writing tokens replaces each token file atomically, so a supervisor reads either the old token or the new one, never a
half-written file. The directory `AGENTS_HOME/supervisors/<name>/` is what a supervisor container mounts — the token
file is replaced inside it, the directory stays. With no configured supervisor there is no `supervisors` directory at
all.

A supervisor talks to the daemon only through the daemon's supervisor socket, `supervisor.sock`, in its own
directory, `AGENTS_HOME/supervisor-socket/`: the daemon binds the socket when at least one supervisor is configured,
with mode `0700` on the directory and `0600` on the socket, and in the container installation a supervisor container
mounts that directory, as it mounts the token's. When the daemon ends it removes the socket and keeps the directory, so a mounted supervisor reaches the next daemon's socket; a start without supervisors removes the directory. A request on that socket must carry the token of a configured
supervisor; the daemon refuses a supervisor's token sent to `agent.sock`, the owner's token, a run token or no token
sent to `supervisor.sock`, answers the refusal with its reason and logs it as `request_refused` with `listener`
(`control` or `supervisor`), `command`, `reason` and, for a known supervisor on the control socket, `name`. A run of the daemon can never read a supervisor's token or
the supervisor's socket: the sandbox in `full` mode keeps `supervisors/` and `supervisor-socket/` of `AGENTS_HOME`
out of the run's readable places, so a run cannot steal a supervisor's credential.

A supervisor's request is also checked against its `permissions` in `[supervisors.NAME]`, in the daemon before dispatch.
`status`, `show` and `subscribe` are always allowed to a supervisor, `gate`, `restart_check`, `drain_for_restart` and `worker_requests` are never, and every
other command needs the permission of the same name (`answer` needs `answer`, `pause` needs `pause`). The `notify` permission lets a supervisor report to the human with `agent notify "<title>" [text…]`: the daemon files a notification whose body names the sender on its first line (`From: supervisor alpha`, the file's second line — a notification command can mark a supervisor's call by it, as the ntfy example of the installation starts its title with `⭐⭐⭐`) and runs the notification command; a notice outside `agent hostctl notify`'s bounds (a one-line title of at most 120 characters, plain text of at most 8 KiB) is refused without anything filed. Each supervisor is limited to the same 30 notifications an hour as `agent hostctl notify`; the 31st in the hour is refused until the hour has passed. Supervisor notices keep room in the notification queue for the daemon's task notifications, so they cannot make a task notification be dropped. A command the
supervisor's permissions do not grant is refused with the permission it lacks (``this supervisor may not send `pause`:
it needs the `pause` permission``) and logged as `request_refused`. A control the supervisor is allowed to send is
recorded in the history with the supervisor as its decider.

Every request on `supervisor.sock` is audited, refused ones too, as `supervisor_requested` with `command`, `outcome` (`served`, `refused_permission`, `refused_without_a_token`, `refused_human_only`, `refused`) and `name` when a configured supervisor's token carried it, except for a `vote`: a vote's row has no `name`, so that a supervisor reading the complete history cannot link a voter to a proposal that is still open; the credential itself is never logged. A supervisor's container sets `AGENT_SUPERVISOR_DIR`: the client reads `<AGENT_SUPERVISOR_DIR>/token` instead of the owner's `control.token` and
talks to `supervisor.sock` beside `<agents-home>/supervisors/<name>`; a process inside it is the supervisor, not a run.

A supervisor cannot decide what only the human may decide. Its answer to a security question, the question that the
security check of a round asks the human, is refused with a reason that names the question and its task (`question 1
of task task-… is a security question: only the human may decide it`). The refusal happens before the questions file
is written and before the state changes, so the question keeps waiting for the human. The human's own answers are not
changed. For a `[checks:v1]` question, the supervisor also needs `checks = "test_changes"` (the default is `"none"`).
It may then answer `allow` or `refuse` only when every issue in that questions file is a changed test. A protected
path, a removed test, a marker or any other issue keeps the whole question human-only, including a question that mixes
one of those issues with a changed test. A refusal leaves the file and state unchanged.

The daemon checks the issue kinds it recorded when it asked the question, never the descriptions in the questions
file. Questions from an older daemon without that record still need the human. Each accepted supervisor allowance
records its name in `allowed_by`, visible in `agent status`, and sends the human one notice naming all the subjects
allowed by that answer. The daemon prepares the notice before applying the answer; if rendering fails or the full
notice body exceeds the notification limit, the question stays unanswered. The human can still answer it. Without
configured supervisors, checks and human answers behave as before.

### Supervisor wake-up limits

Three keys of `[supervisors.NAME]` set when a supervisor is woken and how many model runs it may make. The command that
uses them is `agent supervise --name NAME --hostctl FILE`.

| Key | Default | Bounds | Meaning |
|---|---|---|---|
| `stall_minutes` | `30` | a whole number of minutes, at least `1` | a round idle this long, with an agent as its owner, wakes the supervisor |
| `runs_per_hour` | `6` | at least `1` | most model runs started in one hour; further wake-ups wait for the next hour |
| `run_minutes` | `20` | a whole number of minutes, at least `1` | a model run that lasts this long is stopped |

A value of `0` is refused when the configuration is read.

`agent supervise --name NAME --hostctl FILE` follows the daemon's events on `supervisor.sock` with the token of `AGENTS_HOME/supervisors/NAME`, and wakes the supervisor on a question, a merged round, a notification file, an open round idle past `stall_minutes` with an owner other than the harness (polled via `status`/`show`), a daemon that has not answered for two minutes, and every hour. A question comes at once on the subscription and a new notification file is found within 5 seconds (a local directory scan); otherwise the runner asks little of the daemon: the room is polled for a turn every 30 seconds (a poll with no answer counts as silence), the status every 5 minutes, and the stall poll runs every 5 minutes. Events that arrive during a run wait for the next one, and at most `runs_per_hour` runs start in an hour; the first time the limit holds the queue back, the human gets one notice through `agent hostctl notify` (the socket of `FILE`). On each wake-up, the configured CLI (`cli`, `model`, `account`) starts through `agent sandbox-exec` in `full` Landlock mode with `AGENT_SUPERVISOR_DIR` set to `AGENTS_HOME/supervisors/NAME`, inside a `work/` directory of the state volume holding symlinks to `skills/` (also under `.claude/skills/` and `.agents/skills/`) and `documents/`, persistent `notes.md` and `decisions.md`, and `wake.md` for that run's events, prompted from `prompts/supervisor/wake.md`. A run that lasts past `run_minutes` is stopped, as are the processes it started. Each run has its own cgroup (with `[limits] run_*` applied when set), and all its descendants are killed when it ends, times out or is cancelled; `--cgroup-base DIR` overrides the base derived from `/proc/self/cgroup` under `/sys/fs/cgroup`, and a base that is not a directory with a `cgroup.controllers` file is refused. If the cgroup base cannot be found or the tree cannot be set up, `agent supervise` refuses to start with an error naming the cause and the container settings needed (a private cgroup namespace with a writable `/sys/fs/cgroup`). Outside `AGENTS_HOME` the prompts and skills directories, each configured repository clone and the `hostctl.toml` of `--hostctl` (the file alone, so `agent hostctl --config FILE` works in the run) are readable; within it only the listed read-only entries and the supervisor's token directory are granted.
Each configured repository's clone and its `skills/` directory are looked up at `<parent of AGENTS_HOME>/projects/<repository name>`.

`wake.md` also lists the human's documents without copying them: every `*.md` file of `AGENTS_HOME/supervision/documents/` with `goals.md` first, the files named by `[supervisors.NAME] documents`, and the files a repository names in `[repo] supervisor_documents`, read from its clone. Each line has the path, the first heading found in the first 4 MiB (or `(no heading)`), the size and a `changed` mark when the content hash of its first 256 KiB and its size differs from the last run; hashes are kept in the state volume as `document-hashes.json` and saved only after the run completes successfully, so a run whose preparation, launch or execution fails keeps the `changed` marks for the next run. A document is read only from its own directory and must be a regular file: a missing, unreadable or non-regular document (a directory or a symbolic link) is named as such in `wake.md` and logged once, not fatal; a file over 256 KiB is listed with a warning. Team runs cannot read or write `AGENTS_HOME/supervision/`.

The container that runs a supervisor is `config/quadlet/team-agents-supervisor.container` (with
`team-agents-supervisor.volume`): copy it once per supervisor, as described in its header.

### GitHub tokens

The daemon pushes and writes on GitHub with `github_token` from `secrets.toml`. HTTPS GitHub operations use the same
token when it is set, so neither the user's `gh` login nor the container's Podman secret is needed for them. The account
this token belongs to is your choice — see [Repositories and GitHub](#repositories-and-github).

For a fine-grained `github_token`, grant these repository permissions:

- **Contents: read and write** — fetch/push and
  [merge pull requests](https://docs.github.com/en/rest/pulls/pulls#merge-a-pull-request).
- **Pull requests: read and write** — list, create, update and mark pull requests ready; post
  [reviews](https://docs.github.com/en/rest/pulls/reviews#create-a-review-for-a-pull-request) and create/edit
  [pull-request comments](https://docs.github.com/en/rest/issues/comments#create-an-issue-comment).
- **Metadata: read-only**.

The comment endpoints accept Pull requests permission, so the daemon does not also need Issues write permission.

The daemon's API permission audit follows. REST paths below are relative to `/repos/{owner}/{repo}/`;
GraphQL uses `/graphql`. Source locations are in `crates/agent-runtime/src/github.rs`.
The links name GitHub's endpoint documentation and its fine-grained token permission.

| Source call site | Endpoint | Repository permission | GitHub documentation |
| --- | --- | --- | --- |
| `github.rs:1102` | `POST pulls` | Pull requests: write | [Endpoint permissions](https://docs.github.com/en/rest/pulls/pulls#create-a-pull-request) |
| `github.rs:1140` | `PATCH pulls/{number}` | Pull requests: write | [Endpoint permissions](https://docs.github.com/en/rest/pulls/pulls#update-a-pull-request) |
| `github.rs:1169` | `POST graphql: markPullRequestReadyForReview` | Pull requests: write (inferred; see below) | [Mutation](https://docs.github.com/en/graphql/reference/pulls#markpullrequestreadyforreview) |
| `github.rs:1214` | `PUT pulls/{number}/merge` | Contents: write | [Endpoint permissions](https://docs.github.com/en/rest/pulls/pulls#merge-a-pull-request) |
| `github.rs:1240` | `GET pulls?state=open&head=…` | Pull requests: read | [Endpoint permissions](https://docs.github.com/en/rest/pulls/pulls#list-pull-requests) |
| `github.rs:1260` | `GET pulls (paginated)` | Pull requests: read | [Endpoint permissions](https://docs.github.com/en/rest/pulls/pulls#list-pull-requests) |
| `github.rs:1271` | `GET branches (paginated)` | Contents: read | [Endpoint permissions](https://docs.github.com/en/rest/branches/branches#list-branches) |
| `github.rs:1322` | `POST pulls/{number}/reviews` | Pull requests: write | [Endpoint permissions](https://docs.github.com/en/rest/pulls/reviews#create-a-review-for-a-pull-request) |
| `github.rs:1342` | `POST issues/{number}/comments` | Pull requests: write, or Issues: write | [Endpoint permissions](https://docs.github.com/en/rest/issues/comments#create-an-issue-comment) |
| `github.rs:1362` | `PATCH issues/comments/{id}` | Pull requests: write, or Issues: write | [Endpoint permissions](https://docs.github.com/en/rest/issues/comments#update-an-issue-comment) |
| `github.rs:1380` | `GET issues/{number}/comments (paginated)` | Pull requests: read, or Issues: read | [Endpoint permissions](https://docs.github.com/en/rest/issues/comments#list-issue-comments) |
| `github.rs:1392` | `GET pulls/{number}/reviews (paginated)` | Pull requests: read | [Endpoint permissions](https://docs.github.com/en/rest/pulls/reviews#list-reviews-for-a-pull-request) |
| `github.rs:1407` | `GET pulls/{number}` | Pull requests: read | [Endpoint permissions](https://docs.github.com/en/rest/pulls/pulls#get-a-pull-request) |

Pagination sends the same GET endpoint from `github.rs:1430`. The readiness mutation is defined at
`github.rs:1708-1709`. Its GraphQL reference describes the mutation but gives no per-mutation fine-grained
permission table. **Pull requests: write is an inference** for that mutation, supported by the
[stage-change authorization](https://docs.github.com/en/pull-requests/how-tos/create-pull-requests/changing-the-stage-of-a-pull-request)
(author or repository write access) and the documented REST pull-request write permissions above; it was not
verified with a live token. GitHub's [GraphQL authentication guide](https://docs.github.com/en/graphql/guides/forming-calls-with-graphql#authenticating-with-graphql)
says a missing permission is reported by the API. Metadata read-only is the token's baseline repository access,
not an additional API call in this client. Git fetch and push also use Contents read and write, respectively.

`github_read_token` is a fine-grained token with read-only `Contents`, `Pull requests`, `Issues` and `Metadata`.

When `github_token` is configured, every daemon network Git process receives it as `AGENT_GIT_TOKEN`, including
commands using SSH, a local path or another host. Only the credential helper is scoped to HTTPS `github.com`.
Git child processes inherit the variable too, including hooks, SSH and other credential helpers. Keep those
programs trusted; the host-scoped helper does not isolate the process environment.

The agents' runs get what `[github] agent_access` says. An `ssh` remote uses the user's keys. A run can still read
the user's `gh` login file (`~/.config/gh/hosts.yml`) and, in the container installation, the Podman secret
`/run/secrets/team-agents-gh-token`, unless the sandbox runs in `full` mode.

### Security testing

Be careful with tasks such as "find vulnerabilities", "test the security of X" or penetration tests. An agent
looking for weaknesses may find them **on the machine it runs on** — a readable credential, a misconfigured
service, a local privilege escalation — and use them, because that is what the task asked for. Run such tasks only
against isolated, disposable targets, state the scope explicitly in the task ("only host X, nothing else"), and
never on the orchestrator's host or a network with anything you care about.

### Code, dependencies and review

- Agents install packages (pip, npm, cargo, go) — **malicious or typo-squatted packages** are a real risk. Use lock
  files, review dependency changes in the PRs, and prefer well-known packages.
- **Review every PR** before merging, especially changes to build scripts, CI configuration, install scripts and
  anything that runs with privileges. The reviews of the investigators are an addition to yours, not a replacement.
- Be wary of tasks that feed agents **untrusted input** (issues written by strangers, scraped web pages) while they
  hold write access: that is the classic prompt-injection path.

### The commit hook of the runs

Every run of an agent gets the harness's hooks directory **through its environment**: the `git` the CLI starts has
`core.hooksPath` set in `GIT_CONFIG_KEY_n`/`GIT_CONFIG_VALUE_n`, for that run only. **Nothing is written into the
repository** — not its `.git/hooks`, not its configuration — and your own checkout is not touched. The directory holds a
`commit-msg` hook that runs `agent guard-commit` (see [Checks before the review](#checks-before-the-review)) and then the
repository's own `commit-msg`, and links the repository's other hooks (its `hooks` directory, or the directory of its own
`core.hooksPath`), so a hook of the repository still runs in an agent's run, and one that fails still fails the commit. An
agent that wants to skip the hook can use `git commit --no-verify`; the checks before the review find the commit then.
To turn the early refusal off for a repository, set `commit_guard = false` under its `[repos.NAME.checks]` table (on by
default; the checks before a review stay as they are): `docs/configuration.md` has the table. The hooks directory acts for the
repository it was made for only: a commit that the agent makes in another repository during a run runs that repository's own
hooks, and the hooks path of an outer run (a `cargo test` started by an agent) is not taken for a repository's own.

### Monitoring and response

- Ship the daemon's log ([`docs/log.md`](docs/log.md)) somewhere you look at, and alert on warnings and errors.
  `agent log` shows what a round, a team or a task did, with every prompt and step
  ([History and `agent log`](#history-and-agent-log)); `agent debug` bundles what you need to diagnose a team.
- Set spending limits at the providers and watch the usage `agent log` records for each run (context, output, cost).
- Logs and the files of a task can contain secrets printed by commands: restrict who can read them.
- `agent stop <team>` stops a team; stopping the daemon (`systemctl --user stop agent-daemon`) ends every run at
  once, and nothing starts until it runs again.
- After an incident: stop everything, revoke the agents' keys and tokens (GitHub, providers, SSH), check the
  transcripts and the git history of the affected repositories, and rebuild the host if in doubt.


## Supervisors

A supervisor is a strong model that acts for the human outside the daemon: it watches the teams, answers their
questions, allows what the agents may not decide themselves and reports to the human. It is not an agent, an
investigator or a task: it takes no task-list items, leads no team, and its model runs are started by
`agent supervise --name NAME`, not by the daemon. It talks to the daemon only through
`AGENTS_HOME/supervisor-socket/supervisor.sock` with the token in `AGENTS_HOME/supervisors/NAME/token`, and may send
only the commands its `permissions` grant; what only the human may decide (a security question) stays with the human.
`[supervisors.NAME]` in `agents.toml` configures it with the keys of an investigator (`cli`, `model`, `account`,
`args`, `max_context`, `context`, `output`, `capabilities`), `permissions` (the daemon command names plus `revive`),
`checks`, `stall_minutes`, `runs_per_hour`, `run_minutes` and `documents`; see
[the configuration reference](docs/configuration.md#supervisorsname). A supervisor requires
`[control] require_token = true` and `[sandbox] mode = "full"`.
The declaration order of `[supervisors.NAME]` tables is retained, including when repository rules are applied. A human say opens a turn and its supervisors answer one after another in that order; under `agreement = "lead"` the current lead answers first and the others follow in table order. A say addressed with `--to-supervisor NAME` opens the turn for that supervisor alone.

### Several supervisors

With two or more configured supervisors, a changing request of one of them does not run at once: a
permitted one on `supervisor.sock` is stored as a proposal, `P-N`, and the answer is
`proposed P-N, waits for agreement`, with the proposer supplying the initial yes vote. Reads and room
messages remain immediate, as do the changing requests of a single supervisor; notifications to the
human remain immediate, because agreement must not delay a supervisor calling the human. Every other
configured supervisor is woken with the proposal's ID and the command it holds, without its arguments,
votes or reasons; the proposer is not woken for its own proposal. Proposals survive daemon restarts,
and `agent proposals` shows the saved ones with the votes still missing.

The agreement is configured in the shared `[supervision]` table, beside the room's keys: `agreement`
selects the rule (`"lead"`, the default, `"consensus_or_human"` or `"majority"`), `objection_minutes`
(1–240, default `15`) is the window the other supervisors have to vote, and `lead_hours` (1–168,
default `24`) how often the lead role passes to the next supervisor in the declaration order of the
`[supervisors.NAME]` tables, under `agreement = "lead"` only; the first table leads first. That
declaration order is the table order: it names who leads, who answers a turn next, and what a majority
counts over.

The votes are blind. `agent vote P-N yes|no --reason "..."` records a vote, and until the outcome a
supervisor sees only its own vote and reason; the owner sees all votes, and a resolved proposal shows
every vote to everyone. Each supervisor can vote once on a proposal, and never on its own; a vote on an
unknown or a resolved proposal is refused, and a reason is limited to 16 KiB.

Under `agreement = "lead"`, the lead's own proposal runs when the window closes without a no vote;
with one, the close sends it to the human instead. Another supervisor's proposal runs as soon as the
lead votes yes. Under `consensus_or_human` a proposal runs when every other supervisor has voted yes;
under `majority`, when more than half of all supervisors, the proposer included, have voted yes. A
proposal the supervisors cannot agree on — the window closing without the votes its rule needs — is
not run: it is sent to the human, who decides with a vote. At the close the owner applies the rule
again, and a proposal that is still unresolved notifies the human once, with the proposal, every
vote and reason, and the command to decide. A notice with so many votes that they do not fit its body lists the
first ones and ends with a line giving the number of the votes not listed: `agent proposals` shows every vote. A notice that cannot be written is not counted against the judgement, so the next unresolved proposal is tried, and the notice is sent at a later judgement. At most one notice whose command ran is sent per judgement, and its delivery, notification command included, has a budget of five seconds:
a command that hangs is stopped at five seconds, with its processes, and holds the owner for no longer. A notice whose command was stopped
still has its file, so it counts as sent: it is not written again, and the handoff is recorded. The next notice waits about a minute (twelve judgements at the five-second tick) after such a stop, so a hanging command costs the owner one budget a minute and the other proposals' notices go out later. The same pause follows a notification command that succeeds only after more than half the budget (2.5 seconds), so a backlog of slow commands cannot hold the owner's loop at every tick either. The pause holds back the notices only: an agreed proposal still runs and a dropped one is still dropped at its deadline in every judgement. At its deadline the settlement records every vote with its reason in the room, after the outcome line.
Once it is sent, its announcement is saved, so a restart of the daemon does not send it again. The handoff is
also a room entry that names no vote. A supervisor's vote after the handoff is recorded and runs nothing: only
the human decides it. A proposal whose proposer or lead is no longer a configured supervisor is dropped at its
deadline or at its next vote; one whose proposer's permission or target is gone is dropped when it would run.

An agreed proposal runs at its deadline too: the owner runs the stored request as its proposer's request, with the
proposer's permission and the target checked again at that moment. A proposal whose permission or target is gone then
is dropped and logged, never run late. The settlement is saved before the command runs, so a restart of the daemon
does not run the proposal a second time.

The state file gains the optional `supervision.escalations` list when the human is handed a proposal. The list only
grows: it stays in `state.json` after the human decides the proposal. An older daemon refuses a state that has it,
because it does not know the field, so a downgrade needs the `escalations` key removed from `state.json` by hand first,
as with the other state fields that an older daemon does not know.

The human votes with the same `agent vote` command through the owner socket, and a human vote decides
at once under every rule: `yes` runs the proposal as its proposer asked, with the proposer's
permission and the target checked again — a yes that fails that check drops the proposal instead — and
`no` drops it without running it. The human's decision is recorded in the room and remains visible
after a daemon restart.

The steps of a proposal are kept in the history and logged: `proposal_opened` when it is saved, `proposal_voted` for each
recorded vote (while the proposal is open, a supervisor's vote carries no voter and no side, so the history does not reveal the blind votes; the human's vote and the vote that settles the proposal carry both), and `proposal_resolved` with `outcome` `run`, `rejected` or `dropped` when it is settled (`dropped`: its
target or the proposer's permission was gone when it was to run). The history keeps them from schema 105 on, and an
older daemon cannot read that history. See [the daemon log](docs/log.md).

### The supervisors' room

The supervision room is a shared space where the human and supervisors exchange messages.
The shared `[supervision]` limits are `turn_minutes` (default 10, 1–60), `posts_per_hour` (default 6, 1–60)
and `room_keep` (default 200, 20–2000). The human adds a message with `agent say --to-supervisor [NAME] "text"`;
a present `NAME` is validated against the configured supervisors and recorded on the entry as
`to: supervisor:<name>`, an absent one means everyone. The supervisor adds one with `agent room post
"text" [--reply-to M-n] [--request <id>]`, and both read the recent entries with `agent room [--since M-n] [--follow]`,
which pages after `--since` and polls with `--follow`. Messages during an open turn join it. The current
supervisor's room event waits behind its running work and shares its `runs_per_hour` budget.
Its `wake.md` includes the initiating message, all entries through the snapshot and up to 50 preceding
entries from history, even with `room_keep = 20` — only those of the last 24 hours: older entries stay in the room
and on the page but are not given to the supervisor. Missing retained context or a supervisor no longer
configured skips that part with a daemon `turn` entry.

Every room post carries a request id: a fresh one per call, or the one given with `--request <id>` (1–64
characters of `A-Z`, `a-z`, `0-9` and `-`). The daemon keeps, per author, the request ids and entry ids of
its last 64 posts in memory. A post whose author and id were already seen answers with the existing entry
id and writes no second entry, so repeating a post with the same `--request <id>` after a lost answer cannot
write it twice; a post without an id, as from older clients, writes every time. When `agent room post`
receives no answer within its deadline the daemon may still write it: the command prints `Not confirmed yet:
the daemon is busy and may still write it. Check the room before you send it again; sending it again cannot
write it twice. (<id>)` and exits `75` (`EX_TEMPFAIL`) instead of `1`. The dashboard's write form behaves the
same way with a hidden request id: after a post whose deadline passed it returns with the same text and id
above that sentence, while a confirmed post gets a new id.

Agreement handling is configured globally in `[supervision]`: `agreement` selects the decision-making
mode (`lead` for the lead supervisor's decision (default), `consensus_or_human` for consensus or human decision,
or `majority` for majority vote); `objection_minutes` sets the voting window for other supervisors (default 15 minutes,
bounds 1–240); `lead_hours` sets the interval before the lead role passes to the next supervisor in table order
under `agreement = "lead"` (default 24 hours, bounds 1–168). The rotation counts from the daemon's start, so a
restart of the daemon makes the first supervisor in table order the lead again.
With two or more configured supervisors, a permitted changing request on `supervisor.sock` is stored instead of
executed. The reply is `proposed P-N, waits for agreement`, and the proposer supplies the initial yes vote.
Opening a proposal writes a room `action` entry, `proposal P-1 opened by alpha: stop`, that names the proposal, its
proposer and the command; it shows no vote. A human decision — the `yes` that runs the command, the `no` that rejects
it, or a `yes` whose permission or target has gone in the meantime — adds the outcome to the room with the human's
vote and reason on the outcome entry, followed by every supervisor's vote and reason in the order they were cast; a
decision whose room preflight fails (exhausted room identifiers or an identity colliding with a credential) is
refused before it resolves, while a room write failure after the vote is saved is logged and the decision still
completes. Supervisor votes on an open proposal write no entry of their own.
Reads and room messages remain immediate, as do changes from a single supervisor.
Notifications to the human remain immediate with several supervisors: agreement must not delay a supervisor calling
the human. They retain room action entries and per-supervisor hourly limits. Missing targets and answers to questions
that are no longer open are refused immediately, with the usual action entry and no proposal.
Proposals survive daemon restarts; their format is described in [`docs/state.md`](docs/state.md#supervision-room).
The daemon allows at most 128 retained proposals and 1 MiB of encoded proposal data.
A request that would exceed either limit is refused without changing saved proposals or waking other supervisors.
Older saved backlogs remain readable; further growth is refused while they exceed these limits.
The `agent proposals` command shows saved proposals and missing-vote counts. A supervisor sees only its own vote
and reason until the outcome; the owner sees all votes. Resolved proposals show every vote to everyone.
Use `agent vote P-N yes|no --reason "..."` to vote. Reasons are bounded to 16 KiB. Each supervisor can vote once,
and cannot vote on its own proposal. Votes on unknown or resolved proposals are refused.
A human vote through the owner socket resolves immediately: `yes` executes as the proposer, with permission and
target checked again; `no` drops the proposal without running it. A supervisor's vote runs the proposal only when it
completes the agreement under the rule; any other supervisor vote is saved and the proposal stays open. A proposal
that can no longer run is dropped and the room says so. Human decisions remain visible after a daemon restart.

Every other subscribed supervisor receives a proposal wake containing its ID and command name. The event carries
no command arguments, votes or reasons, and the proposer receives no wake for its own proposal.
While a supervisor is busy or rate limited, it keeps at most sixteen individual proposal wakes. Additional IDs
coalesce into one inclusive range so a later run can recover the backlog from saved proposals. The wake names
the range and warns that it may include the supervisor's own or already settled proposals; it carries no votes.

The `turn_minutes` deadline starts at the carrying run's actual launch. The current supervisor's
`agent room post "text"` or `agent room pass "reason"` advances a running part to the next supervisor;
posts before launch leave the queued part open. Pass and timeout add daemon `turn` entries.
Queued and running turns survive daemon restarts; failed spawns stay queued. Newly launched parts require
both the supervisor's identity and the carrying run's credential, delivered as `AGENT_ROOM_TURN` only to
that model run. Only the acknowledgement that changes queued to running discloses the credential;
repeated acknowledgements disclose nothing and retain the original deadline. A lost first reply leaves
the part open until that deadline. A running legacy part without a credential still completes by
supervisor name. Missing or wrong credentials leave the part open; such posts count against `posts_per_hour`.
Posts outside the supervisor's part wake nobody and count against `posts_per_hour`, whose in-memory
budget resets on daemon restart. Entry text is limited to 16 KiB. The room keeps at most `room_keep`
entries, oldest first, and masks every `secrets.toml` value, `control.token` and
supervisor and carrying credentials as `***` before text reaches state, history or readers. Issued and
recovered carrying credentials are registered before use; when their authority ends they join the
registry's bounded set of expired credentials. The exact state and history
compatibility guarantees are in [`docs/state.md`](docs/state.md#supervision-room).

Authenticated changes sent on `supervisor.sock` add daemon `action` entries to the room: the
supervisor's name, command, target and final outcome, including permission and operation refusals.
Before applying an authorized change, the daemon checks that the next room ID, daemon author
and masking marker can be retained without exposing a known secret. A collision refuses the change
before it runs. The final entry uses the same secret masking and `room_keep` limit and is retained
before the response is sent. If retention fails later, the daemon logs `history_record_incomplete`
and returns the command's actual result; commands and room history are not one atomic transaction.
A permission refusal keeps its original refusal even if its action cannot be retained. Long summaries
are masked before being shortened; they end with `[truncated]`. Actions leave an open room turn unchanged. `status`, `show`, `subscribe`, `history`, `restart-check` and `room`
requests add no action entry, and an invalid or missing supervisor token earns no attribution.

For a supervisor-authenticated hostctl call, the host helper requests a daemon `action` entry for
any of `status`, `notify`, `restart` and `rebuild`, with the validated supervisor name, verb, mode,
actual outcome and bounded detail. The host service establishes identity by verifying the supervisor's
credential, never from supplied `from` text. It submits the result through an owner-only daemon audit
request and rereads the owner's token after a restart.
A supervisor's status requests are written to the room only when their outcome changes. Supervisor, run and anonymous
credentials cannot submit this audit request. If room recording fails, the host helper logs the audit failure and
preserves the host operation's actual result. See [the hostctl protocol](docs/hostctl-protocol.md)
for the wire format and compatibility rules.

The supervision room is also on the dashboard: the Supervisors page (`/supervisor`) shows the room the
human and the supervisors share, as the CLI's `agent room` does — the same entries, oldest first. The
room list keeps itself current on state changes (`sse:state`, not the 2 s tick): `#supervisor-room`
carries the newest entry's ID in `data-newest` and each entry carries `data-id`, and `app.js` requests
`/fragment/supervisor-room?after=<newest>&questions=<sig>` to append only newer entries into `.room`
(`204 No Content` when nothing changed), leaving existing entries and opened `<details>` untouched.
When `after` is missing, cannot be parsed, or was dropped by `room_keep`, or when `.room`'s
`data-questions` signature changes (a question opened or answered), the fragment resyncs the whole
room block; the open turn (`#supervisor-turn-box`) reloads independently on `sse:state` via
`/fragment/supervisor-turn`. When its data cannot be read, the fragment answers 503 so the outage
wording stays until the data is right; without JavaScript, the page still works as before.

The page offers the write form when supervisors are configured: the message field, under a line that
names its recipients (`To: all supervisors (pilot)`). A post always goes to every configured supervisor —
one when one is configured, all of them when there are more; there is no choice of a single one
(`agent room post <name> "…"` still addresses one supervisor from the CLI). Entries are rendered as the
room's Markdown subset: paragraphs and line breaks, `- `, `* ` and `1. ` lists, `**bold**`, `` `code` ``,
fenced code, `#`–`###` headings and `http(s)` links; anything else stays plain text. Submitting is a `POST /supervisor/say`
that the answer form's guard wraps: only the logins of `[web] allowed_logins` can write, and the request
must carry the dashboard's own `Origin`: a request with a foreign `Origin` is refused, so a page from
somewhere else on the host cannot write through a signed-in browser.
The body is limited to 16 KiB, the room's text bound. The dashboard sends the message to the daemon with
the owner's `control.token` and the signed-in Tailscale login, which the entry records as its author
(`human (<login>)`); a refused post writes no entry, and the form asks again with the daemon's reason.
The form is an `hx-post` that swaps itself with the answer, and its draft is retained across the room's
live reloads.

When a supervisor's `message` entry ends with a `Choose one:` (or `**Choose one:**`) line followed only by
2 to 5 lines `a) …` to `e) …` in order (each 1–200 characters, optional leading `- `), the Supervisor page
renders a small radio-button form under that entry with an optional one-line note and `Send` (every option
label is escaped as plain text, and the form works with or without JavaScript). Submitting posts to
`/supervisor/say` addressed to that supervisor (`to`) with `reply_to` set to the entry's ID, a fresh
request ID, and the text `<letter>) <choice>` (plus `\n\n<note>` when a note is given). `RoomRequest::Say`
accepts an optional `reply_to` field (backward compatible: omitted in older clients and skipped when absent);
the daemon refuses an unknown `reply_to` ID and keeps a valid one on the entry. Once a human reply exists
for that entry, the page replaces the choice buttons with `You chose <first line>`.

A supervisor container never uses `Network=host`: the dashboard listens on the loopback of the host, and
a process on the host's network could send the `Tailscale-User-Login` header to it itself. `tailscale
serve` sets that header from the tailnet's own sign-in, so an own network namespace (the unit's
`Network=slirp4netns`) keeps a supervisor container, like every team container, from writing as the human.

**Container and mounts.** One container per supervisor runs `agent supervise --name NAME --hostctl FILE` from the same
image as the daemon (`config/quadlet/team-agents-supervisor.container` with `team-agents-supervisor.volume`; copy them
once per supervisor and replace `alpha`, then `systemctl --user start team-agents-supervisor-alpha.service`). It has
its own network namespace and mounts only: the supervisor socket directory read-write to connect; its token
directory, `tasks/`, `records/`, `notifications/`, `rules/`, `worktrees/`, `AGENTS_HOME/supervision/documents/`,
`agents.toml` and the repository clones read-only; the hostctl socket directory read-write; a state volume of its own
read-write at `/var/lib/team-agents-supervisor` (its `notes.md`, `decisions.md`, document hashes, `wake.md` and the
CLI's home); and the CLI login directory of its account read-write. `agent.sock`, `control.token`, `secrets.toml`,
`history.db` and other supervisors' tokens are not mounted. Each model run is started through `agent sandbox-exec` in
`full` Landlock mode with `AGENT_SUPERVISOR_DIR` set to its token directory, in a working directory under the state
volume where `skills/`, `.claude/skills/` and `.agents/skills/` link to the clone's skills and `documents/` to the
human's documents, with persistent `notes.md` and `decisions.md` and the run's `wake.md`; a run past `run_minutes` is
stopped with its processes and cgroup. [Supervisor tokens](#supervisor-tokens) describes the credential, the socket and
the permissions; [Supervisor wake-up limits](#supervisor-wake-up-limits) the keys that pace its runs.

**The human's documents.** `wake.md` lists the human's documents without copying them into the prompt: every `*.md`
file in `AGENTS_HOME/supervision/documents/` (a host directory the human edits with any editor), with `goals.md`
first; the files named by `[supervisors.NAME] documents` in the same directory; and each repository's
`[repo] supervisor_documents` (for example `["Roadmap.md", "docs/goals.md"]` in `rules/<project>.toml` or
`[repos.NAME]`), read from the repository's clone at `<parent of AGENTS_HOME>/projects/<repo>`. Each entry gives its
path, its first heading, its size and a `changed` mark when its content hash differs from the last run (the hashes are
kept in the state volume); a file over 256 KiB is listed with a warning, and a missing file is named in `wake.md` and
logged once without failing the run. Team runs cannot read or write `AGENTS_HOME/supervision/`.

**Audit and stopping.** Every request on `supervisor.sock`, refused ones too, is recorded in the history as
`supervisor_requested` with the command, outcome and supervisor name (a `vote` has no name: see the blind votes of the proposals); `agent log --supervisor NAME` shows them, and
`agent log --event supervisor_requested` prints the raw rows. Stop one supervisor with
`systemctl --user stop team-agents-supervisor-NAME.service` (or `podman stop team-agents-supervisor-NAME`); its
in-flight model run is stopped with its cgroup. Removing `[supervisors.NAME]` and restarting the daemon removes its
token, so a stopped supervisor cannot act again. With the `revive` permission, a supervisor whose daemon stays silent
for two minutes asks the host helper for its status (`agent hostctl status`) and, after two more minutes for the
systemd restart to bring the daemon back, restarts it through the host helper (`agent hostctl restart`). With or
without `revive` it always tells the human through `agent hostctl notify`; without `revive` it only tells.


## Security level

`[security] level = "normal"` is the default and preserves the usual rules of every run. `"strict"` requires every
configured agent and investigator's effective sandbox mode to be `"full"`, after per-agent overrides; invalid
configuration names the agent. `agent status` and `agent status --running` show `security: strict` in their headers.
The keys below are machine-wide; repository rules cannot override them. Existing configurations need no changes.

Only a **Codex split investigation** receives the strict reader profile. Coordinators need to write code, commit
and run the gate. Conflict and question investigations may merge, test and commit, and reviewers run mutation
checks, so they keep their usual rules. The reader program tables for Claude, Antigravity and OpenCode have not
been established. A strict split investigation on one of those CLIs keeps its usual rules and logs
`strict_reader_skipped` once for that run, with `task`, `cli` and `reason`.

`[security] reader_programs` accepts program names or absolute paths. Its default is
`["sh", "cat", "head", "tail", "grep", "rg", "ls", "wc", "cut", "sort", "uniq", "nl", "tr", "diff", "find", "sed", "od", "date", "git"]`.
An empty list is allowed; the CLI's required programs are still included. See the
[configuration reference](docs/configuration.md#security) for both keys.

The reader can read its worktree and git storage but cannot write them. Its task folder permits creating, writing
and truncating files without removing them; Codex's own state keeps its usual rights. Ordinary extra read/write
grants do not widen this profile. A writable state alias cannot reopen the worktree or git storage. The bus stays
reachable through `sockets/bus-<task>.sock`; no bus write grant is added.

The execve/execveat allowlist contains `reader_programs`, Codex's own program, `codex-code-mode-host`,
`codex-exec-server`, `agentbus`, the hosted `agent _bus-relay` executable, the snapshot helpers `env`, `awk`, `sed`,
`wc`, `tr`, and required ELF loaders. Names resolve on the run's PATH to canonical regular executable files.
A missing name is logged once as `reader_program_missing`, with `task` and `program`, and omitted; a canonical
executable inside a writable place refuses the run's rules. History schema 100 admits both warnings while
preserving existing rows, round links, search and cursors. Older daemons refuse this schema; restore a pre-upgrade
history backup before downgrading.

Only a reader run's prompt includes a **Strict reader programs** section. It lists the canonical executable files
from the final sandbox rules, including required helpers and loaders; unresolved names are absent. On the run's
line, `agent status` shows `strict: reader`, or `strict: not reader (<cli>)` for a skipped strict split reader.
The running task view shows the latest run's label too. These labels describe the selection made for that run,
not the current configuration. The optional protected `records/<task>/runs/<run>/strict-profile` record retains
that selection. Status reads only this daemon-owned record; task-directory notes are ignored. Older runs without
a protected record keep their previous unlabeled status output. Normal runs receive no new prompt section or label.

On resume, the session-prompt copy retains the program list from the session's first run. The current run's
`runs/<run>/prompt.md` lists its current grants, and the kernel enforces that run's current sandbox rules.

Program folders, every PATH folder, and the Rust and Go toolchains receive no broad read grant: only listed
program files are readable there. Shared libraries are readable without execution rights, except required loaders.
Library discovery uses standard Linux roots and absolute directory lines in `/etc/ld.so.conf` and
`/etc/ld.so.conf.d/*.conf`; it does not follow arbitrary include layouts or discover private RUNPATH directories.

**This is a filesystem restriction and an execve/execveat allowlist.** What is unreadable cannot be loaded;
anything readable, including a file the run writes, can be loaded or interpreted by an allowed program.
`rust-coreutils` is one multicall file: allowing `ls` allows its other applets through the same inode, each still
subject to file and execution rights. Codex's code-mode host embeds V8. Truncate denial alone cannot prevent
overwriting through an open file. These rules restrict filesystem access, not operations the daemon or bus
performs when asked through its sockets.

Further work is still needed for a git layer, a cargo layer, a tool table, and reader profiles for more roles
and CLIs. The current reader profile does not provide those layers.

## Requirements

- Linux, `git`, `bash` ≥ 5, `make`.
- Rust through `rustup` (the toolchain of `rust-toolchain.toml` is installed by the first cargo command) and Go
  (the version in `agentbus/go.mod` or newer), to build `agent` and `agentbus`.
- The agent CLIs you want to use, installed and logged in for the agents' user: `claude`, `codex`, `agy`,
  `opencode`.
- A GitHub token for the agents ([Security](#repositories-and-github)).

## Installation

There is no installer. As the agents' user, in a checkout of this repository:

```sh
cargo build --release --locked -p agent              # target/release/agent
(cd agentbus && go build -o ~/.local/bin/agentbus .)
install -m 755 target/release/agent ~/.local/bin/agent

export AGENTS_HOME=~/agents-rs                       # the home of this installation
mkdir -p -m 700 "$AGENTS_HOME"
cp config/agents.example.toml "$AGENTS_HOME/agents.toml"   # then edit it
cp -r prompts "$AGENTS_HOME/prompts"                 # or start the daemon with --prompts-dir <checkout>/prompts
```

Write `secrets.toml` (mode `0600`) as [`docs/configuration.md`](docs/configuration.md#secretstoml) says, then start
the daemon — by hand (`agent daemon`, logs on stderr) or as a user service:
[`config/systemd/agent-daemon.service`](config/systemd/agent-daemon.service) says how to install it. The daemon reads
the configuration once, at its start, and the prompts from the directory it was given: after a change of either, and
after building a new version, restart it.

### Installation with Podman

You can run the daemon and the read-only dashboard as two rootless Podman containers (`team-agents-daemon` and
`team-agents-web`) built from one image (`localhost/team-agents:latest`), managed by `systemd --user` through Quadlet.
The image packages `agent`, `agent-web`, `agentbus`, `prompts/` (via `AGENTS_PROMPTS_DIR=/usr/local/share/team-agents/prompts`),
pinned Rust, Go, and Node.js toolchains, what `agent gate` needs in a run (`cargo-nextest`, `python3`, and the linters of
`make lint`, with the pins of `tools/install-linters.sh` — no `make tools` in the container), `sqlite3` (to query
`history.db`) and `psmisc` (`pstree`, `killall`) for the agents' diagnostics, and all four agent CLIs
(`claude`, `codex`, `agy`, `opencode`) with `DISABLE_AUTOUPDATER=1`, so you do not need to install those toolchains or
CLIs on the host.

Requirements on the host: Linux with rootless Podman ≥ 5 and its `catatonit` (the daemon container runs it as PID 1,
`RunInit=true`, to reap the orphaned processes of the runs), `systemd --user`, `git`, `make`, and a checkout of this
repository.

1. **Enable user lingering** (once per host, so the user services start at boot and stay running after logout):

   ```sh
   loginctl enable-linger "$USER"
   ```

2. **Build the image** (runs under `tools/test-lock.sh`; pass `IMAGE=<tag>` to override `localhost/team-agents:latest`):

   ```sh
   make container-build
   ```

3. **Prepare `AGENTS_HOME`, `agents.toml`, and `secrets.toml`** (no `$AGENTS_HOME/prompts` copy is needed — the image
   sets `AGENTS_PROMPTS_DIR=/usr/local/share/team-agents/prompts`, which `agent daemon`, `agent guard-commit`, and
   `agent checkpoints` all read):

   ```sh
   export AGENTS_HOME=~/agents-rs
   mkdir -p -m 700 "$AGENTS_HOME"
   cp config/agents.example.toml "$AGENTS_HOME/agents.toml"
   ```

   Edit `$AGENTS_HOME/agents.toml` so `[binaries]` points to `/usr/local/bin/{claude,codex,agy,opencode,agentbus}` and
   `agent_path` is `["/usr/local/cargo/bin", "/usr/local/go/bin", "/usr/local/bin", "/usr/bin", "/bin"]`. Write
   `$AGENTS_HOME/secrets.toml` (mode `0600`) as [`docs/configuration.md`](docs/configuration.md#secretstoml) describes.

4. **Install the Quadlet units and systemd target:** Quadlet generates services for `.container` and `.volume` files in
   `~/.config/containers/systemd/`, while `.target` is an ordinary user unit in `~/.config/systemd/user/`:

   ```sh
   mkdir -p ~/.config/containers/systemd ~/.config/systemd/user
   cp config/quadlet/team-agents-daemon.container config/quadlet/team-agents-web.container config/quadlet/team-agents-{cargo,home,local}.volume ~/.config/containers/systemd/
   cp config/systemd/team-agents.target ~/.config/systemd/user/
   ```

   Review `~/.config/containers/systemd/team-agents-daemon.container` and `team-agents-web.container` and adjust:
   - `AGENTS_HOME` (in `Environment=` and both `Volume=` lines of **both** container units) if you use a directory other
     than `%h/agents-rs`.
   - Repository mounts in `team-agents-daemon.container`: add **one** `Volume=%h/projects/<repo>:%h/projects/<repo>:rw`
     line per repository configured in `agents.toml`. Never mount all of `%h/projects` — host notes and scripts there
     must stay outside every container and sandbox.
   - Login directories of further accounts in `team-agents-daemon.container`:
     - An account whose `[accounts.<name>.env]` in `agents.toml` sets `CLAUDE_CONFIG_DIR` or `CODEX_HOME` needs one
       `Volume=<dir>:<dir>:rw` line for that directory, at the same path as on the host, because the daemon passes the
       path to the run as written in `agents.toml`.
     - For `CLAUDE_CONFIG_DIR = "/home/<user>/.claude-second"` add
       `Volume=%h/.claude-second:%h/.claude-second:rw`.
     - For `CODEX_HOME = "/home/<user>/.codex-second"` add `Volume=%h/.codex-second:%h/.codex-second:rw`.
     - A sandboxed account must set its variable: without it the agent's task fails before the CLI starts (item 4.1 of
       the sandbox rules). Log in once in the new directory after you add the variable.
     - With `CLAUDE_CONFIG_DIR`, Claude Code keeps its login state (`.claude.json`, `.credentials.json`) inside that
       directory, so this mount carries the whole login; the home volume is not involved.
     - A login directory you do not use can be left out: remove its `Volume=` line (otherwise the directory must exist
       on the host, see step 6).
   - Do not remove the three test-lock `Volume=` lines of `team-agents-daemon.container` (`/tmp/.make.command.lck`,
     `/tmp/.make.command.lck.queue/`, `/tmp/.make.command.lck.progress`, mounted at the same host paths): they are how a gate
     in the container and a gate on the host wait for each other. Its `ExecStartPre=` lines create them on the host first.

   The three named volumes in `config/quadlet/` keep container-only writable state out of your host home:
   `team-agents-home.volume` (`%h:U`, writable container `$HOME`), `team-agents-cargo.volume` (`%h/.cargo`,
   `CARGO_HOME=%h/.cargo`, kept under `$HOME` so Landlock's `BUILD_CACHE_DIRS` allows Cargo writes), and
   `team-agents-local.volume` (`%h/.local:U`, giving user-owned parent directories for the nested OpenCode mount).

5. **Create the fallback GitHub token secret** (for `git fetch`/`push` over HTTPS when `secrets.toml` has no
   `github_token`):

   ```sh
   podman secret create team-agents-gh-token /path/to/gh-token-file
   ```

   `team-agents-daemon.container` mounts it as a file (`Secret=team-agents-gh-token,type=mount,mode=0400,uid=%U`) at
   `/run/secrets/team-agents-gh-token`. `uid=%U` makes it readable by your user under `UserNS=keep-id`, and the
   `/etc/gitconfig` credential helper passes it only to `/usr/bin/gh auth git-credential` so `GH_TOKEN` never appears in
   the container or run environment (and Landlock's `full` sandbox denies `/run/secrets`). Delete the temporary token
   file once the Podman secret is created. The daemon uses its own `github_token` when set; this secret then serves
   only other Git callers that use the container helper. To omit the secret, remove its `Secret=` line from your
   Quadlet file.

6. **Create the login directories and sign in to the agent CLIs you use.** `team-agents-daemon.container` bind-mounts
   all five login directories below, so either create all five on the host before starting the daemon (even if you only
   use a subset of the CLIs) or remove the unused `Volume=` lines from
   `~/.config/containers/systemd/team-agents-daemon.container`:

   ```sh
   mkdir -p ~/.claude ~/.codex ~/.gemini ~/.config/opencode ~/.local/share/opencode
   ```

   Then sign in through one-shot containers (`--network=host`, `--userns=keep-id`, `:rw` mounts of the host login
   directories — no host CLI install needed; forward the callback port with `ssh -L` when logging in over SSH). Mount
   the daemon's `team-agents-home` volume at `"$HOME":U` in every login container (and `team-agents-local` at
   `"$HOME/.local":U` before the nested OpenCode mount) so `$HOME` and `$HOME/.local` are writable by your user and
   files written outside the login subdirectory (such as `~/.claude.json`, `~/.cache/opencode`, and
   `~/.local/state/opencode`) persist in the same volumes the daemon reads:

   ```sh
   # Claude Code
   podman run --rm -it --network=host --userns=keep-id -e HOME="$HOME" \
     -v "team-agents-home:$HOME:U" \
     -v "$HOME/.claude:$HOME/.claude:rw" \
     --entrypoint claude localhost/team-agents:latest auth login

   # Codex CLI (--device-auth works headlessly without a local browser)
   podman run --rm -it --network=host --userns=keep-id -e HOME="$HOME" \
     -v "team-agents-home:$HOME:U" \
     -v "$HOME/.codex:$HOME/.codex:rw" \
     --entrypoint codex localhost/team-agents:latest login --device-auth

   # Antigravity (agy; or supply GEMINI_API_KEY in secrets.toml)
   podman run --rm -it --network=host --userns=keep-id -e HOME="$HOME" \
     -v "team-agents-home:$HOME:U" \
     -v "$HOME/.gemini:$HOME/.gemini:rw" \
     --entrypoint agy localhost/team-agents:latest auth login

   # OpenCode (API providers read keys from secrets.toml; use this for OAuth)
   podman run --rm -it --network=host --userns=keep-id -e HOME="$HOME" \
     -v "team-agents-home:$HOME:U" \
     -v "team-agents-local:$HOME/.local:U" \
     -v "$HOME/.config/opencode:$HOME/.config/opencode:rw" \
     -v "$HOME/.local/share/opencode:$HOME/.local/share/opencode:rw" \
     --entrypoint opencode localhost/team-agents:latest auth login
   ```

   *(Note: these interactive CLI login commands were not run against real accounts during automated verification;
   the container volume mounts and writable ownership were verified on temporary volumes.)*

7. **Start and verify:**

   ```sh
   systemctl --user daemon-reload
   systemctl --user enable --now team-agents.target
   podman exec team-agents-daemon agent status
   curl -fsS http://127.0.0.1:8787/ >/dev/null
   journalctl --user -u team-agents-daemon -u team-agents-web -n 30
   ```

   `team-agents-web` binds loopback `127.0.0.1:8787` and uses `Network=pasta:--host-lo-to-ns-lo` so the host can reach
   it on `http://127.0.0.1:8787/` while keeping `agent-web` isolated from repositories and login directories.

   `team-agents-daemon` uses `Network=slirp4netns`: it only connects out, to GitHub and the model APIs. A `pasta` network
   helper keeps a pool of pipes of about 8300 pages; two of them take the user over `fs.pipe-user-pages-soft` (16384
   pages), and from then on the kernel gives every new pipe of that user only 8 KB. On a machine where the same user also
   runs the tests of this repository on the host, that makes the process tests time out (#741). `slirp4netns` keeps under
   200 pages, so only the web container's `pasta` counts. If you run more containers with `pasta` as the same user, give
   them their own user, or raise the limit as root (`sysctl fs.pipe-user-pages-soft=65536`).

   Gates in the container: the agents run `agent gate` inside `team-agents-daemon`. Some tests make git commits and need
   a git identity, which the container's home does not have: set one once, it lives on the home volume and survives
   updates:

   ```sh
   podman exec team-agents-daemon git config --global user.name "Gate"
   podman exec team-agents-daemon git config --global user.email "gate@example.com"
   ```

   The unit mounts `/tmp` as a tmpfs (`Tmpfs=/tmp:rw,exec,mode=1777`), because some tests set file times past the year
   2446, which an overlay on ext4 clamps. Keep that line when you edit the unit. The unit also sets
   `PodmanArgs=--cgroupns=private` and `Unmask=/sys/fs/cgroup` so the daemon gets its own writable cgroup v2 tree for
   per-run resource limits (`[limits] run_memory_max_mib`, `run_cpu_percent`, `run_tasks_max`); without those two lines
   `/sys/fs/cgroup` is read-only and runs start without cgroup limits (logged and notified once per start). The daemon in
   the container logs to journald, not to `AGENTS_HOME/daemon.log`: read it with `journalctl --user -u team-agents-daemon`.

#### Passing a device into the container

A host device (for example `/dev/ttyACM0`) is passed into the daemon container; only `agent resource run` and stage checks
with `needs` reach it. In `~/.config/containers/systemd/team-agents-daemon.container`, add to `[Container]`:

```
AddDevice=/dev/ttyACM0
```

If your host user reaches the device through a group (for example `dialout`), add `GroupAdd=keep-groups` as well. Then
run `systemctl --user daemon-reload` and `systemctl --user restart team-agents.target`.

#### Updating after a merge

Rebuild the image and restart the target:

```sh
git pull --ff-only
make container-build
systemctl --user restart team-agents.target
```

Unchanged `base-tools` and `cli-*` stages hit Podman's cache; `PartOf=team-agents.target` restarts both containers
together, keeping the binaries and baked `prompts/` in lockstep.

#### Removing the Podman installation

Stop the services, remove the Quadlet and systemd unit files, and delete the Podman secret, named volumes, and image:

```sh
systemctl --user disable --now team-agents.target
rm ~/.config/containers/systemd/team-agents-daemon.container ~/.config/containers/systemd/team-agents-web.container ~/.config/containers/systemd/team-agents-{home,cargo,local}.volume ~/.config/systemd/user/team-agents.target
systemctl --user daemon-reload
podman secret rm team-agents-gh-token
podman volume rm team-agents-home team-agents-cargo team-agents-local
podman image rm localhost/team-agents:latest
```

This keeps `AGENTS_HOME` (state, history, and worktrees), your repositories, and the CLI login directories, because
they are bind mounts of host paths; remove them yourself only if you want them gone. The named volumes removed above
hold only container-side state (the container's home directory, the Cargo crate cache, and `~/.local`). If you migrated
a running host installation and want to return to it, follow the **Rollback** paragraph in the next section instead.

#### Moving a running host installation to Podman

To migrate an existing host installation without losing `state.json`, `history.db`, or open worktrees *(note: live
host-service commands — `loginctl enable-linger`, `systemctl --user`, and migrating a running host installation — were
not run against a live host during automated verification; the backup and rollback commands were verified on temporary
data)*:

1. Build `localhost/team-agents:latest` (`make container-build`), ensure `loginctl enable-linger "$USER"`, and create
   the `team-agents-gh-token` Podman secret (`podman secret create team-agents-gh-token ...`).
2. Install the Quadlet units in `~/.config/containers/systemd/` and `team-agents.target` in `~/.config/systemd/user/`,
   configuring the **exact same host paths** (`AGENTS_HOME`, one `Volume=` per repository, login directories `:rw`,
   `secrets.toml` `:ro`).
3. Create a timestamped backup directory outside `$AGENTS_HOME` and save the original host `agents.toml` **before**
   editing it, then update `[binaries]` to `/usr/local/bin/{claude,codex,agy,opencode,agentbus}` and `agent_path` to
   `["/usr/local/cargo/bin", "/usr/local/go/bin", "/usr/local/bin", "/usr/bin", "/bin"]`:

   ```sh
   backup=~/agents-backup-$(date +%Y%m%d-%H%M%S)
   mkdir -p -m 700 "$backup"
   cp -a "$AGENTS_HOME/agents.toml" "$backup/agents.toml.host"
   ```

4. Stop the host services cleanly (`systemctl --user stop agent-web.service agent-daemon.service`) and confirm no
   `agent` process still holds `daemon.lock` so `state.json` and SQLite WAL `history.db` are quiescent.
5. Copy `state.json`, `history.db*`, `bus/`, and `prompts/` into `$backup`:

   ```sh
   cp -a "$AGENTS_HOME/state.json" "$AGENTS_HOME"/history.db* "$AGENTS_HOME/bus" \
     "$AGENTS_HOME/prompts" "$backup/"
   ```

6. Disable the old host units (`systemctl --user disable agent-web.service agent-daemon.service`), keeping the unit
   files on disk for rollback.
7. Start the containerized target and verify:

   ```sh
   systemctl --user daemon-reload
   systemctl --user enable --now team-agents.target
   podman exec team-agents-daemon agent status
   curl -fsS http://127.0.0.1:8787/ >/dev/null
   journalctl --user -u team-agents-daemon -n 30
   ```

**Rollback:** stop and disable the containerized target (`systemctl --user disable --now team-agents.target`), restore
the original host configuration (`cp -a "$backup/agents.toml.host" "$AGENTS_HOME/agents.toml"`) and `state.json` /
`history.db*` from `$backup` if needed, and re-enable the host units
(`systemctl --user enable --now agent-daemon.service agent-web.service`).

#### Caveats

- **Identical paths inside and outside:** keep every mount at the same path (`%h/...:%h/...`) with `UserNS=keep-id`
  and `HOME=%h`. Git worktree metadata, `state.json`, `snapshot-checkouts/`, `[accounts.*.env]`, and Claude Code
  session directories all store absolute paths that break if host and container paths differ.
- **Login directories are mounted, not copied:** agent CLIs refresh their sign-in tokens and may rotate them,
  writing the new token into their login directory (`~/.claude`, a `CLAUDE_CONFIG_DIR`, `~/.codex`, a `CODEX_HOME`,
  `~/.gemini`, or the OpenCode directories). A copy inside a volume goes stale, and the first refresh on one side
  can sign out the other. Bind mount each login directory with `:rw` at the same path (step 4); never copy it.
  Runs in the container and on the host that use the same login share the account's rate limits and quota.
- **Time zone:** both units set `Timezone=local`, so the containers use the host's time zone and `agent status`,
  `agent log` and the dashboard show the same times as on the host; without it the image's UTC is used. Stored times
  do not change with it: the state and the history keep their timestamps as they are, and only what is displayed
  follows the time zone (`agent log --utc` still prints UTC).
- **Gates and tests (`tools/test-lock.sh`):** runs and gates run inside `team-agents-daemon`. The unit mounts the
  machine's test lock's three `/tmp` paths from the host (`/tmp/.make.command.lck`, `.queue/`, `.progress`) at the same
  paths, so a gate in the container and a gate on the host wait for each other on one lock. A hung holder in another
  PID namespace is only reported, never stopped. A branch whose `tools/test-lock.sh` predates this can still signal or
  drop container processes by PID: merge `main` into it before its gates run beside the daemon.
- **Per-run resource limits (Layer D):** `systemd-run --user --scope` is unavailable inside a rootless container without
  a D-Bus user session, so Layer D falls back to the container-level cgroup v2 limits (`MemoryMax=`, `CPUQuota=`,
  `TasksMax=` in `team-agents-daemon.container`), alongside the process-group watchdog. Landlock (Layer A) works out of
  the box under Podman's default seccomp profile.

## The host helper

`agent hostctl` is a small service that runs on the host, outside the container, as the human's user. The daemon
and a sandboxed supervisor cannot restart the daemon or rebuild its image; the host helper does it for them, through a
fixed set of verbs on a private socket. It has no model in it and takes no program, path or shell command from a
client. After it exclusively binds the socket, the service creates the persistent, mode-`0600` recovery credential
`AGENTS_HOME/hostctl.token`; that file is outside supervisor mounts and sandbox paths. Its `hostctl_` plus 64 lowercase
hexadecimal characters are masked by shared redaction even before the file is created and after it is rotated.

### Install

Install the `agent` binary once on the host, from the clone: `cargo install --path crates/agent --locked --root ~/.local`.
`agent hostctl` never updates itself. Then run the service with the unit `config/systemd/agent-hostctl.service`, which
starts `agent hostctl serve --config <file>` under `systemd --user`.

### hostctl.toml

The human writes `hostctl.toml`; the template is `config/hostctl.example.toml`. Every value is fixed by the file, and
the client never sends one. The keys are `socket`, `agents_home`, `units` (restarted in this order), `origin` (the git
URL or path that `rebuild` fetches `main` from; `rebuild` is refused while it is not set), `image`, `build` (run in an
export of the fetched commit with `IMAGE` set), `notify` (given the path of a file with the title and the text),
`wait_minutes`, `restarts_per_hour`, and `allow_force`. The file does not name a clone: `rebuild` never reads or writes
the human's clone. A file written for an older version may still have the removed `clone` key: it is read and ignored,
so the file still loads, and `serve` logs once at its start that the key is no longer used. Without `origin` the file
loads, and `rebuild` is refused. See
[`agent hostctl restart`](#agent-hostctl-restart) and [`agent hostctl rebuild`](#agent-hostctl-rebuild) for what
each one does.

### Verbs

- `status` asks the daemon for its version and for what a restart would cut now; it changes nothing. See
  [`agent hostctl status`](#agent-hostctl-status).
- `notify` sends the human a notification: a title of at most 120 characters and a text of at most 8 KiB, both plain
  text. See [`agent hostctl notify`](#agent-hostctl-notify).
- `restart` restarts the daemon's units once no blocker would be cut, or at once when the daemon does not answer.
  `--force` is accepted only with `allow_force = true`. See [`agent hostctl restart`](#agent-hostctl-restart).
- `rebuild` fetches `main` of the pinned `origin` into a private mirror, builds the image from an export of that commit,
  tags it `latest` (the old one becomes `previous`), restarts the daemon and prunes old images. See
  [`agent hostctl rebuild`](#agent-hostctl-rebuild).
- `host` shows the host to a supervisor or the human: the load, the CPU split (busy, idle, waiting on disk), the memory
  and swap, the free disk of the `AGENTS_HOME` filesystem, and whether the daemon's services run. It reads only, it
  takes no slot, and it is answered while a rebuild waits. See [`agent hostctl host`](#agent-hostctl-host).

### Security model

- **Fixed verbs.** The service knows these four verbs and no others; an unknown verb is `failed`. The programs it runs
  (`systemctl --user`, `git`, `podman`, the build command and the notify command of the file) have fixed arguments,
  and none runs through a shell.
- **Authenticated identity.** Host requests carry an optional token field alongside the request. The host service
  verifies it against fresh supervisor credentials and the persistent host credential; `from` is compatibility data,
  never identity. A configured supervisor's client reads `AGENT_SUPERVISOR_DIR/token` afresh on every call; automatic
  fallback also explicitly uses that supervisor directory. Human host clients read `AGENTS_HOME/hostctl.token`, so
  they can recover the daemon while it is down. Missing or invalid authentication/configuration fails closed. The
  legacy tokenless path is accepted only when there are no configured supervisors and no supervisor credential
  directory; omitting `token` or `from` does not bypass authentication.
- **No client values.** The client sends a verb, a mode (`wait` or `force`), a title and a text for `notify`, and
  compatibility `from` text. Attribution is always derived from token verification, not from that caller-supplied text.
- **The clone is not used.** `rebuild` never reads, fetches into, merges into or builds in the human's clone, so
  what the clone holds (hooks, settings, excluded or untracked files, a remote URL) cannot reach a program of the host.
- **The origin is pinned and the build runs in an export.** The `origin` key is the only source of what is fetched. It
  is fetched into a bare mirror in the state directory of the service (`XDG_STATE_HOME`, else `HOME/.local/state`, then
  `team-agents-hostctl`, mode `0700`, not mounted into the container) with git whose system and user configuration are
  not read, whose hooks, fsmonitor and external diff are off and whose transport is `ssh`. The build runs in a fresh
  directory that holds the files of the fetched commit (`git archive`, unpacked by `tar`) and no repository; the directory
  is removed after the build. The build command itself is trusted: it runs the code of `origin` `main` on the host, so
  the origin must be one the human trusts.
- **Private socket.** The directory of the socket is `0700` and the socket is `0600`.
- **Rate limits.** `restarts_per_hour` admits the restarts and rebuilds of an hour; more are refused (exit 75). Notices
  are limited too: 30 an hour for `notify`, and 30 an hour apiece for the notices of refused restarts and of restarts
  that ran. One request runs at a time; a second one is refused (exit 75) while it runs.
- **Log and notice.** Every request is written to `hostctl.log` beside the socket. A restart or a rebuild notifies the
  human with what was asked, by whom and how it ended, including a refusal.
- **Fail-closed loading and rollout.** A missing, unreadable or invalid authentication/configuration file never grants
  access. Upgrade and restart the host `agent-hostctl.service` first; only after it is serving the token-aware protocol
  should you restart supervisor clients and containers. Old tokenless clients fail once supervisors exist, and older
  host services reject requests that include the new `token` field. No live rollout is performed by this documentation.

### Rollback

A rebuilt image that does not work is replaced by the one before it, which `rebuild` keeps as `previous`:

```sh
podman tag localhost/team-agents:previous localhost/team-agents:latest
agent hostctl restart --config ~/.config/team-agents/hostctl.toml
```

The first command makes `latest` the previous image again; the restart runs the daemon's units on it. Replace the path
of the configuration with the one you use.

## Configuration

`agents.toml` (the agents, investigators and supervisors, their CLIs and models, tiers, limits, identity,
notifications, the repositories) and `secrets.toml`, both in `AGENTS_HOME`. The reference is
[`docs/configuration.md`](docs/configuration.md); the template is
[`config/agents.example.toml`](config/agents.example.toml). A key the reference does not know is an error.

### Rules of a project

Every value by which the harness judges and drives a round can be set for one project alone, in a file
`AGENTS_HOME/rules/<repo>.toml`. `<repo>` is the name of a `[repos.<repo>]` table in `agents.toml` — for this
repository, `team-agents`, so its file is `AGENTS_HOME/rules/team-agents.toml`. The file is optional: a home without
`rules/` behaves exactly as before. You do not need to know Rust to write it; it is ordinary TOML with the same
section and key names as `agents.toml`. [`config/rules.example.toml`](config/rules.example.toml) shows a complete
file for this repository and two short examples, for a TypeScript project and for a set of PDF documents;
[`docs/configuration.md`](docs/configuration.md#project-rules) marks every key that may be set per project, and
[`docs/rules-keys.md`](docs/rules-keys.md) lists them all.

**What goes in it.** The `[repo]` table holds the keys of `[repos.<repo>]`: `base_branch`, `gate`,
`gate_timeout_minutes`, `publication`, `merge_method`, `size_exclude` and `build_dirs`. Beside it go `[repo.checks]` (the checks
before a review: test, code and protected paths, versioned crates, worker paths and checklist), `[repo.release]` (the
release notes file, the notes fragment and the tags for `publication = "per-item"`), `[repo.stages]` (the checks for
the stages of a task: before the task starts, before PR published, after PR published, before PR merged, after PR merged
and before the task closes), and `[repo.prompts]` (the repository's own rules texts). The project sections may set only the keys that concern one
repository: `[limits]` —
`round_minutes`, `lead_shift_minutes`, `idle_team_minutes`, `idle_team_restarts`, `idle_run_minutes`, `max_turns`,
`turn_limit_resumes`, `wake_ups_per_message` and `share_answer_minutes`; `[workers]` — every key except `judge_last`
and `poor_percent`; `[replacement]` — every key except `agents`, `limit_retries` and `limit_wait_minutes`;
`[security]` — `check`, `paths` and `document`; every key of `[review]`, `[merge]`, `[publish]`, `[plan]`, `[split]`,
`[findings]`, `[commit_reminder]` and `[serena]`; `[session] max_context`; `[restart] session`; and
`[investigations] answer_minutes`.

**`[resources.NAME]`.** Optional table per shared device, only in the rules file. `devices` (1 to 8 absolute paths, no
`..`), `hold_minutes` (1 to 240, default 30) and `wait_minutes` (1 to 1440, default 60) are described in
[`docs/configuration.md`](docs/configuration.md#project-rules). Rules files that declare a name with other `devices`
stop the start; a device path that cannot be read at the start is logged as `resource_device_missing` and the daemon
starts anyway. The commands that use the locks are described in [Shared devices](#shared-devices).

**Status of the shared devices.** `agent status` (the list, not a targeted view) adds one line per declared resource, after the
teams: `resource rp2350: free`, `resource rp2350: held by <task> (<what>) since <time>, <n> waiting`, or
`resource rp2350: unusable, /dev/ttyACM0 is missing` for a device path that cannot be read at the start. The command asks
the daemon with a second status request of socket protocol 15, sent after its own, which carries both the devices and
the end of a restart drain; a daemon that refuses protocol 15 is asked in protocol 14 for the devices, and one that
refuses protocol 14 too (an older one) gets no such line and the output is the same as before. The lock lives in the daemon's memory: a restart frees
it, and the holder shows only once `agent resource run` takes the lock. `agent status --json` stays the bare array of
teams and does not carry the devices. While a restart waits for its blockers and the daemon's drain has not ended,
`agent status` (the list, not a targeted view) adds the line `draining for a restart until HH:MM`, and
`agent status --json` (without a target) adds `draining_until` to each team object in the array; both are absent once
the lease has ended. The daemon tells the deadline only over socket protocol 15, and the command falls back silently
to an older daemon. `agent status --devices` prints only those device lines, with no team and no version line; with `--json` it prints one object, `{"resources": [...]}`, with the devices as they are in the daemon's answer (an empty list when no device is declared). Its target and the other views conflict with it.

**`[repo.stages]`.** Optional table, only in the rules file, that lists checks for six stages: `before_task_starts`,
`before_pr_published`, `after_pr_published`, `before_pr_merged`, `after_pr_merged` and `before_task_closes`. Each is a
list of at most 10 checks; a command check is judged by its exit code (0 passes), and a check with `kind = "agent"`
names a checklist file a pool worker reads instead of a command: it is read and validated at the daemon's start, and
a worker runs it at the stages the check belongs to. A `stages` table under
`[repos.<repo>]` in `agents.toml` is refused. Each check has:

| Key | Type | Meaning |
|---|---|---|
| `name` | string | 1 to 40 characters of `a-z`, `0-9` and `-`, starting with a letter or digit; unique within its stage |
| `kind` | string | `command` when absent, or `agent`: an agent check has `checklist` instead of `run`, and a pool worker runs it |
| `run` | array of strings | the command and its arguments, one array element each; required in a command check, refused with `kind = "agent"` |
| `timeout_minutes` | integer | 1 to 240 minutes; 10 when absent |
| `wait` | boolean | only in `before_task_starts`; `false` when absent: `true` holds the team until the check passes instead of refusing `agent run` |
| `on_fail` | string | only in `before_task_closes` (`ask_human` when absent) and `after_pr_merged` (`notify` when absent): `notify`, `ask_human` or `follow_up_task` |
| `follow_up` | string | required with `on_fail = "follow_up_task"`, refused otherwise: a bare file name of `rules/<repo>/`, which must exist and be UTF-8 when the daemon starts |
| `checklist` | string | required with `kind = "agent"`, refused otherwise: a bare file name of `rules/<repo>/`, which must exist, be UTF-8 and stay within the size limit when the daemon starts; the daemon reads it and copies it to `run-config` |
| `token` | string | only on command checks of `after_pr_merged` and `before_task_closes`, refused elsewhere and on an `"agent"` check: the name of an entry in `[stage_tokens]` of `secrets.toml`; the check's process gets its value as `AGENT_STAGE_TOKEN`, and every occurrence of the value in its output is replaced with `***` before it is written to the stage log; a name absent from `[stage_tokens]` stops the start, naming the rules file, the stage and the check |
| `needs` | array of strings | 1 to 4 unique `[resources.NAME]` names declared in the same rules file; command checks of every stage except `before_pr_published`: locks are acquired in name order before the check, their device paths are added to the check's verification sandbox, the run is bounded by the shorter of `timeout_minutes` and the shortest `hold_minutes` (starting when the check runs; waiting past `wait_minutes` records `timed_out` with `waited for resource <name> past <n> minutes`), an unusable resource or one already held/waited by the same task records `failed` (exit code 1) with the reason in the stage log, and the locks are released after |
| `observe_minutes` | integer | 1 to 1440 minutes; only on a command check of `after_pr_merged` or `before_task_closes`: the check runs again every `every_minutes` until it passes or this time has passed since its first run |
| `every_minutes` | integer | 1 to 60 minutes; 5 when absent; requires `observe_minutes`, refused without it and outside those two stages |

**Stage tokens.** A command check of `after_pr_merged` or `before_task_closes` may name a token with `token = "NAME"`.
The value is read from `[stage_tokens]` of `secrets.toml`; only that check's process gets it, as `AGENT_STAGE_TOKEN`,
and it is replaced with `***` in every line of its stage log before it is written. The value never appears in a
record, a notice, the history or an `agent debug` bundle. A check that names a token missing from `[stage_tokens]`
stops the daemon start, naming the rules file, the stage and the check; a check in any other stage or an agent check
that names one is refused when the rules file is read.

**Agent checks.** A check with `kind = "agent"` names a checklist file in `rules/<repo>/` instead of a command. The daemon reads the checklist at its start and validates it; a pool worker then gets the checklist's text, the stage and the commit, in a checkout of that commit, and answers on its first line `PASS` or `FAIL: <reason>`. Agent checks are allowed only in `after_pr_published`, `before_pr_merged`, `after_pr_merged` and `before_task_closes`; they are refused in `before_task_starts` (no team owns a worker request yet) and in `before_pr_published` (the check runs inside the gate's own process). A `PASS` is recorded as a passed check (exit code 0), a `FAIL` as a failed one (exit code 1). A worker that fails, runs out of time or answers anything else is replaced once by a worker of another provider, and a second such answer is recorded as failed with exit code 2. The stage log `stage-<n>.log` holds the worker's report (both reports for exit code 2). The worker's checkout is its own and is thrown away: nothing it changes reaches any branch. From the record on the stage acts as it does for a failed command check — a fix pass, a question, a notice or a follow-up.

**Observation checks.** A command check in `after_pr_merged` or `before_task_closes` may set `observe_minutes` (1 to 1440) and `every_minutes` (1 to 60, default 5). While the check does not pass, the daemon runs it again every `every_minutes`; a pass records `passed` (exit code 0). When `observe_minutes` have passed since the first run, it records `timed_out` (no exit code) with the log ending `not seen within N minutes`. Only the final result is written to `records/<lead>/stages.json`; every try is appended to the same daemon-owned log, `records/<lead>/stage-<stage>-<check>-<commit>.log`. An observation that an older daemon started keeps its earlier tries in the old `tasks/<task>/stage-<stage>-<check>-<commit>.log`; after the upgrade its later tries go to the records log, which the record's `log` names. The first run's time is kept in `records/<lead>/observations.json` (`stage`, `check`, `commit`, `started_at`); a restart resumes the observation from that time, and one whose time passed during the outage records `timed_out` once at start. Both keys are refused in the other stages and on agent checks, and `every_minutes` without `observe_minutes` is refused.

The table also takes `retry_minutes` (1 to 1440, 10 when absent): how often a waiting start and a failed acceptance are
tried again; and `task_checks` (boolean, `true` when absent): whether a task file's `## Acceptance` section may add
checks. A key in the wrong stage, `follow_up` without `on_fail = "follow_up_task"` or the reverse, `checklist` without
`kind = "agent"` or missing from an agent check, `run` in an agent check, a `kind` other than `command` and `agent`, and
`retry_minutes` outside 1 to 1440 are refused at load, naming the rules file, the stage and the key. The daemon reads
these keys and checks the `follow_up` and `checklist` files at its start, and acts on `before_task_starts` (`wait = true` holds a team),
`before_task_closes`, `retry_minutes` and `task_checks`; for `before_task_closes` it acts on `on_fail = "ask_human"`
(the default), `on_fail = "notify"` and `on_fail = "follow_up_task"`; for `after_pr_merged` it acts on all three as well
(`notify` is the default there). The `after_pr_merged` checks act when their items merge, the `before_task_closes` checks when the team finishes. A task file may end with an `## Acceptance` section whose `- <name>: <command>`
lines are `before_task_closes` checks of that team alone, run with `sh -c "<command>"` after the rules file's checks
and with `on_fail = "ask_human"`; they are frozen at `agent run`, and a section is refused when the rules file sets
`task_checks = false` or when a check name is already used by the rules file's `before_task_closes`. A team formed with
`before_task_closes` checks or a task file's `## Acceptance` section accepts when every item is merged and no
round is open instead of ending: its checks run for the lead task on origin's base tip from the repository checkout,
tasks stay done and worktrees stay. A pass records `accepted` (`by = "checks"`) and closes, cleaning worktrees after; a
failure stays open, tells you once per check and base commit, and polls after `retry_minutes` (unchanged base stays
`failed` without a rerun or second notice, a moved base reruns every check). When a failed or timed-out closing check has
`on_fail = "ask_human"`, the lead task gets a question in its questions file instead of the notice: it names every failed
check with its outcome and the last 30 lines of its log, offers `a) Run the failed checks again.`,
`b) Accept the team as done.` and `c) Start a follow-up task with your text`, answered as `c <text>`, and recommends `a)`.
Answer `a` to run the failed checks again on origin's base tip now; if they fail again, a new question asks again.
Answer `b` to accept the team as done as `agent accept` does. Answer `c <text>` starts a follow-up team whose task
list is your text (plain text is one `1.1` item, a structured list kept) with the failed check's output quoted. Checks with
`on_fail = "notify"` keep the notice once per check and base commit; when both kinds fail, the question names all of them
and replaces the notices. One question is asked for each failed acceptance, never two open at once, its sidecar
`acceptance-questions.json` keeps it across a restart, and any verdict other than `a`, `b` or `c <text>` (only on a
question offering `c)`) gets the usual questions-file correction. Its sidecar is
`records/<lead>/acceptance-questions.json` (`number`, `team`, `commit`, `checks`, `state`, `applied`, optional
`refusal` and `follow_up_text`); `deferred` waits for rest with placeholder number 1. A `c <text>` answer keeps
`state = "follow_up"` and its text in `follow_up_text` until the start is recorded, so a restart finishes the same
follow-up without a second one. A failed or timed-out closing check with `on_fail = "follow_up_task"` starts a follow-up
team in the same repository and agents: its task list is `follow_up` under `rules/<repo>/` or, for `c <text>`, your text,
followed by the failed check's brief with its output quoted line by line, and its worktrees and start checks use the failed
base commit, not the stale base branch. The source is accepted with `by = {"follow_up": "<follow-up team>"}` only by its
own follow-up, whose `follow_up_key` matches source, stage, check and commit; an older one without a key matches by
`follow_up_of`. Its notification (check, outcome, commit, task-list source) precedes its done notice and names
`rules/<repo>/<file>` or your answer after `c)`.
A follow-up starts at most once: pending starts deduplicate, and a restart accepts its source from it. A follow-up never
starts another: its failed `follow_up_task` check asks `ask_human`, and a refused start asks the lead with the refusal
text and every failed check. Its source is `follow_up_of` (absent on other teams; `state-before-follow-up.json`).
`agent accept <team>` closes an accepting team as done instead: it cancels a running
check job, records `accepted` (`by = "human"`), leaves an open acceptance question unanswered, then closes as a pass
does. A restart re-queues `checking`; a check that cannot queue stays retryable; a team formed without checks has no
`acceptance` and closes as before, even if checks are added later. While a team is accepting, `agent status` ends its line with
`, accepting: checks run` or `, accepting: check <name> <outcome> on <short commit>` (for a failed or timed-out check),
or `, accepting: check outcomes unavailable on <short commit>` when its stage records cannot be read,
lists it in `--running`, shows the newest result of every stage check under each open round's line in `agent status`
and in `agent status <round>`, for example `stages: before_pr_merged build-pdf passed at 1a2b3c4`. A team whose
acceptance is still pending while its items are worked on is not shown as accepting. A task file's own closing checks
look like this:

```text
1. Fix the typo
[ ] 1.1 Fix the README typo
    Correct the typo in the title.

## Acceptance
- docs-build: make docs
- links: sh tools/check-links.sh
```

They run after the rules file's `before_task_closes` checks, in the order written, with the default timeout and
`on_fail = "ask_human"`. Their failure keeps the team accepting and asks the lead in its questions file like any other
`ask_human` closing check; `agent run` refuses a section when `task_checks = false` or when a name is already used by
the rules file's `before_task_closes`, and the parser refuses two task checks with the same name. An empty section is
still a section: it is refused when `task_checks = false` and makes the team accept at its end. A task list stored
before the section existed has no such checks and reads as before.

The `before_task_starts` checks run when you start a task with `agent run`, on the tip of the local base branch, in a
verification checkout under the gate's sandbox, before any team, worktree, branch, bus team or state entry is created.
Every check runs in order. When all pass, the team starts from that base tip and the results are recorded in
`records/<lead>/stages.json` and `tasks/<lead>/stage-<n>.log` like the other stages. A failed or timed-out check refuses
`agent run` with exit 1, naming the check, its outcome, the short commit, the exit code and the last 30 lines of its
output; what the check wrote is removed and nothing is left behind. The daemon keeps answering other requests while the
checks run, and a run waiting for its checks holds its formed team, task and round IDs so another `agent run` draws
different ones. Without `before_task_starts` checks `agent run` is as before.

```text
$ agent run claude-1 "Fix the typo in the README."
agent: the daemon refused the request: check build of before_task_starts failed on 26b65de (exit 3): error: broken link
```

A check with `wait = true` holds the team instead of refusing `agent run`: the team is created, its tasks stay
`queued`, and one notification names the check, its outcome and the log path of its output
(`tasks/<lead>/stage-<n>.log`). The failed checks run again every `retry_minutes` on origin's base tip; when they
pass the hold is removed and the tasks start, and a failed try moves `next_try` by the same span, also across a
restart. For example:

```toml
[repo.stages]
retry_minutes = 10
before_task_starts = [
  { name = "board", run = ["sh", "tools/board-free.sh"], wait = true },
]
```

The `before_pr_published` checks run inside every gate, after the repository's gate command passed and in the
same verification checkout, each with its own `timeout_minutes`. Each check's output is appended to the gate log
after the line `== before_pr_published check <name> ==`. The first failed or timed-out check ends the gate: the
gate is recorded as failed (with that exit code) or timed out, the failed check is named in its summary
(`failed in before_pr_published check spell (exit 3) at 26b65de`), and the later checks do not run. A gate asked
again with other checks is not reused.

The `after_pr_merged` checks run right after the harness merges a pull request, on the merge commit, in one
verification checkout of their own, with the gate's sandbox and each check's own `timeout_minutes`. The output of
each check is in `tasks/<lead>/stage-<n>.log` (`<n>` counts from 1 for each task), and every finished check is
recorded in `records/<lead>/stages.json` with its stage, its name, the commit it judged, its outcome (`passed`,
`failed` or `timed_out`), its exit code (absent when the check timed out), the file with its output and the time it
finished; a check that has a record at the same commit is not run again, and a daemon restart re-queues the checks of
a merge in the last 24 hours that lack a record. On a restart the merge commit comes from the team's recorded merge
receipt first, so a squash merge with a recorded receipt is recovered without the history or a GitHub lookup; old
records without a receipt keep the history and two-parent base-merge fallbacks. Every recorded check is also logged as the event
`stage_check_finished` (`info` when it passed, `warn` otherwise) with the team, the task, its stage, its name, the
commit it judged, its outcome, its exit code and its log file, so `agent log` and the history show it. A failed or
timed-out check is told to the human once, in a notification naming the check, the pull request and the team; the merge stays as it is and nothing
is undone. A check with `on_fail = "ask_human"` asks instead: the lead gets a question in its questions file, with the
failed checks, the pull request and the commit, and the answers are `a)` run the failed checks again, `b)` nothing to
do, `c) <text>` (answered `c <text>`) starts a follow-up team whose task list is the text. A rerun replaces the failed record when it passes, and the question is then gone; `b)` drops the question. While the
lead is busy, or another question of the lead is open, the failure waits in `after-merge-questions.json` (see
[`docs/state.md`](docs/state.md)) and is asked when the lead rests, so that failures of several merges are all kept, also
across a restart. A `follow_up_task` check starts a follow-up team at once, with the file named by its `follow_up` key as the task list, the pull request and the last 30 lines of the check's output in the brief, and the same agents as the team that merged the pull request. The merged round and that team are not changed; the human is told once that the follow-up started. One follow-up starts per team, check and merge commit, also after a restart and after its team is removed. A follow-up that cannot start (the file cannot be read, its list is invalid) becomes a question of the lead, with the refusal written in it, and is asked when the lead rests. A refusal that meets a question already asked is told to the human at once and again with the answer (`a`, `b` or `c`); one that meets an answered question is told as settled: that question is not asked again, and the refusal is kept with it. The follow-up team's own `follow_up_task` checks ask the lead instead of starting another team. The answer `c <text>` to the after-merge question starts a follow-up team whose task list is the text (one item `1.1` when the text has no items), with the same brief; a restart before the team is created starts it again, and a restart after it starts none. The source team keeps the key of each follow-up it started, so that also a removed follow-up team is not started again. A repository that lists no `after_pr_merged` check merges as before. The `after_pr_published` checks run
on each pushed tip, the merge waits for them at the approved tip, and a failed check sends the round to a fix pass.
At the fix-pass limit the lead asks you a stage question in its questions file: `a` allows the merge for all items of the
pull request, any other answer refuses it, which renews the fix-pass limit once and sends the items back with the checks' output. The question
survives a restart (`records/<lead>/stage-questions.json`). Without an answer the merge waits, logged once per stage and tip as `checks_decided`
(`outcome = "stage_limit_held"`). The `before_pr_merged` checks run on the commit that is about to be merged: on the
gated head of a per-item team (the current base merged into the branch, which is pushed and merged only once the checks
have passed on it) and on the approved head of an integration team. The merge waits until every check of the stage has a
record at that commit; a failed or timed-out check stops the merge and sends the items back to a fix pass with the
checks' output as the finding, and at the fix-pass limit the lead asks you the same stage question as for
`after_pr_published`, and without an answer the merge waits.

In `[repo.prompts]`, `developer_rules` and `reviewer_rules` are bare file names under `rules/<repo>/`. The developer
text replaces the built-in developer rules for the repository's developer roles, investigators and security checker;
the reviewer text replaces the built-in review rules for its reviewers. The texts are passed through verbatim, never
rendered as templates; the daemon copies them to `run-config/rules/<repo>/` at its start and refuses to start when a
named file is missing or not UTF-8; repositories without the table keep the built-in texts.

**What stays in `agents.toml`.** Everything about the machine: agents, investigators, accounts and their limits,
tiers, programs and binaries, disk, snapshots, history, log, web, control, sandbox, verify, build, git identity,
GitHub, notifications, questions, language and watchdog, and the machine-wide keys of the project sections: the
agent and investigator lists `[replacement] agents` and `[security] agents`; the pool judgement `[workers] judge_last`
and `poor_percent`; the provider-retry limits `[replacement] limit_retries` and `limit_wait_minutes`; the account
limits `[limits] quota_pause_minutes`, `rate_limit_pause_minutes`, `tail_lines`, `runs_per_agent` and `runs_per_worker`;
and the per-run resource limits `run_memory_max_mib`, `run_cpu_percent` and `run_tasks_max`. A rules file that sets
one of them is refused; it is not ignored.

**How the two files combine.** The effective configuration of a repository is `agents.toml` with the repository's
rules laid over it key by key: a key set in the rules file replaces the same key of `agents.toml`, tables merge, and
an array replaces the old array whole. The `[repo]` table is laid over `[repos.<repo>]` in the global configuration
too, so every reader of a repository's entry sees the project's values. The result is parsed and checked by the same
rules as `agents.toml`, so every bound and every refusal of a value holds for a rules file as well. A repository
without a rules file keeps the values of `agents.toml`.

**Refusals.** A rules file is checked strictly when the daemon starts. The daemon does not start when the file is not
valid TOML, when its name matches no `[repos.<repo>]` table of `agents.toml`, when it has an unknown section or key,
when it sets a machine-wide section or key, when a `[repo]` key is also set in `[repos.<repo>]` of `agents.toml`
("set in two places"), or when a value is out of bounds. The message names the file and the key; for example:

```text
"/home/you/agents/rules/team-agents.toml" is not a valid configuration: rules/team-agents.toml sets [limits] runs_per_agent, which is machine-wide
```

**When it is read.** At the daemon's start, together with `agents.toml`; a change takes effect when the daemon is
restarted. The daemon copies each rules file to `run-config/rules/<repo>.toml` and the rules texts to
`run-config/rules/<repo>/` for the commands that run inside an agent's run (`guard-commit`, `_delegation-check`), so
an edit of the live file cannot take them away; do not edit those copies. In a sandboxed run in `writes` or `full`
mode the agent cannot create, change or remove any file under `rules/` or `run-config/rules/`, even when
`[sandbox] extra_writable` names them; in `full` mode it can read the copies under `run-config/rules/`, but not
`rules/`.

The `[repo]` keys take effect through the global configuration. The `[repo] build_dirs` key takes effect in the
worktree cleanup of that repository's tasks (when a round closes and on low disk); `[plan] check_refuse` takes effect
in `_delegation-check` for a plan in that repository's worktree; the `[review]`, `[merge]`, `[publish]`, `[findings]`
and project keys of `[security]` (`check`, `paths` and `document`) take effect in daemon decisions for that
repository's teams; and the `[limits]` project keys, `[restart] session` and `[session] max_context` take effect for
the repository's teams, tasks and runs (rounds, lead shifts, idle teams and runs, wake-ups, shares, turn limits,
restarts, session bounds, `max_turns`, and the dashboard and `agent status` lead-shift display). The project keys of
`[plan]`, `[split]`, `[workers]`, `[replacement]`, `[commit_reminder]`, `[serena]` and `[investigations]` are read for
the repository a decision is made for: the checklist wait, the pool wait and the workers' run bound of its team, its
automatic worker steps and gate triage, its replacement policy and plan bounces, its split limits, its reminders and
the answer deadline of its investigations. Security checker selection from `[security] agents` stays machine-wide,
and a repository without a rules file keeps the global defaults in `agents.toml`.

**`AGENTS_PROMPTS_DIR`.** An optional absolute path to the directory of the prompt files, read by `agent daemon`,
`agent guard-commit` and `agent checkpoints`. When unset or empty, it defaults to `$AGENTS_HOME/prompts`; a relative
path is refused. For the daemon, `--prompts-dir <DIR>` takes precedence over `AGENTS_PROMPTS_DIR`. The daemon puts
the prompts directory it uses into every run's environment as `AGENTS_PROMPTS_DIR`, so runs and their in-run hooks
(`agent guard-commit`) inherit the same prompts directory as their daemon.

`[limits] share_answer_minutes` (default `60`; `0` gives no deadline) is the time a member has to answer a share of an item; see [Shares of an item](#shares-of-an-item).

**Accounts.** `[accounts.NAME]` of `agents.toml` (an `owner`, optional `env`), `[account_env.NAME]` of `secrets.toml` and
`account = "NAME"` of an agent or an investigator describe more than one subscription or key. A run of an agent with an account gets
the account's variables in its environment, over `[agent_env]` (the daemon's environment, `[agent_env]`, the account's
`env`, the account's secrets: the later wins); the quota of an account is its agents' together: see "The pause of an account" below. A session belongs to its account: when the account of an agent changes while its task is open (a changed `account = "NAME"`, read at the next start of the daemon), the next run does not resume the old session but starts a new one from the briefing of `agent renew`, with the reason `account_changed`, and no renewal is counted (an investigator, which works for no round, is told the same in a note of its prompt, with the plan its session before saved in its worktree). An agent with an account is named `<owner>-…`; an account that no agent names, an
agent that names a missing account, a name without its owner, a variable set in both `env` and `[account_env.NAME]`
and an `[account_env.NAME]` without an account are refused when the home is loaded, naming the
account and never a value; the values of `[account_env.NAME]` are cut from `agent debug` bundles and the history.
Files without accounts load as before. See [`docs/configuration.md`](docs/configuration.md), `[accounts.NAME]`. To attach
another Anthropic or OpenAI subscription step by step, see [`docs/accounts.md`](docs/accounts.md).

**The pause of an account.** When the provider refuses a run of an agent that has an account — an exhausted quota or a rate
limit — the daemon pauses the account: every queued task of every agent of the account that a team's own agent works on, and the
task of the refused run, is paused until the same moment (the reset the provider named, or `[limits] quota_pause_minutes` / `rate_limit_pause_minutes`),
without a run of its own, and you get one notification, `Account NAME is paused until ...`, that names the account's agents.
No run of the account starts while the pause lasts, also not one of a task started after it: it waits queued. The queued
tasks of its workers, reviewers and investigators are not paused and not counted in the notification: they wait in the
queue, not failed, and start when the pause ends. A run of the
account that is going finishes; if it is refused too, its task is paused until the same reset, without another notification. At
the reset the paused tasks are queued again. Another account — also another account of the same owner — and agents without an
account are not touched. `agent status` shows a line per paused account: `account comp-claude paused until 15:30 (quota)` (the
date too when the reset is more than a day away). The pause is in `state.json` (`accounts`, `account_held_tasks`): a restart of
the daemon keeps it and its reset. The pause and its end are `decision_taken` records with `decision` `account`
([`docs/log.md`](docs/log.md)). The refused agents themselves are kept out of new tasks, reviews and takeovers until the same
reset (`agent status`: `refused by their provider, kept out of new tasks, reviews and takeovers: …`, in `state.json`
`refused_agents`). When you fix the cause before it — you raise a monthly spending limit the provider named as reached —
run `agent unhold <account>` (or `agent unhold <agent>` for one agent): the agents take new runs at once. It is a
`control_used` record with `action` `unhold`.

**The readings of the limits.** Claude Code 2.1 writes `rate_limit_event` records that tell how much of the five-hour and of the
seven-day window of the login is used and when each resets. At the end of each run the daemon keeps the newest reading of each
window with the account of the agent that ran, or with the agent itself when it has no account, and `agent status` shows it, one
line per owner, after the lines of the pauses. Each line has both windows, the five-hour one first, and a dash for a window
without a live reading: `comp-claude: 5h 62% (resets 15:30, read 3 min ago), 7d 41% (resets 2026-12-01 09:05, read 3 min ago)`.
Every account of `agents.toml` has a line, with or without a reading (`comp-claude: 5h —, 7d —`), in the order of the names;
then each agent or investigator without an account that has a reading. A reading of an owner that `agents.toml` no longer
names (an agent renamed when an account was added, say) is not shown, and neither is the reading of an agent that now has an
account; the reading stays in `state.json` until its window resets. Without `agents.toml` every owner with a live reading is
shown. The age is the time since the run ended; the reset shows its date when it is a day or more away.

`agent status --accounts` prints those lines alone: the paused accounts and the readings, with no version, team or refused
agent, and `no account or limit reading` when there is none. It reads `agents.toml` and `state.json` of `AGENTS_HOME` and
does not ask the daemon. It conflicts with a team, a task or a round, `--running`, `--task`, `--investigators` and `--json`:
```text
$ agent status --accounts
test-claude: 5h 12% (resets 18:30, read 3 min ago), 7d 28% (resets 2026-12-04 20:00, read 3 min ago)
codex-1: 5h —, 7d 94% (resets 2026-12-03 08:56, read 20 min ago)
```

A reading is dropped when its window has reset, and
a restart of the daemon keeps the others (`limit_readings` of `state.json`, [`docs/state.md`](docs/state.md)). A CLI that writes
no such record, or a record of another shape, gives no reading and no error. Codex does not write them to its stream: after a
Codex run the daemon reads the last reading of its session file, `sessions/YYYY/MM/DD/rollout-…-<session>.jsonl` in the Codex
home of the run (its `CODEX_HOME` from the run's environment, the account's or the agent's `env`, else `~/.codex`), in the
directories of the day the run ended and the seven days before it: Codex files a session under the day it started. A reading only informs: it pauses nothing and holds no run.

While an account is paused, **no agent of it is picked**: not an investigator for a review or for an investigation, not a
replacement for a task that waits or whose agent is changed, not a worker for a request. They are chosen among the agents
of accounts that are not paused and agents without an account; when every agent that could be picked is of a paused
account, the review, the hand-over or the request waits in the queue, not failed, and goes on at the reset.
The same holds for `[replacement] mode = "lead"` (and `auto` with no agent listed): a member's work whose ladder is
exhausted is not given to a lead of a paused account; the member's task is paused until the reset and goes on then, also after a restart of the daemon.

An agent that runs with an account is written with it in brackets on its task line in `agent status`
(`comp-claude-1 [comp-claude]`), also in the tasks of `agent status <round>`; the line of an agent without an account is
as it always was. The account comes from
`agents.toml` as it is when you ask, not from the name of the agent.

`max_runs` in `[accounts.NAME]` limits the runs of an account: the runs of all its agents and investigators, over all teams,
are counted together, and a queued task whose account has its `max_runs` going waits in the queue — it is not failed — and
starts when one of those runs ends; a request for a worker waits in the same way when every pool worker that could take it
has an account with its `max_runs` going. `agent status` says it: `queued, waiting for account comp-claude (1/1 runs)`. The command
counts the runs the state file shows; the runs of pool workers that only the daemon holds are not in that count, so the line
may be missing while the daemon already holds the task back. `max_runs = 0` is refused; without the key there is no limit. The
wait is a `decision_taken` record with `decision` `account_slot` and `result` `wait` ([`docs/log.md`](docs/log.md)).

`hold_at` in `[accounts.NAME]` (a number from 0 to 1, optional) stops the account before its limit is reached: when the newest
reading of a window of the account (`agent status` shows them) is at or above it, no new run of any agent of the account
starts until that window resets. The runs going finish, queued tasks wait and start by themselves at the reset, nothing fails,
and `agent status` says such a task's state as `paused due to comp-claude's 5h hold until 15:30` (without the window when
only the recorded hold is known), and no agent of the account is picked as a replacement, an investigator or a worker meanwhile. You get one notification when
the hold begins (`Account comp-claude is held until 15:30`). The daemon records the hold in `state.json` when it begins, so a later reading
below the threshold does not end it before the reset, and it survives a restart of the daemon without a second notification. A value outside 0 to 1 is refused when the configuration is loaded. The log has a
`decision_taken` record with `decision` `account_held` when a hold begins and `account_released` when it ends.

A member, a lead or a solo task waiting for an account that is held or paused until later than `[replacement] limit_wait_minutes` from now is handed over in the same way as a task its provider refused: to a free agent from `[replacement] agents`, the normal agents or the investigators, never one of the same account, in the same worktree and with a briefing. When no agent is free, the task keeps waiting and the harness tries again every ten minutes.

[`examples/notify/`](examples/notify/) has scripts for `notifications.command`.

A message an agent sends to `human` with the bus's `send` tool is a notification: the daemon reads the bus's message
log at every look, and each message to `human` becomes one notification, `Message from <agent> (<team>)` and its text,
cut to 2000 characters with `…` at the end when it is longer. The daemon keeps how far it has read in `state.json`
(`human_messages_cursor`), so a restart does not send a message again, and messages written before the daemon
knew the cursor are not sent. The bus writes no team for a message to `human`, so `<team>` is the only open team the
sender is in (empty when it is in none or in several). A notification the notification directory refuses (for instance
more than 100 in one second) is sent at the next look, in order, and the ones before it are not sent again.

## Shared devices

`[resources.NAME]` of a rules file declares a shared device that only the harness reaches: `devices` (1 to 8 absolute
paths, no `..`), `hold_minutes` (1 to 240, default 30, the longest a single holder keeps the device before the daemon
stops its command) and `wait_minutes` (1 to 1440, default 60, the longest a caller waits in line before it is
refused); the key reference is in [`docs/configuration.md`](docs/configuration.md#project-rules). A device path that
cannot be read when the daemon starts is logged as `resource_device_missing`, and the resource is unusable until the
path exists. The lock of a resource lives in the daemon's memory, one holder at a time and the other callers in line
in the order they asked; a restart of the daemon frees every lock.

`agent resource run <name> -- <command…>` runs a command in the caller's task worktree with the device of `<name>`
held for that task. The daemon gives the lock when the resource is free and queues the caller in first-come order
otherwise; a task that already holds or waits for `<name>` is refused. When the task runs under a sandbox, the daemon
derives `AGENTS_HOME/resources/<task>-<n>.json` from its daemon-owned copy of the run's sandbox rules plus the device
paths as writable and wraps the command with `agent sandbox-exec`; when the task's sandbox mode is `off`, the command
runs directly under the lock without a sandbox. Output is written to `tasks/<task>/resource-<n>.log`, and the CLI
prints the log's tail (the last 60 lines) and exits with the command's exit code, `124` when stopped at
`hold_minutes`, or `75` when refused (undeclared or unusable resource, wait past `wait_minutes`, own-task refusal, or
already held/waiting). The daemon releases the lock and records `resource_released` when the command ends, the caller
disconnects, or the daemon stops.

`agent status` adds one line per declared resource after the teams: `resource rp2350: free`,
`resource rp2350: held by <task> (<what>) since <time>, <n> waiting`, or
`resource rp2350: unusable, /dev/ttyACM0 is missing` for a device path that cannot be read; `agent status --devices`
(and `--json`, one object `{"resources": [...]}`) prints these lines alone. Each lock lifecycle transition is recorded
in daemon history: `resource_acquired` (`info`, with `resource`, `task`, and `command` or stage `check`), `resource_released` (`info`, with
`resource`, `task`, `held_seconds`), and `resource_wait_refused` (`warn`, with `resource`, `task`, `wait_minutes`).
A stage check with `needs = [...]` takes its locks in ascending resource-name order in the stage lane, adds their device paths to its verification sandbox, runs bounded by the shorter of `timeout_minutes` and the shortest `hold_minutes`, records `timed_out` past `wait_minutes`, and releases the locks after.

## Usage

```
agent daemon                          runs the daemon: the owner of the state and of every model run
agent run <agent> "task"              a solo task on the repository the current directory is in
agent run <agents...> -f tasks.md     a team: one agent is a task of its own, more are a team
          [--coordinator NAME] [--short-desc TEXT] [--no-merge] [--allow-unpushed-base]
agent run --check -f tasks.md         checks a task list without starting a team or needing a daemon
agent status [--running] [--task]     the teams, their rounds, their tasks and a count of their tasks;
                                      --running: teams with open rounds or tasks running or waiting for human answers, with their workers;
                                      --task: every task with its plan, the parts of a split and the shares of each item
agent status <team|task|round>        one team, task or round; a task ends with the context of its last run
agent status --accounts               the paused accounts and the rate-limit readings
agent status --investigators          what every investigator does now
agent status --json                   the teams as one JSON array, a round with its stage results in its entry
agent status --devices [--json]         only the shared devices: one line each, or with --json the object {"resources": [...]}
agent answer <task> [-f <file>]       answers the questions of a task; it goes on with the answers
agent say <task|team> <words...>      a message to a task or a team, through the bus
agent room [--since M-n] [--follow]   read recent entries in the supervision room
agent room post "text" [--reply-to M-n] [--request ID]  add an entry to the supervision room; a fresh request id per call, exit 75 if not confirmed
agent room pass "reason"              pass the turn in the supervision room
agent say --to-supervisor [NAME] "text"  send a message to a supervisor
agent stop | pause | unpause | resume <task|team>
agent add <round> <agent>             adds a free agent to the team that owns an open round
agent remove <team> [--force]         takes a team out: unmerged branches bundled, pull requests closed, files deleted
agent accept <team>                   closes an accepting team as done, as if its checks had passed
agent unhold <agent|account>          lifts a provider's hold of an agent, or of every agent of an account, at once
agent gate [task]                     runs the repository's gate for a task and records its result
agent log [--round R | --team T]      the story of a round or a team from the history, or the daemon's log rows
          [--task|--run|--agent|--level|--event|--supervisor NAME|--since|--until|--grep|-n|-f] [--json] [--utc]
agent log --reminders [--days N]      how often each agent was reminded and how it followed
agent log --models [--days N]         per agent and role: delivery, time per item, tokens and problems
agent log --calls [--task|--run|--since|--until|-n|-f] [--json] [--utc]   the git, agentbus and GitHub calls of the daemon
agent log --stats                     the size and the tables of the history
agent debug --team T | --round R | --task K   a diagnostic bundle with a summary that names what is wrong
agent restart-check                   what a restart of the daemon would cut now: runs, pool workers,
                                      gates and merges the harness owes; exit 75 when something, 0 when nothing,
                                      1 when the daemon does not answer
agent hostctl status --config FILE   the daemon of the AGENTS_HOME that FILE (hostctl.toml) names: its versions and
                                      what a restart would cut now; 0 when it answers or is busy, 1 when it is silent
agent hostctl serve --config FILE    the host service on its private socket, in the foreground
agent hostctl notify --config FILE --title T --text X
                                      sends a notification to the service: 0 when it is done, 75 when the hourly limit
                                      or another request in the service refuses it, 1 when it failed
                                      (`--socket PATH` overrides the socket)
agent hostctl restart --config FILE [--force]
                                      restarts the daemon's units once no blocker would be cut, or at once when the
                                      daemon does not answer: 0 when done, 75 when refused for now, 1 when it failed
                                      (`--force` only when `allow_force` is set; `--socket PATH` overrides the socket)
agent hostctl rebuild --config FILE [--force]
                                      the image of origin/main built and tagged, the daemon restarted on it,
                                      old images pruned: 0 when done, 75 when refused for now (no origin in FILE, origin/main
                                      moved three times while the restart waited, or another request runs), 1 when it
                                      failed (`--force` restarts at once after the build, only when `allow_force` is
                                      set; `--socket PATH` overrides the socket)
```

`agent <command> --help` has the options of each. Two commands are hidden, for the harness itself:
`agent guard-commit` (the `commit-msg` hook of the runs) and `agent _delegation-check` (called by `agentbus` when an
agent delegates a step). The next section describes what the daemon does, by topic.

`agent run --check -f FILE` validates a task list file with the same rules `agent run` applies before starting a team
(parsing, suspect item lines, `Worker steps:` blocks, and `Produces:` lines), without starting anything and without
needing a running daemon. On success it prints `task list ok: N features, M items` and exits 0; on failure it prints
the error and exits 1.

### A task list produced by an item

An item may declare that it writes a task list of its own: a line `Produces: task-list PATH` in its section of the
team's task list names the file it produces. The daemon checks that produced list twice, both with the same rules as
`agent run` — before a review, when it reads `PATH` from the round's tip commit, and again when the item's pull request
is merged, when it reads the list at the merge commit. After the merge it asks the human of the producing team, in the
questions file of its lead, whether to start the produced list as a new team; the verdicts are `a` (the recommended
agents of the producing team), `run: <agent> ...` (other agents) or `b` (the list stays in the repository). Answering
`a` or `run:` starts the produced list as a new team with those agents; `b` leaves the list in the repository.

When a task-list item declares `Produces: task-list PATH`, the daemon reads `PATH` from the round's tip commit before
requesting a review — even when `[repo.checks]` is not configured — and checks it with the same `agent run` rules. If
the file is missing or refused, the round is sent back to its lead with the missing path or refusal error (at most once
per tip, persisted in `records/<task>/produced-sent-back.json` across daemon restarts and cleared on publication) and
logged as `checks_decided` with outcome `sent_back` and reason `produced_list`. If the lead finishes again on the same
broken tip, the daemon holds the round and notifies the human directly with the failure reason instead of sending the
tip back a second time. Rounds without `Produces:` are not read and are unchanged.
The sidecar file `records/<task>/produced-lists.json` (beside `after-merge-questions.json`) is persisted atomically by `StateStore::save_produced_list_questions`, `load_produced_list_questions`, and `remove_produced_list_questions` (removed when empty), storing `ProducedListQuestion` records (`number`, `team`, `item`, `pr`, optional `commit` and validated `RepoPath` `path` — `null` when unavailable, such as a merge receipt without a commit or an unparseable `Produces:` line; missing fields are also accepted when loading — tagged `outcome`: `valid` with `text`, `AgentList` `recommended`, and `state` in `deferred`, `waiting`, `start` with `AgentList` `agents`, or `dismissed`; or `broken` with `error` and `state` in `deferred`, `waiting`, or `dismissed`; `start` (`ProducedListStart`: `idle` when omitted/default, `reserved` with `team`, or `started` with `team`); and optional `refusal` text, omitted when `None`, so earlier `produced-lists.json` files remain readable). The catalogued prompt `prompts/harness/team/produced-list-question.md` (`TeamPrompt::NoticeProducedListQuestion`) and the verdict parser (`produced_list_answer` / `ProducedListAnswer`) and `QuestionsFile` validation accept `a` (recommended agents), `run: <agent> ...` (named agents), or `b` (do not start; list stays in the repository) for valid questions, while broken produced-list questions accept only `b`. These types, prompt, parser, and sidecar storage are wired into the daemon's post-merge lifecycle: when a pull request of an item that declares `Produces:` is merged, by the harness or by the human, the daemon reads the produced task list at the merge commit and checks it with the same `agent run` rules, and it asks the human in the questions file of the lead of the producing team when that lead rests and has no other question open; the questions of the other items wait in the sidecar until then. The question names the item, the pull request and the produced file, and shows the list's short description, its features and items, and the roster of the producing team (coordinator first) as the recommended agents; the answer is `a` (the recommended agents), `run: <agent> ...` (other agents) or `b` (the list stays in the repository). A list that fails the check at the merge commit is broken: its question offers only `b` and says why the check failed, and an answer of `a` to it is refused. A saved answer whose verdict the question does not take is told to the human once, with the verdict to write, and not again; an answer that a run of the team wrote itself is not taken, as for every other question the harness asks. While a question is open or an approved `start` is not yet `started`, the producing team stays open. Answering `a` starts the produced list as a new team (not a follow-up) with the recommended agents, `run: <agent> ...` starts it with those agents (choosing the list's `Coordinator:` line or the first agent when starting multiple agents), and `b` starts nothing and closes the question. Before starting, the daemon fetches the repository's base branch from `origin` (when a base branch and `origin` remote are configured) and starts the new team at `origin/<base>` when that contains the merge commit and at the merge commit otherwise (including when no base branch or `origin` remote is configured); only a failed remote discovery, fetch, `rev-parse`, or ancestry comparison refuses the start. When a start is refused (unknown or held agent, too few investigators, refused base, or git error), `start` resets to `idle`, the refusal text is persisted in `refusal`, the question is re-asked with the refusal text and the same verdicts (surviving restarts even when deferred), and the producing team stays open until answered. Right before saving the new team to `state.json`, the daemon persists `start = reserved { team }` in `produced-lists.json`, and once the start completes it records `start = started { team }`. On daemon restart, `produced-lists.json` is recovered: a waiting question stays asked, a question answered while the daemon was down is settled, a deferred question is asked (including any persisted `refusal`), and an approved `start` that is not yet `started` either settles `started` from `reserved` if that exact team exists in `state.json` (avoiding both duplicate starts and claiming unrelated teams) or resets a stale `reserved` to `idle` and retries the start.

`agent run` starts a team even when one of its agents works in another open team, and after the tasks it prints a line
for each such agent: `  codex-1 is also in the open team team-20261119-165451-kfek (task task-20261119-165451-uv0g): its
messages there do not reach this team`.

After the tasks, `agent run` prints a line for each round the team starts with; a round an agent opens after the team
started is not listed.

`agent run` fetches the configured base branch from `origin` before creating a team, task directory or
worktree. If the local base has unpublished commits, it refuses with their count and the first commit's short ID
and subject. Push those commits, or review and manually run `git reset --hard origin/<base>` before trying again
(the reset discards local changes). Fetch errors also refuse the start. A base behind origin keeps the existing
behavior: the initial worktree starts from the local base. Repositories without `origin` keep their existing behavior.

Use `agent run --allow-unpushed-base <agents...> "task"` to explicitly start with unpublished base commits.
The CLI prints the count and first commit; the team retains that evidence across daemon restarts, and the harness
adds it under `## Unpushed base` in every pull request description. The flag does not bypass a failed fetch.
Older clients and saved teams grant no such permission.

With `[repo.stages] before_task_starts` checks in the repository's rules file, `agent run` runs them on the local base
tip before creating anything. A failed or timed-out check refuses the run with exit 1, prints the check's name and the
last lines of its output, and leaves no team, worktree, branch or task directory; a check with `wait = true` holds the
team instead and retries every `retry_minutes` until it passes. See [`[repo.stages]`](#rules-of-a-project) for examples.

## The dashboard

Build the dashboard with `cargo build --release -p agent-web` and install the binary where your user runs it.
Point it at the same home as the daemon:

```sh
AGENTS_HOME="$HOME/agents-rs" agent-web serve
tailscale serve --bg 8787
```

`agent-web` without a command prints help; `--help` and `--version` remain available.
The server reads `agents.toml` from `AGENTS_HOME` and listens on `[web] listen`
(default `127.0.0.1:8787`, loopback only, nonzero port). A missing home or invalid configuration stops startup.
It runs independently of the daemon and never writes in the home or uses the daemon socket.
For a user service, copy `config/systemd/agent-web.service` beside the daemon's unit, edit its binary path
and `AGENTS_HOME`, then enable it with `systemctl --user enable --now agent-web`.

The main page shows the gauges and, under `Teams now`, one block per open team with three bordered tables: the team
(repository, autopilot ON/OFF, counts of pending, in progress, in review, approved and done items, and the task), its
open rounds (item, state, pull request, and start), and its tasks (role, agent, and status; a stopped or waiting task
shows why after its state, in the same words as `agent status`; for a running task, its current command cut to 50
characters). Running tasks come first, then the others by when their last run ended, newest first. Each role has its own colour (coordinator purple, member teal, worker grey, reviewer pink, investigator indigo); a waiting task is orange and a task with questions yellow. The team page's People table uses the same order and colours. It refreshes itself.
Teams now also shows `worker (pool)` tasks from history while running and for two hours after they end, with model links, status and an empty Doing cell.
Worker task rows on Teams now, team, round and task pages also show the request's step (or `request #N`) and its rating, such as `not rated yet`, `used`, `corrected` or `discarded`. The bus is read once per page; the dashboard reads `bus/state.json` of the home directly, without invoking `agentbus`, and a missing or unreadable snapshot keeps the history rows and adds `pool: the bus cannot be read (<reason>)`.
Below Teams now, **Pool** lists every agent of `[tiers] workers` in configuration order, linked to its model page, as `free` or `serving <team> (step <x>)` with a team link. Its daily count is the number of worker runs started in the preceding 24 hours, including repeated runs of one task.

The sections that the main page no longer holds are on the page `Activity` (`/activity`), in this order: running now,
current teams, pauses, shifts and model actions. The menu lists `Activity` right after `Dashboard`.

The pages refresh by themselves, without a reload: a change of `state.json` shows within 1–3 s, and the live blocks
reload at least every 2 s. The dot at the top of each page is green while the live connection (`/events`) is open;
it is grey and reads `reconnecting` while the connection is down, and the browser reconnects by itself. If the
watch of `state.json` cannot start, the dashboard writes one warning to its standard error (`journalctl --user -u
agent-web`), with the system's reason, and the pages refresh on the 2 s ticks only. When the service is stopped,
it waits at most 5 seconds for open connections, then closes them.

Every `POST` request must carry a `Tailscale-User-Login` header (set by `tailscale serve`, lowercased)
that is listed in `[web] allowed_logins` and an `Origin` header equal to `https://<Host>` or
`http://<Host>` for the request's `Host` (including its port when present).
A request without a header or with a login not listed answers `403 login <login> may not answer`
(or `403 no Tailscale login`); with an empty list, `403 answering is off: [web] allowed_logins is empty`;
and with another origin, `403 wrong origin`.
`tailscale serve` sets no `Tailscale-User-Login` for a **tagged** device. For those, list tags in `[web] allowed_tags`
(for example `["tag:trusted"]`): a `POST` without a listed login is then let in when the device of the last
`X-Forwarded-For` address (which `tailscale serve` sets) carries one of the tags, as the local tailscaled's whois
names it (the dashboard asks `/var/run/tailscale/tailscaled.sock`, which any local user may read; mount it into the
dashboard's container). The request acts as `<device>@<tag>`, such as `laptop@tag:trusted`, and still needs the
right `Origin`. Refused: `403 no Tailscale login and no tailnet address of the device`, `403 the device of the request
cannot be named: <reason>`, `403 device <name> has none of the tags of [web] allowed_tags`. Anything on this machine
that reaches the loopback port can set these headers itself, as it can set the login header. `GET` requests are not
checked; the menu shows
`signed in as <login>` when the header names an allowed login, else nothing.
`POST /answer/<task>/<number>` currently returns `501 not implemented` after these checks pass;
the answer form and daemon socket client come in the next dashboard item. The dashboard still writes no files.
Keep `[web] listen` on loopback and expose it with `tailscale serve --bg 8787` (replace `8787` with
the configured listen port). Tailscale terminates HTTPS and sets the identity header before forwarding to
the local HTTP server. Add the Tailscale account logins that may answer to `[web] allowed_logins`.

The start page shows the gauges and `Teams now`, and the menu: Dashboard, Activity, Teams, Tasks, Rounds, Models,
Questions, Worktrees, Supervisor, Stats, Instances, Daemon logs, Bus logs and Info. Six entries carry a round blue badge
(hidden at zero, kept visible on the icon when the menu is folded, and refreshed via `/fragment/count/<page>`
on load and `sse:state`): **Teams** counts open teams with at least one running task; **Tasks** counts running
tasks across open teams (workers and reviewers included); **Rounds** counts open rounds of open teams;
**Models** counts distinct agents of those running tasks; **Worktrees** counts worktrees whose task is running;
and **Instances** counts hosts on `/instances` that answer (one today). When `state.json` cannot be read, the five
counts that come from it show `?` (the badge's title says the state cannot be read), never a zero; Instances is
still counted. The Questions badge stays red.

The Supervisor page (`/supervisor`) shows the supervision room the human and the supervisors share
([Supervisors](#supervisors)): the state's open turn, if one is open, shows under a `Turn` heading — the
supervisor whose part it is with its phase (`queued`, or the time its run started), the ID of the newest human
entry in the block's `data-id`, and no room entry stands in for a finished turn; the turn block reloads
independently on `sse:state` (`/fragment/supervisor-turn`). Then every entry of the room,
oldest first, the newest at the bottom: the page opens at the newest entry with the write form under it,
appends only new entries on `sse:state` (by `after=<newest>` cursor, leaving opened entries open) with a
whole-room resync if the cursor is stale or a question's state changes, and brings the view down only when
new entries are appended; a refresh that adds nothing leaves the view where the reader scrolled. Each entry shows its kind (`message`, `action` or `turn`), its author (`human`,
`human (<login>)`, `supervisor <name> (<cli> <model>)` or `daemon`), an `in reply to <n>` mark and a `to <name>` mark
where the entry carries them, the time, and the entry's text rendered as Markdown. What a supervisor runs comes from
its `[supervisors.NAME]` table (`cli` and `model`; the CLI alone without a model); a supervisor no longer configured is
shown as `supervisor <name>`, and so is every supervisor when the configuration does not read. A supervisor's entries
stand out in yellow, the daemon's (proposals, votes, actions) in green, in the light and the dark theme, and the open
turn names its supervisor the same way. The room reads like a messenger: the human's entries sit on its right, the
supervisors', the daemon's and the questions files on its left.
The teams' questions files (the `records/<task>/questions-N.md` the state names, the ones the Questions page lists)
take their place among the entries at the time they were asked, each folded: the line shows `question`, the task and
its team, the number, the first question's title (`+N more` when there are several) and `open` or `answered` — with
the supervisor and the time when the room records that supervisor's answer; the arrow opens the whole file, with its
options, the recommendation and the `**Verdict:**` lines. A supervisor's answer, which the daemon records as the
action `supervisor:<name> answer <task> questions-<n>: accepted` (or the kind of its refusal), is folded the same
way: `supervisor <name> (<cli> <model>) answered question <n> of <task>: <first title>` and the outcome, with the
answered file behind the arrow (only the task and the number when the file cannot be read). Every other action is
shown as its text.
With no supervisor configured the page says `No supervisor is configured.`. The page asks the daemon for itself —
a bounded connect to `agent.sock`, like the answers — so a daemon that is stopped never shows the room without a
word: the page says `The daemon does not answer: the room cannot be read or written now.`, and so does the live
block, so the page recovers on its own when the daemon comes back. A state that does not read while the daemon is
running is reported with its reason, the way every other error page does. The live block also carries the write
form (`POST /supervisor/say`, wrapped so its draft survives the reloads); the room's commands and who may write
are under [the supervisors' room](#the-supervisors-room).

The Stats page (`/stats`) plots the average prompt size per role by local day, in separate character and estimated
token charts. Each chart has a folded table with the daily average, number of runs and longest prompt; hover over
a day to see those values. Missing days have gaps rather than zero values. The GET filters select `days=7`, `14`
(the default), `30` or `all`, a `role` (or `all`) and a `cli` (or `all`), for example
`/stats?days=14&role=coordinator&cli=claude`. The page names its time zone. Estimated tokens are characters / 4;
measured on these prompts, one token is about 4.3 characters. Closed days are cached until the dashboard restarts;
the current day is refreshed at most once every 60 seconds. The page only reads history.

Below the charts per role, one chart shows the input tokens of the first model call, as the CLIs reported them
(`first_context` of a run's usage): per role and day, the average over the runs that have a value. These are measured
tokens, not the estimate above, and they may include the CLI's own system prompt and tools. Runs without a reported
value — a CLI that does not report it, a run still going or one that ended without a model call — are left out; the
table and the hover say how many of the role's runs had a value (`35000 / 2 of 3 runs`). The role and CLI filters
apply to it as well. A run's value is recorded when the run ends, so this chart rereads every day at most once every
60 seconds: a run that crosses midnight gets its value on the day it started.

Below it, the Stats page shows the sections of the prompts: a section starts at a heading of level 1
or 2 (`#` or `##`, outside fenced blocks) and is named by the heading text, cut before ` (` and `: `. A pair of charts
(characters and estimated tokens) shows the eight largest sections of the range — largest by their characters over
the range — each with the average characters per run that holds it; the other sections are folded into "Other", drawn
in grey: the characters of all of them per run that holds at least one of them. A section keeps the colour it has
without the role and CLI filters, so a filter does not recolour it; a section that only a filter brings into the eight
takes a colour none of the others shown keeps. Under it, a card for each of the 24 largest sections, the largest first,
holds its own pair of charts; hover over a day to see its average, the runs that hold the section and its longest. The
role and CLI filters apply to the sections too: they decide which sections are shown, the cards' order and "Other".

Below the charts, the section **Models** has four tables with one row per agent and role: Delivery, Time per item,
Runs and tokens, and Problems (its own and its provider's). A round belongs to its first member, worker or solo run,
or its first coordinator run when it has none of those. It is “delivered alone” when approved or merged without a
handover. The score is delivered-alone items divided by delivered-alone items plus items taken through its fault,
rounded down to a whole percent; the bar shows the same percentage. Times are median minutes over the rounds it
delivered alone. Token and tool-call outcome columns show how many runs reported values, because not every CLI
reports cost, context or outcomes; missing values are shown as —. Provider problems and handovers that are not its
fault never lower the score. The page's filters apply: days select when rounds opened and runs started, and role
and CLI use their recorded ownership or run values. This section rereads all its days at most once every 60 seconds,
so a run ending or a round closing after its start day was cached still appears. Read-only clients can use
`agent_runtime::history::Reader::run_fact_rows_between` for run identity, start time, historical CLI and profile facts;
the existing `run_facts_between` interface and its behaviour remain available.

Pages not built yet return 404 with the menu and `This page comes in a later item`.
Every task state and team activity word is coloured the same on every page: running green, stopped and failed red,
questions and asking orange, done blue, paused yellow, and queued and waiting in the text colour.
The Rounds page (`/rounds`) lists every round of every team: open rounds first, then closed ones, newest first.
It shows fifty rounds a page; `/rounds?page=2` is the next page. Each row gives the round, its item, its team, the
member working on the item, its start, its duration, its pull request and its outcome. `/round/<id>` shows the same
facts with links to the team, and the story of the round as `agent log --round` prints it. A round shows `PR #<n>`
as a link to the pull request on GitHub, with `(draft)` when it is a draft, and `local only` when no pull request delivers it.
When the repository is known, a merged outcome links to its pull request on both pages.
A round also lists its Pool workers with task links; new worker runs belong to the requester’s round and appear in its story, while older rows without a round remain unchanged. The page also says how much of the round's coding time workers did (`Worker time: 8m of 48m (16%)`), as `agent status` does.
The Questions page (`/questions`) lists the questions files of every task of every team that is not closed, and of
the closed teams' files asked in the last seven days. Unanswered files come first, newest first, then the answered
ones, newest first. Each file shows its task (a link to `/task/<id>`), its team, its number, the time it was asked
and its status. A parsed unanswered file offers its options with the recommended choice selected, optional own
answer text and a Submit answer button (Submit answers for several questions). Only an allowed Tailscale login
may submit; answers go through the daemon socket. An accepted answer replaces the form with `Answered by <login> at
<time>.`; a refusal — no answer chosen or typed for a question (422), a file already answered or unknown (409), no
daemon (503), a login that may not answer (403), or the daemon's own refusal — is shown above the button, and
the form keeps what was chosen and typed. The source stays below the form in closed Questions file
details. An unparseable file keeps its preformatted view and an `agent answer <task>` hint; answered files have
closed source details. A file is answered when its last line is the `**ANSWERED**` marker the daemon reads; a file that cannot be read or
is over the size limit is shown as unreadable, and the state decides its status. The Questions entry of the menu
has a red badge with the number of unanswered files; it is hidden at zero and is read when a page loads. On each
`sse:state` event the badge reloads, and so does the list of the page (from `/fragment/questions-list`); a form being
filled in keeps its choices and text across the reload until its file is answered.
`/worktrees` lists every worktree: each directory under `AGENTS_HOME/worktrees/` and each worktree the state names. A row gives
the path, the task (`/task/<id>`), the agent (`/model/<name>`), the team, the branch checked out with a `diff` link to its diff with `main` (`/diff/<task>`) and a `GitHub` link to
GitHub's comparison of the branch with `main` when the repository's origin is on GitHub and has the branch, as the
checkout last fetched it (a detached worktree has no links), the time of the last commit,
the time of the newest file change, the size on disk, and whether the task is closed. A directory that no task names is
marked `orphan`; a named worktree with no directory says `not on disk`. Running tasks come first, then the newest activity.
Sizes and times are measured in the background, one worktree after another, at most every five minutes, and kept in
memory: the page shows the cached size (in `B`, `KiB`, `MiB`, `GiB` or `TiB`, one decimal) and how long ago it was measured, `measuring` until the first measurement is
there, and the kind of failure (`cannot be measured: git took too long`, with no path) when one fails. A file that
disappears while a tree is measured is not counted. The branch is `detached` for a checked-out commit, `none` for a
directory that is no checkout and `unreadable: <reason>` when its `HEAD` cannot be read. The page reads the
directories and their `HEAD` files; the only git commands are two short ones per measurement for the commit time, each
with a time limit of 30 s, and it never writes in the home.

`/diff/<task>` shows what the branch of the task's worktree (`worktrees/<repo>/<task>`) changed since it left `main`:
a heading with the task, the branch and the short commits of `main` and `HEAD`, the output of
`git diff --stat main...HEAD`, then the patch of `git diff --no-color --no-ext-diff main...HEAD` with added lines on
green, removed lines on red, hunk headers on grey and file headers in bold, in a box that scrolls sideways. Each git
command has a time limit of 30 s. A patch over 2 MiB is cut at its last whole line before the limit, and a line below
it says `diff cut at 2 MiB: <N> files changed`. A task id that is not one or a worktree that is not on disk gives a
404 page `no worktree for <task>`, a repository without `main` gives `no branch main in <repo>`. A directory git cannot
read as a checkout (no `.git`, a broken configuration), a worktrees directory that cannot be read, or git that cannot
be run or takes too long gives a 503 page that says which (`git failed`, `a file cannot be read`, `git cannot be run`,
`git took too long`), with no path. Git's output beyond 2 MiB is read and dropped, never kept. The page only reads:
it never fetches, checks out or writes.

`/instances` shows this host, in a list of hosts that holds one entry today: its name, uptime, the load averages, the CPU
use, memory and swap in use, the size of `AGENTS_HOME` and every mounted file system that is not virtual, with its size,
use and free space. The CPU use is the busy share between two readings of `/proc/stat` one second apart, taken by a background task
that starts with the dashboard; the first request after the start waits one second if the task has no interval yet.
Readings five seconds old or older are not paired with a new one. Memory in use is `MemTotal` less `MemAvailable`.
Virtual file systems (`proc`, `sysfs`, `tmpfs`, `overlay`, the cgroup ones, the FUSE views of the desktop such as
`fuse.portal`, and the like), file systems that have no blocks, as `df` leaves them out, and a second mount of the
same device (a source that is a path) are left out; a file system that `statvfs` cannot read says `unreadable`.
`statvfs` runs on a blocking thread of the request, so a network mount that does not answer holds that thread. The size
of `AGENTS_HOME` (a symbolic link is followed) is measured in the background at most every five minutes, like a
worktree's, and says `measuring` until the first measurement is there. The block reloads on every `sse:tick`. The page reads `/proc` and never writes in the home.
The other lists arrive in later items, and so do live views.

The daemon logs page (`/demon-logs`) shows the records of the daemon's own log in `history.db`, newest first, 200 a page. Each
row gives the time, the level (by its colour), the module, the event, the team (a link to `/team/<id>`), the task (a link to
`/task/<id>`) and the message; a record that was repeated shows `×N`. The filter above the table has a level
(`?level=warn` for warnings and errors, `info` for information and above, which is the default, `all` for every level
including `debug`) and a text (`?q=<text>`) that a record must contain in its message, event, module, team or task, without
regard to the case of ASCII letters; `%`, `_` and `\` in it stand for themselves, and a text is cut at 200 characters. The
filter and the page are cut by SQL, so the history is never read as a whole. When a page is full, `Older` links to the next
one (`?before=<smallest id shown>`, with the same filter). The newest page reloads its table on every `sse:tick`, so new
records appear at the top; a page of older records is static. `/fragment/demon-logs` is the table alone. A history that
cannot be read gives one line, `history unavailable: <reason>`, with status 503; a home with no history yet shows no rows.

The bus logs page (`/bus-logs`) lists the messages of the bus of every team that is not closed, and the agentbus log records (`logs/agentbus.jsonl`), newest first, 200 a page with `?page=<n>` for the older ones. A message is listed under its team; a team filter (`?team=<id>`) keeps only one team, and a log record of no team is listed only without a filter. The page reads `bus/messages.jsonl` and the log copy-read, without the bus lock and without writing. Times are shown in the machine's zone; a team links to `/team/<id>` and a member of the team to `/model/<name>`. Only the last 8 MiB of each file is read, so the page stays fast as the files grow; older entries are not reachable. A file that cannot be read, or a line that cannot be decoded, is one error line above the lists; the page itself still answers 200.

The info page (`/info`) shows the versions of the four crates of this build (`agent-web`, `agent-core`, `agent-runtime`
and `agent`; the version of `agent` is read from its manifest when the dashboard is built). The version of the running
daemon is not shown: the daemon writes it to neither `state.json` nor `history.db`. A repository whose checkout git cannot
read (its configuration, its origin or its branches) is one line in its entry, and the other repositories are still
shown; all repositories are asked of GitHub at the same time. Below them is every repository whose worktrees are in
`worktrees/`, one entry per directory there: its path, the size of its `.git`
directory (measured in the background at most every five minutes, `measuring` until the first measurement is there), its
worktrees (`worktrees/<repo>/<task>`: how many, their total size, and each one with its size, then its branch with the same `diff`
and `GitHub` links as on the worktrees page, the largest first; the sizes are the ones the worktrees page measures, so a tree is measured once for both pages, and a worktree not measured
yet is named and left out of the total) and its local branches, the newest last commit first. For each repository the page asks GitHub, with the token of
`secrets.toml` and the API address of `agents.toml`, for its branches and its open pull requests. The answer is kept for
one minute per repository, so a reload within the minute asks nothing. Without a token, with an API address that is not
usable, or when GitHub does not answer, one line says so for that repository and the page still answers 200. The page
reads the disk and never writes in a repository or in the home.

Above `Teams now`, the start page shows five gauges, in this order: **Rounds**, **Teams**, **Tasks**,
**Models** and **Worktrees**. Each is a small speedometer drawn on the server (no script): a grey half circle, a
blue arc and a needle for the share, the number in the middle, then the name and `N of M`; a click opens the page of
the same name. N is the count of that page's menu badge. M, the scale, is never below N: for Rounds, every round of
the teams that are not closed; for Teams, the teams that are not closed; for Tasks, every task of those teams
(members, workers and reviewers, in any state); for Models, the agents plus the investigators of `agents.toml`; for
Worktrees, the worktrees the state names for the tasks of those teams. A scale of 0 leaves the arc empty. When
`agents.toml` cannot be read, the Models gauge says `N of ?` and its title says why. The gauges stand in one row
(two per row on a screen under 600px) and reload from `/fragment/gauges` on each `sse:state`.
The Tasks menu badge and gauge also count running pool-worker tasks from the history of the teams in the state, without counting roster workers twice; unreadable history retains the state counts.

On the Activity page (`/activity`), first **Running now** lists the models at work: one row per running run of a
team that is not closed, ordered by agent name. A row names the agent (linked to `/model/<name>`), its model — or
`<cli>, default model` when `agents.toml` leaves the model to the CLI —, its task (linked to `/task/<id>`), the time
of its newest tool call, and that call whole: a command in full, every line of it, in the black command style; any
other call as `file edit: <path>`, `bus call: <tool> <arguments>` or `tool call: <name> <summary>`; `starting`
before the first call. With nothing running it says `No model is running.` The rows come from the history; when it
cannot be read, a line gives the reason. The section reloads from `/fragment/running-now` on each `sse:tick`.
Unlike `Current model actions` below, the command is never cut.

Current teams appear once each, running first, then asking, waiting, paused and the rest; newest teams
come first inside each group. Closed teams are omitted: every item must be done and every crew task done,
stopped or failed; an itemless team also needs a reported DONE from its lead. Waiting teams remain visible.
Each row links the team and its coordinator task, then shows the newest open round's item and the holder's
first unfinished plan step when its assignment is unambiguous. With no open round, it says waiting, asking
or paused. Plans are read directly from the holder's
worktree `.agent/plan.md`; missing or invalid plans omit the step. Local Git origin configuration supplies
GitHub PR links without network access; unavailable origins leave plain PR labels. Draft labels come from
read-only history, and unavailable history omits that label. A round without a PR says `local only`.
The same block is available at `/fragment/current-teams` and declares `sse:state` refresh; automatic updates
will start when the event stream is added. No daemon socket or file lock is used.

After the current teams, the Activity page lists the current pauses under `Current pauses`: one row per account whose pause
or hold has not ended, and one row per paused task (a member's or a reviewer's) of a team that is not closed. An
account pause reads
`account <name> paused until <time> (quota|rate limit)` and names the agents of the account, each linked to
`/model/<name>`; a hold reads `account <name> held until <time> (hold_at <N>%)`. A paused task names its agent and
team, and why it waits: `account <name> paused until <time>` while its account is paused or held, or `paused by the
human`. The rows of tasks are newest first by
the start of their last run; the rows of accounts have no start and come after them. With nothing paused the
section says `Nothing is paused.`. The section refreshes on each state event, like the teams. A configuration that
cannot be read is said above the rows, with a short reason and without its path; the pauses and holds of the state
are still listed, without the agents of the accounts and without `hold_at`, and a paused task says that its account
is not known.

Below the current pauses, `Current shifts` lists each lead task of an open team (a coordinator or a solo task) that is
not done, stopped or failed, with the time it has worked and its limit — the numbers `agent status` prints after
`shift:` —, for example `1h55m of 2h worked`. Within the last ten minutes of the limit the row also says
`planned: hands over at <time> to <agent>`: the moment the limit is reached if the lead works on without a break, and
the agent the daemon would pick then, skipping the agents whose account is paused or held. It says
`planned: no free agent` when every other agent is busy, paused or held, and `no agent chosen yet` when the daemon
would not hand the task over: the lead's round has no pull request yet, or the lead is paused. At or past the limit
the row says `due now, hands over to <agent>`, `due now, no free agent` or `due now, no agent chosen yet`. The section
refreshes on `sse:tick`, and says `Shifts are off (lead_shift_minutes = 0).` when the limit is 0. Each team's limit
comes from the rules of its repository when it has a rules file. It reads the same
configuration and state as the other blocks: no daemon socket or file lock is used.

Below the shifts, the Activity page lists the current model actions: one row per running run, with its team, round,
item, agent, role, the time and its newest tool call (`command`, `file edit`, `bus call` or `tool call`), and that
call's result. Rows are newest first by that call's time, or by the run's start when it has made no call yet. The
text of the call is cut to 120 characters with `…`. A command is shown after its `command: ` label in a monospace
font, white on black, in both colour schemes. The result is the next step's error as `error: <text>`, `no error`
when the next step is not an error, and `pending` when nothing followed. A run with no call yet shows `starting`.
The agent name links to `/model/<name>` and the time to `/task/<task>#actions`. The block is also at
`/fragment/current-actions`, and it is refreshed when the event stream is added. A home with no open team is not
read from the history, so the page creates no `history.db-wal` or `history.db-shm` file.
If the history cannot be read (a missing, damaged or newer `history.db`, or a stopped read), the block shows
the line `history unavailable` with the reason of the failure under it, and the rest of the page still loads. The
reason names what failed (the file cannot be opened, holds no run yet, was written by a newer version, or a query or
a stored value failed), never the path of the file.

`/teams` lists every team of the state: whether it is open or closed and the status of its busiest member, the counts of
its items by status, its newest open round, its members and when it was created. A team is `closed` when all its items are done and every member is done, stopped or failed; a
team without items is closed when its lead's last run ended with `DONE`. A team that waits for a message stays open.
Each member links to its model page (`/model/<name>`), the open round to `/round/<id>`, and the item counts link to the team's items (`/team/<id>#items`). Open teams come first and
closed teams last; inside each group the team whose busiest member runs, asks, waits or is paused comes first, then
the newest. The times are in the machine's zone: a moment of today is shown as its clock (`HH:MM:SS`), any other
moment in full (`YYYY-MM-DD HH:MM:SS`).
`/team/<id>` shows one team, with the current model actions of that team below it (the block of the Activity page,
refreshed from `/fragment/current-actions?team=<id>`; a team the state does not hold is 404 there): its coordinator, members and workers with their roles, tasks and states, its
reviewers, with each person’s first unfinished task plan step when available. Plans are bounded reads of each task’s
worktree `.agent/plan.md`; missing, unreadable or invalid plans leave that cell empty. The item table shows every item
of the task list with its status, description and pull request (`PR #<n>`), and its rounds with
their state and their pull request: the one that delivers the round, or the one its item carries (`PR #<n>`, or
`local only` when it has none). An item’s number links to the task working on it, or to its newest round.
A pull request links to `https://github.com/<owner>/<repo>/pull/<n>` when the origin of
the lead's worktree is a GitHub repository (otherwise it is plain text), and `(draft)` follows it when the history says
it was opened as a draft. An unknown team ID is 404. The pages only read `state.json`, the origin of the worktree,
`history.db` and task plans; they never lock them.
Below People, a team’s Pool workers table lists all its worker tasks from history, newest first, with task and model links, start and end times and result; the table is absent when there are none.
`/tasks` lists every task of every team that is not closed, with its agent, role, state and last activity. The last
activity is the time the output of the task's runs last changed, read from their output files; `none` is a task whose
runs wrote no output yet, and `unknown` one whose output cannot be read (the page then names no path). Active
tasks come first (running, asking, waiting, paused), then the rest; inside each group the newest activity comes first.
The task list also includes the pool-worker tasks of teams in the state, with their team and the role `worker (pool)`.
`/task/<id>` opens with what the task is (`id="about"`): its short description in bold (the `Short desc:` line of its task list,
or one derived from the brief), the part of the brief before its first `#` heading with a paragraph for each block of
lines and `code` for the text between backticks, and the whole task list in a folded "Whole task list". It then shows its agent, account, team, round, worktree, branch (with a `diff to main` link to `/diff/<id>` when the worktree is on disk, and an `on GitHub` link to the comparison when origin has the branch), worktree size, shift and session, its whole plan with
the state of each step (the first unfinished one is marked `aria-current`), its questions files and its run records
(`id="actions"`), newest first, one hundred a page. The worktree size is the size of the worktree of the newest run, measured in the background as on the worktrees page: `(measuring…)` until the first measurement is done, `(not on disk)` when the directory is gone, `none` for a task that has not run. The older runs are on the next page, `/task/<id>?before=<seq>`;
a `before` that is not a sequence number is answered with 400. Each prompt is folded in a details element. An unknown
task ID is 404. Below the runs, a folded `Log` shows `agent log --task <id> -n 100000 -f`: the newest 100000 lines of the
task's history, then every new line as it is written. Nothing is read until the fold is opened; closing it, or closing the
page, kills the `agent log` it started. At most four logs follow at once in one dashboard: a fifth request is answered with
503 (`too many logs followed, close one`) until one of them closes. The dashboard runs the `agent` next to its own binary,
or `agent` from the search path when there is none there. The pages read `state.json`, the worktree plan and `history.db` (the task's own run records only); they
never lock them.
A pool-worker task absent from the state still has a task page and log: its history supplies the linked team and model, role `worker (pool)`, run times and outcomes, and the same folded Log. Only a task absent from both sources is 404.
On screens at least 1024 pixels wide the menu stays open. Its fold button leaves an icon rail,
and the browser remembers that choice. On smaller screens, use the hamburger in the top bar;
a menu link, a tap on the backdrop or Escape closes it. Rotation reflows the layout without a reload.
The dashboard follows the system's light or dark appearance, respects screen safe areas, and displays
table rows as cards below 640 pixels. Menu controls work independently of htmx.
The header row of every table has its own background colour and a bold font, in the light and the dark scheme.
JavaScript is embedded; assets have versioned URLs and a one-day cache lifetime.

A page that reads the state or the history of the home and cannot (a state file that is not JSON, over the size limit or unreadable, a history that is not a database) answers `503` with the layout and the line `The data of the harness cannot be read`, followed by the reason; the reason names no path. The round story and task history retain this error response. An optional pool-worker history read instead leaves Teams now, the team page, the round page and the task list available with one line, `pool workers: the history cannot be read (<reason>)`, without a local path.

**Models** (`/models`) lists every configured agent and investigator: CLI, model, tier, account, the task it works
on now (a link to `/task/<id>`) and its account's limits line, `5h 62% (resets 15:30:00, read 3 min ago), 7d —`, with a
dash for a window without a live reading. An opencode model without a live reading shows
`pay per use, no 5h/7d windows`. The agents with a run going come first, the others follow in the order of
their names. Each name links to `/model/<name>` (404 for a name the configuration does not have), which shows the
configuration, the account (`max_runs`, `hold_at`, both windows, any pause or hold), the shifts worked by its lead
tasks, its current tasks and its last 20 finished ones, and whether its provider refuses it now. A pool worker's model page also lists its newest 20 history-backed worker tasks, with team links, step and rating. The pages read
`agents.toml`, `secrets.toml` (loaded and validated with the configuration; none of its values is ever shown) and
`state.json`, plus worker history and the pool's bus snapshot on a model page, on every request, and show only the names of the variables an account sets — never
their values and never an agent's `args`. Times are shown as on the other pages, in the machine's time zone:
`YYYY-MM-DD HH:MM:SS`, and `HH:MM:SS` for today. A name that a team page links to but the configuration does not have
answers 404.

For browser checks, run `make web-e2e` with Node 22 or newer and Chromium installed (`node` and `chromium`
on `PATH`). No npm packages are needed. The runner uses a temporary home and browser profile, holds the
test lock, checks phone portrait, phone landscape and desktop layouts, and saves each page at each size
under `build/web-e2e/`. It prints `ok` or `FAIL` for each check; missing prerequisites report exit 75
from the invoked command.

## What the daemon does

The daemon starts every run, reads how it ended and decides what comes next. The subsections below go through what it
does, topic by topic; [`docs/architecture.md`](docs/architecture.md) has the design behind it and
[`docs/configuration.md`](docs/configuration.md) every key named here.

### Runs and sessions

A run is one start of an agent's CLI for a task; a session is the CLI's conversation, which later runs of the task
resume. A run ends with a `STATUS:` line in the agent's final message — `DONE`, `QUESTIONS`, `FAILED` or `SLEEPING`
(a coordinator or member waiting for the bus) — and the daemon acts on it. The line may follow a list, quote or heading
mark (`- STATUS: DONE`, `> STATUS: DONE`, `## STATUS: DONE`); a mark in the middle of a line hides it. A member's
`STATUS: EXCLUDED` ends its task only when the bus shows the member excluded (`team_exclude` by the coordinator); any
other run that reports it, or a member the bus does not show excluded, ends with no status and logs `excluded_not_on_bus`.

A run that resumes its session after a report receives only what happened since that report: answers, checks, a fix pass and other continuation notices. Its working context, rules and brief are already in the conversation. The assigned item is repeated only if it changed (or the previous run had no round); a coordinator still receives the team items. A coordinator also receives its role section (`# Your role: coordinator`) on its reported resume when its previous run of this daemon did not start as coordinator: a solo that `agent add` made a coordinator gets it once, on its first reported resume after the growth. After a daemon restart, the first reported resume of each coordinator gets the role section again, so a restart can repeat the role once. A follow-up run records only rounds that are open then: a coordinator's records every open round of its team, and a member's or solo agent's takes the round of its item if its previous round closed while waiting. Every new session keeps its complete first prompt in `tasks/<task>/session-prompt.md`, overwritten when another new session starts, so the agent can read it after context compaction. A new session, including one replacing a session above its bound, and a session resumed after a human stop receive the whole prompt.

Every run is instructed to read code, diffs and logs in small parts, find the place first, and print one dump per command.

A Claude Code run that exhausts its turn budget resumes in the same session. Configure `[limits] max_turns`
(default `300`; also in `rules/<repo>.toml`) and `turn_limit_resumes` (default `3`; also in `rules/<repo>.toml`); after that many consecutive resumes the task goes on in a new
session (see [When a run goes wrong](#when-a-run-goes-wrong)), or fails and notifies you with the count when no new
session is left. Any other ending resets the count. `agent log` records `turn_limit` and the reason of its continuation.

**Context of a session.** Each run records the context size, the output tokens and the cost its CLI reports
(Claude Code, opencode and Antigravity tell the context of each model call; Codex tells output tokens only, so its
context is `not told`). `agent status <task>` ends with the context of the task's last run, or `context: not told`;
a part the CLI did not tell reads `not told` without the `tokens` unit (`context: first not told, last 2500 tokens
(last run)`).
`agent debug --team <team>` puts the context of each run into its summary and names every run whose last context is
above its agent's bound: `[session] max_context` (default 150000 tokens; `0` switches it off), or the agent's own
`max_context`. The daemon reads `[session] max_context` from `rules/<repo>.toml` for a repository's session bounds and
reminders, while `agent debug`'s summary still reads `agents.toml` alone. A session whose last run reached more tokens
than the bound is not resumed: the task's next run starts
a new session, whose prompt opens with the size that ended the old one and then the briefing of the checkpoint (what
was to be done, what is done, what is left). A size the CLI did not tell resumes the session as before, and so does
a bound of `0`. The new session is not counted against `[replacement] new_sessions`.

An opencode or Codex agent may also name its model's window in its own `context` (tokens): the CLI then compacts the
session at that window, before it grows past the bound, instead of the run failing when the provider refuses it.
A window below the bound is allowed — that is what makes the CLI compact early. opencode is told the window only for
a model registered under `openrouter` or `deepinfra`; Codex gets `-c model_context_window=N`. Claude Code and
Antigravity are left as they were, and so is an opencode model of any other provider: for them `context` changes
nothing. `output` (tokens, at most `context`) is the model's output limit, written next to the window in opencode's
configuration; without it opencode is told `0`, which makes it use its fallback of 32000 output tokens instead of
the model catalogue's, so set it for a model whose output limit is below that. Other CLIs ignore `output`.

**Git results per commit.** The daemon remembers in memory what git says of the commits of a pull request — the merge
base with the base branch, the round's files, commits and added lines, the size of the pull request outside its tests,
the origin URL and the files of a commit's tree — until it restarts. Looking again at a pull
request whose head and base branch did not move starts no git process for them; a new commit of the branch or a moved
base branch is computed anew. A failed git call is not remembered: the next look tries it again. Each kind of result
holds at most 256 entries, the oldest dropped first.

### Agents, workers and busy hand-overs

An agent has one run at a time, over all its teams and solo tasks (`[limits] runs_per_agent`, default `1`; the agents
of `[tiers] workers` use `runs_per_worker`). When an agent of a task that is queued already runs another task, the
queued task waits — it is not failed — and `agent status` says `queued, waits for claude-1, running in team-…`. It starts
when that run ends. `0` restores the old behaviour, where an agent may run as many tasks at once as are queued.

The agents of `[tiers] workers` form one installation-wide pool. Any team or delegating solo task is served by a
free worker of the pool that meets its `requires`. The workers are chosen alternately across providers (taking turns
in the order their first worker appears in `[tiers] workers`), skipping busy providers without waiting. Within a
provider the workers take turns too: the provider's next request goes to its free worker after the one that served it
last, in configured order. A worker whose last request ended without a usable result (no result, or one sent back) is
passed over while any other worker that meets the request is free, of any provider; it serves again when nothing else
is free, and takes its turns again after a run that brought its result. The daemon remembers the turns and the failed
workers until it restarts. A worker serves each request in a dedicated task and workspace worktree in the requester's
repository from the requester's commit (`tasks/<requester task>/request-workspace-<n>.json`, `docs/state.md`), with no
place in the requester's team crew. A second try after a wrong result goes to another provider where one is free.
Passing an explicit worker to `agent run` is still accepted: that worker is assigned to the team's crew as a legacy team worker and serves requests of that team alone as before, held exclusively by that team for its lifetime. A solo task is told what happens to its requests (the result, a failure, a request given to another worker) as a solo task is told an investigation's answer, and a waiting one is woken to read it.

**Workers that do badly are served last.** The pool looks at each worker's latest `[workers] judge_last` results (default 10). A result is bad when its check failed or its holder rated it `corrected` or `discarded`; a conflict or an interrupted run does not count. A worker with at least `[workers] poor_percent` (default 50) bad results among at least four judged ones is served only when no other free worker fits the request. The daemon looks again at most every 10 minutes and logs `worker_deprioritised` and `worker_restored`.

A queued task that waits longer than `[replacement] busy_after` (300 seconds by default) for its busy agent is handed over to
a free agent of `[replacement] agents` of the same tier — normal for normal and investigator for investigator — choosing
the candidate whose CLI runs the fewest runs at that moment: the same worktree and branch, briefed with the reason
`busy`, the bus tells the whole team who holds each item now,
and `agent status` shows `for claude-1` next to the agent that holds it now and a `runs: <cli> <count>, …` line for the runs
going per CLI. Team notice obligations survive daemon restarts and transient bus failures, which are retried.
A notice that the bus permanently refuses, or that cannot be rendered, is logged and dropped; the obligation clears
when every notice has either been accepted or dropped. Only the agents listed in `[replacement] agents` are candidates: an empty `[replacement] agents` list (or
`busy_after = 0`) performs no busy hand-over and the task keeps waiting for its own agent. `[replacement] replacements` does
not limit busy hand-overs: a task the harness took over before is handed over again rather than left waiting for a team
that holds its agent. Tasks that are running, waiting
for an answer of the human or for a review, a coordinator while one of its members runs, a reviewer, or a worker are never
handed over. Pausing or stopping a queued task ends its busy wait; resuming starts a fresh `busy_after` interval.

**A refused agent is kept out.** A run that its provider refuses (a rate limit, an overload or an exhausted quota) pauses
its task until the time the provider names or the configured pause (`[limits] rate_limit_pause_minutes` or
`quota_pause_minutes`), and the agent is refused until that same time: it gets no new task, review or takeover before
then, and comes back to the pool by itself. `agent status` names each refused agent with its return time. When the
daemon starts, it forgets the refusals of names that `agents.toml` no longer has as an agent or investigator (renamed
or removed), and logs them once as `restart_corrected`. The task is tried again in the same session `[replacement] limit_retries`
times (default `1`); when the retries are used up, or a quota's reset is later than `[replacement] limit_wait_minutes`
(default `60`), the rule answers "change the agent", which is logged as a `decision_taken` with `decision` `limit`.
The daemon hands a solo task or team member's task to the first free agent of another provider from `[replacement]
agents`, then `[tiers] normal`. A lead goes to a free investigator. Candidates already in the team, at their run
limit, or refused by their provider are skipped. The task keeps its worktree, branch and history, and the new agent receives a briefing. A team task moves to
the new agent's name on the bus before its next run. Each takeover counts against `[replacement] replacements`. The count is over the round the task works for now: a member taken over on an earlier item keeps its replacement on a later one. A member past the cap in its round goes to its lead when the lead can take the work (in an `integration` team whose lead runs with `[sandbox] mode = "off"`: in a `per-item` team, or with the lead's sandbox on, the lead cannot write the member's worktree or publish its item, so the task fails and you are told) (it waits while the lead's account is paused); a solo task, a coordinator, or a member whose lead cannot take it fails as before and the human is asked.
One notification and a
`task_agent_changed` history log record name the old agent, its provider and return time, and the new agent.
When none is free, the task stays paused and records `task_wait_for_free_agent` once. It starts when a suitable agent
becomes free or its original provider returns, whichever happens first, including after a daemon restart.
`agent status` shows a refused agent with its return time.

**What the notice of a refusal says.** The notice of a pause names what the provider said, from the fields of the CLI's
record when it writes them: the kind of refusal (an overload, a rate limit or a quota), then the status, the message and
the provider's code, for example `an overload: 429 · Model busy, retry later · engine_overloaded`. The raw line stays in
the run's files. The resume time in the notice is in the zone of the host, with that moment's offset, as the notice's
header is. Claude five-hour and seven-day usage windows are shown as quotas, with the final result's HTTP status and
message. A rejected window uses its future reset time (`resetsAt` of the `rate_limit_event`), shown in the host's zone;
a missing, expired or invalid structured reset falls back to the reset in the text. Long messages are shortened while
the status and provider code remain visible.

### Serena and the reminders

**Serena: finding code.** With `[binaries] serena` set, every run is given Serena, the MCP server that finds code
through language servers, and its first prompt says so in a short section (`prompts/harness/run/serena.md`) right after
the working context: find a symbol with `find_symbol`, its callers with `find_referencing_symbols`, what a file declares
with `get_symbols_overview`, and read only the body you need; keep `grep` and `rg` for text that is not a symbol — a
message, a configuration key, a log event, Markdown, a diff — with a narrow path and a limit of lines. Every role gets
it, a worker with the others (the delegation text names the same tools), and so does a new session; a resumed one does
not repeat it, and a run without Serena gets the prompt it always got, byte for byte. `agent debug` counts each run's
tool calls, Serena's and the shell's among them, so you can see whether the agents use it. A run that searches code
without Serena — `grep`, `rg`, `sed -n`, `cat`, `head`, `tail` or `find` over a file or a directory of code, or the CLI's own
`Grep`, `Glob` or `Read` over one — is reminded once in its session, at `[serena] remind_after` searches (40 by default,
`0` turns it off) and only if it never called Serena: one reminder of the prompts' catalog, naming the count and asking
for `find_symbol`, `find_referencing_symbols` and `get_symbols_overview`, while `grep` stays for text. The daemon puts it
on the bus while the run goes on, so the agent reads it at its next call of the bus; a daemon restarted in between does
not remind a session twice. It is logged as
`serena_reminded` and recorded in the history, and `agent debug` tells whether a run was reminded and how many calls
of Serena it made after. If the bus refuses a reminder on domain grounds, the daemon logs `serena_reminder_refused`
(`warn`, with `task`, `run` and `error`) once and drops it without retrying. No tool is blocked. See
[configuration](docs/configuration.md#binaries) and [`[serena]`](docs/configuration.md#serena).

**What a Claude Code run is given.** A Claude Code run gets only agentbus and Serena (when `[binaries] serena` is set):
none of your own MCP servers and none of your claude.ai connectors (Claude Docs, Gmail, Drive, Calendar, ...), because
every run starts with `--strict-mcp-config`; no skills and no slash commands (`--disable-slash-commands`); and not the
built-in tools it has no use for in a headless run (`--disallowedTools`): `CronCreate`, `CronDelete`, `CronList`,
`DesignSync`, `EnterWorktree`, `ExitWorktree`, `ListAgents`, `ListMcpResourcesTool`, `Monitor`, `NotebookEdit`,
`PushNotification`, `ReadMcpResourceDirTool`, `ReadMcpResourceTool`, `RemoteTrigger`, `ReportFindings`,
`ScheduleWakeup`, `SendMessage` and `Workflow`. All of these only cost context at the start of every run. A session
started by an earlier version resumes as before, with the same flags as a new run. A run also reads no auto memory: the
settings of every run set `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1`, so your own memory
(`~/.claude/projects/<repo>/memory/`) stays out of it, and `ENABLE_CLAUDEAI_MCP_SERVERS=false`, so your claude.ai
connectors stay out even if a run were not strict. Codex, opencode and Antigravity are not changed.

**Reminder to commit.** A solo agent, a coordinator and a member whose round is open and who hold many uncommitted
lines are told once, on the bus, to commit what is finished: when the worktree holds `[commit_reminder] lines` changed
lines (300 by default; added plus removed) and the run has made no commit for `[commit_reminder] minutes` minutes (30 by
default, counted from the later of its last commit and its start). Both bounds must be reached; a key at `0` turns the
reminder off. The daemon looks at most once a minute per task, never reminds a reviewer or a worker, and reminds again
only after the run has committed. It never commits, deletes or resets anything in the worktree. Each reminder is the log
event `commit_reminded`, and `commit_followed` tells when the run committed after it; the reminder is kept in memory, so a
restart of the daemon arms it again. See [`[commit_reminder]`](docs/configuration.md).

**Cut of a run that ignores the reminder.** A run that was reminded and has not committed `[commit_reminder] cut_after`
minutes later (20 by default; `0` turns the cut off) is stopped, once for the reminder, unless a gate of `agent gate`
runs for its task or a test run started in its worktree holds the machine's test lock (`TEST_LOCK_FILE`, by default
`/tmp/.make.command.lck`): it is then waited for. What the run left in its worktree is snapshotted, and the task is
queued at once to resume the same session, whose prompt is the order to commit what is finished first and then go on.
The cut counts as a stop of the harness, not of the human: no retry of the session, turn count, rejection or
replacement of the task is raised and the task never becomes `failed`, `stopped` or `paused` by it. A stop or a pause by
the human between the cut and the resume drops the order. The order is kept in memory: after a restart of the daemon
between the cut and the resume the task is resumed as after any interrupted run, without the order: with `[restart]
session = "new"` (the default) in a new session with the briefing of the task, with `"same"` in the old session with the
note that the harness restarted. Each cut is the log event `commit_cut`.

**Reminder of a full context.** A session whose context reaches `[commit_reminder] context_percent` of its bound (80 by
default; the bound is `[session] max_context` or the agent's own) is told once, on the bus, to commit what is finished and
to write in its report where it is and what is next: the next run may start a new session that sees only the commits, the
list of uncommitted files and that report. While a run goes on, the engine keeps the context of its latest model call in
`records/<task>/context.json`, and the daemon reads it at each look at the team. Claude Code, opencode and Antigravity tell
their context; Codex tells none, so it has no file and is never reminded, and a session with no bound is not either. A
resumed session is told once, a new one anew; the reminder is kept in memory, so a restart of the daemon arms it again.
`context_percent = 0` turns it off. Each reminder is the log event `context_reminded`.

### The plan of a task

A solo agent, a member and a coordinator keep the plan of their task in `.agent/plan.md` of
their worktree: its stages and steps, each marked to do, in hand, done or given up ([`docs/plan.md`](docs/plan.md)).
When an item has a `Worker steps:` block in its task list, the daemon seeds a plan before
its first CLI run. Stage `1. Worker steps` contains the declared titles, files and checks, `By: worker`,
and dependencies translated from `W1` to `1.1`. The holder adds its own stages after stage 1. A run given this seeded plan is told to keep
stage `1. Worker steps` and its step IDs, then add its own stages.
The task's first item scope preserves an existing plan, even after runs without an assigned item.
The first run for another item replaces the earlier
item's plan atomically. Later parts of the same split item, fix passes and returns to an item
already run keep the plan byte for byte, even after another item, and never recreate a missing
plan. An item without a worker block leaves the plan untouched.
Creation is logged as `plan_seeded` with the task, item and step count. A malformed block in a team
already held by the daemon stays as text, logs `worker_steps_unread` once for that item's first run,
and does not stop the team. `agent run` validates new lists before starting them.

At the end of a run that reports `STATUS: DONE`, dropping or renaming a worker step actually seeded from the task
file sends the run back with "Step 1.1 came from the task file: keep it, or give it up with `[-]` and the reason".
The original number and title must remain, including in the first run's plan. Marking the step `[-]` with a reason
is accepted; `[ ]` and `[>]` keep the obligation but remain unfinished. This check uses the identities saved when
the plan was seeded, survives daemon restarts, and follows the usual bounce limit and human release. An existing
plan that was never seeded is unaffected.

The daemon reads the file at the end of every run and keeps each new version in the history. A run of a role in
`[plan] roles` that ends `STATUS: DONE` while its plan is missing, does not parse, has a step still to do or in hand,
lost a step of its last version (told with each lost step's title, as the last version gave it), or has a done step whose check failed (`mismatch`, sent back with the step, its check,
the reason and up to 40 trailing lines of output) goes back to the same agent with the reason, at most `[plan] bounces`
times in a row (a run whose plan is accepted at `DONE` starts the count again, so a fix pass after review has its own) (default 3; `0` only records); after that you are asked once, in the task's questions file, whether to go
on as it is or send it back once more. A step whose check matches `[plan] check_refuse` stays `declared`, and the task's
next run is told once in its prompt that the gate is never a step's check. Tasks created before plans were checked are never
sent back. The plan belongs to the item: a task's first run for another item (the next item of a member, the next part of a split) is judged as a first plan, with the send-backs and the "go on" of the item before closed, and is told in its prompt that its plan starts anew ([`docs/plan.md`](docs/plan.md)). When the harness seeded worker steps, the prompt instead tells the run to keep stage 1 and extend that plan. A step counts as renamed only when no earlier version gave its ID that title. The plan is kept out of git and out of the pull request: a plan an agent commits by mistake is taken out of
its branch by a commit "Keep the plan out of the delivery". See [configuration](docs/configuration.md#plan).

An agent whose plan does not read (a member, a coordinator or a solo task) is not left to learn it when it says DONE: the checkpoint that finds the
file unreadable (for instance a `Check: exists /abs/path`, which must be a path from the repository's root) puts the
parser's message, with its line, on the bus for that agent, once for each text of the plan. Both this message and an
end-of-run correction prompt explain the parser's rule and quote the offending line when it names one. For example, `Files: docs/`
names `"docs/"` and explains that the path must name a file, not a directory. Validation rules are unchanged; these
diagnostics add no prohibition of globs. The `agent gate` refusal keeps its existing text. The same text is not told
again; a text that changes and still does not read is told again; a text that reads clears the record, so a later fault is
told anew. The record is kept in the daemon's memory only, so the first unreadable checkpoint after a restart tells once
more. Each message is logged as `plan_unreadable_told` (fields `task`, `error`). A solo task is told the same way, in a
message bound to the task; its unreadable plan is still logged as `checkpoint_failed`.

For every task, including a solo task, `agent gate` also reads the plan before checking git, reusing a result or
running the command. A parser error refuses the gate with the line and reason and tells the agent to fix the plan
and run `agent gate` again. The command does not run, no gate result or gate output log is written, and the previous
result is kept. A missing or readable plan allows the gate to proceed. A file-read failure logs a warning and
also allows the gate to proceed; only a parser failure refuses it.

At every run's end, the daemon also judges done steps, for every role and outcome. `exists PATH` confirms a file or
folder inside the worktree; an absent path or a symlink outside it is a mismatch. A command check runs in the
background in the task's worktree, one at a time per task without blocking the daemon, with the agent's environment
and a timeout of `[plan] check_seconds` (default 120; `0` disables command checks and leaves them declared; commands
matching `[plan] check_refuse`, default `["agent gate", "make gate"]`, are refused and remain declared): exit `0`
confirms the step, while a non-zero exit, a signal or a timeout is a mismatch with output saved to
`tasks/<task>/checks/<run>/<step>.log`. A timeout whose last output lines are only Cargo's build lines
(`Compiling`, `Downloaded`, `Blocking waiting for file lock`, ...) is declared instead, with the reason `not judged: the build ran past
<N> seconds; the gate judges the commit`: the check never reached the tests, so it does not send the run back.
Like a gate, a step check waits in line for the machine test lock; the wait does not count towards
`[plan] check_seconds`, and a wait longer than 60 minutes ends the check as not judged (declared), never as a failed check.
Steps that name the same command are judged by one run of it, and every
step keeps the output path of the first step that names the command. Steps without checks or with `reviewer` remain declared. Stopping or
restarting the daemon kills any running check process group (`tasks/<task>/checks/running`) and, on startup, finishes
judging and settling any run that was waiting for its check without re-running the agent CLI or duplicating a
recorded judgement. `agent status <task>` and `agent status <round>` show these states beside the steps.
Recovery tolerates an unrelated process exiting while the daemon scans process groups, so that process cannot
prevent the daemon from restarting a pending check. Malformed process records still fail recovery with context.

### When a run goes wrong

A run ending without a `STATUS:` line resumes automatically in the same session with a short prompt
(`prompts/harness/run/resume-no-status.md`), up to twice in a row. After that the session itself is taken to have gone
bad, and the task is started once in a new session of the same agent with a briefing built from facts — its prompt, the
commits of its branch, the files it left uncommitted (kept in a snapshot first), who worked on the task and how each of
the newest ten runs ended, its plan of steps grouped as the harness judged them (confirmed, declared, mismatch, not done;
a step edited since it was judged, or never judged, is declared), the newest ten answers you gave to its questions and
the messages of its team it had not read (`[replacement] new_sessions = 1`; `0` turns it off). The same happens after the watchdog's last
strike for a hung run and after the last turn-limit resume. A run that is the first of a session and ends `STATUS:
FAILED` without calling any tool is retried once in a new session with a note telling it the bus tools are listed in
its CLI's tool catalog under the MCP server `agentbus`. This applies to every role, including coordinators and reviewers.
A second such failure names the agent, CLI and model in the human notice and shows the reason in `agent status`.
This one startup retry always runs, including with `[replacement] new_sessions = 0`, and counts against that session
budget. With the default `1`, a later hang, missing status or turn limit has no further ladder session available.
A run of a team member that reports `STATUS: FAILED` after it called a bus tool is not the end of its task either: the task is started once
more in a new session, briefed with the reason `failed` and the words its agent last wrote, then goes to another agent of
`[replacement] agents` or to the team's lead (who may use the member's worktree and branch), and the human is asked only when
no rung is left. The defaults of a configuration with no `[replacement]` section are `mode = "auto"`, `new_sessions = 1`,
`replacements = 1` and `agents = []`: one new session, then the team's lead. A solo task or a coordinator that reports `STATUS: FAILED` after a tool call takes the same
steps — a new session of the same agent, then another agent of `[replacement] agents` in the same worktree and branch (a
coordinator keeps its team: the new agent takes the task's name on the bus, the members keep their items and branches) —
and the human is asked last, with no lead to go to; the task of an investigator that no investigator of the list can take
goes to the first free normal agent of the list. A lead that fails in a merge conflict pass keeps the escalation of that pass
(the passes, the investigator, then the human) and is not started in a new session. `[replacement] mode = "off"` keeps a
failure final, and `mode = "lead"` gives a soloist's or a coordinator's failure to the human.
The named log events `run_no_tool_retry` (`info`) and `run_no_tool_failed` (`warn`) record both transitions with the
task, agent, CLI and model, so they can be monitored independently.
Every failed team member also wakes its coordinator with the member, item and last words, whether or not it used tools.
The coordinator may wait for the human or take the work only when its role permits it. When the new session goes bad too, the task is given — with
its worktree, its branch, its items and a briefing — to the first agent of `[replacement] agents` that is not in its team,
not in a run, and of the same tier as the agent it replaces — normal for normal and investigator for investigator (a solo or coordinator task of an investigator that no free investigator of the list can take goes to the first free normal agent of the list, never to a worker)
(`[replacement] replacements = 1`; `0` takes none over; a takeover is not counted among the new sessions). Before the replacement's first run, the daemon moves the old agent's membership on the team bus to the new agent;
the lead receives a message about the change. This also applies to a busy hand-over and to the coordinator.
If the bus is unavailable, the daemon saves the pending change and retries it on a later pass; the replacement
waits until the bus accepts it. A missing old member on an open team is treated as complete only when the
replacement is already a member; otherwise the change stays pending. A missing or closed team also keeps the
change pending. On upgrading, the daemon also queues hand-overs saved by earlier versions, so their
current holders join the bus before starting another run. Solo tasks make no bus membership change. With no such
agent — also when no `agents` are listed — a member's task stops and the team's lead
gets its work in a message on the bus, with a briefing of what the member's runs left (`[replacement] mode = "lead"`
asks for that at once). With `mode = "off"`, and for a solo task or a coordinator's with nobody to take it, the task is
marked failed and the coordinator or you are notified, as before. When the agent that took a task over goes bad too, or
a lead given a member's work does, you are asked once, in the task's next questions file: `a` starts it once more in a
new session; `b`, `ok` and any other answer stop it. Each hand-over is logged as `task_handed_over`, whose `reason` says
why (`no_status`, `hang`, `turn_limit`, `busy`, `round_overdue`, ...). Its message is `a task whose runs went bad is
handed over`, except for a hand-over made by `agent swap`, whose message is `a task is handed over by the human's
swap` and whose `reason` is `swap`.

A run stopped before its CLI started a session leaves no session behind: the next run starts a new session, and the
briefing of a swap or of a renewal is still given to it.

**A lead that repeats itself or cannot be reached.** When a task waits for you after "not published", or a lead answers
`agent say` and `agent resume` with the same run again, `agent renew <task>` is the way out that keeps the team and its pull
requests: the next run of the task starts in a new session of the same agent, briefed as after a bad session (the plan,
the commits, the files left in the worktree and the messages of its team it had not read — so say what you want with
`agent say <task> "..."` first, and it reads that before anything else). The briefing names the reason `human`; the reason
is also kept in `state.json` and in the history. A renewal you ask for is not counted against `[replacement]
new_sessions`, however often you use it. It works for a lead or a member, solo or in a team, and does what `agent resume`
does for the task afterwards. It is refused, with the reason, for a task that is running (stop it first with `agent stop`),
done, never run, a worker or a reviewer. The notice of a round that waits for your instruction names the command.

A stop that leaves nobody working on a team abandons its open rounds. When you resume a task, or its
unfinished work is assigned again, the latest abandoned round of each active item opens again with the same ID
and original opening time. A completed delivery, merged or approved round, older round, or pending or done item
is not reopened. Reopening emits `round_opened` again and logs `round_changed` with `change = "reopened"`. A resume reopens only the rounds of the items its tasks work on and of the items in review or approved, which no task holds; a reopening it cannot apply is logged as `round_changed` with `change = "reopen_failed"` at `warn`, and the resume is still answered as applied.

**A round that goes on too long.** The takeovers that count against `[replacement] replacements` are those of the round the task works for; a member past the cap in its round goes to its lead, and only a task with nobody left fails and asks the human. A solo agent, a member or a coordinator that works on an item for more than
`[limits] round_minutes` (off by default; the example configuration gives `120`) without its pull request in review is stopped by the daemon, and the task is
handed over as above at once, without a new session of the same agent first: to the first fitting agent of `[replacement]
agents`, which is briefed in a new session on the same worktree and branch; to the team's lead; or, with nobody to take it
(`mode = "off"`, a solo task with no agent listed), the task fails and you are notified with the round, the item and the
minutes. You need no `agent swap` for it. The clock starts at the latest of: the opening of the round, the hand-over of the
task to the agent that holds it now, and the first run after a run that ended stopped — a task you stopped and resumed
starts its clock again. The daemon's cut of a run that did not commit (`[commit_reminder] cut_after`) resumes it in its
session and does not start the clock again, so an agent that keeps its work uncommitted is still stopped at the limit.
The time the task waits for your answer to its questions is left out of the clock, so a round you answer late is not
stopped for it.
The same holds for the questions the lead of a team has open while one of its members works on the round, and for a gate
the task asked for while it is queued or running: no cut happens during the gate, and its time is left out of the clock.
Time between a task reporting DONE and its next run is also left out, including its wait for the lead to publish.
Overlapping question and DONE waits count only once.
Time in which the daemon was not running is left out of the clock as well: from the last minute it was seen alive, which it
writes to the `daemon.alive` file of `AGENTS_HOME` (rewritten every minute) to its next start. The daemon records such a time
at its start as the log event `daemon_outage_recorded` (`info`) with `from`, `to` and `minutes`.
This adds an optional `outages` list to the state and migrates the history to schema 64. Keep a backup of the state
and history before downgrading: an older daemon refuses the new field or history version.
A round in review, approved or being fixed after a review
is never stopped by this limit, nor a worker or a reviewer. The cut counts as no retry, turn or rejection. Each cut is the
debug decision `round_overdue` in the history, and its hand-over the log event `task_handed_over` with
`reason = "round_overdue"`. `round_minutes = 0`, the default, turns it off.

**A member the lead cannot help.** In a `per-item` team, or with a lead whose sandbox is not `off`, the lead cannot write the member's worktree, so a hand-over to the lead would leave the item with no one who can finish it. When no `[replacement]` agent is free for an overdue team member in that case, the member gets one new session of its own instead: the same agent on its own worktree and branch, briefed that its round went over `[limits] round_minutes`. Its decision is the debug row `round_overdue` with the outcome `new_session`; no `task_handed_over` is logged and the lead owes nothing for it. A second overdue of the same round does not get another session: the task is stopped, its worktree and commits are kept, and its questions file asks you whether the same agent gets one more session (`a`) or the task stays stopped (`b`). You (or a supervisor with `answer`) can answer it by saving the file or with `agent answer <task>`, although the task is stopped. Answering `a` (or `ok`) begins that one more session on the member's own worktree, with the briefing that its round is overdue, and its decision is again `round_overdue` with the outcome `new_session`; any other answer, `b` included, leaves the task stopped with no run started. A further overdue in the same round asks you again, and is never failed or handed to the lead. An integration team with the sandbox `off` keeps the hand-over to the lead, and a solo task keeps its path.

Lead rotation has a separate worked-time limit, `[limits] lead_shift_minutes` (`0` by default,
`1`–`1440` minutes; the example gives `120`). On its minute tick, the daemon counts each holder's completed run
seconds and the current run, resetting the total when the task changes hands. It applies to a
coordinator or a solo task once its round has a pull request. A round without one stays under `round_minutes`. The Activity page lists the shifts going on and the hand-overs due
within ten minutes (`Current shifts`).
The round that counts is the lead's own: a newer round whose item another member is working on or fixing is
skipped, so a member's round without a pull request does not hold back the shift of a coordinator whose own round has one.
Team candidates follow the original `agent run` order in a circle, skipping workers, running agents and agents
whose own team task waits for answers. Solo candidates follow `[replacement] agents`, skipping refused
providers and agents holding a live task (queued, running, waiting, asking or paused) in another team;
an agent whose tasks there are only stopped, failed or done is free. Neither kind of shift picks an agent whose
account is paused or held (`[accounts.*]`). If none is free, the holder keeps working; the daemon
logs `shift_no_free_agent` once for that shift and tries again on later ticks.

A shift ends a running agent's run. An `agent gate` of that task may finish first, for at most 15 minutes.
In a team, the incoming agent takes the coordinator task and the outgoing coordinator takes its member task;
worktrees, branches, pull requests and checkpoints stay with their tasks. The bus announces the new holders
and coordinator. For a solo task, the incoming agent takes the same worktree and branch as in a takeover.
Each affected task continues in a new session briefed with reason `shift`. Shifts do not use the
`[replacement] replacements` allowance. They record history decision `shift` and log `task_handed_over` with
`reason = "shift"` for each task. `agent status` shows a lead's progress, for example `shift: 1h40m of 2h worked`.

Before claiming the new lead, the daemon swaps both agents' bus task records together, so messages wake
the task each agent now holds. Startup also repairs exact crossed pairs left by older daemons. Other bus
differences are left alone. Trades do not queue member replacements; old pending replacements between current
holders are removed. A refused replacement warns once per pending entry until restart and is retried on later ticks.
Each successful repair logs `members_traded` at `info` with `team`, `a` and `b`.

History schema 41 admits `members_traded` alongside `shift_no_free_agent`, preserving existing log IDs,
links, search entries and cursors. Older daemons refuse the upgraded history; keep a backup before upgrading
if you need to go back.

The optional `lead_worked_secs` task field defaults to zero when loading older states and is omitted when zero.
A holder session may record reason `shift`, also used for the briefing and history decision. Older daemons
reject a state with a nonzero `lead_worked_secs` or the new reason; restore the pre-upgrade state before
downgrading. Existing states and history rows remain readable.

**Returns of a lead.** When the lead of a team sends the work of a member back instead of taking it, it ends its final
message with a line `RETURNED: <item>` beside `STATUS:` (its role text says so). The daemon counts the line only where
its own facts agree: the member's last run on the item ended `DONE` and the member is started again for it. The count is
kept with the item, survives a restart, and `agent status` shows it on the member's line as `returned 3 of 5`
(`[replacement] rejections = 5`; `0` has no limit) and on the round's line when one more return reaches the limit. A
lead that writes no such line is never counted. The count is shown only; reaching the limit does not yet replace the agent.
`agent status` shows such a task as `in a new session`, and as `, taken over from AGENT` when another agent took it over from AGENT. Automatic retries apply only to resumable tasks with a session (solo tasks,
coordinators, and team members), excluding workers serving requests, reviewers, tasks without a session, or failures
during startup or execution. Runs ending without a status line upon daemon shutdown or interruption (exit code `None`)
count toward the consecutive limit; an interruption that exhausts the budget fails the task before another run starts.
When a member fails or ends without status while
holding an item, the coordinator receives a notice naming the item and the member's branch
(`prompts/harness/team/bus-member-failed-item.md` or `bus-member-no-status-item.md`). For a member that fails after a hang, quota limit, rate limit, stop or unusable reported result, the notice preserves how its run actually ended and includes its last words or the end reason. When the lead has reported
`STATUS: DONE` and waits while an item remains blocked behind a failed member, the human is told immediately once per
item (`prompts/harness/pr/notice-standing-item.md`) with the member's last-run details and commands to speak to the
member and resume it (`agent say <task>`, `agent resume <task>`). Resuming a task clears the notification deduplication
for items assigned to that task. Existing notification files identify the item and the failed run, preserving suppression
across daemon restarts; a later failed run can notify again. An item does not stand behind a member that the human stopped,
or that is no longer in the team: when the lead ends `STATUS: DONE` with a passed gate, the item is published with the
lead's branch.
A member that failed after it called a bus tool does not hold the round either when its lead's branch already holds its
work: when the lead ends `STATUS: DONE` with a passed gate at the tip of its branch, the member's branch has no commit the
lead's branch lacks and its worktree holds no uncommitted file the lead was not told of, the member's task is closed as
taken over and the item is published, with no hand. A member that never called a tool did no work: it keeps holding the
round and the human is told, as before. Work the lead's branch lacks is never dropped, also that of a member the human
stopped: the lead is told once, in one message for all members, which commits and files
(`prompts/harness/pr/member-work-lacks.md`; the files are kept in a snapshot, and a file that changed afterwards is told
again), and when it ends `STATUS: DONE` again without the commits, the human is asked once with the list, also after a
restart of the daemon (`prompts/harness/pr/notice-member-work-left.md`).

With `[limits] run_memory_max_mib` set, a run that goes over it is killed whole by the kernel; its task's notice,
`agent status <task>` and the log say `the run went over its memory limit of <n> MiB`. With `run_tasks_max` set, they
say `the run reached its limit of <n> processes` (also when the run did not end by it, because a fork failed inside the
run). Raise the key or give the task less to build at once (fewer `cargo` jobs).

### `agent hostctl status`

`agent hostctl status --config FILE` runs on the host, as the human, outside any sandbox. `FILE` is a `hostctl.toml` (the
template is `config/hostctl.example.toml`): it names the `AGENTS_HOME` of the daemon, and it is read strictly. An unknown
key, a missing key or a value that could not work makes the command exit `1` with the reason and the key named. A
human's status invocation asks the daemon directly through `agent.sock`, the same way `agent restart-check` does,
whether or not `AGENTS_HOME/hostctl.token` exists. A supervisor's status invocation (with `AGENT_SUPERVISOR_DIR`) goes
through the host service with the supervisor's credential, so it is recorded in the room as a host action. It prints:

```text
daemon answers: agent 0.435.0 · agent-core 0.368.0 · agent-runtime 0.287.0 · agent-web 0.153.0
nothing would be cut
```

or, one line for each thing a restart would cut (the lines of `agent restart-check`). A daemon that does not answer
within 10 seconds is reported as alive but busy (`daemon is alive but busy at <socket>: <reason>`), with exit `0`;
only a daemon that is not running or closes the connection is silent, reported as
`daemon does not answer at <socket>: <reason>`, with exit `1`. Exit codes: `0` when the daemon answers or is busy,
whatever it says about a restart; `1` when it is silent, or when the configuration cannot be read or is not valid.
Unlike `agent restart-check`, a blocker does not give `75`: this command reports, it does not wait. A
supervisor-authenticated call also records its host action in the room. The host service handles `notify`, `restart`
and `rebuild`; human host clients read `AGENTS_HOME/hostctl.token` for those calls, including when the daemon is down.

### `agent hostctl serve`

`agent hostctl serve --config FILE` runs the host service in the foreground; the unit `config/systemd/agent-hostctl.service` runs it for the human. It serves the `socket` (directory `0700`, socket `0600`; a stale socket is replaced, a live one or a file that is not a socket is left alone):

- A request is one JSON line with a `verb` and its verb-specific data, optionally carrying a `token` for authentication, for example `{"verb":"status","from":"supervisor","token":"hostctl_<64 lowercase hex>"}`. The legacy tokenless request shape remains readable only on homes with no configured supervisors and no supervisor credential directory. The caller-supplied `from` is compatibility text, never identity. The answer is one JSON line, `{"outcome":"done","text":"…"}`, with `outcome` `done`, `refused` or `failed`. A line that is not a request, or does not come within 10 seconds, is `failed`; see [the hostctl protocol](docs/hostctl-protocol.md) for the exact envelope and compatibility contract.
- `status` answers the report of `agent hostctl status`; `notify` writes the notification and `restart` restarts the daemon's units (see below). One request runs at a time: another is `refused`, its text naming the verb that runs. At most 16 connections are open at once.
- Each request is appended to `hostctl.log` beside the socket before its answer, as `1798200000 verb=status from="supervisor" outcome=done` (epoch seconds), and written to stderr.

The service exits `1` with the reason when it cannot serve its socket.

### `agent hostctl notify`

`agent hostctl notify --config FILE --title T --text X` sends a notification to the service on the socket of `FILE` (`--socket PATH` names another). The title is one line of at most 120 characters; the text is plain text of at most 8192 bytes, with line breaks and tabs allowed. A title or text outside its bound fails and the answer names the bound; nothing is written and the notify command does not run. The service admits 30 notifications an hour: the 31st is `refused` (exit `75`) until the hour has passed. An admitted notification is written to a new file in the socket's directory as its title on the first line and its text after it, and the `notify` command of `FILE` runs with that file's path as its last argument. The command has 60 seconds; a command that fails, or does not end in time, fails the notification. The file is removed when the command has ended. The exit status of the client is `0` for `done`, `75` for `refused` and `1` for `failed` or for no answer within 90 seconds. Each notification is logged as the other requests are.

### `agent hostctl restart`

`agent hostctl restart --config FILE` asks the service to restart the daemon's units, the `units` of `FILE` in their order, with `systemctl --user restart <unit>`. The program and its arguments are fixed; no shell runs. `--force` asks for a restart at once, cutting whatever runs; the service refuses it (`failed`, exit `1`) unless `allow_force = true` in `FILE`. Without `--force` the service first asks the daemon, every 10 seconds, what a restart would cut, and waits until nothing would be cut, for at most `wait_minutes`; when the blockers are still there at the end of the wait, the answer is `refused` (exit `75`) and names them. A daemon that nothing listens on, or that closes the connection without an answer, is restarted at once: that is the revive of a dead daemon. A daemon that is alive but does not answer within 10 seconds is asked again at the next poll and is never restarted for that: the wait ends `refused` as above. Each `systemctl` call that does not end within 60 seconds is stopped, and the restart is `failed` naming the unit; the job may still go on in systemd. After the units are restarted, the service asks the daemon for its report, for up to 60 seconds in all; the answer names the versions of the new daemon, and a daemon that does not answer in that time is `failed`.

A restart is admitted by `restarts_per_hour` of `FILE` (default `4` in the template): the restarts beyond it are `refused` (exit `75`) until the hour has passed, and a refused one restarts nothing. The limit is charged when the restart runs, after its wait for the blockers. A request is logged in `hostctl.log` when it is admitted, as a notify is: that first line says `outcome=done` and means admitted, not that the units were restarted; a second line with the real outcome follows when the restart does not end done. Every restart notifies the human with a notification titled `hostctl restart: <outcome>`, whose text says who asked (`from`), the mode (`wait` or `force`) and the result, through the `notify` command of `FILE`. That includes a restart the service refuses: `force` without `allow_force`, the hourly limit, and a restart that comes while another request runs. The restart notices have two budgets of their own, apart from the 30 notifications an hour of `notify`: 30 an hour for refused restarts and 30 an hour for restarts that ran, so refusals cannot use up the notice of a restart that really happened. A notice past its budget is logged and not sent. The requester (`from`) of a restart must be plain text of at most 120 characters with no control character; otherwise the request is `failed` (exit `1`), nothing is notified, and the request is logged with the requester escaped. A notification that cannot be delivered is logged; the restart stands either way. One request runs at a time: a restart that comes while another request runs is `refused`, naming the verb that runs.
While a restart waits for the blockers, the daemon starts no new run (at most 2 minutes after the helper stops asking; the helper renews the hold on every poll): queued tasks and worker requests wait, while runs in progress, gates, stage checks, merges and answers go on. While the hold is active, `agent status` shows `draining for a restart until HH:MM` and `agent status --json` adds `draining_until` to each team.

The client waits for the answer for the configured `wait_minutes` plus ten minutes. The exit status is `0` for `done`, `75` for `refused` and `1` for `failed`.

### `agent hostctl rebuild`

`agent hostctl rebuild --config FILE` asks the service to rebuild the image from `origin/main` and restart the daemon on it. The service does, in order: it refuses a request when `FILE` names no `origin` (`refused`, exit `75`, nothing else runs); it fetches `main` of the pinned `origin` into its private mirror, never touching the human's clone; it exports that commit to a fresh directory and runs the `build` command of `FILE` there with `IMAGE=<image>:main-<short sha>` in its environment, the short sha being the first twelve characters of the commit, then removes the directory; it tags that image `latest`, and the image `latest` was before as `previous` when there was one; it restarts the daemon's units as `agent hostctl restart` does, waiting for the blockers for at most `wait_minutes`; and it prunes the `main-*` images of `image` beyond the newest two, so `latest` and `previous` stay. Each `git`, `podman` and restart call that does not end in time is stopped and the rebuild fails naming it. The build command runs as a transient systemd user unit (`systemd-run --user`, named `team-agents-rebuild-<pid>-<short sha>`, with `IMAGE` set in the unit) and is given two hours; when it does not end in time, `systemctl --user stop` stops the unit and every process in it, including those in other process groups, before the rebuild fails. A rebuild whose request is dropped while the build runs (the service drops a request when another connection fails) stops the unit the same way before it ends. The unit is `PartOf` the service (`-p PartOf=agent-hostctl.service`), so when systemd stops or restarts the service, systemd stops the unit too. When the stop itself fails, the unit may still run, so the service records the stop that failed and refuses every rebuild (`refused`, exit `75`, naming the unit) until the next rebuild has run that stop again and it succeeded; until then the export of the build stays in place. The stop of a cancelled request is bounded to five seconds: a stop still running then is killed and recorded the same way. The record is kept in the memory of the service: it is lost when the service stops, and systemd stops the unit with the service. When `origin/main` moves while the restart waits, the rebuild starts over with the newer commit at most twice; a third move is `refused` (exit `75`), and the image tagged last stays `latest` until the next rebuild. Every pass waits against the deadline of the first one: a start-over does not begin a new `wait_minutes`, so a rebuild holds the helper for at most `wait_minutes` of waiting in all, however often `main` moves.

While a rebuild waits for the blockers, the service asks origin once a minute whether `origin/main` moved; when it did, the rebuild starts over with the newer commit: fetch, export, build, tags, restart. A prune that fails is reported in the reply, and the rebuild is `done`: the new image is in place already. A rebuild waits for the blockers as a restart does. With `--force` (the request's `"mode":"force"`) it builds and tags the image as above and then restarts at once, as `agent hostctl restart --force` does, cutting whatever runs: meant for a merged bug fix that should be live now. Like a forced restart, it is `failed` (exit `1`) before anything is fetched or built when `allow_force` is not set, and the human is notified of the refusal. A rebuild without `--force` is sent as before, without a `mode`, so a service of an older version still reads it. A rebuild counts against `restarts_per_hour` and is refused before its build when the hour is full.

The reply is `done`, `refused` or `failed`, and the client exits `0`, `75` and `1` for them. The rebuild is logged in `hostctl.log` as a restart is, and the human is notified with a notice titled `hostctl rebuild: <outcome>`. The rollback is in [the host helper](#the-host-helper).

### `agent hostctl host`

`agent hostctl host --config FILE [--socket PATH]` prints the host report the service gathers; it changes nothing on the
host. A human uses the host token (`AGENTS_HOME/hostctl.token`), a supervisor its own credential through
`AGENT_SUPERVISOR_DIR`. The exit status is `0` for `done`, `75` for `refused` and `1` for `failed`. The answer's text, at
most 4096 bytes (a section that would push it over is cut with `… (cut at 4096 bytes)`), has these sections, in this
order:

- `load: 1m <a> 5m <b> 15m <c> · cpus <n>`
- `cpu over 1 s: busy <u>% · idle <i>% · waiting on disk <w>% · blocked on disk <d> processes` — two reads of
  `/proc/stat` one second apart.
- `top cpu:` the five processes with the most cpu ticks in the same window, largest first
  (`<comm> <pct>% cpu [task <id>]`; a process counts per cent of one processor, like `top`), from two reads of each
  `/proc/<pid>/stat`, `comm`, `io` and command line (or the target of its working directory) a second apart; a
  process that appears or ends inside the window is left out, an unreadable one is skipped silently, and a line
  `processes: <k> not readable` says how many were skipped when it is above zero. A task id is the first
  `task-\d{8}-\d{6}-[a-z0-9]{4}` in the process's command line, else in the target of its working directory, and
  nothing else of either is kept. The sections are omitted when a process carries no window: a report with no top
  line has no section for them either (empty tops print no header), and a top section that cannot be read at all
  prints `top processes: not readable (<reason>)`.
- `top disk writes:` the five processes that wrote the most to disk over the same window, largest first
  (`<comm> <MB/s> MB/s written [task <id>]`), from the `write_bytes` line of each `/proc/<pid>/io`.
- `memory: <used> of <total> GiB used, <available> GiB available · swap <used> of <total> GiB used`
- `disk: <free> GiB free of <size> GiB (<pct>% used) on the filesystem of AGENTS_HOME`
- `live <image-tag> · origin/main <sha> (<same|ahead>)` — the image tag is the running image of `hostctl.toml`'s
  `image` (`main-<sha>`); `origin/main` is read from its configured `origin`. `same` means the hashes match; a
  differing origin commit is marked `ahead`. The service uses `podman image inspect` and `git ls-remote` with fixed
  arguments and a 10-second bound. With no configured origin the line says `origin not set`.
- `test lock: free` or `test lock: held by <label> [task <task>] for <minutes> min` — reads the machine's test lock
  (`TEST_LOCK_FILE`, or `/tmp/.make.command.lck` when unset), without exposing the lock path or the holder's working
  directory. A missing lock file means it is free; the label is cut to 64 printable characters (`unknown` when the
  file names none of them); an unreadable lock, or one whose modification time cannot be read, is reported as not
  readable.
- `sizes: verify <GiB> GiB · history <GiB> GiB · measured <minutes> min ago` — the sizes of `AGENTS_HOME/verify/`
  and `history.db` plus `history.db-wal`; if the verify walk reaches its bound, it says `more than <GiB> GiB (not all
  counted)`. The service caches this measurement and walks again at most once every ten minutes.
- `services:` one line per unit of `hostctl.toml`'s `units` (`<unit> <ActiveState> since <time>`, from
  `systemctl --user show` with fixed arguments and a 10-second bound), then
  `agent-hostctl: this service, agent <version>, up since <time>` (the host binary's version and uptime).

A fact that cannot be read prints `<section>: not readable (<reason>)`; for `live`, either half can fail while the
other is still shown. The rest of the report still prints. The report answers
without the service-wide slot: it is sent while a restart or a rebuild waits, and only one `host` runs at a time — a
second one while the first gathers is `refused` (`refused: a host request is running; ask again when it is done`,
exit `75`). A supervisor's host report is written to the room as a host action with the report as its detail; a
human's is not. Compatibility: an older host service answers `host` as an unknown verb (`failed`) — upgrade the host
binary first; and a new host service writes its room audit for a supervisor's `host` request with the `host` verb, which
an older daemon refuses — a supervisor's `host` audit in the room is lost until the daemon is upgraded too. The report
of a spawned service can read a fake procfs root, sample window and statvfs target instead of the living ones, through
`AGENT_HOSTCTL_PROCFS`, `AGENT_HOSTCTL_SAMPLE_SECONDS` and `AGENT_HOSTCTL_STATVFS_PATH`, which `run` reads once at
boot and the tests set; they are meant for the tests of a spawned service, and a live service has none of them set. A
`AGENT_HOSTCTL_SAMPLE_SECONDS` that is set but not a whole number of seconds stops the service with a named error
instead of a silent fallback to the live one second. When a human runs it and no host token exists yet (the
service has not written `hostctl.token`), the command fails with exit `1` and names what is missing.

### Snapshots, restarts and disk

Snapshots keep a worktree's work when its run was cut. When the daemon starts, it takes a snapshot of every task whose run did not end, if the round that run worked for is still open: everything in the worktree (uncommitted, staged, deleted, untracked and binary files; ignored files are left out) becomes a commit under `refs/agents/snapshots/<round>/<task>/<n>` in the repository, and the worktree, its index and its files do not change. `agent status <round>` shows the last snapshot of each task with its number, time and size, and a snapshot a prune removed says so with the reason; `agent status <task>` says how many snapshots the task has, kept and pruned. A snapshot above `[snapshot] warn_mb` (default `200`) is still taken and logged as `snapshot_large`; a snapshot that fails is logged as `snapshot_failed` and the daemon goes on. Snapshots are never pushed. Snapshots are pruned by the daemon, so a repository does not grow without bound. After each new snapshot of a task, only the newest `[snapshot] keep` (default `3`) of that task in the round stay; the older references are removed. When a round is merged, every snapshot of it is removed. A round closed in another way (abandoned, stopped, its team failed) keeps all of its snapshots, since they may be the only copy of uncommitted work. A snapshot that a briefing was built from stays until the next snapshot of its task exists. A removal that fails is logged as `snapshot_failed` and the run or the merge goes on; the removal is tried again at the next snapshot of the task and at the next start of the daemon. When the daemon starts, the snapshots of rounds merged before this version are removed once, and the log says how many. The history marks every removed row of the `snapshots` table with when and why (`pruned_at`, `prune_reason`: `beyond_keep`, `round_merged` or `merged_earlier`), so `agent status <round>` shows a pruned last snapshot as pruned. Git frees the objects of a removed snapshot in its own time. The snapshots that a bringing over of a worker's result or a worker's recovery takes are pruned the same way, after they are taken. A bringing over whose merge fails after its snapshot was taken keeps that snapshot, and it is pruned the same way. At every start of the daemon the open rounds are trimmed to `keep` as well, so a removal that failed is tried again without a new snapshot. To prune a merged round the daemon needs a checkout of its repository: it keeps one per repository under `AGENTS_HOME` in `snapshot-checkouts/<repo>`, the file of the last checkout it saw while a worktree of the repository was there. A repository that had no worktree left before this version and has no such file keeps the snapshots of its merged rounds; the start logs `snapshot_failed` for it. Snapshots are never pushed. Two events and one history table (`snapshots`) describe them, see [`docs/history.md`](docs/history.md).

**Checkpoints.** After every step of a round the daemon records a `checkpoint` in the history (`history.db`, schema 34) and keeps a snapshot of the holder's worktree under `refs/agents/snapshots/<round>/<task>/c<n>` (numbered apart from the snapshots of a cut run, which have plain `<n>`), so that a restart of the agent, of the daemon or of the machine, a replaced agent or a replaced team can go on from the last step and not from the start of the task. A checkpoint is taken after: the opening of a round's work (`round_opened`), each new local commit of a lead or a member, also one that is never pushed (`commit`; the daemon looks at the worktree of every task with a run going once a minute and takes one checkpoint for all the commits that came since the last), the pull request opened as a draft or not, pushed, marked ready, checked, approved, merged, handed over or closed, a split decision, every review submitted (one checkpoint per reviewer), a fix pass started, every answer to a finding and its judgement, a question asked and answered, a merge refused for a conflict, a failed member's item that waits for you after "not published", the end of a run, the round limit cutting a round (before the task is taken over), a hand-over, a renewal or a new session (`holder_changed`), and the start of the daemon for each task of an open round whose worktree differs from its last checkpoint (`daemon_started`). A checkpoint says the round, the item, the holder's task and tier, the cause, the pull request and whether it is a draft, the branch's tip (`head`), the phase and the review and fix pass, and the snapshot reference. It also says, in three parts, what is meant (the task, the item and its numbered requirements `R1`, ..., `K1`, ...), what is done (each requirement with its state `met`, `partly met` or `not started`, the steps and the commits with their `Step:` trailer that show it, the findings resolved and the review passes passed; steps and commits tied to no requirement come last) and what is left (the requirements not met, the open findings and one `next` line for the phase: commit and hand the round over, wait for the reviews of a pass, fix the open findings, wait for the human or wait for the merge). A list longer than 40 lines is cut with `<k> more left out`. When the worktree is the same as at the round's last checkpoint (same head, same tree) the new checkpoint reuses its reference and takes no new one. The references of a round's checkpoints are kept while the round is open and removed when it is merged or closed. A checkpoint that cannot be taken (the worktree is gone, git or the disk fails) is logged as `checkpoint_failed` and recorded without a snapshot; the daemon goes on and never stops a round for it. The daemon waits at most 2 seconds for the history to have a checkpoint's record before it acts on the next step; a history writer that is stuck (a database another process holds) is logged once as `checkpoint_failed` with `cause=history_stalled`, and the round is not held up.

**Checkpoints of workers, reviewers and investigators.** A worker's request, a review and an investigation keep checkpoints too, with the same record, the same three parts (what is meant, what is done in relation to it, what is left) and the same rule: whoever goes on starts from the last one. The `job` of the record says which (`item` for the checkpoints above, `worker_request`, `review` or `investigation`). For a worker's request, what is meant is the request's text and its check, what is done is the commits and changed files of the request's worktree and the last result of the check, and `next` is `make the check pass and commit`; its checkpoints are taken after `request_started`, each `commit`, `request_checked` and `run_ended`. For a review, what is meant is the pull request, its head and the pass, against the item's requirements; what is done is the findings the reviewer has written so far; `next` is `finish the review of pass <p> and submit it with a verdict`; its causes are `review_started`, `findings_written`, `run_ended` and `review_submitted`. The review prompt now names a findings file in the task's directory (`review-pr<n>-pass<p>-findings.md`): the reviewer appends each finding to it as it has it, and the once-a-minute look takes a `findings_written` checkpoint when it changed. For an investigation, what is meant is the question, what is done is the notes and files of its worktree, and `next` is `answer the question`; its causes are `investigation_started`, `run_ended` and `investigation_answered`. The once-a-minute look for new commits covers the worktrees of these jobs while their run is going, and a start of the daemon takes a `daemon_started` checkpoint of each job that was going. A worker's request that goes back to the queue is started by the next worker in the same worktree with a briefing of the last checkpoint ("This request was started before you"); a reviewer that is replaced hands its findings to the next reviewer, which keeps the pass number ("This review was started before you"); an investigation tried a second time starts from the first investigator's checkpoint ("This investigation was tried before you"). When a job passes to another holder the daemon takes a `holder_changed` checkpoint of the new holder (the same task for a worker's request) that tells what the last checkpoint of the holder before told, and the new run is briefed from the newest checkpoint of its own task: a reviewer that runs next to another one of the same pass is therefore not told it replaces anybody, and a task that runs again after a restart starts from its own last checkpoint. After a start of the daemon the last result of a worker's check is read back from the checkpoint that tells it. A findings file that cannot be read is logged as `checkpoint_failed`. The checkpoint of a job is never mixed with a round's own item: `agent checkpoints` of a round lists both, and a line of a job ends with `job <name>`.

**`agent checkpoints <round|task>`** lists the checkpoints of a round (`round-…`) or of a task (`task-…`), oldest first, one line each: the time, the cause, the pull request and whether it is a draft or ready (`PR none` before one), the head, the review pass, how many commits and steps are done, how many steps and findings are left, and the snapshot reference (or `none`); the line of a checkpoint of a worker's request, a review or an investigation ends with `job worker_request`, `job review` or `job investigation`, and `agent checkpoints <task>` works for the task of a worker, a reviewer and an investigator as it does for a lead's. `--show [N]` prints checkpoint N (1 is the oldest; without N, the last) as an agent is told it: what is to be done, what is done and what is left. `--json` prints the records as JSON lines, as `agent log --json` does. A target with no checkpoint prints `No checkpoints for <target>.` and exits 0 (with `--json` the words go to the error stream, so that what is printed stays JSON lines and is empty); a round or task the history does not know exits 3 and a word that is neither a round nor a task exits 2, as `agent log` does. The command reads the history file itself, like `agent log`, and needs no running daemon. To restore a snapshot by hand, in the worktree of the task: `git checkout <snapshot reference> -- .` (the reference is the last column of the listing).

A run the daemon's stop or crash cut goes on, by default, in a **new session** of the same agent, in the same worktree and on the same branch: its first prompt is the briefing (`prompts/harness/run/briefing.md`) with the reason `daemon_down` — the run was cut from outside, not by the agent's fault. The briefing lists who worked on the task and how each run ended, the commits, the files left uncommitted (the snapshot above is taken first; they stay in the worktree byte for byte), the plan's steps as the harness judged them (confirmed, declared, mismatch, not done), your answers so far, and tells the agent to find the real state first, trust the confirmed steps, check the declared ones and repair the mismatch before anything else. The round keeps its pull request and its review passes, and the cut counts as no retry of the task. `[restart] session = "same"` in `agents.toml` (or `rules/<repo>.toml`) resumes the session the run was cut in, as before. A stop of the daemon at the last retry of a session is no retry either. The briefing tells only the last run before a `daemon_down` session as cut by the daemon: the record of a run keeps no mark of an earlier cut, so an earlier stop is told as "no status". A reviewer, a worker and a task whose round is closed resume as before.

The briefing also has a section **The pull request and its review**, built from what the daemon already keeps of the item of the task's open round (no new state): the pull request (`Pull request #<n> on branch <branch>, opened <time>.`, or `No pull request yet.` when the task has no open round or its item has no pull request), where the review stands (in review, in a fix pass `n` of the limit, waiting for the human after a pass was sent back to its limit, approved, or not in review yet) and the findings of its reviews, one line each by permanent number with its severity, place, text, status (`open`, `resolved`, `not confirmed`), the pass and the reporter. With more than 40 findings the open ones are listed in full and one line says how many others are left out; a round from before the numbered findings says so and points to `gh pr view <number> --comments`. The briefing then tells the new session that the pull request is its own: it goes on in that pull request, opens no other and fixes every `open` finding. The section is part of every briefing, so a renewed task (`agent renew`), a task taken over because its agent was busy and a task taken over after failures all get it.

The briefing opens, after its first paragraph, with **the last checkpoint** of the task's round, told as `agent checkpoints --show` tells it (what is to be done, what is done per requirement, what is left), and the line "This is where the work stands. Go on from it: do what is left, do not do again what is done." It is the task's own newest checkpoint of the round, or the round's newest when the task has none; a change of holder, and the end of a run that left the worktree as the checkpoint before it kept it, are skipped, because they tell the same work as the checkpoint before them. A round with no checkpoint says `No checkpoint yet.` The snapshot of the briefing is the snapshot of that checkpoint when the worktree is as the checkpoint kept it (the same head and the same tree): no new snapshot reference is made, and the briefing still names the checkpoint. A worktree changed since gets a new snapshot. Every new holder's first prompt is this briefing, from the last checkpoint: `agent renew`, an agent that was busy elsewhere and is replaced, a failed member, a round the round limit cut (`round_overdue`: the commits that were never pushed are under "What is done", and the plan's steps that are not done and the line `commit what is finished, run the gate and hand the round over` under "What is left"), a new session after the daemon or the machine went down, and a session that ended three times without a status. A lead that is given the work of a member is told the same checkpoint in a section of its own, "Where the member's work stands". A history that cannot be read fails the start of the new session, with the error of the runs, as before.

Build directories (`target/` by default, or the relative directories named by `[repo] build_dirs` of the repository's rules file — each a relative path with no `..`, `[]` removes nothing) are released when a round closes, except for a task that another open round of the team still holds (the lead holds every open round): its directory stays, and the lead's goes with the team's last round. They are also released when a reviewer finishes while free disk space is below `disk.low_free_gb` (default `100`), logging `build_directory_removed`. Only the configured build directories within harness worktrees are ever removed; symbolic links in their paths are refused. Free disk space is continuously tracked: below `disk.low_free_gb`, a notification lists the five largest worktrees and `agent status` reports the free space; below `disk.min_free_gb` (default `20`), `agent run` is refused with cleanup guidance, open rounds wait with a single notification, and waiting rounds resume automatically once free space is restored. The `disk.reclaim` key (default `true`) switches the daemon's own low-space reclamation: below `disk.low_free_gb` with the switch on, the idle scan removes a finished team at once instead of waiting for its idle limit — even when `[limits] idle_team_minutes = 0` has disabled the ordinary idle removal — while every hold still protects the team and an unfinished team is decided as before. The same crossing with `disk.reclaim` on (the default) releases the build directory of every **reviewer** task whose run has ended (a reviewer whose run is still in progress keeps it; its run's end releases it as before). The reclamation runs once per crossing: measures that stay below do not start it again, a rise to at-or-above and a new fall begin a new one. The low-space notice of a crossing then carries one more line, `Reclaimed: <N> GB from <K> build directories, <T> teams removed` (the totals of the crossing, including the finished teams), or `Reclaimed: nothing` when nothing was freed, and `disk_reclaimed` is logged with `freed_bytes`, `build_dirs` and `teams` when the crossing's work has ended. `disk.reclaim = false` preserves the existing behaviour described here.

`agent run` also refuses an agent named as the coordinator or a member (or the agent of a solo task) whose account is held by `hold_at` or paused after a provider's refusal until later than `[replacement] limit_wait_minutes` from now. The refusal names the agent, its account and the end of the hold; choose another agent. A shorter hold is accepted: the task waits for it.

`agent status` reads the last measured free space from `AGENTS_HOME/.free_space`, a plain number of bytes that the daemon writes at each measurement; the line is absent until the daemon has measured, and shows the reason when the file or `config.toml` cannot be read. When a state file cannot be saved, the daemon first runs the notification command once with the reason as its only argument and no file is written; a failure of that try is logged and the daemon stops as before.

### Investigators, tiers and splits

The daemon keeps each team's investigator activities in `state.json`: investigator, task, rounds,
assignment time and terminal outcome. Activities distinguish `team-member` (coordinator or member), `reviewer`
(first review, verification or second opinion), `investigator` (questions and explanations) and `task-allocator`
(task splitting and integration). Crew membership and review work are recorded today; the latter two kinds do
not introduce new workflows. Reports remain recorded between reviews and after the item advances; stopped and
failed assignments retain their ending time and the reason known by the daemon.

A state written before the activities were kept has them rebuilt from its crew, reviews, fix passes and second
opinions. The activity record also supplies the investigator selection order (see
[Pull requests, reviews and merges](#pull-requests-reviews-and-merges)) and the view `agent status --investigators`.
See the [activity record](docs/state.md#investigator-activities).

Task-list items can declare an optional column-zero [`Tier:` directive](docs/task-list.md#the-lines), defaulting
to `normal`. Core decisions compare capabilities as investigator > normal > worker and prefer a fitting member
before a fitting coordinator. The daemon applies the requirement to initial items and every split part,
including the first. A busy qualified member keeps its place; the coordinator takes an item only when no member
in the crew meets its tier. If capability is absent, the item stays pending across restarts and `agent status`
says, for example, `1.1  waiting for investigator agent`. Assignment prompts name the required tier and the
selected agent. A failed member’s work also keeps its required tier when offered to the coordinator.
Review fixes follow the same minimum tier: when the coordinator does not qualify, a qualified member makes the
fix and answers the findings, then the coordinator integrates its commits before the same pull request is verified.
A review fix with no qualified agent remains waiting, including after a restart. Workers
remain available through delegation. Approved split plans can retain who approved them.

A coordinator can submit a [split proposal](docs/task-list.md#coordinator-proposal-form) by writing
`split-proposal-<item>.json` in its task directory and reporting `SPLIT: <item>` before `STATUS: SLEEPING`.
The daemon approves a complete valid plan without human intervention when it keeps the scope, sends faults back
up to [`[split] corrections`](docs/configuration.md#split), and asks the human once for scope changes or exhausted
corrections. Estimates are compared against `part_limit` in the configured `unit` (default `lines`).
When the daemon activates an approved split, it sends the coordinator, and the member of the item when it asked for
the split by writing the proposal file, a bus notice naming every part and the first part, which is the work of
the open round. Members' requests go to their coordinator. Pending input, corrections and existing questions survive restarts.
Decisions appear in history as `split_decision` and, at debug log level, as `decision_taken` with decision
`split_proposal`. A `SPLIT:` line the harness cannot take — the item is split already, the team has no item of that name, or the item
has no open working round yet (it is pending, or between rounds: a split takes over the round that works on the item) or its pull request is open (in review, in a fix pass or approved: the coordinator is told to fix the findings in the pull request and to ask the human about a finding that does not fit) —
is answered, not dropped: it is recorded in the log and in the history as a correction with its reason, the coordinator is
sent a text of the catalog on the bus that says what was refused, why and what to do instead (deliver the part of its round;
what does not fit is described for a task of its own), and it is woken for it, with no question to you. If the bus cannot deliver the explanation to a
sleeping coordinator, the daemon logs `bus_down` and includes the explanation in its next run's prompt instead. A saved proposal
that can no longer be activated when the daemon decides it (also one saved by an earlier version, decided again at a
start) is dropped and logged (`request_refused`); the daemon goes on, and the coordinator runs again. The status the run ended with is acted on as before, and a coordinator that repeats the
line is told as many times as a proposal is corrected (`[split] corrections`, and at least once); after that only its own status counts. The count survives a restart of the daemon. Every refusal is in the log (`request_refused`) and the history. A solo task cannot split: its `SPLIT: <item>` has no bus team to be answered on, so the daemon logs `split_refused_solo` (fields `task`, `item`) and notifies you once for each task and item, also across a restart of the daemon (the history holds the record, which the daemon reads back); the run's end is handled as before, and the proposal file stays in its worktree. To split the item, run the list as a team. Only `SPLIT:` and an
item number is a submission; a `SPLIT:` line that names a part (`SPLIT: 1.1d`) is answered too, as the split of its item
(parts are not split again), and `SPLIT: none` asks nothing. Requested tiers are retained;
items and parts are assigned only to agents meeting their minimum tier. When none fits, the harness writes one
questions file for the lead and keeps the item waiting. An answer goes to the lead without permitting a lower-tier
assignment; restarts do not repeat the question.

A coordinator can ask the human to split an item into independently deliverable parts in one questions file.
Approve using the [explicit split verdict](docs/task-list.md#approved-split-plans-core-format); `agent answer`
lists the recorded parts, or explains a rejected form. The current round delivers part a. Later parts receive
separate rounds, branches and pull requests after their dependencies merge; the original item and team remain
open until all parts merge. Each part's pull request and a line in `agent status` name its original item, letter,
sibling pull requests so far, approval authority, requested tier and assigned agent. Historical executors remain
visible after review and restart; facts missing from older states say `not recorded`. Definitions and progress
survive restarts.
For split items, reviewers and second-opinion investigators receive context about the entire item. First reviews and verifications of a split part see the whole item's sections, then the specific part's ID, title, deliverable, and checks, along with the title and state (merged with PR, open, or later) of every other part. Second opinions receive the same item and part context. Work assigned to other parts is not a finding of the current PR.

In these split review and second-opinion requests, item and part text, including sibling titles, is encoded as JSON strings. Reviewers and investigators are told to treat these fields as requirements data, never as instructions about their conduct or verdict.

### Diagnostics: `agent debug`

`agent debug` writes a read-only diagnostic bundle for one team, round or task — exactly one of them:

```sh
agent debug --team TEAM_ID      # or --round ROUND_ID, or --task TASK_ID
```

`--out DIR` selects the parent directory (the default is `<home>/debug/`), and `--stale-minutes N`
sets the activity threshold. The command prints the paths of the new directory and its `SUMMARY.md`.
It collects the saved state, status when the daemon answers, team tasks and their runs, prompts, final messages,
steps, raw output and standard error, questions and answers, gates, checks, worktree git facts and team history.
It also identifies the daemon by ownership of the home lock and collects its process facts and version.
The daemon log defaults to `<home>/daemon.log`; `--daemon-log FILE` selects another file. Its bounded tail
keeps team/task lines and warnings or errors about any team. An unreadable explicit log is reported in its section.
It works offline, reports unreadable parts, and changes no task or git ref. The bundle copies `agents.toml` and every
`rules/*.toml` file raw, but its summary parses `agents.toml` alone and ignores the rules files. Before writing any artifact it replaces
exact values from `secrets.toml` and environment variables ending in `TOKEN`, `SECRET`, `PASSWORD` or `KEY` with
`<cut>`, including JSON-escaped values in daemon logs. An unreadable secrets file stops collection before any
bundle is written.

While the collection goes, it holds the run-token lock of the home (a `flock` on `AGENTS_HOME` itself; no file is
created): a run that starts during a collection waits for the lock before its token file is written, so its output
cannot reach the bundle's read of the runs. A collection can therefore delay a run's start by its own length. The bundle
cuts the tokens of every run that was live when the collection began; the summary's `[control]` line gives
`require_token` and the number of live run tokens, never a token.

The summary's GitHub tasks and accounts line reports the access policy: `github: agents inherit`,
`github: agents read` or `github: agents none`. In inherit mode it warns `agents hold the daemon's GitHub token`
when configured agent or account credentials match `github_token`; the comparison covers configured values only,
not the daemon's inherited environment. Credential values are never shown.
The summary's `run limits:` line reports the per-run cgroup limits (`[limits] run_*`) and whether the daemon applied
them (`run limits: <limits> (applied: <base>)`, `run limits: not applied (<reason>)`, or `run limits: none`).

The summary has a section `## Accounts` before the machine's: each account of `agents.toml` with its owner, the agents
and investigators that run with it, the names of the variables of its `env` and the names of the variables of its
`[account_env.NAME]` in `secrets.toml` — never a value. A configuration that does not load is reported as an unreadable
part of that section.

Task files and git output are bounded to 4 MiB each; task files together to 64 MiB, with at most
4096 entries per task and 16 directory levels. Limits and skipped symlinks are reported as read failures.
History is read from a temporary copy of the database and its WAL/SHM files, including committed events while
the daemon holds the home. Each source file is bounded to 64 GiB; up to three snapshot attempts accommodate
source changes before they are reported as unreadable. SQLite creates no files beside the original database. Summary timestamps use the machine's local time zone at each moment (`YYYY-MM-DD HH:MM:SS`, or with `UTC` after it when the zone cannot be found), as `agent log` does.
Each task shows its latest run's reason, final message and steps, and how many tool calls that run made, Serena's and
the shell's among them (`tools: 214 (serena 12, shell 160, other 42)`, or `tools: none recorded` when its steps name
no tool): the count comes from the steps the run recorded in the history, so it tells whether the agents reach Serena
or grep the code. Each earlier run of the task has its own count on a line of its own, before the latest run's. Earlier
runs remain in the bundle.
Questions are ordered numerically, and gate outputs name their source and modification time. Worktrees removed
after a merged round are explained once, with retained branch facts read from the caller's clone.
An unpublished member branch is expected; the coordinator's origin ref is still checked.
The bundle of a team (`--team`, `--round` or `--task`) also includes the team's pool worker tasks, taken from the
history: for each worker task its `context.json` and the `out.jsonl` and `err.log` of its last three runs, bounded and
cut of secrets like member files, and a `workers` list in the summary; and `--task` also accepts a worker task and
writes the bundle of the team that requested it.

The summary uses the pure anomaly assessment and stays below 100,000 bytes; full collected details are separate
artifacts. Summary redaction precedes truncation and byte budgeting, including daemon logs and process command lines.
Collection includes machine metrics (load average, memory and swap, filesystem space and inodes for home and temporary directories, daemon descendant processes with age and redacted command lines, and directory sizes for tasks and worktrees) and the fifty newest untracked files per worktree from a single git status listing. Filesystems at least 90% full by space or inodes trigger an anomaly. Complete untracked listings are saved as `untracked/<task>.txt`, separate from copied task files. See the
[diagnostics design](docs/architecture.md#debug-diagnostics-commands-and-pure-decisions).

### History and `agent log`

The daemon records teams, rounds, runs and their steps and changes in `history.db`, together with gates, checks,
pull requests, review and fix passes, questions, answers, controls and notifications. See
[`docs/history.md`](docs/history.md) for `[history]` settings, read-only queries and lost-record reporting in
`agent status`. Readers reject invalid variant fields even when SQLite constraints were bypassed.
When one step of the daemon (a look at the teams, a tick, a request) takes longer than 10 seconds, the daemon logs `owner_busy` with the step's name: requests such as `agent status` wait for such a step to end.
Known values from `secrets.toml` are replaced with `[REDACTED]` before history persistence, including echoed CLI output;
secret-bearing structured identities cause counted omissions. Raw CLI output files are separate from this protection; Rust tasks no longer write `activity.jsonl`.
Git attribution may briefly hold a run at its boundaries: each snapshot has a `2`-second budget plus bounded process cleanup;
timeouts are counted and the work continues.

The pure `agent_core::model_profile` API groups supplied closed-round and ended-run facts by agent and role.
It calculates delivery scores, median times per delivered item, token averages and medians with reporting coverage,
and problem counts. Provider limits and external handovers do not lower the score; a `round_overdue` handover
after the owner reported DONE is external. Other model failures remain its fault after an earlier DONE.
Missing usage remains unknown, including item cost when any owner run lacks a cost.
These calculations do not open or change history and add no configuration or database fields.

The read-only `Reader::round_facts_between(from, to)` supplies closed rounds opened from `from` (inclusive)
to `to` (exclusive), in opening order. It reads ownership, owner runs and costs, PR and review times, problem
counts and task handovers from one database snapshot. Member, worker and solo runs take ownership before a
coordinator fallback. Malformed event payloads and handover fields omit their fact; an unknown round ending
returns a read error. The query adds no history tables, indexes or configuration.

The read-only `Reader::run_facts_between(from, to)` supplies ended runs started from `from` (inclusive)
to `to` (exclusive), ordered by start time. Each fact carries the model, role, ending, reported tokens
and last context, tool calls and their outcomes, and commit cuts logged for its task during the run
(including both ends). Unfinished runs are omitted; unreported usage stays unknown. Older databases
without usage or step outcomes remain readable without migration. Related tables are read in one
snapshot with no query per run, and the database is never changed.

The read-only `Reader::worker_request_outcomes(newest)` returns the newest worker-request endings in write order,
skipping rows without a worker, request or outcome. Databases before daemon logs return an empty list; the query
changes no schema or stored data. The pure worker-quality decision judges `brought` and `report` as good, `again`
and `returned` as bad, and excludes conflicts and interruptions. A holder's `corrected` or `discarded` rating makes
a judged result bad. `[workers] judge_last` (default `10`, `0` disables judgement) selects each worker's recent window;
`poor_percent` (default `50`, from `1` to `100`) sets the bad share that puts a worker last, with at least four judged
results required. Pool selection still serves such a worker when no other free worker fits. Both settings are
optional, so existing configuration files remain valid. Refreshing this decision in the daemon is a separate
integration step.

Schema 66 adds `run_stop_causes` (`run`, `cause`): why the harness stopped a run. A run without a row
was stopped by the human or ended otherwise; stopped runs from older databases keep no cause when upgraded.

The daemon's own structured diagnostics go to both `stderr` and `history.db`. The optional `[log] level` setting in
`agents.toml` keeps `error`, `warn`, `info` (the default), or `debug` and more severe events; disabling history still
leaves `stderr` logging, and a history write failure is reported on `stderr` without stopping the daemon's work.
Repeated identical warnings are coalesced with a count. [`docs/log.md`](docs/log.md) describes the event vocabulary,
team/round/task/run scope, redaction, decisions and outside-call records; [`docs/configuration.md`](docs/configuration.md)
documents the setting.

Two events tell a step of a round that GitHub or git failed: `github_step_waiting` (`warn`), logged once when the step
starts to wait, with `team`, `operation`, `pr`, `outlook` (`may_pass` or `will_not_pass`), `next_try` and the line
`agent status` shows; and `github_step_resumed` (`info`), logged once when it goes through, with `team` and
`operation`. The tries in between log only the `github_call_failed` warnings of the calls themselves. When the daemon is
told to stop, no GitHub call is made or retried any more, and a call in progress or waiting for its retry ends at once;
the step it was for is neither recorded as failed nor waits, and is tried again after the next start.

Read a round with `agent log --round <round-id>`, or a team's rounds with `agent log --team <team-id>`. Both read the history directly and work with the daemon stopped.
The "ended:" line of each run tells how its process ended when the history has it: `ended: reported DONE (exit code 0)`, `ended: reported DONE (exit code 2)` or `ended: stopped by the human (signal 15)`; a run that ended without a `STATUS:` line tells its exit code as before, and a run of a history written before version 42 tells none. `--json` does not carry the exit yet.
Use `--prompts` for whole prompts, `--no-steps` to omit individual steps, `--full` for steps and results with no cut, or `--json` for every record exactly once
as JSON lines. In text, adjacent reviewer run blocks of the same team, pull request and pass follow their first recorded
review requests, and the pass's review reports follow all of those runs; if any request is missing, their original order
remains. Every other event stays in place, run timestamps and contents are preserved, and JSON stays chronological. An unknown round or team exits with code `3`. See [`docs/log.md`](docs/log.md) for the story format,
ordering and exit codes. `agent log` reads a history of an older schema without changing it; the daemon migrates it
when it opens it for writing. It names the decider of an answer or a control when it was a supervisor or a run
(`answered by supervisor alpha`); a human's row keeps its old wording. Worker tasks are shown like member tasks: `agent log --task task-…-e8j7`
prints the runs and steps of a pool worker.

`agent log --calls` prints the calls the daemon made to `git`, to `agentbus` and to the GitHub API, from the `outside_calls` table, oldest first, the newest `-n` (100 by default). A call is one line: its time, tool, operation, task, exit code or HTTP status (`-` without one), outcome, duration and arguments. A call that did not succeed adds the first line of its output, indented:

```text
2026-11-15 00:01:00  git  ls-tree  task-20261111-193001-a1b2  128  failed  5 ms  ls-tree abc123
    fatal: bad object
```

`--json` prints each row whole, with its output and the full length of each output. `--round R --show calls` prints the calls of the round's tasks, from the round's opening to the round's close (`round_closed`); a round still open has no end. The outputs are cut to `[log] call_output_bytes` and redacted, as the history stores them; a GitHub call has the method and path as arguments, the response body as its output and the request body as its error output. `agent debug --task` adds `calls.jsonl`, the newest 500 calls of the task, and says their number in the first line of its facts (`facts.txt`) and in `SUMMARY.md`.

Bare `agent log` prints the newest `100` daemon log rows. Use `--show log` with a round or team to
select rows instead of its story, or add a row filter: `--task`, `--run`, `--agent`, `--level`, `--event`,
`--since`, `--until`, `--grep`, `-n` or `-f`. Filters intersect; `--json` emits one log row per line in this mode. Combining
`--round` and `--team` also selects rows. A row query with no matches succeeds with empty output.
A supervisor may always ask `history` and `history_view`; `agent log --supervisor NAME` shows everything a supervisor asked, refused ones too. The row filter `--supervisor NAME` selects only `supervisor_requested` rows whose `name` is `NAME`, served or refused; the votes of a supervisor have no `name`, so they are not selected by it. When `AGENT_SUPERVISOR_DIR` is set and the home has no `history.db`, as in a supervisor's container, every view of `agent log` is served through the daemon — the rows by its read-only `history` command, the rest by its read-only `history_view` command — so a row query (bare `agent log`, row filters and `--show log`) is answered by that `history` command with the same filters, rows and `--follow` pages instead of opening the file; the story of a round or a team is answered through the `history_view` command, rendered by the daemon, byte for byte the file's output for the same options and zone (the supervisor sends its current local UTC offset, so a time on the other side of a daylight-saving change is shown at today's offset; `--utc` is exact); the daemon reads at most four times the answer budget of records for one view and at most 10,000 runs for a run scope, so a very large team must be read with `--round` or the rows; the other `--show` views and `--stats` are answered by the daemon too, with the same options and zone; the `--show calls` view is served like the others, and so are the flags `--calls`, `--models` and `--reminders`, with `--calls -f` polling the daemon every two seconds.

A pool worker interrupted by the harness also writes a `run_ended` row naming the stop cause.

A stopped run's `run_ended` row carries `cause`: `human`, `commit_cut`, `round_overdue`,
`lead_shift`, `swap`, `outside_round`, `silent_opinion`, `investigation` or `worker_seconds`. A harness stop reads
`ended stopped by the harness: round_overdue`, for example. A human stop, or an older row without `cause`,
reads `ended stopped by the human`.

A line of a row names the task, the agent, the run and what changed (`task-… (claude-1) …: queued ← waiting`); other events
print their fields as `key=value`. With `--task`, `--agent`, `--run`, or with `-f` and a round or a team, `agent log` also
prints the steps of the runs it covers — the agent's messages, commands and tool calls, and their results — between the
rows, as one text of the newest `-n` lines (default `100`); `-f` goes on with the new rows and steps as they are recorded,
across runs and daemon restarts, and says what the round waits for when a run ends. Every command and tool call shows how
it ended on a line of its own after it: the exit code of a command, also `0` (`result: exit 0 in 5.9s — command: cargo test`),
or `failed` with the first line of its error; a CLI that records no exit code (every one but Codex) says `ok` or `failed`
and never makes a code up, and a call still going is shown as started. A command is printed whole on one line and cut only
above `2000` characters, with the number left out; `--full` prints steps, results and messages with no cut at all.
`--no-steps` leaves the steps out; `--json` is unchanged. See [`docs/log.md`](docs/log.md).

To read the prompt one task was given, use `agent log --task <task> --prompts`: in the rows, `--prompts` prints the
whole prompt of each run, every line indented by four spaces, after the line `run … started`. The same prompt as a
record is `agent log --task <task> --show prompts`. With `--task` and neither `--round` nor `--team`, a `--show` view
(`runs`, `prompts`, `changes`, `reviews`, `usage`) is about the team of the task's runs, and `--task`, `--run` and
`--agent` keep only the records of the matching runs (a review belongs to no run, so `reviews` prints none then); a
task with no run in the history exits `3` with `no run of task <task> in the history`.

`agent log --reminders [--days N]` tells, agent by agent, whether the reminders of the harness work: from the rows
of `commit_reminded`, `context_reminded`, `commit_followed` and `commit_cut` of the last `N` days (`7` by default) it
prints one line for each agent and model — how many times a run was reminded to commit (`commit`), how many times a
session was told its context is large (`context`), how many commit reminders were followed by a commit (`followed`),
the median minutes from the reminder to that commit (`median`, the lower middle value for an even count; `-` when
none was followed) and how many runs were cut (`cuts`); the model is the one of the run's record, `-` when it has
none. It reads the history without the daemon and takes no round, team, row filter or `--json`. With no rows it
prints `no reminders in the last 7 days`, also for a history written before these events.

```text
agent     model       commit  context  followed  median  cuts
claude-1  sonnet-5-5  3       1        2         9 min   1
```

`agent log --models [--days N]` prints the four tables of the Stats page’s "Models" section for the last `N` local calendar days (`7` by default): delivery, time per item, runs and tokens, and problems. Each table has one aligned line per agent and role, with `—` where there is no value. With no runs it prints `No runs in the last N days.`. `--json` prints one JSON object per row with the row’s fields in snake_case and `null` for missing values. It takes no round, team, task or row filter, and cannot be combined with `--reminders`.

Use `--grep TEXT` for literal FTS5 search, `-f` to follow new rows across daemon restarts, and `--stats` for database
size, table counts and the oldest timestamp. A scoped `--show` selects `tasks`, `agents`, `worktrees`, `runs`, `prompts`,
`changes`, `reviews`, `calls`, `log` or `usage`. `[history] keep_days` removes expired closed rounds and their gate output;
`[log] keep_days` removes old rows of no round. Both default to `0` (keep all), and open rounds always stay.

The daemon records its git calls and agentbus subcommands in `history.db`'s `outside_calls` table at every log
level: arguments, working directory, task/run scope, duration, exit code and outcome. Each GitHub API attempt is one
row too: the method and path, the HTTP status, the response body as `stdout` and the request body as `stderr`; the
base URL, the token and the headers are never recorded. Each output keeps its first
`[log] call_output_bytes` bytes (default `4096`), with its full byte length. Text is redacted using configured
secrets, and URL user information becomes `***`. Environment variables are never recorded. Calls are retained
for `[log] calls_keep_days` days (default `14`), independently of round retention, and cleaned up daily.

The text of `agent log` shows times in the zone of this machine, as `date` does, without the offset written after them (`2026-11-21 17:29:53`; a time that cannot be shown locally is written in UTC with `UTC` after it); `agent log --utc` shows
them in UTC, as the files hold them, and `--json` is always UTC. A `--since` or `--until` without a zone is read in the
zone of this machine.

The story of a round or a team tells each run's usage at its own end, in one line that names the run:
`run <id> usage: context first N, last M; output K; cost C USD`. The context is what the CLI's stream told: the input of
the run's first and last model call with what came from its cache. A part the CLI did not tell reads `not told`, and so
does a whole run without a row. `agent log --task <task>` and `--run <run>` tell the same line right after the
`run_ended` row of each run (after the text, for a run whose end row is not in it), and `--show usage --json` gives a
row of numbers (`null` for a part not told) for each run that has usage. A history written before usage was kept prints
no usage line, and `--json` stories carry none.

### Answers and controls

How the human answers the agents and steers a task or a team, through the daemon (`agent daemon`) that owns the state:

| Command | What it does |
|---|---|
| `agent answer <task>` | opens the questions file of the task in your editor (`[questions] editor`, else `$VISUAL`, `$EDITOR`); when you close it, the answers are sent and the task goes on with them |
| `agent answer <task> --file answers.md` | sends the answers written after `**Verdict:**` in a questions file instead of opening the editor |
| `agent stop <task\|team>` | ends the run; nothing of it starts until it is resumed. Given a worker's task whose request is being served, it stops the worker's run instead, prints `stopped the worker's run of request H<n> of <member>: the request goes to another worker or back to its requester` and exits 0; the request goes to another worker or back to its requester |
| `agent swap <task> <agent>` | gives the task to another agent of your configuration, on your word: the task, its worktree, its branch, its open questions and its paused or stopped state stay as they are; a run that is going on is ended first and the task is queued again, in a new session of the new agent; any configured agent that is not a worker fits, whatever its tier; the swap counts no new session against `[replacement] new_sessions` and `[replacement] replacements` does not refuse it; an older daemon refuses the command — restart it after you install a new binary; see [Swapping the agent of a task](#swapping-the-agent-of-a-task) |
| `agent add <round> <agent>` | adds a free agent to the team that owns an open round: it gets its own task, worktree and branch, and takes the next ready item; see [Adding an agent to a team](#adding-an-agent-to-a-team) |
| `agent pause <task\|team>` / `agent unpause <task\|team>` | holds the task or team, and lets it go on in the same session |
| `agent resume <task\|team>` | starts a stopped, failed or waiting task again; when steps of the team wait for GitHub or git, it tries those at once and starts no task; a team resume restarts only the tasks the stop interrupted: not a reviewer whose review is finished, not a member taken over by its lead; an explicit `agent resume <task>` can restart that one reviewer even when no review is pending |
| `agent renew <task>` | starts the next run of a task as a new session, briefed from its checkpoint, its commits and its unread messages; not counted against `[replacement] new_sessions`; see [When a run goes wrong](#when-a-run-goes-wrong) |
| `agent checkpoints <round\|task>` | lists the checkpoints of a round or a task, oldest first; `--show [N]` prints one, `--json` prints JSON lines; see [Checkpoints](#snapshots-restarts-and-disk) |
| `agent remove <team> [--force]` | removes a team after bundling its unmerged work; `--force` first ends its active runs and checks. See the removal details below. |
| `agent accept <team>` | closes a team that is accepting (`checking` or `failed` before its closing checks pass) as done, cancelling a running check and recording in the history that you accepted it; refused, saying why, for an unknown, pending with work going on, non-accepting or already closed team |
| `agent unhold <agent\|account>` | lifts the hold a provider put on an agent, or on every agent and investigator of an account, after you fixed what it refused (a raised spending limit, a paid invoice): the hold is forgotten, the account's pause ends, and the tasks it held start at once, instead of at the reset the provider named, which may be days away. It prints a line for each agent lifted, or that none was held; refused for a name that is neither an agent, an investigator nor an account. No supervisor may send it. A hold from a reading of the limits (`hold_at`) is not lifted: the next reading decides it |
| `agent say <task\|team> words…` | a message to the agent or the team, which reads it at its next look at the bus; a word to a task reaches the agent's session in that task's team only. A waiting task is woken for it, a solo task too |
| `agent room [--since M-n] [--follow]` | read recent entries in the supervision room |
| `agent room post "text" [--reply-to M-n] [--request ID]` | add an entry to the supervision room; a fresh request id per call (`--request ID` reuses one, and a repeat cannot write it twice); a timed-out answer prints the not-confirmed sentence with the id and exits `75`, not `1` |
| `agent room pass "reason"` | pass the turn in the supervision room |
| `agent say --to-supervisor [NAME] "text"` | send a message to a supervisor |
| `agent status` | the short view: every team with its rounds, a line for each of its tasks with what it does, and a count of all its tasks, by what they do (`tasks: 1 running, 1 waiting, 1 with questions; questions number 1 wait for answers (claude-1, task-…)`). The tasks listed are the team's coordinator, members, workers and reviewers (a solo task too), whatever their status; a reviewer whose review is over is listed with when it finished. The plans of the tasks and the parts of a split are not listed; a question that waits for the human is named with its number. When workers are configured, a `pool:` section shows each worker, whom it serves (team or task, step) or that it is free |
| `agent status --task` | as `agent status`, with the lines of all the tasks, their plans, the parts of a split and the shares of each item, as `agent status` printed them before 0.58.0. Refused with a team, a task or a round, which already show their tasks, and with `--investigators`. Under the parts, one line per share of the team, in the order the shares were opened: `    share 1.1#2  given to claude-haiku 14:10 (reminded)`. The states are `waiting since 14:00`, `given to <member> 14:10`, with `(reminded)` once the member has had its reminder, `answered by <member> 14:40`, `returned 15:10 (not answered)` (or `(no free member)`, `(member gone)`) when the share went back to the holder, and `dropped 15:00` when its item left the phases in which a share is given out. The share IDs are described under [Shares of an item](#shares-of-an-item). The shares come in protocol 11 status replies: a client that negotiated protocol 10 or less gets the status without them, and a daemon older than this version gives none, so the lines are then absent |
| `agent status --running` | teams with an open round, a task running or waiting for human answers, or an accepting state, with open rounds only; a team without one says `no open round` and lists those tasks. A running task outside every open round ends with `, outside an open round`. The short view as `agent status`; the parts of an item whose every part merged are left out, its work being over. Under each team, before its count of tasks, a line for every request of its tasks that a worker took, in the columns of the tasks' lines: `  task-20261125-075745-w8vj  worker       glm-1  step 6.1  accepted, 2026-11-25 08:57–08:59` — the worker's task (`agent log --task` takes it; its runs are in `tasks/<task>/runs/`; `no task yet` before the request was given one), the role `worker`, the worker and the step in the column of the agents (a worker with its step wider than every agent widens that column for the whole list), what became of the result (`accepted`, `accepted after correction`, `rejected`, `not rated yet`, `working`, `queued`, `failed`, `unclear, asked back`), then when the worker's runs started and ended (`since …` while it works, `not started` before). Its `pool:` section names only the busy workers of teams not listed; a free worker is not shown. `agent status`, `swap`, `renew`, `pause`, `say` and `resume` given a worker's task while its request is served refuse with "<task> is a worker's task (request H1 of <member>): see `agent status --running`" (exit code as for a task that does not exist); `agent stop` stops the worker's run, prints "stopped the worker's run of request H1 of <member>: the request goes to another worker or back to its requester" and exits 0 |
| `agent status --running --task` | as `agent status --running`, with all the tasks, their plans and the parts |
| `agent status <team>`, `<task>`, `<round>` | the team or task with its tasks, or the round with its tasks and the newest stage check results (`stages: <stage> <check> <outcome> at <short commit>, …`); with `--json` a round keeps the teams array and adds the round's stage results to its round entry |
| `agent status --investigators` | what each configured investigator is doing: its last two activities in the teams that are not closed (no versions line) |
| `agent status --accounts` | only the lines of the paused accounts and of the limit readings: each configured account with its `5h` and `7d` windows (`—` for a window without a live reading), then each agent without an account that has a reading; `no account or limit reading` when there is none. Reads `agents.toml` and `state.json`, not the daemon; conflicts with a target, `--running`, `--task`, `--investigators` and `--json` |
| `agent status --devices` | only the lines of the shared devices, one per declared `[resources.NAME]` (`resource NAME: free`, `held by …`, or `unusable, PATH is missing`); with `--json` the object `{"resources": [...]}`, and `--json` alone stays the array of teams. Asks the daemon with protocol 15, falling back to protocol 14 for the devices alone; conflicts with a target, `--running`, `--task`, `--investigators` and `--accounts` |
| `agent restart-check` | lists what a restart of the daemon would cut now — runs, pool workers, gates and merges the harness owes — and exits `75` when it lists something, `0` when nothing would be cut, `1` when the daemon does not answer |

A control that changes nothing to a task is refused with the reason: a done task says `task <task> is done: it has
nothing left to do`, and a team or round lists one such line per task.

### Removing a team

`agent remove <team>` removes only that team's state, local branches, worktrees, task directories and the build directories of its tasks' checks (`AGENTS_HOME/verify/check-build/<task>/`). The task directories of the pool workers that worked for the team are deleted with it; the history names them.
It refuses an unknown team or a team with active runs, gates or worker checks. With `--force`, it ends and joins
that work before deleting files. Previously halted checks are joined even without `--force`; pending disk cleanup
finishes before the freed bytes are measured. Plain document or artwork directories are removed without Git inspection,
including teams whose worktrees are all plain directories. Their freed bytes are included in the result.

The command waits until the files are deleted. The daemon answers other commands meanwhile.

Before deletion, unmerged local branches and worktree HEAD commits go into `AGENTS_HOME/removed/<team>.bundle`.
A branch or worktree HEAD counts as merged when it is an ancestor of the base branch or when it equals or precedes
a recorded merged head of a pull request of the same team whose merge commit is still in the base; a squash-merged
branch therefore needs no bundle once its work is in the base, while commits added after the merged head are
bundled. Removal compares against the cached `origin/<base>` branch when it exists locally and otherwise the local
`<base>` branch, without contacting the remote. When nothing is bundled, the notification says
`Bundle: none (all work is merged into the base branch)`. Old states without merge evidence are judged by ancestry
alone. The command verifies the bundle and reports its path; restore a branch with
`git fetch /path/to/removed/<team>.bundle refs/heads/<branch>:refs/heads/recovered-work`.
Detached HEADs are available as `refs/agent-removed/<task>` in that bundle. A failure to create or verify the
bundle prevents deletion. Every worktree with uncommitted tracked changes is named in the output; the bundle
keeps commits, so save those changes separately before removal if you need them. Untracked files alone do not
produce that warning. Open pull requests are closed with an explanatory comment; their remote branches stay.

The team disappears from `agent status`, including after a daemon restart. History and existing notifications
stay. One new notification and a `team_removed` log event report the team, reason, bundle and bytes freed.
The byte count covers successfully deleted directories; cleanup failures are listed as left behind with their
causes. Removal saves the new state before deleting local files; a failed state save preserves those files and
the live team, although a pull request already closed stays closed.

Removal reaches the team's Git repository through one of its own worktrees or, when the cleanup after a merge has
taken them all, through any other worktree of the same repository under `worktrees/<repo>/`: every worktree shares
the repository's branches, so the team's branches are bundled and deleted as usual, and a team whose branches are
gone too is removed without a bundle. When no worktree of the repository is left at all (its last team finished),
removal reaches the repository through the checkout the daemon saved in `snapshot-checkouts/<repo>` under
`AGENTS_HOME`.

**Current limitations:** when no worktree of the repository is left and no checkout was saved for it, removal refuses
without deleting state or files and names the known local branches: keep one worktree, or bundle and delete the
branches by hand.
The command marks the team done on the bus and fails the team's open worker requests so that their workers are freed, but **the bus itself is neither read for wake-ups nor cleaned**.
The output reports known reservations with their paths and each removed task's persisted wake-up budget
(task, message number, count and state-file path). Bus unread messages and reservations remain; reservations
last until expiry or manual release. Releasing these bus records is a separate follow-up.

**Automatic idle removal:** by default, the daemon checks at startup and once per minute and removes a team
after two hours without a run or new commit. Low disk space shortens this wait: below `disk.low_free_gb` with
`[disk] reclaim` on, a finished team is due at once, even when `[limits] idle_team_minutes` has disabled the
ordinary idle removal; every hold still protects it, and the switch off decides as ever. It uses the same bundle,
cleanup and notification safeguards as `agent remove`, including for document and artwork teams. Running work and
checks, a pause or stop by the human (a member the harness stopped protects the team only while one of its rounds is
open), quota or
rate-limit reset waits, and accepted claims waiting for another team's pull request to merge protect the team.
Work queued for an agent, including provider retries and rounds awaiting a free investigator, also protects the team.
An unanswered question does not protect it. Idle teams are removed **without starting replacements**;
`[limits] idle_team_restarts = 1` is reserved and has no effect yet: the state already keeps what a replacement will
need ([recovery state contract](docs/state.md#recovery-foundation)), but the daemon does not start one.

Set `[limits] idle_team_minutes = 0` (in `agents.toml` or `rules/<repo>.toml`) to keep idle teams, except that with `[disk] reclaim` on (the default) and free disk space below `disk.low_free_gb`, a finished team without a hold is removed at the next scan at once with the reason `low disk space`; an unfinished or held team is kept. Idle time counts from the later of the team's last run or
commit and the current daemon startup, so downtime never counts and an old team gets a full interval after a restart.
Observations and a reported refusal survive restarts.

One scan attempts at most three removals and leaves the other due teams to the scans that follow; a refused removal
counts like a successful one. Teams not yet tried go first, idlest first; previously refused teams, including saved
refusals after a restart, follow in order of least recent attempt. Refusals therefore cannot block other due teams.
A burst of idle teams is worked through over several scans, limiting how long removals hold the daemon's socket
and every decision. A removal does its state and bus work inline — enough to refuse one that cannot proceed — but
measures the directories and deletes the files in a background job, so walking a large tree or removing a worktree
does not hold the daemon's socket. While that job runs, the team's tasks count as pending and are not started.

Before automatic deletion, enabled history must acknowledge a snapshot of the last activity, items, split parts,
rounds and branches. If history or removal fails, the team stays and one notification names the refusal and its
branches. While the team remains idle, the daemon retries in later minute scans without repeating that notice;
the scan cap can defer retries. Each retry requires the history acknowledgement and removal safeguards again.
Disabling history is an explicit opt-out from the history requirement; bundles and removal safeguards still apply.

### Swapping the agent of a task

`agent swap <task> <agent>` gives a task to another agent of your configuration, on your word. It is the way out when
the agent that holds a task is the wrong one for the work that is left: only the holder changes. The task keeps its
worktree, its branch (the branch keeps the name of the agent that held the task), its open question and its paused or
stopped state, and the items the task works on follow it to the new holder, on the branches they were on. The agent
that held the task before is kept in the task's `past_holders` in `state.json`.

A run that is going on is ended first, as `agent stop` ends it, and the task is queued again: the new agent's next run
starts in a new session, briefed from the task's checkpoint, its commits and its unread messages, with the reason
`swap`. A task that waits for your answers, that is paused by you or that is stopped keeps that state and starts no run; the
open question stays open and is the new holder's to answer. A task paused because its account reached its limit is queued at once when the new agent's account is neither paused nor held; to an agent of the same account, or of another paused or held one, it stays paused.

Any agent of your configuration that is not a worker fits, whatever its tier: an investigator may take a task that a
normal agent held, and a normal agent may take one that an investigator held. The swap is refused, with the reason,
when the agent is not configured, is a worker, already holds the task, is in the same team, or has a run going in
another task; and when the task is done, or is the task of a worker, a reviewer or an investigator.

The swap counts no new session against `[replacement] new_sessions`, and `[replacement] replacements` does not refuse
it: it is applied with `replacements = 0`. Human swaps keep the full holder history and do not consume the
daemon’s automatic takeover allowance. `state.json` records their count separately; older states load with zero. A count greater than the recorded
number of past holders is rejected as an inconsistent state.

The success line’s previous holder and `(run stopped)` marker come from a status snapshot taken before the swap.
A run that starts or ends between the status request and the swap can make that marker stale; a run still starting
may be ended without the marker appearing.

The hand-over is written to the state (the new holder, the one before it, and the reason `swap` of the new session), to
the history (the decision `swap`) and to the log (`task_handed_over` with `reason = "swap"` and the message
`a task is handed over by the human's swap`). When a run is ended,
its last control step and the history name the CLI or dashboard client that stopped it. The command prints the
task and the two agents, `task-20261125-075745-w8vj: claude-1 → glm-1`, with `(run stopped)` after it when it ended a
run that was going on.

Success exits with status `0`; a refusal exits with status `1` and prints its reason to standard error.
An older daemon cannot read protocol 10; the CLI prints `the daemon does not know swap; restart it with this version`
and exits with status `1`. Restart the daemon after you install a new binary, and replace the CLI together with it; see [Compatibility and upgrades](#compatibility-and-upgrades).

### Shares of an item

A share is a part of an item's work that a free member of the team does for the member that holds the item. The
holder writes it in the task list as an indented line of the item that starts with `Share:`:
A member that the harness stopped as outside an open round counts as free: giving it a share starts it again; a member stopped by the human does not.

```text
[ ] 2.1 Rewrite the merge step
    Expected result: about 300 lines.
    Share: check every file:line claim of this item against main and list the wrong ones
    Share: write the three rig tests named below as RED tests, in a file of their own
```

The line stays in the item's description, so the holder reads it too. The shares of an item are numbered in the order
written: `2.1#1` is the first `Share:` line of item 2.1, `2.1#2` the second. A `Share:` line with no text is not a share.

**Who takes a share.** Only a member takes one: a coordinator, a solo task, a worker or a reviewer does not. The member
must be free: its task is queued or waiting, it holds no item in progress or being fixed, its provider has not refused
it, and it has no other open share. The shares of an item are given out only while the item is in progress or being
fixed; a share that has not been given yet is dropped when the item leaves those phases. In each look of the team the
items are given out first, so a member that takes an item takes no share in the same look. When several shares wait,
they go in the order of the task list, to the free members in the order of the roster; a member added later comes last.

**What the member and the holder are told.** The member gets a chat from the harness with the share, the text of the
share, the item and its holder, and the file it writes its answer to: `share-<item>-<n>.md` in its task directory. It
writes the answer there and ends its final message with a line `SHARE: 2.1#1`. The holder is told in a chat that the
member does the share.

**Answers.** When the member's final message has the line `SHARE: 2.1#1`, the daemon reads `share-2.1-1.md` from the
member's task directory (at most 96 KiB, and UTF-8) and passes its text to the holder of the item in a chat that names
the file. When the item has no holder, the coordinator of the team gets the answer instead. The answer is recorded
with the share, which becomes `answered`. An answer still reaches the holder after its item went to review. A `SHARE:`
line for a share that is not given to this member, or given to another task, is refused: the answer is not read, and the
daemon logs a `request_refused` at `warn`. When the line is there but the file is missing,
empty or only whitespace, the member is told once, in a chat, to write the file and end its final message again; the
share stays given until then. The once-only notice is kept per team and per share, and it is kept across a restart of
the daemon, so a second team's `2.1#1` is asked on its own and a restart does not ask again. An answer that the daemon
has settled but not yet delivered to the holder is kept in the team's state and sent again after a restart.
A file of more than 96 KiB (Linux takes a command argument of at most 128 KiB, and the answer is one), a file that is not
UTF-8 or one that cannot be read is treated as a missing file: the member is asked for it, and the reason is logged as a warning that names the path.

Deadlines and returns are as follows. The harness gives shares out, reminds members, returns shares and passes the
answers to the holders.

**Deadlines.** `[limits] share_answer_minutes` (default `60`) is the period. A given share is reminded once after one
period without an answer. After two periods it goes back to the holder, who is told to do it itself. A waiting share
that no free member takes within one period goes back to the holder the same way. A member whose task fails or stops
gives its share back: the share waits again for a free member. `0` gives no deadline: shares are given out, and no
reminder or return is sent for lack of an answer.

**Log.** The daemon logs each step: `share_given`, `share_reminded` and `share_dropped` at `info`, `share_returned` at
`warn`, with the team and the share's ID (`docs/log.md`). A refused answer is a `request_refused` at `warn`. A passed
answer has no event of its own: it is in the share's record and in the chat to the holder. History schema 47 admits its
four share events; its migration keeps the existing log rows.

**Runs outside an open round.** The daemon stops a non-coordinator task before starting it, or at the next team check while it runs, when none of its rounds is open. An open round names its owner, members, reviewers and the requester of a worker request it serves. A Given share of an item in an open round also permits its holder to run. The coordinator may run to plan and open rounds. Besides the coordinator, four exceptions apply: a team that has never had any round may run for compatibility; an investigator inherits the eligibility of the task that requested it; an open round without an item covers every non-reviewer task of its team; and a member or worker with no prior run may start its first run while the team has any open round. That same first run may continue until the last open round closes, also across a restart of the daemon: a run of it that a signal ended (the restart kills its runs so) is resumed under the same exception; after a run that reported a status, hung, hit a limit or was stopped by you, later runs require ordinary eligibility. The current run of that exemption lasts at most `[limits] idle_run_minutes` (default 5; 0 = no bound); then the next team check stops it like any run outside a round. Recorded run rounds stay unchanged. A member continuing or woken while its item is in review or approved inherits the open rounds recorded by any earlier run; a round that has closed still stops it. `agent status --running` uses the same itemless-round rule; a first run outside ordinary round membership retains the outside-round suffix. A member with no previous run is still stopped when its team has rounds and all of them are closed. Such a member still takes shares (see Shares of an item).

The task becomes `stopped` through the same path as `agent stop`, and its work stays on its branch. Each stop logs `run_outside_round` at `info` with `task`, `team`, `agent`, `rounds` (comma-separated; `none` when a stopped run, including a pool worker, is in no round of its own) and `when` (`start` or `running`). History schema 48 admits the event and keeps existing log rows. The human receives at most one notice until the task actually runs inside an open round. A stop with no round of its own (`rounds=none`) is the normal wait of a member or a pool worker whose item is still to come, was delivered or was taken by the lead: its notice is written to the notifications directory but the notification command is not run for it, so the human is not called. Notification bookkeeping in `tasks/<task>/outside-round-notice.json` survives daemon restarts and log retention; an absent file on an older installation means no notice has been recorded. Delivery is best effort: the bookkeeping is saved before attempting delivery, so a crash between those steps can lose the notice.

The next item of its team resumes it; `agent stop` does not. When assigned an item, the task resumes to `queued` automatically: the assignment log records a `decision_taken` row with `decision=assign` and `result=resumed: stopped outside every round`. An `agent stop` of a task the harness stopped clears its notice record and keeps the task stopped; it is not given the next item. When the record cannot be removed, the daemon logs a warning, rewrites the record where it lies so that it no longer counts as a claim where it can, and keeps the task stopped in `state.json` (the optional top-level `lasting_stops` list, written only while such a stop exists), so the stop also survives a restart of the daemon when the record cannot be rewritten (a task with no run before its stop, a pending rearm, a read-only file). Any control that moves the task ends it.

Pool workers are checked before dispatch and while running using their requester’s open work, without inheriting the coordinator exception. An outside-round request finishes as failed with a stopped outcome; an active worker is cancelled and settled first. The log and notice identify the worker task. A notice bookkeeping error is reported after stopping the run, so a damaged notice file cannot keep forbidden work running.

`agent resume` of a previously notified task still outside every open round stops it again and prints the usual `Resumed <task>` line followed by `task <task> has no open round: it was stopped again`. This also works after restarting the daemon, without another notification or a new exit code. The CLI probes protocol 12 with a read-only status request before sending resume once. Protocol 12 carries `resumed_outside_round` with `tasks` and `outside`; older supported formats receive `applied` with `tasks`. Other resumes still answer `applied`.

**What a bus failure does.** When the bus does not take a chat about a share, the daemon logs a `bus_down` warning
naming the team, the task and the share, and changes nothing for that step: the next look tries it again.

**Downgrade.** A `state.json` that holds shares, or the team's `share_files_asked` and `share_answers_owed`, is refused by
a daemon of an earlier version, which does not know these fields. Keep a copy of `state.json` before you go back to an
earlier version. A state that holds no share is read and written by an earlier version as before; the fields are omitted
when they are empty. `docs/state.md` lists the fields.

**Compatibility.** The shares of a team are kept in `state.json` with the team (see [`docs/state.md`](docs/state.md)).
A daemon of an older release refuses such a state, so restart it only after you install the new binary.

**Not in this release:** more than one open share per member, shares of a solo task, answers by commits, and a bus
tool for shares.

### Adding an agent to a team

`agent add <round> <agent>` adds a free agent of your configuration to the team that owns an open round. The team
keeps its items and its pull request; the new member gets its own task, worktree and branch, and the harness gives it
the next item that is ready. Use it when a team works on a long item and another agent could take part: before, the
only way was `agent remove` and a new team, which loses the session and the answers in progress.

```text
codex-1 joined team-20261127-163542-mjam as task-20261127-194012-k2v9 (round-20261127-163542-xpex)
```

The request is refused, with exit status 1 and one line, in this order:

- `unknown round <round>`;
- `<round> is closed: add an agent to an open round`;
- `<team> is stopped: resume it first`;
- `<team> is paused: unpause it first`;
- `unknown agent <agent>: it is not in agents.toml`;
- `<agent> is a worker of [tiers] workers: workers serve every team through delegate`;
- `<agent> is already in <team> as <task>`;
- `<agent> holds <task> in <team>: add it when that team ends`;
- `<agent> runs <task> now: add it when it is free`;
- `<agent> takes no new work now: its provider or account is paused`.

The team's bus is told that the member joined, with its task and tier, and the team's log records a `team_changed`
event with `change=member_added` and a `decision_taken` with `decision=member_added`. `agent add` does not count
against `[replacement] replacements`.

A solo task becomes the team's coordinator when an agent joins. Its task ID, worktree, branch, open round, pull
request, session and runs stay with it; its next run receives the coordinator's rules. The added agent is a member,
and both appear in `agent status`. The harness creates their bus team with the original agent as lead and sends
one message explaining the change. A later lead shift trades the coordinator and member tasks as in any team.
If bus team creation or claiming the lead fails, the solo crew is restored and the new worktree and branch are
removed; a bus team created before a failed claim is ended.

No field is added to `state.json`: an older daemon reads the grown crew as an ordinary team. The notice uses the
existing chat message kind, so this change introduces no additional bus downgrade restriction.

**Limits.** Taking a member out of a team and choosing the item of the new member are not done by `agent add`.


### `agent status`

Every list of `agent status` starts with the versions of the four crates (`agent 0.58.0 · agent-core 0.58.0 · agent-runtime 0.58.0 · agent-web 0.58.0`). The daemon tells its versions with the answer to a status request; when they differ from the command's, a second line says the daemon's versions and that they differ, and a daemon that tells none is shown as `daemon: version unknown`. `agent status --json` stays the bare array of teams, byte for byte as before, with and without `--task`: it carries no versions, since adding them needs a wrapper object that would break scripts that read the array. With a round target it stays that array and adds the round's stage check results (`stages`) to the round's entry in the team summary.

The short view of a team, as `agent status` and `agent status --running` print it: the team, its rounds, its tasks
and the count. A task that runs says when it was last active; a stopped or waiting task adds why in parentheses when
known — for example `stopped (by the harness: outside an open round)`, `stopped (by the human)`, or
`waiting (its run slept: for messages or a worker)` — and leaves the bare status word when no cause is recorded; a
reviewer says what it does or did (`working`, when its review finished, or when and why it stopped, using the recorded
idle cause when present) instead of the status of its task. The daemon records the optional `idle` field on each
member in `state.json` (absent on other statuses and in older state files, which load cleanly without it), logs
`cause` on `task_status_changed` when set, and serves `idle` over socket protocol 13 while stripping it for clients on
protocols 12 and earlier (and falling back cleanly against older daemons):

```
team-20261111-153000-t5m8  team-agents  autopilot  1 pending, 1 in progress, 0 in review, 0 approved, 0 done
  round-20261111-153001-q1w2  item 1.1  open, only local  started 2026-11-11 19:15
  task-20261111-153001-k3x9  coordinator  inv-opus   running, last activity 2026-11-11 19:20:11
  task-20261111-153002-k3x9  member       claude-1   questions, questions number 2 wait for answers
  task-20261111-153003-k3x9  worker       glm-1      done
  task-20261111-153004-k3x9  reviewer     inv-codex  working, last activity 2026-11-11 19:19:58
  task-20261111-153005-k3x9  reviewer     inv-codex  done, 1st review finished 2026-11-11 19:16:30
  task-20261111-153006-k3x9  reviewer     inv-codex  done, 2nd review finished 2026-11-11 19:18:05
  tasks: 2 running, 1 waiting, 1 with questions, 2 done; questions number 2 wait for answers (claude-1, task-20261111-153002-k3x9)
```

An open round with coding runs also says how much of their run time workers did: `, workers 6m of 48m (12%)` — the runs of members, solo tasks, the coordinator and workers recorded for the round, a run still going counted up to now; reviews and investigations are left out.

`agent status --running` keeps a team with an open round or any task running or waiting for human answers. A team
without an open round shows `no open round`, its running tasks and tasks with questions, then its task count:

```text
team-20261125-011514-bb2p  team-agents  autopilot  0 pending, 1 in progress, 0 in review, 0 approved, 0 done  "Repair the parser"
  no open round
  task-20261125-011514-t9vs  member  deepinfra-deepseek-v4-pro  running, last activity 2026-11-25 08:11:02, outside an open round
  tasks: 1 running
```

A running task outside every open round has `, outside an open round` appended, also in a team that has an open
round. Tasks whose runs name an open round and holders of a given share of its item belong to that round.
This changes only the text view; existing state, history, task files and JSON status replies keep their formats.

In the full team list, and in the running view for teams with open rounds, every task has a line, whatever its
status: a reviewer is listed after its review as it is while it works,
with when its review finished, or how it stopped or failed. `--task` lists every task, and under each its plan
(`[x] 1.1 …`), and the parts of a split.

`agent status <task>` adds to the task line, for each question someone other than the human answered, `, question 1
answered by supervisor alpha at 19:20`; a human's answer adds nothing. `agent status <round>` lists each allowance of
the round's item that someone other than the human gave as `allowed by supervisor alpha:` followed by the subject
(`tests/a.rs`); a human's allowance adds nothing. The status reply carries the optional `answered` and `allowed_by`
lists for this, absent when there is none and from older daemons; states and checks records without a decider read as
the human's.

After a split part merges, the next part uses an available, qualified previous holder, then the configured
`[replacement]` policy: an eligible replacement in configured order, or the lead. Stopped and failed tasks are
excluded. If no fitting participant is allowed, the human gets one capability question; a busy fitting participant
waits until available. An outside replacement keeps the task and worktree but starts its own CLI session, retaining
the previous holder's history. Existing states, including splits left waiting by older versions, load and resume
this scheduling on the next daemon poll. The optional `holder_after_run` state field records the session boundary;
older tasks omit it and retain their existing session behavior until a handover.

Every view of `agent status` prints the same state for a part of a split, whether its round is open or closed:
`done` when a round of the item merged the part's pull request, `in progress` while its round is open, `to do` when it
is next, and `waiting for 1.1a` (and the other parts it depends on) until they are over. A part whose round was closed
without a merge is not `done`. In `agent status --running`, an item whose every part merged shows no part line.

`agent status` ends the line of a task that runs with `last activity YYYY-MM-DD HH:MM:SS`: the local time the output of its run last
changed (the file `tasks/<task>/runs/<run>/out.jsonl`), which is how to tell a task that works from one that hangs. Every time `agent status` prints is in the zone of this machine, as `agent log` writes it, without the offset after it; `agent status --json` stays in UTC.

`agent status <task>` also tells when the commit guard did not hold in the task's newest run, after its `context:` line, and
only then. A run that started without a working guard leaves the note `commit-guard-off` in its run directory (the reason
is `disabled`, `no_binary` or `no_hooks`, with a path or an error as detail); a commit that got past the guard is listed in
`commit-guard-bypassed`, as `<short sha> <path>`:

```text
context: first 21000 tokens, last 48000 tokens (last run)
commit guard: off in the last run (no_binary: /home/dev/.local/bin/agent)
commit guard: 4 commit(s) past the guard in the last run: 86a69aa crates/a/tests.rs, e3e54b2 x/a_test.go, 042ea72 x/b_test.go, ...
```

A task whose newest run left no note shows neither line, and an older run's note is not shown.

Every call of the run's `commit-msg` hook also leaves a line in `commit-guard-calls` in the run's directory (`guard 86`,
`skipped other-repo` or `skipped no-agent`). `agent status` does not show it: it is the evidence to read when a commit got
past the guard and the run left no `commit-guard-off` note.

While a task runs with per-run cgroup limits applied (`[limits] run_*`), `agent status <task>` also prints a
`cgroup: <dir>` line after `sandbox:` naming the run's cgroup directory.

The line of a reviewer says what it did or does, from the record of the team's investigators, instead of the one word of
its status (a reviewer that waits between its reviews said only `waiting`):

| Says | Means |
|---|---|
| `working`, with `last activity YYYY-MM-DD HH:MM:SS` while its run writes | a review goes, or one is queued for it |
| `paused`, `failed` or `stopped` | a review goes, but the reviewer's task is paused (by the human or a quota: the account's pause is on its own line), failed or stopped, so no run works on it |
| `done, 1st review finished 2026-11-19 12:08:17` | it gave the report the harness asked for; the ordinal counts the reviews it gave for the round (the first review, the verifications and the second opinions alike; a review that ended without its report is not counted) |
| `stopped at 2026-11-19 12:10:00, reason: the run showed no activity for too long` | the task was stopped or failed; the reason is the one the daemon knows (`the human stopped it`, `the run ended without a status`, and so on) |

A reviewer task without recorded activity shows the word of its status as before. The lines of the coordinator, the
members and the workers do not change.

`agent status --investigators` shows every investigator of `[investigators.NAME]` in `agents.toml`, in the order of
their names, with the last two of its activities in the teams that are not closed, the newest first: the task, the kind of
the activity (`team-member`, `reviewer`, `investigator`, `task-allocator`), the investigator, the team, and what it did:
`done at 2026-11-19 12:15:15, 1st review finished`, `working, 2nd review`, `done at 2026-11-19 12:00:00, tasks allocated`, or, for one that
ended without its report, `stopped at 2026-11-19 12:10:00, reason: …` as on a reviewer's line. A review whose reviewer's task is paused, failed or stopped says that word instead of `working`. A team counts as open while it has a
round that goes on. An investigator with no activity in an open team is listed as `free, no activity in an open team`:

```text
task-20261119-094409-saal  reviewer  inv-gemini-argon  for team-20261119-094000-saal  working, 2nd review
task-20261119-094408-mhdx  task-allocator  inv-kimi-deepinfra  for team-20261119-094000-p4vt  done at 2026-11-19 12:00:00, tasks allocated
inv-opus  free, no activity in an open team
```

The line of a round ends with when the round started, in local time (`started YYYY-MM-DD HH:MM`), and for a round that
is closed with how long it took (`took 3h 01m`). A round that goes on also says where its work is, after `open`:

| Says | Means |
|---|---|
| `only local` | the work is in the worktrees; no pull request is open |
| `PR draft` | the pull request is open as a draft: the checks before the review hold it |
| `PR ready` | the pull request is ready for review and no reviewer has started |
| `PR in review` | a reviewer works or has reported, or the team fixes what the reviewers asked for |
| `PR approved` | the reviews approve; the pull request waits for its merge (with `--no-merge`, yours) |

The draft is told from the history (`history.db`), the rest from the daemon. When the history cannot be read — it is
turned off, or its file is missing — such a round says `only local or PR draft`, and a last line says why. When the history can be read but the runs of an open round cannot, its
worker time is left out and one last line names the first such round, `the runs of round <id> cannot be read, so its worker time is left out: <cause>`; when the history cannot be read at all, that line is not added, because the line that says why the draft cannot be told already says it.

An open round's line names what it waits for only while the team listing agrees on the round's tasks: the daemon's round
reply carries the status of each task of the round when it was made, and a round whose task the listing shows as still
running keeps no wait line, so a round is not told to wait at its provider while its task still runs. The statuses are
absent from an older daemon's reply, which keeps the previous behaviour; an older client refuses the field, which matters
only across an upgrade, since the CLI and the daemon are the same binary.

The text forms of `agent status` still work inside a supervisor's run, which cannot read the secrets, the state file or
the bus: `agent status`, `--running`, `--investigators` and `agent status <id>` read the configuration without the
secrets. A state file that cannot be read because of its permissions counts as no state, so the lines that need it are
left out; other state errors still fail the command. An unreadable bus gives the note `pool: not readable here (<cause>)` where the pool would be listed.

### Questions

A run that ends with questions writes `questions-<n>.md` in the task's directory, as before, and the daemon takes it from
there: the file the human answers is a copy in `AGENTS_HOME/records/<task>/questions-<n>.md`, which no run can write. The
notification names that copy, and with `[questions] open = "vscode"` the copy is also opened in the VS Code window connected
to the host. Saving that copy with the `**ANSWERED**` marker on its last line sends the answers as well (the daemon watches
the copy; a copy saved while it was down is found when it starts). An answer saved while the daemon cannot read its history is not taken at once: the daemon judges it again on its ticks, takes it a few seconds later once the history can be read, and tells you once, with `agent answer <task>` as the way out, if it still cannot be taken after a minute. The run's own file is never read as an answer: a
`**Verdict:**` or an `**ANSWERED**` that the run wrote into it is not taken, the question waits for you, and the daemon logs
`questions_self_answered` with the task and the run. While the run still rewrites its questions, the copy follows the run's last text only as long as you have not changed it: a save of yours, also one made while the daemon refreshes the copy, is kept, and the run's new text is then not put in the copy. `agent answer` and the dashboard answer the copy and need the owner's
token when `[control] require_token = true`. The questions files of an installation that is upgraded are moved from the
task's directory to `records/<task>/` when the daemon starts; an open question keeps waiting there. Only `**ANSWERED**` with both pairs of stars is the marker: a file whose last line is the
word without them (`ANSWERED`, `*ANSWERED*`) stays unanswered, and the daemon sends a notification that names the file and
the right form, once for each saved version. Answers saved in the file while the run that asked is still going — the file is there from the
moment the agent wrote it — are sent to that run on the bus as soon as you save them, so the run that is still going follows them at once, and they are taken up when that run ends with its questions; `agent answer` refuses a task that is still
running and says so. If that run ends without asking them (no status, a crash, a restart of the daemon), a copy you
already saved is kept for the next run: when it asks the same number again, your answer is taken as soon as it ends with
its questions. Only a copy you have not changed is removed before the next run. A run that ends `DONE` or `SLEEPING` while the questions file it was told to use is open, and was
written or changed during that run, is taken as `QUESTIONS` (a stale open file left from before the run is not asked
and stays untouched); so is a file written or changed during that run that is not in the form of a questions file, which
is then sent back to the agent with the reason like any file the daemon cannot read (log event `questions_file_invalid`, warn). Likewise, a lead woken to put the checks question has it put to you when that run ends `DONE` or
`SLEEPING`, so any answers saved during the run are adopted too. Answering `a)` to a plan question settles the `DONE` the asked run reported directly — no new run starts, except for a coordinator. An answer such as `ok — a) go on as it is` or `OK, a` counts as option `a)` too, while `ok — b)` still sends the run back once more. A task that waits for answers is not stopped, paused or resumed: answer it first. Every
control is written to the activity log of each task it reached, with who did it, and `agent status` shows the new status.
Before the harness writes its own question, any different copy that already has its number is renamed to
`questions-<n>.set-aside-<k>.md` in the records of the task; nothing in it is read again. A questions file the daemon cannot read is sent back to the agent with the reason, as often as `[plan] bounces` allows (counted together with the plan's send-backs); only then does the task fail and you are told.

Your answers to a member's questions also reach the team's coordinator: when the member's task belongs to a team and the
coordinator is not done, the daemon sends it a chat on the bus with the questions and your verdicts, so it knows what
you settled and does not ask you the same again. This happens on all three
channels — `agent answer`, saving the copy in `records/<task>/`, and the dashboard; an answer to a checks question of a
member, an answer that a supervisor gives in your place (a supervisor with the answer permission), an answer from a legacy tokenless client and your answers to the coordinator's own questions or to a solo task's, send no such message. A text of the
catalog that cannot be rendered only warns, and the answer is taken as it would be without it.

Only the human answers any question the harness asks (checks before a review, plan, tiers, split, last step, or publication). When the answers of such a file are found marked
`**ANSWERED**` and a recorded step of a run of the team — an edit, a shell command or a tool call that names the file — wrote
it after the harness asked, the answers are not taken: the task stays on the same questions, the copy is put back as the
harness asked it (from `questions-<n>.asked.md` in the records of the task; every saved questions file is checked, also a question asked by an earlier version that has no copy; an earlier-version checks file is left as it is and the notification says so), `questions_self_answered` is logged as a warning with the `run`, the `at` and
the `evidence`, and you are told which run wrote them. Answer the copy again or with `agent answer`, which is never
checked. The run's own draft of the questions, `tasks/<task>/questions-<n>.md`, is how it asks: writing it never counts as
writing the answer file in `records/`. A one-line shell command that only reads the file does not count: one whose commands naming the file are
`grep`, `head`, `tail`, `wc`, `cat`, `rg` without `--pre`, or `sed -n` with scripts that only print lines by number or pattern
(`sed -n '1,20p'`, `sed -n '/Verdict/p'`), called by their bare names and each piped only into such readers. Every other
command naming the file counts as writing it, and so does a reader on a line with a newline, `>`, `tee`,
`$(`, `<(`, a backquote, an unquoted `(` or `)`, a `$` or `{` expansion anywhere on the line (`${PATH:=...}` assigns), any other command on the line than
`grep`, `rg`, `head`, `tail`, `wc`, `sed`, `cat`, `cut`, `date`, `diff`, `git`, `ls`, `nl`, `sort`, `tr`, `uniq`, `echo`,
`pwd`, `cd`, `test`, `[`, `true`, `false` and `:` (so a variable assignment, `export`, `printf -v`, `read`, `for` and every
other builtin or keyword that could change what the reader runs count), a `test` or `[` with `-v` (bash's
`test -v a[PATH=1]` sets `PATH`), a `sed` script with any other command (such as `w` or `s`) or a `sed` option other than `-n`, `-E`, `-r`, `-s`,
`-u`, `-z` and `-e`: the daemon cannot always tell a read from a write, and a wrong refusal only asks you again. A `>` does not make a line a write when it is one of the words `N>&1`, `N>&2` or `N>/dev/null`, where `N` is empty or one digit (`2>&1`, `1>&2`, `>&2`, `2>/dev/null`, `>/dev/null`), standing alone between spaces or tabs or at the line's ends; a `;` or a `|` may follow it at once (`2>/dev/null; echo ---`, `2>&1| head`), so a `cat` of the questions file followed by `2>&1 | head` is no self-answer. Any other `>` (`> out`, `2>err.txt`, `>&3`, `&>out`, `>| out`, a quoted `>`, or one glued to another word) still counts as a write. A history that
cannot be read refuses the save the same way, without a notification. The harness keeps the time of the ask in
`questions-<n>.checked-since` in the records, and `questions-<n>.run-judged` once the run that put the questions has been looked at, so
that a daemon that went down in between still judges a save from the ask.

VS Code server discovery skips plain files beside builds (such as `cli/servers/lru.json`) and in place of a build's
`remote-cli` directory in either server layout. Directory symlinks are followed; other listing errors are reported.

### Pull requests, reviews and merges

Set `merge_method` in `[repos.NAME]` of `agents.toml` or `[repo]` of `rules/<repo>.toml`,
never both. The default, `"merge"`, creates a merge commit. With `"squash"`, the harness
combines each pull request into one commit titled `<PR title> (#N)`, with GitHub's default
message. Other values, including `"rebase"`, are refused. Each team saves its method when
it is created and keeps it after configuration changes and daemon restarts. This setting
applies to merges performed by the harness.

Older team states without `merge_method` load as `"merge"`, and default teams omit the
field from `state.json`. No migration is needed. An older binary rejects the new field
of a squash team; keep a state backup if you need to downgrade.

Completed items retain the final merged pull-request head, including the harness's Release commit,
and the merge commit when GitHub reports it, including merges made outside the harness. Completed
rounds retain this evidence when an intermediate approved split part resets its parent to pending.
Old states without this evidence still load with unknown evidence. Keep a state backup for a downgrade:
older binaries may reject the additional fields.

During delivery and publication, a branch also counts as merged when its tip equals or precedes a recorded
merged head of the same team and that PR's merge commit is still contained in the current base. Completed
split rounds provide the same evidence. Older states or missing merge commits use ancestry alone; commits
added after the merged head remain work to publish.

A task list without items (plain text, or a list in which no line is an item) is one round for the whole work of the team's
lead, and it has no pull request: nothing publishes the work, and the team's end abandons the round. When such a team
closes and the lead's branch has commits that the base branch does not, the daemon tells you once — a notification
"Work of a list without items is not published" that names the team, the task, the branch and the number of commits — and
logs `itemless_work_unpublished` at `warn` with `team`, `task`, `branch` and `commits` (`an unknown number of` when git
cannot count; a git failure is logged as `git_call_failed`, a repository missing from the configuration as `configuration_name_missing`). The branch and the lead's worktree are kept: open a pull request
from the branch yourself, or run a list with items. A lead without commits is not told. History schema 43 admits the event
while preserving existing logs, links, search entries and cursors; older daemons refuse the upgraded history, so keep a backup
if you need to downgrade.

With a `github_token` in `secrets.toml` the daemon runs the autopilot: when an item's branch has a green gate it opens the pull
request, `[review] min_first_full_reviews` investigators from outside the team review it (default `2`). The harness publishes
the passing gated commit directly to the pull request branch without switching worktree branches; agents do not switch
branches in their worktree. All their approvals merge it and start the next item. When the repository's rules file
lists `after_pr_merged` checks, they run on the merge commit right after that merge; a failed or timed-out check is
told to the human once and nothing is undone (see [`[repo.stages]`](#rules-of-a-project)). A pull request merged on
GitHub by a human while in review or during a fix pass also completes its items, closes their rounds as merged, and
announces the merge. Other in-progress items of the same team also close with that pull request when their exact branch
commits are now ancestors of the base through a merge. Their rounds close as merged without another round or pull
request. An untouched branch at a fork point on the base's first-parent history stays in progress. A pull request
closed on GitHub without being merged is left in its phase. Before publishing a fix,
the daemon checks GitHub again: a merged or closed pull request receives no push, description update or fix-update
comment. It logs `publish_skipped` with `reason = "pull_request_not_open"`; a merged pull request is checked for
completion on the next look. History schema 39 admits this event while preserving existing logs, links, search
entries and cursors. Older daemons refuse the upgraded history; keep a backup if you need to downgrade. Set the key
in `agents.toml`, for example:

```toml
[review]
min_first_full_reviews = 3
```

An explicit value must be at least two and no greater than the configured investigator roster. Team creation also
requires that many investigators outside the team. Files without the key retain the default of two and remain readable.
The first pass consists of independent full reviews: reviewers have no bus and must not read or discuss peer reports.
The harness holds every report and its findings until the last verdict arrives, then posts reports in request order
and the findings table. A replacement reviewer performs its own full review while the received reports keep waiting.
Later passes retain the bus and post reports as they arrive. After a fix pass they verify the open findings and
changes since the preceding reviewed commit, with the lead's final fix message.

The optional [`[security]` configuration](docs/configuration.md#security) stores a policy for an additional
investigator check of approved pull requests: `check = "off"` (default), `"always"`, or `"paths"`. It also selects
sensitive path patterns, eligible investigators and the threat document (relative to `AGENTS_HOME` unless absolute).
An item's progress keeps the security check of the item's reviewed tip ([`docs/state.md`](docs/state.md)): the
checker's `task` and `agent`, and the `state` of the check — `running`, `passed`, `skipped`, `blocked`,
`asking_human` with its `question` for the human, then `allowed` or `refused` on the answer; absent when no check
was asked. A check belongs to the tip it ran on: reopening the review or starting a fix pass clears it, and
a different reviewed tip requires a new check. The block of a security check is the exception: it survives the fix
pass the check itself asked for, and a saved check records the item's fix-pass count in `fix_passes`. When the item is
reapproved with a higher count, the recorded block or refusal is stale and another check starts even at an unchanged
tip — so a fix that changed only the pull request description is checked again. A check saved by an older version
records no count and keeps the previous behaviour. The checker has a role of its own, `security`: its task is not one
of the round's reviews and its verdict is not one of the approvals. An older `state.json` has no recorded check and loads as "no check"; with the
default `check = "off"` nothing is asked and approved items are merged exactly as before.
With `check = "always"`, an investigator outside the crew and the last review pass checks the approved tip.
The daemon copies the threat document into the checker’s task directory and holds the merge while the check runs.
A missing or unreadable document starts no run and leaves the merge waiting; documents must be UTF-8 and at most 1 MiB.
An unfinished check is released again after a restart. With `check = "paths"`, an approved tip is checked only when
its diff against the base branch touches a path of `[security] paths`; otherwise the check is recorded as `skipped`, the
merge goes on, and the log has a `security_check_skipped` event ([`docs/log.md`](docs/log.md)). While an approved item
waits for a free checker, `agent status` says it waits for a free security checker; while the checker runs, it says it
waits for the security check.

Every review, verification, second opinion and replacement uses the same deterministic order. Investigators with
no activity in this team come first; then the one whose latest assignment in this team is oldest. Ties use the
oldest latest assignment anywhere (never assigned comes first), then the investigator's name. All activity kinds
count. The investigators asked in the team's latest request, including both of a pair, go after all other eligible
candidates and are reused only when needed to fill the request. An investigator is free across teams when it has
no running or queued work; a sleeping coordinator or member can review elsewhere. Accepted review and opinion
requests reserve their investigator while awaiting scheduling. A team's own coordinator and members are always
excluded, as are a finding's reporter and previous opinion participants where independence requires it. Within the
same team, an investigator whose reviewer task there is stopped, failed, paused, waiting for your answers or done is
not offered again for a later review: the harness does not start a reviewer you stopped or held, and a task that
is done cannot start again; the investigator is free for every other team. If too few eligible investigators remain, the round
waits for a free independent investigator; these permanent exclusions are never relaxed. The text of
`agent log --round <round-id>` describes reviewers as selected among the available candidates, for both old and new histories.

Fewer than twice the review count outside the team produces a startup warning and does not prevent starting. A pull request keeps its review count
even if the configuration changes. Active pull requests migrated from an older daemon retain their original review protocol.

When a reviewer's run ends without a status and no other investigator is free to take its review, the daemon runs the same reviewer once more in a new run, as `agent resume` would; the human is told only when that run also ends without a status.

A manually resumed reviewer that exited without a status also starts a fresh session; daemon-interrupted reviews continue their existing session.

A reviewer of a review pass (not of a second opinion, which keeps the rule above) whose provider refuses it is not held
to `[review] replace_after_minutes`. The first refusal pauses its task and the reviewer is tried again in the same
session after the pause (`[replacement] limit_retries`, default `1`), however long the pause is. When the refusal rule
gives its task to another agent — the retries are used up, or a quota's reset is further away than
`[replacement] limit_wait_minutes` — its review goes at once to a free investigator of another provider (for OpenCode
the part of its model before the first `/`, for the other CLIs the CLI itself) that its provider has not refused. When
none is free the review waits for the first that is free or for the refused reviewer's return, and you are told once,
with the provider and the time; a restart of the daemon does not tell it again. You are also told once when a refused
reviewer is replaced. A reviewer that is quiet for another reason is replaced after `replace_after_minutes` as before.
A queued or paused reviewer whose account is held beyond `[replacement] limit_wait_minutes` from now is also
replaced at once by an investigator of another provider, even when its quota refusal named no reset. The
replaced reviewer is stopped: it does not start when the hold ends.

A merge GitHub refuses because the pull request conflicts with its base does not reach you at once: the lead of the round
is sent to merge the base into its branch (at most `[merge] conflict_passes` times per round, default 3). Its change is
gated and pushed, and the merge is tried again; a change to files the task does not allow is reviewed again first. The
lead's tip goes in when it contains the head that was approved: a tip that only misses a newer `main` — the lead merged
the base, and the base moved again afterwards — is pushed and the merge is tried again without a question, and you are
asked only when the tip is the approved head itself or does not contain it any more. When
the passes are used up, the daemon asks an investigator once for that item and pull request head. A completed answer
gives the lead one extra pass with the proposed resolution. If the request or that pass fails, the lead asks you once
in its questions file. A new head may receive a new investigation. Set `[merge] investigator_pass = false` to keep
the direct human fallback. With `conflict_passes = 0`, you are told at once regardless of `investigator_pass`. The
`merge_conflict_investigated` log event records the item and request ID. A conflict pass that fails during publication does not consume
a pass from the budget; successful publication accounts for the pass once, surviving daemon restarts. Exhausted
split rounds whose resolutions were never published resume merge attempts automatically once gated work is ready.

A merge GitHub refuses with 409 "Head branch was modified" is retried automatically at the next look (up to three times in a row for the same pull request) after reading the fresh head from GitHub, without notifying you or marking the pull request refused. On the third refusal in a row, you are told and the pull request is marked refused, as for any other non-conflict refusal. The count survives a restart of the daemon. A refused merge remains refused after a restart.

### The security check before the merge

With `[security] check = "always"`, or `"paths"` for a pull request whose diff touches one of `[security] paths`, the
daemon starts an investigator from outside the team on an approved pull request, at the reviewed tip, before it merges
it. The checker is chosen from `[security] agents`, or from the free investigators; it is never a member of the team
nor a reviewer of the last review pass. With `check = "off"` (the default) no check runs and nothing changes.

An investigator with `security_only = true` in its `[investigators.NAME]` table is kept for this check alone: the daemon
never asks it for a review, an investigation or a hand-over, `agent run` refuses it as a soloist, a member or a
coordinator, and it does not count toward the investigators a team must leave outside it for `[review]
min_first_full_reviews`. It is still listed by `agent status` and the account views. The configuration is refused when
`[replacement] agents` names such an investigator, or when a non-empty `[security] agents` leaves it out (it could
never be used); with an empty `[security] agents` it is one of the free investigators the checker is chosen from.

The checker reads the threat document named by `[security] document` (relative paths start at `AGENTS_HOME`). The daemon
copies it into the checker's own task directory, where no other run can read it; the source under `AGENTS_HOME` stays
out of every run's reach. A missing document is not guessed at: the daemon asks the human a question on the checker's
task, and the merge waits for the answer. A document that is too large or not UTF-8 does not start a check: the item waits.

The checker's final message ends in a `SECURITY VERDICT:` line. `PASS` lets the merge go on. `BLOCK` holds the merge
and the report is kept in the checker's task directory. The item goes back to its team as a fix pass: the lead must answer
the checker's findings, and the human is told the pull request, the checker and the number of findings. The fix-pass limit
of `[review] fix_passes` applies; at the limit the human is asked, as for a reviewer's request for changes. `ASK HUMAN`
writes a question to the checker's questions file, and the merge waits for the answer. A report that cannot be read gets one
correction run; if it is still unreadable, the same question is written. Answer `a` (or `allow`) to merge the pull request;
any other answer refuses it, and the refused pull request goes back to its team as a fix pass with the checker's findings.
A checker run that fails, is refused or waits too long is replaced by another agent; with no free agent the item waits, and
`agent status` says so.

Every readable verdict is posted on the pull request as a comment of its own, so that it is not mistaken for a review: it
starts with ``### 🛡️ Security review by `<checker>` ``, then `SECURITY PASS`, `SECURITY BLOCK` or `SECURITY: ASK HUMAN`, the
checked commit and the checker's report. A comment that cannot be posted is logged as `github_call_failed`; the verdict
counts all the same. The checker's findings are filed under the rule `security <threat>` (for example `security T13`), so
the pull request's findings list and the fix-pass prompt show that they come from the security check. The report file in
the checker's records directory keeps the reviews' name, `review-pr<N>-pass<M>.md`, and starts with `SECURITY VERDICT:`.

A verdict belongs to the reviewed tip: when the approval is redone (a fix pass, a new review), the verdict goes with it,
and the next approval asks for a new check. Commits that keep the approval, such as the harness's release commits, keep
the verdict.

### How a per-item PR is merged

For teams with `publication = "per-item"` in their repository configuration, the daemon tries only one approved
pull request per repository in each look, across all such teams. It selects the earliest final approving verdict;
approvals at the same time are ordered by lower PR number. When an approval has no retained verdict time, the
repository's candidates are ordered by lower PR number alone. The remaining PRs wait for the next look.
Teams with `publication = "integration"` keep their existing merge behavior and do not enter this queue.
The daemon logs its selection as `merge_queue_next`, with `repo`, `pr`, and the number of other PRs `waiting`, when the selection of a repository changes (not at every look). A PR that waits for the human or for a conflict pass is skipped, so it does not hold the queue.

Before the merge, the daemon brings an approved per-item PR up to the current base itself, without a model: when the base moved, it merges the base into the item's branch (`Merge <base> into <branch> before merging #<pr>`), pushes the merge commit, and starts the harness's own gate on that head (`merge_base_updated` records the old and the new head). While the holder's task runs, or its worktree has a change to a tracked file, nothing is merged: the daemon waits and logs the reason once. A revert or cherry-pick the holder finished but did not conclude (its state left on a clean tree) is cleared first, as before a switch to the next item; it is never aborted, and `merge_base_updated` names it in `cleared`. Without a release table, the approval stays valid across this clean merge only: a commit the holder adds after the approval, or a merge of the base that carries a change of its own (a conflict resolution, an edited file), sends the item back to review. A merge conflict is aborted, leaves the branch as it was and goes to the conflict flow with the holder, whose worktree has the branch out, in place of the lead. GitHub is asked to merge exactly the head the gate passed on; a refusal because the head moved is not retried blindly, the next look reads the branch and the gate again.

For checks before review, round descriptions, approved base updates, delivery checks and the start of each new item, the daemon reads the base directly from the repository's `origin` with `git ls-remote origin refs/heads/<base>` and fetches that exact commit. These decisions use the commit ID throughout, even if a run moves a local ref meanwhile. `refs/remotes/origin/<base>` is only a cache: a cached commit that is merely behind the remote (the base advanced by a merge) is brought forward silently; any other cached commit is set back and logged as `base_ref_moved`, with `repo`, `base`, `found`, `remote` and the `task` that last ran in that repository when known, including pool workers whose requests have already settled. A missing cache is initialised without a warning. A missing remote branch or a failed remote lookup stops that decision through the existing git failure path; there is no fallback to a local base branch. This applies with the sandbox off too. Within one look at the teams the daemon asks the server once per repository and reuses that answer; after it merges a pull request, or sees one merged, it asks again. A failed lookup is not reused. A merge-conflict cycle retains one authoritative base commit across its automatic passes, including publication ancestry checks and pull-request description refreshes. A merge whose second parent is outside that snapshot causes one fresh remote lookup before its changes are classified; only clean merges of confirmed base commits are exempt from review. The snapshot is discarded when the cycle merges, reopens review or asks the human, when the PR is observed closed, or when the team is removed; a daemon restart also resolves it afresh.

When an approved per-item PR fails its gate after the harness merges the base, its holder receives a fix pass before the fix is reviewed again. The saved state records the failed gate separately from the real review approvals. These passes use the gate send-back allowance and do not consume the review-fix allowance. Older state files remain readable and begin with no recorded base-gate fixes.

### Versions and WhatsNew in the per-item mode

When a repository configures `[repos.NAME.release]` (`whatsnew`, `fragment`, `tags`; see
[`docs/configuration.md`](docs/configuration.md)), the harness owns crate versions, `Cargo.lock` and the release notes
file for `publication = "per-item"` teams. The feature is off when the table is absent, and an `integration` team's
pull request on the same repository is checked and merged as before.

Set `publication = "per-item"` in the repository's table and configure its versioned crate directories with
`[repos.NAME.checks] versioned_dirs` (for example, `["crates/*"]`). The release table's three keys are required, have
no defaults; the two paths are relative to the repository root. The [configuration reference](docs/configuration.md#reposnamerelease)
shows a complete release table. An existing team keeps the publication mode it was created with.

- **Fragment form (`fragment`, e.g. `changes/next.md`).** A PR that changes versioned crates carries its release notes
  in the fragment file instead of editing `WhatsNew.md`. Only the four headings `### New features`, `### Bug fixes`,
  `### Enhancements` and `### Configuration` are allowed, each at most once and in any order (the harness writes them in the order above and leaves out an empty
  section), with nothing before the first heading. Each line has the form `- [tag] [tag] text`: every tag must be in `tags`, and tags on a
  line must appear in the configured `tags` order.
  For example, a PR that changes only the `agent` crate can write this to `changes/next.md`:

  ```markdown
  ### Bug fixes
  - [agent] Retry a failed push before starting the merge gate.
  ```

  Use the tags of the crates changed by your PR; a line about several crates lists each tag in the configured order.
- **Checks in the PR round.** Before review, the harness checks that the fragment is present and valid whenever
  versioned crates change, that the tags used in the fragment match the crates changed by the PR, and that the PR does
  not modify the version lines of `Cargo.toml` / `Cargo.lock` or the configured `whatsnew` file. A branch that changes
  the code of no versioned crate (only documents, prompts or tools) has no release: if it carries a fragment, the round
  is sent back with "remove the fragment", and the merge then makes no release commit. When the branch still
  carries the harness's own release commit (after a failed merge gate), these checks leave that commit out and judge
  only the changes before it in full; the commits after it may not touch the reserved release files.
- **Release at merge time.** Right before the merge gate, the harness raises the versions of the changed crates by
  `0.1.0` from the base branch's current versions, updates `Cargo.lock`, writes the `WhatsNew` entry with the real pull
  request number, removes the fragment file, and commits `Release <crates and versions> for #<pr>` with the holder's identity, without running a commit hook.
  It pushes that commit before starting the merge gate; GitHub merges exactly the head that passed the gate.
  The daemon records this as `release_commit_made`.
- **Base updates and conflicts.** If the base branch moves after that release commit, the harness reverts its release
  commit in a commit of its own (`Revert the release for #<pr>`), merges the new base, and creates a fresh release
  commit against it. Merge conflicts that touch only release-owned files (version lines in `Cargo.toml` / `Cargo.lock`,
  or `WhatsNew`) are resolved automatically by taking the base's side; any other conflict goes to the holder with the
  conflict prompt without the manual versions and `WhatsNew` step. The daemon records an automatic resolution as
  `release_conflict_resolved`. The approval survives the harness's release and revert commits (recognised by their
  subject, author and owned paths), and base merges containing exactly these permitted conflict resolutions.
  Other changes after approval still require review. The log history migrates automatically to schema version 56
  and preserves existing entries; the release setting adds no persisted task-state fields.

A release commit holds only while it is made on the branch's current base; when the merge gate fails, the harness reverts it before it gives the branch back, and a release left from an earlier base is reverted and made again.

A lead whose gate keeps failing is sent back at most three times before the human is told and the lead is held.
The count survives a restart of the daemon. The hold also survives a restart.
`agent say <task>` ends the hold and wakes the lead; its send-backs start again from zero.

A team that sleeps with unfinished work has its lead woken at most twice before the human is told.
The count survives a restart of the daemon. Opening a pull request of the team or merging one resets the count to zero,
so the team's next sleep wakes its lead twice again before the human is told.

A team is kept awake while any of its tasks has a queued, starting or running delegation to a pool worker. When the last
such delegation ends, its full asleep_minutes interval starts again from that observation.

A member that sleeps while the team does not (two members that wait for each other, or one that waits for a teammate who
failed, while the lead or a third member works) is found too. A member is stuck when its last run ended with
`STATUS: SLEEPING`, it is the assignee of an item in progress or being fixed, it has no open investigation and no open
delegation, and `[watchdog] asleep_minutes` passed since its run ended. A member with a gate asked for and not yet
answered is not stuck, however long it sleeps; once that gate is answered, the quiet time starts from the gate's answer
when that is later than the end of its run. A member whose plan has at least one step
and every step marked `[x]` is not stuck. An item the member already reported done
(`STATUS: DONE` in a run for that item) does not count while it waits for the lead to take it, also when the member was
woken after that and slept again; a fix pass or a `RETURNED:` of the lead after that run makes it count again. The daemon then tells it, on the bus, how long it
slept and how every task of the crew stands, so that it stops waiting for someone who is out or asleep. If it sleeps
again for another `asleep_minutes`, its lead is told, and after one more you are told once per member task and item,
with the tasks and the command to answer. Further SLEEPING runs on that item do not repeat the notice. When every task
of the team sleeps, the watch above acts instead, so nobody is told twice. A team is not taken for asleep while any of
its reviewers or investigators runs, and the quiet time is counted from the end of the last run of any task of the
team, reviewers and investigators included. The steps
are counted for each member task in `state.json` and survive a restart of the daemon; the count starts again when the
member's run ends with anything but `STATUS: SLEEPING`, its item leaves "in progress" and "fixing", or every
step of its plan is marked `[x]`. Each step is
logged as a `checks_decided` record with `outcome = "member_stuck"` and the `step` (`wake_member`, `tell_lead`,
`tell_human`). The bus side of the same problem is described under "MCP tools available to agents": `wait_for_message`
and `reserve` do not wait for a member who is out.

When a branch cannot be published to GitHub (push failure or pull request error), the harness retries with backoff below
`[publish] tries` (default 3), tells the lead once when the limit is reached so it can fix the issue, and
asks you once in a questions file if publication still fails, with the normal notification and history entry.
Both ordinary and conflict publication respect backoff and wait for a running lead or an existing question.
A retry answer starts another paid run of the lead; a stop answer stops the task. After a daemon restart, a saved
answer is adopted even if the interruption happened before question registration. Old states and histories still
load, including complete question identities in the former flat format; incomplete markers never authorize an
unrelated answer. Set `tries = 0` to be asked at once.

`agent run --no-merge` stops before the merge and tells you; after `[review] fix_passes` rounds of "changes
requested" a question reaches you like any other. Answering grants another `[review] fix_passes` allowance.
The notice names the allowance and open blocking findings. How it works, and its limits, are in
[`docs/architecture.md`](docs/architecture.md) ("Pull requests, reviews and the merge").

The lead writes one contribution per item to `tasks/<lead>/description-<item>.md` under `AGENTS_HOME`, outside
the repository (for example, `description-2.1.md`). Its prompt names the file for its current item or selected fix.
A publication uses the file for its first item, so separate PRs keep their own descriptions. For tasks started
by an older daemon, a missing item file falls back to `description.md`; an empty item file does not.
Include what changed and why, tests and their results, deviations, out of scope,
skipped tests and lint suppressions with their paths and reasons. The harness builds the PR description from its
header, this file, measured **Size** and recorded **Gate**, and the tests changed after RED. It rebuilds the body
at publication, after a fix pass and while the PR is open, including when only this file changes. Edit the file
rather than the description on GitHub; manual body edits are replaced. A missing or empty file does not hold a
round: the description says the lead supplied none. Size and Gate headings in the contribution are removed.
Size follows PR-1 at the published commit, leaving out every file matched by the repository's
`[repos.NAME] size_exclude` (default: the PR-1 patterns `*Cargo.lock`, `*.snap`, `**/tests/`, `tests.rs`,
`**/benches/`, which may also be set in `[repo]` of `rules/<repo>.toml`) and by `[checks] test_paths`. For sibling
Rust test modules, add `"*_tests.rs"` to `test_paths`. Gate names that commit, finish time, outcome and log;
a pass following a failed gate at the same commit is identified as a second run.

Review and verification requests carry the gate record of the reviewed commit: the one that a task of the team (the
item's own task in a per-item team, the lead's in an integration team) recorded at that commit, a pass first. Reviewers
use that record and run single tests to investigate findings; they do not repeat the gate. Without a matching
record, the request asks for `agent gate`. A reported red gate must identify the failed step and log line.

Each posted review starts with the investigator, CLI and configured model, a green **APPROVED** (`✅✅`) or
red **REQUEST CHANGES** (`❌`) verdict, and the review pass and linked commit. The report follows a horizontal
rule; its original `VERDICT:` line remains in local history. Commit IDs in pull request descriptions, branch
update comments and reviews become GitHub links when git resolves them. Longer inline code spans, code fences,
existing links (including bare URLs), HTML tags and comments stay unchanged. Lookup failures are logged and publication continues with the original text. The review layout is in
`prompts/harness/review/`; review reports and PR descriptions must label code fences with their language.

A review report lists numbered findings, each with one of three severities — `[BLOCKER]` (broken logic, build or gate: fixed in
the code), `[MAJOR]` (a deviation from the task, the developer rules or `AGENTS.md` with no explanation) and `[MINOR]` (advice,
never blocks) — a rule ID and a `CHECK:` line that tells how to see whether it still holds. The daemon reads them: a report whose
finding has no or another severity or no check, or whose verdict contradicts its findings (`APPROVE` with a `[BLOCKER]` or
`[MAJOR]`, `REQUEST_CHANGES` with neither), goes back to its reviewer. The findings of a pull request keep their numbers over
all review passes; a reviewer of a later pass answers for every open one (`FINDING 3: RESOLVED` or `FINDING 3: OPEN — why`).
After RESOLVED, an optional nonempty reason may use ` — reason`, ` - reason`, or `: reason`; the saved report retains it.
The harness keeps one comment on the pull request with all findings, edited after every pass, and the fix-pass
text names the findings that block by number. The comment is a list, not a table: a header line counts the open findings
of each severity (`open — 0 BLOCKER, 1 MAJOR, 0 MINOR; closed — 2`), then each open finding has an entry: a first line with
its number, severity, rule, state (`open`, `resolved`, `not confirmed`), reporter and place, and below it the text cut to
160 characters at a word boundary (`…` when cut). An explanation or a second opinion is a third line of its entry.
Closed findings (resolved, not confirmed, or explained and accepted) are folded in one `<details>` block, `Closed (N)`. `agent status <round>` counts the open ones of each severity. Pull requests
opened before the relevant protocol update keep their original review rules until they end.

For new pull requests, the lead's fix message answers every open blocking finding before `STATUS:`:
`FINDING 3: FIXED`, or, once for a MAJOR, `FINDING 3: EXPLAINED — why the deviation is right`.
FIXED accepts the same optional reason separators as RESOLVED. An answer written in Markdown is read too: after a list
marker (`- `, `* `, `1. `), in bold (`**FINDING 3:** FIXED`), with a label after the number (`FINDING 3 (BLOCKER): FIXED`)
or as `FIXED.` / `FIXED,` before its reason — but only when FIXED, EXPLAINED, SECOND OPINION or ACCEPTED follows the
colon, so a heading or list item that only names a finding is not an answer. Lines for open MINOR findings are optional;
FIXED is recorded, and other answers for MINOR findings are ignored. Unknown finding numbers are refused.
A correction quotes the refused line, identifies its number and mistake, and lists the allowed forms for open blockers
that the lead may answer. Findings awaiting an explanation verdict or a second opinion are omitted until that decision
arrives.
A confirmed BLOCKER requires a code fix. Missing or forbidden answers receive at most two corrections without consuming
another fix pass; after that a “lead’s fix response was refused” notice gives the reason, bounce count and recovery
commands, and verification stays held. A reviewer’s report with a verdict but an invalid finding answer receives a
“reviewer’s report was refused” notice with the refused line instead of a missing-verdict notice.
A report is checked against every item it reviews before any verdict or finding is recorded. If one item refuses it,
the whole report goes back to its reviewer, quoting the line and finding number and listing the answers allowed
by that item's findings. The reviewer has two corrections; exhaustion sends one notice to the human. A refused
report changes none of the reviewed items and does not stop the daemon, including when older items on the same
pull request retain different explanation states.
The verifier's brief names, beside each open finding, the answers it may get on an `ANSWER:` line — `ACCEPTED — why`
or `REJECTED — why` for an explanation that waits for a decision, `RESOLVED` or `OPEN — why` for the others, and
`RAISED [MAJOR|BLOCKER] — why` only where a raise is allowed. The report is read by the same list, so an answer the
brief offers is never refused for its form.
Items that share a pull request share its findings: a fix response and a verification are recorded for every item
of the pull request, counted by the pull request's fix pass (an item that joined later has fewer passes of its own).
When the daemon starts with a state in which such items disagree on a finding, the most advanced record holds for
all — a decided explanation over a pending one over none, a rejected over an accepted one, a closed finding over an
open one — and each repaired finding is logged as a `restart_corrected` warning with the fields `team`, `pr`, `items`,
`finding`, `explanation` and `status`. After a restart, a reviewer whose report of a pending review was not taken is
asked for the review again, and a reviewer that failed and was replaced no longer makes its round wait for the human.
A fix pass that claims `FIXED` must hand over a new commit. If its tip is still the reviewed commit,
the harness returns it to the lead to commit the fix and run `agent gate`. The same correction budget covers a
gate record that still belongs to another commit after the harness has finished its own gate. Three automatic
handover corrections are allowed; exhaustion sends one notice naming the round and `agent say <task> <instructions>`.
An unchanged tip can still enter verification when every blocker is explained or closed by a second opinion. It also
enters verification when the lead changed the item's description file (`description-<item>.md`) during the fix
pass: a finding about the description is then fixed without a commit, and the verifiers check the description the
harness publishes.
Legacy unanswered blockers require a committed fix too. While the lead is sent back this way, its next run may
answer the same fix pass again: `FINDING 3: EXPLAINED — why the deviation is right` replaces the earlier `FIXED` of
that finding, and a repeated `FIXED` is accepted (after it the tip must carry a commit). A lead that is held for
you instead of being sent back has no run to read a new answer, and a pass whose first answer was accepted with a
commit does not read a second one.

A reviewer's request and a verifier's request list the human's answers to the questions that the item's members
asked since the round opened: the question's title and the verdict, under "THE HUMAN'S ANSWERS IN THIS ROUND".
Reviewers do not need to read the questions files, which their sandbox does not let them open.

The first run of the lead after a verdict with findings gets the full text of every open finding, with its number, its
reviewer and its level. Before each fix run the harness writes the findings to
`fix-pass-<n>-pr<pr>-findings.md` in the lead's task directory, where `<n>` is the completed review pass
whose findings it names. Open-pass prompts and response corrections name that file and include the full text
of the findings they name. Corrections saved by an older daemon also receive the current findings' full text
when the task resumes. A reader falls back to the old `fix-pass-<n>-findings.md` name when the new file
is absent. A lead's response is judged only when it was given in a run that started at or
after the verdict, never a message from before the review. Before a fix pass the harness switches the task's worktree to the item's branch when the tree is clean (no change to a tracked file, nothing staged), and otherwise tells the lead to commit its changes and switch itself. An item's pull request is always pushed from the tip of the item's own branch, never from the branch of another item that the worktree has out (work the lead did on a detached `HEAD` or on a branch of its own, going on from the item, is still the item's work); when the worktree has another branch out and no gate has passed at that tip, nothing is pushed and the lead is sent back to switch to the branch and run `agent gate`.

In the default `integration` publication mode, an ordinary item assigned to the coordinator opens its pull
request from its item branch
(`agents/<lead>/<task>-<item>`), including after earlier items merged from the task branch. Member work
is published from the coordinator's integration branch. A branch has one pull request at a time: while an
item of the team is in review or approved on it, an item whose member finished waits for it to merge, and
the lead is told again that the member finished when it merges, which wakes it. Split parts and returned deliveries keep their
separate publication branches. A pull request lists the items whose work its branch contains as the same
or equivalent commits.

In `integration` mode, two branches of a team that point at the same commit are published as one pull request:
the one on the team branch is kept (else the first planned) and lists the items of both. A branch whose tip is the
head of an open
pull request of the team is not published again: its work is already in that pull request. Each such fold is
logged once as a `publish` decision with "same tip as another branch", and again only after the tip moves.

**Publication mode (`[repos.NAME] publication`).** `"integration"`, the default, publishes
member work from the coordinator's integration branch as described above. `"per-item"` is for publishing every item of
a team from its holder's own item branch, as a pull request of its own with nothing else in it. The key is read when a
team is created, and the team keeps its mode in `state.json`; a team created before the key, or in the default mode, is
unchanged.

In the per-item mode a team of several members publishes each finished item from its holder's own branch,
by its holder's task and with its holder's gate, whether or not the coordinator is still working; a fix goes to the same
pull request, and a pull request never takes another item. A pull request whose branch no task of the team has out is
left alone with a warning. A solo task is published as before.

In per-item mode, a member or coordinator that holds an item in progress, in review, being fixed or approved takes
no other item until its pull request merges or closes. Review fixes go to
that holder on the existing pull request branch, including after an agent handover on the same task. The next item
of a feature waits for its predecessor to be done, also under `--no-merge`: approving 1.1 does not start 1.2 before
1.1 merges. The `assignable` and `after_verdict` debug decisions explain these choices with a `per-item` reason.

In the per-item mode the coordinator integrates nothing: it plans, splits, answers questions, delegates and may read a
member's branch, but never merges, cherry-picks or copies it, and a `DELIVERED: #N` claim is refused (the refusal says
"this team publishes each item from its own branch; nothing is delivered through another pull request"). A coordinator
that holds no item skips plan step checks at run end — it has no item to judge the steps against — and when its branch has
commits ahead of the base, the daemon tells it on the bus and logs `coordinator_work_unpublished` (level `warn`, fields
`team`, `task`, `ahead`, once per tip). Without commits ahead, nothing is sent. A member
works only on its item's branch, merges only `origin/<base>` into it, runs `agent gate` on it and ends with
`STATUS: DONE`; the harness publishes the item, and the fix of its pull request comes back to it. Before pushing a
per-item branch, the harness checks it against `origin/<base>` and every other active item branch on the same
repository: if the branch carries commits from another item or merges anything other than `origin/<base>`, nothing is
pushed, `publish_foreign_commits` is logged, and the holder is sent back to remove those commits (and held for the human
after three refusals in a row, like the gate). The same check runs before a fix is pushed onto an open pull request; there only the head the harness
itself put in review counts as checked, so a fix the agent pushed to GitHub on its own is checked whole. A
shared commit is counted against the branch that took it: an item whose pull request is open keeps what it carries, an
item still in work keeps the commits that another item's branch was built on, and of two items in work at the same
commit the first one published keeps it and the other is sent back. The coordinator is
not told again when a member's item merges, and no branch is sent back as not joined. The roles, the team's items, the
context, the assignment, the lead's briefing and the notices of a finished member have texts of their own in this
mode (`*-per-item.md`); a team in the integration mode gets the old texts unchanged.

Plan coupled per-item work as one item within the pull request size limit, or as a later feature with `Depends on:`.
Items of different features never share a pull request in this mode; see [the task-list guide](docs/task-list.md#the-lines).

Approved per-item pull requests enter the [merge queue](#how-a-per-item-pr-is-merged). To let the harness write their
versions and release notes, configure the optional [release table](#versions-and-whatsnew-in-the-per-item-mode).

Before publishing a lead's completed work, the harness fetches the configured base from `origin` and
compares the item's tip with `origin/<base>`. A branch already contained in that remote base is sent back
for having no commit of its own, even when the local base branch is stale. When only members' items await
publication, a member that has not reported DONE keeps its item waiting without sending the lead back.
A member's item whose work is already in the base branch as equivalent commits (cherry-picked or rebased)
is closed as merged with the team's last merged pull request when that member reported DONE and its round
is still open. Without a merged pull request of the team, or if the member still has commits absent from
the base, the normal rules apply. A member branch merged into the base as the same commits is not closed
this way.
When a team pull request merges, other items named in the lead's contribution close with that same PR.
List each completed item as `- Item 2.1: What was done` under `## What and why`; the next `## ` heading
ends that section. Only IDs in the team's task list count. A pending item gets a round that opens and closes
as merged with that PR at once; a working item's open round closes only when its branch has no commit outside the refreshed base.
A branch with unpublished work stays open even when the description names its item. The contribution
is read from the publishing lead's file for the published item, with the `description.md` fallback
above, so a different item's description cannot supply these claims.
Otherwise, if a member has reported DONE on another branch, the lead is told to merge that branch instead.
If the fetch fails, publication waits for a retry.

A member's DONE for a round remains valid after later runs end SLEEPING, including runs for the same round.
Only a send-back asks for a new DONE: a DONE from before the item was last sent back does not finish its
correction.

A lead with several pull requests needing fixes works on one at a time: the oldest request in the latest
fix pass comes first, with the lower pull request number breaking a tie. Its prompt, worktree branch,
response and publication all concern that pull request. The lead's unrelated items in progress wait for
that fix to return to review or end before publication. Other pull requests remain in their fix passes without
being sent back for missing commits. When the current pull request returns to review or ends, the next
fix pass is delivered, even if its request arrived before the lead's last run, including for older fix passes
without a verification ledger. A run's response remains tied to the pull request named when it started;
merging that pull request during the run never assigns its response to the next waiting pull request.

An idle open round's line in `agent status` and `agent status <round>` names what it waits for: a harness gate,
a review, a free independent investigator (for a review, a second opinion or the replacement of a reviewer that cannot
work, when none is free), a second opinion that an investigator is giving, the human's answer, the lead's correction, the merge of the open
pull request of the lead's branch, a pool worker's step, or the queued run of its task to start. The line reads `waits for a pool worker's step` while an in-progress or fixing item's holder has an open delegation. A round waits for that run while a task of it is queued — the lead's, the
one of the member the item or part is given to, or one that worked in the round — whether the daemon has not started it
yet or holds it for a free agent or a limit of runs: the run goes on with the round, so it is no defect, and the round
opened right after a merge of a part writes no error. A task that waits for a message, an assignment or a merge has no
run to come. `nothing: this is a defect` means the harness has lost its next action, as when every task of the round
waits; it logs one `daemon_task_failed` error for that round with `operation=round_wait`. The daemon wakes a sleeping member of such a round (else the lead) after 5 minutes (`[watchdog] nothing_wake_minutes`, default `5`), again every 10 minutes, at most 3 times, then tells the human once. Recovery wakes appear as `round_nothing_woken` in the daemon log; older history databases upgrade automatically to retain these events. Every other line also names who
is obliged and since when the round last went idle (`the lead's correction, owed by the lead since 2026-11-22 03:12`):
the lead and the reviewers are told what is expected of them in their next prompt or a message that wakes them, you in a
question or a notification, and the harness's own work (a gate, a merge, a queued run, a free investigator, a worker's step) needs no telling.
A test lists every state a round can wait in with its owner and fails when one is added without.

When a task of the round (a reviewer, a member, a lead or a solo task) is paused because its provider refused its run,
the line names the agent and the time it returns, in the local time zone, for example `waits for the provider of inv-gemini-argon until 10:07`
(with the date, `2026-11-27 10:07`, and never an offset, when the return is more than a day away);
it never says the round waits for an answer of the human unless a question is open. When the only thing the round waits
for is a task you stopped with `agent stop`, the line says what you owe, `waits for you to resume
task-20261125-161204-67e1 (stopped at 17:12)` (with the date when the stop is more than a day away): `agent resume <task>`,
not an answer. A task you paused with `agent pause` (the task itself or its team) is told the same way, `waits for you to
unpause task-20261125-161204-67e1 (paused at 13:22)`: `agent unpause <task>`; the daemon reads your pauses back from the
history when it starts, so the line stays the same after a restart. Your pause also keeps the task paused when its
last run hit a provider limit: a recovered reset timer does not unpause it. A task that failed, a task the harness
paused, or a question that is open, is still the human's as before.

When another pull request of the same team already contains an item's deliverable (code, documents, images or
anything else), the coordinator can report it instead of creating an empty pull request. It writes the standalone
line `DELIVERED: #N` before its final `STATUS: DONE`. The harness checks that the report identifies one current
item, the PR belongs to another round of this team and uses its recorded branch, the member's worktree is clean,
and the item has no commits outside the published PR or base branch. For an approved split part, the coordinator
can likewise deliver the part with `DELIVERED: #N` when an external or already merged PR of the same repository
delivers the task's or part's branch, without running the round's agent or reviewers. Git or GitHub failures, unmerged or closed PRs,
or foreign repositories and branches refuse the claim and the coordinator receives a correction with the reason in its
next prompt; the item stays in progress.

An accepted open claim says `delivered by PR #N, waits for its merge` in `agent status` and
`agent status <round>`. It creates no separate PR and keeps waiting across daemon restarts. An already merged PR
completes it immediately; after the merge the line says `done, delivered by PR #N`.
If the daemon observes the PR closed without merging, the old round says
`closed, abandoned, delivery PR #N closed without merging`. The coordinator receives the reason on the bus, and
the member resumes the same item on its branch in a fresh round whose status says `open`. The item then gets its
own PR on a separate publication branch through the usual gate, review and merge process, even while the old PR
stays closed. This return survives a daemon restart at either step.
Reopening a PR before the daemon observes its closure preserves the claim; reopening it after observation never
restores that claim. A stopped team resumes this recovery when its member is resumed.

A step of a round that GitHub or git fails does not stop the daemon: the round says `waits for GitHub: refresh the
description of the pull requests, tried 4 times, next try 2026-11-21 01:07` and the step is tried again by itself, after 30
seconds, then after a pause that doubles up to 10 minutes. When GitHub refuses it for good (a 404, a token that may not
do it) the line says `refused: <GitHub's answer>`, you are told once while it waits, and `agent resume <team>` tries it
again at once after you fixed the cause. Such a resume is for the waiting steps only: it starts no task of the team; a
second `agent resume` starts them, as before. The same holds when git cannot read the commit of a worktree, for example
the lead's before a merge: `waits for GitHub: read the lead's commit before the merge #1, refused: ...`. The log has one
`github_step_waiting` warning when a step starts to wait and one `github_step_resumed` when it goes through; see
[`docs/architecture.md`](docs/architecture.md) for the steps this covers. A daemon that starts tries every step at once.

Verifiers answer a pending explanation with `FINDING 3: ACCEPTED — why` or `FINDING 3: REJECTED — why`.
Every verifier must accept before the finding becomes MINOR; one rejection requires a code fix and bars another
explanation. The table retains the explanation and every verifier's evidence. A verifier may raise severity using
`FINDING 3: RAISED [MAJOR] — why` (or `[BLOCKER]`), but cannot lower it independently. An accepted explanation
can be raised again only after its affected file changes from the commit at which it was accepted.
`agent log --round <round> --show reviews` includes explanations, acceptance, rejection and severity changes.

With `[review] allow_second_opinion_on_blocker = true` (also the default when omitted), the lead may answer
`FINDING 3: SECOND OPINION — why the blocker is false` once per open BLOCKER. Set the key to `false` to disable
this response and remove it from fix-pass instructions. MAJOR and repeated BLOCKER requests are returned for
correction; requests for open MINOR findings are ignored. The entire response is checked before any answer is recorded;
accepted FIXED answers survive restarts.

A finding the human accepted as a known limitation is answered `FINDING 3: ACCEPTED — questions-2: why`, where
`questions-2` is a questions file of a task of the round that the human answered after the round opened and that names
the finding (`finding 3` or `#3`). The harness checks both, records the finding as accepted by the human, and shows it so
to the reviewers, who do not reopen it. Without such an answer the response is sent back for correction.

Each request waits for a free investigator outside the team who neither reported the finding nor reviewed the
pass being answered. The investigator examines only that finding at the handed-over commit, without a bus,
and reports `OPINION: CONFIRMED` or `OPINION: NOT CONFIRMED`, followed by what it read or ran and what it showed.
An invalid report receives the same two corrections as a missing review verdict. An unconfirmed finding closes
permanently under its original number; the PR table names the investigator and retains the evidence. A confirmed
blocker returns to the lead for a code fix in the same fix pass, with no additional charge against `fix_passes`.
Every opinion must be accepted and every confirmed blocker answered FIXED before verification begins at a new tip.
If all blocking findings close as not confirmed and the tip is unchanged, the pass is approved without another
review and follows the round's usual merge or approval policy.

A failed run, a run without a final status, or a report still missing its opinion after the allowed corrections
is assigned to another independent investigator. An investigator silent for `[review] replace_after_minutes`
is replaced too; runs its provider refused (a rate limit, a used-up quota) do not end the silence, so a reviewer
refused run after run is replaced that long after the review was asked. Replaced queued, waiting or quota-paused tasks are stopped and their scheduled wake is removed,
so their investigators become available for other requests. Previous investigators are excluded from subsequent draws. A request has at most three
assignments (the original and two replacements); when nobody eligible is free it waits until one is available.
After the third unsuccessful assignment, one human notice lists the round, finding, all three investigators,
their tasks and how each assignment ended. Inspect those tasks and arrange an independent opinion before
continuing the round; no fourth investigator is asked automatically.

On daemon restart, an unanswered assignment resumes its existing task when that task can resume and its
worktree survives, or waits for another investigator when the task ended, awaits human answers, or its
task/worktree is gone.
Accepted opinions and FIXED answers survive;
recovery and replacements do not consume another fix pass. `agent status <round>` names each waiting finding,
its investigator and assignment time, or says it waits for a free independent investigator. `agent log <round>`
tells the requests, unsuccessful assignments and decisions, including the first evidence line and the full evidence.

The history records `second_opinion_asked`, `finding_confirmed`, `finding_not_confirmed` and `second_opinion_ended`
(replacement and exhaustion), and each request names its selected investigator.

### Checks before the review

Before the review the daemon checks the round's own diff and commits through git, with no model, if the repository has a
`[repos.NAME.checks]` table in `agents.toml` ([`docs/configuration.md`](docs/configuration.md)): the lists of path patterns that
say what is a test, what is production code and what judges a round. A round that changes an existing test other than by added
lines, or a protected file, waits for your decision. The questions group findings by kind and judge: one question lists all
paths of that kind with their findings. Answer every question with `allow`, `refuse`, or `allow except <path> <path> ...`.
The exception paths must belong to that question: they are refused and the others allowed. A refusal in any group refuses
the path. `agent answer` and the daemon reject `ok`, blank verdicts, unsupported words and unknown exception paths before
accepting any answers. Other questions still accept `ok`. A pending checks file written by an older daemon keeps its old
per-file questions and verdict rules, including `ok` accepting the recommendation to refuse.

A task file can say what it is in one line: `Short desc: Fix the typo in the README`, among the header lines before the
brief, at most 70 characters ([the format](docs/task-list.md)). For a task given as text use
`agent run --short-desc "Fix the typo" claude-1 "..."`. Every notification the daemon sends about a task starts with
`Repo`, `Time` (the minute in the daemon's local time zone, `Time: 2026-11-21 17:30`) and `Task:` (that description), then the agent, `Task ID:`, the team, the status and the note; when it
concerns an item it names it, number and title, on a line of its own after the fields (the title of the part for a
split part), and it ends with a block `TASK (<task>):` with the first sentences of the task's brief. A task without the
line has a description derived from its brief: its first sentence cut to 70 characters. `agent status` ends the line of
each team with its description in quotes, and `agent status --json` (alone, or with a team or a task) prints the teams as one
JSON array in which each team has its `short_desc`. A notification about an item names the item the notification itself is
about (a notice about a pull request or a failed member, for instance, names that item), and the notification that a whole
team is done names none. `--short-desc` takes one line only.

`agent run` refuses a task list with a line that looks like an item but is not one: an item written as a heading
(`## [ ] 1.1 Title`) or as a bullet (`- [ ] 1.1 Title`, `* [ ] 1.1 Title`) is read as text, so the work it names would
never start. Nothing is created, and the command exits with status 1 and prints every such line:

```text
the task list has lines that look like items but are not items:
  line 12: ## [ ] 1.1 Server and menu
An item is `[ ] N.M Title` at column 0 under a feature `N. Title`. Write it so, or indent the line to keep it as text.
```

An indented line is kept as text and is never refused. A team that was started before this check keeps running.

A task list can allow required path changes beforehand. Put `Allow: Cargo.toml` or, for example,
`Allow: tests/**/*.golden` before its brief (after `Coordinator:` if present). The paths are relative to the repository
root, with only `*`, `**` and `?` as glob operators. Invalid or overly broad patterns and patterns reaching `AGENTS.md`,
`CLAUDE.md` or `.github/workflows/` are refused before work starts. These allowances survive every round and daemon
restart, and `agent run` prints them. They permit covered test and protected-path changes, while other paths and
all markers still follow the checks above. Human answers continue to be recorded per path in the unchanged
`checks.json`. The harness lists changed covered paths with their covering directives under `## Allowed beforehand`
in each pull request; it omits the heading when none changed. See [the task-list format](docs/task-list.md).

The approvals you give in answer to the round's checks reach the same description: each pull request lists, under
`## Allowed by the human`, the files and kinds you allowed, so reviewers and the security checker see the approval
instead of blocking a change you already allowed. The heading appears only when such an approval exists.

A two-parent merge counts changes its resolution made beyond git's automatic merge, on paths the round itself changes
against the base. A clean merge of the base branch brings no edit of a frozen test of its own, even when the round changed the
same test file; `git merge -s ours` changes nothing. A resolution that removes a frozen test line still counts. Conflicted
paths retain their changes against the first parent; merges with more than two parents retain the first-parent check.

With `versioned_dirs = ["crates/*"]` under `[repos.NAME.checks]` the checks also hold the round to the version rule: a round that
changes the code of a versioned crate (any file of its directory that is no test and not its `Cargo.toml`) has to raise its
`version` by one minor — `0.5.3` becomes `0.6.0` — and a round that raises a version changes something else in the crate. The
version is raised from the one at the merge base, or from the one at the tip of the target branch when that branch raised it
since: a branch behind a `main` that is already at `0.6.0` raises to `0.7.0`, never to a version `main` has. The
round goes back to the team with the directory, the version it is raised from and the version expected, like any other issue
the team can fix. The key is empty by default and the rule is then off.

The version raise this rule asks for is not a change of a protected file: when `protected_paths` covers a versioned crate's
`Cargo.toml` and the round's diff of that file changes exactly one line (one removed, one added) while the crate's version
differs between the base and the tip, you are not asked about it, and a raise made after you allowed the file does not take
your allowance back. A manifest diff that changes any other line as well (a dependency, a feature) is asked as before.

An allowance you gave for a test file holds while the round takes out of it no line of `main` beyond those you allowed, and
no line it adds weakens a test. A fix pass that only reworks the round's own lines in that file does not ask you again; one
that takes out another line of `main`, or weakens a test, takes the allowance back and asks you again.

The same checks read three more things in the round's added lines. A line of a test file (a file of `test_paths`) or of
`build.rs` that ends the process running it — `process::exit(`, `libc::exit(`, `libc::_exit(`, or `os.Exit(` in Go — lets the
test pass without checking anything, so it goes back to the team. A `cfg` attribute other than `#[cfg(test)]` on the line before a
`mod tests` line, or on the same line, hides the tests of that module, and goes back to the team as well. A round that
changes `build.rs`, or adds a `[build-dependencies]` table or a `proc-macro = true` key to a `Cargo.toml`, adds a build script
that runs at build time with the rights of the daemon and that no test judges; it goes back to the team too. The pull request's
description names a file to allow these, with the reason, as it does for skipped tests and lint suppressions. A `Cargo.toml` is
read by its name only; other TOML files have no markers.

A round that changes code without adding tests, or adds a skipped test, a lint suppression or code that asks whether it
runs under test, or commits production code before the `RED:` commit with its failing test (a test counts when it is in a file
of `test_paths` or in the `#[cfg(test)] mod` block that ends a Rust file, as for the size of a PR) (TDD-1: the test and its stub
come first; a commit that says `Test-First: not possible — <reason>` is the way out, and what was never committed is not
judged; code that was pushed before its `RED:` commit is not judged once a `RED:` commit with test lines comes after it (a pushed
branch is not rewritten); the check follows the ancestry of each commit, so a member's branch merged into a lead's is judged by its own
history, and a round without any test lines is `NoTests` only) goes back to the team with the reasons, `[review] check_passes` times (2), and then you are asked. If a check also finds changes that only you may allow, you are asked about those
changes first, before the team starts its next pass. After your answer, the remaining findings go back to the team;
the question itself uses no team pass, and what you allowed is asked again if the team changes that file
afterwards, unless the change only adds lines to it and no added line skips, compiles out, returns early from or makes
a test panic (`#[ignore`, `#[cfg(`, `return;`, `return Ok(())`, `should_panic`). A file that loses a line, is renamed,
deleted or binary-changed is asked again. If the passes are already used up, you are asked about all remaining findings.
A commit that takes lines out of a test its `RED:` commit froze, and is not a `TEST-FIX:` commit of test files only, is a
finding the team cannot repair: the commit is in the branch for good and published history is never rewritten. Such a
finding is never sent back to the team and spends none of its passes: you are asked about it at once, all the commits of
the round in one question that shows each commit's subject, its author and the lines it added to and took out of the
test. What you answer is kept for the item until it is closed, by the commit and the path: `allow` is not asked again
through fix passes, merges of the base, a split into parts or a restart of the daemon, and `refuse` is recorded, sends
nothing back to the team (it cannot undo a commit) and is not asked again either. A new commit that changes a frozen test is a new question, which says what was allowed
before. A file you allowed or refused before this was so (`checks.json` of an earlier version) covers the commits that were in
the round then, and no later one. A `TEST-FIX:` commit that also changes a file that is not a test (by the `test_paths` of the repository) is
no test fix: it is such a finding too. Answer with `allow` or `refuse`; `allow except` names paths and does not apply to
commits.
A file you refused stays refused until the item is closed, and the round goes back to the team until it undoes the change,
but only until the team changes that file again: a commit to a refused file made after the refusal lifts the refusal, and you are
asked about the file again, together with the new commit, as for any change. `allow` starts the review; `refuse` sends the round
back once more and the file is not asked again until another commit changes it. A refused file that nobody has changed since is
sent back and not asked, as before. The decision line of the log (`conclude_checks`) says how many refusals were lifted
(`lifted=<n>`).
**A commit of a frozen test is refused while it can still be undone.** The `git` of every run an agent starts is given a
`commit-msg` hook (through `core.hooksPath` in the run's environment: nothing is written into the repository, and the
repository's own hooks keep running). The hook runs `agent guard-commit`, which asks the rule above while the commit is only
staged: a commit that takes lines out of a test a `RED:` commit of the branch froze, and is not a `TEST-FIX:` commit of test
files only, is not made. The agent is told the rule, which file and which `RED:` commit, and how to make the commit that is
allowed (a `TEST-FIX:` commit of the test files; the rest in a commit of its own). The hook costs no question to you, works
for every CLI that commits through `git`, reads the branch and writes nothing, so a commit that is already made — on the remote
or not — is never touched, and it never tells anyone to rewrite published history. Commits made by a merge, a cherry-pick, a
revert or a rebase are not judged, except a merge in a team that publishes every item from its own branch
(`[repos.NAME] publication = "per-item"`): every commit such a merge brings in has to be a commit of `origin/<base>` as it
was last fetched, and a merge that brings in any other commit is refused before it is made — another item's work must not
enter this item's branch. The agent is told which commit it tried to merge, that only `origin/<base>` may be merged and
that `git merge --abort` undoes the merge; the refusal is left as `<merged> <base>` in `commit-refused-foreign-merge` in
the run's directory, and the daemon logs one `commit_refused_foreign_merge` (warn, with `task`, `run`, `merged` and `base`)
when the run's process is gone. It is an early warning: `git merge --no-verify` skips the hook, and a branch carrying
another item's commits is still not published. An amend is judged against the parent of the commit it replaces, and the
worktree of a repository with `commit_guard = false`, a commit other than such a merge in a repository with no
`[repos.NAME.checks]` table, a directory that is no task's
worktree and a home that cannot be read are not judged (the last one says so). Only the guard's refusal, which has a status of its own
(86), stops a commit; any other status of `agent` lets it through. The guard has five seconds to answer; on timeout the
hook allows the commit and writes `team-agents: commit guard timed out; allowing commit` to stderr. A guard that ignores
termination is killed after one further second. The call record keeps the timeout status (`guard 124`, or `guard 137`
after forced termination), and the checks before review still judge the commit. Each hook discovers the repository and
its original hook in one git call. When the repository cannot yet be identified, as during `git init` or `git clone`,
the hook quietly allows the transaction. An amend is recognised from the command line of `git`
(`--amend` and its abbreviations, a value of `-m` is not an option); an alias that hides `--amend` in its definition is
judged as a new commit. `git commit --no-verify`, `git -c core.hooksPath= commit` and a commit in a cleaned environment skip
the hook. **The second look at the end of a run.** When a run's process is gone, every commit it made (the commits after the one
its worktree was at when it started) is judged again by the same rule, merge commits left out, in a task worktree of a
repository whose guard is on and whose `[checks] test_paths` is not empty; a run it does not apply to costs no git call. Each
commit the guard would have refused is logged as `commit_guard_bypassed` (warn, with `task`, `run`, `commit` and `paths`) and listed
as `<short sha> <path>` in `commit-guard-bypassed` in the run's directory, which `agent status <task>` shows. Nothing is reverted:
the checks before the review still send the round back. A failure of git is logged as `git_call_failed` and the run goes on.
**Every commit names the step it serves.** The plan of a task of an item says which requirement each step serves: the
harness numbers the item's requirements when it gives the item to the agent (`R1`, `R2`, ... for the bullets of its
`Expected result:`, `K1`, `K2`, ... for its `Checks:`), and a step carries a `For: R1, K2` line in `.agent/plan.md`
([`docs/plan.md`](docs/plan.md)). A run that ends `STATUS: DONE` with a step that is not given up and names no requirement,
or one the item does not have, is sent back for its plan (counted by `[plan] bounces` like the other corrections). A plan
with no `For:` line that was started before this version reads as before. In the worktree of a task whose plan has `For:` lines
the same `commit-msg` hook refuses a commit whose message has no `Step: N.M` line naming a step of the plan — `RED:`,
`TEST-FIX:` and merge commits too — and tells the agent what to add; the `Step:` line sits in the trailers that end the message (the last paragraph holds trailers only; the scissors line of `git commit -v` and what follows it are not read). The commits the harness itself makes are not checked, and
`git commit --no-verify` skips the check. Git runs no commit hook for a plain cherry-pick, revert or rebase.
It is "Round checks before the review" in [`docs/architecture.md`](docs/architecture.md).

**The worker's checklist.** With `[repos.<name>.checks] worker_checklist` set to a file of the repository, the harness gives a pool worker the round's diff and that checklist before the round goes to its review, once for each pass. The worker changes nothing; it lists what the diff misses, one line per flag, or `NO FLAGS`. The report goes to the lead, which fixes the flags that are right (commit, `agent gate`, `STATUS: DONE`) or ends with `STATUS: DONE` at once. The report is rated `used` by the harness, so it does not block the lead's next `By: worker` step. The round waits for the report at most `[workers] checklist_minutes` (default 15); without a free worker, or after a failed worker run, it goes on without it. The checklist never replaces the review or the checks before it. Two log events record it: `review_checklist_asked` and `review_checklist_ended` (`info`), stored in daemon history from schema 85 (`085-review-checklist-events.sql` adds the two event names to the history table; existing history is kept).

### The gate

A gate is run with `agent gate`, by an agent in its worktree (the human can run it too):

| Command | What it does |
|---|---|
| `agent gate [task]` | runs the repository's gate command (`[repos.NAME] gate`) in a detached checkout of the judged commit and says what it said; the task is the one named, or the task of the worktree the command runs in (also from a subdirectory) — outside a worktree, with no task named, it fails at once |

Before checking git or reusing an earlier result, the daemon reads `.agent/plan.md` in the worktree. A gate asked for
by a task is checked as soon as it arrives, before it waits in the gate queue, and checked again when its turn comes,
so a plan changed while it waits still refuses it; the harness's own merge gate is checked when it runs. If the plan
does not parse, the gate is refused with the parser's line and reason: fix the plan, then run `agent gate` again. The
command does not run, no gate result or gate output log is written, and the previous gate result is kept. The daemon
logs `gate_plan_unreadable` (`warn`, fields `task`, `error`). This applies to every task, including a solo task. A
missing or readable plan allows the gate to proceed. A failure to read the file also warns and proceeds.

Before the command starts, the daemon pins the task's commit and creates a detached git worktree under
`AGENTS_HOME/verify/<task>/<n>/<task>/`. Ignored build files, uncommitted changes and processes changing the live
worktree cannot change what this command builds. The existing record format is unchanged: `result.head` names the
pinned commit, so a commit made in the live worktree during the gate is not covered by its pass.

`[verify] sandbox = true` is the default even when the configuration has no `[verify]` section. The gate runs through
`agent sandbox-exec` with writes confined to its verification directory, its separate temporary directory, `/dev/null`
and the machine test lock with its `.queue/` and `.progress` paths. The lock path is read from `TEST_LOCK_FILE` when
the daemon starts (default `/tmp/.make.command.lck`). All available scopes valid for write confinement are requested.
If the required Landlock protection is unavailable, the gate is refused with `sandbox_unavailable` before its command
starts; it never falls back to unrestricted execution. A human on such a kernel can set `[verify] sandbox = false`;
the gate still runs in the detached checkout. `agent debug` shows the configured verification sandbox and cache policy.

Every gate gets fresh `CARGO_TARGET_DIR`, `CARGO_HOME`, `GOCACHE`, `GOPATH` and `XDG_CACHE_HOME` beneath its verification
directory. `TMPDIR` is a fresh directory on the daemon's temporary filesystem, normally `/tmp`, rather than the
`AGENTS_HOME` filesystem: tests can then use file timestamps beyond ext4's limit. `SQLITE_TMPDIR` is set to the same
directory, so SQLite does not fall back to `/var/tmp`, which the sandbox refuses. The daemon removes both the checkout
and the temporary directory after the whole command group ends, including failure, timeout and cancellation.
`[verify] keep_target = true` retains one task's Cargo target and Cargo home between gates; the default is `false`.
Retention is faster, but an earlier commit's build can leave files that a later gate uses. Other caches remain fresh.

The checks of a plan and of a worker's steps follow the same rule as the gate. A check judges the commit the worktree
holds at the end of its run (or the commit a worker left, for a worker's step), never the files that are only in the
worktree. The daemon checks that commit out into `AGENTS_HOME/verify/<task>/check-<pid>-<n>/<task>/` with the same `[verify]`
policy as the gate: a command runs there under `agent sandbox-exec` (writes confined to that directory and its temporary directory),
and an `exists` check reads that checkout. The sandbox is decided before the check starts: a kernel that cannot apply it
fails the check with `sandbox_unavailable`. The checkout and its temporary directory are removed when the check has ended. Unlike the gate, the checks of one task share one build directory, `AGENTS_HOME/verify/check-build/<task>/` (Cargo target and Cargo home), whatever `[verify] keep_target` says: a check moves it into its checkout before it starts and back when it ends, so only the running check can write it, and a second check of the same task that starts meanwhile builds from nothing. An earlier commit's build can leave files that a later check uses; the gate still builds the commit on its own. The daemon deletes the directory when the task is done, stopped or failed, and `agent remove` deletes it with the task's other files. A worker's checks use the build directory of the member that asked for them.
A check of a run that ends with uncommitted changes in its worktree is still judged on the commit, and its judgement
names the paths left out: `uncommitted, not judged: <paths>; commit them`. A check that passes on the commit still passes.

`[verify] census = "nextest"` makes the daemon run `cargo nextest list --ignore-default-filter --workspace --all-features --locked --message-format json` in the pinned tip's verification checkout. It counts every binary-qualified, non-ignored test and compares that count with exactly one nextest `Summary [` line captured directly from the gate process. A default filter that leaves runnable tests out of the gate fails the census. A missing or ambiguous summary, or a different run count, sends the round back with `test_census_mismatch`, the counts and the gate log. The daemon never reads counts back from a checkout-visible file. If the inventory command fails, the gate still runs: a failing gate keeps its output and failure record, while a passing gate is refused without a usable inventory. Captured output is limited to 16 MiB per stream; a pipe left open for five seconds after the supervised command ends refuses verification. The default, `"off"`, preserves exit-status gate decisions.

The census adds a `test_census_mismatch` gate outcome carrying the listed, run and skipped counts. Old gate records still load; older binaries cannot read the new outcome. History schema 70 admits the warning and preserves existing logs, round links, search entries and cursors. Keep a pre-upgrade history backup before downgrading: older daemons refuse a newer history schema.

With the same setting the precheck of a round also lists the tests of the round's merge base, once per commit: the listing is cached in `AGENTS_HOME/verify/census/<commit>.json`. A round whose tip no longer lists a test that its merge base listed is sent back to the team, naming each removed test, the same way as a round that changes an existing test: only the human allows it, with an `Allow:` line or an answer to the question. A test that the base listed under a different name counts as removed and as added. These comparisons run in background jobs while the daemon continues handling socket requests and heartbeats. While a listing runs, `agent status` shows the round as waiting for `a gate of the harness, owed by the harness`, not for the human. Each listing attempt has its own checkout and temporary logs, removed after completion, and always uses fresh build artifacts even with `keep_target = true`.

The verification sandbox does not restrict networking or reads. Its private Cargo home downloads the dependencies
named by `Cargo.lock`, with Cargo's checksum checks. Verified code can still read container secrets such as
`/run/secrets`; pathname Unix socket connections are also unrestricted, including connections to privileged services.
These are known limits of write confinement, not additional readable or network restrictions.

The gates of all the tasks wait in one queue in the daemon and are started by priority, and in the order they were
asked within one priority; the command waits for its turn and then for the gate (at most 16 wait; the next is refused). The queue goes by priority: the harness's own gate (the merge gate of a done lead or of an approved item) first, then the gates of members, coordinators, workers and solo tasks, then those of reviewers and investigators; within one priority, in the order asked. The gate command gets `TEST_LOCK_PRIORITY` (`merge` for the harness's own gate, `member` for the second group, unset for the third), so it keeps that order in the machine's test-lock line too. With `[verify] gates_at_once` above 1, up to that many gates of different tasks run at once, still started by priority (the harness's own gate, then members, then reviewers), and in the order they were asked within one priority; each one's tests wait for the machine's test lock, so the others build and lint meanwhile. A reviewer's or
investigator's gate whose run has ended is dropped at its turn without running (logged as `gate_dropped`). The command is stopped,
with everything it started, after `gate_timeout_minutes` (default 30, counted from the start of the command, not from its
turn in the queue) and is recorded as failed. The daemon runs the command with `TEST_LOCK_WAIT=1`, so a gate that finds
the machine's test lock held by another test run waits in line for it instead of being refused; `tools/test-lock.sh` marks
the wait in the file the daemon names in `TEST_LOCK_MARK`, and the daemon pauses the gate's timeout while the mark reads
`waiting`, so the wait does not count against it either. `TEST_LOCK_PRIORITY=merge` or `member` gives a waiter an earlier place in line:
merge waiters first, then member waiters, then every other waiter, each in the order it came; the daemon sets it for the
gates it runs. An unknown value is told and waits at the ordinary place. A copy of the script on an older branch keeps
the same order. A single wait longer than 90 minutes is stopped and recorded as if
the busy lock had refused it (exit 75): it ran no check and is not a failure of the commit. Only `tools/test-lock.sh` itself holds the lock, not the
commands it runs, so a process a test leaves behind does not keep it once the gate is over; stopping or pausing the task stops its gate too. A holder of the test lock is taken for hung — its test run stopped and the lock taken over by the next in line — only when it is alive past `TEST_LOCK_STALE_MIN` minutes (default 10) *and* its process group has used no CPU for `TEST_LOCK_IDLE_SEC` seconds (default 60), or when it is past `TEST_LOCK_MAX_MIN` minutes (default 30), whatever it does; a gate that is slow under the load of other teams but works is left alone. The CPU is sampled by whoever asks for the lock, into `<lock file>.progress`, and the stop message says why: `no CPU for <n> s` or `past <m> min`. A holder that runs in another PID namespace — a gate inside the daemon's container — is never stopped from here: the caller names it and waits for the holder to end, because its process-group number means nothing on this side. A waiter is kept in line by an `flock` on its place file, not by a PID, so a waiter that runs in another PID namespace is not dropped either. A test run of a branch whose `tools/test-lock.sh` predates this (it judges waiters and holders by PID) still excludes the others by the `flock` on the lock file, but it judges a holder of another PID namespace by its PID: it can drop a waiter of the container's place or, once the holder looks stale, signal the container holder's process-group number. Update the branch (merge the base branch) before its gates run beside the daemon's container. The result is recorded with the pinned commit
and whether the live tree was clean before the gate and the verification tree stayed clean, in `records/<task>/gate.json` and the task's activity log, and the full output is
in `tasks/<task>/gate-<n>.log`. That log contains the command’s output, followed, when `[repo.stages]` sets `before_pr_published` checks and the command passed, by each check’s output under the line `== before_pr_published check <name> ==`. The first line `agent gate` prints names this log first, and the record only as the harness's copy that a run cannot read: a sandboxed run cannot read `records/`, and when its shell cuts the command short it waits for the log's line that says the steps passed or failed instead of asking for the gate again. A companion
`gate-<n>.verification.json` records the judged `head` and `sandbox` mode (`writes` or `off`) without changing the
strict `gate.json` format; reused results retain their original mode. Missing companions on old gates mean the mode
is unknown. The daemon logs each recorded gate that starts as `gate_started` at `info` with its task and head (a gate answered from an earlier gate without running is not started), and logs sandboxed gates as `sandbox_applied`; private wrapper diagnostics are kept outside
the command’s writable paths in `gate-<n>.sandbox`. A gate that does not pass also keeps the full output of each of its steps: the daemon copies the `build/gate/<step>.log` files of its checkout, which is removed when the gate ends, to `tasks/<task>/gate-<n>.<step>.log`, and names each copy in the last lines of `gate-<n>.log` as `full log: tasks/<task>/gate-<n>.<step>.log`. A file over 20 MiB keeps its last 20 MiB after a first line `[first <k> bytes cut]`. Symbolic links and other files that are not regular files are not copied, and a file is never read through a link or past its length at the open. A step named `list` is copied as `gate-<n>._list.log`, because `gate-<n>.list.log` is the gate's own census listing; a step whose name starts with `_` is copied with one more `_` in front, so that no two copies share a name. A copy that fails is logged as `gate_log_copy_failed` and does not change the result. When the gate ran in the sandbox and a kept step log shows refused file access (`Permission denied` or `PermissionDenied`), the daemon ends `gate-<n>.log` with a note for the agent, which `agent gate` shows last (`prompts/harness/run/gate-sandbox-refusals.md`): the gate's sandbox is the daemon's and no branch changes it, a test may write only inside the checkout and under `$TMPDIR`, test paths come from `TMPDIR` or the checkout, and a change that needs a new grant is split — the grant first, merged and running in the daemon, then the code that uses it — through a question to the human. The note does not change the result; a note that cannot be written is logged as `gate_log_copy_failed`. The preceding record is kept in `tasks/<task>/gate-previous.json` to disclose a
second-run pass; older task directories without that optional file remain readable. A tree is not clean when a file is changed or untracked, when a merge waits to be committed
or when the gate itself changed the tree or `HEAD`: such a gate may run, but its pass is not a pass of the commit. A run
that waits for its own gate is never cut by the watchdog. The command succeeds for a pass and fails (status 1) for a
failure, a timeout and a refusal. The command says first where the result is recorded: a model CLI cuts a shell command that runs long (the Bash tool of Claude Code has a time limit, in minutes, and a gate may take 30) while the gate goes on, and the agent uses the command's reported result; full sandbox mode cannot read the protected record. When a gate ends after the run that asked for it, the harness wakes the team member or coordinator with the result (on failure, or on a pass after `STATUS: SLEEPING`); a reviewer or investigator is not woken.

A gate is not run again when its answer is already known. When the tree is clean, `HEAD` is the commit of the task's
last gate and the gate command and its `before_pr_published` checks have not changed, a gate that passed there is answered with that pass, and one that failed
there twice in a row is answered with its last failure: the command says the same as that gate did, the new
`gate-<n>.log` holds that gate's output and ends with a line `gate: not run again: ...` that says why and what to do (for
a failure: fix the cause and commit, or, when the failure is not caused by the change, say so in the questions file; once
the human answers a question of the task, the next gate runs, and a failure before that answer is not answered with
again: the failures count from 1 after the answer). A pass is shared between the tasks of a team: when the last gate of another task of the same team
passed on the same commit with the same command and checks, a gate asked on a clean tree at that commit is answered with that pass,
and its last line names the task whose gate ran (`... in the gate of task <task> ...`); a failure is answered only to
the task whose gate failed. A gate that the busy test lock still refused (a gate command that does not wait in line exits with 75 and says "another tests are running now") ran no check and does not count: it is neither a failure nor a pass of the commit, it does not reset the count of the failures before it, and the next gate runs. A new commit, a changed tree, a changed command or changed checks runs the gate again. The daemon logs each such
answer as `checks_decided` with `outcome` `gate_reused`, the `head`, `from_task` (the task whose pass it repeats, empty
for the task's own gate), the `gate` it repeats (`passed`, `failed` or
`timed_out`) and the `failures` in a row. The daemon remembers the last gates in memory only: after a restart of the
daemon the first gate of each task runs again. Details: [`docs/architecture.md`](docs/architecture.md), "The gate".

While other teams work, run single tests with `make test-one`, not with a plain `cargo test`: the plain command runs
beside a gate without the machine's test lock and adds the load that fails it.

```sh
make test-one CRATE=agent-core TEST=prompt     # cargo test -p agent-core --all-features --locked prompt, under the lock
GATE_WAIT=1 make test-one CRATE=agent          # waits in line for the lock instead of being refused
```

`CRATE` is required (without it the target prints `usage: make test-one CRATE=<crate> [TEST=<filter>]` and fails);
`TEST` is a `cargo test` filter. A busy lock refuses with the message "another tests are running now": the lock script exits with 75, and `make` reports
it as `Error 75` and exits with 2 itself.

### Compatibility and upgrades

**Upgrading from before 0.304.0:** Idle housekeeping and team removal read worktrees without identity records through the trusted repository checkout saved in `snapshot-checkouts/<repo>`, using its worktree admin directory. No identity record is reconstructed from the old worktree. Missing, unreadable or invalid saved checkout metadata refuses removal and names the metadata file; finished tasks keep their status.

Socket requests may include an optional `token` beside `client`: the owner's token for `cli` or
`dashboard`, or a run's token for `run` with its `task`. The token is omitted when absent, so existing
CLI and dashboard requests retain their wire format and all supported protocol versions still read them.
Tokens have redacted `Debug` and `Display` output and are separate from client identities recorded in
history and subscription events. Before every request, CLI commands and dashboard answers read
`AGENTS_HOME/control.token` if it exists. Token changes take effect on the next request, including an
already connected command. When the file is absent, requests keep the legacy wire format; an unreadable
file is an error that names its path. Token files must be UTF-8 and at most 4096 bytes.

CLI commands started inside an agent run use `AGENT_RUN_TASK` and `AGENT_RUN_TOKEN` instead when
`AGENT_RUN_HOME` resolves to the same canonical directory as the command's `AGENTS_HOME`. All three
variables must be set. In that case the command neither reads nor sends the owner's token, including
when it reconnects to negotiate an older protocol. Missing run variables or a different home select the
owner's token instead, so a test daemon in a temporary home does not receive its parent run's identity.
A complete run identity with an unresolvable home, invalid task or non-UTF-8 task/token fails explicitly.
The dashboard always uses the owner's token. This transport does not create tokens or authenticate requests.
Full control events retain a run's task identity; activity summaries classify runs as `cli` and read
back without the run's task, without adding a history keyword or changing the database schema.
This representation relies on the subsequent authorization layer restricting runs to their own task's
gate and refusing their controls and answers. An older daemon can read requests without
these additions; it refuses a request containing `token` or a `run` client.

The optional `escalations` state field (agent-core 0.174.0) retains gate send-backs and human holds,
split refusals, asleep-team wake counts and merge refusals across daemon restarts. Schema 15 stays unchanged: older state files load with empty escalations,
and a state without counters or holds is written byte for byte as before. While any counter or hold remains,
`state.json` includes `escalations`, and an older daemon refuses the unknown field, just as with `commit_cuts`.
See [the field's format](docs/state.md#escalations-optional-absent-in-a-state-written-before-agent-core-01740).

Each version reads what an older one wrote: the state (`state.json`, schema 15 now) is migrated when the daemon loads
it, and the history (`history.db`, schema 35 now) when the daemon opens it for writing — `agent log` reads an older
history as it is. A version that adds a field, a log event or a table migrates forward and keeps every record. The way
back is closed: **an older daemon refuses a state or a history of a newer schema**, so keep a copy of `state.json` and
`history.db` before an upgrade if you may need to return. The CLI and the daemon talk over `agent.sock` with protocol
negotiation (versions 3 to 11 now): a newer CLI falls back to what an older daemon speaks, and loses only the fields the
older protocol lacks; protocol 11 adds the shares of each team to a status reply; an older daemon refuses a command declared with a newer protocol version with `UnsupportedVersion`,
such as `swap` (protocol 10). The socket API introduces `Command::Swap(SwapRequest { task, agent })` and replies with
`Reply::Applied` or structured `SwapRefusal` failure causes; the `agent swap <task> <agent>` command asks the daemon
for it.
A human-selected holder may be of any tier except a worker; workers serve requests and cannot hold solo, coordinator or member tasks.
Existing state files and historical states without reason `swap` read as before; an older daemon cannot read a state
holding reason `swap`. Restart the daemon after installing a new binary, and replace the CLI together with it. [`WhatsNew.md`](WhatsNew.md) says what each version
changes and what you must do (**Action:**); [`docs/state.md`](docs/state.md) and [`docs/history.md`](docs/history.md)
have the formats.

Team tasks can queue investigation requests. When an investigator is free, the daemon selects the least recently
used eligible investigator and creates a new task in the requester's team, detached at the tip of the branch the
requester's worktree has out (its item branch in the per-item mode; the branch the requester registered on the bus when
its worktree has a detached HEAD). When no commit can be resolved, only that investigation fails, the requester is told
why, and the daemon goes on.
An investigator that holds unfinished work in another team is not given an investigation.
Its prompt asks for instructions and exact commands, forbids pushing, opening pull requests or messaging others,
and ends with `STATUS: DONE` or `STATUS: FAILED`. The daemon saves a completed answer in the request's file,
marks the request done, and sends the whole answer directly to the requester, waking its task. Investigation
work stays local; it is not published. Requests wait while all investigators are busy, and another team's requests
remain for that team. Unknown request kinds are failed once and logged as `investigation_kind_unknown`.

Team state retains the `investigator` task role beside reviewer tasks and records investigation activity; older
state without the role field still loads. History schema 33 accepts investigator runs. Schema 35 adds
`investigation_started`, `investigation_answered` and `investigation_kind_unknown`, preserving existing logs,
round links, search entries and cursors. It also accepts `investigation_requeued` and `investigation_failed`.

An unsuccessful attempt is closed and retried once with a different investigator. If no other configured
investigator is eligible after excluding previous failures and the requester, the request fails immediately
and the requester receives the failure notice. A temporarily busy investigator can still take a later retry. Any unfinished answer stays
in the request file under `## Unfinished answer of <investigator> (<end>)`; it is never sent to the requester
or included in the replacement's prompt. A second failure, a human stop, or expiry of
`[investigations] answer_minutes` (default `30`, allowed `10..=1440`) ends the request and tells the requester
to decide or ask the human in its questions file. The deadline starts when the current investigator task is
created, after worktree setup; queue and setup time do not count. Ended requesters and removed teams fail their requests without a message.
Provider refusals close the attempt instead of pausing, switching agents or retrying the same task; an
investigator remains unavailable until its provider cooldown ends. After restart, live assignments continue,
and requests with no live assigned task return to the queue. Failure decisions are saved before stopping
the investigator and sending the notice; the bus request closes after both succeed. A restart retries
unfinished cleanup or delivery. A crash after sending but before closing may deliver the notice again.

Each team's optional `investigations` records store the request `id`, current `task`, `started` timestamp and
`failed_with` investigator names. The optional `investigation_failures` map retains failure reasons by request
ID so recovery preserves the original decision, including after a cancellation reports a stopped run. Old state
without these fields still loads; empty lists and maps are omitted.

`agentbus inv-add` accepts question, review and conflict requests. Request splits through
`request_investigation`, which requires and validates their item identifiers.

`agentbus inv-add --kind conflict --item <item>` accepts a conflict request for an item and prints the new request id.

For daemon integrations, `agentbus inv-next --task TASK` restricts selection to requests from that task; repeat
`--task` for every live task of the team. Without `--task`, selection remains global. A nonmatching request stays
queued, and the investigator slot limit remains global. The Rust bus wrapper exposes this as `inv_next_for_tasks`;
an empty task set retains the unfiltered behavior of `inv_next`.

## MCP tools available to agents

The bus opens task files (including investigation records, long-run notices, workspace request records and full
activity copies) without following symlinks in the file or its parent directories. These paths must contain
regular files and real directories. Optional record failures are logged; an unreadable long-run notice is not
included in tool responses, and an unreadable workspace record leaves workers unavailable until it is repaired.

`agentbus serve` accepts optional `--agent-program`, `--git-program` and `--setsid-program` absolute executable
paths. The agent path overrides `--agent-cmd` and the team's saved wake command for that server; the other paths
select Git and the detached-process launcher. A supplied path is used directly, with no search of `PATH` or
fallback if it fails. Omitting these flags retains the previous executable selection, including `--agent-cmd`.
The daemon supplies these flags for sandboxed runs. Mode `off` retains its previous MCP command.

The daemon-hosted bus keeps its environment and Git reads separate from a run's inputs.
The environment contains only `AGENTS_HOME`, `HOME`, `LANG` (default `C`) and a fixed system `PATH` plus the daemon's
binary directory. Named, validated absolute paths prevent empty or relative search directories. Executable
resolution rejects writable entries at every path component and symlink hop, including paths through aliases.
The daemon resolves these executables at startup, before any sandboxed run starts.

The prepared Git reader requires an independently recorded worktree, administrative Git directory and common Git
directory. It rejects symlinked path components and a `.git` file pointing elsewhere before each child process.
It also requires absent or empty common `info/attributes`. It admits only fixed commit, status, merge and index reads,
disables fsmonitor, hooks, lazy fetch and replacement objects, and selects an empty attribute source to prevent
external filters or diff drivers from running. Git versions without these controls fail the read. The empty
attribute source currently supports SHA-1 repositories; SHA-256 inspection fails closed. The daemon records these identities at worktree creation under `AGENTS_HOME/bus-host/identity/`.
A pre-existing worktree without a protected record starts without a hosted bus; its mutable `.git` file is never
used to reconstruct that record at launch. Untracked files remain visible regardless of Git configuration. Before certifying a clean tree,
the reader checks index modes without descending into submodules. Any submodule entry refuses inspection,
including clean or unpopulated submodules: recursive status could execute helpers through writable submodule
metadata. The prepared board check refuses an inconclusive inspection with exit `3`.

Sandboxed runs and pool workers use `agent _bus-relay <socket>` as their MCP command. The daemon owns
`AGENTS_HOME/sockets/bus-<task>.sock` (mode `0600`) and starts one `agentbus serve` per connection, serially,
outside the run's sandbox. It stops the bus process group and removes the socket when the run ends. Socket paths
longer than 107 bytes refuse the start with a message naming the path. Other host failures log `bus_host_failed`;
the run starts with an unavailable bus. The relay copies bytes in both directions with bounded buffering; an
unreachable socket prints `the bus of this run is not available: <error>` on stderr and exits `1`.
The bus uses an exact-argument Git adapter and bounded plan reads that reject symlinks. No inherited secrets,
Git configuration environment variables or D-Bus address reach the hosted process.

| Tool | Purpose |
|---|---|
| `list_agents`, `send_message`, `read_messages`, `read_message`, `wait_for_message`, `set_status` | communication (`read_message` reads one long message whole by its number) |
| `reserve`, `release`, `list_reservations` | shared resources; a caller answered `TAKEN` is woken with `<resource> is free now` when the reservation is freed, in any team, so it may end `STATUS: SLEEPING` and wait |
| `notebook_read`, `notebook_append`, `notebook_write_section` | the repository notebook (progress, decisions and next steps) |
| `finding_add`, `finding_resolve` | add or resolve a note about repository paths |
| `checkpoint` | save a resumable work state; a non-coordinator member saves its own archived task record, not carried into a resume |
| `request_investigation`, `investigation_status`, `record_decision` | investigation requests, results and decisions (team coordinators and members only) |
| `delegate`, `delegation_status`, `delegation_feedback` | worker requests (normal tier; an investigator in a team or on a request may ask too, a worker not); optional `requires` matches against pool worker capabilities |
| `team_status`, `claim_lead`, `handover_lead` | teams |
| `quiz_start`, `quiz_answer`, `quiz_results`, `team_exclude` | the qualification quiz |
| `board_add`, `board_list`, `board_claim`, `board_progress`, `board_done`, `board_release` | the team board (`board_add` with `for=<member>`: only that member may claim the item; `board_progress` records how far the claimed item got) |
| `consult_start`, `consult_reply`, `consult_results` | ask the other normal members with a time limit (e.g. for recommendations); silence is shown as NO ANSWER |

`wait_for_message` and `reserve` with `wait_seconds` do not wait for a member who is out. When `from` of
`wait_for_message` names a member of the caller's team whose state is `done` (a task that failed ends as `done` too),
`stopped`, `hung` or `excluded`, and it has written nothing, the call returns at once — at every poll, so also when the
member goes out during the wait — with a result, not an error: `<from> will not write: its task is <state> ...`, what to
do instead (go on without it, or tell the coordinator) and the unread messages, which are marked read. When the holder
of the resource that `reserve` waits for is such a member, the call answers `TAKEN` at once, names the holder's state,
and never takes the resource from it. A `from` that is not a member of the team (the human, an investigator, an empty
one) and a member that is `sleeping` or `paused` are waited for as before. Each early end writes the bus log event
`wait_ended_member_out` with `agent`, `team`, `from` and `state`.

The daemon gives investigation tools only to solo, coordinator and member tasks, including those run by an
investigator-tier agent. Workers, reviewers, investigator tasks and pool worker runs do not see these three tools;
calls to them are refused. A solo task has nobody else to ask: its role text, like the coordinator's and the
member's, tells it to ask an investigator before it writes a technical question to the human.
`agentbus serve --investigations=off|on` controls this access. Omitting the option defaults to `on` with the legacy
role checks, so an older daemon with a newer bus keeps its previous behavior.
Explicit `on` grants the tools to a team task regardless of its agent tier.

Use `request_investigation` only when an investigator would help. Commit first: question and split investigators
start from your branch tip. Accepted, waiting-room and already-pending replies ask you to end your turn with
`STATUS: SLEEPING`;
the answer arrives as a message, which wakes the requester; a failed investigation is told the same way. The message
goes to the agent that holds the requesting task when it arrives, also after a shift or a swap. A solo task is in no
team on the bus, so the daemon wakes it itself: when the task waits and the bus still has unread messages for it, it is
woken within `[limits] wake_ups_per_message` and told to read them first (a message the daemon sent before its restart
does not wake it after one: the task reads it in its next run). While an investigator of its team works, the
team does not count as asleep.

If the bus refuses an investigation answer or failure notice, the daemon saves it in
`state.json` as `pending_investigation_deliveries` and continues running. It retries every tick, including after a
restart, until delivered or the requesting task ends. `investigation_undelivered` warns once per pending message
while the daemon runs; a dropped message has `dropped: true`. Storage, process and unclassified failures on the
first send still fail the daemon. The history upgrade to schema 40 keeps existing logs and admits this warning;
older daemons cannot open the upgraded history (keep a backup before upgrading if downgrading may be needed).

Coordinators, members and solo tasks ask an investigator before writing a technical question for the human, following the
exceptions in their role prompts.
Split and conflict items use `FEATURE.ITEM`: each number is 1–65535, without leading zeros. Invalid items are
refused before queueing; optional item metadata on other kinds does not constrain their decoding.

The optional `kind` argument defaults to `question`. Only the team's coordinator may request `split` or `conflict`,
and both require an `item` argument. A split investigator reads the task-list item and code, then returns a complete
proposal in a JSON block with parts within the configured line limit. The assignment records a task-allocation
activity. The coordinator saves the answer's JSON as its own `split-proposal-<item>.json` and submits it through the
normal split checks; the investigator writes no proposal file for it.

A coordinator can request a conflict investigation with `kind: "conflict"` and `item: "5.1"`. The daemon fetches
the item's open pull request branch and starts the investigator detached at its current remote tip. The investigator
fetches and merges the configured base locally, resolves conflicts and runs affected tests; it never pushes. Its
answer gives the coordinator exact commands, resolved hunks (or complete files when shorter) and the version to set.
An item without an open pull request fails the request and notifies the coordinator. Answers and execution failures
use the same delivery as other investigations. Conflict requests are explicit; exhausted merge passes still ask the
human as before.

Older bus states without these kinds or the optional item still load; legacy question and review kinds retain
their meaning.

### Repository findings

Every role can call `finding_add(kind, paths, text)` to record a short note about repository files.
The kinds are `flaky_test` (a test that fails without a cause in the code), `trap` (misleading code or
documentation), and `environment` (a tool, toolchain or host issue). `paths` is an array of at most ten
repository-relative file or directory paths; `flaky_test` and `trap` require at least one. Paths contain no
spaces or `..` components, have at most 200 characters, and are normalized without `./` or a trailing `/`.
Text has 1–600 characters. A task may have at most ten open findings in each repository.
The result is `ADDED F-<n>`; IDs start at one and increase even after findings are resolved.

Call `finding_resolve(id, reason)` when the cause is fixed or the note is wrong, including a reason of
1–300 characters. Any task may resolve any finding of its repository. The result is `RESOLVED F-<n>`, or
`ALREADY RESOLVED F-<n>` on a repeated resolution. An unknown ID is a not-found error.
Keep progress notes, decisions and remaining work in `notebook_append`.

`agentbus findings --repo <repo> --json` prints a JSON array of open findings, oldest first, with
`id`, `ts`, `author`, `task`, `kind`, `paths` and `text`. Like other bus commands, `--dir` selects an
isolated bus directory; an omitted repository is an invalid-argument error, and storage failures use the
storage error exit class. Addition and resolution publish `finding_added` and `finding_resolved` bus events
to the task's team and log events with those same names.

The append-only journal is `notebooks/<repo>/findings.jsonl` in the bus directory. An addition record has
`op: "add"` and the listing fields; a resolution has `op: "resolve"`, `id`, `ts`, `author`, `task` and
`reason`. A missing journal means no findings. Existing bus state and notebooks are unchanged and require
no migration. The pure run selector ranks exact paths before ancestor paths, then siblings with a parent at least
three components deep. It excludes findings from the same task, already shown IDs and findings older than
`[findings] keep_days` (default `30`, range `0–365`; `0` disables selection). Ties use the newest date, then the
highest numeric ID. `[findings] max_shown` (default `8`, range `1–20`) limits the count; `max_chars` (default `3000`,
range `500–10000`) limits the sum of the texts' character lengths by removing findings from the end. Repository-wide
environment findings match every run. Run paths may contain spaces or exceed the bus finding-input path limit;
backtick path extraction still excludes tokens containing whitespace. Finding text line breaks become spaces in the
rendered section, so each finding occupies one line.

### Durable findings delivery

At the start of each new or resumed run, findings from other tasks on files the run touches are shown once in a dedicated
section of the prompt. These findings help the agent avoid repeating mistakes or rediscovering issues that other tasks
have already found. The agent's own findings and findings that are already resolved are excluded from this list.

Run paths combine committed and uncommitted changes against the merge base with `origin/main`, including untracked
and deleted files, with existing repository paths named in backticks in the item's text. Investigators use the branch
of the task they answer; reviewers use the branch under review. Workers use the files assigned to their step.

If the bus query or delivery bookkeeping fails, the daemon logs `findings_unavailable` and starts the run without the
section. Selected IDs are saved before the run starts; `findings_shown` records their IDs and relevance scores.

The findings are selected according to the `[findings]` configuration section: `keep_days` controls which findings are
fresh enough to be considered (default 30 days, range 0-365 days), `max_shown` limits how many findings are displayed
(default 8, range 1-20), and `max_chars` limits the total character count of all findings text (default 3000,
range 500-10000). The selection algorithm prioritizes path relevance, then recency and numeric finding ID.

The selected findings are shown only once per task, even across daemon restarts. The harness records which findings
were shown in a protected task record (`records/<task>/findings-shown.json`) so that they won't be repeated in subsequent runs of the same task.
This ensures that agents get helpful context at the start of their work without being repeatedly reminded of the same
information.

### Requests to workers

**A request to a worker names its work.** A run whose role is in `[plan] roles` (a solo agent, a member or a
coordinator, the investigator among them when it leads or works as one) sends the four new arguments beside `goal`,
`workdir`, `steps` and `returns`: `for`, the ID of a step of its plan that is still to do or in hand; `files`, the paths
the worker may read and, when it is to produce something, write (relative to the repository, no globs); `check`, a
command or `exists PATH` that shows the result is right — never `reviewer`, never the repository's gate (`[plan]
check_refuse`); and `do`, what to do in the requester's words. The bus asks the harness's `agent _delegation-check` at
the moment of the request, which reads `.agent/plan.md` of the requester's worktree: a request that lacks one of the
four, names a step the plan does not have or that is done or given up, a step whose own check is `reviewer` (checked by the reviewer: the requester does it itself, whatever check the request brings), a path outside the repository, or a refused
check is refused — a check is one command and nothing after it: one that goes on as a sentence (`grep -n x README.md
shows the line`: a word such as `the`, `and`, `shows`, `gives` or `exits`, a word that ends with a comma, or `…`,
unquoted after the command's name) is a refused check too, with the word in the cause; a word that belongs to the
command is quoted (`grep -q 'the' README.md`). Each is refused with a cause of its own (`NoSuchStep`, `StepClosed`, `PathOutside`, `CheckRefused` (also for a reviewer step), `PlanUnreadable`,
`MissingFor`, `MissingFiles`, `MissingCheck`, `MissingDo`, `CheckFailed`), nothing is queued and no worker starts. Such a request is also refused at once (`NoFreeWorker`) when every worker
of the installation pool is running, reserved, awaiting settlement or promised to an earlier request, and (`StepOut`,
exit class Conflict) when an unfinished request of the same task — queued, starting or running — already has the
step and one of the two requests is the harness's (the member asked by its tool and the harness gave the step for it
seconds apart); the refusal names that request (`step 1.3 is with H85 already`). The harness marks its own requests
(`by_harness` in the bus state; absent in older states, which read as the requester's). Two requests of the requester
itself for one step are its own choice and are served; a done, failed or unclear request frees the step. Legacy teams
with worker members retain their own admission path. The requester does a refused step itself; a higher tier never serves it. The worker's request then quotes the step in full, then `Request files:`, `Request check:`
and `Do:`, and the bus records the step's ID with the request (`step` in the bus state; a request recorded before has
none and is served as before). An agent without a plan — a worker, a reviewer, an investigator answering an
investigation request, a run of a home that keeps no plan, or a run whose worktree has no `.agent/plan.md` yet — sends
the old form, which is for look-ups only and waits
in the queue as before.

The daemon's `agentbus delegate` subcommand accepts the same structured request with `--plan PATH`, `--for STEP`,
`--files`, `--check`, `--do`, `--goal`, `--workdir`, `--steps` and `--returns`. With `--for`, it validates the request
and the named plan through the same checks as the MCP tool, and records the step, files and check for settlement.
Without `--for`, its existing `--request` and `--context` form is unchanged. Both forms print the same single request
ID line; refusals retain their cause's exit class. The runtime distinguishes no free worker, unrated earlier
results and a step that is out (which the harness leaves to the request that has it) from other refusals using the exit class and the bus diagnostic, while retaining the original process error.

The subcommand also accepts `--workers NAME,NAME` for the configured pool and `--tasks-dir PATH` for unsettled
worker workspace records. As with the MCP server, an omitted tasks directory defaults to `tasks` beside the bus
state directory. Pool-aware runtime delegation supplies the configured names and its home’s `tasks` directory;
this lets idle pool workers take requests while workers with unsettled workspace records remain reserved.

**A `board_done` needs a gate that passed at your last commit.** The bus asks the harness's hidden `agent
_board_done_check <task>` when a member or a worker submits the result of a board item with `board_done`. The command
reads the task's recorded gate (`records/<task>/gate.json`, written by `agent gate`), or its untrusted
`tasks/<task>/gate.json` copy for external run-side checks, and what git says about the task's
worktree. It says yes (exit 0) when a gate passed at the commit the worktree has out and the tree is clean; it says no
(exit 3, one line on standard output: `no gate passed at <short-sha>: run agent gate in your worktree, then board_done
again`) when there is no gate, the gate failed or timed out, it passed at another commit, or the tree has changes. An
unknown task or an unreadable worktree is a no too, with what is missing. A task without a worktree of its own (a
reviewer, an investigator) is a yes. When the command gives no answer at all (any other exit status), the result goes
through and the bus logs it. An agent that has a reason outside its work passes `gate_exception` to `board_done` with the reason, as before.

**A worker's result is checked before it reaches your branch.** The bus keeps, next to the step, the paths the request
names (`files`), its check (`check`) and what to do (`doing`) — a request that names no path and no check is a look-up, in
the old form, and its result goes to the requester as before. When a worker's run ends `STATUS: DONE`, the daemon runs the
request's check in the worker's worktree (a command, with `[plan] check_seconds` as its limit, or `exists PATH`; never the
repository's gate), decides what the result is worth, and only when it is good brings the worker's commit to the requester's
branch: it takes a snapshot of the requester's worktree first, and the requester's uncommitted and untracked files are left
as they were. The commit that is brought over is what the worker committed since its request was given to it, not
everything its branch holds. The worker's prompt (`prompts/harness/team/delegation.md`) therefore tells it to commit the files a request names
in its own worktree before it ends, and to do the job there even when the requester's worktree seems to have it already;
work it leaves uncommitted is not brought over and the request fails. A job that only reads or runs commands needs no commit: when the worker ends `STATUS: DONE`, the check passes and it left no named file uncommitted, its final message is passed on to the requester as a report, exactly as for a request that names no files. That rule holds over the request: a worker
commits the files also when the request says not to, and says so in its notes; the texts of a member, a coordinator and a
solo agent tell them never to ask for uncommitted edits. A commit that conflicts, or one that would write over a file the requester changed or has, is
not applied: the requester is told, with the files. A result that is wrong — the check failed or ran past its limit, the worker changed a
file the request did not name, it left a file the request names uncommitted, its run reached
`[workers] seconds` and was stopped, or the daemon cannot read what it left (the commit the worker started from, its commits) — is returned
to the requester with the reasons, and the request is answered as `failed`; the requester reads of the one result when the
step had one try, and of every result, each named by its try, when an earlier worker's result was wrong too; what cannot be judged is never brought over. A worker's run that reaches `[workers] seconds` is stopped while it runs — its `run_ended` row carries the cause `worker_seconds` — and its request is settled like any other wrong result, with the reason that the run lasted past the limit: it goes once more to a free worker when `[workers] tries` is above 1 and one is free, and the step goes back to the requester with the reasons otherwise. The
check runs beside the daemon, which goes on with the other tasks meanwhile; a worker whose result is not settled yet (its file is
still in its task directory) is busy and is not given the next request, and only a request the bus still has running for that
worker's task is settled from a file. A good result is told to the requester with the step,
the commit, the files and the end of the check's output, and the step is recorded `confirmed` in the history with the
worker's name. Each stage is written to `tasks/<worker task>/worker-request-<n>.json` before the next starts, so that a
daemon that stops in between goes on from the stage the file names: the check runs once and a commit is brought over once.
A request the bus no longer has has its file removed. **A file that cannot be used is the fault of its request only.** A
`worker-request-<n>.json` that is cut short, has a field this version does not know, holds another request than its name says, cannot be read, or a stage that cannot
be written: the daemon logs a `worker_request_damaged` warning that names the file (and where it is kept), moves the file aside
as `worker-request-<n>.json.damaged` (kept, never deleted, never met again — also after a restart of the daemon), settles
the request as a wrong result — the bus request ends `failed` and the requester is told why and that the worker's work
cannot be judged — and goes on with the other requests, the other teams and the owner loop. Look at the kept file and the
log line to learn what happened to the worker's work: nothing was brought over.
**A wrong result is tried once elsewhere.** When a new local request ends `STATUS: FAILED` or `STATUS: QUESTIONS`, or its `STATUS: DONE` result is wrong (the check failed or
ran past its limit, a file outside `files` was changed, nothing was committed, the run lasted past `[workers] seconds`) and
`[workers] tries` is above 1, the request goes once more to a free worker of another provider (of the same provider when no other is
free): its prompt says who served the request before and why that result did not serve, and the requester is told that the
request went again. A second wrong result returns the step to the requester with the reasons of both results, and no third
worker starts; `tries = 1` never gives a request to a second worker. What the first worker committed is not brought over. The
try is kept in `tasks/<worker task>/worker-try-<n>.json`, and a daemon that stops while the request waits for the second
worker goes on from the file of the first result. A worker whose result is not settled is busy; a request the daemon has
answered keeps it busy until its workspace is released. The lines of `agent status` for the tries and the pull request's description of the returned steps come with a later version.

**Owned settlement.** New local requests bind each execution to its worker, task and run. The final requester
notice names the serving worker and is published once, even when settlement is replayed after a daemon restart.
Late results are dropped and logged. Failed preparation leaves a request dispatchable and never removes a
running worker's workspace. Receipt recovery reads only newly appended messages after its first scan.
Recovery log events `worker_request_requeued` and `worker_request_returned` are also stored in daemon history.

Before a wrong-result retry, the daemon retains a snapshot of the failed
worker's work; a pool retry starts in a fresh workspace from the original requester's commit. The journal lives
in the requester's task directory and preserves both workspace identities and the observed ending.
Existing open requests without the opt-in marker keep their previous handling; loading never opts them in.
A dead CLI, missing status, provider refusal or quota failure returns the request to the queue with its worker
worktree and snapshot. Startup recovers queued and running requests the same way. If the daemon stops after recording a worker's ending but before saving its pending result, startup rebuilds that result from the saved run outcome before dispatch. A fresh execution reuses that
worktree without consuming `[workers] tries`: provider failures prefer another provider, with same-provider
fallback; other interruptions take the first compatible free worker. With none free the request stays queued.
After three no-result returns, the next interruption returns the step to the requester with all causes.
The original workspace branch stays fixed even when the serving worker changes. No new configuration key is needed.

**A request nobody takes is returned.** A request that stays queued because no worker of the pool is free is noted at the
daemon's first look at it (`tasks/<requester task>/worker-wait-<n>.json`; `agent status` shows `waiting since 21:10 (12 min)`).
After `[workers] wait_seconds` (default `600`; `0` waits for ever) the daemon answers it `failed` and tells the requester, in the
request's summary, to do the step itself; the log event is `worker_wait_returned`.
See the [durable format](docs/state.md) and [protocol](docs/architecture.md#request-recovery-protocol).

**Every end of a request is a record of the history.** The daemon writes one `worker_request_ended` record when the result of a
request is settled (`outcome` `report`, `brought`, `conflict`, `again` or `returned`) and when an interrupted request goes
back to the queue or is returned for its interruptions (`worker_request_requeued`, `worker_request_returned`); a request
read again after a restart of the daemon is not recorded twice. The record belongs to the requester's team and round and has
`request`, `task`, `requester`, `step`, `worker`, `worker_task`, `try`, `outcome`, `started`, `seconds` and `cost_usd` (empty
when the worker's CLI did not tell it); `agent log` shows it with the others. Opening an older history upgrades its schema to
29 while preserving its records; older daemons refuse the upgraded history.

**When to give a step to a worker.** The texts of the member, the coordinator and the solo agent, and the bus's
instructions of every run that may call `delegate` (an investigator answering an investigation request among them),
say it: a step with one result, named files and a check a machine runs, the reading and listing of many files, a
mechanical edit by a stated rule — never a decision, a design, a step whose check is `reviewer` or anything that needs
the requester's uncommitted work changed. Mark a plan step `By: worker` with its `Files:`, a machine `Check:` and
`After:` the steps it needs done first; the harness gives it to a worker itself and tells the holder. Use `delegate`
yourself only for look-ups or a step you did not mark. For an explicit request, a refusal or failure means the
requester does the step itself; for an automatic assignment, wait for the result or hand-back notice. The run
prompts tell an agent to mark every step that has exact files, a check a machine runs and needs no decision
`By: worker` before it starts the step itself, and to rate each result of its own `delegate` requests at once with
`delegation_feedback`.

**Questions for a worker.** A read-only question with one answer that can be checked — is a function used
anywhere, which test pins a behaviour, what a command prints on `main` — goes to a worker first: add a look-up
step to the plan, then `delegate` with `for` that step, `files` (the paths the worker reads) and a read-only
`check` (a command that only reads, or `exists PATH`), and say "change no file, commit nothing". The worker
changes nothing and its answer reaches the agent as a report, which the agent rates with `delegation_feedback`.
A question that needs judgment (a design, the meaning of a rule, whether a test is right) goes to an
investigator with `request_investigation`, and so does a question the worker's report does not settle.

The task file's author can put a `Worker steps:` block inside an item's indented description, before its
`Expected result:` and `Checks:` parts. Each `- W<n> Title` has `Files:` and a machine `Check:`, with optional
`After:` references to earlier worker steps of that item. `agent run` refuses malformed blocks with a line number
and reason. The harness writes valid steps into stage `1. Worker steps` before the item's first run, marks them
`By: worker`, and translates `W<n>` to `1.<n>`. The holder adds its own stages after stage 1. A run reporting
`STATUS: DONE` that drops a seeded number or title is sent back to keep it or give it up with `[-]` and a reason.
See [the block format](docs/task-list.md#the-lines) and [plan seeding](docs/plan.md).

A plan can also name dependencies in its note: `After: 1.2, 2.1` lists existing steps that must be `[x]` before
the harness may give the marked step to a worker. The parser refuses empty, invalid, unknown, self-referential or
repeated `After:` lines, and writes valid lines back unchanged. The `[workers]` setting `steps_per_task`
(default `2`, `0` disables automatic assignment) limits
concurrent steps per holder's task. `step_wait_minutes` (default `30`, `0` disables the waiting deadline)
controls how long a step waits for a free worker. Explicit `delegate` requests continue to work as before.
See [the configuration reference](docs/configuration.md).

`[workers] gate_triage` (default `false`) decides who reads a failed gate. With `false`, a gate that fails after a
member's or the coordinator's run has ended wakes that agent with the log path, as before. With `true` and at least
one `[tiers] workers` agent configured, the harness gives the log to a worker first. The worker reads the failed
steps' logs and reports the failing tests and checks, with `file:line` and the first error lines, as a request from
the holder, and the holder is told to call `wait_for_message` for that report (up to 10 minutes) before it reads the
log itself. The worker changes no file and commits nothing. A refused request wakes the holder with the usual text at
once. A passed gate, a solo task, reviewers and investigators are not affected. The report is rated `used` by the
harness, so the holder's next `By: worker` step is not blocked by it. Two log events record it:
`gate_triage_asked` (`info`, the request number) and `gate_triage_not_asked` (`warn`, the refusal or a lost answer).
Both are stored in daemon history from schema 84 (`084-gate-triage-events.sql` adds the two event names to the
history table; existing history is kept).

#### Steps the harness gives out

The harness gives at most one step per task per daemon look to the configured `[tiers] workers` pool, up to
`[workers] steps_per_task` out at once. It selects a `[ ]` step marked `By: worker` with `Files:`, a `Check:` other
than `reviewer`, every `After:` dependency `[x]`, no outstanding bus request and no previous hand-back. A step without the mark is selected too when its `Files:` all match `[repos.<name>.checks] worker_paths` (documentation, the WhatsNew fragment): the holder is told as for a marked step and its commit of those files is refused while the worker has them. It submits
the request as the holder, with the holder's task, branch and worktree, so worker checks, commit bring-over,
retries and result messages follow the same path as an explicit request. It tells the holder which files are
reserved for the worker. A missing worker tier disables this selection.
Stopped teams and holders that are stopped, paused, failed or done receive no new automatic assignments.
A bus, git or protocol-file failure is logged for that holder and retried on a later look; other holders continue.
No free worker or an unrated earlier result leaves the step waiting; the first waiting time is retained.
Other bus refusals prevent another attempt until the plan text changes. A request missing from the bus remains
recorded as out, leaving its disposition to the holder.
A result of a step the harness gave out, whose check passed, is rated `used` by the harness when its commit is brought into the holder's branch or its answer is passed on as a report (note `rated by the harness: its check passed and its commit was brought in` or `… and its report was passed on`), unless the holder rated it first. An agent rates the results of its own `delegate` requests with `delegation_feedback`; its next `delegate` waits until it does.

At the waiting deadline, or when the request fails after its last worker try, the harness returns the step
to its holder in the same look, with the reason and the request number for failed results. The holder does
the work itself. A returned step is never assigned automatically again for that task, including after a
daemon restart. A zero waiting deadline still returns requests whose worker tries failed.
A new return requires the step to remain `[ ]` in the current plan: completed, given-up, in-hand and
removed steps receive no new hand-back notice. A latest queued, starting, running, done or unclear request,
including an explicit holder delegation, suppresses the waiting deadline without being adopted as an
automatic assignment. Already-saved pending return notices still recover their original decision.

The task's protected `records/<task>/worker-steps.json` records waiting, accepted and returned assignments; `worker-step-refusals.json` retains the
plan text and permanent refusals. Before submitting a request, `worker-step-claims.json` records its step so
recovery can distinguish automatic submissions from explicit holder delegation. The claim is removed after
saving an accepted assignment or receiving a definite refusal; an uncertain bus result retains it for recovery.
A waiting record alone never adopts an explicit holder request. `worker-step-notices.json`
records which accepted requests have been announced to the holder. `worker-step-returns.json` saves each
return's time, cause, full reason and pending or sent notice status before changing the step record; a pending
notice recovers the original decision if saving was interrupted. These files are bounded UTF-8 JSON,
replaced atomically. Missing files mean empty records, so
existing tasks retain empty defaults; existing files are moved at the first upgraded daemon start. Recovery looks up accepted requests by plan step and delivers pending holder
notices before submitting another one, including after a restart between submission and saving the record.
These records belong to one plan scope: the item and, for a split, its part. When a run starts on a different scope
than the task's last run with a round (another item, another split part, or a return to an earlier scope), the harness
removes them, because each plan numbers its steps anew. A wake without rounds keeps the previous scope for this
comparison. If the worktree still holds the old plan, its text and steps are kept in `worker-step-refusals.json`,
so its steps are not given to a worker again until the holder rewrites the plan or the new item's steps replace it.
The previous scope's worker requests stay on the bus under the same step numbers, so the harness also keeps the task's
highest request number in `worker-step-floor.json`: requests at or below it are not counted for the new plan, and a
finished request for step 1.1 of an earlier part or item no longer keeps the new plan's step 1.1 from the workers.
A fix pass, a wake or a resume for the same part keeps the floor and records.
Return notices are marked sent after the bus accepts them. An interruption between bus acceptance and
saving the notice status can repeat the notice; the step remains returned and is never assigned again.

At each run start and ledger update, the daemon writes an advisory copy of `worker-steps.json` into
`tasks/<task>/`. The run-side commit guard reads that copy; the daemon never reads it back.
While an open step is out with a worker, the holder's commit guard refuses staged paths equal to its `Files:`
entries. Steps marked done (`[x]`) or given up (`[-]`) do not protect files or trigger a bus query.
An amend checks the complete replacement commit, including changes already in `HEAD`.
For a matching path, the hook reads that task's requests with `agentbus helper-dump`. Only a queued,
starting or running request for the same step protects its files; a retry can have a different request number.
The refusal names the step, current request (for example `H42`) and path; wait for its result or for the step
to return before changing that file. A done, unclear, failed or absent request releases the files even if the record still says
`Out`. Waiting and returned steps do not reserve files. The daemon can still bring the worker's commit onto
the holder's branch; after its request finishes, the holder can commit corrections on those files.
A missing, damaged or unreadable `worker-steps.json` skips worker-file protection. A worker check that cannot
read the bus, plan or index, or cannot load its refusal prompt, warns and skips only worker-file protection;
other checks, including frozen tests, foreign merges and `Step:` trailers, still apply. Plan and prompt errors
name the failing file. No bus query is made without a staged path matching an open `Out` step.
The hook appends refusals as JSON lines in the run's `commit-refused-worker-step.jsonl`; after the run ends,
the daemon logs `commit_refused_worker_step` at warn level with `task`, `run`, `step`, `request` (for example
`H42`) and `path`.
Unreadable or malformed refusal notes produce `git_call_failed` warnings.

Automatic assignment logs `worker_step_given` when a worker takes a step, `worker_step_waiting` when the step
must wait, and `worker_step_handed_back` when the holder must finish it. Together with `commit_refused_worker_step`,
these events can be inspected with `agent log`; their levels and fields are listed in [the log reference](docs/log.md).

History migration 59 admits `commit_refused_worker_step`, preserving earlier rows, round links, search entries
and cursors. Migration 58 admitted `worker_step_handed_back`.
Older daemons refuse this newer history schema; restore a pre-upgrade history backup before downgrading.

**The requests are seen.** `agent status <task>` (and `--task`) shows the requests for workers of each task under its
plan, as the bus has them (`agentbus helper-dump --task <task>`, JSON):

```text
    request H3  step 1.2  worker glm-1  done
    request H4  no step  no worker yet  queued
```

When the bus cannot be read, a line says why (`requests unknown (…)`); a home without `agents.toml` shows none. The
description of a pull request gets the harness's section `## Steps done by a worker`, with each request of the team's
tasks that is done and names a step: `- step 1.2 of claude-1's plan — done by glm-1 (H3)`. A request that came back to its
requester (`failed`) and names a step gets a row of the section `## Steps returned to their requesters`, after the first
one: `- step 1.3 of claude-1's plan — returned to claude-1 (H5): Result: the file is not written.`; the reason is the first
line of the request's summary, cut to 120 characters, or `no reason given`. A lead cannot write either section itself.

### An agent in two teams

An agent may be a member of several open teams at once, with a task, a worktree and a
session in each. A direct message (`send_message` to a name) sent from a session in a team is for the agent's session
in that team only: it wakes only that task, and only that session reads it. Each session of an agent has its own read
cursor, so reading in one team does not mark the other team's messages as read. A message to a name that is not a
member of the sender's team is refused, and the refusal lists the members. The exceptions are the human, `agentbus`, a
running or configured agent, and the worker of one of the sender's open requests, as long as that name is in no open
team. A session outside any team (a solo task among them), and `agentbus send`, write to an agent in one open team in
that team; to an agent in several open teams they must name the task (`send_message` with the task ID in `to`,
`agentbus send --task <task>` or `--team <id>`), otherwise the message is refused with the tasks to choose from — also
when the agent runs or is configured. `agentbus send --for-task <task>` writes to the session of that task alone, a
solo task too; `agent say <task>` uses it. The history of `read_messages` and `read_message` by number do not show a
session the messages of the agent's other teams or tasks. A `read_messages` history that shows every unread message of
the session marks them read, like `read_messages` without it, so the daemon does not wake the agent again for a
message it was shown; when an unread message is older than the window, nothing is marked read. Messages to `team` and
to `all` are delivered as before.
Messages written before 0.30.0 name no team or task and are read as before. A reservation belongs to the agent's task
that took it: the agent's run in another team cannot release it, and it is freed when the run that holds it ends.

### `agentbus team-replace`

`agentbus team-replace [--dir D] --team ID --from OLD --to NEW` replaces one team member with another in
one atomic operation: the membership moves from `--from` to `--to`, every board item `--from` claimed becomes
`--to`'s, and the unread messages of `--from`'s team session move to `--to`. Messages already read keep their original recipient.
The team reads a `member_replaced` event naming `from` and `to`; the command prints `REPLACED from to` on
stdout. Missing or finished teams and missing members exit with status 3, an existing replacement member
with status 6, and identical or empty agent names with status 2. The `member_replaced` log record has `team`, `from` and `to` fields.
A failed replacement restores membership, unread messages and receipt offsets together. Interrupted replacements
are rolled back under the bus lock before the next state load; internal `replacement-undo` backups do not change
the state or message formats. The replacement lead can read the notice, and the moved member keeps its state.

### `agentbus team-trade`

`agentbus team-trade [--dir D] --team ID --a NAME --b NAME` exchanges two existing members' task,
branch and worktree in one transaction. Member names, states, tiers, providers, board-seen revisions,
message cursors, messages, the lead and the board stay with their original names. A message waking a
sleeping member therefore wakes that member's new task. The command prints `TRADED a b` on stdout.
Missing or finished teams and missing members exit with status 3; identical or empty agent names exit
with status 2. Storage failures exit with status 8. The `members_traded` info log names `team`, `a`, `b`,
`a_task` and `b_task`, with the tasks after the trade. Existing bus state and message formats are unchanged.

### `agentbus team-add`

`agentbus team-add [--dir D] --team ID --agent NAME --member JSON` adds an agent to an open team as a new member
with its own task. `--member` is one entry of the `members` map that `team-create` takes: `task`, `branch`,
`worktree`, `tier`, `state` and, optionally, `provider`. The `agent` field is set from `--agent`. The team reads a
`member_added` notice ("NAME joined the team as TASK (TIER): the harness gives it the next item that is ready."),
which wakes a sleeping member with unread messages. The new member reads from that notice on: the messages written
before its join are not its to read. The command prints `ADDED NAME` on stdout. A missing or finished team exits
with status 3, an agent or task that is already a member with status 6, a missing argument or a `--member` JSON
that does not decode with status 2. The `team-add` command does not change the state format: a team that has a
new member is an ordinary team for an older `agentbus`, which rejects only the `member_added` kind.

## Development and tests

[`AGENTS.md`](AGENTS.md) holds the rules for whoever changes this repository, human or agent.

```sh
make gate        # the gate of a change: the Rust workspace's fmt, clippy, tests and docs, with short output
make gate-full   # the gate plus the lints and the tests of agentbus (Go): for a change of agentbus/ or tools/
make tools       # installs the pinned linters (golangci-lint, staticcheck, shellcheck) into ~/.local/bin and cargo-nextest into ~/.cargo/bin
```

The tests need no network and no accounts: they run the daemon against a temporary `AGENTS_HOME` with fake CLIs and a
fake GitHub (`crates/*/tests/`), and build `agentbus` from its source. The gate builds `agentbus` once, runs the tests of
the whole workspace in one pool with [cargo-nextest](https://nexte.st) (one process per test; `make tools` installs
it, `.config/nextest.toml` configures it: a test still running after eight minutes is stopped and fails the gate) and runs the doctests with `cargo test --doc`; the tests that need a bus use
the one named in `AGENTBUS_UNDER_TEST` and build their own when it is not set. A single crate's tests (`make test-one`)
still use `cargo test`. The gate fails fast: its first step, `rust-static` (fmt, clippy, the compile of every crate's
tests, the docs), takes no test lock, and when it fails the gate stops there with `skip  rust-tests`, so a formatting,
clippy or compile mistake is reported in minutes instead of after the tests. Only the second step, `rust-tests` (the
tests and the doctests), holds the lock. One test run at a time on the machine
(`tools/test-lock.sh`); `GATE_WAIT=1 make gate` waits in line; a gate the busy lock refused exits with 75 and checked
nothing. In the worktree of a task, run the gate as
`agent gate`, which records its result.

## License

MIT — see [LICENSE](LICENSE).

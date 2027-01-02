# Configuration of the Rust `agent`

The Rust `agent` (see [`architecture.md`](architecture.md)) reads the configuration files of its home directory,
`AGENTS_HOME`:

| File | Holds | Rules |
|---|---|---|
| `agents.toml` | which agents, investigators and supervisors exist, how they are run, limits, identity, notifications, the dashboard, the repositories | no secrets; [`config/agents.example.toml`](../config/agents.example.toml) is the template to copy |
| `rules/<repo>.toml` | optional project keys laid over `[repos.<repo>]` and the project sections of `agents.toml` | one file per configured repository; see [Project rules](#project-rules) |
| `rules/<repo>/` | optional rules texts named by `[repo.prompts]` in `rules/<repo>.toml` | bare file names; used verbatim and copied to `run-config/rules/<repo>/` |
| `secrets.toml` | the GitHub token and the environment variables of the processes the harness starts | mode `0600`, never logged, never shown in an error |

At its start the daemon copies the exact text of `agents.toml` it loaded to `run-config/agents.toml`, every rules file
to `run-config/rules/<repo>.toml` and the rules texts named in `[repo.prompts]` to `run-config/rules/<repo>/<name>`;
the commit guard and the other in-run checks read those copies, so an editor's save of `agents.toml` or of a rules
file cannot take it away. Do not edit them — edit the files in `AGENTS_HOME` and restart the daemon.

This page is the reference for these configuration files, and lists the decisions in them that are expensive to change
once installations exist (the last section). It describes [`agent-core`](../crates/agent-core/src/config.rs), which
parses and validates the text; `agent_runtime::settings` reads the files from the home (at most 1 MiB each and 64 KiB
for `secrets.toml`). `agent daemon` reads them once, at its start: a change takes effect when the daemon is restarted.
A home without `agents.toml` is refused with the file named; one without `secrets.toml` has no secrets; one without
`rules/` has no rules files.

The old `agents.conf` (a Bash file) is not read, converted or kept compatible. The last section maps its settings.

## How the files are read

- **Strict.** A key that is not in this page is an error, in every table (`deny_unknown_fields`): a typo does not
  silently fall back to a default.
- **Typed.** Every value is parsed into its own type when the file is read; a value its type refuses is an error at
  its line and column. Names are lowercase letters, digits and `-`; logins are kept in lowercase; durations are whole
  minutes, never `0`; a path starts at the root.
- **Nothing is expanded.** No `~`, no `$HOME`, no environment variables, no includes. Paths are absolute. Arguments
  are arrays — every element is one argument, nothing is split on spaces, no shell is involved.
- **Defaults.** Every table except `[agents.*]`, `[investigators.*]`, `[tiers]` and `[repos.*]` is optional, and so
  is every key in it. An empty file is a valid configuration with no agents.
- **Bounded.** `agents.toml` and each rules file may have 1 MiB, `secrets.toml` 64 KiB; a secret 8192 bytes.
- **Errors.** `Config::from_toml_str` returns a `ConfigError`: `TooLarge`, `Parse` (TOML or format errors, with line
  and column), and the four list errors below. `Secrets::parse` returns a `SecretsError`: `Mode`, `TooLarge`, `Parse`.

## Project rules

A repository may have a rules file, `AGENTS_HOME/rules/<repo>.toml`, where `<repo>` is a `[repos.<repo>]` table of
`agents.toml`; it is optional, a home without `rules/` behaves as before, and it holds only the project keys of
[`rules-keys.md`](rules-keys.md) (`[repo]`, `[repo.checks]`, `[repo.release]`, `[repo.stages]` and `[repo.prompts]` for
`[repos.<repo>]`), and the shared devices of `[resources.NAME]`, which only a rules file may set. `Config::for_repos` validates both files strictly, refuses unknown, machine-wide, twice-set or
invalid keys naming `rules/<repo>.toml` and the key, and returns global and per-repository effective configs. The
daemon reads the rules files at its start with `agents.toml`; a change takes effect when the daemon is restarted. It
copies them to `run-config/rules/<repo>.toml` for the in-run commands (`load_config` reads those copies first and
falls back to `rules/` when they are absent, as from an older daemon). A non-`.toml` entry in `rules/` is ignored and
logged, and a directory such as `rules/<repo>/` is skipped; a rules file that is not UTF-8 or over the size limit is
refused like `agents.toml`.

In the tables of this page, a key whose meaning names `rules/<repo>.toml` is a project key. A key of a project
section (`[limits]`, `[review]`, …) may be set in `agents.toml` and in the repository's rules file, where the rules
file overrides the same key of `agents.toml`. A key of `[repo]` (`[repo.checks]`, `[repo.release]` and
`[repo.prompts]`) must be set in one file or the other, not both: a `[repo]` key that `[repos.<repo>]` (or its
`checks`, `release` or `prompts` table) also sets is refused as "set in two places". `[repo.stages]` is set only in
the rules file; a `stages` table under `[repos.<repo>]` in `agents.toml` is refused ("the checks of the stages are set
only in rules/<repo>.toml"). A key without that note may be set in `agents.toml` only.

A repository may also name its developer and reviewer rules texts in `[repo.prompts]` (or
`[repos.<repo>.prompts]` in `agents.toml`, not both): `developer_rules` and `reviewer_rules` are bare file names of
text files under `rules/<repo>/`, with letters, digits, `.`, `_` and `-`, not `.` or `..`. The developer rules text is
given verbatim to the repository's developer roles — solo, coordinator, member and worker, and also investigators and
the security checker — and the reviewer rules text verbatim to its reviewers; absent keys keep the built-in catalog
texts (`agent/rust-developer.md`, `worker-agent/rust-developer.md`, `investigator/rust-developer.md` or
`investigator/code-review.md` by role and tier). The named texts are passed through as they are, never rendered as
templates, so `{{...}}` stays literal. The daemon reads them at its start, copies them to
`run-config/rules/<repo>/<name>` together with the rules file, and removes stale copies; a named file that is missing,
not UTF-8 or over the size limit refuses the daemon start, naming the repository, key and file.

A repository's rules file may also list checks for six stages of a task and its pull request in `[repo.stages]`:

```toml
[repo.stages]
retry_minutes = 10
task_checks = true
before_task_starts = [{ name = "board", run = ["sh", "tools/board-free.sh"], wait = true }]
before_pr_published = [{ name = "spell", run = ["sh", "tools/spell.sh"], timeout_minutes = 5 }]
after_pr_published = [{ name = "links", run = ["sh", "tools/links.sh"] }]
before_pr_merged = [{ name = "build-pdf", run = ["make", "pdf"], timeout_minutes = 20 }]
after_pr_merged = [
  { name = "publish-check", run = ["sh", "tools/after-merge.sh"] },
  { name = "changelog-reads", kind = "agent", checklist = "changelog-checklist.md" },
]
before_task_closes = [{ name = "site", run = ["sh", "tools/site-up.sh"], on_fail = "follow_up_task", follow_up = "fix-site.md" }]
```

The six stage keys are `before_task_starts` (before a task starts), `before_pr_published` (inside every gate, after
`[repo] gate` passed), `after_pr_published` (right after a pull request is opened or a fix pass is pushed),
`before_pr_merged` (right before the GitHub merge), `after_pr_merged` (right after the merge) and `before_task_closes`
(before a task closes). Each is a list of at most 10 checks; each check is a table with `name` (1 to 40 characters of
`a-z`, `0-9` and `-`, starting with a letter or digit, unique within its stage), `kind` (`"command"`, the default, or
`"agent"`), `run` (a command line like `[repo] gate`, judged by its exit code; 0 passes; required in a `"command"`
check, refused in an `"agent"` one), `timeout_minutes` (1 to 240, default 10), `wait` (only in `before_task_starts`,
default `false`), `on_fail` (only in `before_task_closes`, default `ask_human`, and `after_pr_merged`, default
`notify`: `notify`, `ask_human` or `follow_up_task`), `follow_up` (required with `on_fail = "follow_up_task"`, refused
otherwise: a bare file name under `rules/<repo>/`, which must exist and be UTF-8 when the daemon starts) and
`checklist` (required with `kind = "agent"`, refused otherwise: a bare file name under `rules/<repo>/`, which must
exist, be UTF-8 and stay within the size limit when the daemon starts; the daemon reads it and copies it to
`run-config`), `token` (only on command checks of `after_pr_merged` and `before_task_closes`, refused elsewhere and
on an `"agent"` check: the name of an entry in `[stage_tokens]` of `secrets.toml`; the check's process gets its value
as `AGENT_STAGE_TOKEN` in its environment, and every occurrence of the value in its output is replaced with `***`
before it is written to the stage log), and `needs` (1 to 4 unique `[resources.NAME]` names declared in the same rules
file; allowed on command checks of every stage except `before_pr_published`: the stage lane acquires the locks in name
order before the check, adds their device paths to the check's verification sandbox, bounds the run by the shorter of
`timeout_minutes` and the shortest `hold_minutes` starting when the check runs, records `timed_out` if waiting passes
`wait_minutes`, and records `failed` with exit code 1 and the reason in the stage log when a resource is unusable or
already held/waited by the same task). `observe_minutes` (1 to 1440, only on a command check of `after_pr_merged` or `before_task_closes`) runs the check every `every_minutes` (1 to 60, default 5) until it passes or its time is up; both are refused elsewhere, on an `"agent"` check, and `every_minutes` without `observe_minutes`. An `"agent"` check names a checklist a pool worker runs over the checkout of the commit instead of a
command; it is read and validated at the daemon's start, and a worker runs it at each stage the check belongs to (it is
allowed in `after_pr_published`, `before_pr_merged`, `after_pr_merged` and `before_task_closes`, refused in
`before_task_starts` and `before_pr_published`). `retry_minutes` is 1 to 1440 (default 10) and `task_checks`
is a boolean (default `true`). An unknown key of `[repo.stages]` or of a check, a key in the wrong stage, `follow_up`
without `on_fail = "follow_up_task"` or the reverse, `checklist` without `kind = "agent"` or missing from an
`"agent"` check, `run` in an `"agent"` check, `token` in another stage or on an `"agent"` check, a `kind` other than
`"command"` and `"agent"`, and `retry_minutes` outside 1 to 1440 are refused naming `rules/<repo>.toml`, the stage
and the key. A check naming a token absent from `[stage_tokens]` stops the daemon start, naming `rules/<repo>.toml`,
the stage and the check. A stage left out has no checks. The
daemon reads these keys and checks the `follow_up` and `checklist` files at its start, and acts on
`before_task_starts`: `agent run` runs those checks on the tip of the local
base branch before creating anything, and a failed or timed-out check refuses the run with its name, outcome, commit
and last lines of output. A check with `wait = true` holds the team instead: its tasks stay queued, one notification
names the check, and the failed checks run again every `retry_minutes` on origin's base tip until they pass. It does not
act on `on_fail`, `follow_up` or `task_checks` yet; they take effect when their items merge. It also acts on
`before_task_closes`: a team with closing checks accepts when every item is merged and no round is open; its checks run
for the lead task on origin's base tip from the repository checkout. A pass records `accepted` (`by = "checks"`) and
closes; a failure stays open, is told once per check and base commit, and polls after `retry_minutes` (unchanged base
stays `failed` without rerun, moved base reruns all checks); a restart re-queues `checking`, unqueueable checks stay
retryable. The `before_pr_published` checks run inside every gate after `[repo] gate` passes, in the same verification
checkout, each with its own `timeout_minutes`; the first failed or timed-out check fails the gate and is named in its
summary, and a gate asked again with other checks is not reused. The `after_pr_merged` checks run right after the
harness merges a pull request, on the merge commit, in one verification checkout of their own, with the gate's
sandbox; each check's output is in `tasks/<lead>/stage-<n>.log` and each finished check is recorded in
`records/<lead>/stages.json`; every finished check is logged as `stage_check_finished`, a daemon restart re-queues the checks of a merge in the last 24 hours that lack a record (taking the merge commit from the team's recorded merge receipt before the history and a two-parent base merge commit, so a squash merge needs no GitHub lookup), and a failed or timed-out check is told to the human once while the merge stays as it
is. The `after_pr_published` checks run on each pushed tip, the merge waits for them at the approved tip, and a failed
check sends the round to a fix pass with its log lines as the finding. At the fix-pass limit a failed check holds the merge
and the human is asked a stage question in the lead's questions file (`a` allows the merge; any other answer refuses it, renewing the fix-pass limit once and sending the items back with the checks' output). Until it is answered, the merge waits, and the daemon logs `checks_decided` with `outcome = "stage_limit_held"` once for each task, stage and tip. The `before_pr_merged` checks run on the commit about to be merged — the gated head of a per-item team (the base merged into the branch, which is pushed and merged only once the checks passed on it) or the approved head of an integration team — and the merge waits until every check has a record at that commit. A failed or timed-out check stops the merge and sends the round back to a fix pass with the checks' output as the finding; at the fix-pass limit the stage question above is asked, and until it is answered the merge waits.

A rules file may declare shared devices in `[resources.NAME]` (`NAME` is 1 to 40 of `a-z`, `0-9`, `-`; refused in
`agents.toml`): `devices` (required, 1 to 8 absolute paths, no `..`), `hold_minutes` (1 to 240, default 30: the longest
one holder keeps the device) and `wait_minutes` (1 to 1440, default 60: the longest a caller waits in line). Rules files
that declare a name with other `devices` stop the start; the longest limits of the name apply. At its start the daemon
checks every device path and logs a path it cannot read as `resource_device_missing`; the daemon starts anyway. The `agent resource run` command that uses `[resources.NAME]` comes with a later version.

The daemon's global configuration has each `[repo]` laid over `[repos.<repo>]`, and the effective configuration of a
repository also has its project sections; `Settings::config_for` returns the effective configuration of one repository.
Today the `[repo]` keys take effect through the global configuration, the `[repo] build_dirs` key takes effect in the
worktree cleanup of that repository's tasks (when a round closes and on low disk), `[plan] check_refuse` takes effect in
`_delegation-check` for a plan in that repository's worktree, the `[review]`, `[merge]`, `[publish]`, `[findings]` and
project keys of `[security]` (`check`, `paths` and `document`) take effect in daemon decisions for that repository's
teams, and the `[limits]` project keys, `[restart] session` and `[session] max_context` take effect for the
repository's teams, tasks and runs (rounds, lead shifts, idle teams and runs, wake-ups, shares, turn limits, restarts,
session bounds, `max_turns`, and the dashboard and `agent status` lead-shift display). The project keys of `[plan]`,
`[split]`, `[workers]` (everything but `judge_last` and `poor_percent`), `[replacement]` (everything but `agents`,
`limit_retries` and `limit_wait_minutes`), `[commit_reminder]`, `[serena]` and `[investigations]` are read for the
repository a decision is made for — see [`rules-keys.md`](rules-keys.md) for which sites and which keys. Security
checker selection (`[security] agents`) and confinement (`[security] level` and `reader_programs`) stay machine-wide.
A repository without a rules file keeps the global defaults in `agents.toml`. `agent debug` copies `agents.toml` and
every `rules/*.toml` file raw into its bundle; the bundle's summary still parses `agents.toml` alone and ignores rules files. A sandboxed run in `writes` or `full` mode
cannot create, change or remove files under `rules/` or `run-config/rules/`, even when `[sandbox] extra_writable` names
them; in `full` mode
it can read the copies under `run-config/rules/` but not `rules/`.

## `agents.toml`

Top-level key and tables:

| Key or table | Type | Default | Meaning |
|---|---|---|---|
| `language` | `English`, `Polish`, ... (letters, digits, `-`; up to 32 bytes) | `English` | language of what only the human reads: questions and notifications. Commits, pull requests, reviews and code are always English |
| `[agents.NAME]` | table | none | one normal agent or worker |
| `[investigators.NAME]` | table | none | one investigator |
| `[supervisors.NAME]` | table | none | one supervisor ([supervisors](#supervisorsname)) |
| `[accounts.NAME]` | table | none | one subscription or key an agent can run with ([accounts](#accountsname)) |
| `[tiers]` | table | empty | which agents are normal and which are workers |
| `[workers]` | table | `tries = 2`, `seconds = 0`, `wait_seconds = 600` | what the harness does with the result of a worker that served a request |
| `[build]` | table | `incremental = false` | Cargo cache policy for managed agent CLIs and gates |
| `[binaries]` | table | see below | programs and the agents' `PATH` |
| `[watchdog]` | table | see below | when a silent run is hung |
| `[limits]` | table | see below | pauses for quotas and rate limits |
| `[review]` | table | `fix_passes = 5`, `check_passes = 2`, `replace_after_minutes = 15` | the review loop, the checks before it and the reviewers that cannot work |
| `[security]` | table | `level = "normal"`, `reader_programs` = [listed programs](#security), `check = "off"`, `agents = []`, `document = "security/security-threats.md"` | machine-wide confinement settings and optional security review policy for approved pull requests; see [security](#security) |
| `[split]` | table | `part_limit = 1500`, `corrections = 2`, `unit = "lines"` | automatic coordinator proposal policy |
| `[plan]` | table | `roles = ["solo", "member", "coordinator"]`, `bounces = 3` | whose runs keep a plan of their task, and how often one goes back for it |
| `[replacement]` | table | `new_sessions = 1`, `replacements = 1`, `mode = "auto"`, `agents = []` | how a task whose runs went bad is kept going: in a new session, then by another agent, by the team's lead, or by the human |
| `[git]` | table | see below | the identity of the agents' commits |
| `[github]` | table | none trusted, public API | whose words on GitHub are instructions, and where the API is |
| `[notifications]` | table | files only | how the human is told |
| `[questions]` | table | nothing opened, `$VISUAL`/`$EDITOR` | how the questions of the agents reach you |
| `[history]` | table | `enabled = true`, `max_text_bytes = 1048576`, `keep_days = 0` | the history database (`history.db`) |
| `[log]` | table | `level = "info"`, `keep_days = 0` | the daemon's own log (`stderr` and `history.db`) |
| `[snapshot]` | table | `warn_mb = 200` | the snapshots of worktrees |
| `[restart]` | table | `session = "new"` | the session a run that a restart of the daemon cut goes on in |
| `[session]` | table | `max_context = 150000` | the bound in tokens of a session's context, for an agent without its own `max_context`; `0` switches it off; a session whose last run reached more tokens (the size of its run's outcome file, else the history) is not resumed, its next run starts a new one; `max_context` may also be set per repository in `rules/<repo>.toml` |
| `agents.NAME.max_context` | optional tokens | the `[session]` bound | this agent's own bound on its session (and of `[investigators.NAME]`); above it the next run starts a new session; `0` switches it off |
| `[findings] keep_days` | integer | `30` | retention in days, inclusive range `0–365`; `0` disables selection; may also be set per repository in `rules/<repo>.toml` |
| `[findings] max_shown` | integer | `8` | maximum findings in one run message, inclusive range `1–20`; may also be set per repository in `rules/<repo>.toml` |
| `[findings] max_chars` | integer | `3000` | maximum sum of characters in their texts in one message, inclusive range `500–10000`; whole findings are removed from the end to fit; may also be set per repository in `rules/<repo>.toml` |
| `[commit_reminder]` | table | `lines = 300`, `minutes = 30`, `cut_after = 20`, `context_percent = 80` | when a run that holds uncommitted work is reminded to commit it: it must hold at least `lines` uncommitted lines (added plus removed) and have made no commit for `minutes` minutes (counted from the later of its last commit and its start); a key at `0` turns the reminder off. `cut_after` (minutes, default `20`) is how long after the reminder a run that has not committed goes on: then the daemon stops it, never while a gate of `agent gate` or a test run started in its worktree holds the machine's test lock, and resumes the same session with the order to commit first; the cut counts as no retry, turn, rejection or replacement of the task, and `0` turns it off. `context_percent` (`0` to `100`; above `100` is refused) is the percent of its bound (`[session] max_context`, or the agent's own) at which a session is told once to commit and to write down where it is; `0` turns that reminder off, and so does a session with no bound or a CLI that tells no context (Codex). Every key of this table may also be set per repository in `rules/<repo>.toml` |
| `[merge]` | table | `conflict_passes = 3` | what happens when GitHub refuses an approved pull request for a conflict |
| `[publish]` | table | `tries = 3` | what happens when a branch cannot be published to GitHub |
| `[web]` | table | loopback, answering off | the dashboard and the logins that may answer |
| `[repos.NAME]` | table | none | per repository: base branch, gate, checks before a review and optional per-item release settings |

### `[agents.NAME]` and `[investigators.NAME]`

The name is 1 to 32 bytes of `a-z`, `0-9` and `-`, starting with a letter and not ending with `-`: it becomes part of
branch names, file names and unit names. The two tables have the same keys, but for `security_only`, which only an investigator has:

| Key | Type | Default | Meaning |
|---|---|---|---|
| `cli` | `claude`, `codex`, `gemini` (Antigravity, the `agy` command), `opencode` | required | the model CLI that runs the agent |
| `model` | text without whitespace, up to 200 bytes | the CLI's default model | for `opencode`, `provider/model`, such as `deepinfra/zai-org/GLM-5.3-Flash` |
| `args` | array of texts (at most 64, each up to 4096 bytes, no NUL) | `[]` | extra arguments for the CLI, one array element each |
| `max_context` | tokens, a nonnegative integer | the `[session]` bound | this agent's own bound on its session; above it the next run starts a new session; `0` switches it off (see `[session]`) |
| `context` | tokens, a positive integer | none | the model's context window. For an `opencode` agent whose model is `openrouter/…` or `deepinfra/…` the generated opencode configuration gives it to the model as `limit: {context, output}` (opencode's schema requires `output` next to `context`: it is the agent's `output` where set; without it the harness writes `0`, which is no limit of the model's — opencode replaces what its model catalogue knows of the model's output with it and requests 32000 tokens, so set `output` for a model whose catalogue output matters), so that opencode compacts the session at that window instead of the run failing when the provider refuses it. For a `codex` agent the run gets `-c model_context_window=N`. A window below the agent's bound is allowed: that is what makes the CLI compact first. Without the key nothing is given, as before. Claude Code and Antigravity are left as they were by this key, and so is an opencode model of another provider, which is not registered: for them the key changes nothing. `0` is refused (`ConfigError::AgentContextZero`, naming the agent and the key); no `agents.toml` written before the key has it |
| `output` | tokens, a positive integer, at most `context` | none | the most tokens the model writes in one answer; only the `opencode` configuration reads it, next to `context` as `limit.output`, so that opencode keeps the model's real output limit instead of the fallback described under `context`. Without `context` it takes effect nowhere. `0` and a value above `context` are refused at load (`ConfigError::AgentOutputZero`, `ConfigError::AgentOutputAboveContext`), naming the agent and the keys. Other CLIs ignore it; no `agents.toml` written before the key has it |
| `capabilities` | array of strings (no whitespace) | `[]` | declared capabilities matched against worker request `requires`, in `<namespace>:<value>` form (e.g. `["build:rust", "os:linux"]`); namespaces are `os`, `arch`, `build`, `test`, `hw`, `net`, and values contain lowercase ASCII letters, digits, `.`, `_`, or `-` |
| `account` | name of an `[accounts.NAME]` | none | the account the agent runs with (see [`[accounts.NAME]`](#accountsname)); without it the agent behaves as before. An account that no `[accounts.*]` table defines, and a name that does not start with `<owner>-`, are refused at load, naming the agent and the account |
| `sandbox` | `"off"`, `"writes"` or `"full"` | the value of `[sandbox] mode` | the sandbox of this agent's runs, winning over `[sandbox] mode` |
| `security_only` | `true` or `false` | `false` | **`[investigators.NAME]` only.** `true` makes the investigator a security checker and nothing else: it is never a reviewer, never answers an investigation, never works alone or in a team (`agent run` refuses it) and never takes a task over, and it does not count toward the investigators `[review] min_first_full_reviews` needs outside a team. It stays on `agent status` and in the account views. Refused at load when `[replacement] agents` names it (`ConfigError::ReplacementSecurityOnly`), and when `[security] agents` is not empty and does not name it (`ConfigError::SecurityOnlyUnused`) |

An agent runs one task at a time: add `claude-2` for more parallel work. The investigators review every pull request
and may coordinate a team. Every pull request gets `[review] min_first_full_reviews` reviews (default two) from investigators outside the team.
Configure that many outside each team.

### `[supervisors.NAME]`

A supervisor is a strong model that acts for the human outside the daemon: it watches the teams, answers their
questions and allows what the agents may not decide themselves. It takes no task-list items and leads no team. The
name is 1 to 40 bytes of `a-z`, `0-9` and `-`, starting with a letter; a supervisor name may not also be an agent or
investigator name. The table has all keys of an investigator and these of its own:

| Key | Type | Default | Meaning |
|---|---|---|---|
| `permissions` | array of permission names: `answer`, `stop`, `pause`, `unpause`, `resume`, `renew`, `say`, `remove`, `swap`, `add`, `accept`, `notify`, `run`, `revive` | `[]` | the daemon commands this supervisor may ask for, each permission naming one command (`answer` → `answer`, `run` → `run`, `notify` → `notify`, …); `status`, `show`, `subscribe` and `history` are always allowed, `gate`, `restart_check`, `drain_for_restart` and `worker_requests` never; an empty list makes it read only; a refused command is answered with the permission it lacks and logged as `request_refused`. `revive` is not a daemon command: it lets `agent supervise` restart a daemon that stays silent through `agent hostctl restart`; without it the supervisor only tells the human through `agent hostctl notify` |
| `checks` | `"none"` or `"test_changes"` | `"none"` | a permission to answer the `[checks:v1]` questions of the precheck, not their automatic routing: `"test_changes"` lets the supervisor answer such a question only when every issue is a `TestChanged`, `"none"` forbids checks answers |
| `stall_minutes` | integer, at least 1 | `30` | minutes a round may stay idle with an agent as its owner before the supervisor is woken about it; a round the harness works on is never a stall |
| `runs_per_hour` | integer, at least 1 | `6` | most model runs of this supervisor started in one hour; further wake-ups wait for the next hour and the human is notified once |
| `run_minutes` | integer, at least 1 | `20` | minutes one model run of this supervisor may last before it is stopped |
| `documents` | array of relative paths | `[]` | files of `AGENTS_HOME/supervision/documents/` listed in this supervisor's `wake.md` in addition to every `*.md` file there; each a relative path with no `.` or `..` segment |

The daemon reads and validates the table now: it requires `[control] require_token = true` and
`[sandbox] mode = "full"` for a `[supervisors.NAME]` table, with no agent, investigator or supervisor setting
`sandbox` to a weaker mode. Its `account` must be an `[accounts.NAME]` table; unlike an agent's name, a
supervisor's name need not start with the account's owner. A running supervisor is a roadmap item: a supervisor
will talk to the daemon only through a socket with a token of its own, in a full sandbox, with no host shell and
no owner token. See the [Roadmap](../Roadmap.md#supervisor-outside-the-daemon).

Supervisor declaration order is retained independently of the name-sorted lookup map, including with repository rules. Sequential room turns are not active yet.

### `[supervision]`

Global room limits shared by every supervisor; an absent table uses these defaults. The settings and room state/history
foundation are available; turn handling and room posting are wired in later items.

| Key | Type and bounds | Default | Meaning |
|---|---|---|---|
| `turn_minutes` | integer, 1–60 | `10` | timeout from the start of the run carrying a supervisor's part of a turn |
| `posts_per_hour` | integer, 1–60 | `6` | posts outside a supervisor's part, per hour; they wake no one |
| `room_keep` | integer, 20–2000 | `200` | newest room entries kept in state; history has its own retention |
| `agreement` | `"lead"`, `"consensus_or_human"`, `"majority"` | `"lead"` | how several supervisors agree before a change runs |
| `objection_minutes` | integer, 1–240 | `15` | minutes the other supervisors have to vote on a proposal |
| `lead_hours` | integer, 1–168 | `24` | hours before the lead role passes to the next supervisor in table order, counted from the daemon's start so a restart makes the first supervisor the lead again; used only with `agreement = "lead"`, under which the current lead also answers first in a room turn |

### `[accounts.NAME]`

An account is one subscription or key of a provider. `[accounts.NAME]` of `agents.toml` describes it, `[account_env.NAME]`
of `secrets.toml` holds its secret variables, and an agent or an investigator names it with `account = "NAME"`. A file
without accounts loads and behaves as before. A run of an agent with an account gets the account's variables in its environment; the quota of an account is not
shared between its agents yet.

A sandboxed agent (`[sandbox]` mode other than `off`) never writes its CLI's default directory. Its account must set the
variable of its CLI in `[accounts.NAME.env]` of `agents.toml`: `CLAUDE_CONFIG_DIR` for `claude`, `CODEX_HOME`
for `codex`, and `XDG_CONFIG_HOME`, `XDG_DATA_HOME` and `XDG_STATE_HOME` for `opencode`. Without
it the agent's task does not start and names the variable. Log in once in the new directory.

`agy` (`cli = "gemini"`) is the exception: no variable moves its state, it always keeps its login, installation ID and
sessions in `~/.gemini`. A sandboxed `agy` agent may write `~/.gemini` (no other CLI may), it needs no variable, and all
`agy` accounts of a host share that directory and its login. `GEMINI_CLI_HOME` is not needed; an account that still sets it
loads as before and the sandbox ignores it.

```toml
[accounts.comp-claude]
owner = "comp"

[accounts.comp-claude.env]
CLAUDE_CONFIG_DIR = "/home/you/.claude-comp"

[investigators.comp-inv-opus]
cli = "claude"
model = "opus"
account = "comp-claude"
```

| Key | Type | Default | Meaning |
|---|---|---|---|
| `owner` | lowercase letters and digits, starting with a letter, up to 32 bytes | required | whose account it is, such as `mateusz` or `comp`. An empty or missing owner, `Comp X` and `comp-x` are refused, naming the account |
| `env` | table of variable names to texts | empty | variables of the environment that are not secret, such as `CLAUDE_CONFIG_DIR` or `CODEX_HOME`; a value is 1 to 4096 bytes without control characters |
| `max_runs` | whole number above 0 | no limit | the most runs the agents of the account have going at once, over all teams. `0` is refused, naming the account; leave the key out for no limit |
| `hold_at` | number from 0 to 1 | no hold | from this share of a rate-limit window (`0.9` is 90%) no new run of the account starts until that window resets. A value outside 0 to 1 is refused, naming the account. Needs the readings the daemon keeps (Claude Code and Codex); an account with no reading is never held |

The account's name is 1 to 64 bytes of `a-z`, `0-9` and `-`, starting with a letter, not ending with `-`.

- **The name shows the owner.** An agent or an investigator with an account is named `<owner>-…`: with the account
  `comp-claude` of owner `comp` the name is `comp-inv-opus`; `inv-opus`, `mateusz-inv-opus` and `compx-inv-opus` are
  refused, each error naming the agent, the account and the owner. The account and the owner always come from the keys,
  never from the name; agents without an account may have any name, and existing agents are not renamed.
- **Every account is used.** An account that no agent or investigator names is refused, naming the account.
- **The environment of a run**, later wins: the daemon's, `[agent_env]` of `secrets.toml`, the account's `env`, the
  account's `[account_env.NAME]`. A variable is set in the `env` of an account or in its `[account_env.NAME]`, not in
  both: loading the home refuses the pair, naming the account and the variable and never a value. A
  `[account_env.NAME]` without an `[accounts.NAME]` is refused too.
- **`max_runs` makes a run wait, not fail.** The runs of every agent and investigator of the account are counted together,
  over all teams. A queued task whose account has its `max_runs` going stays queued and starts when one of those runs
  ends; `agent status` says `queued, waiting for account comp-claude (1/1 runs)` after it. Agents without an account and
  accounts without `max_runs` have no such limit; `[limits]` still holds for each agent.
- **`hold_at` holds an account before its limit is reached.** When the newest reading of a window of the account is at or
  above `hold_at`, no new run of its agents and investigators starts until that window resets: the runs going finish, the
  queued tasks wait in the queue and start by themselves at the reset, nothing fails, and the harness picks no agent of
  the account for a replacement, a review or a request. If both windows are at or above `hold_at`, the hold lasts until
  both have reset. The human gets one notification when a hold begins. The daemon records the hold in the state when it
  begins, so a later reading below `hold_at` does not end it before the reset, a restart of the daemon keeps it and does
  not tell it again, and a hold that a reading already above a newly added `hold_at` begins when the daemon starts is told
  once. Removing `hold_at` lets the account go. Other accounts, also of the same owner, are not held.
- An agent without an account gets the environment it always got.
- `agent status` writes the account in brackets after an agent that has one, and `agent debug` lists each account with
  its owner, its agents and the names — never the values — of its `env` and secret variables.
- The values of `[account_env.NAME]` are cut from `agent debug` bundles and from the history, like every secret.

[`accounts.md`](accounts.md) walks through attaching another Anthropic or OpenAI subscription step by step.

The harness knows no provider: it only sets variables. Each provider reads its login from a place you can point it
to; examples, each to be checked against the provider's terms before you use more than one subscription:

| CLI | Variable | Example |
|---|---|---|
| Claude Code | `CLAUDE_CONFIG_DIR` (a directory with its own login), or `CLAUDE_CODE_OAUTH_TOKEN` in `[account_env.NAME]` | `env = { CLAUDE_CONFIG_DIR = "/home/you/.claude-comp" }` |
| Codex | `CODEX_HOME` (a directory with its own `auth.json`) | `env = { CODEX_HOME = "/home/you/.codex-comp" }` |
| OpenCode | the provider's key in `[account_env.NAME]`, such as `OPENROUTER_API_KEY` | `[account_env.comp-opencode]` with the key |
| Antigravity | the variable its CLI reads for its login or key, if it has one: check its documentation | `[account_env.NAME]` with that variable |

### `[tiers]`

```toml
[tiers]
normal  = ["claude-1", "codex-1"]
workers = ["deepinfra-glm"]
```

`normal`: agents that take task-list items, solo or in a team, and may coordinate a team. `workers`: cheap models that
never coordinate and take no items; they serve `delegate` requests as an installation-wide pool. The workers are
chosen alternately across providers (turns taking in configured order of first appearance of each provider; within
a provider, the workers take turns in configured order), skipping busy providers without waiting. A worker whose last
request ended without a usable result is passed over while another worker that meets the request is free. The provider is the part of `model`
before the first `/` for `cli = "opencode"` with a slash, and the `cli` itself when `model` has no slash or for any
other CLI (`claude`, `codex`, `agy`). On daemon restart, the rotation resets to the first provider. An explicit-worker
`agent run` continues to be supported for manual worker runs, while team and solo delegation requests draw from the
installation pool. The order of `normal` is kept as written. Rules, each a typed `ConfigError`:

| Error | When |
|---|---|
| `UnknownName { list, name }` | a list names something that has no `[agents.NAME]` table (an investigator is not an agent) |
| `DuplicateName { list, name }` | a list names an agent twice |
| `NameInTwoLists { name, first, second }` | an agent is in both lists, or a name is both an agent and an investigator |
| `AgentInNoList { name }` | an `[agents.NAME]` table that neither list names |

They are checked in this order, and the first fault found is the one reported: `normal`, then `workers`, name by name
(an unknown or repeated name); then a name in both lists; then an agent in no list; then a name that is both an agent
and an investigator.

### `[build]`

`incremental` is an optional boolean, default `false`, including in configurations without `[build]`.
The daemon sets `CARGO_INCREMENTAL=0` for every agent CLI and gate to avoid large worktree caches;
`true` sets `CARGO_INCREMENTAL=1`. This setting wins over inherited or secret environment values and does
not affect builds started by hand. Copy [`agents.example.toml`](../config/agents.example.toml) for an example.

### `[binaries]`

| Key | Default | Meaning |
|---|---|---|
| `claude`, `codex`, `agy`, `opencode`, `agentbus` | the bare command names | a bare name is looked up on `agent_path`; an absolute path is used as it is. `./x` and `bin/x` are refused |
| `serena` | not used | Serena, the MCP server that finds code through language servers; without it the agents get none. With it, the first prompt of every run — a solo agent, a coordinator, a member, a reviewer and a worker, of a new session too and not of a resumed one — says to find a symbol with `find_symbol`, its callers with `find_referencing_symbols` and a file's declarations with `get_symbols_overview`, and to keep `grep` and `rg` for text |
| `agent_path` | `["/usr/local/bin", "/usr/bin", "/bin"]` | the directories of the `PATH` the agents run with, in order: add the toolchains they need (`cargo`, `go`, ...) |

### `[serena]`

| Key | Default | Meaning |
|---|---|---|
| `serena.remind_after` | `40` | a run that has Serena and made this many searches of code without it is told once in its session to find code with Serena; `0` turns the reminder off. A file without `[serena]` keeps the default, and a run without Serena is never reminded; may also be set per repository in `rules/<repo>.toml` |

**What counts as a search of code.** A step of the run counts when it searches or reads code without calling Serena:
the shell running `grep`, `rg`, `sed -n`, `cat`, `head`, `tail` or `find` over a file of code, or the CLI's own
`Grep`, `Glob` or `Read` (opencode's `grep`, `glob` or `read`) over one. A file of code is a file whose extension is one
Serena's language servers read — `rs`, `go`, `py`, `pyi`, `ts`, `tsx`, `js`, `jsx`, `mjs`, `cjs`, `java`, `c`, `h`,
`cc`, `cpp`, `cxx`, `hpp`, `hh`, `cs`, `rb`, `php`, `kt`, `kts`, `swift`, `sh`, `bash`, `zsh`, `sql`, `ex`, `exs`,
`erl`, `lua`, `pl` — and the shell, SQL, Elixir, Erlang and Lua that a repository of these agents holds too. A search
over a directory of code counts as well: `.`, or a path with one of `src`, `crates`, `lib`, `cmd`, `pkg`, `internal`,
`app`, `tests`, `test`, `tools`, `bin`, `agentbus` among its parts (`grep -rn x crates/`, `rg x src`), and so does the
CLI's `Grep` and `Glob`, by what they were given: a `Grep` with no path and no filter, only its pattern, searches the whole
repository and counts, whatever the pattern says (also `docs (path)`); one given a path counts when the path is a directory
or a file of code (`src`, `src/lib.rs`) and not when it is `docs` or `config`; one given a filter (`glob`, `include`,
`type`) is read as a search of the files the filter names, under its path: `src` with `*.md` or type `md` searches text and
does not count, `src` with `*.rs` or type `rust` counts, and `*.{rs,md}` or a text filter next to a code one counts too. A
`Glob` counts by its pattern under its path (`*.rs` under `src` is `src/*.rs`), a brace group of the pattern expanded to its alternatives (`*.{ts,tsx}` under `src` is `src/*.ts` and `src/*.tsx`). The harness does not know the root of the repository when it reads the stream, so a search over the absolute path of that root itself (`/home/u/repo`) is not counted: a path counts only through a directory of code in it (`/home/u/repo/src`); search `.` or give no path to have the whole repository counted. The history keeps the files of such a
search as its summary with the mark ` (path)` after them, which is how they are told from a pattern. The line of the
shell is read command by command, split at `|`, `||`, `&&`, `;` and `&`, with quotes, options and redirections taken off:
only a command's path operands count, never its pattern (`grep -rn test docs/` searches text), a search that writes into a
pipe counts what it searched (`rg x src | sort`) and one that reads a pipe names nothing (`git log | grep x`). `find` counts
only the files of code it is asked for by name (`-name '*.rs'`), because its directories only say where it looks; `sed`
counts only with `-n` and without `-i`; a `Glob` of `src/**/*.rs` counts by its pattern. A filter that limits a search to
text (`rg --glob '*.md'`, `rg -t md`, `grep --include=*.md`) makes it no search of code, unless another filter next to it
lets code through (`rg -g '*.md' -g '*.rs' fn src`); `rg --files src` takes no pattern, so `src` is the directory it lists. Running a script (`python3 x.py`,
`awk`) is no search. Markdown, TOML, YAML, JSON, a log or a diff is text: it never counts, and `grep` stays the tool for it.
A call of Serena, agentbus, a file edit, a message and an error never count.

**One reminder per session.** At `remind_after` the run engine logs `serena_reminded` and records it in the history, and
the daemon puts the text of the reminder on the bus for the run's agent in the same look at its runs, as `agent say`
does: the agent reads it at its next call of the bus while the run goes on, with no stop and no restart, and the run is
not given a second one. The text is the catalog's, names the count, asks in the imperative to find a symbol with
`find_symbol`, its callers with `find_referencing_symbols` and a file's declarations with `get_symbols_overview`, and to
keep `grep` for text. A reminder the bus refuses, or one that cannot be rendered or addressed, is tried again at the next turn of the daemon, five times at most, and then at the end of the run from the history; a reminder is claimed before the bus is asked, by the file `serena-reminder-told` in the run's directory, made atomically and taken away again when the bus refuses the reminder, so that it goes out at most once per session. A claim that cannot be made puts nothing on the bus, and a crash between the claim and the bus loses the reminder, never sends it twice.
A reminder the history holds for the last run of a task that is not done when the daemon starts, and that has no such
file, was recorded by a daemon that went down before it reached the bus: the new daemon puts it there once. A run that called Serena at least once is never reminded, and neither is a session that was
reminded once, also after a restart of the daemon: a resumed session reads its count and its reminder from the history. A
new session counts anew. The default of `40` leaves a short task alone and reaches a run that has settled on `grep` long before it makes hundreds of reads, as the run that made this reminder necessary did (678 reads and 126 greps, no call of Serena).
No tool is taken away and no command is refused. Each reminder is the log event `serena_reminded` and a record of the
history with the task, the run, the count and the CLI; `agent debug` tells, next to each run's tool count, whether it
was reminded and how many calls of Serena it made after.

### `[watchdog]` and `[limits]`

| Key | Default | Meaning |
|---|---|---|
| `watchdog.hang_minutes` | `30` | no activity for this long: the run is killed and resumed from its session |
| `watchdog.hang_strikes` | `3` | this many hangs in a row without progress: the task is marked hung |
| `watchdog.loop_failures` | `30` | this many failed ends of one same call in a row (same command, file edit or tool call), with no call ending well in between: the run is stopped and counted as a hang. `0` turns the check off |
| `watchdog.asleep_minutes` | `5` | every task of a team sleeps this long with an item unfinished: the lead is woken and told that nobody works; after two such wake-ups the human is told |
| `watchdog.nothing_wake_minutes` | `5` | a round that waits for nothing (no run going, nobody owes a step) stands this long: a sleeping member of the round is woken (else the lead); again every 10 minutes, at most 3 times, then the human is told once |
| `limits.max_turns` | `300` | positive per-run turn budget, passed as `--max-turns` to Claude Code; CLIs without a turn limit ignore it; may also be set per repository in `rules/<repo>.toml` |
| `limits.turn_limit_resumes` | `3` | maximum consecutive automatic resumes after a turn limit; `0` fails on the first exhaustion; may also be set per repository in `rules/<repo>.toml` |
| `limits.quota_pause_minutes` | `30` | the pause of an exhausted quota when the CLI gives no reset time; stays machine-wide (only in `agents.toml`) |
| `limits.rate_limit_pause_minutes` | `5` | the pause of a rate limit (HTTP 429); stays machine-wide (only in `agents.toml`) |
| `limits.idle_team_minutes` | `120` | minutes without a run or new branch commit before automatic team removal; `0` disables ordinary idle removal, but with `[disk] reclaim` on and free space below `disk.low_free_gb` a finished team without a hold is removed at once — set `[disk] reclaim = false` as well to retain teams indefinitely; may also be set per repository in `rules/<repo>.toml` |
| `limits.idle_team_restarts` | `1` | reserved replacement budget; unused in this removal-only release; may also be set per repository in `rules/<repo>.toml` |
| `limits.tail_lines` | `30` | how many of a run's last lines of error output are read to recognise a limit; stays machine-wide (only in `agents.toml`) |
| `limits.wake_ups_per_message` | `2` | runs a task is woken for one unread message; after that many that end without the message read, the task is not woken for it again, a `bus_down` warning names the task, the message and the count, and the message waits for the task's next run; `0` never wakes a task for a message; may also be set per repository in `rules/<repo>.toml` |
| `limits.share_answer_minutes` | `60` | minutes a member has to answer a share of its item: it is reminded once after one period and the share goes back to the holder of its item after two; a waiting share goes back after one period without a free member; `0` gives no deadline (shares are still given out, and never return for lack of an answer). See [Shares of an item](../README.long.md#shares-of-an-item); may also be set per repository in `rules/<repo>.toml` |
| `limits.runs_per_agent` | `1` | runs an agent may have going at once over all its teams and solo tasks, for normal agents and investigators; a task queued for an agent at its limit waits, queued, until the run that holds the agent ends (`agent status` says whom it waits for and where); `0` is no limit, as before this key; stays machine-wide (only in `agents.toml`) |
| `limits.runs_per_worker` | `1` | the same for the agents of `[tiers] workers`; `0` is no limit; stays machine-wide (only in `agents.toml`) |
| `limits.round_minutes` | `0` | minutes a solo agent, a member or a coordinator may work on an item without its pull request in review; then the daemon stops its run and hands the task over through `[replacement]` (another agent, the lead, or nobody: the task fails and you are notified). The exception is an overdue team member that its lead cannot use (a `per-item` team, or a team whose lead has a `[sandbox]` mode other than `off`) when no `[replacement]` agent is free: it gets one new session of its own on its own worktree, with the same agent, and a second overdue of the same round stops the task and asks you in its questions file whether it gets one more session on the same agent (answer `a`) or stays stopped (`b`). The clock starts at the latest of the round's opening, the hand-over to the agent that holds the task and the first run after a stopped run; time waiting for your answer is excluded, and so is the time while the task's own gate is queued or running and the time while the team's lead has a question open for the member's round; `0` turns it off; the example configuration gives `120`; may also be set per repository in `rules/<repo>.toml` |
| `limits.lead_shift_minutes` | `0` | worked minutes per coordinator or solo holder before the daemon rotates to the next free agent on its minute tick; `0` disables shifts, range `1`–`1440`, example `120`. Completed runs and the current run count, with the total reset when the holder changes. Requires the round to have a pull request; a round without one remains subject to `round_minutes`. A running gate may finish first, for at most 15 minutes. Team holders trade coordinator and member tasks; a solo task passes to a replacement agent. No agent of a paused or held account is picked. Shifts do not use the replacement allowance; if none is free the holder continues and the daemon retries; may also be set per repository in `rules/<repo>.toml` |
| `limits.idle_run_minutes` | `5` | minutes a member's or worker's first run may go on with no round of its own while its team has an open round; then the next team check stops it as outside a round, and it is woken when a round of its own opens; `0` gives no bound; may also be set per repository in `rules/<repo>.toml` |
| `limits.run_memory_max_mib` | `0` | the most memory, in MiB, of one agent's or supervisor's model run with everything it starts (`memory.max` of its cgroup; swap is off when set; over it the kernel kills the whole run); `0` = no limit; stays machine-wide (only in `agents.toml`) |
| `limits.run_cpu_percent` | `0` | the most CPU time of one run, in percent of one CPU (`cpu.max`; `400` = four CPUs); `0` = no limit; stays machine-wide (only in `agents.toml`) |
| `limits.run_tasks_max` | `0` | the most processes and threads of one run (`pids.max`); `0` = no limit; stays machine-wide (only in `agents.toml`) |

Every limit marked `rules/<repo>.toml` in the table above may also be set per repository; the other limits stay
machine-wide.

With any of the three set the daemon moves itself into `daemon/` of its own cgroup and starts each run in `runs/<task>-<run>/`; in Podman the daemon's unit needs `Unmask=/sys/fs/cgroup` and `PodmanArgs=--cgroupns=private`, on the host `Delegate=yes` in `agent-daemon.service`; when the cgroup tree cannot be used (read-only, a missing controller, the daemon sharing its cgroup with other processes for more than 2 seconds — a short-lived `podman exec` does not count) runs start without limits, the log and `agent debug` say why and you get a notification. The supervisor's `agent supervise` also gives each model run its own cgroup with these limits when set (or containment alone when all three are `0`), and kills all its descendants when the run ends, times out or is cancelled; its container unit has the same `Unmask` and `PodmanArgs`. If the cgroup base cannot be found or the tree cannot be set up, `agent supervise` refuses to start and names the cause and the container settings to fix it.

A waiting task is never failed and is not handed to another agent by this limit: it starts when its agent is free. Waits
of a task that is running, of a task that asks the human and of a review are not runs and do not count. A reviewer's run
counts as a run of its investigator. Existing installations get the limit of `1` when the key is absent: an agent that
ran two tasks at once before now runs them one after the other. Set `runs_per_agent = 0` to keep the old behaviour.

A turn-limit ending queues the task and resumes the same session with a short continuation prompt. With the default
`turn_limit_resumes = 3`, the fourth consecutive exhaustion is the end of the retries of that session: the task is started
in a new session when [`[replacement] new_sessions`](#replacement) allows it, and fails with one notification otherwise.
Every other run ending resets the count (resuming a failed task with `agent resume` continues in the same session without
resetting the count until a run ends in another way). The count is derived from saved runs and survives daemon restarts.
Provider quota exhaustion takes precedence over a turn limit and uses the quota pause instead.

Idle teams are checked at startup and once per minute. Activity comes from saved run starts and ends, and local
branch/worktree commits. The interval starts at the later of recorded activity and current daemon startup:
time while the daemon was stopped does not count, and old teams get a full interval after restart. Runs and active checks,
human pause/stop, provider quota/rate-limit reset waits and accepted delivery claims awaiting another team's
pull-request merge prevent removal. Tasks queued for an agent and rounds awaiting a free investigator also
prevent removal, including queued provider retries after a daemon restart. An unanswered human question does not. A removed team is **not restarted
in this release**; automatic replacement follows in a separate part.

Automatic removal uses the safeguards of `agent remove`: unmerged work is bundled before deletion, and the
notification names the reason, bundle and freed bytes. A refusal keeps the team and notifies once with its reason
and branches. While the team remains idle, removal is retried once a minute without repeating that notice.
Repairing the cause allows a later scan to remove the team without new task activity.
An enabled but unavailable history blocks automatic deletion; `[history] enabled = false` explicitly opts out
of the history requirement. Set `idle_team_minutes = 0` before upgrading to retain teams indefinitely, and also
set `[disk] reclaim = false` if free space may fall below `disk.low_free_gb`, because with `reclaim` on a finished
team without a hold is then removed at once despite the zero idle limit.

### `[review]`

| Key | Default | Meaning |
|---|---|---|
| `min_first_full_reviews` | `2` | reviews per pass; explicit values below two or above the configured investigator count are refused; team creation requires this many outside investigators; may also be set per repository in `rules/<repo>.toml` |
| `allow_second_opinion_on_blocker` | `true` | permission for one second opinion on an open BLOCKER; omission means true. Stored for the later daemon activation; requests are still refused in this release; may also be set per repository in `rules/<repo>.toml` |
| `fix_passes` | `5` | "changes requested" goes back to the team at most this many times; then the human is asked. `0` asks at once; may also be set per repository in `rules/<repo>.toml` |
| `check_passes` | `2` | the checks before a review ([`[repos.NAME.checks]`](#reposnamechecks)) send a round back to the team at most this many times; then the human is asked. `0` asks at once; may also be set per repository in `rules/<repo>.toml` |
| `replace_after_minutes` | `15` | a reviewer that is paused this long with its review still to come is replaced by another free investigator — counted from its last run that its provider did not refuse (a rate limit or a used-up quota), never before the review was asked; one whose task failed or was stopped is replaced at once. A reviewer its provider refused (a rate limit, an overload, a used-up quota) is not held to it: when `[replacement] limit_retries` are used up, or a quota's reset is further away than `limit_wait_minutes`, its review goes at once to a free investigator of another provider. With no investigator free the human is told; may also be set per repository in `rules/<repo>.toml` |

### `[security]`

Machine-wide confinement settings and an optional security review policy. `level = "normal"` (the default) keeps
existing run policies. `level = "strict"` requires every configured agent, including workers, and every investigator
to have an effective sandbox mode of `"full"`; configuration loading refuses `"off"` or `"writes"` and names the
agent. Each agent's or investigator's `sandbox` override takes precedence over `[sandbox] mode`. Set the global
mode to `"full"` to cover agents without overrides.

The level is validated when the configuration is read. Under `strict`, the headers of `agent status` and
`agent status --running` display `security: strict`; targeted team and task status omit installation headers.
Under `strict`, Codex split investigations use a reader filesystem profile and the `reader_programs`
execve/execveat allowlist alongside required CLI helpers and loaders. Allowed programs can load or interpret
readable code, including files the run writes. Coordinators, reviewers, conflict and question investigations,
and other CLIs keep their usual rules. Existing configurations without these keys continue to load, and
`normal` adds no status header.

The security review policy checks approved pull requests before merging. With `check = "always"` the daemon starts
an investigator check of each approved pull request and holds its merge until the check passes. `check = "paths"`
checks only the approved pull requests whose diff touches a path of `paths`. Omitting the section keeps checks off.

| Key | Values | Default | Meaning |
|---|---|---|---|
| `level` | `"normal"`, `"strict"` | `"normal"` | confinement level; strict requires effective full sandboxes as described above; stays machine-wide (only in `agents.toml`) |
| `reader_programs` | list of program names or absolute paths | `["sh", "cat", "head", "tail", "grep", "rg", "ls", "wc", "cut", "sort", "uniq", "nl", "tr", "diff", "find", "sed", "od", "date", "git"]` | programs allowed through execve/execveat for strict Codex split investigations, alongside required helpers and loaders; an empty list is accepted; readable code can still be loaded or interpreted; stays machine-wide (only in `agents.toml`) |
| `check` | `"off"`, `"always"`, `"paths"` | `"off"` | disable checks, check every approved pull request, or (`"paths"`) check only one whose diff matches `paths`; other values are refused; may also be set per repository in `rules/<repo>.toml` |
| `paths` | list of path patterns, as [`protected_paths`](#reposnamechecks) | sensitive paths in the example | paths that request a check with `check = "paths"`; an empty list matches nothing; may also be set per repository in `rules/<repo>.toml` |
| `agents` | list of distinct configured investigator names | `[]` | eligible security checkers; empty means any free investigator, `security_only` ones included. Unknown names, duplicates and normal agents or workers are refused, and so is a non-empty list that leaves out a `security_only` investigator; stays machine-wide (only in `agents.toml`) |
| `document` | nonempty path | `"security/security-threats.md"` | the threat document; relative paths start at `AGENTS_HOME`, absolute paths are accepted. Configuration parsing does not read or install the document; may also be set per repository in `rules/<repo>.toml` |

Default paths cover sandbox and container setup, cgroups, the control socket and tokens, GitHub and merge/review
code, settings and secret redaction, git and commit boundaries, the checks themselves, judging rules and tools,
the bus, prompts and build inputs. The complete default list is in the commented `[security]` section of
[`config/agents.example.toml`](../config/agents.example.toml). Module prefixes have a file glob (`sandbox*`) and a
directory glob (`sandbox*/`) so both the module file and its descendants match; a single `*` does not cross `/`.
Custom patterns use the same syntax and limits as repository checks.

### `[plan]`

A plan is the task's own record of what it is for and what is left, written by the agent at `.agent/plan.md` in its
worktree ([`docs/plan.md`](plan.md)). The daemon reads it at the end of every run and keeps every new version in the
history; a run of a role here that ends `STATUS: DONE` against its plan is sent back with the reason.

| Key | Default | Meaning |
|---|---|---|
| `roles` | `["solo", "member", "coordinator"]` | the roles whose runs are sent back for their plan. Only these three: a worker or a reviewer keeps no plan, and naming one is refused (`PlanRole`), as is a role named twice (`PlanRoleTwice`). A file without `[plan]` has these roles; may also be set per repository in `rules/<repo>.toml` |
| `bounces` | `3` | how many times in a row a task's runs go back for its plan before the human is asked once, in a questions file; a run whose plan is accepted at `DONE` starts the count again. `0` never sends a run back; its plan is still recorded; may also be set per repository in `rules/<repo>.toml` |
| `check_seconds` | `120` | timeout in seconds for executing a done step's command check; `0` disables command checks, keeping them declared; may also be set per repository in `rules/<repo>.toml` |
| `check_refuse` | `["agent gate", "make gate"]` | command prefixes refused as step checks so that recursive gate runs are never executed; refused steps remain declared; may also be set per repository in `rules/<repo>.toml` |

A task created before the daemon first ran with plans keeps none of this: its plan, if it writes one, is recorded, and
its runs are never sent back. Done steps are nevertheless judged for all roles and outcomes, even with
`bounces = 0`: existence checks and command checks run, while no-check and reviewer steps remain declared in the daemon. The daemon runs the command checks of done steps (`check_seconds` is their time limit); a step check that fails is recorded as a `mismatch` and sends a `STATUS: DONE` run of a role in `roles` back within `bounces` (or asks the human once after the limit), while a step check matching `check_refuse` stays `declared` and is told once in the task's next prompt.
Existing configurations need no changes.

### `[workers]`

What the harness does with the result of a worker — a model of `[tiers] workers` — that served a `delegate` request.
A request is given to one worker first. A wrong result gets one second try when `tries` is above 1,
preferably with a free worker of another provider (the same provider when no other is free). For new local
requests, an explicit `STATUS: FAILED` or `STATUS: QUESTIONS` is a wrong result even without file changes;
it consumes a try just as a wrong `STATUS: DONE` result does. A missing result or status does not yet enter
automatic recovery. Existing open requests without the ownership marker keep their previous handling,
including immediate failure for endings other than `DONE`.

A request naming no path asks for facts only; its result is reported, and its check, when present, still runs.
The second worker is told who served the request before it and why that result did not serve. The requester
is told that the request went again and receives both rejection causes if the second result is wrong.
A restart while the request waits for its second worker does not lose it.

| Key | Default | Meaning |
|---|---|---|
| `tries` | `2` | how many tries a request gets, its first try included. `1` never gives it to a second worker; `0` is refused (`WorkersTriesZero`). A request gets one second try at most: a value above `2` behaves as `2`; may also be set per repository in `rules/<repo>.toml` |
| `seconds` | `0` | how long a worker's run may last, in seconds; a run that reaches it is stopped and counts as a wrong result. `0` has no limit; may also be set per repository in `rules/<repo>.toml` |
| `wait_seconds` | `600` | how long a request waits in the queue for a free worker of the pool, in seconds. A request nobody takes for that long is answered `failed` with the words `Nobody took your request H3 (step 2) for 10 minutes: no worker of the pool was free. Do the step yourself now.`, and its requester does the step itself. `0` has no limit; may also be set per repository in `rules/<repo>.toml` |
| `steps_per_task` | `2` | how many `By: worker` steps of one holder's task may be out with workers at once; `0` disables automatic assignment; may also be set per repository in `rules/<repo>.toml` |
| `step_wait_minutes` | `30` | how many minutes a step waits for a free worker before it returns to its holder; `0` disables this deadline; may also be set per repository in `rules/<repo>.toml` |
| `gate_triage` | `false` | when `true`, a gate that fails after its member's or coordinator's run has ended is given to a worker to read; the worker reports the failing tests and checks to the holder, who is told to wait for the report. Nothing is sent when no worker is configured; may also be set per repository in `rules/<repo>.toml` |
| `checklist_minutes` | `15` | how long the publication of a round waits for the worker's checklist report (see `worker_checklist`); after it the round goes on without the report. `0` does not wait: the checklist is off; may also be set per repository in `rules/<repo>.toml` |
| `judge_last` | `10` | how many of a worker's latest results the pool judges it by. A result is bad when its check failed or its holder rated it `corrected` or `discarded`. A worker with fewer than 4 judged results is not judged. `0` turns the judgement off; stays machine-wide (only in `agents.toml`) |
| `poor_percent` | `50` | a worker whose bad results reach this share of its judged results (`1` to `100`) is served last: only when no other free worker fits the request. It is never barred; stays machine-wide (only in `agents.toml`) |

A file without `[workers]`, or without `wait_seconds`, gets these defaults, so existing configurations need no change.

The two step settings and `After:` dependencies prepare automatic assignment of marked plan steps; daemon wiring
comes in a later item. Existing explicit `delegate` requests continue to work as before.

The daemon notes since when a queued request waits in `tasks/<requester task>/worker-wait-<n>.json` and removes the file when the
request leaves the queue; `agent status` shows the time next to a queued request (`waiting since 21:10 (12 min)`). A request that
was queued before the upgrade starts counting at the daemon's first look at it. The daemon logs `worker_wait_returned` for each
request it returns. A request that went back to the queue after a failed run waits by the same rule. At its first look after a start
the daemon also removes the notes of requests that ended while it was down.

The keys are read and checked at load. A run past `seconds` is a wrong result, subject to the same
`tries` limit. At most one second try is made; after that the requester does the step itself.

### `[split]`

These keys configure automatic coordinator proposal decisions. The daemon records the complete proposal before
deciding and retains its corrections and human question across restarts. The
[explicit human verdict](task-list.md#approved-split-plans-core-format) remains accepted.

| Key | Default | Meaning |
|---|---|---|
| `part_limit` | `1500` | maximum estimate when its unit matches the repository unit — case, surrounding spaces and a plural `s` are ignored (`Lines`, `line`); `0` disables this check. Other units are retained without conversion; may also be set per repository in `rules/<repo>.toml` |
| `corrections` | `2` | send-backs allowed before a faulty proposal needs a human decision; `0` asks on the first fault. A valid proposal remains eligible after the budget is exhausted; may also be set per repository in `rules/<repo>.toml` |

| `unit` | `"lines"` | nonblank repository unit used for the size comparison, such as `pages` or `images`; no conversion between units; may also be set per repository in `rules/<repo>.toml` |

`part_limit` and `corrections` are nonnegative integers through `4294967295`. Missing tables or keys use the defaults; unknown keys,
negative values, fractional values and strings are rejected. Scope changes always require human approval once
the proposal satisfies the structural checks. Acceptance criteria are required for every kind of deliverable.

### `[restart]`

A run that was going when the daemon stopped, or crashed, was cut from outside: nothing the agent did caused it. When the
daemon starts again, the same agent goes on in the same worktree and on the same branch, and `session` says in which
session.

| Key | Default | Meaning |
|---|---|---|
| `session` | `"new"` | may also be set per repository in `rules/<repo>.toml`. `"new"`: a new session of the same agent, whose first prompt is the briefing of the task with the reason `daemon_down` — its commits, the files it left uncommitted (a snapshot of the worktree is taken first; the files stay in the worktree as they were), its plan with the steps as the harness judged them, who worked on the task before, and your answers. No retry of the task and no new session of `[replacement] new_sessions` is counted for a cut the daemon caused, and the round keeps its pull request and its review passes. `"same"`: the session the run was cut in is resumed with the note that the harness restarted, as before 0.77.0; a new session costs the reading of the task again, which is why the key exists |

A new session is started for a solo agent, a coordinator and a member whose task is queued and whose run worked for a round
that is still open. A task that keeps no session id (a CLI that reports its session only when it ends) is started in a new
session too. A reviewer keeps its findings file only, a worker its request: a cut review or request starts again as
before, whatever `session` says. So does a task whose round is closed (a state written by an older version): nothing is
briefed from a snapshot it has none of. The restart is logged as `decision_taken` with `decision` `restart`, and
`agent status` says `in a new session` on the task's line.

### `[replacement]`

A run of a team member, a soloist or a coordinator that reports `STATUS: FAILED` after it called a bus tool is started once more in a new session. Then a member goes to another agent of `agents` in the same worktree and branch, or to the team's lead, and a soloist or a coordinator goes to another agent of `agents` in the same worktree and branch (a coordinator's members keep their items); you are asked last. `mode = "off"` keeps the failure final. With `mode = "lead"` a soloist's or a coordinator's failure goes to you after its new session, with no other agent tried. A lead that fails in a merge conflict pass keeps the escalation of that pass and is not started in a new session.

A run may end without a `STATUS:` line or hang. The task is asked again in the same session a few times — twice for a run
without a status, `watchdog.hang_strikes` times for a hang, `limits.turn_limit_resumes` times for an
exhausted turn budget. After that the session is itself the trouble: the model may keep writing its tool calls as text, or
hang on the work it carries. The task is then started in a new session of the same agent, with a briefing built from facts:
the task's own prompt, the commits on its branch since the base, the files it left uncommitted (a snapshot of the worktree
is taken first), its plan of steps when it has one, the messages of its team it had not read, and why it is started anew.
The briefing tells it to go on from that state, not to start over and not to undo the commits. A solo agent, a coordinator
and a member are started anew; a worker and a reviewer are not.

| Key | Default | Meaning |
|---|---|---|
| `new_sessions` | `1` | how many new sessions of its agent a task is started in after its runs went bad; `0` turns them off; at most `10`. The count is kept in the state, so it survives a restart of the daemon; may also be set per repository in `rules/<repo>.toml` |
| `agents` | `[]` | the agents that may take a task over when its new session went bad too, in the order to try them: names from `[agents.NAME]` or `[investigators.NAME]`. A name that is not configured, or given twice, is refused. With an empty list, `mode = "auto"` gives a member's work to the team's lead, as `lead` does. For a refused-provider takeover: a name in the task's team, busy, refused itself or of the refused provider is skipped; when the list is empty or no agent fits, the tier `normal` is tried (for a coordinator, the investigators); a member's task never goes to a worker, and a coordinator's to an investigator. A solo or coordinator task of an investigator that no investigator of the list can take goes to the first free normal agent of the list; stays machine-wide (only in `agents.toml`) |
| `mode` | `"auto"` | how far the harness goes without you: `auto` — another agent of `agents`, then, for a member, the team's lead, then you; `lead` — a member's work goes to the team's lead at once, other tasks fail; `off` — the task fails at once, as before `agents` existed; may also be set per repository in `rules/<repo>.toml` |
| `replacements` | `1` | how many times in its round a task whose runs went bad is taken over by another agent; `0` takes none over; at most `10`. Past it, a member's work goes to the team's lead when the lead can take it (modes `auto` and `lead`); other tasks fail and you are asked. The count is in the state. A busy hand-over (`busy_after`) is not limited by it; may also be set per repository in `rules/<repo>.toml` |
| `rejections` | `5` | the limit of times the lead of a team may return the work of an item to the member, which `agent status` shows against the count (`returned 3 of 5`); `0` is no limit; at most `10`. The count is kept with the item in the state and survives a restart; may also be set per repository in `rules/<repo>.toml` |
| `limit_retries` | `1` | how many times a task is tried again in the same session after its provider refused a run (rate limit, overload or quota) and the pause ended; `0` changes the agent at the first refusal, as no retry is allowed; at most `10`. The count of refusals in a row is in the state and is cleared by a run that ends any other way; stays machine-wide (only in `agents.toml`) |
| `limit_wait_minutes` | `60` | the longest wait for a quota's named reset, in minutes; a reset further away than this makes the rule answer "change agent" at once, since a retry before the reset would fail; `0` never waits for a reset. A queued or paused reviewer whose account hold ends further away is also replaced at once by an investigator of another provider, even without a named quota reset. Rate limits and overloads without an account hold name no reset and are not affected; stays machine-wide (only in `agents.toml`) |
| `busy_after` | `300` | seconds a queued task waits for its agent, which runs another task at its `[limits] runs_per_agent` limit, before a free agent of `agents` of the same tier (normal for normal, investigator for investigator) takes it over; `0` never hands a task over for this reason. Only the agents listed in `agents` are candidates: an empty `agents` list means no hand-over for a busy agent, and the task waits on. The moment the wait began is kept in the state, so a restart of the daemon keeps the time waited; may also be set per repository in `rules/<repo>.toml` |

A first run of a session that reports `STATUS: FAILED` without calling any tool gets one startup retry for every role.
This retry is unconditional, including when `new_sessions = 0`, and consumes one of the counted new sessions. With the
default `new_sessions = 1`, a later hang, missing status or turn limit cannot obtain another ladder session. A second
qualifying startup failure fails the task and names the agent, CLI and model in the notice.

A busy hand-over uses only the candidates listed in `agents` and the tier rules as above, and is not limited by `replacements` — a task taken over before is handed over again rather than left waiting for an agent busy in another team: the agent taken must be of the same
tier as the one it replaces — normal for normal, investigator for investigator — not in the task's team, not in a run, not with a queued task of its own and not paused for a
quota. With an empty `agents` list, or when no agent of `agents` fits, no busy hand-over takes place and the task keeps waiting for its own agent. Of the agents that fit, the one whose CLI runs the fewest runs now is taken, and among equals the first of `agents`.
The task keeps its worktree and branch, its new holder's first run is briefed with the reason `busy`, the bus tells the team who holds the item now, and the first holder
is not woken for it. Only a queued task waiting for its busy agent counts: a task that is running, a task that waits for an answer of the human or for a review, a coordinator's task while one of its members runs, a reviewer's task, and a worker's task are never handed over this way.

The same `mode` and ordered `agents` list apply when the next part of a split needs a new holder because
its previous member stopped, failed or handed over the task. `auto` tries qualified configured replacements,
then the lead; `lead` tries the lead; `off` asks you. If no eligible holder can take the part, the harness asks
you once rather than leaving the part waiting silently. A replacement must meet both the part's required tier
and the previous holder's tier; a busy eligible agent waits until it is available.

When the new session goes bad too — after its own retries — the task is given to the first agent of `agents` that is not in
the task's team, not in the middle of a run, and of the same tier as the agent it replaces: normal for normal,
investigator for investigator. It works in the same worktree, on the same branch and on the same task, and
its first run is briefed like a new session (see above), with retries of its own; a takeover is not counted among
`new_sessions`. On the team's bus the task keeps the name of the agent it was first given to: the new agent's runs act
under that name, so the messages to it, its wake-ups and a lead's rights stay with the task, and its branch keeps that
name too. The state keeps who held the task before (`past_holders`), and the daemon's log the choice
(`decision_taken` with `decision` `takeover`).

`rejections` counts another way a member's work comes back: the lead of a team, in its final message, sends an item back
instead of taking the branch. A rejection is a line `RETURNED: <item>` of that message, beside its `STATUS:` line — a
lead of an older prompt that writes no such line never counts one. It counts only when the harness sees that the lead
read the member's work and sent it back: the item is held by a member's task whose last run before the lead's run ended
`DONE`, the member is started again for it (by the lead's message, or at its next run), and the item did not move on
(it is still in progress). The reason of a rejection is what the lead told the member directly during the run that returned the work, read from the bus (the newest message of the bus when the lead's run began marks where the run's messages start).
A lead returns one part of a split item with `RETURNED: 1.1a`; every part has its own count.
A line repeated before the member ran again counts once. An answer to the member's question, a forwarded answer of
the human, a bounce of the task's plan, a refused gate and the checks before a review are not rejections: they have
counters of their own. The count is kept with the item (`rejections`, see [`state.md`](state.md)) and survives a restart;
`agent status` shows it on the task's line as `returned 3 of 5`, and on the round's line when it is one rejection from
the limit. `0` is no limit. What `rejections` does at the limit — the item goes to an equivalent agent, told the reasons — belongs to
the version that gives the item to that agent; this version counts and shows.

With no agent to take it, a member's task is stopped and the team's lead is told on the bus that the work is its own now:
whose it was, its branch and its worktree, with the briefing of what the member's runs left — the snapshot of its
worktree, the commits, the uncommitted files, its plan and the messages it had not read. The lead integrates the branch,
finishes the work and ends `DONE`, and the item is published as the lead's. The message goes out before the daemon ends,
also when it is stopped during the member's last retry. A solo task and a coordinator's have no lead: they fail and you
are told, as before.

After the last step — when the agent that took a task over goes bad too, after its own retries, or a lead given a
member's work goes bad too — you are asked once, in the task's next questions file (`harness/run/notice-last-step.md`, or
`harness/run/notice-last-step-no-lead.md` when the lead cannot use a member's work): `a` starts the task once more in a
new session of its agent, briefed; `b`, `ok` for the recommendation, and any other answer, free text included, stop it,
and a member's work then goes to its lead when the lead can use it (an integration team whose lead runs without a
sandbox); otherwise the task stops and its item waits for you. A task that goes bad again after its question fails as
before. Mode `off` asks nothing. Each hand-over is logged as `task_handed_over` (see [log.md](log.md)).

The new session works in the same worktree, on the same branch and on the same task. The state keeps the restart and its
reason, the history the snapshot, the daemon's log the decision (`decision_taken` with `decision` `ladder`), and
`agent status` says `in a new session` on the task's line, and `, for AGENT` when another agent took the task over. A task that works for no open round (a state of an older
version) is started in a new session without the briefing.

### `[git]`

| Key | Default | Meaning |
|---|---|---|
| `name` | `{agent} (team-agents)` | the author and committer name; `{agent}` is the agent's name; no other braces |
| `email` | `{agent}@team-agents.invalid` | the e-mail; never the human's own unless written here |
| `signing_key` | none: unsigned | an SSH private key (absolute path) that signs the commits, even if the human's own git signs everything |

Neither text may contain `<`, `>` or control characters.

### `[github]`, `[notifications]`, `[questions]`, `[web]`

| Key | Default | Meaning |
|---|---|---|
| `github.trusted_accounts` | `[]` | GitHub logins (kept in lowercase); text on GitHub by anyone else is data, never instructions |
| `github.api_base` | the public API, `https://api.github.com` | the URL of the GitHub API when it is not the public one (GitHub Enterprise: `https://github.example.com/api/v3`; a trial: `http://127.0.0.1:PORT` of a fake server). `https://`, or `http://` to a loopback address only, so that the token never travels in the clear; no user name, password, query or fragment |
| `github.agent_access` | `"inherit"` | `"inherit"`: a run gets the GitHub access of `[agent_env]`, `[account_env]` and the user's `gh` login, as before; `"read"`: a run gets only `github_read_token` as `GH_TOKEN` and `GITHUB_TOKEN`, `gh` does not read the user's login and git's credential helpers give only that token, so it can fetch and read but not push; `"none"`: no GitHub token at all; `"read"` without `github_read_token` is refused at load |
| `notifications.command` | none | an array: a program and its arguments; run with the path of the notification file as its last argument (first line the title, the rest the body). Its secrets are `[notification_env]` in `secrets.toml` |
| `notifications.directory` | `notifications/` in `AGENTS_HOME` | where the notification files are written (absolute) |
| `questions.open` | `off` | `off` or `vscode`: whether a new questions file is also opened in the VS Code window connected to the host (Remote-SSH), if there is one |
| `questions.vscode_server_dirs` | `.vscode-server`, `.vscode-server-insiders`, `.cursor-server` in the home directory of the user the daemon runs as | an array of absolute paths searched for the remote command of a VS Code server |
| `questions.editor` | `$VISUAL`, then `$EDITOR` | an array: the editor `agent answer` starts, a program and its arguments; the questions file is its last argument |
| `web.listen` | `127.0.0.1:8787` | a **loopback** `address:port`, port not `0`: `0.0.0.0`, `::` and LAN or Tailscale addresses are refused. Remote access goes through `tailscale serve` |
| `web.allowed_logins` | `[]` | Tailscale logins (`you@example.com`, kept in lowercase) that may answer questions on the dashboard; `POST` requests without a listed login are refused, and with an empty list answering is off |
| `web.allowed_tags` | `[]` | Tailscale tags (`tag:trusted`, kept in lowercase) whose devices may answer when `tailscale serve` gives no login (tagged devices): the device of the request's last `X-Forwarded-For` address, as the local tailscaled names it, must carry one; the request acts as `<device>@<tag>` |

### `[history]`

| Key | Default | Meaning |
|---|---|---|
| `history.enabled` | `true` | whether the daemon writes `history.db` in `AGENTS_HOME` ([`history.md`](history.md)); `false` records nothing and loses nothing |
| `history.max_text_bytes` | `1048576` (1 MiB) | the longest text one field of the history keeps, in bytes, `1` to `268435456`: a longer text (a prompt, a final message) is cut at a character boundary and the record says which field was cut; a final message cut this way is given to the next session with a note naming the limit, unless its run wrote the outcome file (`outcome.json`), which keeps it whole |
| `history.keep_days` | `0` | days to retain closed rounds; `0` keeps all; an open round is never deleted |

A history that cannot be written — the file is a directory, the disk is full, the database is of a newer version — never stops
or waits for storage: the daemon says so once on its standard error for each cause, counts the records it could not keep, and
`agent status` shows the count.

Git history capture has a fixed overall `2`-second budget at each run boundary, with at most `1` additional second for
process cleanup. The capture exception and configured-secret redaction are documented in [`history.md`](history.md).

### `[log]`

| Key | Default | Meaning |
|---|---|---|
| `log.level` | `info` | `error`, `warn`, `info`, or `debug`: the lowest severity of the daemon's own log events written to standard error and to `history.db` ([`log.md`](log.md)) |
| `log.keep_days` | `0` | days to retain log rows of no round; `0` keeps all; scoped rows follow their round's retention |
| `log.call_output_bytes` | `4096` | bytes kept from each output of a daemon call; `0`–`65536`, with full byte lengths always kept |
| `log.calls_keep_days` | `14` | days to keep daemon calls, independently of round retention; `1`–`365` |

The `[history] keep_days` and `[log] keep_days` values are non-negative integers no greater than `4294967295`. The daemon runs retention at startup
and once per `24` hours of its clock. Cutoffs are exclusive: a round closed exactly at the cutoff stays until a later
pass. Retention removes history and gate output, not worktrees or the authoritative state. See [`log.md`](log.md#retention).

### `[repos.NAME]`

The name is the repository's name as GitHub names it (`team-agents`; letters, digits, `-`, `_`, `.`).

| Key | Default | Meaning |
|---|---|---|
| `base_branch` | required in the effective configuration | the branch pull requests are made against; may be set in `agents.toml` or `[repo]` of `rules/<repo>.toml`, not both |
| `gate` | required in the effective configuration | an array — a program and its arguments, never a shell line — that must pass before a pull request is opened; run by `agent gate` in the task's worktree, with the `PATH` of `[binaries] agent_path`; the tests step of each gate takes the machine's test lock, so those tests run one at a time on the machine (see `gates_at_once`); may be set in `agents.toml` or `[repo]` of `rules/<repo>.toml`, not both |
| `gate_timeout_minutes` | `30` | the gate is stopped, with everything it started, and counts as failed after this long; neither the time it waits for the gates asked before it nor the time it waits in line for the machine's test lock counts; may be set in `agents.toml` or `[repo]` of `rules/<repo>.toml`, not both |
| `build_dirs` | `["target"]` | the directories of a worktree that the cleanup removes when a round closes or a reviewer finishes while free disk space is below `disk.low_free_gb`; each a relative path with no `.` or `..` segment, written with `/` (`["dist", "packages/app/dist"]`); `[]` removes nothing; may be set in `agents.toml` or `[repo]` of `rules/<repo>.toml`, not both |
| `gates_at_once` | `1` | how many gates of different tasks run at once (1 to 3); the tests step of each still waits for the machine's test lock, so the others build and lint meanwhile; two gates of one task never run at once |
| `publication` | `"integration"` | how the items of a team are published: `"integration"` (member work goes through the coordinator's integration branch, as now) or `"per-item"` (every item from its holder's own branch, as a pull request of its own). Read when a team is created; a running team keeps its mode; may be set in `agents.toml` or `[repo]` of `rules/<repo>.toml`, not both |
| `merge_method` | `"merge"` | how the harness merges a team's pull requests: `"merge"` creates a merge commit; `"squash"` combines the PR into one commit titled `<PR title> (#N)` with GitHub's default message. Read when a team is created; a running team keeps its method. May be set in `[repos.NAME]` of `agents.toml` or `[repo]` of `rules/<repo>.toml`, not both; other values, including `"rebase"`, are refused |
| `size_exclude` | `["*Cargo.lock", "*.snap", "**/tests/", "tests.rs", "**/benches/"]` | the path patterns left out of the pull request size count (A-11), in addition to `[repos.NAME.checks] test_paths`; may be set in `agents.toml` or `[repo]` of `rules/<repo>.toml`, not both |
| `supervisor_documents` | `[]` | Markdown documents of this repository that a supervisor's `wake.md` lists, read from the repository's clone; each a relative path with no `.` or `..` segment; may be set in `agents.toml` or `[repo]` of `rules/<repo>.toml`, not both |

A repository the file does not list has no entry (`Config::repo` returns `None`); the commands that need one refuse,
naming it.

### `[repos.NAME.prompts]`

Optional table that replaces the built-in rules texts of one repository; every key is also accepted in `[repo.prompts]`
of `rules/<repo>.toml`. Each value names a text file under `AGENTS_HOME/rules/<repo>/`: 1 to 255 bytes of ASCII
letters, digits, `.`, `_` and `-`, not `.` or `..` (a bare file name, never a path). The file's text is passed to the
roles verbatim, not rendered as a template.

| Key | Default | Meaning |
|---|---|---|
| `developer_rules` | built-in developer rules | file under `rules/<repo>/` whose text replaces the developer rules for the repository's solo, coordinator, member, worker, investigator and security-checker runs; may be set in `agents.toml` or `[repo.prompts]` of `rules/<repo>.toml`, not both |
| `reviewer_rules` | built-in review rules | file under `rules/<repo>/` whose text replaces the review rules for the repository's reviewers; may be set in `agents.toml` or `[repo.prompts]` of `rules/<repo>.toml`, not both |

A repository without the table, or without one key, keeps the built-in texts. The daemon copies the named files to
`run-config/rules/<repo>/` at its start and refuses to start when a named file is missing, not UTF-8 or too large.

### `[repos.NAME.checks]`

What the checks before a review need to know about a repository. Without the table a round goes straight to review; with
it, the daemon checks the round's own diff — from the merge base with `base_branch` to the head — and its commits through
git, with no model, before the head goes to the reviewers: the first time and after every fix pass. Nothing in the harness
names a repository or its layout: these lists are all it has.

| Key | Default | Meaning |
|---|---|---|
| `test_paths` | `[]` | the test files, also excluded from the size of a round in addition to `[repos.NAME] size_exclude`. The example includes `*_tests.rs` for sibling Rust test modules; the default stays `[]`. A round may add lines to one; changing one that exists other than by added lines (its mode too), removing it or renaming it is for the human to allow; may be set in `agents.toml` or `[repo.checks]` of `rules/<repo>.toml`, not both |
| `code_paths` | `[]` | the production code. A round that changes it has to add a line to a test file (or say in a commit `Test-First: not possible — <reason>`); may be set in `agents.toml` or `[repo.checks]` of `rules/<repo>.toml`, not both |
| `protected_paths` | `[]` | the files that judge a round: the gate's scripts, lint and CI configuration, the repository's rules. Changing one is for the human to allow; may be set in `agents.toml` or `[repo.checks]` of `rules/<repo>.toml`, not both |
| `versioned_dirs` | `[]` | the directories that are versioned crates, as path patterns (`["crates/*"]`); `[]` switches the version rule off. A directory with a `Cargo.toml` whose `[package]` has a line `version = "X.Y.Z"` is a versioned crate. A round that changes a file of it other than a test (`test_paths`) and its `Cargo.toml` has to leave its version at the merge base's with the minor + 1 and the patch 0 (major unchanged) — or the target branch tip's, when that one is newer; a round that changes its version and nothing else in it but tests is sent back too. Both go back to the team, never to the human as a question, like a lint suppression. The versions are read with `git show` at the merge base, at the tip of the target branch and at the head; a directory with no `Cargo.toml`, or one that inherits its version, is left alone; may be set in `agents.toml` or `[repo.checks]` of `rules/<repo>.toml`, not both |
| `worker_paths` | `[]` | path patterns of files a worker may change alone (`["README.md", "README.long.md", "docs/", "changes/"]`); a `[ ]` plan step whose `Files:` all match one of them, with a `Check:` that shows a result, is given to a worker as if marked `By: worker`; `[]` switches it off; may be set in `agents.toml` or `[repo.checks]` of `rules/<repo>.toml`, not both |
| `commit_guard` | `true` | `false` turns off the early refusal of a commit that changes a frozen test (below); the checks before a review stay on; may be set in `agents.toml` or `[repo.checks]` of `rules/<repo>.toml`, not both |
| `worker_checklist` | none | a path in the repository: the checklist a pool worker runs on a round's diff before the round goes to its review; the report goes to the lead. Absent: no checklist; may be set in `agents.toml` or `[repo.checks]` of `rules/<repo>.toml`, not both |

The manual version rule above applies when the release table is absent and to `integration` teams. With
[`[repos.NAME.release]`](#reposnamerelease), a `per-item` PR carries a notes fragment and leaves its versions unchanged;
the harness raises them from the current base immediately before the merge gate.

Each list is an array of at most 256 path patterns. A **path pattern** is a glob over paths relative to the root of the
repository, written with `/`:

- `*` matches any characters of one name and `?` one character of it; neither crosses a `/`;
- a segment `**` matches any number of directories (at the end of a pattern, at least one); at most four to a pattern;
- a pattern that ends in `/` is a directory and matches everything below it: `tests/` is `tests/**`;
- a pattern without a `/` is a file name and matches it at any depth: `AGENTS.md`, `*_test.go`;
- any other pattern is anchored at the root: `crates/*/src/**`.

A pattern is not empty, not absolute, has no `..` segment, no control character and none of `\ [ ] { }`, and uses `**`
only as a whole segment. A file that matches `test_paths` is a test even when `code_paths` matches it too; a test module
inside a source file is not a test file (the reviewers look at those). How the rules use the lists is in
[`architecture.md`](architecture.md#round-checks-before-the-review).

The same lists drive the **early refusal of a commit** (`agent guard-commit`): the `git` of every run of an agent is given a
`commit-msg` hook through its environment (`core.hooksPath` in `GIT_CONFIG_*`; nothing is written into the repository), which
refuses a commit that takes lines out of a test its `RED:` commit froze unless it is a `TEST-FIX:` commit of test files only,
and tells the agent to make that commit. The hook runs the repository's own hook of the same name afterwards and keeps its
other hooks, and acts for the repository it was made for only. It judges the files of `test_paths` only: without the table,
with `test_paths = []` or with `commit_guard = false`, every commit is allowed. Its refusal has the exit status 86 of
`agent guard-commit`; any other status lets the commit through.

### `[repos.NAME.release]`

Optional table that lets the harness own crate versions, `Cargo.lock` and `WhatsNew.md` for repositories using
`publication = "per-item"`. When the table is absent, the feature is off and every check, prompt and merge behaves as
before. When the table is present, it applies only to `per-item` teams; an `integration` team's pull request on the
same repository is checked and merged as before.

All three keys have no default and are required when the table exists; unknown keys are refused. Paths are relative
to the repository root:

| Key | Type | Meaning |
|---|---|---|
| `whatsnew` | relative path | path to the release notes file, such as `"WhatsNew.md"`; may be set in `agents.toml` or `[repo.release]` of `rules/<repo>.toml`, not both |
| `fragment` | relative path | path to the per-PR release notes fragment file, such as `"changes/next.md"`; may be set in `agents.toml` or `[repo.release]` of `rules/<repo>.toml`, not both |
| `tags` | list of strings | known crate/module tags in the order they appear in `WhatsNew` headings and lines, such as `["agent", "agent-core", "agent-runtime", "agent-web", "agentbus"]`; may be set in `agents.toml` or `[repo.release]` of `rules/<repo>.toml`, not both |

For a repository whose crates are under `crates/`, set `publication = "per-item"` in its existing `[repos.NAME]`
table, `versioned_dirs = ["crates/*"]` in `[repos.NAME.checks]`, and add:

```toml
[repos.NAME.release]
whatsnew = "WhatsNew.md"
fragment = "changes/next.md"
tags = ["agent", "agent-core", "agent-runtime", "agent-web", "agentbus"]
```

Use the tags of your own repository in their required order. The publication mode is read when a team is created;
changing it does not switch an existing integration team to per-item mode.

The PR writes its notes to `fragment` and leaves versions, `Cargo.lock` and `whatsnew` to the harness. Immediately
before the merge gate, the harness raises only the crates whose code changed, updates the lock file and writes the
notes with the actual PR number. It removes the fragment and pushes this release commit before gating it. If the base
advances, the harness restores the fragment and repeats the release against the new base. See
[Versions and WhatsNew in the per-item mode](../README.long.md#versions-and-whatsnew-in-the-per-item-mode) for the
fragment format and conflict handling.

### `[disk]`

Thresholds for filesystem free space in `AGENTS_HOME`.

| Key | Default | Meaning |
|---|---|---|
| `low_free_gb` | `100` | below this, a notification is sent once with largest worktrees, and `agent status` displays free space |
| `min_free_gb` | `20` | below this, `agent run` is refused and open rounds wait for disk space |
| `reclaim` | `true` | below `low_free_gb`, the daemon removes finished teams and the build directories of ended reviewers at once; `false` keeps the old behaviour |

### `[snapshot]`

The snapshots of worktrees ([`architecture.md`](architecture.md), "Snapshots"). A snapshot is never refused. The daemon
removes the references of the older snapshots itself: after a new snapshot of a task is taken, only the newest `keep` of
that task in the round stay; when a round is merged, every snapshot of the round is removed; a round closed in another way
(abandoned, stopped, its team failed) keeps all of them, since they may hold the only copy of uncommitted work. Git frees
the objects of a removed snapshot in its own time. A removal that fails is logged as `snapshot_failed`, changes nothing
else and is tried again at the next snapshot of the task or at the next start of the daemon. At the start of the daemon,
the snapshots of rounds that were merged before this version are removed once, and the log says how many. At every start
the open rounds are trimmed to `keep` too, so a removal that failed is tried again without a new snapshot. A repository
with no worktree left and no recorded checkout (`snapshot-checkouts/<repo>` under `AGENTS_HOME`, see
[`architecture.md`](architecture.md)) keeps the snapshots of its merged rounds, and the start logs `snapshot_failed` for it.

| Key | Default | Meaning |
|---|---|---|
| `warn_mb` | `200` | a snapshot bigger than this megabytes is taken and logged with a warning that says its size |
| `keep` | `3` | how many of the newest snapshots of a task stay in a round, `1` or more; the older ones are removed when a new one is taken. `0` is refused when the configuration is read: a briefing is built from the newest snapshot of a task |

A snapshot that a briefing was built from is not removed until the next snapshot of its task exists, so a briefing that is
being told is never left without its snapshot.

### `[merge]`

What happens when GitHub refuses to merge an approved pull request because it conflicts with its base (a 405 that says the
pull request has merge conflicts, is not mergeable, or whose base branch was modified). The lead of the round is sent to
merge the base into its branch, the result is gated and pushed, and the merge is tried again. A change to files the task
does not allow (`Allow:`) is reviewed again before the merge. Every other refusal is told to you as before.

| Key | Default | Meaning |
|---|---|---|
| `investigator_pass` | `true` | after ordinary conflict passes, ask an investigator once per item and PR head; a completed answer gives the lead one extra pass. Failure asks the human. `false` keeps the direct human fallback; may also be set per repository in `rules/<repo>.toml` |
| `conflict_passes` | `3` | ordinary lead passes per round to merge the base after a conflict; when spent, the investigator pass runs before the human fallback. `0` tells the human at once, regardless of `investigator_pass`; may also be set per repository in `rules/<repo>.toml` |

### `[publish]`

What happens when a branch cannot be published to GitHub (push failure, pull request creation or update error). The harness retries with backoff below `tries`, tells the lead once when the limit is reached so the lead can fix it, and asks the human once if publication still fails.

| Key | Default | Meaning |
|---|---|---|
| `tries` | `3` | how many times publication is tried before the lead is told once, and after that you are asked in a questions file. `0` asks you at once; may also be set per repository in `rules/<repo>.toml` |

### `[sandbox]`

| Key | Type | Default | Meaning |
|---|---|---|---|
| `mode` | `"off"`, `"writes"` or `"full"` | `"off"` | `writes`: the agent's CLI and every process it starts may write only in its task's places (the worktree, the task's directory, the writable subdirectories of the repository's git directory — `objects/`, `refs/`, `logs/`, and `worktrees/<name>/` only, never `config`, `hooks/`, `info/`, or its top level —, the bus's directory, the temporary directory, the build tools' caches, the CLI's own directories, `/dev/null` and the terminals, and `extra_writable`), everything else is refused by the kernel with `EACCES`; `full`: they also read only in those places, the system, the run's `PATH`, the binaries' directories, the same team's tasks (read-only), the files of `AGENTS_HOME` the agent's own commands need and `extra_readable` — never `secrets.toml`, `~/.ssh` or `~/.config/gh`; needs Linux Landlock, and without it the agent's task fails with a message instead of running unrestricted |
| `extra_writable` | array of paths, absolute or starting with `~` | `[]` | more places a sandboxed run may write, each with everything below it; a path that does not exist is refused at load |
| `extra_readable` | the same | `[]` | more places a run in `full` mode may read |

### `[verify]`

| Key | Type | Default | Meaning |
|---|---|---|---|
| `sandbox` | `true` or `false` | `true` | the gate and the checks run in a checkout of the judged commit under `AGENTS_HOME/verify/`, in the sandbox; `false` runs them there without the sandbox, for a kernel without Landlock |
| `keep_target` | `true` or `false` | `false` | `true` keeps one build directory per task between its gates (faster; an earlier commit's build can then leave files a later gate uses); the checks of a plan's steps always keep one build directory per task, `verify/check-build/<task>/`, whatever this key says; separate census listings always use fresh artifacts |
| `census` | `"off"` or `"nextest"` | `"off"` | `"nextest"` compares the tip's non-ignored test inventory with exactly one nextest summary captured directly from the gate process, and sends back a round whose tip no longer lists a test of its merge base (listings cached per commit under `verify/census/`); a default filter that leaves runnable tests out of the gate fails the census |

### `[control]`

Who may ask the running daemon for a command. The daemon writes the owner's token to `AGENTS_HOME/control.token` at each
start (mode `0600`, a new token at every start) and removes it at a clean shutdown. The `agent` command line and the
dashboard send it with their requests. An agent's run gets a token of its own, valid only while that run goes, and
its requests are served only when they ask for the gate of the run's own task.

| Key | Values | Default | Meaning |
|---|---|---|---|
| `require_token` | `true` or `false` | `false` | `true` refuses a request of the command line or the dashboard that does not carry the owner's token from `control.token`; `false` serves such a request as before. A wrong token is refused in both settings. |

A run's request for anything but the gate of its own task is refused in both settings and logged as `control_refused`.

While a run goes, its token is also kept in `AGENTS_HOME/run-tokens/<run>.token` (mode `0600`, in a directory of mode `0700`) and removed when the run ends; the daemon cleans it out of the run's files at its next start if it died first.

## `secrets.toml`

```toml
github_token = "ghp_..."            # the GitHub account the agents act as: pull requests, reviews
github_read_token = "github_pat_..." # a read-only token for the runs with [github] agent_access = "read"

[agent_env]                          # environment variables of every model CLI run
CLAUDE_CODE_OAUTH_TOKEN = "..."
OPENROUTER_API_KEY = "..."

[notification_env]                   # environment variables of the notification command only
NTFY_TOKEN = "..."

[account_env.comp-claude]            # secret variables of the account [accounts.comp-claude] of agents.toml
CLAUDE_CODE_OAUTH_TOKEN = "..."

[stage_tokens]                       # named tokens for stage checks that name them with `token`
deploy = "…"
```

- The file must be readable by its owner only: `Secrets::parse` takes the file's mode (`st_mode`, file type bits
  allowed) and refuses a file that group or others can use — `SecretsError::Mode`, checked first, before the text is
  looked at. `chmod 600 secrets.toml`.
- A secret is 1 to 8192 bytes without control characters. An empty secret is an error, not "not set".
- Variable names are `A-Z`, `a-z`, `0-9`, `_`, not starting with a digit.
- **Never shown.** The type holding a secret prints `Secret(<redacted>)`, has no `Display` and no `Serialize`; its text
  is reached only by `expose()`, where the secret is handed to a process or a request. A `SecretsError::Parse` says
  where the fault is (line and column) and nothing else: TOML's own messages quote the offending line, which may be a
  secret, so they are dropped.
- `github_read_token` is a fine-grained GitHub token with read-only `Contents`, `Pull requests`, `Issues` and
  `Metadata`, given to the agents' runs when `[github] agent_access = "read"`; it is never logged.
- `[account_env.NAME]` holds the secret variables of the account `NAME` of `agents.toml` (see
  [`[accounts.NAME]`](#accountsname)); a table without an account is refused when the home is loaded.
- `[stage_tokens]` holds named tokens for stage checks: a key is a check name (1 to 40 characters of `a-z`, `0-9` and
  `-`, starting with a letter or digit). Only a command check of `after_pr_merged` or `before_task_closes` that names
  the token with `token = "NAME"` gets its value, as `AGENT_STAGE_TOKEN` in its environment; every occurrence of the
  value in its output is replaced with `***` in every line of its stage log, and the value never appears in a record,
  notice, history row or `agent debug` bundle. A check naming a token absent from this table stops the daemon start.
- Secrets reach a process only through its environment, never its arguments.

## Decisions to review

These are choices the plan left open, made in `agent-core`. Each is cheap to change now and costly once files exist.

1. **Explicit tiers.** The old `agents.conf` counted an agent in neither list as normal. Here an agent in neither list
   is `AgentInNoList`: a forgotten line is an error with the name, not a silent normal agent.
2. **Absolute paths only.** No `~` and no `$HOME`: the example has `/home/you/...` to edit. An expansion would need
   the home directory as an input of every load; it can be added later without breaking files.
3. **Investigators are a table, ordered by name.** The old rotation by "last investigator" is not in the plan: the two reviewers
   of a pull request are drawn at random among the free investigators outside the team (item 8.1). If their order should be
   configured, an `order` list can be added later.
4. **One language.** The old `AGENT_LANGUAGE` / `REPO_LANGUAGE` split is gone: everything in the repository is English.
5. **Secrets in three scopes**: the GitHub token, the model CLIs' environment, the notification command's environment.
   A variable one CLI needs is visible to the others' runs; per-agent scoping can be added later.
6. **Repositories by name, with a required gate and base branch.** How a task's repository is recognised (its `origin`
   remote's name) is decided where tasks start, item 7.1.
7. **CLI quirk settings are constants of the adapters** (item 5.1), not keys here: Claude's turn limit (old
   `CLAUDE_MAX_TURNS`, 300), `agy`'s print timeout (`AGY_PRINT_TIMEOUT`, 8 hours) and opencode's Bash timeout
   (`OPENCODE_BASH_TIMEOUT_MS`, 10 minutes), with Claude's Bash timeout (`CLAUDE_BASH_TIMEOUT_MIN`, 20 minutes) and
   tool search (`CLAUDE_TOOL_SEARCH`, off). Nothing in the plan changes them per installation; a new optional key is
   compatible with existing files if one is ever needed.
8. **Settings of Bash-era features are dropped**, not carried: the wake-loop guard, board release and stall
   settings, review drawing and rotation, GitHub name colours, rounds and their size limits, the investigation queue,
   nodes and the lead, the dashboard's device allow-list and public URL, `agent live`, `agent authenticated` and
   spending. If the new design needs one, it comes back
   as a key with a default.

## From `agents.conf`

| Old | New |
|---|---|
| `AGENT_TYPE`, `AGENT_MODEL`, `AGENT_EXTRA_ARGS` | `[agents.NAME]`: `cli`, `model`, `args` (an array) |
| `NORMAL_AGENTS`, `WORKER_AGENTS` | `[tiers]`: `normal`, `workers` (an agent in neither is now an error) |
| `INVESTIGATORS_TYPE`, `_MODEL`, `_EXTRA_ARGS` | `[investigators.NAME]` |
| `AGENT_HANG_MIN`, `AGENT_HANG_STRIKES` | `[watchdog]` `hang_minutes`, `hang_strikes` |
| `AGENT_QUOTA_PAUSE_MIN`, `AGENT_RATE_LIMIT_PAUSE_MIN`, `AGENT_LIMIT_TAIL_LINES` | `[limits]` `quota_pause_minutes`, `rate_limit_pause_minutes`, `tail_lines` |
| `VERIFY_MAX_FIX_PASSES` | `[review]` `fix_passes` |
| `AGENT_PRECHECK_MAX` | `[review]` `check_passes` |
| the precheck's test, code and judging paths (in the script) | `[repos.NAME.checks]` `test_paths`, `code_paths`, `protected_paths` |
| `AGENT_LANGUAGE` | `language` |
| `GIT_NAME_FORMAT` (`%a`), `GIT_EMAIL`, `GIT_SIGNING_KEY` | `[git]` `name`, `email` (`{agent}`), `signing_key` |
| `CLAUDE_BIN`, `CODEX_BIN`, `AGY_BIN`, `OPENCODE_BIN`, `AGENTBUS_BIN`, `AGENT_SERENA`, `RUN_PATH` | `[binaries]` |
| `NOTIFY_CMD`, `NOTIFY_DIR` | `[notifications]` `command` (an array), `directory` |
| `QUESTIONS_EDITOR` (`vscode` \| `off`), `VSCODE_SERVER_DIRS` | `[questions]` `open` (default `off`, not `vscode`: a trial in a temporary home must not reach a real editor), `vscode_server_dirs` (an array) |
| `AGENT_WEB_LISTEN`, `AGENT_WEB_USERS` | `[web]` `listen`, `allowed_logins` |
| `secrets.env` | `secrets.toml` |
| per-repository gate (in each repository's own files) | `[repos.NAME]` `gate`, `base_branch` |

### Investigation deadline

`[investigations] answer_minutes` defaults to `30` and accepts whole minutes from `10` through `1440`; may also be set per repository in `rules/<repo>.toml`. The deadline starts when the current investigator task is created; time waiting for an investigator does not count. A missed deadline ends the request and tells its requester to decide or ask the human.

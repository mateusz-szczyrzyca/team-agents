# Several subscriptions: attaching another Anthropic or OpenAI account

This guide adds a second (third, ...) subscription of a provider to an installation, so that teams use them at once and
each has its own limits. The keys are described in [`configuration.md`](configuration.md) (`[accounts.NAME]`); how the
daemon pauses and holds an account is in [`README.long.md`](../README.long.md) ("Configuration").

Check the provider's terms before you use more than one subscription.

## How it fits together

- An **account** is one login of one provider: `[accounts.NAME]` in `agents.toml`.
- The harness knows no provider. It only sets environment variables for the runs of the account's agents. Each CLI reads
  its login from a directory that a variable points to:

  | CLI | Variable | Default directory |
  |---|---|---|
  | Claude Code | `CLAUDE_CONFIG_DIR` | `~/.claude` |
  | Codex | `CODEX_HOME` | `~/.codex` |

- An agent or investigator belongs to an account with `account = "NAME"`. Its name must start with the account's
  owner: account `second-openai` with `owner = "second"` → `second-codex`, `second-inv-astra`.
- The limits are counted per account. `max_runs` caps the runs going at once, `hold_at` stops new runs near a limit,
  and a refusal by the provider pauses only that account.

The example below adds a second account of each provider next to the one at the default directory. The names are
examples; use your own.

| Account | Owner | Login directory | Agents |
|---|---|---|---|
| `std-claude` | `std` | `~/.claude` (default) | `std-claude-1`, `std-inv-opus` |
| `extra-claude` | `extra` | `~/.claude-extra` | `extra-claude-1`, `extra-inv-opus` |
| `std-openai` | `std` | `~/.codex` (default) | `std-codex`, `std-inv-codex` |
| `extra-openai` | `extra` | `~/.codex-extra` | `extra-codex`, `extra-inv-codex` |

## What changes per subscription

Every subscription you add repeats the same pattern. For the third, fourth and later ones, pick a new owner and a new
directory, and change only these:

| What | Per subscription | Example for a third OpenAI subscription |
|---|---|---|
| Login directory | its own, with its own login (step 1) | `~/.codex-third` |
| Account | a new `[accounts.NAME]` with its own name and `owner` | `[accounts.third-openai]`, `owner = "third"` |
| Login variable | `env` pointing to the directory, or a token in `[account_env.NAME]` of `secrets.toml` | `CODEX_HOME = "/home/you/.codex-third"` |
| Limits | `max_runs` and `hold_at` of the account, if you use them | `max_runs = 2`, `hold_at = 0.98` |
| Agents and investigators | new entries named `<owner>-…`, with `account` set to the new account | `[agents.third-codex]`, `[investigators.third-inv-codex]` |
| Lists of agents | add the new names to `[tiers] normal` or `workers` and to `[replacement] agents` | `normal = ["std-codex", "extra-codex", "third-codex", ...]` |

These stay the same as for the first subscription: `cli`, `model`, the arguments and effort of each agent, and every
other key of `agents.toml`. The first subscription at the default directory (`~/.claude`, `~/.codex`) needs no `env` in
`mode = "off"`. In a sandboxed mode (`writes` or `full`) a sandboxed agent of that account does not start without the variable:
the default directory is never written by a sandboxed run, so the account sets the variable to a directory of its own.

**Owners.** The owner is what the agents' names start with, and `agent status --accounts` shows each account by its
name. One owner per subscription keeps the names clear: owner `extra` for the second Anthropic and the second OpenAI
subscription, `third` for the third of each. Two accounts of one owner are allowed (`std-claude` and `std-openai`
above), but then their agents' names must differ after the prefix.

**Limits.** Each subscription has its own windows and readings, and a pause or a hold of one account never touches
another. `max_runs` and `hold_at` are set per account: a subscription with a smaller plan can get a lower `max_runs`.

## Step 1 — log the new subscription in, in its own directory

Run these as the user the daemon runs as. Each login opens a browser link or prints a code. On a headless host, open it
on another device.

**Anthropic (Claude Code):**

```sh
mkdir -m 700 ~/.claude-extra
CLAUDE_CONFIG_DIR=~/.claude-extra claude auth login
CLAUDE_CONFIG_DIR=~/.claude-extra claude auth status --text   # must show the new account
```

Log in with the new subscription, not the one of `~/.claude`. The directory now holds its own `.credentials.json`.

**OpenAI (Codex):**

```sh
mkdir -m 700 ~/.codex-extra
cp ~/.codex/config.toml ~/.codex-extra/                       # same settings as the first account
CODEX_HOME=~/.codex-extra codex login --device-auth            # a code to enter at the printed address
CODEX_HOME=~/.codex-extra codex login status                   # "Logged in using ChatGPT"
```

The directory now holds its own `auth.json`. Copying `config.toml` keeps the trusted projects and other settings of the
first account; skip it if `~/.codex/config.toml` does not exist.

Never copy `.credentials.json` or `auth.json` from one directory to another: that is the same login twice, not a second
account. To be sure the two logins differ, compare `auth status` / `login status` of both directories, or ask the
provider's account page which devices are signed in.

## Step 2 — describe the accounts in `agents.toml`

The first account needs no `env` only in `mode = "off"`: a sandboxed agent of an account without its CLI variable does not
start, so in `writes` or `full` it sets the variable too, to a directory of its own (for example `CLAUDE_CONFIG_DIR = "/home/you/.claude-std"`, never
`~/.claude`), and logs in there once. The new one points to its directory. Use absolute
paths: the daemon does not expand `~`.

```toml
[accounts.std-claude]
owner = "std"
max_runs = 2          # optional: at most two runs of this account at once, over all teams
hold_at = 0.95        # optional: no new run from 95% of a limit window until it resets

[accounts.extra-claude]
owner = "extra"
max_runs = 2
hold_at = 0.95

[accounts.extra-claude.env]
CLAUDE_CONFIG_DIR = "/home/you/.claude-extra"

[accounts.std-openai]
owner = "std"
max_runs = 2
hold_at = 0.98

[accounts.extra-openai]
owner = "extra"
max_runs = 2
hold_at = 0.98

[accounts.extra-openai.env]
CODEX_HOME = "/home/you/.codex-extra"
```

Instead of a directory, Claude Code can take a long-lived token. Run `claude setup-token` while logged in to the new
subscription, then put the token in `secrets.toml` under `[account_env.extra-claude]` as `CLAUDE_CODE_OAUTH_TOKEN`. A
variable goes in `env` or in `[account_env.NAME]`, never in both.

## Step 3 — give each account its agents

Copy the agent or investigator of the first account, give it the new name and the new account, and keep everything else
(CLI, model, arguments, effort) the same:

```toml
[agents.extra-claude-1]
cli = "claude"
model = "sonnet"
account = "extra-claude"

[investigators.extra-inv-opus]
cli = "claude"
model = "opus"
account = "extra-claude"

[agents.extra-codex]
cli = "codex"
model = "..."          # the same model and arguments as std-codex
account = "extra-openai"
```

Then add the new agents wherever the first account's agents are listed:

- `[tiers] normal` (agents that take tasks and lead teams) or `[tiers] workers` (the pool for `delegate` requests);
- every other list of agent names you use, such as `[replacement] agents`.

The rules the daemon checks when it loads the file:

- every agent of an account is named `<owner>-…`;
- every account is named by at least one agent or investigator;
- an `[account_env.NAME]` needs its `[accounts.NAME]`.

A mistake is refused at load, and the error names the account or agent, never a value.

**Renaming an existing agent.** Giving the first account's agents an owner prefix (`codex-1` → `std-codex`) renames them.
Do it while the old name has no open task. A task, or a reviewer, still working under the old name keeps it: leave
the old entry in `agents.toml` until that task ends, then remove it. An agent whose `account` changes while its task is
open starts a new session at its next run (reason `account_changed`), because a session belongs to its login. The
limit reading kept under the old name stays in `state.json` until its window resets, but `agent status` no longer shows
it.

## Step 4 — restart the daemon

The daemon reads `agents.toml` once, at its start. A restart cuts the runs going; the daemon resumes them when it is up
again. To avoid the cut, restart when no run is going:

```sh
systemctl --user restart agent-daemon
```

## Step 5 — check

```sh
agent status --accounts
```

Every account has a line. A new account shows dashes until the first run of one of its agents ends:

```text
extra-claude: 5h —, 7d —
extra-openai: 5h —, 7d —
std-claude: 5h 12% (resets 18:30, read 3 min ago), 7d 28% (resets 2026-12-04 20:00, read 3 min ago)
std-openai: 5h —, 7d 41% (resets 2026-12-03 08:56, read 20 min ago)
```

- **Claude Code** readings come from its stream at the end of each run.
- **Codex** readings come from its session files under the account's `CODEX_HOME`. So a reading under the wrong account
  means the variable is wrong.

`agent status` writes the account in brackets after an agent that runs with one (`extra-codex [extra-openai]`).
`agent debug` lists each account with its owner, its agents and the names, never the values, of its variables.

## What the accounts change

- **`max_runs`** counts the runs of all agents and investigators of the account, over all teams. A task over the cap waits
  in the queue (`queued, waiting for account extra-claude (2/2 runs)`). It does not fail.
- **`hold_at`** stops new runs of the account when the newest reading of a window reaches it. The runs going finish, and
  queued tasks start by themselves when that window resets. You get one notification
  (`Account extra-claude is held until 15:30`). Without a reading an account is never held, so a new account is held
  only after its first run.
- **A refusal by the provider** (quota or rate limit) pauses only the refused account until the reset the provider
  named. Its agents are not picked meanwhile, and the other accounts, also of the same owner, go on.
- **Spread the agents.** Put agents of both accounts in `[tiers] normal`. Then a team does not have to wait on one
  subscription's limit.

## Removing an account

Remove its agents from every list and from `agents.toml` once they have no open task. Then remove `[accounts.NAME]`
and its `[account_env.NAME]`, restart the daemon, and log out in its directory
(`CLAUDE_CONFIG_DIR=... claude auth logout`, `CODEX_HOME=... codex logout`) before you delete that directory.

# Running `team-agents` in rootless Podman

Research baseline: `main` at `6ca5c019b` (08.12.2026) on Ubuntu 26.04.1 LTS, kernel `7.0.0-43-generic`,
systemd `259`, Podman `5.7.0` rootless (`runc`, cgroups v2, `systemd` cgroup manager, `netavark`/`pasta`,
`overlay`, `Linger=yes`, delegated user controllers `cpu memory pids`).

**Experiment hygiene (fixture-only inputs):** No live `AGENTS_HOME`, login directory, or `secrets.toml` was
mounted or read. Every build context was exported from git-tracked files into a temporary directory
(`TMP=$(mktemp -d /tmp/ta-research.XXXXXX); mkdir -p "$TMP/ctx"; git archive HEAD | tar -x -C "$TMP/ctx"`).
Runtime tests used synthetic directories under `$TMP` (`H="$TMP/home"`, `U="$TMP/userhome"`, mode `0700`)
with minimal invented `agents.toml` (`[binaries] agentbus = "/usr/local/bin/agentbus"`), dummy `0600`
`secrets.toml` (`github_token = "ghp_dummy_not_a_real_token_000000"`), dummy git repos/worktrees under
`$TMP`, isolated `QUADLET_UNIT_DIRS="$TMP/quadlet"`, and a dummy Podman secret (`ta-research-gh2`). All
`ta-research-*` containers, images, volumes, secrets, and `$TMP` directories were removed afterwards.

## 1. Image

### Findings and evidence

- **Base & pinned toolchains:** `docker.io/library/ubuntu:26.04` (`113 MB` pulled; pin by digest
  `ubuntu:26.04@sha256:...` in production) matches host glibc (`2.43`) and ships `git 2.53.0`, `gh 2.46.0`,
  `build-essential`, `ripgrep 15.1.0`, `jq 1.8.1`, `make`, `openssh-client`, `procps`, and `util-linux`.
  - **Rust:** `rust-toolchain.toml` pins `1.99.1` (`minimal`, `rustfmt`, `clippy`). Installing to
    `RUSTUP_HOME=/usr/local/rustup` and `CARGO_HOME=/usr/local/cargo` (`chmod -R a+rX`) lets any
    `--userns=keep-id` UID run `rustc`/`cargo` while redirecting runtime `CARGO_HOME` to a writable volume.
  - **Go:** `agentbus/go.mod` requires `>= 1.22`; prototype pins `go1.27.5` + SHA-256 (`https://go.dev/dl/?mode=json`).
  - **Node.js:** `make web-e2e` requires `>= 22`; instead of unversioned apt `nodejs`/`npm`, prototype downloads
    `node-v22.22.1-linux-x64.tar.xz` + SHA-256 (`https://nodejs.org/dist/v22.22.1/SHASUMS256.txt`) -> `node v22.22.1`, `npm 10.9.4`.
- **Agent CLIs:** On this host (`file -L`, `ldd`), all four are standalone native x86-64 binaries (glibc or
  static musl for `codex`) — none needs Node.js at runtime:
  - `claude` (`2.1.334`): binary + SHA-256 (`https://downloads.claude.ai/claude-code-releases/<ver>/manifest.json`).
  - `codex` (`0.166.0`): musl tarball + SHA-256 (`https://github.com/openai/codex/releases/tag/rust-v<ver>`).
  - `agy` (`1.5.26`): tarball + SHA-512 (`https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests/linux_amd64.json`).
  - `opencode` (`2.4.6`): tarball + SHA-256 (`https://github.com/anomalyco/opencode/releases/tag/v<ver>`).
- **Prototype build (`ta-research-app:proto`):** Built from `$TMP/ctx` (`podman build -t ta-research-app:proto
  "$TMP/ctx"`): cold build took **316 s (5m 16s)**. Final runtime image size is **3.11 GB** (`podman history`):
  `ubuntu:26.04` `113 MB` + apt tools `456 MB` + Go `257 MB` + Node `202 MB` + Rust `668 MB` +
  `agent`/`agent-web`/`agentbus` `84.2 MB` + 4 CLIs (`claude` `417 MB`, `codex` `319 MB`, `agy` `320 MB`,
  `opencode` `273 MB`) + `prompts/` `637 kB`.
- **Smoke test under `--userns=keep-id`:** Without `-e HOME="$U"`, Podman defaults `HOME=/` (read-only for
  UID 1001), breaking `opencode --version` (`PermissionDenied: /.local/share/opencode/log`). With
  `podman run --rm --userns=keep-id -e HOME="$U" -v "$U:$U:rw" --entrypoint bash localhost/ta-research-app:proto -lc ...`,
  all 12 tools ran cleanly (`agent 0.281.0`, `agent-web 0.141.0`, `agentbus`, `rustc 1.99.1`, `go1.27.5`,
  `node v22.22.1`, `npm 10.9.4`, `gh 2.46.0`, `claude 2.1.334`, `codex-cli 0.166.0`, `agy 1.5.26`,
  `opencode v2.4.6`). Note: `codex` warns if `CODEX_HOME` is under `/tmp`, so runtime `HOME` must be outside `/tmp`.
- **Prompts directory behavior (critical):** `agent daemon` accepts `--prompts-dir <DIR>`
  (`crates/agent/src/main.rs:560`, `crates/agent/src/commands/daemon.rs:72`, `crates/agent/src/daemon/mod.rs:324-330`)
  and otherwise reads `home.prompts_dir()` (`$AGENTS_HOME/prompts`, `crates/agent-runtime/src/store.rs:234`).
  Tested against fresh `$H` with **no** `$H/prompts`:
  - `podman run --rm --userns=keep-id -e HOME="$U" -e AGENTS_HOME="$H" -v "$U:$U:rw" -v "$H:$H:rw" -v "$H/secrets.toml:$H/secrets.toml:ro" localhost/ta-research-app:proto daemon`
    exited **`1`** (`harness/run/...: none of the candidate files exists`).
  - With default `CMD ["daemon", "--prompts-dir", "/usr/local/share/team-agents/prompts"]`, the daemon started
    cleanly (`prompts_in_home_exists=no`), and `podman exec -e AGENTS_HOME="$H" ta-research-d1 agent status`
    returned `no teams`.
  - **Two commands still hardcode `home.prompts_dir()`** (`$AGENTS_HOME/prompts`) and take no `--prompts-dir`:
    `agent guard` (`crates/agent/src/commands/guard.rs:554, 713`, run by commit hooks inside runs) and
    `agent checkpoints` (`crates/agent/src/main.rs:1202`). Keeping the image's prompts in lockstep with those
    commands requires either syncing `/usr/local/share/team-agents/prompts/` into `$AGENTS_HOME/prompts/` on
    container start/upgrade, or teaching `Home::prompts_dir()` to honor an `AGENTS_PROMPTS_DIR` env var.
- **CLI updates & cache isolation:** A writable CLI volume breaks pinning and risks silent mid-team breakage.
  Putting each CLI in its own stage (`cli-claude`, `cli-codex`, `cli-agy`, `cli-opencode`, each `FROM
  base-tools` with only its own `ARG`s) isolates build caches. Tested bumping `CODEX_VERSION` (`0.166.0` ->
  `0.176.0-alpha.44`) into `ta-research-app:proto-bump`: `base-tools`, `harness-build`, `cli-claude`,
  `cli-agy`, and `cli-opencode` all hit `--> Using cache`; only `cli-codex` downloaded and verified, finishing
  in **19 s**. Set `DISABLE_AUTOUPDATER=1` so CLIs do not self-update inside the container.

### Recommendation

Use a multi-stage `ubuntu:26.04` `Containerfile` with checksum-pinned Rust, Go, Node.js, and four per-CLI
stages, `/etc/gitconfig` wired to `gh auth git-credential`, and `prompts/` baked into
`/usr/local/share/team-agents/prompts/` passed via `CMD ["daemon", "--prompts-dir", "/usr/local/share/team-agents/prompts"]`.
To prevent `agent guard` and `agent checkpoints` from failing on fresh homes or drifting after upgrades, sync
`/usr/local/share/team-agents/prompts/` into `$AGENTS_HOME/prompts/` on daemon startup (entrypoint wrapper or
`ExecStartPre`), or add `AGENTS_PROMPTS_DIR` fallback in `Home::prompts_dir()`. Deliver updates by rebuilding.

### Prototype `Containerfile`

```dockerfile
# syntax=docker/dockerfile:1
ARG BASE_IMAGE=docker.io/library/ubuntu:26.04
ARG RUST_VERSION=1.99.1
ARG GO_VERSION=1.27.5
ARG GO_SHA256=174b28eaedab04ef98bf14ee72d24122d14f66fcde618c76028b61d9f88fff91
ARG NODE_VERSION=22.22.1
ARG NODE_SHA256=9a6bc82f9b491279147219f6a18add1e18424dce90d41d2a5fcd69d4924ba3aa
ARG CLAUDE_VERSION=2.1.334
ARG CLAUDE_SHA256=38f89b5acce0c658cd0145adb53b27bcd26fa046f068d858f2df98c9f0467b05
ARG CODEX_VERSION=0.166.0
ARG CODEX_SHA256=a0bf572d2f93f056c6712a6da348e96078dc84f3885fd7be67807ef389cb3978
ARG AGY_URL=https://storage.googleapis.com/antigravity-public/antigravity-cli/1.5.26-5842117080252416/linux-x64/cli_linux_x64.tar.gz
ARG AGY_SHA512=329e6075826b130477140cc53d19c51dc92336d417283902d33414a0bef4e3fbc9c504c93d8c3174ed5e2449d9378edffefbaeaca0c0a1c40a4b2fb74fb7fe81
ARG OPENCODE_VERSION=2.4.6
ARG OPENCODE_SHA256=fea03236fe825c9fcdebe879dc227d88031580656769fb38742ccdd7cce90fa9

FROM ${BASE_IMAGE} AS base-tools
ARG RUST_VERSION GO_VERSION GO_SHA256 NODE_VERSION NODE_SHA256
ENV DEBIAN_FRONTEND=noninteractive \
    RUSTUP_HOME=/usr/local/rustup \
    CARGO_HOME=/usr/local/cargo \
    PATH=/usr/local/cargo/bin:/usr/local/go/bin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
RUN apt-get update && apt-get install -y --no-install-recommends \
      bash build-essential ca-certificates curl gh git jq make \
      openssh-client pkg-config procps ripgrep tar util-linux xz-utils \
    && rm -rf /var/lib/apt/lists/* \
    && git config --system credential.https://github.com.helper '' \
    && git config --system --add credential.https://github.com.helper '!/usr/bin/gh auth git-credential'
RUN curl -fsSL -o /tmp/go.tgz "https://go.dev/dl/go${GO_VERSION}.linux-amd64.tar.gz" \
    && echo "${GO_SHA256}  /tmp/go.tgz" | sha256sum -c - \
    && tar -C /usr/local -xzf /tmp/go.tgz && rm -f /tmp/go.tgz
RUN curl -fsSL -o /tmp/node.tar.xz \
      "https://nodejs.org/dist/v${NODE_VERSION}/node-v${NODE_VERSION}-linux-x64.tar.xz" \
    && echo "${NODE_SHA256}  /tmp/node.tar.xz" | sha256sum -c - \
    && tar -C /usr/local --strip-components=1 -xJf /tmp/node.tar.xz && rm -f /tmp/node.tar.xz
RUN curl -fsSL https://sh.rustup.rs | sh -s -- -y --no-modify-path \
      --profile minimal --default-toolchain "${RUST_VERSION}" \
      --component rustfmt,clippy \
    && chmod -R a+rX "${RUSTUP_HOME}" "${CARGO_HOME}"

FROM base-tools AS harness-build
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p agent -p agent-web \
    && cd agentbus && go build -o /out/agentbus . \
    && install -D -m 0755 /src/target/release/agent /out/agent \
    && install -D -m 0755 /src/target/release/agent-web /out/agent-web

FROM base-tools AS cli-claude
ARG CLAUDE_VERSION CLAUDE_SHA256
RUN mkdir -p /out && curl -fsSL -o /out/claude \
      "https://downloads.claude.ai/claude-code-releases/${CLAUDE_VERSION}/linux-x64/claude" \
    && echo "${CLAUDE_SHA256}  /out/claude" | sha256sum -c - && chmod 0755 /out/claude

FROM base-tools AS cli-codex
ARG CODEX_VERSION CODEX_SHA256
RUN mkdir -p /out && curl -fsSL -o /tmp/codex.tgz \
      "https://github.com/openai/codex/releases/download/rust-v${CODEX_VERSION}/codex-x86_64-unknown-linux-musl.tar.gz" \
    && echo "${CODEX_SHA256}  /tmp/codex.tgz" | sha256sum -c - \
    && mkdir -p /tmp/codex && tar -C /tmp/codex -xzf /tmp/codex.tgz \
    && install -m 0755 "$(find /tmp/codex -type f -name 'codex*' | head -n 1)" /out/codex \
    && rm -rf /tmp/codex /tmp/codex.tgz

FROM base-tools AS cli-agy
ARG AGY_URL AGY_SHA512
RUN mkdir -p /out && curl -fsSL -o /tmp/agy.tgz "${AGY_URL}" \
    && echo "${AGY_SHA512}  /tmp/agy.tgz" | sha512sum -c - \
    && mkdir -p /tmp/agy && tar -C /tmp/agy -xzf /tmp/agy.tgz \
    && install -m 0755 "$(find /tmp/agy -type f -perm /111 | head -n 1)" /out/agy \
    && rm -rf /tmp/agy /tmp/agy.tgz

FROM base-tools AS cli-opencode
ARG OPENCODE_VERSION OPENCODE_SHA256
RUN mkdir -p /out && curl -fsSL -o /tmp/opencode.tgz \
      "https://github.com/anomalyco/opencode/releases/download/v${OPENCODE_VERSION}/opencode-linux-x64.tar.gz" \
    && echo "${OPENCODE_SHA256}  /tmp/opencode.tgz" | sha256sum -c - \
    && mkdir -p /tmp/opencode && tar -C /tmp/opencode -xzf /tmp/opencode.tgz \
    && install -m 0755 "$(find /tmp/opencode -type f -name 'opencode' | head -n 1)" /out/opencode \
    && rm -rf /tmp/opencode /tmp/opencode.tgz

FROM base-tools AS runtime
ENV DISABLE_AUTOUPDATER=1
COPY --from=harness-build /out/agent /out/agent-web /out/agentbus /usr/local/bin/
COPY --from=cli-claude /out/claude /usr/local/bin/claude
COPY --from=cli-codex /out/codex /usr/local/bin/codex
COPY --from=cli-agy /out/agy /usr/local/bin/agy
COPY --from=cli-opencode /out/opencode /usr/local/bin/opencode
COPY prompts/ /usr/local/share/team-agents/prompts/
ENTRYPOINT ["/usr/local/bin/agent"]
CMD ["daemon", "--prompts-dir", "/usr/local/share/team-agents/prompts"]
```

## 2. Start by the user's systemd (Quadlet)

### Findings and evidence

- **Generator & target grouping:** `/usr/lib/systemd/user-generators/podman-user-generator ->
  ../../../libexec/podman/quadlet` processes `.container`/`.volume` units in `~/.config/containers/systemd/`
  and **ignores `.target` files** (`podman-systemd.unit(5)`). Verified with
  `QUADLET_UNIT_DIRS="$TMP/quadlet" /usr/libexec/podman/quadlet --user --dryrun` containing
  `team-agents-daemon.container`, `team-agents-web.container`, `team-agents-cargo.volume`, and an adjacent
  `team-agents.target`: Quadlet generated only `team-agents-cargo-volume.service`,
  `team-agents-daemon.service`, and `team-agents-web.service`, emitting `PartOf=team-agents.target` and
  `WantedBy=team-agents.target` on both container services (and `After=team-agents-daemon.service` on web).
  Therefore `team-agents.target` must be installed as an ordinary systemd user unit at
  **`~/.config/systemd/user/team-agents.target`**:
  ```ini
  [Unit]
  Description=team-agents daemon and web dashboard
  Wants=team-agents-daemon.service team-agents-web.service

  [Install]
  WantedBy=default.target
  ```
  With `PartOf=team-agents.target` in `[Unit]` and `WantedBy=team-agents.target` in `[Install]` of both
  Quadlet `.container` files, `systemctl --user daemon-reload && systemctl --user enable --now
  team-agents.target` enables startup at boot (with `loginctl enable-linger "$USER"` once per host), and
  `stop`/`restart` of `team-agents.target` propagates to both services (`systemd.unit(5)`).
- **Two containers vs. one:** Ran `ta-research-daemon` and `ta-research-web` sharing temporary `$H`
  (`-v "$U:$U:rw" -v "$H:$H:rw" -v "$H/secrets.toml:$H/secrets.toml:ro"`). `podman exec ta-research-web agent status`
  talked to `agent.sock` across the container boundary (`no teams`), avoiding a PID-1 supervisor, letting the
  dashboard restart independently, and keeping repo/login mounts out of `agent-web`.
- **Loopback `:8787` gotcha (critical):** `agent-core` (`crates/agent-core/src/config/values.rs:657-679`)
  enforces `LoopbackAddr`, refusing `0.0.0.0:8787`. With default `pasta` and `-p 127.0.0.1:18787:18787`,
  in-container `curl` returned `200` while host `curl` failed (`Connection reset by peer`) because `pasta`
  forwards to container `eth0`/`tap0`, not `lo`. Adding **`Network=pasta:--host-lo-to-ns-lo`** (verified in
  `pasta --help`, `quadlet --user --dryrun`, and live `agent-web`) returned **HTTP `200`** from host
  `http://127.0.0.1:18787/` (`ss -tln`: `LISTEN 127.0.0.1:18787` only).
- **Stop timeout, restart, logs:** `config/systemd/agent-daemon.service` uses `TimeoutStopSec=60`. Set
  `StopTimeout=60` in `[Container]` (`podman-systemd.unit(5)`), `TimeoutStopSec=70`, `Restart=on-failure`,
  `RestartSec=5` in `[Service]`, and `LogDriver=journald` (`SyslogIdentifier=%N` -> `journalctl --user -u`).

### Recommendation

Install **two Quadlet containers + one volume** under `~/.config/containers/systemd/`
(`team-agents-daemon.container` with `StopTimeout=60`, `LogDriver=journald`; `team-agents-web.container` with
`Network=pasta:--host-lo-to-ns-lo`, `PublishPort=127.0.0.1:8787:8787`, `After=team-agents-daemon.service`;
both with `PartOf=team-agents.target` and `[Install] WantedBy=team-agents.target`) paired with an ordinary
`~/.config/systemd/user/team-agents.target` (`Wants=` both services, `WantedBy=default.target`), managed via
`systemctl --user enable --now team-agents.target`.

## 3. Data outside the container

### Findings and evidence

- **UID ownership and `secrets.toml`:** Mounted synthetic `$H` (`$TMP/home`) via
  `podman run -d --name ta-research-daemon --userns=keep-id -e HOME="$U" -e AGENTS_HOME="$H" -v "$U:$U:rw" -v "$H:$H:rw" -v "$H/secrets.toml:$H/secrets.toml:ro" ...`
  (host `secrets.toml` mode `0600`). Host `stat` showed `1001:1001 600 state.json`, `1001:1001 600 agent.sock`,
  `1001:1001 644 history.db`, `1001:1001 600 secrets.toml`. `agent-core` (`crates/agent-core/src/config/secrets.rs:204-209`)
  accepted `0600` under `:ro`; writing `secrets.toml` inside the container failed (`Read-only file system`).
- **What breaks when host and container paths differ:**
  1. **Git worktrees:** Bidirectional absolute paths in `<worktree>/.git` and `<repo>/.git/worktrees/<task>/gitdir`.
     Tested a synthetic repo+worktree under `$TMP` mounted at mismatched paths (`/work/repo` vs
     `/agents/worktrees/repo/task-1`): `git status` failed (`fatal: not a git repository: /tmp/.../repo/.git/worktrees/task-1`).
     Mounted at identical `$TMP/...` paths with `--userns=keep-id`, `git status` succeeded (`SAME_PATH_OK`,
     zero `safe.directory` warnings).
  2. **Persisted paths in `AGENTS_HOME`:** `state.json` stores `AbsolutePath`/`PathBuf` in `gate.log`,
     `question.file`, and `notice.file` (`crates/agent-core/src/state/{gate,question}.rs`, `state.rs:145`);
     `snapshot-checkouts/<repo>` stores absolute paths (`crates/agent-runtime/src/store.rs:244`).
  3. **CLI & config paths:** `agent run` sends `$PWD` over `agent.sock`; `[accounts.*.env]` (`CLAUDE_CONFIG_DIR`,
     `CODEX_HOME`) does not expand `~`; Claude Code keys sessions by encoded absolute worktree path; `file://`
     remotes require identical paths.

| Host path | Container path | Mode | Used by | Why |
|---|---|---|---|---|
| `%h/agents-rs` (`AGENTS_HOME`) | `%h/agents-rs` | `rw` | daemon, web | `state.json`, `history.db`, `agent.sock`, `tasks/`, `worktrees/`, `bus/` |
| `%h/agents-rs/secrets.toml` | `%h/agents-rs/secrets.toml` | `ro` | daemon, web | mode `0600`, prevents agents from modifying secrets |
| `%h/projects` (repo checkouts) | `%h/projects` | `rw` | daemon | shared `.git/worktrees/*` metadata and branches |
| `%h/.claude`, `%h/.codex`, `%h/.codex-*`, `%h/.gemini`, `%h/.config/opencode`, `%h/.local/share/opencode` | identical `%h/...` | `rw` | daemon | OAuth refresh token rotation, CLI sessions and logs |
| `%h/.config/gh` (optional) | `%h/.config/gh` | `ro` | daemon | alternative to Podman `Secret=` `GH_TOKEN` if using host `gh` login |
| `team-agents-cargo.volume` | `/var/cache/cargo` | `rw` | daemon | shared `CARGO_HOME` crate registry cache across rebuilds |

### Recommendation

Run with `UserNS=keep-id`, `Environment=HOME=%h`, `Environment=CARGO_HOME=/var/cache/cargo`, and **identical
host/container paths** (`%h/...:%h/...`). Mount `secrets.toml` `:ro` over `AGENTS_HOME`, and mount repo/login
directories `:rw` only in `team-agents-daemon.container` (not in `team-agents-web.container`).

## 4. Logins and Git/GitHub authentication

### Findings and evidence

Checked via `<cli> auth/login --help`, `docs/accounts.md`, `crates/agent-runtime/src/{github,git,process}.rs`,
`crates/agent-runtime/src/run/launch.rs:502-514`, `crates/agent/src/daemon/owner/rounds.rs:98,680`, and vendor docs:

- **Agent CLIs:**
  - `codex`: `codex login --device-auth` (or `--with-api-key`) works headlessly, writing `$CODEX_HOME/auth.json`.
  - `claude`: `claude auth login` -> `$CLAUDE_CONFIG_DIR/.credentials.json`, or `ANTHROPIC_API_KEY` / `CLAUDE_CODE_OAUTH_TOKEN` in `secrets.toml`.
  - `agy`: browser OAuth under `~/.gemini` (no D-Bus/`gnome-keyring` in container -> file-backed store, or `GEMINI_API_KEY` + `"modelProvider": "gemini"`).
  - `opencode`: API providers (`openrouter`, `deepinfra`) read `secrets.toml` (`[agent_env]`/`[account_env.*]`); OAuth writes `~/.local/share/opencode/auth.json`.
  - **Zero host CLI installs:** One-shot OAuth container sharing host loopback:
    `podman run --rm -it --network=host --userns=keep-id -e HOME="$HOME" -v "$HOME/.claude:$HOME/.claude:rw" --entrypoint claude localhost/team-agents auth login`
    (works with local browser or `ssh -L`).
- **`gh` and `git fetch`/`push` across BOTH processes (critical):**
  - **Daemon GitHub REST API** (`crates/agent/src/daemon/owner/rounds.rs:98`, `github.rs`) uses `github_token`
    from `secrets.toml` via `reqwest` (not `gh`).
  - **Daemon `git` commands** (`rounds.rs:680`, `git.rs:1876-1913`, `GIT_TERMINAL_PROMPT=0`) inherit the
    **daemon process environment** — they do **not** read `secrets.toml` `[agent_env]`.
  - **Model CLI runs** (`launch.rs:502-514`, `process.rs:326-332`) inherit the daemon process environment
    (minus `NOT_INHERITED`) and overlay `secrets.toml` `[agent_env]` / `[account_env.*]` (which are registered
    with `crates/agent-runtime/src/history/redact.rs:39-41`).
  - Verified inside `ta-research-app:proto` with `/etc/gitconfig` (`credential.https://github.com.helper=''`
    and `!/usr/bin/gh auth git-credential`) and `-e HOME="$U" -v "$U:$U:rw"` (empty `$U`, no `~/.config/gh`):
    - Without `GH_TOKEN`: `git credential fill` failed (`could not read Username for 'https://github.com':
      terminal prompts disabled`, exit **`128`**) — confirming `[agent_env]` alone cannot authenticate daemon `git`.
    - With Podman secret (`printf '%s' 'ghp_dummy_fixture_token_12345' | podman secret create ta-research-gh2 -`,
      `--secret ta-research-gh2,type=env,target=GH_TOKEN`, matching Quadlet `Secret=team-agents-gh-token,type=env,target=GH_TOKEN`
      verified in dry-run): `git credential fill` returned `username=x-access-token` and the dummy token (exit **`0`**).

### Recommendation

Mount login directories `:rw` at `%h/...` and offer a one-shot `--network=host` login command for initial
OAuth. Bake `credential.https://github.com.helper=!/usr/bin/gh auth git-credential` into `/etc/gitconfig`, and
deliver `GH_TOKEN` to the daemon via Quadlet `Secret=team-agents-gh-token,type=env,target=GH_TOKEN` (or a
`0600` `EnvironmentFile=`) so daemon `git fetch`/`push` works without `~/.config/gh`; keep top-level
`github_token` in `secrets.toml` for the daemon API, and put `GH_TOKEN` in `[agent_env]` (registers with
`history/redact.rs`; use a valid narrower token if runs should not inherit the push token — `Secret::try_from`
rejects empty values, so stripping `GH_TOKEN` needs child-env removal via `process.rs` `NOT_INHERITED`). For
SSH remotes, forward `$SSH_AUTH_SOCK` (`:ro` mount `[git] signing_key` for signing); `%h/.config/gh:ro` is an alternative.

## 5. Per-run limits (Layer D) and Landlock (Layer A)

### Findings and evidence

- **Layer D (`systemd-run --user --scope`):** Tested four setups on Podman 5.7.0 / systemd 259:
  1. Standard `--userns=keep-id`: `/sys/fs/cgroup` is read-only and no D-Bus user session exists — fails immediately.
  2. `--systemd=always --userns=keep-id` (`ta-research-systemd:proto`): exits `255` (`/sbin/init` as UID 1001).
  3. `--systemd=always --userns=keep-id --user=0`: boots, but `podman exec --user 1001 ... systemd-run --user --scope` fails (`$DBUS_SESSION_BUS_ADDRESS and $XDG_RUNTIME_DIR not defined`).
  4. `systemd-run --user --scope -p Delegate=yes -- podman run --systemd=always --cgroupns=private` (UID 0): `cgroup.controllers` shows `cpu memory pids`, yet `systemd-run --scope` fails (`Couldn't move process 56 to requested cgroup '/system.slice/run-p56-....scope': No such file or directory`).
- **Container cgroup v2 limits (verified fallback):** `podman run --userns=keep-id --memory=512m --cpus=2 --pids-limit=128` populated `/sys/fs/cgroup/memory.max=536870912`, `cpu.max=200000 100000`, `pids.max=128` (`cpu`, `memory`, `pids` are delegated by default on Ubuntu 26.04; `io` is not).
- **Layer A (Landlock):** `/usr/share/containers/seccomp.json` (lines 240–242) permits `landlock_{create_ruleset,add_rule,restrict_self}`. A C Landlock test inside `ta-research-app:proto` with default seccomp and `--userns=keep-id` returned `landlock_abi=8`, `open_allowed_fd=5`, `open_denied_fd=-1 denied_errno=13(EACCES)`.

### Recommendation

Do **not** run `systemd` inside the container. Use container-level cgroup v2 limits (`MemoryMax=`, `CPUQuota=`,
`TasksMax=` in `team-agents-daemon.container`) as the v1 fallback for Layer D, alongside the process-group
watchdog and optional per-run `setrlimit`. Keep Landlock (Layer A) enabled: it works with zero extra flags.

## 6. Builds and tests inside the container

### Findings and evidence

- **Cargo build benchmark:** Measured `cargo build --release -p agent --locked` on a clean checkout of
  `6ca5c019b` under `$TMP/bench` (NVMe `/dev/nvme0n1p2`), host vs. `ta-research-app:proto`
  (`-v "$TMP/bench:$TMP/bench:rw" -v ta-research-cargo-cache:/var/cache/cargo:rw`). The 32-core host was under
  heavy concurrent load (`uptime` `37.88, 53.94, 50.53`), driving high variance:

| Scenario (`cargo build --release -p agent --locked`) | Host | Container (`ta-research-app:proto`) |
|---|---|---|
| Cold `CARGO_HOME` + cold `target/` | `92.30 s` | `143.76 s` |
| Warm `CARGO_HOME` + cold `target/` | `93.49 s` | `175.18 s` (`99 s` for `agent` + `agent-web` in build stage) |
| Warm `target/` (no-op rebuild) | `0.20 s` | `0.84 s` (~0.6 s `podman run` startup) |
| Warm `target/` (`touch crates/agent/src/main.rs`) | `64.71 s` | `45.14 s` |

  Because cold/warm-cache builds were 52–82 s slower in the container while relink was 20 s faster under load
  38–54, **container I/O overhead remains undetermined (inconclusive)** and needs controlled repeated runs on a
  quiet host. Established: ~0.6 s `podman run` startup overhead, and a named `CARGO_HOME` volume avoids
  re-downloading crates across worktrees.
- **`tools/test-lock.sh` across the container boundary:** Tested with `TEST_LOCK_FILE="$TMP/lock/test.lck"`:
  1. Unmounted `/tmp` (default): host and container acquired simultaneously (`ACQUIRED_SEPARATELY`, exit `0`).
  2. Bind-mounted (`-v "$TMP/lock:$TMP/lock:rw"`): kernel `flock` blocked the container immediately (exit `75`).
  3. **PID-namespace failure:** `waiters()` checks `kill -0 "$pid"` and `group_cpu()` scans `/proc/[0-9]*/stat`.
     Host PIDs are invisible inside the container, so a container check deleted a live host waiter's queue file
     (`1 -> 0`) and saw `0` CPU ticks for the host holder, risking false stale-lock eviction.

### Recommendation

Run all agent builds and gates inside the **same** daemon container (shared PID namespace so
`/tmp/.make.command.lck` works unchanged). Do not share `/tmp/.make.command.lck` with the host; run manual
gates via `podman exec team-agents-daemon ...`.

## 7. Operations

### Findings and evidence

- **Restart after a merge:**
  - *Option A — rebuild image and restart target:* `podman build -t localhost/team-agents:latest .` (reuses
    `base-tools` and all four `cli-*` stages; recompiles `harness-build` in ~1.5–2 min, faster with
    `--mount=type=cache`), then `systemctl --user restart team-agents.target` (`PartOf=` restarts both
    containers). Because `agent daemon` uses `--prompts-dir /usr/local/share/team-agents/prompts` and container
    startup syncs `/usr/local/share/team-agents/prompts/` into `$AGENTS_HOME/prompts/` (for `agent guard` and
    `agent checkpoints`), binaries and prompts stay in lockstep.
  - *Option B — mount host binaries and build inside:* Faster relink (~45 s), but breaks image immutability
    and risks `prompts/` vs. binary catalog skew.
- **Migrating a running host daemon without losing state (procedure only — not executed):**
  1. Build `localhost/team-agents:latest`; ensure `loginctl enable-linger "$USER"`. Create the daemon GitHub
     token secret (`podman secret create team-agents-gh-token ...`) if using HTTPS `git push`.
  2. Install Quadlet units in `~/.config/containers/systemd/` (`team-agents-daemon.container`,
     `team-agents-web.container`, `team-agents-cargo.volume`) mounting the **exact same host paths**
     (`AGENTS_HOME`, project checkouts, login dirs `:rw`, `secrets.toml` `:ro`), and install
     `~/.config/systemd/user/team-agents.target` (`Wants=` both services, `WantedBy=default.target`).
  3. Back up `AGENTS_HOME/agents.toml`, then update `[binaries]` to `/usr/local/bin/{claude,codex,agy,opencode,agentbus}`
     and `agent_path` to `["/usr/local/cargo/bin", "/usr/local/go/bin", "/usr/local/bin", "/usr/bin", "/bin"]`.
  4. Stop host services cleanly (`systemctl --user stop agent-web.service agentlead.service` or
     `agent-daemon.service`) and confirm no `agent` process holds `daemon.lock` (`state.json` and SQLite WAL
     `history.db` quiescent).
  5. Copy `state.json`, `history.db*`, `bus/`, `prompts/`, and `agents.toml` to a timestamped backup outside
     `AGENTS_HOME`.
  6. Disable old host units (`systemctl --user disable agent-web.service agentlead.service`), keeping the unit
     files on disk for rollback.
  7. Start the containerized stack: `systemctl --user daemon-reload && systemctl --user enable --now
     team-agents.target`. The daemon reads baked prompts via `--prompts-dir /usr/local/share/team-agents/prompts`,
     and startup sync refreshes `$AGENTS_HOME/prompts` so `agent guard` and `agent checkpoints` match the new
     image. Verify `podman exec team-agents-daemon agent status`, `curl -fsS http://127.0.0.1:8787/`, and
     `journalctl --user -u team-agents-daemon -n 30`. Rollback: `systemctl --user disable --now
     team-agents.target`, restore `agents.toml` and `prompts/` backups, re-enable host units.

### Recommendation

Use **image rebuild + `systemctl --user restart team-agents.target`** after merges (with cache mounts in
`harness-build` and startup prompt sync to `$AGENTS_HOME/prompts`), and follow the 7-step same-path cutover.

## 8. Implementation plan

Each item is standalone, stays well under 800 changed lines, and is testable without real agent CLIs:

| Item | Scope & files | Est. lines | Verification without real CLIs |
|---|---|---|---|
| **1. Container image** | `Containerfile`, `.containerignore`, small entrypoint script syncing `/usr/local/share/team-agents/prompts/` into `$AGENTS_HOME/prompts` before `exec agent daemon --prompts-dir ...` (or `AGENTS_PROMPTS_DIR` fallback in `Home::prompts_dir()`), `Makefile` `container-build` target. Multi-stage `ubuntu:26.04` (digest-pinned) with SHA-pinned Rust/Go/Node, `/etc/gitconfig` (`gh auth git-credential`), four independent `cli-*` stages, and `--target harness-only` for CI. | ~220 | Build `--target harness-only`, mount fake CLIs from `crates/agent/tests/`, smoke-test `agent`/`agent-web`/`agentbus`/`rustc`/`go`/`node` under `--userns=keep-id`, verify fresh `AGENTS_HOME` startup without host `prompts/` + synced `prompts/` for `guard`/`checkpoints`, verify `git credential fill` with a dummy Podman secret. |
| **2. Quadlet units & render helper** | `config/quadlet/` templates (`team-agents-daemon.container`, `team-agents-web.container`, `team-agents-cargo.volume` with `PartOf=team-agents.target`, `WantedBy=team-agents.target`, `Secret=team-agents-gh-token,type=env,target=GH_TOKEN`, `Network=pasta:--host-lo-to-ns-lo`, `StopTimeout=60`, `UserNS=keep-id`, `LogDriver=journald`, cgroup limits), `config/systemd/team-agents.target` (installed to `~/.config/systemd/user/`), and a small install/render script. | ~280 | `QUADLET_UNIT_DIRS=<tmp> /usr/libexec/podman/quadlet --user --dryrun` (assert zero errors, `PartOf=team-agents.target`, `WantedBy=team-agents.target`, `pasta:--host-lo-to-ns-lo`, `Secret=`) + live two-container test on temp `AGENTS_HOME` asserting HTTP `200` on loopback and `agent status` via `agent.sock`. |
| **3. Container preflight check** | `agent container-check` subcommand (pure checks in `agent-core`, probes in `agent-runtime`/`agent`) verifying rootless Podman >= 5, `pasta --host-lo-to-ns-lo`, user linger, `AGENTS_HOME` & `secrets.toml` `0600`, daemon Git credential setup, `[web] listen` loopback, and `[binaries]` paths. | ~400 | Unit tests in `agent-core` + process tests in `crates/agent/tests/` using fake `podman`/`pasta`/`loginctl` fixtures in a temp `AGENTS_HOME`. |
| **4. Documentation** | `README.long.md` Podman install, `team-agents.target` setup, Podman secret / Git auth for daemon & runs, one-shot OAuth login, prompt sync, upgrade, migration, and caveats (`test-lock.sh`, Layer D fallback); `README.md` quick-start mention; `config/agents.example.toml` container binary-path comment. | ~320 | Existing config-template tests + `agent gate`. |

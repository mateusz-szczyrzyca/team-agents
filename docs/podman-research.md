# Running `team-agents` in rootless Podman

Research baseline: `main` at `6ca5c019b` (08.12.2026) on Ubuntu 26.04.1 LTS, kernel `7.0.0-43-generic`,
systemd `259`, Podman `5.7.0` rootless (`runc`, cgroups v2, `systemd` cgroup manager, `netavark`/`pasta`,
`overlay`, `Linger=yes`, delegated user controllers `cpu memory pids`). All experiments used temporary
directories and invented fixtures; no live `AGENTS_HOME`, login directory, or `secrets.toml` was mounted or
read, and all research containers/images (`ta-research-*`) were removed afterwards.

## 1. Image

### Findings and evidence

- **Base image:** `docker.io/library/ubuntu:26.04` (`113 MB` pulled) matches the host glibc (`2.43`) and ships
  `nodejs 22.22.1` (satisfying `make web-e2e`'s Node ≥ 22 requirement without third-party repos), `git 2.53.0`,
  `gh 2.46.0`, `build-essential`, `ripgrep 15.1.0`, `jq 1.8.1`, `make`, `openssh-client`, `procps`, and
  `util-linux`.
- **Toolchains:** `rust-toolchain.toml` pins `1.99.1` (`minimal` profile, `rustfmt`, `clippy`); `agentbus/go.mod`
  requires Go `>= 1.22` (prototype pins `go1.27.5` verified by SHA-256 from `https://go.dev/dl/?mode=json`).
  Installing Rust to `RUSTUP_HOME=/usr/local/rustup` and `CARGO_HOME=/usr/local/cargo` with `chmod -R a+rX`
  lets any `--userns=keep-id` UID execute `rustc`/`cargo` while keeping `CARGO_HOME` pointed at a writable
  cache volume at runtime.
- **Agent CLIs:** On this host (`file -L`, `ldd`), all four CLIs are standalone native x86-64 binaries linking
  only core glibc (or static musl for `codex`) — none requires Node.js at runtime:
  - `claude` (`2.1.334`, `398 MB`): direct binary + SHA-256 at `https://downloads.claude.ai/claude-code-releases/<ver>/manifest.json`.
  - `codex` (`0.166.0`, `305 MB`): static musl tarball + GitHub release SHA-256 at `https://github.com/openai/codex/releases/tag/rust-v<ver>`.
  - `agy` (`1.5.26`, `306 MB`): tarball + SHA-512 from `https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests/linux_amd64.json`.
  - `opencode` (`2.4.6`, `230 MB`): tarball + GitHub release SHA-256 at `https://github.com/anomalyco/opencode/releases/tag/v<ver>`.
- **Prototype build (`ta-research-app:proto`):** Cold build of the multi-stage `Containerfile` below took
  **298 s (4m 58s)** (`cargo build --release --locked -p agent -p agent-web` was `99 s`). Final runtime image
  size is **3.2 GB** (`podman history`): `ubuntu:26.04` `113 MB` + apt tools `743 MB` + Go `257 MB` + Rust
  `668 MB` + `agent`/`agent-web`/`agentbus` `84.2 MB` + 4 CLIs `1.33 GB` + `prompts/` `637 kB`.
- **Smoke test under `--userns=keep-id`:** Without `-e HOME=<writable-dir>`, Podman defaults `HOME=/` (read-only
  for UID 1001), causing `opencode --version` to fail (`PermissionDenied: /.local/share/opencode/log`) and
  `codex --version` to warn. With a writable non-`/tmp` `HOME` (note: `codex` warns if `CODEX_HOME` is under
  `/tmp`), all 12 tools (`agent 0.281.0`, `agent-web 0.141.0`, `agentbus`, `rustc 1.99.1`, `cargo 1.99.1`,
  `go1.27.5`, `node v22.22.1`, `gh 2.46.0`, `claude 2.1.334`, `codex`, `agy 1.5.26`, `opencode v2.4.6`) ran
  cleanly.
- **CLI updates (rebuild vs. volume):** A writable CLI volume allows in-place self-updates, but breaks pinning
  and risks silent breakage mid-team. Because each CLI sits in its own layer in stage `clis`, bumping one `ARG`
  reuses `base-tools` and `harness-build` and only re-fetches that CLI (~15–30 s). Set `DISABLE_AUTOUPDATER=1`
  so CLIs do not attempt self-updates inside the container.

### Recommendation

Use a multi-stage `ubuntu:26.04` `Containerfile` with checksum-pinned toolchains and CLIs baked into
`/usr/local/bin/`, `prompts/` baked into `/usr/local/share/team-agents/prompts/`, and updates delivered by
rebuilding the image.

### Prototype `Containerfile`

```dockerfile
# syntax=docker/dockerfile:1
ARG BASE_IMAGE=docker.io/library/ubuntu:26.04
ARG RUST_VERSION=1.99.1
ARG GO_VERSION=1.27.5
ARG GO_SHA256=174b28eaedab04ef98bf14ee72d24122d14f66fcde618c76028b61d9f88fff91
ARG CLAUDE_VERSION=2.1.334
ARG CLAUDE_SHA256=38f89b5acce0c658cd0145adb53b27bcd26fa046f068d858f2df98c9f0467b05
ARG CODEX_VERSION=0.166.0
ARG CODEX_SHA256=a0bf572d2f93f056c6712a6da348e96078dc84f3885fd7be67807ef389cb3978
ARG AGY_URL=https://storage.googleapis.com/antigravity-public/antigravity-cli/1.5.26-5842117080252416/linux-x64/cli_linux_x64.tar.gz
ARG AGY_SHA512=329e6075826b130477140cc53d19c51dc92336d417283902d33414a0bef4e3fbc9c504c93d8c3174ed5e2449d9378edffefbaeaca0c0a1c40a4b2fb74fb7fe81
ARG OPENCODE_VERSION=2.4.6
ARG OPENCODE_SHA256=fea03236fe825c9fcdebe879dc227d88031580656769fb38742ccdd7cce90fa9

FROM ${BASE_IMAGE} AS base-tools
ARG RUST_VERSION GO_VERSION GO_SHA256
ENV DEBIAN_FRONTEND=noninteractive \
    RUSTUP_HOME=/usr/local/rustup \
    CARGO_HOME=/usr/local/cargo \
    PATH=/usr/local/cargo/bin:/usr/local/go/bin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
RUN apt-get update && apt-get install -y --no-install-recommends \
      bash build-essential ca-certificates curl gh git jq make \
      nodejs npm openssh-client pkg-config procps ripgrep tar util-linux xz-utils \
    && rm -rf /var/lib/apt/lists/*
RUN curl -fsSL -o /tmp/go.tgz "https://go.dev/dl/go${GO_VERSION}.linux-amd64.tar.gz" \
    && echo "${GO_SHA256}  /tmp/go.tgz" | sha256sum -c - \
    && tar -C /usr/local -xzf /tmp/go.tgz && rm -f /tmp/go.tgz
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

FROM base-tools AS clis
ARG CLAUDE_VERSION CLAUDE_SHA256 CODEX_VERSION CODEX_SHA256 AGY_URL AGY_SHA512 OPENCODE_VERSION OPENCODE_SHA256
RUN mkdir -p /out
RUN curl -fsSL -o /out/claude \
      "https://downloads.claude.ai/claude-code-releases/${CLAUDE_VERSION}/linux-x64/claude" \
    && echo "${CLAUDE_SHA256}  /out/claude" | sha256sum -c - && chmod 0755 /out/claude
RUN curl -fsSL -o /tmp/codex.tgz \
      "https://github.com/openai/codex/releases/download/rust-v${CODEX_VERSION}/codex-x86_64-unknown-linux-musl.tar.gz" \
    && echo "${CODEX_SHA256}  /tmp/codex.tgz" | sha256sum -c - \
    && mkdir -p /tmp/codex && tar -C /tmp/codex -xzf /tmp/codex.tgz \
    && install -m 0755 "$(find /tmp/codex -type f -name 'codex*' | head -n 1)" /out/codex \
    && rm -rf /tmp/codex /tmp/codex.tgz
RUN curl -fsSL -o /tmp/agy.tgz "${AGY_URL}" \
    && echo "${AGY_SHA512}  /tmp/agy.tgz" | sha512sum -c - \
    && mkdir -p /tmp/agy && tar -C /tmp/agy -xzf /tmp/agy.tgz \
    && install -m 0755 "$(find /tmp/agy -type f -perm /111 | head -n 1)" /out/agy \
    && rm -rf /tmp/agy /tmp/agy.tgz
RUN curl -fsSL -o /tmp/opencode.tgz \
      "https://github.com/anomalyco/opencode/releases/download/v${OPENCODE_VERSION}/opencode-linux-x64.tar.gz" \
    && echo "${OPENCODE_SHA256}  /tmp/opencode.tgz" | sha256sum -c - \
    && mkdir -p /tmp/opencode && tar -C /tmp/opencode -xzf /tmp/opencode.tgz \
    && install -m 0755 "$(find /tmp/opencode -type f -name 'opencode' | head -n 1)" /out/opencode \
    && rm -rf /tmp/opencode /tmp/opencode.tgz

FROM base-tools AS runtime
ENV DISABLE_AUTOUPDATER=1
COPY --from=harness-build /out/agent /out/agent-web /out/agentbus /usr/local/bin/
COPY --from=clis /out/claude /out/codex /out/agy /out/opencode /usr/local/bin/
COPY prompts/ /usr/local/share/team-agents/prompts/
ENTRYPOINT ["/usr/local/bin/agent"]
CMD ["daemon"]
```

## 2. Start by the user's systemd (Quadlet)

### Findings and evidence

- **Generator:** `/usr/lib/systemd/user-generators/podman-user-generator -> ../../../libexec/podman/quadlet`
  reads `~/.config/containers/systemd/*.{container,volume}`. Verified with
  `QUADLET_UNIT_DIRS=<tmp> /usr/libexec/podman/quadlet --user --dryrun`.
- **Two containers vs. one:** Tested running `agent daemon` (`ta-research-daemon`) and `agent-web serve`
  (`ta-research-web`) in two separate containers sharing a temp `AGENTS_HOME`. `podman exec ta-research-web
  agent status` talked to `agent.sock` across the container boundary and returned `no teams`. Two containers
  avoid a multi-process PID-1 supervisor, let the dashboard restart independently, and give `agent-web` a
  smaller blast radius (no project repo or login mounts).
- **Loopback `:8787` gotcha (critical):** `agent-core` (`crates/agent-core/src/config/values.rs:657-679`)
  enforces `LoopbackAddr`, refusing `0.0.0.0:8787`. With default Podman `pasta` and
  `-p 127.0.0.1:18787:18787`, `curl` inside the container returned `200`, while host `curl` failed with
  `curl: (56) Recv failure: Connection reset by peer` because `pasta` forwards to container `eth0`/`tap0`,
  not container `lo`. Adding **`Network=pasta:--host-lo-to-ns-lo`** (verified in `pasta --help`,
  `quadlet --user --dryrun`, and live test with `agent-web`) returned **HTTP `200`** from host
  `http://127.0.0.1:18787/` with `ss -tln` showing `LISTEN 127.0.0.1:18787` only — keeping full network
  namespace isolation and preserving `LoopbackAddr` unchanged.
- **Stop timeout, restart, logs:** `config/systemd/agent-daemon.service` gives `TimeoutStopSec=60` so active
  runs stop cleanly. Quadlet's `podman rm -f` defaults to 10 s unless `StopTimeout=60` is set in `[Container]`
  (`podman-systemd.unit(5)`), paired with `TimeoutStopSec=70`, `Restart=on-failure`, `RestartSec=5` in
  `[Service]`. Setting `LogDriver=journald` routes stdout/stderr directly to `journalctl --user -u <unit>`
  (Quadlet emits `SyslogIdentifier=%N`).
- **Enabling Quadlet units:** Per `podman-systemd.unit(5)` ("Enabling unit files"), generated units are
  transient, so `systemctl --user enable` fails on them. Instead, `[Install] WantedBy=default.target` inside
  the `.container` file auto-enables on `systemctl --user daemon-reload`, after which
  `systemctl --user start team-agents.target` starts both units (with `loginctl enable-linger "$USER"` once per
  host).

### Recommendation

Run **two Quadlet containers** from the same image — `team-agents-daemon.container` (`StopTimeout=60`,
`LogDriver=journald`) and `team-agents-web.container` (`Network=pasta:--host-lo-to-ns-lo`,
`PublishPort=127.0.0.1:8787:8787`) — plus `team-agents-cargo.volume`, grouped under a user `team-agents.target`
so one `systemctl --user start team-agents.target` manages both.

## 3. Data outside the container

### Findings and evidence

- **UID ownership and `secrets.toml`:** Tested `ta-research-daemon` with `--userns=keep-id`,
  `-v "$H:$H:rw"`, and `-v "$H/secrets.toml:$H/secrets.toml:ro"` (host mode `0600`). Host `stat` showed
  `1001:1001 600 state.json`, `1001:1001 600 agent.sock`, `1001:1001 644 history.db`, `1001:1001 600
  secrets.toml`. `agent-core` (`crates/agent-core/src/config/secrets.rs:204-209`) accepted `0600` under `:ro`,
  and writing to `secrets.toml` from inside the container failed with `Read-only file system`.
- **What breaks when host and container paths differ:**
  1. **Git worktrees:** Bidirectional absolute paths in `<worktree>/.git` (`gitdir: /host/repo/.git/worktrees/<task>`)
     and `<repo>/.git/worktrees/<task>/gitdir`. Tested mounting a worktree at `/agents/worktrees/repo/task-1`
     while the repo was `/work/repo`: `git status` failed with `fatal: not a git repository: /tmp/.../repo/.git/worktrees/task-1`.
     With identical mount paths, `git status` succeeded (`SAME_PATH_OK`, zero `safe.directory` warnings under
     `--userns=keep-id`).
  2. **Persisted paths in `AGENTS_HOME`:** `state.json` stores `AbsolutePath`/`PathBuf` in `gate.log`,
     `question.file`, and `notice.file` (`crates/agent-core/src/state/{gate,question}.rs`, `state.rs:145`);
     `snapshot-checkouts/<repo>` stores the checkout's absolute path (`crates/agent-runtime/src/store.rs:244`).
  3. **CLI & config paths:** `agent run` sends `$PWD` as `checkout` over `agent.sock`; `agents.toml`
     `[accounts.*.env]` (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`) does not expand `~`; CLI session stores (e.g.
     Claude Code's `~/.claude/projects/<encoded-worktree>`) key sessions by absolute worktree path; local
     `file://` git remotes require the same path inside and outside.

| Host path | Container path | Mode | Used by | Why |
|---|---|---|---|---|
| `%h/agents-rs` (`AGENTS_HOME`) | `%h/agents-rs` | `rw` | daemon, web | `state.json`, `history.db`, `agent.sock`, `tasks/`, `worktrees/`, `bus/` |
| `%h/agents-rs/secrets.toml` | `%h/agents-rs/secrets.toml` | `ro` | daemon, web | mode `0600`, prevents agents from modifying secrets |
| `%h/projects` (repo checkouts) | `%h/projects` | `rw` | daemon | shared `.git/worktrees/*` metadata and branches |
| `%h/.claude`, `%h/.codex`, `%h/.codex-*`, `%h/.gemini`, `%h/.config/opencode`, `%h/.local/share/opencode` | identical `%h/...` | `rw` | daemon | OAuth refresh token rotation, CLI sessions and logs |
| `%h/.config/gh` (optional) | `%h/.config/gh` | `ro` | daemon | if using host `gh` login instead of `GH_TOKEN` |
| `team-agents-cargo.volume` | `/var/cache/cargo` | `rw` | daemon | shared `CARGO_HOME` crate registry cache across rebuilds |

### Recommendation

Always run with `UserNS=keep-id`, `Environment=HOME=%h`, `Environment=CARGO_HOME=/var/cache/cargo`, and
**identical host and container mount paths** (`%h/...:%h/...`). Mount `secrets.toml` `:ro` over the `AGENTS_HOME`
mount and mount login directories `:rw` only in the daemon container (not in `agent-web`).

## 4. Logins and Git/GitHub authentication

### Findings and evidence

Checked via `<cli> auth/login --help`, `docs/accounts.md`, `crates/agent-runtime/src/{github,git}.rs`, and
vendor docs (`code.claude.com`, `github.com/openai/codex`, `antigravity.google`):

- **`codex`:** `codex login --device-auth` (also `--with-api-key`, `--with-access-token`) prints a URL and
  device code — works inside any headless container with no localhost callback, writing `$CODEX_HOME/auth.json`.
- **`claude`:** `claude auth login` uses browser OAuth (localhost callback or copy-paste code) writing
  `$CLAUDE_CONFIG_DIR/.credentials.json`; API/token billing works via `ANTHROPIC_API_KEY` or
  `CLAUDE_CODE_OAUTH_TOKEN` in `secrets.toml`.
- **`agy`:** Browser OAuth writes under `~/.gemini`. Without a D-Bus session / `gnome-keyring` inside a
  container, `agy` cannot use FreeDesktop Secret Service and must rely on file-backed credentials under
  `~/.gemini` (or `GEMINI_API_KEY` + `"modelProvider": "gemini"` in `~/.gemini/antigravity-cli/settings.json`).
- **`opencode`:** API providers (`openrouter`, `deepinfra`) need no interactive login — keys live in
  `secrets.toml` (`[agent_env]` / `[account_env.*]`). OAuth integrations use `opencode auth login` / `import`
  writing `~/.local/share/opencode/auth.json`.
- **Zero host CLI installs:** For browser-OAuth CLIs (`claude`, `agy`), a one-shot helper
  `podman run --rm -it --network=host --userns=keep-id -e HOME="$HOME" -v "$HOME/.claude:$HOME/.claude:rw" --entrypoint claude localhost/team-agents auth login`
  reaches a local or SSH-forwarded (`ssh -L`) browser callback without installing any CLI on the host. Existing
  host login directories can also be mounted directly `:rw`.
- **`gh` and `git push`:** The daemon's GitHub REST calls (`crates/agent-runtime/src/github.rs`) use `reqwest`
  with `github_token` from `secrets.toml` directly — not `gh`. `gh` is only needed by agents (or one legacy
  briefing prompt) and reads `GH_TOKEN` from `secrets.toml` `[agent_env]` (no interactive login needed).
  `git push`/`fetch` (`crates/agent-runtime/src/git.rs`, `GIT_TERMINAL_PROMPT=0`) uses ambient git credentials:
  either HTTPS remotes with `gh auth git-credential` backed by `GH_TOKEN`, or SSH remotes via a bind-mounted
  `$SSH_AUTH_SOCK` (and `:ro` mount of `[git] signing_key` if commit signing is enabled).

### Recommendation

Mount login directories `:rw` at identical `%h/...` paths and provide a one-shot `podman run --network=host`
login command for initial OAuth setup. Authenticate `git push` over HTTPS via `gh auth git-credential` +
`GH_TOKEN` (avoiding private SSH keys inside the container), or forward `$SSH_AUTH_SOCK` for SSH remotes.

## 5. Per-run limits (Layer D) and Landlock (Layer A)

### Findings and evidence

- **Layer D (`systemd-run --user --scope`):** Tested four configurations on Podman 5.7.0 / systemd 259:
  1. Standard rootless container (`--userns=keep-id`): `/sys/fs/cgroup` is mounted read-only (`mkdir: Read-only
     file system`) and there is no D-Bus user session — `systemd-run --user --scope` fails immediately.
  2. `--systemd=always --userns=keep-id` (`ta-research-systemd:proto` with `systemd` + `dbus`): container
     exits immediately (`exit=255`) because `/sbin/init` runs as UID 1001 instead of UID 0.
  3. `--systemd=always --userns=keep-id --user=0`: PID 1 boots, but `podman exec --user 1001 ... systemd-run
     --user --scope` fails (`Failed to connect to user scope bus via local transport: $DBUS_SESSION_BUS_ADDRESS
     and $XDG_RUNTIME_DIR not defined`).
  4. `systemd-run --user --scope -p Delegate=yes -- podman run --systemd=always --cgroupns=private` (UID 0, no
     `keep-id`): `cgroup.controllers` shows `cpu memory pids`, yet `systemd-run --scope` fails
     (`Couldn't move process 56 to requested cgroup '/system.slice/run-p56-....scope': No such file or
     directory`).
- **Container-level cgroup v2 limits (verified fallback):** Running
  `podman run --userns=keep-id --memory=512m --cpus=2 --pids-limit=128` populated `/sys/fs/cgroup/memory.max`
  = `536870912`, `cpu.max` = `200000 100000`, `pids.max` = `128`. On Ubuntu 26.04, `cpu`, `memory`, and `pids`
  are delegated to `user@.service` by default (`io` is not).
- **Layer A (Landlock):** `/usr/share/containers/seccomp.json` (lines 240–242) already permits
  `landlock_create_ruleset`, `landlock_add_rule`, and `landlock_restrict_self`. Compiled and ran a C Landlock
  test inside `ta-research-app:proto` with default seccomp and `--userns=keep-id`:
  `landlock_abi=8`, `open_allowed_fd=5`, `open_denied_fd=-1 denied_errno=13(EACCES)`.

### Recommendation

- **Do not** run `systemd` inside the container (`--systemd=always` breaks `--userns=keep-id`, adds attack
  surface, and still fails `systemd-run --user --scope`).
- Use **container-level cgroup v2 limits** (`MemoryMax=`, `CPUQuota=`, `TasksMax=` in the daemon Quadlet unit)
  as the v1 fallback for Layer D, paired with the existing process-group watchdog and optional per-run
  `setrlimit`. If hard per-run cgroup isolation is required later under Podman, spawn ephemeral sibling
  containers per run (separate design, since mounting `podman.sock` carries host-user trust implications).
- Keep **Landlock (Layer A)** enabled inside the container: it works out of the box with zero extra flags.

## 6. Builds and tests inside the container

### Findings and evidence

- **Cargo build benchmark:** Measured `cargo build --release -p agent --locked` on commit `6ca5c019b`,
  on the same NVMe filesystem (`/dev/nvme0n1p2`), comparing host vs. `ta-research-app:proto` with a Podman
  named volume (`ta-research-cargo-cache`) for `CARGO_HOME`. Note: this 32-core host was under heavy concurrent
  agent load during the run (`uptime` load average `37.88, 53.94, 50.53`), which drove run-to-run variance:

| Scenario (`cargo build --release -p agent --locked`) | Host | Container (`ta-research-app:proto`) |
|---|---|---|
| Cold `CARGO_HOME` + cold `target/` | `92.30 s` | `143.76 s` |
| Warm `CARGO_HOME` + cold `target/` | `93.49 s` | `175.18 s` (note: `99 s` for `agent` + `agent-web` in build stage) |
| Warm `target/` (no-op rebuild) | `0.20 s` | `0.84 s` (~0.6 s `podman run` startup) |
| Warm `target/` (`touch crates/agent/src/main.rs`) | `64.71 s` | `45.14 s` |

  Native bind-mount + overlay I/O adds negligible overhead once the container is running; sharing one named
  `CARGO_HOME` volume avoids re-downloading crates across worktrees.
- **`tools/test-lock.sh` across the container boundary:** Tested with an isolated `TEST_LOCK_FILE`:
  1. **Unmounted `/tmp` (default):** Host and container acquired the lock simultaneously (`ACQUIRED_SEPARATELY`,
     exit `0`) — no mutual exclusion across the boundary.
  2. **Bind-mounted lock directory:** Kernel `flock` blocked the container immediately with exit `75`
     (`another tests are running now`).
  3. **PID-namespace failure:** `waiters()` checks `kill -0 "$pid"` on queue files (`<ns>-<pid>`), and
     `group_cpu()` scans `/proc/[0-9]*/stat` for the holder's `pgid`. Because host PIDs are invisible inside
     the container's PID namespace, **a container check deleted a live host waiter's queue file** (1 → 0 files),
     and host PGIDs appeared invisible (`0` CPU ticks), risking false stale-holder classification while
     `kill -TERM -- "-$pg"` cannot signal the host group (or could hit a colliding container PID).

### Recommendation

Run all agent builds and gates inside the **same** daemon container (so all agents share one PID namespace and
`/tmp/.make.command.lck` works unchanged). Do not share `/tmp/.make.command.lck` between host and container; if
the human runs a gate manually while the container is active, run it via `podman exec team-agents-daemon ...`.

## 7. Operations

### Findings and evidence

- **Restart after a merge:**
  - *Option A — rebuild image and restart units:* `podman build -t localhost/team-agents:latest .` (reuses
    `base-tools` and `clis` layers; recompiles `harness-build` in ~1.5–2 min, faster with BuildKit/Podman
    `--mount=type=cache` for cargo registry/target), then `systemctl --user restart team-agents-daemon
    team-agents-web`. Guarantees `agent`, `agent-web`, `agentbus`, and `/usr/local/share/team-agents/prompts`
    stay in lockstep.
  - *Option B — mount a host binary dir and build inside:* Faster incremental relink (~45 s), but breaks image
    immutability and risks `prompts/` vs. binary catalog skew.
- **Migrating a running host daemon without losing state (procedure only — not executed):**
  1. Build `localhost/team-agents:latest`; ensure `loginctl enable-linger "$USER"`.
  2. Install Quadlet files under `~/.config/containers/systemd/` mounting the **exact same host paths**
     (`AGENTS_HOME`, project checkouts, login dirs `:rw`, `secrets.toml` `:ro`).
  3. Back up `AGENTS_HOME/agents.toml`, then update `[binaries]` to `/usr/local/bin/{claude,codex,agy,opencode,agentbus}`
     and `agent_path` to `["/usr/local/cargo/bin", "/usr/local/go/bin", "/usr/local/bin", "/usr/bin", "/bin"]`.
  4. Stop host services cleanly: `systemctl --user stop agent-web.service agentlead.service` (or
     `agent-daemon.service`). Verify no `agent` process holds `daemon.lock` so `state.json` and `history.db`
     (SQLite WAL) are quiescent.
  5. Copy `state.json`, `history.db*`, `bus/`, and `agents.toml` to a timestamped backup directory outside
     `AGENTS_HOME`.
  6. Disable old host units (`systemctl --user disable agent-web.service agentlead.service`), keeping the unit
     files on disk for rollback.
  7. Start the Quadlet stack: `systemctl --user daemon-reload && systemctl --user start team-agents.target`.
     Verify `podman exec team-agents-daemon agent status`, `curl -fsS http://127.0.0.1:8787/`, and
     `journalctl --user -u team-agents-daemon -n 30`. Interrupted runs resume per `[restart] session`, and
     existing worktrees work unchanged because all paths match. Rollback: stop `team-agents.target`, restore
     `agents.toml` backup, and re-enable the host units.

### Recommendation

Use **image rebuild + `systemctl --user restart`** for upgrades after merges (with BuildKit/Podman cache mounts
in `harness-build` to keep rebuilds fast), and follow the 7-step same-path cutover for migrating existing hosts.

## 8. Implementation plan

Each item is standalone, stays well under 800 changed lines, and is testable without real agent CLIs:

| Item | Scope & files | Est. lines | Verification without real CLIs |
|---|---|---|---|
| **1. Container image** | `Containerfile`, `.containerignore`, `Makefile` `container-build` target. Multi-stage `ubuntu:26.04` image with pinned toolchains/CLIs and `--build-arg INSTALL_CLIS=false` (or `--target harness-only`) for CI/testing without downloading 1.3 GB of CLIs. | ~180 | Build with `INSTALL_CLIS=false`, mount fake CLIs from `crates/agent/tests/`, smoke-test `agent`/`agent-web`/`agentbus`/`rustc`/`go`/`node` under `--userns=keep-id` + `:ro` `0600` `secrets.toml`. |
| **2. Quadlet units & render helper** | `config/quadlet/` templates (`team-agents-daemon.container`, `team-agents-web.container`, `team-agents-cargo.volume`, `team-agents.target`) with `Network=pasta:--host-lo-to-ns-lo`, `StopTimeout=60`, `UserNS=keep-id`, `LogDriver=journald`, cgroup limits, plus a small install/render script for user-specific repo/login mounts. | ~250 | `QUADLET_UNIT_DIRS=<tmp> /usr/libexec/podman/quadlet --user --dryrun` (assert zero errors and expected flags) + live two-container test on temp `AGENTS_HOME` asserting HTTP `200` on loopback and `agent status` via `agent.sock`. |
| **3. Container preflight check** | `agent container-check` subcommand (pure checks in `agent-core`, probes in `agent-runtime`/`agent`) verifying rootless Podman ≥ 5, `pasta --host-lo-to-ns-lo`, user linger, `AGENTS_HOME` & `secrets.toml` `0600`, `[web] listen` loopback, and `[binaries]` paths. | ~400 | Unit tests in `agent-core` + process tests in `crates/agent/tests/` using fake `podman`/`pasta`/`loginctl` fixtures in a temp `AGENTS_HOME`. |
| **4. Documentation** | `README.long.md` Podman install, one-shot OAuth login, upgrade, migration, and caveats (`test-lock.sh`, Layer D fallback); `README.md` quick-start mention; `config/agents.example.toml` container binary-path comment. | ~300 | Existing config-template tests + `agent gate`. |

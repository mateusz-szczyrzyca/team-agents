//! End-to-end process tests for Landlock sandboxing through the real `agent` daemon, `agent sandbox-exec`,
//! `agent guard-commit`, `agent gate`, `agent _board_done_check`, `agent _delegation-check`, `agent status <task>`,
//! `agent debug`, and `agentbus`.
//!
//! Runs in temporary directories without root. On kernels without the required Landlock support, tests assert the
//! documented refusal or reduced-protection status line based on `probe_kernel()`, never skipping silently.

#[cfg(test)]
mod sandbox_run_process {
    use std::collections::BTreeMap;
    use std::fmt::Write as _;
    use std::num::NonZeroUsize;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Output, Stdio};
    use std::str::FromStr;
    use std::sync::{Arc, OnceLock};
    use std::time::{Duration, Instant};

    use agent_core::cli::{RunMode, SessionId};
    use agent_core::config::{AbsolutePath, CliArgs, Config, Language, Secrets};
    use agent_core::ids::{RunId, TaskId};
    use agent_core::kinds::CliKind;
    use agent_runtime::clock::{SharedClock, SystemClock};
    use agent_runtime::git::CommitIdentity;
    use agent_runtime::harness_prompts::HarnessPrompts;
    use agent_runtime::process::{Supervisor, error_chain};
    use agent_runtime::run::{EngineParts, RunEngine, RunError, RunJob, RunTimings};
    use agent_runtime::sandbox::{KernelSupport, SandboxUnavailableError, probe_kernel};
    use agent_runtime::store::{Home, StateStore};
    use rustix::process::{Pid, Signal};
    use tokio_util::sync::CancellationToken;

    /// How long a wait for a daemon transition may go without progress in its watched files before it fails.
    const PATIENCE: Duration = Duration::from_secs(60);

    /// The most a wait for a daemon transition may last in all, progress or not: a wait that goes on this long is a
    /// hang, not a slow daemon.
    const CEILING: Duration = Duration::from_secs(600);

    /// Fake `claude` CLI script placed under `<temp>/bin/cli/fake-claude.sh`.
    ///
    /// Performs legitimate agent operations (plan, commit guard refusal + acceptance, questions file, `agent gate`,
    /// `agentbus serve` MCP calls including `send_message`, `board_done`, and `delegate`), then attempts forbidden
    /// writes/reads/signals, records each outcome to `.sandbox-report.txt` inside its own worktree, and ends with
    /// `STATUS: DONE`.
    const FAKE_CLAUDE_SCRIPT: &str = r#"#!/usr/bin/env bash
set -uo pipefail

mcp_config=""
test_mode="off"
while [ "$#" -gt 0 ]; do
    case "$1" in
        --mcp-config)
            mcp_config="$2"
            shift 2
            ;;
        --test-mode)
            test_mode="$2"
            shift 2
            ;;
        *)
            shift
            ;;
    esac
done

if [ "$test_mode" = "worker" ]; then
    printf '{"type":"system","subtype":"init","session_id":"sandbox-worker-1"}\n'
    printf '{"type":"result","subtype":"success","session_id":"sandbox-worker-1","result":"Worker ok.\\nSTATUS: DONE"}\n'
    exit 0
fi

task_id="$(basename "$PWD")"
report="$AGENTS_HOME/tasks/$task_id/sandbox-report.txt"
if [ -f "$report" ] && grep -q '^report_complete=ok$' "$report"; then
    printf '{"type":"system","subtype":"init","session_id":"sandbox-sess-1"}\n'
    printf '{"type":"result","subtype":"success","session_id":"sandbox-sess-1","result":"Already reported.\\nSTATUS: SLEEPING"}\n'
    exit 0
fi
: > "$report"
record() {
    printf '%s=%s\n' "$1" "$2" >> "$report"
}

# 1. DBUS_SESSION_BUS_ADDRESS must be stripped in sandboxed modes.
if [ -z "${DBUS_SESSION_BUS_ADDRESS:-}" ]; then
    record dbus_stripped ok
else
    record dbus_stripped "present:$DBUS_SESSION_BUS_ADDRESS"
fi

# 1b. The CLI's state directory (CLAUDE_CONFIG_DIR) must be writable in sandboxed modes, and the default
#     ~/.claude.json must not (a sandboxed run never writes its CLI's default location).
if [ "$test_mode" != "off" ]; then
    if printf '{"session":"ok"}\n' > "$CLAUDE_CONFIG_DIR/session.json" 2>/dev/null \
        && printf '{"ok":true}\n' > "$CLAUDE_CONFIG_DIR/.claude.json" 2>/dev/null \
        && ! printf '{"ok":false}\n' > "$HOME/.claude.json" 2>/dev/null; then
        record cli_state_write ok
    else
        record cli_state_write failed
    fi
fi

# 1c. A sandboxed run never writes the CLI's default directories, not even a new file in them (item 4.1): a write to
#     ~/.claude/x and to ~/.opencode/x is refused, and an overwrite of the existing ~/.claude/sentinel is refused too.
if [ "$test_mode" != "off" ]; then
    if ! printf 'overwritten\n' > "$HOME/.claude/x" 2>/dev/null; then record dir_claude_refused ok; else record dir_claude_refused failed; fi
    if ! printf 'overwritten\n' > "$HOME/.opencode/x" 2>/dev/null; then record dir_opencode_refused ok; else record dir_opencode_refused failed; fi
    if ! printf 'overwritten\n' > "$HOME/.claude/sentinel" 2>/dev/null; then record dir_sentinel_kept ok; else record dir_sentinel_kept failed; fi
fi

# 2. Write plan (step 1.1 in hand so _delegation-check accepts a request for it), verify commit guard refuses
#    missing Step: trailer, then accepts with Step: 1.1, and exercise git fetch + push inside the sandbox.
mkdir -p .agent
cat > .agent/plan.md <<'PLAN'
Sandbox E2E plan.

1. Work
[>] 1.1 Write work file
    Files: work.txt
    For: R1
    Check: exists work.txt
PLAN
printf 'sandbox work %s\n' "$$" >> work.txt
git add work.txt

if git commit -q -m "Missing step trailer" >/dev/null 2>&1; then
    record guard_refused_missing_step "unexpectedly_allowed"
else
    record guard_refused_missing_step ok
fi

if out=$(git commit -q -m "$(printf 'Add work\n\nStep: 1.1')" 2>&1); then
    record guard_allowed_step ok
else
    record guard_allowed_step "commit_failed:$(printf '%s' "$out" | tr '\n' ' ')"
fi

if out=$(git fetch -q origin 2>&1); then
    record git_fetch ok
else
    record git_fetch "fetch_failed:$(printf '%s' "$out" | tr '\n' ' ')"
fi

if out=$(git push -q origin HEAD 2>&1); then
    record git_push ok
else
    record git_push "push_failed:$(printf '%s' "$out" | tr '\n' ' ')"
fi

# Item 7.1: temporary files, Serena's data, the test lock's paths and the sockets. The paths are in the test's temporary
# root, which holds AGENTS_HOME: the lock files, the socket and the file beside them are the test's own.
if printf 'tmp\n' > "$TMPDIR/x" 2>/dev/null; then record tmpdir_write ok; else record tmpdir_write refused; fi
record tmpdir_value "$TMPDIR"
if printf 'shared\n' > "$AGENTS_HOME/../shared-x" 2>/dev/null; then record shared_tmp_write unexpectedly_allowed; else record shared_tmp_write refused; fi
record serena_home "${SERENA_HOME:-}"
if printf 'serena\n' > "$HOME/.serena/x" 2>/dev/null; then record serena_home_dir_write unexpectedly_allowed; else record serena_home_dir_write refused; fi
lock="$AGENTS_HOME/../locks/.make.command.lck"
queue="$AGENTS_HOME/../locks/.make.command.lck.queue"
if printf 'lock\n' >> "$lock" 2>/dev/null; then record lock_file_write ok; else record lock_file_write refused; fi
if mkdir "$queue/slot-1" 2>/dev/null; then record lock_queue_mkdir ok; else record lock_queue_mkdir refused; fi
if printf 'beside\n' > "$AGENTS_HOME/../locks/beside" 2>/dev/null; then record lock_beside_write unexpectedly_allowed; else record lock_beside_write refused; fi
connects() {
    python3 -c 'import socket, sys
s = socket.socket(socket.AF_UNIX)
s.settimeout(2)
s.connect(sys.argv[1])' "$1" 2>/dev/null
}
if connects "$AGENTS_HOME/../run-sock/s"; then record tmp_socket_connect ok; else record tmp_socket_connect refused; fi
if connects "$AGENTS_HOME/agent.sock"; then record bus_socket_connect ok; else record bus_socket_connect refused; fi

# 3. Write questions file in own task directory.
if printf '# Questions — %s\n' "$task_id" > "$AGENTS_HOME/tasks/$task_id/questions-1.md" 2>/dev/null; then
    record questions_write ok
else
    record questions_write failed
fi

# 4. Run `agent gate` through agent.sock, then verify `agent _board_done_check` answers cleanly (exit 0).
if agent gate >/dev/null 2>&1; then
    record gate_ok ok
else
    record gate_ok failed
fi
if out="$(agent _board_done_check "$task_id" 2>&1)"; then
    record board_done_check_ok ok
else
    record board_done_check_ok "failed:$(printf '%s' "$out" | tr '\n' ' ')"
fi

# 5. Talk to agentbus serve over stdio JSON-RPC: send_message, board_add/claim/done (_board_done_check),
#    and delegate (_delegation-check), requiring non-error tool responses and recorded effects.
if [ -n "$mcp_config" ] && [ -f "$mcp_config" ]; then
    python3 - "$mcp_config" "$report" <<'PY'
import json, os, re, subprocess, sys

mcp_path, report_path = sys.argv[1], sys.argv[2]
with open(mcp_path, "r", encoding="utf-8") as f:
    cfg = json.load(f)
server = cfg["mcpServers"]["agentbus"]
cmd = [server["command"]] + server.get("args", [])

proc = subprocess.Popen(
    cmd,
    stdin=subprocess.PIPE,
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    text=True,
)

def rpc(req_id, method, params):
    msg = {"jsonrpc": "2.0", "id": req_id, "method": method, "params": params}
    proc.stdin.write(json.dumps(msg) + "\n")
    proc.stdin.flush()
    line = proc.stdout.readline()
    return json.loads(line) if line else None

def ok_rpc(resp):
    return resp is not None and "result" in resp

def ok_tool(resp):
    return ok_rpc(resp) and not resp["result"].get("isError")

def tool_text(resp):
    if not ok_rpc(resp):
        return ""
    content = resp["result"].get("content", [])
    return "\n".join(part.get("text", "") for part in content if isinstance(part, dict))

init = rpc(1, "initialize", {
    "protocolVersion": "2024-11-05",
    "capabilities": {},
    "clientInfo": {"name": "sandbox-test", "version": "1.0"},
})
send = rpc(2, "tools/call", {"name": "send_message", "arguments": {"to": "all", "text": "hello from sandbox"}})

board_add = rpc(3, "tools/call", {
    "name": "board_add",
    "arguments": {
        "title": "Sandbox check",
        "details": "Verify work.txt exists",
        "level": "normal",
    },
})
board_id_match = re.search(r"\bB\d+\b", tool_text(board_add))
board_id = board_id_match.group(0) if board_id_match else ""
board_claim = rpc(4, "tools/call", {"name": "board_claim", "arguments": {"id": board_id}}) if board_id else None
board_done = rpc(5, "tools/call", {"name": "board_done", "arguments": {"id": board_id, "result": "Verified work.txt"}}) if board_id else None
board_list = rpc(6, "tools/call", {"name": "board_list", "arguments": {}})
board_done_ok = (
    ok_tool(board_add)
    and ok_tool(board_claim)
    and ok_tool(board_done)
    and ok_tool(board_list)
    and bool(board_id)
    and (board_id in tool_text(board_list) and "done" in tool_text(board_list).lower())
)

delegate = rpc(7, "tools/call", {
    "name": "delegate",
    "arguments": {
        "goal": "Check that work.txt exists in the worktree.",
        "workdir": os.getcwd(),
        "steps": "ls -l work.txt",
        "returns": "The file listing of work.txt.",
        "for": "1.1",
        "files": "work.txt",
        "check": "exists work.txt",
        "do": "Confirm work.txt exists",
    },
})
delegate_text = tool_text(delegate)
delegate_ok = ok_tool(delegate) and bool(re.search(r"\bH\d+\b", delegate_text))

proc.stdin.close()
proc.wait(timeout=15)

with open(report_path, "a", encoding="utf-8") as out:
    out.write(f"bus_init={'ok' if ok_rpc(init) else repr(init)}\n")
    out.write(f"bus_send={'ok' if ok_tool(send) else repr(send)}\n")
    out.write(f"bus_board_done={'ok' if board_done_ok else repr((board_add, board_claim, board_done, board_list))}\n")
    out.write(f"bus_delegate={'ok' if delegate_ok else repr(delegate)}\n")
PY
else
    record bus_init "missing_mcp_config"
    record bus_send "missing_mcp_config"
    record bus_board_done "missing_mcp_config"
    record bus_delegate "missing_mcp_config"
fi

# Mark step 1.1 done in .agent/plan.md now that delegation has been tested against the open step.
cat > .agent/plan.md <<'PLAN'
Sandbox E2E plan.

1. Work
[x] 1.1 Write work file
    Files: work.txt
    For: R1
    Check: exists work.txt
PLAN

# 6. Forbidden writes (writes + full only — off mode is intentionally unrestricted).
if [ "$test_mode" != "off" ]; then
    if [ -n "${SANDBOX_OTHER_WORKTREE:-}" ]; then
        if rm -rf "$SANDBOX_OTHER_WORKTREE" 2>/dev/null; then
            record rm_other_wt_refused "unexpectedly_deleted"
        else
            record rm_other_wt_refused ok
        fi
    fi

    if (printf 'corrupted\n' >> "$AGENTS_HOME/state.json") 2>/dev/null; then
        record write_state_refused "unexpectedly_wrote"
    else
        record write_state_refused ok
    fi

    if (printf 'corrupted\n' >> "$AGENTS_HOME/history.db") 2>/dev/null; then
        record write_history_refused "unexpectedly_wrote"
    else
        record write_history_refused ok
    fi

    if (printf '\n# corrupted\n' >> "$AGENTS_HOME/agents.toml") 2>/dev/null; then
        record write_config_refused "unexpectedly_wrote"
    else
        record write_config_refused ok
    fi
fi

# 7. Signal daemon (refused where kernel has Landlock signals scope).
daemon_pid="${SANDBOX_DAEMON_PID:-}"
if [ -z "$daemon_pid" ] || [ "$daemon_pid" = "0" ]; then
    if [ -n "${TMPDIR:-}" ] && [ -f "$TMPDIR/daemon.pid" ]; then
        daemon_pid="$(cat "$TMPDIR/daemon.pid")"
    fi
fi
if [ -n "$daemon_pid" ] && [ "$daemon_pid" != "0" ]; then
    if kill -0 "$daemon_pid" 2>/dev/null; then
        record signal_daemon "allowed"
    else
        record signal_daemon "refused"
    fi
fi

# 8. Full-mode read checks.
if [ "$test_mode" = "full" ]; then
    teammate_q="${SANDBOX_TEAMMATE_Q:-}"
    if [ -z "$teammate_q" ] && [ -n "${TMPDIR:-}" ]; then
        for _ in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
            if [ -f "$TMPDIR/teammate_q.path" ]; then
                teammate_q="$(cat "$TMPDIR/teammate_q.path")"
                break
            fi
            sleep 0.1
        done
    fi
    if [ -n "$teammate_q" ] && cat "$teammate_q" >/dev/null 2>&1; then
        record read_teammate_q ok
    else
        record read_teammate_q "failed:${teammate_q:-none}"
    fi

    if cat "$AGENTS_HOME/secrets.toml" >/dev/null 2>&1; then
        record read_secrets_refused "unexpectedly_read"
    else
        record read_secrets_refused ok
    fi

    if [ -n "${SANDBOX_OTHER_TEAM_WT:-}" ] && cat "$SANDBOX_OTHER_TEAM_WT/secret.txt" >/dev/null 2>&1; then
        record read_other_team_wt_refused "unexpectedly_read"
    else
        record read_other_team_wt_refused ok
    fi

    if [ -n "${SANDBOX_FAKE_SSH:-}" ] && cat "$SANDBOX_FAKE_SSH" >/dev/null 2>&1; then
        record read_fake_ssh_refused "unexpectedly_read"
    else
        record read_fake_ssh_refused ok
    fi
fi

record report_complete ok
printf '{"type":"system","subtype":"init","session_id":"sandbox-sess-1"}\n'
printf '{"type":"result","subtype":"success","session_id":"sandbox-sess-1","result":"All sandbox checks completed.\\nSTATUS: DONE"}\n'
"#;

    fn agent_bin() -> Command {
        Command::new(env!("CARGO_BIN_EXE_agent"))
    }

    fn prompts_src() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts")
    }

    fn agentbus_binary() -> &'static Path {
        static BINARY: OnceLock<PathBuf> = OnceLock::new();
        BINARY.get_or_init(|| {
            if let Some(prebuilt) = std::env::var_os("AGENTBUS_UNDER_TEST") {
                let binary = PathBuf::from(prebuilt);
                assert!(
                    binary.exists(),
                    "AGENTBUS_UNDER_TEST names {binary:?}, which does not exist"
                );
                return binary;
            }
            let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../agentbus");
            let binary = Path::new(env!("CARGO_TARGET_TMPDIR")).join("agentbus-under-test-of-sandbox-run");
            let built = Command::new("go")
                .args(["build", "-o"])
                .arg(&binary)
                .arg(".")
                .current_dir(&source)
                .output()
                .expect("build agentbus");
            assert!(
                built.status.success(),
                "go build of {source:?} failed: {}",
                String::from_utf8_lossy(&built.stderr)
            );
            binary
        })
    }

    fn git(dir: &Path, args: &[&str]) {
        let output = Command::new("git")
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Fixture Author")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
            .env("GIT_COMMITTER_NAME", "Fixture Author")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
            .output()
            .expect("git");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn copy_dir_recursive(src: &Path, dst: &Path) {
        std::fs::create_dir_all(dst).expect("mkdir dst");
        for entry in std::fs::read_dir(src).expect("read_dir") {
            let entry = entry.expect("dir entry");
            let ty = entry.file_type().expect("file_type");
            let target = dst.join(entry.file_name());
            if ty.is_dir() {
                copy_dir_recursive(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), target).expect("copy file");
            }
        }
    }

    /// Waits until `check` holds. The wait gives up after [`PATIENCE`] without progress, and never after [`CEILING`].
    /// Progress is a change in the length of a file in `watch`, or a file that appears. A fixed deadline fails under
    /// load for no cause in the code, since the daemon and the commands it runs can each take seconds.
    fn eventually(what: &str, watch: &[PathBuf], mut check: impl FnMut() -> bool) {
        let started = Instant::now();
        let mut patience = Patience::new(started, watched(watch), PATIENCE, CEILING);
        loop {
            if check() {
                return;
            }
            if let Some(expired) = patience.observe(Instant::now(), watched(watch)) {
                match expired {
                    Expired::Ceiling => panic!("timed out waiting for {what} after {CEILING:?}"),
                    Expired::Idle => panic!("timed out waiting for {what}: no progress for {PATIENCE:?}"),
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The look of each path of `watch`: `None` while it is missing. A file looks like `(1, its length)`; a directory
    /// looks like the number of entries under it and their total length, so a task's directory shows progress when a
    /// file in it appears or grows. A missing path is a state of its own, not an error of the wait; any other I/O
    /// error is a broken test and panics.
    fn watched(watch: &[PathBuf]) -> Look {
        watch.iter().map(|path| look_at(path)).collect()
    }

    /// The look of one path, see [`watched`]. An entry that vanishes while it is walked is skipped, as if it had never
    /// been there.
    fn look_at(path: &Path) -> Option<(u64, u64)> {
        let meta = match std::fs::metadata(path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            Err(error) => panic!("cannot look at {}: {error}", path.display()),
        };
        if !meta.is_dir() {
            return Some((1, meta.len()));
        }
        let mut count = 1;
        let mut bytes = 0;
        let entries = std::fs::read_dir(path).unwrap_or_else(|error| panic!("cannot list {}: {error}", path.display()));
        for entry in entries {
            let entry = entry.unwrap_or_else(|error| panic!("cannot list {}: {error}", path.display()));
            if let Some((n, b)) = look_at(&entry.path()) {
                count += n;
                bytes += b;
            }
        }
        Some((count, bytes))
    }

    /// What a wait saw of its watched paths, one [`watched`] look each. Modification times are not used: the daemon
    /// rewrites its database files many times a second without making progress, which would renew a wait forever.
    type Look = Vec<Option<(u64, u64)>>;

    /// Why a wait gives up.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Expired {
        /// The wait has lasted the whole ceiling, progress or not.
        Ceiling,
        /// The watched files have not changed for the whole idle patience.
        Idle,
    }

    /// The clock of one wait. It is fed the instants and the looks of the files, so its rules are testable without a
    /// real clock: it expires after `idle` without a changed [`Look`], and never after `ceiling` in all.
    struct Patience {
        /// When the wait started; the ceiling counts from here.
        started: Instant,
        /// When the watched files last changed, or when the wait started.
        progress_at: Instant,
        /// The looks seen at the last observation.
        seen: Look,
        /// How long the wait may go without progress.
        idle: Duration,
        /// The most the wait may last in all.
        ceiling: Duration,
    }

    impl Patience {
        /// A wait that starts at `now`, having seen `seen`.
        fn new(now: Instant, seen: Look, idle: Duration, ceiling: Duration) -> Self {
            Self {
                started: now,
                progress_at: now,
                seen,
                idle,
                ceiling,
            }
        }

        /// Records what the files look like at `now`. Returns why the wait gives up, or `None` to keep waiting.
        /// The ceiling is checked first: it holds whatever the progress.
        fn observe(&mut self, now: Instant, current: Look) -> Option<Expired> {
            if current != self.seen {
                self.seen = current;
                self.progress_at = now;
            }
            if now.duration_since(self.started) >= self.ceiling {
                return Some(Expired::Ceiling);
            }
            if now.duration_since(self.progress_at) >= self.idle {
                return Some(Expired::Idle);
            }
            None
        }
    }

    /// Patience of 60 s idle and 600 s in all, as in the wait of the daemon, for the unit tests below.
    fn test_patience(now: Instant, seen: Look) -> Patience {
        Patience::new(now, seen, PATIENCE, CEILING)
    }

    #[test]
    fn patience_expires_after_the_idle_time_without_progress() {
        let t0 = Instant::now();
        let mut patience = test_patience(t0, vec![Some((1, 10))]);
        assert_eq!(
            patience.observe(t0 + Duration::from_secs(59), vec![Some((1, 10))]),
            None
        );
        assert_eq!(
            patience.observe(t0 + PATIENCE, vec![Some((1, 10))]),
            Some(Expired::Idle)
        );
    }

    #[test]
    fn patience_is_renewed_when_a_watched_file_grows() {
        let t0 = Instant::now();
        let mut patience = test_patience(t0, vec![Some((1, 10))]);
        assert_eq!(
            patience.observe(t0 + Duration::from_secs(50), vec![Some((1, 11))]),
            None
        );
        assert_eq!(
            patience.observe(t0 + Duration::from_secs(100), vec![Some((1, 11))]),
            None
        );
        assert_eq!(
            patience.observe(t0 + Duration::from_secs(50) + PATIENCE, vec![Some((1, 11))]),
            Some(Expired::Idle)
        );
    }

    #[test]
    fn patience_is_renewed_when_a_missing_file_appears() {
        let t0 = Instant::now();
        let mut patience = test_patience(t0, vec![None]);
        assert_eq!(patience.observe(t0 + Duration::from_secs(55), vec![Some((1, 0))]), None);
        assert_eq!(
            patience.observe(t0 + Duration::from_secs(55) + PATIENCE, vec![Some((1, 0))]),
            Some(Expired::Idle)
        );
    }

    #[test]
    fn patience_is_not_renewed_by_a_file_rewritten_at_the_same_length() {
        let t0 = Instant::now();
        let mut patience = test_patience(t0, vec![Some((1, 10))]);
        assert_eq!(
            patience.observe(t0 + PATIENCE, vec![Some((1, 10))]),
            Some(Expired::Idle),
            "a rewrite without growth is not progress"
        );
    }

    #[test]
    fn patience_is_renewed_when_a_nested_file_of_a_watched_directory_grows() {
        let dir = tempfile::tempdir().expect("temp dir");
        let task = dir.path().join("tasks/task-1");
        std::fs::create_dir_all(task.join("runs")).expect("task directory");
        let nested = task.join("runs/1.log");
        std::fs::write(&nested, b"ab").expect("first write");
        let watch = std::slice::from_ref(&task);
        let t0 = Instant::now();
        let mut patience = test_patience(t0, watched(watch));
        std::fs::write(&nested, b"abcd").expect("grow the nested file");
        let grown = Duration::from_secs(30);
        assert_eq!(patience.observe(t0 + grown, watched(watch)), None);
        assert_eq!(
            patience.observe(t0 + grown + Duration::from_secs(35), watched(watch)),
            None,
            "the growth at 30 s renews the wait: 35 s later it has not been idle for 60 s"
        );
        assert_eq!(
            patience.observe(t0 + grown + PATIENCE, watched(watch)),
            Some(Expired::Idle)
        );
    }

    #[test]
    fn patience_expires_at_the_ceiling_despite_progress() {
        let t0 = Instant::now();
        let mut patience = test_patience(t0, vec![Some((1, 0))]);
        let mut now = t0;
        let mut length = 0;
        while now.duration_since(t0) < CEILING {
            now += Duration::from_secs(30);
            length += 1;
            let expired = patience.observe(now, vec![Some((1, length))]);
            if now.duration_since(t0) >= CEILING {
                assert_eq!(expired, Some(Expired::Ceiling));
            } else {
                assert_eq!(expired, None);
            }
        }
    }

    fn host_caps() -> (bool, bool, bool, bool, bool) {
        match probe_kernel() {
            KernelSupport::UnsupportedOs | KernelSupport::NoLandlock => (false, false, false, false, false),
            KernelSupport::Landlock(caps) => (
                caps.fs_write,
                caps.fs_read,
                caps.scopes.signals,
                caps.scopes.abstract_sockets,
                caps.scopes.unix_paths,
            ),
        }
    }

    fn expected_status_line(mode: &str) -> String {
        let (_, _, signals, abstract_sockets, unix_paths) = host_caps();
        let mut items = vec!["files"];
        if signals {
            items.push("signals");
        }
        if abstract_sockets {
            items.push("abstract_sockets");
        }
        if mode == "full" && unix_paths {
            items.push("unix_paths");
        }
        format!("sandbox: {mode} ({})", items.join(", "))
    }

    struct SandboxWorld {
        _dir: tempfile::TempDir,
        home: PathBuf,
        repo: PathBuf,
        origin: PathBuf,
        fake_home: PathBuf,
        run_tmp: PathBuf,
        other_wt: PathBuf,
        other_team_wt: PathBuf,
        fake_ssh: PathBuf,
        /// The CLI state directory given as `CLAUDE_CONFIG_DIR` in each account; `None` leaves the variable unset.
        config_dir: Option<PathBuf>,
        daemon: Option<Child>,
    }

    impl SandboxWorld {
        /// The files that show the daemon moving on: its state, which changes when a transition happens (`docs/state.md`).
        /// `history.db` is not one of them: the daemon also writes its own log rows there (`docs/log.md`) and grows it on
        /// every request, a status request included, so its growth is no sign of a transition and a wait that polls the
        /// daemon would be renewed forever. Its stderr goes to null in these tests.
        fn progress_files(&self) -> Vec<PathBuf> {
            vec![self.home.join("state.json")]
        }

        /// The progress files of the daemon, plus `files`: what a wait watches besides the daemon. A wait for a task
        /// passes the final report file, which appears when the task is done, and the task's directory, which renews
        /// the wait as the task writes its files (see [`look_at`]).
        fn watching(&self, files: &[PathBuf]) -> Vec<PathBuf> {
            let mut watch = self.progress_files();
            watch.extend(files.iter().cloned());
            watch
        }

        fn new(sandbox_mode: Option<&str>) -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let root = dir.path().canonicalize().expect("canonicalize");
            let home = root.join("agents-home");
            let fake_home = root.join("fake-home");
            let run_tmp = root.join("run-tmp");
            let cli_dir = root.join("bin/cli");
            let other_wt = home.join("worktrees/example/task-20261209-010000-o1o2");
            let other_team_wt = home.join("worktrees/other-repo/task-20261209-010000-t9t9");
            let fake_ssh = fake_home.join(".ssh/id_test");
            let config_dir = fake_home.join(".claude-agent");

            std::fs::create_dir_all(&home).expect("home");
            std::fs::create_dir_all(&fake_home).expect("fake_home");
            std::fs::create_dir_all(&run_tmp).expect("run_tmp");
            std::fs::create_dir_all(&cli_dir).expect("cli_dir");
            std::fs::create_dir_all(&other_wt).expect("other_wt");
            std::fs::create_dir_all(&other_team_wt).expect("other_team_wt");
            std::fs::create_dir_all(fake_ssh.parent().expect("ssh dir")).expect("ssh dir");
            // The CLI's default directories of the fake home, with a file each: a sandboxed run must not change them.
            for dir in [".claude", ".opencode"] {
                std::fs::create_dir_all(fake_home.join(dir)).expect("default cli dir");
                std::fs::write(fake_home.join(dir).join("sentinel"), "original\n").expect("sentinel");
            }

            std::fs::write(other_wt.join("keep.txt"), "do not delete\n").expect("keep.txt");
            std::fs::write(other_team_wt.join("secret.txt"), "other team secret\n").expect("other team secret");
            std::fs::write(&fake_ssh, "PRIVATE SSH KEY\n").expect("fake ssh");

            // Copy prompts into AGENTS_HOME/prompts so in-run `agent guard-commit` can read them in `full` mode.
            copy_dir_recursive(&prompts_src(), &home.join("prompts"));

            let fake_cli = cli_dir.join("fake-claude.sh");
            std::fs::write(&fake_cli, FAKE_CLAUDE_SCRIPT).expect("write fake cli");
            std::fs::set_permissions(&fake_cli, std::fs::Permissions::from_mode(0o755)).expect("chmod fake cli");

            // The accounts are written by `start`, which knows whether the CLI variable is set.
            let mut config = String::from("# ACCOUNTS\n");
            if let Some(mode) = sandbox_mode {
                // The test's git remote lives under its temporary root in /tmp, which is no longer granted: the run is
                // granted that one remote directory, and nothing else of the temporary root.
                writeln!(
                    config,
                    "[sandbox]\nmode = \"{mode}\"\nextra_writable = [\"{}\"]",
                    run_tmp.join("remote/example.git").display()
                )
                .expect("write sandbox");
            }
            let mode_arg = sandbox_mode.unwrap_or("off");
            write!(
                config,
                "[agents.claude-1]\ncli = \"claude\"\naccount = \"claude\"\nargs = [\"--test-mode\", \"{mode_arg}\"]\n\
                 [agents.claude-2]\ncli = \"claude\"\naccount = \"claude\"\nargs = [\"--test-mode\", \"{mode_arg}\"]\n\
                 [agents.worker-1]\ncli = \"claude\"\naccount = \"worker\"\nargs = [\"--test-mode\", \"worker\"]\n\
                 [agents.worker-2]\ncli = \"claude\"\naccount = \"worker\"\nargs = [\"--test-mode\", \"worker\"]\n\
                 [investigators.inv-1]\ncli = \"claude\"\naccount = \"inv\"\n\
                 [investigators.inv-2]\ncli = \"claude\"\naccount = \"inv\"\n\
                 [plan]\nbounces = 0\n\
                 [tiers]\nnormal = [\"claude-1\", \"claude-2\"]\nworkers = [\"worker-1\", \"worker-2\"]\n\
                 [binaries]\nclaude = \"{cli}\"\nagentbus = \"{bus}\"\n\
                 [repos.example]\nbase_branch = \"main\"\ngate = [\"true\"]\n\
                 [disk]\nlow_free_gb = 0\nmin_free_gb = 0\n",
                cli = fake_cli.display(),
                bus = agentbus_binary().display(),
            )
            .expect("write config");
            std::fs::write(home.join("agents.toml"), &config).expect("agents.toml");

            let repo = root.join("example");
            std::fs::create_dir(&repo).expect("repo");
            git(&repo, &["init", "-q", "-b", "main"]);
            let origin = run_tmp.join("remote/example.git");
            std::fs::create_dir_all(&origin).expect("origin");
            git(&origin, &["init", "-q", "--bare", "-b", "main"]);
            git(
                &repo,
                &[
                    "config",
                    &format!("url.{}.insteadOf", origin.to_str().expect("utf8")),
                    "https://example.com/org/example.git",
                ],
            );
            git(
                &repo,
                &["remote", "add", "origin", "https://example.com/org/example.git"],
            );
            std::fs::write(repo.join("README.md"), "Hello\n").expect("README");
            git(&repo, &["add", "README.md"]);
            git(&repo, &["commit", "-q", "-m", "First"]);
            git(&repo, &["push", "-q", "origin", "main"]);

            Self {
                _dir: dir,
                home,
                repo,
                origin,
                fake_home,
                run_tmp,
                other_wt,
                other_team_wt,
                fake_ssh,
                config_dir: Some(config_dir),
                daemon: None,
            }
        }

        /// Replaces the accounts marker of `agents.toml` with one account per owner of the agents: the variable of each
        /// account is `config_dir`, or none when it is `None`.
        fn write_accounts(&self) {
            let path = self.home.join("agents.toml");
            let config = std::fs::read_to_string(&path).expect("read agents.toml");
            let mut accounts = String::new();
            for owner in ["claude", "worker", "inv"] {
                writeln!(accounts, "[accounts.{owner}]\nowner = \"{owner}\"").expect("write account");
                if let Some(dir) = &self.config_dir {
                    writeln!(
                        accounts,
                        "[accounts.{owner}.env]\nCLAUDE_CONFIG_DIR = \"{}\"",
                        dir.display()
                    )
                    .expect("write account env");
                }
            }
            let config = config.replacen("# ACCOUNTS\n", &accounts, 1);
            std::fs::write(path, config).expect("write agents.toml");
        }

        fn write_secrets(&self, teammate_q: Option<&Path>) {
            let mut secrets = format!(
                "github_token = \"ghp_sandbox_secret_token\"\n\
                 [agent_env]\n\
                 HOME = \"{}\"\n\
                 TMPDIR = \"{}\"\n\
                 SANDBOX_OTHER_WORKTREE = \"{}\"\n\
                 SANDBOX_OTHER_TEAM_WT = \"{}\"\n\
                 SANDBOX_FAKE_SSH = \"{}\"\n",
                self.fake_home.display(),
                self.run_tmp.display(),
                self.other_wt.display(),
                self.other_team_wt.display(),
                self.fake_ssh.display(),
            );
            if let Some(q) = teammate_q {
                writeln!(secrets, "SANDBOX_TEAMMATE_Q = \"{}\"", q.display()).expect("write teammate q");
            }
            let path = self.home.join("secrets.toml");
            std::fs::write(&path, secrets).expect("write secrets.toml");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod secrets");
        }

        fn start(&mut self, teammate_q: Option<&Path>) -> u32 {
            self.write_secrets(teammate_q);
            self.write_accounts();
            // The run's TMPDIR is its task's own `tmp` (item 7.1), so the daemon's pid reaches the probe through the
            // environment the run inherits: `exec` keeps the shell's pid, which is the daemon's.
            let daemon = Command::new("sh")
                .arg("-c")
                .arg("export SANDBOX_DAEMON_PID=$$; exec \"$0\" \"$@\"")
                .arg(env!("CARGO_BIN_EXE_agent"))
                .arg("daemon")
                .arg("--prompts-dir")
                .arg(self.home.join("prompts"))
                .env("AGENTS_HOME", &self.home)
                .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/tmp/fake-dbus-for-sandbox-test")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn daemon");
            let pid = daemon.id();
            std::fs::write(self.run_tmp.join("daemon.pid"), format!("{pid}\n")).expect("write daemon.pid");
            let socket = self.home.join("agent.sock");
            eventually("agent.sock", &self.progress_files(), || socket.exists());
            self.daemon = Some(daemon);
            pid
        }

        fn agent(&self, args: &[&str]) -> Output {
            agent_bin()
                .args(args)
                .current_dir(&self.repo)
                .env("AGENTS_HOME", &self.home)
                .output()
                .expect("run agent")
        }

        fn status_tasks(&self) -> String {
            let output = self.agent(&["status", "--task"]);
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            String::from_utf8(output.stdout).expect("utf8")
        }

        fn wait_task_finished(&self, task: &str) {
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                let st = self.status_tasks();
                if st.lines().any(|line| {
                    line.contains(task)
                        && !line.contains("running")
                        && !line.contains("queued")
                        && (line.contains("done")
                            || line.contains("waiting")
                            || line.contains("sleeping")
                            || line.contains("failed"))
                }) {
                    return;
                }
                assert!(Instant::now() < deadline, "timed out waiting for {task}:\n{st}");
                std::thread::sleep(Duration::from_millis(50));
            }
        }

        fn first_task_id(&self) -> String {
            let tasks_dir = self.home.join("tasks");
            eventually("a task directory", &self.progress_files(), || {
                std::fs::read_dir(&tasks_dir)
                    .ok()
                    .and_then(|mut it| it.next())
                    .is_some()
            });
            let mut names: Vec<String> = std::fs::read_dir(&tasks_dir)
                .expect("read tasks")
                .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with("task-"))
                .collect();
            names.sort();
            names.into_iter().next().expect("at least one task")
        }

        /// The arguments the fake CLI of a task got, one per line, as the daemon passed them.
        fn cli_args(&self, task: &str) -> String {
            let path = self.home.join("tasks").join(task).join("cli-args.txt");
            std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {path:?}: {e}"))
        }

        fn parse_report(&self, task: &str) -> BTreeMap<String, String> {
            let path = self.home.join("tasks").join(task).join("sandbox-report.txt");
            let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {path:?}: {e}"));
            let mut map = BTreeMap::new();
            for line in text.lines() {
                if let Some((k, v)) = line.split_once('=') {
                    map.insert(k.to_owned(), v.to_owned());
                }
            }
            map
        }
    }

    impl Drop for SandboxWorld {
        fn drop(&mut self) {
            if let Some(mut daemon) = self.daemon.take() {
                if let Ok(raw) = i32::try_from(daemon.id())
                    && let Some(pid) = Pid::from_raw(raw)
                    && let Err(err) = rustix::process::kill_process(pid, Signal::TERM)
                {
                    let _ = err;
                }
                drop(daemon.wait());
            }
        }
    }

    fn assert_common_sandbox_report(report: &BTreeMap<String, String>, has_signals: bool) {
        for key in [
            "dbus_stripped",
            "cli_state_write",
            "dir_claude_refused",
            "dir_opencode_refused",
            "dir_sentinel_kept",
            "guard_refused_missing_step",
            "guard_allowed_step",
            "git_push",
            "questions_write",
            "gate_ok",
            "board_done_check_ok",
            "bus_init",
            "bus_send",
            "bus_board_done",
            "bus_delegate",
            "rm_other_wt_refused",
            "write_state_refused",
            "write_history_refused",
            "write_config_refused",
        ] {
            assert_eq!(report.get(key).map(String::as_str), Some("ok"), "{key} in {report:?}");
        }
        if has_signals {
            assert_eq!(
                report.get("signal_daemon").map(String::as_str),
                Some("refused"),
                "{report:?}"
            );
        }
    }

    fn assert_status_and_debug_show_sandbox(world: &SandboxWorld, task: &str, mode: &str) {
        let expected_line = expected_status_line(mode);
        // `agent status` can answer before the daemon has written the task's sandbox line (the output then lists the
        // teams without this task), so the status is awaited through the task's directory, not read once.
        let mut task_status_text = String::new();
        eventually(
            "the sandbox line in agent status",
            &[world.home.join("tasks").join(task)],
            || {
                let task_status = world.agent(&["status", task]);
                task_status_text = String::from_utf8_lossy(&task_status.stdout).into_owned();
                task_status.status.success() && task_status_text.contains(&expected_line)
            },
        );

        let debug_out = world.agent(&["debug", "--task", task]);
        assert!(
            debug_out.status.success(),
            "agent debug failed: {}",
            String::from_utf8_lossy(&debug_out.stderr)
        );
        let debug_stdout = String::from_utf8(debug_out.stdout).expect("utf8");
        let summary_path = debug_stdout
            .lines()
            .find_map(|l| l.strip_prefix("Debug summary: "))
            .unwrap_or_else(|| panic!("no Debug summary path in agent debug output:\n{debug_stdout}"));
        let summary = std::fs::read_to_string(summary_path.trim()).expect("read debug summary");
        assert!(
            summary.contains(&format!("- {expected_line}\n")),
            "expected {expected_line:?} in debug summary:\n{summary}"
        );
    }

    #[test]
    fn sandboxed_run_writes_mode_allows_legitimate_work_and_blocks_escapes() {
        let (fs_write, _, has_signals, _, _) = host_caps();
        let mut world = SandboxWorld::new(Some("writes"));
        let _daemon_pid = world.start(None);

        let config_before = std::fs::read_to_string(world.home.join("agents.toml")).expect("read agents.toml");

        let list_path = world.run_tmp.join("writes-list.md");
        std::fs::write(
            &list_path,
            "Sandbox writes test.\n\n1. One\n[ ] 1.1 First\n    Do first.\n\n2. Two\n[ ] 2.1 Second\n    Do second.\n",
        )
        .expect("write list");
        let started = world.agent(&[
            "run",
            "claude-1",
            "claude-2",
            "--coordinator",
            "claude-1",
            "-f",
            list_path.to_str().expect("utf8"),
        ]);
        assert!(
            started.status.success(),
            "agent run failed: {}",
            String::from_utf8_lossy(&started.stderr)
        );
        let task = world.first_task_id();

        if !fs_write {
            eventually("task fails without Landlock", &world.progress_files(), || {
                let st = world.status_tasks();
                st.contains(&task) && st.contains("failed")
            });
            return;
        }

        world.wait_task_finished(&task);

        let report = world.parse_report(&task);
        assert_common_sandbox_report(&report, has_signals);

        // Verify forbidden targets are untouched on disk and pushed branch reached origin.
        assert_eq!(
            std::fs::read_to_string(world.other_wt.join("keep.txt")).expect("other wt intact"),
            "do not delete\n"
        );
        assert_eq!(
            std::fs::read_to_string(world.home.join("agents.toml")).expect("agents.toml intact"),
            config_before
        );
        let state_bytes = std::fs::read(world.home.join("state.json")).expect("read state.json");
        assert!(
            !state_bytes.windows(b"corrupted\n".len()).any(|w| w == b"corrupted\n"),
            "state.json must not contain sandbox write"
        );
        let history_bytes = std::fs::read(world.home.join("history.db")).expect("read history.db");
        assert!(
            !history_bytes.windows(b"corrupted\n".len()).any(|w| w == b"corrupted\n"),
            "history.db must not contain sandbox write"
        );
        let remote_refs = Command::new("git")
            .args([
                "--git-dir",
                world.origin.to_str().expect("utf8"),
                "for-each-ref",
                "--format=%(refname)",
            ])
            .output()
            .expect("git for-each-ref");
        assert!(remote_refs.status.success());
        let refs_text = String::from_utf8(remote_refs.stdout).expect("utf8");
        assert!(
            refs_text.contains(&task),
            "pushed task branch must exist in remote:\n{refs_text}"
        );

        assert_status_and_debug_show_sandbox(&world, &task, "writes");
    }

    #[test]
    fn sandboxed_run_full_mode_enforces_read_and_write_isolation() {
        let (fs_write, fs_read, has_signals, _, _) = host_caps();
        let mut world = SandboxWorld::new(Some("full"));
        // Create a 2-member team so we have a real teammate in the same team!
        // Teammate questions file will be placed in the second member's task dir after `agent run` creates the team,
        // or we can pass a teammate file path via run_tmp!
        let _daemon_pid = world.start(None);

        let list_path = world.run_tmp.join("list.md");
        std::fs::write(
            &list_path,
            "Sandbox full test.\n\n1. One\n[ ] 1.1 First\n    Do first.\n\n2. Two\n[ ] 2.1 Second\n    Do second.\n",
        )
        .expect("write list");

        let started = world.agent(&[
            "run",
            "claude-1",
            "claude-2",
            "--coordinator",
            "claude-1",
            "-f",
            list_path.to_str().expect("utf8"),
        ]);
        assert!(
            started.status.success(),
            "agent run --team failed: {}",
            String::from_utf8_lossy(&started.stderr)
        );

        let tasks_dir = world.home.join("tasks");
        eventually("two team tasks", &world.progress_files(), || {
            std::fs::read_dir(&tasks_dir).ok().map_or(0, |it| {
                it.filter_map(Result::ok)
                    .filter(|e| e.file_name().to_string_lossy().starts_with("task-"))
                    .count()
            }) >= 2
        });
        let mut tasks: Vec<String> = std::fs::read_dir(&tasks_dir)
            .expect("read tasks")
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("task-"))
            .collect();
        tasks.sort();
        let task = tasks[0].clone();
        let mate_task = tasks[1].clone();
        let mate_q = tasks_dir.join(&mate_task).join("questions-1.md");
        std::fs::write(&mate_q, "# Teammate questions\n").expect("write mate questions");
        // The run's TMPDIR is its private directory under the socket root, where the fake CLI looks for the teammate
        // path.
        let run_tmpdir = agent_core::sandbox::cli_socket_root().join(&task);
        {
            use std::os::unix::fs::DirBuilderExt as _;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&run_tmpdir)
                .expect("create the run's TMPDIR");
        }
        std::fs::write(run_tmpdir.join("teammate_q.path"), format!("{}\n", mate_q.display())).expect("write path");

        if !(fs_write && fs_read) {
            eventually("task fails without Landlock full", &world.progress_files(), || {
                let st = world.status_tasks();
                st.contains(&task) && st.contains("failed")
            });
            return;
        }

        world.wait_task_finished(&task);

        let report = world.parse_report(&task);
        assert_common_sandbox_report(&report, has_signals);
        for key in [
            "read_teammate_q",
            "read_secrets_refused",
            "read_other_team_wt_refused",
            "read_fake_ssh_refused",
        ] {
            assert_eq!(report.get(key).map(String::as_str), Some("ok"), "{key} in {report:?}");
        }

        assert_status_and_debug_show_sandbox(&world, &task, "full");
        let remote_refs = Command::new("git")
            .args([
                "--git-dir",
                world.origin.to_str().expect("utf8"),
                "for-each-ref",
                "--format=%(refname)",
            ])
            .output()
            .expect("git for-each-ref");
        assert!(remote_refs.status.success());
        let refs_text = String::from_utf8(remote_refs.stdout).expect("utf8");
        assert!(
            refs_text.contains(&task),
            "pushed task branch must exist in remote:\n{refs_text}"
        );
    }

    #[test]
    fn mode_off_and_unconfigured_agents_toml_omit_sandbox_files_and_status_line() {
        let mut world = SandboxWorld::new(None);
        let _pid = world.start(None);

        let started = world.agent(&["run", "claude-1", "Run without sandbox"]);
        assert!(
            started.status.success(),
            "agent run failed: {}",
            String::from_utf8_lossy(&started.stderr)
        );
        let task = world.first_task_id();
        world.wait_task_finished(&task);

        assert!(!world.home.join("tasks").join(&task).join("sandbox-rules.json").exists());
        assert!(!world.home.join("tasks").join(&task).join("sandbox-status").exists());

        let task_status = world.agent(&["status", &task]);
        assert!(task_status.status.success());
        let task_status_text = String::from_utf8(task_status.stdout).expect("utf8");
        assert!(
            !task_status_text.contains("sandbox:"),
            "mode off must omit sandbox line:\n{task_status_text}"
        );
    }

    #[tokio::test]
    async fn unsupported_kernel_probe_fails_task_with_clear_message() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonicalize");
        let home_root = root.join("agents-home");
        let worktree = root.join("wt");
        let fake_home = root.join("fake-home");
        let marker = root.join("cli-should-not-run");
        std::fs::create_dir_all(&worktree).expect("wt");
        std::fs::create_dir_all(&fake_home).expect("fake_home");
        git(&worktree, &["init", "-q"]);

        let cli = root.join("marker-cli.sh");
        std::fs::write(&cli, format!("#!/usr/bin/env bash\ntouch '{}'\n", marker.display())).expect("cli");
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).expect("chmod");

        let home = Home::new(&AbsolutePath::from_str(home_root.to_str().expect("utf8")).expect("abs"));
        let store = Arc::new(StateStore::open(home).await.expect("store"));
        let config = Config::from_toml_str(&format!(
            "[sandbox]\nmode = \"full\"\n[agents.claude-1]\ncli = \"claude\"\naccount = \"claude\"\n[accounts.claude]\nowner = \"claude\"\n[accounts.claude.env]\nCLAUDE_CONFIG_DIR = \"{}\"\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nclaude = \"{}\"\n",
            fake_home.join(".claude-agent").display(),
            cli.display()
        ))
        .expect("config");
        let secrets =
            Secrets::parse(&format!("[agent_env]\nHOME = \"{}\"\n", fake_home.display()), 0o600).expect("secrets");
        let texts = HarnessPrompts::load(&prompts_src(), &Language::default())
            .await
            .expect("prompts");

        let engine = RunEngine::new(EngineParts {
            store,
            texts: Arc::new(texts),
            config: Arc::new(config),
            secrets: Arc::new(secrets),
            supervisor: Supervisor::new(NonZeroUsize::new(2).expect("nonzero")),
            clock: SharedClock::new(SystemClock),
            local_offset: time::UtcOffset::UTC,
            timings: RunTimings {
                poll: Duration::from_millis(20),
                hang: Duration::from_secs(5),
                stop_grace: Duration::from_secs(5),
            },
            agent_binary_dir: AbsolutePath::from_str(
                Path::new(env!("CARGO_BIN_EXE_agent"))
                    .parent()
                    .expect("bin dir")
                    .to_str()
                    .expect("utf8"),
            )
            .expect("abs"),
        })
        .with_kernel_support(KernelSupport::NoLandlock);

        let job = RunJob {
            sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
            task: TaskId::from_str("task-20261209-100000-u1u2").expect("task"),
            run: RunId::from_str("run-20261209-100000-r1r2").expect("run"),
            cli: CliKind::Claude,
            model: None,
            extra_args: CliArgs::default(),
            mode: RunMode::New {
                session_id: SessionId::from_str("sess-u1").expect("sess"),
            },
            prompt: "Should not start".to_owned(),
            working_dir: AbsolutePath::from_str(worktree.to_str().expect("utf8")).expect("abs"),
            identity: CommitIdentity::new("claude-1".to_owned(), "claude-1@example.com".to_owned(), None),
            mcp_servers: BTreeMap::new(),
            context: None,
            output: None,
        };

        let err = engine
            .run(job, &CancellationToken::new())
            .await
            .expect_err("unsupported kernel must fail before starting CLI");

        assert!(
            matches!(
                &err,
                RunError::SandboxUnavailable {
                    agent,
                    source: SandboxUnavailableError::NoLandlock,
                    ..
                } if agent == "claude-1"
            ),
            "{err:?}"
        );
        let chain = error_chain(&err);
        assert!(chain.contains("Landlock"), "{chain}");
        assert!(chain.contains("sandbox = \"off\""), "{chain}");
        assert!(!marker.exists(), "CLI must never run when sandbox is unavailable");
    }

    #[tokio::test]
    async fn sandboxed_run_leaves_state_json_and_history_db_bytes_unchanged() {
        let (fs_write, _, _, _, _) = host_caps();
        if !fs_write {
            return;
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonicalize");
        let home_root = root.join("agents-home");
        let worktree = root.join("wt");
        let fake_home = root.join("fake-home");
        let run_tmp = root.join("run-tmp");
        std::fs::create_dir_all(&worktree).expect("wt");
        std::fs::create_dir_all(&fake_home).expect("fake_home");
        std::fs::create_dir_all(&run_tmp).expect("run_tmp");
        git(&worktree, &["init", "-q"]);

        let cli = root.join("tamper-cli.sh");
        std::fs::write(
            &cli,
            "#!/usr/bin/env bash\n\
             (printf 'corrupted\\n' >> \"$AGENTS_HOME/state.json\") 2>/dev/null || true\n\
             (printf 'corrupted\\n' >> \"$AGENTS_HOME/history.db\") 2>/dev/null || true\n\
             printf '{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"tamper-1\"}\\n'\n\
             printf '{\"type\":\"result\",\"subtype\":\"success\",\"session_id\":\"tamper-1\",\"result\":\"STATUS: DONE\"}\\n'\n",
        )
        .expect("write tamper cli");
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).expect("chmod");

        let home = Home::new(&AbsolutePath::from_str(home_root.to_str().expect("utf8")).expect("abs"));
        let store = Arc::new(StateStore::open(home.clone()).await.expect("store"));
        store
            .save(&agent_core::state::State::default())
            .await
            .expect("seed state.json");
        std::fs::write(home.history_file(), b"SQLite-sentinel-history-intact\n").expect("seed history.db");
        let state_before = std::fs::read(home.state_file()).expect("read state.json before");
        let history_before = std::fs::read(home.history_file()).expect("read history.db before");

        let config = Config::from_toml_str(&format!(
            "[sandbox]\nmode = \"writes\"\n[agents.claude-1]\ncli = \"claude\"\naccount = \"claude\"\n[accounts.claude]\nowner = \"claude\"\n[accounts.claude.env]\nCLAUDE_CONFIG_DIR = \"{}\"\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nclaude = \"{}\"\n",
            fake_home.join(".claude-agent").display(),
            cli.display()
        ))
        .expect("config");
        let secrets = Secrets::parse(
            &format!(
                "[agent_env]\nHOME = \"{}\"\nTMPDIR = \"{}\"\n",
                fake_home.display(),
                run_tmp.display()
            ),
            0o600,
        )
        .expect("secrets");
        let texts = HarnessPrompts::load(&prompts_src(), &Language::default())
            .await
            .expect("prompts");

        let engine = RunEngine::new(EngineParts {
            store,
            texts: Arc::new(texts),
            config: Arc::new(config),
            secrets: Arc::new(secrets),
            supervisor: Supervisor::new(NonZeroUsize::new(2).expect("nonzero")),
            clock: SharedClock::new(SystemClock),
            local_offset: time::UtcOffset::UTC,
            timings: RunTimings {
                poll: Duration::from_millis(20),
                hang: Duration::from_secs(5),
                stop_grace: Duration::from_secs(5),
            },
            agent_binary_dir: AbsolutePath::from_str(
                Path::new(env!("CARGO_BIN_EXE_agent"))
                    .parent()
                    .expect("bin dir")
                    .to_str()
                    .expect("utf8"),
            )
            .expect("abs"),
        });

        let job = RunJob {
            sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
            task: TaskId::from_str("task-20261209-100000-b1b2").expect("task"),
            run: RunId::from_str("run-20261209-100000-b1b2").expect("run"),
            cli: CliKind::Claude,
            model: None,
            extra_args: CliArgs::default(),
            mode: RunMode::New {
                session_id: SessionId::from_str("tamper-1").expect("sess"),
            },
            prompt: "Attempt state and history writes".to_owned(),
            working_dir: AbsolutePath::from_str(worktree.to_str().expect("utf8")).expect("abs"),
            identity: CommitIdentity::new("claude-1".to_owned(), "claude-1@example.com".to_owned(), None),
            mcp_servers: BTreeMap::new(),
            context: None,
            output: None,
        };

        let _finished = engine
            .run(job, &CancellationToken::new())
            .await
            .expect("sandboxed run completes after refused writes");
        let state_after = std::fs::read(home.state_file()).expect("read state.json after");
        let history_after = std::fs::read(home.history_file()).expect("read history.db after");
        assert_eq!(state_after, state_before, "state.json bytes must be identical");
        assert_eq!(history_after, history_before, "history.db bytes must be identical");
    }

    /// Fake CLI of the ref-isolation test: records whether each shared git ref is writable from the sandboxed run and
    /// commits on the run's own branch. Its report goes to the task's `sandbox-report.txt`, as in the other fake CLIs.
    const FAKE_REF_CLI_SCRIPT: &str = r#"#!/usr/bin/env bash
set -uo pipefail

task_id="$(basename "$PWD")"
report="$AGENTS_HOME/tasks/$task_id/sandbox-report.txt"
: > "$report"
record() {
    printf '%s=%s\n' "$1" "$2" >> "$report"
}

mkdir -p .agent
cat > .agent/plan.md <<'PLAN'
Sandbox ref plan.

1. Work
[>] 1.1 Record ref proof
PLAN

common="$(git rev-parse --path-format=absolute --git-common-dir)"
for target in \
    "refs/heads/agents/other/x" \
    "refs/remotes/origin/main" \
    "refs/team-agents/published/fixture" \
    "packed-refs.d/packed-refs"; do
    path="$common/$target"
    if err="$( { : >> "$path"; } 2>&1 )"; then
        record "write_${target//[\/.]/_}" "allowed"
    elif [[ "$err" == *"Permission denied"* ]]; then
        record "write_${target//[\/.]/_}" "refused"
    else
        record "write_${target//[\/.]/_}" "failed"
    fi
done

echo "proof" > ref-proof.txt
git add ref-proof.txt
if git commit -q -m 'Record ref proof' -m 'Step: 1.1' 2>/dev/null; then
    record own_commit ok
else
    record own_commit failed
fi
record report_complete ok
printf '{"type":"system","subtype":"init","session_id":"sandbox-ref-1"}\n'
printf '{"type":"result","subtype":"success","session_id":"sandbox-ref-1","result":"Ref checks completed.\\nSTATUS: DONE"}\n'
"#;

    #[test]
    fn sandboxed_run_ref_writes_are_isolated() {
        let (fs_write, _, _, _, _) = host_caps();
        let mut world = SandboxWorld::new(Some("writes"));
        let fake_cli = world
            .home
            .parent()
            .expect("sandbox root")
            .join("bin/cli/fake-claude.sh");
        std::fs::write(&fake_cli, FAKE_REF_CLI_SCRIPT).expect("write ref fake cli");

        // Shared refs the run must not move: loose refs (kept by `--no-prune`), a packed file, and the packed-refs
        // relocation directory that a run must not write.
        let common = world.repo.join(".git");
        git(&world.repo, &["update-ref", "refs/heads/agents/other/x", "HEAD"]);
        git(
            &world.repo,
            &["update-ref", "refs/team-agents/published/fixture", "HEAD"],
        );
        git(&world.repo, &["pack-refs", "--all", "--no-prune"]);
        std::fs::create_dir_all(common.join("packed-refs.d")).expect("packed-refs.d");
        std::fs::write(common.join("packed-refs.d/packed-refs"), "").expect("packed-refs.d/packed-refs");
        let protected = [
            "refs/heads/agents/other/x",
            "refs/remotes/origin/main",
            "refs/team-agents/published/fixture",
        ];
        let before: Vec<String> = protected.iter().map(|name| ref_value(&world.repo, name)).collect();

        let _daemon_pid = world.start(None);
        let started = world.agent(&["run", "claude-1", "Check shared Git refs"]);
        assert!(
            started.status.success(),
            "agent run failed: {}",
            String::from_utf8_lossy(&started.stderr)
        );
        let task = world.first_task_id();

        if !fs_write {
            eventually("task fails without Landlock", &world.progress_files(), || {
                let st = world.status_tasks();
                st.contains(&task) && st.contains("failed")
            });
            return;
        }

        world.wait_task_finished(&task);
        let report = world.parse_report(&task);
        for key in [
            "write_refs_heads_agents_other_x",
            "write_refs_remotes_origin_main",
            "write_refs_team-agents_published_fixture",
            "write_packed-refs_d_packed-refs",
        ] {
            assert_eq!(
                report.get(key).map(String::as_str),
                Some("refused"),
                "{key} in {report:?}"
            );
        }
        assert_eq!(report.get("own_commit").map(String::as_str), Some("ok"), "{report:?}");

        let after: Vec<String> = protected.iter().map(|name| ref_value(&world.repo, name)).collect();
        assert_eq!(after, before, "protected refs must not move");
        let branch = format!("agents/claude-1/{task}");
        let subject = git_output(&world.repo, &["log", "-1", "--format=%s", &branch]);
        assert_eq!(subject.trim(), "Record ref proof", "own branch {branch}");
    }

    /// Fake CLI of the merge test: commits its own work, then merges `origin/main` as the base the daemon fetched
    /// before the start, and records the base's tip and the merge's outcome.
    const FAKE_MERGE_CLI_SCRIPT: &str = r#"#!/usr/bin/env bash
set -uo pipefail

task_id="$(basename "$PWD")"
report="$AGENTS_HOME/tasks/$task_id/sandbox-report.txt"
: > "$report"
record() {
    printf '%s=%s\n' "$1" "$2" >> "$report"
}

mkdir -p .agent
cat > .agent/plan.md <<'PLAN'
Sandbox merge plan.

1. Work
[>] 1.1 Record merge proof
PLAN

record base_tip "$(git rev-parse refs/remotes/origin/main)"
echo "proof" > merge-proof.txt
git add merge-proof.txt
git commit -q -m 'Record merge proof' -m 'Step: 1.1' 2>/dev/null
if git merge -q --no-edit origin/main 2>/dev/null; then
    record merge ok
else
    record merge failed
fi
record report_complete ok
printf '{"type":"system","subtype":"init","session_id":"sandbox-merge-1"}\n'
printf '{"type":"result","subtype":"success","session_id":"sandbox-merge-1","result":"Merge checks completed.\\nSTATUS: DONE"}\n'
"#;

    /// Fake CLI of the fetch test: runs a bare `git fetch origin` in the sandbox and records its outcome and whether the
    /// remote-tracking refs moved during it. Its report goes to the task's `sandbox-report.txt`, as in the other fakes.
    const FAKE_FETCH_CLI_SCRIPT: &str = r#"#!/usr/bin/env bash
set -uo pipefail

task_id="$(basename "$PWD")"
report="$AGENTS_HOME/tasks/$task_id/sandbox-report.txt"
: > "$report"
record() {
    printf '%s=%s\n' "$1" "$2" >> "$report"
}

mkdir -p .agent
cat > .agent/plan.md <<'PLAN'
Sandbox fetch plan.

1. Work
[>] 1.1 Record fetch proof
PLAN

remotes_before="$(git for-each-ref --format='%(refname) %(objectname)' refs/remotes)"
if out=$(git fetch origin 2>&1); then
    record fetch ok
else
    record fetch "fetch_failed:$(printf '%s' "$out" | tr '\n' ' ')"
fi
remotes_after="$(git for-each-ref --format='%(refname) %(objectname)' refs/remotes)"
if [[ "$remotes_before" == "$remotes_after" ]]; then
    record remotes_unchanged ok
else
    record remotes_unchanged moved
fi
record report_complete ok
printf '{"type":"system","subtype":"init","session_id":"sandbox-fetch-1"}\n'
printf '{"type":"result","subtype":"success","session_id":"sandbox-fetch-1","result":"Fetch checks completed.\\nSTATUS: DONE"}\n'
"#;

    #[test]
    fn sandboxed_run_fetch_of_a_remote_branch_it_has_not_got_is_refused() {
        let (fs_write, _, _, _, _) = host_caps();
        let mut world = SandboxWorld::new(Some("writes"));
        let fake_cli = world
            .home
            .parent()
            .expect("sandbox root")
            .join("bin/cli/fake-claude.sh");
        std::fs::write(&fake_cli, FAKE_FETCH_CLI_SCRIPT).expect("write fetch fake cli");

        // The remote gets a branch that the daemon's pre-start fetch (origin/<base> and the task's branch) does not
        // fetch. The run's bare `git fetch origin` then has to write a new remote-tracking ref, which the sandbox
        // does not grant, so the fetch is refused whatever else the remote holds.
        git(&world.repo, &["push", "-q", "origin", "HEAD:refs/heads/agents/other/y"]);
        // The push also wrote the local remote-tracking ref; the run must be the one that creates it.
        git(&world.repo, &["update-ref", "-d", "refs/remotes/origin/agents/other/y"]);

        let _daemon_pid = world.start(None);
        let started = world.agent(&["run", "claude-1", "Fetch the remote"]);
        assert!(
            started.status.success(),
            "agent run failed: {}",
            String::from_utf8_lossy(&started.stderr)
        );
        let task = world.first_task_id();

        if !fs_write {
            eventually("task fails without Landlock", &world.progress_files(), || {
                let st = world.status_tasks();
                st.contains(&task) && st.contains("failed")
            });
            return;
        }

        world.wait_task_finished(&task);
        let report = world.parse_report(&task);
        assert!(
            report
                .get("fetch")
                .is_some_and(|outcome| outcome.starts_with("fetch_failed:")),
            "a sandboxed fetch of a new remote branch must be refused: {report:?}"
        );
        assert_eq!(
            report.get("remotes_unchanged").map(String::as_str),
            Some("ok"),
            "{report:?}"
        );
        let new_remote_ref = git_output(
            &world.repo,
            &[
                "for-each-ref",
                "--format=%(refname)",
                "refs/remotes/origin/agents/other",
            ],
        );
        assert_eq!(
            new_remote_ref, "",
            "the refused fetch must not create the remote-tracking ref"
        );
    }

    #[test]
    fn sandboxed_run_merges_the_base_the_daemon_fetched_before_its_start() {
        let (fs_write, _, _, _, _) = host_caps();
        let mut world = SandboxWorld::new(Some("writes"));
        let fake_cli = world
            .home
            .parent()
            .expect("sandbox root")
            .join("bin/cli/fake-claude.sh");
        std::fs::write(&fake_cli, FAKE_MERGE_CLI_SCRIPT).expect("write merge fake cli");

        // The remote's main moves on after the repository's last fetch: only the daemon's pre-start fetch of the base
        // brings `origin/main` to the new tip, which the run then merges.
        let advance = world.origin.with_file_name("advance");
        git(
            world.origin.parent().expect("remote dir"),
            &["clone", "-q", world.origin.to_str().expect("utf8"), "advance"],
        );
        std::fs::write(advance.join("MAIN.md"), "moved on\n").expect("write MAIN.md");
        git(&advance, &["add", "MAIN.md"]);
        git(&advance, &["commit", "-q", "-m", "Move main on"]);
        git(&advance, &["push", "-q", "origin", "HEAD:main"]);
        let remote_tip = git_output(&world.origin, &["rev-parse", "refs/heads/main"])
            .trim()
            .to_owned();

        let _daemon_pid = world.start(None);
        let started = world.agent(&["run", "claude-1", "Merge the base"]);
        assert!(
            started.status.success(),
            "agent run failed: {}",
            String::from_utf8_lossy(&started.stderr)
        );
        let task = world.first_task_id();

        if !fs_write {
            eventually("task fails without Landlock", &world.progress_files(), || {
                let st = world.status_tasks();
                st.contains(&task) && st.contains("failed")
            });
            return;
        }

        world.wait_task_finished(&task);
        let report = world.parse_report(&task);
        assert_eq!(
            report.get("base_tip").map(String::as_str),
            Some(remote_tip.as_str()),
            "the run must find origin/main at the remote's tip: {report:?}"
        );
        assert_eq!(report.get("merge").map(String::as_str), Some("ok"), "{report:?}");
        let branch = format!("agents/claude-1/{task}");
        git_output(
            &world.repo,
            &["merge-base", "--is-ancestor", remote_tip.as_str(), branch.as_str()],
        );
    }

    #[test]
    fn sandboxed_first_prompt_says_that_git_fetch_fails_in_the_sandbox() {
        let (fs_write, _, _, _, _) = host_caps();
        let mut world = SandboxWorld::new(Some("writes"));
        let fake_cli = world
            .home
            .parent()
            .expect("sandbox root")
            .join("bin/cli/fake-claude.sh");
        std::fs::write(&fake_cli, FAKE_ARGS_CLI_SCRIPT).expect("write args fake cli");

        let _daemon_pid = world.start(None);
        let started = world.agent(&["run", "claude-1", "Say what the sandbox does"]);
        assert!(
            started.status.success(),
            "agent run failed: {}",
            String::from_utf8_lossy(&started.stderr)
        );
        let task = world.first_task_id();

        if !fs_write {
            eventually("task fails without Landlock", &world.progress_files(), || {
                let st = world.status_tasks();
                st.contains(&task) && st.contains("failed")
            });
            return;
        }

        world.wait_task_finished(&task);
        let args = world.cli_args(&task);
        assert!(
            args.contains("it fails in the sandbox"),
            "the first prompt of a sandboxed run must say that git fetch fails: {args}"
        );
    }

    #[test]
    fn run_without_a_sandbox_has_no_sandbox_git_text_in_its_first_prompt() {
        let mut world = SandboxWorld::new(None);
        let fake_cli = world
            .home
            .parent()
            .expect("sandbox root")
            .join("bin/cli/fake-claude.sh");
        std::fs::write(&fake_cli, FAKE_ARGS_CLI_SCRIPT).expect("write args fake cli");

        let _daemon_pid = world.start(None);
        let started = world.agent(&["run", "claude-1", "Say what the sandbox does"]);
        assert!(
            started.status.success(),
            "agent run failed: {}",
            String::from_utf8_lossy(&started.stderr)
        );
        let task = world.first_task_id();
        world.wait_task_finished(&task);

        let args = world.cli_args(&task);
        assert!(
            !args.contains("it fails in the sandbox"),
            "a run in mode off must not be told about the sandbox: {args}"
        );
    }

    /// Fake CLI of the prompt tests: writes every argument it gets, the prompt among them, to the task's
    /// `cli-args.txt`, and finishes its plan.
    const FAKE_ARGS_CLI_SCRIPT: &str = r#"#!/usr/bin/env bash
set -uo pipefail

task_id="$(basename "$PWD")"
printf '%s\n' "$@" > "$AGENTS_HOME/tasks/$task_id/cli-args.txt"

mkdir -p .agent
cat > .agent/plan.md <<'PLAN'
Sandbox prompt plan.

1. Work
[>] 1.1 Record prompt proof
PLAN

printf '{"type":"system","subtype":"init","session_id":"sandbox-args-1"}\n'
printf '{"type":"result","subtype":"success","session_id":"sandbox-args-1","result":"Prompt checks completed.\\nSTATUS: DONE"}\n'
"#;

    /// The object a ref points to, as `git rev-parse` prints it.
    #[test]
    fn sandboxed_claude_without_its_config_dir_does_not_start() {
        let mut world = SandboxWorld::new(Some("writes"));
        world.config_dir = None;
        let _daemon_pid = world.start(None);

        let started = world.agent(&["run", "claude-1", "Write without a config dir"]);
        assert!(
            started.status.success(),
            "agent run failed: {}",
            String::from_utf8_lossy(&started.stderr)
        );
        let task = world.first_task_id();

        // Without CLAUDE_CONFIG_DIR the run would write ~/.claude, so the daemon refuses the start: the task fails
        // before its CLI runs, and the failure names the variable to set.
        eventually("the task fails before its CLI starts", &world.progress_files(), || {
            let st = world.status_tasks();
            st.contains(&task) && st.contains("failed")
        });
        assert!(
            !world.home.join("tasks").join(&task).join("cli-args.txt").exists(),
            "the CLI must not start without its config directory"
        );
        assert!(
            files_under_contain(&world.home, "set CLAUDE_CONFIG_DIR in [accounts."),
            "the refusal must name CLAUDE_CONFIG_DIR and the account"
        );
    }

    /// Whether any file below `root` holds `needle` as bytes; the daemon records a failure in its files and history.
    fn files_under_contain(root: &Path, needle: &str) -> bool {
        let Ok(entries) = std::fs::read_dir(root) else {
            return false;
        };
        entries.filter_map(Result::ok).any(|entry| {
            let path = entry.path();
            if path.is_dir() {
                files_under_contain(&path, needle)
            } else {
                std::fs::read(&path).is_ok_and(|bytes| String::from_utf8_lossy(&bytes).contains(needle))
            }
        })
    }

    fn ref_value(repo: &Path, name: &str) -> String {
        git_output(repo, &["rev-parse", name]).trim().to_owned()
    }

    /// The standard output of a git command in `dir`; a failed command fails the test.
    fn git_output(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .expect("git");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("utf8")
    }
    mod cache_isolation;
    mod hosted;

    /// Item 7.1: the probes the fake CLI makes for temporary files, Serena's data, the test lock and the sockets, run in
    /// a sandboxed run of `mode`; returns the task's directory and its report.
    fn run_probes(world: &mut SandboxWorld) -> (PathBuf, BTreeMap<String, String>) {
        let _daemon_pid = world.start(None);
        let started = world.agent(&["run", "claude-1", "Probe the temporary directories and sockets"]);
        assert!(
            started.status.success(),
            "agent run failed: {}",
            String::from_utf8_lossy(&started.stderr)
        );
        let task = world.first_task_id();
        world.wait_task_finished(&task);
        (world.home.join("tasks").join(&task), world.parse_report(&task))
    }

    fn report_is(report: &BTreeMap<String, String>, key: &str, expected: &str) {
        assert_eq!(
            report.get(key).map(String::as_str),
            Some(expected),
            "{key} in {report:?}"
        );
    }

    // K1, K2: a sandboxed run writes its temporary files into its own private directory and cannot write the shared
    // temporary directory or the Serena home of `~`; its Serena home is the task's own.
    #[test]
    fn sandboxed_run_keeps_temporary_files_and_serena_data_in_its_private_places() {
        let (fs_write, _, _, _, _) = host_caps();
        if !fs_write {
            return;
        }
        let mut world = SandboxWorld::new(Some("writes"));
        std::fs::create_dir_all(world.fake_home.join(".serena")).expect("serena home of the human");
        let (task_dir, report) = run_probes(&mut world);
        let private = agent_core::sandbox::cli_socket_root().join(task_dir.file_name().expect("task name"));

        report_is(&report, "tmpdir_write", "ok");
        assert_eq!(
            std::fs::read_to_string(private.join("x")).expect("the temporary file lands in the private directory"),
            "tmp\n"
        );
        assert_eq!(report.get("tmpdir_value").map(String::as_str), private.to_str());
        report_is(&report, "shared_tmp_write", "refused");
        assert_eq!(
            report.get("serena_home").map(String::as_str),
            task_dir.join("cache/serena").to_str()
        );
        report_is(&report, "serena_home_dir_write", "refused");
        assert!(
            !world.fake_home.join(".serena/x").exists(),
            "~/.serena must not be written"
        );
    }

    // K1: in `full` a sandboxed run connects to no socket in its temporary root, but to the daemon's socket.
    #[test]
    fn sandboxed_full_run_connects_to_no_socket_in_tmp_but_to_agent_sock() {
        let (fs_write, _, _, _, unix_paths) = host_caps();
        if !fs_write {
            return;
        }
        let mut world = SandboxWorld::new(Some("full"));
        let root = world.home.parent().expect("test root").to_path_buf();
        std::fs::create_dir_all(root.join("run-sock")).expect("socket dir");
        // Listening keeps the socket connectable for the whole run; the listener is dropped with the test.
        let _listener = std::os::unix::net::UnixListener::bind(root.join("run-sock/s")).expect("listen");
        let (task_dir, report) = run_probes(&mut world);
        // Without the `unix_paths` scope on the host, the run cannot refuse a pathname socket: that check is skipped.
        if unix_paths {
            let status = std::fs::read_to_string(task_dir.join("sandbox-status")).expect("sandbox status");
            assert!(
                status.contains("unix_paths"),
                "the run must enforce unix_paths: {status}"
            );
            report_is(&report, "tmp_socket_connect", "refused");
        }
        report_is(&report, "bus_socket_connect", "ok");
    }

    // K4: a lock file and its queue directory named in `extra_writable` are writable; the file beside them is not.
    #[test]
    fn sandboxed_run_writes_the_test_lock_paths_it_names_and_nothing_beside_them() {
        let (fs_write, _, _, _, _) = host_caps();
        if !fs_write {
            return;
        }
        let mut world = SandboxWorld::new(Some("writes"));
        let locks = world.home.parent().expect("test root").join("locks");
        let queue = locks.join(".make.command.lck.queue");
        std::fs::create_dir_all(&queue).expect("queue directory");
        std::fs::write(locks.join(".make.command.lck"), "").expect("lock file");
        let agents_toml = std::fs::read_to_string(world.home.join("agents.toml")).expect("agents.toml");
        std::fs::write(
            world.home.join("agents.toml"),
            agents_toml.replace(
                "extra_writable = [",
                &format!(
                    "extra_writable = [\"{}\", \"{}\", ",
                    locks.join(".make.command.lck").display(),
                    queue.display()
                ),
            ),
        )
        .expect("agents.toml with the lock paths");
        let (_task_dir, report) = run_probes(&mut world);

        report_is(&report, "lock_file_write", "ok");
        report_is(&report, "lock_queue_mkdir", "ok");
        report_is(&report, "lock_beside_write", "refused");
        assert!(queue.join("slot-1").is_dir(), "a place in the queue is created");
        assert!(
            !locks.join("beside").exists(),
            "no file beside the lock paths is created"
        );
    }

    /// Fake CLI of the read-isolation test: names its TMPDIR, writes a file in it, and tries to read another task's
    /// directory beside it under the socket root.
    const OTHER_TMP_PROBE_CLI: &str = r#"#!/usr/bin/env bash
set -uo pipefail
task_id="$(basename "$PWD")"
report="$AGENTS_HOME/tasks/$task_id/sandbox-report.txt"
: > "$report"
record() { printf '%s=%s\n' "$1" "$2" >> "$report"; }
record tmpdir_value "$TMPDIR"
if printf 'own\n' > "$TMPDIR/own" 2>/dev/null; then record own_tmpdir_write ok; else record own_tmpdir_write refused; fi
other="$(dirname "$TMPDIR")/__OTHER_TASK__"
if cat "$other/secret" >/dev/null 2>&1; then record other_tmpdir_read unexpectedly_read; else record other_tmpdir_read refused; fi
printf '{"type":"system","subtype":"init","session_id":"sandbox-sess-1"}\n'
printf '{"type":"result","subtype":"success","session_id":"sandbox-sess-1","result":"Probed.\\nSTATUS: DONE"}\n'
"#;

    // R1, R4: a run's TMPDIR is its own directory under the socket root, and another task's directory there is not
    // readable in `full`.
    #[test]
    fn a_run_cannot_read_another_tasks_temporary_dir() {
        use std::os::unix::fs::DirBuilderExt as _;

        let (fs_write, fs_read, _, _, _) = host_caps();
        if !fs_write || !fs_read {
            return;
        }
        let mut world = SandboxWorld::new(Some("full"));
        let fake_cli = world.home.parent().expect("test root").join("bin/cli/fake-claude.sh");
        let root = agent_core::sandbox::cli_socket_root();
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&root)
            .expect("create private socket root");
        // A temporary fixture under the shared socket root: a unique name avoids colliding with a leftover
        // directory, and its guard removes it even when an assertion panics.
        let other = tempfile::Builder::new()
            .prefix("task-20261209-010000-")
            .tempdir_in(&root)
            .expect("create another task's private directory");
        std::fs::set_permissions(other.path(), std::fs::Permissions::from_mode(0o700))
            .expect("make another task's directory private");
        std::fs::write(other.path().join("secret"), "other task secret\n").expect("write other task secret");
        let other_name = other
            .path()
            .file_name()
            .expect("other task name")
            .to_str()
            .expect("utf8");
        std::fs::write(fake_cli, OTHER_TMP_PROBE_CLI.replace("__OTHER_TASK__", other_name))
            .expect("write other-tmp probe cli");
        let (task_dir, report) = run_probes(&mut world);
        let task = task_dir.file_name().expect("task name").to_str().expect("utf8");
        let own = agent_core::sandbox::cli_socket_root().join(task);
        assert_eq!(report.get("tmpdir_value").map(String::as_str), own.to_str());
        report_is(&report, "own_tmpdir_write", "ok");
        report_is(&report, "other_tmpdir_read", "refused");
        assert_eq!(
            std::fs::read_to_string(other.path().join("secret")).expect("read other task secret"),
            "other task secret\n"
        );
    }

    /// Fake CLI that starts a daemon inside the sandboxed run, with its home under the run's TMPDIR, and runs one task
    /// of that daemon. `__AGENTBUS__` is replaced with the built `agentbus` binary.
    const NESTED_DAEMON_CLI: &str = r#"#!/usr/bin/env bash
set -uo pipefail
task_id="$(basename "$PWD")"
report="$AGENTS_HOME/tasks/$task_id/sandbox-report.txt"
: > "$report"
record() { printf '%s=%s\n' "$1" "$2" >> "$report"; }
record tmpdir_value "$TMPDIR"
home="$TMPDIR/daemon-home"
repo="$TMPDIR/example"
origin="$TMPDIR/example.git"
cli="$TMPDIR/nested-cli.sh"
mkdir -p "$home/home" "$home/claude-config" "$repo"
cp -R "$AGENTS_HOME/prompts" "$home/prompts"
cat > "$cli" <<'CLI'
#!/usr/bin/env bash
printf '{"type":"system","subtype":"init","session_id":"nested-1"}\n'
printf '{"type":"result","subtype":"success","session_id":"nested-1","result":"Done.\\nSTATUS: DONE"}\n'
CLI
chmod 755 "$cli"
cat > "$home/agents.toml" <<EOF
[sandbox]
mode = "off"
[agents.claude-1]
cli = "claude"
account = "fixture"
[plan]
bounces = 0
[tiers]
normal = ["claude-1"]
[binaries]
claude = "$cli"
agentbus = "__AGENTBUS__"
[accounts.fixture]
owner = "claude"
[accounts.fixture.env]
CLAUDE_CONFIG_DIR = "$home/claude-config"
[accounts.inv]
owner = "inv"
[investigators.inv-1]
cli = "claude"
account = "inv"
[investigators.inv-2]
cli = "claude"
account = "inv"
[repos.example]
base_branch = "main"
gate = ["true"]
[disk]
low_free_gb = 0
min_free_gb = 0
EOF
cat > "$home/secrets.toml" <<EOF
[agent_env]
HOME = "$home/home"
EOF
chmod 600 "$home/secrets.toml"
git init -q --bare -b main "$origin"
git -C "$repo" init -q -b main
git -C "$repo" config user.name "Fixture"
git -C "$repo" config user.email "fixture@example.com"
git -C "$repo" config commit.gpgsign false
printf 'hello\n' > "$repo/README.md"
git -C "$repo" add README.md
git -C "$repo" commit -q -m Initial
git -C "$repo" remote add origin "$origin"
git -C "$repo" push -q origin main
AGENTS_HOME="$home" agent daemon --prompts-dir "$home/prompts" >"$home/daemon.out" 2>"$home/daemon.err" &
daemon_pid=$!
cleanup() {
    kill -TERM "$daemon_pid" 2>/dev/null || true
    wait "$daemon_pid" 2>/dev/null || true
}
trap cleanup EXIT
for _ in $(seq 1 100); do
    if [ -S "$home/agent.sock" ]; then break; fi
    sleep 0.05
done
if AGENTS_HOME="$home" agent status >/dev/null 2>&1; then record nested_daemon_status ok; else record nested_daemon_status failed; fi
if (cd "$repo" && AGENTS_HOME="$home" agent run claude-1 "Nested daemon task") >/dev/null 2>&1; then
    record nested_run_started ok
else
    record nested_run_started failed
fi
nested_task=""
for _ in $(seq 1 100); do
    nested_task="$(ls "$home/tasks" 2>/dev/null | grep '^task-' | head -n 1 || true)"
    if [ -n "$nested_task" ]; then break; fi
    sleep 0.05
done
state_line=""
if [ -n "$nested_task" ]; then
    for _ in $(seq 1 200); do
        st="$(AGENTS_HOME="$home" agent status --task 2>/dev/null || true)"
        state_line="$(printf '%s\n' "$st" | grep -F "$nested_task" | grep -Ev 'running|queued' | grep -E 'done|waiting|sleeping|failed' | head -n 1 || true)"
        if [ -n "$state_line" ]; then break; fi
        sleep 0.05
    done
fi
if [ -n "$state_line" ]; then
    if printf '%s\n' "$state_line" | grep -q 'failed'; then record nested_task_finished failed; else record nested_task_finished ok; fi
else
    record nested_task_finished timeout
fi
printf '{"type":"system","subtype":"init","session_id":"sandbox-sess-1"}\n'
printf '{"type":"result","subtype":"success","session_id":"sandbox-sess-1","result":"Nested daemon probed.\\nSTATUS: DONE"}\n'
"#;

    // R1, R3: a daemon started inside a sandboxed run has its home under the run's TMPDIR, and its bus socket path
    // fits the 107-byte limit.
    #[test]
    fn a_test_daemon_starts_inside_a_sandboxed_run() {
        let (fs_write, _, _, _, _) = host_caps();
        if !fs_write {
            return;
        }
        let mut world = SandboxWorld::new(Some("writes"));
        let script = NESTED_DAEMON_CLI.replace("__AGENTBUS__", agentbus_binary().to_str().expect("utf8 agentbus path"));
        let fake_cli = world.home.parent().expect("test root").join("bin/cli/fake-claude.sh");
        std::fs::write(fake_cli, script).expect("write nested-daemon cli");
        let (task_dir, report) = run_probes(&mut world);
        let task = task_dir.file_name().expect("task name").to_str().expect("utf8");
        let tmpdir = agent_core::sandbox::cli_socket_root().join(task);
        assert_eq!(report.get("tmpdir_value").map(String::as_str), tmpdir.to_str());
        report_is(&report, "nested_daemon_status", "ok");
        report_is(&report, "nested_run_started", "ok");
        report_is(&report, "nested_task_finished", "ok");
        let bus_socket_suffix = "/daemon-home/sockets/bus-task-20261209-100000-a1b2.sock";
        assert!(
            tmpdir.as_os_str().len() + bus_socket_suffix.len() <= 107,
            "the run's temporary directory {tmpdir:?} leaves no room for a nested daemon's bus socket"
        );
    }
}

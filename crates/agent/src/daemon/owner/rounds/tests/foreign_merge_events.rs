//! The provocation of `commit_refused_foreign_merge` through production code: a run of a team that publishes every
//! item from its own branch whose stand-in CLI merges a branch of another item, so that the `commit-msg` hook of the
//! run refuses the merge, the guard leaves the refusal in the run's directory, and the daemon reads it back when the
//! run's process is gone and puts the event into `daemon_logs`.

use std::collections::BTreeSet;
use std::path::Path;
use std::str::FromStr;
use std::time::{Duration, Instant};

use agent_core::config::AbsolutePath;
use agent_core::log::{LogEntry, LogEvent, LogLevel};
use agent_core::local_time::Zone;
use agent_core::state::MergeMode;
use agent_runtime::clock::SharedClock;
use agent_runtime::history::Reader;
use agent_runtime::run::RunTimings;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::rig::{ONE, PATIENCE, Rig, TickingClock, git, investigator, normal};
use crate::daemon::{DaemonError, DaemonSetup, Surroundings, Timings, run_in};

/// A reviewer that never answers: nothing else of the team writes the log of this provocation.
const SILENT: &str = "sleep";

/// What a script of the stand-in CLI starts with: commits without signing.
const PRELUDE: &str = "set -eu\ncommit() { git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false commit -q \"$@\"; }\n";

/// The rows of `daemon_logs` in the history file of the home of `rig`.
fn logs(rig: &Rig) -> Vec<LogEntry> {
    Reader::open(&rig.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap()
}

/// The text of the field `name` of `entry`.
fn field<'a>(entry: &'a LogEntry, name: &str) -> &'a str {
    entry
        .fields()
        .get(name)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_else(|| panic!("{} has no text field {name}: {entry:?}", entry.event()))
}

/// The configuration of the provocation: the repository has the table that switches its commit guard's judging on
/// (the guard asks only when the repository has checks), and publishes every item from its own branch — which is what
/// makes the daemon tell the run `AGENT_PUBLICATION=per-item`, and the guard judge the merge. The home also gets the
/// prompt catalog of the repository, from which the guard renders its refusal texts.
fn configure(rig: &Rig) {
    let text = std::fs::read_to_string(rig.home.config_file()).unwrap();
    let publication = text.replace(
        "[repos.example]\n",
        "[repos.example]\npublication = \"per-item\"\n",
    );
    assert_ne!(publication, text, "the repository of the rig is not configured");
    let configured = format!(
        "{publication}[repos.example.checks]\ntest_paths = [\"tests/\"]\n"
    );
    std::fs::write(rig.home.config_file(), configured).unwrap();
    std::os::unix::fs::symlink(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
        rig.home.prompts_dir(),
    )
    .unwrap();
}

/// The absolute directory that holds the `agent` executable the hook of a run runs: the profile directory above this
/// test's own executable, where cargo builds the binary of the package beside its tests. The default of the daemon
/// (`resolve_agent_binary_dir`) is the directory of the running executable, which in a test run is `deps/` and holds
/// no program called `agent`; every hook of it would answer `skipped no-agent`.
fn guard_agent_dir() -> AbsolutePath {
    let this = std::env::current_exe()
        .expect("the test executable has a path")
        .canonicalize()
        .expect("the test executable can be canonicalised");
    let profile = this
        .parent()
        .and_then(Path::parent)
        .unwrap_or_else(|| panic!("cannot read the profile directory of {}", this.display()));
    let agent = profile.join("agent");
    assert!(
        std::fs::metadata(&agent).is_ok_and(|meta| meta.is_file()),
        "the agent binary the guard would run is missing: {}",
        agent.display()
    );
    AbsolutePath::from_str(profile.to_str().expect("the profile directory is text"))
        .expect("the profile directory is absolute text")
}

/// The setup of the daemon: like `Rig`'s own, with the binary directory the guard's hook needs.
fn guard_setup(rig: &Rig) -> DaemonSetup {
    DaemonSetup {
        local_offset: time::UtcOffset::UTC,
        home: rig.home.clone(),
        prompts_dir: Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
        clock: SharedClock::new(TickingClock::new()),
        zone: Zone::Fixed(time::UtcOffset::UTC),
        timings: Some(Timings {
            tick: Duration::from_millis(25),
            run: RunTimings {
                poll: Duration::from_millis(20),
                hang: Duration::from_secs(20),
                stop_grace: Duration::from_secs(5),
            },
        }),
        agent_binary_dir: Some(guard_agent_dir()),
    }
}

/// The surroundings of the daemon: this process, and the measure of free disk space the rig fakes.
fn guard_surroundings(rig: &Rig) -> Surroundings {
    Surroundings {
        free_space: agent_runtime::disk::SharedFreeSpace::new(rig.free_space.clone()),
        ..Surroundings::from_process()
    }
}

/// A running daemon of the provocation: the token that stops it, and the handle awaited for how it ended.
struct GuardDaemon {
    /// Cancels the daemon's loop when stopped.
    shutdown: CancellationToken,
    /// The daemon task itself.
    daemon: JoinHandle<Result<(), DaemonError>>,
}

impl GuardDaemon {
    /// Stops the daemon and returns how it ended.
    async fn stop(self) -> Result<(), DaemonError> {
        self.shutdown.cancel();
        self.daemon.await.unwrap()
    }
}

/// Starts the daemon of the provocation and waits until its socket is there, as `Rig::start` does, but with the
/// setup that gives the guard its binary.
async fn start_with_guard(rig: &Rig) -> GuardDaemon {
    let shutdown = CancellationToken::new();
    let socket = rig.home.socket_file();
    let deadline = Instant::now() + PATIENCE;
    'attempts: loop {
        let daemon = tokio::spawn(run_in(
            guard_setup(rig),
            guard_surroundings(rig),
            shutdown.clone(),
        ));
        while !socket.exists() {
            if daemon.is_finished() {
                match daemon.await.unwrap() {
                    Err(DaemonError::AlreadyRunning { .. }) if Instant::now() < deadline => {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                        continue 'attempts;
                    }
                    ended => panic!("the daemon ended at its start: {ended:?}"),
                }
            }
            assert!(Instant::now() < deadline, "timed out waiting for the socket");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        return GuardDaemon { shutdown, daemon };
    }
}

/// Writes the script of the stand-in CLI: a branch of another item is made, the item's branch diverges from it, and
/// the merge of that branch must be refused by the hook — the script fails when the merge is made.
fn write_script(rig: &Rig) {
    let dir = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&dir).unwrap();
    let body = "\
echo foreign > foreign.txt\n\
git add foreign.txt\n\
commit -m 'The work of another item'\n\
git branch other-item\n\
git reset --hard -q HEAD~1\n\
echo own > own.txt\n\
git add own.txt\n\
commit -m 'The work of this item'\n\
if git merge --no-edit other-item; then\n\
\techo 'the merge of another item was made, it must be refused' >&2\n\
\texit 1\n\
fi\n\
git merge --abort\n";
    std::fs::write(dir.join("merge-foreign.sh"), format!("{PRELUDE}{body}")).unwrap();
}

/// Provokes the event through the whole chain and adds it to `observed` once its row is in the log.
pub(super) async fn record_foreign_merge_refused(observed: &mut BTreeSet<LogEvent>) {
    let rig = Rig::new(
        &[
            investigator("inv-lead", "sleep"),
            normal("claude-1", "script:merge-foreign"),
            investigator("inv-r1", SILENT),
            investigator("inv-r2", SILENT),
        ],
        5,
        false,
    )
    .await;
    configure(&rig);
    write_script(&rig);
    let daemon = start_with_guard(&rig).await;
    rig.run(
        &["inv-lead", "claude-1"],
        ONE,
        MergeMode::NoMerge,
        Some("inv-lead"),
    )
    .await;
    rig.wait_for("the refused foreign merge of the run to be logged", || {
        logs(&rig)
            .iter()
            .any(|entry| entry.event() == LogEvent::CommitRefusedForeignMerge)
    })
    .await;
    daemon.stop().await.unwrap();

    let rows = logs(&rig);
    let refused = rows
        .iter()
        .find(|entry| entry.event() == LogEvent::CommitRefusedForeignMerge)
        .expect("the refusal must be in the log");
    assert_eq!(refused.level(), LogLevel::Warn, "{refused:?}");
    let merged = field(refused, "merged");
    assert_eq!(
        merged,
        git(&rig.repo, &["rev-parse", "other-item"]),
        "the logged commit must be the branch's the run merged"
    );
    assert_eq!(field(refused, "base"), "main");
    assert!(refused.task().is_some(), "{refused:?}");
    assert!(refused.run().is_some(), "{refused:?}");
    observed.insert(LogEvent::CommitRefusedForeignMerge);
}

// Rule: a run of a team that publishes per item whose CLI merges another item's branch is refused by its hook, and
// the daemon records the refusal as `commit_refused_foreign_merge` with the merged commit and the base branch.
#[tokio::test]
async fn a_foreign_merge_the_run_refused_is_logged_with_its_commit_and_base() {
    let mut observed = BTreeSet::new();
    record_foreign_merge_refused(&mut observed).await;
    assert_eq!(
        observed,
        BTreeSet::from([LogEvent::CommitRefusedForeignMerge])
    );
}
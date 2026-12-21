//! A daemon in a temporary home for the tests of the autopilot: a scratch repository with a bare `origin`, a fake
//! GitHub, a stand-in for the model CLI that does what each agent's scenario says, and the real `agentbus` when a team
//! needs one.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command as Process;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use agent_core::config::AbsolutePath;
use agent_core::ids::{AgentName, Clock, TaskId, TeamId};
use agent_core::protocol::{AgentList, Client, Command, Reply, RunRequest};
use agent_core::state::{ItemPhase, MergeMode, State, TaskListText};
use agent_core::status::TaskStatus;
use agent_runtime::clock::SharedClock;
use agent_runtime::history::HistoryLayer;
use agent_runtime::run::RunTimings;
use agent_runtime::store::{Home, StateStore, StoreError};
use time::UtcDateTime;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::fake_github::{ACCOUNT, FakeGitHub};
use super::patience::{Patience, Wait};
use crate::client::Connection;
use crate::daemon::{DaemonError, DaemonSetup, Surroundings, Timings, run_in, run_with_rng_and_log_layer};

/// The failure bound for waits on a single run or file.
pub(super) const PATIENCE: Duration = Duration::from_secs(60);

/// The bound of `state_where`, three times `PATIENCE`: it waits for a state the whole team reaches through several
/// agent runs, GitHub pulls and round transitions, so under a loaded gate it can legitimately take longer than the
/// rest of the rig (see the review note on the split-execution round-open waits). The timeout it reports names the
/// state it waited for.
pub(super) const STATE_PATIENCE: Duration = Duration::from_secs(180);

/// How often a wait of the rig looks at the files of the daemon and at the state it waits for.
const POLL: Duration = Duration::from_millis(10);

/// The store of `rig`, open; a lock that another store has just released can still be held a few milliseconds by a
/// child that inherited its open file description between fork and exec, so retry a `HomeLocked`.
pub(super) async fn open_store(rig: &Rig) -> Arc<StateStore> {
    let deadline = std::time::Instant::now() + PATIENCE;
    loop {
        match StateStore::open(rig.home.clone()).await {
            Ok(store) => return Arc::new(store),
            Err(StoreError::HomeLocked { path }) => {
                assert!(
                    std::time::Instant::now() < deadline,
                    "timed out waiting for the lock of the home to free: {}",
                    path.display(),
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(error) => panic!("cannot open the home store: {error}"),
        }
    }
}

/// Two features that do not wait for each other would start both items at once; this chain starts the second item when
/// the first is merged.
pub(super) const CHAIN: &str = "\
Build the thing.

1. First
[ ] 1.1 The first item
    Do the first thing in the repository.
    Expected result:
    - the first thing works
    Checks:
    - run the first thing
[ ] 1.2 The second item
    Do the second thing in the repository.
    Expected result:
    - the second thing works
";

/// A list with one item.
pub(super) const ONE: &str = "\
Build the thing.

1. First
[ ] 1.1 The first item
    Do the first thing in the repository.
    Expected result:
    - the first thing works
    Checks:
    - run the first thing
";

/// A list of two features that do not wait for each other, with one item each.
pub(super) const PARALLEL: &str = "\
Build the things.

1. First
[ ] 1.1 One
    Do one.

2. Second
[ ] 2.1 Two
    Do two.
";

/// A clock whose every reading is a second later than the one before: the events of a test have an order that whole
/// seconds of the system clock would blur.
#[derive(Debug, Clone)]
pub(super) struct TickingClock {
    /// The first reading, in seconds since the epoch.
    start: i64,
    /// How many readings there were.
    ticks: Arc<AtomicU32>,
}

impl TickingClock {
    /// A clock that starts now.
    pub(super) fn new() -> Self {
        Self {
            start: UtcDateTime::now().unix_timestamp(),
            ticks: Arc::new(AtomicU32::new(0)),
        }
    }
}

impl Clock for TickingClock {
    fn now(&self) -> UtcDateTime {
        let tick = self.ticks.fetch_add(1, Ordering::SeqCst);
        UtcDateTime::from_unix_timestamp(self.start + i64::from(tick)).unwrap()
    }
}

/// An agent of the configuration and what its stand-in CLI does, run after run (see `team-cli.sh`).
#[derive(Debug, Clone)]
pub(super) struct Agent {
    /// The name.
    pub(super) name: &'static str,
    /// Whether it is an investigator.
    pub(super) investigator: bool,
    /// The actions of its runs, comma separated.
    pub(super) scenario: &'static str,
    /// The agent's own `max_context` in tokens, written into its table when it is set; `None` leaves it out, so the
    /// `[session]` bound applies.
    pub(super) max_context: Option<u64>,
}

/// A normal agent.
pub(super) fn normal(name: &'static str, scenario: &'static str) -> Agent {
    Agent {
        name,
        investigator: false,
        scenario,
        max_context: None,
    }
}

/// A normal agent with its own bound `max_context` in tokens.
pub(super) fn bounded(name: &'static str, scenario: &'static str, max_context: u64) -> Agent {
    Agent {
        max_context: Some(max_context),
        ..normal(name, scenario)
    }
}

/// An investigator.
pub(super) fn investigator(name: &'static str, scenario: &'static str) -> Agent {
    Agent {
        name,
        investigator: true,
        scenario,
        max_context: None,
    }
}

/// Runs git for the setup and the checks of a test and returns its trimmed output.
pub(super) fn git(dir: &Path, args: &[&str]) -> String {
    let output = Process::new("git")
        .args(["-c", "commit.gpgsign=false", "-c", "protocol.file.allow=always"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Fixture Author")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
        .env("GIT_COMMITTER_NAME", "Fixture Author")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim_end().to_owned()
}

fn abs(path: &Path) -> AbsolutePath {
    AbsolutePath::from_str(path.to_str().unwrap()).unwrap()
}

/// A fixture script of the `agent` crate.
fn fixture_script(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

/// A daemon in a temporary home.
pub(super) struct Rig {
    _dir: tempfile::TempDir,
    pub(super) home: Home,
    /// The checkout the teams are started from, with a bare `origin`.
    pub(super) repo: PathBuf,
    /// The bare repository that stands for GitHub's.
    pub(super) origin: PathBuf,
    pub(super) github: FakeGitHub,
    shutdown: CancellationToken,
    daemon: Option<JoinHandle<Result<(), DaemonError>>>,
    clock: TickingClock,
    pub(super) free_space: agent_runtime::disk::FakeFreeSpace,
    zone: agent_core::local_time::Zone,
    /// Run hang timeout passed to [`DaemonSetup`]; defaults to 20 s.
    hang: Duration,
}

impl Rig {
    /// A home with these agents, the repository `example`, a fake GitHub and the token of its account; the daemon is
    /// not started. `fix_passes` is `[review] fix_passes`; `bus` is whether the agents get the real `agentbus`.
    pub(super) async fn new(agents: &[Agent], fix_passes: u32, bus: bool) -> Self {
        drop(
            tracing_subscriber::fmt()
                .with_writer(std::io::stderr)
                .with_test_writer()
                .try_init(),
        );
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let home = Home::new(&abs(&root.join("home")));
        std::fs::create_dir_all(home.root()).unwrap();
        let origin = root.join("octo").join("example.git");
        std::fs::create_dir_all(&origin).unwrap();
        git(&origin, &["init", "-q", "--bare", "-b", "main"]);
        let repo = root.join("example");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("README.md"), "Hello\n").unwrap();
        git(&repo, &["add", "README.md"]);
        git(&repo, &["commit", "-q", "-m", "First"]);
        git(&repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
        git(&repo, &["push", "-q", "origin", "main"]);
        let github = FakeGitHub::start(&origin).await.unwrap();
        std::fs::write(
            home.config_file(),
            config(agents, &github.url(), fix_passes, &home, bus),
        )
        .unwrap();
        let secrets = home.root().join("secrets.toml");
        std::fs::write(&secrets, "github_token = \"ghp_test_token_0123\"\n").unwrap();
        std::fs::set_permissions(&secrets, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
        let free_space = agent_runtime::disk::FakeFreeSpace::new(200 * 1024 * 1024 * 1024);
        let zone = if bus && agents.iter().any(|agent| agent.scenario.starts_with("fail")) {
            agent_core::local_time::Zone::Utc
        } else {
            agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC)
        };
        Self {
            _dir: dir,
            home,
            repo,
            origin,
            github,
            shutdown: CancellationToken::new(),
            daemon: None,
            clock: TickingClock::new(),
            free_space,
            zone,
            hang: Duration::from_secs(20),
        }
    }

    /// Sets the run hang timeout used by [`Self::setup`] without changing the 20 s default of [`Self::new`].
    pub(super) fn with_hang(mut self, hang: Duration) -> Self {
        self.hang = hang;
        self
    }

    /// The surroundings of this daemon: the environment of the process, with the fake measure of free disk space.
    fn surroundings(&self) -> Surroundings {
        Surroundings {
            free_space: agent_runtime::disk::SharedFreeSpace::new(self.free_space.clone()),
            ..Surroundings::from_process()
        }
    }

    fn setup(&self) -> DaemonSetup {
        // Keep the fake TickingClock from tripping the real-time idle_run_minutes bound (#936),
        // matching `asleep_minutes = 100000` in `config()` while merging cleanly when a test adds `[limits]`.
        let config_path = self.home.config_file();
        if let Ok(text) = std::fs::read_to_string(&config_path)
            && !text.contains("idle_run_minutes")
        {
            let updated = if text.contains("[limits]\n") {
                text.replacen("[limits]\n", "[limits]\nidle_run_minutes = 0\n", 1)
            } else if text.contains("[repos.example]\n") {
                text.replacen(
                    "[repos.example]\n",
                    "[limits]\nidle_run_minutes = 0\n[repos.example]\n",
                    1,
                )
            } else {
                format!("{text}\n[limits]\nidle_run_minutes = 0\n")
            };
            std::fs::write(&config_path, updated).unwrap();
        }
        DaemonSetup {
            local_offset: time::UtcOffset::UTC,
            home: self.home.clone(),
            prompts_dir: Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
            clock: SharedClock::new(self.clock.clone()),
            zone: self.zone,
            timings: Some(Timings {
                tick: Duration::from_millis(25),
                run: RunTimings {
                    poll: Duration::from_millis(20),
                    hang: self.hang,
                    stop_grace: Duration::from_secs(5),
                },
            }),
            agent_binary_dir: None,
        }
    }

    /// Starts the daemon and waits until its socket is there. Another test of this binary may be starting a process:
    /// a child holds the open file description of the lock of a daemon that has just stopped from its fork to its
    /// exec, so a daemon that finds the home locked is started again for a few milliseconds more.
    pub(super) async fn start(&mut self) {
        self.shutdown = CancellationToken::new();
        let socket = self.home.socket_file();
        let deadline = Instant::now() + PATIENCE;
        'attempts: loop {
            let daemon = tokio::spawn(run_in(self.setup(), self.surroundings(), self.shutdown.clone()));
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
            self.daemon = Some(daemon);
            return;
        }
    }

    /// Starts with a catalog isolated inside the test temporary directory.
    pub(super) async fn start_with_prompts(&mut self, prompts: &Path) {
        self.shutdown = CancellationToken::new();
        let socket = self.home.socket_file();
        let deadline = Instant::now() + PATIENCE;
        'attempts: loop {
            let mut setup = self.setup();
            setup.prompts_dir = prompts.to_path_buf();
            let daemon = tokio::spawn(run_in(setup, self.surroundings(), self.shutdown.clone()));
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
            self.daemon = Some(daemon);
            return;
        }
    }

    /// Starts the daemon with an explicit log layer, retaining its stderr sink and applying the loaded settings. The
    /// daemon measures the rig's fake free space, never the disk of the machine (#644).
    pub(super) async fn start_with_log_layer(&mut self, layer: HistoryLayer) {
        self.shutdown = CancellationToken::new();
        let socket = self.home.socket_file();
        let deadline = Instant::now() + PATIENCE;
        'attempts: loop {
            let mut setup = self.setup();
            setup.zone = agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC);
            let rng = <rand::rngs::StdRng as rand::SeedableRng>::try_from_rng(&mut rand::rngs::SysRng).unwrap();
            let daemon = tokio::spawn(run_with_rng_and_log_layer(
                setup,
                self.surroundings(),
                rng,
                self.shutdown.clone(),
                Some(layer.clone()),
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
            self.daemon = Some(daemon);
            return;
        }
    }

    /// Removes the token of the GitHub account from the secrets of the home.
    pub(super) fn remove_token(&self) {
        std::fs::remove_file(self.home.root().join("secrets.toml")).unwrap();
    }

    /// Lets a team sleep for a minute of the test's clock before its lead is woken, instead of never.
    pub(super) fn wake_sleeping_teams(&self) {
        let text = std::fs::read_to_string(self.home.config_file()).unwrap();
        assert!(text.contains("asleep_minutes = 100000"), "{text}");
        std::fs::write(
            self.home.config_file(),
            text.replace("asleep_minutes = 100000", "asleep_minutes = 1"),
        )
        .unwrap();
    }

    /// Replaces the address of the GitHub API in the configuration with `url`.
    pub(super) fn set_api_base(&self, url: &str) {
        let text = std::fs::read_to_string(self.home.config_file()).unwrap();
        let line = text
            .lines()
            .find(|line| line.starts_with("api_base"))
            .unwrap()
            .to_owned();
        std::fs::write(
            self.home.config_file(),
            text.replace(&line, &format!("api_base = \"{url}\"")),
        )
        .unwrap();
    }

    /// Starts the daemon, which is expected to refuse; returns what it said.
    pub(super) async fn start_refused(&mut self) -> DaemonError {
        self.shutdown = CancellationToken::new();
        tokio::time::timeout(
            PATIENCE,
            run_in(self.setup(), self.surroundings(), self.shutdown.clone()),
        )
        .await
        .unwrap()
        .expect_err("the daemon was expected to refuse to start")
    }

    /// Stops the daemon and returns how it ended.
    pub(super) async fn stop(&mut self) -> Result<(), DaemonError> {
        self.shutdown.cancel();
        let mut daemon = self.daemon.take().unwrap();
        let mut wait = self.wait_of(PATIENCE);
        loop {
            match tokio::time::timeout(POLL, &mut daemon).await {
                Ok(ended) => return ended.unwrap(),
                Err(_elapsed) => {
                    // The slice ended with the daemon still stopping: only a stalled daemon fails the wait.
                    if let Some(why) = wait.expired() {
                        panic!("timed out waiting for the daemon to stop: {why}");
                    }
                }
            }
        }
    }

    /// Ends the daemon as a `SIGKILL` would: its task is dropped where it stands, with no shutdown, no wait for its runs and
    /// nothing more written. The state and the history are as the last write left them.
    pub(super) async fn kill(&mut self) {
        let daemon = self.daemon.take().unwrap();
        daemon.abort();
        let ended = daemon.await.expect_err("an aborted daemon does not return");
        assert!(ended.is_cancelled(), "{ended:?}");
        // A killed daemon leaves its socket behind; `start` waits for the socket of the daemon it starts, so the stale one
        // must go, or `start` returns before that daemon has taken the lock and begun.
        std::fs::remove_file(self.home.socket_file()).unwrap();
    }

    /// Stops the daemon, waits up to `patience` for it to end and returns how it ended: for a daemon whose stop has more
    /// to write than one run's wait allows.
    pub(super) async fn stop_within(&mut self, patience: Duration) -> Result<(), DaemonError> {
        self.shutdown.cancel();
        let daemon = self.daemon.take().unwrap();
        tokio::time::timeout(patience, daemon).await.unwrap().unwrap()
    }

    /// Asks the daemon to run `agents` on `list` in the scratch repository with `merge`.
    pub(super) async fn run(
        &self,
        agents: &[&str],
        list: &str,
        merge: MergeMode,
        coordinator: Option<&str>,
    ) -> (TeamId, Vec<TaskId>) {
        let names: Vec<AgentName> = agents.iter().map(|name| name.parse().unwrap()).collect();
        let request = RunRequest {
            allow_unpushed_base: false,
            repo: "example".parse().unwrap(),
            checkout: abs(&self.repo),
            agents: AgentList::try_from(names).unwrap(),
            task_list: TaskListText::new(list.to_owned()).unwrap(),
            coordinator: coordinator.map(|name| name.parse().unwrap()),
            merge,
        };
        let reply = Connection::connect(&self.home.socket_file())
            .await
            .unwrap()
            .request(Client::Cli, Command::Run(request))
            .await
            .unwrap();
        let Reply::Started { team, tasks, .. } = reply else {
            panic!("a team was expected to start: {reply:?}")
        };
        (team, tasks)
    }

    /// Resumes `task`, once it is neither queued nor running: the daemon refuses a resume of a task that is going.
    pub(super) async fn resume(&self, task: &TaskId) {
        use agent_core::protocol::{ControlRequest, Target};
        self.state_where(&format!("{task} to be neither queued nor running"), |state| {
            state
                .find_task(task)
                .is_some_and(|found| !matches!(found.member.status(), TaskStatus::Queued | TaskStatus::Running))
        })
        .await;
        let reply = Connection::connect(&self.home.socket_file())
            .await
            .unwrap()
            .request(
                Client::Cli,
                Command::Resume(ControlRequest {
                    target: Target::Task(task.clone()),
                }),
            )
            .await
            .unwrap();
        assert!(matches!(reply, Reply::Applied { .. }), "unexpected reply: {reply:?}");
    }

    /// A wait that tolerates `idle` without a change of the state, the history or its write-ahead log, and ends at the
    /// ceiling in any case.
    fn wait_of(&self, idle: Duration) -> Wait {
        let history = self.home.history_file();
        let mut log = history.clone().into_os_string();
        log.push("-wal");
        Wait::begin(Patience::idle(idle), vec![self.home.state_file(), history, log.into()])
    }

    /// The state as saved.
    pub(super) fn state(&self) -> State {
        match std::fs::read_to_string(self.home.state_file()) {
            Ok(text) => State::from_json(&text).unwrap(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => State::new(),
            Err(error) => panic!("{error}"),
        }
    }

    /// Waits until the saved state satisfies `ready`.
    pub(super) async fn state_where(&self, what: &str, ready: impl Fn(&State) -> bool) -> State {
        let mut wait = self.wait_of(STATE_PATIENCE);
        loop {
            if let Ok(text) = std::fs::read_to_string(self.home.state_file())
                && let Ok(state) = State::from_json(&text)
                && ready(&state)
            {
                return state;
            }
            if let Some(why) = wait.expired() {
                panic!(
                    "timed out waiting for {what}: {why}\nstate: {}\nrequests: {:#?}",
                    std::fs::read_to_string(self.home.state_file()).unwrap_or_default(),
                    self.github.requests()
                );
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Waits until `ready` holds.
    pub(super) async fn wait_for(&self, what: &str, ready: impl Fn() -> bool) {
        let mut wait = self.wait_of(PATIENCE);
        while !ready() {
            if let Some(why) = wait.expired() {
                panic!(
                    "timed out waiting for {what}: {why}\nstate: {}\nnotifications: {:?}",
                    std::fs::read_to_string(self.home.state_file()).unwrap_or_default(),
                    self.notifications()
                );
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Waits until the item `id` of the only team is in the phase `phase` says.
    pub(super) async fn item_where(&self, id: &str, what: &str, ready: impl Fn(&ItemPhase) -> bool) -> State {
        let item = id.parse().unwrap();
        self.state_where(&format!("item {id} to be {what}"), |state| {
            state
                .teams()
                .first()
                .and_then(|team| team.item(item))
                .is_some_and(|progress| ready(progress.phase()))
        })
        .await
    }

    /// Waits until the task has the status.
    pub(super) async fn status_is(&self, task: &TaskId, status: TaskStatus) -> State {
        self.state_where(&format!("{task} to be {status}"), |state| {
            state
                .find_task(task)
                .is_some_and(|found| found.member.status() == status)
        })
        .await
    }

    /// The worktree of a task.
    pub(super) fn worktree(&self, task: &TaskId) -> PathBuf {
        self.home.worktree_dir(&"example".parse().unwrap(), task)
    }

    /// How many runs the task has had.
    pub(super) fn runs(&self, task: &TaskId) -> u32 {
        std::fs::read_to_string(self.worktree(task).join(".fake-runs")).map_or(0, |text| {
            let text = text.trim();
            // Shell redirection creates or truncates the counter before the fake CLI writes its number.
            if text.is_empty() { 0 } else { text.parse().unwrap() }
        })
    }

    /// How many runs completed publication of their fake CLI records, even after worktree removal.
    pub(super) fn kept_runs(&self, task: &TaskId) -> u32 {
        let counter = self
            .repo
            .join(".git/fake-records")
            .join(task.as_str())
            .join(".fake-runs");
        std::fs::read_to_string(counter).unwrap().trim().parse().unwrap()
    }

    /// The exact prompt mirrored outside the worktree before the fake CLI performs its action.
    pub(super) fn kept_prompt(&self, task: &TaskId, number: usize) -> String {
        let prompt = self
            .repo
            .join(".git/fake-records")
            .join(task.as_str())
            .join(format!(".fake-prompt-{number}"));
        std::fs::read_to_string(prompt).unwrap()
    }

    /// The prompt the task's `n`-th run was given, once the stand-in has written it. It writes the prompt before its
    /// log line, so waiting for the prompt file itself is the state the caller reads: a run that is stopped between
    /// the two would otherwise make the log count wait forever even though the prompt it needs is already there. The
    /// failure names what the worktree shows.
    pub(super) async fn prompt(&self, task: &TaskId, n: u32) -> String {
        let file = self.worktree(task).join(format!(".fake-prompt-{n}"));
        let mut wait = self.wait_of(PATIENCE);
        loop {
            match std::fs::read_to_string(&file) {
                Ok(text) if !text.trim().is_empty() => return text,
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => panic!("cannot read prompt {}: {error}", file.display()),
            }
            if let Some(why) = wait.expired() {
                panic!(
                    "timed out waiting for run {n} of {task} to write its prompt: {why}\nruns: {}\nlog:\n{}",
                    std::fs::read_to_string(self.worktree(task).join(".fake-runs"))
                        .unwrap_or_else(|error| format!("cannot read run counter: {error}")),
                    std::fs::read_to_string(self.worktree(task).join(".fake-log"))
                        .unwrap_or_else(|error| format!("cannot read run log: {error}")),
                );
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Waits until the stand-in CLI of run `number` (1-based) of `task` printed its init line into the run's output:
    /// only then has the daemon read the session the run named, so a stop before it leaves a void run (#345).
    pub(super) async fn wait_for_init(&self, task: &TaskId, number: usize) {
        let state = self
            .state_where(&format!("run {number} of {task}"), |state| {
                state
                    .find_task(task)
                    .is_some_and(|found| found.member.runs().len() >= number)
            })
            .await;
        let run = state.find_task(task).unwrap().member.runs()[number - 1].id().clone();
        let out = self.home.run_dir(task, &run).join("out.jsonl");
        self.wait_for(&format!("the init line of run {number} of {task}"), || {
            // The init line the stand-in CLI prints first (`"subtype":"init"`, see the fixture).
            std::fs::read_to_string(&out).is_ok_and(|text| text.contains("\"subtype\":\"init\""))
        })
        .await;
    }

    /// The notifications written so far.
    pub(super) fn notifications(&self) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(self.home.notifications_dir()) else {
            return Vec::new();
        };
        let mut texts: Vec<String> = entries
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_none_or(|extension| extension != "tmp"))
            .filter_map(|path| std::fs::read_to_string(path).ok())
            .collect();
        texts.sort();
        texts
    }

    /// Waits for a notification that contains `needle` and returns it.
    pub(super) async fn notification_with(&self, needle: &str) -> String {
        self.wait_for(&format!("a notification with {needle:?}"), || {
            self.notifications().iter().any(|text| text.contains(needle))
        })
        .await;
        self.notifications()
            .into_iter()
            .find(|text| text.contains(needle))
            .unwrap()
    }

    /// The tip of `branch` in the remote.
    pub(super) fn remote_tip(&self, branch: &str) -> String {
        git(&self.origin, &["rev-parse", &format!("refs/heads/{branch}")])
    }
}

/// The configuration of a home with these agents, the repository `example` and the stand-in CLI for every agent.
fn config(agents: &[Agent], github: &str, fix_passes: u32, home: &Home, bus: bool) -> String {
    let mut text = String::new();
    let mut normals = Vec::new();
    for agent in agents {
        let table = if agent.investigator { "investigators" } else { "agents" };
        let mut args = format!(
            "\"--scenario\", \"{}\", \"--as\", \"{}\", \"--home\", \"{}\"",
            // A backslash of a scenario is the script's (`\n` in the text of an action), not an escape of the TOML file.
            agent.scenario.replace('\\', "\\\\"),
            agent.name,
            home.root().display()
        );
        if bus {
            write!(
                args,
                ", \"--bus-bin\", \"{}\", \"--bus-dir\", \"{}/bus\"",
                super::super::fixture::agentbus_binary().display(),
                home.root().display()
            )
            .unwrap();
        }
        write!(text, "[{table}.{}]\ncli = \"claude\"\nargs = [{args}]\n", agent.name).unwrap();
        if let Some(tokens) = agent.max_context {
            writeln!(text, "max_context = {tokens}").unwrap();
        }
        if !agent.investigator {
            normals.push(format!("\"{}\"", agent.name));
        }
    }
    // The rounds judge their gates' results, not the sandbox: a unit-test binary has no `agent` wrapper beside it.
    write!(
        text,
        "[verify]\nsandbox = false\n[plan]\nbounces = 0\n[tiers]\nnormal = [{}]\n[binaries]\nclaude = \"{}\"\nagentbus = \"{}\"\n[watchdog]\nhang_minutes = 1\n\
         hang_strikes = 3\nasleep_minutes = 100000\nnothing_wake_minutes = 100000\n[review]\nfix_passes = {fix_passes}\n[github]\napi_base = \"{github}\"\n\
         trusted_accounts = [\"{ACCOUNT}\"]\n[repos.example]\nbase_branch = \"main\"\ngate = [\"sh\", \"-c\", \"test ! -e gate-fails\"]\n",
        normals.join(", "),
        fixture_script("team-cli.sh").display(),
        super::super::fixture::agentbus_binary().display(),
    )
    .unwrap();
    text
}

impl Rig {
    /// Starts the real daemon with a reproducible random source for selection-history proofs. The daemon measures the
    /// rig's fake free space, never the disk of the machine (#644).
    pub(super) async fn start_with_rng(&mut self, rng: rand::rngs::StdRng) {
        self.shutdown = CancellationToken::new();
        let daemon = tokio::spawn(crate::daemon::run_with_rng(
            self.setup(),
            self.surroundings(),
            rng,
            self.shutdown.clone(),
        ));
        self.wait_for("seeded daemon socket", || {
            self.home.socket_file().exists() || daemon.is_finished()
        })
        .await;
        assert!(!daemon.is_finished(), "seeded daemon exited before serving");
        self.daemon = Some(daemon);
    }
}

impl Rig {
    /// Starts the real daemon with the owner's idle tick set to `tick`, so that a test can tell what the owner does
    /// because a step asked for it from what it does when the next tick comes.
    pub(super) async fn start_with_tick(&mut self, tick: Duration) {
        self.shutdown = CancellationToken::new();
        let mut setup = self.setup();
        if let Some(timings) = setup.timings.as_mut() {
            timings.tick = tick;
        }
        let daemon = tokio::spawn(run_in(setup, self.surroundings(), self.shutdown.clone()));
        self.wait_for("daemon socket with a set tick", || {
            self.home.socket_file().exists() || daemon.is_finished()
        })
        .await;
        assert!(!daemon.is_finished(), "the daemon exited before serving");
        self.daemon = Some(daemon);
    }
}

impl Rig {
    /// Writes the repository's rules file `rules/example.toml` with `text`.
    pub(super) fn write_rules(&self, text: &str) {
        std::fs::create_dir_all(self.home.rules_dir()).unwrap();
        std::fs::write(self.home.rules_dir().join("example.toml"), text).unwrap();
    }
}

#[cfg(test)]
#[path = "rig/tests.rs"]
mod tests;

impl Rig {
    /// The injected clock of this rig, which another history written in the home reads the same way.
    pub(super) fn clock_of(&self) -> &TickingClock {
        &self.clock
    }

    /// Shares the injected daemon clock with the log layer in query tests.
    pub(super) fn history_test_clock(&self) -> SharedClock {
        SharedClock::new(self.clock.clone())
    }
}

impl Rig {
    /// Moves the injected clock without waiting for real time to pass.
    pub(super) fn advance_history_days(&self, days: u32) {
        self.clock
            .ticks
            .fetch_add(days.checked_mul(86_400).unwrap(), Ordering::SeqCst);
    }
}

impl Rig {
    /// Pins the injected clock for turn-budget tests without consulting wall time.
    pub(super) fn pin_turn_limit_clock(&mut self) {
        self.clock = TickingClock {
            start: 1_795_000_000,
            ticks: Arc::new(AtomicU32::new(0)),
        };
    }

    /// Sets the zone the daemon uses when started again.
    pub(super) fn set_zone(&mut self, zone: agent_core::local_time::Zone) {
        self.zone = zone;
    }
}

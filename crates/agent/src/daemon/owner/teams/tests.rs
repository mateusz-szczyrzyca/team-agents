//! The daemon with teams: a `run` request, the team's life with a stand-in for the `claude` CLI, the real `agentbus`
//! (built from `agentbus/`) and a real scratch repository, all in a temporary home.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command as Process;
use std::str::FromStr;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use agent_core::config::{AbsolutePath, Program};
use agent_core::ids::{AgentName, TaskId, TeamId};
use agent_core::log::LogEvent;
use agent_core::protocol::{
    AgentList, Client, Command, FailureKind, Reply, RunRequest, SharedAgent, StatusRequest, Target,
};
use agent_core::state::{ItemPhase, MergeMode, PrNumber, PullRequest, State, TaskListText, Timestamp};
use agent_core::status::TaskStatus;
use agent_runtime::agentbus::{
    AgentBus, Delegation, DelegationRequest, DelegationStatus, MemberState, Outgoing, Recipient, RequestId,
};
use agent_runtime::clock::SharedClock;
use agent_runtime::disk::{FakeFreeSpace, GIBIBYTE, SharedFreeSpace};
use agent_runtime::history::Reader;
use agent_runtime::run::RunTimings;
use agent_runtime::store::Home;
use rand::SeedableRng;
use rand::rngs::StdRng;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::client::{ClientError, Connection};
use crate::daemon::{DaemonError, DaemonSetup, Surroundings, Timings, run, run_in, run_with_rng};
use crate::testing::ManualClock;

/// The longest any wait of these tests lasts.
const PATIENCE: Duration = Duration::from_secs(60);

/// A list of two features that do not wait for each other, with one item each.
const PARALLEL: &str = "\
Build the things.

1. First
[ ] 1.1 One
    Do one.

2. Second
[ ] 2.1 Two
    Do two.
";

/// A list of one feature with two items: the second starts when the first is merged.
const CHAIN: &str = "\
Build the thing.

1. First
[ ] 1.1 One
    Do one.
[ ] 1.2 Two
    Do two.
";

/// A list whose only item is marked done.
const ALL_DONE: &str = "\
Build the thing.

1. First
[x] 1.1 One
    Done already.
";

/// A list without features: one piece of work for the lead.
const PLAIN: &str = "Fix the typo in the README.\n";

/// The `agentbus` built from `agentbus/`, once for all the tests of this file.
fn agentbus_binary() -> &'static Path {
    static BINARY: OnceLock<PathBuf> = OnceLock::new();
    BINARY.get_or_init(|| {
        // `cargo nextest` runs one process per test: the gate builds the bus once and names it here.
        if let Some(prebuilt) = std::env::var_os("AGENTBUS_UNDER_TEST") {
            let binary = PathBuf::from(prebuilt);
            assert!(
                binary.exists(),
                "AGENTBUS_UNDER_TEST names {binary:?}, which does not exist"
            );
            return binary;
        }
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../agentbus");
        let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp");
        std::fs::create_dir_all(&target).unwrap();
        let binary = target.join("agentbus-under-test-of-agent");
        let built = Process::new("go")
            .arg("build")
            .arg("-o")
            .arg(&binary)
            .arg(".")
            .current_dir(&source)
            .output()
            .unwrap();
        assert!(
            built.status.success(),
            "go build of {source:?} failed: {}",
            String::from_utf8_lossy(&built.stderr)
        );
        binary
    })
}

/// A fixture script of the `agent` crate.
fn fixture_script(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

fn abs(path: &Path) -> AbsolutePath {
    AbsolutePath::from_str(path.to_str().unwrap()).unwrap()
}

fn agent(name: &str) -> AgentName {
    name.parse().unwrap()
}

/// Runs git for the setup and the checks of a test and returns its trimmed output.
fn git(dir: &Path, args: &[&str]) -> String {
    let output = Process::new("git")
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
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim_end().to_owned()
}

/// How an agent of the configuration is made.
enum Kind {
    Normal,
    Worker,
    Investigator,
}

/// An agent of the configuration and what its stand-in CLI does.
struct Agent {
    name: &'static str,
    kind: Kind,
    scenario: &'static str,
}

fn normal(name: &'static str, scenario: &'static str) -> Agent {
    Agent {
        name,
        kind: Kind::Normal,
        scenario,
    }
}

fn worker(name: &'static str, scenario: &'static str) -> Agent {
    Agent {
        name,
        kind: Kind::Worker,
        scenario,
    }
}

fn investigator(name: &'static str, scenario: &'static str) -> Agent {
    Agent {
        name,
        kind: Kind::Investigator,
        scenario,
    }
}

/// The configuration of a home with these agents, one repository `example` and the stand-in CLI for every agent.
fn config(agents: &[Agent], agentbus: &Path, home: &Home) -> String {
    let mut text = String::new();
    let mut normals = Vec::new();
    let mut workers = Vec::new();
    for agent in agents {
        let table = match agent.kind {
            Kind::Investigator => "investigators",
            Kind::Normal | Kind::Worker => "agents",
        };
        write!(
            text,
            "[{table}.{}]\ncli = \"claude\"\nargs = [\"--scenario\", \"{}\", \"--as\", \"{}\", \"--bus-bin\", \"{}\", \
             \"--bus-dir\", \"{}/bus\", \"--home\", \"{}\"]\n",
            agent.name,
            agent.scenario,
            agent.name,
            agentbus_binary().display(),
            home.root().display(),
            home.root().display(),
        )
        .unwrap();
        match agent.kind {
            Kind::Normal => normals.push(format!("\"{}\"", agent.name)),
            Kind::Worker => workers.push(format!("\"{}\"", agent.name)),
            Kind::Investigator => {}
        }
    }
    write!(
        text,
        "[plan]\nbounces = 0\n[tiers]\nnormal = [{}]\nworkers = [{}]\n[binaries]\nclaude = \"{}\"\nagentbus = \"{}\"\n\
         [watchdog]\nhang_minutes = 1\nhang_strikes = 3\n\
         [repos.example]\nbase_branch = \"main\"\ngate = [\"true\"]\n",
        normals.join(", "),
        workers.join(", "),
        fixture_script("team-cli.sh").display(),
        agentbus.display(),
    )
    .unwrap();
    text
}

fn timings() -> Timings {
    Timings {
        tick: Duration::from_millis(25),
        run: RunTimings {
            poll: Duration::from_millis(20),
            hang: Duration::from_secs(20),
            stop_grace: Duration::from_secs(5),
        },
    }
}

/// A daemon in a temporary home, with a scratch repository `example` that has one commit on `main`.
struct Fixture {
    _dir: tempfile::TempDir,
    home: Home,
    repo: PathBuf,
    clock: ManualClock,
    shutdown: CancellationToken,
    daemon: Option<JoinHandle<Result<(), DaemonError>>>,
}

impl Fixture {
    /// A home with these agents; the daemon is not started.
    fn new(agents: &[Agent]) -> Self {
        Self::with_agentbus(agents, agentbus_binary())
    }

    /// The same home, under a temporary directory of the process's `TMPDIR`. A sandboxed run refuses a home that overlaps
    /// a writable place, and its `TMPDIR` is writable: it is a separate directory beside the home, set in `secrets.toml`.
    /// The names keep the paths short enough for the bus socket.
    fn outside_tmp(agents: &[Agent]) -> Self {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::Builder::new()
            .prefix("t-")
            .tempdir_in(std::env::temp_dir())
            .unwrap();
        let root = dir.path().canonicalize().unwrap();
        let agentbus = agentbus_binary();
        let home = Home::new(&abs(&root.join("h")));
        std::fs::create_dir_all(home.root()).unwrap();
        std::fs::write(home.config_file(), config(agents, agentbus, &home)).unwrap();
        let run_temp = root.join("run-tmp");
        std::fs::create_dir(&run_temp).unwrap();
        std::fs::write(
            home.secrets_file(),
            format!("[agent_env]\nTMPDIR = \"{}\"\n", run_temp.display()),
        )
        .unwrap();
        std::fs::set_permissions(home.secrets_file(), std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::write(home.root().join("real-agentbus"), agentbus.to_str().unwrap()).unwrap();
        let repo = root.join("example");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("README.md"), "Hello\n").unwrap();
        git(&repo, &["add", "README.md"]);
        git(&repo, &["commit", "-q", "-m", "First"]);
        Self {
            _dir: dir,
            home,
            repo,
            clock: ManualClock::new(Timestamp::now(&agent_runtime::clock::SystemClock).unwrap()),
            shutdown: CancellationToken::new(),
            daemon: None,
        }
    }

    /// The same, with `agentbus` as the program of the bus.
    fn with_agentbus(agents: &[Agent], agentbus: &Path) -> Self {
        // The daemon's log goes to the output of the test, which the harness shows when the test fails.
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
        std::fs::write(home.config_file(), config(agents, agentbus, &home)).unwrap();
        std::fs::write(home.root().join("real-agentbus"), agentbus_binary().to_str().unwrap()).unwrap();
        let repo = root.join("example");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("README.md"), "Hello\n").unwrap();
        git(&repo, &["add", "README.md"]);
        git(&repo, &["commit", "-q", "-m", "First"]);
        Self {
            _dir: dir,
            home,
            repo,
            clock: ManualClock::new(Timestamp::now(&agent_runtime::clock::SystemClock).unwrap()),
            shutdown: CancellationToken::new(),
            daemon: None,
        }
    }

    fn setup(&self) -> DaemonSetup {
        DaemonSetup {
            local_offset: time::UtcOffset::UTC,
            home: self.home.clone(),
            prompts_dir: Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
            clock: SharedClock::new(self.clock.clone()),
            zone: agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
            timings: Some(timings()),
            agent_binary_dir: None,
        }
    }

    /// Starts the daemon and waits until its socket is there. Another test of this binary may be starting a process:
    /// a child holds the open file description of the lock of a daemon that has just stopped from its fork to its
    /// exec, so a daemon that finds the home locked is started again for a few milliseconds more.
    async fn start(&mut self) {
        self.shutdown = CancellationToken::new();
        let socket = self.home.socket_file();
        let deadline = Instant::now() + PATIENCE;
        'attempts: loop {
            let daemon = tokio::spawn(run(self.setup(), self.shutdown.clone()));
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

    /// Stops the daemon and returns how it ended.
    async fn stop(&mut self) -> Result<(), DaemonError> {
        self.shutdown.cancel();
        let daemon = self.daemon.take().unwrap();
        tokio::time::timeout(PATIENCE, daemon).await.unwrap().unwrap()
    }

    /// Asks the daemon for its status and waits for the answer. The owner answers between two turns of its loop, and its
    /// first turn looks at every team: when the answer is there, the daemon has looked at the teams since its start.
    async fn answered(&self) {
        let reply = self
            .connect()
            .await
            .request(Client::Cli, Command::Status(StatusRequest { target: None }))
            .await
            .unwrap();
        assert!(matches!(reply, Reply::Teams { .. }), "{reply:?}");
    }

    async fn connect(&self) -> Connection {
        connect_when_listening(&self.home.socket_file()).await
    }

    /// Asks the daemon to run `agents` on `list` in the scratch repository.
    async fn run(&self, agents: &[&str], list: &str, coordinator: Option<&str>) -> Result<Reply, ClientError> {
        self.run_request(self.request(agents, list, coordinator)).await
    }

    fn request(&self, agents: &[&str], list: &str, coordinator: Option<&str>) -> RunRequest {
        RunRequest {
            allow_unpushed_base: false,
            repo: "example".parse().unwrap(),
            checkout: abs(&self.repo),
            agents: AgentList::try_from(agents.iter().map(|name| agent(name)).collect::<Vec<_>>()).unwrap(),
            task_list: TaskListText::new(list.to_owned()).unwrap(),
            coordinator: coordinator.map(agent),
            merge: MergeMode::Autopilot,
        }
    }

    async fn run_request(&self, request: RunRequest) -> Result<Reply, ClientError> {
        self.connect().await.request(Client::Cli, Command::Run(request)).await
    }

    /// Starts a team and returns its ID and tasks.
    async fn start_team(&self, agents: &[&str], list: &str) -> (TeamId, Vec<TaskId>) {
        let reply = self.run(agents, list, None).await.unwrap();
        let Reply::Started { team, tasks, .. } = reply else {
            panic!("a team was expected to start: {reply:?}")
        };
        (team, tasks)
    }

    fn bus(&self) -> AgentBus {
        AgentBus::new(
            Program::from_str(agentbus_binary().to_str().unwrap()).unwrap(),
            abs(self.home.root()),
        )
    }

    /// The state as saved.
    fn state(&self) -> State {
        // Nothing is saved until a team is made.
        match std::fs::read_to_string(self.home.state_file()) {
            Ok(text) => State::from_json(&text).unwrap(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => State::new(),
            Err(error) => panic!("{error}"),
        }
    }

    /// Waits until the saved state satisfies `ready`.
    async fn state_where(&self, what: &str, ready: impl Fn(&State) -> bool) -> State {
        let deadline = Instant::now() + PATIENCE;
        loop {
            if let Ok(text) = std::fs::read_to_string(self.home.state_file())
                && let Ok(state) = State::from_json(&text)
                && ready(&state)
            {
                return state;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Waits until the task has the status.
    async fn status_is(&self, task: &TaskId, status: TaskStatus) -> State {
        self.state_where(&format!("{task} to be {status}"), |state| {
            state
                .find_task(task)
                .is_some_and(|found| found.member.status() == status)
        })
        .await
    }

    /// Waits until the bus has the member in the state.
    async fn bus_state_is(&self, team: &TeamId, member: &str, state: MemberState) {
        let bus = self.bus();
        let deadline = Instant::now() + PATIENCE;
        loop {
            let found = bus.team_get(team).await.unwrap().members[&agent(member)].state;
            if found == state {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {member} to be {state} on the bus; it is {found}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Waits until the request has the status, and returns it.
    async fn request_with(&self, id: RequestId, status: DelegationStatus) -> DelegationRequest {
        let bus = self.bus();
        let deadline = Instant::now() + PATIENCE;
        loop {
            let request = bus.helper_get(id).await.unwrap();
            if request.status == status {
                return request;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for the request to be {status}: {request:?}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn worktree(&self, task: &TaskId) -> PathBuf {
        self.home.worktree_dir(&"example".parse().unwrap(), task)
    }

    /// The prompt the task's `n`-th run was given, once it has been. The script logs the run after it has written the
    /// prompt, so a run that is logged has its whole prompt in its file.
    async fn prompt(&self, task: &TaskId, n: u32) -> String {
        let log = self.worktree(task).join(".fake-log");
        let wanted = usize::try_from(n).unwrap();
        self.wait_for(&format!("run {n} of {task} to be logged"), || {
            std::fs::read_to_string(&log).is_ok_and(|text| text.lines().count() >= wanted)
        })
        .await;
        std::fs::read_to_string(self.worktree(task).join(format!(".fake-prompt-{n}"))).unwrap()
    }

    /// How many runs the task has had.
    fn runs(&self, task: &TaskId) -> u32 {
        std::fs::read_to_string(self.worktree(task).join(".fake-runs")).map_or(0, |text| text.trim().parse().unwrap())
    }

    async fn wait_for(&self, what: &str, ready: impl Fn() -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !ready() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}\nmessages: {}\nbus: {}",
                self.messages(),
                std::fs::read_to_string(self.home.root().join("bus/state.json")).unwrap_or_default()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// The notifications written so far.
    fn notifications(&self) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(self.home.notifications_dir()) else {
            return Vec::new();
        };
        // A notification is written to a temporary file and renamed: only the finished ones count.
        let mut texts: Vec<String> = entries
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_none_or(|extension| extension != "tmp"))
            .filter_map(|path| std::fs::read_to_string(path).ok())
            .collect();
        texts.sort();
        texts
    }

    /// What the bus holds as messages, a line each.
    fn messages(&self) -> String {
        std::fs::read_to_string(self.home.root().join("bus/messages.jsonl")).unwrap_or_default()
    }

    /// The branches of the scratch repository.
    fn branches(&self) -> Vec<String> {
        git(&self.repo, &["for-each-ref", "--format=%(refname:short)", "refs/heads"])
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

/// A fixture for the restart test: the shared fixture, but the daemon runs on a fake measure of the free space of the
/// home's disk that the test controls, so a retried run can be held on the disk gate while the daemon is stopped and
/// started again.
struct RestartFixture {
    /// The shared fixture.
    fixture: Fixture,
    /// The fake measure of the free space of the home's disk.
    free_space: FakeFreeSpace,
}

impl RestartFixture {
    /// A fixture with these agents, on a free space of 200 GiB.
    fn new(agents: &[Agent]) -> Self {
        Self {
            fixture: Fixture::new(agents),
            free_space: FakeFreeSpace::new(200 * GIBIBYTE),
        }
    }

    /// The surroundings of the daemon: those of the process, with this fixture's measure of the free space.
    fn surroundings(&self) -> Surroundings {
        Surroundings {
            free_space: SharedFreeSpace::new(self.free_space.clone()),
            ..Surroundings::from_process()
        }
    }

    /// Starts the daemon and waits until its socket is there, as [`Fixture::start`], on this fixture's free space.
    async fn start(&mut self) {
        self.fixture.shutdown = CancellationToken::new();
        let socket = self.fixture.home.socket_file();
        let deadline = Instant::now() + PATIENCE;
        'attempts: loop {
            let daemon = tokio::spawn(run_in(
                self.fixture.setup(),
                self.surroundings(),
                self.fixture.shutdown.clone(),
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
            self.fixture.daemon = Some(daemon);
            return;
        }
    }

    /// Stops the daemon and returns how it ended.
    async fn stop(&mut self) -> Result<(), DaemonError> {
        self.fixture.stop().await
    }

    /// Starts the team of `agents` with the item list `list`, as [`Fixture::start_team`].
    async fn start_team(&self, agents: &[&str], list: &str) -> (TeamId, Vec<TaskId>) {
        self.fixture.start_team(agents, list).await
    }

    /// Waits until `task` has `status`, as [`Fixture::status_is`].
    async fn status_is(&self, task: &TaskId, status: TaskStatus) -> State {
        self.fixture.status_is(task, status).await
    }

    /// The prompt of the `n`-th run of `task`, as [`Fixture::prompt`].
    async fn prompt(&self, task: &TaskId, n: u32) -> String {
        self.fixture.prompt(task, n).await
    }

    /// How many runs `task` had, as [`Fixture::runs`].
    fn runs(&self, task: &TaskId) -> u32 {
        self.fixture.runs(task)
    }

    /// What the bus holds as messages, as [`Fixture::messages`].
    fn messages(&self) -> String {
        self.fixture.messages()
    }

    /// The worktree of `task`, as [`Fixture::worktree`].
    fn worktree(&self, task: &TaskId) -> PathBuf {
        self.fixture.worktree(task)
    }
}

fn task_status(state: &State, task: &TaskId) -> TaskStatus {
    state.find_task(task).unwrap().member.status()
}

/// The kind of a refusal.
fn refused(reply: Result<Reply, ClientError>) -> FailureKind {
    match reply {
        Err(ClientError::Refused(failure)) => failure.kind,
        other => panic!("a refusal was expected: {other:?}"),
    }
}

// ---- a task alone ------------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_solo_task_is_started_runs_to_done_and_its_team_is_closed_and_told_to_the_human() {
    let mut f = Fixture::new(&[
        normal("claude-1", "done"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
    ]);
    f.start().await;

    let (team, tasks) = f.start_team(&["claude-1"], PLAIN).await;

    assert_eq!(tasks.len(), 1);
    let state = f.status_is(&tasks[0], TaskStatus::Done).await;
    assert_eq!(state.teams().len(), 1);
    assert_eq!(state.teams()[0].id(), &team);
    f.wait_for("the notification that the team is finished", || {
        f.notifications().iter().any(|text| text.contains("is finished"))
    })
    .await;
    f.stop().await.unwrap();
    let notice = f
        .notifications()
        .into_iter()
        .find(|text| text.contains("is finished"))
        .unwrap();
    assert!(notice.starts_with("✅ example\n"), "{notice}");
    assert!(notice.contains(&format!("Note: Team {team} is finished")), "{notice}");
}

#[tokio::test]
async fn a_solo_task_gets_a_worktree_on_a_branch_of_its_own_and_its_prompt_has_the_brief() {
    let mut f = Fixture::new(&[
        normal("claude-1", "done"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
    ]);
    f.start().await;

    let (_, tasks) = f.start_team(&["claude-1"], PLAIN).await;
    let prompt = f.prompt(&tasks[0], 1).await;
    f.status_is(&tasks[0], TaskStatus::Done).await;
    f.stop().await.unwrap();

    let worktree = f.worktree(&tasks[0]);
    assert!(worktree.is_dir());
    let branch = format!("agents/claude-1/{}", tasks[0]);
    assert!(f.branches().contains(&branch), "{:?}", f.branches());
    assert_eq!(git(&worktree, &["rev-parse", "--abbrev-ref", "HEAD"]), branch);
    assert!(prompt.contains("You are agent **claude-1**"), "{prompt}");
    assert!(prompt.contains("Fix the typo in the README."), "{prompt}");
    assert!(prompt.contains("Your role: solo"), "{prompt}");
}

#[tokio::test]
async fn a_solo_task_with_items_starts_the_first_item_on_its_own_branch_and_goes_on_waiting_for_the_next() {
    let mut f = Fixture::new(&[
        normal("claude-1", "done"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
    ]);
    f.start().await;

    let (team, tasks) = f.start_team(&["claude-1"], CHAIN).await;
    let prompt = f.prompt(&tasks[0], 1).await;
    let state = f.status_is(&tasks[0], TaskStatus::Waiting).await;
    f.stop().await.unwrap();

    let branch = format!("agents/claude-1/{}-1.1", tasks[0]);
    let progress = state.team(&team).unwrap().items()[0].phase().clone();
    assert!(
        matches!(&progress, ItemPhase::InProgress { assignee, branch: b } if assignee.as_str() == "claude-1" && b.as_str() == branch),
        "{progress:?}"
    );
    assert_eq!(
        git(&f.worktree(&tasks[0]), &["rev-parse", "--abbrev-ref", "HEAD"]),
        branch
    );
    assert!(prompt.contains("## Your item: 1.1 — One"), "{prompt}");
    assert!(
        f.notifications().iter().all(|text| !text.contains("is finished")),
        "the team has items left"
    );
}

// ---- a team ------------------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_team_starts_with_a_worktree_for_every_task_and_its_team_on_the_bus() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "sleep"),
        normal("claude-2", "sleep"),
        worker("glm-1", "sleep"),
    ]);
    f.start().await;

    let (team, tasks) = f
        .start_team(&["inv-opus", "claude-1", "claude-2", "glm-1"], PARALLEL)
        .await;

    assert_eq!(tasks.len(), 4);
    for task in &tasks {
        assert!(f.worktree(task).is_dir(), "{task}");
    }
    let bus = f.bus().team_get(&team).await.unwrap();
    assert_eq!(bus.lead, Some(agent("inv-opus")));
    let names: Vec<String> = bus.members.keys().map(ToString::to_string).collect();
    assert_eq!(names, ["claude-1", "claude-2", "glm-1", "inv-opus"]);
    assert_eq!(bus.members[&agent("claude-1")].task, tasks[1]);
    assert_eq!(bus.members[&agent("glm-1")].task, tasks[3]);
    let state = f.state();
    let crew = state.team(&team).unwrap().crew().roster();
    let roles: Vec<String> = crew
        .iter()
        .map(|(role, m)| format!("{role} {}", m.agent().name()))
        .collect();
    assert_eq!(
        roles,
        [
            "coordinator inv-opus",
            "member claude-1",
            "member claude-2",
            "worker glm-1"
        ]
    );
    f.stop().await.unwrap();
}

#[tokio::test]
async fn the_members_get_the_items_in_order_and_a_member_without_one_waits_with_the_workers() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "sleep"),
        normal("claude-2", "sleep"),
        normal("codex-1", "sleep"),
        worker("glm-1", "sleep"),
    ]);
    f.start().await;

    let (team, tasks) = f
        .start_team(&["inv-opus", "claude-1", "claude-2", "codex-1", "glm-1"], PARALLEL)
        .await;
    for task in &tasks {
        f.status_is(task, TaskStatus::Waiting).await;
    }

    let state = f.state();
    let items = state.team(&team).unwrap().items().to_vec();
    assert!(matches!(items[0].phase(), ItemPhase::InProgress { assignee, .. } if assignee.as_str() == "claude-1"));
    assert!(matches!(items[1].phase(), ItemPhase::InProgress { assignee, .. } if assignee.as_str() == "claude-2"));
    let idle = f.prompt(&tasks[3], 1).await;
    assert!(!idle.contains("## Your item"), "the third member has no item: {idle}");
    assert!(idle.contains("Work only on the item"), "and is told to wait: {idle}");
    for member in ["inv-opus", "claude-1", "claude-2", "codex-1", "glm-1"] {
        f.bus_state_is(&team, member, MemberState::Sleeping).await;
    }
    f.stop().await.unwrap();
}

#[tokio::test]
async fn the_first_prompt_of_a_member_has_its_item_and_its_team() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "sleep"),
        worker("glm-1", "sleep"),
    ]);
    f.start().await;

    let (team, tasks) = f.start_team(&["inv-opus", "claude-1", "glm-1"], PARALLEL).await;
    let prompt = f.prompt(&tasks[1], 1).await;
    let coordinator = f.prompt(&tasks[0], 1).await;
    f.stop().await.unwrap();

    assert!(prompt.contains("Your role: member"), "{prompt}");
    assert!(prompt.contains("## Your item: 1.1 — One"), "{prompt}");
    assert!(prompt.contains("## Your team"), "{prompt}");
    assert!(prompt.contains(team.as_str()), "{prompt}");
    assert!(prompt.contains("Coordinator: inv-opus"), "{prompt}");
    assert!(coordinator.contains("Your role: coordinator"), "{coordinator}");
}

#[tokio::test]
async fn an_investigator_in_the_team_coordinates_and_an_explicit_coordinator_wins() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "sleep"),
        normal("claude-2", "sleep"),
    ]);
    f.start().await;

    let (first, _) = f.start_team(&["claude-1", "inv-opus"], PARALLEL).await;
    let explicit = f
        .run(&["claude-1", "claude-2"], PARALLEL, Some("claude-2"))
        .await
        .unwrap();
    let Reply::Started { team: second, .. } = explicit else {
        panic!("{explicit:?}")
    };

    let state = f.state();
    let coordinator = |team: &TeamId| {
        state
            .team(team)
            .unwrap()
            .crew()
            .coordinator()
            .unwrap()
            .agent()
            .name()
            .to_owned()
    };
    assert_eq!(coordinator(&first), "inv-opus");
    assert_eq!(coordinator(&second), "claude-2");
    f.stop().await.unwrap();
}

// ---- refusals ----------------------------------------------------------------------------------------------------

/// Nothing was made: no team, no worktree, no branch but `main`.
fn assert_nothing_started(f: &Fixture) {
    assert!(f.state().teams().is_empty(), "a team was made");
    let found: Vec<PathBuf> = std::fs::read_dir(f.home.root().join("worktrees/example"))
        .map(|entries| entries.map(|entry| entry.unwrap().path()).collect())
        .unwrap_or_default();
    assert_eq!(found, Vec::<PathBuf>::new(), "a worktree was made");
    assert_eq!(f.branches(), ["main"]);
}

fn all_agents() -> Vec<Agent> {
    vec![
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "sleep"),
        normal("claude-2", "sleep"),
        worker("glm-1", "sleep"),
    ]
}

#[tokio::test]
async fn a_run_with_too_many_investigators_for_two_outside_reviewers_is_refused_before_anything_starts() {
    let mut f = Fixture::new(&all_agents());
    f.start().await;

    let reply = f.run(&["inv-opus", "inv-codex", "claude-1"], PARALLEL, None).await;

    assert_eq!(refused(reply), FailureKind::Refused);
    assert_nothing_started(&f);
    f.stop().await.unwrap();
}

#[tokio::test]
async fn a_run_with_a_worker_as_coordinator_or_only_workers_is_refused_before_anything_starts() {
    let mut f = Fixture::new(&all_agents());
    f.start().await;

    let as_coordinator = f.run(&["claude-1", "glm-1"], PARALLEL, Some("glm-1")).await;
    let alone = f.run(&["glm-1"], PARALLEL, None).await;

    assert_eq!(refused(as_coordinator), FailureKind::Invalid);
    assert_eq!(refused(alone), FailureKind::Invalid);
    assert_nothing_started(&f);
    f.stop().await.unwrap();
}

#[tokio::test]
async fn a_run_that_names_an_unknown_agent_or_repository_or_has_nothing_to_do_is_refused() {
    let mut f = Fixture::new(&all_agents());
    f.start().await;

    let unknown_agent = f.run(&["claude-1", "nobody"], PARALLEL, None).await;
    let mut elsewhere = f.request(&["claude-1"], PARALLEL, None);
    elsewhere.repo = "elsewhere".parse().unwrap();
    let unknown_repo = f.run_request(elsewhere).await;
    let nothing_to_do = f.run(&["claude-1"], ALL_DONE, None).await;

    assert_eq!(refused(unknown_agent), FailureKind::Invalid);
    assert_eq!(refused(unknown_repo), FailureKind::Invalid);
    assert_eq!(refused(nothing_to_do), FailureKind::Invalid);
    assert_nothing_started(&f);
    f.stop().await.unwrap();
}

#[tokio::test]
async fn a_checkout_without_the_base_branch_is_refused_and_nothing_is_left_behind() {
    let mut f = Fixture::new(&all_agents());
    f.start().await;
    git(&f.repo, &["branch", "-m", "main", "trunk"]);

    let reply = f.run(&["claude-1", "inv-opus"], PARALLEL, None).await;

    assert_eq!(refused(reply), FailureKind::Invalid);
    assert_eq!(f.state().teams(), []);
    assert_eq!(f.branches(), ["trunk"]);
    f.stop().await.unwrap();
}

#[tokio::test]
async fn a_team_the_bus_cannot_create_is_refused_and_its_worktrees_and_branches_are_removed_again() {
    let mut f = Fixture::with_agentbus(&all_agents(), Path::new("/nonexistent/agentbus"));
    f.start().await;

    let reply = f.run(&["claude-1", "inv-opus"], PARALLEL, None).await;

    assert_eq!(refused(reply), FailureKind::Internal);
    assert_nothing_started(&f);
    f.stop().await.unwrap();
}

// ---- the team's life ---------------------------------------------------------------------------------------------

/// The teams on the bus, with whether each is done.
fn bus_teams_done(f: &Fixture) -> Vec<bool> {
    let text = std::fs::read_to_string(f.home.root().join("bus/state.json")).unwrap();
    let state: serde_json::Value = serde_json::from_str(&text).unwrap();
    state["teams"]
        .as_object()
        .map(|teams| {
            teams
                .values()
                .map(|team| team["done"] == serde_json::Value::Bool(true))
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn a_team_whose_state_cannot_be_saved_is_refused_and_what_was_made_for_it_is_removed() {
    use std::os::unix::fs::PermissionsExt as _;

    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "sleep"),
    ]);
    f.start().await;
    // The socket is there from the daemon's rename of it, a moment before the daemon removes the directory it staged the
    // socket in: a home made read-only in between makes that removal, and so the daemon, fail. Its answer to a
    // request is the proof that it has started.
    f.answered().await;
    // The worktrees and the bus have their directories; the state, saved through a file beside it, has none it can write.
    std::fs::create_dir_all(f.home.root().join("worktrees/example")).unwrap();
    std::fs::create_dir_all(f.home.root().join("bus")).unwrap();
    let root = f.home.root().to_path_buf();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o555)).unwrap();

    let reply = f.run(&["inv-opus", "claude-1"], PARALLEL, None).await;
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
    f.answered().await;
    f.stop().await.unwrap();

    assert_eq!(refused(reply), FailureKind::Internal);
    assert_nothing_started(&f);
    let teams = bus_teams_done(&f);
    assert!(!teams.is_empty(), "the team was made on the bus");
    assert!(
        teams.iter().all(|done| *done),
        "the team on the bus is not closed: {teams:?}"
    );
}

#[tokio::test]
async fn a_member_that_is_done_tells_the_coordinator_which_wakes_to_integrate_its_branch() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "slowdone"),
        normal("claude-2", "sleep"),
    ]);
    f.start().await;

    let (team, tasks) = f.start_team(&["inv-opus", "claude-1", "claude-2"], PARALLEL).await;
    let woken = f.prompt(&tasks[0], 2).await;
    // The second run of the coordinator is over, and so is the work of the member.
    let state = f
        .state_where("the second run of the coordinator to end", |state| {
            let coordinator = state.find_task(&tasks[0]).unwrap().member;
            coordinator.runs().len() == 2 && coordinator.status() == TaskStatus::Waiting
        })
        .await;
    f.stop().await.unwrap();

    assert!(
        woken
            .strip_prefix("# YOUR SESSION GOES ON\n")
            .is_some_and(|rest| rest.contains("# YOU HAVE BEEN WOKEN UP (team ")),
        "{woken}"
    );
    let messages = f.messages();
    assert!(messages.contains("member_finished"), "{messages}");
    assert!(messages.contains("claude-1 reported DONE on item 1.1"), "{messages}");
    assert!(
        messages.contains(&format!("agents/claude-1/{}-1.1", tasks[1])),
        "{messages}"
    );
    // The item stays with the member until its pull request is open.
    let phase = state.team(&team).unwrap().items()[0].phase().clone();
    assert!(matches!(phase, ItemPhase::InProgress { .. }), "{phase:?}");
    let log_file = f.worktree(&tasks[0]).join(".fake-log");
    let log = std::fs::read_to_string(&log_file).unwrap();
    assert!(!log.contains("git failed"), "{log}");
    let sessions: Vec<&str> = log.lines().map(|line| line.split(' ').nth(1).unwrap()).collect();
    assert_eq!(
        sessions[0], sessions[1],
        "the coordinator is resumed, not started again: {log}"
    );
}

#[tokio::test]
async fn a_member_that_failed_tells_the_coordinator_so() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "slowfail"),
    ]);
    f.start().await;

    let (_, tasks) = f.start_team(&["inv-opus", "claude-1"], PARALLEL).await;
    f.status_is(&tasks[1], TaskStatus::Failed).await;
    f.prompt(&tasks[0], 2).await;
    f.stop().await.unwrap();

    let messages = f.messages();
    assert!(messages.contains("member_failed"), "{messages}");
    assert!(messages.contains("claude-1 failed"), "{messages}");
}

#[tokio::test]
async fn a_run_that_failed_without_a_tool_is_retried_in_a_new_session_and_told_so() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "fail,work"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "sleep"),
    ]);
    f.start().await;
    let (_, tasks) = f.start_team(&["inv-opus", "claude-1"], PARALLEL).await;
    // The first run reported FAILED without calling a tool: it is retried once. The second run (a new session, briefed)
    // is told the reason and does the work.
    f.status_is(&tasks[0], TaskStatus::Waiting).await;
    let prompt = f.prompt(&tasks[0], 2).await;
    f.stop().await.unwrap();

    assert_eq!(
        f.runs(&tasks[0]),
        2,
        "one retried run and one working run: {}",
        f.messages()
    );
    assert!(
        prompt.contains("did not offer or did not use the tools of the bus"),
        "{prompt}"
    );
    assert!(
        !f.messages().contains("member_failed"),
        "nobody is told the coordinator's run failed: {}",
        f.messages()
    );
}

/// The retried run of a coordinator that reported `STATUS: FAILED` without a tool is launched in a fresh session — a
/// changed session identity, a `--session-id` and no `--resume` — not merely told it starts again: the renewal is the
/// CLI change the briefing promises, and its retry accounting is the state's new session, not the old one.
#[tokio::test]
async fn a_coordinator_retried_without_a_tool_is_launched_in_a_fresh_session() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "fail,work"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "sleep"),
    ]);
    f.start().await;
    let (_, tasks) = f.start_team(&["inv-opus", "claude-1"], PARALLEL).await;
    // The first run reported FAILED without calling a tool and was retried once; the second run (a new session) is
    // doing the work.
    let state = f.status_is(&tasks[0], TaskStatus::Waiting).await;
    f.stop().await.unwrap();

    let member = state.find_task(&tasks[0]).unwrap().member;
    assert_eq!(member.runs().len(), 2);
    assert_ne!(
        member.runs()[1].session(),
        member.runs()[0].session(),
        "the retried run is a new session of the CLI"
    );
    let renewals = member.renewals().unwrap();
    assert_eq!(renewals.used(), 1);
    assert_eq!(renewals.reason(), agent_core::decide::ladder::Trouble::NoToolCall);
    let log = std::fs::read_to_string(f.worktree(&tasks[0]).join(".fake-log")).unwrap();
    let sessions: Vec<&str> = log.lines().map(|line| line.split(' ').nth(1).unwrap()).collect();
    assert_ne!(sessions[0], sessions[1], "the CLI reports a changed session: {log}");
    let args = std::fs::read_to_string(f.worktree(&tasks[0]).join(".fake-args-2")).unwrap();
    assert!(args.contains("--session-id"), "{args}");
    assert!(!args.contains("--resume"), "{args}");
}

#[tokio::test]
async fn a_first_run_of_a_changed_cli_session_failing_without_a_tool_is_retried_once() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep,changed-session-fail,work"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "sleep"),
    ]);
    f.start().await;
    let (_, tasks) = f.start_team(&["inv-opus", "claude-1"], PARALLEL).await;
    // The first run slept in session A. A message wakes the coordinator; its CLI changed, so the woken run reports a
    // different session and ends with STATUS: FAILED without calling a tool. Because the run opened the new session, it
    // is retried once, and the retried run (a new session) does the work.
    f.status_is(&tasks[0], TaskStatus::Waiting).await;
    f.bus()
        .send(
            &agent("claude-1"),
            &Recipient::Agent(agent("inv-opus")),
            &Outgoing::Chat {
                text: "The CLI changed; please continue.".to_owned(),
            },
        )
        .await
        .unwrap();
    let state = f
        .state_where("the retried run of the changed CLI to end", |state| {
            let coordinator = state.find_task(&tasks[0]).unwrap().member;
            coordinator.runs().len() == 3 && coordinator.status() == TaskStatus::Waiting
        })
        .await;
    f.stop().await.unwrap();

    let member = state.find_task(&tasks[0]).unwrap().member;
    assert_ne!(
        member.runs()[1].session(),
        member.runs()[0].session(),
        "the CLI change is a new session identity"
    );
    let renewals = member.renewals().unwrap();
    assert_eq!(renewals.used(), 1);
    assert_eq!(renewals.reason(), agent_core::decide::ladder::Trouble::NoToolCall);
}

#[tokio::test]
async fn a_member_run_that_failed_without_a_tool_is_retried_in_a_new_session_and_told_so() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "fail,work"),
    ]);
    f.start().await;
    let (_, tasks) = f.start_team(&["inv-opus", "claude-1"], PARALLEL).await;
    // The first run of the member reported FAILED without calling a tool: it is retried once. The second run (a new
    // session, briefed) is told the reason and does the work.
    f.status_is(&tasks[1], TaskStatus::Waiting).await;
    let prompt = f.prompt(&tasks[1], 2).await;
    f.stop().await.unwrap();

    assert_eq!(
        f.runs(&tasks[1]),
        2,
        "one retried run and one working run: {}",
        f.messages()
    );
    assert!(
        prompt.contains("did not offer or did not use the tools of the bus"),
        "{prompt}"
    );
    assert!(
        !f.messages().contains("member_failed"),
        "nobody is told the member's first run failed: {}",
        f.messages()
    );
}

#[tokio::test]
async fn a_member_that_fails_again_without_a_tool_is_failed_after_its_given_retry() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "fail,fail"),
    ]);
    f.start().await;
    let (_, tasks) = f.start_team(&["inv-opus", "claude-1"], PARALLEL).await;
    // The two runs report FAILED without calling a tool: the first is the task's one retry, the second proves the
    // retry is bounded to a single run, so the member is failed and the coordinator is told and woken.
    f.status_is(&tasks[1], TaskStatus::Failed).await;
    // The coordinator is told and runs again: it takes over the item of the failed member.
    f.prompt(&tasks[0], 2).await;
    let mut shown = Vec::new();
    crate::commands::status::status(&mut f.connect().await, None, &mut shown)
        .await
        .unwrap();
    f.stop().await.unwrap();

    assert_eq!(
        f.runs(&tasks[1]),
        2,
        "the single retry ran the second failing run: {}",
        f.messages()
    );
    let messages = f.messages();
    assert!(messages.contains("member_failed"), "{messages}");
    assert!(messages.contains("claude-1 failed"), "{messages}");
    let shown = String::from_utf8(shown).unwrap();
    assert!(shown.contains("failed"), "{shown}");
    assert!(shown.contains("claude-1"), "{shown}");
}

#[tokio::test]
async fn the_second_no_tool_failure_is_named_on_the_status_line_of_the_team() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "fail,fail"),
    ]);
    f.start().await;
    let (_, tasks) = f.start_team(&["inv-opus", "claude-1"], PARALLEL).await;
    // Two runs report FAILED without calling a tool: after its one retry the member is failed, and the reason of it —
    // two runs that did not use the bus's tools — is what the team's status line names, not a bare "failed".
    f.status_is(&tasks[1], TaskStatus::Failed).await;
    let mut shown = Vec::new();
    let activity = crate::commands::status::Activity::new(
        f.home.clone(),
        agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
    );
    crate::commands::status::status_shown(
        &mut f.connect().await,
        None,
        &activity,
        crate::commands::status::Detail::Short,
        &mut shown,
    )
    .await
    .unwrap();
    f.stop().await.unwrap();

    let shown = String::from_utf8(shown).unwrap();
    assert!(
        shown.contains("two runs ended without calling a tool"),
        "the status names the reason of the failure: {shown}"
    );
}

#[tokio::test]
async fn a_member_run_that_used_a_tool_when_it_failed_is_not_retried() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "fail-first-tool:the member failed"),
    ]);
    // A declared FAILED ends the task here, as it did before the ladder took it: `mode = "off"`.
    let mut config = std::fs::read_to_string(f.home.config_file()).unwrap();
    config.push_str("\n[replacement]\nmode = \"off\"\n");
    std::fs::write(f.home.config_file(), config).unwrap();
    f.start().await;
    let (_, tasks) = f.start_team(&["inv-opus", "claude-1"], PARALLEL).await;
    // The first run of this home that streams the marker tool call failed with it used: the run is not retried for
    // "no tool call", the member is failed, and the coordinator is told and runs again.
    f.status_is(&tasks[1], TaskStatus::Failed).await;
    f.prompt(&tasks[0], 2).await;
    f.stop().await.unwrap();

    assert_eq!(
        f.runs(&tasks[1]),
        1,
        "a run that used a tool is not retried: {}",
        f.messages()
    );
    let messages = f.messages();
    assert!(messages.contains("member_failed"), "{messages}");
    assert!(messages.contains("claude-1 failed"), "{messages}");
}

/// The script-notice messages of `notice` on the bus for `to`, as (fields, text) pairs, in order.
fn notices(notice: &str, to: &str, messages: &str) -> Vec<(Vec<(String, String)>, String)> {
    messages
        .lines()
        .filter_map(|line| {
            let value: serde_json::Value = serde_json::from_str(line).ok()?;
            if value["data"]["notice"].as_str() != Some(notice) || value["to"].as_str() != Some(to) {
                return None;
            }
            let fields = value["data"]["fields"]
                .as_object()
                .map(|map| {
                    map.iter()
                        .filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned())))
                        .collect()
                })
                .unwrap_or_default();
            let text = value["text"].as_str().unwrap_or_default().to_owned();
            Some((fields, text))
        })
        .collect()
}

/// The one script-notice message of `notice` on the bus for `to`.
fn single_notice(notice: &str, to: &str, messages: &str) -> (Vec<(String, String)>, String) {
    let mut found = notices(notice, to, messages);
    assert_eq!(found.len(), 1, "one {notice} for {to}: {messages}");
    found.pop().unwrap()
}

/// The coordinator's next run after a member failed on an item reads the `member_failed` notice whose text names the
/// member, the item, the branch, what the member said last — the words before its `STATUS:` line — and only the
/// choices its role allows: take over the item and report `STATUS: DONE`, or ask the human. No choice to give the
/// item to another member: the harness publishes an item only while its assignee task waits.
#[tokio::test]
async fn a_double_no_tool_failure_tells_the_coordinators_next_run_the_member_the_item_and_its_last_words() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "fail,fail"),
    ]);
    f.start().await;
    let (_, tasks) = f.start_team(&["inv-opus", "claude-1"], PARALLEL).await;
    // The two runs report FAILED without calling a tool: the first is the task's one retry, the second fails the
    // member, and the coordinator is told and runs again, reading the notice with its next run.
    f.status_is(&tasks[1], TaskStatus::Failed).await;
    f.prompt(&tasks[0], 2).await;
    f.stop().await.unwrap();

    let (fields, text) = single_notice("member_failed", "inv-opus", &f.messages());
    assert_eq!(
        fields,
        [
            ("branch".to_owned(), format!("agents/claude-1/{}-1.1", tasks[1])),
            ("item".to_owned(), "1.1".to_owned()),
            ("member".to_owned(), "claude-1".to_owned()),
        ]
    );
    assert!(text.contains("claude-1 failed on item 1.1"), "{text}");
    assert!(
        text.contains(
            "What it said:\n\nI could not do it.\n\nThe harness publishes an item only while its assignee task waits."
        ),
        "{text}"
    );
    assert!(
        text.contains("If you take over the work, still report `STATUS: DONE`"),
        "{text}"
    );
    assert!(
        text.contains("Or ask the human (a questions file, `STATUS: QUESTIONS`)"),
        "{text}"
    );
    assert!(!text.contains("give its work to another member"), "{text}");
    let notifications = f.notifications();
    assert!(
        notifications
            .iter()
            .any(|notice| notice.contains("failed twice without calling a tool")),
        "{notifications:?}"
    );
}

/// A run that used a tool when it failed is not retried; the member fails and the coordinator's next run reads the same
/// notice, with the member, the item and the last words.
#[tokio::test]
async fn a_member_that_failed_after_using_a_tool_tells_the_coordinators_next_run_the_member_the_item_and_its_last_words()
 {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "fail-first-tool:the member failed"),
    ]);
    // A declared FAILED ends the task here, as it did before the ladder took it: `mode = "off"`.
    let mut config = std::fs::read_to_string(f.home.config_file()).unwrap();
    config.push_str("\n[replacement]\nmode = \"off\"\n");
    std::fs::write(f.home.config_file(), config).unwrap();
    f.start().await;
    let (_, tasks) = f.start_team(&["inv-opus", "claude-1"], PARALLEL).await;
    // The first run of this home that streams the marker tool call failed with it used: the run is not retried for
    // "no tool call", the member is failed, and the coordinator is told and runs again.
    f.status_is(&tasks[1], TaskStatus::Failed).await;
    f.prompt(&tasks[0], 2).await;
    f.stop().await.unwrap();

    assert_eq!(
        f.runs(&tasks[1]),
        1,
        "a run that used a tool is not retried: {}",
        f.messages()
    );
    let (fields, text) = single_notice("member_failed", "inv-opus", &f.messages());
    assert_eq!(
        fields,
        [
            ("branch".to_owned(), format!("agents/claude-1/{}-1.1", tasks[1])),
            ("item".to_owned(), "1.1".to_owned()),
            ("member".to_owned(), "claude-1".to_owned()),
        ]
    );
    assert!(text.contains("claude-1 failed on item 1.1"), "{text}");
    assert!(text.contains("What it said:\n\nI could not do it.\n\n"), "{text}");
    assert!(
        text.contains("Or ask the human (a questions file, `STATUS: QUESTIONS`)"),
        "{text}"
    );
}

/// A member that failed without an item is told with all three choices, the give-away one included, and no item detail.
#[tokio::test]
async fn a_failed_member_without_an_item_is_told_with_the_choice_to_give_its_work_away() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "fail,fail"),
    ]);
    f.start().await;
    let (_, tasks) = f.start_team(&["inv-opus", "claude-1"], PLAIN).await;
    f.status_is(&tasks[1], TaskStatus::Failed).await;
    let prompt = f.prompt(&tasks[0], 2).await;
    f.stop().await.unwrap();

    assert!(
        prompt
            .strip_prefix("# YOUR SESSION GOES ON\n")
            .is_some_and(|rest| rest.contains("# YOU HAVE BEEN WOKEN UP (team ")),
        "{prompt}"
    );
    let (fields, text) = single_notice("member_failed", "inv-opus", &f.messages());
    assert_eq!(fields, [("member".to_owned(), "claude-1".to_owned())]);
    assert!(text.contains("claude-1 failed"), "{text}");
    assert!(
        text.contains(
            "What it said:\n\nI could not do it.\n\nDecide: give its work to another member, do it yourself, or ask \
             the human (a questions file, `STATUS: QUESTIONS`)"
        ),
        "{text}"
    );
}

/// A first no-tool failure that the retry repairs is invisible to the human and to the coordinator as a failure: no
/// `member_failed` notice and no notification are written for it.
#[tokio::test]
async fn a_no_tool_failure_that_is_retried_tells_neither_the_coordinator_nor_the_human() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "fail,work"),
    ]);
    f.start().await;
    let (_, tasks) = f.start_team(&["inv-opus", "claude-1"], PLAIN).await;
    // The first run reported FAILED without calling a tool and was retried once; the retried run did the work, so the
    // task is not failed and nobody is told of a failure.
    f.status_is(&tasks[1], TaskStatus::Waiting).await;
    f.stop().await.unwrap();

    assert_eq!(
        f.runs(&tasks[1]),
        2,
        "one retried run and one working run: {}",
        f.messages()
    );
    let messages = f.messages();
    assert!(!messages.contains("member_failed"), "{messages}");
    assert!(
        f.notifications().is_empty(),
        "a retried run that then did the work tells the human nothing: {:?}",
        f.notifications()
    );
}

#[tokio::test]
async fn the_retry_of_a_failed_run_without_a_tool_does_not_repeat_after_a_restart_of_the_daemon() {
    let mut f = RestartFixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "slowfail,fail"),
    ]);
    f.start().await;
    let (_, tasks) = f.start_team(&["inv-opus", "claude-1"], PARALLEL).await;
    // The first run (slowfail) is running when the free space drops below what a new run needs: it fails without a
    // tool, is retried once, and the retried run stays queued on the disk gate, a deterministic point to stop.
    f.status_is(&tasks[1], TaskStatus::Running).await;
    f.free_space.set(10 * GIBIBYTE);
    f.status_is(&tasks[1], TaskStatus::Queued).await;
    assert_eq!(
        f.runs(&tasks[1]),
        1,
        "the retried run waits for the disk: {}",
        f.messages()
    );
    f.stop().await.unwrap();

    // After a restart the retry is still a single one: the task is still queued for its second run, held by the gate.
    f.start().await;
    f.status_is(&tasks[1], TaskStatus::Queued).await;
    assert_eq!(
        f.runs(&tasks[1]),
        1,
        "the retry is not repeated after a restart: {}",
        f.messages()
    );

    // With the space back the second run (fail) fails without a tool, and the task is not retried again.
    f.free_space.set(200 * GIBIBYTE);
    f.status_is(&tasks[1], TaskStatus::Failed).await;
    f.prompt(&tasks[0], 2).await;
    f.stop().await.unwrap();

    assert_eq!(
        f.runs(&tasks[1]),
        2,
        "one retried run and one failing run: {}",
        f.messages()
    );
    let messages = f.messages();
    assert!(messages.contains("member_failed"), "{messages}");
    assert!(messages.contains("claude-1 failed"), "{messages}");
}

/// The run of a no-tool retry that was still queued when the daemon was restarted starts in a fresh session after the
/// restart too: the renewal is durable, the retry stays one, and the retried run is not resumed from the session
/// before it.
#[tokio::test]
async fn a_no_tool_retry_still_starts_fresh_after_a_restart_of_the_daemon() {
    let mut f = RestartFixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "slowfail,fail"),
    ]);
    f.start().await;
    let (_, tasks) = f.start_team(&["inv-opus", "claude-1"], PARALLEL).await;
    // The first run (slowfail) is running when the free space drops below what a new run needs: it fails without a tool,
    // is retried once, and the retried run stays queued on the disk gate, a deterministic point to stop.
    f.status_is(&tasks[1], TaskStatus::Running).await;
    f.free_space.set(10 * GIBIBYTE);
    f.status_is(&tasks[1], TaskStatus::Queued).await;
    f.stop().await.unwrap();

    // After the restart the retry is still one, and with the space back the retried run starts in a fresh session.
    f.start().await;
    f.free_space.set(200 * GIBIBYTE);
    let state = f.status_is(&tasks[1], TaskStatus::Failed).await;
    f.stop().await.unwrap();

    assert_eq!(
        f.runs(&tasks[1]),
        2,
        "the retry is still a single one: {}",
        f.messages()
    );
    let log = std::fs::read_to_string(f.worktree(&tasks[1]).join(".fake-log")).unwrap();
    let sessions: Vec<&str> = log.lines().map(|line| line.split(' ').nth(1).unwrap()).collect();
    assert_ne!(sessions[0], sessions[1], "the retried run is a fresh session: {log}");
    let args = std::fs::read_to_string(f.worktree(&tasks[1]).join(".fake-args-2")).unwrap();
    assert!(args.contains("--session-id"), "{args}");
    assert!(!args.contains("--resume"), "{args}");
    let member = state.find_task(&tasks[1]).unwrap().member;
    assert_eq!(member.runs().len(), 2);
    assert_ne!(
        member.runs()[1].session(),
        member.runs()[0].session(),
        "the state keeps the fresh session of the retried run"
    );
}

#[tokio::test]
async fn a_message_to_a_member_that_sleeps_starts_its_task_again_with_the_wake() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "sleep"),
    ]);
    f.start().await;
    let (team, tasks) = f.start_team(&["inv-opus", "claude-1"], PLAIN).await;
    f.status_is(&tasks[0], TaskStatus::Waiting).await;
    f.status_is(&tasks[1], TaskStatus::Waiting).await;
    assert_eq!(f.runs(&tasks[1]), 1, "its first run slept: {}", f.messages());

    f.bus()
        .send(
            &agent("inv-opus"),
            &Recipient::Agent(agent("claude-1")),
            &Outgoing::Chat {
                text: "Please read the README.".to_owned(),
            },
        )
        .await
        .unwrap();
    let prompt = f.prompt(&tasks[1], 2).await;
    f.status_is(&tasks[1], TaskStatus::Waiting).await;
    f.stop().await.unwrap();

    assert!(
        prompt
            .strip_prefix("# YOUR SESSION GOES ON\n")
            .is_some_and(|rest| rest.contains("# YOU HAVE BEEN WOKEN UP (team ")),
        "{prompt}"
    );
    assert!(prompt.contains(team.as_str()), "{prompt}");
    assert_eq!(f.runs(&tasks[0]), 1, "the coordinator was not woken: {}", f.messages());
}

#[tokio::test]
async fn a_request_for_a_worker_goes_to_the_first_free_worker_and_its_result_returns_to_the_requester() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "sleep"),
        worker("glm-1", "sleep,done:Result: three files."),
        worker("glm-2", "sleep,done:Result: other."),
    ]);
    f.start().await;
    let (team, tasks) = f.start_team(&["inv-opus", "claude-1", "glm-1", "glm-2"], PLAIN).await;
    for task in &tasks {
        f.status_is(task, TaskStatus::Waiting).await;
    }
    assert_eq!(f.runs(&tasks[2]), 1, "a worker is not started again before it is asked");

    let id = f
        .bus()
        .delegate(&Delegation {
            step: None,
            team: team.clone(),
            requester: agent("claude-1"),
            task: tasks[1].clone(),
            repo: "example".parse().unwrap(),
            branch: format!("agents/claude-1/{}", tasks[1]).parse().unwrap(),
            worktree: abs(&f.worktree(&tasks[1])),
            dispatcher: Program::from_str("true").unwrap(),
            request: "List the files under src/.".to_owned(),
            context: "The module is small.".to_owned(),
        })
        .await
        .unwrap();
    let prompt = f.prompt(&tasks[2], 2).await;
    let request = f.request_with(id, DelegationStatus::Done).await;
    f.stop().await.unwrap();

    assert!(prompt.contains("A REQUEST FROM claude-1 (H1)"), "{prompt}");
    assert!(prompt.contains("List the files under src/."), "{prompt}");
    assert_eq!(
        request.worker,
        Some(agent("glm-1")),
        "the first free worker in the configured order"
    );
    assert_eq!(request.helper_task, Some(tasks[2].clone()));
    assert!(request.summary.contains("Result: three files."), "{}", request.summary);
    assert!(
        !request.summary.contains("STATUS:"),
        "the status line is not the result: {}",
        request.summary
    );
    assert_eq!(f.runs(&tasks[3]), 1, "the second worker was not needed");
    let messages = f.messages();
    assert!(messages.contains("helper_result"), "{messages}");
}

#[tokio::test]
async fn a_usable_worker_request_logs_one_decision_and_idle_polls_log_none() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "sleep"),
        worker("glm-1", "sleep,done:Result: three files."),
        worker("glm-2", "sleep,done:Result: other."),
    ]);
    let mut config = std::fs::read_to_string(f.home.config_file()).unwrap();
    config.push_str("\n[log]\nlevel = \"debug\"\n");
    std::fs::write(f.home.config_file(), config).unwrap();
    f.start().await;
    let (team, tasks) = f.start_team(&["inv-opus", "claude-1", "glm-1", "glm-2"], PLAIN).await;
    for task in &tasks {
        f.status_is(task, TaskStatus::Waiting).await;
    }
    f.answered().await;

    let marker = "private-delegation-marker";
    let id = f
        .bus()
        .delegate(&Delegation {
            step: None,
            team,
            requester: agent("claude-1"),
            task: tasks[1].clone(),
            repo: "example".parse().unwrap(),
            branch: format!("agents/claude-1/{}", tasks[1]).parse().unwrap(),
            worktree: abs(&f.worktree(&tasks[1])),
            dispatcher: Program::from_str("true").unwrap(),
            request: format!("Do not log this request: {marker}"),
            context: format!("Nor this context: {marker}"),
        })
        .await
        .unwrap();
    f.prompt(&tasks[2], 2).await;
    f.request_with(id, DelegationStatus::Done).await;
    f.answered().await;
    f.stop().await.unwrap();

    let logs = Reader::open(&f.home.history_file()).unwrap().daemon_logs().unwrap();
    let decisions: Vec<_> = logs
        .iter()
        .filter(|row| {
            row.event() == LogEvent::DecisionTaken
                && row.fields().get("decision").and_then(|value| value.as_str()) == Some("first_free_worker")
        })
        .collect();
    assert_eq!(
        decisions.len(),
        1,
        "idle polls and one usable request must produce exactly one row: {decisions:?}"
    );
    let row = decisions[0];
    let input = row.fields().get("input").unwrap().to_string();
    let result = row.fields().get("result").unwrap().to_string();
    assert!(input.contains("glm-1") && input.contains("glm-2"), "{input}");
    assert!(
        result.contains("glm-1") && result.contains("\"request_id\":1"),
        "{result}"
    );
    assert!(
        !format!("{:?}", row.fields()).contains(marker),
        "delegation text leaked into {row:?}"
    );
}

#[tokio::test]
async fn a_worker_that_fails_returns_the_failure_to_the_requester() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "sleep"),
        worker("glm-1", "sleep,fail"),
    ]);
    f.start().await;
    let (team, tasks) = f.start_team(&["inv-opus", "claude-1", "glm-1"], PLAIN).await;
    for task in &tasks {
        f.status_is(task, TaskStatus::Waiting).await;
    }

    f.stop().await.unwrap();
    let id = f
        .bus()
        .delegate(&Delegation {
            step: None,
            team,
            requester: agent("claude-1"),
            task: tasks[1].clone(),
            repo: "example".parse().unwrap(),
            branch: format!("agents/claude-1/{}", tasks[1]).parse().unwrap(),
            worktree: abs(&f.worktree(&tasks[1])),
            dispatcher: Program::from_str("true").unwrap(),
            request: "Do it.".to_owned(),
            context: "None.".to_owned(),
        })
        .await
        .unwrap();
    f.stage_legacy_request(id);
    f.start().await;
    f.status_is(&tasks[2], TaskStatus::Failed).await;
    let request = f.request_with(id, DelegationStatus::Failed).await;
    f.stop().await.unwrap();

    assert!(request.summary.contains("I could not do it."), "{}", request.summary);
    assert!(f.messages().contains("\"status\":\"failed\""), "{}", f.messages());
}

/// A team of two normal agents and a worker, with its ID and tasks; the first agent asks for the worker.
struct Pair {
    team: TeamId,
    tasks: Vec<TaskId>,
    requester: &'static str,
    other: &'static str,
    worker: &'static str,
}

impl Fixture {
    /// Starts the team of `requester`, `other` and `worker` on a list without items.
    async fn start_pair(&self, requester: &'static str, other: &'static str, worker: &'static str) -> Pair {
        let (team, tasks) = self.start_team(&[requester, other, worker], PLAIN).await;
        Pair {
            team,
            tasks,
            requester,
            other,
            worker,
        }
    }

    /// Puts a request of the requester of `pair` for a worker on the bus.
    async fn delegate(&self, pair: &Pair, request: &str) -> RequestId {
        let task = &pair.tasks[0];
        self.bus()
            .delegate(&Delegation {
                step: None,
                team: pair.team.clone(),
                requester: agent(pair.requester),
                task: task.clone(),
                repo: "example".parse().unwrap(),
                branch: format!("agents/{}/{task}", pair.requester).parse().unwrap(),
                worktree: abs(&self.worktree(task)),
                dispatcher: Program::from_str("true").unwrap(),
                request: request.to_owned(),
                context: "None.".to_owned(),
            })
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn the_requests_of_two_teams_on_one_bus_are_each_served_by_a_worker_of_their_own_team() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        normal("claude-1", "sleep"),
        normal("claude-2", "sleep"),
        worker("glm-1", "sleep,done:Result: one."),
        normal("claude-3", "sleep"),
        normal("claude-4", "sleep"),
        worker("glm-2", "sleep,done:Result: two."),
    ]);
    f.start().await;
    let one = f.start_pair("claude-1", "claude-2", "glm-1").await;
    let two = f.start_pair("claude-3", "claude-4", "glm-2").await;
    // The daemon looks at the teams in the order of their IDs: the oldest request on the bus is the later team's, so
    // the earlier team, which has a free worker, sees it first.
    let (earlier, later) = if one.team < two.team { (one, two) } else { (two, one) };
    // A team the daemon looked at after its last run sleeps on the bus; from then on both teams are looked at together.
    for pair in [&earlier, &later] {
        for (task, member) in pair.tasks.iter().zip([pair.requester, pair.other, pair.worker]) {
            f.status_is(task, TaskStatus::Waiting).await;
            f.bus_state_is(&pair.team, member, MemberState::Sleeping).await;
        }
    }

    let of_later = f.delegate(&later, "Count the lines.").await;
    let of_earlier = f.delegate(&earlier, "List the files.").await;
    let later_served = f.request_with(of_later, DelegationStatus::Done).await;
    let earlier_served = f.request_with(of_earlier, DelegationStatus::Done).await;
    f.stop().await.unwrap();

    assert_eq!(later_served.worker, Some(agent(later.worker)));
    assert_eq!(later_served.helper_task, Some(later.tasks[2].clone()));
    assert_eq!(earlier_served.worker, Some(agent(earlier.worker)));
    assert_eq!(earlier_served.helper_task, Some(earlier.tasks[2].clone()));
}

#[tokio::test]
async fn a_worker_whose_run_cannot_start_fails_the_request_and_the_requester_is_told() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        normal("claude-1", "sleep"),
        normal("claude-2", "sleep"),
        worker("glm-1", "sleep,done:Result: never."),
    ]);
    f.start().await;
    let pair = f.start_pair("claude-1", "claude-2", "glm-1").await;
    for task in &pair.tasks {
        f.status_is(task, TaskStatus::Waiting).await;
    }
    std::fs::remove_dir_all(f.worktree(&pair.tasks[2])).unwrap();

    let id = f.delegate(&pair, "Do it.").await;
    let request = f.request_with(id, DelegationStatus::Failed).await;
    let state = f.status_is(&pair.tasks[2], TaskStatus::Failed).await;
    f.wait_for("the requester to be told", || {
        f.messages().contains("\"status\":\"failed\"")
    })
    .await;
    f.stop().await.unwrap();

    assert_eq!(request.worker, Some(agent("glm-1")));
    assert_eq!(
        state.find_task(&pair.tasks[2]).unwrap().member.runs().len(),
        1,
        "the worker had no second run"
    );
}

#[tokio::test]
async fn a_member_whose_run_cannot_start_tells_the_coordinator() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "sleep"),
    ]);
    f.start().await;
    let (_, tasks) = f.start_team(&["inv-opus", "claude-1"], PLAIN).await;
    for task in &tasks {
        f.status_is(task, TaskStatus::Waiting).await;
    }
    std::fs::remove_dir_all(f.worktree(&tasks[1])).unwrap();

    f.bus()
        .send(
            &agent("inv-opus"),
            &Recipient::Agent(agent("claude-1")),
            &Outgoing::Chat {
                text: "Please read the README.".to_owned(),
            },
        )
        .await
        .unwrap();
    f.status_is(&tasks[1], TaskStatus::Failed).await;
    f.wait_for("the coordinator to be told", || {
        f.messages().contains("member_no_status")
    })
    .await;
    f.prompt(&tasks[0], 2).await;
    f.stop().await.unwrap();

    assert!(f.messages().contains("claude-1 ended its turn"), "{}", f.messages());
}

#[tokio::test]
async fn a_worker_whose_questions_cannot_be_used_fails_the_request_as_one_without_a_result() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        normal("claude-1", "sleep"),
        normal("claude-2", "sleep"),
        worker("glm-1", "sleep,questions"),
    ]);
    f.start().await;
    let pair = f.start_pair("claude-1", "claude-2", "glm-1").await;
    for task in &pair.tasks {
        f.status_is(task, TaskStatus::Waiting).await;
    }

    f.stop().await.unwrap();
    let id = f.delegate(&pair, "Do it.").await;
    f.stage_legacy_request(id);
    f.start().await;
    let request = f.request_with(id, DelegationStatus::Failed).await;
    f.stop().await.unwrap();

    let sentence = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts/harness/team/worker-no-result.md"),
    )
    .unwrap();
    assert!(request.summary.starts_with(sentence.trim_end()), "{}", request.summary);
}

#[tokio::test]
async fn a_team_whose_lead_is_done_and_whose_members_wait_is_closed_and_the_human_is_told_once() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "slowdone"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "sleep"),
        worker("glm-1", "sleep"),
    ]);
    f.start().await;

    let (team, tasks) = f.start_team(&["inv-opus", "claude-1", "glm-1"], PLAIN).await;
    let state = f.status_is(&tasks[0], TaskStatus::Done).await;
    f.wait_for("the notification", || {
        f.notifications().iter().any(|text| text.contains("is finished"))
    })
    .await;
    let bus = loop {
        let bus = f.bus().team_get(&team).await.unwrap();
        if bus.done {
            break bus;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    f.stop().await.unwrap();

    assert_eq!(task_status(&state, &tasks[1]), TaskStatus::Done, "a member that waited");
    assert_eq!(task_status(&state, &tasks[2]), TaskStatus::Done, "a worker that waited");
    assert!(bus.done);
    let notices: Vec<String> = f
        .notifications()
        .into_iter()
        .filter(|text| text.contains("is finished"))
        .collect();
    assert_eq!(notices.len(), 1, "the human is told once: {notices:?}");
}

#[tokio::test]
async fn a_closed_team_is_not_closed_again_when_the_daemon_restarts() {
    let mut f = Fixture::new(&[
        normal("claude-1", "done"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
    ]);
    f.start().await;
    let (_, tasks) = f.start_team(&["claude-1"], PLAIN).await;
    f.status_is(&tasks[0], TaskStatus::Done).await;
    f.wait_for("the notification", || {
        f.notifications().iter().any(|text| text.contains("is finished"))
    })
    .await;
    f.stop().await.unwrap();

    f.start().await;
    f.answered().await;
    f.stop().await.unwrap();

    let notices = f
        .notifications()
        .into_iter()
        .filter(|text| text.contains("is finished"))
        .count();
    assert_eq!(notices, 1);
}

#[tokio::test]
async fn a_member_whose_repository_left_the_configuration_fails_at_its_next_start_and_the_coordinator_is_told() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "slowdone"),
    ]);
    f.start().await;
    let (_, tasks) = f.start_team(&["inv-opus", "claude-1"], PARALLEL).await;
    f.status_is(&tasks[1], TaskStatus::Running).await;
    f.stop().await.unwrap();
    assert_eq!(
        task_status(&f.state(), &tasks[1]),
        TaskStatus::Queued,
        "the run was interrupted"
    );
    let config = std::fs::read_to_string(f.home.config_file()).unwrap();
    let without = config.replace("[repos.example]\nbase_branch = \"main\"\ngate = [\"true\"]\n", "");
    assert_ne!(without, config, "the repository is in the configuration");
    std::fs::write(f.home.config_file(), without).unwrap();

    f.start().await;
    f.status_is(&tasks[1], TaskStatus::Failed).await;
    f.wait_for("the coordinator to be told", || {
        f.messages().contains("member_no_status")
    })
    .await;
    f.stop().await.unwrap();

    assert!(f.messages().contains("claude-1 ended its turn"), "{}", f.messages());
}

#[tokio::test]
async fn a_free_member_is_given_the_next_item_when_the_daemon_looks_at_the_team_again() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "done"),
    ]);
    base_origin(&f);
    f.start().await;
    let (team, tasks) = f.start_team(&["inv-opus", "claude-1"], PARALLEL).await;
    f.status_is(&tasks[1], TaskStatus::Waiting).await;
    f.status_is(&tasks[0], TaskStatus::Waiting).await;
    f.stop().await.unwrap();
    // The first item has its pull request open (a later item of the plan does that): the member is free.
    let mut state = f.state();
    {
        let mut team_mut = state.team_mut(&team).unwrap();
        let mut item = team_mut.item_mut("1.1".parse().unwrap()).unwrap();
        let branch = format!("agents/claude-1/{}-1.1", tasks[1]).parse().unwrap();
        item.advance(ItemPhase::InReview {
            pr: PullRequest {
                number: PrNumber::new(std::num::NonZeroU32::new(5).unwrap()),
                branch,
                opened_at: Timestamp::now(&agent_runtime::clock::SystemClock).unwrap(),
            },
            reviews: Vec::new(),
        })
        .unwrap();
    }
    std::fs::write(f.home.state_file(), state.to_json().unwrap()).unwrap();

    f.start().await;
    let prompt = f.prompt(&tasks[1], 2).await;
    let state = f.status_is(&tasks[1], TaskStatus::Waiting).await;
    f.stop().await.unwrap();

    assert!(
        prompt
            .strip_prefix("# YOUR SESSION GOES ON\n")
            .is_some_and(|rest| rest.contains("# A NEW ITEM FOR YOU: 2.1")),
        "{prompt}"
    );
    assert!(prompt.contains("## Your item: 2.1 — Two"), "{prompt}");
    let branch = format!("agents/claude-1/{}-2.1", tasks[1]);
    assert_eq!(
        git(&f.worktree(&tasks[1]), &["rev-parse", "--abbrev-ref", "HEAD"]),
        branch
    );
    let phase = state.team(&team).unwrap().items()[1].phase().clone();
    assert!(
        matches!(&phase, ItemPhase::InProgress { assignee, branch: b } if assignee.as_str() == "claude-1" && b.as_str() == branch),
        "{phase:?}"
    );
}

#[tokio::test]
async fn a_bus_that_is_down_is_tried_again_and_nothing_is_lost() {
    let flaky = fixture_script("flaky-agentbus.sh");
    let mut f = Fixture::with_agentbus(
        &[
            investigator("inv-opus", "sleep"),
            investigator("inv-codex", "sleep"),
            investigator("inv-gemini", "sleep"),
            normal("claude-1", "slowdone"),
        ],
        &flaky,
    );
    f.start().await;
    let (_, tasks) = f.start_team(&["inv-opus", "claude-1"], PARALLEL).await;
    f.status_is(&tasks[0], TaskStatus::Waiting).await;
    let down = f.home.root().join("flaky-bus-down");
    std::fs::write(&down, "").unwrap();

    f.status_is(&tasks[1], TaskStatus::Waiting).await;
    let refused = f.home.root().join("flaky-bus-refused");
    f.wait_for("the notice for the coordinator to be refused", || {
        std::fs::read_to_string(&refused).is_ok_and(|calls| calls.lines().any(|call| call == "send"))
    })
    .await;
    assert_eq!(
        f.runs(&tasks[0]),
        1,
        "the coordinator cannot be told while the bus is down"
    );
    std::fs::remove_file(&down).unwrap();

    let woken = f.prompt(&tasks[0], 2).await;
    f.stop().await.unwrap();

    assert!(woken.contains("YOU HAVE BEEN WOKEN UP"), "{woken}");
    assert!(
        f.messages().contains("claude-1 reported DONE on item 1.1"),
        "{}",
        f.messages()
    );
}

// ---- what the bus refuses, and what git refuses ------------------------------------------------------------------

mod refusals {
    use agent_runtime::agentbus::{AgentBusError, BusCommand, FailureClass};
    use agent_runtime::process::CaptureError;

    use super::super::is_transient;

    fn failed(class: FailureClass, exit_code: i32) -> AgentBusError {
        AgentBusError::Failed {
            command: BusCommand::HelperSet,
            exit_code,
            class,
            message: "refused".to_owned(),
        }
    }

    #[test]
    fn a_bus_that_cannot_be_reached_or_has_trouble_with_its_files_is_tried_again() {
        for error in [
            failed(FailureClass::Storage, 8),
            failed(FailureClass::Process, 10),
            failed(FailureClass::Unclassified, 1),
            AgentBusError::Run {
                command: BusCommand::Send,
                source: CaptureError::Timeout {
                    limit: std::time::Duration::from_secs(1),
                },
            },
        ] {
            assert!(is_transient(&error), "{error:?}");
        }
    }

    #[test]
    fn a_request_the_bus_refuses_for_good_is_not_tried_again() {
        for (class, code) in [
            (FailureClass::InvalidArgument, 2),
            (FailureClass::NotFound, 3),
            (FailureClass::NotInTeam, 4),
            (FailureClass::Permission, 5),
            (FailureClass::Conflict, 6),
            (FailureClass::InvalidState, 7),
            (FailureClass::UnknownTool, 9),
        ] {
            assert!(!is_transient(&failed(class, code)), "{class:?}");
        }
    }
}

#[tokio::test]
async fn what_the_bus_refuses_for_good_is_dropped_and_what_follows_is_done() {
    let flaky = fixture_script("flaky-agentbus.sh");
    let mut f = Fixture::with_agentbus(
        &[
            investigator("inv-opus", "sleep"),
            investigator("inv-codex", "sleep"),
            investigator("inv-gemini", "sleep"),
            normal("claude-1", "slowdone"),
            normal("claude-2", "done"),
        ],
        &flaky,
    );
    f.start().await;
    let refuse = f.home.root().join("flaky-bus-refuse-once");
    std::fs::write(&refuse, "send").unwrap();

    let (_, tasks) = f.start_team(&["inv-opus", "claude-1", "claude-2"], PARALLEL).await;
    f.wait_for("the notice about claude-2 to be refused", || !refuse.exists())
        .await;
    let woken = f.prompt(&tasks[0], 2).await;
    f.stop().await.unwrap();

    assert!(woken.contains("YOU HAVE BEEN WOKEN UP"), "{woken}");
    let messages = f.messages();
    assert!(messages.contains("claude-1 reported DONE on item 1.1"), "{messages}");
    assert!(
        !messages.contains("claude-2 reported DONE"),
        "the refused notice is not sent again: {messages}"
    );
}

#[tokio::test]
async fn an_item_whose_branch_cannot_be_started_waits_and_the_daemon_goes_on() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "done"),
    ]);
    f.start().await;
    let (team, tasks) = f.start_team(&["inv-opus", "claude-1"], PARALLEL).await;
    f.status_is(&tasks[1], TaskStatus::Waiting).await;
    f.status_is(&tasks[0], TaskStatus::Waiting).await;
    f.stop().await.unwrap();
    // A ref under the next item's branch name blocks git from creating it.
    git(
        &f.repo,
        &["branch", &format!("agents/claude-1/{}-2.1/block", tasks[1]), "main"],
    );
    let mut state = f.state();
    {
        let mut team_mut = state.team_mut(&team).unwrap();
        let mut item = team_mut.item_mut("1.1".parse().unwrap()).unwrap();
        item.advance(ItemPhase::InReview {
            pr: PullRequest {
                number: PrNumber::new(std::num::NonZeroU32::new(5).unwrap()),
                branch: format!("agents/claude-1/{}-1.1", tasks[1]).parse().unwrap(),
                opened_at: Timestamp::now(&agent_runtime::clock::SystemClock).unwrap(),
            },
            reviews: Vec::new(),
        })
        .unwrap();
    }
    std::fs::write(f.home.state_file(), state.to_json().unwrap()).unwrap();

    f.start().await;
    f.answered().await;
    let state = f.state();
    f.stop().await.unwrap();

    let phase = state.team(&team).unwrap().items()[1].phase().clone();
    assert!(matches!(phase, ItemPhase::Pending), "{phase:?}");
    assert_eq!(task_status(&state, &tasks[1]), TaskStatus::Waiting);
    assert_eq!(
        f.runs(&tasks[1]),
        1,
        "the member was not woken for an item it was not given"
    );
}

#[tokio::test]
async fn an_item_whose_branch_could_not_be_started_is_given_out_when_the_branch_can_be_made() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "done"),
    ]);
    base_origin(&f);
    f.start().await;
    let (team, tasks) = f.start_team(&["inv-opus", "claude-1"], PARALLEL).await;
    f.status_is(&tasks[1], TaskStatus::Waiting).await;
    // The coordinator is woken for the member's DONE; when that run is over, nothing is left for the team to do.
    f.prompt(&tasks[0], 2).await;
    f.state_where("the second run of the coordinator to end", |state| {
        let coordinator = state.find_task(&tasks[0]).unwrap().member;
        coordinator.runs().len() == 2 && coordinator.status() == TaskStatus::Waiting
    })
    .await;
    f.stop().await.unwrap();
    // A ref under the next item's branch name blocks git from creating it until it is removed.
    let next_branch = format!("agents/claude-1/{}-2.1", tasks[1]);
    let blocker = format!("{next_branch}/block");
    git(&f.repo, &["branch", &blocker, "main"]);
    let mut state = f.state();
    {
        let mut team_mut = state.team_mut(&team).unwrap();
        let mut item = team_mut.item_mut("1.1".parse().unwrap()).unwrap();
        item.advance(ItemPhase::InReview {
            pr: PullRequest {
                number: PrNumber::new(std::num::NonZeroU32::new(5).unwrap()),
                branch: format!("agents/claude-1/{}-1.1", tasks[1]).parse().unwrap(),
                opened_at: Timestamp::now(&agent_runtime::clock::SystemClock).unwrap(),
            },
            reviews: Vec::new(),
        })
        .unwrap();
    }
    std::fs::write(f.home.state_file(), state.to_json().unwrap()).unwrap();
    f.start().await;
    // The daemon's first look after the start could not give the item out, and no run is left to end: only the
    // daemon's clock can give the item out from now on.
    f.answered().await;
    assert_eq!(f.runs(&tasks[1]), 1, "the item cannot start yet");
    assert_eq!(f.runs(&tasks[0]), 2, "the coordinator has nothing to do");

    git(&f.repo, &["branch", "-D", &blocker]);
    let prompt = f.prompt(&tasks[1], 2).await;
    f.stop().await.unwrap();

    assert!(
        prompt
            .strip_prefix("# YOUR SESSION GOES ON\n")
            .is_some_and(|rest| rest.contains("# A NEW ITEM FOR YOU: 2.1")),
        "{prompt}"
    );
    assert_eq!(
        git(&f.worktree(&tasks[1]), &["rev-parse", "--abbrev-ref", "HEAD"]),
        next_branch
    );
}

// ---- the rounds of a team ----------------------------------------------------------------------------------------

/// The rounds the run number `n` (from 0) of `task` works for, as the state says.
fn rounds_of(state: &State, task: &TaskId, n: usize) -> Vec<agent_core::ids::RoundId> {
    state.find_task(task).unwrap().member.runs()[n].rounds().to_vec()
}

/// The ends of the rounds of the only team of `state`, oldest round first.
fn ends_of(state: &State) -> Vec<Option<agent_core::state::RoundEnd>> {
    state.teams()[0]
        .rounds()
        .iter()
        .map(agent_core::state::Round::ended)
        .collect()
}

#[tokio::test]
async fn the_first_items_of_a_team_get_a_round_each_when_the_team_starts_and_every_run_names_the_rounds_of_its_role() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "sleep"),
        normal("claude-2", "sleep"),
    ]);
    f.start().await;

    let (team, tasks) = f.start_team(&["inv-opus", "claude-1", "claude-2"], PARALLEL).await;
    let state = f
        .state_where("every task to have run once", |state| {
            tasks
                .iter()
                .all(|task| !state.find_task(task).unwrap().member.runs().is_empty())
        })
        .await;
    f.stop().await.unwrap();

    let found = state.team(&team).unwrap();
    let first = found.round_of("1.1".parse().unwrap()).unwrap().id().clone();
    let second = found.round_of("2.1".parse().unwrap()).unwrap().id().clone();
    assert_eq!(
        found
            .rounds()
            .iter()
            .map(agent_core::state::Round::id)
            .collect::<Vec<_>>(),
        [&first, &second]
    );
    assert!(found.rounds().iter().all(agent_core::state::Round::is_open));
    assert_eq!(
        rounds_of(&state, &tasks[1], 0),
        std::slice::from_ref(&first),
        "a member: the round of its item"
    );
    assert_eq!(
        rounds_of(&state, &tasks[2], 0),
        std::slice::from_ref(&second),
        "a member: the round of its item"
    );
    assert_eq!(
        rounds_of(&state, &tasks[0], 0),
        [first, second],
        "the coordinator: every round that is open"
    );
}

#[tokio::test]
async fn a_list_without_items_is_one_round_that_its_solo_agent_works_for_and_that_ends_with_the_team() {
    let mut f = Fixture::new(&[
        normal("claude-1", "done"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
    ]);
    f.start().await;

    let (team, tasks) = f.start_team(&["claude-1"], PLAIN).await;
    f.status_is(&tasks[0], TaskStatus::Done).await;
    f.wait_for("the notification that the team is finished", || {
        f.notifications().iter().any(|text| text.contains("is finished"))
    })
    .await;
    let state = f
        .state_where("the round to be closed", |state| {
            ends_of(state) == [Some(agent_core::state::RoundEnd::Abandoned)]
        })
        .await;
    f.stop().await.unwrap();

    let found = state.team(&team).unwrap();
    assert_eq!(found.rounds().len(), 1);
    let round = &found.rounds()[0];
    assert_eq!(round.item(), None);
    assert_eq!(rounds_of(&state, &tasks[0], 0), [round.id().clone()]);
    assert_eq!(task_status(&state, &tasks[0]), TaskStatus::Done);
}

#[tokio::test]
async fn in_a_team_on_a_list_without_items_the_coordinator_works_for_the_round_and_a_worker_asked_by_a_member_does_not()
{
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "sleep"),
        worker("glm-1", "sleep,done:Result: one,done:Result: two"),
    ]);
    f.start().await;
    let (team, tasks) = f.start_team(&["inv-opus", "claude-1", "glm-1"], PLAIN).await;
    for task in &tasks {
        f.status_is(task, TaskStatus::Waiting).await;
    }
    let asks = |requester: &str, task: &TaskId| Delegation {
        step: None,
        team: team.clone(),
        requester: agent(requester),
        task: task.clone(),
        repo: "example".parse().unwrap(),
        branch: format!("agents/{requester}/{task}").parse().unwrap(),
        worktree: abs(&f.worktree(task)),
        dispatcher: Program::from_str("true").unwrap(),
        request: "Look.".to_owned(),
        context: "None.".to_owned(),
    };

    let by_member = f.bus().delegate(&asks("claude-1", &tasks[1])).await.unwrap();
    f.request_with(by_member, DelegationStatus::Done).await;
    let by_coordinator = f.bus().delegate(&asks("inv-opus", &tasks[0])).await.unwrap();
    f.request_with(by_coordinator, DelegationStatus::Done).await;
    let state = f
        .state_where("the worker to have run twice", |state| {
            state.find_task(&tasks[2]).unwrap().member.runs().len() >= 3
        })
        .await;
    f.stop().await.unwrap();

    let round = state.team(&team).unwrap().rounds()[0].id().clone();
    assert_eq!(
        rounds_of(&state, &tasks[0], 0),
        std::slice::from_ref(&round),
        "the coordinator"
    );
    assert_eq!(rounds_of(&state, &tasks[1], 0), [], "a member without an item");
    // The first run of the worker was its start; then it served the member's request and the coordinator's.
    assert_eq!(rounds_of(&state, &tasks[2], 1), [], "asked by a run without rounds");
    assert_eq!(rounds_of(&state, &tasks[2], 2), [round], "asked by a run with a round");
}

#[tokio::test]
async fn a_stop_that_leaves_the_team_nobody_to_work_abandons_its_open_rounds_and_a_stop_of_one_task_does_not() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "sleep"),
        normal("claude-2", "sleep"),
    ]);
    f.start().await;
    let (team, tasks) = f.start_team(&["inv-opus", "claude-1", "claude-2"], PARALLEL).await;
    for task in &tasks {
        f.status_is(task, TaskStatus::Waiting).await;
    }

    let stop = |target: Target| Command::Stop(agent_core::protocol::ControlRequest { target });
    f.connect()
        .await
        .request(Client::Cli, stop(Target::Task(tasks[1].clone())))
        .await
        .unwrap();
    let one_task = f
        .state_where("the task to be stopped", |state| {
            task_status(state, &tasks[1]) == TaskStatus::Stopped
        })
        .await;
    f.connect()
        .await
        .request(Client::Cli, stop(Target::Team(team.clone())))
        .await
        .unwrap();
    let whole = f
        .state_where("the rounds to be abandoned", |state| {
            ends_of(state) == [Some(agent_core::state::RoundEnd::Abandoned); 2]
        })
        .await;
    f.stop().await.unwrap();

    assert_eq!(ends_of(&one_task), [None, None], "one task stopped, the others wait");
    assert!(whole.teams()[0].rounds().iter().all(|round| !round.is_open()));
    assert!(whole.teams()[0].open_rounds().next().is_none());
}

#[tokio::test]
async fn two_teams_started_at_once_never_share_a_round() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "sleep"),
        normal("claude-2", "sleep"),
        normal("claude-3", "sleep"),
        normal("claude-4", "sleep"),
    ]);
    f.start().await;

    let (first, first_tasks) = f.start_team(&["inv-opus", "claude-1", "claude-2"], PARALLEL).await;
    let (second, second_tasks) = f.start_team(&["inv-codex", "claude-3", "claude-4"], PARALLEL).await;
    let state = f
        .state_where("every task to have run once", |state| {
            first_tasks
                .iter()
                .chain(&second_tasks)
                .all(|task| !state.find_task(task).unwrap().member.runs().is_empty())
        })
        .await;
    f.stop().await.unwrap();

    let ids = |team: &TeamId| -> Vec<agent_core::ids::RoundId> {
        state
            .team(team)
            .unwrap()
            .rounds()
            .iter()
            .map(|round| round.id().clone())
            .collect()
    };
    let (mine, theirs) = (ids(&first), ids(&second));
    assert_eq!((mine.len(), theirs.len()), (2, 2));
    assert!(mine.iter().all(|round| !theirs.contains(round)), "{mine:?} {theirs:?}");
    for (tasks, own) in [(&first_tasks, &mine), (&second_tasks, &theirs)] {
        for task in tasks {
            assert!(
                rounds_of(&state, task, 0).iter().all(|round| own.contains(round)),
                "{task}"
            );
        }
    }
}

#[tokio::test]
async fn a_daemon_stopped_in_the_middle_of_a_round_goes_on_with_the_same_round() {
    let mut f = Fixture::new(&[
        normal("claude-1", "done"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
    ]);
    f.start().await;
    let (team, tasks) = f.start_team(&["claude-1"], CHAIN).await;
    let before = f.status_is(&tasks[0], TaskStatus::Waiting).await;
    f.stop().await.unwrap();

    f.start().await;
    f.answered().await;
    f.answered().await;
    let after = f.state();
    f.stop().await.unwrap();

    let rounds = |state: &State| -> Vec<(agent_core::ids::RoundId, Option<agent_core::ids::ItemId>, bool)> {
        state
            .team(&team)
            .unwrap()
            .rounds()
            .iter()
            .map(|round| (round.id().clone(), round.item(), round.is_open()))
            .collect()
    };
    assert_eq!(rounds(&before).len(), 1, "the second item waits for the first");
    assert_eq!(rounds(&after), rounds(&before));
    assert_eq!(rounds_of(&after, &tasks[0], 0), [rounds(&before)[0].0.clone()]);
}

#[tokio::test]
async fn a_round_is_found_by_its_id_in_status_and_show_an_unknown_one_is_not_found_and_a_round_is_not_controlled() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "sleep"),
    ]);
    f.start().await;
    let (team, tasks) = f.start_team(&["inv-opus", "claude-1"], CHAIN).await;
    let state = f
        .state_where("the member to have run", |state| {
            !state.find_task(&tasks[1]).unwrap().member.runs().is_empty()
        })
        .await;
    let round = state.team(&team).unwrap().rounds()[0].id().clone();
    let unknown: agent_core::ids::RoundId = "round-20201111-153001-q1w2".parse().unwrap();
    let ask = |command: Command| async { f.connect().await.request(Client::Cli, command).await };

    let status = ask(Command::Status(StatusRequest {
        target: Some(Target::Round(round.clone())),
    }))
    .await
    .unwrap();
    let shown = ask(Command::Show(agent_core::protocol::ShowRequest {
        target: Target::Round(round.clone()),
    }))
    .await
    .unwrap();
    let missing = ask(Command::Show(agent_core::protocol::ShowRequest {
        target: Target::Round(unknown.clone()),
    }))
    .await;
    let missing_status = ask(Command::Status(StatusRequest {
        target: Some(Target::Round(unknown.clone())),
    }))
    .await;
    let stopped = ask(Command::Stop(agent_core::protocol::ControlRequest {
        target: Target::Round(round.clone()),
    }))
    .await;
    f.stop().await.unwrap();

    let Reply::Teams { teams } = status else {
        panic!("not teams: {status:?}")
    };
    assert_eq!(teams.len(), 1);
    assert_eq!(teams[0].id, team);
    assert_eq!(teams[0].rounds.len(), 1);
    let Reply::Round { round: detail } = shown else {
        panic!("not a round: {shown:?}")
    };
    assert_eq!((detail.team.clone(), detail.round.id().clone()), (team, round));
    assert_eq!(
        detail
            .item
            .as_ref()
            .map(|item| (item.id.to_string(), item.title.as_str())),
        Some(("1.1".to_owned(), "One"))
    );
    // The member ran for the round; the coordinator did too, but only a task that has a run naming it is listed.
    let listed: Vec<&TaskId> = detail.tasks.iter().map(|task| &task.task).collect();
    assert!(listed.contains(&&tasks[1]), "{listed:?}");
    let member = detail.tasks.iter().find(|task| task.task == tasks[1]).unwrap();
    assert_eq!(member.worktree.as_path(), f.worktree(&tasks[1]));
    assert_eq!(member.branch.as_str(), format!("agents/claude-1/{}-1.1", tasks[1]));
    assert_eq!(refused(missing), FailureKind::NotFound);
    assert_eq!(refused(missing_status), FailureKind::NotFound);
    assert_eq!(refused(stopped), FailureKind::Invalid);
}

// Rule: the daemon's `Show` of a round tells the status of each of its tasks when the reply was made.
#[tokio::test]
async fn the_show_of_a_round_of_a_running_task_gives_its_status_in_statuses() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "slowdone"),
    ]);
    f.start().await;
    let (team, tasks) = f.start_team(&["inv-opus", "claude-1"], CHAIN).await;
    let state = f.status_is(&tasks[1], TaskStatus::Running).await;
    let round = state.team(&team).unwrap().rounds()[0].id().clone();

    let shown = f
        .connect()
        .await
        .request(
            Client::Cli,
            Command::Show(agent_core::protocol::ShowRequest {
                target: Target::Round(round),
            }),
        )
        .await
        .unwrap();
    f.stop().await.unwrap();

    let Reply::Round { round: detail } = shown else {
        panic!("not a round: {shown:?}");
    };
    assert_eq!(
        detail.statuses.get(&tasks[1]),
        Some(&TaskStatus::Running),
        "{:?}",
        detail.statuses
    );
}

/// A bare origin whose main branch initially equals the local base.
fn base_origin(f: &Fixture) -> PathBuf {
    let origin = f
        .repo
        .parent()
        .expect("fixture repository has a parent")
        .join("origin.git");
    git(
        f.repo.parent().expect("fixture repository has a parent"),
        &["init", "--bare", "-q", "-b", "main", origin.to_str().unwrap()],
    );
    git(&f.repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(&f.repo, &["push", "-q", "origin", "main"]);
    origin
}

/// Adds one local commit and returns its full ID.
fn base_commit(repo: &Path, subject: &str) -> String {
    git(repo, &["commit", "--allow-empty", "-q", "-m", subject]);
    git(repo, &["rev-parse", "HEAD"])
}

#[tokio::test]
async fn unpushed_base_is_refused_with_remedies_and_leaves_no_resources() {
    for diverged in [false, true] {
        let mut f = Fixture::new(&all_agents());
        let origin = base_origin(&f);
        let first = base_commit(&f.repo, "Żółć unpublished");
        base_commit(&f.repo, "Second unpublished");
        // A remote-only commit makes this a diverged base as well as an ahead base.
        if diverged {
            let elsewhere = f
                .repo
                .parent()
                .expect("fixture repository has a parent")
                .join("elsewhere");
            git(
                f.repo.parent().expect("fixture repository has a parent"),
                &["clone", "-q", origin.to_str().unwrap(), elsewhere.to_str().unwrap()],
            );
            base_commit(&elsewhere, "Remote-only");
            git(&elsewhere, &["push", "-q", "origin", "main"]);
        }
        f.start().await;
        let result = f.run(&["claude-1"], PLAIN, None).await;
        f.stop().await.unwrap();
        assert!(matches!(&result, Err(ClientError::Refused(_))), "{result:?}");
        let Err(ClientError::Refused(failure)) = result else {
            panic!("expected a refusal, got {result:?}")
        };
        assert_eq!(failure.kind, FailureKind::Refused);
        for expected in [
            "2",
            first.get(..7).expect("commit ID contains seven ASCII characters"),
            "Żółć unpublished",
            "push",
            "git reset --hard origin/main",
        ] {
            assert!(
                failure.message.contains(expected),
                "{} lacks {expected}",
                failure.message
            );
        }
        assert_nothing_started(&f);
        assert_eq!(std::fs::read_dir(f.home.tasks_dir()).unwrap().count(), 0);
        assert_eq!(
            git(&f.repo, &["worktree", "list", "--porcelain"])
                .matches("worktree ")
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn allowed_unpushed_base_is_reported_and_survives_daemon_restart() {
    let mut f = Fixture::new(&all_agents());
    base_origin(&f);
    let first = base_commit(&f.repo, "Unpublished base");
    f.start().await;
    let mut request = f.request(&["claude-1"], PLAIN, None);
    request.allow_unpushed_base = true;
    let Reply::Started { team, tasks, .. } = f.run_request(request).await.unwrap() else {
        panic!("expected started")
    };
    f.stop().await.unwrap();
    let before = f.state();
    let value = serde_json::to_value(before.team(&team).unwrap()).unwrap();
    assert_eq!(
        value["unpushed_base"],
        serde_json::json!({"branch":"main","count":1,"first":first,"subject":"Unpublished base"})
    );
    let text = crate::commands::run::render_started(&f.home, before.team(&team).unwrap());
    for expected in [
        "1",
        first.get(..7).expect("commit ID contains seven ASCII characters"),
        "Unpublished base",
        "origin",
    ] {
        assert!(text.contains(expected), "{text}");
    }
    assert_eq!(git(&f.worktree(&tasks[0]), &["rev-parse", "HEAD"]), first);
    f.start().await;
    f.answered().await;
    f.stop().await.unwrap();
    let after = f.state();
    assert_eq!(
        serde_json::to_value(after.team(&team).unwrap()).unwrap()["unpushed_base"],
        value["unpushed_base"]
    );
}

#[tokio::test]
async fn base_fetch_preserves_the_local_start_when_equal_behind_or_without_origin() {
    for remote in ["none", "equal", "behind"] {
        let mut f = Fixture::new(&all_agents());
        if remote != "none" {
            let origin = base_origin(&f);
            if remote == "behind" {
                let elsewhere = f
                    .repo
                    .parent()
                    .expect("fixture repository has a parent")
                    .join("elsewhere");
                git(
                    f.repo.parent().expect("fixture repository has a parent"),
                    &["clone", "-q", origin.to_str().unwrap(), elsewhere.to_str().unwrap()],
                );
                base_commit(&elsewhere, "Only remote");
                git(&elsewhere, &["push", "-q", "origin", "main"]);
            }
        }
        let initial = git(&f.repo, &["rev-parse", "main"]);
        f.start().await;
        let (team, tasks) = f.start_team(&["claude-1"], PLAIN).await;
        f.stop().await.unwrap();
        assert_eq!(git(&f.worktree(&tasks[0]), &["rev-parse", "HEAD"]), initial);
        assert_eq!(
            serde_json::to_value(f.state().team(&team).unwrap())
                .unwrap()
                .get("unpushed_base"),
            None
        );
    }
}

#[tokio::test]
async fn base_fetch_failure_is_refused_even_when_unpushed_commits_are_allowed() {
    let mut f = Fixture::new(&all_agents());
    base_origin(&f);
    let missing = f
        .repo
        .parent()
        .expect("fixture repository has a parent")
        .join("missing.git");
    git(&f.repo, &["remote", "set-url", "origin", missing.to_str().unwrap()]);
    f.start().await;
    let mut request = f.request(&["claude-1"], PLAIN, None);
    request.allow_unpushed_base = true;
    let result = f.run_request(request).await;
    f.stop().await.unwrap();
    assert!(matches!(&result, Err(ClientError::Refused(_))), "{result:?}");
    let Err(ClientError::Refused(failure)) = result else {
        panic!("expected refusal: {result:?}")
    };
    assert_eq!(failure.kind, FailureKind::Refused);
    assert!(failure.message.contains("fetch"), "{}", failure.message);
    assert!(
        failure.message.contains("does not appear to be a git repository"),
        "{}",
        failure.message
    );
    assert_nothing_started(&f);
    assert_eq!(std::fs::read_dir(f.home.tasks_dir()).unwrap().count(), 0);
}

#[tokio::test]
async fn a_team_that_takes_an_agent_of_another_open_team_names_it_and_its_task_there() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "sleep"),
        normal("claude-2", "sleep"),
    ]);
    f.start().await;
    let (first, _) = f.start_team(&["claude-1", "inv-opus"], PARALLEL).await;
    let claude_task = f
        .state()
        .team(&first)
        .unwrap()
        .crew()
        .roster()
        .into_iter()
        .find(|(_, member)| member.agent().name() == "claude-1")
        .map(|(_, member)| member.task().clone())
        .unwrap();

    let reply = f
        .run(&["claude-1", "claude-2"], PARALLEL, Some("claude-2"))
        .await
        .unwrap();

    let Reply::Started { shared, .. } = reply else {
        panic!("{reply:?}")
    };
    assert_eq!(
        shared,
        vec![SharedAgent {
            agent: "claude-1".parse().unwrap(),
            team: first,
            task: claude_task,
        }]
    );
    f.stop().await.unwrap();
}

/// The line of the bus's message log that holds `text`.
fn line_with(messages: &str, text: &str) -> String {
    messages
        .lines()
        .find(|line| line.contains(text))
        .unwrap_or_default()
        .to_owned()
}

#[tokio::test]
async fn a_word_to_a_task_of_an_agent_in_two_open_teams_is_for_the_session_of_that_task() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "sleep"),
        normal("claude-2", "sleep"),
    ]);
    f.start().await;
    f.start_team(&["claude-1", "inv-opus"], PARALLEL).await;
    let (second, tasks) = f.start_team(&["claude-2", "claude-1"], PARALLEL).await;
    let claude_task = tasks
        .iter()
        .find(|task| f.state().find_task(task).unwrap().member.agent().name() == "claude-1")
        .unwrap()
        .clone();

    let reply = f
        .connect()
        .await
        .request(
            Client::Cli,
            Command::Say(agent_core::protocol::SayRequest {
                target: Target::Task(claude_task),
                text: "Only for the second team.".to_owned().try_into().unwrap(),
            }),
        )
        .await;

    let line = line_with(&f.messages(), "Only for the second team.");
    f.stop().await.unwrap();
    assert!(line.contains(&format!(r#""team":"{second}""#)), "{reply:?}: {line}");
}

#[tokio::test]
async fn a_notice_to_a_coordinator_in_two_open_teams_is_for_its_session_in_the_team_it_is_about() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "slowdone"),
        normal("claude-2", "sleep"),
    ]);
    f.start().await;
    f.start_team(&["inv-opus", "claude-2"], PARALLEL).await;
    let (second, _) = f.start_team(&["inv-opus", "claude-1"], PARALLEL).await;

    f.wait_for("the notice that claude-1 is done", || {
        f.messages().contains("claude-1 reported DONE on item 1.1")
    })
    .await;

    let line = line_with(&f.messages(), "claude-1 reported DONE on item 1.1");
    f.stop().await.unwrap();
    assert!(line.contains(&format!(r#""team":"{second}""#)), "{line}");
}

#[tokio::test]
async fn a_word_to_a_solo_task_of_an_agent_in_an_open_team_is_for_the_solo_session_alone() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "sleep"),
    ]);
    f.start().await;
    f.start_team(&["claude-1", "inv-opus"], PARALLEL).await;
    let (_, tasks) = f.start_team(&["claude-1"], PLAIN).await;
    let solo = tasks.first().unwrap().clone();

    let reply = f
        .connect()
        .await
        .request(
            Client::Cli,
            Command::Say(agent_core::protocol::SayRequest {
                target: Target::Task(solo.clone()),
                text: "Only for the solo task.".to_owned().try_into().unwrap(),
            }),
        )
        .await;

    let line = line_with(&f.messages(), "Only for the solo task.");
    f.stop().await.unwrap();
    assert!(
        line.contains(&format!(r#""task":"{solo}""#)) && !line.contains(r#""team":"#),
        "{reply:?}: {line}"
    );
}

// ---- the plan is kept out of git --------------------------------------------------------------------------------

#[tokio::test]
async fn the_worktrees_of_a_new_team_keep_the_plan_out_of_git() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "sleep"),
    ]);
    f.start().await;

    let (_, tasks) = f.start_team(&["inv-opus", "claude-1"], PARALLEL).await;
    f.stop().await.unwrap();

    for task in &tasks {
        let worktree = f.worktree(task);
        std::fs::create_dir_all(worktree.join(".agent")).unwrap();
        std::fs::write(worktree.join(".agent/plan.md"), "Plan — zażółć.\n").unwrap();
        let ignored = Process::new("git")
            .args(["check-ignore", "--quiet", ".agent/plan.md"])
            .current_dir(&worktree)
            .status()
            .unwrap();
        assert_eq!(ignored.code(), Some(0), "{task}: git does not ignore the plan");
        let listed = git(&worktree, &["status", "--porcelain", "--", ".agent"]);
        assert_eq!(listed, "", "{task}");
    }
}

#[tokio::test]
async fn a_plan_committed_by_mistake_leaves_the_branch_keeps_its_file_and_the_task_ends_done() {
    let mut f = Fixture::new(&[
        normal("claude-1", "script:commit-plan"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
    ]);
    let scripts = f.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(
        scripts.join("commit-plan.sh"),
        "mkdir -p .agent\nprintf 'Plan — zażółć.\\n' > .agent/plan.md\ngit add -f .agent/plan.md\n\
         git commit -q -m 'Commit the plan by mistake'\n",
    )
    .unwrap();
    f.start().await;

    let (_, tasks) = f.start_team(&["claude-1"], PLAIN).await;
    f.status_is(&tasks[0], TaskStatus::Done).await;
    f.stop().await.unwrap();

    let worktree = f.worktree(&tasks[0]);
    assert_eq!(git(&worktree, &["ls-tree", "--name-only", "HEAD", "--", ".agent"]), "");
    assert_eq!(git(&worktree, &["ls-files", "--", ".agent"]), "");
    assert_eq!(
        git(&worktree, &["log", "-2", "--format=%s"]),
        "Keep the plan out of the delivery\nCommit the plan by mistake"
    );
    assert_eq!(
        std::fs::read_to_string(worktree.join(".agent/plan.md")).unwrap(),
        "Plan — zażółć.\n"
    );
}

// ---- the plan in a team, held to it ------------------------------------------------------------------------------

/// Holds the runs of `f`'s home to their plan `bounces` times, and writes the scripts of the stand-in CLI that write
/// the plans `plans` (a name and a text each) into the worktree they run in.
fn held_to_plans(f: &Fixture, bounces: u32, plans: &[(&str, &str)]) {
    let config = std::fs::read_to_string(f.home.config_file()).unwrap();
    std::fs::write(
        f.home.config_file(),
        config.replace("[plan]\nbounces = 0\n", &format!("[plan]\nbounces = {bounces}\n")),
    )
    .unwrap();
    let scripts = f.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    for (name, plan) in plans {
        std::fs::write(
            scripts.join(format!("{name}.sh")),
            format!("mkdir -p .agent\ncat > .agent/plan.md <<'PLAN'\n{plan}PLAN\n"),
        )
        .unwrap();
    }
}

#[tokio::test]
async fn a_coordinators_done_while_its_members_hold_items_is_not_sent_back_for_its_open_steps() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "script:open"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "sleep"),
        normal("claude-2", "sleep"),
    ]);
    held_to_plans(
        &f,
        3,
        &[(
            "open",
            "Lead it — zażółć.\n\n1. Integrate\n[ ] 1.1 Merge one\n[ ] 1.2 Merge two\n",
        )],
    );
    f.start().await;

    let (_, tasks) = f.start_team(&["inv-opus", "claude-1", "claude-2"], PARALLEL).await;
    let state = f
        .state_where("the coordinator to wait after its first DONE", |state| {
            let coordinator = state.find_task(&tasks[0]).unwrap().member;
            coordinator.status() == TaskStatus::Waiting && coordinator.runs().len() == 1
        })
        .await;
    f.stop().await.unwrap();

    let keeping = state.find_task(&tasks[0]).unwrap().member.plan().unwrap().clone();
    assert_eq!((keeping.sent_back(), keeping.pending()), (0, None));
    assert_eq!(f.runs(&tasks[0]), 1);
}

#[tokio::test]
async fn a_member_in_a_team_is_sent_back_for_its_plan_and_its_coordinator_is_told_once_it_settles() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "script:open,script:settled"),
        normal("claude-2", "sleep"),
    ]);
    held_to_plans(
        &f,
        3,
        &[
            (
                "open",
                "Do one.\n\n1. Work\n[x] 1.1 Write it\n    For: R1\n[ ] 1.2 Check it\n    For: R1\n",
            ),
            (
                "settled",
                "Do one.\n\n1. Work\n[x] 1.1 Write it\n    For: R1\n[x] 1.2 Check it\n    For: R1\n",
            ),
        ],
    );
    f.start().await;

    let (_, tasks) = f.start_team(&["inv-opus", "claude-1", "claude-2"], PARALLEL).await;
    let second = f.prompt(&tasks[1], 2).await;
    f.state_where("the member to wait after its second DONE", |state| {
        let member = state.find_task(&tasks[1]).unwrap().member;
        member.status() == TaskStatus::Waiting && member.runs().len() == 2
    })
    .await;
    f.prompt(&tasks[0], 2).await;
    f.stop().await.unwrap();

    assert!(
        second.contains("are still to do or in hand: 1.2. Finish each"),
        "{second}"
    );
    let messages = f.messages();
    let finished = messages
        .lines()
        .filter(|line| line.contains("\"notice\":\"member_finished\""))
        .count();
    assert_eq!(finished, 1, "{messages}");
}

#[tokio::test]
async fn a_second_done_at_the_same_tip_posts_no_new_notice() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "done,done"),
        normal("claude-2", "sleep"),
    ]);
    f.start().await;

    let (team, tasks) = f.start_team(&["inv-opus", "claude-1", "claude-2"], PARALLEL).await;
    f.state_where("the first DONE to finish and wake the coordinator", |state| {
        let coordinator = state.find_task(&tasks[0]).unwrap().member;
        let member = state.find_task(&tasks[1]).unwrap().member;
        member.status() == TaskStatus::Waiting
            && member.runs().len() == 1
            && coordinator.status() == TaskStatus::Waiting
            && coordinator.runs().len() == 2
    })
    .await;
    f.bus()
        .send(
            &agent("inv-opus"),
            &Recipient::Agent(agent("claude-1")),
            &Outgoing::Chat {
                text: "Please check once more.".to_owned(),
            },
        )
        .await
        .unwrap();
    f.state_where("the member to wait after its second DONE", |state| {
        let member = state.find_task(&tasks[1]).unwrap().member;
        member.status() == TaskStatus::Waiting && member.runs().len() == 2
    })
    .await;
    f.answered().await;
    f.stop().await.unwrap();

    let messages = f.messages();
    let finished = messages
        .lines()
        .filter(|line| line.contains("\"notice\":\"member_finished\""))
        .count();
    assert_eq!(finished, 1, "{messages}");
    assert_eq!(f.runs(&tasks[0]), 2);

    let head = git(&f.worktree(&tasks[1]), &["rev-parse", "HEAD"]);
    let logs = Reader::open(&f.home.history_file()).unwrap().daemon_logs().unwrap();
    let repeats: Vec<_> = logs
        .iter()
        .filter(|row| row.event() == LogEvent::MemberFinishedRepeat)
        .collect();
    assert_eq!(repeats.len(), 1, "{repeats:?}");
    assert_eq!(repeats[0].team(), Some(&team));
    assert_eq!(repeats[0].task(), Some(&tasks[1]));
    let fields = repeats[0].fields();
    assert_eq!(fields.get("item").and_then(|value| value.as_str()), Some("1.1"));
    assert_eq!(fields.get("head").and_then(|value| value.as_str()), Some(head.as_str()));
}

#[tokio::test]
async fn a_done_after_new_commits_posts_a_new_notice() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "done,commit"),
        normal("claude-2", "sleep"),
    ]);
    f.start().await;

    let (_, tasks) = f.start_team(&["inv-opus", "claude-1", "claude-2"], PARALLEL).await;
    f.state_where("the first DONE to finish and wake the coordinator", |state| {
        let coordinator = state.find_task(&tasks[0]).unwrap().member;
        let member = state.find_task(&tasks[1]).unwrap().member;
        member.status() == TaskStatus::Waiting
            && member.runs().len() == 1
            && coordinator.status() == TaskStatus::Waiting
            && coordinator.runs().len() == 2
    })
    .await;
    f.bus()
        .send(
            &agent("inv-opus"),
            &Recipient::Agent(agent("claude-1")),
            &Outgoing::Chat {
                text: "Please add another commit.".to_owned(),
            },
        )
        .await
        .unwrap();
    f.state_where("the second DONE after a new commit to wake the coordinator", |state| {
        let coordinator = state.find_task(&tasks[0]).unwrap().member;
        let member = state.find_task(&tasks[1]).unwrap().member;
        member.status() == TaskStatus::Waiting
            && member.runs().len() == 2
            && coordinator.status() == TaskStatus::Waiting
            && coordinator.runs().len() == 3
    })
    .await;
    f.stop().await.unwrap();

    let messages = f.messages();
    let finished = messages
        .lines()
        .filter(|line| line.contains("\"notice\":\"member_finished\""))
        .count();
    assert_eq!(finished, 2, "{messages}");

    let logs = Reader::open(&f.home.history_file()).unwrap().daemon_logs().unwrap();
    let repeats: Vec<_> = logs
        .iter()
        .filter(|row| row.event() == LogEvent::MemberFinishedRepeat)
        .collect();
    assert!(repeats.is_empty(), "{repeats:?}");
}

#[tokio::test]
async fn a_plan_answer_settled_done_suppresses_a_repeat_done_at_the_same_tip() {
    use std::num::NonZeroU32;

    use agent_core::protocol::{AnswerInput, AnswerList, AnswerRequest};
    use agent_core::questions::Verdict;

    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "script:bad,script:bad,done"),
        normal("claude-2", "sleep"),
    ]);
    held_to_plans(&f, 1, &[("bad", "1. Work\nnot a step — zażółć\n")]);
    f.start().await;

    let (team, tasks) = f.start_team(&["inv-opus", "claude-1", "claude-2"], PARALLEL).await;
    f.state_where("the member to ask a plan question after one bounce", |state| {
        let member = state.find_task(&tasks[1]).unwrap().member;
        member.status() == TaskStatus::Questions && member.runs().len() == 2
    })
    .await;

    let one = NonZeroU32::new(1).unwrap();
    let request = AnswerRequest {
        task: tasks[1].clone(),
        number: one,
        answers: AnswerList::try_from(vec![AnswerInput {
            question: one,
            verdict: Verdict::from_text("a").unwrap().unwrap(),
        }])
        .unwrap(),
    };
    let reply = Connection::connect(&f.home.socket_file())
        .await
        .unwrap()
        .request(Client::Cli, Command::Answer(request))
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");

    f.state_where("the settled DONE to wake the coordinator once", |state| {
        let coordinator = state.find_task(&tasks[0]).unwrap().member;
        let member = state.find_task(&tasks[1]).unwrap().member;
        member.status() == TaskStatus::Waiting
            && member.runs().len() == 2
            && coordinator.status() == TaskStatus::Waiting
            && coordinator.runs().len() == 2
    })
    .await;

    f.bus()
        .send(
            &agent("inv-opus"),
            &Recipient::Agent(agent("claude-1")),
            &Outgoing::Chat {
                text: "Please check once more.".to_owned(),
            },
        )
        .await
        .unwrap();
    f.state_where("the member to wait after its repeat DONE at the same tip", |state| {
        let member = state.find_task(&tasks[1]).unwrap().member;
        member.status() == TaskStatus::Waiting && member.runs().len() == 3
    })
    .await;
    f.answered().await;
    f.stop().await.unwrap();

    let messages = f.messages();
    let finished = messages
        .lines()
        .filter(|line| line.contains("\"notice\":\"member_finished\""))
        .count();
    assert_eq!(finished, 1, "{messages}");
    assert_eq!(f.runs(&tasks[0]), 2);

    let head = git(&f.worktree(&tasks[1]), &["rev-parse", "HEAD"]);
    let logs = Reader::open(&f.home.history_file()).unwrap().daemon_logs().unwrap();
    let repeats: Vec<_> = logs
        .iter()
        .filter(|row| row.event() == LogEvent::MemberFinishedRepeat)
        .collect();
    assert_eq!(repeats.len(), 1, "{repeats:?}");
    assert_eq!(repeats[0].team(), Some(&team));
    assert_eq!(repeats[0].task(), Some(&tasks[1]));
    let fields = repeats[0].fields();
    assert_eq!(fields.get("item").and_then(|value| value.as_str()), Some("1.1"));
    assert_eq!(fields.get("head").and_then(|value| value.as_str()), Some(head.as_str()));
}

#[tokio::test]
async fn an_unreadable_worktree_head_still_posts_member_finished() {
    use std::num::NonZeroU32;

    use agent_core::log::LogLevel;
    use agent_core::protocol::{AnswerInput, AnswerList, AnswerRequest};
    use agent_core::questions::Verdict;

    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "script:bad,script:bad,done"),
        normal("claude-2", "sleep"),
    ]);
    held_to_plans(&f, 1, &[("bad", "1. Work\nnot a step — zażółć\n")]);
    f.start().await;

    let (team, tasks) = f.start_team(&["inv-opus", "claude-1", "claude-2"], PARALLEL).await;
    f.state_where("the member to ask a plan question after one bounce", |state| {
        let member = state.find_task(&tasks[1]).unwrap().member;
        member.status() == TaskStatus::Questions && member.runs().len() == 2
    })
    .await;

    // Make the worktree's HEAD unreadable before the plan answer settles DONE.
    let dot_git = std::fs::read_to_string(f.worktree(&tasks[1]).join(".git")).unwrap();
    let gitdir = PathBuf::from(dot_git.trim().strip_prefix("gitdir: ").unwrap());
    let head_file = gitdir.join("HEAD");
    let original_head = std::fs::read_to_string(&head_file).unwrap();
    std::fs::write(&head_file, "ref: refs/heads/unborn-branch\n").unwrap();

    let one = NonZeroU32::new(1).unwrap();
    let request = AnswerRequest {
        task: tasks[1].clone(),
        number: one,
        answers: AnswerList::try_from(vec![AnswerInput {
            question: one,
            verdict: Verdict::from_text("a").unwrap().unwrap(),
        }])
        .unwrap(),
    };
    let reply = Connection::connect(&f.home.socket_file())
        .await
        .unwrap()
        .request(Client::Cli, Command::Answer(request))
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");

    f.state_where("the DONE with unreadable HEAD to still wake the coordinator", |state| {
        let coordinator = state.find_task(&tasks[0]).unwrap().member;
        let member = state.find_task(&tasks[1]).unwrap().member;
        member.status() == TaskStatus::Waiting
            && member.runs().len() == 2
            && coordinator.status() == TaskStatus::Waiting
            && coordinator.runs().len() == 2
    })
    .await;

    // Restore HEAD before stopping so the worktree is clean and verify the notice and warning.
    std::fs::write(&head_file, original_head).unwrap();
    f.stop().await.unwrap();

    let messages = f.messages();
    let finished = messages
        .lines()
        .filter(|line| line.contains("\"notice\":\"member_finished\""))
        .count();
    assert_eq!(finished, 1, "{messages}");

    let logs = Reader::open(&f.home.history_file()).unwrap().daemon_logs().unwrap();
    let warnings: Vec<_> = logs
        .iter()
        .filter(|row| {
            row.event() == LogEvent::GitCallFailed
                && row.level() == LogLevel::Warn
                && row.team() == Some(&team)
                && row.task() == Some(&tasks[1])
        })
        .collect();
    assert!(!warnings.is_empty(), "{logs:?}");
    let repeats: Vec<_> = logs
        .iter()
        .filter(|row| row.event() == LogEvent::MemberFinishedRepeat)
        .collect();
    assert!(repeats.is_empty(), "{repeats:?}");
}

#[tokio::test]
async fn a_plan_the_base_branch_tracks_is_left_on_the_branch() {
    let mut f = Fixture::new(&[
        normal("claude-1", "script:edit-plan"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
    ]);
    std::fs::create_dir_all(f.repo.join(".agent")).unwrap();
    std::fs::write(f.repo.join(".agent/plan.md"), "The repository's own plan — zażółć.\n").unwrap();
    git(&f.repo, &["add", "-f", ".agent/plan.md"]);
    git(&f.repo, &["commit", "-q", "-m", "Track a plan of the repository"]);
    let scripts = f.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(
        scripts.join("edit-plan.sh"),
        "printf 'Edited by the agent.\\n' >> .agent/plan.md\ngit commit -q -am 'Edit the tracked plan'\n",
    )
    .unwrap();
    f.start().await;

    let (_, tasks) = f.start_team(&["claude-1"], PLAIN).await;
    f.status_is(&tasks[0], TaskStatus::Done).await;
    f.stop().await.unwrap();

    let worktree = f.worktree(&tasks[0]);
    assert_eq!(
        git(&worktree, &["ls-tree", "--name-only", "HEAD", "--", ".agent/plan.md"]),
        ".agent/plan.md"
    );
    assert_eq!(git(&worktree, &["log", "-1", "--format=%s"]), "Edit the tracked plan");
}

/// An actual configuration switch exercises the `OpenCode` adapter after a Claude session.
#[tokio::test]
async fn a_coordinator_switched_to_opencode_retries_its_first_failed_run_without_tools() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "sleep"),
    ]);
    f.start().await;
    let (_, tasks) = f.start_team(&["inv-opus", "claude-1"], PARALLEL).await;
    f.status_is(&tasks[0], TaskStatus::Waiting).await;
    f.status_is(&tasks[1], TaskStatus::Waiting).await;
    f.stop().await.unwrap();
    let before = std::fs::read_to_string(f.home.config_file()).unwrap();
    let changed = before
        .replace(
            "[investigators.inv-opus]\ncli = \"claude\"",
            "[investigators.inv-opus]\ncli = \"opencode\"",
        )
        .replacen(r#""sleep""#, r#""opencode-startup""#, 1)
        .replace(
            "[binaries]\n",
            &format!(
                "[binaries]\nopencode = \"{}\"\n",
                fixture_script("team-cli.sh").display()
            ),
        );
    assert_ne!(changed, before);
    std::fs::write(f.home.config_file(), changed).unwrap();
    f.start().await;
    f.bus()
        .send(
            &agent("claude-1"),
            &Recipient::Agent(agent("inv-opus")),
            &Outgoing::Chat {
                text: "Continue after the CLI change.".into(),
            },
        )
        .await
        .unwrap();
    let state = f
        .state_where("changed CLI to settle", |state| {
            let member = state.find_task(&tasks[0]).unwrap().member;
            member.runs().len() >= 2 && member.status() == TaskStatus::Waiting
        })
        .await;
    f.stop().await.unwrap();
    let member = state.find_task(&tasks[0]).unwrap().member;
    assert_eq!(member.runs().len(), 3, "exactly one fresh-session retry");
    assert_ne!(member.runs()[0].session(), member.runs()[1].session());
    assert_ne!(member.runs()[1].session(), member.runs()[2].session());
    assert!(f.prompt(&tasks[0], 3).await.contains("agentbus"));
    let args = std::fs::read_to_string(f.worktree(&tasks[0]).join(".fake-args-3")).unwrap();
    assert!(!args.contains("--session"), "the retry starts fresh: {args}");
    assert_eq!(f.notifications(), Vec::<String>::new());
}

#[tokio::test]
async fn no_tool_retry_and_final_failure_have_named_logs_with_the_agent_configuration() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "fail,fail"),
    ]);
    let config = std::fs::read_to_string(f.home.config_file()).unwrap();
    let config = config.replace("[agents.claude-1]", "[agents.claude-1]\nmodel = \"example-model\"");
    std::fs::write(f.home.config_file(), config).unwrap();
    f.start().await;
    let (_, tasks) = f.start_team(&["inv-opus", "claude-1"], PARALLEL).await;
    f.status_is(&tasks[1], TaskStatus::Failed).await;
    f.stop().await.unwrap();

    let logs = Reader::open(&f.home.history_file()).unwrap().daemon_logs().unwrap();
    let selected: Vec<_> = logs
        .iter()
        .filter(|row| matches!(row.event().as_str(), "run_no_tool_retry" | "run_no_tool_failed"))
        .collect();
    assert_eq!(selected.len(), 2, "one retry and one final failure: {selected:?}");
    for (row, (event, level)) in selected.iter().zip([
        ("run_no_tool_retry", agent_core::log::LogLevel::Info),
        ("run_no_tool_failed", agent_core::log::LogLevel::Warn),
    ]) {
        assert_eq!(row.event().as_str(), event);
        assert_eq!(row.level(), level);
        assert_eq!(row.task(), Some(&tasks[1]));
        for (field, expected) in [("agent", "claude-1"), ("cli", "claude"), ("model", "example-model")] {
            assert_eq!(
                row.fields().get(field).and_then(serde_json::Value::as_str),
                Some(expected),
                "{row:?}"
            );
        }
    }
}

/// The configuration as written, with a `context` key at the end of every named table.
fn with_context(text: &str, keys: &[(&str, &str, u64)]) -> String {
    keys.iter().fold(text.to_owned(), |text, (table, name, tokens)| {
        text.replacen(
            &format!("[{table}.{name}]\n"),
            &format!("[{table}.{name}]\ncontext = {tokens}\n"),
            1,
        )
    })
}

/// The directory of the first run of `task`, waited for: the team starts the run of a member at once.
async fn first_run(f: &Fixture, task: &TaskId) -> PathBuf {
    let deadline = Instant::now() + PATIENCE;
    loop {
        // Yielding, never blocking: the daemon of the test runs on this thread too.
        tokio::task::yield_now().await;
        let runs = f.home.runs_dir(task);
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(&runs)
            .map(|runs| runs.map(|run| run.unwrap().path()).collect())
            .unwrap_or_default();
        dirs.sort();
        if let Some(first) = dirs.first() {
            return first.clone();
        }
        assert!(Instant::now() < deadline, "no run of {task} started");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Waits until `path` is a socket file bound by the daemon; panics when it is not bound in time.
async fn wait_for_socket(path: PathBuf) {
    use std::os::unix::fs::FileTypeExt as _;
    let deadline = Instant::now() + PATIENCE;
    loop {
        // Yielding, never blocking: the daemon of the test runs on this thread too.
        tokio::task::yield_now().await;
        let bound = std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_socket());
        if bound {
            return;
        }
        assert!(Instant::now() < deadline, "no bus socket bound at {}", path.display());
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The text of `path`, waited for: a run writes its files once it has started.
async fn wait_for_file(path: PathBuf) -> String {
    let deadline = Instant::now() + PATIENCE;
    loop {
        match std::fs::read_to_string(&path) {
            Ok(text) => return text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && Instant::now() < deadline => {
                // Yielding, never blocking: the daemon of the test runs on this thread too.
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(error) => panic!("cannot read {path:?}: {error}"),
        }
    }
}

/// The window the opencode configuration file `written` gives the model `provider/name`, if it gives one.
async fn window_at(written: PathBuf, provider: &str, name: &str) -> Option<serde_json::Value> {
    let config: serde_json::Value = serde_json::from_str(&wait_for_file(written).await).unwrap();
    config["provider"][provider]["models"].get(name)?.get("limit").cloned()
}

#[tokio::test]
async fn each_opencode_agent_is_told_its_own_window_and_a_claude_agent_is_told_none() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("glm-1", "sleep"),
        normal("glm-2", "sleep"),
        normal("claude-1", "sleep"),
    ]);
    let config = std::fs::read_to_string(f.home.config_file()).unwrap();
    // The two agents run the stand-in CLI as opencode; the other agents of the fixture are Claude Code.
    let config = config
        .replace(
            "[agents.glm-1]\ncli = \"claude\"\n",
            "[agents.glm-1]\ncli = \"opencode\"\nmodel = \"deepinfra/zai-org/GLM-5.3-Flash\"\n",
        )
        .replace(
            "[agents.glm-2]\ncli = \"claude\"\n",
            "[agents.glm-2]\ncli = \"opencode\"\nmodel = \"openrouter/anthropic/claude-4\"\n",
        )
        .replace(
            "[binaries]\n",
            &format!(
                "[binaries]\nopencode = \"{}\"\n",
                fixture_script("team-cli.sh").display()
            ),
        );
    let config = with_context(&config, &[("agents", "glm-1", 202_752), ("agents", "glm-2", 1_000_000)]);
    std::fs::write(f.home.config_file(), config).unwrap();
    f.start().await;

    let (_, tasks) = f
        .start_team(&["inv-opus", "glm-1", "glm-2", "claude-1"], PARALLEL)
        .await;
    let mut runs: Vec<PathBuf> = Vec::new();
    for task in &tasks[1..] {
        runs.push(first_run(&f, task).await);
    }
    let windows = (
        window_at(
            runs[0].join("opencode-config.json"),
            "deepinfra",
            "zai-org/GLM-5.3-Flash",
        )
        .await,
        window_at(runs[1].join("opencode-config.json"), "openrouter", "anthropic/claude-4").await,
    );
    let claude = f.worktree(&tasks[3]);
    assert!(!claude.join("opencode-config.json").exists());
    let claude_args = wait_for_file(claude.join(".fake-args-1")).await;
    f.stop().await.unwrap();

    assert_eq!(windows.0, Some(serde_json::json!({ "context": 202_752, "output": 0 })));
    assert_eq!(
        windows.1,
        Some(serde_json::json!({ "context": 1_000_000, "output": 0 }))
    );
    assert!(!claude_args.contains("202752"), "{claude_args}");
}

#[tokio::test]
async fn an_opencode_investigator_is_told_its_own_window() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "sleep"),
    ]);
    let config = std::fs::read_to_string(f.home.config_file()).unwrap();
    // The first investigator of a team is its coordinator: it runs the stand-in CLI as opencode.
    let config = config
        .replace(
            "[investigators.inv-opus]\ncli = \"claude\"\n",
            "[investigators.inv-opus]\ncli = \"opencode\"\nmodel = \"deepinfra/zai-org/GLM-5.3-Flash\"\n",
        )
        .replace(
            "[binaries]\n",
            &format!(
                "[binaries]\nopencode = \"{}\"\n",
                fixture_script("team-cli.sh").display()
            ),
        );
    let config = with_context(&config, &[("investigators", "inv-opus", 131_072)]);
    std::fs::write(f.home.config_file(), config).unwrap();
    f.start().await;

    let (_, tasks) = f.start_team(&["inv-opus", "claude-1"], PARALLEL).await;
    let run = first_run(&f, &tasks[0]).await;
    let window = window_at(run.join("opencode-config.json"), "deepinfra", "zai-org/GLM-5.3-Flash").await;
    f.stop().await.unwrap();

    assert_eq!(window, Some(serde_json::json!({ "context": 131_072, "output": 0 })));
}

/// The configuration as written, with `context` and `output` keys at the end of the named table `[table.name]`.
fn with_window(text: &str, table: &str, name: &str, context: u64, output: u64) -> String {
    text.replacen(
        &format!("[{table}.{name}]\n"),
        &format!("[{table}.{name}]\ncontext = {context}\noutput = {output}\n"),
        1,
    )
}

#[tokio::test]
async fn an_opencode_agent_is_told_its_own_output_with_its_window() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("glm-1", "sleep"),
        normal("claude-1", "sleep"),
    ]);
    let config = std::fs::read_to_string(f.home.config_file()).unwrap();
    let config = config
        .replace(
            "[agents.glm-1]\ncli = \"claude\"\n",
            "[agents.glm-1]\ncli = \"opencode\"\nmodel = \"deepinfra/zai-org/GLM-5.3-Flash\"\n",
        )
        .replace(
            "[binaries]\n",
            &format!(
                "[binaries]\nopencode = \"{}\"\n",
                fixture_script("team-cli.sh").display()
            ),
        );
    let config = with_window(&config, "agents", "glm-1", 202_752, 16_384);
    std::fs::write(f.home.config_file(), config).unwrap();
    f.start().await;

    let (_, tasks) = f.start_team(&["inv-opus", "glm-1", "claude-1"], PARALLEL).await;
    let run = first_run(&f, &tasks[1]).await;
    let window = window_at(run.join("opencode-config.json"), "deepinfra", "zai-org/GLM-5.3-Flash").await;
    f.stop().await.unwrap();

    assert_eq!(
        window,
        Some(serde_json::json!({ "context": 202_752, "output": 16_384 }))
    );
}

#[tokio::test]
async fn an_opencode_investigator_is_told_its_own_output_with_its_window() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "sleep"),
    ]);
    let config = std::fs::read_to_string(f.home.config_file()).unwrap();
    let config = config
        .replace(
            "[investigators.inv-opus]\ncli = \"claude\"\n",
            "[investigators.inv-opus]\ncli = \"opencode\"\nmodel = \"deepinfra/zai-org/GLM-5.3-Flash\"\n",
        )
        .replace(
            "[binaries]\n",
            &format!(
                "[binaries]\nopencode = \"{}\"\n",
                fixture_script("team-cli.sh").display()
            ),
        );
    let config = with_window(&config, "investigators", "inv-opus", 131_072, 8_192);
    std::fs::write(f.home.config_file(), config).unwrap();
    f.start().await;

    let (_, tasks) = f.start_team(&["inv-opus", "claude-1"], PARALLEL).await;
    let run = first_run(&f, &tasks[0]).await;
    let window = window_at(run.join("opencode-config.json"), "deepinfra", "zai-org/GLM-5.3-Flash").await;
    f.stop().await.unwrap();

    assert_eq!(window, Some(serde_json::json!({ "context": 131_072, "output": 8_192 })));
}

/// An idle member can delegate even when its previous run had no item round.
#[tokio::test]
async fn owned_crew_request_from_a_roundless_member_is_served() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "sleep"),
        worker("glm-1", "sleep,done:Roundless result."),
    ]);
    f.start().await;
    let pair = f.start_pair("inv-opus", "claude-1", "glm-1").await;
    for task in &pair.tasks {
        f.status_is(task, TaskStatus::Waiting).await;
    }
    let request = f
        .bus()
        .delegate(&Delegation {
            step: None,
            team: pair.team.clone(),
            requester: agent("claude-1"),
            task: pair.tasks[1].clone(),
            repo: "example".parse().unwrap(),
            branch: format!("agents/claude-1/{}", pair.tasks[1]).parse().unwrap(),
            worktree: abs(&f.worktree(&pair.tasks[1])),
            dispatcher: Program::from_str("true").unwrap(),
            request: "Give the result.".to_owned(),
            context: "None.".to_owned(),
        })
        .await
        .unwrap();
    let answer = f.request_with(request, DelegationStatus::Done).await;
    f.stop().await.unwrap();
    assert_eq!(answer.worker, Some(agent("glm-1")));
    assert_eq!(answer.summary, "Roundless result.");
}

impl Fixture {
    /// Selects pre-ownership request behavior while this temporary daemon is stopped.
    fn stage_legacy_request(&self, id: RequestId) {
        assert!(self.daemon.is_none(), "stage before the fixture daemon can dispatch");
        let path = self.home.root().join("bus/state.json");
        let mut state: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        state["helpers"][id.number().to_string()]["recovery"] = serde_json::json!(false);
        std::fs::write(path, serde_json::to_vec(&state).unwrap()).unwrap();
    }
}

/// Connects to the daemon at `socket`, waiting for it to accept: the socket file is there from the daemon's bind, a
/// moment before it listens, and a connection in between is refused.
async fn connect_when_listening(socket: &Path) -> Connection {
    let deadline = Instant::now() + PATIENCE;
    loop {
        match Connection::connect(socket).await {
            Ok(connection) => return connection,
            Err(ClientError::NotRunning { .. }) if Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(error) => panic!("cannot connect to the daemon at {}: {error}", socket.display()),
        }
    }
}

#[tokio::test]
async fn a_connection_made_before_the_daemon_listens_waits_for_it() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("agent.sock");
    // Nothing is there yet, so a connection is not possible, as for a daemon that has not yet listened. A listener bound
    // and dropped here would do as well, but a process that another test forks meanwhile keeps its socket open, and
    // the connection would be made to that one.
    let waiting = tokio::spawn({
        let socket = socket.clone();
        async move { connect_when_listening(&socket).await }
    });
    tokio::task::yield_now().await;
    assert!(!waiting.is_finished(), "the connection was refused, so it must wait");

    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let (accepted, connected) = tokio::join!(listener.accept(), waiting);

    accepted.unwrap();
    connected.unwrap();
}

pub(in crate::daemon::owner) mod worker_wait;

#[tokio::test]
async fn a_pool_worker_run_gets_investigations_off() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "sleep"),
        worker("glm-1", "hold"),
    ]);
    f.start().await;
    let (team, tasks) = f.start_team(&["inv-opus", "claude-1"], PLAIN).await;
    for task in &tasks {
        f.status_is(task, TaskStatus::Waiting).await;
    }
    let pair = Pair {
        team,
        tasks: vec![tasks[1].clone()],
        requester: "claude-1",
        other: "inv-opus",
        worker: "glm-1",
    };
    let request = f.delegate(&pair, "Count the files.").await;
    let running = f.request_with(request, DelegationStatus::Running).await;
    let task = running.helper_task.expect("pool worker task");
    let run = first_run(&f, &task).await;
    let text = wait_for_file(run.join("mcp.json")).await;
    let mcp: serde_json::Value = serde_json::from_str(&text).unwrap();
    f.stop().await.unwrap();
    let args = mcp["mcpServers"]["agentbus"]["args"].as_array().unwrap();
    assert!(
        args.windows(2).any(|pair| pair == ["--investigations", "off"]),
        "{args:?}"
    );
}

#[tokio::test]
async fn a_sandboxed_pool_worker_is_given_the_relay_of_its_hosted_bus() {
    let mut f = Fixture::outside_tmp(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "sleep"),
        worker("glm-1", "hold"),
    ]);
    // Only the pool worker is sandboxed: the members' stand-in CLI calls the bus in the home, which a sandboxed run may
    // not write.
    let config = std::fs::read_to_string(f.home.config_file()).unwrap();
    let (agents, rest) = config
        .split_once("[plan]\n")
        .expect("the configuration has a [plan] table");
    let (_, last) = agents.rsplit_once("\n[").expect("the configuration has agents");
    assert!(
        last.starts_with("agents.glm-1]\n"),
        "the worker is the last table before [plan]: {config}"
    );
    let sandboxed = format!("{agents}sandbox = \"writes\"\n[plan]\n{rest}");
    // The stand-in CLI keeps records of every run in `fake-records` of the repository's `.git`, which a sandboxed run may
    // not write: the sandbox never grants a place inside the checkout. The records go to a place beside it instead.
    let records = f.repo.with_file_name("fake-records");
    std::fs::create_dir(&records).unwrap();
    std::os::unix::fs::symlink(&records, f.repo.join(".git/fake-records")).unwrap();
    std::fs::write(
        f.home.config_file(),
        format!("{sandboxed}\n[sandbox]\nextra_writable = [\"{}\"]\n", records.display()),
    )
    .unwrap();
    f.start_sandboxed().await;
    let (team, tasks) = f.start_team(&["inv-opus", "claude-1"], PLAIN).await;
    for task in &tasks {
        f.status_is(task, TaskStatus::Waiting).await;
    }
    let pair = Pair {
        team,
        tasks: vec![tasks[1].clone()],
        requester: "claude-1",
        other: "inv-opus",
        worker: "glm-1",
    };
    let request = f.delegate(&pair, "Count the files.").await;
    let running = f.request_with(request, DelegationStatus::Running).await;
    let task = running.helper_task.expect("pool worker task");
    let run = first_run(&f, &task).await;
    let text = wait_for_file(run.join("mcp.json")).await;
    let mcp: serde_json::Value = serde_json::from_str(&text).unwrap();
    // The daemon binds the socket only when the worker's hosted bus starts, which needs its protected identity: a worker
    // without one never reaches a bound socket, so the run would not reach its bus.
    let bound = Path::new(mcp["mcpServers"]["agentbus"]["args"][1].as_str().unwrap()).to_path_buf();
    wait_for_socket(bound).await;
    f.stop().await.unwrap();
    let agentbus = &mcp["mcpServers"]["agentbus"];
    let args = agentbus["args"].as_array().unwrap();
    assert_eq!(args.len(), 2, "{args:?}");
    assert_eq!(args[0], "_bus-relay", "{agentbus}");
    let socket = Path::new(args[1].as_str().unwrap());
    assert!(
        socket.starts_with(f.home.root().join("sockets")),
        "the relay names the socket the daemon owns: {socket:?}"
    );
}

impl Fixture {
    /// Starts the daemon with the random draws of `seed` in place of the operating system's, with the fake free space of
    /// [`Fixture::start`]: two daemons started with one seed make the same draws.
    async fn start_seeded(&mut self, seed: u64) {
        self.shutdown = CancellationToken::new();
        let surroundings = Surroundings {
            free_space: SharedFreeSpace::new(FakeFreeSpace::new(200 * GIBIBYTE)),
            ..Surroundings::from_process()
        };
        let daemon = tokio::spawn(run_with_rng(
            self.setup(),
            surroundings,
            StdRng::seed_from_u64(seed),
            self.shutdown.clone(),
        ));
        let socket = self.home.socket_file();
        let deadline = Instant::now() + PATIENCE;
        while !socket.exists() {
            assert!(!daemon.is_finished(), "the seeded daemon ended at its start");
            assert!(Instant::now() < deadline, "timed out waiting for the socket");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        self.daemon = Some(daemon);
    }
}

#[tokio::test]
async fn a_team_started_in_the_same_second_with_the_same_draws_gets_ids_no_other_team_has() {
    let agents = [
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "sleep"),
    ];
    let mut first = Fixture::new(&agents);
    first.start_seeded(1).await;
    let (team, tasks) = first.start_team(&["claude-1"], PLAIN).await;
    for task in &tasks {
        first.status_is(task, TaskStatus::Waiting).await;
    }
    let state = first.state();
    first.stop().await.unwrap();

    // The second daemon starts from the state of the first, in the same second and with the same draws.
    let mut second = Fixture::new(&agents);
    second.clock = first.clock.clone();
    std::fs::write(second.home.state_file(), state.to_json().unwrap()).unwrap();
    second.start_seeded(1).await;
    let (other, other_tasks) = second.start_team(&["claude-1"], PLAIN).await;
    second.stop().await.unwrap();

    assert_ne!(other, team);
    assert!(
        other_tasks.iter().all(|task| !tasks.contains(task)),
        "{other_tasks:?} against {tasks:?}"
    );
}

impl Fixture {
    /// The setup of [`Fixture::setup`], with the directory of the `agent` program a sandboxed run is wrapped in: the
    /// profile directory above this test's executable, where cargo builds the package's binary. The daemon's default is
    /// the directory of the running executable, which in a test run is `deps/` and holds no program called `agent`, so
    /// every sandboxed run would fail to start.
    fn sandboxed_setup(&self) -> DaemonSetup {
        let this = std::env::current_exe().unwrap().canonicalize().unwrap();
        let profile = this
            .parent()
            .and_then(Path::parent)
            .unwrap_or_else(|| panic!("cannot read the profile directory of {}", this.display()));
        let agent = profile.join("agent");
        assert!(
            agent.is_file(),
            "the agent program a sandboxed run is wrapped in is missing: {}; build it with `cargo build -p agent --bin agent`",
            agent.display()
        );
        DaemonSetup {
            agent_binary_dir: Some(AbsolutePath::from_str(profile.to_str().unwrap()).unwrap()),
            ..self.setup()
        }
    }

    /// Starts the daemon like [`Fixture::start`], with [`Fixture::sandboxed_setup`].
    async fn start_sandboxed(&mut self) {
        self.shutdown = CancellationToken::new();
        let socket = self.home.socket_file();
        let deadline = Instant::now() + PATIENCE;
        'attempts: loop {
            let daemon = tokio::spawn(run(self.sandboxed_setup(), self.shutdown.clone()));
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
}

#[tokio::test]
async fn a_pre_made_local_branch_at_the_base_tip_with_no_earlier_round_is_switched_to_and_starts_the_item() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "done"),
    ]);
    base_origin(&f);
    f.start().await;
    let (team, tasks) = f.start_team(&["inv-opus", "claude-1"], PARALLEL).await;
    f.status_is(&tasks[1], TaskStatus::Waiting).await;
    f.status_is(&tasks[0], TaskStatus::Waiting).await;
    f.stop().await.unwrap();

    let next_branch = format!("agents/claude-1/{}-2.1", tasks[1]);
    git(&f.repo, &["branch", &next_branch, "main"]);
    let mut state = f.state();
    assert!(
        state.team(&team).unwrap().round_of("2.1".parse().unwrap()).is_none(),
        "item 2.1 has no earlier round"
    );
    {
        let mut team_mut = state.team_mut(&team).unwrap();
        let mut item = team_mut.item_mut("1.1".parse().unwrap()).unwrap();
        item.advance(ItemPhase::InReview {
            pr: PullRequest {
                number: PrNumber::new(std::num::NonZeroU32::new(5).unwrap()),
                branch: format!("agents/claude-1/{}-1.1", tasks[1]).parse().unwrap(),
                opened_at: Timestamp::now(&agent_runtime::clock::SystemClock).unwrap(),
            },
            reviews: Vec::new(),
        })
        .unwrap();
    }
    std::fs::write(f.home.state_file(), state.to_json().unwrap()).unwrap();

    f.start().await;
    let prompt = f.prompt(&tasks[1], 2).await;
    f.stop().await.unwrap();

    assert!(
        prompt
            .strip_prefix("# YOUR SESSION GOES ON\n")
            .is_some_and(|rest| rest.contains("# A NEW ITEM FOR YOU: 2.1")),
        "{prompt}"
    );
    assert_eq!(
        git(&f.worktree(&tasks[1]), &["rev-parse", "--abbrev-ref", "HEAD"]),
        next_branch
    );
    assert_eq!(
        git(&f.worktree(&tasks[1]), &["rev-parse", "HEAD"]),
        git(&f.repo, &["rev-parse", "main"])
    );
}

#[tokio::test]
async fn pool_worker_records_requester_round() {
    let mut f = Fixture::new(&[
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
        investigator("inv-gemini", "sleep"),
        normal("claude-1", "sleep"),
        worker("glm-1", "hold"),
    ]);
    f.start().await;
    let (team, tasks) = f.start_team(&["inv-opus", "claude-1"], CHAIN).await;
    for task in &tasks {
        f.status_is(task, TaskStatus::Waiting).await;
    }
    let round = rounds_of(&f.state(), &tasks[1], 0)[0].clone();
    let pair = Pair {
        team,
        tasks: vec![tasks[1].clone()],
        requester: "claude-1",
        other: "inv-opus",
        worker: "glm-1",
    };
    let request = f.delegate(&pair, "Count the files.").await;
    let running = f.request_with(request, DelegationStatus::Running).await;
    let task = running.helper_task.expect("pool worker task");
    first_run(&f, &task).await;
    f.stop().await.unwrap();
    let runs = Reader::open(&f.home.history_file())
        .unwrap()
        .runs_of_task(&task)
        .unwrap();
    assert_eq!(runs[0].start.value.rounds, vec![round]);
}

/// Gives selected roster agents distinct accounts and a fixed admission time.
fn run_account_fixture(accounts: &[(&str, &str)]) -> Fixture {
    let mut f = Fixture::new(&all_agents());
    f.clock = ManualClock::new("2026-12-18T12:00:00Z".parse().unwrap());
    let mut config = std::fs::read_to_string(f.home.config_file()).unwrap();
    for (name, account) in accounts {
        let header = format!("[agents.{name}]\n");
        assert!(config.contains(&header));
        config = config.replace(&header, &format!("{header}account = \"{account}\"\n"));
        let owner = name.split('-').next().unwrap();
        config.push_str(&format!("\n[accounts.{account}]\nowner = \"{owner}\"\nhold_at = 0.5\n"));
    }
    std::fs::write(f.home.config_file(), config).unwrap();
    f
}

/// Records an account hold before starting the daemon.
fn record_run_hold(f: &Fixture, account: &str, until: &str) {
    let mut state = f.state();
    state.record_account_hold(account.parse().unwrap(), Some(until.parse().unwrap()));
    std::fs::write(f.home.state_file(), state.to_json().unwrap()).unwrap();
}

/// Extracts the typed refusal while retaining its user-facing explanation.
fn run_account_refusal(reply: Result<Reply, ClientError>) -> agent_core::protocol::Failure {
    assert!(
        matches!(&reply, Err(ClientError::Refused(_))),
        "expected account refusal, got {reply:?}"
    );
    let Err(ClientError::Refused(failure)) = reply else {
        panic!("expected account refusal, got {reply:?}");
    };
    assert_eq!(failure.kind, FailureKind::Refused);
    failure
}

#[tokio::test]
async fn a_member_of_an_account_held_for_days_is_refused_at_run() {
    let mut f = run_account_fixture(&[("claude-2", "member-main")]);
    record_run_hold(&f, "member-main", "2026-12-20T12:00:00Z");
    f.start().await;
    let reply = f.run(&["claude-1", "claude-2"], PLAIN, Some("claude-1")).await;
    f.stop().await.unwrap();
    let failure = run_account_refusal(reply);
    assert_eq!(
        failure.message,
        "claude-2: account member-main cannot run until 2026-12-20 12:00; more than 60 minutes from now — choose another agent"
    );
    assert_nothing_started(&f);
}

#[tokio::test]
async fn a_coordinator_of_a_paused_account_is_refused_at_run() {
    let mut f = run_account_fixture(&[("claude-1", "lead-main")]);
    let mut state = f.state();
    state.record_account_pause(
        "lead-main".parse().unwrap(),
        Some(agent_core::state::AccountPause {
            until: "2026-12-18T15:00:00Z".parse().unwrap(),
            reason: agent_core::decide::limit::Limit::RateLimit,
        }),
    );
    std::fs::write(f.home.state_file(), state.to_json().unwrap()).unwrap();
    f.start().await;
    let reply = f.run(&["claude-1", "claude-2"], PLAIN, Some("claude-1")).await;
    f.stop().await.unwrap();
    let failure = run_account_refusal(reply);
    assert_eq!(
        failure.message,
        "claude-1: account lead-main cannot run until 2026-12-18 15:00; more than 60 minutes from now — choose another agent"
    );
    assert_nothing_started(&f);
}

#[tokio::test]
async fn a_short_hold_does_not_refuse_the_run() {
    for until in ["2026-12-18T12:30:00Z", "2026-12-18T13:00:00Z"] {
        let mut f = run_account_fixture(&[("claude-2", "member-main")]);
        record_run_hold(&f, "member-main", until);
        f.start().await;
        let reply = f.run(&["claude-1", "claude-2"], PLAIN, Some("claude-1")).await;
        f.stop().await.unwrap();
        assert!(matches!(reply.unwrap(), Reply::Started { .. }));
        assert_eq!(f.state().teams().len(), 1);
    }
}

#[tokio::test]
async fn a_held_worker_does_not_refuse_the_run() {
    let mut f = run_account_fixture(&[("glm-1", "worker-main")]);
    record_run_hold(&f, "worker-main", "2026-12-20T12:00:00Z");
    f.start().await;
    let reply = f.run(&["claude-1", "claude-2", "glm-1"], PLAIN, Some("claude-1")).await;
    f.stop().await.unwrap();
    assert!(matches!(reply.unwrap(), Reply::Started { .. }));
    assert_eq!(f.state().teams().len(), 1);
}

#[tokio::test]
async fn a_held_solo_agent_is_refused() {
    let mut f = run_account_fixture(&[("claude-1", "solo-main")]);
    record_run_hold(&f, "solo-main", "2026-12-20T12:00:00Z");
    f.start().await;
    let reply = f.run(&["claude-1"], PLAIN, None).await;
    f.stop().await.unwrap();
    let failure = run_account_refusal(reply);
    assert_eq!(
        failure.message,
        "claude-1: account solo-main cannot run until 2026-12-20 12:00; more than 60 minutes from now — choose another agent"
    );
    assert_nothing_started(&f);
}

#[tokio::test]
async fn long_run_holds_report_roster_order_and_later_pause() {
    let mut f = run_account_fixture(&[("claude-1", "lead-main"), ("claude-2", "member-main")]);
    record_run_hold(&f, "lead-main", "2026-12-20T12:00:00Z");
    record_run_hold(&f, "member-main", "2026-12-18T12:30:00Z");
    let mut state = f.state();
    for (account, until) in [
        ("lead-main", "2026-12-18T12:30:00Z"),
        ("member-main", "2026-12-18T15:00:00Z"),
    ] {
        state.record_account_pause(
            account.parse().unwrap(),
            Some(agent_core::state::AccountPause {
                until: until.parse().unwrap(),
                reason: agent_core::decide::limit::Limit::RateLimit,
            }),
        );
    }
    std::fs::write(f.home.state_file(), state.to_json().unwrap()).unwrap();
    f.start().await;
    let reply = f.run(&["claude-2", "claude-1"], PLAIN, Some("claude-1")).await;
    f.stop().await.unwrap();
    let failure = run_account_refusal(reply);
    assert_eq!(
        failure.message,
        "claude-1: account lead-main cannot run until 2026-12-20 12:00; claude-2: account member-main cannot run until 2026-12-18 15:00; more than 60 minutes from now — choose another agent"
    );
    assert_nothing_started(&f);
}

#[tokio::test]
async fn run_account_pauses_use_the_configured_wait_limit() {
    for (until, expected) in [
        ("2026-12-18T15:00:00Z", None),
        (
            "2026-12-18T15:00:01Z",
            Some(
                "claude-1: account solo-main cannot run until 2026-12-18 15:00; more than 180 minutes from now — choose another agent",
            ),
        ),
    ] {
        let mut f = run_account_fixture(&[("claude-1", "solo-main")]);
        let mut config = std::fs::read_to_string(f.home.config_file()).unwrap();
        config.push_str("\n[replacement]\nlimit_wait_minutes = 180\n");
        std::fs::write(f.home.config_file(), config).unwrap();
        let mut state = f.state();
        state.record_account_pause(
            "solo-main".parse().unwrap(),
            Some(agent_core::state::AccountPause {
                until: until.parse().unwrap(),
                reason: agent_core::decide::limit::Limit::RateLimit,
            }),
        );
        std::fs::write(f.home.state_file(), state.to_json().unwrap()).unwrap();
        f.start().await;
        let reply = f.run(&["claude-1"], PLAIN, None).await;
        f.stop().await.unwrap();
        match expected {
            Some(message) => {
                assert_eq!(run_account_refusal(reply).message, message);
                assert_nothing_started(&f);
            }
            None => {
                assert!(matches!(reply.unwrap(), Reply::Started { .. }));
                assert_eq!(f.state().teams().len(), 1);
            }
        }
    }
}

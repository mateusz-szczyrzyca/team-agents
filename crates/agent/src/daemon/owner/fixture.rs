//! A daemon in a temporary home with a stand-in for the `claude` CLI, for the tests of what the human does to it:
//! answering questions and the controls.

use crate::recorded_worktree;

use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::process::Command as Process;
use std::str::FromStr;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use agent_core::config::AbsolutePath;
use agent_core::ids::TaskId;
use agent_core::protocol::{
    AnswerInput, AnswerList, AnswerRequest, Client, Command, Event, Frame, Reply, Request, RequestId, SubscribeRequest,
};
use agent_core::questions::Verdict;
use agent_core::state::{Crew, Member, MergeMode, State, TaskListText, Team, TeamMembers};
use agent_core::status::TaskStatus;
use agent_runtime::agentbus::AgentBus;
use agent_runtime::clock::SharedClock;
use agent_runtime::harness_prompts::HarnessPrompts;
use agent_runtime::process::Supervisor;
use agent_runtime::prompts::PromptLoader;
use agent_runtime::questions_prompts::QuestionsPrompts;
use agent_runtime::run::{EngineParts, RunEngine, RunTimings};
use agent_runtime::settings::Settings;
use agent_runtime::store::{Home, StateStore, StoreError};
use agent_runtime::team_prompts::TeamPrompts;
use rand::SeedableRng;
use rand::rngs::StdRng;
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::{MAX_RUNS, Owner, OwnerParts};
use crate::client::{ClientError, Connection};
use crate::daemon::notifier::{self, Delivery};
use crate::daemon::{DaemonError, DaemonSetup, Surroundings, Timings, run_in};
use crate::fixtures::{at, member, normal, repo, task, team_id};
use crate::testing::ManualClock;

/// The longest any wait of these tests lasts.
pub(super) const PATIENCE: Duration = Duration::from_secs(30);

/// The fake CLI, the one of the tests of the run engine.
pub(super) fn fake_cli() -> String {
    format!(
        "{}/../agent-runtime/tests/fixtures/run/fake-claude.sh",
        env!("CARGO_MANIFEST_DIR")
    )
}

/// The `agentbus` built from `agentbus/`, once for all the tests that need a bus.
pub(super) fn agentbus_binary() -> &'static Path {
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
        let binary = target.join("agentbus-under-test-of-steering");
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

fn abs(path: &Path) -> AbsolutePath {
    AbsolutePath::from_str(path.to_str().unwrap()).unwrap()
}

/// A question number from a literal.
pub(super) fn n(number: u32) -> NonZeroU32 {
    NonZeroU32::new(number).unwrap()
}

/// The answers of a request: a verdict for each question given.
pub(super) fn answers(given: &[(u32, &str)]) -> AnswerList {
    AnswerList::try_from(
        given
            .iter()
            .map(|(question, text)| AnswerInput {
                question: n(*question),
                verdict: Verdict::from_text(text).unwrap().unwrap(),
            })
            .collect::<Vec<_>>(),
    )
    .unwrap()
}

/// The request that answers questions number `number` of task `task_number`.
pub(super) fn answer(task_number: u32, number: u32, given: &[(u32, &str)]) -> Command {
    Command::Answer(AnswerRequest {
        task: task(task_number),
        number: n(number),
        answers: answers(given),
    })
}

/// A state with one team of a coordinator (task 1, `claude-1`) and a member (task 2, `claude-2`), on a task list
/// without items.
pub(super) fn pair_state() -> State {
    let crew = Crew::team(TeamMembers {
        coordinator: member(1, normal("claude-1")),
        members: vec![Member::new(task(2), normal("claude-2"))],
        workers: vec![],
    })
    .unwrap();
    let team = Team::new(
        team_id(0),
        repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new("Fix the typo in the README.\n".to_owned()).unwrap(),
        crew,
    );
    let mut state = State::new();
    state.insert_team(team).unwrap();
    state
}

/// [`pair_state`] with a reviewer, an investigator outside the crew, as task 3.
pub(super) fn reviewed_pair_state() -> State {
    let mut state = pair_state();
    state
        .add_reviewer(&team_id(0), member(3, crate::fixtures::investigator("inv-1")))
        .unwrap();
    state
}

/// What an owner that is not running sends to, kept so that what it sends does not fail.
pub(super) struct Sinks {
    /// The notifications.
    _deliveries: mpsc::Receiver<Delivery>,
    /// The events.
    _events: broadcast::Receiver<Event>,
}

/// A daemon in a temporary home.
pub(super) struct Daemon {
    _dir: tempfile::TempDir,
    pub(super) home: Home,
    pub(super) clock: ManualClock,
    shutdown: CancellationToken,
    running: Option<JoinHandle<Result<(), DaemonError>>>,
    /// Where the daemon looks for VS Code: directories of the temporary home, never the machine's.
    pub(super) surroundings: Surroundings,
    /// The sockets of the windows made, kept open so that they stay sockets.
    windows: Vec<std::os::unix::net::UnixListener>,
}

impl Daemon {
    /// A home with `state` and the configuration of two agents that run the fake CLI; `bus` is the `agentbus` to use.
    pub(super) fn new(state: &State, bus: Option<&Path>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(&abs(dir.path()));
        let bus_line = bus.map_or_else(String::new, |bus| format!("agentbus = \"{}\"\n", bus.display()));
        // The gates of these tests judge their runs, not the sandbox: a unit-test binary has no `agent` wrapper beside it.
        let config = format!(
            "[agents.claude-1]\ncli = \"claude\"\n[agents.claude-2]\ncli = \"claude\"\n\
             [investigators.inv-1]\ncli = \"claude\"\n[plan]\nbounces = 0\n[tiers]\nnormal = [\"claude-1\", \"claude-2\"]\n[binaries]\nclaude = \"{}\"\n{bus_line}\
             [watchdog]\nhang_minutes = 1\nhang_strikes = 3\n\
             [verify]\nsandbox = false\n[repos.team-agents]\nbase_branch = \"main\"\ngate = [\"true\"]\n",
            fake_cli()
        );
        std::fs::write(home.config_file(), config).unwrap();
        // Written directly: opening the store would hold its lock.
        std::fs::write(home.state_file(), state.to_json().unwrap()).unwrap();
        let surroundings = Surroundings {
            user_home: Some(dir.path().join("user")),
            runtime_dir: dir.path().join("runtime"),
            fallback_dir: dir.path().join("fallback"),
            free_space: agent_runtime::disk::SharedFreeSpace::new(agent_runtime::disk::FakeFreeSpace::new(
                200 * 1024 * 1024 * 1024,
            )),
            commit_looks: super::CommitLooks::new(),
        };
        for made in [
            surroundings.runtime_dir.clone(),
            surroundings.fallback_dir.clone(),
            dir.path().join("user"),
        ] {
            std::fs::create_dir(made).unwrap();
        }
        Self {
            _dir: dir,
            home,
            clock: ManualClock::new(at(0)),
            shutdown: CancellationToken::new(),
            running: None,
            surroundings,
            windows: Vec::new(),
        }
    }

    /// The configuration file of the home, to be edited before the owner that reads it is made.
    pub(super) fn config_file(&self) -> std::path::PathBuf {
        self.home.config_file()
    }

    /// Appends `text` to the configuration file of the home, so that the owner made after it reads the extra keys.
    pub(super) fn append_config(&self, text: &str) {
        let path = self.home.config_file();
        let mut config = std::fs::read_to_string(&path).unwrap();
        config.push_str(text);
        std::fs::write(&path, config).unwrap();
    }

    /// An owner of the home that is not running: its methods are called one at a time, for what only its own state shows.
    /// The home must not be locked by a daemon that is running; one that has just ended may still hold the lock for a
    /// moment (see [`Daemon::open_store`]).
    pub(super) async fn bare_owner(&self) -> (Owner, Sinks) {
        let store = Arc::new(self.open_store().await);
        let settings = Arc::new(Settings::load(&self.home).await.unwrap());
        let prompts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
        let language = settings.config.language().clone();
        let texts = Arc::new(HarnessPrompts::load(&prompts, &language).await.unwrap());
        let engine = RunEngine::new(EngineParts {
            store: Arc::clone(&store),
            texts: Arc::clone(&texts),
            config: Arc::new(settings.config.clone()),
            secrets: Arc::new(settings.secrets.clone()),
            supervisor: Supervisor::new(MAX_RUNS),
            clock: SharedClock::new(self.clock.clone()),
            local_offset: time::UtcOffset::UTC,
            timings: RunTimings {
                poll: Duration::from_millis(20),
                hang: Duration::from_secs(1),
                stop_grace: Duration::from_secs(5),
            },
            agent_binary_dir: agent_core::config::AbsolutePath::from_str("/opt/bin").unwrap(),
        });
        let (notices, deliveries) = mpsc::channel(notifier::QUEUE);
        let (events, kept) = broadcast::channel(16);
        let parts = OwnerParts {
            state: store.load().await.unwrap(),
            team_texts: Arc::new(TeamPrompts::load(&prompts, &language).await.unwrap()),
            question_texts: Arc::new(QuestionsPrompts::load(&prompts, &language).await.unwrap()),
            rules: Arc::new(PromptLoader::load(&prompts, &language).await.unwrap()),
            bus: AgentBus::new(
                settings.config.binaries().agentbus.clone(),
                self.home.absolute_root().clone(),
            ),
            opens: None,
            engine,
            clock: SharedClock::new(self.clock.clone()),
            rng: StdRng::seed_from_u64(1),
            notices,
            events,
            zone: agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
            tick: Duration::from_millis(20),
            store,
            settings: Arc::clone(&settings),
            texts,
            notifier: agent_runtime::notify::Notifier::from_config(
                settings.config.notifications(),
                &self.home,
                &settings.secrets,
            ),
            free_space: agent_runtime::disk::SharedFreeSpace::new(agent_runtime::disk::FakeFreeSpace::new(
                200 * 1024 * 1024 * 1024,
            )),
        };
        let owner = Owner::new(parts, CancellationToken::new());
        (
            owner,
            Sinks {
                _deliveries: deliveries,
                _events: kept,
            },
        )
    }

    /// Opens the store of the home, again after a moment while the home is locked: a process that another test forks at
    /// the very time the previous daemon ended keeps the lock a little longer than that daemon, as in [`Daemon::start`].
    async fn open_store(&self) -> StateStore {
        let deadline = Instant::now() + PATIENCE;
        loop {
            match StateStore::open(self.home.clone()).await {
                Err(StoreError::HomeLocked { .. }) if Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                other => return other.unwrap(),
            }
        }
    }

    /// Adds `text` to the configuration of the home.
    pub(super) fn configure(&self, text: &str) {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(self.home.config_file())
            .unwrap();
        writeln!(file, "{text}").unwrap();
    }

    /// A VS Code server in `dir`, with the stand-in for its remote command.
    pub(super) fn vscode_server(dir: &Path) {
        let commands = dir.join("cli/servers/Stable-1/server/bin/remote-cli");
        std::fs::create_dir_all(&commands).unwrap();
        let stand_in =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../agent-runtime/tests/fixtures/editor/fake-vscode-cli.sh");
        std::os::unix::fs::symlink(stand_in, commands.join("code")).unwrap();
    }

    /// A window of VS Code in the runtime directory of the session; the files the stand-in opens in it are listed in the
    /// file the socket's path with `.opened` added names.
    pub(super) fn vscode_window(&mut self) -> PathBuf {
        let socket = self.surroundings.runtime_dir.join("vscode-ipc-window.sock");
        self.windows
            .push(std::os::unix::net::UnixListener::bind(&socket).unwrap());
        let mut opened = socket.clone().into_os_string();
        opened.push(".opened");
        PathBuf::from(opened)
    }

    /// The worktree of task `n`, which makes the fake CLI do `scenario`.
    pub(super) fn scenario(&self, n: u32, scenario: &str) -> PathBuf {
        let dir = self.home.worktree_dir(&repo(), &task(n));
        recorded_worktree::create_on_branch(
            &self.home,
            &dir,
            recorded_worktree::FIXTURE_WORK_BRANCH,
            Some(recorded_worktree::FIXTURE_COMMIT_DATE),
            "fixture\n",
        );
        std::fs::write(dir.join(".fake-scenario"), scenario).unwrap();
        dir
    }

    /// Attaches an isolated origin to a worktree inside this fixture's temporary home.
    #[cfg(test)]
    pub(super) fn attach_origin(&self, worktree: &Path) {
        let worktree = worktree.canonicalize().unwrap();
        let home = self.home.root().canonicalize().unwrap();
        assert!(worktree.starts_with(&home), "the origin belongs to this fixture only");
        let origins = home.join("fixture-origins");
        std::fs::create_dir_all(&origins).unwrap();
        let origin = origins.join(worktree.file_name().unwrap());
        let check = |command: &mut Process| {
            let output = command.output().unwrap();
            assert!(output.status.success(), "git setup failed: {command:?}: {output:?}");
        };
        check(
            Process::new("git")
                .current_dir(&home)
                .args(["init", "-q", "--bare", "-b", "main"])
                .arg(&origin),
        );
        check(
            Process::new("git")
                .current_dir(&worktree)
                .args(["remote", "add", "origin"])
                .arg(&origin),
        );
        check(
            Process::new("git")
                .current_dir(&worktree)
                .args(["push", "-q", "origin", "main"]),
        );
    }

    /// The text of a file the fake CLI wrote in the worktree of task `n`.
    pub(super) fn recorded(&self, n: u32, name: &str) -> String {
        std::fs::read_to_string(self.home.worktree_dir(&repo(), &task(n)).join(name)).unwrap()
    }

    /// Writes `text` as the rules file of the sample repository, so that the owner that starts after it reads it.
    pub(super) fn rules(&self, text: &str) {
        std::fs::create_dir_all(self.home.rules_dir()).unwrap();
        std::fs::write(self.home.rules_dir().join("team-agents.toml"), text).unwrap();
    }

    /// Starts the daemon and waits until its socket is there.
    ///
    /// A daemon that finds the home locked is started again after a moment: a process that another test forks at the very
    /// time the previous daemon ended keeps the lock a little longer than that daemon.
    pub(super) async fn start(&mut self) {
        let deadline = Instant::now() + PATIENCE;
        loop {
            match self.try_start(deadline).await {
                Ok(daemon) => {
                    self.running = Some(daemon);
                    return;
                }
                Err(DaemonError::AlreadyRunning { .. }) if Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(error) => panic!("the daemon ended at its start: {error:?}"),
            }
        }
    }

    /// Starts the daemon once; it is returned when its socket is there, and its error when it ends before.
    async fn try_start(&mut self, deadline: Instant) -> Result<JoinHandle<Result<(), DaemonError>>, DaemonError> {
        self.shutdown = CancellationToken::new();
        let setup = DaemonSetup {
            local_offset: time::UtcOffset::UTC,
            home: self.home.clone(),
            prompts_dir: Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
            clock: SharedClock::new(self.clock.clone()),
            zone: agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
            timings: Some(Timings {
                tick: Duration::from_millis(20),
                run: RunTimings {
                    poll: Duration::from_millis(20),
                    hang: Duration::from_secs(1),
                    stop_grace: Duration::from_secs(5),
                },
            }),
            agent_binary_dir: None,
        };
        let daemon = tokio::spawn(run_in(setup, self.surroundings.clone(), self.shutdown.clone()));
        let socket = self.home.socket_file();
        while !socket.exists() {
            if daemon.is_finished() {
                return Err(daemon
                    .await
                    .unwrap()
                    .expect_err("a daemon that is not asked to stop does not end well"));
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for the socket of the daemon"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Ok(daemon)
    }

    /// Waits until the stand-in CLI of run `number` (1-based) of `task` printed its init line into the run's output:
    /// only then has the daemon read the session the run named, so a stop before it leaves a void run (#345).
    pub(super) async fn wait_for_init(&self, task: &TaskId, number: usize) {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let state = self.state();
            let run = state.find_task(task).and_then(|found| {
                found
                    .member
                    .runs()
                    .get(number.saturating_sub(1))
                    .map(|run| run.id().clone())
            });
            if let Some(run) = run {
                let out = self.home.run_dir(task, &run).join("out.jsonl");
                // The init line the stand-in CLI prints first (`"subtype":"init"`, see the fixture).
                if std::fs::read_to_string(&out).is_ok_and(|text| text.contains("\"subtype\":\"init\"")) {
                    return;
                }
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for the init line of run {number} of {task}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Stops the daemon and returns how it ended.
    pub(super) async fn stop(&mut self) -> Result<(), DaemonError> {
        self.shutdown.cancel();
        let daemon = self.running.take().unwrap();
        tokio::time::timeout(PATIENCE, daemon).await.unwrap().unwrap()
    }

    /// The state as saved.
    pub(super) fn state(&self) -> State {
        State::from_json(&std::fs::read_to_string(self.home.state_file()).unwrap()).unwrap()
    }

    /// Waits until the saved state satisfies `ready`.
    pub(super) async fn state_where(&self, what: &str, ready: impl Fn(&State) -> bool) -> State {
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

    /// Waits until task `n` has `status`.
    pub(super) async fn status_is(&self, n: u32, status: TaskStatus) -> State {
        self.state_where(&format!("task {n} to be {status}"), |state| {
            state
                .find_task(&task(n))
                .is_some_and(|found| found.member.status() == status)
        })
        .await
    }

    /// A connection to the daemon.
    pub(super) async fn connect(&self) -> Connection {
        Connection::connect(&self.home.socket_file()).await.unwrap()
    }

    /// Sends `command` as the command line and returns the reply.
    pub(super) async fn ask(&self, command: Command) -> Result<Reply, ClientError> {
        self.connect().await.request(Client::Cli, command).await
    }

    /// The text of the notifications written so far.
    pub(super) fn notifications(&self) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(self.home.notifications_dir()) else {
            return Vec::new();
        };
        // A notification is written to a hidden temporary file and then given its name in one step: only the named
        // ones are notifications, and a hidden one listed here may be gone before it is read (#726).
        let mut texts: Vec<String> = entries
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .is_some_and(|name| !name.to_string_lossy().starts_with('.'))
            })
            .map(|path| std::fs::read_to_string(path).unwrap())
            .collect();
        texts.sort();
        texts
    }

    /// Waits until a notification that contains `needle` is written, and returns it.
    pub(super) async fn notification_with(&self, needle: &str) -> String {
        let deadline = Instant::now() + PATIENCE;
        loop {
            if let Some(found) = self.notifications().into_iter().find(|text| text.contains(needle)) {
                return found;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for a notification with {needle:?}: {:?}",
                self.notifications()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// The lines of the activity log of task `n`.
    pub(super) fn activity(&self, n: u32) -> Vec<serde_json::Value> {
        let state = self.state();
        let found = state.find_task(&task(n)).unwrap();
        agent_runtime::history::Reader::open(&self.home.history_file())
            .unwrap()
            .team_records(found.team.id())
            .unwrap()
            .into_iter()
            .filter_map(|row| match row.record {
                agent_core::history::Record::Event(event) => match event.event {
                    agent_core::history::HistoryEvent::Controlled { action, by, tasks, .. }
                        if tasks.contains(&task(n)) =>
                    {
                        Some(serde_json::json!({"at": event.at, "kind":"control", "action":action,"by":by}))
                    }
                    _ => None,
                },
                _ => None,
            })
            .collect()
    }

    /// The questions file number `number` of task `n`.
    pub(super) fn questions_file(&self, n: u32, number: u32) -> PathBuf {
        self.home.questions_file(&task(n), self::n(number))
    }

    /// The questions file number `number` of task `n` as its run writes it, in the task's directory.
    pub(super) fn run_questions_file(&self, n: u32, number: u32) -> PathBuf {
        self.home.run_questions_file(&task(n), self::n(number))
    }

    /// Subscribes to the events of every team.
    pub(super) async fn subscribe(&self) -> Events {
        let (read, mut writer) = tokio::net::UnixStream::connect(self.home.socket_file())
            .await
            .unwrap()
            .into_split();
        let mut reader = tokio::io::BufReader::new(read);
        let line = Request::new(
            RequestId(1),
            Client::Cli,
            Command::Subscribe(SubscribeRequest { team: None }),
        )
        .to_line()
        .unwrap();
        crate::lines::write_line(&mut writer, &line).await.unwrap();
        // The answer to the subscription comes first.
        let first = crate::lines::read_line(&mut reader, 1 << 24).await.unwrap().unwrap();
        assert!(
            matches!(Frame::from_line(&first).unwrap(), Frame::Response(_)),
            "{first}"
        );
        Events {
            reader,
            _writer: writer,
        }
    }
}

/// The events of a subscription.
pub(super) struct Events {
    reader: tokio::io::BufReader<tokio::net::unix::OwnedReadHalf>,
    _writer: tokio::net::unix::OwnedWriteHalf,
}

impl Events {
    /// Reads events until `found` picks one out of them.
    pub(super) async fn until<T>(&mut self, what: &str, found: impl Fn(&Event) -> Option<T>) -> T {
        loop {
            let line = tokio::time::timeout(PATIENCE, crate::lines::read_line(&mut self.reader, 1 << 24))
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
                .unwrap()
                .unwrap_or_else(|| panic!("the connection ended while waiting for {what}"));
            if let Frame::Event(event) = Frame::from_line(&line).unwrap()
                && let Some(done) = found(&event)
            {
                return done;
            }
        }
    }
}

/// Captures `tracing` event fields during a daemon unit test.
#[derive(Clone, Default)]
pub(super) struct LogEvents(Arc<std::sync::Mutex<Vec<std::collections::BTreeMap<String, String>>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for LogEvents {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        #[derive(Default)]
        struct Fields(std::collections::BTreeMap<String, String>);
        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0.insert(field.name().to_owned(), format!("{value:?}"));
            }
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                self.0.insert(field.name().to_owned(), value.to_owned());
            }
        }
        let mut fields = Fields::default();
        event.record(&mut fields);
        self.0.lock().unwrap().push(fields.0);
    }
}

impl LogEvents {
    /// Returns captured events whose `event` field matches `name`.
    pub(super) fn named(&self, name: &str) -> Vec<std::collections::BTreeMap<String, String>> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|row| row.get("event").map(String::as_str) == Some(name))
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests;

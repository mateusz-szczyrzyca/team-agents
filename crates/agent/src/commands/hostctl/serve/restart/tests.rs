//! Unit tests of the wait for blockers of `agent hostctl restart`: the drain it asks of the daemon, the older daemon
//! that does not know the command, and the forced restart that asks for no drain.

use std::collections::BTreeMap;
use std::error::Error;
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_core::decide::restart::RestartBlocker;
use agent_core::hostctl::HostOutcome;
use agent_core::hostctl::{HOUR, HostConfig, NOTIFY_PER_HOUR, RateLimit, RestartMode};
use agent_core::protocol::{Command, Failure, FailureKind, Frame, Reply, Request, RequestId, Response, Versions};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tracing_subscriber::layer::SubscriberExt;

use super::super::{Service, Slot, StatusState, rebuild};
use super::restart_units;
use super::{restart_in_order, wait_for_blockers};
use crate::commands::hostctl::serve::tests::{service_with_wait, spawn_blocking_daemon};
use crate::fixtures::{at, task};

/// Errors from the in-process fake daemon of this test module.
type TestError = Box<dyn Error + Send + Sync>;

/// The structured fields of the events a test looks at, as the subscriber receives them.
#[derive(Clone, Default)]
struct Events(Arc<Mutex<Vec<BTreeMap<String, String>>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Events {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        /// The fields of one event.
        #[derive(Default)]
        struct Fields(BTreeMap<String, String>);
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

impl Events {
    /// The messages of the events seen so far.
    fn messages(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|fields| fields.get("message").cloned())
            .collect()
    }
}

/// The versions the fake daemon reports.
fn versions() -> Versions {
    Versions {
        agent: "1.2.3".to_owned(),
        agent_core: "1.2.4".to_owned(),
        agent_runtime: "1.2.5".to_owned(),
        agent_web: "1.2.6".to_owned(),
    }
}

/// A service whose daemon socket lives under `dir` and whose units are empty, so the tests reach the wait and the
/// daemon without running `systemctl`.
fn service(dir: &Path) -> Service {
    let home = dir.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let text = format!(
        "socket = {socket:?}\n\
         agents_home = {home:?}\n\
         units = [\"team-agents-daemon.service\"]\n\
         image = \"localhost/team-agents\"\n\
         build = [\"true\"]\n\
         notify = [\"true\"]\n\
         wait_minutes = 1\n\
         restarts_per_hour = 4\n\
         allow_force = false\n",
        socket = dir.join("service").join("hostctl.sock").to_string_lossy().into_owned(),
        home = home.to_string_lossy().into_owned(),
    );
    let config = HostConfig::from_toml_str(&text, None).unwrap();
    let restart = super::Settings::from_config(&config).unwrap();
    let rebuild = rebuild::Settings::from_config(&config);
    let mut service = Service {
        agents_home: home.clone(),
        daemon_socket: home.join("agent.sock"),
        log: dir.join("hostctl.log"),
        slot: Slot::new(),
        host_slot: Slot::new(),
        units: config.units().to_vec(),
        procfs: PathBuf::from("/proc"),
        sample: Duration::from_secs(1),
        disk_target: home,
        start: String::from("2027-01-01 12:00:00 UTC"),
        statuses: Mutex::new(StatusState::default()),
        notify: config.notify().to_vec(),
        restart,
        rebuild,
        stuck: rebuild::StuckUnit::default(),
        directory: dir.to_path_buf(),
        limit: Mutex::new(RateLimit::new(NOTIFY_PER_HOUR, HOUR)),
        refusal_notices: Mutex::new(RateLimit::new(super::super::RESTART_REFUSAL_NOTICES_PER_HOUR, HOUR)),
        outcome_notices: Mutex::new(RateLimit::new(super::super::RESTART_OUTCOME_NOTICES_PER_HOUR, HOUR)),
        files: AtomicU64::new(0),
    };
    service.restart.units.clear();
    service
}

/// The blocker of the member that runs in the fake team.
fn run_blocker() -> RestartBlocker {
    RestartBlocker::Run { task: task(2) }
}

/// How the fake daemon models the team of a test.
enum Mode {
    /// A member runs a run for `run_for`, then queues its next run in the chain, as the owner of a team does.
    Chain {
        /// When the running run ends.
        run_until: Instant,
        /// Whether a run is in progress.
        running: bool,
        /// Whether the next run of the chain is waiting for a free moment.
        queued: bool,
        /// Whether another run is queued when the running run ends.
        queue_next: bool,
        /// Whether the held queued run was noted in the events.
        held: bool,
    },
    /// A run in progress until `clears_at`.
    Blocker {
        /// What a restart check reports while it runs.
        blocker: RestartBlocker,
        /// When the blocker clears.
        clears_at: Instant,
    },
    /// No run is in progress.
    Clear,
}

impl Mode {
    /// A member whose running run ends after `run_for`.
    fn chain(run_for: Duration) -> Self {
        Self::Chain {
            run_until: Instant::now() + run_for,
            running: true,
            queued: false,
            queue_next: true,
            held: false,
        }
    }

    /// A blocker that clears after `clears_after`.
    fn blocker(blocker: RestartBlocker, clears_after: Duration) -> Self {
        Self::Blocker {
            blocker,
            clears_at: Instant::now() + clears_after,
        }
    }
}

/// The state of the fake daemon of one test.
struct FakeState {
    /// Whether it answers `drain_for_restart` like an older daemon that does not know the command.
    older: bool,
    /// The refusal it answers `drain_for_restart` with instead of the acknowledgement, when set.
    drain_refusal: Option<Failure>,
    /// The team it models.
    mode: Mode,
    /// When the drain lease ends, in the daemon's memory.
    drain_until: Option<Instant>,
    /// The lease seconds of every `drain_for_restart` it was asked for.
    drain_requests: Vec<u64>,
    /// The `restart_check` commands it answered.
    restart_checks: usize,
    /// What happened to the team, in order.
    events: Vec<&'static str>,
    /// Whether the daemon was restarted after the wait.
    restarted: bool,
}

impl FakeState {
    /// A fake daemon that models `mode`.
    fn new(mode: Mode) -> Self {
        Self {
            older: false,
            drain_refusal: None,
            mode,
            drain_until: None,
            drain_requests: Vec::new(),
            restart_checks: 0,
            events: Vec::new(),
            restarted: false,
        }
    }

    /// Whether the drain lease is still in force at `now`.
    fn draining(&self, now: Instant) -> bool {
        self.drain_until.is_some_and(|until| now < until)
    }

    /// Advances the fake team to `now`: a run that ended queues the next run, which starts unless a drain holds it.
    fn observe(&mut self, now: Instant) {
        let draining = self.draining(now);
        let mut ended = false;
        let mut held = false;
        let mut started = false;
        if let Mode::Chain {
            run_until,
            running,
            queued,
            queue_next,
            held: was_held,
        } = &mut self.mode
        {
            if *running && now >= *run_until {
                *running = false;
                ended = true;
                if *queue_next {
                    *queued = true;
                    *queue_next = false;
                }
            }
            if !*running && *queued {
                if draining {
                    if !*was_held {
                        *was_held = true;
                        held = true;
                    }
                } else {
                    *running = true;
                    *queued = false;
                    *run_until = now + Duration::from_secs(5);
                    started = true;
                }
            }
        }
        if ended {
            self.events.push("run ended");
        }
        if held {
            self.events.push("queued run held");
        }
        if started {
            self.events.push("run started");
        }
    }

    /// The blockers a restart check reports at `now`.
    fn blockers(&self, now: Instant) -> Vec<RestartBlocker> {
        match &self.mode {
            Mode::Chain { running: true, .. } => vec![run_blocker()],
            Mode::Blocker { blocker, clears_at } if now < *clears_at => vec![blocker.clone()],
            Mode::Chain { running: false, .. } | Mode::Clear | Mode::Blocker { .. } => Vec::new(),
        }
    }

    /// Answers one request of the daemon protocol.
    fn answer(&mut self, request: &Request) -> Result<Response, TestError> {
        let now = Instant::now();
        self.observe(now);
        match &request.command {
            Command::DrainForRestart { lease_seconds } => {
                self.drain_requests.push(*lease_seconds);
                if let Some(failure) = self.drain_refusal.clone() {
                    return Ok(Response::error(request.id, failure));
                }
                if self.older {
                    return Ok(Response::error(
                        RequestId(0),
                        Failure {
                            kind: FailureKind::Invalid,
                            message: "the line is not a valid request: send one JSON request per line".to_owned(),
                        },
                    ));
                }
                self.drain_until = Some(now + Duration::from_secs((*lease_seconds).min(120)));
                Ok(Response::ok(request.id, Reply::DrainForRestart { until: at(120) }))
            }
            Command::Status(_) => {
                if matches!(self.mode, Mode::Chain { .. }) && !self.restarted {
                    // A restart ends the drain: the lease lived in memory only. The new daemon starts queued work.
                    self.drain_until = None;
                    self.restarted = true;
                    self.events.push("daemon restarted");
                    self.observe(now);
                }
                let mut response = Response::ok(request.id, Reply::Teams { teams: vec![] });
                response.daemon_versions = Some(versions());
                Ok(response)
            }
            Command::RestartCheck => {
                self.restart_checks += 1;
                Ok(Response::ok(
                    request.id,
                    Reply::RestartCheck {
                        blockers: self.blockers(now),
                    },
                ))
            }
            other => Err(format!("the fake daemon was not asked for this command: {other:?}").into()),
        }
    }
}

/// Whether an I/O error says that the client left the connection: the connection ends, the daemon goes on serving.
fn client_is_gone(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
    )
}

/// Serves the control protocol on `listener` until the task is aborted.
async fn serve(listener: UnixListener, fake: Arc<Mutex<FakeState>>) -> Result<(), TestError> {
    loop {
        let (stream, _) = listener.accept().await?;
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        loop {
            let line = match lines.next_line().await {
                Ok(Some(line)) => line,
                Ok(None) => break,
                Err(error) if client_is_gone(&error) => break,
                Err(error) => return Err(error.into()),
            };
            let (request, format) = Request::from_line_negotiated(&line)
                .map_err(|error| format!("the fake daemon cannot read a request: {error}"))?;
            let response = fake.lock().unwrap().answer(&request)?;
            let text = Frame::Response(response).to_line_for(format)?;
            match writer.write_all(text.as_bytes()).await {
                Ok(()) => {}
                Err(error) if client_is_gone(&error) => break,
                Err(error) => return Err(error.into()),
            }
        }
    }
}

/// Stops the fake daemon and waits for it; only the cancellation that this stop causes is accepted.
async fn stop(server: JoinHandle<Result<(), TestError>>) -> Result<(), TestError> {
    server.abort();
    match server.await {
        Ok(result) => result,
        Err(error) if error.is_cancelled() => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// A waiting restart asks for a drain before each check. The member's running run ends and queues its next run; the
/// drain holds that run, the restart fires at the first check with no blocker, and the queued run starts only after
/// the restart ended the drain.
#[tokio::test(start_paused = true)]
async fn a_waiting_restart_fires_when_the_running_run_ends_and_starts_none_in_between() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let service = service(dir.path());
    let listener = UnixListener::bind(&service.daemon_socket)?;
    let fake = Arc::new(Mutex::new(FakeState::new(Mode::chain(Duration::from_secs(25)))));
    let server = tokio::spawn(serve(listener, Arc::clone(&fake)));
    let result =
        restart_in_order::<rebuild::MainWatch>(RestartMode::Wait, &service, None, service.restart.wait_deadline())
            .await;
    stop(server).await?;
    assert!(
        result.is_ok(),
        "the restart fires when the running run ends, not at the deadline"
    );
    let state = fake.lock().unwrap();
    assert_eq!(
        state.drain_requests,
        vec![60, 60, 60, 60],
        "a lease of 6 x RESTART_POLL is asked before each check"
    );
    assert_eq!(
        state.events,
        vec!["run ended", "queued run held", "daemon restarted", "run started"],
        "the queued run did not start between the end of the running run and the restart"
    );
    assert!(state.restarted, "the restart fired after the running run ended");
    Ok(())
}

/// An older daemon answers `drain_for_restart` with its unknown-command error; the wait logs that once for the request
/// and goes on asking the restart check as before.
#[tokio::test(start_paused = true)]
async fn an_older_daemon_without_drain_is_waited_for_as_before() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let service = service(dir.path());
    let listener = UnixListener::bind(&service.daemon_socket)?;
    let mut fake_state = FakeState::new(Mode::blocker(run_blocker(), Duration::from_secs(5)));
    fake_state.older = true;
    let fake = Arc::new(Mutex::new(fake_state));
    let server = tokio::spawn(serve(listener, Arc::clone(&fake)));
    let events = Events::default();
    let result = {
        let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));
        wait_for_blockers::<rebuild::MainWatch>(&service, None, service.restart.wait_deadline()).await
    };
    stop(server).await?;
    let waited = result.ok().expect("the wait ends when the blocker clears");
    assert_eq!(waited, None, "the older daemon answers the restart check");
    let state = fake.lock().unwrap();
    assert_eq!(
        state.drain_requests,
        vec![60, 60],
        "a drain is asked before each restart check"
    );
    assert_eq!(
        state.restart_checks, 2,
        "the wait checked the blocker again after the poll"
    );
    let messages = events.messages();
    let logged = messages
        .iter()
        .filter(|message| message.contains("does not know drain_for_restart"))
        .count();
    assert_eq!(logged, 1, "the older daemon is logged once per request: {messages:?}");
    Ok(())
}

/// A waiting restart asks for a drain, and a forced restart sends no drain at all.
#[tokio::test(start_paused = true)]
async fn a_force_restart_sends_no_drain() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let service = service(dir.path());
    let listener = UnixListener::bind(&service.daemon_socket)?;
    let fake = Arc::new(Mutex::new(FakeState::new(Mode::Clear)));
    let server = tokio::spawn(serve(listener, Arc::clone(&fake)));
    let waited =
        restart_in_order::<rebuild::MainWatch>(RestartMode::Wait, &service, None, service.restart.wait_deadline())
            .await;
    assert!(waited.is_ok(), "the waiting restart ends when nothing blocks");
    let waited_drains = fake.lock().unwrap().drain_requests.len();
    assert_eq!(
        waited_drains, 1,
        "a waiting restart asks for a drain before its restart check"
    );
    {
        let mut state = fake.lock().unwrap();
        state.drain_requests.clear();
        state.drain_until = None;
    }
    let forced =
        restart_in_order::<rebuild::MainWatch>(RestartMode::Force, &service, None, service.restart.wait_deadline())
            .await;
    stop(server).await?;
    assert!(forced.is_ok(), "a forced restart runs at once");
    let state = fake.lock().unwrap();
    assert!(
        state.drain_requests.is_empty(),
        "a forced restart sends no drain: {:?}",
        state.drain_requests
    );
    Ok(())
}

/// A daemon that refuses `drain_for_restart` with an internal failure (not an older daemon's unknown command) is logged
/// once for the wait, and the wait goes on asking the restart check as before.
#[tokio::test(start_paused = true)]
async fn a_refused_drain_is_logged_once_and_the_wait_goes_on() -> Result<(), TestError> {
    let dir = tempfile::tempdir()?;
    let service = service(dir.path());
    let listener = UnixListener::bind(&service.daemon_socket)?;
    let mut fake_state = FakeState::new(Mode::blocker(run_blocker(), Duration::from_secs(5)));
    fake_state.drain_refusal = Some(Failure {
        kind: FailureKind::Internal,
        message: "the owner is busy with a merge".to_owned(),
    });
    let fake = Arc::new(Mutex::new(fake_state));
    let server = tokio::spawn(serve(listener, Arc::clone(&fake)));
    let events = Events::default();
    let result = {
        let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));
        wait_for_blockers::<rebuild::MainWatch>(&service, None, service.restart.wait_deadline()).await
    };
    stop(server).await?;
    let waited = result.ok().expect("the wait ends when the blocker clears");
    assert_eq!(waited, None, "the refused drain does not stop the restart check");
    let state = fake.lock().unwrap();
    assert_eq!(
        state.drain_requests,
        vec![60, 60],
        "a drain is asked before each restart check"
    );
    assert_eq!(
        state.restart_checks, 2,
        "the wait checked the blocker again after the poll"
    );
    let messages = events.messages();
    let logged = messages
        .iter()
        .filter(|message| message.contains("did not take drain_for_restart"))
        .count();
    assert_eq!(logged, 1, "the refusal is logged once for the request: {messages:?}");
    Ok(())
}

/// A plain restart takes its own deadline from the configured wait, not one shared with another pass.
#[tokio::test(start_paused = true)]
async fn a_plain_restart_takes_its_own_deadline() {
    let dir = tempfile::tempdir().expect("temp dir");
    let service = service_with_wait(dir.path(), 1);
    let daemon = spawn_blocking_daemon(&service.daemon_socket);
    let start = tokio::time::Instant::now();
    let reply = restart_units(RestartMode::Wait, &service).await;
    let elapsed = start.elapsed();
    daemon.abort();
    assert_eq!(reply.outcome, HostOutcome::Refused, "{}", reply.text);
    assert!(reply.text.contains("still blocked after 1 minutes"), "{}", reply.text);
    assert_eq!(
        elapsed,
        Duration::from_secs(60),
        "the restart waits its own wait_minutes from now"
    );
}

use super::*;
use agent_core::cli::{McpServerKind, RunMode};
use agent_core::config::{AbsolutePath, CliArgs, CommandLine, SandboxMode};
use agent_runtime::{run::RunJob, store::Home};
use tokio::io::AsyncReadExt;
use tokio::net::UnixStream;
use tracing_subscriber::prelude::*;

#[derive(Clone, Default)]
struct Events(std::sync::Arc<std::sync::Mutex<Vec<BTreeMap<String, String>>>>);
impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Events {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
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
fn job(root: &Path) -> RunJob {
    RunJob {
        sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
        task: "task-20261210-100000-t1t1".parse().unwrap(),
        run: "run-20261210-100001-r1r1".parse().unwrap(),
        cli: agent_core::kinds::CliKind::Claude,
        model: None,
        extra_args: CliArgs::try_from(Vec::<String>::new()).unwrap(),
        mode: RunMode::New {
            session_id: "host-failure-session".parse().unwrap(),
        },
        prompt: "Check the bus".to_owned(),
        working_dir: root.to_str().unwrap().parse().unwrap(),
        identity: agent_runtime::git::CommitIdentity::new(
            "test (agent)".to_owned(),
            "agents@example.com".to_owned(),
            None,
        ),
        mcp_servers: BTreeMap::from([(
            McpServerKind::Agentbus,
            CommandLine::try_from(vec!["agentbus".to_owned(), "serve".to_owned()]).unwrap(),
        )]),
        context: None,
        output: None,
    }
}
#[tokio::test]
async fn missing_protected_identity_has_no_host_logs_failure_and_keeps_unavailable_relay() {
    let root = tempfile::tempdir().unwrap();
    let absolute: AbsolutePath = root.path().to_str().unwrap().parse().unwrap();
    let home = Home::new(&absolute);
    let mut job = job(&home.worktrees_dir().join("example/task"));
    let prepared = Ok(Prepared {
        inputs: Inputs {
            program: "/usr/bin/cat".into(),
            environment: BTreeMap::new(),
        },
        programs: super::super::bus_security::programs::BusPrograms {
            agent: "/usr/bin/agent".into(),
            git: "/usr/bin/git".into(),
            setsid: "/usr/bin/setsid".into(),
        },
    });
    let events = Events::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));
    let host = launch(
        &mut job,
        SandboxMode::Full,
        &prepared,
        &home,
        &CancellationToken::new(),
        &std::sync::Mutex::default(),
    )
    .await
    .unwrap();
    assert!(host.is_none());
    let socket = socket_path(home.root(), job.task.as_str()).unwrap();
    assert!(!socket.exists());
    assert_eq!(
        job.mcp_servers[&McpServerKind::Agentbus].args().as_slice(),
        ["_bus-relay", socket.to_str().unwrap()]
    );
    let events = events.0.lock().unwrap();
    assert!(
        events
            .iter()
            .any(|e| e.get("event").is_some_and(|s| s == "bus_host_failed")
                && e.contains_key("task")
                && e.contains_key("run")
                && e.contains_key("socket")
                && e.contains_key("error")
                && e.get("message")
                    .is_some_and(|s| s.contains("the bus of this run is not available"))),
        "{events:?}"
    );
}
#[tokio::test]
async fn oversized_socket_fails_the_start_and_off_keeps_original_process_spec() {
    let absolute: AbsolutePath = format!("/{}", "x".repeat(108)).parse().unwrap();
    let home = Home::new(&absolute);
    let mut job = job(Path::new("/work/task"));
    let original = job.mcp_servers.clone();
    let prepared = Err(HostError::File(std::io::Error::other("not prepared")));
    assert!(
        launch(
            &mut job,
            SandboxMode::Off,
            &prepared,
            &home,
            &CancellationToken::new(),
            &std::sync::Mutex::default(),
        )
        .await
        .unwrap()
        .is_none()
    );
    assert_eq!(job.mcp_servers, original);
    let Err(error) = launch(
        &mut job,
        SandboxMode::Writes,
        &prepared,
        &home,
        &CancellationToken::new(),
        &std::sync::Mutex::default(),
    )
    .await
    else {
        panic!("long socket path accepted");
    };
    assert!(agent_runtime::process::error_chain(&error).contains("exceeds 107 bytes"));
}

#[tokio::test]
async fn a_bus_process_that_cannot_start_is_a_failed_bus_of_its_run() {
    // The bus binary is missing: the first client gets no answer, the listener ends with an error, and the run's
    // settlement must see a failed bus so that the human is told instead of the run being retried silently.
    let root = tempfile::tempdir().unwrap();
    let absolute: AbsolutePath = root.path().to_str().unwrap().parse().unwrap();
    let home = Home::new(&absolute);
    let job = job(&home.worktrees_dir().join("example/task"));
    let socket = socket_path(home.root(), job.task.as_str()).unwrap();
    let inputs = Inputs {
        program: "/nonexistent/agentbus".into(),
        environment: BTreeMap::new(),
    };
    let host = Host::bind(inputs, &socket, vec![], CancellationToken::new()).unwrap();
    let failures = std::sync::Mutex::default();
    let mut client = UnixStream::connect(&socket).await.unwrap();
    let mut answer = Vec::new();
    tokio::time::timeout(std::time::Duration::from_secs(5), client.read_to_end(&mut answer))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(answer, Vec::<u8>::new());
    finish(Some(host), &job, &home, &failures).await;
    assert!(failed_in_run(&failures, &job.task));
}

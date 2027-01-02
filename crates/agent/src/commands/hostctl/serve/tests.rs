//! Unit tests of the single-flight slot of `agent hostctl serve`.

use agent_core::hostctl::{
    HOUR, HostConfig, HostOutcome, HostReply, HostRequest, HostVerb, NOTIFY_PER_HOUR, RateLimit,
};

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use super::SampleValueError;
use super::{Service, Slot, StatusSignature, carry_out, clone_notice, sample_window};

#[test]
fn a_second_request_is_refused_with_the_verb_that_runs() {
    let slot = Slot::new();
    let _guard = slot
        .try_take(HostVerb::Status)
        .expect("a free slot takes the first request");
    assert_eq!(slot.try_take(HostVerb::Notify).err(), Some(HostVerb::Status));
}

#[test]
fn the_slot_is_free_again_when_the_running_request_ends() {
    let slot = Slot::new();
    let guard = slot.try_take(HostVerb::Status).ok();
    drop(guard);
    slot.try_take(HostVerb::Notify).expect("the slot is free again");
}

/// The configuration of a hostctl.toml written before the origin was pinned: it has the removed `clone` key.
const OLD_FILE: &str = include_str!("../../../../../agent-core/tests/fixtures/hostctl-clone-without-origin.toml");

#[test]
fn the_start_notice_names_the_removed_clone_key_when_the_file_has_it() {
    let config = HostConfig::from_toml_str(OLD_FILE, Some(Path::new("/run/user/1000"))).expect("the old file is read");

    let notice = clone_notice(&config);

    assert!(
        notice
            .as_deref()
            .is_some_and(|text| text.contains("clone") && text.contains("origin")),
        "the notice says the clone key is no longer used and names the origin; got {notice:?}"
    );
}

#[test]
fn there_is_no_start_notice_when_the_file_has_no_clone_key() {
    let text = OLD_FILE.replace("clone = \"/home/you/team-agents\"\n", "");
    let config = HostConfig::from_toml_str(&text, Some(Path::new("/run/user/1000"))).expect("the file is read");

    assert_eq!(clone_notice(&config), None);
}

#[test]
fn the_sample_window_is_whole_seconds_or_the_default() {
    assert_eq!(sample_window(None).expect("unset means the default"), None);
    assert_eq!(
        sample_window(Some(OsStr::new("0"))).expect("0 is a whole count"),
        Some(Duration::from_secs(0))
    );
    let err = sample_window(Some(OsStr::new("soon"))).expect_err("soon is not a count");
    assert!(err.to_string().contains("soon"), "{err}");
    assert!(err.to_string().contains("AGENT_HOSTCTL_SAMPLE_SECONDS"), "{err}");
}

#[test]
fn the_sample_window_keeps_its_parse_cause_and_names_the_text_loss() {
    // Overflow and invalid digits keep the parser's cause, which the message does not repeat.
    let overflow = sample_window(Some(OsStr::new("99999999999999999999999"))).expect_err("overflow");
    assert!(matches!(&overflow, SampleValueError::NotCount { value, source: _ } if value == "99999999999999999999999"));
    let digits = sample_window(Some(OsStr::new("0x10"))).expect_err("invalid digits");
    assert!(matches!(&digits, SampleValueError::NotCount { value, source: _ } if value == "0x10"));
    let other = sample_window(Some(OsStr::new("soon"))).expect_err("still not a count");
    assert!(matches!(&other, SampleValueError::NotCount { value, source: _ } if value == "soon"));
    // A value that is no text is its own cause, not a failed count.
    let lost = sample_window(Some(OsStr::from_bytes(b"\xff\xfe"))).expect_err("bytes that are not text");
    assert!(matches!(&lost, SampleValueError::NotText { value } if value.starts_with('\u{fffd}')));
    assert!(lost.to_string().contains("is not text"), "{lost}");
}

/// A service whose daemon socket and files live under `dir`, for one verb without a running service loop.
fn service(dir: &Path) -> Service {
    let home = dir.join("home");
    std::fs::create_dir_all(&home).expect("create home");
    let text = format!(
        "socket = {socket:?}\n\
         agents_home = {home:?}\n\
         units = [\"team-agents-daemon.service\"]\n\
         image = \"localhost/team-agents\"\n\
         build = [\"true\"]\n\
         notify = [\"true\"]\n\
         wait_minutes = 240\n\
         restarts_per_hour = 4\n\
         allow_force = false\n",
        socket = dir.join("service").join("hostctl.sock").to_string_lossy().into_owned(),
        home = home.to_string_lossy().into_owned(),
    );
    let config = HostConfig::from_toml_str(&text, None).expect("valid hostctl configuration");
    let restart = super::restart::Settings::from_config(&config).expect("valid restart settings");
    let rebuild = super::rebuild::Settings::from_config(&config);
    Service {
        agents_home: home.clone(),
        daemon_socket: home.join("agent.sock"),
        log: dir.join("hostctl.log"),
        slot: Slot::new(),
        host_slot: Slot::new(),
        units: config.units().to_vec(),
        image: config.image().to_owned(),
        origin: config.origin().map(str::to_owned),
        test_lock: dir.join("no-test-lock"),
        sizes: agent_runtime::host_facts::SizesCache::new(),
        procfs: PathBuf::from("/proc"),
        sample: std::time::Duration::from_secs(1),
        disk_target: home.clone(),
        start: String::from("2027-01-01 12:00:00 UTC"),
        statuses: Mutex::new(super::StatusState::default()),
        notify: config.notify().to_vec(),
        restart,
        rebuild,
        stuck: super::rebuild::StuckUnit::default(),
        directory: dir.to_path_buf(),
        limit: Mutex::new(RateLimit::new(NOTIFY_PER_HOUR, HOUR)),
        refusal_notices: Mutex::new(RateLimit::new(super::RESTART_REFUSAL_NOTICES_PER_HOUR, HOUR)),
        outcome_notices: Mutex::new(RateLimit::new(super::RESTART_OUTCOME_NOTICES_PER_HOUR, HOUR)),
        files: AtomicU64::new(0),
    }
}

/// A service like [`service`] with the given wait for the blockers, for one verb without a running service loop.
pub(super) fn service_with_wait(dir: &Path, wait_minutes: u32) -> Service {
    let home = dir.join("home");
    std::fs::create_dir_all(&home).expect("create home");
    let text = format!(
        "socket = {socket:?}\n\
         agents_home = {home:?}\n\
         units = [\"team-agents-daemon.service\"]\n\
         image = \"localhost/team-agents\"\n\
         build = [\"true\"]\n\
         notify = [\"true\"]\n\
         wait_minutes = {wait_minutes}\n\
         restarts_per_hour = 4\n\
         allow_force = false\n",
        socket = dir.join("service").join("hostctl.sock").to_string_lossy().into_owned(),
        home = home.to_string_lossy().into_owned(),
    );
    let config = HostConfig::from_toml_str(&text, None).expect("valid hostctl configuration");
    let restart = super::restart::Settings::from_config(&config).expect("valid restart settings");
    let rebuild = super::rebuild::Settings::from_config(&config);
    Service {
        agents_home: home.clone(),
        daemon_socket: home.join("agent.sock"),
        log: dir.join("hostctl.log"),
        slot: Slot::new(),
        host_slot: Slot::new(),
        units: config.units().to_vec(),
        image: config.image().to_owned(),
        origin: config.origin().map(str::to_owned),
        test_lock: dir.join("no-test-lock"),
        sizes: agent_runtime::host_facts::SizesCache::new(),
        procfs: PathBuf::from("/proc"),
        sample: std::time::Duration::from_secs(1),
        disk_target: home.clone(),
        start: String::from("2027-01-01 12:00:00 UTC"),
        statuses: Mutex::new(super::StatusState::default()),
        notify: config.notify().to_vec(),
        restart,
        rebuild,
        stuck: super::rebuild::StuckUnit::default(),
        directory: dir.to_path_buf(),
        limit: Mutex::new(RateLimit::new(NOTIFY_PER_HOUR, HOUR)),
        refusal_notices: Mutex::new(RateLimit::new(super::RESTART_REFUSAL_NOTICES_PER_HOUR, HOUR)),
        outcome_notices: Mutex::new(RateLimit::new(super::RESTART_OUTCOME_NOTICES_PER_HOUR, HOUR)),
        files: AtomicU64::new(0),
    }
}

/// The task of the run that blocks a restart in the unit tests.
const BLOCKING_TASK: &str = "task-20261111-153001-k3x9";

/// Serves the control protocol on `socket` for a unit test: every restart check reports a run of [`BLOCKING_TASK`],
/// so the blockers never clear, until the returned task is aborted.
pub(super) fn spawn_blocking_daemon(socket: &Path) -> tokio::task::JoinHandle<()> {
    use agent_core::decide::restart::RestartBlocker;
    use agent_core::protocol::{Command, Frame, Reply, Request, Response};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let listener = tokio::net::UnixListener::bind(socket).expect("bind the fake daemon socket");
    let blocker = RestartBlocker::Run {
        task: BLOCKING_TASK.parse().expect("valid task id"),
    };
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.expect("accept a restart check");
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            let Some(line) = lines.next_line().await.expect("read the request") else {
                continue;
            };
            let (request, format) = Request::from_line_negotiated(&line).expect("read the request");
            let reply = match &request.command {
                Command::RestartCheck => Reply::RestartCheck {
                    blockers: vec![blocker.clone()],
                },
                Command::DrainForRestart { .. } => Reply::DrainForRestart {
                    until: agent_core::state::Timestamp::EPOCH,
                },
                other => panic!("the fake daemon was not asked for this command: {other:?}"),
            };
            let response = Response::ok(request.id, reply);
            let text = Frame::Response(response).to_line_for(format).expect("encode the reply");
            writer.write_all(text.as_bytes()).await.expect("write the reply");
        }
    })
}

/// The status verb answers a daemon that never answers as done, with the busy text.
#[tokio::test(start_paused = true)]
async fn the_status_verb_answers_a_busy_daemon_as_done() {
    let dir = tempfile::tempdir().expect("temp dir");
    let service = service(dir.path());
    let listener = tokio::net::UnixListener::bind(&service.daemon_socket).expect("bind daemon socket");
    let holder = tokio::spawn(async move {
        let (_stream, _) = listener.accept().await.expect("accept");
        std::future::pending::<()>().await;
    });
    let request = HostRequest::Status {
        from: "tester".to_owned(),
    };
    let carried = carry_out(&request, &service).await;
    holder.abort();
    assert_eq!(carried.reply.outcome, HostOutcome::Done);
    assert!(
        carried.reply.text.starts_with("daemon is alive but busy at"),
        "{:?}",
        carried.reply.text
    );
}

#[test]
fn a_status_signature_compares_the_outcome_and_only_the_first_text_line() {
    let first = HostReply {
        outcome: HostOutcome::Failed,
        text: "first line\nsecond".to_owned(),
    };
    let same = HostReply {
        outcome: HostOutcome::Failed,
        text: "first line\nother".to_owned(),
    };
    let changed_line = HostReply {
        outcome: HostOutcome::Failed,
        text: "another line\nsecond".to_owned(),
    };
    let changed_outcome = HostReply {
        outcome: HostOutcome::Done,
        text: "first line\nsecond".to_owned(),
    };
    assert_eq!(StatusSignature::of(&first), StatusSignature::of(&same));
    assert_ne!(StatusSignature::of(&first), StatusSignature::of(&changed_line));
    assert_ne!(StatusSignature::of(&first), StatusSignature::of(&changed_outcome));
}

#[test]
fn a_host_of_readable_process_facts_alone_is_done() {
    let unreadable = Result::<agent_core::hostctl::LoadFacts, String>::Err("cannot read loadavg".to_owned());
    let mut facts = agent_core::hostctl::HostFacts {
        load: unreadable,
        cpu: Err("cannot read stat".to_owned()),
        memory: Err("cannot read meminfo".to_owned()),
        disk: Err("cannot statvfs".to_owned()),
        services: Ok(vec!["u.service unknown since - (cannot run systemctl show)".to_owned()]),
        top: Ok(agent_core::hostctl::TopProcesses {
            cpu: vec![],
            disk: vec![],
            unreadable: 1,
        }),
    };
    // The process rankings were read, so the report still names something of the host.
    assert_eq!(
        super::host::host_outcome(&facts, super::host::ServiceFactsRead::Unreadable),
        HostOutcome::Done
    );
    // Unreadable process facts too: nothing of the host could be read.
    facts.top = Err("cannot scan the processes".to_owned());
    assert_eq!(
        super::host::host_outcome(&facts, super::host::ServiceFactsRead::Unreadable),
        HostOutcome::Failed
    );
    // A services section that was read counts as readable: the outcome is `Done` again.
    assert_eq!(
        super::host::host_outcome(&facts, super::host::ServiceFactsRead::Read),
        HostOutcome::Done
    );
}

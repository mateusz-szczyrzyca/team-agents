//! The daemon carries authoritative investigation metadata into the run job.
use super::fixture::{Daemon, pair_state};
use crate::fixtures::{investigator, task, team_id};
use agent_core::kinds::{CliKind, Role};
use agent_core::state::Member;
use agent_runtime::run::{RunJob, SandboxProfile};
use std::os::unix::fs::PermissionsExt;

#[tokio::test]
async fn the_daemon_selects_only_a_strict_codex_split_reader() {
    let dir = tempfile::tempdir().unwrap();
    let bus = dir.path().join("agentbus");
    std::fs::write(&bus, "#!/bin/sh\nset -eu\nroot=$(dirname \"$0\")\ncase \"$1\" in\ninv-list) printf '#1 running\\n';;\ninv-get) cat \"$root/request.json\";;\n*) exit 1;;\nesac\n").unwrap();
    std::fs::set_permissions(&bus, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut state = pair_state();
    state
        .add_reviewer(
            &team_id(0),
            Member::new(task(3), investigator("inv-1")).with_role(Role::Investigator),
        )
        .unwrap();
    for (level, kind, cli, number, expected) in [
        ("strict", "split", CliKind::Codex, 3, SandboxProfile::Reader),
        ("strict", "conflict", CliKind::Codex, 3, SandboxProfile::Standard),
        ("strict", "question", CliKind::Codex, 3, SandboxProfile::Standard),
        ("strict", "split", CliKind::Claude, 3, SandboxProfile::Standard),
        ("strict", "split", CliKind::Codex, 1, SandboxProfile::Standard),
        ("normal", "split", CliKind::Codex, 3, SandboxProfile::Standard),
    ] {
        let daemon = Daemon::new(&state, Some(&bus));
        daemon.append_config(&format!(
            "\n[sandbox]\nmode = \"full\"\n[security]\nlevel = \"{level}\"\n"
        ));
        std::fs::write(
            dir.path().join("request.json"),
            serde_json::to_vec(&serde_json::json!({
                "id":1,"from_agent":"claude-1","from_task":task(1),"branch":"main","question":"help",
                "status":"running","inv_task":task(3),"kind":kind,"item":"1.1","file":dir.path().join("answer.md")
            }))
            .unwrap(),
        )
        .unwrap();
        let (owner, _sinks) = daemon.bare_owner().await;
        let mut job = RunJob {
            sandbox_profile: SandboxProfile::Standard,
            task: task(number),
            run: "run-20261226-010000-abcd".parse().unwrap(),
            cli,
            model: None,
            extra_args: agent_core::config::CliArgs::default(),
            mode: agent_core::cli::RunMode::New {
                session_id: "reader-session".parse().unwrap(),
            },
            prompt: String::new(),
            working_dir: dir.path().to_str().unwrap().parse().unwrap(),
            identity: agent_runtime::git::CommitIdentity::new(
                "reader".to_owned(),
                "reader@example.com".to_owned(),
                None,
            ),
            mcp_servers: std::collections::BTreeMap::default(),
            context: None,
            output: None,
        };
        owner.select_run_profile(&task(number), &mut job).await.unwrap();
        assert_eq!(job.sandbox_profile, expected, "{level} {kind} {cli:?} task {number}");
    }
}

#[tokio::test]
async fn strict_profile_notes_preserve_the_daemon_selection() {
    let dir = tempfile::tempdir().unwrap();
    let bus = dir.path().join("agentbus");
    std::fs::write(&bus, "#!/bin/sh\nset -eu\nroot=$(dirname \"$0\")\ncase \"$1\" in\ninv-list) printf '#1 running\\n';;\ninv-get) cat \"$root/request.json\";;\n*) exit 1;;\nesac\n").unwrap();
    std::fs::set_permissions(&bus, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut state = pair_state();
    state
        .add_reviewer(
            &team_id(0),
            Member::new(task(3), investigator("inv-1")).with_role(Role::Investigator),
        )
        .unwrap();
    for (level, kind, cli, number, expected) in [
        ("strict", "split", CliKind::Codex, 3, SandboxProfile::Reader),
        ("strict", "conflict", CliKind::Codex, 3, SandboxProfile::Standard),
        ("strict", "question", CliKind::Codex, 3, SandboxProfile::Standard),
        ("strict", "split", CliKind::Claude, 3, SandboxProfile::Standard),
        ("strict", "split", CliKind::Codex, 1, SandboxProfile::Standard),
        ("normal", "split", CliKind::Codex, 3, SandboxProfile::Standard),
    ] {
        let daemon = Daemon::new(&state, Some(&bus));
        daemon.append_config(&format!(
            "\n[sandbox]\nmode = \"full\"\n[security]\nlevel = \"{level}\"\n"
        ));
        std::fs::write(
            dir.path().join("request.json"),
            serde_json::to_vec(&serde_json::json!({
                "id":1,"from_agent":"claude-1","from_task":task(1),"branch":"main","question":"help",
                "status":"running","inv_task":task(3),"kind":kind,"item":"1.1","file":dir.path().join("answer.md")
            }))
            .unwrap(),
        )
        .unwrap();
        let (owner, _sinks) = daemon.bare_owner().await;
        let mut job = RunJob {
            sandbox_profile: SandboxProfile::Standard,
            task: task(number),
            run: "run-20261226-010000-abcd".parse().unwrap(),
            cli,
            model: None,
            extra_args: agent_core::config::CliArgs::default(),
            mode: agent_core::cli::RunMode::New {
                session_id: "reader-session".parse().unwrap(),
            },
            prompt: String::new(),
            working_dir: dir.path().to_str().unwrap().parse().unwrap(),
            identity: agent_runtime::git::CommitIdentity::new(
                "reader".to_owned(),
                "reader@example.com".to_owned(),
                None,
            ),
            mcp_servers: std::collections::BTreeMap::default(),
            context: None,
            output: None,
        };
        owner.select_run_profile(&task(number), &mut job).await.unwrap();
        let note = owner
            .parts
            .store
            .home()
            .records_dir(&job.task)
            .join("runs")
            .join(job.run.as_str())
            .join("strict-profile");
        let actual = match std::fs::read_to_string(note) {
            Ok(text) => Some(text),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => panic!("read profile: {error}"),
        };
        let expected = if level == "strict" && kind == "split" && number == 3 {
            Some(match expected {
                SandboxProfile::Reader => "strict: reader\n".to_owned(),
                SandboxProfile::Standard => format!("strict: not reader ({})\n", cli.as_str()),
            })
        } else {
            None
        };
        assert_eq!(actual, expected, "{level} {kind} {cli:?} task {number}");
    }
}

#[tokio::test]
async fn a_strict_note_that_cannot_be_written_is_a_start_problem() {
    let dir = tempfile::tempdir().unwrap();
    let bus = dir.path().join("agentbus");
    std::fs::write(&bus, "#!/bin/sh\nset -eu\nroot=$(dirname \"$0\")\ncase \"$1\" in\ninv-list) printf '#1 running\\n';;\ninv-get) cat \"$root/request.json\";;\n*) exit 1;;\nesac\n").unwrap();
    std::fs::set_permissions(&bus, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut state = pair_state();
    state
        .add_reviewer(
            &team_id(0),
            Member::new(task(3), investigator("inv-1")).with_role(Role::Investigator),
        )
        .unwrap();
    let daemon = Daemon::new(&state, Some(&bus));
    daemon.append_config("\n[sandbox]\nmode = \"full\"\n[security]\nlevel = \"strict\"\n");
    std::fs::write(
        dir.path().join("request.json"),
        serde_json::to_vec(&serde_json::json!({
            "id":1,"from_agent":"claude-1","from_task":task(1),"branch":"main","question":"help",
            "status":"running","inv_task":task(3),"kind":"split","item":"1.1","file":dir.path().join("answer.md")
        }))
        .unwrap(),
    )
    .unwrap();
    let (owner, _sinks) = daemon.bare_owner().await;
    // A file where the run's records directory must be makes the note impossible to write.
    let runs = owner.parts.store.home().records_dir(&task(3)).join("runs");
    std::fs::create_dir_all(runs.parent().unwrap()).unwrap();
    std::fs::write(&runs, "not a directory").unwrap();
    let mut job = RunJob {
        sandbox_profile: SandboxProfile::Standard,
        task: task(3),
        run: "run-20261226-010000-abcd".parse().unwrap(),
        cli: CliKind::Codex,
        model: None,
        extra_args: agent_core::config::CliArgs::default(),
        mode: agent_core::cli::RunMode::New {
            session_id: "reader-session".parse().unwrap(),
        },
        prompt: String::new(),
        working_dir: dir.path().to_str().unwrap().parse().unwrap(),
        identity: agent_runtime::git::CommitIdentity::new("reader".to_owned(), "reader@example.com".to_owned(), None),
        mcp_servers: std::collections::BTreeMap::default(),
        context: None,
        output: None,
    };
    let err = owner
        .select_run_profile(&task(3), &mut job)
        .await
        .expect_err("the note cannot be written");
    assert!(matches!(err, super::OwnerError::StrictProfile(_)), "{err:?}");
}

#[tokio::test]
async fn a_strict_start_whose_note_cannot_be_written_fails_only_its_task() {
    let dir = tempfile::tempdir().unwrap();
    let bus = dir.path().join("agentbus");
    std::fs::write(&bus, "#!/bin/sh\nset -eu\nroot=$(dirname \"$0\")\ncase \"$1\" in\ninv-list) printf '#1 running\\n';;\ninv-get) cat \"$root/request.json\";;\n*) exit 1;;\nesac\n").unwrap();
    std::fs::set_permissions(&bus, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut state = pair_state();
    state
        .add_reviewer(
            &team_id(0),
            Member::new(task(3), investigator("inv-1")).with_role(Role::Investigator),
        )
        .unwrap();
    let daemon = Daemon::new(&state, Some(&bus));
    daemon.append_config("\n[sandbox]\nmode = \"full\"\n[security]\nlevel = \"strict\"\n");
    daemon.scenario(3, "done");
    std::fs::write(
        dir.path().join("request.json"),
        serde_json::to_vec(&serde_json::json!({
            "id":1,"from_agent":"claude-1","from_task":task(1),"branch":"main","question":"help",
            "status":"running","inv_task":task(3),"kind":"split","item":"1.1","file":dir.path().join("answer.md")
        }))
        .unwrap(),
    )
    .unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    // A file where the run's records directory must be makes the strict note impossible to write.
    let runs = owner.parts.store.home().records_dir(&task(3)).join("runs");
    std::fs::create_dir_all(runs.parent().unwrap()).unwrap();
    std::fs::write(&runs, "not a directory").unwrap();

    let started = owner.start(task(3)).await;

    assert!(
        started.is_ok(),
        "a note that cannot be written must not stop the owner: {started:?}"
    );
    let found = owner.parts.state.find_task(&task(3)).expect("task 3 is in the state");
    assert_eq!(found.member.status(), agent_core::status::TaskStatus::Failed);
    assert_eq!(found.member.runs().len(), 0);
}

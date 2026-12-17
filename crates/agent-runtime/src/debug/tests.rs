//! Diagnostic collection contracts at the runtime boundary.
use super::*;
use crate::control_tokens::{acquire_run_token_lock, write_run_token};
use agent_core::config::AbsolutePath;
use agent_core::state::{Crew, Member, MergeMode, Participant, State, TaskListText, Team, Timestamp};
use std::os::unix::fs::{MetadataExt, PermissionsExt};

fn fixture() -> (tempfile::TempDir, Home, DebugArgs) {
    let dir = tempfile::tempdir().unwrap();
    let absolute = AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap();
    let home = Home::new(&absolute);
    let task = "task-20261117-120000-a1b2".parse().unwrap();
    let team: TeamId = "team-20261117-120000-a1b2".parse().unwrap();
    let member = Member::new(task, Participant::Normal("codex-1".parse().unwrap()));
    let mut state = State::new();
    state
        .insert_team(Team::new(
            team.clone(),
            "example".parse().unwrap(),
            "2026-11-17T12:00:00Z".parse().unwrap(),
            MergeMode::Autopilot,
            TaskListText::new("Build.\n\n1. Feature\n[ ] 1.1 Work\n".to_owned()).unwrap(),
            Crew::solo(member).unwrap(),
        ))
        .unwrap();
    std::fs::write(home.state_file(), state.to_json().unwrap()).unwrap();
    std::fs::write(home.secrets_file(), "github_token = \"test-confidential-λ\"\n").unwrap();
    std::fs::set_permissions(home.secrets_file(), std::fs::Permissions::from_mode(0o600)).unwrap();
    (
        dir,
        home,
        DebugArgs {
            target: DebugTarget::Team(team),
            out: None,
            stale_minutes: None,
            daemon_log: None,
        },
    )
}

#[test]
fn collects_offline_team_without_mutating_state_and_redacts_raw_bytes() {
    let (_dir, home, args) = fixture();
    let task = "task-20261117-120000-a1b2".parse().unwrap();
    std::fs::create_dir_all(home.task_dir(&task)).unwrap();
    std::fs::write(home.task_dir(&task).join("prompt.md"), "test-confidential-λ prompt").unwrap();
    let before = std::fs::read(home.state_file()).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let result = runtime.block_on(execute_debug(
        &home,
        args,
        Some(Err("daemon does not answer".to_owned())),
        &mut Vec::new(),
    ));
    assert!(matches!(result, Ok(DebugResult { .. })), "{result:?}");
    let result = result.unwrap();
    assert_eq!(std::fs::read(home.state_file()).unwrap(), before);
    assert_eq!(
        std::fs::read(result.bundle_dir.join("tasks").join(task.as_str()).join("prompt.md")).unwrap(),
        "<cut> prompt".as_bytes()
    );
    let summary = std::fs::read_to_string(result.summary_path).unwrap();
    assert!(summary.contains("daemon does not answer"), "{summary}");
    assert!(!summary.contains("Not collected in this version."), "{summary}");
}

#[test]
fn retries_oversized_required_presentation_without_losing_full_facts() {
    use agent_core::debug_summary::{MachineSummary, SummaryInput, TeamSummaryFacts, UnreadablePartSummary};
    let input = SummaryInput {
        collected_at: "2026-11-17T12:00:00Z".parse::<Timestamp>().unwrap(),
        anomalies: vec![],
        daemon: None,
        command_version: String::new(),
        team: TeamSummaryFacts {
            id: "team-20261117-120000-a1b2".parse().unwrap(),
            repo: "example".parse().unwrap(),
            items: vec![],
            rounds: vec![],
        },
        tasks: vec![],
        git: vec![],
        gate: vec![],
        history_tail: None,
        daemon_log_lines: None,
        bus_messages: vec![],
        notifications: vec![],
        configuration: None,
        secret_keys: vec![],
        machine: MachineSummary {
            load_avg: None,
            memory_total_bytes: None,
            memory_available_bytes: None,
            swap_total_bytes: None,
            swap_free_bytes: None,
            home_fs: None,
            temp_fs: None,
            daemon_descendants: vec![],
            daemon_descendant_pids: vec![],
            tasks_dir_bytes: None,
            worktrees_dir_bytes: None,
        },
        unreadable_parts: vec![UnreadablePartSummary {
            section: agent_core::debug_summary::SummarySection::Machine,
            name: "worktree".to_owned(),
            reason: "λ".repeat(100_000),
        }],
    };
    assert!(matches!(
        agent_core::debug_summary::render_summary(&input, agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC)),
        Err(agent_core::debug_summary::SummaryError::RequiredFactsTooLarge { .. })
    ));
    let rendered = compact_summary(&input);
    let summary = rendered.unwrap();
    assert!(summary.len() < agent_core::debug_summary::MAX_SUMMARY_BYTES);
    assert!(summary.contains("worktree"));
    assert_eq!(input.unreadable_parts[0].reason.len(), 200_000);
}

#[test]
fn collects_runs_questions_gates_and_checks_and_names_unreadable_parts() {
    let (_dir, home, args) = fixture();
    let task: TaskId = "task-20261117-120000-a1b2".parse().unwrap();
    let run = "run-20261117-120001-a1b2".parse().unwrap();
    let run_dir = home.run_dir(&task, &run);
    std::fs::create_dir_all(&run_dir).unwrap();
    let files = [
        ("prompt.md", b"prompt".as_slice()),
        ("final.md", b"final"),
        ("stdout", &[0, 255, 1]),
        ("stderr", b"error"),
    ];
    for (name, bytes) in files {
        std::fs::write(run_dir.join(name), bytes).unwrap();
    }
    let question = "# Questions\n\n## 1. Proceed?\na) yes\n\n**Recommended:** a)\n\n**Verdict:**\n";
    std::fs::write(home.task_dir(&task).join("questions-2.md"), question).unwrap();
    std::fs::create_dir_all(home.records_dir(&task)).unwrap();
    std::fs::write(home.checks_file(&task), b"checks record").unwrap();
    std::fs::write(home.gate_record_file(&task), b"invalid gate record").unwrap();
    std::fs::write(home.gate_log(&task, std::num::NonZeroU32::MIN), b"gate output").unwrap();
    std::os::unix::fs::symlink(home.secrets_file(), home.task_dir(&task).join("secret-link")).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let result = runtime.block_on(execute_debug(&home, args, None, &mut Vec::new()));
    assert!(matches!(result, Ok(DebugResult { .. })), "{result:?}");
    let result = result.unwrap();
    let copied = result.bundle_dir.join("tasks").join(task.as_str());
    for (name, bytes) in files {
        assert_eq!(
            std::fs::read(copied.join("runs").join(run.as_str()).join(name)).unwrap(),
            bytes
        );
    }
    assert_eq!(
        std::fs::read(copied.join(home.checks_file(&task).file_name().unwrap())).unwrap(),
        b"checks record"
    );
    assert_eq!(std::fs::read(copied.join("gate-1.log")).unwrap(), b"gate output");
    assert_eq!(
        std::fs::read(copied.join("questions-2.md")).unwrap(),
        question.as_bytes()
    );
    assert!(!copied.join("secret-link").exists());
    let summary = std::fs::read_to_string(result.summary_path).unwrap();
    for name in ["questions-2.md", "secret-link", "history", "gate", "worktree"] {
        assert!(summary.contains(name), "missing {name}: {summary}");
    }
}

#[test]
fn summary_lists_commits_above_the_configured_base() {
    let (_dir, home, args) = fixture();
    let task: TaskId = "task-20261117-120000-a1b2".parse().unwrap();
    let repo = "example".parse().unwrap();
    let worktree = home.worktree_dir(&repo, &task);
    std::fs::create_dir_all(&worktree).unwrap();
    for arguments in [
        vec!["init", "--initial-branch=main"],
        vec!["commit", "--allow-empty", "-m", "Base"],
        vec!["switch", "-c", "feature"],
        vec!["commit", "--allow-empty", "-m", "Add café diagnostics"],
    ] {
        let result = std::process::Command::new("git")
            .arg("-C")
            .arg(&worktree)
            .args(["-c", "user.name=Example", "-c", "user.email=example@example.com"])
            .args(arguments)
            .env("GIT_AUTHOR_NAME", "Example")
            .env("GIT_AUTHOR_EMAIL", "example@example.com")
            .env("GIT_COMMITTER_NAME", "Example")
            .env("GIT_COMMITTER_EMAIL", "example@example.com")
            .env("GIT_AUTHOR_DATE", "2026-11-17T12:01:00Z")
            .env("GIT_COMMITTER_DATE", "2026-11-17T12:01:00Z")
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
    }
    std::fs::write(
        home.config_file(),
        "[repos.example]\nbase_branch = \"main\"\ngate = [\"true\"]\n",
    )
    .unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let result = runtime
        .block_on(execute_debug(&home, args, None, &mut Vec::new()))
        .unwrap();
    let summary = std::fs::read_to_string(result.summary_path).unwrap();
    assert!(summary.contains("Add café diagnostics"), "{summary}");
    assert!(summary.contains("Example"), "{summary}");
}

#[test]
fn preserves_home_history_while_collecting_whole_prompts_steps_and_final_messages() {
    use crate::history::{HistoryDb, Store};
    use agent_core::history::{AgentIdentity, MaxTextBytes, Record, RunEndRecord, RunStart, RunWhy, Step};
    use agent_core::kinds::{CliKind, Role, Tier};
    let (_dir, home, args) = fixture();
    let run: agent_core::ids::RunId = "run-20261117-120001-a1b2".parse().unwrap();
    let at = "2026-11-17T12:00:00Z".parse().unwrap();
    let team = "team-20261117-120000-a1b2".parse().unwrap();
    let task = "task-20261117-120000-a1b2".parse().unwrap();
    let mut database = HistoryDb::open(&home.history_file(), MaxTextBytes::default()).unwrap();
    database
        .write(&[
            Record::Run(Box::new(RunStart {
                run: run.clone(),
                team,
                task,
                at,
                agent: AgentIdentity {
                    name: "codex-1".to_owned(),
                    tier: Tier::Normal,
                    cli: CliKind::Codex,
                    model: None,
                },
                role: Role::Solo,
                rounds: vec![],
                why: RunWhy::FirstRun,
                prompt: "Whole café prompt test-confidential-λ".to_owned(),
                worktree: AbsolutePath::try_from("/tmp/example".to_owned()).unwrap(),
                branch: "feature".parse().unwrap(),
                session: None,
            })),
            Record::Step(Box::new(Step {
                run: run.clone(),
                number: std::num::NonZeroU32::MIN,
                at,
                event: agent_core::cli::ActivityEvent::Text("Recorded café step".to_owned()),
            })),
            Record::RunEnd(Box::new(RunEndRecord {
                run,
                at,
                end: agent_core::state::RunEnd::Stopped,
                final_message: Some("Whole café final message".to_owned()),
            })),
        ])
        .unwrap();
    drop(database);
    let before = std::fs::read(home.history_file()).unwrap();
    let mut names_before: Vec<_> = std::fs::read_dir(home.root())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names_before.sort();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let result = runtime
        .block_on(execute_debug(&home, args, None, &mut Vec::new()))
        .unwrap();
    for file in ["history.txt", "history.jsonl"] {
        let text = std::fs::read_to_string(result.bundle_dir.join(file)).unwrap();
        for expected in ["Whole café prompt", "Recorded café step", "Whole café final message"] {
            assert!(text.contains(expected), "{file}: {text}");
        }
        assert!(!text.contains("test-confidential-λ"));
    }
    assert_eq!(std::fs::read(home.history_file()).unwrap(), before);
    let mut names_after: Vec<_> = std::fs::read_dir(home.root())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .filter(|name| name != "debug")
        .collect();
    names_after.sort();
    assert_eq!(names_after, names_before);
}

#[test]
fn reports_active_history_wal_without_ignoring_committed_records_or_changing_it() {
    let (_dir, home, args) = fixture();
    let database =
        crate::history::HistoryDb::open(&home.history_file(), agent_core::history::MaxTextBytes::default()).unwrap();
    let wal = home.root().join("history.db-wal");
    let before = std::fs::read(&wal).unwrap();
    assert_ne!(before, Vec::<u8>::new());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let result = runtime
        .block_on(execute_debug(&home, args, None, &mut Vec::new()))
        .unwrap();
    let summary = std::fs::read_to_string(result.summary_path).unwrap();
    assert!(summary.contains("No history recorded for this team."), "{summary}");
    assert_eq!(std::fs::read(&wal).unwrap(), before);
    assert!(result.bundle_dir.join("history.jsonl").exists());
    drop(database);
}

#[test]
fn resolve_target_known_team_returns_team() {
    let (_dir, home, args) = fixture();
    let state = State::from_json(&std::fs::read_to_string(home.state_file()).unwrap()).unwrap();
    let DebugTarget::Team(team_id) = args.target else {
        panic!("fixture targets a team");
    };
    assert_eq!(
        resolve_debug_target(&state, &DebugTarget::Team(team_id.clone())).unwrap(),
        team_id
    );
}

#[test]
fn resolve_target_unknown_team_returns_error() {
    let state = State::new();
    let id: TeamId = "team-20261117-230000-xxxx".parse().unwrap();
    let result = resolve_debug_target(&state, &DebugTarget::Team(id.clone()));
    assert!(matches!(result, Err(DebugRuntimeError::UnknownTarget { id: actual }) if actual == id.as_str()));
}

#[test]
fn resolve_target_unknown_task_returns_error() {
    let state = State::new();
    let id: TaskId = "task-20261117-230000-xxxx".parse().unwrap();
    let result = resolve_debug_target(&state, &DebugTarget::Task(id.clone()));
    assert!(matches!(result, Err(DebugRuntimeError::UnknownTarget { id: actual }) if actual == id.as_str()));
}

#[test]
fn resolve_target_unknown_round_returns_error() {
    let state = State::new();
    let id: RoundId = "round-20261117-230000-xxxx".parse().unwrap();
    let result = resolve_debug_target(&state, &DebugTarget::Round(id.clone()));
    assert!(matches!(result, Err(DebugRuntimeError::UnknownTarget { id: actual }) if actual == id.as_str()));
}

#[test]
fn redacts_secrets_before_compacting_required_summary_reasons() {
    let (_dir, home, args) = fixture();
    let reason = format!("{}test-confidential-λ{}", "z".repeat(110), "q".repeat(120_000));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let result = runtime
        .block_on(execute_debug(&home, args, Some(Err(reason)), &mut Vec::new()))
        .unwrap();
    let summary = std::fs::read_to_string(result.summary_path).unwrap();
    assert!(!summary.contains("test-co"), "secret prefix survived compaction");
    assert!(summary.contains("<cut>"));
    assert!(summary.len() < agent_core::debug_summary::MAX_SUMMARY_BYTES);
}

#[test]
fn command_summary_uses_supplied_machine_offset() {
    let (_dir, home, args) = fixture();
    let offset = time::UtcOffset::from_hms(5, 30, 0).unwrap();
    let minute = |at: time::OffsetDateTime| {
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}",
            at.year(),
            u8::from(at.month()),
            at.day(),
            at.hour(),
            at.minute()
        )
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let before = minute(time::OffsetDateTime::now_utc().to_offset(offset));
    let result = runtime
        .block_on(execute_debug_at(
            &home,
            args,
            None,
            DebugLocation {
                zone: agent_core::local_time::Zone::Fixed(offset),
                checkout: None,
            },
            &mut Vec::new(),
        ))
        .unwrap();
    let after = minute(time::OffsetDateTime::now_utc().to_offset(offset));
    let summary = std::fs::read_to_string(result.summary_path).unwrap();
    let line = summary.lines().find(|line| line.starts_with("Collected at:")).unwrap();
    assert!(!line.contains("+05:30"), "{line}");
    // The shown time is a local time of the supplied zone: `YYYY-MM-DD HH:MM` and the seconds.
    let shown = line.strip_prefix("Collected at: ").unwrap();
    let shown_minute = shown.get(..16).unwrap();
    assert!(
        before.as_str() <= shown_minute && shown_minute <= after.as_str(),
        "{shown} is not between {before} and {after}"
    );
}

#[tokio::test]
async fn observes_no_lock_owner_instead_of_deferring_daemon_collection() {
    let (_dir, home, args) = fixture();
    let result = execute_debug(&home, args, None, &mut Vec::new()).await.unwrap();
    let summary = std::fs::read_to_string(&result.summary_path).unwrap();
    let daemon = summary
        .split(SummarySection::DaemonAndVersions.heading())
        .nth(1)
        .unwrap()
        .split("\n## ")
        .next()
        .unwrap();
    assert!(!daemon.contains("Not collected"), "{daemon}");
    let facts = std::fs::read_to_string(result.bundle_dir.join("facts.txt")).unwrap();
    assert!(facts.contains("Absent"), "{facts}");
    assert!(!home.lock_file().exists());
}

#[tokio::test]
async fn collects_redacted_team_daemon_log_with_warning_tail() {
    let (_dir, home, args) = fixture();
    std::fs::write(
        home.root().join("daemon.log"),
        "team-20261117-120000-a1b2 test-confidential-λ\nother team quiet\nWARN other team test-confidential-λ\n",
    )
    .unwrap();
    let result = execute_debug(&home, args, None, &mut Vec::new()).await.unwrap();
    assert!(
        result.bundle_dir.join("daemon-log.txt").is_file(),
        "the log must be collected"
    );
    let log = std::fs::read_to_string(result.bundle_dir.join("daemon-log.txt")).unwrap();
    assert_eq!(log, "team-20261117-120000-a1b2 <cut>\nWARN other team <cut>\n");
    let summary = std::fs::read_to_string(result.summary_path).unwrap();
    assert!(summary.contains("team-20261117-120000-a1b2 <cut>"), "{summary}");
    assert!(!summary.contains("test-confidential-λ"), "{summary}");
}

#[tokio::test]
async fn collects_redacted_bus_messages_in_bundle_and_summary() {
    let (_dir, home, args) = fixture();
    let bus_dir = home.root().join("bus");
    std::fs::create_dir_all(&bus_dir).unwrap();
    std::fs::write(
        bus_dir.join("messages.jsonl"),
        r#"{"id":1,"ts":"2026-11-17 12:00:00","from":"codex-1","to":"all","kind":"chat","text":"token test-confidential-λ in bus"}"#
            .to_string()
            + "\n",
    )
    .unwrap();
    let result = execute_debug(&home, args, None, &mut Vec::new()).await.unwrap();
    assert!(result.bundle_dir.join("bus.txt").is_file(), "bus.txt must be collected");
    let bus_text = std::fs::read_to_string(result.bundle_dir.join("bus.txt")).unwrap();
    assert!(bus_text.contains("<cut>"), "{bus_text}");
    assert!(!bus_text.contains("test-confidential-λ"), "{bus_text}");
    let summary = std::fs::read_to_string(result.summary_path).unwrap();
    let bus_section = summary
        .split(SummarySection::Bus.heading())
        .nth(1)
        .unwrap()
        .split("\n## ")
        .next()
        .unwrap();
    assert!(!bus_section.contains("Not collected in this version."), "{bus_section}");
    assert!(bus_section.contains("<cut>"), "{bus_section}");
    assert!(!bus_section.contains("test-confidential-λ"), "{bus_section}");
}

#[tokio::test]
async fn collects_redacted_notifications_in_bundle_and_summary() {
    let (_dir, home, args) = fixture();
    let notif_dir = home.notifications_dir();
    std::fs::create_dir_all(&notif_dir).unwrap();
    std::fs::write(
        notif_dir.join("notification-20261117-120000.md"),
        "Notice\nTeam: team-20261117-120000-a1b2\n\nsecret test-confidential-λ reported\n",
    )
    .unwrap();
    let result = execute_debug(&home, args, None, &mut Vec::new()).await.unwrap();
    assert!(
        result.bundle_dir.join("notifications.txt").is_file(),
        "notifications.txt must be collected"
    );
    let notif_text = std::fs::read_to_string(result.bundle_dir.join("notifications.txt")).unwrap();
    assert!(notif_text.contains("<cut>"), "{notif_text}");
    assert!(!notif_text.contains("test-confidential-λ"), "{notif_text}");
    let summary = std::fs::read_to_string(result.summary_path).unwrap();
    let notif_section = summary
        .split(SummarySection::Notifications.heading())
        .nth(1)
        .unwrap()
        .split("\n## ")
        .next()
        .unwrap();
    assert!(
        !notif_section.contains("Not collected in this version."),
        "{notif_section}"
    );
    assert!(notif_section.contains("<cut>"), "{notif_section}");
    assert!(!notif_section.contains("test-confidential-λ"), "{notif_section}");
}

#[tokio::test]
async fn collects_configuration_and_secret_names_in_bundle() {
    let (_dir, home, args) = fixture();
    std::fs::write(home.config_file(), "[repos.example]\ngate = \"make gate\"\n").unwrap();
    let result = execute_debug(&home, args, None, &mut Vec::new()).await.unwrap();

    assert!(result.bundle_dir.join("agents.toml").is_file());
    assert_eq!(
        std::fs::read_to_string(result.bundle_dir.join("agents.toml")).unwrap(),
        "[repos.example]\ngate = \"make gate\"\n"
    );

    assert!(result.bundle_dir.join("secrets.toml").is_file());
    let secrets_text = std::fs::read_to_string(result.bundle_dir.join("secrets.toml")).unwrap();
    assert!(secrets_text.contains("github_token"));
    assert!(!secrets_text.contains("test-confidential-λ"));
}

#[tokio::test]
async fn reports_unreadable_configuration_when_agents_toml_is_missing() {
    let (_dir, home, args) = fixture();
    let result = execute_debug(&home, args, None, &mut Vec::new()).await.unwrap();
    let summary = std::fs::read_to_string(result.summary_path).unwrap();
    let daemon_section = summary
        .split("## Daemon and Versions")
        .nth(1)
        .unwrap()
        .split("##")
        .next()
        .unwrap();
    assert!(daemon_section.contains("Could not read configuration"));
    assert!(daemon_section.contains("Command version"));
}

#[tokio::test]
async fn summary_renders_bounded_configuration_content_with_settings_and_values() {
    let (_dir, home, args) = fixture();
    std::fs::write(home.config_file(), "[repos.example]\ngate = \"make gate\"\n").unwrap();
    let result = execute_debug(&home, args, None, &mut Vec::new()).await.unwrap();
    let summary = std::fs::read_to_string(result.summary_path).unwrap();
    let daemon_section = summary
        .split("## Daemon and Versions")
        .nth(1)
        .unwrap()
        .split("##")
        .next()
        .unwrap();
    assert!(daemon_section.contains("gate = \"make gate\""));
}

#[tokio::test]
async fn diagnostic_bundle_and_summary_have_no_not_collected() {
    let (_dir, home, args) = fixture();
    let result = execute_debug(&home, args, None, &mut Vec::new()).await.unwrap();
    assert!(
        !result.bundle_dir.join("NOT_COLLECTED.txt").exists(),
        "NOT_COLLECTED.txt must not exist"
    );
    let summary = std::fs::read_to_string(result.summary_path).unwrap();
    assert!(
        !summary.contains("Not collected in this version."),
        "summary must not contain 'Not collected in this version.': {summary}"
    );
    assert!(result.bundle_dir.join("machine.txt").exists(), "machine.txt must exist");
}

#[tokio::test]
async fn summary_retains_configuration_across_multibyte_byte_2048_boundary() {
    let (_dir, home, args) = fixture();
    let text = format!("#{}λ\n[notifications]\n", "x".repeat(2046));
    assert_eq!(text.find('λ'), Some(2047));
    std::fs::write(home.config_file(), &text).unwrap();
    let result = execute_debug(&home, args, None, &mut Vec::new()).await.unwrap();
    let summary = std::fs::read_to_string(result.summary_path).unwrap();
    assert!(
        summary.contains(text.lines().next().unwrap()),
        "configuration was truncated before summary budgeting"
    );
    assert!(summary.contains("[notifications]"));
    assert_eq!(
        std::fs::read_to_string(result.bundle_dir.join("agents.toml")).unwrap(),
        text
    );
}
#[tokio::test]
async fn collects_notifications_from_configured_directory() {
    let (dir, home, args) = fixture();
    let configured = dir.path().join("custom-notices");
    std::fs::create_dir_all(&configured).unwrap();
    let note = "Configured notice\nTeam: team-20261117-120000-a1b2\n\nconfigured-directory-content\n";
    std::fs::write(configured.join("notification-20261117100000-1.md"), note).unwrap();
    std::fs::write(
        home.config_file(),
        format!("[notifications]\ndirectory = {:?}\n", configured.to_str().unwrap()),
    )
    .unwrap();
    let result = execute_debug(&home, args, None, &mut Vec::new()).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(result.bundle_dir.join("notifications.txt")).unwrap(),
        format!("{note}\n")
    );
    let summary = std::fs::read_to_string(result.summary_path).unwrap();
    assert!(summary.contains("configured-directory-content"), "{summary}");
}

#[tokio::test]
async fn unreadable_bus_and_notifications_report_reasons_without_empty_messages() {
    let (_dir, home, args) = fixture();
    std::fs::create_dir_all(home.root().join("bus/messages.jsonl")).unwrap();
    std::fs::write(home.notifications_dir(), b"not a directory").unwrap();
    let result = execute_debug(&home, args, None, &mut Vec::new()).await.unwrap();
    let summary = std::fs::read_to_string(result.summary_path).unwrap();
    for (heading, part, empty) in [
        (SummarySection::Bus.heading(), "bus messages", "No bus messages."),
        (
            SummarySection::Notifications.heading(),
            "notifications",
            "No notifications.",
        ),
    ] {
        let section = summary.split(heading).nth(1).unwrap().split("\n## ").next().unwrap();
        assert!(section.contains(&format!("Could not read {part}:")), "{section}");
        assert!(section.contains("cannot read"), "missing underlying reason: {section}");
        assert!(!section.contains(empty), "{section}");
    }
}

#[tokio::test]
async fn unreadable_notification_configuration_reports_reason_in_notifications_section() {
    for invalid_text in [Some("invalid TOML ["), None] {
        let (_dir, home, args) = fixture();
        if let Some(text) = invalid_text {
            std::fs::write(home.config_file(), text).unwrap();
        } else {
            std::fs::create_dir(home.config_file()).unwrap();
        }
        let result = execute_debug(&home, args, None, &mut Vec::new()).await.unwrap();
        let summary = std::fs::read_to_string(result.summary_path).unwrap();
        let section = summary
            .split(SummarySection::Notifications.heading())
            .nth(1)
            .unwrap()
            .split("\n## ")
            .next()
            .unwrap();
        assert!(section.contains("Could not read notifications"), "{section}");
        assert!(section.contains("configuration"), "{section}");
        assert!(!section.contains("No notifications."), "{section}");
    }
}

fn assert_no_secret_in_directory(dir: &std::path::Path, secret: &str) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if path.is_dir() {
            assert_no_secret_in_directory(&path, secret);
        } else if path.is_file() {
            let bytes = std::fs::read(&path).unwrap();
            let text = String::from_utf8_lossy(&bytes);
            assert!(
                !text.contains(secret),
                "file {} must not contain secret value",
                path.display()
            );
        }
    }
}

#[tokio::test]
async fn secret_in_process_command_line_is_in_no_file_of_bundle() {
    let (dir, home, args) = fixture();
    let secret = "test-confidential-λ";

    let procfs = dir.path().join("fake-proc");
    std::fs::create_dir_all(&procfs).unwrap();

    std::fs::write(home.lock_file(), b"").unwrap();
    let meta = std::fs::metadata(home.lock_file()).unwrap();
    let locks = format!(
        "1: FLOCK ADVISORY WRITE 42 {:x}:{:x}:{} 0 EOF\n",
        rustix::fs::major(meta.dev()),
        rustix::fs::minor(meta.dev()),
        meta.ino()
    );
    std::fs::write(procfs.join("locks"), locks).unwrap();
    std::fs::write(procfs.join("stat"), "cpu 0 0\nbtime 1735689600\n").unwrap();
    std::fs::write(procfs.join("loadavg"), "0.10 0.20 0.30 1/100 1234\n").unwrap();
    std::fs::write(
        procfs.join("meminfo"),
        "MemTotal: 1000 kB\nMemAvailable: 500 kB\nSwapTotal: 100 kB\nSwapFree: 50 kB\n",
    )
    .unwrap();

    let fields = (3..=21).map(|_| "0").collect::<Vec<_>>().join(" ");
    std::fs::create_dir_all(procfs.join("42")).unwrap();
    std::fs::write(procfs.join("42/stat"), format!("42 (daemon) S 1 {fields} 1000 0\n")).unwrap();
    std::fs::write(procfs.join("42/cmdline"), b"agent\0daemon\0").unwrap();
    std::fs::write(procfs.join("42/environ"), b"LANG=en_US.UTF-8\0").unwrap();

    let exe = dir.path().join("fake-version");
    std::fs::write(&exe, "#!/bin/sh\nprintf 'agent 0.1.0\\n'\n").unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::os::unix::fs::symlink(&exe, procfs.join("42/exe")).unwrap();

    std::fs::create_dir_all(procfs.join("500")).unwrap();
    std::fs::write(procfs.join("500/stat"), format!("500 (worker) S 42 {fields} 1100 0\n")).unwrap();
    let worker_cmdline = format!("agent\0worker\0--token\0{secret}\0");
    std::fs::write(procfs.join("500/cmdline"), worker_cmdline.as_bytes()).unwrap();

    let temp_dir = dir.path().join("tmp");
    std::fs::create_dir_all(&temp_dir).unwrap();

    let result = execute_debug_with_procfs(&home, args, &procfs, &temp_dir)
        .await
        .unwrap();

    let machine_txt = std::fs::read_to_string(result.bundle_dir.join("machine.txt")).unwrap();
    assert!(
        machine_txt.contains("PID 500"),
        "machine.txt must contain PID 500: {machine_txt}"
    );
    assert!(
        machine_txt.contains("<cut>"),
        "machine.txt must contain <cut> for secret: {machine_txt}"
    );
    assert!(
        !machine_txt.contains(secret),
        "machine.txt must not contain raw secret: {machine_txt}"
    );

    assert_no_secret_in_directory(&result.bundle_dir, secret);
    let summary = std::fs::read_to_string(&result.summary_path).unwrap();
    assert!(!summary.contains(secret), "summary must not contain secret: {summary}");
}

/// The ID of the requesting run that the worker history names.
const ASKING_RUN: &str = "run-20261117-120500-a1b2";

fn worker_task() -> TaskId {
    "task-20261117-130000-w0rk".parse().unwrap()
}

fn worker_run(number: u32) -> agent_core::ids::RunId {
    format!("run-20261117-1300{number:02}-w0rk").parse().unwrap()
}

fn fixture_team() -> TeamId {
    "team-20261117-120000-a1b2".parse().unwrap()
}

/// Writes the history of `team` with `runs` runs of the worker task; every run but the last has ended, and the last
/// one has ended only when `last_ended`.
fn write_worker_history(home: &Home, team: &TeamId, runs: u32, last_ended: bool) {
    use crate::history::Store;
    use agent_core::history::{AgentIdentity, MaxTextBytes, Record, RunEndRecord, RunStart, RunWhy, TeamStart};
    use agent_core::kinds::{CliKind, Role, Tier};
    // The summary leaves out the history of a home whose configuration cannot be read.
    std::fs::write(
        home.config_file(),
        "[repos.example]\nbase_branch = \"main\"\ngate = [\"true\"]\n",
    )
    .unwrap();
    let mut database = crate::history::HistoryDb::open(&home.history_file(), MaxTextBytes::default()).unwrap();
    let at = |second: u32| -> Timestamp { format!("2026-11-17T13:00:{second:02}Z").parse().unwrap() };
    let mut records = vec![Record::Team(Box::new(TeamStart {
        team: team.clone(),
        at: at(0),
        repo: "example".to_owned(),
        base_branch: "main".parse().unwrap(),
        merge: MergeMode::Autopilot,
        task_list: "Build.".to_owned(),
        plan: Vec::new(),
    }))];
    for number in 1..=runs {
        records.push(Record::Run(Box::new(RunStart {
            run: worker_run(number),
            team: team.clone(),
            task: worker_task(),
            at: at(number),
            agent: AgentIdentity {
                name: "opencode-1".to_owned(),
                tier: Tier::Worker,
                cli: CliKind::Opencode,
                model: None,
            },
            role: Role::Worker,
            rounds: vec![],
            why: RunWhy::Request {
                asked_by: Some(ASKING_RUN.parse().unwrap()),
            },
            prompt: "Do the request.".to_owned(),
            worktree: AbsolutePath::try_from("/tmp/worker-tree".to_owned()).unwrap(),
            branch: "worker-branch".parse().unwrap(),
            session: None,
        })));
        if number < runs || last_ended {
            records.push(Record::RunEnd(Box::new(RunEndRecord {
                run: worker_run(number),
                at: at(number.saturating_add(30)),
                end: agent_core::state::RunEnd::Reported {
                    outcome: agent_core::status::RunOutcome::Done,
                },
                final_message: Some("Finished.\nSTATUS: DONE".to_owned()),
            })));
        }
    }
    database.write(&records).unwrap();
}

/// Writes the files a worker task leaves on disk: its context file and the output of each of its runs.
fn write_worker_files(home: &Home, runs: u32, output: &str) {
    let task = worker_task();
    std::fs::create_dir_all(home.task_dir(&task)).unwrap();
    std::fs::create_dir_all(home.records_dir(&task)).unwrap();
    std::fs::write(
        home.records_dir(&task).join("context.json"),
        r#"{"run":"run-20261117-130001-w0rk","session":null,"context":1234}"#,
    )
    .unwrap();
    for number in 1..=runs {
        let dir = home.run_dir(&task, &worker_run(number));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("out.jsonl"), output).unwrap();
        std::fs::write(dir.join("err.log"), format!("error of run {number}\n")).unwrap();
    }
}

fn run_debug(home: &Home, args: DebugArgs) -> DebugResult {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(execute_debug(home, args, None, &mut Vec::new()))
        .unwrap()
}

fn resolve_with_history(home: &Home, target: &DebugTarget) -> Result<TeamId, DebugRuntimeError> {
    let state = State::from_json(&std::fs::read_to_string(home.state_file()).unwrap()).unwrap();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(resolve_debug_target_with_history(home, &state, target))
}

#[test]
fn worker_task_resolves_to_team() {
    let (_dir, home, _args) = fixture();
    write_worker_history(&home, &fixture_team(), 2, true);
    let resolved = resolve_with_history(&home, &DebugTarget::Task(worker_task())).unwrap();
    assert_eq!(resolved, fixture_team());
}

#[test]
fn unknown_task_still_fails() {
    let (_dir, home, _args) = fixture();
    write_worker_history(&home, &fixture_team(), 1, true);
    let other: TaskId = "task-20261117-140000-zzzz".parse().unwrap();
    let result = resolve_with_history(&home, &DebugTarget::Task(other.clone()));
    assert!(matches!(result, Err(DebugRuntimeError::UnknownTarget { id }) if id == other.as_str()));
}

#[test]
fn worker_task_of_a_team_missing_from_the_state_is_unknown() {
    let (_dir, home, _args) = fixture();
    let gone: TeamId = "team-20261117-110000-gone".parse().unwrap();
    write_worker_history(&home, &gone, 1, true);
    let result = resolve_with_history(&home, &DebugTarget::Task(worker_task()));
    assert!(matches!(result, Err(DebugRuntimeError::UnknownTarget { id }) if id == worker_task().as_str()));
}

#[test]
fn member_task_resolves_without_a_history() {
    let (_dir, home, _args) = fixture();
    let member: TaskId = "task-20261117-120000-a1b2".parse().unwrap();
    let resolved = resolve_with_history(&home, &DebugTarget::Task(member)).unwrap();
    assert_eq!(resolved, fixture_team());
}

#[test]
fn team_bundle_has_worker_files() {
    let (_dir, home, args) = fixture();
    write_worker_history(&home, &fixture_team(), 2, false);
    write_worker_files(&home, 2, "{\"type\":\"step_start\"}\n");
    let result = run_debug(&home, args);
    let task = worker_task();
    let worker_dir = result.bundle_dir.join("tasks").join(task.as_str());
    assert!(worker_dir.join("context.json").is_file());
    for number in 1..=2 {
        let run_dir = worker_dir.join("runs").join(worker_run(number).as_str());
        assert_eq!(
            std::fs::read_to_string(run_dir.join("out.jsonl")).unwrap(),
            "{\"type\":\"step_start\"}\n"
        );
        assert_eq!(
            std::fs::read_to_string(run_dir.join("err.log")).unwrap(),
            format!("error of run {number}\n")
        );
    }
    let summary = std::fs::read_to_string(result.summary_path).unwrap();
    assert!(summary.contains("workers:"), "{summary}");
    // The history's own lines tell the same runs, so the line of the workers list is the one that has all of its facts.
    let listed = summary.lines().any(|line| {
        line.contains(task.as_str())
            && line.contains("opencode-1")
            && line.contains(ASKING_RUN)
            && line.contains(worker_run(2).as_str())
            && line.contains("running")
    });
    assert!(listed, "{summary}");
}

#[test]
fn ended_worker_run_is_told_in_the_summary() {
    let (_dir, home, args) = fixture();
    write_worker_history(&home, &fixture_team(), 1, true);
    write_worker_files(&home, 1, "{}\n");
    let result = run_debug(&home, args);
    let summary = std::fs::read_to_string(result.summary_path).unwrap();
    let listed = summary.lines().any(|line| {
        line.contains("opencode-1") && line.contains(ASKING_RUN) && line.contains("DONE") && !line.contains("running")
    });
    assert!(listed, "{summary}");
}

#[test]
fn bundle_of_a_worker_task_is_the_bundle_of_its_team() {
    let (_dir, home, mut args) = fixture();
    write_worker_history(&home, &fixture_team(), 1, true);
    write_worker_files(&home, 1, "{}\n");
    args.target = DebugTarget::Task(worker_task());
    let result = run_debug(&home, args);
    assert!(
        result
            .bundle_dir
            .join("tasks")
            .join(worker_task().as_str())
            .join("context.json")
            .is_file()
    );
    assert!(result.bundle_dir.join("team.json").is_file());
}

#[test]
fn worker_output_is_redacted() {
    let (_dir, home, args) = fixture();
    write_worker_history(&home, &fixture_team(), 1, true);
    let output = include_str!("testdata/worker-out.jsonl");
    assert!(output.contains("test-confidential-λ"));
    write_worker_files(&home, 1, output);
    let result = run_debug(&home, args);
    let copied = std::fs::read_to_string(
        result
            .bundle_dir
            .join("tasks")
            .join(worker_task().as_str())
            .join("runs")
            .join(worker_run(1).as_str())
            .join("out.jsonl"),
    )
    .unwrap();
    assert!(!copied.contains("test-confidential-λ"), "{copied}");
    assert!(copied.contains("<cut>"), "{copied}");
    assert_eq!(copied.lines().count(), 10);
}

#[test]
fn missing_worker_dir_is_noted() {
    let (_dir, home, args) = fixture();
    write_worker_history(&home, &fixture_team(), 1, true);
    let result = run_debug(&home, args);
    let summary = std::fs::read_to_string(result.summary_path).unwrap();
    assert!(summary.contains(&format!("worker task {}", worker_task())), "{summary}");
    assert!(!result.bundle_dir.join("tasks").join(worker_task().as_str()).exists());
}

#[test]
fn only_last_three_worker_runs() {
    let (_dir, home, args) = fixture();
    write_worker_history(&home, &fixture_team(), 5, true);
    write_worker_files(&home, 5, "{}\n");
    let result = run_debug(&home, args);
    let runs = result
        .bundle_dir
        .join("tasks")
        .join(worker_task().as_str())
        .join("runs");
    let mut kept: Vec<String> = std::fs::read_dir(runs)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    kept.sort();
    let expected: Vec<String> = (3..=5).map(|number| worker_run(number).to_string()).collect();
    assert_eq!(kept, expected);
}

/// A worker that is a member of the team records `role = worker` in the history too; its files are collected once,
/// with the team's members, and the workers list leaves it out.
#[test]
fn in_team_worker_is_collected_once() {
    use crate::history::Store;
    use agent_core::history::{AgentIdentity, MaxTextBytes, Record, RunStart, RunWhy};
    use agent_core::kinds::{CliKind, Role, Tier};
    let (_dir, home, args) = fixture();
    std::fs::write(
        home.config_file(),
        "[repos.example]\nbase_branch = \"main\"\ngate = [\"true\"]\n",
    )
    .unwrap();
    let member: TaskId = "task-20261117-120000-a1b2".parse().unwrap();
    std::fs::create_dir_all(home.task_dir(&member)).unwrap();
    std::fs::create_dir_all(home.records_dir(&member)).unwrap();
    std::fs::write(home.records_dir(&member).join("context.json"), r#"{"context":1}"#).unwrap();
    let mut database = crate::history::HistoryDb::open(&home.history_file(), MaxTextBytes::default()).unwrap();
    database
        .write(&[Record::Run(Box::new(RunStart {
            run: worker_run(1),
            team: fixture_team(),
            task: member.clone(),
            at: "2026-11-17T13:00:01Z".parse().unwrap(),
            agent: AgentIdentity {
                name: "codex-1".to_owned(),
                tier: Tier::Worker,
                cli: CliKind::Codex,
                model: None,
            },
            role: Role::Worker,
            rounds: vec![],
            why: RunWhy::Request { asked_by: None },
            prompt: "Do the request.".to_owned(),
            worktree: AbsolutePath::try_from("/tmp/worker-tree".to_owned()).unwrap(),
            branch: "worker-branch".parse().unwrap(),
            session: None,
        }))])
        .unwrap();
    let result = run_debug(&home, args);
    let copied = result
        .bundle_dir
        .join("tasks")
        .join(member.as_str())
        .join("context.json");
    assert_eq!(std::fs::read_to_string(copied).unwrap(), r#"{"context":1}"#);
    let summary = std::fs::read_to_string(result.summary_path).unwrap();
    assert!(!summary.contains("workers:\n"), "{summary}");
}

#[test]
fn sandbox_status_line_appears_in_debug_summary_when_present() {
    let (_dir, home, args) = fixture();
    let task: TaskId = "task-20261117-120000-a1b2".parse().unwrap();
    let status_file = home.sandbox_status_file(&task);
    std::fs::create_dir_all(status_file.parent().unwrap()).unwrap();
    std::fs::write(&status_file, "sandbox: full (files, signals, abstract_sockets)\n").unwrap();

    let result = run_debug(&home, args);
    let summary = std::fs::read_to_string(result.summary_path).unwrap();
    assert!(
        summary.contains("- sandbox: full (files, signals, abstract_sockets)\n"),
        "{summary}"
    );
}

#[test]
fn oversized_sandbox_status_is_reported_unreadable_without_aborting_debug() {
    let (_dir, home, args) = fixture();
    let task: TaskId = "task-20261117-120000-a1b2".parse().unwrap();
    let status_file = home.sandbox_status_file(&task);
    std::fs::create_dir_all(status_file.parent().unwrap()).unwrap();
    let oversized = "x".repeat(5 * 1024 * 1024);
    std::fs::write(&status_file, oversized).unwrap();

    let result = run_debug(&home, args);
    let summary = std::fs::read_to_string(result.summary_path).unwrap();
    assert!(
        summary.contains("sandbox status of task-20261117-120000-a1b2"),
        "{summary}"
    );
    assert!(!summary.contains("- sandbox: xxxx"), "{summary}");
}

mod control_tokens;

#[tokio::test]
async fn debug_reports_verification_defaults_and_explicit_cache_and_sandbox_policies() {
    for (setting, expected) in [
        ("", "- verify: sandbox=true keep_target=false"),
        (
            "[verify]\nsandbox = false\nkeep_target = true\n",
            "- verify: sandbox=false keep_target=true",
        ),
    ] {
        let (_dir, home, args) = fixture();
        std::fs::write(
            home.config_file(),
            format!("[agents.codex-1]\ncli = \"codex\"\n[tiers]\nnormal = [\"codex-1\"]\n{setting}"),
        )
        .expect("configuration");
        let result = execute_debug(&home, args, None, &mut Vec::new())
            .await
            .expect("debug bundle");
        let summary = std::fs::read_to_string(result.summary_path).expect("summary");
        assert_eq!(
            summary
                .lines()
                .filter(|line| line.contains("verify:"))
                .collect::<Vec<_>>(),
            vec![expected]
        );
    }
}

#[tokio::test]
async fn debug_reports_the_census_policy_on_its_own_line() {
    let (_dir, home, args) = fixture();
    std::fs::write(
        home.config_file(),
        "[agents.codex-1]\ncli = \"codex\"\n[tiers]\nnormal = [\"codex-1\"]\n[verify]\ncensus = \"nextest\"\n",
    )
    .expect("configuration");
    let result = execute_debug(&home, args, None, &mut Vec::new())
        .await
        .expect("debug bundle");
    let summary = std::fs::read_to_string(result.summary_path).expect("summary");
    assert!(
        summary.lines().any(|line| line.trim() == "- verify census: nextest"),
        "{summary}"
    );
}

#[test]
fn a_run_that_starts_during_the_collection_leaves_no_token_in_the_bundle() {
    let (_dir, home, args) = fixture();
    let task: TaskId = "task-20261117-120000-a1b2".parse().unwrap();
    let run: agent_core::ids::RunId = "run-20261117-120001-a1b2".parse().unwrap();
    let token = agent_core::protocol::ControlToken::new("ab".repeat(32));
    let run_dir = home.run_dir(&task, &run);
    let writer_home = home.root().to_path_buf();
    let writer_token = token.clone();
    // The run's own steps: its token file, then its output, which prints the token.
    let held = acquire_run_token_lock(home.root()).unwrap();
    let writer = std::thread::spawn(move || -> Result<(), String> {
        write_run_token(&writer_home, &run, &writer_token).map_err(|error| error.to_string())?;
        std::fs::create_dir_all(&run_dir).map_err(|error| error.to_string())?;
        std::fs::write(run_dir.join("stdout"), format!("token {}", writer_token.expose()))
            .map_err(|error| error.to_string())
    });
    // The collection and the run's steps contend for the lock: whichever order they take it in, the bundle is clean.
    drop(held);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let result = runtime.block_on(execute_debug(&home, args, None, &mut Vec::new()));
    writer.join().unwrap().unwrap();
    let result = result.unwrap();
    assert_no_secret_in_directory(&result.bundle_dir, token.expose());
}

/// Tries to lock `home` without waiting, from a descriptor of its own, and reports whether another holder has the lock.
fn run_token_lock_is_held(home: &std::path::Path) -> bool {
    let probe = std::fs::File::open(home).expect("the home directory is readable");
    match rustix::fs::flock(&probe, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => false,
        Err(errno) if errno == rustix::io::Errno::WOULDBLOCK => true,
        Err(errno) => panic!("unexpected flock failure: {errno}"),
    }
}

#[test]
fn a_run_that_starts_while_the_collection_is_paused_leaves_no_token_in_the_bundle() {
    let (_dir, home, args) = fixture();
    let task: TaskId = "task-20261117-120000-a1b2".parse().unwrap();
    let run: agent_core::ids::RunId = "run-20261117-120001-a1b2".parse().unwrap();
    let token = agent_core::protocol::ControlToken::new("cd".repeat(32));
    let run_dir = home.run_dir(&task, &run);
    let writer_home = home.root().to_path_buf();
    let probe_home = home.root().to_path_buf();
    let writer_token = token.clone();
    let (snapshot_sent, snapshot_seen) = std::sync::mpsc::channel::<()>();
    let (resume_sent, resume_seen) = std::sync::mpsc::channel::<()>();
    // The collection pauses after its token snapshot, while it holds the lock, until the test lets it go. While it is
    // paused, the lock must be refused to another holder: that is what keeps the run's token out of the bundle.
    let collection = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(execute_debug_paused_after_snapshot(&home, args, &|| {
            snapshot_sent.send(()).expect("the test waits for the snapshot");
            assert!(
                run_token_lock_is_held(&probe_home),
                "the collection must hold the run-token lock while it is paused"
            );
            resume_seen.recv().expect("the test lets the collection go");
        }))
    });
    snapshot_seen.recv().expect("the collection takes its snapshot");
    // The run starts while the collection is paused. It writes its token file and then prints its token.
    let writer = std::thread::spawn(move || -> Result<(), String> {
        write_run_token(&writer_home, &run, &writer_token).map_err(|error| error.to_string())?;
        std::fs::create_dir_all(&run_dir).map_err(|error| error.to_string())?;
        std::fs::write(run_dir.join("stdout"), format!("token {}", writer_token.expose()))
            .map_err(|error| error.to_string())
    });
    resume_sent.send(()).expect("the collection waits for the resume");
    let result = collection
        .join()
        .expect("the collection thread ends")
        .expect("the bundle is written");
    writer
        .join()
        .expect("the run thread ends")
        .expect("the run writes its files");
    assert_no_secret_in_directory(&result.bundle_dir, token.expose());
}

#[tokio::test]
async fn debug_summary_names_a_requested_toolchain_that_is_not_installed() {
    let (dir, home, args) = fixture();
    let rustup = dir.path().join("rustup");
    std::fs::write(
        &rustup,
        "#!/bin/sh\n[ \"$*\" = 'toolchain list' ] || exit 2\nprintf ''\n",
    )
    .expect("fake rustup");
    std::fs::set_permissions(&rustup, std::fs::Permissions::from_mode(0o700)).expect("executable");
    let task = "task-20261117-120000-a1b2".parse().expect("task");
    let repo = "example".parse().expect("repository");
    let worktree = home.worktree_dir(&repo, &task);
    std::fs::create_dir_all(&worktree).expect("worktree");
    std::fs::write(
        worktree.join("rust-toolchain.toml"),
        "[toolchain]\nchannel = '0.0.0-test-cache-isolation'\n",
    )
    .expect("toolchain");
    let result = execute_debug_internal(
        &home,
        args,
        None,
        DebugLocation {
            zone: agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
            checkout: None,
        },
        DebugPaths {
            procfs: std::path::Path::new("/proc"),
            temporary: dir.path(),
            rustup: &rustup,
        },
        &|| {},
    )
    .await
    .expect("debug bundle");
    let summary = std::fs::read_to_string(result.summary_path).expect("summary");
    assert!(
        summary.contains("Rust toolchain: 0.0.0-test-cache-isolation; installed: false"),
        "{summary}"
    );
}

#[tokio::test]
async fn review_large_task_cache_does_not_hide_run_logs_or_questions() {
    let (_dir, home, args) = fixture();
    let task = "task-20261117-120000-a1b2".parse().expect("task");
    let root = home.task_dir(&task);
    let cache = root.join("cache");
    let run = root.join("runs/run-1");
    std::fs::create_dir_all(&cache).expect("cache");
    std::fs::create_dir_all(run.join("cache")).expect("run artifacts");
    for number in 0..4100 {
        std::fs::write(cache.join(number.to_string()), "cached").expect("cached file");
    }
    std::fs::write(root.join("questions-1.md"), "question").expect("question");
    std::fs::write(run.join("out.jsonl"), "run output").expect("run output");
    std::fs::write(run.join("cache/diagnostic"), "nested artifact").expect("nested artifact");

    let result = execute_debug(&home, args, None, &mut Vec::new()).await.expect("bundle");
    let bundled = result.bundle_dir.join("tasks").join(task.as_str());

    assert_eq!(
        std::fs::read_to_string(bundled.join("runs/run-1/out.jsonl")).expect("bundled run"),
        "run output"
    );
    assert_eq!(
        std::fs::read_to_string(bundled.join("questions-1.md")).expect("bundled question"),
        "question"
    );
    assert_eq!(
        std::fs::read_to_string(bundled.join("runs/run-1/cache/diagnostic")).expect("nested diagnostic"),
        "nested artifact"
    );
    assert!(!bundled.join("cache").exists());
}

#[tokio::test]
async fn github_access_debug_bundle_lists_secret_name_reports_policy_and_cuts_read_token() {
    let (_dir, home, args) = fixture();
    std::fs::write(
        home.config_file(),
        "[github]\nagent_access = 'read'\n[agents.one]\ncli = 'claude'\n[tiers]\nnormal = ['one']",
    )
    .unwrap();
    std::fs::write(home.secrets_file(), "github_read_token = 'read-token-λ'").unwrap();
    let task = "task-20261117-120000-a1b2".parse().unwrap();
    std::fs::create_dir_all(home.task_dir(&task)).unwrap();
    std::fs::write(home.task_dir(&task).join("prompt.md"), "read-token-λ").unwrap();
    let result = execute_debug(&home, args, None, &mut Vec::new()).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(result.bundle_dir.join("secrets.toml")).unwrap(),
        "github_read_token\n"
    );
    let summary = std::fs::read_to_string(result.summary_path).unwrap();
    assert!(summary.contains("github: agents read"), "{summary}");
    assert!(!summary.contains("read-token-λ"));
    assert_eq!(
        std::fs::read_to_string(result.bundle_dir.join("tasks").join(task.as_str()).join("prompt.md")).unwrap(),
        "<cut>"
    );
}

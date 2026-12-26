//! Regression contracts for collected item and worktree facts.
use super::*;
use agent_core::state::{Crew, MergeMode, Participant, TaskListText};

fn team() -> Team {
    Team::new(
        "team-20261117-120000-a1b2".parse().unwrap(),
        "example".parse().unwrap(),
        "2026-11-17T12:00:00Z".parse().unwrap(),
        MergeMode::Autopilot,
        TaskListText::new("Build.\n\n1. Feature\n[ ] 1.1 Diagnose café\n".to_owned()).unwrap(),
        Crew::solo(Member::new(
            "task-20261117-120000-a1b2".parse().unwrap(),
            Participant::Normal("codex-1".parse().unwrap()),
        ))
        .unwrap(),
    )
}

#[test]
fn item_summary_uses_the_task_list_title() {
    let team = team();
    let collection = Collection::new(&team, "2026-11-17T12:00:00Z".parse().unwrap(), Duration::from_secs(120)).unwrap();
    assert_eq!(collection.summary.team.items[0].title, "Diagnose café");
}

fn git(path: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(path)
        .args(["-c", "user.name=Example", "-c", "user.email=example@example.com"])
        .args(args)
        .env("GIT_AUTHOR_NAME", "Example")
        .env("GIT_AUTHOR_EMAIL", "example@example.com")
        .env("GIT_COMMITTER_NAME", "Example")
        .env("GIT_COMMITTER_EMAIL", "example@example.com")
        .env("GIT_AUTHOR_DATE", "2026-11-17T12:01:00Z")
        .env("GIT_COMMITTER_DATE", "2026-11-17T12:01:00Z")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn git_collection_keeps_tracked_paths_branch_refs_and_completed_details() {
    use agent_core::config::AbsolutePath;
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap());
    let team = team();
    let task = team.crew().roster()[0].1.task().clone();
    let worktree = home.worktree_dir(team.repo(), &task);
    std::fs::create_dir_all(&worktree).unwrap();
    git(&worktree, &["init", "--initial-branch=main"]);
    std::fs::write(worktree.join("old.txt"), "tracked\n").unwrap();
    git(&worktree, &["add", "old.txt"]);
    git(&worktree, &["commit", "-m", "Base"]);
    git(&worktree, &["switch", "-c", "feature/café"]);
    git(&worktree, &["commit", "--allow-empty", "-m", "Collect café"]);
    for name in [
        "refs/team-agents/published/feature/café",
        "refs/team-agents/reviewed/feature/café",
        "refs/team-agents/published/unrelated",
        "refs/team-agents/reviewed/unrelated",
        "refs/team-agents/other/feature/café",
    ] {
        git(&worktree, &["update-ref", name, "HEAD"]);
    }
    git(&worktree, &["mv", "old.txt", "new café\nname.txt"]);
    std::fs::write(worktree.join("untracked.txt"), "untracked\n").unwrap();
    std::fs::write(
        home.config_file(),
        "[repos.example]\nbase_branch = \"main\"\ngate = [\"true\"]\n",
    )
    .unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut collection =
        Collection::new(&team, "2026-11-17T12:00:00Z".parse().unwrap(), Duration::from_secs(120)).unwrap();
    runtime.block_on(collection.observe(&home, &team, None)).unwrap();
    let facts = &collection.summary.git[0];
    assert_eq!(facts.uncommitted_files, vec![PathBuf::from("new café\nname.txt")]);
    assert_eq!(
        facts.harness_refs,
        vec![
            format!("refs/team-agents/published/feature/café {}", facts.tip),
            format!("refs/team-agents/reviewed/feature/café {}", facts.tip),
        ]
    );
    assert_eq!(facts.lead_contains_tip, Some(true));
    assert_eq!(
        facts
            .commits_over_base
            .iter()
            .map(|commit| commit.subject.as_str())
            .collect::<Vec<_>>(),
        vec!["Collect café"]
    );
    let artifact = collection
        .artifacts
        .iter()
        .find(|(path, _)| path == &PathBuf::from("git").join(format!("{task}.txt")))
        .unwrap();
    assert_eq!(artifact.1, format!("{facts:#?}").as_bytes());
    assert_eq!(
        collection.assessment.lead_git.as_ref().map(|lead| lead.dirty),
        Some(true)
    );
}

#[test]
fn untracked_files_make_lead_dirty_without_becoming_tracked_changes() {
    use agent_core::config::AbsolutePath;
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap());
    let team = team();
    let task = team.crew().roster()[0].1.task().clone();
    let worktree = home.worktree_dir(team.repo(), &task);
    std::fs::create_dir_all(&worktree).unwrap();
    git(&worktree, &["init", "--initial-branch=main"]);
    git(&worktree, &["commit", "--allow-empty", "-m", "Base"]);
    std::fs::write(worktree.join("untracked.txt"), "untracked\n").unwrap();
    std::fs::write(
        home.config_file(),
        "[repos.example]\nbase_branch = \"main\"\ngate = [\"true\"]\n",
    )
    .unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut collection =
        Collection::new(&team, "2026-11-17T12:00:00Z".parse().unwrap(), Duration::from_secs(120)).unwrap();
    runtime.block_on(collection.observe(&home, &team, None)).unwrap();
    assert_eq!(collection.summary.git[0].uncommitted_files, Vec::<PathBuf>::new());
    assert_eq!(
        collection.assessment.lead_git.as_ref().map(|lead| lead.dirty),
        Some(true)
    );
}

#[test]
fn single_git_listing_per_worktree_reused_for_untracked_metadata() {
    use agent_core::config::AbsolutePath;
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap());
    let team = team();
    let task = team.crew().roster()[0].1.task().clone();
    let worktree = home.worktree_dir(team.repo(), &task);
    std::fs::create_dir_all(&worktree).unwrap();
    git(&worktree, &["init", "--initial-branch=main"]);
    git(&worktree, &["commit", "--allow-empty", "-m", "Base"]);
    std::fs::write(worktree.join("untracked_file.txt"), "content\n").unwrap();
    std::fs::write(
        home.config_file(),
        "[repos.example]\nbase_branch = \"main\"\ngate = [\"true\"]\n",
    )
    .unwrap();

    let fake_git = dir.path().join("fake-git");
    let log_file = dir.path().join("git-invocations.log");
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"{}\"\nexec git \"$@\"\n",
        log_file.display()
    );
    std::fs::write(&fake_git, script).unwrap();
    std::fs::set_permissions(&fake_git, std::fs::Permissions::from_mode(0o755)).unwrap();

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut collection =
        Collection::new(&team, "2026-11-17T12:00:00Z".parse().unwrap(), Duration::from_secs(120)).unwrap();
    collection.git_program = fake_git;
    runtime.block_on(collection.observe(&home, &team, None)).unwrap();

    let log_content = std::fs::read_to_string(&log_file).unwrap_or_default();
    let invocations: Vec<&str> = log_content.lines().collect();
    let untracked_listings: Vec<_> = invocations
        .iter()
        .filter(|line| line.contains(&worktree.to_string_lossy().into_owned()) && line.contains("--untracked-files"))
        .collect();
    assert_eq!(
        untracked_listings.len(),
        1,
        "must execute exactly one git listing for untracked files across collection: {invocations:#?}"
    );
    assert!(
        !invocations
            .iter()
            .any(|line| line.contains(&worktree.to_string_lossy().into_owned()) && line.contains("ls-files")),
        "must not invoke ls-files or separate untracked walks: {invocations:#?}"
    );

    let newest = &collection.summary.git[0].newest_untracked;
    assert_eq!(newest.len(), 1);
    assert_eq!(newest[0].path, PathBuf::from("untracked_file.txt"));
}

#[test]
fn rejects_malformed_porcelain_records_including_missing_rename_sources() {
    for bytes in [b"invalid\0".as_slice(), b"R  destination\0".as_slice()] {
        assert!(matches!(parse_status(bytes), Err(ObservationError::StatusFields)));
    }
}

#[test]
fn porcelain_paths_are_lossless_and_rename_sources_are_not_changes() {
    let cases = [
        (b"".as_slice(), Vec::<PathBuf>::new()),
        (b" M ordinary.txt\0".as_slice(), vec![PathBuf::from("ordinary.txt")]),
        (
            b"R  destination\0source\0?? ignored\0".as_slice(),
            vec![PathBuf::from("destination")],
        ),
        (b" C copy\0source\0".as_slice(), vec![PathBuf::from("copy")]),
        (
            b"A  \xff\n.txt\0".as_slice(),
            vec![PathBuf::from(OsString::from_vec(b"\xff\n.txt".to_vec()))],
        ),
    ];
    for (bytes, expected) in cases {
        assert_eq!(parse_status(bytes).unwrap(), expected);
    }
}

#[test]
fn git_failure_presentation_escapes_bytes_as_readable_text() {
    let error = ObservationError::Git {
        exit: ExitReport::Exited { code: 128 },
        stderr: b"fatal: missing \xff\n".to_vec(),
    };
    assert_eq!(
        error.to_string(),
        r#"read-only git command exited Exited { code: 128 }: "fatal: missing \xFF\n""#
    );
}

#[test]
fn last_run_endings_are_diagnostic_prose() {
    use agent_core::state::RunEnd;
    use agent_core::status::RunOutcome;
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&dir.path().to_str().unwrap().parse().unwrap());
    let team = team();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let cases = [
        (
            RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
            "reported DONE",
        ),
        (
            RunEnd::NoStatus { exit_code: Some(128) },
            "without a status, exited with 128",
        ),
        (
            RunEnd::NoStatus { exit_code: None },
            "without a status, terminated by signal",
        ),
        (RunEnd::QuotaExhausted { resets_at: None }, "quota exhausted"),
        (
            RunEnd::QuotaExhausted {
                resets_at: Some("2026-11-18T12:00:00Z".parse().unwrap()),
            },
            "resets at 2026-11-18",
        ),
        (RunEnd::RateLimited, "rate limited"),
        (RunEnd::Hung, "stopped by the watchdog"),
        (RunEnd::TurnLimit, "turn limit reached"),
        (RunEnd::Stopped, "stopped by the human"),
    ];
    for (end, expected) in cases {
        let mut member = team.crew().roster()[0].1.clone();
        member
            .begin_run(
                "run-20261117-120001-a1b2".parse().unwrap(),
                "2026-11-17T12:00:01Z".parse().unwrap(),
                None,
            )
            .unwrap();
        member.end_run("2026-11-17T12:00:02Z".parse().unwrap(), end).unwrap();
        std::fs::create_dir_all(home.task_dir(member.task())).unwrap();
        let mut collection =
            Collection::new(&team, "2026-11-17T12:01:00Z".parse().unwrap(), Duration::from_secs(120)).unwrap();
        runtime.block_on(collection.task(&home, &member, Role::Solo)).unwrap();
        let detail = collection.summary.tasks[0].last_run_end_detail.as_ref().unwrap();
        assert!(detail.contains(expected), "expected {expected}: {detail}");
        assert!(detail.contains("ended"));
        assert!(!detail.contains("Timestamp("));
    }
}

#[test]
fn questions_are_numeric_and_gate_tails_name_source_and_time() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&dir.path().to_str().unwrap().parse().unwrap());
    let team = team();
    let member = team.crew().roster()[0].1;
    let task_dir = home.task_dir(member.task());
    std::fs::create_dir_all(&task_dir).unwrap();
    let question = "# Questions\n\n## 1. Proceed?\na) yes\n\n**Recommended:** a)\n\n**Verdict:**\n";
    for n in [10, 1, 2] {
        std::fs::write(task_dir.join(format!("questions-{n}.md")), question).unwrap();
        std::fs::write(task_dir.join(format!("gate-{n}.log")), format!("output {n}\n")).unwrap();
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut collection =
        Collection::new(&team, "2026-11-17T12:00:00Z".parse().unwrap(), Duration::from_secs(120)).unwrap();
    runtime.block_on(collection.task(&home, member, Role::Solo)).unwrap();
    let questions = &collection.summary.tasks[0].questions.as_ref().unwrap().content;
    assert!(questions.find("questions-1.md").unwrap() < questions.find("questions-2.md").unwrap());
    assert!(questions.find("questions-2.md").unwrap() < questions.find("questions-10.md").unwrap());
    let tails = &collection.summary.gate[0].recent_output_tails;
    assert!(tails[0].contains("gate-10.log"), "{tails:?}");
    assert!(
        tails
            .iter()
            .all(|tail| tail.contains("modified:") && !tail.contains("+00:00")),
        "{tails:?}"
    );
}

#[test]
fn git_read_failures_are_prose_with_the_first_error_line() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&dir.path().to_str().unwrap().parse().unwrap());
    let team = team();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut collection =
        Collection::new(&team, "2026-11-17T12:00:00Z".parse().unwrap(), Duration::from_secs(120)).unwrap();
    collection.summary.tasks.push(TaskSummaryFacts {
        id: team.crew().roster()[0].1.task().clone(),
        agent: "codex-1".parse().unwrap(),
        role: Role::Solo,
        status: team.crew().roster()[0].1.status(),
        run_count: 0,
        last_run_started: None,
        last_run_ended: None,
        last_activity: None,
        last_run_end_detail: None,
        tools: agent_core::debug_summary::ToolCalls::default(),
        earlier_tools: Vec::new(),
        reminder: None,
        questions: None,
    });
    runtime.block_on(collection.git(&home, &team));
    let failure = collection
        .assessment
        .unreadable
        .iter()
        .find(|part| part.part.starts_with("worktree"))
        .unwrap();
    assert!(failure.reason.contains("exited with 128: fatal:"), "{}", failure.reason);
    assert!(!failure.reason.contains("Exited {"));
    assert!(!failure.part.contains('"'));
}

#[test]
fn member_unpublished_origin_ref_does_not_trigger_origin_differs_anomaly() {
    use agent_core::config::AbsolutePath;
    use agent_core::diagnostic_assessment::{Anomaly, assess};
    use agent_core::state::TeamMembers;

    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap());

    let team = Team::new(
        "team-20261117-120000-a1b2".parse().unwrap(),
        "example".parse().unwrap(),
        "2026-11-17T12:00:00Z".parse().unwrap(),
        MergeMode::Autopilot,
        TaskListText::new("Build.\n\n1. Feature\n[ ] 1.1 Diagnose café\n".to_owned()).unwrap(),
        Crew::team(TeamMembers {
            coordinator: Member::new(
                "task-20261117-120000-lea1".parse().unwrap(),
                Participant::Normal("codex-1".parse().unwrap()),
            ),
            members: vec![Member::new(
                "task-20261117-120000-mem1".parse().unwrap(),
                Participant::Normal("claude-1".parse().unwrap()),
            )],
            workers: vec![],
        })
        .unwrap(),
    );

    let lead_task = team.crew().roster()[0].1.task().clone();
    let member_task = team.crew().roster()[1].1.task().clone();

    let member_wt = home.worktree_dir(team.repo(), &member_task);
    std::fs::create_dir_all(&member_wt).unwrap();
    git(&member_wt, &["init", "--initial-branch=feature/member"]);
    git(&member_wt, &["commit", "--allow-empty", "-m", "Member work"]);

    let lead_wt = home.worktree_dir(team.repo(), &lead_task);
    std::fs::create_dir_all(&lead_wt).unwrap();
    git(&lead_wt, &["init", "--initial-branch=main"]);
    git(&lead_wt, &["commit", "--allow-empty", "-m", "Base"]);

    std::fs::write(
        home.config_file(),
        "[repos.example]\nbase_branch = \"main\"\ngate = [\"true\"]\n",
    )
    .unwrap();

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let mut collection =
        Collection::new(&team, "2026-11-17T12:00:00Z".parse().unwrap(), Duration::from_secs(120)).unwrap();
    runtime.block_on(collection.observe(&home, &team, None)).unwrap();

    let containment_failure = collection
        .assessment
        .unreadable
        .iter()
        .find(|part| part.part == format!("git containment {member_task}"))
        .expect("member object is absent from the independent lead clone");
    assert!(
        containment_failure.reason.contains("exited with 128:"),
        "{}",
        containment_failure.reason
    );

    let lead_branch = collection
        .assessment
        .branches
        .iter()
        .find(|b| b.task == lead_task)
        .unwrap();
    assert!(matches!(lead_branch.origin, Some(Origin::Missing)));

    let member_branch = collection
        .assessment
        .branches
        .iter()
        .find(|b| b.task == member_task)
        .unwrap();
    assert!(member_branch.origin.is_none());

    let anomalies = assess(&collection.assessment);
    assert!(
        anomalies
            .iter()
            .any(|a| matches!(a, Anomaly::OriginDiffers(name) if name.as_str() == "main"))
    );
    assert!(
        !anomalies
            .iter()
            .any(|a| matches!(a, Anomaly::OriginDiffers(name) if name.as_str() == "feature/member"))
    );
}

fn setup_merged_team() -> Team {
    use agent_core::state::{PullRequest, TeamMembers};

    let team = Team::new(
        "team-20261117-120000-a1b2".parse().unwrap(),
        "example".parse().unwrap(),
        "2026-11-17T12:00:00Z".parse().unwrap(),
        MergeMode::Autopilot,
        TaskListText::new("Build.\n\n1. Feature\n[ ] 1.1 Diagnose café\n".to_owned()).unwrap(),
        Crew::team(TeamMembers {
            coordinator: Member::new(
                "task-20261117-120000-lea1".parse().unwrap(),
                Participant::Normal("codex-1".parse().unwrap()),
            ),
            members: vec![Member::new(
                "task-20261117-120000-mem1".parse().unwrap(),
                Participant::Normal("claude-1".parse().unwrap()),
            )],
            workers: vec![],
        })
        .unwrap(),
    );

    let round_id: agent_core::ids::RoundId = "round-20261117-120000-r111".parse().unwrap();
    let pr = PullRequest {
        number: agent_core::state::PrNumber::new(std::num::NonZeroU32::new(1).unwrap()),
        branch: "agents/claude-1/task-20261117-120000-mem1-1.1".parse().unwrap(),
        opened_at: "2026-11-17T12:02:00Z".parse().unwrap(),
    };
    let mut team_val = serde_json::to_value(&team).unwrap();
    team_val["items"][0]["phase"] = serde_json::json!({
        "phase": "done",
        "completion": {
            "how": "merged",
            "pr": pr,
            "at": "2026-11-17T12:05:00Z"
        }
    });
    team_val["rounds"] = serde_json::json!([
        {
            "id": round_id,
            "item": "1.1",
            "opened_at": "2026-11-17T12:01:00Z",
            "state": {
                "status": "closed",
                "at": "2026-11-17T12:05:00Z",
                "how": "merged"
            }
        }
    ]);
    serde_json::from_value(team_val).unwrap()
}

#[test]
fn merged_removed_worktree_falls_back_to_checkout() {
    use agent_core::config::AbsolutePath;

    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap());

    let checkout_dir = tempfile::tempdir().unwrap();
    let checkout = checkout_dir.path();
    git(checkout, &["init", "--initial-branch=base"]);
    std::fs::write(checkout.join("file.txt"), "base content\n").unwrap();
    git(checkout, &["add", "file.txt"]);
    git(checkout, &["commit", "-m", "Base commit"]);

    git(checkout, &["branch", "agents/claude-1/task-20261117-120000-mem1-1.1"]);
    git(checkout, &["switch", "agents/claude-1/task-20261117-120000-mem1-1.1"]);
    std::fs::write(checkout.join("file.txt"), "member change\n").unwrap();
    git(checkout, &["add", "file.txt"]);
    git(checkout, &["commit", "-m", "Member commit"]);
    git(checkout, &["switch", "base"]);

    let team = setup_merged_team();
    let lead_task = team.crew().roster()[0].1.task().clone();
    let member_task = team.crew().roster()[1].1.task().clone();

    let lead_wt = home.worktree_dir(team.repo(), &lead_task);
    std::fs::create_dir_all(lead_wt.parent().unwrap()).unwrap();
    git(
        checkout,
        &[
            "worktree",
            "add",
            "-b",
            "agents/codex-1/task-20261117-120000-lea1",
            lead_wt.to_str().unwrap(),
            "base",
        ],
    );
    git(
        &lead_wt,
        &[
            "merge",
            "--no-ff",
            "agents/claude-1/task-20261117-120000-mem1-1.1",
            "-m",
            "Merge member",
        ],
    );

    std::fs::write(
        home.config_file(),
        "[repos.example]\nbase_branch = \"base\"\ngate = [\"true\"]\n",
    )
    .unwrap();

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let mut collection =
        Collection::new(&team, "2026-11-17T12:00:00Z".parse().unwrap(), Duration::from_secs(120)).unwrap();
    collection.checkout = Some(checkout.to_path_buf());
    collection.zone = agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC);
    runtime.block_on(collection.observe(&home, &team, None)).unwrap();

    let member_git = collection
        .summary
        .git
        .iter()
        .find(|g| g.task_id == member_task)
        .unwrap();
    assert_eq!(
        member_git.branch.as_str(),
        "agents/claude-1/task-20261117-120000-mem1-1.1"
    );
    assert_eq!(member_git.commits_over_base.len(), 1);
    assert_eq!(member_git.commits_over_base[0].subject, "Member commit");
    assert_eq!(member_git.uncommitted_files, Vec::<PathBuf>::new());
    assert_eq!(member_git.newest_untracked, Vec::new());
    let member_untracked_artifact = PathBuf::from("untracked").join(format!("{member_task}.txt"));
    assert!(
        !collection
            .artifacts
            .iter()
            .any(|(p, _)| p == &member_untracked_artifact)
    );

    let unreadable = &collection.assessment.unreadable;
    assert!(
        !unreadable.iter().any(|f| f.part.contains("task-20261117-120000-mem1")),
        "{unreadable:?}"
    );

    assert!(
        !unreadable
            .iter()
            .any(|f| f.part.contains("task-20261117-120000-mem1") || f.part.contains("untracked")),
        "{:?}",
        collection.assessment.unreadable
    );

    let note = collection
        .artifacts
        .iter()
        .find(|(path, _)| path == &PathBuf::from("git").join("removed-worktrees.txt"));
    assert!(note.is_some());
    assert_eq!(
        collection.git_notice.as_deref(),
        Some(
            "Worktrees for merged rounds were removed; retained branches and commits were collected from the repository checkout."
        )
    );
}

#[test]
fn empty_team_history_records_history_artifacts_without_read_failure() {
    use agent_core::config::AbsolutePath;

    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap());
    let team = team();
    let task = team.crew().roster()[0].1.task().clone();
    let worktree = home.worktree_dir(team.repo(), &task);
    std::fs::create_dir_all(&worktree).unwrap();
    git(&worktree, &["init", "--initial-branch=main"]);
    git(&worktree, &["commit", "--allow-empty", "-m", "Base"]);
    std::fs::write(
        home.config_file(),
        "[repos.example]\nbase_branch = \"main\"\ngate = [\"true\"]\n",
    )
    .unwrap();

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let mut collection =
        Collection::new(&team, "2026-11-17T12:00:00Z".parse().unwrap(), Duration::from_secs(120)).unwrap();
    runtime.block_on(collection.observe(&home, &team, None)).unwrap();

    assert_eq!(
        collection.summary.history_tail.as_deref(),
        Some("No history recorded for this team.")
    );
    assert!(
        !collection
            .assessment
            .unreadable
            .iter()
            .any(|f| f.part == "team history")
    );
    assert!(
        collection
            .artifacts
            .iter()
            .any(|(p, _)| p == &PathBuf::from("history.txt"))
    );
    assert!(
        collection
            .artifacts
            .iter()
            .any(|(p, _)| p == &PathBuf::from("history.jsonl"))
    );
}

#[test]
fn diagnostic_error_formats_git_process_status_and_stderr() {
    let err = ObservationError::Git {
        exit: ExitReport::Exited { code: 128 },
        stderr: b"fatal: bad object 1234\nextra details".to_vec(),
    };
    assert_eq!(
        diagnostic_error(&err),
        "read-only git command exited with 128: fatal: bad object 1234"
    );
}

#[test]
fn run_detail_formats_prose_with_zone() {
    use agent_core::state::RunEnd;
    use agent_core::status::RunOutcome;

    let state = RunState::Ended {
        at: "2026-11-17T12:00:00Z".parse().unwrap(),
        end: RunEnd::Reported {
            outcome: RunOutcome::Done,
        },
    };
    let offset = time::UtcOffset::from_hms(1, 0, 0).unwrap();
    assert_eq!(
        run_detail_at(&state, agent_core::local_time::Zone::Fixed(offset)),
        "ended, reported DONE, at 2026-11-17 13:00:00"
    );
}

#[tokio::test]
async fn removed_worktree_does_not_substitute_another_tasks_member_branch() {
    use agent_core::config::AbsolutePath;
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap());
    let team = setup_merged_team();
    let checkout = tempfile::tempdir().unwrap();
    git(checkout.path(), &["init", "--initial-branch=base"]);
    git(checkout.path(), &["commit", "--allow-empty", "-m", "Base"]);
    git(
        checkout.path(),
        &["branch", "agents/claude-1/task-20261117-120000-zzzz-item"],
    );
    let mut collection =
        Collection::new(&team, "2026-11-17T12:00:00Z".parse().unwrap(), Duration::from_secs(120)).unwrap();
    collection.checkout = Some(checkout.path().to_path_buf());
    collection.observe(&home, &team, None).await.unwrap();
    assert_eq!(collection.summary.git, vec![]);
}

#[tokio::test]
async fn worktree_metadata_failure_is_recorded_before_running_git() {
    use agent_core::config::AbsolutePath;
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap());
    let team = team();
    let task = team.crew().roster()[0].1.task();
    let path = home.worktree_dir(team.repo(), task);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&path, &path).unwrap();
    let mut collection =
        Collection::new(&team, "2026-11-17T12:00:00Z".parse().unwrap(), Duration::from_secs(120)).unwrap();
    collection.observe(&home, &team, None).await.unwrap();
    let failures: Vec<_> = collection
        .assessment
        .unreadable
        .iter()
        .filter(|part| part.part.starts_with("worktree metadata "))
        .collect();
    assert_eq!(failures.len(), 1);
    assert!(failures[0].reason.contains("Too many levels of symbolic links"));
}

#[test]
fn retained_reference_records_reject_missing_fields() {
    assert_eq!(
        ref_fields("refs/heads/feature abc123").unwrap(),
        ("refs/heads/feature", "abc123")
    );
    for line in ["", "refs/heads/feature", " refs", "refs/heads/feature "] {
        assert!(matches!(ref_fields(line), Err(ObservationError::RefFields)), "{line}");
    }
}

#[test]
fn numbered_artifact_order_is_transitive_with_backups_and_leading_zeroes() {
    let paths = [
        "questions-2.md",
        "questions-10.md",
        "questions-10.md.bak",
        "questions-02.md",
    ];
    for left in paths.map(Path::new) {
        for middle in paths.map(Path::new) {
            for right in paths.map(Path::new) {
                if numbered_order(left, middle).is_lt() && numbered_order(middle, right).is_lt() {
                    assert!(numbered_order(left, right).is_lt(), "{left:?} < {middle:?} < {right:?}");
                }
            }
        }
    }
    assert_ne!(
        numbered_order(Path::new(paths[0]), Path::new(paths[3])),
        std::cmp::Ordering::Equal
    );
}

#[tokio::test]
async fn gate_source_timestamp_includes_the_machine_offset() {
    use agent_core::config::AbsolutePath;
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap());
    let team = team();
    let member = team.crew().roster()[0].1;
    let task_dir = home.task_dir(member.task());
    std::fs::create_dir_all(&task_dir).unwrap();
    let path = task_dir.join("gate-1.log");
    std::fs::write(&path, "gate passed\n").unwrap();
    let at: Timestamp = "2026-11-17T12:00:00Z".parse().unwrap();
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(std::time::SystemTime::from(at.as_utc())))
        .unwrap();
    let mut collection = Collection::new(&team, at, Duration::from_secs(120)).unwrap();
    collection.zone = agent_core::local_time::Zone::Fixed(time::UtcOffset::from_hms(5, 30, 0).unwrap());
    collection.task(&home, member, Role::Solo).await.unwrap();
    let output = &collection.summary.gate[0].recent_output_tails[0];
    assert!(!output.contains("+05:30"), "{output}");
    assert!(output.contains("2026-11-17 17:30:00"), "{output}");
}

#[tokio::test]
async fn long_final_message_preserves_the_last_runs_reason_and_steps() {
    use agent_core::config::AbsolutePath;
    use agent_core::history::{AgentIdentity, Cut, Record, RunEndRecord, RunStart, RunWhy, SequencedRecord, Step};
    use agent_core::kinds::{CliKind, Tier};
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap());
    let mut team = team();
    let task = team.crew().roster()[0].1.task().clone();
    let at: Timestamp = "2026-11-17T12:00:00Z".parse().unwrap();
    let run: agent_core::ids::RunId = "run-20261117-120001-a1b2".parse().unwrap();
    team.begin_run(
        &task,
        agent_core::state::NewRun {
            id: run.clone(),
            at,
            session: None,
            rounds: vec![],
        },
    )
    .unwrap();
    let records = [
        Record::Run(Box::new(RunStart {
            run: run.clone(),
            team: team.id().clone(),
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
            why: RunWhy::WakeUp,
            prompt: "Please continue".to_owned(),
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
            end: RunEnd::Stopped,
            final_message: Some(format!("{} final café conclusion", "λ".repeat(150_000))),
        })),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, record)| SequencedRecord {
        sequence: u64::try_from(index).unwrap() + 1,
        at,
        team: team.id().clone(),
        rounds: vec![],
        record,
        cut: Cut::default(),
    })
    .collect::<Vec<_>>();
    let mut collection = Collection::new(&team, at, Duration::from_secs(120)).unwrap();
    collection
        .task(&home, team.crew().roster()[0].1, Role::Solo)
        .await
        .unwrap();
    collection.enrich_last_run_details(&records, &team);
    let summary = agent_core::debug_summary::render_command_summary(
        &collection.summary,
        agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
        str::to_owned,
    )
    .unwrap();
    assert!(
        summary.contains("Recorded café step"),
        "the step must survive the final-message budget"
    );
    assert!(
        summary.contains("a message or a board item woke the task"),
        "the reason must survive the final-message budget"
    );
    assert!(summary.contains("final café conclusion"));
}

#[tokio::test]
async fn retained_member_branch_uses_the_recorded_merged_item_not_lexical_order() {
    use agent_core::config::AbsolutePath;
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap());
    let checkout = tempfile::tempdir().unwrap();
    git(checkout.path(), &["init", "--initial-branch=base"]);
    git(checkout.path(), &["commit", "--allow-empty", "-m", "Base"]);
    let recorded = "agents/claude-1/task-20261117-120000-mem1-1.10";
    for branch in [recorded, "agents/claude-1/task-20261117-120000-mem1-1.9"] {
        git(checkout.path(), &["branch", branch]);
    }
    let mut value = serde_json::to_value(setup_merged_team()).unwrap();
    value["items"][0]["phase"]["completion"]["pr"]["branch"] = serde_json::json!(recorded);
    let team: Team = serde_json::from_value(value).unwrap();
    let mut collection =
        Collection::new(&team, "2026-11-17T12:00:00Z".parse().unwrap(), Duration::from_secs(120)).unwrap();
    collection.checkout = Some(checkout.path().to_owned());
    for (role, member) in team.crew().roster() {
        collection.task(&home, member, role).await.unwrap();
    }
    collection.git(&home, &team).await;
    assert_eq!(
        collection
            .summary
            .git
            .iter()
            .find(|facts| facts.task_id == *team.crew().roster()[1].1.task())
            .unwrap()
            .branch
            .as_str(),
        recorded
    );
}

#[tokio::test]
async fn earlier_merged_tasks_stay_readable_after_a_later_round_opens() {
    use agent_core::config::AbsolutePath;
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap());
    let checkout = tempfile::tempdir().unwrap();
    git(checkout.path(), &["init", "--initial-branch=base"]);
    git(checkout.path(), &["commit", "--allow-empty", "-m", "Base"]);
    git(
        checkout.path(),
        &["branch", "agents/claude-1/task-20261117-120000-mem1-1.1"],
    );
    let mut value = serde_json::to_value(setup_merged_team()).unwrap();
    value["task_list"] = serde_json::json!("Build.\n\n1. Feature\n[ ] 1.1 Diagnose café\n[ ] 1.2 Next item\n");
    value["items"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({"id":"1.2", "phase":{"phase":"pending"}}));
    let mut team: Team = serde_json::from_value(value).unwrap();
    team.open_round(
        "round-20261117-121000-r222".parse().unwrap(),
        Some("1.2".parse().unwrap()),
        "2026-11-17T12:10:00Z".parse().unwrap(),
    )
    .unwrap();
    let mut collection =
        Collection::new(&team, "2026-11-17T12:11:00Z".parse().unwrap(), Duration::from_secs(120)).unwrap();
    collection.checkout = Some(checkout.path().to_owned());
    for (role, member) in team.crew().roster() {
        collection.task(&home, member, role).await.unwrap();
    }
    collection.git(&home, &team).await;
    assert!(
        collection
            .summary
            .git
            .iter()
            .any(|facts| facts.task_id == *team.crew().roster()[1].1.task()),
        "the earlier merged member must remain readable"
    );
}

#[test]
fn general_collection_failure_has_no_machine_destination() {
    let team = team();
    let mut collection =
        Collection::new(&team, "2026-11-17T12:00:00Z".parse().unwrap(), Duration::from_secs(120)).unwrap();
    collection.failed("agent status", "daemon unavailable");
    assert_eq!(
        collection.assessment.unreadable[0].section,
        agent_core::debug_summary::SummarySection::CollectionFailures
    );
}

#[tokio::test]
async fn artifact_failures_use_the_sections_of_the_observed_parts() {
    use agent_core::config::AbsolutePath;
    use agent_core::debug_summary::SummarySection;
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap());
    let team = team();
    let member = team.crew().roster()[0].1;
    let mut collection =
        Collection::new(&team, "2026-11-17T12:00:00Z".parse().unwrap(), Duration::from_secs(120)).unwrap();
    std::fs::create_dir_all(home.records_dir(member.task())).unwrap();
    std::fs::write(home.gate_record_file(member.task()), b"invalid JSON").unwrap();
    collection.gate(&home, member.task()).await;
    assert_eq!(
        collection.assessment.unreadable.last().unwrap().section,
        SummarySection::GateRecords
    );
    let blocked = dir.path().join("not-a-directory");
    std::fs::write(&blocked, b"file").unwrap();
    collection
        .tree(blocked.join("child"), PathBuf::from("tasks"), member)
        .await;
    assert_eq!(
        collection.assessment.unreadable.last().unwrap().section,
        SummarySection::TaskDetails
    );
    collection.task(&home, member, Role::Solo).await.unwrap();
    collection.git(&home, &team).await;
    assert_eq!(
        collection.assessment.unreadable.last().unwrap().section,
        SummarySection::GitWorktrees
    );
}

#[tokio::test]
async fn redacts_complete_final_message_before_taking_its_tail() {
    use agent_core::config::AbsolutePath;
    use agent_core::history::{AgentIdentity, Cut, Record, RunEndRecord, RunStart, RunWhy, SequencedRecord, Step};
    use agent_core::kinds::{CliKind, Tier};
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap());
    let mut team = team();
    let task = team.crew().roster()[0].1.task().clone();
    let at: Timestamp = "2026-11-17T12:00:00Z".parse().unwrap();
    let run: agent_core::ids::RunId = "run-20261117-120001-a1b2".parse().unwrap();
    team.begin_run(
        &task,
        agent_core::state::NewRun {
            id: run.clone(),
            at,
            session: None,
            rounds: vec![],
        },
    )
    .unwrap();
    let records = [
        Record::Run(Box::new(RunStart {
            run: run.clone(),
            team: team.id().clone(),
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
            why: RunWhy::WakeUp,
            prompt: "Please continue".to_owned(),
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
            end: RunEnd::Stopped,
            final_message: Some(format!("prefix {}{}", "boundary-secret-suffix", "x".repeat(4080))),
        })),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, record)| SequencedRecord {
        sequence: u64::try_from(index).unwrap() + 1,
        at,
        team: team.id().clone(),
        rounds: vec![],
        record,
        cut: Cut::default(),
    })
    .collect::<Vec<_>>();
    let mut collection = Collection::new(&team, at, Duration::from_secs(120)).unwrap();
    collection
        .task(&home, team.crew().roster()[0].1, Role::Solo)
        .await
        .unwrap();
    collection.cut = SecretsCut::new(
        &agent_core::config::Secrets::parse("github_token = \"boundary-secret-suffix\"", 0o600).unwrap(),
        [],
    );
    collection.enrich_last_run_details(&records, &team);
    let summary = agent_core::debug_summary::render_command_summary(
        &collection.summary,
        agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
        str::to_owned,
    )
    .unwrap();
    assert!(
        !summary.contains("suffix"),
        "a secret suffix must not survive truncation"
    );
}

#[tokio::test]
async fn daemon_artifact_redacts_fields_before_debug_encoding() {
    let dir = tempfile::tempdir().unwrap();
    let team = team();
    let mut collection =
        Collection::new(&team, "2026-11-17T12:00:00Z".parse().unwrap(), Duration::from_secs(120)).unwrap();
    let secret = "quote\"secret\\café";
    let secrets = agent_core::config::Secrets::parse(
        &format!("github_token = {}", serde_json::to_string(secret).unwrap()),
        0o600,
    )
    .unwrap();
    collection.cut = SecretsCut::new(&secrets, []);
    collection.add_daemon(agent_core::debug_summary::DaemonSummary {
        pid: 42,
        started_at: None,
        cmdline: vec!["agent".to_owned(), secret.to_owned()],
        env_var_names: vec![secret.to_owned()],
        exe_path: secret.to_owned(),
        disk_newer_than_process: false,
        version: secret.to_owned(),
    });
    let result = persist(
        collection,
        SecretsCut::new(&secrets, []),
        dir.path().to_owned(),
        "bundle".to_owned(),
        "summary".to_owned(),
    )
    .await
    .unwrap();
    let artifact = std::fs::read_to_string(result.bundle_dir.join("daemon-process.txt")).unwrap();
    assert_eq!(artifact.matches("<cut>").count(), 4, "{artifact}");
    assert!(!artifact.contains("secret"), "{artifact}");
}

#[tokio::test]
async fn retained_member_branch_uses_run_round_when_pr_belongs_to_coordinator() {
    use agent_core::config::AbsolutePath;
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap());
    let checkout = tempfile::tempdir().unwrap();
    git(checkout.path(), &["init", "--initial-branch=base"]);
    git(checkout.path(), &["commit", "--allow-empty", "-m", "Base"]);
    let recorded = "agents/claude-1/task-20261117-120000-mem1-1.10";
    for branch in [recorded, "agents/claude-1/task-20261117-120000-mem1-1.9"] {
        git(checkout.path(), &["branch", branch]);
    }
    let mut value = serde_json::to_value(setup_merged_team()).unwrap();
    value["items"][0]["phase"]["completion"]["pr"]["branch"] =
        serde_json::json!("agents/codex-1/task-20261117-120000-lea1");
    value["task_list"] = serde_json::json!("Build.\n\n1. Feature\n[ ] 1.10 Diagnose café\n");
    value["items"][0]["id"] = serde_json::json!("1.10");
    value["rounds"][0]["item"] = serde_json::json!("1.10");
    let mut team: Team = serde_json::from_value(value).unwrap();
    let task = team.crew().roster()[1].1.task().clone();
    team.begin_run(
        &task,
        agent_core::state::NewRun {
            id: "run-20261117-120001-a1b2".parse().unwrap(),
            at: "2026-11-17T12:01:00Z".parse().unwrap(),
            session: None,
            rounds: vec!["round-20261117-120000-r111".parse().unwrap()],
        },
    )
    .unwrap();
    let mut collection =
        Collection::new(&team, "2026-11-17T12:00:00Z".parse().unwrap(), Duration::from_secs(120)).unwrap();
    collection.checkout = Some(checkout.path().to_owned());
    for (role, member) in team.crew().roster() {
        collection.task(&home, member, role).await.unwrap();
    }
    collection.git(&home, &team).await;
    assert_eq!(
        collection
            .summary
            .git
            .iter()
            .find(|facts| facts.task_id == *team.crew().roster()[1].1.task())
            .unwrap()
            .branch
            .as_str(),
        recorded
    );
}

#[tokio::test]
async fn untracked_observation_preserves_a_task_artifact_with_the_same_name() {
    use agent_core::config::AbsolutePath;
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap());
    let team = team();
    let task = team.crew().roster()[0].1.task().clone();
    let worktree = home.worktree_dir(team.repo(), &task);
    std::fs::create_dir_all(&worktree).unwrap();
    git(&worktree, &["init", "--initial-branch=main"]);
    git(&worktree, &["commit", "--allow-empty", "-m", "Base"]);
    std::fs::write(worktree.join("new.txt"), "new file").unwrap();
    std::fs::create_dir_all(home.task_dir(&task)).unwrap();
    std::fs::write(home.task_dir(&task).join("untracked.txt"), "retained task artifact").unwrap();
    let mut collection =
        Collection::new(&team, "2026-11-17T12:00:00Z".parse().unwrap(), Duration::from_secs(120)).unwrap();
    collection.observe(&home, &team, None).await.unwrap();
    let copied_path = PathBuf::from("tasks").join(task.as_str()).join("untracked.txt");
    let copied: Vec<_> = collection
        .artifacts
        .iter()
        .filter(|(path, _)| path == &copied_path)
        .collect();
    assert_eq!(
        copied.len(),
        1,
        "the generated observation must not overwrite or duplicate a task file"
    );
    assert_eq!(copied[0].1, b"retained task artifact");
    let generated_path = PathBuf::from("untracked").join(format!("{task}.txt"));
    let generated = collection
        .artifacts
        .iter()
        .find(|(path, _)| path == &generated_path)
        .unwrap();
    assert!(String::from_utf8(generated.1.clone()).unwrap().contains("new.txt"));
    let paths: std::collections::BTreeSet<_> = collection.artifacts.iter().map(|(path, _)| path).collect();
    assert_eq!(paths.len(), collection.artifacts.len());
}

/// The run start of `run` for `task` in `team`, as the history records it.
fn run_start(team: &Team, task: &TaskId, run: &agent_core::ids::RunId, at: Timestamp) -> agent_core::history::Record {
    use agent_core::history::{AgentIdentity, RunStart, RunWhy};
    use agent_core::kinds::{CliKind, Tier};
    agent_core::history::Record::Run(Box::new(RunStart {
        run: run.clone(),
        team: team.id().clone(),
        task: task.clone(),
        at,
        agent: AgentIdentity {
            name: "codex-1".to_owned(),
            tier: Tier::Normal,
            cli: CliKind::Codex,
            model: None,
        },
        role: Role::Solo,
        rounds: vec![],
        why: RunWhy::WakeUp,
        prompt: "Please continue".to_owned(),
        worktree: agent_core::config::AbsolutePath::try_from("/tmp/example".to_owned()).unwrap(),
        branch: "feature".parse().unwrap(),
        session: None,
    }))
}

#[tokio::test]
async fn the_summary_counts_the_tool_calls_of_a_tasks_last_run_from_its_steps() {
    use crate::history::Store as _;
    use agent_core::cli::ActivityEvent;
    use agent_core::config::AbsolutePath;
    use agent_core::history::{Cut, MaxTextBytes, Record, SequencedRecord, Step};
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap());
    let mut team = team();
    let task = team.crew().roster()[0].1.task().clone();
    let at: Timestamp = "2026-11-17T12:00:00Z".parse().unwrap();
    let run: agent_core::ids::RunId = "run-20261117-120001-a1b2".parse().unwrap();
    team.begin_run(
        &task,
        agent_core::state::NewRun {
            id: run.clone(),
            at,
            session: None,
            rounds: vec![],
        },
    )
    .unwrap();
    let mut database = crate::history::HistoryDb::open(&home.history_file(), MaxTextBytes::default()).unwrap();
    let call = |number: u32, name: &str| {
        Record::Step(Box::new(Step {
            run: run.clone(),
            number: std::num::NonZeroU32::new(number).unwrap(),
            at,
            event: ActivityEvent::ToolCall {
                name: name.to_owned(),
                summary: "doing it".to_owned(),
            },
        }))
    };
    database
        .write(&[
            run_start(&team, &task, &run, at),
            call(1, "mcp__serena__find_symbol"),
            call(2, "serena.find_referencing_symbols"),
            call(3, "Bash"),
            call(4, "mcp__agentbus__read_messages"),
        ])
        .unwrap();
    drop(database);
    let records = [SequencedRecord {
        sequence: 1,
        at,
        team: team.id().clone(),
        rounds: vec![],
        record: run_start(&team, &task, &run, at),
        cut: Cut::default(),
    }];
    let mut collection = Collection::new(&team, at, Duration::from_secs(120)).unwrap();
    collection
        .task(&home, team.crew().roster()[0].1, Role::Solo)
        .await
        .unwrap();
    collection.enrich_last_run_details(&records, &team);
    collection.enrich_run_tools(&home, &team).await.unwrap();
    let summary = agent_core::debug_summary::render_command_summary(
        &collection.summary,
        agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
        str::to_owned,
    )
    .unwrap();
    assert!(
        summary.contains("- Tool calls: 4 (serena 2, shell 1, other 1)"),
        "{summary}"
    );
}

#[tokio::test]
async fn the_summary_says_no_tool_when_the_steps_of_a_tasks_last_run_name_none() {
    use agent_core::config::AbsolutePath;
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap());
    let mut team = team();
    let task = team.crew().roster()[0].1.task().clone();
    let at: Timestamp = "2026-11-17T12:00:00Z".parse().unwrap();
    let run: agent_core::ids::RunId = "run-20261117-120001-a1b2".parse().unwrap();
    team.begin_run(
        &task,
        agent_core::state::NewRun {
            id: run,
            at,
            session: None,
            rounds: vec![],
        },
    )
    .unwrap();
    let mut collection = Collection::new(&team, at, Duration::from_secs(120)).unwrap();
    collection
        .task(&home, team.crew().roster()[0].1, Role::Solo)
        .await
        .unwrap();
    collection.enrich_last_run_details(&[], &team);
    collection.enrich_run_tools(&home, &team).await.unwrap();
    let summary = agent_core::debug_summary::render_command_summary(
        &collection.summary,
        agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
        str::to_owned,
    )
    .unwrap();
    assert!(summary.contains("- Tool calls: none recorded"), "{summary}");
}

#[test]
fn a_streamed_shell_command_counts_as_shell_and_a_file_edit_as_other() {
    use agent_core::cli::ActivityEvent;
    use agent_core::history::Step;
    let at: Timestamp = "2026-11-17T12:00:00Z".parse().unwrap();
    let run: agent_core::ids::RunId = "run-20261117-120001-a1b2".parse().unwrap();
    let step = |number: u32, event: ActivityEvent| Step {
        run: run.clone(),
        number: std::num::NonZeroU32::new(number).unwrap(),
        at,
        event,
    };
    let steps = [
        step(
            1,
            crate::cli::tool_activity("Bash", &serde_json::json!({"command": "ls"})),
        ),
        step(
            2,
            crate::cli::tool_activity("Edit", &serde_json::json!({"file_path": "src/lib.rs"})),
        ),
        step(
            3,
            crate::cli::tool_activity("mcp__serena__find_symbol", &serde_json::json!({"name_path": "run"})),
        ),
    ];

    assert_eq!(
        tool_calls_of(&steps),
        agent_core::debug_summary::ToolCalls {
            serena: 1,
            shell: 1,
            other: 1,
        }
    );
}

#[tokio::test]
async fn every_run_of_a_task_is_told_with_its_own_tool_calls() {
    use crate::history::Store as _;
    use agent_core::cli::ActivityEvent;
    use agent_core::config::AbsolutePath;
    use agent_core::history::{MaxTextBytes, Record, Step};
    use agent_core::state::RunEnd;
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap());
    let mut team = team();
    let task = team.crew().roster()[0].1.task().clone();
    let first: agent_core::ids::RunId = "run-20261117-120001-a1b2".parse().unwrap();
    let second: agent_core::ids::RunId = "run-20261117-130001-c3d4".parse().unwrap();
    let at: Timestamp = "2026-11-17T12:00:00Z".parse().unwrap();
    {
        let (_, mut member) = team.crew_mut().find_mut(&task).unwrap();
        member.begin_run(first.clone(), at, None).unwrap();
        member
            .end_run("2026-11-17T12:30:00Z".parse().unwrap(), RunEnd::Stopped)
            .unwrap();
        member
            .begin_run(second.clone(), "2026-11-17T13:00:00Z".parse().unwrap(), None)
            .unwrap();
    }
    let call = |run: &agent_core::ids::RunId, number: u32, name: &str| {
        Record::Step(Box::new(Step {
            run: run.clone(),
            number: std::num::NonZeroU32::new(number).unwrap(),
            at,
            event: ActivityEvent::ToolCall {
                name: name.to_owned(),
                summary: "doing it".to_owned(),
            },
        }))
    };
    let mut database = crate::history::HistoryDb::open(&home.history_file(), MaxTextBytes::default()).unwrap();
    database
        .write(&[
            run_start(&team, &task, &first, at),
            run_start(&team, &task, &second, at),
            call(&first, 1, "mcp__serena__find_symbol"),
            call(&first, 2, "Bash"),
            call(&second, 1, "mcp__agentbus__read_messages"),
        ])
        .unwrap();
    drop(database);
    let mut collection = Collection::new(&team, at, Duration::from_secs(120)).unwrap();
    collection
        .task(&home, team.crew().roster()[0].1, Role::Solo)
        .await
        .unwrap();
    collection.enrich_run_tools(&home, &team).await.unwrap();
    let summary = agent_core::debug_summary::render_command_summary(
        &collection.summary,
        agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
        str::to_owned,
    )
    .unwrap();
    assert!(
        summary.contains("- Tool calls of run `run-20261117-120001-a1b2`: 2 (serena 1, shell 1, other 0)\n"),
        "{summary}"
    );
    assert!(
        summary.contains("- Tool calls: 1 (serena 0, shell 0, other 1)\n"),
        "{summary}"
    );
}

#[tokio::test]
async fn a_run_that_was_reminded_is_told_where_and_with_only_the_serena_calls_after_it() {
    use crate::history::Store as _;
    use agent_core::cli::ActivityEvent;
    use agent_core::config::AbsolutePath;
    use agent_core::history::{EventRecord, HistoryEvent, MaxTextBytes, Record, Step};
    use agent_core::kinds::CliKind;
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap());
    let mut team = team();
    let task = team.crew().roster()[0].1.task().clone();
    let run: agent_core::ids::RunId = "run-20261117-120001-a1b2".parse().unwrap();
    let at: Timestamp = "2026-11-17T12:00:00Z".parse().unwrap();
    {
        let (_, mut member) = team.crew_mut().find_mut(&task).unwrap();
        member.begin_run(run.clone(), at, None).unwrap();
    }
    let step = |number: u32, event: ActivityEvent| {
        Record::Step(Box::new(Step {
            run: run.clone(),
            number: std::num::NonZeroU32::new(number).unwrap(),
            at,
            event,
        }))
    };
    let call = |number: u32, name: &str| {
        step(
            number,
            ActivityEvent::ToolCall {
                name: name.to_owned(),
                summary: "doing it".to_owned(),
            },
        )
    };
    let reminder = Record::Event(Box::new(EventRecord {
        at,
        team: team.id().clone(),
        rounds: Vec::new(),
        event: HistoryEvent::SerenaReminded {
            task: task.clone(),
            run: run.clone(),
            searches: 40,
            step: 2,
            cli: CliKind::Claude,
        },
    }));
    let mut database = crate::history::HistoryDb::open(&home.history_file(), MaxTextBytes::default()).unwrap();
    database
        .write(&[
            run_start(&team, &task, &run, at),
            call(1, "Bash"),
            call(2, "mcp__serena__list_dir"),
            reminder,
            call(3, "mcp__serena__find_symbol"),
            call(4, "Read"),
            call(5, "mcp__serena__get_symbols_overview"),
        ])
        .unwrap();
    drop(database);
    let mut collection = Collection::new(&team, at, Duration::from_secs(120)).unwrap();
    collection
        .task(&home, team.crew().roster()[0].1, Role::Solo)
        .await
        .unwrap();
    collection.enrich_run_tools(&home, &team).await.unwrap();

    let summary = agent_core::debug_summary::render_command_summary(
        &collection.summary,
        agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
        str::to_owned,
    )
    .unwrap();

    assert!(
        summary.contains("- Serena reminder: at 40 searches of code, 2 calls of Serena after\n"),
        "{summary}"
    );
}

#[tokio::test]
async fn a_run_without_a_reminder_tells_none() {
    use crate::history::Store as _;
    use agent_core::cli::ActivityEvent;
    use agent_core::config::AbsolutePath;
    use agent_core::history::{MaxTextBytes, Record, Step};
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap());
    let mut team = team();
    let task = team.crew().roster()[0].1.task().clone();
    let run: agent_core::ids::RunId = "run-20261117-120001-a1b2".parse().unwrap();
    let at: Timestamp = "2026-11-17T12:00:00Z".parse().unwrap();
    {
        let (_, mut member) = team.crew_mut().find_mut(&task).unwrap();
        member.begin_run(run.clone(), at, None).unwrap();
    }
    let mut database = crate::history::HistoryDb::open(&home.history_file(), MaxTextBytes::default()).unwrap();
    database
        .write(&[
            run_start(&team, &task, &run, at),
            Record::Step(Box::new(Step {
                run: run.clone(),
                number: std::num::NonZeroU32::new(1).unwrap(),
                at,
                event: ActivityEvent::ToolCall {
                    name: "Bash".to_owned(),
                    summary: "doing it".to_owned(),
                },
            })),
        ])
        .unwrap();
    drop(database);
    let mut collection = Collection::new(&team, at, Duration::from_secs(120)).unwrap();
    collection
        .task(&home, team.crew().roster()[0].1, Role::Solo)
        .await
        .unwrap();
    collection.enrich_run_tools(&home, &team).await.unwrap();

    let summary = agent_core::debug_summary::render_command_summary(
        &collection.summary,
        agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
        str::to_owned,
    )
    .unwrap();

    assert!(summary.contains("- Serena reminder: none\n"), "{summary}");
}

#[tokio::test]
async fn task_temporary_directory_size_is_reported_per_task() {
    use agent_core::config::AbsolutePath;
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap());
    let team = team();
    let task = team.crew().roster()[0].1.task().clone();
    let tmp = home.task_dir(&task).join("tmp");
    std::fs::create_dir_all(tmp.join("nested")).unwrap();
    std::fs::write(tmp.join("nested/file"), b"12345").unwrap();
    let mut collection =
        Collection::new(&team, "2026-11-17T12:00:00Z".parse().unwrap(), Duration::from_secs(120)).unwrap();
    collection.observe(&home, &team, None).await.unwrap();
    let lines = collection.sandbox.get(&task).expect("task lines");
    assert!(
        lines
            .lines()
            .any(|line| line == "Task temporary directory size: 5 bytes"),
        "the task's tmp is measured in its own line, got {lines:?}"
    );
}

#[tokio::test]
async fn run_temporary_directory_size_is_reported_per_task() {
    use agent_core::config::AbsolutePath;
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap());
    let team = team();
    let task = team.crew().roster()[0].1.task().clone();
    let socket_root = dir.path().join("tam");
    let run_tmp = socket_root.join(task.as_str());
    std::fs::create_dir_all(run_tmp.join("nested")).unwrap();
    std::fs::write(run_tmp.join("nested/file"), b"12345").unwrap();
    let mut collection =
        Collection::new(&team, "2026-11-17T12:00:00Z".parse().unwrap(), Duration::from_secs(120)).unwrap();
    collection.socket_root = socket_root;
    collection.observe(&home, &team, None).await.unwrap();
    let lines = collection.sandbox.get(&task).expect("task lines");
    assert!(
        lines
            .lines()
            .any(|line| line == "Run temporary directory size: 5 bytes"),
        "the run's private temporary directory is measured in its own line, got {lines:?}"
    );
}

#[test]
fn debug_collection_preserves_investigator_and_legacy_reviewer_roles() {
    use agent_core::config::AbsolutePath;
    for role in [None, Some(Role::Reviewer), Some(Role::Investigator)] {
        let mut json: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../agent-core/tests/fixtures/state-before-investigator-role.json"
        ))
        .unwrap();
        if let Some(role) = role {
            json["teams"][0]["reviewers"][0]["role"] = serde_json::to_value(role).unwrap();
        }
        let team: Team = serde_json::from_value(json["teams"][0].clone()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(&AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut collection =
            Collection::new(&team, "2026-11-11T15:31:00Z".parse().unwrap(), Duration::from_secs(120)).unwrap();
        runtime.block_on(collection.observe(&home, &team, None)).unwrap();
        let roles: Vec<_> = collection.summary.tasks.iter().map(|task| task.role).collect();
        assert_eq!(roles, vec![Role::Solo, role.unwrap_or(Role::Reviewer)]);
    }
}

#[tokio::test]
async fn debug_history_names_the_harness_cause_or_the_human_for_a_stop() {
    use agent_core::history::{Cut, Record, RunEndRecord, SequencedRecord};
    use agent_core::state::{NewRun, StopCause};
    for (cause, expected) in [
        (Some(StopCause::CommitCut), "stopped by the harness: commit_cut"),
        (None, "stopped by the human"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(&dir.path().to_str().unwrap().parse().unwrap());
        let mut team = team();
        let task = team.crew().roster()[0].1.task().clone();
        let run = "run-20261117-120001-a1b2".parse().unwrap();
        let at = "2026-11-17T12:01:00Z".parse().unwrap();
        team.begin_run(
            &task,
            NewRun {
                id: run,
                at,
                session: None,
                rounds: Vec::new(),
            },
        )
        .unwrap();
        team.find_mut(&task).unwrap().1.end_run(at, RunEnd::Stopped).unwrap();
        let run = team.crew().roster()[0].1.runs().last().unwrap().id().clone();
        let mut records = vec![Record::RunEnd(Box::new(RunEndRecord {
            run: run.clone(),
            at,
            end: RunEnd::Stopped,
            final_message: None,
        }))];
        if let Some(cause) = cause {
            records.push(Record::RunStopCause { run, cause });
        }
        let records = records
            .into_iter()
            .enumerate()
            .map(|(index, record)| SequencedRecord {
                sequence: u64::try_from(index).unwrap() + 1,
                at,
                team: team.id().clone(),
                rounds: Vec::new(),
                record,
                cut: Cut::default(),
            })
            .collect::<Vec<_>>();
        let mut collection = Collection::new(&team, at, Duration::from_secs(120)).unwrap();
        collection
            .task(&home, team.crew().roster()[0].1, Role::Solo)
            .await
            .unwrap();
        collection.enrich_last_run_details(&records, &team);
        let detail = collection.summary.tasks[0].last_run_end_detail.as_ref().unwrap();
        assert!(detail.lines().next().unwrap().contains(expected), "{detail}");
        assert!(detail.lines().skip(1).any(|line| line.contains(expected)), "{detail}");
        if cause.is_some() {
            assert!(!detail.contains("stopped by the human"), "{detail}");
        }
    }
}

#[tokio::test]
async fn debug_history_keeps_an_explicit_human_stop_cause_human() {
    use agent_core::history::{Cut, Record, RunEndRecord, SequencedRecord};
    use agent_core::state::{NewRun, StopCause};
    for (cause, expected) in [
        (Some(StopCause::Human), "stopped by the human"),
        (None, "stopped by the human"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(&dir.path().to_str().unwrap().parse().unwrap());
        let mut team = team();
        let task = team.crew().roster()[0].1.task().clone();
        let run = "run-20261117-120001-a1b2".parse().unwrap();
        let at = "2026-11-17T12:01:00Z".parse().unwrap();
        team.begin_run(
            &task,
            NewRun {
                id: run,
                at,
                session: None,
                rounds: Vec::new(),
            },
        )
        .unwrap();
        team.find_mut(&task).unwrap().1.end_run(at, RunEnd::Stopped).unwrap();
        let run = team.crew().roster()[0].1.runs().last().unwrap().id().clone();
        let mut records = vec![Record::RunEnd(Box::new(RunEndRecord {
            run: run.clone(),
            at,
            end: RunEnd::Stopped,
            final_message: None,
        }))];
        if let Some(cause) = cause {
            records.push(Record::RunStopCause { run, cause });
        }
        let records = records
            .into_iter()
            .enumerate()
            .map(|(index, record)| SequencedRecord {
                sequence: u64::try_from(index).unwrap() + 1,
                at,
                team: team.id().clone(),
                rounds: Vec::new(),
                record,
                cut: Cut::default(),
            })
            .collect::<Vec<_>>();
        let mut collection = Collection::new(&team, at, Duration::from_secs(120)).unwrap();
        collection
            .task(&home, team.crew().roster()[0].1, Role::Solo)
            .await
            .unwrap();
        collection.enrich_last_run_details(&records, &team);
        let detail = collection.summary.tasks[0].last_run_end_detail.as_ref().unwrap();
        assert!(detail.lines().next().unwrap().contains(expected), "{detail}");
        assert!(detail.lines().skip(1).any(|line| line.contains(expected)), "{detail}");
        assert!(!detail.contains("stopped by the harness"), "{detail}");
    }
}

#[test]
fn a_later_artifact_with_the_same_path_replaces_the_earlier_one() {
    let team = team();
    let mut collection =
        Collection::new(&team, "2026-11-17T12:00:00Z".parse().unwrap(), Duration::from_secs(120)).unwrap();
    collection.add("gate.json", b"advisory copy".to_vec());
    collection.add("gate.json", b"protected record".to_vec());
    assert_eq!(
        collection.artifacts,
        vec![(std::path::PathBuf::from("gate.json"), b"protected record".to_vec())]
    );
}

//! `agent debug` on the command line: parsing, validation, offline fallback, and end-to-end execution.

use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use agent_core::ids::{RoundId, TaskId, TeamId};

use super::*;

fn environment(home: &Path) -> Environment {
    Environment::new(Some(OsString::from(home)))
}

fn agent(environment: &Environment, args: &[&str]) -> (ExitCode, String, String) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_in(
        environment,
        std::iter::once("agent").chain(args.iter().copied()),
        &mut out,
        &mut err,
    )
    .unwrap();
    (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

use crate::fixtures::{at, repo, task, team_id, team_state};
use agent_core::config::AbsolutePath;
use agent_core::ids::ItemId;
use agent_core::state::State;
use agent_core::status::TaskStatus;
use agent_runtime::store::Home;

#[test]
fn debug_requires_target_argument() {
    let dir = tempfile::tempdir().unwrap();
    let (code, out, err) = agent(&environment(dir.path()), &["debug"]);

    assert_eq!(code, ExitCode::from(USAGE_ERROR));
    assert_eq!(out, "");
    assert!(
        err.contains("--round") || err.contains("--team") || err.contains("--task"),
        "{err}"
    );
}

#[test]
fn debug_rejects_conflicting_targets() {
    let dir = tempfile::tempdir().unwrap();
    let (code, out, err) = agent(
        &environment(dir.path()),
        &[
            "debug",
            "--round",
            "round-20261117-230000-aaaa",
            "--team",
            "team-20261117-230000-bbbb",
        ],
    );

    assert_eq!(code, ExitCode::from(USAGE_ERROR));
    assert_eq!(out, "");
    assert!(err.contains("cannot be used with"), "{err}");
}

#[test]
fn debug_parses_round_target() {
    let round: RoundId = "round-20261117-230000-q1w2".parse().unwrap();
    let invocation = parse_invocation(["agent", "debug", "--round", "round-20261117-230000-q1w2"]).unwrap();

    let Invocation::Debug(args) = invocation else {
        panic!("expected Debug invocation");
    };
    assert_eq!(args.round, Some(round));
    assert_eq!(args.team, None);
    assert_eq!(args.task, None);
}

#[test]
fn debug_parses_team_target() {
    let team: TeamId = "team-20261117-230000-t1e2".parse().unwrap();
    let invocation = parse_invocation(["agent", "debug", "--team", "team-20261117-230000-t1e2"]).unwrap();

    let Invocation::Debug(args) = invocation else {
        panic!("expected Debug invocation");
    };
    assert_eq!(args.round, None);
    assert_eq!(args.team, Some(team));
    assert_eq!(args.task, None);
}

#[test]
fn debug_parses_task_target() {
    let task: TaskId = "task-20261117-230000-a1b2".parse().unwrap();
    let invocation = parse_invocation(["agent", "debug", "--task", "task-20261117-230000-a1b2"]).unwrap();

    let Invocation::Debug(args) = invocation else {
        panic!("expected Debug invocation");
    };
    assert_eq!(args.round, None);
    assert_eq!(args.team, None);
    assert_eq!(args.task, Some(task));
}

#[test]
fn debug_parses_all_optional_flags() {
    let team: TeamId = "team-20261117-230000-t1e2".parse().unwrap();
    let invocation = parse_invocation([
        "agent",
        "debug",
        "--team",
        "team-20261117-230000-t1e2",
        "--out",
        "/tmp/debug-out",
        "--stale-minutes",
        "30",
        "--daemon-log",
        "/tmp/daemon.log",
    ])
    .unwrap();

    let Invocation::Debug(args) = invocation else {
        panic!("expected Debug invocation");
    };
    assert_eq!(args.team, Some(team));
    assert_eq!(args.out, Some(PathBuf::from("/tmp/debug-out")));
    assert_eq!(args.stale_minutes, Some(30));
    assert_eq!(args.daemon_log, Some(PathBuf::from("/tmp/daemon.log")));
}

#[test]
fn debug_offline_execution_succeeds_without_daemon() {
    let (_dir, home, _state, team, _lead_task, _member_task, _round) = setup_test_home();
    let (code, out, err) = agent(
        &environment(home.state_file().parent().unwrap()),
        &["debug", "--team", team.as_str()],
    );

    assert_eq!(code, ExitCode::SUCCESS, "stderr was: {err}");
    assert!(out.contains("Debug summary:"), "stdout was: {out}");
    let summary_path = find_summary(&home.root().join("debug")).unwrap().unwrap();
    let summary = std::fs::read_to_string(summary_path).unwrap();
    assert!(
        summary.contains("Could not collect agent status (daemon does not answer):"),
        "{summary}"
    );
}

fn run_git(dir: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=Fake",
            "-c",
            "user.email=fake@example.com",
        ])
        .args(args)
        .current_dir(dir)
        .status()
        .unwrap();
    assert!(status.success(), "git failed: {args:?}");
}

fn run_git_capture(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=Fake",
            "-c",
            "user.email=fake@example.com",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(output.status.success(), "git failed: {args:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn setup_test_home() -> (tempfile::TempDir, Home, State, TeamId, TaskId, TaskId, RoundId) {
    let dir = tempfile::tempdir().unwrap();
    let abs_path: AbsolutePath = dir.path().to_str().unwrap().parse().unwrap();
    let home = Home::new(&abs_path);
    let mut state = team_state();
    let team = team_id(0);
    let lead_task = task(1);
    let member_task = task(2);
    let round: RoundId = "round-20261111-153001-k3x9".parse().unwrap();
    let item_id: ItemId = "1.1".parse().unwrap();
    state.open_round(&team, round.clone(), Some(item_id), at(1)).unwrap();

    std::fs::create_dir_all(home.tasks_dir()).unwrap();
    std::fs::create_dir_all(home.task_dir(&lead_task)).unwrap();
    std::fs::create_dir_all(home.task_dir(&member_task)).unwrap();

    let repo_dir = home.worktrees_dir().join(repo().as_str());
    std::fs::create_dir_all(&repo_dir).unwrap();
    let lead_wt = home.worktree_dir(&repo(), &lead_task);
    let member_wt = home.worktree_dir(&repo(), &member_task);

    run_git(&repo_dir, &["init", "-q", "-b", "main", lead_wt.to_str().unwrap()]);
    run_git(
        &lead_wt,
        &["commit", "-q", "--allow-empty", "-m", "initial lead commit"],
    );

    run_git(
        &lead_wt,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "agents/claude-1/item-1-1",
            member_wt.to_str().unwrap(),
        ],
    );
    run_git(&member_wt, &["commit", "-q", "--allow-empty", "-m", "member work"]);

    std::fs::write(home.state_file(), state.to_json().unwrap()).unwrap();
    std::fs::write(home.secrets_file(), "").unwrap();
    std::fs::set_permissions(home.secrets_file(), std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(home.config_file(), "").unwrap();

    (dir, home, state, team, lead_task, member_task, round)
}

fn git_head_path(worktree: &Path) -> PathBuf {
    let git_path = worktree.join(".git");
    if git_path.is_dir() {
        git_path.join("HEAD")
    } else {
        let content = std::fs::read_to_string(&git_path).unwrap();
        let gitdir = content
            .lines()
            .find_map(|line| line.strip_prefix("gitdir: "))
            .unwrap()
            .trim();
        PathBuf::from(gitdir).join("HEAD")
    }
}

fn find_summary(out_dir: &Path) -> Result<Option<PathBuf>, std::io::Error> {
    if out_dir.join("SUMMARY.md").exists() {
        return Ok(Some(out_dir.join("SUMMARY.md")));
    }
    for entry in std::fs::read_dir(out_dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() && path.join("SUMMARY.md").exists() {
            return Ok(Some(path.join("SUMMARY.md")));
        }
    }
    Ok(None)
}

fn collect_files(dir: &Path) -> Result<Vec<PathBuf>, std::io::Error> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            files.extend(collect_files(&path)?);
        } else {
            files.push(path);
        }
    }
    Ok(files)
}

#[test]
fn debug_round_team_and_task_resolve_same_team() {
    let (_dir, home, _state, team, lead_task, member_task, round) = setup_test_home();
    let env = environment(home.state_file().parent().unwrap());
    let out_dir = tempfile::tempdir().unwrap();

    let (code1, out1, err1) = agent(
        &env,
        &[
            "debug",
            "--team",
            team.as_str(),
            "--out",
            out_dir.path().to_str().unwrap(),
        ],
    );
    assert_eq!(code1, ExitCode::SUCCESS, "stderr was: {err1}");
    assert!(out1.contains("Debug summary:"), "stdout was: {out1}");

    let (code2, out2, err2) = agent(
        &env,
        &[
            "debug",
            "--round",
            round.as_str(),
            "--out",
            out_dir.path().to_str().unwrap(),
        ],
    );
    assert_eq!(code2, ExitCode::SUCCESS, "stderr was: {err2}");
    assert!(out2.contains("Debug summary:"), "stdout was: {out2}");

    let (code3, out3, err3) = agent(
        &env,
        &[
            "debug",
            "--task",
            lead_task.as_str(),
            "--out",
            out_dir.path().to_str().unwrap(),
        ],
    );
    assert_eq!(code3, ExitCode::SUCCESS, "stderr was: {err3}");
    assert!(out3.contains("Debug summary:"), "stdout was: {out3}");

    let (code4, out4, err4) = agent(
        &env,
        &[
            "debug",
            "--task",
            member_task.as_str(),
            "--out",
            out_dir.path().to_str().unwrap(),
        ],
    );
    assert_eq!(code4, ExitCode::SUCCESS, "stderr was: {err4}");
    assert!(out4.contains("Debug summary:"), "stdout was: {out4}");
    for output in [&out1, &out2, &out3, &out4] {
        let path = output
            .lines()
            .find_map(|line| line.strip_prefix("Debug summary: "))
            .unwrap();
        let summary = std::fs::read_to_string(path).unwrap();
        assert!(
            summary.contains(&format!("Team `{team}` (repository `{}`)", repo())),
            "{summary}"
        );
    }
}

#[test]
fn debug_failed_task_and_unanswered_questions() {
    let (_dir, home, mut state, team, _lead_task, member_task, _round) = setup_test_home();
    let (_role, mut found) = state.find_task_mut(&member_task).unwrap();
    found.transition(TaskStatus::Running).unwrap();
    found.transition(TaskStatus::Failed).unwrap();
    std::fs::write(home.state_file(), state.to_json().unwrap()).unwrap();

    let question_file = home.task_dir(&member_task).join("questions-1.md");
    std::fs::write(
        &question_file,
        "# Questions — task\n\n## 1. Proceed?\na) Yes\nb) No\n\n**Recommended:** a)\n\n**Verdict:**\n",
    )
    .unwrap();

    let env = environment(home.state_file().parent().unwrap());
    let out_dir = tempfile::tempdir().unwrap();
    let (code, out, err) = agent(
        &env,
        &[
            "debug",
            "--team",
            team.as_str(),
            "--out",
            out_dir.path().to_str().unwrap(),
        ],
    );
    assert_eq!(code, ExitCode::SUCCESS, "stderr was: {err}");
    assert!(out.contains("Debug summary:"), "stdout was: {out}");

    let summary_path = find_summary(out_dir.path()).unwrap().expect("SUMMARY.md should exist");
    let summary = std::fs::read_to_string(&summary_path).unwrap();
    assert!(summary.contains(&format!("Task {member_task} is failed.")), "{summary}");
    assert!(
        summary.contains(&format!(
            "Questions file {:?} has no answer yet.",
            question_file.as_os_str()
        )),
        "{summary}"
    );
}

#[test]
fn debug_done_lead_lacking_unfinished_member_branch() {
    let (_dir, home, mut state, team, lead_task, member_task, _round) = setup_test_home();
    let (_role, mut lead) = state.find_task_mut(&lead_task).unwrap();
    lead.transition(TaskStatus::Running).unwrap();
    lead.transition(TaskStatus::Done).unwrap();
    state
        .team_mut(&team)
        .unwrap()
        .item_mut("1.1".parse().unwrap())
        .unwrap()
        .advance(agent_core::state::ItemPhase::InProgress {
            assignee: "claude-1".parse().unwrap(),
            branch: "agents/claude-1/item-1-1".parse().unwrap(),
        })
        .unwrap();
    std::fs::write(home.state_file(), state.to_json().unwrap()).unwrap();
    let member_wt = home.worktree_dir(&repo(), &member_task);
    std::fs::write(member_wt.join("unmerged.txt"), "unmerged content").unwrap();
    run_git(&member_wt, &["add", "unmerged.txt"]);
    run_git(&member_wt, &["commit", "-q", "-m", "unmerged member commit"]);

    let env = environment(home.state_file().parent().unwrap());
    let out_dir = tempfile::tempdir().unwrap();
    let (code, _out, err) = agent(
        &env,
        &[
            "debug",
            "--team",
            team.as_str(),
            "--out",
            out_dir.path().to_str().unwrap(),
        ],
    );
    assert_eq!(code, ExitCode::SUCCESS, "stderr was: {err}");

    let summary_path = find_summary(out_dir.path()).unwrap().expect("SUMMARY.md should exist");
    let summary = std::fs::read_to_string(&summary_path).unwrap();
    assert!(
        summary.contains("The lead branch does not contain assigned unfinished branch agents/claude-1/item-1-1."),
        "summary was: {summary}"
    );
}

#[test]
fn debug_removed_worktree_reports_read_failure_and_rest_continues() {
    let (_dir, home, _state, team, lead_task, member_task, _round) = setup_test_home();
    let member_wt = home.worktree_dir(&repo(), &member_task);
    std::fs::remove_dir_all(&member_wt).unwrap();

    let env = environment(home.state_file().parent().unwrap());
    let out_dir = tempfile::tempdir().unwrap();
    let (code, _out, err) = agent(
        &env,
        &[
            "debug",
            "--team",
            team.as_str(),
            "--out",
            out_dir.path().to_str().unwrap(),
        ],
    );
    assert_eq!(code, ExitCode::SUCCESS, "stderr was: {err}");

    let summary_path = find_summary(out_dir.path()).unwrap().expect("SUMMARY.md should exist");
    let summary = std::fs::read_to_string(&summary_path).unwrap();
    assert!(
        summary.contains(&format!("Could not collect worktree {}:", member_wt.display())),
        "summary was: {summary}"
    );
    let bundle = summary_path.parent().unwrap();
    assert!(bundle.join("git").join(format!("{lead_task}.txt")).is_file());
    assert!(!bundle.join("git").join(format!("{member_task}.txt")).exists());
    assert!(summary.contains(&format!("### Task `{lead_task}`")), "{summary}");
}

#[test]
fn debug_redaction_secrets_prompt_raw_stdout_and_env_values() {
    let (_dir, home, _state, team, _lead_task, member_task, _round) = setup_test_home();
    let secret_token = "ghp_supersecret1234567890abcdef";
    let secrets_content =
        format!("github_token = \"{secret_token}\"\n[agent_env]\nAPI_KEY = \"sk-supersecret9876543210\"\n");
    std::fs::write(home.secrets_file(), secrets_content).unwrap();
    std::fs::set_permissions(home.secrets_file(), std::fs::Permissions::from_mode(0o600)).unwrap();

    let prompt_file = home.task_dir(&member_task).join("prompt.md");
    std::fs::write(&prompt_file, format!("Prompt with {secret_token} inside")).unwrap();

    let raw_file = home.task_dir(&member_task).join("activity.jsonl");
    std::fs::write(&raw_file, format!("{{\"text\":\"output with {secret_token}\"}}\n")).unwrap();

    let daemon_log = home.state_file().parent().unwrap().join("daemon.log");
    std::fs::write(&daemon_log, format!("log with {secret_token}\n")).unwrap();

    let env = environment(home.state_file().parent().unwrap());
    let out_dir = tempfile::tempdir().unwrap();
    let (code, _out, err) = agent(
        &env,
        &[
            "debug",
            "--team",
            team.as_str(),
            "--out",
            out_dir.path().to_str().unwrap(),
        ],
    );
    assert_eq!(code, ExitCode::SUCCESS, "stderr was: {err}");

    let all_files = collect_files(out_dir.path()).unwrap();
    assert!(!all_files.is_empty(), "debug bundle should produce files");
    for file in all_files {
        let content = std::fs::read_to_string(&file).unwrap();
        assert!(
            !content.contains(secret_token),
            "file {} contained unredacted secret!",
            file.display()
        );
    }
}

#[test]
fn debug_strict_missing_secrets_no_output_directory() {
    let (_dir, home, _state, team, _lead_task, _member_task, _round) = setup_test_home();
    std::fs::remove_file(home.secrets_file()).unwrap();

    let env = environment(home.state_file().parent().unwrap());
    let out_dir = tempfile::tempdir().unwrap();
    let bundle_parent = out_dir.path().join("bundle_parent");
    std::fs::create_dir_all(&bundle_parent).unwrap();

    let (code, _out, err) = agent(
        &env,
        &[
            "debug",
            "--team",
            team.as_str(),
            "--out",
            bundle_parent.to_str().unwrap(),
        ],
    );
    assert_ne!(code, ExitCode::SUCCESS);
    assert!(err.contains("secrets") || err.contains("Secrets"), "stderr was: {err}");

    let entries: Vec<_> = std::fs::read_dir(&bundle_parent)
        .unwrap()
        .map(|res| res.unwrap().path())
        .collect();
    assert!(
        entries.is_empty(),
        "no bundle directory should be created when secrets are unreadable"
    );
}

#[test]
fn debug_home_state_tasks_and_git_refs_unchanged() {
    let (_dir, home, _state, team, lead_task, member_task, _round) = setup_test_home();
    let env = environment(home.state_file().parent().unwrap());

    let state_before = std::fs::read(home.state_file()).unwrap();
    let lead_wt = home.worktree_dir(&repo(), &lead_task);
    let member_wt = home.worktree_dir(&repo(), &member_task);
    let lead_git_head_before = std::fs::read(git_head_path(&lead_wt)).unwrap();
    let member_git_head_before = std::fs::read(git_head_path(&member_wt)).unwrap();

    let out_dir = tempfile::tempdir().unwrap();
    let (code, _out, err) = agent(
        &env,
        &[
            "debug",
            "--team",
            team.as_str(),
            "--out",
            out_dir.path().to_str().unwrap(),
        ],
    );
    assert_eq!(code, ExitCode::SUCCESS, "stderr was: {err}");

    let state_after = std::fs::read(home.state_file()).unwrap();
    assert_eq!(
        state_before, state_after,
        "state.json must not be modified by agent debug"
    );

    let lead_git_head_after = std::fs::read(git_head_path(&lead_wt)).unwrap();
    assert_eq!(
        lead_git_head_before, lead_git_head_after,
        "git HEAD must not be changed"
    );

    let member_git_head_after = std::fs::read(git_head_path(&member_wt)).unwrap();
    assert_eq!(
        member_git_head_before, member_git_head_after,
        "git HEAD must not be changed"
    );
}

#[tokio::test]
async fn debug_online_daemon_status_reuses_status_rendering() {
    let (_dir, home, state, team, _lead_task, _member_task, _round) = setup_test_home();
    let teams = vec![agent_core::protocol::TeamSummary::from(&state.teams()[0])];
    let listed = teams.clone();
    let _daemon = crate::testing::FakeDaemon::serve(&home.socket_file(), move |request| {
        crate::testing::Answer::Lines(vec![
            agent_core::protocol::Frame::Response(agent_core::protocol::Response::ok(
                request.id,
                agent_core::protocol::Reply::Teams { teams: listed.clone() },
            ))
            .to_line()
            .unwrap(),
        ])
    });

    let status = crate::commands::debug::query_daemon_status(&home, &Target::Team(team))
        .await
        .unwrap()
        .unwrap();
    let expected = crate::commands::status::render(&teams);
    assert_eq!(status, expected);
}

#[test]
fn debug_done_lead_with_uncontained_member_branch_reports_exact_unmerged_anomaly() {
    let (_dir, home, mut state, team, lead_task, member_task, _round) = setup_test_home();

    // Transition lead task to Done
    let (_role, mut lead_found) = state.find_task_mut(&lead_task).unwrap();
    lead_found.transition(TaskStatus::Running).unwrap();
    lead_found.transition(TaskStatus::Done).unwrap();

    // Advance item 1.1 to InProgress on member's branch
    let item_id: ItemId = "1.1".parse().unwrap();
    state
        .team_mut(&team)
        .unwrap()
        .item_mut(item_id)
        .unwrap()
        .advance(agent_core::state::ItemPhase::InProgress {
            assignee: "claude-1".parse().unwrap(),
            branch: "agents/claude-1/item-1-1".parse().unwrap(),
        })
        .unwrap();

    std::fs::write(home.state_file(), state.to_json().unwrap()).unwrap();

    // Member worktree creates an unmerged commit not contained in lead branch
    let member_wt = home.worktree_dir(&repo(), &member_task);
    std::fs::write(member_wt.join("unmerged_feature.txt"), "feature content").unwrap();
    run_git(&member_wt, &["add", "unmerged_feature.txt"]);
    run_git(&member_wt, &["commit", "-q", "-m", "unmerged feature commit"]);

    let env = environment(home.state_file().parent().unwrap());
    let out_dir = tempfile::tempdir().unwrap();
    let (code, _out, err) = agent(
        &env,
        &[
            "debug",
            "--team",
            team.as_str(),
            "--out",
            out_dir.path().to_str().unwrap(),
        ],
    );
    assert_eq!(code, ExitCode::SUCCESS, "stderr was: {err}");

    let summary_path = find_summary(out_dir.path()).unwrap().expect("SUMMARY.md should exist");
    let summary = std::fs::read_to_string(&summary_path).unwrap();
    assert!(
        summary.contains("The lead branch does not contain assigned unfinished branch agents/claude-1/item-1-1."),
        "summary was: {summary}"
    );
}

#[test]
fn debug_rejects_unknown_target_with_exit_3_and_creates_no_directory() {
    let (_dir, home, _state, _team, _lead_task, _member_task, _round) = setup_test_home();
    let env = environment(home.state_file().parent().unwrap());
    let out_dir = tempfile::tempdir().unwrap();
    let bundle_parent = out_dir.path().join("bundle_parent");
    std::fs::create_dir_all(&bundle_parent).unwrap();

    let unknown_team = "team-20990101-000000-zzzz";
    let (code, _out, err) = agent(
        &env,
        &[
            "debug",
            "--team",
            unknown_team,
            "--out",
            bundle_parent.to_str().unwrap(),
        ],
    );
    assert_eq!(code, ExitCode::from(3), "stderr was: {err}");
    assert!(err.contains(unknown_team), "stderr was: {err}");

    let entries: Vec<_> = std::fs::read_dir(&bundle_parent)
        .unwrap()
        .map(|res| res.unwrap().path())
        .collect();
    assert!(
        entries.is_empty(),
        "no bundle directory should be created when target is unknown"
    );
}

#[test]
fn debug_snapshots_all_task_files_and_git_refs_intact() {
    let (_dir, home, _state, team, lead_task, member_task, _round) = setup_test_home();
    let env = environment(home.state_file().parent().unwrap());

    // Populate task artifacts for both lead and member
    let lead_dir = home.task_dir(&lead_task);
    std::fs::write(lead_dir.join("prompt.md"), "lead prompt text").unwrap();
    std::fs::write(lead_dir.join("activity.jsonl"), "{\"lead\":\"event\"}\n").unwrap();
    std::fs::write(lead_dir.join("meta.env"), "TASK_ID=lead\n").unwrap();

    let member_dir = home.task_dir(&member_task);
    std::fs::write(member_dir.join("prompt.md"), "member prompt text").unwrap();
    std::fs::write(member_dir.join("activity.jsonl"), "{\"member\":\"event\"}\n").unwrap();
    std::fs::write(member_dir.join("final-message.txt"), "Done item 1.1\n").unwrap();

    let lead_wt = home.worktree_dir(&repo(), &lead_task);
    let member_wt = home.worktree_dir(&repo(), &member_task);

    // Record git refs before debug runs
    let lead_refs_before = run_git_capture(&lead_wt, &["show-ref"]);
    let member_refs_before = run_git_capture(&member_wt, &["show-ref"]);

    let out_dir = tempfile::tempdir().unwrap();
    let (code, _out, err) = agent(
        &env,
        &[
            "debug",
            "--team",
            team.as_str(),
            "--out",
            out_dir.path().to_str().unwrap(),
        ],
    );
    assert_eq!(code, ExitCode::SUCCESS, "stderr was: {err}");

    // Verify git refs remain completely untouched
    let lead_refs_after = run_git_capture(&lead_wt, &["show-ref"]);
    let member_refs_after = run_git_capture(&member_wt, &["show-ref"]);
    assert_eq!(lead_refs_before, lead_refs_after, "lead git refs must not be modified");
    assert_eq!(
        member_refs_before, member_refs_after,
        "member git refs must not be modified"
    );

    // Verify bundle contains snapshots of task files
    let all_files = collect_files(out_dir.path()).unwrap();
    assert!(
        all_files
            .iter()
            .any(|f| f.ends_with("lead/prompt.md") || f.ends_with(format!("{}/prompt.md", lead_task.as_str()))),
        "bundle must snapshot lead task prompt"
    );
    assert!(
        all_files
            .iter()
            .any(|f| f.ends_with("member/prompt.md") || f.ends_with(format!("{}/prompt.md", member_task.as_str()))),
        "bundle must snapshot member task prompt"
    );
    assert!(
        all_files.iter().any(|f| f.ends_with("final-message.txt")),
        "bundle must snapshot member final-message.txt"
    );
}

#[tokio::test]
async fn debug_status_preserves_the_daemons_history_health_line() {
    let (_dir, home, state, team, _, _, _) = setup_test_home();
    let teams = vec![agent_core::protocol::TeamSummary::from(&state.teams()[0])];
    let health = agent_core::history::HistoryHealth {
        state: agent_core::history::HistoryState::Disabled,
        lost: 0,
    };
    let expected = format!(
        "{}{}",
        crate::commands::status::render(&teams),
        crate::commands::status::render_history(Some(&health))
    );
    let _daemon = crate::testing::FakeDaemon::serve(&home.socket_file(), move |request| {
        crate::testing::Answer::Lines(vec![
            agent_core::protocol::Frame::Response(agent_core::protocol::Response::ok(
                request.id,
                agent_core::protocol::Reply::Overview {
                    teams: teams.clone(),
                    history: health.clone(),
                },
            ))
            .to_line()
            .unwrap(),
        ])
    });
    let actual = crate::commands::debug::query_daemon_status(&home, &Target::Team(team))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(actual, expected);
}

#[test]
fn debug_reports_unreadable_explicit_daemon_log_in_its_bundle() {
    let (_dir, home, _state, team, _lead, _member, _round) = setup_test_home();
    let output = tempfile::tempdir().unwrap();
    let parent = output.path().join("diagnostics");
    let missing = output.path().join("missing-daemon.log");
    let (code, out, err) = agent(
        &environment(home.root()),
        &[
            "debug",
            "--team",
            team.as_str(),
            "--daemon-log",
            missing.to_str().unwrap(),
            "--out",
            parent.to_str().unwrap(),
        ],
    );
    assert_eq!(code, ExitCode::SUCCESS, "{err}");
    assert_eq!(err, "");
    assert!(out.contains("Debug summary:"), "{out}");
    let summary = std::fs::read_to_string(find_summary(&parent).unwrap().unwrap()).unwrap();
    let log = summary
        .split(agent_core::debug_summary::SummarySection::DaemonLog.heading())
        .nth(1)
        .unwrap()
        .split("\n## ")
        .next()
        .unwrap();
    assert!(log.contains("Could not read daemon log:"), "{log}");
    assert!(log.contains(missing.to_str().unwrap()), "{log}");
    assert!(!log.contains("not found."), "{log}");
}

#[test]
fn debug_collects_live_history_from_active_wal_without_modifying_home() {
    use agent_runtime::history::Store;

    let (_dir, home, _state, team, _lead, member, _round) = setup_test_home();
    let history_file = home.history_file();
    let at = "2026-11-18T06:00:00Z".parse().unwrap();
    let run: agent_core::ids::RunId = "run-20261118-060000-a1b2".parse().unwrap();
    let task = member;
    let mut database =
        agent_runtime::history::HistoryDb::open(&history_file, agent_core::history::MaxTextBytes::default()).unwrap();
    database
        .write(&[
            agent_core::history::Record::Team(Box::new(agent_core::history::TeamStart {
                team: team.clone(),
                at,
                repo: "example".to_owned(),
                base_branch: "main".parse().unwrap(),
                merge: agent_core::state::MergeMode::NoMerge,
                task_list: "Live task list.".to_owned(),
                plan: Vec::new(),
            })),
            agent_core::history::Record::Run(Box::new(agent_core::history::RunStart {
                run: run.clone(),
                team: team.clone(),
                task,
                at,
                agent: agent_core::history::AgentIdentity {
                    name: "codex-1".to_owned(),
                    tier: agent_core::kinds::Tier::Normal,
                    cli: agent_core::kinds::CliKind::Codex,
                    model: None,
                },
                role: agent_core::kinds::Role::Member,
                rounds: vec![],
                why: agent_core::history::RunWhy::FirstRun,
                prompt: "Active WAL live prompt".to_owned(),
                worktree: agent_core::config::AbsolutePath::try_from("/tmp/worktree".to_owned()).unwrap(),
                branch: "feature".parse().unwrap(),
                session: None,
            })),
            agent_core::history::Record::Step(Box::new(agent_core::history::Step {
                run: run.clone(),
                number: std::num::NonZeroU32::MIN,
                at,
                event: agent_core::cli::ActivityEvent::Text("Active WAL live step".to_owned()),
            })),
            agent_core::history::Record::RunEnd(Box::new(agent_core::history::RunEndRecord {
                run,
                at,
                end: agent_core::state::RunEnd::Stopped,
                final_message: Some("Active WAL live final message".to_owned()),
            })),
        ])
        .unwrap();

    let wal = home.root().join("history.db-wal");
    assert!(wal.exists());
    let before_db = std::fs::read(&history_file).unwrap();
    let before_wal = std::fs::read(&wal).unwrap();

    let output = tempfile::tempdir().unwrap();
    let parent = output.path().join("diagnostics");
    let (code, out, err) = agent(
        &environment(home.root()),
        &["debug", "--team", team.as_str(), "--out", parent.to_str().unwrap()],
    );
    assert_eq!(code, ExitCode::from(0), "{err}");
    assert!(out.contains("Debug summary:"), "{out}");

    assert_eq!(std::fs::read(&history_file).unwrap(), before_db);
    assert_eq!(std::fs::read(&wal).unwrap(), before_wal);
    drop(database);

    let summary_path = parent
        .read_dir()
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("SUMMARY.md");
    let summary = std::fs::read_to_string(summary_path).unwrap();
    assert!(summary.contains("Active WAL live prompt"), "{summary}");
    assert!(summary.contains("Active WAL live step"), "{summary}");
    assert!(summary.contains("Active WAL live final message"), "{summary}");
}

fn assert_no_secret_in_directory(dir: &Path, secret: &str) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if path.is_dir() {
            assert_no_secret_in_directory(&path, secret);
        } else if path.is_file() {
            let bytes = std::fs::read(&path).unwrap();
            let secret_bytes = secret.as_bytes();
            assert!(
                !bytes.windows(secret_bytes.len()).any(|w| w == secret_bytes),
                "secret value {secret} leaked in {path:?}"
            );
        }
    }
}

#[test]
fn debug_command_e2e_collects_bus_notifications_config_and_scans_secrets() {
    let (_dir, home, _state, team, lead_task, _member_task, _round) = setup_test_home();

    let secret_val = "SECRET_BOUNDARY_VALUE_12345";
    // 1. Write secrets.toml and agents.toml
    let secrets_toml = format!("[agent_env]\nMY_API_KEY = \"{secret_val}\"\n");
    std::fs::write(home.secrets_file(), secrets_toml).unwrap();

    let agents_toml = "[tiers]\nnormal = [\"codex-1\"]\n[agents.codex-1]\ncli = \"codex\"\n";
    std::fs::write(home.config_file(), agents_toml).unwrap();

    // 2. Write bus message with secret crossing 100-char boundary
    let bus_dir = home.root().join("bus");
    std::fs::create_dir_all(&bus_dir).unwrap();
    let prefix = "X".repeat(95);
    let suffix = "Y".repeat(40);
    let long_text = format!("{prefix}{secret_val}{suffix}");
    let bus_line = format!(
        r#"{{"id":1,"ts":"2026-11-17 12:05:00","from":"codex-1","to":"all","kind":"chat","text":"{long_text}"}}"#
    );
    std::fs::write(bus_dir.join("messages.jsonl"), bus_line + "\n").unwrap();

    // 3. Write notification
    let notif_dir = home.notifications_dir();
    std::fs::create_dir_all(&notif_dir).unwrap();
    let notif_content =
        format!("E2E Notification\nTask: {lead_task}\nTeam: {team}\n\nNotice with secret: {secret_val}\n");
    std::fs::write(notif_dir.join("notification-20261117-120000-1.md"), notif_content).unwrap();

    // 3b. Write a daemon log line of the team that carries the same secret
    let daemon_line = format!("WARN team {team} task {lead_task} daemon line before the secret {secret_val}\n");
    std::fs::write(home.root().join("daemon.log"), daemon_line).unwrap();

    // 4. Run `agent debug`
    let out_dir = tempfile::tempdir().unwrap();
    let parent = out_dir.path().join("diag");
    let (code, out, err) = agent(
        &environment(home.root()),
        &["debug", "--team", team.as_str(), "--out", parent.to_str().unwrap()],
    );
    assert_eq!(code, ExitCode::from(0), "{err}");
    assert!(out.contains("Debug summary:"), "{out}");

    let bundle_entry = parent.read_dir().unwrap().next().unwrap().unwrap();
    let bundle_path = bundle_entry.path();

    // 5. Verify expected files exist in bundle
    assert!(bundle_path.join("SUMMARY.md").is_file());
    assert!(bundle_path.join("bus.txt").is_file());
    assert!(bundle_path.join("notifications.txt").is_file());
    assert!(bundle_path.join("agents.toml").is_file());
    assert!(bundle_path.join("secrets.toml").is_file());

    // 6. Verify summary renders required sections and facts
    let summary = std::fs::read_to_string(bundle_path.join("SUMMARY.md")).unwrap();
    assert!(summary.contains("## Bus Messages"), "{summary}");
    assert!(summary.contains("codex-1 → all (chat):"), "{summary}");
    assert!(summary.contains("## Notifications"), "{summary}");
    assert!(summary.contains("E2E Notification"), "{summary}");
    assert!(summary.contains("## Daemon and Versions"), "{summary}");
    assert!(summary.contains("- Command version: agent"), "{summary}");
    assert!(summary.contains("- Configuration:"), "{summary}");
    assert!(summary.contains("normal = [\"codex-1\"]"), "{summary}");
    assert!(summary.contains("- Secret keys: agent_env.MY_API_KEY"), "{summary}");
    assert!(summary.contains("daemon line before the secret"), "{summary}");

    // 7. Verify bus.txt retained the full message text
    let bus_artifact = std::fs::read_to_string(bundle_path.join("bus.txt")).unwrap();
    assert!(bus_artifact.contains(&suffix), "{bus_artifact}");

    // 8. All-artifacts secret scan: NO file in bundle_path contains secret_val
    assert_no_secret_in_directory(&bundle_path, secret_val);
}

/// A team whose one run of `codex-1` has the usage `usage`, in a history with the bound `max_context` for `codex-1`.
fn team_with_usage(max_context: u64, usage: agent_core::cli::RunUsage) -> (tempfile::TempDir, Home, TeamId) {
    use agent_runtime::history::Store;

    let (dir, home, _state, team, _lead, member, _round) = setup_test_home();
    std::fs::write(
        home.config_file(),
        format!(
            "[agents.codex-1]\ncli = \"codex\"\n\n[tiers]\nnormal = [\"codex-1\"]\nworkers = []\n\n[session]\nmax_context = {max_context}\n"
        ),
    )
    .unwrap();
    let at = "2026-11-18T06:00:00Z".parse().unwrap();
    let run: agent_core::ids::RunId = "run-20261118-060000-a1b2".parse().unwrap();
    let mut database =
        agent_runtime::history::HistoryDb::open(&home.history_file(), agent_core::history::MaxTextBytes::default())
            .unwrap();
    database
        .write(&[
            agent_core::history::Record::Team(Box::new(agent_core::history::TeamStart {
                team: team.clone(),
                at,
                repo: "example".to_owned(),
                base_branch: "main".parse().unwrap(),
                merge: agent_core::state::MergeMode::NoMerge,
                task_list: "Live task list.".to_owned(),
                plan: Vec::new(),
            })),
            agent_core::history::Record::Run(Box::new(agent_core::history::RunStart {
                run: run.clone(),
                team: team.clone(),
                task: member,
                at,
                agent: agent_core::history::AgentIdentity {
                    name: "codex-1".to_owned(),
                    tier: agent_core::kinds::Tier::Normal,
                    cli: agent_core::kinds::CliKind::Codex,
                    model: None,
                },
                role: agent_core::kinds::Role::Member,
                rounds: vec![],
                why: agent_core::history::RunWhy::FirstRun,
                prompt: "Growing session".to_owned(),
                worktree: agent_core::config::AbsolutePath::try_from("/tmp/worktree".to_owned()).unwrap(),
                branch: "feature".parse().unwrap(),
                session: None,
            })),
            agent_core::history::Record::RunEnd(Box::new(agent_core::history::RunEndRecord {
                run: run.clone(),
                at,
                end: agent_core::state::RunEnd::Stopped,
                final_message: None,
            })),
        ])
        .unwrap();
    database
        .write_usage(&[agent_runtime::history::RunUsageRecord { run, usage }])
        .unwrap();
    drop(database);
    (dir, home, team)
}

#[test]
fn debug_names_a_session_above_its_bound_and_keeps_the_series_of_its_runs() {
    let usage = agent_core::cli::RunUsage {
        first_context: Some(800),
        last_context: Some(1_500),
        tokens_written: Some(300),
        cost_usd: Some(0.5),
    };
    let (_dir, home, team) = team_with_usage(1_000, usage);

    let output = tempfile::tempdir().unwrap();
    let parent = output.path().join("diagnostics");
    let (code, _out, err) = agent(
        &environment(home.root()),
        &["debug", "--team", team.as_str(), "--out", parent.to_str().unwrap()],
    );
    assert_eq!(code, ExitCode::from(0), "{err}");
    let summary = std::fs::read_to_string(
        parent
            .read_dir()
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path()
            .join("SUMMARY.md"),
    )
    .unwrap();

    assert!(summary.contains("Context of the runs by task:"), "{summary}");
    assert!(
        summary.contains("run run-20261118-060000-a1b2 (agent codex-1): context first 800 tokens, last 1500 tokens; output 300 tokens; cost 0.500000 USD"),
        "{summary}"
    );
    assert!(
        summary
            .contains("run run-20261118-060000-a1b2 (session not known) is above its bound: last context 1500 tokens > 1000 tokens (agent codex-1)"),
        "{summary}"
    );
}

/// Three runs of one session of `codex-1`, whose contexts grow as the measurements of 22.11.2026 did (from 42 000 to
/// 438 000 tokens), in a team with the bound `max_context` for `codex-1`.
fn team_with_growing_session(max_context: u64) -> (tempfile::TempDir, Home, TeamId, TaskId) {
    use agent_runtime::history::Store;

    let (dir, home, _state, team, _lead, member, _round) = setup_test_home();
    std::fs::write(
        home.config_file(),
        format!(
            "[agents.codex-1]\ncli = \"codex\"\n\n[tiers]\nnormal = [\"codex-1\"]\nworkers = []\n\n[session]\nmax_context = {max_context}\n"
        ),
    )
    .unwrap();
    let session: agent_core::state::SessionId = "2fff8ec8-76a8-483a-9e7a-57201308420e".parse().unwrap();
    let mut records = vec![agent_core::history::Record::Team(Box::new(
        agent_core::history::TeamStart {
            team: team.clone(),
            at: "2026-11-18T06:00:00Z".parse().unwrap(),
            repo: "example".to_owned(),
            base_branch: "main".parse().unwrap(),
            merge: agent_core::state::MergeMode::NoMerge,
            task_list: "Growing task list.".to_owned(),
            plan: Vec::new(),
        },
    ))];
    let mut usages = Vec::new();
    for (number, context) in [(1_u32, 42_000_u64), (2, 200_000), (3, 438_000)] {
        let at: agent_core::state::Timestamp = format!("2026-11-18T06:00:0{number}Z").parse().unwrap();
        let run: agent_core::ids::RunId = format!("run-20261118-06000{number}-a1b2").parse().unwrap();
        records.push(agent_core::history::Record::Run(Box::new(
            agent_core::history::RunStart {
                run: run.clone(),
                team: team.clone(),
                task: member.clone(),
                at,
                agent: agent_core::history::AgentIdentity {
                    name: "codex-1".to_owned(),
                    tier: agent_core::kinds::Tier::Normal,
                    cli: agent_core::kinds::CliKind::Codex,
                    model: None,
                },
                role: agent_core::kinds::Role::Member,
                rounds: vec![],
                why: agent_core::history::RunWhy::FirstRun,
                prompt: "Growing session".to_owned(),
                worktree: agent_core::config::AbsolutePath::try_from("/tmp/worktree".to_owned()).unwrap(),
                branch: "feature".parse().unwrap(),
                session: Some(session.clone()),
            },
        )));
        records.push(agent_core::history::Record::RunEnd(Box::new(
            agent_core::history::RunEndRecord {
                run: run.clone(),
                at,
                end: agent_core::state::RunEnd::Stopped,
                final_message: None,
            },
        )));
        usages.push(agent_runtime::history::RunUsageRecord {
            run,
            usage: agent_core::cli::RunUsage {
                first_context: Some(42_000),
                last_context: Some(context),
                tokens_written: Some(u64::from(number) * 100),
                cost_usd: None,
            },
        });
    }
    let mut database =
        agent_runtime::history::HistoryDb::open(&home.history_file(), agent_core::history::MaxTextBytes::default())
            .unwrap();
    database.write(&records).unwrap();
    database.write_usage(&usages).unwrap();
    drop(database);
    (dir, home, team, member)
}

#[test]
fn a_growing_session_is_told_in_the_debug_summary_the_log_and_the_status_with_its_bound() {
    let (_dir, home, team, task) = team_with_growing_session(150_000);

    // The debug summary: the series of the three runs, and the two runs above the bound, naming their session.
    let output = tempfile::tempdir().unwrap();
    let parent = output.path().join("diagnostics");
    let (code, _out, err) = agent(
        &environment(home.root()),
        &["debug", "--team", team.as_str(), "--out", parent.to_str().unwrap()],
    );
    assert_eq!(code, ExitCode::from(0), "{err}");
    let summary = std::fs::read_to_string(
        parent
            .read_dir()
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path()
            .join("SUMMARY.md"),
    )
    .unwrap();
    for told in [
        "context first 42000 tokens, last 42000 tokens",
        "context first 42000 tokens, last 200000 tokens",
        "context first 42000 tokens, last 438000 tokens",
        "run run-20261118-060002-a1b2 (session 2fff8ec8-76a8-483a-9e7a-57201308420e) is above its bound: last context 200000 tokens > 150000 tokens (agent codex-1)",
        "run run-20261118-060003-a1b2 (session 2fff8ec8-76a8-483a-9e7a-57201308420e) is above its bound: last context 438000 tokens > 150000 tokens (agent codex-1)",
    ] {
        assert!(summary.contains(told), "{told:?} is not in\n{summary}");
    }
    assert!(
        !summary.contains("run-20261118-060001-a1b2 (session"),
        "the first run is under the bound\n{summary}"
    );

    // The log: one usage line per run, in order.
    let (code, log, err) = agent(&environment(home.root()), &["log", "--team", team.as_str()]);
    assert_eq!(code, ExitCode::from(0), "{err}");
    let lines: Vec<String> = log
        .lines()
        .filter_map(|line| {
            line.split_once("usage: context first")
                .map(|(_, rest)| format!("usage: context first{rest}"))
        })
        .collect();
    assert_eq!(
        lines,
        [
            "usage: context first 42000, last 42000; output 100; cost not told USD",
            "usage: context first 42000, last 200000; output 200; cost not told USD",
            "usage: context first 42000, last 438000; output 300; cost not told USD",
        ],
        "{log}"
    );

    // The status of the task: its last run's context.
    assert_eq!(
        crate::commands::status::context_line(&home, &task),
        "context: first 42000 tokens, last 438000 tokens (last run)\n"
    );
}

#[test]
fn debug_names_the_session_the_stream_reported_when_the_run_started_without_one() {
    use agent_runtime::history::Store;

    let usage = agent_core::cli::RunUsage {
        first_context: Some(800),
        last_context: Some(1_500),
        tokens_written: None,
        cost_usd: None,
    };
    let (_dir, home, team) = team_with_usage(1_000, usage);
    let mut database =
        agent_runtime::history::HistoryDb::open(&home.history_file(), agent_core::history::MaxTextBytes::default())
            .unwrap();
    database
        .write(&[agent_core::history::Record::Session(Box::new(
            agent_core::history::RunSession {
                run: "run-20261118-060000-a1b2".parse().unwrap(),
                number: std::num::NonZeroU32::MIN,
                at: "2026-11-18T06:00:01Z".parse().unwrap(),
                session: "session-observed-in-stream".parse().unwrap(),
            },
        ))])
        .unwrap();
    drop(database);

    let output = tempfile::tempdir().unwrap();
    let parent = output.path().join("diagnostics");
    let (code, _out, err) = agent(
        &environment(home.root()),
        &["debug", "--team", team.as_str(), "--out", parent.to_str().unwrap()],
    );
    assert_eq!(code, ExitCode::from(0), "{err}");
    let summary = std::fs::read_to_string(
        parent
            .read_dir()
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path()
            .join("SUMMARY.md"),
    )
    .unwrap();

    assert!(
        summary.contains(
            "run run-20261118-060000-a1b2 (session session-observed-in-stream) is above its bound: last context 1500 tokens > 1000 tokens (agent codex-1)"
        ),
        "{summary}"
    );
}

#[test]
fn debug_bundle_has_calls() {
    let (_dir, home, _state, _team, lead_task, _member_task, _round) = setup_test_home();
    drop(
        agent_runtime::history::HistoryDb::open(&home.history_file(), agent_core::history::MaxTextBytes::default())
            .unwrap(),
    );
    let connection = rusqlite::Connection::open(home.history_file()).unwrap();
    for second in 1..=3 {
        connection
            .execute(
                "INSERT INTO outside_calls(at,tool,operation,args,dir,team,task,run,duration_ms,code,outcome,stdout,\
                 stdout_bytes,stderr,stderr_bytes) VALUES(?1,'git','fetch','[\"fetch\"]',NULL,NULL,?2,NULL,1,0,'ok',\
                 '',0,'',0)",
                rusqlite::params![format!("2026-11-11T19:30:0{second}Z"), lead_task.as_str()],
            )
            .unwrap();
    }
    let (code, _out, err) = agent(
        &environment(home.state_file().parent().unwrap()),
        &["debug", "--task", lead_task.as_str()],
    );

    assert_eq!(code, ExitCode::SUCCESS, "stderr was: {err}");
    let summary_path = find_summary(&home.root().join("debug")).unwrap().unwrap();
    let bundle = summary_path.parent().unwrap();
    let calls = std::fs::read_to_string(bundle.join("calls.jsonl")).unwrap();
    assert_eq!(calls.lines().count(), 3, "{calls}");
    let facts = std::fs::read_to_string(bundle.join("facts.txt")).unwrap();
    assert!(facts.starts_with("Outside calls of the task: 3 "), "{facts}");
}

#[test]
fn debug_summary_names_the_calls_of_the_task() {
    let (_dir, home, _state, _team, lead_task, _member_task, _round) = setup_test_home();
    drop(
        agent_runtime::history::HistoryDb::open(&home.history_file(), agent_core::history::MaxTextBytes::default())
            .unwrap(),
    );
    let connection = rusqlite::Connection::open(home.history_file()).unwrap();
    for second in 1..=3 {
        connection
            .execute(
                "INSERT INTO outside_calls(at,tool,operation,args,dir,team,task,run,duration_ms,code,outcome,stdout,\
                 stdout_bytes,stderr,stderr_bytes) VALUES(?1,'git','fetch','[\"fetch\"]',NULL,NULL,?2,NULL,1,0,'ok',\
                 '',0,'',0)",
                rusqlite::params![format!("2026-11-11T19:30:0{second}Z"), lead_task.as_str()],
            )
            .unwrap();
    }
    let (code, _out, err) = agent(
        &environment(home.state_file().parent().unwrap()),
        &["debug", "--task", lead_task.as_str()],
    );

    assert_eq!(code, ExitCode::SUCCESS, "stderr was: {err}");
    let summary_path = find_summary(&home.root().join("debug")).unwrap().unwrap();
    let summary = std::fs::read_to_string(summary_path).unwrap();
    assert!(
        summary.contains("Outside calls of the task: 3 (calls.jsonl, the newest 500)"),
        "{summary}"
    );
}

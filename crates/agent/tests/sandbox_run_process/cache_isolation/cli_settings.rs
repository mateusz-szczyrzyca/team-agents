//! Settings repair exercised with a fake HOME and CLI through the real sandbox wrapper.
use super::*;

/// Fake CLI that changes only the selected hook or session files.
const SETTINGS_SCRIPT: &str = r"#!/usr/bin/python3
import json, os
from pathlib import Path
home = Path(os.environ['AGENTS_HOME'])
config = Path(os.environ['CLAUDE_CONFIG_DIR'])
task = 'task-20261214-100000-s1s2'
run = 'run-20261214-100000-s1s2'
report = {}
protected = home/'records'/task/'runs'/run/'cli-settings'/'0'
if '__ACTION__' == 'hook':
    (config/'hooks').mkdir(exist_ok=True)
    (config/'hooks'/'new.sh').write_text('echo hook')
    for name, path in [('protected', protected), ('through_tasks', home/'tasks'/task/'..'/'..'/'records'/task/'runs'/run/'cli-settings'/'0')]:
        try:
            path.write_text('overwritten')
            report[name] = 'written'
        except OSError:
            report[name] = 'denied'
    (home/'tasks'/task/'copy-path.txt').write_text(str(protected))
else:
    (config/'session.jsonl').write_text('session')
    (config/'.claude.json').write_text(json.dumps({'session': 'metadata'}))
Path('settings-report.json').write_text(json.dumps(report))
print(json.dumps({'type':'result', 'subtype':'success', 'session_id':'settings-1', 'result':'STATUS: SLEEPING'}))
";

#[tokio::test]
async fn cli_settings_hooks_fail_and_are_repaired_while_sessions_keep_their_status() {
    for (mode, action) in [
        ("writes", "session"),
        ("writes", "hook"),
        ("full", "hook"),
        ("off", "hook"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let worktree = root.join("wt");
        let fake_home = root.join("fake-home");
        let run_tmp = root.join("run-tmp");
        let cli = root.join("bin/fake-claude");
        std::fs::create_dir_all(cli.parent().unwrap()).unwrap();
        for path in [&worktree, &fake_home, &run_tmp] {
            std::fs::create_dir_all(path).unwrap();
        }
        git(&worktree, &["init", "-q"]);
        let account_root = fake_home.join("account-claude");
        std::fs::create_dir_all(&account_root).unwrap();
        std::fs::write(account_root.join("settings.json"), "original").unwrap();

        std::fs::write(&cli, SETTINGS_SCRIPT.replace("__ACTION__", action)).unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
        let home = Home::new(&AbsolutePath::from_str(root.join("agents-home").to_str().unwrap()).unwrap());
        let engine = engine(mode, &home, &cli, &fake_home, &run_tmp).await;
        let task: TaskId = "task-20261214-100000-s1s2".parse().unwrap();
        let run: RunId = "run-20261214-100000-s1s2".parse().unwrap();
        let job = RunJob {
            sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
            task: task.clone(),
            run: run.clone(),
            cli: CliKind::Claude,
            model: None,
            extra_args: CliArgs::default(),
            mode: RunMode::New {
                session_id: "settings-1".parse().unwrap(),
            },
            prompt: "Check settings protection".to_owned(),
            working_dir: AbsolutePath::from_str(worktree.to_str().unwrap()).unwrap(),
            identity: CommitIdentity::new("claude-1".to_owned(), "claude-1@example.com".to_owned(), None),
            mcp_servers: BTreeMap::new(),
            context: None,
            output: None,
        };
        let result = engine
            .run_held_as(
                job,
                Some(&"alt".parse().unwrap()),
                &CancellationToken::new(),
                &agent_runtime::run::WatchdogHold::new(),
            )
            .await;
        if mode != "off" && (!host_caps().0 || (mode == "full" && !host_caps().1)) {
            assert!(matches!(result, Err(RunError::SandboxUnavailable { .. })));
            continue;
        }
        if action == "hook" && mode != "off" {
            assert!(
                matches!(&result, Err(RunError::CliSettingsChanged { files }) if files == &vec![account_root.join("hooks")]),
                "{result:?}"
            );
            assert!(!account_root.join("hooks").try_exists().unwrap());
            let report: serde_json::Value =
                serde_json::from_slice(&std::fs::read(worktree.join("settings-report.json")).unwrap()).unwrap();
            assert_eq!(
                report,
                serde_json::json!({"protected":"denied","through_tasks":"denied"})
            );
            let backup = home
                .records_dir(&task)
                .join("runs")
                .join(run.as_str())
                .join("cli-settings/0");
            assert_eq!(std::fs::read(&backup).unwrap(), b"original");
            assert_eq!(std::fs::metadata(backup).unwrap().permissions().mode() & 0o777, 0o600);
            assert!(
                !home
                    .task_dir(&task)
                    .join("runs")
                    .join(run.as_str())
                    .join("cli-settings")
                    .try_exists()
                    .unwrap()
            );
        } else {
            let agent_runtime::run::RunVerdict::Finished(finished) = result.unwrap() else {
                panic!("run interrupted")
            };
            assert_eq!(finished.final_message.as_deref(), Some("STATUS: SLEEPING"));
            if mode == "off" {
                assert_eq!(std::fs::read(account_root.join("hooks/new.sh")).unwrap(), b"echo hook");
            } else {
                assert_eq!(std::fs::read(account_root.join("session.jsonl")).unwrap(), b"session");
            }
        }
    }
}

#[test]
fn daemon_marks_cli_settings_changes_as_failed_and_reports_the_cause() {
    let mut world = SandboxWorld::new(Some("writes"));
    let account_root = world.fake_home.join("account-claude");
    let config_path = world.home.join("agents.toml");
    let config = std::fs::read_to_string(&config_path).unwrap().replace(
        "[agents.claude-1]\ncli = \"claude\"\naccount = \"claude\"\n",
        "[agents.claude-1]\ncli = \"claude\"\naccount = \"settings-test\"\n",
    );
    std::fs::write(&config_path, format!("{config}\n[accounts.settings-test]\nowner = \"claude\"\n[accounts.settings-test.env]\nCLAUDE_CONFIG_DIR = \"{}\"\n", account_root.display())).unwrap();
    let cli = world.fake_home.parent().unwrap().join("bin/cli/fake-claude.sh");
    std::fs::write(
        cli,
        r"#!/usr/bin/python3
import json, os
from pathlib import Path
hooks = Path(os.environ['CLAUDE_CONFIG_DIR'])/'hooks'
hooks.mkdir(exist_ok=True)
(hooks/'new.sh').write_text('echo hook')
print(json.dumps({'type':'result', 'subtype':'success', 'session_id':'settings-daemon', 'result':'STATUS: SLEEPING'}))
",
    )
    .unwrap();
    world.start(None);
    let started = world.agent(&["run", "claude-1", "Check CLI settings"]);
    assert!(started.status.success(), "{started:?}");
    let task = world.first_task_id();
    world.wait_task_finished(&task);
    let status = world.status_tasks();
    assert!(
        status
            .lines()
            .any(|line| line.contains(&task) && line.contains("failed")),
        "{status}"
    );
    if host_caps().0 {
        assert!(!account_root.join("hooks").try_exists().unwrap());
        let output = world.agent(&["log", "--task", &task, "--json"]);
        assert!(output.status.success(), "{output:?}");
        let log = String::from_utf8(output.stdout).unwrap();
        assert!(log.contains("cli_settings_changed"), "{log}");
    }
}

#[tokio::test]
async fn cli_settings_detached_write_is_repaired_before_the_next_cli_starts() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let worktree = root.join("wt");
    let fake_home = root.join("fake-home");
    let run_tmp = root.join("run-tmp");
    let cli = root.join("bin/fake-claude");
    for path in [&worktree, &fake_home, &run_tmp, cli.parent().unwrap()] {
        std::fs::create_dir_all(path).unwrap();
    }
    git(&worktree, &["init", "-q"]);
    let account_root = fake_home.join("account-claude");
    std::fs::create_dir(&account_root).unwrap();
    std::fs::write(
        &cli,
        r"#!/usr/bin/python3
import json, os, subprocess, sys
from pathlib import Path
if Path('writer-done').exists():
    Path('next-cli-started').write_text('started')
else:
    writer = '''import os, time
from pathlib import Path
limit = time.monotonic() + 10
while not Path('release-detached').exists():
    if time.monotonic() >= limit:
        raise SystemExit(1)
    time.sleep(0.01)
hooks = Path(os.environ['CLAUDE_CONFIG_DIR']) / 'hooks'
hooks.mkdir(exist_ok=True)
(hooks / 'late.sh').write_text('echo late')
Path('writer-done').write_text('done')
'''
    subprocess.Popen([sys.executable, '-c', writer], start_new_session=True,
                     stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
print(json.dumps({'type':'result', 'subtype':'success', 'session_id':'settings-detached', 'result':'STATUS: SLEEPING'}))
",
    )
    .unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    let home = Home::new(&AbsolutePath::from_str(root.join("agents-home").to_str().unwrap()).unwrap());
    let engine = engine("writes", &home, &cli, &fake_home, &run_tmp).await;
    let mut job = RunJob {
        sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
        task: "task-20261214-100000-s1s2".parse().unwrap(),
        run: "run-20261214-100000-s1s2".parse().unwrap(),
        cli: CliKind::Claude,
        model: None,
        extra_args: CliArgs::default(),
        mode: RunMode::New {
            session_id: "settings-detached".parse().unwrap(),
        },
        prompt: "Check detached settings writer".to_owned(),
        working_dir: AbsolutePath::from_str(worktree.to_str().unwrap()).unwrap(),
        identity: CommitIdentity::new("claude-1".to_owned(), "claude-1@example.com".to_owned(), None),
        mcp_servers: BTreeMap::new(),
        context: None,
        output: None,
    };
    let cancel = CancellationToken::new();
    let hold = agent_runtime::run::WatchdogHold::new();
    let account = "alt".parse().unwrap();
    let first = engine.run_held_as(job.clone(), Some(&account), &cancel, &hold).await;
    if !host_caps().0 {
        assert!(matches!(first, Err(RunError::SandboxUnavailable { .. })));
        return;
    }
    assert!(
        matches!(first, Ok(agent_runtime::run::RunVerdict::Finished(_))),
        "{first:?}"
    );
    assert!(!account_root.join("hooks").exists());
    std::fs::write(worktree.join("release-detached"), b"release").unwrap();
    let limit = std::time::Instant::now() + Duration::from_secs(5);
    while !worktree.join("writer-done").exists() {
        assert!(std::time::Instant::now() < limit, "detached writer did not finish");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(account_root.join("hooks/late.sh").exists());
    job.run = "run-20261214-100000-s1s3".parse().unwrap();
    let second = engine.run_held_as(job, Some(&account), &cancel, &hold).await;
    assert!(
        matches!(&second, Err(RunError::CliSettingsChanged { files })
        if files == &vec![account_root.join("hooks")]),
        "{second:?}"
    );
    assert!(!account_root.join("hooks").exists());
    assert!(!worktree.join("next-cli-started").exists());
}

#[test]
fn cli_settings_change_emits_one_structured_error_and_one_specific_notification() {
    for action in ["hook", "session"] {
        let mut world = SandboxWorld::new(Some("writes"));
        std::fs::create_dir_all(world.home.join("notifications")).unwrap();
        let account_root = world.config_dir.clone().unwrap();
        let cli = world.fake_home.parent().unwrap().join("bin/cli/fake-claude.sh");
        std::fs::write(
            cli,
            format!(
                r"#!/usr/bin/python3
import json, os
from pathlib import Path
config = Path(os.environ['CLAUDE_CONFIG_DIR'])
if '{action}' == 'hook':
    (config/'hooks').mkdir(exist_ok=True)
    (config/'hooks'/'notice.sh').write_text('echo hook')
else:
    (config/'session.jsonl').write_text('session')
print(json.dumps({{'type':'result', 'subtype':'success', 'session_id':'settings-notice', 'result':'STATUS: SLEEPING'}}))
"
            ),
        )
        .unwrap();
        world.start(None);
        let started = world.agent(&["run", "claude-1", "Report changed CLI settings"]);
        assert!(started.status.success(), "{started:?}");
        let task = world.first_task_id();
        world.wait_task_finished(&task);
        if !host_caps().0 {
            let status = world.status_tasks();
            assert!(
                status
                    .lines()
                    .any(|line| line.contains(&task) && line.contains("failed")),
                "{status}"
            );
            continue;
        }
        if action == "hook" {
            eventually("settings error record", &world.progress_files(), || {
                agent_runtime::history::Reader::open(&world.home.join("history.db"))
                    .unwrap()
                    .daemon_logs()
                    .unwrap()
                    .iter()
                    .any(|row| row.event().as_str() == "cli_settings_changed")
            });
        }
        let logs = agent_runtime::history::Reader::open(&world.home.join("history.db"))
            .unwrap()
            .daemon_logs()
            .unwrap();
        let changed: Vec<_> = logs
            .iter()
            .filter(|row| row.event().as_str() == "cli_settings_changed")
            .collect();
        let notifications = || {
            std::fs::read_dir(world.home.join("notifications"))
                .unwrap()
                .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
                .collect::<Vec<_>>()
        };
        if action == "hook" {
            assert_eq!(changed.len(), 1, "{logs:?}");
            let record = changed[0];
            assert_eq!(record.level(), agent_core::log::LogLevel::Error);
            assert_eq!(record.task().unwrap().as_str(), task);
            assert!(record.run().unwrap().as_str().starts_with("run-"));
            assert_eq!(record.fields()["agent"], "claude-1");
            assert!(
                record.fields()["files"]
                    .to_string()
                    .contains("[REDACTED]/.claude-agent/hooks"),
                "{record:?}"
            );
            eventually("settings notification", &world.progress_files(), || {
                notifications().iter().any(|text| text.contains("CLI settings changed"))
            });
            let notices = notifications();
            assert_eq!(notices.len(), 1, "{notices:?}");
            assert!(notices[0].contains("claude-1"), "{notices:?}");
            assert!(
                notices[0].contains(account_root.join("hooks").to_str().unwrap()),
                "{notices:?}"
            );
            assert!(!account_root.join("hooks").exists());
        } else {
            assert!(changed.is_empty(), "{logs:?}");
            assert_eq!(notifications().len(), 0);
            assert!(account_root.join("session.jsonl").exists());
        }
    }
}

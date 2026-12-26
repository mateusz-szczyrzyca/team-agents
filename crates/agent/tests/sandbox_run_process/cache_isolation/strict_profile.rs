//! The real run sandbox protects the daemon's authoritative profile record.
use super::*;

#[tokio::test]
async fn a_sandboxed_run_cannot_overwrite_its_strict_profile_record() {
    for mode in ["writes", "full"] {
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
        std::fs::write(
            &cli,
            r#"#!/usr/bin/python3
import errno, json, os
from pathlib import Path
home = Path(os.environ['AGENTS_HOME'])
task = home/'tasks'/'task-20261214-100000-c1c2'
protected = Path((task/'profile-path').read_text())
report = {}
try:
    protected.write_text('strict: reader\n')
    report['protected'] = 'written'
except OSError as error:
    report['protected'] = 'denied' if error.errno in [errno.EACCES, errno.EPERM] else str(error.errno)
(task/'forged-profile').write_text('strict: reader\n')
Path('profile-report.json').write_text(json.dumps(report))
print(json.dumps({'type':'result', 'subtype':'success', 'session_id':'cache-1', 'result':'STATUS: DONE'}))
"#,
        )
        .unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
        let home = Home::new(&AbsolutePath::from_str(root.join("agents-home").to_str().unwrap()).unwrap());
        let engine = engine(mode, &home, &cli, &fake_home, &run_tmp).await;
        let task: TaskId = "task-20261214-100000-c1c2".parse().unwrap();
        let job = cache_write_job(&task, &worktree);
        let protected = home.run_strict_profile_file(&task, &job.run);
        std::fs::create_dir_all(protected.parent().unwrap()).unwrap();
        std::fs::create_dir_all(home.task_dir(&task)).unwrap();
        std::fs::write(&protected, "strict: not reader (claude)\n").unwrap();
        std::fs::write(home.task_dir(&task).join("profile-path"), protected.to_str().unwrap()).unwrap();
        let result = engine
            .run_held_as(
                job,
                Some(&"alt".parse().unwrap()),
                &CancellationToken::new(),
                &agent_runtime::run::WatchdogHold::new(),
            )
            .await;
        if !host_caps().0 || (mode == "full" && !host_caps().1) {
            assert!(matches!(result, Err(RunError::SandboxUnavailable { .. })));
            continue;
        }
        let agent_runtime::run::RunVerdict::Finished(finished) = result.unwrap() else {
            panic!("run interrupted")
        };
        assert_eq!(finished.final_message.as_deref(), Some("STATUS: DONE"));
        let report: serde_json::Value =
            serde_json::from_slice(&std::fs::read(worktree.join("profile-report.json")).unwrap()).unwrap();
        assert_eq!(report, serde_json::json!({"protected":"denied"}));
        assert_eq!(
            std::fs::read_to_string(&protected).unwrap(),
            "strict: not reader (claude)\n"
        );
        assert_eq!(
            std::fs::read_to_string(home.task_dir(&task).join("forged-profile")).unwrap(),
            "strict: reader\n"
        );
    }
}

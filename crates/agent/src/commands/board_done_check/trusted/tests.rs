//! Hosted-bus checks preserve refusal exit status and accept only the fixed Git query.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use agent_core::config::AbsolutePath;
use agent_core::state::{GateOutcome, GateRecord, GateResult, GateTree};
use agent_runtime::git::trusted::reads::{TrustedGitPaths, TrustedGitRead};
use agent_runtime::git::trusted::{WorktreeGitIdentity, WorktreeGitPaths};

use super::{AdapterError, head_adapter, run};
use crate::commands::board_done_check::{BoardDoneCheckError, NO_STATUS};

/// A fake executable with a real filesystem identity boundary and a child invocation counter.
struct Fixture {
    /// Fixture directory owner.
    temp: tempfile::TempDir,
    /// Reader using the fake executable.
    reader: TrustedGitRead,
    /// Expected worktree directory.
    worktree: PathBuf,
    /// Count of invoked subprocesses.
    counter: PathBuf,
    /// Independently recorded passing gate.
    gate: GateRecord,
}

fn absolute(path: &Path) -> AbsolutePath {
    path.to_str().unwrap().parse().unwrap()
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let worktree = temp.path().join("worktree");
        let common = temp.path().join("common");
        let admin = common.join("worktrees/task");
        fs::create_dir_all(&worktree).unwrap();
        fs::create_dir_all(&admin).unwrap();
        fs::write(worktree.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
        let counter = temp.path().join("calls");
        let program = temp.path().join("git");
        let head = "1111111111111111111111111111111111111111".parse().unwrap();
        fs::write(&program, format!(
            "#!/bin/sh\nprintf x >> '{}'\nfor arg do\n case \"$arg\" in\n status|ls-files) exit 0;;\n MERGE_HEAD) exit 1;;\n esac\ndone\nprintf '{}\\n'\n",
            counter.display(), head
        )).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        let reader = TrustedGitRead::from_paths(TrustedGitPaths {
            identity: WorktreeGitIdentity::from_paths(WorktreeGitPaths {
                worktree: absolute(&worktree),
                admin: absolute(&admin),
                common: absolute(&common),
            }),
            program: absolute(&program),
            home: absolute(temp.path()),
        });
        let gate = GateRecord {
            tree: GateTree::Clean,
            result: GateResult {
                head,
                finished_at: "2026-12-09T12:00:00Z".parse().unwrap(),
                outcome: GateOutcome::Passed,
                log: absolute(&temp.path().join("gate.log")),
                check: None,
            },
        };
        Self {
            temp,
            reader,
            worktree,
            counter,
            gate,
        }
    }
}

#[tokio::test]
async fn trusted_board_check_uses_the_recorded_gate_and_current_inspection() {
    for passed in [false, true] {
        let fixture = Fixture::new();
        let mut output = Vec::new();
        let gate = passed.then_some(&fixture.gate);

        let result = run(&fixture.reader, gate, &mut output).await.unwrap();

        assert_eq!(
            result,
            if passed {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(NO_STATUS)
            }
        );
        assert_eq!(output.is_empty(), passed);
        assert_eq!(fs::read(&fixture.counter).unwrap(), b"xxxx");
    }
}

#[tokio::test]
async fn trusted_board_inspection_failure_is_a_no_with_exit_three_and_zero_git_processes() {
    let fixture = Fixture::new();
    fs::write(fixture.worktree.join(".git"), b"gitdir: /redirected\n").unwrap();
    let mut output = Vec::new();

    let result = run(&fixture.reader, Some(&fixture.gate), &mut output).await.unwrap();

    assert_eq!(result, ExitCode::from(3));
    assert_ne!(output, Vec::<u8>::new());
    assert!(!fixture.counter.exists());
}

#[tokio::test]
async fn capability_adapter_accepts_only_the_existing_exact_query_and_worktree() {
    for arguments in [
        vec![],
        vec!["status"],
        vec!["rev-parse", "HEAD"],
        vec!["rev-parse", "--verify", "HEAD^{commit}", "--git-dir=/other"],
        vec!["rev-parse", "--verify", "HEAD^{commit}"],
    ] {
        for matching_cwd in [false, true] {
            let fixture = Fixture::new();
            let cwd: &Path = if matching_cwd {
                &fixture.worktree
            } else {
                fixture.temp.path()
            };
            let args = arguments.iter().map(|arg| OsString::from(*arg)).collect::<Vec<_>>();
            let mut output = Vec::new();

            let result = head_adapter(&fixture.reader, cwd, &args, &mut output).await;

            if arguments.len() != 3 || arguments.get(1) != Some(&"--verify") {
                assert!(matches!(result, Err(AdapterError::Arguments)));
            } else if !matching_cwd {
                assert!(matches!(result, Err(AdapterError::WorkingDirectory)));
            } else {
                result.unwrap();
                assert_eq!(output, format!("{}\n", fixture.gate.result.head).as_bytes());
                assert_eq!(fs::read(&fixture.counter).unwrap(), b"x");
                continue;
            }
            assert_eq!(output, Vec::<u8>::new());
            assert!(!fixture.counter.exists());
        }
    }
}

/// A closed output pipe must preserve its I/O cause.
struct Closed;

impl io::Write for Closed {
    fn write(&mut self, _bytes: &[u8]) -> io::Result<usize> {
        Err(io::Error::from(io::ErrorKind::BrokenPipe))
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn trusted_handlers_propagate_output_failures_without_fallback() {
    let fixture = Fixture::new();
    let args = ["rev-parse", "--verify", "HEAD^{commit}"].map(OsString::from);
    assert!(
        matches!(head_adapter(&fixture.reader, &fixture.worktree, &args, &mut Closed).await,
        Err(AdapterError::Output(source)) if source.kind() == io::ErrorKind::BrokenPipe)
    );
    assert!(matches!(run(&fixture.reader, None, &mut Closed).await,
        Err(BoardDoneCheckError::Output(source)) if source.kind() == io::ErrorKind::BrokenPipe));
}

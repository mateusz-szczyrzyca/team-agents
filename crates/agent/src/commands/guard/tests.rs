//! The parts of `agent guard-commit` that read text: the subject of a message, the parent of a process and whether a
//! command line amends.

use super::*;

// Rule: the subject is the first line that is not blank and not a comment, as git's own cleanup reads a message.
#[test]
fn the_subject_is_the_first_line_that_is_no_comment() {
    let cases: [(&str, Option<&str>); 7] = [
        ("TEST-FIX: the case\n\nbody\n", Some("TEST-FIX: the case")),
        ("Format the test\n", Some("Format the test")),
        ("\n\n  \nafter blanks\n", Some("after blanks")),
        (
            "# Please enter the commit message\nTEST-FIX: after a comment\n",
            Some("TEST-FIX: after a comment"),
        ),
        ("  indented subject  \nbody", Some("indented subject")),
        ("# only a comment\n\n", None),
        ("", None),
    ];

    for (message, want) in cases {
        assert_eq!(subject_of(message), want, "{message:?}");
    }
}

// Rule: the parent is the fourth field of the stat line, which comes after the name of the command, and that name may
// hold spaces and brackets.
#[test]
fn the_parent_is_read_after_the_name_of_the_command() {
    let cases: [(&str, Option<u32>); 5] = [
        ("4242 (git) S 4100 4242 4100 0 -1 4194560", Some(4100)),
        ("77 (my (odd) name) R 12 77 12 0 -1", Some(12)),
        ("1 (systemd) S 0 1 1 0 -1", Some(0)),
        ("12 (git) S", None),
        ("nonsense", None),
    ];

    for (stat, want) in cases {
        assert_eq!(parent_of(stat), want, "{stat:?}");
    }
}

// Rule: a command line amends when one of its arguments is exactly `--amend`; the arguments are separated by NUL.
#[test]
fn a_command_line_amends_when_one_argument_is_amend() {
    let cases: [(&[u8], bool); 6] = [
        (b"git\0commit\0--amend\0-m\0Format\0", true),
        (b"git\0commit\0-a\0--amend\0--no-edit\0", true),
        (b"git\0-c\0core.hooksPath=/x\0commit\0--amend", true),
        (b"git\0commit\0-m\0--amend-me\0", false),
        (b"git\0commit\0-m\0use --amend later\0", false),
        (b"", false),
    ];

    for (cmdline, want) in cases {
        assert_eq!(is_amend(cmdline), want, "{cmdline:?}");
    }
}

// Rule: git takes an unambiguous abbreviation of `--amend`, and a word that is the value of an option (`-m --amend`) is no
// option: a command line amends only when an option of it is `--amend` or `--am`/`--ame`.
#[test]
fn a_command_line_amends_only_when_git_reads_an_amend_option_in_it() {
    let cases: [(&[u8], bool); 15] = [
        (b"git\0commit\0--ame\0", true),
        (b"git\0commit\0--am\0-m\0x\0", true),
        (b"git\0commit\0--a\0", false),
        (b"git\0ci\0--amend\0", true),
        (b"git\0commit\0-m\0--amend\0", false),
        (b"git\0commit\0--message\0--amend\0", false),
        (b"git\0commit\0-F\0--amend\0", false),
        (b"git\0commit\0-am\0--amend\0", false),
        (b"git\0commit\0-amend\0", false),
        (b"git\0commit\0-m\0one\0--amend\0", true),
        (b"git\0commit\0-F\0--amend\0--amend\0", true),
        (b"git\0commit\0--\0--amend\0", false),
        (b"git\0commit\0--amend=x\0", false),
        (b"git\0commit\0-mmessage\0--amend\0", true),
        (b"git\0amend\0", false),
    ];

    for (cmdline, want) in cases {
        assert_eq!(is_amend(cmdline), want, "{cmdline:?}");
    }
}

// Rule: the refusal of a merge that would bring another item's commits into this branch names the commit the merge
// brings in and the base that may be merged instead, and tells the agent what to run to undo the merge.
#[tokio::test]
async fn the_text_of_a_foreign_merge_names_the_merged_commit_and_the_base() {
    use agent_core::config::Language;

    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let texts = HarnessPrompts::load(&dir, &Language::default()).await.unwrap();
    let merged: CommitId = "6b65de7e4076596768ca96b48a7f94799c938740".parse().unwrap();
    let base: BranchName = "main".parse().unwrap();

    let text = foreign_merge_text(&texts, &merged, &base).unwrap();

    assert!(text.contains(merged.as_str()), "the merged commit is not named: {text}");
    assert!(
        text.contains("origin/main"),
        "the base that may be merged is not named: {text}"
    );
    assert!(
        text.contains("git merge --abort"),
        "what the agent must run instead is not named: {text}"
    );
}

// Rule: when the refusal of a foreign merge cannot be left in the run's log, the agent is told so, with the reason, in
// a text of the catalog.
#[tokio::test]
async fn the_text_of_an_unnoted_refusal_names_why_the_note_is_missing() {
    use agent_core::config::Language;

    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let texts = HarnessPrompts::load(&dir, &Language::default()).await.unwrap();
    let error = RefusalNoteError::NotRunDirectory {
        path: PathBuf::from("/tmp/elsewhere/run-ä"),
        task: "task-20261121-190924-k3x9".to_owned(),
    };

    let text = unnoted_merge_text(&texts, &error).unwrap();

    assert!(text.contains("/tmp/elsewhere/run-ä"), "the reason is not named: {text}");
    assert!(
        text.contains("task-20261121-190924-k3x9"),
        "the task of the reason is not named: {text}"
    );
}

#[tokio::test]
async fn judge_reads_config_without_opening_secrets_toml() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let home_root = dir.path().to_path_buf();
    let worktree = home_root.join("worktrees/team-agents/task-20261209-090000-abcd");
    std::fs::create_dir_all(&worktree).unwrap();
    let config = r#"
[agents.claude-1]
cli = "claude"

[investigators.inv-opus]
cli = "claude"
model = "opus"

[tiers]
normal = ["claude-1"]

[repos.team-agents]
base_branch = "main"
gate = ["make", "gate"]
"#;
    std::fs::write(home_root.join("agents.toml"), config).unwrap();
    let secrets_path = home_root.join("secrets.toml");
    std::fs::write(&secrets_path, "token = 'secret'\n").unwrap();
    std::fs::set_permissions(&secrets_path, std::fs::Permissions::from_mode(0o000)).unwrap();
    let msg_file = dir.path().join("COMMIT_EDITMSG");
    std::fs::write(&msg_file, "# comment only\n").unwrap();

    let env = Environment::new(Some(home_root.into_os_string())).in_directory(worktree);
    let outcome = judge(&env, &msg_file, None).await;

    assert!(
        matches!(outcome, Ok(Judgment::Allowed)),
        "guard-commit must not open secrets.toml: {outcome:?}"
    );
}

// ---- the worker guard through the daemon ---------------------------------------------------------------------------------

use agent_core::protocol::{Failure, FailureKind, Frame, Reply, Request as ProtocolRequest, RequestId, Response};
use agent_core::state::CommitId;
use tokio::io::AsyncReadExt;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
use tokio::net::UnixListener;

/// A task with a protected file staged in a git worktree of its own home, for the daemon-first guard.
struct GuardDaemonHome {
    /// Owns every fixture file.
    _temp: tempfile::TempDir,
    /// The home's root, as `Environment` takes it.
    root: std::path::PathBuf,
    /// The holder's worktree, `worktrees/team-agents/<task>`.
    worktree: std::path::PathBuf,
    /// The file with the message of the commit, `Step: 1.1` included.
    message: std::path::PathBuf,
}

impl GuardDaemonHome {
    /// Builds the fixture: a git worktree with a staged change over a worker file, the plan, the record and the
    /// prompts directory.
    fn new(requests: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let task: agent_core::ids::TaskId = "task-20261207-060001-a1b2".parse().unwrap();
        let worktree = root.join("worktrees/team-agents").join(task.as_str());
        std::fs::create_dir_all(&worktree).unwrap();
        git(&["init", "-q", "-b", "main"], &worktree);
        std::fs::write(worktree.join("first.txt"), "base\n").unwrap();
        git(&["add", "first.txt"], &worktree);
        git(
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.com",
                "commit",
                "-q",
                "-m",
                "Start",
            ],
            &worktree,
        );
        git(&["update-ref", "refs/remotes/origin/main", "HEAD"], &worktree);
        std::fs::write(worktree.join("first.txt"), "holder\n").unwrap();
        git(&["add", "first.txt"], &worktree);
        std::os::unix::fs::symlink(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
            root.join("prompts"),
        )
        .unwrap();
        std::fs::create_dir_all(worktree.join(".agent")).unwrap();
        std::fs::write(
            worktree.join(".agent/plan.md"),
            "Protect worker files.\n\n1. Work\n[ ] 1.1 Change file\n    For: R1\n    Files: first.txt\n",
        )
        .unwrap();
        std::fs::create_dir_all(root.join("tasks").join(task.as_str())).unwrap();
        std::fs::write(
            root.join("tasks").join(task.as_str()).join("worker-steps.json"),
            r#"{"steps":{"1.1":{"state":"out","request":42,"given":"2026-12-07T06:00:00Z"}}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("agents.toml"),
            format!(
                "[agents.claude-1]\ncli = \"claude\"\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nagentbus = \"{}\"\n\
                 [repos.team-agents]\nbase_branch = \"main\"\ngate = [\"true\"]\n[disk]\nlow_free_gb = 0\nmin_free_gb = 0\n",
                bus(&root, requests).display()
            ),
        )
        .unwrap();
        std::fs::write(root.join("secrets.toml"), "").unwrap();
        let message = temp.path().join("COMMIT_EDITMSG");
        std::fs::write(&message, "Change file\n\nStep: 1.1\n").unwrap();
        Self {
            _temp: temp,
            root,
            worktree,
            message,
        }
    }

    /// Judges `the message` as the hook would, `run_dir` left out: the verdict needs no note.
    async fn judged(self) -> Result<Judgment, Unjudged> {
        let environment = Environment::new(Some(self.root.into_os_string())).in_directory(self.worktree);
        judge(&environment, &self.message, None).await
    }
}

/// Runs git in `directory` and unwraps its success.
fn git(args: &[&str], directory: &Path) -> String {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(directory)
        .env("GIT_CONFIG_COUNT", "0")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// An executable `agentbus` that prints `requests` for `helper-dump`, written into the home `root`.
fn bus(root: &std::path::Path, requests: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let bus = root.join("guard-agentbus");
    std::fs::write(&bus, format!("#!/bin/sh\ncat <<'BUS'\n{requests}\nBUS\n")).unwrap();
    std::fs::set_permissions(&bus, std::fs::Permissions::from_mode(0o755)).unwrap();
    bus
}

/// An executable `agentbus` that refuses every subcommand as a sandboxed run is not granted the bus.
fn broken_bus(root: &std::path::Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let bus = root.join("guard-agentbus");
    std::fs::write(&bus, "#!/bin/sh\nexit 23\n").unwrap();
    std::fs::set_permissions(&bus, std::fs::Permissions::from_mode(0o755)).unwrap();
    bus
}

/// The line of an answer that tells the command is not known, as an older daemon answers `worker_requests`.
fn unknown_command_line(request: &ProtocolRequest) -> String {
    let _ = request;
    let failure = Failure {
        kind: FailureKind::Invalid,
        message: "the line is not a valid request: send one JSON request per line".to_owned(),
    };
    Frame::Response(Response::error(RequestId(0), failure))
        .to_line()
        .unwrap()
}

/// The line of an answer that carries the requests for workers as the guard reads them.
fn worker_requests_line(request: &ProtocolRequest) -> Option<String> {
    let ProtocolRequest {
        id,
        command: agent_core::protocol::Command::WorkerRequests(_),
        ..
    } = request
    else {
        return None;
    };
    let requests = vec![agent_core::decide::worker_steps::TaskRequest {
        id: agent_core::decide::worker_steps::RequestId(std::num::NonZeroU64::new(42).expect("42 is not zero")),
        step: Some("1.1".parse().expect("a valid item id")),
        status: agent_core::decide::worker_steps::RequestStatus::Running,
    }];
    let reply = Reply::WorkerRequests { requests };
    Some(Frame::Response(Response::ok(*id, reply)).to_line().unwrap())
}

/// A refusal of the worker guard names the step and the request that holds the file.
fn the_worker_refusal(judged: &Result<Judgment, Unjudged>) -> String {
    match judged {
        Ok(Judgment::Refused(text)) => text.clone(),
        other => panic!("the worker guard was expected to refuse: {other:?}"),
    }
}

/// The warning that keeps a commit allowed when the worker files could not be judged.
fn the_worker_warning(judged: &Result<Judgment, Unjudged>) -> String {
    match judged {
        Ok(Judgment::Warning(text)) => text.clone(),
        other => panic!("the worker guard was expected to warn: {other:?}"),
    }
}

#[tokio::test]
async fn a_daemon_answer_refuses_the_commit_when_the_bus_cannot_be_read() {
    let home = GuardDaemonHome::new("");
    let _busy = broken_bus(&home.root);
    let listener = UnixListener::bind(home.root.join("agent.sock")).unwrap();
    let serving = serve_one(listener, worker_requests_line);

    let (judged, _serving) = tokio::join!(home.judged(), serving);

    let text = the_worker_refusal(&judged);
    assert!(text.contains("Step 1.1 is with a worker"), "{text}");
    assert!(text.contains("first.txt"), "{text}");
}

#[tokio::test]
async fn an_older_daemon_leaves_the_bus_to_answer() {
    let home = GuardDaemonHome::new(r#"[{"id":42,"step":"1.1","status":"running"}]"#);
    let listener = UnixListener::bind(home.root.join("agent.sock")).unwrap();
    let serving = serve_one(listener, |request| Some(unknown_command_line(request)));

    let (judged, _serving) = tokio::join!(home.judged(), serving);

    let text = the_worker_refusal(&judged);
    assert!(text.contains("Step 1.1 is with a worker"), "{text}");
    assert!(text.contains("request H42"), "{text}");
}

#[tokio::test]
async fn the_guard_warns_when_the_daemon_cannot_be_asked_and_the_bus_cannot_be_read() {
    let home = GuardDaemonHome::new("");
    let _busy = broken_bus(&home.root);

    let judged = home.judged().await;

    let text = the_worker_warning(&judged);
    assert!(
        text.contains("cannot read worker requests for the commit guard"),
        "{text}"
    );
}

#[tokio::test]
async fn a_silent_daemon_leaves_the_bus_to_answer_after_its_wait() {
    use crate::client::REQUEST_TIMEOUT;

    let home = GuardDaemonHome::new(r#"[{"id":42,"step":"1.1","status":"running"}]"#);
    let listener = UnixListener::bind(home.root.join("agent.sock")).unwrap();
    let serving = serve_one_and_hold(listener);

    // The guard asking for the requests must not wait for the answer for ever: it falls back to the bus when the
    // daemon takes longer than its request timeout. The wait of the test is that timeout plus a margin; the
    // `join!` keeps the silent daemon alive until then, and `judged` ends either way.
    let (judged, _serving) = tokio::join!(
        tokio::time::timeout(REQUEST_TIMEOUT + std::time::Duration::from_secs(5), home.judged()),
        serving
    );

    let judged =
        judged.expect("the guard ends: it fell back when the daemon did not answer within its request timeout");

    let text = the_worker_refusal(&judged);
    assert!(text.contains("request H42"), "{text}");
}

/// Serves one request on `listener` and then holds the connection open without answering: like a busy daemon that
/// accepted the run's control connection before going away.
async fn serve_one_and_hold(listener: UnixListener) {
    let wait = std::time::Duration::from_secs(5);
    let Ok(Ok((stream, _))) = tokio::time::timeout(wait, listener.accept()).await else {
        return;
    };
    let (reader, _writer) = stream.into_split();
    let mut reader = tokio::io::BufReader::new(reader);
    let mut line = String::new();
    let Ok(Ok(read)) = tokio::time::timeout(wait, reader.read_line(&mut line)).await else {
        return;
    };
    if read == 0 {
        return;
    }
    // The request is read; the answer never comes. The fixture waits for the client to close the connection (the
    // reader reads until EOF), so it ends when the guard gives up on the daemon and the `join!` of the test can
    // resolve; until then the connection stays open and the guard sees a silent daemon, not a closed one.
    let mut closed = Vec::new();
    let read = tokio::time::timeout(wait * 10, reader.read_to_end(&mut closed));
    let read = read
        .await
        .expect("the guard closed its connection when it gave up on the daemon");
    // The byte count carries nothing for the fixture; the guard's closing of the connection is what ends the
    // silent daemon, so dropping it here is the specified behaviour of the fixture.
    drop(read);
}

/// Serves one request on `listener` with the line `reply` gives for it, within a short wait: a guard that asks
/// nothing keeps the fixture from waiting for ever, and the judged commit carries the fail.
async fn serve_one(listener: UnixListener, reply: fn(&ProtocolRequest) -> Option<String>) {
    let wait = std::time::Duration::from_secs(5);
    let Ok(Ok((stream, _))) = tokio::time::timeout(wait, listener.accept()).await else {
        return;
    };
    let (reader, mut writer) = stream.into_split();
    let mut reader = tokio::io::BufReader::new(reader);
    let mut line = String::new();
    let Ok(Ok(read)) = tokio::time::timeout(wait, reader.read_line(&mut line)).await else {
        return;
    };
    if read == 0 {
        return;
    }
    let Ok(request) = ProtocolRequest::from_line(line.trim()) else {
        return;
    };
    // A wrong command can also be served: the reply says what it is for, or nothing.
    if let Some(response) = reply(&request) {
        let Ok(Ok(())) = tokio::time::timeout(wait, writer.write_all(response.as_bytes())).await else {
            return;
        };
        let Ok(Ok(())) = tokio::time::timeout(wait, writer.flush()).await else {
            return;
        };
    }
}

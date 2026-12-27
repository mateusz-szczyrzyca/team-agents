//! End-to-end process test for `agent supervise` running its configured CLI inside real `agent sandbox-exec` Landlock
//! full mode.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::process::Command;

use agent_core::protocol::{ControlToken, Event, EventKind, Frame, Reply, Request, Response};
use agent_core::state::Timestamp;
use agent_runtime::sandbox::{KernelSupport, probe_kernel};

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end Landlock process fixture and assertions"
)]
fn supervise_model_run_enforces_real_landlock_mounts_end_to_end() {
    let dir = tempfile::tempdir().expect("temp dir");
    let home = dir.path().join("agents-rs");
    let state = dir.path().join("state");
    let outside = dir.path().join("outside");
    let prompts = dir.path().join("repo/prompts");
    let skills = dir.path().join("repo/skills");
    let bin_dir = dir.path().join("bin");
    let claude_config = dir.path().join("claude-config");
    let cg_base = dir.path().join("fake-cgroup");
    for path in [
        home.join("rules"),
        home.join("notifications"),
        home.join("supervisors/alpha"),
        home.join("supervisor-socket"),
        home.join("supervision/documents"),
        state.clone(),
        outside.clone(),
        prompts.join("supervisor"),
        skills.join("team-agents-supervise"),
        bin_dir.clone(),
        claude_config.clone(),
        cg_base.join("daemon"),
    ] {
        std::fs::create_dir_all(&path).expect("create dir");
    }
    std::fs::write(cg_base.join("cgroup.procs"), "1\n").expect("write cgroup.procs");
    std::fs::write(cg_base.join("cgroup.controllers"), "memory cpu pids\n").expect("write controllers");
    std::fs::write(cg_base.join("cgroup.subtree_control"), "").expect("write subtree");
    std::fs::write(cg_base.join("daemon/cgroup.procs"), "").expect("write daemon cgroup.procs");
    std::fs::write(outside.join("secret.txt"), "forbidden-secret\n").expect("write secret");
    std::fs::write(skills.join("team-agents-supervise/SKILL.md"), "# Supervise\n").expect("write skill");
    std::fs::write(home.join("supervisors/alpha/token"), "token-alpha\n").expect("write token");
    std::fs::write(
        prompts.join("supervisor/wake.md"),
        "Supervisor {{supervisor}}\n{{events}}\n",
    )
    .expect("write wake prompt");

    let report = state.join("work/report.txt");
    let fake_cli = bin_dir.join("fake-claude");
    std::fs::write(
        &fake_cli,
        format!(
            "#!/bin/sh\n\
             set -eu\n\
             if cat {outside:?} >/dev/null 2>&1; then\n\
               printf 'OUTSIDE=READ\\n' > {report:?}\n\
             else\n\
               printf 'OUTSIDE=DENIED\\n' > {report:?}\n\
             fi\n\
             printf 'SKILL=%s\\n' \"$(cat .claude/skills/team-agents-supervise/SKILL.md)\" >> {report:?}\n\
             printf 'AGENT_SKILL=%s\\n' \"$(cat .agents/skills/team-agents-supervise/SKILL.md)\" >> {report:?}\n\
             printf 'DIR=%s\\n' \"$AGENT_SUPERVISOR_DIR\" >> {report:?}\n\
             exit 9\n",
            outside = outside.join("secret.txt"),
            report = report,
        ),
    )
    .expect("write fake cli");
    std::fs::set_permissions(&fake_cli, std::fs::Permissions::from_mode(0o755)).expect("chmod fake cli");

    let agents_toml = format!(
        "[binaries]\n\
         claude = {cli:?}\n\
         [agents.normal]\n\
         cli = \"codex\"\n\
         [investigators.inv]\n\
         cli = \"claude\"\n\
         [tiers]\n\
         normal = [\"normal\"]\n\
         [control]\n\
         require_token = true\n\
         [sandbox]\n\
         mode = \"full\"\n\
         [accounts.alpha]\n\
         owner = \"alpha\"\n\
         [accounts.alpha.env]\n\
         CLAUDE_CONFIG_DIR = {claude_config:?}\n\
         [supervisors.alpha]\n\
         cli = \"claude\"\n\
         account = \"alpha\"\n",
        cli = fake_cli.to_string_lossy().into_owned(),
        claude_config = claude_config.to_string_lossy().into_owned(),
    );
    std::fs::write(home.join("agents.toml"), agents_toml).expect("write agents.toml");

    let hostctl_path = state.join("hostctl.toml");
    let hostctl_toml = format!(
        "socket = {sock:?}\nagents_home = {home:?}\nunits = [\"team-agents-daemon.service\"]\n\
         image = \"localhost/team-agents\"\nbuild = [\"true\"]\nnotify = [\"true\"]\n\
         wait_minutes = 240\nrestarts_per_hour = 4\nallow_force = false\n",
        sock = dir.path().join("hostctl.sock").to_string_lossy().into_owned(),
        home = home.to_string_lossy().into_owned(),
    );
    std::fs::write(&hostctl_path, hostctl_toml).expect("write hostctl.toml");

    let listener = UnixListener::bind(home.join("supervisor-socket/supervisor.sock")).expect("bind socket");
    let daemon = std::thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept");
        let mut writer = stream.try_clone().expect("clone");
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).expect("read subscribe");
        let req: Request = serde_json::from_str(&line).expect("parse subscribe");
        assert_eq!(req.token, Some(ControlToken::new("token-alpha".to_owned())));
        let at: Timestamp = "2026-12-27T00:00:00Z".parse().expect("ts");
        let q = Frame::Event(Event::new(
            at,
            EventKind::QuestionAsked {
                team: "team-20261226-223629-74zz".parse().expect("team"),
                task: "task-20261226-223629-1t4c".parse().expect("task"),
                number: std::num::NonZeroU32::MIN,
            },
        ));
        for frame in [
            Frame::Response(Response::ok(req.id, Reply::Subscribed { teams: vec![] })),
            q,
        ] {
            writeln!(writer, "{}", serde_json::to_string(&frame).expect("encode")).expect("write");
        }
    });

    let output = Command::new(env!("CARGO_BIN_EXE_agent"))
        .args(["supervise", "--name", "alpha", "--hostctl"])
        .arg(&hostctl_path)
        .arg("--cgroup-base")
        .arg(&cg_base)
        .env("AGENTS_HOME", &home)
        .env("AGENTS_PROMPTS_DIR", &prompts)
        .output()
        .expect("run agent supervise");
    daemon.join().expect("daemon thread");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "fake CLI exits 9 so supervise stops; stderr:\n{stderr}"
    );
    if matches!(probe_kernel(), KernelSupport::Landlock(_)) {
        let body = std::fs::read_to_string(&report)
            .unwrap_or_else(|e| panic!("fake CLI wrote report ({e}); stderr:\n{stderr}"));
        assert!(
            body.contains("OUTSIDE=DENIED"),
            "Landlock must deny outside read: {body:?}"
        );
        assert!(
            body.contains("SKILL=# Supervise"),
            "claude skills link must work: {body:?}"
        );
        assert!(
            body.contains("AGENT_SKILL=# Supervise"),
            "agents skills link must work: {body:?}"
        );
        assert!(
            body.contains(&format!("DIR={}", home.join("supervisors/alpha").display())),
            "AGENT_SUPERVISOR_DIR must be set: {body:?}"
        );
    }
}

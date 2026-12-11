//! The `agent` binary as a daemon with control authentication: the owner's token file, its rotation at a restart, and
//! the refusal of what a run may not ask.

#[cfg(test)]
mod control_daemon_process {
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Output, Stdio};
    use std::str::FromStr;
    use std::time::{Duration, Instant};

    use agent_core::config::AbsolutePath;
    use agent_runtime::store::Home;
    use rustix::process::{Pid, Signal};

    /// The longest any wait of these tests lasts.
    const PATIENCE: Duration = Duration::from_secs(30);

    /// A daemon process that is killed and waited for when the guard is dropped.
    struct Daemon(Option<Child>);

    impl Drop for Daemon {
        fn drop(&mut self) {
            if let Some(child) = self.0.as_mut() {
                // The process may have ended already; the test checks what matters, the file and the socket.
                let _ignored_when_already_gone = child.kill();
                let _ignored_when_already_waited = child.wait();
            }
        }
    }

    fn agent() -> Command {
        Command::new(env!("CARGO_BIN_EXE_agent"))
    }

    fn abs(path: &Path) -> AbsolutePath {
        AbsolutePath::from_str(path.to_str().unwrap()).unwrap()
    }

    fn prompts() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts")
    }

    /// A home with a configuration whose `claude` is the stand-in, and no state.
    fn home() -> (tempfile::TempDir, Home) {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(&abs(dir.path()));
        let fake = format!(
            "{}/../agent-runtime/tests/fixtures/run/fake-claude.sh",
            env!("CARGO_MANIFEST_DIR")
        );
        std::fs::write(
            home.config_file(),
            format!(
                "[agents.claude-1]\ncli = \"claude\"\n[plan]\nbounces = 0\n[tiers]\nnormal = [\"claude-1\"]\n[binaries]\nclaude = \"{fake}\"\n\
                 [repos.team-agents]\nbase_branch = \"main\"\ngate = [\"true\"]\n[disk]\nlow_free_gb = 0\nmin_free_gb = 0\n"
            ),
        )
        .unwrap();
        (dir, home)
    }

    fn start_daemon(home: &Home) -> Daemon {
        Daemon(Some(
            agent()
                .arg("daemon")
                .arg("--prompts-dir")
                .arg(prompts())
                .env("AGENTS_HOME", home.root())
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        ))
    }

    /// Calls `check` until it returns true, for at most [`PATIENCE`].
    fn eventually(what: &str, mut check: impl FnMut() -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !check() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Stops the daemon with SIGTERM and waits for it to end.
    fn stop(mut daemon: Daemon) -> Output {
        let child = daemon.0.take().unwrap();
        let pid = Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
        rustix::process::kill_process(pid, Signal::TERM).unwrap();
        child.wait_with_output().unwrap()
    }

    /// The owner's token as the file holds it.
    fn owner_token(home: &Home) -> String {
        std::fs::read_to_string(home.root().join("control.token")).unwrap()
    }

    #[test]
    fn owner_token_file_is_private_at_start_and_removed_at_shutdown_and_renewed_at_restart() {
        let (_dir, home) = home();
        let token_file = home.root().join("control.token");

        let first = start_daemon(&home);
        eventually("the socket", || home.socket_file().exists());
        assert!(token_file.exists(), "the daemon writes the owner's token at start");
        let mode = std::fs::metadata(&token_file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let token = owner_token(&home);
        assert_eq!(token.len(), 64);
        assert!(token.bytes().all(|byte| byte.is_ascii_hexdigit()));
        let ended = stop(first);
        assert!(ended.status.success(), "{}", String::from_utf8_lossy(&ended.stderr));
        assert!(!token_file.exists(), "a clean shutdown removes the owner's token");

        let second = start_daemon(&home);
        eventually("the socket of the second daemon", || home.socket_file().exists());
        let renewed = owner_token(&home);
        drop(stop(second));
        assert_ne!(renewed, token, "a restart writes a new owner's token");
    }
}

//! `tools/test-lock.sh` stops a holder past `TEST_LOCK_STALE_MIN` only when its test run has used no CPU for
//! `TEST_LOCK_IDLE_SEC` seconds, or when it is past `TEST_LOCK_MAX_MIN` minutes whatever it does.

#[cfg(test)]
mod test_lock_progress {
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    /// How long a test waits for a state before it fails: a bound for the polls, never a delay a test relies on.
    const BOUND: Duration = Duration::from_secs(30);

    /// The pause between two polls of a state.
    const POLL: Duration = Duration::from_millis(20);

    /// A test run that keeps one CPU busy for a few seconds and ends by itself, in the process group of the run (a
    /// `timeout` would start a group of its own).
    const CPU_LOOP: &str = "end=$((SECONDS + 8)); while ((SECONDS < end)); do :; done";

    /// A test run that sleeps and uses no CPU, ended only by the lock's takeover.
    const SLEEP: &str = "sleep 600";

    /// The exit status of a run that found the lock held (`EX_TEMPFAIL`).
    const BUSY: i32 = 75;

    fn script() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/test-lock.sh")
    }

    /// `tools/test-lock.sh` on the lock file `lock` and the limits `limits`, with nothing of the lock of the gate
    /// this test runs in.
    fn lock_script(lock: &Path, limits: &[(&str, &str)]) -> Command {
        let mut command = Command::new("bash");
        command
            .arg(script())
            .env("TEST_LOCK_FILE", lock)
            .env_remove("TEST_LOCK_HELD")
            .env_remove("TEST_LOCK_WAIT")
            .env_remove("GATE_WAIT")
            .env_remove("AGENT_GATE_RUN")
            .env_remove("TEST_LOCK_STALE_MIN")
            .env_remove("TEST_LOCK_IDLE_SEC")
            .env_remove("TEST_LOCK_MAX_MIN")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        for (name, value) in limits {
            command.env(name, value);
        }
        command
    }

    /// What a caller of the lock that did not hold it printed and returned.
    struct Answer {
        status: Option<i32>,
        stderr: String,
    }

    /// Runs `tools/test-lock.sh` with `true` as its command and waits for it, at most [`BOUND`].
    fn ask(lock: &Path, limits: &[(&str, &str)]) -> Answer {
        let mut child = lock_script(lock, limits)
            .args(["asker", "true"])
            .spawn()
            .expect("start the asking caller");
        let deadline = Instant::now() + BOUND;
        while child.try_wait().expect("poll the caller").is_none() {
            if Instant::now() > deadline {
                child.kill().expect("stop the caller that does not end");
                panic!("the caller did not end within {BOUND:?}");
            }
            std::thread::sleep(POLL);
        }
        let output = child.wait_with_output().expect("collect the caller's output");
        Answer {
            status: output.status.code(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    /// A run of `tools/test-lock.sh` that holds the lock with a command of its own.
    struct Holder {
        script: Child,
        /// The process group of the holder's command, as the lock file names it.
        pgid: u32,
    }

    impl Holder {
        /// Starts the holder and waits until the lock file names its command's process group.
        fn start(lock: &Path, limits: &[(&str, &str)], command: &str) -> Holder {
            let mut script = lock_script(lock, limits)
                .args(["holder", "bash", "-c", command])
                .spawn()
                .expect("start the holder");
            let deadline = Instant::now() + BOUND;
            loop {
                // `started=` is the last line the script writes: the file is whole once it is there.
                let text = std::fs::read_to_string(lock).unwrap_or_default();
                if text.lines().any(|line| line.starts_with("started=")) {
                    let pgid = text
                        .lines()
                        .find_map(|line| line.strip_prefix("pgid="))
                        .expect("the lock file names a process group")
                        .parse()
                        .expect("the process group is a number");
                    return Holder { script, pgid };
                }
                assert!(Instant::now() < deadline, "the holder never wrote the lock file");
                assert!(
                    script.try_wait().expect("poll the holder").is_none(),
                    "the holder ended before it wrote the lock file"
                );
                std::thread::sleep(POLL);
            }
        }

        /// Whether the holder's script is still running.
        fn alive(&mut self) -> bool {
            self.script.try_wait().expect("poll the holder").is_none()
        }

        /// Waits until the holder's script ended and nothing is left in its command's process group.
        fn wait_gone(&mut self) {
            let deadline = Instant::now() + BOUND;
            while self.alive() || group_exists(self.pgid) {
                assert!(Instant::now() < deadline, "the holder's test run is still there");
                std::thread::sleep(POLL);
            }
        }
    }

    impl Drop for Holder {
        /// A test that fails leaves nothing behind: the script stops its test run when it is terminated.
        fn drop(&mut self) {
            if self.alive() {
                let stopped = Command::new("kill").arg(self.script.id().to_string()).status();
                match stopped {
                    Ok(status) if status.success() => {}
                    other => eprintln!("could not stop the holder {}: {other:?}", self.script.id()),
                }
                if let Err(err) = self.script.wait() {
                    eprintln!("could not wait for the holder {}: {err}", self.script.id());
                }
            }
            if group_exists(self.pgid) {
                let killed = Command::new("kill")
                    .args(["-s", "KILL", "--", &format!("-{}", self.pgid)])
                    .status();
                match killed {
                    Ok(_) => {}
                    Err(err) => eprintln!("could not kill the group {}: {err}", self.pgid),
                }
            }
        }
    }

    /// Whether any process of the group `pgid` is left.
    fn group_exists(pgid: u32) -> bool {
        Command::new("kill")
            .args(["-s", "0", "--", &format!("-{pgid}")])
            .stderr(Stdio::null())
            .status()
            .expect("run kill")
            .success()
    }

    #[test]
    fn a_holder_past_the_limit_that_uses_cpu_keeps_the_lock() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let lock = dir.path().join("test.lck");
        let limits = [("TEST_LOCK_STALE_MIN", "0"), ("TEST_LOCK_IDLE_SEC", "2")];
        let mut holder = Holder::start(&lock, &limits, CPU_LOOP);

        let first = ask(&lock, &limits);
        std::thread::sleep(Duration::from_secs(3));
        let second = ask(&lock, &limits);

        assert_eq!(first.status, Some(BUSY), "{}", first.stderr);
        assert_eq!(second.status, Some(BUSY), "{}", second.stderr);
        assert!(holder.alive(), "the holder was stopped while it used the CPU");
    }

    #[test]
    fn a_holder_past_the_limit_with_no_cpu_is_taken_over() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let lock = dir.path().join("test.lck");
        let mut holder = Holder::start(&lock, &[("TEST_LOCK_STALE_MIN", "0")], SLEEP);

        let taken = ask(
            &lock,
            &[
                ("TEST_LOCK_STALE_MIN", "0"),
                ("TEST_LOCK_IDLE_SEC", "2"),
                ("TEST_LOCK_WAIT", "1"),
            ],
        );

        assert_eq!(taken.status, Some(0), "{}", taken.stderr);
        assert!(taken.stderr.contains("no CPU for"), "{}", taken.stderr);
        holder.wait_gone();
    }

    #[test]
    fn a_holder_past_the_ceiling_is_taken_over_while_busy() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let lock = dir.path().join("test.lck");
        let mut holder = Holder::start(&lock, &[], CPU_LOOP);

        let taken = ask(&lock, &[("TEST_LOCK_MAX_MIN", "0")]);

        assert_eq!(taken.status, Some(0), "{}", taken.stderr);
        assert!(taken.stderr.contains("past 0 min"), "{}", taken.stderr);
        holder.wait_gone();
    }

    #[test]
    fn a_young_holder_is_never_taken_over() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let lock = dir.path().join("test.lck");
        let mut holder = Holder::start(&lock, &[], SLEEP);

        let refused = ask(&lock, &[]);

        assert_eq!(refused.status, Some(BUSY), "{}", refused.stderr);
        assert!(
            !dir.path().join("test.lck.progress").exists(),
            "a sample was written for a young holder"
        );
        assert!(holder.alive(), "a young holder was stopped");
    }

    #[test]
    fn a_busy_message_with_someone_in_line_names_the_limits_too() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let lock = dir.path().join("test.lck");
        let mut holder = Holder::start(&lock, &[], SLEEP);
        // A place in line of a process that is alive: the holder's own script stands in for a waiting caller.
        let queue = dir.path().join("test.lck.queue");
        std::fs::create_dir(&queue).expect("create the line");
        std::fs::write(queue.join(format!("1-{}", holder.script.id())), "").expect("take a place in line");

        let refused = ask(&lock, &[]);

        assert_eq!(refused.status, Some(BUSY), "{}", refused.stderr);
        assert!(refused.stderr.contains("1 waiting in line"), "{}", refused.stderr);
        assert!(
            refused
                .stderr
                .contains("after 10 min without CPU for 60 s, or after 30 min"),
            "{}",
            refused.stderr
        );
        assert!(holder.alive(), "a young holder was stopped");
    }
}

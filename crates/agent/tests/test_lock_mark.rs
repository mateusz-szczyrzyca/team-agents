//! `tools/test-lock.sh` marks its wait for the machine test lock in `TEST_LOCK_MARK`, so the daemon can pause a gate's
//! timeout while the gate waits in line and never writes a mark when it is not told where.

#[cfg(test)]
mod test_lock_mark {
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    /// How long a test waits for a state before it fails: a bound for the polls, never a delay a test relies on.
    const BOUND: Duration = Duration::from_secs(30);

    /// The pause between two polls of a state.
    const POLL: Duration = Duration::from_millis(20);

    fn script() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/test-lock.sh")
    }

    /// `tools/test-lock.sh` on the lock file `lock`, with the wait mark `mark` when `Some`, and nothing of the lock of
    /// the gate this test runs in.
    fn lock_script(lock: &Path, mark: Option<&Path>) -> Command {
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
        match mark {
            Some(path) => command.env("TEST_LOCK_MARK", path),
            None => command.env_remove("TEST_LOCK_MARK"),
        };
        command
    }

    /// Starts a run of `tools/test-lock.sh` and waits until its lock file names the process group of its command, so
    /// the run holds the lock when this returns.
    fn start_holder(lock: &Path, args: &[&str]) -> Child {
        let mut child = lock_script(lock, None).args(args).spawn().expect("start the holder");
        let deadline = Instant::now() + BOUND;
        loop {
            // `started=` is the last line the script writes: the file is whole once it is there.
            let text = std::fs::read_to_string(lock).unwrap_or_default();
            if text.lines().any(|line| line.starts_with("started=")) {
                return child;
            }
            assert!(Instant::now() < deadline, "the holder never wrote the lock file");
            assert!(
                child.try_wait().expect("poll the holder").is_none(),
                "the holder ended before it wrote the lock file"
            );
            std::thread::sleep(POLL);
        }
    }

    /// Waits until the mark at `path` starts with `state` and returns its whole text.
    fn wait_for_mark(path: &Path, state: &str) -> String {
        let deadline = Instant::now() + BOUND;
        loop {
            let text = std::fs::read_to_string(path).unwrap_or_default();
            if text.starts_with(state) {
                return text;
            }
            assert!(Instant::now() < deadline, "the mark never read {state:?}: {text:?}");
            std::thread::sleep(POLL);
        }
    }

    /// The names of the files directly under `dir`.
    fn listing(dir: &Path) -> BTreeSet<String> {
        std::fs::read_dir(dir)
            .expect("list the directory")
            .map(|entry| entry.expect("read an entry").file_name().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn a_waiting_run_marks_its_wait_and_marks_the_lock_held_once_it_has_it() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let lock = dir.path().join("test.lck");
        let mark = dir.path().join("test-lock.mark");
        let ran = dir.path().join("ran");
        let mut holder = start_holder(&lock, &["holder", "sleep", "3"]);
        let mut waiter = lock_script(&lock, Some(&mark))
            .args(["waiter", "touch"])
            .arg(&ran)
            .env("TEST_LOCK_WAIT", "1")
            .spawn()
            .expect("start the waiter");

        let waiting = wait_for_mark(&mark, "waiting");
        let waiting_ts: u64 = waiting
            .strip_prefix("waiting ")
            .expect("waiting prefix")
            .trim()
            .parse()
            .expect("waiting unix seconds");
        assert!(waiting_ts > 0, "{waiting:?}");
        assert!(
            waiter.try_wait().expect("poll the waiter").is_none(),
            "the waiter ended while the lock was held"
        );

        let status = holder.wait().expect("wait for the holder");
        assert!(status.success());
        let output = waiter.wait_with_output().expect("wait for the waiter");
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let held = std::fs::read_to_string(&mark).expect("read the mark");
        let held_ts: u64 = held
            .strip_prefix("held ")
            .expect("held prefix")
            .trim()
            .parse()
            .expect("held unix seconds");
        assert!(held_ts >= waiting_ts, "held={held:?} waiting={waiting:?}");
        assert!(ran.exists(), "the waiting run's command must run");
    }

    #[test]
    fn a_run_without_a_mark_path_writes_no_mark_file() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let lock = dir.path().join("test.lck");

        let output = lock_script(&lock, None)
            .args(["runner", "true"])
            .output()
            .expect("run the lock");

        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(
            listing(dir.path()),
            BTreeSet::from(["test.lck".to_owned()]),
            "a run without TEST_LOCK_MARK must write no mark beside the lock"
        );
    }

    #[test]
    fn an_unwritable_mark_warns_on_one_stderr_line_and_still_runs_the_command() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let lock = dir.path().join("test.lck");
        let mark = dir.path().join("missing-parent/test-lock.mark");

        let output = lock_script(&lock, Some(&mark))
            .args(["runner", "true"])
            .output()
            .expect("run the lock");

        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let stderr = String::from_utf8_lossy(&output.stderr);
        let lines: Vec<&str> = stderr.lines().collect();
        assert_eq!(lines.len(), 1, "expected exactly one stderr line, got: {stderr:?}");
        assert!(
            lines[0].contains("test-lock: cannot write the wait mark"),
            "unexpected warning line: {:?}",
            lines[0]
        );
    }
}

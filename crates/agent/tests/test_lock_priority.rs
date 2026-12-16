//! `tools/test-lock.sh` orders waiters in line by `TEST_LOCK_PRIORITY` (`merge` first, then `member`,
//! then every other waiter), first come first served within one priority, and keeps place names that
//! older copies of the script judge by their flock.

#[cfg(test)]
mod test_lock_priority {
    use std::ffi::OsString;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    /// How long a test waits for a state before it fails: a bound for the polls, never a delay a test relies on.
    const BOUND: Duration = Duration::from_secs(30);

    /// The pause between two polls of a state.
    const POLL: Duration = Duration::from_millis(20);

    /// The path of the lock script under test.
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
            .env_remove("TEST_LOCK_PRIORITY")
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

    /// The queue directory `<lock>.queue` for a lock file.
    fn queue_dir(lock: &Path) -> PathBuf {
        let mut name: OsString = lock.as_os_str().to_os_string();
        name.push(".queue");
        PathBuf::from(name)
    }

    /// Visible place names currently in `<lock>.queue` (dot-files skipped, like shell globbing).
    fn queue_places(lock: &Path) -> Vec<String> {
        let dir = queue_dir(lock);
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
            Err(err) => panic!("list {}: {err}", dir.display()),
        };
        let mut places: Vec<String> = entries
            .map(|entry| {
                entry
                    .expect("read queue entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .filter(|name| !name.starts_with('.'))
            .collect();
        places.sort();
        places
    }

    /// Whether a non-blocking flock of `path` is denied, i.e. another process holds it.
    fn flock_denied(path: &Path) -> bool {
        match Command::new("flock")
            .arg("-n")
            .arg(path)
            .args(["-c", "true"])
            .stderr(Stdio::null())
            .status()
        {
            Ok(status) => !status.success(),
            // `flock` failing to run at all is not "the lock is free": treat the place as held.
            Err(_) => true,
        }
    }

    /// Whether `name` matches `^0[0-9]+-([0-9]+|unknown)-[0-9]+$`.
    fn is_merge_place_name(name: &str) -> bool {
        let mut parts = name.split('-');
        let Some(first) = parts.next() else {
            return false;
        };
        let Some(second) = parts.next() else {
            return false;
        };
        let Some(third) = parts.next() else {
            return false;
        };
        if parts.next().is_some() {
            return false;
        }
        let first_ok = first
            .strip_prefix('0')
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()));
        let second_ok = second == "unknown" || (!second.is_empty() && second.bytes().all(|b| b.is_ascii_digit()));
        let third_ok = !third.is_empty() && third.bytes().all(|b| b.is_ascii_digit());
        first_ok && second_ok && third_ok
    }

    /// A first run holding the lock until `release` is created.
    struct Holder {
        /// The running lock script.
        child: Option<Child>,
        /// File whose creation tells the holder's command to exit.
        release: PathBuf,
    }

    impl Holder {
        /// Starts a holder run (`TEST_LOCK_WAIT=1`) that touches `held` and polls for `release`.
        fn start(lock: &Path, held: &Path, release: &Path) -> Self {
            let mut child = lock_script(lock, None)
                .env("TEST_LOCK_WAIT", "1")
                .args([
                    "holder",
                    "sh",
                    "-c",
                    "touch \"$1\"; while [ ! -e \"$2\" ]; do sleep 0.05; done",
                    "_",
                ])
                .arg(held)
                .arg(release)
                .spawn()
                .expect("start the holder");
            let deadline = Instant::now() + BOUND;
            while !held.exists() {
                assert!(Instant::now() < deadline, "the holder never took the lock");
                assert!(
                    child.try_wait().expect("poll the holder").is_none(),
                    "the holder ended before it took the lock"
                );
                std::thread::sleep(POLL);
            }
            Self {
                child: Some(child),
                release: release.to_path_buf(),
            }
        }

        /// Writes `release` and waits for the holder to exit 0.
        fn release_and_wait(mut self) {
            fs::write(&self.release, b"go\n").expect("write the release file");
            let child = self.child.take().expect("holder child present");
            let output = child.wait_with_output().expect("wait for the holder");
            assert!(
                output.status.success(),
                "holder failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    impl Drop for Holder {
        fn drop(&mut self) {
            if let Some(mut child) = self.child.take() {
                if let Err(err) = fs::write(&self.release, b"go\n") {
                    eprintln!("could not write the release file: {err}");
                }
                if let Err(err) = child.kill() {
                    eprintln!("could not kill the holder: {err}");
                }
                if let Err(err) = child.wait() {
                    eprintln!("could not wait for the holder: {err}");
                }
            }
        }
    }

    /// A queued waiter run whose command appends its name to `order`.
    struct Waiter {
        /// The running lock script.
        child: Option<Child>,
    }

    impl Waiter {
        /// Spawns a waiter with `TEST_LOCK_WAIT=1` and optional `TEST_LOCK_PRIORITY`, then waits
        /// until `<lock>.queue` holds `expected_places` entries.
        fn start(
            lock: &Path,
            order: &Path,
            name: &str,
            priority: Option<&str>,
            expected_places: usize,
        ) -> (Self, Vec<String>) {
            let mut command = lock_script(lock, None);
            command.env("TEST_LOCK_WAIT", "1");
            if let Some(priority) = priority {
                command.env("TEST_LOCK_PRIORITY", priority);
            }
            let mut child = command
                .args([name, "sh", "-c", "echo \"$1\" >> \"$2\"", "_", name])
                .arg(order)
                .spawn()
                .expect("start the waiter");
            let deadline = Instant::now() + BOUND;
            loop {
                let places = queue_places(lock);
                if places.len() == expected_places {
                    return (Self { child: Some(child) }, places);
                }
                assert!(
                    Instant::now() < deadline,
                    "waiter {name:?} never took a place in the queue (have {places:?}, want {expected_places})"
                );
                assert!(
                    child.try_wait().expect("poll the waiter").is_none(),
                    "waiter {name:?} ended before taking a place in the queue"
                );
                std::thread::sleep(POLL);
            }
        }

        /// Waits for the waiter to exit 0 and returns its stderr.
        fn wait_stderr(mut self) -> String {
            let child = self.child.take().expect("waiter child present");
            let output = child.wait_with_output().expect("wait for the waiter");
            let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
            assert!(output.status.success(), "waiter failed: {stderr}");
            stderr
        }
    }

    impl Drop for Waiter {
        fn drop(&mut self) {
            if let Some(mut child) = self.child.take() {
                if let Err(err) = child.kill() {
                    eprintln!("could not kill the waiter: {err}");
                }
                if let Err(err) = child.wait() {
                    eprintln!("could not wait for the waiter: {err}");
                }
            }
        }
    }

    #[test]
    fn a_merge_waiter_goes_before_older_ordinary_waiters() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let lock = dir.path().join("test.lck");
        let held = dir.path().join("held");
        let release = dir.path().join("release");
        let order = dir.path().join("order");

        let holder = Holder::start(&lock, &held, &release);
        let (waiter_a, _) = Waiter::start(&lock, &order, "a", None, 1);
        let (waiter_b, _) = Waiter::start(&lock, &order, "b", Some("merge"), 2);

        holder.release_and_wait();
        waiter_a.wait_stderr();
        waiter_b.wait_stderr();

        let recorded = fs::read_to_string(&order).expect("read the recorded order");
        assert_eq!(recorded, "b\na\n");
    }

    #[test]
    fn a_member_waiter_goes_after_a_merge_waiter_and_before_an_ordinary_one() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let lock = dir.path().join("test.lck");
        let held = dir.path().join("held");
        let release = dir.path().join("release");
        let order = dir.path().join("order");

        let holder = Holder::start(&lock, &held, &release);
        let (waiter_a, _) = Waiter::start(&lock, &order, "a", None, 1);
        let (waiter_b, _) = Waiter::start(&lock, &order, "b", Some("member"), 2);
        let (waiter_c, _) = Waiter::start(&lock, &order, "c", Some("merge"), 3);

        holder.release_and_wait();
        waiter_a.wait_stderr();
        waiter_b.wait_stderr();
        waiter_c.wait_stderr();

        let recorded = fs::read_to_string(&order).expect("read the recorded order");
        assert_eq!(recorded, "c\nb\na\n");
    }

    #[test]
    fn waiters_of_one_priority_keep_the_order_they_came_in() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let lock = dir.path().join("test.lck");
        let held = dir.path().join("held");
        let release = dir.path().join("release");
        let order = dir.path().join("order");

        let holder = Holder::start(&lock, &held, &release);
        let (waiter_a, _) = Waiter::start(&lock, &order, "a", Some("merge"), 1);
        let (waiter_b, _) = Waiter::start(&lock, &order, "b", Some("merge"), 2);

        holder.release_and_wait();
        waiter_a.wait_stderr();
        waiter_b.wait_stderr();

        let recorded = fs::read_to_string(&order).expect("read the recorded order");
        assert_eq!(recorded, "a\nb\n");
    }

    #[test]
    fn an_unknown_priority_is_told_and_waits_at_the_ordinary_place() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let lock = dir.path().join("test.lck");
        let held = dir.path().join("held");
        let release = dir.path().join("release");
        let order = dir.path().join("order");

        let holder = Holder::start(&lock, &held, &release);
        let (waiter_a, _) = Waiter::start(&lock, &order, "a", None, 1);
        let (waiter_b, _) = Waiter::start(&lock, &order, "b", Some("urgent"), 2);

        holder.release_and_wait();
        waiter_a.wait_stderr();
        let stderr_b = waiter_b.wait_stderr();

        let recorded = fs::read_to_string(&order).expect("read the recorded order");
        assert_eq!(recorded, "a\nb\n");
        assert!(
            stderr_b.contains("unknown TEST_LOCK_PRIORITY urgent"),
            "expected warning in stderr, got: {stderr_b:?}"
        );
    }

    #[test]
    fn a_place_with_a_priority_is_judged_by_its_flock() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let lock = dir.path().join("test.lck");
        let held = dir.path().join("held");
        let release = dir.path().join("release");
        let order = dir.path().join("order");

        let holder = Holder::start(&lock, &held, &release);
        let (waiter_b, places) = Waiter::start(&lock, &order, "b", Some("merge"), 1);

        assert_eq!(places.len(), 1, "expected one place in queue, got: {places:?}");
        let place = &places[0];
        assert!(
            is_merge_place_name(place),
            "expected place matching ^0[0-9]+-([0-9]+|unknown)-[0-9]+$, got: {place:?}"
        );
        assert!(
            flock_denied(&queue_dir(&lock).join(place)),
            "expected non-blocking flock on {place:?} to be refused while waiter b waits"
        );

        holder.release_and_wait();
        waiter_b.wait_stderr();
    }

    #[test]
    fn without_wait_the_priority_variable_has_no_effect() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let lock = dir.path().join("test.lck");
        let held = dir.path().join("held");
        let release = dir.path().join("release");

        let holder = Holder::start(&lock, &held, &release);
        let output = lock_script(&lock, None)
            .env("TEST_LOCK_PRIORITY", "urgent")
            .args(["runner", "true"])
            .output()
            .expect("run the lock without wait");

        holder.release_and_wait();

        assert_eq!(output.status.code(), Some(75), "expected busy exit 75");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !stderr.contains("unknown TEST_LOCK_PRIORITY"),
            "expected no priority warning without TEST_LOCK_WAIT, got: {stderr:?}"
        );
    }
}

//! `tools/test-lock.sh` across PID namespaces: a waiter is alive while its place file's flock is held,
//! and a caller stops a hung holder only when it shares the holder's PID namespace.
//!
//! The other namespace is faked by writing the fields of a holder and a place; no container runs here.

#[cfg(test)]
mod test_lock_namespace {
    use std::fs;
    use std::os::unix::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    /// How long a test waits for a state before it fails: a bound for the polls, never a delay a test relies on.
    const BOUND: Duration = Duration::from_secs(30);

    /// The pause between two polls of a state.
    const POLL: Duration = Duration::from_millis(20);

    /// The exit status of a run that found the lock held (`EX_TEMPFAIL`).
    const BUSY: i32 = 75;

    /// The path of the lock script under test.
    fn script() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/test-lock.sh")
    }

    /// This process's PID namespace inode, as `readlink /proc/self/ns/pid` reports it.
    fn pid_namespace() -> String {
        let link = fs::read_link("/proc/self/ns/pid").expect("read this PID namespace");
        let text = link.to_string_lossy().into_owned();
        match text.rsplit_once('[') {
            Some((_, rest)) => rest.trim_end_matches(']').to_owned(),
            None => String::from("0"),
        }
    }

    /// `tools/test-lock.sh` on the lock file `lock` and the limits `limits`, with nothing of the lock of
    /// the gate this test runs in.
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
        /// Exit status of the caller, when it ended by itself.
        status: Option<i32>,
        /// Everything the caller wrote to stderr.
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

    /// Writes a holder file with the given fields, in that order.
    fn write_holder(lock: &Path, fields: &[(&str, &str)]) {
        let mut text = String::new();
        for (key, value) in fields {
            text.push_str(key);
            text.push('=');
            text.push_str(value);
            text.push('\n');
        }
        fs::write(lock, text).expect("write the holder file");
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

    /// A process that holds the lock file's flock in a process group of its own and sleeps until it is
    /// stopped. Its process group is its PID, so a takeover that signals it also releases the lock.
    struct FlockHolder {
        /// The holder process.
        child: Child,
    }

    impl FlockHolder {
        /// Starts the holder and waits until it really holds the lock.
        fn start(lock: &Path) -> FlockHolder {
            let path = lock.to_str().expect("the lock path is UTF-8");
            let mut child = Command::new("bash")
                .args(["-c", "exec 9>>\"$1\"; flock 9 || exit 1; exec sleep 120", "_"])
                .arg(path)
                .process_group(0)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("start the flock holder");
            let deadline = Instant::now() + BOUND;
            while !flock_denied(lock) {
                assert!(Instant::now() < deadline, "the flock holder never took the lock");
                assert!(
                    child.try_wait().expect("poll the flock holder").is_none(),
                    "the flock holder ended before it took the lock"
                );
                std::thread::sleep(POLL);
            }
            FlockHolder { child }
        }

        /// The PID of the holder, which is also its process group.
        fn pgid(&self) -> u32 {
            self.child.id()
        }

        /// Whether the holder is still running.
        fn alive(&mut self) -> bool {
            self.child.try_wait().expect("poll the holder").is_none()
        }

        /// Waits until the holder was stopped and its process group is gone.
        fn wait_gone(&mut self) {
            let deadline = Instant::now() + BOUND;
            while self.alive() || group_exists(self.pgid()) {
                assert!(Instant::now() < deadline, "the hung holder is still there");
                std::thread::sleep(POLL);
            }
        }
    }

    impl Drop for FlockHolder {
        /// A test that fails leaves nothing behind.
        fn drop(&mut self) {
            if self.alive() {
                let killed = Command::new("kill")
                    .args(["-s", "KILL", "--", &format!("-{}", self.child.id())])
                    .status();
                if let Err(err) = killed {
                    eprintln!("could not kill the holder group: {err}");
                }
                if let Err(err) = self.child.wait() {
                    eprintln!("could not wait for the holder: {err}");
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

    /// A PID that is not alive in this namespace: a process started and reaped here.
    fn dead_pid() -> u32 {
        let mut child = Command::new("true").spawn().expect("start a short process");
        let pid = child.id();
        child.wait().expect("reap the short process");
        pid
    }

    /// A sleeping process group of its own, to watch whether a takeover signals it.
    struct Victim {
        /// The sleeping process.
        child: Child,
    }

    impl Victim {
        /// Starts a `sleep` in a process group of its own.
        fn start() -> Victim {
            let child = Command::new("sleep")
                .arg("120")
                .process_group(0)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("start the victim");
            Victim { child }
        }

        /// The process group of the victim.
        fn pgid(&self) -> u32 {
            self.child.id()
        }

        /// Whether the victim is still running.
        fn alive(&mut self) -> bool {
            self.child.try_wait().expect("poll the victim").is_none()
        }
    }

    impl Drop for Victim {
        /// A test that fails leaves nothing behind.
        fn drop(&mut self) {
            if self.alive() {
                let killed = Command::new("kill")
                    .args(["-s", "KILL", "--", &format!("-{}", self.child.id())])
                    .status();
                if let Err(err) = killed {
                    eprintln!("could not kill the victim group: {err}");
                }
                if let Err(err) = self.child.wait() {
                    eprintln!("could not wait for the victim: {err}");
                }
            }
        }
    }

    #[test]
    fn a_holder_in_another_pid_namespace_is_reported_and_never_signalled() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let lock = dir.path().join("test.lck");
        let _holder = FlockHolder::start(&lock);
        let mut victim = Victim::start();
        let foreign = "1234567890";
        write_holder(
            &lock,
            &[
                ("label", "container-gate"),
                ("dir", "/tmp/work"),
                ("pid", "99999"),
                ("pgid", &victim.pgid().to_string()),
                ("pidns", foreign),
                ("start", "1"),
                ("started", "2026-01-01T00:00:00+00:00"),
            ],
        );

        let refused = ask(&lock, &[("TEST_LOCK_MAX_MIN", "0")]);

        assert_eq!(refused.status, Some(BUSY), "{}", refused.stderr);
        assert!(refused.stderr.contains(foreign), "{}", refused.stderr);
        assert!(refused.stderr.contains("PID namespace"), "{}", refused.stderr);
        assert!(victim.alive(), "the foreign holder's group was signalled");
    }

    #[test]
    fn a_holder_is_never_signalled_when_this_pid_namespace_cannot_be_read() {
        // A `readlink` that fails stands in for an unreadable /proc/self/ns/pid. The holder's
        // namespace is then unknown here, so a holder that says `pidns=0` must not be taken as ours.
        let dir = tempfile::tempdir().expect("temporary directory");
        let lock = dir.path().join("test.lck");
        let bin = dir.path().join("bin");
        fs::create_dir(&bin).expect("create the bin directory");
        let fake = bin.join("readlink");
        fs::write(&fake, "#!/bin/sh\nexit 1\n").expect("write the fake readlink");
        fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .expect("make the fake readlink executable");
        let _holder = FlockHolder::start(&lock);
        let mut victim = Victim::start();
        write_holder(
            &lock,
            &[
                ("label", "stale-holder"),
                ("dir", "/tmp/work"),
                ("pid", "99999"),
                ("pgid", &victim.pgid().to_string()),
                ("pidns", "0"),
                ("start", "1"),
                ("started", "2026-01-01T00:00:00+00:00"),
            ],
        );
        let path = format!("{}:{}", bin.display(), std::env::var("PATH").expect("PATH is set"));

        let mut child = lock_script(&lock, &[("TEST_LOCK_MAX_MIN", "0")])
            .env("PATH", path)
            .args(["asker", "true"])
            .spawn()
            .expect("start the asking caller");
        let deadline = Instant::now() + BOUND;
        while child.try_wait().expect("poll the caller").is_none() {
            assert!(Instant::now() < deadline, "the caller did not end within {BOUND:?}");
            std::thread::sleep(POLL);
        }
        let output = child.wait_with_output().expect("collect the caller's output");

        assert_eq!(
            output.status.code(),
            Some(BUSY),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(victim.alive(), "a holder of an unknown namespace was signalled");
    }

    #[test]
    fn a_hung_holder_in_this_pid_namespace_is_stopped() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let lock = dir.path().join("test.lck");
        let mut holder = FlockHolder::start(&lock);
        write_holder(
            &lock,
            &[
                ("label", "host-gate"),
                ("dir", "/tmp/work"),
                ("pid", &holder.pgid().to_string()),
                ("pgid", &holder.pgid().to_string()),
                ("pidns", &pid_namespace()),
                ("start", "1"),
                ("started", "2026-01-01T00:00:00+00:00"),
            ],
        );

        let taken = ask(&lock, &[("TEST_LOCK_WAIT", "1"), ("TEST_LOCK_MAX_MIN", "0")]);

        assert_eq!(taken.status, Some(0), "{}", taken.stderr);
        assert!(taken.stderr.contains("taken for hung"), "{}", taken.stderr);
        holder.wait_gone();
    }

    #[test]
    fn a_hung_holder_without_a_pidns_is_stopped_by_the_old_rules() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let lock = dir.path().join("test.lck");
        let mut holder = FlockHolder::start(&lock);
        write_holder(
            &lock,
            &[
                ("label", "old-gate"),
                ("dir", "/tmp/work"),
                ("pid", &holder.pgid().to_string()),
                ("pgid", &holder.pgid().to_string()),
                ("start", "1"),
                ("started", "2026-01-01T00:00:00+00:00"),
            ],
        );

        let taken = ask(&lock, &[("TEST_LOCK_WAIT", "1"), ("TEST_LOCK_MAX_MIN", "0")]);

        assert_eq!(taken.status, Some(0), "{}", taken.stderr);
        assert!(taken.stderr.contains("taken for hung"), "{}", taken.stderr);
        holder.wait_gone();
    }

    #[test]
    fn a_waiter_held_by_another_process_stays_in_line() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let lock = dir.path().join("test.lck");
        let _holder = FlockHolder::start(&lock);
        let queue = dir.path().join("test.lck.queue");
        fs::create_dir(&queue).expect("create the queue");
        let place = queue.join(format!("1000-{}-{}", pid_namespace(), dead_pid()));
        fs::write(&place, "").expect("write the place");
        // the place's flock is held by a process of its own group, which the guard stops even when an assertion fails
        let _place_holder = FlockHolder::start(&place);

        let refused = ask(&lock, &[]);

        assert_eq!(refused.status, Some(BUSY), "{}", refused.stderr);
        assert!(refused.stderr.contains("1 waiting in line"), "{}", refused.stderr);
        assert!(place.exists(), "the place of a live waiter was removed");
    }

    /// A field the holder file holds, as `key=value`.
    fn holder_field(lock: &Path, key: &str) -> Option<String> {
        let text = fs::read_to_string(lock).ok()?;
        text.lines()
            .find_map(|line| line.strip_prefix(&format!("{key}=")).map(str::to_owned))
    }

    /// Sends `signal` to the process group `pgid`; a group that is already gone is an expected answer.
    fn signal_group(pgid: u32, signal: &str) {
        let signalled = Command::new("kill")
            .args(["-s", signal, "--", &format!("-{pgid}")])
            .status();
        if let Err(err) = signalled {
            eprintln!("could not signal the process group {pgid}: {err}");
        }
    }

    /// A holder the script starts itself, so its own holder fields are the ones under test.
    struct ScriptHolder {
        /// The running holder script.
        child: Child,
        /// The lock file the script writes its fields into.
        lock: PathBuf,
    }

    impl ScriptHolder {
        /// Starts `test-lock.sh holder sleep 120` and waits for the script to write the holder fields.
        fn start(lock: &Path) -> ScriptHolder {
            let mut child = lock_script(lock, &[])
                .args(["holder", "sleep", "120"])
                .process_group(0)
                .spawn()
                .expect("start the script holder");
            let deadline = Instant::now() + BOUND;
            while Instant::now() < deadline {
                if holder_field(lock, "label").as_deref() == Some("holder")
                    || child.try_wait().expect("poll the script holder").is_some()
                {
                    break;
                }
                std::thread::sleep(POLL);
            }
            ScriptHolder {
                child,
                lock: lock.to_path_buf(),
            }
        }
    }

    impl Drop for ScriptHolder {
        /// A test that fails leaves nothing behind: the script's own `TERM` trap stops the test command it
        /// started in a group of its own, and that group is killed when the script does not answer.
        fn drop(&mut self) {
            if self.child.try_wait().expect("poll the script holder").is_some() {
                return;
            }
            signal_group(self.child.id(), "TERM");
            let deadline = Instant::now() + BOUND;
            while self.child.try_wait().expect("poll the script holder").is_none() {
                if Instant::now() > deadline {
                    signal_group(self.child.id(), "KILL");
                    if let Some(pgid) = holder_field(&self.lock, "pgid").and_then(|pgid| pgid.parse::<u32>().ok()) {
                        signal_group(pgid, "KILL");
                    }
                    break;
                }
                std::thread::sleep(POLL);
            }
            if let Err(err) = self.child.wait() {
                eprintln!("could not wait for the script holder: {err}");
            }
        }
    }

    #[test]
    fn a_script_holder_writes_its_own_pid_namespace() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let lock = dir.path().join("test.lck");
        let _holder = ScriptHolder::start(&lock);

        assert_eq!(
            holder_field(&lock, "pidns").as_deref(),
            Some(pid_namespace().as_str()),
            "the holder must record the PID namespace it runs in: {:?}",
            fs::read_to_string(&lock)
        );
    }

    /// A CPU sample is written into the progress file in place: the file is a bind mount in the daemon's
    /// container, and a rename onto a mount point fails there (`Device or resource busy`), while on the host
    /// it would replace the inode the container still holds.
    #[test]
    fn a_cpu_sample_is_written_in_place_so_the_progress_file_keeps_its_inode() {
        use std::os::unix::fs::MetadataExt;

        let dir = tempfile::tempdir().expect("temporary directory");
        let lock = dir.path().join("test.lck");
        let _holder = ScriptHolder::start(&lock);
        let progress = dir.path().join("test.lck.progress");
        fs::write(&progress, "").expect("create the progress file");
        let before = fs::metadata(&progress).expect("stat the progress file").ino();

        let answer = ask(&lock, &[("TEST_LOCK_STALE_MIN", "0"), ("TEST_LOCK_IDLE_SEC", "0")]);

        assert_eq!(answer.status, Some(BUSY), "the holder is not taken: {}", answer.stderr);
        let after = fs::metadata(&progress).expect("stat the progress file").ino();
        assert_eq!(after, before, "the sample must be written into the same file");
        let text = fs::read_to_string(&progress).expect("read the progress file");
        assert!(text.contains("pgid="), "the sample is written: {text:?}");
    }

    /// A waiting caller of the lock, stopped when the test ends, also when the test fails.
    struct Waiter(Child);

    impl Drop for Waiter {
        /// Stops the waiting caller if the test has not done it.
        fn drop(&mut self) {
            if self.0.try_wait().ok().flatten().is_none() {
                // A failure here is reported, not panicked: a panic in a drop during a failing test aborts it.
                if let Err(err) = self.0.kill() {
                    eprintln!("the waiting caller was not stopped: {err}");
                }
                if let Err(err) = self.0.wait() {
                    eprintln!("the waiting caller was not collected: {err}");
                }
            }
        }
    }

    /// A waiter's place is locked from the moment another caller can see it: a caller that saw it unlocked
    /// would drop it as the place of a dead waiter. The window between creating and locking it is too short to
    /// show with a test, so this checks the state the window leads to, and that no temporary place is left.
    /// Test-First: not possible — the race has no observable state of its own.
    #[test]
    fn a_waiter_place_is_locked_as_soon_as_it_is_visible() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let lock = dir.path().join("test.lck");
        let queue = dir.path().join("test.lck.queue");
        let _holder = ScriptHolder::start(&lock);
        let mut waiter = Waiter(
            lock_script(&lock, &[])
                .args(["waiter", "true"])
                .env("TEST_LOCK_WAIT", "1")
                .spawn()
                .expect("start the waiting caller"),
        );

        let deadline = Instant::now() + BOUND;
        let place = loop {
            let visible = fs::read_dir(&queue).ok().and_then(|entries| {
                entries.filter_map(Result::ok).map(|entry| entry.path()).find(|path| {
                    path.file_name()
                        .is_some_and(|name| !name.to_string_lossy().starts_with('.'))
                })
            });
            if let Some(path) = visible {
                break path;
            }
            assert!(Instant::now() < deadline, "the waiter took no place within {BOUND:?}");
            std::thread::sleep(POLL);
        };

        assert!(
            flock_denied(&place),
            "a visible place must already be locked: {}",
            place.display()
        );
        let temporary: Vec<_> = fs::read_dir(&queue)
            .expect("read the queue")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name())
            .filter(|name| name.to_string_lossy().starts_with('.'))
            .collect();
        assert!(temporary.is_empty(), "no temporary place is left: {temporary:?}");
        waiter.0.kill().expect("stop the waiting caller");
        waiter.0.wait().expect("collect the waiting caller");
    }

    /// The Makefile of the repository with one target added, in a temporary directory: the target prints the
    /// `AGENTS_PROMPTS_DIR` its recipe sees. The repository's own files stay unchanged.
    #[test]
    fn make_does_not_pass_the_prompts_directory_to_the_tests() {
        let dir = tempfile::tempdir().expect("temporary directory");
        let makefile = dir.path().join("Makefile");
        let repo_makefile = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Makefile");
        let mut text = fs::read_to_string(&repo_makefile).expect("read the repository Makefile");
        text.push_str("\nprobe-prompts:\n\t@printf '[%s]\\n' \"$$AGENTS_PROMPTS_DIR\"\n");
        fs::write(&makefile, text).expect("write the probe Makefile");

        let out = Command::new("make")
            .arg("-s")
            .arg("-f")
            .arg(&makefile)
            .arg("probe-prompts")
            .env("AGENTS_PROMPTS_DIR", "/nonexistent/prompts")
            .output()
            .expect("run make");

        assert!(out.status.success(), "make failed: {out:?}");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "[]\n",
            "the recipe must not see the prompts directory of the calling daemon or run"
        );
    }
}

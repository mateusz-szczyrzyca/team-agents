//! The helper that sends a test daemon's standard output and error to files (#741): a process that writes far more
//! than any pipe holds ends without anyone reading its output, and what it wrote comes back whole.

#[cfg(test)]
#[path = "support/daemon_output.rs"]
mod daemon_output;

#[cfg(test)]
mod daemon_output_process {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use crate::daemon_output::{self, DaemonOutputFiles};

    /// How long the writer may take: it only copies 2 MiB to two files.
    const PATIENCE: Duration = Duration::from_secs(30);

    /// One MiB, sixteen times what a pipe holds by default and 128 times what it holds past `fs.pipe-user-pages-soft`.
    const WRITTEN: usize = 1 << 20;

    #[test]
    fn a_process_that_writes_more_than_a_pipe_holds_ends_unread_and_its_output_comes_back_whole() {
        let dir = tempfile::tempdir().unwrap();
        let mut child = Command::new("sh")
            .args(["-c", "head -c 1048576 /dev/zero; head -c 1048576 /dev/zero >&2"])
            .stdin(Stdio::null())
            .daemon_output_in(dir.path())
            .spawn()
            .unwrap();
        // Nobody reads the output while the process runs: with pipes it would block in `write(2)` and never end.
        let deadline = Instant::now() + PATIENCE;
        while child.try_wait().unwrap().is_none() {
            assert!(
                Instant::now() < deadline,
                "the writer did not end: its output blocked it"
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        let output = daemon_output::wait(child, dir.path());

        assert!(output.status.success(), "{:?}", output.status);
        assert_eq!(output.stdout.len(), WRITTEN);
        assert_eq!(output.stderr.len(), WRITTEN);
    }

    #[test]
    fn a_second_start_in_the_same_directory_returns_only_what_the_second_process_wrote() {
        let dir = tempfile::tempdir().unwrap();
        let start = |text: &str| {
            Command::new("sh")
                .args(["-c", &format!("echo {text}; echo {text} >&2")])
                .stdin(Stdio::null())
                .daemon_output_in(dir.path())
                .spawn()
                .unwrap()
        };
        daemon_output::wait(start("first"), dir.path());

        let output = daemon_output::wait(start("second"), dir.path());

        assert_eq!(String::from_utf8(output.stdout).unwrap(), "second\n");
        assert_eq!(String::from_utf8(output.stderr).unwrap(), "second\n");
    }
}

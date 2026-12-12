//! The standard output and error of a daemon that a process test starts go to files, never to pipes (#741).
//!
//! A test that pipes the daemon's streams and reads them only after the daemon ended leaves the daemon blocked in
//! `write(2)` once a pipe is full. A pipe normally holds 64 KB, but when the user's pipes together pass
//! `fs.pipe-user-pages-soft` the kernel gives every new pipe only 8 KB, less than the log records one test makes:
//! the daemon then stops answering and the test times out. A file never fills, so the daemon never waits for the test.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output};

/// The file in `dir` that receives the daemon's standard output.
fn stdout_file(dir: &Path) -> PathBuf {
    dir.join("daemon.stdout")
}

/// The file in `dir` that receives the daemon's standard error, where it writes its log records.
fn stderr_file(dir: &Path) -> PathBuf {
    dir.join("daemon.stderr")
}

/// Sends the standard output and error of a command to files instead of pipes.
pub(crate) trait DaemonOutputFiles {
    /// Sends the standard output and error to new, empty files in `dir`, replacing those of a daemon started earlier
    /// in the same directory, so that [`wait`] returns what this daemon alone wrote.
    fn daemon_output_in(&mut self, dir: &Path) -> &mut Self;
}

impl DaemonOutputFiles for Command {
    fn daemon_output_in(&mut self, dir: &Path) -> &mut Self {
        let stdout = File::create(stdout_file(dir)).expect("the daemon's stdout file is created");
        let stderr = File::create(stderr_file(dir)).expect("the daemon's stderr file is created");
        self.stdout(stdout).stderr(stderr)
    }
}

/// Waits for `child`, started with [`DaemonOutputFiles::daemon_output_in`] in `dir`, and returns its exit status with
/// what it wrote, read back from the files: the same [`Output`] that `wait_with_output` gives for piped streams.
pub(crate) fn wait(mut child: Child, dir: &Path) -> Output {
    let status = child.wait().expect("the daemon is waited for");
    Output {
        status,
        stdout: std::fs::read(stdout_file(dir)).expect("the daemon's stdout file is read"),
        stderr: std::fs::read(stderr_file(dir)).expect("the daemon's stderr file is read"),
    }
}

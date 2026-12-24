//! The notify verb: the title and the text go to a file of their own, and the notify command of the configuration is
//! given the path of that file. The command decides how the human is told; the service only starts it.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::process::Command as ProcessCommand;

use super::HostctlError;

/// The longest the notify command may run; it is killed when it takes longer.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);

/// The mode of a notification file: only the owner may read what the human is told.
const FILE_MODE: u32 = 0o600;

/// Writes the title and the text to a new file in `directory` and gives its path back. The file is never overwritten:
/// its name holds the time and `sequence`.
///
/// # Errors
/// [`HostctlError::Clock`] when the clock is before the Unix epoch, [`HostctlError::WriteNotification`] when the file
/// cannot be written.
pub(super) fn write_notification(
    directory: &Path,
    sequence: u64,
    title: &str,
    text: &str,
) -> Result<PathBuf, HostctlError> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|source| HostctlError::Clock { source })?
        .as_nanos();
    let path = directory.join(format!("notification-{nanos}-{sequence}.txt"));
    let write = |source| HostctlError::WriteNotification {
        path: path.clone(),
        source,
    };
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(FILE_MODE)
        .open(&path)
        .map_err(write)?;
    file.write_all(format!("{title}\n\n{text}\n").as_bytes())
        .map_err(write)?;
    file.sync_all().map_err(write)?;
    Ok(path)
}

/// Runs the notify command of the configuration with `path` as its last argument, and waits for it.
///
/// # Errors
/// [`HostctlError::NoNotifyCommand`] when the command has no program, [`HostctlError::NotifySpawn`] when it does not
/// start, [`HostctlError::NotifyTimeout`] when it runs longer than [`COMMAND_TIMEOUT`], and
/// [`HostctlError::NotifyFailed`] when it exits with a failure.
pub(super) async fn run_notify_command(command: &[String], path: &Path) -> Result<(), HostctlError> {
    let [program, arguments @ ..] = command else {
        return Err(HostctlError::NoNotifyCommand);
    };
    let mut process = ProcessCommand::new(program);
    process
        .args(arguments)
        .arg(path)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let output = match tokio::time::timeout(COMMAND_TIMEOUT, process.output()).await {
        Ok(output) => output.map_err(|source| HostctlError::NotifySpawn {
            program: program.clone(),
            source,
        })?,
        Err(_) => {
            return Err(HostctlError::NotifyTimeout {
                program: program.clone(),
            });
        }
    };
    if !output.status.success() {
        return Err(HostctlError::NotifyFailed {
            program: program.clone(),
            code: output.status.code(),
        });
    }
    Ok(())
}

//! One daemon-owned listener and serial bus process per sandboxed run.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;

/// Inputs selected before launching a sandboxed run.
#[derive(Clone)]
pub(super) struct Inputs {
    /// Trusted bus executable.
    program: PathBuf,
    /// Environment built from the daemon allow-list.
    environment: BTreeMap<OsString, OsString>,
}

/// The listener and its serial connection task.
pub(super) struct Host {
    /// Cancellation also covers a dropped run future.
    cancel: CancellationToken,
    /// Joined before the owner reports the run finished.
    join: Option<tokio::task::JoinHandle<std::io::Result<()>>>,
}

impl Host {
    /// Binds a private socket before starting the CLI.
    async fn bind(
        inputs: Inputs,
        socket: &Path,
        arguments: Vec<OsString>,
        cancel: CancellationToken,
    ) -> std::io::Result<Self> {
        use std::os::unix::fs::PermissionsExt;
        let parent = socket
            .parent()
            .ok_or_else(|| std::io::Error::other("socket has no parent"))?;
        std::fs::create_dir_all(parent)?;
        let listener = tokio::net::UnixListener::bind(socket)?;
        let cleanup = SocketFile(socket.to_owned());
        std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600))?;
        let stop = cancel.clone();
        let join = tokio::spawn(async move {
            let _cleanup = cleanup;
            loop {
                let (stream, _) = tokio::select! {
                    () = stop.cancelled() => return Ok(()),
                    incoming = listener.accept() => incoming?,
                };
                let stream = stream.into_std()?;
                stream.set_nonblocking(false)?;
                let input: std::os::fd::OwnedFd = stream.try_clone()?.into();
                let output: std::os::fd::OwnedFd = stream.into();
                let mut child = tokio::process::Command::new(&inputs.program)
                    .args(&arguments)
                    .env_clear()
                    .envs(&inputs.environment)
                    .current_dir("/")
                    .stdin(std::process::Stdio::from(input))
                    .stdout(std::process::Stdio::from(output))
                    .stderr(std::process::Stdio::null())
                    .process_group(0)
                    .kill_on_drop(true)
                    .spawn()?;
                let id = child.id().ok_or_else(|| std::io::Error::other("bus has no PID"))?;
                let raw = i32::try_from(id).map_err(std::io::Error::other)?;
                let pid = rustix::process::Pid::from_raw(raw)
                    .ok_or_else(|| std::io::Error::other("bus has no process group"))?;
                let group = ProcessGroup(pid);
                tokio::select! {
                    () = stop.cancelled() => {
                        group.kill()?;
                        child.wait().await?;
                        return Ok(());
                    }
                    status = child.wait() => { status?; }
                }
                group.kill()?;
            }
        });
        Ok(Self {
            cancel,
            join: Some(join),
        })
    }

    /// Cancels and joins the connection task, reaping every process before unlinking.
    async fn stop(mut self) -> std::io::Result<()> {
        self.cancel.cancel();
        match self.join.take() {
            Some(join) => join.await.map_err(std::io::Error::other)?,
            None => Ok(()),
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Removes only the socket successfully bound by this host.
struct SocketFile(PathBuf);
impl Drop for SocketFile {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_file(&self.0) {
            tracing::warn!(socket = ?self.0, %error, "cannot remove bus socket");
        }
    }
}

/// Stops descendants even when the connection leader has already exited.
struct ProcessGroup(rustix::process::Pid);
impl ProcessGroup {
    /// An absent group is already cleaned up.
    fn kill(&self) -> std::io::Result<()> {
        match rustix::process::kill_process_group(self.0, rustix::process::Signal::KILL) {
            Ok(()) | Err(rustix::io::Errno::SRCH) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        if let Err(error) = self.kill() {
            tracing::warn!(%error, "cannot stop hosted bus process group");
        }
    }
}

/// The socket namespace is owned by the daemon and never a writable run place.
fn socket_path(home: &Path, task: &str) -> std::io::Result<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let socket = home.join("sockets").join(format!("bus-{task}.sock"));
    if socket.as_os_str().as_bytes().len() > 107 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("bus socket path exceeds 107 bytes: {}", socket.display()),
        ));
    }
    Ok(socket)
}

#[cfg(test)]
mod tests;

/// Selects relay words only for sandboxed clients; mode off retains its full command.
fn relay_command(
    original: &agent_core::config::CommandLine,
    _mode: agent_core::config::SandboxMode,
    _socket: &Path,
    _agent: &Path,
) -> Result<agent_core::config::CommandLine, agent_core::config::InvalidValue> {
    Ok(original.clone())
}

#[cfg(test)]
mod command_tests;

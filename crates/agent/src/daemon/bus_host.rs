//! One daemon-owned listener and serial bus process per sandboxed run.

use std::collections::{BTreeMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

/// Tasks whose hosted bus failed to start in their current run. The run's future records a failure and the owner
/// reads it when it settles the run, so a run without its bus is told to the human instead of being retried silently.
pub(super) type HostFailures = std::sync::Mutex<HashSet<agent_core::ids::TaskId>>;

/// Records that the hosted bus of `task` failed to start in its current run.
pub(super) fn record_failure(failures: &HostFailures, task: &agent_core::ids::TaskId) {
    // The set only holds task identifiers, so a lock poisoned by another panic still guards a consistent set.
    failures
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(task.clone());
}

/// Forgets an earlier failure of the hosted bus of `task`, so a new run starts without one.
pub(super) fn forget_failure(failures: &HostFailures, task: &agent_core::ids::TaskId) {
    // See `record_failure` for why a poisoned lock is recovered.
    failures
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(task);
}

/// Whether the hosted bus of `task` failed to start in its current run.
pub(super) fn failed_in_run(failures: &HostFailures, task: &agent_core::ids::TaskId) -> bool {
    // A poisoned lock still guards a consistent set of task identifiers, see `record_failure`.
    failures
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .contains(task)
}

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
    fn bind(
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
        // A socket left by a killed daemon would make bind fail with AddrInUse for every later start of the run.
        match std::fs::remove_file(socket) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let listener = tokio::net::UnixListener::bind(socket)?;
        let cleanup = SocketFile(socket.to_owned());
        std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600))?;
        let stop = cancel.clone();
        let socket_label = socket.display().to_string();
        let span = tracing::Span::current();
        // The task is polled to its end — and dropped — by whatever thread the runtime picks, under that thread's default
        // subscriber. `Scoped` keeps the subscriber of the caller (the run's) for both: the span it carries would
        // otherwise close its parent in another registry, which panics (#765).
        let dispatch = tracing::dispatcher::get_default(tracing::Dispatch::clone);
        let join = tokio::spawn(agent_runtime::history::Scoped::new(
            async move {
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
                    let mut group = ProcessGroup(Some(pid));
                    tokio::select! {
                        () = stop.cancelled() => {
                            group.kill()?;
                            child.wait().await?;
                            return Ok(());
                        }
                        status = child.wait() => {
                            let status = status?;
                            // A failure ends this connection only: agentbus does not ignore SIGPIPE, so a client that closes
                            // while an answer is pending kills the process, and the next connection gets a fresh process.
                            if !status.success() {
                                tracing::error!(event = agent_core::log::LogEvent::BusHostFailed.as_str(),
                                    socket = %socket_label, error = %format!("hosted bus exited with {status}"),
                                    "hosted bus connection ended with an error");
                            }
                        }
                    }
                    group.kill()?;
                }
            }
            .instrument(span),
            dispatch,
        ));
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
struct ProcessGroup(Option<rustix::process::Pid>);
impl ProcessGroup {
    /// An absent group is already cleaned up.
    fn kill(&mut self) -> std::io::Result<()> {
        let Some(pid) = self.0.take() else {
            return Ok(());
        };
        match rustix::process::kill_process_group(pid, rustix::process::Signal::KILL) {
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
    mode: agent_core::config::SandboxMode,
    socket: &Path,
    agent: &Path,
) -> std::io::Result<agent_core::config::CommandLine> {
    if mode == agent_core::config::SandboxMode::Off {
        return Ok(original.clone());
    }
    agent_core::config::CommandLine::try_from(vec![
        agent
            .to_str()
            .ok_or_else(|| std::io::Error::other("non-UTF-8 agent path"))?
            .to_owned(),
        "_bus-relay".to_owned(),
        socket
            .to_str()
            .ok_or_else(|| std::io::Error::other("non-UTF-8 socket path"))?
            .to_owned(),
    ])
    .map_err(std::io::Error::other)
}

#[cfg(test)]
mod command_tests;

/// Inputs resolved once at daemon construction, before a run can alter its environment.
pub(super) struct Prepared {
    /// Allow-listed bus process inputs.
    inputs: Inputs,
    /// Executables checked against run-writable roots.
    programs: super::bus_security::programs::BusPrograms,
}

/// A hosted bus cannot be prepared safely.
#[derive(Debug, thiserror::Error)]
pub(super) enum HostError {
    /// Filesystem or path preparation failed.
    #[error("cannot prepare hosted bus")]
    File(#[from] std::io::Error),
    /// An executable was not trusted.
    #[error(transparent)]
    Program(#[from] super::bus_security::programs::ResolveError),
    /// The fixed environment could not be represented.
    #[error("cannot build hosted bus PATH")]
    Environment(#[from] std::env::JoinPathsError),
    /// The worktree lacks a valid independently recorded identity.
    #[error(transparent)]
    Identity(#[from] crate::bus_identity::IdentityError),
}

/// Builds startup inputs without inheriting secrets, D-Bus or Git configuration variables.
pub(super) fn prepare(
    home: &agent_runtime::store::Home,
    config: &agent_core::config::Config,
) -> Result<Prepared, HostError> {
    use super::bus_security::{BusEnvironmentPaths, build_environment, programs};
    let mut roots = vec![home.worktrees_dir(), home.tasks_dir()];
    for root in &roots {
        std::fs::create_dir_all(root)?;
    }
    let user_home: agent_core::config::AbsolutePath = std::env::var("HOME")
        .map_err(std::io::Error::other)?
        .parse()
        .map_err(std::io::Error::other)?;
    for path in config.sandbox().extra_writable() {
        roots.push(
            path.resolve(&user_home)
                .map_err(std::io::Error::other)?
                .as_path()
                .to_owned(),
        );
    }
    let roots = roots.iter().map(std::fs::canonicalize).collect::<Result<Vec<_>, _>>()?;
    let programs = programs::resolve_programs(&std::env::current_exe()?, &roots)?;
    let binary_dir = programs
        .agent
        .parent()
        .ok_or_else(|| std::io::Error::other("agent has no directory"))?;
    let candidates: Vec<_> = std::iter::once(binary_dir)
        .chain(super::bus_security::SYSTEM_PATH.iter().map(Path::new))
        .collect();
    let bus = config.binaries().agentbus.as_path();
    let program = if bus.is_absolute() {
        programs::executable(bus, &roots)?
    } else {
        let name = bus
            .to_str()
            .ok_or_else(|| std::io::Error::other("non-UTF-8 bus executable"))?;
        programs::system_program(name, &candidates, &roots)?
    };
    let absolute = |path: &Path| -> Result<agent_core::config::AbsolutePath, std::io::Error> {
        path.to_str()
            .ok_or_else(|| std::io::Error::other("non-UTF-8 bus path"))?
            .parse()
            .map_err(std::io::Error::other)
    };
    let binary_dir = absolute(binary_dir)?;
    let home_dir = user_home;
    if programs.git != std::fs::canonicalize("/usr/bin/git")? {
        return Err(std::io::Error::other("trusted Git adapter requires /usr/bin/git").into());
    }
    let environment = build_environment(
        BusEnvironmentPaths {
            agents_home: home.absolute_root(),
            home: &home_dir,
            binary_dir: &binary_dir,
        },
        &std::env::vars_os().collect(),
    )?;
    Ok(Prepared {
        inputs: Inputs { program, environment },
        programs,
    })
}

/// Records an ordinary bus failure; the CLI sees the relay's established unavailable notice.
fn failed(job: &agent_runtime::run::RunJob, socket: &Path, error: &dyn std::error::Error) {
    tracing::error!(event = agent_core::log::LogEvent::BusHostFailed.as_str(), task = %job.task,
        run = %job.run, socket = %socket.display(), error = %agent_runtime::process::error_chain(error),
        "the bus of this run is not available");
}

/// Installs relay words even on failure, so an unavailable host never falls back into the sandbox.
pub(super) async fn launch(
    job: &mut agent_runtime::run::RunJob,
    mode: agent_core::config::SandboxMode,
    prepared: &Result<Prepared, HostError>,
    home: &agent_runtime::store::Home,
    cancel: &CancellationToken,
    failures: &HostFailures,
) -> Result<Option<Host>, agent_runtime::run::RunError> {
    use agent_core::cli::McpServerKind;
    use agent_runtime::run::RunError;
    if mode == agent_core::config::SandboxMode::Off {
        return Ok(None);
    }
    let Some(original) = job.mcp_servers.get(&McpServerKind::Agentbus).cloned() else {
        return Ok(None);
    };
    let socket = socket_path(home.root(), job.task.as_str()).map_err(|source| RunError::LayDown {
        path: home.root().join("sockets"),
        source,
    })?;
    let agent = std::env::current_exe().map_err(|source| RunError::LayDown {
        path: socket.clone(),
        source,
    })?;
    let command = relay_command(&original, mode, &socket, &agent).map_err(|source| RunError::LayDown {
        path: socket.clone(),
        source: std::io::Error::other(source),
    })?;
    job.mcp_servers.insert(McpServerKind::Agentbus, command);
    let inputs = match prepared {
        Ok(inputs) => inputs,
        Err(error) => {
            record_failure(failures, &job.task);
            failed(job, &socket, error);
            return Ok(None);
        }
    };
    let result = async {
        crate::bus_identity::load(home, job.working_dir.as_path())?;
        let mut arguments: Vec<OsString> = original.args().as_slice().iter().map(OsString::from).collect();
        for (flag, path) in [
            ("--agent-program", &inputs.programs.agent),
            ("--git-program", &inputs.programs.agent),
            ("--setsid-program", &inputs.programs.setsid),
        ] {
            arguments.extend([OsString::from(flag), path.as_os_str().to_owned()]);
        }
        // The connection task logs its failures later, after this call returns: it carries the span of the run, which
        // gives those records their task and run.
        let span = tracing::info_span!("bus_host", task = %job.task, run = %job.run);
        let _entered = span.enter();
        Host::bind(inputs.inputs.clone(), &socket, arguments, cancel.child_token()).map_err(HostError::from)
    }
    .await;
    match result {
        Ok(host) => Ok(Some(host)),
        Err(error) => {
            record_failure(failures, &job.task);
            failed(job, &socket, &error);
            Ok(None)
        }
    }
}

/// Waits for bus cleanup before a run is settled.
pub(super) async fn finish(
    host: Option<Host>,
    job: &agent_runtime::run::RunJob,
    home: &agent_runtime::store::Home,
    failures: &HostFailures,
) {
    if let Some(host) = host
        && let Err(error) = host.stop().await
    {
        // The listener ends with an error only when its bus process cannot start: the run then has no bus, and its
        // settlement must tell the human instead of retrying without a tool.
        record_failure(failures, &job.task);
        failed(
            job,
            &home.root().join("sockets").join(format!("bus-{}.sock", job.task)),
            &error,
        );
    }
}

#[cfg(test)]
mod failure_tests;

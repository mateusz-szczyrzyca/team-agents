//! Daemon-owned output capture for verification commands.

use super::{GateError, GateOutcome, ProcessSpec, RunControl, Service};
use std::future::Future;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::Stdio;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

/// Maximum bytes retained per stream; excessive output refuses verification.
pub(super) const CAPTURE_BYTES: usize = 16 * 1024 * 1024;

/// Maximum time to drain output after the supervised command ends, even if a descendant retained a pipe.
const DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Output received directly from the child, never reopened from a checkout-visible file.
pub(super) struct CommandOutput {
    /// The supervised command's result.
    pub(super) outcome: GateOutcome,
    /// Its bounded standard output.
    pub(super) stdout: Vec<u8>,
    /// Its bounded standard error.
    pub(super) stderr: Vec<u8>,
}

/// Connects a daemon reader to a child's output destination.
fn pipe() -> io::Result<(tokio::net::UnixStream, Stdio)> {
    let (reader, writer) = UnixStream::pair()?;
    reader.set_nonblocking(true)?;
    Ok((
        tokio::net::UnixStream::from_std(reader)?,
        Stdio::from(OwnedFd::from(writer)),
    ))
}

/// Copies an output stream to its log while retaining bounded bytes for the decision.
async fn collect(mut reader: tokio::net::UnixStream, path: &Path) -> Result<Vec<u8>, GateError> {
    let capture = async {
        let flags = (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK)
            .bits()
            .cast_signed();
        let mut log = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .custom_flags(flags)
            .open(path)
            .await?;
        if !log.metadata().await?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "output path is not a regular file",
            ));
        }
        let mut bytes = Vec::new();
        let mut buffer = [0; 8192];
        loop {
            let read = reader.read(&mut buffer).await?;
            if read == 0 {
                break;
            }
            let chunk = buffer
                .get(..read)
                .ok_or_else(|| io::Error::other("pipe read exceeds its buffer"))?;
            log.write_all(chunk).await?;
            if bytes.len().saturating_add(read) > CAPTURE_BYTES {
                return Ok(None);
            }
            bytes.extend_from_slice(chunk);
        }
        log.flush().await?;
        Ok::<_, io::Error>(Some(bytes))
    }
    .await
    .map_err(|source| GateError::Output { source })?;
    capture.ok_or(GateError::OutputLimit)
}

impl Service {
    /// Drains both pipes while the supervisor owns and reaps the complete process group.
    pub(super) async fn capture_command(
        &self,
        run: RunControl<'_>,
        spec: ProcessSpec,
    ) -> Result<CommandOutput, GateError> {
        let (stdout, out) = pipe().map_err(|source| GateError::Output { source })?;
        let (stderr, err) = pipe().map_err(|source| GateError::Output { source })?;
        let stdout_file = spec.stdout_file.clone();
        let stderr_file = spec.stderr_file.clone();
        let halt = CancellationToken::new();
        capture_halting(
            halt.clone(),
            self.run_command(run, spec, Some((out, err)), halt),
            (stdout, &stdout_file),
            (stderr, &stderr_file),
        )
        .await
    }
}

/// Collects both streams alongside their supervised command.
///
/// `halt` is the token the command was started with: when a stream is refused, it is cancelled, so the command is
/// stopped and reaped before this returns. The command is never dropped while it may still run.
async fn capture_halting(
    halt: CancellationToken,
    command: impl Future<Output = Result<GateOutcome, GateError>>,
    stdout: (tokio::net::UnixStream, &Path),
    stderr: (tokio::net::UnixStream, &Path),
) -> Result<CommandOutput, GateError> {
    let streams = async {
        tokio::try_join!(
            Box::pin(collect(stdout.0, stdout.1)),
            Box::pin(collect(stderr.0, stderr.1)),
        )
    };
    tokio::pin!(command, streams);
    let (outcome, output) = tokio::select! {
        result = &mut command => (result?, None),
        result = &mut streams => match result {
            Ok(output) => (command.await?, Some(output)),
            Err(error) => {
                halt.cancel();
                // The refusal is the error returned; the command's own result after its stop is only logged.
                if let Err(stopped) = command.await {
                    tracing::warn!(error = %stopped, "a refused gate output stopped its command with an error");
                }
                return Err(error);
            }
        },
    };
    let (stdout, stderr) = match output {
        Some(output) => output,
        None => tokio::time::timeout(DRAIN_TIMEOUT, streams)
            .await
            .map_err(|source| GateError::Output {
                source: io::Error::new(io::ErrorKind::TimedOut, source),
            })??,
    };
    Ok(CommandOutput {
        outcome,
        stdout,
        stderr,
    })
}

/// Collects both streams alongside their supervised command, which nothing halts: the drain bound is what it tests.
#[cfg(test)]
async fn capture(
    command: impl Future<Output = Result<GateOutcome, GateError>>,
    stdout: (tokio::net::UnixStream, &Path),
    stderr: (tokio::net::UnixStream, &Path),
) -> Result<CommandOutput, GateError> {
    capture_halting(CancellationToken::new(), command, stdout, stderr).await
}

#[cfg(test)]
mod tests;

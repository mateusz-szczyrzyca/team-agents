//! Daemon-owned output capture for verification commands.

use super::{GateError, GateJob, GateOutcome, ProcessSpec, Service};
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::Stdio;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Maximum bytes retained per stream; excessive output refuses verification.
pub(super) const CAPTURE_BYTES: usize = 16 * 1024 * 1024;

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
        let mut log = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .await?;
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
    pub(super) async fn capture_command(&self, job: &GateJob, spec: ProcessSpec) -> Result<CommandOutput, GateError> {
        let (stdout, out) = pipe().map_err(|source| GateError::Output { source })?;
        let (stderr, err) = pipe().map_err(|source| GateError::Output { source })?;
        let stdout_file = spec.stdout_file.clone();
        let stderr_file = spec.stderr_file.clone();
        let (outcome, stdout, stderr) = tokio::try_join!(
            self.run_command(job, spec, Some((out, err))),
            Box::pin(collect(stdout, &stdout_file)),
            Box::pin(collect(stderr, &stderr_file)),
        )?;
        Ok(CommandOutput {
            outcome,
            stdout,
            stderr,
        })
    }
}

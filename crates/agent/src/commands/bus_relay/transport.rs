//! Bounded nonblocking transfer without worker threads or uncancellable stdin reads.

use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;

use rustix::event::{PollFd, PollFlags, poll};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::io::{Errno, read, write};

use super::{RelayError, StreamOperation};

/// Maximum bytes waiting in either direction, independent of peer throughput.
const BUFFER_BYTES: usize = 8192;

/// Restores flags shared with the caller's inherited descriptor on every exit path.
#[derive(Debug)]
struct Nonblocking<'a> {
    /// Borrowed standard stream; its owner outlives this guard.
    fd: BorrowedFd<'a>,
    /// Flags to restore; absent after successful explicit restoration.
    original: Option<OFlags>,
}

impl<'a> Nonblocking<'a> {
    /// Enables nonblocking I/O while retaining the original descriptor flags.
    fn new(fd: BorrowedFd<'a>) -> Result<Self, RelayError> {
        let original = fcntl_getfl(fd).map_err(|source| failure(StreamOperation::Configure, source))?;
        fcntl_setfl(fd, original | OFlags::NONBLOCK).map_err(|source| failure(StreamOperation::Configure, source))?;
        Ok(Self {
            fd,
            original: Some(original),
        })
    }

    /// Restores flags before reporting normal completion or a transport error.
    fn restore(&mut self) -> Result<(), RelayError> {
        if let Some(original) = self.original {
            fcntl_setfl(self.fd, original).map_err(|source| failure(StreamOperation::Restore, source))?;
            self.original = None;
        }
        Ok(())
    }
}

impl Drop for Nonblocking<'_> {
    fn drop(&mut self) {
        if let Err(error) = self.restore() {
            // Drop cannot propagate a restoration failure during setup or unwinding.
            tracing::warn!(error = %agent_runtime::process::error_chain(&error), "cannot restore relay stream flags");
        }
    }
}

/// Attaches only the requested socket and inherited standard streams; no configuration files are read.
pub(super) fn run(socket: &Path) -> Result<(), RelayError> {
    let stream = UnixStream::connect(socket).map_err(|source| RelayError::Connect {
        socket: socket.to_owned(),
        source,
    })?;
    stream
        .set_nonblocking(true)
        .map_err(|source| failure(StreamOperation::Configure, source))?;
    let stdin = io::stdin();
    let stdout = io::stdout();
    relay_streams(stdin.as_fd(), stdout.as_fd(), &stream)
}

/// Borrows stream descriptors while restoring their inherited flags on completion.
fn relay_streams(input: BorrowedFd<'_>, output: BorrowedFd<'_>, stream: &UnixStream) -> Result<(), RelayError> {
    let mut input = Nonblocking::new(input)?;
    let mut output = Nonblocking::new(output)?;
    let mut result = transfer(input.fd, output.fd, stream, Pending::default());
    for guard in [&mut output, &mut input] {
        if let Err(error) = guard.restore() {
            if result.is_err() {
                // Preserve the original transport failure while still reporting failed cleanup.
                tracing::warn!(error = %agent_runtime::process::error_chain(&error), "cannot restore relay stream flags");
            } else {
                result = Err(error);
            }
        }
    }
    result
}

/// Identifies a polled stream without relying on descriptor-array indexes.
#[derive(Debug, Clone, Copy)]
enum Endpoint {
    /// The CLI's request stream.
    Input,
    /// The daemon-owned bus connection.
    Socket,
    /// The CLI's response stream.
    Output,
}

/// Bytes waiting for the next writable notification in each direction.
#[derive(Default)]
struct Pending {
    /// CLI requests waiting for the bus.
    requests: Vec<u8>,
    /// Bus responses waiting for standard output.
    responses: Vec<u8>,
}

/// Copies with bounded backpressure, preserving queued responses before observing socket EOF.
fn transfer(
    input: BorrowedFd<'_>,
    output: BorrowedFd<'_>,
    socket: &UnixStream,
    pending: Pending,
) -> Result<(), RelayError> {
    let Pending {
        mut requests,
        mut responses,
    } = pending;
    let mut open_input = Some(input);
    loop {
        if open_input.is_none() && responses.is_empty() {
            return Ok(());
        }
        let mut watched = Vec::with_capacity(3);
        if requests.is_empty()
            && let Some(input) = open_input
        {
            watched.push((Endpoint::Input, PollFd::from_borrowed_fd(input, PollFlags::IN)));
        }
        let mut socket_events = PollFlags::empty();
        if responses.is_empty() {
            socket_events |= PollFlags::IN;
        }
        if !requests.is_empty() {
            socket_events |= PollFlags::OUT;
        }
        if open_input.is_some() && !socket_events.is_empty() {
            watched.push((Endpoint::Socket, PollFd::new(socket, socket_events)));
        }
        if !responses.is_empty() {
            watched.push((Endpoint::Output, PollFd::from_borrowed_fd(output, PollFlags::OUT)));
        }
        let (endpoints, mut descriptors): (Vec<_>, Vec<_>) = watched.into_iter().unzip();
        match poll(&mut descriptors, None) {
            Ok(_) => {}
            Err(Errno::INTR) => continue,
            Err(source) => return Err(failure(StreamOperation::Wait, source)),
        }
        for (endpoint, descriptor) in endpoints.into_iter().zip(descriptors) {
            if descriptor.revents().is_empty() {
                continue;
            }
            match endpoint {
                Endpoint::Input => {
                    if receive(input, &mut requests, StreamOperation::ReadInput)? {
                        open_input = None;
                    }
                }
                Endpoint::Socket => {
                    if open_input.is_none() {
                        continue;
                    }
                    if !requests.is_empty()
                        && descriptor
                            .revents()
                            .intersects(PollFlags::OUT | PollFlags::ERR | PollFlags::HUP)
                    {
                        send(socket.as_fd(), &mut requests, StreamOperation::WriteSocket)?;
                    }
                    if responses.is_empty()
                        && descriptor
                            .revents()
                            .intersects(PollFlags::IN | PollFlags::ERR | PollFlags::HUP)
                        && receive(socket.as_fd(), &mut responses, StreamOperation::ReadSocket)?
                    {
                        return Ok(());
                    }
                }
                Endpoint::Output => send(output, &mut responses, StreamOperation::WriteOutput)?,
            }
        }
    }
}

/// Reads one bounded chunk; EOF ends the relay, readiness races and signals are retried by polling.
fn receive(fd: BorrowedFd<'_>, pending: &mut Vec<u8>, operation: StreamOperation) -> Result<bool, RelayError> {
    let mut buffer = [0; BUFFER_BYTES];
    match read(fd, &mut buffer) {
        Ok(0) => Ok(true),
        Ok(count) => {
            let bytes = buffer.get(..count).ok_or_else(|| invalid_count(operation))?;
            pending.extend_from_slice(bytes);
            Ok(false)
        }
        Err(Errno::AGAIN | Errno::INTR) => Ok(false),
        Err(source) => Err(failure(operation, source)),
    }
}

/// Writes queued bytes once and retains any unwritten tail for the next readiness notification.
fn send(fd: BorrowedFd<'_>, pending: &mut Vec<u8>, operation: StreamOperation) -> Result<(), RelayError> {
    match write(fd, pending) {
        Ok(0) => Err(failure(operation, io::Error::from(io::ErrorKind::WriteZero))),
        Ok(count) => {
            pending.get(..count).ok_or_else(|| invalid_count(operation))?;
            drop(pending.drain(..count));
            Ok(())
        }
        Err(Errno::AGAIN | Errno::INTR) => Ok(()),
        Err(source) => Err(failure(operation, source)),
    }
}

/// Preserves the underlying OS cause and identifies the failed stream operation.
fn failure(operation: StreamOperation, source: impl Into<io::Error>) -> RelayError {
    RelayError::Stream {
        operation,
        source: source.into(),
    }
}

/// Refuses a byte count outside the bounded buffer rather than indexing unchecked.
fn invalid_count(operation: StreamOperation) -> RelayError {
    failure(
        operation,
        io::Error::new(io::ErrorKind::InvalidData, "stream returned an invalid byte count"),
    )
}

#[cfg(test)]
mod tests;

//! What `print_reached` does when the acknowledgement of a proposal cannot be written.

use std::io::{self, ErrorKind, Write};

use agent_core::protocol::Reply;
use agent_core::state::ProposalId;

use super::{ControlError, print_reached};

/// The proposal `P-1` of the tests.
fn proposal() -> ProposalId {
    "P-1".parse().unwrap()
}

/// The acknowledgement the daemon gives for a proposal it retained without executing it.
fn proposed() -> Reply {
    Reply::Proposed { id: proposal() }
}

/// The acknowledgement line for a retained proposal, independent of the action verb.
fn acknowledgement() -> &'static str {
    "proposed P-1, waits for agreement\n"
}

/// A writer that refuses every line with the error of `kind`.
struct FailingWriter {
    /// The error every write fails with.
    kind: ErrorKind,
}

impl Write for FailingWriter {
    fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
        Err(io::Error::from(self.kind))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A writer that takes the lines and fails when they are flushed, keeping everything it took.
struct FailingFlushWriter {
    /// What the writer received and would have written.
    written: Vec<u8>,
    /// The error the flush fails with.
    kind: ErrorKind,
}

impl Write for FailingFlushWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.written.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Err(io::Error::from(self.kind))
    }
}

#[test]
fn a_failing_write_of_the_acknowledgement_returns_the_output_error_with_its_kind() {
    let mut out = FailingWriter {
        kind: ErrorKind::BrokenPipe,
    };

    let error = print_reached(proposed(), "Stopped", &mut out).unwrap_err();

    match error {
        ControlError::Output(source) => assert_eq!(source.kind(), ErrorKind::BrokenPipe),
        other => panic!("expected the output error, got {other:?}"),
    }
}

#[test]
fn a_failing_flush_of_the_acknowledgement_returns_the_output_error_with_its_kind() {
    let mut out = FailingFlushWriter {
        written: Vec::new(),
        kind: ErrorKind::PermissionDenied,
    };

    let error = print_reached(proposed(), "Stopped", &mut out).unwrap_err();

    match error {
        ControlError::Output(source) => assert_eq!(source.kind(), ErrorKind::PermissionDenied),
        other => panic!("expected the output error, got {other:?}"),
    }
    assert_eq!(out.written, acknowledgement().as_bytes());
}

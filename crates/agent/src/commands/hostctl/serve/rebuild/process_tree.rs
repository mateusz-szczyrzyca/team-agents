//! Stops a process and every process it started, for a step of a rebuild that outlives its bound. The tree is read from
//! `/proc`, so this works for children that put themselves in a process group or session of their own.

use std::io;
use std::num::ParseIntError;
use std::thread;
use std::time::Duration;

use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process};

/// How many rounds the tree is read in, each round stopping the children found, before it is killed whatever it holds.
/// A stopped process starts nothing, so a round that finds no new child ends the walk; the bound only stops a process
/// that keeps forking from keeping the walk going.
const MAX_ROUNDS: usize = 50;
/// How many times the killed processes are looked for before they are reported as still running.
const EXIT_CHECKS: u32 = 100;
/// The pause between two looks at the killed processes.
const EXIT_CHECK_EVERY: Duration = Duration::from_millis(20);

/// Why a process tree could not be stopped.
#[derive(Debug, thiserror::Error)]
pub(super) enum TreeError {
    /// The directory of the processes cannot be read.
    #[error("cannot read the process table in /proc")]
    Table {
        /// What the operating system said.
        #[source]
        source: io::Error,
    },
    /// The status file of a process cannot be read.
    #[error("cannot read the status of process {pid}")]
    Read {
        /// The process whose status file failed.
        pid: u32,
        /// What the operating system said.
        #[source]
        source: io::Error,
    },
    /// The status file of a process does not have the fields the kernel writes.
    #[error("the status of process {pid} has no state and parent")]
    Malformed {
        /// The process whose status file is malformed.
        pid: u32,
    },
    /// The parent field of a process is not a process number.
    #[error("the parent of process {pid} is not a process number")]
    Parent {
        /// The process whose parent field is malformed.
        pid: u32,
        /// Why the field is not a number.
        #[source]
        source: ParseIntError,
    },
    /// A process number does not fit a process id of the operating system.
    #[error("{pid} is not a process id")]
    InvalidPid {
        /// The number that is not a process id.
        pid: u32,
    },
    /// A signal could not be sent to a process.
    #[error("cannot send a signal to process {pid}")]
    Signal {
        /// The process that did not get the signal.
        pid: u32,
        /// What the operating system said.
        #[source]
        source: Errno,
    },
    /// Some processes still run after they were killed.
    #[error("processes {pids:?} still run after they were killed")]
    Alive {
        /// The processes that still run.
        pids: Vec<u32>,
    },
}

/// What `/proc` says of one process.
struct Stat {
    /// Whether the process has ended and waits to be reaped; it runs no more.
    zombie: bool,
    /// The process that started this one.
    parent: u32,
}

/// Stops `root` and every process below it and waits until none of them runs. Each process is stopped before its
/// children are looked for, so a process that could still run cannot start one that the walk misses.
///
/// # Errors
/// [`TreeError`] when `/proc` cannot be read, a signal cannot be sent, or a process is still running after the kill.
pub(super) fn kill_tree(root: u32) -> Result<(), TreeError> {
    let mut tree = vec![root];
    signal(root, Signal::STOP)?;
    for _ in 0..MAX_ROUNDS {
        let children = children_of(&tree)?;
        if children.is_empty() {
            break;
        }
        for &pid in &children {
            signal(pid, Signal::STOP)?;
        }
        tree.extend(children);
    }
    for &pid in &tree {
        signal(pid, Signal::KILL)?;
    }
    wait_until_gone(&tree)
}

/// Sends `sig` to `pid`; a process that has already ended gets nothing and is not an error.
fn signal(pid: u32, sig: Signal) -> Result<(), TreeError> {
    let Some(target) = i32::try_from(pid).ok().and_then(Pid::from_raw) else {
        return Err(TreeError::InvalidPid { pid });
    };
    match kill_process(target, sig) {
        Ok(()) => Ok(()),
        // The process ended after the walk listed it, so there is nothing left to stop.
        Err(error) if error == Errno::SRCH => Ok(()),
        Err(source) => Err(TreeError::Signal { pid, source }),
    }
}

/// The processes that are not in `tree` and whose parent is, as the table of `/proc` shows them now.
fn children_of(tree: &[u32]) -> Result<Vec<u32>, TreeError> {
    let entries = std::fs::read_dir("/proc").map_err(|source| TreeError::Table { source })?;
    let mut children = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| TreeError::Table { source })?;
        // /proc holds entries that are not processes, such as `self`; they are not part of any tree.
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if tree.contains(&pid) {
            continue;
        }
        if read_stat(pid)?.is_some_and(|stat| tree.contains(&stat.parent)) {
            children.push(pid);
        }
    }
    Ok(children)
}

/// Waits until none of `pids` runs; a zombie has ended. Gives up after [`EXIT_CHECKS`] looks.
fn wait_until_gone(pids: &[u32]) -> Result<(), TreeError> {
    let mut alive = Vec::new();
    for _ in 0..EXIT_CHECKS {
        alive = running(pids)?;
        if alive.is_empty() {
            return Ok(());
        }
        thread::sleep(EXIT_CHECK_EVERY);
    }
    Err(TreeError::Alive { pids: alive })
}

/// The processes of `pids` that still run.
fn running(pids: &[u32]) -> Result<Vec<u32>, TreeError> {
    let mut alive = Vec::new();
    for &pid in pids {
        if read_stat(pid)?.is_some_and(|stat| !stat.zombie) {
            alive.push(pid);
        }
    }
    Ok(alive)
}

/// Reads the status file of `pid`; `None` when the process has already gone.
fn read_stat(pid: u32) -> Result<Option<Stat>, TreeError> {
    let text = match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(text) => text,
        // The process ended after it was listed: it is gone, which is what the caller wants to know.
        Err(error) if has_ended(&error) => return Ok(None),
        Err(source) => return Err(TreeError::Read { pid, source }),
    };
    // The name of the program is in brackets and may hold spaces: the fields come after the last bracket.
    let Some((_, rest)) = text.rsplit_once(')') else {
        return Err(TreeError::Malformed { pid });
    };
    let mut fields = rest.split_whitespace();
    let (Some(state), Some(parent)) = (fields.next(), fields.next()) else {
        return Err(TreeError::Malformed { pid });
    };
    let parent = parent
        .parse::<u32>()
        .map_err(|source| TreeError::Parent { pid, source })?;
    Ok(Some(Stat {
        zombie: state == "Z",
        parent,
    }))
}

/// Whether a read of a status file says that the process has ended. A process that ends while its file is opened or
/// read gives `ESRCH` (the file is then not `NotFound`), and that means the same as a missing file.
fn has_ended(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound || error.raw_os_error().map(Errno::from_raw_os_error) == Some(Errno::SRCH)
}

#[cfg(test)]
mod tests;

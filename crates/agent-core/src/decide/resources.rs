//! The installation-wide lock of each `[resources.NAME]`: one holder at a time, the other callers in first-come order.
//!
//! [`Lock`] lives in the daemon's memory, so a restart starts with every lock free. It touches no device, no process
//! and no clock: the daemon passes the time of each call, and acts on what comes back (stops a holder that ran past
//! its hold, answers a refused waiter, starts the next caller of a released device).

use std::collections::{BTreeMap, VecDeque};
use std::time::Duration;

use crate::config::CheckName;
use crate::ids::TaskId;
use crate::state::Timestamp;

#[cfg(test)]
mod tests;

/// What a caller uses the device for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Use {
    /// A command line that `agent resource run` executes, as the caller wrote it.
    Command(String),
    /// A stage check of the rules file that names the resource in its `needs`.
    StageCheck(CheckName),
}

/// One caller of a resource: its task, what it uses the device for, and when it asked. For the holder, `at` is when
/// it got the lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    /// The task the caller runs for.
    pub task: TaskId,
    /// What the caller does with the device.
    pub what: Use,
    /// When the caller asked for the lock, or got it when it is the holder.
    pub at: Timestamp,
}

/// The limits of one resource, as its `[resources.NAME]` gives them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The longest a holder keeps the lock before it is stopped.
    hold: Duration,
    /// The longest a caller waits in line before it is refused.
    wait: Duration,
}

impl Limits {
    /// Limits with the given hold and wait.
    #[must_use]
    pub const fn new(hold: Duration, wait: Duration) -> Self {
        Self { hold, wait }
    }

    /// The longest a holder keeps the lock.
    #[must_use]
    pub const fn hold(&self) -> Duration {
        self.hold
    }

    /// The longest a caller waits in line.
    #[must_use]
    pub const fn wait(&self) -> Duration {
        self.wait
    }
}

/// A resource name that no rules file declares, so the lock has no line for it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("resource {name} is not declared in any rules file")]
pub struct UnknownResource {
    /// The name that was asked for.
    pub name: CheckName,
}

/// Whether a caller got the lock at once or queued behind the holder and the callers before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Acquisition {
    /// The lock was free: the caller holds it now.
    Holds,
    /// The lock is held: the caller waits, with `ahead` callers (the holder included) before it.
    Waits {
        /// How many callers are in line before this one.
        ahead: usize,
    },
    /// The task already holds the lock: nothing changes, so a caller never queues behind itself.
    AlreadyHolds,
    /// The task already waits in line: nothing changes, and its place in the line is kept.
    AlreadyWaits,
}

/// What a release did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Release {
    /// The task does not hold the lock: nothing was released.
    NotHeld,
    /// The lock is free again, or the first caller in line holds it now.
    Released {
        /// How long the released holder kept the lock, for the release log that the caller of `agent resource run` writes.
        held_for: Duration,
        /// The caller that holds the lock now, when someone was waiting.
        next: Option<Caller>,
    },
}

/// A caller past one of its limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expired {
    /// The resource the caller asked for or holds.
    pub resource: CheckName,
    /// The caller.
    pub caller: Caller,
}

/// What [`Lock::expire`] found past its limits. Holders are reported but keep the lock until their command ends and is
/// released; waiters are removed from their line.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Expiry {
    /// Holders that kept the lock past its hold: the daemon stops their command.
    pub stop: Vec<Expired>,
    /// Waiters that waited past their wait: the daemon refuses them.
    pub refused: Vec<Expired>,
}

/// The lock of one resource: its limits, its holder and the callers in line.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Line {
    /// The limits of the resource.
    limits: Limits,
    /// The caller that holds the lock, if any.
    holder: Option<Caller>,
    /// The callers waiting for the lock, first come first.
    queue: VecDeque<Caller>,
}

/// The locks of every declared resource, by name.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Lock {
    /// One line per resource name.
    lines: BTreeMap<CheckName, Line>,
}

impl Lock {
    /// Free locks for the resources in `limits`.
    #[must_use]
    pub fn new(limits: BTreeMap<CheckName, Limits>) -> Self {
        let lines = limits
            .into_iter()
            .map(|(name, limits)| {
                (
                    name,
                    Line {
                        limits,
                        holder: None,
                        queue: VecDeque::new(),
                    },
                )
            })
            .collect();
        Self { lines }
    }

    /// Gives the lock of `name` to `caller` when it is free, otherwise queues `caller` behind the callers before it.
    ///
    /// # Errors
    /// [`UnknownResource`] when no rules file declares `name`.
    pub fn acquire(&mut self, name: &CheckName, caller: Caller) -> Result<Acquisition, UnknownResource> {
        let line = self.line_mut(name)?;
        if line.holder.as_ref().is_some_and(|holder| holder.task == caller.task) {
            return Ok(Acquisition::AlreadyHolds);
        }
        if line.queue.iter().any(|waiting| waiting.task == caller.task) {
            return Ok(Acquisition::AlreadyWaits);
        }
        if line.holder.is_none() {
            line.holder = Some(caller);
            return Ok(Acquisition::Holds);
        }
        let ahead = line.queue.len() + 1;
        line.queue.push_back(caller);
        Ok(Acquisition::Waits { ahead })
    }

    /// Takes `task` off the line of `name` without giving it the lock. Returns whether it was waiting: `false` when
    /// it held the lock, or was not in line at all (a holder leaves by releasing).
    ///
    /// # Errors
    /// [`UnknownResource`] when no rules file declares `name`.
    pub fn leave(&mut self, name: &CheckName, task: &TaskId) -> Result<bool, UnknownResource> {
        let line = self.line_mut(name)?;
        let before = line.queue.len();
        line.queue.retain(|waiting| waiting.task != *task);
        Ok(line.queue.len() != before)
    }

    /// Frees the lock `task` holds on `name` at `at`, and gives it to the first caller in line.
    ///
    /// # Errors
    /// [`UnknownResource`] when no rules file declares `name`.
    pub fn release(&mut self, name: &CheckName, task: &TaskId, at: Timestamp) -> Result<Release, UnknownResource> {
        let line = self.line_mut(name)?;
        let since = match &line.holder {
            Some(holder) if holder.task == *task => holder.at,
            _ => return Ok(Release::NotHeld),
        };
        let next = line.queue.pop_front().map(|waiting| Caller { at, ..waiting });
        line.holder.clone_from(&next);
        Ok(Release::Released {
            held_for: elapsed(since, at),
            next,
        })
    }

    /// Reports the holders that kept their lock past its hold at `now`, and removes from their lines the waiters that
    /// waited past their wait.
    pub fn expire(&mut self, now: Timestamp) -> Expiry {
        let mut expiry = Expiry::default();
        for (name, line) in &mut self.lines {
            if let Some(holder) = line
                .holder
                .as_ref()
                .filter(|holder| elapsed(holder.at, now) >= line.limits.hold())
            {
                expiry.stop.push(Expired {
                    resource: name.clone(),
                    caller: holder.clone(),
                });
            }
            let (refused, kept): (Vec<Caller>, Vec<Caller>) = line
                .queue
                .drain(..)
                .partition(|waiting| elapsed(waiting.at, now) >= line.limits.wait());
            line.queue = kept.into();
            expiry.refused.extend(refused.into_iter().map(|caller| Expired {
                resource: name.clone(),
                caller,
            }));
        }
        expiry
    }

    /// The task that holds the lock of `name`, or `None` when it is free or undeclared.
    #[must_use]
    pub fn holder(&self, name: &CheckName) -> Option<&Caller> {
        self.lines.get(name).and_then(|line| line.holder.as_ref())
    }

    /// How many callers wait for the lock of `name`; `0` when it is free or undeclared.
    #[must_use]
    pub fn waiting(&self, name: &CheckName) -> usize {
        self.lines.get(name).map_or(0, |line| line.queue.len())
    }

    /// The line of `name`, for changing it.
    ///
    /// # Errors
    /// [`UnknownResource`] when no rules file declares `name`.
    fn line_mut(&mut self, name: &CheckName) -> Result<&mut Line, UnknownResource> {
        self.lines
            .get_mut(name)
            .ok_or_else(|| UnknownResource { name: name.clone() })
    }
}

/// The time from `from` to `to`; zero when `to` is before `from`, so that a clock that steps back never makes a
/// holder look older than it is.
fn elapsed(from: Timestamp, to: Timestamp) -> Duration {
    let span = to.as_utc() - from.as_utc();
    if span.is_negative() {
        Duration::ZERO
    } else {
        span.unsigned_abs()
    }
}

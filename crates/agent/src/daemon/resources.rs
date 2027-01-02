//! The device paths of `[resources.NAME]` checked when the daemon starts. A missing device is logged and its resource is
//! unusable; the daemon starts anyway.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use agent_core::config::{CheckName, Resources};
use agent_core::decide::resources::{Acquisition, Caller, Limits, Lock, Release, UnknownResource, Use};
use agent_core::ids::TaskId;
use agent_core::log::LogEvent;
use agent_core::protocol::{ResourceHolder, ResourceStatus};
use agent_core::state::Timestamp;

use super::history_query::HistoryWork;
#[cfg(test)]
mod tests;

/// The shared devices of the daemon as a status answer shows them: the lock of each resource and, for a resource with
/// a device that cannot be read at start, the path of that device. Its lock is held in memory: a restart frees it.
pub(crate) struct Board {
    /// The lock of each resource, changed by the owner and read by the status answers.
    lock: Mutex<Lock>,
    /// The resources in name order, which is the order of the status answers.
    names: Vec<CheckName>,
    /// The hold and wait of each resource, read by the commands that wait for or hold its lock.
    limits: BTreeMap<CheckName, Limits>,
    /// The device paths of each resource, which a run's derived rules make writable.
    devices: BTreeMap<CheckName, Vec<PathBuf>>,
    /// The path of the first device that cannot be read, for each unusable resource.
    missing: BTreeMap<CheckName, String>,
    /// The bounded pool of history reads shared by every connection.
    pub(super) history: HistoryWork,
    /// The end of the restart drain the owner last asked for; `None` before any restart asked, and never saved so a
    /// restart ends it. The status answers tell it while it has not passed.
    drain: Mutex<Option<Timestamp>>,
}

/// Why the board refuses a use of a resource before it touches the lock.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Refusal {
    /// The device of the resource cannot be read at start: the caller is refused with the path, and no caller queues.
    #[error("resource {name} is unusable: {path} cannot be read")]
    Unusable {
        /// The resource the caller asked for.
        name: CheckName,
        /// The first device path of the resource that cannot be read.
        path: String,
    },
    /// No rules file declares the resource.
    #[error(transparent)]
    Undeclared(#[from] UnknownResource),
}

impl Board {
    /// The board for resources with `limits`, where each name in `missing` is unusable because of the path it names.
    pub(crate) fn new(limits: BTreeMap<CheckName, Limits>, missing: BTreeMap<CheckName, String>) -> Self {
        let names = limits.keys().cloned().collect();
        Self {
            lock: Mutex::new(Lock::new(limits.clone())),
            names,
            limits,
            devices: BTreeMap::new(),
            missing,
            history: HistoryWork::shared(),
            drain: Mutex::new(None),
        }
    }

    /// Attaches each resource's declared device paths.
    pub(crate) fn with_devices(mut self, devices: BTreeMap<CheckName, Vec<PathBuf>>) -> Self {
        self.devices = devices;
        self
    }

    /// Hold and wait limits of `name`, if declared.
    pub(crate) fn limits(&self, name: &CheckName) -> Option<Limits> {
        self.limits.get(name).copied()
    }

    /// Device paths of `name`, empty if undeclared.
    pub(crate) fn devices(&self, name: &CheckName) -> Vec<PathBuf> {
        self.devices.get(name).cloned().unwrap_or_default()
    }

    /// Asks for the lock of `name` for `caller`. An unusable resource is refused with its missing path before the lock
    /// changes, so no caller queues behind a device that cannot be used.
    pub(crate) fn acquire(&self, name: &CheckName, caller: Caller) -> Result<Acquisition, Refusal> {
        if let Some(path) = self.missing.get(name) {
            return Err(Refusal::Unusable {
                name: name.clone(),
                path: path.clone(),
            });
        }
        let mut lock = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(lock.acquire(name, caller)?)
    }

    /// Removes `task` from `name`'s wait queue; returns `true` if it was waiting.
    pub(crate) fn leave(&self, name: &CheckName, task: &TaskId) -> Result<bool, Refusal> {
        let mut lock = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(lock.leave(name, task)?)
    }

    /// Releases `name` held by `task` at `at`.
    pub(crate) fn release(&self, name: &CheckName, task: &TaskId, at: Timestamp) -> Result<Release, Refusal> {
        let mut lock = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(lock.release(name, task, at)?)
    }

    /// Notes that the owner drains for a waiting restart until `until`; the owner still decides which runs are held.
    pub(crate) fn set_drain(&self, until: Timestamp) {
        *self.drain.lock().unwrap_or_else(PoisonError::into_inner) = Some(until);
    }

    /// The end of the restart drain last asked for, if any; whether it has passed is for the reader to decide.
    pub(crate) fn drain_until(&self) -> Option<Timestamp> {
        *self.drain.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The state of each resource, in name order: its holder and waiting callers, and the missing path when unusable.
    pub(crate) fn statuses(&self) -> Vec<ResourceStatus> {
        let lock = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        self.names
            .iter()
            .map(|name| ResourceStatus {
                name: name.clone(),
                holder: lock.holder(name).map(|caller| ResourceHolder {
                    task: caller.task.clone(),
                    what: what_of(&caller.what),
                    since: caller.at,
                }),
                waiting: u32::try_from(lock.waiting(name)).unwrap_or(u32::MAX),
                missing: self.missing.get(name).cloned(),
            })
            .collect()
    }
}

impl Default for Board {
    /// A board without resources: what a daemon with no `[resources.NAME]` shows.
    fn default() -> Self {
        Self::new(BTreeMap::new(), BTreeMap::new())
    }
}

/// The text of what a caller uses a device for, as a status answer shows it.
fn what_of(use_of: &Use) -> String {
    match use_of {
        Use::Command(command) => command.clone(),
        Use::StageCheck(check) => format!("stage check {}", check.as_str()),
    }
}

/// The hold and wait limits of each resource of `resources`, for the lock of the board.
pub(crate) fn limits_of(resources: &Resources) -> BTreeMap<CheckName, Limits> {
    resources
        .iter()
        .map(|(name, resource)| (name.clone(), Limits::new(resource.hold(), resource.wait())))
        .collect()
}

/// The device paths of each resource of `resources`, for the board.
pub(crate) fn devices_of(resources: &Resources) -> BTreeMap<CheckName, Vec<PathBuf>> {
    resources
        .iter()
        .map(|(n, r)| {
            (
                n.clone(),
                r.devices().iter().map(|d| d.as_path().to_path_buf()).collect(),
            )
        })
        .collect()
}

/// Checks the metadata of every device path of `resources` and returns, for each resource with a device that cannot be
/// read, the path of its first such device. Each such device is logged as [`LogEvent::ResourceDeviceMissing`] under
/// `dispatch`.
pub(crate) async fn check_devices(resources: &Resources, dispatch: &tracing::Dispatch) -> BTreeMap<CheckName, String> {
    let mut unusable = BTreeMap::new();
    for (name, resource) in resources.iter() {
        for device in resource.devices() {
            let path = device.as_path();
            if let Err(error) = tokio::fs::metadata(path).await {
                tracing::dispatcher::with_default(dispatch, || {
                    tracing::warn!(
                        event = LogEvent::ResourceDeviceMissing.as_str(),
                        resource = name.as_str(),
                        path = %path.display(),
                        "device of a resource cannot be used: {error}"
                    );
                });
                unusable
                    .entry(name.clone())
                    .or_insert_with(|| path.display().to_string());
            }
        }
    }
    unusable
}

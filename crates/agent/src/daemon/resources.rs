//! The device paths of `[resources.NAME]` checked when the daemon starts. A missing device is logged and its resource is
//! unusable; the daemon starts anyway.

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use agent_core::config::{CheckName, Resources};
use agent_core::decide::resources::{Limits, Lock, Use};
use agent_core::log::LogEvent;
use agent_core::protocol::{ResourceHolder, ResourceStatus};

#[cfg(test)]
mod tests;

/// The shared devices of the daemon as a status answer shows them: the lock of each resource and, for a resource with
/// a device that cannot be read at start, the path of that device. Its lock is held in memory: a restart frees it.
pub(crate) struct Board {
    /// The lock of each resource, changed by the owner and read by the status answers.
    lock: Mutex<Lock>,
    /// The resources in name order, which is the order of the status answers.
    names: Vec<CheckName>,
    /// The path of the first device that cannot be read, for each unusable resource.
    missing: BTreeMap<CheckName, String>,
}

impl Board {
    /// The board for resources with `limits`, where each name in `missing` is unusable because of the path it names.
    pub(crate) fn new(limits: BTreeMap<CheckName, Limits>, missing: BTreeMap<CheckName, String>) -> Self {
        let names = limits.keys().cloned().collect();
        Self {
            lock: Mutex::new(Lock::new(limits)),
            names,
            missing,
        }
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

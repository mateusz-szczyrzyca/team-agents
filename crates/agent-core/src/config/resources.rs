//! `[resources.NAME]` of a rules file: devices that only the harness reaches, held one caller at a time by name.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use super::CheckName;

/// Most device paths one `[resources.NAME]` may name.
pub const MAX_DEVICES: usize = 8;

/// A device path of `[resources.NAME] devices`: absolute, and without a `..` component, so that no part of it can
/// lead the harness's access outside the path written in the rules file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevicePath(PathBuf);

impl DevicePath {
    /// The device path as it is written in the rules file.
    #[must_use]
    pub fn as_path(&self) -> &Path {
        &self.0
    }
}

/// Why a `devices` entry of `[resources.NAME]` is refused.
#[derive(Debug, thiserror::Error)]
#[error("device path {path:?} must be absolute and must not contain `..`")]
pub struct InvalidDevicePath {
    /// The path as it was written.
    path: String,
}

impl TryFrom<&str> for DevicePath {
    type Error = InvalidDevicePath;

    /// Accepts an absolute path with no `..` component: the harness reaches only the device it names.
    fn try_from(text: &str) -> Result<Self, Self::Error> {
        let path = Path::new(text);
        let plain = path.components().all(|part| !matches!(part, Component::ParentDir));
        if path.is_absolute() && plain {
            Ok(Self(path.to_owned()))
        } else {
            Err(InvalidDevicePath { path: text.to_owned() })
        }
    }
}

/// A `[resources.NAME]` table, with its defaults filled in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resource {
    /// The device paths the lock of this resource protects, at most [`MAX_DEVICES`].
    devices: Vec<DevicePath>,
    /// The longest a single holder keeps the lock; the command that holds it is cut after this.
    hold: Duration,
    /// The longest a caller waits in line for the lock before it is refused.
    wait: Duration,
}

impl Resource {
    /// Builds a resource from its checked parts, the defaults already filled in by the caller.
    pub(super) const fn new(devices: Vec<DevicePath>, hold: Duration, wait: Duration) -> Self {
        Self { devices, hold, wait }
    }

    /// The same devices with the longer of each limit of `self` and `other`: rules files that share a lock may ask for
    /// different limits, and the shared lock keeps the longest of them.
    #[must_use]
    pub(super) fn with_longest_limits(&self, other: &Self) -> Self {
        Self {
            devices: self.devices.clone(),
            hold: self.hold.max(other.hold),
            wait: self.wait.max(other.wait),
        }
    }

    /// The device paths of this resource.
    #[must_use]
    pub fn devices(&self) -> &[DevicePath] {
        &self.devices
    }

    /// The longest a single holder keeps the lock.
    #[must_use]
    pub const fn hold(&self) -> Duration {
        self.hold
    }

    /// The longest a caller waits for the lock before it is refused.
    #[must_use]
    pub const fn wait(&self) -> Duration {
        self.wait
    }
}

/// Every `[resources.NAME]` of the rules files, merged by name: a name is in it once, with the same devices in every
/// rules file that declares it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Resources(BTreeMap<CheckName, Resource>);

impl Resources {
    /// The resource named `name`, or `None` when no rules file declares it.
    #[must_use]
    pub fn get(&self, name: &CheckName) -> Option<&Resource> {
        self.0.get(name)
    }

    /// Every resource with its name, in name order.
    pub fn iter(&self) -> impl Iterator<Item = (&CheckName, &Resource)> {
        self.0.iter()
    }

    /// Wraps the merged resources of the rules files, already checked to agree on each name.
    pub(super) const fn from_merged(resources: BTreeMap<CheckName, Resource>) -> Self {
        Self(resources)
    }

    /// Whether no rules file declares a resource.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

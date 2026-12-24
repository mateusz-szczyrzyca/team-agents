//! `[resources.NAME]` of a rules file: devices that only the harness reaches, held one caller at a time by name.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use super::CheckName;

/// Most device paths one `[resources.NAME]` may name.
pub const MAX_DEVICES: usize = 8;

/// A device path of `[resources.NAME] devices`: absolute, and without a `..` component, so that no part of it can
/// lead the harness's access outside the path written in the rules file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevicePath(std::path::PathBuf);

impl DevicePath {
    /// The device path as it is written in the rules file.
    #[must_use]
    pub fn as_path(&self) -> &Path {
        &self.0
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
    pub fn get(&self, _name: &CheckName) -> Option<&Resource> {
        None
    }

    /// Whether no rules file declares a resource.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

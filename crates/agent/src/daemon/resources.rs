//! The device paths of `[resources.NAME]` checked when the daemon starts. A missing device makes its resource unusable
//! and is logged; the daemon starts anyway, because nothing else depends on the device.

use std::collections::BTreeSet;
use std::path::Path;

use agent_core::config::{CheckName, Resources};
use agent_core::log::LogEvent;

/// Checks the metadata of every device path of `resources` and returns the names of the resources with a device that
/// cannot be read: those are unusable until the path exists.
///
/// Each unusable device is logged as [`LogEvent::ResourceDeviceMissing`] under `dispatch`.
pub(crate) async fn check_devices(resources: &Resources, dispatch: &tracing::Dispatch) -> BTreeSet<CheckName> {
    let mut unusable = BTreeSet::new();
    for (name, resource) in resources.iter() {
        for device in resource.devices() {
            let path = device.as_path();
            if let Err(error) = tokio::fs::metadata(path).await {
                log_device_missing(dispatch, name, path, &error);
                unusable.insert(name.clone());
            }
        }
    }
    unusable
}

/// Logs one unusable device of `name` at `path` under `dispatch`, with the reason of the failed `metadata` call.
fn log_device_missing(dispatch: &tracing::Dispatch, name: &CheckName, path: &Path, error: &std::io::Error) {
    tracing::dispatcher::with_default(dispatch, || {
        tracing::warn!(
            event = LogEvent::ResourceDeviceMissing.as_str(),
            resource = name.as_str(),
            path = %path.display(),
            "device of a resource cannot be used: {error}"
        );
    });
}

//! The device paths of `[resources.NAME]` checked when the daemon starts. A missing device is logged and its resource is
//! unusable; the daemon starts anyway.

use std::collections::BTreeSet;

use agent_core::config::{CheckName, Resources};
use agent_core::log::LogEvent;

/// Checks the metadata of every device path of `resources` and returns the names of the resources with a device that
/// cannot be read. Each such device is logged as [`LogEvent::ResourceDeviceMissing`] under `dispatch`.
pub(crate) async fn check_devices(resources: &Resources, dispatch: &tracing::Dispatch) -> BTreeSet<CheckName> {
    let mut unusable = BTreeSet::new();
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
                unusable.insert(name.clone());
            }
        }
    }
    unusable
}

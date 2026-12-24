//! The lines of `agent status` for the shared devices: one line per `[resources.NAME]`, with its holder, the callers
//! waiting for it, or the path that is missing.

use agent_core::local_time::Zone;
use agent_core::protocol::ResourceStatus;

/// The lines of `resources`, in the order given; empty when the daemon declares no resource, so the status is then
/// unchanged. Times are shown in `zone`.
pub(crate) fn lines(resources: &[ResourceStatus], zone: Zone) -> String {
    resources.iter().map(|resource| line(resource, zone)).collect()
}

/// The line of one device: its missing path first, since a missing device cannot be held, then its holder, or `free`.
fn line(resource: &ResourceStatus, zone: Zone) -> String {
    let name = resource.name.as_str();
    if let Some(path) = &resource.missing {
        return format!("resource {name}: unusable, {path} is missing\n");
    }
    match &resource.holder {
        Some(holder) => format!(
            "resource {name}: held by {} ({}) since {}, {} waiting\n",
            holder.task,
            holder.what,
            super::clock_of(holder.since, zone),
            resource.waiting,
        ),
        None => format!("resource {name}: free\n"),
    }
}

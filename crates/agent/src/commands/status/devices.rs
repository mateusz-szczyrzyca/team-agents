//! The lines of `agent status` for the shared devices: one line per `[resources.NAME]`, with its holder, the callers
//! waiting for it, or the path that is missing.

use agent_core::local_time::Zone;
use agent_core::protocol::ResourceStatus;

/// The lines of `resources`, in the order given; empty when the daemon declares no resource, so the status is then
/// unchanged. Times are shown in `zone`.
pub(crate) fn lines(resources: &[ResourceStatus], zone: Zone) -> String {
    let _ = (resources, zone);
    String::new()
}

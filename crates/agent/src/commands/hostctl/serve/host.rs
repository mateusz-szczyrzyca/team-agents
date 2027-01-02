//! The `host` verb: the report of the host the service gathers and answers. It reads only, it holds no
//! service-wide slot, and it runs for one requester at a time on a slot of its own.

use std::sync::Arc;
use std::time::Duration;

use agent_core::hostctl::{HostOutcome, HostReply, HostVerb, host_report};
use agent_runtime::debug::machine::{StatvfsProvider, default_statvfs};

use super::{Carried, Service};

/// The sample window of the CPU split, in seconds: one read of `stat`, a second of waiting.
const SAMPLE_SECONDS: u64 = 1;

use super::own_line;

/// Carries out a `host` request: one at a time on the host's slot of its own, never holding the
/// service-wide slot.
///
/// # Errors
/// The reply names what a section could not read; a `host` request cannot fail to be answered here.
pub(super) async fn carry_out(service: &Service) -> Carried {
    let _guard = match service.host_slot.try_take(HostVerb::Host) {
        Ok(guard) => guard,
        Err(_holder) => {
            return Carried::unlogged(HostReply {
                outcome: HostOutcome::Refused,
                text: format!(
                    "refused: a {} request is running; ask again when it is done",
                    HostVerb::Host.name()
                ),
            });
        }
    };
    let mut facts = agent_runtime::host_facts::gather(
        service.procfs.as_path(),
        service.agents_home.as_path(),
        provider(),
        Duration::from_secs(SAMPLE_SECONDS),
        &service.units,
    )
    .await;
    if let Ok(lines) = &mut facts.services {
        lines.push(own_line());
    }
    let text = host_report(&facts);
    let outcome = if facts.load.is_err()
        && facts.cpu.is_err()
        && facts.memory.is_err()
        && facts.disk.is_err()
        && facts.services.is_err()
    {
        // Nothing of the host could be read: the report names five reasons and nothing else.
        HostOutcome::Failed
    } else {
        HostOutcome::Done
    };
    Carried::unlogged(HostReply { outcome, text })
}

/// The system statvfs provider, for the filesystem that holds the agent home.
fn provider() -> Arc<dyn StatvfsProvider> {
    default_statvfs()
}

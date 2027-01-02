//! The `host` verb: the report of the host the service gathers and answers. It reads only, it holds no
//! service-wide slot, and it runs for one requester at a time on a slot of its own.

use agent_core::hostctl::{HostFacts, HostOutcome, HostReply, HostVerb, host_report};

use super::{Carried, Service, own_line};

/// Whether anything of the services section of a `host` request could be read: a section of only
/// unreadable units counts as unreadable; the caller derives that judgement from the facts. An
/// empty configuration carries nothing to read, so it counts as readable.
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ServiceFactsRead {
    /// Nothing of the services could be read.
    Unreadable,
    /// Something of the services was read: at least one unit answered, or none is configured.
    Read,
}

/// The outcome of a `host` request from its facts: `Failed` when nothing of the host could be read —
/// the load, the CPU split, the memory, the disk, the process facts and the units — else `Done`.
#[must_use]
pub(super) fn host_outcome(facts: &HostFacts, services: ServiceFactsRead) -> HostOutcome {
    if facts.load.is_err()
        && facts.cpu.is_err()
        && facts.memory.is_err()
        && facts.disk.is_err()
        && facts.top.is_err()
        && services == ServiceFactsRead::Unreadable
    {
        // Nothing of the host could be read: the report names the reasons and nothing else.
        HostOutcome::Failed
    } else {
        HostOutcome::Done
    }
}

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
        service.disk_target.as_path(),
        agent_runtime::host_facts::default_statvfs(),
        service.sample,
        &service.units,
    )
    .await;
    // A services section of only unreadable units counts as unreadable, so that a host where nothing
    // else can be read and no unit answers is `Failed`; it becomes the section's reason only when
    // every configured unit was unreadable, an empty configuration carries nothing to read. The data
    // stays `Ok`: the unit lines carry their own reasons and are still reported.
    let services = match &facts.services {
        Err(_) => ServiceFactsRead::Unreadable,
        Ok(lines) if agent_runtime::host_facts::all_unit_lines_unknown(lines) => ServiceFactsRead::Unreadable,
        Ok(_) => ServiceFactsRead::Read,
    };
    if let Ok(lines) = &mut facts.services {
        lines.push(own_line(service));
    }
    let text = host_report(&facts);
    // The process facts count too: readable top sections are readable parts of the report, so a host
    // whose only readable facts are the process rankings is still `Done`, not `Failed`.
    let outcome = host_outcome(&facts, services);
    Carried::unlogged(HostReply { outcome, text })
}

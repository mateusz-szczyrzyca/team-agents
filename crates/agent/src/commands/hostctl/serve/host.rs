//! The `host` verb: the report of the host the service gathers and answers. It reads only, it holds no
//! service-wide slot, and it runs for one requester at a time on a slot of its own.

use agent_core::hostctl::{HostInstallFacts, HostOutcome, HostReply, HostVerb, host_report_with};

use super::{Carried, Service, own_line};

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
    let services_unreadable = match &facts.services {
        Ok(lines) => agent_runtime::host_facts::all_unit_lines_unknown(lines),
        Err(_) => true,
    };
    if let Ok(lines) = &mut facts.services {
        lines.push(own_line(service));
    }
    // The three install sections read the running image, the test lock and the sizes; the sizes walk
    // is cached in the service, so it runs at most once every ten minutes.
    let install = HostInstallFacts {
        live: Ok(agent_runtime::host_facts::live_facts(&service.image, service.origin.as_deref()).await),
        test_lock: agent_runtime::host_facts::test_lock_facts(&service.test_lock).await,
        sizes: service
            .sizes
            .sizes(std::time::Instant::now(), &service.agents_home)
            .await,
    };
    let text = host_report_with(&facts, &install);
    // The `live` fact is always `Ok`: each half (the running tag and `origin/main`) carries its own
    // reason, so the section is readable when at least one half was read, not from the outer `Result`.
    // The other two install sections are `Err` exactly when they could not be read.
    let live_readable = match &install.live {
        Ok(live) => live.running.is_ok() || matches!(live.origin, Some(Ok(_))),
        Err(_) => false,
    };
    let outcome = if facts.load.is_err()
        && facts.cpu.is_err()
        && facts.memory.is_err()
        && facts.disk.is_err()
        && services_unreadable
        && !live_readable
        && install.test_lock.is_err()
        && install.sizes.is_err()
    {
        // No section of the report could be read: the report names the reasons and nothing else.
        HostOutcome::Failed
    } else {
        HostOutcome::Done
    };
    Carried::unlogged(HostReply { outcome, text })
}

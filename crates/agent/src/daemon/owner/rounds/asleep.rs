//! A team that sleeps with its work unfinished: its lead is woken and told that nobody works, and when that does not
//! help the human is told.

use std::path::{Path, PathBuf};

use tokio::io::AsyncReadExt;

use agent_core::decide::asleep::{AsleepStep, BlockedItemStep, Team, asleep_step, blocked_item_step};
use agent_core::ids::TeamId;
use agent_core::kinds::Role;
use agent_core::log::LogEvent;
use agent_core::prompt::{AutopilotPrompt, Variables};
use agent_core::state::{ItemPhase, Member, RunEnd, RunState, Timestamp};
use agent_core::status::TaskStatus;
use agent_runtime::notify::{MAX_BODY_BYTES, MAX_TITLE_BYTES};

use super::super::teams::Look;
use super::super::{Owner, OwnerError};
use super::delivered;
use super::publish::OwnGate;
use super::{Announcement, AutopilotNotice, Lead, PublishError, Pulls};
use crate::daemon::team::Why;

/// How many times in a row the lead of a team is woken because the team sleeps; after that the human is told.
pub(super) const ASLEEP_WAKES: u32 = 2;

/// Maximum saved notification size: the notifier's bounded title and body plus their separator.
const SAVED_NOTICE_BYTES: usize = MAX_TITLE_BYTES + MAX_BODY_BYTES + 1;

/// Why previously delivered standing-item notices could not be inspected.
#[derive(Debug, thiserror::Error)]
#[error("cannot inspect saved notifications at {path:?}")]
pub(super) struct SavedNoticeError {
    /// Directory or file that could not be inspected.
    path: PathBuf,
    /// Read or limit-conversion failure, preserved for diagnostics.
    source: std::io::Error,
}

/// Finds a saved notice for this item and failed run, independently of optional history recording.
async fn standing_was_announced(
    directory: &Path,
    team: &TeamId,
    standing: &Standing,
) -> Result<bool, SavedNoticeError> {
    let item = format!(
        "Team {team} waits with item {} behind failed member {}",
        standing.item, standing.member
    );
    saved_notice_where(directory, |text| {
        text.contains(&item) && (text.contains(&standing.line) || text.contains(&standing.legacy_line))
    })
    .await
}

/// Whether a saved notice of `directory` satisfies `wanted`: the notices are the `.md` files there, each read up to the
/// size a notice can have.
pub(super) async fn saved_notice_where(
    directory: &Path,
    wanted: impl Fn(&str) -> bool,
) -> Result<bool, SavedNoticeError> {
    let mut entries = match tokio::fs::read_dir(directory).await {
        Ok(entries) => entries,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(source) => {
            return Err(SavedNoticeError {
                path: directory.to_owned(),
                source,
            });
        }
    };
    let read_limit = u64::try_from(SAVED_NOTICE_BYTES).map_err(|source| SavedNoticeError {
        path: directory.to_owned(),
        source: std::io::Error::other(source),
    })?;
    while let Some(entry) = entries.next_entry().await.map_err(|source| SavedNoticeError {
        path: directory.to_owned(),
        source,
    })? {
        let path = entry.path();
        if path.extension().is_none_or(|extension| extension != "md") {
            continue;
        }
        let file = tokio::fs::File::open(&path).await.map_err(|source| SavedNoticeError {
            path: path.clone(),
            source,
        })?;
        let mut text = String::new();
        file.take(read_limit)
            .read_to_string(&mut text)
            .await
            .map_err(|source| SavedNoticeError { path, source })?;
        if wanted(&text) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// What a look at a team found, kept apart from the state so that the owner can change it.
pub(super) struct Found {
    /// The numbers of the items that are in progress or being fixed.
    unfinished: Vec<String>,
    /// The status of every task of the crew, the lead first, then that of every reviewer and investigator task of the
    /// team: a reviewer or investigator at work keeps the team awake.
    statuses: Vec<TaskStatus>,
    /// How every task of the crew ended, a line each.
    pub(super) tasks: Vec<String>,
    /// When the last run of any task of the team (crew, reviewers and investigators) ended; `None` while one runs or
    /// none has run.
    pub(super) quiet_since: Option<Timestamp>,
    /// Standing items: items in progress whose assignee is failed.
    standings: Vec<Standing>,
}

/// A standing item in progress whose assignee is failed.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Standing {
    /// The item id.
    item: String,
    /// The member agent name.
    member: String,
    /// The member task id.
    task: agent_core::ids::TaskId,
    /// The member status and last run detail line in the daemon's zone.
    line: String,
    /// The legacy UTC form of `line`, matched against saved notifications written in UTC.
    legacy_line: String,
}

/// How the task of `member` ended, in a line for the lead and the human in `zone`.
fn line_in(role: Role, member: &Member, zone: agent_core::local_time::Zone) -> String {
    let how = match member.runs().last().map(agent_core::state::Run::state) {
        Some(RunState::Ended { at, end }) => {
            let end = match end {
                RunEnd::Reported { outcome } => format!("STATUS: {outcome}"),
                RunEnd::NoStatus { .. } => "no STATUS line".to_owned(),
                RunEnd::QuotaExhausted { .. } => "the quota was used up".to_owned(),
                RunEnd::RateLimited => "the provider limited the rate".to_owned(),
                RunEnd::Hung => "it hung".to_owned(),
                RunEnd::TurnLimit => "it reached its turn limit".to_owned(),
                RunEnd::Stopped => "it was stopped".to_owned(),
            };
            format!("its last run ended at {} with: {end}", zone.stamp(*at))
        }
        Some(RunState::Running) => "a run of it is going".to_owned(),
        None => "it has not run".to_owned(),
    };
    format!(
        "- {} ({role}, task {}): {}; {how}",
        member.agent().name(),
        member.task(),
        member.status()
    )
}

impl Found {
    /// The team as [`asleep_step`] reads it: `quiet_for` is how long no task of the team (every task included in
    /// `quiet_since`) has run, `may_sleep` how long it may, and `woken` how often its lead was woken for it.
    pub(super) fn team(
        &self,
        lead_done: bool,
        quiet_for: std::time::Duration,
        may_sleep: std::time::Duration,
        woken: u32,
    ) -> Team<'_> {
        Team {
            unfinished: !self.unfinished.is_empty(),
            tasks: &self.statuses,
            lead_done,
            standing_item: !self.standings.is_empty(),
            quiet_for,
            may_sleep,
            woken,
            wake_limit: ASLEEP_WAKES,
        }
    }
}

impl Owner {
    /// What the state says of the team `team_id`, or `None` when it is gone.
    pub(super) fn look_at_sleep(&self, team_id: &TeamId) -> Option<Found> {
        let team = self.parts.state.team(team_id)?;
        let roster = team.crew().roster();
        let unfinished = team
            .items()
            .iter()
            .filter(|progress| {
                team.round_of(progress.id())
                    .is_none_or(|round| round.delivered_by().is_none())
                    && matches!(
                        progress.phase(),
                        ItemPhase::InProgress { .. } | ItemPhase::Fixing { .. }
                    )
            })
            .map(|progress| progress.id().to_string())
            .collect();
        let ended: Option<Vec<Timestamp>> = roster
            .iter()
            .map(|(_, member)| *member)
            .chain(team.reviewers().iter())
            .filter_map(|member| member.runs().last())
            .map(|run| match run.state() {
                RunState::Ended { at, .. } => Some(*at),
                RunState::Running => None,
            })
            .collect();
        let standings: Vec<Standing> = team
            .items()
            .iter()
            .filter_map(|progress| {
                if team
                    .round_of(progress.id())
                    .is_some_and(|round| round.delivered_by().is_some())
                {
                    return None;
                }
                let (ItemPhase::InProgress { assignee, .. } | ItemPhase::Fixing { assignee, .. }) = progress.phase()
                else {
                    return None;
                };
                let (role, member) = roster.iter().find(|(_, m)| m.agent().name() == assignee.as_str())?;
                if member.status() == TaskStatus::Failed {
                    let line_for = |zone| match member.runs().last() {
                        Some(run) => format!("{}; run {}", line_in(*role, member, zone), run.id()),
                        None => line_in(*role, member, zone),
                    };
                    Some(Standing {
                        item: progress.id().to_string(),
                        member: assignee.to_string(),
                        task: member.task().clone(),
                        line: line_for(self.parts.zone),
                        legacy_line: line_for(agent_core::local_time::Zone::Utc),
                    })
                } else {
                    None
                }
            })
            .collect();
        let own_gate_running = roster
            .iter()
            .any(|(_, member)| matches!(self.watch.own_gates.get(member.task()), Some(OwnGate::Running { .. })));
        let worker_running = self.watch.requests.keeps_awake(team_id);
        let awake = worker_running || own_gate_running;
        let quiet_since = if awake {
            None
        } else {
            ended.and_then(|times| times.into_iter().max()).map(|quiet| {
                self.watch
                    .requests
                    .quiet_since(team_id)
                    .map_or(quiet, |ended| ended.max(quiet))
            })
        };
        Some(Found {
            unfinished,
            statuses: roster
                .iter()
                .map(|(_, member)| member.status())
                .chain(team.reviewers().iter().map(Member::status))
                .chain(awake.then_some(TaskStatus::Running))
                .collect(),
            tasks: roster
                .iter()
                .map(|(role, member)| line_in(*role, member, self.parts.zone))
                .collect(),
            quiet_since,
            standings,
        })
    }

    /// The directory the notices of the daemon are saved in.
    pub(super) fn notice_directory(&self) -> PathBuf {
        self.parts
            .settings
            .config
            .notifications()
            .directory
            .as_ref()
            .map_or_else(
                || self.parts.store.home().notifications_dir(),
                |directory| directory.as_path().to_owned(),
            )
    }

    /// Checks standing items behind failed members, resets dedup when assignee leaves failed, and notifies human if lead is done.
    async fn check_standing_items(
        &mut self,
        pulls: &Pulls,
        team_id: &TeamId,
        lead: &Lead,
        found: &Found,
    ) -> Result<(), OwnerError> {
        if let Some(team) = self.parts.state.team(team_id) {
            for item in team.items() {
                let item_id = item.id().to_string();
                if !found.standings.iter().any(|s| s.item == item_id) {
                    self.watch.announced.remove(&Announcement::ItemBlocked {
                        team: team_id.clone(),
                        item: item_id,
                    });
                }
            }
        }

        let Some(lead_status) = found.statuses.first().copied() else {
            return Ok(());
        };
        let directory = self.notice_directory();
        let now = Timestamp::now(&self.parts.clock)?;
        for standing in &found.standings {
            // The human was told of the member's work the lead left, with its list: the item stands behind it already.
            if self
                .watch
                .delivered
                .get(&standing.task)
                .is_some_and(delivered::ToldWork::asked)
            {
                continue;
            }
            if blocked_item_step(lead.done, lead_status, TaskStatus::Failed) == BlockedItemStep::TellHuman {
                let announcement = Announcement::ItemBlocked {
                    team: team_id.clone(),
                    item: standing.item.clone(),
                };
                if self.watch.announced.insert(announcement) {
                    // The human was asked of this member's work in an earlier life of the daemon: the item stands behind it
                    // already.
                    let saved = async {
                        if delivered::member_work_notice_saved(
                            &directory,
                            team_id,
                            &standing.member,
                            &standing.task,
                            &[],
                        )
                        .await?
                        {
                            return Ok(true);
                        }
                        standing_was_announced(&directory, team_id, standing).await
                    };
                    match saved.await {
                        Ok(true) => continue,
                        Ok(false) => {}
                        Err(error) => {
                            // A failed lookup must not hide an item that needs the human's intervention.
                            tracing::warn!(
                                event = LogEvent::NotificationFailed.as_str(),
                                team = %team_id,
                                item = %standing.item,
                                error = %agent_runtime::process::error_chain(&error),
                                "saved notices cannot be inspected; reporting the standing item"
                            );
                        }
                    }
                    let values = Variables::new()
                        .with("team", team_id.as_str())
                        .and_then(|v| v.with("item", standing.item.as_str()))
                        .and_then(|v| v.with("member", standing.member.as_str()))
                        .and_then(|v| v.with("task", standing.task.as_str()))
                        .and_then(|v| v.with("line", standing.line.as_str()));
                    self.tell_human(pulls, AutopilotNotice::StandingItem, values, lead, now);
                }
            }
        }
        Ok(())
    }

    /// Wakes the lead of the team `team_id` when every task of it sleeps and an item is unfinished, or tells the human
    /// when the lead was woken for it as often as it is.
    pub(super) async fn wake_sleeping_team(
        &mut self,
        pulls: &Pulls,
        team_id: &TeamId,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        let Some(found) = self.look_at_sleep(team_id) else {
            return Ok(());
        };

        let lead = self.lead_of(team_id)?;
        if lead.done && self.parts.state.escalations().asleep_wakes(team_id) > 0 {
            // The lead handed its branch over: what follows is a new stretch of work.
            self.parts.state.escalations_mut().clear_asleep_wakes(team_id);
            self.save().await?;
        }

        self.check_standing_items(pulls, team_id, &lead, &found).await?;

        let Some(quiet_since) = found.quiet_since else {
            return Ok(());
        };
        let now = Timestamp::now(&self.parts.clock)?;
        let quiet_for = std::time::Duration::try_from(now.as_utc() - quiet_since.as_utc()).unwrap_or_default();
        let woken = self.parts.state.escalations().asleep_wakes(team_id);
        let may_sleep = self.parts.settings.config.watchdog().asleep_minutes.as_duration();
        let step = asleep_step(&found.team(lead.done, quiet_for, may_sleep, woken));
        if !matches!(step, AsleepStep::Nothing) {
            self.watch.requests.warn_sleep_failure(team_id);
        }
        let values = |woken: u32| {
            Variables::new()
                .with("team", team_id.as_str())
                .and_then(|values| values.with("items", found.unfinished.join(", ")))
                .and_then(|values| values.with("minutes", (quiet_for.as_secs() / 60).to_string()))
                .and_then(|values| values.with("tasks", found.tasks.join("\n")))
                .and_then(|values| values.with("woken", woken.to_string()))
        };
        match step {
            AsleepStep::Nothing => Ok(()),
            AsleepStep::WakeLead => {
                let woken = woken.saturating_add(1);
                let text = values(woken)
                    .and_then(|values| values.with("limit", ASLEEP_WAKES.to_string()))
                    .map_err(PublishError::from)
                    .and_then(|values| Ok(pulls.texts.render(AutopilotPrompt::TeamAsleep, &values)?));
                let text = match text {
                    Ok(text) => text,
                    Err(error) => {
                        tracing::error!(
                            event = LogEvent::NotificationFailed.as_str(),
                            team = %team_id,
                            error = %agent_runtime::process::error_chain(&error),
                            "what a lead is told about its sleeping team cannot be made"
                        );
                        return Ok(());
                    }
                };
                tracing::info!(
                    event = LogEvent::ChecksDecided.as_str(),
                    outcome = "team_asleep",
                    team = %team_id,
                    task = %lead.task,
                    woken,
                    "every task of a team sleeps with an item unfinished: its lead is woken"
                );
                self.parts.state.escalations_mut().count_asleep_wake(team_id.clone());
                self.save().await?;
                self.release(&lead.task, Why::Asleep(text.trim_end().to_owned()), look)
            }
            AsleepStep::TellHuman => {
                if lead.done {
                    return Ok(());
                }
                let announcement = Announcement::TeamAsleep {
                    team: team_id.clone(),
                    since: quiet_since,
                };
                if self.watch.announced.insert(announcement) {
                    let values = values(woken).and_then(|values| values.with("lead", lead.task.as_str()));
                    self.tell_human(pulls, AutopilotNotice::TeamAsleep, values, &lead, now);
                }
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests;

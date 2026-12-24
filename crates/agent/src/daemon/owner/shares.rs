//! The shares of a team's items: the team look gives them to free members, reminds the members and returns the shares
//! to their holders, as the decision of `agent_core::decide::share` says.
//!
//! A message of a share is a chat from the harness. When the bus does not take one, the step it belongs to is left as
//! it is and tried again at the next look; nothing is changed in the state for it.

use std::path::{Path, PathBuf};

use agent_core::decide::control::DecidedBy;
use agent_core::decide::share::answer::answered_shares;
use agent_core::decide::share::{ShareStep, share_steps};
use agent_core::ids::{AgentName, InvalidName, ItemId, TaskId, TeamId};
use agent_core::kinds::Role;
use agent_core::log::LogEvent;
use agent_core::prompt::{TeamPrompt, Variables, VariablesError};
use agent_core::protocol::{Client, Reply, Target};
use agent_core::state::{
    IdleCause, ItemPhase, ReturnReason, ShareError, ShareState, StopCause, Team, TeamMut, Timestamp,
};
use agent_core::status::TaskStatus;
use agent_core::task_list::ShareId;
use agent_runtime::agentbus::Outgoing;
use agent_runtime::process::error_chain;
use agent_runtime::team_prompts::RenderTeamTextError;
use agent_runtime::text_file::read_text_file;

use super::teams::{Look, Outbound};
use super::{Located, Owner, OwnerError};
use crate::daemon::control::Steer;
use crate::daemon::team::BusJob;

/// Why one message of a share could not be put on the bus.
#[derive(Debug, thiserror::Error)]
enum MessageError {
    /// A value of the message is not valid for its variable.
    #[error("a value of the message of a share is refused")]
    Values(#[source] VariablesError),
    /// The text of the message cannot be rendered with its values.
    #[error("the message of a share cannot be rendered")]
    Render(#[source] RenderTeamTextError),
    /// The task of the message has no recipient the bus takes, or the bus did not take the message.
    #[error("the message of a share is not sent")]
    Send(#[source] OwnerError),
}

/// What the messages about one share say: its text, the holder of its item and the holder's task.
struct Details {
    /// The text of the share, as the task list has it.
    text: String,
    /// The member that works on the item the share belongs to; `None` once the item has left progress, when nobody
    /// holds it and the messages to the holder are left out.
    holder: Option<AgentName>,
    /// The task of the holder; `None` when there is no holder, or the team has no member of that name.
    holder_task: Option<TaskId>,
}

/// Why a share returned to its holder says so: the reason in words for the holder.
fn reason_text(why: ReturnReason) -> &'static str {
    match why {
        ReturnReason::NoFreeMember => "no member was free within one share answer period",
        ReturnReason::NotAnswered => "its member did not answer within two share answer periods",
        ReturnReason::MemberGone => "its member failed or stopped",
    }
}

impl Owner {
    /// One look at the shares of `team`: carries out the steps the decision gives for it at this look.
    ///
    /// # Errors
    /// [`OwnerError`] when the state refuses a change the decision made. A bus failure is not an error: it is logged,
    /// and the step is tried again at the next look.
    pub(super) async fn look_at_shares(&mut self, team: &TeamId, look: &mut Look) -> Result<(), OwnerError> {
        // The answers a run's end recorded are in the state already: this look saves them.
        if !std::mem::take(&mut self.share_changes_unsaved).is_empty() {
            look.changed = true;
        }
        let now = Timestamp::now(&self.parts.clock)?;
        let refused = self.unavailable_agents_at(now);
        // The decision reads the team; the steps are carried out after it has been read.
        let steps = match self.parts.state.team(team) {
            Some(found) => {
                let period = self
                    .parts
                    .settings
                    .config_for(found.repo())
                    .limits()
                    .share_answer_period();
                share_steps(found, &refused, period, now)
            }
            None => return Ok(()),
        };
        for step in steps {
            self.carry_out_share(team, step, now, look).await?;
        }
        Ok(())
    }

    /// Carries out one step of the decision for a share of `team`.
    async fn carry_out_share(
        &mut self,
        team: &TeamId,
        step: ShareStep,
        now: Timestamp,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        match step {
            ShareStep::Open { item } => {
                self.change_share(team, |found| found.open_shares(item, now), look)?;
            }
            ShareStep::Give { id, to, task } => self.give(team, id, to, task, now, look).await?,
            ShareStep::Remind { id } => self.remind(team, id, look).await?,
            ShareStep::Return { id, why } => self.return_share(team, id, why, now, look).await?,
            ShareStep::Requeue { id } => {
                self.change_share(team, |found| found.requeue_share(id, now), look)?;
            }
            ShareStep::Drop { id } => {
                self.change_share(team, |found| found.drop_share(id, now), look)?;
                tracing::info!(
                    event = LogEvent::ShareDropped.as_str(),
                    team = %team,
                    share = %id,
                    "a waiting share was dropped: its item left the phases that take shares"
                );
            }
        }
        Ok(())
    }

    /// Gives the waiting share `id` to member `to` in its task `task`: the member is told to do it and where to write
    /// its answer, and the holder of the item is told who does it. An outside-round stopped member is resumed only
    /// after the share is Given, so the share permits its next run.
    async fn give(
        &mut self,
        team: &TeamId,
        id: ShareId,
        to: AgentName,
        task: TaskId,
        now: Timestamp,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        let details = self.share_details(team, id)?;
        // A waiting share of an item with no holder is left as it is: the decision drops it at the next look.
        let Some(holder) = details.holder.as_ref() else {
            return Ok(());
        };
        let (share, item) = (id.to_string(), id.item().to_string());
        let file = self.share_file(&task, id).display().to_string();
        // The messages go out before the state changes, so a failed second message leaves the share Waiting: the next
        // look repeats the member's message, as `tell_or_log` says, and may give the share to another free member.
        let told = self
            .tell_or_log(
                team,
                &task,
                id,
                TeamPrompt::ShareGiven,
                &[
                    ("share", &share),
                    ("item", &item),
                    ("text", &details.text),
                    ("holder", holder.as_str()),
                    ("file", &file),
                ],
            )
            .await;
        if !told {
            return Ok(());
        }
        if let Some(holder_task) = &details.holder_task {
            let told = self
                .tell_or_log(
                    team,
                    holder_task,
                    id,
                    TeamPrompt::ShareTaken,
                    &[("share", &share), ("member", to.as_str())],
                )
                .await;
            if !told {
                return Ok(());
            }
        }
        let (member, given_task) = (to.clone(), task.clone());
        self.change_share(team, |found| found.give_share(id, to, task, now), look)?;
        tracing::info!(
            event = LogEvent::ShareGiven.as_str(),
            team = %team,
            share = %id,
            item = %id.item(),
            member = %member,
            task = %given_task,
            "a share of an item was given to a free member, who is told to answer it in its share file"
        );
        let found = self
            .parts
            .state
            .find_task(&given_task)
            .ok_or_else(|| OwnerError::LostTask {
                task: given_task.clone(),
            })?;
        if found.member.status() == TaskStatus::Stopped
            && found.member.idle() == Some(IdleCause::Stopped(StopCause::OutsideRound))
        {
            let reply = self
                .control_request(
                    &Client::Cli,
                    Steer::Resume,
                    &Target::Task(given_task.clone()),
                    DecidedBy::Human,
                )
                .await?;
            let Ok(Reply::Applied { .. }) = &reply else {
                // A refusal leaves the share Given: the existing share rules return it when its member is gone.
                tracing::warn!(
                    event = LogEvent::ShareGiven.as_str(),
                    team = %team,
                    share = %id,
                    task = %given_task,
                    ?reply,
                    "the member given a share could not be resumed"
                );
                return Ok(());
            };
        }
        Ok(())
    }

    /// Reminds the member that holds the given share `id`, once, to answer it.
    async fn remind(&mut self, team: &TeamId, id: ShareId, look: &mut Look) -> Result<(), OwnerError> {
        // A share that is no longer given has nobody to remind: the state has moved on, so there is nothing to do.
        let Some((_, task)) = self.given_to(team, id) else {
            return Ok(());
        };
        let (share, file) = (id.to_string(), self.share_file(&task, id).display().to_string());
        let told = self
            .tell_or_log(
                team,
                &task,
                id,
                TeamPrompt::ShareRemind,
                &[("share", &share), ("file", &file)],
            )
            .await;
        if !told {
            return Ok(());
        }
        self.change_share(team, |found| found.remind_share(id), look)?;
        tracing::info!(
            event = LogEvent::ShareReminded.as_str(),
            team = %team,
            share = %id,
            task = %task,
            "a member that holds a share was reminded once to answer it"
        );
        Ok(())
    }

    /// Returns share `id` to the holder of its item, for `why`; a member that holds it is told it is no longer needed.
    async fn return_share(
        &mut self,
        team: &TeamId,
        id: ShareId,
        why: ReturnReason,
        now: Timestamp,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        let details = self.share_details(team, id)?;
        let share = id.to_string();
        // Two messages go out before the state changes: when the second fails, the share stays open and the next look
        // sends the holder's message again, as `tell_or_log` says. The holder's message is then repeated.
        if let Some(holder_task) = &details.holder_task {
            let told = self
                .tell_or_log(
                    team,
                    holder_task,
                    id,
                    TeamPrompt::ShareReturned,
                    &[("share", &share), ("text", &details.text), ("why", reason_text(why))],
                )
                .await;
            if !told {
                return Ok(());
            }
        }
        if let Some((_, task)) = self.given_to(team, id) {
            let told = self
                .tell_or_log(
                    team,
                    &task,
                    id,
                    TeamPrompt::ShareReturnedMember,
                    &[("share", &share), ("why", reason_text(why))],
                )
                .await;
            if !told {
                return Ok(());
            }
        }
        self.change_share(team, |found| found.return_share(id, why, now), look)?;
        tracing::warn!(
            event = LogEvent::ShareReturned.as_str(),
            team = %team,
            share = %id,
            why = reason_text(why),
            "a share went back to the holder of its item"
        );
        Ok(())
    }

    /// Settles the answers that the final message of the run of `task` names (`after_run`). A share given to `task` with an
    /// answer file that has text is answered: its text goes to the holder of the item, or to the coordinator when no one
    /// holds it. A file without text asks the member for it, once per share. A share given to another task is left as it
    /// is.
    ///
    /// # Errors
    /// [`OwnerError`] when the state refuses the answer or a message cannot be rendered.
    pub(super) async fn settle_share_answers(
        &mut self,
        task: &TaskId,
        located: &Located,
        message: Option<&str>,
    ) -> Result<(), OwnerError> {
        if located.role != Role::Member {
            return Ok(());
        }
        for share in answered_shares(message) {
            let Some((member, given)) = self.given_to(&located.team, share) else {
                tracing::warn!(
                    event = LogEvent::RequestRefused.as_str(),
                    team = %located.team,
                    task = %task,
                    share = %share,
                    reason = "the share is not given to any member",
                    "a share answer is refused: the share is not given to any member"
                );
                continue;
            };
            if given != *task {
                tracing::warn!(
                    event = LogEvent::RequestRefused.as_str(),
                    team = %located.team,
                    task = %task,
                    share = %share,
                    reason = "the share is given to another task",
                    "a share answer is refused: the share is given to another task"
                );
                continue;
            }
            let path = self.share_file(task, share);
            match read_answer(&path).await {
                Some(answer) => self.pass_answer(&located.team, share, &member, &path, &answer)?,
                None => self.ask_for_file(&located.team, share, &member, &path)?,
            }
        }
        Ok(())
    }

    /// Records the answer `answer` of `share` by `member` and sends it to the holder of its item, or to the coordinator when
    /// no one holds the item.
    fn pass_answer(
        &mut self,
        team: &TeamId,
        share: ShareId,
        member: &AgentName,
        path: &Path,
        answer: &str,
    ) -> Result<(), OwnerError> {
        let holder = {
            let found = self
                .parts
                .state
                .team(team)
                .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?;
            match working_member(found, share.item()) {
                Some(holder) => Some(holder),
                None => coordinator_name(found)?,
            }
        };
        let (share_text, member_text, path_text) = (share.to_string(), member.to_string(), path.display().to_string());
        let text = self.parts.team_texts.render(
            TeamPrompt::ShareAnswer,
            &Variables::new()
                .with("share", share_text)?
                .with("member", member_text)?
                .with("path", path_text)?
                .with("answer", answer)?,
        )?;
        let now = Timestamp::now(&self.parts.clock)?;
        self.parts
            .state
            .team_mut(team)
            .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?
            .answer_share(share, member.clone(), now)
            .map_err(|source| OwnerError::Share {
                team: team.clone(),
                source,
            })?;
        self.share_changes_unsaved.push(share);
        // Without a holder and without a coordinator the answer is recorded and nobody is told it: a team has a coordinator.
        if let Some(to) = holder {
            // The answer is kept in the state until the bus takes its chat, so that a restart does not lose it.
            self.parts
                .state
                .team_mut(team)
                .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?
                .owe_share_answer(share, to.clone(), text.clone())
                .map_err(|source| OwnerError::Share {
                    team: team.clone(),
                    source,
                })?;
            self.outbox.push_back(Outbound {
                team: team.clone(),
                job: BusJob::ShareAnswer { share, to, text },
            });
        }
        Ok(())
    }

    /// Asks `member` to write the answer file of `share` at `path`, once per share.
    fn ask_for_file(
        &mut self,
        team: &TeamId,
        share: ShareId,
        member: &AgentName,
        path: &Path,
    ) -> Result<(), OwnerError> {
        // The ask is kept in the team's state, per share: a share of another team is asked on its own, and a restart of the
        // daemon does not ask again.
        let first = self
            .parts
            .state
            .team_mut(team)
            .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?
            .mark_share_file_asked(share)
            .map_err(|source| OwnerError::Share {
                team: team.clone(),
                source,
            })?;
        if !first {
            return Ok(());
        }
        self.share_changes_unsaved.push(share);
        let (share_text, file_text) = (share.to_string(), path.display().to_string());
        let text = self.parts.team_texts.render(
            TeamPrompt::ShareNoFile,
            &Variables::new().with("share", share_text)?.with("file", file_text)?,
        )?;
        self.outbox.push_back(Outbound {
            team: team.clone(),
            job: BusJob::Chat {
                to: member.clone(),
                text,
            },
        });
        Ok(())
    }

    /// Applies one change of the state to the shares of `team` and records that the state changed.
    fn change_share(
        &mut self,
        team: &TeamId,
        change: impl FnOnce(&mut TeamMut<'_>) -> Result<(), ShareError>,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        let mut found = self
            .parts
            .state
            .team_mut(team)
            .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?;
        change(&mut found).map_err(|source| OwnerError::Share {
            team: team.clone(),
            source,
        })?;
        look.changed = true;
        Ok(())
    }

    /// The member and task a given share `id` of `team` is with; `None` when the share is not given.
    fn given_to(&self, team: &TeamId, id: ShareId) -> Option<(AgentName, TaskId)> {
        let found = self.parts.state.team(team)?;
        found
            .shares()
            .iter()
            .find(|record| record.id() == id)
            .and_then(|record| match record.state() {
                ShareState::Given { to, task, .. } => Some((to.clone(), task.clone())),
                ShareState::Waiting { .. }
                | ShareState::Answered { .. }
                | ShareState::Returned { .. }
                | ShareState::Dropped { .. } => None,
            })
    }

    /// The text, the holder and the holder's task of share `id` of `team`. The holder is `None` when no member works on
    /// the item of the share: its share is then returned without a message to a holder.
    ///
    /// # Errors
    /// [`OwnerError::LostTeam`] when the team is gone; [`OwnerError::Share`] when the task list has no text for the
    /// share.
    fn share_details(&self, team: &TeamId, id: ShareId) -> Result<Details, OwnerError> {
        let found = self
            .parts
            .state
            .team(team)
            .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?;
        let text = usize::from(id.number().get())
            .checked_sub(1)
            .and_then(|index| found.task_list().list().shares(id.item()).get(index))
            .cloned()
            .ok_or_else(|| OwnerError::Share {
                team: team.clone(),
                source: ShareError::Unknown { id },
            })?;
        let holder = working_member(found, id.item());
        let holder_task = holder.as_ref().and_then(|holder| {
            found
                .crew()
                .roster()
                .into_iter()
                .find(|(_, member)| member.agent().name() == holder.as_str())
                .map(|(_, member)| member.task().clone())
        });
        Ok(Details {
            text,
            holder,
            holder_task,
        })
    }

    /// The file a member writes the answer of share `id` to: `share-<item>-<n>.md` in the task directory of the member.
    fn share_file(&self, task: &TaskId, id: ShareId) -> PathBuf {
        self.parts
            .store
            .home()
            .task_dir(task)
            .join(format!("share-{}-{}.md", id.item(), id.number()))
    }

    /// Puts one message of a share on the bus for `task`; a failure is logged and reported as `false`, so that the step
    /// stays as it is and the next look tries it again. A step that fails after one of its messages was sent is repeated
    /// at the next look: the message already sent is not taken back, so its recipient may get it twice. The bus takes a
    /// repeated chat as a message of its own, and the decision is the same at both looks.
    async fn tell_or_log(
        &self,
        team: &TeamId,
        task: &TaskId,
        id: ShareId,
        prompt: TeamPrompt,
        fields: &[(&str, &str)],
    ) -> bool {
        match self.tell(task, prompt, fields).await {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::BusDown.as_str(),
                    team = %team,
                    task = %task,
                    share = %id,
                    error = %error_chain(&error),
                    "a message of a share cannot be put on the bus: the step is tried again at the next look"
                );
                false
            }
        }
    }

    /// Renders `prompt` with `fields` and sends it to `task` as a chat from the harness.
    async fn tell(&self, task: &TaskId, prompt: TeamPrompt, fields: &[(&str, &str)]) -> Result<(), MessageError> {
        let mut values = Variables::new();
        for (name, value) in fields {
            values = values.with(name, *value).map_err(MessageError::Values)?;
        }
        let text = self
            .parts
            .team_texts
            .render(prompt, &values)
            .map_err(MessageError::Render)?;
        let recipient = self.recipient_of(task).map_err(MessageError::Send)?;
        self.send_from_harness(&recipient, &Outgoing::Chat { text })
            .await
            .map_err(MessageError::Send)
    }
}

/// The longest answer file of a share, in bytes. The answer goes to the bus as one command argument, and Linux refuses an
/// argument over 128 KiB: a longer answer could never reach its holder, so it is refused here (the human's verdict on
/// question 2 of the shares task). The text of the answer is well below that limit once the chat's words are added.
pub(super) const MAX_SHARE_ANSWER_BYTES: usize = 96 * 1024;

/// The text of the answer file of a share, read as `owner/split.rs` reads a proposal, at most [`MAX_SHARE_ANSWER_BYTES`].
/// `None` when the file is missing or has no text. A file that is too long, is not UTF-8 or cannot be read is logged and
/// is also `None`: its member is asked for the file, as for a file without text.
async fn read_answer(path: &Path) -> Option<String> {
    match read_text_file(path, MAX_SHARE_ANSWER_BYTES).await {
        Ok(Some(file)) if !file.text.trim().is_empty() => Some(file.text),
        Ok(_) => None,
        Err(error) => {
            tracing::warn!(
                path = %path.display(),
                error = %error_chain(&error),
                "the answer file of a share cannot be passed on (too long, not text or unreadable): its member is asked for it"
            );
            None
        }
    }
}

/// The coordinator of `team`, when the team has one.
fn coordinator_name(team: &Team) -> Result<Option<AgentName>, InvalidName> {
    team.crew()
        .coordinator()
        .map(|coordinator| coordinator.agent().name().parse())
        .transpose()
}

/// The member that works on item `item` of `team` (in progress or being fixed), if one does.
fn working_member(team: &Team, item: ItemId) -> Option<AgentName> {
    team.items()
        .iter()
        .find(|progress| progress.id() == item)
        .and_then(|progress| match progress.phase() {
            ItemPhase::InProgress { assignee, .. } | ItemPhase::Fixing { assignee, .. } => Some(assignee.clone()),
            ItemPhase::Pending | ItemPhase::InReview { .. } | ItemPhase::Approved { .. } | ItemPhase::Done { .. } => {
                None
            }
        })
}

impl Owner {
    /// Queues, once each, the answers the states of the teams owe to the bus: a restart leaves them in the state until the
    /// bus takes their chats.
    pub(super) fn queue_owed_share_answers(&mut self) {
        let owed: Vec<(TeamId, ShareId, AgentName, String)> = self
            .parts
            .state
            .teams()
            .iter()
            .flat_map(|team| {
                let team_id = team.id().clone();
                team.owed_share_answers()
                    .iter()
                    .map(move |owed| (team_id.clone(), owed.share(), owed.to().clone(), owed.text().to_owned()))
            })
            .collect();
        for (team, share, to, text) in owed {
            let queued = self.outbox.iter().any(|outbound| {
                outbound.team == team
                    && matches!(&outbound.job, BusJob::ShareAnswer { share: pending, .. } if *pending == share)
            });
            if !queued {
                self.outbox.push_back(Outbound {
                    team,
                    job: BusJob::ShareAnswer { share, to, text },
                });
            }
        }
    }

    /// Settles the owed answer of `share` in `team` once the bus has taken its chat, and saves the state.
    ///
    /// # Errors
    /// [`OwnerError`] when the team is gone or the state cannot be saved.
    pub(super) async fn settle_owed_share_answer(&mut self, team: &TeamId, share: ShareId) -> Result<(), OwnerError> {
        let settled = self
            .parts
            .state
            .team_mut(team)
            .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?
            .settle_share_answer(share);
        if settled {
            self.save().await?;
        }
        Ok(())
    }
}

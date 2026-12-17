//! Reconstructs activity without depending on the daemon's startup time.
use super::super::removal::{absolute, branches_of, exists, internal, tasks_of};
use super::{Hold, IdleWatch, Owner, Team, Timestamp, recorded_activity};
use agent_core::ids::AgentName;
use agent_core::protocol::Failure;
use agent_runtime::git::Revision;
use std::collections::BTreeMap;
use std::str::FromStr;

impl Owner {
    /// All local task branches and worktree HEADs contribute to the durable observation.
    /// A held team is not read through git and yields `None` when it has no earlier watch.
    pub(super) async fn observe_idle(&self, team: &Team, now: Timestamp) -> Result<(Option<IdleWatch>, Hold), Failure> {
        let hold = self.idle_hold(team, now)?;
        if hold != Hold::None {
            // A held team keeps its previous heads, so a pause neither moves its activity time nor
            // reads a worktree the human may be repairing. Without an earlier watch its heads are
            // unknown; an empty record would make the first free scan count the whole history as new activity.
            let Some(previous) = team.idle_watch() else {
                return Ok((None, hold));
            };
            let recorded = if hold == Hold::Running {
                now
            } else {
                recorded_activity(team)
            };
            let heads = previous.heads.clone();
            return Ok((Some(IdleWatch::observe(Some(previous), recorded, now, heads)), hold));
        }
        let mut recorded = recorded_activity(team);
        let mut heads = BTreeMap::new();
        let tasks = tasks_of(team);
        let mut branches = branches_of(team)?;
        // The last worktree's Git reads the branch tips once for the whole team.
        let mut last_git = None;
        for member in team
            .crew()
            .roster()
            .into_iter()
            .map(|(_, member)| member)
            .chain(team.reviewers())
        {
            let path = self.parts.store.home().worktree_dir(team.repo(), member.task());
            if !exists(&path.join(".git")).await? {
                continue;
            }
            let agent = AgentName::from_str(member.agent().name()).map_err(|e| internal("invalid Git identity", &e))?;
            let git = self.housekeeping_git(member.task(), &absolute(&path)?, &agent).await?;
            let head = git
                .rev_parse(&Revision::Head)
                .await
                .map_err(|e| internal("cannot read worktree HEAD", &e))?;
            recorded = recorded.max(
                git.commit_time(&Revision::Commit(head.clone()))
                    .await
                    .map_err(|e| internal("cannot read worktree commit time", &e))?,
            );
            heads.insert(format!("worktree/{}", member.task()), head);
            for branch in git
                .local_branches()
                .await
                .map_err(|e| internal("cannot list activity branches", &e))?
            {
                if tasks.iter().any(|task| branch.as_str().contains(task.as_str())) {
                    branches.insert(branch);
                }
            }
            last_git = Some(git);
        }
        // All worktrees of a team share one repository, so the branch tips are the same from any of them.
        if let Some(git) = last_git {
            for branch in &branches {
                if let Some(head) = git
                    .branch_tip(branch)
                    .await
                    .map_err(|e| internal("cannot read branch activity", &e))?
                {
                    recorded = recorded.max(
                        git.commit_time(&Revision::Commit(head.clone()))
                            .await
                            .map_err(|e| internal("cannot read branch commit time", &e))?,
                    );
                    heads.insert(format!("branch/{branch}"), head);
                }
            }
        }
        Ok((Some(IdleWatch::observe(team.idle_watch(), recorded, now, heads)), hold))
    }
}

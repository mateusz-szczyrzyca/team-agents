//! The owner's side of the autopilot: publishing the branch of a team as a pull request, asking investigators from
//! outside the team to review it, taking their verdicts, giving the team its fix passes, asking the human when they are
//! used up, and merging (or, with `--no-merge`, telling the human).
//!
//! What is decided is in `daemon/pr`, `daemon/review` and `daemon/merge`; the state of each round is the state of the
//! items, so a daemon that restarts finds the same things to do at its first look. Without the token of a GitHub account
//! in `secrets.toml` the autopilot is off: pull requests are not opened and the items stay where they are.

mod asleep;
mod base_update;
pub(super) mod checklist;
mod checks;
pub(super) mod cleanup;
mod completion;
mod conflicts;
mod delivered;
mod delivery;
mod findings;
mod release_commit;
mod release_conflicts;
pub(crate) use delivery::DeliveryDaemonError;
mod acceptance_question;
mod after_merge_follow_up;
mod after_merge_question;
mod follow_up;
mod human;
mod merges;
mod opinions;
mod produced_check;
pub(super) use produced_check::ProducedSentBackError;
mod produced_question;
pub(super) use produced_question::ProducedStartOrigin;
pub(in crate::daemon::owner) mod prompts;
mod publish;
pub(crate) use publish::PublishQuestionError;
mod replace;
mod responses;
pub(crate) use opinions::OpinionDaemonError;
pub(crate) use responses::ResponseTextError;
mod reviewers;
mod security;
mod stage_questions;
pub(crate) use stage_questions::StageTipsError;
mod stages;
pub(in crate::daemon::owner) mod stages_agent;
mod stuck;
mod verdicts;
mod waiting;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::str::FromStr;
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use agent_core::config::{AbsolutePath, CheckName, Config, GithubLogin, InvalidValue, RepoName, Secret, StageName};
use agent_core::ids::{AgentName, BranchName, GenerateIdError, InvalidBranchName, InvalidName, TaskId, TeamId};
use agent_core::prompt::{AutopilotPrompt, TeamPrompt, Variables, VariablesError};
use agent_core::state::{CommitId, ItemPhase, PrNumber, State, Timestamp};
use agent_runtime::autopilot_prompts::{AutopilotPrompts, RenderAutopilotTextError};
use agent_runtime::checks_prompts::ChecksPrompts;
use agent_runtime::git::{Git, GitError};
use agent_runtime::github::{ApiBase, GitHub, GitHubError, GitHubSettings, InvalidApiBase, InvalidRepoSlug, RepoSlug};
use agent_runtime::notify::{InvalidNotification, Notification};
use agent_runtime::process::error_chain;
use agent_runtime::settings::Settings;
use agent_runtime::store::StoreError;
use agent_runtime::text_file::ReplaceError;

use super::{Owner, OwnerError};
use crate::daemon::notice::{NoticeContext, NoticeKind, item_of_notice, layout_notification};

use super::teams::Look;
use crate::daemon::checks::ChecksTextError;
use crate::daemon::pr::PullTextError;
use crate::daemon::questions::QuestionsProblem;
use crate::daemon::team::agent_name;
use waiting::{Step, WaitingStep};

/// Why the autopilot cannot be set up from the settings.
#[derive(Debug, thiserror::Error)]
pub(crate) enum PullsError {
    /// The address of the GitHub API in `agents.toml` cannot be used.
    #[error("the address of the GitHub API in agents.toml cannot be used")]
    ApiBase(#[source] InvalidApiBase),
}

/// What the autopilot needs besides the state: its texts and the way to GitHub.
#[derive(Debug, Clone)]
pub(crate) struct Pulls {
    /// The texts of the pull requests and the reviews.
    texts: Arc<AutopilotPrompts>,
    /// The texts of the checks before a review.
    checks: Arc<ChecksPrompts>,
    /// Where GitHub is and how a call is made.
    settings: GitHubSettings,
    /// The token of the account the harness acts as.
    token: Secret,
    /// The accounts whose words are taken as instructions.
    trusted: Vec<GithubLogin>,
}

impl Pulls {
    /// The autopilot of `settings`; `None` when `secrets.toml` has no token of a GitHub account.
    ///
    /// # Errors
    /// [`PullsError`] when the address of the API is not one that is safe for the token.
    pub(crate) fn new(
        texts: Arc<AutopilotPrompts>,
        checks: Arc<ChecksPrompts>,
        settings: &Settings,
    ) -> Result<Option<Self>, PullsError> {
        let Some(token) = settings.secrets.github_token() else {
            return Ok(None);
        };
        let github = settings.config.github();
        let base = match &github.api_base {
            Some(url) => url.as_str().parse::<ApiBase>().map_err(PullsError::ApiBase)?,
            None => ApiBase::public(),
        };
        Ok(Some(Self {
            texts,
            checks,
            settings: GitHubSettings {
                base,
                ..GitHubSettings::default()
            },
            token: token.clone(),
            trusted: github.trusted_accounts.clone(),
        }))
    }

    /// The texts of the pull requests and the reviews.
    pub(super) fn texts(&self) -> &AutopilotPrompts {
        &self.texts
    }

    /// The texts of the checks before a review.
    pub(super) fn checks(&self) -> &ChecksPrompts {
        &self.checks
    }

    /// A client of the repository `slug`, whose calls end once `stop` is cancelled.
    ///
    /// # Errors
    /// [`GitHubError::Client`] when the HTTP client cannot be built.
    pub(super) fn client(&self, slug: RepoSlug, stop: &CancellationToken) -> Result<GitHub, GitHubError> {
        Ok(GitHub::new(self.settings.clone(), slug, &self.token, &self.trusted)?.with_stop(stop.clone()))
    }
}

/// What the autopilot remembers between two looks and the state does not keep: when to try again, and what the human has
/// been told.
#[derive(Debug, Default)]
pub(super) struct PullWatch {
    /// Shared bus requests and the quiet-time floor after each team finishes its delegated work.
    requests: stuck::Requests,
    /// Rounds whose missing scheduling obligation was already logged as an error.
    unowned: HashSet<agent_core::ids::RoundId>,
    /// Bounded recovery episodes for rounds without a scheduling obligation.
    nothing: HashMap<agent_core::ids::RoundId, waiting::NothingWait>,
    /// The next publication action owned by the harness, per round.
    waits: HashMap<agent_core::ids::RoundId, agent_core::decide::wait::Obligation>,
    /// The branches whose publication failed, and the time before which they are not tried again.
    pub(super) retry_at: HashMap<(TeamId, BranchName), Timestamp>,
    /// What the human was told once and is not told again.
    announced: HashSet<Announcement>,
    /// The approved per-item pull requests whose wait for their holder was logged: it is logged once for each wait.
    holder_waits: HashSet<(TeamId, PrNumber)>,
    /// How many times each reviewer's report was sent back for lacking a verdict.
    bounces: HashMap<TaskId, u32>,
    /// The security checkers that failed in the check of each approved item at its tip: a replacement is another agent.
    /// In memory: after a restart the failed checkers are not remembered, and the next replacement may pick one again.
    security_failed: HashMap<(TeamId, agent_core::ids::ItemId), BTreeSet<AgentName>>,
    /// Last observed run, output byte count and progress time for each pending opinion.
    opinion_activity: HashMap<TaskId, (agent_core::ids::RunId, u64, Timestamp)>,
    /// When each accepted delivery round last checked its owning PR, independently of review approval.
    delivery_polled: HashMap<agent_core::ids::RoundId, Timestamp>,
    /// The one per-item PR selected per repository, frozen before all teams take a look.
    merge_queue: HashMap<RepoName, PrNumber>,
    /// The authoritative base retained across retries of one merge-conflict cycle.
    pub(super) conflict_bases: HashMap<(TeamId, PrNumber), CommitId>,
    /// When each approved pull request was last looked at, so that one that waits is not asked about at every look.
    polled: HashMap<(TeamId, PrNumber), Timestamp>,
    /// When each PR of an in-review or fixing item was last checked on GitHub for merges elsewhere.
    #[expect(
        clippy::box_collection,
        reason = "avoid large_futures on stack-allocated Owner in tests"
    )]
    merged_polled: Box<HashMap<(TeamId, PrNumber), Timestamp>>,
    /// The gates the harness runs or ran by itself for the leads that were done without one.
    own_gates: HashMap<TaskId, publish::OwnGate>,
    /// What each lead was told of the work a failed member has that its branch lacks, by the member's task.
    delivered: Box<delivered::ToldWorks>,
    /// The steps that call GitHub or git and failed: what each waits for, and until when.
    pub(super) github_waits: waiting::Waits,
    /// The final messages of the verifiers whose verdict waits for git to read the commit they verified, by task:
    /// each is taken again at a later look, as when the run ended.
    held_verdicts: HashMap<TaskId, String>,
    /// Stage jobs queued after a merge or after a pull request publication whose answers have not arrived yet.
    pub(super) stage_answers: tokio::task::JoinSet<stages::StageAnswer>,
    /// The stage jobs running now, so that the same stage is not started twice at one tip of a task.
    pub(super) stage_runs: HashSet<(TaskId, StageName, CommitId)>,
    /// The command checks each running stage job asked for, so that its answer updates only those checks.
    pub(super) stage_job_checks: HashMap<(TaskId, StageName, CommitId), Vec<CheckName>>,
    /// Running observation checks the owner tries again when their next try is due, by task, stage, commit and check.
    pub(super) stage_observations: HashMap<(TaskId, StageName, CommitId, CheckName), PendingStageObservation>,
    /// The task, tip and stage whose hold at the fix-pass limit was already logged, so it is logged once per stage and tip.
    pub(super) stage_limit_warned: HashSet<(TaskId, CommitId, StageName)>,
    /// The task and tips whose stage question was held because the stage questions file is full, so it is logged once
    /// per tip.
    pub(super) stage_file_full_warned: HashSet<(TaskId, CommitId)>,
    /// The stage questions asked of each lead task, in its file: a question waits for the human, or holds its answer.
    pub(super) stage_questions: HashMap<TaskId, Vec<agent_core::state::StageQuestion>>,
    /// The acceptance question of each lead task whose `before_task_closes` checks failed with `ask_human`.
    pub(super) acceptance_questions: HashMap<TaskId, agent_core::state::AcceptanceQuestion>,
    /// The teams whose failed acceptance question waited because the lead was still running when it was due.
    pub(super) acceptance_question_deferred: HashSet<TeamId>,
    /// The after-merge questions of each lead task, as kept in its `after-merge-questions.json`.
    pub(super) after_merge_questions: HashMap<TaskId, Vec<agent_core::state::AfterMergeQuestion>>,
    /// The post-merge produced task list questions of each lead task, as kept in its `produced-lists.json`.
    pub(super) produced_list_questions: HashMap<TaskId, Vec<agent_core::state::ProducedListQuestion>>,
    /// In-flight starts and refusal messages for approved produced task lists (boxed to keep `Owner` small).
    pub(super) produced_list_starts: Box<produced_question::ProducedListStarts>,
    /// The team, check and commit of each acceptance failure the human was told about.
    pub(super) acceptance_failures_notified: HashSet<(TeamId, agent_core::config::CheckName, CommitId)>,
    /// When each pending acceptance may read origin's base tip again after a failed read, in memory.
    pub(super) acceptance_retry: HashMap<TeamId, Timestamp>,
    /// The answers the owner awaits of the follow-up teams that failed `follow_up_task` checks asked for.
    pub(super) follow_up_answers: tokio::task::JoinSet<follow_up::FollowUpCompletion>,
    /// The source teams whose follow-up team is being started: a second failure of the same acceptance starts none.
    pub(super) follow_up_pending: HashSet<TeamId>,
    /// The after-merge follow-ups being started, by team, check and merge commit, with their pull request: a second
    /// start of the same one waits, and the answer of the start finds its pull request here.
    pub(super) after_merge_follow_ups_pending:
        HashMap<(TeamId, agent_core::config::CheckName, CommitId), follow_up::MergedStart>,
}

impl PullWatch {
    /// Clears blocked item announcements for any items in progress or fixing assigned to `task`.
    pub(super) fn reset_item_blocked_for_task(&mut self, state: &State, team_id: &TeamId, task: &TaskId) {
        let Some(team) = state.team(team_id) else {
            return;
        };
        let Some((_, member)) = team.crew().roster().into_iter().find(|(_, m)| m.task() == task) else {
            return;
        };
        let member_name = member.agent().name().to_string();
        for item in team.items() {
            if let ItemPhase::InProgress { assignee, .. } | ItemPhase::Fixing { assignee, .. } = item.phase()
                && assignee.as_str() == member_name
            {
                self.announced.remove(&Announcement::ItemBlocked {
                    team: team_id.clone(),
                    item: item.id().to_string(),
                });
            }
        }
    }
}

/// One running observation check the owner tries again when its next try is due.
#[derive(Debug, Clone)]
pub(in crate::daemon::owner) struct PendingStageObservation {
    /// The team the check belongs to.
    pub(in crate::daemon::owner) team: TeamId,
    /// The pull request whose stage started it; none for an acceptance stage.
    pub(in crate::daemon::owner) pr: Option<PrNumber>,
    /// When the next try is due.
    pub(in crate::daemon::owner) next_try: Timestamp,
}

/// Something the human is told once.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum Announcement {
    /// The pull request is approved and the team does not merge by itself.
    Approved {
        /// The team.
        team: TeamId,
        /// The pull request.
        pr: PrNumber,
    },
    /// GitHub refused to merge the pull request.
    MergeFailed {
        /// The team.
        team: TeamId,
        /// The pull request.
        pr: PrNumber,
    },
    /// The pull request was closed without being merged.
    Closed {
        /// The team.
        team: TeamId,
        /// The pull request.
        pr: PrNumber,
    },
    /// The pull request was merged.
    Merged {
        /// The team.
        team: TeamId,
        /// The pull request.
        pr: PrNumber,
    },
    /// The reviewers still ask for changes, the fix passes are used up and the lead put no question.
    Decision {
        /// The team.
        team: TeamId,
        /// The pull request.
        pr: PrNumber,
        /// When the last request for changes came.
        requested_at: Timestamp,
    },
    /// A reviewer ended its review again and again without a verdict.
    NoVerdict {
        /// The reviewer's task.
        task: TaskId,
    },
    /// A reviewer its provider refused waits, and no investigator of another provider is free to take its review.
    ReviewerWaits {
        /// The reviewer's task.
        task: TaskId,
    },
    /// The checks before a review need a question put to the human, and the lead did not put it.
    NotAsked {
        /// The team.
        team: TeamId,
        /// The lead's task.
        task: TaskId,
    },
    /// A branch could not be published.
    PublishFailed {
        /// The team.
        team: TeamId,
        /// The branch.
        branch: BranchName,
    },
    /// A team sleeps with work unfinished after its lead was woken for it as often as it is.
    TeamAsleep {
        /// The team.
        team: TeamId,
        /// When its last run ended: a team that worked since and sleeps again is told again.
        since: Timestamp,
    },
    /// A member sleeps with its item unfinished while its team does not, after it and its lead were told so.
    MemberStuck {
        /// The member's task.
        task: TaskId,
        /// The unfinished item for which the human was told.
        item: String,
    },
    /// A team's item is blocked behind a failed member while its lead is done.
    ItemBlocked {
        /// The team.
        team: TeamId,
        /// The item.
        item: String,
    },
    /// A produced task list failed again at a tip that was already sent back once: the human is told directly.
    ProducedListHeld {
        /// The team.
        team: TeamId,
        /// The lead's task.
        task: TaskId,
        /// The unchanged commit tip.
        tip: CommitId,
    },
    /// The gate still does not pass at this tip after the lead was sent back as often as it is.
    GateNotPassed {
        /// The team.
        team: TeamId,
        /// The branch.
        branch: BranchName,
        /// The tip the gate does not pass at.
        tip: agent_core::state::CommitId,
    },
    /// GitHub refuses a step of the team's round that will not pass until something is fixed.
    GithubRefused {
        /// The team.
        team: TeamId,
        /// The round, or the team's rounds as a whole, the step belongs to.
        place: Step,
        /// The step.
        operation: WaitingStep,
    },
}

/// Failure to prepare an investigator's detached workspace.
#[derive(Debug, thiserror::Error)]
#[error("cannot prepare investigator workspace")]
pub(crate) struct InvestigationWorkspaceError(#[source] PublishError);

impl From<PublishError> for InvestigationWorkspaceError {
    fn from(source: PublishError) -> Self {
        Self(source)
    }
}

/// Why a branch could not be published: what the human is told, and what is logged.
#[derive(Debug, thiserror::Error)]
pub(in crate::daemon::owner) enum PublishError {
    /// The harness could not prepare or write its release.
    #[error("cannot prepare the release")]
    Release(#[from] release_commit::ReleaseError),
    /// A findings text cannot be rendered.
    #[error("cannot render findings")]
    Findings(#[from] findings::TextError),
    /// A path of the home is not a path git can be run in.
    #[error("the worktree {path:?} cannot be used")]
    Path {
        /// The path.
        path: std::path::PathBuf,
        /// What is wrong with it, if the text was refused.
        source: Option<InvalidValue>,
    },
    /// The bus cannot list the requests for workers of a task, or read one that came back, whose steps the description lists.
    #[error("cannot list the requests for workers of {task}")]
    Bus {
        /// The task.
        task: TaskId,
        /// Why the bus did not answer.
        source: agent_runtime::agentbus::AgentBusError,
    },
    /// The lead contribution cannot be read.
    #[error("cannot read lead description {path:?}")]
    Description {
        /// The contribution file.
        path: std::path::PathBuf,
        /// The read failure.
        source: agent_runtime::text_file::TextFileError,
    },
    /// The durable produced-list send-back record could not be read or written.
    #[error(transparent)]
    ProducedSentBack(#[from] produced_check::ProducedSentBackError),
    /// The configured threat document could not be read.
    #[error("cannot read security document {path:?}")]
    SecurityDocument {
        /// The configured document.
        path: std::path::PathBuf,
        /// Why the bounded read failed.
        source: agent_runtime::text_file::TextFileError,
    },
    /// Git refused.
    #[error("git failed")]
    Git(#[from] GitError),
    /// The tests of a commit cannot be listed for the precheck of a round.
    #[error("cannot list the tests of commit {commit}")]
    Census {
        /// The commit that was to be listed.
        commit: CommitId,
        /// Why the gate service did not list it; boxed, so that this variant does not grow the error type of every publish step.
        source: Box<crate::daemon::gate::GateError>,
    },
    /// A finding about a commit cannot be described to the human.
    #[error("cannot describe a commit of the round")]
    Commit(#[from] agent_core::decide::checks::commits::NoteError),
    /// The origin of the repository is not a repository on GitHub.
    #[error("the origin of the repository is not a repository on GitHub")]
    Origin(#[from] InvalidRepoSlug),
    /// GitHub refused or did not answer.
    #[error("GitHub failed")]
    GitHub(#[from] GitHubError),
    /// A file of the home cannot be read.
    #[error("cannot read what the gate recorded")]
    Store(#[from] StoreError),
    /// A stray questions file cannot be moved aside before writing the checks question.
    #[error("cannot set aside an existing questions file")]
    SetAside(#[from] super::question_files::SetAsideError),
    /// The text of the pull request cannot be made.
    #[error("cannot write the pull request")]
    Text(#[from] PullTextError),
    /// A text of the harness cannot be rendered.
    #[error("cannot render a text")]
    Render(#[from] RenderAutopilotTextError),
    /// A variable name of the program is not valid.
    #[error("a variable of a text is not valid")]
    Variable(#[from] VariablesError),
    /// A text of the team (the checklist's request or report) cannot be rendered.
    #[error("cannot render a team text")]
    TeamText(#[from] agent_runtime::team_prompts::RenderTeamTextError),
    /// The pull request carries another commit than the gated one.
    #[error("the pull request does not carry the commit the gate passed on")]
    Round(#[from] agent_core::decide::round::RoundError),
    /// The repository of the team is not in the configuration.
    #[error("the repository {repo} of the team is not in the configuration")]
    RepoGone {
        /// The repository.
        repo: RepoName,
    },
    /// An ID cannot be made.
    #[error("cannot make an ID")]
    Id(#[from] GenerateIdError),
    /// A name is not valid.
    #[error("a name is not valid")]
    Name(#[from] InvalidName),
    /// A branch name is not valid.
    #[error("a branch name is not valid")]
    Branch(#[from] InvalidBranchName),
    /// Publication to the branch was refused (e.g. diverged remote).
    #[error("publication to {branch} was refused: remote has diverged")]
    Refused {
        /// The branch.
        branch: BranchName,
    },
    /// Publication to the branch was refused because the lead rewrote a pushed commit.
    #[error("publication to {branch} was refused: a pushed commit was rewritten")]
    RewrittenBranchRefused {
        /// The branch.
        branch: BranchName,
    },
    /// The notification cannot be made.
    #[error("the notification is not valid")]
    Notification(#[from] InvalidNotification),
    /// A notice whose text belongs to the team catalog was asked for from the autopilot catalog.
    #[error("the notice {0:?} has no autopilot text")]
    NoticeCatalog(AutopilotNotice),
    /// A text of the checks before a review cannot be made.
    #[error("cannot make a text of the checks before a review")]
    Checks(#[from] ChecksTextError),
    /// The questions of the checks cannot be read back.
    #[error("cannot read the questions of the checks")]
    Questions(#[from] QuestionsProblem),
    /// The questions of the checks cannot be written.
    #[error("cannot write the questions of the checks")]
    Write(#[from] ReplaceError),
    /// The lead cannot ask any more questions.
    #[error("the lead cannot ask more questions: the numbers are used up")]
    QuestionNumbers,
    /// A reviewer cannot be added to the team.
    #[error("a reviewer cannot be added to the team")]
    Reviewer(#[from] agent_core::state::AddReviewerError),
    /// The reviews cannot be asked of an item.
    #[error("the reviews cannot be asked of an item")]
    Asking(#[from] agent_core::state::AskReviewsError),
    /// A review cannot be given to another reviewer.
    #[error("a review cannot be given to another reviewer")]
    Replacing(#[from] agent_core::state::ReplaceReviewError),
    /// The team or an item of it is not in the state any more.
    #[error("the team or an item of it is not in the state")]
    Lost,
    /// An internal owner error.
    #[error(transparent)]
    Owner(#[from] Box<super::OwnerError>),
}

impl PublishError {
    /// Whether a census attempt ended because the daemon or its gate service stopped.
    fn is_census_shutdown(&self) -> bool {
        matches!(self, Self::Census { source, .. }
            if matches!(source.as_ref(), crate::daemon::gate::GateError::Cancelled | crate::daemon::gate::GateError::CensusStopped))
    }
}

impl From<super::OwnerError> for PublishError {
    fn from(error: super::OwnerError) -> Self {
        PublishError::Owner(Box::new(error))
    }
}

/// Builds a [`Lead`] view from a crew `member` on `repo`.
fn lead_from(repo: &RepoName, member: &agent_core::state::Member) -> Result<Lead, OwnerError> {
    Ok(Lead {
        repo: repo.clone(),
        task: member.task().clone(),
        agent: agent_name(member.agent())?,
        done: matches!(
            member.runs().last().map(agent_core::state::Run::state),
            Some(agent_core::state::RunState::Ended {
                end: agent_core::state::RunEnd::Reported {
                    outcome: agent_core::status::RunOutcome::Done
                },
                ..
            })
        ),
    })
}

/// The facts about the lead of a team that a look at its pull requests needs.
pub(in crate::daemon::owner) struct Lead {
    /// The team's repository.
    pub(in crate::daemon::owner) repo: RepoName,
    /// The lead's task.
    pub(in crate::daemon::owner) task: TaskId,
    /// The lead's agent.
    pub(in crate::daemon::owner) agent: AgentName,
    /// Whether the lead's last run ended with `STATUS: DONE`: it says its work is finished, not that it waits for its team.
    pub(in crate::daemon::owner) done: bool,
}

/// The autopilot notifications sent to the human.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum AutopilotNotice {
    /// Human decision needed.
    Decision,
    /// Reviewer completed without a verdict.
    NoVerdict,
    /// A reviewer its provider refused again after its retries is replaced by an investigator of another provider.
    ReviewerChanged,
    /// A reviewer its provider refused waits for the provider: no investigator of another provider is free.
    ReviewerWaits,
    /// An unanswered second opinion holds the round.
    Opinion,
    /// The lead repeatedly supplied an invalid fix response.
    ResponseRefused,
    /// A reviewer supplied a verdict but its report was refused.
    ReportRefused,
    /// A security checker blocked the pull request or its report needs the human.
    Security,
    /// Branch publish failed.
    PublishFailed,
    /// Automatic handover corrections are exhausted.
    HandoverHeld,
    /// Team asleep.
    TeamAsleep,
    /// An idle round still has no obligation after three recovery wakes.
    WaitNothing,
    /// A member sleeps with its item unfinished while its team does not.
    MemberStuck,
    /// A failed member has work the lead's branch lacks, and the lead ended without it.
    MemberWorkLeft,
    /// Standing item behind a failed member while lead is done.
    StandingItem,
    /// Pull request closed without merge.
    Closed,
    /// Pull request approved.
    Approved,
    /// Pull request merge failed.
    MergeFailed,
    /// GitHub refuses a step of a round that will not pass until the human fixes something.
    GithubRefused,
    /// Pull request merged.
    Merged,
    /// A stage check after the merge failed or timed out.
    StageFailed,
    /// A `before_task_closes` check of a finished team failed or timed out; rendered from the team catalog.
    AcceptanceFailed,
    /// A failed `before_task_closes` check started a follow-up team; rendered from the team catalog.
    FollowUpStarted,
    /// A `before_task_starts` check with `wait = true` failed: the team is held until it passes; rendered from the
    /// team catalog.
    StartWaits,
    /// A failed `after_pr_merged` check started a follow-up team for a merged pull request; rendered from the team
    /// catalog.
    AfterMergeFollowUpStarted,
    /// A failed `after_pr_merged` check could not start its follow-up team while its question is still open; rendered
    /// from the team catalog.
    AfterMergeFollowUpRefused,
    /// A failed `after_pr_merged` check could not start its follow-up team and its question was already answered;
    /// rendered from the team catalog.
    AfterMergeFollowUpRefusedSettled,
}

/// The catalog that holds the text of a notice. Typed, so that a notice never takes a text from the wrong catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NoticeTemplate {
    /// A text of the autopilot catalog, rendered by `AutopilotPrompts`.
    Autopilot(AutopilotPrompt),
    /// A text of the team catalog, rendered by `TeamPrompts`.
    Team(TeamPrompt),
}

impl NoticeTemplate {
    /// The autopilot prompt of this template, or `None` when the text is in the team catalog.
    #[must_use]
    pub(super) const fn autopilot(self) -> Option<AutopilotPrompt> {
        match self {
            Self::Autopilot(prompt) => Some(prompt),
            Self::Team(_) => None,
        }
    }
}

impl AutopilotNotice {
    /// The template of this notice's text, in the catalog that holds it.
    #[must_use]
    pub(super) const fn template(self) -> NoticeTemplate {
        match self {
            Self::Decision => NoticeTemplate::Autopilot(AutopilotPrompt::NoticeDecision),
            Self::NoVerdict => NoticeTemplate::Autopilot(AutopilotPrompt::NoticeNoVerdict),
            Self::ReviewerChanged => NoticeTemplate::Autopilot(AutopilotPrompt::NoticeReviewerChanged),
            Self::ReviewerWaits => NoticeTemplate::Autopilot(AutopilotPrompt::NoticeReviewerWaits),
            Self::Opinion => NoticeTemplate::Autopilot(AutopilotPrompt::NoticeOpinion),
            Self::ResponseRefused => NoticeTemplate::Autopilot(AutopilotPrompt::NoticeResponseRefused),
            Self::ReportRefused => NoticeTemplate::Autopilot(AutopilotPrompt::NoticeReportRefused),
            Self::Security => NoticeTemplate::Autopilot(AutopilotPrompt::NoticeSecurity),
            Self::PublishFailed => NoticeTemplate::Autopilot(AutopilotPrompt::NoticePublishFailed),
            Self::HandoverHeld => NoticeTemplate::Autopilot(AutopilotPrompt::NoticeHandoverHeld),
            Self::TeamAsleep => NoticeTemplate::Autopilot(AutopilotPrompt::NoticeTeamAsleep),
            Self::WaitNothing => NoticeTemplate::Autopilot(AutopilotPrompt::NoticeWaitNothing),
            Self::MemberStuck => NoticeTemplate::Autopilot(AutopilotPrompt::NoticeMemberStuck),
            Self::MemberWorkLeft => NoticeTemplate::Autopilot(AutopilotPrompt::NoticeMemberWorkLeft),
            Self::StandingItem => NoticeTemplate::Autopilot(AutopilotPrompt::NoticeStandingItem),
            Self::Closed => NoticeTemplate::Autopilot(AutopilotPrompt::NoticeClosed),
            Self::Approved => NoticeTemplate::Autopilot(AutopilotPrompt::NoticeApproved),
            Self::MergeFailed => NoticeTemplate::Autopilot(AutopilotPrompt::NoticeMergeFailed),
            Self::GithubRefused => NoticeTemplate::Autopilot(AutopilotPrompt::NoticeGithubRefused),
            Self::Merged => NoticeTemplate::Autopilot(AutopilotPrompt::NoticeMerged),
            Self::StageFailed => NoticeTemplate::Autopilot(AutopilotPrompt::NoticeStageFailed),
            Self::AcceptanceFailed => NoticeTemplate::Team(TeamPrompt::NoticeAcceptanceFailed),
            Self::FollowUpStarted => NoticeTemplate::Team(TeamPrompt::NoticeFollowUpStarted),
            Self::StartWaits => NoticeTemplate::Team(TeamPrompt::NoticeStartWaits),
            Self::AfterMergeFollowUpStarted => NoticeTemplate::Team(TeamPrompt::NoticeAfterMergeFollowUpStarted),
            Self::AfterMergeFollowUpRefused => NoticeTemplate::Team(TeamPrompt::NoticeAfterMergeFollowUpRefused),
            Self::AfterMergeFollowUpRefusedSettled => {
                NoticeTemplate::Team(TeamPrompt::NoticeAfterMergeFollowUpRefusedSettled)
            }
        }
    }

    /// The notification kind for this notice.
    #[must_use]
    pub(super) const fn kind(self) -> NoticeKind {
        match self {
            Self::Decision | Self::ResponseRefused | Self::ReportRefused | Self::Security => NoticeKind::Decision,
            Self::NoVerdict => NoticeKind::NoVerdict,
            Self::ReviewerChanged | Self::ReviewerWaits => NoticeKind::Paused,
            Self::Opinion => NoticeKind::Opinion,
            Self::PublishFailed | Self::HandoverHeld | Self::GithubRefused => NoticeKind::PublishFailed,
            Self::TeamAsleep | Self::WaitNothing | Self::MemberStuck | Self::StandingItem | Self::MemberWorkLeft => {
                NoticeKind::TeamAsleep
            }
            Self::Closed => NoticeKind::Closed,
            Self::Approved => NoticeKind::Approved,
            Self::MergeFailed => NoticeKind::MergeFailed,
            Self::Merged => NoticeKind::Merged,
            Self::StageFailed
            | Self::AcceptanceFailed
            | Self::FollowUpStarted
            | Self::StartWaits
            | Self::AfterMergeFollowUpStarted
            | Self::AfterMergeFollowUpRefused
            | Self::AfterMergeFollowUpRefusedSettled => NoticeKind::Failed,
        }
    }

    /// Renders this notice with `values` into a notification for `context`.
    ///
    /// # Errors
    /// [`PublishError`] when variable rendering fails or layout fails.
    fn render(
        self,
        texts: &AutopilotPrompts,
        values: &Variables,
        context: &NoticeContext<'_>,
    ) -> Result<Notification, PublishError> {
        let Some(prompt) = self.template().autopilot() else {
            return Err(PublishError::NoticeCatalog(self));
        };
        let rendered = texts.render(prompt, values)?;
        Ok(layout_notification(self.kind(), context, &rendered)?)
    }
}

impl Owner {
    /// One look at the pull requests of `team`.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved or is found inconsistent.
    pub(super) async fn pull_requests(&mut self, team: &TeamId, look: &mut Look) -> Result<(), OwnerError> {
        let Some(pulls) = self.pulls.clone() else {
            return Ok(());
        };
        let now = Timestamp::now(&self.parts.clock)?;
        let refresh = Step::Team { team: team.clone() };
        if self
            .watch
            .github_waits
            .due(&refresh, WaitingStep::RefreshDescriptions, now)
        {
            match self.refresh_descriptions(&pulls, team).await {
                Err(error) => {
                    self.github_step_failed(&refresh, team, WaitingStep::RefreshDescriptions, None, &error)?;
                }
                Ok(()) => self.github_step_done(&refresh, team, WaitingStep::RefreshDescriptions),
            }
        }
        self.take_held_verdicts(team).await?;
        self.advance_merge_conflicts(&pulls, team, look, now).await?;
        if let Err(error) = self.ask_security_checks(team, look).await {
            tracing::warn!(
                event = agent_core::log::LogEvent::GitCallFailed.as_str(),
                team = %team,
                error = %agent_runtime::process::error_chain(&error),
                "the security check cannot be prepared; it will be tried again"
            );
        }
        self.merge_approved(&pulls, team, look).await?;
        Box::pin(self.complete_merged_elsewhere(&pulls, team, look)).await?;
        self.poll_deliveries(&pulls, team, look).await?;
        self.read_fix_responses(&pulls, team, look).await?;
        self.replace_silent_opinions(&pulls, team, Timestamp::now(&self.parts.clock)?)
            .await?;
        self.ask_opinions(&pulls, team, look).await?;
        match self.serve_investigations(team).await {
            Ok(()) => {}
            Err(OwnerError::Bus { source }) => {
                // A bus outage must not stop unrelated team scheduling; the next look retries the queue.
                tracing::warn!(event = agent_core::log::LogEvent::BusDown.as_str(), %team,
                    error = %error_chain(&source), "cannot serve investigations; the next look will retry");
            }
            Err(error) => return Err(error),
        }
        self.continue_opinions(&pulls, team, look)?;
        // While the merge of an approved pull request waits to read the lead's commit, its item stays as it is: a
        // publication would take the unread commit for a new fix and ask for another review.
        if !self.watch.github_waits.holds(team, WaitingStep::ReadMergeHead) {
            self.settle_failed_members(&pulls, team, look).await?;
            self.publish_branches(&pulls, team, look).await?;
        }
        self.ask_for_reviews(team, look).await?;
        self.replace_reviewers(&pulls, team, look).await?;
        self.deliver_reviews(team, look)?;
        self.deliver_fix_passes(team, look)?;
        self.ask_the_human(&pulls, team, look)?;
        self.wake_sleeping_team(&pulls, team, look).await?;
        self.watch_stuck_members(&pulls, team).await?;
        Ok(())
    }

    /// The effective configuration of the repository of `team`: its rules file laid over `agents.toml`, or the global
    /// configuration when the team is not in the state or its repository has no rules file.
    pub(in crate::daemon::owner) fn config_for_team(&self, team: &TeamId) -> &Config {
        self.parts
            .state
            .team(team)
            .map_or(&self.parts.settings.config, |found| {
                self.parts.settings.config_for(found.repo())
            })
    }

    /// The lead of `team`: the coordinator, or the solo agent.
    pub(in crate::daemon::owner) fn lead_of(&self, team: &TeamId) -> Result<Lead, OwnerError> {
        let found = self
            .parts
            .state
            .team(team)
            .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?;
        let roster = found.crew().roster();
        let (_, lead) = roster
            .first()
            .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?;
        lead_from(found.repo(), lead)
    }

    /// The publisher [`Lead`] view for `task` of `team`: any member of the team's crew.
    ///
    /// # Errors
    /// [`OwnerError::LostTeam`] when `team` is not in the state, [`OwnerError::LostTask`] when `task` is not in the
    /// team's crew, or [`OwnerError::Name`] when the member's agent name is invalid.
    pub(in crate::daemon::owner) fn publisher_of(&self, team: &TeamId, task: &TaskId) -> Result<Lead, OwnerError> {
        let found = self
            .parts
            .state
            .team(team)
            .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?;
        let (_, member) = found
            .crew()
            .find(task)
            .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
        lead_from(found.repo(), member)
    }

    /// Git in the worktree of `task` of a team on `repo`, committing as `agent`.
    pub(in crate::daemon::owner) fn worktree_git(
        &self,
        repo: &RepoName,
        task: &TaskId,
        agent: &AgentName,
    ) -> Result<Git, PublishError> {
        let path = self.parts.store.home().worktree_dir(repo, task);
        let text = path.to_str().ok_or_else(|| PublishError::Path {
            path: path.clone(),
            source: None,
        })?;
        let worktree = AbsolutePath::from_str(text).map_err(|source| PublishError::Path {
            path: path.clone(),
            source: Some(source),
        })?;
        Ok(self.task_git_for(task, &worktree, agent))
    }

    /// The client of GitHub for `repo`, whose slug is read from the origin of the checkout `git` works in.
    async fn github_for(&mut self, pulls: &Pulls, repo: &RepoName, git: &Git) -> Result<GitHub, PublishError> {
        if let Some(client) = self.github.get(repo) {
            return Ok(client.clone());
        }
        let slug = RepoSlug::from_remote_url(&git.origin_url().await?)?;
        let client = pulls.client(slug, &self.shutdown)?;
        self.github.insert(repo.clone(), client.clone());
        Ok(client)
    }

    /// The URL of the `origin` remote of `repo`, read with `git` once while the daemon runs. A failed read is not
    /// remembered: the next call tries again.
    ///
    /// # Errors
    /// The [`GitError`] of the read.
    pub(super) async fn origin_url_of(&self, repo: &RepoName, git: &Git) -> Result<String, GitError> {
        if let Some(url) = self.git_memo.origins.get(repo) {
            return Ok(url);
        }
        let url = git.origin_url().await?;
        self.git_memo.origins.insert(repo.clone(), url.clone());
        Ok(url)
    }

    /// The paths of the files in the tree of `commit`, listed with `git` once for each commit while the daemon runs. A
    /// failed listing is not remembered.
    async fn tree_blobs_of(&self, repo: &RepoName, git: &Git, commit: &CommitId) -> Result<HashSet<String>, GitError> {
        let key = (repo.clone(), commit.clone());
        if let Some(blobs) = self.git_memo.trees.get(&key) {
            return Ok(blobs);
        }
        let blobs = git.tree_blobs(commit).await?;
        self.git_memo.trees.insert(key, blobs.clone());
        Ok(blobs)
    }

    /// Rewrites commit IDs and file paths in `text` into markdown links to GitHub.
    ///
    /// If commit resolution, tree listing or origin URL lookup fails, the failure is logged with [`LogEvent::GitCallFailed`](agent_core::log::LogEvent::GitCallFailed) and `text`
    /// is returned unchanged.
    pub(super) async fn link_commits(&self, repo: &RepoName, git: &Git, commit: &CommitId, text: &str) -> String {
        let origin_url = match self.origin_url_of(repo, git).await {
            Ok(url) => url,
            Err(error) => {
                tracing::warn!(
                    event = agent_core::log::LogEvent::GitCallFailed.as_str(),
                    error = %error_chain(&error),
                    "cannot determine origin url for commit links: text is sent unchanged"
                );
                return text.to_owned();
            }
        };
        let slug = match RepoSlug::from_remote_url(&origin_url) {
            Ok(slug) => slug,
            Err(error) => {
                tracing::warn!(
                    event = agent_core::log::LogEvent::GitCallFailed.as_str(),
                    error = %error_chain(&error),
                    "cannot determine repository slug for commit links: text is sent unchanged"
                );
                return text.to_owned();
            }
        };

        let tree_blobs = match self.tree_blobs_of(repo, git, commit).await {
            Ok(blobs) => blobs,
            Err(error) => {
                tracing::warn!(
                    event = agent_core::log::LogEvent::GitCallFailed.as_str(),
                    error = %error_chain(&error),
                    "cannot list tree blobs for file links: text is sent unchanged"
                );
                return text.to_owned();
            }
        };

        let mut candidates = HashSet::new();
        let scanned = agent_core::commits::link_references(
            text,
            "",
            commit,
            |candidate| {
                candidates.insert(candidate.to_owned());
                None
            },
            |path| tree_blobs.contains(path),
        );
        drop(scanned);

        let mut resolved = HashMap::new();
        for candidate in &candidates {
            match git.resolve_commit(candidate).await {
                Ok(Some(id)) => {
                    resolved.insert(candidate.as_str(), id);
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(
                        event = agent_core::log::LogEvent::GitCallFailed.as_str(),
                        candidate = %candidate,
                        error = %error_chain(&error),
                        "cannot resolve candidate commit: text is sent unchanged"
                    );
                    return text.to_owned();
                }
            }
        }

        let repo_url = format!("https://github.com/{}/{}", slug.owner(), slug.name());
        agent_core::commits::link_references(
            text,
            &repo_url,
            commit,
            |candidate| resolved.get(candidate).map(ToString::to_string),
            |path| tree_blobs.contains(path),
        )
    }

    /// Tells the human `notice` rendered with `values`, in the name of the lead; what cannot be made is logged: the
    /// harness goes on.
    fn tell_human(
        &self,
        pulls: &Pulls,
        notice: AutopilotNotice,
        values: Result<Variables, VariablesError>,
        lead: &Lead,
        now: Timestamp,
    ) {
        self.tell_human_notice(notice, values, lead, now, |v, c| notice.render(&pulls.texts, v, c));
    }

    /// Tells the human the notification `render` makes of `values`, in the name of the lead; what cannot be made is
    /// logged: the harness goes on.
    pub(super) fn tell_human_notice<N: std::fmt::Debug>(
        &self,
        notice: N,
        values: Result<Variables, VariablesError>,
        lead: &Lead,
        now: Timestamp,
        render: impl FnOnce(&Variables, &NoticeContext<'_>) -> Result<Notification, PublishError>,
    ) {
        let pr = values
            .as_ref()
            .ok()
            .and_then(|v| v.names().find(|n| n.as_str() == "url").and_then(|n| v.get(n)))
            .map(str::to_owned);
        let item = values.as_ref().ok().and_then(|values| {
            let found = self.parts.state.find_task(&lead.task)?;
            item_of_notice(found.team, values)
        });
        let context = match self.notice_context_for(&lead.task, now, pr.as_deref(), item) {
            Ok(c) => c,
            Err(error) => {
                tracing::error!(
                    event = agent_core::log::LogEvent::NotificationFailed.as_str(),
                    task = %lead.task,
                    %error,
                    "a notification of the autopilot has no task context"
                );
                return;
            }
        };
        let made = match values {
            Ok(v) => render(&v, &context),
            Err(e) => Err(PublishError::from(e)),
        };
        let notification = match made {
            Ok(notification) => notification,
            Err(error) => {
                tracing::error!(
                    event = agent_core::log::LogEvent::NotificationFailed.as_str(),
                    ?notice,
                    error = %error_chain(&error),
                    "a notification of the autopilot cannot be made"
                );
                return;
            }
        };
        match self.locate(&lead.task) {
            Ok(located) => self.notify(now, &located, &lead.task, notification),
            Err(error) => {
                tracing::error!(
                    event = agent_core::log::LogEvent::NotificationFailed.as_str(),
                    task = %lead.task,
                    %error,
                    "a notification of the autopilot has no task to be about"
                );
            }
        }
    }

    /// Saves the state after what `look` changed, and tells the subscribers; the team is looked at again.
    async fn finish_look(&mut self, team: &TeamId, look: Look) -> Result<(), OwnerError> {
        if look.changed {
            self.parts.state.record_activities(Timestamp::now(&self.parts.clock)?);
            self.save().await?;
            let now = Timestamp::now(&self.parts.clock)?;
            for event in look.events {
                self.publish(now, event);
            }
            self.publish_summary(now, team);
        }
        self.look_at(team);
        Ok(())
    }

    /// Tells the human `notice`, unless `announcement` was told before.
    fn announce(
        &mut self,
        pulls: &Pulls,
        lead: &Lead,
        announcement: Announcement,
        notice: AutopilotNotice,
        values: Result<Variables, VariablesError>,
        now: Timestamp,
    ) {
        if self.watch.announced.insert(announcement) {
            self.tell_human(pulls, notice, values, lead, now);
        }
    }
}

pub(super) use self::prompts::{Addition, SectionError, sections_for_in};

#[cfg(test)]
#[path = "rounds/tests/asleep_wakes_reset.rs"]
mod asleep_wakes_reset;
#[cfg(test)]
#[path = "rounds/tests/asleep_worker.rs"]
mod asleep_worker;
#[cfg(test)]
#[path = "rounds/tests/base_tip_passes.rs"]
mod base_tip_passes;
#[cfg(test)]
#[path = "rounds/tests/checks_allowance_kept.rs"]
mod checks_allowance_kept_tests;
#[cfg(test)]
#[path = "rounds/tests/checks.rs"]
mod checks_tests;
#[cfg(test)]
#[path = "rounds/tests/checks_versions.rs"]
mod checks_versions_tests;
#[cfg(test)]
#[path = "rounds/tests/continuation_rounds.rs"]
mod continuation_rounds_tests;
#[cfg(test)]
#[path = "rounds/tests/fake_github.rs"]
mod fake_github;
#[cfg(test)]
#[path = "rounds/tests/fake_github_armed.rs"]
mod fake_github_armed;
#[cfg(test)]
#[path = "rounds/tests/git_memo_facts.rs"]
mod git_memo_facts_tests;
#[cfg(test)]
#[path = "rounds/tests/git_memo_reads.rs"]
mod git_memo_reads_tests;
#[cfg(test)]
#[path = "rounds/tests/github_git_reads.rs"]
mod github_git_reads_tests;
#[cfg(test)]
#[path = "rounds/tests/github_waits.rs"]
mod github_waits_tests;
#[cfg(test)]
#[path = "rounds/tests/history_events.rs"]
mod history_events_tests;
#[cfg(test)]
#[path = "rounds/tests/history_records.rs"]
mod history_records_tests;
#[cfg(test)]
#[path = "rounds/tests/history_sessions.rs"]
mod history_sessions_tests;
#[cfg(test)]
#[path = "rounds/tests/history_stories.rs"]
mod history_stories_tests;
#[cfg(test)]
#[path = "rounds/tests/merge_conflict.rs"]
mod merge_conflict_tests;
#[cfg(test)]
#[path = "rounds/tests/merge_head_moved.rs"]
mod merge_head_moved_tests;
#[cfg(test)]
#[path = "rounds/tests/merged_on_github.rs"]
mod merged_on_github_tests;
#[cfg(test)]
#[path = "rounds/tests/patience.rs"]
mod patience;
#[cfg(test)]
#[path = "rounds/tests/provider_wait.rs"]
mod provider_wait_tests;
#[cfg(test)]
#[path = "rounds/tests/publish_failures.rs"]
mod publish_failures_tests;
#[cfg(test)]
#[path = "rounds/tests/queued_run.rs"]
mod queued_run_tests;
#[cfg(test)]
#[path = "rounds/tests/release_split.rs"]
mod release_split_tests;
#[cfg(test)]
#[path = "rounds/tests/restart_counts.rs"]
mod restart_counts;
#[cfg(test)]
#[path = "rounds/tests/returned.rs"]
mod returned_tests;
#[cfg(test)]
#[path = "rounds/tests/review_head.rs"]
mod review_head_tests;
#[cfg(test)]
#[path = "rounds/tests/rig.rs"]
mod rig;
#[cfg(test)]
#[path = "rounds/tests/round_records.rs"]
mod round_records_tests;
#[cfg(test)]
#[path = "rounds/tests/split_status.rs"]
mod split_status_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
#[path = "rounds/tests/worker_steps.rs"]
mod worker_steps_tests;

#[cfg(test)]
#[path = "rounds/tests/handover.rs"]
mod handover_tests;

#[cfg(test)]
#[path = "rounds/tests/delivered_work.rs"]
mod delivered_work_tests;

#[cfg(test)]
#[path = "rounds/tests/member_gone.rs"]
mod member_gone_tests;

#[cfg(test)]
#[path = "rounds/tests/new_session.rs"]
mod new_session_tests;

#[cfg(test)]
#[path = "rounds/tests/declared_failure.rs"]
mod declared_failure_tests;

#[cfg(test)]
#[path = "rounds/tests/declared_failure_lead.rs"]
mod declared_failure_lead_tests;

#[cfg(test)]
#[path = "rounds/tests/restart_session.rs"]
mod restart_session_tests;

#[cfg(test)]
#[path = "rounds/tests/context_session.rs"]
mod context_session_tests;

#[cfg(test)]
#[path = "rounds/tests/account_session.rs"]
mod account_session_tests;

#[cfg(test)]
#[path = "rounds/tests/human_renew.rs"]
mod human_renew_tests;

#[cfg(test)]
#[path = "rounds/tests/human_renew_notice.rs"]
mod human_renew_notice_tests;

#[cfg(test)]
#[path = "rounds/tests/briefing_review.rs"]
mod briefing_review_tests;

#[cfg(test)]
#[path = "rounds/tests/takeover.rs"]
mod takeover_tests;

#[cfg(test)]
#[path = "rounds/tests/swap.rs"]
mod swap_tests;

#[cfg(test)]
#[path = "rounds/tests/add.rs"]
mod add_tests;

#[cfg(test)]
#[path = "rounds/tests/shift.rs"]
mod shift_tests;

#[cfg(test)]
#[path = "rounds/tests/last_step.rs"]
mod last_step_tests;

#[cfg(test)]
#[path = "rounds/tests/agent_slots.rs"]
mod agent_slots_tests;

#[cfg(test)]
#[path = "rounds/tests/refused_agents.rs"]
mod refused_agents_tests;

#[cfg(test)]
#[path = "rounds/tests/busy_after_takeover.rs"]
mod busy_after_takeover_tests;

#[cfg(test)]
#[path = "rounds/tests/shares.rs"]
mod shares_tests;

#[cfg(test)]
#[path = "rounds/tests/account_candidates.rs"]
mod account_candidates_tests;

#[cfg(test)]
#[path = "rounds/tests/serena_reminder.rs"]
mod serena_reminder_tests;

#[cfg(test)]
#[path = "rounds/tests/worker_request_damaged.rs"]
mod worker_request_damaged_tests;

#[cfg(test)]
#[path = "rounds/tests/history_failures.rs"]
mod history_failures_tests;

#[cfg(test)]
#[path = "rounds/tests/history_redaction.rs"]
mod history_redaction_tests;

#[cfg(test)]
#[path = "rounds/tests/history_events_redaction.rs"]
mod history_events_redaction_tests;

#[cfg(test)]
#[path = "rounds/tests/history_controls.rs"]
mod history_controls_tests;

#[cfg(test)]
#[path = "rounds/tests/solo_wake.rs"]
mod solo_wake_tests;

#[cfg(test)]
#[path = "rounds/tests/history_acceptance.rs"]
mod history_acceptance_tests;

#[cfg(test)]
#[path = "rounds/tests/history_deadline.rs"]
mod history_deadline_tests;

#[cfg(test)]
#[path = "rounds/tests/daemon_log.rs"]
mod daemon_log_tests;

#[cfg(test)]
#[path = "rounds/tests/self_answer.rs"]
mod self_answer_tests;

#[cfg(test)]
#[path = "rounds/tests/human_messages.rs"]
mod human_messages_tests;
#[cfg(test)]
#[path = "rounds/tests/itemless_work.rs"]
mod itemless_work_tests;
#[cfg(test)]
#[path = "rounds/tests/plan_told.rs"]
mod plan_told_tests;

#[cfg(test)]
#[path = "rounds/tests/daemon_log_causes.rs"]
mod daemon_log_cause_tests;

#[cfg(test)]
#[path = "rounds/tests/commit_guard_events.rs"]
mod commit_guard_event_tests;

#[cfg(test)]
#[path = "rounds/tests/foreign_merge_events.rs"]
mod foreign_merge_event_tests;

#[cfg(test)]
#[path = "rounds/tests/history_queries.rs"]
mod history_queries_tests;

#[cfg(test)]
#[path = "rounds/tests/refused_reviewer.rs"]
mod refused_reviewer_tests;

#[cfg(test)]
#[path = "rounds/tests/replaced_reviewer.rs"]
mod replaced_reviewer_tests;

#[cfg(test)]
#[path = "rounds/tests/round_limit.rs"]
mod round_limit_tests;
#[cfg(test)]
#[path = "rounds/tests/turn_limits.rs"]
mod turn_limits_tests;

#[cfg(test)]
#[path = "rounds/tests/turn_limit_restart.rs"]
mod turn_limit_restart_tests;

#[cfg(test)]
#[path = "rounds/tests/turn_limit_round.rs"]
mod turn_limit_round_tests;

#[cfg(test)]
#[path = "rounds/tests/notice_words.rs"]
mod notice_words_tests;

#[cfg(test)]
#[path = "rounds/tests/notice_mapping.rs"]
mod notice_mapping_tests;

#[cfg(test)]
#[path = "rounds/tests/cleanup.rs"]
mod cleanup_tests;

#[cfg(test)]
#[path = "rounds/tests/publication_findings.rs"]
mod publication_findings_tests;

#[cfg(test)]
#[path = "rounds/tests/joined_pass.rs"]
mod joined_pass_tests;

#[cfg(test)]
#[path = "rounds/tests/verification.rs"]
mod verification_tests;

#[cfg(test)]
#[path = "rounds/tests/reviewer_activities.rs"]
mod reviewer_activity_tests;

#[cfg(test)]
#[path = "rounds/tests/wake_ups.rs"]
mod wake_ups_tests;

#[cfg(test)]
#[path = "rounds/tests/opinions.rs"]
mod opinion_tests;

#[cfg(test)]
#[path = "rounds/tests/answer_reasons.rs"]
mod answer_reason_tests;
#[cfg(test)]
#[path = "rounds/tests/disk.rs"]
mod disk_tests;
#[cfg(test)]
#[path = "rounds/tests/rig_free_space.rs"]
mod rig_free_space_tests;

#[cfg(test)]
#[path = "rounds/tests/split_findings.rs"]
mod split_findings_tests;

#[cfg(test)]
#[path = "rounds/tests/activities.rs"]
mod activity_tests;

#[cfg(test)]
#[path = "rounds/tests/split_execution.rs"]
mod split_execution_tests;

#[cfg(test)]
#[path = "rounds/tests/delivery.rs"]
mod delivery_tests;

#[cfg(test)]
#[path = "rounds/tests/plan_round.rs"]
mod plan_round_tests;

#[cfg(test)]
#[path = "rounds/tests/delivery_restart.rs"]
mod delivery_restart_tests;

#[cfg(test)]
#[path = "rounds/tests/proposal_execution.rs"]
mod proposal_execution_tests;

#[cfg(test)]
#[path = "rounds/tests/split_refusal.rs"]
mod split_refusal_tests;

#[cfg(test)]
#[path = "rounds/tests/split_refusal_rules.rs"]
mod split_refusal_rules_tests;

#[cfg(test)]
#[path = "rounds/tests/split_rules.rs"]
mod split_rules_tests;

#[cfg(test)]
#[path = "rounds/tests/plan_prompt_rules.rs"]
mod plan_prompt_rules_tests;

#[cfg(test)]
#[path = "rounds/tests/worker_checklist_rules.rs"]
mod worker_checklist_rules_tests;

#[cfg(test)]
#[path = "rounds/tests/split_approval.rs"]
mod split_approval_tests;

#[cfg(test)]
#[path = "rounds/tests/split_without_round.rs"]
mod split_without_round_tests;

#[cfg(test)]
#[path = "rounds/tests/fix_pass_findings.rs"]
mod fix_pass_findings_tests;

#[cfg(test)]
#[path = "rounds/tests/fix_pass_files.rs"]
mod fix_pass_files_tests;

#[cfg(test)]
#[path = "rounds/tests/item_descriptions.rs"]
mod item_description_tests;

#[cfg(test)]
#[path = "rounds/tests/item_branch.rs"]
mod item_branch_tests;

#[cfg(test)]
#[path = "rounds/tests/reviewer_head.rs"]
mod reviewer_head_tests;

#[cfg(test)]
#[path = "rounds/tests/finished_pick.rs"]
mod finished_pick_tests;

#[cfg(test)]
#[path = "rounds/tests/item_tip.rs"]
mod item_tip_tests;

#[cfg(test)]
#[path = "rounds/tests/tier_assignment.rs"]
mod tier_assignment_tests;

#[cfg(test)]
#[path = "rounds/tests/removal.rs"]
mod removal_tests;

#[cfg(test)]
#[path = "rounds/tests/whole_records.rs"]
mod whole_records_tests;

#[cfg(test)]
#[path = "rounds/tests/serena_delivery.rs"]
mod serena_delivery_tests;

#[cfg(test)]
#[path = "rounds/tests/team_replace_owner.rs"]
mod team_replace_owner_tests;

#[cfg(test)]
#[path = "rounds/tests/team_replace_delivery.rs"]
mod team_replace_delivery_tests;

#[cfg(test)]
#[path = "rounds/tests/investigations.rs"]
mod investigations_tests;

#[cfg(test)]
#[path = "rounds/tests/investigator_busy.rs"]
mod investigator_busy_tests;

#[cfg(test)]
#[path = "rounds/tests/checkpoints.rs"]
mod checkpoints_tests;

#[cfg(test)]
#[path = "rounds/tests/checkpoint_steps.rs"]
mod checkpoint_steps_tests;

#[cfg(test)]
#[path = "rounds/tests/checkpoint_content.rs"]
mod checkpoint_content_tests;

#[cfg(test)]
#[path = "rounds/tests/briefing_checkpoint.rs"]
mod briefing_checkpoint_tests;

#[cfg(test)]
#[path = "rounds/tests/resume_checkpoint.rs"]
mod resume_checkpoint_tests;

#[cfg(test)]
#[path = "rounds/tests/job_checkpoints.rs"]
mod job_checkpoints_tests;

#[cfg(test)]
#[path = "rounds/tests/job_handover.rs"]
mod job_handover_tests;

#[cfg(test)]
#[path = "rounds/tests/findings.rs"]
mod findings_tests;

#[cfg(test)]
#[path = "rounds/tests/lead_item_branch.rs"]
mod lead_item_branch_tests;

#[cfg(test)]
#[path = "rounds/tests/empty_branch.rs"]
mod empty_branch_tests;

#[cfg(test)]
#[path = "rounds/tests/undelivered.rs"]
mod undelivered_tests;

#[cfg(test)]
#[path = "rounds/tests/stop_resume.rs"]
mod stop_resume_tests;

#[cfg(test)]
#[path = "rounds/tests/stuck_member.rs"]
mod stuck_member_tests;

#[cfg(test)]
#[path = "rounds/tests/solo_split.rs"]
mod solo_split_tests;

#[cfg(test)]
#[path = "rounds/tests/excluded_on_bus.rs"]
mod excluded_on_bus_tests;

#[cfg(test)]
#[path = "rounds/tests/same_tip.rs"]
mod same_tip_tests;

#[cfg(test)]
#[path = "rounds/tests/publisher.rs"]
mod publisher_tests;

#[cfg(test)]
#[path = "rounds/tests/per_item_description.rs"]
mod per_item_description_tests;
#[cfg(test)]
#[path = "rounds/tests/per_item_foreign_fix.rs"]
mod per_item_foreign_fix_tests;
#[cfg(test)]
#[path = "rounds/tests/per_item_foreign.rs"]
mod per_item_foreign_tests;
#[cfg(test)]
#[path = "rounds/tests/per_item_publish.rs"]
mod per_item_publish_tests;

#[cfg(test)]
#[path = "rounds/tests/per_item_same_tip.rs"]
mod per_item_same_tip_tests;

#[cfg(test)]
#[path = "rounds/tests/per_item_open_tip.rs"]
mod per_item_open_tip_tests;

#[cfg(test)]
#[path = "rounds/tests/per_item_checks_notice.rs"]
mod per_item_checks_notice_tests;
#[cfg(test)]
#[path = "rounds/tests/produced_check.rs"]
mod produced_check_tests;
#[cfg(test)]
#[path = "rounds/tests/produced_question.rs"]
mod produced_question_tests;
#[cfg(test)]
#[path = "rounds/tests/worker_checklist.rs"]
mod worker_checklist_tests;

#[cfg(test)]
#[path = "rounds/tests/review_gate_of_item_task.rs"]
mod review_gate_of_item_task_tests;

#[cfg(test)]
#[path = "rounds/tests/per_item_unowned.rs"]
mod per_item_unowned_tests;

#[cfg(test)]
#[path = "rounds/tests/per_item_no_integration.rs"]
mod per_item_no_integration_tests;

#[cfg(test)]
#[path = "rounds/tests/per_item_member_description.rs"]
mod per_item_member_description_tests;

#[cfg(test)]
#[path = "rounds/tests/per_item_prompt_sites.rs"]
mod per_item_prompt_sites_tests;

#[cfg(test)]
#[path = "rounds/tests/publication_state.rs"]
mod publication_state_tests;

#[cfg(test)]
#[path = "rounds/tests/carried_work.rs"]
mod carried_work_tests;

#[cfg(test)]
#[path = "rounds/tests/per_item_merge_queue.rs"]
mod per_item_merge_queue;

#[cfg(test)]
#[path = "rounds/tests/per_item_merge_up_to_date.rs"]
mod per_item_merge_up_to_date;

#[cfg(test)]
#[path = "rounds/tests/per_item_release.rs"]
mod per_item_release;

#[cfg(test)]
#[path = "rounds/tests/seed_plan.rs"]
mod seed_plan_tests;

#[cfg(test)]
#[path = "rounds/tests/coordinator_unpublished.rs"]
mod coordinator_unpublished_tests;

#[cfg(test)]
#[path = "rounds/tests/worker_retention.rs"]
mod worker_retention_tests;

#[cfg(test)]
#[path = "rounds/tests/snapshot_prune.rs"]
mod snapshot_prune_tests;

#[cfg(test)]
#[path = "rounds/tests/snapshot_prune_merged.rs"]
mod snapshot_prune_merged_tests;

#[cfg(test)]
#[path = "rounds/tests/daemon_outages.rs"]
mod daemon_outages;

#[cfg(test)]
#[path = "rounds/tests/answered_questions_notice.rs"]
mod answered_questions_notice_tests;

#[cfg(test)]
#[path = "rounds/tests/silent_reviewer.rs"]
mod silent_reviewer_tests;

#[cfg(test)]
#[path = "rounds/tests/questions_unreadable.rs"]
mod questions_unreadable_tests;

#[cfg(test)]
#[path = "rounds/tests/fix_pass_between_verdicts.rs"]
mod fix_pass_between_verdicts_tests;

#[cfg(test)]
#[path = "rounds/tests/protected_records.rs"]
mod protected_records_tests;

#[cfg(test)]
#[path = "rounds/tests/base_ref.rs"]
mod base_ref_tests;

#[cfg(test)]
#[path = "rounds/tests/conflict_boundary.rs"]
mod conflict_boundary_tests;

#[cfg(test)]
#[path = "rounds/tests/worker_quality.rs"]
mod worker_quality_tests;

#[cfg(test)]
#[path = "rounds/tests/stages_accepting.rs"]
mod stages_accepting_tests;
#[cfg(test)]
#[path = "rounds/tests/stages_after_merge.rs"]
mod stages_after_merge_tests;
#[cfg(test)]
#[path = "rounds/tests/stages_agent.rs"]
mod stages_agent_tests;
#[cfg(test)]
#[path = "rounds/tests/stages_follow_up.rs"]
mod stages_follow_up_tests;
#[cfg(test)]
#[path = "rounds/tests/stages_merge.rs"]
mod stages_merge_tests;
#[cfg(test)]
#[path = "rounds/tests/stages_observe.rs"]
mod stages_observe_tests;
#[cfg(test)]
#[path = "rounds/tests/stages_publish.rs"]
mod stages_publish_tests;
#[cfg(test)]
#[path = "rounds/tests/stages_question.rs"]
mod stages_question_tests;

#[cfg(test)]
#[path = "rounds/tests/merge_method.rs"]
mod merge_method_tests;

#[cfg(test)]
#[path = "rounds/tests/done_after_message.rs"]
mod done_after_message_tests;

//! Durable lead-response validation, including bounded correction and restart recovery.
use super::super::teams::Look;
use super::super::{Owner, OwnerError};
use super::waiting::WaitingStep;
/// Why a lead correction cannot be rendered.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ResponseTextError {
    /// A catalog variable is invalid.
    #[error("invalid fix response variable")]
    Variable(#[from] agent_core::prompt::VariablesError),
    /// The catalog text cannot be rendered.
    #[error("cannot render fix response text")]
    Render(#[from] agent_runtime::autopilot_prompts::RenderAutopilotTextError),
}
use super::{AutopilotNotice, Pulls};
use crate::daemon::team::Why;
use agent_core::decide::fix::{LeadRun, Response, response_of};
use agent_core::ids::TeamId;
use agent_core::log::LogEvent;
use agent_core::prompt::{AutopilotPrompt, Variables};
use agent_core::review_response::opinion::{LeadAnswer, OpinionError, Permission};
use agent_core::state::{ItemPhase, RunEnd, RunState, Timestamp};
use agent_core::status::RunOutcome;

impl Owner {
    /// The actual holders of outstanding fix responses, in crew order.
    pub(super) fn response_holders(&self, team_id: &TeamId) -> Result<Vec<super::Lead>, OwnerError> {
        let team = self
            .parts
            .state
            .team(team_id)
            .ok_or_else(|| OwnerError::LostTeam { team: team_id.clone() })?;
        team.crew().roster().iter()
            .filter(|(_, member)| team.items().iter().any(|item|
                matches!(item.phase(), ItemPhase::Fixing { assignee, .. } if assignee.as_str() == member.agent().name())))
            .map(|(_, member)| Ok(super::Lead {
                repo: team.repo().clone(), task: member.task().clone(),
                agent: member.agent().name().parse()?,
                done: true,
            })).collect()
    }

    /// Reads the handed-over tip before accepting a second-opinion response.
    pub(in crate::daemon::owner) async fn read_fix_responses(
        &mut self,
        pulls: &Pulls,
        team: &TeamId,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        for lead in self.response_holders(team)? {
            if let Some(found) = self.parts.state.find_task(&lead.task) {
                let ctx = super::super::start::Context {
                    state: &self.parts.state,
                    settings: &self.parts.settings,
                    texts: &self.parts.texts,
                    team_texts: &self.parts.team_texts,
                    question_texts: &self.parts.question_texts,
                    rules: &self.parts.rules,
                    home: self.parts.store.home(),
                    clock: &self.parts.clock,
                    why: None,
                    autopilot: Some(&pulls.texts),
                    checks: Some(&pulls.checks),
                };
                super::prompts::keep_response_findings(&ctx, &pulls.texts, &found)
                    .await
                    .map_err(OwnerError::FixFindings)?;
            }
        }
        if self.parts.state.team(team).is_some_and(|team| {
            team.items()
                .iter()
                .all(|item| item.findings().is_none_or(|ledger| ledger.verification().is_none()))
        }) {
            return self.check_fix_responses(pulls, team, look);
        }
        for lead in self.response_holders(team)? {
            let rotating = self.parts.state.team(team).and_then(|team| {
                let run = response_run(team, &lead.task)?;
                let current = agent_core::decide::fix::current_fix(team, lead.agent.as_str())
                    .and_then(|id| team.item(id))
                    .and_then(crate::daemon::merge::pull_of);
                team.items()
                    .iter()
                    .find(|item| {
                        matches!(item.phase(), ItemPhase::Fixing { assignee, pr, .. }
                            if assignee == &lead.agent && Some(pr.number) == current)
                            && needs_response(item, run, crate::daemon::merge::pull_passes(team, item))
                            && item.findings().is_some_and(|ledger| ledger.verification().is_some())
                    })
                    .map(|item| {
                        let pr = match item.phase() {
                            ItemPhase::InReview { pr, .. }
                            | ItemPhase::Approved { pr, .. }
                            | ItemPhase::Fixing { pr, .. } => Some(pr.number),
                            ItemPhase::Pending | ItemPhase::InProgress { .. } | ItemPhase::Done { .. } => None,
                        };
                        (item.id(), pr)
                    })
            });
            let Some((item, pr)) = rotating else {
                self.check_responses(pulls, team, look, None, &lead, &[])?;
                continue;
            };
            let place = self.place_of(team, &[item]);
            let git = self.worktree_git(&lead.repo, &lead.task, &lead.agent);
            let Some(head) = self.head_of(&place, team, WaitingStep::ReadFixHead, pr, git).await? else {
                return Ok(());
            };
            let questions = self.parts.state.team(team).map(answered_questions).unwrap_or_default();
            let copies = read_human_copies(self.parts.store.home(), &questions).await;
            self.check_responses(pulls, team, look, Some(&head), &lead, &copies)?;
        }
        Ok(())
    }

    /// Validates legacy responses without the independent-opinion protocol.
    pub(in crate::daemon::owner) fn check_fix_responses(
        &mut self,
        pulls: &Pulls,
        team: &TeamId,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        for lead in self.response_holders(team)? {
            self.check_responses(pulls, team, look, None, &lead, &[])?;
        }
        Ok(())
    }

    /// Validates the latest completed fix response once, without consuming another fix pass.
    fn check_responses(
        &mut self,
        pulls: &Pulls,
        team_id: &TeamId,
        look: &mut Look,
        head: Option<&agent_core::state::CommitId>,
        lead: &super::Lead,
        copies: &[HumanCopy],
    ) -> Result<(), OwnerError> {
        let Some(team) = self.parts.state.team(team_id) else {
            return Ok(());
        };
        let Some(run) = response_run(team, &lead.task).cloned() else {
            return Ok(());
        };
        let current = crate::daemon::merge::fix_run_pull(team, &run);
        // The items of one pull request share its ledger, which counts the pull request's passes: each is answered with
        // that pass, also one that joined a fix pass and has fewer of its own.
        let fixing: Vec<_> = team
            .items()
            .iter()
            .map(|item| (item.clone(), crate::daemon::merge::pull_passes(team, item)))
            .filter(|(item, pass)| {
                matches!(item.phase(), ItemPhase::Fixing { assignee, pr, .. }
                    if assignee == &lead.agent && Some(pr.number) == current)
                    && needs_response(item, &run, *pass)
            })
            .collect();
        let second_opinion = self.config_for_team(team_id).review().second_opinion();
        let mut explained = std::collections::HashSet::new();
        for (item, pass) in fixing {
            let id = item.id();
            let Some(mut ledger) = item.findings().cloned() else {
                continue;
            };
            let message = ledger
                .verification()
                .and_then(|v| v.lead_message.as_deref())
                .unwrap_or_default()
                .to_owned();
            let acceptances = self
                .parts
                .state
                .team(team_id)
                .and_then(|team| {
                    team.round_of(id)
                        .map(|round| human_acceptances(team, round, &ledger, copies))
                })
                .unwrap_or_default();
            let answer = fix_answer(pulls, &mut ledger, &message, pass, head, second_opinion, &acceptances)?;
            let correction = match answer {
                FixAnswer::Accepted(responses) => {
                    if let ItemPhase::Fixing { pr, .. } = item.phase()
                        && explained.insert(pr.number)
                    {
                        self.record_explanations(team_id, &item, pass, lead, responses);
                    }
                    None
                }
                FixAnswer::Correction(text) => {
                    let findings = super::findings::blocking_text(&pulls.texts, Some(&ledger))
                        .map_err(super::prompts::SectionError::from)
                        .map_err(OwnerError::FixFindings)?;
                    Some(format!("{}\n\n{}", text.trim_end(), findings.trim_end()))
                }
            };
            let Some(disputes) = ledger.disputes_mut() else {
                continue;
            };
            disputes.checked_run = Some(run.id().clone());
            if let Some(text) = &correction {
                disputes.bounces = disputes.bounces.saturating_add(1);
                disputes.correction = Some(text.clone());
            }
            let bounces = disputes.bounces;
            let mut team = self
                .parts
                .state
                .team_mut(team_id)
                .ok_or_else(|| OwnerError::LostTeam { team: team_id.clone() })?;
            let mut item = team.item_mut(id).ok_or_else(|| OwnerError::LostItem {
                team: team_id.clone(),
                item: id,
            })?;
            if let Some(saved) = item.findings_mut() {
                *saved = ledger;
            }
            look.changed = true;
            if let Some(text) = correction {
                self.correct_response(pulls, team_id, id, text, bounces, look)?;
            }
        }
        Ok(())
    }
    /// Returns an invalid response within the shared correction budget, or notifies the human.
    fn correct_response(
        &mut self,
        pulls: &Pulls,
        team_id: &TeamId,
        id: agent_core::ids::ItemId,
        text: String,
        bounces: u32,
        look: &mut Look,
    ) -> Result<(), OwnerError> {
        let holder = self.parts.state.team(team_id).and_then(|team| {
            let item = team.item(id)?;
            let ItemPhase::Fixing { assignee, pr, .. } = item.phase() else {
                return None;
            };
            let current = agent_core::decide::fix::current_fix(team, assignee.as_str())
                .and_then(|id| team.item(id))
                .and_then(crate::daemon::merge::pull_of);
            (current == Some(pr.number)).then(|| assignee.clone())
        });
        let Some(lead) = self
            .response_holders(team_id)?
            .into_iter()
            .find(|lead| Some(&lead.agent) == holder.as_ref())
        else {
            return Ok(());
        };
        tracing::warn!(event = LogEvent::ChecksDecided.as_str(), task = %lead.task, bounces, "invalid lead finding response: verification remains held");
        if bounces <= super::verdicts::MAX_VERDICT_BOUNCES {
            // The run that follows is given the correction and the file that holds the findings of the pass, when it is there;
            // the correction kept in the state has none, so a run that follows a restart is given it by the prompt builder.
            let Some(item) = self.parts.state.team(team_id).and_then(|team| team.item(id)) else {
                return Ok(());
            };
            let ItemPhase::Fixing { pr, .. } = item.phase() else {
                return Ok(());
            };
            let file = self.parts.store.home().fix_pass_findings_copy_of(
                &lead.task,
                pr.number,
                item.completed_review_passes(),
            );
            let text = match super::prompts::findings_file_line(&pulls.texts, &file)? {
                Some(line) => format!("{}\n\n{line}", text.trim_end()),
                None => text,
            };
            self.release(&lead.task, Why::Gate(text), look)?;
        } else {
            let values = Variables::new()
                .with("team", team_id.as_str())
                .and_then(|v| v.with("items", id.to_string()))
                .and_then(|v| v.with("reason", text))
                .and_then(|v| v.with("bounces", bounces.to_string()))
                .and_then(|v| v.with("task", lead.task.as_str()))
                .and_then(|v| v.with("reviewer", lead.agent.as_str()))
                .and_then(|v| {
                    v.with(
                        "pr",
                        self.parts
                            .state
                            .team(team_id)
                            .and_then(|team| team.item(id))
                            .map_or_else(String::new, |item| match item.phase() {
                                ItemPhase::Fixing { pr, .. } => pr.number.to_string(),
                                ItemPhase::Pending
                                | ItemPhase::InProgress { .. }
                                | ItemPhase::InReview { .. }
                                | ItemPhase::Approved { .. }
                                | ItemPhase::Done { .. } => String::new(),
                            }),
                    )
                });
            let now = Timestamp::now(&self.parts.clock)?;
            self.tell_human(pulls, AutopilotNotice::ResponseRefused, values, &lead, now);
        }
        Ok(())
    }
    /// Keeps each new explanation in the round history before verification, as given in fix pass `pass` of the pull
    /// request.
    fn record_explanations(
        &mut self,
        team_id: &TeamId,
        item: &agent_core::state::ItemProgress,
        pass: u32,
        lead: &super::Lead,
        responses: Vec<(std::num::NonZeroU32, agent_core::review_response::Response)>,
    ) {
        if let ItemPhase::Fixing { pr, .. } = item.phase() {
            let items: Vec<_> = self
                .parts
                .state
                .team(team_id)
                .into_iter()
                .flat_map(agent_core::state::Team::items)
                .filter(|item| matches!(item.phase(), ItemPhase::Fixing { pr: known, .. } if known.number == pr.number))
                .map(agent_core::state::ItemProgress::id)
                .collect();
            let rounds = self.rounds_of_items(team_id, &items);
            for (number, response) in responses {
                match response {
                    agent_core::review_response::Response::Fixed => {}
                    agent_core::review_response::Response::Explained(why) => self.record_event(
                        team_id,
                        rounds.clone(),
                        agent_core::history::HistoryEvent::FindingExplained {
                            pr: pr.number,
                            number,
                            pass,
                            by: lead.agent.clone(),
                            why,
                        },
                    ),
                }
            }
        }
    }
}

/// The completed lead run that can supply a fix response.
pub(super) fn response_run<'a>(
    team: &'a agent_core::state::Team,
    task: &agent_core::ids::TaskId,
) -> Option<&'a agent_core::state::Run> {
    team.find(task)
        .and_then(|(_, member)| member.runs().last())
        .filter(|run| {
            matches!(
                run.state(),
                RunState::Ended {
                    end: RunEnd::Reported {
                        outcome: RunOutcome::Done
                    },
                    ..
                }
            )
        })
}

/// Whether this item still needs that run's response to the fix pass `pass` of its pull request.
fn needs_response(item: &agent_core::state::ItemProgress, run: &agent_core::state::Run, pass: u32) -> bool {
    if !matches!(item.phase(), ItemPhase::Fixing { .. }) {
        return false;
    }
    if item
        .findings()
        .and_then(|ledger| ledger.verification())
        .is_some_and(|context| context.lead_message.is_none())
    {
        return false;
    }
    let Some(disputes) = item.findings().and_then(agent_core::state::Findings::disputes) else {
        return false;
    };
    let verdict_at = item
        .fix_passes()
        .last()
        .and_then(|pass| pass.requested_by.iter().map(|request| request.requested_at).max());
    let lead = LeadRun {
        started: run.started_at(),
    };
    disputes.answered_pass != pass
        && disputes.checked_run.as_ref() != Some(run.id())
        && response_of(Some(lead), verdict_at) == Response::AfterVerdict
}

/// Renders a precise correction through the harness catalog.
fn response_correction(
    pulls: &Pulls,
    problem: &agent_core::review_response::ResponseError,
) -> Result<String, ResponseTextError> {
    use agent_core::review_response::Correction;
    let instruction = match problem.correction {
        Correction::OnePerFinding => AutopilotPrompt::ReviewResponseNumbers,
        Correction::FixedOrExplained => AutopilotPrompt::ReviewResponseExplain,
        Correction::FixedOnly => AutopilotPrompt::ReviewResponseFixed,
    };
    let Some(number) = problem.detail.number else {
        // A label that is no number names no finding: the first open one is not the one meant.
        let values = Variables::new().with("line", problem.line.to_string())?;
        return Ok(pulls.texts.render(AutopilotPrompt::ReviewResponseUnnumbered, &values)?);
    };
    let allowed = pulls.texts.render(instruction, &Variables::new())?;
    let values = Variables::new()
        .with("line", problem.line.to_string())?
        .with("number", number.to_string())?
        .with("allowed", allowed.trim_end())?;
    Ok(pulls.texts.render(AutopilotPrompt::ReviewResponseInvalid, &values)?)
}

/// Renders the alternative available for an unused enabled blocker.
fn opinion_correction(pulls: &Pulls, line: usize, number: std::num::NonZeroU32) -> Result<String, ResponseTextError> {
    reason_correction(pulls, AutopilotPrompt::ReviewResponseOpinion, line, number)
}

/// Returns the response for correction, with the form `form` that gives the reason a finding needs.
fn reason_correction(
    pulls: &Pulls,
    form: AutopilotPrompt,
    line: usize,
    number: std::num::NonZeroU32,
) -> Result<String, ResponseTextError> {
    let allowed = pulls.texts.render(form, &Variables::new())?;
    Ok(pulls.texts.render(
        AutopilotPrompt::ReviewResponseInvalid,
        &Variables::new()
            .with("line", line.to_string())?
            .with("number", number.to_string())?
            .with("allowed", allowed.trim_end())?,
    )?)
}

/// The most numbers a range may name before only its two ends are kept.
const MAX_RANGE_NUMBERS: u64 = 50;

/// The numbers of the findings of `ledger` that the text of a questions file names: `finding N`, `FINDING N`,
/// `findings 2 and 3`, a list of numbers separated by `,`, `and`, `or` or `&`, a range `N-M` or `N–M`, or `#N`.
/// A number that the ledger does not have is not a finding and is left out.
fn findings_named_in(
    text: &str,
    ledger: &agent_core::state::Findings,
) -> std::collections::BTreeSet<std::num::NonZeroU32> {
    let lowered = text.to_ascii_lowercase();
    let mut named = std::collections::BTreeSet::new();
    // The needles are ASCII, so the text after each one starts on a character boundary.
    for (index, _) in lowered.match_indices("finding") {
        let rest = lowered.get(index + "finding".len()..).unwrap_or_default();
        let after_word = rest.strip_prefix('s').unwrap_or(rest);
        if after_word.starts_with(char::is_whitespace) {
            read_finding_list(after_word.trim_start(), ledger, &mut named);
        }
    }
    for (index, _) in lowered.match_indices('#') {
        let rest = lowered.get(index + 1..).unwrap_or_default();
        if let Some((number, _)) = take_finding_number(rest) {
            add_if_in_ledger(ledger, &mut named, number);
        }
    }
    named
}

/// Reads the list of finding numbers at `rest` from its first number, adding every number it names.
/// The list ends at the first token that is not a number, range or separator.
fn read_finding_list(
    rest: &str,
    ledger: &agent_core::state::Findings,
    named: &mut std::collections::BTreeSet<std::num::NonZeroU32>,
) {
    let mut cursor = rest;
    while let Some((number, after_number)) = take_finding_number(cursor) {
        let (next, range_end) = match take_range_end(after_number) {
            Some((end, after_end)) => (after_end, Some(end)),
            None => (after_number, None),
        };
        add_finding_or_range(ledger, named, number, range_end);
        let Some(after_separator) = take_list_separator(next) else {
            break;
        };
        cursor = after_separator;
    }
}

/// Reads the finding number at the start of `text` and returns it with the text that follows its digits.
/// A number that is zero or does not fit a finding number names no finding, so there is no number to return.
fn take_finding_number(text: &str) -> Option<(std::num::NonZeroU32, &str)> {
    let digits_len = text.bytes().take_while(u8::is_ascii_digit).count();
    let digits = text.get(..digits_len)?;
    let after = text.get(digits_len..)?;
    match digits.parse::<std::num::NonZeroU32>() {
        Ok(number) => Some((number, after)),
        Err(_) => None,
    }
}

/// Reads the end of a range directly after `text`, marked by a hyphen or an en dash and a finding number.
fn take_range_end(text: &str) -> Option<(std::num::NonZeroU32, &str)> {
    let rest = text.strip_prefix('-').or_else(|| text.strip_prefix('\u{2013}'))?;
    take_finding_number(rest)
}

/// Reads one list separator at `text` and returns the text after it, with no whitespace before the next number.
/// A separator is `,`, `&`, `and` or `or`; a comma may be followed by `and`, `or` or `&`, as in a serial comma.
/// The words `and` and `or` are separators only when whitespace or a digit follows.
fn take_list_separator(text: &str) -> Option<&str> {
    let trimmed = text.trim_start();
    let (comma, rest) = match trimmed.strip_prefix(',') {
        Some(after) => (true, after.trim_start()),
        None => (false, trimmed),
    };
    if let Some(after) = rest.strip_prefix('&') {
        return Some(after.trim_start());
    }
    for separator in ["and", "or"] {
        if let Some(after) = rest.strip_prefix(separator)
            && (after.starts_with(char::is_whitespace) || after.starts_with(|c: char| c.is_ascii_digit()))
        {
            return Some(after.trim_start());
        }
    }
    if comma {
        return Some(rest);
    }
    None
}

/// Adds the finding `number`, or the numbers of the range from `number` to `range_end`, when the ledger has them.
/// A reversed range, or one of more than [`MAX_RANGE_NUMBERS`] numbers, names only its two ends.
fn add_finding_or_range(
    ledger: &agent_core::state::Findings,
    named: &mut std::collections::BTreeSet<std::num::NonZeroU32>,
    number: std::num::NonZeroU32,
    range_end: Option<std::num::NonZeroU32>,
) {
    let Some(end) = range_end else {
        add_if_in_ledger(ledger, named, number);
        return;
    };
    if end < number {
        add_if_in_ledger(ledger, named, number);
        add_if_in_ledger(ledger, named, end);
        return;
    }
    let count = u64::from(end.get()) - u64::from(number.get()) + 1;
    if count > MAX_RANGE_NUMBERS {
        add_if_in_ledger(ledger, named, number);
        add_if_in_ledger(ledger, named, end);
        return;
    }
    for raw in number.get()..=end.get() {
        let Some(candidate) = std::num::NonZeroU32::new(raw) else {
            continue;
        };
        add_if_in_ledger(ledger, named, candidate);
    }
}

/// Adds `number` to `named` when it is a finding of `ledger`.
fn add_if_in_ledger(
    ledger: &agent_core::state::Findings,
    named: &mut std::collections::BTreeSet<std::num::NonZeroU32>,
    number: std::num::NonZeroU32,
) {
    if ledger.entries().iter().any(|entry| entry.number == number) {
        named.insert(number);
    }
}

/// The questions of the tasks of `round` (see [`super::waiting::round_tasks`]) that the human answered at or after the round
/// opened, as their task and number.
fn answered_since(
    team: &agent_core::state::Team,
    round: &agent_core::state::Round,
) -> Vec<(agent_core::ids::TaskId, std::num::NonZeroU32)> {
    super::waiting::round_tasks(team, round)
        .into_iter()
        .flat_map(|member| {
            member
                .questions()
                .iter()
                .filter(|question| {
                    matches!(question.state(), agent_core::state::QuestionState::Answered { at, .. } if *at >= round.opened_at())
                })
                .map(move |question| (member.task().clone(), question.number()))
        })
        .collect()
}

/// A human's copy of a questions file, read off the owner's loop: its text, or why it could not be read.
struct HumanCopy {
    /// The task whose questions file the copy is.
    task: agent_core::ids::TaskId,
    /// The number of the question that the copy answers.
    number: std::num::NonZeroU32,
    /// The path the copy was read from, for the log.
    path: std::path::PathBuf,
    /// The text of the copy, or the error that stopped the read: a copy that cannot be read names nothing.
    text: Result<String, agent_runtime::text_file::TextFileError>,
}

/// The questions that the members of `team` answered at or after the opening of one of its rounds, each once.
fn answered_questions(team: &agent_core::state::Team) -> Vec<(agent_core::ids::TaskId, std::num::NonZeroU32)> {
    let mut questions: Vec<(agent_core::ids::TaskId, std::num::NonZeroU32)> = Vec::new();
    for round in team.rounds() {
        for question in answered_since(team, round) {
            if !questions.contains(&question) {
                questions.push(question);
            }
        }
    }
    questions
}

/// Reads the human's copies of `questions`, one per question, with the runtime's async reader, so the owner's loop
/// does not wait on the file system (CON-1). A copy that cannot be read is kept with its error and names nothing.
async fn read_human_copies(
    home: &agent_runtime::store::Home,
    questions: &[(agent_core::ids::TaskId, std::num::NonZeroU32)],
) -> Vec<HumanCopy> {
    let mut copies = Vec::with_capacity(questions.len());
    for (task, number) in questions {
        let path = home.questions_file(task, *number);
        let text = match agent_runtime::text_file::read_run_input(&path, HUMAN_COPY_LIMIT).await {
            Ok(Some(file)) => Ok(file.text),
            // A copy that is not there is unreadable as well: it names nothing, as it did before.
            Ok(None) => Err(agent_runtime::text_file::TextFileError::Read(std::io::Error::from(
                std::io::ErrorKind::NotFound,
            ))),
            Err(error) => Err(error),
        };
        copies.push(HumanCopy {
            task: task.clone(),
            number: *number,
            path,
            text,
        });
    }
    copies
}

/// The findings of `ledger` that the human accepted in the copies of the questions that the members of `round`
/// answered at or after it opened (#842). A copy that cannot be read names nothing and is logged.
fn human_acceptances(
    team: &agent_core::state::Team,
    round: &agent_core::state::Round,
    ledger: &agent_core::state::Findings,
    copies: &[HumanCopy],
) -> agent_core::review_response::opinion::HumanAcceptances {
    let candidates = answered_since(team, round);
    names_in_copies(
        copies.iter().filter(|copy| {
            candidates
                .iter()
                .any(|(task, number)| *task == copy.task && *number == copy.number)
        }),
        ledger,
    )
}

/// The findings of `ledger` that the copies name as accepted, by the question each copy answers.
fn names_in_copies<'copy>(
    copies: impl Iterator<Item = &'copy HumanCopy>,
    ledger: &agent_core::state::Findings,
) -> agent_core::review_response::opinion::HumanAcceptances {
    let mut acceptances = agent_core::review_response::opinion::HumanAcceptances::default();
    for copy in copies {
        match &copy.text {
            Ok(text) => {
                for finding in findings_named_in(text, ledger) {
                    acceptances.insert(copy.number, finding);
                }
            }
            Err(error) => tracing::warn!(
                event = LogEvent::AcceptanceCopyUnread.as_str(),
                task = %copy.task,
                path = %copy.path.display(),
                %error,
                "the human's copy of a questions file cannot be read: it names no accepted finding"
            ),
        }
    }
    acceptances
}

/// The most bytes read from the human's copy of a questions file to find the findings it accepts. A copy that is
/// longer names nothing: a cut text could name a finding the human did not write.
const HUMAN_COPY_LIMIT: usize = 1024 * 1024;

/// Reads the human's copies of the questions `(task, number)` and returns, for each question, the findings of
/// `ledger` that its copy names as accepted (#842). A copy that cannot be read names nothing and is logged.
/// The owner reads its copies with [`read_human_copies`]; the tests of the copies use this reader.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the owner reads the copies with read_human_copies; only the tests read them through this reader"
    )
)]
pub(super) async fn read_human_acceptances(
    home: &agent_runtime::store::Home,
    questions: &[(agent_core::ids::TaskId, std::num::NonZeroU32)],
    ledger: &agent_core::state::Findings,
) -> agent_core::review_response::opinion::HumanAcceptances {
    let copies = read_human_copies(home, questions).await;
    names_in_copies(copies.iter(), ledger)
}

/// Validates a complete message and selects its precise correction text.
fn fix_answer(
    pulls: &Pulls,
    ledger: &mut agent_core::state::Findings,
    message: &str,
    pass: u32,
    head: Option<&agent_core::state::CommitId>,
    permission: Permission,
    acceptances: &agent_core::review_response::opinion::HumanAcceptances,
) -> Result<FixAnswer, OwnerError> {
    let response = match head {
        Some(head) => ledger
            .answer_opinions_accepting(
                message,
                std::num::NonZeroU32::new(pass).ok_or(agent_core::state::FindingNumbersExhausted::Exhausted)?,
                head,
                permission,
                acceptances,
            )
            .map(|answers| {
                answers
                    .into_iter()
                    .filter_map(|(number, answer)| match answer {
                        LeadAnswer::Fixed => Some((number, agent_core::review_response::Response::Fixed)),
                        LeadAnswer::Explained(why) => {
                            Some((number, agent_core::review_response::Response::Explained(why)))
                        }
                        LeadAnswer::SecondOpinion(_) | LeadAnswer::Accepted { .. } => None,
                    })
                    .collect()
            }),
        None => ledger.answer_lead(message, pass).map_err(OpinionError::from),
    };
    let (correction, detail) = match response {
        Ok(responses) => {
            return Ok(FixAnswer::Accepted(responses));
        }
        Err(OpinionError::Response(problem)) => {
            let eligible = head.is_some()
                && permission == Permission::Enabled
                && ledger.entries().iter().any(|entry| {
                    entry.number == problem.number
                        && entry.finding.severity == agent_core::review_findings::Severity::Blocker
                        && !ledger.opinions().contains_key(&entry.number)
                });
            let correction =
                if eligible && problem.detail.mistake != agent_core::review_findings::AnswerMistake::UnknownNumber {
                    opinion_correction(pulls, problem.line, problem.number)?
                } else {
                    response_correction(pulls, &problem)?
                };
            (correction, problem.detail)
        }
        Err(OpinionError::Forbidden { number, line, reason }) => {
            forbidden_correction(pulls, ledger, message, number, line, reason)?
        }
        Err(OpinionError::MissingReason { number, line }) => (
            opinion_correction(pulls, line, number)?,
            agent_core::review_findings::AnswerDiagnostic {
                source_line: message.lines().nth(line.saturating_sub(1)).map(str::to_owned),
                number: Some(number),
                mistake: agent_core::review_findings::AnswerMistake::NotAllowed,
            },
        ),
        Err(OpinionError::MissingAcceptanceReason { number, line }) => (
            reason_correction(pulls, AutopilotPrompt::ReviewResponseAccepted, line, number)?,
            agent_core::review_findings::AnswerDiagnostic {
                source_line: message.lines().nth(line.saturating_sub(1)).map(str::to_owned),
                number: Some(number),
                mistake: agent_core::review_findings::AnswerMistake::NotAllowed,
            },
        ),
        Err(OpinionError::MissingVerdict | OpinionError::MissingEvidence) => {
            return Ok(FixAnswer::Correction(unlocated_correction(&pulls.texts)?));
        }
    };
    let forms = lead_forms(&pulls.texts, ledger, permission)?;
    let diagnostic = answer_diagnostic(&pulls.texts, &detail, &forms)?;
    Ok(FixAnswer::Correction(
        [correction.trim_end(), diagnostic.trim_end()].join("\n\n"),
    ))
}

/// The correction and diagnostic of a lead answer that names a finding it may not settle or explain (`NotAllowed`),
/// such as an acceptance that no human answer names. The reason says which correction the lead is offered.
fn forbidden_correction(
    pulls: &Pulls,
    ledger: &agent_core::state::Findings,
    message: &str,
    number: std::num::NonZeroU32,
    line: usize,
    reason: agent_core::review_response::opinion::Refusal,
) -> Result<(String, agent_core::review_findings::AnswerDiagnostic), OwnerError> {
    let correction = match ledger
        .entries()
        .iter()
        .find(|entry| entry.number == number)
        .map(|entry| entry.finding.severity)
    {
        // An acceptance that no human answer names is corrected as a code fix: only the human accepts.
        _ if reason == agent_core::review_response::opinion::Refusal::NotAcceptedByHuman => {
            agent_core::review_response::Correction::FixedOnly
        }
        Some(agent_core::review_findings::Severity::Major)
            if !ledger.disputes().is_some_and(|d| d.explanations.contains_key(&number)) =>
        {
            agent_core::review_response::Correction::FixedOrExplained
        }
        Some(agent_core::review_findings::Severity::Minor) | None => {
            agent_core::review_response::Correction::OnePerFinding
        }
        Some(agent_core::review_findings::Severity::Major | agent_core::review_findings::Severity::Blocker) => {
            agent_core::review_response::Correction::FixedOnly
        }
    };
    let detail = agent_core::review_findings::AnswerDiagnostic {
        source_line: message.lines().nth(line.saturating_sub(1)).map(str::to_owned),
        number: Some(number),
        mistake: agent_core::review_findings::AnswerMistake::NotAllowed,
    };
    let correction = response_correction(
        pulls,
        &agent_core::review_response::ResponseError {
            number,
            line,
            correction,
            detail: detail.clone(),
        },
    )?;
    Ok((correction, detail))
}

/// A response is either accepted in full or returned for correction.
#[derive(Debug)]
enum FixAnswer {
    /// Answers whose durable changes were accepted atomically.
    Accepted(Vec<(std::num::NonZeroU32, agent_core::review_response::Response)>),
    /// Complete instructions for correcting the response.
    Correction(String),
}

/// Requests a complete response when no finding or line was identified.
fn unlocated_correction(
    texts: &agent_runtime::autopilot_prompts::AutopilotPrompts,
) -> Result<String, ResponseTextError> {
    Ok(texts.render(AutopilotPrompt::ReviewResponseNumbers, &Variables::new())?)
}

#[cfg(test)]
mod tests;

/// Renders source evidence and the complete list of permitted answers from the catalog.
pub(super) fn answer_diagnostic(
    texts: &agent_runtime::autopilot_prompts::AutopilotPrompts,
    detail: &agent_core::review_findings::AnswerDiagnostic,
    forms: &str,
) -> Result<String, ResponseTextError> {
    use agent_core::review_findings::AnswerMistake;
    let prompt = match detail.mistake {
        AnswerMistake::UnknownNumber => AutopilotPrompt::ReviewMistakeUnknown,
        AnswerMistake::Duplicate => AutopilotPrompt::ReviewMistakeDuplicate,
        AnswerMistake::AfterStatus => AutopilotPrompt::ReviewMistakeAfterStatus,
        AnswerMistake::NotAllowed => AutopilotPrompt::ReviewMistakeForbidden,
        AnswerMistake::Missing => AutopilotPrompt::ReviewMistakeMissing,
        AnswerMistake::AfterFindings => AutopilotPrompt::ReviewMistakeAfterFindings,
        AnswerMistake::Malformed => AutopilotPrompt::ReviewMistakeMalformed,
        AnswerMistake::Verdict => AutopilotPrompt::ReviewMistakeVerdict,
    };
    let mistake = texts.render(prompt, &Variables::new())?;
    let values = Variables::new()
        .with("source", detail.source_line.as_deref().unwrap_or_default())?
        .with("mistake", mistake.trim_end())?
        .with("forms", forms)?;
    Ok(match detail.number {
        Some(number) => texts.render(
            AutopilotPrompt::ReviewAnswerDiagnostic,
            &values.with("number", number.to_string())?,
        )?,
        None => texts.render(AutopilotPrompt::ReviewAnswerDiagnosticUnnumbered, &values)?,
    })
}

/// Lists the forms the lead may use for each blocking finding awaiting its answer.
fn lead_forms(
    texts: &agent_runtime::autopilot_prompts::AutopilotPrompts,
    ledger: &agent_core::state::Findings,
    permission: Permission,
) -> Result<String, ResponseTextError> {
    use agent_core::review_findings::Severity;
    let mut forms = String::new();
    for entry in ledger
        .entries()
        .iter()
        .filter(|entry| ledger.awaits_lead_answer(entry.number) && entry.finding.severity.blocks())
    {
        let instruction = match entry.finding.severity {
            Severity::Blocker
                if permission == Permission::Enabled && !ledger.opinions().contains_key(&entry.number) =>
            {
                AutopilotPrompt::ReviewResponseOpinion
            }
            Severity::Major
                if !ledger
                    .disputes()
                    .is_some_and(|d| d.explanations.contains_key(&entry.number)) =>
            {
                AutopilotPrompt::ReviewResponseExplain
            }
            Severity::Blocker | Severity::Major | Severity::Minor => AutopilotPrompt::ReviewResponseFixed,
        };
        let fixed = texts.render(instruction, &Variables::new())?;
        let accepted = texts.render(AutopilotPrompt::ReviewResponseAccepted, &Variables::new())?;
        let allowed = format!("{}\n{}", fixed.trim_end(), accepted.trim_end());
        forms.push_str(
            &texts.render(
                AutopilotPrompt::ReviewResponseForm,
                &Variables::new()
                    .with("number", entry.number.to_string())?
                    .with("allowed", allowed.trim_end())?,
            )?,
        );
    }
    Ok(forms)
}

/// Lists the verifier's forms for every open finding and pending explanation: a verifier answers the minor ones too.
pub(super) fn verifier_forms(
    texts: &agent_runtime::autopilot_prompts::AutopilotPrompts,
    ledger: &agent_core::state::Findings,
) -> Result<String, ResponseTextError> {
    let mut forms = String::new();
    for answers in ledger.verifier_answers() {
        forms.push_str(
            &texts.render(
                AutopilotPrompt::ReviewResponseForm,
                &Variables::new()
                    .with("number", answers.number.to_string())?
                    .with("allowed", verifier_allowed(texts, answers)?)?,
            )?,
        );
    }
    Ok(forms)
}

/// The answers a verifier may give for one finding, as one line of the catalog's words: what [`verifier_forms`] and the
/// brief of a verifier both name.
pub(super) fn verifier_allowed(
    texts: &agent_runtime::autopilot_prompts::AutopilotPrompts,
    answers: agent_core::state::VerifierAnswers,
) -> Result<String, ResponseTextError> {
    use agent_core::state::{Decision, Raise};
    let decision = match answers.decision {
        Decision::Explanation => AutopilotPrompt::ReviewVerifierPending,
        Decision::Outcome => AutopilotPrompt::ReviewVerifierResolved,
    };
    let mut allowed = texts.render(decision, &Variables::new())?.trim_end().to_owned();
    let raise = match answers.raise {
        Raise::Never => None,
        Raise::ToBlocker => Some(AutopilotPrompt::ReviewRaiseBlocker),
        Raise::ToMajorOrBlocker => Some(AutopilotPrompt::ReviewRaiseMajor),
    };
    if let Some(raise) = raise {
        allowed.push(' ');
        allowed.push_str(texts.render(raise, &Variables::new())?.trim_end());
    }
    Ok(allowed)
}

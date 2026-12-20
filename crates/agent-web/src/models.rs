//! The model pages: every configured agent and investigator, and one page for each of them.

use agent_core::config::{AccountName, Config, RepoName};
use agent_core::decide::limit::Limit;
use agent_core::decide::shift::{format_span, worked_secs};
use agent_core::ids::AgentName;
use agent_core::kinds::{CliKind, Role, Tier};
use agent_core::limit_reading::LimitWindow;
use agent_core::local_time::Zone;
use agent_core::state::{KeptReading, Member, ReadingOwner, State, Timestamp};
use agent_core::status::TaskStatus;

use crate::facts::Facts;
use crate::html::Html;
use crate::state_word::state_word;
use crate::when::shown;

/// How many finished tasks the page of a model lists after its current ones.
const FINISHED_TASKS: usize = 20;

/// How long a reading counts its age in hours; older ones are counted in days.
const SAME_DAY: time::Duration = time::Duration::hours(24);

/// One agent or investigator of the configuration, as the pages show it.
struct Entry<'a> {
    /// The name, one namespace for agents and investigators.
    name: AgentName,
    /// The tier of the name: a normal agent, a worker or an investigator.
    tier: Tier,
    /// The CLI it runs.
    cli: CliKind,
    /// The model, when the configuration names one.
    model: Option<&'a str>,
    /// The account it runs with.
    account: Option<&'a AccountName>,
    /// The bound of its session in tokens, the model's window and its answer bound, as configured.
    sizes: [(&'static str, Option<u64>); 3],
    /// The capabilities it declares.
    capabilities: &'a [String],
}

/// A task of one model with the role it has in its team.
struct Work<'a> {
    /// The task.
    member: &'a Member,
    /// The role of the task in its team; none for a reviewer's task.
    role: Option<Role>,
    /// The repository of the task's team, whose rules set its shift limit.
    repo: &'a RepoName,
}

impl Work<'_> {
    /// Whether the task still has work to do or to wait for.
    fn is_active(&self) -> bool {
        match self.member.status() {
            TaskStatus::Queued
            | TaskStatus::Running
            | TaskStatus::Waiting
            | TaskStatus::Questions
            | TaskStatus::Paused => true,
            TaskStatus::Stopped | TaskStatus::Failed | TaskStatus::Done => false,
        }
    }

    /// When the task last started a run.
    fn last_started(&self) -> Option<Timestamp> {
        self.member.runs().last().map(agent_core::state::Run::started_at)
    }
}

/// Every configured agent and investigator, in the order of their names.
fn models(config: &Config) -> Vec<Entry<'_>> {
    let tier_of = |name: &AgentName| {
        if config.normal_agents().contains(name) {
            Tier::Normal
        } else {
            Tier::Worker
        }
    };
    let agents = config.agents().iter().map(|(name, agent)| Entry {
        name: name.clone(),
        tier: tier_of(name),
        cli: agent.cli,
        model: agent.model.as_ref().map(agent_core::config::ModelName::as_str),
        account: agent.account.as_ref(),
        sizes: [
            ("max_context", agent.max_context),
            ("context", agent.context),
            ("output", agent.output),
        ],
        capabilities: &agent.capabilities,
    });
    let investigators = config.investigators().iter().map(|(name, agent)| Entry {
        name: AgentName::from(name),
        tier: Tier::Investigator,
        cli: agent.cli,
        model: agent.model.as_ref().map(agent_core::config::ModelName::as_str),
        account: agent.account.as_ref(),
        sizes: [
            ("max_context", agent.max_context),
            ("context", agent.context),
            ("output", agent.output),
        ],
        capabilities: &agent.capabilities,
    });
    let mut all: Vec<Entry<'_>> = agents.chain(investigators).collect();
    all.sort_by(|a, b| a.name.cmp(&b.name));
    all
}

/// The tasks of `agent`, the newest run first.
fn works<'a>(state: &'a State, agent: &AgentName) -> Vec<Work<'a>> {
    let mut works: Vec<Work<'a>> = state
        .teams()
        .iter()
        .flat_map(|team| {
            let crew = team
                .crew()
                .roster()
                .into_iter()
                .map(|(role, member)| (Some(role), member, team.repo()));
            let reviewers = team.reviewers().iter().map(|member| (None, member, team.repo()));
            crew.chain(reviewers).collect::<Vec<_>>()
        })
        .filter(|(_, member, _)| member.agent().agent_name() == *agent)
        .map(|(role, member, repo)| Work { member, role, repo })
        .collect();
    works.sort_by_key(|work| std::cmp::Reverse(work.last_started()));
    works
}

/// The task `agent` runs now, if a run is going.
fn running<'a>(works: &[Work<'a>]) -> Option<&'a Member> {
    works
        .iter()
        .map(|work| work.member)
        .find(|member| member.status() == TaskStatus::Running)
}

/// The readings of the windows of `agent` that have not reset: those of its account, or its own without one.
fn kept_of(facts: &Facts, agent: &AgentName, account: Option<&AccountName>) -> Vec<KeptReading> {
    let owner = account.map_or_else(
        || ReadingOwner::Agent(agent.clone()),
        |name| ReadingOwner::Account(name.clone()),
    );
    facts
        .state
        .limit_readings()
        .live(facts.now)
        .into_iter()
        .find(|(live, _)| **live == owner)
        .map_or_else(Vec::new, |(_, kept)| kept)
}

/// The label of a limit window.
const fn window_label(window: LimitWindow) -> &'static str {
    match window {
        LimitWindow::FiveHour => "5h",
        LimitWindow::SevenDay => "7d",
    }
}

/// How long before `now` a reading was read: `just now` under a minute, then whole minutes, hours and days.
fn age_text(read_at: Timestamp, now: Timestamp) -> String {
    let age = now.as_utc() - read_at.as_utc();
    if age < time::Duration::MINUTE {
        "just now".to_owned()
    } else if age < time::Duration::HOUR {
        format!("{} min ago", age.whole_minutes())
    } else if age < SAME_DAY {
        format!("{} h ago", age.whole_hours())
    } else {
        format!("{} d ago", age.whole_days())
    }
}

/// The limits line of an account: both windows, `5h` first, each as `5h 62% (resets 15:30:00, read 3 min ago)` or as the
/// label and a dash when no live reading has the window.
pub(crate) fn limits_line(kept: &[KeptReading], now: Timestamp, zone: Zone) -> String {
    [LimitWindow::FiveHour, LimitWindow::SevenDay]
        .map(|window| {
            kept.iter().find(|kept| kept.reading().window() == window).map_or_else(
                || format!("{} —", window_label(window)),
                |kept| {
                    let reading = kept.reading();
                    format!(
                        "{} {:.0}% (resets {}, read {})",
                        window_label(window),
                        reading.used() * 100.0,
                        shown(zone, reading.resets_at(), Some(now)),
                        age_text(kept.read_at(), now)
                    )
                },
            )
        })
        .join(", ")
}

/// The limits line shown for an opencode model with no live reading: pay per use,
/// no 5h/7d windows. An opencode model with readings shows the windows as usual.
const OPENCODE_NO_READINGS_LINE: &str = "pay per use, no 5h/7d windows";

/// The limits line of a model, with a variant for opencode CLIs that have no live readings.
pub(crate) fn model_limits_line(kept: &[KeptReading], now: Timestamp, zone: Zone, cli: CliKind) -> String {
    if cli == CliKind::Opencode && kept.is_empty() {
        return OPENCODE_NO_READINGS_LINE.to_owned();
    }
    limits_line(kept, now, zone)
}

/// The page of all models: one row for each, the ones with a run going first.
pub(crate) fn models_page(facts: &Facts) -> Html {
    let mut rows: Vec<(Entry<'_>, Option<&Member>)> = models(&facts.config)
        .into_iter()
        .map(|model| {
            let works = works(&facts.state, &model.name);
            let doing = running(&works);
            (model, doing)
        })
        .collect();
    rows.sort_by_key(|(_, doing)| doing.is_none());
    let mut html = Html::new();
    html.raw("<section id=\"models-page\"><h1>Models</h1><table id=\"models-table\"><thead><tr><th>Agent</th><th>CLI</th><th>Model</th><th>Tier</th><th>Account</th><th>Now</th><th>Limits</th></tr></thead><tbody>");
    for (model, doing) in rows {
        let name = model.name.as_str();
        html.raw("<tr data-agent=\"")
            .attr(name)
            .raw("\" data-running=\"")
            .raw(if doing.is_some() { "true" } else { "false" })
            .raw("\"><td data-label=\"Agent\"><a href=\"/model/")
            .attr(name)
            .raw("\">")
            .text(name)
            .raw("</a></td><td data-label=\"CLI\">")
            .text(model.cli.as_str())
            .raw("</td><td data-label=\"Model\">")
            .text(model.model.unwrap_or("default"))
            .raw("</td><td data-label=\"Tier\">")
            .text(model.tier.as_str())
            .raw("</td><td data-label=\"Account\">")
            .text(model.account.map_or("none", AccountName::as_str))
            .raw("</td><td data-label=\"Now\">");
        match doing {
            Some(member) => {
                let task = member.task().as_str();
                html.raw("<a href=\"/task/")
                    .attr(task)
                    .raw("\">")
                    .text(task)
                    .raw("</a>");
            }
            None => {
                html.raw("idle");
            }
        }
        let kept = kept_of(facts, &model.name, model.account);
        html.raw("</td><td data-label=\"Limits\">")
            .text(&model_limits_line(&kept, facts.now, facts.zone, model.cli))
            .raw("</td></tr>");
    }
    html.raw("</tbody></table></section>");
    html
}

/// The page of the model `name`; `None` when the configuration has no agent or investigator of that name.
pub(crate) fn model_page(facts: &Facts, name: &str) -> Option<Html> {
    let model = models(&facts.config)
        .into_iter()
        .find(|model| model.name.as_str() == name)?;
    let works = works(&facts.state, &model.name);
    let mut html = Html::new();
    html.raw("<h1>").text(name).raw("</h1>");
    configuration(&mut html, facts, &model);
    account(&mut html, facts, &model);
    shifts(&mut html, facts, &works);
    tasks(&mut html, &works);
    refusals(&mut html, facts, &model);
    Some(html)
}

/// One `<dt>`/`<dd>` pair of a definition list; `field` names the value for the tests and the scripts.
fn field(html: &mut Html, label: &'static str, field: &str, value: &str) {
    html.raw("<dt>")
        .raw(label)
        .raw("</dt><dd data-field=\"")
        .attr(field)
        .raw("\">")
        .text(value)
        .raw("</dd>");
}

/// The configuration of the model, with the names — never the values — of the variables its account sets.
fn configuration(html: &mut Html, facts: &Facts, model: &Entry<'_>) {
    html.raw("<section id=\"model-config\"><h2>Configuration</h2><dl>");
    field(html, "CLI", "cli", model.cli.as_str());
    field(html, "Model", "model", model.model.unwrap_or("default"));
    field(html, "Tier", "tier", model.tier.as_str());
    for (key, value) in model.sizes {
        if let Some(value) = value {
            field(html, "Size", key, &value.to_string());
        }
    }
    let capabilities = if model.capabilities.is_empty() {
        "none".to_owned()
    } else {
        model.capabilities.join(", ")
    };
    field(html, "Capabilities", "capabilities", &capabilities);
    html.raw("</dl><h3>Environment variables of its account</h3><ul>");
    let names = model
        .account
        .and_then(|account| facts.config.accounts().get(account))
        .map(|account| account.env().keys().map(|name| name.as_str().to_owned()));
    for name in names.into_iter().flatten() {
        html.raw("<li data-env=\"")
            .attr(&name)
            .raw("\">")
            .text(&name)
            .raw("</li>");
    }
    html.raw("</ul></section>");
}

/// The account of the model: its limits, the live readings of both windows, and its hold and pause.
fn account(html: &mut Html, facts: &Facts, model: &Entry<'_>) {
    html.raw("<section id=\"model-account\"><h2>Account</h2><dl>");
    field(
        html,
        "Account",
        "account",
        model.account.map_or("none", AccountName::as_str),
    );
    if let Some(account) = model.account.and_then(|name| facts.config.accounts().get(name)) {
        field(html, "Owner", "owner", account.owner().as_str());
        field(
            html,
            "Runs at once",
            "max_runs",
            &account
                .max_runs()
                .map_or_else(|| "no limit".to_owned(), |runs| runs.to_string()),
        );
        field(
            html,
            "Hold at",
            "hold_at",
            &account
                .hold_at()
                .map_or_else(|| "never".to_owned(), |hold| format!("{:.0}%", hold.share() * 100.0)),
        );
    }
    let kept = kept_of(facts, &model.name, model.account);
    field(
        html,
        "Limits",
        "limits",
        &model_limits_line(&kept, facts.now, facts.zone, model.cli),
    );
    html.raw("</dl>");
    if let Some(name) = model.account {
        if let Some(pause) = facts.state.account_pause(name).filter(|pause| facts.now < pause.until) {
            let reason = match pause.reason {
                Limit::Quota { .. } => "quota",
                Limit::RateLimit => "rate limit",
            };
            html.raw("<p data-field=\"pause\">")
                .text(&format!(
                    "paused until {} ({reason})",
                    shown(facts.zone, pause.until, Some(facts.now))
                ))
                .raw("</p>");
        }
        if let Some(until) = facts.state.account_hold_until(name).filter(|until| facts.now < *until) {
            html.raw("<p data-field=\"hold\">")
                .text(&format!("held until {}", shown(facts.zone, until, Some(facts.now))))
                .raw("</p>");
        }
    }
    html.raw("</section>");
}

/// The time its lead tasks worked in the shifts of this model.
fn shifts(html: &mut Html, facts: &Facts, works: &[Work<'_>]) {
    html.raw("<section id=\"model-shifts\"><h2>Shifts worked</h2><ul>");
    for work in works
        .iter()
        .filter(|work| matches!(work.role, Some(Role::Solo | Role::Coordinator)))
    {
        let minutes = worked_secs(work.member, facts.now) / 60;
        if minutes == 0 {
            continue;
        }
        let limit = u64::from(
            facts
                .config
                .repository_config(work.repo)
                .unwrap_or(&facts.config)
                .limits()
                .lead_shift_minutes,
        );
        let task = work.member.task().as_str();
        let of = if limit == 0 {
            String::new()
        } else {
            format!(" of {}", format_span(limit))
        };
        html.raw("<li data-task=\"")
            .attr(task)
            .raw("\"><a href=\"/task/")
            .attr(task)
            .raw("\">")
            .text(task)
            .raw("</a>")
            .text(&format!(": {}{of} worked", format_span(minutes)))
            .raw("</li>");
    }
    html.raw("</ul></section>");
}

/// The tasks of the model: those with work to do or to wait for, then its last finished ones.
fn tasks(html: &mut Html, works: &[Work<'_>]) {
    html.raw(
        "<section id=\"model-tasks\"><h2>Tasks</h2><table><thead><tr><th>Task</th><th>Status</th></tr></thead><tbody>",
    );
    let active = works.iter().filter(|work| work.is_active());
    let finished = works.iter().filter(|work| !work.is_active()).take(FINISHED_TASKS);
    for work in active.chain(finished) {
        let task = work.member.task().as_str();
        let status = work.member.status().as_str();
        html.raw("<tr data-task=\"")
            .attr(task)
            .raw("\" data-status=\"")
            .attr(status)
            .raw("\"><td data-label=\"Task\"><a href=\"/task/")
            .attr(task)
            .raw("\">")
            .text(task)
            .raw("</a></td><td data-label=\"Status\">");
        state_word(html, status);
        html.raw("</td></tr>");
    }
    html.raw("</tbody></table></section>");
}

/// Whether the provider of the model refuses it now, and until when.
fn refusals(html: &mut Html, facts: &Facts, model: &Entry<'_>) {
    html.raw("<section id=\"model-refusals\"><h2>Refusals by its provider</h2><p>");
    match facts
        .state
        .refused_until(&model.name)
        .filter(|until| facts.now < *until)
    {
        Some(until) => html.text(&format!(
            "refused by its provider until {}",
            shown(facts.zone, until, Some(facts.now))
        )),
        None => html.raw("not refused"),
    };
    html.raw("</p></section>");
}

#[cfg(test)]
mod tests;

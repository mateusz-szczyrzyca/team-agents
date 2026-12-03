use super::*;
use std::error::Error;

use agent_core::decide::limit::Limit;
use agent_core::state::AccountPause;

/// The moment every test renders at: the clock of the fixtures and of the rendering is the same.
const NOW: &str = "2026-12-02T12:00:00Z";

/// Shifts of 120 minutes, the replacements `ann-claude-1` and `ann-codex-1`, both agents of the account `work`.
const CONFIG: &str = r#"
[limits]
lead_shift_minutes = 120

[replacement]
agents = ["ann-claude-1", "ann-codex-1"]

[accounts.work]
owner = "ann"
max_runs = 2
hold_at = 0.9

[agents.ann-claude-1]
cli = "claude"
model = "sonnet"
account = "work"
capabilities = ["os:linux"]

[agents.ann-codex-1]
cli = "codex"
model = "gpt-5"
account = "work"
capabilities = ["os:linux"]

[tiers]
normal = ["ann-claude-1", "ann-codex-1"]
"#;

/// The team of the lead in the fixtures.
const TEAM: &str = "team-20261202-100000-t1m1";

/// The task of the lead in the fixtures.
const LEAD: &str = "task-20261202-100000-k3x9";

/// An item whose pull request is merged: the lead's round has a pull request, so the daemon may hand it over.
const MERGED: &str = r#"{"phase":"done","completion":{"how":"merged","at":"2026-12-02T10:02:00Z","pr":{"number":7,"branch":"agents/ann-claude-1/item-1-2","opened_at":"2026-12-02T10:01:00Z"}}}"#;

/// An item the lead still works on, without a pull request: the daemon hands nothing over yet.
const IN_PROGRESS: &str =
    r#"{"phase":"in_progress","assignee":"ann-claude-1","branch":"agents/ann-claude-1/item-1-2"}"#;

/// How the lead of a fixture stands.
struct Lead<'a> {
    /// The team of the lead.
    team: &'a str,
    /// The lead's task.
    task: &'a str,
    /// The agent that holds the task.
    agent: &'a str,
    /// The task's status as the state writes it.
    status: &'a str,
    /// The seconds worked before the current run.
    worked_secs: u64,
    /// When the current run started; `None` when no run is going.
    running_since: Option<&'a str>,
    /// The phase of the team's only item.
    phase: &'a str,
    /// The id of the team's only round, unique in the state.
    round: &'a str,
    /// The id of the current run, unique in the state.
    run: &'a str,
}

/// The lead `ann-claude-1` of [`TEAM`], with its item merged.
fn lead(status: &'static str, worked_secs: u64, running_since: Option<&'static str>) -> Lead<'static> {
    Lead {
        team: TEAM,
        task: LEAD,
        agent: "ann-claude-1",
        status,
        worked_secs,
        running_since,
        phase: MERGED,
        round: "round-20261202-100100-r7q2",
        run: "run-20261202-100000-r7q2",
    }
}

/// A solo team of `lead` with one open round of its only item.
fn solo(lead: &Lead<'_>) -> String {
    let runs = lead.running_since.map_or(String::new(), |started| {
        format!(
            r#"{{"id":"{run}","started_at":"{started}","rounds":["{round}"],"state":{{"status":"running"}}}}"#,
            run = lead.run,
            round = lead.round,
        )
    });
    format!(
        r#"{{"id":"{team}","repo":"toy","created_at":"2026-12-02T10:00:00Z","merge":"autopilot",
"task_list":"1. First feature\n[ ] 1.2 The next item\n    Do it.\n","items":[{{"id":"1.2","phase":{phase}}}],
"rounds":[{{"id":"{round}","item":"1.2","opened_at":"2026-12-02T10:01:00Z","state":{{"status":"open"}}}}],
"reviewers":[],"crew":{{"kind":"solo","member":{{"task":"{task}","agent":{{"tier":"normal","name":"{agent}"}},
"status":"{status}","lead_worked_secs":{worked},"runs":[{runs}],"questions":[]}}}}}}"#,
        team = lead.team,
        round = lead.round,
        phase = lead.phase,
        task = lead.task,
        agent = lead.agent,
        status = lead.status,
        worked = lead.worked_secs,
    )
}

/// The state of `teams`.
fn state(teams: &[String]) -> Result<State, Box<dyn Error>> {
    Ok(State::from_json(&format!(
        r#"{{"schema_version":12,"teams":[{}]}}"#,
        teams.join(",")
    ))?)
}

/// The block's body for `state` under [`CONFIG`], rendered at [`NOW`] in UTC.
fn render(state: &State) -> Result<String, Box<dyn Error>> {
    let config = Config::from_toml_str(CONFIG)?;
    let mut html = Html::new();
    body(&mut html, state, &config, NOW.parse()?, Zone::Utc);
    Ok(html.finish().into_string())
}

/// The row of `task` in `markup`, from its `<li` to its `</li>`.
fn row<'a>(markup: &'a str, task: &str) -> Result<&'a str, Box<dyn Error>> {
    let start = markup
        .find(&format!("<li data-shift=\"{task}\""))
        .ok_or_else(|| format!("no row of {task} in {markup}"))?;
    let rest = markup.get(start..).ok_or("row start out of range")?;
    let end = rest.find("</li>").ok_or("row without end")?;
    Ok(rest.get(..end + "</li>".len()).ok_or("row end out of range")?)
}

/// The start of the row of the lead of [`TEAM`], with its links and `marker` after the task.
fn row_start(marker: &str) -> String {
    format!(
        "<li data-shift=\"{LEAD}\"{marker}><a href=\"/model/ann-claude-1\">ann-claude-1</a> leads <a href=\"/team/{TEAM}\">{TEAM}</a> (<a href=\"/task/{LEAD}\">{LEAD}</a>): "
    )
}

/// How the planned hand-over moment `at` is shown on a page rendered at [`NOW`] in UTC.
fn moment(at: &str) -> Result<String, Box<dyn Error>> {
    Ok(shown(Zone::Utc, at.parse()?, Some(NOW.parse()?)))
}

/// The link to the page of `agent` that a row names as the one who takes over.
fn to_agent(agent: &str) -> String {
    format!("<a href=\"/model/{agent}\">{agent}</a>")
}

#[test]
fn a_running_lead_thirty_minutes_in_has_a_row_with_its_links_and_no_plan() -> Result<(), Box<dyn Error>> {
    let state = state(&[solo(&lead("running", 0, Some("2026-12-02T11:30:00Z")))])?;

    let markup = render(&state)?;

    assert_eq!(row(&markup, LEAD)?, format!("{}30m of 2h worked</li>", row_start("")));
    Ok(())
}

#[test]
fn a_running_lead_115_minutes_in_hands_over_at_its_limit_to_the_next_agent() -> Result<(), Box<dyn Error>> {
    let state = state(&[solo(&lead("running", 0, Some("2026-12-02T10:05:00Z")))])?;

    let markup = render(&state)?;

    assert_eq!(
        row(&markup, LEAD)?,
        format!(
            "{}1h55m of 2h worked, planned: hands over at {} to {}</li>",
            row_start(" data-planned=\"true\""),
            moment("2026-12-02T12:05:00Z")?,
            to_agent("ann-codex-1")
        )
    );
    Ok(())
}

#[test]
fn a_waiting_lead_with_115_stored_minutes_plans_its_hand_over() -> Result<(), Box<dyn Error>> {
    let state = state(&[solo(&lead("waiting", 115 * 60, None))])?;

    let markup = render(&state)?;

    assert_eq!(
        row(&markup, LEAD)?,
        format!(
            "{}1h55m of 2h worked, planned: hands over at {} to {}</li>",
            row_start(" data-planned=\"true\""),
            moment("2026-12-02T12:05:00Z")?,
            to_agent("ann-codex-1")
        )
    );
    Ok(())
}

#[test]
fn the_planning_window_opens_ten_minutes_before_the_limit_and_is_due_at_it() -> Result<(), Box<dyn Error>> {
    let cases = [
        (110 * 60 - 1, String::new(), "1h49m of 2h worked</li>".to_owned()),
        (
            110 * 60,
            " data-planned=\"true\"".to_owned(),
            format!(
                "1h50m of 2h worked, planned: hands over at {} to {}</li>",
                moment("2026-12-02T12:10:00Z")?,
                to_agent("ann-codex-1")
            ),
        ),
        (
            120 * 60,
            " data-planned=\"true\"".to_owned(),
            format!(
                "2h of 2h worked, due now, hands over to {}</li>",
                to_agent("ann-codex-1")
            ),
        ),
    ];
    for (worked, marker, rest) in cases {
        let state = state(&[solo(&lead("waiting", worked, None))])?;

        let markup = render(&state)?;

        assert_eq!(
            row(&markup, LEAD)?,
            format!("{}{rest}", row_start(&marker)),
            "worked {worked} s"
        );
    }
    Ok(())
}

#[test]
fn a_running_lead_past_its_limit_is_due_now_to_the_next_agent() -> Result<(), Box<dyn Error>> {
    let state = state(&[solo(&lead("running", 0, Some("2026-12-02T09:59:00Z")))])?;

    let markup = render(&state)?;

    assert_eq!(
        row(&markup, LEAD)?,
        format!(
            "{}2h1m of 2h worked, due now, hands over to {}</li>",
            row_start(" data-planned=\"true\""),
            to_agent("ann-codex-1")
        )
    );
    Ok(())
}

#[test]
fn a_lead_past_its_limit_with_the_other_account_paused_is_due_now_with_no_free_agent() -> Result<(), Box<dyn Error>> {
    let mut state = state(&[solo(&lead("running", 0, Some("2026-12-02T09:59:00Z")))])?;
    state.record_account_pause(
        "work".parse()?,
        Some(AccountPause {
            until: "2026-12-02T13:00:00Z".parse()?,
            reason: Limit::RateLimit,
        }),
    );

    let markup = render(&state)?;

    assert_eq!(
        row(&markup, LEAD)?,
        format!(
            "{}2h1m of 2h worked, due now, no free agent</li>",
            row_start(" data-planned=\"true\"")
        )
    );
    Ok(())
}

#[test]
fn a_lead_past_its_limit_without_a_pull_request_is_due_now_with_no_agent_chosen_yet() -> Result<(), Box<dyn Error>> {
    let state = state(&[solo(&Lead {
        phase: IN_PROGRESS,
        ..lead("running", 0, Some("2026-12-02T09:59:00Z"))
    })])?;

    let markup = render(&state)?;

    assert_eq!(
        row(&markup, LEAD)?,
        format!(
            "{}2h1m of 2h worked, due now, no agent chosen yet</li>",
            row_start(" data-planned=\"true\"")
        )
    );
    Ok(())
}

#[test]
fn a_lead_near_its_limit_without_a_pull_request_plans_the_moment_with_no_agent_chosen_yet() -> Result<(), Box<dyn Error>>
{
    let state = state(&[solo(&Lead {
        phase: IN_PROGRESS,
        ..lead("waiting", 115 * 60, None)
    })])?;

    let markup = render(&state)?;

    assert_eq!(
        row(&markup, LEAD)?,
        format!(
            "{}1h55m of 2h worked, planned: hands over at {}, no agent chosen yet</li>",
            row_start(" data-planned=\"true\""),
            moment("2026-12-02T12:05:00Z")?
        )
    );
    Ok(())
}

#[test]
fn a_done_stopped_or_failed_lead_has_no_row() -> Result<(), Box<dyn Error>> {
    for status in ["done", "stopped", "failed"] {
        let state = state(&[solo(&lead(status, 115 * 60, None))])?;

        let markup = render(&state)?;

        assert_eq!(markup, "<p>No lead is working.</p>", "status {status}");
    }
    Ok(())
}

#[test]
fn a_held_account_leaves_no_free_agent_until_its_hold_ends() -> Result<(), Box<dyn Error>> {
    let cases = [
        ("2026-12-02T13:00:00Z", "planned: no free agent".to_owned()),
        (
            "2026-12-02T11:00:00Z",
            format!(
                "planned: hands over at {} to {}",
                moment("2026-12-02T12:05:00Z")?,
                to_agent("ann-codex-1")
            ),
        ),
    ];
    for (until, plan) in cases {
        let mut state = state(&[solo(&lead("waiting", 115 * 60, None))])?;
        state.record_account_hold("work".parse()?, Some(until.parse()?));

        let markup = render(&state)?;

        assert_eq!(
            row(&markup, LEAD)?,
            format!("{}1h55m of 2h worked, {plan}</li>", row_start(" data-planned=\"true\"")),
            "hold until {until}"
        );
    }
    Ok(())
}

#[test]
fn a_lead_whose_only_other_agent_runs_in_another_team_has_no_free_agent() -> Result<(), Box<dyn Error>> {
    let other = Lead {
        team: "team-20261202-110000-t2m2",
        task: "task-20261202-110000-q5w6",
        agent: "ann-codex-1",
        round: "round-20261202-110100-w8e9",
        run: "run-20261202-110000-w8e9",
        ..lead("running", 0, Some("2026-12-02T11:50:00Z"))
    };
    let state = state(&[solo(&lead("waiting", 115 * 60, None)), solo(&other)])?;

    let markup = render(&state)?;

    assert_eq!(
        row(&markup, LEAD)?,
        format!(
            "{}1h55m of 2h worked, planned: no free agent</li>",
            row_start(" data-planned=\"true\"")
        )
    );
    Ok(())
}

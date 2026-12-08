//! The teams pages against the fixture state of the team tests.

use std::str::FromStr;

use agent_core::ids::TeamId;
use agent_core::local_time::Zone;
use agent_core::state::State;
use agent_core::state::Timestamp;
use time::UtcOffset;

use super::{team_body, teams_body};
use super::{team_body_at, teams_body_at};

/// The state written before the splits: an open team with a waiting coordinator, a solo team with a closed round and
/// a question, and a stopped solo team whose round is closed.
const FIXTURE: &str = include_str!("../../tests/fixtures/state-teams.json");

const OPEN: &str = "team-20261111-193000-a1b2";
const WITH_QUESTION: &str = "team-20261111-194500-c3d4";
const STOPPED: &str = "team-20261111-200000-e5f6";

/// The fixture state, read as the daemon wrote it.
fn fixture() -> State {
    State::from_json(FIXTURE).expect("fixture is a valid state")
}

/// The list page of the fixture state.
fn list() -> String {
    teams_body(&fixture(), Zone::Utc)
}

/// The page of one team of the fixture state.
fn page(id: &str) -> String {
    let id = TeamId::from_str(id).expect("fixture team ID is valid");
    team_body(&fixture(), &id, Zone::Utc).expect("fixture team exists")
}

#[test]
fn the_list_puts_open_teams_first_and_closed_teams_last() {
    let body = list();
    let positions: Vec<usize> = [OPEN, WITH_QUESTION, STOPPED]
        .iter()
        .map(|id| body.find(&format!("data-team=\"{id}\"")).expect("each team has a row"))
        .collect();
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
}

#[test]
fn a_closed_team_is_marked_closed_and_an_open_one_is_not() {
    let body = list();
    assert!(body.contains(&format!("data-team=\"{OPEN}\" data-state=\"open\"")));
    assert!(body.contains(&format!("data-team=\"{STOPPED}\" data-state=\"open\"")));
}

#[test]
fn a_list_row_links_its_open_round_and_its_members() {
    let body = list();
    assert!(body.contains("href=\"/round/round-20261111-193900-p7w3\""));
    assert!(body.contains("href=\"/model/inv-opus\""));
    assert!(body.contains(&format!("href=\"/team/{OPEN}\"")));
}

#[test]
fn the_team_page_links_every_member_of_the_crew() {
    let state = fixture();
    let id = TeamId::from_str(OPEN).expect("fixture team ID is valid");
    let team = state.team(&id).expect("fixture team exists");
    let body = page(OPEN);
    for (_, member) in team.crew().roster() {
        let agent = member.agent().name();
        assert!(
            body.contains(&format!("href=\"/model/{agent}\"")),
            "member {agent} has no link"
        );
    }
}

#[test]
fn the_team_page_lists_items_with_status_and_rounds_with_their_pull_requests() {
    let body = page(OPEN);
    assert!(body.contains("data-item=\"1.2\""));
    assert!(body.contains("data-item=\"1.3\""));
    assert!(body.contains("PR #80"));
    assert!(body.contains("href=\"/round/round-20261111-193005-m4k2\""));
}

#[test]
fn an_unknown_team_has_no_page() {
    let id = TeamId::from_str("team-20261111-000000-zzzz").expect("well-formed ID");
    assert_eq!(team_body(&fixture(), &id, Zone::Utc), None);
}

#[test]
fn the_team_page_shows_the_plan_of_each_item() {
    let body = page(OPEN);
    assert!(body.contains("Do it."), "the plan of item 1.2 is missing");
}

/// The page clock of the time tests: the day after the fixture teams were created, at eight in the morning UTC.
fn next_day() -> Timestamp {
    moment("2026-11-12T08:00:00Z")
}

/// The page clock of a time test on the day the fixture teams were created, late in the evening UTC.
fn same_day() -> Timestamp {
    moment("2026-11-11T23:00:00Z")
}

/// A moment written in RFC 3339, as the state writes it.
fn moment(text: &str) -> Timestamp {
    text.parse().expect("test moment is RFC 3339")
}

/// The fixed zone of the time tests: UTC, so that the tests do not depend on the machine.
fn utc() -> Zone {
    Zone::Fixed(UtcOffset::UTC)
}

#[test]
fn a_team_created_on_an_earlier_day_shows_its_full_creation_time_in_the_list() {
    let body = teams_body_at(&fixture(), utc(), Some(next_day()));
    assert!(
        body.contains(">2026-11-11 19:30:00</td>"),
        "the creation time of the open team is missing"
    );
}

#[test]
fn a_team_created_today_shows_only_the_clock_in_the_list() {
    let body = teams_body_at(&fixture(), utc(), Some(same_day()));
    assert!(
        body.contains(">19:30:00</td>"),
        "the creation time of today is not the clock"
    );
    assert!(
        !body.contains("2026-11-11 19:30:00"),
        "a moment of today is shown in full"
    );
}

#[test]
fn the_team_page_shows_the_creation_time_by_the_same_rule() {
    let id = TeamId::from_str(OPEN).expect("fixture team ID is valid");
    let today = team_body_at(&fixture(), &id, utc(), Some(same_day())).expect("fixture team exists");
    assert!(
        today.contains("created 19:30:00,"),
        "the page does not show today's clock"
    );
    let earlier = team_body_at(&fixture(), &id, utc(), Some(next_day())).expect("fixture team exists");
    assert!(
        earlier.contains("created 2026-11-11 19:30:00,"),
        "the page does not show the full date"
    );
}

/// The state of the open team with round `c8k1` delivered by PR #82 (a round still open), as agent-core's fixture of
/// the same name writes it.
const DELIVERED: &str = include_str!("delivered.json");

/// The table row of `round` in a team page: from its `data-round` attribute to the end of the row.
fn round_row<'a>(body: &'a str, round: &str) -> &'a str {
    let start = body
        .find(&format!("data-round=\"{round}\""))
        .expect("the round has a row");
    let rest = body.get(start..).expect("a match starts on a character boundary");
    let end = rest.find("</tr>").expect("the row ends");
    rest.get(..end).expect("the row ends on a character boundary")
}

#[test]
fn a_round_shows_the_pull_request_that_delivers_it_and_local_only_without_one() {
    let state = State::from_json(DELIVERED).expect("fixture is a valid state");
    let id = TeamId::from_str(OPEN).expect("fixture team ID is valid");
    let body = team_body_at(&state, &id, utc(), Some(same_day())).expect("fixture team exists");
    assert!(round_row(&body, "round-20261111-194000-c8k1").contains("PR #82"));
    let stopped = TeamId::from_str(STOPPED).expect("fixture team ID is valid");
    let page = team_body_at(&state, &stopped, utc(), Some(same_day())).expect("fixture team exists");
    assert!(round_row(&page, "round-20261111-200000-q9z1").contains("local only"));
}

use std::num::NonZeroU32;

use agent_core::state::PrNumber;
use agent_runtime::github::RepoSlug;

use super::{PrFacts, team_body_with};

/// Five teams of the closed rule's cases with different creation times: two waiting open teams of one rank, a team
/// with a pending item, and two closed teams created at different moments.
const ORDERING: &str = include_str!("ordering.json");

const WAITING_OLD: &str = "team-20261120-100000-w001";
const WAITING_NEW: &str = "team-20261120-100500-w005";
const PENDING_ITEM: &str = "team-20261120-100300-n004";
const CLOSED_OLD: &str = "team-20261120-100100-d002";
const CLOSED_NEW: &str = "team-20261120-100200-l003";

/// The position of the row of team `id` in `body`.
fn row_position(body: &str, id: &str) -> usize {
    body.find(&format!("data-team=\"{id}\"")).expect("each team has a row")
}

#[test]
fn open_teams_come_before_closed_ones_and_the_newest_comes_first_in_a_group() {
    let state = State::from_json(ORDERING).expect("fixture is a valid state");
    let body = teams_body_at(&state, utc(), None);
    let order = [WAITING_NEW, WAITING_OLD, PENDING_ITEM, CLOSED_NEW, CLOSED_OLD];
    let positions: Vec<usize> = order.iter().map(|id| row_position(&body, id)).collect();
    assert!(
        positions.windows(2).all(|pair| pair[0] < pair[1]),
        "rows are not in the order {order:?}: {positions:?}"
    );
}

#[test]
fn a_closed_team_is_marked_closed_and_says_so_in_its_row() {
    let state = State::from_json(ORDERING).expect("fixture is a valid state");
    let body = teams_body_at(&state, utc(), None);
    assert!(body.contains(&format!("data-team=\"{CLOSED_OLD}\" data-state=\"closed\"")));
    let start = row_position(&body, CLOSED_OLD);
    let row = body.get(start..).expect("a match starts on a character boundary");
    let row = row
        .get(..row.find("</tr>").expect("the row ends"))
        .expect("a row ends on a boundary");
    assert!(
        row.contains(">closed</span>"),
        "the visible text of a closed row: {row}"
    );
    let open = body
        .get(row_position(&body, WAITING_OLD)..)
        .expect("a match starts on a character boundary");
    let open = open
        .get(..open.find("</tr>").expect("the row ends"))
        .expect("a row ends on a boundary");
    assert!(open.contains(">open</span>"), "the visible text of an open row: {open}");
}

#[test]
fn the_list_shows_the_newest_open_round_of_a_team() {
    let state = State::from_json(DELIVERED).expect("fixture is a valid state");
    let body = teams_body_at(&state, utc(), None);
    let start = row_position(&body, OPEN);
    let row = body.get(start..).expect("a match starts on a character boundary");
    let row = row
        .get(..row.find("</tr>").expect("the row ends"))
        .expect("a row ends on a boundary");
    assert!(
        row.contains("href=\"/round/round-20261111-194000-c8k1\""),
        "the newest open round is missing"
    );
    assert!(
        !row.contains("round-20261111-193900-p7w3"),
        "an older open round is shown"
    );
}

#[test]
fn a_round_shows_the_pull_request_of_its_item() {
    let body = page(OPEN);
    assert!(round_row(&body, "round-20261111-193005-m4k2").contains("PR #80"));
    assert!(round_row(&body, "round-20261111-193900-p7w3").contains("PR #82"));
}

/// The facts of a GitHub repository whose pull request `draft` is a draft, if any.
fn facts(draft: Option<u32>) -> PrFacts {
    let repo = RepoSlug::from_remote_url("git@github.com:example/project.git").expect("a GitHub remote");
    let drafts = draft.map(|number| PrNumber::new(NonZeroU32::new(number).expect("a pull request number is not 0")));
    PrFacts::new(Some(repo), drafts)
}

/// The page of the open team with the pull request facts `facts`.
fn page_with(facts: &PrFacts) -> String {
    let id = TeamId::from_str(OPEN).expect("fixture team ID is valid");
    team_body_with(&fixture(), &id, utc(), Some(same_day()), facts).expect("fixture team exists")
}

#[test]
fn a_pull_request_links_to_github_in_its_item_and_its_round() {
    let body = page_with(&facts(None));
    let link = "<a href=\"https://github.com/example/project/pull/82\">PR #82</a>";
    assert!(body.contains(link));
    assert!(round_row(&body, "round-20261111-193900-p7w3").contains(link));
    let item = body
        .get(body.find("data-item=\"1.3\"").expect("item 1.3 has a row")..)
        .expect("on a boundary");
    assert!(
        item.get(..item.find("</tr>").expect("the row ends"))
            .expect("on a boundary")
            .contains(link)
    );
    assert!(!body.contains("(draft)"));
}

#[test]
fn a_draft_pull_request_is_marked_in_its_item_and_its_round() {
    let body = page_with(&facts(Some(82)));
    assert!(round_row(&body, "round-20261111-193900-p7w3").contains("PR #82</a> (draft)"));
    assert!(body.contains("PR #82</a> (draft)"));
    assert!(!body.contains("PR #80</a> (draft)"));
}

#[test]
fn without_a_repository_a_pull_request_is_plain_text() {
    let body = page_with(&PrFacts::new(None, None));
    assert!(round_row(&body, "round-20261111-193900-p7w3").contains("PR #82"));
    assert!(!body.contains("github.com"));
}

#[test]
fn every_cell_has_its_label_for_the_card_layout() {
    let state = State::from_json(ORDERING).expect("fixture is a valid state");
    let list = teams_body_at(&state, utc(), None);
    let team = page(OPEN);
    for body in [&list, &team] {
        assert_eq!(body.matches("<td").count(), body.matches("<td data-label=\"").count());
    }
    for table in ["crew", "items", "round-list"] {
        assert!(
            team.contains(&format!("id=\"{table}\"><thead>")),
            "table {table} has no head"
        );
    }
}

#[test]
fn the_team_state_and_activity_share_one_mobile_card_value() {
    let body = list();
    let marker = "<td data-label=\"State\">";
    for cell in body.split(marker).skip(1) {
        let cell = cell.split("</td>").next().expect("a state cell");
        assert!(cell.starts_with("<div>"), "the state value needs one grid item: {cell}");
        assert!(cell.ends_with("</div>"), "both badges belong inside the value: {cell}");
        assert!(cell.contains("data-team-state="));
        assert!(cell.contains("data-activity="));
    }
    assert!(body.contains(marker));
}

#[test]
fn a_pull_request_link_and_its_draft_marker_share_one_mobile_card_value() {
    let body = page_with(&facts(Some(82)));
    let marker = "<td data-label=\"Pull request\">";
    let mut drafts = 0;
    for cell in body.split(marker).skip(1) {
        let cell = cell.split("</td>").next().expect("a pull request cell");
        if cell.contains("(draft)") {
            drafts += 1;
            assert!(cell.starts_with("<span>"), "the draft PR needs one grid item: {cell}");
            assert!(
                cell.ends_with("</span>"),
                "the draft marker belongs inside the value: {cell}"
            );
            assert!(cell.contains("PR #82</a> (draft)"));
        }
    }
    assert_eq!(drafts, 2, "the item and its round both show the draft PR");
}

/// Extracts the inner HTML of the `Items` cell in the row of `team_id`.
fn items_cell<'a>(body: &'a str, team_id: &str) -> &'a str {
    let start = row_position(body, team_id);
    let row = body.get(start..).expect("row starts on a boundary");
    let row = row
        .get(..row.find("</tr>").expect("the row ends"))
        .expect("row ends on a boundary");
    let marker = "<td data-label=\"Items\">";
    let after = row.split_once(marker).expect("row has an Items cell").1;
    after.split_once("</td>").expect("Items cell ends").0
}

#[test]
fn nonzero_item_counts_link_to_the_team_items_table_and_zero_counts_stay_plain_text() {
    let json = r#"{
      "schema_version": 12,
      "teams": [
        {
          "id": "team-20261120-120000-a1b2",
          "repo": "toy-repo",
          "created_at": "2026-11-11T20:00:00Z",
          "merge": "autopilot",
          "task_list": "Work.\n\n1. Stage\n[x] 1.1 First\n    One.\n[x] 1.2 Second\n    Two.\n[ ] 1.3 Third\n    Three.\n",
          "items": [
            { "id": "1.1", "phase": { "phase": "done", "completion": { "how": "listed" } } },
            { "id": "1.2", "phase": { "phase": "done", "completion": { "how": "listed" } } },
            { "id": "1.3", "phase": { "phase": "in_progress", "assignee": "codex-1", "branch": "agents/codex-1/item-1-3" } }
          ],
          "rounds": [
            {
              "id": "round-20261120-120100-a1b2",
              "item": "1.3",
              "opened_at": "2026-11-11T20:01:00Z",
              "state": { "status": "open" }
            }
          ],
          "crew": {
            "kind": "solo",
            "member": {
              "task": "task-20261120-120000-a1b2",
              "agent": { "tier": "normal", "name": "codex-1" },
              "status": "running",
              "runs": [],
              "questions": []
            }
          },
          "reviewers": []
        }
      ]
    }"#;
    let state = State::from_json(json).expect("fixture is a valid state");
    let body = teams_body_at(&state, utc(), None);
    let cell = items_cell(&body, "team-20261120-120000-a1b2");

    assert_eq!(
        cell,
        concat!(
            "<div>",
            "<span data-count=\"pending\"><span class=\"state\" data-state-word=\"pending\">pending</span> 0</span>",
            " · ",
            "<a href=\"/team/team-20261120-120000-a1b2#items\"><span data-count=\"in_progress\"><span class=\"state\" data-state-word=\"in_progress\">in_progress</span> 1</span></a>",
            " · ",
            "<span data-count=\"in_review\"><span class=\"state\" data-state-word=\"in_review\">in_review</span> 0</span>",
            " · ",
            "<span data-count=\"approved\"><span class=\"state\" data-state-word=\"approved\">approved</span> 0</span>",
            " · ",
            "<a href=\"/team/team-20261120-120000-a1b2#items\"><span data-count=\"done\"><span class=\"state\" data-state-word=\"done\">done</span> 2</span></a>",
            "</div>",
        )
    );
    assert_eq!(
        cell.matches("<a href=\"/team/team-20261120-120000-a1b2#items\">")
            .count(),
        2
    );
}

#[test]
fn a_team_without_items_has_no_links_in_its_items_cell() {
    let state = State::from_json(ORDERING).expect("fixture is a valid state");
    let body = teams_body_at(&state, utc(), None);
    let cell = items_cell(&body, WAITING_NEW);

    assert!(!cell.contains("<a"), "zero counts must not be wrapped in links: {cell}");
    assert_eq!(
        cell,
        concat!(
            "<div>",
            "<span data-count=\"pending\"><span class=\"state\" data-state-word=\"pending\">pending</span> 0</span>",
            " · ",
            "<span data-count=\"in_progress\"><span class=\"state\" data-state-word=\"in_progress\">in_progress</span> 0</span>",
            " · ",
            "<span data-count=\"in_review\"><span class=\"state\" data-state-word=\"in_review\">in_review</span> 0</span>",
            " · ",
            "<span data-count=\"approved\"><span class=\"state\" data-state-word=\"approved\">approved</span> 0</span>",
            " · ",
            "<span data-count=\"done\"><span class=\"state\" data-state-word=\"done\">done</span> 0</span>",
            "</div>",
        )
    );
}

/// Renders the open team after changing only this test's in-memory fixture.
fn item_number_page(change: impl FnOnce(&mut serde_json::Value)) -> String {
    let mut value: serde_json::Value = serde_json::from_str(FIXTURE).expect("valid JSON fixture");
    change(&mut value["teams"][0]);
    let state = State::from_json(&value.to_string()).expect("valid changed fixture");
    team_body(&state, &OPEN.parse().expect("valid team ID"), Zone::Utc).expect("team exists")
}

/// Extracts an item's number cell so links elsewhere on the page cannot satisfy its assertion.
fn item_number_cell<'a>(body: &'a str, id: &str) -> &'a str {
    let marker = format!("data-item=\"{id}\"");
    let row = body.split_once(&marker).expect("item has a row").1;
    let cell = row
        .split_once("<td data-label=\"Item\">")
        .expect("number cell exists")
        .1;
    cell.split_once("</td>").expect("number cell closes").0
}

#[test]
fn item_number_links_active_member_and_worker_tasks_before_rounds() {
    for (phase, agent, task) in [
        ("in_progress", "codex-1", "task-20261111-193002-k3x9"),
        ("fixing", "codex-1", "task-20261111-193002-k3x9"),
        ("in_progress", "worker-1", "task-20261111-193003-k3x9"),
        ("fixing", "worker-1", "task-20261111-193003-k3x9"),
    ] {
        let body = item_number_page(|team| {
            let pr = team["items"][1]["phase"]["completion"]["pr"].clone();
            team["items"][1]["phase"] = serde_json::json!({
                "phase": phase, "assignee": agent, "branch": "agents/test/item"
            });
            if phase == "fixing" {
                team["items"][1]["phase"]["pr"] = pr;
                team["items"][1]["fix_passes"] = team["items"][2]["fix_passes"].clone();
            }
            team["rounds"][0]["state"] = serde_json::json!({"status": "open"});
        });
        assert_eq!(
            item_number_cell(&body, "1.2"),
            format!("<a href=\"/task/{task}\">1.2</a>")
        );
    }
}

#[test]
fn item_number_in_review_links_the_newest_matching_round_by_opening_time() {
    let body = item_number_page(|team| {
        let mut newer = team["rounds"][1].clone();
        newer["id"] = serde_json::json!("round-20261111-195000-n3w4");
        newer["opened_at"] = serde_json::json!("2026-11-11T19:50:00Z");
        team["rounds"][1]["state"] = serde_json::json!({
            "status": "closed", "how": "abandoned", "at": "2026-11-11T19:49:00Z"
        });
        team["rounds"][1]["delivery"] = team["items"][2]["phase"]["pr"].clone();
        team["rounds"][1]["delivery_closed_at"] = serde_json::json!("2026-11-11T19:49:00Z");
        team["rounds"].as_array_mut().expect("rounds array").insert(0, newer);
    });
    assert_eq!(
        item_number_cell(&body, "1.3"),
        "<a href=\"/round/round-20261111-195000-n3w4\">1.3</a>"
    );
}

#[test]
fn item_number_with_no_eligible_assignee_uses_a_matching_round() {
    for agent in ["absent-agent", "inv-opus", "inv-codex"] {
        for phase in ["in_progress", "fixing"] {
            let body = item_number_page(|team| {
                let pr = team["items"][1]["phase"]["completion"]["pr"].clone();
                team["items"][1]["phase"] = serde_json::json!({
                    "phase": phase, "assignee": agent, "branch": "agents/test/item"
                });
                if phase == "fixing" {
                    team["items"][1]["phase"]["pr"] = pr;
                    team["items"][1]["fix_passes"] = team["items"][2]["fix_passes"].clone();
                }
                team["rounds"][0]["state"] = serde_json::json!({"status": "open"});
            });
            assert_eq!(
                item_number_cell(&body, "1.2"),
                "<a href=\"/round/round-20261111-193005-m4k2\">1.2</a>"
            );
        }
    }
}

#[test]
fn item_number_pending_without_rounds_is_plain_text() {
    assert_eq!(item_number_cell(&page(OPEN), "2.1"), "2.1");
}

#[test]
fn item_number_rows_have_unique_anchors_and_keep_their_status_attributes() {
    let body = page(OPEN);
    for (id, status) in [
        ("1.1", "done"),
        ("1.2", "done"),
        ("1.3", "in_review"),
        ("2.1", "pending"),
    ] {
        assert_eq!(body.matches(&format!("id=\"item-{id}\"")).count(), 1);
        assert_eq!(
            body.matches(&format!("data-item=\"{id}\" data-status=\"{status}\""))
                .count(),
            1
        );
    }
}

#[test]
fn item_number_completed_item_links_its_closed_round() {
    assert_eq!(
        item_number_cell(&page(OPEN), "1.2"),
        "<a href=\"/round/round-20261111-193005-m4k2\">1.2</a>"
    );
    assert_eq!(item_number_cell(&page(OPEN), "1.1"), "1.1");
}

/// A member of `task` for `agent` whose run `run` started at `started` and ended at `ended` when given; the member
/// then has `status`.
fn member_with_run(
    task: &str,
    agent: &str,
    run: &str,
    started: &str,
    ended: Option<&str>,
    status: agent_core::status::TaskStatus,
) -> agent_core::state::Member {
    use agent_core::state::{Member, Participant, RunEnd};
    use agent_core::status::TaskStatus;
    let mut member = Member::new(
        task.parse().expect("task id"),
        Participant::Normal(agent.parse().expect("agent name")),
    );
    member.transition(TaskStatus::Running).expect("first run");
    member
        .begin_run(run.parse().expect("run id"), started_at(started), None)
        .expect("the run starts");
    if let Some(ended) = ended {
        member
            .end_run(started_at(ended), RunEnd::Stopped)
            .expect("the run ends");
    }
    if status != TaskStatus::Running {
        member.transition(status).expect("member status");
    }
    member
}

/// The timestamp of a fixture of this module.
fn started_at(text: &str) -> Timestamp {
    Timestamp::from_str(text).expect("fixture timestamp")
}

/// A team whose crew is the members of `members`, the first one its coordinator, inserted into a new state.
fn state_with_crew(members: Vec<agent_core::state::Member>) -> (State, TeamId) {
    use agent_core::state::{Crew, MergeMode, TaskListText};
    let mut members = members.into_iter();
    let mut crew = Crew::solo(members.next().expect("a coordinator")).expect("solo crew");
    for member in members {
        crew.add_member(member).expect("member joins the crew");
    }
    let id: TeamId = "team-20261208-120000-aaaa".parse().expect("team id");
    let team = agent_core::state::Team::new(
        id.clone(),
        "example".parse().expect("repository"),
        started_at("2026-12-08T11:00:00Z"),
        MergeMode::NoMerge,
        TaskListText::new("Short desc: Crew\n\nWork.\n\n1. Work\n[ ] 1.1 Finish\n".into()).expect("task list"),
        crew,
    );
    let mut state = State::new();
    state.insert_team(team).expect("team inserted");
    (state, id)
}

#[test]
fn people_are_listed_running_first_then_by_the_end_of_their_last_run() {
    use agent_core::status::TaskStatus;
    let (state, id) = state_with_crew(vec![
        member_with_run(
            "task-20261208-120000-aaa1",
            "codex-1",
            "run-20261208-120001-aaa1",
            "2026-12-08T10:00:00Z",
            Some("2026-12-08T12:00:00Z"),
            TaskStatus::Waiting,
        ),
        member_with_run(
            "task-20261208-120000-bbb2",
            "codex-2",
            "run-20261208-120001-bbb2",
            "2026-12-08T09:00:00Z",
            None,
            TaskStatus::Running,
        ),
        member_with_run(
            "task-20261208-120000-ccc3",
            "codex-3",
            "run-20261208-120001-ccc3",
            "2026-12-08T08:00:00Z",
            Some("2026-12-08T11:00:00Z"),
            TaskStatus::Done,
        ),
        agent_core::state::Member::new(
            "task-20261208-120000-ddd4".parse().expect("task id"),
            agent_core::state::Participant::Normal("codex-4".parse().expect("agent name")),
        ),
    ]);
    let body = team_body(&state, &id, Zone::Utc).expect("team shown");
    let crew = body.split_once("id=\"crew\"").expect("crew table shown").1;
    let order = ["codex-2", "codex-1", "codex-3", "codex-4"];
    let positions: Vec<usize> = order
        .iter()
        .map(|agent| {
            crew.find(&format!("data-member=\"{agent}\""))
                .expect("person row shown")
        })
        .collect();
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]), "{body}");
}

#[test]
fn every_person_row_carries_its_role_in_data_role() {
    let state = fixture();
    let id = TeamId::from_str(OPEN).expect("fixture team ID is valid");
    let team = state.team(&id).expect("fixture team exists");
    let body = page(OPEN);
    for (role, member) in team.crew().roster() {
        let name = member.agent().name();
        let expected = format!("data-member=\"{name}\" data-role=\"{}\">", role.as_str());
        assert!(body.contains(&expected), "{body}");
    }
}

/// A member of `task` for `participant` whose one run `run` started at `started` and ended at `ended`, if it did; the
/// member then has `status`.
fn person_with_run(
    participant: agent_core::state::Participant,
    task: &str,
    run: &str,
    started: &str,
    ended: Option<&str>,
    status: agent_core::status::TaskStatus,
) -> agent_core::state::Member {
    use agent_core::status::TaskStatus;
    let mut member = agent_core::state::Member::new(task.parse().expect("task id"), participant);
    member.transition(TaskStatus::Running).expect("first run");
    member
        .begin_run(run.parse().expect("run id"), started_at(started), None)
        .expect("the run starts");
    if let Some(ended) = ended {
        member
            .end_run(started_at(ended), agent_core::state::RunEnd::Stopped)
            .expect("the run ends");
    }
    if status != TaskStatus::Running {
        member.transition(status).expect("member status");
    }
    member
}

#[test]
fn every_kind_of_person_is_listed_in_the_order_of_its_task_and_carries_its_role() {
    use agent_core::state::{Crew, MergeMode, Participant, TaskListText, TeamMembers};
    use agent_core::status::TaskStatus;
    let coordinator = person_with_run(
        Participant::Normal("codex-1".parse().expect("agent name")),
        "task-20261208-120000-aaa1",
        "run-20261208-120001-aaa1",
        "2026-12-08T10:00:00Z",
        Some("2026-12-08T12:00:00Z"),
        TaskStatus::Waiting,
    );
    let member = person_with_run(
        Participant::Normal("codex-2".parse().expect("agent name")),
        "task-20261208-120000-bbb2",
        "run-20261208-120001-bbb2",
        "2026-12-08T08:00:00Z",
        Some("2026-12-08T11:00:00Z"),
        TaskStatus::Done,
    );
    let worker = person_with_run(
        Participant::Worker("codex-w".parse().expect("agent name")),
        "task-20261208-120000-ddd4",
        "run-20261208-120001-ddd4",
        "2026-12-08T09:00:00Z",
        None,
        TaskStatus::Running,
    );
    let reviewer = person_with_run(
        Participant::Investigator("inv-codex".parse().expect("investigator name")),
        "task-20261208-120000-eee5",
        "run-20261208-120001-eee5",
        "2026-12-08T10:30:00Z",
        Some("2026-12-08T11:30:00Z"),
        TaskStatus::Done,
    );
    let crew = Crew::team(TeamMembers {
        coordinator,
        members: vec![member],
        workers: vec![worker],
    })
    .expect("crew");
    let id: TeamId = "team-20261208-120000-aaaa".parse().expect("team id");
    let team = agent_core::state::Team::new(
        id.clone(),
        "example".parse().expect("repository"),
        started_at("2026-12-08T11:00:00Z"),
        MergeMode::NoMerge,
        TaskListText::new("Short desc: Crew\n\nWork.\n\n1. Work\n[ ] 1.1 Finish\n".into()).expect("task list"),
        crew,
    );
    let mut state = State::new();
    state.insert_team(team).expect("team inserted");
    state.add_reviewer(&id, reviewer).expect("reviewer added");
    let body = team_body(&state, &id, Zone::Utc).expect("team shown");
    let crew = body.split_once("id=\"crew\"").expect("crew table shown").1;
    let order = ["codex-w", "codex-1", "inv-codex", "codex-2"];
    let positions: Vec<usize> = order
        .iter()
        .map(|agent| {
            crew.find(&format!("data-member=\"{agent}\""))
                .expect("person row shown")
        })
        .collect();
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]), "{body}");
    assert!(crew.contains("data-member=\"codex-w\" data-role=\"worker\">"), "{body}");
    assert!(
        crew.contains("data-member=\"inv-codex\" data-role=\"reviewer\">"),
        "{body}"
    );
}

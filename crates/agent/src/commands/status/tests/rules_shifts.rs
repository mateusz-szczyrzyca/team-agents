//! `agent status` shows each lead task's shift limit from its repository's rules.

use std::collections::BTreeMap;

use agent_core::config::AbsolutePath;
use agent_core::ids::TaskId;
use agent_core::protocol::TeamSummary;
use agent_core::state::{Crew, Member, MergeMode, Participant, State, TaskListText, Team, Timestamp};
use agent_runtime::settings::Settings;
use agent_runtime::store::Home;
use time::OffsetDateTime;

use super::shifts;

/// A solo team in repository `repo`, whose lead task is `task`.
fn solo_team(team: &str, repo: &str, task: &str) -> Team {
    let member = Member::new(
        task.parse().unwrap(),
        Participant::Normal("ann-claude-1".parse().unwrap()),
    );
    Team::new(
        team.parse().unwrap(),
        repo.parse().unwrap(),
        "2026-12-02T10:00:00Z".parse::<Timestamp>().unwrap(),
        MergeMode::Autopilot,
        TaskListText::new("1. First feature\n[ ] 1.2 The next item\n    Do it.\n".to_owned()).unwrap(),
        Crew::solo(member).unwrap(),
    )
}

/// Inserts `lead_worked_secs` for the member of `target`.
fn record_worked(value: &mut serde_json::Value, target: &TaskId, worked: u64) {
    match value {
        serde_json::Value::Object(object) => {
            if object.contains_key("agent")
                && object.get("task").and_then(serde_json::Value::as_str) == Some(target.as_str())
            {
                object.insert("lead_worked_secs".into(), worked.into());
            }
            for child in object.values_mut() {
                record_worked(child, target, worked);
            }
        }
        serde_json::Value::Array(values) => {
            for child in values {
                record_worked(child, target, worked);
            }
        }
        _ => {}
    }
}

#[tokio::test]
async fn status_shows_each_leads_shift_limit_from_its_repository_rules() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap());
    std::fs::write(
        home.config_file(),
        "[limits]\nlead_shift_minutes = 240\n\
         [agents.ann-claude-1]\ncli = \"claude\"\n\
         [tiers]\nnormal = [\"ann-claude-1\"]\n\
         [repos.a]\nbase_branch = \"main\"\ngate = [\"true\"]\n\
         [repos.b]\nbase_branch = \"main\"\ngate = [\"true\"]\n",
    )
    .unwrap();
    std::fs::create_dir_all(home.rules_dir()).unwrap();
    std::fs::write(home.rules_dir().join("a.toml"), "[limits]\nlead_shift_minutes = 120\n").unwrap();
    let task_a: TaskId = "task-20261202-100000-k3x9".parse().unwrap();
    let task_b: TaskId = "task-20261202-100001-k3y8".parse().unwrap();
    let mut state = State::new();
    state
        .insert_team(solo_team("team-20261202-100000-t1m1", "a", task_a.as_str()))
        .unwrap();
    state
        .insert_team(solo_team("team-20261202-100001-t2m2", "b", task_b.as_str()))
        .unwrap();
    let mut json: serde_json::Value = serde_json::from_str(&state.to_json().unwrap()).unwrap();
    record_worked(&mut json, &task_a, 130 * 60);
    record_worked(&mut json, &task_b, 130 * 60);
    let state = State::from_json(&json.to_string()).unwrap();
    let teams: Vec<TeamSummary> = state.teams().iter().map(TeamSummary::from).collect();
    let now = Timestamp::from_utc(OffsetDateTime::from_unix_timestamp(1_700_000_000).unwrap().into()).unwrap();
    let settings = Settings::load(&home).await.unwrap();

    let shifts_map = shifts(&settings.config, &state, now, &teams);

    let expected: BTreeMap<TaskId, String> = [
        (task_a, "shift: 2h10m of 2h worked".to_owned()),
        (task_b, "shift: 2h10m of 4h worked".to_owned()),
    ]
    .into_iter()
    .collect();
    assert_eq!(shifts_map, expected);
}

#[tokio::test]
async fn status_omits_a_lead_whose_repository_disables_shifts() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap());
    std::fs::write(
        home.config_file(),
        "[limits]\nlead_shift_minutes = 240\n\
         [agents.ann-claude-1]\ncli = \"claude\"\n\
         [tiers]\nnormal = [\"ann-claude-1\"]\n\
         [repos.a]\nbase_branch = \"main\"\ngate = [\"true\"]\n\
         [repos.b]\nbase_branch = \"main\"\ngate = [\"true\"]\n",
    )
    .unwrap();
    std::fs::create_dir_all(home.rules_dir()).unwrap();
    std::fs::write(home.rules_dir().join("a.toml"), "[limits]\nlead_shift_minutes = 0\n").unwrap();
    let task_a: TaskId = "task-20261202-100000-k3x9".parse().unwrap();
    let task_b: TaskId = "task-20261202-100001-k3y8".parse().unwrap();
    let mut state = State::new();
    state
        .insert_team(solo_team("team-20261202-100000-t1m1", "a", task_a.as_str()))
        .unwrap();
    state
        .insert_team(solo_team("team-20261202-100001-t2m2", "b", task_b.as_str()))
        .unwrap();
    let mut json: serde_json::Value = serde_json::from_str(&state.to_json().unwrap()).unwrap();
    record_worked(&mut json, &task_a, 130 * 60);
    record_worked(&mut json, &task_b, 130 * 60);
    let state = State::from_json(&json.to_string()).unwrap();
    let teams: Vec<TeamSummary> = state.teams().iter().map(TeamSummary::from).collect();
    let now = Timestamp::from_utc(OffsetDateTime::from_unix_timestamp(1_700_000_000).unwrap().into()).unwrap();
    let settings = Settings::load(&home).await.unwrap();

    let shifts_map = shifts(&settings.config, &state, now, &teams);

    let expected: BTreeMap<TaskId, String> = [(task_b, "shift: 2h10m of 4h worked".to_owned())].into_iter().collect();
    assert_eq!(shifts_map, expected);
}

// Rule: the activity reads keep each repository's own shift limit for the status, though they read no secrets.
#[tokio::test]
async fn activity_reads_preserve_repository_shift_limits() {
    use agent_core::local_time::Zone;
    use agent_runtime::clock::SharedClock;
    use time::UtcOffset;

    use super::Activity;
    use crate::testing::ManualClock;

    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap());
    std::fs::write(
        home.config_file(),
        "[limits]\nlead_shift_minutes = 240\n\
         [agents.ann-claude-1]\ncli = \"claude\"\n\
         [tiers]\nnormal = [\"ann-claude-1\"]\n\
         [repos.a]\nbase_branch = \"main\"\ngate = [\"true\"]\n\
         [repos.b]\nbase_branch = \"main\"\ngate = [\"true\"]\n",
    )
    .unwrap();
    std::fs::create_dir_all(home.rules_dir()).unwrap();
    std::fs::write(home.rules_dir().join("a.toml"), "[limits]\nlead_shift_minutes = 120\n").unwrap();
    let task_a: TaskId = "task-20261202-100000-k3x9".parse().unwrap();
    let task_b: TaskId = "task-20261202-100001-k3y8".parse().unwrap();
    let mut state = State::new();
    state
        .insert_team(solo_team("team-20261202-100000-t1m1", "a", task_a.as_str()))
        .unwrap();
    state
        .insert_team(solo_team("team-20261202-100001-t2m2", "b", task_b.as_str()))
        .unwrap();
    let mut json: serde_json::Value = serde_json::from_str(&state.to_json().unwrap()).unwrap();
    record_worked(&mut json, &task_a, 130 * 60);
    record_worked(&mut json, &task_b, 130 * 60);
    let state = State::from_json(&json.to_string()).unwrap();
    std::fs::write(home.state_file(), state.to_json().unwrap()).unwrap();
    let teams: Vec<TeamSummary> = state.teams().iter().map(TeamSummary::from).collect();
    let now: Timestamp = "2026-12-02T12:10:00Z".parse().unwrap();
    let mut activity = Activity::new(home, Zone::Fixed(UtcOffset::UTC));
    activity.clock = SharedClock::new(ManualClock::new(now));

    let reads = activity.reads(&teams).await.unwrap();

    let expected: BTreeMap<TaskId, String> = [
        (task_a, "shift: 2h10m of 2h worked".to_owned()),
        (task_b, "shift: 2h10m of 4h worked".to_owned()),
    ]
    .into_iter()
    .collect();
    assert_eq!(reads.shifts, expected);
}

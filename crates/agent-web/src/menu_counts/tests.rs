use agent_core::state::State;

use super::*;

/// Parses a state JSON fixture for unit tests.
fn state_from(json: &str) -> State {
    State::from_json(json).expect("fixture JSON is valid state")
}

/// Fixture with two open teams (sharing one running agent, plus a worker and a stopped member) and one closed team
/// (whose running reviewer and open round must not be counted).
const MIXED_TEAMS_FIXTURE: &str = r#"{
            "schema_version": 12,
            "teams": [
                {
                    "id": "team-20261202-100000-open",
                    "repo": "toy",
                    "created_at": "2026-12-02T10:00:00Z",
                    "merge": "autopilot",
                    "task_list": "1. Work\n[ ] 1.1 First\n    Done.\n[ ] 1.2 Item\n    Do it.\n",
                    "items": [
                        {"id": "1.1", "phase": {"phase": "done", "completion": {"how": "merged", "at": "2026-12-02T10:00:50Z", "pr": {"number": 4, "branch": "agents/ann/first", "opened_at": "2026-12-02T10:00:35Z"}}}},
                        {"id": "1.2", "phase": {"phase": "in_progress", "assignee": "ann-claude-1", "branch": "agents/ann-claude-1/item-1-2"}}
                    ],
                    "rounds": [
                        {"id": "round-20261202-100100-r001", "item": "1.2", "opened_at": "2026-12-02T10:01:00Z", "state": {"status": "open"}},
                        {"id": "round-20261202-100030-r000", "item": "1.1", "opened_at": "2026-12-02T10:00:30Z", "state": {"status": "closed", "at": "2026-12-02T10:00:50Z", "how": "merged"}}
                    ],
                    "reviewers": [],
                    "crew": {
                        "kind": "team",
                        "coordinator": {
                            "task": "task-20261202-100001-c001",
                            "agent": {"tier": "normal", "name": "ann-claude-1"},
                            "status": "running",
                            "lead_worked_secs": 0,
                            "runs": [],
                            "questions": []
                        },
                        "members": [
                            {
                                "task": "task-20261202-100003-m002",
                                "agent": {"tier": "normal", "name": "ann-gemini-1"},
                                "status": "stopped",
                                "lead_worked_secs": 0,
                                "runs": [],
                                "questions": []
                            }
                        ],
                        "workers": [
                            {
                                "task": "task-20261202-100004-w001",
                                "agent": {"tier": "worker", "name": "ann-codex-1"},
                                "status": "running",
                                "lead_worked_secs": 0,
                                "runs": [],
                                "questions": []
                            }
                        ]
                    }
                },
                {
                    "id": "team-20261202-103000-opn2",
                    "repo": "toy",
                    "created_at": "2026-12-02T10:30:00Z",
                    "merge": "autopilot",
                    "task_list": "1. Second\n[ ] 1.1 Solo\n    Run.\n",
                    "items": [
                        {"id": "1.1", "phase": {"phase": "in_progress", "assignee": "ann-claude-1", "branch": "agents/ann-claude-1/solo"}}
                    ],
                    "rounds": [
                        {"id": "round-20261202-103100-r004", "item": "1.1", "opened_at": "2026-12-02T10:31:00Z", "state": {"status": "open"}}
                    ],
                    "reviewers": [],
                    "crew": {
                        "kind": "solo",
                        "member": {
                            "task": "task-20261202-103001-s002",
                            "agent": {"tier": "normal", "name": "ann-claude-1"},
                            "status": "running",
                            "lead_worked_secs": 0,
                            "runs": [],
                            "questions": []
                        }
                    }
                },
                {
                    "id": "team-20261202-090000-clos",
                    "repo": "toy",
                    "created_at": "2026-12-02T09:00:00Z",
                    "merge": "autopilot",
                    "task_list": "1. Old\n[ ] 1.1 Done\n    Finished.\n",
                    "items": [
                        {"id": "1.1", "phase": {"phase": "done", "completion": {"how": "merged", "at": "2026-12-02T09:30:00Z", "pr": {"number": 5, "branch": "agents/ann/done", "opened_at": "2026-12-02T09:10:00Z"}}}}
                    ],
                    "rounds": [
                        {"id": "round-20261202-090100-r002", "item": "1.1", "opened_at": "2026-12-02T09:01:00Z", "state": {"status": "open"}}
                    ],
                    "reviewers": [
                        {
                            "task": "task-20261202-090009-rev1",
                            "agent": {"tier": "investigator", "name": "rev-agent-1"},
                            "status": "running",
                            "lead_worked_secs": 0,
                            "runs": [],
                            "questions": []
                        }
                    ],
                    "crew": {
                        "kind": "solo",
                        "member": {
                            "task": "task-20261202-090001-s001",
                            "agent": {"tier": "normal", "name": "ann-old-1"},
                            "status": "done",
                            "lead_worked_secs": 0,
                            "runs": [],
                            "questions": []
                        }
                    }
                }
            ]
        }"#;

#[test]
fn counts_open_team_running_tasks_distinct_models_open_rounds_and_ignores_closed_team() {
    let state = state_from(MIXED_TEAMS_FIXTURE);

    let counts = menu_counts(&state, 2);

    assert_eq!(
        counts,
        MenuCounts {
            teams: 2,
            tasks: 3,
            rounds: 2,
            models: 2,
            worktrees: 3,
            instances: 2,
        }
    );
}

#[test]
fn open_team_with_only_waiting_tasks_counts_zero_running_teams_and_tasks() {
    let state = state_from(
        r#"{
            "schema_version": 12,
            "teams": [
                {
                    "id": "team-20261202-110000-wait",
                    "repo": "toy",
                    "created_at": "2026-12-02T11:00:00Z",
                    "merge": "autopilot",
                    "task_list": "1. Wait\n[ ] 1.1 Item\n    Wait.\n",
                    "items": [
                        {"id": "1.1", "phase": {"phase": "in_progress", "assignee": "ann-claude-1", "branch": "agents/ann-claude-1/item-1-1"}}
                    ],
                    "rounds": [
                        {"id": "round-20261202-110100-r003", "item": "1.1", "opened_at": "2026-12-02T11:01:00Z", "state": {"status": "open"}}
                    ],
                    "reviewers": [],
                    "crew": {
                        "kind": "solo",
                        "member": {
                            "task": "task-20261202-110001-s001",
                            "agent": {"tier": "normal", "name": "ann-claude-1"},
                            "status": "waiting",
                            "lead_worked_secs": 0,
                            "runs": [],
                            "questions": []
                        }
                    }
                }
            ]
        }"#,
    );

    assert_eq!(
        menu_counts(&state, 1),
        MenuCounts {
            teams: 0,
            tasks: 0,
            rounds: 1,
            models: 0,
            worktrees: 0,
            instances: 1,
        }
    );
}

#[test]
fn badge_markup_renders_visible_count_and_hidden_zero() {
    let visible = badge_markup(CountPage::Tasks, 3);
    assert_eq!(
        visible.as_str(),
        "<span class=\"count-badge\" id=\"count-tasks\" data-count=\"3\" hx-get=\"/fragment/count/tasks\" hx-trigger=\"load, sse:state\" hx-swap=\"outerHTML\">3</span>"
    );

    let hidden = badge_markup(CountPage::Rounds, 0);
    assert_eq!(
        hidden.as_str(),
        "<span class=\"count-badge\" id=\"count-rounds\" data-count=\"0\" hidden hx-get=\"/fragment/count/rounds\" hx-trigger=\"load, sse:state\" hx-swap=\"outerHTML\"></span>"
    );
}

#[test]
fn count_page_parses_all_six_segments_menu_paths_and_reads_counts() {
    let counts = MenuCounts {
        teams: 1,
        tasks: 2,
        rounds: 3,
        models: 4,
        worktrees: 5,
        instances: 6,
    };
    for (segment, path, expected, value) in [
        ("teams", "/teams", CountPage::Teams, 1),
        ("tasks", "/tasks", CountPage::Tasks, 2),
        ("rounds", "/rounds", CountPage::Rounds, 3),
        ("models", "/models", CountPage::Models, 4),
        ("worktrees", "/worktrees", CountPage::Worktrees, 5),
        ("instances", "/instances", CountPage::Instances, 6),
    ] {
        assert_eq!(CountPage::from_segment(segment), Some(expected));
        assert_eq!(CountPage::from_menu_path(path), Some(expected));
        assert_eq!(expected.segment(), segment);
        assert_eq!(expected.count(&counts), value);
    }
    assert_eq!(CountPage::from_segment("questions"), None);
    assert_eq!(CountPage::from_segment("unknown"), None);
    assert_eq!(CountPage::from_menu_path("/"), None);
    assert_eq!(CountPage::from_menu_path("/questions"), None);
    assert_eq!(CountPage::from_menu_path("/info"), None);
}

use agent_core::state::State;

use super::*;
use crate::menu_counts::menu_counts;

/// Parses a state JSON fixture for unit tests.
fn state_from(json: &str) -> State {
    State::from_json(json).expect("fixture JSON is valid state")
}

/// Item 8.1's fixture, as in `menu_counts/tests.rs`: two open teams (one with two rounds, one open; a running
/// coordinator, a stopped member and a running worker; the other solo and running) and one closed team (whose running
/// reviewer and open round count in no gauge).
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

/// The gauge of `page` with `value` on a known `scale`.
fn known(page: GaugePage, value: usize, scale: usize) -> Gauge {
    Gauge {
        page,
        value,
        scale: Scale::Known(scale),
    }
}

/// The markup of each gauge of `section`, in order: the text from one `<a class="gauge"` to the next.
fn gauge_parts(section: &str) -> Vec<String> {
    section
        .split("<a class=\"gauge\"")
        .skip(1)
        .map(|part| format!("<a class=\"gauge\"{part}"))
        .collect()
}

#[test]
fn arc_path_draws_from_the_left_end_clockwise_and_clamps_the_fraction() {
    let cases = [
        (0.0, "M 10 60"),
        (0.5, "M 10 60 A 50 50 0 0 1 60.00 10.00"),
        (1.0, "M 10 60 A 50 50 0 0 1 110.00 60.00"),
        (-0.25, "M 10 60"),
        (1.75, "M 10 60 A 50 50 0 0 1 110.00 60.00"),
        (f64::NAN, "M 10 60"),
    ];

    for (fraction, expected) in cases {
        assert_eq!(arc_path(fraction), expected, "fraction {fraction}");
    }
}

#[test]
fn each_gauge_value_is_the_menu_count_of_its_page() {
    let state = state_from(MIXED_TEAMS_FIXTURE);
    let counts = menu_counts(&state, 1);

    let gauges = gauges(&state, Scale::Known(9));

    let values: Vec<(GaugePage, usize)> = gauges.iter().map(|gauge| (gauge.page, gauge.value)).collect();
    let expected: Vec<(GaugePage, usize)> = GaugePage::ALL
        .iter()
        .map(|page| (*page, page.count_page().count(&counts)))
        .collect();
    assert_eq!(values, expected);
}

#[test]
fn scales_count_the_open_teams_their_rounds_tasks_and_worktrees_and_the_configured_models() {
    let state = state_from(MIXED_TEAMS_FIXTURE);

    let gauges = gauges(&state, Scale::Known(5));

    assert_eq!(
        gauges,
        [
            known(GaugePage::Rounds, 2, 3),
            known(GaugePage::Teams, 2, 2),
            known(GaugePage::Tasks, 3, 4),
            known(GaugePage::Models, 2, 5),
            known(GaugePage::Worktrees, 3, 4),
        ]
    );
}

#[test]
fn a_scale_below_the_value_is_raised_to_the_value() {
    let state = state_from(MIXED_TEAMS_FIXTURE);

    let gauges = gauges(&state, Scale::Known(1));

    assert_eq!(gauges.get(3), Some(&known(GaugePage::Models, 2, 2)));
}

#[test]
fn an_unknown_models_scale_stays_unknown() {
    let state = state_from(MIXED_TEAMS_FIXTURE);
    let unknown = Scale::Unknown {
        reason: "there is no agents.toml",
    };

    let gauges = gauges(&state, unknown);

    assert_eq!(
        gauges.get(3),
        Some(&Gauge {
            page: GaugePage::Models,
            value: 2,
            scale: unknown,
        })
    );
}

#[test]
fn an_empty_state_has_five_empty_gauges() {
    let state = state_from(r#"{"schema_version": 12, "teams": []}"#);

    let gauges = gauges(&state, Scale::Known(0));

    assert_eq!(gauges, GaugePage::ALL.map(|page| known(page, 0, 0)));
}

#[test]
fn the_section_refreshes_itself_and_links_five_gauges_in_order() {
    let state = state_from(MIXED_TEAMS_FIXTURE);

    let section = markup(&gauges(&state, Scale::Known(5))).into_string();

    assert!(
        section.starts_with(
            "<section id=\"gauges\" hx-get=\"/fragment/gauges\" hx-trigger=\"sse:state\" hx-swap=\"outerHTML\">"
        ),
        "{section}"
    );
    assert!(section.ends_with("</section>"), "{section}");
    let heads: Vec<String> = gauge_parts(&section)
        .iter()
        .map(|part| part.split_inclusive('>').next().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(
        heads,
        [
            "<a class=\"gauge\" href=\"/rounds\" data-gauge=\"rounds\" data-value=\"2\" data-max=\"3\">",
            "<a class=\"gauge\" href=\"/teams\" data-gauge=\"teams\" data-value=\"2\" data-max=\"2\">",
            "<a class=\"gauge\" href=\"/tasks\" data-gauge=\"tasks\" data-value=\"3\" data-max=\"4\">",
            "<a class=\"gauge\" href=\"/models\" data-gauge=\"models\" data-value=\"2\" data-max=\"5\">",
            "<a class=\"gauge\" href=\"/worktrees\" data-gauge=\"worktrees\" data-value=\"3\" data-max=\"4\">",
        ]
    );
}

#[test]
fn a_gauge_draws_its_track_arc_needle_value_label_and_scale() {
    let half = [
        known(GaugePage::Rounds, 0, 0),
        known(GaugePage::Teams, 1, 2),
        known(GaugePage::Tasks, 4, 4),
        known(GaugePage::Models, 0, 3),
        known(GaugePage::Worktrees, 0, 0),
    ];

    let section = markup(&half).into_string();

    let parts = gauge_parts(&section);
    let teams = parts.get(1).expect("the teams gauge");
    for expected in [
        "<svg class=\"gauge-dial\" viewBox=\"0 0 120 100\" role=\"img\" aria-label=\"Teams: 1 of 2\">",
        "<path class=\"gauge-track\" d=\"M 10 60 A 50 50 0 0 1 110 60\"></path>",
        "<path class=\"gauge-arc\" d=\"M 10 60 A 50 50 0 0 1 60.00 10.00\"></path>",
        "<line class=\"gauge-needle\" x1=\"60\" y1=\"60\" x2=\"60.00\" y2=\"18.00\"></line>",
        "<text class=\"gauge-value\" x=\"60\" y=\"92\" text-anchor=\"middle\">1</text>",
        "</svg><span class=\"gauge-label\">Teams</span><span class=\"gauge-scale\">1 of 2</span></a>",
    ] {
        assert!(teams.contains(expected), "missing {expected} in {teams}");
    }
    let tasks = parts.get(2).expect("the tasks gauge");
    assert!(tasks.contains("d=\"M 10 60 A 50 50 0 0 1 110.00 60.00\""), "{tasks}");
    assert!(tasks.contains("x2=\"102.00\" y2=\"60.00\""), "{tasks}");
    for empty in [parts.first(), parts.get(3), parts.get(4)] {
        let empty = empty.expect("an empty gauge");
        assert!(
            empty.contains("<path class=\"gauge-arc\" d=\"M 10 60\"></path>"),
            "{empty}"
        );
        assert!(empty.contains("x2=\"18.00\" y2=\"60.00\""), "{empty}");
    }
}

#[test]
fn an_unknown_scale_is_shown_as_a_question_mark_with_its_reason() {
    let gauges = [
        known(GaugePage::Rounds, 0, 0),
        known(GaugePage::Teams, 0, 0),
        known(GaugePage::Tasks, 0, 0),
        Gauge {
            page: GaugePage::Models,
            value: 2,
            scale: Scale::Unknown {
                reason: "there is no agents.toml",
            },
        },
        known(GaugePage::Worktrees, 0, 0),
    ];

    let section = markup(&gauges).into_string();

    let parts = gauge_parts(&section);
    let models = parts.get(3).expect("the models gauge");
    for expected in [
        "<a class=\"gauge\" href=\"/models\" data-gauge=\"models\" data-value=\"2\" data-max=\"unknown\" title=\"the scale is not known: there is no agents.toml\">",
        "<path class=\"gauge-arc\" d=\"M 10 60\"></path>",
        "<span class=\"gauge-scale\">2 of ?</span>",
    ] {
        assert!(models.contains(expected), "missing {expected} in {models}");
    }
}

#[test]
fn a_count_too_large_for_the_arc_still_fills_it() {
    let cases = [
        (usize::MAX, Scale::Known(usize::MAX), arc_path(1.0)),
        (1, Scale::Known(2), arc_path(0.5)),
        (0, Scale::Known(0), arc_path(0.0)),
        (3, Scale::Unknown { reason: "x" }, arc_path(0.0)),
    ];

    for (value, scale, expected) in cases {
        assert_eq!(arc_path(fraction(value, scale)), expected, "{value} of {scale:?}");
    }
}

/// One open solo team with a running member and a stopped reviewer: the reviewer is a task of the open team but not
/// a running one.
const OPEN_TEAM_WITH_REVIEWER_FIXTURE: &str = r#"{
            "schema_version": 12,
            "teams": [
                {
                    "id": "team-20261202-110000-revw",
                    "repo": "toy",
                    "created_at": "2026-12-02T11:00:00Z",
                    "merge": "autopilot",
                    "task_list": "1. Review\n[ ] 1.1 Solo\n    Run.\n",
                    "items": [
                        {"id": "1.1", "phase": {"phase": "in_progress", "assignee": "ann-claude-1", "branch": "agents/ann-claude-1/solo"}}
                    ],
                    "rounds": [
                        {"id": "round-20261202-110100-r005", "item": "1.1", "opened_at": "2026-12-02T11:01:00Z", "state": {"status": "open"}}
                    ],
                    "reviewers": [
                        {
                            "task": "task-20261202-110009-rev2",
                            "agent": {"tier": "investigator", "name": "rev-agent-2"},
                            "status": "stopped",
                            "lead_worked_secs": 0,
                            "runs": [],
                            "questions": []
                        }
                    ],
                    "crew": {
                        "kind": "solo",
                        "member": {
                            "task": "task-20261202-110001-s003",
                            "agent": {"tier": "normal", "name": "ann-claude-1"},
                            "status": "running",
                            "lead_worked_secs": 0,
                            "runs": [],
                            "questions": []
                        }
                    }
                }
            ]
        }"#;

#[test]
fn a_stopped_reviewer_of_an_open_team_raises_the_tasks_scale_but_not_its_value() {
    let state = state_from(OPEN_TEAM_WITH_REVIEWER_FIXTURE);

    let gauges = gauges(&state, Scale::Known(5));

    assert_eq!(gauges.get(2), Some(&known(GaugePage::Tasks, 1, 2)));
}

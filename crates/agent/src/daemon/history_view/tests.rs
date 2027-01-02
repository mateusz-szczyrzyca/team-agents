//! The budget, the zones and the not-found answer of `history_view`.

use agent_core::history::MaxTextBytes;
use agent_core::protocol::{FailureKind, HistoryView, HistoryViewRequest, ViewFormat, ViewZone};
use agent_core::state::Timestamp;
use agent_core::story::{PromptView, StepView};
use agent_runtime::history::HistoryDb;

use super::view_failure;
use super::{HistoryWork, answer, fit, zone_of};
use crate::commands::log::LogError;

/// The moment the zone tests show.
fn at() -> Timestamp {
    "2026-11-21T12:50:00Z".parse().expect("a literal time is valid")
}

#[test]
fn a_text_over_the_budget_is_refused_naming_narrower_forms() {
    let eight = b"12345678".to_vec();
    assert_eq!(fit(eight, 8).expect("eight bytes fit eight"), "12345678");

    let error = fit(b"123456789".to_vec(), 8).expect_err("nine bytes do not fit eight");

    assert_eq!(error.kind, FailureKind::Invalid, "{error:?}");
    assert!(
        error.message.contains("--round") && error.message.contains("--no-steps"),
        "the refusal names narrower forms: {error:?}"
    );
}

#[test]
fn an_invalid_argument_of_a_view_is_refused_as_invalid() {
    let error = view_failure(&LogError::ModelsRange);

    assert_eq!(error.kind, FailureKind::Invalid, "{error:?}");
}

#[test]
fn the_zones_map_to_the_printed_forms() {
    assert_eq!(
        zone_of(ViewZone::Utc).expect("utc maps").stamp(at()),
        "2026-11-21T12:50:00Z"
    );
    assert_eq!(
        zone_of(ViewZone::Offset { seconds: 3600 })
            .expect("an offset maps")
            .stamp(at()),
        "2026-11-21 13:50:00"
    );
    assert_eq!(
        zone_of(ViewZone::Unknown).expect("unknown maps").stamp(at()),
        "2026-11-21 12:50:00 UTC"
    );

    let error = zone_of(ViewZone::Offset { seconds: 999_999 }).expect_err("the offset is out of range");

    assert_eq!(error.kind, FailureKind::Invalid, "{error:?}");
}

#[tokio::test]
async fn an_unknown_round_is_not_found() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    drop(HistoryDb::open(&path, MaxTextBytes::default()).expect("the history opens"));
    let request = HistoryViewRequest {
        view: HistoryView::Story {
            round: Some("round-20261121-132909-zzzz".parse().expect("a literal id is valid")),
            team: None,
            format: ViewFormat::Text {
                prompts: PromptView::Preview,
                steps: StepView::Listed,
            },
        },
        zone: ViewZone::Utc,
    };

    let error = answer(&HistoryWork::shared(), Some(&path), request)
        .await
        .expect_err("the history has no such round");

    assert_eq!(error.kind, FailureKind::NotFound, "{error:?}");
}

#[tokio::test]
async fn an_unknown_team_is_not_found() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    drop(HistoryDb::open(&path, MaxTextBytes::default()).expect("the history opens"));
    let request = HistoryViewRequest {
        view: HistoryView::Story {
            round: None,
            team: Some("team-20261121-132909-zzzz".parse().expect("a literal id is valid")),
            format: ViewFormat::Text {
                prompts: PromptView::Preview,
                steps: StepView::Listed,
            },
        },
        zone: ViewZone::Utc,
    };

    let error = answer(&HistoryWork::shared(), Some(&path), request)
        .await
        .expect_err("the history has no such team");

    assert_eq!(error.kind, FailureKind::NotFound, "{error:?}");
}

fn seeded_team(path: &std::path::Path) -> agent_core::ids::TeamId {
    use std::num::NonZeroU32;

    use agent_core::cli::ActivityEvent;
    use agent_core::history::{AgentIdentity, Record, RunStart, RunWhy, Step, TeamStart};
    use agent_core::ids::{RoundId, RunId, TaskId};
    use agent_core::kinds::{CliKind, Role, Tier};
    use agent_core::state::MergeMode;
    use agent_runtime::history::Store;

    let team: agent_core::ids::TeamId = "team-20261121-132909-4qem".parse().expect("a literal id is valid");
    let round: RoundId = "round-20261121-132909-q1w2".parse().expect("a literal id is valid");
    let task: TaskId = "task-20261121-132909-0001".parse().expect("a literal id is valid");
    let run: RunId = "run-20261121-132909-0001".parse().expect("a literal id is valid");
    let at = at();
    let mut records = vec![Record::Team(Box::new(TeamStart {
        team: team.clone(),
        at,
        repo: "example".to_owned(),
        base_branch: "main".parse().expect("a literal branch is valid"),
        merge: MergeMode::NoMerge,
        task_list: "1.1 Do the thing\n".to_owned(),
        plan: Vec::new(),
    }))];
    records.push(Record::Run(Box::new(RunStart {
        run: run.clone(),
        team: team.clone(),
        task,
        at,
        agent: AgentIdentity {
            name: "claude-1".to_owned(),
            tier: Tier::Normal,
            cli: CliKind::Claude,
            model: None,
        },
        role: Role::Solo,
        rounds: vec![round],
        why: RunWhy::FirstRun,
        prompt: "p".repeat(512),
        worktree: "/home/example/worktrees/example/task"
            .parse()
            .expect("a literal path is valid"),
        branch: "agents/example/task".parse().expect("a literal branch is valid"),
        session: None,
    })));
    for number in 1..=8 {
        records.push(Record::Step(Box::new(Step {
            run: run.clone(),
            number: NonZeroU32::new(number).expect("a step number starts at one"),
            at,
            event: ActivityEvent::Command(format!("step {number} {}", "x".repeat(64))),
        })));
    }
    let mut db = HistoryDb::open(path, MaxTextBytes::default()).expect("the history opens");
    db.write(&records).expect("the records are written");
    team
}

fn team_request(team: &agent_core::ids::TeamId) -> HistoryViewRequest {
    HistoryViewRequest {
        view: HistoryView::Story {
            round: None,
            team: Some(team.clone()),
            format: ViewFormat::Text {
                prompts: PromptView::Preview,
                steps: StepView::Listed,
            },
        },
        zone: ViewZone::Utc,
    }
}

#[tokio::test]
async fn an_over_budget_team_story_is_refused_before_rendering() {
    use agent_core::story::Selection;
    use agent_runtime::history::ReadError;

    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let team = seeded_team(&path);
    let request = team_request(&team);

    let reader = agent_runtime::history::Reader::open(&path).expect("the history opens");
    let error = reader
        .records_within(&Selection::Team(team.clone()), 32, &|| false)
        .expect_err("the records pass the small budget");
    assert!(matches!(error, ReadError::TooLarge { limit: 32 }), "{error:?}");

    let error = super::answer_within(&HistoryWork::shared(), Some(&path), request, 64)
        .await
        .expect_err("the story passes the small budget");
    assert_eq!(error.kind, FailureKind::Invalid, "{error:?}");
    assert!(
        error.message.contains("--round") && error.message.contains("--no-steps"),
        "{error:?}"
    );

    let accepted = super::answer_within(&HistoryWork::shared(), Some(&path), team_request(&team), 1_000_000)
        .await
        .expect("the small story fits");
    let agent_core::protocol::Reply::HistoryText { text, .. } = accepted else {
        panic!("expected history text");
    };
    let mut direct = Vec::new();
    crate::commands::log::log_in(
        &path,
        &crate::commands::log::LogRequest::new(
            None,
            Some(team),
            crate::commands::log::Format::Text(agent_core::story::StoryOptions {
                prompts: PromptView::Preview,
                steps: StepView::Listed,
            }),
        )
        .expect("a team alone is a subject"),
        agent_core::local_time::Zone::Utc,
        &mut direct,
    )
    .expect("the file prints the story");
    assert_eq!(text, String::from_utf8(direct).expect("the story is UTF-8"));
}

#[tokio::test]
async fn a_cancelled_view_stops_and_a_later_read_works() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let team = seeded_team(&path);
    let request = team_request(&team);
    let HistoryView::Story { round, team, format } = request.view else {
        panic!("expected a story request");
    };
    let format = match format {
        ViewFormat::Text { prompts, steps } => {
            crate::commands::log::Format::Text(agent_core::story::StoryOptions { prompts, steps })
        }
        ViewFormat::Json => crate::commands::log::Format::Json,
    };
    let log_request = crate::commands::log::LogRequest::new(round, team, format).expect("a subject");
    let reader = agent_runtime::history::Reader::open(&path).expect("the history opens");

    let error = crate::commands::log::log_from_reader_within(
        &reader,
        &log_request,
        agent_core::local_time::Zone::Utc,
        1_000_000,
        || true,
    )
    .expect_err("the read is cancelled");
    assert!(matches!(error, crate::commands::log::LogError::Cancelled), "{error:?}");

    let text = crate::commands::log::log_from_reader_within(
        &reader,
        &log_request,
        agent_core::local_time::Zone::Utc,
        1_000_000,
        || false,
    )
    .expect("a later read works");
    assert!(text.contains("Team "), "{text}");
}

#[tokio::test]
async fn a_no_steps_story_whose_records_pass_the_answer_budget_is_served() {
    use agent_core::story::Selection;
    use agent_runtime::history::ReadError;

    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let team = seeded_team(&path);
    let request = HistoryViewRequest {
        view: HistoryView::Story {
            round: None,
            team: Some(team.clone()),
            format: ViewFormat::Text {
                prompts: PromptView::Preview,
                steps: StepView::LeftOut,
            },
        },
        zone: ViewZone::Utc,
    };

    let whole = super::answer_within(&HistoryWork::shared(), Some(&path), request.clone(), 1_000_000)
        .await
        .expect("the small story fits");
    let agent_core::protocol::Reply::HistoryText { text, .. } = whole else {
        panic!("expected history text");
    };
    let budget = text.len();
    let reader = agent_runtime::history::Reader::open(&path).expect("the history opens");
    let error = reader
        .records_within(&Selection::Team(team), budget, &|| false)
        .expect_err("the records pass the answer budget");
    assert!(matches!(error, ReadError::TooLarge { .. }), "{error:?}");

    let served = super::answer_within(&HistoryWork::shared(), Some(&path), request, budget)
        .await
        .expect("the story text fits the budget");
    let agent_core::protocol::Reply::HistoryText { text: served_text, .. } = served else {
        panic!("expected history text");
    };
    assert_eq!(served_text, text);
}

#[test]
fn a_view_over_the_record_budget_names_the_round_form() {
    let error = view_failure(&LogError::RecordsTooLarge);

    assert_eq!(error.kind, FailureKind::Invalid, "{error:?}");
    assert!(error.message.contains("--round"), "{error:?}");
    assert!(error.message.contains("rows"), "{error:?}");
    assert!(!error.message.contains("--no-steps"), "{error:?}");
}

#[tokio::test]
async fn a_view_over_the_record_budget_is_refused_before_rendering() {
    use std::num::NonZeroU32;

    use agent_core::cli::ActivityEvent;
    use agent_core::history::{Record, Step};
    use agent_core::ids::RunId;
    use agent_runtime::history::Store;

    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let team = seeded_team(&path);
    let run: RunId = "run-20261121-132909-0001".parse().expect("a literal id is valid");
    let mut db = HistoryDb::open(&path, MaxTextBytes::default()).expect("the history opens");
    db.write(&[Record::Step(Box::new(Step {
        run,
        number: NonZeroU32::new(9).expect("a step number starts at one"),
        at: at(),
        event: ActivityEvent::Command("x".repeat(70_000)),
    }))])
    .expect("the large step is written");
    drop(db);

    let error = super::answer_within(&HistoryWork::shared(), Some(&path), team_request(&team), 64)
        .await
        .expect_err("the records pass the read budget");

    assert_eq!(error.kind, FailureKind::Invalid, "{error:?}");
    assert!(error.message.contains("--round"), "{error:?}");
    assert!(error.message.contains("rows"), "{error:?}");
    assert!(!error.message.contains("--no-steps"), "{error:?}");
}

/// The seeded team plus one step whose command adds `bytes` of record text.
fn seeded_team_with_large_step(path: &std::path::Path, bytes: usize) -> agent_core::ids::TeamId {
    use std::num::NonZeroU32;

    use agent_core::cli::ActivityEvent;
    use agent_core::history::{Record, Step};
    use agent_core::ids::RunId;
    use agent_runtime::history::Store;

    let team = seeded_team(path);
    let run: RunId = "run-20261121-132909-0001".parse().expect("a literal id is valid");
    let mut db = HistoryDb::open(path, MaxTextBytes::default()).expect("the history opens");
    db.write(&[Record::Step(Box::new(Step {
        run,
        number: NonZeroU32::new(9).expect("a step number starts at one"),
        at: at(),
        event: ActivityEvent::Command("x".repeat(bytes)),
    }))])
    .expect("the large step is written");
    team
}

/// The story request of `team` without steps, so its text stays small while its records are large.
fn no_steps_team_request(team: &agent_core::ids::TeamId) -> HistoryViewRequest {
    HistoryViewRequest {
        view: HistoryView::Story {
            round: None,
            team: Some(team.clone()),
            format: ViewFormat::Text {
                prompts: PromptView::Preview,
                steps: StepView::LeftOut,
            },
        },
        zone: ViewZone::Utc,
    }
}

#[tokio::test]
async fn a_team_story_whose_records_fit_four_times_the_answer_budget_is_served() {
    const BUDGET: usize = 20 * 1024;

    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let team = seeded_team_with_large_step(&path, 67_000);

    let served = super::answer_within(
        &HistoryWork::shared(),
        Some(&path),
        no_steps_team_request(&team),
        BUDGET,
    )
    .await
    .expect("the records fit four times the budget");
    let agent_core::protocol::Reply::HistoryText { text, .. } = served else {
        panic!("expected history text");
    };
    assert!(text.contains("Team "), "{text}");
}

#[tokio::test]
async fn a_team_story_whose_records_pass_four_times_the_answer_budget_is_refused_as_records_too_large() {
    const BUDGET: usize = 20 * 1024;

    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let team = seeded_team_with_large_step(&path, 82_000);

    let error = super::answer_within(
        &HistoryWork::shared(),
        Some(&path),
        no_steps_team_request(&team),
        BUDGET,
    )
    .await
    .expect_err("the records pass four times the budget");

    assert_eq!(error.kind, FailureKind::Invalid, "{error:?}");
    assert!(error.message.contains("--round"), "{error:?}");
    assert!(error.message.contains("rows"), "{error:?}");
    assert!(!error.message.contains("--no-steps"), "{error:?}");
}

#[tokio::test]
async fn a_control_character_story_over_the_encoded_budget_is_refused() {
    use agent_core::history::{Record, RoundOpening, RoundSubject};
    use agent_core::ids::RoundId;
    use agent_runtime::history::Store;

    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let team = seeded_team(&path);
    let round: RoundId = "round-20261121-132909-q1w2".parse().expect("a literal id is valid");
    let mut db = HistoryDb::open(&path, MaxTextBytes::default()).expect("the history opens");
    db.write(&[Record::Round(Box::new(RoundOpening {
        round: round.clone(),
        team,
        at: at(),
        subject: RoundSubject::Brief("\u{1}".repeat(1_048_742)),
    }))])
    .expect("the control-character brief is written");
    drop(db);
    let request = HistoryViewRequest {
        view: HistoryView::Story {
            round: Some(round),
            team: None,
            format: ViewFormat::Text {
                prompts: PromptView::Preview,
                steps: StepView::Listed,
            },
        },
        zone: ViewZone::Utc,
    };

    let error = answer(&HistoryWork::shared(), Some(&path), request)
        .await
        .expect_err("the encoded answer passes the budget");

    assert_eq!(error.kind, FailureKind::Invalid, "{error:?}");
    assert!(
        error.message.contains("--round") && error.message.contains("--no-steps"),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_show_log_view_is_refused_as_invalid() {
    use agent_core::log::LogView;

    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let team = seeded_team(&path);
    let request = HistoryViewRequest {
        view: HistoryView::Show {
            subject: LogView::Log,
            round: None,
            team: Some(team),
            task: None,
            run: None,
            agent: None,
            format: ViewFormat::Json,
        },
        zone: ViewZone::Utc,
    };

    let error = answer(&HistoryWork::shared(), Some(&path), request)
        .await
        .expect_err("--show log is a row query");

    assert_eq!(error.kind, FailureKind::Invalid, "{error:?}");
    assert!(error.message.contains("--show log is a row query"), "{error:?}");
}

#[tokio::test]
async fn a_stats_view_has_the_database_tables() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let _team = seeded_team(&path);
    let request = HistoryViewRequest {
        view: HistoryView::Stats,
        zone: ViewZone::Utc,
    };

    let reply = answer(&HistoryWork::shared(), Some(&path), request)
        .await
        .expect("the statistics are answered");
    let agent_core::protocol::Reply::HistoryText { text, .. } = reply else {
        panic!("expected history text");
    };
    let value: serde_json::Value = serde_json::from_str(&text).expect("the statistics are JSON");
    assert!(value.get("bytes").is_some_and(serde_json::Value::is_i64), "{value}");
    assert!(value.get("oldest").is_some(), "{value}");
    let tables = value
        .get("tables")
        .and_then(serde_json::Value::as_object)
        .expect("the table counts");
    assert!(tables.contains_key("history_records"), "{tables:?}");
}

#[tokio::test]
async fn a_show_view_of_an_unknown_task_is_not_found() {
    use agent_core::log::LogView;

    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    drop(HistoryDb::open(&path, MaxTextBytes::default()).expect("the history opens"));
    let request = HistoryViewRequest {
        view: HistoryView::Show {
            subject: LogView::Runs,
            round: None,
            team: None,
            task: Some("task-20261121-132909-zzzz".parse().expect("a literal id is valid")),
            run: None,
            agent: None,
            format: ViewFormat::Json,
        },
        zone: ViewZone::Utc,
    };

    let error = answer(&HistoryWork::shared(), Some(&path), request)
        .await
        .expect_err("the history has no run of the task");

    assert_eq!(error.kind, FailureKind::NotFound, "{error:?}");
}

#[tokio::test]
async fn a_show_view_whose_records_pass_the_read_budget_is_refused() {
    use agent_core::log::LogView;

    const BUDGET: usize = 20 * 1024;

    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let team = seeded_team_with_large_step(&path, 82_000);
    let request = HistoryViewRequest {
        view: HistoryView::Show {
            subject: LogView::Runs,
            round: None,
            team: Some(team),
            task: None,
            run: None,
            agent: None,
            format: ViewFormat::Json,
        },
        zone: ViewZone::Utc,
    };

    let error = super::answer_within(&HistoryWork::shared(), Some(&path), request, BUDGET)
        .await
        .expect_err("the records pass four times the budget");

    assert_eq!(error.kind, FailureKind::Invalid, "{error:?}");
    assert!(error.message.contains("--round"), "{error:?}");
    assert!(error.message.contains("rows"), "{error:?}");
}

#[tokio::test]
async fn a_show_view_over_the_answer_budget_is_refused() {
    use agent_core::log::LogView;

    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let team = seeded_team(&path);
    for (subject, format) in [
        (
            LogView::Tasks,
            ViewFormat::Text {
                prompts: PromptView::Preview,
                steps: StepView::Listed,
            },
        ),
        (LogView::Runs, ViewFormat::Json),
    ] {
        let request = HistoryViewRequest {
            view: HistoryView::Show {
                subject,
                round: None,
                team: Some(team.clone()),
                task: None,
                run: None,
                agent: None,
                format,
            },
            zone: ViewZone::Utc,
        };

        let error = super::answer_within(&HistoryWork::shared(), Some(&path), request, 64)
            .await
            .expect_err("the view passes the answer budget");

        assert_eq!(error.kind, FailureKind::Invalid, "{error:?}");
        assert!(
            error.message.contains("--round")
                && error.message.contains("--task")
                && error.message.contains("rows")
                && !error.message.contains("--no-steps"),
            "{error:?}"
        );
    }
}

#[tokio::test]
async fn a_show_json_view_whose_escaped_record_passes_the_budget_is_refused() {
    use agent_core::history::{AgentIdentity, Record, RunStart, RunWhy};
    use agent_core::ids::RunId;
    use agent_core::kinds::{CliKind, Role, Tier};
    use agent_core::log::LogView;
    use agent_runtime::history::Store;

    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let team = seeded_team(&path);
    let run: RunId = "run-20261121-132909-0002".parse().expect("a literal id is valid");
    let mut db = HistoryDb::open(&path, MaxTextBytes::default()).expect("the history opens");
    db.write(&[Record::Run(Box::new(RunStart {
        run,
        team: team.clone(),
        task: "task-20261121-132909-0001".parse().expect("a literal id is valid"),
        at: at(),
        agent: AgentIdentity {
            name: "claude-2".to_owned(),
            tier: Tier::Normal,
            cli: CliKind::Claude,
            model: None,
        },
        role: Role::Solo,
        rounds: vec!["round-20261121-132909-q1w2".parse().expect("a literal id is valid")],
        why: RunWhy::FirstRun,
        prompt: "\u{1}".repeat(5_000),
        worktree: "/home/example/worktrees/example/task"
            .parse()
            .expect("a literal path is valid"),
        branch: "agents/example/task".parse().expect("a literal branch is valid"),
        session: None,
    }))])
    .expect("the escaped run is written");
    drop(db);
    let request = HistoryViewRequest {
        view: HistoryView::Show {
            subject: LogView::Runs,
            round: None,
            team: Some(team),
            task: None,
            run: None,
            agent: None,
            format: ViewFormat::Json,
        },
        zone: ViewZone::Utc,
    };

    let error = super::answer_within(&HistoryWork::shared(), Some(&path), request, 1_000)
        .await
        .expect_err("the escaped record passes the answer budget");

    assert_eq!(error.kind, FailureKind::Invalid, "{error:?}");
    assert!(
        error.message.contains("--round")
            && error.message.contains("--task")
            && error.message.contains("rows")
            && !error.message.contains("--no-steps"),
        "{error:?}"
    );
}

#[test]
fn a_cancelled_show_stops_and_a_later_read_works() {
    use agent_core::local_time::Zone;
    use agent_core::log::LogView;

    use crate::commands::log::LogError;
    use crate::commands::log::views::{RunSelection, print_bounded};

    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let team = seeded_team(&path);
    let reader = agent_runtime::history::Reader::open(&path).expect("the history opens");
    let print = |cancelled: &dyn Fn() -> bool| {
        print_bounded(
            &reader,
            None,
            Some(&team),
            RunSelection::default(),
            LogView::Runs,
            crate::commands::log::Format::Json,
            Zone::Utc,
            1_000_000,
            cancelled,
        )
    };

    let error = print(&|| true).expect_err("the show is cancelled");
    assert!(matches!(error, LogError::Cancelled), "{error:?}");

    let text = print(&|| false).expect("a later read works");
    assert!(text.contains("task-20261121-132909-0001"), "{text}");
}

/// Seeds a second team with one run in `path`, distinct from [`seeded_team`], and returns its team and task.
fn seeded_second_team(path: &std::path::Path) -> (agent_core::ids::TeamId, agent_core::ids::TaskId) {
    use agent_core::history::{AgentIdentity, Record, RunStart, RunWhy, TeamStart};
    use agent_core::ids::{RoundId, RunId, TaskId, TeamId};
    use agent_core::kinds::{CliKind, Role, Tier};
    use agent_core::state::MergeMode;
    use agent_runtime::history::Store;

    let team: TeamId = "team-20261121-132909-5rfn".parse().expect("a literal id is valid");
    let round: RoundId = "round-20261121-132909-q1w3".parse().expect("a literal id is valid");
    let task: TaskId = "task-20261121-132909-0002".parse().expect("a literal id is valid");
    let run: RunId = "run-20261121-132909-0002".parse().expect("a literal id is valid");
    let records = vec![
        Record::Team(Box::new(TeamStart {
            team: team.clone(),
            at: at(),
            repo: "example".to_owned(),
            base_branch: "main".parse().expect("a literal branch is valid"),
            merge: MergeMode::NoMerge,
            task_list: "1.1 Do the thing\n".to_owned(),
            plan: Vec::new(),
        })),
        Record::Run(Box::new(RunStart {
            run,
            team: team.clone(),
            task: task.clone(),
            at: at(),
            agent: AgentIdentity {
                name: "claude-2".to_owned(),
                tier: Tier::Normal,
                cli: CliKind::Claude,
                model: None,
            },
            role: Role::Solo,
            rounds: vec![round],
            why: RunWhy::FirstRun,
            prompt: "p".repeat(512),
            worktree: "/home/example/worktrees/example/task"
                .parse()
                .expect("a literal path is valid"),
            branch: "agents/example/task".parse().expect("a literal branch is valid"),
            session: None,
        })),
    ];
    let mut db = HistoryDb::open(path, MaxTextBytes::default()).expect("the history opens");
    db.write(&records).expect("the records are written");
    (team, task)
}

#[test]
fn a_show_view_cancelled_mid_work_stops_before_decoding_and_a_later_read_works() {
    use std::cell::Cell;

    use agent_core::local_time::Zone;
    use agent_core::log::LogView;

    use crate::commands::log::LogError;
    use crate::commands::log::views::{RunSelection, print_bounded};

    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let _team = seeded_team(&path);
    let task: agent_core::ids::TaskId = "task-20261121-132909-0001".parse().expect("a literal id is valid");
    let run: agent_core::ids::RunId = "run-20261121-132909-0001".parse().expect("a literal id is valid");
    let raw = rusqlite::Connection::open(&path).expect("the history opens");
    raw.execute(
        "UPDATE runs SET prompt = CAST(X'80' AS TEXT) WHERE run = ?1",
        rusqlite::params![run.as_str()],
    )
    .expect("the prompt is not decodable as a string");
    drop(raw);
    let reader = agent_runtime::history::Reader::open(&path).expect("the history opens");
    let selection = RunSelection {
        task: Some(&task),
        ..RunSelection::default()
    };
    let calls = Cell::new(0usize);
    let cancelled = || {
        calls.set(calls.get() + 1);
        calls.get() > 1
    };

    let error = print_bounded(
        &reader,
        None,
        None,
        selection,
        LogView::Runs,
        crate::commands::log::Format::Json,
        Zone::Utc,
        1_000_000,
        &cancelled,
    )
    .expect_err("the show is cancelled mid-work");

    assert!(matches!(error, LogError::Cancelled), "{error:?}");

    let (team, task) = seeded_second_team(&path);
    let reader = agent_runtime::history::Reader::open(&path).expect("the history opens");
    let never = || false;
    let text = print_bounded(
        &reader,
        None,
        Some(&team),
        RunSelection::default(),
        LogView::Runs,
        crate::commands::log::Format::Json,
        Zone::Utc,
        1_000_000,
        &never,
    )
    .expect("a later read works");
    assert!(text.contains(task.as_str()), "{text}");
}

#[test]
fn a_show_view_of_a_task_with_oversized_invalid_utf8_metadata_is_refused_before_decoding() {
    use agent_core::local_time::Zone;
    use agent_core::log::LogView;

    use crate::commands::log::LogError;
    use crate::commands::log::views::{RunSelection, print_bounded};

    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let _team = seeded_team(&path);
    let task: agent_core::ids::TaskId = "task-20261121-132909-0001".parse().expect("a literal id is valid");
    let run: agent_core::ids::RunId = "run-20261121-132909-0001".parse().expect("a literal id is valid");
    let raw = rusqlite::Connection::open(&path).expect("the history opens");
    raw.execute(
        "UPDATE runs SET prompt = CAST(zeroblob(70_000) || X'80' AS TEXT) WHERE run = ?1",
        rusqlite::params![run.as_str()],
    )
    .expect("the prompt is not decodable as a string");
    drop(raw);
    let reader = agent_runtime::history::Reader::open(&path).expect("the history opens");
    let selection = RunSelection {
        task: Some(&task),
        ..RunSelection::default()
    };
    let never = || false;

    let error = print_bounded(
        &reader,
        None,
        None,
        selection,
        LogView::Runs,
        crate::commands::log::Format::Json,
        Zone::Utc,
        1_000,
        &never,
    )
    .expect_err("the run metadata passes the read budget");

    assert!(matches!(error, LogError::RecordsTooLarge), "{error:?}");
}

#[test]
fn a_bounded_show_stops_at_the_size_limit_before_finishing_the_text() {
    use agent_core::local_time::Zone;
    use agent_core::log::LogView;
    use agent_core::story::StoryOptions;

    use crate::commands::log::LogError;
    use crate::commands::log::views::{RunSelection, print_bounded};

    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let team = seeded_team(&path);
    let reader = agent_runtime::history::Reader::open(&path).expect("the history opens");
    let never = || false;

    let error = print_bounded(
        &reader,
        None,
        Some(&team),
        RunSelection::default(),
        LogView::Prompts,
        crate::commands::log::Format::Text(StoryOptions {
            prompts: PromptView::Whole,
            steps: StepView::Listed,
        }),
        Zone::Utc,
        32,
        &never,
    )
    .expect_err("the prompts view passes the small answer budget");

    assert!(matches!(error, LogError::ShowTooLarge), "{error:?}");
}

#[test]
fn a_calls_view_whose_payload_passes_the_read_budget_is_refused() {
    use agent_core::local_time::Zone;
    use agent_core::log::LogView;
    use agent_core::story::StoryOptions;

    use crate::commands::log::LogError;
    use crate::commands::log::views::{RunSelection, print_bounded};

    const MAX_BYTES: usize = 16_384;
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    let team = seeded_team(&path);
    let task: agent_core::ids::TaskId = "task-20261121-132909-0001".parse().expect("a literal id is valid");
    let args = serde_json::to_string(&vec!["--argument".to_owned(), "x".repeat(70_000)]).expect("the args encode");
    let raw = rusqlite::Connection::open(&path).expect("the history opens");
    raw.execute(
        "INSERT INTO outside_calls(at,tool,operation,args,dir,team,task,run,duration_ms,code,outcome,stdout,\
         stdout_bytes,stderr,stderr_bytes) VALUES('2026-11-21T12:50:00Z','git','fetch',?1,NULL,NULL,?2,NULL,1,0,\
         'ok','',0,'',0)",
        rusqlite::params![args, task.as_str()],
    )
    .expect("the call is written");
    drop(raw);
    let reader = agent_runtime::history::Reader::open(&path).expect("the history opens");
    let never = || false;

    let error = print_bounded(
        &reader,
        None,
        Some(&team),
        RunSelection::default(),
        LogView::Calls,
        crate::commands::log::Format::Text(StoryOptions {
            prompts: PromptView::Preview,
            steps: StepView::Listed,
        }),
        Zone::Utc,
        MAX_BYTES,
        &never,
    )
    .expect_err("the call's arguments pass the read budget");

    assert!(matches!(error, LogError::RecordsTooLarge), "{error:?}");
}

/// Inserts one call row into `path`'s history and returns its id.
fn insert_call(path: &std::path::Path, operation: &str, at: &str) -> i64 {
    let raw = rusqlite::Connection::open(path).expect("the history opens");
    raw.execute(
        "INSERT INTO outside_calls(at,tool,operation,args,dir,team,task,run,duration_ms,code,outcome,stdout,\
         stdout_bytes,stderr,stderr_bytes) VALUES(?1,'git',?2,'[]',NULL,NULL,NULL,NULL,5,0,'ok','',0,'',0)",
        rusqlite::params![at, operation],
    )
    .expect("the call is written");
    raw.last_insert_rowid()
}

#[tokio::test]
async fn a_calls_answer_returns_its_cursor() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    drop(HistoryDb::open(&path, MaxTextBytes::default()).expect("the history opens"));
    let first = insert_call(&path, "first", "2026-11-21T12:50:00Z");
    let second = insert_call(&path, "second", "2026-11-21T12:50:01Z");
    let third = insert_call(&path, "third", "2026-11-21T12:50:02Z");
    assert!(first < second && second < third);
    let request = |limit, after| HistoryViewRequest {
        view: HistoryView::Calls {
            task: None,
            run: None,
            since: None,
            until: None,
            limit,
            json: false,
            after,
        },
        zone: ViewZone::Utc,
    };

    let all = answer(&HistoryWork::shared(), Some(&path), request(10, None))
        .await
        .expect("the calls answer");
    let agent_core::protocol::Reply::HistoryText { text, cursor } = all else {
        panic!("the calls answer is history text");
    };
    assert_eq!(text.lines().count(), 3, "{text}");
    assert!(
        text.contains("first") && text.contains("second") && text.contains("third"),
        "{text}"
    );
    assert_eq!(cursor, Some(third));

    let none = answer(&HistoryWork::shared(), Some(&path), request(0, None))
        .await
        .expect("the empty calls answer");
    let agent_core::protocol::Reply::HistoryText { text, cursor } = none else {
        panic!("the empty calls answer is history text");
    };
    assert_eq!(text, "");
    assert_eq!(cursor, Some(third), "no rows falls back to the newest id");

    let after = answer(&HistoryWork::shared(), Some(&path), request(10, Some(second)))
        .await
        .expect("the followed calls answer");
    let agent_core::protocol::Reply::HistoryText { text, cursor } = after else {
        panic!("the followed calls answer is history text");
    };
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(
        text.contains("third") && !text.contains("first") && !text.contains("second"),
        "{text}"
    );
    assert_eq!(cursor, Some(third));

    let empty_dir = tempfile::tempdir().expect("a temporary directory");
    let empty = empty_dir.path().join("history.db");
    drop(HistoryDb::open(&empty, MaxTextBytes::default()).expect("the history opens"));
    let none = answer(&HistoryWork::shared(), Some(&empty), request(10, None))
        .await
        .expect("the empty history answer");
    let agent_core::protocol::Reply::HistoryText { text, cursor } = none else {
        panic!("the empty history answer is history text");
    };
    assert_eq!(text, "");
    assert_eq!(cursor, Some(0));
}

#[tokio::test]
async fn models_and_reminders_answers_render_the_tables() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    drop(HistoryDb::open(&path, MaxTextBytes::default()).expect("the history opens"));
    let models = answer(
        &HistoryWork::shared(),
        Some(&path),
        HistoryViewRequest {
            view: HistoryView::Models { days: 7, json: false },
            zone: ViewZone::Utc,
        },
    )
    .await
    .expect("the models answer");
    let agent_core::protocol::Reply::HistoryText { text, cursor } = models else {
        panic!("the models answer is history text");
    };
    assert_eq!(text, "No runs in the last 7 days.\n");
    assert_eq!(cursor, None);

    let reminders = answer(
        &HistoryWork::shared(),
        Some(&path),
        HistoryViewRequest {
            view: HistoryView::Reminders { days: 7 },
            zone: ViewZone::Utc,
        },
    )
    .await
    .expect("the reminders answer");
    let agent_core::protocol::Reply::HistoryText { text, cursor } = reminders else {
        panic!("the reminders answer is history text");
    };
    assert_eq!(text, "no reminders in the last 7 days\n");
    assert_eq!(cursor, None);
}

/// Inserts one call row with `task` and `run` into `path`'s history and returns its id.
fn insert_call_of(
    path: &std::path::Path,
    operation: &str,
    at: &str,
    task: Option<&agent_core::ids::TaskId>,
    run: Option<&agent_core::ids::RunId>,
) -> i64 {
    let raw = rusqlite::Connection::open(path).expect("the history opens");
    raw.execute(
        "INSERT INTO outside_calls(at,tool,operation,args,dir,team,task,run,duration_ms,code,outcome,stdout,\
         stdout_bytes,stderr,stderr_bytes) VALUES(?1,'git',?2,'[]',NULL,NULL,?3,?4,5,0,'ok','',0,'',0)",
        rusqlite::params![
            at,
            operation,
            task.map(agent_core::ids::TaskId::as_str),
            run.map(agent_core::ids::RunId::as_str)
        ],
    )
    .expect("the call is written");
    raw.last_insert_rowid()
}

#[tokio::test]
async fn a_calls_limit_above_the_page_cap_is_refused() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    drop(HistoryDb::open(&path, MaxTextBytes::default()).expect("the history opens"));
    let request = HistoryViewRequest {
        view: HistoryView::Calls {
            task: None,
            run: None,
            since: None,
            until: None,
            limit: u32::MAX,
            json: false,
            after: None,
        },
        zone: ViewZone::Utc,
    };

    let error = answer(&HistoryWork::shared(), Some(&path), request)
        .await
        .expect_err("a limit above the page cap is refused");

    assert_eq!(error.kind, FailureKind::Invalid, "{error:?}");
    assert!(error.message.contains("exceeds 1000"), "{error:?}");
}

#[tokio::test]
async fn a_calls_answer_whose_payload_passes_the_read_budget_is_refused_before_loading() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    drop(HistoryDb::open(&path, MaxTextBytes::default()).expect("the history opens"));
    let raw = rusqlite::Connection::open(&path).expect("the history opens");
    raw.execute(
        "INSERT INTO outside_calls(at,tool,operation,args,dir,team,task,run,duration_ms,code,outcome,stdout,\
         stdout_bytes,stderr,stderr_bytes) VALUES('2026-11-21T12:50:00Z','git','fetch','[]',NULL,NULL,NULL,NULL,\
         1,0,'ok',CAST(?1 AS TEXT),70000,'',0)",
        rusqlite::params![vec![0xffu8; 70_000]],
    )
    .expect("the call is written");
    drop(raw);
    let request = HistoryViewRequest {
        view: HistoryView::Calls {
            task: None,
            run: None,
            since: None,
            until: None,
            limit: 10,
            json: false,
            after: None,
        },
        zone: ViewZone::Utc,
    };

    let error = super::answer_within(&HistoryWork::shared(), Some(&path), request, 64)
        .await
        .expect_err("the payload passes the read budget");

    assert_eq!(error.kind, FailureKind::Invalid, "{error:?}");
    assert!(
        error.message.contains("-n") && error.message.contains("--task") && !error.message.contains("--no-steps"),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_calls_answer_applies_task_run_and_until_filters() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    drop(HistoryDb::open(&path, MaxTextBytes::default()).expect("the history opens"));
    let task_a: agent_core::ids::TaskId = "task-20261121-132909-0001".parse().expect("a literal id is valid");
    let task_b: agent_core::ids::TaskId = "task-20261121-132909-0002".parse().expect("a literal id is valid");
    let run_a: agent_core::ids::RunId = "run-20261121-132909-0001".parse().expect("a literal id is valid");
    let run_b: agent_core::ids::RunId = "run-20261121-132909-0002".parse().expect("a literal id is valid");
    let first = insert_call_of(&path, "first", "2026-11-21T12:50:00Z", Some(&task_a), Some(&run_a));
    insert_call_of(&path, "second", "2026-11-21T12:50:01Z", Some(&task_a), Some(&run_b));
    insert_call_of(&path, "other", "2026-11-21T12:50:02Z", Some(&task_b), Some(&run_a));
    let fourth = insert_call_of(&path, "fourth", "2026-11-21T12:50:03Z", Some(&task_a), Some(&run_a));
    let request = |task: Option<&agent_core::ids::TaskId>,
                   run: Option<&agent_core::ids::RunId>,
                   until: Option<&str>,
                   after: Option<i64>| HistoryViewRequest {
        view: HistoryView::Calls {
            task: task.cloned(),
            run: run.cloned(),
            since: None,
            until: until.map(|time| time.parse().expect("a literal time is valid")),
            limit: 10,
            json: false,
            after,
        },
        zone: ViewZone::Utc,
    };
    let lines = |reply: agent_core::protocol::Reply| match reply {
        agent_core::protocol::Reply::HistoryText { text, cursor } => (text, cursor),
        other => panic!("expected history text, got {other:?}"),
    };

    let (text, cursor) = lines(
        answer(
            &HistoryWork::shared(),
            Some(&path),
            request(Some(&task_a), None, None, None),
        )
        .await
        .expect("the task's calls"),
    );
    assert_eq!(text.lines().count(), 3, "{text}");
    assert!(
        text.contains("first") && text.contains("second") && text.contains("fourth"),
        "{text}"
    );
    assert!(!text.contains("other"), "{text}");
    assert_eq!(cursor, Some(fourth));

    let (text, _) = lines(
        answer(
            &HistoryWork::shared(),
            Some(&path),
            request(Some(&task_a), Some(&run_a), None, None),
        )
        .await
        .expect("the run's calls"),
    );
    assert_eq!(text.lines().count(), 2, "{text}");
    assert!(text.contains("first") && text.contains("fourth"), "{text}");
    assert!(!text.contains("second") && !text.contains("other"), "{text}");

    let (text, _) = lines(
        answer(
            &HistoryWork::shared(),
            Some(&path),
            request(Some(&task_a), None, Some("2026-11-21T12:50:01Z"), None),
        )
        .await
        .expect("the calls until the time"),
    );
    assert_eq!(text.lines().count(), 2, "{text}");
    assert!(text.contains("first") && text.contains("second"), "{text}");
    assert!(!text.contains("fourth") && !text.contains("other"), "{text}");

    let (text, cursor) = lines(
        answer(
            &HistoryWork::shared(),
            Some(&path),
            request(Some(&task_a), Some(&run_a), None, Some(first)),
        )
        .await
        .expect("the followed calls of the run"),
    );
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(text.contains("fourth"), "{text}");
    assert_eq!(cursor, Some(fourth));
}

#[tokio::test]
async fn models_and_reminders_over_the_budget_name_days() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    drop(HistoryDb::open(&path, MaxTextBytes::default()).expect("the history opens"));
    for view in [
        HistoryView::Models { days: 7, json: false },
        HistoryView::Reminders { days: 7 },
    ] {
        let request = HistoryViewRequest {
            view,
            zone: ViewZone::Utc,
        };

        let error = super::answer_within(&HistoryWork::shared(), Some(&path), request, 1)
            .await
            .expect_err("the table passes the answer budget");

        assert_eq!(error.kind, FailureKind::Invalid, "{error:?}");
        assert!(
            error.message.contains("--days") && !error.message.contains("--round"),
            "{error:?}"
        );
    }
}

#[tokio::test]
async fn an_over_budget_table_view_names_no_other_view() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    drop(HistoryDb::open(&path, MaxTextBytes::default()).expect("the history opens"));
    for (view, other) in [
        (HistoryView::Models { days: 7, json: false }, "--reminders"),
        (HistoryView::Reminders { days: 7 }, "--models"),
    ] {
        let request = HistoryViewRequest {
            view,
            zone: ViewZone::Utc,
        };

        let error = super::answer_within(&HistoryWork::shared(), Some(&path), request, 1)
            .await
            .expect_err("the table passes the answer budget");

        assert_eq!(error.kind, FailureKind::Invalid, "{error:?}");
        assert!(
            error.message.contains("a smaller --days") && !error.message.contains(other),
            "{error:?}"
        );
    }
}

#[test]
fn a_cancelled_models_and_reminders_view_is_interrupted() {
    use agent_core::local_time::Zone;
    use agent_runtime::history::Reader;

    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    drop(HistoryDb::open(&path, MaxTextBytes::default()).expect("the history opens"));
    let reader = Reader::open(&path).expect("the history opens");

    let error = super::render_models(&reader, 7, false, Zone::Utc, &|| true).expect_err("the models view is cancelled");
    assert_eq!(error.kind, FailureKind::Refused, "{error:?}");
    assert!(error.message.contains("cancelled"), "{error:?}");

    let error = super::render_reminders(&reader, 7, &|| true).expect_err("the reminders view is cancelled");
    assert_eq!(error.kind, FailureKind::Refused, "{error:?}");
    assert!(error.message.contains("cancelled"), "{error:?}");
}

/// Inserts `count` ended runs of one agent and role at 2026-12-08 into `path`.
fn seed_many_profile_runs(path: &std::path::Path, count: usize) {
    let raw = rusqlite::Connection::open(path).expect("the history opens");
    for index in 0..count {
        let run = format!("run-20261208-000000-{index:04x}");
        raw.execute(
            "INSERT INTO runs (run,team,task,at,agent,tier,cli,role,why,prompt,worktree,branch,cut) VALUES (?1,\
             'team-20261208-000000-aaaa','task-20261208-000000-aaaa','2026-12-08T10:00:00Z','model-aaaa','normal',\
             'codex','member','first_run','p','/w','b','')",
            [&run],
        )
        .expect("the run is written");
        raw.execute(
            "INSERT INTO run_ends (run,at,how,outcome,cut) VALUES (?1,'2026-12-08T11:00:00Z','reported','DONE','')",
            [&run],
        )
        .expect("the run end is written");
    }
}

/// Inserts `count` commit reminders of one agent at 2026-12-08 into `path`.
fn seed_many_reminders(path: &std::path::Path, count: usize) {
    let raw = rusqlite::Connection::open(path).expect("the history opens");
    for _ in 0..count {
        raw.execute(
            "INSERT INTO daemon_logs(first_at,at,level,module,event,team,task,run,message,fields,count,cut) VALUES \
             ('2026-12-08T10:00:00Z','2026-12-08T10:00:00Z','info','agent::daemon','commit_reminded',NULL,NULL,NULL,\
             'a reminder','{\"agent\":\"claude-1\",\"lines\":1,\"minutes\":1}',1,'')",
            [],
        )
        .expect("the reminder is written");
    }
}

#[tokio::test]
async fn models_and_reminders_are_refused_before_materializing_unbounded_history() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    drop(HistoryDb::open(&path, MaxTextBytes::default()).expect("the history opens"));
    seed_many_profile_runs(&path, 100);
    seed_many_reminders(&path, 100);
    let budget = 8 * 1024;
    for view in [
        HistoryView::Models {
            days: 3650,
            json: false,
        },
        HistoryView::Models { days: 3650, json: true },
        HistoryView::Reminders { days: 3650 },
    ] {
        let request = HistoryViewRequest {
            view,
            zone: ViewZone::Utc,
        };

        let error = super::answer_within(&HistoryWork::shared(), Some(&path), request, budget)
            .await
            .expect_err("the input passes the read budget");

        assert_eq!(error.kind, FailureKind::Invalid, "{error:?}");
        assert!(
            error.message.contains("--days") && !error.message.contains("--round"),
            "{error:?}"
        );
    }
}

#[tokio::test]
async fn over_budget_models_and_reminders_leave_the_work_pool_responsive() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    drop(HistoryDb::open(&path, MaxTextBytes::default()).expect("the history opens"));
    seed_many_profile_runs(&path, 100);
    seed_many_reminders(&path, 100);
    let budget = 8 * 1024;
    let work = HistoryWork::shared();
    let request = |view| HistoryViewRequest {
        view,
        zone: ViewZone::Utc,
    };

    let (first, second, third, fourth) = tokio::join!(
        super::answer_within(
            &work,
            Some(&path),
            request(HistoryView::Models {
                days: 3650,
                json: false
            }),
            budget
        ),
        super::answer_within(
            &work,
            Some(&path),
            request(HistoryView::Models { days: 3650, json: true }),
            budget
        ),
        super::answer_within(
            &work,
            Some(&path),
            request(HistoryView::Reminders { days: 3650 }),
            budget
        ),
        super::answer_within(
            &work,
            Some(&path),
            request(HistoryView::Reminders { days: 3650 }),
            budget
        ),
    );
    for result in [first, second, third, fourth] {
        let error = result.expect_err("the input passes the read budget");
        assert_eq!(error.kind, FailureKind::Invalid, "{error:?}");
    }

    let reply = super::answer_within(
        &work,
        Some(&path),
        request(HistoryView::Models { days: 0, json: false }),
        budget,
    )
    .await
    .expect("a later small view is served");
    let agent_core::protocol::Reply::HistoryText { text, cursor } = reply else {
        panic!("the models answer is history text");
    };
    assert_eq!(text, "No runs in the last 0 days.\n");
    assert_eq!(cursor, None);
}

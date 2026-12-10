//! Unit tests for notification layout and rendering, expecting `Time:` headers in `YYYY-MM-DD HH:MM <zone>`.

use std::path::Path;

use agent_core::config::Language;
use agent_core::decide::outcome::PauseReason;

use super::*;
use crate::fixtures::{at, task};

async fn texts() -> HarnessPrompts {
    HarnessPrompts::load(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
        &Language::default(),
    )
    .await
    .unwrap()
}

/// The title and the body of the notification of `notice` about task 1 of `claude-1`.
async fn rendered(notice: &Notice) -> (String, String) {
    let task_id = task(1);
    let context = NoticeContext {
        repo: "team-agents",
        agent: "claude-1",
        cli: Some(agent_core::kinds::CliKind::Claude),
        model: None,
        time: at(0),
        offset: agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
        task: &task_id,
        team: None,
        pr: None,
        words: crate::daemon::notice::sample::words(),
    };
    let notification = notice.render(&texts().await, &context).unwrap();
    (notification.title().to_owned(), notification.body().to_owned())
}

#[tokio::test]
async fn every_notice_has_a_title_that_names_the_agent_and_the_task() {
    let notices = [
        Notice::Questions {
            number: NonZeroU32::new(2).unwrap(),
            file: PathBuf::from("/h/tasks/t/questions-2.md"),
        },
        Notice::QuestionsMissing {
            file: PathBuf::from("/h/tasks/t/questions-1.md"),
            reason: "no such file".to_owned(),
        },
        Notice::Hung {
            minutes: 30,
            strikes: 3,
        },
        Notice::Paused {
            until: at(3600),
            reason: PauseReason::Quota,
            kind: agent_core::decide::refusal::Kind::Quota,
            evidence: "usage limit".to_owned(),
        },
        Notice::Failed {
            message: "It broke.".to_owned(),
        },
        Notice::NoStatus { exit: Some(3) },
        Notice::StartFailed {
            reason: "no such program".to_owned(),
        },
    ];

    for notice in notices {
        let (title, body) = rendered(&notice).await;

        assert!(title.ends_with("team-agents"), "{notice:?}: {title}");
        assert!(body.contains("claude-1"), "{notice:?}: {body}");
        assert!(body.contains(task(1).as_str()), "{notice:?}: {body}");
        assert!(!body.trim().is_empty(), "{notice:?}");
    }
}

#[tokio::test]
async fn the_body_of_a_notice_has_the_facts_of_it() {
    let (_, questions) = rendered(&Notice::Questions {
        number: NonZeroU32::new(2).unwrap(),
        file: PathBuf::from("/h/tasks/t/questions-2.md"),
    })
    .await;
    let (_, hung) = rendered(&Notice::Hung {
        minutes: 30,
        strikes: 3,
    })
    .await;
    let (_, paused) = rendered(&Notice::Paused {
        until: at(3600),
        reason: PauseReason::RateLimit,
        kind: agent_core::decide::refusal::Kind::RateLimit,
        evidence: "HTTP 429".to_owned(),
    })
    .await;
    let (_, none) = rendered(&Notice::NoStatus { exit: None }).await;
    let (_, code) = rendered(&Notice::NoStatus { exit: Some(3) }).await;

    assert!(
        questions.contains("Questions number 2") && questions.contains("/h/tasks/t/questions-2.md"),
        "{questions}"
    );
    assert!(hung.contains("30 minutes") && hung.contains("3 times"), "{hung}");
    assert!(paused.contains("2026-11-11 20:15"), "{paused}");
    assert!(paused.contains("rate_limit") && paused.contains("HTTP 429"), "{paused}");
    assert!(none.contains("exit: signal"), "{none}");
    assert!(code.contains("exit: 3"), "{code}");
}

#[tokio::test]
async fn a_value_that_looks_like_a_placeholder_is_shown_as_it_is() {
    let (_, body) = rendered(&Notice::Failed {
        message: "{{task}} {{".to_owned(),
    })
    .await;

    assert!(body.contains("{{task}} {{"), "{body}");
}

#[tokio::test]
async fn a_run_that_failed_after_its_start_is_not_told_as_a_start() {
    let (_, body) = rendered(&Notice::RunFailed {
        reason: "cannot write the activity".to_owned(),
    })
    .await;

    assert!(body.contains("failed while it ran"), "{body}");
    assert!(!body.contains("could not be started"), "{body}");
    assert!(body.contains("cannot write the activity"), "{body}");
}

#[tokio::test]
async fn a_failed_no_tool_notice_names_the_cli_the_model_and_the_advice() {
    let task_id = task(1);
    let context = NoticeContext {
        repo: "team-agents",
        agent: "claude-1",
        cli: Some(CliKind::Claude),
        model: Some("o3-mini"),
        time: at(0),
        offset: agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
        task: &task_id,
        team: None,
        pr: None,
        words: crate::daemon::notice::sample::words(),
    };
    let texts = texts().await;
    let rendered = Notice::FailedNoTool {
        message: "I could not do it.".to_owned(),
    }
    .render(&texts, &context)
    .unwrap();

    assert_eq!(rendered.title(), "❌ team-agents");
    assert!(rendered.body().contains("Status: ❌ failed"), "{}", rendered.body());
    assert!(
        rendered.body().contains("without calling a tool"),
        "names two no-tool runs: {}",
        rendered.body()
    );
    assert!(rendered.body().contains("claude"), "names the CLI: {}", rendered.body());
    assert!(
        rendered.body().contains("o3-mini"),
        "names the model: {}",
        rendered.body()
    );
    assert!(
        rendered.body().contains(
            "Do not give claude-1 more work until its claude CLI setup and o3-mini model configuration are checked"
        ),
        "advises on the assignment: {}",
        rendered.body()
    );
    assert!(
        rendered.body().contains("I could not do it."),
        "keeps what the run said last: {}",
        rendered.body()
    );
}

#[test]
fn layout_as_a_table_every_field_present() {
    let task_id: TaskId = "task-20261111-191500-1111".parse().unwrap();
    let team_id: TeamId = "team-20261111-153001-t5m8".parse().unwrap();
    let time = at(0);
    let offset = time::UtcOffset::from_hms(2, 0, 0).unwrap();

    let context = NoticeContext {
        repo: "team-agents",
        agent: "codex-1",
        cli: Some(CliKind::Codex),
        model: Some("o3-mini"),
        time,
        offset: agent_core::local_time::Zone::Fixed(offset),
        task: &task_id,
        team: Some(&team_id),
        pr: Some("https://github.com/org/team-agents/pull/42"),
        words: crate::daemon::notice::sample::words_about(&task_id),
    };

    let rendered = "Pull request 42 of team-agents is approved\nBoth reviewers approved pull request #42.";
    let notification = layout_notification(NoticeKind::Approved, &context, rendered).unwrap();

    assert_eq!(notification.title(), "✅✅ team-agents");
    let expected_body = "\
Repo: team-agents
Time: 2026-11-11 21:15
Task: Fix the typo in the README.
Agent: codex-1 (codex, o3-mini)
Task ID: task-20261111-191500-1111
Team: team-20261111-153001-t5m8
Status: ✅✅ approved: ready to merge
Note: Pull request 42 of team-agents is approved
PR: https://github.com/org/team-agents/pull/42

Both reviewers approved pull request #42.

TASK (task-20261111-191500-1111):
Fix the typo in the README. It has one.";

    assert_eq!(notification.body(), expected_body);
}

#[test]
fn layout_optional_fields_absent() {
    let task_id: TaskId = "task-20261111-191500-1111".parse().unwrap();
    let time = at(0);
    let offset = time::UtcOffset::UTC;

    let context = NoticeContext {
        repo: "team-agents",
        agent: "codex-1",
        cli: Some(CliKind::Codex),
        model: None,
        time,
        offset: agent_core::local_time::Zone::Fixed(offset),
        task: &task_id,
        team: None,
        pr: None,
        words: crate::daemon::notice::sample::words_about(&task_id),
    };

    let rendered = "codex-1 ended without a status (task-20261111-191500-1111)\nThe run ended without a status line.";
    let notification = layout_notification(NoticeKind::NoStatus, &context, rendered).unwrap();

    assert_eq!(notification.title(), "❌ team-agents");
    let expected_body = "\
Repo: team-agents
Time: 2026-11-11 19:15
Task: Fix the typo in the README.
Agent: codex-1 (codex)
Task ID: task-20261111-191500-1111
Status: ❌ failed
Note: codex-1 ended without a status (task-20261111-191500-1111)

The run ended without a status line.

TASK (task-20261111-191500-1111):
Fix the typo in the README. It has one.";

    assert_eq!(notification.body(), expected_body);
}

#[test]
fn layout_empty_body() {
    let task_id: TaskId = "task-20261111-191500-1111".parse().unwrap();
    let time = at(0);
    let offset = time::UtcOffset::UTC;

    let context = NoticeContext {
        repo: "team-agents",
        agent: "codex-1",
        cli: Some(CliKind::Codex),
        model: None,
        time,
        offset: agent_core::local_time::Zone::Fixed(offset),
        task: &task_id,
        team: None,
        pr: None,
        words: crate::daemon::notice::sample::words_about(&task_id),
    };

    let rendered = "Single line notice title with no body";
    let notification = layout_notification(NoticeKind::NoStatus, &context, rendered).unwrap();

    assert_eq!(notification.title(), "❌ team-agents");
    let expected_body = "\
Repo: team-agents
Time: 2026-11-11 19:15
Task: Fix the typo in the README.
Agent: codex-1 (codex)
Task ID: task-20261111-191500-1111
Status: ❌ failed
Note: Single line notice title with no body

TASK (task-20261111-191500-1111):
Fix the typo in the README. It has one.";

    assert_eq!(notification.body(), expected_body);
}

#[test]
fn notice_kind_maps_to_expected_status() {
    let expected = [
        (NoticeKind::Questions, NoticeStatus::Questions),
        (NoticeKind::QuestionsMissing, NoticeStatus::Failed),
        (NoticeKind::Incomplete, NoticeStatus::Questions),
        (NoticeKind::Decision, NoticeStatus::Decision),
        (NoticeKind::NotAsked, NoticeStatus::Decision),
        (NoticeKind::Hung, NoticeStatus::Hung),
        (NoticeKind::Paused, NoticeStatus::Paused),
        (NoticeKind::Approved, NoticeStatus::Approved),
        (NoticeKind::MergeFailed, NoticeStatus::NotMerged),
        (NoticeKind::Closed, NoticeStatus::Closed),
        (NoticeKind::PublishFailed, NoticeStatus::NotPublished),
        (NoticeKind::NoVerdict, NoticeStatus::NoVerdict),
        (NoticeKind::Merged, NoticeStatus::Merged),
        (NoticeKind::TeamAsleep, NoticeStatus::Asleep),
        (NoticeKind::TeamDone, NoticeStatus::Done),
        (NoticeKind::Failed, NoticeStatus::Failed),
        (NoticeKind::NoStatus, NoticeStatus::Failed),
        (NoticeKind::NoStatusSignal, NoticeStatus::Failed),
        (NoticeKind::StartFailed, NoticeStatus::Failed),
        (NoticeKind::RunFailed, NoticeStatus::Failed),
        (NoticeKind::TurnLimitExhausted, NoticeStatus::Failed),
        (NoticeKind::TurnLimitNoSession, NoticeStatus::Failed),
        (NoticeKind::AgentChanged, NoticeStatus::Paused),
        (NoticeKind::NoFreeAgent, NoticeStatus::Paused),
    ];
    for (kind, expected_status) in expected {
        assert_eq!(kind.status(), expected_status, "{kind:?} status mismatch");
    }
}

#[tokio::test]
async fn actual_notice_templates_render_expected_notes_and_statuses() {
    let task_id = task(1);
    let context = NoticeContext {
        repo: "team-agents",
        agent: "claude-1",
        cli: Some(CliKind::Claude),
        model: None,
        time: at(0),
        offset: agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
        task: &task_id,
        team: None,
        pr: None,
        words: crate::daemon::notice::sample::words(),
    };
    let texts = texts().await;

    // Notice::Questions
    let notice = Notice::Questions {
        number: NonZeroU32::new(1).unwrap(),
        file: PathBuf::from("/tasks/t/questions-1.md"),
    };
    let rendered = notice.render(&texts, &context).unwrap();
    assert_eq!(rendered.title(), "❓ team-agents");
    assert!(rendered.body().contains("Status: ❓ waiting for answers"));
    assert!(
        rendered
            .body()
            .contains(&format!("Note: claude-1 has questions ({task_id})"))
    );

    // Notice::Hung
    let notice = Notice::Hung {
        minutes: 30,
        strikes: 3,
    };
    let rendered = notice.render(&texts, &context).unwrap();
    assert_eq!(rendered.title(), "⌛ team-agents");
    assert!(rendered.body().contains("Status: ⌛ hung"));
    assert!(rendered.body().contains(&format!("Note: claude-1 is hung ({task_id})")));

    // Notice::Paused
    let notice = Notice::Paused {
        until: at(3600),
        reason: PauseReason::Quota,
        kind: agent_core::decide::refusal::Kind::Quota,
        evidence: "quota exceeded".to_owned(),
    };
    let rendered = notice.render(&texts, &context).unwrap();
    assert_eq!(rendered.title(), "⏸ team-agents");
    assert!(rendered.body().contains("Status: ⏸ paused"));
    assert!(rendered.body().contains("Note: claude-1 is paused until "));
    assert!(rendered.body().contains(&format!("({task_id})")));

    // Notice::Failed
    let notice = Notice::Failed {
        message: "run failed".to_owned(),
    };
    let rendered = notice.render(&texts, &context).unwrap();
    assert_eq!(rendered.title(), "❌ team-agents");
    assert!(rendered.body().contains("Status: ❌ failed"));
    assert!(rendered.body().contains(&format!("Note: claude-1 failed ({task_id})")));

    // Notice::TurnLimitExhausted
    let notice = Notice::TurnLimitExhausted { count: 4, limit: 3 };
    let rendered = notice.render(&texts, &context).unwrap();
    assert_eq!(rendered.title(), "❌ team-agents");
    assert!(rendered.body().contains("Status: ❌ failed"));
    assert!(rendered.body().contains("Note: claude-1: turn limit resumes exhausted"));
}

fn assert_notice_renders(
    notice: &Notice,
    texts: &HarnessPrompts,
    context: &NoticeContext<'_>,
    expected_title: &str,
    expected_status_fragment: &str,
    expected_note: &str,
) {
    let rendered = notice.render(texts, context).unwrap();
    assert_eq!(rendered.title(), expected_title);
    assert!(rendered.body().contains(expected_status_fragment));
    assert!(rendered.body().contains(expected_note));
    assert!(rendered.body().contains(context.task.as_str()));
}

#[tokio::test]
async fn actual_task_state_notices_render_expected_notes_and_statuses() {
    let task_id = task(1);
    let context = NoticeContext {
        repo: "team-agents",
        agent: "claude-1",
        cli: Some(CliKind::Claude),
        model: None,
        time: at(0),
        offset: agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
        task: &task_id,
        team: None,
        pr: None,
        words: crate::daemon::notice::sample::words(),
    };
    let texts = texts().await;

    let cases = [
        (
            Notice::Questions {
                number: NonZeroU32::new(1).unwrap(),
                file: PathBuf::from("/tasks/t/questions-1.md"),
            },
            "❓ team-agents",
            "Status: ❓ waiting for answers",
            format!("Note: claude-1 has questions ({task_id})"),
        ),
        (
            Notice::Hung {
                minutes: 30,
                strikes: 3,
            },
            "⌛ team-agents",
            "Status: ⌛ hung",
            format!("Note: claude-1 is hung ({task_id})"),
        ),
        (
            Notice::Paused {
                until: at(3600),
                reason: PauseReason::Quota,
                kind: agent_core::decide::refusal::Kind::Quota,
                evidence: "quota exceeded".to_owned(),
            },
            "⏸ team-agents",
            "Status: ⏸ paused",
            "Note: claude-1 is paused until ".to_owned(),
        ),
        (
            Notice::Failed {
                message: "run failed".to_owned(),
            },
            "❌ team-agents",
            "Status: ❌ failed",
            format!("Note: claude-1 failed ({task_id})"),
        ),
        (
            Notice::TurnLimitExhausted { count: 4, limit: 3 },
            "❌ team-agents",
            "Status: ❌ failed",
            "Note: claude-1: turn limit resumes exhausted".to_owned(),
        ),
        (
            Notice::TurnLimitNoSession,
            "❌ team-agents",
            "Status: ❌ failed",
            "Note: claude-1: turn limit reached without a session".to_owned(),
        ),
    ];

    for (notice, title, status, note) in &cases {
        assert_notice_renders(notice, &texts, &context, title, status, note);
    }
}

#[tokio::test]
async fn actual_run_error_notices_render_expected_notes_and_statuses() {
    let task_id = task(1);
    let context = NoticeContext {
        repo: "team-agents",
        agent: "claude-1",
        cli: Some(CliKind::Claude),
        model: None,
        time: at(0),
        offset: agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
        task: &task_id,
        team: None,
        pr: None,
        words: crate::daemon::notice::sample::words(),
    };
    let texts = texts().await;

    let cases = [
        (
            Notice::QuestionsMissing {
                file: PathBuf::from("/tasks/t/questions-1.md"),
                reason: "corrupt".to_owned(),
            },
            "❌ team-agents",
            "Status: ❌ failed",
            format!("Note: claude-1 ended with questions that cannot be read ({task_id})"),
        ),
        (
            Notice::NoStatus { exit: Some(42) },
            "❌ team-agents",
            "Status: ❌ failed",
            format!("Note: claude-1 ended without a status ({task_id})"),
        ),
        (
            Notice::NoStatus { exit: None },
            "❌ team-agents",
            "Status: ❌ failed",
            format!("Note: claude-1 ended without a status ({task_id})"),
        ),
        (
            Notice::StartFailed {
                reason: "failed to spawn".to_owned(),
            },
            "❌ team-agents",
            "Status: ❌ failed",
            format!("Note: claude-1 could not be started ({task_id})"),
        ),
        (
            Notice::RunFailed {
                reason: "connection reset".to_owned(),
            },
            "❌ team-agents",
            "Status: ❌ failed",
            format!("Note: claude-1 failed while it ran ({task_id})"),
        ),
    ];

    for (notice, title, status, note) in &cases {
        assert_notice_renders(notice, &texts, &context, title, status, note);
    }
}

async fn check_autopilot_notices(
    cases: &[(
        agent_core::prompt::AutopilotPrompt,
        NoticeKind,
        NoticeStatus,
        agent_core::prompt::Variables,
        &'static str,
    )],
) {
    use agent_runtime::autopilot_prompts::AutopilotPrompts;

    let team_id: TeamId = "team-20261111-191500-1111".parse().unwrap();
    let task_id = task(1);
    let context = NoticeContext {
        repo: "team-agents",
        agent: "claude-1",
        cli: Some(CliKind::Claude),
        model: None,
        time: at(0),
        offset: agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
        task: &task_id,
        team: Some(&team_id),
        pr: Some("https://github.example.com/octo/example/pull/1"),
        words: crate::daemon::notice::sample::words(),
    };
    let texts = AutopilotPrompts::load(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
        &Language::default(),
    )
    .await
    .unwrap();

    for (prompt, kind, expected_status, vars, expected_note) in cases {
        let rendered = texts.render(*prompt, vars).unwrap();
        let notification = layout_notification(*kind, &context, &rendered).unwrap();
        assert_eq!(
            notification.title(),
            format!("{} team-agents", expected_status.icon()),
            "{prompt:?} title"
        );
        assert!(
            notification.body().contains(&format!(
                "Status: {} {}",
                expected_status.icon(),
                expected_status.label()
            )),
            "{prompt:?} status"
        );
        assert!(
            notification.body().contains(expected_note),
            "{prompt:?} note: {}",
            notification.body()
        );
    }
}

#[tokio::test]
async fn actual_autopilot_lifecycle_notices_render_expected_notes_and_statuses() {
    use agent_core::prompt::AutopilotPrompt;

    let cases = [
        (
            AutopilotPrompt::NoticeTeamAsleep,
            NoticeKind::TeamAsleep,
            NoticeStatus::Asleep,
            agent_core::prompt::Variables::new()
                .with("team", "team-1")
                .unwrap()
                .with("items", "1.1")
                .unwrap()
                .with("minutes", "15")
                .unwrap()
                .with("tasks", "task-1")
                .unwrap()
                .with("woken", "1")
                .unwrap()
                .with("lead", "claude-1")
                .unwrap(),
            "Note: Team team-1 sleeps with item 1.1 unfinished",
        ),
        (
            AutopilotPrompt::NoticeApproved,
            NoticeKind::Approved,
            NoticeStatus::Approved,
            agent_core::prompt::Variables::new()
                .with("team", "team-1")
                .unwrap()
                .with("repo", "example")
                .unwrap()
                .with("pr", "1")
                .unwrap()
                .with("url", "https://github.example.com/octo/example/pull/1")
                .unwrap(),
            "Note: Pull request 1 of team-1 is approved",
        ),
        (
            AutopilotPrompt::NoticePublishFailed,
            NoticeKind::PublishFailed,
            NoticeStatus::NotPublished,
            agent_core::prompt::Variables::new()
                .with("team", "team-1")
                .unwrap()
                .with("items", "1.1")
                .unwrap()
                .with("reason", "git push rejected")
                .unwrap(),
            "Note: The pull request of team-1 could not be published",
        ),
        (
            AutopilotPrompt::NoticeMergeFailed,
            NoticeKind::MergeFailed,
            NoticeStatus::NotMerged,
            agent_core::prompt::Variables::new()
                .with("team", "team-1")
                .unwrap()
                .with("pr", "1")
                .unwrap()
                .with("url", "https://github.example.com/octo/example/pull/1")
                .unwrap()
                .with("reason", "conflict")
                .unwrap(),
            "Note: Pull request 1 of team-1 could not be merged",
        ),
        (
            AutopilotPrompt::NoticeClosed,
            NoticeKind::Closed,
            NoticeStatus::Closed,
            agent_core::prompt::Variables::new()
                .with("team", "team-1")
                .unwrap()
                .with("pr", "1")
                .unwrap()
                .with("url", "https://github.example.com/octo/example/pull/1")
                .unwrap(),
            "Note: Pull request 1 of team-1 was closed",
        ),
        (
            AutopilotPrompt::NoticeMerged,
            NoticeKind::Merged,
            NoticeStatus::Merged,
            agent_core::prompt::Variables::new()
                .with("team", "team-1")
                .unwrap()
                .with("pr", "1")
                .unwrap()
                .with("url", "https://github.example.com/octo/example/pull/1")
                .unwrap()
                .with("items", "1.1")
                .unwrap(),
            "Note: Pull request 1 of team-1 is merged",
        ),
    ];

    check_autopilot_notices(&cases).await;
}

#[tokio::test]
async fn actual_checks_not_asked_notice_renders_expected_note_and_status() {
    use agent_core::prompt::ChecksPrompt;
    use agent_runtime::checks_prompts::ChecksPrompts;

    let team_id: TeamId = "team-20261111-191500-1111".parse().unwrap();
    let task_id = task(1);
    let context = NoticeContext {
        repo: "team-agents",
        agent: "claude-1",
        cli: Some(CliKind::Claude),
        model: None,
        time: at(0),
        offset: agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
        task: &task_id,
        team: Some(&team_id),
        pr: None,
        words: crate::daemon::notice::sample::words(),
    };
    let texts = ChecksPrompts::load(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
        &Language::default(),
    )
    .await
    .unwrap();

    let values = agent_core::prompt::Variables::new()
        .with("team", "team-1")
        .unwrap()
        .with("task", "task-1")
        .unwrap();
    let rendered = texts.render(ChecksPrompt::NoticeNotAsked, &values).unwrap();
    let notification = layout_notification(NoticeKind::NotAsked, &context, &rendered).unwrap();
    assert_eq!(notification.title(), "❓ team-agents");
    assert!(notification.body().contains("Status: ❓ needs your decision"));
    assert!(
        notification
            .body()
            .contains("Note: The checks of team team-1 wait for you, but no question was put to you")
    );
}

#[tokio::test]
async fn actual_autopilot_review_notices_render_expected_notes_and_statuses() {
    use agent_core::prompt::AutopilotPrompt;

    let cases = [
        (
            AutopilotPrompt::NoticeNoVerdict,
            NoticeKind::NoVerdict,
            NoticeStatus::NoVerdict,
            agent_core::prompt::Variables::new()
                .with("reviewer", "claude-2")
                .unwrap()
                .with("pr", "1")
                .unwrap()
                .with("task", "task-2")
                .unwrap()
                .with("why", "it gave none.")
                .unwrap(),
            "Note: claude-2 gave no verdict on pull request 1",
        ),
        (
            AutopilotPrompt::NoticeDecision,
            NoticeKind::Decision,
            NoticeStatus::Decision,
            agent_core::prompt::Variables::new()
                .with("team", "team-1")
                .unwrap()
                .with("pr", "1")
                .unwrap()
                .with("passes", "3")
                .unwrap()
                .with("additional_passes", "5")
                .unwrap()
                .with("findings", "")
                .unwrap(),
            "Note: Pull request 1 of team-1 needs your decision",
        ),
    ];

    check_autopilot_notices(&cases).await;
}

#[test]
fn longest_allowed_repository_name_stays_within_notification_limit() {
    let task_id: TaskId = "task-20261111-191500-1111".parse().unwrap();
    let time = at(0);
    let offset = time::UtcOffset::UTC;
    let long_repo = "a".repeat(100);

    let context = NoticeContext {
        repo: &long_repo,
        agent: "agent-1",
        cli: Some(CliKind::Claude),
        model: None,
        time,
        offset: agent_core::local_time::Zone::Fixed(offset),
        task: &task_id,
        team: None,
        pr: None,
        words: crate::daemon::notice::sample::words(),
    };

    let notification = layout_notification(NoticeKind::Approved, &context, "Title\nBody").unwrap();
    assert!(notification.title().len() <= agent_runtime::notify::MAX_TITLE_BYTES);
    assert_eq!(notification.title(), format!("✅✅ {long_repo}"));
}

#[test]
fn layout_notification_formats_time_header_with_the_offset_of_the_event_in_zone() {
    let task_id: TaskId = "task-20261111-191500-1111".parse().unwrap();
    let context = NoticeContext {
        repo: "team-agents",
        agent: "agent-1",
        cli: Some(CliKind::Claude),
        model: None,
        time: "2026-11-21T16:30:00Z".parse().unwrap(),
        offset: agent_core::local_time::Zone::Fixed(time::UtcOffset::from_hms(1, 0, 0).unwrap()),
        task: &task_id,
        team: None,
        pr: None,
        words: crate::daemon::notice::sample::words(),
    };

    let notification = layout_notification(NoticeKind::Approved, &context, "Title\nBody").unwrap();

    assert!(
        notification.body().contains("\nTime: 2026-11-21 17:30\n"),
        "{}",
        notification.body()
    );
}

#[tokio::test]
async fn the_failed_no_tool_notice_matches_its_complete_golden() {
    let task_id = task(1);
    let context = NoticeContext {
        repo: "team-agents",
        agent: "claude-1",
        cli: Some(CliKind::Claude),
        model: Some("o3-mini"),
        time: at(0),
        offset: agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
        task: &task_id,
        team: None,
        pr: None,
        words: crate::daemon::notice::sample::words(),
    };
    let texts = texts().await;
    let rendered = Notice::FailedNoTool {
        message: "I could not do it.".to_owned(),
    }
    .render(&texts, &context)
    .unwrap();

    assert_eq!(rendered.title(), "❌ team-agents");
    assert_eq!(rendered.body(), include_str!("failed-no-tool.golden").trim_end());
}

#[tokio::test]
async fn a_bus_that_did_not_start_is_named_as_the_cause_not_as_two_failed_runs() {
    let task_id = task(1);
    let context = NoticeContext {
        repo: "team-agents",
        agent: "claude-1",
        cli: Some(CliKind::Claude),
        model: Some("o3-mini"),
        time: at(0),
        offset: agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
        task: &task_id,
        team: None,
        pr: None,
        words: crate::daemon::notice::sample::words(),
    };
    let texts = texts().await;
    let rendered = Notice::BusNotStarted {
        message: "I could not do it.".to_owned(),
    }
    .render(&texts, &context)
    .unwrap();

    assert!(
        rendered.body().contains("The bus of task"),
        "names the bus as the subject: {}",
        rendered.body()
    );
    assert!(rendered.body().contains("did not start"), "{}", rendered.body());
    assert!(
        rendered.body().contains("bus_host_failed"),
        "names the log event to look at: {}",
        rendered.body()
    );
    assert!(
        !rendered.body().contains("failed twice"),
        "a single run is not described as failed twice: {}",
        rendered.body()
    );
}

#[tokio::test]
async fn a_paused_notice_gives_its_resume_time_in_the_local_zone() {
    // Rule: every time a notice shows is in the zone of the host, as its header is, not in UTC.
    let task_id = task(1);
    let context = NoticeContext {
        repo: "team-agents",
        agent: "claude-1",
        cli: Some(agent_core::kinds::CliKind::Claude),
        model: None,
        time: at(0),
        offset: agent_core::local_time::Zone::Fixed(time::UtcOffset::from_hms(1, 0, 0).unwrap()),
        task: &task_id,
        team: None,
        pr: None,
        words: crate::daemon::notice::sample::words(),
    };
    let notice = Notice::Paused {
        until: at(3600),
        reason: PauseReason::RateLimit,
        kind: agent_core::decide::refusal::Kind::Overload,
        evidence: "an overload: 429 · Model busy, retry later · engine_overloaded".to_owned(),
    };
    let notification = notice.render(&texts().await, &context).unwrap();
    let body = notification.body();
    assert!(body.contains("paused until 2026-11-11 21:15"), "{body}");
    assert!(!body.contains("2026-11-11T20:15:00Z"), "{body}");
    assert!(
        body.contains("429 · Model busy, retry later · engine_overloaded"),
        "{body}"
    );
}

/// The body of the paused notice of a run that `reason` paused, with `evidence` as what the provider said.
async fn paused_body(reason: PauseReason, kind: refusal::Kind, evidence: &str) -> String {
    paused_body_with(reason, kind, evidence, at(3600)).await
}

/// The body of the paused notice of a run that `reason` paused until `until`, with `evidence` as what the provider said.
async fn paused_body_with(reason: PauseReason, kind: refusal::Kind, evidence: &str, until: Timestamp) -> String {
    let task_id = task(1);
    let context = NoticeContext {
        repo: "team-agents",
        agent: "claude-1",
        cli: Some(agent_core::kinds::CliKind::Claude),
        model: None,
        time: at(0),
        offset: agent_core::local_time::Zone::Fixed(time::UtcOffset::from_hms(1, 0, 0).unwrap()),
        task: &task_id,
        team: None,
        pr: None,
        words: crate::daemon::notice::sample::words(),
    };
    let notice = Notice::Paused {
        until,
        reason,
        kind,
        evidence: evidence.to_owned(),
    };
    notice.render(&texts().await, &context).unwrap().body().to_owned()
}

#[tokio::test]
async fn a_paused_notice_names_the_kind_of_the_refusal_and_its_reason() {
    // Rule: the notice says which kind of refusal it is: from the provider's words when the evidence has them, else
    // from the reason of the pause.
    let overload = paused_body(
        PauseReason::RateLimit,
        refusal::Kind::Overload,
        "an overload: 429 · Model busy, retry later · engine_overloaded",
    )
    .await;
    assert!(
        overload.contains("refused its run: an overload (rate_limit)"),
        "{overload}"
    );

    let quota = paused_body(PauseReason::Quota, refusal::Kind::Quota, "You've hit your limit").await;
    assert!(quota.contains("refused its run: a quota (quota)"), "{quota}");
}

#[tokio::test]
async fn a_deepinfra_refusal_notice_tells_the_provider_words_the_kind_and_the_resume_time_in_local_time() {
    // Rule: the notice says what the provider said, of which kind, and gives the resume time in the host's zone. The
    // pause is the classifier's, from the record the run wrote.
    let record = r#"{"type":"error","error":{"type":"provider.rate-limit","message":"Model busy, retry later","status":429,"response":{"body":"{\"error\":{\"code\":\"engine_overloaded\",\"message\":\"Model busy, retry later\"}}"}}}"#;
    let config = agent_core::config::Config::from_toml_str("").unwrap();
    let output = agent_core::cli::RunOutput {
        final_message: None,
        session_id: None,
        stream: agent_core::cli::StreamOutcome::Failed,
        error_tail: agent_core::cli::ErrorTail::from_text(record, std::num::NonZeroU32::MIN),
    };
    let context = agent_core::decide::outcome::LimitContext {
        limits: config.limits(),
        now: at(0),
        local_offset: time::UtcOffset::from_hms(1, 0, 0).unwrap(),
    };
    let finish = agent_core::decide::outcome::RunFinish {
        exit: agent_core::decide::outcome::ExitStatus::Code(1),
        stopped_by: agent_core::decide::outcome::StoppedBy::Nobody,
    };
    let pause = agent_core::decide::outcome::classify_outcome(&output, finish, &context)
        .unwrap()
        .pause
        .unwrap();
    let body = paused_body_with(pause.reason, pause.kind, &pause.evidence, pause.until).await;

    assert!(body.contains("refused its run: an overload (rate_limit)"), "{body}");
    assert!(
        body.contains("429 · Model busy, retry later · engine_overloaded"),
        "{body}"
    );
    assert!(body.contains("paused until 2026-11-11 20:21"), "{body}");
    assert!(!body.contains("19:21:00Z"), "{body}");
}

#[tokio::test]
async fn a_refusal_notice_names_its_kind_once_and_uses_one_local_time_format() {
    let body = paused_body_with(
        PauseReason::RateLimit,
        refusal::Kind::Overload,
        "an overload: 429 · Model busy, retry later · engine_overloaded",
        at(0),
    )
    .await;
    assert_eq!(body.matches("an overload").count(), 1, "{body}");
    assert!(body.contains("Time: 2026-11-11 20:15"), "{body}");
    assert!(body.contains("paused until 2026-11-11 20:15"), "{body}");
}

#[tokio::test]
async fn refusal_change_and_wait_notices_use_the_headers_local_zone() {
    let id = task(1);
    let context = NoticeContext {
        repo: "team-agents",
        agent: "claude-1",
        cli: Some(agent_core::kinds::CliKind::Claude),
        model: None,
        time: at(0),
        offset: agent_core::local_time::Zone::Fixed(time::UtcOffset::from_hms(1, 0, 0).unwrap()),
        task: &id,
        team: None,
        pr: None,
        words: crate::daemon::notice::sample::words(),
    };
    for notice in [
        Notice::AgentChanged {
            refused_agent: "claude-1".parse().unwrap(),
            refused_provider: "claude".to_owned(),
            return_at: at(3600),
            new_agent: "codex-1".parse().unwrap(),
        },
        Notice::NoFreeAgent {
            refused_agent: "claude-1".parse().unwrap(),
            refused_provider: "claude".to_owned(),
            return_at: at(3600),
        },
    ] {
        let notification = notice.render(&texts().await, &context).unwrap();
        assert!(
            notification.body().contains("Time: 2026-11-11 20:15"),
            "{}",
            notification.body()
        );
        assert!(
            notification.body().contains("until 2026-11-11 21:15"),
            "{}",
            notification.body()
        );
    }
}

#[tokio::test]
async fn a_wait_for_another_agent_keeps_the_pause_until_wording() {
    let (_, body) = rendered(&Notice::NoFreeAgent {
        refused_agent: "claude-1".parse().unwrap(),
        refused_provider: "claude".to_owned(),
        return_at: at(3600),
    })
    .await;
    assert!(body.contains("is paused until 2026-11-11 20:15"), "{body}");
    assert!(body.contains("stays paused:"), "{body}");
}

#[tokio::test]
async fn refusal_notifications_begin_with_a_summary_in_the_note_header() {
    for (notice, summary) in [
        (
            Notice::AgentChanged {
                refused_agent: "claude-1".parse().unwrap(),
                refused_provider: "claude".to_owned(),
                return_at: at(3600),
                new_agent: "codex-1".parse().unwrap(),
            },
            "changed agent",
        ),
        (
            Notice::NoFreeAgent {
                refused_agent: "claude-1".parse().unwrap(),
                refused_provider: "claude".to_owned(),
                return_at: at(3600),
            },
            "waits for a free agent",
        ),
    ] {
        let (_, body) = rendered(&notice).await;
        let expected = format!("Note: claude-1 {summary} ({})", task(1));
        assert!(body.lines().any(|line| line == expected), "{body}");
        assert!(!body.contains("agent: \""), "{body}");
    }
}

#[tokio::test]
async fn the_notice_of_a_marker_without_stars_names_the_file_and_the_form_of_the_marker() {
    let task_id = task(1);
    let context = NoticeContext {
        repo: "team-agents",
        agent: "claude-1",
        cli: Some(CliKind::Claude),
        model: None,
        time: at(0),
        offset: agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
        task: &task_id,
        team: None,
        pr: None,
        words: sample::words(),
    };
    let notice = Notice::Unstarred {
        file: PathBuf::from("/h/tasks/t/questions-1.md"),
    };

    assert_notice_renders(
        &notice,
        &texts().await,
        &context,
        "❓ team-agents",
        "Status: ❓ waiting for answers",
        &format!("Note: claude-1: the answers are not marked as answered ({task_id})"),
    );
    let body = notice.render(&texts().await, &context).unwrap().body().to_owned();
    assert!(body.contains("/h/tasks/t/questions-1.md"), "{body}");
    assert!(body.contains("without both pairs of its stars"), "{body}");
    assert!(body.contains("Write the last line as **ANSWERED**"), "{body}");
    assert!(body.contains(&format!("agent answer {task_id}")), "{body}");
}

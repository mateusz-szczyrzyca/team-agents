//! Unit tests for `SUMMARY.md` rendering, expecting timestamps in the single zoned form `YYYY-MM-DD HH:MM:SS <zone>`.

use crate::local_time::Zone;
use std::path::PathBuf;
use time::UtcOffset;

use super::*;
use crate::config::{AbsolutePath, RepoName};
use crate::ids::{AgentName, BranchName, ItemId, RoundId, TaskId, TeamId};
use crate::kinds::Role;
use crate::state::{CommitId, GateOutcome, GateRecord, GateResult, GateTree, RoundLife, Timestamp};
use crate::status::{ItemStatus, TaskStatus};

fn ts(text: &str) -> Timestamp {
    text.parse().expect("valid test timestamp")
}

fn sample_team() -> TeamSummaryFacts {
    TeamSummaryFacts {
        id: "team-20261117-200000-aaaa".parse::<TeamId>().expect("valid team id"),
        repo: "team-agents".parse::<RepoName>().expect("valid repo name"),
        items: vec![ItemSummaryFacts {
            id: "1.1".parse::<ItemId>().expect("valid item id"),
            title: "Summary renderer".to_owned(),
            phase: ItemStatus::InProgress,
            assignee: Some("gemini-1".parse::<AgentName>().expect("valid agent name")),
        }],
        rounds: vec![RoundSummaryFacts {
            id: "round-20261117-200000-rrrr".parse::<RoundId>().expect("valid round id"),
            item: Some("1.1".parse::<ItemId>().expect("valid item id")),
            opened_at: ts("2026-11-17T19:00:00Z"),
            status: RoundLife::Open,
        }],
    }
}

fn sample_task() -> TaskSummaryFacts {
    TaskSummaryFacts {
        id: "task-20261117-200000-tttt".parse::<TaskId>().expect("valid task id"),
        agent: "gemini-1".parse::<AgentName>().expect("valid agent name"),
        role: Role::Member,
        status: TaskStatus::Running,
        run_count: 2,
        last_run_started: Some(ts("2026-11-17T19:30:00Z")),
        last_run_ended: None,
        last_activity: Some(ts("2026-11-17T19:45:00Z")),
        last_run_end_detail: Some("Run 2 running".to_owned()),
        tools: ToolCalls {
            serena: 12,
            shell: 160,
            other: 42,
        },
        earlier_tools: Vec::new(),
        reminder: None,
        questions: Some(QuestionsSummaryFacts {
            has_unanswered: false,
            content: "All answered".to_owned(),
        }),
    }
}

fn sample_git() -> GitWorktreeSummary {
    GitWorktreeSummary {
        task_id: "task-20261117-200000-tttt".parse::<TaskId>().expect("valid task id"),
        branch: "feature/test".parse::<BranchName>().expect("valid branch name"),
        tip: "0123456789abcdef0123456789abcdef01234567"
            .parse::<CommitId>()
            .expect("valid commit id"),
        origin_tip: Some(
            "0123456789abcdef0123456789abcdef01234567"
                .parse::<CommitId>()
                .expect("valid commit id"),
        ),
        commits_over_base: vec![GitCommitSummaryFacts {
            id: "0123456789abcdef0123456789abcdef01234567"
                .parse::<CommitId>()
                .expect("valid commit id"),
            author: "Dev <dev@example.com>".to_owned(),
            time: ts("2026-11-17T19:35:00Z"),
            subject: "First commit".to_owned(),
        }],
        uncommitted_files: vec![PathBuf::from("crates/agent/src/test.rs")],
        harness_refs: vec!["refs/team-agents/heads/test".to_owned()],
        lead_contains_tip: Some(true),
        newest_untracked: vec![UntrackedFileSummaryFacts {
            path: PathBuf::from("test.log"),
            size_bytes: 1024,
            modified: Some(ts("2026-11-17T19:40:00Z")),
        }],
    }
}

fn sample_input() -> SummaryInput {
    SummaryInput {
        collected_at: ts("2026-11-17T20:00:00Z"),
        anomalies: vec![],
        daemon: Some(DaemonSummary {
            pid: 12345,
            started_at: Some(ts("2026-11-17T18:00:00Z")),
            cmdline: vec!["agent".to_owned(), "daemon".to_owned()],
            env_var_names: vec!["PATH".to_owned(), "HOME".to_owned()],
            exe_path: "/usr/local/bin/agent".to_owned(),
            disk_newer_than_process: false,
            version: "0.1.0".to_owned(),
        }),
        command_version: "agent 0.1.0".to_owned(),
        team: sample_team(),
        tasks: vec![sample_task()],
        git: vec![sample_git()],
        gate: vec![TaskGateSummary {
            task_id: "task-20261117-200000-tttt".parse::<TaskId>().expect("valid task id"),
            record: Some(GateRecord {
                tree: GateTree::Clean,
                result: GateResult {
                    head: "0123456789abcdef0123456789abcdef01234567"
                        .parse::<CommitId>()
                        .expect("valid commit id"),
                    finished_at: ts("2026-11-17T19:50:00Z"),
                    outcome: GateOutcome::Passed,
                    log: "/tmp/gate.log".parse::<AbsolutePath>().expect("valid path"),
                    check: None,
                },
            }),
            recent_output_tails: vec!["Gate passed with zero findings".to_owned()],
        }],
        history_tail: Some("Round opened".to_owned()),
        daemon_log_lines: Some(vec!["2026-11-17 19:00:00 [info] round started".to_owned()]),
        bus_messages: vec!["[#1] agentbus: team created".to_owned()],
        notifications: vec!["Notification: round active".to_owned()],
        configuration: None,
        secret_keys: vec![],
        machine: MachineSummary {
            load_avg: Some((0.5, 0.4, 0.3)),
            memory_total_bytes: Some(16_000_000_000),
            memory_available_bytes: Some(8_000_000_000),
            swap_total_bytes: Some(4_000_000_000),
            swap_free_bytes: Some(2_000_000_000),
            home_fs: Some(FsUsageSummary {
                space_percent: Some(45),
                inode_percent: Some(20),
            }),
            temp_fs: Some(FsUsageSummary {
                space_percent: Some(10),
                inode_percent: Some(5),
            }),
            daemon_descendants: vec![],
            daemon_descendant_pids: vec![12346, 12347],
            tasks_dir_bytes: Some(50_000_000),
            worktrees_dir_bytes: Some(120_000_000),
        },
        unreadable_parts: vec![],
    }
}

#[test]
fn sections_in_exact_order_and_present() {
    let input = sample_input();
    let zone = Zone::Fixed(UtcOffset::from_hms(1, 0, 0).expect("valid offset"));

    let summary = render_summary(&input, zone).expect("mandatory summary facts fit");

    let mut last_idx = 0;
    for section in SummarySection::ALL {
        let heading = section.heading();
        let remaining = summary.get(last_idx..).expect("valid char boundary");
        let found = remaining.find(heading).unwrap_or_else(|| {
            panic!("missing or out-of-order section heading: {heading}");
        });
        last_idx += found + heading.len();
    }
}

#[test]
fn anomalies_empty_shows_none_of_the_known_ones() {
    let mut input = sample_input();
    input.anomalies.clear();
    let zone = Zone::Fixed(UtcOffset::UTC);

    let summary = render_summary(&input, zone).expect("mandatory summary facts fit");

    assert!(summary.contains("none of the known ones"));
}

#[test]
fn anomalies_with_entries_renders_messages_and_commands() {
    let mut input = sample_input();
    input.anomalies = vec![
        SummaryAnomaly {
            message: "a task is failed".to_owned(),
            command: Some("agent retry task-20261117-200000-tttt".to_owned()),
        },
        SummaryAnomaly {
            message: "filesystem is nearly full".to_owned(),
            command: None,
        },
    ];
    let zone = Zone::Fixed(UtcOffset::UTC);

    let summary = render_summary(&input, zone).expect("mandatory summary facts fit");

    assert!(!summary.contains("none of the known ones"));
    assert!(summary.contains("a task is failed"));
    assert!(summary.contains("agent retry task-20261117-200000-tttt"));
    assert!(summary.contains("filesystem is nearly full"));
}

#[test]
fn task_table_computes_minutes_since_activity_and_saturates_future() {
    let mut input = sample_input();
    // Task 1: active 15 minutes before now (19:45 vs 20:00)
    input.tasks.first_mut().expect("first task").last_activity = Some(ts("2026-11-17T19:45:00Z"));

    // Task 2: active 5 minutes in the future (20:05 vs 20:00) -> should saturate at 0
    let mut task2 = input.tasks.first().expect("first task").clone();
    task2.id = "task-20261117-200000-2222".parse().expect("valid task id");
    task2.last_activity = Some(ts("2026-11-17T20:05:00Z"));
    input.tasks.push(task2);

    let zone = Zone::Fixed(UtcOffset::UTC);

    let summary = render_summary(&input, zone).expect("mandatory summary facts fit");

    assert!(summary.contains("| 15 min |"));
    assert!(summary.contains("| 0 min |"));
}

#[test]
fn timestamps_formatted_in_utc_and_local_offset() {
    let input = sample_input();
    // Offset +02:00
    let offset_plus = UtcOffset::from_hms(2, 0, 0).expect("valid offset");
    let summary_plus = render_summary(&input, Zone::Fixed(offset_plus)).expect("mandatory summary facts fit");

    assert!(summary_plus.contains("2026-11-17 22:00:00"));

    // Offset -05:00
    let offset_minus = UtcOffset::from_hms(-5, 0, 0).expect("valid offset");
    let summary_minus = render_summary(&input, Zone::Fixed(offset_minus)).expect("mandatory summary facts fit");

    assert!(summary_minus.contains("2026-11-17 15:00:00"));
}

#[test]
fn daemon_unreachable_renders_daemon_does_not_answer() {
    let mut input = sample_input();
    input.daemon = None;
    let zone = Zone::Fixed(UtcOffset::UTC);

    let summary = render_summary(&input, zone).expect("mandatory summary facts fit");

    assert!(summary.contains("The daemon does not answer (unreachable).\n"));
}

#[test]
fn large_content_truncated_under_100k_bytes_keeps_tail_and_preserves_headings() {
    let mut input = sample_input();
    // Add 120KB of daemon log content
    let huge_chunk = "Log line entry with multibyte unicode characters 🦀 and details\n".repeat(2000);
    input.daemon_log_lines = Some(vec![huge_chunk]);

    let zone = Zone::Fixed(UtcOffset::UTC);

    let summary = render_summary(&input, zone).expect("mandatory summary facts fit");

    assert!(
        summary.len() < MAX_SUMMARY_BYTES,
        "summary len {} must be < {}",
        summary.len(),
        MAX_SUMMARY_BYTES
    );
    assert!(summary.contains(CUT_MARKER.trim()), "summary must contain cut marker");

    // All section headings must still be preserved
    for section in SummarySection::ALL {
        assert!(
            summary.contains(section.heading()),
            "heading {} must be preserved after truncation",
            section.heading()
        );
    }
}

#[test]
fn unreadable_parts_named_in_summary() {
    let mut input = sample_input();
    input.unreadable_parts = vec![UnreadablePartSummary {
        section: crate::debug_summary::SummarySection::Machine,
        name: "daemon.log".to_owned(),
        reason: "permission denied".to_owned(),
    }];
    let zone = Zone::Fixed(UtcOffset::UTC);

    let summary = render_summary(&input, zone).expect("mandatory summary facts fit");

    assert!(summary.contains("daemon.log"));
    assert!(summary.contains("permission denied"));
}

#[test]
fn git_commits_include_author() {
    let input = sample_input();
    let zone = Zone::Fixed(UtcOffset::UTC);

    let summary = render_summary(&input, zone).expect("mandatory summary facts fit");

    assert!(
        summary.contains("Dev <dev@example.com>"),
        "summary must contain commit author"
    );
}

#[test]
fn format_time_includes_local_date_and_handles_midnight_crossing() {
    let mut input = sample_input();
    input.collected_at = ts("2026-11-17T23:30:00Z");
    let zone = Zone::Fixed(UtcOffset::from_hms(2, 0, 0).expect("valid offset"));

    let summary = render_summary(&input, zone).expect("mandatory summary facts fit");

    // UTC is 2026-11-17, local date after crossing midnight at +02:00 is 2026-11-18
    assert!(summary.contains("2026-11-18 01:30:00"));
}

#[test]
fn huge_early_content_keeps_all_12_headings() {
    let mut input = sample_input();
    // Huge task details (80KB) and huge anomalies (30KB)
    input.tasks.first_mut().expect("task").last_run_end_detail =
        Some("Very long task output detail with unicode 🚀\n".repeat(1500));
    input.anomalies = (0..500)
        .map(|i| SummaryAnomaly {
            message: format!("Anomaly {i}: deeply detailed problem with system 🔧"),
            command: Some(format!("agent fix-rule-{i}")),
        })
        .collect();

    let zone = Zone::Fixed(UtcOffset::UTC);

    let summary = render_summary(&input, zone).expect("mandatory summary facts fit");

    assert!(
        summary.len() < MAX_SUMMARY_BYTES,
        "summary len {} must be < {}",
        summary.len(),
        MAX_SUMMARY_BYTES
    );
    for section in SummarySection::ALL {
        assert!(
            summary.contains(section.heading()),
            "heading {} must be preserved despite huge early content",
            section.heading()
        );
    }
}

#[test]
fn daemon_log_lines_preserve_boundaries() {
    let mut input = sample_input();
    input.daemon_log_lines = Some(vec![
        "2026-11-17 19:00:00 [info] first line".to_owned(),
        "2026-11-17 19:00:01 [info] second line".to_owned(),
    ]);

    let zone = Zone::Fixed(UtcOffset::UTC);

    let summary = render_summary(&input, zone).expect("mandatory summary facts fit");

    assert!(summary.contains("first line\n2026-11-17 19:00:01 [info] second line"));
}

#[cfg(unix)]
#[test]
fn git_paths_preserve_non_utf8_bytes_in_changed_and_untracked_names() {
    use std::os::unix::ffi::OsStringExt;

    let mut input = sample_input();
    let path = std::path::PathBuf::from(std::ffi::OsString::from_vec(b"log-\xff".to_vec()));
    let git = input.git.first_mut().expect("worktree");
    git.uncommitted_files = vec![path.clone()];
    git.newest_untracked.first_mut().expect("untracked file").path = path;

    let summary = render_summary(&input, Zone::Fixed(UtcOffset::UTC)).expect("mandatory summary facts fit");

    assert_eq!(summary.matches(r"log-\xFF").count(), 2);
    assert!(!summary.contains('\u{fffd}'));
}

#[test]
fn gate_records_include_full_commit_finished_time_and_log_path() {
    let input = sample_input();
    let zone = Zone::Fixed(UtcOffset::UTC);

    let summary = render_summary(&input, zone).expect("mandatory summary facts fit");

    assert!(
        summary.contains("0123456789abcdef0123456789abcdef01234567"),
        "gate section must include full commit hash"
    );
    assert!(
        summary.contains("/tmp/gate.log"),
        "gate section must include gate log path"
    );
    assert!(
        summary.contains("2026-11-17 19:50:00"),
        "gate section must include finished timestamp"
    );
}

#[test]
fn format_time_handles_offset_seconds_and_extreme_timestamp_fallback() {
    let mut input = sample_input();
    input.collected_at = ts("2026-11-17T20:00:00Z");
    let offset_seconds = UtcOffset::from_hms(2, 30, 15).expect("valid offset with seconds");

    let summary = render_summary(&input, Zone::Fixed(offset_seconds)).expect("mandatory summary facts fit");
    assert!(
        summary.contains("2026-11-17 22:30:15") && !summary.contains("+02:30:15"),
        "the local time is shown with the offset's seconds applied and no offset after it"
    );

    // Extreme timestamps: year 0000 with negative offset underflows
    let early = ts("0000-01-01T00:00:00Z");
    let extreme_neg = UtcOffset::from_hms(-12, 0, 0).expect("valid negative offset");
    let formatted_early = format_time(early, Zone::Fixed(extreme_neg));
    assert!(
        formatted_early.ends_with(" UTC"),
        "a local time the years cannot hold is shown in UTC, marked, without panicking"
    );

    // Extreme timestamps: year 9999 with positive offset overflows
    let late = ts("9999-12-31T23:59:59Z");
    let extreme_pos = UtcOffset::from_hms(14, 0, 0).expect("valid positive offset");
    let formatted_late = format_time(late, Zone::Fixed(extreme_pos));
    assert!(
        formatted_late.ends_with(" UTC"),
        "a local time the years cannot hold is shown in UTC, marked, without panicking"
    );
}

#[test]
fn filesystem_values_above_100_percent_render_raw_observed() {
    let mut input = sample_input();
    input.machine.home_fs = Some(FsUsageSummary {
        space_percent: Some(105),
        inode_percent: Some(110),
    });
    let zone = Zone::Fixed(UtcOffset::UTC);

    let summary = render_summary(&input, zone).expect("mandatory summary facts fit");

    assert!(
        summary.contains("105% space, 110% inodes"),
        "must render raw observed filesystem percentage above 100%"
    );
}

#[test]
fn newer_executable_and_closed_round_are_rendered_with_context() {
    let mut input = sample_input();
    input.daemon.as_mut().unwrap().disk_newer_than_process = true;
    input.team.rounds.first_mut().unwrap().status = RoundLife::Closed {
        at: ts("2026-11-17T19:55:00Z"),
        how: crate::state::RoundEnd::Approved,
    };
    let summary = render_summary(&input, Zone::Fixed(UtcOffset::UTC)).expect("mandatory summary facts fit");
    assert!(summary.contains("  (Warning: binary on disk is newer than running process)\n"));
    assert!(summary.contains("closed (approved) at 2026-11-17 19:55:00"));
}

#[test]
fn gate_tree_outcomes_and_missing_record_are_rendered_exactly() {
    for (outcome, expected) in [
        (
            GateOutcome::Failed {
                exit_code: std::num::NonZeroI32::new(17).unwrap(),
            },
            "failed (exit 17)",
        ),
        (GateOutcome::TimedOut, "timed out"),
    ] {
        let mut input = sample_input();
        let record = input.gate.first_mut().unwrap().record.as_mut().unwrap();
        record.tree = GateTree::NotClean;
        record.result.outcome = outcome;
        let summary = render_summary(&input, Zone::Fixed(UtcOffset::UTC)).expect("mandatory summary facts fit");
        assert!(summary.contains(&format!(
            "- Record: Commit `0123456789abcdef0123456789abcdef01234567`, tree dirty, outcome: {expected}\n"
        )));
    }
    let mut input = sample_input();
    input.gate.first_mut().unwrap().record = None;
    let summary = render_summary(&input, Zone::Fixed(UtcOffset::UTC)).expect("mandatory summary facts fit");
    assert!(summary.contains("- Record: none\n- Recent gate outputs:\n"));
}

#[test]
fn every_distinct_anomaly_is_retained_once_even_above_old_section_budget() {
    let mut input = sample_input();
    input.anomalies = (0..500)
        .map(|i| SummaryAnomaly {
            message: format!("unique anomaly {i}: missing branch integration"),
            command: None,
        })
        .collect();
    input.anomalies.push(input.anomalies.first().unwrap().clone());
    let summary = render_summary(&input, Zone::Fixed(UtcOffset::UTC)).unwrap();
    for anomaly in &input.anomalies {
        assert_eq!(
            summary
                .lines()
                .filter(|line| *line == format!("- {}", anomaly.message))
                .count(),
            1
        );
    }
}

#[test]
fn short_document_keeps_text_above_old_per_section_limit_without_cutting() {
    let mut input = sample_input();
    let history = format!("history start\n{}history end", "complete line\n".repeat(1500));
    input.history_tail = Some(history.clone());
    let summary = render_summary(&input, Zone::Fixed(UtcOffset::UTC)).unwrap();
    assert!(summary.contains(&history));
    assert!(!summary.contains(CUT_MARKER));
}

#[test]
fn long_individual_tails_preserve_every_task_gate_record_and_fence() {
    let mut input = sample_input();
    let detail = format!("{}RUN-END", "long output 🦀\n".repeat(20_000));
    input.tasks.first_mut().unwrap().last_run_end_detail = Some(detail.clone());
    input.tasks.first_mut().unwrap().questions.as_mut().unwrap().content = format!("{detail}ANSWER-END");
    let mut second = sample_task();
    second.id = "task-20261117-200000-2222".parse().unwrap();
    input.tasks.push(second.clone());
    let first_gate = input.gate.first_mut().unwrap();
    first_gate.recent_output_tails = vec![
        "discard-fourth-oldest".to_owned(),
        format!("{detail}GATE-1-END"),
        format!("{detail}GATE-2-END"),
        format!("{detail}GATE-3-END"),
    ];
    let mut second_gate = first_gate.clone();
    second_gate.task_id = second.id;
    second_gate.recent_output_tails.clear();
    input.gate.push(second_gate);
    input.history_tail = Some(format!("{detail}HISTORY-END"));
    input.daemon_log_lines = Some(vec![format!("{detail}DAEMON-END")]);
    input.bus_messages = vec![format!("{detail}BUS-END")];
    input.notifications = vec![format!("{detail}NOTIFICATION-END")];
    let summary = render_summary(&input, Zone::Fixed(UtcOffset::UTC)).unwrap();
    assert!(summary.len() < MAX_SUMMARY_BYTES);
    assert!(summary.contains(CUT_MARKER));
    for task in &input.tasks {
        assert!(summary.contains(&format!("### Task `{}` (`{}`)\n", task.id, task.agent)));
        assert!(summary.contains(&format!("### Gate for Task `{}`\n", task.id)));
    }
    assert_eq!(summary.matches("- Record: Commit").count(), 2);
    assert_eq!(summary.lines().filter(|line| *line == "```text").count(), 3);
    assert_eq!(summary.lines().filter(|line| *line == "```").count(), 3);
    assert!(!summary.contains("discard-fourth-oldest"));
    for end in [
        "RUN-END",
        "ANSWER-END",
        "GATE-1-END",
        "GATE-2-END",
        "GATE-3-END",
        "HISTORY-END",
        "DAEMON-END",
        "BUS-END",
        "NOTIFICATION-END",
    ] {
        assert!(summary.contains(end), "missing {end}");
    }
}

#[test]
fn task_table_header_and_all_rows_survive_large_task_counts() {
    let mut input = sample_input();
    input.tasks = (0..100)
        .map(|i| {
            let mut task = sample_task();
            task.id = format!("task-20261117-200000-{i:04}").parse().unwrap();
            task
        })
        .collect();
    let summary = render_summary(&input, Zone::Fixed(UtcOffset::UTC)).unwrap();
    assert!(
        summary.contains("| Task | Agent | Role | Status | Runs | Started | Ended | Last Activity | Minutes Since |\n")
    );
    for task in &input.tasks {
        assert_eq!(summary.matches(&format!("| {} |", task.id)).count(), 1);
    }
}

#[test]
fn mandatory_facts_over_budget_return_an_error_instead_of_dropping_anomalies() {
    let mut input = sample_input();
    input.anomalies = vec![SummaryAnomaly {
        message: "x".repeat(MAX_SUMMARY_BYTES),
        command: None,
    }];
    assert!(
        matches!(render_summary(&input, Zone::Fixed(UtcOffset::UTC)), Err(SummaryError::RequiredFactsTooLarge { required_bytes }) if required_bytes >= MAX_SUMMARY_BYTES)
    );
}

#[test]
fn status_and_phase_use_cli_display_spellings() {
    let input = sample_input();
    let summary = render_summary(&input, Zone::Fixed(UtcOffset::UTC)).unwrap();
    assert!(summary.contains("| member | running |"));
    assert!(summary.contains("| in_progress | gemini-1 |"));
}

#[test]
fn gate_log_path_escapes_quotes_losslessly() {
    let mut input = sample_input();
    input.gate.first_mut().unwrap().record.as_mut().unwrap().result.log = "/tmp/log-\"quoted\"".parse().unwrap();
    let summary = render_summary(&input, Zone::Fixed(UtcOffset::UTC)).unwrap();
    assert!(summary.contains(r#"Log: `"/tmp/log-\"quoted\""`"#));
}

/// Builds a document whose mandatory facts and minimal tails occupy exactly the requested bytes.
fn input_at_minimum_summary_bytes(required_bytes: usize, short_tail: &str) -> SummaryInput {
    let mut input = sample_input();
    input.tasks.clear();
    input.gate.clear();
    input.history_tail = Some(String::new());
    input.daemon_log_lines = None;
    input.bus_messages = vec![short_tail.to_owned()];
    input.notifications.clear();
    input.anomalies = vec![SummaryAnomaly {
        message: String::new(),
        command: None,
    }];
    let baseline = render_summary(&input, Zone::Fixed(UtcOffset::UTC)).unwrap().len();
    input.anomalies.first_mut().unwrap().message = "a".repeat(required_bytes - baseline - CUT_MARKER.len());
    input.history_tail = Some("history".repeat(MAX_SUMMARY_BYTES));
    input
}

#[test]
fn summary_budget_one_byte_below_limit_preserves_short_tail_and_exact_cut_marker() {
    for short_tail in ["", "tiny", "🦀"] {
        let input = input_at_minimum_summary_bytes(MAX_SUMMARY_BYTES - 1, short_tail);
        let summary = render_summary(&input, Zone::Fixed(UtcOffset::UTC)).unwrap();
        assert_eq!(summary.len(), MAX_SUMMARY_BYTES - 1);
        assert_eq!(summary.matches(CUT_MARKER).count(), 1);
        let bus = summary.split(SummarySection::Bus.heading()).nth(1).unwrap();
        assert!(bus.starts_with(&format!("\n\n- {short_tail}\n")));
    }
}

#[test]
fn summary_budget_at_limit_returns_exact_required_bytes_with_short_and_long_tails() {
    for short_tail in ["", "tiny", "🦀"] {
        let input = input_at_minimum_summary_bytes(MAX_SUMMARY_BYTES, short_tail);
        assert_eq!(
            render_summary(&input, Zone::Fixed(UtcOffset::UTC)),
            Err(SummaryError::RequiredFactsTooLarge {
                required_bytes: MAX_SUMMARY_BYTES,
            })
        );
    }
}

#[test]
fn machine_section_renders_all_metrics_without_not_collected() {
    let mut input = sample_input();
    input.machine.load_avg = Some((0.10, 0.20, 0.30));
    input.machine.memory_total_bytes = Some(16_000_000_000);
    input.machine.memory_available_bytes = Some(8_000_000_000);
    input.machine.swap_total_bytes = Some(4_000_000_000);
    input.machine.swap_free_bytes = Some(2_000_000_000);
    input.machine.home_fs = Some(crate::debug_summary::FsUsageSummary {
        space_percent: Some(50),
        inode_percent: Some(25),
    });
    input.machine.temp_fs = Some(crate::debug_summary::FsUsageSummary {
        space_percent: Some(10),
        inode_percent: Some(5),
    });
    input.machine.daemon_descendants = vec![
        DescendantProcessSummary {
            pid: 101,
            age_seconds: Some(42),
            cmdline: vec!["agent".to_owned(), "worker".to_owned()],
        },
        DescendantProcessSummary {
            pid: 102,
            age_seconds: None,
            cmdline: vec!["sleep".to_owned()],
        },
    ];
    input.machine.daemon_descendant_pids = vec![101, 102];
    input.machine.tasks_dir_bytes = Some(1024);
    input.machine.worktrees_dir_bytes = Some(2048);

    let rendered = render_summary(&input, Zone::Fixed(UtcOffset::UTC)).unwrap();
    assert!(rendered.contains("Summary renderer"));
    assert!(rendered.contains("none of the known ones"));
    let machine_section = rendered
        .split("## Machine and Resources")
        .nth(1)
        .unwrap()
        .split("##")
        .next()
        .unwrap();

    assert!(
        machine_section.contains("- Load average: 0.10, 0.20, 0.30"),
        "{machine_section}"
    );
    assert!(
        machine_section.contains("- Memory: 8000000000 / 16000000000 bytes available"),
        "{machine_section}"
    );
    assert!(
        machine_section.contains("- Swap: 2000000000 / 4000000000 bytes free"),
        "{machine_section}"
    );
    assert!(
        machine_section.contains("- Home filesystem: 50% space, 25% inodes"),
        "{machine_section}"
    );
    assert!(
        machine_section.contains("- Temp filesystem: 10% space, 5% inodes"),
        "{machine_section}"
    );
    assert!(
        machine_section.contains("PID 101: age 42s, cmdline: agent worker"),
        "{machine_section}"
    );
    assert!(
        machine_section.contains("PID 102: age unknown, cmdline: sleep"),
        "{machine_section}"
    );
    assert!(
        machine_section.contains("- Tasks directory size: 1024 bytes"),
        "{machine_section}"
    );
    assert!(
        machine_section.contains("- Worktrees directory size: 2048 bytes"),
        "{machine_section}"
    );
    assert!(!rendered.contains("Not collected in this version."), "{rendered}");
}

#[test]
fn machine_section_renders_none_when_no_daemon_descendants() {
    let mut input = sample_input();
    input.machine.daemon_descendants = vec![];
    let rendered = render_summary(&input, Zone::Fixed(UtcOffset::UTC)).unwrap();
    let machine_section = rendered
        .split("## Machine and Resources")
        .nth(1)
        .unwrap()
        .split("##")
        .next()
        .unwrap();
    assert!(
        machine_section.contains("- Daemon descendants: none"),
        "{machine_section}"
    );
}

#[test]
fn machine_section_preserves_collection_failures_without_deferred_notice() {
    let mut input = sample_input();
    input.machine.load_avg = None;
    input.unreadable_parts.push(UnreadablePartSummary {
        section: crate::debug_summary::SummarySection::Machine,
        name: "loadavg".into(),
        reason: "permission denied".into(),
    });
    let rendered = render_summary(&input, Zone::Fixed(UtcOffset::UTC)).unwrap();
    assert!(!rendered.contains("Not collected in this version."));
    assert!(rendered.contains("### Unreadable Parts\n\n- `loadavg`: permission denied"));
    assert!(rendered.contains("- Load average: unknown"));
}

#[test]
fn untracked_files_metadata_renders_counts_and_entries() {
    let mut input = sample_input();
    input.git[0].newest_untracked.clear();
    let summary = render_summary(&input, Zone::Fixed(UtcOffset::UTC)).unwrap();
    assert!(!summary.contains("Untracked file metadata: Not collected in this version."));
    assert!(summary.contains("- Untracked files (newest 0):"));
    assert!(summary.contains("Commits over base"));
}

#[test]
fn redacts_optional_text_before_truncation_and_byte_budgeting() {
    let mut input = sample_input();
    input.history_tail = Some("xy".repeat(100_000));
    let mut expected = input.clone();
    expected.history_tail = Some("<cut>".repeat(100_000));
    assert_eq!(
        render_redacted_summary(&input, Zone::Fixed(UtcOffset::UTC), |text| text.replace("xy", "<cut>")),
        render_summary(&expected, Zone::Fixed(UtcOffset::UTC))
    );
}

#[test]
fn redacted_diagnostic_paths_are_plain_and_unread_history_is_named_in_its_section() {
    let mut input = sample_input();
    input.git[0].uncommitted_files = vec![PathBuf::from("café file.txt")];
    input.gate[0].record.as_mut().unwrap().result.log = "/tmp/gate.log".parse().unwrap();
    input.history_tail = None;
    input.unreadable_parts.push(UnreadablePartSummary {
        section: crate::debug_summary::SummarySection::HistoryTail,
        name: "team history".into(),
        reason: "database unavailable".into(),
    });
    let summary = render_command_summary(
        &input,
        Zone::Fixed(UtcOffset::from_hms(2, 0, 0).unwrap()),
        str::to_owned,
    )
    .unwrap();
    assert!(summary.contains("Uncommitted files (1): café file.txt"), "{summary}");
    assert!(summary.contains("Log: `/tmp/gate.log`"), "{summary}");
    let history = summary
        .split("## Team History")
        .nth(1)
        .unwrap()
        .split("## Daemon Log")
        .next()
        .unwrap();
    assert!(
        history.contains("Could not read team history: database unavailable"),
        "{history}"
    );
    assert!(!history.contains("No history recorded"));
    assert!(!summary.contains("+02:00"), "{summary}");
}

#[test]
fn removed_worktree_notice_is_once_in_git_section_without_an_anomaly() {
    let input = sample_input();
    let notice = "Worktrees for the merged round were removed; retained branches were read from the clone.";
    let summary =
        render_command_summary_with_git_notice(&input, Zone::Fixed(UtcOffset::UTC), str::to_owned, Some(notice))
            .expect("summary fits");
    let git = summary.split("## Git Worktrees").nth(1).expect("git section");
    assert_eq!(summary.matches(notice).count(), 1);
    assert!(git.starts_with(&format!("\n\n{notice}\n")), "{git}");
}

#[test]
fn review_daemon_bounds_variable_process_text_without_losing_required_facts() {
    let mut input = sample_input();
    let daemon = input.daemon.as_mut().unwrap();
    daemon.cmdline = vec![format!("{}COMMAND-END", "x".repeat(110_000))];
    daemon.version = "v".repeat(110_000);
    daemon.env_var_names = vec!["ENV".repeat(40_000)];
    daemon.exe_path = format!("/{}", "path".repeat(30_000));

    let result = render_summary(&input, Zone::Fixed(UtcOffset::UTC));
    assert_eq!(result.as_ref().map(|text| text.len() < MAX_SUMMARY_BYTES), Ok(true));
    let text = result.unwrap();

    assert!(text.contains("- PID: 12345"));
    assert!(text.contains("COMMAND-END"));
    assert!(text.contains(CUT_MARKER.trim()));
}

#[test]
fn review_daemon_explains_an_existing_log_with_no_matching_lines() {
    let mut input = sample_input();
    input.daemon_log_lines = Some(Vec::new());

    let text = render_summary(&input, Zone::Fixed(UtcOffset::UTC)).unwrap();

    assert!(text.contains("No daemon log lines about the team and no recent warnings."));
}

#[test]
fn unreadable_sections_use_the_typed_destination_instead_of_the_display_name() {
    let mut input = sample_input();
    input.history_tail = None;
    input.unreadable_parts.push(UnreadablePartSummary {
        section: SummarySection::HistoryTail,
        name: "retained event archive".into(),
        reason: "permission denied".into(),
    });
    let summary = render_summary(&input, Zone::Fixed(UtcOffset::UTC)).unwrap();
    let history = summary
        .split(SummarySection::HistoryTail.heading())
        .nth(1)
        .unwrap()
        .split("\n## ")
        .next()
        .unwrap();
    assert!(
        history.contains("Could not read retained event archive: permission denied"),
        "{history}"
    );
    assert!(!history.contains("No history recorded"));
}

#[test]
fn partial_section_failure_preserves_collected_machine_facts() {
    let input = sample_input();
    let baseline = render_summary(&input, Zone::Fixed(UtcOffset::UTC)).unwrap();
    let mut partial = input;
    partial.unreadable_parts.push(UnreadablePartSummary {
        section: SummarySection::Machine,
        name: "swap".into(),
        reason: "permission denied".into(),
    });
    let summary = render_summary(&partial, Zone::Fixed(UtcOffset::UTC)).unwrap();
    let facts = baseline.split("## Machine and Resources\n\n").nth(1).unwrap();
    assert!(summary.contains(facts.trim()), "{summary}");
    assert!(summary.contains("Could not read swap: permission denied"));
}

#[test]
fn summary_shows_command_version_beside_daemon_version() {
    let mut input = sample_input();
    input.command_version = "agent 0.2.0".to_owned();
    if let Some(d) = input.daemon.as_mut() {
        d.version = "agent 0.1.0".to_owned();
    }
    let summary = render_summary(&input, Zone::Fixed(UtcOffset::UTC)).unwrap();
    assert!(summary.contains("- Command version: agent 0.2.0"), "{summary}");
    assert!(summary.contains("- Daemon version: agent 0.1.0"), "{summary}");
}

#[test]
fn summary_shows_single_command_version_when_daemon_unreachable() {
    let mut input = sample_input();
    input.daemon = None;
    input.command_version = "agent 0.2.0".to_owned();
    let summary = render_summary(&input, Zone::Fixed(UtcOffset::UTC)).unwrap();
    assert!(summary.contains("- Command version: agent 0.2.0"), "{summary}");
    assert!(!summary.contains("- Daemon version:"), "{summary}");
}

#[test]
fn daemon_section_renders_configuration_and_secret_keys() {
    let mut input = sample_input();
    input.configuration = Some("agents.toml".into());
    input.secret_keys = vec!["github_token".into(), "agent_env.API_KEY".into()];
    let summary = render_summary(&input, Zone::Fixed(UtcOffset::UTC)).unwrap();
    let daemon_section = summary
        .split("## Daemon and Versions")
        .nth(1)
        .unwrap()
        .split("##")
        .next()
        .unwrap();
    assert!(daemon_section.contains("- Configuration: agents.toml"));
    assert!(daemon_section.contains("- Secret keys: github_token, agent_env.API_KEY"));
}

#[test]
fn unreadable_configuration_preserves_daemon_facts_in_daemon_section() {
    let mut input = sample_input();
    input.unreadable_parts.push(UnreadablePartSummary {
        section: SummarySection::DaemonAndVersions,
        name: "configuration".into(),
        reason: "file missing".into(),
    });
    let summary = render_summary(&input, Zone::Fixed(UtcOffset::UTC)).unwrap();
    let daemon_section = summary
        .split("## Daemon and Versions")
        .nth(1)
        .unwrap()
        .split("##")
        .next()
        .unwrap();
    assert!(daemon_section.contains("Could not read configuration: file missing"));
    assert!(daemon_section.contains("- PID: 12345"));
    assert!(daemon_section.contains("- Command version: agent 0.1.0"));
}

#[test]
fn daemon_section_renders_configuration_content_with_settings_and_values() {
    let mut input = sample_input();
    input.configuration = Some("[agents.codex-1]\ncli = \"codex\"\nmodel = \"medium\"".into());
    input.secret_keys = vec!["github_token".into()];
    let summary = render_summary(&input, Zone::Fixed(UtcOffset::UTC)).unwrap();
    let daemon_section = summary
        .split("## Daemon and Versions")
        .nth(1)
        .unwrap()
        .split("##")
        .next()
        .unwrap();
    assert!(daemon_section.contains("- Configuration:"));
    assert!(daemon_section.contains("cli = \"codex\""));
    assert!(daemon_section.contains("model = \"medium\""));
}

#[test]
fn unreadable_daemon_process_suppresses_unreachable_notice_while_retaining_other_facts() {
    let mut input = sample_input();
    input.daemon = None;
    input.unreadable_parts.push(UnreadablePartSummary {
        section: SummarySection::DaemonAndVersions,
        name: "daemon process".into(),
        reason: "permission denied".into(),
    });
    input.command_version = "agent 0.2.0".into();
    input.configuration = Some("[tiers]\nnormal = [\"codex-1\"]".into());
    input.secret_keys = vec!["API_KEY".into()];

    let summary = render_summary(&input, Zone::Fixed(UtcOffset::UTC)).unwrap();
    let daemon_section = summary
        .split("## Daemon and Versions")
        .nth(1)
        .unwrap()
        .split("##")
        .next()
        .unwrap();

    assert!(
        daemon_section.contains("Could not read daemon process: permission denied"),
        "{daemon_section}"
    );
    assert!(
        !daemon_section.contains("The daemon does not answer (unreachable)."),
        "{daemon_section}"
    );
    assert!(
        daemon_section.contains("- Command version: agent 0.2.0"),
        "{daemon_section}"
    );
    assert!(daemon_section.contains("- Configuration:"), "{daemon_section}");
    assert!(daemon_section.contains("normal = [\"codex-1\"]"), "{daemon_section}");
    assert!(daemon_section.contains("- Secret keys: API_KEY"), "{daemon_section}");
}

#[test]
fn bus_and_notifications_sections_coalesce_into_single_tail_preserving_newest_metadata() {
    let mut input = sample_input();
    input.bus_messages = (0..6000)
        .map(|i| format!("[2026-11-18 10:00:00] agent-1 → all (chat): message {i}"))
        .collect();
    input.notifications = (0..6000).map(|i| format!("Notification {i}: task active")).collect();

    let summary = render_summary(&input, Zone::Fixed(UtcOffset::UTC))
        .expect("large bus and notification lists must fit within document tail budget without failing");

    let bus_section = summary
        .split("## Bus Messages")
        .nth(1)
        .unwrap()
        .split("##")
        .next()
        .unwrap();
    assert!(bus_section.contains(CUT_MARKER.trim()), "{bus_section}");
    assert!(
        bus_section.contains("- [2026-11-18 10:00:00] agent-1 → all (chat): message 5999"),
        "{bus_section}"
    );

    let notif_section = summary
        .split("## Notifications")
        .nth(1)
        .unwrap()
        .split("##")
        .next()
        .unwrap();
    assert!(notif_section.contains(CUT_MARKER.trim()), "{notif_section}");
    assert!(
        notif_section.contains("- Notification 5999: task active"),
        "{notif_section}"
    );
}

#[test]
fn oversized_configuration_is_bounded_by_tail_budget_with_cut_marker() {
    let mut input = sample_input();
    let large_config = format!("[settings]\n{}", "key = \"value\"\n".repeat(6000));
    input.configuration = Some(large_config);
    input.secret_keys = vec!["API_KEY".into()];

    let summary = render_summary(&input, Zone::Fixed(UtcOffset::UTC))
        .expect("oversized configuration must be bounded through tail budget without error");
    let daemon_section = summary
        .split("## Daemon and Versions")
        .nth(1)
        .unwrap()
        .split("##")
        .next()
        .unwrap();

    assert!(daemon_section.contains("- Configuration:"), "{daemon_section}");
    assert!(daemon_section.contains(CUT_MARKER.trim()), "{daemon_section}");
    assert!(daemon_section.contains("key = \"value\""), "{daemon_section}");
    assert!(daemon_section.contains("- Secret keys: API_KEY"), "{daemon_section}");
}

#[test]
fn machine_descendants_are_unknown_when_their_collection_failed() {
    let mut input = sample_input();
    input.machine.daemon_descendants.clear();
    input.unreadable_parts.push(UnreadablePartSummary {
        section: SummarySection::Machine,
        name: "daemon descendants".to_owned(),
        reason: "procfs permission denied".to_owned(),
    });
    let rendered = render_summary(&input, Zone::Fixed(UtcOffset::UTC)).unwrap();
    let descendant_line = rendered.lines().find(|line| line.starts_with("- Daemon descendants:"));
    assert_eq!(descendant_line, Some("- Daemon descendants: unknown"));
    assert!(rendered.contains("procfs permission denied"), "{rendered}");
}

#[test]
fn machine_preserves_observed_descendants_when_another_process_cannot_be_read() {
    let mut input = sample_input();
    input.machine.daemon_descendants.push(DescendantProcessSummary {
        pid: 101,
        age_seconds: Some(42),
        cmdline: vec!["agent".to_owned()],
    });
    input.unreadable_parts.push(UnreadablePartSummary {
        section: SummarySection::Machine,
        name: "daemon descendant 102".to_owned(),
        reason: "procfs permission denied".to_owned(),
    });
    let rendered = render_summary(&input, Zone::Fixed(UtcOffset::UTC)).unwrap();
    assert!(rendered.contains("  - PID 101: age 42s, cmdline: agent"), "{rendered}");
    assert!(rendered.contains("procfs permission denied"), "{rendered}");
}

#[test]
fn format_time_and_render_summary_write_single_zoned_local_timestamps() {
    let input = sample_input();
    let east = Zone::Fixed(UtcOffset::from_hms(1, 0, 0).expect("valid"));

    assert_eq!(
        format_time("2026-11-17T12:00:00Z".parse().expect("valid"), east),
        "2026-11-17 13:00:00"
    );
    let rendered = render_summary(&input, east).expect("render summary");
    assert!(rendered.contains("\nCollected at: 2026-11-17 21:00:00\n"), "{rendered}");
}

#[test]
fn a_run_tells_its_tool_calls_by_kind_or_that_it_recorded_none() {
    let mut input = sample_input();
    let zone = Zone::Fixed(UtcOffset::UTC);

    let counted = render_summary(&input, zone).expect("mandatory summary facts fit");
    assert!(
        counted.contains(
            "- Tool calls: 214 (serena 12, shell 160, other 42)\n- Serena reminder: none\n- Questions (unanswered: false):"
        ),
        "{counted}"
    );

    input.tasks[0].tools = ToolCalls::default();
    let none = render_summary(&input, zone).expect("mandatory summary facts fit");
    assert!(
        none.contains("- Tool calls: none recorded\n- Serena reminder: none\n- Questions (unanswered: false):"),
        "{none}"
    );

    input.tasks[0].tools = ToolCalls {
        serena: 1,
        shell: 0,
        other: 0,
    };
    let one = render_summary(&input, zone).expect("mandatory summary facts fit");
    assert!(one.contains("- Tool calls: 1 (serena 1, shell 0, other 0)\n"), "{one}");
}

#[test]
fn the_counted_tool_calls_are_the_sum_of_their_kinds_and_none_when_no_tool_was_named() {
    let cases = [
        (
            ToolCalls {
                serena: 12,
                shell: 160,
                other: 42,
            },
            Some(214),
        ),
        (
            ToolCalls {
                serena: 1,
                shell: 0,
                other: 0,
            },
            Some(1),
        ),
        (
            ToolCalls {
                serena: 0,
                shell: 7,
                other: 0,
            },
            Some(7),
        ),
        (
            ToolCalls {
                serena: 0,
                shell: 0,
                other: 3,
            },
            Some(3),
        ),
        (ToolCalls::default(), None),
    ];

    for (tools, expected) in cases {
        assert_eq!(tools.counted(), expected, "{tools:?}");
    }
}

#[test]
fn each_earlier_run_of_a_task_is_told_with_its_own_tool_calls_before_the_last_run() {
    let mut input = sample_input();
    let task = input.tasks.first_mut().expect("first task");
    task.earlier_tools = vec![
        RunToolCalls {
            run: "run-20261117-120001-a1b2".parse().expect("valid run id"),
            tools: ToolCalls {
                serena: 1,
                shell: 2,
                other: 3,
            },
            reminder: None,
        },
        RunToolCalls {
            run: "run-20261117-130001-c3d4".parse().expect("valid run id"),
            tools: ToolCalls::default(),
            reminder: None,
        },
    ];

    let summary = render_summary(&input, Zone::Fixed(UtcOffset::UTC)).expect("mandatory summary facts fit");

    let first = summary
        .find("- Tool calls of run `run-20261117-120001-a1b2`: 6 (serena 1, shell 2, other 3)")
        .expect("the first earlier run is told with its own count");
    let second = summary
        .find("- Tool calls of run `run-20261117-130001-c3d4`: none recorded")
        .expect("an earlier run without steps says none recorded");
    let last = summary
        .find("- Tool calls: 214 (serena 12, shell 160, other 42)")
        .expect("the last run is told after the earlier ones");
    assert!(first < second && second < last, "{summary}");
}

/// The section `## Accounts` of the summary of the sample input with `accounts`, up to the next section.
fn accounts_section(accounts: &[crate::account_view::AccountView]) -> String {
    let zone = Zone::Fixed(UtcOffset::from_hms(1, 0, 0).expect("valid offset"));
    let summary = render_command_summary_with_accounts(&sample_input(), accounts, zone, str::to_owned, None)
        .expect("mandatory summary facts fit");
    summary
        .split("## Accounts\n")
        .nth(1)
        .expect("the section is there")
        .split("\n## ")
        .next()
        .expect("a section has a body")
        .to_owned()
}

#[test]
fn accounts_section_lists_each_account_with_names_only() {
    let accounts = [
        crate::account_view::AccountView {
            name: "comp-claude".parse().expect("valid account"),
            owner: "comp".parse().expect("valid owner"),
            agents: vec![
                "comp-claude-1".parse().expect("valid agent"),
                "comp-inv-opus".parse().expect("valid agent"),
            ],
            env: vec!["CLAUDE_CONFIG_DIR".parse().expect("valid variable")],
            secrets: vec!["CLAUDE_CODE_OAUTH_TOKEN".parse().expect("valid variable")],
        },
        crate::account_view::AccountView {
            name: "mateusz-codex".parse().expect("valid account"),
            owner: "mateusz".parse().expect("valid owner"),
            agents: Vec::new(),
            env: Vec::new(),
            secrets: Vec::new(),
        },
    ];

    assert_eq!(
        accounts_section(&accounts),
        "
- `comp-claude` (owner `comp`)
  - Agents: comp-claude-1, comp-inv-opus
  - Environment variables: CLAUDE_CONFIG_DIR
  - Secret variables: CLAUDE_CODE_OAUTH_TOKEN
- `mateusz-codex` (owner `mateusz`)
  - Agents: none
  - Environment variables: none
  - Secret variables: none
"
    );
}

#[test]
fn accounts_section_without_accounts_says_so() {
    assert_eq!(accounts_section(&[]), "\nNo accounts are configured.\n");
}

#[test]
fn task_details_include_sandbox_line_when_present_and_omit_when_absent() {
    let input = sample_input();
    let task_id = input.tasks[0].id.clone();

    let empty = std::collections::BTreeMap::new();
    let without = render_command_summary_with_sandbox(&input, &[], &empty, Zone::Utc, str::to_owned, None)
        .expect("summary without sandbox");
    assert!(
        !without.contains("sandbox:"),
        "summary without sandbox must not print a sandbox line"
    );

    let mut sandbox = std::collections::BTreeMap::new();
    sandbox.insert(task_id, "sandbox: full (files, signals, abstract_sockets)".to_owned());
    let with = render_command_summary_with_sandbox(&input, &[], &sandbox, Zone::Utc, str::to_owned, None)
        .expect("summary with sandbox");
    assert!(
        with.contains("- sandbox: full (files, signals, abstract_sockets)\n"),
        "expected sandbox line in task details, got:\n{with}"
    );
}

#[test]
fn task_details_render_verification_policy_as_a_separate_bullet() {
    let input = sample_input();
    let sandbox = std::collections::BTreeMap::from([(
        input.tasks[0].id.clone(),
        "sandbox: writes (files)\nverify: sandbox=false keep_target=true".to_owned(),
    )]);
    let rendered =
        render_command_summary_with_sandbox(&input, &[], &sandbox, Zone::Utc, str::to_owned, None).expect("summary");
    let lines: Vec<_> = rendered
        .lines()
        .filter(|line| line.contains("sandbox:") || line.contains("verify:"))
        .collect();
    assert_eq!(
        lines,
        vec!["- sandbox: writes (files)", "- verify: sandbox=false keep_target=true"]
    );
}

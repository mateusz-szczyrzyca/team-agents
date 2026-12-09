//! Formatting, independent read ranges and output failure contracts.
use super::*;
use agent_core::{
    decide::ladder::Trouble,
    history::{EndKind, MaxTextBytes},
    kinds::{CliKind, Role},
    model_profile::{HandoverFact, HandoverReason, RoundFacts, RunFact, RunSpan, profile_rows},
    state::RoundEnd,
};
use agent_runtime::history::HistoryDb;
use serde_json::{Value, json};

fn at(s: &str) -> Timestamp {
    s.parse().unwrap()
}
fn rows() -> Vec<ProfileRow> {
    let rounds = (0..4)
        .map(|i| RoundFacts {
            round: format!("round-20261209-000000-aaa{i}").parse().unwrap(),
            owner: "model-a".parse().unwrap(),
            role: Role::Member,
            cli: CliKind::Codex,
            end: RoundEnd::Merged,
            opened: at("2026-12-09T00:00:00Z"),
            closed: at("2026-12-09T12:00:00Z"),
            draft_at: Some(at("2026-12-09T00:40:00Z")),
            ready_at: Some(at("2026-12-09T01:00:00Z")),
            review_asked_at: Some(at("2026-12-09T01:00:00Z")),
            approved_at: Some(at("2026-12-09T02:30:00Z")),
            fix_passes: 1,
            handovers: if i == 3 {
                vec![HandoverFact {
                    reason: HandoverReason::Known(Trouble::NoStatus),
                    owner_done_before: false,
                }]
            } else {
                vec![]
            },
            owner_runs: vec![RunSpan {
                started: at("2026-12-09T00:00:00Z"),
                ended: Some(at("2026-12-09T00:20:00Z")),
            }],
            gates_failed_before_pass: 1,
            checks_with_issues: 2,
            questions: 3,
            controls: 4,
            cost_usd: Some(1.25),
        })
        .collect::<Vec<_>>();
    profile_rows(&rounds, &runs())
}
fn runs() -> Vec<RunFact> {
    let run = |agent: &str, tokens| RunFact {
        agent: agent.parse().unwrap(),
        role: Role::Member,
        how: EndKind::Reported,
        tokens_written: tokens,
        last_context: tokens,
        tool_calls: 2,
        failed_calls: 1,
        calls_with_outcome: 2,
        commit_cuts: 1,
    };
    vec![
        run("model-b", None),
        run("model-a", Some(100)),
        run("model-a", Some(300)),
        run("model-a", None),
    ]
}

fn output(rows: &[ProfileRow], format: CallFormat) -> String {
    let mut out = vec![];
    print_rows(rows, &runs(), 7, format, &mut out).unwrap();
    String::from_utf8(out).unwrap()
}
#[test]
fn models_text_has_four_aligned_tables_ranked_rows_and_explanations() {
    let text = output(&rows(), CallFormat::Lines);
    for title in ["Delivery", "Time per item", "Runs and tokens", "Problems"] {
        assert_eq!(text.lines().filter(|line| *line == title).count(), 1);
    }
    let a = text.lines().filter(|l| l.starts_with("model-a")).collect::<Vec<_>>();
    let b = text.lines().filter(|l| l.starts_with("model-b")).collect::<Vec<_>>();
    assert_eq!(a.len(), 4);
    assert_eq!(b.len(), 4);
    assert_eq!(
        a[0].split_whitespace().collect::<Vec<_>>(),
        ["model-a", "member", "4", "3", "1", "0", "0", "75", "0", "1.0"]
    );
    assert_eq!(
        b[0].split_whitespace().collect::<Vec<_>>(),
        ["model-b", "member", "—", "—", "—", "—", "—", "—", "—", "—"]
    );
    assert_eq!(
        a[1].split_whitespace().collect::<Vec<_>>(),
        ["model-a", "member", "40", "60", "90", "720", "20", "1"]
    );
    assert!(a[2].contains("200 / 100 2/3"));
    assert!(a[2].contains("1.25"));
    assert!(a[2].contains("50 3/3"));
    assert!(text.contains("#501"));
    assert!(text.contains("provider"));
    for pair in text
        .lines()
        .filter(|l| l.starts_with("model-"))
        .collect::<Vec<_>>()
        .as_chunks::<2>()
        .0
    {
        assert!(pair[0].starts_with("model-a"));
        assert!(pair[1].starts_with("model-b"));
        assert_eq!(pair[0].find("member"), pair[1].find("member"));
    }
}
#[test]
fn models_json_prints_one_object_per_row_with_numbers_nulls_and_coverage() {
    let text = output(&rows(), CallFormat::Json);
    let rows = text
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["agent"], "model-a");
    assert_eq!(rows[0]["role"], "member");
    assert_eq!(rows[0]["score"], 75);
    assert_eq!(rows[1]["score"], Value::Null);
    assert_eq!(
        rows[0]["tokens_written"],
        json!({"average":200.0,"median":100,"reported":2})
    );
    assert_eq!(rows[0]["to_draft"], 40);
    assert_eq!(rows[0]["failed_tool_calls"], 50);
    assert_eq!(
        rows[1]["tokens_written"],
        json!({"average":null,"median":null,"reported":0})
    );
}
#[test]
fn models_empty_range_prints_sentence_for_text_and_no_json_rows() {
    assert_eq!(output(&[], CallFormat::Lines), "No runs in the last 7 days.\n");
    assert_eq!(output(&[], CallFormat::Json), "");
}
#[test]
fn models_loads_only_ended_runs_started_in_selected_days() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    drop(HistoryDb::open(&path, MaxTextBytes::default()).unwrap());
    let db = rusqlite::Connection::open(&path).unwrap();
    for (suffix, start, ended) in [
        ("aaaa", "2026-12-07T00:00:00Z", true),
        ("bbbb", "2026-12-06T23:59:59Z", true),
        ("cccc", "2026-12-09T00:00:00Z", true),
        ("dddd", "2026-12-08T10:00:00Z", false),
    ] {
        let run = format!("run-20261207-000000-{suffix}");
        db.execute("INSERT INTO runs (run,team,task,at,agent,tier,cli,role,why,prompt,worktree,branch,cut) VALUES (?1,'team-20261207-000000-aaaa','task-20261207-000000-aaaa',?2,?3,'normal','codex','member','first_run','p','/w','b','')", rusqlite::params![run,start,format!("model-{suffix}")]).unwrap();
        if ended {
            db.execute(
                "INSERT INTO run_ends (run,at,how,outcome,cut) VALUES (?1,'2026-12-09T01:00:00Z','reported','DONE','')",
                [&run],
            )
            .unwrap();
        }
    }
    let mut out = vec![];
    print(
        &path,
        2,
        at("2026-12-08T12:00:00Z"),
        Zone::Utc,
        CallFormat::Json,
        &mut out,
    )
    .unwrap();
    let values = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(values.len(), 1);
    assert_eq!(values[0]["agent"], "model-aaaa");
    let mut out = vec![];
    print(
        &path,
        0,
        at("2026-12-08T12:00:00Z"),
        Zone::Utc,
        CallFormat::Lines,
        &mut out,
    )
    .unwrap();
    assert_eq!(String::from_utf8(out).unwrap(), "No runs in the last 0 days.\n");
}
#[test]
fn models_reports_missing_history() {
    let dir = tempfile::tempdir().unwrap();
    let err = print(
        &dir.path().join("absent.db"),
        7,
        at("2026-12-09T12:00:00Z"),
        Zone::Utc,
        CallFormat::Lines,
        &mut vec![],
    )
    .unwrap_err();
    assert!(matches!(err, LogError::Read(_)));
}
#[test]
fn models_propagates_closed_output_and_flush_failure() {
    struct Broken {
        flush_only: bool,
    }
    impl Write for Broken {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if self.flush_only {
                Ok(buf.len())
            } else {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
    }
    for format in [CallFormat::Lines, CallFormat::Json] {
        for flush_only in [false, true] {
            let err = print_rows(&rows(), &runs(), 7, format, &mut Broken { flush_only }).unwrap_err();
            assert!(matches!(err, LogError::Output(source) if source.kind() == std::io::ErrorKind::BrokenPipe));
        }
    }
}

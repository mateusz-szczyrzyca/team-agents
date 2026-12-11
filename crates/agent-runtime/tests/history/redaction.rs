//! Known secret values are removed before the writer can persist them.

use std::sync::{Arc, Mutex};

use agent_core::cli::ActivityEvent;
use agent_core::config::Secrets;
use agent_core::history::{Record, RoundSubject};
use agent_runtime::history::{DEFAULT_QUEUE, History, Problem, Reporter, Setup, Store, WriteError};

use super::support::world;

/// A control whose client identity is independent of every enclosing record identity.
fn run_control_record() -> Record {
    let start = super::support::complete(9).runs.remove(0).start;
    Record::Step(Box::new(agent_core::history::Step {
        run: start.run,
        number: 1.try_into().unwrap(),
        at: start.at,
        event: ActivityEvent::Control {
            action: agent_core::protocol::ControlAction::Pause,
            by: agent_core::protocol::Client::Run {
                task: "task-20261211-100000-leak".parse().unwrap(),
            },
        },
    }))
}

#[test]
fn safe_run_control_activity_survives_with_configured_secrets() {
    let record = run_control_record();
    let store = Memory::default();
    let stored = Arc::clone(&store.0);
    let reports = Arc::new(Reports::default());
    let reporter: Arc<dyn Reporter> = Arc::<Reports>::clone(&reports);
    let started = History::start_with_secrets(
        store,
        Setup {
            capacity: DEFAULT_QUEUE,
            reporter,
        },
        Secrets::parse("github_token = 'unrelated-secret-é😀'", 0o600).unwrap(),
    )
    .unwrap();

    started.history.record(record.clone());
    started.writer.close().unwrap();

    assert_eq!(*stored.lock().unwrap(), vec![record]);
    assert_eq!(started.history.health().lost, 0);
    assert_eq!(*reports.0.lock().unwrap(), Vec::new());
}

#[test]
fn secret_only_in_run_client_task_drops_activity_and_reports_loss_once() {
    let record = run_control_record();
    let store = Memory::default();
    let stored = Arc::clone(&store.0);
    let reports = Arc::new(Reports::default());
    let reporter: Arc<dyn Reporter> = Arc::<Reports>::clone(&reports);
    let started = History::start_with_secrets(
        store,
        Setup {
            capacity: DEFAULT_QUEUE,
            reporter,
        },
        Secrets::parse("github_token = 'task-20261211-100000-leak'", 0o600).unwrap(),
    )
    .unwrap();

    started.history.record(record.clone());
    started.history.record(record);
    started.writer.close().unwrap();

    assert_eq!(*stored.lock().unwrap(), Vec::new());
    assert_eq!(started.history.health().lost, 2);
    let problems = reports.0.lock().unwrap();
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].cause, agent_runtime::history::Cause::SecretIdentity);
    assert!(!format!("{problems:?}").contains("task-20261211-100000-leak"));
}

/// What crossed the persistence boundary.
#[derive(Debug, Default, Clone)]
struct Memory(Arc<Mutex<Vec<Record>>>);
impl Store for Memory {
    fn write(&mut self, records: &[Record]) -> Result<(), WriteError> {
        self.0.lock().unwrap().extend_from_slice(records);
        Ok(())
    }
}

/// Diagnostics without a process-wide subscriber.
#[derive(Debug, Default)]
struct Reports(Mutex<Vec<Problem>>);
impl Reporter for Reports {
    fn report(&self, problem: &Problem) {
        self.0.lock().unwrap().push(problem.clone());
    }
}

#[test]
fn seeded_free_text_is_redacted_before_any_store_sees_it() {
    for seed in 0..32 {
        let mut w = world(seed);
        let marker = format!("private-{seed}-é😀");
        let raw = format!("before {marker} after");
        let safe = "before [REDACTED] after";
        w.team.task_list.clone_from(&raw);
        for round in &mut w.rounds {
            round.subject = RoundSubject::Brief(raw.clone());
        }
        for run in &mut w.runs {
            run.start.prompt.clone_from(&raw);
            if let Some(launch) = &mut run.launch {
                launch.args = vec![raw.clone(), "ordinary".to_owned()];
            }
            for step in &mut run.steps {
                step.event = ActivityEvent::Text(raw.clone());
            }
            if let Some(end) = &mut run.end {
                end.final_message = Some(raw.clone());
            }
            if let Some(changes) = &mut run.changes {
                for commit in &mut changes.commits {
                    commit.subject.clone_from(&raw);
                }
            }
        }
        let secrets = Secrets::parse(&format!("github_token = {marker:?}"), 0o600).unwrap();
        let store = Memory::default();
        let stored = Arc::clone(&store.0);
        let started = History::start_with_secrets(
            store,
            Setup {
                capacity: DEFAULT_QUEUE,
                reporter: Arc::new(Reports::default()),
            },
            secrets,
        )
        .unwrap();
        let originals = w.records();
        for record in &originals {
            started.history.record(record.clone());
        }
        started.writer.close().unwrap();
        assert_eq!(started.history.health().lost, 0, "seed {seed}");
        let got = stored.lock().unwrap();
        assert_eq!(got.len(), originals.len(), "seed {seed}");
        for (before, after) in originals.iter().zip(got.iter()) {
            // All injected free text must change, while every other field stays identical.
            assert_eq!(
                format!("{after:?}"),
                format!("{before:?}").replace(&raw, safe),
                "seed {seed}"
            );
        }
    }
}

#[test]
fn secret_in_a_structured_identity_is_omitted_counted_and_reported_once() {
    let w = world(42);
    let secrets = Secrets::parse(&format!("github_token = {:?}", w.team.team.as_str()), 0o600).unwrap();
    let reports = Arc::new(Reports::default());
    let store = Memory::default();
    let stored = Arc::clone(&store.0);
    let started = History::start_with_secrets(
        store,
        Setup {
            capacity: DEFAULT_QUEUE,
            reporter: Arc::clone(&reports) as Arc<dyn Reporter>,
        },
        secrets,
    )
    .unwrap();
    for _ in 0..2 {
        started.history.record(Record::Team(Box::new(w.team.clone())));
    }
    started.writer.close().unwrap();
    assert_eq!(started.history.health().lost, 2);
    assert_eq!(*stored.lock().unwrap(), Vec::new());
    let problems = reports.0.lock().unwrap();
    assert_eq!(problems.len(), 1);
    assert!(!format!("{problems:?}").contains(w.team.team.as_str()));
}

#[test]
fn all_activity_text_fields_and_overlapping_unicode_values_are_redacted() {
    let w = super::support::complete(3);
    let raw = "left αsecret😀suffix right";
    let safe = "left [REDACTED] right";
    let events = [
        ActivityEvent::Text(raw.to_owned()),
        ActivityEvent::Command(raw.to_owned()),
        ActivityEvent::Error(raw.to_owned()),
        ActivityEvent::Info(raw.to_owned()),
        ActivityEvent::FileEdit { path: raw.to_owned() },
        ActivityEvent::BusCall {
            tool: raw.to_owned(),
            arguments: raw.to_owned(),
        },
        ActivityEvent::ToolCall {
            name: raw.to_owned(),
            summary: raw.to_owned(),
        },
    ];
    let secrets = Secrets::parse(
        "github_token = 'αsecret😀'\n[notification_env]\nCREDENTIAL = '😀suffix'",
        0o600,
    )
    .unwrap();
    let store = Memory::default();
    let stored = Arc::clone(&store.0);
    let started = History::start_with_secrets(
        store,
        Setup {
            capacity: DEFAULT_QUEUE,
            reporter: Arc::new(Reports::default()),
        },
        secrets,
    )
    .unwrap();
    for (i, event) in events.iter().enumerate() {
        started.history.record(Record::Step(Box::new(agent_core::history::Step {
            run: w.runs[0].start.run.clone(),
            number: u32::try_from(i + 1).unwrap().try_into().unwrap(),
            at: w.team.at,
            event: event.clone(),
        })));
    }
    started.writer.close().unwrap();
    let got = stored.lock().unwrap();
    assert_eq!(got.len(), events.len());
    for (record, event) in got.iter().zip(events) {
        let Record::Step(step) = record else {
            panic!("{record:?}")
        };
        assert_eq!(format!("{:?}", step.event), format!("{event:?}").replace(raw, safe));
    }
}

#[test]
fn same_prefix_and_nested_secrets_redact_the_longest_match() {
    let w = super::support::complete(4);
    let secrets = Secrets::parse(
        "github_token = 'abc'\n[agent_env]\nINNER = 'bcd'\nUNICODE_PREFIX = 'αsecret'\n[notification_env]\nFULL = 'abcdef'\nUNICODE_FULL = 'αsecret😀tail'",
        0o600,
    )
    .unwrap();
    let store = Memory::default();
    let stored = Arc::clone(&store.0);
    let started = History::start_with_secrets(
        store,
        Setup {
            capacity: DEFAULT_QUEUE,
            reporter: Arc::new(Reports::default()),
        },
        secrets,
    )
    .unwrap();
    started.history.record(Record::Step(Box::new(agent_core::history::Step {
        run: w.runs[0].start.run.clone(),
        number: 1.try_into().unwrap(),
        at: w.team.at,
        event: ActivityEvent::Text("before abcdef middle abc and αsecret😀tail after".to_owned()),
    })));
    started.writer.close().unwrap();
    let got = stored.lock().unwrap();
    assert_eq!(got.len(), 1);
    let Record::Step(step) = &got[0] else {
        panic!("{:?}", got[0])
    };
    assert_eq!(
        step.event,
        ActivityEvent::Text("before [REDACTED] middle [REDACTED] and [REDACTED] after".to_owned())
    );
}

#[test]
fn the_secrets_of_an_account_are_redacted() {
    let w = super::support::complete(4);
    let secrets = Secrets::parse(
        "[account_env.comp-claude]\nCLAUDE_CODE_OAUTH_TOKEN = 'MARKER-7f3a'\n",
        0o600,
    )
    .unwrap();
    let store = Memory::default();
    let stored = Arc::clone(&store.0);
    let started = History::start_with_secrets(
        store,
        Setup {
            capacity: DEFAULT_QUEUE,
            reporter: Arc::new(Reports::default()),
        },
        secrets,
    )
    .unwrap();
    started.history.record(Record::Step(Box::new(agent_core::history::Step {
        run: w.runs[0].start.run.clone(),
        number: 1.try_into().unwrap(),
        at: w.team.at,
        event: ActivityEvent::Text("token MARKER-7f3a was printed".to_owned()),
    })));
    started.writer.close().unwrap();
    let got = stored.lock().unwrap();
    assert_eq!(got.len(), 1);
    let Record::Step(step) = &got[0] else {
        panic!("{:?}", got[0])
    };
    assert_eq!(
        step.event,
        ActivityEvent::Text("token [REDACTED] was printed".to_owned())
    );
}

#[test]
fn the_debug_escaped_form_of_an_account_secret_is_redacted() {
    let w = super::support::complete(4);
    // The secret holds a quote and a backslash: a debug-formatted event field shows it as `tok\"en\\x`, which does
    // not contain the secret itself.
    let secrets = Secrets::parse(
        "[account_env.comp-claude]\nCLAUDE_CODE_OAUTH_TOKEN = 'tok\"en\\x'\n",
        0o600,
    )
    .unwrap();
    let store = Memory::default();
    let stored = Arc::clone(&store.0);
    let started = History::start_with_secrets(
        store,
        Setup {
            capacity: DEFAULT_QUEUE,
            reporter: Arc::new(Reports::default()),
        },
        secrets,
    )
    .unwrap();
    started.history.record(Record::Step(Box::new(agent_core::history::Step {
        run: w.runs[0].start.run.clone(),
        number: 1.try_into().unwrap(),
        at: w.team.at,
        event: ActivityEvent::Text(r#"field "tok\"en\\x" and plain tok"en\x"#.to_owned()),
    })));
    started.writer.close().unwrap();
    let got = stored.lock().unwrap();
    assert_eq!(got.len(), 1);
    let Record::Step(step) = &got[0] else {
        panic!("{:?}", got[0])
    };
    assert_eq!(
        step.event,
        ActivityEvent::Text(r#"field "[REDACTED]" and plain [REDACTED]"#.to_owned())
    );
}

#[test]
fn the_label_and_the_failure_of_a_result_are_redacted_whole_also_when_a_secret_crosses_character_eighty() {
    use agent_core::cli::{CallOutcome, CallResult};

    let w = super::support::complete(4);
    let secret = "sk-0123456789abcdefghij";
    let label = format!("command: {}{secret}{}", "a".repeat(70), "b".repeat(3000));
    let result = CallResult {
        outcome: CallOutcome::Failed,
        exit_code: Some(1),
        duration: None,
        failure: Some(format!("denied for {secret}")),
    };
    let secrets = Secrets::parse(&format!("github_token = '{secret}'"), 0o600).unwrap();
    let store = Memory::default();
    let stored = Arc::clone(&store.0);
    let started = History::start_with_secrets(
        store,
        Setup {
            capacity: DEFAULT_QUEUE,
            reporter: Arc::new(Reports::default()),
        },
        secrets,
    )
    .unwrap();

    started.history.record(Record::Step(Box::new(agent_core::history::Step {
        run: w.runs[0].start.run.clone(),
        number: 2.try_into().unwrap(),
        at: w.team.at,
        event: ActivityEvent::Ended {
            call: 1.try_into().unwrap(),
            label: label.clone(),
            result,
        },
    })));
    started.writer.close().unwrap();

    let got = stored.lock().unwrap();
    let Some(Record::Step(step)) = got.first() else {
        panic!("{got:?}")
    };
    let ActivityEvent::Ended {
        label: kept, result, ..
    } = &step.event
    else {
        panic!("{:?}", step.event)
    };
    assert_eq!(*kept, label.replace(secret, "[REDACTED]"));
    assert_eq!(result.failure.as_deref(), Some("denied for [REDACTED]"));
}

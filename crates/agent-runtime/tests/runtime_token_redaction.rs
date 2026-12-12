//! Dynamic credentials are cut before history stores and log sinks receive them.

#[cfg(test)]
mod tests {

    use std::sync::{Arc, Mutex};

    use agent_core::cli::ActivityEvent;
    use agent_core::config::Secrets;
    use agent_core::history::{Cut, Record, Step};
    use agent_core::ids::Clock;
    use agent_core::log::{LogEvent, LogLevel, LogRecord};
    use agent_core::protocol::{Client, ControlAction, ControlToken};
    use agent_core::state::Timestamp;
    use agent_runtime::clock::SharedClock;
    use agent_runtime::control_tokens::RuntimeSecrets;
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryLayer, Problem, Reporter, Setup, Store, WriteError};
    use tracing_subscriber::layer::SubscriberExt;

    #[derive(Debug, Default)]
    struct Captured {
        records: Mutex<Vec<Record>>,
        logs: Mutex<Vec<LogRecord>>,
        problems: Mutex<Vec<Problem>>,
    }

    #[derive(Debug)]
    struct Memory(Arc<Captured>);
    impl Store for Memory {
        fn write(&mut self, records: &[Record]) -> Result<(), WriteError> {
            self.0.records.lock().unwrap().extend_from_slice(records);
            Ok(())
        }
        fn write_logs(&mut self, records: &[LogRecord]) -> Result<(), WriteError> {
            self.0.logs.lock().unwrap().extend_from_slice(records);
            Ok(())
        }
    }
    impl Reporter for Captured {
        fn report(&self, problem: &Problem) {
            self.problems.lock().unwrap().push(problem.clone());
        }
    }

    #[derive(Debug)]
    struct FixedClock;
    impl Clock for FixedClock {
        fn now(&self) -> time::UtcDateTime {
            time::UtcDateTime::from_unix_timestamp(1_763_200_000).unwrap()
        }
    }

    fn step(event: ActivityEvent) -> Record {
        Record::Step(Box::new(Step {
            run: "run-20261211-100000-runa".parse().unwrap(),
            number: 1.try_into().unwrap(),
            at: Timestamp::now(&FixedClock).unwrap(),
            event,
        }))
    }

    #[test]
    fn late_registered_credentials_redact_history_and_logs_and_reject_secret_identities() {
        let captured = Arc::new(Captured::default());
        let reporter: Arc<dyn Reporter> = Arc::<Captured>::clone(&captured);
        let started = History::start(
            Memory(Arc::clone(&captured)),
            Setup {
                capacity: DEFAULT_QUEUE,
                reporter,
            },
        )
        .unwrap();
        let secrets = RuntimeSecrets::default();
        started.history.use_runtime_secrets(secrets.clone());
        let token = ControlToken::new("dynamic-é\ncredential".to_owned());
        secrets.register(&token);
        started
            .history
            .record(step(ActivityEvent::Text(format!("before {} after", token.expose()))));
        started.history.record_log(LogRecord {
            at: Timestamp::now(&FixedClock).unwrap(),
            module: token.expose().to_owned(),
            event: LogEvent::RunStarted,
            team: None,
            task: None,
            message: token.expose().to_owned(),
            fields: [(token.expose().to_owned(), serde_json::json!({"nested": token.expose()}))].into(),
            cut: Cut::default(),
        });
        secrets.register(&ControlToken::new("task-20261211-100000-leak".to_owned()));
        started.history.record(step(ActivityEvent::Control {
            action: ControlAction::Pause,
            by: Client::Run {
                task: "task-20261211-100000-leak".parse().unwrap(),
            },
        }));
        started.writer.close().unwrap();
        assert_eq!(
            *captured.records.lock().unwrap(),
            vec![step(ActivityEvent::Text("before [REDACTED] after".to_owned()))]
        );
        let logs = captured.logs.lock().unwrap();
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].module, "[REDACTED]");
        assert_eq!(logs[0].message, "[REDACTED]");
        assert_eq!(
            logs[0].fields,
            [("[REDACTED]".to_owned(), serde_json::json!({"nested": "[REDACTED]"}))].into()
        );
        assert_eq!(started.history.health().lost, 1);
        assert_eq!(
            captured.problems.lock().unwrap()[0].cause,
            agent_runtime::history::Cause::SecretIdentity
        );
    }

    #[test]
    fn log_layer_keeps_dynamic_secrets_through_configuration_attachment_and_late_stderr() {
        let captured = Arc::new(Captured::default());
        let reporter: Arc<dyn Reporter> = Arc::<Captured>::clone(&captured);
        let started = History::start(
            Memory(Arc::clone(&captured)),
            Setup {
                capacity: DEFAULT_QUEUE,
                reporter,
            },
        )
        .unwrap();
        let layer = HistoryLayer::deferred(LogLevel::Info, SharedClock::new(FixedClock), Secrets::default());
        let secrets = RuntimeSecrets::default();
        layer.use_runtime_secrets(secrets.clone());
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&stderr);
        layer.with_stderr_sink(Arc::new(move |line| sink.lock().unwrap().push(line.to_owned())));
        let token = ControlToken::new("runtime-é\nsecret".to_owned());
        secrets.register(&token);
        let subscriber = tracing_subscriber::registry().with(layer.clone());
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(event = LogEvent::RunStarted.as_str(), token = ?token.expose(), "before attachment");
            layer.configure(LogLevel::Info, SharedClock::new(FixedClock), Secrets::default());
            layer.attach_history(started.history.clone());
            tracing::info!(event = LogEvent::RunStarted.as_str(), token = %token.expose(), "attached");
            started
                .history
                .record(step(ActivityEvent::Text(token.expose().to_owned())));
            layer.detach_history();
            tracing::info!(event = LogEvent::RunStarted.as_str(), token = ?token.expose(), "late output");
        });
        started.writer.close().unwrap();
        assert_eq!(
            *captured.records.lock().unwrap(),
            vec![step(ActivityEvent::Text("[REDACTED]".to_owned()))]
        );
        let logs = captured.logs.lock().unwrap();
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].fields.get("token"), Some(&serde_json::json!("[REDACTED]")));
        let lines = stderr.lock().unwrap();
        assert_eq!(lines.len(), 3);
        for line in lines.iter() {
            assert!(line.contains("[REDACTED]"));
            assert!(!line.contains(token.expose()));
            assert!(!line.contains(&token.expose().escape_debug().to_string()));
        }
    }

    #[test]
    fn attaching_a_log_layer_after_the_history_got_runtime_secrets_keeps_them() {
        let captured = Arc::new(Captured::default());
        let reporter: Arc<dyn Reporter> = Arc::<Captured>::clone(&captured);
        let started = History::start(
            Memory(Arc::clone(&captured)),
            Setup {
                capacity: DEFAULT_QUEUE,
                reporter,
            },
        )
        .unwrap();
        let secrets = RuntimeSecrets::default();
        let token = ControlToken::new("late-registered-secret".to_owned());
        secrets.register(&token);
        started.history.use_runtime_secrets(secrets);
        let layer = HistoryLayer::deferred(LogLevel::Info, SharedClock::new(FixedClock), Secrets::default());
        layer.attach_history(started.history.clone());
        started
            .history
            .record(step(ActivityEvent::Text(token.expose().to_owned())));
        started.writer.close().unwrap();
        assert_eq!(
            *captured.records.lock().unwrap(),
            vec![step(ActivityEvent::Text("[REDACTED]".to_owned()))]
        );
    }

    #[test]
    fn later_registered_secret_of_the_layer_reaches_the_attached_history() {
        let captured = Arc::new(Captured::default());
        let reporter: Arc<dyn Reporter> = Arc::<Captured>::clone(&captured);
        let started = History::start(
            Memory(Arc::clone(&captured)),
            Setup {
                capacity: DEFAULT_QUEUE,
                reporter,
            },
        )
        .unwrap();
        let layer = HistoryLayer::deferred(LogLevel::Info, SharedClock::new(FixedClock), Secrets::default());
        let secrets = RuntimeSecrets::default();
        layer.use_runtime_secrets(secrets.clone());
        layer.attach_history(started.history.clone());
        let token = ControlToken::new("registered-after-attachment".to_owned());
        secrets.register(&token);
        started
            .history
            .record(step(ActivityEvent::Text(token.expose().to_owned())));
        started.writer.close().unwrap();
        assert_eq!(
            *captured.records.lock().unwrap(),
            vec![step(ActivityEvent::Text("[REDACTED]".to_owned()))]
        );
    }
}

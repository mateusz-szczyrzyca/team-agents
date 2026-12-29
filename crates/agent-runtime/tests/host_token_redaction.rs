//! Host credentials are masked before the history, the room and the log sinks receive them.
//!
//! The host service hands a credential of the form `hostctl_` followed by 64 lowercase hexadecimal characters to a
//! supervisor. The shared redactor must recognise that family on its own: the credential file is written late, read
//! once and rotated, so a redactor that only knows the registered secrets would let the credential through.

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use agent_core::cli::ActivityEvent;
    use agent_core::config::Secrets;
    use agent_core::history::{Cut, Record, Step};
    use agent_core::ids::Clock;
    use agent_core::log::{LogEvent, LogLevel, LogRecord};
    use agent_core::state::Timestamp;
    use agent_runtime::clock::SharedClock;
    use agent_runtime::history::{
        DEFAULT_QUEUE, History, HistoryLayer, PersistLogError, Problem, Reporter, Setup, Started, Store, WriteError,
    };
    use tracing_subscriber::layer::SubscriberExt;

    /// The prefix every credential of the host service carries.
    const HOST_PREFIX: &str = "hostctl_";

    /// The number of hexadecimal characters a credential of the host service carries after its prefix.
    const HOST_HEX_LENGTH: usize = 64;

    /// The marker the room text of the protocol uses for a masked credential.
    const ROOM_MASK: &str = "***";

    /// The marker the diagnostic text and the structured fields use for a masked credential.
    const DIAGNOSTIC_MASK: &str = "[REDACTED]";

    /// The byte limit of a room excerpt.
    const ROOM_EXCERPT_BYTES: usize = 16 * 1024;

    /// What the memory store and the reporter keep of a run.
    #[derive(Debug, Default)]
    struct Captured {
        /// The records the history wrote.
        records: Mutex<Vec<Record>>,
        /// The log records the history wrote.
        logs: Mutex<Vec<LogRecord>>,
        /// The problems the history reported.
        problems: Mutex<Vec<Problem>>,
    }

    /// The memory store of the history: it keeps the records and the log records it is given.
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

    /// A clock that always answers the same time, so that a record is the same in every run.
    #[derive(Debug)]
    struct FixedClock;

    impl Clock for FixedClock {
        fn now(&self) -> time::UtcDateTime {
            time::UtcDateTime::from_unix_timestamp(1_763_200_000).unwrap()
        }
    }

    /// A history whose registry of known credentials is empty: no credential of the host service was registered for it.
    fn history_without_registry() -> (Arc<Captured>, Started) {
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
        (captured, started)
    }

    /// The hexadecimal body of a credential of the host service: 64 copies of `digit`.
    fn host_body(digit: char) -> String {
        std::iter::repeat_n(digit, HOST_HEX_LENGTH).collect::<String>()
    }

    /// A credential of the host service: its prefix followed by the hexadecimal body of one generation.
    fn host_credential(digit: char) -> String {
        format!("{HOST_PREFIX}{}", host_body(digit))
    }

    /// A step record of one activity event.
    fn step(event: ActivityEvent) -> Record {
        Record::Step(Box::new(Step {
            run: "run-20261211-100000-runa".parse().unwrap(),
            number: 1.try_into().unwrap(),
            at: Timestamp::now(&FixedClock).unwrap(),
            event,
        }))
    }

    /// The text of a step record, for the assertions on what the store kept.
    fn step_text(record: &Record) -> &str {
        match record {
            Record::Step(step) => match &step.event {
                ActivityEvent::Text(text) => text.as_str(),
                other => panic!("the record keeps {other:?}, not a text"),
            },
            other => panic!("the record is {other:?}, not a step"),
        }
    }

    #[test]
    fn a_host_credential_is_masked_in_room_text_with_an_empty_registry() {
        let (_captured, started) = history_without_registry();
        let credential = host_credential('a');
        let text = started
            .history
            .bounded_room_text(&format!("alpha {credential} omega"))
            .unwrap();
        assert_eq!(text.as_str(), format!("alpha {ROOM_MASK} omega"));
        started.writer.close().unwrap();
    }

    #[test]
    fn a_host_credential_is_masked_in_diagnostic_text_and_structured_fields() {
        let (captured, started) = history_without_registry();
        let credential = host_credential('b');
        started.history.record_log(LogRecord {
            at: Timestamp::now(&FixedClock).unwrap(),
            module: credential.clone(),
            event: LogEvent::RunStarted,
            team: None,
            task: None,
            message: format!("before {credential} after"),
            fields: [(format!("key-{credential}"), serde_json::json!({ "nested": credential }))].into(),
            cut: Cut::default(),
        });
        started.writer.close().unwrap();
        let logs = captured.logs.lock().unwrap();
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].module, DIAGNOSTIC_MASK);
        assert_eq!(logs[0].message, format!("before {DIAGNOSTIC_MASK} after"));
        assert_eq!(
            logs[0].fields,
            [(
                format!("key-{DIAGNOSTIC_MASK}"),
                serde_json::json!({ "nested": DIAGNOSTIC_MASK })
            )]
            .into()
        );
    }

    #[test]
    fn a_host_credential_is_masked_inside_unicode_text_and_before_more_hexadecimal_characters() {
        let (captured, started) = history_without_registry();
        let credential = host_credential('c');
        let body = host_body('c');
        started
            .history
            .record(step(ActivityEvent::Text(format!("🦀 before {credential} after é"))));
        started
            .history
            .record(step(ActivityEvent::Text(format!("before {credential}ffff after"))));
        started.writer.close().unwrap();
        let records = captured.records.lock().unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(step_text(&records[0]), "🦀 before [REDACTED] after é");
        // The credential is the complete prefix of 64 hexadecimal characters; what follows it is not its part, but the
        // credential itself must be gone.
        let longer = step_text(&records[1]);
        assert!(longer.contains(DIAGNOSTIC_MASK), "the masked text carries the marker");
        assert!(!longer.contains(&credential), "the credential is masked");
        assert!(
            !longer.contains(&body),
            "the hexadecimal body of the credential is masked"
        );
    }

    #[test]
    fn three_generations_of_host_credentials_are_masked_although_none_was_registered() {
        let (captured, started) = history_without_registry();
        let first = host_credential('1');
        let second = host_credential('2');
        let third = host_credential('3');
        started
            .history
            .record(step(ActivityEvent::Text(format!("before {first} after"))));
        started
            .history
            .record(step(ActivityEvent::Text(format!("before {second} after"))));
        started
            .history
            .record(step(ActivityEvent::Text(format!("before {third} after"))));
        started.writer.close().unwrap();
        assert_eq!(
            *captured.records.lock().unwrap(),
            vec![
                step(ActivityEvent::Text(format!("before {DIAGNOSTIC_MASK} after"))),
                step(ActivityEvent::Text(format!("before {DIAGNOSTIC_MASK} after"))),
                step(ActivityEvent::Text(format!("before {DIAGNOSTIC_MASK} after"))),
            ]
        );
    }

    #[test]
    fn ordinary_text_stays_intact() {
        let (captured, started) = history_without_registry();
        let ordinary = "alpha stop: accepted — 🦀 café";
        let text = started.history.bounded_room_text(ordinary).unwrap();
        assert_eq!(text.as_str(), ordinary);
        started.history.record(step(ActivityEvent::Text(ordinary.to_owned())));
        started.writer.close().unwrap();
        assert_eq!(
            *captured.records.lock().unwrap(),
            vec![step(ActivityEvent::Text(ordinary.to_owned()))]
        );
    }

    #[test]
    fn a_configured_literal_overlapping_a_host_credential_masks_the_whole_union() {
        let captured = Arc::new(Captured::default());
        let reporter: Arc<dyn Reporter> = Arc::<Captured>::clone(&captured);
        // The configured literal is the prefix of the credential: the union of both matches is the whole credential.
        let started = History::start_with_secrets(
            Memory(Arc::clone(&captured)),
            Setup {
                capacity: DEFAULT_QUEUE,
                reporter,
            },
            Secrets::parse("github_token = 'hostctl_'", 0o600).unwrap(),
        )
        .unwrap();
        let credential = host_credential('d');
        started
            .history
            .record(step(ActivityEvent::Text(format!("before {credential} after"))));
        let room = started
            .history
            .bounded_room_text(&format!("before {credential} after"))
            .unwrap();
        assert_eq!(room.as_str(), format!("before {ROOM_MASK} after"));
        started.writer.close().unwrap();
        assert_eq!(
            *captured.records.lock().unwrap(),
            vec![step(ActivityEvent::Text(format!("before {DIAGNOSTIC_MASK} after")))]
        );
    }

    #[test]
    fn a_host_credential_across_the_room_excerpt_cut_is_masked_before_truncation() {
        let (_captured, started) = history_without_registry();
        let credential = host_credential('e');
        let body = host_body('e');
        // The credential starts in the last characters before the cut of the excerpt: no prefix of it may be kept.
        let long = format!("{}{credential}{}", "🦀".repeat(3995), "é".repeat(20_000));
        let excerpt = started.history.bounded_room_text(&long).unwrap();
        assert!(excerpt.as_str().len() <= ROOM_EXCERPT_BYTES);
        assert!(excerpt.as_str().contains(ROOM_MASK));
        assert!(!excerpt.as_str().contains(HOST_PREFIX));
        assert!(!excerpt.as_str().contains(&body));
        assert!(excerpt.as_str().ends_with("[truncated]"));
        started.writer.close().unwrap();
    }

    #[test]
    fn a_room_identity_with_a_host_credential_is_refused() {
        let (_captured, started) = history_without_registry();
        let credential = host_credential('f');
        let identity = format!("supervisor-{credential}");
        let error = started
            .history
            .check_room_identities(&[identity.as_str()])
            .expect_err("an identity with a credential cannot be masked");
        assert!(matches!(error, PersistLogError::SecretIdentity));
        assert!(matches!(
            started.history.check_room_identities(&["supervisor-alpha"]),
            Ok(())
        ));
        started.writer.close().unwrap();
    }

    #[test]
    fn the_log_layer_masks_a_host_credential_through_attachment_and_detached_output() {
        let (captured, started) = history_without_registry();
        let layer = HistoryLayer::deferred(LogLevel::Info, SharedClock::new(FixedClock), Secrets::default());
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&stderr);
        layer.with_stderr_sink(Arc::new(move |line| sink.lock().unwrap().push(line.to_owned())));
        let credential = host_credential('9');
        let body = host_body('9');
        let subscriber = tracing_subscriber::registry().with(layer.clone());
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(event = LogEvent::RunStarted.as_str(), token = %credential, "before attachment");
            layer.configure(LogLevel::Info, SharedClock::new(FixedClock), Secrets::default());
            layer.attach_history(started.history.clone());
            tracing::info!(event = LogEvent::RunStarted.as_str(), token = %credential, "attached");
            layer.detach_history();
            tracing::info!(event = LogEvent::RunStarted.as_str(), token = %credential, "late output");
        });
        started.writer.close().unwrap();
        let logs = captured.logs.lock().unwrap();
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].fields.get("token"), Some(&serde_json::json!(DIAGNOSTIC_MASK)));
        let lines = stderr.lock().unwrap();
        assert_eq!(lines.len(), 3);
        for line in lines.iter() {
            assert!(line.contains(DIAGNOSTIC_MASK), "the line carries the marker");
            assert!(!line.contains(&credential), "the credential is masked");
            assert!(
                !line.contains(&body),
                "the hexadecimal body of the credential is masked"
            );
        }
    }
}

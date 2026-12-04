//! Filtered direct-dispatched diagnostics must not format their fields.

#[cfg(test)]
mod tests {
    use agent_core::{config::Secrets, log::LogLevel};
    use agent_runtime::{
        clock::{SharedClock, SystemClock},
        history::HistoryLayer,
    };
    use std::{
        fmt,
        sync::atomic::{AtomicUsize, Ordering},
    };
    use tracing::{Level, Metadata};
    use tracing_subscriber::layer::SubscriberExt;

    static CALLSITE: tracing::callsite::DefaultCallsite = tracing::callsite::DefaultCallsite::new(&METADATA);
    static METADATA: Metadata<'static> = Metadata::new(
        "outside_call_completed",
        "agent_runtime::history",
        Level::DEBUG,
        None,
        None,
        None,
        tracing::field::FieldSet::new(&["expensive"], tracing::callsite::Identifier(&CALLSITE)),
        tracing::metadata::Kind::EVENT,
    );

    struct CountFormats<'a>(&'a AtomicUsize);
    impl fmt::Debug for CountFormats<'_> {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            self.0.fetch_add(1, Ordering::Relaxed);
            f.write_str("payload")
        }
    }

    #[test]
    fn filtered_direct_event_does_not_format_fields() {
        let count = AtomicUsize::new(0);
        let layer = HistoryLayer::new(LogLevel::Info, SharedClock::new(SystemClock), Secrets::default(), None);
        tracing::subscriber::with_default(tracing_subscriber::registry().with(layer), || {
            let fields = METADATA.fields();
            let field = fields.field("expensive").unwrap();
            let debug = tracing::field::debug(CountFormats(&count));
            let values = [(&field, Some(&debug as &dyn tracing::field::Value))];
            tracing::Event::dispatch(&METADATA, &fields.value_set(&values));
        });
        assert_eq!(count.load(Ordering::Relaxed), 0);
    }
}

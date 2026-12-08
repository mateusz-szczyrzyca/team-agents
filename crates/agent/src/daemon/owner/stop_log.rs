//! Captures structured run endings while tests drive an owner directly.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use tracing_subscriber::layer::SubscriberExt;

/// The fields emitted by the owner at the run-ending boundary.
#[derive(Clone, Default)]
pub(super) struct StopLog(Arc<Mutex<Vec<BTreeMap<String, String>>>>);

impl StopLog {
    /// Installs this capture for the current test's owner calls.
    pub(super) fn subscribe(&self) -> tracing::subscriber::DefaultGuard {
        tracing::subscriber::set_default(tracing_subscriber::registry().with(self.clone()))
    }

    /// Returns the stop causes in emission order, requiring every stopped row to name its cause.
    pub(super) fn causes(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|fields| fields.get("event").map(String::as_str) == Some("run_ended"))
            .filter(|fields| fields.get("end").map(String::as_str) == Some("Stopped"))
            .map(|fields| fields.get("cause").expect("stopped run has a cause").clone())
            .collect()
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for StopLog {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        /// The structured fields of one event.
        #[derive(Default)]
        struct Fields(BTreeMap<String, String>);

        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0.insert(field.name().to_owned(), format!("{value:?}"));
            }

            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                self.0.insert(field.name().to_owned(), value.to_owned());
            }
        }

        let mut fields = Fields::default();
        event.record(&mut fields);
        self.0.lock().unwrap().push(fields.0);
    }
}

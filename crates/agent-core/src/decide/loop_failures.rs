//! A run that repeats one failing call: how many failed ends of the same call, with no call succeeding in between,
//! stop it as hung.
//!
//! The counter is given every [`ActivityEvent::Ended`] in order. A failed end of the call named last adds one to its
//! count; a failed end of another call starts again at one; an end that did not fail clears the count; any other event
//! leaves it as it was. Once the count reaches the configured limit, [`LoopFailures::due`] names the call and its count.

use crate::cli::{ActivityEvent, CallOutcome};

/// The call that failed in a row and how many times, once the run has reached the limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Due {
    /// The label of the call that failed in a row.
    pub label: String,
    /// How many times it failed in a row.
    pub failures: u32,
}

/// The count of failed ends of one same call in a row.
#[derive(Debug, Clone, Default)]
pub struct LoopFailures {
    /// The limit of failed ends after which the run is due; zero turns the check off.
    limit: u32,
    /// The label of the call whose failed ends are being counted, when one is.
    label: Option<String>,
    /// How many failed ends of that call were seen in a row since the last other call end.
    failures: u32,
}

impl LoopFailures {
    /// A counter that is due at `limit` failed ends of one same call in a row; `0` turns the check off.
    #[must_use]
    pub fn new(limit: u32) -> Self {
        Self {
            limit,
            ..Self::default()
        }
    }

    /// Feeds `event` to the count. Only [`ActivityEvent::Ended`] changes it.
    pub fn feed(&mut self, event: &ActivityEvent) {
        let ActivityEvent::Ended { label, result, .. } = event else {
            return;
        };
        match result.outcome {
            CallOutcome::Ok => {
                self.label = None;
                self.failures = 0;
            }
            CallOutcome::Failed => {
                if self.label.as_deref() == Some(label.as_str()) {
                    self.failures = self.failures.saturating_add(1);
                } else {
                    self.label = Some(label.clone());
                    self.failures = 1;
                }
            }
        }
    }

    /// The call whose repeated failures reached the limit, and how many failed in a row; `None` until then and
    /// always with a limit of zero.
    #[must_use]
    pub fn due(&self) -> Option<Due> {
        if self.limit == 0 || self.failures < self.limit {
            return None;
        }
        Some(Due {
            label: self.label.clone()?,
            failures: self.failures,
        })
    }
}

#[cfg(test)]
mod tests;

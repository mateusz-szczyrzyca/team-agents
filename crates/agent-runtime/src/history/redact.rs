//! Remove configured credentials before records reach the store, without changing CLI input.

use std::fmt;

use agent_core::cli::ActivityEvent;
use agent_core::config::{Secret, Secrets};
use agent_core::decide::checks::Change;
use agent_core::history::{HowChosen, Record, RoundSubject, RunStart, RunWhy, TeamStart};
use agent_core::log::LogRecord;
use agent_core::protocol::{Client, host_token};
use serde_json::Value;

/// The explicit replacement for a credential in free text.
const MARKER: &str = "[REDACTED]";

/// Known values retain `Secret`'s redacted debug representation even in writer diagnostics.
#[derive(Clone, Default)]
pub(super) struct Redactor {
    /// All credentials configured for GitHub, model CLIs and notifications.
    secrets: Secrets,
    /// Debug-escaped forms of credentials whose representation differs from their original value.
    escaped: Vec<String>,
    /// Runtime credentials remain protected after their authority expires.
    pub(super) runtime: crate::control_tokens::RuntimeSecrets,
}

impl fmt::Debug for Redactor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The cached escaped forms are still credentials and must never enter diagnostics.
        formatter
            .debug_struct("Redactor")
            .field("secrets", &self.secrets)
            .finish_non_exhaustive()
    }
}

impl Redactor {
    /// Owns the configured credentials for the writer's lifetime.
    pub(super) fn new(secrets: Secrets) -> Self {
        let escaped = secrets
            .github_token()
            .into_iter()
            .chain(secrets.github_read_token())
            .chain(secrets.agent_env().values())
            .chain(secrets.account_secrets())
            .chain(secrets.notification_env().values())
            .chain(secrets.stage_tokens().values())
            .filter_map(|value| {
                let escaped = value.expose().escape_debug().to_string();
                (escaped != value.expose()).then_some(escaped)
            })
            .collect();
        Self {
            secrets,
            escaped,
            runtime: crate::control_tokens::RuntimeSecrets::default(),
        }
    }

    /// Values retain their protected type until matching is necessary.
    fn values(&self) -> impl Iterator<Item = &Secret> {
        self.secrets
            .github_token()
            .into_iter()
            .chain(self.secrets.github_read_token())
            .chain(self.secrets.agent_env().values())
            .chain(self.secrets.account_secrets())
            .chain(self.secrets.notification_env().values())
            .chain(self.secrets.stage_tokens().values())
    }

    /// Every literal representation that a debug-formatted event field can contain.
    fn patterns(&self) -> Vec<String> {
        let mut patterns: Vec<String> = self
            .values()
            .map(|value| value.expose().to_owned())
            .chain(self.escaped.iter().cloned())
            .collect();
        for token in self.runtime.snapshot() {
            let value = token.expose();
            let escaped = value.escape_debug().to_string();
            patterns.push(value.to_owned());
            if escaped != value {
                patterns.push(escaped);
            }
        }
        patterns
    }

    /// Takes the literal forms of the credentials once; each redaction of a record uses this snapshot.
    fn matcher(&self) -> Matcher {
        Matcher {
            patterns: self.patterns(),
        }
    }

    /// Whether `text` contains a configured value, without printing the value in diagnostics.
    pub(super) fn contains(&self, text: &str) -> bool {
        self.matcher().contains(text)
    }

    /// Replaces the union of overlapping matches, so a shorter match cannot hide a longer one.
    pub(super) fn text(&self, text: &str) -> String {
        self.matcher().text(text)
    }

    /// Room entries use the protocol's marker rather than the diagnostic log marker.
    pub(super) fn room_text(&self, text: &str) -> String {
        self.matcher().replace(text, "***")
    }

    /// Redacts free text and structured JSON fields in `record`; returns `false` if a credential occurs in an identity
    /// or the replacement marker itself.
    pub(super) fn log_record(&self, record: &mut LogRecord) -> bool {
        self.matcher().log_record(record)
    }

    /// Redacts free text; returns false if a credential occurs in an identity that cannot be changed safely.
    pub(super) fn record(&self, record: &mut Record) -> bool {
        self.matcher().record(record)
    }
}

/// The literal forms of the credentials of one redaction. Built once per record, so the runtime credentials are
/// copied and escaped once instead of once per field.
struct Matcher {
    /// Every literal representation that a debug-formatted event field can contain.
    patterns: Vec<String>,
}

impl Matcher {
    /// Whether `text` contains a configured value, without printing the value in diagnostics.
    pub(super) fn contains(&self, text: &str) -> bool {
        self.patterns.iter().any(|pattern| text.contains(pattern))
            || text
                .char_indices()
                .any(|(at, _)| text.get(at..).and_then(host_token::match_len).is_some())
    }

    /// Replaces the union of overlapping matches, so a shorter match cannot hide a longer one.
    pub(super) fn text(&self, text: &str) -> String {
        self.replace(text, MARKER)
    }

    /// Applies a caller's marker without losing overlapping credentials.
    fn replace(&self, text: &str, marker: &str) -> String {
        let patterns = &self.patterns;
        if !self.contains(text) {
            return text.to_owned();
        }
        let mut result = String::with_capacity(text.len());
        let mut covered = 0;
        for (at, character) in text.char_indices() {
            let end = patterns
                .iter()
                .filter_map(|pattern| {
                    text.get(at..)
                        .is_some_and(|rest| rest.starts_with(pattern.as_str()))
                        .then_some(at.saturating_add(pattern.len()))
                })
                .chain(
                    text.get(at..)
                        .and_then(host_token::match_len)
                        .map(|length| at.saturating_add(length)),
                )
                .max()
                .unwrap_or(at);
            if end > at {
                if at >= covered {
                    result.push_str(marker);
                }
                covered = covered.max(end);
            }
            if at >= covered {
                result.push(character);
            }
        }
        result
    }

    /// Redacts free text; returns false if a credential occurs in an identity that cannot be changed safely.
    pub(super) fn record(&self, record: &mut Record) -> bool {
        // A replacement must itself be safe. An unusable marker fails closed rather than leaking.
        if self.contains(MARKER) {
            return false;
        }
        match record {
            Record::Team(team) => {
                team.task_list = self.text(&team.task_list);
                self.team_safe(team)
            }
            Record::Round(round) => {
                match &mut round.subject {
                    RoundSubject::Brief(text) => *text = self.text(text),
                    RoundSubject::Item(item) => {
                        item.title = self.text(&item.title);
                        item.description = self.text(&item.description);
                        item.expected_result = item.expected_result.as_ref().map(|text| self.text(text));
                        item.checks = item.checks.as_ref().map(|text| self.text(text));
                    }
                }
                !self.contains(round.team.as_str()) && !self.contains(round.round.as_str())
            }
            Record::Run(run) => {
                run.prompt = self.text(&run.prompt);
                self.run_safe(run)
            }
            Record::Launch(launch) => {
                for arg in &mut launch.args {
                    *arg = self.text(arg);
                }
                !self.contains(launch.run.as_str())
                    && !self.contains(&launch.program)
                    && !self.contains(&launch.working_dir.as_path().to_string_lossy())
                    && !launch.head.as_ref().is_some_and(|head| self.contains(head.as_str()))
                    && !launch.env_names.iter().any(|name| self.contains(name.as_str()))
            }
            Record::Step(step) => self.activity(&mut step.event) && !self.contains(step.run.as_str()),
            Record::RunStopCause { run, .. } => !self.contains(run.as_str()),
            Record::RunEnd(end) => {
                end.final_message = end.final_message.as_ref().map(|text| self.text(text));
                !self.contains(end.run.as_str())
            }
            Record::Changes(changes) => {
                for commit in &mut changes.commits {
                    commit.subject = self.text(&commit.subject);
                }
                !self.contains(changes.run.as_str())
                    && !changes
                        .head_before
                        .iter()
                        .chain(&changes.head_after)
                        .any(|id| self.contains(id.as_str()))
                    && !changes.commits.iter().any(|commit| self.contains(commit.id.as_str()))
                    && !changes.files.iter().chain(&changes.uncommitted).any(|file| {
                        self.contains(file.path.as_str())
                            || matches!(&file.change,
                            Change::Renamed { from } if self.contains(from.as_str()))
                    })
            }
            Record::Session(session) => {
                !self.contains(session.run.as_str()) && !self.contains(session.session.as_str())
            }
            Record::Snapshot(snapshot) => {
                !self.contains(snapshot.round.as_str())
                    && !self.contains(snapshot.task.as_str())
                    && !self.contains(snapshot.commit.as_str())
                    && !self.contains(snapshot.head.as_str())
            }
            Record::Event(record) => {
                for (_, text) in record.event.texts_mut() {
                    *text = self.text(text);
                }
                !self.contains(record.team.as_str())
                    && !record.rounds.iter().any(|round| self.contains(round.as_str()))
                    && !record.event.identities().iter().any(|identity| self.contains(identity))
            }
        }
    }

    /// Keeps participant and draw identities intact, or omits their whole parent record.
    fn team_safe(&self, team: &TeamStart) -> bool {
        !self.contains(team.team.as_str())
            && !self.contains(&team.repo)
            && !self.contains(team.base_branch.as_str())
            && !team.plan.iter().any(|entry| {
                self.contains(entry.agent.as_str())
                    || matches!(&entry.how,
                    HowChosen::Drawn { among } if among.iter().any(|name| self.contains(name.as_str())))
            })
    }

    /// Referential identities are never replaced with misleading values.
    fn run_safe(&self, run: &RunStart) -> bool {
        ![
            run.run.as_str(),
            run.team.as_str(),
            run.task.as_str(),
            &run.agent.name,
            run.branch.as_str(),
        ]
        .iter()
        .any(|text| self.contains(text))
            && !self.contains(&run.worktree.as_path().to_string_lossy())
            && !run
                .agent
                .model
                .as_ref()
                .is_some_and(|model| self.contains(model.as_str()))
            && !run
                .session
                .as_ref()
                .is_some_and(|session| self.contains(session.as_str()))
            && !run.rounds.iter().any(|id| self.contains(id.as_str()))
            && !matches!(&run.why, RunWhy::Request { asked_by: Some(id) } if self.contains(id.as_str()))
    }

    /// Activity payloads are text; the authenticated dashboard identity is not.
    fn activity(&self, event: &mut ActivityEvent) -> bool {
        match event {
            ActivityEvent::Text(text)
            | ActivityEvent::Command(text)
            | ActivityEvent::Error(text)
            | ActivityEvent::Info(text)
            | ActivityEvent::FileEdit { path: text } => *text = self.text(text),
            ActivityEvent::BusCall { tool, arguments } => {
                *tool = self.text(tool);
                *arguments = self.text(arguments);
            }
            ActivityEvent::ToolCall { name, summary } => {
                *name = self.text(name);
                *summary = self.text(summary);
            }
            ActivityEvent::Ended { label, result, .. } => {
                *label = self.text(label);
                if let Some(failure) = &mut result.failure {
                    *failure = self.text(failure);
                }
            }
            ActivityEvent::Control {
                by: Client::Dashboard { login },
                ..
            } => return !self.contains(login.as_str()),
            ActivityEvent::Control {
                by: Client::Run { task },
                ..
            } => return !self.contains(task.as_str()),
            ActivityEvent::Control { by: Client::Cli, .. } => {}
        }
        true
    }

    /// Redacts free text and structured JSON fields in `record`; returns `false` if a credential occurs in an identity
    /// or the replacement marker itself.
    pub(super) fn log_record(&self, record: &mut LogRecord) -> bool {
        if self.contains(MARKER) {
            return false;
        }
        record.module = self.text(&record.module);
        record.message = self.text(&record.message);
        let fields = std::mem::take(&mut record.fields);
        record.fields = fields
            .into_iter()
            .map(|(key, mut value)| {
                self.json_value(&mut value);
                (self.text(&key), value)
            })
            .collect();
        let team_safe = record.team.as_ref().is_none_or(|scope| {
            !self.contains(scope.team().as_str()) && !scope.rounds().iter().any(|round| self.contains(round.as_str()))
        });
        let task_safe = record.task.as_ref().is_none_or(|scope| {
            !self.contains(scope.task().as_str()) && !scope.run().is_some_and(|run| self.contains(run.as_str()))
        });
        team_safe && task_safe
    }

    /// Recursively redacts strings and object keys inside `value`.
    pub(super) fn json_value(&self, value: &mut Value) {
        match value {
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
            Value::String(text) => *text = self.text(text),
            Value::Array(items) => {
                for item in items {
                    self.json_value(item);
                }
            }
            Value::Object(map) => {
                let entries = std::mem::take(map);
                for (key, mut child) in entries {
                    self.json_value(&mut child);
                    map.insert(self.text(&key), child);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;

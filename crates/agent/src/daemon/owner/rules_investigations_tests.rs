//! The rules file of a repository drives the investigations of its teams: `[investigations] answer_minutes`
//! of `rules/team-agents.toml` is the answer deadline of a team on that repository, not the value of `agents.toml`.

use std::os::unix::fs::PermissionsExt;

use agent_core::kinds::Role;
use agent_core::state::{InvestigationRecord, Member};

use super::fixture::{Daemon, pair_state};
use crate::fixtures::{at, investigator, task};
use agent_runtime::store::Home;

/// An isolated bus boundary whose open request the reconciliation can fail by its deadline.
struct Deadline {
    dir: tempfile::TempDir,
    bus: std::path::PathBuf,
    state: agent_core::state::State,
}

impl Deadline {
    /// The bus the fixture uses, together with a team on repository `team-agents` and one open investigation record.
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("temp directory");
        let bus = dir.path().join("bus");
        std::fs::write(
            &bus,
            "#!/bin/sh\nset -eu\nroot=$(dirname \"$0\")\ncase \"$1\" in\ninv-list) printf '#1 running\\n';;\ninv-get) cat \"$root/request.json\";;\nsend) printf '%s\\n' \"$@\" >> \"$root/calls\"; printf '[#1 sent]\\n';;\n*) printf '%s\\n' \"$@\" >> \"$root/calls\";;\nesac\n",
        )
        .unwrap();
        std::fs::set_permissions(&bus, std::fs::Permissions::from_mode(0o755)).unwrap();
        let file = dir.path().join("answer.md");
        std::fs::write(&file, "# Investigation\n").unwrap();
        let request = serde_json::json!({"id":1,"from_agent":"claude-2","from_task":task(2),"branch":"main","question":"help","status":"running","inv_task":task(3),"file":file});
        std::fs::write(dir.path().join("request.json"), serde_json::to_vec(&request).unwrap()).unwrap();
        let mut state = pair_state();
        state
            .add_reviewer(
                &crate::fixtures::team_id(0),
                Member::new(task(3), investigator("inv-1")).with_role(Role::Investigator),
            )
            .unwrap();
        state
            .team_mut(&crate::fixtures::team_id(0))
            .unwrap()
            .record_investigation(InvestigationRecord {
                id: std::num::NonZeroU32::MIN,
                task: task(3),
                started: at(0),
                failed_with: vec![],
            });
        Self { dir, bus, state }
    }

    /// The calls the bus recorded, inspector of the failure reason.
    fn calls(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("calls")).unwrap_or_default()
    }

    /// Writes the rules file of the team's repository into `home`, the root of its daemon.
    fn write_rules(home: &Home, text: &str) {
        std::fs::create_dir_all(home.root().join("rules")).unwrap();
        std::fs::write(home.root().join("rules/team-agents.toml"), text).unwrap();
    }
}

#[tokio::test]
async fn the_answer_deadline_comes_from_the_repository_rules() {
    let deadline = Deadline::new();
    let daemon = Daemon::new(&deadline.state, Some(&deadline.bus));
    Deadline::write_rules(&daemon.home, "[investigations]\nanswer_minutes = 15\n");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let cancel = tokio_util::sync::CancellationToken::new();
    owner.cancels.insert(task(3), cancel.clone());
    // The global deadline is 30 minutes: no failure would come if the rules file were ignored.
    daemon.clock.advance(time::Duration::minutes(15));

    owner.reconcile_investigations().await.unwrap();

    let calls = deadline.calls();
    assert!(calls.contains("no answer in 15 minutes"), "{calls}");
    assert!(!calls.contains("no answer in 30 minutes"), "{calls}");
}

/// A repository without a rules file keeps today's behaviour: the value of `agents.toml` alone.
#[tokio::test]
async fn without_rules_the_global_deadline_takes_effect() {
    let deadline = Deadline::new();
    let daemon = Daemon::new(&deadline.state, Some(&deadline.bus));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner
        .cancels
        .insert(task(3), tokio_util::sync::CancellationToken::new());
    // The global deadline is 30 minutes: after 15 nothing fails.
    daemon.clock.advance(time::Duration::minutes(15));

    owner.reconcile_investigations().await.unwrap();

    assert!(!deadline.calls().contains("no answer"), "{}", deadline.calls());
}

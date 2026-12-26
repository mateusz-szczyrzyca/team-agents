//! The environment of a run tells it how its team publishes: `AGENT_PUBLICATION=per-item` for a team that gives every
//! item a branch of its own, and nothing for an integration team or for a task outside any team. Against the stand-in
//! for `claude` of `tests/fixtures/run/fake-claude.sh`, which writes the names it is asked for.

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::num::NonZeroUsize;
    use std::path::Path;
    use std::str::FromStr;
    use std::sync::Arc;
    use std::time::Duration;

    use agent_core::cli::{RunMode, SessionId};
    use agent_core::config::{AbsolutePath, CliArgs, Config, Language, PublicationMode, Secrets};
    use agent_core::ids::{Clock, RunId, TaskId, TeamId};
    use agent_core::kinds::CliKind;
    use agent_core::state::{Crew, Member, MergeMode, Participant, RunEnd, State, TaskListText, Team, Timestamp};
    use agent_core::status::RunOutcome;
    use agent_runtime::clock::SharedClock;
    use agent_runtime::git::CommitIdentity;
    use agent_runtime::harness_prompts::HarnessPrompts;
    use agent_runtime::process::Supervisor;
    use agent_runtime::run::{EngineParts, RunEngine, RunJob, RunTimings, RunVerdict};
    use agent_runtime::store::{Home, StateStore};
    use time::UtcDateTime;
    use tokio_util::sync::CancellationToken;

    /// A fixed instant makes run records independent of the wall clock.
    struct FixedClock;

    impl Clock for FixedClock {
        fn now(&self) -> UtcDateTime {
            "2026-11-12T10:00:00Z".parse::<Timestamp>().unwrap().as_utc()
        }
    }

    /// The one variable these tests read off the environment of the run.
    const VARIABLE: &str = "AGENT_PUBLICATION";

    /// What the stand-in writes for a name it did not see.
    const UNSET: &str = "<unset>";

    /// The path the stand-in's configuration points at.
    fn fake_cli() -> String {
        format!("{}/tests/fixtures/run/fake-claude.sh", env!("CARGO_MANIFEST_DIR"))
    }

    fn absolute(path: &Path) -> AbsolutePath {
        AbsolutePath::from_str(path.to_str().unwrap()).unwrap()
    }

    fn task() -> TaskId {
        "task-20261112-100000-t1t1".parse().unwrap()
    }

    /// A home whose state holds one team with `publication` in it, containing the task of the run: `None` leaves the
    /// home without a state file, which is a task outside any team.
    async fn home_of(publication: Option<PublicationMode>) -> tempfile::TempDir {
        let home_dir = tempfile::tempdir().unwrap();
        let home = Home::new(&absolute(home_dir.path()));
        let store = StateStore::open(home).await.unwrap();
        if let Some(publication) = publication {
            let member = Member::new(task(), Participant::Normal("codex-1".parse().unwrap()));
            let mut team = Team::new(
                TeamId::from_str("team-20261112-100000-t1t1").unwrap(),
                "example".parse().unwrap(),
                Timestamp::from_str("2026-11-12T10:00:00Z").unwrap(),
                MergeMode::Autopilot,
                TaskListText::new("Guide.\n\n1. Item\n[ ] 1.1 Work\n".to_owned()).unwrap(),
                Crew::solo(member).unwrap(),
            );
            team.record_publication(publication);
            let mut state = State::new();
            state.insert_team(team).unwrap();
            store.save(&state).await.unwrap();
        }
        home_dir
    }

    /// What the stand-in saw: the value of `name` in the environment of the run run in `home_dir`.
    async fn saw(home_dir: tempfile::TempDir, name: &str) -> String {
        let tree = tempfile::tempdir().unwrap();
        let texts = HarnessPrompts::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
            &Language::default(),
        )
        .await
        .unwrap();
        let engine = RunEngine::new(EngineParts {
            store: Arc::new(StateStore::open(Home::new(&absolute(home_dir.path()))).await.unwrap()),
            config: Arc::new(Config::from_toml_str(&format!("[binaries]\nclaude = \"{}\"\n", fake_cli())).unwrap()),
            texts: Arc::new(texts),
            secrets: Arc::new(Secrets::parse("", 0o600).unwrap()),
            supervisor: Supervisor::new(NonZeroUsize::MIN),
            clock: SharedClock::new(FixedClock),
            local_offset: time::UtcOffset::UTC,
            timings: RunTimings {
                poll: Duration::from_millis(20),
                hang: Duration::from_secs(20),
                stop_grace: Duration::from_secs(5),
            },
            agent_binary_dir: absolute(Path::new("/usr/bin")),
        });
        std::fs::write(tree.path().join(".fake-scenario"), format!("env-names {name}")).unwrap();
        let job = RunJob {
            sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
            task: task(),
            run: RunId::from_str("run-20261112-100001-r1r1").unwrap(),
            cli: CliKind::Claude,
            model: None,
            extra_args: CliArgs::default(),
            mode: RunMode::New {
                session_id: "0c4e9a52-7a11-4d0b-8f3e-5b2c6d1e9a07".parse::<SessionId>().unwrap(),
            },
            prompt: "Record the publication.".to_owned(),
            working_dir: absolute(tree.path()),
            identity: CommitIdentity::new("Fixture".to_owned(), "fixture@example.com".to_owned(), None),
            mcp_servers: BTreeMap::new(),
            context: None,
            output: None,
        };
        let verdict = engine.run(job, &CancellationToken::new()).await.unwrap();
        let RunVerdict::Finished(run) = verdict else {
            panic!("the fake CLI must finish");
        };
        assert_eq!(
            run.classified.end,
            RunEnd::Reported {
                outcome: RunOutcome::Done
            }
        );
        let records = std::fs::read_to_string(tree.path().join(".fake-env-names")).unwrap();
        let mut values: BTreeMap<String, String> = BTreeMap::new();
        for line in records.lines() {
            let (seen, value) = line.split_once('=').expect("one NAME=value line each");
            values.insert(seen.to_owned(), value.to_owned());
        }
        values.get(name).expect("the stand-in wrote the name").clone()
    }

    // Rule: a run of a `per-item` team is told its team is one, so the commit guard of the run can refuse a merge
    // that would bring another item's commits into the branch.
    #[tokio::test]
    async fn the_run_of_a_per_item_team_is_told_the_publication_mode() {
        let home = home_of(Some(PublicationMode::PerItem)).await;

        assert_eq!(saw(home, VARIABLE).await, "per-item");
    }

    // Rule: an integration run gets no variable, so the guard keeps judging merges the way it does today.
    #[tokio::test]
    async fn the_run_of_an_integration_team_is_not_told_the_publication_mode() {
        let home = home_of(Some(PublicationMode::Integration)).await;

        assert_eq!(saw(home, VARIABLE).await, UNSET);
    }

    // Rule: a run whose task is in no team is not told a mode either — nothing publishes it from an item branch.
    #[tokio::test]
    async fn the_run_of_a_task_outside_a_team_is_not_told_the_publication_mode() {
        let home = home_of(None).await;

        assert_eq!(saw(home, VARIABLE).await, UNSET);
    }

    /// Runs `test` of this file in a process of its own whose environment holds `AGENT_PUBLICATION=per-item`, as a
    /// daemon started from a shell that has the variable would; returns what the test harness printed.
    fn rerun_with_an_inherited_mode(test: &str) -> String {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("tests::{test}"), "--test-threads", "1"])
            .env(VARIABLE, "per-item")
            .output()
            .unwrap();
        let printed = format!(
            "{}{}",
            String::from_utf8(output.stdout).unwrap(),
            String::from_utf8(output.stderr).unwrap()
        );
        assert!(output.status.success(), "{printed}");
        printed
    }

    // Finding 5 of PR #598: the variable the daemon inherited never reaches a run it did not tell a mode, so an
    // integration run keeps its merges unjudged and a task outside a team is not told it is per-item.
    #[test]
    fn a_publication_mode_the_daemon_inherited_does_not_reach_a_run_it_did_not_tell() {
        for test in [
            "the_run_of_an_integration_team_is_not_told_the_publication_mode",
            "the_run_of_a_task_outside_a_team_is_not_told_the_publication_mode",
        ] {
            let printed = rerun_with_an_inherited_mode(test);

            assert!(printed.contains("test result: ok. 1 passed"), "{test}: {printed}");
        }
    }
}

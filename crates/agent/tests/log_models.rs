//! Scopeless CLI model profiles; parsing failures never need a daemon.
#[cfg(test)]
mod tests {
    use agent_core::history::MaxTextBytes;
    use agent_runtime::history::HistoryDb;
    use std::{
        path::Path,
        process::{Command, Output},
    };
    fn log(home: &Path, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_agent"))
            .env("AGENTS_HOME", home)
            .arg("log")
            .args(args)
            .output()
            .unwrap()
    }
    #[test]
    fn models_accepts_default_days_explicit_days_and_json_without_daemon() {
        let home = tempfile::tempdir().unwrap();
        drop(HistoryDb::open(&home.path().join("history.db"), MaxTextBytes::default()).unwrap());
        for (args, expected) in [
            (vec!["--models"], "No runs in the last 7 days.\n"),
            (vec!["--models", "--days", "2"], "No runs in the last 2 days.\n"),
            (vec!["--models", "--json"], ""),
        ] {
            let out = log(home.path(), &args);
            assert_eq!(
                out.status.code(),
                Some(0),
                "{args:?}: {}",
                String::from_utf8(out.stderr).unwrap()
            );
            assert_eq!(String::from_utf8(out.stdout).unwrap(), expected);
        }
    }
    #[test]
    fn models_clap_refuses_scopes_row_filters_reminders_and_story_formats() {
        let home = tempfile::tempdir().unwrap();
        drop(HistoryDb::open(&home.path().join("history.db"), MaxTextBytes::default()).unwrap());
        for extra in [
            vec!["--round", "round-20261203-100000-abcd"],
            vec!["--team", "team-20261203-100000-abcd"],
            vec!["--task", "task-20261203-100000-abcd"],
            vec!["--run", "run-20261203-100000-abcd"],
            vec!["--agent", "model-a"],
            vec!["--event", "run_started"],
            vec!["--level", "info"],
            vec!["--grep", "something"],
            vec!["--since", "2026-12-01T00:00:00Z"],
            vec!["--until", "2026-12-09T00:00:00Z"],
            vec!["-n", "1"],
            vec!["-f"],
            vec!["--stats"],
            vec!["--show", "log"],
            vec!["--reminders"],
            vec!["--calls"],
            vec!["--prompts"],
            vec!["--no-steps"],
            vec!["--full"],
        ] {
            let args = std::iter::once("--models")
                .chain(extra.iter().copied())
                .collect::<Vec<_>>();
            let out = log(home.path(), &args);
            assert_eq!(out.status.code(), Some(2), "{args:?}");
            assert_eq!(out.stdout, Vec::<u8>::new());
        }
    }
}

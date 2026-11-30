//! `agent log` tells in the "ended:" line how the process of a run ended, as a code or as a signal, read from the
//! `run_exits` table of the history; a run without a row is told as before.

#[cfg(test)]
#[path = "support/story_history.rs"]
#[expect(dead_code, reason = "the history builder is shared; this file uses its rounds only")]
mod story_history;

#[cfg(test)]
mod log_exits_process {
    use std::path::Path;
    use std::process::Command;

    use rusqlite::Connection;

    use super::story_history::write_history;

    /// The story of the first round of a history in which every run has the row `row` in `run_exits` (none when `row` is
    /// empty), as `agent log --round` prints it.
    fn story(row: &str) -> String {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let written = write_history(&home.join("history.db"));
        if !row.is_empty() {
            let raw = Connection::open(home.join("history.db")).unwrap();
            raw.execute_batch(&format!(
                "INSERT INTO run_exits (run, code, signal) SELECT run, {row} FROM runs;"
            ))
            .unwrap();
        }
        story_of(&home, written.rounds[0].as_str())
    }

    /// What `agent log --round <round>` prints in the home `home`.
    fn story_of(home: &Path, round: &str) -> String {
        let output = Command::new(env!("CARGO_BIN_EXE_agent"))
            .args(["log", "--round", round])
            .env_clear()
            .env("AGENTS_HOME", home)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    #[test]
    fn the_ended_line_tells_a_signal_that_ended_the_process() {
        let text = story("NULL, 15");

        assert!(text.contains("ended: reported DONE (signal 15)"), "{text}");
        assert!(!text.contains("exit code"), "{text}");
    }

    #[test]
    fn the_ended_line_tells_an_exit_code_of_the_process() {
        let text = story("2, NULL");

        assert!(text.contains("ended: reported DONE (exit code 2)"), "{text}");
    }

    #[test]
    fn the_ended_line_is_as_before_for_a_run_without_a_row() {
        let text = story("");

        assert!(text.contains("ended: reported DONE"), "{text}");
        assert!(!text.contains("(exit code") && !text.contains("(signal"), "{text}");
    }
}

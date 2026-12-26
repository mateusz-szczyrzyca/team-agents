//! Status uses the selected profile of each run, including old runs without a note.
use super::*;

fn show(note: Option<&str>) -> String {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&dir.path().to_str().unwrap().parse().unwrap());
    let round = detail(&team_with_rounds());
    if let Some(note) = note {
        let task = &round.tasks[0];
        let path = home
            .records_dir(&task.task)
            .join("runs")
            .join(task.runs[0].id().as_str())
            .join("strict-profile");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, note).unwrap();
    }
    render_round_with_profiles(&round, Zone::Fixed(UtcOffset::UTC), &BTreeMap::new(), Some(&home))
}

#[test]
fn status_shows_strict_reader_on_the_run() {
    let baseline = show(None);
    assert_eq!(
        show(Some("strict: reader\n")),
        baseline.replace("  running\n", "  running, strict: reader\n")
    );
}

#[test]
fn status_shows_a_skipped_reader() {
    let baseline = show(None);
    for cli in ["claude", "gemini", "opencode"] {
        let note = format!("strict: not reader ({cli})");
        assert_eq!(
            show(Some(&note)),
            baseline.replace("  running\n", &format!("  running, {note}\n"))
        );
    }
}

#[test]
fn a_run_without_a_profile_note_keeps_its_previous_status() {
    let state = team_with_rounds();
    assert_eq!(show(None), render_round(&detail(&state)));
}

#[test]
fn strict_profile_is_shown_on_the_running_task_line() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&dir.path().to_str().unwrap().parse().unwrap());
    let written = crate::log_command_tests::story_history::write_history(&home.history_file());
    let reader = agent_runtime::history::Reader::open(&home.history_file()).unwrap();
    let task = reader.runs_of_round(&written.rounds[0]).unwrap()[0]
        .start
        .value
        .task
        .clone();
    let runs = reader.newest_runs_of_task(&task, NonZeroUsize::MIN).unwrap();
    let run = &runs.runs.last().unwrap().start.value.run;
    let activity = Activity::new(home.clone(), Zone::Fixed(UtcOffset::UTC));
    let before = activity.of(&task);
    let path = home
        .records_dir(&task)
        .join("runs")
        .join(run.as_str())
        .join("strict-profile");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "strict: reader\n").unwrap();
    let expected = before.map_or_else(|| "strict: reader".to_owned(), |line| format!("{line}, strict: reader"));
    assert_eq!(activity.of(&task), Some(expected));
}

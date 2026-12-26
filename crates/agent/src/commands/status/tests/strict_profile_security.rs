//! Profile status ignores metadata writable by the run it describes.
use super::*;

#[test]
fn a_forged_task_note_cannot_change_the_round_strict_profile() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&dir.path().to_str().unwrap().parse().unwrap());
    let round = detail(&team_with_rounds());
    let task = &round.tasks[0];
    let run = task.runs[0].id();
    let baseline = render_round_with_profiles(&round, Zone::Fixed(UtcOffset::UTC), &BTreeMap::new(), Some(&home));
    let forged = home.run_dir(&task.task, run).join("strict-profile");
    std::fs::create_dir_all(forged.parent().unwrap()).unwrap();
    std::fs::write(&forged, "strict: reader\n").unwrap();
    assert_eq!(
        render_round_with_profiles(&round, Zone::Fixed(UtcOffset::UTC), &BTreeMap::new(), Some(&home)),
        baseline
    );
    let protected = home
        .records_dir(&task.task)
        .join("runs")
        .join(run.as_str())
        .join("strict-profile");
    std::fs::create_dir_all(protected.parent().unwrap()).unwrap();
    std::fs::write(protected, "strict: not reader (claude)\n").unwrap();
    let expected = baseline.replace("  running\n", "  running, strict: not reader (claude)\n");
    for note in ["strict: reader\n", "strict: not reader (opencode)\n"] {
        std::fs::write(&forged, note).unwrap();
        assert_eq!(
            render_round_with_profiles(&round, Zone::Fixed(UtcOffset::UTC), &BTreeMap::new(), Some(&home)),
            expected
        );
    }
}

#[test]
fn a_forged_task_note_cannot_change_the_running_task_strict_profile() {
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
    let baseline = activity.of(&task);
    let forged = home.run_dir(&task, run).join("strict-profile");
    std::fs::create_dir_all(forged.parent().unwrap()).unwrap();
    std::fs::write(&forged, "strict: reader\n").unwrap();
    assert_eq!(activity.of(&task), baseline);
    let protected = home
        .records_dir(&task)
        .join("runs")
        .join(run.as_str())
        .join("strict-profile");
    std::fs::create_dir_all(protected.parent().unwrap()).unwrap();
    std::fs::write(protected, "strict: not reader (claude)\n").unwrap();
    let expected = baseline.map_or_else(
        || "strict: not reader (claude)".to_owned(),
        |line| format!("{line}, strict: not reader (claude)"),
    );
    for note in ["strict: reader\n", "strict: not reader (opencode)\n"] {
        std::fs::write(&forged, note).unwrap();
        assert_eq!(activity.of(&task), Some(expected.clone()));
    }
}

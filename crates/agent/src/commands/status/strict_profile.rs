//! Displays the profile selected at launch, without inferring it from current configuration.
use agent_core::ids::{RunId, TaskId};
use agent_runtime::{process::error_chain, store::Home};

/// The recorded profile of one run, empty for an older or ordinary run without a note.
pub(super) fn of_run(home: &Home, task: &TaskId, run: &RunId) -> String {
    super::sandbox::read_bounded_line(&home.run_strict_profile_file(task, run), "strict", None)
        .trim_end()
        .to_owned()
}

/// The latest run's profile, when the history and its optional note identify one.
pub(super) fn of_task(home: &Home, task: &TaskId) -> Option<String> {
    let run = match super::guard::newest_run(home, task) {
        Ok(Some(run)) => run,
        Ok(None) => return None,
        // The context line reports unreadable history; no selected profile is known in that case.
        Err(error) => {
            tracing::debug!(error = %error_chain(&error), "the history cannot identify the strict run profile");
            return None;
        }
    };
    let profile = of_run(home, task, &run);
    if profile.is_empty() { None } else { Some(profile) }
}

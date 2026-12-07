//! The hooks directory an agent's `git` runs with: the repository's own hooks, and a `commit-msg` hook that asks the
//! harness whether the commit may be made (`agent guard-commit`).
//!
//! Git is pointed at the directory with `core.hooksPath` in the environment of the agent's run only, so the checkout of
//! the human and the files of the repository are not touched, and every CLI that commits through `git` is held to the
//! rule. The repository's own hooks keep running: each hook of the directory runs the repository's hook of its name, and
//! the `commit-msg` runs after the guard lets the commit through.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[cfg(test)]
mod tests;

use crate::git::{Git, GitError};

/// Why the hooks directory cannot be made.
#[derive(Debug, thiserror::Error)]
pub enum HooksError {
    /// Git cannot say where the repository keeps its hooks.
    #[error("cannot find the hooks of the repository")]
    Git(#[source] GitError),
    /// A path that goes into the hook is not plain text, or holds a line break or a NUL.
    #[error("the path {path:?} cannot be written into a hook")]
    Path {
        /// The path.
        path: PathBuf,
    },
    /// The directory or a hook cannot be made.
    #[error("cannot make {path:?}")]
    Make {
        /// What was being made.
        path: PathBuf,
        /// What the operating system said.
        source: std::io::Error,
    },
}

/// The hook that sees the message of a commit.
const COMMIT_MSG: &str = "commit-msg";

/// The exit status of `agent guard-commit` that refuses a commit.
const REFUSED: u8 = super::COMMIT_REFUSED_STATUS;

/// The mode of the hook: it is run by git.
const HOOK_MODE: u32 = 0o755;

/// The hooks git runs in a checkout: the hooks directory of a run has one for each, so that a commit in another
/// repository, made while the run's `core.hooksPath` is in the environment, finds that repository's own hooks.
const CLIENT_HOOKS: [&str; 17] = [
    "applypatch-msg",
    "pre-applypatch",
    "post-applypatch",
    "pre-commit",
    "pre-merge-commit",
    "prepare-commit-msg",
    "commit-msg",
    "post-commit",
    "pre-rebase",
    "post-checkout",
    "post-merge",
    "pre-push",
    "post-rewrite",
    "pre-auto-gc",
    "reference-transaction",
    "push-to-checkout",
    "post-index-change",
];

/// `path` quoted for a shell, which `sh` reads as the one word it is.
fn quoted(path: &Path) -> Result<String, HooksError> {
    let text = path
        .to_str()
        .filter(|text| !text.contains(['\n', '\0']))
        .ok_or_else(|| HooksError::Path {
            path: path.to_path_buf(),
        })?;
    Ok(format!("'{}'", text.replace('\'', "'\\''")))
}

/// How a hook asks git what the repository itself says: the configuration of the environment (`GIT_CONFIG_COUNT`, and
/// `GIT_CONFIG_PARAMETERS`, which git fills from `git -c`) is taken away, so that the hooks path of the run is not the
/// answer.
const PLAIN_GIT: &str = "GIT_CONFIG_COUNT=0 GIT_CONFIG_PARAMETERS=";

/// What a hook says about itself, and how it finds the hook that is to run: in the repository it was made for, the hook
/// `original`; in another, that repository's own hook of this `name`. A hook never runs itself.
fn chain(common_dir: &str, original: &str) -> String {
    format!(
        "# Made by team-agents for the runs of an agent; it is not part of the repository.\n\
         mine={common_dir}\n\
         if [ \"$here\" = \"$mine\" ]; then\n\
         \ttarget={original}\n\
         fi\n\
         if [ -x \"$target\" ] && [ ! \"$target\" -ef \"$0\" ]; then\n\
         \texec \"$target\" \"$@\"\n\
         fi\n"
    )
}

/// The name of the file, beside a run's hooks directory, that every call of its `commit-msg` hook appends one line to:
/// `guard <status>`, `skipped other-repo` or `skipped no-agent`.
const CALLS_FILE: &str = "commit-guard-calls";

/// Maximum time the guard may hold up a commit.
const GUARD_LIMIT: Duration = Duration::from_secs(5);

/// Exit status from `timeout` when the guard exceeds its deadline.
const TIMEOUT_STATUS: u8 = 124;

/// Exit status from `timeout` when the guard requires forced termination.
const KILLED_STATUS: u8 = 137;

/// Grace after the deadline before a guard ignoring termination is killed.
const GUARD_KILL_AFTER: Duration = Duration::from_secs(1);

/// How the hook treats a guard's exit status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Disposition {
    /// A timely refusal stops the commit.
    Refuse,
    /// A missed deadline allows the commit with a warning.
    Late,
    /// Any other result allows the commit.
    Allow,
}

/// Decides the fail-open policy independently of process execution.
fn disposition(status: u8) -> Disposition {
    match status {
        REFUSED => Disposition::Refuse,
        TIMEOUT_STATUS | KILLED_STATUS => Disposition::Late,
        _ => Disposition::Allow,
    }
}

/// Renders the policy into the shell that actually handles each exceptional status.
fn guard_case(status: u8) -> String {
    match disposition(status) {
        Disposition::Refuse => format!("{status}) exit {REFUSED} ;;"),
        Disposition::Late => {
            format!("{status}) printf '%s\\n' 'team-agents: commit guard timed out; allowing commit' >&2 ;;")
        }
        Disposition::Allow => String::new(),
    }
}

/// The text of the hook `name`: it runs the repository's own hook of that name, and `commit-msg` asks `agent` first, for
/// the repository it was made for only, writing what came of every call of it to [`CALLS_FILE`] beside the hooks.
fn hook_text(
    name: &str,
    agent: &Path,
    common_dir: &Path,
    original: &Path,
    limit: Duration,
) -> Result<String, HooksError> {
    let (common_dir, original) = (quoted(common_dir)?, quoted(original)?);
    let guard = if name == COMMIT_MSG {
        let agent = quoted(agent)?;
        let seconds = limit.as_secs_f64();
        let kill_after_seconds = GUARD_KILL_AFTER.as_secs_f64();
        let cases = (0..=u8::MAX)
            .map(guard_case)
            .filter(|case| !case.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        // Only the refusal of the guard (its status) stops the commit: a program that is missing or fails in another way
        // is a fault of the harness, and the checks before the review look at the commit again. The line goes into the
        // run's record either way, so a commit nobody could judge is seen afterwards: a record that cannot be written
        // never stands between the guard and the commit (`|| :`), because the answer must reach the commit even when
        // there is nowhere to write it. The guard is told the directory of this run so that it can leave the refusals
        // of a merge it does not allow there, where the daemon reads them back at the run's end.
        format!(
            "agent={agent}\n\
             code=0\n\
             if [ \"$here\" != {common_dir} ]; then\n\
             \tline='skipped other-repo'\n\
             elif [ ! -x \"$agent\" ]; then\n\
             \tline='skipped no-agent'\n\
             else\n\
             \ttimeout --kill-after={kill_after_seconds}s {seconds}s \"$agent\" guard-commit --run-dir \"$(dirname \"$0\")/..\" \"$1\"\n\
             \tcode=$?\n\
             \tline=\"guard $code\"\n\
             fi\n\
             printf '%s\\n' \"$line\" >> \"$(dirname \"$0\")/../{CALLS_FILE}\" 2>/dev/null || :\n\
             case \"$code\" in\n{cases}\nesac\n"
        )
    } else {
        String::new()
    };
    Ok(format!(
        "#!/bin/sh\n\
         paths=$({PLAIN_GIT} git rev-parse --path-format=absolute --git-common-dir --git-path hooks/{name} 2>/dev/null) || exit 0\n\
         here=${{paths%%'\n'*}}\n\
         target=${{paths#*'\n'}}\n\
         {guard}{chain}",
        chain = chain(&common_dir, &original)
    ))
}

/// Makes the hooks directory `into` for the agent's runs in the checkout of `git`: a hook for each hook git runs, which
/// runs the repository's own hook of that name — the repository's `core.hooksPath` followed, a hooks path of the
/// environment ignored — and, for `commit-msg`, asks `agent guard-commit` first. The hooks act for this repository only:
/// in another one they run that repository's own hooks. Returns `into`, which is what `core.hooksPath` is to name.
///
/// # Errors
/// [`HooksError`].
pub async fn install_hooks(git: &Git, into: &Path, agent: &Path) -> Result<PathBuf, HooksError> {
    let own = git.clone().without_ambient_config();
    let original = own.git_path("hooks").await.map_err(HooksError::Git)?;
    let common_dir = own.common_dir().await.map_err(HooksError::Git)?;
    let make = |path: &Path| {
        let path = path.to_path_buf();
        move |source| HooksError::Make { path, source }
    };
    tokio::fs::create_dir_all(into).await.map_err(make(into))?;
    for name in CLIENT_HOOKS {
        let hook = into.join(name);
        let text = hook_text(name, agent, &common_dir, &original.join(name), GUARD_LIMIT)?;
        // A hook of an earlier run is replaced whole, with its mode.
        tokio::fs::write(&hook, text).await.map_err(make(&hook))?;
        tokio::fs::set_permissions(&hook, std::fs::Permissions::from_mode(HOOK_MODE))
            .await
            .map_err(make(&hook))?;
    }
    Ok(into.to_path_buf())
}

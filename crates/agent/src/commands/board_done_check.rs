//! `agent _board_done_check <task>`: the check the bus asks at a `board_done`, answered from the task's recorded gate.
//!
//! The bus reads no gate record and no worktree. It runs this hidden command with the task's ID and reads the exit
//! status: 0 is a yes, [`NO_STATUS`] a no (the line on standard output tells the submitter what to do), anything else
//! is no answer, and the bus lets the result through and logs it. The answer is a yes when the task has no worktree of
//! its own code, or when a gate passed on a clean tree at the commit the worktree has out
//! ([`agent_core::board_done::board_done_verdict`]).

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::str::FromStr;

use agent_core::board_done::{Verdict, Worktree, board_done_verdict};
use agent_core::config::AbsolutePath;
use agent_core::ids::{InvalidId, TaskId};
use agent_core::state::GateTree;
use agent_runtime::git::{CommitIdentity, Git, GitError, MergeState, Revision, TreeState};
use agent_runtime::process::error_chain;
use agent_runtime::settings::{Settings, SettingsError};
use agent_runtime::store::{Home, StoreError, read_gate_record};
use agent_runtime::text_file::TextFileError;
use clap::Args;

/// The exit status of a no: the bus shows the line on standard output to the submitter.
pub(crate) const NO_STATUS: u8 = 3;

/// The name of the identity git is run with here: nothing is committed, but a handle has one.
const READER_NAME: &str = "team-agents";

/// The e-mail of that identity.
const READER_EMAIL: &str = "team-agents@team-agents.invalid";

/// The arguments of `agent _board_done_check`.
#[derive(Debug, Args)]
pub(crate) struct BoardDoneCheckArgs {
    /// The task whose result is submitted: the directory name of its task directory.
    #[arg(value_name = "TASK")]
    pub(crate) task: String,
}

/// Why `agent _board_done_check` could not answer yes or no.
#[derive(Debug, thiserror::Error)]
pub(crate) enum BoardDoneCheckError {
    /// A directory of the home cannot be read.
    #[error("cannot read {path:?}")]
    Read {
        /// The directory or file.
        path: PathBuf,
        /// The failure of the file system.
        #[source]
        source: io::Error,
    },
    /// The task's gate record cannot be read.
    #[error(transparent)]
    GateRecord(#[from] StoreError),
    /// The configuration cannot be read when falling back from an unreadable `worktrees/` directory.
    #[error("cannot read configuration to locate worktree")]
    Settings(#[from] SettingsError),
    /// The answer cannot be written.
    #[error("cannot write the answer")]
    Output(#[source] io::Error),
}

/// What the check says.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Answer {
    /// The result may be submitted.
    Yes,
    /// The result may not: the line tells why and what to do.
    No(String),
}

/// Answers for `args.task` in `home` on `out`, and gives the exit status of the answer.
///
/// # Errors
/// [`BoardDoneCheckError`] when the home, the gate record or `out` cannot be read or written.
pub(crate) async fn run(
    home: &Home,
    args: &BoardDoneCheckArgs,
    caller: Caller,
    out: &mut impl Write,
) -> Result<ExitCode, BoardDoneCheckError> {
    if caller == Caller::HostedBus
        && let Ok(task) = TaskId::from_str(&args.task)
        && let Some(path) = find_worktree(home, &task).await?
        && let RecordedCheck::Trusted { reader, gate } = recorded_check(home, &path, &task)
    {
        return trusted::run(&reader, gate.as_ref(), out).await;
    }
    match answer(home, &args.task, caller).await? {
        Answer::Yes => Ok(ExitCode::SUCCESS),
        Answer::No(line) => {
            writeln!(out, "{line}").map_err(BoardDoneCheckError::Output)?;
            Ok(ExitCode::from(NO_STATUS))
        }
    }
}

/// Who asks the board check. Only the bus the daemon hosts may trust the protected creation record of a worktree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Caller {
    /// The hosted bus of a sandboxed run.
    HostedBus,
    /// An external check whose verdict is advisory and whose gate copy is untrusted.
    Advisory,
    /// The daemon's own check, made by the round limit: it reads only the protected `records/<task>/gate.json` and never
    /// falls back to the task directory's copy, which a run can write.
    Other,
}

/// Whether the result of `task` may be submitted.
///
/// `caller` is [`Caller::HostedBus`] only for a check made by the bus the daemon hosts: the protected creation record of a worktree is
/// trusted there, and in every other call (a daemon round limit, an installation without the hosted bus) the check is
/// the one that has always answered, whatever records the creation of the worktree left.
///
/// # Errors
/// [`BoardDoneCheckError::Read`] when the home's directories cannot be read, [`BoardDoneCheckError::GateRecord`] when
/// the record is there and does not read.
pub(crate) async fn answer(home: &Home, task: &str, caller: Caller) -> Result<Answer, BoardDoneCheckError> {
    let task = match TaskId::from_str(task) {
        Ok(task) => task,
        Err(not_a_task) => return Ok(Answer::No(unknown_task(task, &not_a_task))),
    };
    let task_dir = home.task_dir(&task);
    let known = tokio::fs::try_exists(&task_dir)
        .await
        .map_err(|source| BoardDoneCheckError::Read {
            path: task_dir.clone(),
            source,
        })?;
    if !known {
        return Ok(Answer::No(format!(
            "unknown task {task}: it has no directory {}",
            task_dir.display()
        )));
    }
    let Some(path) = find_worktree(home, &task).await? else {
        return Ok(Answer::Yes);
    };
    if caller == Caller::HostedBus {
        match recorded_check(home, &path, &task) {
            RecordedCheck::Trusted { reader, gate } => return Ok(trusted::answer(&reader, gate.as_ref()).await),
            RecordedCheck::Refused(line) => return Ok(Answer::No(line)),
            RecordedCheck::Legacy => {}
        }
    }
    let worktree = match inspect(&path).await {
        Ok(worktree) => worktree,
        Err(problem) => {
            return Ok(Answer::No(format!(
                "cannot read the worktree {}: {}",
                path.display(),
                error_chain(&problem)
            )));
        }
    };
    let record = match caller {
        Caller::HostedBus | Caller::Other => read_gate_record(&home.gate_record_file(&task)).await?,
        // The protected record is what the daemon wrote; the task directory's copy only stands in for a task
        // whose record has not been written or moved yet.
        Caller::Advisory => match read_gate_record(&home.gate_record_file(&task)).await {
            Ok(Some(record)) => Some(record),
            // No protected record yet, or a sandbox that denies the records directory: the task directory's copy answers.
            Ok(None) => read_gate_record(&home.task_dir(&task).join("gate.json")).await?,
            Err(StoreError::ReadTaskFile {
                source: TextFileError::Read(source),
                ..
            }) if matches!(
                source.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
            ) =>
            {
                read_gate_record(&home.task_dir(&task).join("gate.json")).await?
            }
            Err(error) => return Err(BoardDoneCheckError::GateRecord(error)),
        },
    };
    Ok(match board_done_verdict(&worktree, record.as_ref()) {
        Verdict::Yes => Answer::Yes,
        no @ Verdict::No { .. } => Answer::No(no.message()),
    })
}

/// Old direct checks remain compatible; a present creation record must validate completely.
enum RecordedCheck {
    /// A legacy installation has no protected creation record.
    Legacy,
    /// The checkout and bounded gate record were validated.
    Trusted {
        /// Reader pinned to creation-time metadata.
        reader: Box<agent_runtime::git::trusted::reads::TrustedGitRead>,
        /// Last recorded gate, if any.
        gate: Option<agent_core::state::GateRecord>,
    },
    /// A present record or its checkout cannot be trusted.
    Refused(String),
}

/// Refuses malformed identities and gate files without letting the bus treat them as an unavailable check.
fn recorded_check(home: &Home, path: &Path, task: &TaskId) -> RecordedCheck {
    let reader = match crate::bus_identity::load(home, path) {
        Ok(reader) => reader,
        Err(crate::bus_identity::IdentityError::File(error))
            if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied) =>
        {
            return RecordedCheck::Legacy;
        }
        Err(error) => {
            return RecordedCheck::Refused(format!("cannot inspect the recorded worktree: {}", error_chain(&error)));
        }
    };
    let gate = match crate::commands::delegation_check::read_contained_plan(&home.gate_record_file(task)) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(gate) => Some(gate),
            Err(error) => {
                return RecordedCheck::Refused(format!("cannot read the recorded gate: {}", error_chain(&error)));
            }
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return RecordedCheck::Refused(format!("cannot read the recorded gate: {}", error_chain(&error))),
    };
    RecordedCheck::Trusted {
        reader: Box::new(reader),
        gate,
    }
}

/// The line for a task that is not one of the home's.
fn unknown_task(text: &str, why: &InvalidId) -> String {
    format!("unknown task {text:?}: {}", error_chain(why))
}

/// The worktree of `task`: `worktrees/<repository>/<task>` of the first repository that has one; `None` for a task of
/// no code (a reviewer, an investigator).
pub(crate) async fn find_worktree(home: &Home, task: &TaskId) -> Result<Option<PathBuf>, BoardDoneCheckError> {
    let worktrees = home.worktrees_dir();
    let read = |source| BoardDoneCheckError::Read {
        path: worktrees.clone(),
        source,
    };
    let mut repositories = match tokio::fs::read_dir(&worktrees).await {
        Ok(entries) => entries,
        // A home that never made a worktree has none.
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(None),
        // Inside a `full` Landlock sandbox `worktrees/` itself is not readable; fall back to probing each configured
        // repository's worktree path directly.
        Err(source) if source.kind() == io::ErrorKind::PermissionDenied => {
            return find_worktree_from_config(home, task).await;
        }
        Err(source) => return Err(read(source)),
    };
    while let Some(repository) = repositories.next_entry().await.map_err(read)? {
        let candidate = repository.path().join(task.as_str());
        match tokio::fs::metadata(&candidate).await {
            Ok(found) if found.is_dir() => return Ok(Some(candidate)),
            // A file of that name, or no entry: this repository has no worktree of the task.
            Ok(_) => {}
            Err(source) if source.kind() == io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(BoardDoneCheckError::Read {
                    path: candidate,
                    source,
                });
            }
        }
    }
    Ok(None)
}

/// Locates `task`'s worktree by checking `worktrees/<repo>/<task>` for each configured repository in `agents.toml`.
async fn find_worktree_from_config(home: &Home, task: &TaskId) -> Result<Option<PathBuf>, BoardDoneCheckError> {
    let config = Settings::load_config(home).await?;
    for repo in config.repo_names() {
        let candidate = home.worktree_dir(repo, task);
        match tokio::fs::metadata(&candidate).await {
            Ok(found) if found.is_dir() => return Ok(Some(candidate)),
            Ok(_) => {}
            // Another repository's directory may not exist or may be denied by the sandbox.
            Err(source)
                if source.kind() == io::ErrorKind::NotFound || source.kind() == io::ErrorKind::PermissionDenied => {}
            Err(source) => {
                return Err(BoardDoneCheckError::Read {
                    path: candidate,
                    source,
                });
            }
        }
    }
    Ok(None)
}

/// Why the worktree cannot be read.
#[derive(Debug, thiserror::Error)]
enum InspectError {
    /// The path is not UTF-8 text.
    #[error("the path is not UTF-8 text")]
    NotText,
    /// The path is not absolute.
    #[error("the path is not absolute")]
    NotAbsolute(#[source] agent_core::config::InvalidValue),
    /// Git cannot say what the worktree holds.
    #[error("git cannot say what the worktree holds")]
    Git(#[source] GitError),
}

/// What git says about the worktree at `path`: the commit it has out and whether the tree is clean.
///
/// A merge that waits to be committed makes the tree not clean, as it does for the gate that recorded the result.
async fn inspect(path: &Path) -> Result<Worktree, InspectError> {
    let text = path.to_str().ok_or(InspectError::NotText)?;
    let absolute = AbsolutePath::from_str(text).map_err(InspectError::NotAbsolute)?;
    let git = Git::new(
        absolute,
        CommitIdentity::new(READER_NAME.to_owned(), READER_EMAIL.to_owned(), None),
    );
    let head = git.rev_parse(&Revision::Head).await.map_err(InspectError::Git)?;
    let changes = git.tree_state().await.map_err(InspectError::Git)?;
    let merge = git.merge_state().await.map_err(InspectError::Git)?;
    let tree = match (changes, merge) {
        (TreeState::Clean, MergeState::NotMerging) => GateTree::Clean,
        (TreeState::Clean, MergeState::InProgress) | (TreeState::Dirty(_), _) => GateTree::NotClean,
    };
    Ok(Worktree::Out { head, tree })
}

#[cfg(test)]
mod tests;

pub(crate) mod trusted;

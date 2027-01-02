//! The state store: the layout of `AGENTS_HOME`, its exclusive daemon lock, and atomic state files.
//!
//! The daemon is the only writer of its home (`docs/architecture.md`, "Process model"): [`StateStore::open`] takes an
//! exclusive `flock` on `daemon.lock` and holds it as long as the store lives, so a second daemon on the same home is
//! refused instead of racing the first. The state is saved as a whole, through a temporary file and a rename, so a
//! crash leaves either the old state or the new one.

use std::fs::File;
use std::io::{self, Write};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::string::FromUtf8Error;

use agent_core::config::{AbsolutePath, RepoName};
use agent_core::ids::{RunId, TaskId, TeamId};
use agent_core::state::{
    AcceptanceQuestion, AfterMergeQuestion, ChecksRecord, GateRecord, MAX_STATE_BYTES, PrNumber, ProducedListQuestion,
    RenderError, StageCheckRecord, StageObservation, StageQuestion, State, StateError, Timestamp,
};
use tempfile::NamedTempFile;
use tokio::io::AsyncReadExt;
use tokio::task::JoinError;

use crate::text_file::{TextFileError, read_run_input, read_text_file};

mod records;

/// The state file in the home.
const STATE_FILE: &str = "state.json";

/// The database of the history in the home.
const HISTORY_FILE: &str = "history.db";

/// The file whose lock says that a daemon owns the home.
const LOCK_FILE: &str = "daemon.lock";

/// The directory of the tasks in the home; one directory per task.
pub(crate) const TASKS_DIR: &str = "tasks";

/// The daemon-owned task records, outside the writable directories of runs.
pub(crate) const RECORDS_DIR: &str = "records";

/// The directory of the runs inside a task's directory; one directory per run.
pub(crate) const RUNS_DIR: &str = "runs";

/// The default directory of the notification files in the home.
const NOTIFICATIONS_DIR: &str = "notifications";

/// The Unix socket the daemon listens on, in the home.
const SOCKET_FILE: &str = "agent.sock";

/// The directory in the home that holds the supervisors' socket.
pub const SUPERVISOR_SOCKET_DIR: &str = "supervisor-socket";

/// The Unix socket the daemon listens on for configured supervisors, inside its private directory.
pub const SUPERVISOR_SOCKET_FILE: &str = "supervisor.sock";

/// The configuration file in the home.
const CONFIG_FILE: &str = "agents.toml";

/// The directory in the home that holds the daemon's copy of the configuration for its runs.
const RUN_CONFIG_DIR: &str = "run-config";

/// The directory in the home that holds the per-repository rules files.
const RULES_DIR: &str = "rules";

/// The file of the secrets in the home.
const SECRETS_FILE: &str = "secrets.toml";

/// The directory of the prompt files in the home, where the installation puts them.
const PROMPTS_DIR: &str = "prompts";

/// The directory of the git worktrees in the home; one directory per repository, inside it one per task.
const WORKTREES_DIR: &str = "worktrees";

/// The directory under the home where the bundles of removed teams are written.
const REMOVED_DIR: &str = "removed";

/// The directory under the home that keeps, per repository, the checkout its snapshots are pruned in: one file per
/// repository, named after it, holding the absolute path of the checkout.
const SNAPSHOT_CHECKOUTS_DIR: &str = "snapshot-checkouts";

/// The legacy activity filename; retained for identifying old files, never written.
const ACTIVITY_FILE: &str = "activity.jsonl";

/// The file in a task's directory that holds the last gate record of the task.
const GATE_RECORD_FILE: &str = "gate.json";

/// The preceding gate, kept separately so old gate records remain unchanged.
const PREVIOUS_GATE_FILE: &str = "gate-previous.json";

/// The name of the file with the record of the checks before a review, in the directory of the lead's task.
const CHECKS_RECORD_FILE: &str = "checks.json";

/// The name of the file with the stage check results of a task, in its protected records directory.
const STAGES_RECORD_FILE: &str = "stages.json";
/// The name of the file with the running observation checks of a task, beside the stage check results.
const OBSERVATIONS_FILE: &str = "observations.json";
/// The file of the stage questions of a task, beside the stage check results.
const STAGE_QUESTIONS_FILE: &str = "stage-questions.json";

/// The file of the acceptance question of a task, beside the stage questions.
const ACCEPTANCE_QUESTION_FILE: &str = "acceptance-questions.json";

/// The file of the after-merge questions of a task, beside the acceptance question; absent when there are none.
const AFTER_MERGE_QUESTION_FILE: &str = "after-merge-questions.json";

/// The file of the produced-list questions of a task, beside the after-merge questions; absent when there are none.
const PRODUCED_LIST_FILE: &str = "produced-lists.json";

/// The file in a task's directory holding the Landlock rules for the task's sandboxed runs.
const SANDBOX_RULES_FILE: &str = "sandbox-rules.json";

/// The file in a task's directory holding the formatted Landlock protections line of its latest sandboxed run.
const SANDBOX_STATUS_FILE: &str = "sandbox-status";

/// The file in a task's directory holding the active run's cgroup directory path while it runs.
pub const TASK_RUN_CGROUP_FILE: &str = "run-cgroup";

/// The file in a task's directory holding the last run's cgroup limit-hit cause sentence.
pub const TASK_RUN_LIMIT_HIT_FILE: &str = "run-limit-hit";

/// The file in the home root holding the daemon's formatted per-run cgroup limits status line.
const RUN_LIMITS_STATUS_FILE: &str = "run-limits-status";

/// Prefix of the temporary file a save writes in the home before it renames it over the state file.
const TEMP_PREFIX: &str = ".state-";

/// Suffix of the temporary file of a save.
const TEMP_SUFFIX: &str = ".tmp";

/// The name of the environment variable that says where the harness keeps its files: the commands find the daemon's
/// socket through it, and the daemon gives it to the runs it starts so that the commands an agent runs find it too.
pub const HOME_VARIABLE: &str = "AGENTS_HOME";

/// The name of the environment variable that chooses the directory of the prompt files when `--prompts-dir` is not
/// given: the daemon, `agent guard-commit`, and `agent checkpoints` read it, and the daemon passes the directory it
/// uses to every run under this name so in-run hooks read the same prompts.
pub const PROMPTS_DIR_VARIABLE: &str = "AGENTS_PROMPTS_DIR";

/// The file in a run's directory that holds the reason the commit guard of the run was off.
const COMMIT_GUARD_OFF_FILE: &str = "commit-guard-off";

/// The file in a run's directory that holds the commits that bypassed the commit guard.
const COMMIT_GUARD_BYPASSED_FILE: &str = "commit-guard-bypassed";

/// The file in a run's directory that holds the merges the commit guard of the run refused because they bring in a
/// commit outside `origin/<base>`: one `<merged> <base>` line for each refusal, written by the run's hooks.
const COMMIT_REFUSED_FOREIGN_MERGE_FILE: &str = "commit-refused-foreign-merge";

/// The layout of `AGENTS_HOME`: where each file and directory of the harness lives.
///
/// Paths are derived from the root and the validated IDs, so no input can name a place outside the home.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Home {
    /// The home directory.
    root: AbsolutePath,
}

impl Home {
    /// The home at `root`.
    #[must_use]
    pub fn new(root: &AbsolutePath) -> Self {
        Self { root: root.clone() }
    }

    /// The home directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        self.root.as_path()
    }

    /// The home directory, as the absolute path of UTF-8 text the home was made from.
    #[must_use]
    pub fn absolute_root(&self) -> &AbsolutePath {
        &self.root
    }

    /// The state file.
    #[must_use]
    pub fn state_file(&self) -> PathBuf {
        self.root().join(STATE_FILE)
    }

    /// The path of the daemon's most recent heartbeat file, `AGENTS_HOME/daemon.alive`.
    #[must_use]
    pub fn daemon_alive_file(&self) -> PathBuf {
        self.root().join("daemon.alive")
    }

    /// Reads the previous heartbeat; missing or damaged files do not prevent startup.
    pub async fn read_alive(&self) -> Option<Timestamp> {
        /// A heartbeat is one timestamp; bound damaged or unrelated files before reading them.
        const MAX_ALIVE_BYTES: usize = 128;
        let path = self.daemon_alive_file();
        let file = match read_text_file(&path, MAX_ALIVE_BYTES).await {
            Ok(file) => file?,
            Err(source) => {
                tracing::warn!(path = %path.display(), error = %crate::process::error_chain(&source), "cannot read daemon heartbeat");
                return None;
            }
        };
        match file.text.trim().parse() {
            Ok(now) => Some(now),
            Err(source) => {
                tracing::warn!(path = %path.display(), error = %crate::process::error_chain(&source), "cannot parse daemon heartbeat");
                None
            }
        }
    }

    /// Atomically replaces the heartbeat with one RFC 3339 line.
    ///
    /// # Errors
    /// Returns [`crate::text_file::ReplaceError`] when the file cannot be replaced.
    pub async fn write_alive(&self, now: Timestamp) -> Result<(), crate::text_file::ReplaceError> {
        crate::text_file::replace_text_file(&self.daemon_alive_file(), &format!("{now}\n"), 0o600).await
    }

    /// The database of the history, `history.db`.
    #[must_use]
    pub fn history_file(&self) -> PathBuf {
        self.root().join(HISTORY_FILE)
    }

    /// The lock file of the daemon.
    #[must_use]
    pub fn lock_file(&self) -> PathBuf {
        self.root().join(LOCK_FILE)
    }

    /// The directory that holds the directories of all tasks.
    #[must_use]
    pub fn tasks_dir(&self) -> PathBuf {
        self.root().join(TASKS_DIR)
    }

    /// The directory of `task`: its questions files, its activity log and its runs.
    #[must_use]
    pub fn task_dir(&self, task: &TaskId) -> PathBuf {
        self.tasks_dir().join(task.as_str())
    }

    /// The daemon-owned records of `task`, outside its writable run directory.
    #[must_use]
    pub fn records_dir(&self, task: &TaskId) -> PathBuf {
        self.root().join(RECORDS_DIR).join(task.as_str())
    }

    /// The build directory the step checks of `task` share, kept between checks and moved into each checkout while
    /// it runs. It lives outside the task's own verification directories, so that `verify/<task>` is empty after a
    /// check.
    #[must_use]
    pub fn check_build_dir(&self, task: &TaskId) -> PathBuf {
        self.root().join("verify").join("check-build").join(task.as_str())
    }

    /// The activity log of `task`.
    #[must_use]
    pub fn activity_log(&self, task: &TaskId) -> PathBuf {
        self.task_dir(task).join(ACTIVITY_FILE)
    }

    /// The directory of one run of `task`: where its output files go.
    #[must_use]
    pub fn run_dir(&self, task: &TaskId, run: &RunId) -> PathBuf {
        self.task_dir(task).join(RUNS_DIR).join(run.as_str())
    }

    /// The protected strict profile selected for one run, retained independently of later configuration changes.
    #[must_use]
    pub fn run_strict_profile_file(&self, task: &TaskId, run: &RunId) -> PathBuf {
        self.records_dir(task)
            .join("runs")
            .join(run.as_str())
            .join("strict-profile")
    }

    /// The directory of the runs of `task`: a directory for each, named by its ID.
    #[must_use]
    pub fn runs_dir(&self, task: &TaskId) -> PathBuf {
        self.task_dir(task).join(RUNS_DIR)
    }

    /// The default directory of the notification files.
    #[must_use]
    pub fn notifications_dir(&self) -> PathBuf {
        self.root().join(NOTIFICATIONS_DIR)
    }

    /// The Unix socket of the daemon.
    #[must_use]
    pub fn socket_file(&self) -> PathBuf {
        self.root().join(SOCKET_FILE)
    }

    /// The private directory of the supervisors' socket, `AGENTS_HOME/supervisor-socket`.
    #[must_use]
    pub fn supervisor_socket_dir(&self) -> PathBuf {
        self.root().join(SUPERVISOR_SOCKET_DIR)
    }

    /// The Unix socket of the supervisors, `AGENTS_HOME/supervisor-socket/supervisor.sock`.
    #[must_use]
    pub fn supervisor_socket_file(&self) -> PathBuf {
        self.supervisor_socket_dir().join(SUPERVISOR_SOCKET_FILE)
    }

    /// The configuration file, `agents.toml`.
    #[must_use]
    pub fn config_file(&self) -> PathBuf {
        self.root().join(CONFIG_FILE)
    }

    /// The directory that holds the daemon's copy of the configuration for its runs.
    #[must_use]
    pub fn run_config_dir(&self) -> PathBuf {
        self.root().join(RUN_CONFIG_DIR)
    }

    /// The daemon's copy of the configuration, `run-config/agents.toml`, that in-run commands read.
    #[must_use]
    pub fn run_config_file(&self) -> PathBuf {
        self.run_config_dir().join(CONFIG_FILE)
    }

    /// The directory of the repository rules files, `rules/`.
    #[must_use]
    pub fn rules_dir(&self) -> PathBuf {
        self.root().join(RULES_DIR)
    }

    /// The directory of the daemon's copies of the rules files, `run-config/rules/`.
    #[must_use]
    pub fn run_config_rules_dir(&self) -> PathBuf {
        self.run_config_dir().join(RULES_DIR)
    }

    /// The file of the secrets, `secrets.toml`.
    #[must_use]
    pub fn secrets_file(&self) -> PathBuf {
        self.root().join(SECRETS_FILE)
    }

    /// The directory the installation keeps the prompt files in.
    #[must_use]
    pub fn prompts_dir(&self) -> PathBuf {
        self.root().join(PROMPTS_DIR)
    }

    /// The directory that holds the worktrees of every repository: `<repo>/<task>` inside it is a task's worktree.
    #[must_use]
    pub fn worktrees_dir(&self) -> PathBuf {
        self.root().join(WORKTREES_DIR)
    }

    /// The file that keeps the checkout of `repo` that its numbered snapshots are pruned in, once no worktree of the
    /// repository may be left: it holds the absolute path of the checkout as UTF-8 text.
    #[must_use]
    pub fn snapshot_checkout_file(&self, repo: &RepoName) -> PathBuf {
        self.root().join(SNAPSHOT_CHECKOUTS_DIR).join(repo.as_str())
    }

    /// The git bundle that keeps the unmerged branches of the removed team `team`.
    #[must_use]
    pub fn removed_bundle(&self, team: &TeamId) -> PathBuf {
        self.root().join(REMOVED_DIR).join(format!("{team}.bundle"))
    }

    /// The git worktree of `task`, a task of a team that works on `repo`.
    #[must_use]
    pub fn worktree_dir(&self, repo: &RepoName, task: &TaskId) -> PathBuf {
        self.worktrees_dir().join(repo.as_str()).join(task.as_str())
    }

    /// The file with the output of the `run`-th gate run of `task`, in the task's directory.
    #[must_use]
    pub fn gate_log(&self, task: &TaskId, run: NonZeroU32) -> PathBuf {
        self.task_dir(task).join(format!("gate-{run}.log"))
    }

    /// The file with the output of the `run`-th stage check of `task`, in the task's directory.
    #[must_use]
    pub fn stage_log(&self, task: &TaskId, run: NonZeroU32) -> PathBuf {
        self.task_dir(task).join(format!("stage-{run}.log"))
    }

    /// The file a reviewer `task` writes its findings of the review of pull request `pull_request`, pass `pass`, to: in
    /// the task's directory, where the reviewer that takes over finds nothing of it, only the checkpoint's copy.
    #[must_use]
    pub fn review_findings_file(&self, task: &TaskId, pull_request: agent_core::state::PrNumber, pass: u32) -> PathBuf {
        self.task_dir(task)
            .join(format!("review-pr{pull_request}-pass{pass}-findings.md"))
    }

    /// The file with the last gate record of `task`, in its protected records directory.
    #[must_use]
    pub fn gate_record_file(&self, task: &TaskId) -> PathBuf {
        self.records_dir(task).join(GATE_RECORD_FILE)
    }

    /// The protected file of checks before a review that `task`, the lead of a team, keeps.
    #[must_use]
    pub fn checks_file(&self, task: &TaskId) -> PathBuf {
        self.records_dir(task).join(CHECKS_RECORD_FILE)
    }

    /// The protected file with the stage check results of `task`.
    #[must_use]
    pub fn stages_file(&self, task: &TaskId) -> PathBuf {
        self.records_dir(task).join(STAGES_RECORD_FILE)
    }

    /// The file with the running observation checks of `task`, in its protected records directory.
    #[must_use]
    pub fn observations_file(&self, task: &TaskId) -> PathBuf {
        self.records_dir(task).join(OBSERVATIONS_FILE)
    }

    /// The file of the stage questions of `task`, in its protected records directory.
    #[must_use]
    pub fn stage_questions_file(&self, task: &TaskId) -> PathBuf {
        self.records_dir(task).join(STAGE_QUESTIONS_FILE)
    }

    /// The file of the acceptance question of `task`, in its protected records directory.
    #[must_use]
    pub fn acceptance_question_file(&self, task: &TaskId) -> PathBuf {
        self.records_dir(task).join(ACCEPTANCE_QUESTION_FILE)
    }

    /// The file of the after-merge questions of `task`, in its protected records directory.
    #[must_use]
    pub fn after_merge_question_file(&self, task: &TaskId) -> PathBuf {
        self.records_dir(task).join(AFTER_MERGE_QUESTION_FILE)
    }

    /// The file of the produced-list questions of `task`, in its protected records directory.
    #[must_use]
    pub fn produced_list_file(&self, task: &TaskId) -> PathBuf {
        self.records_dir(task).join(PRODUCED_LIST_FILE)
    }

    /// The file holding the Landlock rules (`sandbox-rules.json`) for `task`, in the task's directory.
    #[must_use]
    pub fn sandbox_rules_file(&self, task: &TaskId) -> PathBuf {
        self.task_dir(task).join(SANDBOX_RULES_FILE)
    }

    /// Daemon-owned copy of `task`'s sandbox rules outside the task directory, used to derive resource-run rules.
    #[must_use]
    pub fn resource_base_rules_file(&self, task: &TaskId) -> PathBuf {
        self.root.as_path().join("resources").join(format!("base-{task}.json"))
    }

    /// The file holding the formatted Landlock protections line (`sandbox-status`) for `task`, in the task's directory.
    #[must_use]
    pub fn sandbox_status_file(&self, task: &TaskId) -> PathBuf {
        self.task_dir(task).join(SANDBOX_STATUS_FILE)
    }

    /// The file holding the active run's cgroup path (`run-cgroup`) for `task`, in the task's directory.
    #[must_use]
    pub fn task_run_cgroup_file(&self, task: &TaskId) -> PathBuf {
        self.task_dir(task).join(TASK_RUN_CGROUP_FILE)
    }

    /// The file holding the last run's cgroup limit-hit sentence (`run-limit-hit`) for `task`, in the task's directory.
    #[must_use]
    pub fn task_run_limit_hit_file(&self, task: &TaskId) -> PathBuf {
        self.task_dir(task).join(TASK_RUN_LIMIT_HIT_FILE)
    }

    /// The file in the home root holding the daemon's run-limits status line (`run-limits-status`).
    #[must_use]
    pub fn run_limits_status_file(&self) -> PathBuf {
        self.root.as_path().join(RUN_LIMITS_STATUS_FILE)
    }

    /// The protected file with the full text of the findings of fix pass number `pass` that `task`, a lead, is answering,
    /// in the task's records directory, which a run cannot write. Each pass has a file of its own, so that a pass whose
    /// file could not be written never points to the findings of the one before.
    #[must_use]
    pub fn fix_pass_findings_file_of(&self, task: &TaskId, pr: PrNumber, pass: usize) -> PathBuf {
        self.records_dir(task)
            .join(format!("fix-pass-{pass}-pr{pr}-findings.md"))
    }

    /// The disposable copy of the findings of fix pass `pass` that the run of `task` reads, in the task's directory, which
    /// a run can write: written from the protected file and never read back by the daemon.
    #[must_use]
    pub fn fix_pass_findings_copy_of(&self, task: &TaskId, pr: PrNumber, pass: usize) -> PathBuf {
        self.task_dir(task).join(format!("fix-pass-{pass}-pr{pr}-findings.md"))
    }

    /// Reads findings of `pr` and its review `pass`, falling back to the older task-wide name.
    ///
    /// # Errors
    /// Returns [`crate::text_file::TextFileError`] if the file cannot be read within `limit` bytes.
    pub async fn read_fix_pass_findings(
        &self,
        task: &TaskId,
        pr: PrNumber,
        pass: usize,
        limit: usize,
    ) -> Result<Option<crate::text_file::TextFile>, crate::text_file::TextFileError> {
        let path = self.fix_pass_findings_file_of(task, pr, pass);
        if let Some(file) = crate::text_file::read_text_file(&path, limit).await? {
            Ok(Some(file))
        } else {
            let legacy = self.records_dir(task).join(format!("fix-pass-{pass}-findings.md"));
            crate::text_file::read_text_file(&legacy, limit).await
        }
    }

    /// The protected review report of pull request `pr` that `task` gave after `pass` fix passes.
    #[must_use]
    pub fn review_report_file(&self, task: &TaskId, pr: PrNumber, pass: u32) -> PathBuf {
        self.records_dir(task).join(format!("review-pr{pr}-pass{pass}.md"))
    }

    /// The questions file number `number` of `task` that the human answers, in the task's records.
    #[must_use]
    pub fn questions_file(&self, task: &TaskId, number: NonZeroU32) -> PathBuf {
        self.records_dir(task).join(format!("questions-{number}.md"))
    }

    /// The questions file number `number` of `task` as its run wrote it, in the task's directory. The daemon takes the
    /// questions from it when the run ends; its answers are never read from it.
    #[must_use]
    pub fn run_questions_file(&self, task: &TaskId, number: NonZeroU32) -> PathBuf {
        self.task_dir(task).join(format!("questions-{number}.md"))
    }

    /// The name a run's questions file takes when it is set aside, number `copy`, in the task's directory: the daemon has
    /// taken its questions into the records, and the file the run wrote is out of the way of the next questions.
    #[must_use]
    pub fn run_questions_set_aside_file(&self, task: &TaskId, number: NonZeroU32, copy: NonZeroU32) -> PathBuf {
        self.task_dir(task)
            .join(format!("questions-{number}.set-aside-{copy}.md"))
    }

    /// The copy of the questions number `number` of `task` as the harness asked them, in the task's records directory
    /// (`records/<task>/`), not the run's directory: the text the questions file is restored to when a run of the team
    /// wrote the answers itself.
    #[must_use]
    pub fn questions_asked_file(&self, task: &TaskId, number: NonZeroU32) -> PathBuf {
        self.records_dir(task).join(format!("questions-{number}.asked.md"))
    }

    /// The set-aside copy number `copy` of a stray questions file number `number` of `task`, in the task's records directory
    /// (`records/<task>/`), where the human's copy lies.
    #[must_use]
    pub fn questions_set_aside_file(&self, task: &TaskId, number: NonZeroU32, copy: NonZeroU32) -> PathBuf {
        self.records_dir(task)
            .join(format!("questions-{number}.set-aside-{copy}.md"))
    }

    /// The note of `task` for the questions number `number` that holds the time the checks wrote them, or the time their
    /// answers were last refused as written by a run of the team: the steps of the runs from then on count against an
    /// answer saved in the questions file.
    #[must_use]
    pub fn questions_checked_since_file(&self, task: &TaskId, number: NonZeroU32) -> PathBuf {
        self.records_dir(task).join(format!("questions-{number}.checked-since"))
    }

    /// The text the daemon last published as the copy of the questions number `number` of `task` while its run went on,
    /// in the records. A copy the human has not changed still equals it, and the copy is then refreshed with the run's
    /// last text; a copy that differs is the human's and is kept.
    #[must_use]
    pub fn questions_published_file(&self, task: &TaskId, number: NonZeroU32) -> PathBuf {
        self.records_dir(task).join(format!("questions-{number}.published.md"))
    }

    /// The note of `task` for the questions number `number` that exists once the run that put the checks to the human
    /// has been judged: a save found before it is judged from the ask, one found after it from the moment the human was
    /// asked, so that a crash between the end of that run and its judgement does not let the run's own answer through.
    #[must_use]
    pub fn questions_run_judged_file(&self, task: &TaskId, number: NonZeroU32) -> PathBuf {
        self.records_dir(task).join(format!("questions-{number}.run-judged"))
    }

    /// The complete first prompt of the task's current session, overwritten when a new session starts.
    #[must_use]
    pub fn session_prompt_file(&self, task: &TaskId) -> PathBuf {
        self.records_dir(task).join("session-prompt.md")
    }

    /// The disposable copy of the session prompt that the run of `task` reads, in the task's directory: written at each run
    /// start and never read back by the daemon.
    #[must_use]
    pub fn session_prompt_copy_file(&self, task: &TaskId) -> PathBuf {
        self.task_dir(task).join("session-prompt.md")
    }

    /// The file where measured free disk space in bytes is recorded.
    #[must_use]
    pub fn free_space_file(&self) -> PathBuf {
        self.root().join(".free_space")
    }

    /// The file in the run directory of `task`/`run` that holds the reason the commit guard was off at
    /// the start of the run: line 1 is the reason (`disabled`, `no_binary`, `no_hooks`) and line 2,
    /// when present, is a detail (a path or an error chain).
    #[must_use]
    pub fn commit_guard_off_file(&self, task: &TaskId, run: &RunId) -> PathBuf {
        self.run_dir(task, run).join(COMMIT_GUARD_OFF_FILE)
    }

    /// The file in the run directory of `task`/`run` that holds the commits that bypassed the
    /// commit guard, one per line.
    #[must_use]
    pub fn commit_guard_bypassed_file(&self, task: &TaskId, run: &RunId) -> PathBuf {
        self.run_dir(task, run).join(COMMIT_GUARD_BYPASSED_FILE)
    }

    /// The file in the run directory of `task`/`run` that holds the merges the commit guard refused, one
    /// `<merged> <base>` line each, for the `commit_refused_foreign_merge` event of the run's end.
    #[must_use]
    pub fn commit_refused_foreign_merge_file(&self, task: &TaskId, run: &RunId) -> PathBuf {
        self.run_dir(task, run).join(COMMIT_REFUSED_FOREIGN_MERGE_FILE)
    }

    /// The repository and the task of `directory` when it is `<repository>/<task>` or deeper under
    /// the worktrees directory of this home. Returns `None` when `directory` is not under the worktrees
    /// or is not named like a task.
    #[must_use]
    pub fn worktree_of(&self, directory: &Path) -> Option<(RepoName, TaskId)> {
        worktree_under(&self.worktrees_dir(), directory)
    }
}

/// The repository and the task of `directory` when it is `<repository>/<task>[/...]` under `worktrees`. It is the
/// pure part of [`Home::worktree_of`], for a caller that holds the resolved path of the worktrees directory.
#[must_use]
pub fn worktree_under(worktrees: &Path, directory: &Path) -> Option<(RepoName, TaskId)> {
    let Ok(inside) = directory.strip_prefix(worktrees) else {
        // Not under the worktrees: the directory is no task's.
        return None;
    };
    let mut names = inside.components();
    let repository = names.next()?.as_os_str().to_str()?;
    let name = names.next()?.as_os_str().to_str()?;
    let Ok(repository) = repository.parse() else {
        // A directory not named like a repository holds no task's worktree.
        tracing::debug!(%repository, "a directory under the worktrees is not named like a repository");
        return None;
    };
    match name.parse() {
        Ok(task) => Some((repository, task)),
        // A directory not named like a task is no task's worktree.
        Err(not_a_task) => {
            tracing::debug!(%not_a_task, "a directory under the worktrees is not named like a task");
            None
        }
    }
}

/// Why a store operation failed.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The home directory (or its tasks directory) cannot be created.
    #[error("cannot create the directory {path:?}")]
    CreateDir {
        /// The directory.
        path: PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
    /// The lock file cannot be opened.
    #[error("cannot open the lock file {path:?}")]
    OpenLock {
        /// The lock file.
        path: PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
    /// Another daemon owns the home: it holds the lock.
    #[error("another agent daemon owns this home: {path:?} is locked; stop it first or use another AGENTS_HOME")]
    HomeLocked {
        /// The lock file.
        path: PathBuf,
    },
    /// The lock cannot be taken for a reason other than another owner.
    #[error("cannot lock {path:?}")]
    Lock {
        /// The lock file.
        path: PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
    /// A temporary file of an earlier, interrupted save cannot be removed.
    #[error("cannot remove the leftover temporary file {path:?}")]
    RemoveTemp {
        /// The temporary file.
        path: PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
    /// A copy of a run's input cannot be removed, so the daemon would keep reading a file the run deleted.
    #[error("cannot remove the copy {path:?} of a run's input")]
    RemoveCopy {
        /// The copy.
        path: PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
    /// The home directory cannot be listed to look for leftovers.
    #[error("cannot list the directory {path:?}")]
    ListDir {
        /// The directory.
        path: PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
    /// The state file cannot be read.
    #[error("cannot read the state file {path:?}")]
    Read {
        /// The state file.
        path: PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
    /// The state file is not UTF-8 text.
    #[error("the state file {path:?} is not UTF-8 text")]
    NotUtf8 {
        /// The state file.
        path: PathBuf,
        /// Where the bytes stop being UTF-8.
        source: FromUtf8Error,
    },
    /// The state file is not a state this build reads: too large, another schema version, malformed or inconsistent.
    #[error("the state file {path:?} cannot be used")]
    Invalid {
        /// The state file.
        path: PathBuf,
        /// What is wrong with it; [`StateError::UnsupportedSchema`] for a state of another version.
        source: StateError,
    },
    /// The state cannot be written as JSON.
    #[error("the state cannot be rendered")]
    Render {
        /// What the serializer said.
        source: RenderError,
    },
    /// The temporary file of a save cannot be created, written or synced.
    #[error("cannot write the temporary state file in {path:?}")]
    WriteTemp {
        /// The home directory the file is created in.
        path: PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
    /// A legacy task record cannot be moved to its protected destination.
    #[error("cannot move task record {from:?} to {to:?}")]
    MoveRecord {
        /// The legacy record.
        from: PathBuf,
        /// Its protected destination or collision sidecar.
        to: PathBuf,
        /// The filesystem refusal.
        source: io::Error,
    },
    /// A legacy record or task directory is a link or has an unexpected file type.
    #[error("cannot migrate linked or nonregular task record {path:?}")]
    RecordType {
        /// The entry that cannot be trusted as a standalone record or directory.
        path: PathBuf,
    },
    /// The temporary file cannot be renamed over the state file; the old state is untouched.
    #[error("cannot replace the state file {path:?}")]
    Replace {
        /// The state file.
        path: PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
    /// The home directory cannot be synced after the rename.
    #[error("cannot sync the directory {path:?}")]
    SyncDir {
        /// The home directory.
        path: PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
    /// A gate record cannot be written as JSON.
    #[error("a gate record cannot be rendered")]
    RenderGateRecord {
        /// What the serializer said.
        source: serde_json::Error,
    },
    /// A file of a task's directory cannot be read: the gate record or the report of a review.
    #[error("cannot read the file {path:?} of a task")]
    ReadTaskFile {
        /// The file.
        path: PathBuf,
        /// What is wrong with it.
        source: TextFileError,
    },
    /// The record of the checks of a task cannot be written as JSON.
    #[error("a record of the checks cannot be rendered")]
    RenderChecksRecord {
        /// What the serializer said.
        source: serde_json::Error,
    },
    /// The stage check results of a task cannot be written as JSON.
    #[error("the stage check results cannot be rendered")]
    RenderStagesRecord {
        /// What the serializer said.
        source: serde_json::Error,
    },
    /// The stage check results of a task are not a list of stage check records.
    #[error("the stage check results {path:?} cannot be used")]
    ParseStagesRecord {
        /// The file.
        path: PathBuf,
        /// What the parser said.
        source: serde_json::Error,
    },
    /// The stage questions of a task cannot be written as JSON.
    #[error("the stage questions cannot be rendered")]
    RenderStageQuestions {
        /// What the serializer said.
        source: serde_json::Error,
    },
    /// The stage questions of a task are not a list of stage questions.
    #[error("the stage questions {path:?} cannot be used")]
    ParseStageQuestions {
        /// The file.
        path: PathBuf,
        /// What the parser said.
        source: serde_json::Error,
    },
    /// The stage questions of a task are longer than the most bytes read from a task file.
    #[error("the stage questions {path:?} are {bytes} bytes, above the limit of {limit}")]
    StageQuestionsTooLarge {
        /// The file the questions would have been written to.
        path: PathBuf,
        /// The rendered length in bytes.
        bytes: usize,
        /// The read limit in bytes.
        limit: usize,
    },
    /// The acceptance question of a task cannot be written as JSON.
    #[error("the acceptance question cannot be rendered")]
    RenderAcceptanceQuestion {
        /// What the serializer said.
        source: serde_json::Error,
    },
    /// The acceptance question of a task cannot be used.
    #[error("the acceptance question {path:?} cannot be used")]
    ParseAcceptanceQuestion {
        /// The file.
        path: PathBuf,
        /// What the parser said.
        source: serde_json::Error,
    },
    /// The acceptance question of a task is longer than the most bytes read from a task file.
    #[error("the acceptance question {path:?} is {bytes} bytes, above the limit of {limit}")]
    AcceptanceQuestionTooLarge {
        /// The file the question would have been written to.
        path: PathBuf,
        /// The rendered length in bytes.
        bytes: usize,
        /// The read limit in bytes.
        limit: usize,
    },
    /// The acceptance question of a task cannot be removed.
    #[error("cannot remove the acceptance question {path:?}")]
    RemoveAcceptanceQuestion {
        /// The file.
        path: PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
    /// The after-merge questions of a task cannot be written as JSON.
    #[error("the after-merge questions cannot be rendered")]
    RenderAfterMergeQuestions {
        /// What the serializer said.
        source: serde_json::Error,
    },
    /// The after-merge questions of a task cannot be used.
    #[error("the after-merge questions {path:?} cannot be used")]
    ParseAfterMergeQuestions {
        /// The file.
        path: PathBuf,
        /// What the parser said.
        source: serde_json::Error,
    },
    /// The after-merge questions of a task are longer than the most bytes read from a task file.
    #[error("the after-merge questions {path:?} are {bytes} bytes, above the limit of {limit}")]
    AfterMergeQuestionsTooLarge {
        /// The file the questions would have been written to.
        path: PathBuf,
        /// The rendered length in bytes.
        bytes: usize,
        /// The read limit in bytes.
        limit: usize,
    },
    /// The after-merge questions of a task cannot be removed.
    #[error("cannot remove the after-merge questions {path:?}")]
    RemoveAfterMergeQuestions {
        /// The file.
        path: PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
    /// The produced-list questions of a task cannot be written as JSON.
    #[error("the produced-list questions cannot be rendered")]
    RenderProducedLists {
        /// What the serializer said.
        source: serde_json::Error,
    },
    /// The produced-list questions of a task cannot be parsed.
    #[error("the produced-list questions {path:?} cannot be used")]
    ParseProducedLists {
        /// The file.
        path: PathBuf,
        /// What the parser said.
        source: serde_json::Error,
    },
    /// The produced-list questions of a task exceed the task file size limit.
    #[error("the produced-list questions {path:?} are {bytes} bytes, above the limit of {limit}")]
    ProducedListsTooLarge {
        /// The file.
        path: PathBuf,
        /// Rendered length in bytes.
        bytes: usize,
        /// Read limit in bytes.
        limit: usize,
    },
    /// The produced-list questions of a task cannot be removed.
    #[error("cannot remove the produced-list questions {path:?}")]
    RemoveProducedLists {
        /// The file.
        path: PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
    /// The stage check results of a task are longer than the most bytes read from a task file.
    #[error("the stage check results {path:?} are {bytes} bytes, above the limit of {limit}")]
    StageRecordsTooLarge {
        /// The file the results would have been written to.
        path: PathBuf,
        /// The rendered length in bytes.
        bytes: usize,
        /// The read limit in bytes.
        limit: usize,
    },
    /// The running observation checks of a task cannot be removed.
    #[error("cannot remove the running observation checks {path:?}")]
    RemoveObservations {
        /// The file.
        path: PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
    /// The record of the checks of a task is not one.
    #[error("the record of the checks {path:?} cannot be used")]
    ParseChecksRecord {
        /// The file.
        path: PathBuf,
        /// What the parser said.
        source: serde_json::Error,
    },
    /// The gate record of a task is not a gate record.
    #[error("the gate record {path:?} cannot be used")]
    ParseGateRecord {
        /// The file.
        path: PathBuf,
        /// What the parser said.
        source: serde_json::Error,
    },
    /// The thread that does the blocking file work failed.
    #[error("a file task of the state store failed")]
    Worker {
        /// How the task ended.
        source: JoinError,
    },
}

/// The owner of a home: it holds the lock, reads and saves the state.
///
/// There is one per daemon. Dropping it releases the lock.
#[derive(Debug)]
pub struct StateStore {
    /// The layout of the home.
    home: Home,
    /// The lock file, open: the lock lives as long as this file does.
    _lock: File,
    /// Serializes the read-modify-write of a task's `stages.json`: the gate lane writes a command check and the owner
    /// an agent check, and without it one overwrites the other's record.
    stages_lock: tokio::sync::Mutex<()>,
}

/// A state written to its temporary file and not yet renamed over the state file. Dropping it removes the file.
#[derive(Debug)]
pub(crate) struct StagedState {
    /// The temporary file, in the home so that the rename stays on one file system.
    file: NamedTempFile,
    /// The state file it replaces.
    target: PathBuf,
    /// The home directory, synced after the rename so that the rename itself survives a crash.
    dir: PathBuf,
}

/// The number of bytes to read of a state file: one more than the limit, so that a file over it is seen as such.
fn state_read_limit() -> u64 {
    // `usize` is never wider than `u64` on a platform Rust supports, so the fallback is not reachable.
    u64::try_from(MAX_STATE_BYTES).map_or(u64::MAX, |max| max.saturating_add(1))
}

/// The most bytes of a file of a task's directory that are read: the gate record and the reports of the reviews are
/// small, and a model or a person can write into the directory.
const MAX_TASK_FILE_BYTES: usize = 1 << 20;

/// The text of the file at `path` in a task's directory; `None` when there is no such file.
async fn read_task_file(path: &Path) -> Result<Option<String>, StoreError> {
    read_text_file(path, MAX_TASK_FILE_BYTES)
        .await
        .map(|found| found.map(|file| file.text))
        .map_err(|source| StoreError::ReadTaskFile {
            path: path.to_path_buf(),
            source,
        })
}

/// The record of the checks of `task` in `home`; `None` when there is none.
///
/// # Errors
/// [`StoreError::ReadTaskFile`] and [`StoreError::ParseChecksRecord`], as for [`StateStore::load_checks_record`].
pub async fn load_checks_record(home: &Home, task: &TaskId) -> Result<Option<ChecksRecord>, StoreError> {
    let path = home.checks_file(task);
    let Some(file) = read_task_file(&path).await? else {
        return Ok(None);
    };
    serde_json::from_str(&file)
        .map(Some)
        .map_err(|source| StoreError::ParseChecksRecord { path, source })
}

/// Runs `job` on a thread that may block and returns its result.
async fn blocking<T: Send + 'static>(
    job: impl FnOnce() -> Result<T, StoreError> + Send + 'static,
) -> Result<T, StoreError> {
    tokio::task::spawn_blocking(job)
        .await
        .map_err(|source| StoreError::Worker { source })?
}

/// Creates `path` and its parents.
fn create_dir(path: &Path) -> Result<(), StoreError> {
    std::fs::create_dir_all(path).map_err(|source| StoreError::CreateDir {
        path: path.to_path_buf(),
        source,
    })
}

/// Takes the lock of the home and removes what an interrupted save left. Returns the open lock file.
fn open_blocking(home: &Home) -> Result<File, StoreError> {
    create_dir(home.root())?;
    create_dir(&home.tasks_dir())?;
    let path = home.lock_file();
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|source| StoreError::OpenLock {
            path: path.clone(),
            source,
        })?;
    match rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => {}
        Err(errno) if errno == rustix::io::Errno::WOULDBLOCK => return Err(StoreError::HomeLocked { path }),
        Err(errno) => {
            return Err(StoreError::Lock {
                path,
                source: errno.into(),
            });
        }
    }
    remove_leftover_temps(home.root())?;
    Ok(lock)
}

/// Removes the temporary files of saves that never reached their rename. Only the holder of the lock calls it, so no
/// save of a live daemon is running.
fn remove_leftover_temps(dir: &Path) -> Result<(), StoreError> {
    let list_error = |source| StoreError::ListDir {
        path: dir.to_path_buf(),
        source,
    };
    for entry in std::fs::read_dir(dir).map_err(list_error)? {
        let entry = entry.map_err(list_error)?;
        // The names of our temporary files are ASCII: a name that is not UTF-8 is someone else's file.
        let ours = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(TEMP_PREFIX) && name.ends_with(TEMP_SUFFIX));
        if ours {
            std::fs::remove_file(entry.path()).map_err(|source| StoreError::RemoveTemp {
                path: entry.path(),
                source,
            })?;
        }
    }
    Ok(())
}

/// Writes `bytes` to a new temporary file in `dir` and syncs it.
fn write_temp(dir: &Path, bytes: &[u8]) -> Result<NamedTempFile, StoreError> {
    let write_error = |source| StoreError::WriteTemp {
        path: dir.to_path_buf(),
        source,
    };
    let mut file = tempfile::Builder::new()
        .prefix(TEMP_PREFIX)
        .suffix(TEMP_SUFFIX)
        .tempfile_in(dir)
        .map_err(write_error)?;
    file.write_all(bytes).map_err(write_error)?;
    file.flush().map_err(write_error)?;
    file.as_file().sync_all().map_err(write_error)?;
    Ok(file)
}

impl StateStore {
    /// Creates the home if it is missing, takes its lock and removes the temporary files an interrupted save left.
    ///
    /// # Errors
    /// [`StoreError::HomeLocked`] while another store holds the lock; [`StoreError::CreateDir`],
    /// [`StoreError::OpenLock`], [`StoreError::Lock`], [`StoreError::ListDir`] and [`StoreError::RemoveTemp`] when the
    /// file system refuses; [`StoreError::Worker`] when the blocking task fails.
    pub async fn open(home: Home) -> Result<Self, StoreError> {
        let layout = home.clone();
        let lock = blocking(move || open_blocking(&layout)).await?;
        Ok(Self {
            home,
            _lock: lock,
            stages_lock: tokio::sync::Mutex::new(()),
        })
    }

    /// Copies the description files that a run of `task` wrote in its task directory into the protected records
    /// directory. Review findings are not copied: the checkpoint reads them live from the task directory. Called when a
    /// run ends, is taken over, or at startup for baseline tasks. The daemon reads the descriptions only through these
    /// copies, and a description the run removed loses its copy.
    ///
    /// An input that cannot be read (not UTF-8, over 1 MiB, or not a file) is refused alone:
    /// its copy is removed, no error is returned, and the other inputs are still taken. Publication reports a
    /// description that has no copy.
    ///
    /// # Errors
    /// [`StoreError`] when a directory cannot be listed, or a copy cannot be removed or written.
    pub async fn intake_run_inputs(&self, task: &TaskId) -> Result<(), StoreError> {
        let directory = self.home.task_dir(task);
        let destination = self.home.records_dir(task);
        let listed = (directory.clone(), destination.clone());
        let (inputs, copies) = blocking(move || {
            Ok((
                records::run_input_names(&listed.0)?,
                records::run_input_names(&listed.1)?,
            ))
        })
        .await?;
        for name in copies.into_iter().filter(|name| !inputs.contains(name)) {
            let path = destination.join(name);
            blocking(move || records::remove_copy(path)).await?;
        }
        for name in inputs {
            let source = directory.join(&name);
            let target = destination.join(&name);
            let read = match read_run_input(&source, records::RUN_INPUT_BYTES).await {
                Ok(read) => read,
                // A refused input is that input's failure only: its copy goes, the run's end goes on, and publication
                // reports the description when it has no copy (`lead_description_of`). No event is logged here: the
                // refusal is reported by the publication that needs the input.
                Err(_refusal) => {
                    blocking(move || records::remove_copy(target)).await?;
                    continue;
                }
            };
            match read {
                Some(file) => {
                    // An input with the copy's text keeps the copy file: every look at an open PR would rewrite it otherwise.
                    // A copy that cannot be read is replaced, which is the fallback for a copy damaged by someone else.
                    let current = read_text_file(&target, records::RUN_INPUT_BYTES).await;
                    if matches!(&current, Ok(Some(copy)) if copy.text == file.text) {
                        continue;
                    }
                    let directory = destination.clone();
                    blocking(move || {
                        create_dir(&directory)?;
                        let temp = write_temp(&directory, file.text.as_bytes())?;
                        temp.persist(&target).map_err(|error| StoreError::Replace {
                            path: target,
                            source: error.error,
                        })?;
                        Ok(())
                    })
                    .await?;
                }
                // The run removed its input after the listing: its copy goes too.
                None => blocking(move || records::remove_copy(target)).await?,
            }
        }
        Ok(())
    }

    /// Moves legacy daemon-authored records once, before the daemon starts any run.
    ///
    /// # Errors
    /// Returns [`StoreError`] when records cannot be listed, moved or durably marked migrated.
    pub async fn migrate_records(&self) -> Result<(), StoreError> {
        let home = self.home.clone();
        let moved = blocking(move || records::migrate(&home)).await?;
        for (task, files) in moved {
            tracing::info!(
                event = agent_core::log::LogEvent::RecordsMoved.as_str(),
                task = %task,
                files = ?files,
                "legacy daemon records moved"
            );
        }
        self.intake_baseline_run_inputs().await
    }

    /// Takes the run inputs of every task once, at the first start after the upgrade: a task whose run ended before the
    /// copies existed has its description only in its task directory, and publication reads the copy.
    ///
    /// # Errors
    /// [`StoreError`] when the tasks cannot be listed, an input cannot be copied, or the marker cannot be written.
    async fn intake_baseline_run_inputs(&self) -> Result<(), StoreError> {
        let home = self.home.clone();
        if !blocking(move || records::run_inputs_pending(&home)).await? {
            return Ok(());
        }
        let home = self.home.clone();
        let tasks = blocking(move || records::task_directories(&home)).await?;
        for task in &tasks {
            self.intake_run_inputs(task).await?;
        }
        let home = self.home.clone();
        blocking(move || records::mark_run_inputs_taken(&home)).await
    }

    /// The layout of the home.
    #[must_use]
    pub fn home(&self) -> &Home {
        &self.home
    }

    /// Reads the state; a home that has none yet has the empty state.
    ///
    /// # Errors
    /// [`StoreError::Read`], [`StoreError::NotUtf8`] and [`StoreError::Invalid`] (which carries
    /// [`StateError::UnsupportedSchema`] for a state of another schema version).
    pub async fn load(&self) -> Result<State, StoreError> {
        let path = self.home.state_file();
        let read_error = |source| StoreError::Read {
            path: path.clone(),
            source,
        };
        let file = match tokio::fs::File::open(&path).await {
            Ok(file) => file,
            // No state file is the specified start of a new home.
            Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(State::new()),
            Err(source) => return Err(read_error(source)),
        };
        let mut bytes = Vec::new();
        file.take(state_read_limit())
            .read_to_end(&mut bytes)
            .await
            .map_err(read_error)?;
        let text = String::from_utf8(bytes).map_err(|source| StoreError::NotUtf8 {
            path: path.clone(),
            source,
        })?;
        State::from_json(&text).map_err(|source| StoreError::Invalid { path, source })
    }

    /// Saves `state` as a whole: the old state stays whole until the rename, and no temporary file stays behind.
    ///
    /// # Errors
    /// [`StoreError::Render`], [`StoreError::WriteTemp`], [`StoreError::Replace`], [`StoreError::SyncDir`] and
    /// [`StoreError::Worker`]; the old state is intact after any of them.
    pub async fn save(&self, state: &State) -> Result<(), StoreError> {
        self.stage(state).await?.commit().await
    }

    /// Writes `state` to a temporary file in the home, without touching the state file.
    ///
    /// # Errors
    /// [`StoreError::Render`], [`StoreError::WriteTemp`] and [`StoreError::Worker`].
    pub(crate) async fn stage(&self, state: &State) -> Result<StagedState, StoreError> {
        let text = state.to_json().map_err(|source| StoreError::Render { source })?;
        let dir = self.home.root().to_path_buf();
        let target = self.home.state_file();
        let write_dir = dir.clone();
        let file = blocking(move || write_temp(&write_dir, text.as_bytes())).await?;
        Ok(StagedState { file, target, dir })
    }

    /// Saves `record` as the last gate record of `task`, replacing the one before: written to a temporary file in the
    /// protected records directory ([`Home::records_dir`]) and renamed over [`Home::gate_record_file`], so that a
    /// reader sees a whole record or none.
    /// The preceding record is retained in the optional sidecar before replacing the latest record.
    ///
    /// # Errors
    /// [`StoreError::ReadTaskFile`], [`StoreError::ParseGateRecord`], [`StoreError::RenderGateRecord`],
    /// [`StoreError::CreateDir`], [`StoreError::WriteTemp`], [`StoreError::Replace`],
    /// [`StoreError::SyncDir`] and [`StoreError::Worker`].
    pub async fn save_gate_record(&self, task: &TaskId, record: &GateRecord) -> Result<(), StoreError> {
        if let Some(previous) = self.load_gate_record(task).await? {
            self.write_gate_record(self.home.records_dir(task), PREVIOUS_GATE_FILE, &previous)
                .await?;
        }
        self.write_gate_record(self.home.records_dir(task), GATE_RECORD_FILE, record)
            .await
    }

    /// Writes the run-side completion check's untrusted gate copy.
    ///
    /// # Errors
    /// Returns the same filesystem and encoding errors as [`Self::save_gate_record`].
    pub async fn save_gate_record_copy(&self, task: &TaskId, record: &GateRecord) -> Result<(), StoreError> {
        self.write_gate_record(self.home.task_dir(task), GATE_RECORD_FILE, record)
            .await
    }

    /// Atomically replaces one gate record while the store holds the home lock.
    async fn write_gate_record(&self, dir: PathBuf, name: &str, record: &GateRecord) -> Result<(), StoreError> {
        let text = serde_json::to_vec_pretty(record).map_err(|source| StoreError::RenderGateRecord { source })?;
        let target = dir.join(name);
        let write_dir = dir.clone();
        let file = blocking(move || {
            create_dir(&write_dir)?;
            write_temp(&write_dir, &text)
        })
        .await?;
        StagedState { file, target, dir }.commit().await
    }

    /// The gate record immediately before the latest one, absent in older homes.
    ///
    /// # Errors
    /// Returns read and parse errors with the record path.
    pub async fn previous_gate_record(&self, task: &TaskId) -> Result<Option<GateRecord>, StoreError> {
        read_gate_record(&self.home.records_dir(task).join(PREVIOUS_GATE_FILE)).await
    }

    /// The last gate record of `task`; `None` when the task has never been gated.
    ///
    /// # Errors
    /// [`StoreError::ReadTaskFile`] when the file cannot be read, is too large or is not UTF-8 text;
    /// [`StoreError::ParseGateRecord`] when it is not a gate record.
    pub async fn load_gate_record(&self, task: &TaskId) -> Result<Option<GateRecord>, StoreError> {
        read_gate_record(&self.home.gate_record_file(task)).await
    }

    /// Saves `record`, the record of the checks before a review of `task`, in the protected records directory
    /// ([`Home::records_dir`]), replacing the one before: written to a temporary file and renamed over
    /// [`Home::checks_file`], so that a reader sees a whole record or none.
    ///
    /// # Errors
    /// [`StoreError::RenderChecksRecord`], [`StoreError::CreateDir`], [`StoreError::WriteTemp`],
    /// [`StoreError::Replace`], [`StoreError::SyncDir`] and [`StoreError::Worker`].
    pub async fn save_checks_record(&self, task: &TaskId, record: &ChecksRecord) -> Result<(), StoreError> {
        let text = serde_json::to_vec_pretty(record).map_err(|source| StoreError::RenderChecksRecord { source })?;
        let dir = self.home.records_dir(task);
        let target = self.home.checks_file(task);
        let write_dir = dir.clone();
        let file = blocking(move || {
            create_dir(&write_dir)?;
            write_temp(&write_dir, &text)
        })
        .await?;
        StagedState { file, target, dir }.commit().await
    }

    /// The record of the checks of `task`; `None` when there is none.
    ///
    /// # Errors
    /// [`StoreError::ReadTaskFile`] when the file cannot be read, is too large or is not UTF-8 text;
    /// [`StoreError::ParseChecksRecord`] when it is not a record of the checks.
    pub async fn load_checks_record(&self, task: &TaskId) -> Result<Option<ChecksRecord>, StoreError> {
        load_checks_record(&self.home, task).await
    }

    /// Saves `records` as the stage check results of `task`, in the protected records directory
    /// ([`Home::records_dir`]), replacing the list before: written to a temporary file and renamed over
    /// [`Home::stages_file`], so that a reader sees a whole list or none. A list longer than the read limit is
    /// refused before the previous list is touched.
    ///
    /// # Errors
    /// [`StoreError::RenderStagesRecord`], [`StoreError::StageRecordsTooLarge`], [`StoreError::CreateDir`],
    /// [`StoreError::WriteTemp`], [`StoreError::Replace`], [`StoreError::SyncDir`] and [`StoreError::Worker`].
    pub async fn save_stage_records(&self, task: &TaskId, records: &[StageCheckRecord]) -> Result<(), StoreError> {
        let text = serde_json::to_vec_pretty(records).map_err(|source| StoreError::RenderStagesRecord { source })?;
        let dir = self.home.records_dir(task);
        let target = self.home.stages_file(task);
        if text.len() > MAX_TASK_FILE_BYTES {
            return Err(StoreError::StageRecordsTooLarge {
                path: target,
                bytes: text.len(),
                limit: MAX_TASK_FILE_BYTES,
            });
        }
        let write_dir = dir.clone();
        let file = blocking(move || {
            create_dir(&write_dir)?;
            write_temp(&write_dir, &text)
        })
        .await?;
        StagedState { file, target, dir }.commit().await
    }

    /// Adds `record` to the stage check results of `task`, replacing a record of the same stage, check and commit,
    /// and saves the list. The read-modify-write is serialized with the other upserts of this store, so a command
    /// check of the gate lane and an agent check of the owner cannot lose each other's record.
    ///
    /// # Errors
    /// [`StoreError::ReadTaskFile`] and [`StoreError::ParseStagesRecord`] as [`StateStore::load_stage_records`];
    /// [`StoreError::RenderStagesRecord`], [`StoreError::StageRecordsTooLarge`], [`StoreError::CreateDir`],
    /// [`StoreError::WriteTemp`], [`StoreError::Replace`], [`StoreError::SyncDir`] and [`StoreError::Worker`] as
    /// [`StateStore::save_stage_records`].
    pub async fn upsert_stage_record(&self, task: &TaskId, record: &StageCheckRecord) -> Result<(), StoreError> {
        let _guard = self.stages_lock.lock().await;
        let mut records = self.load_stage_records(task).await?;
        records.retain(|existing| {
            !(existing.stage == record.stage && existing.check == record.check && existing.commit == record.commit)
        });
        records.push(record.clone());
        self.save_stage_records(task, &records).await
    }

    /// The stage check results of `task`; an empty list when there are none.
    ///
    /// # Errors
    /// [`StoreError::ReadTaskFile`] when the file cannot be read, is too large or is not UTF-8 text;
    /// [`StoreError::ParseStagesRecord`] when it is not a list of stage check records.
    pub async fn load_stage_records(&self, task: &TaskId) -> Result<Vec<StageCheckRecord>, StoreError> {
        let path = self.home.stages_file(task);
        let Some(file) = read_task_file(&path).await? else {
            return Ok(Vec::new());
        };
        serde_json::from_str(&file).map_err(|source| StoreError::ParseStagesRecord { path, source })
    }

    /// Saves the running observation checks of `task`, replacing the list before; an empty list removes the file.
    /// # Errors
    /// [`StoreError::RenderStagesRecord`], [`StoreError::StageRecordsTooLarge`] or a write error of the records directory.
    pub async fn save_observations(&self, task: &TaskId, observations: &[StageObservation]) -> Result<(), StoreError> {
        let target = self.home.observations_file(task);
        if observations.is_empty() {
            return match tokio::fs::remove_file(&target).await {
                Ok(()) => Ok(()),
                Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(source) => Err(StoreError::RemoveObservations { path: target, source }),
            };
        }
        let text =
            serde_json::to_vec_pretty(observations).map_err(|source| StoreError::RenderStagesRecord { source })?;
        if text.len() > MAX_TASK_FILE_BYTES {
            return Err(StoreError::StageRecordsTooLarge {
                path: target,
                bytes: text.len(),
                limit: MAX_TASK_FILE_BYTES,
            });
        }
        let dir = self.home.records_dir(task);
        let write_dir = dir.clone();
        let file = blocking(move || {
            create_dir(&write_dir)?;
            write_temp(&write_dir, &text)
        })
        .await?;
        StagedState { file, target, dir }.commit().await
    }

    /// The running observation checks of `task`; an empty list when there are none.
    /// # Errors
    /// [`StoreError::ReadTaskFile`] or [`StoreError::ParseStagesRecord`] when the file cannot be read or parsed.
    pub async fn load_observations(&self, task: &TaskId) -> Result<Vec<StageObservation>, StoreError> {
        let path = self.home.observations_file(task);
        let Some(file) = read_task_file(&path).await? else {
            return Ok(Vec::new());
        };
        serde_json::from_str(&file).map_err(|source| StoreError::ParseStagesRecord { path, source })
    }

    /// Saves the stage questions of `task`, replacing the file of the task before: written to a temporary file and
    /// renamed, so that a reader sees the whole list or the one before.
    ///
    /// # Errors
    /// [`StoreError::RenderStageQuestions`], [`StoreError::StageQuestionsTooLarge`], [`StoreError::CreateDir`],
    /// [`StoreError::WriteTemp`], [`StoreError::Replace`], [`StoreError::SyncDir`] and [`StoreError::Worker`].
    pub async fn save_stage_questions(&self, task: &TaskId, questions: &[StageQuestion]) -> Result<(), StoreError> {
        let text =
            serde_json::to_vec_pretty(questions).map_err(|source| StoreError::RenderStageQuestions { source })?;
        let dir = self.home.records_dir(task);
        let target = self.home.stage_questions_file(task);
        if text.len() > MAX_TASK_FILE_BYTES {
            return Err(StoreError::StageQuestionsTooLarge {
                path: target,
                bytes: text.len(),
                limit: MAX_TASK_FILE_BYTES,
            });
        }
        let write_dir = dir.clone();
        let file = blocking(move || {
            create_dir(&write_dir)?;
            write_temp(&write_dir, &text)
        })
        .await?;
        StagedState { file, target, dir }.commit().await
    }

    /// The stage questions of `task`; an empty list when there are none.
    ///
    /// # Errors
    /// [`StoreError::ReadTaskFile`] when the file cannot be read, is too large or is not UTF-8 text;
    /// [`StoreError::ParseStageQuestions`] when it is not a list of stage questions.
    pub async fn load_stage_questions(&self, task: &TaskId) -> Result<Vec<StageQuestion>, StoreError> {
        let path = self.home.stage_questions_file(task);
        let Some(file) = read_task_file(&path).await? else {
            return Ok(Vec::new());
        };
        serde_json::from_str(&file).map_err(|source| StoreError::ParseStageQuestions { path, source })
    }

    /// Saves the acceptance question of `task`, replacing the one before: written to a temporary file and renamed, so
    /// that a reader sees the whole question or the one before.
    ///
    /// # Errors
    /// [`StoreError::RenderAcceptanceQuestion`], [`StoreError::AcceptanceQuestionTooLarge`],
    /// [`StoreError::CreateDir`], [`StoreError::WriteTemp`], [`StoreError::Replace`], [`StoreError::SyncDir`] and
    /// [`StoreError::Worker`].
    pub async fn save_acceptance_question(
        &self,
        task: &TaskId,
        question: &AcceptanceQuestion,
    ) -> Result<(), StoreError> {
        let text =
            serde_json::to_vec_pretty(question).map_err(|source| StoreError::RenderAcceptanceQuestion { source })?;
        let dir = self.home.records_dir(task);
        let target = self.home.acceptance_question_file(task);
        if text.len() > MAX_TASK_FILE_BYTES {
            return Err(StoreError::AcceptanceQuestionTooLarge {
                path: target,
                bytes: text.len(),
                limit: MAX_TASK_FILE_BYTES,
            });
        }
        let write_dir = dir.clone();
        let file = blocking(move || {
            create_dir(&write_dir)?;
            write_temp(&write_dir, &text)
        })
        .await?;
        StagedState { file, target, dir }.commit().await
    }

    /// Removes the acceptance question of `task`, if there is one.
    ///
    /// # Errors
    /// [`StoreError::RemoveAcceptanceQuestion`] when the file exists and cannot be removed.
    pub async fn remove_acceptance_question(&self, task: &TaskId) -> Result<(), StoreError> {
        let path = self.home.acceptance_question_file(task);
        match tokio::fs::remove_file(&path).await {
            Ok(()) => Ok(()),
            Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(source) => Err(StoreError::RemoveAcceptanceQuestion { path, source }),
        }
    }

    /// The acceptance question of `task`, if one was asked.
    ///
    /// # Errors
    /// [`StoreError::ReadTaskFile`] when the file cannot be read, is too large or is not UTF-8 text;
    /// [`StoreError::ParseAcceptanceQuestion`] when it is not an acceptance question.
    pub async fn load_acceptance_question(&self, task: &TaskId) -> Result<Option<AcceptanceQuestion>, StoreError> {
        let path = self.home.acceptance_question_file(task);
        let Some(file) = read_task_file(&path).await? else {
            return Ok(None);
        };
        serde_json::from_str(&file)
            .map(Some)
            .map_err(|source| StoreError::ParseAcceptanceQuestion { path, source })
    }

    /// Saves the after-merge questions of `task` as one list, replacing the one before; an empty list removes the file.
    ///
    /// # Errors
    /// [`StoreError::RenderAfterMergeQuestions`], [`StoreError::AfterMergeQuestionsTooLarge`],
    /// [`StoreError::RemoveAfterMergeQuestions`], [`StoreError::CreateDir`], [`StoreError::WriteTemp`],
    /// [`StoreError::Replace`], [`StoreError::SyncDir`] and [`StoreError::Worker`].
    pub async fn save_after_merge_questions(
        &self,
        task: &TaskId,
        questions: &[AfterMergeQuestion],
    ) -> Result<(), StoreError> {
        if questions.is_empty() {
            return self.remove_after_merge_questions(task).await;
        }
        let text =
            serde_json::to_vec_pretty(questions).map_err(|source| StoreError::RenderAfterMergeQuestions { source })?;
        let dir = self.home.records_dir(task);
        let target = self.home.after_merge_question_file(task);
        if text.len() > MAX_TASK_FILE_BYTES {
            return Err(StoreError::AfterMergeQuestionsTooLarge {
                path: target,
                bytes: text.len(),
                limit: MAX_TASK_FILE_BYTES,
            });
        }
        let write_dir = dir.clone();
        let file = blocking(move || {
            create_dir(&write_dir)?;
            write_temp(&write_dir, &text)
        })
        .await?;
        StagedState { file, target, dir }.commit().await
    }

    /// Removes the after-merge questions of `task`, if there are any.
    ///
    /// # Errors
    /// [`StoreError::RemoveAfterMergeQuestions`] when the file exists and cannot be removed.
    pub async fn remove_after_merge_questions(&self, task: &TaskId) -> Result<(), StoreError> {
        let path = self.home.after_merge_question_file(task);
        match tokio::fs::remove_file(&path).await {
            Ok(()) => Ok(()),
            Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(source) => Err(StoreError::RemoveAfterMergeQuestions { path, source }),
        }
    }

    /// The after-merge questions of `task`, in the order they were recorded; empty when there are none.
    ///
    /// # Errors
    /// [`StoreError::ReadTaskFile`] when the file cannot be read, is too large or is not UTF-8 text;
    /// [`StoreError::ParseAfterMergeQuestions`] when it is not a list of after-merge questions.
    pub async fn load_after_merge_questions(&self, task: &TaskId) -> Result<Vec<AfterMergeQuestion>, StoreError> {
        let path = self.home.after_merge_question_file(task);
        let Some(file) = read_task_file(&path).await? else {
            return Ok(Vec::new());
        };
        serde_json::from_str(&file).map_err(|source| StoreError::ParseAfterMergeQuestions { path, source })
    }

    /// Saves `questions` to `produced-lists.json` of `task`; an empty slice removes the file.
    ///
    /// # Errors
    /// [`StoreError::RenderProducedLists`], [`StoreError::ProducedListsTooLarge`],
    /// [`StoreError::RemoveProducedLists`], [`StoreError::CreateDir`], [`StoreError::WriteTemp`],
    /// [`StoreError::Replace`], [`StoreError::SyncDir`] and [`StoreError::Worker`].
    pub async fn save_produced_list_questions(
        &self,
        task: &TaskId,
        questions: &[ProducedListQuestion],
    ) -> Result<(), StoreError> {
        if questions.is_empty() {
            return self.remove_produced_list_questions(task).await;
        }
        let text = serde_json::to_vec_pretty(questions).map_err(|source| StoreError::RenderProducedLists { source })?;
        let dir = self.home.records_dir(task);
        let target = self.home.produced_list_file(task);
        if text.len() > MAX_TASK_FILE_BYTES {
            return Err(StoreError::ProducedListsTooLarge {
                path: target,
                bytes: text.len(),
                limit: MAX_TASK_FILE_BYTES,
            });
        }
        let write_dir = dir.clone();
        let file = blocking(move || {
            create_dir(&write_dir)?;
            write_temp(&write_dir, &text)
        })
        .await?;
        StagedState { file, target, dir }.commit().await
    }

    /// Removes `produced-lists.json` of `task`, if present.
    ///
    /// # Errors
    /// [`StoreError::RemoveProducedLists`] when the file exists and cannot be removed.
    pub async fn remove_produced_list_questions(&self, task: &TaskId) -> Result<(), StoreError> {
        let path = self.home.produced_list_file(task);
        match tokio::fs::remove_file(&path).await {
            Ok(()) => Ok(()),
            Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(source) => Err(StoreError::RemoveProducedLists { path, source }),
        }
    }

    /// Loads the produced-list questions of `task`; empty when absent.
    ///
    /// # Errors
    /// [`StoreError::ReadTaskFile`] or [`StoreError::ParseProducedLists`].
    pub async fn load_produced_list_questions(&self, task: &TaskId) -> Result<Vec<ProducedListQuestion>, StoreError> {
        let path = self.home.produced_list_file(task);
        let Some(file) = read_task_file(&path).await? else {
            return Ok(Vec::new());
        };
        serde_json::from_str(&file).map_err(|source| StoreError::ParseProducedLists { path, source })
    }

    /// Saves `report`, the report of a review of pull request `pr` after `pass` fix passes, in the protected records
    /// directory of `task` ([`Home::records_dir`]), replacing the one before: written to a temporary file and renamed, so that a reader sees a whole report
    /// or none.
    ///
    /// # Errors
    /// [`StoreError::CreateDir`], [`StoreError::WriteTemp`], [`StoreError::Replace`], [`StoreError::SyncDir`] and
    /// [`StoreError::Worker`].
    pub async fn save_review_report(
        &self,
        task: &TaskId,
        pr: PrNumber,
        pass: u32,
        report: &str,
    ) -> Result<(), StoreError> {
        let dir = self.home.records_dir(task);
        let target = self.home.review_report_file(task, pr, pass);
        let write_dir = dir.clone();
        let bytes = report.as_bytes().to_vec();
        let file = blocking(move || {
            create_dir(&write_dir)?;
            write_temp(&write_dir, &bytes)
        })
        .await?;
        StagedState { file, target, dir }.commit().await
    }

    /// The report saved for the review of pull request `pr` after `pass` fix passes; `None` when there is none.
    ///
    /// # Errors
    /// [`StoreError::ReadTaskFile`] when the file cannot be read, is too large or is not UTF-8 text.
    pub async fn load_review_report(
        &self,
        task: &TaskId,
        pr: PrNumber,
        pass: u32,
    ) -> Result<Option<String>, StoreError> {
        read_task_file(&self.home.review_report_file(task, pr, pass)).await
    }
}

impl StagedState {
    /// Renames the temporary file over the state file and syncs the directory.
    ///
    /// # Errors
    /// [`StoreError::Replace`], [`StoreError::SyncDir`] and [`StoreError::Worker`]; the temporary file is removed when
    /// the rename fails.
    pub(crate) async fn commit(self) -> Result<(), StoreError> {
        let Self { file, target, dir } = self;
        blocking(move || {
            // On failure the error owns the temporary file and removes it when it is dropped.
            file.persist(&target).map_err(|failed| StoreError::Replace {
                path: target.clone(),
                source: failed.error,
            })?;
            File::open(&dir)
                .and_then(|handle| handle.sync_all())
                .map_err(|source| StoreError::SyncDir { path: dir, source })
        })
        .await
    }
}

/// Reads a bounded gate record; missing records are normal for older homes and ungated tasks.
///
/// # Errors
/// Returns [`StoreError::ReadTaskFile`] or [`StoreError::ParseGateRecord`] with the file path.
pub async fn read_gate_record(path: &Path) -> Result<Option<GateRecord>, StoreError> {
    let Some(file) = read_task_file(path).await? else {
        return Ok(None);
    };
    serde_json::from_str(&file)
        .map(Some)
        .map_err(|source| StoreError::ParseGateRecord {
            path: path.to_owned(),
            source,
        })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::str::FromStr;

    use agent_core::state::UnsupportedSchema;

    use super::*;

    /// A state of schema version 1 with two teams: the fixture of the core, which must keep loading.
    const FIXTURE: &str = include_str!("../../agent-core/tests/fixtures/state-v1.json");

    /// What the state of `FIXTURE` is saved as, migrated to schema version 15.
    fn saved() -> String {
        include_str!("../../agent-core/tests/fixtures/state-v1-activities.json")
            .replace("\"schema_version\": 11", "\"schema_version\": 15")
    }

    /// The longest state file the core reads.
    const STATE_LIMIT: u64 = 64 << 20;

    fn home_in(dir: &tempfile::TempDir) -> Home {
        let root = AbsolutePath::from_str(dir.path().to_str().unwrap()).unwrap();
        Home::new(&root)
    }

    #[test]
    fn a_home_gives_back_the_absolute_path_it_was_made_from() {
        let root = AbsolutePath::from_str("/srv/agents-ü").unwrap();

        let home = Home::new(&root);

        assert_eq!(home.absolute_root(), &root);
        assert_eq!(home.root(), Path::new("/srv/agents-ü"));
    }

    /// Opens the home again after a store was dropped. Other tests of this binary start processes: a child holds the
    /// open file description of the released lock from its fork to its exec, so a `HomeLocked` that lasts a few
    /// milliseconds is not the lock still being held by the dropped store.
    async fn reopen(home: &Home) -> Result<StateStore, StoreError> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            match StateStore::open(home.clone()).await {
                Err(StoreError::HomeLocked { .. }) if std::time::Instant::now() < deadline => {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                other => return other,
            }
        }
    }

    fn task() -> TaskId {
        "task-20261111-193001-k3x9".parse().unwrap()
    }

    fn fixture_state() -> State {
        State::from_json(FIXTURE).unwrap()
    }

    /// The names in the home directory, without the tasks directory.
    fn names_in(dir: &Path) -> BTreeSet<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    // Rule: every path of the layout is derived from the root and the validated IDs.
    #[test]
    fn the_layout_puts_every_file_under_the_root() {
        let root = AbsolutePath::from_str("/srv/agents").unwrap();
        let home = Home::new(&root);
        let run: RunId = "run-20261112-100000-ab12".parse().unwrap();

        assert_eq!(home.root(), Path::new("/srv/agents"));
        assert_eq!(home.state_file(), Path::new("/srv/agents/state.json"));
        assert_eq!(home.lock_file(), Path::new("/srv/agents/daemon.lock"));
        assert_eq!(home.tasks_dir(), Path::new("/srv/agents/tasks"));
        assert_eq!(
            home.task_dir(&task()),
            Path::new("/srv/agents/tasks/task-20261111-193001-k3x9")
        );
        assert_eq!(
            home.activity_log(&task()),
            Path::new("/srv/agents/tasks/task-20261111-193001-k3x9/activity.jsonl")
        );
        assert_eq!(
            home.run_dir(&task(), &run),
            Path::new("/srv/agents/tasks/task-20261111-193001-k3x9/runs/run-20261112-100000-ab12")
        );
        assert_eq!(home.notifications_dir(), Path::new("/srv/agents/notifications"));
    }

    // Rule: opening creates the home, also when its parents are missing.
    #[tokio::test]
    async fn open_creates_a_missing_home() {
        let dir = tempfile::tempdir().unwrap();
        let root = AbsolutePath::from_str(dir.path().join("a/b/home").to_str().unwrap()).unwrap();
        let home = Home::new(&root);

        let store = StateStore::open(home.clone()).await.unwrap();

        assert!(home.root().is_dir());
        assert!(home.lock_file().is_file());
        assert_eq!(store.home(), &home);
    }

    // Rule: one daemon per home — a second lock of the same home fails while the first is held.
    #[tokio::test]
    async fn a_second_open_of_the_same_home_is_refused_while_the_first_is_held() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let first = StateStore::open(home.clone()).await.unwrap();

        let second = StateStore::open(home.clone()).await;

        assert!(
            matches!(&second, Err(StoreError::HomeLocked { path }) if *path == home.lock_file()),
            "{second:?}"
        );
        drop(first);
    }

    // Rule: the lock is released with the store, so a restarted daemon can take the home.
    #[tokio::test]
    async fn the_home_can_be_opened_again_after_the_store_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        drop(StateStore::open(home.clone()).await.unwrap());

        let again = reopen(&home).await;

        assert!(again.is_ok(), "{again:?}");
    }

    // Rule: a home without a state file has the empty state.
    #[tokio::test]
    async fn load_gives_the_empty_state_before_the_first_save() {
        let dir = tempfile::tempdir().unwrap();
        let store = StateStore::open(home_in(&dir)).await.unwrap();

        let state = store.load().await.unwrap();

        assert_eq!(state.to_json().unwrap(), State::new().to_json().unwrap());
    }

    // Rule: what is saved is what is loaded, and the file is the core's text of the state.
    #[tokio::test]
    async fn a_saved_state_loads_back_and_is_written_as_the_core_renders_it() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let store = StateStore::open(home.clone()).await.unwrap();

        store.save(&fixture_state()).await.unwrap();

        assert_eq!(std::fs::read_to_string(home.state_file()).unwrap(), saved());
        assert_eq!(store.load().await.unwrap().to_json().unwrap(), saved());
    }

    // Rule: a save leaves no temporary file and replaces the old state whole.
    #[tokio::test]
    async fn a_second_save_replaces_the_first_and_leaves_no_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let store = StateStore::open(home.clone()).await.unwrap();
        store.save(&fixture_state()).await.unwrap();

        store.save(&State::new()).await.unwrap();

        assert_eq!(
            std::fs::read_to_string(home.state_file()).unwrap(),
            State::new().to_json().unwrap()
        );
        let expected: BTreeSet<String> = ["state.json", "daemon.lock", "tasks"].map(String::from).into();
        assert_eq!(names_in(home.root()), expected);
    }

    // Rule: a save interrupted before its rename leaves the old state whole and no temporary file in the home.
    #[tokio::test]
    async fn a_save_interrupted_before_the_rename_leaves_the_old_state_and_no_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let store = StateStore::open(home.clone()).await.unwrap();
        store.save(&fixture_state()).await.unwrap();

        let staged = store.stage(&State::new()).await.unwrap();
        let temporary = staged.file.path().to_path_buf();
        assert!(temporary.is_file(), "the new state is written before the rename");
        drop(staged);

        assert!(!temporary.exists());
        assert_eq!(std::fs::read_to_string(home.state_file()).unwrap(), saved());
        let expected: BTreeSet<String> = ["state.json", "daemon.lock", "tasks"].map(String::from).into();
        assert_eq!(names_in(home.root()), expected);
    }

    // Rule: a process killed between writing and renaming leaves a temporary file; the next daemon removes it.
    #[tokio::test]
    async fn open_removes_the_temporary_file_of_a_crashed_save_and_keeps_other_files() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        std::fs::write(home.state_file(), FIXTURE).unwrap();
        std::fs::write(home.root().join(".state-Ab12Cd.tmp"), "{\"half").unwrap();
        std::fs::write(home.root().join("notes.tmp"), "mine").unwrap();

        let _store = StateStore::open(home.clone()).await.unwrap();

        let expected: BTreeSet<String> = ["state.json", "daemon.lock", "tasks", "notes.tmp"]
            .map(String::from)
            .into();
        assert_eq!(names_in(home.root()), expected);
    }

    // Rule: a failed rename is reported with the state file's path and leaves nothing behind.
    #[tokio::test]
    async fn a_failed_rename_is_a_replace_error_and_leaves_no_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let store = StateStore::open(home.clone()).await.unwrap();
        std::fs::create_dir(home.state_file()).unwrap();

        let result = store.save(&State::new()).await;

        assert!(
            matches!(&result, Err(StoreError::Replace { path, .. }) if *path == home.state_file()),
            "{result:?}"
        );
        let expected: BTreeSet<String> = ["state.json", "daemon.lock", "tasks"].map(String::from).into();
        assert_eq!(names_in(home.root()), expected);
    }

    // Rule: a state of another schema version is refused as such, never as malformed.
    #[tokio::test]
    async fn load_refuses_a_schema_version_it_does_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let store = StateStore::open(home.clone()).await.unwrap();
        std::fs::write(home.state_file(), "{\"schema_version\": 16, \"teams\": 7}").unwrap();

        let result = store.load().await;

        assert!(
            matches!(
                &result,
                Err(StoreError::Invalid { path, source: StateError::UnsupportedSchema(UnsupportedSchema { found: 16 }) })
                    if *path == home.state_file()
            ),
            "{result:?}"
        );
    }

    // Rule: a file that is not a state is an error with its path, not an empty state.
    #[tokio::test]
    async fn load_refuses_a_malformed_state() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let store = StateStore::open(home.clone()).await.unwrap();
        std::fs::write(home.state_file(), "{\"schema_version\": 1").unwrap();

        let result = store.load().await;

        assert!(
            matches!(
                &result,
                Err(StoreError::Invalid {
                    source: StateError::Malformed { .. },
                    ..
                })
            ),
            "{result:?}"
        );
    }

    // Rule: a file that is not UTF-8 is its own error.
    #[tokio::test]
    async fn load_refuses_a_state_that_is_not_utf8() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let store = StateStore::open(home.clone()).await.unwrap();
        std::fs::write(home.state_file(), [b'{', 0xff, 0xfe]).unwrap();

        let result = store.load().await;

        assert!(matches!(&result, Err(StoreError::NotUtf8 { .. })), "{result:?}");
    }

    // Rule: a state over the limit is refused without reading it all.
    #[tokio::test]
    async fn load_refuses_a_state_over_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let store = StateStore::open(home.clone()).await.unwrap();
        let file = File::create(home.state_file()).unwrap();
        file.set_len(STATE_LIMIT + 1024).unwrap();

        let result = store.load().await;

        assert!(
            matches!(
                &result,
                Err(StoreError::Invalid {
                    source: StateError::TooLarge { .. },
                    ..
                })
            ),
            "{result:?}"
        );
    }

    // Rule: a state file that cannot be read is a read error with its path.
    #[tokio::test]
    async fn load_reports_a_state_file_that_cannot_be_read() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let store = StateStore::open(home.clone()).await.unwrap();
        std::fs::create_dir(home.state_file()).unwrap();

        let result = store.load().await;

        assert!(
            matches!(&result, Err(StoreError::Read { path, .. }) if *path == home.state_file()),
            "{result:?}"
        );
    }

    // Rule: a home that cannot be created is reported with the directory.
    #[tokio::test]
    async fn open_reports_a_home_that_cannot_be_created() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("file");
        std::fs::write(&blocker, "x").unwrap();
        let root = AbsolutePath::from_str(blocker.join("home").to_str().unwrap()).unwrap();

        let result = StateStore::open(Home::new(&root)).await;

        assert!(
            matches!(&result, Err(StoreError::CreateDir { path, .. }) if *path == blocker.join("home")),
            "{result:?}"
        );
    }

    // Rule: a lock file that cannot be opened is an error with its path.
    #[tokio::test]
    async fn open_reports_a_lock_file_that_cannot_be_opened() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        std::fs::create_dir_all(home.lock_file()).unwrap();

        let result = StateStore::open(home.clone()).await;

        assert!(
            matches!(&result, Err(StoreError::OpenLock { path, .. }) if *path == home.lock_file()),
            "{result:?}"
        );
    }

    // Rule: a leftover temporary file that cannot be removed stops the daemon with its path: it would be kept
    // for ever otherwise.
    #[tokio::test]
    async fn open_reports_a_leftover_it_cannot_remove() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let leftover = home.root().join(".state-stuck.tmp");
        std::fs::create_dir_all(leftover.join("inside")).unwrap();

        let result = StateStore::open(home).await;

        assert!(
            matches!(&result, Err(StoreError::RemoveTemp { path, .. }) if *path == leftover),
            "{result:?}"
        );
    }

    // Rule: a save into a home that has vanished fails at the temporary file, and says where.
    #[tokio::test]
    async fn save_reports_a_home_that_vanished() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let store = StateStore::open(home.clone()).await.unwrap();
        std::fs::remove_dir_all(home.root()).unwrap();

        let result = store.save(&State::new()).await;

        assert!(
            matches!(&result, Err(StoreError::WriteTemp { path, .. }) if path == home.root()),
            "{result:?}"
        );
    }
    #[tokio::test]
    async fn gate_records_retain_the_preceding_run_and_read_legacy_records() {
        use agent_core::state::{GateOutcome, GateResult, GateTree};
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let store = StateStore::open(home.clone()).await.unwrap();
        let first = GateRecord {
            tree: GateTree::Clean,
            result: GateResult {
                head: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".parse().unwrap(),
                finished_at: "2026-11-19T09:30:00Z".parse().unwrap(),
                outcome: GateOutcome::TimedOut,
                log: "/tmp/task/gate-1.log".parse().unwrap(),
                check: None,
            },
        };
        tokio::fs::create_dir_all(home.records_dir(&task())).await.unwrap();
        tokio::fs::write(home.gate_record_file(&task()), serde_json::to_vec(&first).unwrap())
            .await
            .unwrap();
        assert_eq!(store.load_gate_record(&task()).await.unwrap(), Some(first.clone()));
        assert_eq!(store.previous_gate_record(&task()).await.unwrap(), None);
        let mut second = first.clone();
        second.result.outcome = GateOutcome::Passed;
        second.result.log = "/tmp/task/gate-2.log".parse().unwrap();
        store.save_gate_record(&task(), &second).await.unwrap();
        assert_eq!(store.previous_gate_record(&task()).await.unwrap(), Some(first));
        assert_eq!(store.load_gate_record(&task()).await.unwrap(), Some(second.clone()));
        store.save_gate_record(&task(), &second).await.unwrap();
        assert_eq!(store.previous_gate_record(&task()).await.unwrap(), Some(second));
    }

    fn stage_record(
        stage: agent_core::config::StageName,
        check: &str,
        commit: &str,
        outcome: agent_core::state::StageCheckOutcome,
        exit_code: Option<i32>,
        log: &str,
        finished_at: &str,
    ) -> StageCheckRecord {
        let result = match (outcome, exit_code) {
            (agent_core::state::StageCheckOutcome::Passed, Some(0)) => agent_core::state::StageCheckResult::Passed,
            (agent_core::state::StageCheckOutcome::Failed, Some(code)) => agent_core::state::StageCheckResult::Failed {
                exit_code: std::num::NonZeroI32::new(code).unwrap(),
            },
            (agent_core::state::StageCheckOutcome::TimedOut, None) => agent_core::state::StageCheckResult::TimedOut,
            (outcome, exit_code) => panic!("invalid stage result in test helper: {outcome:?} {exit_code:?}"),
        };
        StageCheckRecord::new(
            stage,
            check.parse().unwrap(),
            commit.parse().unwrap(),
            result,
            log.parse().unwrap(),
            finished_at.parse().unwrap(),
        )
    }

    #[tokio::test]
    async fn stage_records_roundtrip_keeps_one_entry_per_stage_check_commit() {
        use agent_core::config::StageName;
        use agent_core::state::StageCheckOutcome;

        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let store = StateStore::open(home.clone()).await.unwrap();
        let task = task();
        let records = vec![
            stage_record(
                StageName::BeforePrPublished,
                "spell",
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                StageCheckOutcome::Passed,
                Some(0),
                "/srv/agents/tasks/task-20261111-193001-k3x9/stage-1.log",
                "2026-11-19T09:30:00Z",
            ),
            stage_record(
                StageName::BeforePrPublished,
                "links",
                "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                StageCheckOutcome::Failed,
                Some(3),
                "/srv/agents/tasks/task-20261111-193001-k3x9/stage-2.log",
                "2026-11-19T09:31:00Z",
            ),
            stage_record(
                StageName::AfterPrMerged,
                "publish-check",
                "cccccccccccccccccccccccccccccccccccccccc",
                StageCheckOutcome::TimedOut,
                None,
                "/srv/agents/tasks/task-20261111-193001-k3x9/stage-3.log",
                "2026-11-19T09:32:00Z",
            ),
        ];

        store.save_stage_records(&task, &records).await.unwrap();

        assert_eq!(store.load_stage_records(&task).await.unwrap(), records);
        let text = std::fs::read_to_string(home.stages_file(&task)).unwrap();
        let stored: Vec<StageCheckRecord> = serde_json::from_str(&text).unwrap();
        assert_eq!(stored, records);
        assert_eq!(stored.len(), 3);
    }

    #[tokio::test]
    async fn upsert_stage_record_replaces_a_record_of_the_same_stage_check_commit_and_keeps_the_others() {
        use agent_core::config::StageName;
        use agent_core::state::StageCheckOutcome;

        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let store = StateStore::open(home.clone()).await.unwrap();
        let task = task();
        let commit = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let command = stage_record(
            StageName::BeforePrMerged,
            "site",
            commit,
            StageCheckOutcome::Passed,
            Some(0),
            "/srv/agents/tasks/task-20261111-193001-k3x9/stage-1.log",
            "2026-11-19T09:30:00Z",
        );
        let failed = stage_record(
            StageName::BeforePrMerged,
            "judge",
            commit,
            StageCheckOutcome::Failed,
            Some(2),
            "/srv/agents/tasks/task-20261111-193001-k3x9/stage-2.log",
            "2026-11-19T09:31:00Z",
        );
        let passed = stage_record(
            StageName::BeforePrMerged,
            "judge",
            commit,
            StageCheckOutcome::Passed,
            Some(0),
            "/srv/agents/tasks/task-20261111-193001-k3x9/stage-3.log",
            "2026-11-19T09:32:00Z",
        );

        store.upsert_stage_record(&task, &command).await.unwrap();
        store.upsert_stage_record(&task, &failed).await.unwrap();
        // A later result of the same stage, check and commit replaces the earlier one and leaves the other check alone.
        store.upsert_stage_record(&task, &passed).await.unwrap();

        let mut loaded = store.load_stage_records(&task).await.unwrap();
        loaded.sort_by(|left, right| left.check.as_str().cmp(right.check.as_str()));
        assert_eq!(loaded, vec![passed, command]);
    }

    #[tokio::test]
    async fn stage_questions_roundtrip_through_their_file() {
        use agent_core::state::StageQuestionState;

        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let store = StateStore::open(home.clone()).await.unwrap();
        let task: TaskId = "task-20261111-193001-k3x9".parse().unwrap();
        let text = r#"[{"number":1,"tip":"cccccccccccccccccccccccccccccccccccccccc","pr":1077,"items":["1.1"],
            "report":{"findings":[],"answers":[]},"state":"waiting","applied":false}]"#;
        let questions: Vec<StageQuestion> = serde_json::from_str(text).unwrap();

        store.save_stage_questions(&task, &questions).await.unwrap();

        assert_eq!(store.load_stage_questions(&task).await.unwrap(), questions);
        assert_eq!(questions[0].state, StageQuestionState::Waiting);
    }

    #[tokio::test]
    async fn after_merge_questions_roundtrip_through_their_file() {
        use agent_core::state::AfterMergeQuestionState;

        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let store = StateStore::open(home.clone()).await.unwrap();
        let task: TaskId = "task-20261111-193001-k3x9".parse().unwrap();
        let text = r#"[{"number":1,"team":"team-20261111-193001-k3x9","pr":1077,
            "commit":"cccccccccccccccccccccccccccccccccccccccc","publisher":"task-20261111-193001-k3x9","checks":["publish-check"],"state":"deferred"},
            {"number":2,"team":"team-20261111-193001-k3x9","pr":1078,
            "commit":"dddddddddddddddddddddddddddddddddddddddd","publisher":"task-20261111-193001-k3x9","checks":["publish-check"],"state":"run_again"}]"#;
        let questions: Vec<AfterMergeQuestion> = serde_json::from_str(text).unwrap();

        store.save_after_merge_questions(&task, &questions).await.unwrap();

        assert_eq!(store.load_after_merge_questions(&task).await.unwrap(), questions);
        assert_eq!(questions[0].state, AfterMergeQuestionState::Deferred);
        assert_eq!(questions[1].state, AfterMergeQuestionState::RunAgain);
        store.save_after_merge_questions(&task, &[]).await.unwrap();
        assert!(!home.after_merge_question_file(&task).exists());
        assert_eq!(store.load_after_merge_questions(&task).await.unwrap(), Vec::new());
    }

    #[tokio::test]
    async fn produced_list_questions_roundtrip_through_their_file() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let store = StateStore::open(home.clone()).await.unwrap();
        let task: TaskId = "task-20261111-193001-k3x9".parse().unwrap();
        let questions = vec![ProducedListQuestion {
            number: std::num::NonZeroU32::MIN,
            team: "team-20261111-193001-a1b2".parse().unwrap(),
            item: "1.1".parse().unwrap(),
            pr: agent_core::state::PrNumber::new(std::num::NonZeroU32::new(7).unwrap()),
            commit: Some("cccccccccccccccccccccccccccccccccccccccc".parse().unwrap()),
            path: Some("tasks/next.md".parse().unwrap()),
            outcome: agent_core::state::ProducedListOutcome::Valid {
                text: "# Next\n\n## Features\n\n### 1. First\n- [ ] 1.1 Do it\n".to_owned(),
                recommended: agent_core::protocol::AgentList::try_from(vec!["claude-1".parse().unwrap()]).unwrap(),
                state: agent_core::state::ProducedListQuestionState::Waiting,
            },
            start: agent_core::state::ProducedListStart::Idle,
            refusal: None,
        }];
        store.save_produced_list_questions(&task, &questions).await.unwrap();
        assert!(home.produced_list_file(&task).exists());
        assert_eq!(store.load_produced_list_questions(&task).await.unwrap(), questions);
        store.save_produced_list_questions(&task, &[]).await.unwrap();
        assert!(!home.produced_list_file(&task).exists());
        assert_eq!(store.load_produced_list_questions(&task).await.unwrap(), Vec::new());
    }

    #[tokio::test]
    async fn produced_list_questions_roundtrip_all_valid_and_broken_states() {
        use agent_core::protocol::AgentList;
        use agent_core::state::{BrokenProducedListState, PrNumber, ProducedListOutcome, ProducedListQuestionState};

        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let store = StateStore::open(home.clone()).await.unwrap();
        let task: TaskId = "task-20261111-193001-k3x9".parse().unwrap();
        let recommended = AgentList::try_from(vec!["claude-1".parse().unwrap()]).unwrap();
        let chosen = AgentList::try_from(vec!["codex-1".parse().unwrap(), "claude-1".parse().unwrap()]).unwrap();
        let base = |num: u32, outcome: ProducedListOutcome| ProducedListQuestion {
            number: std::num::NonZeroU32::new(num).unwrap(),
            team: "team-20261111-193001-a1b2".parse().unwrap(),
            item: "1.1".parse().unwrap(),
            pr: PrNumber::new(std::num::NonZeroU32::new(7).unwrap()),
            commit: Some("cccccccccccccccccccccccccccccccccccccccc".parse().unwrap()),
            path: Some("tasks/next.md".parse().unwrap()),
            outcome,
            start: agent_core::state::ProducedListStart::Idle,
            refusal: None,
        };
        let questions = vec![
            base(
                1,
                ProducedListOutcome::Valid {
                    text: "# One\n".to_owned(),
                    recommended: recommended.clone(),
                    state: ProducedListQuestionState::Deferred,
                },
            ),
            base(
                2,
                ProducedListOutcome::Valid {
                    text: "# Two\n".to_owned(),
                    recommended: recommended.clone(),
                    state: ProducedListQuestionState::Waiting,
                },
            ),
            base(
                3,
                ProducedListOutcome::Valid {
                    text: "# Three\n".to_owned(),
                    recommended: recommended.clone(),
                    state: ProducedListQuestionState::Start { agents: chosen },
                },
            ),
            base(
                4,
                ProducedListOutcome::Valid {
                    text: "# Four\n".to_owned(),
                    recommended,
                    state: ProducedListQuestionState::Dismissed,
                },
            ),
            base(
                5,
                ProducedListOutcome::Broken {
                    error: "missing file".to_owned(),
                    state: BrokenProducedListState::Deferred,
                },
            ),
            base(
                6,
                ProducedListOutcome::Broken {
                    error: "bad syntax".to_owned(),
                    state: BrokenProducedListState::Waiting,
                },
            ),
            base(
                7,
                ProducedListOutcome::Broken {
                    error: "disallowed path".to_owned(),
                    state: BrokenProducedListState::Dismissed,
                },
            ),
        ];

        store.save_produced_list_questions(&task, &questions).await.unwrap();
        assert_eq!(store.load_produced_list_questions(&task).await.unwrap(), questions);
    }

    #[tokio::test]
    async fn remove_produced_list_questions_succeeds_when_file_is_absent() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let store = StateStore::open(home.clone()).await.unwrap();
        let task: TaskId = "task-20261111-193001-k3x9".parse().unwrap();

        assert!(!home.produced_list_file(&task).exists());
        store.remove_produced_list_questions(&task).await.unwrap();
    }

    #[tokio::test]
    async fn save_produced_list_questions_rejects_oversized_payload_and_keeps_previous_file() {
        use agent_core::protocol::AgentList;
        use agent_core::state::{PrNumber, ProducedListOutcome, ProducedListQuestionState};

        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let store = StateStore::open(home.clone()).await.unwrap();
        let task: TaskId = "task-20261111-193001-k3x9".parse().unwrap();
        let recommended = AgentList::try_from(vec!["claude-1".parse().unwrap()]).unwrap();
        let first = vec![ProducedListQuestion {
            number: std::num::NonZeroU32::MIN,
            team: "team-20261111-193001-a1b2".parse().unwrap(),
            item: "1.1".parse().unwrap(),
            pr: PrNumber::new(std::num::NonZeroU32::new(7).unwrap()),
            commit: Some("cccccccccccccccccccccccccccccccccccccccc".parse().unwrap()),
            path: Some("tasks/next.md".parse().unwrap()),
            outcome: ProducedListOutcome::Valid {
                text: "# Kept\n".to_owned(),
                recommended: recommended.clone(),
                state: ProducedListQuestionState::Waiting,
            },
            start: agent_core::state::ProducedListStart::Idle,
            refusal: None,
        }];
        store.save_produced_list_questions(&task, &first).await.unwrap();

        let oversized = vec![ProducedListQuestion {
            outcome: ProducedListOutcome::Valid {
                text: "x".repeat(MAX_TASK_FILE_BYTES + 1),
                recommended,
                state: ProducedListQuestionState::Waiting,
            },
            ..first[0].clone()
        }];
        let error = store.save_produced_list_questions(&task, &oversized).await.unwrap_err();
        assert!(
            matches!(
                &error,
                StoreError::ProducedListsTooLarge { path, bytes, limit }
                    if *path == home.produced_list_file(&task)
                        && *limit == MAX_TASK_FILE_BYTES
                        && *bytes > *limit
            ),
            "{error:?}"
        );
        assert_eq!(store.load_produced_list_questions(&task).await.unwrap(), first);
    }

    #[tokio::test]
    async fn load_produced_list_questions_rejects_malformed_and_contradictory_json() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let store = StateStore::open(home.clone()).await.unwrap();
        let task: TaskId = "task-20261111-193001-k3x9".parse().unwrap();
        let path = home.produced_list_file(&task);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();

        for bad in [
            "not json",
            r#"[{"number":1,"team":"team-20261111-193001-a1b2","item":"1.1","pr":7,"commit":"cccccccccccccccccccccccccccccccccccccccc","path":"tasks/next.md","state":"start"}]"#,
            r#"[{"number":1,"team":"team-20261111-193001-a1b2","item":"1.1","pr":7,"commit":"cccccccccccccccccccccccccccccccccccccccc","path":"tasks/next.md","outcome":{"outcome":"valid","text":"ok","error":"bad","recommended":["claude-1"],"state":{"state":"waiting"}}}]"#,
        ] {
            std::fs::write(&path, bad).unwrap();
            let error = store.load_produced_list_questions(&task).await.unwrap_err();
            assert!(
                matches!(&error, StoreError::ParseProducedLists { path: err_path, .. } if *err_path == path),
                "{bad}: {error:?}"
            );
        }
    }

    #[tokio::test]
    async fn remove_produced_list_questions_reports_removal_error() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let store = StateStore::open(home.clone()).await.unwrap();
        let task: TaskId = "task-20261111-193001-k3x9".parse().unwrap();
        let path = home.produced_list_file(&task);
        std::fs::create_dir_all(&path).unwrap();

        let error = store.remove_produced_list_questions(&task).await.unwrap_err();
        assert!(
            matches!(&error, StoreError::RemoveProducedLists { path: err_path, .. } if *err_path == path),
            "{error:?}"
        );
    }

    /// The after-merge questions file as one installation wrote it: one question in each state of the feature.
    const AFTER_MERGE_QUESTIONS_FIXTURE: &str =
        include_str!("../../agent-core/tests/fixtures/after-merge-questions.json");

    #[tokio::test]
    async fn after_merge_questions_fixture_loads_and_saves_its_recorded_fields() {
        use agent_core::state::AfterMergeQuestionState;

        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let store = StateStore::open(home.clone()).await.unwrap();
        let task: TaskId = "task-20261111-193001-k3x9".parse().unwrap();
        let file = home.after_merge_question_file(&task);
        std::fs::create_dir_all(home.records_dir(&task)).unwrap();
        std::fs::write(&file, AFTER_MERGE_QUESTIONS_FIXTURE).unwrap();
        let recorded: serde_json::Value = serde_json::from_str(AFTER_MERGE_QUESTIONS_FIXTURE).unwrap();

        let loaded = store.load_after_merge_questions(&task).await.unwrap();

        assert_eq!(
            loaded.iter().map(|question| question.state).collect::<Vec<_>>(),
            vec![
                AfterMergeQuestionState::Deferred,
                AfterMergeQuestionState::Waiting,
                AfterMergeQuestionState::RunAgain,
                AfterMergeQuestionState::Dismissed,
            ]
        );
        assert_eq!(serde_json::to_value(&loaded).unwrap(), recorded);
        store.save_after_merge_questions(&task, &loaded).await.unwrap();
        let saved_again = store.load_after_merge_questions(&task).await.unwrap();
        assert_eq!(saved_again, loaded);
        assert_eq!(serde_json::to_value(&saved_again).unwrap(), recorded);
    }

    #[tokio::test]
    async fn an_installation_without_after_merge_questions_loads_none() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let store = StateStore::open(home.clone()).await.unwrap();
        let task: TaskId = "task-20261111-193001-k3x9".parse().unwrap();

        assert!(!home.after_merge_question_file(&task).exists());
        assert_eq!(store.load_after_merge_questions(&task).await.unwrap(), Vec::new());
    }

    #[tokio::test]
    async fn missing_stage_records_load_as_an_empty_list() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let store = StateStore::open(home.clone()).await.unwrap();
        let task = task();

        let loaded = store.load_stage_records(&task).await.unwrap();

        assert!(loaded.is_empty(), "{loaded:?}");
        assert!(!home.stages_file(&task).exists());
    }

    #[tokio::test]
    async fn saving_stage_records_replaces_the_previous_list_atomically() {
        use agent_core::config::StageName;
        use agent_core::state::StageCheckOutcome;

        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let store = StateStore::open(home.clone()).await.unwrap();
        let task = task();
        let first = vec![stage_record(
            StageName::BeforePrPublished,
            "spell",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            StageCheckOutcome::Passed,
            Some(0),
            "/srv/agents/tasks/task-20261111-193001-k3x9/stage-1.log",
            "2026-11-19T09:30:00Z",
        )];
        let second = vec![
            first[0].clone(),
            stage_record(
                StageName::AfterPrMerged,
                "publish-check",
                "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                StageCheckOutcome::Failed,
                Some(1),
                "/srv/agents/tasks/task-20261111-193001-k3x9/stage-2.log",
                "2026-11-19T09:31:00Z",
            ),
        ];

        store.save_stage_records(&task, &first).await.unwrap();
        assert_eq!(store.load_stage_records(&task).await.unwrap(), first);
        store.save_stage_records(&task, &second).await.unwrap();

        assert_eq!(store.load_stage_records(&task).await.unwrap(), second);
        let mut entries: Vec<String> = std::fs::read_dir(home.records_dir(&task))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        entries.sort();
        assert_eq!(entries, vec!["stages.json".to_owned()]);
    }

    #[test]
    fn stage_paths_live_in_the_task_and_records_directories() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let task = task();

        assert_eq!(
            home.stage_log(&task, NonZeroU32::new(1).unwrap()),
            home.task_dir(&task).join("stage-1.log")
        );
        assert_eq!(home.stages_file(&task), home.records_dir(&task).join("stages.json"));
    }

    #[tokio::test]
    async fn corrupt_or_mis_shaped_stage_records_are_refused_with_their_path() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let store = StateStore::open(home.clone()).await.unwrap();
        let task = task();
        let path = home.stages_file(&task);
        std::fs::create_dir_all(home.records_dir(&task)).unwrap();

        for text in ["{not json", "{}", "[{\"stage\": 1}]"] {
            std::fs::write(&path, text).unwrap();
            let error = store.load_stage_records(&task).await.unwrap_err();
            assert!(
                matches!(&error, StoreError::ParseStagesRecord { path: found, .. } if *found == path),
                "{text}: {error:?}"
            );
        }
    }

    #[tokio::test]
    async fn unreadable_stage_records_path_reports_the_file_and_cause() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let store = StateStore::open(home.clone()).await.unwrap();
        let task = task();
        let path = home.stages_file(&task);
        std::fs::create_dir_all(&path).unwrap();

        let error = store.load_stage_records(&task).await.unwrap_err();

        assert!(
            matches!(&error, StoreError::ReadTaskFile { path: found, .. } if *found == path),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn saving_stage_records_over_the_read_limit_is_refused_and_keeps_the_previous_list() {
        use agent_core::config::StageName;
        use agent_core::state::StageCheckOutcome;

        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let store = StateStore::open(home.clone()).await.unwrap();
        let task = task();
        let first = vec![stage_record(
            StageName::BeforePrPublished,
            "spell",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            StageCheckOutcome::Passed,
            Some(0),
            "/srv/agents/tasks/task-20261111-193001-k3x9/stage-1.log",
            "2026-11-19T09:30:00Z",
        )];
        store.save_stage_records(&task, &first).await.unwrap();
        let many: Vec<StageCheckRecord> = (0..4000)
            .map(|index| {
                let commit = format!("{index:040x}");
                stage_record(
                    StageName::AfterPrMerged,
                    "publish-check",
                    &commit,
                    StageCheckOutcome::Passed,
                    Some(0),
                    "/srv/agents/tasks/task-20261111-193001-k3x9/stage-1.log",
                    "2026-11-19T09:30:00Z",
                )
            })
            .collect();

        let error = store.save_stage_records(&task, &many).await.unwrap_err();

        assert!(
            matches!(
                &error,
                StoreError::StageRecordsTooLarge { path, bytes, limit }
                    if *path == home.stages_file(&task)
                        && *limit == MAX_TASK_FILE_BYTES
                        && *bytes > *limit
            ),
            "{error:?}"
        );
        assert_eq!(store.load_stage_records(&task).await.unwrap(), first);
    }

    #[tokio::test]
    async fn a_reader_keeps_the_complete_old_stage_list_across_a_replacement() {
        use std::io::Read;

        use agent_core::config::StageName;
        use agent_core::state::StageCheckOutcome;

        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let store = StateStore::open(home.clone()).await.unwrap();
        let task = task();
        let first = vec![stage_record(
            StageName::BeforePrPublished,
            "spell",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            StageCheckOutcome::Passed,
            Some(0),
            "/srv/agents/tasks/task-20261111-193001-k3x9/stage-1.log",
            "2026-11-19T09:30:00Z",
        )];
        let second = vec![
            first[0].clone(),
            stage_record(
                StageName::AfterPrMerged,
                "publish-check",
                "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                StageCheckOutcome::Failed,
                Some(1),
                "/srv/agents/tasks/task-20261111-193001-k3x9/stage-2.log",
                "2026-11-19T09:31:00Z",
            ),
        ];
        store.save_stage_records(&task, &first).await.unwrap();
        let mut reader = std::fs::File::open(home.stages_file(&task)).unwrap();

        store.save_stage_records(&task, &second).await.unwrap();

        let mut old = String::new();
        reader.read_to_string(&mut old).unwrap();
        let read: Vec<StageCheckRecord> = serde_json::from_str(&old).unwrap();
        assert_eq!(read, first);
    }

    // --- worktree_of -------------------------------------------------

    fn repo() -> RepoName {
        "example-com".parse().unwrap()
    }

    // Rule: a path inside a worktree gives back the repository and the task.
    #[test]
    fn worktree_of_returns_repo_and_task_when_the_directory_is_a_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let task = task();
        let worktree = home.worktree_dir(&repo(), &task);

        let found = home.worktree_of(&worktree);

        assert_eq!(found, Some((repo(), task)));
    }

    // Rule: a path deeper under a worktree gives back the repository and the task.
    #[test]
    fn worktree_of_returns_repo_and_task_when_the_directory_is_deeper_under_the_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let task = task();
        let deeper = home.worktree_dir(&repo(), &task).join("sub").join("dir");

        let found = home.worktree_of(&deeper);

        assert_eq!(found, Some((repo(), task)));
    }

    // Rule: a path outside the worktrees directory gives back None.
    #[test]
    fn worktree_of_returns_none_when_the_directory_is_outside_the_worktrees() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);

        let found = home.worktree_of(dir.path());

        assert_eq!(found, None);
    }

    // Rule: a path inside the worktrees directory but not named like a repository and a task gives back None.
    #[test]
    fn worktree_of_returns_none_when_the_directory_is_not_a_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let not_a_worktree = home.worktrees_dir().join("not-a-task");

        let found = home.worktree_of(&not_a_worktree);

        assert_eq!(found, None);
    }

    // Rule: a path inside the worktrees directory at the root is no task.
    #[test]
    fn worktree_of_returns_none_at_the_worktrees_root() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);

        let found = home.worktree_of(&home.worktrees_dir());

        assert_eq!(found, None);
    }

    #[test]
    fn questions_the_human_answers_are_in_the_records_and_the_run_file_in_the_task() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let task: TaskId = "task-20261205-090000-abcd".parse().unwrap();
        let number = NonZeroU32::new(2).unwrap();
        let copy = NonZeroU32::new(1).unwrap();
        let records = home.root().join("records").join(task.as_str());
        let run_dir = home.root().join("tasks").join(task.as_str());

        let cases = [
            (home.questions_file(&task, number), records.join("questions-2.md")),
            (home.run_questions_file(&task, number), run_dir.join("questions-2.md")),
            (
                home.questions_asked_file(&task, number),
                records.join("questions-2.asked.md"),
            ),
            (
                home.questions_set_aside_file(&task, number, copy),
                records.join("questions-2.set-aside-1.md"),
            ),
            (
                home.questions_checked_since_file(&task, number),
                records.join("questions-2.checked-since"),
            ),
            (
                home.questions_run_judged_file(&task, number),
                records.join("questions-2.run-judged"),
            ),
        ];

        for (found, expected) in cases {
            assert_eq!(found, expected);
        }
    }

    #[test]
    fn questions_set_aside_file_names_the_numbered_set_aside_copy() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let task: TaskId = "task-20261205-090000-abcd".parse().unwrap();

        let path = home.questions_set_aside_file(&task, NonZeroU32::new(3).unwrap(), NonZeroU32::new(2).unwrap());

        assert!(
            path.ends_with("questions-3.set-aside-2.md"),
            "unexpected path: {}",
            path.display()
        );
    }

    #[test]
    fn sandbox_files_live_in_the_task_dir() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let task: TaskId = "task-20261205-090000-abcd".parse().unwrap();

        assert_eq!(
            home.sandbox_rules_file(&task),
            home.task_dir(&task).join("sandbox-rules.json")
        );
        assert_eq!(
            home.sandbox_status_file(&task),
            home.task_dir(&task).join("sandbox-status")
        );
    }
}

#[cfg(test)]
#[path = "store_alive_tests.rs"]
mod alive_tests;

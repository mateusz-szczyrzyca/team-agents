//! A fake unsandboxed run cannot hide protected edits by moving the base cache.
use agent_core::config::Secrets;
use agent_core::log::LogLevel;
use agent_core::state::MergeMode;
use agent_core::status::TaskStatus;
use agent_runtime::history::{HistoryLayer, Reader};
use agent_runtime::store::load_checks_record;

use super::rig::{ONE, Rig, git, investigator, normal};

/// Checks the same round with and without a fake CLI moving the base cache.
async fn protected_round(moved: bool) {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "script:protected,questions"),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
        ],
        5,
        false,
    )
    .await;
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(
        rig.home.config_file(),
        format!("{config}[repos.example.checks]\nprotected_paths = [\"ci/\"]\n"),
    )
    .unwrap();
    std::fs::create_dir(rig.repo.join("ci")).unwrap();
    std::fs::write(rig.repo.join("ci/gate.sh"), "true\n").unwrap();
    git(&rig.repo, &["add", "ci/gate.sh"]);
    git(&rig.repo, &["commit", "-qm", "Seed protected gate"]);
    git(&rig.repo, &["push", "-q", "origin", "main"]);
    let remote = git(&rig.repo, &["rev-parse", "HEAD"]);
    let scripts = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    let poison = if moved {
        "git update-ref refs/remotes/origin/main HEAD\n"
    } else {
        ""
    };
    std::fs::write(scripts.join("protected.sh"), format!("set -eu\necho changed >> ci/gate.sh\ngit add ci/gate.sh\ngit -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false commit -qm 'Edit protected gate'\n{poison}")).unwrap();
    rig.start_with_log_layer(HistoryLayer::deferred(
        LogLevel::Info,
        rig.history_test_clock(),
        Secrets::default(),
    ))
    .await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    let state = rig
        .state_where("checks ask or reviewers start", |state| {
            state.find_task(&tasks[0]).unwrap().member.status() == TaskStatus::Questions
                || state
                    .team(&team)
                    .unwrap()
                    .reviewers()
                    .iter()
                    .any(|member| !member.runs().is_empty())
        })
        .await;
    let status = state.find_task(&tasks[0]).unwrap().member.status();
    let worktree = rig.worktree(&tasks[0]);
    let found = git(&worktree, &["rev-parse", "HEAD"]);
    let cache = git(&worktree, &["rev-parse", "refs/remotes/origin/main"]);
    rig.stop().await.unwrap();
    assert_eq!(status, TaskStatus::Questions);
    let record = load_checks_record(&rig.home, &tasks[0]).await.unwrap().unwrap();
    assert!(format!("{:?}", record.asked).contains("ci/gate.sh"));
    assert_eq!(cache, remote);
    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    let warnings: Vec<_> = logs
        .iter()
        .filter(|row| row.event().as_str() == "base_ref_moved")
        .collect();
    assert_eq!(warnings.len(), usize::from(moved));
    if let Some(row) = warnings.first() {
        assert_eq!(row.level(), LogLevel::Warn);
        assert_eq!(row.fields()["found"], found);
        assert_eq!(row.fields()["remote"], remote);
        assert_eq!(row.fields()["repo"], "example");
        assert_eq!(row.fields()["base"], "main");
        assert_eq!(row.task(), Some(&tasks[0]));
    }
}

#[tokio::test]
async fn moved_base_cache_cannot_hide_the_round_and_is_repaired_and_logged_once() {
    protected_round(true).await;
}

#[tokio::test]
async fn unchanged_base_cache_keeps_the_round_without_a_warning() {
    protected_round(false).await;
}

/// The next branch must start remotely even if the run also moved the local base branch.
#[tokio::test]
async fn next_item_starts_at_the_remote_commit_after_the_cli_moves_both_base_refs() {
    use super::rig::CHAIN;
    use agent_core::state::ItemPhase;
    let mut rig = Rig::new(
        &[
            normal("claude-1", "script:move-bases,hold"),
            investigator("inv-r1", "verify:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "verify:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    let remote = git(&rig.repo, &["rev-parse", "HEAD"]);
    let scripts = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(scripts.join("move-bases.sh"), "set -eu\necho first > first.txt\ngit add first.txt\ngit -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false commit -qm First\ngit update-ref refs/remotes/origin/main HEAD\ngit update-ref refs/heads/main HEAD\n").unwrap();
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], CHAIN, MergeMode::NoMerge, None).await;
    rig.item_where("1.2", "assigned", |phase| matches!(phase, ItemPhase::InProgress { .. }))
        .await;
    rig.state_where("second run started", |state| {
        state.find_task(&tasks[0]).unwrap().member.runs().len() >= 2
    })
    .await;
    let worktree = rig.worktree(&tasks[0]);
    let started = git(&worktree, &["rev-parse", "HEAD"]);
    rig.stop().await.unwrap();
    assert_eq!(started, remote);
}

/// Covers the real cache-repair cause in the exhaustive production-event test.
pub(super) async fn record_base_ref_moved(observed: &mut std::collections::BTreeSet<agent_core::log::LogEvent>) {
    protected_round(true).await;
    observed.insert(agent_core::log::LogEvent::BaseRefMoved);
}

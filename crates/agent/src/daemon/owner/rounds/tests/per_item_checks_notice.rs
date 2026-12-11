//! A per-item publisher receives its checks send-back once, and the coordinator never receives it.

use agent_core::ids::TaskId;
use agent_core::protocol::{Client, Command, Reply, SayRequest, SayText, Target};
use agent_core::state::{ItemPhase, MergeMode};
use agent_core::status::TaskStatus;

use super::rig::{ONE, Rig, git, investigator, normal};

/// The heading that identifies a checks send-back in a run prompt.
const NOTICE: &str = "THE ROUND IS NOT READY FOR ITS REVIEW";

/// An isolated per-item team with checks and a member that repairs its missing test on its next run.
async fn checking_team() -> Rig {
    let rig = Rig::new(
        &[
            investigator("inv-lead", "sleep"),
            normal("claude-1", "script:code-only,script:add-test,sleep"),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
        ],
        5,
        true,
    )
    .await;
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(
        rig.home.config_file(),
        format!(
            "{config}publication = \"per-item\"\n[repos.example.checks]\ntest_paths = [\"tests/\"]\ncode_paths = [\"src/\"]\nprotected_paths = [\"ci/\"]\n"
        ),
    )
    .unwrap();
    for (name, text) in [
        ("tests/existing.txt", "a\nb\nc\n"),
        ("src/code.txt", "code\n"),
        ("ci/gate.sh", "true\n"),
    ] {
        let file = rig.repo.join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }
    git(&rig.repo, &["add", "-A"]);
    git(&rig.repo, &["commit", "-q", "-m", "Seed checks inputs"]);
    git(&rig.repo, &["push", "-q", "origin", "main"]);

    let scripts = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    for (name, body) in [
        (
            "code-only",
            "echo 'fn a() {}' > src/a.txt\ngit add src/a.txt\ncommit -m 'Add code'\n",
        ),
        (
            "add-test",
            "echo case > tests/new.txt\ngit add tests/new.txt\ncommit -m 'Add a test' -m 'Test-First: not possible — stand-in'\n",
        ),
    ] {
        std::fs::write(
            scripts.join(format!("{name}.sh")),
            format!(
                "set -eu\ncommit() {{ git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false commit -q \"$@\"; }}\n{body}"
            ),
        )
        .unwrap();
    }
    rig
}

/// Starts a continuation through the same socket command as `agent say`.
async fn wake(rig: &Rig, task: &TaskId) {
    let reply = crate::client::Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            Client::Cli,
            Command::Say(SayRequest {
                target: Target::Task(task.clone()),
                text: SayText::try_from("Check the current item status.".to_owned()).unwrap(),
            }),
        )
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");
}

#[tokio::test]
async fn per_item_checks_notice_reaches_only_the_member_once() {
    let mut rig = checking_team().await;
    rig.start().await;
    let (_, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::NoMerge, Some("inv-lead"))
        .await;

    let sent_back = rig.prompt(&tasks[1], 2).await;
    rig.item_where(
        "1.1",
        "the repaired member head has its reviews requested",
        |phase| matches!(phase, ItemPhase::InReview { reviews, .. } if reviews.len() == 2),
    )
    .await;
    rig.status_is(&tasks[1], TaskStatus::Waiting).await;
    wake(&rig, &tasks[1]).await;
    let continuation = rig.prompt(&tasks[1], 3).await;

    rig.status_is(&tasks[0], TaskStatus::Waiting).await;
    let lead_runs = rig.runs(&tasks[0]);
    wake(&rig, &tasks[0]).await;
    rig.prompt(&tasks[0], lead_runs + 1).await;
    rig.status_is(&tasks[0], TaskStatus::Waiting).await;
    rig.stop().await.unwrap();

    assert_eq!(sent_back.matches(NOTICE).count(), 1, "{sent_back}");
    assert_eq!(continuation.matches(NOTICE).count(), 0, "{continuation}");
    for number in 1..=rig.kept_runs(&tasks[0]) {
        let prompt = rig.kept_prompt(&tasks[0], usize::try_from(number).unwrap());
        assert_eq!(prompt.matches(NOTICE).count(), 0, "coordinator run {number}: {prompt}");
    }
}

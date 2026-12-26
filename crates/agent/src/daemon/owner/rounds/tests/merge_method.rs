//! GitHub receives the team's snapshotted merge method and squash title.

use agent_core::state::{ItemPhase, MergeMode};
use serde_json::{Value, json};

use super::rig::{ONE, Rig, git, investigator, normal};

/// Runs one approved pull request to completion and returns its merge request and expected contents.
async fn merged_request(setting: &str) -> (Value, String, String) {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(rig.home.config_file(), format!("{config}{setting}\n")).unwrap();
    rig.start().await;
    let brief = ONE.replace("The first item", "Żółw — the first item");
    rig.run(&["claude-1"], &brief, MergeMode::Autopilot, None).await;
    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let pulls = rig.github.pulls();
    let [pull] = pulls.as_slice() else {
        panic!("expected one pull request")
    };
    let title = format!("{} (#{})", pull.title, pull.number);
    let sha = git(&rig.origin, &["rev-parse", &format!("refs/heads/{}", pull.head)]);
    let requests: Vec<_> = rig
        .github
        .requests()
        .into_iter()
        .filter(|request| request.method == "PUT" && request.target.ends_with("/merge"))
        .map(|request| serde_json::from_str::<Value>(&request.body).unwrap())
        .collect();
    rig.stop().await.unwrap();
    let [request] = requests.as_slice() else {
        panic!("expected one merge request")
    };
    (request.clone(), title, sha)
}

#[tokio::test]
async fn a_squash_team_is_merged_with_squash_and_its_title() {
    let (request, title, sha) = merged_request("merge_method = \"squash\"\npublication = \"per-item\"").await;

    assert_eq!(
        request,
        json!({"merge_method": "squash", "sha": sha, "commit_title": title})
    );
}

#[tokio::test]
async fn a_merge_team_is_merged_as_before() {
    for setting in ["", "merge_method = \"merge\""] {
        let (request, _, sha) = merged_request(setting).await;

        assert_eq!(request, json!({"merge_method": "merge", "sha": sha}));
    }
}

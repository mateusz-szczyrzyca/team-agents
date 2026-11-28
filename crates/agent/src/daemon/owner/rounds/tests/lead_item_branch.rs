//! A coordinator's later item publishes the branch on which its run committed.

use agent_core::state::{Completion, ItemPhase, MergeMode};

use super::rig::{Rig, investigator, normal};

/// A member finishes first; the investigator item then belongs to the coordinator.
const ITEMS: &str = "Build the things.\n\n1. First\n[ ] 1.1 Member work\n\n3. Third\nDepends on: 1\n[ ] 3.1 Lead work\nTier: investigator\n";

/// Integrate member work on the task branch, then commit the coordinator's own item on its assigned branch.
const LEAD: &str = r#"set -eu
current=$(git symbolic-ref --short HEAD)
case "$current" in
  *-3.1)
    echo 'Lead work' > lead-work.txt
    git add lead-work.txt
    git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false commit -q -m 'Complete lead item'
    ;;
  *)
    for other in $(git for-each-ref --format='%(refname:short)' 'refs/heads/agents/claude-1/*-1.1'); do
      git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false merge --no-edit "$other"
    done
    ;;
esac
"#;

#[tokio::test]
async fn a_lead_given_an_item_after_a_merged_item_publishes_the_item_branch() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep,script:lead-item"),
            normal("claude-1", "commit-clean"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        true,
    )
    .await;
    let scripts = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(scripts.join("lead-item.sh"), LEAD).unwrap();
    rig.start().await;
    let (id, tasks) = rig
        .run(&["inv-lead", "claude-1"], ITEMS, MergeMode::Autopilot, Some("inv-lead"))
        .await;
    let state = rig
        .state_where("the coordinator item to merge or be sent back", |state| {
            let team = state.team(&id).unwrap();
            matches!(
                team.item("3.1".parse().unwrap()).unwrap().phase(),
                ItemPhase::Done { .. }
            ) || team.find(&tasks[0]).unwrap().1.runs().len() >= 4
        })
        .await;
    rig.stop().await.unwrap();

    let team = state.team(&id).unwrap();
    assert!(matches!(
        team.item("1.1".parse().unwrap()).unwrap().phase(),
        ItemPhase::Done {
            completion: Completion::Merged { .. }
        }
    ));
    assert!(
        matches!(
            team.item("3.1".parse().unwrap()).unwrap().phase(),
            ItemPhase::Done {
                completion: Completion::Merged { .. }
            }
        ),
        "{:?}",
        team.items()
    );
    let pulls = rig.github.pulls();
    assert_eq!(pulls.len(), 2);
    assert_eq!(pulls[0].head, format!("agents/inv-lead/{}", tasks[0]));
    assert_eq!(pulls[1].head, format!("agents/inv-lead/{}-3.1", tasks[0]));
    for run in 1..=rig.kept_runs(&tasks[0]) {
        let prompt = rig.kept_prompt(&tasks[0], usize::try_from(run).unwrap());
        assert!(!prompt.contains("no commit of its own"), "{prompt}");
        assert!(
            !prompt.contains("YOUR BRANCH HAS NONE OF THE FINISHED ITEMS"),
            "{prompt}"
        );
    }
}

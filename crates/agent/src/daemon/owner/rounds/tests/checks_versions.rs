//! The version rule of the checks before a review in a daemon: a round whose versions break the rule goes back to the
//! team with the reason and the version expected, never to the human — against a fake GitHub, a bare `origin` and
//! stand-ins for the model CLIs that do what a script says.

use agent_core::state::MergeMode;

use super::fake_github::SLUG;
use super::rig::{ONE, Rig, git, investigator, normal};

/// Reviewers that never give a verdict: they end their turn and wait.
const SILENT: &str = "sleep";

/// What every script starts with: git commits as a stand-in without signing.
const PRELUDE: &str = "set -eu\ncommit() { git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false commit -q \"$@\"; }\n";

/// A rig with `lead` as the solo agent; the repository of the team keeps the crate `crates/a` at version 0.5.3 and its
/// checks table names `crates/*` as versioned.
async fn versioned_rig(lead: &'static str) -> Rig {
    let rig = Rig::new(
        &[
            normal("claude-1", lead),
            investigator("inv-r1", SILENT),
            investigator("inv-r2", SILENT),
        ],
        5,
        false,
    )
    .await;
    let text = std::fs::read_to_string(rig.home.config_file()).unwrap();
    let text = text.replace("fix_passes = 5", "fix_passes = 5\ncheck_passes = 2");
    std::fs::write(
        rig.home.config_file(),
        format!(
            "{text}[repos.example.checks]\ntest_paths = [\"crates/*/tests/\"]\ncode_paths = [\"crates/\"]\n\
             versioned_dirs = [\"crates/*\"]\n"
        ),
    )
    .unwrap();
    let manifest = rig.repo.join("crates/a/Cargo.toml");
    std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    std::fs::write(manifest, "[package]\nname = \"a\"\nversion = \"0.5.3\"\n").unwrap();
    git(&rig.repo, &["add", "-A"]);
    git(&rig.repo, &["commit", "-q", "-m", "Seed the crate"]);
    git(&rig.repo, &["push", "-q", "origin", "main"]);
    rig
}

/// Writes the script `name` of the stand-in CLI: `body` after the prelude.
fn script(rig: &Rig, name: &str, body: &str) {
    let dir = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{name}.sh")), format!("{PRELUDE}{body}")).unwrap();
}

/// Waits until item `1.1` has its two reviews asked.
async fn reviews_asked(rig: &Rig) {
    rig.item_where(
        "1.1",
        "asked for reviews",
        |phase| matches!(phase, agent_core::state::ItemPhase::InReview { reviews, .. } if reviews.len() == 2),
    )
    .await;
}

#[tokio::test]
async fn a_round_that_changes_code_and_leaves_the_version_goes_back_to_the_team_with_the_version_expected() {
    let mut rig = versioned_rig("script:code-and-test,script:raise").await;
    script(
        &rig,
        "code-and-test",
        "mkdir -p crates/a/src crates/a/tests\necho 'fn a() {}' > crates/a/src/lib.txt\necho case > crates/a/tests/t.txt\n\
         git add crates/a\ncommit -m 'Add code and its test'\n",
    );
    script(
        &rig,
        "raise",
        "sed -i 's/0.5.3/0.6.0/' crates/a/Cargo.toml\ngit add crates/a/Cargo.toml\ncommit -m 'Raise the version'\n",
    );
    rig.start().await;

    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let back = rig.prompt(&tasks[0], 2).await;
    reviews_asked(&rig).await;
    rig.stop().await.unwrap();

    assert!(
        back.contains("THE ROUND IS NOT READY FOR ITS REVIEW (pull request #1, check 1)"),
        "{back}"
    );
    assert!(back.contains("`crates/a`"), "{back}");
    assert!(back.contains("0.5.3"), "{back}");
    assert!(back.contains("0.6.0"), "{back}");
    // The human was not asked, and the review waited for the fixed head: one pull request, made ready once.
    assert_eq!(
        rig.state().team(&team).unwrap().find(&tasks[0]).unwrap().1.questions(),
        []
    );
    assert_eq!(rig.github.calls("POST", &format!("/repos/{SLUG}/pulls")).len(), 1);
    assert_eq!(rig.github.calls("POST", "/graphql").len(), 1);
}

#[tokio::test]
async fn a_round_that_raises_a_version_and_changes_only_tests_goes_back_to_the_team() {
    let mut rig = versioned_rig("script:raise-only,script:undo").await;
    script(
        &rig,
        "raise-only",
        "mkdir -p crates/a/tests\necho case > crates/a/tests/t.txt\nsed -i 's/0.5.3/0.6.0/' crates/a/Cargo.toml\n\
         git add crates/a\ncommit -m 'Add a test and raise the version'\n",
    );
    script(
        &rig,
        "undo",
        "git checkout main -- crates/a/Cargo.toml\ngit add crates/a/Cargo.toml\ncommit -m 'Put the version back'\n",
    );
    rig.start().await;

    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let back = rig.prompt(&tasks[0], 2).await;
    reviews_asked(&rig).await;
    rig.stop().await.unwrap();

    assert!(
        back.contains("THE ROUND IS NOT READY FOR ITS REVIEW (pull request #1, check 1)"),
        "{back}"
    );
    assert!(back.contains("`crates/a`"), "{back}");
    assert!(back.contains("nothing else in it but tests"), "{back}");
}

#[tokio::test]
async fn a_round_behind_a_main_that_raised_the_version_is_told_the_version_after_mains() {
    let mut rig = versioned_rig("script:main-raises,script:raise-again").await;
    // While the round runs, another pull request raises the crate on `main` to 0.6.0; the round raises its merge base's
    // 0.5.3 to the same 0.6.0, a version `main` already has.
    script(
        &rig,
        "main-raises",
        "tmp=$(mktemp -d)\ngit clone -q \"$(git remote get-url origin)\" \"$tmp/main\"\n\
         (cd \"$tmp/main\" && sed -i 's/0.5.3/0.6.0/' crates/a/Cargo.toml && git add -A && commit -m 'Main raises' \
         && git push -q origin main)\n\
         mkdir -p crates/a/src crates/a/tests\necho 'fn a() {}' > crates/a/src/lib.txt\necho case > crates/a/tests/t.txt\n\
         sed -i 's/0.5.3/0.6.0/' crates/a/Cargo.toml\ngit add crates/a\ncommit -m 'Add code, its test and the version'\n",
    );
    script(
        &rig,
        "raise-again",
        "sed -i 's/0.6.0/0.7.0/' crates/a/Cargo.toml\ngit add crates/a/Cargo.toml\ncommit -m 'Raise above main'\n",
    );
    rig.start().await;

    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let back = rig.prompt(&tasks[0], 2).await;
    reviews_asked(&rig).await;
    rig.stop().await.unwrap();

    assert!(
        back.contains("THE ROUND IS NOT READY FOR ITS REVIEW (pull request #1, check 1)"),
        "{back}"
    );
    assert!(back.contains("`crates/a`"), "{back}");
    assert!(back.contains("0.7.0"), "{back}");
}

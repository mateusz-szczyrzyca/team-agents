//! The allowance of a test file in the checks before a review in a daemon: a fix pass that only reworks the lines the round
//! added keeps it, a fix pass that takes out another line of `main` or weakens a test takes it back — against a fake
//! GitHub, a bare `origin` and stand-ins for the model CLIs that do what a script says.

use std::num::NonZeroU32;

use agent_core::protocol::{AnswerInput, AnswerList, AnswerRequest, Client, Command, Reply};
use agent_core::questions::{QuestionsFile, Verdict};
use agent_core::state::{ItemPhase, MergeMode};

use super::rig::{ONE, Rig, git, investigator, normal};

/// Reviewers that never give a verdict: they end their turn and wait.
const SILENT: &str = "sleep";

/// What every script starts with: git commits as a stand-in without signing.
const PRELUDE: &str = "set -eu\ncommit() { git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false commit -q \"$@\"; }\n";

/// The first fix pass: it takes `two` out of `main`'s test file and adds two lines of its own. It makes one commit and no
/// `RED:` commit: a `RED:` commit would freeze the test file, and the round's later edits of it would be questions about a
/// frozen test instead of the allowance these tests check.
const FIRST_PASS: &str = "sed -i '/^two$/d' crates/a/tests/t.txt\nprintf 'mine-1\\nmine-2\\n' >> crates/a/tests/t.txt\n\
     git add crates/a/tests\ncommit -m 'Rework the test'\n";

/// A rig with `lead` as the solo agent; `main` has the test file `crates/a/tests/t.txt` with the lines `one` to `four`.
async fn allowance_rig(lead: &'static str) -> Rig {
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
    let test_file = rig.repo.join("crates/a/tests/t.txt");
    std::fs::create_dir_all(test_file.parent().unwrap()).unwrap();
    std::fs::write(test_file, "one\ntwo\nthree\nfour\n").unwrap();
    git(&rig.repo, &["add", "-A"]);
    git(&rig.repo, &["commit", "-q", "-m", "Seed the test"]);
    git(&rig.repo, &["push", "-q", "origin", "main"]);
    rig
}

/// Writes the script `name` of the stand-in CLI: `body` after the prelude.
fn script(rig: &Rig, name: &str, body: &str) {
    let dir = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{name}.sh")), format!("{PRELUDE}{body}")).unwrap();
}

/// Runs the round until the human allows the test file after [`FIRST_PASS`], then lets the lead run `second`. Returns how
/// many questions the lead asked and whether item `1.1` is in review with its two reviews asked.
async fn allowed_then(second: &'static str) -> (usize, bool) {
    let mut rig = allowance_rig("script:first,questions,script:second,questions").await;
    script(&rig, "first", FIRST_PASS);
    script(&rig, "second", second);
    rig.start().await;

    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], agent_core::status::TaskStatus::Questions)
        .await;

    let q_path = rig.home.questions_file(&tasks[0], NonZeroU32::MIN);
    let q_file = QuestionsFile::parse(&std::fs::read_to_string(q_path).unwrap()).unwrap();
    let answers = AnswerList::try_from(
        q_file
            .entries()
            .iter()
            .map(|entry| AnswerInput {
                question: entry.number(),
                verdict: Verdict::from_text("allow").unwrap().unwrap(),
            })
            .collect::<Vec<_>>(),
    )
    .unwrap();
    let reply = crate::client::Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            Client::Cli,
            Command::Answer(AnswerRequest {
                task: tasks[0].clone(),
                number: NonZeroU32::MIN,
                answers,
            }),
        )
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");

    rig.wait_for("review asked or asked a second time", || {
        let state = rig.state();
        let in_review = state
            .team(&team)
            .and_then(|found| found.item("1.1".parse().unwrap()))
            .is_some_and(|item| matches!(item.phase(), ItemPhase::InReview { reviews, .. } if reviews.len() == 2));
        let asked_again = state
            .team(&team)
            .and_then(|found| found.find(&tasks[0]))
            .is_some_and(|(_, member)| member.questions().len() >= 2);
        in_review || asked_again
    })
    .await;
    let state = rig.state();
    rig.stop().await.unwrap();

    let asked = state.team(&team).unwrap().find(&tasks[0]).unwrap().1.questions().len();
    let in_review = matches!(
        state.team(&team).unwrap().item("1.1".parse().unwrap()).unwrap().phase(),
        ItemPhase::InReview { .. }
    );
    (asked, in_review)
}

#[tokio::test]
async fn an_allowance_holds_after_a_fix_that_rewrites_only_the_rounds_own_lines() {
    let (asked, in_review) = allowed_then(
        "sed -i 's/^mine-1$/mine-1b/; /^mine-2$/d' crates/a/tests/t.txt\ngit add crates/a/tests\ncommit -m 'Rework own lines'\n",
    )
    .await;

    assert_eq!(
        asked, 1,
        "a fix that only reworks the round's own lines must not ask again"
    );
    assert!(in_review, "the item must go to review");
}

#[tokio::test]
async fn an_allowance_is_taken_back_when_another_base_line_is_taken_out() {
    let (asked, _) = allowed_then(
        "sed -i 's/^mine-1$/mine-1b/; /^mine-2$/d; /^three$/d' crates/a/tests/t.txt\ngit add crates/a/tests\n\
         commit -m 'Rework own lines and take out three'\n",
    )
    .await;

    assert_eq!(asked, 2, "a line of main taken out beyond the allowance must ask again");
}

/// The second pass of [`an_allowance_is_taken_back_when_a_merged_line_of_main_is_taken_out`]: it merges `main`, then takes
/// out the line `main` added and reworks one of its own lines, so that the file differs from what the human allowed.
const MERGE_THEN_TAKE_OUT: &str = "git fetch -q origin\n\
     git -c user.name=Fake -c user.email=fake@example.com merge -q --no-edit origin/main\n\
     sed -i '/^five$/d; s/^mine-1$/mine-1b/' crates/a/tests/t.txt\ngit add crates/a/tests\n\
     commit -m 'Take out the line of main and rework own line'\n";

/// A line that `main` gains after the allowance, and that the round merges and then takes out again, is a line of `main`
/// taken out beyond the allowance: the allowance is taken back and the file is asked about again.
#[tokio::test]
async fn an_allowance_is_taken_back_when_a_merged_line_of_main_is_taken_out() {
    let mut rig = allowance_rig("script:first,questions,script:second,questions").await;
    script(&rig, "first", FIRST_PASS);
    script(&rig, "second", MERGE_THEN_TAKE_OUT);
    rig.start().await;

    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], agent_core::status::TaskStatus::Questions)
        .await;

    // `main` gains `five` at the top of the test file after the human allowed it; the lead has not started its second pass.
    let test_file = rig.repo.join("crates/a/tests/t.txt");
    std::fs::write(&test_file, "five\none\ntwo\nthree\nfour\n").unwrap();
    git(&rig.repo, &["commit", "-q", "-a", "-m", "Add a line on main"]);
    git(&rig.repo, &["push", "-q", "origin", "main"]);

    let q_path = rig.home.questions_file(&tasks[0], NonZeroU32::MIN);
    let q_file = QuestionsFile::parse(&std::fs::read_to_string(q_path).unwrap()).unwrap();
    let answers = AnswerList::try_from(
        q_file
            .entries()
            .iter()
            .map(|entry| AnswerInput {
                question: entry.number(),
                verdict: Verdict::from_text("allow").unwrap().unwrap(),
            })
            .collect::<Vec<_>>(),
    )
    .unwrap();
    let reply = crate::client::Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            Client::Cli,
            Command::Answer(AnswerRequest {
                task: tasks[0].clone(),
                number: NonZeroU32::MIN,
                answers,
            }),
        )
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");

    rig.wait_for("review asked or asked a second time", || {
        let state = rig.state();
        let in_review = state
            .team(&team)
            .and_then(|found| found.item("1.1".parse().unwrap()))
            .is_some_and(|item| matches!(item.phase(), ItemPhase::InReview { reviews, .. } if reviews.len() == 2));
        let asked_again = state
            .team(&team)
            .and_then(|found| found.find(&tasks[0]))
            .is_some_and(|(_, member)| member.questions().len() >= 2);
        in_review || asked_again
    })
    .await;
    let asked = rig
        .state()
        .team(&team)
        .unwrap()
        .find(&tasks[0])
        .unwrap()
        .1
        .questions()
        .len();
    rig.stop().await.unwrap();

    assert_eq!(
        asked, 2,
        "a line of main that the round takes out after merging it is beyond the allowance: ask again"
    );
}

#[tokio::test]
async fn an_allowance_is_taken_back_when_a_fix_adds_a_weakening_line() {
    let (asked, _) = allowed_then(
        "sed -i 's/^mine-1$/#[ignore]/; /^mine-2$/d' crates/a/tests/t.txt\ngit add crates/a/tests\ncommit -m 'Ignore a test'\n",
    )
    .await;

    assert_eq!(asked, 2, "a fix that weakens a test must ask again");
}

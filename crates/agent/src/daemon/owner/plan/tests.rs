//! The plan of a task through the daemon: what a run is told of it, and a plan committed by mistake.

use std::str::FromStr;

use agent_core::config::AbsolutePath;
use agent_core::ids::ItemId;
use agent_core::questions::QuestionsFile;
use agent_core::state::{
    Crew, Member, MergeMode, PlanKeeping, PlanReason, PlanStage, Question, State, TaskListText, Team,
};
use agent_core::status::TaskStatus;

use super::super::fixture::{Daemon, PATIENCE, answer, n};
use super::PlanQuestion;
use crate::fixtures::{LIST, at, normal, repo, solo_state, task, team_id};

/// The first lines of the rules a run is told of the plan.
const RULES: &str = "## Your plan\n\nKeep the plan of your task in `.agent/plan.md`";

/// [`solo_state`] whose task 1 was sent back for `reason`, which no run has been told yet.
fn sent_back(reason: PlanReason) -> State {
    let mut state = solo_state();
    {
        let (_, mut member) = state.find_task_mut(&task(1)).unwrap();
        member.send_back(reason);
    }
    state
}

/// A plan whose every step is done or given up.
const FINISHED: &str = "Finish it.\n\n1. Work\n[x] 1.1 Do it\n[-] 1.2 Polish it\n    Not asked for.\n";

/// Gives the worktree of task 1 of `daemon` a finished plan, so that its fake agent's `DONE` is taken as it is.
fn finished_plan(daemon: &Daemon) {
    let dir = daemon.scenario(1, "done");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(dir.join(".agent/plan.md"), FINISHED).unwrap();
}

/// A daemon of `state` whose configuration holds runs to their plan `bounces` times.
fn with_bounces(state: &State, bounces: u32) -> Daemon {
    let daemon = Daemon::new(state, None);
    let config = std::fs::read_to_string(daemon.home.config_file()).unwrap();
    std::fs::write(
        daemon.home.config_file(),
        config.replace("[plan]\nbounces = 0\n", &format!("[plan]\nbounces = {bounces}\n")),
    )
    .unwrap();
    daemon
}

#[tokio::test]
async fn a_run_sent_back_is_told_its_reason_and_no_later_run_is() {
    let reason = PlanReason::Unfinished {
        steps: vec!["1.2".parse::<ItemId>().unwrap(), "2.1".parse::<ItemId>().unwrap()],
    };
    let mut daemon = with_bounces(&sent_back(reason), 3);
    daemon.scenario(1, "done");
    finished_plan(&daemon);

    daemon.start().await;
    let state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    let prompt = daemon.recorded(1, ".fake-args");
    assert!(
        prompt.contains("are still to do or in hand: 1.2, 2.1. Finish each of them"),
        "{prompt}"
    );
    let keeping = state.find_task(&task(1)).unwrap().member.plan().unwrap().clone();
    assert_eq!((keeping.sent_back(), keeping.pending()), (1, None));
}

#[tokio::test]
async fn a_plan_that_does_not_parse_is_told_with_its_line() {
    let reason = PlanReason::Unreadable {
        line: Some(std::num::NonZeroU32::new(7).unwrap()),
        detail: "line 7: the step is not in a stage — zażółć".to_owned(),
    };
    let mut daemon = with_bounces(&sent_back(reason), 3);
    daemon.scenario(1, "done");
    finished_plan(&daemon);

    daemon.start().await;
    daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    let prompt = daemon.recorded(1, ".fake-args");
    assert!(
        prompt.contains("is not in the form of a plan: line 7: the step is not in a stage — zażółć."),
        "{prompt}"
    );
}

#[tokio::test]
async fn a_first_prompt_has_the_rules_of_the_plan_where_runs_are_held_to_it() {
    let mut daemon = with_bounces(&solo_state(), 3);
    daemon.scenario(1, "done");
    finished_plan(&daemon);

    daemon.start().await;
    daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    let prompt = daemon.recorded(1, ".fake-args");
    assert!(prompt.contains(RULES), "{prompt}");
}

#[tokio::test]
async fn no_rules_are_told_when_no_run_is_sent_back_for_its_plan() {
    let mut daemon = with_bounces(&solo_state(), 0);
    daemon.scenario(1, "done");

    daemon.start().await;
    daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    let prompt = daemon.recorded(1, ".fake-args");
    assert!(!prompt.contains(RULES), "{prompt}");
}

/// What the questions number 1 of task 1 are about.
#[derive(Clone, Copy)]
enum Asked {
    /// The plan, sent back as often as allowed.
    Plan,
    /// Something the agent asked.
    OtherQuestions,
}

/// A daemon whose task 1 was sent back once for its plan and waits for the human's answers to questions number 1,
/// `asked`; its next run ends with `DONE`.
async fn waiting_for_answers(asked: Asked) -> Daemon {
    let mut daemon = with_bounces(&solo_state(), 1);
    let file = daemon.questions_file(1, 1);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(
        &file,
        "# Questions — x\n\n## 1. Go on?\na) go on as it is\nb) send it back once more\n\n**Recommended:** a) — x\n\n**Verdict:**\n",
    )
    .unwrap();
    let mut state = solo_state();
    {
        let (_, mut member) = state.find_task_mut(&task(1)).unwrap();
        member.transition(TaskStatus::Running).unwrap();
        member.transition(TaskStatus::Questions).unwrap();
        member
            .ask_question(Question::new(
                n(1),
                AbsolutePath::from_str(file.to_str().unwrap()).unwrap(),
                at(0),
            ))
            .unwrap();
        member.send_back(PlanReason::Missing);
        drop(member.take_plan_reason());
        if matches!(asked, Asked::Plan) {
            member.plan_asked(n(1));
        }
    }
    std::fs::write(daemon.home.state_file(), state.to_json().unwrap()).unwrap();
    finished_plan(&daemon);
    daemon.start().await;
    daemon
}

/// The plan task 1 keeps in `state`.
fn keeping(state: &State) -> PlanKeeping {
    state.find_task(&task(1)).unwrap().member.plan().unwrap().clone()
}

#[tokio::test]
async fn the_question_after_the_limit_is_the_next_questions_file_with_the_last_correction() {
    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(1)).unwrap();

    let written = owner
        .write_plan_question(
            &task(1),
            &located,
            &PlanReason::LostStep {
                steps: vec!["1.3".parse::<ItemId>().unwrap()],
            },
        )
        .await
        .unwrap();

    assert_eq!(written, PlanQuestion::Written);
    let text = std::fs::read_to_string(daemon.questions_file(1, 1)).unwrap();
    let file = QuestionsFile::parse(&text).unwrap();
    let [entry] = file.entries() else {
        panic!("one question expected: {text}");
    };
    assert!(entry.body().contains("> ## Your plan lost a step"), "{text}");
    assert!(entry.body().contains("another step now: 1.3."), "{text}");
    let member = owner.parts.state.find_task(&task(1)).unwrap().member;
    assert_eq!(
        member.plan().map(PlanKeeping::stage),
        Some(PlanStage::Asked { question: n(1) })
    );
}

#[tokio::test]
async fn going_on_as_it_is_releases_the_plan_and_the_task_goes_on_with_the_answers() {
    let mut daemon = waiting_for_answers(Asked::Plan).await;

    daemon.ask(answer(1, 1, &[(1, "ok")])).await.unwrap();
    let state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    assert_eq!(keeping(&state).stage(), PlanStage::Released);
    assert!(daemon.recorded(1, ".fake-args").contains("questions number 1"));
}

#[tokio::test]
async fn sending_it_back_once_more_grants_and_counts_one_more_send_back() {
    let mut daemon = waiting_for_answers(Asked::Plan).await;

    daemon.ask(answer(1, 1, &[(1, "b")])).await.unwrap();
    let state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    let kept = keeping(&state);
    assert_eq!(
        (kept.sent_back(), kept.granted(), kept.stage()),
        (2, 1, PlanStage::Open)
    );
}

#[tokio::test]
async fn an_answer_to_other_questions_leaves_the_plan_as_it_is() {
    let mut daemon = waiting_for_answers(Asked::OtherQuestions).await;

    daemon.ask(answer(1, 1, &[(1, "b")])).await.unwrap();
    let state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    let kept = keeping(&state);
    assert_eq!(
        (kept.sent_back(), kept.granted(), kept.stage()),
        (1, 0, PlanStage::Open)
    );
}

/// A daemon of `state` holding runs to their plan `bounces` times, whose task 1's worktree has `plan` (none for `None`)
/// and whose fake agent ends every run with `DONE`; started.
async fn running_with_plan(state: &State, bounces: u32, plan: Option<&str>) -> Daemon {
    let mut daemon = with_bounces(state, bounces);
    let dir = daemon.scenario(1, "done");
    if let Some(plan) = plan {
        std::fs::create_dir_all(dir.join(".agent")).unwrap();
        std::fs::write(dir.join(".agent/plan.md"), plan).unwrap();
    }
    daemon.start().await;
    daemon
}

/// Like [`running_with_plan`] with a plan, but the fake run commits the worktree before it reports DONE: a command
/// check judges a commit, as it does for a real agent.
async fn running_with_committed_plan(state: &State, bounces: u32, plan: &str) -> Daemon {
    let mut daemon = with_bounces(state, bounces);
    let dir = daemon.scenario(1, "done-with-committed-inputs");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(dir.join(".agent/plan.md"), plan).unwrap();
    daemon.start().await;
    daemon
}

#[tokio::test]
async fn a_plan_that_does_not_parse_sends_the_run_back_and_after_the_limit_the_human_is_asked_once() {
    let mut daemon = running_with_plan(&solo_state(), 1, Some("1. Work\nnot a step — zażółć\n")).await;

    let state = daemon.status_is(1, TaskStatus::Questions).await;
    let note = daemon.notification_with("questions-1.md").await;
    daemon.stop().await.unwrap();

    let second = daemon.recorded(1, ".fake-args");
    assert!(second.contains("is not in the form of a plan: line 2:"), "{second}");
    let member = state.find_task(&task(1)).unwrap().member;
    assert_eq!(member.questions().len(), 1);
    assert_eq!(member.runs().len(), 2);
    let keeping = member.plan().unwrap();
    assert_eq!(
        (keeping.sent_back(), keeping.stage()),
        (1, PlanStage::Asked { question: n(1) })
    );
    let text = std::fs::read_to_string(daemon.questions_file(1, 1)).unwrap();
    assert!(text.contains("> ## Your plan does not parse"), "{text}");
    assert!(note.contains(&format!("agent answer {}", task(1))), "{note}");
}

#[tokio::test]
async fn a_run_without_a_plan_is_sent_back_with_the_text_of_a_missing_plan() {
    let mut daemon = running_with_plan(&solo_state(), 1, None).await;

    daemon.status_is(1, TaskStatus::Questions).await;
    daemon.stop().await.unwrap();

    let second = daemon.recorded(1, ".fake-args");
    assert!(second.contains("## Your plan is missing"), "{second}");
}

#[tokio::test]
async fn a_role_outside_the_plans_roles_is_not_sent_back_and_its_plan_is_recorded() {
    let mut daemon = Daemon::new(&solo_state(), None);
    let config = std::fs::read_to_string(daemon.home.config_file()).unwrap();
    std::fs::write(
        daemon.home.config_file(),
        config.replace("[plan]\nbounces = 0\n", "[plan]\nroles = [\"member\"]\nbounces = 3\n"),
    )
    .unwrap();
    daemon.scenario(1, "done");
    daemon.start().await;

    let state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    let member = state.find_task(&task(1)).unwrap().member;
    assert_eq!(member.runs().len(), 1);
    let kept = agent_runtime::history::Reader::open(&daemon.home.history_file())
        .unwrap()
        .plan_versions(&task(1))
        .unwrap();
    let reads: Vec<_> = kept.into_iter().map(|record| record.read).collect();
    assert_eq!(reads, [agent_runtime::history::PlanRead::Missing]);
}

#[tokio::test]
async fn a_task_created_before_plans_is_never_sent_back() {
    let mut state = State::new();
    let crew = Crew::solo(Member::without_plan(task(1), normal("claude-1"))).unwrap();
    state
        .insert_team(Team::new(
            team_id(0),
            repo(),
            at(0),
            MergeMode::Autopilot,
            TaskListText::new(LIST.to_owned()).unwrap(),
            crew,
        ))
        .unwrap();
    let mut daemon = running_with_plan(&state, 3, None).await;

    let state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    let member = state.find_task(&task(1)).unwrap().member;
    assert_eq!((member.runs().len(), member.plan()), (1, None));
}

#[tokio::test]
async fn a_restart_of_the_daemon_keeps_the_count_of_the_send_backs() {
    let mut daemon = running_with_plan(&solo_state(), 2, None).await;
    daemon
        .state_where("sent back once", |state| {
            state
                .find_task(&task(1))
                .and_then(|found| found.member.plan())
                .is_some_and(|keeping| keeping.sent_back() >= 1)
        })
        .await;
    daemon.stop().await.unwrap();

    daemon.start().await;
    let state = daemon.status_is(1, TaskStatus::Questions).await;
    daemon.stop().await.unwrap();

    let member = state.find_task(&task(1)).unwrap().member;
    assert_eq!(member.plan().map(PlanKeeping::sent_back), Some(2));
    assert_eq!(member.questions().len(), 1);
}

#[tokio::test]
async fn a_done_step_whose_check_fails_is_judged_mismatch_and_recorded_in_history() {
    let mut daemon = with_bounces(&solo_state(), 0);
    let dir = daemon.scenario(1, "done");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(
        dir.join(".agent/plan.md"),
        "Finish it.\n\n1. Work\n[x] 1.1 Do it\n    Check: exists absent.txt\n",
    )
    .unwrap();
    daemon.start().await;

    let _state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    let reader = agent_runtime::history::Reader::open(&daemon.home.history_file()).unwrap();
    let judgements = reader.latest_judgements(&task(1)).unwrap();
    assert_eq!(
        judgements.get(&"1.1".parse::<ItemId>().unwrap()).map(|j| j.state),
        Some(agent_core::plan::judge::JudgementState::Mismatch)
    );
}

#[tokio::test]
async fn a_done_step_with_a_passing_check_is_judged_confirmed() {
    let mut daemon = with_bounces(&solo_state(), 1);
    let dir = daemon.scenario(1, "done-with-committed-inputs");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(
        dir.join(".agent/plan.md"),
        "Finish it.\n\n1. Work\n[x] 1.1 Do it\n    Check: exists ok.txt\n",
    )
    .unwrap();
    std::fs::write(dir.join("ok.txt"), "content").unwrap();
    daemon.start().await;

    let _state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    let reader = agent_runtime::history::Reader::open(&daemon.home.history_file()).unwrap();
    let judgements = reader.latest_judgements(&task(1)).unwrap();
    assert_eq!(
        judgements.get(&"1.1".parse::<ItemId>().unwrap()).map(|j| j.state),
        Some(agent_core::plan::judge::JudgementState::Confirmed)
    );
}

#[tokio::test]
async fn a_refused_gate_check_is_judged_declared_and_recorded_in_history() {
    let mut daemon = with_bounces(&solo_state(), 1);
    let dir = daemon.scenario(1, "done");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(
        dir.join(".agent/plan.md"),
        "Finish it.\n\n1. Work\n[x] 1.1 Do it\n    Check: make gate\n",
    )
    .unwrap();
    daemon.start().await;

    let _state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    let reader = agent_runtime::history::Reader::open(&daemon.home.history_file()).unwrap();
    let judgements = reader.latest_judgements(&task(1)).unwrap();
    assert_eq!(
        judgements.get(&"1.1".parse::<ItemId>().unwrap()).map(|j| j.state),
        Some(agent_core::plan::judge::JudgementState::Declared)
    );
}

#[tokio::test]
async fn unjudged_intervening_plan_causes_changed_step_to_be_rejudged() {
    let mut daemon = with_bounces(&solo_state(), 1);
    let dir = daemon.scenario(1, "done-with-committed-inputs");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(
        dir.join(".agent/plan.md"),
        "Finish it.\n\n1. Work\n[x] 1.1 Do it\n    Check: exists ok.txt\n[ ] 1.2 Later\n",
    )
    .unwrap();
    std::fs::write(dir.join("ok.txt"), "content").unwrap();
    daemon.start().await;

    daemon
        .state_where("sent back once", |state| {
            state
                .find_task(&task(1))
                .and_then(|found| found.member.plan())
                .is_some_and(|keeping| keeping.sent_back() >= 1)
        })
        .await;
    daemon.stop().await.unwrap();

    let reader = agent_runtime::history::Reader::open(&daemon.home.history_file()).unwrap();
    let judgements = reader.latest_judgements(&task(1)).unwrap();
    let step_id = "1.1".parse::<ItemId>().unwrap();
    assert_eq!(
        judgements.get(&step_id).map(|j| j.state),
        Some(agent_core::plan::judge::JudgementState::Confirmed)
    );

    let plan2_text =
        "Finish it.\n\n1. Work\n[x] 1.1 Do it\n    Check: exists missing.txt\n[-] 1.2 Later\n    Dropped.\n";
    {
        use agent_runtime::history::Store;
        let mut db = agent_runtime::history::HistoryDb::open(
            &daemon.home.history_file(),
            agent_core::history::MaxTextBytes::default(),
        )
        .unwrap();
        db.write_plans(&[agent_runtime::history::PlanRecord {
            task: task(1),
            team: team_id(1),
            run: Some("run-20261121-010000-abcd".parse().unwrap()),
            at: agent_core::state::Timestamp::now(&daemon.clock).unwrap(),
            read: agent_runtime::history::PlanRead::Version {
                text: plan2_text.to_owned(),
            },
        }])
        .unwrap();
    }

    std::fs::write(dir.join(".agent/plan.md"), plan2_text).unwrap();

    daemon.start().await;
    // The re-judged step is a mismatch of a run that ends DONE: with the bounce spent, the human is asked.
    wait_for_questions(&daemon).await;
    daemon.stop().await.unwrap();

    let reader = agent_runtime::history::Reader::open(&daemon.home.history_file()).unwrap();
    let latest = reader.latest_judgements(&task(1)).unwrap();
    assert_eq!(
        latest.get(&step_id).map(|j| j.state),
        Some(agent_core::plan::judge::JudgementState::Mismatch),
        "changed step must be re-judged as Mismatch against missing.txt, not left as Confirmed"
    );
}

#[tokio::test]
async fn startup_cached_confirmations_do_not_show_stale_confirmed_for_edited_steps() {
    let mut daemon = with_bounces(&solo_state(), 1);
    let dir = daemon.scenario(1, "done-with-committed-inputs");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(
        dir.join(".agent/plan.md"),
        "Finish it.\n\n1. Work\n[x] 1.1 Do it\n    Check: exists ok.txt\n",
    )
    .unwrap();
    std::fs::write(dir.join("ok.txt"), "content").unwrap();
    daemon.start().await;

    let _state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    std::fs::write(
        dir.join(".agent/plan.md"),
        "Finish it.\n\n1. Work\n[x] 1.1 Do it\n    Check: exists edited.txt\n",
    )
    .unwrap();

    daemon.start().await;

    let mut connection = crate::client::Connection::connect(&daemon.home.socket_file())
        .await
        .unwrap();
    let reply = connection
        .request(
            agent_core::protocol::Client::Cli,
            agent_core::protocol::Command::Status(agent_core::protocol::StatusRequest { target: None }),
        )
        .await
        .unwrap();
    let (agent_core::protocol::Reply::Teams { teams } | agent_core::protocol::Reply::Overview { teams, .. }) = reply
    else {
        panic!("expected Reply::Teams, got {reply:?}");
    };
    let step = &teams[0].task_plans.get(&task(1)).unwrap()[0];
    assert_eq!(step.id, "1.1".parse::<ItemId>().unwrap());
    assert_eq!(
        step.state, None,
        "edited step must not show stale confirmed in startup status"
    );

    daemon.stop().await.unwrap();
}

#[tokio::test]
async fn startup_cached_confirmations_preserved_for_deduplicated_plan_runs() {
    let mut daemon = with_bounces(&solo_state(), 2);
    let dir = daemon.scenario(1, "done-after-ok-with-committed-inputs");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    let plan = "Finish it.\n\n1. Work\n[x] 1.1 Do it\n    Check: exists ok.txt\n[ ] 1.2 Later\n";
    std::fs::write(dir.join(".agent/plan.md"), plan).unwrap();

    // Run 1: ok.txt does not exist, so 1.1 is judged Mismatch.
    daemon.start().await;
    daemon
        .state_where("sent back once", |state| {
            state
                .find_task(&task(1))
                .and_then(|f| f.member.plan())
                .is_some_and(|k| k.sent_back() >= 1)
        })
        .await;
    daemon.stop().await.unwrap();

    // Verify Run 1 kept the plan version in history
    let reader = agent_runtime::history::Reader::open(&daemon.home.history_file()).unwrap();
    let versions = reader.plan_versions(&task(1)).unwrap();
    assert_eq!(versions.len(), 1);

    // Run 2: ok.txt is created, plan text is identical, 1.1 is confirmed.
    // Plan versions in history is deduplicated (still len == 1).
    std::fs::write(dir.join("ok.txt"), "content").unwrap();
    daemon.start().await;
    // The send-back counter can already hold its final value from the first start, and the task settles as waiting
    // for the human, never as Done: what this stop must observe is the run-specific persisted judgement. Wait for
    // history to record step 1.1 as Confirmed — only the run that judged the repaired check writes it, and it is
    // written when that run ends, before the settlement that follows.
    let step = "1.1".parse::<ItemId>().unwrap();
    let deadline = std::time::Instant::now() + PATIENCE;
    while !reader
        .latest_judgements(&task(1))
        .unwrap()
        .get(&step)
        .is_some_and(|record| record.state == agent_core::plan::judge::JudgementState::Confirmed)
    {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for the run that confirms step 1.1 after ok.txt appears"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    daemon.stop().await.unwrap();

    let versions = reader.plan_versions(&task(1)).unwrap();
    assert_eq!(versions.len(), 1, "history must deduplicate identical plan versions");
    let judgements = reader.latest_judgements(&task(1)).unwrap();
    let j = judgements.get(&"1.1".parse::<ItemId>().unwrap()).unwrap();
    assert_eq!(j.state, agent_core::plan::judge::JudgementState::Confirmed);

    // Daemon restart: snapshot recovery must find the confirmation carried forward
    daemon.start().await;

    let mut connection = crate::client::Connection::connect(&daemon.home.socket_file())
        .await
        .unwrap();
    let reply = connection
        .request(
            agent_core::protocol::Client::Cli,
            agent_core::protocol::Command::Status(agent_core::protocol::StatusRequest { target: None }),
        )
        .await
        .unwrap();
    let (agent_core::protocol::Reply::Teams { teams } | agent_core::protocol::Reply::Overview { teams, .. }) = reply
    else {
        panic!("expected Reply::Teams, got {reply:?}");
    };
    let step = &teams[0].task_plans.get(&task(1)).unwrap()[0];
    assert_eq!(step.id, "1.1".parse::<ItemId>().unwrap());
    assert_eq!(
        step.state,
        Some(agent_core::plan::judge::JudgementState::Confirmed),
        "valid confirmation must be preserved across restart even when plan version was deduplicated"
    );

    daemon.stop().await.unwrap();
}

#[tokio::test]
async fn plan_steps_are_judged_when_run_fails() {
    let mut daemon = with_bounces(&solo_state(), 1);
    let dir = daemon.scenario(1, "fail-with-committed-inputs");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(
        dir.join(".agent/plan.md"),
        "Finish it.\n\n1. Work\n[x] 1.1 Do it\n    Check: exists ok.txt\n",
    )
    .unwrap();
    std::fs::write(dir.join("ok.txt"), "content").unwrap();
    daemon.start().await;

    let _state = daemon.status_is(1, TaskStatus::Failed).await;
    daemon.stop().await.unwrap();

    let reader = agent_runtime::history::Reader::open(&daemon.home.history_file()).unwrap();
    let judgements = reader.latest_judgements(&task(1)).unwrap();
    assert_eq!(
        judgements.get(&"1.1".parse::<ItemId>().unwrap()).map(|j| j.state),
        Some(agent_core::plan::judge::JudgementState::Confirmed)
    );
}

#[tokio::test]
async fn plan_steps_are_judged_when_run_sleeps() {
    let mut daemon = with_bounces(&solo_state(), 1);
    let dir = daemon.scenario(1, "sleep-with-committed-inputs");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(
        dir.join(".agent/plan.md"),
        "Finish it.\n\n1. Work\n[x] 1.1 Do it\n    Check: exists ok.txt\n",
    )
    .unwrap();
    std::fs::write(dir.join("ok.txt"), "content").unwrap();
    daemon.start().await;

    let _state = daemon.status_is(1, TaskStatus::Waiting).await;
    daemon.stop().await.unwrap();

    let reader = agent_runtime::history::Reader::open(&daemon.home.history_file()).unwrap();
    let judgements = reader.latest_judgements(&task(1)).unwrap();
    assert_eq!(
        judgements.get(&"1.1".parse::<ItemId>().unwrap()).map(|j| j.state),
        Some(agent_core::plan::judge::JudgementState::Confirmed)
    );
}

#[tokio::test]
async fn plan_steps_are_judged_when_run_asks_questions() {
    use std::num::NonZeroU32;

    let mut daemon = with_bounces(&solo_state(), 1);
    let questions_file = daemon.home.run_questions_file(&task(1), NonZeroU32::new(1).unwrap());
    let dir = daemon.scenario(
        1,
        &format!("questions-with-committed-inputs {}", questions_file.display()),
    );
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(
        dir.join(".agent/plan.md"),
        "Finish it.\n\n1. Work\n[x] 1.1 Do it\n    Check: exists ok.txt\n",
    )
    .unwrap();
    std::fs::write(dir.join("ok.txt"), "content").unwrap();
    daemon.start().await;

    let _state = daemon.status_is(1, TaskStatus::Questions).await;
    daemon.stop().await.unwrap();

    let reader = agent_runtime::history::Reader::open(&daemon.home.history_file()).unwrap();
    let judgements = reader.latest_judgements(&task(1)).unwrap();
    assert_eq!(
        judgements.get(&"1.1".parse::<ItemId>().unwrap()).map(|j| j.state),
        Some(agent_core::plan::judge::JudgementState::Confirmed)
    );
}

#[tokio::test]
async fn judgement_write_failure_keeps_the_settlement_and_cached_steps() {
    use agent_runtime::history::{History, RecordKind, Setup, Store, TracingReporter, WriteError};
    struct Failing;
    impl Store for Failing {
        fn write(&mut self, _: &[agent_core::history::Record]) -> Result<(), WriteError> {
            Ok(())
        }
        fn write_judgements(&mut self, _: &[agent_runtime::history::JudgementRecord]) -> Result<(), WriteError> {
            Err(WriteError::Rule {
                record: RecordKind::Judgement,
                rule: "injected judgement failure",
            })
        }
    }
    let daemon = with_bounces(&solo_state(), 1);
    finished_plan(&daemon);
    let started = History::start(
        Failing,
        Setup {
            reporter: std::sync::Arc::new(TracingReporter),
            capacity: agent_runtime::history::DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let (owner, _sinks) = daemon.bare_owner().await;
    let mut owner = owner.with_history(started.history.clone());
    let located = owner.locate(&task(1)).unwrap();
    let end = agent_core::state::RunEnd::Reported {
        outcome: agent_core::status::RunOutcome::Done,
    };
    let result = owner
        .plan_at_end(
            &task(1),
            &located,
            &end,
            crate::daemon::settle::Settled::Status(TaskStatus::Done),
        )
        .await;
    assert!(
        matches!(
            result,
            Ok((crate::daemon::settle::Settled::Status(TaskStatus::Done), _))
        ),
        "{result:?}"
    );
    assert_eq!(
        owner.task_plans.get(&task(1)).unwrap()[0].state,
        Some(agent_core::plan::judge::JudgementState::Declared)
    );
    assert_eq!(started.history.health().lost, 1);
    started.writer.close().unwrap();
}

#[tokio::test]
async fn stopped_run_keeps_its_cached_plan_steps() {
    use agent_core::protocol::{Client, Command, ControlRequest, StatusRequest, Target};
    let mut daemon = with_bounces(&solo_state(), 1);
    let dir = daemon.scenario(1, "hang");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(dir.join(".agent/plan.md"), FINISHED).unwrap();
    daemon.start().await;
    daemon.status_is(1, TaskStatus::Running).await;
    let mut connection = crate::client::Connection::connect(&daemon.home.socket_file())
        .await
        .unwrap();
    connection
        .request(
            Client::Cli,
            Command::Stop(ControlRequest {
                target: Target::Task(task(1)),
            }),
        )
        .await
        .unwrap();
    daemon.status_is(1, TaskStatus::Stopped).await;
    let reply = connection
        .request(Client::Cli, Command::Status(StatusRequest { target: None }))
        .await
        .unwrap();
    let (agent_core::protocol::Reply::Teams { teams } | agent_core::protocol::Reply::Overview { teams, .. }) = reply
    else {
        panic!("{reply:?}")
    };
    assert_eq!(teams[0].task_plans.get(&task(1)).map(Vec::len), Some(2));
    daemon.stop().await.unwrap();
}

#[tokio::test]
async fn reopened_step_is_checked_again_when_marked_done() {
    let mut daemon = with_bounces(&solo_state(), 1);
    let dir = daemon.scenario(1, "done-with-committed-inputs");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(
        dir.join(".agent/plan.md"),
        "Finish it.\n\n1. Work\n[x] 1.1 Do it\n    Check: exists ok.txt\n[ ] 1.2 Later\n",
    )
    .unwrap();
    std::fs::write(dir.join("ok.txt"), "content").unwrap();
    daemon.start().await;

    daemon
        .state_where("sent back once", |state| {
            state
                .find_task(&task(1))
                .and_then(|found| found.member.plan())
                .is_some_and(|keeping| keeping.sent_back() >= 1)
        })
        .await;
    daemon.stop().await.unwrap();

    let reader = agent_runtime::history::Reader::open(&daemon.home.history_file()).unwrap();
    let judgements = reader.latest_judgements(&task(1)).unwrap();
    let step_id = "1.1".parse::<ItemId>().unwrap();
    assert_eq!(
        judgements.get(&step_id).map(|j| j.state),
        Some(agent_core::plan::judge::JudgementState::Confirmed)
    );

    let plan2_text = "Finish it.\n\n1. Work\n[>] 1.1 Do it\n    Check: exists ok.txt\n[-] 1.2 Later\n    Dropped.\n";
    {
        use agent_runtime::history::Store;
        let mut db = agent_runtime::history::HistoryDb::open(
            &daemon.home.history_file(),
            agent_core::history::MaxTextBytes::default(),
        )
        .unwrap();
        db.write_plans(&[agent_runtime::history::PlanRecord {
            task: task(1),
            team: team_id(1),
            run: Some("run-20261121-010000-abcd".parse().unwrap()),
            at: agent_core::state::Timestamp::now(&daemon.clock).unwrap(),
            read: agent_runtime::history::PlanRead::Version {
                text: plan2_text.to_owned(),
            },
        }])
        .unwrap();
    }

    std::fs::remove_file(dir.join("ok.txt")).unwrap();
    std::fs::write(dir.join(".agent/plan.md"), plan2_text.replace("[>]", "[x]")).unwrap();

    daemon.start().await;
    // The re-judged step is a mismatch of a run that ends DONE: with the bounce spent, the human is asked.
    wait_for_questions(&daemon).await;
    daemon.stop().await.unwrap();

    let reader = agent_runtime::history::Reader::open(&daemon.home.history_file()).unwrap();
    let latest = reader.latest_judgements(&task(1)).unwrap();
    assert_eq!(
        latest.get(&step_id).map(|j| j.state),
        Some(agent_core::plan::judge::JudgementState::Mismatch),
        "changed step must be re-judged as Mismatch against missing.txt, not left as Confirmed"
    );
}

#[test]
fn edited_recovered_steps_discard_every_previous_judgement_state() {
    use agent_core::plan::{judge::JudgementState, parse_plan};
    use agent_runtime::history::JudgementRecord;
    use std::collections::HashMap;

    let old = parse_plan(FINISHED).unwrap();
    let changed = parse_plan(&FINISHED.replace("Do it", "Write the guide")).unwrap();
    let id = "1.1".parse::<ItemId>().unwrap();
    let run = "run-20261121-010000-abcd".parse::<agent_core::ids::RunId>().unwrap();
    let earlier = HashMap::from([(run.clone(), old.clone())]);
    for state in [
        JudgementState::Confirmed,
        JudgementState::Declared,
        JudgementState::Mismatch,
    ] {
        let judgements = HashMap::from([(
            id,
            JudgementRecord {
                task: task(1),
                team: team_id(1),
                run: Some(run.clone()),
                at: at(0),
                step: id,
                state,
                check: None,
                reason: Some("previous reason".to_owned()),
                duration_ms: 0,
                output_path: None,
            },
        )]);
        let summary = super::step_summary(changed.step(&id).unwrap(), &judgements, &earlier);
        assert_eq!((summary.state, summary.reason), (None, None), "{state:?}");
    }
}

/// The judgement the history kept for step `id` of task 1, read after the daemon stopped.
fn judgement_of(daemon: &Daemon, id: &str) -> agent_runtime::history::JudgementRecord {
    let reader = agent_runtime::history::Reader::open(&daemon.home.history_file()).unwrap();
    reader
        .latest_judgements(&task(1))
        .unwrap()
        .get(&id.parse::<ItemId>().unwrap())
        .cloned()
        .expect("a judgement of the step")
}

#[tokio::test]
async fn a_done_step_with_a_passing_command_is_judged_confirmed_by_the_daemon() {
    let mut daemon = running_with_committed_plan(
        &solo_state(),
        0,
        "Finish it.\n\n1. Work\n[x] 1.1 Do it\n    Check: /bin/sh -c 'exit 0'\n",
    )
    .await;

    let _state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    assert_eq!(
        judgement_of(&daemon, "1.1").state,
        agent_core::plan::judge::JudgementState::Confirmed
    );
}

#[tokio::test]
async fn a_done_step_with_a_failing_command_is_judged_mismatch_and_keeps_its_output() {
    let mut daemon = running_with_committed_plan(
        &solo_state(),
        0,
        "Finish it.\n\n1. Work\n[x] 1.1 Do it\n    Check: /bin/sh -c 'echo failing-output; exit 3'\n",
    )
    .await;

    let _state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    let judgement = judgement_of(&daemon, "1.1");
    assert_eq!(judgement.state, agent_core::plan::judge::JudgementState::Mismatch);
    assert!(
        judgement.reason.as_deref().unwrap_or_default().contains("exit code 3"),
        "reason: {:?}",
        judgement.reason
    );
    let output = judgement.output_path.expect("the output of the check is kept");
    let text = std::fs::read_to_string(daemon.home.task_dir(&task(1)).join(output)).unwrap();
    assert!(text.contains("failing-output"), "output: {text:?}");
}

#[tokio::test]
async fn a_command_check_runs_with_the_environment_of_the_agents_runs() {
    let mut daemon = running_with_committed_plan(
        &solo_state(),
        0,
        "Finish it.\n\n1. Work\n[x] 1.1 Do it\n    Check: /bin/sh -c 'test -n \"$AGENTS_HOME\"'\n",
    )
    .await;

    let _state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    assert_eq!(
        judgement_of(&daemon, "1.1").state,
        agent_core::plan::judge::JudgementState::Confirmed
    );
}

#[tokio::test]
async fn a_command_check_is_declared_when_check_seconds_is_zero() {
    let state = solo_state();
    let daemon = with_bounces(&state, 0);
    let config = std::fs::read_to_string(daemon.home.config_file()).unwrap();
    std::fs::write(
        daemon.home.config_file(),
        config.replace("[plan]\nbounces = 0\n", "[plan]\nbounces = 0\ncheck_seconds = 0\n"),
    )
    .unwrap();
    let dir = daemon.scenario(1, "done");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(
        dir.join(".agent/plan.md"),
        "Finish it.\n\n1. Work\n[x] 1.1 Do it\n    Check: /bin/sh -c 'exit 3'\n",
    )
    .unwrap();
    let mut daemon = daemon;
    daemon.start().await;

    let _state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    assert_eq!(
        judgement_of(&daemon, "1.1").state,
        agent_core::plan::judge::JudgementState::Declared
    );
}

#[tokio::test]
async fn a_command_check_in_a_worktree_that_is_no_repository_is_a_mismatch_and_never_runs() {
    let mut daemon = with_bounces(&solo_state(), 0);
    let dir = daemon.scenario(1, "done");
    // A directory that is no repository can no longer reach the judge since #730, so the unborn branch is the nearest reachable case.
    for args in [
        &["symbolic-ref", "HEAD", "refs/heads/unborn"][..],
        &["rm", "-f", "--cached", "README.md"][..],
    ] {
        let status = std::process::Command::new("/usr/bin/git")
            .arg("-C")
            .arg(&dir)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed: {status:?}");
    }
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(
        dir.join(".agent/plan.md"),
        "Finish it.\n\n1. Work\n[x] 1.1 Do it\n    Check: /bin/sh -c 'touch ran.txt'\n",
    )
    .unwrap();
    daemon.start().await;

    let _state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    assert!(
        !dir.join("ran.txt").exists(),
        "the command never runs in the live worktree"
    );
    let judgement = judgement_of(&daemon, "1.1");
    assert_eq!(judgement.state, agent_core::plan::judge::JudgementState::Mismatch);
    let reason = judgement.reason.unwrap_or_default();
    assert!(
        reason.contains("cannot prepare the verification checkout of the commit"),
        "{reason}"
    );
}

/// The process group ID a command check of task 1 wrote to its record while it runs, once it is written.
async fn running_check_group(daemon: &Daemon) -> u32 {
    let record = daemon.home.task_dir(&task(1)).join("checks").join("running");
    loop {
        if let Ok(text) = std::fs::read_to_string(&record)
            && let Some((pid, ticks)) = text.trim().split_once(' ')
            && let (Ok(pid), Ok(_ticks)) = (pid.parse::<u32>(), ticks.parse::<u64>())
        {
            return pid;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// Reads the kernel start time (field 22 of `/proc/<pid>/stat`) of `pid`.
fn process_start_ticks(pid: u32) -> u64 {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let (_, rest) = stat.rsplit_once(')').unwrap();
    rest.split_whitespace().nth(19).unwrap().parse().unwrap()
}

/// Whether a process with `pid` is still running (a zombie has ended).
fn process_runs(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        let state = stat
            .rsplit(')')
            .next()
            .and_then(|rest| rest.trim_start().chars().next());
        !matches!(state, None | Some('Z' | 'X'))
    })
}

#[tokio::test]
async fn the_daemon_answers_while_a_command_check_runs() {
    let mut daemon = running_with_committed_plan(
        &solo_state(),
        0,
        "Finish it.\n\n1. Work\n[x] 1.1 Do it\n    Check: /bin/sh -c 'sleep 5'\n",
    )
    .await;

    let _group = running_check_group(&daemon).await;
    let answered = tokio::time::timeout(
        std::time::Duration::from_secs(4),
        daemon.ask(agent_core::protocol::Command::Status(
            agent_core::protocol::StatusRequest { target: None },
        )),
    )
    .await;
    assert!(answered.is_ok(), "the status request is answered while the check runs");

    let _state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();
    assert_eq!(
        judgement_of(&daemon, "1.1").state,
        agent_core::plan::judge::JudgementState::Confirmed
    );
}

#[tokio::test]
async fn stopping_the_daemon_ends_the_process_of_a_running_command_check() {
    let mut daemon = running_with_committed_plan(
        &solo_state(),
        0,
        "Finish it.\n\n1. Work\n[x] 1.1 Do it\n    Check: /bin/sh -c 'sleep 300'\n",
    )
    .await;

    let group = running_check_group(&daemon).await;
    daemon.stop().await.unwrap();

    // The group is killed without being waited for: poll until it is gone, up to 30 s.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while process_runs(group) && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(
        !process_runs(group),
        "the process group {group} of the check outlives the daemon"
    );
    assert!(!daemon.home.task_dir(&task(1)).join("checks").join("running").exists());
}

#[tokio::test]
async fn a_daemon_that_starts_ends_the_check_a_dead_daemon_left_running() {
    use std::os::unix::process::CommandExt;

    let mut daemon = with_bounces(&solo_state(), 0);
    let checks = daemon.home.task_dir(&task(1)).join("checks");
    std::fs::create_dir_all(&checks).unwrap();
    let mut left = std::process::Command::new("sleep")
        .arg("300")
        .process_group(0)
        .spawn()
        .unwrap();
    let ticks = process_start_ticks(left.id());
    std::fs::write(checks.join("running"), format!("{} {ticks}\n", left.id())).unwrap();

    daemon.start().await;

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while process_runs(left.id()) && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let ended = !process_runs(left.id());
    left.wait().unwrap();
    daemon.stop().await.unwrap();

    assert!(
        ended,
        "the check a dead daemon left running is ended when the daemon starts"
    );
    assert!(!checks.join("running").exists());
}

#[tokio::test]
async fn two_done_steps_with_commands_run_one_after_the_other_and_show_in_status() {
    let mut daemon = with_bounces(&solo_state(), 0);
    let dir = daemon.scenario(1, "done-with-committed-inputs");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    let plan = concat!(
        "Finish it.\n\n1. Work\n",
        "[x] 1.1 First\n",
        "    Check: /bin/sh -c 'echo first > order.txt'\n",
        "[x] 1.2 Second\n",
        "    Check: /bin/sh -c 'test \"$(cat order.txt)\" = first && echo second >> order.txt && printf \"first\\nsecond\\n\" | cmp - order.txt && seq 1 60 && exit 7'\n",
    );
    std::fs::write(dir.join(".agent/plan.md"), plan).unwrap();
    daemon.start().await;

    let _state = daemon.status_is(1, TaskStatus::Done).await;
    let reply = daemon
        .ask(agent_core::protocol::Command::Status(
            agent_core::protocol::StatusRequest { target: None },
        ))
        .await
        .unwrap();
    daemon.stop().await.unwrap();

    let (agent_core::protocol::Reply::Teams { teams } | agent_core::protocol::Reply::Overview { teams, .. }) = reply
    else {
        panic!("expected Teams or Overview reply, got {reply:?}");
    };
    let summaries = teams[0].task_plans.get(&task(1)).expect("task plan summaries");
    assert_eq!(summaries.len(), 2);
    assert_eq!(
        summaries[0].state,
        Some(agent_core::plan::judge::JudgementState::Confirmed)
    );
    assert_eq!(summaries[0].reason, None);
    assert_eq!(
        summaries[1].state,
        Some(agent_core::plan::judge::JudgementState::Mismatch)
    );
    assert!(
        summaries[1]
            .reason
            .as_deref()
            .unwrap_or_default()
            .contains("exit code 7"),
        "reason: {:?}",
        summaries[1].reason
    );
    let second = judgement_of(&daemon, "1.2");
    let output_rel = second.output_path.expect("output path of failing second step");
    let output_text = std::fs::read_to_string(daemon.home.task_dir(&task(1)).join(output_rel)).unwrap();
    assert_eq!(output_text.lines().count(), 60);
}

#[tokio::test]
async fn a_command_check_past_its_limit_is_ended_with_its_children() {
    let daemon = with_bounces(&solo_state(), 0);
    let config = std::fs::read_to_string(daemon.home.config_file()).unwrap();
    std::fs::write(
        daemon.home.config_file(),
        config.replace("[plan]\nbounces = 0\n", "[plan]\nbounces = 0\ncheck_seconds = 1\n"),
    )
    .unwrap();
    let dir = daemon.scenario(1, "done-with-committed-inputs");
    let markers = dir.parent().unwrap();
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(
        dir.join(".agent/plan.md"),
        "Finish it.\n\n1. Work\n[x] 1.1 Slow\n    Check: /bin/sh -c 'sleep 300 & echo $! > child.pid; sleep 300'\n"
            .replace("child.pid", &markers.join("child.pid").display().to_string()),
    )
    .unwrap();
    let mut daemon = daemon;
    daemon.start().await;

    let _state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    let child_pid: u32 = std::fs::read_to_string(markers.join("child.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        !process_runs(child_pid),
        "child process {child_pid} of timed-out check must be killed"
    );
    let judgement = judgement_of(&daemon, "1.1");
    assert_eq!(judgement.state, agent_core::plan::judge::JudgementState::Mismatch);
    assert_eq!(judgement.reason.as_deref(), Some("ran past 1 seconds"));
}

#[tokio::test]
async fn a_command_check_sees_the_agents_secret_and_not_the_daemons_secrets() {
    use std::os::unix::fs::PermissionsExt;

    let mut daemon = with_bounces(&solo_state(), 0);
    let config = std::fs::read_to_string(daemon.home.config_file()).unwrap();
    std::fs::write(
        daemon.home.config_file(),
        format!("{config}\n[build]\nincremental = true\n"),
    )
    .unwrap();
    std::fs::write(
        daemon.home.secrets_file(),
        "github_token = \"ghp_example\"\n[agent_env]\nAGENT_ONLY = \"for-the-agent\"\n[notification_env]\nDAEMON_ONLY = \"for-notifications\"\n",
    )
    .unwrap();
    std::fs::set_permissions(daemon.home.secrets_file(), std::fs::Permissions::from_mode(0o600)).unwrap();
    let dir = daemon.scenario(1, "done-with-committed-inputs");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(
        dir.join(".agent/plan.md"),
        "Finish it.\n\n1. Work\n[x] 1.1 Secrets\n    Check: /bin/sh -c 'test \"$AGENT_ONLY\" = \"for-the-agent\" && test -z \"$DAEMON_ONLY\" && test -z \"$GITHUB_TOKEN\" && test \"$CARGO_INCREMENTAL\" = \"1\"'\n",
    )
    .unwrap();
    daemon.start().await;

    let _state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    assert_eq!(
        judgement_of(&daemon, "1.1").state,
        agent_core::plan::judge::JudgementState::Confirmed
    );
}

#[tokio::test]
async fn a_daemon_restarted_while_a_command_check_runs_reruns_the_check_and_settles_the_run_once() {
    let mut daemon = with_bounces(&solo_state(), 1);
    let dir = daemon.scenario(1, "done-with-committed-inputs");
    let markers = dir.parent().unwrap();
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(
        dir.join(".agent/plan.md"),
        format!(
            "Finish it.\n\n1. Work\n[x] 1.1 Recoverable\n    Check: /bin/sh -c 'if [ ! -f {}/restarted.txt ]; then sleep 300; fi; touch {}/attempt-2.txt'\n",
            dir.display(), markers.display(),
        ),
    )
    .unwrap();
    daemon.start().await;

    let group = running_check_group(&daemon).await;
    daemon.stop().await.unwrap();

    assert!(
        !process_runs(group),
        "the check process group {group} must not outlive daemon.stop()"
    );
    let saved = State::from_json(&std::fs::read_to_string(daemon.home.state_file()).unwrap()).unwrap();
    assert!(
        saved.find_task(&task(1)).unwrap().member.plan_running_check().is_some(),
        "state.json records the unsettled finished run while its check is running"
    );

    std::fs::write(dir.join("restarted.txt"), "yes").unwrap();
    daemon.start().await;
    let state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    assert!(markers.join("attempt-2.txt").exists(), "the check ran again on restart");
    let member = state.find_task(&task(1)).unwrap().member;
    assert_eq!(
        member.runs().len(),
        1,
        "the finished run is settled once without starting a second agent CLI run"
    );
    assert_eq!(member.plan_running_check(), None);
    assert_eq!(
        judgement_of(&daemon, "1.1").state,
        agent_core::plan::judge::JudgementState::Confirmed
    );
}

#[tokio::test]
async fn a_restart_after_the_judgement_is_recorded_settles_the_run_without_rerunning_the_check() {
    use agent_runtime::history::Store;

    let mut daemon = with_bounces(&solo_state(), 1);
    let dir = daemon.scenario(1, "done-with-committed-inputs");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(
        dir.join(".agent/plan.md"),
        "Finish it.\n\n1. Work\n[x] 1.1 Judged\n    Check: /bin/sh -c 'echo ran >> count.txt; sleep 300'\n",
    )
    .unwrap();
    daemon.start().await;

    let _group = running_check_group(&daemon).await;
    daemon.stop().await.unwrap();

    let saved = State::from_json(&std::fs::read_to_string(daemon.home.state_file()).unwrap()).unwrap();
    let run_id = saved
        .find_task(&task(1))
        .unwrap()
        .member
        .current_run()
        .expect("the finished run stays open in state.json until its plan settlement commits")
        .id()
        .clone();
    {
        let mut db = agent_runtime::history::HistoryDb::open(
            &daemon.home.history_file(),
            agent_core::history::MaxTextBytes::default(),
        )
        .unwrap();
        db.write_judgements(&[agent_runtime::history::JudgementRecord {
            task: task(1),
            team: team_id(0),
            run: Some(run_id),
            at: at(0),
            step: "1.1".parse().unwrap(),
            state: agent_core::plan::judge::JudgementState::Confirmed,
            check: Some("/bin/sh -c 'echo ran >> count.txt; sleep 300'".to_owned()),
            reason: None,
            duration_ms: 12,
            output_path: None,
        }])
        .unwrap();
    }

    if dir.join("count.txt").exists() {
        std::fs::remove_file(dir.join("count.txt")).unwrap();
    }

    daemon.start().await;
    let settled_state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    assert!(
        !dir.join("count.txt").exists(),
        "a step already judged for the finished run must not be executed again on restart"
    );
    let member = settled_state.find_task(&task(1)).unwrap().member;
    assert_eq!(member.runs().len(), 1);
    assert_eq!(member.plan_running_check(), None);
    assert_eq!(
        judgement_of(&daemon, "1.1").state,
        agent_core::plan::judge::JudgementState::Confirmed
    );
}

/// Waits for `path` to hold a process ID and returns it.
async fn wait_for_pid_file(path: &std::path::Path) -> u32 {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        if let Ok(text) = std::fs::read_to_string(path)
            && let Ok(pid) = text.trim().parse::<u32>()
        {
            return pid;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for pid file {}",
            path.display()
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// Ends process group `pid` if a test failure left it running.
fn cleanup_group_if_alive(pid: u32) {
    if process_runs(pid)
        && let Ok(raw) = i32::try_from(pid)
        && let Some(group) = rustix::process::Pid::from_raw(raw)
        && rustix::process::kill_process_group(group, rustix::process::Signal::KILL).is_err()
    {}
}

#[tokio::test]
async fn a_refused_gate_command_check_is_judged_declared_with_its_refused_reason() {
    let mut daemon = running_with_plan(
        &solo_state(),
        0,
        Some("Finish it.\n\n1. Work\n[x] 1.1 Refused\n    Check: agent gate\n"),
    )
    .await;

    let _state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    let judgement = judgement_of(&daemon, "1.1");
    assert_eq!(judgement.state, agent_core::plan::judge::JudgementState::Declared);
    assert_eq!(judgement.reason.as_deref(), Some("refused gate command"));
}

#[tokio::test]
async fn stopping_or_pausing_a_task_while_its_command_check_runs_ends_the_check_and_halts_the_task() {
    use agent_core::protocol::{Command, ControlRequest, Target};

    for (control, expected_status) in [
        (
            Command::Pause(ControlRequest {
                target: Target::Task(task(1)),
            }),
            TaskStatus::Paused,
        ),
        (
            Command::Stop(ControlRequest {
                target: Target::Task(task(1)),
            }),
            TaskStatus::Stopped,
        ),
    ] {
        let mut daemon = with_bounces(&solo_state(), 0);
        let dir = daemon.scenario(1, "done-with-committed-inputs");
        let markers = dir.parent().unwrap();
        std::fs::create_dir_all(dir.join(".agent")).unwrap();
        std::fs::write(
            dir.join(".agent/plan.md"),
            "Finish it.\n\n1. Work\n[x] 1.1 Long\n    Check: /bin/sh -c 'echo $$ > check.pid; sleep 300'\n"
                .replace("check.pid", &markers.join("check.pid").display().to_string()),
        )
        .unwrap();
        daemon.start().await;

        let group = wait_for_pid_file(&markers.join("check.pid")).await;
        let reply = daemon.ask(control).await.unwrap();
        assert_eq!(
            reply,
            agent_core::protocol::Reply::Applied {
                tasks: vec![task(1)],
                entry: None,
            }
        );

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while process_runs(group) && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let check_still_running = process_runs(group);
        let saved = State::from_json(&std::fs::read_to_string(daemon.home.state_file()).unwrap()).unwrap();
        let member = saved.find_task(&task(1)).unwrap().member.clone();
        cleanup_group_if_alive(group);
        daemon.stop().await.unwrap();

        assert!(
            !check_still_running,
            "the running command check group {group} must be ended by stop/pause"
        );
        assert_eq!(member.status(), expected_status);
        assert_eq!(member.plan_running_check(), None);
        assert!(!daemon.home.task_dir(&task(1)).join("checks").join("running").exists());
    }
}

#[tokio::test]
async fn a_legacy_task_restarted_while_its_command_check_runs_settles_once_without_rerunning_cli() {
    let mut state = State::new();
    let crew = Crew::solo(Member::without_plan(task(1), normal("claude-1"))).unwrap();
    state
        .insert_team(Team::new(
            team_id(0),
            repo(),
            at(0),
            MergeMode::Autopilot,
            TaskListText::new(LIST.to_owned()).unwrap(),
            crew,
        ))
        .unwrap();
    let mut daemon = with_bounces(&state, 1);
    let dir = daemon.scenario(1, "done-with-committed-inputs");
    let markers = dir.parent().unwrap();
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(
        dir.join(".agent/plan.md"),
        "Finish it.\n\n1. Work\n[x] 1.1 Legacy\n    Check: /bin/sh -c 'echo $$ > check.pid; if [ ! -f restarted.txt ]; then sleep 300; fi; touch legacy-checked.txt'\n"
            .replace("check.pid", &markers.join("check.pid").display().to_string())
            .replace("legacy-checked.txt", &markers.join("legacy-checked.txt").display().to_string())
            .replace("restarted.txt", &dir.join("restarted.txt").display().to_string()),
    )
    .unwrap();
    daemon.start().await;

    let group = wait_for_pid_file(&markers.join("check.pid")).await;
    cleanup_group_if_alive(group);
    daemon.stop().await.unwrap();

    std::fs::write(dir.join("restarted.txt"), "yes").unwrap();
    daemon.start().await;
    let settled = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    let member = settled.find_task(&task(1)).unwrap().member;
    assert_eq!(member.plan(), None, "legacy member still has no PlanKeeping");
    assert_eq!(
        member.runs().len(),
        1,
        "legacy member's finished run must settle once without rerunning the CLI"
    );
    assert_eq!(member.plan_running_check(), None);
    assert!(markers.join("legacy-checked.txt").exists());
    assert_eq!(
        judgement_of(&daemon, "1.1").state,
        agent_core::plan::judge::JudgementState::Confirmed
    );
}

#[tokio::test]
async fn a_restart_during_a_second_command_check_keeps_the_first_judgement_and_does_not_rerun_it() {
    let mut daemon = with_bounces(&solo_state(), 1);
    let dir = daemon.scenario(1, "done-with-committed-inputs");
    let markers = dir.parent().unwrap();
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    let plan = concat!(
        "Finish it.\n\n1. Work\n",
        "[x] 1.1 First\n",
        "    Check: /bin/sh -c 'echo ran >> first.txt'\n",
        "[x] 1.2 Second\n",
        "    Check: /bin/sh -c 'echo $$ > second.pid; if [ ! -f restarted.txt ]; then sleep 300; fi; echo ran >> second.txt'\n",
    )
    .replace("first.txt", &markers.join("first.txt").display().to_string())
    .replace("second.pid", &markers.join("second.pid").display().to_string())
    .replace("second.txt", &markers.join("second.txt").display().to_string())
    .replace("restarted.txt", &dir.join("restarted.txt").display().to_string());
    std::fs::write(dir.join(".agent/plan.md"), plan).unwrap();
    daemon.start().await;

    let group = wait_for_pid_file(&markers.join("second.pid")).await;
    cleanup_group_if_alive(group);
    daemon.stop().await.unwrap();

    std::fs::write(dir.join("restarted.txt"), "yes").unwrap();
    daemon.start().await;
    let _state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    let first_runs = std::fs::read_to_string(markers.join("first.txt")).unwrap();
    assert_eq!(
        first_runs.lines().count(),
        1,
        "the first command check was already persisted before the restart and must not rerun"
    );
    let reader = agent_runtime::history::Reader::open(&daemon.home.history_file()).unwrap();
    let judgements = reader.step_judgements(&task(1)).unwrap();
    assert_eq!(
        judgements.len(),
        2,
        "exactly two step judgement rows exist across the restart"
    );
    assert_eq!(
        judgements
            .iter()
            .filter(|row| row.step == "1.1".parse::<ItemId>().unwrap())
            .count(),
        1,
        "step 1.1 must have exactly one judgement row for the run"
    );
    assert_eq!(
        judgements
            .iter()
            .filter(|row| row.step == "1.2".parse::<ItemId>().unwrap())
            .count(),
        1,
        "step 1.2 must have exactly one judgement row for the run"
    );
    assert_eq!(
        reader.plan_versions(&task(1)).unwrap().len(),
        1,
        "exactly one plan version row exists across the restart"
    );
}

#[tokio::test]
async fn mixed_inline_and_command_checks_keep_inline_states_in_status_when_history_is_disabled() {
    use agent_core::decide::outcome::{Classified, ExitStatus, RunFinish, StoppedBy};
    use agent_core::state::{NewRun, RunEnd};
    use agent_core::status::RunOutcome;
    use agent_runtime::run::{FinishedRun, Progress};

    let daemon = with_bounces(&solo_state(), 0);
    let dir = daemon.scenario(1, "done");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(dir.join("ok.txt"), "present").unwrap();
    std::fs::write(
        dir.join(".agent/plan.md"),
        "Finish it.\n\n1. Work\n[x] 1.1 Exists\n    Check: exists ok.txt\n[x] 1.2 Command\n    Check: /bin/sh -c 'exit 0'\n",
    )
    .unwrap();

    for args in [
        vec!["init", "-q", "-b", "main"],
        vec!["add", "-A"],
        vec!["commit", "-q", "-m", "Commit the check inputs"],
    ] {
        let output = std::process::Command::new("git")
            .current_dir(&dir)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    let (mut owner, _sinks) = daemon.bare_owner().await;
    let run_id: agent_core::ids::RunId = "run-20261122-060000-abcd".parse().unwrap();
    owner
        .parts
        .state
        .begin_run(
            &task(1),
            NewRun {
                id: run_id,
                at: at(0),
                session: None,
                rounds: Vec::new(),
            },
        )
        .unwrap();
    owner
        .parts
        .state
        .find_task_mut(&task(1))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();

    owner
        .finished(
            &task(1),
            FinishedRun {
                classified: Classified {
                    end: RunEnd::Reported {
                        outcome: RunOutcome::Done,
                    },
                    pause: None,
                },
                finish: RunFinish {
                    exit: ExitStatus::Code(0),
                    stopped_by: StoppedBy::Nobody,
                },
                progress: Progress::Made,
                used_tool: true,
                session: None,
                final_message: Some("STATUS: DONE".to_owned()),
            },
        )
        .await
        .unwrap();

    let joined = owner.checks.join_next_with_id().await.expect("command check batch");
    owner.check_batch_done(joined).await.unwrap();

    let summaries = owner.task_plans.get(&task(1)).expect("cached task plan summaries");
    assert_eq!(summaries.len(), 2);
    assert_eq!(
        summaries[0].state,
        Some(agent_core::plan::judge::JudgementState::Confirmed),
        "inline check judgement must be preserved in cached status summaries when history is disabled"
    );
    assert_eq!(
        summaries[1].state,
        Some(agent_core::plan::judge::JudgementState::Confirmed)
    );
}

#[tokio::test]
async fn a_recovered_run_preserves_its_progress_and_pause_across_restart() {
    use agent_core::decide::outcome::{Pause, PauseReason};
    use agent_core::state::{NewRun, RunEnd, RunningPlanCheck};

    let daemon = with_bounces(&solo_state(), 0);
    let dir = daemon.scenario(1, "done");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(dir.join(".agent/plan.md"), FINISHED).unwrap();

    // Case 1: pause until timestamp is preserved as classified when the run finished, not recomputed from restart time.
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let run_id: agent_core::ids::RunId = "run-20261122-060000-abcd".parse().unwrap();
    owner
        .parts
        .state
        .begin_run(
            &task(1),
            NewRun {
                id: run_id.clone(),
                at: at(0),
                session: None,
                rounds: Vec::new(),
            },
        )
        .unwrap();
    {
        let (_, mut member) = owner.parts.state.find_task_mut(&task(1)).unwrap();
        member.transition(TaskStatus::Running).unwrap();
        member.set_plan_running_check(Some(RunningPlanCheck {
            run: run_id,
            end: RunEnd::RateLimited,
            pause: Some(Pause {
                until: at(1200),
                reason: PauseReason::RateLimit,
                kind: agent_core::decide::refusal::Kind::RateLimit,
                evidence: "HTTP 429 Too Many Requests".to_owned(),
            }),
            made_progress: true,
            final_message: None,
            ended_at: None,
        }));
    }
    owner.recover_plan_checks().await.unwrap();
    assert_eq!(
        owner.wakes.get(&task(1)),
        Some(&at(1200)),
        "recovered pause wake time must match the run's classified pause"
    );
    drop(owner);

    // Case 2: a hung run that made no progress preserves prior hang strikes from recovery and increments to 2.
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let session = Some("sess-1".parse().unwrap());
    let first_hang_id: agent_core::ids::RunId = "run-20261122-060200-hang".parse().unwrap();
    owner
        .parts
        .state
        .begin_run(
            &task(1),
            NewRun {
                id: first_hang_id,
                at: at(10),
                session: session.clone(),
                rounds: Vec::new(),
            },
        )
        .unwrap();
    {
        let (_, mut member) = owner.parts.state.find_task_mut(&task(1)).unwrap();
        member.transition(TaskStatus::Queued).unwrap();
        member.transition(TaskStatus::Running).unwrap();
        member.end_run(at(20), RunEnd::Hung).unwrap();
        member.transition(TaskStatus::Queued).unwrap();
    }
    let run_id: agent_core::ids::RunId = "run-20261122-060500-efgh".parse().unwrap();
    owner
        .parts
        .state
        .begin_run(
            &task(1),
            NewRun {
                id: run_id.clone(),
                at: at(30),
                session,
                rounds: Vec::new(),
            },
        )
        .unwrap();
    {
        let (_, mut member) = owner.parts.state.find_task_mut(&task(1)).unwrap();
        member.transition(TaskStatus::Running).unwrap();
        member.set_plan_running_check(Some(RunningPlanCheck {
            run: run_id,
            end: RunEnd::Hung,
            pause: None,
            made_progress: false,
            final_message: None,
            ended_at: None,
        }));
    }
    owner.recover().await.unwrap();
    assert_eq!(
        owner.hangs.get(&task(1)),
        Some(&2),
        "a recovered hang without progress must restore prior hang strike (1) and increment to 2"
    );
}

#[tokio::test]
async fn deferred_and_reviewer_target_cleanup_waits_until_parked_command_checks_finish() {
    use agent_core::decide::outcome::{Classified, ExitStatus, RunFinish, StoppedBy};
    use agent_core::state::{NewRun, RunEnd};
    use agent_core::status::RunOutcome;
    use agent_runtime::run::{FinishedRun, Progress};

    let daemon = with_bounces(&solo_state(), 0);
    let dir = daemon.scenario(1, "done");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::create_dir_all(dir.join("target")).unwrap();
    std::fs::write(dir.join("target/built.txt"), "artifact").unwrap();
    std::fs::write(
        dir.join(".agent/plan.md"),
        "Finish it.\n\n1. Work\n[x] 1.1 Build\n    Check: /bin/sh -c 'test -f target/built.txt'\n",
    )
    .unwrap();

    for args in [
        vec!["init", "-q", "-b", "main"],
        vec!["add", "-A"],
        vec!["commit", "-q", "-m", "Commit the check inputs"],
    ] {
        let output = std::process::Command::new("git")
            .current_dir(&dir)
            .args(["-c", "user.name=Fixture"])
            .args(["-c", "user.email=fixture@example.com"])
            .args(["-c", "commit.gpgsign=false"])
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    let (mut owner, _sinks) = daemon.bare_owner().await;
    let round_id = agent_core::ids::RoundId::derive(&team_id(0), 1);
    owner
        .parts
        .state
        .team_mut(&team_id(0))
        .unwrap()
        .open_round(round_id.clone(), Some("1.1".parse().unwrap()), at(0))
        .unwrap();
    let run_id: agent_core::ids::RunId = "run-20261122-060000-abcd".parse().unwrap();
    owner
        .parts
        .state
        .begin_run(
            &task(1),
            NewRun {
                id: run_id,
                at: at(0),
                session: None,
                rounds: vec![round_id.clone()],
            },
        )
        .unwrap();
    owner
        .parts
        .state
        .find_task_mut(&task(1))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();

    owner
        .finished(
            &task(1),
            FinishedRun {
                classified: Classified {
                    end: RunEnd::Reported {
                        outcome: RunOutcome::Done,
                    },
                    pause: None,
                },
                finish: RunFinish {
                    exit: ExitStatus::Code(0),
                    stopped_by: StoppedBy::Nobody,
                },
                progress: Progress::Made,
                used_tool: true,
                session: None,
                final_message: Some("STATUS: DONE".to_owned()),
            },
        )
        .await
        .unwrap();
    assert!(owner.parked.contains_key(&task(1)));

    // Closing a round while the task's command check is parked must defer target removal until the check finishes.
    owner.cleanup_round_targets(&team_id(0), &round_id);
    assert!(
        owner.deferred_targets.contains_key(&task(1)),
        "round target cleanup must defer while a task's command check is parked"
    );

    let joined = owner.checks.join_next_with_id().await.expect("command check batch");
    owner.check_batch_done(joined).await.unwrap();
    assert!(
        !owner.deferred_targets.contains_key(&task(1)),
        "deferred target cleanup is released once the parked command check settles"
    );
}

#[tokio::test]
async fn unreadable_history_during_recovery_does_not_rerun_command_checks() {
    use agent_core::state::{NewRun, RunEnd, RunningPlanCheck};
    use agent_core::status::RunOutcome;

    let daemon = with_bounces(&solo_state(), 0);
    let dir = daemon.scenario(1, "done");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(
        dir.join(".agent/plan.md"),
        "Finish it.\n\n1. Work\n[x] 1.1 Check\n    Check: /bin/sh -c 'touch reran.txt'\n",
    )
    .unwrap();
    // Write a corrupt history.db file so Reader::open fails with a read error.
    std::fs::write(daemon.home.history_file(), b"corrupt-sqlite-header").unwrap();

    let (mut owner, _sinks) = daemon.bare_owner().await;
    let run_id: agent_core::ids::RunId = "run-20261122-060000-abcd".parse().unwrap();
    owner
        .parts
        .state
        .begin_run(
            &task(1),
            NewRun {
                id: run_id.clone(),
                at: at(0),
                session: None,
                rounds: Vec::new(),
            },
        )
        .unwrap();
    {
        let (_, mut member) = owner.parts.state.find_task_mut(&task(1)).unwrap();
        member.transition(TaskStatus::Running).unwrap();
        member.set_plan_running_check(Some(RunningPlanCheck {
            run: run_id,
            end: RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
            pause: None,
            made_progress: true,
            final_message: Some("STATUS: DONE".to_owned()),
            ended_at: None,
        }));
    }

    let result = owner.recover_plan_checks().await;
    for (_id, _task) in owner.checking.drain() {}
    owner.checks.abort_all();
    assert!(
        result.is_err() || owner.parked.is_empty(),
        "recovery must not spawn command checks when an existing history.db cannot be read"
    );
    assert!(
        !dir.join("reran.txt").exists(),
        "command check must not rerun when existing judgements in history.db are unreadable"
    );
}

#[tokio::test]
async fn check_environment_failure_and_leftover_check_errors_are_reported() {
    use super::super::Located;
    use agent_core::decide::plan::PlanRead;
    use agent_core::kinds::Role;
    use agent_core::plan::parse_plan;

    let daemon = with_bounces(&solo_state(), 0);
    let dir = daemon.scenario(1, "done");
    let checks_dir = daemon.home.task_dir(&task(1)).join("checks");
    std::fs::create_dir_all(&checks_dir).unwrap();
    std::fs::write(checks_dir.join("running"), "not-a-pid\n").unwrap();

    for args in [
        vec!["init", "-q", "-b", "main"],
        vec!["add", "-A"],
        vec!["commit", "-q", "-m", "Commit the check inputs"],
    ] {
        let output = std::process::Command::new("git")
            .current_dir(&dir)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    let (mut owner, _sinks) = daemon.bare_owner().await;
    let leftover = owner.end_leftover_checks();
    assert!(
        leftover.is_err(),
        "end_leftover_checks must propagate an invalid or unkillable running check record"
    );
    std::fs::remove_file(checks_dir.join("running")).unwrap();

    let bad_located = Located {
        team: team_id(0),
        role: Role::Solo,
        agent: "invalid agent name".to_owned(),
    };
    let plan = parse_plan("Finish it.\n\n1. Work\n[x] 1.1 Cmd\n    Check: /bin/sh -c 'exit 0'\n").unwrap();
    let found = super::Found {
        read: PlanRead::Parsed(plan),
        text: None,
    };
    let worktree = owner.worktree_of(&task(1), &bad_located).unwrap();
    let judged = owner
        .judge_steps_at_end(
            &task(1),
            &bad_located,
            None,
            &found,
            &worktree,
            (None, &std::collections::HashMap::new()),
        )
        .await
        .unwrap();
    let super::Judged::Known(records) = judged else {
        panic!("expected Known judgements when check_environment fails");
    };
    let step_id: ItemId = "1.1".parse().unwrap();
    let record = records.get(&step_id).expect("mismatch record for step 1.1");
    assert_eq!(record.state, agent_core::plan::judge::JudgementState::Mismatch);
    assert!(
        record
            .reason
            .as_deref()
            .unwrap_or_default()
            .contains("cannot prepare the environment of the check: invalid agent name \"invalid agent name\""),
        "reason: {:?}",
        record.reason
    );
}

#[tokio::test]
async fn completed_check_batch_after_halt_parked_check_is_ignored_without_unknown_check_error() {
    use agent_core::decide::outcome::{Classified, ExitStatus, RunFinish, StoppedBy};
    use agent_core::state::{NewRun, RunEnd};
    use agent_core::status::RunOutcome;
    use agent_runtime::run::{FinishedRun, Progress};

    let daemon = with_bounces(&solo_state(), 0);
    let dir = daemon.scenario(1, "done");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(
        dir.join(".agent/plan.md"),
        "Finish it.\n\n1. Work\n[x] 1.1 Quick\n    Check: /bin/sh -c 'exit 0'\n",
    )
    .unwrap();

    for args in [
        vec!["init", "-q", "-b", "main"],
        vec!["add", "-A"],
        vec!["commit", "-q", "-m", "Commit the check inputs"],
    ] {
        let output = std::process::Command::new("git")
            .current_dir(&dir)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    let (mut owner, _sinks) = daemon.bare_owner().await;
    let run_id: agent_core::ids::RunId = "run-20261122-060000-abcd".parse().unwrap();
    owner
        .parts
        .state
        .begin_run(
            &task(1),
            NewRun {
                id: run_id,
                at: at(0),
                session: None,
                rounds: Vec::new(),
            },
        )
        .unwrap();
    owner
        .parts
        .state
        .find_task_mut(&task(1))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();

    owner
        .finished(
            &task(1),
            FinishedRun {
                classified: Classified {
                    end: RunEnd::Reported {
                        outcome: RunOutcome::Done,
                    },
                    pause: None,
                },
                finish: RunFinish {
                    exit: ExitStatus::Code(0),
                    stopped_by: StoppedBy::Nobody,
                },
                progress: Progress::Made,
                used_tool: true,
                session: None,
                final_message: Some("STATUS: DONE".to_owned()),
            },
        )
        .await
        .unwrap();
    let joined = owner.checks.join_next_with_id().await.expect("completed check batch");
    owner.halt_parked_check(&task(1)).await.unwrap();
    let res = owner.check_batch_done(joined).await;
    assert!(
        res.is_ok(),
        "check_batch_done must ignore a batch that completed right before halt_parked_check: {res:?}"
    );
    assert_eq!(
        owner.parts.state.find_task(&task(1)).unwrap().member.status(),
        TaskStatus::Stopped
    );
}

#[tokio::test]
async fn recovered_run_preserves_original_ended_at_and_judgement_read_error_preserves_source() {
    use std::error::Error as _;

    use agent_core::state::{NewRun, RunEnd, RunState, RunningPlanCheck};
    use agent_core::status::RunOutcome;

    let daemon = with_bounces(&solo_state(), 0);
    let dir = daemon.scenario(1, "done");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(dir.join(".agent/plan.md"), FINISHED).unwrap();

    // Part 1: typed source on PlanJudgementsRead.
    std::fs::write(daemon.home.history_file(), b"corrupt-sqlite-header").unwrap();
    let (owner, _sinks) = daemon.bare_owner().await;
    let read_err = owner
        .latest_judgements(&task(1))
        .await
        .expect_err("corrupt history.db must fail");
    assert!(
        read_err.source().is_some(),
        "PlanJudgementsRead must preserve the typed underlying source error: {read_err:?}"
    );
    drop(owner);
    std::fs::remove_file(daemon.home.history_file()).unwrap();

    // Part 2: original ended_at timestamp in RunningPlanCheck is preserved when settling after recovery.
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let recovered_run_id: agent_core::ids::RunId = "run-20261122-060000-end1".parse().unwrap();
    owner
        .parts
        .state
        .begin_run(
            &task(1),
            NewRun {
                id: recovered_run_id.clone(),
                at: at(10),
                session: None,
                rounds: Vec::new(),
            },
        )
        .unwrap();
    {
        let (_, mut member) = owner.parts.state.find_task_mut(&task(1)).unwrap();
        member.transition(TaskStatus::Running).unwrap();
        member.set_plan_running_check(Some(RunningPlanCheck {
            run: recovered_run_id,
            end: RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
            pause: None,
            made_progress: true,
            final_message: Some("STATUS: DONE".to_owned()),
            ended_at: Some(at(123)),
        }));
    }
    owner.recover_plan_checks().await.unwrap();
    let ended_state = owner
        .parts
        .state
        .find_task(&task(1))
        .unwrap()
        .member
        .runs()
        .last()
        .unwrap()
        .state()
        .clone();
    assert_eq!(
        ended_state,
        RunState::Ended {
            at: at(123),
            end: RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
        },
        "settled recovered run must record its original ended_at timestamp"
    );
}

#[tokio::test]
async fn command_check_batch_propagates_clock_error_and_preserves_typed_judgement_read_source() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use agent_core::decide::outcome::{Classified, ExitStatus, RunFinish, StoppedBy};
    use agent_core::ids::Clock;
    use agent_core::state::{NewRun, RunEnd};
    use agent_core::status::RunOutcome;
    use agent_runtime::clock::SharedClock;
    use agent_runtime::run::{FinishedRun, Progress};

    struct FailOnThirdRead(AtomicUsize);
    impl Clock for FailOnThirdRead {
        fn now(&self) -> time::UtcDateTime {
            let call = self.0.fetch_add(1, Ordering::SeqCst);
            if call < 2 {
                at(210).as_utc()
            } else {
                time::UtcDateTime::MIN
            }
        }
    }

    let daemon = with_bounces(&solo_state(), 0);
    let dir = daemon.scenario(1, "done");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(
        dir.join(".agent/plan.md"),
        "Finish it.\n\n1. Work\n[x] 1.1 Check\n    Check: /bin/sh -c 'exit 0'\n",
    )
    .unwrap();
    for args in [
        vec!["init", "-q", "-b", "main"],
        vec!["add", "-A"],
        vec!["commit", "-q", "-m", "Commit the check inputs"],
    ] {
        let output = std::process::Command::new("git")
            .current_dir(&dir)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    let (mut owner, _sinks) = daemon.bare_owner().await;
    let run_id: agent_core::ids::RunId = "run-20261122-060500-clk1".parse().unwrap();
    owner
        .parts
        .state
        .begin_run(
            &task(1),
            NewRun {
                id: run_id,
                at: at(200),
                session: None,
                rounds: Vec::new(),
            },
        )
        .unwrap();
    {
        let (_, mut member) = owner.parts.state.find_task_mut(&task(1)).unwrap();
        member.transition(TaskStatus::Running).unwrap();
    }
    owner.parts.clock = SharedClock::new(FailOnThirdRead(AtomicUsize::new(0)));
    owner
        .finished(
            &task(1),
            FinishedRun {
                classified: Classified {
                    end: RunEnd::Reported {
                        outcome: RunOutcome::Done,
                    },
                    pause: None,
                },
                finish: RunFinish {
                    exit: ExitStatus::Code(0),
                    stopped_by: StoppedBy::Nobody,
                },
                progress: Progress::Made,
                used_tool: true,
                session: None,
                final_message: Some("STATUS: DONE".to_owned()),
            },
        )
        .await
        .unwrap();
    let joined = owner.checks.join_next_with_id().await.expect("command check batch");
    let batch_res = owner.check_batch_done(joined).await;
    assert!(
        matches!(batch_res, Err(super::super::OwnerError::Clock(_))),
        "clock failure during command check judgement must propagate as OwnerError::Clock, got {batch_res:?}"
    );
}

#[tokio::test]
async fn async_recover_task_checks_cleans_up_group_on_blocking_pool() {
    use std::os::unix::process::CommandExt;

    let daemon = with_bounces(&solo_state(), 0);
    let checks_dir = daemon.home.task_dir(&task(1)).join("checks");
    std::fs::create_dir_all(&checks_dir).unwrap();
    let record_path = checks_dir.join("running");

    let mut child = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg("rec=\"$1\"; read -r s < \"/proc/$$/stat\" && set -- ${s#*)} && printf '%s %s\\n' \"$$\" \"${20}\" > \"$rec\" && exec sleep 30")
        .arg("sh")
        .arg(&record_path)
        .process_group(0)
        .spawn()
        .expect("spawn check group");
    let pid = child.id();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::fs::read_to_string(&record_path)
        .unwrap_or_default()
        .trim()
        .is_empty()
        && std::time::Instant::now() < deadline
    {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    let (owner, _sinks) = daemon.bare_owner().await;
    let recovered = owner.recover_task_checks(&task(1)).await.expect("recover_task_checks");
    if recovered.is_none() {
        drop(child.kill());
    }
    drop(child.wait());
    assert_eq!(
        recovered,
        Some(std::num::NonZeroU32::new(pid).unwrap()),
        "recover_task_checks must end the recorded check process group via spawn_blocking"
    );
}

#[tokio::test]
async fn async_recover_leftover_checks_ends_recorded_group_on_blocking_pool() {
    use std::os::unix::process::CommandExt;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let daemon = with_bounces(&solo_state(), 0);
    let checks_dir = daemon.home.task_dir(&task(1)).join("checks");
    std::fs::create_dir_all(&checks_dir).unwrap();
    let record_path = checks_dir.join("running");

    let mut child = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg("exec sleep 30")
        .process_group(0)
        .spawn()
        .expect("spawn leftover check group");
    let pid = child.id();
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).expect("read child stat");
    let (_, after_comm) = stat.rsplit_once(')').expect("child stat parens");
    let ticks = after_comm.split_whitespace().nth(19).expect("child starttime ticks");
    let record_line = format!("{pid} {ticks}\n");

    let mkfifo = std::process::Command::new("mkfifo")
        .arg(&record_path)
        .status()
        .expect("create running FIFO");
    assert!(mkfifo.success(), "mkfifo failed: {mkfifo}");

    let (owner, _sinks) = daemon.bare_owner().await;

    let executor_progressed = Arc::new(AtomicBool::new(false));
    let failsafe_triggered = Arc::new(AtomicBool::new(false));
    let failsafe_flag = Arc::clone(&failsafe_triggered);
    let failsafe_fifo = record_path.clone();
    let failsafe_line = record_line.clone();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let failsafe = std::thread::spawn(move || {
        if matches!(
            done_rx.recv_timeout(std::time::Duration::from_secs(2)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ) {
            failsafe_flag.store(true, Ordering::SeqCst);
            drop(std::fs::write(&failsafe_fifo, failsafe_line));
        }
    });

    let (recover_res, ()) = tokio::join!(owner.recover_leftover_checks(), async {
        if !failsafe_triggered.load(Ordering::SeqCst) {
            executor_progressed.store(true, Ordering::SeqCst);
            drop(std::fs::write(&record_path, &record_line));
        }
    });
    drop(done_tx);
    failsafe.join().expect("join FIFO hang-failsafe thread");
    recover_res.expect("recover_leftover_checks");
    let record_removed = !record_path.exists();
    drop(child.kill());
    drop(child.wait());
    assert!(
        executor_progressed.load(Ordering::SeqCst),
        "recover_leftover_checks blocked the async executor thread instead of offloading to spawn_blocking"
    );
    assert!(
        record_removed,
        "recover_leftover_checks must end leftover check process groups and remove checks/running on the blocking pool"
    );
}

/// A plan of task 1 whose only step is done and checks `exists absent.txt`: its check fails until the file is there.
const MISSING_FILE_PLAN: &str = "Finish it.\n\n1. Work\n[x] 1.1 Do it\n    Check: exists absent.txt\n";

/// Waits until the state of task 1 has `count` send-backs of its plan, on the daemon that runs.
async fn sent_back_count(daemon: &Daemon, count: u32) {
    daemon
        .state_where(&format!("{count} send-backs of the plan"), |state| {
            state
                .find_task(&task(1))
                .and_then(|found| found.member.plan().map(|keeping| keeping.sent_back() == count))
                .unwrap_or(false)
        })
        .await;
}

#[tokio::test]
async fn a_mismatch_of_a_done_run_sends_it_back_and_the_repaired_step_settles() {
    let mut state = State::new();
    let crew = Crew::solo(Member::new(task(1), normal("claude-1"))).unwrap();
    state
        .insert_team(Team::new(
            team_id(0),
            repo(),
            at(0),
            MergeMode::Autopilot,
            TaskListText::new("Finish it.".to_owned()).unwrap(),
            crew,
        ))
        .unwrap();
    let mut daemon = with_bounces(&state, 1);
    let dir = daemon.scenario(1, "done-on-resume-after-with-committed-inputs absent.txt");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(dir.join(".agent/plan.md"), MISSING_FILE_PLAN).unwrap();
    daemon.start().await;

    sent_back_count(&daemon, 1).await;
    // The agent repairs what the check looks for before its next run ends.
    std::fs::write(dir.join("absent.txt"), "now here").unwrap();
    let state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    let prompt = daemon.recorded(1, ".fake-args");
    assert!(
        prompt.contains("the check of step 1.1 (`exists absent.txt`) failed"),
        "{prompt}"
    );
    let keeping = state.find_task(&task(1)).unwrap().member.plan().unwrap().clone();
    assert_eq!(keeping.sent_back(), 1);
    assert_eq!(
        judgement_of(&daemon, "1.1").state,
        agent_core::plan::judge::JudgementState::Confirmed
    );
}

#[tokio::test]
async fn a_mismatch_that_stays_uses_the_bounces_and_asks_the_human_about_the_step_and_its_check() {
    let mut daemon = with_bounces(&solo_state(), 1);
    let dir = daemon.scenario(1, "done");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(dir.join(".agent/plan.md"), MISSING_FILE_PLAN).unwrap();
    daemon.start().await;

    wait_for_questions(&daemon).await;
    let text = std::fs::read_to_string(daemon.questions_file(1, 1)).unwrap();
    daemon.stop().await.unwrap();

    assert!(text.contains("1.1") && text.contains("exists absent.txt"), "{text}");
    let prompt = daemon.recorded(1, ".fake-args");
    assert!(
        prompt.contains("the check of step 1.1 (`exists absent.txt`) failed"),
        "{prompt}"
    );
    let reader = agent_runtime::history::Reader::open(&daemon.home.history_file()).unwrap();
    assert_eq!(
        reader.latest_judgements(&task(1)).unwrap()[&"1.1".parse::<ItemId>().unwrap()].state,
        agent_core::plan::judge::JudgementState::Mismatch
    );
}

#[tokio::test]
async fn a_refused_gate_check_is_told_to_the_next_run_once_and_not_after_a_restart_of_the_daemon() {
    let plan = "Finish it.\n\n1. Work\n[x] 1.1 Do it\n    Check: make gate\n[ ] 1.2 Later\n";
    let mut daemon = running_with_plan(&solo_state(), 1, Some(plan)).await;

    // The next run takes the notice when it starts. Wait until that run has told it and has ended.
    sent_back_count(&daemon, 1).await;
    wait_for_run_with_notice(&daemon).await;
    daemon
        .state_where("the second run to end", |state| {
            state.find_task(&task(1)).is_some_and(|found| {
                let runs = found.member.runs();
                runs.len() >= 2 && matches!(runs[runs.len() - 1].state(), agent_core::state::RunState::Ended { .. })
            })
        })
        .await;
    daemon.stop().await.unwrap();

    // After a restart the state holds no notice left to tell, and the run that had it told it exactly once.
    daemon.start().await;
    daemon.stop().await.unwrap();
    let prompt = daemon.recorded(1, ".fake-args");
    assert_eq!(prompt.matches("## Step 1.1 check was refused").count(), 1, "{prompt}");
    let state = daemon.state();
    let keeping = state.find_task(&task(1)).unwrap().member.plan().unwrap();
    assert_eq!(keeping.refused_gate(), &[]);
    assert_eq!(
        judgement_of(&daemon, "1.1").reason.as_deref(),
        Some("refused gate command")
    );
}

/// Waits until the prompt of the run of task 1 that was last started holds the refused gate notice.
async fn wait_for_run_with_notice(daemon: &Daemon) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !daemon
        .recorded(1, ".fake-args")
        .contains("## Step 1.1 check was refused")
        && std::time::Instant::now() < deadline
    {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(
        daemon
            .recorded(1, ".fake-args")
            .contains("## Step 1.1 check was refused"),
        "timed out waiting for refused gate notice in prompt"
    );
}

/// Waits until the questions file of task 1, number 1, is written.
async fn wait_for_questions(daemon: &Daemon) {
    let questions = daemon.questions_file(1, 1);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !questions.exists() && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(questions.exists(), "timed out waiting for {}", questions.display());
}

#[test]
fn refused_gates_lists_only_the_refused_commands_in_order() {
    use agent_core::plan::judge::JudgementState;
    use agent_runtime::plan::check::JudgementResult;

    let judged = |state, check: Option<&str>, refused: bool| JudgementResult {
        state,
        check_line: check.map(str::to_owned),
        reason: None,
        duration_ms: 0,
        output_path: None,
        tail: String::new(),
        gate_refused: refused,
    };
    let one: ItemId = "1.1".parse().unwrap();
    let two: ItemId = "1.2".parse().unwrap();
    let three: ItemId = "1.3".parse().unwrap();
    let results = [
        (one, judged(JudgementState::Declared, Some("make gate"), true)),
        (two, judged(JudgementState::Confirmed, Some("exists ok.txt"), false)),
        (
            three,
            judged(JudgementState::Declared, Some("agent gate --locked"), true),
        ),
        (one, judged(JudgementState::Declared, None, false)),
    ];

    assert_eq!(
        super::refused_gates(&results),
        vec![(one, "make gate".to_owned()), (three, "agent gate --locked".to_owned())]
    );
    assert_eq!(super::refused_gates(&[]), Vec::new());
}

#[tokio::test]
async fn mismatch_and_fault_bounce_once_with_40_line_tail_and_human_answers_work() {
    let mut state = State::new();
    let crew = Crew::solo(Member::new(task(1), normal("claude-1"))).unwrap();
    state
        .insert_team(Team::new(
            team_id(0),
            repo(),
            at(0),
            MergeMode::Autopilot,
            TaskListText::new("Finish it.".to_owned()).unwrap(),
            crew,
        ))
        .unwrap();
    let mut daemon = with_bounces(&state, 1);
    let dir = daemon.scenario(1, "done-on-resume-after-with-committed-inputs run2-go.txt");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    let plan_with_unfinished_and_failing_cmd = concat!(
        "Finish it.\n\n1. Work\n",
        "[x] 1.1 Run command\n",
        "    Check: /bin/sh -c 'i=1; while [ \"$i\" -le 50 ]; do printf \"line-%s\\n\" \"$i\"; i=$((i + 1)); done; [ -f fixed.txt ]'\n",
        "[ ] 1.2 Finish later\n",
    );
    std::fs::write(dir.join(".agent/plan.md"), plan_with_unfinished_and_failing_cmd).unwrap();
    daemon.start().await;

    // Run 1 ends DONE with both an unfinished step (1.2) and a command check mismatch (1.1).
    // It counts as one bounce and Run 2's prompt names both reasons and at most 40 lines of output.
    sent_back_count(&daemon, 1).await;
    // Run 2 waits on run2-go.txt. Mark step 1.2 done and release Run 2 so it only fails on step 1.1.
    let plan_only_mismatch = concat!(
        "Finish it.\n\n1. Work\n",
        "[x] 1.1 Run command\n",
        "    Check: /bin/sh -c 'i=1; while [ \"$i\" -le 50 ]; do printf \"line-%s\\n\" \"$i\"; i=$((i + 1)); done; [ -f fixed.txt ]'\n",
        "[x] 1.2 Finish later\n",
    );
    std::fs::write(dir.join(".agent/plan.md"), plan_only_mismatch).unwrap();
    std::fs::write(dir.join("run2-go.txt"), "go").unwrap();
    let _state_at_q1 = daemon.status_is(1, TaskStatus::Questions).await;

    let run2_prompt = daemon.recorded(1, ".fake-args");
    assert!(
        run2_prompt.contains("## Your plan is not finished") && run2_prompt.contains("1.2"),
        "run 2 prompt must name the unfinished step: {run2_prompt}"
    );
    assert!(
        run2_prompt.contains("## Step 1.1 (Run command) check failed"),
        "run 2 prompt must also name the step check mismatch in the same bounce: {run2_prompt}"
    );
    assert!(
        run2_prompt.contains("line-11\n") && run2_prompt.contains("line-50") && !run2_prompt.contains("line-10\n"),
        "mismatch tail in prompt must hold at most the last 40 lines: {run2_prompt}"
    );

    let q1_text = std::fs::read_to_string(daemon.questions_file(1, 1)).expect("read questions-1.md");
    assert!(
        q1_text.contains("Step 1.1 (Run command) check failed") && q1_text.contains("fixed.txt"),
        "questions-1.md must name the step and its check: {q1_text}"
    );

    // Answer b) ("send it back once more"): grants and counts one more bounce, sending the task back.
    // Wait for questions-2.md when that extra bounce also ends with fixed.txt still absent.
    daemon.ask(answer(1, 1, &[(1, "b")])).await.unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !daemon.questions_file(1, 2).exists() && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(
        daemon.questions_file(1, 2).exists(),
        "timed out waiting for questions-2.md"
    );
    let state_at_q2 = daemon.status_is(1, TaskStatus::Questions).await;
    let keeping_at_q2 = keeping(&state_at_q2);
    assert_eq!(
        (keeping_at_q2.sent_back(), keeping_at_q2.granted()),
        (2, 1),
        "answering b) must grant and count one additional send-back"
    );

    // Answer a) / "ok" ("go on as it is") on questions-2.md: releases the plan so the next DONE settles as Done.
    daemon.ask(answer(1, 2, &[(1, "ok")])).await.unwrap();
    let final_state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();
    assert_eq!(keeping(&final_state).stage(), PlanStage::Released);
}

#[tokio::test]
async fn mismatch_across_roles_statuses_and_refused_gate_across_restart() {
    use crate::fixtures::{investigator, member};
    use agent_core::state::TeamMembers;

    let mut team_done = State::new();
    let crew = Crew::team(TeamMembers {
        coordinator: member(1, investigator("inv-opus")),
        members: vec![member(2, normal("claude-1"))],
        workers: Vec::new(),
    })
    .unwrap();
    let list = TaskListText::new("Finish it.".to_owned()).unwrap();
    team_done
        .insert_team(Team::new(team_id(0), repo(), at(0), MergeMode::Autopilot, list, crew))
        .unwrap();

    let combined_plan = "Finish it.\n\n1. Work\n[x] 1.1 Check file\n    Check: exists absent.txt\n[ ] 1.2 Remaining\n";
    let end_done = agent_core::state::RunEnd::Reported {
        outcome: agent_core::status::RunOutcome::Done,
    };
    for (label, state, task_num) in [
        ("solo", solo_state(), 1_u32),
        ("coordinator", team_done.clone(), 1_u32),
        ("member", team_done, 2_u32),
    ] {
        let daemon = with_bounces(&state, 2);
        let dir = daemon.scenario(task_num, "done");
        std::fs::create_dir_all(dir.join(".agent")).unwrap();
        std::fs::write(dir.join(".agent/plan.md"), combined_plan).unwrap();

        let (mut owner, _sinks) = daemon.bare_owner().await;
        let t = task(task_num);
        let located = owner.locate(&t).unwrap();
        let (_, held) = owner
            .plan_at_end(
                &t,
                &located,
                &end_done,
                crate::daemon::settle::Settled::Status(TaskStatus::Done),
            )
            .await
            .unwrap();
        assert_eq!(held, super::PlanHeld::Yes, "{label} must be held on mismatch");
        let kept = owner.parts.state.find_task(&t).unwrap().member.plan().unwrap();
        assert_eq!(kept.sent_back(), 1, "{label} must count 1 bounce");
        assert!(
            matches!(kept.pending(), Some(PlanReason::FaultAndMismatch { .. })),
            "{label} must record FaultAndMismatch, got {:?}",
            kept.pending()
        );
    }

    for (scenario, expected_status) in [("sleep", TaskStatus::Waiting), ("fail-tool", TaskStatus::Failed)] {
        let mut daemon = with_bounces(&solo_state(), 2);
        let dir = daemon.scenario(1, scenario);
        std::fs::create_dir_all(dir.join(".agent")).unwrap();
        std::fs::write(dir.join(".agent/plan.md"), MISSING_FILE_PLAN).unwrap();
        daemon.start().await;
        let settled_state = daemon.status_is(1, expected_status).await;
        daemon.stop().await.unwrap();

        // A soloist that fails after a tool call is started once more in a new session before its task fails.
        let runs = if scenario == "fail-tool" { 2 } else { 1 };
        let m = settled_state.find_task(&task(1)).unwrap().member;
        assert_eq!((m.runs().len(), m.plan().unwrap().sent_back()), (runs, 0), "{scenario}");
        assert_eq!(
            judgement_of(&daemon, "1.1").state,
            agent_core::plan::judge::JudgementState::Mismatch
        );
    }

    let gate_plan = "Finish it.\n\n1. Work\n[x] 1.1 Gate step\n    Check: make gate\n[ ] 1.2 Next step\n";
    let mut daemon = with_bounces(&solo_state(), 1);
    let dir = daemon.scenario(1, "sleep");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(dir.join(".agent/plan.md"), gate_plan).unwrap();
    daemon.start().await;
    let mut waiting_state = daemon.status_is(1, TaskStatus::Waiting).await;
    daemon.stop().await.unwrap();

    let (_, mut m) = waiting_state.find_task_mut(&task(1)).unwrap();
    m.send_back(PlanReason::Unfinished {
        steps: vec!["1.2".parse().unwrap()],
    });
    m.transition(TaskStatus::Queued).unwrap();
    std::fs::write(daemon.home.state_file(), waiting_state.to_json().unwrap()).unwrap();
    daemon.scenario(1, "done");

    daemon.start().await;
    let _at_questions = daemon.status_is(1, TaskStatus::Questions).await;
    let first_after_restart = daemon.recorded(1, ".fake-args");
    assert_eq!(first_after_restart.matches("## Step 1.1 check was refused").count(), 1);

    daemon.ask(answer(1, 1, &[(1, "b")])).await.unwrap();
    let _at_questions_again = daemon
        .state_where("task 1 third run to reach questions", |s| {
            s.find_task(&task(1))
                .is_some_and(|f| f.member.runs().len() == 3 && f.member.status() == TaskStatus::Questions)
        })
        .await;
    daemon.stop().await.unwrap();
    let second_after_restart = daemon.recorded(1, ".fake-args");
    assert_eq!(second_after_restart.matches("## Step 1.1 check was refused").count(), 0);
}

#[tokio::test]
async fn legacy_member_and_roles_deliver_refused_gate_and_plain_mismatch_end_to_end() {
    // 1. Legacy member (Member::without_plan) with `Check: make gate`, ends SLEEPING, restarts, and queues next run.
    let mut legacy_state = State::new();
    let legacy_crew = Crew::solo(Member::without_plan(task(1), normal("claude-1"))).unwrap();
    legacy_state
        .insert_team(Team::new(
            team_id(0),
            repo(),
            at(0),
            MergeMode::Autopilot,
            TaskListText::new(LIST.to_owned()).unwrap(),
            legacy_crew,
        ))
        .unwrap();
    let mut daemon = with_bounces(&legacy_state, 2);
    let dir = daemon.scenario(1, "sleep");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(
        dir.join(".agent/plan.md"),
        "Finish it.\n\n1. Work\n[x] 1.1 Gate step\n    Check: make gate\n",
    )
    .unwrap();
    daemon.start().await;
    let mut waiting = daemon.status_is(1, TaskStatus::Waiting).await;
    daemon.stop().await.unwrap();

    waiting
        .find_task_mut(&task(1))
        .unwrap()
        .1
        .transition(TaskStatus::Queued)
        .unwrap();
    std::fs::write(daemon.home.state_file(), waiting.to_json().unwrap()).unwrap();
    daemon.scenario(1, "done-with-committed-inputs");
    daemon.start().await;
    let settled = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();
    let legacy_prompt = daemon.recorded(1, ".fake-args");
    assert_eq!(
        legacy_prompt.matches("## Step 1.1 check was refused").count(),
        1,
        "legacy member must receive refused gate notice once: {legacy_prompt}"
    );
    assert_eq!(settled.find_task(&task(1)).unwrap().member.plan(), None);

    // 2. End-to-end daemon.start() plain mismatch bounce and repair for both coordinator (task 1) and member (task 2).
    for (active_task, inactive_task, settled_status) in
        [(1_u32, 2_u32, TaskStatus::Done), (2_u32, 1_u32, TaskStatus::Waiting)]
    {
        let mut team_done = super::super::fixture::pair_state();
        {
            let (_, mut other) = team_done.find_task_mut(&task(inactive_task)).unwrap();
            other.transition(TaskStatus::Running).unwrap();
            other.transition(TaskStatus::Stopped).unwrap();
        }
        let mut role_daemon = with_bounces(&team_done, 1);
        let role_dir = role_daemon.scenario(active_task, "done-on-resume-after-with-committed-inputs absent.txt");
        std::fs::create_dir_all(role_dir.join(".agent")).unwrap();
        std::fs::write(
            role_dir.join(".agent/plan.md"),
            MISSING_FILE_PLAN.replace("    Check:", "    For: R1\n    Check:"),
        )
        .unwrap();
        role_daemon.start().await;
        role_daemon
            .state_where("1 send-back of the active role", |s| {
                s.find_task(&task(active_task))
                    .and_then(|f| f.member.plan().map(|k| k.sent_back() == 1))
                    .unwrap_or(false)
            })
            .await;
        std::fs::write(role_dir.join("absent.txt"), "repaired").unwrap();
        let role_settled = role_daemon.status_is(active_task, settled_status).await;
        role_daemon.stop().await.unwrap();
        let role_prompt = role_daemon.recorded(active_task, ".fake-args");
        assert!(
            role_prompt.contains("the check of step 1.1 (`exists absent.txt`) failed"),
            "{role_prompt}"
        );
        assert_eq!(
            role_settled
                .find_task(&task(active_task))
                .unwrap()
                .member
                .plan()
                .unwrap()
                .sent_back(),
            1
        );
    }
}

#[tokio::test]
async fn aborted_unpolled_run_preserves_refused_gate_across_restart_and_missing_output_is_reported() {
    let mut daemon = with_bounces(&solo_state(), 1);
    let dir = daemon.scenario(1, "done");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(dir.join(".agent/plan.md"), FINISHED).unwrap();

    let mut initial = daemon.state();
    initial
        .find_task_mut(&task(1))
        .unwrap()
        .1
        .add_plan_refused_gate("1.1".parse().unwrap(), "make gate".to_owned());
    std::fs::write(daemon.home.state_file(), initial.to_json().unwrap()).unwrap();

    {
        let (mut owner, _sinks) = daemon.bare_owner().await;
        owner.start(task(1)).await.unwrap();
        owner.runs.abort_all();
    }

    daemon.start().await;
    let settled = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();
    let prompt = daemon.recorded(1, ".fake-args");
    assert_eq!(
        prompt.matches("## Step 1.1 check was refused").count(),
        1,
        "recovered run after aborted unpolled engine task must receive refused gate notice once: {prompt}"
    );
    assert_eq!(
        settled.find_task(&task(1)).unwrap().member.plan_refused_gate(),
        &[],
        "refused gate notice must be cleared once the recovered run finishes"
    );

    let parsed = agent_core::plan::parse_plan("Finish.\n\n1. Work\n[x] 1.1 Run cmd\n    Check: cargo test\n").unwrap();
    let run_id: agent_core::ids::RunId = "run-20261122-060000-abcd".parse().unwrap();
    let mut judgements = std::collections::HashMap::new();
    judgements.insert(
        "1.1".parse().unwrap(),
        agent_runtime::history::JudgementRecord {
            task: task(1),
            team: team_id(0),
            run: Some(run_id.clone()),
            at: at(10),
            step: "1.1".parse().unwrap(),
            check: Some("cargo test".to_owned()),
            state: agent_core::plan::judge::JudgementState::Mismatch,
            reason: Some("exit status 1".to_owned()),
            output_path: Some("checks/run-20261122-060000-abcd/1.1.log".to_owned()),
            duration_ms: 15,
        },
    );
    let reason = super::first_mismatch(&daemon.home.task_dir(&task(1)), &parsed, &judgements, Some(&run_id))
        .await
        .expect("mismatch reason when output file is missing");
    let (owner, _sinks) = daemon.bare_owner().await;
    let rendered = super::correction(&owner.parts.texts, &reason).unwrap();
    assert!(
        rendered.contains("cannot read the check output"),
        "missing output file must be reported in correction tail: {rendered}"
    );
}

#[tokio::test]
async fn pre_judging_task_with_plan_keeping_is_judged_and_never_sent_back_for_mismatch() {
    use agent_core::plan::judge::JudgementState;
    use agent_runtime::history::Reader;

    let mut pre_judging_state = State::new();
    let crew = Crew::solo(Member::before_judging(task(1), normal("claude-1"))).unwrap();
    pre_judging_state
        .insert_team(Team::new(
            team_id(0),
            repo(),
            at(0),
            MergeMode::Autopilot,
            TaskListText::new(LIST.to_owned()).unwrap(),
            crew,
        ))
        .unwrap();
    let json = pre_judging_state.to_json().unwrap();
    let reloaded = State::from_json(&json).unwrap();
    assert!(
        reloaded
            .find_task(&task(1))
            .unwrap()
            .member
            .plan()
            .is_some_and(|k| !k.judging()),
        "pre-judging task must keep a PlanKeeping without the judging marker"
    );

    let mut daemon = with_bounces(&reloaded, 3);
    let dir = daemon.scenario(1, "done");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(dir.join(".agent/plan.md"), MISSING_FILE_PLAN).unwrap();

    daemon.start().await;
    let settled = daemon
        .state_where("pre-judging run 1 settled", |s| {
            s.find_task(&task(1)).is_some_and(|f| {
                f.member.runs().first().is_some_and(|r| !r.is_running())
                    && f.member.status() != TaskStatus::Running
                    && f.member.plan_running_check().is_none()
            })
        })
        .await;
    daemon.stop().await.unwrap();

    let member = settled.find_task(&task(1)).unwrap().member;
    let keeping = member.plan().expect("pre-judging task keeps its plan record");
    assert!(!keeping.judging());
    assert_eq!(
        keeping.sent_back(),
        0,
        "pre-judging task with PlanKeeping must not be sent back for a step mismatch"
    );
    assert_eq!(member.status(), TaskStatus::Done);
    assert_eq!(member.runs().len(), 1);

    let reader = Reader::open(&daemon.home.history_file()).unwrap();
    let judgements = reader.latest_judgements(&task(1)).unwrap();
    assert_eq!(
        judgements[&ItemId::from_str("1.1").unwrap()].state,
        JudgementState::Mismatch
    );
}

// ---- the plan belongs to the item ---------------------------------------------------------------------------------

/// The first plan of item 1.1: steps 1.1 to 1.2, as an agent keeps them.
const PLAN_OF_FIRST_ITEM: &str = "Do it.\n\n1. Work\n[x] 1.1 Find it\n[x] 1.2 Fix it\n";

/// A team of a coordinator (task 1) and a member (task 2) whose task listed `before` as the rounds of its first run,
/// then `now` as those of its second; round 1 is of item 1.1 and round 2 of item 1.2, and `now` has `second_run`
/// begun. Round `n` is `round-20261111-15300n-test`.
fn member_of_two_runs(before: &[u32], now: &[u32]) -> State {
    let round = |n: u32| -> agent_core::ids::RoundId { format!("round-20261111-15300{n}-test").parse().unwrap() };
    let mut team = Team::new(
        team_id(0),
        repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new(LIST.to_owned()).unwrap(),
        Crew::team(agent_core::state::TeamMembers {
            coordinator: Member::new(task(1), normal("lead")),
            members: vec![Member::new(task(2), normal("claude-1"))],
            workers: vec![],
        })
        .unwrap(),
    );
    team.open_round(round(1), Some("1.1".parse().unwrap()), at(1)).unwrap();
    team.open_round(round(2), Some("1.2".parse().unwrap()), at(2)).unwrap();
    team.begin_run(
        &task(2),
        agent_core::state::NewRun {
            id: crate::fixtures::run(1),
            at: at(3),
            session: None,
            rounds: before.iter().map(|&n| round(n)).collect(),
        },
    )
    .unwrap();
    {
        let (_, mut member) = team.find_mut(&task(2)).unwrap();
        member
            .end_run(at(4), agent_core::state::RunEnd::NoStatus { exit_code: Some(0) })
            .unwrap();
    }
    team.begin_run(
        &task(2),
        agent_core::state::NewRun {
            id: crate::fixtures::run(2),
            at: at(5),
            session: None,
            rounds: now.iter().map(|&n| round(n)).collect(),
        },
    )
    .unwrap();
    let mut state = State::new();
    state.insert_team(team).unwrap();
    state
}

/// Writes into the history of `daemon` the team of `member_of_two_runs`, its two rounds and the run `n` of task 2, which
/// worked for round `round`, so that a plan version can be kept for the run.
fn keep_run_of_task_2(daemon: &Daemon, n: u32, round: u32) {
    use agent_core::history::{
        AgentIdentity, HowChosen, ItemText, PlanEntry, Record, RoundOpening, RoundSubject, RunStart, RunWhy, TeamStart,
    };
    use agent_runtime::history::Store;
    let round_id = |n: u32| -> agent_core::ids::RoundId { format!("round-20261111-15300{n}-test").parse().unwrap() };
    let item_of = |n: u32| ItemText {
        item: format!("1.{n}").parse().unwrap(),
        title: "An item".to_owned(),
        description: "Do it.".to_owned(),
        expected_result: None,
        checks: None,
    };
    let mut records = vec![Record::Team(Box::new(TeamStart {
        team: team_id(0),
        at: at(0),
        repo: "demo".to_owned(),
        base_branch: "main".parse().unwrap(),
        merge: MergeMode::Autopilot,
        task_list: "Build.\n".to_owned(),
        plan: vec![PlanEntry {
            agent: "claude-1".parse().unwrap(),
            position: std::num::NonZeroU32::new(1).unwrap(),
            role: agent_core::kinds::Role::Member,
            how: HowChosen::Named,
        }],
    }))];
    for n in [1, 2] {
        records.push(Record::Round(Box::new(RoundOpening {
            round: round_id(n),
            team: team_id(0),
            at: at(n),
            subject: RoundSubject::Item(item_of(n)),
        })));
    }
    records.push(Record::Run(Box::new(RunStart {
        run: crate::fixtures::run(n),
        team: team_id(0),
        task: task(2),
        at: at(10 + n),
        agent: AgentIdentity {
            name: "claude-1".to_owned(),
            tier: agent_core::kinds::Tier::Normal,
            cli: agent_core::kinds::CliKind::Claude,
            model: None,
        },
        role: agent_core::kinds::Role::Member,
        rounds: vec![round_id(round)],
        why: RunWhy::FirstRun,
        prompt: "Work.".to_owned(),
        worktree: "/work/tree".parse().unwrap(),
        branch: "agents/claude-1/1".parse().unwrap(),
        session: None,
    })));
    let mut db = agent_runtime::history::HistoryDb::open(
        &daemon.home.history_file(),
        agent_core::history::MaxTextBytes::default(),
    )
    .unwrap();
    db.write(&records).unwrap();
}

/// Keeps `text` as the plan version of task 2, written by run 1 (none: by no run), in the history of `daemon`, whose
/// run 1 worked for round 1.
fn keep_plan_of_task_2(daemon: &Daemon, by_run: bool, text: &str) {
    use agent_runtime::history::Store;
    keep_run_of_task_2(daemon, 1, 1);
    let mut db = agent_runtime::history::HistoryDb::open(
        &daemon.home.history_file(),
        agent_core::history::MaxTextBytes::default(),
    )
    .unwrap();
    db.write_plans(&[agent_runtime::history::PlanRecord {
        task: task(2),
        team: team_id(0),
        run: by_run.then(|| crate::fixtures::run(1)),
        at: agent_core::state::Timestamp::now(&daemon.clock).unwrap(),
        read: agent_runtime::history::PlanRead::Version { text: text.to_owned() },
    }])
    .unwrap();
}

#[tokio::test]
async fn the_plan_of_the_item_before_is_not_an_earlier_plan_of_the_next_item() {
    let daemon = Daemon::new(&member_of_two_runs(&[1], &[2]), None);
    keep_plan_of_task_2(&daemon, true, PLAN_OF_FIRST_ITEM);
    let (owner, _sinks) = daemon.bare_owner().await;

    let (earlier, by_run) = owner.earlier_plans(&task(2), Some(&crate::fixtures::run(2))).await;

    assert_eq!(earlier, Vec::new());
    assert!(by_run.contains_key(&crate::fixtures::run(1)));
}

#[tokio::test]
async fn the_plan_of_the_same_item_stays_an_earlier_plan() {
    let daemon = Daemon::new(&member_of_two_runs(&[1], &[1]), None);
    keep_plan_of_task_2(&daemon, true, PLAN_OF_FIRST_ITEM);
    let (owner, _sinks) = daemon.bare_owner().await;

    let (earlier, _) = owner.earlier_plans(&task(2), Some(&crate::fixtures::run(2))).await;

    assert_eq!(earlier.len(), 1);
}

#[tokio::test]
async fn the_plan_of_a_coordinator_whose_rounds_grow_stays_an_earlier_plan() {
    let daemon = Daemon::new(&member_of_two_runs(&[1], &[1, 2]), None);
    keep_plan_of_task_2(&daemon, true, PLAN_OF_FIRST_ITEM);
    let (owner, _sinks) = daemon.bare_owner().await;

    let (earlier, _) = owner.earlier_plans(&task(2), Some(&crate::fixtures::run(2))).await;

    assert_eq!(earlier.len(), 1);
}

#[tokio::test]
async fn a_plan_of_no_run_stays_an_earlier_plan_of_the_next_item() {
    let daemon = Daemon::new(&member_of_two_runs(&[1], &[2]), None);
    keep_plan_of_task_2(&daemon, false, PLAN_OF_FIRST_ITEM);
    let (owner, _sinks) = daemon.bare_owner().await;

    let (earlier, _) = owner.earlier_plans(&task(2), Some(&crate::fixtures::run(2))).await;

    assert_eq!(earlier.len(), 1);
}

#[tokio::test]
async fn the_plan_of_the_item_before_stays_in_the_history() {
    let daemon = Daemon::new(&member_of_two_runs(&[1], &[2]), None);
    keep_plan_of_task_2(&daemon, true, PLAN_OF_FIRST_ITEM);
    let (owner, _sinks) = daemon.bare_owner().await;

    let (earlier, _) = owner.earlier_plans(&task(2), Some(&crate::fixtures::run(2))).await;

    let kept = agent_runtime::history::Reader::open(&daemon.home.history_file())
        .unwrap()
        .plan_versions(&task(2))
        .unwrap();
    assert_eq!((earlier.len(), kept.len()), (0, 1));
}

/// The plan of item 1.1 as a member keeps it when it is done: three steps.
const WHOLE_FIRST_PLAN: &str = "Do it.\n\n1. Work\n[x] 1.1 Find it\n[x] 1.2 Fix it\n[x] 1.3 Test it\n";

/// The plan a member writes for item 1.2: its own steps, none of the first plan's.
const PLAN_OF_SECOND_ITEM: &str =
    "Do that.\n\n1. Other work\n[x] 1.1 Read it\n    For: R1\n[x] 1.2 Write it\n    For: R1\n";

/// The round `n` of [`member_of_two_runs`]: round 1 is of item 1.1, round 2 of item 1.2.
fn round_n(n: u32) -> agent_core::ids::RoundId {
    format!("round-20261111-15300{n}-test").parse().unwrap()
}

/// What the member's plan keeping went through in item 1.1 before its next item.
#[derive(Clone, Copy)]
enum SpentBefore {
    /// Nothing.
    Nothing,
    /// Three send-backs, the limit of the configuration of these tests.
    SendBacks,
    /// The human said "go on": the plan is released.
    Released,
    /// A send-back whose correction no run has been given yet, and a refused gate check that waits for a run.
    Pending,
}

/// Records for the member (task 2) the run `n`, which worked for round `round` and has ended.
fn run_of_member(team: &mut Team, n: u32, round: u32) {
    team.begin_run(
        &task(2),
        agent_core::state::NewRun {
            id: crate::fixtures::run(n),
            at: at(10 + n),
            session: None,
            rounds: vec![round_n(round)],
        },
    )
    .unwrap();
    let (_, mut member) = team.find_mut(&task(2)).unwrap();
    member
        .end_run(at(20 + n), agent_core::state::RunEnd::NoStatus { exit_code: Some(0) })
        .unwrap();
}

/// A team with a lead (task 1) and one member (task 2), no round yet.
fn team_of_a_member() -> Team {
    Team::new(
        team_id(0),
        repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new(LIST.to_owned()).unwrap(),
        Crew::team(agent_core::state::TeamMembers {
            coordinator: Member::new(task(1), normal("lead")),
            members: vec![Member::new(task(2), normal("claude-1"))],
            workers: vec![],
        })
        .unwrap(),
    )
}

/// A state whose member (task 2) worked for the first part of the split item 1.1 in run 1, which has ended, and has the
/// second part now, whose round 2 is open: the next run is the first of that part.
fn member_with_next_part() -> State {
    let mut team = team_of_a_member();
    let item = "1.1".parse().unwrap();
    team.open_round(round_n(1), Some(item), at(1)).unwrap();
    team.advance_item(
        item,
        agent_core::state::ItemPhase::InProgress {
            assignee: "claude-1".parse().unwrap(),
            branch: "agents/claude-1/task-20261111-153002-k3x9-1.1".parse().unwrap(),
        },
    )
    .unwrap();
    team.activate_split(
        agent_core::state::split::SplitPlan::new(
            item,
            ["First", "Second"]
                .into_iter()
                .map(|title| agent_core::state::split::PartDefinition {
                    title: title.into(),
                    delivers: "A useful document".into(),
                    checks: "Read it".into(),
                    depends_on: Vec::new(),
                })
                .collect(),
        )
        .unwrap(),
    )
    .unwrap();
    run_of_member(&mut team, 1, 1);
    let approval = agent_core::state::Review {
        reviewer: "opus".parse().unwrap(),
        task: task(3),
        requested_at: at(2),
        outcome: agent_core::state::ReviewOutcome::Submitted {
            verdict: agent_core::status::ReviewVerdict::Approve,
            at: at(2),
        },
    };
    team.advance_item(
        item,
        agent_core::state::ItemPhase::InReview {
            pr: crate::fixtures::pr(99),
            reviews: vec![approval.clone()],
        },
    )
    .unwrap();
    team.advance_item(
        item,
        agent_core::state::ItemPhase::Approved {
            pr: crate::fixtures::pr(99),
            reviews: vec![approval],
        },
    )
    .unwrap();
    team.advance_item(
        item,
        agent_core::state::ItemPhase::Done {
            completion: agent_core::state::Completion::Merged {
                pr: crate::fixtures::pr(99),
                at: at(3),
                merged_head: None,
                merge_commit: None,
            },
        },
    )
    .unwrap();
    team.close_round(&round_n(1), at(4), agent_core::state::RoundEnd::Merged)
        .unwrap();
    team.open_round(round_n(2), Some(item), at(5)).unwrap();
    team.advance_item(
        item,
        agent_core::state::ItemPhase::InProgress {
            assignee: "claude-1".parse().unwrap(),
            branch: "agents/claude-1/task-20261111-153002-k3x9-1.1".parse().unwrap(),
        },
    )
    .unwrap();
    let mut state = State::new();
    state.insert_team(team).unwrap();
    state
}

/// A team whose member (task 2) worked for round 1 (item 1.1) in run 1, which has ended, having `spent` its plan
/// keeping there, and has item 1.2 now, whose round 2 is open. With `in_item` the member has also had a run 2 for item
/// 1.2, which has ended: its next run goes on with that item; without it the next run is the first of the item.
fn member_with_next_item(spent: SpentBefore, in_item: bool) -> State {
    let mut team = team_of_a_member();
    team.open_round(round_n(1), Some("1.1".parse().unwrap()), at(1))
        .unwrap();
    team.open_round(round_n(2), Some("1.2".parse().unwrap()), at(2))
        .unwrap();
    run_of_member(&mut team, 1, 1);
    {
        let (_, mut member) = team.find_mut(&task(2)).unwrap();
        match spent {
            SpentBefore::Nothing => {}
            SpentBefore::SendBacks => {
                for _ in 0..3 {
                    member.send_back(PlanReason::Unfinished {
                        steps: vec!["1.1".parse().unwrap()],
                    });
                }
            }
            SpentBefore::Pending => {
                member.send_back(PlanReason::Unfinished {
                    steps: vec!["1.1".parse().unwrap()],
                });
                member.add_plan_refused_gate("1.1".parse().unwrap(), "make gate".to_owned());
            }
            SpentBefore::Released => {
                for _ in 0..3 {
                    member.send_back(PlanReason::Unfinished {
                        steps: vec!["1.1".parse().unwrap()],
                    });
                }
                member.release_plan();
            }
        }
    }
    // The item before is over: a run goes on only with the rounds that are still open.
    team.close_round(&round_n(1), at(4), agent_core::state::RoundEnd::Abandoned)
        .unwrap();
    team.advance_item(
        "1.2".parse().unwrap(),
        agent_core::state::ItemPhase::InProgress {
            assignee: "claude-1".parse().unwrap(),
            branch: "agents/claude-1/task-20261111-153002-k3x9-1.2".parse().unwrap(),
        },
    )
    .unwrap();
    if in_item {
        run_of_member(&mut team, 2, 2);
    }
    let mut state = State::new();
    state.insert_team(team).unwrap();
    state
}

/// Keeps `text` as the plan version of task 2 that run `n` wrote, in the history of `daemon`, which has the team and
/// the rounds already (see [`keep_plan_of_task_2`]); the run is written first, for round `round`.
fn keep_later_plan_of_task_2(daemon: &Daemon, n: u32, round: u32, text: &str) {
    use agent_core::history::{AgentIdentity, Record, RunStart, RunWhy};
    use agent_runtime::history::Store;
    let mut db = agent_runtime::history::HistoryDb::open(
        &daemon.home.history_file(),
        agent_core::history::MaxTextBytes::default(),
    )
    .unwrap();
    db.write(&[Record::Run(Box::new(RunStart {
        run: crate::fixtures::run(n),
        team: team_id(0),
        task: task(2),
        at: at(10 + n),
        agent: AgentIdentity {
            name: "claude-1".to_owned(),
            tier: agent_core::kinds::Tier::Normal,
            cli: agent_core::kinds::CliKind::Claude,
            model: None,
        },
        role: agent_core::kinds::Role::Member,
        rounds: vec![round_n(round)],
        why: RunWhy::FirstRun,
        prompt: "Work.".to_owned(),
        worktree: "/work/tree".parse().unwrap(),
        branch: "agents/claude-1/1".parse().unwrap(),
        session: None,
    }))])
    .unwrap();
    db.write_plans(&[agent_runtime::history::PlanRecord {
        task: task(2),
        team: team_id(0),
        run: Some(crate::fixtures::run(n)),
        at: agent_core::state::Timestamp::now(&daemon.clock).unwrap(),
        read: agent_runtime::history::PlanRead::Version { text: text.to_owned() },
    }])
    .unwrap();
}

/// The plan of item 1.2 as its first run kept it: three steps.
const FIRST_PLAN_OF_SECOND_ITEM: &str = "Do that.\n\n1. Other work\n[x] 1.1 Read it\n    For: R1\n[x] 1.2 Write it\n    For: R1\n2. More work\n[x] 2.1 Check it\n    For: R1\n";

/// A daemon holding runs to their plan `bounces` times, whose member (task 2) kept `WHOLE_FIRST_PLAN` for item 1.1 (and,
/// with `in_item`, `FIRST_PLAN_OF_SECOND_ITEM` for item 1.2), and whose fake agent ends its next run with `DONE`,
/// having written `plan`; not started.
fn daemon_of_member_in_next_item(spent: SpentBefore, in_item: bool, plan: &str) -> Daemon {
    let daemon = with_bounces(&member_with_next_item(spent, in_item), 3);
    keep_plan_of_task_2(&daemon, true, WHOLE_FIRST_PLAN);
    if in_item {
        keep_later_plan_of_task_2(&daemon, 2, 2, FIRST_PLAN_OF_SECOND_ITEM);
    }
    let dir = daemon.scenario(2, "done");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(dir.join(".agent/plan.md"), plan).unwrap();
    daemon
}

/// Starts `daemon` and returns the state when the member's run for its item has ended and been judged.
async fn judged_run_of_member(daemon: &mut Daemon, runs: usize) -> State {
    daemon.start().await;
    let state = daemon
        .state_where("the run of the member is judged", |state| {
            state.find_task(&task(2)).is_some_and(|found| {
                found.member.runs().len() > runs
                    && found.member.current_run().is_none_or(|run| !run.is_running())
                    && found.member.status() != TaskStatus::Running
            })
        })
        .await;
    daemon.stop().await.unwrap();
    state
}

/// Starts `daemon` and returns the state when the member (which had `runs` runs) was sent back for its plan and its next
/// run has ended.
async fn sent_back_member(daemon: &mut Daemon, runs: usize) -> State {
    daemon.start().await;
    let state = daemon
        .state_where("the member is sent back", |state| {
            state.find_task(&task(2)).is_some_and(|found| {
                found.member.runs().len() > runs + 1
                    && found.member.current_run().is_none_or(|run| !run.is_running())
                    && found.member.plan().is_some_and(|keeping| keeping.sent_back() >= 1)
            })
        })
        .await;
    daemon.stop().await.unwrap();
    state
}

/// The plan of item 1.2 without its step 2.1.
const PLAN_WITHOUT_STEP: &str =
    "Do that.\n\n1. Other work\n[x] 1.1 Read it\n    For: R1\n[x] 1.2 Write it\n    For: R1\n";

#[tokio::test]
async fn the_first_plan_of_a_members_next_item_is_accepted() {
    let mut daemon = daemon_of_member_in_next_item(SpentBefore::Nothing, false, PLAN_OF_SECOND_ITEM);

    let state = judged_run_of_member(&mut daemon, 1).await;

    let member = state.find_task(&task(2)).unwrap().member;
    assert_eq!((member.status(), member.questions().len()), (TaskStatus::Waiting, 0));
    assert_eq!(
        member.plan().map(|keeping| (keeping.sent_back(), keeping.pending())),
        Some((0, None))
    );
}

#[tokio::test]
async fn the_next_part_of_a_split_starts_a_new_plan() {
    let daemon = with_bounces(&member_with_next_part(), 3);
    keep_plan_of_task_2(&daemon, true, WHOLE_FIRST_PLAN);
    let dir = daemon.scenario(2, "done");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(dir.join(".agent/plan.md"), PLAN_OF_SECOND_ITEM).unwrap();
    let mut daemon = daemon;

    let state = judged_run_of_member(&mut daemon, 1).await;

    let member = state.find_task(&task(2)).unwrap().member;
    assert_eq!((member.status(), member.questions().len()), (TaskStatus::Waiting, 0));
    assert_eq!(member.plan().map(PlanKeeping::sent_back), Some(0));
}

#[tokio::test]
async fn a_step_lost_inside_the_next_item_is_still_sent_back() {
    let mut daemon = daemon_of_member_in_next_item(SpentBefore::Nothing, true, PLAN_WITHOUT_STEP);

    let state = sent_back_member(&mut daemon, 2).await;

    let member = state.find_task(&task(2)).unwrap().member;
    assert_eq!(member.questions().len(), 0);
    let told = daemon.recorded(2, ".fake-args");
    assert!(told.contains("## Your plan lost a step"), "{told}");
    assert!(told.contains("2.1"), "{told}");
}

#[tokio::test]
async fn send_backs_spent_in_one_item_do_not_shorten_the_next() {
    let mut daemon = daemon_of_member_in_next_item(SpentBefore::SendBacks, true, PLAN_WITHOUT_STEP);

    let state = sent_back_member(&mut daemon, 2).await;

    let member = state.find_task(&task(2)).unwrap().member;
    assert_eq!(member.questions().len(), 0);
    assert_eq!(member.plan().map(PlanKeeping::stage), Some(PlanStage::Open));
}

#[tokio::test]
async fn go_on_given_in_one_item_does_not_silence_the_next() {
    let mut daemon = daemon_of_member_in_next_item(SpentBefore::Released, true, PLAN_WITHOUT_STEP);

    let state = sent_back_member(&mut daemon, 2).await;

    let member = state.find_task(&task(2)).unwrap().member;
    assert_eq!(member.plan().map(PlanKeeping::stage), Some(PlanStage::Open));
}

#[tokio::test]
async fn a_fix_pass_of_the_same_item_keeps_comparing_with_its_plan() {
    let mut daemon = daemon_of_member_in_next_item(SpentBefore::Nothing, true, PLAN_WITHOUT_STEP);

    sent_back_member(&mut daemon, 2).await;

    let told = daemon.recorded(2, ".fake-args");
    assert!(told.contains("## Your plan lost a step"), "{told}");
}

#[tokio::test]
async fn the_first_prompt_of_the_next_item_carries_no_correction_of_the_item_before() {
    let mut daemon = daemon_of_member_in_next_item(SpentBefore::Pending, false, PLAN_OF_SECOND_ITEM);

    judged_run_of_member(&mut daemon, 1).await;

    let told = daemon.recorded(2, ".fake-args");
    assert!(told.contains("The plan of your previous item is closed"), "{told}");
    assert!(!told.contains("## Your plan is not finished"), "{told}");
    assert!(!told.contains("check was refused"), "{told}");
}

#[tokio::test]
async fn a_plan_the_next_item_holds_unchanged_from_the_item_before_is_not_an_earlier_plan() {
    let mut state = member_with_next_item(SpentBefore::Nothing, true);
    state
        .team_mut(&team_id(0))
        .unwrap()
        .begin_run(
            &task(2),
            agent_core::state::NewRun {
                id: crate::fixtures::run(3),
                at: at(13),
                session: None,
                rounds: vec![round_n(2)],
            },
        )
        .unwrap();
    let daemon = Daemon::new(&state, None);
    // Run 1 (item 1.1) kept the text; run 2 (item 1.2) read it again, which the history does not keep twice: the text
    // is the plan of item 1.1, left over, as nothing tells a run that rewrote it identically from one that never did.
    keep_plan_of_task_2(&daemon, true, WHOLE_FIRST_PLAN);
    keep_later_plan_of_task_2(&daemon, 2, 2, WHOLE_FIRST_PLAN);
    let (owner, _sinks) = daemon.bare_owner().await;

    let (earlier, _) = owner.earlier_plans(&task(2), Some(&crate::fixtures::run(3))).await;

    assert_eq!(earlier.len(), 0);
}

/// A daemon like [`daemon_of_member_in_next_item`] whose member has also been answered the question about its plan in
/// item 1.1: the answers (the word `zebra-marker`) wait for its next run. With `in_item` the member's next run goes on
/// with item 1.2.
fn daemon_with_plan_answers(in_item: bool, plan: &str) -> Daemon {
    let mut state = member_with_next_item(SpentBefore::Nothing, in_item);
    let daemon = with_bounces(&state, 3);
    keep_plan_of_task_2(&daemon, true, WHOLE_FIRST_PLAN);
    if in_item {
        keep_later_plan_of_task_2(&daemon, 2, 2, FIRST_PLAN_OF_SECOND_ITEM);
    }
    let file = daemon.questions_file(2, 1);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(
        &file,
        "# Questions — x\n\n## 1. Go on?\na) go on as it is\nb) send it back once more\n\n**Recommended:** a) — x\n\n**Verdict:** zebra-marker\n",
    )
    .unwrap();
    {
        let (_, mut member) = state.find_task_mut(&task(2)).unwrap();
        member
            .ask_question(Question::new(
                n(1),
                AbsolutePath::from_str(file.to_str().unwrap()).unwrap(),
                at(5),
            ))
            .unwrap();
        member
            .answer_question(n(1), at(6), agent_core::state::AnsweredVia::Command, None)
            .unwrap();
        member.plan_answered(n(1));
    }
    std::fs::write(daemon.home.state_file(), state.to_json().unwrap()).unwrap();
    let dir = daemon.scenario(2, "done");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(dir.join(".agent/plan.md"), plan).unwrap();
    daemon
}

#[tokio::test]
async fn the_first_prompt_of_the_next_item_carries_no_answers_about_the_plan_of_the_item_before() {
    let mut daemon = daemon_with_plan_answers(false, PLAN_OF_SECOND_ITEM);

    judged_run_of_member(&mut daemon, 1).await;

    let told = daemon.recorded(2, ".fake-args");
    assert!(told.contains("The plan of your previous item is closed"), "{told}");
    assert!(!told.contains("zebra-marker"), "{told}");
}

#[tokio::test]
async fn a_run_of_the_same_item_is_given_the_answers_about_its_plan() {
    let mut daemon = daemon_with_plan_answers(true, FIRST_PLAN_OF_SECOND_ITEM);

    judged_run_of_member(&mut daemon, 2).await;

    let told = daemon.recorded(2, ".fake-args");
    assert!(!told.contains("The plan of your previous item is closed"), "{told}");
    assert!(told.contains("zebra-marker"), "{told}");
}

#[tokio::test]
async fn a_plan_the_next_item_never_rewrote_is_not_a_plan_of_that_item() {
    // Run 2 (item 1.2) ended before it rewrote `.agent/plan.md`: the history read the plan of item 1.1 again and kept
    // no second row for it. Run 3 writes the first real plan of item 1.2, which must not be compared with it.
    let daemon = with_bounces(&member_with_next_item(SpentBefore::Nothing, true), 3);
    keep_plan_of_task_2(&daemon, true, WHOLE_FIRST_PLAN);
    keep_later_plan_of_task_2(&daemon, 2, 2, WHOLE_FIRST_PLAN);
    let dir = daemon.scenario(2, "done");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(dir.join(".agent/plan.md"), PLAN_OF_SECOND_ITEM).unwrap();
    let mut daemon = daemon;

    let state = judged_run_of_member(&mut daemon, 2).await;

    let member = state.find_task(&task(2)).unwrap().member;
    assert_eq!(
        member.plan().map(|keeping| (keeping.sent_back(), keeping.pending())),
        Some((0, None))
    );
}

// ---- lock retry tests ----

use super::{CheckJob, LOCK_BUSY_MESSAGE, run_command_checks};
use crate::testing::ManualClock;
use agent_core::plan::judge::JudgementState;
use agent_core::plan::parse_plan;
use agent_runtime::clock::SharedClock;
use agent_runtime::history::History;
use std::time::Duration;

/// Creates a plan step with `command` as its `Check:` line.
fn step_with_command(id: &str, title: &str, command: &str) -> agent_core::plan::Step {
    let text = format!("1. Stage\n[x] {id} {title}\n    Check: {command}\n");
    let plan = parse_plan(&text).unwrap();
    plan.steps().next().unwrap().clone()
}

/// Builds a [`CheckJob`] with a single step and command, a short `lock_retry` for tests.
fn check_job(
    worktree: &std::path::Path,
    task_dir: &std::path::Path,
    step: agent_core::plan::Step,
    command: String,
    lock_retry: Duration,
) -> CheckJob {
    CheckJob {
        task: task(1),
        team: team_id(0),
        worktree: worktree.to_path_buf(),
        task_dir: task_dir.to_path_buf(),
        run: None,
        check_seconds: 30,
        refuse: Vec::new(),
        envs: Vec::new(),
        remove: Vec::new(),
        commands: vec![(step, command)],
        history: History::disabled(),
        clock: SharedClock::new(ManualClock::new(at(0))),
        lock_retry,
        lock_wait_limit: agent_runtime::plan::check::CHECK_LOCK_WAIT_LIMIT,
    }
}

#[tokio::test]
async fn lock_busy_check_is_retried_until_it_passes() {
    let dir = tempfile::TempDir::new().unwrap();
    let worktree = dir.path().join("worktree");
    let task_dir = dir.path().join("task");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&task_dir).unwrap();

    // A script that fails with the lock message twice, then succeeds.
    let counter = task_dir.join("attempt");
    let script = worktree.join("check.sh");
    std::fs::write(
        &script,
        format!(
            "count=$(cat {c} 2>/dev/null || echo 0)\n\
             echo $((count + 1)) > {c}\n\
             if [ \"$count\" -lt 2 ]; then\n  echo '{msg}' >&2\n  exit 2\n\
             else\n  exit 0\nfi\n",
            c = counter.display(),
            msg = LOCK_BUSY_MESSAGE,
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();

    let step = step_with_command("1.1", "Step", "./check.sh");
    let command = "./check.sh".to_owned();
    let job = check_job(&worktree, &task_dir, step, command, Duration::from_millis(5));

    let batch = run_command_checks(job).await;
    let records = batch.records.unwrap();
    assert_eq!(records.len(), 1, "one record after retries");
    assert_eq!(records[0].state, JudgementState::Confirmed);
}

#[tokio::test]
async fn lock_busy_check_gives_up_after_max_retries() {
    let dir = tempfile::TempDir::new().unwrap();
    let worktree = dir.path().join("worktree");
    let task_dir = dir.path().join("task");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&task_dir).unwrap();

    let step = step_with_command(
        "1.1",
        "Step",
        "echo 'another tests are running now - please wait before you try again' >&2 && exit 2",
    );
    let command = step.check().unwrap().to_string();
    let job = check_job(&worktree, &task_dir, step, command, Duration::from_millis(1));

    let batch = run_command_checks(job).await;
    let records = batch.records.unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].state, JudgementState::Mismatch);
    assert!(
        records[0]
            .reason
            .as_ref()
            .is_some_and(|r| r.contains("the test lock stayed busy")),
        "expected timeout reason, got {:?}",
        records[0].reason
    );
}

#[tokio::test]
async fn missing_prerequisite_is_mismatch_at_once() {
    let dir = tempfile::TempDir::new().unwrap();
    let worktree = dir.path().join("worktree");
    let task_dir = dir.path().join("task");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&task_dir).unwrap();

    let step = step_with_command("1.1", "Step", "echo 'missing prerequisite: chromium' >&2 && exit 75");
    let command = step.check().unwrap().to_string();
    let job = check_job(&worktree, &task_dir, step, command, Duration::from_millis(5));

    let batch = run_command_checks(job).await;
    let records = batch.records.unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].state, JudgementState::Mismatch);
    // Not a lock busy message, not retried
    assert!(
        !records[0]
            .reason
            .as_ref()
            .is_some_and(|r| r.contains("the test lock stayed busy")),
        "should not be treated as lock busy"
    );
}

#[tokio::test]
async fn other_failure_is_mismatch_at_once() {
    let dir = tempfile::TempDir::new().unwrap();
    let worktree = dir.path().join("worktree");
    let task_dir = dir.path().join("task");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&task_dir).unwrap();

    let step = step_with_command("1.1", "Step", "echo 'some other error' >&2 && exit 1");
    let command = step.check().unwrap().to_string();
    let job = check_job(&worktree, &task_dir, step, command, Duration::from_millis(5));

    let batch = run_command_checks(job).await;
    let records = batch.records.unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].state, JudgementState::Mismatch);
}

/// Produces the event `plan_check_lock_busy` through the real check of a done step that the busy test lock refuses, with
/// its level and ids checked, and records it in `observed` for the log-coverage tests. The daemon is stopped while the
/// check waits for its next attempt.
pub(in crate::daemon::owner) async fn record_plan_check_lock_busy(
    observed: &mut std::collections::BTreeSet<agent_core::log::LogEvent>,
) {
    use agent_core::log::LogEvent;

    let logged = |daemon: &Daemon| {
        agent_runtime::history::Reader::open(&daemon.home.history_file())
            .and_then(|reader| reader.daemon_logs())
            .map(|rows| {
                rows.into_iter()
                    .filter(|row| row.event() == LogEvent::PlanCheckLockBusy)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    let mut daemon = running_with_committed_plan(
        &solo_state(),
        0,
            "Finish it.\n\n1. Work\n[x] 1.1 Do it\n    Check: /bin/sh -c 'echo \"another tests are running now\" >&2; exit 2'\n",
    )
    .await;
    let deadline = std::time::Instant::now() + PATIENCE;
    while logged(&daemon).is_empty() {
        assert!(std::time::Instant::now() < deadline, "the refused check was not logged");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    daemon.stop().await.unwrap();

    let rows = logged(&daemon);
    assert_eq!(rows[0].level(), LogEvent::PlanCheckLockBusy.level());
    assert_eq!(rows[0].task(), Some(&task(1)));
    observed.insert(LogEvent::PlanCheckLockBusy);
}

#[tokio::test]
async fn a_check_refused_by_the_busy_test_lock_is_logged_for_its_task() {
    let mut observed = std::collections::BTreeSet::new();
    record_plan_check_lock_busy(&mut observed).await;
    assert!(observed.contains(&agent_core::log::LogEvent::PlanCheckLockBusy));
}

// ---- lock retry: how many runs, and which refusals are logged ----

/// The `attempt` field of every `plan_check_lock_busy` event a test's check job logs, in order.
#[derive(Clone, Default)]
struct LockBusyAttempts(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for LockBusyAttempts {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        /// The `event` and `attempt` fields of one event.
        #[derive(Default)]
        struct Fields {
            event: String,
            attempt: String,
        }
        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                if field.name() == "event" {
                    value.clone_into(&mut self.event);
                }
            }
            fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
                if field.name() == "attempt" {
                    self.attempt = value.to_string();
                }
            }
        }
        let mut fields = Fields::default();
        event.record(&mut fields);
        if fields.event == agent_core::log::LogEvent::PlanCheckLockBusy.as_str() {
            self.0.lock().unwrap().push(fields.attempt);
        }
    }
}

/// What a check that is run until `lines` runs are counted left behind.
struct CountedCheck {
    /// The records of the batch.
    records: Vec<agent_runtime::history::JudgementRecord>,
    /// How many times the check's command was started.
    runs: usize,
    /// The `attempt` of each `plan_check_lock_busy` event, in order.
    refusals: Vec<String>,
}

/// Runs a one-step batch whose check is `body`, a shell script that first appends a line to the file named
/// `$COUNTER`, and tells how often it ran and which refusals were logged.
async fn run_counted_check(body: &str) -> CountedCheck {
    use tracing_subscriber::layer::SubscriberExt;

    let dir = tempfile::TempDir::new().unwrap();
    let worktree = dir.path().join("worktree");
    let task_dir = dir.path().join("task");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&task_dir).unwrap();
    let counter = dir.path().join("runs");
    let command =
        format!("echo run >> {c}; {body}", c = counter.display()).replace("$COUNTER", &counter.display().to_string());
    let step = step_with_command("1.1", "Step", &command);
    let job = check_job(&worktree, &task_dir, step, command, Duration::from_millis(1));

    let logged = LockBusyAttempts::default();
    let batch = {
        let _installed = tracing::subscriber::set_default(tracing_subscriber::registry().with(logged.clone()));
        run_command_checks(job).await
    };
    let runs = std::fs::read_to_string(&counter).unwrap().lines().count();
    let refusals = logged.0.lock().unwrap().clone();
    CountedCheck {
        records: batch.records.unwrap(),
        runs,
        refusals,
    }
}

/// The text a refused check prints, as `tools/test-lock.sh` words it.
const REFUSED: &str = "echo 'another tests are running now - please wait before you try again' >&2";

#[tokio::test]
async fn a_check_refused_twice_runs_three_times_and_logs_two_refusals() {
    let checked = run_counted_check(&format!("if [ $(wc -l < $COUNTER) -lt 3 ]; then {REFUSED}; exit 2; fi")).await;

    assert_eq!(checked.runs, 3);
    assert_eq!(checked.refusals, vec!["1".to_owned(), "2".to_owned()]);
    assert_eq!(checked.records.len(), 1);
    assert_eq!(checked.records[0].state, JudgementState::Confirmed);
}

#[tokio::test]
async fn a_check_the_lock_always_refuses_runs_twenty_times_and_logs_every_refusal() {
    let checked = run_counted_check(&format!("{REFUSED}; exit 2")).await;

    assert_eq!(checked.runs, 20);
    assert_eq!(checked.refusals, (1..=20).map(|n| n.to_string()).collect::<Vec<_>>());
    assert_eq!(checked.records.len(), 1);
    assert_eq!(checked.records[0].state, JudgementState::Mismatch);
    assert_eq!(
        checked.records[0].reason.as_deref(),
        Some("the test lock stayed busy for 10 minutes")
    );
}

#[tokio::test]
async fn a_missing_prerequisite_runs_once_and_logs_no_refusal() {
    let checked = run_counted_check("echo 'missing prerequisite: chromium' >&2; exit 75").await;

    assert_eq!(checked.runs, 1);
    assert_eq!(checked.refusals, Vec::<String>::new());
    assert_eq!(checked.records[0].state, JudgementState::Mismatch);
}

#[tokio::test]
async fn a_failure_without_the_lock_message_runs_once_and_logs_no_refusal() {
    let checked = run_counted_check("echo 'some other error' >&2; exit 1").await;

    assert_eq!(checked.runs, 1);
    assert_eq!(checked.refusals, Vec::<String>::new());
    assert_eq!(checked.records[0].state, JudgementState::Mismatch);
}

// ---- deduplication: same command runs once ----

/// Builds a [`CheckJob`] whose commands are the `Check:` lines of the plan `text`, in order.
fn multi_check_job_with_history(
    worktree: &std::path::Path,
    task_dir: &std::path::Path,
    text: &str,
    lock_retry: Duration,
    history: History,
) -> CheckJob {
    let plan = parse_plan(text).unwrap();
    let commands: Vec<(agent_core::plan::Step, String)> = plan
        .steps()
        .filter_map(|step| {
            let command = step.check()?.to_string();
            Some((step.clone(), command))
        })
        .collect();
    CheckJob {
        task: task(1),
        team: team_id(0),
        worktree: worktree.to_path_buf(),
        task_dir: task_dir.to_path_buf(),
        run: None,
        check_seconds: 30,
        refuse: Vec::new(),
        envs: Vec::new(),
        remove: Vec::new(),
        commands,
        history,
        clock: SharedClock::new(ManualClock::new(at(0))),
        lock_retry,
        lock_wait_limit: agent_runtime::plan::check::CHECK_LOCK_WAIT_LIMIT,
    }
}

/// Creates a real `History` over a temporary database that persists judgements.
/// Seeds a `RunStart` for `task(1)` so that judgement rows can be written.
fn history_for_test(path: &std::path::Path) -> agent_runtime::history::Started {
    use agent_core::history::{AgentIdentity, RunStart, RunWhy};

    #[derive(Debug)]
    struct Reporter;
    impl agent_runtime::history::Reporter for Reporter {
        fn report(&self, problem: &agent_runtime::history::Problem) {
            panic!("unexpected history failure: {problem:?}");
        }
    }
    let started = History::start(
        agent_runtime::history::HistoryDb::open(path, agent_core::history::MaxTextBytes::default()).unwrap(),
        agent_runtime::history::Setup {
            reporter: std::sync::Arc::new(Reporter),
            capacity: agent_runtime::history::DEFAULT_QUEUE,
        },
    )
    .unwrap();
    // Seed a run so that judgement inserts join on it.
    started
        .history
        .record(agent_core::history::Record::Run(Box::new(RunStart {
            run: "run-20261206-000000-abcd".parse().unwrap(),
            team: team_id(0),
            task: task(1),
            at: "2026-12-06T00:00:00Z".parse().unwrap(),
            agent: AgentIdentity {
                name: "test-agent".to_owned(),
                tier: agent_core::kinds::Tier::Normal,
                cli: agent_core::kinds::CliKind::Claude,
                model: None,
            },
            role: agent_core::kinds::Role::Solo,
            rounds: Vec::new(),
            why: RunWhy::FirstRun,
            prompt: "test".to_owned(),
            worktree: agent_core::config::AbsolutePath::try_from("/tmp/test-worktree".to_owned()).unwrap(),
            branch: agent_core::ids::BranchName::from_str("main").unwrap(),
            session: None,
        })));
    started
}

/// Captures the `input` field of every `plan_check` decision event.
#[derive(Clone, Default)]
struct PlanCheckInputs(std::sync::Arc<std::sync::Mutex<Vec<String>>>);
impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for PlanCheckInputs {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        #[derive(Default)]
        struct Fields {
            decision: String,
            input: String,
        }
        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "input" {
                    self.input = format!("{value:?}");
                }
                if field.name() == "decision" {
                    self.decision = format!("{value:?}");
                }
            }
        }
        let mut fields = Fields::default();
        event.record(&mut fields);
        if fields.decision.contains("plan_check") {
            self.0.lock().unwrap().push(fields.input);
        }
    }
}

#[tokio::test]
async fn a_check_batch_with_the_same_command_runs_once_and_judges_every_step() {
    use tracing_subscriber::layer::SubscriberExt;

    let dir = tempfile::TempDir::new().unwrap();
    let worktree = dir.path().join("worktree");
    let task_dir = dir.path().join("task");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&task_dir).unwrap();

    // A script that appends a line to a counter file on each run.
    let counter = dir.path().join("runs");
    let script = worktree.join("check.sh");
    std::fs::write(&script, format!("echo run >> {c}\n", c = counter.display())).unwrap();
    std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();

    let plan_text = "1. Stage\n[x] 1.1 First\n    Check: ./check.sh\n[x] 1.2 Second\n    Check: ./check.sh\n[x] 1.3 Third\n    Check: ./check.sh\n";

    // Real history: judgement rows are persisted and verifiable.
    let history_path = dir.path().join("history.db");
    let started = history_for_test(&history_path);
    let job = multi_check_job_with_history(
        &worktree,
        &task_dir,
        plan_text,
        Duration::from_millis(5),
        started.history.clone(),
    );

    let logged = PlanCheckInputs::default();
    let batch = {
        let subscriber = tracing_subscriber::registry()
            .with(logged.clone())
            .with(tracing_subscriber::filter::LevelFilter::DEBUG);
        let _installed = tracing::subscriber::set_default(subscriber);
        run_command_checks(job).await
    };
    let records = batch.records.unwrap();
    assert_eq!(records.len(), 3, "three records, one per step");

    // Each step keeps its own step ID.
    let step1 = ItemId::from_str("1.1").unwrap();
    let step2 = ItemId::from_str("1.2").unwrap();
    let step3 = ItemId::from_str("1.3").unwrap();
    assert_eq!(records[0].step, step1);
    assert_eq!(records[1].step, step2);
    assert_eq!(records[2].step, step3);

    // All records share the same state, reason and output path from the single run.
    for record in &records {
        assert_eq!(record.state, JudgementState::Confirmed);
    }
    let first = &records[0];
    for record in &records[1..] {
        assert_eq!(record.reason, first.reason);
        assert_eq!(record.output_path, first.output_path);
    }

    // The command ran once, so the counter file has exactly one line.
    let runs = std::fs::read_to_string(&counter).unwrap().lines().count();
    assert_eq!(runs, 1, "the command ran once");

    // Three plan_check events were logged, one per step with its own step ID.
    let inputs = logged.0.lock().unwrap().clone();
    assert_eq!(inputs.len(), 3, "three plan_check log events");
    assert!(
        inputs[0].contains("step=1.1"),
        "first event names step 1.1: {}",
        inputs[0]
    );
    assert!(
        inputs[1].contains("step=1.2"),
        "second event names step 1.2: {}",
        inputs[1]
    );
    assert!(
        inputs[2].contains("step=1.3"),
        "third event names step 1.3: {}",
        inputs[2]
    );

    // History: each step gets its own judgement row.
    started.writer.close().unwrap();
    let reader = agent_runtime::history::Reader::open(&history_path).unwrap();
    let judged = reader.step_judgements(&task(1)).unwrap();
    assert_eq!(judged.len(), 3, "three judgement rows in history");
    assert_eq!(judged[0].step, step1);
    assert_eq!(judged[1].step, step2);
    assert_eq!(judged[2].step, step3);
    // All rows share the same state.
    for j in &judged {
        assert_eq!(j.state, JudgementState::Confirmed);
        assert_eq!(j.reason, judged[0].reason);
        assert_eq!(j.output_path, judged[0].output_path);
    }
}

#[tokio::test]
async fn a_check_batch_with_different_commands_runs_each_once() {
    let dir = tempfile::TempDir::new().unwrap();
    let worktree = dir.path().join("worktree");
    let task_dir = dir.path().join("task");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&task_dir).unwrap();

    // Two scripts that each append a distinct marker to a counter file.
    let counter = dir.path().join("runs");
    let first_script = worktree.join("first.sh");
    let second_script = worktree.join("second.sh");
    std::fs::write(&first_script, format!("echo first >> {c}\n", c = counter.display())).unwrap();
    std::fs::write(&second_script, format!("echo second >> {c}\n", c = counter.display())).unwrap();
    std::fs::set_permissions(&first_script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    std::fs::set_permissions(&second_script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();

    let plan_text = "1. Stage\n[x] 1.1 First\n    Check: ./first.sh\n[x] 1.2 Second\n    Check: ./second.sh\n";

    let history_path = dir.path().join("history.db");
    let started = history_for_test(&history_path);
    let job = multi_check_job_with_history(
        &worktree,
        &task_dir,
        plan_text,
        Duration::from_millis(5),
        started.history.clone(),
    );

    let batch = run_command_checks(job).await;
    let records = batch.records.unwrap();
    assert_eq!(records.len(), 2, "two records, one per step");

    // Each step keeps its own step ID.
    assert_eq!(records[0].step, ItemId::from_str("1.1").unwrap());
    assert_eq!(records[1].step, ItemId::from_str("1.2").unwrap());

    for record in &records {
        assert_eq!(record.state, JudgementState::Confirmed);
    }
    // Two distinct commands ran, so the counter file has two lines.
    let runs = std::fs::read_to_string(&counter).unwrap();
    let lines: Vec<&str> = runs.lines().collect();
    assert_eq!(lines.len(), 2, "each distinct command ran once");
    // Commands run in first-step order: 1.1 before 1.2.
    assert_eq!(lines[0], "first", "first command ran first");
    assert_eq!(lines[1], "second", "second command ran second");

    // History: each step gets its own row.
    started.writer.close().unwrap();
    let reader = agent_runtime::history::Reader::open(&history_path).unwrap();
    let judged = reader.step_judgements(&task(1)).unwrap();
    assert_eq!(judged.len(), 2, "two judgement rows");
    assert_eq!(judged[0].step, ItemId::from_str("1.1").unwrap());
    assert_eq!(judged[1].step, ItemId::from_str("1.2").unwrap());
}

#[tokio::test]
async fn a_refused_check_of_multiple_steps_retries_and_judges_all() {
    use tracing_subscriber::layer::SubscriberExt;

    let dir = tempfile::TempDir::new().unwrap();
    let worktree = dir.path().join("worktree");
    let task_dir = dir.path().join("task");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&task_dir).unwrap();

    // A script that fails with the lock message once, then succeeds.
    let counter = task_dir.join("attempt");
    let script = worktree.join("check.sh");
    std::fs::write(
        &script,
        format!(
            "count=$(cat {c} 2>/dev/null || echo 0)\n\
             echo $((count + 1)) > {c}\n\
             if [ \"$count\" -lt 1 ]; then\n  echo '{msg}' >&2\n  exit 2\n\
             else\n  exit 0\nfi\n",
            c = counter.display(),
            msg = LOCK_BUSY_MESSAGE,
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();

    // Two steps with the same command that is first refused by the lock.
    let plan_text = "1. Stage\n[x] 1.1 First\n    Check: ./check.sh\n[x] 1.2 Second\n    Check: ./check.sh\n";

    let history_path = dir.path().join("history.db");
    let started = history_for_test(&history_path);
    let job = multi_check_job_with_history(
        &worktree,
        &task_dir,
        plan_text,
        Duration::from_millis(1),
        started.history.clone(),
    );

    let logged = LockBusyAttempts::default();
    let batch = {
        let _installed = tracing::subscriber::set_default(tracing_subscriber::registry().with(logged.clone()));
        run_command_checks(job).await
    };

    let records = batch.records.unwrap();
    assert_eq!(records.len(), 2, "two records, one per step");

    // Each step keeps its own step ID.
    assert_eq!(records[0].step, ItemId::from_str("1.1").unwrap());
    assert_eq!(records[1].step, ItemId::from_str("1.2").unwrap());

    // Both records share the same state, reason and output path from the final run.
    for record in &records {
        assert_eq!(record.state, JudgementState::Confirmed);
    }
    assert_eq!(records[1].reason, records[0].reason);
    assert_eq!(records[1].output_path, records[0].output_path);

    // One refusal logged, then the retry succeeded — both steps get the confirmed result.
    let refusals = logged.0.lock().unwrap().clone();
    assert_eq!(refusals, vec!["1".to_owned()]);

    // History: each step gets its own row, even after a refused first attempt.
    started.writer.close().unwrap();
    let reader = agent_runtime::history::Reader::open(&history_path).unwrap();
    let judged = reader.step_judgements(&task(1)).unwrap();
    assert_eq!(judged.len(), 2, "two judgement rows");
    assert_eq!(judged[0].step, ItemId::from_str("1.1").unwrap());
    assert_eq!(judged[1].step, ItemId::from_str("1.2").unwrap());
    assert_eq!(judged[1].reason, judged[0].reason);
    assert_eq!(judged[1].output_path, judged[0].output_path);
}

#[tokio::test]
async fn answering_a_to_a_plan_question_settles_a_solo_tasks_done_without_a_new_run() {
    use agent_core::log::LogEvent;
    use agent_runtime::history::Reader;

    let mut daemon = with_bounces(&solo_state(), 1);
    let config = std::fs::read_to_string(daemon.home.config_file()).unwrap();
    std::fs::write(
        daemon.home.config_file(),
        format!("{config}\n[log]\nlevel = \"debug\"\n"),
    )
    .unwrap();
    let dir = daemon.scenario(1, "done");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(dir.join(".agent/plan.md"), "1. Work\nnot a step — zażółć\n").unwrap();
    daemon.start().await;

    let asked = daemon.status_is(1, TaskStatus::Questions).await;
    assert_eq!(asked.find_task(&task(1)).unwrap().member.runs().len(), 2);

    daemon.ask(answer(1, 1, &[(1, "a")])).await.unwrap();
    let state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    let member = state.find_task(&task(1)).unwrap().member;
    assert_eq!(member.runs().len(), 2);
    assert_eq!(keeping(&state).stage(), PlanStage::Released);

    let logs = Reader::open(&daemon.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap();
    let decisions: Vec<_> = logs
        .iter()
        .filter(|row| {
            row.event() == LogEvent::DecisionTaken
                && row.fields().get("decision").and_then(|value| value.as_str()) == Some("plan_answer_settles_done")
        })
        .collect();
    assert_eq!(decisions.len(), 1, "{decisions:?}");
    assert!(
        decisions[0].fields()["result"].to_string().contains("Done"),
        "{:?}",
        decisions[0]
    );
}

#[tokio::test]
async fn answering_a_to_a_plan_question_settles_a_members_done_to_waiting_without_a_new_run() {
    use super::super::fixture::pair_state;

    let mut daemon = with_bounces(&pair_state(), 1);
    daemon.scenario(1, "sleep");
    let dir = daemon.scenario(2, "done");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(dir.join(".agent/plan.md"), "1. Work\nnot a step — zażółć\n").unwrap();
    daemon.start().await;

    let asked = daemon.status_is(2, TaskStatus::Questions).await;
    assert_eq!(asked.find_task(&task(2)).unwrap().member.runs().len(), 2);

    daemon.ask(answer(2, 1, &[(1, "a")])).await.unwrap();
    let state = daemon.status_is(2, TaskStatus::Waiting).await;
    daemon.stop().await.unwrap();

    let member = state.find_task(&task(2)).unwrap().member;
    assert_eq!(member.runs().len(), 2);
    assert_eq!(member.plan().unwrap().stage(), PlanStage::Released);
}

#[tokio::test]
async fn answering_b_to_a_plan_question_still_starts_a_third_run() {
    let mut daemon = running_with_plan(&solo_state(), 1, Some("1. Work\nnot a step — zażółć\n")).await;

    let asked = daemon.status_is(1, TaskStatus::Questions).await;
    assert_eq!(asked.find_task(&task(1)).unwrap().member.runs().len(), 2);

    daemon.ask(answer(1, 1, &[(1, "b")])).await.unwrap();
    let _note = daemon.notification_with("questions-2.md").await;
    let state = daemon.status_is(1, TaskStatus::Questions).await;
    daemon.stop().await.unwrap();

    let member = state.find_task(&task(1)).unwrap().member;
    assert_eq!(member.runs().len(), 3);
}

/// Leaves two DONE runs and the harness's plan question awaiting a human answer, without running a CLI.
async fn prepare_done_plan_answer(owner: &mut super::super::Owner, daemon: &Daemon, number: u32) {
    use agent_core::state::{NewRun, RunEnd};
    use agent_core::status::RunOutcome;

    let task = task(number);
    for index in 1..=2 {
        owner
            .parts
            .state
            .begin_run(
                &task,
                NewRun {
                    id: crate::fixtures::run(index),
                    at: at(0),
                    session: None,
                    rounds: Vec::new(),
                },
            )
            .unwrap();
        let (_, mut member) = owner.parts.state.find_task_mut(&task).unwrap();
        member.transition(TaskStatus::Running).unwrap();
        member
            .end_run(
                at(0),
                RunEnd::Reported {
                    outcome: RunOutcome::Done,
                },
            )
            .unwrap();
        if index == 1 {
            member.transition(TaskStatus::Queued).unwrap();
        }
    }
    let located = owner.locate(&task).unwrap();
    assert_eq!(
        owner
            .write_plan_question(&task, &located, &PlanReason::Missing)
            .await
            .unwrap(),
        PlanQuestion::Written
    );
    let (_, mut member) = owner.parts.state.find_task_mut(&task).unwrap();
    member
        .ask_question(Question::new(
            n(1),
            AbsolutePath::from_str(daemon.questions_file(number, 1).to_str().unwrap()).unwrap(),
            at(0),
        ))
        .unwrap();
    member.transition(TaskStatus::Questions).unwrap();
}

/// Answers the prepared question through the same command path as the human's CLI.
async fn accept_done_plan(owner: &mut super::super::Owner, number: u32) {
    let agent_core::protocol::Command::Answer(request) = answer(number, 1, &[(1, "a")]) else {
        panic!("expected answer request");
    };
    owner
        .answer_request(
            &agent_core::protocol::Client::Cli,
            request,
            agent_core::decide::control::DecidedBy::Human,
        )
        .await
        .unwrap()
        .unwrap();
}

/// A member working on item 1.1, so that its final message can request a split.
fn plan_answer_member_state() -> State {
    let mut team = team_of_a_member();
    team.open_round(round_n(1), Some("1.1".parse().unwrap()), at(0))
        .unwrap();
    team.advance_item(
        "1.1".parse().unwrap(),
        agent_core::state::ItemPhase::InProgress {
            assignee: "claude-1".parse().unwrap(),
            branch: "agents/claude-1/task-20261111-153002-k3x9-1.1".parse().unwrap(),
        },
    )
    .unwrap();
    let mut state = State::new();
    state.insert_team(team).unwrap();
    state
}

#[tokio::test]
async fn accepting_a_done_members_plan_delivers_member_finished_to_the_lead() {
    use super::super::fixture::agentbus_binary;
    use agent_runtime::agentbus::{BusTier, MemberState, NewMember, NewTeam};

    let daemon = Daemon::new(&plan_answer_member_state(), Some(agentbus_binary()));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let members = [(1, "lead"), (2, "claude-1")]
        .into_iter()
        .map(|(number, name)| {
            (
                name.parse().unwrap(),
                NewMember {
                    task: task(number),
                    branch: format!("agents/{name}/test").parse().unwrap(),
                    worktree: AbsolutePath::from_str(daemon.home.root().to_str().unwrap()).unwrap(),
                    tier: BusTier::Normal,
                    state: MemberState::Active,
                    provider: None,
                },
            )
        })
        .collect();
    owner
        .parts
        .bus
        .team_create(&NewTeam {
            id: team_id(0),
            repo: repo(),
            lead: Some("lead".parse().unwrap()),
            members,
        })
        .await
        .unwrap();
    prepare_done_plan_answer(&mut owner, &daemon, 2).await;
    accept_done_plan(&mut owner, 2).await;
    owner.flush_outbox().await.unwrap();

    let messages = std::fs::read_to_string(daemon.home.root().join("bus/messages.jsonl")).unwrap();
    assert!(messages.contains("member_finished"), "{messages}");
    assert!(messages.contains("claude-1 reported DONE on item 1.1"), "{messages}");
    assert!(messages.contains("\"to\":\"lead\""), "{messages}");
    let member = owner.parts.state.find_task(&task(2)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Waiting);
    assert_eq!(member.runs().len(), 2);
    assert_eq!(member.plan().unwrap().stage(), PlanStage::Released);
}

#[tokio::test]
async fn accepting_a_done_members_plan_hands_its_last_final_message_to_after_run() {
    use crate::daemon::team::{BusJob, BusNotice};

    let daemon = Daemon::new(&plan_answer_member_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    prepare_done_plan_answer(&mut owner, &daemon, 2).await;
    std::fs::create_dir_all(daemon.home.run_dir(&task(2), &crate::fixtures::run(2))).unwrap();
    agent_runtime::run::outcome::write_outcome(
        &daemon.home.run_dir(&task(2), &crate::fixtures::run(2)),
        &agent_runtime::run::outcome::RunOutcome {
            last_context: None,
            final_message: Some("SPLIT: 1.1\nSTATUS: DONE".to_owned()),
        },
    )
    .await
    .unwrap();
    accept_done_plan(&mut owner, 2).await;

    assert!(
        owner.outbox.iter().any(|out| matches!(&out.job,
            BusJob::Tell { to, notice: BusNotice::SplitRequested { item, task: split_task, .. } }
            if to.as_str() == "lead" && *item == "1.1".parse().unwrap() && split_task == &task(2)
        )),
        "{:?}",
        owner.outbox
    );
    assert_eq!(owner.parts.state.find_task(&task(2)).unwrap().member.runs().len(), 2);
}

#[tokio::test]
async fn accepting_a_done_solos_plan_waits_for_its_item_in_flight_without_a_third_run() {
    let mut state = solo_state();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .open_round(round_n(1), Some("1.1".parse().unwrap()), at(0))
        .unwrap();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .advance_item(
            "1.1".parse().unwrap(),
            agent_core::state::ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch: "agents/claude-1/test".parse().unwrap(),
            },
        )
        .unwrap();
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    prepare_done_plan_answer(&mut owner, &daemon, 1).await;
    accept_done_plan(&mut owner, 1).await;

    let member = owner.parts.state.find_task(&task(1)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Waiting);
    assert_eq!(member.runs().len(), 2);
    assert_eq!(member.plan().unwrap().stage(), PlanStage::Released);
}

#[tokio::test]
async fn accepting_a_coordinators_done_plan_starts_a_third_run() {
    use super::super::fixture::pair_state;

    let mut daemon = with_bounces(&pair_state(), 1);
    let dir = daemon.scenario(1, "done");
    daemon.scenario(2, "sleep");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(dir.join(".agent/plan.md"), "1. Work\nnot a step — zażółć\n").unwrap();
    daemon.start().await;
    let state = daemon.status_is(1, TaskStatus::Questions).await;
    assert_eq!(state.find_task(&task(1)).unwrap().member.runs().len(), 2);
    daemon.ask(answer(1, 1, &[(1, "a")])).await.unwrap();
    let state = daemon
        .state_where("coordinator's third run", |state| {
            state.find_task(&task(1)).unwrap().member.runs().len() == 3
        })
        .await;
    daemon.stop().await.unwrap();
    assert_eq!(keeping(&state).stage(), PlanStage::Released);
}

#[tokio::test]
async fn an_unreadable_last_final_message_warns_and_still_reports_the_settled_member() {
    use crate::daemon::team::{BusJob, BusNotice};
    use agent_core::config::Secrets;
    use agent_core::history::MaxTextBytes;
    use agent_core::log::{LogEvent, LogLevel};
    use agent_runtime::clock::SharedClock;
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Reader, Setup};
    use std::sync::Arc;
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;

    #[derive(Debug)]
    struct Reporter;
    impl agent_runtime::history::Reporter for Reporter {
        fn report(&self, problem: &agent_runtime::history::Problem) {
            panic!("unexpected history failure: {problem:?}");
        }
    }

    let daemon = Daemon::new(&plan_answer_member_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    prepare_done_plan_answer(&mut owner, &daemon, 2).await;
    let run_dir = daemon.home.run_dir(&task(2), &crate::fixtures::run(2));
    std::fs::create_dir_all(&run_dir).unwrap();
    std::fs::write(run_dir.join("outcome.json"), "invalid outcome").unwrap();
    owner
        .last_final_message(&task(2))
        .await
        .expect_err("invalid outcome without history must be unreadable");

    let history_path = daemon.home.root().join("plan-answer-warnings.db");
    let started = History::start(
        HistoryDb::open(&history_path, MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(Reporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Warn,
        SharedClock::new(daemon.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    accept_done_plan(&mut owner, 2)
        .with_subscriber(tracing_subscriber::registry().with(layer))
        .await;
    started.writer.close().unwrap();

    let rows = Reader::open(&history_path).unwrap().daemon_logs().unwrap();
    let warnings: Vec<_> = rows
        .iter()
        .filter(|row| row.event() == LogEvent::HistoryRecordIncomplete)
        .collect();
    assert_eq!(warnings.len(), 1, "{rows:?}");
    assert_eq!(warnings[0].task(), Some(&task(2)));
    assert!(warnings[0].fields().contains_key("error"));
    assert!(
        owner.outbox.iter().any(|out| matches!(&out.job,
            BusJob::Tell { to, notice: BusNotice::MemberFinished { item: Some(item), .. } }
            if to.as_str() == "lead" && *item == "1.1".parse().unwrap()
        )),
        "{:?}",
        owner.outbox
    );
    let member = owner.parts.state.find_task(&task(2)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Waiting);
    assert_eq!(member.runs().len(), 2);
}

#[test]
fn plan_answer_maps_ok_with_option_a_to_go_on_and_other_answers_to_once_more() {
    use super::{PlanAnswer, plan_answer};

    let cases = [
        ("ok — a) go on as it is", PlanAnswer::GoOn),
        ("OK, a", PlanAnswer::GoOn),
        ("a)", PlanAnswer::GoOn),
        ("ok", PlanAnswer::GoOn),
        ("ok — a) zażółć", PlanAnswer::GoOn),
        ("  Ok: A) ", PlanAnswer::GoOn),
        ("ok — b) once more", PlanAnswer::OnceMore),
        ("okay a", PlanAnswer::OnceMore),
        ("ok1 a", PlanAnswer::OnceMore),
        ("ok — ą)", PlanAnswer::OnceMore),
        ("b", PlanAnswer::OnceMore),
    ];

    for (verdict, expected) in cases {
        let text = format!(
            "# Questions\n\n## 1. Go on as it is?\n\n**Recommended:** a)\n\n**Verdict:** {verdict}\n\n**ANSWERED**\n"
        );
        let file = QuestionsFile::parse(&text).unwrap();
        assert_eq!(plan_answer(&file), expected, "verdict: {verdict:?}");
    }
}

#[tokio::test]
async fn correction_prompt_quotes_the_refused_path_and_its_rule() {
    let mut daemon = running_with_plan(&solo_state(), 1, Some("1. Work\n[x] 1.1 Finish\n    Files: docs/\n")).await;
    daemon.status_is(1, TaskStatus::Questions).await;
    daemon.stop().await.unwrap();

    let prompt = daemon.recorded(1, ".fake-args");
    for detail in [
        "line 3: invalid path in Files:",
        "invalid repository path \"docs/\"",
        "the line reads \"    Files: docs/\"",
        "a path names one file of the repository, not a directory",
    ] {
        assert!(prompt.contains(detail), "missing {detail:?} in {prompt}");
    }
}

#[tokio::test]
async fn exists_checks_judge_the_commit_and_name_uncommitted_paths_without_failing_a_pass() {
    use crate::daemon::settle::Settled;
    use agent_core::plan::judge::JudgementState;
    use agent_core::state::RunEnd;
    use agent_core::status::RunOutcome;

    let daemon = with_bounces(&solo_state(), 0);
    let worktree = daemon.scenario(1, "done");
    std::fs::create_dir_all(worktree.join(".agent")).unwrap();
    std::fs::write(
        worktree.join(".agent/plan.md"),
        concat!(
            "Finish it.\n\n1. Work\n",
            "[x] 1.1 Committed file\n    Check: exists committed.txt\n",
            "[x] 1.2 Uncommitted file\n    Check: exists live-only.txt\n",
        ),
    )
    .unwrap();
    std::fs::write(worktree.join("committed.txt"), "committed\n").unwrap();
    for args in [
        vec!["init", "-q", "-b", "main"],
        vec!["add", "-A"],
        vec!["commit", "-q", "-m", "Judged"],
    ] {
        let output = std::process::Command::new("git")
            .current_dir(&worktree)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    std::fs::remove_file(worktree.join("committed.txt")).unwrap();
    std::fs::write(worktree.join("live-only.txt"), "not committed\n").unwrap();
    let started = history_for_test(&daemon.home.history_file());
    let (owner, _sinks) = daemon.bare_owner().await;
    let mut owner = owner.with_history(started.history.clone());
    let located = owner.locate(&task(1)).unwrap();

    owner
        .plan_at_end(
            &task(1),
            &located,
            &RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
            Settled::Status(TaskStatus::Done),
        )
        .await
        .unwrap();

    started.writer.close().unwrap();
    let committed = judgement_of(&daemon, "1.1");
    let uncommitted = judgement_of(&daemon, "1.2");
    assert_eq!(committed.state, JudgementState::Confirmed);
    assert_eq!(uncommitted.state, JudgementState::Mismatch);
    for result in [&committed, &uncommitted] {
        let reason = result.reason.as_deref().expect("uncommitted paths must be named");
        for text in [
            "uncommitted, not judged:",
            "committed.txt",
            "live-only.txt",
            "commit them",
        ] {
            assert!(reason.contains(text), "{reason}");
        }
    }
    let verify = daemon.home.root().join("verify").join(task(1).as_str());
    assert_eq!(std::fs::read_dir(verify).unwrap().count(), 0);
}

#[tokio::test]
async fn dirty_command_checks_keep_the_note_for_both_passing_and_failing_committed_checks() {
    let daemon = with_bounces(&solo_state(), 0);
    let worktree = daemon.scenario(1, "done");
    std::fs::write(worktree.join("committed.txt"), "judged").unwrap();
    for args in [vec!["init", "-q"], vec!["add", "-A"], vec!["commit", "-qm", "Initial"]] {
        let output = std::process::Command::new("git")
            .current_dir(&worktree)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    std::fs::remove_file(worktree.join("committed.txt")).unwrap();
    std::fs::write(worktree.join("live-only.txt"), "not judged").unwrap();
    let (owner, _sinks) = daemon.bare_owner().await;
    let directory = AbsolutePath::from_str(worktree.to_str().unwrap()).unwrap();
    let checkout = owner.prepare_judged_checkout(&task(1), &directory).await.unwrap();
    let text = concat!(
        "1. Checks\n",
        "[x] 1.1 Pass committed tree\n    Check: test -f committed.txt && test ! -f live-only.txt\n",
        "[x] 1.2 Fail committed tree\n    Check: test -f live-only.txt\n"
    );
    let job = multi_check_job_with_history(
        &worktree,
        &daemon.home.task_dir(&task(1)),
        text,
        Duration::ZERO,
        History::disabled(),
    );
    let records = super::run_command_checks_in_checkout(super::PlanJob { job, checkout })
        .await
        .records
        .unwrap();
    assert_eq!(records.len(), 2);
    for (record, expected) in records
        .iter()
        .zip([JudgementState::Confirmed, JudgementState::Mismatch])
    {
        assert_eq!(record.state, expected, "{record:?}");
        assert!(
            record
                .reason
                .as_deref()
                .unwrap()
                .contains("uncommitted, not judged: committed.txt, live-only.txt; commit them"),
            "{record:?}"
        );
    }
}

#[tokio::test]
async fn a_clock_failure_before_starting_plan_checks_removes_the_prepared_checkout() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use agent_core::decide::outcome::{Classified, ExitStatus, RunFinish, StoppedBy};
    use agent_core::ids::Clock;
    use agent_core::state::{NewRun, RunEnd};
    use agent_core::status::RunOutcome;
    use agent_runtime::clock::SharedClock;
    use agent_runtime::run::{FinishedRun, Progress};

    struct FailOnSecondRead(AtomicUsize);
    impl Clock for FailOnSecondRead {
        fn now(&self) -> time::UtcDateTime {
            let call = self.0.fetch_add(1, Ordering::SeqCst);
            if call < 1 {
                at(210).as_utc()
            } else {
                time::UtcDateTime::MIN
            }
        }
    }

    let daemon = with_bounces(&solo_state(), 0);
    let dir = daemon.scenario(1, "done");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(
        dir.join(".agent/plan.md"),
        "Finish it.\n\n1. Work\n[x] 1.1 Check\n    Check: /bin/sh -c 'exit 0'\n",
    )
    .unwrap();
    for args in [
        vec!["init", "-q", "-b", "main"],
        vec!["add", "-A"],
        vec!["commit", "-q", "-m", "Commit the check inputs"],
    ] {
        let output = std::process::Command::new("git")
            .current_dir(&dir)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    let (mut owner, _sinks) = daemon.bare_owner().await;
    let run_id: agent_core::ids::RunId = "run-20261122-060500-clk1".parse().unwrap();
    owner
        .parts
        .state
        .begin_run(
            &task(1),
            NewRun {
                id: run_id,
                at: at(200),
                session: None,
                rounds: Vec::new(),
            },
        )
        .unwrap();
    {
        let (_, mut member) = owner.parts.state.find_task_mut(&task(1)).unwrap();
        member.transition(TaskStatus::Running).unwrap();
    }
    owner.parts.clock = SharedClock::new(FailOnSecondRead(AtomicUsize::new(0)));
    let result = owner
        .finished(
            &task(1),
            FinishedRun {
                classified: Classified {
                    end: RunEnd::Reported {
                        outcome: RunOutcome::Done,
                    },
                    pause: None,
                },
                finish: RunFinish {
                    exit: ExitStatus::Code(0),
                    stopped_by: StoppedBy::Nobody,
                },
                progress: Progress::Made,
                used_tool: true,
                session: None,
                final_message: Some("STATUS: DONE".to_owned()),
            },
        )
        .await;
    assert!(matches!(result, Err(super::super::OwnerError::Clock(_))));
    let verify = daemon.home.root().join("verify").join(task(1).as_str());
    assert!(verify.is_dir(), "the test must have prepared a verification checkout");
    assert_eq!(
        std::fs::read_dir(verify).unwrap().count(),
        0,
        "clock failure must close the checkout"
    );
    assert!(owner.checks.is_empty());
}

#[tokio::test]
async fn a_save_failure_before_starting_plan_checks_removes_the_prepared_checkout() {
    use agent_core::decide::outcome::{Classified, ExitStatus, RunFinish, StoppedBy};
    use agent_core::state::{NewRun, RunEnd};
    use agent_core::status::RunOutcome;
    use agent_runtime::run::{FinishedRun, Progress};

    let daemon = with_bounces(&solo_state(), 0);
    let dir = daemon.scenario(1, "done");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(
        dir.join(".agent/plan.md"),
        "Finish it.\n\n1. Work\n[x] 1.1 Check\n    Check: /bin/sh -c 'exit 0'\n",
    )
    .unwrap();
    for args in [
        vec!["init", "-q", "-b", "main"],
        vec!["add", "-A"],
        vec!["commit", "-q", "-m", "Commit the check inputs"],
    ] {
        let output = std::process::Command::new("git")
            .current_dir(&dir)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    let (mut owner, _sinks) = daemon.bare_owner().await;
    let run_id: agent_core::ids::RunId = "run-20261122-060500-clk1".parse().unwrap();
    owner
        .parts
        .state
        .begin_run(
            &task(1),
            NewRun {
                id: run_id,
                at: at(200),
                session: None,
                rounds: Vec::new(),
            },
        )
        .unwrap();
    {
        let (_, mut member) = owner.parts.state.find_task_mut(&task(1)).unwrap();
        member.transition(TaskStatus::Running).unwrap();
    }
    std::fs::remove_file(daemon.home.state_file()).unwrap();
    std::fs::create_dir(daemon.home.state_file()).unwrap();
    let result = owner
        .finished(
            &task(1),
            FinishedRun {
                classified: Classified {
                    end: RunEnd::Reported {
                        outcome: RunOutcome::Done,
                    },
                    pause: None,
                },
                finish: RunFinish {
                    exit: ExitStatus::Code(0),
                    stopped_by: StoppedBy::Nobody,
                },
                progress: Progress::Made,
                used_tool: true,
                session: None,
                final_message: Some("STATUS: DONE".to_owned()),
            },
        )
        .await;
    assert!(matches!(result, Err(super::super::OwnerError::Store(_))));
    let verify = daemon.home.root().join("verify").join(task(1).as_str());
    assert!(verify.is_dir(), "the test must have prepared a verification checkout");
    assert_eq!(
        std::fs::read_dir(verify).unwrap().count(),
        0,
        "save failure must close the checkout"
    );
    assert!(owner.checks.is_empty());
}

/// Starts a `sleep` in its own process group, as a command check of a dead daemon would run, and returns it with the
/// start time its record must carry.
fn leftover_check_process() -> (std::process::Child, u64) {
    use std::os::unix::process::CommandExt;

    let child = std::process::Command::new("sleep")
        .arg("300")
        .process_group(0)
        .spawn()
        .expect("spawn sleep");
    let ticks = process_start_ticks(child.id());
    (child, ticks)
}

#[tokio::test]
async fn a_directory_in_tasks_that_is_not_a_task_does_not_stop_the_recovery() {
    let daemon = with_bounces(&solo_state(), 0);
    let probe = daemon.home.tasks_dir().join("workspace-probe");
    std::fs::create_dir_all(&probe).expect("probe directory");
    std::fs::write(probe.join("request-workspace-1.json"), "{}").expect("probe file");
    let checks = daemon.home.task_dir(&task(1)).join("checks");
    std::fs::create_dir_all(&checks).expect("checks directory");
    let (mut child, ticks) = leftover_check_process();
    std::fs::write(checks.join("running"), format!("{} {ticks}\n", child.id())).expect("record");
    let (owner, _sinks) = daemon.bare_owner().await;

    let result = owner.end_leftover_checks();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let status = loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            break Some(status);
        }
        if std::time::Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    if status.is_none() {
        child.kill().expect("cleanup kill");
        child.wait().expect("cleanup wait");
    }
    assert!(result.is_ok(), "{result:?}");
    assert!(status.is_some(), "the leftover check of the valid task is ended");
    assert!(!checks.join("running").exists(), "its record is removed");
}

#[test]
fn a_non_utf8_name_in_tasks_does_not_stop_the_recovery() {
    use std::os::unix::ffi::OsStrExt;

    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::create_dir(dir.path().join(std::ffi::OsStr::from_bytes(b"bad-\xff"))).expect("directory");

    let result = super::end_leftover_checks_in(dir.path());

    assert!(result.is_ok(), "{result:?}");
}

/// The bytes that a tracing subscriber wrote, shared with the test that reads them.
#[derive(Clone, Default)]
struct WarningBuffer(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for WarningBuffer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("warning buffer lock").extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_skipped_entry_is_named_with_its_path_in_a_warning() {
    let dir = tempfile::tempdir().expect("temp dir");
    let probe = dir.path().join("workspace-probe");
    std::fs::create_dir(&probe).expect("probe directory");
    let buffer = WarningBuffer::default();
    let writer = buffer.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_max_level(tracing::Level::WARN)
        .without_time()
        .with_ansi(false)
        .finish();

    let result = tracing::subscriber::with_default(subscriber, || super::end_leftover_checks_in(dir.path()));

    assert!(result.is_ok(), "{result:?}");
    let text = String::from_utf8(buffer.0.lock().expect("warning buffer lock").clone()).expect("utf-8 log");
    assert!(
        text.contains("an entry of the tasks directory that is not a task is skipped"),
        "the warning names the skip: {text}"
    );
    assert!(
        text.contains(&format!("path={}", probe.display())),
        "the warning carries the path of the entry: {text}"
    );
    assert!(!text.contains("error="), "the warning carries no error field: {text}");
}

#[tokio::test]
async fn two_check_batches_of_one_task_share_its_warm_build() {
    let daemon = with_bounces(&solo_state(), 0);
    let worktree = daemon.scenario(1, "done");
    std::fs::write(worktree.join("committed.txt"), "judged").unwrap();
    for args in [vec!["init", "-q"], vec!["add", "-A"], vec!["commit", "-qm", "Initial"]] {
        let output = std::process::Command::new("git")
            .current_dir(&worktree)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    let (owner, _sinks) = daemon.bare_owner().await;
    let directory = AbsolutePath::from_str(worktree.to_str().unwrap()).unwrap();
    let batches = [
        concat!(
            "1. Checks\n",
            "[x] 1.1 Leave a marker in the build\n",
            "    Check: /bin/sh -c 'touch \"$CARGO_TARGET_DIR/warm-marker\"'\n"
        ),
        concat!(
            "1. Checks\n",
            "[x] 1.1 Find the marker of the earlier check\n",
            "    Check: test -f \"$CARGO_TARGET_DIR/warm-marker\"\n"
        ),
    ];
    let mut records = Vec::new();
    for text in batches {
        let checkout = owner.prepare_judged_checkout(&task(1), &directory).await.unwrap();
        let job = multi_check_job_with_history(
            &worktree,
            &daemon.home.task_dir(&task(1)),
            text,
            Duration::ZERO,
            History::disabled(),
        );
        let batch = super::run_command_checks_in_checkout(super::PlanJob { job, checkout })
            .await
            .records
            .unwrap();
        records.push(batch);
    }
    assert_eq!(records.len(), 2);
    let [first, second] = records.as_slice() else {
        panic!("two batches were run");
    };
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(second.len(), 1, "{second:?}");
    assert_eq!(second[0].state, JudgementState::Confirmed, "{second:?}");
    assert_eq!(
        std::fs::read_dir(daemon.home.root().join("verify").join(task(1).as_str()))
            .unwrap()
            .count(),
        0
    );
}

#[tokio::test]
async fn a_check_cut_off_while_it_builds_is_declared_and_does_not_send_the_run_back() {
    let mut daemon = with_bounces(&solo_state(), 1);
    let config = std::fs::read_to_string(daemon.home.config_file()).unwrap();
    std::fs::write(
        daemon.home.config_file(),
        config.replace("[plan]\nbounces = 1\n", "[plan]\nbounces = 1\ncheck_seconds = 1\n"),
    )
    .unwrap();
    let dir = daemon.scenario(1, "done-with-committed-inputs");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(
        dir.join(".agent/plan.md"),
        "Finish it.\n\n1. Work\n[x] 1.1 Build\n    Check: /bin/sh -c 'printf \"Compiling foo v0.1.0\\n\"; sleep 30'\n",
    )
    .unwrap();
    daemon.start().await;

    let state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    let member = state.find_task(&task(1)).unwrap().member;
    assert_eq!(member.runs().len(), 1);
    let judgement = judgement_of(&daemon, "1.1");
    assert_eq!(judgement.state, agent_core::plan::judge::JudgementState::Declared);
    assert_eq!(
        judgement.reason.as_deref(),
        Some("not judged: the build ran past 1 seconds; the gate judges the commit")
    );
}

#[tokio::test]
async fn a_check_cut_off_after_its_tests_started_stays_a_mismatch() {
    let mut daemon = with_bounces(&solo_state(), 0);
    let config = std::fs::read_to_string(daemon.home.config_file()).unwrap();
    std::fs::write(
        daemon.home.config_file(),
        config.replace("[plan]\nbounces = 0\n", "[plan]\nbounces = 0\ncheck_seconds = 1\n"),
    )
    .unwrap();
    let dir = daemon.scenario(1, "done-with-committed-inputs");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(
        dir.join(".agent/plan.md"),
        "Finish it.\n\n1. Work\n[x] 1.1 Test\n    Check: /bin/sh -c 'printf \"running 1 test\\n\"; sleep 30'\n",
    )
    .unwrap();
    daemon.start().await;

    let _state = daemon.status_is(1, TaskStatus::Done).await;
    daemon.stop().await.unwrap();

    let judgement = judgement_of(&daemon, "1.1");
    assert_eq!(judgement.state, agent_core::plan::judge::JudgementState::Mismatch);
    assert_eq!(judgement.reason.as_deref(), Some("ran past 1 seconds"));
}

#[tokio::test]
async fn a_dropped_seeded_step_is_told_with_its_seeded_title() {
    let prompts_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let texts =
        agent_runtime::harness_prompts::HarnessPrompts::load(&prompts_dir, &agent_core::config::Language::default())
            .await
            .unwrap();
    let step: ItemId = "1.2".parse().unwrap();
    let reason = PlanReason::WorkerStepDropped(step);
    let seeded = [agent_core::state::SeededStep {
        id: step,
        title: "Write żółć".to_owned(),
    }];

    let rendered = super::render_correction(&texts, None, &reason, &seeded).unwrap();

    assert!(rendered.contains("Step 1.2 came from the task file"), "{rendered}");
    assert!(rendered.lines().any(|line| line == "Write żółć"), "{rendered}");

    let base = super::correction(&texts, &reason).unwrap();
    assert_eq!(super::render_correction(&texts, None, &reason, &[]).unwrap(), base);
    let other = [agent_core::state::SeededStep {
        id: "1.1".parse().unwrap(),
        title: "Other step".to_owned(),
    }];
    assert_eq!(super::render_correction(&texts, None, &reason, &other).unwrap(), base);
}

#[tokio::test]
async fn the_plan_question_for_a_dropped_seeded_step_shows_its_seeded_title() {
    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(1)).unwrap();
    let step: ItemId = "1.2".parse().unwrap();
    owner
        .member_mut(&task(1))
        .unwrap()
        .1
        .record_seeded_steps(vec![agent_core::state::SeededStep {
            id: step,
            title: "Write żółć".to_owned(),
        }]);

    let written = owner
        .write_plan_question(&task(1), &located, &PlanReason::WorkerStepDropped(step))
        .await
        .unwrap();

    assert_eq!(written, PlanQuestion::Written);
    let text = std::fs::read_to_string(daemon.questions_file(1, 1)).unwrap();
    let file = QuestionsFile::parse(&text).unwrap();
    let [entry] = file.entries() else {
        panic!("one question expected: {text}");
    };
    assert!(entry.body().contains("Step 1.2 came from the task file"), "{text}");
    assert!(entry.body().lines().any(|line| line == "> Write żółć"), "{text}");
}

// ---- the test-lock environment of a step check ----

#[tokio::test]
async fn a_step_check_gets_the_test_lock_wait_environment() {
    let dir = tempfile::TempDir::new().unwrap();
    let worktree = dir.path().join("worktree");
    let task_dir = dir.path().join("task");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&task_dir).unwrap();

    // Only the three test-lock variables are written: the whole environment holds secrets.
    let seen = task_dir.join("lock-env.txt");
    let command = format!(
        "printf 'wait=%s\\npriority=%s\\nmark=%s\\n' \"${{TEST_LOCK_WAIT-}}\" \"${{TEST_LOCK_PRIORITY-}}\" \"${{TEST_LOCK_MARK-}}\" > {}",
        seen.display()
    );
    let step = step_with_command("1.1", "Step", &command);
    let job = check_job(&worktree, &task_dir, step, command, Duration::from_millis(5));

    let batch = run_command_checks(job).await;
    let records = batch.records.unwrap();
    assert_eq!(records.len(), 1, "one record for the one command");
    assert_eq!(records[0].state, JudgementState::Confirmed);

    let written = std::fs::read_to_string(&seen).unwrap();
    let lines: Vec<&str> = written.lines().collect();
    assert_eq!(lines.first(), Some(&"wait=1"), "{written}");
    assert_eq!(lines.get(1), Some(&"priority=member"), "{written}");
    let mark = lines
        .get(2)
        .and_then(|line| line.strip_prefix("mark="))
        .map(std::path::PathBuf::from)
        .expect("the command has a TEST_LOCK_MARK");
    assert!(mark.starts_with(&task_dir), "{}", mark.display());
}

#[tokio::test]
async fn a_step_check_waiting_in_line_is_not_timed_out() {
    let dir = tempfile::TempDir::new().unwrap();
    let worktree = dir.path().join("worktree");
    let task_dir = dir.path().join("task");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&task_dir).unwrap();

    let command = "printf waiting > \"$TEST_LOCK_MARK\"; sleep 3; printf held > \"$TEST_LOCK_MARK\"";
    let step = step_with_command("1.1", "Step", command);
    let mut job = check_job(&worktree, &task_dir, step, command.to_owned(), Duration::from_millis(5));
    job.check_seconds = 1;

    let batch = run_command_checks(job).await;
    let records = batch.records.unwrap();
    assert_eq!(records.len(), 1, "one record for the one command");
    assert_eq!(records[0].state, JudgementState::Confirmed, "{:?}", records[0].reason);
}

#[tokio::test]
async fn a_step_check_that_runs_past_its_time_after_the_lock_is_still_a_mismatch() {
    let dir = tempfile::TempDir::new().unwrap();
    let worktree = dir.path().join("worktree");
    let task_dir = dir.path().join("task");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&task_dir).unwrap();

    let command = "printf held > \"$TEST_LOCK_MARK\"; sleep 3";
    let step = step_with_command("1.1", "Step", command);
    let mut job = check_job(&worktree, &task_dir, step, command.to_owned(), Duration::from_millis(5));
    job.check_seconds = 1;

    let batch = run_command_checks(job).await;
    let records = batch.records.unwrap();
    assert_eq!(records.len(), 1, "one record for the one command");
    assert_eq!(records[0].state, JudgementState::Mismatch);
    assert_eq!(records[0].reason.as_deref(), Some("ran past 1 seconds"));
}

#[tokio::test]
async fn a_step_check_with_a_test_lock_mark_of_its_own_is_watched_on_that_mark() {
    let dir = tempfile::TempDir::new().unwrap();
    let worktree = dir.path().join("worktree");
    let task_dir = dir.path().join("task");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&task_dir).unwrap();

    // The job already names a mark file. The command gets the check's own mark from its environment, and the
    // watcher must read that same file, so the wait in line is seen and does not count towards `check_seconds`.
    let command = "printf waiting > \"$TEST_LOCK_MARK\"; sleep 3; printf held > \"$TEST_LOCK_MARK\"";
    let step = step_with_command("1.1", "Step", command);
    let mut job = check_job(&worktree, &task_dir, step, command.to_owned(), Duration::from_millis(5));
    job.check_seconds = 1;
    job.envs.push((
        "TEST_LOCK_MARK".to_owned(),
        task_dir.join("other.mark").display().to_string(),
    ));

    let batch = run_command_checks(job).await;
    let records = batch.records.unwrap();
    assert_eq!(records.len(), 1, "one record for the one command");
    assert_eq!(records[0].state, JudgementState::Confirmed, "{:?}", records[0].reason);
}

#[tokio::test]
async fn a_stale_waiting_mark_of_an_earlier_run_is_removed_before_the_check_starts() {
    let dir = tempfile::TempDir::new().unwrap();
    let worktree = dir.path().join("worktree");
    let task_dir = dir.path().join("task");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&task_dir).unwrap();
    // An earlier run left `waiting` behind: the check must not inherit a wait it is not in.
    std::fs::write(task_dir.join("check-lock.mark"), "waiting").unwrap();

    let command = "sleep 3";
    let step = step_with_command("1.1", "Step", command);
    let mut job = check_job(&worktree, &task_dir, step, command.to_owned(), Duration::from_millis(5));
    job.check_seconds = 1;
    job.lock_wait_limit = Duration::from_secs(2);

    let batch = run_command_checks(job).await;
    let records = batch.records.unwrap();
    assert_eq!(records.len(), 1, "one record for the one command");
    assert_eq!(records[0].state, JudgementState::Mismatch, "{:?}", records[0].reason);
    assert_eq!(records[0].reason.as_deref(), Some("ran past 1 seconds"));
}

#[tokio::test]
async fn a_step_check_whose_command_never_writes_its_mark_keeps_the_plain_time_bound() {
    let dir = tempfile::TempDir::new().unwrap();
    let worktree = dir.path().join("worktree");
    let task_dir = dir.path().join("task");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&task_dir).unwrap();

    // The command has the mark variable but never creates the file: nothing says it waits in line, so its time counts.
    let command = "sleep 3";
    let step = step_with_command("1.1", "Step", command);
    let mut job = check_job(&worktree, &task_dir, step, command.to_owned(), Duration::from_millis(5));
    job.check_seconds = 1;

    let batch = run_command_checks(job).await;
    let records = batch.records.unwrap();
    assert_eq!(records.len(), 1, "one record for the one command");
    assert_eq!(records[0].state, JudgementState::Mismatch, "{:?}", records[0].reason);
    assert_eq!(records[0].reason.as_deref(), Some("ran past 1 seconds"));
}

#[tokio::test]
async fn a_step_check_stopped_in_line_for_the_test_lock_is_not_left_running() {
    let dir = tempfile::TempDir::new().unwrap();
    let worktree = dir.path().join("worktree");
    let task_dir = dir.path().join("task");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&task_dir).unwrap();

    // `exec` makes the command's own process the sleeping one, so its pid is the one that must be gone.
    let pid_file = task_dir.join("pid");
    let command = format!(
        "printf waiting > \"$TEST_LOCK_MARK\"; echo $$ > {}; exec sleep 10",
        pid_file.display()
    );
    let step = step_with_command("1.1", "Step", &command);
    let mut job = check_job(&worktree, &task_dir, step, command.clone(), Duration::from_millis(5));
    job.lock_wait_limit = Duration::from_secs(1);

    let batch = run_command_checks(job).await;
    let records = batch.records.unwrap();
    assert_eq!(records[0].state, JudgementState::Declared, "{:?}", records[0].reason);
    let pid = std::fs::read_to_string(&pid_file).unwrap().trim().to_owned();
    assert!(
        !std::path::Path::new("/proc").join(&pid).exists(),
        "process {pid} still runs after its check was stopped"
    );
}

/// Counts the `plan_check_not_judged` events that reach the subscriber it is installed in.
#[derive(Clone, Default)]
struct NotJudgedEvents(std::sync::Arc<std::sync::Mutex<usize>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for NotJudgedEvents {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        /// The `event` field of one event.
        #[derive(Default)]
        struct Fields {
            /// The event name, as the log declares it.
            event: String,
        }
        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                if field.name() == "event" {
                    value.clone_into(&mut self.event);
                }
            }
        }
        let mut fields = Fields::default();
        event.record(&mut fields);
        if fields.event == agent_core::log::LogEvent::PlanCheckNotJudged.as_str() {
            *self.0.lock().unwrap() += 1;
        }
    }
}

#[tokio::test]
async fn a_step_check_waiting_in_line_past_the_limit_is_not_judged() {
    let dir = tempfile::TempDir::new().unwrap();
    let worktree = dir.path().join("worktree");
    let task_dir = dir.path().join("task");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&task_dir).unwrap();

    let command = "printf waiting > \"$TEST_LOCK_MARK\"; sleep 10";
    let step = step_with_command("1.1", "Step", command);
    let mut job = check_job(&worktree, &task_dir, step, command.to_owned(), Duration::from_millis(5));
    job.lock_wait_limit = Duration::from_secs(2);

    let not_judged = NotJudgedEvents::default();
    let batch = {
        use tracing_subscriber::layer::SubscriberExt;
        let _installed = tracing::subscriber::set_default(tracing_subscriber::registry().with(not_judged.clone()));
        run_command_checks(job).await
    };
    let records = batch.records.unwrap();
    assert_eq!(records.len(), 1, "one record for the one command");
    assert_eq!(records[0].state, JudgementState::Declared, "{:?}", records[0].reason);
    assert!(
        records[0]
            .reason
            .as_deref()
            .is_some_and(|reason| reason.starts_with("not judged: waited")),
        "{:?}",
        records[0].reason
    );
    assert_eq!(*not_judged.0.lock().unwrap(), 1, "one plan_check_not_judged event");
}

#[tokio::test]
async fn a_step_check_in_a_verified_checkout_gets_its_mark_in_that_checkout() {
    let daemon = with_bounces(&solo_state(), 0);
    let worktree = daemon.scenario(1, "done");
    std::fs::write(worktree.join("committed.txt"), "judged").unwrap();
    for args in [vec!["init", "-q"], vec!["add", "-A"], vec!["commit", "-qm", "Initial"]] {
        let output = std::process::Command::new("git")
            .current_dir(&worktree)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    let (owner, _sinks) = daemon.bare_owner().await;
    let directory = AbsolutePath::from_str(worktree.to_str().unwrap()).unwrap();
    let checkout = owner.prepare_judged_checkout(&task(1), &directory).await.unwrap();
    let temporary = checkout.checkout().temporary().as_path().to_owned();

    let task_dir = daemon.home.task_dir(&task(1));
    let seen = task_dir.join("mark-path.txt");
    let text = format!(
        "1. Checks\n[x] 1.1 Note the mark\n    Check: /bin/sh -c 'printf \"%s\" \"$TEST_LOCK_MARK\" > {}'\n",
        seen.display()
    );
    let job = multi_check_job_with_history(&worktree, &task_dir, &text, Duration::ZERO, History::disabled());
    let records = super::run_command_checks_in_checkout(super::PlanJob { job, checkout })
        .await
        .records
        .unwrap();

    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].state, JudgementState::Confirmed, "{:?}", records[0].reason);
    let mark = std::path::PathBuf::from(std::fs::read_to_string(&seen).unwrap());
    assert_eq!(mark, temporary.join("check-lock.mark"));
}

/// The `step` and `waited_seconds` fields of each `plan_check_not_judged` event that reaches the subscriber.
#[derive(Clone, Default)]
struct NotJudgedFields(std::sync::Arc<std::sync::Mutex<Vec<(String, u64)>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for NotJudgedFields {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        /// The fields of one event that the log contract names.
        #[derive(Default)]
        struct Fields {
            /// The event name, as the log declares it.
            event: String,
            /// The step the check belongs to.
            step: String,
            /// The limit the wait was stopped at, in seconds.
            waited_seconds: Option<u64>,
        }
        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "step" {
                    self.step = format!("{value:?}");
                }
            }
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                if field.name() == "event" {
                    value.clone_into(&mut self.event);
                }
            }
            fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
                if field.name() == "waited_seconds" {
                    self.waited_seconds = Some(value);
                }
            }
        }
        let mut fields = Fields::default();
        event.record(&mut fields);
        if fields.event == agent_core::log::LogEvent::PlanCheckNotJudged.as_str() {
            let waited = fields.waited_seconds.unwrap_or(u64::MAX);
            self.0.lock().unwrap().push((fields.step, waited));
        }
    }
}

#[tokio::test]
async fn a_step_check_not_judged_logs_its_step_and_its_limit() {
    let dir = tempfile::TempDir::new().unwrap();
    let worktree = dir.path().join("worktree");
    let task_dir = dir.path().join("task");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&task_dir).unwrap();

    let command = "printf waiting > \"$TEST_LOCK_MARK\"; sleep 10";
    let step = step_with_command("1.1", "Step", command);
    let mut job = check_job(&worktree, &task_dir, step, command.to_owned(), Duration::from_millis(5));
    job.lock_wait_limit = Duration::from_secs(2);

    let fields = NotJudgedFields::default();
    let batch = {
        use tracing_subscriber::layer::SubscriberExt;
        let _installed = tracing::subscriber::set_default(tracing_subscriber::registry().with(fields.clone()));
        run_command_checks(job).await
    };
    let records = batch.records.unwrap();
    assert_eq!(records[0].state, JudgementState::Declared, "{:?}", records[0].reason);
    assert_eq!(
        *fields.0.lock().unwrap(),
        vec![("1.1".to_owned(), 2)],
        "one event, with its step and the limit in seconds"
    );
}

/// Makes `dir` a git repository whose one commit holds the files a check reads.
fn commit_check_inputs(dir: &std::path::Path) {
    for args in [
        vec!["init", "-q", "-b", "main"],
        vec!["add", "-A"],
        vec!["commit", "-q", "-m", "Commit the check inputs"],
    ] {
        let output = std::process::Command::new("git")
            .current_dir(dir)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
}

#[tokio::test]
async fn an_over_limit_wait_of_a_step_check_under_bounces_is_declared_and_sends_nothing_back() {
    use agent_core::decide::outcome::{Classified, ExitStatus, RunFinish, StoppedBy};
    use agent_core::state::{NewRun, RunEnd};
    use agent_core::status::RunOutcome;
    use agent_runtime::run::{FinishedRun, Progress};

    let daemon = with_bounces(&solo_state(), 1);
    let dir = daemon.scenario(1, "done");
    std::fs::create_dir_all(dir.join(".agent")).unwrap();
    std::fs::write(
        dir.join(".agent/plan.md"),
        "Finish it.\n\n1. Work\n[x] 1.1 Command\n    Check: /bin/sh -c 'printf waiting > \"$TEST_LOCK_MARK\"; sleep 10'\n",
    )
    .unwrap();
    commit_check_inputs(&dir);

    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.check_lock_wait_limit = Duration::from_secs(2);
    let run_id: agent_core::ids::RunId = "run-20261122-060000-abcd".parse().unwrap();
    owner
        .parts
        .state
        .begin_run(
            &task(1),
            NewRun {
                id: run_id,
                at: at(0),
                session: None,
                rounds: Vec::new(),
            },
        )
        .unwrap();
    owner
        .parts
        .state
        .find_task_mut(&task(1))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();

    owner
        .finished(
            &task(1),
            FinishedRun {
                classified: Classified {
                    end: RunEnd::Reported {
                        outcome: RunOutcome::Done,
                    },
                    pause: None,
                },
                finish: RunFinish {
                    exit: ExitStatus::Code(0),
                    stopped_by: StoppedBy::Nobody,
                },
                progress: Progress::Made,
                used_tool: true,
                session: None,
                final_message: Some("STATUS: DONE".to_owned()),
            },
        )
        .await
        .unwrap();

    let joined = owner.checks.join_next_with_id().await.expect("command check batch");
    owner.check_batch_done(joined).await.unwrap();

    let summaries = owner.task_plans.get(&task(1)).expect("cached task plan summaries");
    assert_eq!(summaries.len(), 1);
    assert_eq!(
        summaries[0].state,
        Some(agent_core::plan::judge::JudgementState::Declared),
        "{:?}",
        summaries[0].reason
    );
    assert!(
        summaries[0]
            .reason
            .as_deref()
            .is_some_and(|reason| reason.starts_with("not judged: waited")),
        "{:?}",
        summaries[0].reason
    );
    let sent_back = owner
        .parts
        .state
        .find_task(&task(1))
        .and_then(|found| found.member.plan().map(|keeping| keeping.sent_back() == 0));
    assert_eq!(sent_back, Some(true), "a check that was not judged sends nothing back");
}

/// The level and task of each `plan_check_not_judged` event that reaches the subscriber it is installed in.
#[derive(Clone, Default)]
struct NotJudgedLog(std::sync::Arc<std::sync::Mutex<Vec<(tracing::Level, String)>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for NotJudgedLog {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        /// The `event` and `task` fields of one event.
        #[derive(Default)]
        struct Fields {
            /// The event name, as the log declares it.
            event: String,
            /// The task the event is about, as the daemon writes it.
            task: String,
        }
        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "task" {
                    self.task = format!("{value:?}");
                }
            }
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                if field.name() == "event" {
                    value.clone_into(&mut self.event);
                }
            }
        }
        let mut fields = Fields::default();
        event.record(&mut fields);
        if fields.event == agent_core::log::LogEvent::PlanCheckNotJudged.as_str() {
            self.0.lock().unwrap().push((*event.metadata().level(), fields.task));
        }
    }
}

/// Produces the event `plan_check_not_judged` through a step check that waits in line for the test lock longer than its
/// limit, with its level and task checked, and records it in `observed` for the log-coverage tests. The limit is two
/// seconds, so the check is stopped at once.
pub(in crate::daemon::owner) async fn record_plan_check_not_judged(
    observed: &mut std::collections::BTreeSet<agent_core::log::LogEvent>,
) {
    use agent_core::log::LogEvent;
    use tracing_subscriber::layer::SubscriberExt;

    let dir = tempfile::TempDir::new().unwrap();
    let worktree = dir.path().join("worktree");
    let task_dir = dir.path().join("task");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&task_dir).unwrap();

    let command = "printf waiting > \"$TEST_LOCK_MARK\"; sleep 10";
    let step = step_with_command("1.1", "Step", command);
    let mut job = check_job(&worktree, &task_dir, step, command.to_owned(), Duration::from_millis(5));
    job.lock_wait_limit = Duration::from_secs(2);

    let logged = NotJudgedLog::default();
    let batch = {
        let _installed = tracing::subscriber::set_default(tracing_subscriber::registry().with(logged.clone()));
        run_command_checks(job).await
    };
    let records = batch.records.unwrap();
    assert_eq!(records[0].state, JudgementState::Declared, "{:?}", records[0].reason);

    let rows = logged.0.lock().unwrap().clone();
    let [(level, logged_task)] = rows.as_slice() else {
        panic!("one plan_check_not_judged event expected: {rows:?}");
    };
    assert_eq!(*level, tracing::Level::WARN);
    assert_eq!(logged_task, &task(1).to_string());
    observed.insert(LogEvent::PlanCheckNotJudged);
}

#[tokio::test]
async fn a_lost_step_is_told_with_the_title_its_plan_last_gave_it() {
    let prompts_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let texts =
        agent_runtime::harness_prompts::HarnessPrompts::load(&prompts_dir, &agent_core::config::Language::default())
            .await
            .unwrap();
    let kept: ItemId = "3.3".parse().unwrap();
    let forgotten: ItemId = "5.2".parse().unwrap();
    let reason = PlanReason::LostStep {
        steps: vec![kept, forgotten],
    };
    let lost = [agent_core::state::LostTitle {
        id: kept,
        title: "RED+GREEN: `resources_are_refused` — żółć".to_owned(),
    }];

    let rendered = super::render_correction_with(&texts, None, &reason, &[], &lost).unwrap();

    let base = super::correction(&texts, &reason).unwrap();
    assert!(rendered.starts_with(&base), "{rendered}");
    assert!(
        rendered
            .lines()
            .any(|line| line == "- 3.3 RED+GREEN: `resources_are_refused` — żółć"),
        "{rendered}"
    );
    assert!(!rendered.lines().any(|line| line.starts_with("- 5.2")), "{rendered}");
    assert_eq!(
        super::render_correction_with(&texts, None, &reason, &[], &[]).unwrap(),
        base
    );
}

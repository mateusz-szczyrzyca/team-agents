//! Blind proposal voting over the authenticated sockets: a supervisor records a hidden vote, the human sees every
//! vote, and the human's decision runs or rejects the proposal at once.
//!
//! These are RED tests for item 1.3: the `vote` and `proposals` commands are sent as raw JSON, so they compile before
//! their `Command` variants exist. They fail today because the daemon cannot decode the new commands into `Command`.

use super::*;

/// The same valid answer for direct execution and for a stored proposal.
fn answer() -> io::Result<Command> {
    Ok(Command::Answer(AnswerRequest {
        task: task(1),
        number: NonZeroU32::MIN,
        answers: vec![AnswerInput {
            question: NonZeroU32::MIN,
            verdict: Verdict::from_text("ok")
                .map_err(io::Error::other)?
                .ok_or_else(|| io::Error::other("missing verdict"))?,
        }]
        .try_into()
        .map_err(io::Error::other)?,
    }))
}

/// Sends a command given as raw JSON on `socket` under `credential` and returns the `result` of the response.
async fn send_command(
    socket: &mut RawConnection,
    credential: Option<&str>,
    command: serde_json::Value,
) -> io::Result<serde_json::Value> {
    let mut request = Request::new(
        RequestId(1),
        Client::Cli,
        Command::Status(StatusRequest { target: None }),
    );
    request.token = credential.map(|value| ControlToken::new(value.to_owned()));
    let mut envelope = serde_json::to_value(&request).map_err(io::Error::other)?;
    envelope["request"] = command;
    let mut line = serde_json::to_string(&envelope).map_err(io::Error::other)?;
    line.push('\n');
    crate::lines::write_line(&mut socket.writer, &line)
        .await
        .map_err(io::Error::other)?;
    let reply = tokio::time::timeout(PATIENCE, crate::lines::read_line(&mut socket.reader, 1 << 24))
        .await
        .map_err(io::Error::other)?
        .map_err(io::Error::other)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "response missing"))?;
    let frame: serde_json::Value = serde_json::from_str(&reply).map_err(io::Error::other)?;
    frame
        .get("result")
        .cloned()
        .ok_or_else(|| io::Error::other("response carries no result"))
}

/// Votes on `proposal` with `yes` and `reason` under `credential`.
async fn cast_vote(
    socket: &mut RawConnection,
    credential: Option<&str>,
    proposal: &str,
    yes: bool,
    reason: &str,
) -> io::Result<serde_json::Value> {
    send_command(
        socket,
        credential,
        serde_json::json!({"command": "vote", "proposal": proposal, "yes": yes, "reason": reason}),
    )
    .await
}

/// Lists the proposals visible to `credential`.
async fn list_proposals(socket: &mut RawConnection, credential: Option<&str>) -> io::Result<serde_json::Value> {
    send_command(socket, credential, serde_json::json!({"command": "proposals"})).await
}

/// The proposals-reply entry for the proposal `id`, so a test can inspect its `votes`, `missing` and `resolved`.
fn proposal_entry(result: &serde_json::Value, id: &str) -> io::Result<serde_json::Value> {
    result["reply"]["proposals"]
        .as_array()
        .ok_or_else(|| io::Error::other("reply carries no proposals array"))?
        .iter()
        .find(|entry| entry["proposal"]["id"] == id)
        .cloned()
        .ok_or_else(|| io::Error::other(format!("proposal {id} is absent")))
}

/// Files alpha's answer; with two supervisors it is retained as proposal `P-1`.
async fn propose(socket: &mut RawConnection, alpha: &str) -> io::Result<()> {
    let outcome = request(socket, Some(alpha), answer()?).await?;
    assert!(
        matches!(
            outcome,
            Outcome::Ok {
                reply: Reply::Proposed { .. }
            }
        ),
        "alpha's answer must become a proposal: {outcome:?}"
    );
    Ok(())
}

/// A supervisor may cast one vote; a second vote on the same proposal is refused with a message.
#[tokio::test]
async fn a_supervisor_votes_once() -> io::Result<()> {
    let mut f = setup(&solo_state(), true).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut proposer = connect(&f.home.supervisor_socket_file()).await?;
    propose(&mut proposer, &alpha).await?;
    let beta = token(&f, "supervisors/beta/token")?;
    let mut participant = connect(&f.home.supervisor_socket_file()).await?;
    let first = cast_vote(&mut participant, Some(&beta), "P-1", true, "yes from beta").await?;
    assert_eq!(first["status"], "ok", "a supervisor's first vote is accepted: {first}");
    let second = cast_vote(&mut participant, Some(&beta), "P-1", false, "changed my mind").await?;
    assert_eq!(second["status"], "error", "a second vote is refused: {second}");
    assert_eq!(second["error"]["kind"], "refused");
    assert!(
        !second["error"]["message"].as_str().unwrap_or_default().is_empty(),
        "the refusal says why: {second}"
    );
    f.stop().await.map_err(io::Error::other)
}

/// A vote that names a proposal no one filed is refused.
#[tokio::test]
async fn a_vote_on_an_unknown_proposal_is_refused() -> io::Result<()> {
    let mut f = setup(&solo_state(), true).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut proposer = connect(&f.home.supervisor_socket_file()).await?;
    propose(&mut proposer, &alpha).await?;
    let beta = token(&f, "supervisors/beta/token")?;
    let mut participant = connect(&f.home.supervisor_socket_file()).await?;
    let outcome = cast_vote(&mut participant, Some(&beta), "P-999", true, "voting on nothing").await?;
    assert_eq!(
        outcome["status"], "error",
        "an unknown proposal cannot be voted on: {outcome}"
    );
    assert_eq!(outcome["error"]["kind"], "refused");
    assert!(
        !outcome["error"]["message"].as_str().unwrap_or_default().is_empty(),
        "the refusal says why: {outcome}"
    );
    f.stop().await.map_err(io::Error::other)
}

/// The supervisor who made the proposal has voted by making it and may not vote again.
#[tokio::test]
async fn the_proposer_cannot_vote() -> io::Result<()> {
    let mut f = setup(&solo_state(), true).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut proposer = connect(&f.home.supervisor_socket_file()).await?;
    propose(&mut proposer, &alpha).await?;
    let outcome = cast_vote(&mut proposer, Some(&alpha), "P-1", true, "I made it").await?;
    assert_eq!(
        outcome["status"], "error",
        "the proposer already voted by proposing: {outcome}"
    );
    assert_eq!(outcome["error"]["kind"], "refused");
    f.stop().await.map_err(io::Error::other)
}

/// Before the outcome a supervisor sees only its own vote; the others and their reasons stay hidden, and `missing`
/// counts the supervisors who have not voted.
#[tokio::test]
async fn a_supervisor_sees_no_other_vote_before_the_outcome() -> io::Result<()> {
    let mut f = setup(&solo_state(), true).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut proposer = connect(&f.home.supervisor_socket_file()).await?;
    propose(&mut proposer, &alpha).await?;
    let secret = "beta-only-reason-6a1c";

    let before = list_proposals(&mut proposer, Some(&alpha)).await?;
    assert_eq!(before["status"], "ok", "alpha lists proposals: {before}");
    assert_eq!(
        proposal_entry(&before, "P-1")?["missing"].as_u64(),
        Some(1),
        "beta has not voted yet: {before}"
    );

    let beta = token(&f, "supervisors/beta/token")?;
    let mut participant = connect(&f.home.supervisor_socket_file()).await?;
    let cast = cast_vote(&mut participant, Some(&beta), "P-1", false, secret).await?;
    assert_eq!(cast["status"], "ok", "beta's vote is recorded: {cast}");

    let seen_by_alpha = list_proposals(&mut proposer, Some(&alpha)).await?;
    let entry_alpha = proposal_entry(&seen_by_alpha, "P-1")?;
    let votes_alpha = entry_alpha["proposal"]["votes"]
        .as_array()
        .ok_or_else(|| io::Error::other("alpha sees no votes array"))?;
    assert_eq!(votes_alpha.len(), 1, "alpha sees only its own vote before the outcome");
    assert_eq!(votes_alpha[0]["by"].as_str(), Some("supervisor:alpha"));
    assert_eq!(entry_alpha["missing"].as_u64(), Some(0), "both supervisors have voted");
    let alpha_json = serde_json::to_string(&entry_alpha).map_err(io::Error::other)?;
    assert!(
        !alpha_json.contains(secret),
        "alpha must not see beta's reason: {alpha_json}"
    );

    let seen_by_beta = list_proposals(&mut participant, Some(&beta)).await?;
    let entry_beta = proposal_entry(&seen_by_beta, "P-1")?;
    let votes_beta = entry_beta["proposal"]["votes"]
        .as_array()
        .ok_or_else(|| io::Error::other("beta sees no votes array"))?;
    assert_eq!(votes_beta.len(), 1, "beta sees only its own vote before the outcome");
    assert_eq!(votes_beta[0]["by"].as_str(), Some("supervisor:beta"));
    assert_eq!(votes_beta[0]["reason"].as_str(), Some(secret));
    assert_eq!(
        entry_beta["resolved"].as_bool(),
        Some(false),
        "the outcome is not reached yet"
    );
    f.stop().await.map_err(io::Error::other)
}

/// The human is never blind: every vote, with its reason, is shown on the owner socket.
#[tokio::test]
async fn the_human_sees_every_vote() -> io::Result<()> {
    let mut f = setup(&solo_state(), true).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut proposer = connect(&f.home.supervisor_socket_file()).await?;
    propose(&mut proposer, &alpha).await?;
    let beta = token(&f, "supervisors/beta/token")?;
    let mut participant = connect(&f.home.supervisor_socket_file()).await?;
    let secret = "beta-reason-visible-to-human-2b7";
    cast_vote(&mut participant, Some(&beta), "P-1", false, secret).await?;

    let owner = token(&f, "control.token")?;
    let mut human = connect(&f.home.socket_file()).await?;
    let seen = list_proposals(&mut human, Some(&owner)).await?;
    assert_eq!(seen["status"], "ok", "the owner lists proposals: {seen}");
    let entry_human = proposal_entry(&seen, "P-1")?;
    let votes = entry_human["proposal"]["votes"]
        .as_array()
        .ok_or_else(|| io::Error::other("the human sees no votes array"))?;
    assert_eq!(votes.len(), 2, "the human sees alpha and beta: {votes:?}");
    let authors: Vec<&str> = votes.iter().filter_map(|v| v["by"].as_str()).collect();
    assert!(
        authors.contains(&"supervisor:alpha"),
        "alpha's vote is shown: {authors:?}"
    );
    assert!(
        authors.contains(&"supervisor:beta"),
        "beta's vote is shown: {authors:?}"
    );
    let human_json = serde_json::to_string(&entry_human).map_err(io::Error::other)?;
    assert!(
        human_json.contains(secret),
        "the human sees beta's reason: {human_json}"
    );
    f.stop().await.map_err(io::Error::other)
}

/// Once the outcome is reached the blindness lifts: a supervisor sees every vote, and a further vote is refused.
#[tokio::test]
async fn every_vote_is_shown_after_the_outcome() -> io::Result<()> {
    let mut f = setup(&solo_state(), true).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut proposer = connect(&f.home.supervisor_socket_file()).await?;
    propose(&mut proposer, &alpha).await?;
    let beta = token(&f, "supervisors/beta/token")?;
    let mut participant = connect(&f.home.supervisor_socket_file()).await?;
    let beta_secret = "beta-no-7d3";
    cast_vote(&mut participant, Some(&beta), "P-1", false, beta_secret).await?;

    let owner = token(&f, "control.token")?;
    let mut human = connect(&f.home.socket_file()).await?;
    let human_secret = "human-rejects-4k9";
    let rejected = cast_vote(&mut human, Some(&owner), "P-1", false, human_secret).await?;
    assert_eq!(rejected["status"], "ok", "the human's no is recorded: {rejected}");
    assert!(
        member_one(&f.state()).open_question().is_some(),
        "a rejection does not answer the task, so its question stays open"
    );

    let seen = list_proposals(&mut proposer, Some(&alpha)).await?;
    let entry_after = proposal_entry(&seen, "P-1")?;
    assert_eq!(
        entry_after["resolved"].as_bool(),
        Some(true),
        "the human's no resolved it"
    );
    let votes = entry_after["proposal"]["votes"]
        .as_array()
        .ok_or_else(|| io::Error::other("alpha sees no votes array after the outcome"))?;
    assert_eq!(votes.len(), 3, "alpha now sees every vote: {votes:?}");
    let after_json = serde_json::to_string(&entry_after).map_err(io::Error::other)?;
    assert!(
        after_json.contains(beta_secret),
        "beta's reason is now visible: {after_json}"
    );
    assert!(
        after_json.contains(human_secret),
        "the human's reason is visible: {after_json}"
    );

    let further = cast_vote(&mut participant, Some(&beta), "P-1", true, "too late").await?;
    assert_eq!(
        further["status"], "error",
        "no vote is accepted after the outcome: {further}"
    );
    assert_eq!(further["error"]["kind"], "refused");
    f.stop().await.map_err(io::Error::other)
}

/// The human's yes runs the proposal at once: the task's open question is answered; a single supervisor's yes is not
/// enough, and the human's yes vote is persisted on a proposal that is no longer open.
#[tokio::test]
async fn the_humans_yes_runs_the_proposal_at_once() -> io::Result<()> {
    let mut f = setup(&solo_state(), true).await?;
    assert!(
        member_one(&f.state()).open_question().is_some(),
        "task 1 has an open question before any vote"
    );
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut proposer = connect(&f.home.supervisor_socket_file()).await?;
    propose(&mut proposer, &alpha).await?;

    let beta = token(&f, "supervisors/beta/token")?;
    let mut participant = connect(&f.home.supervisor_socket_file()).await?;
    let yes_beta = cast_vote(&mut participant, Some(&beta), "P-1", true, "beta agrees").await?;
    assert_eq!(yes_beta["status"], "ok", "beta's yes is recorded: {yes_beta}");
    assert!(
        member_one(&f.state()).open_question().is_some(),
        "beta's yes alone does not run the proposal"
    );

    let owner = token(&f, "control.token")?;
    let mut human = connect(&f.home.socket_file()).await?;
    let yes_owner = cast_vote(&mut human, Some(&owner), "P-1", true, "human approves").await?;
    assert_eq!(yes_owner["status"], "ok", "the human's yes is accepted: {yes_owner}");
    assert_eq!(
        member_one(&f.state()).open_question(),
        None,
        "the human's yes runs the answer at once"
    );

    let seen = list_proposals(&mut human, Some(&owner)).await?;
    let entry_final = proposal_entry(&seen, "P-1")?;
    assert_eq!(
        entry_final["resolved"].as_bool(),
        Some(true),
        "the proposal is no longer open"
    );
    let votes = entry_final["proposal"]["votes"]
        .as_array()
        .ok_or_else(|| io::Error::other("no votes array on the resolved proposal"))?;
    let human_yes = votes
        .iter()
        .any(|v| v["by"].as_str() == Some("human") && v["yes"].as_bool() == Some(true));
    assert!(human_yes, "the human's yes vote is persisted: {votes:?}");
    f.stop().await.map_err(io::Error::other)
}

/// A supervisor who has not voted cannot vote once the human has decided the proposal.
#[tokio::test]
async fn a_resolved_proposal_refuses_a_supervisor_who_has_not_voted() -> io::Result<()> {
    let mut f = setup(&solo_state(), true).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut proposer = connect(&f.home.supervisor_socket_file()).await?;
    propose(&mut proposer, &alpha).await?;
    let owner = token(&f, "control.token")?;
    let mut human = connect(&f.home.socket_file()).await?;
    let rejected = cast_vote(&mut human, Some(&owner), "P-1", false, "no").await?;
    assert_eq!(rejected["status"], "ok", "the human's no resolves it: {rejected}");

    let beta = token(&f, "supervisors/beta/token")?;
    let mut participant = connect(&f.home.supervisor_socket_file()).await?;
    let late = cast_vote(&mut participant, Some(&beta), "P-1", true, "too late").await?;
    assert_eq!(
        late["status"], "error",
        "beta never voted, yet the outcome is final: {late}"
    );
    assert_eq!(late["error"]["kind"], "refused");
    f.stop().await.map_err(io::Error::other)
}

/// A human's yes for a proposal whose question was answered meanwhile is refused and the refusal is recorded.
#[tokio::test]
async fn a_human_yes_on_a_gone_target_is_refused_and_recorded() -> io::Result<()> {
    let mut f = setup(&solo_state(), true).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut proposer = connect(&f.home.supervisor_socket_file()).await?;
    propose(&mut proposer, &alpha).await?;
    let owner = token(&f, "control.token")?;
    let mut human = connect(&f.home.socket_file()).await?;
    let answered = request(&mut human, Some(&owner), answer()?).await?;
    assert!(
        matches!(answered, Outcome::Ok { .. }),
        "the human answers the question directly: {answered:?}"
    );

    let outcome = cast_vote(&mut human, Some(&owner), "P-1", true, "approve").await?;
    assert_eq!(outcome["status"], "error", "a gone target is not run: {outcome}");
    assert_eq!(outcome["error"]["kind"], "refused");
    let entries = room(&f).await?;
    assert!(
        entries
            .iter()
            .any(|entry| entry.text.as_str().contains("proposal P-1 dropped")),
        "the dropped proposal is recorded in the room"
    );
    f.stop().await.map_err(io::Error::other)
}

/// A proposal whose encoding leaves no room for a human's decision is refused when it is filed.
#[tokio::test]
async fn a_proposal_near_the_budget_is_refused_so_the_human_can_decide() -> io::Result<()> {
    use agent_core::protocol::RunRequest;
    use agent_core::state::{MergeMode, TaskListText};

    let mut f = setup_with(&solo_state(), RUN_SUPERVISORS).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut proposer = connect(&f.home.supervisor_socket_file()).await?;
    let oversized = Command::Run(RunRequest {
        allow_unpushed_base: false,
        repo: repo(),
        checkout: abs(f.home.root()),
        agents: vec!["claude-1".parse().map_err(io::Error::other)?]
            .try_into()
            .map_err(io::Error::other)?,
        task_list: TaskListText::new("a".repeat(1_048_000)).map_err(io::Error::other)?,
        coordinator: None,
        merge: MergeMode::Autopilot,
    });
    let outcome = request(&mut proposer, Some(&alpha), oversized).await?;
    assert!(
        matches!(&outcome, Outcome::Error { error } if error.kind == FailureKind::Refused),
        "a proposal that fills the budget must be refused: {outcome:?}"
    );
    assert!(f.state().proposals().is_empty(), "nothing is retained");
    f.stop().await.map_err(io::Error::other)
}

/// A large but admitted proposal still takes the human's rejection with a long reason.
#[tokio::test]
async fn a_large_proposal_still_takes_the_humans_no() -> io::Result<()> {
    use agent_core::protocol::RunRequest;
    use agent_core::state::{MergeMode, TaskListText};

    let mut f = setup_with(&solo_state(), RUN_SUPERVISORS).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut proposer = connect(&f.home.supervisor_socket_file()).await?;
    let large = Command::Run(RunRequest {
        allow_unpushed_base: false,
        repo: repo(),
        checkout: abs(f.home.root()),
        agents: vec!["claude-1".parse().map_err(io::Error::other)?]
            .try_into()
            .map_err(io::Error::other)?,
        task_list: TaskListText::new("a".repeat(900_000)).map_err(io::Error::other)?,
        coordinator: None,
        merge: MergeMode::Autopilot,
    });
    let filed = request(&mut proposer, Some(&alpha), large).await?;
    assert!(
        matches!(
            filed,
            Outcome::Ok {
                reply: Reply::Proposed { .. }
            }
        ),
        "a large proposal within the budget is filed: {filed:?}"
    );
    let owner = token(&f, "control.token")?;
    let mut human = connect(&f.home.socket_file()).await?;
    let rejected = cast_vote(&mut human, Some(&owner), "P-1", false, &"r".repeat(4000)).await?;
    assert_eq!(rejected["status"], "ok", "the human's no is recorded: {rejected}");
    f.stop().await.map_err(io::Error::other)
}

/// A proposal filed just under the supervisors' budget leaves room only in the reserve: the human's no with a long
/// reason is accepted, although the same vote would not fit in the budget that proposals and supervisor votes share.
#[tokio::test]
async fn a_human_no_fits_in_the_reserve_kept_from_proposals() -> io::Result<()> {
    use agent_core::protocol::RunRequest;
    use agent_core::state::{MergeMode, TaskListText};

    let mut f = setup_with(&solo_state(), RUN_SUPERVISORS).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut proposer = connect(&f.home.supervisor_socket_file()).await?;
    let near_budget = Command::Run(RunRequest {
        allow_unpushed_base: false,
        repo: repo(),
        checkout: abs(f.home.root()),
        agents: vec!["claude-1".parse().map_err(io::Error::other)?]
            .try_into()
            .map_err(io::Error::other)?,
        task_list: TaskListText::new("a".repeat(980_000)).map_err(io::Error::other)?,
        coordinator: None,
        merge: MergeMode::Autopilot,
    });
    let filed = request(&mut proposer, Some(&alpha), near_budget).await?;
    assert!(
        matches!(
            filed,
            Outcome::Ok {
                reply: Reply::Proposed { .. }
            }
        ),
        "a proposal just under the supervisors' budget is filed: {filed:?}"
    );
    let owner = token(&f, "control.token")?;
    let mut human = connect(&f.home.socket_file()).await?;
    let rejected = cast_vote(&mut human, Some(&owner), "P-1", false, &"r".repeat(4000)).await?;
    assert_eq!(
        rejected["status"], "ok",
        "the human's no uses the reserve and is recorded: {rejected}"
    );
    f.stop().await.map_err(io::Error::other)
}

/// Two supervisors, alpha allowed to run changes, for proposals that carry a run request.
const RUN_SUPERVISORS: &str = "[supervisors.alpha]\ncli = \"claude\"\naccount = \"example\"\npermissions = [\"run\"]\n[supervisors.beta]\ncli = \"claude\"\naccount = \"example\"\n[accounts.example]\nowner = \"example\"\n";

/// The room names an open proposal and its proposer and command, without any vote or reason.
#[tokio::test]
async fn an_open_proposal_shows_no_vote_in_the_room() -> io::Result<()> {
    let mut f = setup(&solo_state(), true).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut proposer = connect(&f.home.supervisor_socket_file()).await?;
    propose(&mut proposer, &alpha).await?;
    let beta = token(&f, "supervisors/beta/token")?;
    let mut participant = connect(&f.home.supervisor_socket_file()).await?;
    let secret = "beta-room-secret-5f2";
    cast_vote(&mut participant, Some(&beta), "P-1", false, secret).await?;
    let entries = room(&f).await?;
    let open = entries
        .iter()
        .find(|entry| entry.kind == RoomKind::Action && entry.text.as_str().contains("P-1"))
        .ok_or_else(|| io::Error::other("the open proposal is not in the room"))?;
    for expected in ["P-1", "alpha", "answer"] {
        assert!(
            open.text.as_str().contains(expected),
            "missing {expected} in {:?}",
            open.text
        );
    }
    assert!(
        !open.text.as_str().contains(secret),
        "the open entry must not show a vote reason: {:?}",
        open.text
    );
    assert!(
        !open.text.as_str().contains("beta"),
        "the open entry must not name a voter: {:?}",
        open.text
    );
    f.stop().await.map_err(io::Error::other)
}

/// A human's yes resolves the proposal in the room with the outcome and every vote and reason.
#[tokio::test]
async fn a_resolved_proposal_shows_every_vote_and_reason() -> io::Result<()> {
    let mut f = setup(&solo_state(), true).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut proposer = connect(&f.home.supervisor_socket_file()).await?;
    propose(&mut proposer, &alpha).await?;
    let beta = token(&f, "supervisors/beta/token")?;
    let mut participant = connect(&f.home.supervisor_socket_file()).await?;
    let beta_reason = "b".repeat(4000);
    cast_vote(&mut participant, Some(&beta), "P-1", true, &beta_reason).await?;
    let owner = token(&f, "control.token")?;
    let mut human = connect(&f.home.socket_file()).await?;
    let human_reason = "human-approval-9d4";
    let decided = cast_vote(&mut human, Some(&owner), "P-1", true, human_reason).await?;
    assert_eq!(
        decided["status"], "ok",
        "the human's yes resolves the proposal: {decided}"
    );
    let entries = room(&f).await?;
    let resolution: Vec<&str> = entries
        .iter()
        .filter(|entry| entry.kind == RoomKind::Action && entry.text.as_str().contains("P-1"))
        .map(|entry| entry.text.as_str())
        .filter(|text| !text.contains("opened by"))
        .collect();
    let first = resolution
        .first()
        .ok_or_else(|| io::Error::other("the resolved proposal is not in the room"))?;
    assert!(first.contains("approved"), "the outcome is named first: {first:?}");
    let human_vote = format!("human yes {human_reason:?}");
    assert!(
        first.contains(&human_vote),
        "the human's vote and reason come first: {first:?}"
    );
    let expected = [
        "supervisor:alpha yes \"\"".to_owned(),
        format!("supervisor:beta yes {beta_reason:?}"),
        human_vote,
    ];
    for vote in &expected {
        assert!(
            resolution.iter().any(|text| text.contains(vote.as_str())),
            "missing vote {vote:?} in {resolution:?}"
        );
    }
    assert!(
        resolution.iter().all(|text| !text.contains("[truncated]")),
        "no vote is truncated: {resolution:?}"
    );
    f.stop().await.map_err(io::Error::other)
}

/// A human's no resolves the proposal in the room with the rejection and every vote and reason.
#[tokio::test]
async fn a_human_rejection_shows_every_vote_and_reason() -> io::Result<()> {
    let mut f = setup(&solo_state(), true).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut proposer = connect(&f.home.supervisor_socket_file()).await?;
    propose(&mut proposer, &alpha).await?;
    let beta = token(&f, "supervisors/beta/token")?;
    let mut participant = connect(&f.home.supervisor_socket_file()).await?;
    let beta_reason = "beta-dissent-3a8";
    cast_vote(&mut participant, Some(&beta), "P-1", false, beta_reason).await?;
    let owner = token(&f, "control.token")?;
    let mut human = connect(&f.home.socket_file()).await?;
    let human_reason = "human-dissent-8e2";
    let decided = cast_vote(&mut human, Some(&owner), "P-1", false, human_reason).await?;
    assert_eq!(
        decided["status"], "ok",
        "the human's no resolves the proposal: {decided}"
    );
    let entries = room(&f).await?;
    let resolution: Vec<&str> = entries
        .iter()
        .filter(|entry| entry.kind == RoomKind::Action && entry.text.as_str().contains("P-1"))
        .map(|entry| entry.text.as_str())
        .filter(|text| !text.contains("opened by"))
        .collect();
    let first = resolution
        .first()
        .ok_or_else(|| io::Error::other("the rejected proposal is not in the room"))?;
    assert!(first.contains("rejected"), "the outcome is named first: {first:?}");
    let human_vote = format!("human no {human_reason:?}");
    assert!(
        first.contains(&human_vote),
        "the human's vote and reason come first: {first:?}"
    );
    let expected = [
        "supervisor:alpha yes \"\"".to_owned(),
        format!("supervisor:beta no {beta_reason:?}"),
        human_vote,
    ];
    for vote in &expected {
        assert!(
            resolution.iter().any(|text| text.contains(vote.as_str())),
            "missing vote {vote:?} in {resolution:?}"
        );
    }
    f.stop().await.map_err(io::Error::other)
}

/// The resolution room entries of proposal `id`: action entries posted after its open entry.
fn resolution_entries<'a>(entries: &'a [RoomEntry], id: &str) -> Vec<&'a str> {
    let Some(open) = entries.iter().position(|entry| {
        entry.kind == RoomKind::Action && entry.text.as_str().contains(id) && entry.text.as_str().contains("opened by")
    }) else {
        return Vec::new();
    };
    entries
        .iter()
        .skip(open.saturating_add(1))
        .filter(|entry| entry.kind == RoomKind::Action)
        .map(|entry| entry.text.as_str())
        .collect()
}

/// The chunks of the vote line starting with `prefix`, in room order, joined back into one string.
fn joined_vote(resolution: &[&str], prefix: &str) -> Option<(String, usize)> {
    let start = resolution.iter().position(|text| text.starts_with(prefix))?;
    let chunks = &resolution[start..];
    Some((chunks.concat(), chunks.len()))
}

/// A near-16-KiB reason plus a later vote is split across room entries and every character is recoverable.
#[tokio::test]
async fn a_resolved_proposal_splits_a_long_reason_across_room_entries() -> io::Result<()> {
    let mut f = setup(&solo_state(), true).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut proposer = connect(&f.home.supervisor_socket_file()).await?;
    propose(&mut proposer, &alpha).await?;
    let beta = token(&f, "supervisors/beta/token")?;
    let mut participant = connect(&f.home.supervisor_socket_file()).await?;
    let beta_reason = "😀".repeat(4000);
    assert_eq!(beta_reason.len(), 16_000, "the reason is about 16 KiB of UTF-8");
    cast_vote(&mut participant, Some(&beta), "P-1", true, &beta_reason).await?;
    let owner = token(&f, "control.token")?;
    let mut human = connect(&f.home.socket_file()).await?;
    let human_reason = "human-after-long-reason-7c3";
    let decided = cast_vote(&mut human, Some(&owner), "P-1", true, human_reason).await?;
    assert_eq!(
        decided["status"], "ok",
        "the human's yes resolves the proposal: {decided}"
    );
    let entries = room(&f).await?;
    let resolution = resolution_entries(&entries, "P-1");
    let human_vote = format!("human yes {human_reason:?}");
    let first = resolution
        .first()
        .ok_or_else(|| io::Error::other("the resolved proposal is not in the room"))?;
    assert!(
        first.contains(&human_vote),
        "the human's vote survives the long reason: {first:?}"
    );
    let expected = format!("proposal P-1 vote supervisor:beta yes {beta_reason:?}");
    let (recovered, chunks) = joined_vote(&resolution, "proposal P-1 vote supervisor:beta yes")
        .ok_or_else(|| io::Error::other("beta's vote is not in the room"))?;
    assert!(
        chunks >= 2,
        "the 16 KiB reason must be split across room entries, got {chunks}"
    );
    assert_eq!(recovered, expected, "every chunk combines into the complete vote");
    assert!(
        resolution.iter().all(|text| !text.contains("[truncated]")),
        "no vote is truncated: {resolution:?}"
    );
    f.stop().await.map_err(io::Error::other)
}

/// A reason whose debug escaping crosses the entry limit is split across entries with every vote intact.
#[tokio::test]
async fn a_resolved_proposal_splits_an_escaped_reason_across_room_entries() -> io::Result<()> {
    let mut f = setup(&solo_state(), true).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut proposer = connect(&f.home.supervisor_socket_file()).await?;
    propose(&mut proposer, &alpha).await?;
    let beta = token(&f, "supervisors/beta/token")?;
    let mut participant = connect(&f.home.supervisor_socket_file()).await?;
    let beta_reason = "\u{1}".repeat(4000);
    assert!(
        format!("{beta_reason:?}").len() > 16_000,
        "the escaped reason crosses the entry limit"
    );
    cast_vote(&mut participant, Some(&beta), "P-1", true, &beta_reason).await?;
    let owner = token(&f, "control.token")?;
    let mut human = connect(&f.home.socket_file()).await?;
    let human_reason = "human-after-escaped-reason-4d8";
    let decided = cast_vote(&mut human, Some(&owner), "P-1", true, human_reason).await?;
    assert_eq!(
        decided["status"], "ok",
        "the human's yes resolves the proposal: {decided}"
    );
    let entries = room(&f).await?;
    let resolution = resolution_entries(&entries, "P-1");
    let human_vote = format!("human yes {human_reason:?}");
    let first = resolution
        .first()
        .ok_or_else(|| io::Error::other("the resolved proposal is not in the room"))?;
    assert!(
        first.contains(&human_vote),
        "the human's vote survives the escaped reason: {first:?}"
    );
    let expected = format!("proposal P-1 vote supervisor:beta yes {beta_reason:?}");
    let (recovered, chunks) = joined_vote(&resolution, "proposal P-1 vote supervisor:beta yes")
        .ok_or_else(|| io::Error::other("beta's vote is not in the room"))?;
    assert!(
        chunks >= 2,
        "the escaped reason must be split across room entries, got {chunks}"
    );
    assert_eq!(
        recovered, expected,
        "every chunk combines into the complete escaped vote"
    );
    let alpha_vote = "proposal P-1 vote supervisor:alpha yes \"\"";
    assert!(
        resolution.contains(&alpha_vote),
        "the other vote stays intact: {resolution:?}"
    );
    f.stop().await.map_err(io::Error::other)
}

/// Alpha and beta, both with their configured permissions, for the agreement tests.
const AGREEING_SUPERVISORS: &str = "[supervisors.alpha]\ncli = \"claude\"\naccount = \"example\"\npermissions = [\"answer\", \"stop\"]\n[supervisors.beta]\ncli = \"claude\"\naccount = \"example\"\n[accounts.example]\nowner = \"example\"\n";

/// Alpha without the `answer` permission, for the test that removes it before a run.
const ALPHA_WITHOUT_ANSWER: &str = "[supervisors.alpha]\ncli = \"claude\"\naccount = \"example\"\npermissions = [\"stop\"]\n[supervisors.beta]\ncli = \"claude\"\naccount = \"example\"\n[accounts.example]\nowner = \"example\"\n";

/// Stops the daemon of `f` and starts it again with `agreement` in `[supervision]` and the `supervisors` tables, so
/// the next requests see them. The proposals saved so far stay in the state file.
async fn restart_with(f: &mut Fixture, agreement: &str, supervisors: &str) -> io::Result<()> {
    f.stop().await.map_err(io::Error::other)?;
    fs::write(
        f.home.config_file(),
        format!(
            "{}\n[control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n[supervision]\nroom_keep = 20\nagreement = \"{agreement}\"\n{supervisors}",
            config(3)
        ),
    )?;
    f.shutdown = CancellationToken::new();
    f.start().await;
    wait_for_supervisor_socket(f).await
}

/// Waits until the restarted daemon has bound its supervisors' socket: `Fixture::start` waits only for the control
/// socket, which the daemon binds first, so a connection made at once can find no socket yet.
async fn wait_for_supervisor_socket(f: &Fixture) -> io::Result<()> {
    let socket = f.home.supervisor_socket_file();
    tokio::time::timeout(PATIENCE, async {
        while !socket.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .map_err(io::Error::other)
}

/// Under `consensus_or_human` the supervisor's yes that completes the agreement runs the proposal as its proposer:
/// the question is answered at once and the room records the run under alpha's name.
#[tokio::test]
async fn an_agreed_proposal_runs_as_the_proposer() -> io::Result<()> {
    let mut f = setup(&solo_state(), true).await?;
    restart_with(&mut f, "consensus_or_human", AGREEING_SUPERVISORS).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut proposer = connect(&f.home.supervisor_socket_file()).await?;
    propose(&mut proposer, &alpha).await?;

    let beta = token(&f, "supervisors/beta/token")?;
    let mut participant = connect(&f.home.supervisor_socket_file()).await?;
    let yes_beta = cast_vote(&mut participant, Some(&beta), "P-1", true, "beta agrees").await?;
    assert_eq!(yes_beta["status"], "ok", "beta's yes is recorded: {yes_beta}");
    assert_eq!(
        member_one(&f.state()).open_question(),
        None,
        "the agreed answer runs at once"
    );
    let entries = room(&f).await?;
    assert!(
        entries.iter().any(|entry| entry
            .text
            .as_str()
            .contains("P-1 agreed by the supervisors; executing answer as alpha")),
        "the run is recorded under the proposer's name"
    );
    f.stop().await.map_err(io::Error::other)
}

/// A permission the proposer lost before the agreement completes refuses the run: the proposal is dropped, the
/// question stays open and the room says so.
#[tokio::test]
async fn a_permission_removed_before_the_run_refuses_it() -> io::Result<()> {
    let mut f = setup(&solo_state(), true).await?;
    restart_with(&mut f, "consensus_or_human", AGREEING_SUPERVISORS).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut proposer = connect(&f.home.supervisor_socket_file()).await?;
    propose(&mut proposer, &alpha).await?;
    restart_with(&mut f, "consensus_or_human", ALPHA_WITHOUT_ANSWER).await?;

    let beta = token(&f, "supervisors/beta/token")?;
    let mut participant = connect(&f.home.supervisor_socket_file()).await?;
    let yes_beta = cast_vote(&mut participant, Some(&beta), "P-1", true, "beta agrees").await?;
    assert_eq!(yes_beta["status"], "error", "the run is refused: {yes_beta}");
    assert_eq!(yes_beta["error"]["kind"], "refused");
    assert!(
        member_one(&f.state()).open_question().is_some(),
        "the question stays open when the permission is gone"
    );
    let entries = room(&f).await?;
    assert!(
        entries
            .iter()
            .any(|entry| entry.text.as_str().contains("proposal P-1 dropped")),
        "the dropped proposal is recorded in the room"
    );
    f.stop().await.map_err(io::Error::other)
}

/// A proposal whose question the human answered meanwhile is dropped when the agreement completes: the refusal is
/// recorded and nothing runs.
#[tokio::test]
async fn a_proposal_for_an_answered_question_is_dropped() -> io::Result<()> {
    let mut f = setup(&solo_state(), true).await?;
    restart_with(&mut f, "consensus_or_human", AGREEING_SUPERVISORS).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut proposer = connect(&f.home.supervisor_socket_file()).await?;
    propose(&mut proposer, &alpha).await?;
    let owner = token(&f, "control.token")?;
    let mut human = connect(&f.home.socket_file()).await?;
    let answered = request(&mut human, Some(&owner), answer()?).await?;
    assert!(
        matches!(answered, Outcome::Ok { .. }),
        "the human answers the question directly: {answered:?}"
    );

    let beta = token(&f, "supervisors/beta/token")?;
    let mut participant = connect(&f.home.supervisor_socket_file()).await?;
    let yes_beta = cast_vote(&mut participant, Some(&beta), "P-1", true, "beta agrees").await?;
    assert_eq!(yes_beta["status"], "error", "the gone target is not run: {yes_beta}");
    assert_eq!(yes_beta["error"]["kind"], "refused");
    let entries = room(&f).await?;
    assert!(
        entries
            .iter()
            .any(|entry| entry.text.as_str().contains("proposal P-1 dropped")),
        "the dropped proposal is recorded in the room"
    );
    f.stop().await.map_err(io::Error::other)
}

/// Beta is declared before alpha, so beta leads under `lead` although alpha sorts first.
const BETA_DECLARED_FIRST: &str = "[supervisors.beta]\ncli = \"claude\"\naccount = \"example\"\n[supervisors.alpha]\ncli = \"claude\"\naccount = \"example\"\npermissions = [\"answer\", \"stop\"]\n[accounts.example]\nowner = \"example\"\n";

/// Three supervisors: a majority of all of them is two votes.
const THREE_SUPERVISORS: &str = "[supervisors.alpha]\ncli = \"claude\"\naccount = \"example\"\npermissions = [\"answer\", \"stop\"]\n[supervisors.beta]\ncli = \"claude\"\naccount = \"example\"\n[supervisors.gamma]\ncli = \"claude\"\naccount = \"example\"\n[accounts.example]\nowner = \"example\"\n";

/// Alpha is no longer configured: its proposal has no proposer left among the supervisors.
const BETA_AND_GAMMA: &str = "[supervisors.beta]\ncli = \"claude\"\naccount = \"example\"\n[supervisors.gamma]\ncli = \"claude\"\naccount = \"example\"\n[accounts.example]\nowner = \"example\"\n";

/// Under `lead` the first declared table leads, whatever its name: beta's yes runs alpha's proposal at once.
#[tokio::test]
async fn the_lead_is_the_first_declared_supervisor() -> io::Result<()> {
    let mut f = setup(&solo_state(), true).await?;
    restart_with(&mut f, "lead", BETA_DECLARED_FIRST).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut proposer = connect(&f.home.supervisor_socket_file()).await?;
    propose(&mut proposer, &alpha).await?;

    let beta = token(&f, "supervisors/beta/token")?;
    let mut lead = connect(&f.home.supervisor_socket_file()).await?;
    let yes_beta = cast_vote(&mut lead, Some(&beta), "P-1", true, "the lead agrees").await?;
    assert_eq!(yes_beta["status"], "ok", "the lead's yes is recorded: {yes_beta}");
    assert_eq!(
        member_one(&f.state()).open_question(),
        None,
        "the lead's yes runs the other supervisor's answer at once"
    );
    f.stop().await.map_err(io::Error::other)
}

/// Under `majority` with three supervisors, the proposer's yes and one more yes are more than half: it runs.
#[tokio::test]
async fn a_majority_of_all_supervisors_runs_the_proposal() -> io::Result<()> {
    let mut f = setup(&solo_state(), true).await?;
    restart_with(&mut f, "majority", THREE_SUPERVISORS).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut proposer = connect(&f.home.supervisor_socket_file()).await?;
    propose(&mut proposer, &alpha).await?;

    let beta = token(&f, "supervisors/beta/token")?;
    let mut participant = connect(&f.home.supervisor_socket_file()).await?;
    let yes_beta = cast_vote(&mut participant, Some(&beta), "P-1", true, "beta agrees").await?;
    assert_eq!(yes_beta["status"], "ok", "beta's yes is recorded: {yes_beta}");
    assert_eq!(
        member_one(&f.state()).open_question(),
        None,
        "two of three supervisors are a majority: the answer runs"
    );
    let listed = list_proposals(&mut participant, Some(&beta)).await?;
    assert_eq!(
        proposal_entry(&listed, "P-1")?["resolved"],
        true,
        "the outcome is shown"
    );
    f.stop().await.map_err(io::Error::other)
}

/// A proposal whose proposer is no longer configured is dropped by the vote that would run it: no run, a room entry.
#[tokio::test]
async fn a_proposal_whose_proposer_left_the_configuration_is_dropped() -> io::Result<()> {
    let mut f = setup(&solo_state(), true).await?;
    restart_with(&mut f, "consensus_or_human", AGREEING_SUPERVISORS).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut proposer = connect(&f.home.supervisor_socket_file()).await?;
    propose(&mut proposer, &alpha).await?;
    restart_with(&mut f, "consensus_or_human", BETA_AND_GAMMA).await?;

    let beta = token(&f, "supervisors/beta/token")?;
    let mut participant = connect(&f.home.supervisor_socket_file()).await?;
    let yes_beta = cast_vote(&mut participant, Some(&beta), "P-1", true, "beta agrees").await?;
    assert_eq!(yes_beta["status"], "error", "the proposal is not run: {yes_beta}");
    assert_eq!(yes_beta["error"]["kind"], "refused");
    assert!(
        member_one(&f.state()).open_question().is_some(),
        "the question stays open"
    );
    let entries = room(&f).await?;
    assert!(
        entries
            .iter()
            .any(|entry| entry.text.as_str().contains("proposal P-1 dropped")),
        "the drop is recorded in the room"
    );
    f.stop().await.map_err(io::Error::other)
}

/// An agreement that ran stays settled after the configuration changes: a later vote is refused, not run again.
#[tokio::test]
async fn an_agreed_proposal_stays_settled_when_the_supervisors_change() -> io::Result<()> {
    let mut f = setup(&solo_state(), true).await?;
    restart_with(&mut f, "consensus_or_human", AGREEING_SUPERVISORS).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut proposer = connect(&f.home.supervisor_socket_file()).await?;
    propose(&mut proposer, &alpha).await?;
    let beta = token(&f, "supervisors/beta/token")?;
    let mut participant = connect(&f.home.supervisor_socket_file()).await?;
    let yes_beta = cast_vote(&mut participant, Some(&beta), "P-1", true, "beta agrees").await?;
    assert_eq!(yes_beta["status"], "ok", "beta's yes runs the proposal: {yes_beta}");

    restart_with(&mut f, "consensus_or_human", THREE_SUPERVISORS).await?;
    let gamma = token(&f, "supervisors/gamma/token")?;
    let mut late = connect(&f.home.supervisor_socket_file()).await?;
    let yes_gamma = cast_vote(&mut late, Some(&gamma), "P-1", true, "gamma agrees too").await?;
    assert_eq!(
        yes_gamma["status"], "error",
        "a settled proposal is not voted on: {yes_gamma}"
    );
    assert_eq!(yes_gamma["error"]["kind"], "refused");
    assert!(
        yes_gamma["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("already resolved")),
        "the vote is refused as resolved, not run again: {yes_gamma}"
    );
    let listed = list_proposals(&mut late, Some(&gamma)).await?;
    assert_eq!(proposal_entry(&listed, "P-1")?["resolved"], true, "the outcome is kept");
    f.stop().await.map_err(io::Error::other)
}

/// The proposal steps in the history for `id`: each event with the outcome a resolution carries.
/// Waits until the history holds `count` steps of proposal `id`. The daemon writes its history on a writer thread, so the
/// row of the last step may not be there yet when the request that caused it has been answered.
async fn wait_for_proposal_steps(f: &Fixture, id: &str, count: usize) -> io::Result<()> {
    tokio::time::timeout(PATIENCE, async {
        loop {
            if proposal_steps(f, id)?.len() >= count {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .map_err(io::Error::other)?
}

/// The steps of proposal `id` in the history, in the order they were written.
fn proposal_steps(f: &Fixture, id: &str) -> io::Result<Vec<(LogEvent, Option<String>)>> {
    Reader::open(&f.home.history_file())
        .map_err(io::Error::other)?
        .daemon_logs()
        .map_err(io::Error::other)?
        .into_iter()
        .filter(|row| {
            matches!(
                row.event(),
                LogEvent::ProposalOpened | LogEvent::ProposalVoted | LogEvent::ProposalResolved
            ) && row.fields().get("proposal").and_then(|value| value.as_str()) == Some(id)
        })
        .map(|row| {
            let outcome = row
                .fields()
                .get("outcome")
                .and_then(|value| value.as_str())
                .map(str::to_owned);
            Ok((row.event(), outcome))
        })
        .collect()
}

/// Every step of an agreed proposal is in the history: it is opened, the agreeing vote is recorded, and it is
/// resolved as run.
#[tokio::test]
async fn the_steps_of_a_proposal_are_in_the_history() -> io::Result<()> {
    let mut f = setup(&solo_state(), true).await?;
    restart_with(&mut f, "consensus_or_human", AGREEING_SUPERVISORS).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut proposer = connect(&f.home.supervisor_socket_file()).await?;
    propose(&mut proposer, &alpha).await?;

    let beta = token(&f, "supervisors/beta/token")?;
    let mut participant = connect(&f.home.supervisor_socket_file()).await?;
    let yes_beta = cast_vote(&mut participant, Some(&beta), "P-1", true, "beta agrees").await?;
    assert_eq!(yes_beta["status"], "ok", "beta's yes is recorded: {yes_beta}");

    wait_for_proposal_steps(&f, "P-1", 3).await?;
    assert_eq!(
        proposal_steps(&f, "P-1")?,
        vec![
            (LogEvent::ProposalOpened, None),
            (LogEvent::ProposalVoted, None),
            (LogEvent::ProposalResolved, Some("run".to_owned())),
        ],
        "the opening, the vote and the run are in the history in this order"
    );
    f.stop().await.map_err(io::Error::other)
}

/// A proposal whose question the human answered meanwhile is dropped, and its drop is in the history as a resolution
/// with the outcome `dropped`: the steps are opened, the refused vote and the drop.
#[tokio::test]
async fn a_dropped_proposal_is_in_the_history() -> io::Result<()> {
    let mut f = setup(&solo_state(), true).await?;
    restart_with(&mut f, "consensus_or_human", AGREEING_SUPERVISORS).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut proposer = connect(&f.home.supervisor_socket_file()).await?;
    propose(&mut proposer, &alpha).await?;
    let owner = token(&f, "control.token")?;
    let mut human = connect(&f.home.socket_file()).await?;
    let answered = request(&mut human, Some(&owner), answer()?).await?;
    assert!(
        matches!(answered, Outcome::Ok { .. }),
        "the human answers the question directly: {answered:?}"
    );

    let beta = token(&f, "supervisors/beta/token")?;
    let mut participant = connect(&f.home.supervisor_socket_file()).await?;
    let yes_beta = cast_vote(&mut participant, Some(&beta), "P-1", true, "beta agrees").await?;
    assert_eq!(yes_beta["status"], "error", "the gone target is not run: {yes_beta}");

    wait_for_proposal_steps(&f, "P-1", 3).await?;
    assert_eq!(
        proposal_steps(&f, "P-1")?,
        vec![
            (LogEvent::ProposalOpened, None),
            (LogEvent::ProposalVoted, None),
            (LogEvent::ProposalResolved, Some("dropped".to_owned())),
        ],
        "the drop is logged as a resolution with the outcome dropped"
    );
    f.stop().await.map_err(io::Error::other)
}

/// While a proposal is open, a supervisor's history does not show how another supervisor voted on it: the vote
/// is recorded without its voter and side until the vote resolves the proposal.
#[tokio::test]
async fn a_history_of_an_open_proposal_hides_the_votes() -> io::Result<()> {
    let mut f = setup(&solo_state(), true).await?;
    restart_with(&mut f, "consensus_or_human", AGREEING_SUPERVISORS).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut proposer = connect(&f.home.supervisor_socket_file()).await?;
    propose(&mut proposer, &alpha).await?;

    let beta = token(&f, "supervisors/beta/token")?;
    let mut participant = connect(&f.home.supervisor_socket_file()).await?;
    let no_beta = cast_vote(&mut participant, Some(&beta), "P-1", false, "beta objects").await?;
    assert_eq!(no_beta["status"], "ok", "beta's no is recorded: {no_beta}");
    wait_for_proposal_steps(&f, "P-1", 2).await?;

    let mut reader = connect(&f.home.supervisor_socket_file()).await?;
    let query = HistoryQuery {
        event: Some(LogEvent::ProposalVoted),
        ..HistoryQuery::newest(10)
    };
    let outcome = request(&mut reader, Some(&alpha), Command::History(HistoryRequest { query })).await?;
    let Outcome::Ok {
        reply: Reply::History { rows, .. },
    } = outcome
    else {
        return Err(io::Error::other(format!("alpha's history is refused: {outcome:?}")));
    };
    assert_eq!(rows.len(), 1, "beta's vote is the one proposal_voted row: {rows:?}");
    assert!(
        !rows[0].fields.contains_key("by"),
        "the voter of an open proposal is hidden: {:?}",
        rows[0].fields
    );
    assert!(
        !rows[0].fields.contains_key("yes"),
        "the side of an open proposal is hidden: {:?}",
        rows[0].fields
    );
    f.stop().await.map_err(io::Error::other)
}

/// While a proposal is open, the complete history a supervisor reads names no voter of that vote: the request's own
/// audit row is anonymous too, so another supervisor cannot link the voter to the open proposal.
#[tokio::test]
async fn a_history_of_an_open_proposal_names_no_voter_of_its_vote() -> io::Result<()> {
    let mut f = setup(&solo_state(), true).await?;
    restart_with(&mut f, "consensus_or_human", AGREEING_SUPERVISORS).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut proposer = connect(&f.home.supervisor_socket_file()).await?;
    propose(&mut proposer, &alpha).await?;

    let beta = token(&f, "supervisors/beta/token")?;
    let mut participant = connect(&f.home.supervisor_socket_file()).await?;
    let no_beta = cast_vote(&mut participant, Some(&beta), "P-1", false, "beta objects").await?;
    assert_eq!(no_beta["status"], "ok", "beta's no is recorded: {no_beta}");
    wait_for_proposal_steps(&f, "P-1", 2).await?;

    let mut reader = connect(&f.home.supervisor_socket_file()).await?;
    let query = HistoryQuery::newest(100);
    let outcome = request(&mut reader, Some(&alpha), Command::History(HistoryRequest { query })).await?;
    let Outcome::Ok {
        reply: Reply::History { rows, .. },
    } = outcome
    else {
        return Err(io::Error::other(format!("alpha's history is refused: {outcome:?}")));
    };
    let vote_audit = rows
        .iter()
        .filter(|row| row.fields.get("command").and_then(|value| value.as_str()) == Some("vote"))
        .count();
    assert_eq!(vote_audit, 1, "beta's vote is audited once: {rows:?}");
    for row in &rows {
        assert_ne!(
            row.fields.get("name").and_then(|value| value.as_str()),
            Some("beta"),
            "no row of the complete history names beta while P-1 is open: {:?}",
            row.fields
        );
    }
    f.stop().await.map_err(io::Error::other)
}

/// Makes the history refuse every room entry, so the room action of a vote fails after the vote is saved.
fn refuse_room_entries(f: &Fixture) -> io::Result<()> {
    rusqlite::Connection::open(f.home.history_file())
        .and_then(|db| {
            db.execute_batch(
                "CREATE TRIGGER refuse_room_posted BEFORE INSERT ON daemon_logs WHEN new.event = 'room_posted' \
                 BEGIN SELECT RAISE(ABORT, 'room entries refused by the test'); END;",
            )
        })
        .map_err(io::Error::other)
}

#[tokio::test]
async fn a_vote_undone_after_a_failed_room_entry_does_not_show_its_voter() -> io::Result<()> {
    let mut f = setup(&solo_state(), true).await?;
    restart_with(&mut f, "consensus_or_human", AGREEING_SUPERVISORS).await?;
    let alpha = token(&f, "supervisors/alpha/token")?;
    let mut proposer = connect(&f.home.supervisor_socket_file()).await?;
    propose(&mut proposer, &alpha).await?;
    wait_for_proposal_steps(&f, "P-1", 1).await?;

    refuse_room_entries(&f)?;
    let beta = token(&f, "supervisors/beta/token")?;
    let mut participant = connect(&f.home.supervisor_socket_file()).await?;
    let yes_beta = cast_vote(&mut participant, Some(&beta), "P-1", true, "beta agrees").await?;
    assert_ne!(
        yes_beta["status"], "ok",
        "a vote whose room entry cannot be written is refused: {yes_beta}"
    );
    wait_for_proposal_steps(&f, "P-1", 1).await?;
    // The history writer is drained when the daemon stops, so every row the vote wrote is in the file after it.
    f.stop().await.map_err(io::Error::other)?;

    let rows = Reader::open(&f.home.history_file())
        .map_err(io::Error::other)?
        .daemon_logs()
        .map_err(io::Error::other)?
        .into_iter()
        .filter(|row| matches!(row.event(), LogEvent::ProposalVoted))
        .collect::<Vec<_>>();
    for row in &rows {
        assert!(
            !row.fields().contains_key("by"),
            "the voter of a vote that was undone is hidden: {:?}",
            row.fields()
        );
        assert!(
            !row.fields().contains_key("yes"),
            "the side of a vote that was undone is hidden: {:?}",
            row.fields()
        );
    }
    Ok(())
}

//! The `history_view` command and its `history_text` reply: the wire forms and the supervisor policy.

use agent_core::config::Permission;
use agent_core::decide::control::{Authority, permit_supervisor};
use agent_core::ids::{InvalidId, SupervisorName};
use agent_core::log::LogView;
use agent_core::protocol::{
    Client, Command, Frame, HistoryView, HistoryViewRequest, Reply, ReplyFormat, Request, RequestId, Response,
    ViewFormat, ViewZone,
};
use agent_core::story::{PromptView, StepView};

/// Every permission a supervisor can hold; `history_view` is a read and needs none of them.
const ALL_PERMISSIONS: [Permission; 13] = [
    Permission::Answer,
    Permission::Stop,
    Permission::Pause,
    Permission::Unpause,
    Permission::Resume,
    Permission::Renew,
    Permission::Say,
    Permission::Remove,
    Permission::Swap,
    Permission::Add,
    Permission::Accept,
    Permission::Notify,
    Permission::Run,
];

/// The request of the design's wire example: the story of one round, in an offset of one hour.
fn request() -> Result<Request, InvalidId> {
    Ok(Request::new(
        RequestId(7),
        Client::Cli,
        Command::HistoryView(HistoryViewRequest {
            view: HistoryView::Story {
                round: Some("round-20261121-132909-q1w2".parse()?),
                team: None,
                format: ViewFormat::Text {
                    prompts: PromptView::Preview,
                    steps: StepView::Listed,
                },
            },
            zone: ViewZone::Offset { seconds: 3600 },
        }),
    ))
}

#[test]
fn a_history_view_request_has_the_wire_form() -> Result<(), InvalidId> {
    let request = request()?;
    let line = request.to_line().expect("the request encodes");

    assert_eq!(
        line,
        "{\"protocol\":3,\"id\":7,\"client\":{\"kind\":\"cli\"},\"request\":{\"command\":\"history_view\",\"view\":{\"kind\":\"story\",\"round\":\"round-20261121-132909-q1w2\",\"team\":null,\"format\":{\"kind\":\"text\",\"prompts\":\"preview\",\"steps\":\"listed\"}},\"zone\":{\"kind\":\"offset\",\"seconds\":3600}}}\n"
    );
    assert_eq!(Request::from_line(&line).expect("the request reads"), request);
    Ok(())
}

#[test]
fn a_history_text_reply_round_trips_and_is_never_stripped() {
    let frame = Frame::Response(Response::ok(
        RequestId(7),
        Reply::HistoryText {
            text: "the story".to_owned(),
        },
    ));
    let line = frame.to_line().expect("the reply encodes");

    assert_eq!(
        line,
        "{\"type\":\"response\",\"protocol\":3,\"id\":7,\"result\":{\"status\":\"ok\",\"reply\":{\"kind\":\"history_text\",\"text\":\"the story\"}}}\n"
    );
    assert_eq!(
        frame.to_line_for(ReplyFormat::Legacy).expect("the legacy line encodes"),
        line
    );
    assert_eq!(
        frame.to_line_for(ReplyFormat::Split).expect("the split line encodes"),
        line,
        "a history text is never re-encoded for an older protocol"
    );
    assert_eq!(Frame::from_line(&line).expect("the reply reads"), frame);
}

#[test]
fn a_supervisor_may_always_ask_history_view() -> Result<(), InvalidId> {
    let alpha: SupervisorName = "alpha".parse().expect("a literal name is valid");
    let authority = Authority::Supervisor { name: alpha };
    let request = request()?;

    assert_eq!(
        permit_supervisor(authority.clone(), &request, &[]),
        Ok(authority.clone()),
        "a read needs no permission"
    );
    assert_eq!(
        permit_supervisor(authority.clone(), &request, &ALL_PERMISSIONS),
        Ok(authority),
        "a read is permitted with every permission too"
    );
    Ok(())
}

#[test]
fn the_show_and_stats_views_have_their_wire_form() -> Result<(), InvalidId> {
    let show = HistoryView::Show {
        subject: LogView::Reviews,
        round: Some("round-20261121-132909-q1w2".parse()?),
        team: Some("team-20261121-132909-4qem".parse()?),
        task: Some("task-20261121-132909-0001".parse()?),
        run: Some("run-20261121-132909-0001".parse()?),
        agent: Some("codex-1".parse().expect("a literal name is valid")),
        format: ViewFormat::Json,
    };
    let show_json = serde_json::to_string(&show).expect("the show view encodes");
    assert_eq!(
        show_json,
        "{\"kind\":\"show\",\"subject\":\"reviews\",\"round\":\"round-20261121-132909-q1w2\",\"team\":\"team-20261121-132909-4qem\",\"task\":\"task-20261121-132909-0001\",\"run\":\"run-20261121-132909-0001\",\"agent\":\"codex-1\",\"format\":{\"kind\":\"json\"}}"
    );
    assert_eq!(
        serde_json::from_str::<HistoryView>(&show_json).expect("the show view reads"),
        show
    );

    let stats = HistoryView::Stats;
    assert_eq!(
        serde_json::to_string(&stats).expect("the stats view encodes"),
        "{\"kind\":\"stats\"}"
    );
    assert_eq!(
        serde_json::from_str::<HistoryView>("{\"kind\":\"stats\"}").expect("the stats view reads"),
        stats
    );

    for (view, name) in [
        (LogView::Tasks, "tasks"),
        (LogView::Agents, "agents"),
        (LogView::Worktrees, "worktrees"),
        (LogView::Runs, "runs"),
        (LogView::Prompts, "prompts"),
        (LogView::Changes, "changes"),
        (LogView::Reviews, "reviews"),
        (LogView::Usage, "usage"),
        (LogView::Calls, "calls"),
        (LogView::Log, "log"),
    ] {
        let json = serde_json::to_string(&view).expect("the view encodes");
        assert_eq!(json, format!("\"{name}\""), "{view:?}");
        assert_eq!(serde_json::from_str::<LogView>(&json).expect("the view reads"), view);
        assert_eq!(view.to_string(), name);
    }
    Ok(())
}

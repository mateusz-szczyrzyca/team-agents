//! HTTP routes for the dashboard: pages that read `AGENTS_HOME`, and the one POST route that asks the daemon to
//! record an answer.

use std::net::SocketAddr;
use std::str::FromStr;
use std::sync::Arc;

use agent_core::config::TailscaleLogin;
use agent_core::ids::{RoundId, TaskId, TeamId};
use agent_runtime::settings::{Settings, SettingsError};
use agent_runtime::store::Home;
use axum::Router;
use axum::extract::{Path, RawQuery, State};
use axum::http::{StatusCode, header};
use axum::response::{Html as ResponseHtml, IntoResponse, Response};
use axum::routing::{get, post};
use tokio::signal::unix::{SignalKind, signal};

use crate::answers::ANSWER_TIMEOUT;
use crate::clock::{machine_zone, page_clock};
use crate::facts::Facts;
use crate::html::{Html, Markup};
use crate::info;
use crate::models;
use crate::pool_runs::{self, Scope};
use crate::rounds::story::{StoryError, story_of};
use crate::rounds::{PAGE_SIZE, is_known, pull_links, round_body_linked, rounds_page_linked};
use crate::state_view::read_state;
use crate::task_log::{self, TaskLogs};
use crate::tasks;
use crate::teams;
use crate::worktrees;
use agent_core::local_time::Zone;

/// Why the dashboard could not start or continue serving.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ServeError {
    /// The home configuration cannot be loaded.
    #[error("cannot load dashboard settings")]
    Settings(#[source] Box<SettingsError>),
    /// The configured address cannot be bound.
    #[error("cannot listen for dashboard requests at {address}")]
    Bind {
        /// Configured loopback address.
        address: SocketAddr,
        /// Operating system failure.
        source: std::io::Error,
    },
    /// The handlers of SIGTERM and SIGINT could not be installed.
    #[error("cannot listen for the signals that stop the dashboard")]
    Signals(#[source] std::io::Error),
    /// The background CPU sampler of the instances page had failed by the time the server ended.
    #[error("the instances page's CPU sampler failed")]
    Sampler(#[source] crate::instances::SamplerError),
    /// The HTTP listener failed.
    #[error("cannot serve dashboard requests at {address}")]
    Serve {
        /// Address the dashboard was serving.
        address: SocketAddr,
        /// Listener failure.
        source: std::io::Error,
    },
}

/// Reads the home's settings and serves the dashboard without writing harness files.
///
/// # Errors
/// Returns [`ServeError::Settings`] for invalid or missing configuration,
/// [`ServeError::Signals`] when the stop signals cannot be handled, [`ServeError::Bind`] when the address is unavailable, or [`ServeError::Serve`] for a listener failure.
///
/// # Cancellation
/// SIGTERM or SIGINT stops the server gracefully: requests in flight are answered and the CPU sampler is joined.
/// Cancellation closes the listener; no harness state is changed.
pub async fn serve(home: &Home) -> Result<(), ServeError> {
    let mut terminate = signal(SignalKind::terminate()).map_err(ServeError::Signals)?;
    let mut interrupt = signal(SignalKind::interrupt()).map_err(ServeError::Signals)?;
    serve_until(home, async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
    })
    .await
}

/// [`serve`] that also ends, after answering the requests in flight, when `shutdown` completes.
///
/// # Errors
/// The errors of [`serve`].
pub(crate) async fn serve_until(
    home: &Home,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<(), ServeError> {
    serve_until_within(home, shutdown, SHUTDOWN_GRACE).await
}

/// How long the graceful shutdown waits for the connections to end before they are dropped.
const SHUTDOWN_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// [`serve_until`] with the time `grace` the connections have to end after the shutdown came.
///
/// # Errors
/// The errors of [`serve`].
async fn serve_until_within(
    home: &Home,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
    grace: std::time::Duration,
) -> Result<(), ServeError> {
    let settings = Settings::load(home)
        .await
        .map_err(|source| ServeError::Settings(Box::new(source)))?;
    let address = settings.config.web().listen.as_socket_addr();
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .map_err(|source| ServeError::Bind { address, source })?;
    serve_listening(home, settings, listener, shutdown, grace, ANSWER_TIMEOUT).await
}

/// Serves the dashboard on `listener`, which the caller bound, with the time `grace` for the connections to end after
/// the shutdown came and `answer_timeout` as the deadline of one answer sent to the daemon. A caller that keeps its
/// listener from the first bind (the tests) never loses its port to another server in between.
///
/// # Errors
/// [`ServeError::Bind`] when the address of `listener` cannot be read, [`ServeError::Serve`] for a listener failure,
/// [`ServeError::Sampler`] when the CPU sampler failed.
pub(crate) async fn serve_listening(
    home: &Home,
    settings: Settings,
    listener: tokio::net::TcpListener,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
    grace: std::time::Duration,
    answer_timeout: std::time::Duration,
) -> Result<(), ServeError> {
    let address = listener.local_addr().map_err(|source| ServeError::Bind {
        address: settings.config.web().listen.as_socket_addr(),
        source,
    })?;
    let readings = Arc::new(crate::instances::Readings::default());
    let hub = Arc::new(crate::live::Hub::start(home));
    let web = settings.config.web();
    let auth = AuthLayerState {
        allowed: web.allowed_logins.clone(),
        tags: web.allowed_tags.clone(),
        socket: std::path::PathBuf::from(crate::tailnet::SOCKET),
    };
    let router = router_with_auth_within(
        home.clone(),
        machine_zone(),
        Arc::clone(&readings),
        Arc::clone(&hub),
        auth,
        answer_timeout,
    );
    // The open event streams never end by themselves: they are stopped before the graceful shutdown waits for them.
    let streams = Arc::clone(&hub);
    let shutdown_began = Arc::new(tokio::sync::Notify::new());
    let stop_streams = {
        let began = Arc::clone(&shutdown_began);
        async move {
            shutdown.await;
            streams.stop();
            // `notify_one` keeps the permit when nobody waits yet, so the grace below starts in any order.
            began.notify_one();
        }
    };
    let listening =
        std::future::IntoFuture::into_future(axum::serve(listener, router).with_graceful_shutdown(stop_streams));
    tokio::pin!(listening);
    // A client that does not read leaves a response half written, and the graceful shutdown waits for it for ever:
    // after the grace the remaining connections are dropped with the runtime.
    let ended = tokio::select! {
        result = &mut listening => result,
        () = async {
            shutdown_began.notified().await;
            tokio::time::sleep(grace).await;
        } => {
            tracing::warn!(grace_ms = grace.as_millis().to_string(), "connections still open after the grace; closing them");
            Ok(())
        }
    };
    // A listener that failed ended the server without the shutdown; the streams are stopped here in any case, and the
    // tasks that fed them are joined so that none ends unobserved.
    hub.stop();
    hub.join_feeds().await;
    let stopped = readings.stop().await;
    // The listener failure is what ended the server, so it is the one reported; a sampler failure found while
    // stopping is reported when the listener ended without one.
    ended.map_err(|source| ServeError::Serve { address, source })?;
    stopped.map_err(ServeError::Sampler)
}

/// Navigation order shared by the dashboard and placeholder pages.
const MENU: [(&str, &str, &str); 14] = [
    ("/", "Dashboard", "home"),
    ("/activity", "Activity", "logs"),
    ("/teams", "Teams", "teams"),
    ("/tasks", "Tasks", "tasks"),
    ("/rounds", "Rounds", "rounds"),
    ("/models", "Models", "models"),
    ("/questions", "Questions", "questions"),
    ("/worktrees", "Worktrees", "worktrees"),
    ("/supervisor", "Supervisor", "supervisor"),
    ("/stats", "Stats", "logs"),
    ("/instances", "Instances", "instances"),
    ("/demon-logs", "Daemon logs", "logs"),
    ("/bus-logs", "Bus logs", "bus"),
    ("/info", "Info", "info"),
];

/// Original line icons, kept in one sprite to avoid external requests.
const ICONS: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" hidden>
<symbol id="home" viewBox="0 0 24 24"><path d="M3 3h7v7H3zM14 3h7v7h-7zM3 14h7v7H3zM14 14h7v7h-7z"></path></symbol>
<symbol id="teams" viewBox="0 0 24 24"><circle cx="8" cy="7" r="3"></circle><path d="M2 21v-5a6 6 0 0 1 12 0v5M16 4a3 3 0 0 1 0 6M18 13a5 5 0 0 1 4 5v3"></path></symbol>
<symbol id="tasks" viewBox="0 0 24 24"><path d="M6 3h15v18H3V6M1 7l3 3 6-8M8 14h9M8 18h9"></path></symbol>
<symbol id="rounds" viewBox="0 0 24 24"><path d="M20 8a9 9 0 1 0 0 9M20 2v6h-6"></path></symbol>
<symbol id="models" viewBox="0 0 24 24"><path d="M4 6h16v15H4zM12 2v4M8 17h8"></path><circle cx="8" cy="11" r="1"></circle><circle cx="16" cy="11" r="1"></circle></symbol>
<symbol id="questions" viewBox="0 0 24 24"><circle cx="12" cy="12" r="10"></circle><path d="M8 8a4 4 0 1 1 4 4v3M12 18v1"></path></symbol>
<symbol id="worktrees" viewBox="0 0 24 24"><path d="M6 3v18M6 12h7a5 5 0 0 0 5-5V3"></path></symbol>
<symbol id="supervisor" viewBox="0 0 24 24"><circle cx="12" cy="7" r="4"></circle><path d="M4 21c0-4 4-6 8-6s8 2 8 6M9 21h6"></path></symbol>
<symbol id="instances" viewBox="0 0 24 24"><path d="M3 3h18v7H3zM3 14h18v7H3zM6 6h2M6 17h2"></path></symbol>
<symbol id="logs" viewBox="0 0 24 24"><path d="M4 2h16v20H4zM7 7h10M7 12h10M7 17h6"></path></symbol>
<symbol id="bus" viewBox="0 0 24 24"><path d="M3 5h18v14H3zM3 5l9 8 9-8"></path></symbol>
<symbol id="info" viewBox="0 0 24 24"><circle cx="12" cy="12" r="10"></circle><path d="M12 6v2M12 11v7"></path></symbol>
</svg>"#;

/// Builds the dashboard routes that read the state of `home`. The dashboard never writes to it: the answer route sends
/// the verdicts to the daemon's socket, and the daemon writes them.
pub fn router_with_home(home: Home) -> Router {
    router_for(home, machine_zone())
}

/// Builds the dashboard routes of [`router_with_home`] with `program` as the `agent` that the task logs run. Tests
/// give a fake program here; the dashboard uses the `agent` next to its own binary.
pub fn router_with_log_program(home: Home, program: std::path::PathBuf) -> Router {
    let hub = Arc::new(crate::live::Hub::start(&home));
    router_with_logs(
        home,
        machine_zone(),
        Arc::new(crate::instances::Readings::default()),
        hub,
        AuthLayerState::logins(Vec::new()),
        TaskLogs::new(program),
        ANSWER_TIMEOUT,
    )
}

/// Builds the dashboard routes that read the state of `home` and show the models' times in `zone`. The dashboard never
/// writes to it: the answer route sends the verdicts to the daemon's socket, and the daemon writes them.
pub fn router_for(home: Home, zone: Zone) -> Router {
    router_with_readings(home, zone, Arc::new(crate::instances::Readings::default()))
}

/// The routes of [`router_for`], with the readings of the instances page given by the caller.
pub(crate) fn router_with_readings(home: Home, zone: Zone, host: Arc<crate::instances::Readings>) -> Router {
    let hub = Arc::new(crate::live::Hub::start(&home));
    router_with_hub(home, zone, host, hub)
}

/// The routes of [`router_with_readings`], with the hub of the event streams given by the caller, so that the caller
/// can stop the streams when the server stops.
fn router_with_hub(
    home: Home,
    zone: Zone,
    host: Arc<crate::instances::Readings>,
    hub: Arc<crate::live::Hub>,
) -> Router {
    router_with_auth(home, zone, host, hub, Vec::new())
}

/// Builds the routes of [`router_with_hub`] with the given allowed Tailscale logins for POST requests, and the task logs
/// started by the `agent` of this binary.
fn router_with_auth(
    home: Home,
    zone: Zone,
    host: Arc<crate::instances::Readings>,
    hub: Arc<crate::live::Hub>,
    allowed: Vec<TailscaleLogin>,
) -> Router {
    router_with_auth_within(home, zone, host, hub, AuthLayerState::logins(allowed), ANSWER_TIMEOUT)
}

/// [`router_with_auth`] with `auth` deciding who may post and `answer_timeout` as the deadline of one answer sent to
/// the daemon.
fn router_with_auth_within(
    home: Home,
    zone: Zone,
    host: Arc<crate::instances::Readings>,
    hub: Arc<crate::live::Hub>,
    auth: AuthLayerState,
    answer_timeout: std::time::Duration,
) -> Router {
    router_with_logs(
        home,
        zone,
        host,
        hub,
        auth,
        TaskLogs::new(task_log::default_program()),
        answer_timeout,
    )
}

/// Builds the routes of [`router_with_auth`] with the task logs started by `logs` and `answer_timeout` as the deadline
/// of one answer sent to the daemon.
fn router_with_logs(
    home: Home,
    zone: Zone,
    host: Arc<crate::instances::Readings>,
    hub: Arc<crate::live::Hub>,
    auth: AuthLayerState,
    logs: TaskLogs,
    answer_timeout: std::time::Duration,
) -> Router {
    // The CPU sampler starts with the router when a runtime is running; otherwise the first request to the page
    // starts it.
    host.ensure_sampler();
    let worktree_sizes = Arc::new(worktrees::SizeCache::default());
    let host_fragment = Arc::clone(&host);
    let info_cache = Arc::new(info::Cache::sharing(Arc::clone(&worktree_sizes)));
    let task_sizes = Arc::clone(&worktree_sizes);
    let answer_home = home.clone();
    let say_home = home.clone();
    Router::new()
        .merge(stats_routes(zone))
        .merge(start_page_fragments(zone))
        .route("/", get(move |State(home): State<Home>| main_page(home)))
        .route("/activity", get(move |State(home): State<Home>| activity_page(home, zone)))
        .route(
            "/events",
            get(move || {
                let hub = Arc::clone(&hub);
                async move { crate::live::events_response(&hub) }
            }),
        )
        .route("/static/{file}", get(async |path| static_file(path)))
        .route(
            "/favicon.ico",
            get(async || static_file(Path("favicon.png".to_owned()))),
        )
        .route("/teams", get(teams_route))
        .route("/team/{id}", get(team_route))
        .route("/rounds", get(rounds_route))
        .route("/round/{id}", get(round_route))
        .route("/questions", get(questions_route))
        .route("/fragment/questions-badge", get(questions_badge_fragment))
        .route("/fragment/questions-list", get(questions_list_fragment))
        .route("/fragment/count/{page}", get(count_badge_fragment))
        .route("/supervisor", get(supervisor_route))
        .route("/fragment/supervisor-room", get(supervisor_fragment_route))
        .route("/fragment/supervisor-turn", get(supervisor_turn_fragment_route))
        .route("/bus-logs", get(bus_logs_route))
        .route(
            "/demon-logs",
            get(|State(home): State<Home>, RawQuery(query): RawQuery| demon_logs_route(home, query, false)),
        )
        .route(
            "/fragment/demon-logs",
            get(|State(home): State<Home>, RawQuery(query): RawQuery| demon_logs_route(home, query, true)),
        )
        .route("/tasks", get(tasks_route))
        .route(
            "/task/{id}",
            get(move |State(home): State<Home>, Path(id): Path<String>, RawQuery(query): RawQuery| {
                task_route(home, Arc::clone(&task_sizes), id, query)
            }),
        )
        .route(
            "/task/{id}/log",
            get(move |State(home): State<Home>, Path(id): Path<String>| task_log_route(home, logs.clone(), id)),
        )
        .route(
            "/worktrees",
            get(move |State(home): State<Home>| worktrees_route(home, Arc::clone(&worktree_sizes))),
        )
        .route("/diff/{id}", get(diff_route))
        .route(
            "/instances",
            get(move |State(home): State<Home>| instances_route(home, Arc::clone(&host), false)),
        )
        .route(
            "/fragment/instances",
            get(move |State(home): State<Home>| instances_route(home, Arc::clone(&host_fragment), true)),
        )
        .route(
            "/info",
            get(move |State(home): State<Home>| info_route(home, Arc::clone(&info_cache))),
        )
        .with_state(home.clone())
        .merge(models_routes(Dashboard { home, zone }))
        .merge(
            Router::new()
                .route(
                    "/answer/{task}/{number}",
                    post(
                        move |home: State<Home>,
                              target: Path<(String, String)>,
                              headers: axum::http::HeaderMap,
                              body: Result<axum::body::Bytes, axum::extract::rejection::BytesRejection>| {
                            answer_route(home, target, headers, body, zone, answer_timeout)
                        },
                    ),
                )
                .layer(axum::extract::DefaultBodyLimit::max(crate::answers::MAX_FORM_BYTES))
                .with_state(answer_home),
        )
        .merge(say_routes(say_home, answer_timeout))
        .fallback(async || not_found())
        .layer(axum::middleware::from_fn_with_state(auth, post_auth_middleware))
}

/// The models pages, which read `dashboard.home` and show their times in `dashboard.zone`.
fn models_routes(dashboard: Dashboard) -> Router {
    Router::new()
        .route("/models", get(models_route))
        .route("/model/{name}", get(model_route))
        .with_state(dashboard)
}

/// What the models pages need: the home they read and the zone their times are shown in.
#[derive(Clone)]
struct Dashboard {
    /// The home the pages read; they never write it.
    home: Home,
    /// The zone the times of the pages are shown in.
    zone: Zone,
}

/// Reads the login that should be shown in the menu from the request headers and the allowed list.
/// Returns `None` when the header is absent, the login is not listed, or the list is empty.
fn signed_in_display(headers: &axum::http::HeaderMap, allowed: &[TailscaleLogin]) -> Option<String> {
    headers
        .get("Tailscale-User-Login")
        .and_then(|v| v.to_str().ok())
        .map(str::to_lowercase)
        .and_then(|s| TailscaleLogin::from_str(&s).ok())
        .filter(|login| allowed.iter().any(|a| a.as_str() == login.as_str()))
        .map(|l| l.to_string())
}

/// The instances page, or only its block when `fragment` is set. `readings` is shared by the requests.
async fn instances_route(home: Home, readings: Arc<crate::instances::Readings>, fragment: bool) -> Response {
    match crate::instances::block(&home, &readings).await {
        Ok(block) if fragment => ResponseHtml(block.into_string()).into_response(),
        Ok(block) => {
            let counts = menu_counts_for(&home).await;
            page_response(StatusCode::OK, counts, |html| {
                html.trusted(&block);
            })
        }
        Err(error) => unavailable(&error),
    }
}

/// The main page: the gauges and the teams now; the other sections are on `/activity`.
async fn main_page(home: Home) -> Response {
    match read_state(&home).await {
        Ok(state) => {
            let counts = counts_from(&home, &state).await;
            let gauges = crate::gauges::block(&home, &state).await;
            let pool = crate::pool::View::load(&home).await;
            let teams = crate::teams_now::block_with_pool(&home, &state, &pool).await;
            let availability = pool.block(&home, &state, page_clock()).await;
            page_response(StatusCode::OK, &counts, |html| {
                html.trusted(&gauges);
                html.trusted(&teams);
                html.trusted(&availability);
            })
        }
        Err(error) => unavailable(&error),
    }
}

/// The Activity page: running now, current teams, pauses, shifts and model actions, in that order.
/// Pauses and shifts show their times in `zone`.
async fn activity_page(home: Home, zone: Zone) -> Response {
    match read_state(&home).await {
        Ok(state) => {
            let counts = counts_from(&home, &state).await;
            let running = crate::running_now::block(&home, &state).await;
            let block = crate::current_teams::block(&home, &state).await;
            let pauses = crate::current_pauses::block(&home, &state, zone).await;
            let shifts = crate::current_shifts::block(&home, &state, zone).await;
            let actions = crate::current_actions::block(&home, &state).await;
            page_response(StatusCode::OK, &counts, |html| {
                html.trusted(&running);
                html.trusted(&block);
                html.trusted(&pauses);
                html.trusted(&shifts);
                html.trusted(&actions);
            })
        }
        Err(error) => unavailable(&error),
    }
}

/// The teams section alone, for htmx; it keeps its refresh attributes after replacement.
async fn teams_now_fragment(State(home): State<Home>) -> Response {
    match read_state(&home).await {
        Ok(state) => ResponseHtml(crate::teams_now::block(&home, &state).await.into_string()).into_response(),
        Err(error) => unavailable(&error),
    }
}

/// Only the block is returned to htmx, retaining its refresh attributes after replacement.
async fn current_teams_fragment(State(home): State<Home>) -> Response {
    match read_state(&home).await {
        Ok(state) => ResponseHtml(crate::current_teams::block(&home, &state).await.into_string()).into_response(),
        Err(error) => unavailable(&error),
    }
}

/// Only the "Running now" section is returned to htmx, retaining its refresh attributes after replacement.
async fn running_now_fragment(State(home): State<Home>) -> Response {
    match read_state(&home).await {
        Ok(state) => ResponseHtml(crate::running_now::block(&home, &state).await.into_string()).into_response(),
        Err(error) => unavailable(&error),
    }
}

/// Only the gauges section is returned to htmx, retaining its refresh attributes after replacement.
async fn gauges_fragment(State(home): State<Home>) -> Response {
    match read_state(&home).await {
        Ok(state) => ResponseHtml(crate::gauges::block(&home, &state).await.into_string()).into_response(),
        Err(error) => unavailable(&error),
    }
}

/// Only the pauses block, its times in `zone`, is returned to htmx, retaining its refresh attributes after replacement.
async fn current_pauses_fragment(home: Home, zone: Zone) -> Response {
    match read_state(&home).await {
        Ok(state) => {
            ResponseHtml(crate::current_pauses::block(&home, &state, zone).await.into_string()).into_response()
        }
        Err(error) => unavailable(&error),
    }
}

/// Only the shifts block, its planned hand-over times in `zone`, is returned to htmx, retaining its refresh attributes
/// after replacement.
async fn current_shifts_fragment(home: Home, zone: Zone) -> Response {
    match read_state(&home).await {
        Ok(state) => {
            ResponseHtml(crate::current_shifts::block(&home, &state, zone).await.into_string()).into_response()
        }
        Err(error) => unavailable(&error),
    }
}

/// Only the actions block is returned to htmx, retaining its refresh attributes after replacement.
/// With `team=<id>` the block holds that team's runs alone; a team the state does not hold is not found.
async fn current_actions_fragment(State(home): State<Home>, RawQuery(query): RawQuery) -> Response {
    let state = match read_state(&home).await {
        Ok(state) => state,
        Err(error) => return unavailable(&error),
    };
    let block = match crate::bus_logs::team_filter(query.as_deref()) {
        None => crate::current_actions::block(&home, &state).await,
        Some(team) => match TeamId::from_str(team) {
            Ok(team) if state.team(&team).is_some() => crate::current_actions::team_block(&home, &state, &team).await,
            Ok(_) | Err(_) => return not_found(),
        },
    };
    ResponseHtml(block.into_string()).into_response()
}

/// The list of the teams of the state of `home`.
async fn teams_route(State(home): State<Home>) -> Response {
    match read_state(&home).await {
        Ok(state) => {
            let counts = counts_from(&home, &state).await;
            page_response(StatusCode::OK, &counts, |html| {
                html.trusted(&teams::teams_markup(&state, machine_zone(), page_clock()));
            })
        }
        Err(error) => unavailable(&error),
    }
}

/// One team of the state of `home`, or the 404 page when the state has no team with the ID.
async fn team_route(State(home): State<Home>, Path(id): Path<String>) -> Response {
    let Ok(id) = TeamId::from_str(&id) else {
        return not_found();
    };
    match read_state(&home).await {
        Ok(state) => {
            let Some(team) = state.team(&id) else {
                return not_found();
            };
            let now = page_clock();
            let worker_time =
                crate::worker_time::load(&home, team.open_rounds().map(|round| round.id().clone()).collect(), now)
                    .await;
            let counts = counts_from(&home, &state).await;
            let facts = teams::pr_facts(&home, team).await;
            let plans = teams::task_plans(&home, team).await;
            let actions = crate::current_actions::team_block(&home, &state, &id).await;
            let workers = pool_runs::load(&home, &state, Scope::Teams(vec![id.clone()])).await;
            let snapshot = crate::pool::View::load(&home).await;
            let history = teams::HistoryBlocks {
                pool: pool_runs::block(workers.as_deref(), machine_zone(), now, &snapshot),
                worker_time,
            };
            match teams::team_body_with_history(&state, &id, machine_zone(), now, &facts, &plans, &history) {
                Some(body) => page_response(StatusCode::OK, &counts, |html| {
                    html.trusted(&body);
                    html.trusted(&actions);
                }),
                None => not_found(),
            }
        }
        Err(error) => unavailable(&error),
    }
}

/// The bus logs page: the messages of the teams that are not closed and the agentbus log records, newest first, with
/// the `team=<id>` filter and the `page=<n>` paging of the query string.
async fn bus_logs_route(State(home): State<Home>, RawQuery(query): RawQuery) -> Response {
    match read_state(&home).await {
        Ok(state) => {
            let counts = counts_from(&home, &state).await;
            let filter = crate::bus_logs::team_filter(query.as_deref());
            let page = page_number(query.as_deref());
            let scope = crate::bus_logs::Scope::new(&state, filter, machine_zone(), page);
            let logs = crate::bus_logs::load(&home, &scope).await;
            page_response(StatusCode::OK, &counts, |html| {
                html.trusted(&crate::bus_logs::page_markup(&scope, &logs, page, page_clock()));
            })
        }
        Err(error) => unavailable(&error),
    }
}

/// How long connecting to `agent.sock` may take before the page takes the daemon for not answering.
const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// The supervisors' room: the whole conversation the daemon keeps, up to its retained entries. The
/// daemon is asked for itself: a connect to `agent.sock` with a bounded wait, the way the answers and
/// the info page reach the daemon. A stopped daemon with a state that reads is still an outage: the
/// room it keeps is not writable and no later word reaches it.
async fn supervisor_route(State(home): State<Home>) -> Response {
    if !daemon_available(&home).await {
        let configured = supervisors_configured(&home).await;
        let names = crate::supervisor::configured_names(&home).await;
        return page_response(
            StatusCode::OK,
            crate::menu_counts::MenuBadges::StateUnreadable {
                instances: crate::menu_counts::ANSWERING_HOSTS,
            },
            |html| {
                html.trusted(&crate::supervisor::outage_page(configured, &names));
            },
        );
    }
    match read_state(&home).await {
        Ok(state) => {
            let counts = counts_from(&home, &state).await;
            let view = crate::supervisor::View::new(
                &state,
                machine_zone(),
                page_clock(),
                supervisors_configured(&home).await,
                crate::supervisor::configured_names(&home).await,
            )
            .with_labels(crate::supervisor::labels(&home).await)
            .with_questions(crate::questions::load(&state, page_clock()).await);
            page_response(StatusCode::OK, &counts, |html| {
                html.trusted(&crate::supervisor::page_markup(&view));
            })
        }
        Err(error) => unavailable(&error),
    }
}

/// The write form's post route as one merged group, behind the POST layer's guard and with the
/// design's 16 KiB body limit on the encoded form.
fn say_routes(home: Home, answer_timeout: std::time::Duration) -> Router {
    Router::new()
        .route(
            "/supervisor/say",
            post(
                move |home: State<Home>,
                      headers: axum::http::HeaderMap,
                      body: Result<axum::body::Bytes, axum::extract::rejection::BytesRejection>| {
                    supervisor_say_route(home, headers, body, answer_timeout)
                },
            ),
        )
        .layer(axum::extract::DefaultBodyLimit::max(crate::say::MAX_BODY_BYTES))
        .with_state(home)
}

/// Receives one filled write form from the `/supervisor` page. The POST auth layer has already
/// checked the login and the Origin; the handler decodes the fields, sends them to the daemon with
/// the owner's token, and answers with the posting, the daemon's reason, or the outage wording.
///
/// A refused or oversized post writes no entry: the middleware and the body limit refuse before the
/// daemon is contacted, and the daemon keeps its room state itself.
async fn supervisor_say_route(
    State(home): State<Home>,
    headers: axum::http::HeaderMap,
    body: Result<axum::body::Bytes, axum::extract::rejection::BytesRejection>,
    say_timeout: std::time::Duration,
) -> Response {
    let body = match body {
        Ok(body) => body,
        Err(error) => return error.into_response(),
    };
    if !headers.get(header::CONTENT_TYPE).is_some_and(|value| {
        value.as_bytes().split(|byte| *byte == b';').next() == Some(b"application/x-www-form-urlencoded")
    }) {
        return (StatusCode::UNSUPPORTED_MEDIA_TYPE, "expected form-encoded fields").into_response();
    }
    let fields = match crate::answers::fields(&body) {
        Ok(fields) => fields,
        Err(error) => return (StatusCode::BAD_REQUEST, error.to_string()).into_response(),
    };
    let Ok(Some(login)) = SIGNED_IN.try_with(Clone::clone) else {
        return PostRefusal::NoTailscaleLogin.into_response();
    };
    let identity = match agent_core::config::TailscaleLogin::from_str(&login) {
        Ok(identity) => identity,
        Err(_invalid_login) => return PostRefusal::NoTailscaleLogin.into_response(),
    };
    let mut say = match crate::say::SupervisorSay::parse(&fields) {
        Ok(say) => say,
        Err(error) => return (StatusCode::UNPROCESSABLE_ENTITY, error.to_string()).into_response(),
    };
    let submitted_request = say
        .request
        .clone()
        .unwrap_or_else(agent_runtime::room_request_id::fresh);
    say.request = Some(submitted_request.clone());
    let kind = say.kind.clone();
    let submitted_text = say.text.as_str().to_owned();
    let first_line = say.text.as_str().lines().next().unwrap_or_default().trim().to_owned();
    let supervisor = say.supervisor.clone();
    let reply_to = say.reply_to.clone();
    // Every post is an htmx swap of the form itself, so an answer comes as HTML with the form: a
    // refusal keeps the form with the daemon's reason, an outage with the daemon-down wording, and
    // a successful post with the note. As with the answers route, these are 200 responses; htmx
    // swaps no non-2xx answer, and a plain-text one would leave the form without a word on the page.
    let failure = ChoiceFailure {
        supervisor: supervisor.as_ref(),
        reply_to: reply_to.as_ref(),
        text: &submitted_text,
        request: &submitted_request,
    };
    match crate::say::send(&home, identity, say, say_timeout).await {
        Ok(crate::say::Posting::Posted) => {
            say_posted_response(&home, &kind, &login, reply_to.as_ref(), &first_line).await
        }
        Ok(crate::say::Posting::NotConfirmed { request, text }) => {
            tracing::warn!("the write form's post was not confirmed within the deadline");
            say_not_confirmed_response(
                &home,
                &kind,
                supervisor.as_ref(),
                reply_to.as_ref(),
                text.as_str(),
                &request,
            )
            .await
        }
        Ok(crate::say::Posting::Refused(message)) => say_failure_response(&home, &kind, &message, &failure).await,
        Err(error) => {
            tracing::warn!(%error, "the write form could not reach the daemon");
            let outage = "the daemon does not answer: the room cannot be read or written now";
            say_failure_response(&home, &kind, outage, &failure).await
        }
    }
}

/// Renders the confirmation HTML after the daemon accepted a room post.
async fn say_posted_response(
    home: &Home,
    kind: &crate::say::FormKind,
    login: &str,
    reply_to: Option<&agent_core::state::RoomId>,
    first_line: &str,
) -> Response {
    let mut html = Html::new();
    match kind {
        crate::say::FormKind::Choice { .. } => {
            crate::supervisor::choice_answered(&mut html, reply_to, first_line);
        }
        crate::say::FormKind::Write => {
            let names = crate::supervisor::configured_names(home).await;
            html.raw("<p class=\"answered\">").text(&format!("Posted by {login}"));
            if let Some(now) = page_clock() {
                html.raw(" at ")
                    .text(&crate::when::shown(machine_zone(), now, Some(now)));
            }
            html.raw(".</p>");
            crate::supervisor::write_form(&mut html, &names);
        }
    }
    ResponseHtml(html.finish().into_string()).into_response()
}

/// Renders the not-confirmed warning and a retry form keeping the posted text and request id.
async fn say_not_confirmed_response(
    home: &Home,
    kind: &crate::say::FormKind,
    supervisor: Option<&agent_core::ids::SupervisorName>,
    reply_to: Option<&agent_core::state::RoomId>,
    text: &str,
    request: &agent_core::ids::RoomRequestId,
) -> Response {
    let mut html = Html::new();
    html.raw("<p class=\"error\">").text(
        "Not confirmed yet: the daemon is busy and may still write it. Check the room before you send it again; sending it again cannot write it twice.",
    );
    html.raw("</p>");
    match kind {
        crate::say::FormKind::Choice { .. } => {
            crate::supervisor::choice_retry_form(&mut html, supervisor, reply_to, text, request);
        }
        crate::say::FormKind::Write => {
            let names = crate::supervisor::configured_names(home).await;
            crate::supervisor::write_form_kept(&mut html, &names, text, request);
        }
    }
    ResponseHtml(html.finish().into_string()).into_response()
}

/// Submitted fields of a choice post that failed (daemon refusal or outage), kept so the form can
/// be re-rendered in place with its radio buttons, note and request id.
struct ChoiceFailure<'a> {
    /// Target supervisor from the submitted form, if any.
    supervisor: Option<&'a agent_core::ids::SupervisorName>,
    /// Target room entry id from the submitted form, if any.
    reply_to: Option<&'a agent_core::state::RoomId>,
    /// Full composed message text, used by the retry-form fallback when the original entry is unavailable.
    text: &'a str,
    /// Request id of the failed post, kept across retries.
    request: &'a agent_core::ids::RoomRequestId,
}

/// Renders the failure response for either the write form or a choice form, keeping a usable form
/// after the error message.
async fn say_failure_response(
    home: &Home,
    kind: &crate::say::FormKind,
    reason: &str,
    failure: &ChoiceFailure<'_>,
) -> Response {
    match kind {
        crate::say::FormKind::Choice { selected, note } => {
            refused_choice_form(home, reason, failure, selected.as_deref(), note).await
        }
        crate::say::FormKind::Write => refused_form(home, reason).await,
    }
}

/// Renders the error message followed by a usable choice form: the original radio buttons and
/// preserved note when `reply_to` is still in `state.json`, or a retry form with the submitted
/// fields otherwise so `outerHTML` never strands the human without a form.
async fn refused_choice_form(
    home: &Home,
    reason: &str,
    failure: &ChoiceFailure<'_>,
    selected: Option<&str>,
    note: &str,
) -> Response {
    let mut html = Html::new();
    html.raw("<p class=\"error\">").text(reason).raw("</p>");
    let state = match read_state(home).await {
        Ok(state) => Some(state),
        Err(error) => {
            tracing::debug!(
                error = %agent_runtime::process::error_chain(&error),
                "cannot read state to rebuild choice radios; falling back to retry form"
            );
            None
        }
    };
    let rebuilt = failure.reply_to.and_then(|id| {
        let entry = state.as_ref()?.room().iter().find(|entry| entry.id == *id)?;
        if entry.kind != agent_core::state::RoomKind::Message {
            return None;
        }
        let agent_core::state::RoomAuthor::Supervisor(entry_supervisor) = &entry.from else {
            return None;
        };
        let choices = agent_core::room::choices(entry.text.as_str())?;
        Some((id, failure.supervisor.unwrap_or(entry_supervisor), choices))
    });
    if let Some((entry_id, supervisor, choices)) = rebuilt {
        crate::supervisor::choice_form(
            &mut html,
            &crate::supervisor::ChoiceForm {
                entry_id,
                supervisor,
                choices: &choices,
                request: failure.request,
                selected,
                note,
            },
        );
    } else {
        crate::supervisor::choice_retry_form(
            &mut html,
            failure.supervisor,
            failure.reply_to,
            failure.text,
            failure.request,
        );
    }
    ResponseHtml(html.finish().into_string()).into_response()
}

/// The write form, above it the reason the last post was not kept: one `ResponseHtml` answer for a
/// daemon refusal and for a daemon the dashboard could not reach, so the form stays usable.
async fn refused_form(home: &Home, reason: &str) -> Response {
    let names = crate::supervisor::configured_names(home).await;
    let mut html = Html::new();
    html.raw("<p class=\"error\">").text(reason).raw("</p>");
    crate::supervisor::write_form(&mut html, &names);
    ResponseHtml(html.finish().into_string()).into_response()
}

/// Whether the daemon answers: one connect to `agent.sock`, bounded by
/// [`CONNECT_TIMEOUT`], and the connection dropped again. A failure to connect is the outage
/// itself — the wording is for the human, the reason of the connect goes to the log.
async fn daemon_available(home: &Home) -> bool {
    match tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::UnixStream::connect(home.socket_file())).await {
        Ok(Ok(_stream)) => true,
        Ok(Err(error)) => {
            tracing::debug!(%error, path = %home.socket_file().display(), "the daemon does not accept on agent.sock");
            false
        }
        Err(elapsed) => {
            tracing::debug!(%elapsed, path = %home.socket_file().display(), "connecting to agent.sock took too long");
            false
        }
    }
}

/// Whether supervisors are configured: the runtime keeps a `supervisors` directory only when `[supervisors]` is
/// non-empty, and removes it when the last one goes (`control_tokens::write_supervisor_tokens`).
async fn supervisors_configured(home: &Home) -> bool {
    match tokio::fs::try_exists(home.root().join(agent_runtime::control_tokens::SUPERVISORS_DIR)).await {
        Ok(exists) => exists,
        Err(error) => {
            // An unreadable home cannot name a supervisor either; the page shows its no-supervisors wording.
            tracing::debug!(%error, "cannot look for the supervisors directory; showing the page without supervisors");
            false
        }
    }
}

/// The cursor of an incremental supervisor-room request from `after=<id>`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RoomAfter {
    /// No `after` parameter was given: return the whole room block.
    Absent,
    /// An empty `after=` parameter was given (room had no entries yet): return `204` while still empty
    /// and questions match, or resync the whole room once an entry or question change arrives.
    Empty,
    /// A valid room entry id was given: return only newer entries, or the whole room if dropped.
    Id(agent_core::state::RoomId),
    /// An `after` parameter was given but could not be parsed as a room id: return the whole room to repair the page.
    Invalid,
}

/// Returns the raw value of `key` in a `&`-delimited query string, if present.
pub(crate) fn query_param<'a>(query: Option<&'a str>, key: &str) -> Option<&'a str> {
    query.unwrap_or_default().split('&').find_map(|pair| {
        let (name, value) = pair.split_once('=')?;
        (name == key).then_some(value)
    })
}

/// Parses the optional `after=<id>` cursor from a supervisor-room fragment query string.
fn parse_room_after(query: Option<&str>) -> RoomAfter {
    let Some(raw) = query_param(query, "after") else {
        return RoomAfter::Absent;
    };
    if raw.is_empty() {
        return RoomAfter::Empty;
    }
    match raw.parse() {
        Ok(id) => RoomAfter::Id(id),
        Err(agent_core::state::InvalidRoomId) => RoomAfter::Invalid,
    }
}

/// Returns whether the client sent a `questions` signature that differs from the current room's questions.
fn questions_changed(query: Option<&str>, view: &crate::supervisor::View<'_>) -> bool {
    query_param(query, "questions").is_some_and(|client_sig| client_sig != crate::supervisor::questions_signature(view))
}

/// Returns a whole `#supervisor-room` block with `HX-Retarget` and `HX-Reswap` so htmx replaces the entire
/// section even when the triggering element normally appends into `.room`.
fn whole_room_response(markup: crate::html::Markup) -> Response {
    (
        [
            (header::HeaderName::from_static("hx-retarget"), "#supervisor-room"),
            (header::HeaderName::from_static("hx-reswap"), "outerHTML"),
        ],
        ResponseHtml(markup.into_string()),
    )
        .into_response()
}

/// The room's live block alone, or only the entries after `?after=<id>`, for the htmx reload of the page.
/// The daemon is asked for itself like on the page, so the block never swaps the outage wording back out
/// while the daemon is still away. A state that does not read with the daemon running answers 503 like
/// the other error fragments do: htmx swaps nothing into `#supervisor-room` then, so the automatic reload
/// lives on and the page recovers when the state reads again.
async fn supervisor_fragment_route(State(home): State<Home>, RawQuery(query): RawQuery) -> Response {
    let configured = supervisors_configured(&home).await;
    let names = if configured {
        crate::supervisor::configured_names(&home).await
    } else {
        Vec::new()
    };
    if !daemon_available(&home).await {
        return whole_room_response(crate::supervisor::outage_section(configured, &names));
    }
    let state = match read_state(&home).await {
        Ok(state) => state,
        Err(error) => {
            tracing::debug!(error = %agent_runtime::process::error_chain(&error), "cannot read state for supervisor room fragment");
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
    };
    let view = crate::supervisor::View::new(&state, machine_zone(), page_clock(), configured, names)
        .with_labels(crate::supervisor::labels(&home).await)
        .with_questions(crate::questions::load(&state, page_clock()).await);
    match parse_room_after(query.as_deref()) {
        RoomAfter::Absent | RoomAfter::Invalid => whole_room_response(crate::supervisor::fragment_markup(&view)),
        RoomAfter::Empty => {
            if questions_changed(query.as_deref(), &view) || !state.room().is_empty() {
                whole_room_response(crate::supervisor::fragment_markup(&view))
            } else {
                StatusCode::NO_CONTENT.into_response()
            }
        }
        RoomAfter::Id(after) => {
            if questions_changed(query.as_deref(), &view) {
                return whole_room_response(crate::supervisor::fragment_markup(&view));
            }
            match crate::supervisor::fragment_after(&view, &after) {
                crate::supervisor::RoomDelta::Append(markup) => ResponseHtml(markup.into_string()).into_response(),
                crate::supervisor::RoomDelta::UpToDate => StatusCode::NO_CONTENT.into_response(),
                crate::supervisor::RoomDelta::Resync(markup) => whole_room_response(markup),
            }
        }
    }
}

/// The open-turn block alone, reloaded whole on `sse:state` without redrawing `.room`.
async fn supervisor_turn_fragment_route(State(home): State<Home>) -> Response {
    if !daemon_available(&home).await {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let state = match read_state(&home).await {
        Ok(state) => state,
        Err(error) => {
            tracing::debug!(error = %agent_runtime::process::error_chain(&error), "cannot read state for supervisor turn fragment");
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
    };
    let view = crate::supervisor::View::new(&state, machine_zone(), page_clock(), false, Vec::new())
        .with_labels(crate::supervisor::labels(&home).await);
    ResponseHtml(crate::supervisor::turn_fragment_markup(&view).into_string()).into_response()
}

/// The tasks in state and history-backed pool workers of its teams.
async fn tasks_route(State(home): State<Home>) -> Response {
    match read_state(&home).await {
        Ok(state) => {
            let counts = counts_from(&home, &state).await;
            let activity = tasks::task_activity(&home, &state).await;
            let workers = pool_runs::load(
                &home,
                &state,
                Scope::Teams(state.teams().iter().map(|team| team.id().clone()).collect()),
            )
            .await;
            let snapshot = crate::pool::View::load(&home).await;
            page_response(StatusCode::OK, &counts, |html| {
                html.trusted(&tasks::tasks_markup(&state, machine_zone(), page_clock(), &activity));
                html.trusted(&pool_runs::block(
                    workers.as_deref(),
                    machine_zone(),
                    page_clock(),
                    &snapshot,
                ));
            })
        }
        Err(error) => unavailable(&error),
    }
}

/// A state or history-backed pool-worker task with paged run records; 404 when neither source knows it.
async fn task_route(home: Home, sizes: Arc<worktrees::SizeCache>, id: String, query: Option<String>) -> Response {
    let Ok(id) = TaskId::from_str(&id) else {
        return not_found();
    };
    let before = match before_sequence(query.as_deref()) {
        Ok(before) => before,
        Err(error) => {
            return page_response(StatusCode::BAD_REQUEST, &crate::menu_counts::MenuCounts::ZERO, |html| {
                html.raw("<p>").text(&error.to_string()).raw("</p>");
            });
        }
    };
    let state = match read_state(&home).await {
        Ok(state) => state,
        Err(error) => return unavailable(&error),
    };
    let Some(found) = state.find_task(&id) else {
        let workers = match pool_runs::load(&home, &state, Scope::Task(id.clone())).await {
            Ok(workers) => workers,
            Err(error) => return unavailable(&error),
        };
        let Some(worker) = workers.first() else {
            return not_found();
        };
        let history = match tasks::task_history(&home, &id, before).await {
            Ok(history) => history,
            Err(error) => return unavailable(&error),
        };
        let snapshot = crate::pool::View::load(&home).await;
        return page_response(StatusCode::OK, &counts_from(&home, &state).await, |html| {
            html.trusted(&tasks::worker_markup(
                worker,
                &history,
                machine_zone(),
                page_clock(),
                &snapshot,
            ));
        });
    };
    let counts = counts_from(&home, &state).await;
    let history = match tasks::task_history(&home, &id, before).await {
        Ok(history) => history,
        Err(error) => return unavailable(&error),
    };
    let plan = crate::current_teams::task_plan(&home, found.team, &id).await;
    // The worktree is looked at once, on a blocking thread as the diff page runs git: whether its directory is on disk
    // and, when it is, the GitHub comparison of its branch when origin has the branch. Every part of the page uses
    // this one answer.
    let (on_disk, github_link) = match history.newest.as_ref().and_then(crate::tasks::run_start_of) {
        Some(run) => {
            let worktree_path = run.worktree.as_path().to_path_buf();
            let branch = run.branch.as_str().to_owned();
            let probed = tokio::task::spawn_blocking(move || {
                let on_disk = worktree_path.is_dir();
                let link = if on_disk {
                    crate::worktrees::link_for(&worktree_path, &branch)
                } else {
                    None
                };
                (on_disk, link)
            })
            .await;
            match probed {
                Ok(probed) => probed,
                Err(error) => return unavailable(&error),
            }
        }
        None => (false, None),
    };
    // Read after the last await: the measurement of the worktree starts here and the answer is the cache's.
    let worktree = tasks::worktree_size(&sizes, &history, on_disk, std::time::Instant::now());
    match tasks::task_markup(
        &state,
        &id,
        machine_zone(),
        page_clock(),
        &history,
        plan.as_ref(),
        tasks::WorktreeFacts {
            github_link: github_link.as_deref(),
            size: &worktree,
            on_disk,
        },
    ) {
        Some(body) => page_response(StatusCode::OK, &counts, |html| {
            html.trusted(&body);
        }),
        None => not_found(),
    }
}

/// `GET /task/<id>/log`: follows the log of a state or history-backed pool-worker task; 404 for unknown IDs.
async fn task_log_route(home: Home, logs: TaskLogs, id: String) -> Response {
    let Ok(id) = TaskId::from_str(&id) else {
        return not_found();
    };
    let state = match read_state(&home).await {
        Ok(state) => state,
        Err(error) => return unavailable(&error),
    };
    if state.find_task(&id).is_none() {
        match pool_runs::load(&home, &state, Scope::Task(id.clone())).await {
            Ok(workers) if workers.is_empty() => return not_found(),
            Ok(_) => {}
            Err(error) => return unavailable(&error),
        }
    }
    task_log::stream(&home, &logs, &id)
}

/// Why a query string of a task page is refused.
#[derive(Debug, thiserror::Error)]
enum QueryError {
    /// The `before=` cursor is present but is not a sequence number, so no page can be told from it.
    #[error("the cursor before= of the page is not a sequence number")]
    BadCursor {
        /// Why the value is not a number.
        source: std::num::ParseIntError,
    },
}

/// The sequence of the newest record a page of actions shows, from the query string `before=<seq>`; `None` when the
/// first page is asked for, and an error when `before=` is given with a value that is not a sequence number.
fn before_sequence(query: Option<&str>) -> Result<Option<u64>, QueryError> {
    let Some(value) = query
        .unwrap_or_default()
        .split('&')
        .find_map(|pair| pair.strip_prefix("before="))
    else {
        return Ok(None);
    };
    value
        .parse::<u64>()
        .map(Some)
        .map_err(|source| QueryError::BadCursor { source })
}

/// The worktrees page: the directories under the worktrees directory and the worktrees the state names. The sizes
/// and times come from the cache, which measures the due directories in the background.
async fn worktrees_route(home: Home, sizes: Arc<worktrees::SizeCache>) -> Response {
    let state = match read_state(&home).await {
        Ok(state) => state,
        Err(error) => return unavailable(&error),
    };
    let scan_home = home.clone();
    // The directories are read off the async runtime, with the branch of each read from its `HEAD` file.
    let scanned = tokio::task::spawn_blocking(move || {
        worktrees::on_disk(&scan_home).map(|disk| {
            let links = worktrees::github_links(&disk);
            (disk, links)
        })
    });
    let (disk, links) = match scanned.await {
        Ok(Ok(scanned)) => scanned,
        Ok(Err(error)) => return unavailable(&error),
        Err(error) => return unavailable(&error),
    };
    let now = std::time::Instant::now();
    let paths: Vec<_> = disk.iter().map(|checkout| checkout.path.clone()).collect();
    worktrees::refresh(&sizes, &paths, now);
    let listing = worktrees::listing(&home, worktrees::named(&state), disk, &sizes);
    let counts = counts_from(&home, &state).await;
    page_response(StatusCode::OK, &counts, |html| {
        html.trusted(&worktrees::markup_linked(
            &listing,
            machine_zone(),
            page_clock(),
            now,
            &links,
        ));
    })
}

/// The diff page: `GET /diff/<task>` shows what the branch of the task's worktree changed since it left `main`. Git
/// runs off the async runtime; a task id that is not one, a worktree that is not on disk and a repository without
/// `main` are not found, and a git that fails says what kind of failure it was, with no path.
async fn diff_route(State(home): State<Home>, Path(id): Path<String>) -> Response {
    let Ok(task) = agent_core::ids::TaskId::from_str(&id) else {
        return diff_not_found(&format!("no worktree for {id}"));
    };
    let counts = menu_counts_for(&home).await;
    match tokio::task::spawn_blocking(move || worktrees::diff_markup(&home, &task)).await {
        Ok(Ok(markup)) => page_response(StatusCode::OK, counts, |html| {
            html.trusted(&markup);
        }),
        Ok(result @ Err(_)) => diff_response(result),
        Err(error) => unavailable(&error),
    }
}

/// The diff page for what [`worktrees::diff_markup`] gave: the diff, a page that is not found (no worktree, no `main`)
/// or a `503` that names the kind of failure and never the path inside the error.
fn diff_response(result: Result<Markup, worktrees::DiffError>) -> Response {
    match result {
        Ok(markup) => page_response(StatusCode::OK, &crate::menu_counts::MenuCounts::ZERO, |html| {
            html.trusted(&markup);
        }),
        Err(error) => match error.failure() {
            None => diff_not_found(&error.to_string()),
            Some(failure) => page_response(
                StatusCode::SERVICE_UNAVAILABLE,
                &crate::menu_counts::MenuCounts::ZERO,
                |html| {
                    html.raw("<h1>Diff unavailable</h1><p>")
                        .text(failure.text())
                        .raw("</p>");
                },
            ),
        },
    }
}

/// The page of a diff that does not exist, saying `why`.
fn diff_not_found(why: &str) -> Response {
    page_response(StatusCode::NOT_FOUND, &crate::menu_counts::MenuCounts::ZERO, |html| {
        html.raw("<h1>Not found</h1><p>").text(why).raw("</p>");
    })
}

/// The info page: the versions, the repositories on disk with their branches, and GitHub's answers, kept for a minute.
/// The disk is read off the async runtime; the answers and the sizes come from the cache of the router.
async fn info_route(home: Home, cache: Arc<info::Cache>) -> Response {
    let scan_home = home.clone();
    // The GitHub links come from git commands, which are waited for here too.
    let scanned = tokio::task::spawn_blocking(move || {
        let disk = worktrees::on_disk(&scan_home).map(|disk| {
            let links = worktrees::github_links(&disk);
            (disk, links)
        });
        (info::repositories(&scan_home), disk)
    });
    let (found, (disk, links)) = match scanned.await {
        Ok((Ok(found), Ok(disk))) => (found, disk),
        Ok((Err(error), _)) => return unavailable(&error),
        Ok((_, Err(error))) => return unavailable(&error),
        Err(error) => return unavailable(&error),
    };
    let counts = menu_counts_for(&home).await;
    let views = info::views(&home, found, &disk, &links, &cache, std::time::Instant::now()).await;
    page_response(StatusCode::OK, counts, |html| {
        html.trusted(&info::markup(&views, machine_zone(), page_clock()));
    })
}

/// The menu counts derived from an already loaded `state`.
async fn counts_from(home: &Home, state: &agent_core::state::State) -> crate::menu_counts::MenuCounts {
    crate::menu_counts::with_pool(home, state).await
}

/// Reads `state.json` for pages that do not load it themselves. A state that cannot be read leaves the page as it is
/// and shows its five counts as unknown, never as zero; the answering hosts are still counted.
async fn menu_counts_for(home: &Home) -> crate::menu_counts::MenuBadges {
    match read_state(home).await {
        Ok(state) => crate::menu_counts::MenuBadges::Counted(counts_from(home, &state).await),
        Err(error) => {
            // The page says what it is about without the state; the badges say that the state is unreadable.
            tracing::debug!(%error, "state unreadable while building menu counts; showing unknown state counts");
            crate::menu_counts::MenuBadges::StateUnreadable {
                instances: crate::menu_counts::ANSWERING_HOSTS,
            }
        }
    }
}

/// A page of the dashboard in the layout, answered with `status`.
fn page_response(
    status: StatusCode,
    counts: impl Into<crate::menu_counts::MenuBadges>,
    body: impl FnOnce(&mut Html),
) -> Response {
    let mut html = Html::new();
    body(&mut html);
    (status, ResponseHtml(layout_with(&html.finish(), counts))).into_response()
}

/// Builds the dashboard routes without opening or writing harness files.
pub fn router() -> Router {
    Router::new()
        .route("/", get(async || ResponseHtml(layout(None))))
        .route("/static/{file}", get(async |path| static_file(path)))
        .route(
            "/favicon.ico",
            get(async || static_file(Path("favicon.png".to_owned()))),
        )
        .fallback(async || not_found())
}

/// The rounds list: the page of the state of `home` that the query asks for.
async fn rounds_route(State(home): State<Home>, RawQuery(query): RawQuery) -> Response {
    let page = page_number(query.as_deref());
    match read_state(&home).await {
        Ok(state) => {
            let counts = counts_from(&home, &state).await;
            let links = pull_links(&home, &state, None).await;
            let mut html = Html::new();
            html.raw("<h1>").text("Rounds").raw("</h1>");
            html.trusted(&rounds_page_linked(
                &state,
                machine_zone(),
                page_clock(),
                page,
                PAGE_SIZE,
                &links,
            ));
            (StatusCode::OK, ResponseHtml(layout_with(&html.finish(), &counts))).into_response()
        }
        Err(error) => unavailable(&error),
    }
}

/// One round: its facts and its story from the history of `home`, or the 404 page when the state has no round with the
/// ID.
async fn round_route(State(home): State<Home>, Path(id): Path<String>) -> Response {
    let Ok(id) = RoundId::from_str(&id) else {
        return not_found();
    };
    let state = match read_state(&home).await {
        Ok(state) => state,
        Err(error) => return unavailable(&error),
    };
    if !is_known(&state, &id) {
        return not_found();
    }
    let zone = machine_zone();
    let links = pull_links(&home, &state, Some(&id)).await;
    let now = page_clock();
    let worker_time = crate::worker_time::load(&home, vec![id.clone()], now).await;
    let history = home.history_file();
    // SQLite blocks while it reads the history: the read runs on a blocking thread, not on the async workers.
    let read = id.clone();
    let story = match tokio::task::spawn_blocking(move || story_of(&history, &read, zone)).await {
        Ok(Ok(story)) => story,
        Ok(Err(error)) => return unavailable(&error),
        Err(source) => return unavailable(&StoryError::Task(source)),
    };
    let workers = pool_runs::load(&home, &state, Scope::Round(id.clone())).await;
    match round_body_linked(&state, &id, zone, now, &story, &links) {
        Some(body) => {
            let counts = counts_from(&home, &state).await;
            let mut html = Html::new();
            html.trusted(&body);
            if let Some(text) = worker_time.get(&id) {
                html.raw("<p>").text(text).raw("</p>");
            }
            let snapshot = crate::pool::View::load(&home).await;
            html.trusted(&pool_runs::block(workers.as_deref(), zone, now, &snapshot));
            (StatusCode::OK, ResponseHtml(layout_with(&html.finish(), &counts))).into_response()
        }
        None => not_found(),
    }
}

/// The models page: every configured agent and investigator, the running ones first.
async fn models_route(State(dashboard): State<Dashboard>) -> Response {
    match Facts::load(&dashboard.home, dashboard.zone).await {
        Ok(facts) => {
            let counts = counts_from(&dashboard.home, &facts.state).await;
            (
                StatusCode::OK,
                ResponseHtml(layout_with(&models::models_page(&facts).finish(), &counts)),
            )
                .into_response()
        }
        Err(error) => unavailable(&error),
    }
}

/// One model: its configuration, account and tasks, or the 404 page when the configuration has no agent with the name.
async fn model_route(State(dashboard): State<Dashboard>, Path(name): Path<String>) -> Response {
    match Facts::load(&dashboard.home, dashboard.zone).await {
        Ok(facts) => match models::model_page(&facts, &name) {
            Some(mut page) => {
                let counts = counts_from(&dashboard.home, &facts.state).await;
                {
                    let Ok(agent) = name.parse() else {
                        return not_found();
                    };
                    let workers = pool_runs::load(&dashboard.home, &facts.state, Scope::Agent(agent)).await;
                    let snapshot = crate::pool::View::load(&dashboard.home).await;
                    page.trusted(&pool_runs::block(
                        workers.as_deref(),
                        facts.zone,
                        Some(facts.now),
                        &snapshot,
                    ));
                }
                (StatusCode::OK, ResponseHtml(layout_with(&page.finish(), &counts))).into_response()
            }
            None => not_found(),
        },
        Err(error) => unavailable(&error),
    }
}

/// The daemon logs page, or with `fragment` its refreshing part: the rows of the history that the query asks for.
async fn demon_logs_route(home: Home, query: Option<String>, fragment: bool) -> Response {
    let request = crate::demon_logs::Request::parse(query.as_deref());
    match crate::demon_logs::load(&home, &request).await {
        Ok(entries) => {
            let (zone, now) = (machine_zone(), page_clock());
            if fragment {
                ResponseHtml(crate::demon_logs::rows_markup(&request, &entries, zone, now).into_string())
                    .into_response()
            } else {
                let counts = menu_counts_for(&home).await;
                page_response(StatusCode::OK, counts, |html| {
                    html.trusted(&crate::demon_logs::page_markup(&request, &entries, zone, now));
                })
            }
        }
        Err(error) => {
            let counts = menu_counts_for(&home).await;
            page_response(StatusCode::SERVICE_UNAVAILABLE, counts, |html| {
                html.raw("<p>")
                    .text("history unavailable: ")
                    .text(&error.to_string())
                    .raw("</p>");
            })
        }
    }
}

/// The questions page: every questions file of the teams that are open and of the closed ones of the last week.
async fn questions_route(State(home): State<Home>) -> Response {
    match read_state(&home).await {
        Ok(state) => {
            let counts = counts_from(&home, &state).await;
            let now = page_clock();
            let rows = crate::questions::load(&state, now).await;
            let mut html = Html::new();
            html.trusted(&crate::questions::page_markup(&rows, machine_zone(), now));
            (StatusCode::OK, ResponseHtml(layout_with(&html.finish(), &counts))).into_response()
        }
        Err(error) => unavailable(&error),
    }
}

/// The list of the questions page alone, with its reload attributes; htmx swaps it on each state change.
async fn questions_list_fragment(State(home): State<Home>) -> Response {
    match read_state(&home).await {
        Ok(state) => {
            let now = page_clock();
            let rows = crate::questions::load(&state, now).await;
            ResponseHtml(crate::questions::list_markup(&rows, machine_zone(), now).into_string()).into_response()
        }
        Err(error) => unavailable(&error),
    }
}

/// The menu badge with the number of unanswered questions files; htmx swaps it on load and on each state change.
async fn questions_badge_fragment(State(home): State<Home>) -> Response {
    match read_state(&home).await {
        Ok(state) => {
            let rows = crate::questions::load(&state, page_clock()).await;
            ResponseHtml(crate::questions::badge_markup(&rows).into_string()).into_response()
        }
        Err(error) => unavailable(&error),
    }
}

/// One live count badge of the menu; htmx swaps it on load and on each state change. An unknown page name returns 404.
async fn count_badge_fragment(State(home): State<Home>, Path(page): Path<String>) -> Response {
    let Some(page) = crate::menu_counts::CountPage::from_segment(&page) else {
        return not_found();
    };
    let badges = menu_counts_for(&home).await;
    ResponseHtml(badges.badge(page).into_string()).into_response()
}

/// The page that says a part of the state or of the history cannot be read; the error's text names no path and no
/// value of it.
fn unavailable(error: &dyn std::error::Error) -> Response {
    page_response(
        StatusCode::SERVICE_UNAVAILABLE,
        &crate::menu_counts::MenuCounts::ZERO,
        |html| {
            html.raw("<p>")
                .text("The data of the harness cannot be read: ")
                .text(&error.to_string())
                .raw("</p>");
        },
    )
}

/// The page asked for by the query string `page=N`. A page is counted from one: a missing or non-numeric value, or
/// zero, is the first page.
fn page_number(query: Option<&str>) -> usize {
    query
        .unwrap_or_default()
        .split('&')
        .find_map(|pair| pair.strip_prefix("page="))
        .and_then(|number| number.parse::<usize>().ok())
        .unwrap_or(1)
        .max(1)
}

/// Why a POST request was refused.
///
/// Each variant has a distinct [`std::fmt::Display`] text that is sent as the 403 body.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
enum PostRefusal {
    /// Answering is off: `[web] allowed_logins` is empty.
    #[error("answering is off: [web] allowed_logins is empty")]
    AnsweringOff,
    /// No `Tailscale-User-Login` header, or it is not valid ASCII.
    #[error("no Tailscale login")]
    NoTailscaleLogin,
    /// The login in the header is not listed in the allowed logins.
    #[error("login {0} may not answer")]
    LoginNotAllowed(TailscaleLogin),
    /// The `Origin` header is missing, or does not match `https://<Host>` or `http://<Host>` of the request.
    #[error("wrong origin")]
    WrongOrigin,
    /// No listed login, and no tailnet address in `X-Forwarded-For` to name the device by.
    #[error("no Tailscale login and no tailnet address of the device")]
    NoTailnetAddress,
    /// No listed login, and tailscaled cannot name the device of the request's address.
    #[error("the device of the request cannot be named: {0}")]
    DeviceUnknown(String),
    /// No listed login, and the device carries none of the allowed tags.
    #[error("device {0} has none of the tags of [web] allowed_tags")]
    DeviceNotAllowed(String),
}

impl axum::response::IntoResponse for PostRefusal {
    fn into_response(self) -> Response {
        (StatusCode::FORBIDDEN, self.to_string()).into_response()
    }
}

/// The state shared by the POST auth middleware and login extractor.
#[derive(Clone)]
struct AuthLayerState {
    /// The allowed Tailscale logins; with no `tags` either, answering is off.
    allowed: Vec<TailscaleLogin>,
    /// The tags whose devices may post; empty means only `allowed` may.
    tags: Vec<agent_core::config::TailscaleTag>,
    /// The socket of the local tailscaled, asked for the device of a request.
    socket: std::path::PathBuf,
}

impl AuthLayerState {
    /// Who may post with logins alone: `allowed`, and no tags.
    fn logins(allowed: Vec<TailscaleLogin>) -> Self {
        Self {
            allowed,
            tags: Vec::new(),
            socket: std::path::PathBuf::from(crate::tailnet::SOCKET),
        }
    }
}

tokio::task_local! {
    /// Allowed login of this request; the scope ends with the response handler.
    static SIGNED_IN: Option<String>;
}

/// Axum middleware that checks every POST request's `Tailscale-User-Login` and `Origin` headers.
async fn post_auth_middleware(
    State(auth): State<AuthLayerState>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let login = if request.method() == axum::http::Method::POST {
        match authorize(&auth, request.headers()).await {
            Ok(login) => login,
            Err(refusal) => return refusal.into_response(),
        }
    } else {
        signed_in_display(request.headers(), &auth.allowed)
    };
    SIGNED_IN.scope(login, next.run(request)).await
}

/// Checks a POST: a listed login, as [`check_auth`] does, or else a device that carries one of the allowed tags. Gives
/// who the request acts as: the login, or `<device>@<tag>` for a device.
async fn authorize(auth: &AuthLayerState, headers: &axum::http::HeaderMap) -> Result<Option<String>, PostRefusal> {
    let host = headers.get(axum::http::header::HOST);
    let refusal = match check_auth(&auth.allowed, headers, host) {
        Ok(()) => return Ok(signed_in_display(headers, &auth.allowed)),
        Err(refusal) => refusal,
    };
    // A wrong origin comes after a listed login: the device does not change it.
    if auth.tags.is_empty() || refusal == PostRefusal::WrongOrigin {
        return Err(refusal);
    }
    let identity = trusted_device(auth, headers).await?;
    check_origin(headers, host)?;
    Ok(Some(identity))
}

/// Who the device that sent `headers` is, `<device>@<tag>`, when it carries one of the allowed tags.
async fn trusted_device(auth: &AuthLayerState, headers: &axum::http::HeaderMap) -> Result<String, PostRefusal> {
    let address = forwarded_address(headers).ok_or(PostRefusal::NoTailnetAddress)?;
    let device = crate::tailnet::whois(&auth.socket, address)
        .await
        .map_err(|error| PostRefusal::DeviceUnknown(error.to_string()))?;
    let Some(tag) = auth
        .tags
        .iter()
        .find(|tag| device.tags.iter().any(|carried| carried == tag.as_str()))
    else {
        return Err(PostRefusal::DeviceNotAllowed(device.name));
    };
    TailscaleLogin::from_str(&format!("{}@{tag}", device.name))
        .map(|identity| identity.to_string())
        // A device name that cannot make an identity is refused like an untrusted device.
        .map_err(|_invalid_identity| PostRefusal::DeviceNotAllowed(device.name))
}

/// The address `tailscale serve` put last in `X-Forwarded-For`: the tailnet address of the device that sent the request.
fn forwarded_address(headers: &axum::http::HeaderMap) -> Option<std::net::IpAddr> {
    headers
        .get("X-Forwarded-For")?
        .to_str()
        .ok()?
        .rsplit(',')
        .next()?
        .trim()
        .parse()
        .ok()
}

/// Checks the Tailscale login and Origin headers against `allowed`.
fn check_auth(
    allowed: &[TailscaleLogin],
    headers: &axum::http::HeaderMap,
    host_header: Option<&axum::http::HeaderValue>,
) -> Result<(), PostRefusal> {
    if allowed.is_empty() {
        return Err(PostRefusal::AnsweringOff);
    }
    // Tailscale-User-Login: lowercased; if not present or not valid ASCII, treat as no login.
    let login = headers
        .get("Tailscale-User-Login")
        .and_then(|v| v.to_str().ok())
        .map(str::to_lowercase);
    let Some(login) = login else {
        return Err(PostRefusal::NoTailscaleLogin);
    };
    // A Tailscale login that does not parse (e.g. non-ASCII bytes) is treated as absent:
    // the caller cannot know that the agent expects an e-mail address.
    let login = match TailscaleLogin::from_str(&login) {
        Ok(login) => login,
        // Invalid identity text has the same specified refusal as an absent identity.
        Err(_invalid_login) => return Err(PostRefusal::NoTailscaleLogin),
    };
    if !allowed.iter().any(|a| a.as_str() == login.as_str()) {
        return Err(PostRefusal::LoginNotAllowed(login));
    }
    check_origin(headers, host_header)
}

/// Checks that the `Origin` header is `https://<Host>` or `http://<Host>`. No Host or no origin → wrong origin.
fn check_origin(
    headers: &axum::http::HeaderMap,
    host_header: Option<&axum::http::HeaderValue>,
) -> Result<(), PostRefusal> {
    let host = host_header
        .and_then(|v| v.to_str().ok())
        .ok_or(PostRefusal::WrongOrigin)?;
    let origin = headers
        .get(axum::http::header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .ok_or(PostRefusal::WrongOrigin)?;
    let expected_https = format!("https://{host}");
    let expected_http = format!("http://{host}");
    if origin != expected_https && origin != expected_http {
        return Err(PostRefusal::WrongOrigin);
    }
    Ok(())
}

/// Validates the current questions file and submits every verdict through the daemon socket, waiting at most
/// `answer_timeout` for the daemon's reply; the time of an accepted answer is shown in `zone`.
async fn answer_route(
    State(home): State<Home>,
    Path((raw_task, raw_number)): Path<(String, String)>,
    headers: axum::http::HeaderMap,
    body: Result<axum::body::Bytes, axum::extract::rejection::BytesRejection>,
    zone: Zone,
    answer_timeout: std::time::Duration,
) -> Response {
    let task = match TaskId::from_str(&raw_task) {
        Ok(task) => task,
        Err(_invalid_id) => return (StatusCode::CONFLICT, "unknown task").into_response(),
    };
    let number = match raw_number.parse::<std::num::NonZeroU32>() {
        Ok(number) => number,
        Err(_invalid_number) => return (StatusCode::CONFLICT, "unknown questions number").into_response(),
    };
    let state = match read_state(&home).await {
        Ok(state) => state,
        Err(error) => {
            tracing::warn!(%error, "cannot read state for a dashboard answer");
            return (StatusCode::CONFLICT, "cannot read the current questions state").into_response();
        }
    };
    let Some(found) = state.find_task(&task) else {
        return (StatusCode::CONFLICT, "unknown task").into_response();
    };
    let Some(question) = found
        .member
        .questions()
        .iter()
        .find(|question| question.number() == number)
    else {
        return (StatusCode::CONFLICT, "unknown questions number").into_response();
    };
    if !question.is_open() {
        return (StatusCode::CONFLICT, "questions file is already answered").into_response();
    }
    let text = match crate::answers::read(&home, &task, number).await {
        Ok(text) => text,
        Err(error) => {
            tracing::warn!(%error, "cannot read questions for a dashboard answer");
            return (StatusCode::CONFLICT, "questions file cannot be read").into_response();
        }
    };
    let file = match agent_core::questions::QuestionsFile::parse(&text) {
        Ok(file) => file,
        Err(_invalid_file) => return (StatusCode::CONFLICT, "questions file cannot be parsed").into_response(),
    };
    if file.is_answered() {
        return (StatusCode::CONFLICT, "questions file is already answered").into_response();
    }
    let body = match body {
        Ok(body) => body,
        Err(error) => return error.into_response(),
    };
    if !headers.get(header::CONTENT_TYPE).is_some_and(|value| {
        value.as_bytes().split(|byte| *byte == b';').next() == Some(b"application/x-www-form-urlencoded")
    }) {
        return (StatusCode::UNSUPPORTED_MEDIA_TYPE, "expected form-encoded answers").into_response();
    }
    let fields = match crate::answers::fields(&body) {
        Ok(fields) => fields,
        Err(error) => return (StatusCode::BAD_REQUEST, error.to_string()).into_response(),
    };
    let answers = match crate::answers::verdicts(&file, &fields) {
        Ok(answers) => answers,
        Err(error) => return (StatusCode::UNPROCESSABLE_ENTITY, error.to_string()).into_response(),
    };
    let Ok(Some(login)) = SIGNED_IN.try_with(Clone::clone) else {
        return PostRefusal::NoTailscaleLogin.into_response();
    };
    let identity = match TailscaleLogin::from_str(&login) {
        Ok(login) => login,
        Err(_invalid_login) => return PostRefusal::NoTailscaleLogin.into_response(),
    };
    let answer = agent_core::protocol::AnswerRequest {
        task: task.clone(),
        number,
        answers,
    };
    match crate::answers::send(&home, identity, answer, answer_timeout).await {
        Ok(crate::answers::Submission::Accepted) => {
            let mut html = Html::new();
            html.raw("<p class=\"answered\">Answered by ").text(&login);
            // Without a readable clock the line names the login alone: the daemon has recorded the answer anyway.
            if let Some(now) = page_clock() {
                html.raw(" at ").text(&crate::when::shown(zone, now, Some(now)));
            }
            html.raw(".</p>");
            ResponseHtml(html.finish().into_string()).into_response()
        }
        Ok(crate::answers::Submission::Refused(message)) => ResponseHtml(
            crate::answer_form::render(task.as_str(), number, &file, Some(&fields), Some(&message)).into_string(),
        )
        .into_response(),
        Err(error) => {
            tracing::warn!(%error, "dashboard answer could not reach the daemon");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                format!("the daemon is not running; answer with agent answer {task}"),
            )
                .into_response()
        }
    }
}

fn not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        ResponseHtml(layout(Some("This page comes in a later item"))),
    )
        .into_response()
}

fn static_file(Path(file): Path<String>) -> Response {
    let (content_type, bytes): (&str, &[u8]) = match file.as_str() {
        "htmx.min.js" => ("text/javascript", include_bytes!("../static/htmx.min.js")),
        "sse.js" => ("text/javascript", include_bytes!("../static/sse.js")),
        "app.css" => ("text/css", include_bytes!("../static/app.css")),
        "favicon.png" => ("image/png", include_bytes!("../static/favicon.png")),
        "app.js" => ("text/javascript", include_bytes!("../static/app.js")),
        _ => return not_found(),
    };
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "max-age=86400"),
        ],
        bytes,
    )
        .into_response()
}

fn asset_url(html: &mut Html, file: &str) {
    html.raw("/static/").attr(file).raw("?v=").attr(crate::VERSION);
}

fn layout(message: Option<&str>) -> String {
    let mut body = Html::new();
    if let Some(message) = message {
        body.raw("<p>").text(message).raw("</p>");
    }
    layout_with(&body.finish(), &crate::menu_counts::MenuCounts::ZERO)
}

/// The dashboard page around `body`, which is trusted markup built by the pages.
/// The menu shows the allowed login from the current request scope, when present.
fn layout_with(body: &Markup, counts: impl Into<crate::menu_counts::MenuBadges>) -> String {
    let badges = counts.into();
    let mut html = Html::new();
    html.raw("<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1,viewport-fit=cover\"><title>")
        .text("Agent dashboard").raw("</title><link rel=\"icon\" type=\"image/png\" href=\"/static/favicon.png\"><link rel=\"stylesheet\" href=\"");
    asset_url(&mut html, "app.css");
    html.raw("\">");
    for file in ["htmx.min.js", "sse.js", "app.js"] {
        html.raw("<script defer src=\"");
        asset_url(&mut html, file);
        html.raw("\"></script>");
    }
    html.raw("</head><body hx-ext=\"sse\" sse-connect=\"/events\">")
        .raw(ICONS)
        .raw("<header id=\"top-bar\"><button id=\"menu-toggle\" type=\"button\" aria-controls=\"menu\" aria-expanded=\"false\" aria-label=\"Open navigation\">")
        .text("☰").raw("</button><span>").text("Agent dashboard")
        .raw("</span><span id=\"live\" data-live=\"off\" title=\"Live updates\"></span></header><button id=\"menu-backdrop\" type=\"button\" tabindex=\"-1\" aria-label=\"Close navigation\"></button><nav id=\"menu\" aria-label=\"Main navigation\"><div class=\"menu-heading\"><span class=\"menu-label\">")
        .text("Agent dashboard")
        .raw("</span><button id=\"menu-fold\" type=\"button\" aria-controls=\"menu\" aria-expanded=\"true\" aria-label=\"Fold navigation\">").text("«")
        .raw("</button></div>");
    for (path, label, icon) in MENU {
        html.raw("<a data-page=\"").attr(path).raw("\" href=\"").attr(path)
            .raw("\" title=\"").attr(label).raw("\"><svg aria-hidden=\"true\" width=\"24\" height=\"24\" fill=\"none\" stroke=\"currentColor\"><use href=\"#").attr(icon)
            .raw("\"></use></svg><span class=\"menu-label\">").text(label).raw("</span>");
        if path == "/questions" {
            html.trusted(&crate::questions::badge_markup(&[]));
        } else if let Some(page) = crate::menu_counts::CountPage::from_menu_path(path) {
            html.trusted(&badges.badge(page));
        }
        html.raw("</a>");
    }
    match SIGNED_IN.try_with(Clone::clone) {
        Ok(Some(login)) => {
            html.raw("<span class=\"menu-label signed-in\">signed in as ")
                .text(&login)
                .raw("</span>");
        }
        Ok(None) => {}
        Err(no_request_scope) => {
            // Standalone layouts outside request middleware have no identity to show.
            tracing::trace!(%no_request_scope, "rendering layout outside a request");
        }
    }
    html.raw("</nav><main id=\"dashboard\">").trusted(body);
    html.raw("</main></body></html>");
    html.finish().into_string()
}

/// The fragments of the sections of `/`, which htmx asks again on its live events; pauses and shifts show their times
/// in `zone`.
fn start_page_fragments(zone: Zone) -> Router<Home> {
    Router::new()
        .route("/fragment/current-teams", get(current_teams_fragment))
        .route("/fragment/teams-now", get(teams_now_fragment))
        .route("/fragment/gauges", get(gauges_fragment))
        .route("/fragment/running-now", get(running_now_fragment))
        .route("/fragment/current-actions", get(current_actions_fragment))
        .route(
            "/fragment/current-pauses",
            get(move |State(home): State<Home>| current_pauses_fragment(home, zone)),
        )
        .route(
            "/fragment/current-shifts",
            get(move |State(home): State<Home>| current_shifts_fragment(home, zone)),
        )
}

/// A separate route builder keeps the router-owned cache with its handler.
fn stats_routes(zone: Zone) -> Router<Home> {
    let cache = Arc::new(tokio::sync::Mutex::new(crate::stats::SizeCache::default()));
    Router::new().route(
        "/stats",
        get(move |State(home): State<Home>, RawQuery(query): RawQuery| {
            stats_route(home, Arc::clone(&cache), zone, query)
        }),
    )
}

/// Daily prompt statistics use a cache owned by this router, never global mutable state.
async fn stats_route(
    home: Home,
    cache: Arc<tokio::sync::Mutex<crate::stats::SizeCache>>,
    zone: Zone,
    query: Option<String>,
) -> Response {
    let counts = menu_counts_for(&home).await;
    match crate::stats::page(home, cache, zone, query.as_deref().unwrap_or("")).await {
        Ok(body) => page_response(StatusCode::OK, counts, |h| {
            h.trusted(&body);
        }),
        Err(error) if error.is_filter() => page_response(StatusCode::BAD_REQUEST, counts, |h| {
            h.raw("<h1>Invalid stats filters</h1><p>")
                .text(&error.to_string())
                .raw("</p>");
        }),
        Err(error) => unavailable(&error),
    }
}

#[cfg(test)]
mod tag_tests;
#[cfg(test)]
mod tests;

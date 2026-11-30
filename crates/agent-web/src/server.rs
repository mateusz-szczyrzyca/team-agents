//! Read-only HTTP routes for the dashboard.

use std::net::SocketAddr;
use std::str::FromStr;

use agent_core::ids::TeamId;
use agent_core::local_time::Zone;
use agent_runtime::settings::{Settings, SettingsError};
use agent_runtime::store::Home;
use axum::Router;
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{Html as ResponseHtml, IntoResponse, Response};
use axum::routing::get;
use time::{OffsetDateTime, UtcOffset};

use crate::html::Html;
use crate::state_view::{StateReadError, read_state};
use crate::teams;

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
/// [`ServeError::Bind`] when the address is unavailable, or [`ServeError::Serve`] for a listener failure.
///
/// # Cancellation
/// Cancellation closes the listener; no harness state is changed.
pub async fn serve(home: &Home) -> Result<(), ServeError> {
    let settings = Settings::load(home)
        .await
        .map_err(|source| ServeError::Settings(Box::new(source)))?;
    let address = settings.config.web().listen.as_socket_addr();
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .map_err(|source| ServeError::Bind { address, source })?;
    axum::serve(listener, router_with_home(home.clone()))
        .await
        .map_err(|source| ServeError::Serve { address, source })
}

/// Navigation order shared by the dashboard and placeholder pages.
const MENU: [(&str, &str, &str); 11] = [
    ("/", "Dashboard", "home"),
    ("/teams", "Teams", "teams"),
    ("/tasks", "Tasks", "tasks"),
    ("/rounds", "Rounds", "rounds"),
    ("/models", "Models", "models"),
    ("/questions", "Questions", "questions"),
    ("/worktrees", "Worktrees", "worktrees"),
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
<symbol id="instances" viewBox="0 0 24 24"><path d="M3 3h18v7H3zM3 14h18v7H3zM6 6h2M6 17h2"></path></symbol>
<symbol id="logs" viewBox="0 0 24 24"><path d="M4 2h16v20H4zM7 7h10M7 12h10M7 17h6"></path></symbol>
<symbol id="bus" viewBox="0 0 24 24"><path d="M3 5h18v14H3zM3 5l9 8 9-8"></path></symbol>
<symbol id="info" viewBox="0 0 24 24"><circle cx="12" cy="12" r="10"></circle><path d="M12 6v2M12 11v7"></path></symbol>
</svg>"#;

/// Builds the dashboard routes that read the state of `home`; nothing is written to it.
pub fn router_with_home(home: Home) -> Router {
    Router::new()
        .route("/", get(current_teams_page))
        .route("/fragment/current-teams", get(current_teams_fragment))
        .route("/static/{file}", get(async |path| static_file(path)))
        .route("/teams", get(teams_route))
        .route("/team/{id}", get(team_route))
        .fallback(async || not_found())
        .with_state(home)
}

/// The dashboard and its fragment use the same snapshot projection.
async fn current_teams_page(State(home): State<Home>) -> Response {
    match read_state(&home).await {
        Ok(state) => {
            let block = crate::current_teams::block(&home, &state).await;
            page_response(StatusCode::OK, |html| {
                html.trusted(&block);
            })
        }
        Err(error) => state_unavailable(&error),
    }
}

/// Only the block is returned to htmx, retaining its refresh attributes after replacement.
async fn current_teams_fragment(State(home): State<Home>) -> Response {
    match read_state(&home).await {
        Ok(state) => ResponseHtml(crate::current_teams::block(&home, &state).await).into_response(),
        Err(error) => state_unavailable(&error),
    }
}

/// The list of the teams of the state of `home`.
async fn teams_route(State(home): State<Home>) -> Response {
    match read_state(&home).await {
        Ok(state) => page_response(StatusCode::OK, |html| {
            html.trusted(&teams::teams_body(&state, machine_zone()));
        }),
        Err(error) => state_unavailable(&error),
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
            let facts = teams::pr_facts(&home, team).await;
            match teams::team_body_with(&state, &id, machine_zone(), teams::page_clock(), &facts) {
                Some(body) => page_response(StatusCode::OK, |html| {
                    html.trusted(&body);
                }),
                None => not_found(),
            }
        }
        Err(error) => state_unavailable(&error),
    }
}

/// The page that says the state cannot be read; the error's text names no path and no value of the state.
fn state_unavailable(error: &StateReadError) -> Response {
    page_response(StatusCode::INTERNAL_SERVER_ERROR, |html| {
        html.raw("<p>").text(&error.to_string()).raw("</p>");
    })
}

/// A page of the dashboard in the layout, answered with `status`.
fn page_response(status: StatusCode, body: impl FnOnce(&mut Html)) -> Response {
    let mut html = Html::new();
    body(&mut html);
    (status, ResponseHtml(layout_with(&html.finish()))).into_response()
}

/// The zone the pages write the times in: the machine's offset at each moment, UTC when the machine cannot tell it.
fn machine_zone() -> Zone {
    Zone::Lookup(system_offset_at)
}

/// The machine's offset from UTC at `at`; a failure is the specified fallback of [`Zone::Lookup`], which shows UTC
/// marked as such.
fn system_offset_at(at: OffsetDateTime) -> Option<UtcOffset> {
    UtcOffset::local_offset_at(at).ok()
}

/// Builds the dashboard routes without opening or writing harness files.
pub fn router() -> Router {
    Router::new()
        .route("/", get(async || ResponseHtml(layout(None))))
        .route("/static/{file}", get(async |path| static_file(path)))
        .fallback(async || not_found())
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
    layout_with(&body.finish())
}

/// The whole page around `body`, which is markup the builder produced.
fn layout_with(body: &str) -> String {
    let mut html = Html::new();
    html.raw("<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1,viewport-fit=cover\"><title>")
        .text("Agent dashboard").raw("</title><link rel=\"stylesheet\" href=\"");
    asset_url(&mut html, "app.css");
    html.raw("\">");
    for file in ["htmx.min.js", "sse.js", "app.js"] {
        html.raw("<script defer src=\"");
        asset_url(&mut html, file);
        html.raw("\"></script>");
    }
    html.raw("</head><body>")
        .raw(ICONS)
        .raw("<header id=\"top-bar\"><button id=\"menu-toggle\" type=\"button\" aria-controls=\"menu\" aria-expanded=\"false\" aria-label=\"Open navigation\">")
        .text("☰").raw("</button><span>").text("Agent dashboard")
        .raw("</span></header><button id=\"menu-backdrop\" type=\"button\" tabindex=\"-1\" aria-label=\"Close navigation\"></button><nav id=\"menu\" aria-label=\"Main navigation\"><div class=\"menu-heading\"><span class=\"menu-label\">")
        .text("Agent dashboard")
        .raw("</span><button id=\"menu-fold\" type=\"button\" aria-controls=\"menu\" aria-expanded=\"true\" aria-label=\"Fold navigation\">").text("«")
        .raw("</button></div>");
    for (path, label, icon) in MENU {
        html.raw("<a data-page=\"").attr(path).raw("\" href=\"").attr(path)
            .raw("\" title=\"").attr(label).raw("\"><svg aria-hidden=\"true\" width=\"24\" height=\"24\" fill=\"none\" stroke=\"currentColor\"><use href=\"#").attr(icon)
            .raw("\"></use></svg><span class=\"menu-label\">").text(label).raw("</span>");
        if path == "/questions" {
            html.raw("<span id=\"questions-badge\"></span>");
        }
        html.raw("</a>");
    }
    html.raw("</nav><main id=\"dashboard\">").trusted(body);
    html.raw("</main></body></html>");
    html.finish()
}

#[cfg(test)]
mod tests;

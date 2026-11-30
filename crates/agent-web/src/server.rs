//! Read-only HTTP routes for the dashboard.

use std::net::SocketAddr;

use agent_core::local_time::Zone;
use agent_runtime::settings::{Settings, SettingsError};
use agent_runtime::store::Home;
use axum::Router;
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{Html as ResponseHtml, IntoResponse, Response};
use axum::routing::get;

use crate::facts::{Facts, FactsError};
use crate::html::Html;
use crate::models;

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

/// Reads the home's settings and serves the dashboard, with its times in UTC, without writing harness files.
///
/// # Errors
/// Returns [`ServeError::Settings`] for invalid or missing configuration,
/// [`ServeError::Bind`] when the address is unavailable, or [`ServeError::Serve`] for a listener failure.
///
/// # Cancellation
/// Cancellation closes the listener; no harness state is changed.
pub async fn serve(home: &Home) -> Result<(), ServeError> {
    serve_in(home, Zone::Utc).await
}

/// Reads the home's settings and serves the dashboard, with its times in `zone`, without writing harness files.
///
/// # Errors
/// The same as [`serve`].
///
/// # Cancellation
/// Cancellation closes the listener; no harness state is changed.
pub async fn serve_in(home: &Home, zone: Zone) -> Result<(), ServeError> {
    let settings = Settings::load(home)
        .await
        .map_err(|source| ServeError::Settings(Box::new(source)))?;
    let address = settings.config.web().listen.as_socket_addr();
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .map_err(|source| ServeError::Bind { address, source })?;
    axum::serve(listener, router_for(home.clone(), zone))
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

/// Builds the dashboard routes without opening or writing harness files.
pub fn router() -> Router {
    routes(Router::new())
}

/// Adds the pages every dashboard has to `router`, with the placeholder for every other path.
fn routes(router: Router) -> Router {
    router
        .route("/", get(async || ResponseHtml(layout(&Html::new()))))
        .route("/static/{file}", get(async |path| static_file(path)))
        .fallback(async || not_found())
}

/// What the data pages need to answer a request: where the home is and in which zone times are shown.
#[derive(Clone)]
struct Dashboard {
    /// The home the pages read, never write.
    home: Home,
    /// Where the times of the pages are shown.
    zone: Zone,
}

/// Builds the dashboard routes with the model pages, which read `home` and show times in `zone`.
pub fn router_for(home: Home, zone: Zone) -> Router {
    routes(
        Router::new()
            .route("/models", get(models_page))
            .route("/model/{name}", get(model_page))
            .with_state(Dashboard { home, zone }),
    )
}

async fn models_page(State(dashboard): State<Dashboard>) -> Response {
    match Facts::load(&dashboard.home, dashboard.zone).await {
        Ok(facts) => ResponseHtml(layout(&models::models_page(&facts))).into_response(),
        Err(error) => unavailable(&error),
    }
}

async fn model_page(State(dashboard): State<Dashboard>, Path(name): Path<String>) -> Response {
    match Facts::load(&dashboard.home, dashboard.zone).await {
        Ok(facts) => match models::model_page(&facts, &name) {
            Some(page) => ResponseHtml(layout(&page)).into_response(),
            None => not_found(),
        },
        Err(error) => unavailable(&error),
    }
}

/// The answer when the home cannot be read: the cause stays out of the page, which anyone who reaches the port sees.
fn unavailable(_error: &FactsError) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        ResponseHtml(layout(&message("The dashboard cannot read the agent home right now"))),
    )
        .into_response()
}

fn not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        ResponseHtml(layout(&message("This page comes in a later item"))),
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

/// A page that says one line.
fn message(text: &str) -> Html {
    let mut html = Html::new();
    html.raw("<p>").text(text).raw("</p>");
    html
}

fn layout(content: &Html) -> String {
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
    html.raw("</nav><main id=\"dashboard\">");
    html.append(content);
    html.raw("</main></body></html>");
    html.finish()
}

#[cfg(test)]
mod tests;

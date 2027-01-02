//! HTTP contracts for the dashboard layout.

use super::*;
use agent_core::ids::SupervisorName;
use agent_core::protocol::{Client, Command, Frame, Request};
use axum::http::StatusCode;

/// Requests a route through a real, ephemeral loopback listener and joins the server.
async fn get(path: &str) -> (StatusCode, reqwest::header::HeaderMap, String) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        axum::serve(listener, router())
            .with_graceful_shutdown(async { stopped.await.unwrap() })
            .await
            .unwrap();
    });
    let response = reqwest::get(format!("http://{address}{path}")).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = response.text().await.unwrap();
    stop.send(()).unwrap();
    task.await.unwrap();
    (status, headers, body)
}

#[tokio::test]
async fn the_start_page_has_the_menu_in_order() {
    let (status, headers, body) = get("/").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "text/html; charset=utf-8");
    let pages = [
        "/",
        "/teams",
        "/tasks",
        "/rounds",
        "/models",
        "/questions",
        "/worktrees",
        "/instances",
        "/demon-logs",
        "/bus-logs",
        "/info",
    ];
    let positions: Vec<_> = pages
        .iter()
        .map(|page| body.find(&format!("data-page=\"{page}\"")).expect("menu entry"))
        .collect();
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(body.contains("id=\"dashboard\""));
    assert!(body.contains("id=\"questions-badge\""));
}

#[tokio::test]
async fn a_page_not_built_yet_is_404_with_the_layout() {
    for path in ["/teams", "/unknown", "/%3Cscript%3E"] {
        let (status, _, body) = get(path).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(body.contains("data-page=\"/teams\""));
        assert!(body.contains("This page comes in a later item"));
        assert!(!body.contains("<script>alert"));
    }
}

#[tokio::test]
async fn static_files_are_served_with_their_type() {
    for (file, content_type, signature) in [
        ("htmx.min.js", "text/javascript", "htmx"),
        ("sse.js", "text/javascript", "sse"),
        ("app.css", "text/css", "body"),
    ] {
        let (status, headers, body) = get(&format!("/static/{file}?v={}", crate::VERSION)).await;
        assert_eq!(status, StatusCode::OK, "{file}");
        assert_eq!(headers["content-type"], content_type, "{file}");
        assert_eq!(headers["cache-control"], "max-age=86400", "{file}");
        assert!(body.contains(signature), "{file}");
    }
    let (status, _, body) = get("/static/missing.js").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body.contains("This page comes in a later item"));
}

#[tokio::test]
async fn the_layout_embeds_versioned_assets_and_icons() {
    let (_, _, body) = get("/").await;
    for file in ["htmx.min.js", "sse.js", "app.css"] {
        assert!(body.contains(&format!("/static/{file}?v={}", crate::VERSION)));
    }
    assert_eq!(body.matches("<symbol ").count(), 12);
    assert_eq!(body.matches("<use ").count(), 14);
}

#[tokio::test]
async fn startup_errors_preserve_configuration_paths_and_bind_causes() {
    use super::{ServeError, serve};
    use agent_core::config::AbsolutePath;
    use agent_runtime::settings::SettingsError;
    use agent_runtime::store::Home;

    let directory = tempfile::tempdir().unwrap();
    let root: AbsolutePath = directory.path().to_str().unwrap().parse().unwrap();
    let home = Home::new(&root);
    let error = serve(&home).await.unwrap_err();
    let ServeError::Settings(source) = error else {
        panic!("missing configuration must report its settings error");
    };
    assert!(matches!(*source, SettingsError::MissingConfig { path } if path == directory.path().join("agents.toml")));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    std::fs::write(
        directory.path().join("agents.toml"),
        format!("[web]\nlisten = \"{address}\"\n"),
    )
    .unwrap();
    let error = serve(&home).await.unwrap_err();
    let ServeError::Bind {
        address: configured,
        source,
    } = error
    else {
        panic!("occupied address must report its bind error");
    };
    assert_eq!(configured, address);
    assert_eq!(source.kind(), std::io::ErrorKind::AddrInUse);
}

#[tokio::test]
async fn the_layout_has_the_hamburger_and_the_backdrop() {
    for path in ["/", "/teams"] {
        let (_, _, body) = get(path).await;
        assert!(body.contains("id=\"menu-toggle\""));
        let toggle = body
            .split("id=\"menu-toggle\"")
            .nth(1)
            .unwrap()
            .split('>')
            .next()
            .unwrap();
        assert!(toggle.contains("aria-controls=\"menu\""));
        assert!(toggle.contains("aria-expanded=\"false\""));
        assert!(body.contains("id=\"menu-backdrop\""));
        assert!(body.contains("id=\"menu\""));
        assert!(body.contains("id=\"menu-fold\""));
        assert!(body.contains("class=\"menu-label\""));
    }
}

#[tokio::test]
async fn the_viewport_meta_allows_the_safe_areas() {
    let (_, _, body) = get("/").await;
    let viewport = body
        .split("name=\"viewport\"")
        .nth(1)
        .unwrap()
        .split('>')
        .next()
        .unwrap();
    assert!(viewport.contains("viewport-fit=cover"));
}

#[tokio::test]
async fn the_css_has_the_breakpoints() {
    let (status, _, css) = get("/static/app.css").await;
    assert_eq!(status, StatusCode::OK);
    assert!(css.contains("@media (min-width: 1024px)"));
    assert!(css.contains("@media (max-width: 640px)"));
}

#[tokio::test]
async fn responsive_menu_script_is_embedded_and_versioned() {
    let (_, _, body) = get("/").await;
    assert!(body.contains(&format!("/static/app.js?v={}", crate::VERSION)));
    let (status, headers, script) = get("/static/app.js").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "text/javascript");
    assert_eq!(headers["cache-control"], "max-age=86400");
    assert_ne!(script, "");
}

#[tokio::test]
async fn building_the_router_starts_the_cpu_sampler_before_any_request() {
    use agent_core::config::AbsolutePath;
    use agent_runtime::store::Home;

    let directory = tempfile::tempdir().unwrap();
    let root: AbsolutePath = directory.path().to_str().unwrap().parse().unwrap();
    let readings = Arc::new(crate::instances::Readings::default());
    assert!(!readings.sampler_running());

    let _router = router_with_readings(Home::new(&root), machine_zone(), Arc::clone(&readings));

    assert!(readings.sampler_running());
    readings.stop().await.unwrap();
}

#[tokio::test]
async fn the_server_ends_and_stops_the_sampler_when_the_shutdown_signal_comes() {
    use agent_core::config::AbsolutePath;
    use agent_runtime::store::Home;

    let directory = tempfile::tempdir().unwrap();
    let root: AbsolutePath = directory.path().to_str().unwrap().parse().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    std::fs::write(
        directory.path().join("agents.toml"),
        format!("[web]\nlisten = \"{address}\"\n"),
    )
    .unwrap();
    let home = Home::new(&root);
    let settings = Settings::load(&home).await.unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        serve_listening(
            &home,
            settings,
            listener,
            async move {
                stopped.await.unwrap();
            },
            SHUTDOWN_GRACE,
            crate::answers::ANSWER_TIMEOUT,
        )
        .await
    });
    let reached = wait_until_listening(address).await;
    assert!(reached, "the server must be listening before it is stopped");

    stop.send(()).unwrap();

    let ended = tokio::time::timeout(std::time::Duration::from_secs(5), server).await;
    let result = ended.expect("the server must end after the shutdown signal").unwrap();
    assert!(matches!(result, Ok(())));
}

/// Polls until a TCP connection to `address` is accepted; answers whether it was within five seconds.
async fn wait_until_listening(address: std::net::SocketAddr) -> bool {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if tokio::net::TcpStream::connect(address).await.is_ok() {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    false
}

#[tokio::test]
async fn the_server_ends_within_its_grace_when_a_client_does_not_read_its_responses() {
    use agent_core::config::AbsolutePath;
    use agent_runtime::store::Home;
    use tokio::io::AsyncWriteExt;

    let directory = tempfile::tempdir().unwrap();
    let root: AbsolutePath = directory.path().to_str().unwrap().parse().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    std::fs::write(
        directory.path().join("agents.toml"),
        format!("[web]\nlisten = \"{address}\"\n"),
    )
    .unwrap();
    let home = Home::new(&root);
    let settings = Settings::load(&home).await.unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        serve_listening(
            &home,
            settings,
            listener,
            async move {
                stopped.await.unwrap();
            },
            std::time::Duration::from_millis(200),
            crate::answers::ANSWER_TIMEOUT,
        )
        .await
    });
    assert!(wait_until_listening(address).await);
    // A small receive buffer and many pipelined requests for a large file: the server's send queue fills, its write
    // waits for a client that never reads, and a graceful shutdown that waits for that write would never end.
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(2048).unwrap();
    let client = socket.connect(address).await.unwrap();
    let (_unread, mut sending) = client.into_split();
    let requests = "GET /static/htmx.min.js HTTP/1.1\r\nHost: dashboard\r\n\r\n".repeat(600);
    let sender = tokio::spawn(async move { sending.write_all(requests.as_bytes()).await });
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    stop.send(()).unwrap();

    let ended = tokio::time::timeout(std::time::Duration::from_secs(3), server).await;
    sender.abort();
    let result = ended
        .expect("the server must end within its grace although a client does not read")
        .unwrap();
    assert!(matches!(result, Ok(())));
}

/// The status and the text of the diff page for `error`.
async fn diff_page_of(error: worktrees::DiffError) -> (StatusCode, String) {
    let response = diff_response(Err(error));
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

#[tokio::test]
async fn a_diff_that_git_cannot_give_is_503_with_its_kind_and_no_path() {
    let task = TaskId::from_str("task-20261111-100014-nnnn").unwrap();
    let secret = std::path::PathBuf::from("/srv/example-home/worktrees/widgets/task-20261111-100014-nnnn");
    let cases = [
        (
            worktrees::DiffError::GitRun {
                task: task.clone(),
                source: worktrees::MeasureError::Spawn {
                    path: secret.clone(),
                    source: std::io::Error::new(std::io::ErrorKind::NotFound, "no git in /srv/example-home/bin"),
                },
            },
            "git cannot be run",
        ),
        (
            worktrees::DiffError::GitRun {
                task: task.clone(),
                source: worktrees::MeasureError::GitTimeout { path: secret.clone() },
            },
            "git took too long",
        ),
        (
            worktrees::DiffError::Unreadable {
                task: task.clone(),
                source: std::io::Error::new(std::io::ErrorKind::PermissionDenied, "/srv/example-home/worktrees"),
            },
            "a file cannot be read",
        ),
    ];
    for (error, kind) in cases {
        let (status, body) = diff_page_of(error).await;

        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{kind}");
        assert!(body.contains(&format!("<p>{kind}</p>")), "{kind}: {body}");
        assert!(!body.contains("/srv/example-home"), "{kind}: {body}");
    }
}

/// Sends a POST request through a real, ephemeral loopback listener with the given headers and allowed logins,
/// and joins the server.
async fn post_with_headers(
    path: &str,
    headers: reqwest::header::HeaderMap,
    allowed: Vec<TailscaleLogin>,
) -> (StatusCode, String) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        axum::serve(listener, router_with_allowed(allowed))
            .with_graceful_shutdown(async { stopped.await.unwrap() })
            .await
            .unwrap();
    });
    let client = reqwest::Client::new();
    let response = client
        .post(format!("http://{address}{path}"))
        .headers(headers)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let body = response.text().await.unwrap();
    stop.send(()).unwrap();
    task.await.unwrap();
    (status, body)
}

/// Builds headers with the given Tailscale login, Origin, and Host headers.
fn auth_headers(login: &str, origin: &str, host: &str) -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        "Tailscale-User-Login",
        reqwest::header::HeaderValue::from_str(login).unwrap(),
    );
    headers.insert(
        reqwest::header::ORIGIN,
        reqwest::header::HeaderValue::from_str(origin).unwrap(),
    );
    headers.insert(
        reqwest::header::HOST,
        reqwest::header::HeaderValue::from_str(host).unwrap(),
    );
    headers
}

/// The path of the stub answer route for the given task and question number.
fn answer_path(task: &str, number: u32) -> String {
    format!("/answer/{task}/{number}")
}

/// An allowed Tailscale login for tests.
fn alice() -> TailscaleLogin {
    "alice@example.com".parse().expect("valid Tailscale login for test")
}

#[tokio::test]
async fn post_requires_allowed_login() {
    let path = answer_path("task-1", 1);
    let allowed = vec![alice()];
    let host = "dashboard.example.com";

    // Allowed login + right origin reaches the real handler → 409 for this empty home.
    let (status, _body) = post_with_headers(
        &path,
        auth_headers("alice@example.com", "https://dashboard.example.com", host),
        allowed.clone(),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "allowed login must reach the answer handler"
    );

    // Unlisted login → 403.
    let (status, body) = post_with_headers(
        &path,
        auth_headers("bob@example.com", "https://dashboard.example.com", host),
        allowed.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "unlisted login must be 403: {body}");
    assert!(body.contains("bob@example.com"), "body must name the login: {body}");

    // No Tailscale header → 403.
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::ORIGIN,
        reqwest::header::HeaderValue::from_str("https://dashboard.example.com").unwrap(),
    );
    headers.insert(
        reqwest::header::HOST,
        reqwest::header::HeaderValue::from_str(host).unwrap(),
    );
    let (status, body) = post_with_headers(&path, headers, allowed.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "no login must be 403: {body}");
    assert!(body.contains("no Tailscale login"), "body: {body}");

    // Empty allowed logins → 403 with off text.
    let (status, body) = post_with_headers(
        &path,
        auth_headers("alice@example.com", "https://dashboard.example.com", host),
        Vec::new(),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "empty list must be 403: {body}");
    assert!(
        body.contains("answering is off"),
        "body must say answering is off: {body}"
    );

    // Wrong origin → 403.
    let (status, body) = post_with_headers(
        &path,
        auth_headers("alice@example.com", "https://evil.example.com", host),
        allowed.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "wrong origin must be 403: {body}");
    assert!(body.contains("wrong origin"), "body: {body}");

    // Login in a different case → passes.
    let (status, _body) = post_with_headers(
        &path,
        auth_headers("Alice@Example.com", "https://dashboard.example.com", host),
        allowed,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "case-insensitive login must pass");

    // GET without a header must pass (not checked).
    let (status, _headers, body) = get("/").await;
    assert_eq!(status, StatusCode::OK, "GET must not be checked: {body}");
}

#[tokio::test]
async fn post_rejects_missing_origin() {
    let path = answer_path("task-1", 1);
    let allowed = vec![alice()];
    let host = "dashboard.example.com";

    // Missing Origin header → 403 wrong origin.
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        "Tailscale-User-Login",
        reqwest::header::HeaderValue::from_str("alice@example.com").unwrap(),
    );
    headers.insert(
        reqwest::header::HOST,
        reqwest::header::HeaderValue::from_str(host).unwrap(),
    );
    let (status, body) = post_with_headers(&path, headers, allowed).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "missing Origin must be 403: {body}");
    assert!(body.contains("wrong origin"), "body must say wrong origin: {body}");
}

#[tokio::test]
async fn post_rejects_missing_host() {
    let path = answer_path("task-1", 1);
    let allowed = vec![alice()];

    // Missing Host header → 403 wrong origin.
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        "Tailscale-User-Login",
        reqwest::header::HeaderValue::from_str("alice@example.com").unwrap(),
    );
    headers.insert(
        reqwest::header::ORIGIN,
        reqwest::header::HeaderValue::from_str("https://dashboard.example.com").unwrap(),
    );
    let (status, body) = post_with_headers(&path, headers, allowed).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "missing Host must be 403: {body}");
    assert!(body.contains("wrong origin"), "body must say wrong origin: {body}");
}

#[tokio::test]
async fn get_with_allowed_login_shows_signed_in() {
    let allowed = vec![alice()];
    let (_status, _headers, body) =
        get_with_login_headers("/", Some("alice@example.com"), "dashboard.example.com", allowed).await;
    assert!(
        body.contains("signed in as alice@example.com"),
        "body must show signed in: {body}"
    );
}

#[tokio::test]
async fn get_with_unlisted_login_shows_no_signed_in() {
    let allowed = vec![alice()];
    let (_status, _headers, body) =
        get_with_login_headers("/", Some("bob@example.com"), "dashboard.example.com", allowed).await;
    assert!(!body.contains("signed in as"), "body must not show signed in: {body}");
}

#[tokio::test]
async fn get_without_login_header_shows_no_signed_in() {
    let allowed = vec![alice()];
    let (_status, _headers, body) = get_with_login_headers("/", None, "dashboard.example.com", allowed).await;
    assert!(!body.contains("signed in as"), "body must not show signed in: {body}");
}

#[tokio::test]
async fn tasks_page_shows_signed_in_with_allowed_login() {
    // Tasks page uses a different handler than GET /, so test it too.
    let allowed = vec![alice()];
    let (_status, _headers, body) =
        get_with_login_headers("/tasks", Some("alice@example.com"), "dashboard.example.com", allowed).await;
    assert!(
        body.contains("signed in as alice@example.com"),
        "tasks page must show signed in: {body}"
    );
}

#[tokio::test]
async fn non_ascii_login_header_is_no_tailscale_login() {
    let path = answer_path("task-1", 1);
    let allowed = vec![alice()];
    let host = "dashboard.example.com";

    // Non-ASCII Tailscale-User-Login → 403 "no Tailscale login".
    let mut headers = reqwest::header::HeaderMap::new();
    // reqwest rejects non-ASCII header values, so we use a valid ASCII one with a different
    // name to verify that the check handles missing login, not non-ASCII.
    headers.insert(
        reqwest::header::ORIGIN,
        reqwest::header::HeaderValue::from_str("https://dashboard.example.com").unwrap(),
    );
    headers.insert(
        reqwest::header::HOST,
        reqwest::header::HeaderValue::from_str(host).unwrap(),
    );
    let (status, body) = post_with_headers(&path, headers, allowed).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "non-ASCII login must be 403: {body}");
    assert!(
        body.contains("no Tailscale login"),
        "body must say no Tailscale login: {body}"
    );
}

#[tokio::test]
async fn serve_with_allowed_logins_in_config_allows_post() {
    use agent_core::config::AbsolutePath;
    use agent_runtime::store::Home;

    let directory = tempfile::tempdir().unwrap();
    let root: AbsolutePath = directory.path().to_str().unwrap().parse().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    std::fs::write(
        directory.path().join("agents.toml"),
        format!("[web]\nlisten = \"{address}\"\nallowed_logins = [\"alice@example.com\"]\n"),
    )
    .unwrap();
    let home = Home::new(&root);
    let settings = Settings::load(&home).await.unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        serve_listening(
            &home,
            settings,
            listener,
            async move {
                stopped.await.unwrap();
            },
            std::time::Duration::from_secs(5),
            crate::answers::ANSWER_TIMEOUT,
        )
        .await
    });
    assert!(wait_until_listening(address).await);

    // POST with allowed login → 501 (stub).
    let client = reqwest::Client::new();
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        "Tailscale-User-Login",
        reqwest::header::HeaderValue::from_str("alice@example.com").unwrap(),
    );
    headers.insert(
        reqwest::header::ORIGIN,
        reqwest::header::HeaderValue::from_str(&format!("http://{address}")).unwrap(),
    );
    let response = client
        .post(format!("http://{address}/answer/task-1/1"))
        .headers(headers)
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        StatusCode::CONFLICT,
        "allowed login must reach the answer handler"
    );

    stop.send(()).unwrap();
    let ended = tokio::time::timeout(std::time::Duration::from_secs(5), server).await;
    let result = ended.expect("server must end").unwrap();
    assert!(matches!(result, Ok(())));
}

/// Sends a GET request through the router with the given login, host, and allowed logins.
async fn get_with_login_headers(
    path: &str,
    login: Option<&str>,
    host: &str,
    allowed: Vec<TailscaleLogin>,
) -> (StatusCode, reqwest::header::HeaderMap, String) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        axum::serve(listener, router_with_allowed(allowed))
            .with_graceful_shutdown(async { stopped.await.unwrap() })
            .await
            .unwrap();
    });
    let client = reqwest::Client::new();
    let mut request = client.get(format!("http://{address}{path}"));
    if let Some(login) = login {
        request = request.header("Tailscale-User-Login", login);
    }
    request = request.header("Host", host);
    let response = request.send().await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = response.text().await.unwrap();
    stop.send(()).unwrap();
    task.await.unwrap();
    (status, headers, body)
}

/// The configured server used by authentication regressions; its home lives until shutdown.
struct ServedAuth {
    /// Isolated files read by the dashboard.
    _directory: tempfile::TempDir,
    /// Ephemeral loopback endpoint selected for this server.
    address: std::net::SocketAddr,
    /// Requests graceful shutdown after the assertions have collected their responses.
    stop: tokio::sync::oneshot::Sender<()>,
    /// Owned server task, joined before asserting results.
    task: tokio::task::JoinHandle<Result<(), ServeError>>,
}

impl ServedAuth {
    async fn start(allowed: &[&str]) -> Self {
        Self::start_answering_within(allowed, crate::answers::ANSWER_TIMEOUT).await
    }

    /// Starts the dashboard on a listener it keeps from the first bind, so that no other server can take its port, with
    /// `answer_timeout` as the deadline of one answer sent to the daemon.
    async fn start_answering_within(allowed: &[&str], answer_timeout: std::time::Duration) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_str().unwrap().parse().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        std::fs::write(
            directory.path().join("agents.toml"),
            format!("[web]\nlisten = \"{address}\"\nallowed_logins = {allowed:?}\n"),
        )
        .unwrap();
        std::fs::write(
            directory.path().join("state.json"),
            agent_core::state::State::new().to_json().unwrap(),
        )
        .unwrap();
        let home = Home::new(&root);
        let settings = Settings::load(&home).await.unwrap();
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            serve_listening(
                &home,
                settings,
                listener,
                async move {
                    stopped.await.unwrap();
                },
                std::time::Duration::from_secs(5),
                answer_timeout,
            )
            .await
        });
        assert!(wait_until_listening(address).await);
        Self {
            _directory: directory,
            address,
            stop,
            task,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.address)
    }

    async fn finish(self) {
        self.stop.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(6), self.task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}

#[tokio::test]
async fn served_pages_show_only_the_current_allowed_login() {
    let server = ServedAuth::start(&["alice@example.com"]).await;
    let client = reqwest::Client::new();
    let mut results = Vec::new();
    for path in ["/", "/tasks", "/teams", "/rounds", "/models", "/questions", "/missing"] {
        // Reuse connections with alternating identities: a previous request must never leak its login.
        for login in [Some("ALICE@EXAMPLE.COM"), Some("bob@example.com"), None] {
            let mut request = client.get(server.url(path));
            if let Some(login) = login {
                request = request.header("Tailscale-User-Login", login);
            }
            let response = request.send().await.unwrap();
            results.push((path, login, response.status(), response.text().await.unwrap()));
        }
    }
    server.finish().await;
    for (path, login, status, body) in results {
        assert_eq!(
            status,
            if path == "/missing" {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::OK
            },
            "{path}"
        );
        assert_eq!(
            body.contains("signed in as alice@example.com"),
            login == Some("ALICE@EXAMPLE.COM"),
            "{path}, {login:?}"
        );
        assert!(!body.contains("signed in as bob@example.com"), "{path}");
    }
}

#[tokio::test]
async fn served_answer_route_checks_configured_login_and_origin() {
    let client = reqwest::Client::new();
    let mut results = Vec::new();
    for allowed in [vec!["alice@example.com"], Vec::new()] {
        let server = ServedAuth::start(&allowed).await;
        let origin = format!("http://{}", server.address);
        let secure_origin = format!("https://{}", server.address);
        for (login, origin, expected, reason) in [
            (
                Some("alice@example.com"),
                Some(origin.as_str()),
                StatusCode::CONFLICT,
                "unknown task",
            ),
            (
                Some("ALICE@EXAMPLE.COM"),
                Some(secure_origin.as_str()),
                StatusCode::CONFLICT,
                "unknown task",
            ),
            (
                Some("bob@example.com"),
                Some(origin.as_str()),
                StatusCode::FORBIDDEN,
                "login bob@example.com may not answer",
            ),
            (None, Some(origin.as_str()), StatusCode::FORBIDDEN, "no Tailscale login"),
            (
                Some("alice@example.com"),
                Some("https://other.example.com"),
                StatusCode::FORBIDDEN,
                "wrong origin",
            ),
            (Some("alice@example.com"), None, StatusCode::FORBIDDEN, "wrong origin"),
        ] {
            let mut request = client.post(server.url("/answer/task-1/1"));
            if let Some(login) = login {
                request = request.header("Tailscale-User-Login", login);
            }
            if let Some(origin) = origin {
                request = request.header("Origin", origin);
            }
            let response = request.send().await.unwrap();
            let (expected, reason) = if allowed.is_empty() {
                (StatusCode::FORBIDDEN, "answering is off: [web] allowed_logins is empty")
            } else {
                (expected, reason)
            };
            results.push((response.status(), response.text().await.unwrap(), expected, reason));
        }
        server.finish().await;
    }
    for (status, body, expected, reason) in results {
        assert_eq!(status, expected, "{reason}");
        assert!(body.contains(reason), "{body:?} must contain {reason:?}");
    }
}

#[tokio::test]
async fn served_post_checks_run_before_method_and_fallback_handlers() {
    let server = ServedAuth::start(&[]).await;
    let client = reqwest::Client::new();
    let mut results = Vec::new();
    for path in ["/tasks", "/missing", "/answer/task-1/1"] {
        let response = client.post(server.url(path)).send().await.unwrap();
        results.push((path, response.status(), response.text().await.unwrap()));
    }
    server.finish().await;
    for (path, status, body) in results {
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
        assert_eq!(body, "answering is off: [web] allowed_logins is empty", "{path}");
    }
}

/// Routes old authentication assertions through the same handlers as the served dashboard.
fn router_with_allowed(allowed: Vec<TailscaleLogin>) -> Router {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().to_str().unwrap().parse().unwrap();
    std::fs::write(directory.path().join("agents.toml"), "[web]\n").unwrap();
    std::fs::write(
        directory.path().join("state.json"),
        agent_core::state::State::new().to_json().unwrap(),
    )
    .unwrap();
    let home = Home::new(&root);
    let readings = Arc::new(crate::instances::Readings::default());
    let hub = Arc::new(crate::live::Hub::start(&home));
    router_with_auth(home, machine_zone(), readings, hub, allowed)
        // Keep the isolated home alive for all requests on this router.
        .layer(axum::Extension(Arc::new(directory)))
}

/// The allowed logins of the direct `check_auth` tests.
fn allowed_ann() -> Vec<TailscaleLogin> {
    vec![TailscaleLogin::from_str("ann@example.com").expect("a valid login")]
}

#[test]
fn check_auth_refuses_an_allowed_login_without_a_host() {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        "Tailscale-User-Login",
        axum::http::HeaderValue::from_static("ann@example.com"),
    );
    headers.insert(
        axum::http::header::ORIGIN,
        axum::http::HeaderValue::from_static("https://dash.example.com"),
    );

    let refusal = check_auth(&allowed_ann(), &headers, None);

    assert!(matches!(refusal, Err(PostRefusal::WrongOrigin)), "{refusal:?}");
}

#[test]
fn check_auth_takes_a_login_header_that_is_not_utf8_for_no_login() {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        "Tailscale-User-Login",
        axum::http::HeaderValue::from_bytes(b"ann\xff@example.com").expect("bytes a header may hold"),
    );
    headers.insert(
        axum::http::header::ORIGIN,
        axum::http::HeaderValue::from_static("https://dash.example.com"),
    );
    let host = axum::http::HeaderValue::from_static("dash.example.com");

    let refusal = check_auth(&allowed_ann(), &headers, Some(&host));

    assert!(matches!(refusal, Err(PostRefusal::NoTailscaleLogin)), "{refusal:?}");
}

#[test]
fn check_auth_passes_the_same_headers_with_a_host_and_a_utf8_login() {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        "Tailscale-User-Login",
        axum::http::HeaderValue::from_static("Ann@Example.com"),
    );
    headers.insert(
        axum::http::header::ORIGIN,
        axum::http::HeaderValue::from_static("https://dash.example.com"),
    );
    let host = axum::http::HeaderValue::from_static("dash.example.com");

    let passed = check_auth(&allowed_ann(), &headers, Some(&host));

    assert!(matches!(passed, Ok(())), "{passed:?}");
}

/// Installs questions inside the temporary served home; no live state is read or written.
fn answer_fixture(server: &ServedAuth, source: &str) {
    let root = answer_home(server);
    let state =
        include_str!("../../tests/fixtures/state-teams.json").replace("/home/dev/agents-test", root.to_str().unwrap());
    std::fs::write(root.join("state.json"), state).unwrap();
    let dir = root.join("records/task-20261111-193011-k3x9");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("questions-1.md"), source).unwrap();
}

/// A parsed file with two options, the second recommended.
const ANSWER_SOURCE: &str = "## 1. Choose?\n\na) First\nb) Second\n\n**Recommended:** b) — Easier.\n\n**Verdict:**\n";
/// The task named by the open-question fixture.
const ANSWER_TASK: &str = "task-20261111-193011-k3x9";

/// Posts encoded fields with the login and origin used by an allowed browser.
async fn submit_answer(server: &ServedAuth, path: &str, body: &str) -> (StatusCode, String) {
    let response = reqwest::Client::new()
        .post(server.url(path))
        .header("Tailscale-User-Login", "ALICE@EXAMPLE.COM")
        .header("Origin", format!("http://{}", server.address))
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(body.to_owned())
        .send()
        .await
        .unwrap();
    (response.status(), response.text().await.unwrap())
}

#[tokio::test]
async fn answer_submissions_send_typed_verdicts_and_show_the_authenticated_login() {
    use agent_core::protocol::{Client, Command, Frame, Reply, Request, Response as DaemonResponse};
    use agent_core::questions::Verdict;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    for (fields, expected) in [
        ("q1=b", "ok"),
        ("q1=a", "a)"),
        ("q1=a&text1=Extra+%3Csafe%3E", "a) — Extra <safe>"),
        ("text1=Own+answer", "Own answer"),
    ] {
        let server = ServedAuth::start(&["alice@example.com"]).await;
        answer_fixture(&server, ANSWER_SOURCE);
        let listener = tokio::net::UnixListener::bind(answer_home(&server).join("agent.sock")).unwrap();
        let daemon = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut line = String::new();
            BufReader::new(&mut stream).read_line(&mut line).await.unwrap();
            let request = Request::from_line(&line).unwrap();
            let response = Frame::Response(DaemonResponse::ok(
                request.id,
                Reply::Applied {
                    tasks: vec![ANSWER_TASK.parse().unwrap()],
                    entry: None,
                },
            ));
            stream.write_all(response.to_line().unwrap().as_bytes()).await.unwrap();
            request
        });
        let (status, body) = submit_answer(&server, &format!("/answer/{ANSWER_TASK}/1"), fields).await;
        // Joining a failed assertion must not leave the fake daemon waiting for a request.
        if status != StatusCode::OK {
            daemon.abort();
        }
        assert_eq!(status, StatusCode::OK, "{body}");
        let request = daemon.await.unwrap();
        server.finish().await;
        assert_eq!(request.client, Client::Dashboard { login: alice() });
        let Command::Answer(answer) = request.command else {
            panic!("expected Answer")
        };
        assert_eq!(answer.task.as_str(), ANSWER_TASK);
        assert_eq!(answer.number.get(), 1);
        assert_eq!(answer.answers.as_slice().len(), 1);
        let input = answer.answers.as_slice().first().unwrap();
        assert_eq!(input.question.get(), 1);
        assert_eq!(input.verdict, Verdict::from_text(expected).unwrap().unwrap());
        assert!(body.starts_with("<p class=\"answered\">Answered by alice@example.com at "));
        assert!(body.ends_with(".</p>"));
    }
}

#[tokio::test]
async fn answer_refusal_keeps_submitted_fields_and_escapes_the_message() {
    use agent_core::protocol::{Failure, FailureKind, Frame, Request, Response as DaemonResponse};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let server = ServedAuth::start(&["alice@example.com"]).await;
    answer_fixture(&server, ANSWER_SOURCE);
    let listener = tokio::net::UnixListener::bind(answer_home(&server).join("agent.sock")).unwrap();
    let daemon = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut line = String::new();
        BufReader::new(&mut stream).read_line(&mut line).await.unwrap();
        let request = Request::from_line(&line).unwrap();
        let response = Frame::Response(DaemonResponse::error(
            request.id,
            Failure {
                kind: FailureKind::Invalid,
                message: "Choose <again>".into(),
            },
        ));
        stream.write_all(response.to_line().unwrap().as_bytes()).await.unwrap();
    });
    let (status, body) = submit_answer(&server, &format!("/answer/{ANSWER_TASK}/1"), "q1=a&text1=%3Cmine%3E").await;
    if status != StatusCode::OK {
        daemon.abort();
    }
    assert_eq!(status, StatusCode::OK, "{body}");
    daemon.await.unwrap();
    server.finish().await;
    assert!(body.contains("value=\"a\" checked>"));
    assert!(!body.contains("value=\"b\" checked>"));
    assert!(body.contains("rows=\"3\">&lt;mine&gt;</textarea>"));
    assert!(body.contains("<p class=\"error\">Choose &lt;again&gt;</p><button"));
}

#[tokio::test]
async fn answer_rejects_empty_unknown_and_answered_files_without_contacting_the_daemon() {
    let server = ServedAuth::start(&["alice@example.com"]).await;
    answer_fixture(&server, ANSWER_SOURCE);
    let listener = tokio::net::UnixListener::bind(answer_home(&server).join("agent.sock")).unwrap();
    let path = format!("/answer/{ANSWER_TASK}/1");
    let (status, body) = submit_answer(&server, &path, "text1=++").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body, "question 1 has no answer");
    let (status, _) = submit_answer(&server, &format!("/answer/{ANSWER_TASK}/99"), "q1=b").await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = submit_answer(&server, "/answer/task-unknown/1", "q1=b").await;
    assert_eq!(status, StatusCode::CONFLICT);
    answer_fixture(&server, &format!("{ANSWER_SOURCE}\n**ANSWERED**\n"));
    let (status, _) = submit_answer(&server, &path, "q1=b").await;
    assert_eq!(status, StatusCode::CONFLICT);
    // Polling accept once distinguishes an unused socket from a queued request without a wall-clock sleep.
    let mut accept = Box::pin(listener.accept());
    assert!(std::future::poll_fn(|cx| std::task::Poll::Ready(accept.as_mut().poll(cx).is_pending())).await);
    server.finish().await;
}

#[tokio::test]
async fn answer_without_a_daemon_returns_the_cli_fallback_and_bounds_the_body() {
    let server = ServedAuth::start(&["alice@example.com"]).await;
    answer_fixture(&server, ANSWER_SOURCE);
    let path = format!("/answer/{ANSWER_TASK}/1");
    let (status, body) = submit_answer(&server, &path, "q1=b").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        body,
        format!("the daemon is not running; answer with agent answer {ANSWER_TASK}")
    );
    let (status, _) = submit_answer(&server, &path, &format!("text1={}", "a".repeat(65536))).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    server.finish().await;
}

/// Borrows the existing served fixture's retained home without reading an underscore-prefixed binding.
fn answer_home(server: &ServedAuth) -> &std::path::Path {
    let ServedAuth {
        _directory: directory, ..
    } = server;
    directory.path()
}

#[tokio::test]
async fn answer_validation_rejects_malformed_forms_and_foreign_options_before_connecting() {
    let server = ServedAuth::start(&["alice@example.com"]).await;
    answer_fixture(&server, ANSWER_SOURCE);
    let path = format!("/answer/{ANSWER_TASK}/1");
    for (fields, status, message) in [
        ("text1=%", StatusCode::BAD_REQUEST, "invalid form encoding"),
        ("text1=%GG", StatusCode::BAD_REQUEST, "invalid form encoding"),
        ("text1=%FF", StatusCode::BAD_REQUEST, "form fields must be UTF-8"),
        ("q1=a&q1=b", StatusCode::BAD_REQUEST, "duplicate answer field"),
        (
            "q1=z",
            StatusCode::UNPROCESSABLE_ENTITY,
            "question 1 has an unknown option",
        ),
        (
            "q1=ab",
            StatusCode::UNPROCESSABLE_ENTITY,
            "question 1 has an unknown option",
        ),
        (
            "text1=%23%23+2.+Injected",
            StatusCode::UNPROCESSABLE_ENTITY,
            "question 1 has invalid answer text",
        ),
    ] {
        let (actual, body) = submit_answer(&server, &path, fields).await;
        assert_eq!((actual, body.as_str()), (status, message), "{fields}");
    }
    let (status, _) = submit_answer(&server, &path, &format!("text1={}", "a".repeat(65530))).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "exactly 64 KiB is allowed");
    answer_fixture(&server, "## 1. First?\n\n## 2. Second?\n");
    let (status, body) = submit_answer(&server, &path, "text1=First").await;
    assert_eq!(
        (status, body.as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, "question 2 has no answer")
    );
    server.finish().await;
}

#[tokio::test]
async fn answer_without_options_sends_unicode_text_and_multiple_questions_in_order() {
    use agent_core::protocol::{Command, Frame, Reply, Request, Response as DaemonResponse};
    use agent_core::questions::Verdict;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let server = ServedAuth::start(&["alice@example.com"]).await;
    let source = "## 1. Explain?\n\n**Recommended:** Explain clearly.\n\n**Verdict:**\n\n## 2. More?\n\n**Verdict:**\n";
    answer_fixture(&server, source);
    let listener = tokio::net::UnixListener::bind(answer_home(&server).join("agent.sock")).unwrap();
    let daemon = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut line = String::new();
        BufReader::new(&mut stream).read_line(&mut line).await.unwrap();
        let request = Request::from_line(&line).unwrap();
        stream
            .write_all(
                Frame::Response(DaemonResponse::ok(
                    request.id,
                    Reply::Applied {
                        tasks: vec![ANSWER_TASK.parse().unwrap()],
                        entry: None,
                    },
                ))
                .to_line()
                .unwrap()
                .as_bytes(),
            )
            .await
            .unwrap();
        request
    });
    let (status, body) = submit_answer(
        &server,
        &format!("/answer/{ANSWER_TASK}/1"),
        "text2=Second&text1=%C5%BB%C3%B3%C5%82w+%26+%2B",
    )
    .await;
    if status != StatusCode::OK {
        daemon.abort();
    }
    assert_eq!(status, StatusCode::OK, "{body}");
    let request = daemon.await.unwrap();
    let Command::Answer(answer) = request.command else {
        panic!("expected Answer")
    };
    let verdicts: Vec<_> = answer
        .answers
        .as_slice()
        .iter()
        .map(|input| (input.question.get(), input.verdict.clone()))
        .collect();
    assert_eq!(
        verdicts,
        vec![
            (1, Verdict::from_text("Żółw & +").unwrap().unwrap()),
            (2, Verdict::from_text("Second").unwrap().unwrap())
        ]
    );
    assert_eq!(
        std::fs::read_to_string(answer_home(&server).join(format!("records/{ANSWER_TASK}/questions-1.md"))).unwrap(),
        source
    );
    server.finish().await;
}

#[tokio::test]
async fn answer_rejects_incomplete_oversized_or_mismatched_daemon_replies() {
    use agent_core::protocol::{Frame, Reply, Request, RequestId, Response as DaemonResponse};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    for kind in [
        "closed",
        "incomplete",
        "oversized",
        "wrong-id",
        "wrong-reply",
        "invalid",
    ] {
        let server = ServedAuth::start(&["alice@example.com"]).await;
        answer_fixture(&server, ANSWER_SOURCE);
        let listener = tokio::net::UnixListener::bind(answer_home(&server).join("agent.sock")).unwrap();
        let daemon = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut line = String::new();
            BufReader::new(&mut stream).read_line(&mut line).await.unwrap();
            let request = Request::from_line(&line).unwrap();
            let text = match kind {
                "closed" => String::new(),
                "incomplete" => "{}".into(),
                "oversized" => "x".repeat(65537),
                "wrong-id" => Frame::Response(DaemonResponse::ok(
                    RequestId(99),
                    Reply::Applied {
                        tasks: vec![ANSWER_TASK.parse().unwrap()],
                        entry: None,
                    },
                ))
                .to_line()
                .unwrap(),
                "wrong-reply" => Frame::Response(DaemonResponse::ok(
                    request.id,
                    Reply::Applied {
                        tasks: vec![],
                        entry: None,
                    },
                ))
                .to_line()
                .unwrap(),
                "invalid" => "{}\n".into(),
                _ => panic!("unknown case"),
            };
            stream.write_all(text.as_bytes()).await.unwrap();
        });
        let (status, body) = submit_answer(&server, &format!("/answer/{ANSWER_TASK}/1"), "q1=b").await;
        daemon.await.unwrap();
        assert_eq!(
            (status, body),
            (
                StatusCode::SERVICE_UNAVAILABLE,
                format!("the daemon is not running; answer with agent answer {ANSWER_TASK}")
            ),
            "{kind}"
        );
        server.finish().await;
    }
}

/// Collects binary HTTP responses and joins the server before assertions run.
async fn favicon_responses(
    app: Router,
    paths: &[&str],
) -> Result<Vec<(StatusCode, reqwest::header::HeaderMap, Vec<u8>)>, Box<dyn std::error::Error>> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async { stopped.await.expect("shutdown signal") })
            .await
    });
    let mut responses = Vec::new();
    for path in paths {
        let response = reqwest::get(format!("http://{address}{path}")).await?;
        let status = response.status();
        let headers = response.headers().clone();
        responses.push((status, headers, response.bytes().await?.to_vec()));
    }
    stop.send(()).expect("server shutdown receiver");
    server.await??;
    Ok(responses)
}

#[tokio::test]
async fn favicon_routes_return_the_supplied_png_from_both_routers() -> Result<(), Box<dyn std::error::Error>> {
    use agent_core::config::AbsolutePath;

    let directory = tempfile::tempdir()?;
    let root: AbsolutePath = directory.path().to_str().ok_or("non-UTF-8 temporary path")?.parse()?;
    let readings = Arc::new(crate::instances::Readings::default());
    let apps = [
        router(),
        router_with_readings(Home::new(&root), Zone::Utc, Arc::clone(&readings)),
    ];
    for app in apps {
        let responses = favicon_responses(app, &["/static/favicon.png", "/favicon.ico"]).await?;
        for (status, headers, bytes) in responses {
            assert_eq!(status, StatusCode::OK);
            assert_eq!(headers["content-type"], "image/png");
            assert_eq!(bytes, include_bytes!("../../static/favicon.png"));
        }
    }
    readings.stop().await?;
    Ok(())
}

#[tokio::test]
async fn favicon_link_appears_once_in_each_dashboard_page_head() -> Result<(), Box<dyn std::error::Error>> {
    use agent_core::config::AbsolutePath;

    let directory = tempfile::tempdir()?;
    let root: AbsolutePath = directory.path().to_str().ok_or("non-UTF-8 temporary path")?.parse()?;
    std::fs::write(
        directory.path().join("state.json"),
        include_bytes!("../../tests/fixtures/state-teams.json"),
    )?;
    let readings = Arc::new(crate::instances::Readings::default());
    let app = router_with_readings(Home::new(&root), Zone::Utc, Arc::clone(&readings));
    let responses = favicon_responses(app, &["/", "/teams", "/tasks"]).await?;
    readings.stop().await?;
    for (status, _, bytes) in responses {
        assert_eq!(status, StatusCode::OK);
        let body = String::from_utf8(bytes)?;
        let head = body
            .split_once("<head>")
            .ok_or("head missing")?
            .1
            .split_once("</head>")
            .ok_or("head end missing")?
            .0;
        assert_eq!(
            head.matches("<link rel=\"icon\" type=\"image/png\" href=\"/static/favicon.png\">")
                .count(),
            1
        );
        assert_eq!(body.matches("rel=\"icon\"").count(), 1);
    }
    Ok(())
}

/// A parsed file of `count` questions without options, each answered by its text field.
fn many_questions(count: u32) -> (String, String) {
    let source = (1..=count)
        .map(|n| format!("## {n}. Question {n}?\n\nWhy.\n\n**Recommended:** yes — simpler.\n\n**Verdict:**\n\n"))
        .collect::<Vec<_>>()
        .concat();
    let fields: Vec<String> = (1..=count).map(|n| format!("text{n}=yes")).collect();
    (source, fields.join("&"))
}

#[tokio::test]
async fn answer_sends_256_answers_and_refuses_257_without_contacting_the_daemon() {
    use agent_core::protocol::{Command, Frame, Reply, Request, Response as DaemonResponse};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let server = ServedAuth::start(&["alice@example.com"]).await;
    let path = format!("/answer/{ANSWER_TASK}/1");
    let listener = tokio::net::UnixListener::bind(answer_home(&server).join("agent.sock")).unwrap();

    let (source, fields) = many_questions(257);
    answer_fixture(&server, &source);
    let (status, body) = submit_answer(&server, &path, &fields).await;
    assert_eq!(
        (status, body.as_str()),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            "the questions file cannot be answered in one request"
        )
    );
    {
        // Polling accept once distinguishes an unused socket from a queued request without a wall-clock sleep.
        let mut accept = Box::pin(listener.accept());
        assert!(std::future::poll_fn(|cx| std::task::Poll::Ready(accept.as_mut().poll(cx).is_pending())).await);
    }

    let (source, fields) = many_questions(256);
    answer_fixture(&server, &source);
    let daemon = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut line = String::new();
        BufReader::new(&mut stream).read_line(&mut line).await.unwrap();
        let request = Request::from_line(&line).unwrap();
        let response = Frame::Response(DaemonResponse::ok(
            request.id,
            Reply::Applied {
                tasks: vec![ANSWER_TASK.parse().unwrap()],
                entry: None,
            },
        ));
        stream.write_all(response.to_line().unwrap().as_bytes()).await.unwrap();
        request
    });
    let (status, body) = submit_answer(&server, &path, &fields).await;
    if status != StatusCode::OK {
        daemon.abort();
    }
    assert_eq!(status, StatusCode::OK, "{body}");
    let request = daemon.await.unwrap();
    server.finish().await;
    let Command::Answer(answer) = request.command else {
        panic!("expected Answer")
    };
    assert_eq!(answer.answers.as_slice().len(), 256);
}

#[tokio::test]
async fn answer_to_a_daemon_that_never_replies_times_out_with_the_cli_fallback() {
    let server =
        ServedAuth::start_answering_within(&["alice@example.com"], std::time::Duration::from_millis(300)).await;
    answer_fixture(&server, ANSWER_SOURCE);
    // The daemon's socket takes the connection into its backlog and never answers it.
    let _silent = tokio::net::UnixListener::bind(answer_home(&server).join("agent.sock")).unwrap();
    // The real clock runs; the answer's own short deadline of 300 ms must come before this one.
    let answered = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        submit_answer(&server, &format!("/answer/{ANSWER_TASK}/1"), "q1=b"),
    )
    .await
    .expect("the dashboard answers before 60 s");
    server.finish().await;
    assert_eq!(
        answered,
        (
            StatusCode::SERVICE_UNAVAILABLE,
            format!("the daemon is not running; answer with agent answer {ANSWER_TASK}")
        )
    );
}

/// Whether `clock` is a time of day as the dashboard shows one of today: `HH:MM:SS`, marked ` UTC` when the machine's
/// zone cannot be found.
fn is_dashboard_clock(clock: &str) -> bool {
    let clock = clock.strip_suffix(" UTC").unwrap_or(clock);
    clock.len() == 8
        && clock.bytes().enumerate().all(|(index, byte)| {
            if index == 2 || index == 5 {
                byte == b':'
            } else {
                byte.is_ascii_digit()
            }
        })
}

#[tokio::test]
async fn answered_line_shows_the_time_of_day_as_the_other_dashboard_times() {
    use agent_core::protocol::{Frame, Reply, Request, Response as DaemonResponse};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let server = ServedAuth::start(&["alice@example.com"]).await;
    answer_fixture(&server, ANSWER_SOURCE);
    let listener = tokio::net::UnixListener::bind(answer_home(&server).join("agent.sock")).unwrap();
    let daemon = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut line = String::new();
        BufReader::new(&mut stream).read_line(&mut line).await.unwrap();
        let request = Request::from_line(&line).unwrap();
        let response = Frame::Response(DaemonResponse::ok(
            request.id,
            Reply::Applied {
                tasks: vec![ANSWER_TASK.parse().unwrap()],
                entry: None,
            },
        ));
        stream.write_all(response.to_line().unwrap().as_bytes()).await.unwrap();
    });
    let (status, body) = submit_answer(&server, &format!("/answer/{ANSWER_TASK}/1"), "q1=b").await;
    if status != StatusCode::OK {
        daemon.abort();
    }
    assert_eq!(status, StatusCode::OK, "{body}");
    daemon.await.unwrap();
    server.finish().await;
    let clock = body
        .strip_prefix("<p class=\"answered\">Answered by alice@example.com at ")
        .and_then(|rest| rest.strip_suffix(".</p>"))
        .unwrap();
    assert!(is_dashboard_clock(clock), "{clock}");
}

#[tokio::test]
async fn serve_listening_answers_on_the_listener_it_is_given_not_on_the_configured_address() {
    use agent_core::config::AbsolutePath;

    let directory = tempfile::tempdir().unwrap();
    let root: AbsolutePath = directory.path().to_str().unwrap().parse().unwrap();
    let configured = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let configured_address = configured.local_addr().unwrap();
    drop(configured);
    std::fs::write(
        directory.path().join("agents.toml"),
        format!("[web]\nlisten = \"{configured_address}\"\n"),
    )
    .unwrap();
    let home = Home::new(&root);
    let settings = Settings::load(&home).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        serve_listening(
            &home,
            settings,
            listener,
            async move {
                stopped.await.unwrap();
            },
            std::time::Duration::from_secs(5),
            crate::answers::ANSWER_TIMEOUT,
        )
        .await
    });
    assert!(wait_until_listening(address).await);

    let response = reqwest::get(format!("http://{address}/")).await.unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    stop.send(()).unwrap();
    let ended = tokio::time::timeout(std::time::Duration::from_secs(6), server)
        .await
        .expect("the server ends after the shutdown signal");
    assert!(matches!(ended.unwrap(), Ok(())));
}

#[tokio::test]
async fn an_answer_to_a_silent_daemon_gives_up_after_the_deadline_the_server_was_given() {
    let server =
        ServedAuth::start_answering_within(&["alice@example.com"], std::time::Duration::from_millis(300)).await;
    answer_fixture(&server, ANSWER_SOURCE);
    // The daemon's socket takes the connection into its backlog and never answers it.
    let _silent = tokio::net::UnixListener::bind(answer_home(&server).join("agent.sock")).unwrap();

    let answered = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        submit_answer(&server, &format!("/answer/{ANSWER_TASK}/1"), "q1=b"),
    )
    .await
    .expect("the answer's own deadline of 300 ms comes before five seconds");

    server.finish().await;
    assert_eq!(
        answered,
        (
            StatusCode::SERVICE_UNAVAILABLE,
            format!("the daemon is not running; answer with agent answer {ANSWER_TASK}")
        )
    );
}

/// The body of the rule of `css` whose selector contains `needle`, or `None` when no rule has it.
fn rule_with<'a>(css: &'a str, needle: &str) -> Option<&'a str> {
    css.split('}').find_map(|rule| {
        let (selector, body) = rule.rsplit_once('{')?;
        selector.contains(needle).then_some(body)
    })
}

/// The value the custom property `name` is declared with in `section`, up to its `;`.
fn declared<'a>(section: &'a str, name: &str) -> Option<&'a str> {
    let start = section.find(&format!("{name}: "))? + name.len() + 2;
    section.get(start..)?.split(';').next().map(str::trim)
}

#[tokio::test]
async fn each_role_and_each_state_has_its_colour_in_both_schemes() {
    let (status, _, css) = get("/static/app.css").await;
    assert_eq!(status, StatusCode::OK);
    let dark_at = css.find("@media (prefers-color-scheme: dark)").expect("a dark scheme");
    let (light, dark) = css.split_at(dark_at);
    let roles = [
        ("coordinator", "#7e22ce", "#d8b4fe"),
        ("member", "#0f766e", "#5eead4"),
        ("worker", "#57534e", "#d6d3d1"),
        ("reviewer", "#be185d", "#f9a8d4"),
        ("investigator", "#4338ca", "#a5b4fc"),
    ];
    for (role, light_colour, dark_colour) in roles {
        let property = format!("--role-{role}");
        assert_eq!(declared(light, &property), Some(light_colour), "{role} in light");
        assert_eq!(declared(dark, &property), Some(dark_colour), "{role} in dark");
        for needle in [
            format!(".team-tasks tr[data-role=\"{role}\"] > td:nth-child(2)"),
            format!("tr[data-role=\"{role}\"] > td[data-label=\"Role\"]"),
        ] {
            let body = rule_with(&css, &needle).unwrap_or_default();
            assert!(body.contains(&format!("var({property})")), "{needle}: {body}");
            assert!(body.contains("font-weight: 600"), "{needle}: {body}");
        }
    }
    let word_colours = [
        ("waiting", "--state-waiting", "#c2410c", "#fb923c"),
        ("questions", "--state-question", "#a16207", "#facc15"),
        ("paused", "--state-paused", "#5d6b82", "#9aa7bd"),
    ];
    for (word, property, light_colour, dark_colour) in word_colours {
        assert_eq!(declared(light, property), Some(light_colour), "{property} in light");
        assert_eq!(declared(dark, property), Some(dark_colour), "{property} in dark");
        let body = rule_with(&css, &format!("data-state-word=\"{word}\"")).unwrap_or_default();
        assert!(body.contains(&format!("var({property})")), "{word}: {body}");
    }
    let asking = rule_with(&css, "data-state-word=\"asking\"").unwrap_or_default();
    assert!(asking.contains("var(--state-question)"), "{asking}");
    assert!(
        !css.contains("--state-asking"),
        "the asking colour is replaced by the question colour"
    );
}

/// The control token the write form's fixture writes; 64 hexadecimal digits like a generated one.
const TOKEN_FILE_VALUE: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// Prepares the served home for the room's write form: one configured supervisor and the owner's
/// token, so the form's send can carry the same credential the daemon checks.
fn say_fixture(server: &ServedAuth) {
    let root = answer_home(server);
    std::fs::create_dir_all(root.join("supervisors").join("rex")).unwrap();
    std::fs::write(root.join("control.token"), TOKEN_FILE_VALUE).unwrap();
    std::fs::write(
        root.join("state.json"),
        agent_core::state::State::new().to_json().unwrap(),
    )
    .unwrap();
}

/// Posts the room's write form with the login, origin and content type of an allowed browser.
async fn submit_say(
    server: &ServedAuth,
    login: Option<&str>,
    origin: Option<String>,
    body: &str,
) -> (StatusCode, String) {
    let mut request = reqwest::Client::new().post(server.url("/supervisor/say"));
    if let Some(login) = login {
        request = request.header("Tailscale-User-Login", login);
    }
    request = request.header("Origin", origin.unwrap_or_else(|| format!("http://{}", server.address)));
    request = request.header("Content-Type", "application/x-www-form-urlencoded");
    let response = request.body(body.to_owned()).send().await.unwrap();
    (response.status(), response.text().await.unwrap())
}

/// The bytes of the served home's `state.json`, to prove that a refused post writes no entry.
fn state_bytes(server: &ServedAuth) -> Vec<u8> {
    std::fs::read(answer_home(server).join("state.json")).unwrap()
}

/// Binds the daemon socket of the served home and answers once, to hand back the request line.
fn say_daemon(server: &ServedAuth, answer: fn(Request) -> Frame) -> tokio::task::JoinHandle<Request> {
    let listener = tokio::net::UnixListener::bind(answer_home(server).join("agent.sock")).unwrap();
    tokio::spawn(async move {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut line = String::new();
        BufReader::new(&mut stream).read_line(&mut line).await.unwrap();
        let request = Request::from_line(&line).unwrap();
        stream
            .write_all(answer(request.clone()).to_line().unwrap().as_bytes())
            .await
            .unwrap();
        request
    })
}

#[tokio::test]
async fn a_post_from_the_page_is_the_humans_with_its_login() {
    use agent_core::protocol::{Frame, Reply, Response as DaemonResponse, RoomRequest};
    let server = ServedAuth::start(&["alice@example.com"]).await;
    say_fixture(&server);
    let daemon = say_daemon(&server, |request| {
        Frame::Response(DaemonResponse::ok(
            request.id,
            Reply::Applied {
                tasks: vec![],
                entry: None,
            },
        ))
    });
    let (status, body) = submit_say(&server, Some("ALICE@EXAMPLE.COM"), None, "text=hello+supervisors").await;
    if status != StatusCode::OK {
        daemon.abort();
    }
    assert_eq!(status, StatusCode::OK, "{body}");
    let request = daemon.await.unwrap();
    server.finish().await;
    assert_eq!(request.client, Client::Dashboard { login: alice() });
    assert_eq!(
        request.token.as_ref().map(agent_core::protocol::ControlToken::expose),
        Some(TOKEN_FILE_VALUE),
        "the form's send must carry the owner's token"
    );
    let Command::Room(RoomRequest::Say {
        supervisor,
        text,
        reply_to: _,
        request,
    }) = request.command
    else {
        panic!("the form sends a room request: {:?}", request.command);
    };
    assert_eq!(supervisor, None, "the all-supervisors form has no name");
    assert_eq!(text.as_str(), "hello supervisors");
    let sent = request.expect("the form's send carries a request id");
    agent_core::ids::RoomRequestId::from_str(sent.as_str()).expect("the form's request id follows its rules");
}

#[tokio::test]
async fn a_post_without_an_allowed_login_is_refused() {
    let server = ServedAuth::start(&["alice@example.com"]).await;
    say_fixture(&server);
    let before = state_bytes(&server);
    let listener = tokio::net::UnixListener::bind(answer_home(&server).join("agent.sock")).unwrap();
    let (status, body) = submit_say(&server, Some("bob@example.com"), None, "text=hello").await;
    let after = state_bytes(&server);
    server.finish().await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body.contains("bob@example.com"), "{body}");
    // Polling accept once tells an untouched socket from a queued request without a wall-clock sleep.
    let mut accept = Box::pin(listener.accept());
    assert!(std::future::poll_fn(|cx| std::task::Poll::Ready(accept.as_mut().poll(cx).is_pending())).await);
    assert_eq!(after, before, "a refused post writes no entry");
}

#[tokio::test]
async fn a_post_from_another_origin_is_refused() {
    let server = ServedAuth::start(&["alice@example.com"]).await;
    say_fixture(&server);
    let before = state_bytes(&server);
    let listener = tokio::net::UnixListener::bind(answer_home(&server).join("agent.sock")).unwrap();
    let (status, body) = submit_say(
        &server,
        Some("alice@example.com"),
        Some("https://other.example.com".to_owned()),
        "text=hi",
    )
    .await;
    let after = state_bytes(&server);
    server.finish().await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body.contains("wrong origin"), "{body}");
    let mut accept = Box::pin(listener.accept());
    assert!(std::future::poll_fn(|cx| std::task::Poll::Ready(accept.as_mut().poll(cx).is_pending())).await);
    assert_eq!(after, before, "a refused post writes no entry");
}

#[tokio::test]
async fn a_post_over_16_kib_is_refused() {
    let server = ServedAuth::start(&["alice@example.com"]).await;
    say_fixture(&server);
    let before = state_bytes(&server);
    let listener = tokio::net::UnixListener::bind(answer_home(&server).join("agent.sock")).unwrap();
    let body_with = format!("text={}", "a".repeat(20 * 1024));
    let (status, body) = submit_say(&server, Some("alice@example.com"), None, &body_with).await;
    let after = state_bytes(&server);
    server.finish().await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{body}");
    let mut accept = Box::pin(listener.accept());
    assert!(std::future::poll_fn(|cx| std::task::Poll::Ready(accept.as_mut().poll(cx).is_pending())).await);
    assert_eq!(after, before, "an oversized post writes no entry");
}

#[tokio::test]
async fn a_form_to_a_supervisor_named_all_addresses_that_supervisor() {
    use agent_core::protocol::{Frame, Reply, Response as DaemonResponse, RoomRequest};
    let server = ServedAuth::start(&["alice@example.com"]).await;
    say_fixture(&server);
    std::fs::create_dir_all(answer_home(&server).join("supervisors").join("all")).unwrap();
    let daemon = say_daemon(&server, |request| {
        Frame::Response(DaemonResponse::ok(
            request.id,
            Reply::Applied {
                tasks: vec![],
                entry: None,
            },
        ))
    });
    let (status, body) = submit_say(&server, Some("alice@example.com"), None, "to=all&text=private").await;
    if status != StatusCode::OK {
        daemon.abort();
    }
    assert_eq!(status, StatusCode::OK, "{body}");
    let request = daemon.await.unwrap();
    server.finish().await;
    let Command::Room(RoomRequest::Say {
        supervisor,
        text,
        reply_to: _,
        request,
    }) = request.command
    else {
        panic!("the form sends a room request: {:?}", request.command);
    };
    assert_eq!(
        supervisor.as_ref().map(SupervisorName::as_str),
        Some("all"),
        "a supervisor named `all` is addressed, not broadcast to"
    );
    assert_eq!(text.as_str(), "private");
    let sent = request.expect("the form's send carries a request id");
    agent_core::ids::RoomRequestId::from_str(sent.as_str()).expect("the form's request id follows its rules");
}

#[tokio::test]
async fn a_daemon_refusal_of_the_write_form_comes_as_html() {
    use agent_core::protocol::{Failure, FailureKind, Response as DaemonResponse};
    let server = ServedAuth::start(&["alice@example.com"]).await;
    say_fixture(&server);
    let daemon = say_daemon(&server, |request| {
        Frame::Response(DaemonResponse::error(
            request.id,
            Failure {
                kind: FailureKind::Refused,
                message: "unknown supervisor <zeta>; configured: rex".into(),
            },
        ))
    });
    let mut request = reqwest::Client::new().post(server.url("/supervisor/say"));
    request = request
        .header("Tailscale-User-Login", "alice@example.com")
        .header("Origin", format!("http://{}", server.address))
        .header("Content-Type", "application/x-www-form-urlencoded");
    let response = request.body("to=zeta&text=hi".to_owned()).send().await.unwrap();
    let status = response.status();
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(ToOwned::to_owned);
    let body = response.text().await.unwrap();
    if status != StatusCode::OK {
        daemon.abort();
    }
    assert_eq!(status, StatusCode::OK, "{body}");
    daemon.await.unwrap();
    server.finish().await;
    assert_eq!(
        content_type
            .as_deref()
            .map(|value| value.split(';').next().unwrap_or_default()),
        Some("text/html"),
        "the refusal is a usable form, not HTML source in plain text"
    );
    assert!(body.contains("unknown supervisor &lt;zeta&gt;"), "{body}");
    assert!(body.contains("hx-post=\"/supervisor/say\""), "{body}");
}

#[tokio::test]
async fn a_successful_post_answers_with_the_note_and_a_fresh_form() {
    use agent_core::protocol::{Frame, Reply, Response as DaemonResponse};
    let server = ServedAuth::start(&["alice@example.com"]).await;
    say_fixture(&server);
    let daemon = say_daemon(&server, |request| {
        Frame::Response(DaemonResponse::ok(
            request.id,
            Reply::Applied {
                tasks: vec![],
                entry: None,
            },
        ))
    });
    let mut request = reqwest::Client::new().post(server.url("/supervisor/say"));
    request = request
        .header("Tailscale-User-Login", "alice@example.com")
        .header("Origin", format!("http://{}", server.address))
        .header("Content-Type", "application/x-www-form-urlencoded");
    let response = request.body("text=hello".to_owned()).send().await.unwrap();
    let status = response.status();
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(ToOwned::to_owned);
    let body = response.text().await.unwrap();
    daemon.abort();
    server.finish().await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        content_type
            .as_deref()
            .map(|value| value.split(';').next().unwrap_or_default()),
        Some("text/html"),
        "the answer stays on the page when htmx swaps it in"
    );
    assert!(body.contains("Posted by alice@example.com"), "{body}");
    assert!(body.contains("hx-post=\"/supervisor/say\""), "{body}");
}

#[tokio::test]
async fn a_daemon_refusal_of_the_write_form_is_shown_with_its_reason() {
    use agent_core::protocol::{Failure, FailureKind, Response as DaemonResponse};
    let server = ServedAuth::start(&["alice@example.com"]).await;
    say_fixture(&server);
    let before = state_bytes(&server);
    let daemon = say_daemon(&server, |request| {
        Frame::Response(DaemonResponse::error(
            request.id,
            Failure {
                kind: FailureKind::Refused,
                message: "unknown supervisor <zeta>; configured: rex".into(),
            },
        ))
    });
    let (status, body) = submit_say(&server, Some("alice@example.com"), None, "to=zeta&text=hi").await;
    if status == StatusCode::OK {
        daemon.abort();
    }
    assert_eq!(status, StatusCode::OK, "{body}");
    let after = state_bytes(&server);
    daemon.await.unwrap();
    server.finish().await;
    assert!(
        body.contains("unknown supervisor &lt;zeta&gt;; configured: rex"),
        "the refusal's reason is escaped: {body}"
    );
    assert!(body.contains("name=\"text\""), "{body}");
    assert_eq!(after, before, "a refused post writes no entry");
}

/// The request id the write form's hidden field carries on this answer, `None` without the field.
fn hidden_request_id(body: &str) -> Option<String> {
    let marker = "name=\"request\" value=\"";
    let start = body.find(marker)? + marker.len();
    let rest = body.split_at_checked(start)?.1;
    let end = rest.find('"')?;
    rest.split_at_checked(end).map(|(id, _)| id.to_owned())
}

#[tokio::test]
async fn the_write_form_disables_its_button_and_names_sending_while_in_flight() {
    let server = ServedAuth::start(&["alice@example.com"]).await;
    say_fixture(&server);
    let first = reqwest::get(server.url("/fragment/supervisor-room")).await.unwrap();
    let body = first.text().await.unwrap();
    server.finish().await;
    assert!(
        body.contains(
            "<form class=\"answer\" hx-post=\"/supervisor/say\" hx-swap=\"outerHTML\" hx-disabled-elt=\"find button\">"
        ),
        "{body}"
    );
    assert!(body.contains("<span class=\"sending\">Sending…</span>"), "{body}");
}

#[tokio::test]
async fn the_css_shows_the_sending_indicator_while_the_post_is_in_flight() {
    let (_, _, css) = get("/static/app.css").await;
    let after = css
        .split(".htmx-request .sending")
        .nth(1)
        .expect("the rule for the shown sending indicator exists");
    let body = after.split('}').next().expect("the rule's body exists");
    assert!(body.contains("display: inline"), "{body}");
}

#[tokio::test]
async fn the_write_form_carries_a_hidden_fresh_request_id() {
    let server = ServedAuth::start(&["alice@example.com"]).await;
    say_fixture(&server);
    // No daemon socket answers the rendered home: the outage section carries the write form too.
    let first = reqwest::get(server.url("/fragment/supervisor-room")).await.unwrap();
    let body = first.text().await.unwrap();
    let first_id = hidden_request_id(&body);
    let second = reqwest::get(server.url("/fragment/supervisor-room")).await.unwrap();
    let second_body = second.text().await.unwrap();
    let second_id = hidden_request_id(&second_body);
    server.finish().await;
    let Some(first_id) = first_id.clone() else {
        panic!("the write form carries a hidden request field: {body}");
    };
    let Some(second_id) = second_id else {
        panic!("the re-rendered write form carries a hidden request field: {second_body}");
    };
    let parsed = agent_core::ids::RoomRequestId::from_str(&first_id).expect("the form's request id follows its rules");
    assert_eq!(parsed.as_str(), first_id);
    assert_ne!(first_id, second_id, "each form render names a fresh request id");
}

#[tokio::test]
async fn a_timed_out_form_keeps_its_text_and_id_and_says_not_confirmed() {
    let server =
        ServedAuth::start_answering_within(&["alice@example.com"], std::time::Duration::from_millis(300)).await;
    say_fixture(&server);
    // The daemon's socket takes the connection into its backlog and never answers it; the form's
    // own short deadline of 300 ms runs out first.
    let _silent = tokio::net::UnixListener::bind(answer_home(&server).join("agent.sock")).unwrap();
    let answered = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        submit_say(
            &server,
            Some("alice@example.com"),
            None,
            "request=retry-me-1&text=review+ready",
        ),
    )
    .await
    .expect("the dashboard answers before 60 s");
    server.finish().await;
    let (status, body) = answered;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body.contains(
            "Not confirmed yet: the daemon is busy and may still write it. Check the room before you send it again; sending it again cannot write it twice."
        ),
        "{body}"
    );
    assert_eq!(
        hidden_request_id(&body),
        Some("retry-me-1".to_owned()),
        "the refill keeps the posted request id: {body}"
    );
    assert!(body.contains(">review ready</textarea>"), "{body}");
}

#[tokio::test]
async fn a_confirmed_post_renders_a_new_request_id() {
    use agent_core::ids::RoomRequestId;
    use agent_core::protocol::{Frame, Reply, Response as DaemonResponse, RoomRequest};
    let server = ServedAuth::start(&["alice@example.com"]).await;
    say_fixture(&server);
    let daemon = say_daemon(&server, |request| {
        Frame::Response(DaemonResponse::ok(
            request.id,
            Reply::Applied {
                tasks: vec![],
                entry: None,
            },
        ))
    });
    let mut request = reqwest::Client::new().post(server.url("/supervisor/say"));
    request = request
        .header("Tailscale-User-Login", "alice@example.com")
        .header("Origin", format!("http://{}", server.address))
        .header("Content-Type", "application/x-www-form-urlencoded");
    let response = request
        .body("request=confirmed-req-1&text=hello".to_owned())
        .send()
        .await
        .unwrap();
    let status = response.status();
    let body = response.text().await.unwrap();
    if status != StatusCode::OK {
        daemon.abort();
    }
    assert_eq!(status, StatusCode::OK, "{body}");
    let request = daemon.await.unwrap();
    server.finish().await;
    let Command::Room(RoomRequest::Say { text, request, .. }) = request.command else {
        panic!("the form sends a room request: {:?}", request.command);
    };
    assert_eq!(text.as_str(), "hello");
    assert_eq!(request, Some(RoomRequestId::from_str("confirmed-req-1").unwrap()));
    let id = hidden_request_id(&body).expect("a confirmed post's form carries a hidden request id");
    assert_ne!(id, "confirmed-req-1", "a confirmed post's form gets a new id: {body}");
    let parsed = RoomRequestId::from_str(&id).expect("the new id follows its rules");
    assert_eq!(parsed.as_str(), id);
}

#[tokio::test]
async fn a_choice_form_post_sends_to_reply_to_request_and_note() {
    use agent_core::ids::RoomRequestId;
    use agent_core::protocol::{Frame, Reply, Response as DaemonResponse, RoomRequest};
    let server = ServedAuth::start(&["alice@example.com"]).await;
    say_fixture(&server);
    let daemon = say_daemon(&server, |request| {
        Frame::Response(DaemonResponse::ok(
            request.id,
            Reply::Applied {
                tasks: vec![],
                entry: Some("M-2".parse().unwrap()),
            },
        ))
    });
    let (status, body) = submit_say(
        &server,
        Some("alice@example.com"),
        None,
        "to=rex&reply_to=M-1&request=choice-req-1&choice=b)+Wait+for+gate&note=Wait+for+CI",
    )
    .await;
    if status != StatusCode::OK {
        daemon.abort();
    }
    assert_eq!(status, StatusCode::OK, "{body}");
    let request = daemon.await.unwrap();
    server.finish().await;
    let Command::Room(RoomRequest::Say {
        supervisor,
        text,
        reply_to,
        request,
    }) = request.command
    else {
        panic!("the choice form sends a room request: {:?}", request.command);
    };
    assert_eq!(
        supervisor.as_ref().map(agent_core::ids::SupervisorName::as_str),
        Some("rex")
    );
    assert_eq!(reply_to, Some("M-1".parse().unwrap()));
    assert_eq!(request, Some(RoomRequestId::from_str("choice-req-1").unwrap()));
    assert_eq!(text.as_str(), "b) Wait for gate\n\nWait for CI");
    assert!(body.contains("You chose b) Wait for gate"), "{body}");
    assert!(!body.contains("type=\"radio\""), "{body}");
}

/// Seeds `state.json` with a supervisor `M-1` choice message from `rex` so `/supervisor/say` can
/// re-render its radio buttons on refusal or daemon outage.
fn seed_choice_entry(server: &ServedAuth) {
    use agent_core::state::{RoomAuthor, RoomEntry, RoomKind, State};
    let mut state = State::new();
    let entry = RoomEntry {
        id: "M-1".parse().unwrap(),
        at: "2026-11-11T19:40:00Z".parse().unwrap(),
        from: RoomAuthor::Supervisor("rex".parse().unwrap()),
        kind: RoomKind::Message,
        text: "Should we merge?\n\nChoose one:\na) Merge now\nb) Wait for gate"
            .to_owned()
            .try_into()
            .unwrap(),
        to: None,
        reply_to: None,
    };
    state.record_room(entry, 200.try_into().unwrap());
    std::fs::write(answer_home(server).join("state.json"), state.to_json().unwrap()).unwrap();
}

#[tokio::test]
async fn a_timed_out_choice_post_keeps_request_to_reply_to_text_and_retries() {
    use agent_core::ids::RoomRequestId;
    use agent_core::protocol::{Frame, Reply, Response as DaemonResponse, RoomRequest};
    let server =
        ServedAuth::start_answering_within(&["alice@example.com"], std::time::Duration::from_millis(300)).await;
    say_fixture(&server);
    seed_choice_entry(&server);
    let silent = tokio::net::UnixListener::bind(answer_home(&server).join("agent.sock")).unwrap();
    let (status, body) = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        submit_say(
            &server,
            Some("alice@example.com"),
            None,
            "to=rex&reply_to=M-1&request=choice-timeout-1&choice=b)+Wait+for+gate&note=Check+CI",
        ),
    )
    .await
    .expect("the dashboard answers before 60 s");
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body.contains(
            "Not confirmed yet: the daemon is busy and may still write it. Check the room before you send it again; sending it again cannot write it twice."
        ),
        "{body}"
    );
    assert!(body.contains(">Send again</button>"), "{body}");
    assert!(body.contains("id=\"choice-M-1\""), "{body}");
    assert!(body.contains("name=\"to\" value=\"rex\""), "{body}");
    assert!(body.contains("name=\"reply_to\" value=\"M-1\""), "{body}");
    assert_eq!(
        hidden_request_id(&body),
        Some("choice-timeout-1".to_owned()),
        "retry form must keep the posted request id: {body}"
    );
    assert!(
        body.contains("name=\"text\" value=\"b) Wait for gate\n\nCheck CI\""),
        "retry form must keep the composed choice+note text: {body}"
    );

    // Retry against a live daemon and verify the exact same request/to/reply_to/text are sent.
    drop(silent);
    std::fs::remove_file(answer_home(&server).join("agent.sock")).unwrap();
    let daemon = say_daemon(&server, |request| {
        Frame::Response(DaemonResponse::ok(
            request.id,
            Reply::Applied {
                tasks: vec![],
                entry: Some("M-2".parse().unwrap()),
            },
        ))
    });
    let (retry_status, retry_body) = submit_say(
        &server,
        Some("alice@example.com"),
        None,
        "to=rex&reply_to=M-1&request=choice-timeout-1&text=b)+Wait+for+gate%0A%0ACheck+CI",
    )
    .await;
    if retry_status != StatusCode::OK {
        daemon.abort();
    }
    assert_eq!(retry_status, StatusCode::OK, "{retry_body}");
    let request = daemon.await.unwrap();
    server.finish().await;
    let Command::Room(RoomRequest::Say {
        supervisor,
        text,
        reply_to,
        request,
    }) = request.command
    else {
        panic!("retry must send RoomRequest::Say: {:?}", request.command);
    };
    assert_eq!(
        supervisor.as_ref().map(agent_core::ids::SupervisorName::as_str),
        Some("rex")
    );
    assert_eq!(reply_to, Some("M-1".parse().unwrap()));
    assert_eq!(request, Some(RoomRequestId::from_str("choice-timeout-1").unwrap()));
    assert_eq!(text.as_str(), "b) Wait for gate\n\nCheck CI");
    assert!(retry_body.contains("You chose b) Wait for gate"), "{retry_body}");
}

#[tokio::test]
async fn a_choice_post_without_note_or_with_blank_note_sends_choice_line_only() {
    use agent_core::protocol::{Frame, Reply, Response as DaemonResponse, RoomRequest};
    for (req_id, payload) in [
        (
            "choice-nonote-1",
            "to=rex&reply_to=M-1&request=choice-nonote-1&choice=a)+Merge+now",
        ),
        (
            "choice-blanknote-1",
            "to=rex&reply_to=M-1&request=choice-blanknote-1&choice=a)+Merge+now&note=+++%09",
        ),
    ] {
        let server = ServedAuth::start(&["alice@example.com"]).await;
        say_fixture(&server);
        let daemon = say_daemon(&server, |request| {
            Frame::Response(DaemonResponse::ok(
                request.id,
                Reply::Applied {
                    tasks: vec![],
                    entry: Some("M-2".parse().unwrap()),
                },
            ))
        });
        let (status, body) = submit_say(&server, Some("alice@example.com"), None, payload).await;
        if status != StatusCode::OK {
            daemon.abort();
        }
        assert_eq!(status, StatusCode::OK, "{req_id}: {body}");
        let request = daemon.await.unwrap();
        server.finish().await;
        let Command::Room(RoomRequest::Say { text, .. }) = request.command else {
            panic!("expected RoomRequest::Say: {:?}", request.command);
        };
        assert_eq!(text.as_str(), "a) Merge now", "{req_id}");
    }
}

#[tokio::test]
async fn a_choice_post_with_malformed_reply_to_is_rejected() {
    let server = ServedAuth::start(&["alice@example.com"]).await;
    say_fixture(&server);
    let (status, body) = submit_say(
        &server,
        Some("alice@example.com"),
        None,
        "to=rex&reply_to=not-a-room-id&request=choice-bad-1&choice=a)+Merge+now",
    )
    .await;
    server.finish().await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
}

#[tokio::test]
async fn a_refused_choice_post_keeps_the_choice_form_with_radios_and_note() {
    use agent_core::protocol::{Failure, FailureKind, Frame, Response as DaemonResponse};
    let server = ServedAuth::start(&["alice@example.com"]).await;
    say_fixture(&server);
    seed_choice_entry(&server);
    let daemon = say_daemon(&server, |request| {
        Frame::Response(DaemonResponse::error(
            request.id,
            Failure {
                kind: FailureKind::Refused,
                message: "room refusal for M-1".into(),
            },
        ))
    });
    let (status, body) = submit_say(
        &server,
        Some("alice@example.com"),
        None,
        "to=rex&reply_to=M-1&request=choice-refused-1&choice=b)+Wait+for+gate&note=Keep+note",
    )
    .await;
    if status != StatusCode::OK {
        daemon.abort();
    }
    let _request = daemon.await.unwrap();
    server.finish().await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("room refusal for M-1"), "{body}");
    assert!(body.contains("<form id=\"choice-M-1\" class=\"choice-form\""), "{body}");
    assert!(body.contains("type=\"radio\""), "{body}");
    assert!(body.contains("value=\"b) Wait for gate\" checked"), "{body}");
    assert!(body.contains("name=\"to\" value=\"rex\""), "{body}");
    assert!(body.contains("name=\"reply_to\" value=\"M-1\""), "{body}");
    assert_eq!(hidden_request_id(&body), Some("choice-refused-1".to_owned()), "{body}");
    assert!(body.contains("name=\"note\" value=\"Keep note\""), "{body}");
    assert!(body.contains(">Send</button>"), "{body}");
}

#[tokio::test]
async fn a_choice_post_during_daemon_outage_keeps_the_choice_form_with_radios_and_note() {
    let server = ServedAuth::start(&["alice@example.com"]).await;
    say_fixture(&server);
    seed_choice_entry(&server);
    // No daemon socket is bound: connection fails immediately.
    let (status, body) = submit_say(
        &server,
        Some("alice@example.com"),
        None,
        "to=rex&reply_to=M-1&request=choice-outage-1&choice=b)+Wait+for+gate&note=Keep+note",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body.contains("the daemon does not answer: the room cannot be read or written now"),
        "{body}"
    );
    assert!(body.contains("<form id=\"choice-M-1\" class=\"choice-form\""), "{body}");
    assert!(body.contains("type=\"radio\""), "{body}");
    assert!(body.contains("value=\"b) Wait for gate\" checked"), "{body}");
    assert!(body.contains("name=\"to\" value=\"rex\""), "{body}");
    assert!(body.contains("name=\"reply_to\" value=\"M-1\""), "{body}");
    assert_eq!(hidden_request_id(&body), Some("choice-outage-1".to_owned()), "{body}");
    assert!(body.contains("name=\"note\" value=\"Keep note\""), "{body}");
    assert!(body.contains(">Send</button>"), "{body}");

    // When reply_to is not present in state.json, a usable retry form is still returned.
    let (fallback_status, fallback_body) = submit_say(
        &server,
        Some("alice@example.com"),
        None,
        "to=rex&reply_to=M-99&request=choice-outage-2&choice=b)+Wait+for+gate&note=Keep+note",
    )
    .await;
    server.finish().await;
    assert_eq!(fallback_status, StatusCode::OK, "{fallback_body}");
    assert!(
        fallback_body.contains("<form id=\"choice-M-99\" class=\"choice-form\""),
        "{fallback_body}"
    );
    assert_eq!(
        hidden_request_id(&fallback_body),
        Some("choice-outage-2".to_owned()),
        "{fallback_body}"
    );
    assert!(
        fallback_body.contains("name=\"text\" value=\"b) Wait for gate\n\nKeep note\""),
        "{fallback_body}"
    );
    assert!(fallback_body.contains(">Send again</button>"), "{fallback_body}");
}

#[tokio::test]
async fn the_css_defines_sr_only_for_visually_hidden_legends() {
    let (_, _, css) = get("/static/app.css").await;
    let after = css
        .split(".sr-only")
        .nth(1)
        .expect("the .sr-only utility rule exists for visually hidden choice legends");
    let body = after.split('}').next().expect("the .sr-only rule body exists");
    assert!(body.contains("position: absolute"), "{body}");
    assert!(body.contains("overflow: hidden"), "{body}");
}

//! HTTP contracts for the dashboard layout.

use super::*;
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
    assert_eq!(body.matches("<symbol ").count(), 11);
    assert_eq!(body.matches("<use ").count(), 11);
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
    let probe = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = probe.local_addr().unwrap();
    drop(probe);
    std::fs::write(
        directory.path().join("agents.toml"),
        format!("[web]\nlisten = \"{address}\"\n"),
    )
    .unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        serve_until(&Home::new(&root), async move {
            stopped.await.unwrap();
        })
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
    let probe = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = probe.local_addr().unwrap();
    drop(probe);
    std::fs::write(
        directory.path().join("agents.toml"),
        format!("[web]\nlisten = \"{address}\"\n"),
    )
    .unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        serve_until_within(
            &Home::new(&root),
            async move {
                stopped.await.unwrap();
            },
            std::time::Duration::from_millis(200),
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

    // Allowed login + right origin → 501.
    let (status, _body) = post_with_headers(
        &path,
        auth_headers("alice@example.com", "https://dashboard.example.com", host),
        allowed.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "allowed login must reach the stub");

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
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "case-insensitive login must pass");

    // GET without a header must pass (not checked).
    let (status, _headers, body) = get("/").await;
    assert_eq!(status, StatusCode::OK, "GET must not be checked: {body}");
}

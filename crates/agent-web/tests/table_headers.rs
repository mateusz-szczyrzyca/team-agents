//! The header row of every table: its own background colour and a bold font, in both colour schemes.

use std::path::Path;
use std::str::FromStr;

use agent_core::config::AbsolutePath;
use agent_runtime::store::Home;
use agent_web::server::router_with_home;
use axum::http::StatusCode;

/// The result of a test.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Requests `path` from a dashboard on `home` through a real loopback listener.
async fn get(home: &Path, path: &str) -> Result<(StatusCode, String), Box<dyn std::error::Error>> {
    let root = AbsolutePath::from_str(home.to_str().ok_or("temp path is not UTF-8")?)?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let stop = std::sync::Arc::new(tokio::sync::Notify::new());
    let stopped = std::sync::Arc::clone(&stop);
    let server = tokio::spawn(async move {
        axum::serve(listener, router_with_home(Home::new(&root)))
            .with_graceful_shutdown(async move { stopped.notified().await })
            .await
    });
    let response = reqwest::get(format!("http://{address}{path}")).await?;
    let status = response.status();
    let body = response.text().await?;
    stop.notify_one();
    server.await??;
    Ok((status, body))
}

/// The declarations of every rule of `css` whose selector is `selector`, in their order in the file.
fn rules<'a>(css: &'a str, selector: &str) -> Vec<&'a str> {
    let opening = format!("{selector} {{");
    css.match_indices(&opening)
        .map(|(start, _)| {
            let body = css.get(start + opening.len()..).unwrap_or_default();
            body.split('}').next().unwrap_or_default()
        })
        .collect()
}

/// The value of the custom property `name` in `declarations`, without the trailing semicolon.
fn value_of<'a>(declarations: &'a str, name: &str) -> Option<&'a str> {
    let opening = format!("{name}:");
    let start = declarations.find(&opening)? + opening.len();
    let rest = declarations.get(start..)?;
    rest.split(';').next().map(str::trim)
}

#[tokio::test]
async fn header_cells_of_a_table_have_their_own_background_and_a_bold_font() -> TestResult {
    let home = tempfile::tempdir()?;
    let (status, css) = get(home.path(), "/static/app.css").await?;
    assert_eq!(status, StatusCode::OK);
    let header = rules(&css, "thead th");
    let rule = header.first().ok_or("no rule for the header cells of a table")?;
    assert!(rule.contains("background: var(--header-bg);"), "{rule}");
    assert!(rule.contains("font-weight: 700;"), "{rule}");
    Ok(())
}

#[tokio::test]
async fn header_background_differs_from_the_background_and_the_surface_in_both_schemes() -> TestResult {
    let home = tempfile::tempdir()?;
    let (_, css) = get(home.path(), "/static/app.css").await?;
    let roots = rules(&css, ":root");
    assert_eq!(roots.len(), 2, "the light :root and the dark :root");
    for (scheme, declarations) in [("light", roots[0]), ("dark", roots[1])] {
        let header =
            value_of(declarations, "--header-bg").ok_or(format!("--header-bg is not set in the {scheme} scheme"))?;
        let background = value_of(declarations, "--background").ok_or(format!("no --background in {scheme}"))?;
        let surface = value_of(declarations, "--surface").ok_or(format!("no --surface in {scheme}"))?;
        assert_ne!(
            header, background,
            "{scheme}: header background equals the page background"
        );
        assert_ne!(header, surface, "{scheme}: header background equals the surface");
    }
    Ok(())
}

#[tokio::test]
async fn team_now_header_uses_the_header_background_and_a_bold_font() -> TestResult {
    let home = tempfile::tempdir()?;
    let (_, css) = get(home.path(), "/static/app.css").await?;
    let team_now = rules(&css, ".team-now th");
    let rule = team_now
        .first()
        .ok_or("no rule for the headers of the team-now tables")?;
    assert!(rule.contains("background: var(--header-bg);"), "{rule}");
    assert!(!rule.contains("var(--background)"), "{rule}");
    assert!(rule.contains("font-weight: 700;"), "{rule}");
    Ok(())
}

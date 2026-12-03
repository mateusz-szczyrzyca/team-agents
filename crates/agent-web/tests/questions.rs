//! The questions page and its badge through the router of a home: the order, the text, the count and its fragment.

use std::error::Error;
use std::path::Path;
use std::str::FromStr;

use agent_core::config::AbsolutePath;
use agent_runtime::store::Home;
use axum::http::StatusCode;

/// The state of the team pages: a question of task `193002` answered, one of task `193011` open, both teams open.
const FIXTURE: &str = include_str!("fixtures/state-teams.json");

/// The task whose question is open in the fixture.
const OPEN_TASK: &str = "task-20261111-193011-k3x9";
/// The task whose question is answered in the fixture.
const ANSWERED_TASK: &str = "task-20261111-193002-k3x9";

/// A home in a temporary directory whose state names its questions files inside that directory, with the text of each
/// file given by task: `open_text` for [`OPEN_TASK`] and `answered_text` for [`ANSWERED_TASK`].
fn home_with_files(open_text: &str, answered_text: &str) -> Result<tempfile::TempDir, Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let state = FIXTURE.replace("/home/dev/agents-test", &directory.path().display().to_string());
    std::fs::write(directory.path().join("state.json"), state)?;
    for (task, text) in [(OPEN_TASK, open_text), (ANSWERED_TASK, answered_text)] {
        let dir = directory.path().join("tasks").join(task);
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("questions-1.md"), text)?;
    }
    Ok(directory)
}

/// Serves the router of the home in `directory`, requests `path` from it and returns the status and the body of the
/// answer.
async fn get_in(directory: &Path, path: &str) -> Result<(StatusCode, String), Box<dyn Error>> {
    let root = AbsolutePath::from_str(directory.to_str().ok_or("temporary path is not UTF-8")?)?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        axum::serve(listener, agent_web::server::router_with_home(Home::new(&root)))
            .with_graceful_shutdown(async {
                // The test sends the shutdown; a dropped sender ends the server too.
                stopped.await.unwrap_or(());
            })
            .await
    });
    let answer = async {
        let response = reqwest::get(format!("http://{address}{path}")).await?;
        let status = response.status();
        let body = response.text().await?;
        Ok::<_, Box<dyn Error>>((status, body))
    }
    .await;
    stop.send(()).map_err(|()| "the server stopped before the test ended")?;
    server.await??;
    answer
}

#[tokio::test]
async fn the_page_lists_the_unanswered_file_first_and_escapes_its_text() -> Result<(), Box<dyn Error>> {
    let directory = home_with_files("## 1. Split <b>now</b>?\n", "## 1. Done?\n\n**ANSWERED**\n")?;

    let (status, body) = get_in(directory.path(), "/questions").await?;

    assert_eq!(status, StatusCode::OK);
    let open = body.find(OPEN_TASK).ok_or("the open file is not on the page")?;
    let answered = body.find(ANSWERED_TASK).ok_or("the answered file is not on the page")?;
    assert!(open < answered);
    assert_eq!(body.matches("<details open>").count(), 0);
    assert!(body.contains("Split &lt;b&gt;now&lt;/b&gt;?"));
    assert!(!body.contains("Split <b>now</b>?"));
    Ok(())
}

#[tokio::test]
async fn the_badge_fragment_counts_the_unanswered_files() -> Result<(), Box<dyn Error>> {
    let directory = home_with_files("## 1. Split?\n", "## 1. Done?\n\n**ANSWERED**\n")?;

    let (status, body) = get_in(directory.path(), "/fragment/questions-badge").await?;

    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("id=\"questions-badge\""));
    assert!(body.contains("data-count=\"1\""));
    assert!(body.contains(">1</span>"));
    Ok(())
}

#[tokio::test]
async fn the_badge_is_hidden_when_every_file_is_answered() -> Result<(), Box<dyn Error>> {
    let directory = home_with_files("## 1. Split?\n\n**ANSWERED**\n", "## 1. Done?\n\n**ANSWERED**\n")?;

    let (status, body) = get_in(directory.path(), "/fragment/questions-badge").await?;

    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("data-count=\"0\""));
    assert!(body.contains(" hidden"));
    Ok(())
}

#[tokio::test]
async fn the_menu_badge_loads_and_reloads_on_a_state_change() -> Result<(), Box<dyn Error>> {
    let directory = home_with_files("## 1. Split?\n", "## 1. Done?\n\n**ANSWERED**\n")?;

    let (status, body) = get_in(directory.path(), "/questions").await?;

    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("id=\"questions-badge\""));
    assert!(body.contains("hx-get=\"/fragment/questions-badge\""));
    assert!(body.contains("hx-trigger=\"load, sse:state\""));
    Ok(())
}

#[tokio::test]
async fn a_home_without_state_lists_no_questions() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;

    let (status, body) = get_in(directory.path(), "/questions").await?;

    assert_eq!(status, StatusCode::OK);
    assert!(!body.contains("<article"));
    Ok(())
}

#[tokio::test]
async fn parsed_questions_offer_recommended_options_and_closed_source() -> Result<(), Box<dyn Error>> {
    let source = "## 1. Choose <safe>?\n\nSome context.\na) First\nb) Second\n\n**Recommended:** b) — Easier <choice>.\n\n**Verdict:**\n\n## 2. Explain?\n\n**Recommended:** Describe it.\n\n**Verdict:**\n";
    let directory = home_with_files(source, "## 1. Done?\n\n**ANSWERED**\n")?;
    let (status, body) = get_in(directory.path(), "/questions").await?;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains(&format!(
        "<form class=\"answer\" hx-post=\"/answer/{OPEN_TASK}/1\" hx-swap=\"outerHTML\">"
    )));
    assert!(body.contains("<h3>1. Choose &lt;safe&gt;?</h3>"));
    assert!(body.contains("<label><input type=\"radio\" name=\"q1\" value=\"a\">"));
    assert!(body.contains("<label class=\"recommended\"><input type=\"radio\" name=\"q1\" value=\"b\" checked>"));
    assert_eq!(body.matches("<span class=\"badge\">Recommended</span>").count(), 1);
    assert!(body.contains("Easier &lt;choice&gt;."));
    assert!(body.contains("<textarea name=\"text2\" placeholder=\"Own answer (optional)\" rows=\"3\"></textarea>"));
    assert!(!body.contains("name=\"q2\""));
    assert!(body.contains("<button type=\"submit\">Submit answers</button>"));
    assert_eq!(body.matches("<form ").count(), 1);
    assert_eq!(body.matches("<details open>").count(), 0);
    assert!(body.contains("<summary>Questions file</summary><pre>"));
    Ok(())
}

#[tokio::test]
async fn invalid_questions_keep_the_command_hint_and_single_questions_use_singular_button() -> Result<(), Box<dyn Error>>
{
    let directory = home_with_files("not a questions file", "## 1. Your thoughts?\n")?;
    let (status, body) = get_in(directory.path(), "/questions").await?;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains(&format!("Answer it with agent answer {OPEN_TASK}.")));
    assert!(body.contains("<button type=\"submit\">Submit answer</button>"));
    assert_eq!(body.matches("<form ").count(), 1);
    Ok(())
}

#[tokio::test]
async fn a_recommendation_containing_only_the_option_letter_still_selects_it() -> Result<(), Box<dyn Error>> {
    let directory = home_with_files(
        "## 1. Choose?\n\na) First\nb) Second\n\n**Recommended:** b)\n\n**Verdict:**\n",
        "## 1. Done?\n\n**ANSWERED**\n",
    )?;
    let (status, body) = get_in(directory.path(), "/questions").await?;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("value=\"b\" checked>"));
    Ok(())
}

/// The opening tag of the list on the page and in its fragment, with what makes htmx reload it on a state change.
const LIST_TAG: &str = "<section id=\"questions-list\" hx-get=\"/fragment/questions-list\" hx-trigger=\"sse:state\" hx-swap=\"outerHTML\">";

#[tokio::test]
async fn the_questions_list_reloads_itself_on_a_state_change() -> Result<(), Box<dyn Error>> {
    let directory = home_with_files("## 1. Split?\n\n**Verdict:**\n", "## 1. Done?\n\n**ANSWERED**\n")?;

    let (status, body) = get_in(directory.path(), "/questions").await?;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.matches(LIST_TAG).count(), 1);
    Ok(())
}

#[tokio::test]
async fn the_list_fragment_answers_the_list_alone_with_its_reload_attributes() -> Result<(), Box<dyn Error>> {
    let directory = home_with_files("## 1. Split?\n\n**Verdict:**\n", "## 1. Done?\n\n**ANSWERED**\n")?;

    let (status, body) = get_in(directory.path(), "/fragment/questions-list").await?;

    assert_eq!(status, StatusCode::OK);
    assert!(body.starts_with(LIST_TAG), "{body}");
    assert!(body.ends_with("</section>"), "{body}");
    assert!(!body.contains("<html"));
    assert!(!body.contains("<h1>"));
    assert_eq!(body.matches("<article").count(), 2);
    assert_eq!(body.matches("<form ").count(), 1);
    Ok(())
}

#[tokio::test]
async fn the_list_fragment_of_a_home_without_questions_says_so() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;

    let (status, body) = get_in(directory.path(), "/fragment/questions-list").await?;

    assert_eq!(status, StatusCode::OK);
    assert!(body.starts_with(LIST_TAG), "{body}");
    assert!(body.contains("No questions are waiting for the human"));
    Ok(())
}

#[tokio::test]
async fn an_open_answer_form_is_preserved_across_list_reloads() -> Result<(), Box<dyn Error>> {
    let directory = home_with_files("## 1. Split?\n\n**Verdict:**\n", "## 1. Done?\n\n**ANSWERED**\n")?;

    let (_, page) = get_in(directory.path(), "/questions").await?;
    let (_, fragment) = get_in(directory.path(), "/fragment/questions-list").await?;

    let slot = format!("<div id=\"answer-{OPEN_TASK}-1\" hx-preserve=\"true\"><form class=\"answer\"");
    assert_eq!(page.matches(&slot).count(), 1);
    assert_eq!(fragment.matches(&slot).count(), 1);
    assert_eq!(page.matches("hx-preserve").count(), 1);
    Ok(())
}

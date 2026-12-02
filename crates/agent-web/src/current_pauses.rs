//! The pauses that hold runs now, listed on the start page: paused accounts, held accounts and paused tasks.

use agent_core::state::State;
use agent_runtime::store::Home;

use crate::html::{Html, Markup};

/// The section of the start page with the pauses that hold runs now.
/// Stub for the red commit: it always reports that nothing is paused.
pub(crate) async fn block(_home: &Home, _state: &State) -> Markup {
    let mut html = Html::new();
    html.raw("<section id=\"current-pauses\" hx-get=\"/fragment/current-pauses\" hx-trigger=\"sse:state\" hx-swap=\"outerHTML\"><h2>Current pauses</h2><p>Nothing is paused.</p></section>");
    html.finish()
}

//! The lead shifts going on and the ones due within ten minutes, listed on the start page.

use agent_core::state::State;
use agent_runtime::store::Home;

use crate::html::{Html, Markup};

/// The section of the start page with the lead shifts; it lists nothing yet.
pub(crate) async fn block(_home: &Home, _state: &State) -> Markup {
    let mut html = Html::new();
    html.raw("<section id=\"current-shifts\" hx-get=\"/fragment/current-shifts\" hx-trigger=\"sse:tick\" hx-swap=\"outerHTML\"><h2>Current shifts</h2></section>");
    html.finish()
}

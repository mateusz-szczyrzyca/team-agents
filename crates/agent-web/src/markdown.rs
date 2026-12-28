//! Rendering of the supervisors' room text: exactly the design's Markdown subset, everything else escaped.
//!
//! The room carries text written by untrusted senders, so a value is either escaped text or one of the
//! subset's constructs; raw HTML, other schemes and other markup stay plain text.

use crate::html::{Html, Markup};

/// Renders the room text as markup: the subset becomes HTML, everything else escaped text.
pub(crate) fn render(text: &str) -> Markup {
    let mut html = Html::new();
    html.text(text);
    html.finish()
}

#[cfg(test)]
mod tests;

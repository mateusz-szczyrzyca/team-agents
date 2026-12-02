//! Shared HTML rendering for task state and team activity words.

use crate::html::Html;

/// Writes a task state or team activity `word` inside a `<span class="state" data-state-word="...">` element.
pub(crate) fn state_word(html: &mut Html, word: &str) {
    html.raw("<span class=\"state\" data-state-word=\"")
        .attr(word)
        .raw("\">")
        .text(word)
        .raw("</span>");
}

#[cfg(test)]
mod tests;

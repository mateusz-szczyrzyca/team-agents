//! Escaped question forms, option parsing and submitted values shared by the page and POST replies.

use std::collections::HashMap;
use std::num::NonZeroU32;

use agent_core::questions::{Entry, QuestionsFile};

use crate::html::{Html, Markup};

/// Form-encoded fields, retained verbatim when the daemon refuses an answer.
pub(crate) type Fields = HashMap<String, String>;

/// An option starts at the beginning of a line with a lowercase ASCII letter and `) `.
pub(crate) fn option(line: &str) -> Option<(char, &str)> {
    let mut chars = line.chars();
    let letter = chars.next()?;
    if !letter.is_ascii_lowercase() || chars.next()? != ')' || chars.next()? != ' ' {
        return None;
    }
    Some((letter, chars.as_str()))
}

/// The leading option in the recommendation, when there is one.
pub(crate) fn recommended(entry: &Entry) -> Option<char> {
    let mut chars = entry.recommendation()?.chars();
    let letter = chars.next()?;
    (letter.is_ascii_lowercase() && chars.next()? == ')').then_some(letter)
}

/// A form for a parsed file; absent fields choose the recommendation, present fields retain the submission.
pub(crate) fn render(
    task: &str,
    number: NonZeroU32,
    file: &QuestionsFile,
    fields: Option<&Fields>,
    error: Option<&str>,
) -> Markup {
    let mut html = Html::new();
    html.raw("<form class=\"answer\" hx-post=\"/answer/")
        .attr(task)
        .raw("/")
        .attr(&number.to_string())
        .raw("\" hx-swap=\"outerHTML\">");
    for entry in file.entries() {
        question(&mut html, entry, fields);
    }
    if let Some(error) = error {
        html.raw("<p class=\"error\">").text(error).raw("</p>");
    }
    let button = if file.entries().len() == 1 {
        "Submit answer"
    } else {
        "Submit answers"
    };
    html.raw("<button type=\"submit\">")
        .text(button)
        .raw("</button></form>");
    html.finish()
}

/// One question, with option labels escaped independently from the radio values.
fn question(html: &mut Html, entry: &Entry, fields: Option<&Fields>) {
    let number = entry.number();
    let key = format!("q{number}");
    let text_key = format!("text{number}");
    let recommended = recommended(entry);
    let selected = match fields {
        Some(fields) => fields.get(&key).and_then(|value| value.chars().next()),
        None => recommended,
    };
    html.raw("<h3>")
        .text(&format!("{number}. {}", entry.title()))
        .raw("</h3>");
    for line in entry.body().lines() {
        if let Some((letter, label)) = option(line) {
            html.raw(if recommended == Some(letter) {
                "<label class=\"recommended\">"
            } else {
                "<label>"
            })
            .raw("<input type=\"radio\" name=\"")
            .attr(&key)
            .raw("\" value=\"")
            .attr(&letter.to_string())
            .raw("\"");
            if selected == Some(letter) {
                html.raw(" checked");
            }
            html.raw(">").text(&format!("{letter}) {label}"));
            if recommended == Some(letter) {
                html.raw("<span class=\"badge\">Recommended</span>");
            }
            html.raw("</label>");
        } else {
            html.raw("<p>").text(line).raw("</p>");
        }
    }
    if let Some(reason) = entry.recommendation() {
        html.raw("<p>").text(reason).raw("</p>");
    }
    html.raw("<textarea name=\"")
        .attr(&text_key)
        .raw("\" placeholder=\"Own answer (optional)\" rows=\"3\">");
    if let Some(value) = fields.and_then(|fields| fields.get(&text_key)) {
        html.text(value);
    }
    html.raw("</textarea>");
}

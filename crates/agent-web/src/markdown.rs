//! Rendering of the supervisors' room text: exactly the design's Markdown subset, everything else escaped.
//!
//! The room carries text written by untrusted senders, so a value is either escaped text or one of the
//! subset's constructs; raw HTML, other schemes and other markup stay plain text. The subset is fenced
//! code blocks, inline code, `**bold**`, `- ` lists, headings `#`–`###`, and `http`/`https` links. Every
//! span of the text reaches [`Html`] either escaped or wrapped in a construct's tags; the renderer never
//! turns a character of the text into trusted markup on its own.
//!
//! # Panics
//! The offsets of the span helpers below are taken from `find` or from [`str::char_indices`] on the
//! same string and always point at a character boundary inside it, so [`str::split_at`] cannot panic
//! with them.

use crate::html::{Html, Markup};

/// Characters that end a link's address: an address is the run of every other character. A `)` also
/// ends one, so a link stays inside its sentence.
const LINK_STOPS: &[char] = &[' ', '\t', '\n', '`', '"', '\'', '<', '>', ')'];

/// Sentence punctuation that directly after an address is not part of the address.
const TRAILING_PUNCTUATION: &[char] = &['.', ',', ';', ':', '!', '?'];

/// The scheme of an `https` address.
const HTTPS_SCHEME: &str = "https://";

/// The scheme of an `http` address.
const HTTP_SCHEME: &str = "http://";

/// A `http`/`https` address found in a line: where it starts and where it ends inside that line.
#[derive(Debug, PartialEq, Eq)]
struct Address {
    /// Byte offset where the address starts, on a character boundary.
    start: usize,
    /// Byte offset just past the address, again on a character boundary.
    end: usize,
}

/// Renders the room text as markup: the subset becomes HTML, everything else escaped text.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the /supervisor page in a later item of the task is the caller; until it exists, only the tests render"
    )
)]
pub(crate) fn render(text: &str) -> Markup {
    let mut html = Html::new();
    let mut lines = text.lines();
    let mut paragraph = String::new();
    let mut list_open = false;
    while let Some(line) = lines.next() {
        if let Some(fence) = line.strip_prefix("```") {
            close_list(&mut html, &mut list_open);
            close_paragraph(&mut html, paragraph.as_str());
            paragraph.clear();
            render_fence(&mut html, fence, &mut lines);
        } else if let Some((level, rest)) = heading(line) {
            close_list(&mut html, &mut list_open);
            close_paragraph(&mut html, paragraph.as_str());
            paragraph.clear();
            let (open, close): (&str, &str) = match level {
                1 => ("<h1>", "</h1>"),
                2 => ("<h2>", "</h2>"),
                _ => ("<h3>", "</h3>"),
            };
            html.raw(open);
            render_spans(&mut html, rest);
            html.raw(close);
        } else if let Some(item) = line.strip_prefix("- ") {
            close_paragraph(&mut html, paragraph.as_str());
            paragraph.clear();
            if !list_open {
                html.raw("<ul>");
                list_open = true;
            }
            html.raw("<li>");
            render_spans(&mut html, item);
            html.raw("</li>");
        } else if line.is_empty() {
            close_list(&mut html, &mut list_open);
            close_paragraph(&mut html, paragraph.as_str());
            paragraph.clear();
        } else {
            if !paragraph.is_empty() {
                paragraph.push('\n');
            }
            paragraph.push_str(line);
        }
    }
    close_list(&mut html, &mut list_open);
    close_paragraph(&mut html, paragraph.as_str());
    html.finish()
}

/// Ends an open `<ul>` before the next block, if one is open.
fn close_list(html: &mut Html, list_open: &mut bool) {
    if *list_open {
        html.raw("</ul>");
        *list_open = false;
    }
}

/// Renders a fenced code block opened by a line whose run of three backticks carries `fence` after
/// those backticks: everything up to the next fence line, or to the end of the text, is inside, as
/// escaped text only.
fn render_fence<'a>(html: &mut Html, fence: &str, lines: &mut impl Iterator<Item = &'a str>) {
    html.raw("<pre><code>");
    let language = fence.trim_end();
    if !language.is_empty() {
        html.text(language);
        html.raw("\n");
    }
    for rest in lines.by_ref() {
        if rest.starts_with("```") {
            break;
        }
        html.text(rest);
        html.raw("\n");
    }
    html.raw("</code></pre>");
}

/// Heading level and rest of the line: `#` to `###` at the line start, followed by a space.
fn heading(line: &str) -> Option<(u8, &str)> {
    let hashes = line.len() - line.trim_start_matches('#').len();
    let rest = line.trim_start_matches('#');
    let level = u8::try_from(hashes).ok()?;
    if (1..=3).contains(&level) && rest.starts_with(' ') {
        Some((level, rest.trim_start()))
    } else {
        None
    }
}

/// Ends a run of plain lines as a paragraph, unless it is empty.
fn close_paragraph(html: &mut Html, plain: &str) {
    if plain.is_empty() {
        return;
    }
    html.raw("<p>");
    let mut lines = plain.lines();
    if let Some(first) = lines.next() {
        render_spans(html, first);
    }
    for line in lines {
        html.raw("<br>");
        render_spans(html, line);
    }
    html.raw("</p>");
}

/// Renders one line's spans: each `**bold**` payload, then the code spans and addresses of the rest,
/// finally the escaped text between them. Bold does not nest: a second `**` inside a payload stays
/// escaped text in that payload.
fn render_spans(html: &mut Html, mut rest: &str) {
    while let Some((open, close)) = bold_span(rest) {
        let (before, tail) = rest.split_at(open);
        let (_, payload) = tail.split_at(2);
        let (payload, after) = payload.split_at(close - open - 2);
        html.text(before);
        html.raw("<strong>");
        render_leaves(html, payload);
        html.raw("</strong>");
        rest = after;
    }
    render_leaves(html, rest);
}

/// Where a closed `**bold**` payload opens and closes in `line`: the first `**` and the first one
/// after it. `None` when the line has no closed pair.
fn bold_span(line: &str) -> Option<(usize, usize)> {
    let open = line.find("**")?;
    let after = line.split_at(open).1.split_at(2).1;
    let close = open + 2 + after.find("**")?;
    Some((open, close))
}

/// Renders code spans, addresses, and the escaped text between them, until `rest` is spent. The
/// construct that starts first in `rest` is rendered first.
fn render_leaves(html: &mut Html, mut rest: &str) {
    loop {
        let code = find_code_span(rest);
        let address = find_address(rest);
        let code_first = code
            .as_ref()
            .is_some_and(|(open, _)| address.as_ref().is_none_or(|found| *open <= found.start));
        let Some((open, close)) = code.filter(|_| code_first) else {
            let Some(found) = address else {
                html.text(rest);
                break;
            };
            let (before, tail) = rest.split_at(found.start);
            let (address, after) = tail.split_at(found.end - found.start);
            html.text(before);
            anchor(html, address);
            rest = after;
            continue;
        };
        let (before, tail) = rest.split_at(open);
        let (_, payload) = tail.split_at(1);
        let (payload, after) = payload.split_at(close - open - 1);
        html.text(before);
        html.raw("<code>");
        html.text(payload);
        html.raw("</code>");
        rest = after;
    }
}

/// The first inline code span in `rest`: where it opens and where it closes (the first backtick and
/// the first one after it). `None` when there is no closed pair.
fn find_code_span(rest: &str) -> Option<(usize, usize)> {
    let open = rest.find('`')?;
    let after = rest.split_at(open).1.split_at(1).1;
    let close = open + 1 + after.find('`')?;
    Some((open, close))
}

/// The first `http`/`https` address in `rest`, past a boundary: an alphanumeric word or one of `.` `/`
/// `:` around it continues the word it is in, so a scheme inside a word is not an address.
fn find_address(rest: &str) -> Option<Address> {
    let mut previous: Option<char> = None;
    let mut offset = 0usize;
    while offset <= rest.len() {
        let head = rest.split_at(offset).1;
        let scheme = if head.starts_with(HTTPS_SCHEME) {
            Some(HTTPS_SCHEME)
        } else if head.starts_with(HTTP_SCHEME) {
            Some(HTTP_SCHEME)
        } else {
            None
        };
        let boundary = previous
            .is_none_or(|before| !(before.is_alphanumeric() || before == '.' || before == '/' || before == ':'));
        if let (true, Some(scheme)) = (boundary, scheme) {
            let body = head.strip_prefix(scheme)?;
            if let Some(length) = address_length(body, scheme.len()) {
                return Some(Address {
                    start: offset,
                    end: offset + length,
                });
            }
        }
        let Some(character) = head.chars().next() else {
            // The scan is over: offset has reached the end of `rest`.
            break;
        };
        previous = Some(character);
        offset += character.len_utf8();
    }
    None
}

/// The length in bytes of the address that starts at `body` (right after its scheme of `scheme_len`
/// bytes): every character that is not one of [`LINK_STOPS`], then sentence punctuation that directly
/// follows it is not part of the address. `None`, when nothing after the scheme stays.
fn address_length(body: &str, scheme_len: usize) -> Option<usize> {
    let mut end = scheme_len;
    let mut added: Vec<(usize, char)> = Vec::new();
    for character in body.chars() {
        if LINK_STOPS.contains(&character) {
            break;
        }
        added.push((end, character));
        end += character.len_utf8();
    }
    while let Some((start, character)) = added.last().copied() {
        if !TRAILING_PUNCTUATION.contains(&character) {
            break;
        }
        end = start;
        added.pop();
    }
    if end > scheme_len { Some(end) } else { None }
}

/// Appends the anchor of one address: its text is the address itself, escaped in `href` and as text.
fn anchor(html: &mut Html, address: &str) {
    html.raw("<a href=\"");
    html.attr(address);
    html.raw("\" rel=\"noopener noreferrer\">");
    html.text(address);
    html.raw("</a>");
}

#[cfg(test)]
mod tests;

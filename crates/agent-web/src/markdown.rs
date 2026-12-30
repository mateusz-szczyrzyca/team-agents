//! Rendering of the supervisors' room text: exactly the design's Markdown subset, everything else escaped.
//!
//! The room carries text written by untrusted senders, so a value is either escaped text or one of the
//! subset's constructs; raw HTML, other schemes and other markup stay plain text. The subset is fenced
//! code blocks, inline code, `**bold**`, `- ` and `* ` lists, numbered `1. ` lists, headings `#`–`###`, and `http`/`https` links. Every
//! span of the text reaches [`Html`] either escaped or wrapped in a construct's tags; the renderer never
//! turns a character of the text into trusted markup on its own.
//!
//! # Panics
//! The offsets of the span helpers below are taken from `find` or from [`str::char_indices`] on the
//! same string and always point at a character boundary inside it, so [`str::split_at`] cannot panic
//! with them.

use crate::html::{Html, Markup};

/// Characters that end a link's address: an address is the run of every other character. A `)` also
/// ends one, so a link stays inside its sentence; a `*` ends one too, so a bold that follows is
/// still rendered.
const LINK_STOPS: &[char] = &[' ', '\t', '\n', '`', '"', '\'', '<', '>', ')', '*'];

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
pub(crate) fn render(text: &str) -> Markup {
    let mut html = Html::new();
    let mut lines = text.lines();
    let mut paragraph = String::new();
    let mut list_open: Option<List> = None;
    while let Some(line) = lines.next() {
        if line.starts_with("```") {
            close_list(&mut html, &mut list_open);
            close_paragraph(&mut html, paragraph.as_str());
            paragraph.clear();
            render_fence(&mut html, &mut lines);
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
        } else if let Some((kind, item)) = list_item(line) {
            close_paragraph(&mut html, paragraph.as_str());
            paragraph.clear();
            if list_open != Some(kind) {
                close_list(&mut html, &mut list_open);
                html.raw(kind.tags().0);
                list_open = Some(kind);
            }
            html.raw("<li>");
            render_spans(&mut html, item);
            html.raw("</li>");
        } else if line.is_empty() {
            close_list(&mut html, &mut list_open);
            close_paragraph(&mut html, paragraph.as_str());
            paragraph.clear();
        } else {
            // A plain line ends the list before the paragraph that would land inside it.
            close_list(&mut html, &mut list_open);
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

/// The kind of a list: its items start with a bullet or with a number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum List {
    /// `- item` or `* item`: an unordered list.
    Bullets,
    /// `1. item`: a numbered list, numbered by the browser.
    Numbers,
}

impl List {
    /// The opening and the closing tag of the list.
    const fn tags(self) -> (&'static str, &'static str) {
        match self {
            Self::Bullets => ("<ul>", "</ul>"),
            Self::Numbers => ("<ol>", "</ol>"),
        }
    }
}

/// The list kind and the item text of a list line: `- `, `* `, or digits, `.` and a space.
fn list_item(line: &str) -> Option<(List, &str)> {
    if let Some(item) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
        return Some((List::Bullets, item));
    }
    let digits = line.len() - line.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let (number, rest) = line.split_at(digits);
    let item = rest.strip_prefix(". ")?;
    (!number.is_empty()).then_some((List::Numbers, item))
}

/// Ends an open list before the next block, if one is open.
fn close_list(html: &mut Html, list_open: &mut Option<List>) {
    if let Some(kind) = list_open.take() {
        html.raw(kind.tags().1);
    }
}

/// Renders a fenced code block opened by a line of three backticks: everything up to the next fence
/// line, or to the end of the text, is inside, as escaped text only. The fence is opened by the
/// same three-backtick line that reached here, so its remainder after the backticks is dropped:
/// the subset has no language annotation to render.
fn render_fence<'a>(html: &mut Html, lines: &mut impl Iterator<Item = &'a str>) {
    html.raw("<pre><code>");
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

/// Renders one line's spans: the construct that starts first in the text is rendered first, its
/// delimiters are consumed with it, and a code span's payload stays opaque — nothing inside it
/// renders. Bold does not nest: the first `**` after an opener closes it, and a nested `**` inside
/// a payload stays escaped text in it.
fn render_spans(html: &mut Html, rest: &str) {
    let mut rest = rest;
    loop {
        let code = find_code_span(rest);
        let code_open = code.as_ref().map_or(rest.len(), |(open, _)| *open);
        let bold = bold_span(rest, code_open);
        let bold_open = bold.as_ref().map_or(code_open, |(open, _)| *open);
        let address = find_address(rest, bold_open);
        if let Some(found) = address.filter(|found| {
            bold.as_ref().is_none_or(|(open, _)| found.start < *open)
                && code.as_ref().is_none_or(|(open, _)| found.start < *open)
        }) {
            let (before, tail) = rest.split_at(found.start);
            let (address_text, after) = tail.split_at(found.end - found.start);
            html.text(before);
            anchor(html, address_text);
            rest = after;
        } else if let Some((open, close)) = bold {
            let (before, tail) = rest.split_at(open);
            let (_, payload) = tail.split_at(2);
            let (payload, _) = payload.split_at(close - open - 2);
            let (_, after) = rest.split_at(close + 2);
            html.text(before);
            html.raw("<strong>");
            render_leaves(html, payload);
            html.raw("</strong>");
            rest = after;
        } else if let Some((open, close)) = code {
            let (before, tail) = rest.split_at(open);
            let (_, payload) = tail.split_at(1);
            let (payload, _) = payload.split_at(close - open - 1);
            let (_, after) = rest.split_at(close + 1);
            html.text(before);
            html.raw("<code>");
            html.text(payload);
            html.raw("</code>");
            rest = after;
        } else {
            html.text(rest);
            break;
        }
    }
}

/// Where a closed `**bold**` payload opens and closes in `line`: the first `**`, and the first one
/// after it. The opener is searched only before `limit` — a code span that opens earlier keeps its
/// text opaque — while the closer may lie past it, so a bold around a code span still renders.
/// `None` when there is no closed pair.
fn bold_span(line: &str, limit: usize) -> Option<(usize, usize)> {
    let head = line.split_at(limit).0;
    let open = head.find("**")?;
    let after = line.split_at(open).1.split_at(2).1;
    let close = open + 2 + after.find("**")?;
    Some((open, close))
}

/// Renders code spans and addresses of a payload, and the escaped text between them, until `rest`
/// is spent. The construct that starts first is rendered first. Every pass over the line is bounded
/// by the end of the segment between two constructs, so the whole line is searched once in total.
fn render_leaves(html: &mut Html, rest: &str) {
    let mut rest = rest;
    loop {
        let code = find_code_span(rest);
        let code_open = code.as_ref().map_or(rest.len(), |(open, _)| *open);
        let Some(found) = find_address(rest, code_open) else {
            let Some((open, close)) = code else {
                html.text(rest);
                break;
            };
            let (before, tail) = rest.split_at(open);
            let (_, payload) = tail.split_at(1);
            let (payload, _) = payload.split_at(close - open - 1);
            let (_, after) = rest.split_at(close + 1);
            html.text(before);
            html.raw("<code>");
            html.text(payload);
            html.raw("</code>");
            rest = after;
            continue;
        };
        let (before, tail) = rest.split_at(found.start);
        let (address, after) = tail.split_at(found.end - found.start);
        html.text(before);
        anchor(html, address);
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

/// The first `http`/`https` address in `rest`, past a boundary, before `limit`: an alphanumeric word
/// or one of `.` `/` `:` around it continues the word it is in, so a scheme inside a word is not an
/// address. The scan runs only up to `limit` — the start of a earlier construct — and every segment
/// of a line is scanned once in total. An address wrapped by a labelled link or an image
/// (`[text](address)`, `![text](address)`) is skipped: those forms are not in the subset, so the
/// address stays part of their escaped text.
fn find_address(rest: &str, limit: usize) -> Option<Address> {
    let mut previous: Option<char> = None;
    let mut offset = 0usize;
    while offset <= limit {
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
        if let (true, Some(scheme)) = (boundary, scheme)
            && let Some(body) = head.strip_prefix(scheme)
            && let Some(length) = address_length(body, scheme.len())
            && !rest.split_at(offset).0.ends_with("](")
        {
            return Some(Address {
                start: offset,
                end: offset + length,
            });
        }
        if offset == limit {
            break;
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

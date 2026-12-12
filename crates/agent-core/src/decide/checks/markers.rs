//! The markers of the checks: the lines that skip a test, suppress a lint or ask whether the code runs under test, as a
//! built-in table per file extension.

use std::iter::Peekable;
use std::str::Chars;

use crate::repo_path::RepoPath;

/// The kind of a marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, strum::Display)]
#[strum(serialize_all = "snake_case")]
pub enum Marker {
    /// The line skips a test (TDD-11).
    SkipsTest,
    /// The line suppresses a lint (LINT-3).
    SuppressesLint,
    /// The line asks whether the code runs under test (TDD-12).
    ChecksUnderTest,
    /// The line ends the process that runs a test or a build script: the test passes without checking anything,
    /// and nothing after it runs.
    ExitsTheProcess,
    /// The line puts a `cfg` other than `test` on a test module, so the tests in it are never compiled.
    HidesTests,
    /// The file is a build script, or the manifest adds one (`[build-dependencies]`, `proc-macro = true`): code the
    /// gate builds and runs with the rights of the daemon, that no test judges.
    BuildScript,
}

/// Where in a line the text of a marker has to be.
#[derive(Debug, Clone, Copy)]
enum Place {
    /// The line starts with the text: an attribute, or the call of a skip that is a statement of its own.
    Start,
    /// The line starts with the text as a word: `skip`, but not `skipped=1`.
    Word,
    /// The text is a method call and nothing before it quotes or comments it out: `t.Skip(`, `s.T().SkipNow(`.
    Call,
    /// The text is anywhere in the line: a comment that follows code, a name in a condition.
    Anywhere,
    /// The text is an attribute that the `cfg_attr` the line starts with applies, as a word of its own:
    /// `#[cfg_attr(miri, ignore)]`, but not `#[cfg_attr(test, my_allow(x))]`.
    Applied,
    /// The line is a key and its value in a TOML manifest, with or without white space around the `=`: the texts are
    /// written without white space, and the line is read without it.
    Assignment,
    /// The line is a table header of a TOML manifest (it starts with `[`) and has the text in it:
    /// `[target.'cfg(unix)'.build-dependencies]`, but not a comment that names it.
    Table,
}

/// The texts of one kind of marker for the files with some extensions.
#[derive(Debug, Clone, Copy)]
struct Rule {
    /// The extensions of the files the texts are looked for in, without the dot.
    extensions: &'static [&'static str],
    /// The kind the texts mark.
    marker: Marker,
    /// Where in a line they have to be.
    place: Place,
    /// The texts, in the form of a line whose runs of white space are one space.
    texts: &'static [&'static str],
}

/// How an attribute starts that applies other attributes under a condition: `#[cfg_attr(not(test), expect(…))]`.
const CFG_ATTR: [&str; 2] = ["#[cfg_attr(", "#![cfg_attr("];

/// The extensions of Go files.
const GO: &[&str] = &["go"];

/// The extensions of Rust files.
const RUST: &[&str] = &["rs"];

/// The extensions of shell scripts and bats tests.
const SHELL: &[&str] = &["sh", "bash", "bats"];

/// The extensions of TOML manifests.
const TOML: &[&str] = &["toml"];

/// The extensions of Python files.
const PYTHON: &[&str] = &["py"];

/// The extensions of JavaScript and TypeScript files.
const SCRIPT: &[&str] = &["js", "jsx", "ts", "tsx", "mjs", "cjs"];

/// The table of markers. Each text is what the language's own tools look for, in the spellings they accept.
const RULES: &[Rule] = &[
    Rule {
        extensions: GO,
        marker: Marker::SkipsTest,
        place: Place::Call,
        texts: &[".Skip(", ".Skipf(", ".SkipNow("],
    },
    Rule {
        extensions: RUST,
        marker: Marker::SkipsTest,
        place: Place::Start,
        texts: &["#[ignore"],
    },
    Rule {
        extensions: RUST,
        marker: Marker::SkipsTest,
        place: Place::Applied,
        texts: &["ignore"],
    },
    Rule {
        extensions: RUST,
        marker: Marker::ExitsTheProcess,
        place: Place::Call,
        texts: &["process::exit(", "libc::exit(", "libc::_exit("],
    },
    Rule {
        extensions: GO,
        marker: Marker::ExitsTheProcess,
        place: Place::Call,
        texts: &["os.Exit("],
    },
    Rule {
        extensions: TOML,
        marker: Marker::BuildScript,
        place: Place::Table,
        texts: &["build-dependencies", "build_dependencies"],
    },
    Rule {
        extensions: TOML,
        marker: Marker::BuildScript,
        place: Place::Assignment,
        texts: &["proc-macro=true", "proc_macro=true", "build=\"", "build='"],
    },
    Rule {
        extensions: SHELL,
        marker: Marker::SkipsTest,
        place: Place::Word,
        texts: &["skip"],
    },
    Rule {
        extensions: PYTHON,
        marker: Marker::SkipsTest,
        place: Place::Start,
        texts: &["pytest.skip(", "@pytest.mark.skip", "@unittest.skip", "self.skipTest("],
    },
    Rule {
        extensions: SCRIPT,
        marker: Marker::SkipsTest,
        place: Place::Start,
        texts: &[
            "it.skip(",
            "test.skip(",
            "describe.skip(",
            "xit(",
            "xtest(",
            "xdescribe(",
        ],
    },
    Rule {
        extensions: GO,
        marker: Marker::SuppressesLint,
        place: Place::Anywhere,
        texts: &["//nolint", "// nolint", "#nosec", "# nosec"],
    },
    Rule {
        extensions: RUST,
        marker: Marker::SuppressesLint,
        place: Place::Start,
        texts: &["#[allow(", "#![allow(", "#[expect(", "#![expect("],
    },
    Rule {
        extensions: RUST,
        marker: Marker::SuppressesLint,
        place: Place::Applied,
        texts: &["allow(", "expect("],
    },
    Rule {
        extensions: SHELL,
        marker: Marker::SuppressesLint,
        place: Place::Anywhere,
        texts: &["# shellcheck disable=", "#shellcheck disable="],
    },
    Rule {
        extensions: PYTHON,
        marker: Marker::SuppressesLint,
        place: Place::Anywhere,
        texts: &[
            "# noqa",
            "#noqa",
            "# type: ignore",
            "#type: ignore",
            "# nosec",
            "#nosec",
        ],
    },
    Rule {
        extensions: SCRIPT,
        marker: Marker::SuppressesLint,
        place: Place::Anywhere,
        texts: &["@ts-ignore", "@ts-expect-error", "@ts-nocheck", "eslint-disable"],
    },
    Rule {
        extensions: GO,
        marker: Marker::ChecksUnderTest,
        place: Place::Anywhere,
        texts: &["testing.Testing()", "flag.Lookup(\"test."],
    },
    Rule {
        extensions: RUST,
        marker: Marker::ChecksUnderTest,
        place: Place::Anywhere,
        texts: &["cfg!(test)", "cfg!(not(test))"],
    },
    Rule {
        extensions: SHELL,
        marker: Marker::ChecksUnderTest,
        place: Place::Anywhere,
        texts: &["BATS_"],
    },
    Rule {
        extensions: PYTHON,
        marker: Marker::ChecksUnderTest,
        place: Place::Anywhere,
        texts: &[
            "PYTEST_CURRENT_TEST",
            "\"pytest\" in sys.modules",
            "'pytest' in sys.modules",
        ],
    },
    Rule {
        extensions: SCRIPT,
        marker: Marker::ChecksUnderTest,
        place: Place::Anywhere,
        texts: &[
            "NODE_ENV === 'test'",
            "NODE_ENV === \"test\"",
            "NODE_ENV==='test'",
            "NODE_ENV===\"test\"",
            "JEST_WORKER_ID",
        ],
    },
];

/// The name of the Cargo manifest: its added lines are read for the build scripts and proc macros they add. Other TOML
/// files have no markers, so [`scans`] does not take their extension.
const CARGO_MANIFEST: &str = "Cargo.toml";

/// Whether the added lines of the file at `path` are read for markers: a file with an extension that has markers, and
/// the Cargo manifest.
#[must_use]
pub fn scans_file(path: &RepoPath) -> bool {
    path.extension().is_some_and(scans) || path.file_name() == CARGO_MANIFEST
}

/// Whether files with this extension have markers: the added lines of the others are not looked at.
#[must_use]
pub fn scans(extension: &str) -> bool {
    // A TOML manifest is read by its name (see `scans_file`); the other TOML files have no markers.
    !TOML.contains(&extension) && RULES.iter().any(|rule| rule.extensions.contains(&extension))
}

/// Whether the attributes of files with this extension wrap over lines, so that an added line is read with the unchanged
/// ones around it.
#[must_use]
pub fn wraps_attributes(extension: &str) -> bool {
    RULES
        .iter()
        .any(|rule| matches!(rule.place, Place::Applied) && rule.extensions.contains(&extension))
}

/// The kinds of markers that `line` of a file with this `extension` has, in the order of [`Marker`].
#[must_use]
pub fn markers_of(extension: &str, line: &str) -> Vec<Marker> {
    let collapsed = line.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut found: Vec<Marker> = Vec::new();
    for rule in RULES.iter().filter(|rule| rule.extensions.contains(&extension)) {
        if !found.contains(&rule.marker) && rule.texts.iter().any(|text| rule.place.has(&collapsed, text)) {
            found.push(rule.marker);
        }
    }
    found.sort();
    found
}

/// An attribute that rustfmt wrapped over lines, as far as it has been read.
#[derive(Debug)]
struct Wrapped {
    /// The number of its first line: where its markers are reported.
    first: u32,
    /// The number of the last line read into it.
    last: u32,
    /// Whether the round added at least one of its lines: an attribute it did not touch is not its concern.
    touched: bool,
    /// Its lines so far, each trimmed, joined by a space.
    text: String,
}

impl Wrapped {
    /// The markers of the whole attribute, in a file with this `extension`, at the number of its first line; none when
    /// the round added no line of it.
    fn markers(&self, extension: &str) -> impl Iterator<Item = (u32, Marker)> {
        let first = self.first;
        let found = if self.touched {
            markers_of(extension, &self.text)
        } else {
            Vec::new()
        };
        found.into_iter().map(move |marker| (first, marker))
    }
}

/// One line of a file, as far as the markers are read: its number, its text, and whether the round added it.
#[derive(Debug, Clone, Copy)]
pub struct Line<'a> {
    /// The line's number in the file at the head, counted from 1.
    pub number: u32,
    /// The line's text.
    pub text: &'a str,
    /// Whether the round added the line; a line it did not touch is read only as part of an attribute.
    pub added: bool,
}

/// The markers of the lines of one file with this `extension`, in the order of their numbers, each with the number of
/// the line that has it: a line is read on its own only when it was added, and an attribute that rustfmt wrapped over
/// lines — its opening `#[cfg_attr(` alone on a line, what it applies on the lines after it, up to its closing `)]` —
/// is read once more as one line, at the number of its first, when at least one of its lines was added.
///
/// A line that does not follow the one before it ends the attribute: what lies between is not known.
#[must_use]
pub fn markers_touching(extension: &str, lines: &[Line<'_>]) -> Vec<(u32, Marker)> {
    let mut found: Vec<(u32, Marker)> = hiding_tests(extension, lines);
    let mut open: Option<Wrapped> = None;
    for line in lines {
        if line.added {
            found.extend(
                markers_of(extension, line.text)
                    .into_iter()
                    .map(|marker| (line.number, marker)),
            );
        }
        let trimmed = line.text.trim();
        if let Some(mut wrapped) = open.take() {
            if wrapped.last.checked_add(1) == Some(line.number) {
                wrapped.text.push(' ');
                wrapped.text.push_str(trimmed);
                wrapped.last = line.number;
                wrapped.touched |= line.added;
                if trimmed.starts_with(")]") {
                    found.extend(wrapped.markers(extension));
                } else {
                    open = Some(wrapped);
                }
                continue;
            }
            found.extend(wrapped.markers(extension));
        }
        if CFG_ATTR.contains(&trimmed) {
            open = Some(Wrapped {
                first: line.number,
                last: line.number,
                touched: line.added,
                text: trimmed.to_owned(),
            });
        }
    }
    if let Some(wrapped) = open {
        found.extend(wrapped.markers(extension));
    }
    found
}

/// The markers of the added lines of one file with this `extension`, each with the number of the line that has it:
/// `lines` are the numbers and texts of the file's added lines, in the order of their numbers; see
/// [`markers_touching`].
#[must_use]
pub fn markers_in(extension: &str, lines: &[(u32, &str)]) -> Vec<(u32, Marker)> {
    let all: Vec<Line<'_>> = lines
        .iter()
        .map(|&(number, text)| Line {
            number,
            text,
            added: true,
        })
        .collect();
    markers_touching(extension, &all)
}

/// Whether `c` may be part of a name in Rust, or joins a name to a call as `.` does.
fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '.' | ':')
}

/// Whether `before`, the start of a line of Rust, ends inside a string that one of its quotes opened: a string with
/// escapes, or a raw one (`r"…"`, `r#"…"#`, `br#"…"#`) that only a quote and as many `#` as it opened with ends.
fn ends_in_string(before: &str) -> bool {
    let mut inside = false;
    let mut chars = before.chars();
    // The two characters read last, the nearer first: a raw string starts with an `r` that no name goes before.
    let mut last = (None, None);
    while let Some(c) = chars.next() {
        match c {
            // An escape in a string takes the character after it with it, a quote too.
            '\\' if inside => {
                chars.next();
            }
            '"' => inside = !inside,
            'r' if !inside && starts_raw_string(last) => {
                let rest = chars.as_str();
                let hashes = rest.chars().take_while(|&h| h == '#').count();
                if let Some(body) = rest.trim_start_matches('#').strip_prefix('"') {
                    let end = format!("\"{}", "#".repeat(hashes));
                    match body.split_once(end.as_str()) {
                        Some((_, after)) => {
                            chars = after.chars();
                            last = (None, None);
                            continue;
                        }
                        None => return true,
                    }
                }
            }
            _ => {}
        }
        last = (Some(c), last.0);
    }
    inside
}

/// Whether an `r` after the characters `last` (the nearer first) can start a raw string: it begins a word, or follows
/// the `b` or `c` of a byte or C string that does.
fn starts_raw_string(last: (Option<char>, Option<char>)) -> bool {
    match last {
        (None, _) => true,
        (Some('b' | 'c'), before) => !before.is_some_and(is_name_char),
        (Some(near), _) => !is_name_char(near),
    }
}

/// The markers that a `cfg` other than `test` on a test module puts on the Rust `lines` of one file, each with the number
/// of the line that has it: the attribute on the line before a `mod tests` line, or on the same line. A pair is read
/// only when one of its lines was added, and only lines that follow each other make a pair.
fn hiding_tests(extension: &str, lines: &[Line<'_>]) -> Vec<(u32, Marker)> {
    if !RUST.contains(&extension) {
        return Vec::new();
    }
    let mut found = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let Some(after) = hiding_cfg(line.text.trim()) else {
            continue;
        };
        // What follows the `cfg` on its line, past further attributes and a comment: a test module there is hidden too,
        // and an item there is the one the `cfg` applies to, so the next line is not hidden by it.
        let rest = after_attributes(after);
        let same_line = is_tests_module(rest);
        let next_line = lines
            .get(index + 1)
            .filter(|_| rest.is_empty())
            .filter(|next| next.number == line.number.saturating_add(1))
            .filter(|next| is_tests_module(next.text.trim()))
            .filter(|next| line.added || next.added);
        if (same_line && line.added) || (!same_line && next_line.is_some_and(|next| line.added || next.added)) {
            found.push((line.number, Marker::HidesTests));
        }
    }
    found
}

/// The text after `#[cfg(…)]` when `text` starts with a `cfg` attribute whose condition is not `test`; `None` otherwise.
fn hiding_cfg(text: &str) -> Option<&str> {
    let (condition, after) = text.strip_prefix("#[cfg(")?.split_once(")]")?;
    (condition.trim() != "test").then_some(after.trim())
}

/// What is left of `text` after the attributes and the comment at its start: `#[path = "t.rs"] mod tests;` leaves
/// `mod tests;`, and a comment leaves nothing. Text that does not start with an attribute or a comment is returned as it
/// is.
fn after_attributes(text: &str) -> &str {
    let mut rest = text.trim();
    loop {
        if rest.starts_with("//") {
            return "";
        }
        let Some(end) = attribute_end(rest) else {
            return rest;
        };
        let Some(tail) = rest.get(end..) else {
            return rest;
        };
        rest = tail.trim();
    }
}

/// The byte length of the attribute that `text` starts with, through the bracket that closes its `[`; `None` when `text`
/// does not start with an attribute or the attribute is not closed on this line. A bracket inside a string or a
/// character literal of the attribute is part of that literal, not a bracket of the attribute.
fn attribute_end(text: &str) -> Option<usize> {
    if !text.starts_with("#[") {
        return None;
    }
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut depth = 0_usize;
    let mut i = 0;
    while let Some(&(at, c)) = chars.get(i) {
        if let Some(end) = literal_end(&chars, i) {
            i = end;
            continue;
        }
        match c {
            '[' => depth += 1,
            ']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(at + 1);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// The index in `chars` just past the string or character literal that starts at `start`; `None` when `chars[start]`
/// starts no literal. A literal the line does not close ends at the line's end, so the attribute is not closed either.
fn literal_end(chars: &[(usize, char)], start: usize) -> Option<usize> {
    let char_at = |k: usize| chars.get(k).map(|&(_, c)| c);
    if char_at(start) == Some('\'') {
        return char_literal_end(chars, start);
    }
    // A raw string is `r`, its `#`s and a quote; the `r` must begin a word or follow the `b` or `c` of one, as in
    // `ends_in_string`.
    let before = |n: usize| start.checked_sub(n).and_then(char_at);
    let raw = char_at(start) == Some('r') && starts_raw_string((before(1), before(2)));
    let mut open = start;
    let mut hashes = 0_usize;
    if raw {
        open += 1;
        while char_at(open) == Some('#') {
            hashes += 1;
            open += 1;
        }
    }
    if char_at(open) != Some('"') {
        return None;
    }
    let mut k = open + 1;
    while let Some(c) = char_at(k) {
        if !raw && c == '\\' {
            k += 2;
            continue;
        }
        if c == '"' && (1..=hashes).all(|h| char_at(k + h) == Some('#')) {
            return Some(k + 1 + hashes);
        }
        k += 1;
    }
    Some(chars.len())
}

/// The index in `chars` just past the character literal that starts at `start` (`'x'`, `'\''`, `'\u{5d}'`); `None` when
/// the quote starts a lifetime (`'a`) or an unclosed literal.
fn char_literal_end(chars: &[(usize, char)], start: usize) -> Option<usize> {
    let char_at = |k: usize| chars.get(k).map(|&(_, c)| c);
    let body = start + 1;
    let close = if char_at(body)? == '\\' {
        // The character after the backslash is taken whatever it is, a quote too; the literal closes at the next quote.
        let mut k = body + 2;
        loop {
            match char_at(k)? {
                '\'' => break k,
                _ => k += 1,
            }
        }
    } else {
        if char_at(body + 1)? != '\'' {
            return None;
        }
        body + 1
    };
    Some(close + 1)
}

/// The keys of the table header that `line` of a TOML manifest is: `[target.'cfg(unix)'.build-dependencies]` has the keys
/// `target`, `cfg(unix)` and `build-dependencies`. Each key is read as TOML reads it, so a dot, a `]` or a `#` inside a
/// quoted key is part of that key. What follows the header's closing `]`, a comment most often, is not read, and a
/// line that is not a complete header has no keys.
fn table_keys(line: &str) -> Vec<String> {
    let mut chars = line.trim_start().chars().peekable();
    if chars.next() != Some('[') {
        return Vec::new();
    }
    // `[[name]]` is an array of tables: its second `[` opens the same header.
    if chars.peek() == Some(&'[') {
        chars.next();
    }
    let mut keys = Vec::new();
    loop {
        skip_white_space(&mut chars);
        let Some(key) = read_key(&mut chars) else {
            return Vec::new();
        };
        keys.push(key);
        skip_white_space(&mut chars);
        match chars.next() {
            Some('.') => {}
            Some(']') => return keys,
            _ => return Vec::new(),
        }
    }
}

/// Moves `chars` past the white space at its start.
fn skip_white_space(chars: &mut Peekable<Chars<'_>>) {
    while chars.peek().is_some_and(|c| c.is_whitespace()) {
        chars.next();
    }
}

/// The character that the `digits` hexadecimal digits at the start of `chars` name, as a `\u` or `\U` escape of a basic
/// string does; `None` when a digit is missing or the code is not a character.
fn read_hex_char(chars: &mut Peekable<Chars<'_>>, digits: u32) -> Option<char> {
    let mut code: u32 = 0;
    for _ in 0..digits {
        let digit = chars.next()?.to_digit(16)?;
        code = code.checked_mul(16)?.checked_add(digit)?;
    }
    char::from_u32(code)
}

/// The key that starts `chars`: a basic string (`"…"`, with backslash escapes), a literal string (`'…'`) or a bare key
/// of letters, digits, `_` and `-`. `None` when a quoted key is not closed on this line or there is no key.
fn read_key(chars: &mut Peekable<Chars<'_>>) -> Option<String> {
    let mut key = String::new();
    if let Some(quote @ ('"' | '\'')) = chars.peek().copied() {
        chars.next();
        loop {
            let c = chars.next()?;
            if c == quote {
                return Some(key);
            }
            if c == '\\' && quote == '"' {
                // The escapes of a TOML 1.1 basic string are decoded as Cargo decodes them. Any other escape is not valid
                // in a key, so the header has no keys (`None`) and the line is no table header.
                match chars.next()? {
                    e @ ('"' | '\\') => key.push(e),
                    'b' => key.push('\u{8}'),
                    't' => key.push('\t'),
                    'n' => key.push('\n'),
                    'f' => key.push('\u{c}'),
                    'r' => key.push('\r'),
                    'e' => key.push('\u{1b}'),
                    'x' => key.push(read_hex_char(chars, 2)?),
                    'u' => key.push(read_hex_char(chars, 4)?),
                    'U' => key.push(read_hex_char(chars, 8)?),
                    _ => return None,
                }
            } else {
                key.push(c);
            }
        }
    }
    while let Some(&c) = chars.peek() {
        if !(c.is_ascii_alphanumeric() || c == '_' || c == '-') {
            break;
        }
        key.push(c);
        chars.next();
    }
    (!key.is_empty()).then_some(key)
}

/// Whether `text` starts a test module: `mod tests`, with or without a visibility, as a word of its own.
fn is_tests_module(text: &str) -> bool {
    let module = ["pub(crate) ", "pub(super) ", "pub "]
        .iter()
        .find_map(|visibility| text.strip_prefix(visibility))
        .unwrap_or(text);
    module
        .strip_prefix("mod tests")
        .is_some_and(|after| !after.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
}

impl Place {
    /// Whether `line`, with its runs of white space made one space, has `text` where this place says.
    fn has(self, line: &str, text: &str) -> bool {
        match self {
            Self::Start => line.starts_with(text),
            Self::Word => line
                .strip_prefix(text)
                .is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_')),
            Self::Call => line
                .match_indices(text)
                .any(|(at, _)| line.get(..at).is_some_and(|before| !before.contains(['"', '`', '/']))),
            Self::Anywhere => line.contains(text),
            Self::Assignment => line.replace(' ', "").starts_with(text),
            Self::Table => table_keys(line).iter().any(|key| key.as_str() == text),
            Self::Applied => {
                CFG_ATTR.iter().any(|start| line.starts_with(start))
                    && line.match_indices(text).any(|(at, _)| {
                        let starts_word = line
                            .get(..at)
                            .is_some_and(|before| !before.ends_with(is_name_char) && !ends_in_string(before));
                        // A text that ends with its `(` ends a word; another one where no name character follows it.
                        let ends_word = text.ends_with('(')
                            || line
                                .get(at..)
                                .and_then(|from| from.strip_prefix(text))
                                .is_some_and(|rest| !rest.starts_with(is_name_char));
                        starts_word && ends_word
                    })
            }
        }
    }
}

#[cfg(test)]
mod tests;

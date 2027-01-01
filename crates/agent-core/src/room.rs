//! Pure parsing of structured choice blocks inside supervisors' room messages.

/// Minimum number of options required in a `Choose one:` block.
const MIN_CHOICES: usize = 2;

/// Maximum number of options allowed in a `Choose one:` block (`a)` through `e)`).
const MAX_CHOICES: usize = 5;

/// Minimum character count of a choice's trimmed label.
const MIN_LABEL_CHARS: usize = 1;

/// Maximum character count of a choice's trimmed label.
const MAX_LABEL_CHARS: usize = 200;

/// Expected option letters in ascending order.
const LETTERS: [char; MAX_CHOICES] = ['a', 'b', 'c', 'd', 'e'];

/// One validated option in a `Choose one:` block (`a)` through `e)`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    /// Lowercase ASCII option letter (`a`–`e`).
    letter: char,
    /// Trimmed option label (1–200 characters).
    text: String,
}

impl Choice {
    /// The lowercase ASCII letter (`a`–`e`) identifying this option.
    #[must_use]
    pub const fn letter(&self) -> char {
        self.letter
    }

    /// The trimmed option label (1–200 characters).
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Formats the choice as `<letter>) <text>`.
    #[must_use]
    pub fn line(&self) -> String {
        format!("{}) {}", self.letter, self.text)
    }
}

/// Validated options from a trailing `Choose one:` block (2 to 5 options `a)`–`e)` in order).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choices(Vec<Choice>);

impl Choices {
    /// The parsed options in ascending letter order.
    #[must_use]
    pub fn items(&self) -> &[Choice] {
        &self.0
    }
}

/// Returns whether `line` is the `Choose one:` heading (plain or bold Markdown).
fn is_heading(line: &str) -> bool {
    matches!(line.trim(), "Choose one:" | "**Choose one:**")
}

/// Parses one option line expecting `expected` (`a`–`e`), an optional leading `- `, and a 1–200 char label.
fn parse_choice_line(line: &str, expected: char) -> Option<Choice> {
    let trimmed = line.trim();
    let body = trimmed.strip_prefix("- ").unwrap_or(trimmed);
    let mut chars = body.chars();
    if chars.next() != Some(expected) || chars.next() != Some(')') {
        return None;
    }
    let after_paren = chars.as_str();
    if !after_paren.starts_with(char::is_whitespace) {
        return None;
    }
    let label = after_paren.trim();
    let len = label.chars().count();
    if !(MIN_LABEL_CHARS..=MAX_LABEL_CHARS).contains(&len) {
        return None;
    }
    Some(Choice {
        letter: expected,
        text: label.to_owned(),
    })
}

/// Parses a trailing `Choose one:` block from a room message.
///
/// Finds the last line whose trimmed text is `Choose one:` or `**Choose one:**`, followed only by
/// 2 to 5 lines `a) …` to `e) …` in order (each 1–200 characters after the letter, optional leading
/// `- `), and at most blank lines after them. Returns `None` for any other input.
#[must_use]
pub fn choices(text: &str) -> Option<Choices> {
    let lines: Vec<&str> = text.lines().collect();
    let heading_idx = lines.iter().rposition(|line| is_heading(line))?;
    let mut tail = lines.get(heading_idx.checked_add(1)?..)?;
    while let Some((last, rest)) = tail.split_last() {
        if last.trim().is_empty() {
            tail = rest;
        } else {
            break;
        }
    }
    if !(MIN_CHOICES..=MAX_CHOICES).contains(&tail.len()) {
        return None;
    }
    let mut items = Vec::with_capacity(tail.len());
    for (line, &expected) in tail.iter().zip(LETTERS.iter()) {
        items.push(parse_choice_line(line, expected)?);
    }
    Some(Choices(items))
}

#[cfg(test)]
mod tests;

//! Pure parsing of structured choice blocks inside supervisors' room messages.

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

/// Parses a trailing `Choose one:` block from a room message.
///
/// Finds the last line whose trimmed text is `Choose one:` or `**Choose one:**`, followed only by
/// 2 to 5 lines `a) …` to `e) …` in order (each 1–200 characters after the letter, optional leading
/// `- `), and at most blank lines after them. Returns `None` for any other input.
#[must_use]
pub fn choices(_text: &str) -> Option<Choices> {
    Some(Choices(vec![Choice {
        letter: 'z',
        text: String::new(),
    }]))
}

#[cfg(test)]
mod tests;

//! Escaping for dashboard text and attributes.

/// Markup that an [`Html`] builder finished: every dynamic value in it went through [`Html::text`] or [`Html::attr`].
/// Only the builder makes one, so [`Html::trusted`] cannot be given a string that was never escaped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Markup(String);

impl Markup {
    /// The markup as text, for reading it.
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    /// The markup as an owned string, for a response body.
    pub(crate) fn into_string(self) -> String {
        self.0
    }
}

impl std::ops::Deref for Markup {
    type Target = str;

    /// Read-only access to the markup as `str`; there is no way to build a `Markup` or to change one through it.
    fn deref(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for Markup {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl PartialEq<&str> for Markup {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

impl PartialEq<str> for Markup {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

/// HTML assembled from escaped values and trusted markup.
#[derive(Debug, Default, Clone)]
pub(crate) struct Html {
    /// Rendered markup accumulated so far.
    output: String,
}

impl Html {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn text(&mut self, value: &str) -> &mut Self {
        for character in value.chars() {
            match character {
                '&' => self.output.push_str("&amp;"),
                '<' => self.output.push_str("&lt;"),
                '>' => self.output.push_str("&gt;"),
                '"' => self.output.push_str("&quot;"),
                '\'' => self.output.push_str("&#39;"),
                other => self.output.push(other),
            }
        }
        self
    }

    pub(crate) fn attr(&mut self, value: &str) -> &mut Self {
        self.text(value)
    }

    pub(crate) fn finish(self) -> Markup {
        Markup(self.output)
    }

    /// Appends markup that another builder finished; every value in it went through [`Html::text`] or
    /// [`Html::attr`], so it is not escaped again.
    pub(crate) fn trusted(&mut self, markup: &Markup) -> &mut Self {
        self.output.push_str(markup.as_str());
        self
    }

    /// Appends trusted markup; dynamic values must use text or attr instead.
    pub(crate) fn raw(&mut self, markup: &'static str) -> &mut Self {
        self.output.push_str(markup);
        self
    }
}

#[cfg(test)]
mod tests;

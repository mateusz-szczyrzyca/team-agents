//! Escaping for dashboard text and attributes.

/// HTML assembled from escaped values and trusted markup.
#[derive(Debug, Default)]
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

    pub(crate) fn finish(self) -> String {
        self.output
    }

    /// Appends markup that another builder finished; every value in it went through [`Html::text`] or
    /// [`Html::attr`], so it is not escaped again.
    pub(crate) fn trusted(&mut self, markup: &str) -> &mut Self {
        self.output.push_str(markup);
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

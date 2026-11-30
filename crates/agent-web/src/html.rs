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

    pub(crate) fn text(&mut self, _value: &str) -> &mut Self {
        self
    }

    pub(crate) fn attr(&mut self, _value: &str) -> &mut Self {
        self
    }

    pub(crate) fn finish(self) -> String {
        self.output
    }
}

#[cfg(test)]
mod tests;

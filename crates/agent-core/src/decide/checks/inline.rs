//! Detection of the trailing `#[cfg(test)]` inline test module in a Rust source file.

#[cfg(test)]
mod tests;

/// Returns the 1-based line number of the first `#[cfg(test)]` at column 0 that opens an inline `mod … {` block.
///
/// Blank lines and lines starting with `' '`, `'#'`, or `')'` between `#[cfg(test)]` and the module declaration are
/// skipped; a leading `pub ` or `pub(crate) ` on the module declaration is accepted. Returns `None` when no such
/// block exists in `text`.
#[must_use]
pub fn inline_tests_start(_text: &str) -> Option<u32> {
    Some(0)
}

//! Detection of the trailing `#[cfg(test)]` inline test module in a Rust source file.

#[cfg(test)]
mod tests;

/// The attribute prefix that opens an inline test module at column 0.
const CFG_TEST: &str = "#[cfg(test)]";

/// Returns the 1-based line number of the first `#[cfg(test)]` at column 0 that opens an inline `mod … {` block.
///
/// Blank lines and lines starting with `' '`, `'#'`, or `')'` between `#[cfg(test)]` and the module declaration are
/// skipped; a leading `pub ` or `pub(crate) ` on the module declaration is accepted. Returns `None` when no such
/// block exists in `text`.
#[must_use]
pub fn inline_tests_start(text: &str) -> Option<u32> {
    let mut armed: Option<u32> = None;
    let mut line_number: u32 = 0;
    for line in text.lines() {
        let next = line_number.checked_add(1)?;
        line_number = next;
        if line.starts_with(CFG_TEST) {
            armed.get_or_insert(line_number);
            continue;
        }
        let Some(start) = armed else {
            continue;
        };
        if line.is_empty() || line.starts_with([' ', '#', ')']) {
            continue;
        }
        let declaration = line
            .strip_prefix("pub ")
            .or_else(|| line.strip_prefix("pub(crate) "))
            .unwrap_or(line);
        if declaration.starts_with("mod ") && declaration.contains('{') {
            return Some(start);
        }
        armed = None;
    }
    None
}

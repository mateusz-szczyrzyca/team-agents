//! The task list of a follow-up team: the file a failed `follow_up_task` check names, with the check's output quoted in
//! its brief so that no line of the output can be read as an item, a header line or a section.

/// The text of a follow-up task list: `file` with `header` and the quoted `output` inserted just before its first
/// feature line, or at its end when it has none.
///
/// `header` is one line without a line break. Each output line is written as `    > <line>`: indented, so the task
/// list parser reads it as brief text and never as an item, a header or a section. The output keeps its own lines,
/// so a line break inside an output line is not allowed; the caller splits the output into lines first.
#[must_use]
pub fn task_list_with_output(file: &str, header: &str, output: &[&str]) -> String {
    let mut block = String::with_capacity(header.len() + 1);
    block.push_str(header);
    block.push('\n');
    for line in output {
        block.push_str("    > ");
        block.push_str(line);
        block.push('\n');
    }
    let split = first_feature_offset(file).unwrap_or(file.len());
    let (head, tail) = file.split_at(split);
    let mut text = String::with_capacity(file.len() + block.len() + 1);
    text.push_str(head);
    if !head.is_empty() && !head.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&block);
    text.push_str(tail);
    text
}

/// The byte offset of the first line of `file` that starts a feature (`N. Title` at column 0), if any.
fn first_feature_offset(file: &str) -> Option<usize> {
    let mut offset = 0;
    for line in file.split_inclusive('\n') {
        if is_feature_line(line.trim_end_matches(['\n', '\r'])) {
            return Some(offset);
        }
        offset += line.len();
    }
    None
}

/// Whether `line` is a feature line: digits, a dot, then the end of the line or a space.
fn is_feature_line(line: &str) -> bool {
    line.split_once('.').is_some_and(|(digits, rest)| {
        !digits.is_empty()
            && digits.bytes().all(|b| b.is_ascii_digit())
            && (rest.is_empty() || rest.starts_with(char::is_whitespace))
    })
}

#[cfg(test)]
mod tests;

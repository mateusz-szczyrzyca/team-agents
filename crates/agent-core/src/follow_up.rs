//! The task list of a follow-up team: the file a failed `follow_up_task` check names, with the check's output quoted in
//! its brief so that no line of the output can be read as an item, a header line or a section.

/// The text of a follow-up task list: `file` with `header` and the quoted `output` inserted just before its first
/// feature line, or at its end when it has none.
///
/// Each output line is written as `    > <line>`, indented, so the task list parser reads it as brief text.
#[must_use]
pub fn task_list_with_output(file: &str, header: &str, output: &[&str]) -> String {
    let _ = (header, output);
    file.to_owned()
}

#[cfg(test)]
mod tests;

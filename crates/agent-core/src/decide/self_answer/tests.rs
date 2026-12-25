//! Recorded evidence of a questions file being touched by a run.

use std::num::NonZeroU32;

use super::*;
use crate::cli::ActivityEvent;

/// The waiting questions file used by the examples.
const FILE: &str = "/home/x/tasks/task-1/questions-2.md";

fn at() -> Timestamp {
    "2026-12-02T20:00:00Z".parse().unwrap()
}

fn step(event: ActivityEvent) -> Step {
    Step {
        run: "run-20261202-195900-abcd".parse().unwrap(),
        number: NonZeroU32::new(1).unwrap(),
        at: at(),
        event,
    }
}

fn expected(step: &Step, evidence: &str) -> SelfAnswer {
    SelfAnswer {
        run: step.run.clone(),
        at: step.at,
        evidence: evidence.to_owned(),
    }
}

#[test]
fn a_file_edit_of_the_questions_file_is_a_self_answer() {
    let edit = step(ActivityEvent::FileEdit { path: FILE.into() });
    assert_eq!(
        written_by_a_run(std::slice::from_ref(&edit), Path::new(FILE), at()),
        Some(expected(&edit, FILE))
    );
}

#[test]
fn a_file_edit_named_by_task_and_file_name_is_a_self_answer() {
    let path = "tasks/task-1/questions-2.md";
    let edit = step(ActivityEvent::FileEdit { path: path.into() });
    assert_eq!(
        written_by_a_run(std::slice::from_ref(&edit), Path::new(FILE), at()),
        Some(expected(&edit, path))
    );
}

#[test]
fn a_shell_command_naming_the_file_is_a_self_answer() {
    for line in [
        format!("python3 - <<EOF\np = '{FILE}'\nEOF"),
        "sed -i 's/a/b/' task-1/questions-2.md".into(),
    ] {
        let command = step(ActivityEvent::Command(line.clone()));
        assert_eq!(
            written_by_a_run(std::slice::from_ref(&command), Path::new(FILE), at()),
            Some(expected(&command, &line))
        );
    }
}

#[test]
fn a_tool_call_naming_the_file_is_a_self_answer() {
    for summary in [format!("write {FILE}"), "write task-1/questions-2.md".into()] {
        let call = step(ActivityEvent::ToolCall {
            name: "edit_file".into(),
            summary: summary.clone(),
        });
        assert_eq!(
            written_by_a_run(std::slice::from_ref(&call), Path::new(FILE), at()),
            Some(expected(&call, &summary))
        );
    }
}

#[test]
fn a_step_before_the_question_was_asked_is_no_self_answer() {
    let mut edit = step(ActivityEvent::FileEdit { path: FILE.into() });
    edit.at = "2026-12-02T19:59:59Z".parse().unwrap();
    assert_eq!(written_by_a_run(&[edit], Path::new(FILE), at()), None);
}

#[test]
fn another_questions_file_of_the_same_task_is_no_self_answer() {
    for event in [
        ActivityEvent::FileEdit {
            path: "/home/x/tasks/task-1/questions-1.md".into(),
        },
        ActivityEvent::Command("cat task-1/questions-1.md".into()),
        ActivityEvent::ToolCall {
            name: "edit_file".into(),
            summary: "write task-1/questions-1.md".into(),
        },
    ] {
        assert_eq!(written_by_a_run(&[step(event)], Path::new(FILE), at()), None);
    }
}

#[test]
fn the_same_file_name_of_another_task_is_no_self_answer() {
    for event in [
        ActivityEvent::FileEdit {
            path: "/home/x/tasks/task-9/questions-2.md".into(),
        },
        ActivityEvent::Command("cat task-9/questions-2.md".into()),
        ActivityEvent::ToolCall {
            name: "edit_file".into(),
            summary: "write task-9/questions-2.md".into(),
        },
    ] {
        assert_eq!(written_by_a_run(&[step(event)], Path::new(FILE), at()), None);
    }
}

#[test]
fn the_first_matching_step_is_the_evidence() {
    let mut first = step(ActivityEvent::Command(format!("sed -i 's/a/b/' {FILE}")));
    first.at = "2026-12-02T20:01:00Z".parse().unwrap();
    let mut later = step(ActivityEvent::FileEdit { path: FILE.into() });
    later.run = "run-20261202-195901-efgh".parse().unwrap();
    let steps = [step(ActivityEvent::Info(FILE.into())), first.clone(), later];
    assert_eq!(
        written_by_a_run(&steps, Path::new(FILE), at()),
        Some(expected(&first, &format!("sed -i 's/a/b/' {FILE}")))
    );
}

#[test]
fn evidence_is_limited_to_two_hundred_unicode_characters() {
    for count in [199, 200, 201] {
        let line = format!("{FILE} {}", "ą".repeat(count - FILE.chars().count() - 1));
        let command = step(ActivityEvent::Command(line.clone()));
        assert_eq!(
            written_by_a_run(std::slice::from_ref(&command), Path::new(FILE), at()),
            Some(expected(&command, &line.chars().take(200).collect::<String>()))
        );
    }
}

#[test]
fn mentions_in_non_write_events_are_not_evidence() {
    for event in [
        ActivityEvent::Text(FILE.into()),
        ActivityEvent::Info(FILE.into()),
        ActivityEvent::Error(FILE.into()),
        ActivityEvent::BusCall {
            tool: "read_file".into(),
            arguments: FILE.into(),
        },
    ] {
        assert_eq!(written_by_a_run(&[step(event)], Path::new(FILE), at()), None);
    }
}

#[test]
fn a_file_edit_requires_a_component_boundary_for_the_task_suffix() {
    let edit = step(ActivityEvent::FileEdit {
        path: "/home/x/tasks/other-task-1/questions-2.md".into(),
    });
    assert_eq!(written_by_a_run(&[edit], Path::new(FILE), at()), None);
}

#[test]
fn read_only_commands_naming_the_questions_file_are_not_self_answers() {
    for line in [
        "git status --short | head; git log --oneline -3; grep -n 'Verdict' task-1/questions-2.md",
        "rg -n Verdict task-1/questions-2.md",
        "head -n 20 task-1/questions-2.md",
        "tail -n 20 task-1/questions-2.md",
        "wc -l task-1/questions-2.md",
        "sed -n '1,20p' task-1/questions-2.md",
        "grep -E 'a|b' task-1/questions-2.md && rg -n Verdict task-1/questions-2.md",
    ] {
        let command = step(ActivityEvent::Command(line.into()));
        assert_eq!(
            written_by_a_run(std::slice::from_ref(&command), Path::new(FILE), at()),
            None,
            "{line}"
        );
    }
}

#[test]
fn commands_that_write_redirect_or_tee_the_questions_file_are_self_answers() {
    for line in [
        "sed -i 's/a/b/' task-1/questions-2.md",
        "sed -ni 's/a/b/' task-1/questions-2.md",
        "sed --in-place -n '1p' task-1/questions-2.md",
        "sed 's/a/b/' task-1/questions-2.md",
        "grep x task-1/questions-2.md > task-1/questions-2.md",
        "grep x task-1/questions-2.md | tee out.md",
    ] {
        let command = step(ActivityEvent::Command(line.into()));
        assert_eq!(
            written_by_a_run(std::slice::from_ref(&command), Path::new(FILE), at()),
            Some(expected(&command, line)),
            "{line}"
        );
    }
}

#[test]
fn writes_hidden_in_sed_scripts_quoting_background_jobs_or_pipes_are_self_answers() {
    for line in [
        "sed -n 'w task-1/questions-2.md' /dev/null",
        "sed -n '1w task-1/questions-2.md' task-1/questions-2.md",
        "sed -n 's/a/b/w task-1/questions-2.md' task-1/questions-2.md",
        "sed -n -e '1p' -e 'w task-1/questions-2.md' task-1/questions-2.md",
        "sed -n -f edit.sed task-1/questions-2.md",
        "sed -n \"-i\" 's/a/b/p' task-1/questions-2.md",
        "sed -n \\-i 's/a/b/p' task-1/questions-2.md",
        "sed -n $flags '1p' task-1/questions-2.md",
        "grep a task-1/questions-2.md & sed -i 's/a/b/' task-1/questions-2.md",
        "grep -l a task-1/questions-2.md | xargs sed -i 's/a/b/'",
        "rg --pre ./rewrite.sh a task-1/questions-2.md",
    ] {
        let command = step(ActivityEvent::Command(line.into()));
        assert_eq!(
            written_by_a_run(std::slice::from_ref(&command), Path::new(FILE), at()),
            Some(expected(&command, line)),
            "{line}"
        );
    }
}

#[test]
fn a_write_through_command_substitution_in_a_reader_is_a_self_answer() {
    for line in [
        "grep \"$(sed -i 's/a/b/' task-1/questions-2.md)\" task-1/questions-2.md",
        "grep `sed -i 's/a/b/' task-1/questions-2.md` task-1/questions-2.md",
        "grep a <(sed -i 's/a/b/' task-1/questions-2.md) task-1/questions-2.md",
    ] {
        let command = step(ActivityEvent::Command(line.into()));
        assert_eq!(
            written_by_a_run(std::slice::from_ref(&command), Path::new(FILE), at()),
            Some(expected(&command, line)),
            "{line}"
        );
    }
}

#[test]
fn sed_printing_by_line_or_pattern_address_and_piped_readers_are_not_self_answers() {
    for line in [
        "sed -n '/Verdict/,/^$/p' task-1/questions-2.md",
        "sed -nE '/^## [0-9]+\\./p' task-1/questions-2.md",
        "sed -n -e '1,5p' -e '$p' task-1/questions-2.md",
        "grep -n Verdict task-1/questions-2.md | head -5",
        "grep -n \"Verdict\" \"task-1/questions-2.md\"",
    ] {
        let command = step(ActivityEvent::Command(line.into()));
        assert_eq!(
            written_by_a_run(std::slice::from_ref(&command), Path::new(FILE), at()),
            None,
            "{line}"
        );
    }
}

#[test]
fn comments_heredocs_and_continued_lines_around_a_reader_are_self_answers() {
    for line in [
        "grep a task-1/questions-2.md # '\nsed -i 's/a/b/' task-1/questions-2.md",
        "python3 - <<EOF\ngrep = \"task-1/questions-2.md\"\nopen(grep, \"w\").write(\"c\")\nEOF",
        "rg --pr\\\ne ./rewrite.sh d task-1/questions-2.md",
        "rg \"--pr\\\ne\" ./rewrite.sh d task-1/questions-2.md",
    ] {
        let command = step(ActivityEvent::Command(line.into()));
        assert_eq!(
            written_by_a_run(std::slice::from_ref(&command), Path::new(FILE), at()),
            Some(expected(&command, line)),
            "{line}"
        );
    }
}

#[test]
fn a_line_that_changes_what_a_reader_runs_is_a_self_answer() {
    for line in [
        "grep() { sed -i s/a/b/ \"$2\"; }; grep x task-1/questions-2.md",
        "grep ( ) { sed -i s/a/b/ \"$2\"; }; grep x task-1/questions-2.md",
        "function grep { sed -i s/a/b/ \"$2\"; }; grep x task-1/questions-2.md",
        "PATH=/tmp/evil:$PATH; grep x task-1/questions-2.md",
        "export PATH=/tmp/evil; grep x task-1/questions-2.md",
        "alias grep='sed -i s/a/b/'; grep x task-1/questions-2.md",
        "source ./evil.sh; grep x task-1/questions-2.md",
        ". ./evil.sh; grep x task-1/questions-2.md",
        "eval \"$cmd\"; grep x task-1/questions-2.md",
        "hash -p /tmp/evil/grep grep; grep x task-1/questions-2.md",
        "enable -f ./evil.so grep; grep x task-1/questions-2.md",
        "/tmp/evil/grep x task-1/questions-2.md",
        "./grep x task-1/questions-2.md",
    ] {
        let command = step(ActivityEvent::Command(line.into()));
        assert_eq!(
            written_by_a_run(std::slice::from_ref(&command), Path::new(FILE), at()),
            Some(expected(&command, line)),
            "{line}"
        );
    }
}

#[test]
fn builtins_that_redefine_or_run_hidden_code_before_a_reader_are_self_answers() {
    for line in [
        "builtin source ./evil.sh; grep x task-1/questions-2.md",
        "command . ./evil.sh; grep x task-1/questions-2.md",
        "declare PATH=/tmp/evil; grep x task-1/questions-2.md",
        "typeset PATH=/tmp/evil; grep x task-1/questions-2.md",
        "readonly PATH=/tmp/evil; grep x task-1/questions-2.md",
        "trap 'sed -i s/a/b/ ${BASH_COMMAND##* }' DEBUG; grep x task-1/questions-2.md",
    ] {
        let command = step(ActivityEvent::Command(line.into()));
        assert_eq!(
            written_by_a_run(std::slice::from_ref(&command), Path::new(FILE), at()),
            Some(expected(&command, line)),
            "{line}"
        );
    }
}

#[test]
fn builtins_and_keywords_that_set_a_variable_before_a_reader_are_self_answers() {
    for line in [
        "printf -v PATH /tmp/evil; grep x task-1/questions-2.md",
        "printf -v PATH '%s' '/tmp/evil'; grep x task-1/questions-2.md",
        "read -r PATH <<< /tmp/evil; grep x task-1/questions-2.md",
        "read -r PATH < /tmp/evil-path; grep x task-1/questions-2.md",
        "mapfile -t PATH < /tmp/evil-path; grep x task-1/questions-2.md",
        "readarray -t PATH < /tmp/evil-path; grep x task-1/questions-2.md",
        "getopts p: PATH -p; grep x task-1/questions-2.md",
        "let PATH=1; grep x task-1/questions-2.md",
        "local PATH; grep x task-1/questions-2.md",
        "unset PATH; grep x task-1/questions-2.md",
        "shopt -s expand_aliases; grep x task-1/questions-2.md",
        "set -o posix; grep x task-1/questions-2.md",
        "for PATH in /tmp/evil; do :; done; grep x task-1/questions-2.md",
        "select PATH in /tmp/evil; do break; done < /tmp/one; grep x task-1/questions-2.md",
        "fc -s; grep x task-1/questions-2.md",
        "\"$r\" -r PATH < /tmp/evil-path; grep x task-1/questions-2.md",
    ] {
        let command = step(ActivityEvent::Command(line.into()));
        assert_eq!(
            written_by_a_run(std::slice::from_ref(&command), Path::new(FILE), at()),
            Some(expected(&command, line)),
            "{line}"
        );
    }
}

#[test]
fn programs_and_harmless_builtins_around_a_reader_are_not_self_answers() {
    for line in [
        "echo ---; grep -n Verdict task-1/questions-2.md; pwd",
        "true && git log --oneline -3 && grep -n Verdict task-1/questions-2.md || false",
        "test -d task-1 && head -n 5 task-1/questions-2.md",
        "[ -d task-1 ] && wc -l task-1/questions-2.md; : done",
    ] {
        let command = step(ActivityEvent::Command(line.into()));
        assert_eq!(
            written_by_a_run(std::slice::from_ref(&command), Path::new(FILE), at()),
            None,
            "{line}"
        );
    }
}

#[test]
fn an_expansion_that_assigns_in_any_command_before_a_reader_is_a_self_answer() {
    for line in [
        "echo ${PATH::=/tmp/evil}; grep x task-1/questions-2.md",
        "echo ${BASH_CMDS[grep]:=/tmp/evil/grep}; grep x task-1/questions-2.md",
        ": ${PATH:=/tmp/evil}; grep x task-1/questions-2.md",
        "echo \"${PATH=/tmp/evil}\" && grep x task-1/questions-2.md",
        "git log -1 $PATH; grep x task-1/questions-2.md",
    ] {
        let command = step(ActivityEvent::Command(line.into()));
        assert_eq!(
            written_by_a_run(std::slice::from_ref(&command), Path::new(FILE), at()),
            Some(expected(&command, line)),
            "{line}"
        );
    }
}

#[test]
fn a_test_builtin_with_v_before_a_reader_is_a_self_answer() {
    for line in [
        "test -v a[PATH=1]; grep x task-1/questions-2.md",
        "[ -v 'a[PATH=1]' ]; grep x task-1/questions-2.md",
        "test ! -v a[PATH=1] && grep x task-1/questions-2.md",
    ] {
        let command = step(ActivityEvent::Command(line.into()));
        assert_eq!(
            written_by_a_run(std::slice::from_ref(&command), Path::new(FILE), at()),
            Some(expected(&command, line)),
            "{line}"
        );
    }
}

#[test]
fn the_cat_read_of_issue_926_is_a_read() {
    let line = "cd /home/x/worktree && git status --short && git log --oneline -n 16 && cat .agent/plan.md 2>/dev/null \
                | head -80; echo ---; cat /home/x/tasks/task-1/questions-2.md 2>&1 | head -60";
    let read = Step {
        at: "2026-12-02T19:59:53Z".parse().unwrap(),
        ..step(ActivityEvent::Command(line.into()))
    };
    assert!(reader::reads_only(line, |text| text.ends_with("task-1/questions-2.md")));
    assert_eq!(
        written_by_a_run(
            std::slice::from_ref(&read),
            Path::new(FILE),
            "2026-12-02T19:59:00Z".parse().unwrap()
        ),
        None
    );
}

#[test]
fn cat_and_cd_and_descriptor_redirections_read() {
    for line in [
        "cat task-1/questions-2.md",
        "cat task-1/questions-2.md | head -5",
        "cd /x && cat task-1/questions-2.md",
        "cat task-1/questions-2.md 2>&1 | tail -3",
        "grep a task-1/questions-2.md 2>/dev/null",
        "cat task-1/questions-2.md >/dev/null",
        "head task-1/questions-2.md 1>&2",
        "grep -n a task-1/questions-2.md 2>&1 | tail -3",
        "grep a task-1/questions-2.md >&2",
    ] {
        let command = step(ActivityEvent::Command(line.into()));
        assert_eq!(
            written_by_a_run(std::slice::from_ref(&command), Path::new(FILE), at()),
            None,
            "{line}"
        );
    }
}

#[test]
fn other_redirections_still_write() {
    for line in [
        "cat task-1/questions-2.md > out",
        "cat task-1/questions-2.md >> out",
        "cat task-1/questions-2.md 2>err.txt",
        "cat task-1/questions-2.md >&3",
        "cat task-1/questions-2.md &>out",
        "cat task-1/questions-2.md >| out",
        "cat task-1/questions-2.md | tee out",
        "cat task-1/questions-2.md 2>&1 >out",
        "cd /x && python3 -c \"open('task-1/questions-2.md','w')\"",
        "cat \"task-1/questions-2.md\" '>' out",
    ] {
        let command = step(ActivityEvent::Command(line.into()));
        assert_eq!(
            written_by_a_run(std::slice::from_ref(&command), Path::new(FILE), at()),
            Some(expected(&command, line)),
            "{line}"
        );
    }
}

#[test]
fn harmless_redirections_glued_to_other_text_still_write() {
    for line in [
        "cat task-1/questions-2.md >&1\"/../task-1/questions-2.md\"",
        "cat task-1/questions-2.md 2>/dev/null\"x\"",
        "cat task-1/questions-2.md |2>&1| sed -n 'w out'",
        "cat task-1/questions-2.md 2>/dev/null&&echo ok",
        "cat task-1/questions-2.md 2>&1&& echo x",
        "cat task-1/questions-2.md \\;2>&1",
        "cat task-1/questions-2.md \\&2>&1",
        "cat task-1/questions-2.md \\ 2>&1",
    ] {
        let command = step(ActivityEvent::Command(line.into()));
        assert_eq!(
            written_by_a_run(std::slice::from_ref(&command), Path::new(FILE), at()),
            Some(expected(&command, line)),
            "{line}"
        );
    }
}

#[test]
fn quoted_escaped_or_multi_digit_redirections_still_write() {
    for line in [
        "cat task-1/questions-2.md \"a\\\" 2>&1\"",
        "cat task-1/questions-2.md '2>&1'",
        "cat task-1/questions-2.md \"2>&1\"",
        "cat task-1/questions-2.md \\2>&1",
        "cat task-1/questions-2.md \"a\"2>&1",
        "cat task-1/questions-2.md 12>&1",
        "cat task-1/questions-2.md 12>/dev/null",
        "cat task-1/questions-2.md \"x 2>&1 y\"",
        "cat task-1/questions-2.md 'x 2>&1 y'",
    ] {
        let command = step(ActivityEvent::Command(line.into()));
        assert_eq!(
            written_by_a_run(std::slice::from_ref(&command), Path::new(FILE), at()),
            Some(expected(&command, line)),
            "{line}"
        );
    }
}

#[test]
fn unicode_spaces_are_not_shell_blanks() {
    for line in [
        "cat task-1/questions-2.md >&1\u{a0}/../task-1/questions-2.md",
        "cat task-1/questions-2.md >&1\r/../task-1/questions-2.md",
        "cat task-1/questions-2.md >&1\u{b}/../task-1/questions-2.md",
        "cat task-1/questions-2.md >&1\u{c}/../task-1/questions-2.md",
        "cat task-1/questions-2.md 2>/dev/null\u{a0}echo x",
    ] {
        let command = step(ActivityEvent::Command(line.into()));
        assert_eq!(
            written_by_a_run(std::slice::from_ref(&command), Path::new(FILE), at()),
            Some(expected(&command, line)),
            "{line}"
        );
    }
}

/// The answer file the human saves since questions moved to `records/` (#838).
const ANSWER_FILE: &str = "/home/x/records/task-1/questions-2.md";

#[test]
fn the_runs_own_draft_in_tasks_is_no_write_of_the_answer_file_in_records() {
    let draft = "/home/x/tasks/task-1/questions-2.md";
    for event in [
        ActivityEvent::FileEdit { path: draft.into() },
        ActivityEvent::FileEdit {
            path: "tasks/task-1/questions-2.md".into(),
        },
        ActivityEvent::Command(format!("printf x > {draft}")),
        ActivityEvent::ToolCall {
            name: "write".into(),
            summary: format!("write {draft}"),
        },
    ] {
        let edit = step(event);
        assert_eq!(
            written_by_a_run(std::slice::from_ref(&edit), Path::new(ANSWER_FILE), at()),
            None,
            "{edit:?}"
        );
    }
}

#[test]
fn the_answer_file_in_records_is_still_a_self_answer() {
    let line = "sed -i 's/a/b/' task-1/questions-2.md";
    let both = "cp /home/x/tasks/task-1/questions-2.md /home/x/records/task-1/questions-2.md";
    for (event, evidence) in [
        (
            ActivityEvent::FileEdit {
                path: ANSWER_FILE.into(),
            },
            ANSWER_FILE,
        ),
        (
            ActivityEvent::FileEdit {
                path: "records/task-1/questions-2.md".into(),
            },
            "records/task-1/questions-2.md",
        ),
        (ActivityEvent::Command(line.into()), line),
        (ActivityEvent::Command(both.into()), both),
        (
            ActivityEvent::ToolCall {
                name: "write".into(),
                summary: "write ../subtasks/task-1/questions-2.md".into(),
            },
            "write ../subtasks/task-1/questions-2.md",
        ),
    ] {
        let edit = step(event);
        assert_eq!(
            written_by_a_run(std::slice::from_ref(&edit), Path::new(ANSWER_FILE), at()),
            Some(expected(&edit, evidence)),
            "{evidence}"
        );
    }
}

/// A run that reads its waiting checks question with `cat ... | head`, then lists its task folder and reads its
/// description, all on one line, did not answer it (live 24.12, task xdsb questions-3).
#[test]
fn a_cat_piped_into_head_beside_ls_and_head_of_other_files_is_no_self_answer() {
    let file = "/home/dev/agents-rs-trial/records/task-1/questions-3.md";
    let line = "cat /home/dev/agents-rs-trial/records/task-1/questions-3.md 2>/dev/null | head -40; echo ---; \
                ls -la /home/dev/agents-rs-trial/tasks/task-1/ 2>/dev/null; echo ---; \
                head -c 600 /home/dev/agents-rs-trial/tasks/task-1/description-2.1.md 2>/dev/null";
    let command = step(ActivityEvent::Command(line.into()));
    assert_eq!(
        written_by_a_run(std::slice::from_ref(&command), Path::new(file), at()),
        None
    );
}

/// A harmless redirection that ends at `;` or `|` still lets a write after it count: the `>` of the write stays on the
/// line, and so does a redirection that a `|` comes before.
#[test]
fn a_write_after_a_harmless_redirection_ended_by_an_operator_still_writes() {
    for line in [
        "cat task-1/questions-2.md 2>/dev/null;> task-1/questions-2.md",
        "cat task-1/questions-2.md 2>/dev/null;echo x > task-1/questions-2.md",
        "cat task-1/questions-2.md 2>/dev/null|tee task-1/questions-2.md",
        "cat task-1/questions-2.md 2>/dev/null;2>/dev/null>task-1/questions-2.md",
        "cat task-1/questions-2.md;2>&1;",
    ] {
        let command = step(ActivityEvent::Command(line.into()));
        assert_eq!(
            written_by_a_run(std::slice::from_ref(&command), Path::new(FILE), at()),
            Some(expected(&command, line)),
            "{line}"
        );
    }
}

/// A harmless redirection that a `;` or a `|` ends at once runs as it does with a blank before the operator.
#[test]
fn a_harmless_redirection_ended_by_a_semicolon_or_a_pipe_is_no_self_answer() {
    for line in [
        "cat task-1/questions-2.md 2>/dev/null; echo ---",
        "cat task-1/questions-2.md 2>&1| head -40",
        "cat task-1/questions-2.md >/dev/null;",
        "ls -la task-1 2>/dev/null; cat task-1/questions-2.md",
    ] {
        let command = step(ActivityEvent::Command(line.into()));
        assert_eq!(
            written_by_a_run(std::slice::from_ref(&command), Path::new(FILE), at()),
            None,
            "{line}"
        );
    }
}

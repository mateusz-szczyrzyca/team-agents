//! The parts of `agent guard-commit` that read text: the subject of a message, the parent of a process and whether a
//! command line amends.

use super::*;

// Rule: the subject is the first line that is not blank and not a comment, as git's own cleanup reads a message.
#[test]
fn the_subject_is_the_first_line_that_is_no_comment() {
    let cases: [(&str, Option<&str>); 7] = [
        ("TEST-FIX: the case\n\nbody\n", Some("TEST-FIX: the case")),
        ("Format the test\n", Some("Format the test")),
        ("\n\n  \nafter blanks\n", Some("after blanks")),
        (
            "# Please enter the commit message\nTEST-FIX: after a comment\n",
            Some("TEST-FIX: after a comment"),
        ),
        ("  indented subject  \nbody", Some("indented subject")),
        ("# only a comment\n\n", None),
        ("", None),
    ];

    for (message, want) in cases {
        assert_eq!(subject_of(message), want, "{message:?}");
    }
}

// Rule: the parent is the fourth field of the stat line, which comes after the name of the command, and that name may
// hold spaces and brackets.
#[test]
fn the_parent_is_read_after_the_name_of_the_command() {
    let cases: [(&str, Option<u32>); 5] = [
        ("4242 (git) S 4100 4242 4100 0 -1 4194560", Some(4100)),
        ("77 (my (odd) name) R 12 77 12 0 -1", Some(12)),
        ("1 (systemd) S 0 1 1 0 -1", Some(0)),
        ("12 (git) S", None),
        ("nonsense", None),
    ];

    for (stat, want) in cases {
        assert_eq!(parent_of(stat), want, "{stat:?}");
    }
}

// Rule: a command line amends when one of its arguments is exactly `--amend`; the arguments are separated by NUL.
#[test]
fn a_command_line_amends_when_one_argument_is_amend() {
    let cases: [(&[u8], bool); 6] = [
        (b"git\0commit\0--amend\0-m\0Format\0", true),
        (b"git\0commit\0-a\0--amend\0--no-edit\0", true),
        (b"git\0-c\0core.hooksPath=/x\0commit\0--amend", true),
        (b"git\0commit\0-m\0--amend-me\0", false),
        (b"git\0commit\0-m\0use --amend later\0", false),
        (b"", false),
    ];

    for (cmdline, want) in cases {
        assert_eq!(is_amend(cmdline), want, "{cmdline:?}");
    }
}

// Rule: git takes an unambiguous abbreviation of `--amend`, and a word that is the value of an option (`-m --amend`) is no
// option: a command line amends only when an option of it is `--amend` or `--am`/`--ame`.
#[test]
fn a_command_line_amends_only_when_git_reads_an_amend_option_in_it() {
    let cases: [(&[u8], bool); 15] = [
        (b"git\0commit\0--ame\0", true),
        (b"git\0commit\0--am\0-m\0x\0", true),
        (b"git\0commit\0--a\0", false),
        (b"git\0ci\0--amend\0", true),
        (b"git\0commit\0-m\0--amend\0", false),
        (b"git\0commit\0--message\0--amend\0", false),
        (b"git\0commit\0-F\0--amend\0", false),
        (b"git\0commit\0-am\0--amend\0", false),
        (b"git\0commit\0-amend\0", false),
        (b"git\0commit\0-m\0one\0--amend\0", true),
        (b"git\0commit\0-F\0--amend\0--amend\0", true),
        (b"git\0commit\0--\0--amend\0", false),
        (b"git\0commit\0--amend=x\0", false),
        (b"git\0commit\0-mmessage\0--amend\0", true),
        (b"git\0amend\0", false),
    ];

    for (cmdline, want) in cases {
        assert_eq!(is_amend(cmdline), want, "{cmdline:?}");
    }
}

// Rule: the refusal of a merge that would bring another item's commits into this branch names the commit the merge
// brings in and the base that may be merged instead, and tells the agent what to run to undo the merge.
#[tokio::test]
async fn the_text_of_a_foreign_merge_names_the_merged_commit_and_the_base() {
    use agent_core::config::Language;

    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let texts = HarnessPrompts::load(&dir, &Language::default()).await.unwrap();
    let merged: CommitId = "6b65de7e4076596768ca96b48a7f94799c938740".parse().unwrap();
    let base: BranchName = "main".parse().unwrap();

    let text = foreign_merge_text(&texts, &merged, &base).unwrap();

    assert!(text.contains(merged.as_str()), "the merged commit is not named: {text}");
    assert!(
        text.contains("origin/main"),
        "the base that may be merged is not named: {text}"
    );
    assert!(
        text.contains("git merge --abort"),
        "what the agent must run instead is not named: {text}"
    );
}

// Rule: when the refusal of a foreign merge cannot be left in the run's log, the agent is told so, with the reason, in
// a text of the catalog.
#[tokio::test]
async fn the_text_of_an_unnoted_refusal_names_why_the_note_is_missing() {
    use agent_core::config::Language;

    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let texts = HarnessPrompts::load(&dir, &Language::default()).await.unwrap();
    let error = RefusalNoteError::NotRunDirectory {
        path: PathBuf::from("/tmp/elsewhere/run-ä"),
        task: "task-20261121-190924-k3x9".to_owned(),
    };

    let text = unnoted_merge_text(&texts, &error).unwrap();

    assert!(text.contains("/tmp/elsewhere/run-ä"), "the reason is not named: {text}");
    assert!(
        text.contains("task-20261121-190924-k3x9"),
        "the task of the reason is not named: {text}"
    );
}

#[tokio::test]
async fn judge_reads_config_without_opening_secrets_toml() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let home_root = dir.path().to_path_buf();
    let worktree = home_root.join("worktrees/team-agents/task-20261209-090000-abcd");
    std::fs::create_dir_all(&worktree).unwrap();
    let config = r#"
[agents.claude-1]
cli = "claude"

[investigators.inv-opus]
cli = "claude"
model = "opus"

[tiers]
normal = ["claude-1"]

[repos.team-agents]
base_branch = "main"
gate = ["make", "gate"]
"#;
    std::fs::write(home_root.join("agents.toml"), config).unwrap();
    let secrets_path = home_root.join("secrets.toml");
    std::fs::write(&secrets_path, "token = 'secret'\n").unwrap();
    std::fs::set_permissions(&secrets_path, std::fs::Permissions::from_mode(0o000)).unwrap();
    let msg_file = dir.path().join("COMMIT_EDITMSG");
    std::fs::write(&msg_file, "# comment only\n").unwrap();

    let env = Environment::new(Some(home_root.into_os_string())).in_directory(worktree);
    let outcome = judge(&env, &msg_file, None).await;

    assert!(
        matches!(outcome, Ok(Judgment::Allowed)),
        "guard-commit must not open secrets.toml: {outcome:?}"
    );
}

//! Reader prompt content follows the executable grants laid down for the run.
use super::*;

#[tokio::test]
async fn a_reader_run_is_told_its_programs() {
    let dir = tempfile::tempdir().unwrap();
    let (parts, mut job, ctx, spec) = fixture(dir.path()).await;
    job.prompt = "Investigate café boundaries.".to_owned();
    let document = prepare_rules(&parts, &job, &ctx, spec).await;
    let rules: serde_json::Value = serde_json::from_str(&document).unwrap();
    let path = parts.store.home().run_dir(&job.task, &job.run).join("prompt.md");
    let text = tokio::fs::read_to_string(path).await.unwrap_or_default();
    assert!(text.starts_with(&job.prompt));
    assert!(text.contains("# Strict reader programs"));
    let listed: Vec<&str> = text.lines().filter_map(|line| line.strip_prefix("- ")).collect();
    let expected: Vec<&str> = rules["executable"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap())
        .collect();
    assert_eq!(listed, expected);
    assert_eq!(
        tokio::fs::read_to_string(parts.store.home().session_prompt_file(&job.task))
            .await
            .unwrap(),
        text
    );
    assert_eq!(
        tokio::fs::read_to_string(parts.store.home().session_prompt_copy_file(&job.task))
            .await
            .unwrap(),
        text
    );
}

#[tokio::test]
async fn a_normal_run_is_told_nothing_new() {
    let dir = tempfile::tempdir().unwrap();
    let (parts, mut job, _, _) = fixture(dir.path()).await;
    job.sandbox_profile = SandboxProfile::Standard;
    job.prompt = "Unchanged café prompt".to_owned();
    let run_dir = parts.store.home().run_dir(&job.task, &job.run);
    let (text, in_file) = crate::run::launch::argument_prompt(&parts, &job, &run_dir)
        .await
        .unwrap();
    assert_eq!(text, job.prompt);
    assert!(!in_file);
}

#[tokio::test]
async fn a_normal_run_prompt_file_has_no_strict_section() {
    let dir = tempfile::tempdir().unwrap();
    let (parts, mut job, ctx, spec) = fixture(dir.path()).await;
    job.sandbox_profile = SandboxProfile::Standard;
    job.prompt = "Unchanged café prompt".to_owned();
    let _document = prepare_rules(&parts, &job, &ctx, spec).await;
    let path = parts.store.home().run_dir(&job.task, &job.run).join("prompt.md");
    let written = tokio::fs::try_exists(&path).await.unwrap();
    assert!(!written, "a normal run writes no prompt file of its own");
}

#[tokio::test]
async fn a_reader_prompt_uses_the_run_file_even_when_short() {
    let dir = tempfile::tempdir().unwrap();
    let (parts, mut job, _, _) = fixture(dir.path()).await;
    job.prompt = "Short prompt".to_owned();
    let run_dir = parts.store.home().run_dir(&job.task, &job.run);
    let (text, in_file) = crate::run::launch::argument_prompt(&parts, &job, &run_dir)
        .await
        .unwrap();
    assert!(in_file);
    assert!(text.contains(run_dir.join("prompt.md").to_str().unwrap()));
}

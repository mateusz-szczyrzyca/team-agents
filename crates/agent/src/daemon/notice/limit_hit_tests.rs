//! Unit tests for rendering [`Notice::RunLimitHit`] from `prompts/harness/run/notice-run-limit-hit.md`.

use std::path::Path;

use agent_core::config::Language;
use agent_runtime::harness_prompts::HarnessPrompts;

use super::{Notice, NoticeContext};
use crate::fixtures::{at, task};

#[tokio::test]
async fn notice_run_limit_hit_renders_memory_and_process_causes_from_prompt_catalog() {
    let prompts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let texts = HarnessPrompts::load(&prompts_dir, &Language::default())
        .await
        .expect("load prompts");
    let task_id = task(1);
    let context = NoticeContext {
        repo: "team-agents",
        agent: "claude-1",
        cli: Some(agent_core::kinds::CliKind::Claude),
        model: None,
        time: at(0),
        offset: agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
        task: &task_id,
        team: None,
        pr: None,
        words: crate::daemon::notice::sample::words(),
    };

    for reason in [
        "the run went over its memory limit of 64 MiB",
        "the run reached its limit of 32 processes",
    ] {
        let notice = Notice::RunLimitHit {
            reason: reason.to_owned(),
        };
        let rendered = notice.render(&texts, &context).expect("render RunLimitHit");
        assert!(
            rendered.body().contains(reason),
            "expected `{reason}` in rendered notice body:\n{}",
            rendered.body()
        );
    }
}

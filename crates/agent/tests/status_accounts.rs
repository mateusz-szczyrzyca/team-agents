//! `agent status --accounts`: only the lines of the paused accounts and of the limit readings, and nothing else.

use std::path::Path;
use std::process::{Command, Output};

use time::format_description::well_known::Rfc3339;

/// Runs `agent` with `args` against the temporary `AGENTS_HOME` `home`.
fn agent(home: &Path, args: &[&str]) -> std::io::Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_agent"))
        .args(args)
        .current_dir(home)
        .env("AGENTS_HOME", home)
        // The times of the output are in UTC, whatever the zone of the machine.
        .env("TZ", "UTC0")
        .output()
}

/// A configuration with the account `test-claude`, its agent `test-claude-haiku` and the agent `codex-1` on no account.
const CONFIG: &str = "[tiers]\nnormal = [\"test-claude-haiku\", \"codex-1\"]\nworkers = []\n\n\
    [agents.test-claude-haiku]\ncli = \"claude\"\naccount = \"test-claude\"\n\n\
    [agents.codex-1]\ncli = \"codex\"\n\n\
    [accounts.test-claude]\nowner = \"test\"\n";

/// A state file with the readings of `test-claude`: its 7d window at 28% resets on 2099-12-04 at 12:00 UTC, read at
/// `read_at`, an RFC 3339 time.
fn state_with_a_reading(read_at: &str) -> String {
    format!(
        "{{\"schema_version\": 15, \"teams\": [], \"limit_readings\": {{\"accounts\": {{\"test-claude\": [\
         {{\"reading\": {{\"window\": \"seven_day\", \"used\": 0.28, \"resets_at\": \"2099-12-04T12:00:00Z\"}}, \
         \"read_at\": \"{read_at}\"}}]}}, \"agents\": {{}}}}}}"
    )
}

#[test]
fn status_accounts_prints_only_the_account_lines() {
    let home = tempfile::tempdir().expect("a temporary AGENTS_HOME");
    std::fs::write(home.path().join("agents.toml"), CONFIG).expect("the configuration");
    let read_at = (time::OffsetDateTime::now_utc() - time::Duration::minutes(150))
        .format(&Rfc3339)
        .expect("a time to format");
    let state = state_with_a_reading(&read_at);
    std::fs::write(home.path().join("state.json"), state).expect("the state");

    let output = agent(home.path(), &["status", "--accounts"]).expect("the agent binary runs");

    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(
        String::from_utf8(output.stdout).expect("UTF-8 output"),
        "test-claude: 5h —, 7d 28% (resets 2099-12-04 12:00, read 2 h ago)\n"
    );
}

/// Regression test for missing state.json fallback in `accounts_lines`.
#[test]
fn status_accounts_with_configured_accounts_but_no_state_prints_account_line() {
    let home = tempfile::tempdir().expect("a temporary AGENTS_HOME");
    std::fs::write(home.path().join("agents.toml"), CONFIG).expect("the configuration");

    let output = agent(home.path(), &["status", "--accounts"]).expect("the agent binary runs");

    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(
        String::from_utf8(output.stdout).expect("UTF-8 output"),
        "test-claude: 5h —, 7d —\n"
    );
}

#[test]
fn status_accounts_without_anything_says_so() {
    let home = tempfile::tempdir().expect("a temporary AGENTS_HOME");
    std::fs::write(
        home.path().join("agents.toml"),
        "[tiers]\nnormal = [\"codex-1\"]\nworkers = []\n\n[agents.codex-1]\ncli = \"codex\"\n",
    )
    .expect("the configuration");

    let output = agent(home.path(), &["status", "--accounts"]).expect("the agent binary runs");

    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(
        String::from_utf8(output.stdout).expect("UTF-8 output"),
        "no account or limit reading\n"
    );
}

#[test]
fn status_accounts_conflicts_with_running() {
    let home = tempfile::tempdir().expect("a temporary AGENTS_HOME");

    let output = agent(home.path(), &["status", "--accounts", "--running"]).expect("the agent binary runs");

    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("cannot be used with"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

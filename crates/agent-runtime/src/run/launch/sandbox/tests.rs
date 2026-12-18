//! Unit tests for `wrap_process_spec` with and without `--cgroup` and `--rules`.

use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use agent_core::config::{AbsolutePath, Config, EnvName, Language, Program, Secrets};
use agent_core::ids::Clock;
use agent_core::state::Timestamp;

use super::*;
use crate::clock::SharedClock;
use crate::harness_prompts::HarnessPrompts;
use crate::process::{ProcessSpec, Supervisor};
use crate::run::{EngineParts, RunTimings};
use crate::store::{Home, StateStore};

struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> time::UtcDateTime {
        Timestamp::from_str("2026-12-18T10:00:00Z").expect("ts").as_utc()
    }
}

fn abs(path: &Path) -> AbsolutePath {
    AbsolutePath::from_str(path.to_str().expect("utf8")).expect("abs")
}

async fn make_parts(home_dir: &Path, bin_dir: &Path) -> EngineParts {
    let home = Home::new(&abs(home_dir));
    let store = Arc::new(StateStore::open(home).await.expect("open store"));
    let config = Config::from_toml_str("").expect("default config");
    let texts = HarnessPrompts::load(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
        &Language::default(),
    )
    .await
    .expect("prompts");
    EngineParts {
        store,
        texts: Arc::new(texts),
        config: Arc::new(config),
        secrets: Arc::new(Secrets::parse("", 0o600).expect("secrets")),
        supervisor: Supervisor::new(NonZeroUsize::new(2).expect("nz")),
        clock: SharedClock::new(FixedClock),
        local_offset: time::UtcOffset::UTC,
        timings: RunTimings {
            poll: Duration::from_millis(20),
            hang: Duration::from_secs(2),
            stop_grace: Duration::from_secs(2),
        },
        agent_binary_dir: abs(bin_dir),
    }
}

fn sample_spec(work_dir: &Path) -> ProcessSpec {
    let mut env = BTreeMap::new();
    env.insert(
        EnvName::from_str("DBUS_SESSION_BUS_ADDRESS").expect("env"),
        "unix:path=/tmp/bus".to_owned(),
    );
    ProcessSpec {
        program: Program::from_str("/usr/bin/fake-cli").expect("prog"),
        args: vec!["--flag".to_owned(), "val".to_owned()],
        env,
        remove: Vec::new(),
        working_dir: abs(work_dir),
        stdout_file: work_dir.join("out.log"),
        stderr_file: work_dir.join("err.log"),
    }
}

#[tokio::test]
async fn wrap_process_spec_with_full_sandbox_and_cgroup_chains_cgroup_then_rules() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bin = dir.path().join("bin");
    let parts = make_parts(dir.path(), &bin).await;
    let mut spec = sample_spec(dir.path());
    let rules = dir.path().join("sandbox-rules.json");
    let cgroup = dir.path().join("cg/runs/t1-r1");

    wrap_process_spec(&parts, Some(&rules), Some(&cgroup), &mut spec).expect("wrap");

    assert_eq!(spec.program.as_path(), bin.join("agent").as_path());
    assert_eq!(
        spec.args,
        vec![
            "sandbox-exec".to_owned(),
            "--cgroup".to_owned(),
            cgroup.to_str().expect("utf8").to_owned(),
            "--rules".to_owned(),
            rules.to_str().expect("utf8").to_owned(),
            "--".to_owned(),
            "/usr/bin/fake-cli".to_owned(),
            "--flag".to_owned(),
            "val".to_owned(),
        ]
    );
    assert!(
        !spec
            .env
            .contains_key(&EnvName::from_str("DBUS_SESSION_BUS_ADDRESS").expect("env")),
        "DBUS_SESSION_BUS_ADDRESS must be removed when sandbox rules are active"
    );
}

#[tokio::test]
async fn wrap_process_spec_with_sandbox_off_and_cgroup_wraps_cgroup_only() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bin = dir.path().join("bin");
    let parts = make_parts(dir.path(), &bin).await;
    let mut spec = sample_spec(dir.path());
    let cgroup = dir.path().join("cg/runs/t1-r1");

    wrap_process_spec(&parts, None, Some(&cgroup), &mut spec).expect("wrap");

    assert_eq!(spec.program.as_path(), bin.join("agent").as_path());
    assert_eq!(
        spec.args,
        vec![
            "sandbox-exec".to_owned(),
            "--cgroup".to_owned(),
            cgroup.to_str().expect("utf8").to_owned(),
            "--".to_owned(),
            "/usr/bin/fake-cli".to_owned(),
            "--flag".to_owned(),
            "val".to_owned(),
        ]
    );
    assert!(
        spec.env
            .contains_key(&EnvName::from_str("DBUS_SESSION_BUS_ADDRESS").expect("env")),
        "sandbox-off cgroup wrap must not alter sandbox-only env stripping"
    );
}

#[tokio::test]
async fn wrap_process_spec_with_no_rules_and_no_cgroup_leaves_baseline_spec() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bin = dir.path().join("bin");
    let parts = make_parts(dir.path(), &bin).await;
    let mut spec = sample_spec(dir.path());
    let original_program = spec.program.clone();
    let original_args = spec.args.clone();
    let original_env = spec.env.clone();

    wrap_process_spec(&parts, None, None, &mut spec).expect("wrap");

    assert_eq!(spec.program, original_program);
    assert_eq!(spec.args, original_args);
    assert_eq!(spec.env, original_env);
}

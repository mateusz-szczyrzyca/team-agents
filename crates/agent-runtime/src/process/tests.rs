//! Supervisor pipe capture without checkout-visible output files.

use super::*;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::str::FromStr;
use tokio::io::AsyncReadExt;

#[tokio::test]
async fn supervised_output_goes_to_the_daemons_pipe_instead_of_checkout_files() -> Result<(), Box<dyn std::error::Error>>
{
    let dir = tempfile::tempdir()?;
    let absolute = AbsolutePath::from_str(dir.path().to_str().ok_or("non UTF-8 test path")?)?;
    let spec = ProcessSpec {
        program: "sh".parse()?,
        args: vec!["-c".into(), "printf stdout; printf stderr >&2".into()],
        env: BTreeMap::new(),
        working_dir: absolute,
        stdout_file: dir.path().join("untrusted-out"),
        stderr_file: dir.path().join("untrusted-err"),
        remove: Vec::new(),
    };
    let (reader, writer) = UnixStream::pair()?;
    reader.set_nonblocking(true)?;
    let mut reader = tokio::net::UnixStream::from_std(reader)?;
    let stderr = Stdio::from(OwnedFd::from(writer.try_clone()?));
    let stdout = Stdio::from(OwnedFd::from(writer));
    let supervisor = Supervisor::new(NonZeroUsize::new(1).ok_or("zero limit")?);
    let mut process = supervisor.spawn_with_output(&spec, stdout, stderr).await?;
    assert_eq!(process.wait().await?, ExitReport::Exited { code: 0 });
    process.stop(Duration::from_secs(1)).await?;
    let mut captured = String::new();
    reader.read_to_string(&mut captured).await?;
    assert_eq!(captured, "stdoutstderr");
    assert!(!spec.stdout_file.try_exists()?);
    assert!(!spec.stderr_file.try_exists()?);
    Ok(())
}

#[test]
fn github_access_spawn_removes_inherited_tokens_through_typed_removals() {
    let mut command = Command::new("env");
    command
        .env("GH_TOKEN", "daemon-write")
        .env("GITHUB_TOKEN", "daemon-write");
    let env = BTreeMap::from([(EnvName::from_str("SAFE").unwrap(), "kept".to_owned())]);
    let remove = [
        EnvName::from_str("GH_TOKEN").unwrap(),
        EnvName::from_str("GITHUB_TOKEN").unwrap(),
    ];
    apply_environment(&mut command, &env, &remove);
    let actual: BTreeMap<_, _> = command.as_std().get_envs().collect();
    assert_eq!(actual.get(std::ffi::OsStr::new("GH_TOKEN")), Some(&None));
    assert_eq!(actual.get(std::ffi::OsStr::new("GITHUB_TOKEN")), Some(&None));
    assert_eq!(actual.get(std::ffi::OsStr::new("AGENT_INTERNAL_REMOVE_ENV")), None);
    assert_eq!(
        actual.get(std::ffi::OsStr::new("SAFE")),
        Some(&Some(std::ffi::OsStr::new("kept")))
    );
}

#[test]
fn stage_token_is_not_inherited() {
    let mut command = Command::new("env");
    command.env("AGENT_STAGE_TOKEN", "leaked-stage-token");
    for name in NOT_INHERITED {
        command.env_remove(name);
    }
    let actual: BTreeMap<_, _> = command.as_std().get_envs().collect();
    assert_eq!(
        actual.get(std::ffi::OsStr::new("AGENT_STAGE_TOKEN")),
        Some(&None),
        "a supervised process must not inherit AGENT_STAGE_TOKEN"
    );
}

#[tokio::test]
async fn github_access_spawn_blocks_inherited_git_parameters_before_credential_fill() {
    use crate::git::CommitIdentity;
    use crate::run::{EnvironmentLocation, check_environment_with_access};
    use agent_core::config::{AgentAccess, Secrets};
    let dir = tempfile::tempdir().unwrap();
    let binary = AbsolutePath::from_str("/usr/bin").unwrap();
    let secrets = Secrets::parse("github_read_token = 'read-token'", 0o600).unwrap();
    let identity = CommitIdentity::new("Agent".into(), "agent@example.com".into(), None);
    for access in [AgentAccess::Read, AgentAccess::None] {
        let environment = check_environment_with_access(
            &secrets,
            &binary,
            &[],
            EnvironmentLocation {
                home: dir.path(),
                task_dir: dir.path(),
                access,
            },
            &identity,
        )
        .await
        .unwrap();
        let mut command = Command::new("git");
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GH_TOKEN", "daemon-write")
            .env("GITHUB_TOKEN", "daemon-write")
            .env(
                "GIT_CONFIG_PARAMETERS",
                "'credential.helper=!printf \"username=user\\npassword=parameter-write\\n\"'",
            );
        apply_environment(&mut command, &environment.env, &environment.remove);
        let mut child = command
            .args(["credential", "fill"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        input.write_all(b"protocol=https\nhost=example.com\n\n").await.unwrap();
        drop(input);
        let output = child.wait_with_output().await.unwrap();
        match access {
            AgentAccess::Read => {
                assert_eq!(output.status.code(), Some(0));
                assert_eq!(
                    String::from_utf8(output.stdout).unwrap(),
                    "protocol=https\nhost=example.com\nusername=x-access-token\npassword=read-token\n"
                );
            }
            AgentAccess::None => {
                assert_eq!(output.status.code(), Some(128));
                assert_eq!(output.stdout, b"");
            }
            AgentAccess::Inherit => panic!("restricted modes only"),
        }
    }
}

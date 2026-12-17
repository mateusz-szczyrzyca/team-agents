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
        remove: Default::default(),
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

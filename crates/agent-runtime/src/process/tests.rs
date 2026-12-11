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

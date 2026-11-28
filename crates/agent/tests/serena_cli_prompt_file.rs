//! The prompt file of the `serena-cli.sh` fake appears only when it is complete, so that a test that reads it as soon
//! as it exists never sees a cut prompt.

#[cfg(test)]
mod serena_cli_prompt_file {
    use std::io::ErrorKind;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    /// How many times the fake runs: the cut write is a race, one run rarely shows it.
    const RUNS: usize = 50;

    /// The length of the prompt in bytes: large, but below the 128 KiB limit of one argument.
    const PROMPT_LEN: usize = 120_000;

    fn script() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/serena-cli.sh")
    }

    #[test]
    fn the_prompt_file_is_never_read_incomplete() {
        let prompt = "p".repeat(PROMPT_LEN);
        let expected = format!("{prompt}\n");
        let dir = tempfile::tempdir().expect("temporary directory");
        for run in 0..RUNS {
            let prompt_file = dir.path().join(format!("prompt-{run}.txt"));
            let mut child = Command::new("bash")
                .arg(script())
                .arg("--home")
                .arg(dir.path())
                .arg("--prompt-file")
                .arg(&prompt_file)
                .arg(&prompt)
                .current_dir(dir.path())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .spawn()
                .expect("start the fake");
            // Every read that finds the file, while the fake still runs and after it ended, must be the whole prompt.
            let mut reads = 0_usize;
            let mut ended = false;
            while !ended {
                ended = child.try_wait().expect("poll the fake").is_some();
                match std::fs::read(&prompt_file) {
                    Ok(bytes) => {
                        reads += 1;
                        assert_eq!(bytes.len(), expected.len(), "run {run}: the prompt was read cut");
                        assert!(bytes == expected.as_bytes(), "run {run}: the prompt was read changed");
                    }
                    Err(err) if err.kind() == ErrorKind::NotFound => {}
                    Err(err) => panic!("run {run}: reading the prompt file failed: {err}"),
                }
                std::thread::yield_now();
            }
            let status = child.wait().expect("wait for the fake");
            assert!(status.success(), "run {run}: the fake failed: {status}");
            assert!(reads > 0, "run {run}: the prompt file never appeared");
        }
    }
}

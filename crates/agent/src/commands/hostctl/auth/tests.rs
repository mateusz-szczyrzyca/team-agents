use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use agent_core::protocol::ControlToken;

use super::{Identity, authenticate, prepare};

/// A supervisor's token, in the form the runtime writes (an invented value).
const ALPHA_TOKEN: &str = "sup_0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// Writes `text` to `path` with mode 0600, creating its directory.
fn write_private(path: &Path, text: &str) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, text)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

/// A home whose project keys live in its rules file, as they do once moved there: `agents.toml` names the repository
/// with an empty table and `rules/demo.toml` holds its `base_branch`.
fn home_with_rules_file() -> Result<tempfile::TempDir, Box<dyn std::error::Error>> {
    let home = tempfile::tempdir()?;
    fs::write(
        home.path().join("agents.toml"),
        "[control]\nrequire_token = true\n\n[sandbox]\nmode = \"full\"\n\n[supervisors.alpha]\ncli = \"claude\"\n\n[repos.demo]\n",
    )?;
    fs::create_dir_all(home.path().join("rules"))?;
    fs::write(
        home.path().join("rules").join("demo.toml"),
        "[repo]\ngate = [\"true\"]\nbase_branch = \"main\"\n",
    )?;
    write_private(
        &home.path().join("supervisors").join("alpha").join("token"),
        ALPHA_TOKEN,
    )?;
    prepare(home.path())?;
    Ok(home)
}

#[test]
fn a_supervisor_authenticates_when_the_project_keys_are_in_its_rules_file() -> Result<(), Box<dyn std::error::Error>> {
    let home = home_with_rules_file()?;
    let identity = authenticate(home.path(), Some(&ControlToken::new(ALPHA_TOKEN.to_owned())));
    assert!(
        matches!(&identity, Ok(Identity::Supervisor(name)) if name.as_str() == "alpha"),
        "the rules file completes the configuration, so alpha's token names alpha: {:?}",
        identity.as_ref().err()
    );
    Ok(())
}

#[test]
fn a_rules_file_the_parser_refuses_fails_closed() -> Result<(), Box<dyn std::error::Error>> {
    let home = home_with_rules_file()?;
    fs::write(home.path().join("rules").join("demo.toml"), "[repo]\nbase_branch = 7\n")?;
    let identity = authenticate(home.path(), Some(&ControlToken::new(ALPHA_TOKEN.to_owned())));
    assert!(
        identity.is_err(),
        "a configuration that does not load authenticates nobody"
    );
    Ok(())
}

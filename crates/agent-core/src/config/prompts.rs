//! The rules texts a repository names in `[repo.prompts]`: file names under `AGENTS_HOME/rules/<repo>/`.

use std::fmt;
use std::str::FromStr;

use serde::Deserialize;

use super::{InvalidValue, ValueRule, check_text, text_value};

/// Longest rules text file name, in bytes: Linux's `NAME_MAX`.
const MAX_RULES_FILE_NAME_LEN: usize = 255;

/// The name of a rules text file under `AGENTS_HOME/rules/<repo>/`.
///
/// 1 to 255 bytes of ASCII letters, digits, `.`, `_` and `-`, not `.` or `..`: a bare file name, never a path.
/// Refused, with the [`ValueRule`] it breaks: the empty text, a longer one, any other character and the dot names.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize)]
#[serde(try_from = "String")]
pub struct RulesFileName(String);

/// Checks that `text` is a safe bare file name below the rules directory of a repository.
fn check_rules_file_name(text: &str) -> Result<(), InvalidValue> {
    check_text("rules text file name", text, MAX_RULES_FILE_NAME_LEN, |c| {
        c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')
    })?;
    if matches!(text, "." | "..") {
        return Err(InvalidValue {
            what: "rules text file name",
            value: text.to_owned(),
            rule: ValueRule::DotName,
        });
    }
    Ok(())
}

text_value!(RulesFileName, check_rules_file_name, keep_name);

/// Keeps a rules file name as it is.
fn keep_name(text: String) -> String {
    text
}

/// The role rules texts a repository names in `[repo.prompts]`: absent keys keep the built-in catalog texts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RepoPrompts {
    /// The file under `rules/<repo>/` whose text replaces the developer rules of the developer roles, including
    /// investigators and the security checker.
    pub developer_rules: Option<RulesFileName>,
    /// The file under `rules/<repo>/` whose text replaces the review rules of reviewers.
    pub reviewer_rules: Option<RulesFileName>,
}

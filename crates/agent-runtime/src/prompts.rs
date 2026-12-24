//! The prompt loader: reads the catalog's files from the prompts directory, checks all of them at startup, applies the
//! language override and renders.
//!
//! The catalog ([`PromptId`]) says which files exist, who reads them and which variables each takes; this module reads
//! them. [`PromptLoader::load`] reads every file once and reports *all* the problems it finds, not the first, so that
//! an installation with several broken prompts is fixed in one go. After that, [`PromptLoader::render`] can only fail
//! on the values it is given.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::string::FromUtf8Error;

use agent_core::config::{Config, Language, RepoName, RulesFileName};
use agent_core::prompt::{PromptError, PromptId, Variables, VariablesError};
use tokio::io::AsyncReadExt;

use crate::text_file::{TextFileError, read_text_file};

/// The most bytes a prompt file may have: a bound on input from the disk, far above any prompt of the catalog.
pub const MAX_PROMPT_BYTES: usize = 1 << 20;

/// What is wrong with the file of one prompt.
#[derive(Debug, thiserror::Error)]
pub enum PromptProblem {
    /// None of the files the prompt may come from exists.
    #[error("the prompt {id:?} has no file: tried {tried:?}")]
    Missing {
        /// The prompt.
        id: PromptId,
        /// The files that were tried, in order, as paths in the prompts directory.
        tried: Vec<PathBuf>,
    },
    /// A file exists and cannot be read.
    #[error("cannot read the file {path:?} of the prompt {id:?}")]
    Read {
        /// The prompt.
        id: PromptId,
        /// The file.
        path: PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
    /// A file is longer than [`MAX_PROMPT_BYTES`].
    #[error("the file {path:?} of the prompt {id:?} is longer than {limit} bytes")]
    TooLarge {
        /// The prompt.
        id: PromptId,
        /// The file.
        path: PathBuf,
        /// The limit.
        limit: usize,
    },
    /// A file is not UTF-8 text.
    #[error("the file {path:?} of the prompt {id:?} is not UTF-8 text")]
    NotUtf8 {
        /// The prompt.
        id: PromptId,
        /// The file.
        path: PathBuf,
        /// Where the bytes stop being UTF-8.
        source: FromUtf8Error,
    },
    /// A file is not a valid text for its prompt: not a template, or it uses another set of variables than the
    /// catalog lists.
    #[error("the file {path:?} is not a valid text for the prompt {id:?}")]
    Invalid {
        /// The prompt.
        id: PromptId,
        /// The file.
        path: PathBuf,
        /// What is wrong with it.
        source: PromptError,
    },
    /// The catalog lists a variable name that is not valid: a mistake of the program, not of the files.
    #[error("the catalog lists an invalid variable for the prompt {id:?}")]
    Catalog {
        /// The prompt.
        id: PromptId,
        /// What is wrong with the name.
        source: VariablesError,
    },
}

/// Every problem the prompt files have.
#[derive(Debug, thiserror::Error)]
#[error("{} prompt files cannot be used", problems.len())]
pub struct PromptLoadError {
    /// The problems, in the order of the catalog; never empty.
    problems: Vec<PromptProblem>,
}

impl PromptLoadError {
    /// The problems, in the order of the catalog.
    #[must_use]
    pub fn problems(&self) -> &[PromptProblem] {
        &self.problems
    }
}

/// Why a prompt could not be rendered.
#[derive(Debug, thiserror::Error)]
pub enum RenderPromptError {
    /// The loader holds no text for the prompt: it was not filled from the catalog.
    #[error("the prompt {id:?} was not loaded")]
    NotLoaded {
        /// The prompt.
        id: PromptId,
    },
    /// The values do not fit the prompt.
    #[error("cannot render the prompt {id:?}")]
    Prompt {
        /// The prompt.
        id: PromptId,
        /// What is wrong with the values.
        source: PromptError,
    },
}

/// A text held by [`PromptLoader`]: a catalog prompt or a named repository rules text.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum PromptTextKey {
    /// The text of a catalog prompt, as it was read.
    Catalog(PromptId),
    /// The named developer rules text of a repository, used verbatim.
    DeveloperRules(RepoName),
    /// The named reviewer rules text of a repository, used verbatim.
    ReviewerRules(RepoName),
    /// The named checklist text of an agent stage check, used verbatim.
    Checklist(RepoName, RulesFileName),
}

/// The checked texts of the catalog and the named rules texts of the repositories.
#[derive(Debug, Clone)]
pub struct PromptLoader {
    /// The text of each prompt of the catalog and of each named repository rules text, keyed as they are used.
    texts: BTreeMap<PromptTextKey, String>,
}

/// The named rules texts and follow-up files of the repositories, read from their rules directories.
#[derive(Debug, Clone, Default)]
pub struct ProjectRuleFiles {
    /// The texts named by each repository that names at least one.
    rules: BTreeMap<RepoName, RepoRuleTexts>,
}

/// The rules texts one repository names in `[repo.prompts]`, and its follow-up task files.
#[derive(Debug, Clone, Default)]
struct RepoRuleTexts {
    /// The file and text for the developer roles, including investigators and the security checker.
    developer: Option<NamedRuleText>,
    /// The file and text for reviewers.
    reviewer: Option<NamedRuleText>,
    /// The follow-up task files named by the repository's stage checks.
    follow_ups: Vec<NamedRuleText>,
    /// The checklist files named by the repository's agent stage checks.
    checklists: Vec<NamedRuleText>,
}

/// A named rules file: its name under `rules/<repo>/` and its text, kept verbatim.
#[derive(Debug, Clone)]
struct NamedRuleText {
    /// The file name in `[repo.prompts]` or `[repo.stages]`.
    name: RulesFileName,
    /// The exact text of the file, not rendered as a template.
    text: String,
}

impl ProjectRuleFiles {
    /// The named files, as `(repository, file name, text)`, in a deterministic order.
    #[must_use]
    pub fn named_files(&self) -> Vec<(&RepoName, &RulesFileName, &str)> {
        let mut files = Vec::new();
        for (repo, texts) in &self.rules {
            for entry in [&texts.developer, &texts.reviewer]
                .into_iter()
                .flatten()
                .chain(texts.follow_ups.iter())
                .chain(texts.checklists.iter())
            {
                files.push((repo, &entry.name, entry.text.as_str()));
            }
        }
        files
    }
}

/// Why a named rules file of a repository cannot be used.
#[derive(Debug, thiserror::Error)]
pub enum ProjectRuleFilesError {
    /// The file named by a repository's rules file does not exist.
    #[error("the {key} text rules/{repo}/{name} does not exist")]
    Missing {
        /// The repository whose rules file names it.
        repo: RepoName,
        /// The key in `[repo.prompts]` or `[repo.stages]`.
        key: &'static str,
        /// The file name that was tried.
        name: RulesFileName,
    },
    /// The named file exists and cannot be read.
    #[error("cannot read the {key} text rules/{repo}/{name}")]
    Read {
        /// The repository whose rules file names it.
        repo: RepoName,
        /// The key in `[repo.prompts]` or `[repo.stages]`.
        key: &'static str,
        /// The file name that was tried.
        name: RulesFileName,
        /// What the operating system said.
        #[source]
        source: io::Error,
    },
    /// The named file is longer than [`MAX_PROMPT_BYTES`].
    #[error("the {key} text rules/{repo}/{name} is longer than {limit} bytes")]
    TooLarge {
        /// The repository whose rules file names it.
        repo: RepoName,
        /// The key in `[repo.prompts]` or `[repo.stages]`.
        key: &'static str,
        /// The file name that was tried.
        name: RulesFileName,
        /// The limit, in bytes.
        limit: usize,
    },
    /// The named file is not UTF-8 text.
    #[error("the {key} text rules/{repo}/{name} is not UTF-8 text")]
    NotUtf8 {
        /// The repository whose rules file names it.
        repo: RepoName,
        /// The key in `[repo.prompts]` or `[repo.stages]`.
        key: &'static str,
        /// The file name that was tried.
        name: RulesFileName,
        /// Where the bytes stop being UTF-8.
        #[source]
        source: FromUtf8Error,
    },
}

/// Reads the rules texts named by `[repo.prompts]` and the follow-up and checklist files named by `[repo.stages]`
/// checks under `rules_dir`.
///
/// # Errors
/// [`ProjectRuleFilesError`] when a named file is missing, cannot be read, is too large or is not UTF-8 text.
pub async fn read_project_rule_files(
    rules_dir: &Path,
    config: &Config,
) -> Result<ProjectRuleFiles, ProjectRuleFilesError> {
    let mut rules = BTreeMap::new();
    for repo in config.repo_names() {
        let Some(repo_config) = config.repo(repo) else {
            continue;
        };
        let prompts = &repo_config.prompts;
        let mut follow_up_names = BTreeSet::new();
        let mut checklist_names = BTreeSet::new();
        for (_, checks) in repo_config.stages().iter() {
            for check in checks {
                if let Some(name) = check.follow_up() {
                    follow_up_names.insert(name);
                }
                if let Some(name) = check.checklist() {
                    checklist_names.insert(name);
                }
            }
        }
        if prompts.developer_rules.is_none()
            && prompts.reviewer_rules.is_none()
            && follow_up_names.is_empty()
            && checklist_names.is_empty()
        {
            continue;
        }
        let developer = match &prompts.developer_rules {
            Some(name) => Some(NamedRuleText {
                name: name.clone(),
                text: read_named_rule_file(rules_dir, repo, "developer_rules", name).await?,
            }),
            None => None,
        };
        let reviewer = match &prompts.reviewer_rules {
            Some(name) => Some(NamedRuleText {
                name: name.clone(),
                text: read_named_rule_file(rules_dir, repo, "reviewer_rules", name).await?,
            }),
            None => None,
        };
        let follow_ups = read_named_rule_files(rules_dir, repo, "follow_up", follow_up_names).await?;
        let checklists = read_named_rule_files(rules_dir, repo, "checklist", checklist_names).await?;
        rules.insert(
            repo.clone(),
            RepoRuleTexts {
                developer,
                reviewer,
                follow_ups,
                checklists,
            },
        );
    }
    Ok(ProjectRuleFiles { rules })
}

/// Reads every file of `names` from `rules/<repo>/`, each under the same `key`, in the set's deterministic order.
async fn read_named_rule_files(
    rules_dir: &Path,
    repo: &RepoName,
    key: &'static str,
    names: BTreeSet<&RulesFileName>,
) -> Result<Vec<NamedRuleText>, ProjectRuleFilesError> {
    let mut files = Vec::with_capacity(names.len());
    for name in names {
        let text = read_named_rule_file(rules_dir, repo, key, name).await?;
        files.push(NamedRuleText {
            name: name.clone(),
            text,
        });
    }
    Ok(files)
}

/// Reads one named rules text from `rules/<repo>/<name>`.
async fn read_named_rule_file(
    rules_dir: &Path,
    repo: &RepoName,
    key: &'static str,
    name: &RulesFileName,
) -> Result<String, ProjectRuleFilesError> {
    let path = rules_dir.join(repo.as_str()).join(name.as_str());
    match read_text_file(&path, MAX_PROMPT_BYTES).await {
        Ok(Some(file)) => Ok(file.text),
        Ok(None) => Err(ProjectRuleFilesError::Missing {
            repo: repo.clone(),
            key,
            name: name.clone(),
        }),
        Err(TextFileError::Read(source)) => Err(ProjectRuleFilesError::Read {
            repo: repo.clone(),
            key,
            name: name.clone(),
            source,
        }),
        Err(TextFileError::TooLarge { limit }) => Err(ProjectRuleFilesError::TooLarge {
            repo: repo.clone(),
            key,
            name: name.clone(),
            limit,
        }),
        Err(TextFileError::NotUtf8(source)) => Err(ProjectRuleFilesError::NotUtf8 {
            repo: repo.clone(),
            key,
            name: name.clone(),
            source,
        }),
    }
}

impl PromptLoader {
    /// Attaches the named rules texts of the repositories.
    #[must_use]
    pub fn with_project_rules(mut self, files: &ProjectRuleFiles) -> Self {
        for (repo, texts) in &files.rules {
            if let Some(entry) = &texts.developer {
                self.texts
                    .insert(PromptTextKey::DeveloperRules(repo.clone()), entry.text.clone());
            }
            if let Some(entry) = &texts.reviewer {
                self.texts
                    .insert(PromptTextKey::ReviewerRules(repo.clone()), entry.text.clone());
            }
            for entry in &texts.checklists {
                self.texts.insert(
                    PromptTextKey::Checklist(repo.clone(), entry.name.clone()),
                    entry.text.clone(),
                );
            }
        }
        self
    }

    /// The text of the checklist `name` of `repo`, as it was read and checked at start; `None` when the repository
    /// names no such checklist. It is used verbatim, not rendered as a template.
    #[must_use]
    pub fn checklist(&self, repo: &RepoName, name: &RulesFileName) -> Option<&str> {
        self.texts
            .get(&PromptTextKey::Checklist(repo.clone(), name.clone()))
            .map(String::as_str)
    }

    /// Renders the rule prompt `id` of `repo`: the text its repository names verbatim, else the catalog text rendered
    /// with `values`.
    ///
    /// # Errors
    /// [`RenderPromptError`] as for [`PromptLoader::render`] when the catalog text is used.
    pub fn render_for_repo(
        &self,
        id: PromptId,
        repo: &RepoName,
        values: &Variables,
    ) -> Result<String, RenderPromptError> {
        let key = match id {
            PromptId::AgentRustDeveloper | PromptId::WorkerAgentRustDeveloper | PromptId::InvestigatorRustDeveloper => {
                PromptTextKey::DeveloperRules(repo.clone())
            }
            PromptId::InvestigatorCodeReview => PromptTextKey::ReviewerRules(repo.clone()),
            PromptId::Clarification => return self.render(id, values),
        };
        if let Some(text) = self.texts.get(&key) {
            return Ok(text.clone());
        }
        self.render(id, values)
    }
}

impl PromptLoader {
    /// Reads and checks every prompt of the catalog from `dir`, in `language`.
    ///
    /// # Errors
    /// [`PromptLoadError`] with every file that is missing, unreadable, too large, not UTF-8 or not valid for its
    /// prompt.
    pub async fn load(dir: &Path, language: &Language) -> Result<Self, PromptLoadError> {
        let mut texts = BTreeMap::new();
        let mut problems = Vec::new();
        for id in PromptId::ALL {
            match load_one(dir, *id, language).await {
                Ok(text) => {
                    texts.insert(PromptTextKey::Catalog(*id), text);
                }
                Err(problem) => problems.push(problem),
            }
        }
        if problems.is_empty() {
            Ok(Self { texts })
        } else {
            Err(PromptLoadError { problems })
        }
    }

    /// Renders `id` with `values`.
    ///
    /// # Errors
    /// [`RenderPromptError::Prompt`] (with [`PromptError::Render`]) when `values` give no value for a variable of
    /// the prompt or one for another; [`RenderPromptError::NotLoaded`] for a loader that holds no text for `id`.
    pub fn render(&self, id: PromptId, values: &Variables) -> Result<String, RenderPromptError> {
        let text = self
            .texts
            .get(&PromptTextKey::Catalog(id))
            .ok_or(RenderPromptError::NotLoaded { id })?;
        id.spec()
            .render(text, values)
            .map_err(|source| RenderPromptError::Prompt { id, source })
    }
}

/// Reads the text of `id` and checks it against the catalog.
async fn load_one(dir: &Path, id: PromptId, language: &Language) -> Result<String, PromptProblem> {
    let spec = id.spec();
    let (path, text) = read_first(dir, id, &spec.candidates(language)).await?;
    // The text has to render with a value for each variable the catalog lists, and with nothing else: the check of
    // the text against the catalog is the check the later rendering will make, with empty values.
    let values = spec
        .variables()
        .iter()
        .try_fold(Variables::new(), |values, name| values.with(name, ""))
        .map_err(|source| PromptProblem::Catalog { id, source })?;
    spec.render(&text, &values)
        .map_err(|source| PromptProblem::Invalid { id, path, source })?;
    Ok(text)
}

/// Reads the first of `candidates` (paths in `dir`) that exists.
///
/// A file that exists but cannot be read is a problem, never a reason to try the next one: a broken translation must
/// not silently turn into English.
async fn read_first(dir: &Path, id: PromptId, candidates: &[PathBuf]) -> Result<(PathBuf, String), PromptProblem> {
    for candidate in candidates {
        let path = dir.join(candidate);
        if let Some(text) = read_file(id, &path).await? {
            return Ok((path, text));
        }
    }
    Err(PromptProblem::Missing {
        id,
        tried: candidates.to_vec(),
    })
}

/// The text of the file at `path`, or `None` when there is no such file.
async fn read_file(id: PromptId, path: &Path) -> Result<Option<String>, PromptProblem> {
    let read_error = |source| PromptProblem::Read {
        id,
        path: path.to_path_buf(),
        source,
    };
    let file = match tokio::fs::File::open(path).await {
        Ok(file) => file,
        // A candidate that is not there is the specified way to fall back to the next one.
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(read_error(source)),
    };
    // `usize` is never wider than `u64` on a platform Rust supports, so the fallback is not reachable.
    let read_limit = u64::try_from(MAX_PROMPT_BYTES).map_or(u64::MAX, |limit| limit.saturating_add(1));
    let mut bytes = Vec::new();
    file.take(read_limit)
        .read_to_end(&mut bytes)
        .await
        .map_err(read_error)?;
    if bytes.len() > MAX_PROMPT_BYTES {
        return Err(PromptProblem::TooLarge {
            id,
            path: path.to_path_buf(),
            limit: MAX_PROMPT_BYTES,
        });
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|source| PromptProblem::NotUtf8 {
            id,
            path: path.to_path_buf(),
            source,
        })
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use agent_core::prompt::{RenderError, TemplateError, VariableName};

    use super::*;

    fn english() -> Language {
        Language::default()
    }

    fn language(text: &str) -> Language {
        Language::from_str(text).unwrap()
    }

    /// The prompts directory of this repository.
    fn repository_prompts() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts")
    }

    /// A valid text for `id`: it uses exactly the variables the catalog lists.
    fn valid_text(id: PromptId) -> String {
        let spec = id.spec();
        let variables: Vec<String> = spec.variables().iter().map(|name| format!("{{{{{name}}}}}")).collect();
        format!("Text of {}. {}\n", spec.path(), variables.join(" "))
    }

    /// A prompts directory with a valid file for every prompt of the catalog.
    fn catalog_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for id in PromptId::ALL {
            write(dir.path(), id.spec().path(), &valid_text(*id));
        }
        dir
    }

    fn write(dir: &Path, relative: &str, text: &str) {
        let path = dir.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn problems_of(result: Result<PromptLoader, PromptLoadError>) -> Vec<PromptProblem> {
        result.unwrap_err().problems
    }

    // Rule: the prompts of this repository are a valid catalog, and each renders to the text of its file.
    #[tokio::test]
    async fn the_prompts_of_the_repository_load_and_render_to_their_files() {
        let loader = PromptLoader::load(&repository_prompts(), &english()).await.unwrap();

        for id in PromptId::ALL {
            let file = std::fs::read_to_string(repository_prompts().join(id.spec().path())).unwrap();
            let values = id
                .spec()
                .variables()
                .iter()
                .fold(Variables::new(), |values, name| values.with(name, "value").unwrap());
            let rendered = loader.render(*id, &values).unwrap();
            assert_eq!(rendered.is_empty(), file.is_empty(), "{id:?}");
            if id.spec().variables().is_empty() {
                assert_eq!(rendered, file, "{id:?}");
            }
        }
    }

    // Rule: a prompt of the model's audience is English, whatever the language of the installation.
    #[tokio::test]
    async fn a_language_does_not_change_the_prompts_models_read() {
        let polish = PromptLoader::load(&repository_prompts(), &language("Polish"))
            .await
            .unwrap();
        let english = PromptLoader::load(&repository_prompts(), &english()).await.unwrap();

        for id in PromptId::ALL {
            let values = Variables::new();
            assert_eq!(
                polish.render(*id, &values).unwrap(),
                english.render(*id, &values).unwrap(),
                "{id:?}"
            );
        }
    }

    // Rule: every file of the catalog is read from the directory that was given.
    #[tokio::test]
    async fn the_texts_come_from_the_given_directory() {
        let dir = catalog_dir();
        write(dir.path(), PromptId::Clarification.spec().path(), "Ask. Then wait.\n");

        let loader = PromptLoader::load(dir.path(), &english()).await.unwrap();

        assert_eq!(
            loader.render(PromptId::Clarification, &Variables::new()).unwrap(),
            "Ask. Then wait.\n"
        );
        assert_eq!(
            loader
                .render(PromptId::InvestigatorCodeReview, &Variables::new())
                .unwrap(),
            valid_text(PromptId::InvestigatorCodeReview)
        );
    }

    // Rule: a missing file is reported with the prompt and where it was looked for — and so is every other problem.
    #[tokio::test]
    async fn every_problem_is_reported_not_only_the_first() {
        let dir = catalog_dir();
        std::fs::remove_file(dir.path().join(PromptId::Clarification.spec().path())).unwrap();
        write(
            dir.path(),
            PromptId::AgentRustDeveloper.spec().path(),
            "Uses {{nothing}} here.",
        );
        write(
            dir.path(),
            PromptId::WorkerAgentRustDeveloper.spec().path(),
            "An unclosed {{placeholder",
        );

        let problems = problems_of(PromptLoader::load(dir.path(), &english()).await);

        assert_eq!(problems.len(), 3, "{problems:?}");
        assert!(
            matches!(&problems[0], PromptProblem::Missing { id: PromptId::Clarification, tried } if tried == &[PathBuf::from("clarification.md")]),
            "{:?}",
            problems[0]
        );
        assert!(
            matches!(
                &problems[1],
                PromptProblem::Invalid { id: PromptId::AgentRustDeveloper, path, source: PromptError::Undeclared { name } }
                    if path == &dir.path().join("agent/rust-developer.md") && *name == VariableName::from_str("nothing").unwrap()
            ),
            "{:?}",
            problems[1]
        );
        assert!(
            matches!(
                &problems[2],
                PromptProblem::Invalid {
                    id: PromptId::WorkerAgentRustDeveloper,
                    source: PromptError::Template(TemplateError::Unclosed { .. }),
                    ..
                }
            ),
            "{:?}",
            problems[2]
        );
    }

    // Rule: a file that is not UTF-8 is a problem of its own.
    #[tokio::test]
    async fn a_file_that_is_not_utf8_is_reported() {
        let dir = catalog_dir();
        std::fs::write(
            dir.path().join(PromptId::Clarification.spec().path()),
            [0xff, 0xfe, b'x'],
        )
        .unwrap();

        let problems = problems_of(PromptLoader::load(dir.path(), &english()).await);

        assert!(
            matches!(
                &problems[..],
                [PromptProblem::NotUtf8 {
                    id: PromptId::Clarification,
                    ..
                }]
            ),
            "{problems:?}"
        );
    }

    // Rule: a file over the bound is refused without being read whole.
    #[tokio::test]
    async fn a_file_over_the_limit_is_reported() {
        let dir = catalog_dir();
        let file = std::fs::File::create(dir.path().join(PromptId::Clarification.spec().path())).unwrap();
        file.set_len(u64::try_from(MAX_PROMPT_BYTES).unwrap() + 1).unwrap();

        let problems = problems_of(PromptLoader::load(dir.path(), &english()).await);

        assert!(
            matches!(&problems[..], [PromptProblem::TooLarge { id: PromptId::Clarification, limit, .. }] if *limit == MAX_PROMPT_BYTES),
            "{problems:?}"
        );
    }

    // Rule: a file that is at the bound is read.
    #[tokio::test]
    async fn a_file_at_the_limit_is_read() {
        let dir = catalog_dir();
        write(
            dir.path(),
            PromptId::Clarification.spec().path(),
            &"a".repeat(MAX_PROMPT_BYTES),
        );

        let loader = PromptLoader::load(dir.path(), &english()).await.unwrap();

        assert_eq!(
            loader.render(PromptId::Clarification, &Variables::new()).unwrap().len(),
            MAX_PROMPT_BYTES
        );
    }

    // Rule: a file that cannot be read is a read problem with its path.
    #[tokio::test]
    async fn a_file_that_cannot_be_read_is_reported() {
        let dir = catalog_dir();
        let path = dir.path().join(PromptId::Clarification.spec().path());
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();

        let problems = problems_of(PromptLoader::load(dir.path(), &english()).await);

        assert!(
            matches!(&problems[..], [PromptProblem::Read { id: PromptId::Clarification, path: found, .. }] if *found == path),
            "{problems:?}"
        );
    }

    // Rule: values that do not fit the prompt are a render error, not a wrong text.
    #[tokio::test]
    async fn rendering_with_a_value_the_prompt_does_not_have_fails() {
        let dir = catalog_dir();
        let loader = PromptLoader::load(dir.path(), &english()).await.unwrap();
        let values = Variables::new().with("extra", "x").unwrap();

        let result = loader.render(PromptId::Clarification, &values);

        assert!(
            matches!(
                &result,
                Err(RenderPromptError::Prompt {
                    id: PromptId::Clarification,
                    source: PromptError::Render(RenderError::Unknown { .. })
                })
            ),
            "{result:?}"
        );
    }

    // Rule: a loader that was not filled from the catalog says so instead of rendering nothing.
    #[test]
    fn rendering_a_prompt_that_was_not_loaded_fails() {
        let loader = PromptLoader { texts: BTreeMap::new() };

        let result = loader.render(PromptId::Clarification, &Variables::new());

        assert!(
            matches!(
                &result,
                Err(RenderPromptError::NotLoaded {
                    id: PromptId::Clarification
                })
            ),
            "{result:?}"
        );
    }

    // Rule: the checklist text a repository names for an agent stage check is held by the loader and returned verbatim,
    // without a second read of the disk.
    #[tokio::test]
    async fn a_checklist_text_of_a_repository_is_held_and_returned_verbatim() {
        let dir = catalog_dir();
        let loader = PromptLoader::load(dir.path(), &english()).await.unwrap();
        let repo = RepoName::from_str("example").unwrap();
        let name = RulesFileName::from_str("changelog.md").unwrap();
        let files = ProjectRuleFiles {
            rules: BTreeMap::from([(
                repo.clone(),
                RepoRuleTexts {
                    developer: None,
                    reviewer: None,
                    follow_ups: Vec::new(),
                    checklists: vec![NamedRuleText {
                        name: name.clone(),
                        text: "does the changelog read?\n".to_owned(),
                    }],
                },
            )]),
        };

        let loader = loader.with_project_rules(&files);

        assert_eq!(loader.checklist(&repo, &name), Some("does the changelog read?\n"));
        assert_eq!(
            loader.checklist(&repo, &RulesFileName::from_str("other.md").unwrap()),
            None
        );
    }

    // ---- the language override ----------------------------------------------------------------------------------

    /// The files a human-facing prompt of the language Polish may come from.
    fn candidates() -> Vec<PathBuf> {
        vec![
            PathBuf::from("lang/polish/harness/notify/done.md"),
            PathBuf::from("harness/notify/done.md"),
        ]
    }

    // Rule: the file of the language wins over English when it exists.
    #[tokio::test]
    async fn the_file_of_the_language_wins() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "harness/notify/done.md", "Done.");
        write(dir.path(), "lang/polish/harness/notify/done.md", "Gotowe.");

        let (path, text) = read_first(dir.path(), PromptId::Clarification, &candidates())
            .await
            .unwrap();

        assert_eq!(
            (path, text),
            (
                dir.path().join("lang/polish/harness/notify/done.md"),
                "Gotowe.".to_owned()
            )
        );
    }

    // Rule: English is the fallback when the language has no file.
    #[tokio::test]
    async fn english_is_the_fallback() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "harness/notify/done.md", "Done.");

        let (path, text) = read_first(dir.path(), PromptId::Clarification, &candidates())
            .await
            .unwrap();

        assert_eq!(
            (path, text),
            (dir.path().join("harness/notify/done.md"), "Done.".to_owned())
        );
    }

    // Rule: a broken file of the language is a problem, never a silent fall back to English.
    #[tokio::test]
    async fn a_file_of_the_language_that_cannot_be_read_is_not_replaced_by_english() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "harness/notify/done.md", "Done.");
        std::fs::create_dir_all(dir.path().join("lang/polish/harness/notify/done.md")).unwrap();

        let result = read_first(dir.path(), PromptId::Clarification, &candidates()).await;

        assert!(matches!(&result, Err(PromptProblem::Read { .. })), "{result:?}");
    }

    // Rule: no file at all lists every place that was tried.
    #[tokio::test]
    async fn no_file_lists_the_candidates() {
        let dir = tempfile::tempdir().unwrap();

        let result = read_first(dir.path(), PromptId::Clarification, &candidates()).await;

        assert!(
            matches!(&result, Err(PromptProblem::Missing { tried, .. }) if *tried == candidates()),
            "{result:?}"
        );
    }
}

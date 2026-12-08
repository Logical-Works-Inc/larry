//! The artifacts a cut download left out (larry#463). `actions/download-artifact` v4.3.0 lists
//! one page of 100 artifacts, while `gh run download` pages the list, so inside the verdict job
//! a full page makes the verdict fetch each artifact the plan names and the download lacks.
//! What it fetches is read and refused by [`super::read`] like the rest.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::Fault;

/// The artifacts one page of the download holds.
const PAGE: usize = 100;

/// The judged run and the `gh` that fetches its artifacts. `larry mutants verdict` builds one
/// from `REPO` and `RUN_ID`; a test names both directly, so no process environment is written.
#[derive(Debug, Clone)]
pub struct Source {
    /// `owner/name`.
    repo: String,
    /// The run's number.
    run: String,
    /// The `gh` program.
    gh: PathBuf,
}

impl Source {
    /// The source naming `repo` and `run`, fetched by the `gh` at `gh`; `None` when either does
    /// not name a repository or a run number, so a value never reaches a command line.
    #[must_use]
    pub fn new(repo: &str, run: &str, gh: impl Into<PathBuf>) -> Option<Self> {
        (is_repo(repo) && is_run(run)).then(|| Self {
            repo: repo.to_owned(),
            run: run.to_owned(),
            gh: gh.into(),
        })
    }

    /// `REPO` and `RUN_ID`, or `None` outside a job that sets both. A value that is not a
    /// repository or a run number is refused before it reaches a command line.
    pub(super) fn from_env() -> Result<Option<Self>, Fault> {
        let (Some(repo), Some(run)) = (std::env::var_os("REPO"), std::env::var_os("RUN_ID")) else {
            return Ok(None);
        };
        match (repo.to_str(), run.to_str()) {
            (Some(repo), Some(run)) => match Self::new(repo, run, "gh") {
                Some(source) => Ok(Some(source)),
                None => Err(Fault::Source),
            },
            (Some(_) | None, _) => Err(Fault::Source),
        }
    }

    /// Downloads the artifact `name` of the run into `into`; `gh` reports on standard error.
    fn fetch(&self, name: &str, into: &Path) -> io::Result<()> {
        let status = Command::new(&self.gh)
            .args(["run", "download", &self.run, "--repo", &self.repo])
            .args(["--name", name, "--dir"])
            .arg(into)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!("gh ended with {status}")))
        }
    }
}

/// Whether `repo` is `owner/name` in the characters GitHub allows, neither part an option.
fn is_repo(repo: &str) -> bool {
    let part = |part: &str| {
        !part.is_empty()
            && !part.starts_with('-')
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    };
    repo.split_once('/')
        .is_some_and(|(owner, name)| part(owner) && part(name))
}

/// Whether `run` is a run number.
fn is_run(run: &str) -> bool {
    !run.is_empty() && run.bytes().all(|byte| byte.is_ascii_digit())
}

/// Fetches each of `names` that is not under `root`, when the download held a full page and
/// `source` names the judged run. `held` is what the download left under `root`; the caller
/// bounds `names` by the default branch's shard cap.
pub(super) fn missing(
    root: &Path,
    held: usize,
    names: &[String],
    source: Option<&Source>,
) -> Result<(), Fault> {
    if held < PAGE {
        return Ok(());
    }
    let Some(source) = source else {
        return Ok(());
    };
    for name in names {
        let into = root.join(name);
        let fetched = match std::fs::symlink_metadata(&into) {
            Ok(_) => continue,
            Err(cause) if cause.kind() == io::ErrorKind::NotFound => source.fetch(name, &into),
            Err(cause) => Err(cause),
        };
        fetched.map_err(|cause| Fault::Fetch {
            name: name.clone(),
            cause,
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Source, is_repo, is_run};

    /// Only `owner/name` and a run number name a source, so no value reaches a command line.
    #[test]
    fn source_new_admits_only_a_repository_and_a_run_number() {
        assert!(Source::new("o/r", "7", "gh").is_some());
        for repo in ["o", "/r", "o/", "-o/r", "o/r/s", "o /r", ""] {
            assert!(Source::new(repo, "7", "gh").is_none(), "{repo:?}");
        }
        for run in ["", "7; true", "x", "-7", " 7"] {
            assert!(Source::new("o/r", run, "gh").is_none(), "{run:?}");
        }
        assert!(
            is_repo("a.b/c_d-e"),
            "dots, underscores and dashes are allowed"
        );
        assert!(is_run("0"), "zero is a run number");
    }
}

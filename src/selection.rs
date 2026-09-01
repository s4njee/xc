//! Shared archive-member selection for list, test, and extract.
//!
//! Selection is deliberately evaluated against the normalized name stored in
//! the archive, before `--strip-components`.  Callers must still validate the
//! complete archive before using the result; this module only answers whether
//! an already-validated member should be processed.

use crate::error::Error;
use crate::source;
use globset::{Glob, GlobSet, GlobSetBuilder};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Decision {
    Include,
    Excluded,
    NotSelected,
}

#[derive(Debug, Clone)]
pub(crate) struct Selection {
    includes: GlobSet,
    excludes: GlobSet,
    exact: Vec<PathBuf>,
}

impl Selection {
    pub(crate) fn from_cli(
        includes: &[String],
        members: &[String],
        members_from: &[PathBuf],
        null_delimited: bool,
        excludes: &[String],
        exclude_from: &[PathBuf],
    ) -> Result<Self, Error> {
        let mut exact = Vec::new();
        for member in members {
            exact.push(normalize_selector(Path::new(member))?);
        }
        for file in members_from {
            for member in read_members(file, null_delimited)? {
                exact.push(normalize_selector(&member)?);
            }
        }

        Ok(Self {
            includes: build_globs(includes, "--include")?,
            excludes: source::exclude_set(excludes, exclude_from)?,
            exact,
        })
    }

    pub(crate) fn has_positive_selection(&self) -> bool {
        !self.includes.is_empty() || !self.exact.is_empty()
    }

    pub(crate) fn decision(&self, path: &Path) -> Decision {
        // Exclusion always wins.  Otherwise, if any positive selector exists,
        // an entry must match either an include glob or an exact member.
        if self.excludes.is_match(path) {
            return Decision::Excluded;
        }
        if !self.has_positive_selection()
            || self.includes.is_match(path)
            || self.exact.iter().any(|member| member == path)
        {
            Decision::Include
        } else {
            Decision::NotSelected
        }
    }

    /// Confirm every exact request named a real archive member.  The caller
    /// supplies names from the complete structural validation pass, so an
    /// unsafe archive member is reported before this check.
    pub(crate) fn validate_exact_requests(&self, members: &HashSet<PathBuf>) -> Result<(), Error> {
        for member in &self.exact {
            if !members.contains(member) {
                return Err(Error::usage(format!(
                    "requested member '{}' was not found",
                    member.display()
                )));
            }
            if self.excludes.is_match(member) {
                eprintln!(
                    "xc: requested member '{}' was excluded by --exclude",
                    member.display()
                );
            }
        }
        Ok(())
    }
}

fn normalize_selector(path: &Path) -> Result<PathBuf, Error> {
    crate::archive::sanitize::normalize_member(path)
        .map_err(|error| Error::usage(format!("invalid member selector: {error}")))
}

fn read_members(path: &Path, null_delimited: bool) -> Result<Vec<PathBuf>, Error> {
    source::read_file_list(path, null_delimited, true)
}

fn build_globs(patterns: &[String], flag: &str) -> Result<GlobSet, Error> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        let pattern = pattern.replace('\\', "/");
        let glob = Glob::new(&pattern)
            .map_err(|e| Error::usage(format!("invalid {flag} pattern '{pattern}': {e}")))?;
        builder.add(glob);
        // Match a basename pattern at any depth, consistently with the
        // existing --exclude behavior used during source walking.
        if !pattern.contains('/') && !pattern.starts_with("**") {
            let nested = format!("**/{pattern}");
            if let Ok(glob) = Glob::new(&nested) {
                builder.add(glob);
            }
        }
    }
    builder
        .build()
        .map_err(|e| Error::usage(format!("invalid {flag} pattern: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selection(args: &[&str], excludes: &[&str]) -> Selection {
        Selection::from_cli(
            &args.iter().map(|s| (*s).to_string()).collect::<Vec<_>>(),
            &[],
            &[],
            false,
            &excludes
                .iter()
                .map(|s| (*s).to_string())
                .collect::<Vec<_>>(),
            &[],
        )
        .unwrap()
    }

    #[test]
    fn exclude_wins_and_basename_includes_match_nested_paths() {
        let selection = selection(&["*.txt"], &["secret.txt"]);
        assert_eq!(
            selection.decision(Path::new("dir/ok.txt")),
            Decision::Include
        );
        assert_eq!(
            selection.decision(Path::new("dir/secret.txt")),
            Decision::Excluded
        );
        assert_eq!(
            selection.decision(Path::new("dir/ok.log")),
            Decision::NotSelected
        );
    }

    #[test]
    fn exact_requests_are_checked_against_normalized_names() {
        let selection =
            Selection::from_cli(&[], &["./dir\\file.txt".to_string()], &[], false, &[], &[])
                .unwrap();
        let mut members = HashSet::new();
        members.insert(PathBuf::from("dir/file.txt"));
        selection.validate_exact_requests(&members).unwrap();
    }
}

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
pub enum Decision {
    Include,
    Excluded,
    NotSelected,
}

#[derive(Debug, Clone)]
pub struct Selection {
    includes: GlobSet,
    excludes: GlobSet,
    exact: Vec<PathBuf>,
    /// The include patterns as written, kept only so an unmatched one can be
    /// named.  Each entry is compiled into `includes` as its own `GlobSet`
    /// so a pattern can be tested on its own.
    include_patterns: Vec<(String, GlobSet)>,
    require_match: bool,
}

impl Selection {
    pub fn from_cli(
        includes: &[String],
        members: &[String],
        members_from: &[PathBuf],
        null_delimited: bool,
        excludes: &[String],
        exclude_from: &[PathBuf],
        require_match: bool,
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

        // Only built when it will be used: the per-pattern sets exist to
        // report *which* selector matched nothing, which is a question only
        // `--require-match` asks.
        let mut include_patterns = Vec::new();
        if require_match {
            for pattern in includes {
                include_patterns.push((
                    pattern.clone(),
                    build_globs(std::slice::from_ref(pattern), "--include")?,
                ));
            }
        }

        Ok(Self {
            includes: build_globs(includes, "--include")?,
            excludes: source::exclude_set(excludes, exclude_from)?,
            exact,
            include_patterns,
            require_match,
        })
    }

    pub fn has_positive_selection(&self) -> bool {
        !self.includes.is_empty() || !self.exact.is_empty()
    }

    pub fn decision(&self, path: &Path) -> Decision {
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
    ///
    /// Under `--require-match` (U11's `--only`) an include glob that matched
    /// no member is reported the same way.  Without it, a glob that matches
    /// nothing restored nothing and exited 0 — which is how an exact name
    /// containing `[`, `*`, `?` or `{` used to vanish silently.
    pub fn validate_exact_requests(&self, members: &HashSet<PathBuf>) -> Result<(), Error> {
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
        if self.require_match {
            for (pattern, set) in &self.include_patterns {
                if !members.iter().any(|member| set.is_match(member)) {
                    return Err(Error::usage(unmatched_pattern_message(pattern)));
                }
            }
        }
        Ok(())
    }
}

/// U11: name the pattern that matched nothing, and — when it looks like an
/// exact name that merely happens to contain glob syntax — point at the
/// spelling that takes it literally.
fn unmatched_pattern_message(pattern: &str) -> String {
    let literal = pattern.contains(['[', '{']);
    let mut message = format!("no archive member matched '{pattern}'");
    if literal {
        message.push_str(&format!(
            "; --only reads it as a glob, so a member named exactly that needs the classic spelling `--member {}`",
            crate::shell::quote(Path::new(pattern)),
        ));
    }
    message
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
            false,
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
        let selection = Selection::from_cli(
            &[],
            &["./dir\\file.txt".to_string()],
            &[],
            false,
            &[],
            &[],
            false,
        )
        .unwrap();
        let mut members = HashSet::new();
        members.insert(PathBuf::from("dir/file.txt"));
        selection.validate_exact_requests(&members).unwrap();
    }
}

//! Matching flags are recorded when the option or operand is encountered.
//! Use Unix filename bytes, including non-UTF-8 names in the C locale.
use anyhow::Result;
use std::ffi::{CStr, CString};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

// GNU fnmatch(3) extension. libc does not expose it on Linux.
const FNM_LEADING_DIR: libc::c_int = 1 << 3;

#[derive(Clone, Copy, Default)]
pub(super) struct MatchOptions {
    pub anchored: Option<bool>,
    pub wildcards: Option<bool>,
    pub no_match_slash: bool,
    pub ignore_case: bool,
}

#[derive(Clone, Copy)]
pub(super) struct Rules {
    anchored: bool,
    glob: bool,
    pathname: bool,
    nocase: bool,
    descendants: bool,
}

impl MatchOptions {
    pub fn resolve(self, exclusion: bool, descendants: bool) -> Rules {
        Rules {
            anchored: self.anchored.unwrap_or(!exclusion),
            glob: self.wildcards.unwrap_or(exclusion),
            pathname: self.no_match_slash,
            nocase: self.ignore_case,
            descendants,
        }
    }
}

impl Rules {
    pub(super) const IGNORE_FILE: Self = Self {
        anchored: true,
        glob: true,
        pathname: true,
        nocase: false,
        descendants: false,
    };

    pub fn new_descendants(self) -> Self {
        Self {
            descendants: true,
            ..self
        }
    }
}

pub(super) struct Pattern {
    literal: CString,
    rules: Rules,
}

impl Pattern {
    pub fn new(bytes: &[u8], rules: Rules) -> Result<Self> {
        Ok(Self {
            literal: CString::new(bytes)?,
            rules,
        })
    }

    pub fn operand(path: &Path, rules: Rules) -> Result<Self> {
        Self::new(member_bytes(path), rules)
    }

    pub fn matches_path(&self, path: &Path) -> bool {
        self.matches(member_bytes(path))
    }

    pub fn matches(&self, name: &[u8]) -> bool {
        if self.rules.glob {
            CString::new(name).is_ok_and(|name| self.matches_cstr(&name))
        } else {
            self.candidates(name)
                .any(|candidate| self.literal_matches(candidate))
        }
    }

    // Share the candidate CString across all wildcard exclusions for a member.
    pub fn matches_cstr(&self, name: &CStr) -> bool {
        if !self.rules.glob {
            return self.matches(name.to_bytes());
        }
        let mut flags = 0;
        if self.rules.pathname {
            flags |= libc::FNM_PATHNAME;
        }
        if self.rules.nocase {
            flags |= libc::FNM_CASEFOLD;
        }
        if self.rules.descendants {
            flags |= FNM_LEADING_DIR;
        }
        let bytes = name.to_bytes();
        self.candidates(bytes).any(|candidate| {
            // SAFETY: Each candidate is a suffix of name, hence has the
            // same final NUL. Both pointers live through the fnmatch call.
            unsafe {
                libc::fnmatch(
                    self.literal.as_ptr(),
                    name.as_ptr().add(bytes.len() - candidate.len()),
                    flags,
                ) == 0
            }
        })
    }

    fn candidates<'a>(&self, name: &'a [u8]) -> impl Iterator<Item = &'a [u8]> {
        std::iter::once(name).chain(
            name.iter()
                .enumerate()
                .filter(move |&(i, &byte)| {
                    !self.rules.anchored && byte == b'/' && name.get(i + 1) != Some(&b'/')
                })
                .map(move |(i, _)| &name[i + 1..]),
        )
    }

    fn literal_matches(&self, name: &[u8]) -> bool {
        let pattern = self.literal.as_bytes();
        let Some(prefix) = name.get(..pattern.len()) else {
            return false;
        };
        let accepts_tail = prefix.len() == name.len()
            || self.rules.descendants && name.get(prefix.len()) == Some(&b'/');
        let equal = if self.rules.nocase {
            prefix.eq_ignore_ascii_case(pattern)
        } else {
            prefix == pattern
        };
        accepts_tail && equal
    }
}

pub(super) fn excluded(patterns: &[Pattern], name: &[u8]) -> bool {
    !patterns.is_empty()
        && CString::new(name)
            .is_ok_and(|name| patterns.iter().any(|pattern| pattern.matches_cstr(&name)))
}

pub(super) fn member_bytes(path: &Path) -> &[u8] {
    let bytes = path.as_os_str().as_bytes();
    let end = bytes
        .iter()
        .rposition(|&b| b != b'/')
        .map_or(bytes.len().min(1), |i| i + 1);
    &bytes[..end]
}

pub(super) fn ignore_lines(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes
        .split(|&b| b == b'\n')
        .map(<[u8]>::trim_ascii_end)
        .filter(|line| !line.is_empty())
}

pub(super) fn ignore_text(line: &[u8]) -> Option<&[u8]> {
    let line = line.trim_ascii_start();
    (!line.is_empty() && line[0] != b'#')
        .then(|| line.strip_prefix(b"\\#").map_or(line, |_| &line[1..]))
}

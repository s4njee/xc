//! Directory-local exclusions and GNU tar's built-in exclusion families.
use super::names::{self, MatchOptions, Pattern, Rules};
use anyhow::{Context, Result, ensure};
use std::ffi::CString;
use std::fs::OpenOptions;
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use xc_core::entry::{WalkDecision, WalkMember, atime};

pub(super) const BACKUPS: &[&[u8]] = &[b".#*", b"*~", b"#*#"];
pub(super) const VCS: &[&[u8]] = &[
    b"CVS",
    b".cvsignore",
    b"RCS",
    b"SCCS",
    b".svn",
    b".git",
    b".gitignore",
    b".gitattributes",
    b".gitmodules",
    b".arch-ids",
    b"{arch}",
    b"=RELEASE-ID",
    b"=meta-update",
    b"=update",
    b".bzr",
    b".bzrignore",
    b".bzrtags",
    b".hg",
    b".hgignore",
    b".hgtags",
    b"_darcs",
];
const IGNORE_NAMES: [&str; 4] = [".cvsignore", ".gitignore", ".bzrignore", ".hgignore"];
const CACHE_SIGNATURE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";

#[derive(Clone, Copy)]
pub(super) enum TagMode {
    KeepTag,
    DropTree,
    KeepDirectory,
}

#[derive(Default)]
pub(super) struct DirectoryRules {
    tags: Vec<Tag>,
    ignores: Vec<IgnoreSpec>,
}

#[derive(Clone, Copy, Default)]
pub(super) struct RuleCounts {
    tags: usize,
    ignores: usize,
}

pub(super) struct RuleView<'a> {
    tags: &'a [Tag],
    ignores: &'a [IgnoreSpec],
}

struct Tag {
    file: PathBuf,
    mode: TagMode,
    cache: bool,
}

struct IgnoreSpec {
    file: PathBuf,
    kind: IgnoreKind,
    inherited: bool,
}

#[derive(Clone, Copy)]
enum IgnoreKind {
    Cvs,
    Git,
    Bazaar,
    Mercurial,
}

impl IgnoreKind {
    fn from_file(path: &Path) -> Self {
        match path.as_os_str().as_bytes() {
            b".cvsignore" => Self::Cvs,
            b".bzrignore" => Self::Bazaar,
            b".hgignore" => Self::Mercurial,
            _ => Self::Git,
        }
    }
}

impl DirectoryRules {
    pub fn counts(&self) -> RuleCounts {
        RuleCounts {
            tags: self.tags.len(),
            ignores: self.ignores.len(),
        }
    }

    pub fn view(&self, counts: RuleCounts) -> RuleView<'_> {
        RuleView {
            tags: &self.tags[..counts.tags],
            ignores: &self.ignores[..counts.ignores],
        }
    }

    pub fn tag(&mut self, name: PathBuf, mode: TagMode, cache: bool) -> Result<()> {
        check_name(&name)?;
        self.tags.push(Tag {
            file: name,
            mode,
            cache,
        });
        Ok(())
    }

    pub fn add_cache(&mut self, mode: TagMode) -> Result<()> {
        self.tag(PathBuf::from("CACHEDIR.TAG"), mode, true)
    }

    pub fn ignore(&mut self, name: PathBuf) -> Result<()> {
        check_name(&name)?;
        let kind = IgnoreKind::from_file(&name);
        // GNU tar 1.35 uses the file syntax's propagation flag for named
        // ignore files under both --exclude-ignore spellings.
        let inherited = !matches!(kind, IgnoreKind::Cvs);
        self.ignores.push(IgnoreSpec {
            file: name,
            kind,
            inherited,
        });
        Ok(())
    }

    pub fn add_vcs_ignores(&mut self) {
        for name in IGNORE_NAMES {
            let file = PathBuf::from(name);
            let kind = IgnoreKind::from_file(&file);
            self.ignores.push(IgnoreSpec {
                file,
                kind,
                inherited: true,
            });
        }
    }
}

fn check_name(path: &Path) -> Result<()> {
    ensure!(
        !path.as_os_str().is_empty()
            && path
                .components()
                .all(|c| matches!(c, Component::Normal(_) | Component::CurDir)),
        "exclusion file must be relative to the directory being scanned"
    );
    Ok(())
}

pub(super) fn builtins(patterns: &[&[u8]], backup: bool) -> Result<Vec<Pattern>> {
    let rules = MatchOptions::default().resolve(true, !backup);
    patterns
        .iter()
        .map(|pat| Pattern::new(pat, rules))
        .collect()
}

struct Regex(Box<libc::regex_t>);

impl Regex {
    fn new(bytes: &[u8], descendants: bool) -> Option<Self> {
        let mut pattern = bytes.to_vec();
        if descendants {
            pattern.extend_from_slice(b"(/.*)?");
        }
        let pattern = CString::new(pattern).ok()?;
        let mut regex = Box::<libc::regex_t>::new_uninit();
        // SAFETY: The buffer is writable and used only if compilation initializes it.
        let status = unsafe {
            libc::regcomp(
                regex.as_mut_ptr(),
                pattern.as_ptr(),
                libc::REG_EXTENDED | libc::REG_NOSUB,
            )
        };
        (status == 0).then(|| Self(unsafe { regex.assume_init() }))
    }

    fn matches(&self, name: &[u8]) -> bool {
        CString::new(name).is_ok_and(|name| {
            // SAFETY: The expression was compiled, and REG_NOSUB requires no match array.
            unsafe { libc::regexec(&*self.0, name.as_ptr(), 0, std::ptr::null_mut(), 0) == 0 }
        })
    }
}

impl Drop for Regex {
    fn drop(&mut self) {
        // SAFETY: Only a successfully compiled expression is kept in this wrapper.
        unsafe { libc::regfree(&mut *self.0) }
    }
}

enum Test {
    Glob(Pattern),
    Regex(Regex),
}

impl Test {
    fn matches(&self, name: &[u8]) -> bool {
        match self {
            Self::Glob(pattern) => pattern.matches(name),
            Self::Regex(regex) => regex.matches(name),
        }
    }
}

struct IgnoreFile {
    inherited: bool,
    patterns: Vec<(Test, bool)>,
}

impl IgnoreSpec {
    fn read(&self, directory: &Path) -> Result<Option<IgnoreFile>> {
        let path = directory.join(&self.file);
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
        };
        ensure!(
            file.metadata()?.is_file(),
            "ignore file {} is not a regular file",
            path.display()
        );
        let mut bytes = Vec::new();
        io::BufReader::new(file)
            .read_to_end(&mut bytes)
            .with_context(|| format!("reading {}", path.display()))?;
        let mut patterns = Vec::new();
        let mut hg_regex = true;
        for line in names::ignore_lines(&bytes) {
            let mut include = false;
            let mut descendants = false;
            let (pattern, regex) = match self.kind {
                IgnoreKind::Cvs => {
                    if let Some(words) = shlex::bytes::split(line) {
                        for word in words {
                            patterns.push((
                                Test::Glob(Pattern::new(&word, Rules::IGNORE_FILE)?),
                                false,
                            ));
                        }
                    }
                    continue;
                }
                IgnoreKind::Git => {
                    let Some(pattern) = names::ignore_text(line) else {
                        continue;
                    };
                    (pattern, false)
                }
                IgnoreKind::Bazaar => {
                    let pattern = line.trim_ascii_start();
                    if pattern.is_empty() || pattern[0] == b'#' {
                        continue;
                    }
                    let pattern = if let Some(exact) = pattern.strip_prefix(b"!!") {
                        exact
                    } else if let Some(include_pattern) = pattern.strip_prefix(b"!") {
                        include = true;
                        include_pattern
                    } else {
                        pattern
                    };
                    pattern
                        .strip_prefix(b"RE:")
                        .map_or((pattern, false), |rule| (rule, true))
                }
                IgnoreKind::Mercurial => {
                    let pattern = line.trim_ascii_start();
                    if pattern.is_empty() || pattern[0] == b'#' {
                        continue;
                    }
                    if let Some(syntax) = pattern.strip_prefix(b"syntax:") {
                        match syntax.trim_ascii_start() {
                            b"glob" => hg_regex = false,
                            b"regexp" => hg_regex = true,
                            _ => {}
                        }
                        continue;
                    }
                    descendants = pattern.ends_with(b"/");
                    let last = if hg_regex {
                        pattern
                            .iter()
                            .rposition(|&b| b != b'/')
                            .map_or(0, |i| i + 1)
                    } else {
                        pattern.len() - usize::from(descendants)
                    };
                    (&pattern[..last], hg_regex)
                }
            };
            let test = if regex {
                let Some(test) = Regex::new(pattern, descendants) else {
                    continue;
                };
                Test::Regex(test)
            } else {
                let rules = if descendants {
                    Rules::IGNORE_FILE.new_descendants()
                } else {
                    Rules::IGNORE_FILE
                };
                Test::Glob(Pattern::new(pattern, rules)?)
            };
            patterns.push((test, include));
        }
        Ok(Some(IgnoreFile {
            inherited: self.inherited,
            patterns,
        }))
    }
}

impl IgnoreFile {
    fn matches(&self, name: &[u8]) -> bool {
        let no_dot = {
            let mut name = name;
            while let Some(rest) = name.strip_prefix(b"./") {
                name = rest;
            }
            name
        };
        let basename = name.rsplit(|&byte| byte == b'/').next().unwrap_or(name);
        [name, no_dot, basename].into_iter().any(|candidate| {
            self.patterns
                .iter()
                .rev()
                .find(|(test, _)| test.matches(candidate))
                .is_some_and(|(_, include)| !include)
        })
    }
}

struct Frame {
    depth: usize,
    ignores: Vec<IgnoreFile>,
}

pub(super) struct WalkFilter<'a> {
    globals: &'a [Pattern],
    directories: RuleView<'a>,
    absolute: bool,
    verbose: bool,
    atime: atime::Mode,
    follow_symlinks: bool,
    frames: Vec<Frame>,
}

impl<'a> WalkFilter<'a> {
    pub fn new(
        globals: &'a [Pattern],
        directories: RuleView<'a>,
        absolute: bool,
        verbose: bool,
        atime: atime::Mode,
        follow_symlinks: bool,
    ) -> Self {
        Self {
            globals,
            directories,
            absolute,
            verbose,
            atime,
            follow_symlinks,
            frames: Vec::new(),
        }
    }

    pub fn visit(&mut self, member: WalkMember<'_>) -> Result<WalkDecision> {
        let absolute;
        let name = if self.absolute {
            absolute = Path::new("/").join(member.path);
            &absolute
        } else {
            member.path
        };
        let bytes = names::member_bytes(name);
        if !member.directory {
            self.frames.retain(|frame| frame.depth < member.depth);
            if names::excluded(self.globals, bytes)
                || self.frames.iter().rev().any(|frame| {
                    frame.ignores.iter().any(|ignore| {
                        (ignore.inherited || frame.depth + 1 == member.depth)
                            && ignore.matches(bytes)
                    })
                })
            {
                return Ok(WalkDecision::Skip);
            }
            return Ok(WalkDecision::Include);
        }

        for tag in self.directories.tags.iter().rev() {
            let mut flags = libc::O_NONBLOCK;
            if self.atime == atime::Mode::System && !self.follow_symlinks {
                flags |= libc::O_NOFOLLOW;
            }
            if let Ok(mut candidate) = self.atime.open(&member.disk.join(&tag.file), flags) {
                if tag.cache {
                    let mut signature = [0; CACHE_SIGNATURE.len()];
                    if candidate.read_exact(&mut signature).is_err() || signature != CACHE_SIGNATURE
                    {
                        continue;
                    }
                }
                if !member.can_descend && !matches!(tag.mode, TagMode::DropTree) {
                    break;
                }
                if self.verbose {
                    let outcome = if matches!(tag.mode, TagMode::DropTree) {
                        "directory not dumped"
                    } else {
                        "contents not dumped"
                    };
                    let slash = if member.path.as_os_str().as_bytes().ends_with(b"/") {
                        ""
                    } else {
                        "/"
                    };
                    eprintln!(
                        "xct: {}{slash}: contains a cache directory tag {}; {outcome}",
                        member.path.display(),
                        tag.file.display()
                    );
                }
                return Ok(match tag.mode {
                    TagMode::KeepTag => WalkDecision::OnlyChild(tag.file.clone()),
                    TagMode::KeepDirectory => WalkDecision::KeepDirectory,
                    TagMode::DropTree => WalkDecision::Skip,
                });
            }
        }

        if member.can_descend && !self.directories.ignores.is_empty() {
            let mut ignores = Vec::new();
            for spec in self.directories.ignores {
                if let Some(file) = spec.read(member.disk)? {
                    ignores.push(file);
                }
            }
            if !ignores.is_empty() {
                self.frames.push(Frame {
                    depth: member.depth,
                    ignores,
                });
            }
        }
        Ok(WalkDecision::Include)
    }
}

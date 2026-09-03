use crate::error::Error;
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

const MAX_PLANNED_MEMBERS: usize = 1_000_000;
const MAX_PLANNED_PATH_BYTES: usize = 64 * 1024 * 1024;

/// Bounded structural plan for an archive restore.  It is deliberately kept
/// separate from the actual writer: every member name and declared shape is
/// accepted before extraction begins materializing member data.
pub(crate) struct MemberPlan {
    /// Doubles as the archive's member list. `MemberValidator` used to keep
    /// its own `HashSet<PathBuf>` alongside this one holding exactly the same
    /// paths, which cost a second allocation, a second hash and a second
    /// table of one entry per member.
    exact: HashSet<PathBuf>,
    portable: HashSet<String>,
    members: usize,
    path_bytes: usize,
}

impl MemberPlan {
    pub(crate) fn new() -> Self {
        Self {
            exact: HashSet::new(),
            portable: HashSet::new(),
            members: 0,
            path_bytes: 0,
        }
    }

    pub(crate) fn add(&mut self, rel: &Path) -> Result<(), Error> {
        self.members += 1;
        if self.members > MAX_PLANNED_MEMBERS {
            return Err(Error::corrupt(format!(
                "archive has more than {MAX_PLANNED_MEMBERS} members; refusing an unbounded restore plan"
            )));
        }
        self.path_bytes += rel.as_os_str().len();
        if self.path_bytes > MAX_PLANNED_PATH_BYTES {
            return Err(Error::corrupt(format!(
                "archive member names exceed the {} MiB validation-plan limit",
                MAX_PLANNED_PATH_BYTES / (1024 * 1024)
            )));
        }
        if !self.exact.insert(rel.to_path_buf()) {
            return Err(Error::unsafe_path(
                rel,
                "duplicate normalized archive member",
            ));
        }
        let portable = portable_collision_key(rel);
        if !self.portable.insert(portable) {
            return Err(Error::unsafe_path(
                rel,
                "collides with another member after case-folding or Unicode normalization",
            ));
        }
        Ok(())
    }

    /// Every member accepted so far.
    pub(crate) fn members(&self) -> &HashSet<PathBuf> {
        &self.exact
    }

    pub(crate) fn into_members(self) -> HashSet<PathBuf> {
        self.exact
    }
}

fn portable_collision_key(path: &Path) -> String {
    // NFC normalization and Unicode case folding are both identity operations
    // on ASCII, which is what nearly every member name is. Taking the fast
    // path avoids two passes over the string and two extra allocations per
    // member.
    let text = path.to_string_lossy();
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    use unicode_normalization::UnicodeNormalization;
    text.nfc().collect::<String>().to_lowercase()
}

/// Whether a path component is a Windows reserved device name.
///
/// Checked without allocating: the old form built an upper-cased `String` for
/// every component of every member just to compare it against seven short
/// literals. Reserved names are 3, 4 or 6 bytes, so a length test rejects
/// essentially every real component before it looks at the contents.
fn is_reserved_device_name(component: &str) -> bool {
    let stem = component
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches([' ', '.']);
    let bytes = stem.as_bytes();
    match bytes.len() {
        3 => {
            stem.eq_ignore_ascii_case("CON")
                || stem.eq_ignore_ascii_case("PRN")
                || stem.eq_ignore_ascii_case("AUX")
                || stem.eq_ignore_ascii_case("NUL")
        }
        4 => {
            (bytes[..3].eq_ignore_ascii_case(b"COM") || bytes[..3].eq_ignore_ascii_case(b"LPT"))
                && matches!(bytes[3], b'1'..=b'9')
        }
        6 => stem.eq_ignore_ascii_case("CLOCK$"),
        _ => false,
    }
}

/// Convert the separator spelling used by archive formats into a portable
/// relative path and reject Windows-only escape and device forms even when xc
/// is running on Unix.
pub fn normalize_member(path: &Path) -> Result<PathBuf, Error> {
    if path.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(Error::unsafe_path(path, "path contains NUL"));
    }
    let Some(text) = path.to_str() else {
        // Non-UTF-8 Unix paths can still be represented by tar. They cannot
        // spell the ASCII-only Windows prefixes or reserved device names.
        return sanitize_member(path);
    };
    // Backslashes are vanishingly rare in real member names, so only pay for
    // a rewritten copy of the path when there is actually one to rewrite.
    let portable: std::borrow::Cow<'_, str> = if text.contains('\\') {
        std::borrow::Cow::Owned(text.replace('\\', "/"))
    } else {
        std::borrow::Cow::Borrowed(text)
    };
    if portable.starts_with("//") {
        return Err(Error::unsafe_path(path, "Windows UNC path"));
    }
    if portable.as_bytes().get(1).is_some_and(|byte| *byte == b':')
        && portable.as_bytes()[0].is_ascii_alphabetic()
    {
        return Err(Error::unsafe_path(path, "Windows drive prefix"));
    }
    for component in portable.split('/') {
        if is_reserved_device_name(component) {
            return Err(Error::unsafe_path(path, "Windows reserved device name"));
        }
    }
    sanitize_member(Path::new(portable.as_ref()))
}

/// Normalize a symlink target while retaining `..` components for the caller's
/// containment check.
pub fn normalize_link_target(path: &Path) -> Result<PathBuf, Error> {
    if path.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(Error::unsafe_path(path, "link target contains NUL"));
    }
    let Some(text) = path.to_str() else {
        return Ok(path.to_path_buf());
    };
    let portable = text.replace('\\', "/");
    if portable.starts_with("//")
        || (portable.as_bytes().get(1) == Some(&b':')
            && portable.as_bytes()[0].is_ascii_alphabetic())
    {
        return Err(Error::unsafe_path(path, "Windows absolute link target"));
    }
    Ok(PathBuf::from(portable))
}

/// The archive's own root directory, as stored by `tar -C dir -cf x.tar .`.
///
/// GNU and BSD tar both record the sourced directory itself as a `./`
/// member. That entry names no member at all: a directory there *is* the
/// destination being restored, while anything else named `.` (a file, a
/// link) is still refused by the caller.
///
/// Absolute, drive-prefixed, and UNC names are never roots — those stay
/// refused by the normalizer.
pub fn is_archive_root_name(path: &Path) -> bool {
    let Some(text) = path.to_str() else {
        // Non-UTF-8 member names take the non-Unicode path in
        // `normalize_member`; only an empty one can be root-like, since
        // `.` itself is ASCII.
        return path.as_os_str().is_empty();
    };
    if text.starts_with('/') || text.starts_with("\\\\") {
        return false;
    }
    if text.len() >= 2 && text.as_bytes()[1] == b':' && text.as_bytes()[0].is_ascii_alphabetic() {
        return false;
    }
    // Fold separators exactly like `normalize_member` so `.\` agrees
    // with `./`.
    text.replace('\\', "/")
        .split('/')
        .all(|c| c.is_empty() || c == ".")
}

/// Either the archive's root or a normal member name.
pub enum RootOrMember {
    /// `./`, `.`, or empty: the archive's own root, not a member.
    Root,
    Member(PathBuf),
}

/// Like `normalize_member`, but recognizing the archive's own root instead
/// of refusing it. The caller still decides by entry type: a directory
/// there is the destination root, anything else is refused.
pub fn normalize_member_or_root(path: &Path) -> Result<RootOrMember, Error> {
    if is_archive_root_name(path) {
        return Ok(RootOrMember::Root);
    }
    normalize_member(path).map(RootOrMember::Member)
}

/// Return a relative path with no `..`, prefixes, or root.
///
/// This is the member-name check. Callers still have to confirm the resolved
/// output path stays inside the destination after symlink resolution.
pub fn sanitize_member(path: &Path) -> Result<PathBuf, Error> {
    if path.as_os_str().is_empty() {
        return Err(Error::unsafe_path(path, "empty path"));
    }
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::Prefix(_) => {
                return Err(Error::unsafe_path(path, "Windows drive prefix"));
            }
            Component::RootDir => {
                return Err(Error::unsafe_path(path, "absolute path"));
            }
            Component::CurDir => continue,
            Component::ParentDir => {
                return Err(Error::unsafe_path(path, "path contains '..'"));
            }
            Component::Normal(part) => {
                if part.is_empty() {
                    return Err(Error::unsafe_path(path, "empty path component"));
                }
                out.push(part);
            }
        }
    }
    if out.as_os_str().is_empty() {
        return Err(Error::unsafe_path(path, "empty path"));
    }
    Ok(out)
}

/// Strip the first `n` normal components. `None` means the path vanished.
///
/// A leading `./` counts as a stripped component, matching bsdtar and GNU
/// tar: `--strip-components=1` on `./a.txt` restores `a.txt`, not nothing.
/// (U8: `tar -cf x.tar .` archives name every member that way.) Paths that
/// reach here have already passed the normalizer, so no `..`, prefix, or
/// root can hide among the components.
pub fn strip_components(path: &Path, n: u32) -> Option<PathBuf> {
    if n == 0 {
        return Some(path.to_path_buf());
    }
    let mut skip = n;
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::Normal(_) if skip > 0 => skip -= 1,
            Component::Normal(part) => out.push(part),
            // The current directory is not a component worth keeping, but
            // it is one worth counting when stripping still owes levels:
            // that is what makes a leading `./` the first stripped
            // component rather than invisible to the count.
            Component::CurDir if skip > 0 => skip -= 1,
            Component::CurDir => {}
            _ => return None,
        }
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Lexically resolve `target` against `base` and require the result to stay
/// inside `root` (both `base` and `root` should already be canonical).
pub fn resolve_link_inside(root: &Path, base: &Path, target: &Path) -> Result<PathBuf, Error> {
    if target.is_absolute() {
        return Err(Error::unsafe_path(
            target,
            "symlink/hardlink target is absolute",
        ));
    }
    let mut stack: Vec<Component<'_>> = base.components().collect();
    for c in target.components() {
        match c {
            Component::Prefix(_) | Component::RootDir => {
                return Err(Error::unsafe_path(
                    target,
                    "symlink/hardlink target is absolute",
                ));
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if stack.pop().is_none() {
                    return Err(Error::unsafe_path(
                        target,
                        "symlink/hardlink target escapes destination",
                    ));
                }
            }
            Component::Normal(_) => stack.push(c),
        }
    }
    let resolved: PathBuf = stack.iter().collect();
    if !resolved.starts_with(root) {
        return Err(Error::unsafe_path(
            target,
            "symlink/hardlink target escapes destination",
        ));
    }
    Ok(resolved)
}

pub fn ensure_inside(root: &Path, path: &Path) -> Result<(), Error> {
    if !path.starts_with(root) {
        return Err(Error::unsafe_path(
            path,
            "resolved path escapes destination",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_dotdot_and_absolute() {
        assert!(sanitize_member(Path::new("../../evil")).is_err());
        assert!(sanitize_member(Path::new("/tmp/evil")).is_err());
        assert!(sanitize_member(Path::new("")).is_err());
        assert!(sanitize_member(Path::new(".")).is_err());
        assert!(sanitize_member(Path::new("foo/../bar")).is_err());
    }

    #[test]
    fn accepts_relative() {
        assert_eq!(
            sanitize_member(Path::new("./folder/a.txt")).unwrap(),
            PathBuf::from("folder/a.txt")
        );
        assert_eq!(
            sanitize_member(Path::new("folder")).unwrap(),
            PathBuf::from("folder")
        );
    }

    #[test]
    fn strip() {
        let p = Path::new("a/b/c.txt");
        assert_eq!(strip_components(p, 0).unwrap(), p);
        assert_eq!(strip_components(p, 1).unwrap(), PathBuf::from("b/c.txt"));
        assert_eq!(strip_components(p, 2).unwrap(), PathBuf::from("c.txt"));
        assert!(strip_components(p, 3).is_none());
    }

    /// U8: a leading `./` counts as the first stripped component, matching
    /// bsdtar and GNU tar — `--strip-components=1` on `./a.txt` restores
    /// `a.txt`, not nothing.
    #[test]
    fn strip_counts_a_leading_dot() {
        let p = Path::new("./a.txt");
        assert_eq!(strip_components(p, 0).unwrap(), p);
        assert_eq!(strip_components(p, 1).unwrap(), PathBuf::from("a.txt"));
        assert!(strip_components(p, 2).is_none());
        let nested = Path::new("./a/b.txt");
        assert_eq!(
            strip_components(nested, 1).unwrap(),
            PathBuf::from("a/b.txt")
        );
        assert_eq!(strip_components(nested, 2).unwrap(), PathBuf::from("b.txt"));
        // Plain paths are untouched by the counting.
        let plain = Path::new("a/b.txt");
        assert_eq!(strip_components(plain, 1).unwrap(), PathBuf::from("b.txt"));
    }

    /// U8: `./`, `.`, and empty name the archive's own root, not a member.
    /// Absolute, drive-prefixed, and UNC names are never roots.
    #[test]
    fn archive_root_names_are_only_relative_dots() {
        for root in ["", ".", "./", "././", ".\\", "./."] {
            assert!(is_archive_root_name(Path::new(root)), "{root:?}");
            assert!(
                matches!(
                    normalize_member_or_root(Path::new(root)),
                    Ok(RootOrMember::Root)
                ),
                "{root:?}"
            );
        }
        for not_root in [
            "a.txt",
            "./a.txt",
            "a/./b",
            "/",
            "/a",
            "C:",
            "C:\\",
            "//server/share",
            "\\\\server\\share",
            "..",
            "../a",
        ] {
            assert!(!is_archive_root_name(Path::new(not_root)), "{not_root:?}");
        }
        assert!(matches!(
            normalize_member_or_root(Path::new("a.txt")),
            Ok(RootOrMember::Member(_))
        ));
    }

    #[test]
    fn link_target_must_stay_inside() {
        let root = Path::new("/dest");
        let base = Path::new("/dest/folder");
        assert!(resolve_link_inside(root, base, Path::new("hello.txt")).is_ok());
        assert!(resolve_link_inside(root, base, Path::new("..")).is_ok()); // /dest
        assert!(resolve_link_inside(root, base, Path::new("../..")).is_err());
        assert!(resolve_link_inside(root, base, Path::new("/tmp/x")).is_err());
    }

    #[test]
    fn portable_names_reject_windows_escapes_and_devices() {
        for path in [r"C:\\temp\\x", r"\\\\server\\share", r"dir\\NUL.txt", "aux"] {
            assert!(normalize_member(Path::new(path)).is_err(), "{path}");
        }
        assert_eq!(
            normalize_member(Path::new(r"dir\\file")).unwrap(),
            PathBuf::from("dir/file")
        );
    }

    /// The device-name check was rewritten to compare in place rather than
    /// build an upper-cased `String` per component. It guards a real hazard on
    /// Windows destinations, so pin both what it rejects and what it lets by.
    #[test]
    fn reserved_device_names_are_rejected_in_any_case_or_position() {
        for name in [
            "CON",
            "con",
            "Con",
            "PRN",
            "AUX",
            "NUL",
            "CLOCK$",
            "clock$",
            "COM1",
            "com9",
            "LPT1",
            "lpt9",
            "con.txt",
            "COM1.tar.gz",
            "nul.",
            "con ",
            "aux. .",
        ] {
            assert!(
                is_reserved_device_name(name),
                "{name} should be a reserved device name"
            );
            assert!(
                normalize_member(Path::new(&format!("dir/{name}"))).is_err(),
                "{name} should be rejected in any position"
            );
        }
        for name in [
            "CONS", "CO", "COM", "COM0", "COM10", "LPT0", "CLOCK", "CLOCK$$", "conf", "console",
            "readme", "a", "", "CØN", "コン",
        ] {
            assert!(
                !is_reserved_device_name(name),
                "{name} is not a reserved device name"
            );
        }
        // A multi-byte component of the same byte length must not be mistaken
        // for one, which a naive byte slice could do.
        assert!(normalize_member(Path::new("é/file")).is_ok());
    }

    /// The ASCII fast path has to agree with the Unicode one it skips.
    #[test]
    fn collision_key_fast_path_matches_the_unicode_path() {
        use unicode_normalization::UnicodeNormalization;
        for name in ["Readme", "A/B/C.TXT", "plain", "MiXeD.Case-1_2"] {
            let slow: String = name.nfc().collect::<String>().to_lowercase();
            assert_eq!(portable_collision_key(Path::new(name)), slow, "{name}");
        }
    }

    #[test]
    fn member_plan_rejects_duplicate_and_case_folded_names() {
        let mut plan = MemberPlan::new();
        plan.add(Path::new("same")).unwrap();
        assert!(plan.add(Path::new("same")).is_err());
        let mut plan = MemberPlan::new();
        plan.add(Path::new("Readme")).unwrap();
        assert!(plan.add(Path::new("README")).is_err());
        let mut plan = MemberPlan::new();
        plan.add(Path::new("café.txt")).unwrap();
        assert!(plan.add(Path::new("cafe\u{301}.txt")).is_err());
    }
}

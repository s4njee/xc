use crate::error::Error;
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

const MAX_PLANNED_MEMBERS: usize = 1_000_000;
const MAX_PLANNED_PATH_BYTES: usize = 64 * 1024 * 1024;

/// Bounded structural plan for an archive restore.  It is deliberately kept
/// separate from the actual writer: every member name and declared shape is
/// accepted before extraction begins materializing member data.
pub(crate) struct MemberPlan {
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
}

fn portable_collision_key(path: &Path) -> String {
    use unicode_normalization::UnicodeNormalization;
    path.to_string_lossy()
        .nfc()
        .collect::<String>()
        .to_lowercase()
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
    let portable = text.replace('\\', "/");
    if portable.starts_with("//") {
        return Err(Error::unsafe_path(path, "Windows UNC path"));
    }
    if portable.as_bytes().get(1).is_some_and(|byte| *byte == b':')
        && portable.as_bytes()[0].is_ascii_alphabetic()
    {
        return Err(Error::unsafe_path(path, "Windows drive prefix"));
    }
    for component in portable.split('/') {
        let stem = component
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end_matches([' ', '.'])
            .to_ascii_uppercase();
        if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$")
            || stem
                .strip_prefix("COM")
                .is_some_and(|n| matches!(n, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9"))
            || stem
                .strip_prefix("LPT")
                .is_some_and(|n| matches!(n, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9"))
        {
            return Err(Error::unsafe_path(path, "Windows reserved device name"));
        }
    }
    sanitize_member(Path::new(&portable))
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

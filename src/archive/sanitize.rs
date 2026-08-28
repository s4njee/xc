use crate::error::Error;
use std::path::{Component, Path, PathBuf};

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
}

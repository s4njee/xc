//! The archive's one top-level folder, for the derived-destination rule.
//!
//! U9 (`aunpack`): `xc unpack photos.tar.zst` restores `photos/`, not
//! `photos/photos/`. The decision needs the archive's top-level listing
//! before anything is materialized. For zip/7z/RAR that listing is a cheap
//! member table; for tar it is a header-only streaming scan that stops at
//! the second distinct top level, so multi-top archives (the common case
//! for a scan to meet) cost almost nothing. Single-top archives pay one
//! header pass with no writes — measured, not assumed; see the U9 backlog
//! note for the number on the fixture it was measured on.
//!
//! The scan agrees with extraction by construction: it skips the `./` root
//! (U8), refuses a file named `.` (U8), excludes xc's own manifest members
//! (U4 counts them as bookkeeping, not content), and applies the same
//! normalizer the read paths do. Only a top level that is a *directory*
//! counts — a lone file or link keeps the isolated destination.

use super::extract::ReadOp;
use super::extract::describe_read_failure;
use super::open::{self, Opened};
use super::sanitize;
use crate::error::Error;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

/// The archive's one top-level folder, when the smart destination applies.
pub struct SmartDest {
    /// The top-level directory, restored as itself.
    pub top: PathBuf,
    /// Components to strip: 1, or 2 when every member arrived `./`-prefixed
    /// (the dot counts as the first stripped component, as extraction
    /// counts it — see `apply_strip`).
    pub strip: u32,
}

/// The archive's single top-level directory, when there is exactly one.
pub fn single_top_dir(archive: &Path) -> Result<Option<SmartDest>, Error> {
    let (_, opened) = open::open(archive, None).map_err(|e| describe(archive, e))?;
    match opened {
        Opened::Tar(reader, _volume) => scan_tar(archive, reader),
        // A raw stream is one file by definition: isolated, as today.
        Opened::Raw(..) => Ok(None),
        Opened::Zip(spool) => {
            scan_zip(archive, spool.as_deref().unwrap_or(archive)).map_err(|e| describe(archive, e))
        }
        Opened::SevenZ(spool) => scan_sevenz(archive, spool.as_deref().unwrap_or(archive))
            .map_err(|e| describe(archive, e)),
        #[cfg(feature = "rar")]
        Opened::Rar(spool) => Ok(finish_rar(scan_names(
            super::rar::members(spool.as_deref().unwrap_or(archive))
                .map_err(|e| describe(archive, e))?
                .into_iter()
                .map(|(name, _, is_dir)| (name, is_dir)),
        ))),
    }
}

fn describe(archive: &Path, error: Error) -> Error {
    describe_read_failure(archive, ReadOp::Unpack, error)
}

/// Fold validated member `(name, is_dir)` pairs into the aunpack decision.
/// Shared by the table-backed formats; tar streams instead.
#[cfg(any(feature = "rar", test))]
fn scan_names(names: impl IntoIterator<Item = (PathBuf, bool)>) -> Option<PathBuf> {
    let mut tops: Option<(PathBuf, bool)> = None;
    for (name, is_dir) in names {
        if note_top(&mut tops, &name, is_dir) == Top::Done {
            return None;
        }
    }
    finish(tops)
}

#[derive(PartialEq, Eq)]
enum Top {
    Keep,
    Done,
}

/// Record one member's top level. `Done` means a second distinct top level
/// appeared, so the answer is isolated and the caller can stop reading.
fn note_top(tops: &mut Option<(PathBuf, bool)>, name: &Path, is_dir: bool) -> Top {
    if is_bookkeeping(name) {
        return Top::Keep;
    }
    let top = top_of(name);
    match tops {
        None => {
            *tops = Some((top, is_dir));
            Top::Keep
        }
        Some((known, _)) if *known == top => Top::Keep,
        Some(_) => Top::Done,
    }
}

fn finish(tops: Option<(PathBuf, bool)>) -> Option<PathBuf> {
    match tops {
        // Only a directory becomes the destination; a lone file or link
        // keeps the isolated directory, exactly as today.
        Some((top, true)) => Some(top),
        _ => None,
    }
}

/// RAR tools do not emit `./`-prefixed members (established in U8), so the
/// normalized names `members()` returns are already bare: strip 1.
#[cfg(feature = "rar")]
fn finish_rar(top: Option<PathBuf>) -> Option<SmartDest> {
    top.map(|top| SmartDest { top, strip: 1 })
}

/// Whether content members arrived `./`-prefixed, bare, or mixed.
///
/// A lone `./` counts as the first stripped component when extraction
/// strips, so a uniformly dot-prefixed archive needs one more strip level
/// than a bare one for its top folder to land as itself. Mixed archives
/// (some members prefixed, some not) have no single right answer — and the
/// wrong answer drops members — so they stay isolated, where today's
/// behavior keeps every byte.
#[derive(Default)]
struct Prefix {
    dot: bool,
    bare: bool,
}

impl Prefix {
    fn note(&mut self, raw: &Path) {
        if is_dot_prefixed(raw) {
            self.dot = true;
        } else {
            self.bare = true;
        }
    }

    /// Strip levels for a single top, or `None` (isolated) when mixed.
    fn strip(&self) -> Option<u32> {
        match (self.dot, self.bare) {
            (true, false) => Some(2),
            (false, _) => Some(1),
            (true, true) => None,
        }
    }
}

/// A raw member name starting with `./` (backslash-folded, like the
/// normalizer folds). The `./` root entry itself never reaches here —
/// callers skip roots before tracking.
fn is_dot_prefixed(raw: &Path) -> bool {
    let Some(text) = raw.to_str() else {
        return false;
    };
    text == "." || text.starts_with("./") || text == ".\\" || text.starts_with(".\\")
}

/// Combine a finished tops fold with prefix tracking into the decision.
fn finish_smart(tops: Option<(PathBuf, bool)>, prefix: &Prefix) -> Option<SmartDest> {
    let top = finish(tops)?;
    let strip = prefix.strip()?;
    Some(SmartDest { top, strip })
}

/// Strip exactly the way extraction does (U8/U9): the validated *raw*
/// member path loses `strip` leading components — a leading `./` counts —
/// and the result is renormalized. `None` means the member vanished (skip
/// it, like the extract loops do); an error fails the job, also like them.
///
/// Stripping reads the raw path rather than the normalized one so a
/// leading `./` counts as the first stripped component the way bsdtar
/// counts it. This is safe exactly because validation already passed: no
/// `..`, prefix, or root can be hiding in it. Stripping still produces a
/// genuinely different name that must be rechecked: dropping a leading
/// component can expose a Windows drive prefix that was inert in the
/// middle of a path.
pub(crate) fn apply_strip(
    raw: &Path,
    normalized: &Path,
    strip: u32,
) -> Result<Option<PathBuf>, Error> {
    if strip == 0 {
        return Ok(Some(normalized.to_path_buf()));
    }
    let Some(stripped) = sanitize::strip_components(raw, strip) else {
        return Ok(None);
    };
    sanitize::normalize_member(&stripped).map(Some)
}

/// xc's own manifest and signature members are bookkeeping, not content
/// (U4 excludes them from receipt counts for the same reason). Without
/// this, no `--manifest` archive with a single top folder would ever take
/// the smart destination.
fn is_bookkeeping(name: &Path) -> bool {
    name == Path::new(crate::manifest::MEMBER_NAME)
        || name == Path::new(crate::manifest::SIGNATURE_MEMBER_NAME)
}

fn top_of(name: &Path) -> PathBuf {
    // Names reaching here normalized to Normal components only.
    match name.components().next() {
        Some(Component::Normal(first)) => PathBuf::from(first),
        _ => PathBuf::new(),
    }
}

/// Headers only, stopping at the second distinct top level. Data is skipped
/// by the tar reader, never materialized.
fn scan_tar(archive: &Path, reader: Box<dyn Read + Send>) -> Result<Option<SmartDest>, Error> {
    let reader = std::io::BufReader::with_capacity(1 << 20, reader);
    let mut archive_reader = ::tar::Archive::new(reader);
    let entries = archive_reader
        .entries()
        .map_err(|e| describe(archive, Error::corrupt(e.to_string())))?;
    let mut tops: Option<(PathBuf, bool)> = None;
    let mut prefix = Prefix::default();
    for entry in entries {
        let entry = entry.map_err(|e| describe(archive, Error::corrupt(e.to_string())))?;
        if super::extract::is_tar_metadata(entry.header().entry_type()) {
            continue;
        }
        let raw = path_from_bytes(&entry.path_bytes());
        if sanitize::is_archive_root_name(&raw) {
            if !entry.header().entry_type().is_dir() {
                return Err(describe(archive, Error::unsafe_path(&raw, "empty path")));
            }
            continue;
        }
        let name = sanitize::normalize_member(&raw).map_err(|e| describe(archive, e))?;
        if is_bookkeeping(&name) {
            continue;
        }
        prefix.note(&raw);
        match note_top(&mut tops, &name, entry.header().entry_type().is_dir()) {
            Top::Keep => {}
            Top::Done => return Ok(None),
        }
    }
    Ok(finish_smart(tops, &prefix))
}

fn scan_zip(archive: &Path, path: &Path) -> Result<Option<SmartDest>, Error> {
    let input = std::fs::File::open(path).map_err(|e| Error::io_path(path, e))?;
    let mut reader = ::zip::ZipArchive::new(input)
        .map_err(|e| Error::corrupt(format!("{}: {e}", archive.display())))?;
    let mut tops: Option<(PathBuf, bool)> = None;
    let mut prefix = Prefix::default();
    for index in 0..reader.len() {
        // A8: names only, so read the central directory rather than
        // decrypting — the scan must not need a password the destination
        // rule has no way to ask for.
        let entry = reader
            .by_index_raw(index)
            .map_err(|e| Error::corrupt(format!("{}: {e}", archive.display())))?;
        let stored = PathBuf::from(entry.name().replace('\\', "/"));
        if sanitize::is_archive_root_name(&stored) {
            if !entry.is_dir() {
                return Err(Error::unsafe_path(&stored, "empty path"));
            }
            continue;
        }
        let name = sanitize::normalize_member(&stored)?;
        if is_bookkeeping(&name) {
            continue;
        }
        prefix.note(&stored);
        match note_top(&mut tops, &name, entry.is_dir()) {
            Top::Keep => {}
            Top::Done => return Ok(None),
        }
    }
    Ok(finish_smart(tops, &prefix))
}

fn scan_sevenz(archive: &Path, path: &Path) -> Result<Option<SmartDest>, Error> {
    let reader = sevenz_rust2::ArchiveReader::open(path, sevenz_rust2::Password::empty())
        .map_err(|e| Error::corrupt(format!("{}: {e}", archive.display())))?;
    let mut tops: Option<(PathBuf, bool)> = None;
    let mut prefix = Prefix::default();
    for entry in &reader.archive().files {
        if entry.is_anti_item {
            continue;
        }
        let stored = PathBuf::from(entry.name.replace('\\', "/"));
        if sanitize::is_archive_root_name(&stored) {
            if !entry.is_directory {
                return Err(Error::unsafe_path(&stored, "empty path"));
            }
            continue;
        }
        let name = sanitize::normalize_member(&stored)?;
        if is_bookkeeping(&name) {
            continue;
        }
        prefix.note(&stored);
        match note_top(&mut tops, &name, entry.is_directory) {
            Top::Keep => {}
            Top::Done => return Ok(None),
        }
    }
    Ok(finish_smart(tops, &prefix))
}

fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        PathBuf::from(std::ffi::OsString::from_vec(bytes.to_vec()))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> (PathBuf, bool) {
        (PathBuf::from(name), true)
    }

    fn file(name: &str) -> (PathBuf, bool) {
        (PathBuf::from(name), false)
    }

    #[test]
    fn single_dir_wins_over_anything_else() {
        assert_eq!(
            scan_names(vec![dir("photos"), file("photos/a.jpg")]),
            Some(PathBuf::from("photos"))
        );
        // A differently-named archive still restores the content's name.
        assert_eq!(
            scan_names(vec![dir("photos"), file("photos/a.jpg")]),
            Some(PathBuf::from("photos"))
        );
    }

    #[test]
    fn two_tops_files_or_links_stay_isolated() {
        assert_eq!(scan_names(vec![dir("a"), dir("b")]), None);
        assert_eq!(scan_names(vec![file("a.txt")]), None);
        // A lone link is not a directory.
        assert_eq!(scan_names(vec![(PathBuf::from("l"), false)]), None);
        assert_eq!(scan_names(vec![]), None);
    }

    #[test]
    fn bookkeeping_never_breaks_the_single_top() {
        assert_eq!(
            scan_names(vec![
                dir("photos"),
                file("photos/a.jpg"),
                file(crate::manifest::MEMBER_NAME),
                file(crate::manifest::SIGNATURE_MEMBER_NAME),
            ]),
            Some(PathBuf::from("photos"))
        );
    }

    #[test]
    fn dot_prefix_decides_the_strip() {
        assert!(is_dot_prefixed(Path::new("./a")));
        assert!(is_dot_prefixed(Path::new(".")));
        assert!(is_dot_prefixed(Path::new(".\\a")));
        assert!(!is_dot_prefixed(Path::new("a")));
        assert!(!is_dot_prefixed(Path::new("a/./b")));
        assert!(!is_dot_prefixed(Path::new("/a")));

        // Uniformly dot-prefixed needs two strips (the dot counts);
        // uniformly bare needs one.
        let mut dot = Prefix::default();
        dot.note(Path::new("./t/a"));
        dot.note(Path::new("./t"));
        assert_eq!(dot.strip(), Some(2));
        let mut bare = Prefix::default();
        bare.note(Path::new("t/a"));
        bare.note(Path::new("t"));
        assert_eq!(bare.strip(), Some(1));
        // Mixed has no single right answer: stay isolated, lose nothing.
        let mut mixed = Prefix::default();
        mixed.note(Path::new("./t/a"));
        mixed.note(Path::new("t/b"));
        assert_eq!(mixed.strip(), None);
    }

    #[test]
    fn apply_strip_matches_extraction() {
        // No strip is the normalized name back.
        assert_eq!(
            apply_strip(Path::new("a/b"), Path::new("a/b"), 0).unwrap(),
            Some(PathBuf::from("a/b"))
        );
        // The dot counts, exactly as bsdtar counts it (U8).
        assert_eq!(
            apply_strip(Path::new("./a.txt"), Path::new("a.txt"), 1).unwrap(),
            Some(PathBuf::from("a.txt"))
        );
        assert_eq!(
            apply_strip(Path::new("./t/a"), Path::new("t/a"), 2).unwrap(),
            Some(PathBuf::from("a"))
        );
        // Vanished means skip, like the extract loops.
        assert_eq!(
            apply_strip(Path::new("a.txt"), Path::new("a.txt"), 1).unwrap(),
            None
        );
    }

    /// A dot-prefixed single top scans smart with strip 2; a mixed one
    /// stays isolated. Raw headers are written by hand because the `tar`
    /// crate itself strips `./` on the way in — real tars preserve it.
    #[test]
    fn tar_scan_tracks_prefix_uniformity() {
        fn tar_bytes(members: &[(&str, u8)]) -> Vec<u8> {
            let mut out = Vec::new();
            for (name, typeflag) in members {
                assert!(name.len() < 100);
                let mut header = [0u8; 512];
                header[..name.len()].copy_from_slice(name.as_bytes());
                header[100..108].copy_from_slice(b"0000755 ");
                header[124..136].copy_from_slice(b"00000000000 ");
                header[156] = *typeflag;
                header[257..262].copy_from_slice(b"ustar");
                header[148..156].copy_from_slice(b"        ");
                let sum: u32 = header.iter().map(|b| *b as u32).sum();
                let text = format!("{sum:06o}\0 ");
                header[148..148 + text.len()].copy_from_slice(text.as_bytes());
                out.extend_from_slice(&header);
            }
            out.extend_from_slice(&[0u8; 1024]);
            out
        }
        const DIR: u8 = b'5';
        const FILE: u8 = b'0';
        let bytes = tar_bytes(&[("./", DIR), ("./t/", DIR), ("./t/a", FILE)]);
        let smart = scan_tar(Path::new("x.tar"), Box::new(std::io::Cursor::new(bytes))).unwrap();
        let smart = smart.expect("dot single top goes smart");
        assert_eq!(smart.top, PathBuf::from("t"));
        assert_eq!(smart.strip, 2);

        let bytes = tar_bytes(&[("t/", DIR), ("t/a", FILE)]);
        let smart = scan_tar(Path::new("x.tar"), Box::new(std::io::Cursor::new(bytes))).unwrap();
        let smart = smart.expect("bare single top goes smart");
        assert_eq!(smart.top, PathBuf::from("t"));
        assert_eq!(smart.strip, 1);

        let bytes = tar_bytes(&[("./t/a", FILE), ("t/b", FILE)]);
        let smart = scan_tar(Path::new("x.tar"), Box::new(std::io::Cursor::new(bytes))).unwrap();
        assert!(smart.is_none(), "mixed prefixes stay isolated");
    }
}

//! OS junk: the files nobody meant to archive (U12).
//!
//! Packing junk is never the intent, so `pack` leaves this fixed list out
//! by default (`--include-junk` keeps it). Restoring is a fidelity promise,
//! so `unpack` keeps everything unless told otherwise (`--no-junk` drops
//! the same list and counts it as skipped). `backup` never filters (S23).
//!
//! The list is short, fixed, and pinned by the unit tests below. Not
//! `.git`, not `node_modules` — those are project decisions, and
//! `--exclude` exists for them.

use std::path::Path;

/// The fixed junk kinds. Discriminants double as `ReadSummary::junk_kinds`
/// bit positions, so they must stay under 8.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JunkKind {
    DsStore = 0,
    AppleDouble = 1,
    MacOsX = 2,
    ThumbsDb = 3,
    DesktopIni = 4,
    Spotlight = 5,
    Trashes = 6,
}

impl JunkKind {
    /// Short label for receipts and listings. Pattern matches render with
    /// their wildcard (`._*`); exact names render as themselves.
    pub fn label(self) -> &'static str {
        match self {
            JunkKind::DsStore => ".DS_Store",
            JunkKind::AppleDouble => "._*",
            JunkKind::MacOsX => "__MACOSX",
            JunkKind::ThumbsDb => "Thumbs.db",
            JunkKind::DesktopIni => "desktop.ini",
            JunkKind::Spotlight => ".Spotlight-V100",
            JunkKind::Trashes => ".Trashes",
        }
    }

    pub fn bit(self) -> u8 {
        1 << (self as u8)
    }

    /// Labels for every bit set in a kinds mask, in kind order.
    pub fn labels(mask: u8) -> Vec<&'static str> {
        const ALL: [JunkKind; 7] = [
            JunkKind::DsStore,
            JunkKind::AppleDouble,
            JunkKind::MacOsX,
            JunkKind::ThumbsDb,
            JunkKind::DesktopIni,
            JunkKind::Spotlight,
            JunkKind::Trashes,
        ];
        ALL.into_iter()
            .filter(|kind| mask & kind.bit() != 0)
            .map(|kind| kind.label())
            .collect()
    }
}

/// Classify an archive or source path. The sample is the label above — an
/// exact basename where the match is exact, the category where it is a
/// pattern — so receipts can name what was left out without tracking
/// every skipped name.
pub fn classify(name: &Path) -> Option<(JunkKind, &'static str)> {
    let basename = name.file_name()?.to_string_lossy();
    let basename = basename.as_ref();
    // Exact names first: the most precise answer wins.
    match basename {
        ".DS_Store" => return Some((JunkKind::DsStore, JunkKind::DsStore.label())),
        "Thumbs.db" => return Some((JunkKind::ThumbsDb, JunkKind::ThumbsDb.label())),
        "desktop.ini" => {
            return Some((JunkKind::DesktopIni, JunkKind::DesktopIni.label()));
        }
        ".Spotlight-V100" => {
            return Some((JunkKind::Spotlight, JunkKind::Spotlight.label()));
        }
        ".Trashes" => return Some((JunkKind::Trashes, JunkKind::Trashes.label())),
        "__MACOSX" => return Some((JunkKind::MacOsX, JunkKind::MacOsX.label())),
        _ => {}
    }
    if basename.starts_with("._") {
        return Some((JunkKind::AppleDouble, JunkKind::AppleDouble.label()));
    }
    // A `__MACOSX` directory filters whole: anything beneath one is junk
    // even when its own basename is innocent (`__MACOSX/real.txt`).
    if name.components().any(|c| c.as_os_str() == "__MACOSX") {
        return Some((JunkKind::MacOsX, JunkKind::MacOsX.label()));
    }
    None
}

/// Whether the path is OS junk by the rule above.
pub fn is_junk(name: &Path) -> bool {
    classify(name).is_some()
}

/// Every kind bit that applies to the path. Unlike [`classify`], which
/// answers with the most precise single kind for receipts, this also sets
/// the `__MACOSX` ancestry bit, so `__MACOSX/._a.txt` reports as both.
pub fn kinds(name: &Path) -> u8 {
    let mut mask = 0u8;
    if let Some((kind, _)) = classify(name) {
        mask |= kind.bit();
    }
    if name.components().any(|c| c.as_os_str() == "__MACOSX") {
        mask |= JunkKind::MacOsX.bit();
    }
    mask
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The list is fixed: this test fails if anyone adds or drops an entry
    /// without updating the backlog, the help text, and the receipt tests.
    #[test]
    fn the_list_is_exactly_these_seven() {
        let cases: &[(&str, JunkKind, &str)] = &[
            (".DS_Store", JunkKind::DsStore, ".DS_Store"),
            ("._foo", JunkKind::AppleDouble, "._*"),
            ("._", JunkKind::AppleDouble, "._*"),
            ("._.DS_Store", JunkKind::AppleDouble, "._*"),
            ("__MACOSX", JunkKind::MacOsX, "__MACOSX"),
            ("__MACOSX/._a", JunkKind::AppleDouble, "._*"),
            ("__MACOSX/real.txt", JunkKind::MacOsX, "__MACOSX"),
            ("a/__MACOSX/b", JunkKind::MacOsX, "__MACOSX"),
            ("Thumbs.db", JunkKind::ThumbsDb, "Thumbs.db"),
            ("desktop.ini", JunkKind::DesktopIni, "desktop.ini"),
            (".Spotlight-V100", JunkKind::Spotlight, ".Spotlight-V100"),
            (".Trashes", JunkKind::Trashes, ".Trashes"),
            ("sub/.DS_Store", JunkKind::DsStore, ".DS_Store"),
        ];
        for (name, kind, sample) in cases {
            assert_eq!(classify(Path::new(name)), Some((*kind, *sample)), "{name}");
            assert!(is_junk(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn project_decisions_are_never_junk() {
        for name in [
            ".git",
            ".git/config",
            "node_modules",
            "node_modules/pkg/index.js",
            "src/main.rs",
            ".",
            "photos",
            "thumbs.db",
            "Desktop.ini",
            "DESKTOP.INI",
            ".ds_store",
            "__macosx",
            ".hidden",
            "a.txt",
        ] {
            assert!(!is_junk(Path::new(name)), "{name} must not be junk");
        }
    }

    #[test]
    fn ancestry_sets_its_bit_too() {
        let both = kinds(Path::new("__MACOSX/._a"));
        assert_ne!(both & JunkKind::AppleDouble.bit(), 0);
        assert_ne!(both & JunkKind::MacOsX.bit(), 0);
        assert_eq!(kinds(Path::new("doc.txt")), 0);
        assert_eq!(kinds(Path::new("__MACOSX")), JunkKind::MacOsX.bit());
    }

    #[test]
    fn labels_follow_bit_order() {
        assert_eq!(
            JunkKind::labels(JunkKind::MacOsX.bit() | JunkKind::DsStore.bit()),
            vec![".DS_Store", "__MACOSX"]
        );
        assert!(JunkKind::labels(0).is_empty());
    }
}

//! GNU tar warning selectors. Warning bits affect diagnostics, not status.
use anyhow::Result;
use std::ffi::OsStr;
use std::fmt::Write;

macro_rules! warning_kinds {
    ($($kind:ident => $name:literal),+ $(,)?) => {
        #[derive(Clone, Copy)]
        pub(super) enum Warning { $($kind),+ }
        const INDIVIDUAL: &[(&str, u32)] = &[$(($name, Warning::$kind.bit())),+];
    };
}

warning_kinds! {
    AloneZeroBlock => "alone-zero-block",
    BadDumpdir => "bad-dumpdir",
    Cachedir => "cachedir",
    ContiguousCast => "contiguous-cast",
    FileChanged => "file-changed",
    FileIgnored => "file-ignored",
    FileRemoved => "file-removed",
    FileShrank => "file-shrank",
    FileUnchanged => "file-unchanged",
    FilenameWithNuls => "filename-with-nuls",
    IgnoreArchive => "ignore-archive",
    IgnoreNewer => "ignore-newer",
    NewDirectory => "new-directory",
    RenameDirectory => "rename-directory",
    SymlinkCast => "symlink-cast",
    Timestamp => "timestamp",
    UnknownCast => "unknown-cast",
    UnknownKeyword => "unknown-keyword",
    Xdev => "xdev",
    DecompressProgram => "decompress-program",
    ExistingFile => "existing-file",
    XattrWrite => "xattr-write",
    RecordSize => "record-size",
    FailedRead => "failed-read",
    MissingZeroBlocks => "missing-zero-blocks",
}

impl Warning {
    const fn bit(self) -> u32 {
        1 << self as u32
    }
}

const VERBOSE: u32 = Warning::RenameDirectory.bit()
    | Warning::NewDirectory.bit()
    | Warning::DecompressProgram.bit()
    | Warning::ExistingFile.bit()
    | Warning::RecordSize.bit();

#[derive(Clone, Copy)]
pub(super) struct Warnings(u32);

impl Default for Warnings {
    fn default() -> Self {
        Self(!(VERBOSE | Warning::MissingZeroBlocks.bit()))
    }
}

impl Warnings {
    pub fn enabled(self, warning: Warning) -> bool {
        self.0 & warning.bit() != 0
    }

    pub fn verbose(&mut self) {
        self.0 |= VERBOSE;
    }

    pub fn set(&mut self, arg: &OsStr) -> Result<()> {
        let arg = arg.to_string_lossy();
        if arg == "none" {
            self.0 = 0;
            return Ok(());
        }
        let (name, enable) = arg
            .strip_prefix("no-")
            .map_or((arg.as_ref(), true), |s| (s, false));
        let keys = std::iter::once(("all", u32::MAX))
            .chain(INDIVIDUAL.iter().copied())
            .chain(std::iter::once(("verbose", VERBOSE)));
        let mut prefixes = keys.clone().filter(|(key, _)| key.starts_with(name));
        let first = prefixes.next();
        let next = prefixes.next();
        let matched = keys
            .clone()
            .find(|(key, _)| *key == name)
            .or_else(|| first.filter(|_| next.is_none()));
        let Some((_, mask)) = matched else {
            let reason = if next.is_some() {
                "ambiguous"
            } else {
                "invalid"
            };
            let mut error =
                format!("{reason} argument '{name}' for '--warning'\nValid arguments are:");
            for (key, _) in keys {
                write!(error, "\n  - '{key}'").expect("writing to String cannot fail");
            }
            return Err(anyhow::Error::msg(error));
        };
        if enable {
            self.0 |= mask;
        } else {
            self.0 &= !mask;
        }
        Ok(())
    }
}

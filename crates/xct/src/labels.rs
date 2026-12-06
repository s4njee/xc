use super::{
    Action, Listing, Options, Quoting, checkpoint, display, fatal, filters, names::Pattern, usage,
};
use anyhow::{Result, ensure};
use filetime::FileTime;
use std::ffi::{CString, OsStr};
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use tar::{EntryType, Header};
use xc_core::entry::{Entry, Kind};
use xc_core::tarball::volume::{FirstBlock, Label};
use xc_core::tarball::{Pax, Style};

pub(super) fn validate(options: &Options, creating: bool) -> Result<()> {
    let Some(label) = &options.label else {
        return Ok(());
    };
    if creating && !matches!(options.style, Style::Gnu | Style::Pax) {
        return Err(usage(
            2,
            "GNU features wanted on incompatible archive format",
        ));
    }
    let limit = if options.volumes.active { 81 } else { 99 };
    if options.style == Style::Gnu && label.as_bytes().len() > limit {
        return Err(usage(
            2,
            format!(
                "{}: Volume label is too long (limit is {limit} bytes)",
                label.to_string_lossy()
            ),
        ));
    }
    Ok(())
}

pub(super) fn for_volume(options: &Options, number: u64) -> Option<Label> {
    let mut name = options.label.clone()?;
    if options.volumes.active {
        name.push(format!(" Volume {number}"));
    }
    Some(Label {
        name,
        mtime: options.label_time,
    })
}

fn glob(pattern: &OsStr, label: &OsStr) -> bool {
    let (Ok(pattern), Ok(label)) = (
        CString::new(pattern.as_bytes()),
        CString::new(label.as_bytes()),
    ) else {
        return false;
    };
    // SAFETY: Both strings are NUL terminated and live for the call.
    unsafe { libc::fnmatch(pattern.as_ptr(), label.as_ptr(), 0) == 0 }
}

fn base_label(label: &OsStr) -> Option<&OsStr> {
    let bytes = label.as_bytes();
    let end = bytes.iter().rposition(|byte| !byte.is_ascii_digit())? + 1;
    if end == bytes.len() {
        return None;
    }
    let base = bytes[..end].strip_suffix(b" Volume ")?;
    (!base.is_empty()).then_some(OsStr::from_bytes(base))
}

fn diagnostic(name: &OsStr) -> String {
    let mut escaped = Vec::new();
    Quoting::default()
        .member(&mut escaped, Path::new(name), false)
        .expect("writing to Vec");
    format!(
        "'{}'",
        String::from_utf8_lossy(&escaped).replace('\'', "\\'")
    )
}

pub(super) fn check(options: &Options, label: Option<&Label>) -> Result<()> {
    let Some(pattern) = &options.label else {
        return Ok(());
    };
    let Some(label) = label else {
        return Err(fatal(format!(
            "Archive not labeled to match {}",
            diagnostic(pattern)
        )));
    };
    if glob(pattern, &label.name)
        // GNU retries with the base label on the pattern side of fnmatch.
        || options.volumes.active && base_label(&label.name).is_some_and(|base| glob(base, pattern))
    {
        return Ok(());
    }
    Err(fatal(format!(
        "Volume {} does not match {}",
        diagnostic(&label.name),
        diagnostic(pattern)
    )))
}

pub(super) fn guard_read<T>(
    options: &Options,
    mut input: &mut dyn xc_core::tarball::input::Input,
    consume: impl FnOnce(&mut dyn xc_core::tarball::input::Input) -> Result<T>,
) -> Result<T> {
    if options.label.is_none() {
        return consume(input);
    }
    let block = FirstBlock::read(&mut input)?;
    check(options, block.label()?.as_ref())?;
    if input.rewind_prefix()? {
        consume(input)
    } else {
        consume(&mut xc_core::tarball::input::Stream(
            io::Cursor::new(block.replay()).chain(input),
        ))
    }
}

pub(super) fn print(
    out: &Listing,
    label: &Label,
    options: &Options,
    details_time: u64,
    fields: &Pax,
    block: u64,
) -> Result<()> {
    let entry = Entry {
        path: PathBuf::from(&label.name),
        kind: Kind::Unsupported,
        size: 0,
        mode: 0,
        mtime: Some(FileTime::from_unix_time(details_time as i64, 0)),
    };
    let mut header = Header::new_old();
    header.set_entry_type(EntryType::new(b'V'));
    header.set_uid(0);
    header.set_gid(0);
    display(out, &entry, &header, fields, options, block)
}

pub(super) fn test_archive(options: &Options, archive: &Path, listing: &Listing) -> Result<i32> {
    ensure!(
        archive != Path::new("-") || options.stdin_user.is_none(),
        "cannot use stdin as both the archive and the file list"
    );
    let checkpoints = options
        .checkpoint
        .active()
        .then(|| checkpoint::Run::new(options, archive, Action::TestLabel, listing))
        .transpose()?;
    let prefix = filters::with_prefix_reader(options, archive, options.filter.as_ref(), |input| {
        let mut stream = xc_core::tarball::input::Stream(input);
        let mut records;
        let input: &mut dyn Read = if let Some(run) = &checkpoints {
            records = run.reader(&mut stream);
            &mut records
        } else {
            &mut stream
        };
        let first = FirstBlock::read(input)?;
        let mut label = first.label()?;
        check(options, label.as_ref())?;
        if !first.has_member(input)? {
            label = None;
        }
        let fields = if options.label.is_some() {
            Pax::default()
        } else {
            first.label_fields()
        };
        Ok((label, first.is_legacy_label(), fields))
    });
    let (label, legacy, fields) = match prefix {
        Ok(result) => result,
        Err(error) if error.to_string() == "This does not look like a tar archive" => {
            return Err(anyhow::anyhow!(
                "{error}\nxct: Exiting with failure status due to previous errors"
            ));
        }
        Err(error) if error.to_string() == format!("opening {}", archive.display()) => {
            let text = error.root_cause().to_string();
            let message = text
                .rsplit_once(" (os error ")
                .map_or(text.as_str(), |(msg, _)| msg);
            return Err(fatal(format!(
                "{}: Cannot open: {message}",
                archive.display()
            )));
        }
        Err(error) => return Err(error),
    };
    let patterns = options
        .members
        .iter()
        .map(|operand| {
            Pattern::operand(
                &operand.name,
                operand.matching.resolve(false, operand.recursive),
            )
        })
        .collect::<Result<Vec<_>>>()?;
    let matches = |name: &OsStr| {
        patterns
            .iter()
            .any(|pattern| pattern.matches(name.as_bytes()))
    };
    let matched = patterns.is_empty()
        || label.as_ref().is_some_and(|label| {
            matches(&label.name)
                || options.volumes.active && base_label(&label.name).is_some_and(matches)
        });
    if options.verbose > 0 || patterns.is_empty() {
        if let Some(label) = label {
            let time = if legacy || options.label.is_some() {
                0
            } else {
                label.mtime
            };
            print(listing, &label, options, time, &fields, 0)?;
        }
    }
    if !matched {
        if options.verbose > 0 {
            eprintln!("xct: Archive label mismatch");
        }
        if options.members.iter().any(|operand| {
            operand.matching.wildcards.is_none()
                && operand
                    .name
                    .as_os_str()
                    .as_bytes()
                    .iter()
                    .any(|byte| matches!(byte, b'*' | b'?' | b'['))
        }) {
            eprintln!("xct: Pattern matching characters used in file names");
            eprintln!(
                "xct: Use --wildcards to enable pattern matching, or --no-wildcards to suppress this warning"
            );
        }
    }
    if let Some(run) = &checkpoints {
        run.finish()?;
    }
    Ok(i32::from(!matched))
}

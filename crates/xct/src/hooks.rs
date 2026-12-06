//! Environment and streaming delivery for GNU tar's per-member command.
use super::Options;
use super::commands::{CommandLine, Environment, Running};
use anyhow::Result;
use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::Stdio;
use tar::Header;
use xc_core::entry::{Entry, stripped};
use xc_core::tarball::{Pax, Style};

pub(super) fn format(style: Style) -> &'static str {
    match style {
        Style::Gnu => "gnu",
        Style::Ustar => "ustar",
        Style::Pax => "posix",
        Style::V7 => "v7",
    }
}

pub(super) fn archive_format(header: &Header, pax: &Pax) -> &'static str {
    if header.entry_type().as_byte() == b'D' {
        "gnu"
    } else if pax.records().next().is_some() {
        "posix"
    } else if header.as_gnu().is_some() {
        "gnu"
    } else if header.as_ustar().is_some() {
        "ustar"
    } else {
        "v7"
    }
}

pub(super) fn base_env(archive: &Path, record: usize, format: &str) -> Environment {
    vec![
        ("TAR_VERSION", env!("CARGO_PKG_VERSION").into()),
        ("TAR_ARCHIVE", archive.as_os_str().into()),
        ("TAR_BLOCKING_FACTOR", (record / 512).to_string().into()),
        ("TAR_FORMAT", format.into()),
    ]
}

fn time(key: &[u8], pax: &Pax, seconds: impl FnOnce() -> u64) -> OsString {
    pax.get(key).map_or_else(
        || seconds().to_string().into(),
        |value| OsStr::from_bytes(value).into(),
    )
}

pub(super) struct MemberCommand<'a> {
    pub options: &'a Options,
    pub archive: &'a Path,
    pub command: &'a CommandLine,
}

impl MemberCommand<'_> {
    pub fn deliver(
        &self,
        entry: &Entry,
        header: &Header,
        pax: &Pax,
        data: &mut dyn Read,
        err: &mut dyn Write,
    ) -> Result<bool> {
        let Self {
            options,
            archive,
            command,
        } = *self;
        let Some(name) = stripped(&entry.path, 0)? else {
            return Ok(false);
        };
        if name.as_os_str().is_empty() {
            return Ok(false);
        }
        let mut env = base_env(archive, options.record_size, archive_format(header, pax));
        let name = name.as_os_str();
        let owner = |pax_key: &[u8], fallback: Option<&[u8]>| {
            OsStr::from_bytes(pax.get(pax_key).or(fallback).unwrap_or_default()).to_os_string()
        };
        env.extend([
            ("TAR_VOLUME", "1".into()),
            ("TAR_FILETYPE", "f".into()),
            ("TAR_MODE", format!("0{:o}", entry.mode & 0o7777).into()),
            ("TAR_FILENAME", name.into()),
            ("TAR_REALNAME", name.into()),
            ("TAR_UNAME", owner(b"uname", header.username_bytes())),
            ("TAR_GNAME", owner(b"gname", header.groupname_bytes())),
            (
                "TAR_ATIME",
                time(b"atime", pax, || {
                    header
                        .as_gnu()
                        .and_then(|gnu| gnu.atime().ok())
                        .unwrap_or(0)
                }),
            ),
            (
                "TAR_MTIME",
                if options.newer.is_some() {
                    entry.mtime.map_or_else(
                        || OsString::from("0"),
                        |time| OsString::from(time.unix_seconds().to_string()),
                    )
                } else {
                    time(b"mtime", pax, || header.mtime().unwrap_or(0))
                },
            ),
            (
                "TAR_CTIME",
                time(b"ctime", pax, || {
                    header
                        .as_gnu()
                        .and_then(|gnu| gnu.ctime().ok())
                        .unwrap_or(0)
                }),
            ),
            ("TAR_SIZE", entry.size.to_string().into()),
            ("TAR_UID", header.uid()?.to_string().into()),
            ("TAR_GID", header.gid()?.to_string().into()),
        ]);
        let mut child = Running::new(
            command
                .shell(&env)
                .env_remove("TAR_MINOR")
                .env_remove("TAR_MAJOR")
                .env_remove("TAR_LINKNAME")
                .stdin(Stdio::piped())
                .spawn()?,
        );
        let pid = child.child().id();
        let mut pipe = child.child().stdin.take().expect("piped child stdin");
        let sent = xc_core::copy(data, &mut pipe);
        drop(pipe);
        if let Err(error) = sent {
            if error.kind() != io::ErrorKind::BrokenPipe {
                return Err(error.into());
            }
        }
        let status = child.wait()?;
        if let Some(code) = status.code() {
            if code != 0 && !options.ignore_command_error {
                writeln!(err, "xct: {pid}: Child returned status {code}")?;
                return Ok(true);
            }
        } else if let Some(signal) = status.signal() {
            writeln!(err, "xct: {pid}: Child terminated on signal {signal}")?;
        }
        Ok(false)
    }
}

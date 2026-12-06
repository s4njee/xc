//! GNU tar's command-line controls for PAX keyword records and header names.
use super::{Pax, metadata};
use anyhow::{Result, bail, ensure};
use filetime::FileTime;
use std::ffi::{CString, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

const PROTECTED: &[&[u8]] = &[
    b"GNU.sparse.name",
    b"GNU.sparse.major",
    b"GNU.sparse.minor",
    b"GNU.sparse.realsize",
    b"GNU.sparse.numblocks",
    b"GNU.sparse.size",
    b"GNU.sparse.offset",
    b"GNU.sparse.numbytes",
    b"GNU.dumpdir",
    b"GNU.volume.label",
    b"GNU.volume.filename",
    b"GNU.volume.size",
    b"GNU.volume.offset",
];

#[derive(Default)]
pub struct PaxOptions {
    pub(crate) active: bool,
    pub(crate) start_time: u64,
    delete: Vec<CString>,
    global: metadata::Fields,
    local: metadata::Fields,
    global_name: Option<Vec<u8>>,
    local_name: Option<Vec<u8>>,
    global_mtime: Option<u64>,
    local_mtime: Option<u64>,
}

impl PaxOptions {
    pub(crate) fn add(
        &mut self,
        arg: &OsStr,
        mut date: impl FnMut(&OsStr) -> Result<Option<FileTime>>,
    ) -> Result<usize> {
        self.active = true;
        let mut bad_times = 0;
        for item in arg
            .as_bytes()
            .split(|&byte| byte == b',')
            .filter(|item| !item.is_empty())
        {
            let Some(eq) = item.iter().position(|&byte| byte == b'=') else {
                bail!(
                    "Keyword {} is unknown or not yet implemented",
                    String::from_utf8_lossy(item)
                );
            };
            if eq == 0 {
                bail!("Malformed pax option: '{}'", String::from_utf8_lossy(item));
            }
            let prefix = &item[..eq];
            let local = prefix.strip_suffix(b":");
            let key = local.unwrap_or(prefix).trim_ascii_end();
            ensure!(
                !key.is_empty() && !key.iter().any(|&byte| matches!(byte, 0 | b'\n' | b'\r')),
                "Malformed pax option: '{}'",
                String::from_utf8_lossy(item)
            );
            let raw = item[eq + 1..].trim_ascii_start();
            let expanded = if let Some(value) = raw
                .strip_prefix(b"{")
                .and_then(|value| value.strip_suffix(b"}"))
            {
                date(OsStr::from_bytes(value))?.map(metadata::pax_time)
            } else {
                None
            };
            let value = expanded.as_deref().unwrap_or(raw);
            match key {
                b"delete" => {
                    let pattern = CString::new(value)?;
                    if PROTECTED.iter().any(|keyword| matches(&pattern, keyword)) {
                        bail!(
                            "Pattern '{}' cannot be used",
                            String::from_utf8_lossy(value)
                        );
                    }
                    self.delete.push(pattern);
                }
                b"exthdr.name" => self.local_name = Some(value.to_vec()),
                b"globexthdr.name" => self.global_name = Some(value.to_vec()),
                b"exthdr.mtime" | b"globexthdr.mtime" => {
                    let time = parse_header_mtime(value);
                    if let Some(time) = time {
                        if key == b"exthdr.mtime" {
                            self.local_mtime = Some(time);
                        } else {
                            self.global_mtime = Some(time);
                        }
                    } else {
                        bad_times += 1;
                    }
                }
                _ => {
                    if PROTECTED.contains(&key) {
                        bail!(
                            "Keyword {} cannot be overridden",
                            String::from_utf8_lossy(key)
                        );
                    }
                    let fields = if local.is_some() {
                        &mut self.local
                    } else {
                        &mut self.global
                    };
                    fields.push((key.to_vec(), value.to_vec()));
                }
            }
        }
        Ok(bad_times)
    }

    pub(crate) fn global_overrides(&self) -> bool {
        !self.global.is_empty()
    }

    pub(super) fn keep_local(&self, key: &[u8]) -> bool {
        !self.deleted(key) && !self.local.iter().any(|(name, _)| name == key)
    }

    fn deleted(&self, key: &[u8]) -> bool {
        self.delete.iter().any(|pattern| matches(pattern, key))
    }

    pub(super) fn create_global(&self, mut fields: metadata::Fields, initial: bool) -> Pax {
        if !fields.is_empty() || initial && !self.global.is_empty() {
            if initial {
                fields.extend(self.global.iter().rev().cloned());
            }
            // GNU's global header finalizer also appends the per-file overrides.
            fields.extend(self.local.iter().rev().cloned());
        }
        Pax::from_fields(fields)
    }

    pub(super) fn create_local(&self, mut fields: metadata::Fields) -> Pax {
        // GNU only opens an extension if a generated record hasn't been
        // deleted. A generated key with a replacement still opens it.
        if fields.iter().all(|(key, _)| self.deleted(key)) {
            return Pax::default();
        }
        fields.retain(|(key, _)| self.keep_local(key));
        fields.extend(self.local.iter().rev().cloned());
        Pax::from_fields(fields)
    }

    pub(super) fn read_overrides(&self, local: bool) -> impl Iterator<Item = &(Vec<u8>, Vec<u8>)> {
        let fields = if local { &self.local } else { &self.global };
        fields.iter().rev()
    }

    pub(super) fn global_path(&self, label_header: bool, initial: bool) -> Option<&Path> {
        (label_header || initial && !self.global.is_empty()).then_some(())?;
        self.read_overrides(false)
            .filter(|_| initial)
            .chain(self.read_overrides(true))
            .find(|(key, _)| key == b"path")
            .map(|(_, value)| Path::new(OsStr::from_bytes(value)))
    }

    pub(super) fn header_name(&self, member: Option<&Path>, number: u64) -> Vec<u8> {
        let posix = std::env::var_os("POSIXLY_CORRECT").is_some();
        if member.is_some() {
            let template = self.local_name.as_deref().unwrap_or(if posix {
                b"%d/PaxHeaders.%p/%f"
            } else {
                b"%d/PaxHeaders/%f"
            });
            format_name(template, member, number)
        } else if let Some(template) = &self.global_name {
            format_name(template, None, number)
        } else {
            let tmp = std::env::var_os("TMPDIR").unwrap_or_else(|| "/tmp".into());
            let mut name = tmp.as_bytes().to_vec();
            name.extend_from_slice(&format_name(
                if posix {
                    b"/GlobalHead.%p.%n"
                } else {
                    b"/GlobalHead.%n"
                },
                None,
                number,
            ));
            name
        }
    }

    pub(super) fn header_time(&self, local: bool, fallback: u64) -> u64 {
        if local {
            self.local_mtime
        } else {
            self.global_mtime
        }
        .unwrap_or(fallback)
    }
}

fn parse_header_mtime(bytes: &[u8]) -> Option<u64> {
    let digits = bytes.strip_prefix(b"-").unwrap_or(bytes);
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let value = std::str::from_utf8(bytes).ok()?.parse::<i64>().ok()?;
    Some((value.max(0) as u64).min(0o77777777777))
}

fn matches(pattern: &CString, key: &[u8]) -> bool {
    let Ok(key) = CString::new(key) else {
        return false;
    };
    // SAFETY: pattern and key point to live, terminated C strings.
    unsafe { libc::fnmatch(pattern.as_ptr(), key.as_ptr(), 0) == 0 }
}

fn format_name(mut template: &[u8], member: Option<&Path>, number: u64) -> Vec<u8> {
    let (directory, base) = member.map_or((&b""[..], &b""[..]), |member| {
        let bytes = member.as_os_str().as_bytes();
        let end = bytes
            .iter()
            .rposition(|&byte| byte != b'/')
            .map_or(bytes.len().min(1), |i| i + 1);
        let bytes = &bytes[..end];
        let start = bytes
            .iter()
            .rposition(|&byte| byte == b'/')
            .map_or(0, |i| i + 1);
        let parent_end = bytes[..start]
            .iter()
            .rposition(|&byte| byte != b'/')
            .map_or(0, |i| i + 1);
        let parent = if parent_end != 0 {
            &bytes[..parent_end]
        } else if start != 0 {
            b"/"
        } else {
            b"."
        };
        (parent, &bytes[start..])
    });
    let mut name = Vec::new();
    while let Some((&byte, rest)) = template.split_first() {
        template = rest;
        if byte != b'%' || rest.is_empty() {
            name.push(byte);
            continue;
        }
        template = &rest[1..];
        match rest[0] {
            b'd' => name.extend_from_slice(directory),
            b'f' => name.extend_from_slice(base),
            b'p' => name.extend_from_slice(std::process::id().to_string().as_bytes()),
            b'n' => name.extend_from_slice(number.to_string().as_bytes()),
            b'%' => name.push(b'%'),
            other => name.extend_from_slice(&[b'%', other]),
        }
    }
    while name.ends_with(b"/") {
        name.pop();
    }
    name
}

//! Extended attributes and ACLs.
//!
//! Tar stores the GNU/star/libarchive PAX conventions:
//!
//! - `SCHILY.xattr.<name>` with the raw attribute value (GNU tar, star, bsdtar)
//! - `LIBARCHIVE.xattr.<name>` with a percent-encoded name and base64 value
//! - `SCHILY.acl.access` / `SCHILY.acl.default` POSIX draft ACL text
//! - `SCHILY.acl.ace` NFSv4 / Darwin ACL text
//!
//! ZIP, 7z, and raw streams have no portable representation. Create warns and
//! completes with exit 2 when portable xattrs or ACLs would be dropped, or
//! fails under `--strict-metadata`.
//!
//! Security labels (`security.*`, `trusted.*`) are recorded in tar by default
//! but restored only with `--preserve security`. OS-internal attributes such as
//! APFS compression and provenance are never stored.

use crate::error::Error;
use crate::plan::MetadataPolicy;
use std::io;
use std::path::Path;

#[cfg(any(target_os = "linux", target_os = "macos", all(test, unix)))]
use std::ffi::{CStr, CString};
#[cfg(target_os = "macos")]
use std::os::unix::ffi::OsStrExt;

const SCHILY_XATTR: &str = "SCHILY.xattr.";
const LIBARCHIVE_XATTR: &str = "LIBARCHIVE.xattr.";
const SCHILY_ACL_ACCESS: &str = "SCHILY.acl.access";
const SCHILY_ACL_DEFAULT: &str = "SCHILY.acl.default";
const SCHILY_ACL_ACE: &str = "SCHILY.acl.ace";

const ACL_EA_ACCESS: &str = "system.posix_acl_access";
const ACL_EA_DEFAULT: &str = "system.posix_acl_default";

#[derive(Debug, Clone, Default)]
pub struct ExtendedAttrs {
    pub xattrs: Vec<(String, Vec<u8>)>,
    pub acl_access: Option<String>,
    pub acl_default: Option<String>,
    pub acl_nfs4: Option<String>,
}

impl ExtendedAttrs {
    pub fn is_empty(&self) -> bool {
        self.xattrs.is_empty()
            && self.acl_access.is_none()
            && self.acl_default.is_none()
            && self.acl_nfs4.is_none()
    }

    pub fn has_portable(&self) -> bool {
        self.xattrs
            .iter()
            .any(|(name, _)| classify(name) == AttrClass::Portable)
            || self.acl_access.is_some()
            || self.acl_default.is_some()
            || self.acl_nfs4.is_some()
    }

    pub fn has_security(&self) -> bool {
        self.xattrs
            .iter()
            .any(|(name, _)| classify(name) == AttrClass::Security)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttrClass {
    Internal,
    Security,
    Acl,
    Portable,
}

fn classify(name: &str) -> AttrClass {
    if name == ACL_EA_ACCESS || name == ACL_EA_DEFAULT || name == "system.nfs4_acl" {
        return AttrClass::Acl;
    }
    if name.starts_with("security.") || name.starts_with("trusted.") {
        return AttrClass::Security;
    }
    match name {
        "com.apple.decmpfs" | "com.apple.provenance" | "com.apple.rootless" => AttrClass::Internal,
        _ => AttrClass::Portable,
    }
}

pub fn collect(path: &Path, follow: bool) -> Result<ExtendedAttrs, Error> {
    collect_with_dir_hint(path, follow, None)
}

/// As [`collect`], but with the caller's knowledge of whether `path` is a
/// directory.
///
/// Only directories can carry a default ACL, so without the hint this has to
/// `stat` every entry just to decide whether to look for one — a syscall per
/// file, on a path that already has the metadata in hand.
pub fn collect_with_dir_hint(
    path: &Path,
    follow: bool,
    is_dir: Option<bool>,
) -> Result<ExtendedAttrs, Error> {
    #[cfg(unix)]
    {
        collect_unix(path, follow, is_dir)
    }
    #[cfg(not(unix))]
    {
        let _ = (path, follow, is_dir);
        Ok(ExtendedAttrs::default())
    }
}

pub fn pax_records(attrs: &ExtendedAttrs) -> Vec<(String, Vec<u8>)> {
    let mut records = Vec::new();
    for (name, value) in &attrs.xattrs {
        records.push((format!("{SCHILY_XATTR}{name}"), value.clone()));
    }
    if let Some(text) = &attrs.acl_access {
        records.push((SCHILY_ACL_ACCESS.to_string(), text.as_bytes().to_vec()));
    }
    if let Some(text) = &attrs.acl_default {
        records.push((SCHILY_ACL_DEFAULT.to_string(), text.as_bytes().to_vec()));
    }
    if let Some(text) = &attrs.acl_nfs4 {
        records.push((SCHILY_ACL_ACE.to_string(), text.as_bytes().to_vec()));
    }
    records
}

pub fn parse_pax<'a, I>(exts: I) -> ExtendedAttrs
where
    I: IntoIterator<Item = Result<::tar::PaxExtension<'a>, io::Error>>,
{
    let mut attrs = ExtendedAttrs::default();
    let mut seen_schily: Vec<String> = Vec::new();
    for ext in exts {
        let Ok(ext) = ext else {
            continue;
        };
        let Ok(key) = ext.key() else {
            continue;
        };
        if let Some(name) = key.strip_prefix(SCHILY_XATTR) {
            if classify(name) == AttrClass::Internal {
                continue;
            }
            seen_schily.push(name.to_string());
            attrs
                .xattrs
                .push((name.to_string(), ext.value_bytes().to_vec()));
        } else if let Some(encoded) = key.strip_prefix(LIBARCHIVE_XATTR) {
            let name = percent_decode(encoded);
            if classify(&name) == AttrClass::Internal {
                continue;
            }
            if seen_schily.iter().any(|seen| seen == &name) {
                continue;
            }
            if let Some(value) = decode_base64(ext.value_bytes()) {
                attrs.xattrs.push((name, value));
            }
        } else if key == SCHILY_ACL_ACCESS {
            if let Ok(text) = ext.value() {
                attrs.acl_access = Some(text.to_string());
            }
        } else if key == SCHILY_ACL_DEFAULT {
            if let Ok(text) = ext.value() {
                attrs.acl_default = Some(text.to_string());
            }
        } else if key == SCHILY_ACL_ACE
            && let Ok(text) = ext.value()
        {
            attrs.acl_nfs4 = Some(text.to_string());
        }
    }
    attrs
}

pub fn apply(
    path: &Path,
    attrs: &ExtendedAttrs,
    policy: MetadataPolicy,
    strict: bool,
) -> Result<bool, Error> {
    let mut dropped = false;
    if policy.acls {
        dropped |= apply_acl(path, attrs.acl_access.as_deref(), AclKind::Access, strict)?;
        dropped |= apply_acl(path, attrs.acl_default.as_deref(), AclKind::Default, strict)?;
        dropped |= apply_acl(path, attrs.acl_nfs4.as_deref(), AclKind::Nfs4, strict)?;
    } else if attrs.acl_access.is_some() || attrs.acl_default.is_some() || attrs.acl_nfs4.is_some()
    {
        // Opting out is explicit; do not warn.
    }
    for (name, value) in &attrs.xattrs {
        match classify(name) {
            AttrClass::Internal | AttrClass::Acl => continue,
            AttrClass::Security if !policy.security => continue,
            AttrClass::Portable if !policy.xattrs => continue,
            AttrClass::Security | AttrClass::Portable => {
                dropped |= set_xattr(path, name, value, strict)?;
            }
        }
    }
    Ok(dropped)
}

pub fn drop_reason(
    attrs: &ExtendedAttrs,
    format: &str,
    strict: bool,
) -> Result<Option<String>, Error> {
    if attrs.is_empty() {
        return Ok(None);
    }
    let portable = attrs.has_portable();
    let security = attrs.has_security();
    if !portable && !security {
        return Ok(None);
    }
    if strict && (portable || security) {
        return Err(Error::usage(format!(
            "{format} does not store extended attributes or ACLs (needed by --strict-metadata)"
        )));
    }
    if portable {
        Ok(Some(format!(
            "{format} does not store extended attributes or ACLs; dropping"
        )))
    } else {
        // Security labels in ZIP/7z are omitted without a per-file warning;
        // tar is the format that preserves them. --strict-metadata still fails.
        Ok(None)
    }
}

#[derive(Clone, Copy)]
enum AclKind {
    Access,
    Default,
    Nfs4,
}

fn apply_acl(path: &Path, text: Option<&str>, kind: AclKind, strict: bool) -> Result<bool, Error> {
    let Some(text) = text else {
        return Ok(false);
    };
    match kind {
        AclKind::Access | AclKind::Default => apply_posix_acl(path, text, kind, strict),
        AclKind::Nfs4 => apply_nfs4_acl(path, text, strict),
    }
}

fn apply_posix_acl(path: &Path, text: &str, kind: AclKind, strict: bool) -> Result<bool, Error> {
    #[cfg(target_os = "linux")]
    {
        let name = match kind {
            AclKind::Access => ACL_EA_ACCESS,
            AclKind::Default => ACL_EA_DEFAULT,
            AclKind::Nfs4 => return Ok(false),
        };
        match posix_acl_to_xattr(text) {
            Ok(bytes) => set_xattr(path, name, &bytes, strict),
            Err(err) => metadata_issue(path, &err, strict),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = kind;
        metadata_issue(
            path,
            &format!("POSIX ACL is not supported on this platform: {text}"),
            strict,
        )
    }
}

fn apply_nfs4_acl(path: &Path, text: &str, strict: bool) -> Result<bool, Error> {
    #[cfg(target_os = "macos")]
    {
        match darwin_set_acl(path, text) {
            Ok(()) => Ok(false),
            Err(err) => metadata_issue(path, &err.to_string(), strict),
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = text;
        metadata_issue(
            path,
            "NFSv4/Darwin ACL is not supported on this platform",
            strict,
        )
    }
}

fn set_xattr(path: &Path, name: &str, value: &[u8], strict: bool) -> Result<bool, Error> {
    #[cfg(unix)]
    {
        match xattr::set(path, name, value) {
            Ok(()) => Ok(false),
            Err(err) => metadata_issue(
                path,
                &format!("failed to restore xattr '{name}': {err}"),
                strict,
            ),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = value;
        metadata_issue(
            path,
            &format!("extended attribute '{name}' cannot be restored on this platform"),
            strict,
        )
    }
}

fn metadata_issue(path: &Path, reason: &str, strict: bool) -> Result<bool, Error> {
    if strict {
        return Err(Error::usage(format!("{}: {reason}", path.display())));
    }
    eprintln!("xc: {}: {reason}", path.display());
    Ok(true)
}

#[cfg(unix)]
#[cfg(target_os = "linux")]
fn is_dir_hint(path: &Path, is_dir: Option<bool>) -> bool {
    is_dir.unwrap_or_else(|| {
        std::fs::symlink_metadata(path)
            .map(|meta| meta.is_dir())
            .unwrap_or(false)
    })
}

#[cfg(unix)]
fn collect_unix(path: &Path, follow: bool, is_dir: Option<bool>) -> Result<ExtendedAttrs, Error> {
    let mut attrs = ExtendedAttrs::default();
    let listed = if follow {
        xattr::list_deref(path)
    } else {
        xattr::list(path)
    };
    // Whether the listing itself named an ACL. `listxattr` reports POSIX ACLs
    // under their own names, so this is an exact answer rather than a guess:
    // verified on ext4, ZFS and tmpfs, where a file carrying an ACL lists
    // `system.posix_acl_access` and a directory with a default ACL lists
    // `system.posix_acl_default`.
    //
    // `None` means the listing could not be taken at all (the filesystem does
    // not support extended attributes), in which case the old unconditional
    // probe is kept rather than assuming absence.
    // Read only by the Linux block below, which decides whether to fetch an
    // ACL the listing actually named. Produced as the value of the match
    // rather than assigned inside it: the assigning form left a write that no
    // other platform ever reads, and `allow(unused_variables)` on the binding
    // does not cover a dead write.
    #[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
    let listed_acls: Option<(bool, bool)> = match listed {
        Ok(names) => {
            let mut saw_access = false;
            let mut saw_default = false;
            for name in names {
                let Some(name) = name.to_str() else {
                    continue;
                };
                match classify(name) {
                    AttrClass::Acl => {
                        saw_access |= name == ACL_EA_ACCESS;
                        saw_default |= name == ACL_EA_DEFAULT;
                        continue;
                    }
                    AttrClass::Internal => continue,
                    AttrClass::Security | AttrClass::Portable => {}
                }
                let value = if follow {
                    xattr::get_deref(path, name)
                } else {
                    xattr::get(path, name)
                };
                match value {
                    Ok(Some(value)) => attrs.xattrs.push((name.to_string(), value)),
                    Ok(None) => {}
                    Err(err) if unsupported_xattr(&err) => {}
                    Err(err) => return Err(Error::io_path(path, err)),
                }
            }
            Some((saw_access, saw_default))
        }
        Err(err) if unsupported_xattr(&err) => None,
        Err(err) => return Err(Error::io_path(path, err)),
    };

    #[cfg(target_os = "linux")]
    {
        // Only fetch an ACL the listing said is there. Probing unconditionally
        // cost two syscalls per entry that returned nothing on any tree without
        // ACLs -- 783,690 of them on `corpora/split`, ~20% of the pack's CPU.
        let (want_access, want_default) = match listed_acls {
            Some(seen) => seen,
            // No usable listing: fall back to asking, rather than assuming.
            None => (true, is_dir_hint(path, is_dir)),
        };
        if want_access {
            attrs.acl_access = read_posix_acl(path, ACL_EA_ACCESS, follow)?;
        }
        if want_default {
            attrs.acl_default = read_posix_acl(path, ACL_EA_DEFAULT, follow)?;
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = is_dir;
        attrs.acl_nfs4 = darwin_get_acl(path)?;
    }
    let _ = follow;
    Ok(attrs)
}

/// Errors that mean "this filesystem has no extended attributes here", as
/// opposed to a real failure.
///
/// Compared rather than pattern-matched: `EOPNOTSUPP` and `ENOTSUP` are the
/// same number on Linux and different numbers on macOS, so a pattern listing
/// both is *unreachable* on one platform and *required* on the other. A slice
/// is the same test on every platform and warns on neither.
#[cfg(unix)]
fn unsupported_xattr(err: &io::Error) -> bool {
    const UNSUPPORTED: &[i32] = &[
        libc::EOPNOTSUPP,
        libc::ENOTSUP,
        libc::ENOTTY,
        libc::ENOENT,
        libc::EPERM,
    ];
    err.raw_os_error()
        .is_some_and(|code| UNSUPPORTED.contains(&code))
}

#[cfg(target_os = "linux")]
fn read_posix_acl(path: &Path, name: &str, follow: bool) -> Result<Option<String>, Error> {
    let value = if follow {
        xattr::get_deref(path, name)
    } else {
        xattr::get(path, name)
    };
    match value {
        Ok(Some(bytes)) => posix_acl_from_xattr(&bytes)
            .map(Some)
            .map_err(|err| Error::io_path(path, io::Error::other(err))),
        Ok(None) => Ok(None),
        Err(err) if unsupported_xattr(&err) => Ok(None),
        Err(err) => Err(Error::io_path(path, err)),
    }
}

#[cfg(any(target_os = "linux", test))]
const ACL_USER_OBJ: u16 = 0x01;
#[cfg(any(target_os = "linux", test))]
const ACL_USER: u16 = 0x02;
#[cfg(any(target_os = "linux", test))]
const ACL_GROUP_OBJ: u16 = 0x04;
#[cfg(any(target_os = "linux", test))]
const ACL_GROUP: u16 = 0x08;
#[cfg(any(target_os = "linux", test))]
const ACL_MASK: u16 = 0x10;
#[cfg(any(target_os = "linux", test))]
const ACL_OTHER: u16 = 0x20;
#[cfg(any(target_os = "linux", test))]
const ACL_EA_VERSION: u32 = 2;
#[cfg(any(target_os = "linux", test))]
const ACL_UNDEFINED_ID: u32 = 0xFFFF_FFFF;

#[cfg(any(target_os = "linux", test))]
fn posix_acl_from_xattr(bytes: &[u8]) -> Result<String, String> {
    if bytes.len() < 4 || !(bytes.len() - 4).is_multiple_of(8) {
        return Err("malformed POSIX ACL xattr".into());
    }
    let version = u32::from_le_bytes(bytes[0..4].try_into().unwrap());
    if version != ACL_EA_VERSION {
        return Err(format!("unsupported POSIX ACL version {version}"));
    }
    let mut parts = Vec::new();
    // Fixed-size chunks, so the field reads are array indexing rather than
    // fallible slice conversions -- three `unwrap`s that could never fire.
    let (entries, _trailing) = bytes[4..].as_chunks::<8>();
    for chunk in entries {
        let tag = u16::from_le_bytes([chunk[0], chunk[1]]);
        let perm = u16::from_le_bytes([chunk[2], chunk[3]]);
        let id = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        let perm = perm_text(perm);
        let part = match tag {
            ACL_USER_OBJ => format!("user::{perm}"),
            ACL_USER => named_acl_entry("user", id, &perm),
            ACL_GROUP_OBJ => format!("group::{perm}"),
            ACL_GROUP => named_acl_entry("group", id, &perm),
            ACL_MASK => format!("mask::{perm}"),
            ACL_OTHER => format!("other::{perm}"),
            other => return Err(format!("unknown POSIX ACL tag {other}")),
        };
        parts.push(part);
    }
    Ok(parts.join(","))
}

#[cfg(any(target_os = "linux", test))]
fn posix_acl_to_xattr(text: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::from(ACL_EA_VERSION.to_le_bytes());
    for raw in text.split(',') {
        let entry = raw.trim();
        if entry.is_empty() {
            continue;
        }
        let mut fields = entry.split(':');
        let kind = fields
            .next()
            .ok_or_else(|| format!("malformed ACL '{entry}'"))?;
        let qualifier = fields
            .next()
            .ok_or_else(|| format!("malformed ACL '{entry}'"))?;
        let perm = fields
            .next()
            .ok_or_else(|| format!("malformed ACL '{entry}'"))?;
        let id_field = fields.next();
        if fields.next().is_some() {
            return Err(format!("malformed ACL '{entry}'"));
        }
        let perm = parse_perm(perm)?;
        let (tag, id) = match kind {
            "user" if qualifier.is_empty() => (ACL_USER_OBJ, ACL_UNDEFINED_ID),
            "user" => (ACL_USER, lookup_id(qualifier, id_field, true)?),
            "group" if qualifier.is_empty() => (ACL_GROUP_OBJ, ACL_UNDEFINED_ID),
            "group" => (ACL_GROUP, lookup_id(qualifier, id_field, false)?),
            "mask" => (ACL_MASK, ACL_UNDEFINED_ID),
            "other" => (ACL_OTHER, ACL_UNDEFINED_ID),
            other => return Err(format!("unknown ACL tag '{other}'")),
        };
        out.extend_from_slice(&tag.to_le_bytes());
        out.extend_from_slice(&perm.to_le_bytes());
        out.extend_from_slice(&id.to_le_bytes());
    }
    Ok(out)
}

#[cfg(any(target_os = "linux", test))]
fn perm_text(perm: u16) -> String {
    format!(
        "{}{}{}",
        if perm & 4 != 0 { 'r' } else { '-' },
        if perm & 2 != 0 { 'w' } else { '-' },
        if perm & 1 != 0 { 'x' } else { '-' }
    )
}

#[cfg(any(target_os = "linux", test))]
fn parse_perm(text: &str) -> Result<u16, String> {
    if text.len() != 3 {
        return Err(format!("malformed ACL permission '{text}'"));
    }
    let bytes = text.as_bytes();
    let mut perm = 0u16;
    match bytes[0] {
        b'r' => perm |= 4,
        b'-' => {}
        _ => return Err(format!("malformed ACL permission '{text}'")),
    }
    match bytes[1] {
        b'w' => perm |= 2,
        b'-' => {}
        _ => return Err(format!("malformed ACL permission '{text}'")),
    }
    match bytes[2] {
        b'x' => perm |= 1,
        b'-' => {}
        _ => return Err(format!("malformed ACL permission '{text}'")),
    }
    Ok(perm)
}

#[cfg(any(target_os = "linux", test))]
fn named_acl_entry(kind: &str, id: u32, perm: &str) -> String {
    if let Some(name) = lookup_name(id, kind == "user") {
        format!("{kind}:{name}:{perm}:{id}")
    } else {
        format!("{kind}:{id}:{perm}")
    }
}

#[cfg(any(target_os = "linux", test))]
fn lookup_id(qualifier: &str, id_field: Option<&str>, user: bool) -> Result<u32, String> {
    if let Some(id) = id_field {
        return id.parse().map_err(|_| format!("malformed ACL id '{id}'"));
    }
    if let Ok(id) = qualifier.parse() {
        return Ok(id);
    }
    // `lookup_named_id` consults the passwd/group database on unix and
    // answers `None` where there is none, so the call is unconditional and
    // the platform difference lives in one place.
    if let Some(id) = lookup_named_id(qualifier, user) {
        return Ok(id);
    }
    Err(format!("cannot resolve ACL qualifier '{qualifier}'"))
}

#[cfg(any(target_os = "linux", test))]
fn lookup_name(id: u32, user: bool) -> Option<String> {
    #[cfg(unix)]
    {
        if user {
            let pwd = unsafe { libc::getpwuid(id as libc::uid_t) };
            if pwd.is_null() {
                return None;
            }
            let name = unsafe { CStr::from_ptr((*pwd).pw_name) };
            name.to_str().ok().map(str::to_string)
        } else {
            let grp = unsafe { libc::getgrgid(id as libc::gid_t) };
            if grp.is_null() {
                return None;
            }
            let name = unsafe { CStr::from_ptr((*grp).gr_name) };
            name.to_str().ok().map(str::to_string)
        }
    }
    #[cfg(not(unix))]
    {
        // No passwd/group database to consult, so the ACL entry keeps its
        // numeric form -- which is exactly what a name that does not resolve
        // has always produced on unix too.
        let _ = (id, user);
        None
    }
}

#[cfg(any(target_os = "linux", test))]
fn lookup_named_id(name: &str, user: bool) -> Option<u32> {
    #[cfg(unix)]
    {
        let c = CString::new(name).ok()?;
        if user {
            let pwd = unsafe { libc::getpwnam(c.as_ptr()) };
            if pwd.is_null() {
                None
            } else {
                Some(unsafe { (*pwd).pw_uid } as u32)
            }
        } else {
            let grp = unsafe { libc::getgrnam(c.as_ptr()) };
            if grp.is_null() {
                None
            } else {
                Some(unsafe { (*grp).gr_gid } as u32)
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (name, user);
        None
    }
}

#[cfg(target_os = "macos")]
mod darwin_acl {
    use std::os::raw::{c_char, c_int, c_void};

    pub const ACL_TYPE_EXTENDED: c_int = 0x0000_0100;

    unsafe extern "C" {
        pub fn acl_get_file(path: *const c_char, ty: c_int) -> *mut c_void;
        pub fn acl_set_file(path: *const c_char, ty: c_int, acl: *mut c_void) -> c_int;
        pub fn acl_to_text(acl: *mut c_void, len_p: *mut isize) -> *mut c_char;
        pub fn acl_from_text(buf: *const c_char) -> *mut c_void;
        pub fn acl_free(obj: *mut c_void) -> c_int;
    }
}

#[cfg(target_os = "macos")]
fn darwin_get_acl(path: &Path) -> Result<Option<String>, Error> {
    let c = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        Error::io_path(
            path,
            io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"),
        )
    })?;
    let acl = unsafe { darwin_acl::acl_get_file(c.as_ptr(), darwin_acl::ACL_TYPE_EXTENDED) };
    if acl.is_null() {
        return Ok(None);
    }
    let text = unsafe { darwin_acl::acl_to_text(acl, std::ptr::null_mut()) };
    if text.is_null() {
        unsafe { darwin_acl::acl_free(acl) };
        return Ok(None);
    }
    let value = unsafe { CStr::from_ptr(text) }
        .to_string_lossy()
        .into_owned();
    unsafe {
        darwin_acl::acl_free(text as *mut libc::c_void);
        darwin_acl::acl_free(acl);
    }
    if value.trim().is_empty() {
        Ok(None)
    } else {
        Ok(Some(value))
    }
}

#[cfg(target_os = "macos")]
fn darwin_set_acl(path: &Path, text: &str) -> io::Result<()> {
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"))?;
    let c_text = CString::new(text)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in ACL text"))?;
    let acl = unsafe { darwin_acl::acl_from_text(c_text.as_ptr()) };
    if acl.is_null() {
        return Err(io::Error::last_os_error());
    }
    let rc =
        unsafe { darwin_acl::acl_set_file(c_path.as_ptr(), darwin_acl::ACL_TYPE_EXTENDED, acl) };
    unsafe { darwin_acl::acl_free(acl) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (from_hex(bytes[i + 1]), from_hex(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn from_hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_base64(input: &[u8]) -> Option<Vec<u8>> {
    let filtered: Vec<u8> = input
        .iter()
        .copied()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if filtered.is_empty() {
        return Some(Vec::new());
    }
    let mut data = Vec::with_capacity(filtered.len());
    for b in filtered {
        data.push(base64_val(b)?);
    }
    while data.len() % 4 != 0 {
        data.push(0xFF); // padding sentinel
    }
    let mut out = Vec::new();
    let (groups, _trailing) = data.as_chunks::<4>();
    for chunk in groups {
        let pad = chunk.iter().filter(|&&b| b == 0xFF).count();
        let c0 = if chunk[0] == 0xFF { 0 } else { chunk[0] };
        let c1 = if chunk[1] == 0xFF { 0 } else { chunk[1] };
        let c2 = if chunk[2] == 0xFF { 0 } else { chunk[2] };
        let c3 = if chunk[3] == 0xFF { 0 } else { chunk[3] };
        out.push((c0 << 2) | (c1 >> 4));
        if pad < 2 {
            out.push((c1 << 4) | (c2 >> 2));
        }
        if pad < 1 {
            out.push((c2 << 6) | c3);
        }
    }
    Some(out)
}

fn base64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        b'=' => Some(0xFF),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posix_acl_round_trip_text() {
        let text = "user::rw-,group::r--,other::r--,mask::r--,user:0:rwx";
        let bytes = posix_acl_to_xattr(text).unwrap();
        let back = posix_acl_from_xattr(&bytes).unwrap();
        assert!(back.starts_with("user::rw-"), "{back}");
        assert!(back.contains("group::r--"), "{back}");
        assert!(back.contains("other::r--"), "{back}");
    }

    #[test]
    fn libarchive_base64_decodes_short_values() {
        assert_eq!(decode_base64(b"eQ"), Some(b"y".to_vec()));
        assert_eq!(decode_base64(b"eQ=="), Some(b"y".to_vec()));
    }

    #[test]
    fn percent_decode_names() {
        assert_eq!(percent_decode("user.foo"), "user.foo");
        assert_eq!(percent_decode("user.foo%2Fbar"), "user.foo/bar");
    }
}

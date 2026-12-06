use anyhow::{Result, anyhow, bail};
use std::collections::HashSet;
use std::ffi::{CStr, CString, OsStr, OsString};
use std::io::{self, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use xc_core::entry::{Entry, Kind, stripped};

pub(crate) const MEMBER: u8 = 1;
pub(crate) const SYMLINK: u8 = 2;
pub(crate) const HARDLINK: u8 = 4;
const ALL: u8 = MEMBER | SYMLINK | HARDLINK;

unsafe extern "C" {
    fn xc_regex_subexpressions(regex: *const libc::regex_t) -> usize;
}

struct Regex {
    inner: Box<libc::regex_t>,
    groups: usize,
}

impl Regex {
    fn new(pattern: &[u8], flags: libc::c_int) -> Result<Self> {
        let pattern = CString::new(pattern)?;
        let mut inner = Box::<libc::regex_t>::new_uninit();
        // SAFETY: pattern is NUL-terminated and inner has space for a regex_t.
        let status = unsafe { libc::regcomp(inner.as_mut_ptr(), pattern.as_ptr(), flags) };
        if status != 0 {
            let mut error = [0; 512];
            // SAFETY: regerror accepts the regex passed to the failed regcomp.
            // It writes a NUL-terminated diagnostic to the sized output buffer.
            unsafe {
                libc::regerror(status, inner.as_ptr(), error.as_mut_ptr(), error.len());
                bail!(
                    "Invalid transform expression: {}",
                    CStr::from_ptr(error.as_ptr()).to_string_lossy()
                );
            }
        }
        // SAFETY: regcomp initialized inner on success. Access the group count
        // through the system header instead of assuming a regex_t layout.
        let inner = unsafe { inner.assume_init() };
        let groups = unsafe { xc_regex_subexpressions(&*inner) };
        Ok(Self { inner, groups })
    }

    fn find(&self, input: &CStr, matches: &mut [libc::regmatch_t]) -> Result<bool> {
        // SAFETY: the regex is compiled and the output slice has matches.len() entries.
        let status = unsafe {
            libc::regexec(
                &*self.inner,
                input.as_ptr(),
                matches.len(),
                matches.as_mut_ptr(),
                0,
            )
        };
        match status {
            0 => Ok(true),
            libc::REG_NOMATCH => Ok(false),
            _ => bail!("regular expression matching failed (status {status})"),
        }
    }
}

impl Drop for Regex {
    fn drop(&mut self) {
        // SAFETY: construction calls regcomp successfully and only this owner frees it.
        unsafe { libc::regfree(&mut *self.inner) }
    }
}

#[derive(Clone, Copy)]
enum Case {
    Lower,
    Upper,
}

impl Case {
    fn apply(self, byte: &mut u8) {
        match self {
            Self::Lower => byte.make_ascii_lowercase(),
            Self::Upper => byte.make_ascii_uppercase(),
        }
    }
}

enum Replacement {
    Literal(Vec<u8>),
    Capture(usize),
    Case(Option<Case>),
    Next(Case),
}

struct Rule {
    regex: Regex,
    replacement: Vec<Replacement>,
    global: bool,
    first: usize,
    scope: u8,
}

impl Rule {
    fn replace(&self, input: &[u8]) -> Result<Vec<u8>> {
        let input = CString::new(input)?;
        let bytes = input.as_bytes_with_nul();
        let end = bytes.len() - 1;
        let mut matches = vec![
            libc::regmatch_t {
                rm_so: -1,
                rm_eo: -1
            };
            self.regex.groups + 1
        ];
        let mut out = Vec::new();
        let mut current = 0;
        let mut count = 0;
        // GNU tar evaluates each subsequent match against the remaining suffix,
        // with no match attempted after reaching the final NUL.
        while current < end {
            let rest = &bytes[current..];
            // SAFETY: rest is a suffix of a CString that includes its only NUL.
            let subject = unsafe { CStr::from_bytes_with_nul_unchecked(rest) };
            if !self.regex.find(subject, &mut matches)? {
                break;
            }
            let range = &matches[0];
            let start = range.rm_so as usize;
            let matched_end = range.rm_eo as usize;
            count += 1;
            if count < self.first {
                out.extend_from_slice(&rest[..matched_end]);
            } else {
                out.extend_from_slice(&rest[..start]);
                self.emit(&mut out, rest, &matches);
                if !self.global {
                    current += matched_end;
                    break;
                }
            }
            current += matched_end;
            if start == matched_end && current < end {
                // A zero-width global match must consume one byte to make progress.
                out.push(bytes[current]);
                current += 1;
            }
        }
        out.extend_from_slice(&bytes[current..end]);
        Ok(out)
    }

    fn emit(&self, out: &mut Vec<u8>, matched: &[u8], matches: &[libc::regmatch_t]) {
        let mut case = None;
        let mut next = None;
        for part in &self.replacement {
            let bytes = match part {
                Replacement::Literal(bytes) => bytes.as_slice(),
                Replacement::Capture(index) => {
                    let range = &matches[*index];
                    if range.rm_so < 0 {
                        continue;
                    }
                    &matched[range.rm_so as usize..range.rm_eo as usize]
                }
                Replacement::Case(value) => {
                    case = *value;
                    next = None;
                    continue;
                }
                Replacement::Next(value) => {
                    next = Some(*value);
                    continue;
                }
            };
            let start = out.len();
            out.extend_from_slice(bytes);
            let tail = &mut out[start..];
            if let Some((first, rest)) = tail.split_first_mut() {
                if let Some(conversion) = next.take().or(case) {
                    conversion.apply(first);
                }
                if let Some(conversion) = case {
                    rest.iter_mut().for_each(|byte| conversion.apply(byte));
                }
            } else {
                next = None;
            }
        }
    }
}

pub(super) struct Program {
    rules: Vec<Rule>,
    scope: u8,
}

impl Default for Program {
    fn default() -> Self {
        Self {
            rules: Vec::new(),
            scope: ALL,
        }
    }
}

impl Program {
    pub(super) fn active(&self) -> bool {
        !self.rules.is_empty()
    }

    pub(super) fn add(&mut self, expression: &OsStr) -> Result<()> {
        let mut rest = expression.as_bytes();
        while !rest.is_empty() {
            if let Some(flags) = rest.strip_prefix(b"flags=") {
                let (flags, remaining) = end_statement(flags);
                rest = remaining;
                self.scope = 0;
                for &flag in flags {
                    scope_flag(&mut self.scope, flag)
                        .ok_or_else(|| anyhow!("Unknown transform flag: {}", char::from(flag)))?;
                }
                continue;
            }
            let [b's', delim, expression @ ..] = rest else {
                bail!("Invalid transform expression");
            };
            let (pattern, rest_after_pattern) = field(expression, *delim)?;
            let (replacement, rest_after_replacement) = field(rest_after_pattern, *delim)?;
            let (mut flags, remaining) = end_statement(rest_after_replacement);
            rest = remaining;
            let mut regex_flags = 0;
            let mut global = false;
            let mut first = 1;
            let mut scope = self.scope;
            while let Some((&flag, tail)) = flags.split_first() {
                match flag {
                    b'g' => global = true,
                    b'i' => regex_flags |= libc::REG_ICASE,
                    b'x' => regex_flags |= libc::REG_EXTENDED,
                    b'0'..=b'9' => {
                        let (value, remaining) = match_number(flags);
                        first = value.max(1);
                        flags = remaining;
                        continue;
                    }
                    _ => scope_flag(&mut scope, flag).ok_or_else(|| {
                        anyhow!("Unknown flag in transform expression: {}", char::from(flag))
                    })?,
                }
                flags = tail;
            }
            let regex = Regex::new(pattern, regex_flags)?;
            let replacement = replacement_parts(replacement, *delim, regex.groups)?;
            self.rules.push(Rule {
                regex,
                replacement,
                global: global && !pattern.starts_with(b"^") && !pattern.ends_with(b"$"),
                first,
                scope,
            });
        }
        Ok(())
    }

    pub(super) fn path(&self, path: &Path, scope: u8) -> Result<PathBuf> {
        let mut value = std::borrow::Cow::Borrowed(path.as_os_str().as_bytes());
        for rule in self.rules.iter().filter(|rule| rule.scope & scope != 0) {
            value = std::borrow::Cow::Owned(rule.replace(&value)?);
        }
        Ok(PathBuf::from(OsString::from_vec(value.into_owned())))
    }
}

fn field(mut bytes: &[u8], delim: u8) -> Result<(&[u8], &[u8])> {
    let start = bytes;
    while let Some((&byte, tail)) = bytes.split_first() {
        if byte == delim {
            return Ok((&start[..start.len() - bytes.len()], tail));
        }
        bytes = if byte == b'\\' && !tail.is_empty() {
            &tail[1..]
        } else {
            tail
        };
    }
    bail!("Invalid transform expression")
}

fn end_statement(bytes: &[u8]) -> (&[u8], &[u8]) {
    bytes
        .iter()
        .position(|&byte| byte == b';')
        .map_or((bytes, &[]), |i| (&bytes[..i], &bytes[i + 1..]))
}

fn scope_flag(scope: &mut u8, flag: u8) -> Option<()> {
    let kind = match flag.to_ascii_lowercase() {
        b'r' => MEMBER,
        b's' => SYMLINK,
        b'h' => HARDLINK,
        _ => return None,
    };
    if flag.is_ascii_uppercase() {
        *scope &= !kind;
    } else {
        *scope |= kind;
    }
    Some(())
}

fn number(bytes: &[u8], radix: u32) -> (usize, &[u8]) {
    let mut value = 0usize;
    let mut rest = bytes;
    while let Some((&byte, tail)) = rest.split_first() {
        let Some(digit) = char::from(byte).to_digit(radix) else {
            break;
        };
        value = value
            .saturating_mul(radix as usize)
            .saturating_add(digit as usize);
        rest = tail;
    }
    (value, rest)
}

fn match_number(bytes: &[u8]) -> (usize, &[u8]) {
    if let [b'0', b'x' | b'X', digit, ..] = bytes {
        if digit.is_ascii_hexdigit() {
            return number(&bytes[2..], 16);
        }
    }
    number(bytes, if bytes.starts_with(b"0") { 8 } else { 10 })
}

fn replacement_parts(mut bytes: &[u8], delim: u8, groups: usize) -> Result<Vec<Replacement>> {
    let mut parts = Vec::new();
    let mut literal = Vec::new();
    while let Some((&byte, tail)) = bytes.split_first() {
        bytes = tail;
        let part = match byte {
            b'&' => Replacement::Capture(0),
            b'\\' => {
                let Some((&escaped, tail)) = bytes.split_first() else {
                    bail!("Invalid transform expression");
                };
                let escape = bytes;
                bytes = tail;
                match escaped {
                    b'0'..=b'9' => {
                        let (index, remaining) = number(escape, 10);
                        bytes = remaining;
                        if index > groups {
                            bail!("Invalid transform replacement: back reference out of range");
                        }
                        Replacement::Capture(index)
                    }
                    b'L' => Replacement::Case(Some(Case::Lower)),
                    b'U' => Replacement::Case(Some(Case::Upper)),
                    b'E' => Replacement::Case(None),
                    b'l' => Replacement::Next(Case::Lower),
                    b'u' => Replacement::Next(Case::Upper),
                    other => {
                        let decoded = match other {
                            b'a' => 7,
                            b'b' => 8,
                            b'f' => 12,
                            b'n' => b'\n',
                            b'r' => b'\r',
                            b't' => b'\t',
                            b'v' => 11,
                            b'\\' | b'&' => other,
                            ch if ch == delim => ch,
                            ch => {
                                literal.push(b'\\');
                                ch
                            }
                        };
                        literal.push(decoded);
                        continue;
                    }
                }
            }
            _ => {
                literal.push(byte);
                continue;
            }
        };
        if !literal.is_empty() {
            parts.push(Replacement::Literal(std::mem::take(&mut literal)));
        }
        parts.push(part);
    }
    if !literal.is_empty() {
        parts.push(Replacement::Literal(literal));
    }
    Ok(parts)
}

#[derive(Default)]
pub(super) struct Decoder {
    member_prefixes: HashSet<Vec<u8>>,
    hardlink_prefixes: HashSet<Vec<u8>>,
}

impl Decoder {
    pub(super) fn entry(
        &mut self,
        original: &Entry,
        options: &super::Options,
        display_only: bool,
        err: &mut dyn Write,
    ) -> Result<Entry> {
        let mut entry = original.clone();
        let path = super::without_trailing_slash(&entry.path);
        entry.path = self.decode(path, MEMBER, options, display_only, err)?;
        match &mut entry.kind {
            Kind::Symlink(target) if options.transforms.active() => {
                *target = options.transforms.path(target, SYMLINK)?;
            }
            Kind::Hardlink(target) => {
                *target = self.decode(target, HARDLINK, options, display_only, err)?;
            }
            _ => {}
        }
        Ok(entry)
    }

    fn decode(
        &mut self,
        original: &Path,
        scope: u8,
        options: &super::Options,
        display_only: bool,
        err: &mut dyn Write,
    ) -> Result<PathBuf> {
        let active = options.transforms.active();
        let name = if active {
            options.transforms.path(original, scope)?
        } else {
            original.to_owned()
        };
        let raw = name.as_os_str().as_bytes();
        // Only normalize user-transformed names or names that will be displayed
        // without writing. Keep the default extractor's rejection of unsafe
        // names unchanged, and validate the original before stripping.
        let safe = if options.absolute_names.is_some() {
            raw
        } else if active && name.as_os_str() != original.as_os_str() || display_only {
            let seen = if scope == HARDLINK {
                &mut self.hardlink_prefixes
            } else {
                &mut self.member_prefixes
            };
            non_absolute(raw, scope == HARDLINK, seen, err)?
        } else {
            if options.strip != 0 {
                stripped(&name, 0)?;
            }
            raw
        };
        let suffix = strip_prefix(safe, options.strip);
        // Consecutive separators can leave a slash at the start of the
        // stripped suffix. A named extraction root must still contain it.
        let suffix = if options.top_level.is_some() && options.strip != 0 && !display_only {
            let start = suffix.iter().take_while(|&&byte| byte == b'/').count();
            &suffix[start..]
        } else {
            suffix
        };
        Ok(PathBuf::from(OsStr::from_bytes(suffix)))
    }

    pub(super) fn indexed_name(
        &mut self,
        name: &Path,
        options: &super::Options,
        err: &mut dyn Write,
    ) -> Result<PathBuf> {
        let raw = name.as_os_str().as_bytes();
        let end = raw
            .iter()
            .rposition(|&byte| byte != b'/')
            .map_or(1, |end| end + 1);
        let path = Path::new(OsStr::from_bytes(raw.get(..end).unwrap_or(raw)));
        self.decode(path, MEMBER, options, false, err)
    }
}

fn non_absolute<'a>(
    name: &'a [u8],
    hardlink: bool,
    seen: &mut HashSet<Vec<u8>>,
    err: &mut dyn Write,
) -> io::Result<&'a [u8]> {
    let mut offset = 0;
    let mut skip = 0;
    for component in name.split(|&byte| byte == b'/') {
        if component == b".." {
            skip = offset + component.len();
        }
        offset += component.len() + 1;
    }
    let skip = skip
        + name[skip..]
            .iter()
            .take_while(|&&byte| byte == b'/')
            .count();
    if skip != 0 && seen.insert(name[..skip].to_vec()) {
        let suffix = if hardlink {
            b"hard link targets".as_slice()
        } else {
            b"member names"
        };
        err.write_all(b"xct: Removing leading `")?;
        err.write_all(&name[..skip])?;
        err.write_all(b"' from ")?;
        err.write_all(suffix)?;
        err.write_all(b"\n")?;
    } else if name.is_empty() {
        let suffix = if hardlink {
            "hard link target"
        } else {
            "member name"
        };
        writeln!(err, "xct: Substituting `.' for empty {suffix}")?;
    }
    Ok(if skip == name.len() {
        b"."
    } else {
        &name[skip..]
    })
}

fn strip_prefix(mut name: &[u8], mut count: usize) -> &[u8] {
    if count == 0 {
        return name;
    }
    while name.starts_with(b"/") {
        name = &name[1..];
    }
    while let Some(slash) = name.iter().position(|&byte| byte == b'/') {
        name = &name[slash + 1..];
        count -= 1;
        if count == 0 {
            return name;
        }
        while name.starts_with(b"/") {
            name = &name[1..];
        }
    }
    b""
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_width_global_patterns_advance_past_each_input_byte() {
        let mut program = Program::default();
        program.add(OsStr::new("s/a*/X/g")).unwrap();
        assert_eq!(
            program.path(Path::new("bacc"), MEMBER).unwrap(),
            Path::new("XbXXcXc"),
        );
    }
}

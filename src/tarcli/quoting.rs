//! GNU-style presentation of member names. Matching and paths keep their bytes.

use anyhow::Result;
use std::ffi::{CStr, OsStr};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr;

unsafe extern "C" {
    fn xc_locale_character(
        locale: libc::locale_t,
        input: *const u8,
        size: usize,
        printable: *mut libc::c_int,
    ) -> usize;
}

#[derive(Clone, Copy)]
enum Style {
    Literal,
    Shell,
    ShellAlways,
    ShellEscape,
    ShellEscapeAlways,
    C,
    CMaybe,
    Escape,
    Locale,
    CLocale,
}

struct Locale(libc::locale_t);

impl Default for Locale {
    fn default() -> Self {
        // SAFETY: An empty C string selects the environment's character locale.
        Self(unsafe { libc::newlocale(libc::LC_CTYPE_MASK, c"".as_ptr(), ptr::null_mut()) })
    }
}

impl Drop for Locale {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: This object owns the locale returned by newlocale.
            unsafe { libc::freelocale(self.0) };
        }
    }
}

impl Locale {
    fn codeset(&self) -> &[u8] {
        if self.0.is_null() {
            return b"";
        }
        // SAFETY: The locale owns the NUL-terminated result and outlives this borrow.
        unsafe { CStr::from_ptr(libc::nl_langinfo_l(libc::CODESET, self.0)).to_bytes() }
    }

    fn unit(&self, input: &[u8]) -> (usize, bool) {
        if input[0].is_ascii() || self.0.is_null() {
            return (1, input[0].is_ascii_graphic() || input[0] == b' ');
        }
        let mut printable = 0;
        // SAFETY: Only len bytes can be read and printable points to a live int.
        let width =
            unsafe { xc_locale_character(self.0, input.as_ptr(), input.len(), &mut printable) };
        (width, printable != 0)
    }
}

pub(super) struct Quoting {
    style: Style,
    extra: [bool; 256],
    locale: Locale,
}

impl Default for Quoting {
    fn default() -> Self {
        Self {
            style: Style::Escape,
            extra: [false; 256],
            locale: Locale::default(),
        }
    }
}

#[derive(Clone, Copy)]
struct Unit<'a> {
    rest: &'a [u8],
    bytes: &'a [u8],
    printable: bool,
}

impl Unit<'_> {
    fn single(self) -> Option<u8> {
        (self.bytes.len() == 1).then_some(self.bytes[0])
    }
}

impl Quoting {
    pub(super) fn set_style(&mut self, name: &OsStr) -> Result<()> {
        self.style = match name.as_bytes() {
            b"literal" => Style::Literal,
            b"shell" => Style::Shell,
            b"shell-always" => Style::ShellAlways,
            b"shell-escape" => Style::ShellEscape,
            b"shell-escape-always" => Style::ShellEscapeAlways,
            b"c" => Style::C,
            b"c-maybe" => Style::CMaybe,
            b"escape" => Style::Escape,
            b"locale" => Style::Locale,
            b"clocale" => Style::CLocale,
            _ => {
                let mut quoted = Vec::new();
                let (left, right) = self.locale_quotes(Style::Locale);
                self.backslashes(&mut quoted, name.as_bytes(), left, right, |_| false)?;
                return Err(super::fatal(format!(
                    "Unknown quoting style {}. Try 'xct --quoting-style=help' to get a list.",
                    String::from_utf8_lossy(&quoted)
                )));
            }
        };
        Ok(())
    }

    pub(super) fn set_extra(&mut self, chars: &OsStr, enabled: bool) {
        for &byte in chars.as_bytes() {
            self.extra[usize::from(byte)] = enabled;
        }
    }

    pub(super) fn member(
        &self,
        out: &mut dyn Write,
        path: &Path,
        directory: bool,
    ) -> io::Result<()> {
        let bytes = path.as_os_str().as_bytes();
        if directory && !bytes.ends_with(b"/") {
            let mut name = bytes.to_vec();
            name.push(b'/');
            self.write(out, &name, false)
        } else {
            self.write(out, bytes, false)
        }
    }

    pub(super) fn diagnostic(&self, out: &mut dyn Write, path: &Path) -> io::Result<()> {
        self.write(out, path.as_os_str().as_bytes(), true)
    }

    pub(super) fn prompt_path(&self, out: &mut dyn Write, path: &Path) -> io::Result<()> {
        let (left, right) = self.locale_quotes(Style::Locale);
        self.backslashes(out, path.as_os_str().as_bytes(), left, right, |_| false)
    }

    fn locale_quotes(&self, style: Style) -> (&'static [u8], &'static [u8]) {
        let codeset = self.locale.codeset();
        if codeset.eq_ignore_ascii_case(b"UTF-8") {
            ("‘".as_bytes(), "’".as_bytes())
        } else if codeset.eq_ignore_ascii_case(b"GB18030") {
            (b"\xa1\xae", b"\xa1\xaf")
        } else if matches!(style, Style::CLocale) {
            (b"\"", b"\"")
        } else {
            (b"'", b"'")
        }
    }

    fn units<'a>(&'a self, mut rest: &'a [u8]) -> impl Iterator<Item = Unit<'a>> + 'a {
        std::iter::from_fn(move || {
            if rest.is_empty() {
                return None;
            }
            let (len, printable) = self.locale.unit(rest);
            let unit = Unit {
                rest,
                bytes: &rest[..len],
                printable,
            };
            rest = &rest[len..];
            Some(unit)
        })
    }

    fn write(&self, out: &mut dyn Write, name: &[u8], colon: bool) -> io::Result<()> {
        let forced = |byte: u8| self.extra[usize::from(byte)] || colon && byte == b':';
        match self.style {
            Style::Literal => out.write_all(name),
            Style::Escape => self.backslashes(out, name, b"", b"", forced),
            Style::C => self.backslashes(out, name, b"\"", b"\"", forced),
            Style::Locale | Style::CLocale => {
                let (left, right) = self.locale_quotes(self.style);
                self.backslashes(out, name, left, right, forced)
            }
            Style::CMaybe => {
                if self.units(name).any(|u| {
                    !u.printable
                        || u.single()
                            .is_some_and(|b| b == b'"' || b != b'\\' && forced(b))
                }) {
                    self.backslashes(out, name, b"\"", b"\"", |_| false)
                } else {
                    out.write_all(name)
                }
            }
            Style::Shell | Style::ShellAlways | Style::ShellEscape | Style::ShellEscapeAlways => {
                let always = matches!(self.style, Style::ShellAlways | Style::ShellEscapeAlways);
                let escapes = matches!(self.style, Style::ShellEscape | Style::ShellEscapeAlways);
                let quote = always
                    || name.is_empty()
                    || self.units(name).enumerate().any(|(i, u)| {
                        (escapes && !u.printable)
                            || u.single().is_some_and(|b| {
                                forced(b)
                                    || shell_metachar(b)
                                    || (i == 0 && matches!(b, b'~' | b'#'))
                                    || (name.len() == 1 && matches!(b, b'{' | b'}'))
                            })
                            || u.bytes.iter().skip(1).any(|b| b"[\\^\x60|".contains(b))
                    });
                if quote {
                    self.shell(out, name, escapes, |byte| always && forced(byte))
                } else {
                    out.write_all(name)
                }
            }
        }
    }

    fn backslashes(
        &self,
        out: &mut dyn Write,
        name: &[u8],
        left: &[u8],
        right: &[u8],
        forced: impl Fn(u8) -> bool,
    ) -> io::Result<()> {
        out.write_all(left)?;
        for unit in self.units(name) {
            if !unit.printable || unit.single() == Some(b'\\') {
                escaped(out, unit.bytes)?;
            } else {
                if (!right.is_empty() && unit.rest.starts_with(right))
                    || unit.single().is_some_and(&forced)
                {
                    out.write_all(b"\\")?;
                }
                out.write_all(unit.bytes)?;
            }
        }
        out.write_all(right)
    }

    fn shell(
        &self,
        out: &mut dyn Write,
        name: &[u8],
        escapes: bool,
        forced: impl Fn(u8) -> bool,
    ) -> io::Result<()> {
        let has_apostrophe = name.contains(&b'\'');
        if has_apostrophe
            && self.units(name).all(|u| {
                u.printable
                    && u.single().is_none_or(|b| {
                        b == b' ' || b == b'\'' || !(shell_metachar(b) || b"{}#~".contains(&b))
                    })
            })
        {
            return self.backslashes(out, name, b"\"", b"\"", forced);
        }
        out.write_all(b"'")?;
        // GNU's apostrophe shortcut scans for the double-quoted form
        // before returning to single quotes. A trailing ANSI run remains
        // active as it restarts, affecting its first quote boundary.
        let mut ansi =
            escapes && has_apostrophe && self.units(name).last().is_some_and(|u| !u.printable);
        for unit in self.units(name) {
            if escapes && !unit.printable {
                if !ansi {
                    out.write_all(b"'$'")?;
                }
                ansi = true;
                escaped(out, unit.bytes)?;
            } else if unit.single() == Some(b'\'') {
                out.write_all(b"'\\''")?;
                ansi = false;
            } else {
                if ansi {
                    out.write_all(b"''")?;
                    ansi = false;
                }
                out.write_all(unit.bytes)?;
            }
        }
        out.write_all(b"'")
    }
}

fn shell_metachar(byte: u8) -> bool {
    b" \t\r\n!\"$&'()*;<=>?[\\^\x60|".contains(&byte)
}

fn escaped(out: &mut dyn Write, bytes: &[u8]) -> io::Result<()> {
    if bytes.len() > 1 {
        for &byte in bytes {
            write!(out, "\\{byte:03o}")?;
        }
        return Ok(());
    }
    for &byte in bytes {
        let mnemonic = match byte {
            7 => b'a',
            8 => b'b',
            b'\t' => b't',
            b'\n' => b'n',
            11 => b'v',
            12 => b'f',
            b'\r' => b'r',
            b'\\' => b'\\',
            _ => {
                write!(out, "\\{byte:03o}")?;
                continue;
            }
        };
        out.write_all(&[b'\\', mnemonic])?;
    }
    Ok(())
}

//! Argument-word expansion and child lifetimes for explicit GNU tar commands.
use anyhow::{Context, Result, bail, ensure};
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::process::ExitStatusExt;
use std::process::{Child, Command, ExitStatus};

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct CommandLine(pub OsString);

pub(super) type Environment = Vec<(&'static str, OsString)>;

impl CommandLine {
    pub fn shell(&self, overlay: &Environment) -> Command {
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg(&self.0);
        command.envs(overlay.iter().map(|(key, value)| (*key, value)));
        command
    }

    pub fn command(&self, overlay: &Environment) -> Result<Command> {
        let words = split(&self.0, |name| {
            overlay
                .iter()
                .find(|(key, _)| key.as_bytes() == name)
                .map(|(_, value)| value.clone())
                .or_else(|| std::env::var_os(OsStr::from_bytes(name)))
        })?;
        let (program, args) = words.split_first().context("empty external command")?;
        ensure!(!program.is_empty(), "empty external command name");
        let mut command = Command::new(program);
        command.args(args);
        command.envs(overlay.iter().map(|(key, value)| (*key, value)));
        Ok(command)
    }
}

fn name_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_'
}
fn name_byte(byte: u8) -> bool {
    name_start(byte) || byte.is_ascii_digit()
}

/// Split and expand parameter references without evaluating shell commands.
fn split(
    text: &OsStr,
    mut environment: impl FnMut(&[u8]) -> Option<OsString>,
) -> Result<Vec<OsString>> {
    let mut words = Vec::new();
    let mut word = Vec::new();
    let mut started = false;
    let mut quote = 0;
    let bytes = text.as_bytes();
    let mut i = 0;
    while let Some(&byte) = bytes.get(i) {
        i += 1;
        match byte {
            b' ' | b'\t' | b'\n' if quote == 0 => {
                push_word(&mut words, &mut word, &mut started);
            }
            b'\'' | b'"' if quote == 0 => {
                quote = byte;
                started = true;
            }
            byte if byte == quote => {
                quote = 0;
            }
            b'\\' if quote != b'\'' => {
                let next = *bytes
                    .get(i)
                    .context("trailing escape in external command")?;
                if quote == 0 || matches!(next, b'\\' | b'"' | b'$' | b'`' | b'\n') {
                    i += 1;
                    if next != b'\n' {
                        word.push(next);
                        started = true;
                    }
                } else {
                    word.push(byte);
                    started = true;
                }
            }
            b'$' if quote != b'\'' => {
                let tail = &bytes[i..];
                if tail.starts_with(b"(") {
                    bail!("command substitution is not supported in external command arguments");
                }
                let (name, consumed) = if let Some(braced) = tail.strip_prefix(b"{") {
                    let end = braced
                        .iter()
                        .position(|&b| b == b'}')
                        .context("unclosed variable reference")?;
                    let name = &braced[..end];
                    ensure!(
                        name.first().is_some_and(|&b| name_start(b))
                            && name.iter().copied().all(name_byte),
                        "unsupported parameter expansion in external command"
                    );
                    (name, end + 2)
                } else if tail.first().is_some_and(|&b| name_start(b)) {
                    let len = tail.iter().copied().take_while(|&b| name_byte(b)).count();
                    (&tail[..len], len)
                } else {
                    word.push(byte);
                    started = true;
                    continue;
                };
                i += consumed;
                if let Some(value) = environment(name) {
                    if quote != 0 {
                        word.extend_from_slice(value.as_bytes());
                    } else {
                        for &b in value.as_bytes() {
                            if matches!(b, b' ' | b'\t' | b'\n') {
                                push_word(&mut words, &mut word, &mut started);
                            } else {
                                word.push(b);
                                started = true;
                            }
                        }
                    }
                }
            }
            _ => {
                word.push(byte);
                started = true;
            }
        }
    }
    ensure!(quote == 0, "unclosed quote in external command");
    push_word(&mut words, &mut word, &mut started);
    Ok(words)
}

fn push_word(words: &mut Vec<OsString>, word: &mut Vec<u8>, started: &mut bool) {
    if *started {
        words.push(OsString::from_vec(std::mem::take(word)));
        *started = false;
    }
}

pub(super) struct Running(Option<Child>);

impl Running {
    pub fn new(child: Child) -> Self {
        Self(Some(child))
    }

    pub fn child(&mut self) -> &mut Child {
        self.0.as_mut().expect("live external process")
    }

    pub fn wait(mut self) -> std::io::Result<ExitStatus> {
        let status = self.child().wait()?;
        self.0 = None;
        Ok(status)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

pub(super) fn check_status(status: ExitStatus) -> Result<()> {
    if status.success() {
        Ok(())
    } else if let Some(code) = status.code() {
        bail!("Child returned status {code}\nxct: Error is not recoverable: exiting now")
    } else if let Some(signal) = status.signal() {
        bail!("Child died with signal {signal}\nxct: Error is not recoverable: exiting now")
    } else {
        bail!("external command failed: {status}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_words_preserve_quoting_and_expand_literals() {
        let words = split(
            OsStr::new(r#"prog "data $VAR" '$VAR' pre"${PID}" \; "" $UNSET"#),
            |key| match key {
                b"VAR" => Some("one two".into()),
                b"PID" => Some("321".into()),
                _ => None,
            },
        )
        .unwrap();
        assert_eq!(words, ["prog", "data one two", "$VAR", "pre321", ";", ""]);
        assert!(split(OsStr::new("prog $(other)"), |_| None).is_err());
        assert!(split(OsStr::new("prog 'missing"), |_| None).is_err());
    }
}

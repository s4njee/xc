use super::{Account, NameKind, local_id};
use crate::error::{Result, bail};
use anyhow::anyhow;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::path::Path;

#[derive(Default)]
pub struct AccountMap {
    entries: HashMap<u32, Account>,
}

impl AccountMap {
    pub fn read(
        &mut self,
        file: &Path,
        kind: NameKind,
        mut report: impl FnMut(String),
    ) -> Result<()> {
        let mut reader = BufReader::new(File::open(file).map_err(|error| {
            anyhow!("{}: Cannot open: {}", file.display(), errno_message(&error))
        })?);
        let mut buffer = Vec::new();
        let mut line = 0;
        let mut errors = false;
        loop {
            buffer.clear();
            let length = reader.read_until(b'\n', &mut buffer).map_err(|error| {
                anyhow!("{}: Read error: {}", file.display(), errno_message(&error))
            })?;
            if length == 0 {
                break;
            }
            line += 1;
            let location = || format!("{}:{line}", file.display());
            let words = words(&buffer)
                .map_err(|error| anyhow!("{}: cannot split line: {error}", location()))?;
            if words.is_empty() {
                continue;
            }
            let entry = if let [original, destination] = words.as_slice() {
                entry(original, destination, kind)
            } else {
                Err("malformed line".into())
            };
            match entry {
                Ok((id, account)) => {
                    self.entries.entry(id).or_insert(account);
                }
                Err(error) => {
                    errors = true;
                    report(format!("{}: {error}", location()));
                }
            }
        }
        if errors {
            bail!("errors reading map file");
        }
        Ok(())
    }

    pub(super) fn get(&self, id: u32) -> Option<&Account> {
        self.entries.get(&id)
    }
}

fn errno_message(error: &io::Error) -> String {
    let message = error.to_string();
    if let Some(errno) = error.raw_os_error() {
        if let Some(text) = message.strip_suffix(&format!(" (os error {errno})")) {
            return text.to_owned();
        }
    }
    message
}

fn entry(original: &[u8], destination: &[u8], kind: NameKind) -> Result<(u32, Account), String> {
    let label = match kind {
        NameKind::User => "UID",
        NameKind::Group => "GID",
    };
    let number = |bytes: &[u8]| {
        id_number(bytes).map_err(|error| {
            let text = String::from_utf8_lossy(bytes);
            match error {
                IdError::Invalid => format!("invalid {label}: {text}"),
                IdError::Range => format!("{label} out of range: {text}"),
            }
        })
    };
    let named = |bytes: &[u8]| {
        local_id(bytes, kind)
            .ok_or_else(|| format!("can't obtain {label} of {}", String::from_utf8_lossy(bytes)))
    };
    let original = if let Some(id) = original.strip_prefix(b"+") {
        number(id)?
    } else {
        named(original)?
    };
    let (id, name) = if let Some(colon) = destination.iter().position(|&byte| byte == b':') {
        let name = &destination[..colon];
        (
            number(&destination[colon + 1..])?,
            (!name.is_empty()).then(|| name.to_vec()),
        )
    } else if destination.starts_with(b"+") {
        (number(destination)?, None)
    } else {
        (named(destination)?, Some(destination.to_vec()))
    };
    Ok((original, Account { id: Some(id), name }))
}

pub(super) enum IdError {
    Invalid,
    Range,
}

pub(super) fn id_number(input: &[u8]) -> Result<u32, IdError> {
    if input.is_empty() {
        return Ok(0);
    }
    let input = input.trim_ascii_start();
    let (negative, digits) = match input {
        [b'-', rest @ ..] => (true, rest),
        [b'+', rest @ ..] => (false, rest),
        _ => (false, input),
    };
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return Err(IdError::Invalid);
    }
    let value = std::str::from_utf8(digits)
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .ok_or(IdError::Invalid)?;
    let value = if negative {
        value.wrapping_neg()
    } else {
        value
    };
    u32::try_from(value).map_err(|_| IdError::Range)
}

fn words(line: &[u8]) -> Result<Vec<Vec<u8>>, &'static str> {
    let mut line = line.split(|&byte| byte == 0).next().unwrap_or_default();
    let mut words = Vec::new();
    let mut word = None::<Vec<u8>>;
    let mut quote = None;
    while let Some((&byte, rest)) = line.split_first() {
        line = rest;
        match (quote, byte) {
            (None, b' ' | b'\t' | b'\n') => {
                if let Some(word) = word.take() {
                    words.push(word);
                }
            }
            (None, b'#') => break,
            (None, b'\'' | b'"') => {
                quote = Some(byte);
                word.get_or_insert_with(Vec::new);
            }
            (Some(active), b) if active == b => quote = None,
            (None | Some(b'"'), b'\\') => {
                if let Some((&escaped, rest)) = line.split_first() {
                    line = rest;
                    word.get_or_insert_with(Vec::new).push(escaped);
                }
            }
            _ => word.get_or_insert_with(Vec::new).push(byte),
        }
    }
    if quote.is_some() {
        return Err("missing closing quote");
    }
    if let Some(word) = word {
        words.push(word);
    }
    Ok(words)
}

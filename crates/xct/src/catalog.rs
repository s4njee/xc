//! Argument spellings and arities for the GNU tar 1.35 baseline.
use super::usage;
use anyhow::Result;
use std::sync::OnceLock;

const TABLE: &str = include_str!("../../../docs/xct-options.tsv");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Arity {
    None,
    Required,
    Optional,
}

#[derive(Debug)]
pub(super) struct Spec {
    pub key: &'static str,
    pub short: Option<char>,
    pub arity: Arity,
    pub pending: bool,
    pub owner: &'static str,
    names: &'static str,
}

fn rows() -> &'static [Spec] {
    static ROWS: OnceLock<Vec<Spec>> = OnceLock::new();
    ROWS.get_or_init(|| {
        TABLE
            .lines()
            .skip(1)
            .map(|line| {
                let mut fields = line.split('\t');
                let key = fields.next().expect("option key");
                let names = fields.next().expect("long aliases");
                let short = fields
                    .next()
                    .filter(|code| *code != "-")
                    .and_then(|code| code.chars().next());
                let arity = match fields.next() {
                    Some("none") => Arity::None,
                    Some("required") => Arity::Required,
                    Some("optional") => Arity::Optional,
                    _ => panic!("invalid option arity"),
                };
                let pending = match fields.next() {
                    Some("pending") => true,
                    Some("fixture" | "preview") => false,
                    _ => panic!("invalid compatibility status"),
                };
                let owner = fields.next().expect("owner story");
                Spec {
                    key,
                    short,
                    arity,
                    pending,
                    owner,
                    names,
                }
            })
            .collect()
    })
}

pub(super) fn short(key: char) -> Result<&'static Spec> {
    if let Some(row) = rows().iter().find(|row| row.short == Some(key)) {
        Ok(row)
    } else {
        Err(usage(64, format!("invalid option -- '{key}'")))
    }
}

pub(super) fn long(key: &str) -> Result<&'static Spec> {
    long_for(key, |_| true)
}

pub(super) fn long_for(key: &str, available: impl Fn(&Spec) -> bool) -> Result<&'static Spec> {
    let mut exact = None;
    let mut prefixes = Vec::new();
    for row in rows().iter().filter(|row| available(row)) {
        if row.names == "-" {
            continue;
        }
        for name in row.names.split(',') {
            if name == key {
                exact = Some(row);
                break;
            } else if name.starts_with(key) {
                prefixes.push((row, name));
            }
        }
        if exact.is_some() {
            break;
        }
    }
    if let Some(row) = exact {
        return Ok(row);
    }
    let Some((first, _)) = prefixes.first().copied() else {
        return Err(usage(64, format!("unrecognized option '--{key}'")));
    };
    // Two matching aliases of one option are not ambiguous.
    if prefixes.iter().all(|(row, _)| row.key == first.key) {
        return Ok(first);
    }
    let choices = prefixes
        .into_iter()
        .map(|(_, name)| format!("'--{name}'"))
        .collect::<Vec<_>>()
        .join(", ");
    Err(usage(
        64,
        format!("option '--{key}' is ambiguous; possibilities: {choices}"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn unique_catalog_spellings_and_valid_aliases() {
        let mut names = HashSet::new();
        let mut shorts = HashSet::new();
        for row in rows() {
            if row.names != "-" {
                assert_eq!(row.names.split(',').next(), Some(row.key));
                for name in row.names.split(',') {
                    assert!(names.insert(name), "{name}");
                    assert_eq!(long(name).unwrap().key, row.key);
                }
            }
            if let Some(short_name) = row.short {
                assert!(shorts.insert(short_name), "{short_name}");
                assert_eq!(short(short_name).unwrap().key, row.key);
            }
            assert!(row.owner.starts_with("XCT-"));
        }
        assert_eq!(long("cat").unwrap().key, "catenate");
        assert_eq!(long("ac").unwrap().key, "acls");
        assert_eq!(long("restr").unwrap().key, "restrict");
        assert_eq!(short('0').unwrap().arity, Arity::None);
        assert_eq!(short('9').unwrap().key, "@9");
        assert!(
            long("ex").is_err(),
            "must consider all --exclude-* spellings"
        );
    }
}

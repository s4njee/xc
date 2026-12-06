//! Deserializing the engine's `&'static str` fields, such as a helper's
//! name in an error. Each distinct string is leaked once and reused, so a
//! long-lived client that reads many events keeps one copy of each name.

use serde::{Deserialize, Deserializer};
use std::sync::Mutex;

/// `&'static str` under another name, so that serde's derive does not take
/// the field for a string borrowed from its input.
pub(crate) type Name = &'static str;

static NAMES: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

/// The one `'static` copy of `name`.
pub(crate) fn intern(name: &str) -> &'static str {
    let mut names = NAMES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(found) = names.iter().find(|known| **known == name) {
        return found;
    }
    let leaked: &'static str = Box::leak(name.to_owned().into_boxed_str());
    names.push(leaked);
    leaked
}

pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<&'static str, D::Error> {
    Ok(intern(&String::deserialize(deserializer)?))
}

pub(crate) fn option<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<&'static str>, D::Error> {
    Ok(Option::<String>::deserialize(deserializer)?.map(|name| intern(&name)))
}

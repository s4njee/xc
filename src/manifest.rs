use crate::error::Error;
use crate::source::SourceEntry;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path};
use std::time::UNIX_EPOCH;

pub const MEMBER_NAME: &str = ".xc/manifest.v1";
pub const SIGNATURE_MEMBER_NAME: &str = ".xc/manifest.v1.minisig";
const SCHEMA_VERSION: &str = "xc.manifest.v1";
const ALGORITHM: &str = "sha256";
const MAX_SIZE: usize = 64 * 1024 * 1024;

#[derive(Debug, Serialize, Deserialize)]
pub struct Document {
    pub schema_version: String,
    pub algorithm: String,
    pub entries: Vec<Entry>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Entry {
    pub path: String,
    pub size: u64,
    pub sha256: String,
    pub mode: Option<u32>,
    pub mtime: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct Observed {
    pub path: String,
    pub size: u64,
    pub sha256: String,
    pub mode: Option<u32>,
    pub mtime: Option<i64>,
}

pub fn build(entries: &[SourceEntry], dereference: bool) -> Result<Vec<u8>, Error> {
    let mut seen = HashSet::new();
    let mut manifest_entries = Vec::new();
    for entry in entries {
        let path = manifest_path(&entry.name)?;
        if !seen.insert(path.clone()) {
            return Err(Error::usage(format!("duplicate manifest path '{path}'")));
        }
        if path == MEMBER_NAME || path == ".xc" || path.starts_with(".xc/") {
            return Err(Error::usage(format!(
                "source path '{path}' is reserved for the embedded manifest"
            )));
        }
        let meta = if dereference {
            fs::metadata(&entry.src)
        } else {
            fs::symlink_metadata(&entry.src)
        }
        .map_err(|e| Error::io_path(&entry.src, e))?;
        if !meta.is_file() {
            continue;
        }
        entry.snapshot.verify(&entry.src)?;
        let mut file = fs::File::open(&entry.src).map_err(|e| Error::io_path(&entry.src, e))?;
        let sha256 = hash_reader(&mut file, &entry.src)?;
        entry.snapshot.verify(&entry.src)?;
        manifest_entries.push(Entry {
            path,
            size: meta.len(),
            sha256,
            mode: file_mode(&meta),
            mtime: modified_seconds(&meta),
        });
    }
    let document = Document {
        schema_version: SCHEMA_VERSION.to_string(),
        algorithm: ALGORITHM.to_string(),
        entries: manifest_entries,
    };
    let bytes = serde_json::to_vec_pretty(&document)
        .map_err(|e| Error::Io(io::Error::other(e.to_string())))?;
    if bytes.len() > MAX_SIZE {
        return Err(Error::usage(format!(
            "embedded manifest exceeds the {} MiB limit",
            MAX_SIZE / (1024 * 1024)
        )));
    }
    Ok(bytes)
}

pub fn parse(bytes: &[u8]) -> Result<Document, Error> {
    if bytes.len() > MAX_SIZE {
        return Err(Error::corrupt("embedded manifest exceeds the size limit"));
    }
    let document: Document = serde_json::from_slice(bytes)
        .map_err(|e| Error::corrupt(format!("invalid embedded manifest: {e}")))?;
    if document.schema_version != SCHEMA_VERSION {
        return Err(Error::corrupt(format!(
            "unsupported embedded manifest schema '{}'",
            document.schema_version
        )));
    }
    if document.algorithm != ALGORITHM {
        return Err(Error::corrupt(format!(
            "unsupported embedded manifest algorithm '{}'",
            document.algorithm
        )));
    }
    let mut names = HashSet::new();
    for entry in &document.entries {
        if !valid_manifest_path(&entry.path)
            || entry.path == MEMBER_NAME
            || entry.path == ".xc"
            || entry.path.starts_with(".xc/")
            || !names.insert(entry.path.clone())
        {
            return Err(Error::corrupt(format!(
                "invalid or duplicate embedded manifest path '{}'",
                entry.path
            )));
        }
        if entry.sha256.len() != 64 || !entry.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::corrupt(format!(
                "invalid SHA-256 digest for '{}'",
                entry.path
            )));
        }
    }
    Ok(document)
}

pub fn verify(manifest_bytes: &[u8], observed: Vec<Observed>) -> Result<(), Error> {
    let document = parse(manifest_bytes)?;
    let mut expected = HashMap::new();
    for entry in document.entries {
        expected.insert(entry.path.clone(), entry);
    }
    let mut seen = HashSet::new();
    let mut problems = Vec::new();
    for actual in observed {
        if actual.path == MEMBER_NAME {
            continue;
        }
        let Some(want) = expected.get(&actual.path) else {
            problems.push(format!("extra regular member '{}'", actual.path));
            continue;
        };
        if !seen.insert(actual.path.clone()) {
            problems.push(format!("duplicate regular member '{}'", actual.path));
            continue;
        }
        let mut mismatches = Vec::new();
        if want.size != actual.size {
            mismatches.push(format!("size {} != {}", actual.size, want.size));
        }
        if want.sha256 != actual.sha256 {
            mismatches.push("SHA-256 mismatch".to_string());
        }
        if let (Some(want_mode), Some(actual_mode)) = (want.mode, actual.mode)
            && want_mode != actual_mode
        {
            mismatches.push(format!("mode {:?} != {:?}", actual.mode, want.mode));
        }
        if let (Some(want_mtime), Some(actual_mtime)) = (want.mtime, actual.mtime)
            && (want_mtime - actual_mtime).abs() > 2
        {
            mismatches.push(format!("mtime {:?} != {:?}", actual.mtime, want.mtime));
        }
        if !mismatches.is_empty() {
            problems.push(format!(
                "manifest mismatch for '{}': {}",
                actual.path,
                mismatches.join(", ")
            ));
        }
    }
    for path in expected.keys() {
        if !seen.contains(path) {
            problems.push(format!("missing regular member '{path}'"));
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(Error::corrupt(format!(
            "embedded manifest verification failed: {}",
            problems.join("; ")
        )))
    }
}

pub fn observed<R: Read + ?Sized>(
    path: &str,
    size: u64,
    mode: Option<u32>,
    mtime: Option<i64>,
    reader: &mut R,
) -> Result<Observed, Error> {
    Ok(Observed {
        path: path.to_string(),
        size,
        sha256: hash_reader(reader, Path::new(path))?,
        mode,
        mtime,
    })
}

pub fn read_member<R: Read + ?Sized>(reader: &mut R) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::new();
    reader
        .take((MAX_SIZE + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(Error::Io)?;
    if bytes.len() > MAX_SIZE {
        return Err(Error::corrupt("embedded manifest exceeds the size limit"));
    }
    Ok(bytes)
}

pub fn sign(bytes: &[u8], key_path: &Path) -> Result<Vec<u8>, Error> {
    let key_text = fs::read_to_string(key_path).map_err(|error| Error::io_path(key_path, error))?;
    let key_box = minisign::SecretKeyBox::from_string(&key_text)
        .map_err(|error| Error::usage(format!("cannot load Minisign signing key: {error}")))?;
    let key = minisign::SecretKey::from_unencrypted_box(key_box).map_err(|error| {
        Error::usage(format!(
            "cannot load unencrypted Minisign signing key {}: {error}",
            key_path.display()
        ))
    })?;
    let signature = minisign::sign(
        None,
        &key,
        io::Cursor::new(bytes),
        Some("xc embedded manifest"),
        Some("xc"),
    )
    .map_err(|error| Error::usage(format!("cannot sign embedded manifest: {error}")))?;
    Ok(signature.to_bytes())
}

pub fn verify_signature(
    manifest: &[u8],
    signature: Option<&[u8]>,
    public_key: Option<&Path>,
    required: bool,
) -> Result<(), Error> {
    let required = required || public_key.is_some();
    let Some(signature) = signature else {
        if required {
            return Err(Error::corrupt(
                "required Minisign signature is missing from the archive",
            ));
        }
        return Ok(());
    };
    let Some(public_key) = public_key else {
        if required {
            return Err(Error::usage(
                "--require-signature requires --manifest-public-key FILE",
            ));
        }
        return Ok(());
    };
    let signature = std::str::from_utf8(signature)
        .map_err(|error| Error::corrupt(format!("invalid embedded Minisign signature: {error}")))
        .and_then(|text| {
            minisign::SignatureBox::from_string(text).map_err(|error| {
                Error::corrupt(format!("invalid embedded Minisign signature: {error}"))
            })
        })?;
    let public_key = minisign::PublicKey::from_file(public_key)
        .map_err(|error| Error::usage(format!("cannot load Minisign public key: {error}")))?;
    minisign::verify(
        &public_key,
        &signature,
        io::Cursor::new(manifest),
        true,
        false,
        false,
    )
    .map_err(|error| Error::corrupt(format!("embedded Minisign signature failed: {error}")))
}

pub fn manifest_path(path: &Path) -> Result<String, Error> {
    let name = path.to_str().ok_or_else(|| {
        Error::usage(format!(
            "manifest requires UTF-8 archive member names: {}",
            path.display()
        ))
    })?;
    Ok(name.replace('\\', "/"))
}

fn valid_manifest_path(path: &str) -> bool {
    !path.is_empty()
        && !path.contains('\\')
        && Path::new(path)
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
}

fn hash_reader<R: Read + ?Sized>(reader: &mut R, path: &Path) -> Result<String, Error> {
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 1024 * 1024];
    loop {
        let count = reader
            .read(&mut buffer)
            .map_err(|e| Error::io_path(path, e))?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn modified_seconds(meta: &fs::Metadata) -> Option<i64> {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .and_then(|duration| i64::try_from(duration.as_secs()).ok())
}

fn file_mode(meta: &fs::Metadata) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        Some(meta.permissions().mode())
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    #[test]
    fn reports_missing_and_extra_members_together() {
        let manifest = br#"{
          "schema_version":"xc.manifest.v1",
          "algorithm":"sha256",
          "entries":[{
            "path":"expected.txt",
            "size":1,
            "sha256":"0000000000000000000000000000000000000000000000000000000000000000",
            "mode":null,
            "mtime":null
          }]
        }"#;
        let actual = observed("extra.txt", 1, None, None, &mut io::Cursor::new(b"x")).unwrap();
        let error = verify(manifest, vec![actual]).unwrap_err().to_string();
        assert!(
            error.contains("extra regular member 'extra.txt'"),
            "{error}"
        );
        assert!(
            error.contains("missing regular member 'expected.txt'"),
            "{error}"
        );
    }

    #[test]
    fn bounds_manifest_member_reads() {
        let error = read_member(&mut io::Cursor::new(vec![b'x'; MAX_SIZE + 1]))
            .unwrap_err()
            .to_string();
        assert!(error.contains("size limit"), "{error}");
    }
}

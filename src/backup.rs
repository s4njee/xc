//! Named backup records and their immutable descriptor format.

use crate::archive;
use crate::cli::{
    ArchiveFormat, BackupCli, BackupCommand, BackupDrillCli, BackupFindCli, BackupListCli,
    BackupPruneCli, BackupPushCli, BackupReconcileCli, BackupStoreCli, BackupStoreCompactCli,
    BackupStoreGcCli, BackupStoreMigrateCli, BackupStoreRestoreCli, BackupVerifyCli, Cli,
    RestoreCli, SnapshotMode,
};
use crate::error::Error;
use crate::format::{Codec, Container, Format};
use crate::plan::Job;
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use clap::Parser;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

const DESCRIPTOR_NAME: &str = "record.json";
const DESCRIPTOR_SCHEMA: &str = "xc.backup.v1";
const STORE_SCHEMA: &str = "xc.backup.store.v1";
const STORE_HEADER_NAME: &str = "store.json";
const STORE_OBJECTS_DIR: &str = "objects";
const STORE_RECORDS_DIR: &str = "records";
const MIN_STORE_CHUNK_SIZE: u64 = 4 * 1024;
const MAX_STORE_CHUNK_SIZE: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Descriptor {
    pub schema_version: String,
    pub record_id: String,
    pub created_at_unix: i64,
    pub label: Option<String>,
    pub host: String,
    pub source_roots: Vec<SourceRoot>,
    pub format: String,
    pub tool_version: String,
    pub archive: String,
    pub archive_sha256: String,
    pub archive_bytes: u64,
    pub manifest_status: String,
    pub creation_result: String,
    pub consistency: String,
    #[serde(default)]
    pub snapshot: String,
    #[serde(default)]
    pub snapshot_cleanup: String,
    #[serde(default)]
    pub pre_hook: Option<HookStatus>,
    #[serde(default)]
    pub post_hook: Option<HookStatus>,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub parent_archive_sha256: Option<String>,
    #[serde(default)]
    pub incremental: bool,
    #[serde(default)]
    pub files: Vec<FileRecord>,
    #[serde(default)]
    pub deleted: Vec<String>,
    #[serde(default)]
    pub renames: Vec<Rename>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceRoot {
    pub input: String,
    pub archive_root: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookStatus {
    pub status: String,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileRecord {
    pub path: String,
    pub kind: String,
    pub size: u64,
    pub sha256: Option<String>,
    pub mode: Option<u32>,
    pub mtime: Option<i64>,
    pub link_target: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Rename {
    pub from: String,
    pub to: String,
}

pub fn run(cli: BackupCli) -> Result<u8, Error> {
    if let Some(command) = cli.command {
        return match command {
            BackupCommand::Prune(args) => prune(args),
            BackupCommand::List(args) => list(args),
            BackupCommand::Find(args) => find(args),
            BackupCommand::Verify(args) => verify(args),
            BackupCommand::Drill(args) => drill(args),
            BackupCommand::Push(args) => push(args),
            BackupCommand::Reconcile(args) => reconcile(args),
            BackupCommand::Store(args) => store(args),
            BackupCommand::StoreGc(args) => store_gc(args),
            BackupCommand::StoreMigrate(args) => store_migrate(args),
            BackupCommand::StoreRestore(args) => store_restore(args),
            BackupCommand::StoreCompact(args) => store_compact(args),
        };
    }
    create_backup(cli)
}

#[derive(Debug, Serialize)]
struct CatalogRecord {
    record_id: String,
    record_dir: String,
    created_at_unix: i64,
    label: Option<String>,
    source_roots: Vec<SourceRootSummary>,
    parent: Option<String>,
    archive: String,
    archive_sha256: String,
    archive_bytes: u64,
    manifest_status: String,
    creation_result: String,
    verification: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoreHeader {
    schema_version: String,
    chunking: String,
    object_id: String,
    encryption: String,
    #[serde(default)]
    key_id: Option<String>,
    #[serde(default = "default_store_storage")]
    storage: String,
    #[serde(default)]
    active_pack: Option<String>,
    #[serde(default)]
    pack_index: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct StoreChunk {
    object_id: String,
    sha256: String,
    bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PackEntry {
    offset: u64,
    bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PackIndex {
    schema_version: String,
    pack: String,
    pack_sha256: String,
    objects: std::collections::BTreeMap<String, PackEntry>,
}

fn default_store_storage() -> String {
    "loose".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoreRecord {
    schema_version: String,
    record_id: String,
    created_at_unix: i64,
    parent_record_id: Option<String>,
    chunk_size: u64,
    descriptor: Descriptor,
    chunks: Vec<StoreChunk>,
}

#[derive(Debug, Serialize)]
struct SourceRootSummary {
    input: String,
    archive_root: String,
}

fn list(args: BackupListCli) -> Result<u8, Error> {
    let _lock = RootLock::acquire(&args.root, false)?;
    let records = catalog_records(&args.root)?;
    if args.json {
        let document = serde_json::json!({
            "schema_version": "xc.backup.list.v1",
            "records": records,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&document).map_err(json_error)?
        );
    } else {
        for record in records {
            println!(
                "{}\t{}\t{}\t{}\t{}",
                record.record_id,
                record.created_at_unix,
                record.label.as_deref().unwrap_or("-"),
                record.verification,
                record
                    .source_roots
                    .iter()
                    .map(|root| root.archive_root.as_str())
                    .collect::<Vec<_>>()
                    .join(",")
            );
        }
    }
    Ok(0)
}

fn find(args: BackupFindCli) -> Result<u8, Error> {
    let _lock = RootLock::acquire(&args.root, false)?;
    let needle = args.path.to_string_lossy();
    let mut matches = Vec::new();
    for record in catalog_records(&args.root)? {
        let descriptor_path = PathBuf::from(&record.record_dir).join(DESCRIPTOR_NAME);
        let (_, descriptor) = load_descriptor(&descriptor_path)?;
        let archive_path = descriptor_path
            .parent()
            .expect("descriptor parent")
            .join(validate_relative_path(&descriptor.archive)?);
        match archive::member_names(&archive_path) {
            Ok(all_members) => {
                let members: Vec<_> = all_members
                    .into_iter()
                    .filter(|member| member.contains(needle.as_ref()))
                    .collect();
                if !members.is_empty() {
                    matches.push(serde_json::json!({
                        "record_id": descriptor.record_id,
                        "label": descriptor.label,
                        "created_at_unix": descriptor.created_at_unix,
                        "state": "present",
                        "members": members,
                    }));
                } else if descriptor
                    .deleted
                    .iter()
                    .any(|path| path.contains(needle.as_ref()))
                {
                    matches.push(serde_json::json!({
                        "record_id": descriptor.record_id,
                        "label": descriptor.label,
                        "created_at_unix": descriptor.created_at_unix,
                        "state": "deleted",
                        "members": [],
                    }));
                } else if descriptor.incremental
                    && descriptor
                        .files
                        .iter()
                        .any(|record| record.path.contains(needle.as_ref()))
                {
                    matches.push(serde_json::json!({
                        "record_id": descriptor.record_id,
                        "label": descriptor.label,
                        "created_at_unix": descriptor.created_at_unix,
                        "state": "inherited-from-parent",
                        "members": [],
                    }));
                }
            }
            Err(error) => matches.push(serde_json::json!({
                "record_id": descriptor.record_id,
                "label": descriptor.label,
                "created_at_unix": descriptor.created_at_unix,
                "state": "untrusted",
                "members": [],
                "error": error.to_string(),
            })),
        }
    }
    if args.json {
        let document = serde_json::json!({
            "schema_version": "xc.backup.find.v1",
            "path": args.path.display().to_string(),
            "status": if matches.is_empty() { "absent" } else { "found" },
            "records": matches,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&document).map_err(json_error)?
        );
    } else {
        for record in matches {
            println!(
                "{}\t{}\t{}",
                record["record_id"], record["state"], record["members"]
            );
        }
    }
    Ok(0)
}

fn verify(args: BackupVerifyCli) -> Result<u8, Error> {
    let _lock = RootLock::acquire(&record_root(&args.backup)?, false)?;
    let result = verify_record(&args.backup);
    let status = match &result {
        Ok(()) => "healthy",
        Err(Error::Incomplete(_)) => "incomplete/partial",
        Err(Error::Usage(_)) => "unavailable",
        Err(Error::Io(_) | Error::IoPath { .. }) => "unavailable",
        Err(Error::Clap(_) | Error::Argv(_) | Error::Unimplemented(_)) => "policy-blocked",
        Err(_) => "corrupt",
    };
    append_audit(&args.backup, "verify", status, result.as_ref().err())?;
    if args.json {
        let document = serde_json::json!({
            "schema_version": "xc.backup.verify.v1",
            "status": status,
            "backup": args.backup.display().to_string(),
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&document).map_err(json_error)?
        );
    }
    result.map(|()| 0)
}

fn drill(args: BackupDrillCli) -> Result<u8, Error> {
    let _lock = RootLock::acquire(&record_root(&args.backup)?, false)?;
    let result = drill_record(&args.backup);
    let status = match &result {
        Ok(()) => "healthy",
        Err(Error::Incomplete(_)) => "incomplete/partial",
        Err(Error::Usage(_)) | Err(Error::Io(_) | Error::IoPath { .. }) => "unavailable",
        Err(Error::Clap(_) | Error::Argv(_) | Error::Unimplemented(_)) => "policy-blocked",
        Err(_) => "corrupt",
    };
    append_audit(&args.backup, "drill", status, result.as_ref().err())?;
    if args.json {
        let document = serde_json::json!({
            "schema_version": "xc.backup.drill.v1",
            "status": status,
            "backup": args.backup.display().to_string(),
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&document).map_err(json_error)?
        );
    }
    result.map(|()| 0)
}

enum PushDestination {
    Local(PathBuf),
    Ssh { host: String, path: String },
}

fn push(args: BackupPushCli) -> Result<u8, Error> {
    let (descriptor_path, descriptor) = load_descriptor(&args.backup)?;
    let _lock = RootLock::acquire(&record_root(&descriptor_path)?, false)?;
    verify_record(&descriptor_path)?;
    let destination = parse_push_destination(&args.destination)?;
    let chain = descriptor_chain(&descriptor_path)?;
    if let PushDestination::Local(root) = &destination {
        let _destination_lock = RootLock::acquire(root, false)?;
        for (path, item) in chain.iter().rev() {
            let record_dir = path
                .parent()
                .ok_or_else(|| Error::corrupt("backup descriptor has no parent directory"))?;
            let archive_path = descriptor_archive(path, item)?;
            push_local(root, record_dir, item, &archive_path)?;
        }
    } else if let PushDestination::Ssh { host, path } = &destination {
        for (item_path, item) in chain.iter().rev() {
            let record_dir = item_path
                .parent()
                .ok_or_else(|| Error::corrupt("backup descriptor has no parent directory"))?;
            let archive_path = descriptor_archive(item_path, item)?;
            push_ssh(host, path, record_dir, item, &archive_path)?;
        }
    }
    let result = serde_json::json!({
        "schema_version": "xc.backup.push.v1",
        "record_id": descriptor.record_id,
        "status": "committed",
        "destination": args.destination,
    });
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&result).map_err(json_error)?
        );
    } else {
        println!(
            "pushed backup {} to {}",
            result["record_id"], result["destination"]
        );
    }
    Ok(0)
}

fn reconcile(args: BackupReconcileCli) -> Result<u8, Error> {
    let _local_lock = RootLock::acquire(&args.local_root, false)?;
    let local = catalog_records(&args.local_root)?;
    let local: std::collections::HashMap<_, _> = local
        .into_iter()
        .map(|record| (record.record_id.clone(), record))
        .collect();
    let remote = remote_inventory(&args.destination)?;
    let mut missing_remote = Vec::new();
    let mut divergent = Vec::new();
    for (id, record) in &local {
        match remote.get(id) {
            None => missing_remote.push(id.clone()),
            Some(remote_hash) if remote_hash != &record.archive_sha256 => {
                divergent.push(id.clone())
            }
            Some(_) => {}
        }
    }
    let mut missing_local: Vec<_> = remote
        .keys()
        .filter(|id| !local.contains_key(*id))
        .cloned()
        .collect();
    missing_remote.sort();
    missing_local.sort();
    divergent.sort();
    let report = serde_json::json!({
        "schema_version": "xc.backup.reconcile.v1",
        "status": if divergent.is_empty() { "consistent-or-incomplete" } else { "divergent" },
        "missing_local": missing_local,
        "missing_remote": missing_remote,
        "divergent": divergent,
    });
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(json_error)?
        );
    } else {
        println!("reconcile: {}", report["status"]);
        println!("missing locally: {}", report["missing_local"]);
        println!("missing remotely: {}", report["missing_remote"]);
        println!("divergent: {}", report["divergent"]);
    }
    Ok(0)
}

fn store(args: BackupStoreCli) -> Result<u8, Error> {
    validate_store_chunk_size(args.chunk_size)?;
    let key = load_store_key(args.key_file.as_deref())?;
    let (descriptor_path, _descriptor) = load_descriptor(&args.backup)?;
    let source_root = record_root(&descriptor_path)?;
    let store_candidate = if args.store_root.is_absolute() {
        args.store_root.clone()
    } else {
        std::env::current_dir()
            .map_err(Error::Io)?
            .join(&args.store_root)
    };
    let store_existing = fs::canonicalize(&store_candidate).unwrap_or(store_candidate.clone());
    if store_existing == source_root
        || store_existing.starts_with(&source_root)
        || source_root.starts_with(&store_existing)
    {
        return Err(Error::usage(
            "content-addressed store must be separate from the ordinary backup root",
        ));
    }
    let store_root = prepare_store_root(&store_candidate, key.as_deref())?;
    let _source_lock = RootLock::acquire(&source_root, false)?;
    verify_record(&descriptor_path)?;
    let _store_lock = RootLock::acquire(&store_root, false)?;
    let chain = descriptor_chain(&descriptor_path)?;
    let mut parent_id = None;
    let mut records = Vec::new();
    for (path, item) in chain.iter().rev() {
        let archive_path = descriptor_archive(path, item)?;
        let chunks = chunk_archive(&archive_path, &store_root, args.chunk_size, key.as_deref())?;
        let stored = StoreRecord {
            schema_version: STORE_SCHEMA.to_string(),
            record_id: item.record_id.clone(),
            created_at_unix: item.created_at_unix,
            parent_record_id: parent_id.clone(),
            chunk_size: args.chunk_size,
            descriptor: item.clone(),
            chunks,
        };
        write_store_record(&store_root, &stored, key.as_deref())?;
        parent_id = Some(item.record_id.clone());
        records.push(stored);
    }
    let newest = records
        .last()
        .ok_or_else(|| Error::corrupt("backup store import chain is empty"))?;
    let report = serde_json::json!({
        "schema_version": "xc.backup.store.v1",
        "status": "committed",
        "record_id": newest.record_id,
        "records": records.iter().map(|record| record.record_id.clone()).collect::<Vec<_>>(),
        "store": store_root.display().to_string(),
        "chunk_size": args.chunk_size,
    });
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(json_error)?
        );
    } else {
        println!(
            "stored backup {} as {} record(s) in {}",
            newest.record_id,
            records.len(),
            store_root.display()
        );
    }
    Ok(0)
}

fn store_gc(args: BackupStoreGcCli) -> Result<u8, Error> {
    let key = load_store_key(args.key_file.as_deref())?;
    let store_root = canonical_store_root(&args.store_root)?;
    let _lock = RootLock::acquire(&store_root, false)?;
    validate_store_header(&store_root, key.as_deref())?;
    let records_root = store_root.join(STORE_RECORDS_DIR);
    let mut referenced = std::collections::HashSet::new();
    for entry in
        fs::read_dir(&records_root).map_err(|error| Error::io_path(&records_root, error))?
    {
        let entry = entry.map_err(Error::Io)?;
        if !entry.file_type().map_err(Error::Io)?.is_dir() {
            continue;
        }
        let record_path = entry.path().join(DESCRIPTOR_NAME);
        if !record_path.is_file() {
            return Err(Error::corrupt(format!(
                "content-addressed store contains an incomplete record directory: {}",
                entry.path().display()
            )));
        }
        let record = load_store_record(&record_path)?;
        for chunk in &record.chunks {
            validate_store_chunk(&store_root, chunk, key.as_deref())?;
            referenced.insert(object_filename(&chunk.object_id)?);
        }
    }
    let objects_root = store_root.join(STORE_OBJECTS_DIR);
    let mut remove = Vec::new();
    for entry in
        fs::read_dir(&objects_root).map_err(|error| Error::io_path(&objects_root, error))?
    {
        let entry = entry.map_err(Error::Io)?;
        if !entry.file_type().map_err(Error::Io)?.is_file() {
            return Err(Error::corrupt(format!(
                "content-addressed store has an unexpected object entry: {}",
                entry.path().display()
            )));
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if !referenced.contains(&name) {
            remove.push(name);
        }
    }
    remove.sort();
    if !args.dry_run {
        for name in &remove {
            let path = objects_root.join(name);
            fs::remove_file(&path).map_err(|error| Error::io_path(&path, error))?;
        }
    }
    let report = serde_json::json!({
        "schema_version": "xc.backup.store-gc.v1",
        "status": "complete",
        "dry_run": args.dry_run,
        "removed": remove,
    });
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(json_error)?
        );
    } else if args.dry_run {
        println!(
            "would remove {} unreferenced object(s)",
            report["removed"].as_array().map_or(0, Vec::len)
        );
    } else {
        println!(
            "removed {} unreferenced object(s)",
            report["removed"].as_array().map_or(0, Vec::len)
        );
    }
    Ok(0)
}

fn store_compact(args: BackupStoreCompactCli) -> Result<u8, Error> {
    let key = load_store_key(args.key_file.as_deref())?;
    let store_root = canonical_store_root(&args.store_root)?;
    let _lock = RootLock::acquire(&store_root, false)?;
    let header = validate_store_header(&store_root, key.as_deref())?;
    let records_root = store_root.join(STORE_RECORDS_DIR);
    let mut referenced = std::collections::BTreeMap::new();
    for entry in
        fs::read_dir(&records_root).map_err(|error| Error::io_path(&records_root, error))?
    {
        let entry = entry.map_err(Error::Io)?;
        if !entry.file_type().map_err(Error::Io)?.is_dir() {
            continue;
        }
        let path = entry.path().join(DESCRIPTOR_NAME);
        let record = load_store_record(&path)?;
        for chunk in record.chunks {
            validate_store_chunk(&store_root, &chunk, key.as_deref())?;
            referenced.insert(object_filename(&chunk.object_id)?, chunk);
        }
    }
    let packs = store_root.join("packs");
    fs::create_dir_all(&packs).map_err(|error| Error::io_path(&packs, error))?;
    let pack_name = format!("pack-{}-{}.bin", unix_now(), std::process::id());
    let pack_path = packs.join(&pack_name);
    let pack_temp = packs.join(format!(".{pack_name}.tmp"));
    let mut pack = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&pack_temp)
        .map_err(|error| Error::io_path(&pack_temp, error))?;
    let mut objects = std::collections::BTreeMap::new();
    let result = (|| {
        let mut offset = 0u64;
        for filename in referenced.keys() {
            let encoded = read_store_object_encoded(&store_root, filename)?;
            pack.write_all(&encoded).map_err(Error::Io)?;
            objects.insert(
                filename.clone(),
                PackEntry {
                    offset,
                    bytes: encoded.len() as u64,
                },
            );
            offset = offset.saturating_add(encoded.len() as u64);
        }
        pack.sync_all().map_err(Error::Io)?;
        drop(pack);
        fs::rename(&pack_temp, &pack_path).map_err(|error| Error::io_path(&pack_path, error))?;
        let (_, pack_sha256) = hash_file(&pack_path)?;
        let index = PackIndex {
            schema_version: "xc.backup.pack.v1".to_string(),
            pack: pack_name.clone(),
            pack_sha256,
            objects,
        };
        let index_name = format!("{pack_name}.json");
        let index_path = packs.join(&index_name);
        write_json_atomic(&index_path, &index)?;
        let mut new_header = header.clone();
        new_header.storage = "pack".to_string();
        new_header.active_pack = Some(format!("packs/{pack_name}"));
        new_header.pack_index = Some(format!("packs/{index_name}"));
        write_json_atomic(&store_root.join(STORE_HEADER_NAME), &new_header)?;
        for filename in referenced.keys() {
            let loose = store_root.join(STORE_OBJECTS_DIR).join(filename);
            if loose.exists() {
                let _ = fs::remove_file(&loose);
            }
        }
        if let (Some(old_pack), Some(old_index)) = (header.active_pack, header.pack_index) {
            if old_pack != format!("packs/{pack_name}") {
                let _ = fs::remove_file(store_root.join(old_pack));
            }
            if old_index != format!("packs/{index_name}") {
                let _ = fs::remove_file(store_root.join(old_index));
            }
        }
        Ok::<(), Error>(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&pack_temp);
        return result.map(|()| 0);
    }
    let report = serde_json::json!({
        "schema_version": "xc.backup.store-compact.v1",
        "status": "committed",
        "pack": format!("packs/{pack_name}"),
        "objects": referenced.len(),
    });
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(json_error)?
        );
    } else {
        println!(
            "compacted {} object(s) into {}",
            referenced.len(),
            pack_name
        );
    }
    Ok(0)
}

fn store_migrate(args: BackupStoreMigrateCli) -> Result<u8, Error> {
    if let Some(size) = args.chunk_size {
        validate_store_chunk_size(size)?;
    }
    let source_root = canonical_store_root(&args.source_store)?;
    let source_key = load_store_key(args.source_key_file.as_deref())?;
    let destination_key = load_store_key(args.key_file.as_deref())?;
    let _source_lock = RootLock::acquire(&source_root, false)?;
    let source_header = validate_store_header(&source_root, source_key.as_deref())?;
    let destination = if args.dest_store.is_absolute() {
        args.dest_store.clone()
    } else {
        std::env::current_dir()
            .map_err(Error::Io)?
            .join(&args.dest_store)
    };
    if destination.exists() {
        return Err(Error::usage(format!(
            "store migration destination already exists: {}",
            destination.display()
        )));
    }
    let parent = destination
        .parent()
        .ok_or_else(|| Error::usage("store migration destination has no parent"))?;
    if destination.starts_with(&source_root) || source_root.starts_with(&destination) {
        return Err(Error::usage(
            "content-addressed store migration requires separate store roots",
        ));
    }
    fs::create_dir_all(parent).map_err(|error| Error::io_path(parent, error))?;
    let stage = parent.join(format!(
        ".xc-store-migrate-{}-{}",
        std::process::id(),
        unix_now()
    ));
    if stage.exists() {
        return Err(Error::usage(format!(
            "store migration staging path already exists: {}",
            stage.display()
        )));
    }
    fs::create_dir(&stage).map_err(|error| Error::io_path(&stage, error))?;
    let result = (|| {
        let stage = prepare_store_root(&stage, destination_key.as_deref())?;
        let _stage_lock = RootLock::acquire(&stage, false)?;
        let records_root = source_root.join(STORE_RECORDS_DIR);
        let mut paths = Vec::new();
        for entry in
            fs::read_dir(&records_root).map_err(|error| Error::io_path(&records_root, error))?
        {
            let entry = entry.map_err(Error::Io)?;
            if entry.file_type().map_err(Error::Io)?.is_dir() {
                paths.push(entry.path().join(DESCRIPTOR_NAME));
            }
        }
        paths.sort();
        for path in paths {
            let record = load_store_record(&path)?;
            let chunk_size = args.chunk_size.unwrap_or(record.chunk_size);
            validate_store_chunk_size(chunk_size)?;
            let temp = tempfile::tempdir().map_err(Error::Io)?;
            let archive = temp
                .path()
                .join(validate_relative_path(&record.descriptor.archive)?);
            if let Some(parent) = archive.parent() {
                fs::create_dir_all(parent).map_err(Error::Io)?;
            }
            materialize_store_archive(&source_root, &record, &archive, source_key.as_deref())?;
            let chunks = chunk_archive(&archive, &stage, chunk_size, destination_key.as_deref())?;
            write_store_record(
                &stage,
                &StoreRecord {
                    chunks,
                    chunk_size,
                    ..record
                },
                destination_key.as_deref(),
            )?;
        }
        Ok::<(), Error>(())
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&stage);
        return result.map(|()| 0);
    }
    fs::rename(&stage, &destination).map_err(|error| Error::io_path(&destination, error))?;
    let report = serde_json::json!({
        "schema_version": "xc.backup.store-migrate.v1",
        "status": "committed",
        "source": source_root.display().to_string(),
        "destination": destination.display().to_string(),
        "chunking": args.chunk_size.map_or(source_header.chunking, |_| "fixed-sha256-v1".to_string()),
        "encryption": if destination_key.is_some() { "aes-256-gcm" } else { "none" },
    });
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(json_error)?
        );
    } else {
        println!(
            "migrated content-addressed store to {}",
            destination.display()
        );
    }
    Ok(0)
}

fn store_restore(args: BackupStoreRestoreCli) -> Result<u8, Error> {
    let key = load_store_key(args.key_file.as_deref())?;
    let store_root = canonical_store_root(&args.store_root)?;
    let _store_lock = RootLock::acquire(&store_root, false)?;
    validate_store_header(&store_root, key.as_deref())?;
    let record_input = if args.record.is_dir() {
        args.record.join(DESCRIPTOR_NAME)
    } else {
        args.record.clone()
    };
    let record_path =
        fs::canonicalize(&record_input).map_err(|error| Error::io_path(&record_input, error))?;
    let records_root = fs::canonicalize(store_root.join(STORE_RECORDS_DIR))
        .map_err(|error| Error::io_path(store_root.join(STORE_RECORDS_DIR), error))?;
    if !record_path.starts_with(&records_root) {
        return Err(Error::usage(
            "content-addressed restore record must be inside the selected store",
        ));
    }
    let mut chain = Vec::new();
    let mut current = record_path;
    let mut seen = std::collections::HashSet::new();
    loop {
        if !seen.insert(current.clone()) {
            return Err(Error::corrupt(
                "content-addressed store record chain contains a cycle",
            ));
        }
        let record = load_store_record(&current)?;
        chain.push(record);
        let Some(parent) = chain
            .last()
            .and_then(|record| record.parent_record_id.clone())
        else {
            break;
        };
        validate_record_id(&parent)?;
        current = records_root
            .join(format!("record-{parent}"))
            .join(DESCRIPTOR_NAME);
    }
    let stage = tempfile::tempdir().map_err(Error::Io)?;
    for record in chain.iter().rev() {
        let record_dir = stage.path().join(format!("record-{}", record.record_id));
        fs::create_dir(&record_dir).map_err(|error| Error::io_path(&record_dir, error))?;
        let archive = record_dir.join(validate_relative_path(&record.descriptor.archive)?);
        materialize_store_archive(&store_root, record, &archive, key.as_deref())?;
        let mut descriptor = record.descriptor.clone();
        descriptor.parent = record
            .parent_record_id
            .as_deref()
            .map(|parent| format!("../record-{parent}/{DESCRIPTOR_NAME}"));
        write_descriptor(&record_dir.join(DESCRIPTOR_NAME), &descriptor)?;
    }
    let newest = chain
        .first()
        .ok_or_else(|| Error::corrupt("content-addressed restore chain is empty"))?;
    let backup = stage
        .path()
        .join(format!("record-{}/{}", newest.record_id, DESCRIPTOR_NAME));
    restore(RestoreCli {
        backup,
        dest_dir: args.dest_dir,
        require_verified: args.require_verified,
        preview: args.preview,
        map: args.map,
        json: args.json,
    })
}

fn validate_store_chunk_size(size: u64) -> Result<(), Error> {
    if !(MIN_STORE_CHUNK_SIZE..=MAX_STORE_CHUNK_SIZE).contains(&size) {
        return Err(Error::usage(format!(
            "store chunk size must be between {} and {} bytes",
            MIN_STORE_CHUNK_SIZE, MAX_STORE_CHUNK_SIZE
        )));
    }
    Ok(())
}

fn canonical_store_root(path: &Path) -> Result<PathBuf, Error> {
    let root = fs::canonicalize(path).map_err(|error| Error::io_path(path, error))?;
    if !root.join(STORE_HEADER_NAME).is_file() {
        return Err(Error::usage(format!(
            "'{}' is not a content-addressed xc store",
            root.display()
        )));
    }
    Ok(root)
}

fn prepare_store_root(path: &Path, key: Option<&[u8]>) -> Result<PathBuf, Error> {
    fs::create_dir_all(path).map_err(|error| Error::io_path(path, error))?;
    let root = fs::canonicalize(path).map_err(|error| Error::io_path(path, error))?;
    fs::create_dir_all(root.join(STORE_OBJECTS_DIR))
        .map_err(|error| Error::io_path(root.join(STORE_OBJECTS_DIR), error))?;
    fs::create_dir_all(root.join(STORE_RECORDS_DIR))
        .map_err(|error| Error::io_path(root.join(STORE_RECORDS_DIR), error))?;
    let header = root.join(STORE_HEADER_NAME);
    if header.exists() {
        validate_store_header(&root, key)?;
    } else {
        write_json_atomic(
            &header,
            &StoreHeader {
                schema_version: STORE_SCHEMA.to_string(),
                chunking: "fixed-sha256-v1".to_string(),
                object_id: "sha256:<hex>".to_string(),
                encryption: if key.is_some() {
                    "aes-256-gcm".to_string()
                } else {
                    "none".to_string()
                },
                key_id: key.map(store_key_id),
                storage: "loose".to_string(),
                active_pack: None,
                pack_index: None,
            },
        )?;
    }
    Ok(root)
}

fn validate_store_header(root: &Path, key: Option<&[u8]>) -> Result<StoreHeader, Error> {
    let path = root.join(STORE_HEADER_NAME);
    let bytes = fs::read(&path).map_err(|error| Error::io_path(&path, error))?;
    let header: StoreHeader = serde_json::from_slice(&bytes).map_err(|error| {
        Error::corrupt(format!("invalid content-addressed store header: {error}"))
    })?;
    if header.schema_version != STORE_SCHEMA
        || header.chunking != "fixed-sha256-v1"
        || header.object_id != "sha256:<hex>"
        || !matches!(header.storage.as_str(), "loose" | "pack")
    {
        return Err(Error::usage(
            "unsupported or encrypted content-addressed store format",
        ));
    }
    if header.storage == "pack" && (header.active_pack.is_none() || header.pack_index.is_none()) {
        return Err(Error::corrupt(
            "packed content-addressed store has no active pack index",
        ));
    }
    match (header.encryption.as_str(), key) {
        ("none", None) if header.key_id.is_none() => {}
        ("aes-256-gcm", Some(key))
            if header.key_id.as_deref() == Some(store_key_id(key).as_str()) => {}
        ("none", Some(_)) => {
            return Err(Error::usage(
                "store is unencrypted; do not provide --key-file",
            ));
        }
        ("aes-256-gcm", None) => {
            return Err(Error::usage("encrypted store requires --key-file"));
        }
        _ => {
            return Err(Error::usage(
                "content-addressed store key does not match its header",
            ));
        }
    }
    Ok(header)
}

fn load_store_key(path: Option<&Path>) -> Result<Option<Vec<u8>>, Error> {
    let Some(path) = path else { return Ok(None) };
    let bytes = fs::read(path).map_err(|error| Error::io_path(path, error))?;
    if bytes.is_empty() {
        return Err(Error::usage(
            "content-addressed store key file cannot be empty",
        ));
    }
    Ok(Some(Sha256::digest(&bytes).to_vec()))
}

fn store_key_id(key: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(key))
}

fn validate_record_id(id: &str) -> Result<(), Error> {
    if id.is_empty()
        || id.len() > 128
        || id == "."
        || id == ".."
        || id
            .chars()
            .any(|ch| !ch.is_ascii_alphanumeric() && !matches!(ch, '-' | '_'))
    {
        return Err(Error::corrupt("invalid content-addressed store record id"));
    }
    Ok(())
}

fn object_filename(object_id: &str) -> Result<String, Error> {
    let hash = object_id
        .strip_prefix("sha256:")
        .ok_or_else(|| Error::corrupt("unsupported content-addressed object id"))?;
    if hash.len() != 64 || !hash.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return Err(Error::corrupt("invalid content-addressed object id"));
    }
    Ok(hash.to_ascii_lowercase())
}

const ENCRYPTED_OBJECT_MAGIC: &[u8] = b"XCOS1";

fn encode_store_object(data: &[u8], key: Option<&[u8]>, hash: &str) -> Result<Vec<u8>, Error> {
    let Some(key) = key else {
        return Ok(data.to_vec());
    };
    let nonce_material = Sha256::digest(format!("xc-store-nonce-v1:{hash}").as_bytes());
    let nonce = Nonce::from_slice(&nonce_material[..12]);
    let cipher = Aes256Gcm::new_from_slice(key)
        .map_err(|_| Error::usage("content-addressed store key has invalid length"))?;
    let ciphertext = cipher
        .encrypt(nonce, data)
        .map_err(|_| Error::corrupt("content-addressed object encryption failed"))?;
    let mut encoded = Vec::with_capacity(ENCRYPTED_OBJECT_MAGIC.len() + 12 + ciphertext.len());
    encoded.extend_from_slice(ENCRYPTED_OBJECT_MAGIC);
    encoded.extend_from_slice(&nonce_material[..12]);
    encoded.extend_from_slice(&ciphertext);
    Ok(encoded)
}

fn chunk_archive(
    archive: &Path,
    store_root: &Path,
    chunk_size: u64,
    key: Option<&[u8]>,
) -> Result<Vec<StoreChunk>, Error> {
    validate_store_chunk_size(chunk_size)?;
    let mut file = File::open(archive).map_err(|error| Error::io_path(archive, error))?;
    let buffer_size =
        usize::try_from(chunk_size).map_err(|_| Error::usage("chunk size is too large"))?;
    let mut buffer = vec![0u8; buffer_size];
    let mut chunks = Vec::new();
    loop {
        let bytes = file
            .read(&mut buffer)
            .map_err(|error| Error::io_path(archive, error))?;
        if bytes == 0 {
            break;
        }
        let hash = format!("{:x}", Sha256::digest(&buffer[..bytes]));
        let encoded = encode_store_object(&buffer[..bytes], key, &hash)?;
        let chunk = StoreChunk {
            object_id: format!("sha256:{hash}"),
            sha256: hash,
            bytes: bytes as u64,
        };
        let object = store_root
            .join(STORE_OBJECTS_DIR)
            .join(object_filename(&chunk.object_id)?);
        if object.exists() || store_pack_contains(store_root, &object_filename(&chunk.object_id)?)?
        {
            validate_store_chunk(store_root, &chunk, key)?;
        } else {
            let temp = object.with_file_name(format!(
                ".{}.tmp-{}",
                object.file_name().unwrap().to_string_lossy(),
                std::process::id()
            ));
            let mut output = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp)
                .map_err(|error| Error::io_path(&temp, error))?;
            let result = (|| {
                output.write_all(&encoded).map_err(Error::Io)?;
                output.sync_all().map_err(Error::Io)?;
                fs::rename(&temp, &object).map_err(|error| Error::io_path(&object, error))?;
                Ok::<(), Error>(())
            })();
            if result.is_err() {
                let _ = fs::remove_file(&temp);
            }
            result?;
        }
        chunks.push(chunk);
    }
    Ok(chunks)
}

fn validate_store_chunk(
    root: &Path,
    chunk: &StoreChunk,
    key: Option<&[u8]>,
) -> Result<PathBuf, Error> {
    let filename = object_filename(&chunk.object_id)?;
    if chunk.sha256 != filename || chunk.bytes == 0 {
        return Err(Error::corrupt(
            "content-addressed chunk metadata is inconsistent",
        ));
    }
    let path = root.join(STORE_OBJECTS_DIR).join(&filename);
    let contents = read_store_object(root, &filename, key)?;
    let bytes = contents.len() as u64;
    let hash = format!("{:x}", Sha256::digest(&contents));
    if bytes != chunk.bytes || hash != chunk.sha256 {
        return Err(Error::corrupt(format!(
            "content-addressed chunk failed verification: {}",
            path.display()
        )));
    }
    Ok(path)
}

fn store_pack_contains(root: &Path, filename: &str) -> Result<bool, Error> {
    let header_path = root.join(STORE_HEADER_NAME);
    let bytes = fs::read(&header_path).map_err(|error| Error::io_path(&header_path, error))?;
    let header: StoreHeader = serde_json::from_slice(&bytes).map_err(|error| {
        Error::corrupt(format!("invalid content-addressed store header: {error}"))
    })?;
    if header.storage != "pack" {
        return Ok(false);
    }
    let index = read_pack_index(root, &header)?;
    Ok(index.objects.contains_key(filename))
}

fn read_store_object(root: &Path, filename: &str, key: Option<&[u8]>) -> Result<Vec<u8>, Error> {
    let encoded = read_store_object_encoded(root, filename)?;
    decode_store_object(&encoded, key, filename)
}

fn read_store_object_encoded(root: &Path, filename: &str) -> Result<Vec<u8>, Error> {
    let loose = root.join(STORE_OBJECTS_DIR).join(filename);
    if loose.is_file() {
        return fs::read(&loose).map_err(|error| Error::io_path(&loose, error));
    }
    let header_path = root.join(STORE_HEADER_NAME);
    let header_bytes =
        fs::read(&header_path).map_err(|error| Error::io_path(&header_path, error))?;
    let header: StoreHeader = serde_json::from_slice(&header_bytes).map_err(|error| {
        Error::corrupt(format!("invalid content-addressed store header: {error}"))
    })?;
    let index = read_pack_index(root, &header)?;
    let entry = index.objects.get(filename).ok_or_else(|| {
        Error::io_path(
            root.join(STORE_OBJECTS_DIR).join(filename),
            io::Error::new(
                io::ErrorKind::NotFound,
                "content-addressed object is missing",
            ),
        )
    })?;
    let pack_name = validate_store_pack_path(header.active_pack.as_deref(), "active pack")?;
    let pack_path = root.join(pack_name);
    let mut file = File::open(&pack_path).map_err(|error| Error::io_path(&pack_path, error))?;
    file.seek(SeekFrom::Start(entry.offset))
        .map_err(|error| Error::io_path(&pack_path, error))?;
    let mut encoded = vec![
        0u8;
        usize::try_from(entry.bytes)
            .map_err(|_| Error::corrupt("pack object is too large"))?
    ];
    file.read_exact(&mut encoded)
        .map_err(|error| Error::io_path(&pack_path, error))?;
    Ok(encoded)
}

fn read_pack_index(root: &Path, header: &StoreHeader) -> Result<PackIndex, Error> {
    let index_name = validate_store_pack_path(header.pack_index.as_deref(), "pack index")?;
    let path = root.join(index_name);
    let bytes = fs::read(&path).map_err(|error| Error::io_path(&path, error))?;
    let index: PackIndex = serde_json::from_slice(&bytes).map_err(|error| {
        Error::corrupt(format!("invalid content-addressed pack index: {error}"))
    })?;
    if index.schema_version != "xc.backup.pack.v1" {
        return Err(Error::corrupt(
            "unsupported content-addressed pack index schema",
        ));
    }
    let pack_name = validate_store_pack_path(header.active_pack.as_deref(), "active pack")?;
    if index.pack
        != pack_name
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
    {
        return Err(Error::corrupt(
            "content-addressed pack index points at a different pack",
        ));
    }
    let pack_path = root.join(pack_name);
    let (_, hash) = hash_file(&pack_path)?;
    if hash != index.pack_sha256 {
        return Err(Error::corrupt(
            "content-addressed pack hash does not match its index",
        ));
    }
    Ok(index)
}

fn validate_store_pack_path(value: Option<&str>, label: &str) -> Result<PathBuf, Error> {
    let value = value.ok_or_else(|| Error::corrupt(format!("packed store has no {label}")))?;
    if value.is_empty() || value == "." {
        return Err(Error::corrupt(format!(
            "packed store has an empty {label} path"
        )));
    }
    validate_relative_path(value)
}

fn decode_store_object(encoded: &[u8], key: Option<&[u8]>, name: &str) -> Result<Vec<u8>, Error> {
    if !encoded.starts_with(ENCRYPTED_OBJECT_MAGIC) {
        if key.is_some() {
            return Err(Error::corrupt(format!(
                "encrypted object has invalid framing: {name}"
            )));
        }
        return Ok(encoded.to_vec());
    }
    let Some(key) = key else {
        return Err(Error::usage(
            "encrypted content-addressed store requires --key-file",
        ));
    };
    let header_len = ENCRYPTED_OBJECT_MAGIC.len() + 12;
    if encoded.len() <= header_len {
        return Err(Error::corrupt(format!(
            "encrypted object is truncated: {name}"
        )));
    }
    let cipher = Aes256Gcm::new_from_slice(key)
        .map_err(|_| Error::usage("content-addressed store key has invalid length"))?;
    cipher
        .decrypt(
            Nonce::from_slice(&encoded[ENCRYPTED_OBJECT_MAGIC.len()..header_len]),
            &encoded[header_len..],
        )
        .map_err(|_| {
            Error::corrupt(format!(
                "content-addressed object authentication failed: {name}"
            ))
        })
}

fn write_store_record(root: &Path, record: &StoreRecord, key: Option<&[u8]>) -> Result<(), Error> {
    validate_record_id(&record.record_id)?;
    if record.schema_version != STORE_SCHEMA || record.descriptor.record_id != record.record_id {
        return Err(Error::corrupt(
            "content-addressed store record identity is inconsistent",
        ));
    }
    for chunk in &record.chunks {
        validate_store_chunk(root, chunk, key)?;
    }
    let dir = root
        .join(STORE_RECORDS_DIR)
        .join(format!("record-{}", record.record_id));
    fs::create_dir_all(&dir).map_err(|error| Error::io_path(&dir, error))?;
    let path = dir.join(DESCRIPTOR_NAME);
    if path.exists() {
        let existing = load_store_record(&path)?;
        if existing.descriptor.archive_sha256 == record.descriptor.archive_sha256
            && existing.chunks == record.chunks
        {
            return Ok(());
        }
        return Err(Error::usage(format!(
            "content-addressed store record '{}' already exists with different content",
            record.record_id
        )));
    }
    write_json_atomic(&path, record)
}

fn load_store_record(path: &Path) -> Result<StoreRecord, Error> {
    let bytes = fs::read(path).map_err(|error| Error::io_path(path, error))?;
    let record: StoreRecord = serde_json::from_slice(&bytes).map_err(|error| {
        Error::corrupt(format!("invalid content-addressed store record: {error}"))
    })?;
    validate_record_id(&record.record_id)?;
    if record.schema_version != STORE_SCHEMA || record.descriptor.record_id != record.record_id {
        return Err(Error::corrupt(
            "invalid content-addressed store record identity",
        ));
    }
    Ok(record)
}

fn materialize_store_archive(
    root: &Path,
    record: &StoreRecord,
    archive: &Path,
    key: Option<&[u8]>,
) -> Result<(), Error> {
    if let Some(parent) = archive.parent() {
        fs::create_dir_all(parent).map_err(|error| Error::io_path(parent, error))?;
    }
    let temp = archive.with_file_name(format!(
        ".{}.tmp-{}",
        archive.file_name().unwrap().to_string_lossy(),
        std::process::id()
    ));
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .map_err(|error| Error::io_path(&temp, error))?;
    let result = (|| {
        let mut total = 0u64;
        for chunk in &record.chunks {
            validate_store_chunk(root, chunk, key)?;
            let filename = object_filename(&chunk.object_id)?;
            let contents = read_store_object(root, &filename, key)?;
            output.write_all(&contents).map_err(Error::Io)?;
            total = total.saturating_add(chunk.bytes);
        }
        output.sync_all().map_err(Error::Io)?;
        let (bytes, hash) = hash_file(&temp)?;
        if bytes != record.descriptor.archive_bytes
            || total != record.descriptor.archive_bytes
            || hash != record.descriptor.archive_sha256
        {
            return Err(Error::corrupt(
                "reassembled content-addressed archive failed verification",
            ));
        }
        fs::rename(&temp, archive).map_err(|error| Error::io_path(archive, error))?;
        Ok::<(), Error>(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), Error> {
    let parent = path
        .parent()
        .ok_or_else(|| Error::usage("atomic JSON path has no parent"))?;
    let tmp = parent.join(format!(
        ".{}.tmp-{}",
        path.file_name().unwrap().to_string_lossy(),
        std::process::id()
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|error| Error::io_path(&tmp, error))?;
    let result = (|| {
        serde_json::to_writer_pretty(&mut file, value).map_err(json_error)?;
        file.write_all(b"\n").map_err(Error::Io)?;
        file.sync_all().map_err(Error::Io)?;
        fs::rename(&tmp, path).map_err(|error| Error::io_path(path, error))?;
        Ok::<(), Error>(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn remote_inventory(destination: &str) -> Result<std::collections::HashMap<String, String>, Error> {
    match parse_push_destination(destination)? {
        PushDestination::Local(root) => Ok(catalog_records(&root)?
            .into_iter()
            .map(|record| (record.record_id, record.archive_sha256))
            .collect()),
        PushDestination::Ssh { host, path } => {
            let command = format!(
                "find {} -maxdepth 2 -type f -name {} -print",
                shell_quote(&path),
                shell_quote(DESCRIPTOR_NAME)
            );
            let listing = ssh_output(&host, &command)?;
            let mut inventory = std::collections::HashMap::new();
            for line in listing.lines().filter(|line| !line.is_empty()) {
                let descriptor_path = line.trim();
                let Some(record_dir) = Path::new(descriptor_path).parent() else {
                    continue;
                };
                if !record_dir
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with("record-"))
                {
                    // Failed/resumable uploads live under .xc-upload-* and are
                    // deliberately not part of the committed inventory.
                    continue;
                }
                let text = ssh_output(&host, &format!("cat -- {}", shell_quote(descriptor_path)))?;
                let descriptor: Descriptor = serde_json::from_str(&text).map_err(|error| {
                    Error::corrupt(format!("invalid remote descriptor: {error}"))
                })?;
                if descriptor.schema_version != DESCRIPTOR_SCHEMA
                    || descriptor.creation_result != "complete"
                {
                    return Err(Error::corrupt(
                        "remote inventory contains an invalid xc record",
                    ));
                }
                inventory.insert(descriptor.record_id, descriptor.archive_sha256);
            }
            Ok(inventory)
        }
    }
}

fn parse_push_destination(value: &str) -> Result<PushDestination, Error> {
    if let Some(path) = value.strip_prefix("file://") {
        let path = PathBuf::from(path);
        validate_transport_path(&path, "file://")?;
        return Ok(PushDestination::Local(path));
    }
    let Some(value) = value.strip_prefix("ssh://") else {
        return Err(Error::usage(
            "remote backup destinations must use an explicit file:// or ssh:// transport",
        ));
    };
    let (host, path) = value
        .split_once('/')
        .ok_or_else(|| Error::usage("ssh destination must be ssh://HOST/ABSOLUTE/PATH"))?;
    if host.is_empty()
        || path.is_empty()
        || host.starts_with('-')
        || host.contains(['\n', '\r', '\0'])
    {
        return Err(Error::usage("ssh destination has an invalid host or path"));
    }
    let path = format!("/{path}");
    validate_transport_path(Path::new(&path), "ssh://")?;
    Ok(PushDestination::Ssh {
        host: host.to_string(),
        path,
    })
}

fn validate_transport_path(path: &Path, scheme: &str) -> Result<(), Error> {
    if !path.is_absolute()
        || path.as_os_str().is_empty()
        || path
            .to_string_lossy()
            .chars()
            .any(|ch| ch == '\n' || ch == '\r' || ch == '\0')
        || path
            .components()
            .any(|component| component == Component::ParentDir)
    {
        return Err(Error::usage(format!(
            "{scheme} destination must be an absolute path without control characters or '..'"
        )));
    }
    Ok(())
}

fn push_local(
    root: &Path,
    record_dir: &Path,
    descriptor: &Descriptor,
    archive_path: &Path,
) -> Result<(), Error> {
    fs::create_dir_all(root).map_err(|error| Error::io_path(root, error))?;
    let final_dir = root.join(format!("record-{}", descriptor.record_id));
    if final_dir.exists() {
        let existing = final_dir.join(DESCRIPTOR_NAME);
        let (_, existing_descriptor) = load_descriptor(&existing)?;
        if existing_descriptor.archive_sha256 == descriptor.archive_sha256 {
            return Ok(());
        }
        return Err(Error::usage(format!(
            "remote record '{}' already exists with a different archive hash",
            descriptor.record_id
        )));
    }
    let temp_dir = root.join(format!(
        ".xc-upload-{}-{}",
        descriptor.record_id,
        std::process::id()
    ));
    if temp_dir.exists() {
        return Err(Error::usage(format!(
            "staged upload path already exists: {}",
            temp_dir.display()
        )));
    }
    fs::create_dir(&temp_dir).map_err(|error| Error::io_path(&temp_dir, error))?;
    let result = (|| {
        fs::copy(archive_path, temp_dir.join(&descriptor.archive))
            .map_err(|error| Error::io_path(archive_path, error))?;
        fs::copy(
            record_dir.join(DESCRIPTOR_NAME),
            temp_dir.join(DESCRIPTOR_NAME),
        )
        .map_err(|error| Error::io_path(record_dir.join(DESCRIPTOR_NAME), error))?;
        let copied = temp_dir.join(&descriptor.archive);
        let (bytes, hash) = hash_file(&copied)?;
        if bytes != descriptor.archive_bytes || hash != descriptor.archive_sha256 {
            return Err(Error::corrupt(
                "staged remote archive failed hash verification",
            ));
        }
        fs::rename(&temp_dir, &final_dir).map_err(|error| Error::io_path(&final_dir, error))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&temp_dir);
    }
    result
}

fn push_ssh(
    host: &str,
    root: &str,
    record_dir: &Path,
    descriptor: &Descriptor,
    archive_path: &Path,
) -> Result<(), Error> {
    let final_dir = format!("{root}/record-{}", descriptor.record_id);
    let staging_dir = format!("{root}/.xc-upload-{}", descriptor.record_id);
    let final_descriptor = format!("{final_dir}/{DESCRIPTOR_NAME}");
    let existing = ssh_output(
        host,
        &format!(
            "if test -f {}; then cat -- {}; fi",
            shell_quote(&final_descriptor),
            shell_quote(&final_descriptor)
        ),
    )?;
    if !existing.trim().is_empty() {
        let existing: Descriptor = serde_json::from_str(&existing).map_err(|error| {
            Error::corrupt(format!("invalid existing remote descriptor: {error}"))
        })?;
        if existing.archive_sha256 == descriptor.archive_sha256 {
            let remote_archive = format!("{final_dir}/{}", descriptor.archive);
            let remote_hash = ssh_output(
                host,
                &format!("shasum -a 256 -- {}", shell_quote(&remote_archive)),
            )?;
            if remote_hash.split_whitespace().next().unwrap_or_default()
                == descriptor.archive_sha256
            {
                return Ok(());
            }
            return Err(Error::corrupt(
                "existing remote descriptor is present but its archive failed verification",
            ));
        }
        return Err(Error::usage(format!(
            "remote record '{}' already exists with a different archive hash",
            descriptor.record_id
        )));
    }
    ssh_run(host, &format!("mkdir -p -- {}", shell_quote(root)))?;
    ssh_run(host, &format!("mkdir -p -- {}", shell_quote(&staging_dir)))?;
    let remote_stage = format!("{host}:{staging_dir}/");
    let output = Command::new("rsync")
        .args([
            "-e",
            "ssh -o BatchMode=yes",
            "--archive",
            "--partial",
            "--append-verify",
            "--checksum",
            &archive_path.display().to_string(),
            &remote_stage,
        ])
        .output()
        .map_err(|error| Error::usage(format!("rsync failed to start: {error}")))?;
    if !output.status.success() {
        return Err(Error::usage(format!(
            "rsync failed while pushing backup: {}",
            bounded_output(&output.stderr)
        )));
    }
    let descriptor_local = record_dir.join(DESCRIPTOR_NAME);
    let remote_descriptor = format!("{host}:{staging_dir}/{DESCRIPTOR_NAME}");
    let output = Command::new("rsync")
        .args([
            "-e",
            "ssh -o BatchMode=yes",
            "--archive",
            "--partial",
            descriptor_local.to_str().unwrap_or_default(),
            &remote_descriptor,
        ])
        .output()
        .map_err(|error| Error::usage(format!("rsync failed to start: {error}")))?;
    if !output.status.success() {
        return Err(Error::usage(format!(
            "rsync descriptor transfer failed: {}",
            bounded_output(&output.stderr)
        )));
    }
    let (_, descriptor_hash) = hash_file(&descriptor_local)?;
    let staged_descriptor = format!("{staging_dir}/{DESCRIPTOR_NAME}");
    let remote_descriptor_hash = ssh_output(
        host,
        &format!("shasum -a 256 -- {}", shell_quote(&staged_descriptor)),
    )?;
    if remote_descriptor_hash
        .split_whitespace()
        .next()
        .unwrap_or_default()
        != descriptor_hash
    {
        return Err(Error::corrupt(
            "remote descriptor hash does not match the local descriptor",
        ));
    }
    let remote_archive = format!("{staging_dir}/{}", descriptor.archive);
    let output = ssh_output(
        host,
        &format!("shasum -a 256 -- {}", shell_quote(&remote_archive)),
    )?;
    let remote_hash = output.split_whitespace().next().unwrap_or_default();
    if remote_hash != descriptor.archive_sha256 {
        return Err(Error::corrupt(
            "remote archive hash does not match descriptor",
        ));
    }
    ssh_run(
        host,
        &format!(
            "mv -n -- {} {}",
            shell_quote(&staging_dir),
            shell_quote(&final_dir)
        ),
    )
}

fn ssh_run(host: &str, command: &str) -> Result<(), Error> {
    let _ = ssh_output(host, command)?;
    Ok(())
}

fn ssh_output(host: &str, command: &str) -> Result<String, Error> {
    let output = Command::new("ssh")
        .args(["-o", "BatchMode=yes", host, command])
        .output()
        .map_err(|error| Error::usage(format!("ssh failed to start: {error}")))?;
    if !output.status.success() {
        return Err(Error::usage(format!(
            "ssh remote command failed: {}",
            bounded_output(&output.stderr)
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\\"'\\\"'"))
}

fn prune(args: BackupPruneCli) -> Result<u8, Error> {
    let _lock = RootLock::acquire(&args.root, args.break_lock)?;
    if args.keep_last.is_none()
        && args.daily.is_none()
        && args.weekly.is_none()
        && args.monthly.is_none()
        && args.older_than.is_none()
        && args.label.is_none()
    {
        return Err(Error::usage(
            "backup prune requires a retention policy such as --keep-last, --daily, --weekly, --monthly, or --older-than",
        ));
    }
    let mut records = catalog_records(&args.root)?;
    records.sort_by(|left, right| {
        right
            .created_at_unix
            .cmp(&left.created_at_unix)
            .then_with(|| right.record_id.cmp(&left.record_id))
    });
    let keep = retention_keep(&records, &args);
    let mut retained: std::collections::HashSet<String> = records
        .iter()
        .filter(|record| keep.contains(&record.record_id))
        .map(|record| record.record_id.clone())
        .collect();
    let by_dir: std::collections::HashMap<_, _> = records
        .iter()
        .map(|record| (record.record_dir.clone(), record.record_id.clone()))
        .collect();
    let mut pending: Vec<_> = records
        .iter()
        .filter(|record| keep.contains(&record.record_id))
        .collect();
    while let Some(record) = pending.pop() {
        if let Some(parent) = &record.parent {
            let parent_dir = Path::new(parent)
                .parent()
                .map(|path| path.display().to_string())
                .ok_or_else(|| {
                    Error::corrupt("backup parent descriptor has no record directory")
                })?;
            let parent_id = by_dir.get(&parent_dir).ok_or_else(|| {
                Error::usage(format!(
                    "cannot prune because retained backup '{}' depends on a parent outside this backup root",
                    record.record_id
                ))
            })?;
            if retained.insert(parent_id.clone())
                && let Some(parent_record) = records
                    .iter()
                    .find(|candidate| candidate.record_id == *parent_id)
            {
                pending.push(parent_record);
            }
        }
    }
    let removals: Vec<_> = records
        .into_iter()
        .filter(|record| !retained.contains(&record.record_id))
        .collect();
    if args.json {
        let document = serde_json::json!({
            "schema_version": "xc.backup.prune.v1",
            "dry_run": args.dry_run,
            "remove": removals.iter().map(|record| &record.record_id).collect::<Vec<_>>(),
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&document).map_err(json_error)?
        );
    }
    if !args.dry_run {
        for record in &removals {
            let path = PathBuf::from(&record.record_dir);
            fs::remove_dir_all(&path).map_err(|error| Error::io_path(&path, error))?;
        }
    } else if !args.json {
        for record in &removals {
            println!("would remove {}", record.record_id);
        }
    }
    Ok(0)
}

fn retention_keep(
    records: &[CatalogRecord],
    args: &BackupPruneCli,
) -> std::collections::HashSet<String> {
    let mut keep = std::collections::HashSet::new();
    let matches_label = |record: &CatalogRecord| {
        args.label
            .as_deref()
            .is_none_or(|label| record.label.as_deref() == Some(label))
    };
    for record in records {
        if !matches_label(record) {
            keep.insert(record.record_id.clone());
        }
    }
    for record in records.iter().take(args.keep_last.unwrap_or(0)) {
        if matches_label(record) {
            keep.insert(record.record_id.clone());
        }
    }
    retain_buckets(records, args.daily, 86_400, &matches_label, &mut keep);
    retain_buckets(records, args.weekly, 604_800, &matches_label, &mut keep);
    retain_buckets(records, args.monthly, 2_592_000, &matches_label, &mut keep);
    if let Some(age) = args.older_than {
        let cutoff = unix_now().saturating_sub(age.max(0));
        for record in records {
            if record.created_at_unix > cutoff || !matches_label(record) {
                keep.insert(record.record_id.clone());
            }
        }
    }
    keep
}

fn retain_buckets(
    records: &[CatalogRecord],
    count: Option<usize>,
    width: i64,
    matches_label: &impl Fn(&CatalogRecord) -> bool,
    keep: &mut std::collections::HashSet<String>,
) {
    let Some(count) = count else { return };
    let mut buckets = std::collections::HashSet::new();
    for record in records {
        if !matches_label(record) {
            continue;
        }
        let bucket = record.created_at_unix.div_euclid(width);
        if buckets.len() < count || buckets.contains(&bucket) {
            keep.insert(record.record_id.clone());
            buckets.insert(bucket);
        }
    }
}

fn catalog_records(root_arg: &Path) -> Result<Vec<CatalogRecord>, Error> {
    let root = fs::canonicalize(root_arg).map_err(|error| Error::io_path(root_arg, error))?;
    let mut paths = Vec::new();
    for entry in fs::read_dir(&root).map_err(|error| Error::io_path(&root, error))? {
        let entry = entry.map_err(Error::Io)?;
        if entry.file_type().map_err(Error::Io)?.is_dir()
            && entry.file_name().to_string_lossy().starts_with("record-")
        {
            paths.push(entry.path());
        }
    }
    paths.sort();
    let mut records = Vec::new();
    for path in paths {
        let descriptor_path = path.join(DESCRIPTOR_NAME);
        let (_, descriptor) = load_descriptor(&descriptor_path)?;
        if descriptor.creation_result != "complete" {
            continue;
        }
        let archive = path.join(validate_relative_path(&descriptor.archive)?);
        let parent = descriptor
            .parent
            .as_deref()
            .map(|parent| resolve_parent_path(&descriptor_path, parent))
            .transpose()?
            .map(|parent| parent.display().to_string());
        let verification = if !archive.is_file() {
            "absent".to_string()
        } else {
            verification_state(&path)
        };
        records.push(CatalogRecord {
            record_id: descriptor.record_id,
            record_dir: path.display().to_string(),
            created_at_unix: descriptor.created_at_unix,
            label: descriptor.label,
            source_roots: descriptor
                .source_roots
                .into_iter()
                .map(|root| SourceRootSummary {
                    input: root.input,
                    archive_root: root.archive_root,
                })
                .collect(),
            parent,
            archive: descriptor.archive,
            archive_sha256: descriptor.archive_sha256,
            archive_bytes: descriptor.archive_bytes,
            manifest_status: descriptor.manifest_status,
            creation_result: descriptor.creation_result,
            verification,
        });
    }
    records.sort_by(|left, right| {
        left.created_at_unix
            .cmp(&right.created_at_unix)
            .then_with(|| left.record_id.cmp(&right.record_id))
    });
    Ok(records)
}

fn verification_state(record_dir: &Path) -> String {
    let audit = record_dir.join("results.jsonl");
    let Ok(contents) = fs::read_to_string(audit) else {
        return "unverified".to_string();
    };
    contents
        .lines()
        .rev()
        .find_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .and_then(|record| {
            record
                .get("status")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| "unverified".to_string())
}

fn resolve_parent_path(descriptor_path: &Path, parent: &str) -> Result<PathBuf, Error> {
    let candidate = if Path::new(parent).is_absolute() {
        PathBuf::from(parent)
    } else {
        descriptor_path
            .parent()
            .ok_or_else(|| Error::corrupt("backup descriptor has no parent directory"))?
            .join(parent)
    };
    fs::canonicalize(&candidate).map_err(|error| Error::io_path(&candidate, error))
}

fn verify_record(path: &Path) -> Result<(), Error> {
    for (descriptor_path, descriptor) in descriptor_chain(path)? {
        let archive_path = descriptor_archive(&descriptor_path, &descriptor)?;
        let job = make_extract_job(&archive_path, None, true, false)?;
        match archive::test_archive(&job)? {
            archive::Outcome::Success => {}
            archive::Outcome::Partial { .. } => {
                return Err(Error::Incomplete(
                    "backup verification was partial".to_string(),
                ));
            }
        }
    }
    Ok(())
}

fn descriptor_archive(path: &Path, descriptor: &Descriptor) -> Result<PathBuf, Error> {
    let record_dir = path
        .parent()
        .ok_or_else(|| Error::corrupt("backup descriptor has no parent directory"))?;
    let archive_path = record_dir.join(validate_relative_path(&descriptor.archive)?);
    let (bytes, hash) = hash_file(&archive_path)?;
    if bytes != descriptor.archive_bytes || hash != descriptor.archive_sha256 {
        return Err(Error::corrupt(format!(
            "backup archive hash does not match descriptor: {}",
            archive_path.display()
        )));
    }
    Ok(archive_path)
}

fn descriptor_chain(newest_path: &Path) -> Result<Vec<(PathBuf, Descriptor)>, Error> {
    let mut path =
        fs::canonicalize(newest_path).map_err(|error| Error::io_path(newest_path, error))?;
    let mut seen = std::collections::HashSet::new();
    let mut chain = Vec::new();
    loop {
        if !seen.insert(path.clone()) {
            return Err(Error::corrupt("backup parent chain contains a cycle"));
        }
        let (descriptor_path, descriptor) = load_descriptor(&path)?;
        if descriptor.incremental {
            let parent = descriptor
                .parent
                .as_deref()
                .ok_or_else(|| Error::corrupt("incremental backup descriptor has no parent"))?;
            let parent_candidate = if Path::new(parent).is_absolute() {
                PathBuf::from(parent)
            } else {
                descriptor_path
                    .parent()
                    .ok_or_else(|| Error::corrupt("backup descriptor has no parent directory"))?
                    .join(parent)
            };
            let parent_path = fs::canonicalize(&parent_candidate)
                .map_err(|error| Error::io_path(&parent_candidate, error))?;
            let (_, parent_descriptor) = load_descriptor(&parent_path)?;
            if parent_descriptor.format != descriptor.format
                || parent_descriptor
                    .source_roots
                    .iter()
                    .map(|root| root.archive_root.as_str())
                    .ne(descriptor
                        .source_roots
                        .iter()
                        .map(|root| root.archive_root.as_str()))
            {
                return Err(Error::corrupt(format!(
                    "incremental backup '{}' is incompatible with its parent",
                    descriptor.record_id
                )));
            }
            if descriptor.parent_archive_sha256.as_deref()
                != Some(parent_descriptor.archive_sha256.as_str())
            {
                return Err(Error::corrupt(format!(
                    "incremental backup '{}' has a mismatched parent archive hash",
                    descriptor.record_id
                )));
            }
            path = parent_path;
        } else {
            chain.push((descriptor_path, descriptor));
            break;
        }
        chain.push((descriptor_path, descriptor));
    }
    Ok(chain)
}

fn relative_parent_reference(record_dir: &Path, parent_descriptor: &Path) -> Result<String, Error> {
    let record_root = record_dir
        .parent()
        .ok_or_else(|| Error::corrupt("backup record has no root directory"))?;
    let parent_dir = parent_descriptor
        .parent()
        .ok_or_else(|| Error::corrupt("parent descriptor has no record directory"))?;
    let parent_root = parent_dir
        .parent()
        .ok_or_else(|| Error::corrupt("parent record has no root directory"))?;
    if fs::canonicalize(record_root).ok() != fs::canonicalize(parent_root).ok() {
        return Err(Error::usage(
            "incremental parent must be in the same backup root",
        ));
    }
    let parent_name = parent_dir
        .file_name()
        .ok_or_else(|| Error::corrupt("parent record has no directory name"))?
        .to_string_lossy();
    Ok(format!("../{parent_name}/{DESCRIPTOR_NAME}"))
}

fn drill_record(path: &Path) -> Result<(), Error> {
    verify_record(path)?;
    let (descriptor_path, descriptor) = load_descriptor(path)?;
    let stage = tempfile::tempdir().map_err(Error::Io)?;
    if descriptor.incremental {
        match restore_chain(&descriptor_path, stage.path(), true)? {
            archive::Outcome::Success => {}
            archive::Outcome::Partial { .. } => {
                return Err(Error::Incomplete(
                    "backup drill restore was partial".to_string(),
                ));
            }
        }
    } else {
        let archive_path = descriptor_archive(&descriptor_path, &descriptor)?;
        let job = make_extract_job(&archive_path, Some(stage.path()), false, false)?;
        match archive::extract(&job)? {
            archive::Outcome::Success => {}
            archive::Outcome::Partial { .. } => {
                return Err(Error::Incomplete(
                    "backup drill restore was partial".to_string(),
                ));
            }
        }
    }
    for record in &descriptor.files {
        let file = stage.path().join(validate_relative_path(&record.path)?);
        let meta = fs::symlink_metadata(&file).map_err(|error| Error::io_path(&file, error))?;
        let actual_kind = if meta.file_type().is_file() {
            "file"
        } else if meta.file_type().is_dir() {
            "directory"
        } else if meta.file_type().is_symlink() {
            "symlink"
        } else {
            "special"
        };
        if actual_kind != record.kind {
            return Err(Error::corrupt(format!(
                "drill metadata mismatch for '{}' (kind)",
                record.path
            )));
        }
        if record.kind == "symlink"
            && record.link_target.as_deref()
                != fs::read_link(&file)
                    .ok()
                    .map(|target| target.display().to_string())
                    .as_deref()
        {
            return Err(Error::corrupt(format!(
                "drill metadata mismatch for '{}' (link target)",
                record.path
            )));
        }
        if record.kind != "file" {
            if let (Some(want), Some(actual)) = (record.mode, file_mode(&meta))
                && want != actual
            {
                return Err(Error::corrupt(format!(
                    "drill metadata mismatch for '{}' (mode)",
                    record.path
                )));
            }
            if let (Some(want), Some(actual)) = (record.mtime, modified_seconds(&meta))
                && want != actual
            {
                return Err(Error::corrupt(format!(
                    "drill metadata mismatch for '{}' (mtime)",
                    record.path
                )));
            }
            continue;
        }
        let (size, hash) = hash_file(&file)?;
        if Some(hash) != record.sha256 || size != record.size {
            return Err(Error::corrupt(format!(
                "drill manifest mismatch for '{}'",
                record.path
            )));
        }
        if let (Some(want), Some(actual)) = (record.mtime, modified_seconds(&meta))
            && want != actual
        {
            return Err(Error::corrupt(format!(
                "drill metadata mismatch for '{}' (mtime)",
                record.path
            )));
        }
    }
    Ok(())
}

fn append_audit(
    path: &Path,
    operation: &str,
    status: &str,
    error: Option<&Error>,
) -> Result<(), Error> {
    let (descriptor_path, descriptor) = load_descriptor(path)?;
    let record_dir = descriptor_path
        .parent()
        .ok_or_else(|| Error::corrupt("backup descriptor has no parent directory"))?;
    let audit = record_dir.join("results.jsonl");
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&audit)
        .map_err(|error| Error::io_path(&audit, error))?;
    let line = serde_json::json!({
        "schema_version": "xc.backup.result.v1",
        "record_id": descriptor.record_id,
        "operation": operation,
        "status": status,
        "error": error.map(ToString::to_string),
    });
    writeln!(
        file,
        "{}",
        serde_json::to_string(&line).map_err(json_error)?
    )
    .map_err(Error::Io)
}

fn json_error(error: serde_json::Error) -> Error {
    Error::Io(io::Error::other(error))
}

struct RootLock {
    path: PathBuf,
}

impl RootLock {
    fn acquire(root_arg: &Path, break_stale: bool) -> Result<Self, Error> {
        let root = fs::canonicalize(root_arg).map_err(|error| Error::io_path(root_arg, error))?;
        let path = root.join(".xc-backup.lock");
        if break_stale && path.exists() {
            match lock_owner_alive(&path)? {
                Some(true) => {
                    return Err(Error::usage(format!(
                        "backup root '{}' is owned by a live process; refusing to break '{}'",
                        root.display(),
                        path.display()
                    )));
                }
                None => {
                    return Err(Error::usage(format!(
                        "cannot verify whether backup lock '{}' is stale; inspect it before retrying --break-lock",
                        path.display()
                    )));
                }
                Some(false) => {}
            }
            let audit = root.join("lock-audit.jsonl");
            let mut audit_file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&audit)
                .map_err(|error| Error::io_path(&audit, error))?;
            writeln!(
                audit_file,
                "{}",
                serde_json::json!({
                    "schema_version": "xc.backup.lock.v1",
                    "operation": "break-stale-lock",
                    "pid": std::process::id(),
                    "at_unix": unix_now(),
                })
            )
            .map_err(|error| Error::io_path(&audit, error))?;
            fs::remove_file(&path).map_err(|error| Error::io_path(&path, error))?;
        }
        let mut file = match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                return Err(Error::usage(format!(
                    "backup root '{}' is locked; inspect '{}' and use --break-lock only after confirming the owner is stale",
                    root.display(),
                    path.display()
                )));
            }
            Err(error) => return Err(Error::io_path(&path, error)),
        };
        writeln!(file, "pid={} created_at={}", std::process::id(), unix_now())
            .map_err(|error| Error::io_path(&path, error))?;
        file.sync_all()
            .map_err(|error| Error::io_path(&path, error))?;
        Ok(Self { path })
    }
}

/// Return `Some(true)` for a live owner, `Some(false)` for a dead owner, and
/// `None` when the lock cannot be safely attributed to a process.
fn lock_owner_alive(path: &Path) -> Result<Option<bool>, Error> {
    let contents = fs::read_to_string(path).map_err(|error| Error::io_path(path, error))?;
    let Some(pid) = contents.split_whitespace().find_map(|field| {
        field
            .strip_prefix("pid=")
            .and_then(|value| value.parse::<i32>().ok())
    }) else {
        return Ok(None);
    };

    #[cfg(unix)]
    {
        // kill(pid, 0) probes liveness without sending a signal. EPERM still
        // means the process exists but is not ours to signal.
        let result = unsafe { libc::kill(pid, 0) };
        if result == 0 {
            return Ok(Some(true));
        }
        match io::Error::last_os_error().raw_os_error() {
            Some(code) if code == libc::ESRCH => Ok(Some(false)),
            Some(code) if code == libc::EPERM => Ok(Some(true)),
            _ => Ok(None),
        }
    }

    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{
            CloseHandle, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, GetLastError,
        };
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };

        if pid < 0 {
            return Ok(None);
        }
        // The counterpart of `kill(pid, 0)`: ask for the weakest possible
        // handle on the process and read the answer from whether it opens.
        // `PROCESS_QUERY_LIMITED_INFORMATION` exists precisely so a caller can
        // do this without the rights needed to inspect or affect the process.
        //
        // SAFETY: a plain Win32 call with a scalar pid; the handle it returns
        // is closed immediately below and is never shared.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid as u32) };
        if !handle.is_null() {
            // SAFETY: `handle` was just opened by this thread and is not used
            // again after the close.
            unsafe { CloseHandle(handle) };
            return Ok(Some(true));
        }
        // SAFETY: reads the calling thread's own last-error value.
        match unsafe { GetLastError() } {
            // No such process id: the owner is gone and the lock is stale.
            ERROR_INVALID_PARAMETER => Ok(Some(false)),
            // It exists; this process just may not query it. Same reading as
            // `EPERM` on unix.
            ERROR_ACCESS_DENIED => Ok(Some(true)),
            // Anything else is not an answer, and a lock is not something to
            // guess about.
            _ => Ok(None),
        }
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = pid;
        Ok(None)
    }
}

impl Drop for RootLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn record_root(path: &Path) -> Result<PathBuf, Error> {
    let descriptor = if path.is_dir() {
        path.join(DESCRIPTOR_NAME)
    } else {
        path.to_path_buf()
    };
    let descriptor =
        fs::canonicalize(&descriptor).map_err(|error| Error::io_path(&descriptor, error))?;
    let record_dir = descriptor
        .parent()
        .ok_or_else(|| Error::corrupt("backup descriptor has no parent directory"))?;
    record_dir
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| Error::corrupt("backup record has no root directory"))
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_secs()).ok())
        .unwrap_or_default()
}

pub fn restore(cli: RestoreCli) -> Result<u8, Error> {
    let (descriptor_path, descriptor) = load_descriptor(&cli.backup)?;
    let _lock = RootLock::acquire(&record_root(&descriptor_path)?, false)?;
    let destination = cli.dest_dir.clone().unwrap_or_else(|| PathBuf::from("."));
    if cli.preview {
        preview_restore(&descriptor_path, &destination, &cli.map, cli.json)?;
        return Ok(0);
    }
    if descriptor.incremental {
        if !cli.map.is_empty() {
            return Err(Error::usage(
                "--map with an incremental backup chain is not supported; restore the chain first, then remap",
            ));
        }
        let outcome = restore_chain(&descriptor_path, &destination, cli.require_verified)?;
        if cli.json {
            print_restore_json(&descriptor.record_id, &outcome)?;
        }
        return Ok(match outcome {
            archive::Outcome::Success => 0,
            archive::Outcome::Partial { .. } => 2,
        });
    }
    let record_dir = descriptor_path
        .parent()
        .ok_or_else(|| Error::corrupt("backup descriptor has no parent directory"))?;
    let archive_path = record_dir.join(validate_relative_path(&descriptor.archive)?);
    let (archive_bytes, archive_hash) = hash_file(&archive_path)?;
    if archive_bytes != descriptor.archive_bytes || archive_hash != descriptor.archive_sha256 {
        return Err(Error::corrupt(format!(
            "backup archive hash does not match descriptor: {}",
            archive_path.display()
        )));
    }
    if cli.require_verified {
        let test_job = make_extract_job(&archive_path, None, true, false)?;
        archive::test_archive(&test_job)?;
    }
    let outcome = if cli.map.is_empty() {
        let job = make_extract_job(&archive_path, Some(&destination), false, false)?;
        archive::extract(&job)?
    } else {
        restore_with_mapping(
            &archive_path,
            &destination,
            &descriptor.source_roots,
            &cli.map,
        )?
    };
    if cli.json {
        print_restore_json(&descriptor.record_id, &outcome)?;
    }
    Ok(match outcome {
        archive::Outcome::Success => 0,
        archive::Outcome::Partial { .. } => 2,
    })
}

fn preview_restore(
    descriptor_path: &Path,
    destination: &Path,
    mappings: &[String],
    json: bool,
) -> Result<(), Error> {
    let chain = descriptor_chain(descriptor_path)?;
    let newest = chain
        .first()
        .ok_or_else(|| Error::corrupt("backup restore chain is empty"))?;
    let mappings = parse_mappings(mappings)?;
    let mut targets = Vec::new();
    for root in &newest.1.source_roots {
        let name = mappings
            .iter()
            .find(|(from, _)| from == &root.archive_root)
            .map(|(_, to)| to.as_str())
            .unwrap_or(&root.archive_root);
        let target = destination.join(validate_relative_path(name)?);
        targets.push(serde_json::json!({
            "archive_root": root.archive_root,
            "target": target.display().to_string(),
            "conflict": target.exists(),
        }));
    }
    let report = serde_json::json!({
        "schema_version": "xc.restore.preview.v1",
        "record_id": newest.1.record_id,
        "chain": chain.iter().rev().map(|(_, descriptor)| descriptor.record_id.clone()).collect::<Vec<_>>(),
        "destination": destination.display().to_string(),
        "targets": targets,
        "metadata": {
            "records": chain.len(),
            "files": newest.1.files.len(),
        },
    });
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(json_error)?
        );
    } else {
        println!(
            "restore {} records into {}",
            chain.len(),
            destination.display()
        );
        println!("chain: {}", report["chain"]);
        for target in report["targets"].as_array().into_iter().flatten() {
            println!(
                "{} -> {}{}",
                target["archive_root"],
                target["target"],
                if target["conflict"] == true {
                    " (conflict)"
                } else {
                    ""
                }
            );
        }
    }
    Ok(())
}

fn print_restore_json(record_id: &str, outcome: &archive::Outcome) -> Result<(), Error> {
    let status = match outcome {
        archive::Outcome::Success => "complete",
        archive::Outcome::Partial { .. } => "partial",
    };
    let document = serde_json::json!({
        "schema_version": "xc.restore.v1",
        "status": status,
        "record_id": record_id,
    });
    println!("{}", serde_json::to_string(&document).map_err(json_error)?);
    Ok(())
}

fn restore_chain(
    newest_path: &Path,
    destination: &Path,
    require_verified: bool,
) -> Result<archive::Outcome, Error> {
    let chain = descriptor_chain(newest_path)?;
    let mut archives = Vec::with_capacity(chain.len());
    for (descriptor_path, descriptor) in &chain {
        let archive_path = descriptor_archive(descriptor_path, descriptor)?;
        if require_verified {
            let test_job = make_extract_job(&archive_path, None, true, false)?;
            match archive::test_archive(&test_job)? {
                archive::Outcome::Success => {}
                archive::Outcome::Partial { .. } => {
                    return Ok(archive::Outcome::Partial { skipped: 1 });
                }
            }
        }
        archives.push(archive_path);
    }
    fs::create_dir_all(destination).map_err(|error| Error::io_path(destination, error))?;
    let mut final_outcome = archive::Outcome::Success;
    for (index, (_, descriptor)) in chain.iter().rev().enumerate() {
        let archive_path = &archives[chain.len() - 1 - index];
        let job = make_extract_job(archive_path, Some(destination), false, index > 0)?;
        let outcome = archive::extract(&job)?;
        if !matches!(outcome, archive::Outcome::Success) {
            return Ok(outcome);
        }
        for deleted in &descriptor.deleted {
            let path = destination.join(validate_relative_path(deleted)?);
            if path.is_dir() {
                fs::remove_dir_all(&path).map_err(|error| Error::io_path(&path, error))?;
            } else if path.exists() {
                fs::remove_file(&path).map_err(|error| Error::io_path(&path, error))?;
            }
        }
        final_outcome = outcome;
    }
    Ok(final_outcome)
}

fn restore_with_mapping(
    archive: &Path,
    destination: &Path,
    source_roots: &[SourceRoot],
    raw_mappings: &[String],
) -> Result<archive::Outcome, Error> {
    let mappings = parse_mappings(raw_mappings)?;
    fs::create_dir_all(destination).map_err(|error| Error::io_path(destination, error))?;
    let stage = tempfile::tempdir().map_err(Error::Io)?;
    let job = make_extract_job(archive, Some(stage.path()), false, false)?;
    let staged_outcome = archive::extract(&job)?;
    if !matches!(staged_outcome, archive::Outcome::Success) {
        return Ok(staged_outcome);
    }

    let mut moves = Vec::with_capacity(source_roots.len());
    for root in source_roots {
        let source = stage
            .path()
            .join(validate_relative_path(&root.archive_root)?);
        if !source.exists() {
            return Err(Error::corrupt(format!(
                "backup archive is missing source root '{}'",
                root.archive_root
            )));
        }
        let target_name = mappings
            .iter()
            .find(|(from, _)| from == &root.archive_root)
            .map(|(_, to)| to.as_str())
            .unwrap_or(&root.archive_root);
        let target = destination.join(validate_relative_path(target_name)?);
        if target.exists() {
            return Err(Error::Conflict {
                path: target.display().to_string(),
                reason: "restore target already exists".to_string(),
            });
        }
        moves.push((source, target));
    }
    for (source, target) in &moves {
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|error| Error::io_path(parent, error))?;
        }
        fs::rename(source, target).map_err(|error| Error::io_path(target, error))?;
    }
    Ok(archive::Outcome::Success)
}

fn parse_mappings(raw: &[String]) -> Result<Vec<(String, String)>, Error> {
    let mut mappings = Vec::with_capacity(raw.len());
    for value in raw {
        let (from, to) = value.split_once('=').ok_or_else(|| {
            Error::usage(format!(
                "invalid restore mapping '{value}'; expected ROOT=DEST"
            ))
        })?;
        let from = validate_relative_path(from)?;
        let to = validate_relative_path(to)?;
        if from.as_os_str().is_empty() || to.as_os_str().is_empty() {
            return Err(Error::usage(
                "restore mapping ROOT and DEST must both be non-empty",
            ));
        }
        mappings.push((
            from.to_string_lossy().into_owned(),
            to.to_string_lossy().into_owned(),
        ));
    }
    Ok(mappings)
}

fn create_backup(cli: BackupCli) -> Result<u8, Error> {
    if cli.paths.len() < 2 {
        return Err(Error::usage(
            "backup create requires SOURCE... DEST backup root",
        ));
    }
    let mut sources = cli.paths.clone();
    let root_arg = sources.pop().expect("at least two paths");
    let root_arg = if root_arg.is_absolute() {
        root_arg
    } else {
        std::env::current_dir().map_err(Error::Io)?.join(root_arg)
    };
    fs::create_dir_all(&root_arg).map_err(|error| Error::io_path(&root_arg, error))?;
    let root = fs::canonicalize(&root_arg).map_err(|error| Error::io_path(&root_arg, error))?;
    let _lock = RootLock::acquire(&root, false)?;
    reject_root_inside_source(&sources, &root)?;
    if let Some(base) = cli.incremental.clone() {
        return create_incremental(cli, sources, root, &base);
    }
    let (container, codec) = cli.format.format();
    if container == Container::Raw {
        return Err(Error::usage(
            "backup records require a container format, not raw compression",
        ));
    }
    if container == Container::Tar && codec == Codec::Lz4 {
        return Err(Error::usage("backup records cannot use read-only tar.lz4"));
    }
    let mut capture = SnapshotCapture::acquire(cli.snapshot, &sources)?;
    let capture_sources = capture.sources().to_vec();
    let snapshot = capture.description().to_string();
    let pre_hook = if cli.pre_hook.is_empty() {
        None
    } else {
        if !cli.allow_hook_mutation {
            return Err(Error::usage(
                "backup hooks require --allow-hook-mutation because they may mutate live sources",
            ));
        }
        Some(run_hook(&cli.pre_hook, "pre-hook")?)
    };
    let (record_dir, record_id, created_at) = create_record_dir(&root)?;
    let archive_name = archive_name(cli.format);
    let archive_path = record_dir.join(&archive_name);
    let result = (|| {
        if cli.dry_run {
            let job = make_create_job(&capture_sources, &archive_path, &cli)?;
            archive::dry_run(&job)?;
            return Ok(None);
        }
        let job = make_create_job(&capture_sources, &archive_path, &cli)?;
        let (outcome, _, _, _) = archive::create(&job)?;
        if !matches!(outcome, archive::Outcome::Success) {
            return Err(Error::usage(
                "backup creation was partial; no backup record was published",
            ));
        }
        let (archive_bytes, archive_sha256) = hash_file(&archive_path)?;
        let post_hook = if cli.post_hook.is_empty() {
            None
        } else {
            Some(run_hook(&cli.post_hook, "post-hook")?)
        };
        let source_roots = sources
            .iter()
            .map(|source| SourceRoot {
                input: source.display().to_string(),
                archive_root: source
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| source.display().to_string()),
            })
            .collect();
        let files = inventory(&capture_sources, &cli)?;
        let snapshot_cleanup = capture.cleanup();
        let descriptor = Descriptor {
            schema_version: DESCRIPTOR_SCHEMA.to_string(),
            record_id,
            created_at_unix: created_at,
            label: cli.label.clone(),
            host: host_name(),
            source_roots,
            format: Format { container, codec }.describe().to_string(),
            tool_version: env!("CARGO_PKG_VERSION").to_string(),
            archive: archive_name,
            archive_sha256,
            archive_bytes,
            manifest_status: if cli.manifest_signing_key.is_some() {
                "embedded+signed".to_string()
            } else {
                "embedded".to_string()
            },
            creation_result: "complete".to_string(),
            consistency: format!("{snapshot}; mutation detection enabled"),
            snapshot,
            snapshot_cleanup,
            pre_hook,
            post_hook,
            parent: None,
            parent_archive_sha256: None,
            incremental: false,
            files,
            deleted: Vec::new(),
            renames: Vec::new(),
        };
        write_descriptor(&record_dir.join(DESCRIPTOR_NAME), &descriptor)?;
        Ok(Some(descriptor))
    })();
    let descriptor = match result {
        Ok(descriptor) => descriptor,
        Err(error) => {
            let _ = fs::remove_dir_all(&record_dir);
            return Err(error);
        }
    };
    if let Some(descriptor) = descriptor {
        if cli.json {
            serde_json::to_writer_pretty(io::stdout(), &descriptor)
                .map_err(|error| Error::Io(io::Error::other(error)))?;
            println!();
        } else {
            println!(
                "created backup {} ({})",
                descriptor.record_id,
                record_dir.display()
            );
        }
    } else {
        let _ = fs::remove_dir_all(&record_dir);
    }
    Ok(0)
}

struct SnapshotCapture {
    sources: Vec<PathBuf>,
    description: String,
    #[cfg(target_os = "macos")]
    _native: Option<NativeApfsSnapshot>,
}

impl SnapshotCapture {
    fn acquire(mode: SnapshotMode, sources: &[PathBuf]) -> Result<Self, Error> {
        if mode == SnapshotMode::Off {
            return Ok(Self {
                sources: sources.to_vec(),
                description: "live-filesystem".to_string(),
                #[cfg(target_os = "macos")]
                _native: None,
            });
        }

        #[cfg(target_os = "macos")]
        {
            match NativeApfsSnapshot::acquire(sources) {
                Ok(native) => {
                    let capture_sources = native.sources.clone();
                    Ok(Self {
                        sources: capture_sources,
                        description: native.description.clone(),
                        _native: Some(native),
                    })
                }
                Err(error) if mode == SnapshotMode::Auto => Ok(Self {
                    sources: sources.to_vec(),
                    description: format!(
                        "live-filesystem; APFS snapshot unavailable: {}",
                        bounded_error(&error)
                    ),
                    _native: None,
                }),
                Err(error) => Err(error),
            }
        }

        #[cfg(not(target_os = "macos"))]
        {
            if mode == SnapshotMode::Required {
                Err(Error::usage(
                    "--snapshot=required requested, but this build has no supported filesystem snapshot backend",
                ))
            } else {
                Ok(Self {
                    sources: sources.to_vec(),
                    description: "live-filesystem; snapshot backend unavailable".to_string(),
                })
            }
        }
    }

    fn sources(&self) -> &[PathBuf] {
        &self.sources
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn cleanup(&mut self) -> String {
        #[cfg(target_os = "macos")]
        if let Some(native) = self._native.as_mut() {
            return native.cleanup();
        }
        "not-applicable".to_string()
    }
}

/// Only the APFS snapshot fallback reports an underlying error this way, and
/// that path is macOS-only.
#[cfg(target_os = "macos")]
fn bounded_error(error: &Error) -> String {
    const MAX_ERROR: usize = 512;
    let text = error.to_string();
    if text.len() <= MAX_ERROR {
        text
    } else {
        format!("{}…", &text[..MAX_ERROR])
    }
}

#[cfg(target_os = "macos")]
struct NativeApfsSnapshot {
    sources: Vec<PathBuf>,
    description: String,
    mount_root: tempfile::TempDir,
    snapshot_date: String,
    cleaned: bool,
}

#[cfg(target_os = "macos")]
impl NativeApfsSnapshot {
    fn acquire(sources: &[PathBuf]) -> Result<Self, Error> {
        let canonical_sources: Vec<_> = sources
            .iter()
            .map(|source| fs::canonicalize(source).map_err(|error| Error::io_path(source, error)))
            .collect::<Result<_, _>>()?;
        let mountpoint = source_mountpoint(
            canonical_sources
                .first()
                .ok_or_else(|| Error::usage("snapshot capture requires at least one source"))?,
        )?;
        if mountpoint != Path::new("/System/Volumes/Data") {
            return Err(Error::usage(format!(
                "APFS snapshot capture currently supports the macOS data volume only (source is on '{}')",
                mountpoint.display()
            )));
        }
        for source in &canonical_sources[1..] {
            let other = source_mountpoint(source)?;
            if other != mountpoint {
                return Err(Error::usage(
                    "all snapshot sources must be on the same APFS data volume",
                ));
            }
        }

        let output = Command::new("/usr/bin/tmutil")
            .arg("localsnapshot")
            .output()
            .map_err(|error| {
                Error::usage(format!("tmutil localsnapshot failed to start: {error}"))
            })?;
        if !output.status.success() {
            return Err(Error::usage(format!(
                "tmutil localsnapshot failed: {}",
                bounded_output(&output.stderr)
            )));
        }
        let date = String::from_utf8_lossy(&output.stdout)
            .split("date:")
            .nth(1)
            .and_then(|value| value.split_whitespace().next())
            .ok_or_else(|| Error::usage("tmutil did not report the created snapshot date"))?
            .to_string();
        let snapshot_name = format!("com.apple.TimeMachine.{date}.local");

        let mount_root = tempfile::tempdir().map_err(Error::Io)?;
        let mountpoint_dir = mount_root.path().join("snapshot");
        fs::create_dir(&mountpoint_dir).map_err(|error| Error::io_path(&mountpoint_dir, error))?;
        let mounted = Command::new("/sbin/mount_apfs")
            .args(["-s", &snapshot_name, "/System/Volumes/Data"])
            .arg(&mountpoint_dir)
            .status()
            .map_err(|error| Error::usage(format!("mount_apfs failed to start: {error}")))?;
        if !mounted.success() {
            delete_local_snapshot(&date);
            return Err(Error::usage(format!(
                "mount_apfs could not mount snapshot '{snapshot_name}'"
            )));
        }

        let mapped = canonical_sources
            .iter()
            .map(|source| map_snapshot_source(source, &mountpoint_dir))
            .collect::<Result<Vec<_>, Error>>();
        let mapped = match mapped {
            Ok(mapped) => mapped,
            Err(error) => {
                unmount_snapshot(&mountpoint_dir);
                delete_local_snapshot(&date);
                return Err(error);
            }
        };
        Ok(Self {
            sources: mapped,
            description: format!("apfs-local-snapshot:{snapshot_name}"),
            mount_root,
            snapshot_date: date,
            cleaned: false,
        })
    }

    fn cleanup(&mut self) -> String {
        if self.cleaned {
            return "success".to_string();
        }
        let mountpoint = self.mount_root.path().join("snapshot");
        let unmounted = unmount_snapshot(&mountpoint);
        let deleted = delete_local_snapshot(&self.snapshot_date);
        self.cleaned = true;
        if unmounted && deleted {
            "success".to_string()
        } else {
            format!(
                "failed (unmount={}, delete-local-snapshot={})",
                if unmounted { "success" } else { "failed" },
                if deleted { "success" } else { "failed" }
            )
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for NativeApfsSnapshot {
    fn drop(&mut self) {
        if !self.cleaned {
            let _ = self.cleanup();
        }
    }
}

#[cfg(target_os = "macos")]
fn source_mountpoint(source: &Path) -> Result<PathBuf, Error> {
    let output = Command::new("/bin/df")
        .args(["-P", "--"])
        .arg(source)
        .output()
        .map_err(|error| Error::usage(format!("df failed to start: {error}")))?;
    if !output.status.success() {
        return Err(Error::usage(format!(
            "df could not identify the source filesystem: {}",
            bounded_output(&output.stderr)
        )));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout
        .lines()
        .nth(1)
        .ok_or_else(|| Error::usage("df returned no source filesystem row"))?;
    let mount = line
        .split_whitespace()
        .last()
        .ok_or_else(|| Error::usage("df returned no source mount point"))?;
    Ok(PathBuf::from(mount))
}

#[cfg(target_os = "macos")]
fn map_snapshot_source(source: &Path, snapshot_mount: &Path) -> Result<PathBuf, Error> {
    let root_relative = source
        .strip_prefix(Path::new("/"))
        .map_err(|_| Error::usage("snapshot source must be an absolute path"))?;
    let mut candidates = vec![snapshot_mount.join(root_relative)];
    if let Ok(private_relative) = source.strip_prefix("/private") {
        candidates.push(snapshot_mount.join("private").join(private_relative));
    } else if let Ok(short_relative) = source.strip_prefix("/var") {
        candidates.push(snapshot_mount.join("private/var").join(short_relative));
    } else if let Ok(short_relative) = source.strip_prefix("/tmp") {
        candidates.push(snapshot_mount.join("private/tmp").join(short_relative));
    }
    candidates
        .into_iter()
        .find(|candidate| candidate.exists())
        .ok_or_else(|| {
            Error::usage(format!(
                "source '{}' is not available in the mounted APFS snapshot; refusing live fallback",
                source.display()
            ))
        })
}

#[cfg(target_os = "macos")]
fn unmount_snapshot(path: &Path) -> bool {
    Command::new("/sbin/umount")
        .arg(path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(target_os = "macos")]
fn delete_local_snapshot(date: &str) -> bool {
    Command::new("/usr/bin/tmutil")
        .args(["deletelocalsnapshots", date])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn inventory(sources: &[PathBuf], cli: &BackupCli) -> Result<Vec<FileRecord>, Error> {
    let walked = crate::source::walk(
        sources,
        &crate::source::WalkOptions {
            dereference: false,
            exclude: &cli.exclude,
            exclude_from: &cli.exclude_from,
            allow_partial: false,
            junk: false,
        },
    )?;
    let mut records = Vec::with_capacity(walked.entries.len());
    for entry in walked.entries {
        let meta =
            fs::symlink_metadata(&entry.src).map_err(|error| Error::io_path(&entry.src, error))?;
        let file_type = meta.file_type();
        let (kind, size, sha256, link_target) = if file_type.is_file() {
            let (size, hash) = hash_file(&entry.src)?;
            ("file".to_string(), size, Some(hash), None)
        } else if file_type.is_dir() {
            ("directory".to_string(), 0, None, None)
        } else if file_type.is_symlink() {
            let target =
                fs::read_link(&entry.src).map_err(|error| Error::io_path(&entry.src, error))?;
            (
                "symlink".to_string(),
                0,
                None,
                Some(target.display().to_string()),
            )
        } else {
            ("special".to_string(), 0, None, None)
        };
        records.push(FileRecord {
            path: entry.name.display().to_string(),
            kind,
            size,
            sha256,
            mode: file_mode(&meta),
            mtime: modified_seconds(&meta),
            link_target,
        });
    }
    records.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(records)
}

fn file_mode(meta: &fs::Metadata) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(meta.mode())
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

fn modified_seconds(meta: &fs::Metadata) -> Option<i64> {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .and_then(|duration| i64::try_from(duration.as_secs()).ok())
}

fn create_incremental(
    cli: BackupCli,
    sources: Vec<PathBuf>,
    root: PathBuf,
    base: &Path,
) -> Result<u8, Error> {
    let mut capture = SnapshotCapture::acquire(cli.snapshot, &sources)?;
    let capture_sources = capture.sources().to_vec();
    let snapshot = capture.description().to_string();
    let pre_hook = if cli.pre_hook.is_empty() {
        None
    } else {
        Some(run_hook(&cli.pre_hook, "pre-hook")?)
    };
    let (base_descriptor_path, parent) = load_descriptor(base)?;
    let base_descriptor_path = fs::canonicalize(&base_descriptor_path)
        .map_err(|error| Error::io_path(&base_descriptor_path, error))?;
    if parent.creation_result != "complete" || !parent.incremental && parent.files.is_empty() {
        return Err(Error::usage(
            "incremental base is not a complete xc record with a source inventory",
        ));
    }
    verify_record(base)?;
    let current = inventory(&capture_sources, &cli)?;
    let previous: std::collections::HashMap<_, _> = parent
        .files
        .iter()
        .map(|record| (record.path.as_str(), record))
        .collect();
    let current_map: std::collections::HashMap<_, _> = current
        .iter()
        .map(|record| (record.path.as_str(), record))
        .collect();
    let changed: Vec<_> = current
        .iter()
        .filter(|record| previous.get(record.path.as_str()) != Some(record))
        .collect();
    let deleted: Vec<_> = parent
        .files
        .iter()
        .filter(|record| !current_map.contains_key(record.path.as_str()))
        .map(|record| record.path.clone())
        .collect();
    let changed_by_hash: std::collections::HashMap<_, _> = changed
        .iter()
        .filter_map(|record| {
            record
                .sha256
                .as_deref()
                .map(|hash| (hash, record.path.as_str()))
        })
        .collect();
    let renames: Vec<_> = parent
        .files
        .iter()
        .filter_map(|record| {
            let hash = record.sha256.as_deref()?;
            let to = changed_by_hash.get(hash)?;
            (record.path != *to).then(|| Rename {
                from: record.path.clone(),
                to: (*to).to_string(),
            })
        })
        .filter(|rename| deleted.iter().any(|path| path == &rename.from))
        .collect();
    if changed.is_empty() && deleted.is_empty() {
        return Err(Error::usage(
            "incremental backup has no source changes; use --full",
        ));
    }

    let stage = tempfile::tempdir().map_err(Error::Io)?;
    let mut source_by_name = std::collections::HashMap::new();
    let walked = crate::source::walk(
        &capture_sources,
        &crate::source::WalkOptions {
            dereference: false,
            exclude: &cli.exclude,
            exclude_from: &cli.exclude_from,
            allow_partial: false,
            junk: false,
        },
    )?;
    for entry in walked.entries {
        source_by_name.insert(entry.name.display().to_string(), entry.src);
    }
    let mut delta_roots = std::collections::HashSet::new();
    for record in &changed {
        let source = source_by_name.get(&record.path).ok_or_else(|| {
            Error::corrupt(format!(
                "source inventory entry '{}' cannot be materialized",
                record.path
            ))
        })?;
        let root_name = record
            .path
            .split(std::path::MAIN_SEPARATOR)
            .next()
            .unwrap_or(&record.path);
        let staged_root = stage.path().join(root_name);
        if record.path == root_name {
            if let Some(parent_dir) = staged_root.parent() {
                fs::create_dir_all(parent_dir).map_err(Error::Io)?;
            }
            materialize_entry(source, &staged_root, record.kind.as_str())?;
        } else {
            let relative = Path::new(&record.path)
                .strip_prefix(root_name)
                .map_err(|_| Error::corrupt("invalid incremental source path"))?;
            let staged = staged_root.join(relative);
            if record.kind == "directory" {
                fs::create_dir_all(&staged).map_err(Error::Io)?;
            } else {
                if let Some(parent_dir) = staged.parent() {
                    fs::create_dir_all(parent_dir).map_err(Error::Io)?;
                }
                materialize_entry(source, &staged, record.kind.as_str())?;
            }
        }
        delta_roots.insert(root_name.to_string());
    }
    let delta_sources: Vec<_> = delta_roots
        .into_iter()
        .map(|name| stage.path().join(name))
        .collect();
    let snapshot_cleanup = capture.cleanup();
    let (record_dir, record_id, created_at) = create_record_dir(&root)?;
    let archive_name = archive_name(cli.format);
    let archive_path = record_dir.join(&archive_name);
    let result = (|| {
        let job = make_create_job(&delta_sources, &archive_path, &cli)?;
        let (outcome, _, _, _) = archive::create(&job)?;
        if !matches!(outcome, archive::Outcome::Success) {
            return Err(Error::usage("incremental creation was partial"));
        }
        let (archive_bytes, archive_sha256) = hash_file(&archive_path)?;
        let post_hook = if cli.post_hook.is_empty() {
            None
        } else {
            Some(run_hook(&cli.post_hook, "post-hook")?)
        };
        let descriptor = Descriptor {
            schema_version: DESCRIPTOR_SCHEMA.to_string(),
            record_id,
            created_at_unix: created_at,
            label: cli.label.clone(),
            host: host_name(),
            source_roots: sources
                .iter()
                .map(|source| SourceRoot {
                    input: source.display().to_string(),
                    archive_root: source
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| source.display().to_string()),
                })
                .collect(),
            format: Format {
                container: cli.format.format().0,
                codec: cli.format.format().1,
            }
            .describe()
            .to_string(),
            tool_version: env!("CARGO_PKG_VERSION").to_string(),
            archive: archive_name,
            archive_sha256,
            archive_bytes,
            manifest_status: "embedded".to_string(),
            creation_result: "complete".to_string(),
            consistency: format!("{snapshot}; mutation detection enabled"),
            snapshot,
            snapshot_cleanup,
            pre_hook,
            post_hook,
            parent: Some(relative_parent_reference(
                &record_dir,
                &base_descriptor_path,
            )?),
            parent_archive_sha256: Some(parent.archive_sha256),
            incremental: true,
            files: current,
            deleted,
            renames,
        };
        write_descriptor(&record_dir.join(DESCRIPTOR_NAME), &descriptor)?;
        if cli.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&descriptor).map_err(json_error)?
            );
        } else {
            println!(
                "created incremental backup {} ({})",
                descriptor.record_id,
                record_dir.display()
            );
        }
        Ok(())
    })();
    if let Err(error) = result {
        let _ = fs::remove_dir_all(&record_dir);
        return Err(error);
    }
    Ok(0)
}

fn materialize_entry(source: &Path, target: &Path, kind: &str) -> Result<(), Error> {
    match kind {
        "file" => {
            fs::copy(source, target).map_err(|error| Error::io_path(target, error))?;
        }
        "directory" => fs::create_dir_all(target).map_err(Error::Io)?,
        "symlink" => {
            #[cfg(not(unix))]
            {
                let _ = source;
                return Err(Error::usage(
                    "incremental symlink staging is unsupported on this platform",
                ));
            }
            #[cfg(unix)]
            {
                let link = fs::read_link(source).map_err(|error| Error::io_path(source, error))?;
                std::os::unix::fs::symlink(link, target)
                    .map_err(|error| Error::io_path(target, error))?;
            }
        }
        _ => {
            return Err(Error::usage(
                "incremental backup cannot stage special files",
            ));
        }
    }
    Ok(())
}

fn run_hook(raw: &[String], name: &str) -> Result<HookStatus, Error> {
    if raw.len() != 1 {
        return Err(Error::usage(format!(
            "{name} accepts one JSON argv array; combine its executable and arguments in that array"
        )));
    }
    let argv: Vec<String> = serde_json::from_str(&raw[0])
        .map_err(|error| Error::usage(format!("invalid {name} JSON argv array: {error}")))?;
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| Error::usage(format!("{name} JSON argv array cannot be empty")))?;
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|error| Error::usage(format!("{name} failed to start: {error}")))?;
    let status = if output.status.success() {
        "success"
    } else {
        "failed"
    };
    Ok(HookStatus {
        status: status.to_string(),
        exit_code: output.status.code(),
        stdout: bounded_output(&output.stdout),
        stderr: bounded_output(&output.stderr),
    })
}

fn bounded_output(bytes: &[u8]) -> String {
    const MAX_HOOK_OUTPUT: usize = 64 * 1024;
    let truncated = bytes.len() > MAX_HOOK_OUTPUT;
    let end = bytes.len().min(MAX_HOOK_OUTPUT);
    let mut value = String::from_utf8_lossy(&bytes[..end]).into_owned();
    if truncated {
        value.push_str("\n[output truncated]");
    }
    value
}

fn make_create_job(sources: &[PathBuf], archive: &Path, cli: &BackupCli) -> Result<Job, Error> {
    // A backup exists to be restored faithfully, so extended attributes and
    // ACLs are always captured here -- unlike `xc pack`, where they are opt-in
    // because most ad-hoc archives carry none and probing costs a syscall per
    // file.
    let mut args = vec![
        "xc".to_string(),
        "--manifest".to_string(),
        "--xattrs".to_string(),
    ];
    args.extend(["--format".to_string(), format_value(cli.format).to_string()]);
    args.extend(["--threads".to_string(), cli.threads.to_string()]);
    if let Some(level) = cli.level {
        args.extend(["--level".to_string(), level.to_string()]);
    }
    if let Some(key) = &cli.manifest_signing_key {
        args.extend([
            "--manifest-signing-key".to_string(),
            key.display().to_string(),
        ]);
    }
    if let Some(path) = &cli.password_file {
        args.extend(["--password-file".to_string(), path.display().to_string()]);
    }
    if let Some(name) = &cli.password_env {
        args.extend(["--password-env".to_string(), name.clone()]);
    }
    if let Some(fd) = cli.password_fd {
        args.extend(["--password-fd".to_string(), fd.to_string()]);
    }
    if cli.password_prompt {
        args.push("--password-prompt".to_string());
    }
    for pattern in &cli.exclude {
        args.extend(["--exclude".to_string(), pattern.clone()]);
    }
    for path in &cli.exclude_from {
        args.extend(["--exclude-from".to_string(), path.display().to_string()]);
    }
    // S23/U12: backups are faithful captures; the OS-junk filter never
    // applies, so opt out explicitly rather than relying on a default.
    args.push("--include-junk".to_string());
    if cli.dry_run {
        args.push("--dry-run".to_string());
    }
    args.push("--".to_string());
    args.extend(sources.iter().map(|source| source.display().to_string()));
    args.push(archive.display().to_string());
    let os_args: Vec<_> = args.into_iter().map(Into::into).collect();
    let parsed = Cli::try_parse_from(&os_args).map_err(Error::Clap)?;
    Job::from_cli(parsed, os_args)
}

fn make_extract_job(
    archive: &Path,
    destination: Option<&Path>,
    test: bool,
    force: bool,
) -> Result<Job, Error> {
    let mut args = vec!["xc".to_string()];
    args.push(if test { "-t" } else { "-x" }.to_string());
    args.push(archive.display().to_string());
    if let Some(destination) = destination {
        args.push(destination.display().to_string());
    }
    if force {
        args.push("--overwrite".to_string());
    }
    let os_args: Vec<_> = args.into_iter().map(Into::into).collect();
    let parsed = Cli::try_parse_from(&os_args).map_err(Error::Clap)?;
    Job::from_cli(parsed, os_args)
}

fn create_record_dir(root: &Path) -> Result<(PathBuf, String, i64), Error> {
    let now = SystemTime::now();
    let elapsed = now
        .duration_since(UNIX_EPOCH)
        .map_err(|error| Error::Io(io::Error::other(error)))?;
    let seconds =
        i64::try_from(elapsed.as_secs()).map_err(|error| Error::Io(io::Error::other(error)))?;
    let base = format!(
        "{}-{:09}-{}",
        seconds,
        elapsed.subsec_nanos(),
        std::process::id()
    );
    for attempt in 0..100u32 {
        let record_id = if attempt == 0 {
            base.clone()
        } else {
            format!("{base}-{attempt}")
        };
        let path = root.join(format!("record-{record_id}"));
        match fs::create_dir(&path) {
            Ok(()) => return Ok((path, record_id, seconds)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(Error::io_path(&path, error)),
        }
    }
    Err(Error::usage(
        "could not allocate a collision-resistant backup record directory",
    ))
}

fn write_descriptor(path: &Path, descriptor: &Descriptor) -> Result<(), Error> {
    let parent = path
        .parent()
        .ok_or_else(|| Error::usage("backup descriptor has no parent"))?;
    let tmp = parent.join(format!(".{DESCRIPTOR_NAME}.tmp-{}", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|error| Error::io_path(&tmp, error))?;
    let result = (|| {
        serde_json::to_writer_pretty(&mut file, descriptor)
            .map_err(|error| Error::Io(io::Error::other(error)))?;
        file.write_all(b"\n").map_err(Error::Io)?;
        file.sync_all().map_err(Error::Io)?;
        fs::rename(&tmp, path).map_err(|error| Error::io_path(path, error))?;
        Ok::<(), Error>(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn hash_file(path: &Path) -> Result<(u64, String), Error> {
    let mut file = File::open(path).map_err(|error| Error::io_path(path, error))?;
    let mut hasher = Sha256::new();
    let mut bytes = 0u64;
    let mut buffer = [0u8; 1024 * 1024];
    loop {
        let count = file
            .read(&mut buffer)
            .map_err(|error| Error::io_path(path, error))?;
        if count == 0 {
            break;
        }
        bytes = bytes.saturating_add(count as u64);
        hasher.update(&buffer[..count]);
    }
    Ok((bytes, format!("{:x}", hasher.finalize())))
}

fn load_descriptor(path: &Path) -> Result<(PathBuf, Descriptor), Error> {
    let descriptor_path = if path.is_dir() {
        path.join(DESCRIPTOR_NAME)
    } else {
        path.to_path_buf()
    };
    let bytes =
        fs::read(&descriptor_path).map_err(|error| Error::io_path(&descriptor_path, error))?;
    let descriptor: Descriptor = serde_json::from_slice(&bytes)
        .map_err(|error| Error::corrupt(format!("invalid backup descriptor: {error}")))?;
    if descriptor.schema_version != DESCRIPTOR_SCHEMA {
        return Err(Error::corrupt(format!(
            "unsupported backup descriptor schema '{}'",
            descriptor.schema_version
        )));
    }
    Ok((descriptor_path, descriptor))
}

fn reject_root_inside_source(sources: &[PathBuf], root: &Path) -> Result<(), Error> {
    for source in sources {
        let canonical = fs::canonicalize(source).map_err(|error| Error::io_path(source, error))?;
        if root == canonical || root.starts_with(&canonical) {
            return Err(Error::usage(format!(
                "backup destination '{}' is inside source '{}'; choose a separate backup root",
                root.display(),
                source.display()
            )));
        }
    }
    Ok(())
}

fn validate_relative_path(path: &str) -> Result<PathBuf, Error> {
    let path = PathBuf::from(path);
    if path.is_absolute()
        || path.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(Error::corrupt(
            "backup descriptor archive path is not relative",
        ));
    }
    Ok(path)
}

fn host_name() -> String {
    std::env::var("HOSTNAME")
        .ok()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

fn archive_name(format: ArchiveFormat) -> String {
    format!("archive.{}", format_value(format))
}

fn format_value(format: ArchiveFormat) -> &'static str {
    match format {
        ArchiveFormat::Tar => "tar",
        ArchiveFormat::TarZstd => "tar.zst",
        ArchiveFormat::TarGzip => "tar.gz",
        ArchiveFormat::TarXz => "tar.xz",
        ArchiveFormat::TarBzip2 => "tar.bz2",
        ArchiveFormat::TarLz4 => "tar.lz4",
        ArchiveFormat::Zstd => "zstd",
        ArchiveFormat::Gzip => "gzip",
        ArchiveFormat::Bzip2 => "bz2",
        ArchiveFormat::Lz4 => "lz4",
        ArchiveFormat::Xz => "xz",
        ArchiveFormat::SevenZ => "7z",
        ArchiveFormat::Zip => "zip",
    }
}

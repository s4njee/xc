use crate::cli::CorpusProfile;
use crate::error::Error;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

const MIB: u64 = 1024 * 1024;
const MAX_FILES: u32 = 100_000;
const ENTROPY_SAMPLE_LIMIT: u64 = MIB;
const ENTROPY_FILE_LIMIT: usize = 128;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CorpusMetadata {
    pub kind: String,
    pub profile: Option<String>,
    pub seed: Option<u64>,
    pub requested_bytes: Option<u64>,
    pub logical_bytes: u64,
    pub files: u64,
    pub sha256: Option<String>,
    pub sources: Vec<String>,
    pub shape: Option<WorkloadShape>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkloadShape {
    pub file_count: u64,
    pub logical_bytes: u64,
    pub size_p50_bytes: u64,
    pub size_p90_bytes: u64,
    pub size_max_bytes: u64,
    pub entropy_bits_per_byte: f64,
    pub entropy_sample_bytes: u64,
    pub entropy_sample_limit_bytes: u64,
    pub entropy_sample_files: u64,
    pub entropy_file_limit: u64,
    pub entropy_method: String,
}

impl CorpusMetadata {
    pub fn external(sources: &[PathBuf], logical_bytes: u64, files: u64) -> Self {
        Self {
            kind: "external".to_string(),
            profile: None,
            seed: None,
            requested_bytes: None,
            logical_bytes,
            files,
            sha256: None,
            sources: sources
                .iter()
                .map(|path| path.to_string_lossy().into_owned())
                .collect(),
            shape: None,
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("corpus metadata contains serializable values")
    }
}

#[derive(Debug)]
pub struct GeneratedCorpus {
    pub root: PathBuf,
    pub metadata: CorpusMetadata,
}

pub fn defaults(profile: CorpusProfile) -> (u64, u32) {
    match profile {
        CorpusProfile::ManySmall => (MIB, 2_000),
        CorpusProfile::FewLarge => (32 * MIB, 4),
        CorpusProfile::Mixed => (32 * MIB, 503),
        CorpusProfile::Incompressible => (32 * MIB, 1),
        CorpusProfile::HighlyCompressible => (32 * MIB, 1),
        CorpusProfile::SourceTree => (8 * MIB, 2_000),
    }
}

pub fn generate(
    scratch_dir: &Path,
    profile: CorpusProfile,
    seed: u64,
    size_override: Option<u64>,
    files_override: Option<u32>,
) -> Result<GeneratedCorpus, Error> {
    let (default_bytes, default_files) = defaults(profile);
    let requested_bytes = size_override.unwrap_or(default_bytes);
    let files = files_override.unwrap_or(default_files);
    if requested_bytes == 0 {
        return Err(Error::usage("--corpus-size must be greater than zero"));
    }
    if files == 0 {
        return Err(Error::usage("--corpus-files must be greater than zero"));
    }
    if files > MAX_FILES {
        return Err(Error::usage(format!(
            "--corpus-files {files} exceeds safety limit {MAX_FILES}"
        )));
    }
    let overhead = requested_bytes / 10 + u64::from(files) * 4096;
    let required = requested_bytes.saturating_add(overhead);
    if let Some(available) = available_space(scratch_dir) {
        ensure_free_space(required, available)?;
    }

    let root = scratch_dir.join(format!("corpus-{}", profile.as_str()));
    fs::create_dir_all(&root).map_err(|error| Error::io_path(&root, error))?;
    match profile {
        CorpusProfile::ManySmall => generate_many_small(&root, requested_bytes, files, seed)?,
        CorpusProfile::FewLarge => generate_few_large(&root, requested_bytes, files, seed)?,
        CorpusProfile::Mixed => generate_mixed(&root, requested_bytes, files, seed)?,
        CorpusProfile::Incompressible => {
            generate_uniform_files(&root, requested_bytes, files, seed, DataKind::Random)?
        }
        CorpusProfile::HighlyCompressible => {
            generate_uniform_files(&root, requested_bytes, files, seed, DataKind::Repeated)?
        }
        CorpusProfile::SourceTree => generate_source_tree(&root, requested_bytes, files, seed)?,
    }
    let (logical_bytes, actual_files, sha256) = hash_corpus(&root)?;
    debug_assert_eq!(logical_bytes, requested_bytes);
    debug_assert_eq!(actual_files, u64::from(files));
    Ok(GeneratedCorpus {
        root: root.clone(),
        metadata: CorpusMetadata {
            kind: "generated".to_string(),
            profile: Some(profile.as_str().to_string()),
            seed: Some(seed),
            requested_bytes: Some(requested_bytes),
            logical_bytes,
            files: actual_files,
            sha256: Some(sha256),
            sources: vec![format!("generated:{}", profile.as_str())],
            shape: None,
        },
    })
}

pub fn analyze_shape(walked: &crate::source::Walked) -> Result<WorkloadShape, Error> {
    let mut files = Vec::new();
    for entry in &walked.entries {
        let metadata =
            fs::symlink_metadata(&entry.src).map_err(|error| Error::io_path(&entry.src, error))?;
        if metadata.file_type().is_file() {
            files.push((entry.src.clone(), metadata.len()));
        }
    }
    files.sort_by(|left, right| left.0.cmp(&right.0));
    let mut sizes: Vec<u64> = files.iter().map(|(_, size)| *size).collect();
    sizes.sort_unstable();
    let logical_bytes = sizes.iter().copied().sum();

    let selected_files = files.len().min(ENTROPY_FILE_LIMIT);
    let mut histogram = [0u64; 256];
    let mut sampled_bytes = 0u64;
    let mut sampled_files = 0u64;
    for sample_index in 0..selected_files {
        let file_index = sample_index * files.len() / selected_files;
        let remaining_files = (selected_files - sample_index) as u64;
        let budget = (ENTROPY_SAMPLE_LIMIT - sampled_bytes).div_ceil(remaining_files);
        let (path, file_size) = &files[file_index];
        let target = (*file_size).min(budget);
        if target == 0 {
            continue;
        }
        let mut file = File::open(path).map_err(|error| Error::io_path(path, error))?;
        let mut remaining = target;
        let mut buffer = vec![0u8; 64 * 1024];
        while remaining > 0 {
            let read_size = remaining.min(buffer.len() as u64) as usize;
            let count = file
                .read(&mut buffer[..read_size])
                .map_err(|error| Error::io_path(path, error))?;
            if count == 0 {
                break;
            }
            for byte in &buffer[..count] {
                histogram[*byte as usize] += 1;
            }
            sampled_bytes += count as u64;
            remaining -= count as u64;
        }
        sampled_files += 1;
    }
    let entropy_bits_per_byte = if sampled_bytes == 0 {
        0.0
    } else {
        histogram
            .iter()
            .filter(|count| **count > 0)
            .map(|count| {
                let probability = *count as f64 / sampled_bytes as f64;
                -probability * probability.log2()
            })
            .sum()
    };
    Ok(WorkloadShape {
        file_count: files.len() as u64,
        logical_bytes,
        size_p50_bytes: nearest_rank(&sizes, 50),
        size_p90_bytes: nearest_rank(&sizes, 90),
        size_max_bytes: sizes.last().copied().unwrap_or(0),
        entropy_bits_per_byte,
        entropy_sample_bytes: sampled_bytes,
        entropy_sample_limit_bytes: ENTROPY_SAMPLE_LIMIT,
        entropy_sample_files: sampled_files,
        entropy_file_limit: ENTROPY_FILE_LIMIT as u64,
        entropy_method: "Shannon entropy of deterministic file-prefix samples".to_string(),
    })
}

fn nearest_rank(sorted: &[u64], percentile: usize) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = (percentile * sorted.len()).div_ceil(100);
    sorted[rank.saturating_sub(1)]
}

fn ensure_free_space(required: u64, available: u64) -> Result<(), Error> {
    if available < required {
        return Err(Error::usage(format!(
            "generated corpus needs approximately {} free but scratch filesystem has only {}; reduce --corpus-size or choose another scratch filesystem",
            crate::stats::fmt_bytes(required),
            crate::stats::fmt_bytes(available)
        )));
    }
    Ok(())
}

#[cfg(unix)]
fn available_space(path: &Path) -> Option<u64> {
    use std::ffi::CString;
    use std::mem::MaybeUninit;
    use std::os::unix::ffi::OsStrExt;

    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut values = MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: path is NUL-terminated and values points to writable storage.
    if unsafe { libc::statvfs(path.as_ptr(), values.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: statvfs returned success and initialized the structure.
    let values = unsafe { values.assume_init() };
    // `f_bavail` is 32-bit on macOS and 64-bit on Linux, so this widening is
    // required on one and redundant on the other. There is no spelling that is
    // clean on both: `as u64` is an unnecessary cast on Linux, and `u64::from`
    // is a useless conversion there. S11 replaced the former with the latter
    // and claimed it was portable — it was only ever checked on macOS, which is
    // the same single-platform blind spot that story was written about. The
    // allow says which platform it is for.
    #[allow(clippy::useless_conversion)]
    Some(u64::from(values.f_bavail).saturating_mul(values.f_frsize))
}

#[cfg(not(unix))]
fn available_space(_path: &Path) -> Option<u64> {
    None
}

fn distributed_size(total: u64, count: u32, index: u32) -> u64 {
    total / u64::from(count) + u64::from(index < (total % u64::from(count)) as u32)
}

fn create_parent(path: &Path) -> Result<(), Error> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| Error::io_path(parent, error))?;
    }
    Ok(())
}

fn generate_many_small(root: &Path, total: u64, files: u32, seed: u64) -> Result<(), Error> {
    for index in 0..files {
        let directory = root.join(format!("d{:03}", index / 50)).join("src");
        let path = directory.join(format!("f{index:05}.c"));
        let constant = splitmix(seed ^ u64::from(index));
        let pattern = format!(
            "/* deterministic corpus seed={seed} file={index} */\nint bench_{index}(int x) {{\n    return x + {};\n}}\n",
            constant % 100_000
        );
        write_repeated(
            &path,
            distributed_size(total, files, index),
            pattern.as_bytes(),
        )?;
    }
    Ok(())
}

fn generate_source_tree(root: &Path, total: u64, files: u32, seed: u64) -> Result<(), Error> {
    let extensions = ["rs", "c", "h", "toml", "md"];
    for index in 0..files {
        let extension = extensions[index as usize % extensions.len()];
        let path = root
            .join(format!("crate_{:03}", index / 100))
            .join("src")
            .join(format!("module_{index:05}.{extension}"));
        let value = splitmix(seed.wrapping_add(u64::from(index)));
        let pattern = match extension {
            "rs" => format!(
                "// generated source seed={seed}\npub fn value_{index}(input: u64) -> u64 {{ input.wrapping_add({value}) }}\n"
            ),
            "c" | "h" => format!(
                "/* generated source seed={seed} */\nunsigned long value_{index}(unsigned long x) {{ return x + {value}UL; }}\n"
            ),
            "toml" => format!("[module.{index}]\nseed = {seed}\nvalue = {value}\nenabled = true\n"),
            _ => format!("# Module {index}\n\nDeterministic source-tree fixture {seed}/{value}.\n"),
        };
        write_repeated(
            &path,
            distributed_size(total, files, index),
            pattern.as_bytes(),
        )?;
    }
    Ok(())
}

fn generate_uniform_files(
    root: &Path,
    total: u64,
    files: u32,
    seed: u64,
    kind: DataKind,
) -> Result<(), Error> {
    for index in 0..files {
        let path = root.join(format!("blob-{index:04}.bin"));
        let size = distributed_size(total, files, index);
        match kind {
            DataKind::Random => write_random(&path, size, seed ^ u64::from(index))?,
            DataKind::Repeated => {
                let pattern = format!(
                    "xc highly-compressible seed={seed} block={index:04}|0000000000000000|"
                );
                write_repeated(&path, size, pattern.as_bytes())?;
            }
        }
    }
    Ok(())
}

fn generate_few_large(root: &Path, total: u64, files: u32, seed: u64) -> Result<(), Error> {
    for index in 0..files {
        let path = match index % 3 {
            0 => root.join(format!("service-{index:02}.log")),
            1 => root.join(format!("records-{index:02}.bin")),
            _ => root.join(format!("events-{index:02}.jsonl")),
        };
        let size = distributed_size(total, files, index);
        if index % 3 == 1 {
            write_structured_binary(&path, size, seed ^ u64::from(index))?;
        } else {
            write_log(&path, size, seed, index)?;
        }
    }
    Ok(())
}

fn generate_mixed(root: &Path, total: u64, files: u32, seed: u64) -> Result<(), Error> {
    if files < 4 {
        return generate_few_large(root, total, files, seed);
    }
    let large_files = 3;
    let small_files = files - large_files;
    let small_bytes = total / 5;
    generate_many_small(&root.join("small"), small_bytes, small_files, seed)?;
    let large_bytes = total - small_bytes;
    for index in 0..large_files {
        let path = root.join("large").join(match index {
            0 => "application.log",
            1 => "telemetry.bin",
            _ => "noise.bin",
        });
        let size = distributed_size(large_bytes, large_files, index);
        match index {
            0 => write_log(&path, size, seed, index)?,
            1 => write_structured_binary(&path, size, seed ^ 1)?,
            _ => write_random(&path, size, seed ^ 2)?,
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum DataKind {
    Random,
    Repeated,
}

fn write_repeated(path: &Path, size: u64, pattern: &[u8]) -> Result<(), Error> {
    create_parent(path)?;
    let file = File::create(path).map_err(|error| Error::io_path(path, error))?;
    let mut writer = BufWriter::new(file);
    let mut remaining = size;
    while remaining > 0 {
        let count = remaining.min(pattern.len() as u64) as usize;
        writer
            .write_all(&pattern[..count])
            .map_err(|error| Error::io_path(path, error))?;
        remaining -= count as u64;
    }
    writer.flush().map_err(|error| Error::io_path(path, error))
}

fn write_random(path: &Path, size: u64, seed: u64) -> Result<(), Error> {
    create_parent(path)?;
    let file = File::create(path).map_err(|error| Error::io_path(path, error))?;
    let mut writer = BufWriter::new(file);
    let mut state = seed;
    let mut buffer = vec![0u8; 1024 * 1024];
    let mut remaining = size;
    while remaining > 0 {
        let count = remaining.min(buffer.len() as u64) as usize;
        for chunk in buffer[..count].chunks_mut(8) {
            state = splitmix(state);
            chunk.copy_from_slice(&state.to_le_bytes()[..chunk.len()]);
        }
        writer
            .write_all(&buffer[..count])
            .map_err(|error| Error::io_path(path, error))?;
        remaining -= count as u64;
    }
    writer.flush().map_err(|error| Error::io_path(path, error))
}

fn write_log(path: &Path, size: u64, seed: u64, stream: u32) -> Result<(), Error> {
    let pattern = format!(
        "2026-01-01T00:00:00Z level=INFO service=xc-{stream} request={} latency_ms={} status=200 message=benchmark-event\n",
        splitmix(seed ^ u64::from(stream)) % 10_000,
        splitmix(seed.wrapping_add(u64::from(stream))) % 500
    );
    write_repeated(path, size, pattern.as_bytes())
}

fn write_structured_binary(path: &Path, size: u64, seed: u64) -> Result<(), Error> {
    create_parent(path)?;
    let file = File::create(path).map_err(|error| Error::io_path(path, error))?;
    let mut writer = BufWriter::new(file);
    let mut remaining = size;
    let mut record_index = 0u64;
    while remaining > 0 {
        let entropy = splitmix(seed ^ record_index);
        let mut record = [0u8; 32];
        record[0..8].copy_from_slice(&(1_700_000_000_000u64 + record_index).to_le_bytes());
        record[8..16].copy_from_slice(&(entropy % 4096).to_le_bytes());
        record[16..24].copy_from_slice(&(record_index % 64).to_le_bytes());
        record[24..32].copy_from_slice(&(entropy % 100_000).to_le_bytes());
        let count = remaining.min(record.len() as u64) as usize;
        writer
            .write_all(&record[..count])
            .map_err(|error| Error::io_path(path, error))?;
        remaining -= count as u64;
        record_index += 1;
    }
    writer.flush().map_err(|error| Error::io_path(path, error))
}

fn splitmix(mut value: u64) -> u64 {
    value = value.wrapping_add(0x9E37_79B9_7F4A_7C15);
    value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    value ^ (value >> 31)
}

fn hash_corpus(root: &Path) -> Result<(u64, u64, String), Error> {
    let mut files = Vec::new();
    for entry in walkdir::WalkDir::new(root).sort_by_file_name() {
        let entry = entry.map_err(|error| {
            Error::Io(std::io::Error::other(format!(
                "walk generated corpus: {error}"
            )))
        })?;
        if entry.file_type().is_file() {
            files.push(entry.path().to_path_buf());
        }
    }
    files.sort();
    let mut hasher = Sha256::new();
    let mut logical_bytes = 0u64;
    for path in &files {
        let relative = path.strip_prefix(root).unwrap_or(path);
        let stable_path = relative
            .components()
            .map(|component| component.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        hasher.update(stable_path.as_bytes());
        hasher.update([0]);
        let file = File::open(path).map_err(|error| Error::io_path(path, error))?;
        let mut reader = BufReader::new(file);
        let mut buffer = vec![0u8; 1024 * 1024];
        loop {
            let count = reader
                .read(&mut buffer)
                .map_err(|error| Error::io_path(path, error))?;
            if count == 0 {
                break;
            }
            logical_bytes += count as u64;
            hasher.update(&buffer[..count]);
        }
        hasher.update([0xff]);
    }
    Ok((
        logical_bytes,
        files.len() as u64,
        format!("{:x}", hasher.finalize()),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn walk(root: &Path) -> crate::source::Walked {
        crate::source::walk(
            std::slice::from_ref(&root.to_path_buf()),
            &crate::source::WalkOptions {
                dereference: false,
                exclude: &[],
                exclude_from: &[],
                allow_partial: false,
                junk: false,
            },
        )
        .unwrap()
    }

    #[test]
    fn same_seed_produces_byte_identical_corpora() {
        for profile in [
            CorpusProfile::ManySmall,
            CorpusProfile::FewLarge,
            CorpusProfile::Mixed,
            CorpusProfile::Incompressible,
            CorpusProfile::HighlyCompressible,
            CorpusProfile::SourceTree,
        ] {
            let left_dir = tempfile::tempdir().unwrap();
            let right_dir = tempfile::tempdir().unwrap();
            let left = generate(left_dir.path(), profile, 42, Some(64 * 1024), Some(8)).unwrap();
            let right = generate(right_dir.path(), profile, 42, Some(64 * 1024), Some(8)).unwrap();
            assert_eq!(left.metadata.sha256, right.metadata.sha256, "{profile:?}");
            assert_eq!(left.metadata.logical_bytes, 64 * 1024);
            assert_eq!(left.metadata.files, 8);
        }
    }

    #[test]
    fn different_seeds_change_generated_bytes() {
        let left_dir = tempfile::tempdir().unwrap();
        let right_dir = tempfile::tempdir().unwrap();
        let left = generate(
            left_dir.path(),
            CorpusProfile::Incompressible,
            1,
            Some(4096),
            Some(1),
        )
        .unwrap();
        let right = generate(
            right_dir.path(),
            CorpusProfile::Incompressible,
            2,
            Some(4096),
            Some(1),
        )
        .unwrap();
        assert_ne!(left.metadata.sha256, right.metadata.sha256);
    }

    #[test]
    fn insufficient_space_is_refused_before_generation() {
        let error = ensure_free_space(1024, 512).unwrap_err();
        assert!(error.to_string().contains("free"));
        assert!(error.to_string().contains("--corpus-size"));
    }

    #[test]
    fn workload_shape_reports_nearest_rank_sizes_and_zero_entropy() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("shape");
        fs::create_dir(&root).unwrap();
        for (index, size) in [0, 10, 20, 30, 40].into_iter().enumerate() {
            fs::write(root.join(format!("{index}.bin")), vec![0u8; size]).unwrap();
        }

        let shape = analyze_shape(&walk(&root)).unwrap();

        assert_eq!(shape.file_count, 5);
        assert_eq!(shape.logical_bytes, 100);
        assert_eq!(shape.size_p50_bytes, 20);
        assert_eq!(shape.size_p90_bytes, 40);
        assert_eq!(shape.size_max_bytes, 40);
        assert_eq!(shape.entropy_bits_per_byte, 0.0);
        assert_eq!(shape.entropy_sample_bytes, 100);
        assert_eq!(shape.entropy_sample_limit_bytes, MIB);
    }

    #[test]
    fn entropy_estimate_reaches_eight_bits_for_uniform_bytes_and_is_bounded() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("entropy");
        fs::create_dir(&root).unwrap();
        let uniform: Vec<u8> = (0u8..=255).cycle().take(2 * MIB as usize).collect();
        fs::write(root.join("uniform.bin"), uniform).unwrap();

        let shape = analyze_shape(&walk(&root)).unwrap();

        assert!((shape.entropy_bits_per_byte - 8.0).abs() < 0.000_001);
        assert_eq!(shape.entropy_sample_bytes, MIB);
        assert_eq!(shape.entropy_sample_files, 1);
        assert_eq!(shape.entropy_file_limit, 128);
    }
}

use crate::error::Error;
use crate::source::Walked;
use crate::stats;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Tool {
    Zstd,
    TarZstd,
    SevenZ,
    Xz,
}

impl Tool {
    fn parse(value: &str) -> Result<Self, Error> {
        match value.trim().to_ascii_lowercase().as_str() {
            "zstd" => Ok(Self::Zstd),
            "tar+zstd" => Ok(Self::TarZstd),
            "7zz" => Ok(Self::SevenZ),
            "xz" => Ok(Self::Xz),
            other => Err(Error::usage(format!(
                "--compare tool '{other}' invalid; use zstd,tar+zstd,7zz,xz"
            ))),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Zstd => "zstd",
            Self::TarZstd => "tar+zstd",
            Self::SevenZ => "7zz",
            Self::Xz => "xz",
        }
    }
}

#[derive(Debug, Clone)]
pub struct CompareOptions<'a> {
    pub requested: &'a str,
    pub sources: &'a [PathBuf],
    pub walked: &'a Walked,
    pub scratch_dir: &'a Path,
    pub input_bytes: u64,
    pub level: i32,
    pub threads: u32,
    pub long: Option<u32>,
    pub ultra: bool,
    pub reps: u32,
    pub warmup: u32,
    pub linked_zstd_version: &'a str,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExternalSample {
    pub rep: u32,
    pub warmup: bool,
    pub wall_ms: f64,
    pub user_ms: f64,
    pub sys_ms: f64,
    pub cpu: f64,
    pub peak_rss: u64,
    pub input_bytes: u64,
    pub archive_bytes: u64,
    pub ratio: f64,
    pub compress_mib_per_s: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExternalResult {
    pub tool: String,
    pub codec: String,
    pub comparison_kind: String,
    pub input_form: String,
    pub version: String,
    pub command: String,
    pub accounting: String,
    pub level: i32,
    pub threads: u32,
    pub reps_requested: u32,
    pub reps_actual: u32,
    pub warmup_requested: u32,
    pub wall_median_ms: f64,
    pub ratio: f64,
    pub compress_mib_per_s: f64,
    pub peak_rss: u64,
    pub samples: Vec<ExternalSample>,
}

impl ExternalResult {
    pub fn measured_samples(&self) -> impl Iterator<Item = &ExternalSample> {
        self.samples.iter().filter(|sample| !sample.warmup)
    }
}

#[derive(Debug, Clone)]
struct Spec {
    tool: Tool,
    version: String,
    comparison_kind: String,
    input_form: String,
    command: String,
    output: PathBuf,
}

pub fn benchmark(options: &CompareOptions<'_>) -> Result<Vec<ExternalResult>, Error> {
    let tools = parse_tools(options.requested)?;
    validate_levels(&tools, options.level)?;

    // Resolve every executable and exact version before preparing or timing a
    // single comparison. A partial matrix is more misleading than no matrix.
    let zstd_version = tools
        .iter()
        .any(|tool| matches!(tool, Tool::Zstd | Tool::TarZstd))
        .then(|| exact_version("zstd", &["--version"]))
        .transpose()?;
    let tar_version = tools
        .contains(&Tool::TarZstd)
        .then(|| exact_version("tar", &["--version"]))
        .transpose()?;
    let seven_z_version = tools
        .contains(&Tool::SevenZ)
        .then(|| exact_version("7zz", &[]))
        .transpose()?;
    let xz_version = tools
        .contains(&Tool::Xz)
        .then(|| exact_version("xz", &["--version"]))
        .transpose()?;

    let needs_prepared = tools
        .iter()
        .any(|tool| matches!(tool, Tool::Zstd | Tool::Xz));
    let prepared = if needs_prepared {
        let path = options.scratch_dir.join("external-input.tar");
        prepare_canonical_tar(options.walked, &path)?;
        Some(path)
    } else {
        None
    };
    let command_sources = CommandSources::new(options.sources);
    let zstd_same = zstd_version
        .as_deref()
        .is_some_and(|version| version.contains(options.linked_zstd_version));

    let mut specs = Vec::new();
    for tool in tools {
        let output = options.scratch_dir.join(format!(
            "external-{}.archive",
            tool.name().replace('+', "-")
        ));
        let (version, comparison_kind, input_form, command) = match tool {
            Tool::Zstd => {
                let input = prepared.as_ref().expect("prepared input exists");
                let args = zstd_args(options, Some(input), &output);
                (
                    zstd_version.clone().unwrap(),
                    if zstd_same {
                        "tool-overhead:same-libzstd"
                    } else {
                        "tool-overhead:libzstd-version-mismatch"
                    }
                    .to_string(),
                    "codec-only:canonical-tar-prepared-outside-timing".to_string(),
                    display_command("zstd", &args, None),
                )
            }
            Tool::TarZstd => {
                let tar_args = tar_args(&command_sources);
                let zstd_args = zstd_args(options, None, &output);
                let command = format!(
                    "{} | {}",
                    display_command("tar", &tar_args, command_sources.cwd.as_deref()),
                    display_command("zstd", &zstd_args, None)
                );
                (
                    format!(
                        "{}; {}",
                        tar_version.clone().unwrap(),
                        zstd_version.clone().unwrap()
                    ),
                    if zstd_same {
                        "full-pipeline-tool-overhead:same-libzstd"
                    } else {
                        "full-pipeline-tool-overhead:libzstd-version-mismatch"
                    }
                    .to_string(),
                    "full-pipeline:source-corpus".to_string(),
                    command,
                )
            }
            Tool::SevenZ => {
                let args = seven_z_args(options, &command_sources, &output);
                (
                    seven_z_version.clone().unwrap(),
                    "codec-difference:7z-lzma2".to_string(),
                    "full-pipeline:source-corpus".to_string(),
                    display_command("7zz", &args, command_sources.cwd.as_deref()),
                )
            }
            Tool::Xz => {
                let input = prepared.as_ref().expect("prepared input exists");
                let args = xz_args(options, input);
                (
                    xz_version.clone().unwrap(),
                    "codec-difference:xz-lzma2".to_string(),
                    "codec-only:canonical-tar-prepared-outside-timing".to_string(),
                    format!(
                        "{} > {}",
                        display_command("xz", &args, None),
                        shell_quote(output.as_os_str())
                    ),
                )
            }
        };
        specs.push(Spec {
            tool,
            version,
            comparison_kind,
            input_form,
            command,
            output,
        });
    }

    for spec in &specs {
        eprintln!(
            "compare {}: {} [{}]",
            spec.tool.name(),
            spec.command,
            spec.comparison_kind
        );
        eprintln!("compare {} version: {}", spec.tool.name(), spec.version);
    }

    let mut results = Vec::new();
    for spec in specs {
        let mut samples = Vec::new();
        for rep in 0..options.warmup {
            samples.push(run_one(&spec, options, &command_sources, true, rep + 1)?);
        }
        for rep in 0..options.reps {
            samples.push(run_one(&spec, options, &command_sources, false, rep + 1)?);
        }
        let measured: Vec<_> = samples.iter().filter(|sample| !sample.warmup).collect();
        let walls: Vec<_> = measured
            .iter()
            .map(|sample| std::time::Duration::from_secs_f64(sample.wall_ms / 1000.0))
            .collect();
        let speeds: Vec<_> = measured
            .iter()
            .map(|sample| sample.compress_mib_per_s)
            .collect();
        let ratios: Vec<_> = measured.iter().map(|sample| sample.ratio).collect();
        let rss: Vec<_> = measured.iter().map(|sample| sample.peak_rss).collect();
        results.push(ExternalResult {
            tool: spec.tool.name().to_string(),
            codec: match spec.tool {
                Tool::Zstd | Tool::TarZstd => "zstd",
                Tool::SevenZ => "7z/lzma2",
                Tool::Xz => "xz/lzma2",
            }
            .to_string(),
            comparison_kind: spec.comparison_kind,
            input_form: spec.input_form,
            version: spec.version,
            command: spec.command,
            accounting: "RUSAGE_CHILDREN (user/sys CPU); monotonic Instant (wall)".to_string(),
            level: options.level,
            threads: options.threads,
            reps_requested: options.reps,
            reps_actual: measured.len() as u32,
            warmup_requested: options.warmup,
            wall_median_ms: stats::summary_duration(&walls)
                .map(|summary| summary.median.as_secs_f64() * 1000.0)
                .unwrap_or(0.0),
            ratio: stats::summary_f64(&ratios)
                .map(|summary| summary.median)
                .unwrap_or(0.0),
            compress_mib_per_s: stats::summary_f64(&speeds)
                .map(|summary| summary.median)
                .unwrap_or(0.0),
            peak_rss: stats::summary_u64(&rss)
                .map(|summary| summary.median)
                .unwrap_or(0),
            samples,
        });
    }
    Ok(results)
}

/// Validate the complete requested matrix before xc starts any timed work.
/// `benchmark` repeats these probes so the versions stored beside the results
/// are the versions of the executables that were actually invoked.
pub fn preflight(requested: &str, level: i32) -> Result<(), Error> {
    let tools = parse_tools(requested)?;
    validate_levels(&tools, level)?;
    if tools
        .iter()
        .any(|tool| matches!(tool, Tool::Zstd | Tool::TarZstd))
    {
        exact_version("zstd", &["--version"])?;
    }
    if tools.contains(&Tool::TarZstd) {
        exact_version("tar", &["--version"])?;
    }
    if tools.contains(&Tool::SevenZ) {
        exact_version("7zz", &[])?;
    }
    if tools.contains(&Tool::Xz) {
        exact_version("xz", &["--version"])?;
    }
    Ok(())
}

fn parse_tools(value: &str) -> Result<Vec<Tool>, Error> {
    let mut tools = BTreeSet::new();
    for item in value.split(',') {
        if item.trim().is_empty() {
            return Err(Error::usage("--compare contains an empty tool name"));
        }
        tools.insert(Tool::parse(item)?);
    }
    if tools.is_empty() {
        return Err(Error::usage("--compare requires at least one tool"));
    }
    Ok(tools.into_iter().collect())
}

fn validate_levels(tools: &[Tool], level: i32) -> Result<(), Error> {
    for tool in tools {
        match tool {
            Tool::Xz | Tool::SevenZ if !(0..=9).contains(&level) => {
                return Err(Error::usage(format!(
                    "--compare {} cannot represent level {level}; use a level in 0..=9 instead of silently clamping",
                    tool.name()
                )));
            }
            Tool::Zstd | Tool::TarZstd if !(-99..=22).contains(&level) => {
                return Err(Error::usage(format!(
                    "--compare {} cannot represent zstd level {level}",
                    tool.name()
                )));
            }
            _ => {}
        }
    }
    Ok(())
}

fn exact_version(program: &str, args: &[&str]) -> Result<String, Error> {
    let output = Command::new(program).args(args).output().map_err(|error| {
        Error::usage(format!(
            "--compare requires external binary '{program}', but it could not be executed: {error}"
        ))
    })?;
    if !output.status.success() {
        return Err(Error::usage(format!(
            "--compare could not determine exact version of '{program}' (exit {})",
            output.status
        )));
    }
    let mut version = String::from_utf8_lossy(&output.stdout).into_owned();
    if !output.stderr.is_empty() {
        if !version.is_empty() && !version.ends_with('\n') {
            version.push('\n');
        }
        version.push_str(&String::from_utf8_lossy(&output.stderr));
    }
    let version = version.trim();
    if version.is_empty() {
        return Err(Error::usage(format!(
            "--compare '{program}' returned no version text; refusing to guess"
        )));
    }
    let identifying_lines = if program == "xz" { 2 } else { 1 };
    Ok(version
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(identifying_lines)
        .collect::<Vec<_>>()
        .join("; "))
}

fn prepare_canonical_tar(walked: &Walked, destination: &Path) -> Result<(), Error> {
    let file = File::create(destination).map_err(|error| Error::io_path(destination, error))?;
    let mut builder = tar::Builder::new(file);
    for entry in &walked.entries {
        let metadata =
            fs::symlink_metadata(&entry.src).map_err(|error| Error::io_path(&entry.src, error))?;
        if metadata.file_type().is_dir() {
            builder
                .append_dir(&entry.name, &entry.src)
                .map_err(|error| Error::io_path(&entry.src, error))?;
        } else {
            builder
                .append_path_with_name(&entry.src, &entry.name)
                .map_err(|error| Error::io_path(&entry.src, error))?;
        }
    }
    builder
        .finish()
        .map_err(|error| Error::io_path(destination, error))
}

#[derive(Debug)]
struct CommandSources {
    cwd: Option<PathBuf>,
    args: Vec<OsString>,
}

impl CommandSources {
    fn new(sources: &[PathBuf]) -> Self {
        let shared_parent = sources
            .first()
            .and_then(|source| source.parent())
            .filter(|parent| {
                sources
                    .iter()
                    .all(|source| source.parent() == Some(*parent))
            });
        if let Some(parent) = shared_parent {
            let args = sources
                .iter()
                .filter_map(|source| source.file_name().map(OsString::from))
                .collect();
            Self {
                cwd: Some(parent.to_path_buf()),
                args,
            }
        } else {
            Self {
                cwd: None,
                args: sources
                    .iter()
                    .map(|source| source.as_os_str().to_os_string())
                    .collect(),
            }
        }
    }
}

fn zstd_level_args(level: i32, ultra: bool) -> Vec<OsString> {
    let mut args = Vec::new();
    if level < 0 {
        args.push(format!("--fast={}", level.unsigned_abs()).into());
    } else {
        if level > 19 || ultra {
            args.push("--ultra".into());
        }
        args.push(format!("-{level}").into());
    }
    args
}

fn zstd_args(
    options: &CompareOptions<'_>,
    input: Option<&PathBuf>,
    output: &Path,
) -> Vec<OsString> {
    let mut args = vec![OsString::from("-q"), OsString::from("-f")];
    args.extend(zstd_level_args(options.level, options.ultra));
    args.push(format!("-T{}", options.threads).into());
    if let Some(window) = options.long {
        args.push(format!("--long={window}").into());
    }
    args.push("-o".into());
    args.push(output.as_os_str().to_os_string());
    args.push(
        input
            .map(|path| path.as_os_str().to_os_string())
            .unwrap_or_else(|| OsString::from("-")),
    );
    args
}

fn xz_args(options: &CompareOptions<'_>, input: &Path) -> Vec<OsString> {
    vec![
        OsString::from("-c"),
        format!("-{}", options.level).into(),
        format!("-T{}", options.threads).into(),
        input.as_os_str().to_os_string(),
    ]
}

fn tar_args(sources: &CommandSources) -> Vec<OsString> {
    let mut args = vec![OsString::from("-cf"), OsString::from("-")];
    args.extend(sources.args.iter().cloned());
    args
}

fn seven_z_args(
    options: &CompareOptions<'_>,
    sources: &CommandSources,
    output: &Path,
) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("a"),
        OsString::from("-t7z"),
        format!("-mx={}", options.level).into(),
        if options.threads == 0 {
            OsString::from("-mmt=on")
        } else {
            format!("-mmt={}", options.threads).into()
        },
        OsString::from("-bd"),
        OsString::from("-bso0"),
        OsString::from("-bsp0"),
        OsString::from("-y"),
        output.as_os_str().to_os_string(),
    ];
    args.extend(sources.args.iter().cloned());
    args
}

fn run_one(
    spec: &Spec,
    options: &CompareOptions<'_>,
    sources: &CommandSources,
    warmup: bool,
    rep: u32,
) -> Result<ExternalSample, Error> {
    if spec.output.exists() {
        fs::remove_file(&spec.output).map_err(|error| Error::io_path(&spec.output, error))?;
    }
    let stats = match spec.tool {
        Tool::Zstd => {
            let input = options.scratch_dir.join("external-input.tar");
            let args = zstd_args(options, Some(&input), &spec.output);
            run_command("zstd", &args, None, None)?
        }
        Tool::TarZstd => run_tar_zstd(options, sources, &spec.output)?,
        Tool::SevenZ => {
            let args = seven_z_args(options, sources, &spec.output);
            run_command("7zz", &args, sources.cwd.as_deref(), None)?
        }
        Tool::Xz => {
            let input = options.scratch_dir.join("external-input.tar");
            let args = xz_args(options, &input);
            let output =
                File::create(&spec.output).map_err(|error| Error::io_path(&spec.output, error))?;
            run_command("xz", &args, None, Some(output))?
        }
    };
    let archive_bytes = fs::metadata(&spec.output)
        .map_err(|error| Error::io_path(&spec.output, error))?
        .len();
    let ratio = if archive_bytes == 0 {
        0.0
    } else {
        options.input_bytes as f64 / archive_bytes as f64
    };
    let speed = if stats.wall.is_zero() {
        0.0
    } else {
        options.input_bytes as f64 / stats.wall.as_secs_f64() / (1024.0 * 1024.0)
    };
    eprintln!(
        "compare {} {} {rep}: wall {} ratio {} speed {:.1} MiB/s",
        spec.tool.name(),
        if warmup { "warmup" } else { "rep" },
        stats::fmt_duration(stats.wall).trim(),
        stats::fmt_ratio(ratio),
        speed
    );
    Ok(ExternalSample {
        rep,
        warmup,
        wall_ms: stats.wall.as_secs_f64() * 1000.0,
        user_ms: stats.user.as_secs_f64() * 1000.0,
        sys_ms: stats.sys.as_secs_f64() * 1000.0,
        cpu: stats.efficiency,
        peak_rss: stats.peak_rss,
        input_bytes: options.input_bytes,
        archive_bytes,
        ratio,
        compress_mib_per_s: speed,
    })
}

fn run_command(
    program: &str,
    args: &[OsString],
    cwd: Option<&Path>,
    stdout: Option<File>,
) -> Result<stats::Stats, Error> {
    let snapshot = stats::ChildSnapshot::capture();
    let mut command = Command::new(program);
    command.args(args).stderr(Stdio::piped());
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    if let Some(stdout) = stdout {
        command.stdout(Stdio::from(stdout));
    } else {
        command.stdout(Stdio::null());
    }
    let output = command.output().map_err(|error| {
        Error::usage(format!("failed to execute external '{program}': {error}"))
    })?;
    let stats = snapshot.elapsed();
    if !output.status.success() {
        return Err(Error::usage(format!(
            "external '{program}' failed with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(stats)
}

fn run_tar_zstd(
    options: &CompareOptions<'_>,
    sources: &CommandSources,
    output: &Path,
) -> Result<stats::Stats, Error> {
    let snapshot = stats::ChildSnapshot::capture();
    let mut tar_command = Command::new("tar");
    tar_command
        .args(tar_args(sources))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(cwd) = &sources.cwd {
        tar_command.current_dir(cwd);
    }
    let mut tar = tar_command
        .spawn()
        .map_err(|error| Error::usage(format!("failed to execute external 'tar': {error}")))?;
    let tar_stdout = tar
        .stdout
        .take()
        .ok_or_else(|| Error::usage("external tar stdout pipe unavailable"))?;
    let zstd_args = zstd_args(options, None, output);
    let zstd = Command::new("zstd")
        .args(&zstd_args)
        .stdin(Stdio::from(tar_stdout))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| Error::usage(format!("failed to execute external 'zstd': {error}")))?;
    let zstd_output = zstd.wait_with_output().map_err(Error::Io)?;
    let tar_output = tar.wait_with_output().map_err(Error::Io)?;
    let stats = snapshot.elapsed();
    if !tar_output.status.success() {
        return Err(Error::usage(format!(
            "external tar failed with {}: {}",
            tar_output.status,
            String::from_utf8_lossy(&tar_output.stderr).trim()
        )));
    }
    if !zstd_output.status.success() {
        return Err(Error::usage(format!(
            "external zstd failed with {}: {}",
            zstd_output.status,
            String::from_utf8_lossy(&zstd_output.stderr).trim()
        )));
    }
    Ok(stats)
}

fn display_command(program: &str, args: &[OsString], cwd: Option<&Path>) -> String {
    let command = std::iter::once(OsStr::new(program))
        .chain(args.iter().map(OsString::as_os_str))
        .map(shell_quote)
        .collect::<Vec<_>>()
        .join(" ");
    if let Some(cwd) = cwd {
        format!("cd {} && {command}", shell_quote(cwd.as_os_str()))
    } else {
        command
    }
}

fn shell_quote(value: &OsStr) -> String {
    let value = value.to_string_lossy();
    if value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"_+-./=:".contains(&byte))
    {
        value.into_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compare_list_is_strict_and_deduplicated() {
        assert_eq!(
            parse_tools("xz,zstd,xz").unwrap(),
            vec![Tool::Zstd, Tool::Xz]
        );
        assert!(parse_tools("zstd,").is_err());
        assert!(parse_tools("zip").is_err());
    }

    #[test]
    fn incompatible_levels_are_refused_not_clamped() {
        let error = validate_levels(&[Tool::Xz], 19).unwrap_err();
        assert!(error.to_string().contains("instead of silently clamping"));
    }

    #[test]
    fn command_display_quotes_unsafe_arguments() {
        let command = display_command(
            "tool",
            &[OsString::from("safe"), OsString::from("two words")],
            Some(Path::new("/tmp/a path")),
        );
        assert_eq!(command, "cd '/tmp/a path' && tool safe 'two words'");
    }
}

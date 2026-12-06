use clap::{Parser, Subcommand, ValueEnum};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use xc_core::archive::{self, Format as ArchiveFormat};
use xc_core::cancel::CancelToken;
use xc_core::codec::Filter;
use xc_core::entry::{Extractor, Kind, Restore, unchanged_file, write_name};
use xc_core::error::Context;
use xc_core::tarball;
use xc_core::{Error, ErrorKind, Result};

mod progress;
mod stdout;

use progress::Mode;

#[derive(Parser)]
#[command(
    name = "xc",
    version,
    about = "Archive files with live compression progress",
    after_help = "Examples:
  xc create backup.tar.zst project/
  xc extract backup.tar.zst -C restored/
  xc create - --format tar.gz project/ | xc list -
  xc compress input.log output.log.xz"
)]
struct Cli {
    #[arg(long, value_enum, default_value = "auto", global = true)]
    progress: Mode,
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Create an archive from one or more files or directories.
    Create {
        /// Archive path, or - for stdout.
        archive: PathBuf,
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// Override the output filename's format.
        #[arg(short, long, value_enum)]
        format: Option<Format>,
        /// Override the format's default compression level.
        #[arg(long)]
        level: Option<u32>,
        #[arg(long)]
        overwrite: bool,
    },
    /// List entries in an archive, detecting the format from its contents.
    List { archive: PathBuf },
    /// Extract into a directory without replacing files by default.
    Extract {
        archive: PathBuf,
        #[arg(short = 'C', long, default_value = ".")]
        directory: PathBuf,
        #[arg(long)]
        overwrite: bool,
        #[arg(long, default_value_t = 0)]
        strip_components: usize,
    },
    /// Compress one byte stream without wrapping it in a tar archive.
    Compress {
        input: PathBuf,
        output: PathBuf,
        #[arg(short, long, value_enum)]
        format: Option<RawFormat>,
        #[arg(long)]
        level: Option<u32>,
        #[arg(long)]
        overwrite: bool,
    },
    /// Decompress one raw stream, detecting the codec from its contents.
    Decompress {
        input: PathBuf,
        output: PathBuf,
        #[arg(long)]
        overwrite: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Format {
    Tar,
    #[value(name = "tar.gz", alias = "tgz")]
    TarGz,
    #[value(name = "tar.bz2", alias = "tbz2")]
    TarBz2,
    /// Experimental bzip3-compressed tar (requires the experimental-bzip3 feature).
    #[value(name = "tar.bz3", alias = "tbz3")]
    TarBz3,
    #[value(name = "tar.xz", alias = "txz")]
    TarXz,
    #[value(name = "tar.zst", alias = "tzst")]
    TarZst,
    Zip,
    #[value(name = "7z")]
    SevenZip,
    Rar,
}

#[derive(Clone, Copy, ValueEnum)]
enum RawFormat {
    #[value(name = "gz", alias = "gzip")]
    Gzip,
    #[value(name = "bz2", alias = "bzip2")]
    Bzip2,
    /// Experimental bzip3 stream (requires the experimental-bzip3 feature).
    #[value(name = "bz3", alias = "bzip3")]
    Bzip3,
    Xz,
    #[value(name = "zst", alias = "zstd")]
    Zstd,
}

impl From<RawFormat> for Filter {
    fn from(format: RawFormat) -> Self {
        match format {
            RawFormat::Gzip => Self::Gzip,
            RawFormat::Bzip2 => Self::Bzip2,
            RawFormat::Bzip3 => Self::Bzip3,
            RawFormat::Xz => Self::Xz,
            RawFormat::Zstd => Self::Zstd,
        }
    }
}

impl From<Format> for ArchiveFormat {
    fn from(format: Format) -> Self {
        match format {
            Format::Tar => Self::Tar(Filter::None),
            Format::TarGz => Self::Tar(Filter::Gzip),
            Format::TarBz2 => Self::Tar(Filter::Bzip2),
            Format::TarBz3 => Self::Tar(Filter::Bzip3),
            Format::TarXz => Self::Tar(Filter::Xz),
            Format::TarZst => Self::Tar(Filter::Zstd),
            Format::Zip => Self::Zip,
            Format::SevenZip => Self::SevenZip,
            Format::Rar => Self::Rar,
        }
    }
}

fn main() {
    let cli = Cli::parse();
    let job = CancelToken::new();
    let result = stdout::install_interrupt_handler(&job)
        .and_then(|()| xc_core::cancel::scope(&job, || run(cli)));
    if let Err(error) = result {
        if stdout::is_stdout_closed(&error) {
            // The reader of stdout went away (`xc list archive | head`).
            // Rust ignores SIGPIPE, so end the way tar and other filters
            // do: quietly, with the pipeline's signal as the status.
            // SAFETY: SIGPIPE is a valid signal and SIG_DFL is its default handler.
            unsafe {
                libc::signal(libc::SIGPIPE, libc::SIG_DFL);
                libc::raise(libc::SIGPIPE);
            }
            std::process::exit(128 + libc::SIGPIPE);
        }
        eprintln!("xc: {error:#}");
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Action::Create {
            archive,
            paths,
            format,
            level,
            overwrite,
        } => {
            let format = format
                .map(ArchiveFormat::from)
                .or_else(|| ArchiveFormat::from_path(&archive))
                .ok_or_else(|| {
                    Error::invalid_request(
                        "unknown archive suffix; specify --format or use xc compress for a raw stream",
                    )
                })?;
            let progress = progress::terminal(cli.progress);
            let roots = tarball::source_roots(paths)?;
            stdout::with_sink(&archive, |sink| {
                format.create(sink, level, roots, overwrite, &progress)
            })?;
        }
        Action::List { archive } => {
            let mut out = stdout::stdout();
            archive::visit(&archive, |entry, _| {
                write_name(&mut out, &entry.path, matches!(entry.kind, Kind::Directory))?;
                Ok(())
            })?;
        }
        Action::Extract {
            archive,
            directory,
            overwrite,
            strip_components,
        } => {
            fs::create_dir_all(&directory)?;
            let mut extractor = Extractor::new(&directory, overwrite, false, strip_components)?;
            archive::visit(&archive, |entry, data| {
                extractor.entry_with(entry, data, Restore::default())
            })?;
            extractor.finish()?;
        }
        Action::Compress {
            input,
            output,
            format,
            level,
            overwrite,
        } => {
            let filter = format
                .map(Filter::from)
                .or_else(|| Filter::from_suffix(&output))
                .ok_or_else(|| {
                    Error::invalid_request("unknown compression suffix; specify --format")
                })?;
            let progress = progress::terminal(cli.progress);
            let mut file = if input == Path::new("-") {
                None
            } else {
                Some(File::open(&input).with_context(|| format!("opening {}", input.display()))?)
            };
            let original = file
                .as_ref()
                .map(File::metadata)
                .transpose()?
                .filter(fs::Metadata::is_file);
            let total = original.as_ref().map(fs::Metadata::len);
            progress.start(total);
            progress.file(
                if input == Path::new("-") {
                    Path::new("stdin")
                } else {
                    &input
                },
                total,
            );
            stdout::with_sink(&output, |sink| {
                xc_core::write_output(sink, overwrite, |writer| {
                    filter.encode(
                        progress.writer(writer),
                        level,
                        |writer| {
                            match (file.as_mut(), original.as_ref()) {
                                (Some(file), Some(meta)) => {
                                    let size = meta.len();
                                    let copied = xc_core::copy(
                                        &mut progress.reader((&mut *file).take(size)),
                                        writer,
                                    )?;
                                    if copied != size || !unchanged_file(meta, &file.metadata()?) {
                                        return Err(Error::source_changed(
                                            "input changed while compressing",
                                        ));
                                    }
                                }
                                (Some(file), None) => {
                                    xc_core::copy(&mut progress.reader(file), writer)?;
                                }
                                (None, _) => {
                                    xc_core::copy(
                                        &mut progress.reader(io::stdin().lock()),
                                        writer,
                                    )?;
                                }
                            }
                            progress.file_done();
                            Ok(())
                        },
                        || progress.phase(xc_core::progress::Phase::FinishingCompression),
                    )
                })
            })?;
            progress.finish();
        }
        Action::Decompress {
            input,
            output,
            overwrite,
        } => {
            let (prefix, reader) = xc_core::probe(xc_core::open_input(&input)?)?;
            let filter = Filter::detect(&prefix);
            if filter == Filter::None {
                return Err(Error::new(
                    ErrorKind::NotAnArchive,
                    "unrecognized compression stream",
                ));
            }
            let mut reader = filter.reader(reader)?;
            stdout::with_sink(&output, |sink| {
                xc_core::write_output(sink, overwrite, |writer| {
                    xc_core::copy(&mut reader, writer)?;
                    Ok(())
                })
            })?;
        }
    }
    Ok(())
}

/// Every error the `xc` commands can report, pinned to its kind (backlog
/// API-5). A GUI shows a dialog per kind, so changing one is an API change.
#[cfg(test)]
mod error_kinds {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct Case {
        name: &'static str,
        args: Vec<String>,
        code: &'static str,
        message: &'static str,
    }

    fn tar_with(name: &[u8], kind: tar::EntryType, link: &[u8]) -> Vec<u8> {
        let mut header = tar::Header::new_old();
        header.as_old_mut().name[..name.len()].copy_from_slice(name);
        header.as_old_mut().linkname[..link.len()].copy_from_slice(link);
        header.set_entry_type(kind);
        header.set_mode(0o644);
        header.set_size(0);
        header.set_cksum();
        let mut bytes = header.as_bytes().to_vec();
        bytes.resize(512 * 4, 0);
        bytes
    }

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        Filter::Gzip
            .encode(&mut out, None, |w| Ok(w.write_all(data)?), || {})
            .unwrap();
        out
    }

    fn cases(dir: &Path) -> Vec<Case> {
        let p = |name: &str| dir.join(name).display().to_string();
        let src = p("src");
        fs::create_dir_all(dir.join("src/sub")).unwrap();
        fs::write(dir.join("src/a.txt"), vec![b'a'; 50_000]).unwrap();
        fs::write(dir.join("exists.tar"), b"old").unwrap();
        fs::write(dir.join("empty"), b"").unwrap();
        fs::write(dir.join("text"), b"just some text\n").unwrap();
        fs::write(dir.join("plain"), vec![b'x'; 2000]).unwrap();
        fs::write(dir.join("exists.gz"), b"old").unwrap();
        let tgz = gzip(&tar_with(b"file", tar::EntryType::Regular, b""));
        fs::write(dir.join("short.tar.gz"), &tgz[..tgz.len() / 2]).unwrap();
        let gz = gzip(&vec![b'z'; 100_000]);
        fs::write(dir.join("short.gz"), &gz[..gz.len() / 2]).unwrap();
        let mut bad_gz = gz.clone();
        let middle = bad_gz.len() / 2;
        bad_gz[middle..middle + 16].fill(0x5a);
        fs::write(dir.join("bad.gz"), &bad_gz).unwrap();
        fs::write(
            dir.join("escape.tar"),
            tar_with(b"../evil", tar::EntryType::Regular, b""),
        )
        .unwrap();
        fs::write(
            dir.join("symlink.tar"),
            tar_with(b"link", tar::EntryType::Symlink, b"../../outside"),
        )
        .unwrap();
        let unreadable = dir.join("unreadable.tar");
        fs::write(&unreadable, tar_with(b"file", tar::EntryType::Regular, b"")).unwrap();
        fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).unwrap();
        fs::create_dir_all(dir.join("into")).unwrap();
        fs::write(dir.join("into/file"), b"mine").unwrap();
        fs::write(
            dir.join("file.tar"),
            tar_with(b"file", tar::EntryType::Regular, b""),
        )
        .unwrap();

        let case = |name, args: &[&str], code, message| Case {
            name,
            args: args.iter().map(|arg| arg.to_string()).collect(),
            code,
            message,
        };
        let mut cases = vec![
            case(
                "create: unknown suffix",
                &["create", &p("out.foo"), &src],
                "invalid_request",
                "unknown archive suffix",
            ),
            case(
                "create: destination exists",
                &["create", &p("exists.tar"), &src],
                "conflict",
                "already exists (use --overwrite to replace it)",
            ),
            case(
                "create: missing input",
                &["create", &p("out.tar"), &p("missing")],
                "io",
                "No such file or directory",
            ),
            case(
                "create: input with a parent component",
                &["create", &p("out.tar"), &format!("{src}/../src")],
                "invalid_request",
                "with a parent component",
            ),
            case(
                "create: tar.gz level out of range",
                &["create", &p("out.tar.gz"), &src, "--level", "10"],
                "invalid_request",
                "invalid compression level 10",
            ),
            case(
                "list: missing archive",
                &["list", &p("missing.tar")],
                "io",
                "No such file or directory",
            ),
            case(
                "list: empty file",
                &["list", &p("empty")],
                "not_an_archive",
                "empty archive input",
            ),
            case(
                "list: text file",
                &["list", &p("text")],
                "not_an_archive",
                "",
            ),
            case(
                "list: truncated tar.gz",
                &["list", &p("short.tar.gz")],
                "truncated",
                "",
            ),
            case(
                "extract: member escapes the destination",
                &["extract", &p("escape.tar"), "-C", &p("out1")],
                "unsafe_path",
                "refusing unsafe archive path ../evil",
            ),
            case(
                "extract: symlink escapes the destination",
                &["extract", &p("symlink.tar"), "-C", &p("out2")],
                "unsafe_path",
                "outside extraction root",
            ),
            case(
                "extract: file exists",
                &["extract", &p("file.tar"), "-C", &p("into")],
                "conflict",
                "",
            ),
            case(
                "compress: unknown suffix",
                &["compress", &p("plain"), &p("plain.foo")],
                "invalid_request",
                "unknown compression suffix",
            ),
            case(
                "compress: destination exists",
                &["compress", &p("plain"), &p("exists.gz")],
                "conflict",
                "already exists",
            ),
            case(
                "compress: missing input",
                &["compress", &p("missing"), &p("out.gz")],
                "io",
                "No such file or directory",
            ),
            case(
                "decompress: not compressed",
                &["decompress", &p("plain"), &p("out.raw")],
                "not_an_archive",
                "unrecognized compression stream",
            ),
            case(
                "decompress: truncated",
                &["decompress", &p("short.gz"), &p("out2.raw")],
                "truncated",
                "",
            ),
            case(
                "decompress: corrupt",
                &["decompress", &p("bad.gz"), &p("out3.raw")],
                "corrupt",
                "",
            ),
        ];
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } != 0 {
            cases.push(case(
                "list: permission denied",
                &["list", &p("unreadable.tar")],
                "permission_denied",
                "Permission denied",
            ));
        }
        if cfg!(feature = "libarchive") {
            let zip = dir.join("good.zip");
            ArchiveFormat::Zip
                .create(
                    xc_core::Sink::File(&zip),
                    None,
                    tarball::source_roots([dir.join("src")]).unwrap(),
                    false,
                    &xc_core::progress::Progress::default(),
                )
                .unwrap();
            let mut bytes = fs::read(&zip).unwrap();
            let middle = bytes.len() / 2;
            bytes[middle..middle + 16].fill(0x5a);
            fs::write(dir.join("bad.zip"), bytes).unwrap();
            cases.extend([
                case(
                    "create: zip level out of range",
                    &["create", &p("out.zip"), &src, "--level", "10"],
                    "invalid_request",
                    "compression level must be between 0 and 9",
                ),
                case("list: damaged zip", &["list", &p("bad.zip")], "corrupt", ""),
            ]);
            let on_path = std::env::var_os("PATH").is_some_and(|path| {
                std::env::split_paths(&path).any(|dir| dir.join("rar").is_file())
            });
            if !on_path {
                cases.push(case(
                    "create: rar without RARLAB rar",
                    &["create", &p("out.rar"), &src],
                    "helper_missing",
                    "RARLAB rar not found",
                ));
            }
        }
        if !cfg!(feature = "experimental-bzip3") {
            cases.push(case(
                "create: bzip3 not built",
                &["create", &p("out.tar.bz3"), &src],
                "unsupported_format",
                "bzip3 is experimental",
            ));
        }
        cases
    }

    #[test]
    fn cli_errors_map_to_kinds() {
        let dir = tempfile::tempdir().unwrap();
        let mut failures = Vec::new();
        for case in cases(dir.path()) {
            let cli = Cli::try_parse_from(
                std::iter::once("xc".to_owned()).chain(case.args.iter().cloned()),
            )
            .unwrap();
            let error = match run(cli) {
                Ok(()) => {
                    failures.push(format!("{}: succeeded", case.name));
                    continue;
                }
                Err(error) => error,
            };
            let message = format!("{error:#}");
            if error.code() != case.code || !message.contains(case.message) {
                failures.push(format!(
                    "{}: got {} ({message}), want {} ({})",
                    case.name,
                    error.code(),
                    case.code,
                    case.message
                ));
            }
        }
        assert!(failures.is_empty(), "{failures:#?}");
    }
}

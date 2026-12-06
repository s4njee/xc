use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand, ValueEnum};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use xc_core::archive::{self, Format as ArchiveFormat};
use xc_core::cancel::CancelToken;
use xc_core::codec::Filter;
use xc_core::entry::{Extractor, Kind, Restore, unchanged_file, write_name};
use xc_core::tarball;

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
                .context(
                    "unknown archive suffix; specify --format or use xc compress for a raw stream",
                )?;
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
                .context("unknown compression suffix; specify --format")?;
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
                                    ensure!(
                                        copied == size && unchanged_file(meta, &file.metadata()?),
                                        "input changed while compressing"
                                    );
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
            ensure!(filter != Filter::None, "unrecognized compression stream");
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

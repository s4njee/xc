use super::commands::{CommandLine, Running, check_status};
use super::record::{self, Padding};
use super::{Options, Warning, pipeline, remote, tape};
use anyhow::{Context, Result, bail, ensure};
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileTypeExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use xc_core::archive::Format;
use xc_core::codec::{self, Filter};

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Compression {
    Native(Filter),
    Legacy(Legacy),
    Command(CommandLine),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Legacy {
    Compress,
    Lzip,
    Lzma,
    Lzop,
}

pub(super) enum Written {
    Closed,
    Fifo,
    Tape(tape::Written),
}

pub(super) enum Encoder<W: Write> {
    Native(codec::Encoder<W>, Padding),
    External(pipeline::Encoder<W>, Running, Padding),
}

impl<W: Write> Encoder<W> {
    pub fn finish(self) -> Result<(W, Padding)> {
        match self {
            Self::Native(encoder, padding) => {
                let mut output = encoder.finish()?;
                output.flush()?;
                Ok((output, padding))
            }
            Self::External(pump, child, padding) => {
                let output = pump.finish()?;
                check_status(child.wait()?)?;
                Ok((output, padding))
            }
        }
    }
}

impl<W: Write> Write for Encoder<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Native(encoder, _) => encoder.write(buf),
            Self::External(pump, ..) => pump.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Native(encoder, _) => encoder.flush(),
            Self::External(pump, ..) => pump.flush(),
        }
    }
}

impl Compression {
    pub const NONE: Self = Self::Native(Filter::None);

    pub fn is_none(&self) -> bool {
        *self == Self::NONE
    }

    fn seek_records(&self) -> bool {
        match self {
            Self::Native(filter) => Format::Tar(*filter).capabilities().seek_records,
            Self::Legacy(_) | Self::Command(_) => false,
        }
    }

    pub fn by_suffix(suffix: &[u8]) -> Option<Self> {
        Some(match suffix {
            b"tar" => Self::NONE,
            b"gz" | b"tgz" | b"taz" => Self::Native(Filter::Gzip),
            b"bz2" | b"tbz" | b"tbz2" | b"tz2" => Self::Native(Filter::Bzip2),
            b"xz" | b"txz" => Self::Native(Filter::Xz),
            b"zst" | b"tzst" => Self::Native(Filter::Zstd),
            b"Z" | b"taZ" => Self::Legacy(Legacy::Compress),
            b"lz" => Self::Legacy(Legacy::Lzip),
            b"lzma" | b"tlz" => Self::Legacy(Legacy::Lzma),
            b"lzo" => Self::Legacy(Legacy::Lzop),
            _ => return None,
        })
    }

    pub fn from_suffix(path: &Path) -> Option<Self> {
        // GNU searches the raw archive name for its last dot. Path::extension
        // doesn't see suffix-only names like .gz, or host:.gz on every path.
        let name = path.as_os_str().as_bytes();
        let dot = name.iter().rposition(|&b| b == b'.')?;
        Self::by_suffix(&name[dot + 1..]).filter(|codec| !codec.is_none())
    }

    pub fn program(&self) -> &OsStr {
        match self {
            Self::Native(Filter::Gzip) => OsStr::new("gzip"),
            Self::Native(Filter::Bzip2) => OsStr::new("bzip2"),
            Self::Native(Filter::Bzip3) => OsStr::new("bzip3"),
            Self::Native(Filter::Xz) => OsStr::new("xz"),
            Self::Native(Filter::Zstd) => OsStr::new("zstd"),
            Self::Legacy(Legacy::Compress) => OsStr::new("compress"),
            Self::Legacy(Legacy::Lzip) => OsStr::new("lzip"),
            Self::Legacy(Legacy::Lzma) => OsStr::new("lzma"),
            Self::Legacy(Legacy::Lzop) => OsStr::new("lzop"),
            Self::Command(line) => &line.0,
            Self::Native(Filter::None) => unreachable!("not a compression program"),
        }
    }

    fn detect(prefix: &[u8]) -> Self {
        Self::probe(prefix, None).0
    }

    // The boolean permits alternate decompression helpers only when the
    // format was identified by magic, not when the name chose a program.
    fn probe(prefix: &[u8], named: Option<&Path>) -> (Self, bool) {
        if xc_core::tarball::has_modern_tar_header(prefix) {
            return (Self::NONE, false);
        }
        let magic = Self::from_magic(prefix);
        if magic.is_none() {
            (named.and_then(Self::from_suffix).unwrap_or(magic), false)
        } else {
            (magic, true)
        }
    }

    fn from_magic(prefix: &[u8]) -> Self {
        let normal = Filter::detect(prefix);
        if normal != Filter::None {
            return Self::Native(normal);
        }
        if prefix.starts_with(b"\x1f\x9d") {
            Self::Legacy(Legacy::Compress)
        } else if prefix.starts_with(b"LZIP") {
            Self::Legacy(Legacy::Lzip)
        } else if prefix.starts_with(b"\xffLZMA") || prefix.starts_with(b"\x5d\0\0") {
            Self::Legacy(Legacy::Lzma)
        } else if prefix.starts_with(b"\x89LZO") {
            Self::Legacy(Legacy::Lzop)
        } else {
            Self::NONE
        }
    }

    fn read_flag(&self) -> &str {
        match self {
            Self::Native(Filter::Gzip) => "-z",
            Self::Native(Filter::Bzip2) => "-j",
            Self::Native(Filter::Bzip3) => "-I bzip3",
            Self::Native(Filter::Xz) => "-J",
            Self::Native(Filter::Zstd) => "--zstd",
            Self::Legacy(Legacy::Compress) => "-Z",
            Self::Legacy(Legacy::Lzip) => "--lzip",
            Self::Legacy(Legacy::Lzma) => "--lzma",
            Self::Legacy(Legacy::Lzop) => "--lzop",
            _ => unreachable!("input has a detected format"),
        }
    }

    pub fn encode(
        &self,
        options: &Options,
        archive: &Path,
        payload: impl FnOnce(&mut dyn Write) -> Result<()>,
    ) -> Result<Written> {
        let verify = options.verify && self.is_none();
        let mut output = Written::Closed;
        let file = if archive == Path::new("-") {
            None
        } else {
            let device_path =
                std::fs::metadata(archive).is_ok_and(|meta| meta.file_type().is_char_device());
            let file = if device_path {
                OpenOptions::new().write(true).read(verify).open(archive)
            } else {
                File::create(archive)
            }
            .with_context(|| format!("opening {}", archive.display()))?;
            if tape::is_device(&file) {
                ensure!(
                    !verify || device_path,
                    "archive changed before opening it for tape verification"
                );
                let records = tape::Writer::new(file, options.record_size, verify)?;
                let (records, padding) = self.encode_records(records, payload)?;
                let written = records.finish(padding)?;
                if verify {
                    return Ok(Written::Tape(written));
                }
                tape::close(written.file)
                    .with_context(|| format!("closing tape archive {}", archive.display()))?;
                return Ok(Written::Closed);
            }
            let kind = file.metadata()?.file_type();
            if device_path && kind.is_file() {
                // The destination changed between the path probe and open.
                file.set_len(0)?;
            }
            if !self.is_none() && !kind.is_file() {
                let (records, padding) =
                    self.encode_records(record::Writer::new(file, options.record_size)?, payload)?;
                records.finish(padding)?;
                return Ok(Written::Closed);
            }
            if verify && kind.is_fifo() {
                output = Written::Fifo;
            }
            Some(file)
        };
        if let Self::Native(filter) = self {
            let out: Box<dyn Write> = file.map_or_else(
                || Box::new(io::stdout().lock()) as Box<dyn Write>,
                |file| Box::new(file),
            );
            filter.encode(out, None, |out| payload(out).map_err(Into::into), || {})?;
            return Ok(output);
        }
        let mut child = Running::new(self.spawn(false, false, || {
            let output = file
                .as_ref()
                .map(File::try_clone)
                .transpose()?
                .map_or_else(Stdio::inherit, Stdio::from);
            Ok((Stdio::piped(), output))
        })?);
        let mut stdin = child
            .child()
            .stdin
            .take()
            .context("missing compressor stdin")?;
        let result = payload(&mut stdin);
        drop(stdin);
        match result {
            Ok(()) => check_status(child.wait()?).map(|()| output),
            Err(error) => {
                if io_cause(&error).is_some_and(|cause| cause.kind() == io::ErrorKind::BrokenPipe) {
                    check_status(child.wait()?)?;
                }
                Err(error)
            }
        }
    }

    pub(super) fn encode_remote(
        &self,
        options: &Options,
        archive: &Path,
        payload: impl FnOnce(&mut dyn Write) -> Result<()>,
    ) -> Result<remote::Remote> {
        let mode = if options.verify && self.is_none() {
            remote::Access::ReadWrite
        } else {
            remote::Access::Create
        };
        let connection = remote::Remote::open(options, archive, mode)?;
        let (records, padding) = self.encode_records(remote::Records::new(connection), payload)?;
        Ok(records.finish(padding)?)
    }

    fn encode_records<W: Write>(
        &self,
        records: W,
        payload: impl FnOnce(&mut dyn Write) -> Result<()>,
    ) -> Result<(W, Padding)> {
        let mut encoder = self.encoder(records)?;
        if let Err(error) = payload(&mut encoder) {
            if let Encoder::External(pump, child, _) = encoder {
                if io_cause(&error).is_some_and(|e| e.kind() == io::ErrorKind::BrokenPipe) {
                    // Drain outstanding bytes before checking an early exit.
                    let drained = pump.finish();
                    check_status(child.wait()?)?;
                    drained?;
                }
            }
            return Err(error);
        }
        encoder.finish()
    }

    pub fn encoder<W: Write>(&self, records: W) -> Result<Encoder<W>> {
        if let Self::Native(filter) = self {
            return Ok(Encoder::Native(
                filter.encoder(records, None)?,
                (*filter).into(),
            ));
        }
        let mut child =
            Running::new(self.spawn(false, false, || Ok((Stdio::piped(), Stdio::piped())))?);
        let stdin = child
            .child()
            .stdin
            .take()
            .context("missing compressor stdin")?;
        let stdout = child
            .child()
            .stdout
            .take()
            .context("missing compressor stdout")?;
        let pump = pipeline::Encoder::new(stdin, stdout, records)?;
        let padding = if matches!(self, Self::Legacy(Legacy::Lzma)) {
            // LZMA-alone has no legal zero-padded trailer. A short final
            // record works with GNU tar and the standalone lzma decoder.
            Padding::None
        } else {
            Padding::Zeros
        };
        Ok(Encoder::External(pump, child, padding))
    }

    fn decode_stream<T>(
        &self,
        mut input: impl FilterInput,
        prefix: Vec<u8>,
        fallback: bool,
        finish: bool,
        payload: impl FnOnce(&mut dyn Read) -> Result<T>,
    ) -> Result<T> {
        let mut child =
            Running::new(self.spawn(true, fallback, || Ok((Stdio::piped(), Stdio::piped())))?);
        let stdin = child
            .child()
            .stdin
            .take()
            .context("missing decompressor stdin")?;
        let stdout = child
            .child()
            .stdout
            .take()
            .context("missing decompressor stdout")?;
        let (cancel, watch) = pipeline::Cancel::pair()?;
        input.watch_reads(watch.clone());
        let stdin = pipeline::PipeWriter::new(stdin, watch)?;
        let mut stdout = BufReader::new(pipeline::PipeReader::new(stdout));
        let fed_to_end = AtomicBool::new(false);
        let fed = &fed_to_end;
        // Own the cancellation sender inside the scope so that even an
        // unwinding archive callback wakes the worker before scope joins it.
        std::thread::scope(move |scope| {
            let feed = scope.spawn(move || feed_filter(input, prefix, stdin, fed));
            let parsed = (|| {
                ensure!(
                    !stdout.fill_buf()?.is_empty(),
                    "This does not look like a tar archive"
                );
                let result = payload(&mut stdout)?;
                if finish {
                    xc_core::copy(&mut stdout, &mut io::sink())?;
                }
                Ok(result)
            })();
            let eof = stdout.get_ref().eof();
            let prior_status = if eof { None } else { child.child().try_wait()? };
            if !finish || parsed.is_err() || !fed.load(Ordering::Acquire) {
                // A prefix-only read or a stopped helper must not wait for
                // a server that's still answering a read of the next record.
                cancel.stop();
            }
            let status = if eof {
                drop(stdout);
                Some(child.wait()?)
            } else {
                // Don't turn successful early parsing into a SIGPIPE from
                // closing our own read end while the helper is writing.
                drop(child);
                drop(stdout);
                prior_status
            };
            let connection = match feed
                .join()
                .map_err(|_| anyhow::anyhow!("archive filter feeder panicked"))?
            {
                Ok(connection) => connection,
                Err(error) => {
                    let stopped = xc_core::error::causes(&error)
                        .any(|cause| cause.is::<pipeline::Cancelled>());
                    if !stopped {
                        return Err(error);
                    }
                    None
                }
            };
            if let Some(status) = status {
                check_status(status)?;
            }
            let parsed = parsed?;
            if finish {
                if let Some(input) = connection {
                    input.close()?;
                }
            }
            Ok(parsed)
        })
    }

    fn decode<T>(
        &self,
        input: Option<File>,
        fallback: bool,
        finish: bool,
        payload: impl FnOnce(&mut dyn Read) -> Result<T>,
    ) -> Result<T> {
        let mut child = Running::new(self.spawn(true, fallback, || {
            let input = input
                .as_ref()
                .map(File::try_clone)
                .transpose()?
                .map_or_else(Stdio::inherit, Stdio::from);
            Ok((input, Stdio::piped()))
        })?);
        let mut stdout = BufReader::new(
            child
                .child()
                .stdout
                .take()
                .context("missing decompressor stdout")?,
        );
        if stdout.fill_buf()?.is_empty() {
            check_status(child.wait()?)?;
            bail!("This does not look like a tar archive");
        }
        let result = payload(&mut stdout);
        if result.is_err() {
            // A short archive can also be a helper failure. Reap the helper
            // if it has already exited. Do not wait on a live producer after
            // the parser rejected the stream.
            if let Some(status) = child.child().try_wait()? {
                check_status(status)?;
            }
            return result;
        }
        if !finish {
            // The prefix reader intentionally stops before the payload. Reap an
            // already exited helper, or let Running stop a live producer.
            if let Some(status) = child.child().try_wait()? {
                check_status(status)?;
            }
            return result;
        }
        drop(stdout);
        check_status(child.wait()?)?;
        result
    }

    fn spawn(
        &self,
        decompress: bool,
        fallback: bool,
        mut handles: impl FnMut() -> Result<(Stdio, Stdio)>,
    ) -> Result<Child> {
        let commands = match self {
            Self::Command(line) if !decompress => vec![line.shell(&Vec::new())],
            Self::Command(line) => vec![line.command(&Vec::new())?],
            Self::Legacy(kind) => kind.commands(decompress, fallback),
            Self::Native(_) => unreachable!("built-in filters do not spawn helpers"),
        };
        let try_next = fallback || commands.len() > 1;
        let mut tried = Vec::new();
        for mut command in commands {
            let name = command.get_program().to_string_lossy().into_owned();
            let (input, output) = handles()?;
            command.stdin(input).stdout(output).stderr(Stdio::inherit());
            if decompress {
                command.arg("-d");
            }
            match command.spawn() {
                Ok(child) => return Ok(child),
                Err(error) if error.kind() == io::ErrorKind::NotFound && try_next => {
                    tried.push(name)
                }
                Err(error) => {
                    return Err(error).with_context(|| format!("starting archive filter '{name}'"));
                }
            }
        }
        bail!("no decompression program found ({})", tried.join(", "))
    }
}

trait FilterInput: Read + Send {
    fn watch_reads(&mut self, watch: pipeline::Watch);
    fn close(self) -> Result<()>;
}

impl FilterInput for BufReader<remote::Remote> {
    fn watch_reads(&mut self, watch: pipeline::Watch) {
        self.get_mut().watch_reads(watch);
    }

    fn close(self) -> Result<()> {
        self.into_inner().finish()
    }
}

type TapeInput = BufReader<tape::Reader<pipeline::PipeReader<File>>>;

impl FilterInput for TapeInput {
    fn watch_reads(&mut self, watch: pipeline::Watch) {
        self.get_mut().get_mut().watch(Some(watch));
    }

    fn close(self) -> Result<()> {
        Ok(tape::close(self.into_inner().into_inner().into_inner())?)
    }
}

type PipeInput = BufReader<pipeline::PipeReader<File>>;

impl FilterInput for PipeInput {
    fn watch_reads(&mut self, watch: pipeline::Watch) {
        self.get_mut().watch(Some(watch));
    }

    fn close(self) -> Result<()> {
        Ok(())
    }
}

fn feed_filter<R: FilterInput>(
    mut raw: R,
    prefix: Vec<u8>,
    mut stdin: pipeline::PipeWriter,
    fed_to_end: &AtomicBool,
) -> Result<Option<R>> {
    let mut input = io::Cursor::new(prefix).chain(&mut raw);
    let mut buffer = [0; 16 * 1024];
    loop {
        let n = match input.read(&mut buffer) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => result.context("reading compressed archive")?,
        };
        if n == 0 {
            break;
        }
        if let Err(error) = stdin.write_all(&buffer[..n]) {
            if error.kind() == io::ErrorKind::BrokenPipe {
                // The decoder stopped consuming input. Its exit status and
                // the tar parser's result determine whether this was valid.
                return Ok(None);
            }
            return Err(error).context("feeding archive to decompressor");
        }
    }
    fed_to_end.store(true, Ordering::Release);
    drop(stdin);
    Ok(Some(raw))
}

impl Legacy {
    fn commands(self, decompress: bool, fallback: bool) -> Vec<Command> {
        if self == Self::Lzma {
            // The configured GNU tar helper is distribution-dependent.
            // xz -d reads both XZ and LZMA-alone, unlike lzma -d.
            return if decompress {
                vec![Command::new("xz"), Command::new("lzma")]
            } else {
                vec![Command::new("lzma")]
            };
        }
        let first = match self {
            Self::Compress => "compress",
            Self::Lzip => "lzip",
            Self::Lzma => unreachable!(),
            Self::Lzop => "lzop",
        };
        let mut commands = vec![Command::new(first)];
        if decompress && fallback && self == Self::Compress {
            commands.push(Command::new("gzip"));
        }
        commands
    }
}

fn with_fifo_reader<T>(
    options: &Options,
    archive: &Path,
    file: File,
    explicit: Option<&Compression>,
    finish: bool,
    payload: impl FnOnce(&mut dyn xc_core::tarball::input::Input) -> Result<T>,
) -> Result<T> {
    use xc_core::tarball::input::Stream;

    let mut input = BufReader::with_capacity(options.record_size, pipeline::PipeReader::new(file));
    if let Some(codec) = explicit {
        return match codec {
            Compression::Native(filter) => payload(&mut Stream(record::decode(*filter, input)?)),
            Compression::Legacy(Legacy::Lzma) => {
                let (prefix, input) = xc_core::probe(input)?;
                let decoded = if Filter::detect(&prefix) == Filter::Xz {
                    record::decode(Filter::Xz, input)?
                } else {
                    record::decode_lzma(input)?
                };
                payload(&mut Stream(decoded))
            }
            external => external.decode_stream(input, Vec::new(), false, finish, |read| {
                payload(&mut Stream(read))
            }),
        };
    }

    let buffered = input.fill_buf()?;
    ensure!(
        !buffered.is_empty(),
        "This does not look like a tar archive"
    );
    let mut saved = Vec::new();
    let (codec, magic) = if buffered.len() < 8 {
        // The signature can span writes. Read only enough for the probe
        // without triggering another record-sized prefetch on the FIFO.
        saved.extend_from_slice(buffered);
        input.consume(saved.len());
        let remaining = 8 - saved.len() as u64;
        input.get_mut().take(remaining).read_to_end(&mut saved)?;
        Compression::probe(&saved, None)
    } else {
        Compression::probe(buffered, (buffered.len() >= 512).then_some(archive))
    };
    match codec {
        Compression::Native(Filter::None) if finish => {
            saved.extend_from_slice(input.buffer());
            let mut records = record::Reader::new(
                input.into_inner(),
                saved,
                options.record_size,
                options.read_full_records,
                false,
            );
            payload(&mut records)
        }
        Compression::Native(filter) => payload(&mut Stream(record::decode(
            filter,
            io::Cursor::new(saved).chain(input),
        )?)),
        Compression::Legacy(Legacy::Lzma) => payload(&mut Stream(record::decode_lzma(
            io::Cursor::new(saved).chain(input),
        )?)),
        external => external.decode_stream(input, saved, magic, finish, |read| {
            payload(&mut Stream(read))
        }),
    }
}

pub(super) fn with_reader<T>(
    options: &Options,
    archive: &Path,
    explicit: Option<&Compression>,
    seek_record: Option<u64>,
    payload: impl FnOnce(&mut dyn xc_core::tarball::input::Input) -> Result<T>,
) -> Result<T> {
    open_reader(options, archive, explicit, true, seek_record, payload)
}

pub(super) fn with_prefix_reader<T>(
    options: &Options,
    archive: &Path,
    explicit: Option<&Compression>,
    payload: impl FnOnce(&mut dyn Read) -> Result<T>,
) -> Result<T> {
    open_reader(options, archive, explicit, false, None, |mut input| {
        payload(&mut input)
    })
}

fn open_reader<T>(
    options: &Options,
    archive: &Path,
    explicit: Option<&Compression>,
    finish: bool,
    seek_record: Option<u64>,
    payload: impl FnOnce(&mut dyn xc_core::tarball::input::Input) -> Result<T>,
) -> Result<T> {
    use xc_core::tarball::input::{Seekable, Stream};
    if remote::target(options, archive).is_some() {
        let connection = remote::Remote::open(options, archive, remote::Access::Read)?;
        let mut input = BufReader::with_capacity(options.record_size, connection);
        if let Some(
            external @ (Compression::Command(_)
            | Compression::Legacy(Legacy::Compress | Legacy::Lzip | Legacy::Lzop)),
        ) = explicit
        {
            return external.decode_stream(input, Vec::new(), false, finish, |read| {
                payload(&mut Stream(read))
            });
        }
        let buffered = input.fill_buf()?;
        let initial = (explicit.is_none() && buffered.len() >= 512)
            .then(|| Compression::probe(buffered, Some(archive)));
        if let Some(record) = seek_record
            .filter(|_| options.seek_requested && explicit.is_none_or(Compression::seek_records))
        {
            if buffered.len() >= 8
                && (explicit.is_some()
                    || initial.as_ref().map_or_else(
                        || Compression::detect(buffered).is_none(),
                        |(codec, _)| codec.is_none(),
                    ))
                && input.get_mut().measure()?
            {
                input.rewind()?;
                let result = payload(&mut Seekable::new(&mut input, record)?)?;
                input.into_inner().finish()?;
                return Ok(result);
            }
        }
        let mut prefix = Vec::with_capacity(8);
        (&mut input).take(8).read_to_end(&mut prefix)?;
        ensure!(!prefix.is_empty(), "This does not look like a tar archive");
        let (codec, magic) = explicit.cloned().map_or_else(
            || initial.unwrap_or_else(|| Compression::probe(&prefix, None)),
            |codec| (codec, false),
        );
        if finish && codec.is_none() {
            prefix.extend_from_slice(input.buffer());
            let mut records = record::Reader::new(
                input.into_inner(),
                prefix,
                options.record_size,
                options.read_full_records,
                false,
            );
            let result = payload(&mut records)?;
            records.into_inner().finish()?;
            return Ok(result);
        }
        let prefixed = |bytes, input| io::Cursor::new(bytes).chain(input);
        let result = match codec {
            Compression::Native(filter) => payload(&mut Stream(record::decode(
                filter,
                prefixed(prefix, &mut input),
            )?))?,
            Compression::Legacy(Legacy::Lzma) => {
                // GNU tar pads LZMA-alone records despite the format not
                // allowing zeros after the frame. Decode the member before
                // checking the padding, rather than trimming its bytes.
                let reader = if Filter::detect(&prefix) == Filter::Xz {
                    record::decode(Filter::Xz, prefixed(prefix, &mut input))?
                } else {
                    record::decode_lzma(prefixed(prefix, &mut input))?
                };
                payload(&mut Stream(reader))?
            }
            external => {
                return external.decode_stream(input, prefix, magic, finish, |read| {
                    payload(&mut Stream(read))
                });
            }
        };
        input.into_inner().finish()?;
        return Ok(result);
    }
    if archive == Path::new("-") {
        if let Some(external @ (Compression::Legacy(_) | Compression::Command(_))) = explicit {
            return external.decode(None, false, finish, |input| payload(&mut Stream(input)));
        }
        if let Some(record) = seek_record.filter(|_| explicit.is_none_or(Compression::seek_records))
        {
            use std::os::fd::AsFd;
            let handle = std::io::stdin();
            let file = File::from(handle.as_fd().try_clone_to_owned()?);
            if file.metadata()?.is_file() {
                let mut file = BufReader::new(file);
                let prefix = file.fill_buf()?;
                ensure!(!prefix.is_empty(), "This does not look like a tar archive");
                let detected = Compression::detect(prefix);
                if explicit.is_none() && !detected.is_none() {
                    bail!("Archive is compressed. Use {} option", detected.read_flag());
                }
                return payload(&mut Seekable::new(&mut file, record)?);
            }
        }
        let (prefix, input) = xc_core::probe(xc_core::open_input(archive)?)?;
        ensure!(!prefix.is_empty(), "This does not look like a tar archive");
        let detected = Compression::detect(&prefix);
        let configured = match explicit {
            Some(Compression::Native(filter)) => *filter,
            None if detected.is_none() => Filter::None,
            None => bail!("Archive is compressed. Use {} option", detected.read_flag()),
            _ => unreachable!(),
        };
        return payload(&mut Stream(record::decode(configured, input)?));
    }
    let file = File::open(archive).with_context(|| format!("opening {}", archive.display()))?;
    if tape::is_device(&file) {
        let raw = tape::Reader::new(pipeline::PipeReader::new(file), options.record_size)?;
        let mut input = BufReader::with_capacity(options.record_size, raw);
        let (filter, magic) = if let Some(explicit) = explicit {
            (explicit.clone(), false)
        } else {
            let prefix = input.fill_buf()?;
            ensure!(!prefix.is_empty(), "This does not look like a tar archive");
            Compression::probe(prefix, (prefix.len() >= 512).then_some(archive))
        };
        if finish && filter.is_none() {
            let prefix = input.buffer().to_vec();
            let mut records = record::Reader::new(
                input.into_inner(),
                prefix,
                options.record_size,
                options.read_full_records,
                options.warnings.enabled(Warning::RecordSize),
            );
            let result = payload(&mut records)?;
            // Unlike an ordinary file, a non-rewinding tape needs to
            // consume the filemark before the next archive can be read.
            let mut tape = records.into_inner();
            xc_core::copy(&mut tape, &mut io::sink())?;
            tape::close(tape.into_inner().into_inner())?;
            return Ok(result);
        }
        let result = match filter {
            Compression::Native(filter) => {
                payload(&mut Stream(record::decode(filter, &mut input)?))?
            }
            Compression::Legacy(Legacy::Lzma) => {
                let reader = if Filter::detect(input.fill_buf()?) == Filter::Xz {
                    record::decode(Filter::Xz, &mut input)?
                } else {
                    record::decode_lzma(&mut input)?
                };
                payload(&mut Stream(reader))?
            }
            external => {
                return external.decode_stream(input, Vec::new(), magic, finish, |read| {
                    payload(&mut Stream(read))
                });
            }
        };
        input.close()?;
        return Ok(result);
    }
    let kind = file.metadata()?.file_type();
    if kind.is_fifo() {
        return with_fifo_reader(options, archive, file, explicit, finish, payload);
    }
    if let Some(external @ (Compression::Legacy(_) | Compression::Command(_))) = explicit {
        return external.decode(Some(file), false, finish, |input| {
            payload(&mut Stream(input))
        });
    }
    let mut file = if kind.is_file() {
        BufReader::new(file)
    } else {
        BufReader::with_capacity(options.record_size, file)
    };
    let prefix = file.fill_buf()?;
    ensure!(!prefix.is_empty(), "This does not look like a tar archive");
    let (detected, magic) = if let Some(configured) = explicit {
        (configured.clone(), false)
    } else {
        Compression::probe(prefix, kind.is_file().then_some(archive))
    };
    if let Some(record) = seek_record.filter(|_| detected.seek_records()) {
        if kind.is_file() {
            return payload(&mut Seekable::new(&mut file, record)?);
        }
    }
    if finish && detected.is_none() && !kind.is_file() {
        let prefix = file.buffer().to_vec();
        let mut records = record::Reader::new(
            file.into_inner(),
            prefix,
            options.record_size,
            options.read_full_records,
            (kind.is_char_device() || kind.is_block_device())
                && options.warnings.enabled(Warning::RecordSize),
        );
        return payload(&mut records);
    }
    match detected {
        Compression::Native(filter) => payload(&mut Stream(record::decode(filter, file)?)),
        external => {
            let mut file = file.into_inner();
            file.rewind().context("auto-detecting this external compression format needs a seekable archive; specify a filter for streams")?;
            external.decode(Some(file), magic, finish, |input| {
                payload(&mut Stream(input))
            })
        }
    }
}

/// The first `io::Error` in `error`'s chain, including one that came back
/// through the engine.
fn io_cause(error: &anyhow::Error) -> Option<&io::Error> {
    xc_core::error::causes(error).find_map(|cause| cause.downcast_ref::<io::Error>())
}

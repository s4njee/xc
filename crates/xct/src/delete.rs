//! Streaming compaction of tar records, with the same accounting for files and pipes.
use super::{
    Action, Listing, Options, Selection, Verification, Warning, checkpoint, labels, remote, verify,
    verify_remote,
};
use anyhow::{Context, Result, ensure};
use std::cell::{Cell, RefCell};
use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::FileExt;
use std::path::Path;
use xc_core::codec::Filter;
use xc_core::tarball::input::{Input, MediaLength, Seekable, Stream};
use xc_core::tarball::{self, FilterEvent, FilterIo, ReadEvent, ReadOptions};

pub(super) fn stream(options: &Options, archive: &Path, listing: &Listing) -> Result<i32> {
    ensure!(
        options.stdin_user.is_none(),
        "cannot use stdin as both the archive and the file list"
    );
    let checkpoint = reporting(options, archive, listing)?;
    let mut deletion = Deletion::new(options, checkpoint.as_ref(), false)?;
    let mut stdin = Stream(BufReader::with_capacity(
        options.record_size.min(1024 * 1024),
        io::stdin().lock(),
    ));
    let mut records;
    let input: &mut dyn Input = if let Some(run) = &checkpoint {
        records = run.reader(&mut stdin);
        &mut records
    } else {
        &mut stdin
    };
    let (prefix, input) = xc_core::probe(input)?;
    ensure!(
        Filter::detect(&prefix) == Filter::None,
        "cannot modify a compressed archive"
    );
    // Borrow the reporter separately so the selector can record matches during
    // the same streaming pass.
    let report = |event| io_event(checkpoint.as_ref(), event);
    labels::guard_read(options, &mut Stream(input), |input| {
        deletion.filter(
            input,
            &mut io::stdout().lock(),
            FilterIo {
                report: checkpoint.as_ref().map(|_| &report as &_),
                copy_prefix: None,
            },
        )
    })?;
    deletion.finish(false)
}

pub(super) fn regular(options: &Options, archive: &Path, listing: &Listing) -> Result<i32> {
    let source = match File::open(archive) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            // GNU opens delete destinations in update mode, even when a
            // missing operand means the new file will stay empty.
            OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(archive)
        }
        result => result,
    }
    .map_err(|error| super::listing::open_error(archive, error))?;
    let metadata = source.metadata()?;
    ensure!(
        metadata.is_file(),
        "archive modification needs a regular file"
    );
    let mut prefix = Vec::with_capacity(8);
    At {
        file: &source,
        offset: 0,
    }
    .take(8)
    .read_to_end(&mut prefix)?;
    ensure!(
        Filter::detect(&prefix) == Filter::None,
        "cannot modify a compressed archive"
    );
    let checkpoint = reporting(options, archive, listing)?;
    let mut deletion = Deletion::new(options, checkpoint.as_ref(), metadata.len() != 0)?;
    let copy = |boundary, output: &mut dyn Write, partial: &mut [u8]| {
        let mut reader = At {
            file: &source,
            offset: 0,
        };
        if xc_core::copy(&mut (&mut reader).take(boundary), output)? != boundary {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated tar prefix",
            ));
        }
        reader.read_exact(partial)
    };
    let report = |event| io_event(checkpoint.as_ref(), event);
    let mut output = xc_core::mutation::Replacement::new(archive)?;
    let rewritten = {
        let mut file = BufReader::with_capacity(options.record_size, &source);
        let rewritten = deletion.filter_named(
            &mut file,
            &mut output,
            FilterIo {
                copy_prefix: Some(&copy),
                report: checkpoint.as_ref().map(|_| &report as &_),
            },
        )?;
        if let Some(marker) = deletion.end.get() {
            let mut tail = At {
                file: &source,
                offset: marker
                    .checked_add(1024)
                    .context("archive offset overflow")?,
            };
            let mut buffer = [0; 16384];
            loop {
                xc_core::check_interrupt()?;
                let n = tail.read(&mut buffer)?;
                if n == 0 {
                    break;
                }
                ensure!(
                    buffer[..n].iter().all(|&byte| byte == 0),
                    "unexpected data after end of archive"
                );
            }
        }
        rewritten
    };
    if rewritten {
        output.publish()?;
    }
    let mut different = false;
    if options.verify {
        if let Some(run) = &checkpoint {
            run.resume_records();
        }
        if !rewritten && metadata.len() == 0 {
            // An untouched zero-length archive has no members or markers.
            // Still attempt a read for the verification checkpoint.
            let mut input = Stream(File::open(archive)?);
            let mut extra = [0];
            let n = match &checkpoint {
                Some(run) => run.reader(&mut input).read(&mut extra)?,
                None => input.read(&mut extra)?,
            };
            ensure!(n == 0, "VERIFY FAILURE: archive changed during deletion");
        } else {
            different = verify(options, archive, &[], listing, checkpoint.as_ref())?;
        }
    }
    deletion.finish(different)
}

pub(super) fn remote(options: &Options, archive: &Path, listing: &Listing) -> Result<i32> {
    let checkpoint = reporting(options, archive, listing)?;
    let mut connection = remote::Remote::open(options, archive, remote::Access::ReadWrite)?;
    let length = connection
        .seek(SeekFrom::End(0))
        .context("seeking to the end of the remote archive")?;
    // Unlike local publication, an RMT edit overwrites archive bytes. Read
    // all headers and verify the terminators before permitting the first
    // write. This pass skips stored payloads and doesn't run archive hooks.
    xc_core::mutation::scan(
        &mut BufReader::with_capacity(options.record_size, &mut connection),
        length,
        xc_core::mutation::Tail::Remote,
        |input| {
            tarball::index_file(
                input,
                length,
                &options.metadata.pax,
                options.label.is_some(),
                options.ignore_zeros,
            )
        },
    )?;
    let mut deletion = Deletion::new(options, checkpoint.as_ref(), length != 0)?;
    let end = {
        let session = RemoteEdit {
            connection: RefCell::new(&mut connection),
            length,
            read_to: Cell::new(0),
            output_at: Cell::new(None),
            finished: Cell::new(false),
        };
        let copy_prefix = |boundary, _: &mut dyn Write, partial: &mut [u8]| {
            // Whole prefix records are already in the right place. Seed
            // only the retained head of the record that will be rewritten.
            session.input_at(boundary).read_exact(partial)?;
            session.output_at.set(Some(boundary));
            Ok(())
        };
        let report = |event| {
            if matches!(event, FilterEvent::FinishInput) {
                session.finished.set(true);
            }
            io_event(checkpoint.as_ref(), event)
        };
        let mut input = BufReader::with_capacity(options.record_size, session.input_at(0));
        let rewritten = deletion.filter_named(
            &mut input,
            &mut RemoteOutput(&session),
            FilterIo {
                copy_prefix: Some(&copy_prefix),
                report: Some(&report),
            },
        )?;
        rewritten.then(|| session.output_at.get().expect("prepared output cursor"))
    };
    let different = if options.verify && length != 0 {
        if let Some(run) = &checkpoint {
            run.resume_records();
        }
        if let Some(end) = end {
            connection.seek_to(end)?;
        }
        verify_remote(
            options,
            archive,
            &[],
            listing,
            connection,
            checkpoint.as_ref(),
        )? == Verification::Different
    } else {
        if options.verify {
            connection.rewind_for_verify()?;
            let mut input = Stream(&mut connection);
            let mut extra = [0];
            let n = match &checkpoint {
                Some(run) => run.reader(&mut input).read(&mut extra)?,
                None => input.read(&mut extra)?,
            };
            ensure!(n == 0, "VERIFY FAILURE: archive changed during deletion");
        }
        connection.finish()?;
        false
    };
    deletion.finish(different)
}

struct RemoteEdit<'a> {
    connection: RefCell<&'a mut remote::Remote>,
    length: u64,
    read_to: Cell<u64>,
    output_at: Cell<Option<u64>>,
    finished: Cell<bool>,
}

impl<'conn> RemoteEdit<'conn> {
    fn input_at(&self, at: u64) -> RemoteInput<'_, 'conn> {
        RemoteInput { session: self, at }
    }
}

struct RemoteInput<'a, 'conn> {
    session: &'a RemoteEdit<'conn>,
    at: u64,
}

impl Read for RemoteInput<'_, '_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let mut connection = self.session.connection.borrow_mut();
        connection.seek_to(self.at)?;
        let count = connection.read(bytes)?;
        self.at = connection.position();
        self.session
            .read_to
            .set(self.session.read_to.get().max(self.at));
        Ok(count)
    }
}

impl Seek for RemoteInput<'_, '_> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        let at = match position {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::End(delta) => self.session.length.checked_add_signed(delta),
            SeekFrom::Current(delta) => self.at.checked_add_signed(delta),
        }
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "invalid remote archive offset")
        })?;
        self.at = at;
        Ok(at)
    }
}

impl MediaLength for RemoteInput<'_, '_> {
    fn media_length(&self) -> io::Result<u64> {
        Ok(self.session.length)
    }
}

struct RemoteOutput<'a, 'conn>(&'a RemoteEdit<'conn>);

impl Write for RemoteOutput<'_, '_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let session = self.0;
        let at = session
            .output_at
            .get()
            .ok_or_else(|| io::Error::other("remote edit is not positioned"))?;
        let end = at
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| io::Error::other("archive offset overflow"))?;
        if !session.finished.get() && end > session.read_to.get() {
            return Err(io::Error::other(
                "remote deletion would overwrite unread data",
            ));
        }
        let mut connection = session.connection.borrow_mut();
        connection.seek_to(at)?;
        let count = connection.write(bytes)?;
        if count != bytes.len() {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "short remote archive record write",
            ));
        }
        session.output_at.set(Some(end));
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.connection.borrow_mut().flush()
    }
}

fn reporting<'a>(
    options: &'a Options,
    archive: &'a Path,
    listing: &'a Listing,
) -> Result<Option<checkpoint::Run<'a>>> {
    options
        .checkpoint
        .active()
        .then(|| checkpoint::Run::new(options, archive, Action::Delete, listing))
        .transpose()
}

fn io_event(run: Option<&checkpoint::Run<'_>>, event: FilterEvent) -> io::Result<()> {
    let Some(run) = run else {
        return Ok(());
    };
    match event {
        FilterEvent::Rewrite { prefix } => run.mark_delete_origin(Some(prefix)),
        FilterEvent::Unchanged => run.mark_delete_origin(None),
        FilterEvent::BeforeWrite => run.before_record(true)?,
        FilterEvent::AfterWrite(count) => run.committed(true, count),
        FilterEvent::RetryAtEof => run.before_record(false)?,
        FilterEvent::FinishInput => (),
    }
    Ok(())
}

struct Deletion<'a, 'run> {
    options: &'a Options,
    run: Option<&'a checkpoint::Run<'run>>,
    selector: Selection<'a>,
    end: Cell<Option<u64>>,
    require_end: bool,
}

impl<'a, 'run> Deletion<'a, 'run> {
    fn new(
        options: &'a Options,
        run: Option<&'a checkpoint::Run<'run>>,
        require_end: bool,
    ) -> Result<Self> {
        Ok(Self {
            options,
            run,
            selector: Selection::new(options, false)?,
            end: Cell::new(None),
            require_end,
        })
    }

    fn filter(
        &mut self,
        input: &mut dyn Input,
        output: &mut dyn Write,
        io: FilterIo<'_>,
    ) -> Result<bool> {
        let options = self.options;
        let end = &self.end;
        let run = self.run;
        let strict = self.require_end && !options.ignore_zeros;
        let report = |event: ReadEvent<'_>| -> xc_core::Result<()> {
            match event {
                ReadEvent::Zero(block) if !options.ignore_zeros => {
                    end.set(Some(
                        block.checked_mul(512).context("archive offset overflow")?,
                    ));
                    if let Some(run) = run {
                        run.begin_drain();
                    }
                }
                ReadEvent::Eof(_) | ReadEvent::LoneZero(_) if strict => {
                    return Err(anyhow::anyhow!("archive is missing end-of-archive blocks").into());
                }
                ReadEvent::UnknownKeyword(keyword)
                    if options.warnings.enabled(Warning::UnknownKeyword) =>
                {
                    eprintln!(
                        "xct: Ignoring unknown extended header keyword '{}'",
                        String::from_utf8_lossy(keyword)
                    );
                }
                _ => {}
            }
            Ok(())
        };
        let selector = &mut self.selector;
        tarball::filter_records(
            input,
            output,
            options.record_size,
            ReadOptions {
                pax: Some(&options.metadata.pax),
                guard_label: options.label.is_some(),
                ignore_zeros: options.ignore_zeros,
                events: Some(&report),
                ..ReadOptions::default()
            },
            io,
            |member| {
                Ok(if member.global {
                    member.first && options.label.is_some()
                } else {
                    options.members.is_empty() || selector.select(member.name, true)?.is_none()
                })
            },
        )
        .map_err(xc_core::Error::into_anyhow)
    }

    fn filter_named<R: Read + Seek + MediaLength>(
        &mut self,
        file: &mut BufReader<R>,
        output: &mut dyn Write,
        io: FilterIo<'_>,
    ) -> Result<bool> {
        let mut seekable;
        let mut stream;
        let input: &mut dyn Input = if self.options.seek {
            seekable = Seekable::new(file, self.options.record_size as u64)?;
            &mut seekable
        } else {
            stream = Stream(file);
            &mut stream
        };
        labels::guard_read(self.options, input, |input| {
            let mut records;
            let input: &mut dyn Input = if let Some(run) = self.run {
                records = run.reader(input);
                &mut records
            } else {
                input
            };
            self.filter(input, output, io)
        })
    }

    fn finish(mut self, different: bool) -> Result<i32> {
        let missing = self.selector.report_missing(&mut io::stderr().lock())?;
        if let Some(run) = self.run {
            run.finish()?;
        }
        if missing {
            eprintln!("xct: Exiting with failure status due to previous errors");
            Ok(2)
        } else {
            Ok(i32::from(different))
        }
    }
}

struct At<'a> {
    file: &'a File,
    offset: u64,
}

impl Read for At<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let n = self.file.read_at(buffer, self.offset)?;
        self.offset = self
            .offset
            .checked_add(n as u64)
            .ok_or_else(|| io::Error::other("archive offset overflow"))?;
        Ok(n)
    }
}

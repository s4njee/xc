//! On-wire continuation records for GNU and POSIX multi-volume tar.
use super::{Pax, Style, pax_bytes, reader};
use anyhow::{Context, Result, bail, ensure};
use std::cell::{Cell, RefCell};
use std::ffi::OsStr;
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use tar::{EntryType, Header};

pub(crate) const BLOCK: u64 = 512;

// Positions here are on the logical archive stream. Physical continuation
// records are inserted/removed by the volume transport and do not count.
#[derive(Default)]
pub(crate) struct Tracking {
    body: RefCell<Option<Rc<Body>>>,
    last_body: RefCell<Option<Rc<Body>>>,
    upcoming: RefCell<Option<(Continuation, Style)>>,
    pending_globals: RefCell<Option<Pax>>,
    current_label: RefCell<Option<Label>>,
    past_first: Cell<bool>,
    hidden: Cell<u64>,
    write_gap: Cell<u64>,
    reading_extension: Cell<bool>,
    reading_sparse_map: RefCell<Option<(PathBuf, u64)>>,
    ending: Cell<bool>,
    draining: Cell<bool>,
}

struct Body {
    name: PathBuf,
    header_from: Option<u64>,
    start: Option<u64>,
    len: u64,
    sparse: Option<SparseRange>,
    dumpdir: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct SparseRange {
    pub map_start: u64,
    pub data_start: u64,
    pub data_len: u64,
    pub logical_len: u64,
    pub inline_map: bool,
}

// A write can be buffered until several later members have reached the writer.
// Retain the state that described the bytes when they were generated.
pub(crate) struct WriteState(Option<Rc<Body>>);

impl WriteState {
    pub(crate) fn is_sparse(&self) -> bool {
        self.0.as_ref().is_some_and(|body| body.sparse.is_some())
    }

    pub(crate) fn inline_sparse_map(&self) -> Option<SparseRange> {
        self.0.as_ref()?.sparse.filter(|map| map.inline_map)
    }

    pub(crate) fn upcoming_member(&self, position: u64) -> Option<Continuation> {
        let body = self.0.as_ref()?;
        if body.header_from.is_none() || body.start? <= position {
            return None;
        }
        Some(Continuation {
            name: body.name.clone(),
            offset: 0,
            remaining: body.len,
        })
    }

    pub(crate) fn expected_at(
        &self,
        position: u64,
        style: Style,
        full_record_rejected: bool,
    ) -> Option<Continuation> {
        let body = self.0.as_ref()?;
        if let Some(sparse) = body.sparse {
            if position < sparse.map_start {
                return None;
            }
            if position < sparse.data_start || position == sparse.data_start && body.len != 0 {
                // GNU initializes the sparse reader with the logical size
                // until the first compact payload block has been consumed.
                return Some(body.sparse_map_marker(sparse));
            }
            return body.expected(position);
        }
        if full_record_rejected
            && style == Style::Gnu
            && body.header_from.is_some_and(|from| from <= position)
            && body.start.is_some_and(|start| position < start)
        {
            // The member header is already buffered in the record that
            // couldn't be written. GNU replays it after a zero-offset
            // continuation, even though no payload block was sent.
            return Some(Continuation {
                name: body.name.clone(),
                offset: 0,
                remaining: body.len,
            });
        }
        if style == Style::Pax && body.start.is_none_or(|start| position < start) {
            // GNU PAX volumes may start before the member header, including
            // midway through its extended header. The chunk offset is zero.
            return Some(Continuation {
                name: body.name.clone(),
                offset: 0,
                remaining: body.len,
            });
        }
        body.expected(position)
    }
}

impl Body {
    fn sparse_map_marker(&self, sparse: SparseRange) -> Continuation {
        Continuation {
            name: self.name.clone(),
            offset: 0,
            remaining: sparse.logical_len,
        }
    }

    fn expected(&self, position: u64) -> Option<Continuation> {
        let offset = position.checked_sub(self.start?)?;
        let remaining = self.len.checked_sub(offset)?;
        (remaining != 0).then(|| Continuation {
            name: self.name.clone(),
            // Sparse members measure remaining bytes on the compact
            // stream, but GNU subtracts them from the full logical size.
            offset: self.sparse.map_or(self.len, |sparse| sparse.logical_len) - remaining,
            remaining,
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Continuation {
    pub name: PathBuf,
    pub remaining: u64,
    pub offset: u64,
}

impl Tracking {
    pub(super) fn body(&self, name: &Path, start: u64, len: u64, dumpdir: bool) -> Result<()> {
        self.read_body(name, start, len, None, dumpdir)
    }

    fn read_body(
        &self,
        name: &Path,
        start: u64,
        len: u64,
        sparse: Option<SparseRange>,
        dumpdir: bool,
    ) -> Result<()> {
        if let Some((upcoming, style)) = self.upcoming.borrow_mut().take() {
            let offset = sparse.map_or(0, |sparse| sparse.logical_len - len);
            ensure!(
                matching_body_name(&upcoming.name, name, style, dumpdir)
                    && upcoming.remaining == len
                    && upcoming.offset == offset,
                "volume continuation does not match its following member {}",
                name.display()
            );
        }
        *self.body.borrow_mut() = Some(Rc::new(Body {
            name: name.to_owned(),
            header_from: None,
            start: Some(start),
            len,
            sparse,
            dumpdir,
        }));
        Ok(())
    }

    pub(super) fn start_pax_header(&self, name: &Path, len: u64) {
        self.body.replace(Some(Rc::new(Body {
            name: name.to_owned(),
            header_from: None,
            start: None,
            len,
            sparse: None,
            dumpdir: false,
        })));
    }

    pub(crate) fn write_body(&self, name: &Path, header_from: u64, start: u64, len: u64) {
        self.body.replace(Some(Rc::new(Body {
            name: name.to_owned(),
            header_from: Some(header_from),
            start: Some(start),
            len,
            sparse: None,
            dumpdir: false,
        })));
    }

    pub(crate) fn write_sparse_body(&self, name: &Path, sparse: SparseRange) {
        self.body.replace(Some(Rc::new(Body {
            name: name.to_owned(),
            header_from: None,
            start: Some(sparse.data_start),
            len: sparse.data_len,
            sparse: Some(sparse),
            dumpdir: false,
        })));
    }

    pub(super) fn read_sparse_map(&self, name: &Path, logical_len: u64) {
        self.reading_sparse_map
            .replace(Some((name.to_owned(), logical_len)));
    }

    pub(super) fn read_sparse_body(&self, name: &Path, sparse: SparseRange) -> Result<()> {
        self.reading_sparse_map.replace(None);
        self.read_body(
            name,
            sparse.data_start,
            sparse.data_len,
            Some(sparse),
            false,
        )
    }

    fn accepts_sparse_start(&self, wanted: &Continuation, found: &Continuation) -> bool {
        self.body
            .borrow()
            .as_ref()
            .and_then(|body| body.sparse)
            .is_some_and(|sparse| {
                wanted.remaining == sparse.data_len
                    && found.offset == 0
                    && found.remaining == sparse.logical_len
            })
    }

    pub(crate) fn clear(&self) {
        if let Some(body) = self.body.borrow_mut().take() {
            self.last_body.replace(Some(body));
        }
    }

    pub(super) fn drain(&self) -> Result<()> {
        ensure!(
            self.upcoming.borrow().is_none(),
            "archive ends before the continued member header"
        );
        self.draining.set(true);
        Ok(())
    }

    pub(super) fn begin_end(&self) {
        self.ending.set(true);
    }

    pub(super) fn resume_after_end(&self) {
        self.ending.set(false);
    }

    pub(super) fn reading_extension(&self, active: bool) {
        self.reading_extension.set(active);
    }

    pub(super) fn take_globals(&self) -> Option<Pax> {
        self.pending_globals.borrow_mut().take()
    }

    fn remember_globals(&self, fields: &Pax) {
        let fields = fields.records().filter(|(key, _)| {
            !matches!(
                *key,
                b"GNU.volume.label"
                    | b"GNU.volume.filename"
                    | b"GNU.volume.size"
                    | b"GNU.volume.offset"
            )
        });
        self.pending_globals.replace(Some(Pax::from_fields(
            fields
                .map(|(key, value)| (key.to_vec(), value.to_vec()))
                .collect(),
        )));
    }

    pub(crate) fn enter_next_volume(&self) {
        self.past_first.set(true);
    }

    pub(crate) fn initial_volume(&self) -> bool {
        !self.past_first.get()
    }

    pub(crate) fn current_label(&self) -> Option<Label> {
        self.current_label.borrow().clone()
    }

    pub(crate) fn hidden_bytes(&self) -> u64 {
        self.hidden.get()
    }

    pub(crate) fn add_hidden(&self, bytes: u64) {
        self.hidden.set(self.hidden.get().saturating_add(bytes));
    }

    pub(crate) fn add_write_gap(&self, bytes: u64) {
        self.write_gap
            .set(self.write_gap.get().saturating_add(bytes));
    }

    pub(crate) fn write_overhead(&self) -> u64 {
        self.hidden.get().saturating_add(self.write_gap.get())
    }

    pub(crate) fn draining(&self) -> bool {
        self.draining.get()
    }

    pub(crate) fn expected(&self, position: u64) -> Option<Continuation> {
        self.body.borrow().as_ref()?.expected(position)
    }

    pub(crate) fn write_state(&self) -> WriteState {
        WriteState(self.body.borrow().clone())
    }

    fn repeats_last_body_at_end(&self, found: &Continuation, format: Style) -> bool {
        self.ending.get()
            && found.offset == 0
            && self.last_body.borrow().as_ref().is_some_and(|last| {
                found.remaining == last.len
                    && matching_body_name(&found.name, &last.name, format, last.dumpdir)
            })
    }
}

fn matching_body_name(found: &Path, expected: &Path, format: Style, dumpdir: bool) -> bool {
    matching_name(found, expected, format)
        || dumpdir && {
            // GNU tar can drop the trailing slash from a dumpdir's continuation
            // even though the member header still has it.
            let found = found.as_os_str().as_bytes();
            let expected = expected.as_os_str().as_bytes();
            found.strip_suffix(b"/").unwrap_or(found)
                == expected.strip_suffix(b"/").unwrap_or(expected)
        }
}

fn matching_name(found: &Path, expected: &Path, format: Style) -> bool {
    let found = found.as_os_str().as_bytes();
    let expected = expected.as_os_str().as_bytes();
    found == expected || format == Style::Gnu && found.len() == 100 && expected.starts_with(found)
}

fn append_header(out: &mut Vec<u8>, header: &mut Header) {
    header.set_cksum();
    out.extend_from_slice(header.as_bytes());
}

#[derive(Clone)]
pub struct Label {
    pub name: std::ffi::OsString,
    pub mtime: u64,
}

impl Label {
    pub(crate) fn decode(header: &Header, pax: Option<&Pax>) -> Result<Option<Self>> {
        let name = if let Some(pax) = pax {
            pax.get(b"GNU.volume.label")
        } else if header.entry_type().as_byte() == b'V' {
            let name = &header.as_old().name;
            Some(
                &name[..name
                    .iter()
                    .position(|&byte| byte == 0)
                    .unwrap_or(name.len())],
            )
        } else {
            None
        };
        name.map(|bytes| {
            ensure!(!bytes.contains(&0), "NUL in a volume label");
            Ok(Self {
                name: OsStr::from_bytes(bytes).to_os_string(),
                mtime: reader::header_timestamp(header)
                    .map_or(0, |time| time.unix_seconds().max(0) as u64),
            })
        })
        .transpose()
    }
}

pub(crate) fn encode(
    part: Option<&Continuation>,
    style: Style,
    number: u64,
    label: Option<&Label>,
    options: &super::PaxOptions,
) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    match style {
        Style::Gnu => {
            if let Some(label) = label {
                let name = label.name.as_os_str().as_bytes();
                let mut header = Header::new_old();
                ensure!(
                    name.len() < header.as_old().name.len(),
                    "volume label exceeds the header name field"
                );
                header.as_old_mut().name[..name.len()].copy_from_slice(name);
                header.set_entry_type(EntryType::new(b'V'));
                header.set_mtime(label.mtime);
                append_header(&mut out, &mut header);
            }
            let Some(part) = part else { return Ok(out) };
            let name = part.name.as_os_str().as_bytes();
            // GNU tar's continuation record does not carry the old GNU magic.
            let mut header = Header::new_gnu();
            let n = name.len().min(100);
            header.as_old_mut().name[..n].copy_from_slice(&name[..n]);
            header.set_entry_type(EntryType::new(b'M'));
            header.set_size(part.remaining);
            let mut number = Header::new_old();
            number.set_size(part.offset);
            header
                .as_gnu_mut()
                .unwrap()
                .offset
                .copy_from_slice(&number.as_old().size);
            header.as_mut_bytes()[257..265].fill(0);
            append_header(&mut out, &mut header);
        }
        Style::Pax => {
            let mut fields = Vec::new();
            if let Some(label) = label {
                fields.push((
                    b"GNU.volume.label".to_vec(),
                    label.name.as_os_str().as_bytes().to_vec(),
                ));
            }
            if let Some(part) = part {
                fields.extend([
                    (
                        b"GNU.volume.filename".to_vec(),
                        part.name.as_os_str().as_bytes().to_vec(),
                    ),
                    (
                        b"GNU.volume.size".to_vec(),
                        part.remaining.to_string().into_bytes(),
                    ),
                    (
                        b"GNU.volume.offset".to_vec(),
                        part.offset.to_string().into_bytes(),
                    ),
                ]);
            }
            let pax = options.create_global(fields, number == 1);
            let name = options.header_name(None, number);
            let time =
                options.header_time(false, label.map_or(options.start_time, |label| label.mtime));
            append_pax_header(&mut out, &pax, EntryType::XGlobalHeader, &name, time)?;

            // A normal header makes this part readable on its own as well.
            // The original pathname and full-size validation come from the
            // global PAX keys, not from this generated chunk filename.
            let Some(part) = part else { return Ok(out) };
            let mut chunk = Header::new_ustar();
            chunk.set_entry_type(EntryType::Regular);
            chunk.set_path(format!("./GNUFileParts/part.{number}"))?;
            chunk.set_mode(0o644);
            // GNU tar writes a local PAX header for the generated piece.
            // Its blocks also count against the physical volume capacity.
            let mut fields = vec![
                (b"atime".to_vec(), b"0".to_vec()),
                (b"ctime".to_vec(), b"0".to_vec()),
            ];
            if part.remaining > 0o77777777777 {
                fields.push((b"size".to_vec(), part.remaining.to_string().into_bytes()));
                chunk.set_size(0);
            } else {
                chunk.set_size(part.remaining);
            }
            append_pax_header(
                &mut out,
                &options.create_local(fields),
                EntryType::XHeader,
                &options.header_name(Some(Path::new(&format!("GNUFileParts/part.{number}"))), 0),
                options.header_time(true, 0),
            )?;
            append_header(&mut out, &mut chunk);
        }
        _ => bail!("GNU features wanted on incompatible archive format"),
    }
    Ok(out)
}

fn append_pax_header(
    out: &mut Vec<u8>,
    fields: &Pax,
    kind: EntryType,
    name: &[u8],
    time: u64,
) -> Result<()> {
    let payload = pax_bytes(fields)?;
    if payload.is_empty() {
        return Ok(());
    }
    let header = super::pax_header(kind, name, payload.len(), time);
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(&payload);
    out.resize(out.len().next_multiple_of(BLOCK as usize), 0);
    Ok(())
}

pub(crate) struct FirstBlock {
    header: Header,
    global: Option<(Vec<u8>, Pax)>,
}

impl FirstBlock {
    pub(crate) fn read(input: &mut dyn Read) -> Result<Self> {
        let mut header = Header::new_old();
        ensure!(
            reader::exact_or_eof(input, header.as_mut_bytes())?,
            "This does not look like a tar archive"
        );
        Self::decode(input, header)
    }

    fn decode(input: &mut dyn Read, header: Header) -> Result<Self> {
        if !header.as_bytes().iter().all(|&byte| byte == 0) {
            reader::header_checksum(&header)?;
        }
        let global = if header.entry_type() == EntryType::XGlobalHeader {
            let data = reader::extension(input, header.entry_size()?)?;
            let pax = Pax::from_bytes(&data)?;
            Some((data, pax))
        } else {
            None
        };
        Ok(Self { header, global })
    }

    pub(crate) fn label(&self) -> Result<Option<Label>> {
        Label::decode(&self.header, self.global.as_ref().map(|(_, pax)| pax))
    }

    pub(crate) fn is_legacy_label(&self) -> bool {
        self.header.entry_type().as_byte() == b'V'
    }

    pub(crate) fn label_fields(&self) -> Pax {
        self.global
            .as_ref()
            .map_or_else(Pax::default, |(_, pax)| pax.for_gnu_label())
    }

    pub(crate) fn has_member(&self, input: &mut dyn Read) -> Result<bool> {
        let extension = |header: &Header| {
            matches!(
                header.entry_type(),
                EntryType::XHeader
                    | EntryType::XGlobalHeader
                    | EntryType::GNULongLink
                    | EntryType::GNULongName
            )
        };
        if !extension(&self.header) {
            return Ok(self.header.as_bytes().iter().any(|&byte| byte != 0));
        }
        if self.global.is_none() {
            reader::extension(input, self.header.entry_size()?)?;
        }
        let mut header = Header::new_old();
        while reader::exact_or_eof(input, header.as_mut_bytes())? {
            if header.as_bytes().iter().all(|&byte| byte == 0) {
                return Ok(false);
            }
            reader::header_checksum(&header)?;
            if !extension(&header) {
                return Ok(true);
            }
            reader::extension(input, header.entry_size()?)?;
        }
        Ok(false)
    }

    pub(crate) fn replay(&self) -> Vec<u8> {
        let mut bytes = self.header.as_bytes().to_vec();
        if let Some((data, _)) = &self.global {
            bytes.extend_from_slice(data);
            bytes.resize(bytes.len().next_multiple_of(BLOCK as usize), 0);
        }
        bytes
    }
}

fn name_from(bytes: &[u8]) -> PathBuf {
    PathBuf::from(OsStr::from_bytes(bytes))
}

fn read_header(input: &mut dyn Read) -> Result<Header> {
    let mut header = Header::new_old();
    input.read_exact(header.as_mut_bytes())?;
    Ok(header)
}

pub(crate) fn header_style(header: &Header) -> Style {
    if matches!(
        header.entry_type(),
        EntryType::XHeader | EntryType::XGlobalHeader
    ) {
        Style::Pax
    } else if header.as_gnu().is_some() || header.entry_type().as_byte() == b'V' {
        Style::Gnu
    } else if header.as_ustar().is_some() {
        Style::Ustar
    } else {
        Style::V7
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PrefixPosition {
    First,
    EditStart,
    Next,
}

pub(crate) enum Prefix {
    Replay(Vec<u8>, Option<Style>),
    Detached(Style, Option<Label>),
}

// Skip only the compact data actually stored here. The logical offset can
// count holes in a sparse file and does not identify an on-media position.
fn skip_detached(input: &mut dyn Read, part: &Continuation) -> Result<()> {
    ensure!(
        part.remaining != 0,
        "ambiguous empty archive continuation; supply the first volume"
    );
    let mut padded = part
        .remaining
        .checked_add((BLOCK - part.remaining % BLOCK) % BLOCK)
        .context("archive continuation size overflow")?;
    if part.offset == 0 {
        let first = read_header(input).context("reading detached archive continuation")?;
        // GNU can use an offset-zero marker before a pending header, or
        // repeat one in front of a zero block when closing the archive.
        // Without the previous volume, neither is safely distinguishable
        // from payload that happens to look like that block.
        ensure!(
            first.as_bytes().iter().any(|&byte| byte != 0)
                && reader::header_checksum(&first).is_err(),
            "ambiguous archive continuation; supply the first volume"
        );
        padded -= BLOCK;
    }
    ensure!(
        crate::copy(&mut input.take(padded), &mut io::sink())? == padded,
        "truncated archive continuation; supply the first volume"
    );
    Ok(())
}

// Parse (but don't emit) the physical prefix at a volume boundary. Return
// any ordinary first block untouched for the normal archive parser.
pub(crate) fn prefix(
    input: &mut dyn Read,
    expected: Option<&Continuation>,
    tracking: &Tracking,
    position: PrefixPosition,
    check_label: impl FnOnce(Option<&Label>) -> Result<()>,
) -> Result<Prefix> {
    let switching = position == PrefixPosition::Next;
    let metadata_boundary = switching
        && (tracking.reading_extension.get() || tracking.reading_sparse_map.borrow().is_some());
    let transport_header = |header: &Header| {
        matches!(header.entry_type().as_byte(), b'V' | b'M' | b'g')
            && reader::header_checksum(header).is_ok()
    };
    let first_block = if metadata_boundary {
        let header = read_header(input)?;
        if !transport_header(&header) {
            // The previous volume ended in a GNU long field or PAX
            // extension. This block belongs to that payload, not a header.
            check_label(None)?;
            tracking.current_label.replace(None);
            tracking.enter_next_volume();
            return Ok(Prefix::Replay(header.as_bytes().to_vec(), None));
        }
        FirstBlock::decode(input, header)
    } else {
        FirstBlock::read(input)
    }
    .context("reading first block of archive volume")?;
    let mut label = first_block.label()?;
    check_label(label.as_ref())?;
    if switching {
        tracking.current_label.replace(label.take());
        tracking.enter_next_volume();
    }
    let labelled = first_block.is_legacy_label();
    let FirstBlock {
        mut header,
        mut global,
    } = first_block;
    if labelled && switching {
        let next = if metadata_boundary {
            let block = read_header(input)?;
            if !transport_header(&block) {
                return Ok(Prefix::Replay(block.as_bytes().to_vec(), Some(Style::Gnu)));
            }
            FirstBlock::decode(input, block)?
        } else {
            FirstBlock::read(input)?
        };
        header = next.header;
        global = next.global;
    } else if labelled && position == PrefixPosition::EditStart {
        let mut next = Header::new_old();
        let found = reader::exact_or_eof(input, next.as_mut_bytes())?;
        if !found || next.entry_type().as_byte() != b'M' {
            let mut replay = header.as_bytes().to_vec();
            if found {
                replay.extend_from_slice(next.as_bytes());
            }
            return Ok(Prefix::Replay(replay, Some(Style::Gnu)));
        }
        header = next;
    }
    let mut actual = None;
    let mut format = None;
    match header.entry_type().as_byte() {
        b'M' if position != PrefixPosition::First => {
            reader::header_checksum(&header)?;
            let name = &header.as_old().name;
            let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
            let name = name_from(&name[..end]);
            let remaining = header.entry_size()?;
            // This field uses the same octal or base-256 encoding as size.
            let mut number = Header::new_old();
            number
                .as_old_mut()
                .size
                .copy_from_slice(&header.as_bytes()[369..381]);
            let offset = number.entry_size()?;
            actual = Some(Continuation {
                name,
                remaining,
                offset,
            });
            format = Some(Style::Gnu);
        }
        b'g' => {
            let (data, pax) = global.context("missing PAX volume global header")?;
            let file = pax.get(b"GNU.volume.filename");
            if let Some(file) = file {
                ensure!(
                    position != PrefixPosition::First,
                    "archive starts with a continuation; supply the first volume"
                );
                tracking.remember_globals(&pax);
                let number = |key: &[u8]| {
                    reader::decimal(pax.get(key).context("missing PAX continuation field")?)
                };
                let remaining = number(b"GNU.volume.size")?;
                let offset = number(b"GNU.volume.offset")?;
                actual = Some(Continuation {
                    name: name_from(file),
                    remaining,
                    offset,
                });
                let mut chunk = read_header(input)?;
                let mut chunk_size = None;
                loop {
                    reader::header_checksum(&chunk)?;
                    match chunk.entry_type() {
                        EntryType::XHeader => {
                            ensure!(chunk_size.is_none(), "duplicate PAX volume chunk header");
                            let ext =
                                Pax::from_bytes(&reader::extension(input, chunk.entry_size()?)?)?;
                            chunk_size = Some(ext.get(b"size").map(reader::decimal).transpose()?);
                        }
                        EntryType::GNULongName => {
                            reader::extension(input, chunk.entry_size()?)?;
                        }
                        _ => break,
                    }
                    chunk = read_header(input)?;
                }
                ensure!(
                    chunk.entry_type().is_file()
                        && chunk_size
                            .flatten()
                            .map_or_else(|| chunk.entry_size(), Ok)?
                            == remaining,
                    "PAX volume chunk has the wrong size or type"
                );
                format = Some(Style::Pax);
            } else {
                ensure!(expected.is_none(), "PAX volume is missing its continuation");
                if switching
                    && (tracking.ending.get()
                        || pax.records().all(|(key, _)| key == b"GNU.volume.label"))
                {
                    // A labelled volume can start between the two archive
                    // end blocks, so its transport label must not reach walk().
                    tracking.remember_globals(&pax);
                    return Ok(Prefix::Replay(Vec::new(), Some(Style::Pax)));
                }
                let mut prefix = header.as_bytes().to_vec();
                prefix.extend_from_slice(&data);
                prefix.resize(prefix.len().next_multiple_of(BLOCK as usize), 0);
                return Ok(Prefix::Replay(prefix, Some(Style::Pax)));
            }
        }
        _ => {}
    }

    if let Some(found) = actual
        .as_ref()
        .filter(|_| position == PrefixPosition::EditStart)
    {
        let style = format.context("missing archive continuation format")?;
        skip_detached(input, found)?;
        return Ok(Prefix::Detached(style, label));
    }
    match (expected, actual) {
        (Some(wanted), Some(found)) => {
            let dumpdir = tracking
                .body
                .borrow()
                .as_ref()
                .is_some_and(|body| body.dumpdir);
            ensure!(
                matching_body_name(&found.name, &wanted.name, format.unwrap(), dumpdir),
                "{} is not continued on this volume",
                wanted.name.display()
            );
            ensure!(
                found.offset == wanted.offset && found.remaining == wanted.remaining
                    || tracking.accepts_sparse_start(wanted, &found),
                "archive volume is out of sequence for {} (expected offset {}, remaining {}; got offset {}, remaining {})",
                wanted.name.display(),
                wanted.offset,
                wanted.remaining,
                found.offset,
                found.remaining,
            );
            Ok(Prefix::Replay(Vec::new(), format))
        }
        (Some(wanted), None) => bail!("{} is not continued on this volume", wanted.name.display()),
        (None, Some(found)) if tracking.repeats_last_body_at_end(&found, format.unwrap()) => {
            // GNU tar can carry the last member's saved continuation over
            // when a labeled volume starts between the two zero blocks.
            // The member is already complete; only its stale prefix repeats.
            Ok(Prefix::Replay(Vec::new(), format))
        }
        (None, Some(found)) if found.remaining == 0 && found.offset == 0 => {
            // GNU tar can include a zero-size marker immediately before an
            // empty member when its header falls at a volume boundary.
            Ok(Prefix::Replay(Vec::new(), format))
        }
        (None, Some(found)) => {
            let style = format.unwrap();
            if let Some((name, total)) = tracking.reading_sparse_map.borrow().as_ref() {
                ensure!(
                    matching_name(&found.name, name, style)
                        && found.offset.checked_add(found.remaining) == Some(*total),
                    "volume continuation does not match sparse map for {}",
                    name.display()
                );
                if found.offset == 0 {
                    return Ok(Prefix::Replay(Vec::new(), format));
                }
            }
            // GNU tar can put a continuation before the member's actual
            // header if an extension block crosses the media boundary.
            let mut upcoming = tracking.upcoming.borrow_mut();
            let candidate = (found, style);
            ensure!(
                upcoming.as_ref().is_none_or(|part| *part == candidate),
                "conflicting upcoming volume continuation"
            );
            *upcoming = Some(candidate);
            Ok(Prefix::Replay(Vec::new(), format))
        }
        (None, None) => {
            ensure!(
                position != PrefixPosition::First || header.entry_type().as_byte() != b'M',
                "archive starts with a continuation; supply the first volume"
            );
            Ok(Prefix::Replay(
                header.as_bytes().to_vec(),
                Some(header_style(&header)),
            ))
        }
    }
}

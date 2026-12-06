//! Index and copy whole tar record ranges, keeping extension and metadata bytes intact.
use crate::codec::Filter;
use crate::tarball::IndexedMember;
use anyhow::{Context, Result, ensure};
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;

pub struct Indexed {
    file: File,
    pub members: Vec<IndexedMember>,
}

impl Indexed {
    pub(crate) fn captured(file: File, members: Vec<IndexedMember>) -> Self {
        Self { file, members }
    }

    pub fn read(
        path: &Path,
        index: impl FnOnce(&mut BufReader<File>, u64) -> Result<Vec<IndexedMember>>,
    ) -> Result<Self> {
        let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        let meta = file.metadata()?;
        ensure!(meta.is_file(), "archive modification needs a regular file");
        let len = meta.len();
        let mut reader = BufReader::new(file);
        let members = index(&mut reader, len)?;
        Ok(Self {
            file: reader.into_inner(),
            members,
        })
    }

    pub fn copy(&mut self, out: &mut dyn Write, keep: impl Fn(usize) -> bool) -> Result<()> {
        for (i, member) in self.members.iter().enumerate() {
            if keep(i) {
                self.file.seek(SeekFrom::Start(member.start))?;
                let span = member.end - member.start;
                let count = crate::copy(&mut (&mut self.file).take(span), out)?;
                ensure!(span == count, "archive changed while it was being read");
            }
        }
        Ok(())
    }
}

pub(crate) enum Tail {
    Local,
    Remote,
}

pub(crate) fn scan<R: Read + Seek>(
    file: &mut BufReader<R>,
    len: u64,
    tail: Tail,
    index: impl FnOnce(&mut BufReader<R>) -> Result<Vec<IndexedMember>>,
) -> Result<Vec<IndexedMember>> {
    file.rewind()?;
    let mut prefix = [0u8; 8];
    if len >= prefix.len() as u64 {
        file.read_exact(&mut prefix)?;
        ensure!(
            Filter::detect(&prefix) == Filter::None,
            "cannot modify a compressed archive"
        );
        file.rewind()?;
    }
    let members = index(file)?;
    if len == 0 {
        return Ok(members);
    }
    let end = members.last().map_or(0, |member| member.end);
    ensure!(
        len - end >= 1024,
        "archive is missing end-of-archive blocks"
    );
    file.seek(SeekFrom::Start(end))?;
    let mut trailer = [0; 1024];
    file.read_exact(&mut trailer)?;
    ensure!(
        trailer.iter().all(|&b| b == 0),
        "invalid end-of-archive blocks"
    );
    if matches!(tail, Tail::Local) {
        // The local replacement writer should not discard a second archive
        // after the first. RMT can't truncate and GNU tar can leave the old
        // tail in place after shrinking a remote archive.
        let mut buffer = [0; 16384];
        loop {
            let n = file.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            ensure!(
                buffer[..n].iter().all(|&b| b == 0),
                "unexpected data after end of archive"
            );
        }
    }
    Ok(members)
}

pub struct Output<'a> {
    inner: &'a mut dyn Write,
    count: u64,
}

impl<'a> Output<'a> {
    pub fn new(inner: &'a mut dyn Write) -> Self {
        Self::at(inner, 0)
    }

    pub fn at(inner: &'a mut dyn Write, count: u64) -> Self {
        Self { inner, count }
    }

    pub fn end_blocks(&mut self) -> io::Result<()> {
        self.write_all(&[0; 1024])
    }

    pub fn blocks_written(&self) -> u64 {
        self.count / 512
    }

    pub fn pad_record_from(&mut self, record: usize, origin: u64) -> Result<()> {
        let record = record as u64;
        let padding = (record - (self.count - origin) % record) % record;
        crate::copy(&mut io::repeat(0).take(padding), self)?;
        Ok(())
    }
}

impl Write for Output<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(bytes)?;
        self.count = self
            .count
            .checked_add(n as u64)
            .ok_or_else(|| io::Error::other("archive offset overflow"))?;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

pub(crate) struct Replacement<'a> {
    path: &'a Path,
    existing_permissions: Option<fs::Permissions>,
    temp: Option<tempfile::NamedTempFile>,
}

impl<'a> Replacement<'a> {
    pub(crate) fn new(path: &'a Path) -> Result<Self> {
        let existing_permissions = match fs::symlink_metadata(path) {
            Ok(meta) => {
                ensure!(
                    meta.is_file(),
                    "archive modification needs a regular file, not a symlink or device"
                );
                Some(meta.permissions())
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        Ok(Self {
            path,
            existing_permissions,
            temp: None,
        })
    }

    fn file(&mut self) -> io::Result<&mut File> {
        if self.temp.is_none() {
            self.temp = Some(tempfile::NamedTempFile::new_in(crate::parent_of(
                self.path,
            ))?);
        }
        Ok(self.temp.as_mut().unwrap().as_file_mut())
    }

    pub(crate) fn publish(mut self) -> Result<()> {
        self.file()?.flush()?;
        let temp = self.temp.unwrap();
        if let Some(permissions) = self.existing_permissions {
            temp.as_file().set_permissions(permissions)?;
            temp.persist(self.path)?;
        } else {
            temp.persist_noclobber(self.path)?;
        }
        Ok(())
    }
}

impl Write for Replacement<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        self.file()?.write(data)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.temp
            .as_mut()
            .map_or(Ok(()), |file| file.as_file_mut().flush())
    }
}

pub fn replace(path: &Path, write: impl FnOnce(&mut File) -> Result<bool>) -> Result<()> {
    let mut replacement = Replacement::new(path)?;
    if write(replacement.file()?)? {
        replacement.publish()?;
    }
    Ok(())
}

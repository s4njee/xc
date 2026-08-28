use crate::format::Codec as FormatCodec;
use std::io::{self, Read, Write};

pub mod gzip;
pub mod xz;
pub mod zstd;

#[derive(Debug, Clone)]
pub struct Tuning {
    pub level: i32,
    pub threads: u32,
    pub long: Option<u32>,
}

/// Stream codec. Does not apply to the 7z path (see plan.md §5).
pub trait Codec {
    #[allow(dead_code)]
    fn encoder(&self, w: Box<dyn Write + Send>, opts: &Tuning)
    -> io::Result<Box<dyn Write + Send>>;
    fn decoder(&self, r: Box<dyn Read + Send>) -> io::Result<Box<dyn Read + Send>>;
}

pub struct Zstd;
pub struct Gzip;
pub struct Xz;

impl Codec for Zstd {
    fn encoder(
        &self,
        w: Box<dyn Write + Send>,
        opts: &Tuning,
    ) -> io::Result<Box<dyn Write + Send>> {
        let enc = zstd::encoder(w, opts)?;
        Ok(Box::new(enc.auto_finish()))
    }

    fn decoder(&self, r: Box<dyn Read + Send>) -> io::Result<Box<dyn Read + Send>> {
        Ok(Box::new(zstd::decoder(r)?))
    }
}

impl Codec for Gzip {
    fn encoder(
        &self,
        w: Box<dyn Write + Send>,
        opts: &Tuning,
    ) -> io::Result<Box<dyn Write + Send>> {
        Ok(Box::new(gzip::encoder(w, opts)))
    }

    fn decoder(&self, r: Box<dyn Read + Send>) -> io::Result<Box<dyn Read + Send>> {
        Ok(Box::new(gzip::decoder(r)))
    }
}

impl Codec for Xz {
    fn encoder(
        &self,
        w: Box<dyn Write + Send>,
        opts: &Tuning,
    ) -> io::Result<Box<dyn Write + Send>> {
        Ok(Box::new(xz::encoder(w, opts)?))
    }

    fn decoder(&self, r: Box<dyn Read + Send>) -> io::Result<Box<dyn Read + Send>> {
        Ok(Box::new(xz::decoder(r)))
    }
}

/// Decode a compressed stream. Identity for `Codec::None`.
pub fn decoder(
    codec: FormatCodec,
    reader: Box<dyn Read + Send>,
) -> io::Result<Box<dyn Read + Send>> {
    match codec {
        FormatCodec::Zstd => Zstd.decoder(reader),
        FormatCodec::Gzip => Gzip.decoder(reader),
        FormatCodec::Xz => Xz.decoder(reader),
        FormatCodec::None => Ok(reader),
    }
}

/// Typed encoder so create can `finish()` and recover the inner `BufWriter<File>`.
pub enum EncodeWriter<W: Write> {
    Identity(W),
    Zstd(::zstd::stream::write::Encoder<'static, W>),
    Gzip(flate2::write::GzEncoder<W>),
    Xz(liblzma::write::XzEncoder<W>),
}

impl<W: Write> EncodeWriter<W> {
    pub fn new(codec: FormatCodec, writer: W, opts: &Tuning) -> io::Result<Self> {
        match codec {
            FormatCodec::None => Ok(Self::Identity(writer)),
            FormatCodec::Zstd => Ok(Self::Zstd(zstd::encoder(writer, opts)?)),
            FormatCodec::Gzip => Ok(Self::Gzip(gzip::encoder(writer, opts))),
            FormatCodec::Xz => Ok(Self::Xz(xz::encoder(writer, opts)?)),
        }
    }

    pub fn finish(self) -> io::Result<W> {
        match self {
            Self::Identity(w) => Ok(w),
            Self::Zstd(e) => e.finish(),
            Self::Gzip(e) => e.finish(),
            Self::Xz(e) => e.finish(),
        }
    }
}

impl<W: Write> Write for EncodeWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Identity(w) => w.write(buf),
            Self::Zstd(w) => w.write(buf),
            Self::Gzip(w) => w.write(buf),
            Self::Xz(w) => w.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Identity(w) => w.flush(),
            Self::Zstd(w) => w.flush(),
            Self::Gzip(w) => w.flush(),
            Self::Xz(w) => w.flush(),
        }
    }
}

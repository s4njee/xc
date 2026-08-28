use super::Tuning;
use liblzma::stream::{Check, MtStreamBuilder};
use liblzma::write::XzEncoder;
use std::io::{self, Read, Write};

pub fn encoder<W: Write>(writer: W, opts: &Tuning) -> io::Result<XzEncoder<W>> {
    let level = opts.level.clamp(0, 9) as u32;
    if opts.threads > 1 {
        match MtStreamBuilder::new()
            .threads(opts.threads)
            .preset(level)
            .check(Check::Crc64)
            .encoder()
        {
            Ok(stream) => return Ok(XzEncoder::new_stream(writer, stream)),
            Err(e) => {
                eprintln!(
                    "xc: warning: xz multithreaded encoder unavailable ({e}); using 1 thread"
                );
            }
        }
    }
    Ok(XzEncoder::new(writer, level))
}

pub fn decoder<R: Read>(reader: R) -> liblzma::read::XzDecoder<R> {
    liblzma::read::XzDecoder::new(reader)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::MAGIC_XZ;

    #[test]
    fn writes_xz_magic() {
        let mut enc = encoder(
            Vec::new(),
            &Tuning {
                level: 1,
                threads: 1,
                long: None,
            },
        )
        .unwrap();
        enc.write_all(b"hello xz").unwrap();
        let out = enc.finish().unwrap();
        assert_eq!(&out[..6], MAGIC_XZ);
    }

    #[test]
    fn round_trip_and_mt() {
        let mut enc = encoder(
            Vec::new(),
            &Tuning {
                level: 1,
                threads: 2,
                long: None,
            },
        )
        .unwrap();
        enc.write_all(b"payload").unwrap();
        let compressed = enc.finish().unwrap();
        let mut dec = decoder(compressed.as_slice());
        let mut out = Vec::new();
        dec.read_to_end(&mut out).unwrap();
        assert_eq!(out, b"payload");
    }
}

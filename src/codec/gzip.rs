use super::Tuning;
use flate2::Compression;
use flate2::read::MultiGzDecoder;
use flate2::write::GzEncoder;
use std::io::{Read, Write};

pub fn encoder<W: Write>(writer: W, opts: &Tuning) -> GzEncoder<W> {
    let level = opts.level.clamp(0, 9) as u32;
    GzEncoder::new(writer, Compression::new(level))
}

pub fn decoder<R: Read>(reader: R) -> MultiGzDecoder<R> {
    MultiGzDecoder::new(reader)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::MAGIC_GZIP;

    #[test]
    fn writes_gzip_magic() {
        let mut enc = encoder(
            Vec::new(),
            &Tuning {
                level: 3,
                threads: 1,
                long: None,
                extreme: false,
                block_size: None,
            },
        );
        enc.write_all(b"hello gzip").unwrap();
        let out = enc.finish().unwrap();
        assert_eq!(&out[..2], MAGIC_GZIP);
    }

    #[test]
    fn round_trip() {
        let mut enc = encoder(
            Vec::new(),
            &Tuning {
                level: 6,
                threads: 1,
                long: None,
                extreme: false,
                block_size: None,
            },
        );
        enc.write_all(b"payload").unwrap();
        let compressed = enc.finish().unwrap();
        let mut dec = decoder(compressed.as_slice());
        let mut out = Vec::new();
        dec.read_to_end(&mut out).unwrap();
        assert_eq!(out, b"payload");
    }
}

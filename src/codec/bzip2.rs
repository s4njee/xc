use super::Tuning;
use std::io::{Read, Write};

pub fn encoder<W: Write>(writer: W, opts: &Tuning) -> ::bzip2::write::BzEncoder<W> {
    let level = ::bzip2::Compression::new(opts.level.clamp(1, 9) as u32);
    ::bzip2::write::BzEncoder::new(writer, level)
}

pub fn decoder<R: Read>(reader: R) -> ::bzip2::read::MultiBzDecoder<R> {
    ::bzip2::read::MultiBzDecoder::new(reader)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::MAGIC_BZIP2;

    #[test]
    fn writes_bzip2_magic_and_round_trips() {
        let mut encoder = encoder(
            Vec::new(),
            &Tuning {
                level: 3,
                threads: 1,
                long: None,
                extreme: false,
                block_size: None,
            },
        );
        encoder.write_all(b"hello bzip2").unwrap();
        let compressed = encoder.finish().unwrap();
        assert_eq!(&compressed[..3], MAGIC_BZIP2);
        let mut decoder = decoder(compressed.as_slice());
        let mut output = Vec::new();
        decoder.read_to_end(&mut output).unwrap();
        assert_eq!(output, b"hello bzip2");
    }
}

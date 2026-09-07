use super::Tuning;
use std::io::{self, BufReader, Read, Write};

pub fn decoder<R: Read>(
    reader: R,
) -> io::Result<zstd::stream::read::Decoder<'static, BufReader<R>>> {
    zstd::stream::read::Decoder::new(reader)
}

pub fn encoder<W: Write>(
    writer: W,
    opts: &Tuning,
) -> io::Result<zstd::stream::write::Encoder<'static, W>> {
    let mut enc = zstd::stream::write::Encoder::new(writer, opts.level)?;
    enc.include_checksum(true)?;
    if opts.threads > 1
        && let Err(e) = enc.multithread(opts.threads)
    {
        eprintln!(
            "xc: warning: zstd library is single-threaded; -T{} ignored ({e})",
            opts.threads
        );
    }
    if let Some(log) = opts.long {
        enc.long_distance_matching(true)?;
        enc.window_log(log)?;
    }
    Ok(enc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_zstd_magic() {
        let mut enc = encoder(
            Vec::new(),
            &Tuning {
                level: 3,
                threads: 1,
                long: None,
                extreme: false,
                block_size: None,
            },
        )
        .unwrap();
        enc.write_all(b"hello xc").unwrap();
        let out = enc.finish().unwrap();
        assert_eq!(&out[..4], &[0x28, 0xB5, 0x2F, 0xFD]);
    }

    #[test]
    fn multithread_does_not_fail() {
        let mut enc = encoder(
            Vec::new(),
            &Tuning {
                level: 3,
                threads: 2,
                long: Some(27),
                extreme: false,
                block_size: None,
            },
        )
        .unwrap();
        enc.write_all(b"abc").unwrap();
        let out = enc.finish().unwrap();
        assert!(out.len() >= 4);
    }
}

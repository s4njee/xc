use super::Tuning;
use liblzma::stream::{Check, MtStreamBuilder};
use liblzma::write::XzEncoder;
use std::io::{self, Read, Write};

/// LZMA2 dictionary size for a preset, as `xz` defines it.
///
/// Block size and per-thread memory are both derived from this, so it has to
/// be known here rather than left to liblzma.
const fn dict_size(level: u32) -> u64 {
    match level {
        0 => 256 * 1024,
        1 => 1024 * 1024,
        2 => 2 * 1024 * 1024,
        3 => 4 * 1024 * 1024,
        4 => 4 * 1024 * 1024,
        5 => 8 * 1024 * 1024,
        6 => 8 * 1024 * 1024,
        7 => 16 * 1024 * 1024,
        8 => 32 * 1024 * 1024,
        _ => 64 * 1024 * 1024,
    }
}

/// Uncompressed bytes per `.xz` block in multithreaded mode.
///
/// This is `3 * dict_size`, which is both liblzma's own default and what the
/// `xz` CLI uses, so `xc pack --format tar.xz -TN` stays comparable with
/// `tar | xz -TN`. It is a measured choice rather than an inherited one: see
/// SHIP-BACKLOG.md S18 for the curve, and for why no constant is right for
/// every input.
///
/// It decides three things at once. Each block restarts the dictionary, so
/// smaller blocks cost compression; parallelism is capped at
/// `input_size / block_size`, so larger blocks cost threads; and memory is
/// roughly `5.5 * block_size` per worker, so at preset 9 (192 MiB blocks) 32
/// workers want about 33 GiB.
///
/// `XC_XZ_BLOCK_SIZE` overrides it, in bytes or with a `k`/`M`/`G` suffix.
pub fn block_size(level: i32) -> u64 {
    resolved_block_size(level.clamp(0, 9) as u32)
}

fn resolved_block_size(level: u32) -> u64 {
    if let Ok(raw) = std::env::var("XC_XZ_BLOCK_SIZE")
        && let Some(value) = crate::plan::parse_human_bytes(&raw)
    {
        return value as u64;
    }
    // Measured default; see SHIP-BACKLOG.md S18.
    3 * dict_size(level)
}

/// Approximate peak resident memory for a multithreaded encode.
///
/// liblzma documents "about 3 * block_size" per worker, but that covers its
/// own buffers, not the input queue and output backlog around them. Measured
/// on `freya.local` (see SHIP-BACKLOG.md S18) the real figure is 4.2-5.5 times
/// block size per worker, so this uses the top of that range. At preset 6 and
/// 32 threads it reports 4.12 GiB against a measured 4.10 GiB; at lower thread
/// counts it runs about 12% under, because there is a fixed cost per encode
/// this does not model. It is an order-of-magnitude warning, not a budget.
///
/// It deliberately ignores the block cap. An input smaller than
/// `threads * block_size` cannot fill every worker, so fewer are allocated and
/// the real peak is lower -- at preset 9 on a 1.1 GiB corpus, 8 threads and 16
/// threads both peaked near 4.8 GiB against the 8.25 GiB this reports for
/// eight. Predicting that needs the input size, which a streaming pack does
/// not have when the encoder is built.
pub fn estimated_memory(level: i32, threads: u32) -> u64 {
    block_size(level) * 11 / 2 * threads.max(1) as u64
}

pub fn encoder<W: Write>(writer: W, opts: &Tuning) -> io::Result<XzEncoder<W>> {
    let level = opts.level.clamp(0, 9) as u32;
    let preset = level
        | if opts.extreme {
            liblzma::stream::PRESET_EXTREME
        } else {
            0
        };
    if opts.threads > 1 {
        match MtStreamBuilder::new()
            .threads(opts.threads)
            .block_size(
                opts.block_size
                    .unwrap_or_else(|| resolved_block_size(level)),
            )
            .preset(preset)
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
    Ok(XzEncoder::new(writer, preset))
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
                extreme: false,
                block_size: None,
            },
        )
        .unwrap();
        enc.write_all(b"hello xz").unwrap();
        let out = enc.finish().unwrap();
        assert_eq!(&out[..6], MAGIC_XZ);
    }

    /// Block size decides compression, parallelism and memory at once, so pin
    /// what it resolves to. The presets must match `xz`'s own dictionary
    /// sizes: matching them is what keeps `xc` and `tar | xz` comparable.
    ///
    /// The `XC_XZ_BLOCK_SIZE` override is not covered here — setting a process
    /// environment variable races every other test in this binary. It is
    /// covered end to end by `xz_block_size_env_changes_the_archive` in
    /// `tests/matrix.rs`, which sets it per-child.
    #[test]
    fn block_size_is_three_dictionaries_per_preset() {
        assert_eq!(block_size(6), 24 * 1024 * 1024);
        assert_eq!(block_size(9), 192 * 1024 * 1024);
        assert_eq!(block_size(1), 3 * 1024 * 1024);
        // Out-of-range levels clamp rather than panic.
        assert_eq!(block_size(-4), block_size(0));
        assert_eq!(block_size(22), block_size(9));

        // Memory scales with workers, and a single worker is still one block's
        // worth rather than zero.
        assert_eq!(estimated_memory(6, 32), 24 * 1024 * 1024 * 11 / 2 * 32);
        assert_eq!(estimated_memory(6, 0), estimated_memory(6, 1));
    }

    #[test]
    fn round_trip_and_mt() {
        let mut enc = encoder(
            Vec::new(),
            &Tuning {
                level: 1,
                threads: 2,
                long: None,
                extreme: false,
                block_size: None,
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

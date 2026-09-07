//! How big, and how long — answered before the job runs.
//!
//! The create dialog shows "est. 412 MB (71% smaller)" while the user is still
//! choosing a format, and it has to keep showing it while they drag the level
//! slider. That rules out compressing the tree to find out. What it does
//! instead is compress a *sample* of the tree with the exact codec and level
//! requested, and scale.
//!
//! Two honesties are built in. The result is a **range**, widened by how little
//! of the input was sampled, because a ratio from 3% of a tree is not the same
//! claim as a ratio from all of it. And the call is **bounded**: it stops when
//! the caller's budget runs out and reports what fraction it managed, rather
//! than blocking a UI thread on a directory that turned out to be a NAS mount.

use super::CreateRequest;
use super::error::EngineError;
use crate::codec::{EncodeWriter, Tuning};
use crate::format::{Codec, Container};
use serde::Serialize;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// What the estimator concluded.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Estimate {
    /// The low end of the archive-size range, in bytes.
    pub bytes_low: u64,
    /// The high end.
    pub bytes_high: u64,
    /// The midpoint — the single number to show when there is only room for
    /// one, always prefixed "est." in the UI.
    pub bytes: u64,
    /// Compressed size divided by uncompressed size, measured on the sample.
    /// Below 1.0 means the codec helped.
    pub ratio: f64,
    /// Projected wall-clock seconds for the whole job at the measured
    /// throughput. `None` when the sample was too small to time meaningfully.
    pub seconds: Option<f64>,
    /// The fraction of the source bytes that were actually compressed, 0.0 to
    /// 1.0. This is what widens the range.
    pub sampled_fraction: f64,
    /// Source bytes fed to the codec.
    pub sampled_bytes: u64,
    /// Total logical bytes found, which is a lower bound when `complete` is
    /// false.
    pub total_bytes: u64,
    /// Entries found, likewise a lower bound when `complete` is false.
    pub entries: u64,
    /// Whether the walk finished inside the budget. A `false` here means every
    /// total above is "at least".
    pub complete: bool,
}

/// The most source bytes fed to the codec, by level.
///
/// zstd 19 is roughly forty times slower than zstd 1, so a fixed cap would
/// either waste the budget at low levels or blow through it at high ones. The
/// time budget is still the real limit; this just keeps the common case from
/// reaching it.
fn sample_cap(level: i32) -> u64 {
    match level {
        level if level >= 15 => 4 << 20,
        level if level >= 10 => 8 << 20,
        _ => 16 << 20,
    }
}

/// The most bytes taken from any one file.
///
/// A cap matters because a tree is usually one enormous file and a thousand
/// small ones; without it the "sample" would be the head of the big file and
/// nothing else, and the ratio would be that file's rather than the tree's.
const PER_FILE_CAP: u64 = 256 << 10;

/// Share of the budget the walk may spend before sampling has to start. A walk
/// that eats the whole budget leaves no ratio at all, which is the one useless
/// answer.
const WALK_BUDGET_SHARE: u32 = 2;

/// Estimate the size and duration of the create `request` describes.
///
/// Returns inside `budget` (plus the cost of one chunk of compression, which
/// is bounded by the buffer size). A budget of zero still produces an answer:
/// the walk stops at once and the ratio falls back to the codec's typical one,
/// with `sampled_fraction` reporting that nothing was measured.
pub fn estimate(request: &CreateRequest, budget: Duration) -> Result<Estimate, EngineError> {
    let started = Instant::now();
    let resolved = request.resolve()?;
    let codec = ratio_proxy_codec(resolved.container, resolved.codec);
    let level = resolved.level;

    // 1. Walk, bounded. Collects file paths and sizes only; nothing is read.
    let walk_deadline = started + budget / WALK_BUDGET_SHARE;
    let mut files: Vec<(PathBuf, u64)> = Vec::new();
    let mut total_bytes = 0u64;
    let mut entries = 0u64;
    let mut complete = true;
    let options = crate::source::WalkOptions {
        dereference: request.dereference,
        exclude: &request.exclude,
        exclude_from: &[],
        // An estimate must not fail on an unreadable corner of the tree; the
        // real pack decides what a partial tree means.
        allow_partial: true,
        junk: !request.include_junk,
    };
    let walked = crate::source::walk_stream(&request.sources, &options, |entry| {
        entries += 1;
        if entry.snapshot.is_file() {
            let size = entry.snapshot.len();
            total_bytes += size;
            if size > 0 {
                files.push((entry.src.clone(), size));
            }
        }
        if Instant::now() >= walk_deadline {
            complete = false;
            // `Interrupted` is the walk's own stop signal; it is caught below
            // rather than propagated, because a truncated walk is a narrower
            // estimate, not a failure.
            return Err(crate::error::Error::Interrupted);
        }
        Ok(())
    });
    if let Err(error) = walked
        && !matches!(error, crate::error::Error::Interrupted)
    {
        return Err(EngineError::from(error));
    }

    // 2. Sample, bounded. Files are visited with a stride so the sample is
    //    spread across the tree rather than taken from whichever directory the
    //    walk happened to enter first -- a tree whose images are all in one
    //    folder would otherwise be judged by its source code.
    let cap = sample_cap(level);
    let deadline = started + budget;
    let mut sink = Counting::default();
    let mut sampled = 0u64;
    let compress_started = Instant::now();
    {
        let mut encoder = EncodeWriter::new(
            codec,
            &mut sink,
            &Tuning {
                level,
                threads: resolved.threads,
                long: request.long,
                extreme: request.extreme,
                block_size: None,
            },
        )
        .map_err(|error| EngineError::usage(format!("cannot sample with this codec: {error}")))?;
        let mut buffer = vec![0u8; 64 << 10];
        'files: for (path, _) in stride(&files) {
            if sampled >= cap || Instant::now() >= deadline {
                break;
            }
            let Ok(mut file) = std::fs::File::open(path) else {
                continue;
            };
            let mut taken = 0u64;
            loop {
                let want = PER_FILE_CAP.saturating_sub(taken).min(cap - sampled);
                if want == 0 {
                    break;
                }
                let want = want.min(buffer.len() as u64) as usize;
                let read = match file.read(&mut buffer[..want]) {
                    Ok(0) => break,
                    Ok(read) => read,
                    Err(_) => break,
                };
                if encoder.write_all(&buffer[..read]).is_err() {
                    break 'files;
                }
                taken += read as u64;
                sampled += read as u64;
                if sampled >= cap || Instant::now() >= deadline {
                    break 'files;
                }
            }
        }
        let _ = encoder.finish();
    }
    let compress_elapsed = compress_started.elapsed();

    // 3. Scale. The codec sees the tar stream, not the files, so the header
    //    and padding blocks are part of what gets compressed.
    let stream_bytes = total_bytes + container_overhead(resolved.container, entries);
    let ratio = if sampled > 0 && sink.bytes > 0 {
        sink.bytes as f64 / sampled as f64
    } else {
        typical_ratio(codec, level)
    };
    let sampled_fraction = if total_bytes == 0 {
        // Nothing to sample is not the same as nothing sampled: a tree of empty
        // files is fully understood.
        1.0
    } else {
        (sampled as f64 / total_bytes as f64).min(1.0)
    };
    let bytes = (stream_bytes as f64 * ratio).round().max(0.0) as u64;
    // The band is the honesty. Ten per cent is the floor even on a complete
    // sample, because a codec's behaviour on a concatenation of file heads is
    // not exactly its behaviour on the tar stream; everything above that is
    // paid for by what was not looked at.
    let spread = (0.10 + 0.25 * (1.0 - sampled_fraction)).clamp(0.10, 0.35);
    let seconds = (sampled > 0 && compress_elapsed > Duration::from_millis(20)).then(|| {
        let throughput = sampled as f64 / compress_elapsed.as_secs_f64();
        stream_bytes as f64 / throughput.max(1.0)
    });

    Ok(Estimate {
        bytes_low: ((bytes as f64) * (1.0 - spread)).round() as u64,
        bytes_high: ((bytes as f64) * (1.0 + spread)).round() as u64,
        bytes,
        ratio,
        seconds,
        sampled_fraction,
        sampled_bytes: sampled,
        total_bytes,
        entries,
        complete,
    })
}

/// Visit a file list with a stride that covers it end to end.
///
/// The stride is chosen so that roughly `cap / PER_FILE_CAP` files are reached
/// on the first sweep; the iterator then wraps and fills in the gaps, so a
/// generous budget still ends up reading everything.
fn stride(files: &[(PathBuf, u64)]) -> impl Iterator<Item = &(PathBuf, u64)> {
    let len = files.len();
    let step = (len / 64).max(1);
    (0..step)
        .flat_map(move |offset| (0..len).skip(offset).step_by(step))
        .filter_map(move |index| files.get(index))
}

/// Which codec's ratio stands in for a container's.
///
/// 7z and ZIP compress per member with codecs that have no `EncodeWriter` here:
/// 7z is LZMA2, which is xz's own algorithm, and ZIP is deflate, which is
/// gzip's. Sampling through the equivalent stream codec measures the same
/// compressor; what it misses is the container's per-member framing, which is
/// inside the band.
fn ratio_proxy_codec(container: Container, codec: Codec) -> Codec {
    match container {
        Container::SevenZ => Codec::Xz,
        Container::Zip => Codec::Gzip,
        _ => codec,
    }
}

/// Bytes a container adds to the stream before compression.
///
/// tar rounds every member to a 512-byte block and puts a 512-byte header in
/// front, so an average of one header plus half a block of padding per entry is
/// the right order of magnitude. On a tree of small files this is not a
/// rounding error: 100,000 empty files is 100 MB of tar before a codec sees it.
fn container_overhead(container: Container, entries: u64) -> u64 {
    match container {
        Container::Tar => entries.saturating_mul(768),
        _ => 0,
    }
}

/// The fallback when nothing could be sampled — an empty tree, a zero budget,
/// or a directory that refused every read.
///
/// Deliberately pessimistic and deliberately coarse. It exists so the caller
/// gets a number with a wide band rather than an error, and `sampled_fraction`
/// of zero is what says not to trust it.
fn typical_ratio(codec: Codec, level: i32) -> f64 {
    match codec {
        Codec::None => 1.0,
        Codec::Zstd if level >= 15 => 0.30,
        Codec::Zstd if level >= 8 => 0.34,
        Codec::Zstd => 0.40,
        Codec::Xz => 0.28,
        Codec::Bzip2 => 0.33,
        Codec::Gzip | Codec::Lz4 => 0.42,
    }
}

/// Counts what the encoder produces and throws it away.
#[derive(Default)]
struct Counting {
    bytes: u64,
}

impl Write for Counting {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.bytes += buf.len() as u64;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tar_overhead_is_charged_per_entry() {
        assert_eq!(container_overhead(Container::Tar, 1_000), 768_000);
        assert_eq!(container_overhead(Container::Zip, 1_000), 0);
    }

    #[test]
    fn the_stride_reaches_every_file() {
        let files: Vec<(PathBuf, u64)> = (0..200)
            .map(|index| (PathBuf::from(index.to_string()), 1))
            .collect();
        let mut seen: Vec<&PathBuf> = stride(&files).map(|(path, _)| path).collect();
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), files.len());
    }

    #[test]
    fn a_short_list_is_still_covered_once() {
        let files = vec![(PathBuf::from("a"), 1), (PathBuf::from("b"), 1)];
        let seen: Vec<_> = stride(&files).collect();
        assert_eq!(seen.len(), 2);
    }
}

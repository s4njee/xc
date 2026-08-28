use crate::cli::BenchCli;
use crate::error::Error;
use crate::plan::Job;
use crate::stats;
use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Instant;

fn total_input_bytes(sources: &[PathBuf]) -> u64 {
    let mut total = 0u64;
    for s in sources {
        if let Ok(meta) = std::fs::symlink_metadata(s) {
            if meta.is_file() {
                total += meta.len();
            } else if meta.is_dir() {
                for ent in walkdir::WalkDir::new(s).into_iter().filter_map(|e| e.ok()) {
                    if let Ok(m) = ent.metadata() {
                        if m.is_file() {
                            total += m.len();
                        }
                    }
                }
            }
        }
    }
    total
}

pub fn run(bench: BenchCli, normalized: Vec<OsString>) -> Result<u8, Error> {
    let json = bench.json;
    let keep = bench.keep;
    let want_stats = bench.stats.is_some();
    let sources_for_size = bench.sources.clone();

    // Create scratch dir. Bench never writes to a user-supplied DEST;
    // everything goes under a temp dir (or --keep leaves it).
    let tmp = tempfile::tempdir().map_err(Error::Io)?;
    let dest: PathBuf = {
        // Use a suffix that matches the codec for sanity, but content is
        // determined by Job's codec/container, not the filename.
        let codec_flag = bench.codec_flag();
        let suffix = match codec_flag {
            Some(crate::cli::CodecFlag::Gzip) => "bench.tar.gz",
            Some(crate::cli::CodecFlag::Xz) => "bench.tar.xz",
            Some(crate::cli::CodecFlag::SevenZ) => "bench.7z",
            Some(crate::cli::CodecFlag::Tar) => "bench.tar",
            _ => {
                // zstd or default — infer Raw vs Tar from source shape
                if bench.sources.len() == 1
                    && bench.sources[0].is_file()
                    && !bench.tar
                    && !matches!(
                        codec_flag,
                        Some(crate::cli::CodecFlag::SevenZ) | Some(crate::cli::CodecFlag::Tar)
                    )
                {
                    // stream codec on single file => raw
                    match codec_flag {
                        Some(crate::cli::CodecFlag::Gzip) => "bench.gz",
                        Some(crate::cli::CodecFlag::Xz) => "bench.xz",
                        _ => "bench.zst",
                    }
                } else {
                    "bench.tar.zst"
                }
            }
        };
        tmp.path().join(suffix)
    };

    let job = Job::for_bench(bench, dest.clone(), normalized)?;

    if !job.warnings.is_empty() {
        for w in &job.warnings {
            eprintln!("xc: warning: {w}");
        }
    }

    let input_bytes = total_input_bytes(&sources_for_size);
    let snap = want_stats.then(stats::Snapshot::capture);
    let start = Instant::now();
    let outcome = crate::archive::create(&job)?;
    let elapsed = start.elapsed();
    let bench_stats = snap.map(|s| s.elapsed());

    // Map Outcome to exit handling but still report stats
    let skipped_note = match outcome {
        crate::archive::Outcome::Success => None,
        crate::archive::Outcome::Partial { skipped } => Some(skipped),
    };

    let archive_bytes = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
    // When stats is enabled, use the snapshot's wall for consistency with cpu.
    let (wall, wall_ms, wall_ns) = if let Some(st) = bench_stats {
        let w = st.wall;
        (w, w.as_secs_f64() * 1000.0, w.as_nanos() as u64)
    } else {
        (elapsed, elapsed.as_secs_f64() * 1000.0, elapsed.as_nanos() as u64)
    };

    if json {
        // Minimal machine-readable line; workload generators stay in Python (B12).
        // Keep keys stable; B9 will version the schema.
        if let Some(st) = bench_stats {
            let user_ms = st.user.as_secs_f64() * 1000.0;
            let sys_ms = st.sys.as_secs_f64() * 1000.0;
            println!(
                r#"{{"input_bytes":{input_bytes},"archive_bytes":{archive_bytes},"wall_ns":{wall_ns},"wall_ms":{wall_ms:.3},"user_ms":{user_ms:.3},"sys_ms":{sys_ms:.3},"cpu":{:.3}}}"#,
                st.efficiency
            );
        } else {
            println!(
                r#"{{"input_bytes":{input_bytes},"archive_bytes":{archive_bytes},"wall_ns":{wall_ns},"wall_ms":{wall_ms:.3}}}"#,
            );
        }
        if let Some(st) = bench_stats {
            stats::print_stats(&st);
        }
        if let Some(skipped) = skipped_note {
            eprintln!("xc: bench completed with {skipped} skipped entries");
        }
    } else {
        // Human-readable to stdout plus a parseable line is noisy; keep human
        // on stdout for direct use and also emit the machine line to make
        // `xc bench src | jq` easy. For now, human table row on stdout.
        let mib_in = input_bytes as f64 / (1024.0 * 1024.0);
        let mib_out = archive_bytes as f64 / (1024.0 * 1024.0);
        let ratio = if archive_bytes > 0 {
            input_bytes as f64 / archive_bytes as f64
        } else {
            0.0
        };
        let throughput = if wall.as_secs_f64() > 0.0 {
            mib_in / wall.as_secs_f64()
        } else {
            0.0
        };
        println!(
            "wall={wall_ms:.1} ms  in={input_bytes} ({mib_in:.2} MiB)  out={archive_bytes} ({mib_out:.2} MiB)  ratio={ratio:.2}x  {throughput:.1} MiB/s"
        );
        if let Some(st) = bench_stats {
            stats::print_stats(&st);
        }
        if let Some(skipped) = skipped_note {
            eprintln!("xc: bench completed with {skipped} skipped entries");
        }
    }

    if keep {
        let kept = tmp.path().to_path_buf();
        // Persist temp dir by forgetting it; tell user where it is.
        let _ = tmp.keep();
        eprintln!("xc: bench archive kept at {}", kept.display());
    }
    // tmp auto-deleted here if not kept

    match skipped_note {
        None => Ok(0),
        Some(_) => Ok(2),
    }
}

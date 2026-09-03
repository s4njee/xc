use crate::cli::{BenchCli, BenchDirection, BenchFormat, BenchSort};
use crate::error::Error;
use crate::plan::{Job, Kind, Mode, Sink, SourceMode};
use crate::stats;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::{IsTerminal, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn checksum_json(checksum: Option<u32>) -> String {
    checksum
        .map(|value| value.to_string())
        .unwrap_or_else(|| "null".to_string())
}

fn direction_str(direction: BenchDirection) -> &'static str {
    match direction {
        BenchDirection::Compress => "compress",
        BenchDirection::Decompress => "decompress",
        BenchDirection::Both => "both",
    }
}

fn json_string(value: &str) -> String {
    format!(
        "\"{}\"",
        value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
            .replace('\r', "\\r")
    )
}

fn effective_format(bench: &BenchCli) -> Result<BenchFormat, Error> {
    let format = if bench.json {
        BenchFormat::Json
    } else {
        bench.format
    };
    if bench.output.is_some() && !matches!(format, BenchFormat::Json | BenchFormat::Csv) {
        return Err(Error::usage(
            "--output requires --format json or --format csv",
        ));
    }
    Ok(format)
}

fn append_output(path: Option<&Path>, text: &str) -> Result<(), Error> {
    if let Some(path) = path {
        let needs_separator = match fs::metadata(path) {
            Ok(metadata) if metadata.len() > 0 => {
                let mut existing =
                    fs::File::open(path).map_err(|error| Error::io_path(path, error))?;
                existing
                    .seek(SeekFrom::End(-1))
                    .map_err(|error| Error::io_path(path, error))?;
                let mut last = [0u8; 1];
                existing
                    .read_exact(&mut last)
                    .map_err(|error| Error::io_path(path, error))?;
                last[0] != b'\n'
            }
            Ok(_) => false,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => return Err(Error::io_path(path, error)),
        };
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|error| Error::io_path(path, error))?;
        if needs_separator {
            file.write_all(b"\n")
                .map_err(|error| Error::io_path(path, error))?;
        }
        file.write_all(text.as_bytes())
            .map_err(|error| Error::io_path(path, error))?;
        if !text.ends_with('\n') {
            file.write_all(b"\n")
                .map_err(|error| Error::io_path(path, error))?;
        }
    } else {
        print!("{text}");
        if !text.ends_with('\n') {
            println!();
        }
    }
    Ok(())
}

fn csv_needs_header(path: Option<&Path>) -> Result<bool, Error> {
    let Some(path) = path else {
        return Ok(true);
    };
    match fs::metadata(path) {
        Ok(metadata) => Ok(metadata.len() == 0),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(Error::io_path(path, error)),
    }
}

fn new_run_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("{nanos}-{}", std::process::id())
}

/// Put file contents in the OS page cache before a `warm` run. This happens
/// outside the measured interval. `cold` deliberately does no pre-read;
/// explicit cache eviction belongs to B18. `memory` uses Job's preloaded map.
fn prepare_source(job: &Job) -> Result<(), Error> {
    if job.source_mode != crate::plan::SourceMode::Warm {
        return Ok(());
    }
    let crate::plan::Kind::Create { sources, .. } = &job.kind else {
        return Ok(());
    };
    let walked = crate::source::walk(
        sources,
        &crate::source::WalkOptions {
            dereference: job.dereference,
            exclude: &job.exclude,
            exclude_from: &job.exclude_from,
            allow_partial: false,
            junk: false,
        },
    )?;
    let mut buf = vec![0u8; job.buf_size];
    for entry in walked.entries {
        if entry.src.is_file() {
            let mut file =
                std::fs::File::open(&entry.src).map_err(|e| Error::io_path(&entry.src, e))?;
            loop {
                let n = file
                    .read(&mut buf)
                    .map_err(|e| Error::io_path(&entry.src, e))?;
                if n == 0 {
                    break;
                }
                std::hint::black_box(&buf[..n]);
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct Sample {
    wall: Duration,
    user: Duration,
    sys: Duration,
    cpu: f64,
    peak_rss: u64,
    archive_bytes: u64,
    checksum_crc32: Option<u32>,
    ratio: f64,
    read_mib: f64,
    write_mib: f64,
    phases: Option<stats::Phases>,
    skipped: Option<u32>,
}

fn codec_label(job: &Job) -> &'static str {
    match job.container {
        crate::format::Container::SevenZ => "7z",
        crate::format::Container::Tar if job.codec == crate::format::Codec::None => "tar",
        _ => job.codec.as_str(),
    }
}

struct RecordContext<'a> {
    run_id: &'a str,
    config: &'a str,
    job: &'a Job,
    direction: &'a str,
    input_bytes: u64,
    status: &'a str,
    environment_json: &'a str,
    corpus_json: &'a str,
    session_json: &'a str,
}

fn json_run_record(
    context: &RecordContext<'_>,
    sample: &Sample,
    warmup: bool,
    rep: usize,
) -> String {
    format!(
        r#"{{"schema_version":1,"record_type":"run","run_id":{},"config":{},"codec":"{}","level":{},"threads":{},"buf_size":{},"sink":"{}","source_mode":"{}","direction":"{}","warmup":{warmup},"rep":{rep},"wall_ms":{:.3},"user_ms":{:.3},"sys_ms":{:.3},"cpu":{:.3},"peak_rss":{},"input_bytes":{},"archive_bytes":{},"ratio":{:.3},"mib_per_s":{:.1},"output_checksum_crc32":{},"status":"{}","environment":{},"corpus":{},"session":{}}}"#,
        json_string(context.run_id),
        json_string(context.config),
        codec_label(context.job),
        context.job.level,
        context.job.threads_requested,
        context.job.buf_size,
        context.job.sink.as_str(),
        context.job.source_mode.as_str(),
        context.direction,
        sample.wall.as_secs_f64() * 1000.0,
        sample.user.as_secs_f64() * 1000.0,
        sample.sys.as_secs_f64() * 1000.0,
        sample.cpu,
        sample.peak_rss,
        context.input_bytes,
        sample.archive_bytes,
        sample.ratio,
        sample.read_mib,
        checksum_json(sample.checksum_crc32),
        context.status,
        context.environment_json,
        context.corpus_json,
        context.session_json
    )
}

fn csv_escape(value: &str) -> String {
    if value.contains(',') || value.contains('"') || value.contains('\n') || value.contains('\r') {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}

const CSV_HEADER: &str = "schema_version,record_type,run_id,config,codec,level,threads,buf_size,sink,source_mode,direction,warmup,rep,wall_ms,user_ms,sys_ms,cpu,peak_rss,input_bytes,archive_bytes,ratio,mib_per_s,output_checksum_crc32,status,environment,corpus,session";

fn csv_run_record(
    context: &RecordContext<'_>,
    sample: &Sample,
    warmup: bool,
    rep: usize,
) -> String {
    format!(
        "1,run,{},{},{},{},{},{},{},{},{},{warmup},{rep},{:.3},{:.3},{:.3},{:.3},{},{},{},{:.3},{:.1},{},{},{},{},{}",
        csv_escape(context.run_id),
        csv_escape(context.config),
        codec_label(context.job),
        context.job.level,
        context.job.threads_requested,
        context.job.buf_size,
        context.job.sink.as_str(),
        context.job.source_mode.as_str(),
        context.direction,
        sample.wall.as_secs_f64() * 1000.0,
        sample.user.as_secs_f64() * 1000.0,
        sample.sys.as_secs_f64() * 1000.0,
        sample.cpu,
        sample.peak_rss,
        context.input_bytes,
        sample.archive_bytes,
        sample.ratio,
        sample.read_mib,
        sample
            .checksum_crc32
            .map(|checksum| checksum.to_string())
            .unwrap_or_default(),
        context.status,
        csv_escape(context.environment_json),
        csv_escape(context.corpus_json),
        csv_escape(context.session_json)
    )
}

#[derive(Debug, Clone)]
struct ComparisonMetrics {
    ratio: f64,
    compress_mib: f64,
    decompress_mib: f64,
    peak_rss: u64,
}

#[derive(Debug, Clone)]
struct ComparisonRow {
    codec: String,
    level: i32,
    threads: u32,
    buf_size: usize,
    sink: String,
    source_mode: String,
    metrics: ComparisonMetrics,
    status: String,
    budget_note: Option<String>,
    frontier: bool,
    baseline: Option<ComparisonMetrics>,
}

impl ComparisonRow {
    fn tradeoff_speed(&self) -> f64 {
        if self.metrics.compress_mib > 0.0 {
            self.metrics.compress_mib
        } else {
            self.metrics.decompress_mib
        }
    }
}

fn mark_pareto_frontier(rows: &mut [ComparisonRow]) {
    for index in 0..rows.len() {
        let ratio = rows[index].metrics.ratio;
        let speed = rows[index].tradeoff_speed();
        rows[index].frontier = !rows.iter().enumerate().any(|(other_index, other)| {
            if other_index == index {
                return false;
            }
            let other_ratio = other.metrics.ratio;
            let other_speed = other.tradeoff_speed();
            other_ratio >= ratio
                && other_speed >= speed
                && (other_ratio > ratio || other_speed > speed)
        });
    }
}

fn sort_comparison_rows(rows: &mut [ComparisonRow], sort: BenchSort) {
    rows.sort_by(|left, right| {
        let metric_order = match sort {
            BenchSort::Ratio => right.metrics.ratio.total_cmp(&left.metrics.ratio),
            BenchSort::Speed => right.tradeoff_speed().total_cmp(&left.tradeoff_speed()),
            BenchSort::Rss => left.metrics.peak_rss.cmp(&right.metrics.peak_rss),
        };
        metric_order
            .then_with(|| left.codec.cmp(&right.codec))
            .then_with(|| left.level.cmp(&right.level))
            .then_with(|| left.threads.cmp(&right.threads))
            .then_with(|| left.buf_size.cmp(&right.buf_size))
    });
}

fn delta_suffix(value: f64, baseline: Option<f64>) -> String {
    let Some(baseline) = baseline else {
        return String::new();
    };
    if baseline == 0.0 || !baseline.is_finite() || !value.is_finite() {
        return String::new();
    }
    format!(" ({:+.1}%)", (value / baseline - 1.0) * 100.0)
}

fn comparison_cells(row: &ComparisonRow, unicode: bool) -> Vec<String> {
    let baseline = row.baseline.as_ref();
    let ratio = if row.metrics.ratio > 0.0 {
        format!(
            "{}{}",
            stats::fmt_ratio(row.metrics.ratio),
            delta_suffix(row.metrics.ratio, baseline.map(|value| value.ratio))
        )
    } else {
        "-".to_string()
    };
    let speed = |value: f64, baseline: Option<f64>| {
        if value > 0.0 {
            format!("{value:.1}{}", delta_suffix(value, baseline))
        } else {
            "-".to_string()
        }
    };
    let rss = if row.metrics.peak_rss > 0 {
        format!(
            "{}{}",
            stats::fmt_bytes(row.metrics.peak_rss),
            delta_suffix(
                row.metrics.peak_rss as f64,
                baseline.map(|value| value.peak_rss as f64)
            )
        )
    } else {
        "-".to_string()
    };
    vec![
        if row.frontier {
            if unicode { "★" } else { "*" }.to_string()
        } else {
            String::new()
        },
        row.codec.clone(),
        row.level.to_string(),
        row.threads.to_string(),
        stats::fmt_bytes(row.buf_size as u64),
        row.sink.clone(),
        row.source_mode.clone(),
        ratio,
        speed(
            row.metrics.compress_mib,
            baseline.map(|value| value.compress_mib),
        ),
        speed(
            row.metrics.decompress_mib,
            baseline.map(|value| value.decompress_mib),
        ),
        rss,
        row.status.clone(),
    ]
}

const COMPARISON_HEADERS: [&str; 12] = [
    "frontier",
    "codec",
    "level",
    "threads",
    "buf size",
    "sink",
    "source mode",
    "ratio",
    "compress MiB/s",
    "decompress MiB/s",
    "peak RSS",
    "status",
];

fn render_plain_table(rows: &[ComparisonRow]) -> String {
    let cells: Vec<Vec<String>> = rows
        .iter()
        .map(|row| comparison_cells(row, false))
        .collect();
    let widths: Vec<usize> = COMPARISON_HEADERS
        .iter()
        .enumerate()
        .map(|(column, header)| {
            cells
                .iter()
                .map(|row| row[column].len())
                .max()
                .unwrap_or(0)
                .max(header.len())
        })
        .collect();
    let render_row = |row: &[String]| {
        row.iter()
            .enumerate()
            .map(|(column, value)| format!("{value:<width$}", width = widths[column]))
            .collect::<Vec<_>>()
            .join(" | ")
    };
    let header: Vec<String> = COMPARISON_HEADERS
        .iter()
        .map(|value| (*value).to_string())
        .collect();
    let mut output = render_row(&header);
    output.push('\n');
    output.push_str(
        &widths
            .iter()
            .map(|width| "-".repeat(*width))
            .collect::<Vec<_>>()
            .join("-+-"),
    );
    for row in &cells {
        output.push('\n');
        output.push_str(&render_row(row));
    }
    output.push_str("\n* = Pareto frontier (not beaten on both ratio and speed)");
    output
}

fn render_unicode_table(rows: &[ComparisonRow]) -> String {
    let cells: Vec<Vec<String>> = rows.iter().map(|row| comparison_cells(row, true)).collect();
    let widths: Vec<usize> = COMPARISON_HEADERS
        .iter()
        .enumerate()
        .map(|(column, header)| {
            cells
                .iter()
                .map(|row| row[column].chars().count())
                .max()
                .unwrap_or(0)
                .max(header.chars().count())
        })
        .collect();
    let border = |left: char, middle: char, right: char| {
        let body = widths
            .iter()
            .map(|width| "─".repeat(*width + 2))
            .collect::<Vec<_>>()
            .join(&middle.to_string());
        format!("{left}{body}{right}")
    };
    let render_row = |row: &[String]| {
        let body = row
            .iter()
            .enumerate()
            .map(|(column, value)| {
                let padding = widths[column].saturating_sub(value.chars().count());
                format!(" {value}{} ", " ".repeat(padding))
            })
            .collect::<Vec<_>>()
            .join("│");
        format!("│{body}│")
    };
    let header: Vec<String> = COMPARISON_HEADERS
        .iter()
        .map(|value| (*value).to_string())
        .collect();
    let mut output = border('┌', '┬', '┐');
    output.push('\n');
    output.push_str(&render_row(&header));
    output.push('\n');
    output.push_str(&border('├', '┼', '┤'));
    for row in &cells {
        output.push('\n');
        output.push_str(&render_row(row));
    }
    output.push('\n');
    output.push_str(&border('└', '┴', '┘'));
    output.push_str("\n★ = Pareto frontier (not beaten on both ratio and speed)");
    output
}

fn markdown_escape(value: &str) -> String {
    value.replace('|', "\\|").replace('\n', " ")
}

fn render_markdown_table(rows: &[ComparisonRow]) -> String {
    let mut output = format!("| {} |\n", COMPARISON_HEADERS.join(" | "));
    output.push_str(&format!(
        "|{}|",
        COMPARISON_HEADERS.map(|_| "---").join("|")
    ));
    for row in rows {
        let cells = comparison_cells(row, false);
        output.push('\n');
        output.push_str("| ");
        output.push_str(
            &cells
                .iter()
                .map(|cell| markdown_escape(cell))
                .collect::<Vec<_>>()
                .join(" | "),
        );
        output.push_str(" |");
    }
    output
}

fn html_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn render_html_report(
    rows: &[ComparisonRow],
    environment: &crate::environment::Environment,
    corpus: &crate::corpus::CorpusMetadata,
    direction: BenchDirection,
) -> String {
    render_html_report_with_session(rows, environment, corpus, direction, None)
}

fn render_html_report_with_session(
    rows: &[ComparisonRow],
    environment: &crate::environment::Environment,
    corpus: &crate::corpus::CorpusMetadata,
    direction: BenchDirection,
    session: Option<&SessionMetadata>,
) -> String {
    const WIDTH: f64 = 920.0;
    const HEIGHT: f64 = 520.0;
    const LEFT: f64 = 82.0;
    const RIGHT: f64 = 30.0;
    const TOP: f64 = 34.0;
    const BOTTOM: f64 = 68.0;
    const COLORS: [&str; 8] = [
        "#2563eb", "#dc2626", "#059669", "#7c3aed", "#d97706", "#0891b2", "#db2777", "#4b5563",
    ];

    let plot_width = WIDTH - LEFT - RIGHT;
    let plot_height = HEIGHT - TOP - BOTTOM;
    let max_speed = rows
        .iter()
        .map(ComparisonRow::tradeoff_speed)
        .fold(0.0_f64, f64::max)
        .max(1.0)
        * 1.1;
    let max_ratio = rows
        .iter()
        .map(|row| row.metrics.ratio)
        .fold(0.0_f64, f64::max)
        .max(1.0)
        * 1.1;
    let x = |speed: f64| LEFT + speed.max(0.0) / max_speed * plot_width;
    let y = |ratio: f64| TOP + plot_height - ratio.max(0.0) / max_ratio * plot_height;

    let mut output = String::from(
        "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\n<title>xc benchmark report</title>\n<style>\n:root{color-scheme:light dark;font-family:ui-sans-serif,system-ui,-apple-system,sans-serif}body{max-width:1180px;margin:0 auto;padding:2rem;background:#f8fafc;color:#0f172a}h1,h2{letter-spacing:-.02em}.card{background:#fff;border:1px solid #cbd5e1;border-radius:12px;padding:1rem 1.25rem;margin:1rem 0;box-shadow:0 1px 2px #0001}.plot{width:100%;height:auto}.grid{stroke:#cbd5e1;stroke-width:1}.axis{stroke:#334155;stroke-width:1.5}.tick,.label{fill:#334155;font-size:12px}.point{stroke:#fff;stroke-width:2}.series{fill:none;stroke-width:2;opacity:.75}.pareto{fill:none;stroke:#111827;stroke-width:3;stroke-dasharray:8 5}.legend{display:flex;flex-wrap:wrap;gap:1rem}.swatch{display:inline-block;width:.8rem;height:.8rem;border-radius:50%;margin-right:.35rem}table{width:100%;border-collapse:collapse;font-variant-numeric:tabular-nums}th,td{text-align:left;padding:.45rem .55rem;border-bottom:1px solid #e2e8f0}th{background:#f1f5f9}.frontier{font-weight:700}dl{display:grid;grid-template-columns:minmax(12rem,auto) 1fr;gap:.35rem 1rem}dt{font-weight:650}dd{margin:0;overflow-wrap:anywhere}@media(prefers-color-scheme:dark){body{background:#0f172a;color:#e2e8f0}.card{background:#111827;border-color:#334155}.grid{stroke:#334155}.axis{stroke:#cbd5e1}.tick,.label{fill:#cbd5e1}.pareto{stroke:#f8fafc}th{background:#1e293b}th,td{border-color:#334155}}\n</style></head><body>\n<h1>xc benchmark report</h1>\n",
    );
    output.push_str(&format!(
        "<p>Direction: <strong>{}</strong>. Median values; ★ marks the Pareto frontier.</p>\n",
        direction_str(direction)
    ));
    if let Some(session) = session {
        output.push_str(&format!(
            "<section class=\"card\"><h2>Session</h2><p>{}</p></section>\n",
            html_escape(&session.header_text())
        ));
    }
    output.push_str("<section class=\"card\"><h2>Ratio vs throughput</h2>\n");
    output.push_str(&format!(
        "<svg class=\"plot\" viewBox=\"0 0 {WIDTH:.0} {HEIGHT:.0}\" role=\"img\" aria-labelledby=\"plot-title plot-desc\"><title id=\"plot-title\">Compression ratio versus throughput</title><desc id=\"plot-desc\">One series per codec. Dashed line connects Pareto-frontier configurations.</desc>\n"
    ));
    for tick in 0..=5 {
        let fraction = tick as f64 / 5.0;
        let tick_x = LEFT + fraction * plot_width;
        let tick_y = TOP + plot_height - fraction * plot_height;
        output.push_str(&format!(
            "<line class=\"grid\" x1=\"{tick_x:.1}\" y1=\"{TOP:.1}\" x2=\"{tick_x:.1}\" y2=\"{:.1}\"/><text class=\"tick\" x=\"{tick_x:.1}\" y=\"{:.1}\" text-anchor=\"middle\">{:.1}</text>\n",
            TOP + plot_height,
            TOP + plot_height + 22.0,
            max_speed * fraction
        ));
        output.push_str(&format!(
            "<line class=\"grid\" x1=\"{LEFT:.1}\" y1=\"{tick_y:.1}\" x2=\"{:.1}\" y2=\"{tick_y:.1}\"/><text class=\"tick\" x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"end\">{:.2}</text>\n",
            LEFT + plot_width,
            LEFT - 10.0,
            tick_y + 4.0,
            max_ratio * fraction
        ));
    }
    output.push_str(&format!(
        "<line class=\"axis\" x1=\"{LEFT:.1}\" y1=\"{:.1}\" x2=\"{:.1}\" y2=\"{:.1}\"/><line class=\"axis\" x1=\"{LEFT:.1}\" y1=\"{TOP:.1}\" x2=\"{LEFT:.1}\" y2=\"{:.1}\"/>\n",
        TOP + plot_height,
        LEFT + plot_width,
        TOP + plot_height,
        TOP + plot_height
    ));
    let speed_label = if direction == BenchDirection::Decompress {
        "Decompression throughput (MiB/s)"
    } else {
        "Compression throughput (MiB/s)"
    };
    output.push_str(&format!(
        "<text class=\"label\" x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"middle\">{speed_label}</text><text class=\"label\" transform=\"translate(18 {:.1}) rotate(-90)\" text-anchor=\"middle\">Compression ratio (logical/archive)</text>\n",
        LEFT + plot_width / 2.0,
        HEIGHT - 12.0,
        TOP + plot_height / 2.0
    ));

    let mut series: BTreeMap<&str, Vec<&ComparisonRow>> = BTreeMap::new();
    for row in rows {
        series.entry(&row.codec).or_default().push(row);
    }
    for (series_index, (codec, codec_rows)) in series.iter_mut().enumerate() {
        codec_rows.sort_by(|left, right| left.tradeoff_speed().total_cmp(&right.tradeoff_speed()));
        let color = COLORS[series_index % COLORS.len()];
        let points = codec_rows
            .iter()
            .map(|row| format!("{:.1},{:.1}", x(row.tradeoff_speed()), y(row.metrics.ratio)))
            .collect::<Vec<_>>()
            .join(" ");
        output.push_str(&format!(
            "<polyline class=\"series\" data-series=\"{}\" stroke=\"{color}\" points=\"{points}\"/>\n",
            html_escape(codec)
        ));
        for row in codec_rows {
            let point_x = x(row.tradeoff_speed());
            let point_y = y(row.metrics.ratio);
            let level = if row.level < 0 {
                row.level.to_string()
            } else {
                format!("-{}", row.level)
            };
            let label = format!("{level} T{}", row.threads);
            let tooltip = format!(
                "{} {}: ratio {}, speed {:.1} MiB/s{}",
                row.codec,
                label,
                stats::fmt_ratio(row.metrics.ratio),
                row.tradeoff_speed(),
                if row.frontier {
                    ", Pareto frontier"
                } else {
                    ""
                }
            );
            output.push_str(&format!(
                "<g data-codec=\"{}\" data-level=\"{}\" data-pareto=\"{}\"><circle class=\"point\" cx=\"{point_x:.1}\" cy=\"{point_y:.1}\" r=\"6\" fill=\"{color}\"><title>{}</title></circle><text class=\"tick\" x=\"{:.1}\" y=\"{:.1}\">{}</text></g>\n",
                html_escape(&row.codec),
                row.level,
                row.frontier,
                html_escape(&tooltip),
                point_x + 8.0,
                point_y - 8.0,
                html_escape(&label)
            ));
        }
    }
    let mut frontier: Vec<&ComparisonRow> = rows.iter().filter(|row| row.frontier).collect();
    frontier.sort_by(|left, right| left.tradeoff_speed().total_cmp(&right.tradeoff_speed()));
    let frontier_points = frontier
        .iter()
        .map(|row| format!("{:.1},{:.1}", x(row.tradeoff_speed()), y(row.metrics.ratio)))
        .collect::<Vec<_>>()
        .join(" ");
    output.push_str(&format!(
        "<polyline class=\"pareto\" data-pareto-frontier=\"true\" points=\"{frontier_points}\"/>\n</svg>\n<div class=\"legend\">"
    ));
    for (series_index, codec) in series.keys().enumerate() {
        let color = COLORS[series_index % COLORS.len()];
        output.push_str(&format!(
            "<span><i class=\"swatch\" style=\"background:{color}\"></i>{}</span>",
            html_escape(codec)
        ));
    }
    output.push_str("<span>— — Pareto frontier</span></div></section>\n");

    output.push_str("<section class=\"card\"><h2>Results</h2><table><thead><tr>");
    for header in COMPARISON_HEADERS {
        output.push_str(&format!("<th>{}</th>", html_escape(header)));
    }
    output.push_str("</tr></thead><tbody>");
    for row in rows {
        output.push_str(if row.frontier {
            "<tr class=\"frontier\">"
        } else {
            "<tr>"
        });
        for cell in comparison_cells(row, true) {
            output.push_str(&format!("<td>{}</td>", html_escape(&cell)));
        }
        output.push_str("</tr>");
    }
    output.push_str("</tbody></table></section>\n");

    let corpus_profile = corpus.profile.as_deref().unwrap_or("external");
    let corpus_seed = corpus
        .seed
        .map(|seed| seed.to_string())
        .unwrap_or_else(|| "not applicable".to_string());
    let corpus_hash = corpus.sha256.as_deref().unwrap_or("not captured");
    output.push_str("<section class=\"card\"><h2>Corpus</h2><dl>");
    let mut corpus_rows = vec![
        ("Kind", corpus.kind.clone()),
        ("Profile", corpus_profile.to_string()),
        ("Seed", corpus_seed),
        ("Logical size", stats::fmt_bytes(corpus.logical_bytes)),
        ("Regular files", corpus.files.to_string()),
        ("SHA-256", corpus_hash.to_string()),
    ];
    if let Some(shape) = &corpus.shape {
        corpus_rows.extend([
            ("File size p50", stats::fmt_bytes(shape.size_p50_bytes)),
            ("File size p90", stats::fmt_bytes(shape.size_p90_bytes)),
            ("File size max", stats::fmt_bytes(shape.size_max_bytes)),
            (
                "Sample entropy",
                format!("{:.3} bits/byte", shape.entropy_bits_per_byte),
            ),
            (
                "Entropy sample",
                format!(
                    "{} of {} across {} files (limit {})",
                    stats::fmt_bytes(shape.entropy_sample_bytes),
                    stats::fmt_bytes(shape.logical_bytes),
                    shape.entropy_sample_files,
                    stats::fmt_bytes(shape.entropy_sample_limit_bytes)
                ),
            ),
        ]);
    }
    for (label, value) in corpus_rows {
        output.push_str(&format!(
            "<dt>{}</dt><dd>{}</dd>",
            html_escape(label),
            html_escape(&value)
        ));
    }
    output.push_str("</dl></section>\n");

    let power = environment.power_source.as_deref().unwrap_or("unavailable");
    let codec_versions = &environment.codec_versions;
    let environment_rows = [
        (
            "Captured (Unix ms)",
            environment.captured_unix_ms.to_string(),
        ),
        ("CPU", environment.cpu_model.clone()),
        (
            "Cores",
            format!(
                "{} physical / {} logical",
                environment.physical_cores, environment.logical_cores
            ),
        ),
        ("RAM", stats::fmt_bytes(environment.ram_bytes)),
        ("OS", environment.os_version.clone()),
        ("Architecture", environment.architecture.clone()),
        ("Scratch filesystem", environment.filesystem_type.clone()),
        ("Power", power.to_string()),
        (
            "xc",
            format!(
                "{} (git {}, {} profile)",
                environment.xc_version, environment.git_sha, environment.build_profile
            ),
        ),
        ("zstd", codec_versions.zstd.clone()),
        ("xz/liblzma", codec_versions.xz.clone()),
        ("gzip", codec_versions.gzip.clone()),
        ("7z", codec_versions.seven_z.clone()),
    ];
    output.push_str("<section class=\"card\"><h2>Environment</h2><dl>");
    for (label, value) in environment_rows {
        output.push_str(&format!(
            "<dt>{}</dt><dd>{}</dd>",
            html_escape(label),
            html_escape(&value)
        ));
    }
    output.push_str("</dl></section>\n</body></html>\n");
    output
}

fn sample_array_json(samples: &[Sample], warmups: &[Sample]) -> String {
    let mut out = String::from("[");
    for (warmup, values) in [(false, samples), (true, warmups)] {
        for (index, sample) in values.iter().enumerate() {
            if !out.ends_with('[') {
                out.push(',');
            }
            out.push_str(&format!(
                r#"{{"rep":{},"wall_ns":{},"wall_ms":{:.3},"user_ms":{:.3},"sys_ms":{:.3},"cpu":{:.3},"peak_rss":{},"archive_bytes":{},"output_checksum_crc32":{},"ratio":{:.3},"read_mib_per_s":{:.1},"write_mib_per_s":{:.1},"warmup":{warmup}}}"#,
                index + 1,
                sample.wall.as_nanos(),
                sample.wall.as_secs_f64() * 1000.0,
                sample.user.as_secs_f64() * 1000.0,
                sample.sys.as_secs_f64() * 1000.0,
                sample.cpu,
                sample.peak_rss,
                sample.archive_bytes,
                checksum_json(sample.checksum_crc32),
                sample.ratio,
                sample.read_mib,
                sample.write_mib
            ));
        }
    }
    out.push(']');
    out
}

#[derive(Debug, Clone)]
struct Verification {
    valid: bool,
    source_sha256: Option<String>,
    decoded_sha256: Option<String>,
    error: Option<String>,
}

impl Verification {
    fn invalid(error: impl Into<String>) -> Self {
        Self {
            valid: false,
            source_sha256: None,
            decoded_sha256: None,
            error: Some(error.into()),
        }
    }

    fn status(&self) -> &'static str {
        if self.valid { "VALID" } else { "INVALID" }
    }
}

fn verification_from_hashes(source_sha256: String, decoded_sha256: String) -> Verification {
    Verification {
        valid: source_sha256 == decoded_sha256,
        source_sha256: Some(source_sha256),
        decoded_sha256: Some(decoded_sha256),
        error: None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Operation {
    Compress,
    Decompress,
}

fn create_dest(job: &Job) -> Result<&Path, Error> {
    let Kind::Create { dest, .. } = &job.kind else {
        return Err(Error::usage("internal error: benchmark job is not create"));
    };
    Ok(dest)
}

fn test_job(job: &Job) -> Result<Job, Error> {
    let archive = create_dest(job)?.to_path_buf();
    let mut test = job.clone();
    test.mode = Mode::Test;
    test.kind = Kind::Test { archive };
    test.stats = None;
    test.memory_cache = None;
    Ok(test)
}

fn run_sample(
    job: &Job,
    operation: Operation,
    input_bytes: u64,
    want_stats: bool,
    want_phases: bool,
) -> Result<Sample, Error> {
    if operation == Operation::Compress {
        prepare_source(job)?;
    }
    let snap = want_stats.then(stats::Snapshot::capture);
    let start = Instant::now();
    let (outcome, phases, output) = match operation {
        Operation::Compress => {
            let (outcome, phases, _io, output) = crate::archive::create(job)?;
            (outcome, phases, output)
        }
        Operation::Decompress => {
            let test = test_job(job)?;
            let outcome = crate::archive::test_archive(&test)?;
            let bytes = fs::metadata(create_dest(job)?)
                .map(|meta| meta.len())
                .unwrap_or(0);
            (
                outcome,
                None,
                crate::archive::OutputSummary {
                    bytes,
                    checksum_crc32: None,
                },
            )
        }
    };
    let elapsed = start.elapsed();
    let st = snap.map(|snapshot| snapshot.elapsed());
    let (wall, user, sys, cpu, peak_rss) = if let Some(stats) = st {
        (
            stats.wall,
            stats.user,
            stats.sys,
            stats.efficiency,
            stats.peak_rss,
        )
    } else {
        (elapsed, Duration::ZERO, Duration::ZERO, 0.0, 0)
    };
    let ratio = if output.bytes > 0 {
        input_bytes as f64 / output.bytes as f64
    } else {
        0.0
    };
    let logical_mib_per_s = if wall.as_secs_f64() > 0.0 {
        input_bytes as f64 / wall.as_secs_f64() / (1024.0 * 1024.0)
    } else {
        0.0
    };
    let write_mib = if operation == Operation::Compress && wall.as_secs_f64() > 0.0 {
        output.bytes as f64 / wall.as_secs_f64() / (1024.0 * 1024.0)
    } else {
        0.0
    };
    let skipped = match outcome {
        crate::archive::Outcome::Success => None,
        crate::archive::Outcome::Partial { skipped } => Some(skipped),
    };
    Ok(Sample {
        wall,
        user,
        sys,
        cpu,
        peak_rss,
        archive_bytes: output.bytes,
        checksum_crc32: output.checksum_crc32,
        ratio,
        read_mib: logical_mib_per_s,
        write_mib,
        phases: if want_phases && operation == Operation::Compress {
            phases.filter(|phase| !phase.is_empty())
        } else {
            None
        },
        skipped,
    })
}

fn prepare_artifact(job: &Job) -> Result<(), Error> {
    prepare_source(job)?;
    let (outcome, _, _, _) = crate::archive::create(job)?;
    match outcome {
        crate::archive::Outcome::Success => Ok(()),
        crate::archive::Outcome::Partial { skipped } => Err(Error::usage(format!(
            "cannot benchmark decompression: artifact creation skipped {skipped} entries"
        ))),
    }
}

fn hash_file(path: &Path, hasher: &mut Sha256) -> Result<(), Error> {
    let mut file = fs::File::open(path).map_err(|e| Error::io_path(path, e))?;
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|e| Error::io_path(path, e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(())
}

fn hash_paths(
    paths: &[PathBuf],
    dereference: bool,
    exclude: &[String],
    exclude_from: &[PathBuf],
) -> Result<String, Error> {
    let walked = crate::source::walk(
        paths,
        &crate::source::WalkOptions {
            dereference,
            exclude,
            exclude_from,
            allow_partial: false,
            junk: false,
        },
    )?;
    let mut hasher = Sha256::new();
    for entry in walked.entries {
        let name = entry.name.to_string_lossy();
        hasher.update((name.len() as u64).to_le_bytes());
        hasher.update(name.as_bytes());
        let meta = if dereference {
            fs::metadata(&entry.src)
        } else {
            fs::symlink_metadata(&entry.src)
        }
        .map_err(|e| Error::io_path(&entry.src, e))?;
        if meta.is_dir() {
            hasher.update(b"d");
        } else if meta.file_type().is_symlink() {
            hasher.update(b"l");
            let target = fs::read_link(&entry.src).map_err(|e| Error::io_path(&entry.src, e))?;
            let target = target.to_string_lossy();
            hasher.update((target.len() as u64).to_le_bytes());
            hasher.update(target.as_bytes());
        } else if meta.is_file() {
            hasher.update(b"f");
            hasher.update(meta.len().to_le_bytes());
            hash_file(&entry.src, &mut hasher)?;
        } else {
            hasher.update(b"o");
        }
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn verify_round_trip(job: &Job, verify_dir: &Path) -> Verification {
    let result = (|| -> Result<(String, String), Error> {
        let Kind::Create { sources, dest } = &job.kind else {
            return Err(Error::usage(
                "internal error: verification job is not create",
            ));
        };
        fs::create_dir_all(verify_dir).map_err(|e| Error::io_path(verify_dir, e))?;
        let mut extract = job.clone();
        extract.mode = Mode::Extract;
        extract.kind = Kind::Extract {
            archive: dest.clone(),
            dest_dir: verify_dir.to_path_buf(),
        };
        extract.force = true;
        extract.stats = None;
        extract.exclude.clear();
        extract.exclude_from.clear();
        extract.sink = Sink::File;
        extract.source_mode = SourceMode::Cold;
        extract.memory_cache = None;
        crate::archive::extract(&extract)?;

        if job.container == crate::format::Container::Raw {
            let source = sources
                .first()
                .ok_or_else(|| Error::usage("raw verification has no source"))?;
            let decoded = walkdir::WalkDir::new(verify_dir)
                .into_iter()
                .filter_map(Result::ok)
                .find(|entry| entry.file_type().is_file())
                .ok_or_else(|| Error::usage("round-trip produced no decoded file"))?;
            let mut source_hasher = Sha256::new();
            hash_file(source, &mut source_hasher)?;
            let mut decoded_hasher = Sha256::new();
            hash_file(decoded.path(), &mut decoded_hasher)?;
            return Ok((
                format!("{:x}", source_hasher.finalize()),
                format!("{:x}", decoded_hasher.finalize()),
            ));
        }

        let source_hash = hash_paths(sources, job.dereference, &job.exclude, &job.exclude_from)?;
        let mut decoded_roots: Vec<PathBuf> = fs::read_dir(verify_dir)
            .map_err(|e| Error::io_path(verify_dir, e))?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .collect();
        decoded_roots.sort();
        let decoded_hash = hash_paths(&decoded_roots, false, &[], &[])?;
        Ok((source_hash, decoded_hash))
    })();

    match result {
        Ok((source_sha256, decoded_sha256)) => {
            verification_from_hashes(source_sha256, decoded_sha256)
        }
        Err(error) => Verification::invalid(error.to_string()),
    }
}

fn parse_levels(s: &str) -> Result<Vec<u32>, Error> {
    let mut out = Vec::new();
    for part in s.split(',') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        if p.contains("..") {
            // range like 1..19 or 1..19:2
            let (range, step_str) = if let Some((r, st)) = p.split_once(':') {
                (r, Some(st))
            } else {
                (p, None)
            };
            let (start_s, end_s) = range
                .split_once("..")
                .ok_or_else(|| Error::usage(format!("--levels '{p}' invalid range")))?;
            let start: u32 = start_s
                .trim()
                .parse()
                .map_err(|_| Error::usage(format!("--levels '{p}' invalid start")))?;
            let end: u32 = end_s
                .trim()
                .parse()
                .map_err(|_| Error::usage(format!("--levels '{p}' invalid end")))?;
            let step: u32 = if let Some(st) = step_str {
                st.trim()
                    .parse()
                    .map_err(|_| Error::usage(format!("--levels '{p}' invalid step")))?
            } else {
                1
            };
            if step == 0 {
                return Err(Error::usage("--levels step cannot be 0"));
            }
            if start <= end {
                let mut v = start;
                while v <= end {
                    out.push(v);
                    if v > end - step {
                        break;
                    }
                    v += step;
                }
            } else {
                // descending not needed but handle
                let mut v = start;
                while v >= end {
                    out.push(v);
                    if v < end + step {
                        break;
                    }
                    v -= step;
                }
            }
        } else {
            let v: u32 = p
                .parse()
                .map_err(|_| Error::usage(format!("--levels '{p}' invalid")))?;
            out.push(v);
        }
    }
    if out.is_empty() {
        return Err(Error::usage("--levels requires at least one value"));
    }
    Ok(out)
}

fn parse_threads_list(s: &str) -> Result<Vec<u32>, Error> {
    let mut out = Vec::new();
    for part in s.split(',') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        let v: u32 = p
            .parse()
            .map_err(|_| Error::usage(format!("--threads '{p}' invalid integer")))?;
        out.push(v);
    }
    if out.is_empty() {
        return Err(Error::usage("--threads requires at least one value"));
    }
    Ok(out)
}

fn parse_codecs(s: &str) -> Result<Vec<crate::cli::CodecFlag>, Error> {
    let mut out = Vec::new();
    for part in s.split(',') {
        let p = part.trim().to_ascii_lowercase();
        if p.is_empty() {
            continue;
        }
        let flag = match p.as_str() {
            "zstd" => crate::cli::CodecFlag::Zstd,
            "gzip" => crate::cli::CodecFlag::Gzip,
            "bzip2" | "bz2" => crate::cli::CodecFlag::Bzip2,
            "xz" => crate::cli::CodecFlag::Xz,
            "7z" | "7zz" | "sevenz" => crate::cli::CodecFlag::SevenZ,
            "tar" => crate::cli::CodecFlag::Tar,
            _ => {
                return Err(Error::usage(format!(
                    "--codecs '{part}' unknown codec; use zstd,xz,gzip,bzip2,7z,tar"
                )));
            }
        };
        out.push(flag);
    }
    if out.is_empty() {
        return Err(Error::usage("--codecs requires at least one value"));
    }
    Ok(out)
}

fn parse_buf_sizes(s: &str) -> Result<Vec<usize>, Error> {
    let mut out = Vec::new();
    for part in s.split(',') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        let v = crate::plan::parse_human_bytes(p)
            .ok_or_else(|| Error::usage(format!("--buf-sizes '{p}' invalid; use like 64k, 1M")))?;
        if v < 4096 {
            return Err(Error::usage(format!(
                "--buf-sizes '{p}' too small; minimum 4k"
            )));
        }
        out.push(v);
    }
    if out.is_empty() {
        return Err(Error::usage("--buf-sizes requires at least one value"));
    }
    Ok(out)
}

fn invalid_sweep_config(
    bench: &BenchCli,
    codec: crate::cli::CodecFlag,
    level: u32,
    threads: u32,
) -> Option<String> {
    use crate::cli::CodecFlag;

    if codec != CodecFlag::Zstd {
        if bench.fast.is_some() {
            return Some("--fast is only valid with zstd".to_string());
        }
        if bench.ultra {
            return Some("--ultra is only valid with zstd".to_string());
        }
        if bench.long.is_some() {
            return Some("--long is only valid with zstd".to_string());
        }
    }
    if codec != CodecFlag::Xz && bench.extreme {
        return Some("--extreme is only valid with xz".to_string());
    }

    match codec {
        CodecFlag::Zstd => {
            if level == 0 {
                return Some("zstd level 0 aliases level 3; use 3 explicitly in a sweep".into());
            }
            if (20..=22).contains(&level) && !bench.ultra {
                return Some(format!("level {level} requires --ultra"));
            }
            let max = if bench.ultra { 22 } else { 19 };
            if !(1..=max).contains(&level) {
                return Some(format!("zstd level {level} is outside 1..={max}"));
            }
        }
        CodecFlag::Gzip | CodecFlag::Bzip2 => {
            if !(1..=9).contains(&level) {
                let name = if codec == CodecFlag::Gzip {
                    "gzip"
                } else {
                    "bzip2"
                };
                return Some(format!("{name} level {level} is outside 1..=9"));
            }
            if threads != 1 {
                return Some(format!(
                    "{} is single-threaded; -T{threads} is invalid in a sweep",
                    if codec == CodecFlag::Gzip {
                        "gzip"
                    } else {
                        "bzip2"
                    }
                ));
            }
        }
        CodecFlag::Xz | CodecFlag::SevenZ => {
            if level > 9 {
                let name = if codec == CodecFlag::Xz { "xz" } else { "7z" };
                return Some(format!("{name} level {level} is outside 0..=9"));
            }
        }
        CodecFlag::Tar => {}
    }

    None
}

fn prepare_requested_corpus(
    bench: &mut BenchCli,
    scratch_dir: &Path,
) -> Result<Option<crate::corpus::CorpusMetadata>, Error> {
    let Some(profile) = bench.corpus else {
        return Ok(None);
    };
    let size = bench
        .corpus_size
        .as_deref()
        .map(|value| {
            crate::plan::parse_human_bytes(value)
                .map(|bytes| bytes as u64)
                .ok_or_else(|| {
                    Error::usage(format!(
                        "--corpus-size '{value}' invalid; use like 1M, 32M, 1G"
                    ))
                })
        })
        .transpose()?;
    eprintln!(
        "setup: generating deterministic {} corpus with seed {} (excluded from timing)",
        profile.as_str(),
        bench.seed
    );
    let generated =
        crate::corpus::generate(scratch_dir, profile, bench.seed, size, bench.corpus_files)?;
    eprintln!(
        "setup: corpus {} in {} files, sha256 {}",
        stats::fmt_bytes(generated.metadata.logical_bytes),
        generated.metadata.files,
        generated.metadata.sha256.as_deref().unwrap_or("unknown")
    );
    bench.sources = vec![generated.root];
    Ok(Some(generated.metadata))
}

fn corpus_description(metadata: &crate::corpus::CorpusMetadata) -> String {
    let identity = match (metadata.profile.as_deref(), metadata.seed) {
        (Some(profile), Some(seed)) => format!(
            "{profile}, seed {seed}, {}, {} files, sha256 {}",
            stats::fmt_bytes(metadata.logical_bytes),
            metadata.files,
            metadata.sha256.as_deref().unwrap_or("unknown")
        ),
        _ => format!(
            "external, {}, {} files",
            stats::fmt_bytes(metadata.logical_bytes),
            metadata.files
        ),
    };
    if let Some(shape) = &metadata.shape {
        format!(
            "{identity}; sizes p50 {} p90 {} max {}; entropy {:.3} bits/byte from {} / {} across {} files",
            stats::fmt_bytes(shape.size_p50_bytes),
            stats::fmt_bytes(shape.size_p90_bytes),
            stats::fmt_bytes(shape.size_max_bytes),
            shape.entropy_bits_per_byte,
            stats::fmt_bytes(shape.entropy_sample_bytes),
            stats::fmt_bytes(shape.entropy_sample_limit_bytes),
            shape.entropy_sample_files
        )
    } else {
        identity
    }
}

pub fn run(mut bench: BenchCli, normalized: Vec<OsString>) -> Result<u8, Error> {
    // B6/B23: if any sweep flag present, run sweep path
    let is_sweep = bench.levels.is_some()
        || bench.codecs.is_some()
        || bench.threads.contains(',')
        || bench.buf_sizes.is_some();
    if is_sweep {
        return run_sweep(bench, normalized);
    }
    let format = effective_format(&bench)?;
    let json = format == BenchFormat::Json;
    let csv = format == BenchFormat::Csv;
    let markdown = format == BenchFormat::Markdown;
    let html = format == BenchFormat::Html;
    let output_path = bench.output.clone();
    let run_id = new_run_id();
    let direction = bench.direction;
    if direction != BenchDirection::Compress && bench.sink.as_deref() == Some("null") {
        return Err(Error::usage(
            "--sink null is only valid with --direction compress; decompression needs a reusable artifact",
        ));
    }
    let keep = bench.keep;
    let keep_corpus = bench.keep_corpus;
    let want_stats = bench.stats.is_some() || markdown || html;
    let want_phases = bench.stats.as_deref() == Some("phases");
    let reps_requested = bench.reps;
    let warmup_requested = bench.warmup;
    let time_budget = bench
        .time_budget
        .as_deref()
        .map(|s| {
            stats::parse_duration(s).ok_or_else(|| {
                Error::usage(format!(
                    "--time-budget '{s}' invalid; use like 10s, 500ms, 2m, 1h"
                ))
            })
        })
        .transpose()?;
    let time_budget_label = bench.time_budget.clone();

    // Create scratch dir. Bench never writes to a user-supplied DEST;
    // everything goes under a temp dir (or --keep leaves it).
    let tmp = tempfile::tempdir().map_err(Error::Io)?;
    let generated_corpus = prepare_requested_corpus(&mut bench, tmp.path())?;
    let sources_for_size = bench.sources.clone();
    let environment = crate::environment::Environment::capture(tmp.path());
    let environment_json = environment.to_json();
    let dest: PathBuf = {
        let codec_flag = bench.codec_flag();
        let suffix = match codec_flag {
            Some(crate::cli::CodecFlag::Gzip) => "bench.tar.gz",
            Some(crate::cli::CodecFlag::Bzip2) => "bench.tar.bz2",
            Some(crate::cli::CodecFlag::Xz) => "bench.tar.xz",
            Some(crate::cli::CodecFlag::SevenZ) => "bench.7z",
            Some(crate::cli::CodecFlag::Tar) => "bench.tar",
            _ => {
                if bench.sources.len() == 1
                    && bench.sources[0].is_file()
                    && !bench.tar
                    && !matches!(
                        codec_flag,
                        Some(crate::cli::CodecFlag::SevenZ) | Some(crate::cli::CodecFlag::Tar)
                    )
                {
                    match codec_flag {
                        Some(crate::cli::CodecFlag::Gzip) => "bench.gz",
                        Some(crate::cli::CodecFlag::Bzip2) => "bench.bz2",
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

    let walked = crate::source::walk(
        &sources_for_size,
        &crate::source::WalkOptions {
            dereference: job.dereference,
            exclude: &job.exclude,
            exclude_from: &job.exclude_from,
            allow_partial: false,
            junk: false,
        },
    )?;
    let summary = crate::source::summarize_walked(&walked);
    let (input_bytes, entry_counts) = (summary.logical_bytes, summary.counts);
    let workload_shape = crate::corpus::analyze_shape(&walked)?;
    let mut corpus_metadata = generated_corpus.unwrap_or_else(|| {
        crate::corpus::CorpusMetadata::external(&sources_for_size, input_bytes, entry_counts.files)
    });
    corpus_metadata.shape = Some(workload_shape);
    let corpus_json = corpus_metadata.to_json();
    let session_json = SessionMetadata::unbracketed().json();

    if direction == BenchDirection::Decompress {
        eprintln!("setup: building one reusable decompression artifact (excluded from timing)");
        prepare_artifact(&job)?;
    }
    let primary_operation = if direction == BenchDirection::Decompress {
        Operation::Decompress
    } else {
        Operation::Compress
    };

    // B5: repetition with warmup, median/min/max/spread, time budget, Ctrl-C
    crate::archive::bench_set_active(true);
    crate::archive::clear_interrupted();
    let bench_start = Instant::now();
    let mut samples: Vec<Sample> = Vec::new();
    let mut warmup_samples: Vec<Sample> = Vec::new();
    let mut budget_truncated = false;
    let mut budget_truncated_note: Option<String> = None;
    let mut interrupted = false;

    let run_one = || {
        run_sample(
            &job,
            primary_operation,
            input_bytes,
            want_stats,
            want_phases,
        )
    };

    // Warmup runs — excluded from statistics and labeled
    for i in 0..warmup_requested {
        if crate::archive::was_interrupted() {
            interrupted = true;
            eprintln!(
                "xc: bench interrupted during warmup {}/{}",
                i, warmup_requested
            );
            break;
        }
        if let Some(budget) = time_budget
            && bench_start.elapsed() >= budget
        {
            budget_truncated = true;
            budget_truncated_note = Some(format!(
                "budget {}: time exceeded during warmup, stopped before reps",
                time_budget_label.as_deref().unwrap_or("?")
            ));
            break;
        }
        match run_one() {
            Ok(s) => {
                eprintln!(
                    "warmup {}/{}: wall {}  cpu {:.2}  ratio {}  {}",
                    i + 1,
                    warmup_requested,
                    stats::fmt_duration(s.wall).trim(),
                    s.cpu,
                    stats::fmt_ratio(s.ratio),
                    if let Some(skipped) = s.skipped {
                        format!("skipped {skipped}")
                    } else {
                        String::new()
                    }
                );
                warmup_samples.push(s);
            }
            Err(e) => {
                crate::archive::bench_set_active(false);
                return Err(e);
            }
        }
    }

    // Measured reps
    let mut reps_actual = 0u32;
    for i in 0..reps_requested {
        if crate::archive::was_interrupted() {
            interrupted = true;
            eprintln!("xc: bench interrupted at rep {}/{}", i, reps_requested);
            break;
        }
        if let Some(budget) = time_budget
            && bench_start.elapsed() >= budget
        {
            budget_truncated = true;
            budget_truncated_note = Some(format!(
                "budget {}: truncated reps from {} to {}",
                time_budget_label.as_deref().unwrap_or("?"),
                reps_requested,
                reps_actual
            ));
            break;
        }
        match run_one() {
            Ok(s) => {
                // Immediate per-rep feedback
                if !json {
                    eprintln!(
                        "rep {}/{}: wall {}  cpu {:.2}  ratio {}  read {:.1} MiB/s",
                        i + 1,
                        reps_requested,
                        stats::fmt_duration(s.wall).trim(),
                        s.cpu,
                        stats::fmt_ratio(s.ratio),
                        s.read_mib
                    );
                } else {
                    eprintln!(
                        "rep {}/{}: wall {}",
                        i + 1,
                        reps_requested,
                        stats::fmt_duration(s.wall).trim()
                    );
                }
                samples.push(s);
                reps_actual += 1;
            }
            Err(e) => {
                crate::archive::bench_set_active(false);
                return Err(e);
            }
        }
        // Check after each rep if next would exceed budget using elapsed + estimate
        if let Some(budget) = time_budget {
            if reps_actual > 0 && bench_start.elapsed() >= budget {
                if reps_actual < reps_requested {
                    budget_truncated = true;
                    budget_truncated_note = Some(format!(
                        "budget {}: truncated reps from {} to {}",
                        time_budget_label.as_deref().unwrap_or("?"),
                        reps_requested,
                        reps_actual
                    ));
                }
                break;
            }
            // estimate next rep as median so far
            if reps_actual > 0 {
                let walls: Vec<Duration> = samples.iter().map(|s| s.wall).collect();
                if let Some(sum) = stats::summary_duration(&walls) {
                    let est_total = bench_start.elapsed() + sum.median;
                    if est_total > budget && reps_actual < reps_requested {
                        budget_truncated = true;
                        budget_truncated_note = Some(format!(
                            "budget {}: truncated reps from {} to {} (est next rep {:.1} ms would exceed)",
                            time_budget_label.as_deref().unwrap_or("?"),
                            reps_requested,
                            reps_actual,
                            sum.median.as_secs_f64() * 1000.0
                        ));
                        break;
                    }
                }
            }
        }
    }

    if samples.is_empty() && !warmup_samples.is_empty() && !interrupted && !budget_truncated {
        // No measured reps because reps_requested was 0
        eprintln!("xc: bench: no measured reps (reps=0)");
    }

    let mut decompression_samples = Vec::new();
    let mut decompression_warmups = Vec::new();
    let mut verification = None;
    if direction == BenchDirection::Both && !interrupted {
        if !dest.exists() {
            prepare_artifact(&job)?;
        }
        let checked = verify_round_trip(&job, &tmp.path().join("roundtrip"));
        eprintln!("round-trip: {}", checked.status());
        if let Some(error) = &checked.error {
            eprintln!("round-trip: {error}");
        }
        verification = Some(checked);

        for i in 0..warmup_requested {
            if crate::archive::was_interrupted() {
                interrupted = true;
                break;
            }
            if let Some(budget) = time_budget
                && bench_start.elapsed() >= budget
            {
                budget_truncated = true;
                budget_truncated_note = Some(format!(
                    "budget {}: time exceeded before decompression warmup {}",
                    time_budget_label.as_deref().unwrap_or("?"),
                    i + 1
                ));
                break;
            }
            let sample = run_sample(&job, Operation::Decompress, input_bytes, want_stats, false)?;
            eprintln!(
                "decompress warmup {}/{}: wall {}",
                i + 1,
                warmup_requested,
                stats::fmt_duration(sample.wall).trim()
            );
            decompression_warmups.push(sample);
        }
        for i in 0..reps_requested {
            if crate::archive::was_interrupted() {
                interrupted = true;
                break;
            }
            if let Some(budget) = time_budget
                && bench_start.elapsed() >= budget
            {
                budget_truncated = true;
                budget_truncated_note = Some(format!(
                    "budget {}: truncated decompression reps from {} to {}",
                    time_budget_label.as_deref().unwrap_or("?"),
                    reps_requested,
                    decompression_samples.len()
                ));
                break;
            }
            let sample = run_sample(&job, Operation::Decompress, input_bytes, want_stats, false)?;
            eprintln!(
                "decompress rep {}/{}: wall {}",
                i + 1,
                reps_requested,
                stats::fmt_duration(sample.wall).trim()
            );
            decompression_samples.push(sample);
        }
    }

    crate::archive::bench_set_active(false);
    let was_interrupted_final = crate::archive::was_interrupted() || interrupted;
    if was_interrupted_final {
        eprintln!("xc: bench interrupted — printing results collected so far");
    }
    if let Some(note) = &budget_truncated_note {
        eprintln!("xc: bench {note}");
    }

    // Compute summaries — median is headline, also min/max/spread
    let walls: Vec<Duration> = samples.iter().map(|s| s.wall).collect();
    let cpus: Vec<f64> = samples.iter().map(|s| s.cpu).collect();
    let ratios: Vec<f64> = samples.iter().map(|s| s.ratio).collect();
    let read_mibs: Vec<f64> = samples.iter().map(|s| s.read_mib).collect();
    let write_mibs: Vec<f64> = samples.iter().map(|s| s.write_mib).collect();
    let rss: Vec<u64> = samples.iter().map(|s| s.peak_rss).collect();

    let wall_sum = stats::summary_duration(&walls);
    let cpu_sum = stats::summary_f64(&cpus);
    let ratio_sum = stats::summary_f64(&ratios);
    let read_sum = stats::summary_f64(&read_mibs);
    let write_sum = stats::summary_f64(&write_mibs);
    let rss_sum = stats::summary_u64(&rss);
    let decompression_walls: Vec<Duration> = decompression_samples
        .iter()
        .map(|sample| sample.wall)
        .collect();
    let decompression_speeds: Vec<f64> = decompression_samples
        .iter()
        .map(|sample| sample.read_mib)
        .collect();
    let decompression_wall_sum = stats::summary_duration(&decompression_walls);
    let decompression_speed_sum = stats::summary_f64(&decompression_speeds);

    // Determine headline archive_bytes as median (stable) and input_bytes unchanged
    let archive_bytes_median = {
        let mut v: Vec<u64> = samples.iter().map(|s| s.archive_bytes).collect();
        v.sort();
        if v.is_empty() {
            std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0)
        } else if v.len() % 2 == 1 {
            v[v.len() / 2]
        } else {
            (v[v.len() / 2 - 1] + v[v.len() / 2]) / 2
        }
    };
    let ratio_median = ratio_sum.map(|s| s.median).unwrap_or(0.0);
    let wall_median = wall_sum.map(|s| s.median).unwrap_or(Duration::ZERO);
    let wall_ms = wall_median.as_secs_f64() * 1000.0;
    let wall_ns = wall_median.as_nanos() as u64;

    let has_any_success = !samples.is_empty();
    let skipped_any = samples.iter().any(|s| s.skipped.is_some())
        || decompression_samples
            .iter()
            .any(|sample| sample.skipped.is_some());

    if json {
        let status = verification
            .as_ref()
            .map(Verification::status)
            .unwrap_or("UNVERIFIED");
        let primary_direction = if direction == BenchDirection::Decompress {
            "decompress"
        } else {
            "compress"
        };
        let primary_context = RecordContext {
            run_id: &run_id,
            config: "default",
            job: &job,
            direction: primary_direction,
            input_bytes,
            status,
            environment_json: &environment_json,
            corpus_json: &corpus_json,
            session_json: &session_json,
        };
        let mut machine_output = format!(
            r#"{{"schema_version":1,"record_type":"header","run_id":{},"direction":"{}","configs":1,"reps_requested":{},"warmup_requested":{},"input_bytes":{},"entries":{},"entries_files":{},"entries_dirs":{},"entries_links":{},"environment":{},"corpus":{}}}"#,
            json_string(&run_id),
            direction_str(direction),
            reps_requested,
            warmup_requested,
            input_bytes,
            entry_counts.total,
            entry_counts.files,
            entry_counts.dirs,
            entry_counts.symlinks,
            environment_json,
            corpus_json
        );
        machine_output.push('\n');
        for (index, sample) in warmup_samples.iter().enumerate() {
            machine_output.push_str(&json_run_record(&primary_context, sample, true, index + 1));
            machine_output.push('\n');
        }
        for (index, sample) in samples.iter().enumerate() {
            machine_output.push_str(&json_run_record(&primary_context, sample, false, index + 1));
            machine_output.push('\n');
        }
        if direction == BenchDirection::Both {
            let decompression_context = RecordContext {
                direction: "decompress",
                ..primary_context
            };
            for (index, sample) in decompression_warmups.iter().enumerate() {
                machine_output.push_str(&json_run_record(
                    &decompression_context,
                    sample,
                    true,
                    index + 1,
                ));
                machine_output.push('\n');
            }
            for (index, sample) in decompression_samples.iter().enumerate() {
                machine_output.push_str(&json_run_record(
                    &decompression_context,
                    sample,
                    false,
                    index + 1,
                ));
                machine_output.push('\n');
            }
        }
        // JSON on stdout, logs on stderr. Include warmup labeled, budget/interrupted notes.
        // Keep top-level wall_ms/archive_bytes as median for backward compat with bench.py
        let wall_summary = wall_sum.map(|s| {
            format!(
                r#""wall":{{"median_ns":{},"median_ms":{:.3},"min_ms":{:.3},"max_ms":{:.3},"spread_ms":{:.3},"spread_pct":{:.1}}}"#,
                s.median.as_nanos(),
                s.median.as_secs_f64() * 1000.0,
                s.min.as_secs_f64() * 1000.0,
                s.max.as_secs_f64() * 1000.0,
                s.spread.as_secs_f64() * 1000.0,
                s.spread_pct
            )
        });
        let cpu_summary = cpu_sum.map(|s| {
            format!(
                r#""cpu":{{"median":{:.3},"min":{:.3},"max":{:.3},"spread":{:.3},"spread_pct":{:.1}}}"#,
                s.median, s.min, s.max, s.spread, s.spread_pct
            )
        });
        let ratio_summary = ratio_sum.map(|s| {
            format!(
                r#""ratio_stats":{{"median":{:.3},"min":{:.3},"max":{:.3},"spread":{:.3}}}"#,
                s.median, s.min, s.max, s.spread
            )
        });
        let rss_summary = rss_sum.map(|s| {
            format!(
                r#""peak_rss_stats":{{"median":{},"min":{},"max":{},"spread":{},"spread_pct":{:.1}}}"#,
                s.median, s.min, s.max, s.spread, s.spread_pct
            )
        });
        let samples_json = sample_array_json(&samples, &warmup_samples);

        let budget_json = if let Some(b) = &time_budget_label {
            format!(r#""time_budget":"{b}""#)
        } else {
            r#""time_budget":null"#.to_string()
        };
        let budget_trunc_json = if budget_truncated { "true" } else { "false" };
        let interrupted_json = if was_interrupted_final {
            "true"
        } else {
            "false"
        };

        // Compose final json object — keep schema_version for B9
        let mut fields = Vec::new();
        fields.push(r#""schema_version":1"#.to_string());
        fields.push(r#""record_type":"summary""#.to_string());
        fields.push(format!(r#""run_id":{}"#, json_string(&run_id)));
        fields.push(format!(r#""environment":{environment_json}"#));
        fields.push(format!(r#""corpus":{corpus_json}"#));
        fields.push(format!(r#""direction":"{}""#, direction_str(direction)));
        fields.push(format!(r#""input_bytes":{input_bytes}"#));
        fields.push(format!(r#""archive_bytes":{archive_bytes_median}"#));
        fields.push(format!(
            r#""output_checksum_crc32":{}"#,
            checksum_json(samples.first().and_then(|sample| sample.checksum_crc32))
        ));
        // backward compat top-level wall_ms etc (median)
        fields.push(format!(r#""wall_ns":{wall_ns}"#));
        fields.push(format!(r#""wall_ms":{wall_ms:.3}"#));
        // also expose samples and summaries
        if let Some(w) = wall_summary {
            fields.push(w);
        }
        if let Some(c) = cpu_summary {
            fields.push(c);
        }
        if let Some(ra) = ratio_summary {
            fields.push(ra);
        }
        if let Some(rs) = rss_summary {
            fields.push(rs);
        }
        fields.push(format!(r#""ratio":{ratio_median:.3}"#));
        if let Some(rs) = read_sum {
            fields.push(format!(
                r#""read_mib_per_s":{{"median":{:.1},"min":{:.1},"max":{:.1},"spread":{:.1}}}"#,
                rs.median, rs.min, rs.max, rs.spread
            ));
        }
        if let Some(ws) = write_sum {
            fields.push(format!(
                r#""write_mib_per_s":{{"median":{:.1},"min":{:.1},"max":{:.1},"spread":{:.1}}}"#,
                ws.median, ws.min, ws.max, ws.spread
            ));
        }
        fields.push(format!(
            r#""entries":{},"entries_files":{},"entries_dirs":{},"entries_links":{}"#,
            entry_counts.total, entry_counts.files, entry_counts.dirs, entry_counts.symlinks
        ));
        fields.push(format!(r#""buf_size":{}"#, job.buf_size));
        fields.push(format!(
            r#""buf_size_human":"{}""#,
            crate::stats::fmt_bytes(job.buf_size as u64)
        ));
        fields.push(format!(r#""sink":"{}""#, job.sink.as_str()));
        fields.push(format!(r#""source_mode":"{}""#, job.source_mode.as_str()));
        fields.push(format!(r#""reps_requested":{reps_requested}"#));
        fields.push(format!(r#""reps_actual":{}"#, samples.len()));
        fields.push(format!(r#""warmup":{warmup_requested}"#));
        fields.push(budget_json);
        fields.push(format!(r#""budget_truncated":{budget_trunc_json}"#));
        fields.push(format!(r#""interrupted":{interrupted_json}"#));
        fields.push(format!(r#""samples":{samples_json}"#));
        if direction == BenchDirection::Both {
            let decompression_samples_json =
                sample_array_json(&decompression_samples, &decompression_warmups);
            let decompression_summary = match (decompression_wall_sum, decompression_speed_sum) {
                (Some(wall), Some(speed)) => format!(
                    r#"{{"reps_actual":{},"wall":{{"median_ms":{:.3},"min_ms":{:.3},"max_ms":{:.3},"spread_ms":{:.3},"spread_pct":{:.1}}},"mib_per_s":{{"median":{:.1},"min":{:.1},"max":{:.1},"spread":{:.1}}},"samples":{decompression_samples_json}}}"#,
                    decompression_samples.len(),
                    wall.median.as_secs_f64() * 1000.0,
                    wall.min.as_secs_f64() * 1000.0,
                    wall.max.as_secs_f64() * 1000.0,
                    wall.spread.as_secs_f64() * 1000.0,
                    wall.spread_pct,
                    speed.median,
                    speed.min,
                    speed.max,
                    speed.spread
                ),
                _ => format!(
                    r#"{{"reps_actual":0,"wall":null,"mib_per_s":null,"samples":{decompression_samples_json}}}"#
                ),
            };
            fields.push(format!(r#""decompression":{decompression_summary}"#));
            if let Some(verification) = &verification {
                let source = verification
                    .source_sha256
                    .as_deref()
                    .map(json_string)
                    .unwrap_or_else(|| "null".to_string());
                let decoded = verification
                    .decoded_sha256
                    .as_deref()
                    .map(json_string)
                    .unwrap_or_else(|| "null".to_string());
                let error = verification
                    .error
                    .as_deref()
                    .map(json_string)
                    .unwrap_or_else(|| "null".to_string());
                fields.push(format!(
                    r#""roundtrip":{{"status":"{}","source_sha256":{source},"decoded_sha256":{decoded},"error":{error}}}"#,
                    verification.status()
                ));
            }
        }
        // plain peak_rss for simple parsers (median)
        if let Some(rss_s) = rss_sum {
            fields.push(format!(r#""peak_rss":{}"#, rss_s.median));
        } else {
            fields.push(r#""peak_rss":0"#.to_string());
        }
        machine_output.push_str(&format!("{{{}}}", fields.join(",")));
        append_output(output_path.as_deref(), &machine_output)?;
        if let Some(path) = &output_path {
            eprintln!("xc: appended JSON results to {}", path.display());
        }

        // Also print human-readable summaries to stderr for visibility
        if let Some(ws) = wall_sum {
            eprintln!(
                "summary: wall median {}  min {}  max {}  spread {} ({:.1}%)  reps {}/{}",
                stats::fmt_duration(ws.median).trim(),
                stats::fmt_duration(ws.min).trim(),
                stats::fmt_duration(ws.max).trim(),
                stats::fmt_duration(ws.spread).trim(),
                ws.spread_pct,
                samples.len(),
                reps_requested
            );
        }
        if let Some(cs) = cpu_sum {
            eprintln!(
                "summary: cpu median {:.2}  min {:.2}  max {:.2}  spread {:.2} ({:.1}%)",
                cs.median, cs.min, cs.max, cs.spread, cs.spread_pct
            );
        }
        if let Some(rs) = ratio_sum {
            eprintln!(
                "summary: ratio median {}  min {}  max {}  spread {}",
                stats::fmt_ratio(rs.median),
                stats::fmt_ratio(rs.min),
                stats::fmt_ratio(rs.max),
                stats::fmt_ratio(rs.spread)
            );
        }
        if let (Some(wall), Some(speed)) = (decompression_wall_sum, decompression_speed_sum) {
            eprintln!(
                "summary: decompress wall median {}  speed {:.1} MiB/s  reps {}/{}",
                stats::fmt_duration(wall.median).trim(),
                speed.median,
                decompression_samples.len(),
                reps_requested
            );
        }
        if budget_truncated && let Some(note) = budget_truncated_note {
            eprintln!("note: {note}");
        }
        if was_interrupted_final {
            eprintln!("note: interrupted — partial results shown");
        }
        // phases median if requested
        if want_phases && !samples.is_empty() {
            let walk_vals: Vec<Duration> = samples
                .iter()
                .filter_map(|s| s.phases.as_ref().map(|p| p.walk))
                .collect();
            let read_vals: Vec<Duration> = samples
                .iter()
                .filter_map(|s| s.phases.as_ref().map(|p| p.read))
                .collect();
            let enc_vals: Vec<Duration> = samples
                .iter()
                .filter_map(|s| s.phases.as_ref().map(|p| p.encode))
                .collect();
            let write_vals: Vec<Duration> = samples
                .iter()
                .filter_map(|s| s.phases.as_ref().map(|p| p.write))
                .collect();
            if let (Some(wk), Some(rd), Some(ec), Some(wr)) = (
                stats::summary_duration(&walk_vals),
                stats::summary_duration(&read_vals),
                stats::summary_duration(&enc_vals),
                stats::summary_duration(&write_vals),
            ) {
                eprintln!(
                    "summary: phases median walk {}  read {}  encode {}  write {}",
                    stats::fmt_duration(wk.median).trim(),
                    stats::fmt_duration(rd.median).trim(),
                    stats::fmt_duration(ec.median).trim(),
                    stats::fmt_duration(wr.median).trim()
                );
            }
        }
        if skipped_any {
            eprintln!("xc: bench completed with skipped entries (see samples)");
        }
    } else if csv {
        let status = verification
            .as_ref()
            .map(Verification::status)
            .unwrap_or("UNVERIFIED");
        let primary_direction = if direction == BenchDirection::Decompress {
            "decompress"
        } else {
            "compress"
        };
        let primary_context = RecordContext {
            run_id: &run_id,
            config: "default",
            job: &job,
            direction: primary_direction,
            input_bytes,
            status,
            environment_json: &environment_json,
            corpus_json: &corpus_json,
            session_json: &session_json,
        };
        let mut machine_output = String::new();
        if csv_needs_header(output_path.as_deref())? {
            machine_output.push_str(CSV_HEADER);
            machine_output.push('\n');
        }
        for (index, sample) in warmup_samples.iter().enumerate() {
            machine_output.push_str(&csv_run_record(&primary_context, sample, true, index + 1));
            machine_output.push('\n');
        }
        for (index, sample) in samples.iter().enumerate() {
            machine_output.push_str(&csv_run_record(&primary_context, sample, false, index + 1));
            machine_output.push('\n');
        }
        if direction == BenchDirection::Both {
            let decompression_context = RecordContext {
                direction: "decompress",
                ..primary_context
            };
            for (index, sample) in decompression_warmups.iter().enumerate() {
                machine_output.push_str(&csv_run_record(
                    &decompression_context,
                    sample,
                    true,
                    index + 1,
                ));
                machine_output.push('\n');
            }
            for (index, sample) in decompression_samples.iter().enumerate() {
                machine_output.push_str(&csv_run_record(
                    &decompression_context,
                    sample,
                    false,
                    index + 1,
                ));
                machine_output.push('\n');
            }
        }
        append_output(output_path.as_deref(), &machine_output)?;
        if let Some(path) = &output_path {
            eprintln!("xc: appended CSV results to {}", path.display());
        }
        if budget_truncated && let Some(note) = budget_truncated_note {
            eprintln!("note: {note}");
        }
        if was_interrupted_final {
            eprintln!("note: interrupted — partial results written");
        }
        if skipped_any {
            eprintln!("xc: bench completed with skipped entries");
        }
    } else if markdown || html {
        let combined_rss: Vec<u64> = samples
            .iter()
            .chain(&decompression_samples)
            .map(|sample| sample.peak_rss)
            .collect();
        let mut rows = vec![ComparisonRow {
            codec: codec_label(&job).to_string(),
            level: job.level,
            threads: job.threads_requested,
            buf_size: job.buf_size,
            sink: job.sink.as_str().to_string(),
            source_mode: job.source_mode.as_str().to_string(),
            metrics: ComparisonMetrics {
                ratio: ratio_median,
                compress_mib: if direction == BenchDirection::Decompress {
                    0.0
                } else {
                    read_sum.map(|summary| summary.median).unwrap_or(0.0)
                },
                decompress_mib: if direction == BenchDirection::Decompress {
                    read_sum.map(|summary| summary.median).unwrap_or(0.0)
                } else {
                    decompression_speed_sum
                        .map(|summary| summary.median)
                        .unwrap_or(0.0)
                },
                peak_rss: stats::summary_u64(&combined_rss)
                    .map(|summary| summary.median)
                    .unwrap_or(0),
            },
            status: verification
                .as_ref()
                .map(Verification::status)
                .unwrap_or("-")
                .to_string(),
            budget_note: budget_truncated_note.clone(),
            frontier: false,
            baseline: None,
        }];
        mark_pareto_frontier(&mut rows);
        if html {
            print!(
                "{}",
                render_html_report(&rows, &environment, &corpus_metadata, direction)
            );
        } else {
            println!("{}", render_markdown_table(&rows));
            eprintln!("corpus: {}", corpus_description(&corpus_metadata));
        }
        if budget_truncated && let Some(note) = budget_truncated_note {
            eprintln!("note: {note}");
        }
        if was_interrupted_final {
            eprintln!("note: interrupted — partial results written");
        }
    } else {
        // Human-readable to stdout
        let mib_in = input_bytes as f64 / (1024.0 * 1024.0);
        let mib_out = archive_bytes_median as f64 / (1024.0 * 1024.0);
        if has_any_success {
            println!("direction {}", direction_str(direction));
            if let Some(ws) = wall_sum {
                println!(
                    "{} wall median {}  min {}  max {}  spread {} ({:.1}%)  reps {}/{} warmup {}",
                    if direction == BenchDirection::Decompress {
                        "decompress"
                    } else {
                        "compress"
                    },
                    stats::fmt_duration(ws.median).trim(),
                    stats::fmt_duration(ws.min).trim(),
                    stats::fmt_duration(ws.max).trim(),
                    stats::fmt_duration(ws.spread).trim(),
                    ws.spread_pct,
                    samples.len(),
                    reps_requested,
                    warmup_requested
                );
            }
            println!(
                "in={input_bytes} ({mib_in:.2} MiB) logical  out={archive_bytes_median} ({mib_out:.2} MiB)  ratio={}  entries {} ({} files, {} dirs, {} links)",
                stats::fmt_ratio(ratio_median),
                entry_counts.total,
                entry_counts.files,
                entry_counts.dirs,
                entry_counts.symlinks
            );
            if let Some(cs) = cpu_sum {
                println!(
                    "cpu median {:.2}  min {:.2}  max {:.2}  spread {:.2} ({:.1}%)",
                    cs.median, cs.min, cs.max, cs.spread, cs.spread_pct
                );
            }
            if let Some(rs) = read_sum {
                println!(
                    "read median {:.1} MiB/s  min {:.1}  max {:.1}  spread {:.1}",
                    rs.median, rs.min, rs.max, rs.spread
                );
            }
            if let Some(ws) = write_sum {
                println!(
                    "write median {:.1} MiB/s  min {:.1}  max {:.1}  spread {:.1}",
                    ws.median, ws.min, ws.max, ws.spread
                );
            }
            if let (Some(wall), Some(speed)) = (decompression_wall_sum, decompression_speed_sum) {
                println!(
                    "decompress wall median {}  speed {:.1} MiB/s  reps {}/{} warmup {}",
                    stats::fmt_duration(wall.median).trim(),
                    speed.median,
                    decompression_samples.len(),
                    reps_requested,
                    warmup_requested
                );
            }
            if let Some(verification) = &verification {
                println!("roundtrip {}", verification.status());
                if let Some(error) = &verification.error {
                    println!("roundtrip error: {error}");
                }
            }
            if let Some(rss_s) = rss_sum {
                println!(
                    "peak RSS median {}  min {}  max {}  spread {}",
                    stats::fmt_bytes(rss_s.median),
                    stats::fmt_bytes(rss_s.min),
                    stats::fmt_bytes(rss_s.max),
                    stats::fmt_bytes(rss_s.spread)
                );
            }
            println!("buf_size {}", crate::stats::fmt_bytes(job.buf_size as u64));
            println!(
                "sink {} source_mode {}",
                job.sink.as_str(),
                job.source_mode.as_str()
            );
            println!("corpus {}", corpus_description(&corpus_metadata));
            if budget_truncated && let Some(note) = &budget_truncated_note {
                println!("note: {note}");
                eprintln!("xc: bench {note}");
            }
            if was_interrupted_final {
                println!("note: interrupted — partial results shown");
                eprintln!("xc: bench interrupted — partial results shown");
            }
            if want_phases && !samples.is_empty() {
                // median phases
                let walk_vals: Vec<Duration> = samples
                    .iter()
                    .filter_map(|s| s.phases.as_ref().map(|p| p.walk))
                    .collect();
                let read_vals: Vec<Duration> = samples
                    .iter()
                    .filter_map(|s| s.phases.as_ref().map(|p| p.read))
                    .collect();
                let enc_vals: Vec<Duration> = samples
                    .iter()
                    .filter_map(|s| s.phases.as_ref().map(|p| p.encode))
                    .collect();
                let write_vals: Vec<Duration> = samples
                    .iter()
                    .filter_map(|s| s.phases.as_ref().map(|p| p.write))
                    .collect();
                if let (Some(wk), Some(rd), Some(ec), Some(wr)) = (
                    stats::summary_duration(&walk_vals),
                    stats::summary_duration(&read_vals),
                    stats::summary_duration(&enc_vals),
                    stats::summary_duration(&write_vals),
                ) {
                    println!(
                        "phases median walk {}  read {} (overlaps)  encode {} (overlaps)  write {}",
                        stats::fmt_duration(wk.median).trim(),
                        stats::fmt_duration(rd.median).trim(),
                        stats::fmt_duration(ec.median).trim(),
                        stats::fmt_duration(wr.median).trim()
                    );
                    eprintln!(
                        "stats: note: encode and read overlap on -T>1; phases are overlapping spans, not additive"
                    );
                }
            }
        } else {
            println!("no measured samples");
            if let Some(note) = &budget_truncated_note {
                println!("note: {note}");
            }
            if was_interrupted_final {
                println!("note: interrupted — no samples collected");
            }
        }
        // Detailed per-rep stats to stderr for completeness when --stats
        if want_stats && !samples.is_empty() {
            // Show median cpu etc already; also show last sample's detailed stats
            // is less useful than summary, so rely on summary above.
        }
        if skipped_any {
            eprintln!("xc: bench completed with skipped entries");
        }
    }

    if keep || keep_corpus {
        let kept = tmp.path().to_path_buf();
        let _ = tmp.keep();
        if keep_corpus {
            let corpus_path = corpus_metadata
                .profile
                .as_deref()
                .map(|profile| kept.join(format!("corpus-{profile}")))
                .unwrap_or_else(|| kept.clone());
            eprintln!("xc: generated corpus kept at {}", corpus_path.display());
        }
        if keep {
            eprintln!("xc: bench scratch data kept at {}", kept.display());
        }
    }

    // Clear interrupt flag for next run in same process (tests)
    crate::archive::clear_interrupted();

    let exit = if verification.as_ref().is_some_and(|result| !result.valid) {
        4
    } else if skipped_any {
        2
    } else {
        0
    };
    // If interrupted, still return 130? Backlog says Ctrl-C prints results so far rather than discarding,
    // not specifying exit code. Return 130 to signal interruption but after printing.
    if was_interrupted_final {
        Ok(130)
    } else {
        Ok(exit)
    }
}

#[derive(Debug, Clone)]
struct SweepConfig {
    codec: crate::cli::CodecFlag,
    level: Option<u32>,
    threads: u32,
    buf_size: usize,
    label: String,
}

#[derive(Debug)]
struct SweepSkipped {
    codec: String,
    level: Option<u32>,
    threads: u32,
    reason: String,
}

const BRACKET_DRIFT_THRESHOLD: f64 = 1.10;
// Sub-50 ms controls are dominated by process/filesystem noise on the small
// fixtures used for smoke runs. Record their drift, but do not void a session
// on that coarse a clock signal.
const BRACKET_MIN_CONTROL_MS: f64 = 50.0;

#[derive(Debug, Clone)]
struct SessionMetadata {
    bracketed: bool,
    bracket_complete: bool,
    control_config: Option<String>,
    control_first_median_ms: Option<f64>,
    control_last_median_ms: Option<f64>,
    drift_ratio: Option<f64>,
    drift_threshold: f64,
    voided: bool,
}

impl SessionMetadata {
    fn unbracketed() -> Self {
        Self {
            bracketed: false,
            bracket_complete: false,
            control_config: None,
            control_first_median_ms: None,
            control_last_median_ms: None,
            drift_ratio: None,
            drift_threshold: BRACKET_DRIFT_THRESHOLD,
            voided: false,
        }
    }

    fn json(&self) -> String {
        let optional_number = |value: Option<f64>| {
            value
                .map(|value| format!("{value:.3}"))
                .unwrap_or_else(|| "null".to_string())
        };
        let control = self
            .control_config
            .as_deref()
            .map(json_string)
            .unwrap_or_else(|| "null".to_string());
        format!(
            r#"{{"bracketed":{},"bracket_complete":{},"control_config":{},"control_first_median_ms":{},"control_last_median_ms":{},"drift_ratio":{},"drift_threshold":{:.3},"drift_min_control_ms":{:.1},"voided":{}}}"#,
            self.bracketed,
            self.bracket_complete,
            control,
            optional_number(self.control_first_median_ms),
            optional_number(self.control_last_median_ms),
            optional_number(self.drift_ratio),
            self.drift_threshold,
            BRACKET_MIN_CONTROL_MS,
            self.voided
        )
    }

    fn top_level_json_fields(&self) -> String {
        let object = self.json();
        format!(
            "\"bracketed\":{},\"bracket_complete\":{},\"control_config\":{},\"control_first_median_ms\":{},\"control_last_median_ms\":{},\"drift_ratio\":{},\"drift_threshold\":{:.3},\"drift_min_control_ms\":{:.1},\"voided\":{},\"session\":{}",
            self.bracketed,
            self.bracket_complete,
            self.control_config
                .as_deref()
                .map(json_string)
                .unwrap_or_else(|| "null".to_string()),
            self.control_first_median_ms
                .map(|value| format!("{value:.3}"))
                .unwrap_or_else(|| "null".to_string()),
            self.control_last_median_ms
                .map(|value| format!("{value:.3}"))
                .unwrap_or_else(|| "null".to_string()),
            self.drift_ratio
                .map(|value| format!("{value:.3}"))
                .unwrap_or_else(|| "null".to_string()),
            self.drift_threshold,
            BRACKET_MIN_CONTROL_MS,
            self.voided,
            object
        )
    }

    fn header_text(&self) -> String {
        if !self.bracketed {
            return "session: unbracketed (--no-bracket)".to_string();
        }
        let first = self
            .control_first_median_ms
            .map(|value| format!("{value:.3} ms"))
            .unwrap_or_else(|| "unavailable".to_string());
        let last = self
            .control_last_median_ms
            .map(|value| format!("{value:.3} ms"))
            .unwrap_or_else(|| "unavailable".to_string());
        let drift = self
            .drift_ratio
            .map(|value| format!("{value:.3}x"))
            .unwrap_or_else(|| "unavailable".to_string());
        let state = if self.voided {
            "VOIDED"
        } else if !self.bracket_complete {
            "incomplete"
        } else {
            "valid"
        };
        format!(
            "session: bracketed control; first {first}, last {last}, drift {drift} (threshold {:.2}x; controls >= {:.0} ms); {state}",
            self.drift_threshold, BRACKET_MIN_CONTROL_MS
        )
    }
}

fn median_wall_ms(samples: &[Sample]) -> Option<f64> {
    let walls: Vec<Duration> = samples.iter().map(|sample| sample.wall).collect();
    stats::summary_duration(&walls).map(|summary| summary.median.as_secs_f64() * 1000.0)
}

fn finish_session(
    bracketed: bool,
    control_config: Option<String>,
    first_control: &[Sample],
    last_control: &[Sample],
    interrupted: bool,
) -> SessionMetadata {
    let first_median = median_wall_ms(first_control);
    let last_median = median_wall_ms(last_control);
    let drift_ratio = match (first_median, last_median) {
        (Some(first), Some(last)) if first > 0.0 && last > 0.0 => {
            Some((first / last).max(last / first))
        }
        _ => None,
    };
    let bracket_complete =
        bracketed && !interrupted && first_median.is_some() && last_median.is_some();
    let voided = bracket_complete
        && first_median.is_some_and(|value| value >= BRACKET_MIN_CONTROL_MS)
        && last_median.is_some_and(|value| value >= BRACKET_MIN_CONTROL_MS)
        && drift_ratio.is_some_and(|ratio| ratio > BRACKET_DRIFT_THRESHOLD);
    SessionMetadata {
        bracketed,
        bracket_complete,
        control_config,
        control_first_median_ms: first_median,
        control_last_median_ms: last_median,
        drift_ratio,
        drift_threshold: BRACKET_DRIFT_THRESHOLD,
        voided,
    }
}

/// Everything a bracket arm needs beyond which job it runs and what to call
/// it. Both call sites pass identical values for all of these, so they travel
/// together rather than as eight positional arguments that must be kept in the
/// same order in two places.
#[derive(Clone, Copy)]
struct BracketRun {
    operation: Operation,
    input_bytes: u64,
    want_stats: bool,
    want_phases: bool,
    warmup_requested: u32,
    reps_requested: u32,
    time_budget: Option<Duration>,
    sweep_start: Instant,
}

fn run_bracket_arm(job: &Job, run: BracketRun, label: &str) -> Result<Vec<Sample>, Error> {
    let BracketRun {
        operation,
        input_bytes,
        want_stats,
        want_phases,
        warmup_requested,
        reps_requested,
        time_budget,
        sweep_start,
    } = run;
    let mut samples = Vec::new();
    for index in 0..warmup_requested {
        if crate::archive::was_interrupted()
            || time_budget.is_some_and(|budget| sweep_start.elapsed() >= budget)
        {
            return Ok(samples);
        }
        let sample = run_sample(job, operation, input_bytes, want_stats, want_phases)?;
        eprintln!(
            "bracket {label} warmup {}/{}: wall {}",
            index + 1,
            warmup_requested,
            stats::fmt_duration(sample.wall).trim()
        );
    }
    for index in 0..reps_requested {
        if crate::archive::was_interrupted()
            || time_budget.is_some_and(|budget| sweep_start.elapsed() >= budget)
        {
            break;
        }
        let sample = run_sample(job, operation, input_bytes, want_stats, want_phases)?;
        eprintln!(
            "bracket {label} sample {}/{}: wall {}",
            index + 1,
            reps_requested,
            stats::fmt_duration(sample.wall).trim()
        );
        samples.push(sample);
    }
    Ok(samples)
}

#[derive(Debug)]
struct SweepResult {
    config: SweepConfig,
    job: Job,
    samples: Vec<Sample>,
    warmup_samples: Vec<Sample>,
    decompression_samples: Vec<Sample>,
    decompression_warmups: Vec<Sample>,
    verification: Option<Verification>,
    budget_truncated: bool,
    budget_note: Option<String>,
}

fn make_job_for_config(
    base: &BenchCli,
    dest: PathBuf,
    normalized: Vec<OsString>,
    codec: crate::cli::CodecFlag,
    level: Option<u32>,
    threads: u32,
    buf_size: usize,
) -> Result<Job, String> {
    let mut b = base.clone();
    // clear sweep flags
    b.levels = None;
    b.codecs = None;
    b.buf_sizes = None;
    b.threads = threads.to_string();
    b.level = level;
    b.buf_size = Some(format!("{buf_size}"));
    // set codec flags
    b.zstd = false;
    b.gzip = false;
    b.bzip2 = false;
    b.xz = false;
    b.seven_z = false;
    b.tar = false;
    match codec {
        crate::cli::CodecFlag::Zstd => b.zstd = true,
        crate::cli::CodecFlag::Gzip => b.gzip = true,
        crate::cli::CodecFlag::Bzip2 => b.bzip2 = true,
        crate::cli::CodecFlag::Xz => b.xz = true,
        crate::cli::CodecFlag::SevenZ => b.seven_z = true,
        crate::cli::CodecFlag::Tar => b.tar = true,
    }
    Job::for_bench(b, dest, normalized).map_err(|e| e.to_string())
}

fn run_sweep(mut bench: BenchCli, normalized: Vec<OsString>) -> Result<u8, Error> {
    let format = effective_format(&bench)?;
    let json = format == BenchFormat::Json;
    let csv = format == BenchFormat::Csv;
    let markdown = format == BenchFormat::Markdown;
    let html = format == BenchFormat::Html;
    let output_path = bench.output.clone();
    let run_id = new_run_id();
    let direction = bench.direction;
    if direction != BenchDirection::Compress && bench.sink.as_deref() == Some("null") {
        return Err(Error::usage(
            "--sink null is only valid with --direction compress; decompression needs a reusable artifact",
        ));
    }
    let keep = bench.keep;
    let keep_corpus = bench.keep_corpus;
    let want_stats = bench.stats.is_some()
        || matches!(
            format,
            BenchFormat::Table | BenchFormat::Markdown | BenchFormat::Html
        );
    let want_phases = bench.stats.as_deref() == Some("phases");
    let reps_requested = bench.reps;
    let warmup_requested = bench.warmup;
    let time_budget = bench
        .time_budget
        .as_deref()
        .map(|s| {
            stats::parse_duration(s).ok_or_else(|| {
                Error::usage(format!(
                    "--time-budget '{s}' invalid; use like 10s, 500ms, 2m, 1h"
                ))
            })
        })
        .transpose()?;
    let time_budget_label = bench.time_budget.clone();

    // Parse sweep dimensions
    let levels_vec: Vec<u32> = if let Some(ref s) = bench.levels {
        parse_levels(s)?
    } else if let Some(l) = bench.level {
        vec![l]
    } else {
        vec![3]
    };
    let threads_vec: Vec<u32> = parse_threads_list(&bench.threads)?;
    let codecs_vec: Vec<crate::cli::CodecFlag> = if let Some(ref s) = bench.codecs {
        parse_codecs(s)?
    } else if let Some(f) = bench.codec_flag() {
        vec![f]
    } else {
        vec![crate::cli::CodecFlag::Zstd]
    };
    let buf_sizes_vec: Vec<usize> = if let Some(ref s) = bench.buf_sizes {
        parse_buf_sizes(s)?
    } else if let Some(ref s) = bench.buf_size {
        vec![
            crate::plan::parse_human_bytes(s)
                .ok_or_else(|| Error::usage(format!("--buf-size '{s}' invalid")))?,
        ]
    } else {
        vec![crate::plan::resolve_buf_size(None)?]
    };

    // Build cross product and filter invalid
    let mut configs: Vec<SweepConfig> = Vec::new();
    let mut skipped: Vec<SweepSkipped> = Vec::new();
    for &codec in &codecs_vec {
        for &level in &levels_vec {
            for &threads in &threads_vec {
                for &buf_size in &buf_sizes_vec {
                    let codec_str = match codec {
                        crate::cli::CodecFlag::Zstd => "zstd",
                        crate::cli::CodecFlag::Gzip => "gzip",
                        crate::cli::CodecFlag::Bzip2 => "bzip2",
                        crate::cli::CodecFlag::Xz => "xz",
                        crate::cli::CodecFlag::SevenZ => "7z",
                        crate::cli::CodecFlag::Tar => "tar",
                    };
                    if let Some(reason) = invalid_sweep_config(&bench, codec, level, threads) {
                        skipped.push(SweepSkipped {
                            codec: codec_str.to_string(),
                            level: Some(level),
                            threads,
                            reason,
                        });
                        continue;
                    }
                    let buf_label = crate::stats::fmt_bytes(buf_size as u64);
                    let extreme = if codec == crate::cli::CodecFlag::Xz && bench.extreme {
                        " -e"
                    } else {
                        ""
                    };
                    let label = if buf_sizes_vec.len() > 1 {
                        format!("{codec_str}{extreme} -{level} -T{threads} buf {buf_label}")
                    } else {
                        format!("{codec_str}{extreme} -{level} -T{threads}")
                    };
                    configs.push(SweepConfig {
                        codec,
                        level: Some(level),
                        threads,
                        buf_size,
                        label,
                    });
                }
            }
        }
    }

    if configs.is_empty() && skipped.is_empty() {
        return Err(Error::usage("sweep produced no configs"));
    }

    // Print run count and estimated duration BEFORE starting (B6)
    let total_configs = configs.len();
    let directions = if direction == BenchDirection::Both {
        2
    } else {
        1
    };
    let total_runs =
        total_configs * (warmup_requested as usize + reps_requested as usize) * directions;
    let bracket_runs = if bench.no_bracket {
        0
    } else {
        2 * (warmup_requested as usize + reps_requested as usize)
    };
    let skipped_count = skipped.len();
    if buf_sizes_vec.len() > 1 {
        eprintln!(
            "sweep: {} levels × {} threads × {} codecs × {} buf_sizes = {} configs ({} skipped), {} reps + {} warmup = {} runs",
            levels_vec.len(),
            threads_vec.len(),
            codecs_vec.len(),
            buf_sizes_vec.len(),
            total_configs,
            skipped_count,
            reps_requested,
            warmup_requested,
            total_runs
        );
    } else {
        eprintln!(
            "sweep: {} levels × {} threads × {} codecs = {} configs ({} skipped), {} reps + {} warmup = {} runs",
            levels_vec.len(),
            threads_vec.len(),
            codecs_vec.len(),
            total_configs,
            skipped_count,
            reps_requested,
            warmup_requested,
            total_runs
        );
    }
    if !skipped.is_empty() {
        for s in &skipped {
            let lvl = s.level.map(|v| format!("-{v}")).unwrap_or_default();
            eprintln!("skip: {} {} -T{}: {}", s.codec, lvl, s.threads, s.reason);
        }
    }
    // Estimated duration: unknown per-run time, so just report count; could estimate 0.1s per run
    let est_per_run = Duration::from_millis(100);
    eprintln!(
        "sweep: estimated duration ~{} ({} ms per run est)",
        stats::fmt_duration(est_per_run * (total_runs + bracket_runs) as u32).trim(),
        est_per_run.as_millis()
    );
    if bench.no_bracket {
        eprintln!("sweep: bracket controls disabled (--no-bracket)");
    } else {
        eprintln!(
            "sweep: {} measured runs + {} bracket control runs",
            total_runs, bracket_runs
        );
    }

    // Prepare scratch dir and input info (same for all configs)
    let tmp = tempfile::tempdir().map_err(Error::Io)?;
    let generated_corpus = prepare_requested_corpus(&mut bench, tmp.path())?;
    let sources_for_size = bench.sources.clone();
    let environment = crate::environment::Environment::capture(tmp.path());
    let environment_json = environment.to_json();
    // Compute workload shape once, before any benchmark timer starts.
    let walked = crate::source::walk(
        &sources_for_size,
        &crate::source::WalkOptions {
            dereference: bench.dereference,
            exclude: &bench.exclude,
            exclude_from: &bench.exclude_from,
            allow_partial: false,
            junk: false,
        },
    )?;
    let summary = crate::source::summarize_walked(&walked);
    let (input_bytes, entry_counts) = (summary.logical_bytes, summary.counts);
    let workload_shape = crate::corpus::analyze_shape(&walked)?;
    let mut corpus_metadata = generated_corpus.unwrap_or_else(|| {
        crate::corpus::CorpusMetadata::external(&sources_for_size, input_bytes, entry_counts.files)
    });
    corpus_metadata.shape = Some(workload_shape);
    let corpus_json = corpus_metadata.to_json();

    // Build jobs per config
    let mut sweep_results: Vec<SweepResult> = Vec::new();
    for (config_index, cfg) in configs.iter().enumerate() {
        // Every config owns one artifact so decompression can reuse it without
        // recompressing or accidentally reading the preceding config's bytes.
        let dest = tmp.path().join(format!("config-{config_index}.archive"));
        let job = match make_job_for_config(
            &bench,
            dest,
            normalized.clone(),
            cfg.codec,
            cfg.level,
            cfg.threads,
            cfg.buf_size,
        ) {
            Ok(j) => j,
            Err(reason) => {
                // Should have been filtered earlier, but handle
                skipped.push(SweepSkipped {
                    codec: format!("{:?}", cfg.codec),
                    level: cfg.level,
                    threads: cfg.threads,
                    reason,
                });
                continue;
            }
        };
        sweep_results.push(SweepResult {
            config: cfg.clone(),
            job,
            samples: Vec::new(),
            warmup_samples: Vec::new(),
            decompression_samples: Vec::new(),
            decompression_warmups: Vec::new(),
            verification: None,
            budget_truncated: false,
            budget_note: None,
        });
    }

    if sweep_results.is_empty() {
        eprintln!("sweep: no valid configs after filtering");
        return Ok(1);
    }

    if direction == BenchDirection::Decompress {
        eprintln!(
            "setup: building one reusable decompression artifact per config ({} total, excluded from timing)",
            sweep_results.len()
        );
        for result in &sweep_results {
            prepare_artifact(&result.job)?;
        }
    }
    let primary_operation = if direction == BenchDirection::Decompress {
        Operation::Decompress
    } else {
        Operation::Compress
    };

    // Interleaved execution: warmup first (per config sequential), then reps interleaved
    crate::archive::bench_set_active(true);
    crate::archive::clear_interrupted();
    let sweep_start = Instant::now();
    let mut global_interrupted = false;
    let bracketed = !bench.no_bracket;
    let bracket_run = BracketRun {
        operation: primary_operation,
        input_bytes,
        want_stats,
        want_phases,
        warmup_requested,
        reps_requested,
        time_budget,
        sweep_start,
    };
    let control_config = bracketed.then(|| sweep_results[0].config.label.clone());
    let first_control_samples = if bracketed {
        let control = &sweep_results[0];
        eprintln!("bracket: first control arm {}", control.config.label);
        let samples = run_bracket_arm(&control.job, bracket_run, "first")?;
        if crate::archive::was_interrupted() {
            global_interrupted = true;
        }
        samples
    } else {
        Vec::new()
    };

    // Warmup: per config sequential (could also interleave, but sequential is fine)
    for res in &mut sweep_results {
        if crate::archive::was_interrupted() {
            global_interrupted = true;
            break;
        }
        for wi in 0..warmup_requested {
            if crate::archive::was_interrupted() {
                global_interrupted = true;
                break;
            }
            if let Some(budget) = time_budget
                && sweep_start.elapsed() >= budget
            {
                res.budget_truncated = true;
                res.budget_note = Some(format!(
                    "budget {}: time exceeded during warmup",
                    time_budget_label.as_deref().unwrap_or("?")
                ));
                break;
            }
            let sample = run_sample(
                &res.job,
                primary_operation,
                input_bytes,
                want_stats,
                want_phases,
            )?;
            eprintln!(
                "warmup {}/{} {}: wall {}",
                wi + 1,
                warmup_requested,
                res.config.label,
                stats::fmt_duration(sample.wall).trim()
            );
            res.warmup_samples.push(sample);
        }
        if global_interrupted {
            break;
        }
    }

    // Interleaved reps: for rep_idx in 0..reps, for each config
    for rep_idx in 0..reps_requested {
        for res in &mut sweep_results {
            if global_interrupted || crate::archive::was_interrupted() {
                global_interrupted = true;
                break;
            }
            if res.budget_truncated {
                continue;
            }
            if (res.samples.len() as u32) >= reps_requested {
                continue;
            }
            if let Some(budget) = time_budget {
                if sweep_start.elapsed() >= budget {
                    res.budget_truncated = true;
                    res.budget_note = Some(format!(
                        "budget {}: truncated reps from {} to {}",
                        time_budget_label.as_deref().unwrap_or("?"),
                        reps_requested,
                        res.samples.len()
                    ));
                    continue;
                }
                // est next rep
                if !res.samples.is_empty() {
                    let walls: Vec<Duration> = res.samples.iter().map(|s| s.wall).collect();
                    if let Some(sum) = stats::summary_duration(&walls)
                        && sweep_start.elapsed() + sum.median > budget
                    {
                        res.budget_truncated = true;
                        res.budget_note = Some(format!(
                            "budget {}: truncated reps from {} to {} (est next {:.1} ms would exceed)",
                            time_budget_label.as_deref().unwrap_or("?"),
                            reps_requested,
                            res.samples.len(),
                            sum.median.as_secs_f64() * 1000.0
                        ));
                        continue;
                    }
                }
            }
            let sample = run_sample(
                &res.job,
                primary_operation,
                input_bytes,
                want_stats,
                want_phases,
            )?;
            // per-rep feedback interleaved
            eprintln!(
                "rep {}/{} {}: wall {}",
                rep_idx + 1,
                reps_requested,
                res.config.label,
                stats::fmt_duration(sample.wall).trim()
            );
            res.samples.push(sample);
        }
        if global_interrupted {
            break;
        }
    }

    if direction == BenchDirection::Both && !global_interrupted {
        for (index, result) in sweep_results.iter_mut().enumerate() {
            if !create_dest(&result.job)?.exists() {
                prepare_artifact(&result.job)?;
            }
            let verification =
                verify_round_trip(&result.job, &tmp.path().join(format!("roundtrip-{index}")));
            eprintln!(
                "round-trip {}: {}",
                result.config.label,
                verification.status()
            );
            if let Some(error) = &verification.error {
                eprintln!("round-trip {}: {error}", result.config.label);
            }
            result.verification = Some(verification);
        }

        for result in &mut sweep_results {
            for warmup_index in 0..warmup_requested {
                if crate::archive::was_interrupted() {
                    global_interrupted = true;
                    break;
                }
                if result.budget_truncated {
                    break;
                }
                if let Some(budget) = time_budget
                    && sweep_start.elapsed() >= budget
                {
                    result.budget_truncated = true;
                    result.budget_note = Some(format!(
                        "budget {}: time exceeded during decompression warmup",
                        time_budget_label.as_deref().unwrap_or("?")
                    ));
                    break;
                }
                let sample = run_sample(
                    &result.job,
                    Operation::Decompress,
                    input_bytes,
                    want_stats,
                    false,
                )?;
                eprintln!(
                    "decompress warmup {}/{} {}: wall {}",
                    warmup_index + 1,
                    warmup_requested,
                    result.config.label,
                    stats::fmt_duration(sample.wall).trim()
                );
                result.decompression_warmups.push(sample);
            }
        }

        for rep_index in 0..reps_requested {
            for result in &mut sweep_results {
                if global_interrupted || crate::archive::was_interrupted() {
                    global_interrupted = true;
                    break;
                }
                if result.budget_truncated {
                    continue;
                }
                if let Some(budget) = time_budget
                    && sweep_start.elapsed() >= budget
                {
                    result.budget_truncated = true;
                    result.budget_note = Some(format!(
                        "budget {}: truncated decompression reps from {} to {}",
                        time_budget_label.as_deref().unwrap_or("?"),
                        reps_requested,
                        result.decompression_samples.len()
                    ));
                    continue;
                }
                let sample = run_sample(
                    &result.job,
                    Operation::Decompress,
                    input_bytes,
                    want_stats,
                    false,
                )?;
                eprintln!(
                    "decompress rep {}/{} {}: wall {}",
                    rep_index + 1,
                    reps_requested,
                    result.config.label,
                    stats::fmt_duration(sample.wall).trim()
                );
                result.decompression_samples.push(sample);
            }
            if global_interrupted {
                break;
            }
        }
    }

    let last_control_samples = if bracketed && !global_interrupted {
        let control = &sweep_results[0];
        eprintln!("bracket: last control arm {}", control.config.label);
        let samples = run_bracket_arm(&control.job, bracket_run, "last")?;
        if crate::archive::was_interrupted() {
            global_interrupted = true;
        }
        samples
    } else {
        Vec::new()
    };

    crate::archive::bench_set_active(false);
    let was_interrupted = crate::archive::was_interrupted() || global_interrupted;
    if was_interrupted {
        eprintln!("xc: bench sweep interrupted — printing results collected so far");
    }
    let session = finish_session(
        bracketed,
        control_config,
        &first_control_samples,
        &last_control_samples,
        was_interrupted,
    );
    if session.bracketed {
        eprintln!("{}", session.header_text());
    }
    if session.voided {
        eprintln!(
            "xc: bench sweep VOIDED: bracket control drift exceeded {:.2}×",
            session.drift_threshold
        );
    }
    let session_json = session.json();

    // Prepare sorted comparison rows. Higher ratio and higher throughput are
    // better; peak RSS sorts in the opposite direction.
    let mut rows: Vec<ComparisonRow> = Vec::new();
    for res in &sweep_results {
        let ratios: Vec<f64> = res.samples.iter().map(|s| s.ratio).collect();
        let reads: Vec<f64> = res.samples.iter().map(|s| s.read_mib).collect();
        let rsss: Vec<u64> = res
            .samples
            .iter()
            .chain(&res.decompression_samples)
            .map(|s| s.peak_rss)
            .collect();
        let decompress_speeds: Vec<f64> = res
            .decompression_samples
            .iter()
            .map(|sample| sample.read_mib)
            .collect();
        let ratio_sum = stats::summary_f64(&ratios);
        let read_sum = stats::summary_f64(&reads);
        let rss_sum = stats::summary_u64(&rsss);
        let codec_str = match res.config.codec {
            crate::cli::CodecFlag::Zstd => "zstd",
            crate::cli::CodecFlag::Gzip => "gzip",
            crate::cli::CodecFlag::Bzip2 => "bzip2",
            crate::cli::CodecFlag::Xz => "xz",
            crate::cli::CodecFlag::SevenZ => "7z",
            crate::cli::CodecFlag::Tar => "tar",
        };
        let primary_speed = read_sum.map(|summary| summary.median).unwrap_or(0.0);
        rows.push(ComparisonRow {
            codec: codec_str.to_string(),
            level: res.job.level,
            threads: res.config.threads,
            buf_size: res.config.buf_size,
            sink: res.job.sink.as_str().to_string(),
            source_mode: res.job.source_mode.as_str().to_string(),
            metrics: ComparisonMetrics {
                ratio: ratio_sum.map(|summary| summary.median).unwrap_or(0.0),
                compress_mib: if direction == BenchDirection::Decompress {
                    0.0
                } else {
                    primary_speed
                },
                decompress_mib: if direction == BenchDirection::Decompress {
                    primary_speed
                } else {
                    stats::summary_f64(&decompress_speeds)
                        .map(|summary| summary.median)
                        .unwrap_or(0.0)
                },
                peak_rss: rss_sum.map(|summary| summary.median).unwrap_or(0),
            },
            status: if session.voided {
                "VOIDED".to_string()
            } else {
                res.verification
                    .as_ref()
                    .map(|verification| verification.status().to_string())
                    .unwrap_or_else(|| "-".to_string())
            },
            budget_note: res.budget_note.clone(),
            frontier: false,
            baseline: None,
        });
    }
    mark_pareto_frontier(&mut rows);
    sort_comparison_rows(&mut rows, bench.sort);

    if json {
        let primary_direction = if direction == BenchDirection::Decompress {
            "decompress"
        } else {
            "compress"
        };
        let mut machine_output = format!(
            r#"{{"schema_version":1,"record_type":"header","run_id":{},"direction":"{}","configs":{},"configs_skipped":{},"reps_requested":{},"warmup_requested":{},"input_bytes":{},"entries":{},"entries_files":{},"entries_dirs":{},"entries_links":{},"environment":{},"corpus":{},{} }}"#,
            json_string(&run_id),
            direction_str(direction),
            sweep_results.len(),
            skipped.len(),
            reps_requested,
            warmup_requested,
            input_bytes,
            entry_counts.total,
            entry_counts.files,
            entry_counts.dirs,
            entry_counts.symlinks,
            environment_json,
            corpus_json,
            session.top_level_json_fields()
        );
        machine_output.push('\n');
        for result in &sweep_results {
            let status = if session.voided {
                "VOIDED"
            } else {
                result
                    .verification
                    .as_ref()
                    .map(Verification::status)
                    .unwrap_or("UNVERIFIED")
            };
            let primary_context = RecordContext {
                run_id: &run_id,
                config: &result.config.label,
                job: &result.job,
                direction: primary_direction,
                input_bytes,
                status,
                environment_json: &environment_json,
                corpus_json: &corpus_json,
                session_json: &session_json,
            };
            for (index, sample) in result.warmup_samples.iter().enumerate() {
                machine_output.push_str(&json_run_record(
                    &primary_context,
                    sample,
                    true,
                    index + 1,
                ));
                machine_output.push('\n');
            }
            for (index, sample) in result.samples.iter().enumerate() {
                machine_output.push_str(&json_run_record(
                    &primary_context,
                    sample,
                    false,
                    index + 1,
                ));
                machine_output.push('\n');
            }
            if direction == BenchDirection::Both {
                let decompression_context = RecordContext {
                    run_id: &run_id,
                    config: &result.config.label,
                    job: &result.job,
                    direction: "decompress",
                    input_bytes,
                    status,
                    environment_json: &environment_json,
                    corpus_json: &corpus_json,
                    session_json: &session_json,
                };
                for (index, sample) in result.decompression_warmups.iter().enumerate() {
                    machine_output.push_str(&json_run_record(
                        &decompression_context,
                        sample,
                        true,
                        index + 1,
                    ));
                    machine_output.push('\n');
                }
                for (index, sample) in result.decompression_samples.iter().enumerate() {
                    machine_output.push_str(&json_run_record(
                        &decompression_context,
                        sample,
                        false,
                        index + 1,
                    ));
                    machine_output.push('\n');
                }
            }
        }

        // Preserve a final aggregate object for existing scripts while each
        // actual run is independently consumable above it.
        let mut results_json = String::from("[");
        for (idx, res) in sweep_results.iter().enumerate() {
            if idx > 0 {
                results_json.push(',');
            }
            let walls: Vec<Duration> = res.samples.iter().map(|s| s.wall).collect();
            let wall_sum = stats::summary_duration(&walls);
            let wall_median_ms = wall_sum
                .map(|s| s.median.as_secs_f64() * 1000.0)
                .unwrap_or(0.0);
            let archive_bytes_median = {
                let mut v: Vec<u64> = res.samples.iter().map(|s| s.archive_bytes).collect();
                v.sort();
                if v.is_empty() {
                    fs::metadata(create_dest(&res.job).unwrap())
                        .map(|metadata| metadata.len())
                        .unwrap_or(0)
                } else if v.len() % 2 == 1 {
                    v[v.len() / 2]
                } else {
                    (v[v.len() / 2 - 1] + v[v.len() / 2]) / 2
                }
            };
            let ratio_median = {
                let ratios: Vec<f64> = res.samples.iter().map(|s| s.ratio).collect();
                stats::summary_f64(&ratios).map(|s| s.median).unwrap_or(0.0)
            };
            // Build per-config json
            let cfg_label = &res.config.label;
            let codec_str = match res.config.codec {
                crate::cli::CodecFlag::Zstd => "zstd",
                crate::cli::CodecFlag::Gzip => "gzip",
                crate::cli::CodecFlag::Bzip2 => "bzip2",
                crate::cli::CodecFlag::Xz => "xz",
                crate::cli::CodecFlag::SevenZ => "7z",
                crate::cli::CodecFlag::Tar => "tar",
            };
            let wall_obj = if let Some(ws) = wall_sum {
                format!(
                    r#""wall":{{"median_ms":{:.3},"min_ms":{:.3},"max_ms":{:.3},"spread_ms":{:.3}}}"#,
                    ws.median.as_secs_f64() * 1000.0,
                    ws.min.as_secs_f64() * 1000.0,
                    ws.max.as_secs_f64() * 1000.0,
                    ws.spread.as_secs_f64() * 1000.0
                )
            } else {
                r#""wall":null"#.to_string()
            };
            let samples_json = sample_array_json(&res.samples, &res.warmup_samples);
            let decompression_json = if direction == BenchDirection::Both {
                let walls: Vec<Duration> = res
                    .decompression_samples
                    .iter()
                    .map(|sample| sample.wall)
                    .collect();
                let speeds: Vec<f64> = res
                    .decompression_samples
                    .iter()
                    .map(|sample| sample.read_mib)
                    .collect();
                let samples =
                    sample_array_json(&res.decompression_samples, &res.decompression_warmups);
                match (stats::summary_duration(&walls), stats::summary_f64(&speeds)) {
                    (Some(wall), Some(speed)) => format!(
                        r#"{{"reps_actual":{},"wall_median_ms":{:.3},"mib_per_s":{:.1},"samples":{samples}}}"#,
                        res.decompression_samples.len(),
                        wall.median.as_secs_f64() * 1000.0,
                        speed.median
                    ),
                    _ => format!(
                        r#"{{"reps_actual":0,"wall_median_ms":null,"mib_per_s":null,"samples":{samples}}}"#
                    ),
                }
            } else {
                "null".to_string()
            };
            let roundtrip_json = if let Some(verification) = &res.verification {
                let source = verification
                    .source_sha256
                    .as_deref()
                    .map(json_string)
                    .unwrap_or_else(|| "null".to_string());
                let decoded = verification
                    .decoded_sha256
                    .as_deref()
                    .map(json_string)
                    .unwrap_or_else(|| "null".to_string());
                let error = verification
                    .error
                    .as_deref()
                    .map(json_string)
                    .unwrap_or_else(|| "null".to_string());
                format!(
                    r#"{{"status":"{}","source_sha256":{source},"decoded_sha256":{decoded},"error":{error}}}"#,
                    verification.status()
                )
            } else {
                "null".to_string()
            };
            let result_status = if session.voided {
                "VOIDED"
            } else {
                res.verification
                    .as_ref()
                    .map(Verification::status)
                    .unwrap_or("UNVERIFIED")
            };
            results_json.push_str(&format!(
                r#"{{"config":"{cfg_label}","codec":"{codec_str}","level":{},"threads":{},"buf_size":{},"buf_size_human":"{}","sink":"{}","source_mode":"{}","direction":"{}","status":"{}","reps_actual":{},"wall_median_ms":{:.3},{wall_obj},"archive_bytes":{},"output_checksum_crc32":{},"ratio":{:.3},"samples":{samples_json},"decompression":{decompression_json},"roundtrip":{roundtrip_json},"environment":{environment_json},"corpus":{corpus_json},"session":{session_json}}}"#,
                res.config.level.unwrap_or(0),
                res.config.threads,
                res.config.buf_size,
                crate::stats::fmt_bytes(res.config.buf_size as u64),
                res.job.sink.as_str(),
                res.job.source_mode.as_str(),
                direction_str(direction),
                result_status,
                res.samples.len(),
                wall_median_ms,
                archive_bytes_median,
                checksum_json(res.samples.first().and_then(|sample| sample.checksum_crc32)),
                ratio_median
            ));
            // add budget/interrupted if needed
        }
        results_json.push(']');
        let skipped_json = {
            let mut s = String::from("[");
            for (i, sk) in skipped.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                s.push_str(&format!(
                    r#"{{"codec":"{}","level":{},"threads":{},"reason":"{}"}}"#,
                    sk.codec,
                    sk.level
                        .map(|v| v.to_string())
                        .unwrap_or("null".to_string()),
                    sk.threads,
                    sk.reason.replace('"', "'")
                ));
            }
            s.push(']');
            s
        };
        let out = format!(
            r#"{{"schema_version":1,"record_type":"summary","run_id":{},"sweep":true,"direction":"{}","input_bytes":{input_bytes},"entries":{},"entries_files":{},"entries_dirs":{},"entries_links":{},"reps_requested":{},"warmup":{},"time_budget":{},"results":{results_json},"skipped":{skipped_json},"interrupted":{},"environment":{environment_json},"corpus":{corpus_json},{} }}"#,
            json_string(&run_id),
            direction_str(direction),
            entry_counts.total,
            entry_counts.files,
            entry_counts.dirs,
            entry_counts.symlinks,
            reps_requested,
            warmup_requested,
            time_budget_label
                .as_ref()
                .map(|s| format!("\"{s}\""))
                .unwrap_or("null".to_string()),
            was_interrupted,
            session.top_level_json_fields()
        );
        machine_output.push_str(&out);
        append_output(output_path.as_deref(), &machine_output)?;
        if let Some(path) = &output_path {
            eprintln!("xc: appended JSON results to {}", path.display());
        }
        // also human summaries to stderr
        for res in &sweep_results {
            let walls: Vec<Duration> = res.samples.iter().map(|s| s.wall).collect();
            if let Some(ws) = stats::summary_duration(&walls) {
                eprintln!(
                    "summary {}: wall median {} min {} max {} spread {}",
                    res.config.label,
                    stats::fmt_duration(ws.median).trim(),
                    stats::fmt_duration(ws.min).trim(),
                    stats::fmt_duration(ws.max).trim(),
                    stats::fmt_duration(ws.spread).trim()
                );
            }
            if let Some(note) = &res.budget_note {
                eprintln!("note {}: {note}", res.config.label);
            }
        }
    } else if csv {
        let primary_direction = if direction == BenchDirection::Decompress {
            "decompress"
        } else {
            "compress"
        };
        let mut machine_output = String::new();
        if csv_needs_header(output_path.as_deref())? {
            machine_output.push_str(CSV_HEADER);
            machine_output.push('\n');
        }
        for result in &sweep_results {
            let status = if session.voided {
                "VOIDED"
            } else {
                result
                    .verification
                    .as_ref()
                    .map(Verification::status)
                    .unwrap_or("UNVERIFIED")
            };
            let primary_context = RecordContext {
                run_id: &run_id,
                config: &result.config.label,
                job: &result.job,
                direction: primary_direction,
                input_bytes,
                status,
                environment_json: &environment_json,
                corpus_json: &corpus_json,
                session_json: &session_json,
            };
            for (index, sample) in result.warmup_samples.iter().enumerate() {
                machine_output.push_str(&csv_run_record(&primary_context, sample, true, index + 1));
                machine_output.push('\n');
            }
            for (index, sample) in result.samples.iter().enumerate() {
                machine_output.push_str(&csv_run_record(
                    &primary_context,
                    sample,
                    false,
                    index + 1,
                ));
                machine_output.push('\n');
            }
            if direction == BenchDirection::Both {
                let decompression_context = RecordContext {
                    run_id: &run_id,
                    config: &result.config.label,
                    job: &result.job,
                    direction: "decompress",
                    input_bytes,
                    status,
                    environment_json: &environment_json,
                    corpus_json: &corpus_json,
                    session_json: &session_json,
                };
                for (index, sample) in result.decompression_warmups.iter().enumerate() {
                    machine_output.push_str(&csv_run_record(
                        &decompression_context,
                        sample,
                        true,
                        index + 1,
                    ));
                    machine_output.push('\n');
                }
                for (index, sample) in result.decompression_samples.iter().enumerate() {
                    machine_output.push_str(&csv_run_record(
                        &decompression_context,
                        sample,
                        false,
                        index + 1,
                    ));
                    machine_output.push('\n');
                }
            }
        }
        append_output(output_path.as_deref(), &machine_output)?;
        if let Some(path) = &output_path {
            eprintln!("xc: appended CSV results to {}", path.display());
        }
        for result in &sweep_results {
            if let Some(note) = &result.budget_note {
                eprintln!("note {}: {note}", result.config.label);
            }
        }
    } else if markdown {
        println!(
            "{}\n\nSession: {}",
            render_markdown_table(&rows),
            session.header_text()
        );
        eprintln!("corpus: {}", corpus_description(&corpus_metadata));
        for row in &rows {
            if let Some(note) = &row.budget_note {
                eprintln!(
                    "note {} -{} -T{}: {note}",
                    row.codec, row.level, row.threads
                );
            }
        }
    } else if html {
        print!(
            "{}",
            render_html_report_with_session(
                &rows,
                &environment,
                &corpus_metadata,
                direction,
                Some(&session),
            )
        );
        for row in &rows {
            if let Some(note) = &row.budget_note {
                eprintln!(
                    "note {} -{} -T{}: {note}",
                    row.codec, row.level, row.threads
                );
            }
        }
    } else {
        println!(
            "sweep results (direction {}, sorted by {:?}, median headline):",
            direction_str(direction),
            bench.sort
        );
        println!("{}", session.header_text());
        println!("corpus: {}", corpus_description(&corpus_metadata));
        if std::io::stdout().is_terminal() {
            println!("{}", render_unicode_table(&rows));
        } else {
            println!("{}", render_plain_table(&rows));
        }
        for row in &rows {
            if let Some(note) = &row.budget_note {
                println!(
                    "note {} -{} -T{}: {note}",
                    row.codec, row.level, row.threads
                );
            }
        }
        if !skipped.is_empty() {
            println!("\nskipped {} configs:", skipped.len());
            for s in &skipped {
                let lvl = s.level.map(|v| format!("-{v}")).unwrap_or_default();
                println!("  {} {} -T{}: {}", s.codec, lvl, s.threads, s.reason);
            }
        }
        if was_interrupted {
            println!("\nnote: interrupted — partial results shown");
        }
    }

    if keep || keep_corpus {
        let kept = tmp.path().to_path_buf();
        let _ = tmp.keep();
        if keep_corpus {
            let corpus_path = corpus_metadata
                .profile
                .as_deref()
                .map(|profile| kept.join(format!("corpus-{profile}")))
                .unwrap_or_else(|| kept.clone());
            eprintln!("xc: generated corpus kept at {}", corpus_path.display());
        }
        if keep {
            eprintln!("xc: bench scratch data kept at {}", kept.display());
        }
    }
    crate::archive::clear_interrupted();
    let any_skipped = sweep_results.iter().any(|result| {
        result.samples.iter().any(|sample| sample.skipped.is_some())
            || result
                .decompression_samples
                .iter()
                .any(|sample| sample.skipped.is_some())
    });
    let any_invalid = sweep_results.iter().any(|result| {
        result
            .verification
            .as_ref()
            .is_some_and(|verification| !verification.valid)
    });
    if was_interrupted {
        Ok(130)
    } else if any_invalid {
        Ok(4)
    } else if any_skipped {
        Ok(2)
    } else {
        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn comparison_fixture(
        codec: &str,
        level: i32,
        ratio: f64,
        speed: f64,
        rss: u64,
    ) -> ComparisonRow {
        ComparisonRow {
            codec: codec.to_string(),
            level,
            threads: 1,
            buf_size: 1024 * 1024,
            sink: "file".to_string(),
            source_mode: "warm".to_string(),
            metrics: ComparisonMetrics {
                ratio,
                compress_mib: speed,
                decompress_mib: speed * 2.0,
                peak_rss: rss,
            },
            status: "VALID".to_string(),
            budget_note: None,
            frontier: false,
            baseline: None,
        }
    }

    #[test]
    fn differing_round_trip_hashes_are_invalid() {
        let verification = verification_from_hashes("source".into(), "decoded".into());
        assert!(!verification.valid);
        assert_eq!(verification.status(), "INVALID");
    }

    fn sample_with_wall(milliseconds: u64) -> Sample {
        Sample {
            wall: Duration::from_millis(milliseconds),
            user: Duration::ZERO,
            sys: Duration::ZERO,
            cpu: 0.0,
            peak_rss: 0,
            archive_bytes: 0,
            checksum_crc32: None,
            ratio: 0.0,
            read_mib: 0.0,
            write_mib: 0.0,
            phases: None,
            skipped: None,
        }
    }

    #[test]
    fn bracket_drift_is_symmetric_and_voids_large_controls() {
        let first = vec![sample_with_wall(100), sample_with_wall(110)];
        let last = vec![sample_with_wall(130), sample_with_wall(140)];
        let session = finish_session(true, Some("zstd -3 -T1".to_string()), &first, &last, false);

        assert_eq!(session.control_first_median_ms, Some(105.0));
        assert_eq!(session.control_last_median_ms, Some(135.0));
        assert!((session.drift_ratio.unwrap() - 135.0 / 105.0).abs() < 1e-9);
        assert!(session.voided);
        assert!(session.json().contains("\"voided\":true"));
    }

    #[test]
    fn short_bracket_controls_record_drift_without_voiding() {
        let first = vec![sample_with_wall(10)];
        let last = vec![sample_with_wall(20)];
        let session = finish_session(true, None, &first, &last, false);

        assert_eq!(session.drift_ratio, Some(2.0));
        assert!(!session.voided);
        assert!(session.header_text().contains("valid"));
    }

    #[test]
    fn pareto_frontier_excludes_rows_beaten_on_ratio_and_speed() {
        let mut rows = vec![
            comparison_fixture("fast", 1, 2.0, 100.0, 100),
            comparison_fixture("compact", 9, 3.0, 70.0, 120),
            comparison_fixture("dominated", 3, 1.5, 60.0, 90),
        ];

        mark_pareto_frontier(&mut rows);

        assert!(rows[0].frontier);
        assert!(rows[1].frontier);
        assert!(!rows[2].frontier);
    }

    #[test]
    fn comparison_sort_uses_the_requested_metric_direction() {
        let fixtures = vec![
            comparison_fixture("a", 1, 2.0, 100.0, 300),
            comparison_fixture("b", 2, 3.0, 70.0, 100),
            comparison_fixture("c", 3, 1.5, 120.0, 200),
        ];

        let mut by_ratio = fixtures.clone();
        sort_comparison_rows(&mut by_ratio, BenchSort::Ratio);
        assert_eq!(
            by_ratio
                .iter()
                .map(|row| row.codec.as_str())
                .collect::<Vec<_>>(),
            ["b", "a", "c"]
        );

        let mut by_speed = fixtures.clone();
        sort_comparison_rows(&mut by_speed, BenchSort::Speed);
        assert_eq!(
            by_speed
                .iter()
                .map(|row| row.codec.as_str())
                .collect::<Vec<_>>(),
            ["c", "a", "b"]
        );

        let mut by_rss = fixtures;
        sort_comparison_rows(&mut by_rss, BenchSort::Rss);
        assert_eq!(
            by_rss
                .iter()
                .map(|row| row.codec.as_str())
                .collect::<Vec<_>>(),
            ["b", "c", "a"]
        );
    }

    #[test]
    fn comparison_renderer_shows_baseline_percent_deltas() {
        let mut row = comparison_fixture("zstd", 3, 2.0, 100.0, 200);
        row.baseline = Some(ComparisonMetrics {
            ratio: 1.0,
            compress_mib: 80.0,
            decompress_mib: 250.0,
            peak_rss: 250,
        });
        let rendered = render_plain_table(&[row]);

        assert!(rendered.contains("2.000 (+100.0%)"), "{rendered}");
        assert!(rendered.contains("100.0 (+25.0%)"), "{rendered}");
        assert!(rendered.contains("200.0 (-20.0%)"), "{rendered}");
    }

    #[test]
    fn non_tty_table_is_ascii_and_tty_table_uses_box_drawing() {
        let mut row = comparison_fixture("zstd", 3, 2.0, 100.0, 200);
        row.frontier = true;
        let plain = render_plain_table(&[row.clone()]);
        let unicode = render_unicode_table(&[row]);

        assert!(plain.is_ascii(), "{plain}");
        assert!(plain.contains("* = Pareto frontier"));
        assert!(unicode.contains('┌'), "{unicode}");
        assert!(unicode.contains('★'), "{unicode}");
    }

    #[test]
    fn html_report_is_self_contained_and_draws_series_and_frontier() {
        let mut rows = vec![
            comparison_fixture("zstd", 1, 2.0, 100.0, 200),
            comparison_fixture("zstd", 9, 3.0, 70.0, 240),
            comparison_fixture("xz", 6, 2.5, 60.0, 220),
        ];
        mark_pareto_frontier(&mut rows);
        let scratch = tempfile::tempdir().unwrap();
        let environment = crate::environment::Environment::capture(scratch.path());
        let corpus = crate::corpus::CorpusMetadata::external(&[], 0, 0);
        let report = render_html_report(&rows, &environment, &corpus, BenchDirection::Both);

        assert!(report.starts_with("<!doctype html>"));
        assert!(report.contains("<style>"));
        assert!(report.contains("<svg"));
        assert!(report.contains("data-series=\"zstd\""), "{report}");
        assert!(report.contains("data-series=\"xz\""), "{report}");
        assert!(report.contains("data-level=\"9\""), "{report}");
        assert!(report.contains("data-pareto-frontier=\"true\""));
        assert!(report.contains("<h2>Environment</h2>"));
        assert!(!report.contains("http://"));
        assert!(!report.contains("https://"));
        assert!(!report.contains("<script"));
        assert!(!report.contains(" src="));
    }
}

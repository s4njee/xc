use assert_cmd::Command;
use serde_json::Value;
use std::fs;
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

fn input_file() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempdir().unwrap();
    let input = dir.path().join("input.txt");
    fs::write(&input, b"repeatable benchmark input\n".repeat(256)).unwrap();
    (dir, input)
}

fn input_tree() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempdir().unwrap();
    let tree = dir.path().join("tree");
    fs::create_dir_all(tree.join("sub")).unwrap();
    fs::write(tree.join("a.txt"), b"alpha alpha alpha\n".repeat(512)).unwrap();
    fs::write(tree.join("sub/b.txt"), b"beta beta beta\n".repeat(384)).unwrap();
    (dir, tree)
}

fn run_json_records(args: &[&str]) -> (Vec<Value>, String) {
    let output = xc().args(args).assert().success().get_output().clone();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    let records = stdout
        .lines()
        .map(|line| {
            serde_json::from_str(line).unwrap_or_else(|error| {
                panic!(
                    "bench stdout contained invalid NDJSON: {error}\nline:\n{line}\nstdout:\n{stdout}\nstderr:\n{stderr}"
                )
            })
        })
        .collect();
    (records, stderr)
}

fn run_json(args: &[&str]) -> (Value, String) {
    let (records, stderr) = run_json_records(args);
    let summary = records
        .last()
        .unwrap_or_else(|| panic!("bench emitted no JSON records\nstderr:\n{stderr}"))
        .clone();
    (summary, stderr)
}

fn parse_csv_record(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut field = String::new();
    let mut chars = line.chars().peekable();
    let mut quoted = false;
    while let Some(character) = chars.next() {
        match character {
            '"' if quoted && chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => fields.push(std::mem::take(&mut field)),
            _ => field.push(character),
        }
    }
    fields.push(field);
    fields
}

#[test]
fn json_is_versioned_ndjson_with_a_header_and_one_object_per_run() {
    let (_dir, input) = input_file();
    let (records, stderr) = run_json_records(&[
        "bench",
        "--format",
        "json",
        "--reps",
        "2",
        "--warmup",
        "1",
        input.to_str().unwrap(),
    ]);

    assert_eq!(records.len(), 5, "{records:#?}");
    assert_eq!(records[0]["schema_version"], 1);
    assert_eq!(records[0]["record_type"], "header");
    assert_eq!(records[0]["reps_requested"], 2);
    assert_eq!(records[0]["warmup_requested"], 1);

    let runs = &records[1..4];
    assert!(runs.iter().all(|record| {
        record["schema_version"] == 1
            && record["record_type"] == "run"
            && record["run_id"] == records[0]["run_id"]
    }));
    assert_eq!(
        runs.iter()
            .filter(|record| record["warmup"] == true)
            .count(),
        1
    );
    assert_eq!(
        runs.iter()
            .filter(|record| record["warmup"] == false)
            .count(),
        2
    );
    assert_eq!(records[4]["record_type"], "summary");
    assert_eq!(records[4]["run_id"], records[0]["run_id"]);
    assert!(stderr.contains("rep 2/2"), "{stderr}");
}

#[test]
fn json_sweep_emits_every_config_run_as_its_own_object() {
    let (_dir, input) = input_file();
    let (records, _stderr) = run_json_records(&[
        "bench",
        "--format",
        "json",
        "--levels",
        "1,3",
        "--threads",
        "1",
        "--reps",
        "2",
        "--warmup",
        "0",
        input.to_str().unwrap(),
    ]);

    assert_eq!(records[0]["record_type"], "header");
    assert_eq!(records[0]["configs"], 2);
    let runs: Vec<_> = records
        .iter()
        .filter(|record| record["record_type"] == "run")
        .collect();
    assert_eq!(runs.len(), 4, "{records:#?}");
    assert_eq!(
        runs.iter()
            .filter(|record| record["config"] == "zstd -1 -T1")
            .count(),
        2
    );
    assert_eq!(
        runs.iter()
            .filter(|record| record["config"] == "zstd -3 -T1")
            .count(),
        2
    );
    assert_eq!(records.last().unwrap()["record_type"], "summary");
}

#[test]
fn every_json_result_embeds_the_same_complete_environment() {
    let (_dir, input) = input_file();
    let (records, _stderr) = run_json_records(&[
        "bench",
        "--format",
        "json",
        "--levels",
        "1,3",
        "--threads",
        "1",
        "--reps",
        "1",
        "--warmup",
        "0",
        input.to_str().unwrap(),
    ]);

    let environment = &records[0]["environment"];
    for key in [
        "captured_unix_ms",
        "cpu_model",
        "physical_cores",
        "logical_cores",
        "ram_bytes",
        "os_version",
        "architecture",
        "filesystem_type",
        "power_source",
        "xc_version",
        "git_sha",
        "build_profile",
        "codec_versions",
    ] {
        assert!(
            environment.get(key).is_some(),
            "missing {key}: {environment}"
        );
    }
    assert!(environment["physical_cores"].as_u64().unwrap() > 0);
    assert!(environment["logical_cores"].as_u64().unwrap() > 0);
    assert!(environment["ram_bytes"].as_u64().unwrap() > 0);
    assert!(!environment["cpu_model"].as_str().unwrap().is_empty());
    assert!(!environment["os_version"].as_str().unwrap().is_empty());
    assert!(!environment["filesystem_type"].as_str().unwrap().is_empty());
    for codec in ["zstd", "xz", "gzip", "seven_z"] {
        assert!(
            !environment["codec_versions"][codec]
                .as_str()
                .unwrap()
                .is_empty()
        );
    }
    assert!(
        records
            .iter()
            .all(|record| &record["environment"] == environment)
    );
    assert!(
        records.last().unwrap()["results"]
            .as_array()
            .unwrap()
            .iter()
            .all(|result| &result["environment"] == environment)
    );
}

#[test]
fn csv_has_a_versioned_header_and_one_row_per_run() {
    let (_dir, input) = input_file();
    let output = xc()
        .args([
            "bench",
            "--format",
            "csv",
            "--reps",
            "2",
            "--warmup",
            "1",
            input.to_str().unwrap(),
        ])
        .assert()
        .success()
        .get_output()
        .clone();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<_> = stdout.lines().collect();

    assert_eq!(lines.len(), 4, "{stdout}");
    assert!(lines[0].starts_with("schema_version,record_type,run_id,"));
    assert!(lines[1..].iter().all(|line| line.starts_with("1,run,")));
    let header = parse_csv_record(lines[0]);
    let records: Vec<_> = lines[1..]
        .iter()
        .map(|line| parse_csv_record(line))
        .collect();
    assert_eq!(
        records.iter().filter(|fields| fields[11] == "true").count(),
        1
    );
    assert!(records.iter().all(|fields| fields.len() == header.len()));
    let environment_index = header
        .iter()
        .position(|field| field == "environment")
        .unwrap();
    let corpus_index = header.iter().position(|field| field == "corpus").unwrap();
    assert!(records.iter().all(|fields| {
        serde_json::from_str::<Value>(&fields[environment_index]).is_ok()
            && serde_json::from_str::<Value>(&fields[corpus_index]).is_ok()
    }));
}

#[test]
fn output_appends_json_without_rewriting_existing_bytes() {
    let (_dir, input) = input_file();
    let output_dir = tempdir().unwrap();
    let path = output_dir.path().join("results.ndjson");
    let args = [
        "bench",
        "--format",
        "json",
        "--output",
        path.to_str().unwrap(),
        "--reps",
        "1",
        "--warmup",
        "0",
        input.to_str().unwrap(),
    ];

    let first_output = xc().args(args).assert().success().get_output().clone();
    assert!(first_output.stdout.is_empty());
    let first = fs::read(&path).unwrap();

    let second_output = xc().args(args).assert().success().get_output().clone();
    assert!(second_output.stdout.is_empty());
    let second = fs::read(&path).unwrap();
    assert!(second.starts_with(&first));

    let text = String::from_utf8(second).unwrap();
    let records: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        records
            .iter()
            .filter(|record| record["record_type"] == "header")
            .count(),
        2
    );
    assert_eq!(
        records
            .iter()
            .filter(|record| record["record_type"] == "run")
            .count(),
        2
    );
}

#[test]
fn csv_append_writes_its_column_header_only_once() {
    let (_dir, input) = input_file();
    let output_dir = tempdir().unwrap();
    let path = output_dir.path().join("results.csv");
    let args = [
        "bench",
        "--format",
        "csv",
        "--output",
        path.to_str().unwrap(),
        "--reps",
        "1",
        "--warmup",
        "0",
        input.to_str().unwrap(),
    ];

    xc().args(args).assert().success();
    xc().args(args).assert().success();

    let text = fs::read_to_string(path).unwrap();
    assert_eq!(
        text.lines()
            .filter(|line| line.starts_with("schema_version,record_type,"))
            .count(),
        1
    );
    assert_eq!(
        text.lines()
            .filter(|line| line.starts_with("1,run,"))
            .count(),
        2
    );
}

#[test]
fn comparison_table_is_ascii_off_tty_and_marks_the_pareto_frontier() {
    let (_dir, input) = input_file();
    let output = xc()
        .args([
            "bench",
            "--direction",
            "both",
            "--levels",
            "1,3",
            "--threads",
            "1",
            "--sort",
            "ratio",
            "--reps",
            "1",
            "--warmup",
            "0",
            input.to_str().unwrap(),
        ])
        .assert()
        .success()
        .get_output()
        .clone();
    let stdout = String::from_utf8(output.stdout).unwrap();

    assert!(stdout.is_ascii(), "{stdout}");
    assert!(stdout.contains("sorted by Ratio"), "{stdout}");
    for column in [
        "codec",
        "level",
        "threads",
        "ratio",
        "compress MiB/s",
        "decompress MiB/s",
        "peak RSS",
    ] {
        assert!(stdout.contains(column), "missing {column}:\n{stdout}");
    }
    assert!(stdout.contains("* = Pareto frontier"), "{stdout}");
    assert!(
        stdout.lines().any(|line| line.starts_with("* ")),
        "{stdout}"
    );
    assert!(
        stdout
            .lines()
            .filter(|line| line.contains("zstd"))
            .all(|line| {
                let columns: Vec<_> = line.split('|').map(str::trim).collect();
                columns.len() == 12 && columns[10] != "-" && columns[11] == "VALID"
            }),
        "{stdout}"
    );
}

#[test]
fn markdown_format_is_copy_paste_ready() {
    let (_dir, input) = input_file();
    let output = xc()
        .args([
            "bench",
            "--format",
            "markdown",
            "--levels",
            "1,3",
            "--threads",
            "1",
            "--reps",
            "1",
            "--warmup",
            "0",
            input.to_str().unwrap(),
        ])
        .assert()
        .success()
        .get_output()
        .clone();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<_> = stdout.lines().collect();

    assert!(
        lines[0].starts_with("| frontier | codec | level | threads |"),
        "{stdout}"
    );
    assert!(lines[1].starts_with("|---|---|---|"), "{stdout}");
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.contains("| zstd |"))
            .count(),
        2
    );
    assert!(stdout.contains("| compress MiB/s | decompress MiB/s | peak RSS |"));
}

#[test]
fn html_format_emits_a_self_contained_svg_report_with_environment() {
    let (_dir, input) = input_file();
    let output = xc()
        .args([
            "bench",
            "--format",
            "html",
            "--direction",
            "both",
            "--levels",
            "1,3",
            "--threads",
            "1",
            "--reps",
            "1",
            "--warmup",
            "0",
            input.to_str().unwrap(),
        ])
        .assert()
        .success()
        .get_output()
        .clone();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();

    assert!(stdout.starts_with("<!doctype html>"), "{stdout}");
    assert!(stdout.contains("<svg"));
    assert!(stdout.contains("data-series=\"zstd\""));
    assert_eq!(stdout.matches("data-codec=\"zstd\"").count(), 2);
    assert!(stdout.contains("data-level=\"1\""));
    assert!(stdout.contains("data-level=\"3\""));
    assert!(stdout.contains("data-pareto-frontier=\"true\""));
    assert!(stdout.contains("<h2>Environment</h2>"));
    assert!(stdout.contains("<h2>Corpus</h2>"));
    assert!(stdout.contains("File size p50"));
    assert!(stdout.contains("Sample entropy"));
    assert!(stdout.contains("Entropy sample"));
    assert!(stdout.contains("Scratch filesystem"));
    assert!(stdout.contains("xz/liblzma"));
    assert!(!stdout.contains("http://"));
    assert!(!stdout.contains("https://"));
    assert!(!stdout.contains("<script"));
    assert!(!stdout.contains(" src="));
    assert!(stderr.contains("round-trip zstd -1 -T1: VALID"));
}

#[test]
fn output_rejects_human_formats_instead_of_ignoring_the_file() {
    let (_dir, input) = input_file();
    let output_dir = tempdir().unwrap();
    let path = output_dir.path().join("ignored.md");

    xc().args([
        "bench",
        "--format",
        "markdown",
        "--output",
        path.to_str().unwrap(),
        input.to_str().unwrap(),
    ])
    .assert()
    .code(1)
    .stderr(predicates::str::contains(
        "--output requires --format json or --format csv",
    ));
    assert!(!path.exists());
}

#[test]
fn built_in_corpus_records_profile_seed_size_files_and_hash() {
    let (records, stderr) = run_json_records(&[
        "bench",
        "--format",
        "json",
        "--corpus",
        "many-small",
        "--seed",
        "42",
        "--corpus-size",
        "64k",
        "--corpus-files",
        "8",
        "--reps",
        "1",
        "--warmup",
        "0",
    ]);

    let corpus = &records[0]["corpus"];
    assert_eq!(corpus["kind"], "generated");
    assert_eq!(corpus["profile"], "many-small");
    assert_eq!(corpus["seed"], 42);
    assert_eq!(corpus["requested_bytes"], 65_536);
    assert_eq!(corpus["logical_bytes"], 65_536);
    assert_eq!(corpus["files"], 8);
    assert_eq!(corpus["sha256"].as_str().unwrap().len(), 64);
    assert_eq!(corpus["shape"]["file_count"], 8);
    assert_eq!(corpus["shape"]["logical_bytes"], 65_536);
    assert_eq!(corpus["shape"]["size_p50_bytes"], 8_192);
    assert_eq!(corpus["shape"]["size_p90_bytes"], 8_192);
    assert_eq!(corpus["shape"]["size_max_bytes"], 8_192);
    assert!(corpus["shape"]["entropy_bits_per_byte"].as_f64().unwrap() > 0.0);
    assert!(
        corpus["shape"]["entropy_sample_bytes"].as_u64().unwrap()
            <= corpus["shape"]["entropy_sample_limit_bytes"]
                .as_u64()
                .unwrap()
    );
    assert_eq!(corpus["shape"]["entropy_file_limit"], 128);
    assert!(records.iter().all(|record| &record["corpus"] == corpus));
    assert_eq!(records.last().unwrap()["input_bytes"], 65_536);
    assert!(stderr.contains("excluded from timing"), "{stderr}");
    assert!(stderr.find("setup: generating").unwrap() < stderr.find("rep 1/1").unwrap());
}

#[test]
fn external_corpus_paths_remain_supported_and_are_identified() {
    let (_dir, input) = input_file();
    let (json, _stderr) = run_json(&[
        "bench",
        "--format",
        "json",
        "--reps",
        "1",
        "--warmup",
        "0",
        input.to_str().unwrap(),
    ]);

    assert_eq!(json["corpus"]["kind"], "external");
    assert!(json["corpus"]["profile"].is_null());
    assert!(json["corpus"]["seed"].is_null());
    assert_eq!(
        json["corpus"]["sources"][0],
        input.to_string_lossy().as_ref()
    );
    let size = fs::metadata(&input).unwrap().len();
    assert_eq!(json["corpus"]["shape"]["file_count"], 1);
    assert_eq!(json["corpus"]["shape"]["logical_bytes"], size);
    assert_eq!(json["corpus"]["shape"]["size_p50_bytes"], size);
    assert_eq!(json["corpus"]["shape"]["size_p90_bytes"], size);
    assert_eq!(json["corpus"]["shape"]["size_max_bytes"], size);
    assert_eq!(json["corpus"]["shape"]["entropy_sample_bytes"], size);
}

#[test]
fn keep_corpus_preserves_generated_files_at_the_reported_path() {
    let output = xc()
        .args([
            "bench",
            "--format",
            "json",
            "--corpus",
            "many-small",
            "--corpus-size",
            "8k",
            "--corpus-files",
            "4",
            "--keep-corpus",
            "--reps",
            "1",
            "--warmup",
            "0",
        ])
        .assert()
        .success()
        .get_output()
        .clone();
    let stderr = String::from_utf8(output.stderr).unwrap();
    let prefix = "xc: generated corpus kept at ";
    let path = stderr
        .lines()
        .find_map(|line| line.strip_prefix(prefix))
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| panic!("missing kept-corpus path:\n{stderr}"));

    assert!(path.is_dir(), "{}", path.display());
    assert_eq!(
        walkdir::WalkDir::new(&path)
            .into_iter()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().is_file())
            .count(),
        4
    );
    let scratch = path.parent().unwrap().to_path_buf();
    assert!(scratch.starts_with(std::env::temp_dir()));
    fs::remove_dir_all(scratch).unwrap();
}

#[test]
fn large_compressible_profiles_have_meaningful_ratios() {
    let mut ratios = std::collections::HashMap::new();
    for profile in ["few-large", "mixed", "incompressible"] {
        let (json, _stderr) = run_json(&[
            "bench",
            "--format",
            "json",
            "--corpus",
            profile,
            "--seed",
            "7",
            "--corpus-size",
            "256k",
            "--corpus-files",
            "8",
            "--reps",
            "1",
            "--warmup",
            "0",
        ]);
        ratios.insert(profile, json["ratio"].as_f64().unwrap());
    }

    assert!(ratios["few-large"] > 2.0, "{ratios:?}");
    assert!(ratios["mixed"] > 1.5, "{ratios:?}");
    assert!(ratios["incompressible"] < 1.1, "{ratios:?}");
}

#[test]
fn corpus_and_external_sources_are_mutually_exclusive() {
    let (_dir, input) = input_file();
    xc().args(["bench", "--corpus", "many-small", input.to_str().unwrap()])
        .assert()
        .code(1)
        .stderr(predicates::str::contains("cannot be used with"));
}

#[test]
fn repetitions_use_median_and_label_warmups() {
    let (_dir, input) = input_file();
    let input = input.to_str().unwrap();
    let (json, stderr) = run_json(&[
        "bench", "--json", "--stats", "--reps", "3", "--warmup", "2", input,
    ]);

    assert_eq!(json["reps_requested"], 3);
    assert_eq!(json["reps_actual"], 3);
    assert_eq!(json["warmup"], 2);

    let samples = json["samples"].as_array().unwrap();
    assert_eq!(samples.len(), 5);
    assert_eq!(
        samples
            .iter()
            .filter(|sample| sample["warmup"] == false)
            .count(),
        3
    );
    assert_eq!(
        samples
            .iter()
            .filter(|sample| sample["warmup"] == true)
            .count(),
        2
    );

    let wall = &json["wall"];
    let min = wall["min_ms"].as_f64().unwrap();
    let median = wall["median_ms"].as_f64().unwrap();
    let max = wall["max_ms"].as_f64().unwrap();
    let spread = wall["spread_ms"].as_f64().unwrap();
    assert!(min <= median && median <= max, "{wall}");
    assert!((spread - (max - min)).abs() < 0.002, "{wall}");
    assert_eq!(json["wall_ms"], wall["median_ms"]);

    assert!(stderr.contains("warmup 1/2:"), "{stderr}");
    assert!(stderr.contains("summary: wall median"), "{stderr}");
    assert!(stderr.contains("reps 3/3"), "{stderr}");
}

#[test]
fn time_budget_truncation_is_machine_and_human_visible() {
    let (_dir, input) = input_file();
    let input = input.to_str().unwrap();
    let (json, stderr) = run_json(&[
        "bench",
        "--json",
        "--reps",
        "9",
        "--warmup",
        "0",
        "--time-budget",
        "0ms",
        input,
    ]);

    assert_eq!(json["reps_requested"], 9);
    assert_eq!(json["reps_actual"], 0);
    assert_eq!(json["time_budget"], "0ms");
    assert_eq!(json["budget_truncated"], true);
    assert!(json["samples"].as_array().unwrap().is_empty());
    assert!(stderr.contains("budget 0ms"), "{stderr}");
    assert!(stderr.contains("truncated reps from 9 to 0"), "{stderr}");
}

#[test]
fn sweep_builds_the_cross_product_and_interleaves_reps() {
    let (_dir, input) = input_file();
    let input = input.to_str().unwrap();
    let (json, stderr) = run_json(&[
        "bench",
        "--json",
        "--levels",
        "1..3:2",
        "--threads",
        "1,0",
        "--codecs",
        "zstd,xz",
        "--reps",
        "2",
        "--warmup",
        "0",
        input,
    ]);

    let results = json["results"].as_array().unwrap();
    assert_eq!(results.len(), 8);
    assert!(json["skipped"].as_array().unwrap().is_empty());
    let configs: Vec<_> = results
        .iter()
        .map(|result| result["config"].as_str().unwrap())
        .collect();
    assert_eq!(
        configs,
        [
            "zstd -1 -T1",
            "zstd -1 -T0",
            "zstd -3 -T1",
            "zstd -3 -T0",
            "xz -1 -T1",
            "xz -1 -T0",
            "xz -3 -T1",
            "xz -3 -T0",
        ]
    );
    assert!(results.iter().all(|result| result["reps_actual"] == 2));

    let last_first_rep = stderr.rfind("rep 1/2 ").unwrap();
    let first_second_rep = stderr.find("rep 2/2 ").unwrap();
    assert!(last_first_rep < first_second_rep, "{stderr}");
    assert!(stderr.contains("= 8 configs (0 skipped)"), "{stderr}");
    assert!(stderr.contains("= 16 runs"), "{stderr}");
    assert!(stderr.contains("estimated duration"), "{stderr}");
}

#[test]
fn sweep_reports_invalid_combinations_instead_of_clamping_them() {
    let (_dir, input) = input_file();
    let input = input.to_str().unwrap();
    let (json, stderr) = run_json(&[
        "bench",
        "--json",
        "--levels",
        "3,20",
        "--threads",
        "1,2",
        "--codecs",
        "zstd,gzip",
        "--reps",
        "1",
        "--warmup",
        "0",
        input,
    ]);

    let results = json["results"].as_array().unwrap();
    assert_eq!(results.len(), 3, "{json}");
    assert!(results.iter().all(|result| result["level"] == 3));

    let skipped = json["skipped"].as_array().unwrap();
    assert_eq!(skipped.len(), 5, "{json}");
    let reasons: Vec<_> = skipped
        .iter()
        .map(|entry| entry["reason"].as_str().unwrap())
        .collect();
    assert!(
        reasons
            .iter()
            .any(|reason| reason.contains("requires --ultra")),
        "{reasons:?}"
    );
    assert!(
        reasons
            .iter()
            .any(|reason| reason.contains("single-threaded")),
        "{reasons:?}"
    );
    assert!(
        reasons
            .iter()
            .any(|reason| reason.contains("outside 1..=9")),
        "{reasons:?}"
    );
    assert!(stderr.contains("= 3 configs (5 skipped)"), "{stderr}");
    assert!(stderr.find("skip:").unwrap() < stderr.find("rep 1/1").unwrap());
}

#[test]
fn buffer_sizes_are_swept_and_recorded_per_result() {
    let (_dir, input) = input_file();
    let input = input.to_str().unwrap();
    let (json, _stderr) = run_json(&[
        "bench",
        "--json",
        "--buf-sizes",
        "64k,256k,1M",
        "--reps",
        "1",
        "--warmup",
        "0",
        input,
    ]);

    let results = json["results"].as_array().unwrap();
    let sizes: Vec<_> = results
        .iter()
        .map(|result| result["buf_size"].as_u64().unwrap())
        .collect();
    assert_eq!(sizes, [65_536, 262_144, 1_048_576]);
    assert!(
        results
            .iter()
            .all(|result| result["config"].as_str().unwrap().contains("buf"))
    );
}

#[test]
fn null_sink_matches_file_size_and_records_a_checksum() {
    let (_dir, tree) = input_tree();
    let tree = tree.to_str().unwrap();

    for codec in ["--zstd", "--gzip", "--xz", "--7z", "--tar"] {
        let (file, _) = run_json(&[
            "bench", "--json", "--reps", "1", "--warmup", "0", codec, tree,
        ]);
        let (null, _) = run_json(&[
            "bench", "--json", "--reps", "1", "--warmup", "0", "--sink", "null", codec, tree,
        ]);

        assert_eq!(file["archive_bytes"], null["archive_bytes"], "{codec}");
        assert_eq!(null["sink"], "null");
        assert!(null["output_checksum_crc32"].as_u64().is_some(), "{null}");
        assert!(
            null["samples"][0]["output_checksum_crc32"]
                .as_u64()
                .is_some(),
            "{null}"
        );
    }
}

#[test]
fn source_modes_encode_the_same_corpus_bytes() {
    let (_dir, tree) = input_tree();
    let tree = tree.to_str().unwrap();
    let mut observed = Vec::new();

    for mode in ["cold", "warm", "memory"] {
        let (json, _) = run_json(&[
            "bench",
            "--json",
            "--reps",
            "1",
            "--warmup",
            "0",
            "--sink",
            "null",
            "--source-mode",
            mode,
            tree,
        ]);
        assert_eq!(json["source_mode"], mode);
        observed.push((
            json["archive_bytes"].as_u64().unwrap(),
            json["output_checksum_crc32"].as_u64().unwrap(),
        ));
    }

    assert!(
        observed.windows(2).all(|pair| pair[0] == pair[1]),
        "{observed:?}"
    );
}

#[test]
fn memory_source_refuses_a_corpus_above_the_limit() {
    let dir = tempdir().unwrap();
    let input = dir.path().join("too-large.bin");
    let file = fs::File::create(&input).unwrap();
    file.set_len(513 * 1024 * 1024).unwrap();

    xc().args([
        "bench",
        "--json",
        "--source-mode",
        "memory",
        "--reps",
        "1",
        "--warmup",
        "0",
        input.to_str().unwrap(),
    ])
    .assert()
    .code(1)
    .stderr(predicates::str::contains("exceeds limit"))
    .stderr(predicates::str::contains("refusing to preload into RAM"));
}

#[test]
fn decompression_reuses_one_artifact_for_all_repetitions() {
    let (_dir, tree) = input_tree();
    let tree = tree.to_str().unwrap();
    let (json, stderr) = run_json(&[
        "bench",
        "--json",
        "--direction",
        "decompress",
        "--reps",
        "3",
        "--warmup",
        "2",
        tree,
    ]);

    assert_eq!(json["direction"], "decompress");
    assert_eq!(json["reps_actual"], 3);
    let samples = json["samples"].as_array().unwrap();
    assert_eq!(samples.len(), 5);
    let archive_sizes: Vec<_> = samples
        .iter()
        .map(|sample| sample["archive_bytes"].as_u64().unwrap())
        .collect();
    assert!(
        archive_sizes.windows(2).all(|pair| pair[0] == pair[1]),
        "{archive_sizes:?}"
    );
    assert!(stderr.contains("warmup 1/2"), "{stderr}");
    assert!(
        stderr.contains("one reusable decompression artifact"),
        "{stderr}"
    );
    assert!(!stderr.contains("round-trip:"), "{stderr}");
}

#[test]
fn both_reports_separate_decompression_stats_and_valid_hashes() {
    let (_dir, tree) = input_tree();
    let tree = tree.to_str().unwrap();
    let (json, stderr) = run_json(&[
        "bench",
        "--json",
        "--direction",
        "both",
        "--reps",
        "2",
        "--warmup",
        "1",
        tree,
    ]);

    assert_eq!(json["direction"], "both");
    assert_eq!(json["reps_actual"], 2);
    assert_eq!(json["decompression"]["reps_actual"], 2);
    assert!(json["decompression"]["wall"]["median_ms"].as_f64().unwrap() > 0.0);
    assert_eq!(json["roundtrip"]["status"], "VALID");
    assert_eq!(
        json["roundtrip"]["source_sha256"],
        json["roundtrip"]["decoded_sha256"]
    );
    assert!(stderr.contains("round-trip: VALID"), "{stderr}");
    assert!(stderr.contains("decompress rep 2/2"), "{stderr}");
}

#[test]
fn mixed_codec_both_sweep_keeps_one_artifact_per_config() {
    let (_dir, tree) = input_tree();
    let tree = tree.to_str().unwrap();
    let (json, _stderr) = run_json(&[
        "bench",
        "--json",
        "--direction",
        "both",
        "--codecs",
        "zstd,xz",
        "--levels",
        "3",
        "--threads",
        "1",
        "--reps",
        "1",
        "--warmup",
        "0",
        tree,
    ]);

    let results = json["results"].as_array().unwrap();
    assert_eq!(results.len(), 2);
    assert!(results.iter().all(|result| {
        result["decompression"]["reps_actual"] == 1 && result["roundtrip"]["status"] == "VALID"
    }));
}

#[test]
fn null_sink_is_rejected_when_decompression_needs_an_artifact() {
    let (_dir, input) = input_file();
    xc().args([
        "bench",
        "--direction",
        "both",
        "--sink",
        "null",
        input.to_str().unwrap(),
    ])
    .assert()
    .code(1)
    .stderr(predicates::str::contains(
        "decompression needs a reusable artifact",
    ));
}

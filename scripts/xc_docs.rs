use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub name: String,
    pub label: String,
    pub command: String,
    pub description: String,
    pub completion: String,
    pub completion_word: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OptionHelp {
    pub flag: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpSource {
    pub title: String,
    pub summary: String,
    pub safe_defaults: String,
    pub advanced: String,
    pub ssh: String,
    pub jobs: Vec<Job>,
    pub options: Vec<OptionHelp>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artifact {
    pub path: &'static str,
    pub contents: String,
}

pub fn render(source: &str) -> Result<Vec<Artifact>, String> {
    let parsed = parse(source)?;
    // The first five jobs are the core pedagogy (U17) and stay fixed and
    // ordered. Further entries are extra commands (U11's `cat`): taught
    // separately, but just as typable in completions.
    let expected = ["pack", "list", "check", "unpack", "member"];
    if parsed.jobs.len() < 5 {
        return Err(format!(
            "help source must define the five core jobs, found {}",
            parsed.jobs.len()
        ));
    }
    for (job, expected_name) in parsed.jobs.iter().take(5).zip(expected) {
        if job.name != expected_name {
            return Err(format!(
                "core jobs must be ordered as pack, list, check, unpack, member; found '{}' where '{expected_name}' was expected",
                job.name
            ));
        }
    }

    Ok(vec![
        Artifact {
            path: "xc-help.txt",
            contents: render_text(&parsed),
        },
        Artifact {
            path: "xc-help.md",
            contents: render_markdown(&parsed),
        },
        Artifact {
            path: "xc.1",
            contents: render_man(&parsed),
        },
        Artifact {
            path: "xc.bash",
            contents: render_bash(&parsed),
        },
        Artifact {
            path: "_xc",
            contents: render_zsh(&parsed),
        },
        Artifact {
            path: "xc.fish",
            contents: render_fish(&parsed),
        },
    ])
}

pub fn write_to(root: &Path, source: &str) -> Result<Vec<PathBuf>, String> {
    let artifacts = render(source)?;
    fs::create_dir_all(root).map_err(|error| format!("create {}: {error}", root.display()))?;
    let mut written = Vec::with_capacity(artifacts.len());
    for artifact in artifacts {
        let path = root.join(artifact.path);
        fs::write(&path, artifact.contents)
            .map_err(|error| format!("write {}: {error}", path.display()))?;
        written.push(path);
    }
    Ok(written)
}

#[allow(dead_code)]
pub fn check_dir(root: &Path, source: &str) -> Result<(), String> {
    for artifact in render(source)? {
        let path = root.join(artifact.path);
        let actual = fs::read_to_string(&path)
            .map_err(|error| format!("read {}: {error}", path.display()))?;
        if actual != artifact.contents {
            return Err(format!(
                "{} is out of date; run `cargo run --bin xc-docs -- --write`",
                path.display()
            ));
        }
    }
    Ok(())
}

fn parse(source: &str) -> Result<HelpSource, String> {
    let mut section = String::new();
    let mut fields = BTreeMap::<String, String>::new();
    let mut jobs = Vec::new();
    let mut options = Vec::new();

    let finish = |section: &str,
                  fields: &mut BTreeMap<String, String>,
                  jobs: &mut Vec<Job>,
                  options: &mut Vec<OptionHelp>|
     -> Result<(), String> {
        if section == "job" {
            jobs.push(Job {
                name: required(fields, "name")?,
                label: required(fields, "label")?,
                command: required(fields, "command")?,
                description: required(fields, "description")?,
                completion: required(fields, "completion")?,
                completion_word: required(fields, "completion_word")?,
            });
        } else if section == "option" {
            options.push(OptionHelp {
                flag: required(fields, "flag")?,
                description: required(fields, "description")?,
            });
        }
        fields.clear();
        Ok(())
    };

    for (line_number, raw_line) in source.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line == "[meta]" || line == "[[job]]" || line == "[[option]]" {
            finish(&section, &mut fields, &mut jobs, &mut options)
                .map_err(|error| format!("line {}: {error}", line_number + 1))?;
            section = match line {
                "[meta]" => "meta",
                "[[job]]" => "job",
                "[[option]]" => "option",
                _ => unreachable!(),
            }
            .to_string();
            continue;
        }
        let (key, value) = line.split_once('=').ok_or_else(|| {
            format!(
                "line {}: expected a section or key = \"value\"",
                line_number + 1
            )
        })?;
        if section.is_empty() {
            return Err(format!("line {}: key outside a section", line_number + 1));
        }
        let key = key.trim();
        if key.is_empty() {
            return Err(format!("line {}: empty key", line_number + 1));
        }
        fields.insert(
            key.to_string(),
            parse_string(value.trim())
                .map_err(|error| format!("line {}: {key}: {error}", line_number + 1))?,
        );
    }
    finish(&section, &mut fields, &mut jobs, &mut options)?;

    if section != "option" && section != "job" && section != "meta" {
        return Err("help source is missing [meta]".to_string());
    }
    // The final section is not necessarily meta, so parse meta separately in
    // a small second pass. This keeps the format intentionally tiny while
    // preserving source order for jobs and options.
    let meta = parse_meta(source)?;
    Ok(HelpSource {
        title: required(&meta, "title")?,
        summary: required(&meta, "summary")?,
        safe_defaults: required(&meta, "safe_defaults")?,
        advanced: required(&meta, "advanced")?,
        ssh: required(&meta, "ssh")?,
        jobs,
        options,
    })
}

fn parse_meta(source: &str) -> Result<BTreeMap<String, String>, String> {
    let mut in_meta = false;
    let mut fields = BTreeMap::new();
    for (line_number, raw_line) in source.lines().enumerate() {
        let line = raw_line.trim();
        if line == "[meta]" {
            in_meta = true;
            continue;
        }
        if line.starts_with('[') {
            in_meta = false;
            continue;
        }
        if in_meta && !line.is_empty() && !line.starts_with('#') {
            let (key, value) = line
                .split_once('=')
                .ok_or_else(|| format!("line {}: malformed metadata", line_number + 1))?;
            fields.insert(
                key.trim().to_string(),
                parse_string(value.trim())
                    .map_err(|error| format!("line {}: {error}", line_number + 1))?,
            );
        }
    }
    Ok(fields)
}

fn required(fields: &BTreeMap<String, String>, key: &str) -> Result<String, String> {
    fields
        .get(key)
        .cloned()
        .ok_or_else(|| format!("missing {key}"))
}

fn parse_string(value: &str) -> Result<String, String> {
    if value.len() < 2 || !value.starts_with('"') || !value.ends_with('"') {
        return Err("values must be double-quoted".to_string());
    }
    let body = &value[1..value.len() - 1];
    let mut result = String::new();
    let mut escaped = false;
    for character in body.chars() {
        if escaped {
            match character {
                'n' => result.push('\n'),
                'r' => result.push('\r'),
                't' => result.push('\t'),
                '"' => result.push('"'),
                '\\' => result.push('\\'),
                other => return Err(format!("unsupported escape \\{other}")),
            }
            escaped = false;
        } else if character == '\\' {
            escaped = true;
        } else {
            result.push(character);
        }
    }
    if escaped {
        return Err("trailing escape".to_string());
    }
    Ok(result)
}

fn render_text(source: &HelpSource) -> String {
    let mut out = format!("{}\n\n{}\n\nCore jobs:\n", source.title, source.summary);
    for job in source.jobs.iter().take(5) {
        writeln!(out, "  {:<42} {}", job.command, job.label).unwrap();
    }
    if source.jobs.len() > 5 {
        out.push_str("\nMore commands:\n");
        for job in source.jobs.iter().skip(5) {
            writeln!(out, "  {:<42} {}", job.command, job.label).unwrap();
        }
    }
    writeln!(out, "\nSafe defaults: {}", source.safe_defaults).unwrap();
    writeln!(out, "\nExamples and profiles: `xc help examples`.").unwrap();
    // U17: the job page is also the first-run page, so it points at the two
    // deeper help levels. One line, so the page stays within 24 lines.
    writeln!(
        out,
        "\nMore help: `xc help --all` for every flag, `xc help <job>` for one command."
    )
    .unwrap();
    writeln!(out, "\nSend over SSH:\n  {}", source.ssh).unwrap();
    writeln!(out, "\nAdvanced: {}", source.advanced).unwrap();
    out
}

fn render_markdown(source: &HelpSource) -> String {
    let mut out = format!(
        "# {}\n\n{}\n\n## Five core jobs\n\n",
        source.title, source.summary
    );
    for (index, job) in source.jobs.iter().take(5).enumerate() {
        writeln!(
            out,
            "### {}. {}\n\n```bash\n{}\n```\n\n{}\n",
            index + 1,
            job.label,
            job.command,
            job.description
        )
        .unwrap();
    }
    if source.jobs.len() > 5 {
        writeln!(out, "## More commands\n").unwrap();
        for job in source.jobs.iter().skip(5) {
            writeln!(
                out,
                "### {}\n\n```bash\n{}\n```\n\n{}\n",
                job.label, job.command, job.description
            )
            .unwrap();
        }
    }
    writeln!(out, "## Safe defaults\n\n{}\n", source.safe_defaults).unwrap();
    writeln!(out, "## Send over SSH\n\n```bash\n{}\n```\n", source.ssh).unwrap();
    writeln!(out, "## Advanced controls\n\n{}\n", source.advanced).unwrap();
    out.push_str("| Option | Description |\n|---|---|\n");
    for option in &source.options {
        writeln!(out, "| `{}` | {} |", option.flag, option.description).unwrap();
    }
    out
}

fn render_man(source: &HelpSource) -> String {
    let mut out = String::from(".TH XC 1 \"2026-08-30\" \"xc\" \"xc manual\"\n");
    writeln!(out, ".SH NAME\nxc \\- safe archive jobs").unwrap();
    writeln!(out, ".SH DESCRIPTION\n{}", roff(&source.summary)).unwrap();
    out.push_str(".SH CORE JOBS\n");
    for job in source.jobs.iter().take(5) {
        writeln!(
            out,
            ".TP\n.B {}\n{}",
            roff(&job.command),
            roff(&job.description)
        )
        .unwrap();
    }
    if source.jobs.len() > 5 {
        out.push_str(".SH MORE COMMANDS\n");
        for job in source.jobs.iter().skip(5) {
            writeln!(
                out,
                ".TP\n.B {}\n{}",
                roff(&job.command),
                roff(&job.description)
            )
            .unwrap();
        }
    }
    writeln!(out, ".SH SAFE DEFAULTS\n{}", roff(&source.safe_defaults)).unwrap();
    writeln!(out, ".SH SSH\n.B {}", roff(&source.ssh)).unwrap();
    writeln!(out, ".SH ADVANCED CONTROLS\n{}", roff(&source.advanced)).unwrap();
    for option in &source.options {
        writeln!(
            out,
            ".TP\n.B {}\n{}",
            roff(&option.flag),
            roff(&option.description)
        )
        .unwrap();
    }
    out
}

fn render_bash(source: &HelpSource) -> String {
    let names = source
        .jobs
        .iter()
        .map(|job| job.completion_word.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let mut out = String::from("# Generated from docs/help-source.toml; do not edit.\n");
    out.push_str("_xc() {\n  local cur=\"${COMP_WORDS[COMP_CWORD]}\"\n");
    writeln!(out, "  local jobs=\"{}\"", names).unwrap();
    out.push_str("  COMPREPLY=( $(compgen -W \"$jobs\" -- \"$cur\") )\n}\ncomplete -F _xc xc\n\n");
    out.push_str("# Job descriptions (used by completion front ends and package tooling):\n");
    for job in &source.jobs {
        writeln!(out, "#   {}: {}", job.name, job.completion).unwrap();
    }
    out
}

fn render_zsh(source: &HelpSource) -> String {
    let mut out = String::from(
        "#compdef xc\n# Generated from docs/help-source.toml; do not edit.\n\n_xc() {\n  _arguments '1:job:->job'\n  case $state in\n    job)\n      _describe 'job' \\\n",
    );
    for (index, job) in source.jobs.iter().enumerate() {
        let continuation = if index + 1 == source.jobs.len() {
            ""
        } else {
            r#"\"#
        };
        writeln!(
            out,
            "        '{}:{}' {}",
            job.completion_word, job.completion, continuation
        )
        .unwrap();
    }
    out.push_str("      ;;\n  esac\n}\n_xc\n");
    out
}

fn render_fish(source: &HelpSource) -> String {
    let mut out = String::from("# Generated from docs/help-source.toml; do not edit.\n");
    out.push_str("complete -c xc -f -n '__fish_use_subcommand' \\\n");
    for (index, job) in source.jobs.iter().enumerate() {
        let continuation = if index + 1 == source.jobs.len() {
            ""
        } else {
            r#"\"#
        };
        writeln!(
            out,
            "  -a {} -d '{}' {}",
            job.completion_word,
            fish_quote(&job.completion),
            continuation
        )
        .unwrap();
    }
    out
}

fn roff(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '\\' => out.push_str(r#"\e"#),
            '-' => out.push_str(r#"\-"#),
            other => out.push(other),
        }
    }
    out
}

fn fish_quote(value: &str) -> String {
    value.replace('\'', "’")
}

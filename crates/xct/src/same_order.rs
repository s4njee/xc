//! The ordered-name reader retains one operand and only advances its input
//! after that operand was matched and a different archive name is reached.
use super::{Action, Operand, Options, Pattern, Spec, file_list, names, usage};
use anyhow::Result;
use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use xc_core::entry::Entry;

#[derive(Clone)]
pub(super) enum Step {
    Name(OsString),
    Option(&'static Spec, Option<OsString>),
}

pub(super) fn positional(spec: &Spec) -> bool {
    matches!(
        spec.key,
        "directory"
            | "files-from"
            | "no-recursion"
            | "recursion"
            | "null"
            | "no-null"
            | "verbatim-files-from"
            | "no-verbatim-files-from"
            | "unquote"
            | "no-unquote"
            | "anchored"
            | "no-anchored"
            | "ignore-case"
            | "no-ignore-case"
            | "wildcards"
            | "no-wildcards"
            | "wildcards-match-slash"
            | "no-wildcards-match-slash"
    )
}

pub(super) fn resolve(options: &mut Options, action: Action) -> Result<()> {
    let Some(in_env) = options.same_order_in_env else {
        return Ok(());
    };
    let read = matches!(action, Action::List | Action::Extract | Action::Compare);
    if !read {
        if in_env {
            options.same_order_in_env = None;
        } else {
            let action_option = match action {
                Action::Create => "-c",
                Action::Append => "-r",
                Action::Update => "-u",
                Action::Delete => "-D",
                Action::Concatenate => "-A",
                Action::TestLabel => "--test-label",
                _ => unreachable!(),
            };
            return Err(usage(
                2,
                format!("'--same-order' cannot be used with '{action_option}'"),
            ));
        }
    }
    if options.same_order_in_env.is_some()
        && matches!(
            options.incremental,
            Some(super::incremental::Mode::Listed(_))
        )
    {
        if in_env == options.listed_incremental_in_env {
            return Err(usage(
                2,
                "'--preserve-order' cannot be used with '--listed-incremental'",
            ));
        }
        if in_env {
            options.same_order_in_env = None;
        } else {
            options.incremental = None;
        }
    }
    Ok(())
}

enum Frame {
    Steps(VecDeque<Step>),
    File(file_list::Records),
}

struct Cursor {
    frames: Vec<Frame>,
    state: Options,
}

impl Cursor {
    fn new(steps: Vec<Step>, options: &Options, archive_stdin: bool) -> Self {
        Self {
            frames: vec![Frame::Steps(steps.into())],
            state: Options {
                stdin_user: if archive_stdin {
                    Some("-f")
                } else {
                    options.stdin_user
                },
                warnings: options.warnings,
                ..Options::default()
            },
        }
    }

    fn open(&mut self, path: PathBuf, origin: &str) -> Result<()> {
        if let Some(records) = file_list::Records::open(&mut self.state, path, origin, false)? {
            self.frames.push(Frame::File(records));
        }
        Ok(())
    }

    fn next_operand(&mut self) -> Result<Option<Operand>> {
        while let Some(frame) = self.frames.last_mut() {
            match frame {
                Frame::Steps(steps) => match steps.pop_front() {
                    Some(Step::Name(name)) => self.state.operand(name.as_bytes(), false),
                    Some(Step::Option(spec, value)) => {
                        if spec.short == Some('T') {
                            let path = value.unwrap().into();
                            let origin = self.frames.iter().rev().find_map(|frame| match frame {
                                Frame::File(file) => Some(file.path.display().to_string()),
                                Frame::Steps(_) => None,
                            });
                            self.open(path, origin.as_deref().unwrap_or("command line"))?;
                        } else {
                            self.state.apply_option(spec, spec.key, value)?;
                        }
                    }
                    None => {
                        self.frames.pop();
                    }
                },
                Frame::File(file) => {
                    let Some(record) = file.next(&mut self.state, false)? else {
                        self.frames.pop();
                        continue;
                    };
                    if record.is_empty() {
                        continue;
                    }
                    let record = file_list::name(&record, file.literal, self.state.unquote);
                    let option = record.trim_ascii_start();
                    if !file.literal && option.starts_with(b"-") {
                        let mut steps = VecDeque::new();
                        if !file_list::directive(option, |spec, value| {
                            steps.push_back(Step::Option(spec, value));
                            Ok(())
                        })? {
                            file_list::notice(
                                &mut self.state,
                                file_list::Notice::Unrecognized(file.path.clone(), file.line),
                                false,
                            );
                        }
                        self.frames.push(Frame::Steps(steps));
                    } else {
                        self.state.operand(&record, true);
                    }
                }
            }
            if let Some(operand) = self.state.members.pop() {
                return Ok(Some(operand));
            }
        }
        Ok(None)
    }
}

struct Current {
    operand: Operand,
    pattern: Pattern,
    count: usize,
}

impl Current {
    fn new(operand: Operand) -> Result<Self> {
        let pattern = Pattern::operand(
            &operand.name,
            operand.matching.resolve(false, operand.recursive),
        )?;
        Ok(Self {
            operand,
            pattern,
            count: 0,
        })
    }

    fn descendant(&self, path: &Path) -> bool {
        names::member_bytes(path).get(names::member_bytes(&self.operand.name).len()) == Some(&b'/')
    }
}

pub(super) struct Ordered<'a> {
    options: &'a Options,
    cursor: Option<Cursor>,
    queued: std::slice::Iter<'a, Operand>,
    current: Option<Current>,
    exhausted: bool,
}

impl<'a> Ordered<'a> {
    pub fn new(options: &'a Options, archive_stdin: bool) -> Result<Self> {
        let cursor = options
            .ordered_names
            .clone()
            .map(|steps| Cursor::new(steps, options, archive_stdin));
        let mut ordered = Self {
            options,
            cursor,
            queued: options.members.iter(),
            current: None,
            exhausted: false,
        };
        let first = ordered.next_operand()?.or_else(|| {
            options.starting.as_ref().map(|name| Operand {
                name: name.clone(),
                directory: PathBuf::from("."),
                recursive: options.recursive,
                matching: options.matching,
                exclusions: options.exclusion_scope(),
            })
        });
        ordered.current = first.map(Current::new).transpose()?;
        Ok(ordered)
    }

    fn next_operand(&mut self) -> Result<Option<Operand>> {
        let mut next = if let Some(cursor) = &mut self.cursor {
            cursor.next_operand()?
        } else {
            self.queued.next().cloned()
        };
        if let Some(operand) = &mut next {
            let name = names::member_bytes(&operand.name);
            if name.len() != operand.name.as_os_str().len() {
                operand.name = PathBuf::from(OsStr::from_bytes(name));
            }
        }
        self.exhausted = next.is_none();
        Ok(next)
    }

    pub fn select(&mut self, path: &Path) -> Result<Option<&Path>> {
        // GNU reconsiders the same archive header after advancing the cursor.
        while let Some(current) = self.current.as_mut() {
            if current.operand.name.as_os_str().is_empty() {
                break;
            }
            if current.pattern.matches_path(path) {
                if current.count == 0 || !current.operand.recursive || !current.descendant(path) {
                    current.count = current.count.saturating_add(1);
                }
                let selected =
                    self.options.occurrence == 0 || current.count == self.options.occurrence;
                if !selected {
                    return Ok(None);
                }
                break;
            }
            if current.count == 0 || self.exhausted {
                return Ok(None);
            }
            if let Some(next) = self.next_operand()? {
                self.current = Some(Current::new(next)?);
            }
        }
        if self.cursor.as_ref().is_some_and(|c| c.state.excluded(path)) {
            return Ok(None);
        }
        let directory = self.current.as_ref().map_or_else(
            || {
                self.cursor
                    .as_ref()
                    .map_or(&self.options.directory, |c| &c.state.directory)
            },
            |c| &c.operand.directory,
        );
        Ok(Some(directory))
    }

    pub fn occurrence_complete_at(&self, entry: &Entry) -> bool {
        self.options.occurrence != 0
            && !entry.path.as_os_str().as_bytes().ends_with(b"/")
            && self.current.as_ref().is_none_or(|c| {
                c.operand.name.as_os_str().is_empty()
                    || (c.count >= self.options.occurrence && !c.descendant(&entry.path))
            })
    }

    pub fn report_missing(&mut self, err: &mut dyn Write) -> Result<bool> {
        let mut errors = false;
        if let Some(current) = self
            .current
            .as_ref()
            .filter(|c| !c.operand.name.as_os_str().is_empty())
        {
            errors |= self.report_missing_operand(
                err,
                &current.operand,
                current.count,
                self.options.occurrence.max(1),
            )?;
        }
        while !self.exhausted {
            if let Some(pending) = self.next_operand()? {
                errors |= self.report_missing_operand(err, &pending, 0, 1)?;
            }
        }
        Ok(errors
            || self
                .cursor
                .as_ref()
                .is_some_and(|c| c.state.file_list_errors))
    }

    fn report_missing_operand(
        &self,
        err: &mut dyn Write,
        operand: &Operand,
        count: usize,
        minimum: usize,
    ) -> io::Result<bool> {
        let implicit_wildcards = self
            .cursor
            .as_ref()
            .map_or(operand.matching, |cursor| cursor.state.matching)
            .wildcards
            .is_none();
        if count < minimum && implicit_wildcards {
            let mut bytes = operand.name.as_os_str().as_bytes().iter().copied();
            while let Some(byte) = bytes.next() {
                match byte {
                    b'\\' => {
                        bytes.next();
                    }
                    b'[' | b'*' | b'?' => {
                        writeln!(err, "xct: Pattern matching characters used in file names")?;
                        writeln!(
                            err,
                            "xct: Use --wildcards to enable pattern matching, or --no-wildcards to suppress this warning"
                        )?;
                        break;
                    }
                    _ => {}
                }
            }
        }
        self.options
            .report_missing_operand(err, operand, count, minimum)
    }
}

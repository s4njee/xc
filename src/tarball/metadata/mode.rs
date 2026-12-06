use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;

const ALL: u32 = 0o7777;
const SET_ID: u32 = 0o6000;
const STICKY: u32 = 0o1000;
const EXECUTE: u32 = 0o111;

#[derive(Clone, Copy)]
enum Operation {
    Assign,
    Add,
    Remove,
}

#[derive(Clone, Copy)]
enum Rights {
    Bits { value: u32, conditional_exec: bool },
    Copy(u32),
}

struct Change {
    operation: Operation,
    // None means the clause omitted its classes, so the umask is used.
    classes: Option<u32>,
    rights: Rights,
    specified: u32,
}

pub struct Mode {
    changes: Vec<Change>,
    umask: u32,
}

impl Mode {
    pub fn parse(input: &OsStr) -> Option<Self> {
        let mut input = input.as_bytes();
        let mut changes = Vec::new();
        if input.first().is_some_and(u8::is_ascii_digit) {
            let digits = input.len();
            let value = parse_octal(&mut input)?;
            if !input.is_empty() {
                return None;
            }
            changes.push(Change {
                operation: Operation::Assign,
                classes: Some(ALL),
                rights: Rights::Bits {
                    value,
                    conditional_exec: false,
                },
                // Bare 0755 preserves directory set-ID bits, while 00755
                // explicitly clears them. A bare set-ID bit can still be set.
                specified: if digits >= 5 { ALL } else { value | 0o1777 },
            });
        } else {
            for clause in input.split(|&byte| byte == b',') {
                Self::parse_clause(clause, &mut changes)?;
            }
        }
        Some(Self { changes, umask: 0 })
    }

    fn parse_clause(mut input: &[u8], changes: &mut Vec<Change>) -> Option<()> {
        let mut classes = 0;
        while let Some((&byte, rest)) = input.split_first() {
            classes |= match byte {
                b'u' => 0o4700,
                b'g' => 0o2070,
                b'o' => 0o1007,
                b'a' => ALL,
                _ => break,
            };
            input = rest;
        }
        loop {
            let (&operation, rest) = input.split_first()?;
            input = rest;
            let operation = match operation {
                b'=' => Operation::Assign,
                b'+' => Operation::Add,
                b'-' => Operation::Remove,
                _ => return None,
            };
            let only_numeric = input.first().is_some_and(u8::is_ascii_digit);
            let classes = (classes != 0).then_some(classes);
            if only_numeric {
                let value = parse_octal(&mut input)?;
                if classes.is_some() || !input.is_empty() {
                    return None;
                }
                changes.push(Change {
                    operation,
                    classes: Some(ALL),
                    rights: Rights::Bits {
                        value,
                        conditional_exec: false,
                    },
                    specified: ALL,
                });
                return Some(());
            }
            let (rights, specified) = match input.first() {
                Some(b'u' | b'g' | b'o') => {
                    let shift = match input[0] {
                        b'u' => 6,
                        b'g' => 3,
                        _ => 0,
                    };
                    input = &input[1..];
                    (Rights::Copy(shift), 0)
                }
                _ => {
                    let mut value = 0;
                    let mut conditional_exec = false;
                    while let Some((&byte, rest)) = input.split_first() {
                        value |= match byte {
                            b'r' => 0o444,
                            b'w' => 0o222,
                            b'x' => EXECUTE,
                            b'X' => {
                                conditional_exec = true;
                                0
                            }
                            b's' => SET_ID,
                            b't' => STICKY,
                            _ => break,
                        };
                        input = rest;
                    }
                    (
                        Rights::Bits {
                            value,
                            conditional_exec,
                        },
                        value & classes.unwrap_or(ALL),
                    )
                }
            };
            changes.push(Change {
                operation,
                classes,
                rights,
                specified,
            });
            if input.is_empty() {
                return Some(());
            }
        }
    }

    pub fn needs_umask(&self) -> bool {
        self.changes.iter().any(|change| change.classes.is_none())
    }

    pub fn set_umask(&mut self, umask: u32) {
        self.umask = umask;
    }

    pub(super) fn apply(&self, original: u32, directory: bool) -> u32 {
        let mut mode = original & ALL;
        for change in &self.changes {
            let value = match change.rights {
                Rights::Bits {
                    value,
                    conditional_exec,
                } => {
                    if conditional_exec && (directory || mode & EXECUTE != 0) {
                        value | EXECUTE
                    } else {
                        value
                    }
                }
                Rights::Copy(shift) => ((mode >> shift) & 7) * EXECUTE,
            };
            let keep_set_id = if directory {
                SET_ID & !change.specified
            } else {
                0
            };
            let value = value & change.classes.unwrap_or(!self.umask) & !keep_set_id;
            mode = match change.operation {
                Operation::Assign => {
                    (mode & (change.classes.map_or(0, |classes| !classes) | keep_set_id)) | value
                }
                Operation::Add => mode | value,
                Operation::Remove => mode & !value,
            };
        }
        mode
    }
}

fn parse_octal(input: &mut &[u8]) -> Option<u32> {
    let mut value = 0;
    let mut digits = 0;
    while let Some((&byte @ b'0'..=b'7', rest)) = input.split_first() {
        value = value * 8 + u32::from(byte - b'0');
        if value > ALL {
            return None;
        }
        digits += 1;
        *input = rest;
    }
    (digits != 0).then_some(value)
}

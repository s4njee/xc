//! A small ZIP writer for tests: it writes exactly the headers and extra
//! fields a test asks for, which no real archiver lets a test choose.

use std::io::Write;

#[derive(Clone)]
pub struct Member {
    pub name: Vec<u8>,
    pub data: Vec<u8>,
    /// 0 stored, 8 deflate. Data is compressed here.
    pub method: u16,
    pub flags: u16,
    pub made_by: u16,
    pub external: u32,
    pub extra: Vec<u8>,
    pub comment: Vec<u8>,
    pub dos: (u16, u16),
    /// Write ZIP64 sizes and offset for this member.
    pub zip64: bool,
}

impl Member {
    pub fn file(name: &str, data: &[u8]) -> Self {
        Self {
            name: name.as_bytes().to_vec(),
            data: data.to_vec(),
            method: 0,
            flags: 0,
            made_by: (3 << 8) | 30,
            external: (0o100644) << 16,
            extra: Vec::new(),
            comment: Vec::new(),
            // 2020-01-02 03:04:06
            dos: ((40 << 9) | (1 << 5) | 2, (3 << 11) | (4 << 5) | 3),
            zip64: false,
        }
    }
}

pub fn extra(id: u16, data: &[u8]) -> Vec<u8> {
    let mut out = id.to_le_bytes().to_vec();
    out.extend((data.len() as u16).to_le_bytes());
    out.extend(data);
    out
}

fn compress(member: &Member) -> Vec<u8> {
    match member.method {
        8 => {
            let mut encoder =
                flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
            encoder.write_all(&member.data).unwrap();
            encoder.finish().unwrap()
        }
        _ => member.data.clone(),
    }
}

/// A ZIP of `members` with an archive `comment`, after `prefix` bytes (a
/// self-extractor's stub) that the offsets do not count.
pub fn build(members: &[Member], comment: &[u8], prefix: &[u8]) -> Vec<u8> {
    let mut out = prefix.to_vec();
    let base = prefix.len() as u64;
    let mut central = Vec::new();
    let mut any64 = false;
    for member in members {
        let offset = out.len() as u64 - base;
        let packed = compress(member);
        let crc = crc32fast::hash(&member.data);
        let (size32, packed32, offset32) = if member.zip64 {
            any64 = true;
            (u32::MAX, u32::MAX, u32::MAX)
        } else {
            (member.data.len() as u32, packed.len() as u32, offset as u32)
        };
        let mut zip64 = Vec::new();
        if member.zip64 {
            zip64 = extra(
                1,
                &[
                    (member.data.len() as u64).to_le_bytes(),
                    (packed.len() as u64).to_le_bytes(),
                    offset.to_le_bytes(),
                ]
                .concat(),
            );
        }
        // Local header.
        out.extend(0x0403_4b50u32.to_le_bytes());
        out.extend(45u16.to_le_bytes());
        out.extend(member.flags.to_le_bytes());
        out.extend(member.method.to_le_bytes());
        out.extend(member.dos.1.to_le_bytes());
        out.extend(member.dos.0.to_le_bytes());
        out.extend(crc.to_le_bytes());
        out.extend(packed32.to_le_bytes());
        out.extend(size32.to_le_bytes());
        out.extend((member.name.len() as u16).to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out.extend(&member.name);
        out.extend(&packed);
        // Central record.
        let extras = [zip64.as_slice(), member.extra.as_slice()].concat();
        central.extend(0x0201_4b50u32.to_le_bytes());
        central.extend(member.made_by.to_le_bytes());
        central.extend(45u16.to_le_bytes());
        central.extend(member.flags.to_le_bytes());
        central.extend(member.method.to_le_bytes());
        central.extend(member.dos.1.to_le_bytes());
        central.extend(member.dos.0.to_le_bytes());
        central.extend(crc.to_le_bytes());
        central.extend(packed32.to_le_bytes());
        central.extend(size32.to_le_bytes());
        central.extend((member.name.len() as u16).to_le_bytes());
        central.extend((extras.len() as u16).to_le_bytes());
        central.extend((member.comment.len() as u16).to_le_bytes());
        central.extend(0u16.to_le_bytes());
        central.extend(0u16.to_le_bytes());
        central.extend(member.external.to_le_bytes());
        central.extend(offset32.to_le_bytes());
        central.extend(&member.name);
        central.extend(&extras);
        central.extend(&member.comment);
    }
    let directory = out.len() as u64 - base;
    out.extend(&central);
    let count = members.len() as u64;
    if any64 {
        let end64 = out.len() as u64 - base;
        out.extend(0x0606_4b50u32.to_le_bytes());
        out.extend(44u64.to_le_bytes());
        out.extend(45u16.to_le_bytes());
        out.extend(45u16.to_le_bytes());
        out.extend(0u32.to_le_bytes());
        out.extend(0u32.to_le_bytes());
        out.extend(count.to_le_bytes());
        out.extend(count.to_le_bytes());
        out.extend((central.len() as u64).to_le_bytes());
        out.extend(directory.to_le_bytes());
        out.extend(0x0706_4b50u32.to_le_bytes());
        out.extend(0u32.to_le_bytes());
        out.extend(end64.to_le_bytes());
        out.extend(1u32.to_le_bytes());
    }
    out.extend(0x0605_4b50u32.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    let count16 = if any64 { u16::MAX } else { count as u16 };
    out.extend(count16.to_le_bytes());
    out.extend(count16.to_le_bytes());
    out.extend((central.len() as u32).to_le_bytes());
    let directory32 = if any64 { u32::MAX } else { directory as u32 };
    out.extend(directory32.to_le_bytes());
    out.extend((comment.len() as u16).to_le_bytes());
    out.extend(comment);
    out
}

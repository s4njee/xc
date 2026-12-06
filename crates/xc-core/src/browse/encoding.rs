//! Names in legacy encodings (backlog BRW-6).
//!
//! ZIP stores names as bytes. Unless an entry has the UTF-8 flag, they are
//! in whatever code page the archiving system used: CP437 for most Western
//! Windows systems, CP866 for Russian ones, Shift-JIS in Japan and GBK in
//! China. Tar names are bytes too. Nothing in the archive says which, so xc
//! guesses from the names themselves, and the caller can override the
//! guess.

use serde::{Deserialize, Serialize};

/// An encoding of archive member names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Encoding {
    /// UTF-8.
    Utf8,
    /// IBM PC code page 437, the DOS and Windows default for ZIP names in
    /// Western Europe and the Americas.
    Cp437,
    /// IBM code page 866, Cyrillic DOS.
    Cp866,
    /// Shift-JIS, Japanese.
    ShiftJis,
    /// GBK, simplified Chinese.
    Gbk,
}

impl Encoding {
    /// Every encoding, for a menu.
    pub const ALL: [Encoding; 5] = [
        Encoding::Utf8,
        Encoding::Cp437,
        Encoding::Cp866,
        Encoding::ShiftJis,
        Encoding::Gbk,
    ];

    /// Its usual name.
    pub fn label(self) -> &'static str {
        match self {
            Encoding::Utf8 => "UTF-8",
            Encoding::Cp437 => "CP437",
            Encoding::Cp866 => "CP866",
            Encoding::ShiftJis => "Shift-JIS",
            Encoding::Gbk => "GBK",
        }
    }

    /// `bytes` as text. Bytes that are not valid in this encoding become
    /// U+FFFD.
    pub fn decode(self, bytes: &[u8]) -> String {
        match self {
            Encoding::Utf8 => String::from_utf8_lossy(bytes).into_owned(),
            Encoding::Cp437 => bytes
                .iter()
                .map(|&byte| match byte {
                    0..0x80 => char::from(byte),
                    _ => CP437_HIGH[usize::from(byte - 0x80)],
                })
                .collect(),
            Encoding::Cp866 => decode_with(encoding_rs::IBM866, bytes),
            Encoding::ShiftJis => decode_with(encoding_rs::SHIFT_JIS, bytes),
            Encoding::Gbk => decode_with(encoding_rs::GBK, bytes),
        }
    }
}

fn decode_with(encoding: &'static encoding_rs::Encoding, bytes: &[u8]) -> String {
    encoding.decode_without_bom_handling(bytes).0.into_owned()
}

/// CP437's characters for bytes 0x80 to 0xFF.
const CP437_HIGH: [char; 128] = [
    'Ç', 'ü', 'é', 'â', 'ä', 'à', 'å', 'ç', 'ê', 'ë', 'è', 'ï', 'î', 'ì', 'Ä', 'Å', //
    'É', 'æ', 'Æ', 'ô', 'ö', 'ò', 'û', 'ù', 'ÿ', 'Ö', 'Ü', '¢', '£', '¥', '₧', 'ƒ', //
    'á', 'í', 'ó', 'ú', 'ñ', 'Ñ', 'ª', 'º', '¿', '⌐', '¬', '½', '¼', '¡', '«', '»', //
    '░', '▒', '▓', '│', '┤', '╡', '╢', '╖', '╕', '╣', '║', '╗', '╝', '╜', '╛', '┐', //
    '└', '┴', '┬', '├', '─', '┼', '╞', '╟', '╚', '╔', '╩', '╦', '╠', '═', '╬', '╧', //
    '╨', '╤', '╥', '╙', '╘', '╒', '╓', '╫', '╪', '┘', '┌', '█', '▄', '▌', '▐', '▀', //
    'α', 'ß', 'Γ', 'π', 'Σ', 'σ', 'µ', 'τ', 'Φ', 'Θ', 'Ω', 'δ', '∞', 'φ', 'ε', '∩', //
    '≡', '±', '≥', '≤', '⌠', '⌡', '÷', '≈', '°', '∙', '·', '√', 'ⁿ', '²', '■', '\u{a0}',
];

/// Which encoding an archive's names are in, and how sure xc is.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct NameEncoding {
    /// The encoding names are decoded with, unless an entry says its name
    /// is UTF-8.
    pub encoding: Encoding,
    /// How sure the guess is, from 0 to 1: 1 when every name is valid
    /// UTF-8 or the caller chose the encoding.
    pub confidence: f32,
    /// Whether the caller chose the encoding rather than xc guessing it.
    pub overridden: bool,
}

/// At most this many names inform a guess.
const SAMPLE: usize = 4000;

/// Guess the encoding of `names`, the ones whose entries do not say they
/// are UTF-8.
pub(crate) fn guess<'a>(names: impl Iterator<Item = &'a [u8]>) -> NameEncoding {
    let legacy: Vec<&[u8]> = names
        .filter(|name| std::str::from_utf8(name).is_err())
        .take(SAMPLE)
        .collect();
    if legacy.is_empty() {
        return NameEncoding {
            encoding: Encoding::Utf8,
            confidence: 1.0,
            overridden: false,
        };
    }
    let mut scores: Vec<(Encoding, f32)> = [
        Encoding::Cp437,
        Encoding::Cp866,
        Encoding::ShiftJis,
        Encoding::Gbk,
    ]
    .into_iter()
    .map(|encoding| (encoding, score(encoding, &legacy)))
    .collect();
    scores.sort_by(|a, b| b.1.total_cmp(&a.1));
    let (encoding, best) = scores[0];
    let margin = ((best - scores[1].1) / 0.3).clamp(0.0, 1.0);
    NameEncoding {
        encoding,
        confidence: (best * (0.5 + 0.5 * margin)).clamp(0.0, 1.0),
        overridden: false,
    }
}

/// How plausible `names` look in `encoding`, from 0 to 1: the share of
/// their non-ASCII characters that are ordinary letters, with mixed-up
/// scripts and decoding errors counting against it.
fn score(encoding: Encoding, names: &[&[u8]]) -> f32 {
    let mut total = 0.0f32;
    let mut good = 0.0f32;
    let mut broken = 0usize;
    for name in names {
        let (g, t, errors) = match encoding {
            Encoding::ShiftJis => shift_jis(name),
            Encoding::Gbk => gbk(name),
            _ => single_byte(&encoding.decode(name)),
        };
        good += g;
        total += t;
        broken += usize::from(errors);
    }
    if total == 0.0 {
        return 0.0;
    }
    let plausible = good / total;
    // Names that do not even decode are strong evidence against.
    let intact = 1.0 - broken as f32 / names.len() as f32;
    plausible * intact * intact
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Script {
    Latin,
    Cyrillic,
    Greek,
}

fn script(c: char) -> Option<Script> {
    match c {
        'a'..='z' | 'A'..='Z' | 'À'..='ÿ' | 'Ā'..='ɏ' if c != '×' && c != '÷' => {
            Some(Script::Latin)
        }
        'Ѐ'..='ӿ' => Some(Script::Cyrillic),
        'Ͱ'..='Ͽ' => Some(Script::Greek),
        _ => None,
    }
}

/// Score one name decoded from a single-byte code page: (good, total,
/// whether it failed to decode).
fn single_byte(text: &str) -> (f32, f32, bool) {
    let (mut good, mut total) = (0.0, 0.0);
    // Words are runs of letters; one word in two scripts is a sign of
    // the wrong code page, as in "cafв" for "café".
    for word in text.split(|c: char| !c.is_alphabetic()) {
        let mut scripts = word.chars().filter_map(script);
        let first = scripts.next();
        let mixed = scripts.any(|other| Some(other) != first);
        for c in word.chars().filter(|c| !c.is_ascii()) {
            total += 1.0;
            if !mixed && matches!(script(c), Some(Script::Latin | Script::Cyrillic)) {
                good += 1.0;
            }
        }
    }
    for c in text.chars().filter(|c| !c.is_ascii() && !c.is_alphabetic()) {
        total += 1.0;
        good += match c {
            // Common enough in names.
            '«' | '»' | '°' | '±' | '²' | '½' | '¼' | '¡' | '¿' | '№' | '\u{a0}' => 0.5,
            _ => 0.0,
        };
    }
    (good, total, text.contains('\u{fffd}'))
}

/// Score one name as Shift-JIS, from its bytes: kana and common kanji are
/// good, half-width katakana and vendor extensions are not.
fn shift_jis(name: &[u8]) -> (f32, f32, bool) {
    let (mut good, mut total, mut error) = (0.0, 0.0, false);
    let mut bytes = name.iter().copied();
    while let Some(lead) = bytes.next() {
        match lead {
            0..=0x7f => {}
            0xa1..=0xdf => total += 1.0, // Half-width katakana: rare in names.
            0x81..=0x9f | 0xe0..=0xfc => {
                total += 1.0;
                let Some(trail) = bytes
                    .next()
                    .filter(|t| matches!(t, 0x40..=0x7e | 0x80..=0xfc))
                else {
                    error = true;
                    continue;
                };
                good += match (lead, trail) {
                    (0x81, _) => 0.5,                         // Punctuation and symbols.
                    (0x82, 0x4f..=0x9a) => 0.7,               // Full-width digits and letters.
                    (0x82, 0x9f..=0xf1) => 1.0,               // Hiragana.
                    (0x83, 0x40..=0x96) => 1.0,               // Katakana.
                    (0x88, 0x9f..) | (0x89..=0x97, _) => 1.0, // Level 1 kanji.
                    (0x98, ..=0x72) => 1.0,
                    (0x98..=0x9f | 0xe0..=0xea, _) => 0.6, // Level 2 kanji.
                    _ => 0.0,
                };
            }
            _ => {
                total += 1.0;
                error = true;
            }
        }
    }
    (good, total, error)
}

/// Score one name as GBK, from its bytes: the 3,755 common characters of
/// GB 2312 level 1 are good, rarer ones less so.
fn gbk(name: &[u8]) -> (f32, f32, bool) {
    let (mut good, mut total, mut error) = (0.0, 0.0, false);
    let mut bytes = name.iter().copied();
    while let Some(lead) = bytes.next() {
        match lead {
            0..=0x7f => {}
            0x81..=0xfe => {
                total += 1.0;
                let Some(trail) = bytes
                    .next()
                    .filter(|t| matches!(t, 0x40..=0x7e | 0x80..=0xfe))
                else {
                    error = true;
                    continue;
                };
                good += match (lead, trail) {
                    (0xb0..=0xd7, 0xa1..) => 1.0, // GB 2312 level 1.
                    (0xd8..=0xf7, 0xa1..) => 0.6, // GB 2312 level 2.
                    (0xa1 | 0xa3, 0xa1..) => 0.5, // Punctuation, full-width ASCII.
                    (0xa2..=0xa9, 0xa1..) => 0.2, // Other symbols, kana, Greek.
                    _ => 0.1,                     // GBK extensions: rare.
                };
            }
            _ => {
                total += 1.0;
                error = true;
            }
        }
    }
    (good, total, error)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(encoding: Encoding, text: &str) -> Vec<u8> {
        match encoding {
            Encoding::Cp437 => text
                .chars()
                .map(|c| match u8::try_from(u32::from(c)) {
                    Ok(byte) if byte < 0x80 => byte,
                    _ => 0x80 + CP437_HIGH.iter().position(|&high| high == c).unwrap() as u8,
                })
                .collect(),
            Encoding::Cp866 => encoding_rs::IBM866.encode(text).0.into_owned(),
            Encoding::ShiftJis => encoding_rs::SHIFT_JIS.encode(text).0.into_owned(),
            Encoding::Gbk => encoding_rs::GBK.encode(text).0.into_owned(),
            Encoding::Utf8 => text.as_bytes().to_vec(),
        }
    }

    pub(crate) const SAMPLES: [(Encoding, &[&str]); 4] = [
        (
            Encoding::Cp437,
            &[
                "Café Menü.txt",
                "Résumé naïve.doc",
                "Größe/Übersicht.pdf",
                "año.txt",
            ],
        ),
        (
            Encoding::Cp866,
            &["Отчёт за год.txt", "Привет мир.doc", "Документы/план.xlsx"],
        ),
        (
            Encoding::ShiftJis,
            &["日本語のファイル.txt", "テスト資料.xlsx", "写真/旅行.jpg"],
        ),
        (
            Encoding::Gbk,
            &["中文文件名.txt", "测试报告.doc", "照片/旅行.jpg"],
        ),
    ];

    #[test]
    fn every_sample_is_guessed_and_decoded() {
        for (encoding, names) in SAMPLES {
            let encoded: Vec<Vec<u8>> = names.iter().map(|name| encode(encoding, name)).collect();
            let guessed = guess(encoded.iter().map(Vec::as_slice));
            assert_eq!(guessed.encoding, encoding, "{names:?}: {guessed:?}");
            assert!(guessed.confidence > 0.5, "{names:?}: {guessed:?}");
            for (name, bytes) in names.iter().zip(&encoded) {
                assert_eq!(encoding.decode(bytes), *name);
            }
        }
    }

    #[test]
    fn a_single_name_is_guessed_too() {
        for (encoding, names) in SAMPLES {
            for name in names {
                let bytes = encode(encoding, name);
                let guessed = guess(std::iter::once(bytes.as_slice()));
                assert_eq!(guessed.encoding, encoding, "{name}: {guessed:?}");
            }
        }
    }

    #[test]
    fn utf8_names_are_utf8_for_sure() {
        let names: [&[u8]; 2] = ["plain.txt".as_bytes(), "café.txt".as_bytes()];
        let guessed = guess(names.into_iter());
        assert_eq!(guessed.encoding, Encoding::Utf8);
        assert_eq!(guessed.confidence, 1.0);
    }
}

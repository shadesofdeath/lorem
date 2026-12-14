//! Musical keys (Faz 44): the 24 major and minor keys, their names in the three
//! notations (standard `A minor` / `Am`, Camelot `8A`, Open Key `1m`) and a lenient
//! parser for tag values in any of them.
//!
//! Tracks store the standard short form (`Am`, `F#m`, `Db`); a tag value that is no
//! key stays as it was. What `%key%`, the key column and the analysis results show
//! follows `display.key_notation`, kept here process-wide (like the interface
//! language) so that formatting needs no settings at hand.

use crate::config::settings::KeyNotation;
use std::sync::atomic::{AtomicU8, Ordering};

/// Note names of the major keys (the usual spelling of each key signature).
const MAJOR_NAMES: [&str; 12] = [
    "C", "Db", "D", "Eb", "E", "F", "F#", "G", "Ab", "A", "Bb", "B",
];
/// Note names of the minor keys.
const MINOR_NAMES: [&str; 12] = [
    "C", "C#", "D", "Eb", "E", "F", "F#", "G", "G#", "A", "Bb", "B",
];

/// A key: tonic pitch class (C = 0 … B = 11) and mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    pub tonic: u8,
    pub minor: bool,
}

static NOTATION: AtomicU8 = AtomicU8::new(0);

/// The notation keys are shown and written in (`display.key_notation`).
pub fn notation() -> KeyNotation {
    match NOTATION.load(Ordering::Relaxed) {
        1 => KeyNotation::Camelot,
        2 => KeyNotation::OpenKey,
        _ => KeyNotation::Standard,
    }
}

pub fn set_notation(n: KeyNotation) {
    let v = match n {
        KeyNotation::Standard => 0,
        KeyNotation::Camelot => 1,
        KeyNotation::OpenKey => 2,
    };
    NOTATION.store(v, Ordering::Relaxed);
}

impl Key {
    pub fn new(tonic: u8, minor: bool) -> Key {
        Key {
            tonic: tonic % 12,
            minor,
        }
    }

    /// All 24 keys: C major … B major, then C minor … B minor.
    pub fn all() -> impl Iterator<Item = Key> {
        (0..24u8).map(|i| Key::new(i % 12, i >= 12))
    }

    fn note(self) -> &'static str {
        let names = if self.minor { MINOR_NAMES } else { MAJOR_NAMES };
        names[usize::from(self.tonic % 12)]
    }

    /// `Am`, `F#m`, `Db`: what tracks store and ID3 `TKEY` expects.
    pub fn short(self) -> String {
        format!("{}{}", self.note(), if self.minor { "m" } else { "" })
    }

    /// `A minor`, `Db major` (the mode word in the interface language).
    pub fn long(self) -> String {
        if self.minor {
            crate::t!("key.minor", note = self.note()).to_string()
        } else {
            crate::t!("key.major", note = self.note()).to_string()
        }
    }

    /// Position on the Camelot wheel, 1–12 (C major and A minor are 8).
    pub fn wheel(self) -> u8 {
        let base = if self.minor { 5 } else { 8 };
        let n = (base + 7 * u32::from(self.tonic)) % 12;
        if n == 0 {
            12
        } else {
            n as u8
        }
    }

    /// `8A` (minor) / `8B` (major).
    pub fn camelot(self) -> String {
        format!("{}{}", self.wheel(), if self.minor { 'A' } else { 'B' })
    }

    /// `1m` (minor) / `1d` (major): Open Key counts from C major / A minor.
    pub fn open_key(self) -> String {
        let n = (u32::from(self.wheel()) + 12 - 8) % 12 + 1;
        format!("{n}{}", if self.minor { 'm' } else { 'd' })
    }

    /// The key as shown in `notation`: `A minor`, `8A` or `1m`.
    pub fn shown(self, notation: KeyNotation) -> String {
        match notation {
            KeyNotation::Standard => self.long(),
            KeyNotation::Camelot => self.camelot(),
            KeyNotation::OpenKey => self.open_key(),
        }
    }

    /// The tag value in `notation`: `Am`, `8A` or `1m`.
    pub fn tag_text(self, notation: KeyNotation) -> String {
        match notation {
            KeyNotation::Standard => self.short(),
            KeyNotation::Camelot => self.camelot(),
            KeyNotation::OpenKey => self.open_key(),
        }
    }

    /// Sort position: around the Camelot wheel, minor before major at each step.
    pub fn order(self) -> u8 {
        self.wheel() * 2 + u8::from(!self.minor)
    }

    /// Reads a key in any notation: `Am`, `A minor`, `a-moll`, `F♯m`, `Bbm`,
    /// `C major`, `Cmaj`, `8A`, `08B`, `1m`, `12d`. Case and spaces do not matter.
    pub fn parse(text: &str) -> Option<Key> {
        let t = text.trim();
        if t.is_empty() || t.len() > 24 {
            return None;
        }
        let digits: String = t.chars().take_while(char::is_ascii_digit).collect();
        if !digits.is_empty() {
            let n: u32 = digits.parse().ok()?;
            let rest = t[digits.len()..].trim();
            if !(1..=12).contains(&n) || rest.chars().count() != 1 {
                return None;
            }
            let letter = rest.chars().next()?.to_ascii_lowercase();
            // Camelot `nA` / `nB`, Open Key `nm` / `nd`.
            let (wheel, minor) = match letter {
                'a' => (n, true),
                'b' => (n, false),
                'm' => ((n + 6) % 12 + 1, true),
                'd' => ((n + 6) % 12 + 1, false),
                _ => return None,
            };
            return Key::all().find(|k| k.minor == minor && u32::from(k.wheel()) == wheel);
        }
        let mut chars = t.chars();
        let letter = chars.next()?.to_ascii_uppercase();
        let base: i32 = match letter {
            'C' => 0,
            'D' => 2,
            'E' => 4,
            'F' => 5,
            'G' => 7,
            'A' => 9,
            'B' => 11,
            _ => return None,
        };
        let mut rest = chars.as_str();
        let mut shift = 0;
        if let Some(r) = rest.strip_prefix(['#', '♯']) {
            shift = 1;
            rest = r;
        } else if let Some(r) = rest.strip_prefix(['b', '♭']) {
            // `bm` after the letter is "flat, minor"; a lone `b` is the flat sign too.
            shift = -1;
            rest = r;
        }
        let mode: String = rest
            .trim()
            .trim_start_matches(['-', '_'])
            .trim()
            .to_lowercase();
        let minor = match mode.as_str() {
            "" | "maj" | "major" | "majör" | "dur" => false,
            "m" | "min" | "minor" | "minör" | "moll" => true,
            _ => return None,
        };
        let tonic = (base + shift).rem_euclid(12) as u8;
        Some(Key::new(tonic, minor))
    }
}

/// The stored form of a tag value: a key's standard short form, else the value
/// trimmed.
pub fn canonical(text: &str) -> String {
    match Key::parse(text) {
        Some(k) => k.short(),
        None => text.trim().to_string(),
    }
}

/// A stored value as shown in the current notation (unparsable values as they are).
pub fn shown(stored: &str) -> String {
    match Key::parse(stored) {
        Some(k) => k.shown(notation()),
        None => stored.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_positions_match_the_camelot_chart() {
        let k = |s: &str| Key::parse(s).expect(s);
        assert_eq!(k("C").camelot(), "8B");
        assert_eq!(k("Am").camelot(), "8A");
        assert_eq!(k("G").camelot(), "9B");
        assert_eq!(k("Em").camelot(), "9A");
        assert_eq!(k("B").camelot(), "1B");
        assert_eq!(k("G#m").camelot(), "1A");
        assert_eq!(k("F#").camelot(), "2B");
        assert_eq!(k("Ebm").camelot(), "2A");
        assert_eq!(k("E").camelot(), "12B");
        assert_eq!(k("C#m").camelot(), "12A");
        assert_eq!(k("C").open_key(), "1d");
        assert_eq!(k("Am").open_key(), "1m");
        assert_eq!(k("G").open_key(), "2d");
        assert_eq!(k("F").open_key(), "12d");
        assert_eq!(k("Dm").open_key(), "12m");
    }

    #[test]
    fn every_notation_reads_back() {
        for key in Key::all() {
            assert_eq!(Key::parse(&key.short()), Some(key), "{}", key.short());
            assert_eq!(Key::parse(&key.camelot()), Some(key), "{}", key.camelot());
            assert_eq!(Key::parse(&key.open_key()), Some(key), "{}", key.open_key());
            assert_eq!(Key::parse(&key.long()), Some(key), "{}", key.long());
        }
        assert_eq!(Key::all().count(), 24);
        let mut orders: Vec<u8> = Key::all().map(Key::order).collect();
        orders.sort_unstable();
        orders.dedup();
        assert_eq!(orders.len(), 24);
    }

    #[test]
    fn lenient_spellings() {
        let am = Some(Key::new(9, true));
        for s in [
            "Am",
            "am",
            " A minor ",
            "A min",
            "a-moll",
            "A Minör",
            "08A",
            "1m",
        ] {
            assert_eq!(Key::parse(s), am, "{s}");
        }
        assert_eq!(Key::parse("Bbm"), Some(Key::new(10, true)));
        assert_eq!(Key::parse("bm"), Some(Key::new(11, true)));
        assert_eq!(Key::parse("F♯ major"), Some(Key::new(6, false)));
        assert_eq!(Key::parse("D♭"), Some(Key::new(1, false)));
        assert_eq!(Key::parse("Cb"), Some(Key::new(11, false)));
        assert_eq!(Key::parse("E#m"), Some(Key::new(5, true)));
        for s in ["", "H", "13A", "0B", "8C", "A lydian", "o", "12"] {
            assert_eq!(Key::parse(s), None, "{s}");
        }
        assert_eq!(canonical(" a minor"), "Am");
        assert_eq!(canonical("Dorian?"), "Dorian?");
    }
}

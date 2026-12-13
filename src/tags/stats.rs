//! Ratings and play counts that other players keep in the tags: [`read_stats`] finds
//! them for an import into the library database, [`write_stats`] stores the library's
//! values in the file, [`merge`] combines the two. Blocking file I/O: call the readers
//! and writers from a worker thread.
//!
//! # Reading
//!
//! The format's primary tag comes first, then the other tags a file may carry (ID3v2
//! in FLAC, Monkey's Audio and Musepack files, APEv2 in MP3); for each value the first
//! tag that has one wins. Within a tag the first readable value in this order wins.
//!
//! Rating (1–5 stars):
//! 1. ID3v2 `POPM` frames whose rating byte is not 0. Of several, the frame of the
//!    first player in this order wins: Windows Media Player, MusicBee, MediaMonkey,
//!    Winamp, Traktor, Quod Libet, MusicBrainz Picard (e-mails compared ignoring
//!    case), then the first frame of the tag. Bytes map to stars with the Windows Media
//!    Player ranges (1–31 → 1, 32–95 → 2, 96–159 → 3, 160–223 → 4, 224–255 → 5, so the
//!    1, 64, 128, 196 and 255 those players write give 1–5 stars); Traktor, Quod Libet
//!    and Picard store `51 × stars` and are read so.
//! 2. An `FMPS_Rating` item (0.0–1.0, 0.2 per star): its scale is defined, so it comes
//!    before `RATING`.
//! 3. A `RATING` item, its scale guessed from the value: with a decimal point and at
//!    most 1 a 0.0–1.0 fraction (Quod Libet, Picard), else 1–5, 6–10 on 0–10 and
//!    11–100 on 0–100 (MusicBee, MediaMonkey, Kodi). So `10` reads as 5 stars on 0–10,
//!    not as half a star on 0–100.
//! 4. A `RATING:<e-mail>` item (Quod Libet, Picard), scales as `RATING`.
//! 5. The MP4 `rate` atom, scales as `RATING`.
//!
//! Play count:
//! 1. ID3v2 `PCNT` (the counter may be longer than 4 bytes).
//! 2. ID3v2 `POPM` play counters, frames in the order above.
//! 3. An `FMPS_Playcount` item (a fraction, for partial plays, is cut off).
//! 4. A `PLAYCOUNT`, then `PLAY_COUNT`, then `PLAY_COUNTER` item.
//! 5. A `PLAYCOUNT:<e-mail>` item (Quod Libet).
//!
//! Items are ID3v2 `TXXX` frames (by description), Vorbis comments (FLAC, Ogg Vorbis,
//! Opus, Speex), APEv2 items (WavPack, Monkey's Audio, Musepack) and MP4 freeform atoms
//! `----:<mean>:<name>` (any mean); names compare ignoring ASCII case, and of an item
//! with several values the first readable one counts. Stars are rounded half up, and
//! any rated value gives at least one star. 0 means unrated or never played and reads
//! as `None`, like negative, oversized (a counter beyond `u32`, a rating above its
//! scale) and unreadable values: an import can never reset the library's values with
//! them.
//!
//! Not read: ASF/WMA (`WM/SharedUserRating`, `WM/PlayCount`), as lofty 0.21 has no ASF
//! support and Lorem does not list `.wma` files. iTunes keeps ratings and play counts
//! in its library, not in the files, so MP4 files only hold what other players wrote.
//! RIFF INFO and ID3v1 have none of these values. A `POPM` frame too short to have a
//! rating byte makes lofty reject the whole file: [`read_stats`] then fails, like
//! [`super::fields::read_fields`] and the writer (the library scan lists such a file
//! without tags).
//!
//! # Writing
//!
//! [`write_stats`] is [`super::write::write`] with an [`Edit::Stats`]: the file's
//! primary tag is changed and saved the usual way (every other item, picture and tag
//! kept; FLAC through the module's own block writer with its padding rules, MP4 chunk
//! offsets fixed, ID3v2.3 stays 2.3, the file untouched when nothing changes). `None`
//! keeps a value. `Some(0)` removes it: every item of the primary tag the reader would
//! take it from goes (`POPM` frames lose their rating byte or counter and are dropped
//! when neither is left). Setting a value
//!
//! * rewrites every item of the primary tag the reader understands, each in its own
//!   scale, so that the file's conventions agree and the players that wrote them see
//!   the new value: `POPM` frames that hold a rating (a count) get the byte of their
//!   player's mapping (the count), `FMPS_*` items use 0.0–1.0, `RATING` items keep the
//!   1–5, 0–100 or 0.0–1.0 scale their value shows and get 0–100 otherwise (0–10 would
//!   read back as 1–5 for one and two stars), and
//! * adds the format's own convention when it is missing:
//!   * ID3v2: a `POPM` frame with the e-mail `Windows Media Player 9 Series` and the
//!     bytes 1, 64, 128, 196, 255 (the convention of Windows Explorer and Windows Media
//!     Player, read by most players), whose counter also gets the play count, and
//!     `PCNT` with the play count;
//!   * Vorbis comments: `RATING` on 0–100, 20 per star (the scale of MusicBee,
//!     MediaMonkey and Kodi), and `PLAYCOUNT`;
//!   * APEv2: `Rating` (0–100) and `PlayCount`;
//!   * MP4: `----:com.apple.iTunes:RATING` (0–100) and
//!     `----:com.apple.iTunes:PLAYCOUNT`.
//!
//! Only the primary tag is written: a value found only in another tag (ID3v2 in FLAC,
//! APEv2 in MP3) still reads after `Some(0)`. DSD files are read-only.

use super::native::{self, LoadError, Native};
use super::write::{self, Edit};
use crate::t;
use lofty::ape::{ApeItem, ApeTag};
use lofty::id3::v2::{
    BinaryFrame, ExtendedTextFrame, Frame, FrameId, Id3v2Tag, PopularimeterFrame,
};
use lofty::mp4::{Atom, AtomData, AtomIdent, Ilst};
use lofty::ogg::VorbisComments;
use lofty::tag::ItemValue;
use std::borrow::Cow;
use std::path::Path;

/// Rating and play count found in a file's tags.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TagStats {
    /// 1–5 stars; `None` when unrated (no rating found).
    pub rating: Option<u8>,
    /// Plays, at least 1; `None` when no play count was found.
    pub play_count: Option<u32>,
    /// Where `rating` was found (`None` without it).
    pub rating_source: Option<Source>,
    /// Where `play_count` was found (`None` without it).
    pub play_count_source: Option<Source>,
}

/// The kind of tag a value was found in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TagKind {
    Id3v2,
    Vorbis,
    Ape,
    Mp4,
}

/// Where a value of [`TagStats`] was found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub tag: TagKind,
    /// The item as stored: `POPM:<e-mail>`, `PCNT`, `TXXX:<description>`, a Vorbis
    /// comment or APEv2 key, an MP4 freeform atom as `----:<mean>:<name>`, or `rate`.
    pub item: String,
}

/// How [`merge`] combines the library's values with the tags'.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MergePolicy {
    /// The tags only fill what the library lacks: a rating where it has none, a play
    /// count where it has none (0). A second import changes nothing more.
    #[default]
    FillMissing,
    /// A value the tags have replaces the library's; what they lack stays.
    TagsWin,
    /// The higher of the two play counts; the rating as with `FillMissing`.
    KeepHigher,
}

/// Reads the rating and play count kept in the tags of `path` (see the module
/// documentation for the conventions and their order). A file without them, or of a
/// format lofty does not read, gives `TagStats::default()`; the errors are those of
/// [`super::fields::read_fields`] (`File not found`, `Access denied`, `Cannot read
/// tags: …`).
pub fn read_stats(path: &Path) -> Result<TagStats, String> {
    if super::dsd::is_dsd(path) {
        let d =
            super::dsd::read(path).map_err(|e| native::io_message(&e, native::cannot_read()))?;
        return Ok(collect(d.tag.map(Native::Id3v2).as_ref()));
    }
    match native::load(path, false) {
        Ok(l) => Ok(collect(l.primary.iter().chain(&l.others))),
        Err(LoadError::Unknown) => Ok(TagStats::default()),
        Err(e) => Err(e.message(native::cannot_read())),
    }
}

/// Writes `stats.rating` and `stats.play_count` into the tags of `path` in the
/// conventions of the module documentation: `None` leaves a value as it is, `Some(0)`
/// removes it (the sources are not used). The same as [`write::write`] with
/// [`Edit::Stats`], which batches for the tag writer thread can carry; the errors are
/// the writer's (`Read-only format` for DSD and unknown formats).
pub fn write_stats(path: &Path, stats: &TagStats) -> Result<(), String> {
    write::write(
        path,
        &[Edit::Stats {
            rating: stats.rating,
            play_count: stats.play_count,
        }],
    )
}

/// The library's rating (0–5, 0 = none) and play count after an import of `tag` under
/// `policy`. Pure: the caller compares the result with what it passed in and updates
/// the database where they differ.
pub fn merge(db_rating: u8, db_plays: u32, tag: &TagStats, policy: MergePolicy) -> (u8, u32) {
    let db_rating = db_rating.min(5);
    let rating = match tag.rating.map(|r| r.min(5)).filter(|&r| r > 0) {
        Some(r) if policy == MergePolicy::TagsWin || db_rating == 0 => r,
        _ => db_rating,
    };
    let plays = match tag.play_count.filter(|&p| p > 0) {
        None => db_plays,
        Some(p) => match policy {
            MergePolicy::FillMissing if db_plays == 0 => p,
            MergePolicy::FillMissing => db_plays,
            MergePolicy::TagsWin => p,
            MergePolicy::KeepHigher => db_plays.max(p),
        },
    };
    (rating, plays)
}

// ---- conventions ----

/// The `POPM` e-mail written by [`write_stats`]: Windows Media Player's, which Windows
/// Explorer's star rating shares.
const WMP_EMAIL: &str = "Windows Media Player 9 Series";

/// How a player maps stars to the `POPM` rating byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bytes {
    /// 1, 64, 128, 196, 255; read with the ranges 1–31, 32–95, 96–159, 160–223 and
    /// 224–255 (also for unknown players).
    Wmp,
    /// `51 × stars`.
    Linear,
}

/// `POPM` e-mails of known players, in preference order, with their byte mapping.
const KNOWN_PLAYERS: &[(&str, Bytes)] = &[
    (WMP_EMAIL, Bytes::Wmp),
    ("MusicBee", Bytes::Wmp),
    // MediaMonkey
    ("no@email", Bytes::Wmp),
    ("rating@winamp.com", Bytes::Wmp),
    ("traktor@native-instruments.de", Bytes::Linear),
    ("quodlibet@lists.sacredchao.net", Bytes::Linear),
    // MusicBrainz Picard's default
    ("users@musicbrainz.org", Bytes::Linear),
];

/// Preference index and byte mapping of a known player's `POPM` e-mail.
fn known(email: &str) -> Option<(usize, Bytes)> {
    let email = email.trim();
    KNOWN_PLAYERS
        .iter()
        .enumerate()
        .find(|(_, (e, _))| e.eq_ignore_ascii_case(email))
        .map(|(i, (_, bytes))| (i, *bytes))
}

fn bytes_of(email: &str) -> Bytes {
    known(email).map_or(Bytes::Wmp, |(_, bytes)| bytes)
}

/// Whole stars for a value on the 0–5 scale: rounded half up, 1 to 5.
fn stars(v: f64) -> u8 {
    v.round().clamp(1.0, 5.0) as u8
}

/// Stars of a `POPM` rating byte (`None` for 0, unrated).
fn popm_stars(byte: u8, bytes: Bytes) -> Option<u8> {
    if byte == 0 {
        return None;
    }
    Some(match bytes {
        Bytes::Wmp => match byte {
            1..=31 => 1,
            32..=95 => 2,
            96..=159 => 3,
            160..=223 => 4,
            _ => 5,
        },
        Bytes::Linear => stars(f64::from(byte) / 51.0),
    })
}

/// The `POPM` rating byte for 0–5 stars.
fn popm_byte(stars: u8, bytes: Bytes) -> u8 {
    match (bytes, stars) {
        (_, 0) => 0,
        (Bytes::Wmp, 1) => 1,
        (Bytes::Wmp, 2) => 64,
        (Bytes::Wmp, 3) => 128,
        (Bytes::Wmp, 4) => 196,
        (Bytes::Wmp, _) => 255,
        (Bytes::Linear, n) => n.min(5) * 51,
    }
}

/// The scale of a `RATING`-style value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scale {
    /// 0.0–1.0.
    Fraction,
    /// 1–5.
    Five,
    /// 0–10.
    Ten,
    /// 0–100.
    Hundred,
}

/// Stars and scale of a `RATING`-style value (see the module documentation); `None`
/// for 0, negative, too large and unreadable values.
fn rating_text(text: &str) -> Option<(u8, Scale)> {
    let t = text.trim();
    let v = t
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.0)?;
    let (scale, per_star) = if t.contains('.') && v <= 1.0 {
        (Scale::Fraction, 0.2)
    } else if v <= 5.0 {
        (Scale::Five, 1.0)
    } else if v <= 10.0 {
        (Scale::Ten, 2.0)
    } else if v <= 100.0 {
        (Scale::Hundred, 20.0)
    } else {
        return None;
    };
    Some((stars(v / per_star), scale))
}

/// Stars of an `FMPS_Rating` value (0.0–1.0; 0 is unrated).
fn fmps_rating(text: &str) -> Option<u8> {
    let v = text.trim().parse::<f64>().ok()?;
    (v > 0.0 && v <= 1.0).then(|| stars(v * 5.0))
}

/// A play count text: a whole number, or a fraction cut to whole plays; at least 1
/// and within `u32`.
fn plays_text(text: &str) -> Option<u32> {
    let t = text.trim();
    let n = match t.parse::<u64>() {
        Ok(n) => n,
        Err(_) => {
            let v = t
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite() && *v >= 0.0)?;
            v.trunc() as u64
        }
    };
    u32::try_from(n).ok().filter(|&n| n > 0)
}

/// A big-endian counter of any length (ID3v2 grows it past 4 bytes when needed): at
/// least 1 and within `u32`.
fn counter(bytes: &[u8]) -> Option<u32> {
    let mut n = 0u64;
    for &b in bytes {
        n = n.checked_mul(256)?.checked_add(u64::from(b))?;
    }
    u32::try_from(n).ok().filter(|&n| n > 0)
}

/// `stars` (1–5) as text on `scale`.
fn format_rating(stars: u8, scale: Scale) -> String {
    match scale {
        Scale::Fraction => format!("{:.1}", f64::from(stars) / 5.0),
        Scale::Five => stars.to_string(),
        Scale::Ten => (u16::from(stars) * 2).to_string(),
        Scale::Hundred => (u16::from(stars) * 20).to_string(),
    }
}

/// The scale a `RATING`-style item holding `old` is rewritten in: the one its first
/// readable value shows when that reads back the same (1–5, 0–100, 0.0–1.0), else
/// 0–100.
fn rewrite_scale(old: &str) -> Scale {
    match old.split('\0').find_map(rating_text) {
        Some((_, s @ (Scale::Fraction | Scale::Five | Scale::Hundred))) => s,
        _ => Scale::Hundred,
    }
}

/// What a text item holds, by its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    /// `FMPS_Rating`.
    FmpsRating,
    /// `RATING`, or `RATING:<e-mail>`.
    Rating { email: bool },
    /// `FMPS_Playcount`.
    FmpsPlays,
    /// `PLAYCOUNT`, `PLAY_COUNT`, `PLAY_COUNTER` (0–2), or `PLAYCOUNT:<e-mail>` (3).
    Plays(u8),
}

/// The play count names without e-mail, in reading order.
const PLAY_NAMES: [&str; 3] = ["PLAYCOUNT", "PLAY_COUNT", "PLAY_COUNTER"];

/// The plain `RATING` item, which the format's own convention uses.
const PLAIN_RATING: Role = Role::Rating { email: false };
/// The plain `PLAYCOUNT` item, which the format's own convention uses.
const PLAIN_PLAYS: Role = Role::Plays(0);

/// The role of a text item called `name`.
fn role(name: &str) -> Option<Role> {
    let name = name.trim();
    let prefixed = |prefix: &str| {
        name.len() > prefix.len()
            && name
                .get(..prefix.len())
                .is_some_and(|p| p.eq_ignore_ascii_case(prefix))
    };
    if name.eq_ignore_ascii_case("FMPS_RATING") {
        Some(Role::FmpsRating)
    } else if name.eq_ignore_ascii_case("RATING") {
        Some(PLAIN_RATING)
    } else if prefixed("RATING:") {
        Some(Role::Rating { email: true })
    } else if name.eq_ignore_ascii_case("FMPS_PLAYCOUNT") {
        Some(Role::FmpsPlays)
    } else if let Some(i) = PLAY_NAMES.iter().position(|n| n.eq_ignore_ascii_case(name)) {
        Some(Role::Plays(i as u8))
    } else if prefixed("PLAYCOUNT:") {
        Some(Role::Plays(3))
    } else {
        None
    }
}

impl Role {
    /// Rank among the conventions of its value (lower wins): `POPM` ratings and `PCNT`
    /// rank 0, `POPM` counters 1, the MP4 `rate` atom [`RANK_RATE`].
    fn rank(self) -> u8 {
        match self {
            Role::FmpsRating => 1,
            Role::Rating { email } => 2 + u8::from(email),
            Role::FmpsPlays => 2,
            Role::Plays(i) => 3 + i,
        }
    }
}

const RANK_RATE: u8 = 4;
/// The MP4 rating atom some taggers write.
const RATE: [u8; 4] = *b"rate";

// ---- reading ----

/// A value found in a tag; a lower rank (convention, then preference or position)
/// wins.
struct Hit {
    rank: (u8, usize),
    value: u32,
    item: String,
}

/// The best rating and play count of one tag.
#[derive(Default)]
struct Found {
    rating: Option<Hit>,
    plays: Option<Hit>,
}

fn offer(
    slot: &mut Option<Hit>,
    rank: (u8, usize),
    value: Option<u32>,
    item: impl FnOnce() -> String,
) {
    let Some(value) = value else {
        return;
    };
    if slot.as_ref().is_none_or(|h| rank < h.rank) {
        *slot = Some(Hit {
            rank,
            value,
            item: item(),
        });
    }
}

impl Found {
    fn rating(&mut self, rank: (u8, usize), stars: Option<u8>, item: impl FnOnce() -> String) {
        offer(&mut self.rating, rank, stars.map(u32::from), item);
    }

    fn plays(&mut self, rank: (u8, usize), plays: Option<u32>, item: impl FnOnce() -> String) {
        offer(&mut self.plays, rank, plays, item);
    }

    /// A text item called `name` with `values`, at `position` in its tag.
    fn text<'v>(
        &mut self,
        name: &str,
        mut values: impl Iterator<Item = &'v str>,
        position: usize,
        item: impl FnOnce() -> String,
    ) {
        let Some(role) = role(name) else {
            return;
        };
        let rank = (role.rank(), position);
        match role {
            Role::FmpsRating => self.rating(rank, values.find_map(fmps_rating), item),
            Role::Rating { .. } => {
                let stars = values.find_map(|v| rating_text(v).map(|(s, _)| s));
                self.rating(rank, stars, item);
            }
            Role::FmpsPlays | Role::Plays(_) => self.plays(rank, values.find_map(plays_text), item),
        }
    }
}

/// The best values of one tag (`None` for the read-only generic tags, which hold none).
fn scan(tag: &Native) -> Option<(TagKind, Found)> {
    let mut f = Found::default();
    let kind = match tag {
        Native::Id3v2(t) => {
            for (i, frame) in t.into_iter().enumerate() {
                match frame {
                    Frame::Popularimeter(p) => {
                        let (order, bytes) =
                            known(&p.email).unwrap_or((KNOWN_PLAYERS.len() + i, Bytes::Wmp));
                        let item = || format!("POPM:{}", p.email);
                        f.rating((0, order), popm_stars(p.rating, bytes), item);
                        let count = u32::try_from(p.counter).ok().filter(|&c| c > 0);
                        f.plays((1, order), count, item);
                    }
                    Frame::Binary(b) if b.id().as_str() == "PCNT" => {
                        f.plays((0, i), counter(&b.data), || "PCNT".into());
                    }
                    Frame::UserText(u) => {
                        let item = || format!("TXXX:{}", u.description);
                        f.text(&u.description, u.content.split('\0'), i, item);
                    }
                    _ => {}
                }
            }
            TagKind::Id3v2
        }
        Native::Vorbis(vc) => {
            for (i, (key, value)) in vc.items().enumerate() {
                f.text(key, std::iter::once(value), i, || key.to_string());
            }
            TagKind::Vorbis
        }
        Native::Ape(ape) => {
            for (i, item) in ape.into_iter().enumerate() {
                if let ItemValue::Text(value) = item.value() {
                    f.text(item.key(), value.split('\0'), i, || item.key().to_string());
                }
            }
            TagKind::Ape
        }
        Native::Mp4(ilst) => {
            for (i, atom) in ilst.into_iter().enumerate() {
                let texts: Vec<String> = atom.data().filter_map(native::data_text).collect();
                match atom.ident() {
                    AtomIdent::Freeform { mean, name } => {
                        let item = || format!("----:{mean}:{name}");
                        f.text(name, texts.iter().map(String::as_str), i, item);
                    }
                    AtomIdent::Fourcc(RATE) => {
                        let stars = texts.iter().find_map(|v| rating_text(v).map(|(s, _)| s));
                        f.rating((RANK_RATE, i), stars, || "rate".into());
                    }
                    AtomIdent::Fourcc(_) => {}
                }
            }
            TagKind::Mp4
        }
        Native::Generic(_) => return None,
    };
    Some((kind, f))
}

/// The values of a file's tags (primary first): per value, the first tag with one.
fn collect<'a>(tags: impl IntoIterator<Item = &'a Native>) -> TagStats {
    let mut out = TagStats::default();
    for tag in tags {
        let Some((kind, found)) = scan(tag) else {
            continue;
        };
        if let (None, Some(h)) = (out.rating, found.rating) {
            out.rating = u8::try_from(h.value).ok();
            out.rating_source = Some(Source {
                tag: kind,
                item: h.item,
            });
        }
        if let (None, Some(h)) = (out.play_count, found.plays) {
            out.play_count = Some(h.value);
            out.play_count_source = Some(Source {
                tag: kind,
                item: h.item,
            });
        }
    }
    out
}

// ---- writing ----

/// The values an [`Edit::Stats`] writes: `None` keeps, 0 removes.
#[derive(Clone, Copy, Debug)]
struct Target {
    rating: Option<u8>,
    plays: Option<u32>,
}

/// What happens to an item.
#[derive(Debug, PartialEq, Eq)]
enum Change {
    Keep,
    Set(String),
    Remove,
}

impl Target {
    /// The new text of an item of `role` that holds `old`.
    fn text(self, role: Role, old: &str) -> Change {
        match role {
            Role::FmpsRating | Role::Rating { .. } => match self.rating {
                None => Change::Keep,
                Some(0) => Change::Remove,
                Some(n) if role == Role::FmpsRating => {
                    Change::Set(format_rating(n, Scale::Fraction))
                }
                Some(n) => Change::Set(format_rating(n, rewrite_scale(old))),
            },
            Role::FmpsPlays | Role::Plays(_) => match self.plays {
                None => Change::Keep,
                Some(0) => Change::Remove,
                Some(p) => Change::Set(p.to_string()),
            },
        }
    }

    /// The rating to add in the format's own convention when it is missing.
    fn new_rating(self) -> Option<u8> {
        self.rating.filter(|&n| n > 0)
    }

    /// The play count to add in the format's own convention when it is missing.
    fn new_plays(self) -> Option<u32> {
        self.plays.filter(|&p| p > 0)
    }

    /// Whether a value is removed.
    fn clears(self) -> bool {
        self.rating == Some(0) || self.plays == Some(0)
    }
}

/// Applies an [`Edit::Stats`] to a primary tag (see the module documentation):
/// `rating` above 5 is taken as 5. Returns whether the tag changed.
pub(crate) fn apply(
    tag: &mut Native,
    rating: Option<u8>,
    plays: Option<u32>,
) -> Result<bool, String> {
    let to = Target {
        rating: rating.map(|r| r.min(5)),
        plays,
    };
    if to.rating.is_none() && to.plays.is_none() {
        return Ok(false);
    }
    match tag {
        Native::Id3v2(t) => Ok(apply_id3v2(t, to)),
        Native::Vorbis(vc) => Ok(apply_vorbis(vc, to)),
        Native::Ape(ape) => apply_ape(ape, to),
        Native::Mp4(ilst) => Ok(apply_mp4(ilst, to)),
        Native::Generic(_) => Err(t!("tagedit.read_only_format").into()),
    }
}

fn frame_id(id: &'static str) -> FrameId<'static> {
    FrameId::Valid(Cow::Borrowed(id))
}

fn apply_id3v2(t: &mut Id3v2Tag, to: Target) -> bool {
    let mut changed = false;
    let mut has_wmp = false;
    // Taken out and put back (at the end), the other frames keeping their order.
    let popm: Vec<PopularimeterFrame<'static>> = (&*t)
        .into_iter()
        .filter_map(|f| match f {
            Frame::Popularimeter(p) => Some(p.clone()),
            _ => None,
        })
        .collect();
    t.retain(|f| !matches!(f, Frame::Popularimeter(_)));
    for mut p in popm {
        let wmp = p.email.trim().eq_ignore_ascii_case(WMP_EMAIL);
        has_wmp |= wmp;
        let before = (p.rating, p.counter);
        match to.rating {
            Some(0) => p.rating = 0,
            Some(n) if wmp || p.rating != 0 => p.rating = popm_byte(n, bytes_of(&p.email)),
            _ => {}
        }
        match to.plays {
            Some(0) => p.counter = 0,
            Some(c) if wmp || p.counter != 0 => p.counter = u64::from(c),
            _ => {}
        }
        if to.clears() && p.rating == 0 && p.counter == 0 {
            // Nothing left in the frame.
            changed = true;
            continue;
        }
        changed |= (p.rating, p.counter) != before;
        t.insert(Frame::Popularimeter(p));
    }
    if let (false, Some(n)) = (has_wmp, to.new_rating()) {
        let count = to.new_plays().map_or(0, u64::from);
        let byte = popm_byte(n, Bytes::Wmp);
        let popm = PopularimeterFrame::new(WMP_EMAIL.to_string(), byte, count);
        t.insert(Frame::Popularimeter(popm));
        changed = true;
    }
    let pcnt = frame_id("PCNT");
    let (has_pcnt, old_count) = match t.get(&pcnt) {
        Some(Frame::Binary(b)) => (true, counter(&b.data)),
        other => (other.is_some(), None),
    };
    match to.plays {
        Some(0) if has_pcnt => {
            t.retain(|f| f.id() != &pcnt);
            changed = true;
        }
        Some(0) | None => {}
        // A counter of the same value stays, whatever its length.
        Some(c) if old_count == Some(c) => {}
        Some(c) => {
            // PCNT is one per tag: this replaces the old one.
            let data = c.to_be_bytes().to_vec();
            t.insert(Frame::Binary(BinaryFrame::new(pcnt, data)));
            changed = true;
        }
    }
    let texts: Vec<ExtendedTextFrame<'static>> = (&*t)
        .into_iter()
        .filter_map(|f| match f {
            Frame::UserText(u) if role(&u.description).is_some() => Some(u.clone()),
            _ => None,
        })
        .collect();
    if !texts.is_empty() {
        t.retain(|f| !matches!(f, Frame::UserText(u) if role(&u.description).is_some()));
        for mut u in texts {
            let Some(r) = role(&u.description) else {
                continue;
            };
            match to.text(r, &u.content) {
                Change::Keep => {}
                Change::Set(v) => {
                    changed |= v != u.content;
                    u.content = v;
                }
                Change::Remove => {
                    changed = true;
                    continue;
                }
            }
            t.insert(Frame::UserText(u));
        }
    }
    changed
}

fn apply_vorbis(vc: &mut VorbisComments, to: Target) -> bool {
    let mut changed = false;
    let (mut has_rating, mut has_plays) = (false, false);
    let items: Vec<(String, String)> = vc.take_items().collect();
    for (key, value) in items {
        let Some(r) = role(&key) else {
            vc.push(key, value);
            continue;
        };
        has_rating |= r == PLAIN_RATING;
        has_plays |= r == PLAIN_PLAYS;
        match to.text(r, &value) {
            Change::Keep => vc.push(key, value),
            Change::Set(v) => {
                changed |= v != value;
                vc.push(key, v);
            }
            Change::Remove => changed = true,
        }
    }
    if let (false, Some(n)) = (has_rating, to.new_rating()) {
        vc.push("RATING".into(), format_rating(n, Scale::Hundred));
        changed = true;
    }
    if let (false, Some(p)) = (has_plays, to.new_plays()) {
        vc.push("PLAYCOUNT".into(), p.to_string());
        changed = true;
    }
    changed
}

fn ape_text(key: String, value: String) -> Result<ApeItem, String> {
    ApeItem::new(key, ItemValue::Text(value)).map_err(native::write_err)
}

fn apply_ape(ape: &mut ApeTag, to: Target) -> Result<bool, String> {
    let mut changed = false;
    let (mut has_rating, mut has_plays) = (false, false);
    let items: Vec<(String, Role, String)> = (&*ape)
        .into_iter()
        .filter_map(|item| match item.value() {
            ItemValue::Text(v) => Some((item.key().to_string(), role(item.key())?, v.clone())),
            _ => None,
        })
        .collect();
    for (key, r, value) in items {
        has_rating |= r == PLAIN_RATING;
        has_plays |= r == PLAIN_PLAYS;
        match to.text(r, &value) {
            Change::Keep => {}
            Change::Set(v) if v == value => {}
            Change::Set(v) => {
                ape.insert(ape_text(key, v)?);
                changed = true;
            }
            Change::Remove => {
                ape.remove(&key);
                changed = true;
            }
        }
    }
    if let (false, Some(n)) = (has_rating, to.new_rating()) {
        ape.insert(ape_text("Rating".into(), format_rating(n, Scale::Hundred))?);
        changed = true;
    }
    if let (false, Some(p)) = (has_plays, to.new_plays()) {
        ape.insert(ape_text("PlayCount".into(), p.to_string())?);
        changed = true;
    }
    Ok(changed)
}

/// The role of an MP4 atom: freeform atoms by name, `rate` as a rating with guessed
/// scale.
fn mp4_role(atom: &Atom<'_>) -> Option<Role> {
    match atom.ident() {
        AtomIdent::Freeform { name, .. } => role(name),
        AtomIdent::Fourcc(RATE) => Some(Role::Rating { email: true }),
        AtomIdent::Fourcc(_) => None,
    }
}

fn itunes(name: &'static str) -> AtomIdent<'static> {
    AtomIdent::Freeform {
        mean: Cow::Borrowed(native::ITUNES),
        name: Cow::Borrowed(name),
    }
}

fn apply_mp4(ilst: &mut Ilst, to: Target) -> bool {
    let mut changed = false;
    let (mut has_rating, mut has_plays) = (false, false);
    let atoms: Vec<Atom<'static>> = (&*ilst)
        .into_iter()
        .filter(|a| mp4_role(a).is_some())
        .cloned()
        .collect();
    ilst.retain(|a| mp4_role(a).is_none());
    for atom in atoms {
        let Some(r) = mp4_role(&atom) else {
            continue;
        };
        let rate = matches!(atom.ident(), AtomIdent::Fourcc(RATE));
        // `rate` has the role of `RATING:<e-mail>`, never that of the plain item.
        has_rating |= r == PLAIN_RATING;
        has_plays |= r == PLAIN_PLAYS;
        let texts: Vec<String> = atom.data().filter_map(native::data_text).collect();
        match to.text(r, &texts.join("\0")) {
            Change::Keep => ilst.insert(atom),
            Change::Set(v) => {
                // An integer `rate` atom stays one.
                let data = match (atom.data().next(), v.parse::<u32>()) {
                    (Some(AtomData::UnsignedInteger(_)), Ok(n)) if rate => {
                        AtomData::UnsignedInteger(n)
                    }
                    (Some(AtomData::SignedInteger(_)), Ok(n)) if rate => {
                        AtomData::SignedInteger(i32::try_from(n).unwrap_or(i32::MAX))
                    }
                    _ => AtomData::UTF8(v),
                };
                changed |= !atom.data().eq(std::iter::once(&data));
                ilst.insert(Atom::new(atom.ident().clone().into_owned(), data));
            }
            Change::Remove => changed = true,
        }
    }
    if let (false, Some(n)) = (has_rating, to.new_rating()) {
        let data = AtomData::UTF8(format_rating(n, Scale::Hundred));
        ilst.insert(Atom::new(itunes("RATING"), data));
        changed = true;
    }
    if let (false, Some(p)) = (has_plays, to.new_plays()) {
        ilst.insert(Atom::new(
            itunes("PLAYCOUNT"),
            AtomData::UTF8(p.to_string()),
        ));
        changed = true;
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popm_bytes_follow_the_player_mappings() {
        for (byte, want) in [
            (0, None),
            (1, Some(1)),
            (31, Some(1)),
            (32, Some(2)),
            (64, Some(2)),
            (95, Some(2)),
            (96, Some(3)),
            (128, Some(3)),
            (159, Some(3)),
            (160, Some(4)),
            (196, Some(4)),
            (223, Some(4)),
            (224, Some(5)),
            (255, Some(5)),
        ] {
            assert_eq!(popm_stars(byte, Bytes::Wmp), want, "{byte}");
        }
        for (byte, want) in [
            (0, None),
            (1, Some(1)),
            (51, Some(1)),
            (76, Some(1)),
            (77, Some(2)),
            (102, Some(2)),
            (153, Some(3)),
            (204, Some(4)),
            (229, Some(4)),
            (230, Some(5)),
            (255, Some(5)),
        ] {
            assert_eq!(popm_stars(byte, Bytes::Linear), want, "{byte}");
        }
        let wmp: Vec<u8> = (0..=5).map(|n| popm_byte(n, Bytes::Wmp)).collect();
        assert_eq!(wmp, [0, 1, 64, 128, 196, 255]);
        let linear: Vec<u8> = (0..=5).map(|n| popm_byte(n, Bytes::Linear)).collect();
        assert_eq!(linear, [0, 51, 102, 153, 204, 255]);
        assert_eq!(popm_byte(9, Bytes::Wmp), 255);
        assert_eq!(popm_byte(9, Bytes::Linear), 255);
        for n in 1..=5 {
            for bytes in [Bytes::Wmp, Bytes::Linear] {
                assert_eq!(popm_stars(popm_byte(n, bytes), bytes), Some(n));
            }
        }
        assert_eq!(known(" musicbee "), Some((1, Bytes::Wmp)));
        assert_eq!(
            known("windows media player 9 series"),
            Some((0, Bytes::Wmp))
        );
        assert_eq!(bytes_of("traktor@native-instruments.de"), Bytes::Linear);
        assert_eq!(bytes_of("someone@example.com"), Bytes::Wmp);
        assert_eq!(known("someone@example.com"), None);
    }

    #[test]
    fn rating_scales_are_guessed() {
        use Scale::*;
        for (text, want) in [
            ("1", Some((1, Five))),
            ("3", Some((3, Five))),
            (" 5 ", Some((5, Five))),
            ("4.5", Some((5, Five))),
            ("2.4", Some((2, Five))),
            ("6", Some((3, Ten))),
            ("7", Some((4, Ten))),
            ("8", Some((4, Ten))),
            ("9", Some((5, Ten))),
            ("10", Some((5, Ten))),
            ("11", Some((1, Hundred))),
            ("20", Some((1, Hundred))),
            ("29", Some((1, Hundred))),
            ("30", Some((2, Hundred))),
            ("50", Some((3, Hundred))),
            ("60", Some((3, Hundred))),
            ("70", Some((4, Hundred))),
            ("80", Some((4, Hundred))),
            ("90", Some((5, Hundred))),
            ("100", Some((5, Hundred))),
            ("0.1", Some((1, Fraction))),
            ("0.2", Some((1, Fraction))),
            ("0.5", Some((3, Fraction))),
            ("0.6", Some((3, Fraction))),
            ("0.8", Some((4, Fraction))),
            ("1.0", Some((5, Fraction))),
            ("0", None),
            ("0.0", None),
            ("-3", None),
            ("101", None),
            ("255", None),
            ("", None),
            ("  ", None),
            ("four", None),
            ("4/5", None),
            ("NaN", None),
            ("inf", None),
        ] {
            assert_eq!(rating_text(text), want, "{text:?}");
        }
    }

    #[test]
    fn fmps_counts_and_counters_parse() {
        for (text, want) in [
            ("0.2", Some(1)),
            ("0.4", Some(2)),
            ("0.5", Some(3)),
            ("0.6", Some(3)),
            ("0.75", Some(4)),
            ("1", Some(5)),
            ("1.0", Some(5)),
            ("0.01", Some(1)),
            ("0", None),
            ("1.2", None),
            ("-0.4", None),
            ("x", None),
            ("NaN", None),
        ] {
            assert_eq!(fmps_rating(text), want, "{text:?}");
        }
        for (text, want) in [
            ("12", Some(12)),
            (" 7 ", Some(7)),
            ("+3", Some(3)),
            ("12.0", Some(12)),
            ("12.9", Some(12)),
            ("4294967295", Some(u32::MAX)),
            ("4294967296", None),
            ("1e30", None),
            ("0", None),
            ("0.5", None),
            ("-3", None),
            ("-0", None),
            ("abc", None),
            ("", None),
            ("inf", None),
        ] {
            assert_eq!(plays_text(text), want, "{text:?}");
        }
        assert_eq!(counter(&[0, 0, 0, 42]), Some(42));
        assert_eq!(counter(&[0, 0, 1, 0]), Some(256));
        assert_eq!(counter(&[0, 0xFF, 0xFF, 0xFF, 0xFF]), Some(u32::MAX));
        assert_eq!(counter(&[1, 0, 0, 0, 0]), None);
        assert_eq!(counter(&[0, 0, 0, 0, 0, 0, 0, 0, 9]), Some(9));
        assert_eq!(counter(&[1, 0, 0, 0, 0, 0, 0, 0, 0]), None);
        assert_eq!(counter(&[0, 0, 0, 0]), None);
        assert_eq!(counter(&[5]), Some(5));
        assert_eq!(counter(&[]), None);
    }

    #[test]
    fn written_ratings_read_back() {
        for n in 1..=5 {
            for scale in [Scale::Fraction, Scale::Five, Scale::Hundred] {
                let text = format_rating(n, scale);
                assert_eq!(rating_text(&text), Some((n, scale)), "{text}");
                assert_eq!(rewrite_scale(&text), scale);
            }
            assert_eq!(fmps_rating(&format_rating(n, Scale::Fraction)), Some(n));
        }
        assert_eq!(format_rating(4, Scale::Ten), "8");
        assert_eq!(format_rating(3, Scale::Fraction), "0.6");
        // 0–10, unreadable values and gaps go to 0–100; the first readable value counts.
        assert_eq!(rewrite_scale("8"), Scale::Hundred);
        assert_eq!(rewrite_scale("x"), Scale::Hundred);
        assert_eq!(rewrite_scale(""), Scale::Hundred);
        assert_eq!(rewrite_scale("x\x004"), Scale::Five);
    }

    #[test]
    fn item_names_have_roles() {
        for (name, want) in [
            ("FMPS_Rating", Some(Role::FmpsRating)),
            ("fmps_rating", Some(Role::FmpsRating)),
            ("RATING", Some(PLAIN_RATING)),
            (" Rating ", Some(PLAIN_RATING)),
            (
                "rating:user@example.com",
                Some(Role::Rating { email: true }),
            ),
            ("RATING:", None),
            ("FMPS_Playcount", Some(Role::FmpsPlays)),
            ("PLAYCOUNT", Some(PLAIN_PLAYS)),
            ("PlayCount", Some(PLAIN_PLAYS)),
            ("play_count", Some(Role::Plays(1))),
            ("PLAY_COUNTER", Some(Role::Plays(2))),
            ("playcount:user@example.com", Some(Role::Plays(3))),
            ("FMPS_Rating_User", None),
            ("RATINGS", None),
            ("PLAYCOUNTS", None),
            ("MOOD", None),
            ("Çalma", None),
        ] {
            assert_eq!(role(name), want, "{name:?}");
        }
        let ranks: Vec<u8> = [Role::FmpsRating, PLAIN_RATING, Role::Rating { email: true }]
            .iter()
            .map(|r| r.rank())
            .chain([RANK_RATE])
            .collect();
        assert_eq!(ranks, [1, 2, 3, 4]);
        let ranks: Vec<u8> = [
            Role::FmpsPlays,
            Role::Plays(0),
            Role::Plays(1),
            Role::Plays(2),
            Role::Plays(3),
        ]
        .iter()
        .map(|r| r.rank())
        .collect();
        assert_eq!(ranks, [2, 3, 4, 5, 6]);
    }

    fn stats(rating: Option<u8>, play_count: Option<u32>) -> TagStats {
        TagStats {
            rating,
            play_count,
            ..TagStats::default()
        }
    }

    #[test]
    fn merge_policies() {
        use MergePolicy::*;
        let tag = stats(Some(4), Some(10));
        // The library has nothing: every policy takes the tags.
        for p in [FillMissing, TagsWin, KeepHigher] {
            assert_eq!(merge(0, 0, &tag, p), (4, 10), "{p:?}");
        }
        assert_eq!(merge(2, 3, &tag, FillMissing), (2, 3));
        assert_eq!(merge(2, 0, &tag, FillMissing), (2, 10));
        assert_eq!(merge(0, 3, &tag, FillMissing), (4, 3));
        assert_eq!(merge(2, 3, &tag, TagsWin), (4, 10));
        assert_eq!(merge(2, 30, &tag, TagsWin), (4, 10));
        assert_eq!(merge(2, 3, &tag, KeepHigher), (2, 10));
        assert_eq!(merge(2, 30, &tag, KeepHigher), (2, 30));
        assert_eq!(merge(0, 30, &tag, KeepHigher), (4, 30));
        // What the tags lack never changes the library.
        let empty = TagStats::default();
        for p in [FillMissing, TagsWin, KeepHigher] {
            assert_eq!(merge(3, 7, &empty, p), (3, 7), "{p:?}");
            assert_eq!(merge(0, 0, &empty, p), (0, 0), "{p:?}");
        }
        // Zeros and out-of-range values from hand-made stats.
        let odd = stats(Some(0), Some(0));
        assert_eq!(merge(3, 7, &odd, TagsWin), (3, 7));
        assert_eq!(merge(0, 0, &stats(Some(9), None), FillMissing), (5, 0));
        assert_eq!(merge(9, 0, &empty, FillMissing), (5, 0));
        // Idempotent: a second import changes nothing more.
        for p in [FillMissing, TagsWin, KeepHigher] {
            let (r, n) = merge(2, 30, &tag, p);
            assert_eq!(merge(r, n, &tag, p), (r, n), "{p:?}");
        }
    }

    fn txxx(desc: &str, value: &str) -> Frame<'static> {
        Frame::UserText(ExtendedTextFrame::new(
            lofty::TextEncoding::UTF8,
            desc.into(),
            value.into(),
        ))
    }

    fn popm(email: &str, rating: u8, counter: u64) -> Frame<'static> {
        Frame::Popularimeter(PopularimeterFrame::new(email.into(), rating, counter))
    }

    fn pcnt(data: &[u8]) -> Frame<'static> {
        Frame::Binary(BinaryFrame::new(frame_id("PCNT"), data.to_vec()))
    }

    fn id3(frames: Vec<Frame<'static>>) -> Native {
        let mut t = Id3v2Tag::new();
        for f in frames {
            t.insert(f);
        }
        Native::Id3v2(t)
    }

    fn source(tag: TagKind, item: &str) -> Option<Source> {
        Some(Source {
            tag,
            item: item.into(),
        })
    }

    fn read(tags: &[Native]) -> TagStats {
        collect(tags)
    }

    #[test]
    fn id3v2_priorities() {
        let unknown = "someone@example.com";
        // Known players first, in list order; zero ratings do not count.
        let tag = id3(vec![
            popm(unknown, 255, 0),
            popm("MusicBee", 64, 0),
            popm(WMP_EMAIL, 128, 0),
            popm("no@email", 0, 0),
        ]);
        let s = read(&[tag]);
        assert_eq!(s.rating, Some(3));
        assert_eq!(
            s.rating_source,
            source(TagKind::Id3v2, "POPM:Windows Media Player 9 Series")
        );
        assert_eq!(s.play_count, None);
        let s = read(&[id3(vec![popm(unknown, 255, 0), popm("MusicBee", 64, 0)])]);
        assert_eq!(
            (s.rating, s.rating_source),
            (Some(2), source(TagKind::Id3v2, "POPM:MusicBee"))
        );
        let s = read(&[id3(vec![popm(WMP_EMAIL, 0, 0), popm("MusicBee", 196, 0)])]);
        assert_eq!(s.rating, Some(4));
        // Unknown players: the first frame of the tag.
        let s = read(&[id3(vec![popm("b@x", 196, 0), popm("a@x", 64, 0)])]);
        assert_eq!(
            (s.rating, s.rating_source),
            (Some(4), source(TagKind::Id3v2, "POPM:b@x"))
        );
        // Linear players.
        let s = read(&[id3(vec![popm("quodlibet@lists.sacredchao.net", 153, 0)])]);
        assert_eq!(s.rating, Some(3));
        // POPM before FMPS_Rating before RATING.
        let texts = || vec![txxx("RATING", "2"), txxx("FMPS_Rating", "0.6")];
        let mut frames = texts();
        frames.push(popm(unknown, 255, 0));
        assert_eq!(read(&[id3(frames)]).rating, Some(5));
        let s = read(&[id3(texts())]);
        assert_eq!(
            (s.rating, s.rating_source),
            (Some(3), source(TagKind::Id3v2, "TXXX:FMPS_Rating"))
        );
        let s = read(&[id3(vec![txxx("RATING", "2"), txxx("FMPS_Rating", "1.5")])]);
        assert_eq!(
            (s.rating, s.rating_source),
            (Some(2), source(TagKind::Id3v2, "TXXX:RATING"))
        );
        // Play counts: PCNT, POPM counters, FMPS, PLAYCOUNT.
        let frames = || {
            vec![
                txxx("PLAYCOUNT", "4"),
                txxx("FMPS_Playcount", "5.5"),
                popm(unknown, 0, 6),
                popm("MusicBee", 0, 7),
            ]
        };
        let mut all = frames();
        all.push(pcnt(&[0, 0, 0, 8]));
        let s = read(&[id3(all)]);
        assert_eq!(
            (s.play_count, s.play_count_source),
            (Some(8), source(TagKind::Id3v2, "PCNT"))
        );
        assert_eq!(s.rating, None);
        let s = read(&[id3(frames())]);
        assert_eq!(
            (s.play_count, s.play_count_source),
            (Some(7), source(TagKind::Id3v2, "POPM:MusicBee"))
        );
        let s = read(&[id3(frames().into_iter().take(2).collect())]);
        assert_eq!(s.play_count, Some(5));
        let s = read(&[id3(vec![txxx("PLAYCOUNT", "4"), pcnt(&[0, 0, 0, 0])])]);
        assert_eq!(s.play_count, Some(4), "a zero PCNT is no count");
        // A multi-value TXXX: the first readable value.
        let s = read(&[id3(vec![txxx("RATING", "great\x0080")])]);
        assert_eq!(s.rating, Some(4));
    }

    #[test]
    fn text_tags_and_tag_order() {
        let mut vc = VorbisComments::new();
        for (k, v) in [
            ("rating:user@example.com", "0.2"),
            ("PLAY_COUNTER", "3"),
            ("Rating", "80"),
            ("PLAYCOUNT:user@example.com", "1"),
            ("play_count", "4"),
        ] {
            vc.push(k.into(), v.into());
        }
        let s = read(&[Native::Vorbis(vc.clone())]);
        assert_eq!(
            (s.rating, s.rating_source),
            (Some(4), source(TagKind::Vorbis, "Rating"))
        );
        assert_eq!(
            (s.play_count, s.play_count_source),
            (Some(4), source(TagKind::Vorbis, "play_count"))
        );
        // The primary tag wins per value; others fill in.
        let mut primary = VorbisComments::new();
        primary.push("PLAYCOUNT".into(), "9".into());
        let s = read(&[Native::Vorbis(primary), Native::Vorbis(vc)]);
        assert_eq!((s.rating, s.play_count), (Some(4), Some(9)));
        let mut ape = ApeTag::new();
        ape.insert(ApeItem::new("Rating".into(), ItemValue::Text("x\x0060".into())).expect("item"));
        let mut ilst = Ilst::new();
        ilst.insert(Atom::new(
            AtomIdent::Fourcc(RATE),
            AtomData::UnsignedInteger(40),
        ));
        let s = read(&[Native::Mp4(ilst), Native::Ape(ape)]);
        assert_eq!(
            (s.rating, s.rating_source),
            (Some(2), source(TagKind::Mp4, "rate"))
        );
        let generic = Native::Generic(lofty::tag::Tag::new(lofty::tag::TagType::Id3v1));
        assert_eq!(read(&[generic]), TagStats::default());
    }

    fn target(rating: Option<u8>, plays: Option<u32>) -> Target {
        Target { rating, plays }
    }

    fn frames(tag: &Native) -> Vec<String> {
        let Native::Id3v2(t) = tag else {
            return Vec::new();
        };
        let mut out: Vec<String> = t
            .into_iter()
            .map(|f| match f {
                Frame::Popularimeter(p) => format!("POPM {} {} {}", p.email, p.rating, p.counter),
                Frame::Binary(b) => format!("{} {:?}", b.id().as_str(), b.data),
                Frame::UserText(u) => format!("TXXX {}={}", u.description, u.content),
                other => other.id_str().to_string(),
            })
            .collect();
        out.sort();
        out
    }

    #[test]
    fn id3v2_writes() {
        let mut tag = id3(vec![
            popm("MusicBee", 64, 0),
            popm("traktor@native-instruments.de", 102, 3),
            popm("other@example.com", 0, 0),
            txxx("FMPS_Rating", "0.4"),
            txxx("RATING", "2"),
            txxx("FMPS_Playcount", "3"),
            txxx("MOOD", "calm"),
        ]);
        assert_eq!(apply(&mut tag, Some(5), Some(10)), Ok(true));
        assert_eq!(
            frames(&tag),
            [
                "PCNT [0, 0, 0, 10]",
                "POPM MusicBee 255 0",
                "POPM Windows Media Player 9 Series 255 10",
                "POPM other@example.com 0 0",
                "POPM traktor@native-instruments.de 255 10",
                "TXXX FMPS_Playcount=10",
                "TXXX FMPS_Rating=1.0",
                "TXXX MOOD=calm",
                "TXXX RATING=5",
            ]
        );
        let s = read(std::slice::from_ref(&tag));
        assert_eq!((s.rating, s.play_count), (Some(5), Some(10)));
        // The same values again change nothing.
        assert_eq!(apply(&mut tag, Some(5), Some(10)), Ok(false));
        assert_eq!(apply(&mut tag, None, None), Ok(false));
        // Clearing the rating keeps the counters; empty frames go.
        assert_eq!(apply(&mut tag, Some(0), None), Ok(true));
        assert_eq!(
            frames(&tag),
            [
                "PCNT [0, 0, 0, 10]",
                "POPM Windows Media Player 9 Series 0 10",
                "POPM traktor@native-instruments.de 0 10",
                "TXXX FMPS_Playcount=10",
                "TXXX MOOD=calm",
            ]
        );
        assert_eq!(apply(&mut tag, None, Some(0)), Ok(true));
        assert_eq!(frames(&tag), ["TXXX MOOD=calm"]);
        assert_eq!(apply(&mut tag, Some(0), Some(0)), Ok(false));
        // A play count alone: PCNT, and the counter of an existing WMP frame.
        assert_eq!(apply(&mut tag, None, Some(2)), Ok(true));
        assert_eq!(frames(&tag), ["PCNT [0, 0, 0, 2]", "TXXX MOOD=calm"]);
        assert_eq!(apply(&mut tag, Some(2), None), Ok(true));
        assert!(frames(&tag).contains(&"POPM Windows Media Player 9 Series 64 0".to_string()));
        assert_eq!(apply(&mut tag, None, Some(3)), Ok(true));
        assert!(frames(&tag).contains(&"POPM Windows Media Player 9 Series 64 3".to_string()));
        assert_eq!(apply(&mut tag, Some(9), None), Ok(true), "taken as 5");
        assert_eq!(read(std::slice::from_ref(&tag)).rating, Some(5));
        // A longer counter of the same value stays as it is.
        let mut tag = id3(vec![pcnt(&[0, 0, 0, 0, 7])]);
        assert_eq!(apply(&mut tag, None, Some(7)), Ok(false));
        assert_eq!(frames(&tag), ["PCNT [0, 0, 0, 0, 7]"]);
        assert_eq!(apply(&mut tag, None, Some(8)), Ok(true));
        assert_eq!(frames(&tag), ["PCNT [0, 0, 0, 8]"]);
    }

    fn items(vc: &VorbisComments) -> Vec<(String, String)> {
        vc.items()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn vorbis_writes() {
        let mut vc = VorbisComments::new();
        for (k, v) in [
            ("TITLE", "Song"),
            ("rating", "4"),
            ("FMPS_RATING", "0.8"),
            ("RATING:user@example.com", "0.8"),
            ("PLAY_COUNT", "2"),
        ] {
            vc.push(k.into(), v.into());
        }
        assert!(apply_vorbis(&mut vc, target(Some(2), Some(6))));
        assert_eq!(
            items(&vc),
            pairs(&[
                ("TITLE", "Song"),
                ("rating", "2"),
                ("FMPS_RATING", "0.4"),
                ("RATING:user@example.com", "0.4"),
                ("PLAY_COUNT", "6"),
                ("PLAYCOUNT", "6"),
            ])
        );
        assert!(!apply_vorbis(&mut vc, target(Some(2), Some(6))));
        // 0–10 and unreadable values become 0–100.
        let mut vc = VorbisComments::new();
        vc.push("RATING".into(), "8".into());
        vc.push("RATING".into(), "great".into());
        assert!(apply_vorbis(&mut vc, target(Some(1), None)));
        assert_eq!(items(&vc), pairs(&[("RATING", "20"), ("RATING", "20")]));
        assert!(apply_vorbis(&mut vc, target(Some(0), Some(0))));
        assert!(items(&vc).is_empty());
        assert!(!apply_vorbis(&mut vc, target(Some(0), Some(0))));
        assert!(apply_vorbis(&mut vc, target(Some(3), Some(1))));
        assert_eq!(items(&vc), pairs(&[("RATING", "60"), ("PLAYCOUNT", "1")]));
    }

    #[test]
    fn ape_and_mp4_writes() {
        let mut ape = ApeTag::new();
        ape.insert(ApeItem::new("Title".into(), ItemValue::Text("Song".into())).expect("item"));
        ape.insert(ApeItem::new("PLAY_COUNTER".into(), ItemValue::Text("5".into())).expect("item"));
        assert_eq!(apply_ape(&mut ape, target(Some(4), Some(7))), Ok(true));
        let text = |ape: &ApeTag, key: &str| {
            ape.get(key).and_then(|i| match i.value() {
                ItemValue::Text(t) => Some(t.clone()),
                _ => None,
            })
        };
        assert_eq!(text(&ape, "Rating").as_deref(), Some("80"));
        assert_eq!(text(&ape, "PlayCount").as_deref(), Some("7"));
        assert_eq!(text(&ape, "PLAY_COUNTER").as_deref(), Some("7"));
        assert_eq!(text(&ape, "Title").as_deref(), Some("Song"));
        assert_eq!(apply_ape(&mut ape, target(Some(4), Some(7))), Ok(false));
        assert_eq!(apply_ape(&mut ape, target(Some(0), Some(0))), Ok(true));
        assert_eq!(read(&[Native::Ape(ape.clone())]), TagStats::default());
        assert_eq!(text(&ape, "Title").as_deref(), Some("Song"));

        let mut ilst = Ilst::new();
        ilst.insert(Atom::new(
            AtomIdent::Fourcc(RATE),
            AtomData::UnsignedInteger(3),
        ));
        ilst.insert(Atom::new(
            itunes("FMPS_Rating"),
            AtomData::UTF8("0.6".into()),
        ));
        ilst.insert(Atom::new(
            AtomIdent::Fourcc(*b"\xa9nam"),
            AtomData::UTF8("Song".into()),
        ));
        assert!(apply_mp4(&mut ilst, target(Some(5), Some(9))));
        let data = |ident: &AtomIdent<'_>| ilst.get(ident).and_then(|a| a.data().next().cloned());
        assert_eq!(
            data(&AtomIdent::Fourcc(RATE)),
            Some(AtomData::UnsignedInteger(5))
        );
        assert_eq!(
            data(&itunes("FMPS_Rating")),
            Some(AtomData::UTF8("1.0".into()))
        );
        assert_eq!(data(&itunes("RATING")), Some(AtomData::UTF8("100".into())));
        assert_eq!(data(&itunes("PLAYCOUNT")), Some(AtomData::UTF8("9".into())));
        assert_eq!(
            data(&AtomIdent::Fourcc(*b"\xa9nam")),
            Some(AtomData::UTF8("Song".into()))
        );
        assert!(!apply_mp4(&mut ilst, target(Some(5), Some(9))));
        let s = read(&[Native::Mp4(ilst.clone())]);
        assert_eq!((s.rating, s.play_count), (Some(5), Some(9)));
        assert!(apply_mp4(&mut ilst, target(Some(0), Some(0))));
        assert_eq!(read(&[Native::Mp4(ilst.clone())]), TagStats::default());
        assert!(ilst.get(&AtomIdent::Fourcc(*b"\xa9nam")).is_some());
    }

    #[test]
    fn generic_tags_are_read_only() {
        let mut generic = Native::Generic(lofty::tag::Tag::new(lofty::tag::TagType::Id3v1));
        assert_eq!(apply(&mut generic, None, None), Ok(false));
        assert_eq!(
            apply(&mut generic, Some(3), None),
            Err("Read-only format".to_string())
        );
    }
}

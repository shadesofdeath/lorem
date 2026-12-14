//! AccurateRip: the disc IDs and database URL, the response parser and the
//! v1/v2 track checksums.
//!
//! **IDs** (as whipper computes them): ID 1 is the sum of the audio tracks'
//! start LBAs plus the lead-out; ID 2 the sum of `max(start, 1) × number`
//! plus `lead-out × (tracks + 1)`; the third is the FreeDB ID. Data tracks add
//! nothing but count towards the lead-out and ID 2's multiplier.
//!
//! **Checksums.** The track's samples (a stereo frame as a little-endian
//! 32-bit word) are numbered from 1; sample `i` adds `i × sample`: v1 keeps
//! the low 32 bits of each product, v2 the sum of its low and high halves.
//! The first five sectors (minus one sample) of the first track and the last
//! five sectors of the last track are left out — drives with different
//! offsets cannot read them alike.
//!
//! **Response** (`dBAR-…bin`): one chunk per pressing — track count (1 byte),
//! the three IDs (little-endian 32-bit), then per track the confidence
//! (1 byte), the CRC and the frame-450 CRC (little-endian 32-bit).

use super::discid;
use super::toc::Toc;
use super::SECTOR_FRAMES;
use crate::net::http::{self, Http, NetError, Request};

/// The database's address (plain HTTP, as AccurateRip serves it).
pub const ROOT: &str = "http://www.accuraterip.com/accuraterip";

/// Samples left out at the start of the first and the end of the last track.
pub const SKIP_FRAMES: u64 = 5 * SECTOR_FRAMES as u64;

/// A disc's AccurateRip identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArIds {
    /// Audio tracks.
    pub tracks: u8,
    pub id1: u32,
    pub id2: u32,
    pub cddb: u32,
}

/// The IDs of `toc`.
pub fn ids(toc: &Toc) -> ArIds {
    let mut id1: u32 = 0;
    let mut id2: u32 = 0;
    for t in toc.audio_tracks() {
        id1 = id1.wrapping_add(t.start);
        id2 = id2.wrapping_add(t.start.max(1).wrapping_mul(u32::from(t.number)));
    }
    let leadout = toc.leadout;
    let count = u32::try_from(toc.tracks.len()).unwrap_or(0);
    id1 = id1.wrapping_add(leadout);
    id2 = id2.wrapping_add(leadout.wrapping_mul(count + 1));
    ArIds {
        tracks: u8::try_from(toc.audio_count()).unwrap_or(u8::MAX),
        id1,
        id2,
        cddb: discid::freedb_id(toc),
    }
}

/// The database URL of a disc:
/// `…/a/b/c/dBAR-ttt-id1-id2-cddb.bin`, where a, b, c are the low three hex
/// digits of ID 1 (lowest first).
pub fn url(ids: &ArIds) -> String {
    let id1 = ids.id1;
    format!(
        "{ROOT}/{:x}/{:x}/{:x}/dBAR-{:03}-{:08x}-{:08x}-{:08x}.bin",
        id1 & 0xF,
        (id1 >> 4) & 0xF,
        (id1 >> 8) & 0xF,
        ids.tracks,
        id1,
        ids.id2,
        ids.cddb
    )
}

/// One track's entry of a pressing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ArEntry {
    pub confidence: u8,
    pub crc: u32,
    pub crc450: u32,
}

/// One pressing's chunk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArPressing {
    pub ids: ArIds,
    pub tracks: Vec<ArEntry>,
}

/// Parses a `dBAR` response; a truncated last chunk is dropped. `Err` when
/// not even one chunk is whole.
pub fn parse(bytes: &[u8]) -> Result<Vec<ArPressing>, String> {
    let le = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    let mut out = Vec::new();
    let mut at = 0;
    while at + 13 <= bytes.len() {
        let n = usize::from(bytes[at]);
        let end = at + 13 + n * 9;
        if n == 0 || end > bytes.len() {
            break;
        }
        let ids = ArIds {
            tracks: bytes[at],
            id1: le(&bytes[at + 1..]),
            id2: le(&bytes[at + 5..]),
            cddb: le(&bytes[at + 9..]),
        };
        let tracks = bytes[at + 13..end]
            .chunks_exact(9)
            .map(|e| ArEntry {
                confidence: e[0],
                crc: le(&e[1..]),
                crc450: le(&e[5..]),
            })
            .collect();
        out.push(ArPressing { ids, tracks });
        at = end;
    }
    if out.is_empty() {
        return Err("not an AccurateRip response".into());
    }
    Ok(out)
}

/// The response bytes for `pressings` (tests, the demo).
pub fn encode(pressings: &[ArPressing]) -> Vec<u8> {
    let mut out = Vec::new();
    for p in pressings {
        out.push(u8::try_from(p.tracks.len()).unwrap_or(u8::MAX));
        out.extend_from_slice(&p.ids.id1.to_le_bytes());
        out.extend_from_slice(&p.ids.id2.to_le_bytes());
        out.extend_from_slice(&p.ids.cddb.to_le_bytes());
        for t in &p.tracks {
            out.push(t.confidence);
            out.extend_from_slice(&t.crc.to_le_bytes());
            out.extend_from_slice(&t.crc450.to_le_bytes());
        }
    }
    out
}

/// What the database says about a lookup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lookup {
    Found(Vec<ArPressing>),
    /// 404: nobody submitted this disc.
    NotFound,
}

/// Asks the database about `ids` (one request).
pub fn fetch(http: &dyn Http, ids: &ArIds) -> Result<Lookup, NetError> {
    let req = Request::get(url(ids)).header("User-Agent", &crate::tags::musicbrainz::user_agent());
    let resp = http::fetch(http, &req)?;
    match resp.status {
        404 => Ok(Lookup::NotFound),
        _ if resp.is_success() => match parse(&resp.body) {
            Ok(p) => Ok(Lookup::Found(p)),
            Err(_) => Ok(Lookup::NotFound),
        },
        status => Err(NetError::Status(status)),
    }
}

/// A track's verdict.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArStatus {
    /// AccurateRip was not asked (switched off, or the lookup failed).
    Unknown,
    /// The disc is not in the database.
    NotInDatabase,
    /// Matched an entry: its confidence and the checksum version (1 or 2).
    Accurate { confidence: u32, version: u8 },
    /// No entry matched; `total` is the confidence of the track's entries.
    Mismatch { total: u32 },
}

/// The verdict for audio track `index` (0-based among the audio tracks) with
/// checksums `v1` and `v2`: the highest confidence of a matching entry,
/// v2 preferred on ties.
pub fn verify(pressings: &[ArPressing], index: usize, v1: u32, v2: u32) -> ArStatus {
    let mut best: Option<(u32, u8)> = None;
    let mut total = 0;
    for p in pressings {
        let Some(e) = p.tracks.get(index) else {
            continue;
        };
        total += u32::from(e.confidence);
        let version = if e.crc == v2 {
            2
        } else if e.crc == v1 {
            1
        } else {
            continue;
        };
        let c = u32::from(e.confidence);
        if best.is_none_or(|(bc, bv)| c > bc || (c == bc && version > bv)) {
            best = Some((c, version));
        }
    }
    match best {
        Some((confidence, version)) => ArStatus::Accurate {
            confidence,
            version,
        },
        None => ArStatus::Mismatch { total },
    }
}

/// The v1 and v2 checksums of one track, fed in pieces.
#[derive(Clone, Debug)]
pub struct ArCrc {
    /// Number of the next sample (from 1).
    index: u64,
    from: u64,
    to: u64,
    v1: u32,
    v2: u32,
    /// Bytes of an unfinished sample between two pieces.
    carry: Vec<u8>,
}

impl ArCrc {
    /// For a track of `frames` samples; `first` / `last`: the first or last
    /// audio track of the disc.
    pub fn new(frames: u64, first: bool, last: bool) -> ArCrc {
        ArCrc {
            index: 1,
            from: if first { SKIP_FRAMES } else { 1 },
            to: if last {
                frames.saturating_sub(SKIP_FRAMES)
            } else {
                frames
            },
            v1: 0,
            v2: 0,
            carry: Vec::new(),
        }
    }

    pub fn update(&mut self, mut bytes: &[u8]) {
        if !self.carry.is_empty() {
            let need = 4 - self.carry.len();
            let take = need.min(bytes.len());
            self.carry.extend_from_slice(&bytes[..take]);
            bytes = &bytes[take..];
            if self.carry.len() < 4 {
                return;
            }
            let word = [self.carry[0], self.carry[1], self.carry[2], self.carry[3]];
            self.carry.clear();
            self.add(u32::from_le_bytes(word));
        }
        let mut chunks = bytes.chunks_exact(4);
        for c in &mut chunks {
            self.add(u32::from_le_bytes([c[0], c[1], c[2], c[3]]));
        }
        self.carry.extend_from_slice(chunks.remainder());
    }

    fn add(&mut self, sample: u32) {
        let i = self.index;
        self.index += 1;
        if i < self.from || i > self.to {
            return;
        }
        let product = u64::from(sample) * (i & 0xFFFF_FFFF);
        let lo = product as u32;
        let hi = (product >> 32) as u32;
        self.v1 = self.v1.wrapping_add(lo);
        self.v2 = self.v2.wrapping_add(lo).wrapping_add(hi);
    }

    /// (v1, v2).
    pub fn finish(&self) -> (u32, u32) {
        (self.v1, self.v2)
    }
}

#[cfg(test)]
mod tests {
    use super::super::drive::MockDisc;
    use super::*;

    /// A straightforward, independent version of the checksums: indices from
    /// zero, the skipped ranges cut off first, sums in 128 bits.
    fn reference(audio: &[u8], first: bool, last: bool) -> (u32, u32) {
        let samples: Vec<u64> = audio
            .chunks_exact(4)
            .map(|c| u64::from(u32::from_le_bytes([c[0], c[1], c[2], c[3]])))
            .collect();
        let n = samples.len();
        let start = if first { 5 * 588 - 1 } else { 0 };
        let end = if last { n - 5 * 588 } else { n };
        let mut v1: u128 = 0;
        let mut v2: u128 = 0;
        for (k, &s) in samples.iter().enumerate().take(end).skip(start) {
            let product = s * (k as u64 + 1);
            v1 += u128::from(product & 0xFFFF_FFFF);
            v2 += u128::from(product & 0xFFFF_FFFF) + u128::from(product >> 32);
        }
        ((v1 % (1 << 32)) as u32, (v2 % (1 << 32)) as u32)
    }

    #[test]
    fn checksums_match_the_reference_in_any_pieces() {
        let disc = MockDisc::new(&[40, 33, 51], 11);
        let toc = disc.toc.clone();
        for n in 1..=3u8 {
            let (a, b) = toc.span(n).unwrap();
            let audio = disc.frames(i64::from(a) * 588, i64::from(b) * 588);
            let frames = toc.frames(n);
            let (first, last) = (n == 1, n == 3);
            let want = reference(&audio, first, last);
            let mut whole = ArCrc::new(frames, first, last);
            whole.update(&audio);
            assert_eq!(whole.finish(), want, "track {n}");
            // Odd piece sizes split samples between calls.
            let mut pieces = ArCrc::new(frames, first, last);
            for chunk in audio.chunks(1_237) {
                pieces.update(chunk);
            }
            assert_eq!(pieces.finish(), want, "track {n} in pieces");
            assert_ne!(want.0, want.1, "v2 differs from v1 for loud audio");
        }
    }

    #[test]
    fn single_track_disc_skips_both_ends() {
        let audio: Vec<u8> = (0..(20 * 588 * 4)).map(|i| (i % 251) as u8).collect();
        let mut c = ArCrc::new(20 * 588, true, true);
        c.update(&audio);
        assert_eq!(c.finish(), reference(&audio, true, true));
        // All-silent tracks sum to zero.
        let mut z = ArCrc::new(10 * 588, false, false);
        z.update(&vec![0; 10 * 588 * 4]);
        assert_eq!(z.finish(), (0, 0));
    }

    #[test]
    fn ids_and_url_of_the_example_disc() {
        let toc = super::super::discid::libdiscid_example();
        let ids = ids(&toc);
        let starts: u32 = toc.tracks.iter().map(|t| t.start).sum();
        assert_eq!(ids.id1, starts + toc.leadout);
        let weighted: u32 = toc
            .tracks
            .iter()
            .map(|t| t.start.max(1) * u32::from(t.number))
            .sum();
        assert_eq!(ids.id2, weighted + toc.leadout * 23);
        assert_eq!(ids.cddb, 0x370f_ce16);
        assert_eq!(ids.tracks, 22);
        let u = url(&ids);
        let id1 = format!("{:08x}", ids.id1);
        let digits: Vec<char> = id1.chars().rev().take(3).collect();
        assert_eq!(
            u,
            format!(
                "http://www.accuraterip.com/accuraterip/{}/{}/{}/dBAR-022-{id1}-{:08x}-370fce16.bin",
                digits[0], digits[1], digits[2], ids.id2
            )
        );
    }

    #[test]
    fn data_tracks_count_only_towards_the_leadout() {
        let mut toc = Toc::audio(&[0, 20_000, 40_000], 90_000);
        toc.tracks[2].control = 0x04;
        let ids = ids(&toc);
        assert_eq!(ids.tracks, 2);
        assert_eq!(ids.id1, 20_000 + 90_000);
        assert_eq!(ids.id2, 1 + 20_000 * 2 + 90_000 * 4);
    }

    fn pressing(entries: &[(u8, u32)]) -> ArPressing {
        ArPressing {
            ids: ArIds {
                tracks: u8::try_from(entries.len()).unwrap(),
                id1: 1,
                id2: 2,
                cddb: 3,
            },
            tracks: entries
                .iter()
                .map(|&(confidence, crc)| ArEntry {
                    confidence,
                    crc,
                    crc450: 0xDEAD_BEEF,
                })
                .collect(),
        }
    }

    #[test]
    fn responses_parse_and_round_trip() {
        let p = vec![
            pressing(&[(12, 0x1111), (12, 0x2222)]),
            pressing(&[(3, 0x3333), (2, 0x4444)]),
        ];
        let bytes = encode(&p);
        assert_eq!(bytes.len(), 2 * (13 + 2 * 9));
        assert_eq!(parse(&bytes).unwrap(), p);
        // A cut-off second chunk is dropped.
        assert_eq!(parse(&bytes[..bytes.len() - 4]).unwrap(), p[..1].to_vec());
        assert!(parse(&[]).is_err());
        assert!(parse(b"<html>not found</html>").is_err());
    }

    #[test]
    fn verdicts() {
        let p = vec![
            pressing(&[(12, 0xAAAA), (12, 0xBBBB)]),
            pressing(&[(30, 0xCCCC), (5, 0xBBBB)]),
        ];
        assert_eq!(
            verify(&p, 0, 0xAAAA, 0x9999),
            ArStatus::Accurate {
                confidence: 12,
                version: 1
            }
        );
        assert_eq!(
            verify(&p, 0, 0x1, 0xCCCC),
            ArStatus::Accurate {
                confidence: 30,
                version: 2
            }
        );
        assert_eq!(
            verify(&p, 1, 0x0, 0xBBBB),
            ArStatus::Accurate {
                confidence: 12,
                version: 2
            }
        );
        assert_eq!(verify(&p, 0, 1, 2), ArStatus::Mismatch { total: 42 });
        assert_eq!(verify(&p, 5, 1, 2), ArStatus::Mismatch { total: 0 });
    }

    #[test]
    fn lookups_go_through_the_http_trait() {
        use crate::net::http::MockHttp;
        let toc = super::super::discid::libdiscid_example();
        let ids = ids(&toc);
        let http = MockHttp::new();
        let body = encode(&[pressing(&[(1, 5); 22])]);
        http.on_with_headers(&url(&ids), 200, &[], &body);
        match fetch(&http, &ids).unwrap() {
            Lookup::Found(p) => assert_eq!(p[0].tracks.len(), 22),
            other => panic!("{other:?}"),
        }
        let http = MockHttp::new();
        http.on(ROOT, 404, "");
        assert_eq!(fetch(&http, &ids).unwrap(), Lookup::NotFound);
        let http = MockHttp::new();
        http.on(ROOT, 500, "");
        assert!(fetch(&http, &ids).is_err());
        let req = &http.requests()[0];
        assert!(req.url.starts_with("http://www.accuraterip.com/"));
    }
}

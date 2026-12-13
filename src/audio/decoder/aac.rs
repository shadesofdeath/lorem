//! MPEG-4 AudioSpecificConfig (ISO/IEC 14496-3 §1.6.2.1), parsed just far enough to send
//! HE-AAC (SBR, PS) to Media Foundation (README §9: "AAC-LC → Symphonia, HE-AAC vb. →
//! Media Foundation") and to name the codec.
//!
//! Signalling forms: explicit hierarchical (object type 5 = SBR or 29 = PS wrapping the
//! core type), explicit backward compatible (sync extension `0x2B7` after the core
//! config) and implicit (SBR data only inside the frames). The implicit form is detected
//! when the container states twice the core sampling rate, which is how encoders label
//! such streams.

/// Audio object type of AAC-LC.
pub const AOT_LC: u8 = 2;
/// Audio object type of SBR (HE-AAC v1).
pub const AOT_SBR: u8 = 5;
/// Audio object type of Parametric Stereo (HE-AAC v2).
pub const AOT_PS: u8 = 29;

const RATES: [u32; 13] = [
    96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000,
    7_350,
];

/// What an AudioSpecificConfig says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AscInfo {
    /// Core object type (2 = AAC-LC), after any SBR / PS wrapper.
    pub object_type: u8,
    /// Core sampling rate.
    pub rate: u32,
    /// `channelConfiguration` (0 = program config element).
    pub channel_config: u8,
    /// SBR: `Some(true)` signalled present, `Some(false)` signalled absent, `None` not
    /// signalled (implicit signalling possible).
    pub sbr: Option<bool>,
    /// Parametric stereo signalled.
    pub ps: bool,
    /// Output rate of the SBR tool when signalled.
    pub ext_rate: Option<u32>,
}

impl AscInfo {
    /// Display name: `AAC`, `HE-AAC` (SBR) or `HE-AACv2` (SBR + PS).
    pub fn codec_name(&self, container_rate: Option<u32>) -> &'static str {
        if self.ps {
            "HE-AACv2"
        } else if self.has_sbr(container_rate) {
            "HE-AAC"
        } else {
            "AAC"
        }
    }

    /// SBR present: signalled, or implied by a container rate twice the core rate.
    pub fn has_sbr(&self, container_rate: Option<u32>) -> bool {
        match self.sbr {
            Some(present) => present || self.ps,
            None => self.ps || container_rate.is_some_and(|r| self.rate > 0 && r == 2 * self.rate),
        }
    }
}

/// True when the stream needs an SBR / PS capable decoder (HE-AAC v1/v2), i.e. Media
/// Foundation rather than Symphonia's AAC-LC decoder.
pub fn needs_sbr_decoder(asc: &[u8], container_rate: Option<u32>) -> bool {
    parse(asc).is_some_and(|i| i.has_sbr(container_rate))
}

/// MSB-first bit reader.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn left(&self) -> usize {
        (self.data.len() * 8).saturating_sub(self.pos)
    }

    fn read(&mut self, n: usize) -> Option<u32> {
        if n > 32 || self.left() < n {
            return None;
        }
        let mut v = 0u32;
        for _ in 0..n {
            let byte = *self.data.get(self.pos / 8)?;
            let bit = (byte >> (7 - self.pos % 8)) & 1;
            v = (v << 1) | u32::from(bit);
            self.pos += 1;
        }
        Some(v)
    }

    fn object_type(&mut self) -> Option<u8> {
        let t = self.read(5)?;
        let t = if t == 31 { 32 + self.read(6)? } else { t };
        u8::try_from(t).ok()
    }

    fn rate(&mut self) -> Option<u32> {
        match self.read(4)? {
            0xF => self.read(24),
            i => RATES.get(i as usize).copied(),
        }
    }
}

/// Object types that carry a GASpecificConfig.
fn is_ga(aot: u8) -> bool {
    matches!(aot, 1..=4 | 6 | 7 | 17 | 19..=23)
}

/// Parses an AudioSpecificConfig. `None` for an empty or truncated header.
pub fn parse(asc: &[u8]) -> Option<AscInfo> {
    let mut b = Bits { data: asc, pos: 0 };
    let mut aot = b.object_type()?;
    let rate = b.rate()?;
    let channel_config = u8::try_from(b.read(4)?).ok()?;
    let mut info = AscInfo {
        object_type: aot,
        rate,
        channel_config,
        ..AscInfo::default()
    };
    if aot == AOT_SBR || aot == AOT_PS {
        info.sbr = Some(true);
        info.ps = aot == AOT_PS;
        info.ext_rate = b.rate();
        aot = b.object_type()?;
        info.object_type = aot;
        if aot == 22 {
            b.read(4)?; // extensionChannelConfiguration
        }
    }
    if !is_ga(aot) {
        return Some(info);
    }
    // GASpecificConfig.
    let _frame_length = b.read(1)?;
    if b.read(1)? == 1 {
        b.read(14)?; // coreCoderDelay
    }
    let extension = b.read(1)? == 1;
    if channel_config == 0 {
        // A program_config_element follows; the backward-compatible extension after it
        // is not looked for.
        return Some(info);
    }
    if aot == 6 || aot == 20 {
        b.read(3)?; // layerNr
    }
    if extension {
        if aot == 22 {
            b.read(16)?; // numOfSubFrame, layer_length
        }
        if matches!(aot, 17 | 19 | 20 | 23) {
            b.read(3)?; // resilience flags
        }
        b.read(1)?; // extensionFlag3
    }
    if matches!(aot, 17 | 19..=27) {
        b.read(2)?; // epConfig
    }
    // Backward-compatible explicit signalling.
    if info.sbr.is_none()
        && b.left() >= 16
        && b.read(11) == Some(0x2B7)
        && b.object_type() == Some(AOT_SBR)
    {
        let present = b.read(1) == Some(1);
        info.sbr = Some(present);
        if present {
            info.ext_rate = b.rate();
            if b.left() >= 12 && b.read(11) == Some(0x548) {
                info.ps = b.read(1) == Some(1);
            }
        }
    }
    Some(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aac_lc_is_plain() {
        // AOT 2, 44.1 kHz, stereo (what the Media Foundation AAC encoder writes).
        let i = parse(&[0x12, 0x10]).unwrap();
        assert_eq!(
            (i.object_type, i.rate, i.channel_config, i.sbr, i.ps),
            (AOT_LC, 44_100, 2, None, false)
        );
        assert!(!needs_sbr_decoder(&[0x12, 0x10], Some(44_100)));
        assert_eq!(i.codec_name(Some(44_100)), "AAC");
        // Mono 48 kHz.
        let i = parse(&[0x11, 0x88]).unwrap();
        assert_eq!((i.rate, i.channel_config), (48_000, 1));
    }

    #[test]
    fn explicit_hierarchical_sbr_and_ps() {
        // AOT 5, core 22.05 kHz stereo, SBR 44.1 kHz, core AOT 2 (Media Foundation's
        // HE-AAC encoder writes exactly these bytes).
        let he = [0x2B, 0x92, 0x08, 0x00];
        let i = parse(&he).unwrap();
        assert_eq!(i.object_type, AOT_LC);
        assert_eq!(
            (i.rate, i.ext_rate, i.sbr, i.ps),
            (22_050, Some(44_100), Some(true), false)
        );
        assert!(needs_sbr_decoder(&he, Some(44_100)));
        assert!(needs_sbr_decoder(&he, None));
        assert_eq!(i.codec_name(None), "HE-AAC");
        // AOT 29 (PS), core 24 kHz mono, SBR 48 kHz, core AOT 2.
        let v2 = [0xEB, 0x09, 0x88, 0x00];
        let i = parse(&v2).unwrap();
        assert_eq!(
            (i.object_type, i.rate, i.channel_config, i.ext_rate, i.ps),
            (AOT_LC, 24_000, 1, Some(48_000), true)
        );
        assert!(needs_sbr_decoder(&v2, Some(48_000)));
        assert_eq!(i.codec_name(None), "HE-AACv2");
    }

    #[test]
    fn backward_compatible_signalling() {
        // AOT 2, 22.05 kHz, stereo, GASpecificConfig 000, then sync 0x2B7, AOT 5,
        // sbrPresentFlag 1, extension rate index 4 (44.1 kHz), then sync 0x548 with
        // psPresentFlag 1.
        let bytes = backward(true, 4, Some(true));
        let i = parse(&bytes).unwrap();
        assert_eq!((i.object_type, i.rate), (AOT_LC, 22_050));
        assert_eq!((i.sbr, i.ext_rate, i.ps), (Some(true), Some(44_100), true));
        assert!(needs_sbr_decoder(&bytes, None));
        assert_eq!(i.codec_name(None), "HE-AACv2");
        let bytes = backward(true, 4, None);
        let i = parse(&bytes).unwrap();
        assert_eq!((i.sbr, i.ps), (Some(true), false));
        assert_eq!(i.codec_name(None), "HE-AAC");
        // sbrPresentFlag = 0: plain AAC even when the container doubles the rate.
        let bytes = backward(false, 0, None);
        let i = parse(&bytes).unwrap();
        assert_eq!(i.sbr, Some(false));
        assert!(!needs_sbr_decoder(&bytes, Some(44_100)));
    }

    /// Builds a backward-compatible AudioSpecificConfig bit by bit.
    fn backward(sbr: bool, ext_index: u32, ps: Option<bool>) -> Vec<u8> {
        let mut bits: Vec<(u32, usize)> = vec![(2, 5), (7, 4), (2, 4), (0, 3), (0x2B7, 11), (5, 5)];
        bits.push((u32::from(sbr), 1));
        if sbr {
            bits.push((ext_index, 4));
            if let Some(ps) = ps {
                bits.push((0x548, 11));
                bits.push((u32::from(ps), 1));
            }
        }
        let mut out = Vec::new();
        let (mut acc, mut n) = (0u64, 0usize);
        for (v, len) in bits {
            acc = (acc << len) | u64::from(v);
            n += len;
            while n >= 8 {
                out.push((acc >> (n - 8)) as u8);
                n -= 8;
            }
        }
        if n > 0 {
            out.push((acc << (8 - n)) as u8);
        }
        out
    }

    #[test]
    fn implicit_signalling_from_the_container_rate() {
        // AAC-LC at 24 kHz in a container that says 48 kHz: SBR in the frames.
        let lc24 = [0x13, 0x10];
        let i = parse(&lc24).unwrap();
        assert_eq!((i.rate, i.sbr), (24_000, None));
        assert!(needs_sbr_decoder(&lc24, Some(48_000)));
        assert!(!needs_sbr_decoder(&lc24, Some(24_000)));
        assert!(!needs_sbr_decoder(&lc24, None));
        assert_eq!(i.codec_name(Some(48_000)), "HE-AAC");
    }

    #[test]
    fn odd_headers() {
        assert_eq!(parse(&[]), None);
        assert_eq!(parse(&[0x12]), None);
        assert!(!needs_sbr_decoder(&[], Some(88_200)));
        // Escaped object type (31 → 32 + 6 bits) with an explicit 24-bit rate.
        let mut b = Vec::new();
        // 11111 000001 (AOT 33) 1111 + 24-bit 44100 + channel config 2
        let bits: [(u32, usize); 5] = [(31, 5), (1, 6), (0xF, 4), (44_100, 24), (2, 4)];
        let (mut acc, mut n) = (0u64, 0usize);
        for (v, len) in bits {
            acc = (acc << len) | u64::from(v);
            n += len;
            while n >= 8 {
                b.push((acc >> (n - 8)) as u8);
                n -= 8;
            }
        }
        b.push((acc << (8 - n)) as u8);
        let i = parse(&b).unwrap();
        assert_eq!((i.object_type, i.rate, i.channel_config), (33, 44_100, 2));
        // Program config element: parsed up to it.
        let pce = parse(&[0x12, 0x00, 0xFF]).unwrap();
        assert_eq!((pce.channel_config, pce.sbr), (0, None));
    }
}

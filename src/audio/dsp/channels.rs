//! Channel mapping from the source layout to the output device layout.
//!
//! Channel `i` of an interleaved stream sits at the `i`-th set bit of its speaker mask
//! (WAVE / Symphonia convention). Unknown masks fall back to the standard layouts for
//! the channel count. Downmixes use the usual −3 dB weights for centre and surround
//! channels, drop LFE, and normalise each output row so nothing can clip.

pub const FL: u32 = 0x1;
pub const FR: u32 = 0x2;
pub const FC: u32 = 0x4;
pub const LFE: u32 = 0x8;
pub const BL: u32 = 0x10;
pub const BR: u32 = 0x20;
pub const FLC: u32 = 0x40;
pub const FRC: u32 = 0x80;
pub const BC: u32 = 0x100;
pub const SL: u32 = 0x200;
pub const SR: u32 = 0x400;
pub const TC: u32 = 0x800;

const LEFT: u32 = FL | BL | FLC | SL | 0x1000 | 0x8000 | 0x4_0000 | 0x10_0000 | 0x40_0000;
const RIGHT: u32 = FR | BR | FRC | SR | 0x4000 | 0x2_0000 | 0x8_0000 | 0x20_0000 | 0x100_0000;
const MINUS_3DB: f32 = std::f32::consts::FRAC_1_SQRT_2;

/// Standard speaker mask for a channel count (used when the stream does not say).
pub fn default_mask(channels: usize) -> u32 {
    match channels {
        1 => FC,
        2 => FL | FR,
        3 => FL | FR | FC,
        4 => FL | FR | BL | BR,
        5 => FL | FR | FC | BL | BR,
        6 => FL | FR | FC | LFE | BL | BR,
        7 => FL | FR | FC | LFE | BC | SL | SR,
        8 => FL | FR | FC | LFE | BL | BR | SL | SR,
        _ => 0,
    }
}

/// Speaker bit of every channel (0 for channels beyond the mask).
fn positions(channels: usize, mask: u32) -> Vec<u32> {
    let mask = if mask.count_ones() as usize == channels {
        mask
    } else {
        default_mask(channels)
    };
    let mut out = Vec::with_capacity(channels);
    let mut bits = mask;
    for _ in 0..channels {
        if bits == 0 {
            out.push(0);
        } else {
            let b = bits & bits.wrapping_neg();
            out.push(b);
            bits &= !b;
        }
    }
    out
}

#[derive(Clone, Debug)]
pub struct ChannelMap {
    src: usize,
    dst: usize,
    /// `dst × src` weights; empty = identity.
    matrix: Vec<f32>,
}

impl ChannelMap {
    pub fn new(src: usize, src_mask: u32, dst: usize, dst_mask: u32) -> ChannelMap {
        let src = src.max(1);
        let dst = dst.max(1);
        if src == dst {
            return ChannelMap {
                src,
                dst,
                matrix: Vec::new(),
            };
        }
        let sp = positions(src, src_mask);
        let dp = positions(dst, dst_mask);
        let find = |bit: u32| dp.iter().position(|&p| p == bit);
        // Fallback targets on the output side.
        let left = find(FL).unwrap_or(0);
        let right = find(FR).unwrap_or(if dst > 1 { 1 } else { 0 });
        let centre = find(FC);
        let mut m = vec![0.0f32; dst * src];
        for (j, &bit) in sp.iter().enumerate() {
            let mut set = |row: usize, w: f32| m[row * src + j] += w;
            if src == 1 {
                // Mono: same signal on the front pair (or the only output channel).
                set(left, 1.0);
                if right != left {
                    set(right, 1.0);
                }
                continue;
            }
            if let Some(row) = find(bit).filter(|_| bit != 0) {
                set(row, 1.0);
                continue;
            }
            if bit == LFE {
                continue;
            }
            if bit & LEFT != 0 {
                set(left, MINUS_3DB);
            } else if bit & RIGHT != 0 {
                set(right, MINUS_3DB);
            } else if let Some(c) = centre.filter(|_| bit == FC) {
                set(c, 1.0);
            } else {
                // Centre-type channels (FC, BC, TC, unknown) go to both sides.
                let w = if bit == FC { MINUS_3DB } else { 0.5 };
                set(left, w);
                if right != left {
                    set(right, w);
                }
            }
        }
        if src > 1 {
            for row in m.chunks_mut(src) {
                let sum: f32 = row.iter().sum();
                if sum > 1.0 {
                    for w in row.iter_mut() {
                        *w /= sum;
                    }
                }
            }
        }
        ChannelMap {
            src,
            dst,
            matrix: m,
        }
    }

    pub fn is_identity(&self) -> bool {
        self.matrix.is_empty()
    }

    pub fn src_channels(&self) -> usize {
        self.src
    }

    pub fn dst_channels(&self) -> usize {
        self.dst
    }

    /// Appends the mapped frames of `input` to `out`.
    pub fn apply(&self, input: &[f32], out: &mut Vec<f32>) {
        if self.is_identity() {
            out.extend_from_slice(input);
            return;
        }
        for frame in input.chunks_exact(self.src) {
            for row in self.matrix.chunks_exact(self.src) {
                let mut acc = 0.0f32;
                for (w, s) in row.iter().zip(frame.iter()) {
                    acc += w * s;
                }
                out.push(acc);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(src: usize, sm: u32, dst: usize, dm: u32, input: &[f32]) -> Vec<f32> {
        let mut out = Vec::new();
        ChannelMap::new(src, sm, dst, dm).apply(input, &mut out);
        out
    }

    #[test]
    fn identity_and_mono() {
        assert!(ChannelMap::new(2, 0, 2, 0).is_identity());
        assert_eq!(map(1, 0, 2, 0, &[0.5, -0.25]), vec![0.5, 0.5, -0.25, -0.25]);
        // Mono on a 5.1 device: front pair only.
        assert_eq!(
            map(1, FC, 6, default_mask(6), &[0.5]),
            vec![0.5, 0.5, 0.0, 0.0, 0.0, 0.0]
        );
    }

    #[test]
    fn stereo_on_surround_device() {
        let out = map(2, FL | FR, 8, default_mask(8), &[0.25, -0.5]);
        assert_eq!(out, vec![0.25, -0.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn surround_downmix_never_clips() {
        // 5.1 full scale on every channel.
        let out = map(6, 0, 2, FL | FR, &[1.0; 6]);
        assert_eq!(out.len(), 2);
        for v in &out {
            assert!(*v <= 1.0 + 1e-6 && *v > 0.9, "{v}");
        }
        // Left-only content stays on the left.
        let out = map(6, 0, 2, 0, &[1.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        assert!(out[0] > 0.3 && out[1] == 0.0);
        // LFE is dropped.
        let out = map(6, 0, 2, 0, &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
        assert_eq!(out, vec![0.0, 0.0]);
    }
}

//! A tiny H.264 Constrained Baseline encoder for synthetic footage.
//!
//! Each key frame is one flat colour: a raw macroblock followed by DC-predicted
//! ones without residuals. Every other frame skips all macroblocks but one,
//! which it paints white. The marker walks across the picture, so frames differ
//! and stay a few hundred bytes at any size.

/// MaxFS of level 6.2, the largest frame H.264 allows, in macroblocks.
pub const MAX_MACROBLOCKS: u32 = 139_264;

/// (level_idc, macroblocks per second, macroblocks per frame), from table A-1.
const LEVELS: &[(u8, u64, u32)] = &[
    (10, 1_485, 99),
    (11, 3_000, 396),
    (12, 6_000, 396),
    (20, 11_880, 396),
    (21, 19_800, 792),
    (22, 20_250, 1_620),
    (30, 40_500, 1_620),
    (31, 108_000, 3_600),
    (32, 216_000, 5_120),
    (40, 245_760, 8_192),
    (42, 522_240, 8_704),
    (50, 589_824, 22_080),
    (51, 983_040, 36_864),
    (52, 2_073_600, 36_864),
    (60, 4_177_920, MAX_MACROBLOCKS),
    (61, 8_355_840, MAX_MACROBLOCKS),
];

/// Y, Cb and Cr of the key frame backgrounds.
const BACKGROUNDS: [[u8; 3]; 4] = [[81, 160, 110], [110, 90, 120], [96, 128, 170], [70, 140, 140]];
const MARKER: [u8; 3] = [235, 128, 128];

pub struct Encoder {
    width: u32,
    height: u32,
    mbs_wide: u32,
    mbs_high: u32,
    level: u8,
    key_interval: u64,
}

impl Encoder {
    /// Dimensions must be even and at most `MAX_MACROBLOCKS` in area.
    pub fn new(width: u32, height: u32, fps: f64, key_interval: u64) -> Self {
        let (mbs_wide, mbs_high) = (width.div_ceil(16), height.div_ceil(16));
        let area = mbs_wide * mbs_high;
        let rate = (f64::from(area) * fps).ceil() as u64;
        let level =
            LEVELS.iter().find(|(_, mbps, frame)| rate <= *mbps && area <= *frame).map_or(62, |l| l.0);
        Self { width, height, mbs_wide, mbs_high, level, key_interval }
    }

    pub fn is_key(&self, frame: u64) -> bool {
        frame.is_multiple_of(self.key_interval)
    }

    /// Contents of the `avcC` box.
    pub fn decoder_config(&self) -> Vec<u8> {
        let (sps, pps) = (self.sps(), pps());
        let mut out = vec![1, sps[1], sps[2], sps[3], 0xff, 0xe1];
        for (i, nal) in [sps, pps].iter().enumerate() {
            if i == 1 {
                out.push(1);
            }
            out.extend((nal.len() as u16).to_be_bytes());
            out.extend(nal);
        }
        out
    }

    /// One access unit with a four-byte length prefix.
    pub fn frame(&self, index: u64) -> Vec<u8> {
        let gop = index / self.key_interval;
        let position = index % self.key_interval;
        let nal = if position == 0 { self.key_frame(gop) } else { self.marker_frame(index, position) };
        let mut out = (nal.len() as u32).to_be_bytes().to_vec();
        out.extend(nal);
        out
    }

    fn sps(&self) -> Vec<u8> {
        let mut b = Bits::default();
        b.put(66, 8);
        // constraint_set0 and constraint_set1: Constrained Baseline.
        b.put(0b1100_0000, 8);
        b.put(self.level.into(), 8);
        b.ue(0); // seq_parameter_set_id
        b.ue(0); // log2_max_frame_num_minus4
        b.ue(2); // pic_order_cnt_type: output order is decoding order
        b.ue(1); // max_num_ref_frames
        b.put(0, 1);
        b.ue(self.mbs_wide - 1);
        b.ue(self.mbs_high - 1);
        b.put(0b11, 2); // frame_mbs_only, direct_8x8_inference
        let crop_right = (self.mbs_wide * 16 - self.width) / 2;
        let crop_bottom = (self.mbs_high * 16 - self.height) / 2;
        let cropped = crop_right + crop_bottom > 0;
        b.put(cropped.into(), 1);
        if cropped {
            b.ue(0);
            b.ue(crop_right);
            b.ue(0);
            b.ue(crop_bottom);
        }
        b.put(0, 1); // no VUI
        b.into_nal(0x67)
    }

    fn key_frame(&self, gop: u64) -> Vec<u8> {
        let mut b = Bits::default();
        slice_header(&mut b, true, 0, (gop % 2) as u32);
        b.ue(25); // I_PCM
        b.pcm(BACKGROUNDS[(gop % BACKGROUNDS.len() as u64) as usize]);
        for y in 0..self.mbs_high {
            for x in u32::from(y == 0)..self.mbs_wide {
                b.ue(3); // Intra 16x16, DC prediction, no coefficients
                b.ue(0); // chroma DC prediction
                b.ue(0); // mb_qp_delta
                // The coeff_token table depends on the neighbours' coefficient
                // counts. A raw macroblock counts as 16, all others as zero.
                if (x, y) == (1, 0) || (x, y) == (0, 1) {
                    b.put(0b000011, 6);
                } else {
                    b.put(1, 1);
                }
            }
        }
        b.into_nal(0x65)
    }

    fn marker_frame(&self, index: u64, position: u64) -> Vec<u8> {
        let total = u64::from(self.mbs_wide * self.mbs_high);
        let marker = (index % total) as u32;
        let mut b = Bits::default();
        slice_header(&mut b, false, (position % 16) as u32, 0);
        b.ue(marker); // mb_skip_run
        b.ue(5 + 25); // I_PCM in a P slice
        b.pcm(MARKER);
        let rest = total as u32 - 1 - marker;
        if rest > 0 {
            b.ue(rest);
        }
        b.into_nal(0x61)
    }
}

fn pps() -> Vec<u8> {
    let mut b = Bits::default();
    b.ue(0); // pic_parameter_set_id
    b.ue(0); // seq_parameter_set_id
    b.put(0, 2); // CAVLC, no field order info
    b.ue(0); // one slice group
    b.ue(0);
    b.ue(0);
    b.put(0, 3); // no weighted prediction
    b.ue(0); // pic_init_qp, signed zero
    b.ue(0);
    b.ue(0);
    b.put(0b100, 3); // deblocking_filter_control_present
    b.into_nal(0x68)
}

fn slice_header(b: &mut Bits, key: bool, frame_num: u32, idr_id: u32) {
    b.ue(0); // first_mb_in_slice
    b.ue(if key { 7 } else { 5 });
    b.ue(0);
    b.put(frame_num, 4);
    if key {
        b.ue(idr_id);
        b.put(0, 2); // dec_ref_pic_marking
    } else {
        // No reference count override, list modification or adaptive marking.
        b.put(0, 3);
    }
    b.ue(0); // slice_qp_delta
    b.ue(1); // disable the deblocking filter
}

#[derive(Default)]
struct Bits {
    bytes: Vec<u8>,
    /// Bits used in the last byte, 0 when aligned.
    used: u32,
}

impl Bits {
    fn put(&mut self, value: u32, count: u32) {
        for i in (0..count).rev() {
            if self.used == 0 {
                self.bytes.push(0);
            }
            let bit = (value >> i & 1) as u8;
            *self.bytes.last_mut().expect("pushed above") |= bit << (7 - self.used);
            self.used = (self.used + 1) % 8;
        }
    }

    /// Unsigned Exp-Golomb. Signed zero has the same code as unsigned zero.
    fn ue(&mut self, value: u32) {
        let v = value + 1;
        let len = 32 - v.leading_zeros();
        self.put(0, len - 1);
        self.put(v, len);
    }

    fn pcm(&mut self, [y, cb, cr]: [u8; 3]) {
        self.used = 0;
        self.bytes.extend([y; 256]);
        self.bytes.extend([cb; 64]);
        self.bytes.extend([cr; 64]);
    }

    fn into_nal(mut self, header: u8) -> Vec<u8> {
        self.put(1, 1); // rbsp_stop_one_bit; the rest of the byte is zero
        let mut out = Vec::with_capacity(self.bytes.len() + 8);
        out.push(header);
        let mut zeros = 0;
        for byte in self.bytes {
            if zeros == 2 && byte <= 3 {
                out.push(3);
                zeros = 0;
            }
            zeros = if byte == 0 { zeros + 1 } else { 0 };
            out.push(byte);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exp_golomb_codes() {
        let mut b = Bits::default();
        for v in [0, 1, 2, 3, 30] {
            b.ue(v);
        }
        // 1 010 011 00100 000011111
        assert_eq!(b.bytes, [0b1010_0110, 0b0100_0000, 0b1111_1000]);
    }

    #[test]
    fn start_codes_cannot_appear_in_payload() {
        let mut b = Bits::default();
        b.put(0, 24);
        b.put(1, 8);
        assert_eq!(b.into_nal(0x67), [0x67, 0, 0, 3, 0, 1, 0x80]);
    }

    #[test]
    fn frames_stay_small_and_differ() {
        let e = Encoder::new(1080, 1920, 60.0, 60);
        assert_eq!(e.level, 42);
        assert!(e.is_key(0) && !e.is_key(1) && e.is_key(60));
        assert!(e.frame(0).len() < 12_000);
        assert!(e.frame(1).len() < 420);
        assert_ne!(e.frame(1), e.frame(2));
        assert_ne!(e.frame(0), e.frame(60));
    }
}

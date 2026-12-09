//! IPU tests: hand-made bit streams through the commands.

use super::*;

/// Bits, most significant first, made into quadwords as they'd sit in memory.
#[derive(Default)]
struct Stream {
    bytes: Vec<u8>,
    bits: u32,
    n: u32,
}

impl Stream {
    fn put(&mut self, s: &str) -> &mut Self {
        for c in s.chars().filter(|c| *c == '0' || *c == '1') {
            self.bits = self.bits << 1 | (c == '1') as u32;
            self.n += 1;
            if self.n == 8 {
                self.bytes.push(self.bits as u8);
                self.bits = 0;
                self.n = 0;
            }
        }
        self
    }
    fn byte_align(&mut self) -> &mut Self {
        while self.n != 0 { self.put("0"); }
        self
    }
    fn qwords(&mut self) -> Vec<[u32; 4]> {
        self.byte_align();
        while self.bytes.len() % 16 != 0 { self.bytes.push(0); }
        self.bytes.chunks(16).map(|c| std::array::from_fn(|i| u32::from_le_bytes(c[4 * i..4 * i + 4].try_into().unwrap()))).collect()
    }
}

fn feed(ipu: &mut Ipu, s: &mut Stream) {
    for q in s.qwords() { ipu.push_input(q); }
}

fn out16(ipu: &mut Ipu) -> Vec<i16> {
    ipu.out.drain(..).flat_map(|q| q.into_iter().flat_map(|w| [w as i16, (w >> 16) as i16])).collect()
}

#[test]
fn the_vlc_tables_are_prefix_free() {
    // building them checks that no two codes overlap; and the DCT tables have every code
    let t = tables();
    // B.14 uses every code except those starting with 12 zeros; B.15 leaves more unused
    // (codes whose coefficients it gives shorter codes)
    let empty = |v: &Vlc| v.table.iter().filter(|e| e.0 == 0).count();
    assert_eq!(empty(&t.b14), 16);
    assert_eq!(empty(&t.b15), 144);
    assert_eq!(t.cbp.table.iter().filter(|e| e.0 == 0).count(), 1, "CBP: only 000000000 is unused");
    let mut z = ZIGZAG;
    z.sort();
    let mut a = ALTERNATE;
    a.sort();
    assert!(z.iter().zip(a.iter()).enumerate().all(|(i, (&x, &y))| x == i && y == i));
}

#[test]
fn fdec_peeks_and_vdec_decodes() {
    let mut ipu = Ipu::new();
    let mut s = Stream::default();
    // 3 junk bits, then MBAI "011" (2), then motion code "00011" (-3: 0001 then sign 1)
    s.put("101").put("011").put("00011").put("1010 0101 1111 0000 1100 0011 1010 0101 1111");
    feed(&mut ipu, &mut s);
    ipu.write32(0x1000_2000, 0x4000_0003); // FDEC, skip 3
    assert_eq!(ipu.read32(0x1000_2000), 0b0110_0011_1010_0101_1111_0000_1100_0011);
    assert_eq!(ipu.read32(0x1000_2020) & 0x7F, 3, "FDEC doesn't use up the bits");
    ipu.write32(0x1000_2000, 0x3000_0000); // VDEC MBAI
    assert_eq!(ipu.read32(0x1000_2000), 0x0003_0002);
    ipu.write32(0x1000_2000, 0x3800_0000); // VDEC motion code
    assert_eq!(ipu.read32(0x1000_2000), 0x0005_FFFD);
    assert_eq!(ipu.read32(0x1000_2020) & 0x7F, 11);
    assert_eq!(ipu.read32(0x1000_2030), 0b1010_0101_1111_0000_1100_0011_1010_0101, "IPU_TOP");
    assert!(ipu.irq);
}

#[test]
fn a_command_waits_for_its_data() {
    let mut ipu = Ipu::new();
    ipu.write32(0x1000_2000, 0x4000_0000); // FDEC with nothing there
    assert_ne!(ipu.read32(0x1000_2010) & (1 << 31), 0, "busy");
    assert_ne!(ipu.read32(0x1000_2004) & (1 << 31), 0);
    ipu.push_input([0x7856_3412, 0, 0, 0]);
    assert_eq!(ipu.read32(0x1000_2010) & (1 << 31), 0);
    assert_eq!(ipu.read32(0x1000_2000), 0x1234_5678);
}

/// An intra macroblock with only DC differences (from the reset prediction of 128), then a
/// start code.
fn dc_macroblock(s: &mut Stream, luma: &str, chroma: &str) {
    for _ in 0..4 { s.put(luma).put("10"); } // dc size+diff, EOB
    for _ in 0..2 { s.put(chroma).put("10"); }
}

#[test]
fn bdec_decodes_an_intra_macroblock_to_raw16() {
    let mut ipu = Ipu::new();
    let mut s = Stream::default();
    // Y: size 2 ("01"), diff "11" = +3 each block; chroma: size 0 ("00")
    dc_macroblock(&mut s, "01 11", "00");
    s.byte_align().put("00000000 00000000 00000001 10110011");
    feed(&mut ipu, &mut s);
    // BDEC: intra, DC reset, quantiser 1
    ipu.write32(0x1000_2000, 0x2C01_0000);
    assert_eq!(ipu.read32(0x1000_2010) & (1 << 31), 0);
    let px = out16(&mut ipu);
    assert_eq!(px.len(), 384);
    // the DC predictor carries from block to block: 131, 134, 137, 140
    assert_eq!(px[0], 131);
    assert_eq!(px[8], 134, "Y1 is the top right");
    assert_eq!(px[8 * 16], 137, "Y2 the bottom left");
    assert_eq!(px[255], 140);
    assert!(px[256..].iter().all(|&p| p == 128), "chroma");
    assert_ne!(ipu.read32(0x1000_2010) & SCD, 0, "start code found");
    assert_eq!(ipu.read32(0x1000_2030), 0x0000_01B3, "and it's next");
}

#[test]
fn bdec_non_intra_with_a_coded_block_pattern() {
    let mut ipu = Ipu::new();
    let mut s = Stream::default();
    // CBP 32 (only Y0): "1010"; then Y0: first coefficient "1s" (+1), EOB; then more macroblock
    s.put("1010").put("10").put("10").put("1");
    feed(&mut ipu, &mut s);
    ipu.write32(0x1000_2000, 0x2001_0000 | 8 << 16); // non-intra, quantiser code 8 (scale 16)
    let px = out16(&mut ipu);
    // F = (2*1+1)*16*16/32 = 24 (odd sum, no mismatch change): 24/8 = 3 everywhere in Y0
    assert_eq!(px[0], 3);
    assert_eq!(px[7 * 16 + 7], 3);
    assert_eq!(px[8], 0, "Y1 wasn't coded");
    assert_eq!((ipu.read32(0x1000_2010) >> 8) & 0x3F, 32, "CBP");
    assert_eq!(ipu.read32(0x1000_2010) & SCD, 0, "no start code: another macroblock follows");
}

#[test]
fn idec_decodes_a_slice_to_rgb() {
    let mut ipu = Ipu::new();
    let mut s = Stream::default();
    // macroblock 1: type intra ("1"), all 128 -> grey; macroblock 2: MBAI 1, type intra+Q
    // ("01") with a new quantiser, Y +92 (size 7 "111110" + 1011100) -> 220
    s.put("1");
    dc_macroblock(&mut s, "100", "00");
    s.put("1").put("01").put("00011");
    s.put("111110 1011100 10").put("100 10").put("100 10").put("100 10");
    s.put("00 10").put("00 10");
    s.byte_align().put("00000000 00000000 00000001 00000001");
    feed(&mut ipu, &mut s);
    ipu.write32(0x1000_2000, 0x1001_0000);
    assert_eq!(ipu.read32(0x1000_2010) & (1 << 31), 0, "done");
    assert_eq!(ipu.macroblocks[0], 2);
    assert_eq!(ipu.out.len(), 128, "two macroblocks of RGB32");
    let first = ipu.out[0][0];
    // Y 128: (128-16)*0x95 = 0x4130 & ~0x3F = 0x4100 -> (0x4100+0x40)>>7 = 130
    assert_eq!(first, 0x8082_8282);
    let second = ipu.out[64][0];
    assert_eq!(second & 0xFF, ((((220 - 16) * 0x95) & !0x3F) + 0x40) >> 7);
    assert_ne!(ipu.read32(0x1000_2010) & SCD, 0);
}

#[test]
fn csc_and_pack_convert_macroblocks() {
    let mut ipu = Ipu::new();
    // one RAW8 macroblock: Y 235 (white), no colour
    let mut raw = vec![235u8; 256];
    raw.extend([128u8; 128]);
    let mut s = Stream::default();
    for b in &raw { s.put(&format!("{b:08b}")); }
    feed(&mut ipu, &mut s);
    ipu.write32(0x1000_2000, 0x7800_0001); // CSC to RGB16
    let out = out16(&mut ipu);
    assert_eq!(out.len(), 256);
    assert_eq!(out[0] as u16, 0x7FFF);
    // PACK an RGB32 macroblock of pure red into 4-bit indexes: entry 2 of the table is red
    let mut s = Stream::default();
    for v in [0u16, 0x7FFF, 0x001F, 0x03E0].iter().chain([0u16; 12].iter()) { s.put(&format!("{:08b}{:08b}", v & 0xFF, v >> 8)); }
    feed(&mut ipu, &mut s);
    ipu.write32(0x1000_2000, 0x6000_0000); // SETVQ
    let mut s = Stream::default();
    for _ in 0..256 { s.put("11111000 00000000 00001000 10000000"); }
    feed(&mut ipu, &mut s);
    ipu.write32(0x1000_2000, 0x8000_0001);
    assert_eq!(ipu.out.len(), 8);
    assert_eq!(ipu.out[0][0], 0x2222_2222);
}

#[test]
fn the_alpha_thresholds() {
    let mut ipu = Ipu::new();
    ipu.write32(0x1000_2000, 0x9000_0000 | 0x40 << 16 | 0x20); // SETTH: th0 0x20, th1 0x40
    let mut raw = [16u8; 384];
    raw[1] = 60; // dark grey: under th1
    raw[2] = 200;
    raw[256..].fill(128);
    let px = ipu.csc(&raw, false, false, false);
    assert_eq!(&px[0..4], &[0, 0, 0, 0], "black: transparent");
    assert_eq!(px[7], 0x40);
    assert_eq!(px[11], 0x80);
}

//! The GS's 4 MB of local memory, and how each pixel format lays pixels out in it (GS User's
//! Manual, chapter 8).
//!
//! Memory is split into 512 pages of 8 KB, a page into 32 blocks of 256 bytes, a block into 4
//! columns of 64 bytes. Each format sees a page as a rectangle of pixels (64x32 for 32-bit,
//! 64x64 for 16-bit, 128x64 for 8-bit, 128x128 for 4-bit), with its blocks in a set order
//! inside the page and its pixels in a set order inside each column. A buffer starts at a
//! block (its "base pointer", in 256-byte units) and is a whole number of 64-pixel units wide;
//! its pages follow each other left to right, then top to bottom. Blocks are counted from the
//! base pointer, so a buffer can start in the middle of a page.
//!
//! The Z formats use the same pages and columns, with the blocks in a different order (so a Z
//! buffer and a frame buffer at the same address don't step on each other the same way).

/// The local memory, in 32-bit words.
pub const WORDS: usize = 1 << 20;

pub const PSMCT32: u32 = 0x00;
pub const PSMCT24: u32 = 0x01;
pub const PSMCT16: u32 = 0x02;
pub const PSMCT16S: u32 = 0x0A;
pub const PSMT8: u32 = 0x13;
pub const PSMT4: u32 = 0x14;
pub const PSMT8H: u32 = 0x1B;
pub const PSMT4HL: u32 = 0x24;
pub const PSMT4HH: u32 = 0x2C;
pub const PSMZ32: u32 = 0x30;
pub const PSMZ24: u32 = 0x31;
pub const PSMZ16: u32 = 0x32;
pub const PSMZ16S: u32 = 0x3A;

/// Block order in a page (rows of the page, top to bottom).
const BLOCK32: [[u32; 8]; 4] = [
    [0, 1, 4, 5, 16, 17, 20, 21],
    [2, 3, 6, 7, 18, 19, 22, 23],
    [8, 9, 12, 13, 24, 25, 28, 29],
    [10, 11, 14, 15, 26, 27, 30, 31],
];
const BLOCKZ32: [[u32; 8]; 4] = [
    [24, 25, 28, 29, 8, 9, 12, 13],
    [26, 27, 30, 31, 10, 11, 14, 15],
    [16, 17, 20, 21, 0, 1, 4, 5],
    [18, 19, 22, 23, 2, 3, 6, 7],
];
const BLOCK16: [[u32; 4]; 8] = [
    [0, 2, 8, 10], [1, 3, 9, 11], [4, 6, 12, 14], [5, 7, 13, 15],
    [16, 18, 24, 26], [17, 19, 25, 27], [20, 22, 28, 30], [21, 23, 29, 31],
];
const BLOCK16S: [[u32; 4]; 8] = [
    [0, 2, 16, 18], [1, 3, 17, 19], [8, 10, 24, 26], [9, 11, 25, 27],
    [4, 6, 20, 22], [5, 7, 21, 23], [12, 14, 28, 30], [13, 15, 29, 31],
];
const BLOCKZ16: [[u32; 4]; 8] = [
    [24, 26, 16, 18], [25, 27, 17, 19], [28, 30, 20, 22], [29, 31, 21, 23],
    [8, 10, 0, 2], [9, 11, 1, 3], [12, 14, 4, 6], [13, 15, 5, 7],
];
const BLOCKZ16S: [[u32; 4]; 8] = [
    [24, 26, 8, 10], [25, 27, 9, 11], [16, 18, 0, 2], [17, 19, 1, 3],
    [28, 30, 12, 14], [29, 31, 13, 15], [20, 22, 4, 6], [21, 23, 5, 7],
];

/// Word order inside a column (two rows of 8).
const COLUMN: [[u32; 8]; 2] = [[0, 1, 4, 5, 8, 9, 12, 13], [2, 3, 6, 7, 10, 11, 14, 15]];

/// The block a pixel is in: `bp` = base pointer (blocks), `bw` = width in 64-pixel units,
/// `pw`/`ph` = the page's size in pixels, `bw_`/`bh` = a block's size.
#[inline]
fn block_of<const R: usize, const C: usize>(table: &[[u32; C]; R], bp: u32, bw: u32, x: u32, y: u32, pw: u32, ph: u32) -> u32 {
    let (bkw, bkh) = (pw / C as u32, ph / R as u32);
    let pages_across = (bw * 64 / pw).max(1);
    let page = (y / ph) * pages_across + x / pw;
    (bp + page * 32 + table[((y % ph) / bkh) as usize][((x % pw) / bkw) as usize]) & 0x3FFF
}

/// Where a pixel is: the word, and the bit its value starts at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct At {
    pub word: usize,
    pub shift: u32,
}

#[inline]
pub fn locate(psm: u32, bp: u32, bw: u32, x: u32, y: u32) -> At {
    let (x, y) = (x & 0x7FF, y & 0x7FF);
    match psm {
        PSMCT16 | PSMCT16S | PSMZ16 | PSMZ16S => {
            let t = match psm { PSMCT16 => &BLOCK16, PSMCT16S => &BLOCK16S, PSMZ16 => &BLOCKZ16, _ => &BLOCKZ16S };
            let b = block_of(t, bp, bw, x, y, 64, 64);
            At { word: (b * 64 + ((y & 7) >> 1) * 16 + COLUMN[(y & 1) as usize][(x & 7) as usize]) as usize, shift: (x & 8) * 2 }
        }
        PSMT8 => {
            let b = block_of(&BLOCK32, bp, bw, x, y, 128, 64);
            let column = (y & 15) >> 2;
            let row = y & 3;
            // rows 2-3 of even columns, and rows 0-1 of odd ones, are shifted by 4 words
            let shifted = ((row >> 1) ^ (column & 1)) * 4;
            let word = b * 64 + column * 16 + COLUMN[(row & 1) as usize][((x + shifted) & 7) as usize];
            At { word: word as usize, shift: (((x & 15) >> 3) * 2 + (row >> 1)) * 8 }
        }
        PSMT4 => {
            let b = block_of(&BLOCK16, bp, bw, x, y, 128, 128);
            let column = (y & 15) >> 2;
            let row = y & 3;
            let shifted = ((row >> 1) ^ (column & 1)) * 4;
            let word = b * 64 + column * 16 + COLUMN[(row & 1) as usize][((x + shifted) & 7) as usize];
            At { word: word as usize, shift: (((x & 31) >> 3) * 2 + (row >> 1)) * 4 }
        }
        PSMZ32 | PSMZ24 => {
            let b = block_of(&BLOCKZ32, bp, bw, x, y, 64, 32);
            At { word: (b * 64 + ((y & 7) >> 1) * 16 + COLUMN[(y & 1) as usize][(x & 7) as usize]) as usize, shift: 0 }
        }
        // PSMCT32, PSMCT24 and the 8/4-bit formats that live in a 32-bit pixel's top byte
        _ => {
            let b = block_of(&BLOCK32, bp, bw, x, y, 64, 32);
            let shift = match psm { PSMT8H => 24, PSMT4HL => 24, PSMT4HH => 28, _ => 0 };
            At { word: (b * 64 + ((y & 7) >> 1) * 16 + COLUMN[(y & 1) as usize][(x & 7) as usize]) as usize, shift }
        }
    }
}

/// How many bits a pixel of this format has (and changes when written).
#[inline]
pub fn bits(psm: u32) -> u32 {
    match psm {
        PSMCT32 | PSMZ32 => 32,
        PSMCT24 | PSMZ24 => 24,
        PSMCT16 | PSMCT16S | PSMZ16 | PSMZ16S => 16,
        PSMT8 | PSMT8H => 8,
        _ => 4,
    }
}

#[inline]
pub fn read(vram: &[u32], psm: u32, bp: u32, bw: u32, x: u32, y: u32) -> u32 {
    let a = locate(psm, bp, bw, x, y);
    let mask = match bits(psm) { 32 => u32::MAX, n => (1 << n) - 1 };
    (vram[a.word] >> a.shift) & mask
}

#[inline]
pub fn write(vram: &mut [u32], psm: u32, bp: u32, bw: u32, x: u32, y: u32, v: u32) {
    let a = locate(psm, bp, bw, x, y);
    let mask = match bits(psm) { 32 => u32::MAX, n => ((1u32 << n) - 1) << a.shift };
    let w = &mut vram[a.word];
    *w = (*w & !mask) | ((v << a.shift) & mask);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn psmct32_blocks_and_columns() {
        // the first column of block 0: words 0,1,4,5,8,9,12,13 across, 2,3,6,7... below
        assert_eq!(locate(PSMCT32, 0, 1, 2, 0).word, 4);
        assert_eq!(locate(PSMCT32, 0, 1, 1, 1).word, 3);
        // the next column down is 16 words on; the block to the right is block 1
        assert_eq!(locate(PSMCT32, 0, 1, 0, 2).word, 16);
        assert_eq!(locate(PSMCT32, 0, 1, 8, 0).word, 64);
        // block 4 is two blocks across; the block under block 0 is block 2
        assert_eq!(locate(PSMCT32, 0, 1, 16, 0).word, 4 * 64);
        assert_eq!(locate(PSMCT32, 0, 1, 0, 8).word, 2 * 64);
        // a buffer 2 pages wide: the second page is 2048 words on; the next page row too
        assert_eq!(locate(PSMCT32, 0, 2, 64, 0).word, 2048);
        assert_eq!(locate(PSMCT32, 0, 2, 0, 32).word, 2 * 2048);
        // the Z order: block 24 first
        assert_eq!(locate(PSMZ32, 0, 1, 0, 0).word, 24 * 64);
        // starting at block 1: the blocks are counted from there (manual 8.5)
        assert_eq!(locate(PSMCT32, 1, 1, 0, 0).word, 64);
        assert_eq!(locate(PSMCT32, 1, 1, 56, 24).word, 32 * 64);
    }

    #[test]
    fn psmct16_halves_and_block_order() {
        assert_eq!(locate(PSMCT16, 0, 1, 0, 0), At { word: 0, shift: 0 });
        assert_eq!(locate(PSMCT16, 0, 1, 8, 0), At { word: 0, shift: 16 });
        assert_eq!(locate(PSMCT16, 0, 1, 16, 0).word, 2 * 64, "block 2 is to the right");
        assert_eq!(locate(PSMCT16, 0, 1, 0, 8).word, 64, "block 1 is below");
        assert_eq!(locate(PSMCT16S, 0, 1, 32, 0).word, 16 * 64);
    }

    /// The manual's 8.6.2 table: which PSMT8 pixels (numbered in reading order across a 16x4
    /// column) end up in each byte of the column's first word, A.
    #[test]
    fn psmt8_matches_the_manuals_conversion_table() {
        let pixel_in_word0 = |column: u32| {
            let mut bytes = [99u32; 4];
            for n in 0..64 {
                let (x, y) = (n % 16, n / 16 + column * 4);
                let a = locate(PSMT8, 0, 2, x, y);
                if a.word == (column * 16) as usize { bytes[(a.shift / 8) as usize] = n; }
            }
            bytes
        };
        // column 0, word A, bit 0 up: 0, 36, 8, 44
        assert_eq!(pixel_in_word0(0), [0, 36, 8, 44]);
        // column 1, word A: 4, 32, 12, 40
        assert_eq!(pixel_in_word0(1), [4, 32, 12, 40]);
    }

    /// The same for PSMT4 (8.6.1): column 0, word A holds pixels 0, 68, 8, 76, 16, 84, 24, 92.
    #[test]
    fn psmt4_matches_the_manuals_conversion_table() {
        let mut nibbles = [999u32; 8];
        for n in 0..128 {
            let (x, y) = (n % 32, n / 32);
            let a = locate(PSMT4, 0, 2, x, y);
            if a.word == 0 { nibbles[(a.shift / 4) as usize] = n; }
        }
        assert_eq!(nibbles, [0, 68, 8, 76, 16, 84, 24, 92]);
    }

    #[test]
    fn writes_only_change_their_own_bits() {
        let mut v = vec![0u32; WORDS];
        write(&mut v, PSMCT32, 0, 1, 0, 0, 0x1122_3344);
        write(&mut v, PSMT8H, 0, 1, 0, 0, 0xAB);
        assert_eq!(v[0], 0xAB22_3344);
        write(&mut v, PSMCT24, 0, 1, 0, 0, 0xFF_FFFF);
        assert_eq!(v[0], 0xABFF_FFFF);
        write(&mut v, PSMT4HL, 0, 1, 0, 0, 0x5);
        assert_eq!(read(&v, PSMT4HH, 0, 1, 0, 0), 0xA);
        assert_eq!(read(&v, PSMT4HL, 0, 1, 0, 0), 0x5);
        write(&mut v, PSMCT16, 0, 1, 8, 0, 0xBEEF);
        assert_eq!(v[0] >> 16, 0xBEEF);
    }
}

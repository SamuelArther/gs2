//! The IPU: the EE's picture decoder (EE User's Manual chapter 8). It reads an MPEG-2 (or
//! MPEG-1) bit stream that DMA channel 4 pours into its input FIFO, and decodes it a piece at a
//! time, as the program asks with commands written to IPU_CMD:
//!
//! | Code | Command | What it does |
//! |---|---|---|
//! | 0 | BCLR | empty the input FIFO; start the next data at bit BP |
//! | 1 | IDEC | decode a whole slice of an I-picture into RGB pixels, macroblock by macroblock |
//! | 2 | BDEC | decode one macroblock into RAW16 (signed 16-bit Y, Cb, Cr), for the program to add motion compensation |
//! | 3 | VDEC | decode one variable-length symbol (address increment, macroblock type, motion code, dual-prime vector) into IPU_CMD |
//! | 4 | FDEC | look at the next 32 bits (into IPU_CMD) |
//! | 5 | SETIQ | load an inverse quantisation matrix (64 bytes from the stream) |
//! | 6 | SETVQ | load the 16-colour table for vector quantisation |
//! | 7 | CSC | YCbCr (RAW8) macroblocks to RGB32 or RGB16 |
//! | 8 | PACK | RGB32 macroblocks to RGB16 or 4-bit indexes |
//! | 9 | SETTH | the two thresholds for making alpha from colour |
//!
//! Each command can skip FB bits first. Results come out of the output FIFO, through DMA
//! channel 3 (or IPU_CMD for VDEC/FDEC). Everything except BCLR ends with the IPU interrupt
//! (INTC 8).
//!
//! The decoding (VLC tables, inverse quantisation, the inverse DCT) follows ISO/IEC 13818-2; the
//! colour conversion, dithering and vector quantisation follow the manual's own integer recipes
//! (8.6). A command that runs out of stream waits for more (the IPU is busy meanwhile) and picks
//! up where it was: each macroblock is decoded from its start again once there's enough data,
//! which gives the same result. Commands take no time yet.
//!
//! | Address | Register |
//! |---|---|
//! | 0x1000_2000 | IPU_CMD: write a command; read a VDEC/FDEC result (bit 63 busy) |
//! | 0x1000_2010 | IPU_CTRL: FIFO counts, CBP, ECD/SCD (error / start code found), IDP, AS, IVF, QST, MP1, PCT, RST, BUSY |
//! | 0x1000_2020 | IPU_BP: bit position in the first quadword, IFC, FP |
//! | 0x1000_2030 | IPU_TOP: the next 32 bits of the stream (bit 63 busy) |
//! | 0x1000_7000 | the output FIFO (read) |
//! | 0x1000_7010 | the input FIFO (write) |

use std::collections::VecDeque;
use std::sync::OnceLock;

const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21, 28,
    35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];
const ALTERNATE: [usize; 64] = [
    0, 8, 16, 24, 1, 9, 2, 10, 17, 25, 32, 40, 48, 56, 57, 49, 41, 33, 26, 18, 3, 11, 4, 12, 19, 27, 34, 42, 50, 58, 35, 43,
    51, 59, 20, 28, 5, 13, 6, 14, 21, 29, 36, 44, 52, 60, 37, 45, 53, 61, 22, 30, 7, 15, 23, 31, 38, 46, 54, 62, 39, 47, 55, 63,
];
const NONLINEAR_Q: [i32; 32] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 10, 12, 14, 16, 18, 20, 22, 24, 28, 32, 36, 40, 44, 48, 52, 56, 64, 72, 80, 88, 96, 104, 112,
];
/// The default intra matrix (13818-2 6.3.11), in raster order; the non-intra default is all 16.
const DEFAULT_INTRA: [u8; 64] = [
    8, 16, 19, 22, 26, 27, 29, 34, 16, 16, 22, 24, 27, 29, 34, 37, 19, 22, 26, 27, 29, 34, 34, 38, 22, 22, 26, 27, 29, 34, 37, 40,
    22, 26, 27, 29, 32, 35, 40, 48, 26, 27, 29, 32, 35, 40, 48, 58, 26, 27, 29, 34, 38, 46, 56, 69, 27, 29, 35, 38, 46, 56, 69, 83,
];
/// The ordered dither (8.6.2), in half steps.
const DITHER: [[i32; 4]; 4] = [[-8, 0, -6, 2], [4, -4, 6, -2], [-5, 3, -7, 1], [7, -1, 5, -3]];

// ---- variable-length code tables (13818-2 annex B) ------------------------------------------

/// (code, length) for the DCT coefficient tables B.14 and B.15, in the order of RUN_LEVEL;
/// the sign bit follows each.
const B14: [(u32, u32); 111] = [
    (0x3, 2), (0x4, 4), (0x5, 5), (0x6, 7), (0x26, 8), (0x21, 8), (0xa, 10), (0x1d, 12), (0x18, 12), (0x13, 12), (0x10, 12),
    (0x1a, 13), (0x19, 13), (0x18, 13), (0x17, 13), (0x1f, 14), (0x1e, 14), (0x1d, 14), (0x1c, 14), (0x1b, 14), (0x1a, 14),
    (0x19, 14), (0x18, 14), (0x17, 14), (0x16, 14), (0x15, 14), (0x14, 14), (0x13, 14), (0x12, 14), (0x11, 14), (0x10, 14),
    (0x18, 15), (0x17, 15), (0x16, 15), (0x15, 15), (0x14, 15), (0x13, 15), (0x12, 15), (0x11, 15), (0x10, 15),
    (0x3, 3), (0x6, 6), (0x25, 8), (0xc, 10), (0x1b, 12), (0x16, 13), (0x15, 13), (0x1f, 15), (0x1e, 15), (0x1d, 15),
    (0x1c, 15), (0x1b, 15), (0x1a, 15), (0x19, 15), (0x13, 16), (0x12, 16), (0x11, 16), (0x10, 16),
    (0x5, 4), (0x4, 7), (0xb, 10), (0x14, 12), (0x14, 13), (0x7, 5), (0x24, 8), (0x1c, 12), (0x13, 13), (0x6, 5), (0xf, 10),
    (0x12, 12), (0x7, 6), (0x9, 10), (0x12, 13), (0x5, 6), (0x1e, 12), (0x14, 16), (0x4, 6), (0x15, 12), (0x7, 7), (0x11, 12),
    (0x5, 7), (0x11, 13), (0x27, 8), (0x10, 13), (0x23, 8), (0x1a, 16), (0x22, 8), (0x19, 16), (0x20, 8), (0x18, 16),
    (0xe, 10), (0x17, 16), (0xd, 10), (0x16, 16), (0x8, 10), (0x15, 16), (0x1f, 12), (0x1a, 12), (0x19, 12), (0x17, 12),
    (0x16, 12), (0x1f, 13), (0x1e, 13), (0x1d, 13), (0x1c, 13), (0x1b, 13), (0x1f, 16), (0x1e, 16), (0x1d, 16), (0x1c, 16),
    (0x1b, 16),
];
const B15: [(u32, u32); 111] = [
    (0x2, 2), (0x6, 3), (0x7, 4), (0x1c, 5), (0x1d, 5), (0x5, 6), (0x4, 6), (0x7b, 7), (0x7c, 7), (0x23, 8), (0x22, 8),
    (0xfa, 8), (0xfb, 8), (0xfe, 8), (0xff, 8), (0x1f, 14), (0x1e, 14), (0x1d, 14), (0x1c, 14), (0x1b, 14), (0x1a, 14),
    (0x19, 14), (0x18, 14), (0x17, 14), (0x16, 14), (0x15, 14), (0x14, 14), (0x13, 14), (0x12, 14), (0x11, 14), (0x10, 14),
    (0x18, 15), (0x17, 15), (0x16, 15), (0x15, 15), (0x14, 15), (0x13, 15), (0x12, 15), (0x11, 15), (0x10, 15),
    (0x2, 3), (0x6, 5), (0x79, 7), (0x27, 8), (0x20, 8), (0x16, 13), (0x15, 13), (0x1f, 15), (0x1e, 15), (0x1d, 15),
    (0x1c, 15), (0x1b, 15), (0x1a, 15), (0x19, 15), (0x13, 16), (0x12, 16), (0x11, 16), (0x10, 16),
    (0x5, 5), (0x7, 7), (0xfc, 8), (0xc, 10), (0x14, 13), (0x7, 5), (0x26, 8), (0x1c, 12), (0x13, 13), (0x6, 6), (0xfd, 8),
    (0x12, 12), (0x7, 6), (0x4, 9), (0x12, 13), (0x6, 7), (0x1e, 12), (0x14, 16), (0x4, 7), (0x15, 12), (0x5, 7), (0x11, 12),
    (0x78, 7), (0x11, 13), (0x7a, 7), (0x10, 13), (0x21, 8), (0x1a, 16), (0x25, 8), (0x19, 16), (0x24, 8), (0x18, 16),
    (0x5, 9), (0x17, 16), (0x7, 9), (0x16, 16), (0xd, 10), (0x15, 16), (0x1f, 12), (0x1a, 12), (0x19, 12), (0x17, 12),
    (0x16, 12), (0x1f, 13), (0x1e, 13), (0x1d, 13), (0x1c, 13), (0x1b, 13), (0x1f, 16), (0x1e, 16), (0x1d, 16), (0x1c, 16),
    (0x1b, 16),
];
/// (run, level) for each entry of B14/B15.
const RUN_LEVEL: [(u8, u8); 111] = [
    (0, 1), (0, 2), (0, 3), (0, 4), (0, 5), (0, 6), (0, 7), (0, 8), (0, 9), (0, 10), (0, 11), (0, 12), (0, 13), (0, 14), (0, 15),
    (0, 16), (0, 17), (0, 18), (0, 19), (0, 20), (0, 21), (0, 22), (0, 23), (0, 24), (0, 25), (0, 26), (0, 27), (0, 28),
    (0, 29), (0, 30), (0, 31), (0, 32), (0, 33), (0, 34), (0, 35), (0, 36), (0, 37), (0, 38), (0, 39), (0, 40),
    (1, 1), (1, 2), (1, 3), (1, 4), (1, 5), (1, 6), (1, 7), (1, 8), (1, 9), (1, 10), (1, 11), (1, 12), (1, 13), (1, 14),
    (1, 15), (1, 16), (1, 17), (1, 18),
    (2, 1), (2, 2), (2, 3), (2, 4), (2, 5), (3, 1), (3, 2), (3, 3), (3, 4), (4, 1), (4, 2), (4, 3), (5, 1), (5, 2), (5, 3),
    (6, 1), (6, 2), (6, 3), (7, 1), (7, 2), (8, 1), (8, 2), (9, 1), (9, 2), (10, 1), (10, 2), (11, 1), (11, 2), (12, 1),
    (12, 2), (13, 1), (13, 2), (14, 1), (14, 2), (15, 1), (15, 2), (16, 1), (16, 2), (17, 1), (18, 1), (19, 1), (20, 1),
    (21, 1), (22, 1), (23, 1), (24, 1), (25, 1), (26, 1), (27, 1), (28, 1), (29, 1), (30, 1), (31, 1),
];
/// coded_block_pattern (B.9): (code, length) for each pattern 0-63
const CBP: [(u32, u32); 64] = [
    (0x1, 9), (0xb, 5), (0x9, 5), (0xd, 6), (0xd, 4), (0x17, 7), (0x13, 7), (0x1f, 8), (0xc, 4), (0x16, 7), (0x12, 7),
    (0x1e, 8), (0x13, 5), (0x1b, 8), (0x17, 8), (0x13, 8), (0xb, 4), (0x15, 7), (0x11, 7), (0x1d, 8), (0x11, 5), (0x19, 8),
    (0x15, 8), (0x11, 8), (0xf, 6), (0xf, 8), (0xd, 8), (0x3, 9), (0xf, 5), (0xb, 8), (0x7, 8), (0x7, 9), (0xa, 4), (0x14, 7),
    (0x10, 7), (0x1c, 8), (0xe, 6), (0xe, 8), (0xc, 8), (0x2, 9), (0x10, 5), (0x18, 8), (0x14, 8), (0x10, 8), (0xe, 5),
    (0xa, 8), (0x6, 8), (0x6, 9), (0x12, 5), (0x1a, 8), (0x16, 8), (0x12, 8), (0xd, 5), (0x9, 8), (0x5, 8), (0x5, 9),
    (0xc, 5), (0x8, 8), (0x4, 8), (0x4, 9), (0x7, 3), (0xa, 5), (0x8, 5), (0xc, 6),
];
/// dct_dc_size_luminance / chrominance (B.12, B.13): (code, length) for sizes 0-11
const DC_LUMA: [(u32, u32); 12] =
    [(0x4, 3), (0x0, 2), (0x1, 2), (0x5, 3), (0x6, 3), (0xe, 4), (0x1e, 5), (0x3e, 6), (0x7e, 7), (0xfe, 8), (0x1fe, 9), (0x1ff, 9)];
const DC_CHROMA: [(u32, u32); 12] = [
    (0x0, 2), (0x1, 2), (0x2, 2), (0x6, 3), (0xe, 4), (0x1e, 5), (0x3e, 6), (0x7e, 7), (0xfe, 8), (0x1fe, 9), (0x3fe, 10), (0x3ff, 10),
];
/// macroblock_address_increment (B.1): codes for 1-33
const MBAI: [(u32, u32); 33] = [
    (0x1, 1), (0x3, 3), (0x2, 3), (0x3, 4), (0x2, 4), (0x3, 5), (0x2, 5), (0x7, 7), (0x6, 7), (0xb, 8), (0xa, 8), (0x9, 8),
    (0x8, 8), (0x7, 8), (0x6, 8), (0x17, 10), (0x16, 10), (0x15, 10), (0x14, 10), (0x13, 10), (0x12, 10), (0x23, 11),
    (0x22, 11), (0x21, 11), (0x20, 11), (0x1f, 11), (0x1e, 11), (0x1d, 11), (0x1c, 11), (0x1b, 11), (0x1a, 11), (0x19, 11),
    (0x18, 11),
];
/// macroblock_type (B.2-B.4, and D-pictures): (code, length, value) for picture types 1-4
const MBT: [&[(u32, u32, u32)]; 4] = [
    &[(1, 1, 0x01), (1, 2, 0x11)],
    &[(1, 1, 0x0a), (1, 2, 0x02), (1, 3, 0x08), (3, 5, 0x01), (2, 5, 0x1a), (1, 5, 0x12), (1, 6, 0x11)],
    &[(2, 2, 0x0c), (3, 2, 0x0e), (2, 3, 0x04), (3, 3, 0x06), (2, 4, 0x08), (3, 4, 0x0a), (3, 5, 0x01), (2, 5, 0x1e),
      (3, 6, 0x1a), (2, 6, 0x16), (1, 6, 0x11)],
    &[(1, 1, 0x01)],
];
/// motion_code (B.10): codes for 0-16, the sign bit follows (except for 0)
const MOTION: [(u32, u32); 17] = [
    (1, 1), (1, 2), (1, 3), (1, 4), (3, 6), (5, 7), (4, 7), (3, 7), (0xb, 9), (0xa, 9), (9, 9), (0x11, 10), (0x10, 10),
    (0xf, 10), (0xe, 10), (0xd, 10), (0xc, 10),
];

/// A lookup table: indexed by the next `bits` bits, the code's length and value.
struct Vlc {
    bits: u32,
    table: Vec<(u8, i32)>,
}

impl Vlc {
    fn new(bits: u32, codes: &[(u32, u32, i32)]) -> Vlc {
        let mut table = vec![(0u8, 0); 1 << bits];
        for &(code, len, value) in codes {
            let shift = bits - len;
            for i in 0..1 << shift {
                let at = ((code << shift) | i) as usize;
                assert_eq!(table[at].0, 0, "overlapping codes");
                table[at] = (len as u8, value);
            }
        }
        Vlc { bits, table }
    }
}

const EOB: i32 = -1;
const ESCAPE: i32 = -2;

struct Tables {
    b14: Vlc,
    b15: Vlc,
    cbp: Vlc,
    dc: [Vlc; 2],
    mbai: [Vlc; 2],
    mbt: Vec<Vlc>,
    motion: Vlc,
}

fn tables() -> &'static Tables {
    static T: OnceLock<Tables> = OnceLock::new();
    T.get_or_init(|| {
        let dct = |codes: &[(u32, u32); 111], eob: (u32, u32)| {
            let mut v: Vec<(u32, u32, i32)> = codes.iter().enumerate().map(|(i, &(c, l))| (c, l, i as i32)).collect();
            v.push((eob.0, eob.1, EOB));
            v.push((1, 6, ESCAPE));
            Vlc::new(16, &v)
        };
        let list = |codes: &[(u32, u32)]| codes.iter().enumerate().map(|(i, &(c, l))| (c, l, i as i32)).collect::<Vec<_>>();
        let mbai = |mp1: bool| {
            let mut v: Vec<(u32, u32, i32)> = MBAI.iter().enumerate().map(|(i, &(c, l))| (c, l, i as i32 + 1)).collect();
            v.push((0x8, 11, 0x23));
            if mp1 { v.push((0xf, 11, 0x22)); }
            Vlc::new(11, &v)
        };
        let mut motion = vec![(1, 1, 0)];
        for (m, &(c, l)) in MOTION.iter().enumerate().skip(1) {
            motion.push((c << 1, l + 1, m as i32));
            motion.push((c << 1 | 1, l + 1, -(m as i32)));
        }
        Tables {
            b14: dct(&B14, (0x2, 2)),
            b15: dct(&B15, (0x6, 4)),
            cbp: Vlc::new(9, &list(&CBP)),
            dc: [Vlc::new(9, &list(&DC_LUMA)), Vlc::new(10, &list(&DC_CHROMA))],
            mbai: [mbai(false), mbai(true)],
            mbt: MBT.iter().map(|t| Vlc::new(6, &t.iter().map(|&(c, l, v)| (c, l, v as i32)).collect::<Vec<_>>())).collect(),
            motion: Vlc::new(11, &motion),
        }
    })
}

/// The inverse DCT's cosines: C(u)/2 * cos((2x+1)uπ/16), by [x][u].
fn cosines() -> &'static [[f64; 8]; 8] {
    static C: OnceLock<[[f64; 8]; 8]> = OnceLock::new();
    C.get_or_init(|| {
        let mut c = [[0.0; 8]; 8];
        for (x, row) in c.iter_mut().enumerate() {
            for (u, e) in row.iter_mut().enumerate() {
                let cu = if u == 0 { std::f64::consts::FRAC_1_SQRT_2 } else { 1.0 };
                *e = cu / 2.0 * ((2 * x + 1) as f64 * u as f64 * std::f64::consts::PI / 16.0).cos();
            }
        }
        c
    })
}

/// The 8x8 inverse DCT (raster order in and out), rounded and saturated to -256..255.
fn idct(f: &[i32; 64]) -> [i32; 64] {
    let c = cosines();
    let mut tmp = [0.0f64; 64];
    // rows: along u for each v
    for v in 0..8 {
        if f[v * 8..v * 8 + 8].iter().all(|&x| x == 0) { continue; }
        for x in 0..8 {
            tmp[v * 8 + x] = (0..8).map(|u| c[x][u] * f[v * 8 + u] as f64).sum();
        }
    }
    let mut out = [0; 64];
    for x in 0..8 {
        for y in 0..8 {
            let s: f64 = (0..8).map(|v| c[y][v] * tmp[v * 8 + x]).sum();
            out[y * 8 + x] = (s.round() as i32).clamp(-256, 255);
        }
    }
    out
}

/// Why a command stopped before the end.
#[derive(Debug, PartialEq)]
enum Stop {
    /// it needs more of the stream
    Data,
    /// the stream has something it can't decode (ECD)
    Error,
}

type Res<T> = Result<T, Stop>;

// IPU_CTRL bits
const ECD: u32 = 1 << 14;
const SCD: u32 = 1 << 15;
const AS: u32 = 1 << 20;
const IVF: u32 = 1 << 21;
const QST: u32 = 1 << 22;
const MP1: u32 = 1 << 23;
const CTRL_WRITABLE: u32 = 0x07F3_0000;

pub struct Ipu {
    /// the input FIFO and the IPU's own buffer: the stream, as big-endian quadwords
    input: VecDeque<u128>,
    /// bits of the first quadword already used
    pos: usize,
    /// a quadword being written to the input FIFO 32 bits at a time
    partial: [u32; 4],
    pub out: VecDeque<[u32; 4]>,
    /// the output quadword being read 32 bits at a time
    out_latch: [u32; 4],
    ctrl: u32,
    /// the command running (IPU_CTRL.BUSY), its option bits, and whether its FB is skipped yet
    busy: bool,
    cmd: u32,
    fb_left: u32,
    /// IPU_CMD's result
    data: u32,
    /// the command is waiting for more stream
    starved: bool,
    /// the inverse quantisation matrices (raster order): intra, non-intra
    iq: [[u8; 64]; 2],
    vq: [u16; 16],
    th: [i32; 2],
    /// DC prediction for Y, Cb, Cr
    dc_pred: [i32; 3],
    /// IDEC's quantiser scale code, and whether it's past its first macroblock
    idec_qsc: u32,
    idec_first: bool,
    /// macroblocks still to do for CSC/PACK
    mbc: u32,
    pub irq: bool,
    /// macroblocks decoded or converted, by command (IDEC, BDEC, CSC, PACK)
    pub macroblocks: [u64; 4],
    pub commands: [u64; 16],
    /// The blocks of the macroblock being decoded that came out whole on an earlier try (a
    /// macroblock that runs out of stream is tried again from its start as more arrives).
    /// Same place in the stream, same DC predictions, same settings: same answer, so it isn't
    /// worked out again. (A speed trick that changes nothing; forgotten once the macroblock is
    /// done and whenever a command or IPU_CTRL changes.)
    memo: [Option<BlockMemo>; 6],
}

#[derive(Clone, Copy)]
struct BlockMemo {
    /// where the block started, the DC predictions then, and how it was decoded
    pos: usize,
    dc: [i32; 3],
    intra: bool,
    qs: i32,
    /// where it ended, the DC predictions after it, and its pixels
    end: usize,
    dc_after: [i32; 3],
    pix: [i32; 64],
}

impl Default for Ipu {
    fn default() -> Self { Ipu::new() }
}

impl Ipu {
    pub fn new() -> Ipu {
        Ipu {
            input: VecDeque::new(),
            pos: 0,
            partial: [0; 4],
            out: VecDeque::new(),
            out_latch: [0; 4],
            ctrl: 0,
            busy: false,
            cmd: 0,
            fb_left: 0,
            data: 0,
            starved: false,
            iq: [DEFAULT_INTRA, [16; 64]],
            vq: [0; 16],
            th: [0; 2],
            dc_pred: [128; 3],
            idec_qsc: 0,
            idec_first: true,
            mbc: 0,
            irq: false,
            macroblocks: [0; 4],
            commands: [0; 16],
            memo: [None; 6],
        }
    }

    /// The state, for looking at.
    pub fn describe(&self) -> String {
        format!("busy {} cmd {:08x} starved {} in {} pos {} out {} ctrl {:08x} data {:08x}", self.busy, self.cmd, self.starved,
            self.input.len(), self.pos, self.out.len(), self.ctrl, self.data)
    }

    pub fn owns(addr: u32) -> bool { matches!(addr, 0x1000_2000..=0x1000_203F | 0x1000_7000..=0x1000_701F) }

    // ---- the stream ---------------------------------------------------------------------

    fn available(&self) -> usize { (self.input.len() * 128).saturating_sub(self.pos) }

    /// The next `n` (up to 32) bits, without using them.
    fn peek(&self, n: u32) -> Res<u32> {
        if n == 0 { return Ok(0); }
        if self.available() < n as usize { return Err(Stop::Data); }
        let (q, b) = (self.pos / 128, self.pos % 128);
        let mut v = self.input[q] << b;
        if b + n as usize > 128 { v |= self.input[q + 1] >> (128 - b); }
        Ok((v >> (128 - n)) as u32)
    }

    /// The next `n` bits, padded with zeros past the end of what's here, and how many are real.
    fn peek_padded(&self, n: u32) -> (u32, usize) {
        let have = self.available().min(n as usize);
        let v = self.peek(have as u32).unwrap_or(0);
        (if have == 0 { 0 } else { v << (n as usize - have) }, have)
    }

    /// Stop (for more stream) unless `n` more bits are here.
    fn need(&self, n: usize) -> Res<()> {
        if self.available() < n { Err(Stop::Data) } else { Ok(()) }
    }

    fn skip(&mut self, n: u32) -> Res<()> {
        if self.available() < n as usize { return Err(Stop::Data); }
        self.pos += n as usize;
        Ok(())
    }

    fn get(&mut self, n: u32) -> Res<u32> {
        let v = self.peek(n)?;
        self.pos += n as usize;
        Ok(v)
    }

    fn vlc(&mut self, t: &Vlc) -> Res<i32> {
        let (bits, have) = self.peek_padded(t.bits);
        let (len, value) = t.table[bits as usize];
        if len == 0 {
            return Err(if have < t.bits as usize { Stop::Data } else { Stop::Error });
        }
        if len as usize > have { return Err(Stop::Data); }
        self.pos += len as usize;
        Ok(value)
    }

    /// Drop the quadwords that are used up.
    fn commit(&mut self) {
        while self.pos >= 128 && !self.input.is_empty() {
            self.input.pop_front();
            self.pos -= 128;
        }
    }

    /// Can the input FIFO take a quadword? (8 of them, or more while a command waits for them.)
    pub fn wants_input(&self) -> bool { self.input.len() < 8 || (self.busy && self.starved) }

    pub fn push_input(&mut self, q: [u32; 4]) {
        let bytes: Vec<u8> = q.iter().flat_map(|w| w.to_le_bytes()).collect();
        self.input.push_back(u128::from_be_bytes(bytes.try_into().unwrap()));
        self.starved = false;
        self.run();
    }

    pub fn pop_output(&mut self) -> Option<[u32; 4]> {
        let q = self.out.pop_front();
        if q.is_some() && self.busy { self.run(); }
        q
    }

    fn put_out(&mut self, bytes: &[u8]) {
        for c in bytes.chunks(16) {
            self.out.push_back(std::array::from_fn(|i| u32::from_le_bytes(c[4 * i..4 * i + 4].try_into().unwrap())));
        }
    }

    // ---- registers ----------------------------------------------------------------------

    fn fifo_counts(&self) -> (u32, u32) {
        let n = self.input.len() as u32;
        let fp = n.min(2);
        ((n - fp).min(8), fp)
    }

    pub fn read32(&mut self, addr: u32) -> u32 {
        match addr {
            0x1000_2000 => self.data,
            0x1000_2004 => if self.busy && matches!(self.cmd >> 28, 3 | 4) { 1 << 31 } else { 0 },
            0x1000_2010 => {
                let (ifc, _) = self.fifo_counts();
                ifc | (self.out.len().min(8) as u32) << 4 | self.ctrl | if self.busy { 1 << 31 } else { 0 }
            }
            0x1000_2020 => {
                let (ifc, fp) = self.fifo_counts();
                (self.pos % 128) as u32 | ifc << 8 | fp << 16
            }
            0x1000_2030 => self.peek_padded(32).0,
            0x1000_2034 => if self.available() < 32 || self.busy { 1 << 31 } else { 0 },
            0x1000_7000..=0x1000_700F => {
                let i = (addr as usize >> 2) & 3;
                if i == 0 { self.out_latch = self.pop_output().unwrap_or([0; 4]); }
                self.out_latch[i]
            }
            _ => 0,
        }
    }

    pub fn write32(&mut self, addr: u32, v: u32) {
        match addr {
            0x1000_2000 => self.command(v),
            0x1000_2010 => {
                self.memo = [None; 6];
                if v & (1 << 30) != 0 { self.reset(); }
                self.ctrl = (self.ctrl & !CTRL_WRITABLE) | (v & CTRL_WRITABLE);
            }
            0x1000_7010..=0x1000_701F => {
                let i = (addr as usize >> 2) & 3;
                self.partial[i] = v;
                if i == 3 { self.push_input(self.partial); }
            }
            _ => {}
        }
    }

    fn reset(&mut self) {
        self.memo = [None; 6];
        self.input.clear();
        self.out.clear();
        self.pos = 0;
        self.busy = false;
        self.starved = false;
        self.ctrl &= CTRL_WRITABLE;
        self.dc_pred = [128; 3];
    }

    fn command(&mut self, v: u32) {
        self.memo = [None; 6];
        let code = v >> 28;
        self.commands[code as usize] += 1;
        if code == 0 {
            // BCLR: the FIFO is emptied, and the next data starts at bit BP
            self.input.clear();
            self.pos = (v & 0x7F) as usize;
            return;
        }
        self.cmd = v;
        self.busy = true;
        self.starved = false;
        self.ctrl &= !(ECD | SCD);
        self.fb_left = v & 0x3F;
        match code {
            1 => {
                self.idec_qsc = v >> 16 & 0x1F;
                self.idec_first = true;
                self.dc_pred = [self.dc_reset(); 3];
            }
            2 if v >> 26 & 1 != 0 => self.dc_pred = [self.dc_reset(); 3],
            7 | 8 => self.mbc = v & 0x7FF,
            9 => {
                self.th = [(v & 0x1FF) as i32, (v >> 16 & 0x1FF) as i32];
            }
            _ => {}
        }
        self.run();
    }

    fn dc_reset(&self) -> i32 {
        if self.ctrl & MP1 != 0 { 128 } else { 128 << (self.ctrl >> 16 & 3) }
    }

    fn finish(&mut self) {
        self.busy = false;
        self.starved = false;
        self.irq = true;
    }

    /// Carry on with the command as far as the stream allows.
    pub fn run(&mut self) {
        while self.busy {
            let (pos, dc) = (self.pos, self.dc_pred);
            match self.step() {
                Ok(done) => {
                    self.memo = [None; 6];
                    self.fb_left = 0;
                    self.commit();
                    if done { self.finish(); }
                }
                Err(Stop::Data) => {
                    self.pos = pos;
                    self.dc_pred = dc;
                    self.starved = true;
                    return;
                }
                Err(Stop::Error) => {
                    self.memo = [None; 6];
                    self.pos = pos;
                    self.dc_pred = dc;
                    self.commit();
                    self.ctrl |= ECD;
                    self.finish();
                }
            }
        }
    }

    /// One piece of the command (all of it, or one macroblock). Is the command done?
    fn step(&mut self) -> Res<bool> {
        let v = self.cmd;
        let fb = self.fb_left;
        match v >> 28 {
            1 => {
                self.skip(fb)?;
                self.idec_macroblock()
            }
            2 => {
                self.skip(fb)?;
                self.bdec()?;
                Ok(true)
            }
            3 => {
                self.skip(fb)?;
                self.vdec()?;
                Ok(true)
            }
            4 => {
                self.skip(fb)?;
                self.data = self.peek(32)?;
                Ok(true)
            }
            5 => {
                // (not enough stream yet: stop before reading any of it, as reading it all
                // would, without reading it all again every time a quadword arrives)
                self.need(fb as usize + 64 * 8)?;
                self.skip(fb)?;
                let mut m = [0u8; 64];
                for &z in ZIGZAG.iter() { m[z] = self.get(8)? as u8; }
                self.iq[(v >> 27 & 1) as usize] = m;
                Ok(true)
            }
            6 => {
                self.need(16 * 16)?;
                let mut t = [0u16; 16];
                for e in t.iter_mut() {
                    let (lo, hi) = (self.get(8)?, self.get(8)?);
                    *e = (lo | hi << 8) as u16;
                }
                self.vq = t;
                Ok(true)
            }
            7 => {
                if self.mbc == 0 { return Ok(true); }
                self.need(384 * 8)?;
                let mut raw = [0u8; 384];
                for b in raw.iter_mut() { *b = self.get(8)? as u8; }
                let px = self.csc(&raw, v >> 27 & 1 != 0, v >> 26 & 1 != 0, false);
                self.put_out(&px);
                self.macroblocks[2] += 1;
                self.mbc -= 1;
                Ok(self.mbc == 0)
            }
            8 => {
                if self.mbc == 0 { return Ok(true); }
                self.need(256 * 4 * 8)?;
                let mut rgba = [[0u32; 4]; 256];
                for p in rgba.iter_mut() {
                    let (r, g, b, a) = (self.get(8)?, self.get(8)?, self.get(8)?, self.get(8)?);
                    *p = [r, g, b, a];
                }
                let px = self.pack(&rgba, v >> 27 & 1 != 0, v >> 26 & 1 != 0);
                self.put_out(&px);
                self.macroblocks[3] += 1;
                self.mbc -= 1;
                Ok(self.mbc == 0)
            }
            // SETTH (and the undefined codes): nothing more to do
            _ => Ok(true),
        }
    }

    fn vdec(&mut self) -> Res<()> {
        let t = tables();
        let start = self.pos;
        let value = match self.cmd >> 26 & 3 {
            0 => self.vlc(&t.mbai[(self.ctrl & MP1 != 0) as usize]).or_else(|e| if e == Stop::Error { Ok(0) } else { Err(e) })?,
            1 => {
                let pct = (self.ctrl >> 24 & 7) as usize;
                if (1..=4).contains(&pct) {
                    self.vlc(&t.mbt[pct - 1]).or_else(|e| if e == Stop::Error { Ok(0) } else { Err(e) })?
                } else { 0 }
            }
            2 => self.vlc(&t.motion).or_else(|e| if e == Stop::Error { Ok(0) } else { Err(e) })?,
            _ => match self.peek(2)? {
                0 | 1 => { self.pos += 1; 0 }
                2 => { self.pos += 2; 1 }
                _ => { self.pos += 2; -1 }
            },
        };
        // (an error decodes as 0 and uses nothing)
        let len = (self.pos - start) as u32;
        if value == 0 && len == 0 { self.data = 0; } else { self.data = len << 16 | (value as u32 & 0xFFFF); }
        if self.available() < 32 { return Err(Stop::Data); }
        Ok(())
    }

    fn quantiser_scale(&self, code: u32) -> i32 {
        if self.ctrl & QST != 0 { NONLINEAR_Q[code as usize] } else { 2 * code as i32 }
    }

    /// One 8x8 block's coefficients, inverse quantised (raster order). `cc` is 0 for Y, 1 for
    /// Cb, 2 for Cr.
    fn block(&mut self, intra: bool, cc: usize, qs: i32) -> Res<[i32; 64]> {
        let t = tables();
        let mp1 = self.ctrl & MP1 != 0;
        let scan = if self.ctrl & AS != 0 { &ALTERNATE } else { &ZIGZAG };
        let mut f = [0i32; 64];
        let mut i;
        let table;
        let w;
        if intra {
            let size = self.vlc(&t.dc[(cc > 0) as usize])? as u32;
            let diff = if size == 0 {
                0
            } else {
                let v = self.get(size)? as i32;
                if v & (1 << (size - 1)) == 0 { v - (1 << size) + 1 } else { v }
            };
            self.dc_pred[cc] += diff;
            let idp = if mp1 { 0 } else { self.ctrl >> 16 & 3 };
            f[0] = self.dc_pred[cc] << (3 - idp);
            i = 1;
            table = if self.ctrl & IVF != 0 && !mp1 { &t.b15 } else { &t.b14 };
            w = &self.iq[0];
        } else {
            i = 0;
            table = &t.b14;
            w = &self.iq[1];
        }
        let w = *w;
        loop {
            let (run, level) = if !intra && i == 0 && self.peek(1)? == 1 {
                // the first coefficient of a non-intra block: "1s" is run 0, level 1
                self.pos += 1;
                let s = self.get(1)?;
                (0, if s != 0 { -1 } else { 1 })
            } else {
                match self.vlc(table)? {
                    EOB => break,
                    ESCAPE => {
                        let run = self.get(6)? as usize;
                        let level = if mp1 {
                            let l = self.get(8)? as i32;
                            match l {
                                0 => self.get(8)? as i32,
                                0x80 => self.get(8)? as i32 - 256,
                                _ => (l as i8) as i32,
                            }
                        } else {
                            let l = self.get(12)? as i32;
                            if l & 0x800 != 0 { l - 0x1000 } else { l }
                        };
                        if level == 0 { return Err(Stop::Error); }
                        (run, level)
                    }
                    e => {
                        let (run, level) = RUN_LEVEL[e as usize];
                        let s = self.get(1)?;
                        (run as usize, if s != 0 { -(level as i32) } else { level as i32 })
                    }
                }
            };
            i += run;
            if i > 63 { return Err(Stop::Error); }
            let j = scan[i];
            let mut v = if intra {
                level * qs * w[j] as i32 / 16
            } else {
                (2 * level + level.signum()) * qs * w[j] as i32 / 32
            };
            if mp1 && v & 1 == 0 && v != 0 { v -= v.signum(); }
            f[j] = v.clamp(-2048, 2047);
            i += 1;
        }
        if !mp1 && f.iter().sum::<i32>() & 1 == 0 { f[63] ^= 1; }
        Ok(f)
    }

    /// A macroblock's six blocks (those in `cbp`), through the inverse DCT, as Y[16][16],
    /// Cb[8][8], Cr[8][8]. With `field`, the Y blocks are fields (even lines, odd lines).
    fn macroblock(&mut self, intra: bool, cbp: u32, qs: i32, field: bool) -> Res<[i32; 384]> {
        let mut mb = [0i32; 384];
        for b in 0..6 {
            if cbp & (32 >> b) == 0 { continue; }
            let cc = if b < 4 { 0 } else { b - 3 };
            let pix = match self.memo[b] {
                Some(m) if m.pos == self.pos && m.dc == self.dc_pred && m.intra == intra && m.qs == qs => {
                    (self.pos, self.dc_pred) = (m.end, m.dc_after);
                    m.pix
                }
                _ => {
                    let (pos, dc) = (self.pos, self.dc_pred);
                    let pix = idct(&self.block(intra, cc, qs)?);
                    let pix = pix.map(|p| if intra { p.clamp(0, 255) } else { p });
                    self.memo[b] = Some(BlockMemo { pos, dc, intra, qs, end: self.pos, dc_after: self.dc_pred, pix });
                    pix
                }
            };
            for y in 0..8 {
                for x in 0..8 {
                    let at = if b < 4 {
                        let (bx, by) = ((b & 1) * 8, (b >> 1) * 8);
                        let row = if field { (b >> 1) + 2 * y } else { by + y };
                        row * 16 + bx + x
                    } else {
                        256 + (b - 4) * 64 + y * 8 + x
                    };
                    mb[at] = pix[y * 8 + x];
                }
            }
        }
        Ok(mb)
    }

    /// After a macroblock: is a start code next (8 or more zero bits)? If so, move up to it
    /// and set SCD.
    fn find_start_code(&mut self) -> Res<bool> {
        if self.peek(8)? != 0 { return Ok(false); }
        let save = self.pos;
        let mut p = (self.pos + 7) & !7;
        loop {
            self.pos = p;
            match self.peek(24) {
                Ok(1) => break,
                Ok(x) if x >> 16 == 0 => p += 8,
                Ok(_) => {
                    // zeros, then not a start code: leave it for the next command
                    self.pos = save;
                    return Ok(false);
                }
                Err(e) => {
                    self.pos = save;
                    return Err(e);
                }
            }
        }
        self.ctrl |= SCD;
        Ok(true)
    }

    fn bdec(&mut self) -> Res<()> {
        let t = tables();
        let v = self.cmd;
        let intra = v >> 27 & 1 != 0;
        let qs = self.quantiser_scale(v >> 16 & 0x1F);
        let cbp = if intra { 63 } else { self.vlc(&t.cbp)? as u32 };
        let mb = self.macroblock(intra, cbp, qs, v >> 25 & 1 != 0)?;
        self.find_start_code()?;
        self.ctrl = (self.ctrl & !(0x3F << 8)) | cbp << 8;
        let bytes: Vec<u8> = mb.iter().flat_map(|&p| (p as i16).to_le_bytes()).collect();
        self.put_out(&bytes);
        self.macroblocks[1] += 1;
        Ok(())
    }

    /// One macroblock of IDEC. Is that the end of the slice?
    fn idec_macroblock(&mut self) -> Res<bool> {
        let t = tables();
        let v = self.cmd;
        if !self.idec_first {
            let inc = self.vlc(&t.mbai[(self.ctrl & MP1 != 0) as usize])?;
            if inc != 1 { return Err(Stop::Error); }
        }
        let mbt = self.vlc(&t.mbt[0])?;
        let field = if v >> 24 & 1 != 0 { self.get(1)? == 1 } else { false };
        let mut qsc = self.idec_qsc;
        if mbt & 0x10 != 0 { qsc = self.get(5)?; }
        let mb = self.macroblock(true, 63, self.quantiser_scale(qsc), field)?;
        let end = self.find_start_code()?;
        self.idec_qsc = qsc;
        self.idec_first = false;
        let raw: [u8; 384] = std::array::from_fn(|i| mb[i] as u8);
        let px = self.csc(&raw, v >> 27 & 1 != 0, v >> 26 & 1 != 0, v >> 25 & 1 != 0);
        self.put_out(&px);
        self.macroblocks[0] += 1;
        Ok(end)
    }

    /// RAW8 (Y[16][16], Cb[8][8], Cr[8][8]) to RGB32 (or RGB16 with `rgb16`), as the manual's
    /// 8.6.1 and 8.6.2 say.
    fn csc(&self, raw: &[u8; 384], rgb16: bool, dither: bool, sgn: bool) -> Vec<u8> {
        let mut out = Vec::with_capacity(1024);
        for y in 0..16 {
            for x in 0..16 {
                let yy = raw[y * 16 + x] as i32;
                let c = (y / 2) * 8 + x / 2;
                let (cb, cr) = (raw[256 + c] as i32 - 128, raw[320 + c] as i32 - 128);
                let cr4 = (0xCC * cr) & !0x3F;
                let cr5 = (0x68 * cr) & !0x3F;
                let cb4 = (0x32 * cb) & !0x3F;
                let cb5 = (0x102 * cb) & !0x3F;
                let y3 = (0x95 * (yy - 16)) & !0x3F;
                let round = |v: i32| ((v + 0x40) >> 7).clamp(0, 255);
                let (mut r, mut g, mut b) = (round(y3 + cr4), round(y3 - cb4 - cr5), round(y3 + cb5));
                let a;
                if r < self.th[0] && g < self.th[0] && b < self.th[0] {
                    (r, g, b, a) = (0, 0, 0, 0);
                } else if r < self.th[1] && g < self.th[1] && b < self.th[1] {
                    a = 0x40;
                } else {
                    a = 0x80;
                }
                if sgn { (r, g, b) = (r ^ 0x80, g ^ 0x80, b ^ 0x80); }
                if rgb16 {
                    out.extend(to16([r, g, b, a], x, y, dither).to_le_bytes());
                } else {
                    out.extend([r as u8, g as u8, b as u8, a as u8]);
                }
            }
        }
        out
    }

    /// RGB32 pixels to RGB16, or to 4-bit indexes into the VQ table.
    fn pack(&self, rgba: &[[u32; 4]; 256], rgb16: bool, dither: bool) -> Vec<u8> {
        let p16: Vec<u16> = (0..256).map(|i| {
            let [r, g, b, a] = rgba[i];
            to16([r as i32, g as i32, b as i32, a as i32], i % 16, i / 16, dither)
        }).collect();
        if rgb16 { return p16.iter().flat_map(|p| p.to_le_bytes()).collect(); }
        let index = |p: u16| {
            let c = |v: u16, s: u32| (v >> s & 0x1F) as i32;
            let mut best = (i32::MAX, 0u8);
            for (i, &e) in self.vq.iter().enumerate() {
                let d = (0..3).map(|k| (c(p, 5 * k) - c(e, 5 * k)).pow(2)).sum::<i32>();
                if d < best.0 { best = (d, i as u8); }
            }
            best.1
        };
        p16.chunks(2).map(|pair| index(pair[0]) | index(pair[1]) << 4).collect()
    }
}

/// An RGBA8 pixel to RGB16 (A1 is set for alpha 0x40), with the ordered dither if asked.
fn to16(c: [i32; 4], x: usize, y: usize, dither: bool) -> u16 {
    let d = if dither { DITHER[y & 3][x & 3] } else { 0 };
    let ch = |v: i32| (((2 * v + d) >> 1).clamp(0, 255) >> 3) as u16;
    ch(c[0]) | ch(c[1]) << 5 | ch(c[2]) << 10 | if c[3] == 0x40 { 0x8000 } else { 0 }
}

#[cfg(test)]
mod tests;

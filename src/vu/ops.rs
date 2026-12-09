//! What each VU instruction does. Both modes use this: micro mode (the VU running its own
//! program, `micro.rs`) and macro mode (VU0's instructions run one at a time by the EE, as
//! COP2, `src/ee/cop2.rs`).
//!
//! An instruction doesn't write its float answers straight away. It hands back what it wants
//! written ("effects"), and the caller decides when that happens: in macro mode at once, in
//! micro mode when the pipeline gets there (4 cycles later for the float units, 7 or 13 for
//! the divider, ...). Integer registers and memory are written at once in both modes.
//!
//! The instruction word. Upper (float maths) instructions:
//!
//! | Bits | What |
//! | --- | --- |
//! | 31-27 | (micro mode) the I, E, M, D, T bits, see `micro.rs` |
//! | 24-21 | dest: which of x, y, z, w to work on (bit 24 = x ... bit 21 = w) |
//! | 20-16 | ft, 15-11 fs, 10-6 fd: registers |
//! | 5-0 | the operation; 0x3C-0x3F mean "look at bits 10-6 and 1-0 instead" |
//!
//! Lower instructions are either "bits 31-25 = 0x40" (bits 5-0 or the extended 7-bit number
//! say what) or one of the instructions with their own number in bits 31-25 (loads, stores,
//! branches, flag tests, ...).

use super::float::{self, SIGN};
use super::{Peer, Vu};

/// A float register write waiting to happen: register, which fields (x = 8, y = 4, z = 2,
/// w = 1), and the values (x first).
pub type VfWrite = (usize, u8, [u32; 4]);

/// What an upper instruction wants done.
#[derive(Default, Debug, Clone, PartialEq)]
pub struct UpperOut {
    pub vf: Option<VfWrite>,
    /// ACC fields and values
    pub acc: Option<(u8, [u32; 4])>,
    /// the new MAC flag (16 bits), for the instructions that change it
    pub mac: Option<u32>,
    /// the new clip flag (24 bits), for CLIP
    pub clip: Option<u32>,
    /// extra sticky status bits: MADD / MSUB's product overflowing (OS) or underflowing (US)
    pub sticky: u32,
}

/// A divider or EFU job: the answer, the status flag bits it sets (I and D, for the
/// divider), and how many cycles it takes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Job {
    pub value: u32,
    pub flags: u8,
    pub latency: u64,
}

/// What a lower instruction wants done, apart from integer registers and memory (done at once).
#[derive(Default, Debug, Clone, PartialEq)]
pub struct LowerOut {
    pub vf: Option<VfWrite>,
    /// a branch: where to go after the delay slot (a byte address in micro memory)
    pub branch: Option<u32>,
    /// DIV / SQRT / RSQRT started, answer to Q
    pub q: Option<Job>,
    /// an EFU instruction started (VU1), answer to P
    pub p: Option<Job>,
    /// an integer register loaded from memory (ILW, ILWR): these come out of the pipeline
    /// late, like float loads
    pub vi: Option<(usize, u32)>,
    /// FCSET's new clip flag and FSSET's new sticky bits: these go down the pipeline too
    pub clip: Option<u32>,
    pub sticky: Option<u32>,
}

/// Field number (0 = x ... 3 = w) to its bit in a dest mask.
#[inline]
pub fn bit(f: usize) -> u8 { 8 >> f }

/// The dest mask in bits 24-21.
#[inline]
pub fn dest(op: u32) -> u8 { ((op >> 21) & 0xF) as u8 }

fn ft(op: u32) -> usize { ((op >> 16) & 31) as usize }
fn fs(op: u32) -> usize { ((op >> 11) & 31) as usize }
fn fd(op: u32) -> usize { ((op >> 6) & 31) as usize }
/// fsf/ftf: one field picked by bits 22-21 / 24-23 (DIV, SQRT, MTIR, ...)
fn fsf(op: u32) -> usize { ((op >> 21) & 3) as usize }
fn ftf(op: u32) -> usize { ((op >> 23) & 3) as usize }

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind { Add, Sub, Madd, Msub, Mul, Max, Mini }

/// The second number an FMAC instruction uses.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Src { Ft, Bc(usize), I, Q }

/// The decoded upper instruction.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Upper {
    Fmac { kind: Kind, src: Src, acc: bool },
    Opmula,
    Opmsub,
    Itof(u32),
    Ftoi(u32),
    Abs,
    Clip,
    Nop,
}

fn decode_upper(op: u32) -> Option<Upper> {
    use Kind::*;
    let f = op & 63;
    let group = |g: u32| [Add, Sub, Madd, Msub, Max, Mini, Mul][g as usize];
    let qi = |n: u32| {
        // the 0x20-0x27 block: ADDq MADDq ADDi MADDi SUBq MSUBq SUBi MSUBi
        let kind = [Add, Madd, Add, Madd, Sub, Msub, Sub, Msub][(n & 7) as usize];
        (kind, if n & 2 == 0 { Src::Q } else { Src::I })
    };
    let fmac = |kind, src, acc| Some(Upper::Fmac { kind, src, acc });
    if f < 0x3C {
        return match f {
            0x00..=0x1B => fmac(group(f >> 2), Src::Bc((f & 3) as usize), false),
            0x1C => fmac(Mul, Src::Q, false),
            0x1D => fmac(Max, Src::I, false),
            0x1E => fmac(Mul, Src::I, false),
            0x1F => fmac(Mini, Src::I, false),
            0x20..=0x27 => { let (k, s) = qi(f); fmac(k, s, false) }
            0x28 => fmac(Add, Src::Ft, false),
            0x29 => fmac(Madd, Src::Ft, false),
            0x2A => fmac(Mul, Src::Ft, false),
            0x2B => fmac(Max, Src::Ft, false),
            0x2C => fmac(Sub, Src::Ft, false),
            0x2D => fmac(Msub, Src::Ft, false),
            0x2E => Some(Upper::Opmsub),
            0x2F => fmac(Mini, Src::Ft, false),
            // undefined in Sony's manual: a real VU runs on past them (ps2autotests
            // cpu/vu0_macro/transfer starts VU1 on whatever is at 0xFFF8)
            _ => Some(Upper::Nop),
        };
    }
    let e = ((op >> 4) & 0x7C) | (op & 3);
    match e {
        0x00..=0x0F => fmac(group(e >> 2), Src::Bc((e & 3) as usize), true),
        0x10..=0x13 => Some(Upper::Itof([0, 4, 12, 15][(e & 3) as usize])),
        0x14..=0x17 => Some(Upper::Ftoi([0, 4, 12, 15][(e & 3) as usize])),
        0x18..=0x1B => fmac(Mul, Src::Bc((e & 3) as usize), true),
        0x1C => fmac(Mul, Src::Q, true),
        0x1D => Some(Upper::Abs),
        0x1E => fmac(Mul, Src::I, true),
        0x1F => Some(Upper::Clip),
        0x20..=0x27 => { let (k, s) = qi(e); fmac(k, s, true) }
        0x28 => fmac(Add, Src::Ft, true),
        0x29 => fmac(Madd, Src::Ft, true),
        0x2A => fmac(Mul, Src::Ft, true),
        0x2C => fmac(Sub, Src::Ft, true),
        0x2D => fmac(Msub, Src::Ft, true),
        0x2E => Some(Upper::Opmula),
        0x2F => Some(Upper::Nop),
        _ => Some(Upper::Nop), // undefined (see above)
    }
}

/// x, y, z, w rotated the way MR32 and the outer product move them: (y, z, x, ?) etc.
fn rot(m: u8) -> u8 { ((m << 1) | (m >> 3)) & 0xF }

impl Vu {
    /// The float registers an upper instruction reads, and which of their fields (for
    /// working out pipeline stalls). Unknown instructions read nothing.
    pub fn upper_reads(op: u32) -> [(usize, u8); 2] {
        let d = dest(op);
        match decode_upper(op) {
            Some(Upper::Fmac { src, .. }) => {
                let t = match src { Src::Ft => d, Src::Bc(c) => bit(c), _ => 0 };
                [(fs(op), d), (ft(op), t)]
            }
            // the outer product reads fs.yzx and ft.zxy for its x, y, z
            Some(Upper::Opmula | Upper::Opmsub) => [(fs(op), rot(d)), (ft(op), rot(rot(d)))],
            Some(Upper::Itof(_) | Upper::Ftoi(_) | Upper::Abs) => [(fs(op), d), (0, 0)],
            Some(Upper::Clip) => [(fs(op), 0xE), (ft(op), 1)],
            _ => [(0, 0), (0, 0)],
        }
    }

    /// Run an upper instruction (but don't write anything: hand back what to write).
    pub fn upper(&self, op: u32) -> Result<UpperOut, String> {
        let Some(u) = decode_upper(op) else {
            return Err(format!("unknown upper instruction (bits 5-0 = {:#04x})", op & 63));
        };
        let d = dest(op);
        let s = self.vf[fs(op)];
        let t = self.vf[ft(op)];
        let mut out = UpperOut::default();
        // MAC flag bits for one field's flags: Z at bits 0-3, S 4-7, U 8-11, O 12-15,
        // with x the highest bit of each group
        let mac_bits = |f: usize, fl: u8| {
            let b = 3 - f as u32;
            let mut m = 0;
            if fl & float::Z != 0 { m |= 1 << b; }
            if fl & float::S != 0 { m |= 1 << (4 + b); }
            if fl & float::U != 0 { m |= 1 << (8 + b); }
            if fl & float::O != 0 { m |= 1 << (12 + b); }
            m
        };
        let fields = || (0..4).filter(move |&f| d & bit(f) != 0);
        match u {
            Upper::Fmac { kind, src, acc } => {
                let mut r = if acc { self.acc } else { self.vf[fd(op)] };
                let mut mac = 0;
                let mut product = 0;
                let arith = !matches!(kind, Kind::Max | Kind::Mini);
                for f in fields() {
                    let a = s[f];
                    let b = match src { Src::Ft => t[f], Src::Bc(c) => t[c], Src::I => self.i, Src::Q => self.q };
                    let (v, fl) = match kind {
                        Kind::Add => float::add(a, b),
                        Kind::Sub => float::sub(a, b),
                        Kind::Mul => float::mul(a, b),
                        Kind::Madd | Kind::Msub => {
                            let (v, fl, pf) = float::madd(self.acc[f], a, b, kind == Kind::Msub);
                            product |= pf;
                            (v, fl)
                        }
                        Kind::Max => (if float::order(a) >= float::order(b) { a } else { b }, 0),
                        Kind::Mini => (if float::order(a) <= float::order(b) { a } else { b }, 0),
                    };
                    r[f] = v;
                    mac |= mac_bits(f, fl);
                }
                if acc { out.acc = Some((d, r)) } else { out.vf = Some((fd(op), d, r)) }
                if arith { out.mac = Some(mac); }
                out.sticky = product_sticky(product);
            }
            Upper::Opmula | Upper::Opmsub => {
                // the outer product (cross product) of fs and ft, x/y/z only:
                // x = fs.y * ft.z, y = fs.z * ft.x, z = fs.x * ft.y (OPMSUB: ACC minus that)
                let mut r = if u == Upper::Opmula { self.acc } else { self.vf[fd(op)] };
                let mut mac = 0;
                let mut product = 0;
                for f in fields().filter(|&f| f < 3) {
                    let (a, b) = (s[(f + 1) % 3], t[(f + 2) % 3]);
                    let (v, fl) = if u == Upper::Opmula {
                        float::mul(a, b)
                    } else {
                        let (v, fl, pf) = float::madd(self.acc[f], a, b, true);
                        product |= pf;
                        (v, fl)
                    };
                    r[f] = v;
                    mac |= mac_bits(f, fl);
                }
                out.sticky = product_sticky(product);
                let d = d & 0xE;
                if u == Upper::Opmula { out.acc = Some((d, r)) } else { out.vf = Some((fd(op), d, r)) }
                out.mac = Some(mac);
            }
            Upper::Itof(n) | Upper::Ftoi(n) => {
                let mut r = self.vf[ft(op)];
                for f in fields() {
                    r[f] = if matches!(u, Upper::Itof(_)) { float::itof(s[f], n) } else { float::ftoi(s[f], n) };
                }
                out.vf = Some((ft(op), d, r));
            }
            Upper::Abs => {
                let mut r = self.vf[ft(op)];
                for f in fields() { r[f] = s[f] & !SIGN; }
                out.vf = Some((ft(op), d, r));
            }
            Upper::Clip => {
                // CLIP: is fs.x/y/z outside -|ft.w| .. +|ft.w|? Six answer bits, pushed into the
                // clip flag (which keeps the last four answers, 24 bits).
                let w = float::value(t[3]).abs();
                let mut judge = 0;
                for (f, &field) in s.iter().take(3).enumerate() {
                    let v = float::value(field);
                    if v > w { judge |= 1 << (2 * f); }
                    if v < -w { judge |= 2 << (2 * f); }
                }
                // (shifted onto the newest clip flag, even one still on its way down the
                // pipeline: back-to-back CLIPs keep every answer, ps2autotests vu/upper/clip)
                let newest = self.pending.iter().rev().find_map(|p| p.clip).unwrap_or(self.clip);
                out.clip = Some(((newest << 6) | judge) & 0xFF_FFFF);
            }
            Upper::Nop => {}
        }
        Ok(out)
    }

    // ---- lower instructions -----------------------------------------------------------------

    /// What a lower instruction reads from the float registers (for stalls), and whether it
    /// needs the divider (Q) or the EFU (P) to be free first.
    pub fn lower_reads(op: u32) -> ([(usize, u8); 2], bool, bool) {
        let d = dest(op);
        let one = |f: usize| bit(f);
        let none = [(0, 0), (0, 0)];
        match op >> 25 {
            0x01 => ([(fs(op), d), (0, 0)], false, false), // SQ
            0x40 => {
                let f = op & 63;
                if f < 0x3C { return (none, false, false); }
                match ((op >> 4) & 0x7C) | (op & 3) {
                    0x30 => ([(fs(op), d), (0, 0)], false, false),           // MOVE
                    0x31 => ([(fs(op), rot(d)), (0, 0)], false, false),      // MR32
                    0x35 | 0x37 => ([(fs(op), d), (0, 0)], false, false),    // SQI / SQD
                    0x38 | 0x3A => ([(fs(op), one(fsf(op))), (ft(op), one(ftf(op)))], true, false), // DIV / RSQRT
                    0x39 => ([(ft(op), one(ftf(op))), (0, 0)], true, false), // SQRT
                    0x3B => (none, true, false),                              // WAITQ
                    0x3C | 0x42 | 0x43 => ([(fs(op), one(fsf(op))), (0, 0)], false, false), // MTIR RINIT RXOR
                    0x70..=0x73 => ([(fs(op), 0xE), (0, 0)], false, true),    // ESADD ERSADD ELENG ERLENG
                    0x74 => ([(fs(op), 0xC), (0, 0)], false, true),           // EATANxy
                    0x75 => ([(fs(op), 0xA), (0, 0)], false, true),           // EATANxz
                    0x76 => ([(fs(op), 0xF), (0, 0)], false, true),           // ESUM
                    0x78..=0x7A | 0x7C..=0x7E => ([(fs(op), one(fsf(op))), (0, 0)], false, true),
                    0x7B => (none, false, true),                              // WAITP
                    _ => (none, false, false),
                }
            }
            _ => (none, false, false),
        }
    }

    /// Run a lower instruction. Integer registers and memory are written now; float register,
    /// Q and P answers are handed back. `pc` is the instruction's own address (for branches).
    pub fn lower(&mut self, op: u32, pc: u32, peer: &mut Peer) -> Result<LowerOut, String> {
        let mut out = LowerOut::default();
        let d = dest(op);
        let (it, is) = (ft(op), fs(op));
        let imm11 = ((op as i32) << 21 >> 21) as u32;
        let vi = |v: &Vu, n: usize| v.vi[n & 15] as u32;
        // a branch lands this many instruction pairs (8 bytes) after its delay slot
        let target = pc.wrapping_add(8).wrapping_add(imm11.wrapping_mul(8));
        // the address after the delay slot, in pairs, for BAL / JALR
        let link = (pc.wrapping_add(16) / 8) & 0xFFFF;
        match op >> 25 {
            // LQ / SQ: a whole quadword at (vi + imm11)
            0x00 => {
                let v = self.load(vi(self, is).wrapping_add(imm11), peer);
                out.vf = Some((it, d, v));
            }
            0x01 => {
                let (addr, v) = (vi(self, it).wrapping_add(imm11), self.vf[is]);
                self.store(addr, d, v, peer);
            }
            // ILW / ISW: one integer register to/from memory (16 bits of a field)
            0x04 => {
                let v = self.load(vi(self, is).wrapping_add(imm11), peer);
                let f = (0..4).find(|&f| d & bit(f) != 0).unwrap_or(0);
                out.vi = Some((it, v[f]));
            }
            0x05 => {
                let v = vi(self, it);
                self.store(vi(self, is).wrapping_add(imm11), d, [v; 4], peer);
            }
            // IADDIU / ISUBIU: a 15-bit number, bits 24-21 and 10-0
            0x08 | 0x09 => {
                let imm = ((op >> 10) & 0x7800) | (op & 0x7FF);
                let a = vi(self, is);
                self.set_vi(it, if op >> 25 == 0x08 { a.wrapping_add(imm) } else { a.wrapping_sub(imm) });
            }
            // clip flag tests: a 24-bit number in bits 23-0; the answer goes to vi1
            0x10 => self.set_vi(1, (self.clip == op & 0xFF_FFFF) as u32),                  // FCEQ
            0x11 => out.clip = Some(op & 0xFF_FFFF),                                         // FCSET
            0x12 => self.set_vi(1, (self.clip & op & 0xFF_FFFF != 0) as u32),               // FCAND
            0x13 => self.set_vi(1, ((self.clip | op) & 0xFF_FFFF == 0xFF_FFFF) as u32),     // FCOR
            // status flag tests: a 12-bit number in bit 21 and bits 10-0
            0x14..=0x17 => {
                let imm = ((op >> 10) & 0x800) | (op & 0x7FF);
                let st = self.status & 0xFFF;
                match op >> 25 {
                    0x14 => self.set_vi(it, (st == imm) as u32),                             // FSEQ
                    0x15 => out.sticky = Some(imm & 0xFC0),                                   // FSSET (sticky bits)
                    0x16 => self.set_vi(it, st & imm),                                        // FSAND
                    _ => self.set_vi(it, st | imm),                                           // FSOR
                }
            }
            // MAC flag tests against an integer register
            0x18 => self.set_vi(it, (self.mac & 0xFFFF == vi(self, is)) as u32),            // FMEQ
            0x1A => self.set_vi(it, self.mac & 0xFFFF & vi(self, is)),                      // FMAND
            0x1B => self.set_vi(it, (self.mac | vi(self, is)) & 0xFFFF),                    // FMOR
            0x1C => self.set_vi(it, self.clip & 0xFFF),                                      // FCGET
            // branches
            0x20 => out.branch = Some(target),                                               // B
            0x21 => { self.set_vi(it, link); out.branch = Some(target) }                    // BAL
            0x24 => out.branch = Some(vi(self, is) * 8),                                    // JR
            0x25 => { let to = vi(self, is) * 8; self.set_vi(it, link); out.branch = Some(to) } // JALR
            0x28..=0x2F => {
                // (conditional branches see an integer register as it was before the
                // instruction just before them changed it: see `branch_vi`)
                let (a, b) = (self.branch_vi(is) as i16, self.branch_vi(it) as i16);
                let taken = match op >> 25 {
                    0x28 => a == b,
                    0x29 => a != b,
                    0x2C => a < 0,
                    0x2D => a > 0,
                    0x2E => a <= 0,
                    0x2F => a >= 0,
                    _ => return Err(format!("unknown lower instruction {:#04x}", op >> 25)),
                };
                if taken { out.branch = Some(target); }
            }
            0x40 => return self.lower_special(op, peer, out),
            n => return Err(format!("unknown lower instruction (bits 31-25 = {n:#04x})")),
        }
        Ok(out)
    }

    /// The lower instructions with bits 31-25 = 0x40.
    fn lower_special(&mut self, op: u32, peer: &mut Peer, mut out: LowerOut) -> Result<LowerOut, String> {
        let d = dest(op);
        let (it, is, id) = (ft(op), fs(op), fd(op));
        let vi = |v: &Vu, n: usize| v.vi[n & 15] as u32;
        let f = op & 63;
        if f < 0x3C {
            match f {
                0x30 => self.set_vi(id, vi(self, is).wrapping_add(vi(self, it))),   // IADD
                0x31 => self.set_vi(id, vi(self, is).wrapping_sub(vi(self, it))),   // ISUB
                0x32 => {
                    // IADDI: a 5-bit signed number in bits 10-6
                    let imm = (((op >> 6) as i32) << 27 >> 27) as u32;
                    self.set_vi(it, vi(self, is).wrapping_add(imm));
                }
                0x34 => self.set_vi(id, vi(self, is) & vi(self, it)),               // IAND
                0x35 => self.set_vi(id, vi(self, is) | vi(self, it)),               // IOR
                _ => return Err(format!("unknown lower instruction (0x40, bits 5-0 = {f:#04x})")),
            }
            return Ok(out);
        }
        let e = ((op >> 4) & 0x7C) | (op & 3);
        let s = self.vf[is];
        let t = self.vf[it];
        let job = |(value, flags): (u32, u8), latency| Some(Job { value, flags, latency });
        match e {
            // MOVE / MR32 (MR32 turns xyzw into yzwx)
            0x30 => out.vf = Some((it, d, s)),
            0x31 => out.vf = Some((it, d, [s[1], s[2], s[3], s[0]])),
            // LQI / SQI: load/store, then add 1 to the address register.
            // LQD / SQD: take 1 off the address register first, then load/store.
            0x34 => {
                let a = vi(self, is);
                out.vf = Some((it, d, self.load(a, peer)));
                self.set_vi(is, a + 1);
            }
            0x35 => {
                let a = vi(self, it);
                self.store(a, d, s, peer);
                self.set_vi(it, a + 1);
            }
            0x36 => {
                let a = vi(self, is).wrapping_sub(1);
                self.set_vi(is, a);
                out.vf = Some((it, d, self.load(a, peer)));
            }
            0x37 => {
                let a = vi(self, it).wrapping_sub(1);
                self.set_vi(it, a);
                self.store(a, d, s, peer);
            }
            // the divider: answers go to Q after 7 (DIV, SQRT) or 13 (RSQRT) cycles
            0x38 => out.q = job(float::div(s[fsf(op)], t[ftf(op)]), 7),
            0x39 => out.q = job(float::sqrt(t[ftf(op)]), 7),
            0x3A => out.q = job(float::rsqrt(s[fsf(op)], t[ftf(op)]), 13),
            0x3B => {} // WAITQ: the waiting is done by whoever runs the instruction
            // MTIR: a float register field's low 16 bits into an integer register.
            // MFIR: an integer register, sign-extended, into float register fields.
            0x3C => self.set_vi(it, s[fsf(op)]),
            0x3D => out.vf = Some((it, d, [vi(self, is) as u16 as i16 as i32 as u32; 4])),
            // ILWR / ISWR: like ILW / ISW with no offset
            0x3E => {
                let v = self.load(vi(self, is), peer);
                let f = (0..4).find(|&f| d & bit(f) != 0).unwrap_or(0);
                out.vi = Some((it, v[f]));
            }
            0x3F => {
                let v = vi(self, it);
                self.store(vi(self, is), d, [v; 4], peer);
            }
            // the random number register R: always a float between 1 and 2 (exponent 127,
            // 23 random fraction bits)
            0x40 => { self.r = next_random(self.r); out.vf = Some((it, d, [self.r; 4])) } // RNEXT
            0x41 => out.vf = Some((it, d, [self.r; 4])),                                    // RGET
            0x42 => self.r = 0x3F80_0000 | (s[fsf(op)] & 0x7F_FFFF),                         // RINIT
            0x43 => self.r = 0x3F80_0000 | ((self.r ^ s[fsf(op)]) & 0x7F_FFFF),              // RXOR
            // VU1 only from here on
            0x64 if self.id == 1 => out.vf = Some((it, d, [self.p; 4])),                     // MFP
            0x68 if self.id == 1 => self.set_vi(it, self.top as u32 & 0x3FF),               // XTOP
            // XITOP: 10 bits on VU1, 8 on VU0
            0x69 => self.set_vi(it, self.itop as u32 & if self.id == 1 { 0x3FF } else { 0xFF }),
            0x6C if self.id == 1 => self.xgkick(vi(self, is)),                              // XGKICK
            // the EFU ("elementary function unit"): answers go to P after a while
            0x70..=0x7E if self.id == 1 => {
                use float::{ONE, add, div, mul, rsqrt, sqrt, sub};
                let a = s[fsf(op)];
                let sq = || add(add(mul(s[0], s[0]).0, mul(s[1], s[1]).0).0, mul(s[2], s[2]).0).0;
                let p = |value: u32, latency: u64| Some(Job { value, flags: 0, latency });
                out.p = match e {
                    0x70 => p(sq(), 11),                                        // ESADD: x^2 + y^2 + z^2
                    0x71 => p(div(ONE, sq()).0, 18),                            // ERSADD: 1 / that
                    0x72 => p(sqrt(sq()).0, 18),                                // ELENG: the vector's length
                    0x73 => p(rsqrt(ONE, sq()).0, 24),                          // ERLENG: 1 / length
                    0x74 => p(float::eatan_parts(sub(s[1], s[0]).0, add(s[1], s[0]).0), 54), // EATANxy: atan(y / x)
                    0x75 => p(float::eatan_parts(sub(s[2], s[0]).0, add(s[2], s[0]).0), 54), // EATANxz: atan(z / x)
                    0x76 => p(add(add(add(s[0], s[1]).0, s[2]).0, s[3]).0, 12), // ESUM: x + y + z + w
                    0x78 => p(sqrt(a).0, 12),                                   // ESQRT
                    0x79 => p(rsqrt(ONE, a).0, 18),                             // ERSQRT
                    0x7A => p(div(ONE, a).0, 12),                               // ERCPR: 1 / x
                    0x7B => None,                                               // WAITP
                    0x7C => p(float::esin(a), 29),                              // ESIN
                    0x7D => p(float::eatan(a), 54),                             // EATAN
                    0x7E => p(float::eexp(a), 44),                              // EEXP: e^-x
                    _ => return Err(format!("unknown EFU instruction {e:#04x}")),
                };
            }
            _ => return Err(format!("unknown lower instruction (0x40, extended {e:#04x})")),
        }
        Ok(out)
    }
}

/// MADD's product flags (overflow / underflow) as status sticky bits (OS = bit 9, US = bit 8).
fn product_sticky(flags: u8) -> u32 {
    let mut st = 0;
    if flags & float::U != 0 { st |= 1 << 8; }
    if flags & float::O != 0 { st |= 1 << 9; }
    st
}

/// The integer registers a lower instruction reads (to wait for a still-loading ILW / ILWR).
pub fn lower_vi_reads(op: u32) -> [usize; 2] {
    let (it, is) = (ft(op), fs(op));
    match op >> 25 {
        0x00 | 0x04 | 0x08 | 0x09 | 0x18 | 0x1A | 0x1B | 0x24 | 0x25 | 0x2C..=0x2F => [is, 0],
        0x01 => [it, 0],
        0x05 | 0x28 | 0x29 => [is, it],
        0x40 => match op & 63 {
            0x30 | 0x31 | 0x34 | 0x35 => [is, it],
            0x32 => [is, 0],
            0x3C..=0x3F => match ((op >> 4) & 0x7C) | (op & 3) {
                0x34 | 0x36 | 0x3D | 0x3E | 0x6C => [is, 0],
                0x35 | 0x37 => [it, 0],
                0x3F => [is, it],
                _ => [0, 0],
            },
            _ => [0, 0],
        },
        _ => [0, 0],
    }
}

/// The next number from the VU's random number generator: the 23 fraction bits of R are a
/// shift register for the "M series" Sony's manual gives, x^23 + x^5 + 1. Each step shifts it
/// left by one and feeds in bit 22 XOR bit 4. (Which way round the register runs isn't in the
/// manual; this is the usual way to build it.)
pub fn next_random(r: u32) -> u32 {
    let x = r & 0x7F_FFFF;
    let fresh = ((x >> 22) ^ (x >> 4)) & 1;
    0x3F80_0000 | (((x << 1) | fresh) & 0x7F_FFFF)
}

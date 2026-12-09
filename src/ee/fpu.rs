//! COP1, the EE's FPU (floating point unit): maths on 32-bit floats.
//!
//! It's *not* a normal IEEE 754 FPU, and these differences are copied (checked against
//! unknownbrackets' ps2autotests, whose expected answers came from a real PS2):
//! - there's no infinity and no NaN: exponent 255 is just more numbers (up to almost 2^129),
//!   and an answer too big even for that becomes the biggest number there is, 0x7FFFFFFF
//!   (keeping its sign); dividing by zero does the same
//! - numbers too tiny to store normally ("denormals") are just 0, going in and coming out
//! - add, subtract and multiply chop their answers (round towards zero). Adding lines the
//!   smaller number up with the bigger one by shifting it right, and the bits shifted out are
//!   simply lost. The multiplier is a radix-4 Booth multiplier on ft whose lowest column is
//!   dropped, so a product that would be exact can come out one notch low (1.0 Ã— x is x minus
//!   a notch when bit 1 of x's fraction is set)
//! - divide and square root round to the nearest instead; RSQRT divides by the rounded square
//!   root using a reciprocal rounded to the nearest, then chops (this model gives every answer
//!   the tests measured; the exact divider inside isn't documented)
//! - MADD/MSUB chop the product first, then add it like ADD does; a product too big wins outright
//! - FCR31 has fixed bits (24 and 0 always read 1) and only some bits can be written;
//!   the O/U flags come from add/sub/mul/madd, I/D from div/sqrt/rsqrt, each with a sticky copy

use super::{Ee, Stop, sext32};

const SIGN: u32 = 0x8000_0000;
/// The biggest number, positive, as bits.
const MAX: u32 = 0x7FFF_FFFF;
/// FCR31's condition bit, set by the compare instructions, tested by BC1T/BC1F.
const COND: u32 = 1 << 23;
/// FCR31's flags: invalid (I), divide by zero (D), overflow (O), underflow (U),
/// and their sticky copies, which stay set until the program clears them.
const FLAG_I: u32 = 1 << 17;
const FLAG_D: u32 = 1 << 16;
const FLAG_O: u32 = 1 << 15;
const FLAG_U: u32 = 1 << 14;
const STICKY_I: u32 = 1 << 6;
const STICKY_D: u32 = 1 << 5;
const STICKY_O: u32 = 1 << 4;
const STICKY_U: u32 = 1 << 3;
/// The FCR31 bits a program can change (CTC1) ...
const FCR31_WRITABLE: u32 = COND | FLAG_I | FLAG_D | FLAG_O | FLAG_U | 0x78;
/// ... and the ones that always read as 1.
const FCR31_ONES: u32 = 0x0100_0001;

/// A register's sign, biased exponent and 24-bit mantissa (with its hidden 1); 0 for denormals.
fn parts(bits: u32) -> (u32, i32, u64) {
    let e = ((bits >> 23) & 0xFF) as i32;
    let m = if e == 0 { 0 } else { (bits & 0x7F_FFFF) as u64 | 0x80_0000 };
    (bits & SIGN, e, m)
}

/// Bring m Ã— 2^e to a 24-bit mantissa (2^23 <= m < 2^24), chopping or rounding to the nearest.
/// (Nearest goes up on exactly half; the answers that round never land exactly on half.)
fn normalise(m: u128, e: i32, nearest: bool) -> (u64, i32) {
    let shift = 127 - m.leading_zeros() as i32 - 23;
    let (mut m, mut e) = if shift > 0 {
        let up = nearest && (m >> (shift - 1)) & 1 == 1;
        ((m >> shift) as u64 + up as u64, e + shift)
    } else {
        ((m << -shift) as u64, e + shift)
    };
    if m == 1 << 24 {
        m >>= 1;
        e += 1;
    }
    (m, e)
}

/// An answer as bits, plus whether it overflowed or underflowed on the way.
struct Answer {
    bits: u32,
    over: bool,
    under: bool,
}

/// Store sign Ã— m Ã— 2^e: too big = the biggest number, too small = 0 (with the sign kept).
fn pack(sign: u32, m: u128, e: i32, nearest: bool) -> Answer {
    if m == 0 {
        return Answer { bits: sign, over: false, under: false };
    }
    let (m, e) = normalise(m, e, nearest);
    let exp = e + 150; // m Ã— 2^e with a 24-bit m: biased exponent e + 23 + 127
    if exp > 255 {
        Answer { bits: sign | MAX, over: true, under: false }
    } else if exp < 1 {
        Answer { bits: sign, over: false, under: true }
    } else {
        Answer { bits: sign | (exp as u32) << 23 | (m as u32 & 0x7F_FFFF), over: false, under: false }
    }
}

/// a + b. The smaller one is shifted right to line up with the bigger one, losing what falls off.
fn add(a: u32, b: u32) -> Answer {
    let ((sa, ea, ma), (sb, eb, mb)) = (parts(a), parts(b));
    if mb == 0 || ma == 0 {
        // adding 0: the other number (0 + 0 is -0 only if both were -0)
        let bits = if ma == 0 && mb == 0 { sa & sb } else if ma == 0 { b } else { a };
        return Answer { bits, over: false, under: false };
    }
    let ((sa, ea, ma), (sb, mb, d)) =
        if ea >= eb { ((sa, ea, ma), (sb, mb, ea - eb)) } else { ((sb, eb, mb), (sa, ma, eb - ea)) };
    let mb = if d >= 32 { 0 } else { mb >> d };
    let signed = |s: u32, m: u64| if s != 0 { -(m as i64) } else { m as i64 };
    let sum = signed(sa, ma) + signed(sb, mb);
    pack(if sum < 0 { SIGN } else { 0 }, sum.unsigned_abs() as u128, ea - 150, false)
}

/// The mantissa product the EE's multiplier makes: radix-4 Booth recoding of `mt` (13 rows of
/// -2..2 Ã— `ms`), with the lowest column of the rows (and the +1 that completes a negative row
/// there) dropped.
fn booth(ms: u64, mt: u64) -> u64 {
    const CUT: u32 = 1;
    let bit = |k: i32| if k < 0 { 0 } else { ((mt >> k) & 1) as i64 };
    let mut p: i64 = 0;
    for i in 0..13 {
        let d = -2 * bit(2 * i + 1) + bit(2 * i) + bit(2 * i - 1);
        if d == 0 {
            continue;
        }
        // a negative row is the bits flipped (+1 added separately, in its own column)
        let row = if d > 0 { d * ms as i64 } else { !(-d * ms as i64) } << (2 * i);
        p += (row >> CUT) << CUT;
        if d < 0 && 2 * i as u32 >= CUT {
            p += 1 << (2 * i);
        }
    }
    p as u64
}

/// a Ã— b, chopped (b is the operand the multiplier recodes: ft).
fn mul(a: u32, b: u32) -> Answer {
    let ((sa, ea, ma), (sb, eb, mb)) = (parts(a), parts(b));
    if ma == 0 || mb == 0 {
        return Answer { bits: sa ^ sb, over: false, under: false };
    }
    pack(sa ^ sb, booth(ma, mb) as u128, ea + eb - 300, false)
}

/// acc + a Ã— b (or acc - a Ã— b): the product is chopped to a float first.
fn madd(acc: u32, a: u32, b: u32, subtract: bool) -> Answer {
    let p = mul(a, b);
    let p_bits = if subtract { p.bits ^ SIGN } else { p.bits };
    if p.over {
        return Answer { bits: p_bits, over: true, under: false };
    }
    let mut sum = add(acc, p_bits);
    sum.under |= p.under;
    sum
}

/// The square root of a's size (the sign is ignored), rounded to the nearest, as an unpacked
/// (mantissa, exponent) pair (None for 0).
fn sqrt_parts(a: u32) -> Option<(u64, i32)> {
    let (_, e, m) = parts(a);
    if m == 0 {
        return None;
    }
    // m Ã— 2^(e-150) with an even power of two, scaled up so the root has plenty of bits
    let (m, p) = if (e - 150) % 2 != 0 { (m << 1, e - 151) } else { (m, e - 150) };
    let r = isqrt((m as u128) << 32);
    Some(normalise(r, (p - 32) / 2, true))
}

/// The whole-number square root (rounded down).
fn isqrt(n: u128) -> u128 {
    let mut r = (n as f64).sqrt() as u128;
    while r * r > n {
        r -= 1;
    }
    while (r + 1) * (r + 1) <= n {
        r += 1;
    }
    r
}

/// Order floats by their raw bits as sign + size, with -0 just below +0 (MAX and MIN).
fn bits_order(bits: u32) -> i64 {
    let mag = (bits & !SIGN) as i64;
    if bits & SIGN != 0 { -mag - 1 } else { mag }
}

/// Order floats by their bits (sign + size), which is how the EE compares them;
/// denormals are 0 here too.
fn key(bits: u32) -> i64 {
    let mag = if bits & 0x7F80_0000 == 0 { 0 } else { (bits & !SIGN) as i64 };
    if bits & SIGN != 0 { -mag } else { mag }
}

impl Ee {
    pub(super) fn cop1_op(&mut self, i: u32) -> Result<(), Stop> {
        let rt = ((i >> 16) & 31) as usize;
        let fs = ((i >> 11) & 31) as usize;
        match (i >> 21) & 31 {
            0x00 => self.set(rt, sext32(self.fpr[fs])), // MFC1
            0x02 => {
                // CFC1: registers 0-15 all read as the ID register (0), 16-31 as FCR31
                let v = if fs < 16 { 0x2E30 } else { self.fcr31 & FCR31_WRITABLE | FCR31_ONES };
                self.set(rt, sext32(v));
            }
            0x04 => self.fpr[fs] = self.r(rt) as u32, // MTC1
            0x06 => if fs >= 16 { self.fcr31 = self.r(rt) as u32 & FCR31_WRITABLE }, // CTC1
            // BC1F / BC1T / BC1FL / BC1TL: branch on the condition bit
            0x08 => {
                let cond = self.fcr31 & COND != 0;
                let off = i as u16 as i16 as i32 as u32;
                match rt {
                    0 | 1 => {
                        let taken = cond == (rt == 1);
                        // A real EE quirk (ps2autotests cpu/ee_fpu/branchdelay): a BC1F/BC1T
                        // taken inside another branch's delay slot cancels that branch, so
                        // the program carries straight on into this one's own delay slot.
                        if taken && self.in_delay {
                            self.pc = self.cur_pc.wrapping_add(4);
                        }
                        self.branch(taken, off)
                    }
                    2 => self.branch_likely(!cond, off),
                    3 => self.branch_likely(cond, off),
                    _ => return self.unknown(i, "BC1 with a strange condition"),
                }
            }
            0x10 => return self.fpu_single(i),
            // CVT.S.W: whole number to float (chopped)
            0x14 if i & 63 == 0x20 => {
                let fd = ((i >> 6) & 31) as usize;
                let n = self.fpr[fs] as i32;
                let sign = if n < 0 { SIGN } else { 0 };
                self.fpr[fd] = pack(sign, n.unsigned_abs() as u128, 0, false).bits;
            }
            f => return self.unknown(i, format!("COP1 (FPU) {f:#04x}")),
        }
        Ok(())
    }

    /// Note an add/sub/mul answer's overflow and underflow in FCR31 and give its bits.
    fn ou(&mut self, a: Answer) -> u32 {
        self.fcr31 &= !(FLAG_O | FLAG_U);
        if a.over { self.fcr31 |= FLAG_O | STICKY_O; }
        if a.under { self.fcr31 |= FLAG_U | STICKY_U; }
        a.bits
    }

    /// Clear I and D (set again by a div/sqrt/rsqrt that needs them).
    fn id(&mut self, flags: u32) {
        self.fcr31 &= !(FLAG_I | FLAG_D);
        if flags & FLAG_I != 0 { self.fcr31 |= FLAG_I | STICKY_I; }
        if flags & FLAG_D != 0 { self.fcr31 |= FLAG_D | STICKY_D; }
    }

    fn fpu_single(&mut self, i: u32) -> Result<(), Stop> {
        let ft = ((i >> 16) & 31) as usize;
        let fs = ((i >> 11) & 31) as usize;
        let fd = ((i >> 6) & 31) as usize;
        let (s, t) = (self.fpr[fs], self.fpr[ft]);
        let acc = self.fpu_acc;
        match i & 63 {
            0x00 => self.fpr[fd] = self.ou(add(s, t)),
            0x01 => self.fpr[fd] = self.ou(add(s, t ^ SIGN)),
            0x02 => self.fpr[fd] = self.ou(mul(s, t)),
            0x03 => self.fpr[fd] = self.fpu_div(s, t),
            0x04 => {
                // SQRT ignores the sign of negative numbers (but says it was invalid)
                self.id(if t & SIGN != 0 && t & 0x7F80_0000 != 0 { FLAG_I } else { 0 });
                self.fpr[fd] = match sqrt_parts(t) {
                    Some((m, e)) => pack(0, m as u128, e, false).bits,
                    None => 0,
                };
            }
            // ABS and NEG clear O and U
            0x05 => { self.fcr31 &= !(FLAG_O | FLAG_U); self.fpr[fd] = s & !SIGN }
            0x06 => self.fpr[fd] = s,
            0x07 => { self.fcr31 &= !(FLAG_O | FLAG_U); self.fpr[fd] = s ^ SIGN }
            0x16 => self.fpr[fd] = self.fpu_rsqrt(s, t),
            // the "A" versions put their answer in the accumulator instead of a register
            0x18 => self.fpu_acc = self.ou(add(s, t)),
            0x19 => self.fpu_acc = self.ou(add(s, t ^ SIGN)),
            0x1A => self.fpu_acc = self.ou(mul(s, t)),
            0x1C => self.fpr[fd] = self.ou(madd(acc, s, t, false)),
            0x1D => self.fpr[fd] = self.ou(madd(acc, s, t, true)),
            0x1E => self.fpu_acc = self.ou(madd(acc, s, t, false)),
            0x1F => self.fpu_acc = self.ou(madd(acc, s, t, true)),
            // CVT.W.S: float to whole number, chopping off the fraction (too big = the biggest)
            0x24 => {
                let (sign, e, m) = parts(s);
                self.fpr[fd] = if e >= 0x9E {
                    if sign != 0 { 0x8000_0000 } else { 0x7FFF_FFFF }
                } else if e < 127 {
                    0
                } else {
                    let n = (m >> (150 - e).max(0) << (e - 150).max(0)) as u32;
                    if sign != 0 { n.wrapping_neg() } else { n }
                };
            }
            // MAX/MIN compare the bits as they are (denormals too, and -0 is below +0)
            0x28 => self.fpr[fd] = if bits_order(s) >= bits_order(t) { s } else { t },
            0x29 => self.fpr[fd] = if bits_order(s) <= bits_order(t) { s } else { t },
            0x30 | 0x32 | 0x34 | 0x36 => {
                let c = match i & 63 {
                    0x30 => false,
                    0x32 => key(s) == key(t),
                    0x34 => key(s) < key(t),
                    _ => key(s) <= key(t),
                };
                self.fcr31 = if c { self.fcr31 | COND } else { self.fcr31 & !COND };
            }
            f => return self.unknown(i, format!("FPU .S function {f:#04x}")),
        }
        Ok(())
    }

    /// DIV.S: s / t rounded to the nearest; dividing by 0 gives the biggest number (and says so).
    fn fpu_div(&mut self, s: u32, t: u32) -> u32 {
        let ((ss, es, ms), (st, et, mt)) = (parts(s), parts(t));
        if mt == 0 {
            self.id(if ms == 0 { FLAG_I } else { FLAG_D });
            return (ss ^ st) | MAX;
        }
        self.id(0);
        pack(ss ^ st, ((ms as u128) << 26) / mt as u128, es - et - 26, true).bits
    }

    /// RSQRT.S: s / sqrt(t): the root rounded to the nearest, then s times its reciprocal
    /// (also rounded to the nearest), chopped. The answer takes s's sign.
    fn fpu_rsqrt(&mut self, s: u32, t: u32) -> u32 {
        let (ss, es, ms) = parts(s);
        let Some((mr, er)) = sqrt_parts(t) else {
            self.id(if ms == 0 { FLAG_I } else { FLAG_D });
            return ss | MAX;
        };
        self.id(if t & SIGN != 0 { FLAG_I } else { 0 });
        if ms == 0 {
            return ss;
        }
        let (mi, ei) = normalise((1u128 << 50) / mr as u128, -50 - er, true);
        pack(ss, ms as u128 * mi as u128, es - 150 + ei, false).bits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_and_mul_chop_towards_zero() {
        // 1/3 + 1/3 and 1.5 × 1.5 the way a PS2 does them
        assert_eq!(add(0x3EAA_AAAB, 0x3EAA_AAAB).bits, 0x3F2A_AAAB);
        assert_eq!(mul(0x3FC0_0000, 0x3FC0_0000).bits, 0x4010_0000);
        // the smaller number's bits that are shifted out are lost: 1 - a tiny bit is 1
        assert_eq!(add(0x3F80_0000, 0xB3C0_0000).bits, 0x3F80_0000);
        assert_eq!(add(0x3F80_0000, 0xBF80_0000).bits, 0, "x - x is +0");
        assert_eq!(add(SIGN, SIGN).bits, SIGN, "-0 + -0 is -0");
    }

    #[test]
    fn no_infinity_no_nan_no_denormals() {
        // exponent 255 is ordinary numbers; too big is 0x7FFFFFFF, keeping the sign
        assert_eq!(add(0x7F80_0000, 0x3F80_0000).bits, 0x7F80_0000);
        let a = add(0x7F7F_FFFF, 0x7F7F_FFFF);
        assert_eq!((a.bits, a.over), (0x7F7F_FFFF + 0x80_0000, false));
        let a = mul(0x7F7F_FFFF, 0xFF7F_FFFF);
        assert_eq!((a.bits, a.over), (0xFFFF_FFFF, true));
        let a = mul(0x0080_0000, 0x3F00_0000);
        assert_eq!((a.bits, a.under), (0, true), "too small is 0");
        assert_eq!(add(0x0000_0001, 0x3F80_0000).bits, 0x3F80_0000, "a denormal input is 0");
        assert_eq!(key(0x0000_0001), key(0), "and compares equal to 0");
    }

    #[test]
    fn the_multiplier_drops_a_notch_on_some_exact_products() {
        // ps2autotests cpu/ee_fpu/muldiv: 1.0 × 0x3FFFFFFF but not 0x3FFFFFFF × 1.0
        assert_eq!(mul(0x3F80_0000, 0x3FFF_FFFF).bits, 0x3FFF_FFFE);
        assert_eq!(mul(0x3FFF_FFFF, 0x3F80_0000).bits, 0x3FFF_FFFF);
        assert_eq!(mul(0x4040_0000, 0x4040_0000).bits, 0x4110_0000); // 3 × 3
    }

    #[test]
    fn divide_and_roots_round_to_the_nearest() {
        let e = &mut crate::ee::Ee::new();
        assert_eq!(e.fpu_div(0x3F80_0000, 0x3FFF_FFFF), 0x3F00_0001);
        assert_eq!(e.fpu_div(0x3F80_0000, 0x4040_0000), 0x3EAA_AAAB); // 1/3
        assert_eq!(e.fpu_div(0, 0), MAX);
        assert_eq!(e.fcr31 & (FLAG_I | STICKY_I), FLAG_I | STICKY_I, "0/0 is invalid");
        assert_eq!(e.fpu_div(0x3F80_0000, SIGN), SIGN | MAX);
        assert_eq!(e.fcr31 & (FLAG_I | FLAG_D), FLAG_D, "1/0 divides by zero");
        assert_eq!(pack(0, sqrt_parts(0x4000_0000).unwrap().0 as u128, sqrt_parts(0x4000_0000).unwrap().1, false).bits, 0x3FB5_04F3);
        assert_eq!(e.fpu_rsqrt(0x3F80_0000, 0x41C8_0000), 0x3E4C_CCCD); // 1/sqrt(25)
        assert_eq!(e.fpu_rsqrt(0x4040_0000, 0x4040_0000), 0x3FDD_B3D7); // 3/sqrt(3)
        assert_eq!(e.fpu_rsqrt(0xFFFF_FFFF, 0xFFFF_FFFF), 0xDFB5_04F2);
    }
}

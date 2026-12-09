//! COP1, the EE's FPU (floating point unit): maths on 32-bit floats.
//!
//! It's *not* a normal IEEE 754 FPU, and these differences are copied:
//! - there's no infinity and no NaN: an answer too big to fit becomes the biggest float there is
//!   (keeping its sign), and dividing by zero does the same
//! - numbers too tiny to store normally ("denormals") are just 0
//! - answers are always rounded towards zero (chopped), never to the nearest
//!
//! Not copied yet: the sticky flags in FCR31, and the exact way the hardware loses the
//! last bit in some additions of numbers with very different sizes.

use super::{Ee, Stop, sext32};

/// The biggest float (positive), as bits.
const MAX: u32 = 0x7F7F_FFFF;
const SIGN: u32 = 0x8000_0000;
/// FCR31's condition bit, set by the compare instructions, tested by BC1T/BC1F.
const COND: u32 = 1 << 23;

/// Read a register's bits as a number the way the EE sees them.
fn get(bits: u32) -> f64 {
    match (bits >> 23) & 0xFF {
        0 => if bits & SIGN != 0 { -0.0 } else { 0.0 }, // denormals are 0
        // what would be infinity/NaN on a PC is just a very big number here; GS2 treats it as
        // the biggest float (the real value is up to twice that)
        0xFF => f32::from_bits((bits & SIGN) | MAX) as f64,
        _ => f32::from_bits(bits) as f64,
    }
}

/// Turn an exact (f64) answer into the EE's 32-bit float: chopped towards zero,
/// too big = the biggest float, too small = 0.
fn put(x: f64) -> u32 {
    let sign = if x.is_sign_negative() { SIGN } else { 0 };
    if x.is_nan() { return MAX; }
    let mut f = x as f32; // this rounds to the nearest...
    if (f as f64).abs() > x.abs() {
        // ...so step one notch back towards zero if it rounded away from zero
        f = f32::from_bits(f.to_bits() - 1);
    }
    let bits = f.to_bits();
    match (bits >> 23) & 0xFF {
        0 => sign,               // denormal (or 0): 0
        0xFF => sign | MAX,      // overflowed to infinity: the biggest float
        _ => bits,
    }
}

/// Order floats by their bits (sign + size), which is how the EE compares them.
fn key(bits: u32) -> i64 {
    let mag = (bits & !SIGN) as i64;
    if bits & SIGN != 0 { -mag } else { mag }
}

impl Ee {
    pub(super) fn cop1_op(&mut self, i: u32) -> Result<(), Stop> {
        let rt = ((i >> 16) & 31) as usize;
        let fs = ((i >> 11) & 31) as usize;
        match (i >> 21) & 31 {
            0x00 => self.set(rt, sext32(self.fpr[fs])), // MFC1
            0x02 => {
                // CFC1: only the ID register (0) and the control/status register (31) exist
                let v = match fs { 0 => 0x2E30, 31 => self.fcr31, _ => 0 };
                self.set(rt, sext32(v));
            }
            0x04 => self.fpr[fs] = self.r(rt) as u32, // MTC1
            0x06 => if fs == 31 { self.fcr31 = self.r(rt) as u32 }, // CTC1
            // BC1F / BC1T / BC1FL / BC1TL: branch on the condition bit
            0x08 => {
                let cond = self.fcr31 & COND != 0;
                let off = i as u16 as i16 as i32 as u32;
                match rt {
                    0 => self.branch(!cond, off),
                    1 => self.branch(cond, off),
                    2 => self.branch_likely(!cond, off),
                    3 => self.branch_likely(cond, off),
                    _ => return self.unknown(i, "BC1 with a strange condition"),
                }
            }
            0x10 => return self.fpu_single(i),
            // CVT.S.W: whole number to float
            0x14 if i & 63 == 0x20 => {
                let fd = ((i >> 6) & 31) as usize;
                self.fpr[fd] = put(self.fpr[fs] as i32 as f64);
            }
            f => return self.unknown(i, format!("COP1 (FPU) {f:#04x}")),
        }
        Ok(())
    }

    fn fpu_single(&mut self, i: u32) -> Result<(), Stop> {
        let ft = ((i >> 16) & 31) as usize;
        let fs = ((i >> 11) & 31) as usize;
        let fd = ((i >> 6) & 31) as usize;
        let (sb, tb) = (self.fpr[fs], self.fpr[ft]);
        let (s, t) = (get(sb), get(tb));
        let acc = get(self.fpu_acc);
        match i & 63 {
            0x00 => self.fpr[fd] = put(s + t),
            0x01 => self.fpr[fd] = put(s - t),
            0x02 => self.fpr[fd] = put(s * t),
            0x03 => {
                self.fpr[fd] = if t == 0.0 { ((sb ^ tb) & SIGN) | MAX } else { put(s / t) };
            }
            // SQRT ignores the sign of negative numbers
            0x04 => self.fpr[fd] = put(t.abs().sqrt()),
            0x05 => self.fpr[fd] = sb & !SIGN,
            0x06 => self.fpr[fd] = sb,
            0x07 => self.fpr[fd] = sb ^ SIGN,
            0x16 => {
                let r = t.abs().sqrt();
                self.fpr[fd] = if r == 0.0 { ((sb ^ tb) & SIGN) | MAX } else { put(s / r) };
            }
            // the "A" versions put their answer in the accumulator instead of a register
            0x18 => self.fpu_acc = put(s + t),
            0x19 => self.fpu_acc = put(s - t),
            0x1A => self.fpu_acc = put(s * t),
            0x1C => self.fpr[fd] = put(acc + s * t),
            0x1D => self.fpr[fd] = put(acc - s * t),
            0x1E => self.fpu_acc = put(acc + s * t),
            0x1F => self.fpu_acc = put(acc - s * t),
            // CVT.W.S: float to whole number, chopping off the fraction (too big = the biggest)
            0x24 => {
                self.fpr[fd] = if (sb >> 23) & 0xFF >= 0x9E {
                    if sb & SIGN != 0 { 0x8000_0000 } else { 0x7FFF_FFFF }
                } else {
                    s as i32 as u32
                };
            }
            0x28 => self.fpr[fd] = if key(sb) >= key(tb) { sb } else { tb },
            0x29 => self.fpr[fd] = if key(sb) <= key(tb) { sb } else { tb },
            0x30 | 0x32 | 0x34 | 0x36 => {
                let c = match i & 63 {
                    0x30 => false,
                    0x32 => key(sb) == key(tb),
                    0x34 => key(sb) < key(tb),
                    _ => key(sb) <= key(tb),
                };
                self.fcr31 = if c { self.fcr31 | COND } else { self.fcr31 & !COND };
            }
            f => return self.unknown(i, format!("FPU .S function {f:#04x}")),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_are_chopped_towards_zero() {
        // 1/3 is 0x3EAAAAAB rounded to nearest, but 0x3EAAAAAA chopped
        assert_eq!(put(1.0 / 3.0), 0x3EAA_AAAA);
        assert_eq!(put(-1.0 / 3.0), 0xBEAA_AAAA);
        assert_eq!(put(1.5), 0x3FC0_0000);
    }

    #[test]
    fn no_infinity_and_no_denormals() {
        assert_eq!(put(f32::MAX as f64 * 4.0), MAX);
        assert_eq!(put(-(f32::MAX as f64) * 4.0), SIGN | MAX);
        assert_eq!(put(1e-40), 0);
        assert_eq!(get(0x0000_0001), 0.0, "a denormal input is 0");
        assert_eq!(get(0x7F80_0000), f32::MAX as f64, "PC infinity is just a big number");
    }

    #[test]
    fn compares_order_by_sign_and_size() {
        assert!(key(0xBF80_0000) < key(0x3F80_0000)); // -1 < 1
        assert!(key(0xC000_0000) < key(0xBF80_0000)); // -2 < -1
        assert_eq!(key(SIGN), key(0)); // -0 == +0
    }
}

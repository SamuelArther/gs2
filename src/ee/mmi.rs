//! The R5900's multimedia instructions (MMI). Most of them treat a 128-bit register as a row of
//! smaller numbers ("lanes") and do the same thing to every lane at once:
//! 4 words (32-bit), 8 halfwords (16-bit) or 16 bytes. Lane 0 is the lowest bits.
//!
//! Also here: the second multiplier's instructions (MULT1, DIV1, MFHI1, ...), which work just
//! like MULT, DIV and MFHI but use the top halves of HI and LO.

use super::{Ee, Stop, div32, divu32, sext32};

// ---- splitting a 128-bit value into lanes and back ------------------------------------------

fn words(v: u128) -> [u32; 4] { std::array::from_fn(|i| (v >> (32 * i)) as u32) }
fn halves(v: u128) -> [u16; 8] { std::array::from_fn(|i| (v >> (16 * i)) as u16) }
fn bytes(v: u128) -> [u8; 16] { v.to_le_bytes() }
fn dwords(v: u128) -> [u64; 2] { [v as u64, (v >> 64) as u64] }
fn from_words(w: [u32; 4]) -> u128 { w.iter().enumerate().fold(0, |acc, (i, &x)| acc | (x as u128) << (32 * i)) }
fn from_halves(h: [u16; 8]) -> u128 { h.iter().enumerate().fold(0, |acc, (i, &x)| acc | (x as u128) << (16 * i)) }
fn from_bytes(b: [u8; 16]) -> u128 { u128::from_le_bytes(b) }
fn from_dwords(lo: u64, hi: u64) -> u128 { lo as u128 | (hi as u128) << 64 }

/// Do `f` to each pair of word lanes.
fn map_w(a: u128, b: u128, f: impl Fn(u32, u32) -> u32) -> u128 {
    let (a, b) = (words(a), words(b));
    from_words(std::array::from_fn(|i| f(a[i], b[i])))
}
fn map_h(a: u128, b: u128, f: impl Fn(u16, u16) -> u16) -> u128 {
    let (a, b) = (halves(a), halves(b));
    from_halves(std::array::from_fn(|i| f(a[i], b[i])))
}
fn map_b(a: u128, b: u128, f: impl Fn(u8, u8) -> u8) -> u128 {
    let (a, b) = (bytes(a), bytes(b));
    from_bytes(std::array::from_fn(|i| f(a[i], b[i])))
}

/// "all ones if true, all zeros if false": what the compare instructions put in each lane
fn mask32(c: bool) -> u32 { if c { u32::MAX } else { 0 } }
fn mask16(c: bool) -> u16 { if c { u16::MAX } else { 0 } }
fn mask8(c: bool) -> u8 { if c { u8::MAX } else { 0 } }

/// PLZCW's count: how many bits after the top one are the same as the top one.
fn leading_sign_bits(w: u32) -> u32 {
    let n = if (w as i32) < 0 { w.leading_ones() } else { w.leading_zeros() };
    n - 1
}

impl Ee {
    pub(super) fn mmi(&mut self, i: u32) -> Result<(), Stop> {
        let rs = ((i >> 21) & 31) as usize;
        let rt = ((i >> 16) & 31) as usize;
        let rd = ((i >> 11) & 31) as usize;
        let sa = (i >> 6) & 31;
        let (a, b) = (self.gpr[rs], self.gpr[rt]);
        match i & 63 {
            // MADD / MADDU: multiply and add on to what's in HI:LO; LO also goes to rd
            0x00 | 0x01 | 0x20 | 0x21 => {
                let second = i & 0x20 != 0;
                let (hi, lo) = if second { ((self.hi >> 64) as u64, (self.lo >> 64) as u64) } else { (self.hi as u64, self.lo as u64) };
                let acc = ((hi as u32 as u64) << 32) | lo as u32 as u64;
                let sum = if i & 1 == 0 {
                    acc.wrapping_add((a as u32 as i32 as i64).wrapping_mul(b as u32 as i32 as i64) as u64)
                } else {
                    acc.wrapping_add((a as u32 as u64) * (b as u32 as u64))
                };
                let (h, l) = (sext32((sum >> 32) as u32), sext32(sum as u32));
                if second { self.set_hi_lo1(h, l) } else { self.set_hi_lo(h, l) }
                self.set(rd, l);
            }
            0x04 => {
                let w = words(a);
                self.set(rd, leading_sign_bits(w[0]) as u64 | (leading_sign_bits(w[1]) as u64) << 32);
            }
            0x08 => return self.mmi0(i, rd, a, b),
            0x09 => return self.mmi2(i, rd, a, b),
            0x28 => return self.mmi1(i, rd, a, b),
            0x29 => return self.mmi3(i, rd, a, b),
            0x10 => self.set(rd, (self.hi >> 64) as u64),
            0x11 => self.set_hi_lo1(a as u64, (self.lo >> 64) as u64),
            0x12 => self.set(rd, (self.lo >> 64) as u64),
            0x13 => self.set_hi_lo1((self.hi >> 64) as u64, a as u64),
            // MULT1 / MULTU1 / DIV1 / DIVU1: the second multiplier, answers in HI1/LO1
            0x18 => {
                let p = (a as u32 as i32 as i64).wrapping_mul(b as u32 as i32 as i64) as u64;
                self.set_hi_lo1(sext32((p >> 32) as u32), sext32(p as u32));
                self.set(rd, sext32(p as u32));
            }
            0x19 => {
                let p = (a as u32 as u64) * (b as u32 as u64);
                self.set_hi_lo1(sext32((p >> 32) as u32), sext32(p as u32));
                self.set(rd, sext32(p as u32));
            }
            0x1A => {
                let (q, r) = div32(a as u32, b as u32);
                self.set_hi_lo1(sext32(r), sext32(q));
            }
            0x1B => {
                let (q, r) = divu32(a as u32, b as u32);
                self.set_hi_lo1(sext32(r), sext32(q));
            }
            // PMFHL.LW / .UW: pick words out of HI and LO
            0x30 if sa == 0 || sa == 1 => {
                let (h, l) = (words(self.hi), words(self.lo));
                let k = sa as usize; // 0 = lower word of each half, 1 = upper word
                self.set128(rd, from_words([l[k], h[k], l[2 + k], h[2 + k]]));
            }
            // PMTHL.LW: the opposite
            // PMFHL.SLW: each HI:LO word pair as a 64-bit number, saturated to 32 bits
            0x30 if sa == 2 => {
                let (h, l) = (words(self.hi), words(self.lo));
                let sat = |k: usize| {
                    let v = ((h[k] as u64) << 32 | l[k] as u64) as i64;
                    v.clamp(i32::MIN as i64, i32::MAX as i64) as u64
                };
                self.set128(rd, from_dwords(sat(0), sat(2)));
            }
            // PMFHL.LH: the low halfword of each word of LO and HI
            0x30 if sa == 3 => {
                let (h, l) = (halves(self.hi), halves(self.lo));
                self.set128(rd, from_halves([l[0], l[2], h[0], h[2], l[4], l[6], h[4], h[6]]));
            }
            // PMFHL.SH: each word of LO and HI saturated to 16 bits
            0x30 if sa == 4 => {
                let (h, l) = (words(self.hi), words(self.lo));
                let s = |w: u32| (w as i32).clamp(i16::MIN as i32, i16::MAX as i32) as u16;
                self.set128(rd, from_halves([s(l[0]), s(l[1]), s(h[0]), s(h[1]), s(l[2]), s(l[3]), s(h[2]), s(h[3])]));
            }
            0x31 if sa == 0 => {
                let w = words(a);
                let (mut h, mut l) = (words(self.hi), words(self.lo));
                (l[0], h[0], l[2], h[2]) = (w[0], w[1], w[2], w[3]);
                self.hi = from_words(h);
                self.lo = from_words(l);
            }
            // shifts of every halfword / word by the same amount
            0x34 => self.set128(rd, map_h(b, 0, |x, _| x << (sa & 15))),
            0x36 => self.set128(rd, map_h(b, 0, |x, _| x >> (sa & 15))),
            0x37 => self.set128(rd, map_h(b, 0, |x, _| ((x as i16) >> (sa & 15)) as u16)),
            0x3C => self.set128(rd, map_w(b, 0, |x, _| x << sa)),
            0x3E => self.set128(rd, map_w(b, 0, |x, _| x >> sa)),
            0x3F => self.set128(rd, map_w(b, 0, |x, _| ((x as i32) >> sa) as u32)),
            f => return self.unknown(i, format!("MMI function {f:#04x}")),
        }
        Ok(())
    }

    fn mmi0(&mut self, i: u32, rd: usize, a: u128, b: u128) -> Result<(), Stop> {
        let v = match (i >> 6) & 31 {
            0x00 => map_w(a, b, |x, y| x.wrapping_add(y)),                    // PADDW
            0x01 => map_w(a, b, |x, y| x.wrapping_sub(y)),                    // PSUBW
            0x02 => map_w(a, b, |x, y| mask32(x as i32 > y as i32)),          // PCGTW
            0x03 => map_w(a, b, |x, y| (x as i32).max(y as i32) as u32),      // PMAXW
            0x04 => map_h(a, b, |x, y| x.wrapping_add(y)),                    // PADDH
            0x05 => map_h(a, b, |x, y| x.wrapping_sub(y)),                    // PSUBH
            0x06 => map_h(a, b, |x, y| mask16(x as i16 > y as i16)),          // PCGTH
            0x07 => map_h(a, b, |x, y| (x as i16).max(y as i16) as u16),      // PMAXH
            0x08 => map_b(a, b, |x, y| x.wrapping_add(y)),                    // PADDB
            0x09 => map_b(a, b, |x, y| x.wrapping_sub(y)),                    // PSUBB
            0x0A => map_b(a, b, |x, y| mask8(x as i8 > y as i8)),             // PCGTB
            0x10 => map_w(a, b, |x, y| (x as i32).saturating_add(y as i32) as u32), // PADDSW
            0x11 => map_w(a, b, |x, y| (x as i32).saturating_sub(y as i32) as u32), // PSUBSW
            0x14 => map_h(a, b, |x, y| (x as i16).saturating_add(y as i16) as u16), // PADDSH
            0x15 => map_h(a, b, |x, y| (x as i16).saturating_sub(y as i16) as u16), // PSUBSH
            0x18 => map_b(a, b, |x, y| (x as i8).saturating_add(y as i8) as u8),    // PADDSB
            0x19 => map_b(a, b, |x, y| (x as i8).saturating_sub(y as i8) as u8),    // PSUBSB
            // PEXTL*: zip together the lower halves of rs and rt (rt's lane comes first)
            0x12 => { let (x, y) = (words(a), words(b)); from_words([y[0], x[0], y[1], x[1]]) }
            0x16 => { let (x, y) = (halves(a), halves(b)); from_halves(std::array::from_fn(|k| if k % 2 == 0 { y[k / 2] } else { x[k / 2] })) }
            0x1A => { let (x, y) = (bytes(a), bytes(b)); from_bytes(std::array::from_fn(|k| if k % 2 == 0 { y[k / 2] } else { x[k / 2] })) }
            // PPAC*: keep every other lane: rt's go in the low half, rs's in the high half
            0x13 => { let (x, y) = (words(a), words(b)); from_words([y[0], y[2], x[0], x[2]]) }
            0x17 => { let (x, y) = (halves(a), halves(b)); from_halves(std::array::from_fn(|k| if k < 4 { y[2 * k] } else { x[2 * (k - 4)] })) }
            0x1B => { let (x, y) = (bytes(a), bytes(b)); from_bytes(std::array::from_fn(|k| if k < 8 { y[2 * k] } else { x[2 * (k - 8)] })) }
            // PEXT5: each word's 1-5-5-5 colour spread out to 8 bits a channel (low 3 bits 0)
            0x1E => map_w(b, 0, |w, _| {
                let c = |k: u32| ((w >> (5 * k)) & 0x1F) << (8 * k + 3);
                c(0) | c(1) | c(2) | (w >> 15 & 1) << 31
            }),
            // PPAC5: and back: the top 5 bits of each 8-bit channel, and the top bit as alpha
            0x1F => map_w(b, 0, |w, _| {
                let c = |k: u32| ((w >> (8 * k + 3)) & 0x1F) << (5 * k);
                c(0) | c(1) | c(2) | (w >> 31) << 15
            }),
            f => return self.unknown(i, format!("MMI0 {f:#04x}")),
        };
        self.set128(rd, v);
        Ok(())
    }

    fn mmi1(&mut self, i: u32, rd: usize, a: u128, b: u128) -> Result<(), Stop> {
        let v = match (i >> 6) & 31 {
            // PABSW / PABSH: the most negative number has no positive twin, so it stays the biggest positive one
            0x01 => map_w(b, 0, |x, _| (x as i32).saturating_abs() as u32),
            0x05 => map_h(b, 0, |x, _| (x as i16).saturating_abs() as u16),
            0x02 => map_w(a, b, |x, y| mask32(x == y)),                       // PCEQW
            0x03 => map_w(a, b, |x, y| (x as i32).min(y as i32) as u32),      // PMINW
            0x06 => map_h(a, b, |x, y| mask16(x == y)),                       // PCEQH
            0x07 => map_h(a, b, |x, y| (x as i16).min(y as i16) as u16),      // PMINH
            0x0A => map_b(a, b, |x, y| mask8(x == y)),                        // PCEQB
            // PADSBH: subtract in the low 4 halfwords, add in the high 4
            0x04 => {
                let (x, y) = (halves(a), halves(b));
                from_halves(std::array::from_fn(|k| if k < 4 { x[k].wrapping_sub(y[k]) } else { x[k].wrapping_add(y[k]) }))
            }
            0x10 => map_w(a, b, |x, y| x.saturating_add(y)),                  // PADDUW
            0x11 => map_w(a, b, |x, y| x.saturating_sub(y)),                  // PSUBUW
            0x14 => map_h(a, b, |x, y| x.saturating_add(y)),                  // PADDUH
            0x15 => map_h(a, b, |x, y| x.saturating_sub(y)),                  // PSUBUH
            0x18 => map_b(a, b, |x, y| x.saturating_add(y)),                  // PADDUB
            0x19 => map_b(a, b, |x, y| x.saturating_sub(y)),                  // PSUBUB
            // PEXTU*: zip together the upper halves of rs and rt
            0x12 => { let (x, y) = (words(a), words(b)); from_words([y[2], x[2], y[3], x[3]]) }
            0x16 => { let (x, y) = (halves(a), halves(b)); from_halves(std::array::from_fn(|k| if k % 2 == 0 { y[4 + k / 2] } else { x[4 + k / 2] })) }
            0x1A => { let (x, y) = (bytes(a), bytes(b)); from_bytes(std::array::from_fn(|k| if k % 2 == 0 { y[8 + k / 2] } else { x[8 + k / 2] })) }
            // QFSRV: put rs on top of rt (256 bits) and take 128 bits starting SA bytes up
            0x1B => {
                let s = (self.sa & 15) * 8;
                if s == 0 { b } else { (b >> s) | (a << (128 - s)) }
            }
            f => return self.unknown(i, format!("MMI1 {f:#04x}")),
        };
        self.set128(rd, v);
        Ok(())
    }

    fn mmi2(&mut self, i: u32, rd: usize, a: u128, b: u128) -> Result<(), Stop> {
        let v = match (i >> 6) & 31 {
            0x00 => self.madd_words(a, b, false, false), // PMADDW
            0x04 => self.madd_words(a, b, false, true),  // PMSUBW
            0x10 => self.mult_halves(a, b, Halves::Add),       // PMADDH
            0x11 => self.mult_halves(a, b, Halves::PairAdd),   // PHMADH
            0x14 => self.mult_halves(a, b, Halves::Sub),       // PMSUBH
            0x15 => self.mult_halves(a, b, Halves::PairSub),   // PHMSBH
            0x1C => self.mult_halves(a, b, Halves::Set),       // PMULTH
            // PDIVBW: each word of rs divided by rt's low halfword (signed); quotients in LO,
            // remainders in HI (dividing by 0 gives -1, or 1 for a negative number, and the
            // number itself as the remainder)
            0x1D => {
                let (x, d) = (words(a), b as u16 as i16 as i32 as u32);
                let qr: [(u32, u32); 4] = std::array::from_fn(|k| div32(x[k], d));
                self.lo = from_words(qr.map(|(q, _)| q));
                self.hi = from_words(qr.map(|(_, r)| r));
                return Ok(());
            }
            // PSLLVW / PSRLVW: shift words 0 and 2 by their own amounts, sign-extend to 64 bits
            0x02 | 0x03 => {
                let (x, y) = (words(a), words(b));
                let f = |k: usize| {
                    let s = x[k] & 31;
                    sext32(if i & 0x40 == 0 { y[k] << s } else { y[k] >> s })
                };
                from_dwords(f(0), f(2))
            }
            0x08 => self.hi, // PMFHI
            0x09 => self.lo, // PMFLO
            // PINTH: interleave rt's low halfwords with rs's high halfwords
            0x0A => { let (x, y) = (halves(a), halves(b)); from_halves(std::array::from_fn(|k| if k % 2 == 0 { y[k / 2] } else { x[4 + k / 2] })) }
            // PMULTW: multiply words 0 and 2, giving two 64-bit answers
            0x0C => {
                let (x, y) = (words(a), words(b));
                let p = |k: usize| (x[k] as i32 as i64).wrapping_mul(y[k] as i32 as i64) as u64;
                let (p0, p2) = (p(0), p(2));
                self.lo = from_dwords(sext32(p0 as u32), sext32(p2 as u32));
                self.hi = from_dwords(sext32((p0 >> 32) as u32), sext32((p2 >> 32) as u32));
                from_dwords(p0, p2)
            }
            // PDIVW: divide words 0 and 2
            0x0D => {
                let (x, y) = (words(a), words(b));
                let (q0, r0) = div32(x[0], y[0]);
                let (q2, r2) = div32(x[2], y[2]);
                self.lo = from_dwords(sext32(q0), sext32(q2));
                self.hi = from_dwords(sext32(r0), sext32(r2));
                return Ok(());
            }
            0x0E => from_dwords(b as u64, a as u64), // PCPYLD: low doublewords side by side
            0x12 => a & b,                           // PAND
            0x13 => a ^ b,                           // PXOR
            // PEXEH: swap halfwords 0 and 2 in each doubleword
            0x1A => { let h = halves(b); from_halves([h[2], h[1], h[0], h[3], h[6], h[5], h[4], h[7]]) }
            // PREVH: reverse the halfwords in each doubleword
            0x1B => { let h = halves(b); from_halves([h[3], h[2], h[1], h[0], h[7], h[6], h[5], h[4]]) }
            // PEXEW: swap words 0 and 2
            0x1E => { let w = words(b); from_words([w[2], w[1], w[0], w[3]]) }
            // PROT3W: rotate the lower 3 words
            0x1F => { let w = words(b); from_words([w[1], w[2], w[0], w[3]]) }
            f => return self.unknown(i, format!("MMI2 {f:#04x}")),
        };
        self.set128(rd, v);
        Ok(())
    }

    fn mmi3(&mut self, i: u32, rd: usize, a: u128, b: u128) -> Result<(), Stop> {
        let v = match (i >> 6) & 31 {
            0x00 => self.madd_words(a, b, true, false), // PMADDUW
            // PSRAVW: arithmetic shift words 0 and 2 by their own amounts
            0x03 => {
                let (x, y) = (words(a), words(b));
                let f = |k: usize| sext32(((y[k] as i32) >> (x[k] & 31)) as u32);
                from_dwords(f(0), f(2))
            }
            0x08 => { self.hi = a; return Ok(()); } // PMTHI
            0x09 => { self.lo = a; return Ok(()); } // PMTLO
            // PINTEH: interleave the even halfwords of rt and rs
            0x0A => { let (x, y) = (halves(a), halves(b)); from_halves(std::array::from_fn(|k| if k % 2 == 0 { y[k] } else { x[k - 1] })) }
            // PMULTUW: unsigned PMULTW
            0x0C => {
                let (x, y) = (words(a), words(b));
                let (p0, p2) = (x[0] as u64 * y[0] as u64, x[2] as u64 * y[2] as u64);
                self.lo = from_dwords(sext32(p0 as u32), sext32(p2 as u32));
                self.hi = from_dwords(sext32((p0 >> 32) as u32), sext32((p2 >> 32) as u32));
                from_dwords(p0, p2)
            }
            // PDIVUW: unsigned PDIVW
            0x0D => {
                let (x, y) = (words(a), words(b));
                let (q0, r0) = divu32(x[0], y[0]);
                let (q2, r2) = divu32(x[2], y[2]);
                self.lo = from_dwords(sext32(q0), sext32(q2));
                self.hi = from_dwords(sext32(r0), sext32(r2));
                return Ok(());
            }
            0x0E => from_dwords(dwords(a)[1], dwords(b)[1]), // PCPYUD: high doublewords side by side
            0x12 => a | b,                                   // POR
            0x13 => !(a | b),                                // PNOR
            // PEXCH: swap halfwords 1 and 2 in each doubleword
            0x1A => { let h = halves(b); from_halves([h[0], h[2], h[1], h[3], h[4], h[6], h[5], h[7]]) }
            // PCPYH: copy halfword 0 to the whole low doubleword, halfword 4 to the high one
            0x1B => { let h = halves(b); from_halves([h[0], h[0], h[0], h[0], h[4], h[4], h[4], h[4]]) }
            // PEXCW: swap words 1 and 2
            0x1E => { let w = words(b); from_words([w[0], w[2], w[1], w[3]]) }
            f => return self.unknown(i, format!("MMI3 {f:#04x}")),
        };
        self.set128(rd, v);
        Ok(())
    }
}

/// The halfword multiplies: what each product does to its word of HI/LO.
enum Halves { Set, Add, Sub, PairAdd, PairSub }

impl Ee {
    /// PMADDW / PMSUBW / PMADDUW: words 0 and 2 multiplied (as 64-bit numbers), added to or
    /// taken from HI:LO's words 0 and 2, which get the 32-bit halves sign-extended; rd gets the
    /// two 64-bit answers.
    fn madd_words(&mut self, a: u128, b: u128, unsigned: bool, sub: bool) -> u128 {
        let (x, y) = (words(a), words(b));
        let (h, l) = (words(self.hi), words(self.lo));
        let f = |k: usize| {
            let acc = (h[k] as u64) << 32 | l[k] as u64;
            let p = if unsigned { x[k] as u64 * y[k] as u64 } else { (x[k] as i32 as i64 * y[k] as i32 as i64) as u64 };
            if sub { acc.wrapping_sub(p) } else { acc.wrapping_add(p) }
        };
        let (s0, s2) = (f(0), f(2));
        self.lo = from_dwords(sext32(s0 as u32), sext32(s2 as u32));
        self.hi = from_dwords(sext32((s0 >> 32) as u32), sext32((s2 >> 32) as u32));
        from_dwords(s0, s2)
    }

    /// PMULTH / PMADDH / PMSUBH / PHMADH / PHMSBH: the 8 signed halfword products go to the
    /// words of LO and HI in the order LO0 LO1 HI0 HI1 LO2 LO3 HI2 HI3 (set, added or taken
    /// away), or for the pair forms each pair's sum (or difference, odd minus even) goes to
    /// the even word and the odd product (inverted for PHMSBH, as on a real PS2) to the odd
    /// word. rd gets LO0, HI0, LO2, HI2.
    fn mult_halves(&mut self, a: u128, b: u128, op: Halves) -> u128 {
        let (x, y) = (halves(a), halves(b));
        let p: [u32; 8] = std::array::from_fn(|k| (x[k] as i16 as i32).wrapping_mul(y[k] as i16 as i32) as u32);
        let (mut h, mut l) = (words(self.hi), words(self.lo));
        // where product k goes: (HI?, word)
        const TO: [(bool, usize); 8] = [(false, 0), (false, 1), (true, 0), (true, 1), (false, 2), (false, 3), (true, 2), (true, 3)];
        for (k, &(hi, w)) in TO.iter().enumerate() {
            let r = if hi { &mut h[w] } else { &mut l[w] };
            *r = match op {
                Halves::Set => p[k],
                Halves::Add => r.wrapping_add(p[k]),
                Halves::Sub => r.wrapping_sub(p[k]),
                Halves::PairAdd if k % 2 == 0 => p[k + 1].wrapping_add(p[k]),
                Halves::PairSub if k % 2 == 0 => p[k + 1].wrapping_sub(p[k]),
                Halves::PairAdd => p[k],
                Halves::PairSub => !p[k],
            };
        }
        self.hi = from_words(h);
        self.lo = from_words(l);
        from_words([l[0], h[0], l[2], h[2]])
    }
}

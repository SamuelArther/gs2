//! The vector units' floating point maths.
//!
//! VU floats look like normal 32-bit IEEE 754 floats (1 sign bit, 8 exponent bits, 23 fraction
//! bits) but the rules are different, and games depend on the differences:
//!
//! - There is no infinity and no NaN. Exponent 255 is just a normal (very big) number, so the
//!   biggest float is 0x7FFF_FFFF (about 6.8e38), not 0x7F7F_FFFF like on a PC.
//! - Numbers too tiny to store normally ("denormals", exponent 0) count as 0.
//! - Answers are rounded towards zero (chopped), never to the nearest.
//! - An answer too big to fit becomes the biggest float (keeping its sign) and sets the O
//!   ("overflow") flag. An answer too small becomes 0 (keeping its sign) and sets U
//!   ("underflow") and Z ("zero").
//! - The adder lines the two numbers up by shifting the smaller one right. It keeps just one
//!   extra ("guard") bit below the 24 bits of mantissa; whatever falls off past that is simply
//!   lost (a PC keeps three, plus a "sticky" bit). So adding a very small number to a big one
//!   can give a slightly different answer from a PC's.
//!
//! Sony's VU manual says the maths is 24 bits with the answer truncated, "but the least
//! significant bit may vary". The single guard bit is what hardware tests have shown (it's
//! described in the PCSX2 wiki's VU documentation).
//!
//! The EE's FPU (`src/ee/fpu.rs`) follows similar rules, but its biggest float is 0x7F7F_FFFF,
//! so the two can't share their conversions.
//!
//! Each answer comes with its flags for one field: Z (zero), S (sign), U (underflow) and
//! O (overflow), as the bits below.

pub const SIGN: u32 = 0x8000_0000;
/// The biggest VU float (exponent 255 is a normal number on the VU).
pub const MAX: u32 = 0x7FFF_FFFF;

/// One field's flags.
pub const Z: u8 = 1;
pub const S: u8 = 2;
pub const U: u8 = 4;
pub const O: u8 = 8;

/// The flags a plain answer gets: Z if it's 0, S if it's negative.
pub fn flags_of(bits: u32) -> u8 {
    let mut f = 0;
    if bits & 0x7F80_0000 == 0 { f |= Z; }
    if bits & SIGN != 0 { f |= S; }
    f
}

/// What a VU float is worth. Denormals are 0; exponent 255 is a normal number.
/// (An f64 holds every VU float exactly.)
pub fn value(bits: u32) -> f64 {
    let exp = ((bits >> 23) & 0xFF) as i32;
    let sign = if bits & SIGN != 0 { -1.0 } else { 1.0 };
    if exp == 0 { return sign * 0.0; }
    let mant = ((bits & 0x7F_FFFF) | 0x80_0000) as f64;
    sign * mant * 2f64.powi(exp - 150)
}

/// Turn an exact answer into a VU float: chopped towards zero, too big = the biggest float
/// (flag O), too small = 0 (flags U and Z).
///
/// "Exact" matters: the f64 must hold the true answer, or the chop is off. Products of two VU
/// floats always fit in an f64; quotients and square roots don't, but an f64 gets close enough
/// that chopping it never lands on the wrong side of a VU float.
pub fn from_value(x: f64) -> (u32, u8) {
    let sign = if x.is_sign_negative() { SIGN } else { 0 };
    let sflag = if sign != 0 { S } else { 0 };
    if x == 0.0 { return (sign, Z | sflag); }
    let bits = x.to_bits();
    let exp = ((bits >> 52) & 0x7FF) as i32 - 1023 + 127;
    let frac = ((bits >> 29) & 0x7F_FFFF) as u32; // the top 23 fraction bits: chopped
    if exp > 255 { return (sign | MAX, O | sflag); }
    if exp < 1 { return (sign, U | Z | sflag); }
    (sign | (exp as u32) << 23 | frac, sflag)
}

/// Split a VU float into (sign, exponent, 24-bit mantissa with its hidden 1). Denormals and
/// zeroes come out with a zero mantissa.
fn parts(bits: u32) -> (u32, i32, u64) {
    let exp = ((bits >> 23) & 0xFF) as i32;
    let mant = if exp == 0 { 0 } else { ((bits & 0x7F_FFFF) | 0x80_0000) as u64 };
    (bits & SIGN, exp, mant)
}

/// How many extra bits the adder keeps below the mantissa.
const GUARD: u32 = 1;

/// a + b, the way the VU's adder does it.
///
/// Both mantissas get one guard bit, then the smaller number's is shifted right until the
/// exponents match; bits that fall off past the guard bit are lost. Then the mantissas are
/// added (or subtracted), the answer is lined up again so its top bit is the hidden 1, and
/// everything below the 23 fraction bits (the guard bit too) is chopped.
pub fn add(a: u32, b: u32) -> (u32, u8) {
    let (sa, ea, ma) = parts(a);
    let (sb, eb, mb) = parts(b);
    if mb == 0 && ma == 0 {
        // 0 + 0: negative only if both are negative zeroes
        let s = sa & sb;
        return (s, flags_of(s));
    }
    if mb == 0 { let r = a; return (r, flags_of(r)); }
    if ma == 0 { let r = b; return (r, flags_of(r)); }
    // put the bigger one first
    let ((s1, e1, m1), (s2, e2, m2)) = if (ea, ma) >= (eb, mb) { ((sa, ea, ma), (sb, eb, mb)) } else { ((sb, eb, mb), (sa, ea, ma)) };
    let shift = (e1 - e2) as u32;
    let (m1, m2) = (m1 << GUARD, m2 << GUARD);
    let m2 = if shift >= 32 { 0 } else { m2 >> shift };
    let (mut m, mut e) = if s1 == s2 { (m1 + m2, e1) } else { (m1 - m2, e1) };
    if m == 0 { return (0, Z); } // x - x is +0
    // line the answer up again: the hidden 1 back at the top (bit 23 + the guard bit)
    while m >= 1 << (24 + GUARD) { m >>= 1; e += 1; }
    while m < 1 << (23 + GUARD) { m <<= 1; e -= 1; }
    pack(s1, e, (m >> GUARD) as u32)
}

/// a - b.
pub fn sub(a: u32, b: u32) -> (u32, u8) { add(a, b ^ SIGN) }

/// a * b, chopped.
pub fn mul(a: u32, b: u32) -> (u32, u8) {
    let (sa, ea, ma) = parts(a);
    let (sb, eb, mb) = parts(b);
    let sign = sa ^ sb;
    if ma == 0 || mb == 0 { return (sign, flags_of(sign)); }
    // 24 x 24 bits = 47 or 48 bits: keep the top 24
    let p = ma * mb;
    let (m, e) = if p >= 1 << 47 { (p >> 24, ea + eb - 127 + 1) } else { (p >> 23, ea + eb - 127) };
    pack(sign, e, m as u32)
}

/// Build a float from a sign, a (maybe out of range) exponent and a 24-bit mantissa.
fn pack(sign: u32, exp: i32, mant: u32) -> (u32, u8) {
    let sflag = if sign != 0 { S } else { 0 };
    if exp > 255 { return (sign | MAX, O | sflag); }
    if exp < 1 { return (sign, U | Z | sflag); }
    (sign | (exp as u32) << 23 | (mant & 0x7F_FFFF), sflag)
}

/// acc + a * b (MADD) / acc - a * b (MSUB). The VU multiplies first, chopping the product to a
/// float, then adds: two roundings, not one. The flags are the addition's; the product's own
/// overflow / underflow only reach the status flag's sticky bits, so they come back separately
/// (as the third value).
pub fn madd(acc: u32, a: u32, b: u32, minus: bool) -> (u32, u8, u8) {
    let (p, pf) = mul(a, b);
    let (r, f) = add(acc, if minus { p ^ SIGN } else { p });
    (r, f, pf & (O | U))
}

/// Order VU floats the way MAX and MINI do: straight from the bits, as sign + size (so any
/// bit pattern can be compared, and -0 counts as just below +0).
pub fn order(bits: u32) -> i64 {
    let mag = (bits & !SIGN) as i64;
    if bits & SIGN != 0 { -mag - 1 } else { mag }
}

// ---- the EFU's functions (VU1) -------------------------------------------------------------
//
// Sony's VU manual gives the series the EFU uses for its harder functions, with their
// constants (as float bits). GS2 works them out with the VU's own chopped maths, in the order
// they're written. (The EFU's insides may round slightly differently, so the last bit or so
// could differ from a real PS2.)

const ESIN_S: [u32; 5] = [0x3F80_0000, 0xBE2A_AAA4, 0x3C08_873C, 0xB94F_B21F, 0x362E_9C14];
const EATAN_T: [u32; 8] = [0x3F7F_FFF5, 0xBEAA_A61C, 0x3E4C_40A6, 0xBE0E_6C63, 0x3DC5_77DF, 0xBD65_01C4, 0x3CB3_1652, 0xBB84_D7E7];
const PI_4: u32 = 0x3F49_0FDB;
const EEXP_E: [u32; 6] = [0x3E7F_FFA8, 0x3D00_07F4, 0x3B29_D3FF, 0x3933_E553, 0x36B6_3510, 0x3539_61AC];
pub const ONE: u32 = 0x3F80_0000;

fn mul0(a: u32, b: u32) -> u32 { mul(a, b).0 }
fn add0(a: u32, b: u32) -> u32 { add(a, b).0 }

/// ESIN: sin(x) for x in -pi/2..pi/2, as S1 x + S2 x^3 + S3 x^5 + S4 x^7 + S5 x^9.
pub fn esin(x: u32) -> u32 {
    let x2 = mul0(x, x);
    let mut power = x;
    let mut sum = mul0(ESIN_S[0], x);
    for s in &ESIN_S[1..] {
        power = mul0(power, x2);
        sum = add0(sum, mul0(*s, power));
    }
    sum
}

/// The arctangent series: T1 t + T2 t^3 + ... + T8 t^15 + pi/4, where t = (x - 1) / (x + 1).
/// Gives atan(x) for x in 0..1. `top` / `bottom` are x - 1 and x + 1 (EATANxy and EATANxz
/// pass y - x and y + x, which is the same thing for x = y / x without a divide).
pub fn eatan_parts(top: u32, bottom: u32) -> u32 {
    let t = div(top, bottom).0;
    let t2 = mul0(t, t);
    let mut power = t;
    let mut sum = mul0(EATAN_T[0], t);
    for k in &EATAN_T[1..] {
        power = mul0(power, t2);
        sum = add0(sum, mul0(*k, power));
    }
    add0(sum, PI_4)
}

pub fn eatan(x: u32) -> u32 { eatan_parts(sub(x, ONE).0, add0(x, ONE)) }

/// EEXP: e^-x, as 1 / (1 + E1 x + E2 x^2 + ... + E6 x^6)^4.
pub fn eexp(x: u32) -> u32 {
    let mut power = ONE;
    let mut sum = ONE;
    for e in EEXP_E {
        power = mul0(power, x);
        sum = add0(sum, mul0(e, power));
    }
    let sq = mul0(sum, sum);
    div(ONE, mul0(sq, sq)).0
}

/// FTOI: float to a whole number scaled by 2^fraction_bits, chopping off what's left and
/// stopping at the biggest/smallest 32-bit numbers.
pub fn ftoi(bits: u32, fraction_bits: u32) -> u32 {
    let v = (value(bits) * (1u64 << fraction_bits) as f64).trunc();
    if v >= 2147483647.0 { 0x7FFF_FFFF } else if v <= -2147483648.0 { 0x8000_0000 } else { v as i32 as u32 }
}

/// ITOF: a whole number (scaled by 2^fraction_bits) to a float, chopped.
pub fn itof(int: u32, fraction_bits: u32) -> u32 {
    from_value(int as i32 as f64 / (1u64 << fraction_bits) as f64).0
}

/// What DIV, SQRT and RSQRT can say went wrong: I = "invalid", D = "divide by zero".
pub const FLAG_I: u8 = 1;
pub const FLAG_D: u8 = 2;

/// fs / ft for DIV. Dividing by 0 gives the biggest float with the sign of fs ^ ft and the
/// D flag; 0 / 0 gives the I flag instead.
pub fn div(a: u32, b: u32) -> (u32, u8) {
    let (va, vb) = (value(a), value(b));
    let sign = (a ^ b) & SIGN;
    if vb == 0.0 {
        return if va == 0.0 { (sign | MAX, FLAG_I) } else { (sign | MAX, FLAG_D) };
    }
    let (r, _) = from_value(va / vb);
    (r, 0)
}

/// SQRT: the square root of |ft|; a negative number sets the I flag.
pub fn sqrt(b: u32) -> (u32, u8) {
    let v = value(b);
    let flag = if v < 0.0 { FLAG_I } else { 0 };
    let (r, _) = from_value(v.abs().sqrt());
    (r & !SIGN, flag)
}

/// RSQRT: fs / sqrt(|ft|). A negative ft sets I; ft = 0 gives the biggest float and D
/// (or I for 0 / 0).
pub fn rsqrt(a: u32, b: u32) -> (u32, u8) {
    let (va, vb) = (value(a), value(b));
    let mut flag = if vb < 0.0 { FLAG_I } else { 0 };
    if vb == 0.0 {
        flag |= if va == 0.0 { FLAG_I } else { FLAG_D };
        return ((a & SIGN) | MAX, flag);
    }
    let (r, _) = from_value(va / vb.abs().sqrt());
    (r, flag)
}

//! VU tests. Each one hand-assembles a few instruction pairs, runs them as a micro program
//! (or runs a single instruction), and checks the answers, the flags and the cycle counts
//! against Sony's VU User's Manual.

use super::float::{self, MAX, SIGN};
use super::*;

// ---- a tiny assembler --------------------------------------------------------------------

const X: u32 = 8;
const Y: u32 = 4;
const Z: u32 = 2;
const W: u32 = 1;
const XYZ: u32 = 14;
const XYZW: u32 = 15;
/// the usual upper NOP and lower NOP (MOVE with no fields)
const NOPU: u32 = 0x0000_02FF;
const NOPL: u32 = 0x8000_033C;
const IBIT: u32 = 1 << 31;
const EBIT: u32 = 1 << 30;
const MBIT: u32 = 1 << 29;
const DBIT: u32 = 1 << 28;
const TBIT: u32 = 1 << 27;

fn up(f: u32, dest: u32, ft: u32, fs: u32, fd: u32) -> u32 { (dest << 21) | (ft << 16) | (fs << 11) | (fd << 6) | f }
fn upx(e: u32, dest: u32, ft: u32, fs: u32) -> u32 { (dest << 21) | (ft << 16) | (fs << 11) | ((e >> 2) << 6) | 0x3C | (e & 3) }
fn lo40(f: u32, dest: u32, it: u32, is: u32, id: u32) -> u32 { 0x8000_0000 | (dest << 21) | (it << 16) | (is << 11) | (id << 6) | f }
fn lox(e: u32, dest: u32, ft: u32, fs: u32) -> u32 { 0x8000_0000 | upx(e, dest, ft, fs) }
fn lo(opc: u32, dest: u32, it: u32, is: u32, imm: i32) -> u32 { (opc << 25) | (dest << 21) | (it << 16) | (is << 11) | (imm as u32 & 0x7FF) }

fn add(dest: u32, fd: u32, fs: u32, ft: u32) -> u32 { up(0x28, dest, ft, fs, fd) }
fn sub(dest: u32, fd: u32, fs: u32, ft: u32) -> u32 { up(0x2C, dest, ft, fs, fd) }
fn mul(dest: u32, fd: u32, fs: u32, ft: u32) -> u32 { up(0x2A, dest, ft, fs, fd) }
fn madd(dest: u32, fd: u32, fs: u32, ft: u32) -> u32 { up(0x29, dest, ft, fs, fd) }
fn msub(dest: u32, fd: u32, fs: u32, ft: u32) -> u32 { up(0x2D, dest, ft, fs, fd) }
fn max(dest: u32, fd: u32, fs: u32, ft: u32) -> u32 { up(0x2B, dest, ft, fs, fd) }
fn mini(dest: u32, fd: u32, fs: u32, ft: u32) -> u32 { up(0x2F, dest, ft, fs, fd) }
fn addbc(bc: u32, dest: u32, fd: u32, fs: u32, ft: u32) -> u32 { up(bc, dest, ft, fs, fd) }
fn mulbc(bc: u32, dest: u32, fd: u32, fs: u32, ft: u32) -> u32 { up(0x18 | bc, dest, ft, fs, fd) }
fn addi(dest: u32, fd: u32, fs: u32) -> u32 { up(0x22, dest, 0, fs, fd) }
fn mulq(dest: u32, fd: u32, fs: u32) -> u32 { up(0x1C, dest, 0, fs, fd) }
fn mula(dest: u32, fs: u32, ft: u32) -> u32 { upx(0x2A, dest, ft, fs) }
fn maddabc(bc: u32, dest: u32, fs: u32, ft: u32) -> u32 { upx(0x08 | bc, dest, ft, fs) }
fn opmula(fs: u32, ft: u32) -> u32 { upx(0x2E, XYZ, ft, fs) }
fn opmsub(fd: u32, fs: u32, ft: u32) -> u32 { up(0x2E, XYZ, ft, fs, fd) }
fn abs(dest: u32, ft: u32, fs: u32) -> u32 { upx(0x1D, dest, ft, fs) }
fn ftoi(n: u32, dest: u32, ft: u32, fs: u32) -> u32 { upx(0x14 | n, dest, ft, fs) }
fn itof(n: u32, dest: u32, ft: u32, fs: u32) -> u32 { upx(0x10 | n, dest, ft, fs) }
fn clip(fs: u32, ft: u32) -> u32 { upx(0x1F, XYZ, ft, fs) }

fn lq(dest: u32, ft: u32, is: u32, imm: i32) -> u32 { lo(0x00, dest, ft, is, imm) }
fn sq(dest: u32, fs: u32, it: u32, imm: i32) -> u32 { lo(0x01, dest, it, fs, imm) }
fn ilw(dest: u32, it: u32, is: u32, imm: i32) -> u32 { lo(0x04, dest, it, is, imm) }
fn isw(dest: u32, it: u32, is: u32, imm: i32) -> u32 { lo(0x05, dest, it, is, imm) }
fn iaddiu(it: u32, is: u32, imm: u32) -> u32 { (0x08 << 25) | (((imm >> 11) & 0xF) << 21) | (it << 16) | (is << 11) | (imm & 0x7FF) }
fn isubiu(it: u32, is: u32, imm: u32) -> u32 { iaddiu(it, is, imm) | (1 << 25) }
fn iadd(id: u32, is: u32, it: u32) -> u32 { lo40(0x30, 0, it, is, id) }
fn isub(id: u32, is: u32, it: u32) -> u32 { lo40(0x31, 0, it, is, id) }
fn iaddi(it: u32, is: u32, imm: i32) -> u32 { lo40(0x32, 0, it, is, imm as u32 & 31) }
fn iand(id: u32, is: u32, it: u32) -> u32 { lo40(0x34, 0, it, is, id) }
fn ior(id: u32, is: u32, it: u32) -> u32 { lo40(0x35, 0, it, is, id) }
fn b(off: i32) -> u32 { lo(0x20, 0, 0, 0, off) }
fn bal(it: u32, off: i32) -> u32 { lo(0x21, 0, it, 0, off) }
fn jr(is: u32) -> u32 { lo(0x24, 0, 0, is, 0) }
fn jalr(it: u32, is: u32) -> u32 { lo(0x25, 0, it, is, 0) }
fn ibeq(it: u32, is: u32, off: i32) -> u32 { lo(0x28, 0, it, is, off) }
fn ibne(it: u32, is: u32, off: i32) -> u32 { lo(0x29, 0, it, is, off) }
fn ibltz(is: u32, off: i32) -> u32 { lo(0x2C, 0, 0, is, off) }
fn ibgez(is: u32, off: i32) -> u32 { lo(0x2F, 0, 0, is, off) }
fn move_(dest: u32, ft: u32, fs: u32) -> u32 { lox(0x30, dest, ft, fs) }
fn mr32(dest: u32, ft: u32, fs: u32) -> u32 { lox(0x31, dest, ft, fs) }
fn lqi(dest: u32, ft: u32, is: u32) -> u32 { lox(0x34, dest, ft, is) }
fn sqi(dest: u32, fs: u32, it: u32) -> u32 { lox(0x35, dest, it, fs) }
fn lqd(dest: u32, ft: u32, is: u32) -> u32 { lox(0x36, dest, ft, is) }
fn sqd(dest: u32, fs: u32, it: u32) -> u32 { lox(0x37, dest, it, fs) }
fn div(fs: u32, fsf: u32, ft: u32, ftf: u32) -> u32 { lox(0x38, 0, ft, fs) | (fsf << 21) | (ftf << 23) }
fn sqrt(ft: u32, ftf: u32) -> u32 { lox(0x39, 0, ft, 0) | (ftf << 23) }
fn rsqrt(fs: u32, fsf: u32, ft: u32, ftf: u32) -> u32 { lox(0x3A, 0, ft, fs) | (fsf << 21) | (ftf << 23) }
fn waitq() -> u32 { lox(0x3B, 0, 0, 0) }
fn mtir(it: u32, fs: u32, fsf: u32) -> u32 { lox(0x3C, 0, it, fs) | (fsf << 21) }
fn mfir(dest: u32, ft: u32, is: u32) -> u32 { lox(0x3D, dest, ft, is) }
fn ilwr(dest: u32, it: u32, is: u32) -> u32 { lox(0x3E, dest, it, is) }
fn iswr(dest: u32, it: u32, is: u32) -> u32 { lox(0x3F, dest, it, is) }
fn rnext(dest: u32, ft: u32) -> u32 { lox(0x40, dest, ft, 0) }
fn rget(dest: u32, ft: u32) -> u32 { lox(0x41, dest, ft, 0) }
fn rinit(fs: u32, fsf: u32) -> u32 { lox(0x42, 0, 0, fs) | (fsf << 21) }
fn rxor(fs: u32, fsf: u32) -> u32 { lox(0x43, 0, 0, fs) | (fsf << 21) }
fn mfp(dest: u32, ft: u32) -> u32 { lox(0x64, dest, ft, 0) }
fn xtop(it: u32) -> u32 { lox(0x68, 0, it, 0) }
fn xitop(it: u32) -> u32 { lox(0x69, 0, it, 0) }
fn xgkick(is: u32) -> u32 { lox(0x6C, 0, 0, is) }
fn efu(e: u32, fs: u32, fsf: u32) -> u32 { lox(e, 0, 0, fs) | (fsf << 21) }
fn waitp() -> u32 { lox(0x7B, 0, 0, 0) }
fn fcset(imm: u32) -> u32 { (0x11 << 25) | imm }
fn fceq(imm: u32) -> u32 { (0x10 << 25) | imm }
fn fcand(imm: u32) -> u32 { (0x12 << 25) | imm }
fn fcor(imm: u32) -> u32 { (0x13 << 25) | imm }
fn fcget(it: u32) -> u32 { (0x1C << 25) | (it << 16) }
fn fs_op(opc: u32, it: u32, imm: u32) -> u32 { (opc << 25) | (((imm >> 11) & 1) << 21) | (it << 16) | (imm & 0x7FF) }
fn fm_op(opc: u32, it: u32, is: u32) -> u32 { (opc << 25) | (it << 16) | (is << 11) }

fn fl(x: f32) -> u32 { x.to_bits() }
fn v4(x: f32, y: f32, z: f32, w: f32) -> [u32; 4] { [fl(x), fl(y), fl(z), fl(w)] }

/// A VU with a program in its micro memory, ending with an E bit (and a NOP pair in its
/// delay slot).
fn vu_with(id: u8, pairs: &[(u32, u32)]) -> Vu {
    let mut vu = Vu::new(id);
    load(&mut vu, 0, pairs);
    let end = pairs.len() as u32 * 8;
    load(&mut vu, end, &[(NOPU | EBIT, NOPL), (NOPU, NOPL)]);
    vu
}

fn load(vu: &mut Vu, at: u32, pairs: &[(u32, u32)]) {
    for (n, (u, l)) in pairs.iter().enumerate() {
        let a = at as usize + 8 * n;
        vu.code[a..a + 4].copy_from_slice(&l.to_le_bytes());
        vu.code[a + 4..a + 8].copy_from_slice(&u.to_le_bytes());
    }
}

/// Run the program from address 0 until it ends; how many cycles did it take?
fn run(vu: &mut Vu) -> u64 {
    vu.start(0);
    let cycles = vu.run(100_000, &mut None);
    assert!(vu.error.is_none(), "{:?}", vu.error);
    assert!(!vu.running, "the program should have ended");
    cycles
}

/// Run one upper instruction (macro style: answers written at once).
fn one_upper(vu: &mut Vu, op: u32) {
    let out = vu.upper(op).unwrap();
    if let Some((m, v)) = out.acc {
        for f in 0..4 { if m & ops::bit(f) != 0 { vu.acc[f] = v[f]; } }
    }
    if let Some(w) = out.vf { vu.write_vf(w); }
    if let Some(m) = out.mac { vu.set_mac(m, out.sticky); }
    if let Some(c) = out.clip { vu.clip = c; }
}

// ---- the float rules ---------------------------------------------------------------------

#[test]
fn answers_are_chopped_not_rounded() {
    // 1.0000001 + 2^-24: exactly between two floats. A PC rounds to even (0x3F800002),
    // the VU chops (0x3F800001).
    assert_eq!(float::add(0x3F80_0001, 0x3380_0000).0, 0x3F80_0001);
    // 1.3333334^2: a PC says 0x3FE38E3A, the VU 0x3FE38E39
    assert_eq!(float::mul(0x3FAA_AAAB, 0x3FAA_AAAB).0, 0x3FE3_8E39);
    assert_eq!(float::mul(0x3FC0_0001, 0x3FAA_AAAB).0, 0x4000_0000);
    // negative answers chop towards zero too
    assert_eq!(float::mul(0xBFAA_AAAB, 0x3FAA_AAAB).0, 0xBFE3_8E39);
    assert_eq!(float::div(fl(1.0), fl(3.0)).0, 0x3EAA_AAAA);
    assert_eq!(float::div(fl(-1.0), fl(3.0)).0, 0xBEAA_AAAA);
}

#[test]
fn the_adder_keeps_only_one_guard_bit() {
    // 1.0 - 1.5 * 2^-24. Exactly, chopped, that's 0x3F7FFFFE; the VU's adder loses the
    // 0.5 * 2^-24 that falls off past its guard bit, and says 0x3F7FFFFF.
    assert_eq!(float::sub(fl(1.0), 0x33C0_0000).0, 0x3F7F_FFFF);
    // something far too small to reach the guard bit just vanishes
    assert_eq!(float::add(fl(1.0), fl(1e-10)).0, fl(1.0));
    assert_eq!(float::sub(fl(1.0), fl(1e-10)).0, fl(1.0));
    // x - x is +0, with the Z flag
    assert_eq!(float::sub(fl(5.0), fl(5.0)), (0, float::Z));
}

#[test]
fn exponent_255_is_a_number_and_overflow_stops_at_the_biggest_float() {
    // 2^127 * 2 = 2^128: a PC says infinity, the VU has room for it (exponent 255)
    assert_eq!(float::mul(0x7F00_0000, fl(2.0)), (0x7F80_0000, 0));
    assert_eq!(float::value(0x7F80_0000), 2f64.powi(128));
    // 2^128 * 2 doesn't fit: the biggest float, with O
    assert_eq!(float::mul(0x7F80_0000, fl(2.0)), (MAX, float::O));
    assert_eq!(float::mul(0x7F80_0000, fl(-2.0)), (SIGN | MAX, float::O | float::S));
    assert_eq!(float::add(MAX, MAX), (MAX, float::O));
    // what a PC thinks is NaN is just a big number
    assert_eq!(float::add(0x7FC0_0000, 0xFFC0_0000).0, 0);
}

#[test]
fn tiny_numbers_are_zero() {
    // 2^-126 / 2 is too small: 0, with U and Z
    assert_eq!(float::mul(0x0080_0000, fl(0.5)), (0, float::U | float::Z));
    assert_eq!(float::mul(0x8080_0000, fl(0.5)), (SIGN, float::U | float::Z | float::S));
    // denormal inputs count as 0
    assert_eq!(float::add(0x0000_0001, fl(1.0)).0, fl(1.0));
    assert_eq!(float::mul(0x0040_0000, 0x7E80_0000).0, 0);
}

#[test]
fn ftoi_and_itof() {
    assert_eq!(float::ftoi(fl(1.75), 0), 1);
    assert_eq!(float::ftoi(fl(-1.75), 0), (-1i32) as u32);
    assert_eq!(float::ftoi(fl(1.75), 4), 28);
    assert_eq!(float::ftoi(fl(0.5), 15), 0x4000);
    assert_eq!(float::ftoi(fl(1e10), 0), 0x7FFF_FFFF, "too big: the biggest whole number");
    assert_eq!(float::ftoi(fl(-1e10), 0), 0x8000_0000);
    assert_eq!(float::itof(7, 0), fl(7.0));
    assert_eq!(float::itof(-24i32 as u32, 4), fl(-1.5));
    assert_eq!(float::itof(1, 12), fl(1.0 / 4096.0));
    assert_eq!(float::itof(0x7FFF_FFFF, 0), 0x4EFF_FFFF, "2^31 - 1 chopped to 24 bits");
}

#[test]
fn divide_square_root_and_their_flags() {
    use float::{FLAG_D, FLAG_I};
    assert_eq!(float::div(fl(6.0), fl(-2.0)), (fl(-3.0), 0));
    assert_eq!(float::div(fl(-1.0), 0), (SIGN | MAX, FLAG_D), "x / 0: the biggest float, D");
    assert_eq!(float::div(0, 0), (MAX, FLAG_I), "0 / 0: I, not D");
    assert_eq!(float::sqrt(fl(16.0)), (fl(4.0), 0));
    assert_eq!(float::sqrt(fl(-16.0)), (fl(4.0), FLAG_I), "negative: the root of |x|, I");
    assert_eq!(float::rsqrt(fl(1.0), fl(4.0)), (fl(0.5), 0));
    assert_eq!(float::rsqrt(fl(1.0), fl(-4.0)), (fl(0.5), FLAG_I));
    assert_eq!(float::rsqrt(fl(1.0), 0), (MAX, FLAG_D));
}

// ---- upper instructions ------------------------------------------------------------------

#[test]
fn add_sub_mul_only_touch_their_fields() {
    let mut vu = Vu::new(0);
    vu.vf[1] = v4(1.0, 2.0, 3.0, 4.0);
    vu.vf[2] = v4(10.0, 20.0, 30.0, 40.0);
    vu.vf[3] = v4(-1.0, -1.0, -1.0, -1.0);
    one_upper(&mut vu, add(X | Z, 3, 1, 2));
    assert_eq!(vu.vf[3], v4(11.0, -1.0, 33.0, -1.0));
    one_upper(&mut vu, sub(XYZW, 4, 1, 2));
    assert_eq!(vu.vf[4], v4(-9.0, -18.0, -27.0, -36.0));
    one_upper(&mut vu, mul(Y | W, 4, 1, 2));
    assert_eq!(vu.vf[4], v4(-9.0, 40.0, -27.0, 160.0));
    one_upper(&mut vu, add(XYZW, 0, 1, 2));
    assert_eq!(vu.vf[0], VF0, "VF00 can't be written");
}

#[test]
fn broadcast_i_and_q_versions() {
    let mut vu = Vu::new(0);
    vu.vf[1] = v4(1.0, 2.0, 3.0, 4.0);
    vu.vf[2] = v4(10.0, 20.0, 30.0, 40.0);
    one_upper(&mut vu, addbc(1, XYZW, 3, 1, 2)); // ADDy: + vf2.y
    assert_eq!(vu.vf[3], v4(21.0, 22.0, 23.0, 24.0));
    one_upper(&mut vu, mulbc(3, XYZW, 3, 1, 2)); // MULw: * vf2.w
    assert_eq!(vu.vf[3], v4(40.0, 80.0, 120.0, 160.0));
    vu.i = fl(0.5);
    one_upper(&mut vu, addi(XYZW, 3, 1));
    assert_eq!(vu.vf[3], v4(1.5, 2.5, 3.5, 4.5));
    vu.q = fl(-2.0);
    one_upper(&mut vu, mulq(X, 3, 1));
    assert_eq!(vu.vf[3][0], fl(-2.0));
    // the w-broadcast from VF00 is the usual way to add 1.0
    one_upper(&mut vu, addbc(3, XYZW, 4, 1, 0));
    assert_eq!(vu.vf[4], v4(2.0, 3.0, 4.0, 5.0));
}

#[test]
fn multiply_add_goes_through_acc() {
    let mut vu = Vu::new(0);
    vu.vf[1] = v4(1.0, 2.0, 3.0, 4.0);
    vu.vf[2] = v4(2.0, 2.0, 2.0, 2.0);
    vu.vf[3] = v4(10.0, 10.0, 10.0, 10.0);
    one_upper(&mut vu, mula(XYZW, 1, 2)); // ACC = vf1 * vf2
    assert_eq!(vu.acc, v4(2.0, 4.0, 6.0, 8.0));
    one_upper(&mut vu, madd(XYZW, 4, 1, 3)); // vf4 = ACC + vf1 * vf3
    assert_eq!(vu.vf[4], v4(12.0, 24.0, 36.0, 48.0));
    one_upper(&mut vu, msub(XYZW, 4, 1, 3)); // vf4 = ACC - vf1 * vf3
    assert_eq!(vu.vf[4], v4(-8.0, -16.0, -24.0, -32.0));
    one_upper(&mut vu, maddabc(0, XYZW, 1, 3)); // ACC += vf1 * vf3.x
    assert_eq!(vu.acc, v4(12.0, 24.0, 36.0, 48.0));
}

#[test]
fn mac_and_status_flags() {
    let mut vu = Vu::new(0);
    vu.vf[1] = v4(1.0, -2.0, 3.0, 0.0);
    vu.vf[2] = v4(-1.0, 1.0, 1.0, 0.0);
    // x: 0 (Z), y: -1 (S), z: 4, w: not written (its flags stay 0)
    one_upper(&mut vu, add(XYZ, 3, 1, 2));
    assert_eq!(vu.mac, 0b1000 | (0b0100 << 4), "Zx and Sy");
    assert_eq!(vu.status & 0x3F, 0b11, "status: Z and S");
    assert_eq!(vu.status & 0xFC0, 0b11 << 6, "and their sticky copies");
    // a clean answer clears Z and S again, but the sticky bits stay
    one_upper(&mut vu, add(X, 3, 1, 1));
    assert_eq!(vu.mac, 0);
    assert_eq!(vu.status, 0b11 << 6);
    // overflow: O for that field, the biggest float
    vu.vf[4] = [0x7F80_0000, 0, 0, 0];
    one_upper(&mut vu, mul(X, 5, 4, 4));
    assert_eq!(vu.vf[5][0], MAX);
    assert_eq!(vu.mac, 0b1000 << 12);
    assert_eq!(vu.status & 0xF, 0b1000);
    assert_ne!(vu.status & (1 << 9), 0, "OS");
    // underflow: U and Z
    vu.vf[6] = [0x0080_0000, 0, 0, 0];
    vu.vf[7] = [fl(0.25), 0, 0, 0];
    one_upper(&mut vu, mul(X, 5, 6, 7));
    assert_eq!(vu.mac, (0b1000 << 8) | 0b1000);
}

#[test]
fn madd_product_overflow_only_reaches_the_sticky_bits() {
    let mut vu = Vu::new(0);
    vu.vf[1] = [0x7F80_0000, 0, 0, 0];
    vu.vf[2] = [fl(4.0), 0, 0, 0];
    vu.acc = [SIGN | MAX, 0, 0, 0];
    // ACC + 2^130 -> the product is clamped to MAX (overflow), then -MAX + MAX = 0
    one_upper(&mut vu, madd(X, 3, 1, 2));
    assert_eq!(vu.vf[3][0], 0);
    assert_eq!(vu.mac, 0b1000, "only Zx: the addition's flags");
    assert_ne!(vu.status & (1 << 9), 0, "but OS is set");
    assert_eq!(vu.status & 0b1000, 0, "and O isn't");
}

#[test]
fn max_mini_abs_ftoi_itof_leave_the_flags_alone() {
    let mut vu = Vu::new(0);
    vu.vf[1] = v4(-5.0, 2.0, -0.5, 0.0);
    vu.vf[2] = v4(-6.0, 3.0, 0.25, -0.0);
    vu.mac = 0x1234;
    one_upper(&mut vu, max(XYZW, 3, 1, 2));
    assert_eq!(vu.vf[3], v4(-5.0, 3.0, 0.25, 0.0));
    one_upper(&mut vu, mini(XYZW, 3, 1, 2));
    assert_eq!(vu.vf[3], v4(-6.0, 2.0, -0.5, -0.0));
    // MAX copes with exponent 255 and passes denormals straight through
    vu.vf[4] = [0x7F80_0001, 0x0000_0005, 0, 0];
    one_upper(&mut vu, max(X | Y, 5, 4, 0));
    assert_eq!(&vu.vf[5][..2], &[0x7F80_0001, 0x0000_0005]);
    one_upper(&mut vu, abs(XYZW, 6, 1));
    assert_eq!(vu.vf[6], v4(5.0, 2.0, 0.5, 0.0));
    one_upper(&mut vu, ftoi(1, XYZW, 7, 1)); // FTOI4
    assert_eq!(vu.vf[7], [(-80i32) as u32, 32, (-8i32) as u32, 0]);
    one_upper(&mut vu, itof(1, XYZW, 8, 7)); // ITOF4 back
    assert_eq!(vu.vf[8], v4(-5.0, 2.0, -0.5, 0.0));
    assert_eq!(vu.mac, 0x1234);
}

#[test]
fn opmula_and_opmsub_make_a_cross_product() {
    let mut vu = Vu::new(0);
    vu.vf[1] = v4(1.0, 2.0, 3.0, 9.0);
    vu.vf[2] = v4(4.0, 5.0, 6.0, 9.0);
    vu.vf[3] = v4(0.0, 0.0, 0.0, 7.0);
    // the usual pair: OPMULA ACC, a, b; OPMSUB c, b, a  =>  c = a x b
    one_upper(&mut vu, opmula(1, 2));
    one_upper(&mut vu, opmsub(3, 2, 1));
    assert_eq!(vu.vf[3], v4(-3.0, 6.0, -3.0, 7.0), "(1,2,3) x (4,5,6); w untouched");
}

#[test]
fn clip_judges_against_w_and_keeps_four_answers() {
    let mut vu = Vu::new(0);
    vu.vf[1] = v4(2.0, -2.0, 0.5, 0.0);
    vu.vf[2] = v4(0.0, 0.0, 0.0, -1.0); // |w| = 1
    one_upper(&mut vu, clip(1, 2));
    assert_eq!(vu.clip, 0b00_10_01, "+x and -y");
    vu.vf[1] = v4(0.0, 0.0, -3.0, 0.0);
    one_upper(&mut vu, clip(1, 2));
    assert_eq!(vu.clip, (0b00_10_01 << 6) | 0b10_00_00, "older answers move up 6 bits");
    for _ in 0..3 { one_upper(&mut vu, clip(1, 2)); }
    assert_eq!(vu.clip, (0b10_00_00 * 0b1_000001_000001_000001) & 0xFF_FFFF, "only 24 bits are kept");
}

// ---- lower instructions ------------------------------------------------------------------

#[test]
fn integer_maths_is_16_bits() {
    let mut vu = vu_with(0, &[
        (NOPU, iaddiu(1, 0, 0x7FFF)),
        (NOPU, iaddi(2, 1, 1)),        // 0x8000
        (NOPU, iadd(3, 2, 2)),         // 0x10000 -> 0
        (NOPU, isub(4, 0, 1)),         // -0x7FFF
        (NOPU, iaddi(5, 0, -3)),
        (NOPU, iand(6, 1, 5)),
        (NOPU, ior(7, 3, 5)),
        (NOPU, isubiu(8, 0, 1)),
        (NOPU, iaddiu(0, 1, 5)),       // VI00 stays 0
    ]);
    run(&mut vu);
    assert_eq!(&vu.vi[..9], &[0, 0x7FFF, 0x8000, 0, 0x8001, 0xFFFD, 0x7FFD, 0xFFFD, 0xFFFF]);
}

#[test]
fn loads_and_stores() {
    let mut vu = vu_with(0, &[
        (NOPU, iaddiu(1, 0, 4)),
        (NOPU, lq(XYZW, 1, 1, -2)),     // vf1 = mem[2]
        (NOPU, sq(X | W, 2, 1, 1)),     // mem[5].xw = vf2
        (NOPU, ilw(Y, 2, 1, -2)),       // vi2 = mem[2].y
        (NOPU, isw(Z | W, 1, 1, 2)),    // mem[6].zw = vi1
        (NOPU, lqi(XYZW, 3, 1)),        // vf3 = mem[4], vi1 = 5
        (NOPU, sqi(XYZW, 2, 1)),        // mem[5] = vf2, vi1 = 6
        (NOPU, lqd(XYZW, 4, 1)),        // vi1 = 5, vf4 = mem[5]
        (NOPU, sqd(Y, 2, 1)),           // vi1 = 4, mem[4].y = vf2.y
        (NOPU, ilwr(X, 3, 1)),          // vi3 = mem[4].x
        (NOPU, iswr(XYZW, 1, 0)),       // mem[0] = vi1
    ]);
    vu.data[32..48].copy_from_slice(&[1, 0, 0, 0, 0x34, 0x12, 0, 0, 3, 0, 0, 0, 4, 0, 0, 0]);
    vu.data[64..80].copy_from_slice(&[9; 16]);
    vu.vf[2] = [0xA, 0xB, 0xC, 0xD];
    run(&mut vu);
    assert_eq!(vu.vf[1], [1, 0x1234, 3, 4]);
    assert_eq!(vu.vi[2], 0x1234);
    assert_eq!(vu.load(6, &None), [0, 0, 4, 4]);
    assert_eq!(vu.vf[3], [0x0909_0909; 4]);
    assert_eq!(vu.load(5, &None), [0xA, 0xB, 0xC, 0xD]);
    assert_eq!(vu.vf[4], [0xA, 0xB, 0xC, 0xD]);
    assert_eq!(vu.load(4, &None), [0x0909_0909, 0xB, 0x0909_0909, 0x0909_0909]);
    assert_eq!(vu.vi[3], 0x0909);
    assert_eq!(vu.vi[1], 4);
    assert_eq!(vu.load(0, &None), [4; 4]);
}

#[test]
fn data_memory_wraps_and_vu0_sees_vu1s_registers() {
    let mut vu0 = Vu::new(0);
    let mut vu1 = Vu::new(1);
    vu0.store(0x100, 0xF, [1, 2, 3, 4], &mut None);
    assert_eq!(vu0.load(0, &None), [1, 2, 3, 4], "VU0's 4 KB repeats");
    vu1.store(0x400, 0xF, [5, 6, 7, 8], &mut None);
    assert_eq!(vu1.load(0, &None), [5, 6, 7, 8], "VU1's 16 KB repeats");
    vu1.vf[3] = [9, 9, 9, 9];
    vu1.vi[2] = 0x55;
    vu1.q = fl(2.0);
    vu1.pc = 0x80;
    let mut peer = Some(&mut vu1);
    assert_eq!(vu0.load(0x403, &peer), [9, 9, 9, 9], "VU1's VF03 at 0x4030");
    assert_eq!(vu0.load(0x422, &peer), [0x55, 0, 0, 0], "VI02 at 0x4220");
    assert_eq!(vu0.load(0x436, &peer)[0], fl(2.0), "Q at 0x4360");
    assert_eq!(vu0.load(0x43A, &peer)[0], 0x10, "TPC at 0x43A0");
    vu0.store(0x405, (X | Y) as u8, [1, 2, 3, 4], &mut peer);
    vu0.store(0x427, X as u8, [0x77, 0, 0, 0], &mut peer);
    assert_eq!(vu1.vf[5], [1, 2, 0, 0]);
    assert_eq!(vu1.vi[7], 0x77);
}

#[test]
fn moves_between_float_and_integer_registers() {
    let mut vu = vu_with(0, &[
        (NOPU, move_(X | Z, 2, 1)),
        (NOPU, mr32(XYZW, 3, 1)),
        (NOPU, mtir(1, 1, 1)),          // vi1 = low 16 bits of vf1.y
        (NOPU, iaddi(2, 0, -2)),
        (NOPU, mfir(Y | W, 4, 2)),      // vf4.yw = -2, sign-extended
    ]);
    vu.vf[1] = [1, 0x0001_8001, 3, 4];
    run(&mut vu);
    assert_eq!(vu.vf[2], [1, 0, 3, 0]);
    assert_eq!(vu.vf[3], [0x0001_8001, 3, 4, 1], "MR32: yzwx");
    assert_eq!(vu.vi[1], 0x8001);
    assert_eq!(vu.vf[4], [0, 0xFFFF_FFFE, 0, 0xFFFF_FFFE]);
}

#[test]
fn divide_and_square_root_into_q() {
    let mut vu = vu_with(0, &[
        (NOPU, div(1, 0, 1, 1)),        // Q = vf1.x / vf1.y
        (NOPU, waitq()),
        (mulq(X, 2, 0) | (W << 21), NOPL), // vf2.w = 1.0 * Q
        (NOPU, sqrt(1, 2)),             // Q = sqrt(vf1.z)
        (NOPU, waitq()),
        (mulq(W, 3, 0), NOPL),
        (NOPU, rsqrt(1, 0, 1, 2)),      // Q = vf1.x / sqrt(vf1.z)
        (NOPU, waitq()),
        (mulq(W, 4, 0), NOPL),
        (NOPU, div(1, 0, 0, 0)),        // vf1.x / 0
        (NOPU, waitq()),
    ]);
    vu.vf[1] = v4(6.0, 4.0, 9.0, 0.0);
    run(&mut vu);
    assert_eq!(vu.vf[2][3], fl(1.5));
    assert_eq!(vu.vf[3][3], fl(3.0));
    assert_eq!(vu.vf[4][3], fl(2.0));
    assert_eq!(vu.q, MAX);
    assert_eq!(vu.status & 0x30, 0x20, "D");
    assert_ne!(vu.status & (1 << 11), 0, "DS sticks");
}

#[test]
fn random_numbers() {
    let mut vu = vu_with(0, &[
        (NOPU, rinit(1, 0)),            // R = 1.something from vf1.x's fraction
        (NOPU, rget(X, 2)),
        (NOPU, rnext(Y, 2)),
        (NOPU, rxor(1, 1)),
        (NOPU, rget(Z, 2)),
    ]);
    vu.vf[1] = [0xC000_0001, 0x0000_0011, 0, 0];
    run(&mut vu);
    assert_eq!(vu.vf[2][0], 0x3F80_0001, "RINIT keeps only the 23 fraction bits");
    // one step of x^23 + x^5 + 1: shift left, feed in bit 22 ^ bit 4
    assert_eq!(vu.vf[2][1], 0x3F80_0002);
    assert_eq!(ops::next_random(0x3F80_0010), 0x3F80_0021);
    assert_eq!(ops::next_random(0x3FC0_0000), 0x3F80_0001, "bit 22 goes round to bit 0");
    assert_eq!(vu.vf[2][2], 0x3F80_0013, "RXOR");
    // it's a maximal-length sequence: no repeat for a long while, always 1 <= r < 2
    let mut r = 0x3F80_0001;
    for _ in 0..100_000 {
        r = ops::next_random(r);
        assert_eq!(r & 0xFF80_0000, 0x3F80_0000);
        assert_ne!(r, 0x3F80_0001);
    }
}

#[test]
fn flag_instructions() {
    let mut vu = vu_with(0, &[
        (NOPU, fcset(0x00_0041)),
        (NOPU, NOPL), (NOPU, NOPL), (NOPU, NOPL),
        (NOPU, fceq(0x00_0041)),        // vi1 = 1
        (NOPU, iadd(2, 1, 0)),
        (NOPU, fcand(0x00_0100)),       // vi1 = 0
        (NOPU, iadd(3, 1, 0)),
        (NOPU, fcor(0xFF_FFBE)),        // 0x41 | 0xFFFFBE = 0xFFFFFF: vi1 = 1
        (NOPU, fcget(4)),
        (sub(X | Y, 5, 0, 1), NOPL),    // x: -1 (S), y: 0 (Z)
        (NOPU, NOPL), (NOPU, NOPL), (NOPU, NOPL),
        (NOPU, iaddiu(6, 0, 0xFFFF & 0x7FFF)),
        (NOPU, fm_op(0x1A, 7, 6)),      // FMAND: vi7 = MAC & vi6
        (NOPU, fs_op(0x16, 8, 0xFFF)),  // FSAND: vi8 = status
        (NOPU, fs_op(0x14, 9, 0x0C3)),  // FSEQ: Z S + ZS SS? -> 1
        (NOPU, fs_op(0x15, 0, 0)),      // FSSET 0: clear the sticky bits
        (NOPU, NOPL), (NOPU, NOPL), (NOPU, NOPL),
        (NOPU, fs_op(0x17, 10, 0x800)), // FSOR
        (NOPU, fm_op(0x18, 11, 7)),     // FMEQ
    ]);
    vu.vf[1] = v4(1.0, 0.0, 0.0, 0.0);
    run(&mut vu);
    assert_eq!((vu.vi[2], vu.vi[3], vu.vi[1]), (1, 0, 1));
    assert_eq!(vu.vi[4], 0x041, "FCGET: the low 12 bits");
    assert_eq!(vu.vi[7], (0b1000 << 4) | 0b0100, "Sx and Zy");
    assert_eq!(vu.vi[8], 0x0C3);
    assert_eq!(vu.vi[9], 1);
    assert_eq!(vu.vi[10], 0x803, "FSOR after FSSET cleared the sticky bits");
    assert_eq!(vu.vi[11], 1);
}

#[test]
fn branches_and_their_delay_slots() {
    let mut vu = vu_with(0, &[
        (NOPU, iaddi(1, 0, 3)),          // 0
        (NOPU, NOPL),                    // 1
        (NOPU, b(2)),                    // 2: to 5
        (NOPU, iaddi(2, 2, 1)),          // 3: delay slot, runs
        (NOPU, iaddi(3, 3, 1)),          // 4: skipped
        (NOPU, bal(15, 4)),              // 5: to 10, vi15 = 7
        (NOPU, NOPL),                    // 6
        (NOPU, iaddi(3, 3, 1)),          // 7: (JR lands here)
        (NOPU, b(7)),                    // 8: to 16, the end
        (NOPU, NOPL),                    // 9
        (NOPU, iaddi(1, 1, -1)),         // 10: loop: vi1 -= 1
        (NOPU, NOPL),                    // 11
        (NOPU, ibne(0, 1, -3)),          // 12: back to 10 while vi1 != 0
        (NOPU, iaddi(4, 4, 1)),          // 13: delay slot (runs every time round)
        (NOPU, jr(15)),                  // 14: to 7 * 8 = pair 7
        (NOPU, iaddi(5, 5, 1)),          // 15: delay slot
    ]);
    run(&mut vu);
    assert_eq!(vu.vi[2], 1, "delay slot ran");
    assert_eq!(vu.vi[15], 7, "BAL linked to the pair after its delay slot");
    assert_eq!(vu.vi[1], 0);
    assert_eq!(vu.vi[4], 3, "the loop ran three times");
    assert_eq!(vu.vi[5], 1);
    assert_eq!(vu.vi[3], 1, "pair 7 ran once, after JR");
}

#[test]
fn jalr_and_signed_branches() {
    let mut vu = vu_with(0, &[
        (NOPU, iaddiu(1, 0, 4)),         // 0
        (NOPU, isubiu(2, 0, 1)),         // 1: vi2 = -1
        (NOPU, NOPL),                    // 2
        (NOPU, jalr(14, 1)),             // 3: to 4, vi14 = 5
        (NOPU, NOPL),                    // 4 (delay slot, and the target)
        (NOPU, ibltz(2, 1)),             // 5: taken, to 7
        (NOPU, NOPL),                    // 6
        (NOPU, ibgez(2, 1)),             // 7: not taken
        (NOPU, NOPL),                    // 8
        (NOPU, iaddi(3, 0, 1)),          // 9: runs
        (NOPU, ibeq(0, 0, 2)),           // 10: taken, to 13
        (NOPU, NOPL),
        (NOPU, iaddi(4, 0, 1)),          // 12: skipped
        (NOPU, NOPL),
    ]);
    run(&mut vu);
    assert_eq!(vu.vi[14], 5);
    assert_eq!((vu.vi[3], vu.vi[4]), (1, 0));
}

#[test]
fn vu1_efu_into_p() {
    let mut vu = vu_with(1, &[
        (NOPU, efu(0x70, 1, 0)),         // ESADD
        (NOPU, waitp()),
        (NOPU, mfp(X, 2)),
        (NOPU, efu(0x76, 1, 0)),         // ESUM
        (NOPU, waitp()),
        (NOPU, mfp(Y, 2)),
        (NOPU, efu(0x7A, 1, 3)),         // ERCPR of vf1.w
        (NOPU, waitp()),
        (NOPU, mfp(Z, 2)),
        (NOPU, efu(0x72, 1, 0)),         // ELENG
        (NOPU, waitp()),
        (NOPU, mfp(W, 2)),
    ]);
    vu.vf[1] = v4(2.0, 3.0, 6.0, 4.0);
    run(&mut vu);
    assert_eq!(vu.vf[2], v4(49.0, 15.0, 0.25, 7.0));
}

#[test]
fn efu_series_match_the_real_functions_closely() {
    let close = |bits: u32, want: f64| (float::value(bits) - want).abs() < 2e-6;
    for x in [0.0f32, 0.3, std::f32::consts::FRAC_PI_6, 1.0, -1.2, 1.5] {
        assert!(close(float::esin(fl(x)), (x as f64).sin()), "ESIN({x}) = {}", f32::from_bits(float::esin(fl(x))));
    }
    for x in [0.0f32, 0.25, 0.5, 1.0] {
        assert!(close(float::eatan(fl(x)), (x as f64).atan()), "EATAN({x})");
    }
    for x in [0.0f32, 0.5, 1.0] {
        assert!(close(float::eexp(fl(x)), (-x as f64).exp()), "EEXP({x}) = {}", f32::from_bits(float::eexp(fl(x))));
    }
    assert_eq!(float::esin(0), 0);
    assert_eq!(float::eexp(0), fl(1.0));
}

#[test]
fn xtop_xitop_xgkick() {
    let mut vu = vu_with(1, &[(NOPU, xtop(1)), (NOPU, xitop(2)), (NOPU, iaddiu(3, 0, 0x30)), (NOPU, xgkick(3))]);
    vu.top = 0x1234;
    vu.itop = 0x56;
    run(&mut vu);
    assert_eq!((vu.vi[1], vu.vi[2]), (0x234, 0x56), "TOP is 10 bits");
    assert_eq!(vu.gif_kicks, vec![0x30]);
}

// ---- the pipeline ------------------------------------------------------------------------

#[test]
fn independent_pairs_take_one_cycle_each() {
    let mut vu = vu_with(0, &[
        (add(XYZW, 1, 0, 0), iaddi(1, 0, 1)),
        (add(XYZW, 2, 0, 0), iaddi(2, 1, 1)), // integer results are ready at once
        (add(XYZW, 3, 0, 0), iaddi(3, 2, 1)),
    ]);
    // 3 pairs + the E pair + its delay slot
    assert_eq!(run(&mut vu), 5);
    assert_eq!(vu.stalls, 0);
    assert_eq!(vu.vi[3], 3);
}

#[test]
fn using_an_answer_straight_away_waits_three_cycles() {
    let mut vu = vu_with(0, &[
        (addbc(3, XYZW, 1, 0, 0), NOPL),  // vf1 = (1, 1, 1, 2)
        (add(XYZW, 2, 1, 1), NOPL),       // needs vf1: waits until it's out (3 cycles)
    ]);
    assert_eq!(run(&mut vu), 4 + 3);
    assert_eq!(vu.stalls, 3);
    assert_eq!(vu.vf[2], v4(2.0, 2.0, 2.0, 4.0));
}

#[test]
fn stalls_are_per_field() {
    let mut vu = vu_with(0, &[
        (addbc(3, X, 1, 0, 0), NOPL),     // writes vf1.x only
        (add(Y, 2, 1, 1), NOPL),          // reads vf1.y: no wait
        (NOPU, NOPL),
        (add(X, 3, 1, 1), NOPL),          // reads vf1.x: waits one more cycle
        (addbc(3, X, 0, 0, 0), NOPL),     // VF00 is never waited for
    ]);
    assert_eq!(run(&mut vu), 7 + 1);
    assert_eq!(vu.stalls, 1);
}

#[test]
fn an_answer_four_pairs_later_is_free() {
    let mut vu = vu_with(0, &[
        (addbc(3, XYZW, 1, 0, 0), NOPL),
        (NOPU, NOPL), (NOPU, NOPL), (NOPU, NOPL),
        (add(XYZW, 2, 1, 1), NOPL),
    ]);
    assert_eq!(run(&mut vu), 7);
    assert_eq!(vu.stalls, 0);
}

#[test]
fn loads_take_four_cycles_too() {
    let mut vu = vu_with(0, &[(NOPU, lq(XYZW, 1, 0, 0)), (add(XYZW, 2, 1, 1), NOPL)]);
    vu.data[..4].copy_from_slice(&fl(1.5).to_le_bytes());
    assert_eq!(run(&mut vu), 4 + 3);
    assert_eq!(vu.vf[2][0], fl(3.0));
}

#[test]
fn acc_is_passed_straight_on() {
    let mut vu = vu_with(0, &[
        (mula(XYZW, 1, 1), NOPL),
        (maddabc(0, XYZW, 1, 1), NOPL),
        (madd(XYZW, 2, 1, 1), NOPL),
    ]);
    vu.vf[1] = v4(1.0, 2.0, 3.0, 4.0);
    assert_eq!(run(&mut vu), 5, "MULA, MADDA, MADD back to back: no waiting");
    assert_eq!(vu.vf[2], v4(3.0, 10.0, 21.0, 36.0));
}

#[test]
fn flags_show_up_four_cycles_later() {
    let mut vu = vu_with(0, &[
        (sub(X, 1, 0, 0), iaddiu(5, 0, 0xFFFF & 0x7FFF)), // x: 0 -> Zx
        (NOPU, fm_op(0x1A, 1, 5)),        // 1 cycle later: still the old MAC
        (NOPU, fm_op(0x1A, 2, 5)),
        (NOPU, fm_op(0x1A, 3, 5)),
        (NOPU, fm_op(0x1A, 4, 5)),        // 4 cycles later: the new one
    ]);
    vu.mac = 0x0F00;
    run(&mut vu);
    assert_eq!((vu.vi[1], vu.vi[2], vu.vi[3]), (0x0F00, 0x0F00, 0x0F00));
    assert_eq!(vu.vi[4], 0b1000);
}

#[test]
fn q_keeps_its_old_value_until_the_divide_is_done() {
    let mut vu = vu_with(0, &[
        (NOPU, div(1, 0, 1, 1)),          // 6 / 3 = 2, 7 cycles
        (mulq(X, 2, 1), NOPL),            // reads Q at once: the old value (0.5)
        (NOPU, NOPL), (NOPU, NOPL), (NOPU, NOPL), (NOPU, NOPL),
        (mulq(Y, 2, 1), NOPL),            // 6 cycles after the DIV: still old
        (mulq(Z, 2, 1), NOPL),            // 7 cycles after: the new one
    ]);
    vu.vf[1] = v4(6.0, 3.0, 1.0, 0.0);
    vu.q = fl(0.5);
    assert_eq!(run(&mut vu), 10);
    assert_eq!(vu.stalls, 0, "reading Q never waits");
    assert_eq!(&vu.vf[2][..3], &[fl(3.0), fl(1.5), fl(2.0)]);
}

#[test]
fn waitq_and_a_second_divide_wait_for_the_first() {
    // DIV, WAITQ: WAITQ waits until cycle 7
    let mut vu = vu_with(0, &[(NOPU, div(1, 0, 1, 1)), (NOPU, waitq())]);
    vu.vf[1] = v4(6.0, 3.0, 0.0, 0.0);
    assert_eq!(run(&mut vu), 4 + 6);
    assert_eq!(vu.stalls, 6);
    // RSQRT takes 13; a DIV right after it waits for it
    let mut vu = vu_with(0, &[(NOPU, rsqrt(1, 0, 1, 1)), (NOPU, div(1, 0, 1, 1)), (NOPU, waitq())]);
    vu.vf[1] = v4(6.0, 4.0, 0.0, 0.0);
    assert_eq!(run(&mut vu), 5 + 12 + 6);
    assert_eq!(vu.q, fl(1.5));
}

#[test]
fn integer_loads_make_the_next_user_wait() {
    let mut vu = vu_with(0, &[(NOPU, ilw(X, 1, 0, 0)), (NOPU, iadd(2, 1, 1))]);
    vu.data[..4].copy_from_slice(&21u32.to_le_bytes());
    assert_eq!(run(&mut vu), 4 + 3);
    assert_eq!(vu.vi[2], 42);
}

#[test]
fn a_branch_sees_a_register_changed_just_before_it() {
    // GTA III's clipping code tests FCAND's answer with the very next branch
    let mut vu = vu_with(0, &[
        (NOPU, iaddi(1, 0, 5)),           // 0
        (NOPU, fcand(0xFF_FFFF)),         // 1: no clip flags: vi1 = 0...
        (NOPU, ibeq(0, 1, 2)),            // 2: ...and the branch sees 0: taken, to 5
        (NOPU, NOPL),                     // 3
        (NOPU, iaddi(2, 0, 1)),           // 4: skipped
        (NOPU, iaddi(1, 0, 1)),           // 5: vi1 = 1
        (NOPU, ibne(0, 1, 2)),            // 6: taken, to 9
        (NOPU, NOPL),                     // 7
        (NOPU, iaddi(3, 0, 1)),           // 8: skipped
        (NOPU, NOPL),                     // 9
    ]);
    run(&mut vu);
    assert_eq!((vu.vi[2], vu.vi[3]), (0, 0));
}

#[test]
fn upper_beats_lower_writing_the_same_register() {
    let mut vu = vu_with(0, &[(addbc(3, X, 1, 0, 0), move_(Y | Z, 1, 2))]);
    vu.vf[1] = v4(0.0, 0.0, 0.0, 9.0);
    vu.vf[2] = v4(5.0, 5.0, 5.0, 5.0);
    run(&mut vu);
    assert_eq!(vu.vf[1], v4(1.0, 0.0, 0.0, 9.0), "MOVE's fields are thrown away too");
}

#[test]
fn the_i_bit_loads_i_for_the_next_pair() {
    let mut vu = vu_with(0, &[
        (addi(X, 1, 0) | IBIT, fl(2.0)),  // this pair's ADDi still sees the old I
        (addi(Y, 1, 0), NOPL),            // the next one sees 2.0
    ]);
    vu.i = fl(7.0);
    run(&mut vu);
    assert_eq!(&vu.vf[1][..2], &[fl(7.0), fl(2.0)]);
    assert_eq!(vu.i, fl(2.0));
}

#[test]
fn the_e_bit_ends_after_its_delay_slot() {
    let mut vu = Vu::new(0);
    load(&mut vu, 0, &[(NOPU | EBIT, iaddi(1, 0, 1)), (NOPU, iaddi(2, 0, 1)), (NOPU, iaddi(3, 0, 1))]);
    assert_eq!(run(&mut vu), 2);
    assert_eq!(&vu.vi[1..4], &[1, 1, 0]);
    assert_eq!(vu.tpc(), 2, "TPC points after the delay slot");
    // answers still in the pipeline at the end land anyway
    let mut vu = Vu::new(0);
    load(&mut vu, 0, &[(addbc(3, XYZW, 1, 0, 0) | EBIT, NOPL), (NOPU, NOPL)]);
    run(&mut vu);
    assert_eq!(vu.vf[1], v4(1.0, 1.0, 1.0, 2.0));
}

#[test]
fn d_and_t_bits_stop_only_when_switched_on() {
    let prog = [(NOPU | DBIT, iaddi(1, 0, 1)), (NOPU, iaddi(2, 0, 1))];
    let mut vu = vu_with(0, &prog);
    run(&mut vu);
    assert_eq!(vu.vi[2], 1, "DE off: the D bit does nothing");
    let mut vu = vu_with(0, &prog);
    vu.d_enable = true;
    run(&mut vu);
    assert_eq!((vu.vi[1], vu.vi[2]), (1, 0));
    assert!(vu.d_stopped && vu.interrupt);
    assert_eq!(vu.tpc(), 1);
    // a T bit on a branch: the delay slot runs, then it stops at the target
    let mut vu = vu_with(0, &[(NOPU | TBIT, b(2)), (NOPU, iaddi(1, 0, 1)), (NOPU, iaddi(2, 0, 1)), (NOPU, NOPL)]);
    vu.t_enable = true;
    run(&mut vu);
    assert_eq!((vu.vi[1], vu.vi[2]), (1, 0));
    assert!(vu.t_stopped);
    assert_eq!(vu.tpc(), 3, "stopped at the branch target");
}

#[test]
fn the_m_bit_is_noticed() {
    let mut vu = vu_with(0, &[(NOPU, NOPL), (NOPU | MBIT, NOPL), (NOPU, NOPL)]);
    vu.start(0);
    vu.tick(&mut None);
    assert!(!vu.m_passed);
    vu.tick(&mut None);
    assert!(vu.m_passed);
}

#[test]
fn control_registers_and_fbrst() {
    let (mut vu0, mut vu1) = (Vu::new(0), Vu::new(1));
    ctrl_write(&mut vu0, &mut vu1, 5, 0x1_2345);
    assert_eq!(ctrl_read(&vu0, &vu1, 5), 0x2345, "VI registers are 16 bits");
    ctrl_write(&mut vu0, &mut vu1, 16, 0xFFF);
    assert_eq!(ctrl_read(&vu0, &vu1, 16), 0xFC0, "only the sticky status bits can be written");
    ctrl_write(&mut vu0, &mut vu1, 20, 0xFFFF_FFFF);
    assert_eq!(vu0.r, 0x3FFF_FFFF, "R is always 1.something");
    assert_eq!(ctrl_read(&vu0, &vu1, 20), 0x7F_FFFF, "CFC2 reads only its fraction (a real PS2 does)");
    ctrl_write(&mut vu0, &mut vu1, 27, 0x40);
    assert_eq!(ctrl_read(&vu0, &vu1, 27), 0x40);
    // CMSAR1 starts VU1
    load(&mut vu1, 0x100, &[(NOPU | EBIT, NOPL), (NOPU, NOPL)]);
    ctrl_write(&mut vu0, &mut vu1, 31, 0x20);
    assert!(vu1.running);
    assert_eq!(ctrl_read(&vu0, &vu1, 29) & 0x100, 0x100, "VPU-STAT: VU1 busy");
    vu1.run(10, &mut None);
    assert_eq!(ctrl_read(&vu0, &vu1, 29), 0);
    // FBRST: reset VU0 (registers back to power-on), switch VU1's D bit on
    vu0.vf[3] = [1; 4];
    ctrl_write(&mut vu0, &mut vu1, 28, 0x0402);
    assert_eq!(vu0.vf[3], [0; 4]);
    assert_eq!(vu0.vi[5], 0);
    assert!(vu1.d_enable && !vu0.d_enable);
    assert_eq!(ctrl_read(&vu0, &vu1, 28), 0, "FBRST reads 0 on a real PS2");
}

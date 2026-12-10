//! The block runner against `step`, and the harness against deliberate differences.

use super::*;

fn i_op(op: u32, rs: u32, rt: u32, imm: i32) -> u32 { (op << 26) | (rs << 21) | (rt << 16) | (imm as u32 & 0xFFFF) }
fn r_op(funct: u32, rs: u32, rt: u32, rd: u32, sa: u32) -> u32 { (rs << 21) | (rt << 16) | (rd << 11) | (sa << 6) | funct }
fn addiu(rt: u32, rs: u32, imm: i32) -> u32 { i_op(0x09, rs, rt, imm) }
fn sltiu(rt: u32, rs: u32, imm: i32) -> u32 { i_op(0x0B, rs, rt, imm) }
fn andi(rt: u32, rs: u32, imm: i32) -> u32 { i_op(0x0C, rs, rt, imm) }
fn ori(rt: u32, rs: u32, imm: i32) -> u32 { i_op(0x0D, rs, rt, imm) }
fn lui(rt: u32, imm: i32) -> u32 { i_op(0x0F, 0, rt, imm) }
fn beq(rs: u32, rt: u32, off: i32) -> u32 { i_op(0x04, rs, rt, off) }
fn bne(rs: u32, rt: u32, off: i32) -> u32 { i_op(0x05, rs, rt, off) }
fn lw(rt: u32, base: u32, off: i32) -> u32 { i_op(0x23, base, rt, off) }
fn sw(rt: u32, base: u32, off: i32) -> u32 { i_op(0x2B, base, rt, off) }
fn sll(rd: u32, rt: u32, sa: u32) -> u32 { r_op(0x00, 0, rt, rd, sa) }
fn addu(rd: u32, rs: u32, rt: u32) -> u32 { r_op(0x21, rs, rt, rd, 0) }
fn j(target: u32) -> u32 { (0x02 << 26) | ((target >> 2) & 0x03FF_FFFF) }
fn mfc0(rt: u32, rd: u32) -> u32 { (0x10 << 26) | (rt << 16) | (rd << 11) }
fn mtc0(rt: u32, rd: u32) -> u32 { (0x10 << 26) | (4 << 21) | (rt << 16) | (rd << 11) }
const ERET: u32 = 0x4200_0018;
const NOP: u32 = 0;

/// A ROM where the EE sets timer 0 to interrupt every few hundred of its clocks (not always at
/// the IOP's turn), and then loops reading the timer's count and writing it round a 4 KB
/// stretch of RAM (counting the interrupts in s2), while the IOP counts in a loop of its own.
fn machine() -> Ps2 {
    let mut rom = vec![0u8; 4 << 20];
    let mut put = |at: usize, code: &[u32]| {
        for (i, w) in code.iter().enumerate() { rom[at + 4 * i..at + 4 * i + 4].copy_from_slice(&w.to_le_bytes()); }
    };
    let (t0, t1, t2, t3, t5, t6, t7, a0, a1, v0, s0, s1, s2, k0, k1) = (8, 9, 10, 11, 13, 14, 15, 4, 5, 2, 16, 17, 18, 26, 27);
    put(0, &[
        mfc0(t0, 15), sltiu(t1, t0, 0x59), bne(t1, 0, 23), NOP,           // the IOP goes to 0x68
        lui(s0, 0xA000), lui(s1, 0xB000),
        ori(t2, 0, 0x101), sw(t2, s1, 0x20),                               // T0_COMP
        ori(t2, 0, 0x1C0), sw(t2, s1, 0x10),                               // T0_MODE: ZRET, CUE, CMPE
        lui(t7, 0xB001), ori(t2, 0, 0x200), sw(t2, t7, -0xFF0),            // INTC_MASK: timer 0
        lui(t2, 0x0041), ori(t2, t2, 0x0401), mtc0(t2, 12),                // Status: BEV, EIE, IM2, IE
        addiu(a0, 0, 0),
        // 0x44
        addiu(a0, a0, 1), lw(t3, s1, 0), sll(t5, a0, 2), andi(t5, t5, 0xFFC), addu(t6, s0, t5),
        sw(t3, t6, 0x1000), addu(a1, a1, t3), j(0xBFC0_0044), NOP,
        // 0x68: the IOP
        addiu(v0, v0, 1), beq(0, 0, -2), NOP,
    ]);
    // the interrupt: clear it in INTC_STAT and T0_MODE, and count it
    // (the R5900's interrupt vector, with Status.BEV)
    put(0x400, &[
        lui(k0, 0xB001), ori(k1, 0, 0x200), sw(k1, k0, -0x1000),
        lui(k0, 0xB000), ori(k1, 0, 0x5C0), sw(k1, k0, 0x10),
        addiu(s2, s2, 1), ERET, NOP,
    ]);
    let mut p = Ps2::new(rom);
    p.quiet();
    p
}

#[test]
fn blocks_run_exactly_like_steps() {
    let (mut cand, mut oracle) = (machine(), machine());
    let steps = 300_000;
    let blocks = lockstep(&mut cand, &mut oracle, steps, 997).unwrap_or_else(|d| panic!("{d}"));
    // it got going: interrupts, the timer's counts in RAM, the IOP counting, and blocks longer
    // than an instruction
    assert!(oracle.ee.gpr[18] > 500, "interrupts: {}", oracle.ee.gpr[18]);
    assert!(oracle.bus.ram[0x1000..0x2000].iter().any(|&b| b != 0));
    assert!(oracle.iop.regs[2] > 10_000);
    assert!(blocks < steps / 4, "{blocks} blocks");
    // and the interrupt handler's writes to INTC_STAT and T0_MODE had to look at the devices
    assert!(oracle.looked() > 1000, "{} steps looked", oracle.looked());
    assert_eq!(cand.cycles, steps);
}

#[test]
fn lockstep_catches_a_difference_after_the_block_it_happens_in() {
    let (mut cand, mut oracle) = (machine(), machine());
    cand.jit_inject = Some(5000);
    let d = lockstep(&mut cand, &mut oracle, 300_000, 1000).unwrap_err();
    assert_eq!((d.block, d.since), (5000, 5000), "{d}");
    assert!(d.what.iter().any(|w| w.starts_with("ee gpr: ")), "{d}");
}

#[test]
fn lockstep_catches_a_difference_in_memory_by_the_next_look() {
    let (mut cand, mut oracle) = (machine(), machine());
    assert_eq!(lockstep(&mut cand, &mut oracle, 10_000, 100).map_err(|d| d.to_string()), Ok(cand.jit_blocks));
    let before = cand.jit_blocks;
    // (somewhere the program doesn't write)
    cand.bus.ram[0x12345] ^= 0x10;
    let d = lockstep(&mut cand, &mut oracle, 10_000, 100).unwrap_err();
    assert_eq!((d.since, d.block), (before + 1, before + 100), "{d}");
    assert_eq!(d.what, ["ram[0x12345]: 0x10 vs 0x00"]);
}

#[test]
fn run_in_blocks_is_run_in_steps() {
    let (mut a, mut b) = (machine(), machine());
    a.jit = true;
    b.jit = false;
    for n in [1, 7, 100, 12_345, 50_000] {
        a.run(n);
        b.run(n);
    }
    let (mut x, mut y) = (Vec::new(), Vec::new());
    state(&a, &mut x);
    state(&b, &mut y);
    assert_eq!(x, y);
    assert!(a.bus.ram == b.bus.ram);
    assert!(a.jit_blocks > 0 && b.jit_blocks == 0);
}

#[test]
fn blocks_never_cross_the_iops_turn_or_the_timers_next_event() {
    let mut p = machine();
    let (mut long, mut at_event) = (0, 0);
    while p.cycles < 300_000 {
        let (start, to_event) = (p.cycles, p.bus.io.cycles_to_event());
        let n = p.run_block(1000).unwrap();
        assert_eq!(p.cycles, start + n);
        if n > 1 {
            long += 1;
            assert!(start % 8 + n <= 8, "a block of {n} from cycle {start}");
            assert!(n <= to_event, "a block of {n} with the timers' event {to_event} away");
            if n == to_event && n < 8 - start % 8 { at_event += 1; }
        }
    }
    assert!(long > 10_000 && at_event > 0, "{long} long blocks, {at_event} ended at a timer event");
}

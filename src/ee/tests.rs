//! CPU tests. Each one puts a few hand-assembled instructions in RAM, runs them, and checks the
//! answer against what the MIPS and R5900 manuals say should happen.

use super::cop0::*;
use super::*;

// ---- a tiny assembler ----------------------------------------------------------------------

fn r_op(funct: u32, rs: u32, rt: u32, rd: u32, sa: u32) -> u32 { (rs << 21) | (rt << 16) | (rd << 11) | (sa << 6) | funct }
fn i_op(op: u32, rs: u32, rt: u32, imm: i32) -> u32 { (op << 26) | (rs << 21) | (rt << 16) | (imm as u32 & 0xFFFF) }
fn mmi(funct: u32, rs: u32, rt: u32, rd: u32, sa: u32) -> u32 { (0x1C << 26) | r_op(funct, rs, rt, rd, sa) }

fn addiu(rt: u32, rs: u32, imm: i32) -> u32 { i_op(0x09, rs, rt, imm) }
fn ori(rt: u32, rs: u32, imm: i32) -> u32 { i_op(0x0D, rs, rt, imm) }
fn lui(rt: u32, imm: i32) -> u32 { i_op(0x0F, 0, rt, imm) }
fn beq(rs: u32, rt: u32, off: i32) -> u32 { i_op(0x04, rs, rt, off) }
fn bne(rs: u32, rt: u32, off: i32) -> u32 { i_op(0x05, rs, rt, off) }
fn beql(rs: u32, rt: u32, off: i32) -> u32 { i_op(0x14, rs, rt, off) }
fn j(target: u32) -> u32 { (0x02 << 26) | ((target >> 2) & 0x03FF_FFFF) }
fn jal(target: u32) -> u32 { (0x03 << 26) | ((target >> 2) & 0x03FF_FFFF) }
fn jalr(rd: u32, rs: u32) -> u32 { r_op(0x09, rs, 0, rd, 0) }
fn addu(rd: u32, rs: u32, rt: u32) -> u32 { r_op(0x21, rs, rt, rd, 0) }
fn add(rd: u32, rs: u32, rt: u32) -> u32 { r_op(0x20, rs, rt, rd, 0) }
fn lq(rt: u32, base: u32, off: i32) -> u32 { i_op(0x1E, base, rt, off) }
fn sq(rt: u32, base: u32, off: i32) -> u32 { i_op(0x1F, base, rt, off) }
fn lw(rt: u32, base: u32, off: i32) -> u32 { i_op(0x23, base, rt, off) }
fn sw(rt: u32, base: u32, off: i32) -> u32 { i_op(0x2B, base, rt, off) }
fn mfhi(rd: u32) -> u32 { r_op(0x10, 0, 0, rd, 0) }
fn mflo(rd: u32) -> u32 { r_op(0x12, 0, 0, rd, 0) }
const NOP: u32 = 0;
const SYSCALL: u32 = 0x0C;
const ERET: u32 = 0x4200_0018;

/// Code goes here: RAM address 0x1000, seen through KSEG0.
const CODE: u32 = 0x8000_1000;
/// A spare bit of RAM for loads and stores to play with.
const DATA: u32 = 0x8000_8000;

struct T { ee: Ee, bus: Bus }

impl T {
    fn new(code: &[u32]) -> T {
        let mut bus = Bus::new(vec![]);
        bus.io.verbose = false;
        for (n, op) in code.iter().enumerate() { bus.write32(CODE + 4 * n as u32, *op); }
        let mut ee = Ee::new();
        ee.set_pc(CODE);
        T { ee, bus }
    }
    fn step(&mut self, n: usize) -> &mut T {
        for _ in 0..n { self.ee.step(&mut self.bus).unwrap(); }
        self
    }
    fn r(&self, r: usize) -> u64 { self.ee.r(r) }
}

// ---- delay slots and branches --------------------------------------------------------------

#[test]
fn the_delay_slot_runs_before_the_jump_lands() {
    let mut t = T::new(&[
        j(CODE + 16),
        addiu(1, 0, 5), // delay slot: runs
        addiu(2, 0, 7), // skipped over
        NOP,
        addiu(3, 0, 9), // jump lands here
    ]);
    t.step(2);
    assert_eq!(t.r(1), 5);
    assert_eq!(t.ee.pc, CODE + 16);
    t.step(1);
    assert_eq!((t.r(2), t.r(3)), (0, 9));
}

#[test]
fn branch_offsets_count_from_the_delay_slot() {
    // BEQ at CODE, offset 2: lands at CODE + 4 + 2*4 = CODE + 12
    let mut t = T::new(&[beq(0, 0, 2), addiu(1, 0, 1), addiu(2, 0, 2), addiu(3, 0, 3)]);
    t.step(3);
    assert_eq!((t.r(1), t.r(2), t.r(3)), (1, 0, 3));
    // not taken: just carry on (the delay slot still runs)
    let mut t = T::new(&[bne(0, 0, 2), addiu(1, 0, 1), addiu(2, 0, 2)]);
    t.step(3);
    assert_eq!((t.r(1), t.r(2)), (1, 2));
}

#[test]
fn branch_likely_skips_its_delay_slot_when_not_taken() {
    let mut t = T::new(&[addiu(1, 0, 1), beql(1, 0, 5), addiu(2, 0, 2), addiu(3, 0, 3)]);
    t.step(3);
    assert_eq!((t.r(2), t.r(3)), (0, 3), "delay slot cancelled");
    let mut t = T::new(&[beql(0, 0, 2), addiu(2, 0, 2), NOP, addiu(3, 0, 3)]);
    t.step(3);
    assert_eq!((t.r(2), t.r(3)), (2, 3), "taken: delay slot runs");
}

#[test]
fn jal_and_jalr_link_past_the_delay_slot() {
    let mut t = T::new(&[jal(CODE + 0x40), NOP]);
    t.step(2);
    assert_eq!(t.r(31), sext32(CODE + 8), "return address is sign-extended like every KSEG0 address");
    assert_eq!(t.ee.pc, CODE + 0x40);
    // JALR with the same register for target and link uses the old value as the target
    let mut t = T::new(&[lui(4, 0x8000), ori(4, 4, 0x1100), jalr(4, 4), NOP]);
    t.step(4);
    assert_eq!(t.ee.pc, 0x8000_1100);
    assert_eq!(t.r(4), sext32(CODE + 16));
}

#[test]
fn a_branch_in_a_loop_counts_down() {
    // r1 = 5; loop: r1 -= 1; r2 += 2; bne r1, r0, loop
    let mut t = T::new(&[addiu(1, 0, 5), addiu(1, 1, -1), bne(1, 0, -2), addiu(2, 2, 2), addiu(3, 0, 1)]);
    t.step(1 + 5 * 3 + 1);
    assert_eq!((t.r(1), t.r(2), t.r(3)), (0, 10, 1));
}

// ---- sign extension and 64/128-bit registers -------------------------------------------------

#[test]
fn thirty_two_bit_answers_are_sign_extended_to_64_bits() {
    let mut t = T::new(&[lui(1, 0x8000), addiu(2, 0, -1), ori(3, 0, 0xFFFF), lui(4, 0x7FFF), ori(4, 4, 0xFFFF), addiu(5, 4, 1)]);
    t.step(6);
    assert_eq!(t.r(1), 0xFFFF_FFFF_8000_0000);
    assert_eq!(t.r(2), u64::MAX);
    assert_eq!(t.r(3), 0xFFFF, "ORI's immediate is zero-extended");
    assert_eq!(t.r(5), 0xFFFF_FFFF_8000_0000, "ADDIU wraps around and sign-extends");
}

#[test]
fn loads_sign_or_zero_extend() {
    let mut t = T::new(&[
        lui(1, 0x8000), ori(1, 1, 0x8000),
        i_op(0x20, 1, 2, 0), // LB
        i_op(0x24, 1, 3, 0), // LBU
        i_op(0x21, 1, 4, 0), // LH
        i_op(0x25, 1, 5, 0), // LHU
        lw(6, 1, 0),
        i_op(0x27, 1, 7, 0), // LWU
        i_op(0x37, 1, 8, 0), // LD
    ]);
    t.bus.write64(DATA, 0x1122_3344_8899_AAF0);
    t.step(9);
    assert_eq!(t.r(2), 0xFFFF_FFFF_FFFF_FFF0);
    assert_eq!(t.r(3), 0xF0);
    assert_eq!(t.r(4), 0xFFFF_FFFF_FFFF_AAF0);
    assert_eq!(t.r(5), 0xAAF0);
    assert_eq!(t.r(6), 0xFFFF_FFFF_8899_AAF0);
    assert_eq!(t.r(7), 0x8899_AAF0);
    assert_eq!(t.r(8), 0x1122_3344_8899_AAF0);
}

#[test]
fn normal_instructions_leave_the_top_64_bits_alone() {
    let mut t = T::new(&[addiu(1, 0, 5), addu(1, 1, 1)]);
    t.ee.gpr[1] = 0xAAAA_BBBB_CCCC_DDDD_0000_0000_0000_0000;
    t.step(2);
    assert_eq!(t.ee.gpr[1], 0xAAAA_BBBB_CCCC_DDDD_0000_0000_0000_000A);
}

#[test]
fn r0_is_always_zero() {
    let mut t = T::new(&[addiu(0, 0, 5), lq(0, 0, 0)]);
    t.step(2);
    assert_eq!(t.ee.gpr[0], 0);
}

#[test]
fn doubleword_shifts() {
    let mut t = T::new(&[
        addiu(1, 0, -16),            // r1 = 0xFFFF...F0
        r_op(0x3C, 0, 1, 2, 4),       // DSLL32 r2 = r1 << 36
        r_op(0x3F, 0, 2, 3, 0),       // DSRA32 r3 = r2 >> 32 (arithmetic)
        r_op(0x3E, 0, 2, 4, 0),       // DSRL32 r4 = r2 >> 32 (logical)
        r_op(0x38, 0, 1, 5, 4),       // DSLL r5 = r1 << 4
    ]);
    t.step(5);
    assert_eq!(t.r(2), 0xFFFF_FF00_0000_0000);
    assert_eq!(t.r(3), 0xFFFF_FFFF_FFFF_FF00);
    assert_eq!(t.r(4), 0x0000_0000_FFFF_FF00);
    assert_eq!(t.r(5), 0xFFFF_FFFF_FFFF_FF00);
}

// ---- loads and stores ------------------------------------------------------------------------

#[test]
fn lq_and_sq_move_all_128_bits_and_ignore_the_low_address_bits() {
    let mut t = T::new(&[lui(1, 0x8000), ori(1, 1, 0x8000), lq(2, 1, 0x0B), sq(2, 1, 0x1F)]);
    t.bus.write128(DATA, 0x0011_2233_4455_6677_8899_AABB_CCDD_EEFF);
    t.step(4);
    assert_eq!(t.ee.gpr[2], 0x0011_2233_4455_6677_8899_AABB_CCDD_EEFF);
    assert_eq!(t.bus.read128(DATA + 0x10), 0x0011_2233_4455_6677_8899_AABB_CCDD_EEFF);
}

#[test]
fn lwl_and_lwr_read_a_word_that_isnt_lined_up() {
    // the word at DATA+1 (bytes 1..5), read the usual way: LWR at +1, LWL at +4
    let mut t = T::new(&[lui(1, 0x8000), ori(1, 1, 0x8000), i_op(0x26, 1, 2, 1), i_op(0x22, 1, 2, 4)]);
    t.bus.write64(DATA, 0x0807_0605_0403_0201);
    t.step(4);
    assert_eq!(t.r(2), 0x0504_0302);
}

#[test]
fn swl_and_swr_write_a_word_that_isnt_lined_up() {
    let mut t = T::new(&[lui(1, 0x8000), ori(1, 1, 0x8000), lui(2, 0xAABB), ori(2, 2, 0xCCDD), i_op(0x2E, 1, 2, 3), i_op(0x2A, 1, 2, 6)]);
    t.step(6);
    assert_eq!(t.bus.read64(DATA), 0x00AA_BBCC_DD00_0000);
}

#[test]
fn ldl_and_ldr_read_a_doubleword_that_isnt_lined_up() {
    let mut t = T::new(&[lui(1, 0x8000), ori(1, 1, 0x8000), i_op(0x1B, 1, 2, 3), i_op(0x1A, 1, 2, 10)]);
    t.bus.write64(DATA, 0x0807_0605_0403_0201);
    t.bus.write64(DATA + 8, 0x100F_0E0D_0C0B_0A09);
    t.step(4);
    assert_eq!(t.r(2), 0x0B0A_0908_0706_0504);
}

#[test]
fn a_misaligned_word_load_is_an_address_error() {
    let mut t = T::new(&[lui(1, 0x8000), lw(2, 1, 0x8002)]);
    t.ee.cop0.regs[STATUS] = 0; // handlers in RAM
    t.step(2);
    assert_eq!(t.ee.pc, 0x8000_0180);
    assert_eq!((t.ee.cop0.regs[CAUSE] >> 2) & 31, Exception::LoadAddress as u32);
    assert_eq!(t.ee.cop0.regs[BADVADDR], 0x7FFF_8002);
    assert_eq!(t.ee.cop0.regs[EPC], CODE + 4);
}

// ---- multiply and divide ---------------------------------------------------------------------

#[test]
fn mult_puts_the_answer_in_hi_lo_and_rd() {
    let mut t = T::new(&[addiu(1, 0, -3), lui(2, 0x4000), r_op(0x18, 1, 2, 3, 0), mfhi(4), mflo(5)]);
    t.step(5);
    // -3 * 0x4000_0000 = -0xC000_0000 = 0xFFFF_FFFF_4000_0000
    assert_eq!(t.r(4), u64::MAX, "HI = top 32 bits, sign-extended");
    assert_eq!(t.r(5), 0x4000_0000);
    assert_eq!(t.r(3), 0x4000_0000, "the R5900 also writes LO to rd");
}

#[test]
fn multu_is_unsigned() {
    let mut t = T::new(&[addiu(1, 0, -1), addiu(2, 0, 2), r_op(0x19, 1, 2, 0, 0), mfhi(4), mflo(5)]);
    t.step(5);
    // 0xFFFF_FFFF * 2 = 0x1_FFFF_FFFE
    assert_eq!(t.r(4), 1);
    assert_eq!(t.r(5), 0xFFFF_FFFF_FFFF_FFFE);
}

#[test]
fn div_and_divu_including_the_strange_cases() {
    let mut t = T::new(&[addiu(1, 0, -7), addiu(2, 0, 2), r_op(0x1A, 1, 2, 0, 0), mfhi(3), mflo(4)]);
    t.step(5);
    assert_eq!((t.r(4) as i64, t.r(3) as i64), (-3, -1), "rounds towards 0, remainder has the number's sign");

    assert_eq!(div32(5, 0), (u32::MAX, 5), "positive / 0 = -1");
    assert_eq!(div32(-5i32 as u32, 0), (1, -5i32 as u32), "negative / 0 = 1");
    assert_eq!(div32(0x8000_0000, u32::MAX), (0x8000_0000, 0), "the one overflow");
    assert_eq!(divu32(5, 0), (u32::MAX, 5));
    assert_eq!(divu32(0xFFFF_FFFF, 2), (0x7FFF_FFFF, 1));
}

#[test]
fn the_second_multiplier_uses_hi1_and_lo1() {
    let mut t = T::new(&[
        addiu(1, 0, 6), addiu(2, 0, 7),
        mmi(0x18, 1, 2, 3, 0), // MULT1 r3 = 42
        addiu(1, 0, 100), addiu(2, 0, 7),
        mmi(0x1A, 1, 2, 0, 0), // DIV1: 100 / 7
        mmi(0x12, 0, 0, 4, 0), // MFLO1
        mmi(0x10, 0, 0, 5, 0), // MFHI1
        mflo(6),
    ]);
    t.ee.lo = 123;
    t.step(9);
    assert_eq!(t.r(3), 42);
    assert_eq!((t.r(4), t.r(5)), (14, 2));
    assert_eq!(t.r(6), 123, "plain LO untouched");
}

#[test]
fn madd_adds_onto_hi_lo() {
    let mut t = T::new(&[addiu(1, 0, 3), addiu(2, 0, -4), mmi(0x00, 1, 2, 3, 0)]);
    t.ee.hi = 0;
    t.ee.lo = 100;
    t.step(3);
    assert_eq!(t.r(3), 88);
    assert_eq!(t.ee.lo as u64, 88);
}

// ---- MMI ------------------------------------------------------------------------------------

/// Run one MMI instruction on two 128-bit inputs (in r1 and r2), answer in r3.
fn mmi_result(op: u32, a: u128, b: u128) -> u128 {
    let mut t = T::new(&[op]);
    t.ee.gpr[1] = a;
    t.ee.gpr[2] = b;
    t.step(1);
    t.ee.gpr[3]
}
fn mmi0(sub: u32) -> u32 { mmi(0x08, 1, 2, 3, sub) }
fn mmi1(sub: u32) -> u32 { mmi(0x28, 1, 2, 3, sub) }
fn mmi2(sub: u32) -> u32 { mmi(0x09, 1, 2, 3, sub) }
fn mmi3(sub: u32) -> u32 { mmi(0x29, 1, 2, 3, sub) }

#[test]
fn paddw_and_psubw_wrap_each_word_separately() {
    let a = 0xFFFF_FFFF_0000_0001_7FFF_FFFF_0000_0010;
    let b = 0x0000_0001_0000_0002_0000_0001_0000_0020;
    assert_eq!(mmi_result(mmi0(0x00), a, b), 0x0000_0000_0000_0003_8000_0000_0000_0030);
    assert_eq!(mmi_result(mmi0(0x01), a, b), 0xFFFF_FFFE_FFFF_FFFF_7FFF_FFFE_FFFF_FFF0);
}

#[test]
fn saturating_adds_stop_at_the_limits() {
    // PADDSH: 0x7FFF + 1 stays 0x7FFF, -0x8000 + -1 stays -0x8000
    let a = 0x7FFF_8000_0001_0000_0000_0000_0000_0005;
    let b = 0x0001_FFFF_0001_0000_0000_0000_0000_0003;
    assert_eq!(mmi_result(mmi0(0x14), a, b), 0x7FFF_8000_0002_0000_0000_0000_0000_0008);
    // PADDUB: 0xFF + 1 stays 0xFF
    assert_eq!(mmi_result(mmi1(0x18), 0xFF10, 0x0101), 0xFF11);
}

#[test]
fn compares_make_all_ones_or_all_zeros() {
    // PCEQB
    assert_eq!(mmi_result(mmi1(0x0A), 0x11_22_33, 0x11_00_33), 0xFFFF_FFFF_FFFF_FFFF_FFFF_FFFF_FFFF_FFFFu128 & !0xFF00);
    // PCGTW is signed: 1 > -1 but not 0xFFFF_FFFF > 1
    assert_eq!(mmi_result(mmi0(0x02), 0x1_FFFF_FFFF, 0xFFFF_FFFF_0000_0001), 0xFFFF_FFFF_0000_0000);
}

#[test]
fn copy_and_zip_instructions() {
    let a = 0xA3A3_A3A3_A2A2_A2A2_A1A1_A1A1_A0A0_A0A0;
    let b = 0xB3B3_B3B3_B2B2_B2B2_B1B1_B1B1_B0B0_B0B0;
    // PCPYLD: rs's low doubleword on top, rt's at the bottom
    assert_eq!(mmi_result(mmi2(0x0E), a, b), 0xA1A1_A1A1_A0A0_A0A0_B1B1_B1B1_B0B0_B0B0);
    // PCPYUD: rs's high doubleword at the bottom, rt's on top
    assert_eq!(mmi_result(mmi3(0x0E), a, b), 0xB3B3_B3B3_B2B2_B2B2_A3A3_A3A3_A2A2_A2A2);
    // PEXTLW: rt0, rs0, rt1, rs1
    assert_eq!(mmi_result(mmi0(0x12), a, b), 0xA1A1_A1A1_B1B1_B1B1_A0A0_A0A0_B0B0_B0B0);
    // PEXTUW: rt2, rs2, rt3, rs3
    assert_eq!(mmi_result(mmi1(0x12), a, b), 0xA3A3_A3A3_B3B3_B3B3_A2A2_A2A2_B2B2_B2B2);
    // PPACW: rt0, rt2, rs0, rs2
    assert_eq!(mmi_result(mmi0(0x13), a, b), 0xA2A2_A2A2_A0A0_A0A0_B2B2_B2B2_B0B0_B0B0);
    // PEXCW: swap words 1 and 2 of rt
    assert_eq!(mmi_result(mmi3(0x1E), a, b), 0xB3B3_B3B3_B1B1_B1B1_B2B2_B2B2_B0B0_B0B0);
    // PROT3W: rotate rt's low 3 words
    assert_eq!(mmi_result(mmi2(0x1F), a, b), 0xB3B3_B3B3_B0B0_B0B0_B2B2_B2B2_B1B1_B1B1);
    // PCPYH: halfword 0 and halfword 4 copied across
    assert_eq!(mmi_result(mmi3(0x1B), 0, 0x9999_8888_7777_6666_5555_4444_3333_1234), 0x6666_6666_6666_6666_1234_1234_1234_1234);
}

#[test]
fn logic_on_all_128_bits() {
    let a = 0xF0F0_0000_0000_0000_0000_0000_0000_FFFF;
    let b = 0xFF00_0000_0000_0000_0000_0000_0000_0F0F;
    assert_eq!(mmi_result(mmi2(0x12), a, b), 0xF000_0000_0000_0000_0000_0000_0000_0F0F); // PAND
    assert_eq!(mmi_result(mmi3(0x12), a, b), 0xFFF0_0000_0000_0000_0000_0000_0000_FFFF); // POR
    assert_eq!(mmi_result(mmi2(0x13), a, b), 0x0FF0_0000_0000_0000_0000_0000_0000_F0F0); // PXOR
    assert_eq!(mmi_result(mmi3(0x13), a, b), !0xFFF0_0000_0000_0000_0000_0000_0000_FFFFu128); // PNOR
}

#[test]
fn pmfhi_pmtlo_move_all_128_bits_of_hi_lo() {
    let mut t = T::new(&[mmi(0x29, 1, 0, 0, 0x09), mmi(0x09, 0, 0, 3, 0x09), mmi(0x09, 0, 0, 4, 0x08)]);
    t.ee.gpr[1] = 0x1111_2222_3333_4444_5555_6666_7777_8888;
    t.ee.hi = 42;
    t.step(3);
    assert_eq!(t.ee.lo, 0x1111_2222_3333_4444_5555_6666_7777_8888);
    assert_eq!(t.ee.gpr[3], t.ee.lo);
    assert_eq!(t.ee.gpr[4], 42);
}

#[test]
fn plzcw_counts_leading_sign_bits() {
    // word 0 = 1 (30 more zeros after the sign bit), word 1 = 0xFFFF_0000 (15 more ones)
    assert_eq!(mmi_result(mmi(0x04, 1, 0, 3, 0), 0xFFFF_0000_0000_0001, 0) as u64, 15 << 32 | 30);
}

#[test]
fn qfsrv_shifts_two_registers_as_one() {
    let mut t = T::new(&[
        i_op(0x01, 0, 0x18, 4), // MTSAB r0, 4: shift by 4 bytes
        mmi1(0x1B),             // QFSRV r3 = (r1:r2) >> 32
    ]);
    t.ee.gpr[1] = 0xAAAA_AAAA_AAAA_AAAA_AAAA_AAAA_1111_1111;
    t.ee.gpr[2] = 0x4444_4444_3333_3333_2222_2222_0000_0000;
    t.step(2);
    assert_eq!(t.ee.gpr[3], 0x1111_1111_4444_4444_3333_3333_2222_2222);
}

#[test]
fn word_shifts_shift_each_lane() {
    let a = 0x8000_0000_0000_0001_F000_0000_0000_0010;
    assert_eq!(mmi_result(mmi(0x3C, 0, 2, 3, 4), 0, a), 0x0000_0000_0000_0010_0000_0000_0000_0100); // PSLLW
    let mut t = T::new(&[mmi(0x3F, 0, 1, 3, 4)]); // PSRAW
    t.ee.gpr[1] = a;
    t.step(1);
    assert_eq!(t.ee.gpr[3], 0xF800_0000_0000_0000_FF00_0000_0000_0001);
}

// ---- exceptions and COP0 ---------------------------------------------------------------------

#[test]
fn starts_at_the_reset_vector_as_an_r5900() {
    let ee = Ee::new();
    assert_eq!(ee.pc, 0xBFC0_0000);
    let mut t = T::new(&[i_op(0x10, 0, 2, 0) | (PRID as u32) << 11]); // MFC0 r2, PRId
    t.step(1);
    assert_eq!(t.r(2), 0x2E20);
}

#[test]
fn add_overflow_is_an_exception_and_writes_nothing() {
    let mut t = T::new(&[lui(1, 0x7FFF), ori(1, 1, 0xFFFF), addiu(2, 0, 1), addiu(3, 0, 55), add(3, 1, 2)]);
    t.step(5);
    assert_eq!(t.r(3), 55);
    assert_eq!(t.ee.pc, 0xBFC0_0380, "BEV is set at power on, so the handler is in the BIOS");
    assert_eq!((t.ee.cop0.regs[CAUSE] >> 2) & 31, Exception::Overflow as u32);
    assert_eq!(t.ee.cop0.regs[EPC], CODE + 16);
}

#[test]
fn an_exception_in_a_delay_slot_points_epc_at_the_branch() {
    let mut t = T::new(&[beq(0, 0, 4), SYSCALL]);
    t.ee.cop0.regs[STATUS] = 0;
    t.step(2);
    assert_eq!(t.ee.pc, 0x8000_0180);
    assert_eq!(t.ee.cop0.regs[EPC], CODE);
    assert_ne!(t.ee.cop0.regs[CAUSE] & (1 << 31), 0, "BD bit");
    assert_ne!(t.ee.cop0.regs[STATUS] & STATUS_EXL, 0);
}

#[test]
fn eret_goes_back_and_clears_exl() {
    let mut t = T::new(&[ERET]);
    t.ee.cop0.regs[STATUS] = STATUS_EXL;
    t.ee.cop0.regs[EPC] = 0x8000_4444;
    t.step(1);
    assert_eq!(t.ee.pc, 0x8000_4444);
    assert_eq!(t.ee.cop0.regs[STATUS] & STATUS_EXL, 0);
    // at power on it's ERL (not EXL) that's set, and ERET uses ErrorEPC for that
    let mut t = T::new(&[ERET]);
    t.ee.cop0.regs[STATUS] = STATUS_ERL | STATUS_EXL;
    t.ee.cop0.regs[ERROREPC] = 0x8000_5555;
    t.step(1);
    assert_eq!(t.ee.pc, 0x8000_5555);
    assert_eq!(t.ee.cop0.regs[STATUS], STATUS_EXL);
}

#[test]
fn a_timer_interrupt_reaches_the_cpu() {
    let mut t = T::new(&[NOP; 8]);
    // interrupts on: IE + EIE + IM2 (the INTC line), handlers in RAM
    t.ee.cop0.regs[STATUS] = STATUS_IE | STATUS_EIE | (1 << 10);
    t.bus.io.write32(0x1000_F010, 1 << 9); // INTC: let timer 0 through
    t.bus.io.write32(0x1000_0000, 0xFFFF); // T0_COUNT: just about to overflow
    t.bus.io.write32(0x1000_0010, 0x80 | 0x200); // on, interrupt on overflow
    for _ in 0..3 { t.ee.step(&mut t.bus).unwrap(); t.bus.io.tick(1); }
    assert_eq!(t.ee.pc, 0x8000_0200, "interrupts have their own handler on the R5900");
    assert_eq!(t.ee.cop0.regs[CAUSE] & 0x7C, 0);
    assert_eq!(t.ee.cop0.regs[EPC], CODE + 8);
}

#[test]
fn tlbwi_and_tlbr_round_trip() {
    let mtc0 = |rt: u32, rd: usize| i_op(0x10, 4, rt, 0) | (rd as u32) << 11;
    let mut t = T::new(&[
        addiu(1, 0, 3), mtc0(1, INDEX),
        lui(2, 0x7000), mtc0(2, ENTRYHI),
        addiu(3, 0, 0x1F), mtc0(3, ENTRYLO0),
        0x4200_0002, // TLBWI
        mtc0(0, ENTRYHI),
        0x4200_0001, // TLBR
    ]);
    t.step(9);
    assert_eq!(t.ee.cop0.regs[ENTRYHI], 0x7000_0000);
    assert_eq!(t.ee.cop0.tlb[3].entrylo0, 0x1F);
}

#[test]
fn an_unknown_instruction_stops_with_its_address() {
    let mut t = T::new(&[NOP, 0xEC00_0000]);
    t.step(1);
    let stop = t.ee.step(&mut t.bus).unwrap_err();
    assert_eq!(stop, Stop::Unknown { pc: CODE + 4, op: 0xEC00_0000, what: "primary opcode 0x3b".into() });
    assert!(stop.to_string().contains("0x80001004"));
    assert_eq!(t.ee.pc, CODE + 4, "the CPU stays on the instruction it couldn't run");
}

#[test]
fn stores_then_loads_through_different_windows() {
    let mut t = T::new(&[lui(1, 0xA000), ori(1, 1, 0x8000), addiu(2, 0, 77), sw(2, 1, 4), lui(3, 0x8001), lw(4, 3, -0x7FFC)]);
    t.step(6);
    assert_eq!(t.r(4), 77, "KSEG1 and KSEG0 are the same RAM");
}

// ---- FPU (COP1) and VU0 (COP2) through real instructions --------------------------------------

fn mtc1(rt: u32, fs: u32) -> u32 { (0x11 << 26) | (4 << 21) | (rt << 16) | (fs << 11) }
fn mfc1(rt: u32, fs: u32) -> u32 { (0x11 << 26) | (rt << 16) | (fs << 11) }
fn fpu_s(funct: u32, ft: u32, fs: u32, fd: u32) -> u32 { (0x11 << 26) | (0x10 << 21) | (ft << 16) | (fs << 11) | (fd << 6) | funct }

#[test]
fn fpu_adds_compares_and_branches() {
    let mut t = T::new(&[
        lui(1, 0x3FC0), mtc1(1, 1),  // f1 = 1.5
        lui(2, 0x4020), mtc1(2, 2),  // f2 = 2.5
        fpu_s(0x00, 2, 1, 3),        // ADD.S f3 = 4.0
        mfc1(3, 3),
        fpu_s(0x34, 2, 1, 0),        // C.LT.S f1 < f2
        (0x11 << 26) | (8 << 21) | (1 << 16) | 2, // BC1T +2
        NOP,
        addiu(4, 0, 1),              // skipped
        addiu(5, 0, 1),
    ]);
    t.step(10);
    assert_eq!(t.r(3), 0x4080_0000);
    assert_eq!((t.r(4), t.r(5)), (0, 1));
}

#[test]
fn fpu_divide_by_zero_gives_the_biggest_float() {
    let mut t = T::new(&[lui(1, 0xBF80), mtc1(1, 1), fpu_s(0x03, 0, 1, 2), mfc1(2, 2)]);
    t.step(4);
    assert_eq!(t.r(2), sext32(0xFF7F_FFFF), "-1 / 0 = minus the biggest float, not -infinity");
}

#[test]
fn cop2_moves_into_and_out_of_vu0() {
    let qmtc2 = |rt: u32, fd: u32| (0x12 << 26) | (5 << 21) | (rt << 16) | (fd << 11);
    let qmfc2 = |rt: u32, fd: u32| (0x12 << 26) | (1 << 21) | (rt << 16) | (fd << 11);
    let ctc2 = |rt: u32, id: u32| (0x12 << 26) | (6 << 21) | (rt << 16) | (id << 11);
    let cfc2 = |rt: u32, id: u32| (0x12 << 26) | (2 << 21) | (rt << 16) | (id << 11);
    let mut t = T::new(&[qmtc2(1, 5), qmfc2(2, 5), qmfc2(3, 0), addiu(4, 0, -1), ctc2(4, 3), cfc2(5, 3)]);
    t.ee.gpr[1] = 0x1111_2222_3333_4444_5555_6666_7777_8888;
    t.step(6);
    assert_eq!(t.ee.gpr[2], 0x1111_2222_3333_4444_5555_6666_7777_8888);
    assert_eq!(t.ee.gpr[3], 0x3F80_0000 << 96, "vf0 is always (0, 0, 0, 1.0)");
    assert_eq!(t.r(5), 0xFFFF, "vi1-vi15 are 16 bits");
}

#[test]
fn vsqi_stores_a_vector_into_vu0_memory_and_steps_the_address() {
    // VSQI.xyzw vf1, (vi2++)
    let vsqi = (0x12 << 26) | (1 << 25) | (0xF << 21) | (2 << 16) | (1 << 11) | (0xD << 6) | 0x3D;
    let mut t = T::new(&[vsqi]);
    t.ee.vf[1] = 0xAAAA_AAAA_BBBB_BBBB_CCCC_CCCC_DDDD_DDDD;
    t.ee.vi[2] = 3;
    t.step(1);
    assert_eq!(t.bus.read128(0x1100_4030), 0xAAAA_AAAA_BBBB_BBBB_CCCC_CCCC_DDDD_DDDD);
    assert_eq!(t.ee.vi[2], 4);
}

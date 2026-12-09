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
        for _ in 0..n {
            self.ee.step(&mut self.bus).unwrap();
            self.bus.tick_vus();
        }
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
    let mut t = T::new(&[NOP; 32]);
    // interrupts on: IE + EIE + IM2 (the INTC line), handlers in RAM
    t.ee.cop0.regs[STATUS] = STATUS_IE | STATUS_EIE | (1 << 10);
    t.bus.io.write32(0x1000_F010, 1 << 9); // INTC: let timer 0 through
    t.bus.io.write32(0x1000_0000, 0xFFFF); // T0_COUNT: just about to overflow
    t.bus.io.write32(0x1000_0010, 0x80 | 0x200); // on, interrupt on overflow
    // the timer overflows after the first instruction; the EE takes the interrupt
    // IRQ_LATENCY instructions later
    let n = 3 + super::IRQ_LATENCY;
    for _ in 0..n - 1 { t.ee.step(&mut t.bus).unwrap(); t.bus.io.tick(1); }
    assert_ne!(t.ee.pc, 0x8000_0200, "not yet");
    t.ee.step(&mut t.bus).unwrap();
    assert_eq!(t.ee.pc, 0x8000_0200, "interrupts have their own handler on the R5900");
    assert_eq!(t.ee.cop0.regs[CAUSE] & 0x7C, 0);
    assert_eq!(t.ee.cop0.regs[EPC], CODE + 4 * (n - 1));
}

#[test]
fn an_interrupt_that_waited_while_disabled_comes_as_soon_as_theyre_on() {
    let mut t = T::new(&[NOP; 32]);
    // IM2 on, but IE off: the timer interrupt waits
    t.ee.cop0.regs[STATUS] = STATUS_EIE | (1 << 10);
    t.bus.io.write32(0x1000_F010, 1 << 9);
    t.bus.io.write32(0x1000_0000, 0xFFFF);
    t.bus.io.write32(0x1000_0010, 0x80 | 0x200);
    for _ in 0..20 { t.ee.step(&mut t.bus).unwrap(); t.bus.io.tick(1); }
    assert_ne!(t.ee.pc, 0x8000_0200);
    t.ee.cop0.regs[STATUS] |= STATUS_IE;
    t.ee.step(&mut t.bus).unwrap();
    assert_eq!(t.ee.pc, 0x8000_0200, "taken at once");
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
    assert_eq!(t.r(2), sext32(0xFFFF_FFFF), "-1 / 0 = minus the biggest float (exponent 255 is a number), not -infinity");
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
    t.bus.vu0.set_vf128(1, 0xAAAA_AAAA_BBBB_BBBB_CCCC_CCCC_DDDD_DDDD);
    t.bus.vu0.vi[2] = 3;
    t.step(1);
    assert_eq!(t.bus.read128(0x1100_4030), 0xAAAA_AAAA_BBBB_BBBB_CCCC_CCCC_DDDD_DDDD);
    assert_eq!(t.bus.vu0.vi[2], 4);
}

// ---- VU0 macro mode (COP2) ------------------------------------------------------------------

fn cop2(funct: u32, dest: u32, ft: u32, fs: u32, fd: u32) -> u32 { (0x12 << 26) | (1 << 25) | (dest << 21) | (ft << 16) | (fs << 11) | (fd << 6) | funct }
fn cop2x(e: u32, dest: u32, ft: u32, fs: u32) -> u32 { cop2(0x3C | (e & 3), dest, ft, fs, e >> 2) }
fn qmtc2(rt: u32, fd: u32) -> u32 { (0x12 << 26) | (5 << 21) | (rt << 16) | (fd << 11) }
fn qmfc2(rt: u32, fd: u32) -> u32 { (0x12 << 26) | (1 << 21) | (rt << 16) | (fd << 11) }
fn cfc2(rt: u32, id: u32) -> u32 { (0x12 << 26) | (2 << 21) | (rt << 16) | (id << 11) }
fn ctc2(rt: u32, id: u32) -> u32 { (0x12 << 26) | (6 << 21) | (rt << 16) | (id << 11) }
fn vcallms(at: u32) -> u32 { (0x12 << 26) | (1 << 25) | (at << 6) | 0x38 }
const VCALLMSR: u32 = (0x12 << 26) | (1 << 25) | (27 << 11) | 0x39;
const INTERLOCK: u32 = 1;

fn floats(x: f32, y: f32, z: f32, w: f32) -> u128 { crate::vu::to128([x.to_bits(), y.to_bits(), z.to_bits(), w.to_bits()]) }

/// Put a micro program into VU0's micro memory (through the EE's view of it) at pair `at`.
fn vu0_program(t: &mut T, at: u32, pairs: &[(u32, u32)]) {
    for (n, (upper, lower)) in pairs.iter().enumerate() {
        let a = 0x1100_0000 + 8 * (at + n as u32);
        t.bus.write32(a, *lower);
        t.bus.write32(a + 4, *upper);
    }
}
const VNOPU: u32 = 0x0000_02FF;
const VNOPL: u32 = 0x8000_033C;
const VEBIT: u32 = 1 << 30;

#[test]
fn macro_vadd_vmul_and_flags() {
    let mut t = T::new(&[
        qmtc2(1, 1), qmtc2(2, 2),
        cop2(0x28, 0xF, 2, 1, 3),       // VADD.xyzw vf3, vf1, vf2
        cop2(0x2A, 0x8, 2, 1, 4),       // VMUL.x vf4, vf1, vf2
        cop2(0x2C, 0xF, 1, 1, 5),       // VSUB.xyzw vf5, vf1, vf1 -> all zero
        qmfc2(3, 3), qmfc2(4, 4),
        cfc2(5, 17), cfc2(6, 16),       // MAC and status flags
    ]);
    t.ee.gpr[1] = floats(1.0, 2.0, 3.0, 4.0);
    t.ee.gpr[2] = floats(0.5, -4.0, 1.0, 1.0);
    t.step(9);
    assert_eq!(t.ee.gpr[3], floats(1.5, -2.0, 4.0, 5.0));
    assert_eq!(t.ee.gpr[4] as u32, 0.5f32.to_bits());
    assert_eq!(t.r(5), 0xF, "Z for all four fields");
    assert_eq!(t.r(6) & 0xF, 1, "status Z");
}

#[test]
fn macro_multiply_add_cross_product_and_divide() {
    let mut t = T::new(&[
        qmtc2(1, 1), qmtc2(2, 2),
        cop2x(0x2E, 0xE, 2, 1),          // VOPMULA.xyz ACC, vf1, vf2
        cop2(0x2E, 0xE, 1, 2, 3),        // VOPMSUB.xyz vf3, vf2, vf1
        cop2x(0x38, 0, 2, 1) | (1 << 21), // VDIV Q, vf1.y, vf2.x
        cop2x(0x3B, 0, 0, 0),            // VWAITQ
        cfc2(4, 22),                     // Q
        qmfc2(5, 3),
        cop2x(0x39, 0, 1, 0) | (2 << 23), // VSQRT Q, vf1.z
        cfc2(6, 22),
    ]);
    t.ee.gpr[1] = floats(1.0, 2.0, 9.0, 0.0);
    t.ee.gpr[2] = floats(4.0, 5.0, 6.0, 0.0);
    t.step(10);
    assert_eq!(t.r(4) as u32, 0.5f32.to_bits(), "2 / 4");
    assert_eq!(t.ee.gpr[5], floats(-33.0, 30.0, -3.0, 0.0), "(1,2,9) x (4,5,6)");
    assert_eq!(t.r(6) as u32, 3.0f32.to_bits());
}

#[test]
fn macro_integer_ops_loads_and_stores() {
    let mut t = T::new(&[
        cop2(0x32, 0, 1, 0, 5),          // VIADDI vi1, vi0, 5
        cop2(0x30, 0, 1, 1, 2),          // VIADD vi2, vi1, vi1
        cop2x(0x3D, 0xF, 3, 2),          // VMFIR.xyzw vf3, vi2
        cop2x(0x35, 0xF, 1, 3),          // VSQI.xyzw vf3, (vi1++)
        cop2x(0x36, 0xF, 4, 1),          // VLQD.xyzw vf4, (--vi1)
        cop2x(0x3C, 0, 6, 4),            // VMTIR vi6, vf4.x
        cfc2(7, 6), cfc2(8, 1),
    ]);
    t.step(8);
    assert_eq!(t.bus.read128(0x1100_4050), 0x0000_000A_0000_000A_0000_000A_0000_000A, "VU0 data at quadword 5");
    assert_eq!(t.bus.vu0.vf[4], [10; 4]);
    assert_eq!((t.r(7), t.r(8)), (10, 5));
}

#[test]
fn lqc2_and_sqc2() {
    let mut t = T::new(&[lui(1, 0x8000), ori(1, 1, 0x8000), i_op(0x36, 1, 7, 0), i_op(0x3E, 1, 7, 0x10)]);
    t.bus.write128(DATA, 0x1111_2222_3333_4444_5555_6666_7777_8888);
    t.step(4);
    assert_eq!(t.bus.vu0.vf128(7), 0x1111_2222_3333_4444_5555_6666_7777_8888);
    assert_eq!(t.bus.read128(DATA + 0x10), 0x1111_2222_3333_4444_5555_6666_7777_8888);
}

#[test]
fn vcallms_runs_a_micro_program_and_qmfc2_i_waits_for_it() {
    let mut t = T::new(&[
        vcallms(4),                      // start VU0 at pair 4
        qmfc2(1, 5),                     // no interlock: reads vf5 at once (not done yet)
        qmfc2(2, 5) | INTERLOCK,         // waits until the program ends
        NOP,
    ]);
    // the program: a divide (7 cycles) and a WAITQ, then vf5 = vf0 + vf0.w = (1, 1, 1, 2)
    let div = 0x8000_03BC | (3 << 23); // DIV Q, vf0.x / vf0.w
    let waitq = 0x8000_03BF;
    vu0_program(&mut t, 4, &[
        (VNOPU, div), (VNOPU, waitq),
        ((0xF << 21) | (5 << 6) | 0x03, VNOPL), // ADDw.xyzw vf5, vf0, vf0
        (VNOPU | VEBIT, VNOPL), (VNOPU, VNOPL),
    ]);
    t.step(2);
    assert!(t.bus.vu0.running);
    assert_eq!(t.ee.gpr[1], 0, "plain QMFC2 didn't wait");
    let mut waited = 0;
    while t.ee.pc == CODE + 8 {
        t.step(1);
        waited += 1;
        assert!(waited < 100);
    }
    assert!(waited > 5, "QMFC2.I waited for the program ({waited} cycles)");
    assert!(!t.bus.vu0.running);
    assert_eq!(t.ee.gpr[2], floats(1.0, 1.0, 1.0, 2.0));
}

#[test]
fn ctc2_i_waits_for_the_m_bit_and_macro_ops_wait_for_the_end() {
    let mut t = T::new(&[
        addiu(1, 0, 0x20), ctc2(1, 27), // CMSAR0 = pair 0x20
        VCALLMSR,
        ctc2(1, 5) | INTERLOCK,          // waits for the M bit
        cop2(0x28, 0xF, 0, 0, 6),        // VADD vf6, vf0, vf0: waits for the end
        NOP,
    ]);
    let mbit = 1 << 29;
    vu0_program(&mut t, 0x20, &[
        (VNOPU, VNOPL), (VNOPU, VNOPL), (VNOPU, VNOPL),
        (VNOPU | mbit, VNOPL),
        (VNOPU, VNOPL), (VNOPU, VNOPL), (VNOPU, VNOPL), (VNOPU, VNOPL),
        (VNOPU | VEBIT, VNOPL), (VNOPU, VNOPL),
    ]);
    t.step(3);
    assert!(t.bus.vu0.running);
    let mut n = 0;
    while t.ee.pc == CODE + 12 { t.step(1); n += 1; }
    assert!(t.bus.vu0.m_passed && t.bus.vu0.running, "CTC2.I went on after the M bit ({n} cycles), before the end");
    assert_eq!(t.bus.vu0.vi[5], 0x20);
    while t.ee.pc == CODE + 16 { t.step(1); }
    assert!(!t.bus.vu0.running, "VADD waited for the program to end");
    assert_eq!(t.bus.vu0.vf[6], [0, 0, 0, 0x4000_0000]);
}

#[test]
fn bc2_branches_on_vu0_running() {
    let mut t = T::new(&[
        vcallms(0),
        (0x12 << 26) | (8 << 21) | (1 << 16) | 2, // BC2T +2: VU0 is running
        NOP,
        addiu(1, 0, 1), // skipped
        addiu(2, 0, 1),
    ]);
    vu0_program(&mut t, 0, &[(VNOPU, VNOPL), (VNOPU, VNOPL), (VNOPU | VEBIT, VNOPL), (VNOPU, VNOPL)]);
    t.step(4);
    assert_eq!((t.r(1), t.r(2)), (0, 1));
}

#[test]
fn vu_memory_on_the_ee_bus() {
    let mut bus = Bus::new(vec![]);
    bus.write32(0x1100_0010, 0x1234);
    assert_eq!(bus.read32(0x1100_1010), 0x1234, "VU0 micro memory repeats every 4 KB");
    assert_eq!(bus.vu0.code[0x10], 0x34);
    bus.write32(0x1100_4020, 0x5678);
    assert_eq!(bus.read32(0x1100_7020), 0x5678, "and so does its data memory");
    assert_eq!(bus.vu0.load(2, &None)[0], 0x5678);
    bus.write32(0x1100_BFFC, 0xAAAA);
    assert_eq!(bus.vu1.code[0x3FFC], 0xAA, "VU1 micro memory: 16 KB");
    bus.write128(0x1100_C000 + 0x3FF0, 7);
    assert_eq!(bus.vu1.load(0x3FF, &None), [7, 0, 0, 0]);
}

#[test]
fn ctc2_cmsar1_starts_vu1() {
    let mut t = T::new(&[addiu(1, 0, 8), ctc2(1, 31), cfc2(2, 29)]);
    for (n, (u, l)) in [(VNOPU, 0x8000_0000 | (5 << 16) | (5 << 6) | 0x32), (VNOPU | VEBIT, VNOPL), (VNOPU, VNOPL)].iter().enumerate() {
        t.bus.write32(0x1100_8000 + 64 + 8 * n as u32, *l);
        t.bus.write32(0x1100_8000 + 64 + 8 * n as u32 + 4, *u);
    }
    t.step(3);
    assert_eq!(t.r(2) & 0x100, 0x100, "VPU-STAT says VU1 is busy");
    t.step(5);
    assert!(!t.bus.vu1.running);
    assert_eq!(t.bus.vu1.vi[5], 5, "VU1 ran IADDI vi5, vi0, 5");
}

// ---- the TLB -----------------------------------------------------------------------------

/// Put a TLB entry straight in, and clear ERL/BEV so KUSEG goes through the TLB and exceptions
/// go to RAM.
fn map(t: &mut T, n: usize, pagemask: u32, entryhi: u32, lo0: u32, lo1: u32) {
    t.ee.cop0.tlb[n] = TlbEntry { pagemask, entryhi, entrylo0: lo0, entrylo1: lo1 };
    t.bus.tlb.rebuild(&t.ee.cop0.tlb, t.ee.cop0.regs[ENTRYHI]);
    t.ee.cop0.regs[STATUS] = 0;
}

/// EntryLo for physical address `pa`: valid, dirty, global.
fn lo(pa: u32) -> u32 { (pa >> 12) << 6 | 0b111 }

#[test]
fn a_tlb_entry_maps_an_even_and_an_odd_page() {
    // virtual 0x0001_0000 -> physical 0x0020_0000, 0x0001_1000 -> 0x0030_0000
    let mut t = T::new(&[lui(1, 1), lw(2, 1, 4), lw(3, 1, 0x1008), addiu(4, 0, 9), sw(4, 1, 0x10)]);
    map(&mut t, 5, 0, 0x0001_0000, lo(0x20_0000), lo(0x30_0000));
    t.bus.write32(0x8020_0004, 0xAAAA);
    t.bus.write32(0x8030_0008, 0xBBBB);
    t.step(5);
    assert_eq!(t.r(2), 0xAAAA);
    assert_eq!(t.r(3), 0xBBBB);
    assert_eq!(t.bus.read32(0x8020_0010), 9);
}

#[test]
fn big_pages_map_big_pieces() {
    // a 1 MB page pair at virtual 0x4000_0000: the odd page starts 1 MB in
    let mut t = T::new(&[lui(1, 0x4010), lw(2, 1, 0x1234)]);
    map(&mut t, 0, 0xFF << 13, 0x4000_0000, lo(0x0), lo(0x0100_0000));
    t.bus.write32(0x8100_1234, 0x5151);
    t.step(2);
    assert_eq!(t.r(2), 0x5151);
}

#[test]
fn a_tlb_miss_goes_to_the_refill_vector() {
    let mut t = T::new(&[lui(1, 0x0123), lw(2, 1, 0x4568)]);
    map(&mut t, 0, 0, 0x0001_0000, lo(0), lo(0));
    t.ee.cop0.regs[ENTRYHI] = 0x42; // ASID 0x42 stays
    t.step(2);
    assert_eq!(t.ee.pc, 0x8000_0000, "TLB refill has its own vector");
    let r = &t.ee.cop0.regs;
    assert_eq!(r[CAUSE] & 0x7C, 2 << 2, "TLBL");
    assert_eq!(r[BADVADDR], 0x0123_4568);
    assert_eq!(r[EPC], CODE + 4);
    assert_eq!(r[ENTRYHI], 0x0123_4000 | 0x42, "VPN2 of the address, ASID kept");
    assert_eq!(r[CONTEXT], (0x0123_4568 >> 13) << 4, "BadVPN2");
    assert_eq!(t.r(2), 0, "nothing loaded");
}

#[test]
fn a_store_miss_is_tlbs_and_a_miss_inside_a_handler_uses_the_common_vector() {
    let mut t = T::new(&[lui(1, 0x0123), sw(1, 1, 0)]);
    map(&mut t, 0, 0, 0x0001_0000, lo(0), lo(0));
    t.ee.cop0.regs[STATUS] = STATUS_EXL;
    t.step(2);
    assert_eq!(t.ee.pc, 0x8000_0180);
    assert_eq!(t.ee.cop0.regs[CAUSE] & 0x7C, 3 << 2, "TLBS");
}

#[test]
fn an_invalid_page_and_a_read_only_page() {
    // even page valid but not dirty; odd page not valid
    let mut t = T::new(&[lui(1, 1), lw(2, 1, 0), sw(2, 1, 0)]);
    map(&mut t, 0, 0, 0x0001_0000, lo(0x20_0000) & !0b100, 0b001);
    t.step(3);
    assert_eq!(t.ee.pc, 0x8000_0180, "TLB modified goes to the common vector");
    assert_eq!(t.ee.cop0.regs[CAUSE] & 0x7C, 1 << 2, "Mod");
    assert_eq!(t.ee.cop0.regs[EPC], CODE + 8);
    let mut t = T::new(&[lui(1, 1), lw(2, 1, 0x1000)]);
    map(&mut t, 0, 0, 0x0001_0000, lo(0x20_0000), 0b001);
    t.step(2);
    assert_eq!(t.ee.pc, 0x8000_0180, "an invalid entry isn't a refill");
    assert_eq!(t.ee.cop0.regs[CAUSE] & 0x7C, 2 << 2);
}

#[test]
fn the_scratchpad_entry_maps_all_16k() {
    // the way the BIOS does it: PageMask 0, S bit on EntryLo0
    let mut t = T::new(&[lui(1, 0x7000), addiu(2, 0, 5), sw(2, 1, 0x3FF0), lw(3, 1, 0x3FF0)]);
    map(&mut t, 0, 0, 0x7000_0000, 0x8000_0007, 7);
    t.step(4);
    assert_eq!(t.r(3), 5);
    assert_eq!(&t.bus.scratch[0x3FF0..0x3FF4], &5u32.to_le_bytes());
    assert_eq!(t.bus.read32(0x8000_3FF0), 0, "not RAM");
}

#[test]
fn erl_leaves_kuseg_unmapped() {
    let mut t = T::new(&[lui(1, 0x0002), lw(2, 1, 0x10)]);
    t.bus.write32(0x8002_0010, 0x77);
    t.ee.cop0.regs[STATUS] = STATUS_ERL;
    t.step(2);
    assert_eq!(t.r(2), 0x77);
}

#[test]
fn entries_without_g_belong_to_one_asid() {
    let mtc0 = |rt: u32, rd: usize| i_op(0x10, 4, rt, 0) | (rd as u32) << 11;
    // ASID 5's mapping, then switch to ASID 6 and try again
    let mut t = T::new(&[lui(1, 1), lw(2, 1, 0), addiu(3, 0, 6), mtc0(3, ENTRYHI), lw(4, 1, 0)]);
    map(&mut t, 0, 0, 0x0001_0005, lo(0x20_0000) & !1, lo(0x20_0000) & !1);
    t.ee.cop0.regs[ENTRYHI] = 5;
    t.bus.tlb.rebuild(&t.ee.cop0.tlb, 5);
    t.bus.write32(0x8020_0000, 0x99);
    t.step(5);
    assert_eq!(t.r(2), 0x99);
    assert_eq!(t.ee.pc, 0x8000_0000, "ASID 6 misses");
}

#[test]
fn tlbwr_writes_between_wired_and_47() {
    let mtc0 = |rt: u32, rd: usize| i_op(0x10, 4, rt, 0) | (rd as u32) << 11;
    let mut t = T::new(&[addiu(1, 0, 40), mtc0(1, WIRED), lui(2, 0x0005), mtc0(2, ENTRYHI), addiu(3, 0, 7), mtc0(3, ENTRYLO0), 0x4200_0006]);
    t.step(7);
    let n = t.ee.cop0.tlb.iter().position(|e| e.entryhi == 0x0005_0000).expect("written somewhere");
    assert!((40..48).contains(&n), "entry {n}");
}

#[test]
fn the_shift_amount_register_keeps_a_byte_count_of_4_bits() {
    // MTSA r1, then MFSA r2, for each value (ps2autotests cpu/ee_simd/funnel)
    for (v, back) in [(0u64, 0u64), (1, 1), (8, 8), (16, 0), (0xFFFF, 0xF)] {
        let mut t = T::new(&[r_op(0x29, 1, 0, 0, 0), r_op(0x28, 0, 0, 2, 0)]);
        t.ee.gpr[1] = v as u128;
        t.step(2);
        assert_eq!(t.ee.gpr[2] as u64, back, "mtsa {v:#x}");
    }
    // MTSAH r0, 3 is 3 halfwords: 6 bytes
    let mut t = T::new(&[i_op(0x01, 0, 0x19, 3), r_op(0x28, 0, 0, 2, 0)]);
    t.step(2);
    assert_eq!(t.ee.gpr[2], 6);
}

#[test]
fn the_performance_counters_count_cycles_in_the_modes_asked() {
    // ps2autotests cpu/ee_cop0/performance
    let mtps = |rt: u32, spec: u32| 0x4080_C800 | rt << 16 | spec << 1;
    let mfps = |rt: u32, spec: u32| 0x4000_C800 | rt << 16 | spec << 1;
    let mtpc = |rt: u32, spec: u32| 0x4080_C801 | rt << 16 | spec << 1;
    let mfpc = |rt: u32, spec: u32| 0x4000_C801 | rt << 16 | spec << 1;
    let mut t = T::new(&[
        mtps(1, 0), mfps(2, 31),  // PCCR = 0x7FFFFFFF: only some bits stay; any specifier reads it
        mtps(3, 5), mfps(4, 0),   // writing through specifier 5 does nothing
        mtpc(0, 30), mtpc(0, 31), // PCR0 = PCR1 = 0 (even specifiers are PCR0, odd PCR1)
        mtps(5, 0),               // count: counter 0 cycles in every mode, counter 1 nothing
        0, 0, 0,
        mfpc(6, 0), mfpc(7, 1),
    ]);
    t.ee.gpr[1] = 0x7FFF_FFFF;
    t.ee.gpr[3] = 0x1234;
    // CTE, counter 0: EXL|K|S|U and processor cycles; counter 1: modes off, processor cycles
    t.ee.gpr[5] = 1 << 31 | 0x1E | 1 << 5 | 1 << 15;
    t.step(12);
    assert_eq!(t.ee.gpr[2] as u32, 0x000F_FBFE);
    assert_eq!(t.ee.gpr[4] as u32, 0x000F_FBFE);
    assert!(t.ee.gpr[6] as u32 >= 4, "counter 0 counted");
    assert_eq!(t.ee.gpr[7], 0, "counter 1 didn't");
}

#[test]
fn pdivbw_divides_each_word_by_a_halfword() {
    // ps2autotests cpu/ee_simd/muldiv: 53 / 2, 0 / 0, -1 / 0 and 0x80000000 / -1 side by side
    let mut t = T::new(&[mmi2(0x1D)]);
    t.ee.gpr[1] = 0x8000_0000_FFFF_FFFF_0000_0000_0000_0035;
    t.ee.gpr[2] = 0x0002;
    t.step(1);
    // words: 53/2 = 26 r 1, 0/2 = 0, -1/2 = 0 r -1, 0x80000000/2 = 0xC0000000
    assert_eq!(t.ee.lo, 0xC000_0000_0000_0000_0000_0000_0000_001A);
    assert_eq!(t.ee.hi, 0x0000_0000_FFFF_FFFF_0000_0000_0000_0001);
    let mut t = T::new(&[mmi2(0x1D)]);
    t.ee.gpr[1] = 0x8000_0000_FFFF_FFFF_0000_0000_0000_0035;
    t.ee.gpr[2] = 0; // dividing by 0
    t.step(1);
    assert_eq!(t.ee.lo, 0x0000_0001_0000_0001_FFFF_FFFF_FFFF_FFFF);
    assert_eq!(t.ee.hi, 0x8000_0000_FFFF_FFFF_0000_0000_0000_0035);
    let mut t = T::new(&[mmi2(0x1D)]);
    t.ee.gpr[1] = 0x8000_0000;
    t.ee.gpr[2] = 0xFFFF; // -1
    t.step(1);
    assert_eq!(t.ee.lo as u32, 0x8000_0000);
    assert_eq!(t.ee.hi as u32, 0);
}

#[test]
fn halfword_pair_multiplies_leave_the_odd_product_in_hi_and_lo() {
    // every halfword -1 times -1: each product is 1
    let ones = u128::MAX;
    let mut t = T::new(&[mmi2(0x11)]); // PHMADH
    t.ee.gpr[1] = ones;
    t.ee.gpr[2] = ones;
    t.step(1);
    assert_eq!(t.ee.gpr[3], 0x0000_0002_0000_0002_0000_0002_0000_0002);
    assert_eq!(t.ee.lo, 0x0000_0001_0000_0002_0000_0001_0000_0002);
    let mut t = T::new(&[mmi2(0x15)]); // PHMSBH: the odd product inverted
    t.ee.gpr[1] = ones;
    t.ee.gpr[2] = ones;
    t.step(1);
    assert_eq!(t.ee.gpr[3], 0);
    assert_eq!(t.ee.hi, 0xFFFF_FFFE_0000_0000_FFFF_FFFE_0000_0000);
}

#[test]
fn pext5_and_ppac5_unpack_and_pack_1555_colours() {
    // alpha set, blue 0x1F, green 0x10, red 0x01
    let w: u128 = (1 << 15) | (0x1F << 10) | (0x10 << 5) | 0x01;
    let spread = mmi_result(mmi0(0x1E), 0, w);
    assert_eq!(spread as u32, 0x80F8_8008);
    assert_eq!(mmi_result(mmi0(0x1F), 0, spread) as u32, w as u32);
}

#[test]
fn pmaddw_adds_word_products_to_hi_lo() {
    let mut t = T::new(&[mmi2(0x00)]);
    t.ee.hi = 0x89AB_CDEF;
    t.ee.lo = 0x9ABC_DEF0;
    t.ee.gpr[1] = u128::MAX; // -1
    t.ee.gpr[2] = u128::MAX; // -1
    t.step(1);
    assert_eq!(t.ee.gpr[3] as u64, 0x89AB_CDEF_9ABC_DEF1);
    assert_eq!(t.ee.lo as u64, 0xFFFF_FFFF_9ABC_DEF1);
    assert_eq!(t.ee.hi as u64, 0xFFFF_FFFF_89AB_CDEF);
}

#[test]
fn traps_fire_only_when_their_compare_holds() {
    // (funct or REGIMM code, rs value, rt value or immediate, traps?)
    let special = [
        (0x34, 5u64, 5u64, true), (0x34, 5, 6, false), // TEQ (libgcc's divide-by-zero check)
        (0x36, 5, 6, true), (0x36, 5, 5, false),      // TNE
        (0x30, -1i64 as u64, 0, false), (0x31, -1i64 as u64, 0, true), // TGE signed / TGEU
        (0x32, -1i64 as u64, 0, true), (0x33, -1i64 as u64, 0, false), // TLT signed / TLTU
    ];
    for (f, a, b, traps) in special {
        let mut t = T::new(&[r_op(f, 1, 2, 0, 0)]);
        t.ee.cop0.regs[STATUS] = 0;
        t.ee.gpr[1] = a as u128;
        t.ee.gpr[2] = b as u128;
        t.step(1);
        assert_eq!(t.ee.pc == 0x8000_0180, traps, "funct {f:#x} {a:#x} {b:#x}");
        if traps { assert_eq!((t.ee.cop0.regs[CAUSE] >> 2) & 31, 13); assert_eq!(t.ee.cop0.regs[EPC], CODE); }
    }
    // TEQI r1, -1 / TNEI / TLTIU with -1 as a huge unsigned number
    for (code, a, imm, traps) in [(0x0C, -1i64 as u64, -1, true), (0x0E, 7, 7, false), (0x0B, 5, -1, true), (0x0A, 5, -1, false)] {
        let mut t = T::new(&[i_op(0x01, 1, code, imm)]);
        t.ee.cop0.regs[STATUS] = 0;
        t.ee.gpr[1] = a as u128;
        t.step(1);
        assert_eq!(t.ee.pc == 0x8000_0180, traps, "regimm {code:#x} {a:#x} {imm}");
    }
}

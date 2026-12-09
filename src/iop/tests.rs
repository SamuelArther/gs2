//! IOP CPU tests. Each one puts a few hand-assembled instructions in IOP RAM, runs them, and
//! checks the answer against what the R3000A (and psx-spx's notes on it) say should happen.

use super::*;
use crate::bus::Bus;

// ---- a tiny assembler ----------------------------------------------------------------------

fn r_op(funct: u32, rs: u32, rt: u32, rd: u32, sa: u32) -> u32 { (rs << 21) | (rt << 16) | (rd << 11) | (sa << 6) | funct }
fn i_op(op: u32, rs: u32, rt: u32, imm: i32) -> u32 { (op << 26) | (rs << 21) | (rt << 16) | (imm as u32 & 0xFFFF) }

fn addiu(rt: u32, rs: u32, imm: i32) -> u32 { i_op(0x09, rs, rt, imm) }
fn ori(rt: u32, rs: u32, imm: i32) -> u32 { i_op(0x0D, rs, rt, imm) }
fn lui(rt: u32, imm: i32) -> u32 { i_op(0x0F, 0, rt, imm) }
fn lw(rt: u32, base: u32, off: i32) -> u32 { i_op(0x23, base, rt, off) }
fn lb(rt: u32, base: u32, off: i32) -> u32 { i_op(0x20, base, rt, off) }
fn lhu(rt: u32, base: u32, off: i32) -> u32 { i_op(0x25, base, rt, off) }
fn lwl(rt: u32, base: u32, off: i32) -> u32 { i_op(0x22, base, rt, off) }
fn lwr(rt: u32, base: u32, off: i32) -> u32 { i_op(0x26, base, rt, off) }
fn sw(rt: u32, base: u32, off: i32) -> u32 { i_op(0x2B, base, rt, off) }
fn swl(rt: u32, base: u32, off: i32) -> u32 { i_op(0x2A, base, rt, off) }
fn swr(rt: u32, base: u32, off: i32) -> u32 { i_op(0x2E, base, rt, off) }
fn beq(rs: u32, rt: u32, off: i32) -> u32 { i_op(0x04, rs, rt, off) }
fn bltzal(rs: u32, off: i32) -> u32 { i_op(0x01, rs, 0x10, off) }
fn jal(target: u32) -> u32 { (0x03 << 26) | ((target >> 2) & 0x03FF_FFFF) }
fn jr(rs: u32) -> u32 { r_op(0x08, rs, 0, 0, 0) }
fn addu(rd: u32, rs: u32, rt: u32) -> u32 { r_op(0x21, rs, rt, rd, 0) }
fn add(rd: u32, rs: u32, rt: u32) -> u32 { r_op(0x20, rs, rt, rd, 0) }
fn div(rs: u32, rt: u32) -> u32 { r_op(0x1A, rs, rt, 0, 0) }
fn divu(rs: u32, rt: u32) -> u32 { r_op(0x1B, rs, rt, 0, 0) }
fn mult(rs: u32, rt: u32) -> u32 { r_op(0x18, rs, rt, 0, 0) }
fn mfhi(rd: u32) -> u32 { r_op(0x10, 0, 0, rd, 0) }
fn mflo(rd: u32) -> u32 { r_op(0x12, 0, 0, rd, 0) }
fn mfc0(rt: u32, rd: u32) -> u32 { (0x10 << 26) | (rt << 16) | (rd << 11) }
fn mtc0(rt: u32, rd: u32) -> u32 { (0x10 << 26) | (4 << 21) | (rt << 16) | (rd << 11) }
const RFE: u32 = 0x4200_0010;
const NOP: u32 = 0;
const SYSCALL: u32 = 0x0C;

/// Code goes here: IOP RAM address 0x1000, seen through KSEG0.
const CODE: u32 = 0x8000_1000;
/// A spare bit of IOP RAM for loads and stores.
const DATA: u32 = 0x8000_8000;

struct T { iop: Iop, bus: Bus }

impl T {
    fn new(code: &[u32]) -> T {
        let mut bus = Bus::new(vec![]);
        bus.iop_io.verbose = false;
        for (i, op) in code.iter().enumerate() { bus.iop_write32(CODE + 4 * i as u32, *op); }
        let mut iop = Iop::new();
        iop.set_pc(CODE);
        iop.sr = 0; // exceptions to RAM, interrupts off
        T { iop, bus }
    }
    fn run(&mut self, n: usize) { for _ in 0..n { self.iop.step(&mut self.bus).unwrap(); } }
    fn r(&self, r: usize) -> u32 { self.iop.regs[r] }
}

// ---- load delay slots ----------------------------------------------------------------------

#[test]
fn a_load_lands_one_instruction_late() {
    let mut t = T::new(&[
        lui(8, 0x8000), ori(8, 8, 0x8000), // t0 = DATA
        addiu(9, 0, 1),                    // t1 = 1
        lw(9, 8, 0),                       // t1 = [DATA] = 0x1234, but not yet...
        addu(10, 9, 0),                    // t2 = t1: still sees the old 1
        addu(11, 9, 0),                    // t3 = t1: now sees 0x1234
    ]);
    t.bus.iop_write32(DATA, 0x1234);
    t.run(6);
    assert_eq!(t.r(10), 1, "the delay slot sees the old value");
    assert_eq!(t.r(11), 0x1234);
}

#[test]
fn writing_the_register_in_the_delay_slot_beats_the_load() {
    let mut t = T::new(&[
        lui(8, 0x8000), ori(8, 8, 0x8000),
        lw(9, 8, 0),
        addiu(9, 0, 7), // the delay slot writes t1 itself: the load's value never shows up
        addu(10, 9, 0),
    ]);
    t.bus.iop_write32(DATA, 0x1234);
    t.run(5);
    assert_eq!(t.r(9), 7);
    assert_eq!(t.r(10), 7);
}

#[test]
fn two_loads_in_a_row_into_one_register_only_the_second_lands() {
    let mut t = T::new(&[
        lui(8, 0x8000), ori(8, 8, 0x8000),
        lw(9, 8, 0),
        lw(9, 8, 4),
        addu(10, 9, 0), // sees neither: the first was cancelled, the second isn't in yet
        addu(11, 9, 0),
    ]);
    t.bus.iop_write32(DATA, 0x1111);
    t.bus.iop_write32(DATA + 4, 0x2222);
    t.run(6);
    assert_eq!(t.r(10), 0);
    assert_eq!(t.r(11), 0x2222);
}

#[test]
fn lwl_lwr_merge_with_a_load_still_in_flight() {
    // the classic unaligned load "lwr t1, 0(t0); lwl t1, 3(t0)": the second one has to see the
    // first one's result even though it hasn't landed yet
    let mut t = T::new(&[
        lui(8, 0x8000), ori(8, 8, 0x8001), // t0 = DATA + 1 (not lined up)
        lwr(9, 8, 0),
        lwl(9, 8, 3),
        NOP,
        addu(10, 9, 0),
    ]);
    t.bus.iop_write32(DATA, 0x4433_2211);
    t.bus.iop_write32(DATA + 4, 0x8877_6655);
    t.run(6);
    assert_eq!(t.r(10), 0x5544_3322);
}

#[test]
fn swl_swr_store_an_unaligned_word() {
    let mut t = T::new(&[
        lui(8, 0x8000), ori(8, 8, 0x8001),
        lui(9, 0xAABB), ori(9, 9, 0xCCDD),
        swr(9, 8, 0),
        swl(9, 8, 3),
    ]);
    t.run(6);
    assert_eq!(t.bus.iop_read32(DATA), 0xBBCC_DD00);
    assert_eq!(t.bus.iop_read32(DATA + 4), 0x0000_00AA);
}

#[test]
fn byte_and_halfword_loads_sign_and_zero_extend() {
    let mut t = T::new(&[lui(8, 0x8000), ori(8, 8, 0x8000), lb(9, 8, 0), lhu(10, 8, 2), NOP]);
    t.bus.iop_write32(DATA, 0xF00D_0080);
    t.run(5);
    assert_eq!(t.r(9), 0xFFFF_FF80);
    assert_eq!(t.r(10), 0xF00D);
}

#[test]
fn mfc0_has_a_load_delay_too() {
    let mut t = T::new(&[mfc0(9, 15), addu(10, 9, 0), addu(11, 9, 0)]);
    t.run(3);
    assert_eq!(t.r(10), 0);
    assert_eq!(t.r(11), IOP_PRID, "the PS2's IOP says 0x1F");
}

// ---- branches ------------------------------------------------------------------------------

#[test]
fn branch_delay_slot_runs_before_the_jump() {
    let mut t = T::new(&[
        beq(0, 0, 2),     // to CODE + 12
        addiu(8, 0, 1),   // delay slot: runs
        addiu(9, 0, 1),   // skipped
        addiu(10, 0, 1),  // lands here
    ]);
    t.run(3);
    assert_eq!((t.r(8), t.r(9), t.r(10)), (1, 0, 1));
}

#[test]
fn jal_links_past_the_delay_slot_and_jr_comes_back() {
    let mut t = T::new(&[
        jal(CODE + 0x20), NOP, addiu(9, 0, 5), NOP,
        NOP, NOP, NOP, NOP,
        jr(31), addiu(8, 0, 3), // at CODE + 0x20
    ]);
    t.run(5);
    assert_eq!(t.r(31), CODE + 8);
    assert_eq!(t.r(8), 3);
    assert_eq!(t.r(9), 5);
}

#[test]
fn bltzal_links_even_when_it_doesnt_branch() {
    let mut t = T::new(&[addiu(8, 0, 1), bltzal(8, 10), NOP, addiu(9, 0, 1)]);
    t.run(4);
    assert_eq!(t.r(31), CODE + 12, "ra written although 1 isn't < 0");
    assert_eq!(t.r(9), 1, "and it didn't branch");
}

// ---- maths ---------------------------------------------------------------------------------

#[test]
fn divide_by_zero_and_the_one_overflowing_divide() {
    let mut t = T::new(&[
        addiu(8, 0, -7), div(8, 0), mfhi(9), mflo(10),
        addiu(8, 0, 7), divu(8, 0), mfhi(11), mflo(12),
        lui(13, 0x8000), addiu(14, 0, -1), div(13, 14), mfhi(15), mflo(16),
    ]);
    t.run(13);
    assert_eq!((t.r(9), t.r(10)), (-7i32 as u32, 1), "negative / 0: lo = 1, hi = the number");
    assert_eq!((t.r(11), t.r(12)), (7, 0xFFFF_FFFF), "unsigned / 0: lo = all 1s");
    assert_eq!((t.r(15), t.r(16)), (0, 0x8000_0000), "-2^31 / -1");
}

#[test]
fn mult_gives_64_bits() {
    let mut t = T::new(&[addiu(8, 0, -2), lui(9, 0x4000), mult(8, 9), mfhi(10), mflo(11)]);
    t.run(5);
    assert_eq!((t.r(10), t.r(11)), (0xFFFF_FFFF, 0x8000_0000));
}

// ---- exceptions ----------------------------------------------------------------------------

#[test]
fn add_overflow_traps_and_leaves_the_register_alone() {
    let mut t = T::new(&[lui(8, 0x7FFF), ori(8, 8, 0xFFFF), addiu(10, 0, 9), add(10, 8, 8)]);
    t.run(4);
    assert_eq!(t.r(10), 9);
    assert_eq!(t.iop.pc, 0x8000_0080);
    assert_eq!((t.iop.cause >> 2) & 31, Exception::Overflow as u32);
    assert_eq!(t.iop.epc, CODE + 12);
}

#[test]
fn exception_in_a_delay_slot_points_epc_at_the_branch() {
    let mut t = T::new(&[beq(0, 0, 4), SYSCALL]);
    t.run(2);
    assert_eq!(t.iop.pc, 0x8000_0080);
    assert_eq!(t.iop.epc, CODE, "EPC = the branch, so it runs again");
    assert_ne!(t.iop.cause & (1 << 31), 0, "BD: it was in a delay slot");
    assert_ne!(t.iop.cause & (1 << 30), 0, "BT: the branch was taken");
}

#[test]
fn boot_exception_vector_is_in_the_bios_and_rfe_pops_the_mode_stack() {
    let mut t = T::new(&[SYSCALL]);
    t.iop.sr = SR_BEV | 0b01; // interrupts on, kernel mode
    t.run(1);
    assert_eq!(t.iop.pc, 0xBFC0_0180);
    assert_eq!(t.iop.sr & 0x3F, 0b0100, "pushed: current = off, previous = what it was");
    // come back with RFE
    t.bus.iop_write32(CODE + 0x100, RFE);
    t.iop.set_pc(CODE + 0x100);
    t.run(1);
    assert_eq!(t.iop.sr & 0x3F, 0b0001);
}

#[test]
fn an_interrupt_needs_i_stat_i_mask_i_ctrl_and_status() {
    let mut t = T::new(&[NOP, NOP, NOP, NOP]);
    t.iop.sr = 0x401; // IEc + interrupt line 0 unmasked
    t.bus.iop_io.raise(crate::iop::io::IRQ_VBLANK_START);
    t.bus.iop_write32(0x1F80_1074, 1);
    t.run(1);
    assert_eq!(t.iop.pc, CODE + 4, "I_CTRL is still off");
    t.bus.iop_write32(0x1F80_1078, 1);
    t.run(1);
    assert_eq!(t.iop.pc, 0x8000_0080);
    assert_eq!((t.iop.cause >> 2) & 31, 0);
    assert_ne!(t.iop.cause & CAUSE_INT, 0);
    assert_eq!(t.iop.epc, CODE + 4, "the interrupted instruction runs again afterwards");
}

#[test]
fn cache_isolation_swallows_stores() {
    let mut t = T::new(&[lui(8, 1), mtc0(8, 12), sw(8, 0, 0x100), mtc0(0, 12), sw(8, 0, 0x104)]);
    t.run(5);
    assert_eq!(t.bus.iop_read32(0x100), 0, "isolated: went to the (pretend) cache");
    assert_eq!(t.bus.iop_read32(0x104), 0x1_0000);
}

#[test]
fn an_unknown_instruction_stops_with_the_iops_pc() {
    let mut t = T::new(&[NOP, 0xFC00_0000]);
    t.run(1);
    let stop = t.iop.step(&mut t.bus).unwrap_err();
    assert_eq!(stop, Stop::Iop { pc: CODE + 4, op: 0xFC00_0000, what: "primary opcode 0x3f".into() });
    assert_eq!(t.iop.pc, CODE + 4, "sitting on the instruction it couldn't run");
}

// ---- the IOP's memory map ------------------------------------------------------------------

#[test]
fn iop_sees_its_ram_mirrored_the_bios_and_its_scratchpad() {
    let mut rom = vec![0u8; 8];
    rom[..4].copy_from_slice(&0x3C08_BFC0u32.to_le_bytes());
    let mut bus = Bus::new(rom);
    bus.iop_io.verbose = false;
    bus.iop_write32(0x8000_0010, 0xCAFE);
    assert_eq!(bus.iop_read32(0xA000_0010), 0xCAFE, "KSEG1 = the same RAM");
    assert_eq!(bus.iop_read32(0x0060_0010), 0xCAFE, "2 MB repeats up to 8 MB");
    assert_eq!(bus.read32(0xBC00_0010), 0xCAFE, "and the EE can see it at 0x1C000000");
    assert_eq!(bus.iop_read32(0xBFC0_0000), 0x3C08_BFC0, "the IOP boots from the same ROM");
    bus.iop_write32(0x1F80_0004, 0xBEEF);
    assert_eq!(bus.iop_read32(0x9F80_0004), 0xBEEF, "1 KB scratchpad, through KSEG0 too");
    assert_eq!(bus.iop_read32(0x0000_0004), 0, "scratchpad isn't RAM");
}

#[test]
fn the_iop_starts_at_the_reset_vector_and_reads_prid() {
    // the BIOS's very first job: tell the two CPUs apart by PRId
    let mut rom = Vec::new();
    for op in [mfc0(8, 15), NOP, addu(9, 8, 0)] { rom.extend(op.to_le_bytes()); }
    let mut bus = Bus::new(rom);
    let mut iop = Iop::new();
    for _ in 0..3 { iop.step(&mut bus).unwrap(); }
    assert_eq!(iop.regs[9], 0x1F);
    assert_eq!(iop.pc, 0xBFC0_000C);
}

// ---- a host's TTY ----------------------------------------------------------------------------

/// A program that writes 6 bytes to stdout through a linked IOMAN import stub, whose `write`
/// (like the BIOS's own TTY's) says it wrote none; the count comes back in s0.
fn write_to_stdout(host_tty: bool) -> u32 {
    let mut t = T::new(&[
        addiu(4, 0, 1),     // fd 1
        addiu(5, 0, 0x800), // the text
        jal(0x8000_051C),   // write(1, text, 6)
        addiu(6, 0, 6),
        addu(16, 2, 0),     // s0 = what it says it wrote
    ]);
    // the import table: "ioman" #4, then #7 (write), already linked to functions at 0x4000/0x4100
    let table: [u32; 9] = [0x41E0_0000, 0, 0x0101, u32::from_le_bytes(*b"ioma"), u32::from_le_bytes(*b"n\0\0\0"),
        0x0800_1000, 0x2400_0004, 0x0800_1040, 0x2400_0007];
    for (i, w) in table.iter().enumerate() { t.bus.iop_write32(0x8000_0500 + 4 * i as u32, *w); }
    t.bus.iop_write32(0x8000_4100, jr(31));
    t.bus.iop_write32(0x8000_4104, addiu(2, 0, 0));
    for (i, c) in b"hello\n".iter().enumerate() { t.bus.iop_ram[0x800 + i] = *c; }
    t.iop.host_tty = host_tty;
    t.run(9);
    assert_eq!(t.bus.iop_io.console, "hello\n");
    t.r(16)
}

#[test]
fn with_a_host_tty_a_write_to_stdout_says_it_wrote_everything() {
    assert_eq!(write_to_stdout(false), 0, "the BIOS's TTY says it wrote nothing");
    assert_eq!(write_to_stdout(true), 6, "ps2link's says it wrote it all");
}

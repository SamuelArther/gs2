//! The Emotion Engine's main CPU: the R5900.
//!
//! It's a MIPS CPU (the same family as the PS1's and N64's) that speaks MIPS III plus a few
//! MIPS IV extras, with one big twist: its 32 registers are 128 bits wide, and it has a pile of
//! "multimedia" (MMI) instructions that treat a register as 4 x 32-bit, 8 x 16-bit or 16 x 8-bit
//! numbers side by side. Normal instructions only touch the low 64 bits of a register and leave
//! the top 64 bits alone.
//!
//! Like every MIPS, the instruction right after a jump or branch (the "delay slot") runs before
//! the jump actually happens.

mod cop0;
mod fpu;
mod mmi;
#[cfg(test)]
mod tests;

use crate::bus::Bus;
pub use cop0::Cop0;
use std::fmt;

/// Why the CPU had to stop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
    /// An instruction GS2 doesn't know how to run yet.
    Unknown { pc: u32, op: u32, what: String },
    /// The IOP (the PS2's second CPU) hit an instruction it can't run.
    Iop { pc: u32, op: u32, what: String },
}

impl fmt::Display for Stop {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Stop::Unknown { pc, op, what } => {
                write!(f, "unknown instruction {op:#010x} ({what}) at {pc:#010x}")
            }
            Stop::Iop { pc, op, what } => {
                write!(f, "the IOP hit an unknown instruction {op:#010x} ({what}) at {pc:#010x}")
            }
        }
    }
}

/// The reasons the CPU can jump to its exception handler (the numbers go in COP0 Cause).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exception {
    Interrupt = 0,
    LoadAddress = 4,
    StoreAddress = 5,
    Syscall = 8,
    Break = 9,
    Overflow = 12,
}

pub struct Ee {
    /// The 32 general registers, 128 bits each. r0 is always 0.
    pub gpr: [u128; 32],
    /// The instruction that runs next.
    pub pc: u32,
    /// The one after that (different from pc + 4 when a branch was taken).
    next_pc: u32,
    /// The address of the instruction running right now.
    cur_pc: u32,
    /// The instruction running right now is in a branch's delay slot.
    in_delay: bool,
    /// The instruction that just ran was a branch or jump, so the next one is a delay slot.
    branched: bool,
    /// HI and LO, where multiply and divide put their answers. These are 128 bits too: the low
    /// half is the normal HI/LO, the high half is "HI1/LO1" for the R5900's second multiplier.
    pub hi: u128,
    pub lo: u128,
    /// The shift amount register, used by QFSRV (in bits).
    pub sa: u32,
    pub cop0: Cop0,
    /// FPU registers, its control/status register, and its accumulator (see `fpu.rs`).
    pub fpr: [u32; 32],
    pub fcr31: u32,
    pub fpu_acc: u32,
    /// VU0's registers, which the EE can reach as "COP2": 32 vector registers (4 floats each)
    /// and 32 integer/control registers. Only moving numbers in and out for now.
    pub vf: [u128; 32],
    pub vi: [u32; 32],
    /// How many instructions have run.
    pub steps: u64,
}

impl Default for Ee {
    fn default() -> Self { Ee::new() }
}

/// Sign-extend a 32-bit value to 64 bits ("make it a negative 64-bit number if bit 31 is set").
#[inline]
pub fn sext32(v: u32) -> u64 { v as i32 as i64 as u64 }

impl Ee {
    pub fn new() -> Ee {
        Ee {
            gpr: [0; 32],
            pc: 0xBFC0_0000,
            next_pc: 0xBFC0_0004,
            cur_pc: 0xBFC0_0000,
            in_delay: false,
            branched: false,
            hi: 0,
            lo: 0,
            sa: 0,
            cop0: Cop0::new(),
            fpr: [0; 32],
            fcr31: 0,
            fpu_acc: 0,
            // vf0 is always (0, 0, 0, 1.0)
            vf: std::array::from_fn(|n| if n == 0 { VF0 } else { 0 }),
            vi: [0; 32],
            steps: 0,
        }
    }

    /// Jump straight to an address (for tests and loaders): no delay slot pending.
    pub fn set_pc(&mut self, pc: u32) {
        self.pc = pc;
        self.next_pc = pc.wrapping_add(4);
        self.branched = false;
    }

    // ---- registers ---------------------------------------------------------------------------

    /// The low 64 bits of a register: what normal instructions see.
    #[inline]
    pub fn r(&self, r: usize) -> u64 { self.gpr[r] as u64 }

    /// Write the low 64 bits of a register, leaving the top 64 bits alone.
    #[inline]
    pub fn set(&mut self, r: usize, v: u64) {
        if r != 0 { self.gpr[r] = (self.gpr[r] & !(u64::MAX as u128)) | v as u128; }
    }

    /// Write all 128 bits of a register.
    #[inline]
    pub fn set128(&mut self, r: usize, v: u128) {
        if r != 0 { self.gpr[r] = v; }
    }

    fn set_hi_lo(&mut self, hi: u64, lo: u64) {
        self.hi = (self.hi & !(u64::MAX as u128)) | hi as u128;
        self.lo = (self.lo & !(u64::MAX as u128)) | lo as u128;
    }

    fn set_hi_lo1(&mut self, hi: u64, lo: u64) {
        self.hi = (self.hi & u64::MAX as u128) | (hi as u128) << 64;
        self.lo = (self.lo & u64::MAX as u128) | (lo as u128) << 64;
    }

    // ---- running -----------------------------------------------------------------------------

    /// Run one instruction (or take an interrupt instead).
    pub fn step(&mut self, bus: &mut Bus) -> Result<(), Stop> {
        self.steps += 1;
        self.cop0.tick();
        // Interrupts: the INTC is wired to interrupt line 0, the DMAC to line 1.
        // (Never right before a delay slot: the branch and its slot go together.)
        self.cop0.set_interrupt_lines(bus.io.int0(), bus.io.int1());
        if !self.branched && self.cop0.interrupt_pending() {
            self.cur_pc = self.pc;
            self.in_delay = false;
            self.exception(Exception::Interrupt);
            return Ok(());
        }

        let pc = self.pc;
        self.cur_pc = pc;
        self.in_delay = self.branched;
        self.branched = false;
        if pc & 3 != 0 {
            self.cop0.regs[cop0::BADVADDR] = pc;
            self.exception(Exception::LoadAddress);
            return Ok(());
        }
        let op = bus.read32(pc);
        let (next, delay) = (self.next_pc, self.in_delay);
        self.pc = self.next_pc;
        self.next_pc = self.pc.wrapping_add(4);
        let result = self.execute(op, bus);
        if result.is_err() {
            // put things back so the CPU is sitting *on* the instruction it couldn't run
            (self.pc, self.next_pc, self.branched) = (pc, next, delay);
        }
        result
    }

    /// Jump to the exception handler.
    pub fn exception(&mut self, why: Exception) {
        let c = &mut self.cop0;
        let status = c.regs[cop0::STATUS];
        // bits 2-6 of Cause say why; bit 31 says "it happened in a delay slot"
        let mut cause = (c.regs[cop0::CAUSE] & !0x7C) | ((why as u32) << 2);
        // EPC (where to come back to) is only saved if we weren't already handling an exception
        if status & cop0::STATUS_EXL == 0 {
            if self.in_delay {
                c.regs[cop0::EPC] = self.cur_pc.wrapping_sub(4);
                cause |= 1 << 31;
            } else {
                c.regs[cop0::EPC] = self.cur_pc;
                cause &= !(1 << 31);
            }
        }
        c.regs[cop0::CAUSE] = cause;
        c.regs[cop0::STATUS] = status | cop0::STATUS_EXL;
        // With BEV set (as it is at power on) the handlers are in the BIOS, otherwise in RAM.
        // The R5900 sends interrupts to their own handler (+0x200), everything else to +0x180.
        let base = if status & cop0::STATUS_BEV != 0 { 0xBFC0_0200 } else { 0x8000_0000 };
        let offset = if why == Exception::Interrupt { 0x200 } else { 0x180 };
        self.set_pc(base + offset);
    }

    fn unknown(&self, op: u32, what: impl Into<String>) -> Result<(), Stop> {
        Err(Stop::Unknown { pc: self.cur_pc, op, what: what.into() })
    }

    // ---- branches ----------------------------------------------------------------------------

    /// A branch: if `taken`, go to (delay slot address + offset * 4) after the delay slot.
    fn branch(&mut self, taken: bool, offset: u32) {
        if taken { self.next_pc = self.pc.wrapping_add(offset << 2); }
        self.branched = true;
    }

    /// A "branch likely": same, but when it isn't taken the delay slot is skipped completely.
    fn branch_likely(&mut self, taken: bool, offset: u32) {
        if taken {
            self.branch(true, offset);
        } else {
            self.set_pc(self.next_pc);
        }
    }

    fn jump(&mut self, target: u32) {
        self.next_pc = target;
        self.branched = true;
    }

    /// Where a "and link" instruction's return address points: after the delay slot.
    fn link_address(&self) -> u64 { sext32(self.cur_pc.wrapping_add(8)) }

    // ---- the instructions --------------------------------------------------------------------

    fn execute(&mut self, i: u32, bus: &mut Bus) -> Result<(), Stop> {
        let rs = ((i >> 21) & 31) as usize;
        let rt = ((i >> 16) & 31) as usize;
        // the 16-bit "immediate" number, sign-extended (for maths and addresses)
        let simm = i as u16 as i16 as i64 as u64;
        // and zero-extended (for AND/OR/XOR)
        let zimm = (i & 0xFFFF) as u64;
        let a = self.r(rs);
        let b = self.r(rt);

        match i >> 26 {
            0x00 => return self.special(i, bus),
            0x01 => return self.regimm(i),
            0x02 => self.jump((self.pc & 0xF000_0000) | ((i & 0x03FF_FFFF) << 2)),
            0x03 => {
                self.set(31, self.link_address());
                self.jump((self.pc & 0xF000_0000) | ((i & 0x03FF_FFFF) << 2));
            }
            0x04 => self.branch(a == b, simm as u32),
            0x05 => self.branch(a != b, simm as u32),
            0x06 => self.branch(a as i64 <= 0, simm as u32),
            0x07 => self.branch(a as i64 > 0, simm as u32),
            // ADDI: like ADDIU, but a signed overflow is an exception (and nothing gets written)
            0x08 => match (a as i32).checked_add(simm as i32) {
                Some(v) => self.set(rt, v as i64 as u64),
                None => self.exception(Exception::Overflow),
            },
            0x09 => self.set(rt, sext32((a as u32).wrapping_add(simm as u32))),
            0x0A => self.set(rt, ((a as i64) < simm as i64) as u64),
            0x0B => self.set(rt, (a < simm) as u64),
            0x0C => self.set(rt, a & zimm),
            0x0D => self.set(rt, a | zimm),
            0x0E => self.set(rt, a ^ zimm),
            0x0F => self.set(rt, sext32(i << 16)),
            0x10 => return self.cop0_op(i, bus),
            0x11 => return self.cop1_op(i),
            0x12 => return self.cop2_op(i, bus),
            0x14 => self.branch_likely(a == b, simm as u32),
            0x15 => self.branch_likely(a != b, simm as u32),
            0x16 => self.branch_likely(a as i64 <= 0, simm as u32),
            0x17 => self.branch_likely(a as i64 > 0, simm as u32),
            0x18 => match (a as i64).checked_add(simm as i64) {
                Some(v) => self.set(rt, v as u64),
                None => self.exception(Exception::Overflow),
            },
            0x19 => self.set(rt, a.wrapping_add(simm)),
            0x1C => return self.mmi(i),
            // CACHE and PREF: GS2 has no caches, so there's nothing to do
            0x2F | 0x33 => {}
            0x1A | 0x1B | 0x1E | 0x1F | 0x20..=0x27 | 0x28..=0x2E | 0x31 | 0x36 | 0x37 | 0x39 | 0x3E | 0x3F => {
                return self.load_store(i, bus);
            }
            _ => return self.unknown(i, format!("primary opcode {:#04x}", i >> 26)),
        }
        Ok(())
    }

    fn special(&mut self, i: u32, _bus: &mut Bus) -> Result<(), Stop> {
        let rs = ((i >> 21) & 31) as usize;
        let rt = ((i >> 16) & 31) as usize;
        let rd = ((i >> 11) & 31) as usize;
        let sa = (i >> 6) & 31;
        let a = self.r(rs);
        let b = self.r(rt);
        match i & 63 {
            // 32-bit shifts: work on the low 32 bits, then sign-extend the answer
            0x00 => self.set(rd, sext32((b as u32) << sa)),
            0x02 => self.set(rd, sext32((b as u32) >> sa)),
            0x03 => self.set(rd, sext32(((b as i32) >> sa) as u32)),
            0x04 => self.set(rd, sext32((b as u32) << (a & 31))),
            0x06 => self.set(rd, sext32((b as u32) >> (a & 31))),
            0x07 => self.set(rd, sext32(((b as i32) >> (a & 31)) as u32)),
            0x08 => self.jump(a as u32),
            0x09 => {
                // read rs before writing the return address (rs and rd might be the same)
                let target = a as u32;
                self.set(rd, self.link_address());
                self.jump(target);
            }
            0x0A => if b == 0 { self.set(rd, a) },
            0x0B => if b != 0 { self.set(rd, a) },
            0x0C => self.exception(Exception::Syscall),
            0x0D => self.exception(Exception::Break),
            0x0F => {} // SYNC: wait for memory to settle. Always settled in GS2.
            0x10 => self.set(rd, self.hi as u64),
            0x11 => self.set_hi_lo(a, self.lo as u64),
            0x12 => self.set(rd, self.lo as u64),
            0x13 => self.set_hi_lo(self.hi as u64, a),
            0x14 => self.set(rd, b << (a & 63)),
            0x16 => self.set(rd, b >> (a & 63)),
            0x17 => self.set(rd, ((b as i64) >> (a & 63)) as u64),
            // MULT/MULTU: the 64-bit answer goes into HI (top half) and LO (bottom half).
            // The R5900 also copies LO into rd.
            0x18 => {
                let p = (a as i32 as i64).wrapping_mul(b as i32 as i64) as u64;
                self.set_hi_lo(sext32((p >> 32) as u32), sext32(p as u32));
                self.set(rd, sext32(p as u32));
            }
            0x19 => {
                let p = (a as u32 as u64) * (b as u32 as u64);
                self.set_hi_lo(sext32((p >> 32) as u32), sext32(p as u32));
                self.set(rd, sext32(p as u32));
            }
            0x1A => {
                let (q, r) = div32(a as u32, b as u32);
                self.set_hi_lo(sext32(r), sext32(q));
            }
            0x1B => {
                let (q, r) = divu32(a as u32, b as u32);
                self.set_hi_lo(sext32(r), sext32(q));
            }
            0x20 => match (a as i32).checked_add(b as i32) {
                Some(v) => self.set(rd, v as i64 as u64),
                None => self.exception(Exception::Overflow),
            },
            0x21 => self.set(rd, sext32((a as u32).wrapping_add(b as u32))),
            0x22 => match (a as i32).checked_sub(b as i32) {
                Some(v) => self.set(rd, v as i64 as u64),
                None => self.exception(Exception::Overflow),
            },
            0x23 => self.set(rd, sext32((a as u32).wrapping_sub(b as u32))),
            0x24 => self.set(rd, a & b),
            0x25 => self.set(rd, a | b),
            0x26 => self.set(rd, a ^ b),
            0x27 => self.set(rd, !(a | b)),
            0x28 => self.set(rd, self.sa as u64),
            0x29 => self.sa = a as u32,
            0x2A => self.set(rd, ((a as i64) < (b as i64)) as u64),
            0x2B => self.set(rd, (a < b) as u64),
            0x2C => match (a as i64).checked_add(b as i64) {
                Some(v) => self.set(rd, v as u64),
                None => self.exception(Exception::Overflow),
            },
            0x2D => self.set(rd, a.wrapping_add(b)),
            0x2E => match (a as i64).checked_sub(b as i64) {
                Some(v) => self.set(rd, v as u64),
                None => self.exception(Exception::Overflow),
            },
            0x2F => self.set(rd, a.wrapping_sub(b)),
            0x38 => self.set(rd, b << sa),
            0x3A => self.set(rd, b >> sa),
            0x3B => self.set(rd, ((b as i64) >> sa) as u64),
            0x3C => self.set(rd, b << (sa + 32)),
            0x3E => self.set(rd, b >> (sa + 32)),
            0x3F => self.set(rd, ((b as i64) >> (sa + 32)) as u64),
            f => return self.unknown(i, format!("SPECIAL function {f:#04x}")),
        }
        Ok(())
    }

    fn regimm(&mut self, i: u32) -> Result<(), Stop> {
        let rs = ((i >> 21) & 31) as usize;
        let a = self.r(rs) as i64;
        let off = i as u16 as i16 as i32 as u32;
        match (i >> 16) & 31 {
            0x00 => self.branch(a < 0, off),
            0x01 => self.branch(a >= 0, off),
            0x02 => self.branch_likely(a < 0, off),
            0x03 => self.branch_likely(a >= 0, off),
            // the "and link" ones save the return address whether or not they branch
            0x10 => { self.set(31, self.link_address()); self.branch(a < 0, off) }
            0x11 => { self.set(31, self.link_address()); self.branch(a >= 0, off) }
            0x12 => { self.set(31, self.link_address()); self.branch_likely(a < 0, off) }
            0x13 => { self.set(31, self.link_address()); self.branch_likely(a >= 0, off) }
            // MTSAB / MTSAH: set the shift amount in bytes / halfwords
            0x18 => self.sa = ((a as u32 ^ i) & 0xF) * 8,
            0x19 => self.sa = ((a as u32 ^ i) & 0x7) * 16,
            f => return self.unknown(i, format!("REGIMM {f:#04x}")),
        }
        Ok(())
    }

    fn load_store(&mut self, i: u32, bus: &mut Bus) -> Result<(), Stop> {
        let rs = ((i >> 21) & 31) as usize;
        let rt = ((i >> 16) & 31) as usize;
        let addr = (self.r(rs) as u32).wrapping_add(i as u16 as i16 as i32 as u32);
        let op = i >> 26;
        // how many bytes must the address be lined up to?
        let align = match op {
            0x21 | 0x25 | 0x29 => 2,
            0x23 | 0x27 | 0x2B | 0x31 | 0x39 => 4,
            0x37 | 0x3F => 8,
            _ => 1, // bytes, the "unaligned" LWL-style ones, and LQ/SQ (which ignore the low bits)
        };
        if addr & (align - 1) != 0 {
            self.cop0.regs[cop0::BADVADDR] = addr;
            let store = matches!(op, 0x29 | 0x2B | 0x39 | 0x3F);
            self.exception(if store { Exception::StoreAddress } else { Exception::LoadAddress });
            return Ok(());
        }
        let b = self.r(rt);
        match op {
            0x20 => { let v = bus.read8(addr) as i8 as i64 as u64; self.set(rt, v) }
            0x21 => { let v = bus.read16(addr) as i16 as i64 as u64; self.set(rt, v) }
            0x23 => { let v = sext32(bus.read32(addr)); self.set(rt, v) }
            0x24 => { let v = bus.read8(addr) as u64; self.set(rt, v) }
            0x25 => { let v = bus.read16(addr) as u64; self.set(rt, v) }
            0x27 => { let v = bus.read32(addr) as u64; self.set(rt, v) }
            0x37 => { let v = bus.read64(addr); self.set(rt, v) }
            // LQ/SQ: all 128 bits, the address's low 4 bits are just ignored
            0x1E => { let v = bus.read128(addr & !15); self.set128(rt, v) }
            0x1F => bus.write128(addr & !15, self.gpr[rt]),
            0x28 => bus.write8(addr, b as u8),
            0x29 => bus.write16(addr, b as u16),
            0x2B => bus.write32(addr, b as u32),
            0x3F => bus.write64(addr, b),
            0x31 => self.fpr[rt] = bus.read32(addr),
            0x39 => bus.write32(addr, self.fpr[rt]),
            // LQC2 / SQC2: 128 bits straight into / out of a VU0 vector register
            0x36 => { let v = bus.read128(addr & !15); if rt != 0 { self.vf[rt] = v } }
            0x3E => bus.write128(addr & !15, self.vf[rt]),

            // The "unaligned" loads and stores. A value that isn't lined up is read with two
            // instructions: LWL fetches the left (high) part, LWR the right (low) part.
            // The PS2 is little-endian, so "left" is towards lower addresses here.
            0x22 => {
                let s = addr & 3;
                let mem = bus.read32(addr & !3);
                let v = (b as u32 & (0x00FF_FFFF >> (8 * s))) | (mem << (24 - 8 * s));
                self.set(rt, sext32(v));
            }
            0x26 => {
                let s = addr & 3;
                let mem = bus.read32(addr & !3);
                let v = (b as u32 & !(0xFFFF_FFFFu32 >> (8 * s))) | (mem >> (8 * s));
                // the sign bit only got loaded if the whole word did
                if s == 0 { self.set(rt, sext32(v)) } else { self.set(rt, (b & !0xFFFF_FFFF) | v as u64) }
            }
            0x1A => {
                let s = (addr & 7) as u64;
                let mem = bus.read64(addr & !7);
                self.set(rt, (b & (0x00FF_FFFF_FFFF_FFFF >> (8 * s))) | (mem << (56 - 8 * s)));
            }
            0x1B => {
                let s = (addr & 7) as u64;
                let mem = bus.read64(addr & !7);
                self.set(rt, (b & !(u64::MAX >> (8 * s))) | (mem >> (8 * s)));
            }
            0x2A => {
                let s = addr & 3;
                let mem = bus.read32(addr & !3);
                let v = (mem & !(0xFFFF_FFFFu32 >> (24 - 8 * s))) | ((b as u32) >> (24 - 8 * s));
                bus.write32(addr & !3, v);
            }
            0x2E => {
                let s = addr & 3;
                let mem = bus.read32(addr & !3);
                let v = (mem & !(0xFFFF_FFFFu32 << (8 * s))) | ((b as u32) << (8 * s));
                bus.write32(addr & !3, v);
            }
            0x2C => {
                let s = (addr & 7) as u64;
                let mem = bus.read64(addr & !7);
                let v = (mem & !(u64::MAX >> (56 - 8 * s))) | (b >> (56 - 8 * s));
                bus.write64(addr & !7, v);
            }
            0x2D => {
                let s = (addr & 7) as u64;
                let mem = bus.read64(addr & !7);
                let v = (mem & !(u64::MAX << (8 * s))) | (b << (8 * s));
                bus.write64(addr & !7, v);
            }
            _ => unreachable!(),
        }
        Ok(())
    }
}

/// vf0's value: x = y = z = 0.0, w = 1.0
const VF0: u128 = 0x3F80_0000 << 96;

impl Ee {
    /// COP2 is VU0 (one of the PS2's two vector units). GS2 can move numbers in and out of its
    /// registers, but VU0 can't run anything yet.
    fn cop2_op(&mut self, i: u32, bus: &mut Bus) -> Result<(), Stop> {
        let rt = ((i >> 16) & 31) as usize;
        let rd = ((i >> 11) & 31) as usize;
        // (bit 0 of these says "wait for VU0 to finish first"; VU0 is always finished in GS2)
        match (i >> 21) & 31 {
            0x01 => self.set128(rt, self.vf[rd]),            // QMFC2
            0x02 => self.set(rt, sext32(self.vi[rd])),       // CFC2
            0x05 => if rd != 0 { self.vf[rd] = self.gpr[rt] }, // QMTC2
            0x06 => {
                // CTC2. vi0 is always 0, vi1-15 are 16-bit.
                let v = self.r(rt) as u32;
                match rd {
                    0 => {}
                    1..=15 => self.vi[rd] = v & 0xFFFF,
                    // FBRST: "reset VU0/VU1" buttons, nothing to remember
                    28 => {}
                    _ => self.vi[rd] = v,
                }
                if rd == 31 {
                    return self.unknown(i, "CTC2 to CMSAR1: starting a VU1 program (VU1 isn't emulated yet)");
                }
            }
            0x10..=0x1F => return self.vu0_macro(i, bus),
            f => return self.unknown(i, format!("COP2 (VU0) {f:#04x}")),
        }
        Ok(())
    }

    /// A VU0 instruction run by the EE ("macro mode"). Only the few the BIOS needs so far.
    fn vu0_macro(&mut self, i: u32, bus: &mut Bus) -> Result<(), Stop> {
        let it = ((i >> 16) & 31) as usize;
        let is = ((i >> 11) & 31) as usize;
        // which of x, y, z, w the instruction works on (bit 24 = x ... bit 21 = w)
        let fields = (0..4).filter(|f| i & (1 << (24 - f)) != 0);
        // VU0's data memory: 4 KB, counted in 16-byte steps
        let vu0_data = |vi: u32, f: u32| 0x1100_4000 + ((vi * 16 + f * 4) & 0xFFF);
        let op = if i & 0x3C == 0x3C { 0x100 | (((i >> 4) & 0x7C) | (i & 3)) } else { i & 63 };
        match op {
            // VADD / VSUB: fd = fs +/- ft, on the chosen fields. Plain IEEE floats for now: the VU's
            // own rounding, its lack of infinity/NaN, and its MAC/status flags aren't copied yet.
            0x28 | 0x2C => {
                let fd = ((i >> 6) & 31) as usize;
                let (a, b) = (self.vf[is], self.vf[it]);
                let lane = |v: u128, f: u32| f32::from_bits((v >> (32 * f)) as u32);
                let mut out = self.vf[fd];
                for f in fields {
                    let r = if op == 0x28 { lane(a, f) + lane(b, f) } else { lane(a, f) - lane(b, f) };
                    out = (out & !((u32::MAX as u128) << (32 * f))) | (r.to_bits() as u128) << (32 * f);
                }
                if fd != 0 { self.vf[fd] = out; }
            }
            // VSQI: store vf[fs] into VU0 memory at vi[it], then vi[it] += 1.
            // VLQI: load vf[ft] from VU0 memory at vi[is], then vi[is] += 1.
            0x135 => {
                let addr = self.vi[it];
                for f in fields { bus.write32(vu0_data(addr, f), (self.vf[is] >> (32 * f)) as u32); }
                if it != 0 { self.vi[it] = (addr + 1) & 0xFFFF; }
            }
            0x134 => {
                let addr = self.vi[is];
                let mut out = self.vf[it];
                for f in fields {
                    let w = bus.read32(vu0_data(addr, f)) as u128;
                    out = (out & !((u32::MAX as u128) << (32 * f))) | w << (32 * f);
                }
                if it != 0 { self.vf[it] = out; }
                if is != 0 { self.vi[is] = (addr + 1) & 0xFFFF; }
            }
            // integer maths on vi registers (16 bits): VIADD, VISUB, VIADDI, VIAND, VIOR
            0x30..=0x35 if op != 0x33 => {
                let id = ((i >> 6) & 31) as usize;
                let (a, b) = (self.vi[is], self.vi[it]);
                let (dest, v) = match op {
                    0x30 => (id, a.wrapping_add(b)),
                    0x31 => (id, a.wrapping_sub(b)),
                    // VIADDI: it = is + a 5-bit signed number
                    0x32 => (it, a.wrapping_add((((i >> 6) as i32) << 27 >> 27) as u32)),
                    0x34 => (id, a & b),
                    _ => (id, a | b),
                };
                if dest != 0 && dest < 16 { self.vi[dest] = v & 0xFFFF; }
            }
            0x12F => {} // VNOP
            0x13B => {} // VWAITQ: wait for a divide to finish (they're always finished)
            // VISWR: store an integer register into VU0 memory / VILWR: load it back
            0x13F => {
                for f in fields { bus.write32(vu0_data(self.vi[is], f), self.vi[it] & 0xFFFF); }
            }
            0x13E => {
                if let Some(f) = fields.clone().next_back() {
                    let v = bus.read32(vu0_data(self.vi[is], f)) & 0xFFFF;
                    if it != 0 { self.vi[it] = v; }
                }
            }
            _ => return self.unknown(i, format!("VU0 macro instruction {op:#05x}")),
        }
        Ok(())
    }
}

/// Signed 32-bit divide the way the R5900 does it, including the odd cases:
/// dividing by 0 gives quotient -1 (or 1 for a negative number) and remainder = the number,
/// and the one overflow case (-2147483648 / -1) gives -2147483648 remainder 0.
pub fn div32(n: u32, d: u32) -> (u32, u32) {
    let (n, d) = (n as i32, d as i32);
    if d == 0 {
        (if n < 0 { 1 } else { u32::MAX }, n as u32)
    } else if n == i32::MIN && d == -1 {
        (n as u32, 0)
    } else {
        ((n / d) as u32, (n % d) as u32)
    }
}

/// Unsigned 32-bit divide; dividing by 0 gives 0xFFFF_FFFF remainder = the number.
pub fn divu32(n: u32, d: u32) -> (u32, u32) {
    if d == 0 { (u32::MAX, n) } else { (n / d, n % d) }
}

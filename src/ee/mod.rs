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
mod cop2;
mod fpu;
mod mmi;
pub mod tlb;
#[cfg(test)]
mod tests;

use crate::bus::Bus;
pub use cop0::Cop0;
use std::fmt;

/// How many instructions go by between an interrupt line rising and the EE taking the
/// interrupt (if it's allowed by then). On the real thing the INTC's signal takes a few cycles to reach the
/// core, and an uncached read of a hardware register stalls it for many more; a program
/// polling INTC_STAT with interrupts on (GTA III waits for VBLANK like that) still sees the
/// bit before the kernel's handler clears it. Taking interrupts at once made such loops wait
/// for ever.
const IRQ_LATENCY: u32 = 8;

/// Why the CPU had to stop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
    /// An instruction GS2 doesn't know how to run yet.
    Unknown { pc: u32, op: u32, what: String },
    /// The IOP (the PS2's second CPU) hit an instruction it can't run.
    Iop { pc: u32, op: u32, what: String },
    /// A vector unit's micro program hit an instruction GS2 can't run (`op` is the whole
    /// 64-bit pair, upper half on top).
    Vu { unit: u8, pc: u32, op: u64, what: String },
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
            Stop::Vu { unit, pc, op, what } => {
                write!(f, "VU{unit} hit an unknown instruction pair {op:#018x} ({what}) at {pc:#06x}")
            }
        }
    }
}

/// The reasons the CPU can jump to its exception handler (the numbers go in COP0 Cause).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exception {
    Interrupt = 0,
    TlbModified = 1,
    TlbLoad = 2,
    TlbStore = 3,
    LoadAddress = 4,
    StoreAddress = 5,
    Syscall = 8,
    Break = 9,
    Overflow = 12,
    Trap = 13,
}

/// What a memory access is for (TLB exceptions differ).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Use {
    Fetch,
    Load,
    Store,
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
    /// how many instructions an interrupt has been waiting (see `IRQ_LATENCY`)
    irq_wait: u32,
    /// HI and LO, where multiply and divide put their answers. These are 128 bits too: the low
    /// half is the normal HI/LO, the high half is "HI1/LO1" for the R5900's second multiplier.
    pub hi: u128,
    pub lo: u128,
    /// The shift amount register, used by QFSRV: a number of bytes, 0-15 (only 4 bits are
    /// kept: MTSA of 16 reads back as 0 with MFSA, as on a real PS2).
    pub sa: u32,
    pub cop0: Cop0,
    /// FPU registers, its control/status register, and its accumulator (see `fpu.rs`).
    pub fpr: [u32; 32],
    pub fcr31: u32,
    pub fpu_acc: u32,
    /// The instruction that just ran has to wait (for VU0): run it again next cycle.
    wait: bool,
    /// How many instructions have run.
    pub steps: u64,
    /// The page instructions were fetched from last (see `fetch`): which virtual page, under
    /// which TLB and Status.ERL (`fetch_tag`), and where it is (RAM or the BIOS, from its start).
    fetch_tag: u64,
    fetch_bios: bool,
    fetch_page: u32,
}

impl Default for Ee {
    fn default() -> Self { Ee::new() }
}

/// Sign-extend a 32-bit value to 64 bits ("make it a negative 64-bit number if bit 31 is set").
#[inline]
pub fn sext32(v: u32) -> u64 { v as i32 as i64 as u64 }

impl Ee {
    /// Everything about it, as (name, value) pairs, for `jit::lockstep` to compare.
    pub fn state(&self, o: &mut Vec<(&'static str, u128)>) {
        for r in &self.gpr { o.push(("ee gpr", *r)); }
        for (n, v) in [("ee pc", self.pc), ("ee next_pc", self.next_pc), ("ee cur_pc", self.cur_pc),
            ("ee in_delay", self.in_delay as u32), ("ee branched", self.branched as u32),
            ("ee irq_wait", self.irq_wait), ("ee sa", self.sa), ("ee fcr31", self.fcr31),
            ("ee fpu_acc", self.fpu_acc), ("ee wait", self.wait as u32), ("ee pccr", self.cop0.pccr),
            ("ee pcr0", self.cop0.pcr[0]), ("ee pcr1", self.cop0.pcr[1])] { o.push((n, v as u128)); }
        o.push(("ee hi", self.hi));
        o.push(("ee lo", self.lo));
        o.push(("ee steps", self.steps as u128));
        for r in &self.fpr { o.push(("ee fpr", *r as u128)); }
        for r in &self.cop0.regs { o.push(("ee cop0", *r as u128)); }
        for e in &self.cop0.tlb {
            o.push(("ee tlb", (e.pagemask as u128) << 96 | (e.entryhi as u128) << 64 | (e.entrylo0 as u128) << 32 | e.entrylo1 as u128));
        }
    }

    pub fn new() -> Ee {
        Ee {
            gpr: [0; 32],
            pc: 0xBFC0_0000,
            next_pc: 0xBFC0_0004,
            cur_pc: 0xBFC0_0000,
            in_delay: false,
            branched: false,
            irq_wait: 0,
            hi: 0,
            lo: 0,
            sa: 0,
            cop0: Cop0::new(),
            fpr: [0; 32],
            fcr31: 0,
            fpu_acc: 0,
            wait: false,
            steps: 0,
            fetch_tag: u64::MAX,
            fetch_bios: false,
            fetch_page: 0,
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
        self.cop0.set_interrupt_lines(bus.io.int0(), bus.dmac.int1());
        // (the wait counts from the line rising, whether or not interrupts are allowed then:
        // a program that turns them on takes one that's been waiting straight away)
        let raised = self.cop0.regs[cop0::CAUSE] & self.cop0.regs[cop0::STATUS] & 0xFF00 != 0;
        if raised {
            self.irq_wait = self.irq_wait.saturating_add(1);
            if !self.branched && self.cop0.interrupt_pending() && self.irq_wait > IRQ_LATENCY {
                self.cur_pc = self.pc;
                self.in_delay = false;
                self.exception(Exception::Interrupt);
                return Ok(());
            }
        } else {
            self.irq_wait = 0;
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
        let Some(op) = self.fetch(pc, bus) else { return Ok(()) };
        let (next, delay) = (self.next_pc, self.in_delay);
        self.pc = self.next_pc;
        self.next_pc = self.pc.wrapping_add(4);
        let result = self.execute(op, bus);
        if result.is_err() || std::mem::take(&mut self.wait) {
            // put things back so the CPU is sitting *on* the instruction it couldn't run
            // (or has to wait to run)
            (self.pc, self.next_pc, self.branched) = (pc, next, delay);
        }
        result
    }

    /// Turn a virtual address into a physical one, or take a TLB exception (and say None).
    ///
    /// KSEG0 and KSEG1 (0x8000_0000 to 0xBFFF_FFFF) are fixed windows onto the first 512 MB.
    /// While Status.ERL is set (at power on), KUSEG isn't mapped either: it's physical memory
    /// as-is. Everything else goes through the TLB (`tlb.rs`).
    #[inline]
    fn translate(&mut self, vaddr: u32, why: Use, bus: &Bus) -> Option<u32> {
        if vaddr >> 30 == 2 { return Some(vaddr & 0x1FFF_FFFF); }
        if vaddr < 0x8000_0000 && self.cop0.regs[cop0::STATUS] & cop0::STATUS_ERL != 0 { return Some(vaddr); }
        let e = bus.tlb.map[(vaddr >> 12) as usize];
        if e & tlb::VALID != 0 && (why != Use::Store || e & tlb::DIRTY != 0) {
            return Some((e & !0xFFF) | (vaddr & 0xFFF));
        }
        self.tlb_exception(vaddr, why, e);
        None
    }

    /// Read the instruction at `pc` (None: it took an exception).
    ///
    /// Where a virtual page is only changes with the TLB or Status.ERL, so the last page that
    /// was in RAM or the BIOS is remembered and read straight from (the same bytes `translate`
    /// and `read_phys` would give).
    #[inline]
    fn fetch(&mut self, pc: u32, bus: &mut Bus) -> Option<u32> {
        let erl = self.cop0.regs[cop0::STATUS] & cop0::STATUS_ERL != 0;
        let tag = (pc >> 12) as u64 | (erl as u64) << 20 | bus.tlb.generation << 21;
        if tag == self.fetch_tag {
            let at = (self.fetch_page | (pc & 0xFFF)) as usize;
            let mem = if self.fetch_bios { &bus.bios } else { &bus.ram };
            return Some(u32::from_le_bytes(mem[at..at + 4].try_into().unwrap()));
        }
        let phys = self.translate(pc, Use::Fetch, bus)?;
        match phys {
            0x0000_0000..=0x01FF_FFFF => (self.fetch_tag, self.fetch_bios, self.fetch_page) = (tag, false, phys & !0xFFF),
            0x1FC0_0000..=0x1FFF_FFFF => (self.fetch_tag, self.fetch_bios, self.fetch_page) = (tag, true, (phys - 0x1FC0_0000) & !0xFFF),
            _ => self.fetch_tag = u64::MAX,
        }
        Some(bus.read_phys::<4>(phys) as u32)
    }

    fn tlb_exception(&mut self, vaddr: u32, why: Use, e: u32) {
        let r = &mut self.cop0.regs;
        r[cop0::BADVADDR] = vaddr;
        r[cop0::CONTEXT] = (r[cop0::CONTEXT] & 0xFF80_0000) | ((vaddr >> 9) & 0x007F_FFF0);
        r[cop0::ENTRYHI] = (vaddr & 0xFFFF_E000) | (r[cop0::ENTRYHI] & 0xFF);
        let refill = e & tlb::MATCHED == 0;
        let code = if e & tlb::VALID != 0 { Exception::TlbModified } else if why == Use::Store { Exception::TlbStore } else { Exception::TlbLoad };
        self.exception_at(code, refill);
    }

    /// Read `N` bytes at a virtual address for the program (None: it took an exception).
    #[inline]
    fn load<const N: usize>(&mut self, bus: &mut Bus, vaddr: u32) -> Option<u128> {
        let p = self.translate(vaddr, Use::Load, bus)?;
        Some(bus.read_phys::<N>(p))
    }

    /// Write `N` bytes at a virtual address for the program (false: it took an exception).
    #[inline]
    fn store<const N: usize>(&mut self, bus: &mut Bus, vaddr: u32, v: u128) -> bool {
        match self.translate(vaddr, Use::Store, bus) {
            Some(p) => { bus.write_phys::<N>(p, v); true }
            None => false,
        }
    }

    /// Jump to the exception handler.
    pub fn exception(&mut self, why: Exception) { self.exception_at(why, false) }

    /// Jump to the exception handler (`refill`: a TLB miss, which has its own vector).
    fn exception_at(&mut self, why: Exception, refill: bool) {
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
        // (a TLB miss while already handling an exception goes to the common vector)
        let offset = if why == Exception::Interrupt { 0x200 } else if refill && status & cop0::STATUS_EXL == 0 { 0 } else { 0x180 };
        self.set_pc(base + offset);
    }

    fn unknown(&self, op: u32, what: impl Into<String>) -> Result<(), Stop> {
        Err(Stop::Unknown { pc: self.cur_pc, op, what: what.into() })
    }

    // ---- branches ----------------------------------------------------------------------------

    /// A branch: if `taken`, go to (delay slot address + offset * 4) after the delay slot.
    /// (Worked out from the branch's own address: a branch sitting in another branch's delay
    /// slot then goes where it says after running the first one's target as its delay slot,
    /// as a real EE does: ps2autotests cpu/ee/branchdelay.)
    fn branch(&mut self, taken: bool, offset: u32) {
        if taken { self.next_pc = self.cur_pc.wrapping_add(4).wrapping_add(offset << 2); }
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
            0x02 => self.jump((self.cur_pc.wrapping_add(4) & 0xF000_0000) | ((i & 0x03FF_FFFF) << 2)),
            0x03 => {
                self.set(31, self.link_address());
                self.jump((self.cur_pc.wrapping_add(4) & 0xF000_0000) | ((i & 0x03FF_FFFF) << 2));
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
            0x29 => self.sa = a as u32 & 0xF,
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
            // TGE / TGEU / TLT / TLTU / TEQ / TNE: a trap exception when the 64-bit compare holds
            f @ 0x30..=0x36 if f != 0x35 => if trap(f - 0x30, a, b) { self.exception(Exception::Trap) },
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
            0x18 => self.sa = (a as u32 ^ i) & 0xF,
            0x19 => self.sa = ((a as u32 ^ i) & 0x7) * 2,
            // TGEI / TGEIU / TLTI / TLTIU / TEQI / TNEI: the same traps against the sign-extended
            // immediate (the unsigned ones compare it as unsigned too)
            f @ 0x08..=0x0E if f != 0x0D => if trap(f - 0x08, a as u64, off as i32 as i64 as u64) { self.exception(Exception::Trap) },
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
        // (each access below can take a TLB exception: then nothing more happens)
        macro_rules! ld { ($n:literal, $a:expr) => { match self.load::<$n>(bus, $a) { Some(v) => v, None => return Ok(()) } } }
        macro_rules! st { ($n:literal, $a:expr, $v:expr) => { if !self.store::<$n>(bus, $a, $v as u128) { return Ok(()) } } }
        match op {
            0x20 => { let v = ld!(1, addr) as u8 as i8 as i64 as u64; self.set(rt, v) }
            0x21 => { let v = ld!(2, addr) as u16 as i16 as i64 as u64; self.set(rt, v) }
            0x23 => { let v = sext32(ld!(4, addr) as u32); self.set(rt, v) }
            0x24 => { let v = ld!(1, addr) as u64; self.set(rt, v) }
            0x25 => { let v = ld!(2, addr) as u64; self.set(rt, v) }
            0x27 => { let v = ld!(4, addr) as u64; self.set(rt, v) }
            0x37 => { let v = ld!(8, addr) as u64; self.set(rt, v) }
            // LQ/SQ: all 128 bits, the address's low 4 bits are just ignored
            0x1E => { let v = ld!(16, addr & !15); self.set128(rt, v) }
            0x1F => st!(16, addr & !15, self.gpr[rt]),
            0x28 => st!(1, addr, b as u8),
            0x29 => st!(2, addr, b as u16),
            0x2B => st!(4, addr, b as u32),
            0x3F => st!(8, addr, b),
            0x31 => self.fpr[rt] = ld!(4, addr) as u32,
            0x39 => st!(4, addr, self.fpr[rt]),
            // LQC2 / SQC2: 128 bits straight into / out of a VU0 vector register
            0x36 => { let v = ld!(16, addr & !15); bus.vu0.set_vf128(rt, v) }
            0x3E => { let v = bus.vu0.vf128(rt); st!(16, addr & !15, v) }

            // The "unaligned" loads and stores. A value that isn't lined up is read with two
            // instructions: LWL fetches the left (high) part, LWR the right (low) part.
            // The PS2 is little-endian, so "left" is towards lower addresses here.
            0x22 => {
                let s = addr & 3;
                let mem = ld!(4, addr & !3) as u32;
                let v = (b as u32 & (0x00FF_FFFF >> (8 * s))) | (mem << (24 - 8 * s));
                self.set(rt, sext32(v));
            }
            0x26 => {
                let s = addr & 3;
                let mem = ld!(4, addr & !3) as u32;
                let v = (b as u32 & !(0xFFFF_FFFFu32 >> (8 * s))) | (mem >> (8 * s));
                // the sign bit only got loaded if the whole word did
                if s == 0 { self.set(rt, sext32(v)) } else { self.set(rt, (b & !0xFFFF_FFFF) | v as u64) }
            }
            0x1A => {
                let s = (addr & 7) as u64;
                let mem = ld!(8, addr & !7) as u64;
                self.set(rt, (b & (0x00FF_FFFF_FFFF_FFFF >> (8 * s))) | (mem << (56 - 8 * s)));
            }
            0x1B => {
                let s = (addr & 7) as u64;
                let mem = ld!(8, addr & !7) as u64;
                self.set(rt, (b & !(u64::MAX >> (8 * s))) | (mem >> (8 * s)));
            }
            0x2A => {
                let s = addr & 3;
                let mem = ld!(4, addr & !3) as u32;
                let v = (mem & !(0xFFFF_FFFFu32 >> (24 - 8 * s))) | ((b as u32) >> (24 - 8 * s));
                st!(4, addr & !3, v);
            }
            0x2E => {
                let s = addr & 3;
                let mem = ld!(4, addr & !3) as u32;
                let v = (mem & !(0xFFFF_FFFFu32 << (8 * s))) | ((b as u32) << (8 * s));
                st!(4, addr & !3, v);
            }
            0x2C => {
                let s = (addr & 7) as u64;
                let mem = ld!(8, addr & !7) as u64;
                let v = (mem & !(u64::MAX >> (56 - 8 * s))) | (b >> (56 - 8 * s));
                st!(8, addr & !7, v);
            }
            0x2D => {
                let s = (addr & 7) as u64;
                let mem = ld!(8, addr & !7) as u64;
                let v = (mem & !(u64::MAX << (8 * s))) | (b << (8 * s));
                st!(8, addr & !7, v);
            }
            _ => unreachable!(),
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

/// The trap compares, by their place in the TGE, TGEU, TLT, TLTU, TEQ, (none), TNE order.
fn trap(kind: u32, a: u64, b: u64) -> bool {
    match kind {
        0 => a as i64 >= b as i64,
        1 => a >= b,
        2 => (a as i64) < b as i64,
        3 => a < b,
        4 => a == b,
        _ => a != b,
    }
}

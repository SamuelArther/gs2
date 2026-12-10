//! The IOP's CPU: an LSI/Sony MIPS R3000A, the same CPU as the PS1's (the PS2 uses it to run
//! the disc drive, sound, controllers, memory cards and USB, and to play PS1 games).
//!
//! It's a plain 32-bit MIPS I CPU at 36.864 MHz (exactly 1/8 of the EE's 294.912 MHz). The parts
//! that make it different from a "textbook" MIPS, all handled here:
//! - Branch delay slot: the instruction right after a jump/branch always runs.
//! - Load delay slot: a value loaded from memory isn't in the register until one instruction
//!   later. The instruction right after a load still sees the OLD value.
//! - LWL/LWR (unaligned loads) can merge with a load that's still in flight.
//! - COP0 is the old R3000 kind: a 3-level stack of kernel/user + interrupt-enable bits in
//!   Status, and RFE (not ERET) to come back from an exception.
//!
//! What's different on a PS2 compared to a PS1 (this is the same CPU design as PSXP's, with these
//! changes):
//! - COP0 PRId says 0x1F (a PS1 says 0x02). The BIOS uses it to tell the IOP from the EE (both
//!   start running the same BIOS ROM at 0xBFC00000): an R5900 says 0x2E20, which is >= 0x59.
//! - There's no GTE (the PS1's 3D maths coprocessor, COP2) in PS2 mode, so GS2 has none.
//! - The same 2 MB of RAM as a PS1, but a lot more hardware around it (see `io.rs`): more DMA
//!   channels, three more timers, and an extra I_CTRL switch in front of its interrupts.
//! - PS1 mode (for PS1 games: the IOP slows down to 33.8688 MHz and turns into a PS1) isn't
//!   emulated: GS2's IOP is always in PS2 ("IOP") mode.
//!
//! GS2 doesn't count the IOP's cycles exactly yet: every instruction takes one cycle.

pub mod cdvd;
pub mod pad;
pub mod io;
pub mod memcard;
pub mod sio2;
pub mod spu2;
mod tty;
#[cfg(test)]
mod tests;

use crate::bus::Bus;
use crate::ee::Stop;

/// What the PS2's IOP says it is in COP0 PRId.
pub const IOP_PRID: u32 = 0x1F;

/// Why an exception happened (goes in COP0 Cause bits 2-6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exception {
    Interrupt = 0x0,
    LoadAddress = 0x4,
    StoreAddress = 0x5,
    Syscall = 0x8,
    Break = 0x9,
    CoprocessorUnusable = 0xB,
    Overflow = 0xC,
}

/// COP0 Status bits GS2 uses
pub const SR_IEC: u32 = 1 << 0; // interrupts allowed right now
pub const SR_ISC: u32 = 1 << 16; // "isolate cache": stores go to the cache, not to memory
pub const SR_BEV: u32 = 1 << 22; // exception handler is in the BIOS ROM, not RAM

/// COP0 Cause bit for the interrupt controller's line into the CPU (hardware interrupt 0, "IP2").
pub const CAUSE_INT: u32 = 1 << 10;

pub struct Iop {
    pub regs: [u32; 32],
    pub hi: u32,
    pub lo: u32,
    /// The instruction that runs next, and the one after it (the delay slot trick).
    pub pc: u32,
    next_pc: u32,
    /// The address of the instruction running right now (for exceptions).
    pub cur_pc: u32,
    /// The load that lands after this instruction: (register, value).
    load: (usize, u32),
    /// The load from the previous instruction, landing at the end of this one.
    pending: (usize, u32),
    /// The register written by the current instruction (beats a pending load to the same one).
    written: usize,
    /// This instruction is a branch/jump, so the next one is in its delay slot.
    branch: bool,
    in_delay: bool,
    branch_taken: bool,
    taken_slot: bool,

    // ---- COP0 ----
    pub sr: u32,
    pub cause: u32,
    pub epc: u32,
    pub badvaddr: u32,
    /// The breakpoint registers (3, 5, 6, 7, 9, 11): remembered, not used.
    pub cop0_misc: [u32; 16],

    /// How many instructions have run.
    pub steps: u64,
    /// Watch the IOP's modules call their printing functions and collect the text (see `tty.rs`).
    pub listen_for_printf: bool,
    /// A host's TTY is attached, as ps2link's is: a `write` to stdout or stderr says it wrote
    /// every byte (the BIOS's own TTY says none; see `tty.rs`).
    pub host_tty: bool,
    /// such a write in progress: (where it returns to, how many bytes to say it wrote)
    tty_return: Option<(u32, u32)>,
}

impl Default for Iop {
    fn default() -> Self { Iop::new() }
}

impl Iop {
    /// Everything about it, as (name, value) pairs, for `jit::lockstep` to compare.
    pub fn state(&self, o: &mut Vec<(&'static str, u128)>) {
        for r in &self.regs { o.push(("iop reg", *r as u128)); }
        for r in &self.cop0_misc { o.push(("iop cop0", *r as u128)); }
        for (n, v) in [("iop hi", self.hi), ("iop lo", self.lo), ("iop pc", self.pc), ("iop next_pc", self.next_pc),
            ("iop cur_pc", self.cur_pc), ("iop load reg", self.load.0 as u32), ("iop load", self.load.1),
            ("iop pending reg", self.pending.0 as u32), ("iop pending", self.pending.1), ("iop written", self.written as u32),
            ("iop branch", self.branch as u32), ("iop in_delay", self.in_delay as u32),
            ("iop branch_taken", self.branch_taken as u32), ("iop taken_slot", self.taken_slot as u32),
            ("iop sr", self.sr), ("iop cause", self.cause), ("iop epc", self.epc), ("iop badvaddr", self.badvaddr)] {
            o.push((n, v as u128));
        }
        o.push(("iop steps", self.steps as u128));
    }

    pub fn new() -> Iop {
        Iop {
            regs: [0; 32],
            hi: 0,
            lo: 0,
            pc: 0xBFC0_0000,
            next_pc: 0xBFC0_0004,
            cur_pc: 0xBFC0_0000,
            load: (0, 0),
            pending: (0, 0),
            written: 0,
            branch: false,
            in_delay: false,
            branch_taken: false,
            taken_slot: false,
            // at power on: exception handler in the BIOS
            sr: SR_BEV,
            cause: 0,
            epc: 0,
            badvaddr: 0,
            cop0_misc: [0; 16],
            steps: 0,
            listen_for_printf: true,
            host_tty: false,
            tty_return: None,
        }
    }

    /// Jump straight to an address (for tests): no delay slot pending.
    pub fn set_pc(&mut self, pc: u32) {
        self.pc = pc;
        self.next_pc = pc.wrapping_add(4);
        self.branch = false;
    }

    #[inline(always)]
    fn reg(&self, i: u32) -> u32 { self.regs[i as usize] }

    #[inline(always)]
    fn set(&mut self, i: u32, v: u32) {
        self.regs[i as usize] = v;
        self.written = i as usize;
        self.regs[0] = 0;
    }

    /// Start a delayed load into register i.
    #[inline(always)]
    fn delayed_load(&mut self, i: u32, v: u32) {
        // two loads in a row into the same register: the first one never shows up
        if self.pending.0 == i as usize { self.pending = (0, 0); }
        self.load = (i as usize, v);
    }

    /// Run one instruction (or take an interrupt instead).
    pub fn step(&mut self, bus: &mut Bus) -> Result<(), Stop> {
        self.steps += 1;
        self.cur_pc = self.pc;
        self.in_delay = self.branch;
        self.taken_slot = self.branch_taken;
        self.branch = false;
        self.branch_taken = false;

        // the interrupt controller's line: any interrupt that's both raised and unmasked,
        // as long as I_CTRL lets interrupts through at all
        self.cause = (self.cause & !CAUSE_INT) | CAUSE_INT * bus.iop_io.irq() as u32;

        if self.cur_pc & 3 != 0 {
            self.badvaddr = self.cur_pc;
            self.finish_loads();
            self.exception(Exception::LoadAddress);
            return Ok(());
        }
        if let Some((ra, n)) = self.tty_return {
            if self.cur_pc == ra {
                self.tty_return = None;
                self.regs[2] = n;
                // (and if the return's delay slot is loading v0, that lands as the count too)
                if self.load.0 == 2 { self.load.1 = n; }
            }
        }
        let ins = bus.iop_fetch(self.cur_pc);
        if self.listen_for_printf {
            let wrote = tty::listen(self, ins, bus);
            if let (Some(n), true) = (wrote, self.host_tty) { self.tty_return = Some((self.regs[31], n)); }
        }
        let (pc, next, slot, taken) = (self.pc, self.next_pc, self.in_delay, self.taken_slot);
        self.pc = self.next_pc;
        self.next_pc = self.pc.wrapping_add(4);

        // interrupts are taken before the instruction runs
        if self.sr & SR_IEC != 0 && (self.sr & self.cause & 0xFF00) != 0 {
            self.finish_loads();
            self.exception(Exception::Interrupt);
            return Ok(());
        }

        self.pending = self.load;
        self.load = (0, 0);
        self.written = 0;
        if let Err(stop) = self.execute(ins, bus) {
            // put things back so the CPU is sitting *on* the instruction it couldn't run
            (self.pc, self.next_pc, self.branch, self.branch_taken) = (pc, next, slot, taken);
            self.load = self.pending;
            return Err(stop);
        }
        // the previous instruction's load lands now, unless this instruction wrote that register
        let (r, v) = self.pending;
        if r != 0 && r != self.written { self.regs[r] = v; }
        self.pending = (0, 0);
        self.regs[0] = 0;
        Ok(())
    }

    fn finish_loads(&mut self) {
        let (r, v) = self.load;
        if r != 0 { self.regs[r] = v; }
        self.load = (0, 0);
    }

    pub fn exception(&mut self, e: Exception) {
        // BEV bit: during boot, exceptions go to the BIOS ROM instead of RAM
        let handler = if self.sr & SR_BEV != 0 { 0xBFC0_0180 } else { 0x8000_0080 };
        // push the kernel/user + interrupt-enable stack (3 levels, 2 bits each)
        let mode = self.sr & 0x3F;
        self.sr = (self.sr & !0x3F) | ((mode << 2) & 0x3F);
        self.cause = (self.cause & !0x7C) | ((e as u32) << 2);
        if self.in_delay {
            // the exception hit a delay slot: come back to the branch itself, so it runs again
            self.epc = self.cur_pc.wrapping_sub(4);
            self.cause |= 1 << 31;
            if self.taken_slot { self.cause |= 1 << 30; } else { self.cause &= !(1 << 30); }
        } else {
            self.epc = self.cur_pc;
            self.cause &= !(3 << 30);
        }
        self.pc = handler;
        self.next_pc = handler.wrapping_add(4);
    }

    fn unknown(&self, op: u32, what: impl Into<String>) -> Result<(), Stop> {
        Err(Stop::Iop { pc: self.cur_pc, op, what: what.into() })
    }

    #[inline(always)]
    fn branch_to(&mut self, offset: u32) {
        // the offset counts from the delay slot (which is self.pc right now)
        self.next_pc = self.pc.wrapping_add(offset << 2);
        self.branch = true;
        self.branch_taken = true;
    }

    #[inline(always)]
    fn jump(&mut self, target: u32) {
        self.next_pc = target;
        self.branch = true;
        self.branch_taken = true;
    }

    fn execute(&mut self, ins: u32, bus: &mut Bus) -> Result<(), Stop> {
        let op = ins >> 26;
        let rs = (ins >> 21) & 31;
        let rt = (ins >> 16) & 31;
        let rd = (ins >> 11) & 31;
        let shamt = (ins >> 6) & 31;
        let imm = ins & 0xFFFF;
        let imm_se = (ins as i16) as i32 as u32;

        match op {
            0x00 => match ins & 0x3F {
                0x00 => self.set(rd, self.reg(rt) << shamt),                                // SLL
                0x02 => self.set(rd, self.reg(rt) >> shamt),                                // SRL
                0x03 => self.set(rd, ((self.reg(rt) as i32) >> shamt) as u32),              // SRA
                0x04 => self.set(rd, self.reg(rt) << (self.reg(rs) & 31)),                  // SLLV
                0x06 => self.set(rd, self.reg(rt) >> (self.reg(rs) & 31)),                  // SRLV
                0x07 => self.set(rd, ((self.reg(rt) as i32) >> (self.reg(rs) & 31)) as u32), // SRAV
                0x08 => self.jump(self.reg(rs)),                                            // JR
                0x09 => {
                    // JALR
                    let target = self.reg(rs);
                    self.set(rd, self.next_pc);
                    self.jump(target);
                }
                0x0C => self.exception(Exception::Syscall),
                0x0D => self.exception(Exception::Break),
                0x10 => self.set(rd, self.hi), // MFHI
                0x11 => self.hi = self.reg(rs), // MTHI
                0x12 => self.set(rd, self.lo), // MFLO
                0x13 => self.lo = self.reg(rs), // MTLO
                0x18 => {
                    // MULT
                    let r = (self.reg(rs) as i32 as i64) * (self.reg(rt) as i32 as i64);
                    self.hi = (r >> 32) as u32;
                    self.lo = r as u32;
                }
                0x19 => {
                    // MULTU
                    let r = (self.reg(rs) as u64) * (self.reg(rt) as u64);
                    self.hi = (r >> 32) as u32;
                    self.lo = r as u32;
                }
                0x1A => {
                    // DIV: dividing by zero doesn't crash, it gives these exact answers
                    let n = self.reg(rs) as i32;
                    let d = self.reg(rt) as i32;
                    if d == 0 {
                        self.hi = n as u32;
                        self.lo = if n >= 0 { 0xFFFF_FFFF } else { 1 };
                    } else if n as u32 == 0x8000_0000 && d == -1 {
                        self.hi = 0;
                        self.lo = 0x8000_0000;
                    } else {
                        self.hi = (n % d) as u32;
                        self.lo = (n / d) as u32;
                    }
                }
                0x1B => {
                    // DIVU
                    let n = self.reg(rs);
                    let d = self.reg(rt);
                    if d == 0 {
                        self.hi = n;
                        self.lo = 0xFFFF_FFFF;
                    } else {
                        self.hi = n % d;
                        self.lo = n / d;
                    }
                }
                0x20 => match (self.reg(rs) as i32).checked_add(self.reg(rt) as i32) {
                    // ADD
                    Some(v) => self.set(rd, v as u32),
                    None => self.exception(Exception::Overflow),
                },
                0x21 => self.set(rd, self.reg(rs).wrapping_add(self.reg(rt))), // ADDU
                0x22 => match (self.reg(rs) as i32).checked_sub(self.reg(rt) as i32) {
                    // SUB
                    Some(v) => self.set(rd, v as u32),
                    None => self.exception(Exception::Overflow),
                },
                0x23 => self.set(rd, self.reg(rs).wrapping_sub(self.reg(rt))), // SUBU
                0x24 => self.set(rd, self.reg(rs) & self.reg(rt)),             // AND
                0x25 => self.set(rd, self.reg(rs) | self.reg(rt)),             // OR
                0x26 => self.set(rd, self.reg(rs) ^ self.reg(rt)),             // XOR
                0x27 => self.set(rd, !(self.reg(rs) | self.reg(rt))),          // NOR
                0x2A => self.set(rd, ((self.reg(rs) as i32) < (self.reg(rt) as i32)) as u32), // SLT
                0x2B => self.set(rd, (self.reg(rs) < self.reg(rt)) as u32),    // SLTU
                f => return self.unknown(ins, format!("SPECIAL function {f:#04x}")),
            },
            0x01 => {
                // BLTZ / BGEZ / BLTZAL / BGEZAL (the R3000A only looks at bit 0 and bits 1-4 = 8)
                let ge = rt & 1 != 0;
                let link = rt & 0x1E == 0x10;
                let v = self.reg(rs) as i32;
                let take = if ge { v >= 0 } else { v < 0 };
                self.branch = true;
                // the link register is written even if the branch isn't taken
                if link { self.set(31, self.next_pc); }
                if take { self.branch_to(imm_se); }
            }
            0x02 => self.jump((self.pc & 0xF000_0000) | ((ins & 0x03FF_FFFF) << 2)), // J
            0x03 => {
                // JAL
                self.set(31, self.next_pc);
                self.jump((self.pc & 0xF000_0000) | ((ins & 0x03FF_FFFF) << 2));
            }
            0x04 => { self.branch = true; if self.reg(rs) == self.reg(rt) { self.branch_to(imm_se); } } // BEQ
            0x05 => { self.branch = true; if self.reg(rs) != self.reg(rt) { self.branch_to(imm_se); } } // BNE
            0x06 => { self.branch = true; if (self.reg(rs) as i32) <= 0 { self.branch_to(imm_se); } } // BLEZ
            0x07 => { self.branch = true; if (self.reg(rs) as i32) > 0 { self.branch_to(imm_se); } } // BGTZ
            0x08 => match (self.reg(rs) as i32).checked_add(imm_se as i32) {
                // ADDI
                Some(v) => self.set(rt, v as u32),
                None => self.exception(Exception::Overflow),
            },
            0x09 => self.set(rt, self.reg(rs).wrapping_add(imm_se)),                   // ADDIU
            0x0A => self.set(rt, ((self.reg(rs) as i32) < (imm_se as i32)) as u32),    // SLTI
            0x0B => self.set(rt, (self.reg(rs) < imm_se) as u32),                      // SLTIU
            0x0C => self.set(rt, self.reg(rs) & imm),                                  // ANDI
            0x0D => self.set(rt, self.reg(rs) | imm),                                  // ORI
            0x0E => self.set(rt, self.reg(rs) ^ imm),                                  // XORI
            0x0F => self.set(rt, imm << 16),                                           // LUI
            0x10 => return self.cop0(ins, rs, rt, rd),
            // COP1-3: there's nothing there on a PS2's IOP (the PS1's GTE is COP2, and it's only
            // around in PS1 mode). If a program switches one on, its instructions quietly do nothing.
            0x11..=0x13 => {
                if !self.cop_usable(op & 3) { self.exception(Exception::CoprocessorUnusable); }
            }
            // ---- loads ----
            0x20 | 0x21 | 0x23 | 0x24 | 0x25 => {
                let addr = self.reg(rs).wrapping_add(imm_se);
                let align = match op { 0x21 | 0x25 => 1, 0x23 => 3, _ => 0 };
                if addr & align != 0 {
                    self.badvaddr = addr;
                    self.exception(Exception::LoadAddress);
                    return Ok(());
                }
                let v = match op {
                    0x20 => bus.iop_read8(addr) as i8 as i32 as u32,   // LB
                    0x21 => bus.iop_read16(addr) as i16 as i32 as u32, // LH
                    0x23 => bus.iop_read32(addr),                      // LW
                    0x24 => bus.iop_read8(addr) as u32,                // LBU
                    _ => bus.iop_read16(addr) as u32,                  // LHU
                };
                self.delayed_load(rt, v);
            }
            0x22 | 0x26 => {
                // LWL / LWR: load the left/right part of an unaligned word
                let addr = self.reg(rs).wrapping_add(imm_se);
                // these see a load that's still in flight to the same register
                let cur = if self.pending.0 == rt as usize { self.pending.1 } else { self.reg(rt) };
                let word = bus.iop_read32(addr & !3);
                let v = if op == 0x22 {
                    match addr & 3 {
                        0 => (cur & 0x00FF_FFFF) | (word << 24),
                        1 => (cur & 0x0000_FFFF) | (word << 16),
                        2 => (cur & 0x0000_00FF) | (word << 8),
                        _ => word,
                    }
                } else {
                    match addr & 3 {
                        0 => word,
                        1 => (cur & 0xFF00_0000) | (word >> 8),
                        2 => (cur & 0xFFFF_0000) | (word >> 16),
                        _ => (cur & 0xFFFF_FF00) | (word >> 24),
                    }
                };
                if self.pending.0 == rt as usize { self.pending = (0, 0); }
                self.load = (rt as usize, v);
            }
            // ---- stores ----
            0x28 | 0x29 | 0x2B => {
                let addr = self.reg(rs).wrapping_add(imm_se);
                let align = match op { 0x29 => 1, 0x2B => 3, _ => 0 };
                if addr & align != 0 {
                    self.badvaddr = addr;
                    self.exception(Exception::StoreAddress);
                    return Ok(());
                }
                // cache isolated: stores go into the cache, not memory. The BIOS does this to
                // empty the caches; GS2 has no caches, so the store just disappears.
                if self.sr & SR_ISC != 0 { return Ok(()); }
                let v = self.reg(rt);
                match op {
                    0x28 => bus.iop_write8(addr, v as u8),
                    0x29 => bus.iop_write16(addr, v as u16),
                    _ => bus.iop_write32(addr, v),
                }
            }
            0x2A | 0x2E => {
                // SWL / SWR
                if self.sr & SR_ISC != 0 { return Ok(()); }
                let addr = self.reg(rs).wrapping_add(imm_se);
                let v = self.reg(rt);
                let a = addr & !3;
                let mem = bus.iop_read32(a);
                let w = if op == 0x2A {
                    match addr & 3 {
                        0 => (mem & 0xFFFF_FF00) | (v >> 24),
                        1 => (mem & 0xFFFF_0000) | (v >> 16),
                        2 => (mem & 0xFF00_0000) | (v >> 8),
                        _ => v,
                    }
                } else {
                    match addr & 3 {
                        0 => v,
                        1 => (mem & 0x0000_00FF) | (v << 8),
                        2 => (mem & 0x0000_FFFF) | (v << 16),
                        _ => (mem & 0x00FF_FFFF) | (v << 24),
                    }
                };
                bus.iop_write32(a, w);
            }
            // LWC0-3 / SWC0-3: nothing to load into, but allowed when that coprocessor is on
            0x30..=0x33 | 0x38..=0x3B => {
                if !self.cop_usable(op & 3) { self.exception(Exception::CoprocessorUnusable); }
            }
            _ => return self.unknown(ins, format!("primary opcode {op:#04x}")),
        }
        Ok(())
    }

    fn cop0(&mut self, ins: u32, rs: u32, rt: u32, rd: u32) -> Result<(), Stop> {
        match rs {
            0x00 => {
                // MFC0 (has a load delay like a memory load)
                let v = match rd {
                    8 => self.badvaddr,
                    12 => self.sr,
                    13 => self.cause,
                    14 => self.epc,
                    15 => IOP_PRID,
                    3 | 5 | 6 | 7 | 9 | 11 => self.cop0_misc[rd as usize],
                    _ => return self.unknown(ins, format!("MFC0 from COP0 register {rd}")),
                };
                self.delayed_load(rt, v);
            }
            0x04 => {
                // MTC0
                let v = self.reg(rt);
                match rd {
                    12 => self.sr = v,
                    // in Cause only the 2 software interrupt bits can be written
                    13 => self.cause = (self.cause & !0x300) | (v & 0x300),
                    3 | 5 | 6 | 7 | 9 | 11 => self.cop0_misc[rd as usize] = v,
                    _ => {}
                }
            }
            0x10 if ins & 0x3F == 0x10 => {
                // RFE: pop the mode stack (return from exception)
                let mode = self.sr & 0x3F;
                self.sr = (self.sr & !0xF) | (mode >> 2);
            }
            _ => return self.unknown(ins, format!("COP0 operation {rs:#04x}")),
        }
        Ok(())
    }

    /// Is coprocessor n switched on (Status register CU bits)?
    fn cop_usable(&self, n: u32) -> bool { self.sr & (1 << (28 + n)) != 0 }
}

//! COP0, the "system control coprocessor": the CPU's own settings and status. It knows what
//! kind of CPU this is (PRId), whether interrupts are allowed (Status), why the last exception
//! happened (Cause) and where to go back to afterwards (EPC), and keeps a clock (Count).

use super::{Ee, Stop, sext32};
use crate::bus::Bus;

pub const INDEX: usize = 0;
pub const RANDOM: usize = 1;
pub const ENTRYLO0: usize = 2;
pub const ENTRYLO1: usize = 3;
pub const CONTEXT: usize = 4;
pub const PAGEMASK: usize = 5;
pub const WIRED: usize = 6;
pub const BADVADDR: usize = 8;
pub const COUNT: usize = 9;
pub const ENTRYHI: usize = 10;
pub const COMPARE: usize = 11;
pub const STATUS: usize = 12;
pub const CAUSE: usize = 13;
pub const EPC: usize = 14;
pub const PRID: usize = 15;
pub const ERROREPC: usize = 30;

/// Status bits
pub const STATUS_IE: u32 = 1 << 0; // interrupts allowed (together with EIE)
pub const STATUS_EXL: u32 = 1 << 1; // handling an exception right now
pub const STATUS_ERL: u32 = 1 << 2; // handling a reset or error right now
pub const STATUS_EIE: u32 = 1 << 16; // the R5900's master interrupt switch (EI/DI flip it)
pub const STATUS_BEV: u32 = 1 << 22; // exception handlers are in the BIOS, not RAM

/// What the R5900 in a PS2 says it is: implementation 0x2E (the R5900), revision 2.0.
pub const R5900_PRID: u32 = 0x2E20;

/// Cause bits for the three interrupt lines GS2 wires up
const CAUSE_IP2: u32 = 1 << 10; // INTC
const CAUSE_IP3: u32 = 1 << 11; // DMAC
const CAUSE_IP7: u32 = 1 << 15; // Count reached Compare

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct TlbEntry {
    pub pagemask: u32,
    pub entryhi: u32,
    pub entrylo0: u32,
    pub entrylo1: u32,
}

pub struct Cop0 {
    pub regs: [u32; 32],
    /// The 48 TLB entries (see `tlb.rs` for how they're used).
    pub tlb: [TlbEntry; 48],
    /// The performance counters (register 25, through MFPS/MTPS and MFPC/MTPC): the control
    /// register PCCR and the two counters PCR0 and PCR1.
    pub pccr: u32,
    pub pcr: [u32; 2],
}

/// PCCR: bit 31 (CTE) lets the counters count; bits 1-4 / 11-14 say in which modes counter 0 /
/// 1 counts (EXL, kernel, supervisor, user), bits 5-9 / 15-19 what it counts (1 = processor
/// cycles, 16 = nothing). The other bits stay 0 (a real PS2 reads back 0x000FFBFE after
/// writing 0x7FFFFFFF: ps2autotests cpu/ee_cop0/performance).
pub const PCCR_CTE: u32 = 1 << 31;
const PCCR_BITS: u32 = 0x800F_FBFE;

impl Default for Cop0 {
    fn default() -> Self { Cop0::new() }
}

impl Cop0 {
    pub fn new() -> Cop0 {
        let mut regs = [0; 32];
        // at power on: exception handlers in the BIOS, and "handling a reset"
        regs[STATUS] = STATUS_BEV | STATUS_ERL;
        regs[PRID] = R5900_PRID;
        Cop0 { regs, tlb: [TlbEntry::default(); 48], pccr: 0, pcr: [0; 2] }
    }

    /// One instruction's worth of time passed.
    pub fn tick(&mut self) {
        self.regs[COUNT] = self.regs[COUNT].wrapping_add(1);
        if self.regs[COUNT] == self.regs[COMPARE] { self.regs[CAUSE] |= CAUSE_IP7; }
        if self.pccr & PCCR_CTE != 0 { self.count_cycles(); }
    }

    /// The performance counters set to count processor cycles in the mode the CPU is in count
    /// one. (The other events, like cache misses, aren't counted.)
    fn count_cycles(&mut self) {
        let s = self.regs[STATUS];
        // the mode's bit: EXL (1), kernel (2), supervisor (3) or user (4), from Status.KSU
        let mode = if s & (STATUS_EXL | STATUS_ERL) != 0 { 1 } else { [2, 3, 4, 2][((s >> 3) & 3) as usize] };
        for k in 0..2 {
            let spec = self.pccr >> (10 * k);
            if (spec >> 5) & 31 == 1 && spec & (1 << mode) != 0 { self.pcr[k] = self.pcr[k].wrapping_add(1); }
        }
    }

    /// MFPS (`pc` false: PCCR, whichever specifier) / MFPC (`pc` true: PCR0 or PCR1, by the
    /// specifier's low bit).
    pub fn read_perf(&self, pc: bool, spec: u32) -> u32 {
        if pc { self.pcr[(spec & 1) as usize] } else { self.pccr }
    }

    /// MTPS (only specifier 0 writes PCCR) / MTPC.
    pub fn write_perf(&mut self, pc: bool, spec: u32, v: u32) {
        if pc { self.pcr[(spec & 1) as usize] = v } else if spec == 0 { self.pccr = v & PCCR_BITS }
    }

    pub fn set_interrupt_lines(&mut self, int0: bool, int1: bool) {
        let c = &mut self.regs[CAUSE];
        *c = (*c & !(CAUSE_IP2 | CAUSE_IP3)) | if int0 { CAUSE_IP2 } else { 0 } | if int1 { CAUSE_IP3 } else { 0 };
    }

    /// Is there an interrupt that's switched on and allowed to happen right now?
    pub fn interrupt_pending(&self) -> bool {
        let s = self.regs[STATUS];
        let allowed = s & STATUS_IE != 0 && s & STATUS_EIE != 0 && s & (STATUS_EXL | STATUS_ERL) == 0;
        // Cause bits 8-15 say which lines are asking, Status bits 8-15 which ones may
        allowed && (self.regs[CAUSE] & s & 0xFF00) != 0
    }

    /// Random: counts down every cycle from 47 to Wired, then starts again (TLBWR writes the
    /// entry it points at). GS2 works it out from Count instead of counting it separately.
    pub fn random(&self) -> u32 {
        let wired = self.regs[WIRED] & 63;
        if wired >= 47 { return 47; }
        47 - self.regs[COUNT] % (48 - wired)
    }

    fn write(&mut self, r: usize, v: u32) {
        match r {
            PRID | RANDOM => {} // can't be changed
            WIRED => self.regs[WIRED] = v & 63,
            INDEX => self.regs[INDEX] = (self.regs[INDEX] & 0x8000_0000) | (v & 63),
            PAGEMASK => self.regs[PAGEMASK] = v & 0x01FF_E000,
            ENTRYHI => self.regs[ENTRYHI] = v & 0xFFFF_E0FF,
            ENTRYLO0 => self.regs[ENTRYLO0] = v & 0x8000_0000 | (v & 0x03FF_FFFF),
            ENTRYLO1 => self.regs[ENTRYLO1] = v & 0x03FF_FFFF,
            CONTEXT => self.regs[CONTEXT] = (self.regs[CONTEXT] & 0x007F_FFF0) | (v & 0xFF80_0000),
            // in Cause only the two "software interrupt" bits can be written
            CAUSE => self.regs[CAUSE] = (self.regs[CAUSE] & !0x300) | (v & 0x300),
            // setting Compare also clears the timer interrupt
            COMPARE => { self.regs[COMPARE] = v; self.regs[CAUSE] &= !CAUSE_IP7; }
            _ => self.regs[r] = v,
        }
    }
}

impl Ee {
    pub(super) fn cop0_op(&mut self, i: u32, bus: &mut Bus) -> Result<(), Stop> {
        let rt = ((i >> 16) & 31) as usize;
        let rd = ((i >> 11) & 31) as usize;
        match (i >> 21) & 31 {
            // BC0F / BC0T / BC0FL / BC0TL: branch on CPCOND0, which the DMAC drives (true when
            // every channel picked in D_PCR has finished)
            0x08 => {
                let off = i as u16 as i16 as i32 as u32;
                let cond = bus.dmac.cpcond0();
                match rt {
                    0 => self.branch(!cond, off),
                    1 => self.branch(cond, off),
                    2 => self.branch_likely(!cond, off),
                    3 => self.branch_likely(cond, off),
                    _ => return self.unknown(i, "BC0 with an unknown condition"),
                }
            }
            // MFC0 / MTC0: copy a COP0 register to/from a normal register
            0x00 => {
                // (register 25 is the performance counters: bit 0 picks a counter or the
                // control register, bits 1-5 which one)
                let v = if rd == RANDOM { self.cop0.random() } else if rd == 25 { self.cop0.read_perf(i & 1 != 0, (i >> 1) & 31) } else { self.cop0.regs[rd] };
                self.set(rt, sext32(v));
            }
            0x04 if rd == 25 => self.cop0.write_perf(i & 1 != 0, (i >> 1) & 31, self.r(rt) as u32),
            0x04 => {
                let asid = self.cop0.regs[ENTRYHI] & 0xFF;
                self.cop0.write(rd, self.r(rt) as u32);
                // a new address space: the non-global entries that match change
                if rd == ENTRYHI && self.cop0.regs[ENTRYHI] & 0xFF != asid { bus.tlb.rebuild(&self.cop0.tlb, self.cop0.regs[ENTRYHI]); }
            }
            0x10 => match i & 63 {
                // TLBR: read TLB entry number Index into the EntryHi/Lo registers
                0x01 => {
                    let e = self.cop0.tlb[(self.cop0.regs[INDEX] & 63) as usize % 48];
                    let r = &mut self.cop0.regs;
                    r[PAGEMASK] = e.pagemask;
                    r[ENTRYHI] = e.entryhi;
                    r[ENTRYLO0] = e.entrylo0;
                    r[ENTRYLO1] = e.entrylo1;
                }
                // TLBWI / TLBWR: write them into TLB entry number Index / Random
                0x02 | 0x06 => {
                    let r = &self.cop0.regs;
                    let e = TlbEntry { pagemask: r[PAGEMASK], entryhi: r[ENTRYHI] & !(r[PAGEMASK] | 0x1F00), entrylo0: r[ENTRYLO0], entrylo1: r[ENTRYLO1] };
                    let n = if i & 63 == 0x02 { r[INDEX] & 63 } else { self.cop0.random() };
                    self.cop0.tlb[n as usize % 48] = e;
                    bus.tlb.rebuild(&self.cop0.tlb, self.cop0.regs[ENTRYHI]);
                }
                // TLBP: find which entry (if any) matches EntryHi
                0x08 => {
                    let hi = self.cop0.regs[ENTRYHI];
                    let found = self.cop0.tlb.iter().position(|e| {
                        let mask = !(e.pagemask | 0x1FFF);
                        (e.entryhi & mask) == (hi & mask)
                            && ((e.entrylo0 & e.entrylo1 & 1) != 0 || (e.entryhi & 0xFF) == (hi & 0xFF))
                    });
                    self.cop0.regs[INDEX] = match found { Some(n) => n as u32, None => 1 << 31 };
                }
                // ERET: return from an exception (no delay slot)
                0x18 => {
                    let s = self.cop0.regs[STATUS];
                    if s & STATUS_ERL != 0 {
                        self.set_pc(self.cop0.regs[ERROREPC]);
                        self.cop0.regs[STATUS] = s & !STATUS_ERL;
                    } else {
                        self.set_pc(self.cop0.regs[EPC]);
                        self.cop0.regs[STATUS] = s & !STATUS_EXL;
                    }
                }
                // EI / DI: switch interrupts on / off
                0x38 => self.cop0.regs[STATUS] |= STATUS_EIE,
                0x39 => self.cop0.regs[STATUS] &= !STATUS_EIE,
                f => return self.unknown(i, format!("COP0 function {f:#04x}")),
            },
            f => return self.unknown(i, format!("COP0 {f:#04x}")),
        }
        Ok(())
    }
}

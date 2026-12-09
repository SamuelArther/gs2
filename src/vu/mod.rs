//! The PS2's two vector units, VU0 and VU1: little processors that do maths on four floats
//! at once (x, y, z, w), which is what 3D graphics is made of.
//!
//! Both are the same design:
//! - 32 float registers (VF00-VF31) of 4 x 32-bit floats. VF00 is always (0, 0, 0, 1).
//! - 16 integer registers (VI00-VI15) of 16 bits. VI00 is always 0.
//! - ACC (an accumulator for multiply-add), Q (the divider's answer), I (a float immediate),
//!   R (a random number), and on VU1 also P (the answer from the EFU, VU1's extra maths unit
//!   for things like sine and square roots).
//! - Three flag registers: MAC (zero / sign / underflow / overflow for each field), status
//!   (the same four summed up, plus "invalid" and "divide by zero", plus sticky copies of all
//!   six) and clip (the last four answers from CLIP).
//! - Their own memory for the program ("micro memory") and for data. VU0 has 4 KB of each,
//!   VU1 16 KB of each.
//!
//! Each instruction is 64 bits: an "upper" half for the float maths unit and a "lower" half
//! for everything else (integers, loads and stores, branches, the divider, ...). Both run at
//! the same time. See `ops.rs` for what each one does and `micro.rs` for how a program runs.
//!
//! VU0 can also be driven by the EE as its coprocessor 2 ("macro mode"), one instruction at a
//! time: see `src/ee/cop2.rs`. VU1 is only ever used in micro mode, fed by VIF1.

pub mod float;
mod micro;
pub mod ops;
#[cfg(test)]
mod tests;

use std::collections::VecDeque;

/// VF00's value: x = y = z = 0.0, w = 1.0
pub const VF0: [u32; 4] = [0, 0, 0, 0x3F80_0000];

/// The other VU (VU0 can see VU1's registers through its data memory).
pub type Peer<'a> = Option<&'a mut Vu>;

/// A float register write (and the flags that come with it) still in the pipeline.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Pending {
    /// the first cycle that can see it
    ready: u64,
    vf: Option<ops::VfWrite>,
    mac: Option<u32>,
    /// MADD's extra sticky bits, which come with the MAC flag
    mac_sticky: u32,
    clip: Option<u32>,
    /// FSSET's new sticky bits
    sticky: Option<u32>,
}

/// A divider (Q) or EFU (P) job still working.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Busy {
    ready: u64,
    job: ops::Job,
}

#[derive(Clone)]
pub struct Vu {
    /// 0 or 1
    pub id: u8,
    pub vf: [[u32; 4]; 32],
    pub vi: [u16; 16],
    pub acc: [u32; 4],
    pub q: u32,
    pub p: u32,
    pub i: u32,
    pub r: u32,
    /// MAC flag (16 bits): Z bits 0-3, S 4-7, U 8-11, O 12-15 (in each, x is the top bit)
    pub mac: u32,
    /// status flag (12 bits): Z S U O I D, then the sticky ZS SS US OS IS DS
    pub status: u32,
    /// clip flag (24 bits): the last four CLIP answers, 6 bits each, newest at the bottom
    pub clip: u32,
    /// micro memory (the program) and data memory
    pub code: Vec<u8>,
    pub data: Vec<u8>,

    // ---- micro mode ----
    /// a micro program is running
    pub running: bool,
    /// the byte address of the next instruction pair in micro memory
    pub pc: u32,
    /// a branch that lands after the delay slot that's running next
    branch_to: Option<u32>,
    /// the E bit was seen: the program ends after the next pair
    ending: bool,
    /// cycles counted since power on (only while running)
    pub cycle: u64,
    pending: VecDeque<Pending>,
    q_busy: Option<Busy>,
    p_busy: Option<Busy>,
    /// cycles lost to stalls (waiting for a register, the divider, the EFU...)
    pub stalls: u64,
    /// instruction pairs run
    pub pairs: u64,
    /// VU0: the program has passed an instruction with the M bit (the EE's QMTC2.I / CTC2.I
    /// may go ahead)
    pub m_passed: bool,
    /// the program stopped on a D bit / T bit (with debug breaks switched on in FBRST)
    pub d_stopped: bool,
    pub t_stopped: bool,
    /// a D or T bit stopped the program: the EE's interrupt controller hears about it
    pub interrupt: bool,
    /// FBRST's DE / TE switches: whether the D and T bits stop the program
    pub d_enable: bool,
    pub t_enable: bool,
    /// CMSAR0 (VU0) / CMSAR1 (VU1): where VCALLMSR / a CMSAR1 write starts a program, in pairs
    pub cmsar: u32,
    /// where the last program started (in instruction pairs; for reports and checks)
    pub started_at: u32,
    /// (VU0) control register 24, "reserved": keeps bits 2-3 and 10-11 of what's written
    pub ctrl24: u32,
    /// VU1: TOP and ITOP, set by VIF1 (read with XTOP / XITOP)
    pub top: u16,
    pub itop: u16,
    /// VU1: XGKICK addresses (in quadwords) waiting for the GIF, which isn't emulated yet
    pub gif_kicks: Vec<u32>,
    /// the integer register the instruction running now changed, and its old value; and the
    /// same for the instruction before it (see `branch_vi`)
    vi_written: Option<(usize, u16)>,
    vi_before: Option<(usize, u16)>,
    /// integer registers still being loaded (ILW / ILWR): (ready, register, value)
    vi_pending: VecDeque<(u64, usize, u32)>,
    /// stop after the delay slot because of a D (1) or T (2) bit on a branch
    stop_after_slot: u8,
    /// an instruction the VU couldn't run: (pc, the 64-bit pair, what)
    pub error: Option<(u32, u64, String)>,
}

impl Vu {
    pub fn new(id: u8) -> Vu {
        let size = if id == 0 { 4 * 1024 } else { 16 * 1024 };
        let mut vf = [[0; 4]; 32];
        vf[0] = VF0;
        Vu {
            id,
            vf,
            vi: [0; 16],
            acc: [0; 4],
            q: 0,
            p: 0,
            i: 0,
            r: 0x3F80_0000,
            mac: 0,
            status: 0,
            clip: 0,
            code: vec![0; size],
            data: vec![0; size],
            running: false,
            pc: 0,
            branch_to: None,
            ending: false,
            cycle: 0,
            pending: VecDeque::new(),
            q_busy: None,
            p_busy: None,
            stalls: 0,
            pairs: 0,
            m_passed: false,
            d_stopped: false,
            t_stopped: false,
            interrupt: false,
            d_enable: false,
            t_enable: false,
            cmsar: 0,
            ctrl24: 0,
            top: 0,
            itop: 0,
            gif_kicks: Vec::new(),
            started_at: 0,
            error: None,
            vi_written: None,
            vi_before: None,
            vi_pending: VecDeque::new(),
            stop_after_slot: 0,
        }
    }

    /// FBRST's "reset" button: registers and flags back to their power-on state, the program
    /// stopped. (Memory is left alone.)
    pub fn reset(&mut self) {
        let (code, data) = (std::mem::take(&mut self.code), std::mem::take(&mut self.data));
        let (top, itop, cycle, pairs, stalls) = (self.top, self.itop, self.cycle, self.pairs, self.stalls);
        // (the counters keep counting: they're for reports, not part of the VU)
        *self = Vu { code, data, top, itop, cycle, pairs, stalls, ..Vu::new(self.id) };
    }

    // ---- registers ---------------------------------------------------------------------------

    /// Write an integer register (16 bits; VI00 stays 0).
    pub fn set_vi(&mut self, n: usize, v: u32) {
        if n & 15 != 0 {
            self.vi_written = Some((n & 15, self.vi[n & 15]));
            self.vi[n & 15] = v as u16;
        }
    }

    /// An integer register as a conditional branch sees it. A branch reads its registers a
    /// stage early, so if the instruction just before it changed the register, the branch
    /// still sees the old value. (Sony's manual says to leave a gap there; real programs
    /// that don't, get the old value.)
    pub fn branch_vi(&self, n: usize) -> u16 {
        match self.vi_before {
            Some((r, old)) if r == n & 15 => old,
            _ => self.vi[n & 15],
        }
    }

    /// Write some fields of a float register (VF00 stays (0, 0, 0, 1)).
    pub fn write_vf(&mut self, (reg, mask, v): ops::VfWrite) {
        if reg == 0 { return; }
        for f in 0..4 {
            if mask & ops::bit(f) != 0 { self.vf[reg][f] = v[f]; }
        }
    }

    /// A float register as 128 bits (x in the low 32 bits), the way the EE sees it.
    pub fn vf128(&self, reg: usize) -> u128 { to128(self.vf[reg]) }

    pub fn set_vf128(&mut self, reg: usize, v: u128) {
        if reg != 0 { self.vf[reg] = from128(v); }
    }

    /// A new MAC flag from the float unit: the status flag's Z/S/U/O follow it, and so do
    /// their sticky copies (plus `sticky`, extra sticky bits from MADD's product).
    pub(crate) fn set_mac(&mut self, mac: u32, sticky: u32) {
        self.mac = mac & 0xFFFF;
        let mut sum = 0;
        for (n, group) in [0xF, 0xF0, 0xF00, 0xF000].iter().enumerate() {
            if mac & group != 0 { sum |= 1 << n; }
        }
        // (I and D, bits 4-5, belong to the divider and stay as they are)
        self.status = (self.status & 0xFF0) | sum | (sum << 6) | (sticky & 0xFC0);
    }

    /// The divider finished: I and D in the status flag say how it went (and stick).
    pub(crate) fn set_div_flags(&mut self, flags: u8) {
        // FLAG_I is bit 4 of the status flag, FLAG_D bit 5
        let id = ((flags & (float::FLAG_I | float::FLAG_D)) as u32) << 4;
        self.status = (self.status & !0x30) | id | (id << 6) | (self.status & 0xFC0);
    }

    /// The program counter as the TPC register shows it (in instruction pairs).
    pub fn tpc(&self) -> u32 { self.pc / 8 }

    // ---- memory ------------------------------------------------------------------------------

    /// Micro memory size mask (bytes).
    fn code_mask(&self) -> usize { self.code.len() - 1 }

    /// The instruction pair at a byte address: the lower instruction is the first word, the
    /// upper the second.
    pub fn fetch(&self, pc: u32) -> (u32, u32) {
        let a = pc as usize & self.code_mask() & !7;
        let w = |a: usize| u32::from_le_bytes(self.code[a..a + 4].try_into().unwrap());
        (w(a + 4), w(a))
    }

    /// Read a quadword of data memory. Addresses count quadwords (16 bytes) and wrap around.
    /// VU0's addresses 0x400-0x43F are VU1's registers instead (see `vu1_register`).
    pub fn load(&self, qaddr: u32, peer: &Peer) -> [u32; 4] {
        if self.id == 0 && qaddr & 0x400 != 0 {
            return peer.as_ref().map(|v| v.register_window(qaddr & 0x3F)).unwrap_or([0; 4]);
        }
        let a = (qaddr as usize * 16) & (self.data.len() - 1);
        std::array::from_fn(|f| u32::from_le_bytes(self.data[a + 4 * f..a + 4 * f + 4].try_into().unwrap()))
    }

    /// Write some fields of a quadword of data memory.
    pub fn store(&mut self, qaddr: u32, mask: u8, v: [u32; 4], peer: &mut Peer) {
        if self.id == 0 && qaddr & 0x400 != 0 {
            if let Some(vu1) = peer.as_mut() { vu1.register_window_write(qaddr & 0x3F, mask, v); }
            return;
        }
        let a = (qaddr as usize * 16) & (self.data.len() - 1);
        for f in 0..4 {
            if mask & ops::bit(f) != 0 { self.data[a + 4 * f..a + 4 * f + 4].copy_from_slice(&v[f].to_le_bytes()); }
        }
    }

    /// VU1's registers as VU0 sees them, at VU0 data addresses 0x4000-0x43FF (quadwords
    /// 0x400-0x43F): VF00-VF31 at 0x00-0x1F, VI00-VI15 at 0x20-0x2F, then status (0x30),
    /// MAC (0x31), clip (0x32), R (0x34), I (0x35), Q (0x36), P (0x37) and TPC (0x3A).
    /// Anything that isn't a float register is in the x field.
    fn register_window(&self, n: u32) -> [u32; 4] {
        let n = n as usize;
        let x = match n {
            0x00..=0x1F => return self.vf[n],
            0x20..=0x2F => self.vi[n - 0x20] as u32,
            0x30 => self.status,
            0x31 => self.mac,
            0x32 => self.clip,
            0x34 => self.r,
            0x35 => self.i,
            0x36 => self.q,
            0x37 => self.p,
            0x3A => self.tpc(),
            _ => 0,
        };
        [x, 0, 0, 0]
    }

    fn register_window_write(&mut self, n: u32, mask: u8, v: [u32; 4]) {
        let n = n as usize;
        if n < 0x20 { return self.write_vf((n, mask, v)); }
        if mask & 8 == 0 { return; }
        match n {
            0x20..=0x2F => self.set_vi(n - 0x20, v[0]),
            0x30 => self.status = (self.status & 0x3F) | (v[0] & 0xFC0),
            0x32 => self.clip = v[0] & 0xFF_FFFF,
            0x34 => self.r = 0x3F80_0000 | (v[0] & 0x7F_FFFF),
            0x35 => self.i = v[0],
            0x36 => self.q = v[0],
            0x37 => self.p = v[0],
            _ => {}
        }
    }

    /// XGKICK: VU1 hands a GS packet in its data memory to the GIF. The GIF isn't emulated
    /// yet, so the address is only remembered (and counted).
    fn xgkick(&mut self, qaddr: u32) {
        if self.gif_kicks.len() < 4096 { self.gif_kicks.push(qaddr & 0x3FF); }
    }
}

pub fn to128(v: [u32; 4]) -> u128 {
    v.iter().enumerate().fold(0, |acc, (f, &w)| acc | (w as u128) << (32 * f))
}

pub fn from128(v: u128) -> [u32; 4] { std::array::from_fn(|f| (v >> (32 * f)) as u32) }

// ---- COP2 control registers --------------------------------------------------------------
//
// The EE reaches VU0's integer registers and its control registers as COP2 registers 0-31
// (CFC2 / CTC2):
//
// | # | Register |
// | --- | --- |
// | 0-15 | VI00-VI15 |
// | 16 | status flag (only the sticky bits can be written) |
// | 17 | MAC flag (read only) |
// | 18 | clip flag |
// | 19 | reserved: reads 0x2E30 |
// | 20 | R (its 23 fraction bits) |
// | 21 | I |
// | 22 | Q |
// | 26 | TPC: where VU0's program is (or stopped) |
// | 27 | CMSAR0: where VCALLMSR starts VU0 |
// | 24 | reserved: keeps bits 2-3 and 10-11 |
// | 28 | FBRST: reset / force break / debug switches for both VUs (reads 0) |
// | 29 | VPU-STAT: whether each VU is running (read only) |
// | 31 | CMSAR1: writing it starts VU1 at that address |

/// FBRST bits (VU0 in bits 0-3, VU1 in bits 8-11)
const FB: u32 = 1; // force break
const RS: u32 = 2; // reset
const DE: u32 = 4; // the D bit stops the program
const TE: u32 = 8; // the T bit stops the program

pub fn ctrl_read(vu0: &Vu, vu1: &Vu, reg: usize) -> u32 {
    match reg {
        0..=15 => vu0.vi[reg] as u32,
        16 => vu0.status & 0xFFF,
        17 => vu0.mac & 0xFFFF,
        18 => vu0.clip & 0xFF_FFFF,
        // (what a real PS2 reads back: ps2autotests cpu/vu0_macro/transfer)
        19 => 0x2E30,
        20 => vu0.r & 0x7F_FFFF,
        21 => vu0.i,
        22 => vu0.q,
        26 => vu0.tpc(),
        27 => vu0.cmsar,
        24 => vu0.ctrl24,
        28 => 0,
        29 => {
            // VPU-STAT: bit 0 / 8 = VU0 / VU1 running, bit 1 / 9 = stopped on a D bit,
            // bit 2 / 10 = stopped on a T bit, bit 5 / 13 = the divider is busy, bit 14 = VU1's
            // EFU is busy. (Bit 7, VIF0 busy, and bit 12, VU1 waiting for the GIF, are never
            // set: GS2's VIF0 and XGKICK finish at once.)
            let one = |v: &Vu| (v.running as u32) | ((v.d_stopped as u32) << 1) | ((v.t_stopped as u32) << 2)
                | ((v.q_busy.is_some() as u32) << 5);
            one(vu0) | (one(vu1) << 8) | ((vu1.p_busy.is_some() as u32) << 14)
        }
        31 => vu1.cmsar,
        _ => 0,
    }
}

/// CTC2: write a control register.
pub fn ctrl_write(vu0: &mut Vu, vu1: &mut Vu, reg: usize, v: u32) {
    match reg {
        0 => {}
        1..=15 => vu0.set_vi(reg, v),
        16 => vu0.status = (vu0.status & 0x3F) | (v & 0xFC0),
        18 => vu0.clip = v & 0xFF_FFFF,
        20 => vu0.r = 0x3F80_0000 | (v & 0x7F_FFFF),
        21 => vu0.i = v,
        22 => vu0.q = v,
        24 => vu0.ctrl24 = v & 0x0C0C,
        27 => vu0.cmsar = v & 0xFFFF,
        28 => {
            for (vu, bits) in [(&mut *vu0, v & 0xF), (&mut *vu1, (v >> 8) & 0xF)] {
                if bits & RS != 0 { vu.reset(); }
                if bits & FB != 0 { vu.force_break(); }
                vu.d_enable = bits & DE != 0;
                vu.t_enable = bits & TE != 0;
            }
        }
        // CMSAR1: start VU1 there (ignored while VU1 is already running)
        31 => {
            vu1.cmsar = v & 0xFFFF;
            if !vu1.running { vu1.start(v & 0xFFFF); }
        }
        _ => {}
    }
}

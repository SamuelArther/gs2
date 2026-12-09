//! COP2: the EE driving VU0 directly ("macro mode").
//!
//! VU0 is wired to the EE as its coprocessor 2. The EE can:
//! - move registers in and out: QMFC2 / QMTC2 (a whole 128-bit float register), CFC2 / CTC2
//!   (integer and control registers, see `vu::ctrl_read`), LQC2 / SQC2 (a float register
//!   to/from memory, in `mod.rs` with the other loads and stores);
//! - run almost any VU0 instruction itself, one at a time (VADD, VMUL, VDIV, VLQI, ...: the
//!   "macro" instructions, CO bit 25 set);
//! - start a VU0 micro program: VCALLMS (at a fixed address) or VCALLMSR (at CMSAR0).
//!
//! While a micro program is running, VU0 is busy: a macro instruction waits until it ends.
//! QMFC2, CFC2, QMTC2 and CTC2 don't wait unless their bit 0 (the "interlock" bit, written
//! QMFC2.I etc.) is set: then QMFC2.I / CFC2.I wait for the program to end, and QMTC2.I /
//! CTC2.I wait for it to end or to reach an instruction with the M bit.
//!
//! The macro instruction word is the micro one with COP2's number on top:
//!
//! | Bits | What |
//! | --- | --- |
//! | 31-26 | 0x12 (COP2) |
//! | 25 | CO = 1 |
//! | 24-21 | dest (x y z w) |
//! | 20-16, 15-11, 10-6 | ft, fs, fd (or it, is, id) |
//! | 5-0 | the operation, the same numbers as micro mode's upper instructions; 0x30-0x35 are the integer maths (lower instructions), 0x38 / 0x39 VCALLMS / VCALLMSR, and 0x3C-0x3F the extended ones (7 bits: 0x00-0x2F upper, 0x30 and up lower) |
//!
//! GS2 runs macro instructions straight through: no pipeline timing yet (the EE would stall on
//! a busy register the same way VU0 does in micro mode).

use super::{Ee, Stop, sext32};
use crate::bus::Bus;
use crate::vu::{self, Vu};

impl Ee {
    /// VU0 is busy: run the same instruction again next cycle.
    fn wait_for_vu0(&mut self) -> Result<(), Stop> {
        self.wait = true;
        Ok(())
    }

    pub(super) fn cop2_op(&mut self, i: u32, bus: &mut Bus) -> Result<(), Stop> {
        // (VU0 or VU1 may start or change: the devices have to be looked at this cycle)
        bus.touched = true;
        let rt = ((i >> 16) & 31) as usize;
        let rd = ((i >> 11) & 31) as usize;
        let interlock = i & 1 != 0;
        let busy = bus.vu0.running;
        match (i >> 21) & 31 {
            0x01 => {
                // QMFC2
                if interlock && busy { return self.wait_for_vu0(); }
                self.set128(rt, bus.vu0.vf128(rd));
            }
            0x02 => {
                // CFC2
                if interlock && busy { return self.wait_for_vu0(); }
                self.set(rt, sext32(vu::ctrl_read(&bus.vu0, &bus.vu1, rd)));
            }
            0x05 => {
                // QMTC2
                if interlock && busy && !bus.vu0.m_passed { return self.wait_for_vu0(); }
                bus.vu0.set_vf128(rd, self.gpr[rt]);
            }
            0x06 => {
                // CTC2
                if interlock && busy && !bus.vu0.m_passed { return self.wait_for_vu0(); }
                vu::ctrl_write(&mut bus.vu0, &mut bus.vu1, rd, self.r(rt) as u32);
            }
            0x08 => {
                // BC2F / BC2T / BC2FL / BC2TL: branch on COP2's condition line, which says
                // "VU0 is running a micro program"
                let off = i as u16 as i16 as i32 as u32;
                match rt {
                    0 => self.branch(!busy, off),
                    1 => self.branch(busy, off),
                    2 => self.branch_likely(!busy, off),
                    3 => self.branch_likely(busy, off),
                    _ => return self.unknown(i, "BC2 with a strange condition"),
                }
            }
            0x10..=0x1F => {
                if busy { return self.wait_for_vu0(); }
                return self.vu0_macro(i, bus);
            }
            f => return self.unknown(i, format!("COP2 (VU0) {f:#04x}")),
        }
        Ok(())
    }

    /// A VU0 instruction run by the EE.
    fn vu0_macro(&mut self, i: u32, bus: &mut Bus) -> Result<(), Stop> {
        let funct = i & 63;
        let ext = ((i >> 4) & 0x7C) | (i & 3);
        let fields = i & 0x01FF_FFFF;
        let lower = match funct {
            // VCALLMS: start VU0's micro program at a 15-bit address (in instruction pairs)
            0x38 => { bus.vu0.start((i >> 6) & 0x7FFF); return Ok(()); }
            // VCALLMSR: start it at CMSAR0
            0x39 => { let at = bus.vu0.cmsar; bus.vu0.start(at); return Ok(()); }
            0x30..=0x35 => true,
            0x3C..=0x3F => ext >= 0x30,
            _ => false,
        };
        let (vu0, vu1) = (&mut bus.vu0, &mut bus.vu1);
        if lower {
            // a lower instruction: bits 31-25 = 0x40 in micro mode, the rest the same
            let out = match vu0.lower((0x40 << 25) | fields, 0, &mut Some(vu1)) {
                Ok(o) => o,
                Err(e) => return self.unknown(i, format!("VU0 macro: {e}")),
            };
            if out.branch.is_some() || out.p.is_some() {
                return self.unknown(i, "VU0 macro: not a macro instruction");
            }
            if let Some(w) = out.vf { vu0.write_vf(w); }
            if let Some((reg, v)) = out.vi { vu0.set_vi(reg, v); }
            if let Some(job) = out.q {
                vu0.q = job.value;
                vu0.set_div_flags(job.flags);
            }
        } else {
            let out = match vu0.upper(fields) {
                Ok(o) => o,
                Err(e) => return self.unknown(i, format!("VU0 macro: {e}")),
            };
            apply_upper(vu0, out);
        }
        Ok(())
    }
}

/// Write an upper instruction's answers straight away.
fn apply_upper(vu: &mut Vu, out: vu::ops::UpperOut) {
    if let Some((mask, v)) = out.acc {
        for f in 0..4 {
            if mask & vu::ops::bit(f) != 0 { vu.acc[f] = v[f]; }
        }
    }
    if let Some(w) = out.vf { vu.write_vf(w); }
    if let Some(m) = out.mac { vu.set_mac(m, out.sticky); }
    if let Some(c) = out.clip { vu.clip = c; }
}

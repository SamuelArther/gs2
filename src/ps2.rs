//! The whole machine (well, the part GS2 has so far): the EE and the IOP, their shared bus,
//! and the clock that keeps them in step.
//!
//! The EE runs at 294.912 MHz and the IOP at 36.864 MHz: exactly 8 EE cycles to one IOP cycle.
//! GS2 counts one instruction as one cycle on both, so the schedule is simply "8 EE
//! instructions, then 1 IOP instruction", and after each IOP instruction the SIF moves whatever
//! data both sides are ready for.

use crate::bus::Bus;
use crate::ee::{Ee, Stop};
use crate::iop::Iop;

/// EE cycles per IOP cycle.
pub const EE_PER_IOP: u64 = 8;

/// EE INTC interrupt numbers for the start and end of vertical blanking.
const INTC_VBLANK_START: u32 = 2;
const INTC_VBLANK_END: u32 = 3;

pub struct Ps2 {
    pub ee: Ee,
    pub iop: Iop,
    pub bus: Bus,
    /// EE cycles so far
    pub cycles: u64,
    /// print every EE instruction as it runs
    pub trace: bool,
    /// print every IOP instruction as it runs
    pub trace_iop: bool,
}

/// How things ended after `run`.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Ran all the instructions it was asked to.
    Finished,
    /// A CPU hit something it can't do yet.
    Stopped(Stop),
}

impl Ps2 {
    pub fn new(bios: Vec<u8>) -> Ps2 {
        Ps2 { ee: Ee::new(), iop: Iop::new(), bus: Bus::new(bios), cycles: 0, trace: false, trace_iop: false }
    }

    /// Turn the log and the CPUs' printing off (for tests).
    pub fn quiet(&mut self) {
        self.bus.io.verbose = false;
        self.bus.iop_io.verbose = false;
    }

    /// Run one EE instruction, and let the same amount of time pass for everything else
    /// (including an IOP instruction every 8th time).
    pub fn step(&mut self) -> Result<(), Stop> {
        if self.trace {
            let pc = self.ee.pc;
            let op = self.bus.read32(pc);
            println!("{:>10}  ee  {pc:08x}: {op:08x}", self.ee.steps);
        }
        self.ee.step(&mut self.bus)?;
        self.bus.tick_vus();
        for (unit, vu) in [(0, &mut self.bus.vu0), (1, &mut self.bus.vu1)] {
            if let Some((pc, op, what)) = vu.error.take() { return Err(Stop::Vu { unit, pc, op, what }); }
        }
        self.bus.io.tick(1);
        self.cycles += 1;
        if self.cycles.is_multiple_of(EE_PER_IOP) { self.step_iop()?; }
        Ok(())
    }

    fn step_iop(&mut self) -> Result<(), Stop> {
        if self.trace_iop {
            let pc = self.iop.pc;
            let op = self.bus.iop_read32(pc);
            println!("{:>10}  iop {pc:08x}: {op:08x}", self.iop.steps);
        }
        self.iop.step(&mut self.bus)?;
        let video = self.bus.iop_io.tick(1);
        // the EE hears about vertical blanking too, through its own interrupt controller
        if video.vblank_start { self.bus.io.intc_stat |= 1 << INTC_VBLANK_START; }
        if video.vblank_end { self.bus.io.intc_stat |= 1 << INTC_VBLANK_END; }
        self.bus.run_sif();
        Ok(())
    }

    /// Run up to `steps` EE instructions (and the IOP alongside).
    pub fn run(&mut self, steps: u64) -> Outcome {
        for _ in 0..steps {
            if let Err(stop) = self.step() { return Outcome::Stopped(stop); }
        }
        Outcome::Finished
    }
}

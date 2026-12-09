//! The whole machine (well, the part GS2 has so far): the EE CPU and its bus.

use crate::bus::Bus;
use crate::ee::{Ee, Stop};

pub struct Ps2 {
    pub ee: Ee,
    pub bus: Bus,
    /// print every instruction as it runs
    pub trace: bool,
}

/// How things ended after `run`.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Ran all the instructions it was asked to.
    Finished,
    /// The CPU hit something it can't do yet.
    Stopped(Stop),
}

impl Ps2 {
    pub fn new(bios: Vec<u8>) -> Ps2 {
        Ps2 { ee: Ee::new(), bus: Bus::new(bios), trace: false }
    }

    /// Run one instruction, and let the same amount of time pass for the timers.
    pub fn step(&mut self) -> Result<(), Stop> {
        if self.trace {
            let pc = self.ee.pc;
            let op = self.bus.read32(pc);
            println!("{:>10}  {pc:08x}: {op:08x}", self.ee.steps);
        }
        let r = self.ee.step(&mut self.bus);
        self.bus.io.tick(1);
        r
    }

    /// Run up to `steps` instructions.
    pub fn run(&mut self, steps: u64) -> Outcome {
        for _ in 0..steps {
            if let Err(stop) = self.step() { return Outcome::Stopped(stop); }
        }
        Outcome::Finished
    }
}

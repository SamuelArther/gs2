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
    /// start the disc's program straight away instead of the BIOS's menu ("fast boot")
    pub fast_boot: bool,
    /// what fast boot did (or why it couldn't)
    pub boot_note: Option<String>,
    /// buttons to hold on the controller in port 1, and when
    pub presses: Vec<Press>,
    /// The devices next to the EE (VUs, VIFs, DMAC) were idle after the last cycle they were
    /// looked at, and nothing has poked them since: they can only let the clock pass. (A speed
    /// trick that changes nothing; see `step`. Anything that changes the devices from outside
    /// the emulated machine between steps, other than through `bus.write32` and friends,
    /// should call `wake`.)
    devices_quiet: bool,
    /// Run in blocks (`run_block`), the way a recompiler will: `GS2_JIT=1`. Off by default,
    /// and the default way (`step`) doesn't change with it.
    pub jit: bool,
    /// For checking the lockstep harness (`jit::lockstep`): flip a bit of EE register 1 after
    /// block number N, a deliberate difference it has to catch at exactly that block.
    pub jit_inject: Option<u64>,
    /// blocks run so far
    pub jit_blocks: u64,
    /// steps that looked at the devices properly (not the quiet way), for blocks to end at
    looked: u64,
}

/// Holding buttons down (see `pad.rs` for the bits) from EE cycle `at` for `len` cycles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Press {
    pub at: u64,
    pub len: u64,
    pub buttons: u16,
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
        Ps2 { ee: Ee::new(), iop: Iop::new(), bus: Bus::new(bios), cycles: 0, trace: false, trace_iop: false, fast_boot: false, boot_note: None, presses: vec![], devices_quiet: false,
            jit: std::env::var("GS2_JIT").is_ok_and(|v| v == "1"), jit_inject: None, jit_blocks: 0, looked: 0 }
    }

    /// Put a disc image in the drive.
    pub fn insert_disc(&mut self, path: &std::path::Path) -> std::io::Result<()> {
        let disc = crate::iop::cdvd::Disc::open(path)?;
        self.bus.iop_io.cdvd.insert(disc);
        Ok(())
    }

    /// Fast boot: the kernel is about to start the menu program (OSDSYS), so put the disc's
    /// program (SYSTEM.CNF's BOOT2) in memory instead and start that, as the menu would. The
    /// kernel's copy of the program's name (its argv[0]) is changed to match.
    fn boot_disc(&mut self) -> Result<String, String> {
        let disc = self.bus.iop_io.cdvd.disc.as_mut().ok_or("no disc")?;
        let path = crate::iso::boot_path(disc).ok_or("no SYSTEM.CNF with a BOOT2 line")?;
        let entry = crate::iso::find(disc, &path).ok_or(format!("{path} isn't on the disc"))?;
        let file = crate::iso::read(disc, entry);
        let elf = crate::iso::parse_elf(&file).ok_or(format!("{path} isn't an ELF"))?;
        for (addr, bytes, zeros) in &elf.pieces {
            let at = (*addr & 0x1FFF_FFFF) as usize;
            let end = at + bytes.len() + *zeros as usize;
            if end > self.bus.ram.len() { return Err(format!("{path} doesn't fit in memory")); }
            self.bus.ram[at..at + bytes.len()].copy_from_slice(bytes);
            self.bus.ram[at + bytes.len()..end].fill(0);
        }
        // the kernel's copies of "rom0:OSDSYS" that have room after them
        let old = b"rom0:OSDSYS\0";
        let mut at = 0;
        while let Some(i) = self.bus.ram[at..0x10_0000].windows(old.len()).position(|w| w == old) {
            let a = at + i;
            if self.bus.ram[a + old.len()..a + 48].iter().all(|&b| b == 0) {
                self.bus.ram[a..a + path.len()].copy_from_slice(path.as_bytes());
            }
            at = a + old.len();
        }
        self.ee.set_pc(elf.entry);
        Ok(format!("fast boot: {path} ({} bytes), starting at {:08x}", file.len(), elf.entry))
    }

    /// Turn the log and the CPUs' printing off (for tests).
    pub fn quiet(&mut self) {
        self.bus.io.verbose = false;
        self.bus.iop_io.verbose = false;
    }

    /// Look at the devices properly on the next step (after changing them from outside).
    pub fn wake(&mut self) { self.devices_quiet = false; }

    /// Run one EE instruction, and let the same amount of time pass for everything else
    /// (including an IOP instruction every 8th time).
    ///
    /// Most cycles the devices next to the EE have nothing to do (no micro program, nothing
    /// for the VIFs, every DMA channel waiting on a device with no data): then all their cycle
    /// does is let the DMAC's clock go by. Once they've been seen idle, that's all that's done
    /// for them, until the EE touches a hardware register or COP2 (`bus.touched`), or the IOP
    /// side hands the DMAC data or the GS a VSYNC. The result is exactly the same.
    #[inline]
    pub fn step(&mut self) -> Result<(), Stop> {
        // the first user program (0x0010_0000 and up) the kernel starts is the BIOS's menu
        if self.fast_boot && (0x0010_0000..0x0200_0000).contains(&self.ee.pc) {
            self.fast_boot = false;
            self.devices_quiet = false;
            self.boot_note = Some(self.boot_disc().unwrap_or_else(|e| format!("fast boot failed: {e}")));
        }
        if self.trace {
            let pc = self.ee.pc;
            let op = self.bus.read32(pc);
            println!("{:>10}  ee  {pc:08x}: {op:08x}", self.ee.steps);
        }
        self.ee.step(&mut self.bus)?;
        if self.devices_quiet && !self.bus.touched && self.bus.vus_idle() {
            self.bus.tick_vus_idle();
        } else {
            self.looked += 1;
            self.bus.touched = false;
            self.bus.tick_vus();
            // (looked at before taking: taking writes, and this runs every cycle)
            if self.bus.vu0.error.is_some() || self.bus.vu1.error.is_some() {
                self.devices_quiet = false;
                for (unit, vu) in [(0, &mut self.bus.vu0), (1, &mut self.bus.vu1)] {
                    if let Some((pc, op, what)) = vu.error.take() { return Err(Stop::Vu { unit, pc, op, what }); }
                }
            }
            self.devices_quiet = self.bus.devices_idle();
        }
        self.bus.io.tick1();
        self.cycles += 1;
        if !self.presses.is_empty() && self.cycles.is_multiple_of(1024) { self.hold_buttons(); }
        if self.cycles.is_multiple_of(EE_PER_IOP) {
            let quiet = self.devices_quiet;
            self.devices_quiet = false;
            self.step_iop()?;
            // the IOP side can only have handed the DMAC something (SIF) or the GS a VSYNC
            self.devices_quiet = quiet && !self.bus.gif.gs.irq && self.bus.dmac_idle();
        }
        Ok(())
    }

    /// Set the controller's buttons from `presses` (and forget the ones that are over).
    fn hold_buttons(&mut self) {
        let now = self.cycles;
        self.presses.retain(|p| p.at + p.len > now);
        let held = self.presses.iter().filter(|p| p.at <= now).fold(0, |b, p| b | p.buttons);
        if let Some(pad) = self.bus.iop_io.sio2.pads[0].as_mut() { pad.buttons = held; }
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
        if video.vblank_start {
            self.bus.io.intc_stat |= 1 << INTC_VBLANK_START;
            self.bus.gif.gs.vsync();
        }
        if video.vblank_end { self.bus.io.intc_stat |= 1 << INTC_VBLANK_END; }
        self.bus.run_sif();
        if !self.bus.iop_io.cdvd.buffer.is_empty() { self.bus.cdvd_dma(); }
        Ok(())
    }

    /// Run up to `steps` EE instructions (and the IOP alongside).
    pub fn run(&mut self, steps: u64) -> Outcome {
        if self.jit { return self.run_blocks(steps); }
        self.run_steps(steps)
    }

    /// `run` a `step` at a time. (This is the only place in GS2 itself that calls `step`, so
    /// the compiler builds `step`, and the EE's, into this loop: anything else that wants to
    /// step comes through here, `run_steps(1)`.)
    #[inline(never)]
    pub fn run_steps(&mut self, steps: u64) -> Outcome {
        for _ in 0..steps {
            if let Err(stop) = self.step() { return Outcome::Stopped(stop); }
        }
        Outcome::Finished
    }

    /// Steps so far that looked at the devices properly (not the quiet way): where blocks end.
    pub fn looked(&self) -> u64 { self.looked }

    // ---- blocks (the recompiler plan's stage 0: see `jit`) ------------------------------------

    /// `run`, a block at a time.
    #[inline(never)]
    fn run_blocks(&mut self, steps: u64) -> Outcome {
        let mut left = steps;
        while left > 0 {
            match self.run_block(left) {
                Ok(n) => left -= n,
                Err((_, stop)) => return Outcome::Stopped(stop),
            }
        }
        Outcome::Finished
    }

    /// Run one block of at most `limit` EE instructions, and say how many ran. On a stop,
    /// how many ran before the one that stopped (which, as with `step`, is part done).
    ///
    /// A block is the stretch a recompiled block may cover with nothing changed: it only starts
    /// when the devices next to the EE are quiet and untouched (and with no trace, no button
    /// presses and no fast boot waiting), and it ends at the IOP's next turn, before the EE
    /// timers' next event, or straight after the EE touches a register (or starts a VU). Inside
    /// it, all each cycle needs besides the instruction is the DMAC's clock going by, the timers
    /// being owed one more cycle (their next event can't come before the block's last cycle)
    /// and the count. For now each instruction is still a whole `step`; a recompiled block
    /// will take their place (and owe the timers the whole block at once). `jit::lockstep`
    /// checks all of it against `step` alone.
    pub fn run_block(&mut self, limit: u64) -> Result<u64, (u64, Stop)> {
        self.jit_blocks += 1;
        let r = self.block(limit);
        if self.jit_inject == Some(self.jit_blocks) { self.ee.gpr[1] ^= 1; }
        r
    }

    fn block(&mut self, limit: u64) -> Result<u64, (u64, Stop)> {
        // (`step`'s quiet way, as it is before the first instruction)
        let ok = self.devices_quiet && !self.bus.touched && self.bus.vus_idle()
            && !self.fast_boot && !self.trace && self.presses.is_empty();
        let n = if !ok || limit <= 1 {
            1
        } else {
            // up to and including the cycle after which the IOP has its turn
            let to_iop = EE_PER_IOP - self.cycles % EE_PER_IOP;
            to_iop.min(limit).min(self.bus.io.cycles_to_event())
        };
        let looked = self.looked;
        for i in 0..n {
            if let Outcome::Stopped(stop) = self.run_steps(1) { return Err((i, stop)); }
            if self.looked != looked { return Ok(i + 1); }
        }
        Ok(n)
    }
}

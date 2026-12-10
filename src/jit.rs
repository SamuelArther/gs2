//! The recompiler's groundwork (stage 0 of the plan): blocks, and the lockstep harness that
//! checks them.
//!
//! `Ps2::run_block` runs the EE a block at a time, the way recompiled code will (see it for
//! where blocks start and end). `lockstep` runs one machine in blocks and another, the oracle,
//! one `step` at a time, and compares everything about the two after every block: both CPUs,
//! the EE's timers, interrupt controller and DMAC, and the count. Memory (EE RAM, scratchpad,
//! the VUs', IOP RAM and the SPU2's) is compared every `mem_every` blocks and at the end, so a
//! difference there is found somewhere in the blocks since the last look.
//!
//! The blocks are only used with `GS2_JIT=1` (`Ps2::jit`): the normal way of running is `step`,
//! unchanged.

use crate::ee::Stop;
use crate::ps2::{EE_PER_IOP, Ps2};

/// Where two machines stopped being the same.
#[derive(Debug)]
pub struct Divergence {
    /// the block after which it was seen (counting all the candidate's blocks, `Ps2::jit_blocks`)
    pub block: u64,
    /// EE cycles by then (the oracle's)
    pub cycles: u64,
    /// for memory: the first block it could have happened in
    pub since: u64,
    /// what differs, "name: candidate vs oracle"
    pub what: Vec<String>,
}

impl std::fmt::Display for Divergence {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        if self.since == self.block {
            write!(f, "different after block {} (cycle {}):", self.block, self.cycles)?;
        } else {
            write!(f, "different in blocks {}..={} (by cycle {}):", self.since, self.block, self.cycles)?;
        }
        for w in self.what.iter().take(16) { write!(f, "\n  {w}")?; }
        Ok(())
    }
}

/// The CPUs and the EE's devices next to them, as (name, value) pairs.
pub fn state(p: &Ps2, o: &mut Vec<(&'static str, u128)>) {
    o.clear();
    o.push(("cycles", p.cycles as u128));
    o.push(("touched", p.bus.touched as u128));
    p.ee.state(o);
    p.iop.state(o);
    p.bus.io.state(o);
    p.bus.dmac.state(o);
    o.push(("iop i_stat", p.bus.iop_io.i_stat as u128));
    o.push(("iop i_mask", p.bus.iop_io.i_mask as u128));
}

/// The memories, by name.
fn memories(p: &Ps2) -> [(&'static str, &[u8]); 8] {
    let b = &p.bus;
    [("ram", &b.ram), ("scratch", &b.scratch), ("iop ram", &b.iop_ram), ("iop scratch", &b.iop_scratch),
     ("vu0 code", &b.vu0.code), ("vu0 data", &b.vu0.data), ("vu1 code", &b.vu1.code), ("vu1 data", &b.vu1.data)]
}

fn compare_memory(cand: &Ps2, oracle: &Ps2, what: &mut Vec<String>) {
    for ((name, x), (_, y)) in memories(cand).into_iter().zip(memories(oracle)) {
        if x != y {
            let i = x.iter().zip(y).position(|(a, b)| a != b).unwrap_or(x.len().min(y.len()));
            what.push(format!("{name}[{i:#x}]: {:#04x} vs {:#04x}", x.get(i).copied().unwrap_or(0), y.get(i).copied().unwrap_or(0)));
        }
    }
    let (x, y) = (&cand.bus.iop_io.spu2.ram, &oracle.bus.iop_io.spu2.ram);
    if x != y {
        let i = x.iter().zip(y).position(|(a, b)| a != b).unwrap_or(0);
        what.push(format!("spu2 ram[{i:#x}]: {:#06x} vs {:#06x}", x[i], y[i]));
    }
}

/// Run `cand` in blocks and `oracle` a `step` at a time for `steps` EE instructions (fewer if
/// they stop), comparing them after every block, and checking each block kept to the rules
/// (`Ps2::run_block`): no longer than one instruction if it crossed the IOP's turn or the EE
/// timers' next event, and ending at the first step that had to look at the devices. Both
/// must start the same. The number of blocks run, or where they first differ.
pub fn lockstep(cand: &mut Ps2, oracle: &mut Ps2, steps: u64, mem_every: u64) -> Result<u64, Divergence> {
    let (mut a, mut b) = (Vec::new(), Vec::new());
    let (mut ran, mut blocks, mut since) = (0, 0, cand.jit_blocks + 1);
    let mut what = Vec::new();
    while ran < steps {
        let got = cand.run_block(steps - ran);
        blocks += 1;
        // the oracle runs the same instructions (and stops the same way, if the candidate did)
        let (n, stop) = match got { Ok(n) => (n, None), Err((n, s)) => (n + 1, Some(s)) };
        let (start, to_event) = (oracle.cycles, oracle.bus.io.cycles_to_event());
        let mut ostop: Option<Stop> = None;
        for k in 0..n {
            let looked = oracle.looked();
            if let crate::ps2::Outcome::Stopped(e) = oracle.run_steps(1) { ostop = Some(e); break; }
            if oracle.looked() != looked && k + 1 < n {
                what.push(format!("the block went on after its step {} of {n} looked at the devices", k + 1));
            }
        }
        if n > 1 && start % EE_PER_IOP + n > EE_PER_IOP { what.push(format!("a block of {n} from cycle {start} crossed the IOP's turn")); }
        if n > 1 && n > to_event { what.push(format!("a block of {n} went past the timers' event {to_event} away")); }
        ran += n;
        state(cand, &mut a);
        state(oracle, &mut b);
        if stop != ostop { what.push(format!("stop: {stop:?} vs {ostop:?}")); }
        if a.len() != b.len() { what.push("the state lists differ in length".into()); }
        for (x, y) in a.iter().zip(&b) {
            if x.1 != y.1 { what.push(format!("{}: {:#x} vs {:#x}", x.0, x.1, y.1)); }
        }
        let block = cand.jit_blocks;
        if !what.is_empty() { return Err(Divergence { block, cycles: oracle.cycles, since: block, what }); }
        let last = stop.is_some() || ran >= steps;
        if last || blocks % mem_every.max(1) == 0 {
            compare_memory(cand, oracle, &mut what);
            if !what.is_empty() { return Err(Divergence { block, cycles: oracle.cycles, since, what }); }
            since = block + 1;
        }
        if stop.is_some() { break; }
    }
    Ok(blocks)
}

#[cfg(test)]
mod tests;

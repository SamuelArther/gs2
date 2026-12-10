//! Micro mode: a VU running its own program out of its micro memory.
//!
//! Every clock cycle the VU starts one instruction pair: the upper instruction (float maths)
//! and the lower one (everything else) together. Answers don't appear at once; they come out
//! of the end of a pipeline:
//!
//! - Float maths (and lower instructions that write float registers, like LQ and MOVE) take 4
//!   cycles. An instruction that needs a register still on its way waits ("stalls") until it
//!   arrives. So two dependent ADDs in a row cost 1 + 3 stalled + 1 cycles.
//! - The MAC, status and clip flags come out of the same pipeline: an instruction that reads
//!   them (FMAND, FSAND, FCAND, ...) sees the flags of the instruction 4 cycles before it,
//!   without waiting.
//! - The divider (DIV, SQRT: 7 cycles, RSQRT: 13) writes Q when it's done. Until then Q still
//!   holds the old answer, and nothing waits for it except WAITQ and another divide.
//! - VU1's EFU works the same way with P (WAITP, or another EFU instruction, waits).
//! - Integer instructions are done in one cycle, except integer loads (ILW, ILWR), which take
//!   4 like the float loads, and make an instruction that needs the register wait.
//! - FCSET and FSSET also take 4 cycles to change the flags.
//! - A conditional branch sees the integer register an instruction right before it just
//!   changed. ps2tek ("VU Pipelining", Integer Pipeline): "all integer instructions have a
//!   latency of 1 cycle due to pipeline bypassing", and integer loads go down the FMAC
//!   pipeline with its hazard checks (so a branch on an ILW/ILWR answer waits for it, like
//!   any other reader). The docs don't spell out branches, or flag reads like FCAND / FMAND /
//!   FSAND, as readers of that bypass: treating them the same is GS2's choice, and it matches
//!   what GTA III needs (its clipping code tests FCAND's answer with the very next branch).
//! - If both halves of a pair write the same float register, the upper one wins and the
//!   lower one's answer is thrown away (all of it, even fields the upper one didn't write).
//! - ACC is passed straight down the float pipeline, so MULA followed by MADD never waits.
//!
//! The five top bits of the upper instruction:
//!
//! | Bit | Name | What it does |
//! | --- | --- | --- |
//! | 31 | I | The lower half isn't an instruction: it's a float to put in the I register |
//! | 30 | E | The end: the next pair (the "delay slot") still runs, then the program stops |
//! | 29 | M | (VU0) Lets the EE's waiting QMTC2.I / CTC2.I through |
//! | 28 | D | Debug break: stops the program and interrupts the EE, if FBRST's DE bit is on |
//! | 27 | T | The same, with FBRST's TE bit |
//!
//! Branches have a delay slot too: the pair after a branch runs before the branch lands.
//! A D or T bit stops the program right after its pair, except on a branch, where the delay
//! slot runs first (and the program stops at the branch target).
//!
//! (All of this is from Sony's VU User's Manual, chapter 4 on the pipeline, except where
//! noted.)

use super::ops::{self, LowerOut, UpperOut};
use super::{Busy, Peer, Pending, Vu};

const BIT_I: u32 = 1 << 31;
const BIT_E: u32 = 1 << 30;
const BIT_M: u32 = 1 << 29;
const BIT_D: u32 = 1 << 28;
const BIT_T: u32 = 1 << 27;

/// How long float register writes take to come out of the pipeline.
pub const FMAC_LATENCY: u64 = 4;

impl Vu {
    /// Start a micro program at `addr` (counted in instruction pairs, 8 bytes each).
    pub fn start(&mut self, addr: u32) {
        self.pc = (addr * 8) & self.code_mask() as u32;
        self.started_at = self.pc / 8;
        self.running = true;
        self.branch_to = None;
        self.ending = false;
        self.m_passed = false;
        self.d_stopped = false;
        self.t_stopped = false;
    }

    /// FBRST's "force break": stop now.
    pub fn force_break(&mut self) {
        if self.running { self.finish(); }
    }

    /// Run one clock cycle: start the next instruction pair, unless it has to wait.
    pub fn tick(&mut self, peer: &mut Peer) {
        if !self.running { return; }
        self.cycle += 1;
        self.retire();
        let pc = self.pc;
        let (upper, lower) = self.fetch(pc);
        if self.must_wait(upper, lower) {
            self.stalls += 1;
            return;
        }

        let up = match self.upper(upper) {
            Ok(u) => u,
            Err(e) => return self.fail(pc, upper, lower, e),
        };
        let low = if upper & BIT_I != 0 {
            LowerOut::default()
        } else {
            match self.lower(lower, pc, peer) {
                Ok(l) => l,
                Err(e) => return self.fail(pc, upper, lower, e),
            }
        };
        let branched = low.branch.is_some();
        // a branch in the pair before this one lands after this pair (its delay slot)
        let landing = self.branch_to.take();
        self.issue(up, low);
        // the I bit: the lower word goes into I, after the upper instruction has read the old I
        if upper & BIT_I != 0 { self.i = lower; }
        self.pairs += 1;

        if upper & BIT_M != 0 { self.m_passed = true; }
        let was_ending = self.ending;
        if upper & BIT_E != 0 { self.ending = true; }
        // move on: to the branch target if the pair before this one branched
        self.pc = match landing {
            Some(to) => to & self.code_mask() as u32,
            None => (pc + 8) & self.code_mask() as u32,
        };
        let debug_stop = if upper & BIT_D != 0 && self.d_enable {
            1
        } else if upper & BIT_T != 0 && self.t_enable {
            2
        } else {
            0
        };
        let stop_now = std::mem::take(&mut self.stop_after_slot);
        if was_ending {
            self.finish();
        } else if stop_now != 0 {
            self.debug_stop(stop_now);
        } else if debug_stop != 0 && branched {
            // a D / T bit on a branch: the delay slot runs first
            self.stop_after_slot = debug_stop;
        } else if debug_stop != 0 {
            self.debug_stop(debug_stop);
        }
    }

    /// Run until the program ends (or `limit` cycles pass). For tests and simple callers.
    pub fn run(&mut self, limit: u64, peer: &mut Peer) -> u64 {
        let start = self.cycle;
        for _ in 0..limit {
            if !self.running { break; }
            self.tick(peer);
        }
        self.cycle - start
    }

    /// A D or T bit stopped the program: tell the EE.
    fn debug_stop(&mut self, why: u8) {
        if why == 1 { self.d_stopped = true } else { self.t_stopped = true }
        self.interrupt = true;
        self.finish();
    }

    /// Does this pair have to wait for something still in the pipeline?
    fn must_wait(&self, upper: u32, lower: u32) -> bool {
        let up = Vu::upper_reads(upper);
        let i_bit = upper & BIT_I != 0;
        let (low, needs_q, needs_p) = if i_bit { ([(0, 0); 2], false, false) } else { Vu::lower_reads(lower) };
        let busy = |(reg, mask): (usize, u8)| {
            reg != 0 && mask != 0 && self.pending.iter().any(|p| matches!(p.vf, Some((r, m, _)) if r == reg && m & mask != 0))
        };
        let vi_busy = !i_bit && ops::lower_vi_reads(lower).iter().any(|&n| n != 0 && self.vi_pending.iter().any(|&(_, r, _)| r == n));
        up.into_iter().chain(low).any(busy) || vi_busy || (needs_q && self.q_busy.is_some()) || (needs_p && self.p_busy.is_some())
    }

    /// Send a pair's answers into the pipeline.
    fn issue(&mut self, up: UpperOut, low: LowerOut) {
        let ready = self.cycle + FMAC_LATENCY;
        // ACC goes straight through (see the top of this file)
        if let Some((mask, v)) = up.acc {
            for f in 0..4 {
                if mask & ops::bit(f) != 0 { self.acc[f] = v[f]; }
            }
        }
        // both halves writing the same register: the upper one wins
        let low_vf = match (low.vf, up.vf) {
            (Some((l, ..)), Some((u, ..))) if l == u => None,
            (l, _) => l,
        };
        if low_vf.is_some() || low.clip.is_some() || low.sticky.is_some() {
            self.pending.push_back(Pending { ready, vf: low_vf, mac: None, mac_sticky: 0, clip: low.clip, sticky: low.sticky });
        }
        if up.vf.is_some() || up.mac.is_some() || up.clip.is_some() {
            self.pending.push_back(Pending { ready, vf: up.vf, mac: up.mac, mac_sticky: up.sticky, clip: up.clip, sticky: None });
        }
        if let Some((reg, v)) = low.vi { self.vi_pending.push_back((ready, reg, v)); }
        if let Some(job) = low.q { self.q_busy = Some(Busy { ready: self.cycle + job.latency, job }); }
        if let Some(job) = low.p { self.p_busy = Some(Busy { ready: self.cycle + job.latency, job }); }
        if let Some(to) = low.branch { self.branch_to = Some(to); }
    }

    /// Write everything that has come out of the end of the pipeline by now.
    fn retire(&mut self) {
        while self.pending.front().is_some_and(|p| p.ready <= self.cycle) {
            let p = self.pending.pop_front().unwrap();
            self.apply(p);
        }
        while self.vi_pending.front().is_some_and(|p| p.0 <= self.cycle) {
            let (_, reg, v) = self.vi_pending.pop_front().unwrap();
            self.set_vi(reg, v);
        }
        if let Some(b) = self.q_busy.filter(|b| b.ready <= self.cycle) {
            self.q = b.job.value;
            self.set_div_flags(b.job.flags);
            self.q_busy = None;
        }
        if let Some(b) = self.p_busy.filter(|b| b.ready <= self.cycle) {
            self.p = b.job.value;
            self.p_busy = None;
        }
    }

    fn apply(&mut self, p: Pending) {
        if let Some(w) = p.vf { self.write_vf(w); }
        if let Some(m) = p.mac { self.set_mac(m, p.mac_sticky); }
        if let Some(c) = p.clip { self.clip = c; }
        if let Some(st) = p.sticky { self.status = (self.status & 0x3F) | st; }
    }

    /// The program ended (or was stopped): let everything still in the pipeline finish.
    fn finish(&mut self) {
        self.running = false;
        self.ending = false;
        self.branch_to = None;
        self.stop_after_slot = 0;
        while let Some(p) = self.pending.pop_front() { self.apply(p); }
        while let Some((_, reg, v)) = self.vi_pending.pop_front() { self.set_vi(reg, v); }
        if let Some(b) = self.q_busy.take() {
            self.q = b.job.value;
            self.set_div_flags(b.job.flags);
        }
        if let Some(b) = self.p_busy.take() { self.p = b.job.value; }
    }

    fn fail(&mut self, pc: u32, upper: u32, lower: u32, what: String) {
        self.error = Some((pc, (upper as u64) << 32 | lower as u64, what));
        self.finish();
    }
}

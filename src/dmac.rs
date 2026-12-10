//! The EE's DMA controller (DMAC): ten channels that move data between memory and the devices
//! while the CPU gets on with something else.
//!
//! | Ch | Address | Device | Direction | Modes |
//! | --- | --- | --- | --- | --- |
//! | 0 | 0x1000_8000 | VIF0 | to it | normal, source chain |
//! | 1 | 0x1000_9000 | VIF1 | either (from it = reading back from the GS) | normal, source chain |
//! | 2 | 0x1000_A000 | GIF (PATH3) | to it | normal, source chain |
//! | 3 | 0x1000_B000 | IPU, out | from it | normal |
//! | 4 | 0x1000_B400 | IPU, in | to it | normal, source chain |
//! | 5 | 0x1000_C000 | SIF0 (IOP to EE) | from it | normal, destination chain |
//! | 6 | 0x1000_C400 | SIF1 (EE to IOP) | to it | normal, source chain |
//! | 7 | 0x1000_C800 | SIF2 | either | normal, chain |
//! | 8 | 0x1000_D000 | scratchpad to memory | from it | normal, destination chain, interleave |
//! | 9 | 0x1000_D400 | memory to scratchpad | to it | normal, source chain, interleave |
//!
//! Each channel's registers (offsets from its address):
//!
//! | Offset | Name | What |
//! | --- | --- | --- |
//! | 0x00 | CHCR | bit 0 DIR (1 = from memory), bits 2-3 MOD (0 normal, 1 chain, 2 interleave), bits 4-5 ASP (how deep in CALLs), bit 6 TTE (send the tag too), bit 7 TIE (a tag's IRQ bit ends the chain), bit 8 STR (running), bits 16-31 the last tag's top half |
//! | 0x10 | MADR | where the data is (bit 31 = in the scratchpad) |
//! | 0x20 | QWC | quadwords left |
//! | 0x30 | TADR | where the next tag is |
//! | 0x40, 0x50 | ASR0, ASR1 | where CALL tags come back to |
//! | 0x80 | SADR | (channels 8, 9) the address in the scratchpad |
//!
//! And the controller's own (Sony's EE User's Manual, chapter 5):
//!
//! | Address | Name | What |
//! | --- | --- | --- |
//! | 0x1000_E000 | D_CTRL | bit 0 DMAE (on), bits 2-3 MFD (MFIFO drain: 2 = VIF1, 3 = GIF), bits 4-5 STS (stall source: 1 SIF0, 2 from-SPR, 3 from-IPU), bits 6-7 STD (stall drain: 1 VIF1, 2 GIF, 3 SIF1) |
//! | 0x1000_E010 | D_STAT | bits 0-9 CIS (channel finished), 13 SIS (stall), 14 MEIS (MFIFO empty), 15 BEIS (bus error); 16-25, 29, 30 the matching masks. Writing 1 clears a low bit and flips a mask bit |
//! | 0x1000_E020 | D_PCR | bits 0-9 CPC (which channels BC0F/BC0T look at), 16-25 CDE (which channels may run, if bit 31 PCE is set) |
//! | 0x1000_E030 | D_SQWC | interleave: bits 0-7 SQWC (quadwords to skip), 16-23 TQWC (quadwords to move) |
//! | 0x1000_E040 | D_RBSR | the MFIFO ring's size, minus 16 (a mask) |
//! | 0x1000_E050 | D_RBOR | the MFIFO ring's start |
//! | 0x1000_E060 | D_STADR | the stall address |
//! | 0x1000_F520 / F590 | D_ENABLER / W | bit 16 holds every channel |
//!
//! **Chain mode.** Source chain (memory to a device) follows a list of 128-bit DMAtags in memory,
//! each saying how many quadwords, where they are and where the next tag is: bits 0-15 QWC,
//! 28-30 ID, 31 IRQ, 32-62 ADDR, 63 ADDR is in the scratchpad. The IDs: 0 refe (data at ADDR,
//! then stop), 1 cnt (data after the tag, next tag after the data), 2 next (data after the tag,
//! next tag at ADDR), 3 ref and 4 refs (data at ADDR, next tag after this one; refs obeys the
//! stall address), 5 call (data after the tag, next tag at ADDR, come back later), 6 ret (data
//! after the tag, go back to the last call, or stop), 7 end (data after the tag, then stop).
//! With TTE a VIF channel also sends the tag's top 64 bits first (two VIFcodes).
//! Destination chain (a device to memory, channels 5 and 8) gets its tags from the device:
//! 0 cnts (and update the stall address), 1 cnt, 7 end; ADDR is where the data goes.
//! If a chain is started with QWC above 0, those quadwords at MADR go first, then the tags
//! (unless the tag already in CHCR said to stop).
//!
//! **Timing.** The DMAC runs on the bus clock (half the EE's) and moves one quadword per clock
//! (128 bits wide, about 2.4 GB/s), and reading a tag takes a clock too. VIF0, VIF1, GIF and
//! the IPU are "slice" channels: they get the bus for 8 quadwords at a time and then let the
//! next channel have a go. The SIF and scratchpad channels are "burst" channels: they keep the
//! bus until they're done or have to wait. A channel whose device can't take any more (or has
//! nothing to give) waits, and the others carry on.
//!
//! **Stall control.** The STS channel writes memory and keeps D_STADR at its MADR; the STD
//! channel, following refs tags, won't read past D_STADR (setting SIS when it has to wait).
//!
//! **MFIFO.** With D_CTRL.MFD set, the scratchpad-to-memory channel (8) writes into a ring
//! buffer (D_RBOR, D_RBSR) and VIF1 or the GIF follows tags out of it. Tags and cnt/next/end
//! data inside the ring wrap round it. When the drain catches up with channel 8, it waits and
//! MEIS is set.

use crate::bus::Bus;
use crate::sif::FIFO_WORDS;

pub const CHANNELS: usize = 10;

const DIR: u32 = 1 << 0;
const TTE: u32 = 1 << 6;
const TIE: u32 = 1 << 7;
const STR: u32 = 1 << 8;

/// D_STAT bits
const SIS: u32 = 1 << 13;
const MEIS: u32 = 1 << 14;
const BEIS: u32 = 1 << 15;
const SIM: u32 = 1 << 29;
const MEIM: u32 = 1 << 30;

/// Where each channel's registers are.
const BASE: [u32; CHANNELS] = [
    0x1000_8000, 0x1000_9000, 0x1000_A000, 0x1000_B000, 0x1000_B400,
    0x1000_C000, 0x1000_C400, 0x1000_C800, 0x1000_D000, 0x1000_D400,
];

/// How long a slice channel keeps the bus.
const SLICE: u32 = 8;

/// What a running channel does next.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
enum Phase {
    #[default]
    Idle,
    /// read a tag
    Tag,
    /// move QWC quadwords at MADR
    Data {
        /// stop when QWC reaches 0 (otherwise read the next tag)
        end: bool,
        /// MADR is inside the MFIFO ring and wraps round it
        ring: bool,
        /// a refs tag: don't read past D_STADR
        stall: bool,
    },
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Channel {
    pub chcr: u32,
    pub madr: u32,
    pub qwc: u32,
    pub tadr: u32,
    pub asr: [u32; 2],
    pub sadr: u32,
    phase: Phase,
    /// interleave mode: quadwords moved since the last skip
    block: u32,
    /// waiting on a stall or an empty MFIFO (so SIS / MEIS get set once, not every clock)
    stalled: bool,
}

pub struct Dmac {
    pub ch: [Channel; CHANNELS],
    pub ctrl: u32,
    pub stat: u32,
    pub pcr: u32,
    pub sqwc: u32,
    pub rbsr: u32,
    pub rbor: u32,
    pub stadr: u32,
    pub enable: u32,
    /// the channel with the bus, and how much of its slice it's used
    current: Option<usize>,
    slice: u32,
    /// which channels have STR set (bit n = channel n)
    running: u32,
    /// the bus clock is half the EE's: this flips every EE cycle
    half: bool,
    /// quadwords moved by each channel
    pub moved: [u64; CHANNELS],
    /// bus clocks spent moving things
    pub busy_clocks: u64,
    /// quadwords sent to devices GS2 doesn't have yet (SIF2), which are dropped
    pub dropped: u64,
    /// transfers GS2 can't do yet (VIF1 reading back from the GS), finished at once
    pub skipped: u64,
}

impl Default for Dmac {
    fn default() -> Self { Dmac::new() }
}

/// Burst channels keep the bus until they're done; the rest get 8-quadword slices.
fn burst(c: usize) -> bool { matches!(c, 5..=9) }

/// Does this channel take its tags from the device (destination chain)?
fn dest_chain(c: usize, chcr: u32) -> bool { c == 5 || c == 8 || (c == 7 && chcr & DIR == 0) }

/// Does data go from memory to the device?
fn to_device(c: usize, chcr: u32) -> bool {
    match c {
        1 | 7 => chcr & DIR != 0,
        3 | 5 | 8 => false,
        _ => true,
    }
}

impl Dmac {
    /// Everything about it, as (name, value) pairs, for `jit::lockstep` to compare.
    pub fn state(&self, o: &mut Vec<(&'static str, u128)>) {
        for c in &self.ch {
            o.push(("dma chcr madr qwc tadr", (c.chcr as u128) << 96 | (c.madr as u128) << 64 | (c.qwc as u128) << 32 | c.tadr as u128));
            o.push(("dma asr sadr", (c.asr[0] as u128) << 64 | (c.asr[1] as u128) << 32 | c.sadr as u128));
            let phase = match c.phase {
                Phase::Idle => 0,
                Phase::Tag => 1,
                Phase::Data { end, ring, stall } => 2 | (end as u32) << 2 | (ring as u32) << 3 | (stall as u32) << 4,
            };
            o.push(("dma phase block stalled", (phase as u128) << 64 | (c.block as u128) << 32 | c.stalled as u128));
        }
        for (n, v) in [("dma ctrl", self.ctrl), ("dma stat", self.stat), ("dma pcr", self.pcr), ("dma sqwc", self.sqwc),
            ("dma rbsr", self.rbsr), ("dma rbor", self.rbor), ("dma stadr", self.stadr), ("dma enable", self.enable),
            ("dma slice", self.slice), ("dma running", self.running), ("dma half", self.half as u32)] { o.push((n, v as u128)); }
        o.push(("dma current", self.current.map_or(u128::MAX, |c| c as u128)));
        for m in &self.moved { o.push(("dma moved", *m as u128)); }
        o.push(("dma busy_clocks", self.busy_clocks as u128));
    }

    pub fn new() -> Dmac {
        Dmac {
            ch: [Channel::default(); CHANNELS],
            ctrl: 0,
            stat: 0,
            pcr: 0,
            sqwc: 0,
            rbsr: 0,
            rbor: 0,
            stadr: 0,
            enable: 0x1201,
            current: None,
            slice: 0,
            running: 0,
            half: false,
            moved: [0; CHANNELS],
            busy_clocks: 0,
            dropped: 0,
            skipped: 0,
        }
    }

    /// Does this EE address belong to the DMAC?
    pub fn owns(addr: u32) -> bool {
        matches!(addr, 0x1000_8000..=0x1000_DFFF | 0x1000_E000..=0x1000_E0FF | 0x1000_F520 | 0x1000_F590)
    }

    fn channel_of(addr: u32) -> Option<usize> { BASE.iter().position(|&b| addr & 0xFFFF_FF00 == b) }

    /// Interrupt line 1 into the EE: a channel finished (and its mask bit is set), a stall, the
    /// MFIFO ran empty, or a bus error.
    #[inline]
    pub fn int1(&self) -> bool {
        // a channel's flag and its mask, SIS and SIM, MEIS and MEIM (each mask is 16 bits above
        // its flag), or BEIS on its own (looked at every instruction: no branches)
        const _: () = assert!(SIM == SIS << 16 && MEIM == MEIS << 16);
        let s = self.stat;
        s & (((s >> 16) & (0x3FF | SIS | MEIS)) | BEIS) != 0
    }

    /// CPCOND0, what BC0F/BC0T test: every channel picked in D_PCR.CPC has finished.
    pub fn cpcond0(&self) -> bool { (!self.pcr | self.stat) & 0x3FF == 0x3FF }

    /// Is the DMAC on and not holding everything?
    fn on(&self) -> bool { self.ctrl & 1 != 0 && self.enable & 0x1_0000 == 0 }

    /// May channel `c` use the bus? (D_PCR.PCE picks which ones may.)
    fn allowed(&self, c: usize) -> bool { self.pcr >> 31 == 0 || self.pcr & (1 << (16 + c)) != 0 }

    /// MFD: which channel drains the MFIFO (1 = VIF1, 2 = GIF), if any.
    fn mfifo_drain(&self) -> Option<usize> {
        match (self.ctrl >> 2) & 3 { 2 => Some(1), 3 => Some(2), _ => None }
    }

    /// STS: which channel is the stall source.
    fn stall_source(&self) -> Option<usize> {
        match (self.ctrl >> 4) & 3 { 1 => Some(5), 2 => Some(8), 3 => Some(3), _ => None }
    }

    /// STD: which channel is the stall drain.
    fn stall_drain(&self) -> Option<usize> {
        match (self.ctrl >> 6) & 3 { 1 => Some(1), 2 => Some(2), 3 => Some(6), _ => None }
    }

    /// An address inside the MFIFO ring.
    fn wrap(&self, addr: u32) -> u32 { (addr & self.rbsr) | (self.rbor & !self.rbsr) }

    pub fn read(&self, addr: u32) -> u32 {
        match addr {
            0x1000_E000 => self.ctrl,
            0x1000_E010 => self.stat,
            0x1000_E020 => self.pcr,
            0x1000_E030 => self.sqwc,
            0x1000_E040 => self.rbsr,
            0x1000_E050 => self.rbor,
            0x1000_E060 => self.stadr,
            0x1000_F520 => self.enable,
            _ => {
                let Some(c) = Dmac::channel_of(addr) else { return 0 };
                let ch = &self.ch[c];
                match addr & 0xFF {
                    0x00 => ch.chcr,
                    0x10 => ch.madr,
                    0x20 => ch.qwc,
                    0x30 => ch.tadr,
                    0x40 => ch.asr[0],
                    0x50 => ch.asr[1],
                    0x80 => ch.sadr,
                    _ => 0,
                }
            }
        }
    }

    pub fn write(&mut self, addr: u32, v: u32) {
        match addr {
            0x1000_E000 => self.ctrl = v & 0x7FF,
            0x1000_E010 => {
                self.stat &= !(v & 0xE3FF);
                self.stat ^= v & 0x63FF_0000;
            }
            0x1000_E020 => self.pcr = v & 0x83FF_03FF,
            0x1000_E030 => self.sqwc = v & 0x00FF_00FF,
            0x1000_E040 => self.rbsr = v & 0x7FFF_FFF0,
            0x1000_E050 => self.rbor = v & 0x7FFF_FFF0,
            0x1000_E060 => self.stadr = v & 0x7FFF_FFF0,
            0x1000_F590 => self.enable = v,
            _ => {
                let Some(c) = Dmac::channel_of(addr) else { return };
                let ch = &mut self.ch[c];
                let address = v & 0x7FFF_FFF0 | (v & 0x8000_0000);
                match addr & 0xFF {
                    0x00 => {
                        let was = ch.chcr & STR != 0;
                        ch.chcr = v & 0xFFFF_01FD;
                        match (was, v & STR != 0) {
                            (false, true) => self.start(c),
                            (true, false) => self.stop(c),
                            _ => {}
                        }
                    }
                    // (the scratchpad channels' MADR is always main memory: bit 31 doesn't
                    // stick, ps2autotests dma/spr/normal)
                    0x10 => ch.madr = if c >= 8 { address & 0x7FFF_FFF0 } else { address },
                    0x20 => ch.qwc = v & 0xFFFF,
                    0x30 => ch.tadr = address,
                    0x40 => ch.asr[0] = address,
                    0x50 => ch.asr[1] = address,
                    0x80 => ch.sadr = v & 0x3FF0,
                    _ => {}
                }
            }
        }
    }

    /// STR went from 0 to 1. (Starting again after a stop carries on from MADR/QWC/TADR.)
    fn start(&mut self, c: usize) {
        let ch = &mut self.ch[c];
        let chain = (ch.chcr >> 2) & 3 == 1;
        ch.stalled = false;
        ch.block = 0;
        ch.phase = if !chain {
            Phase::Data { end: true, ring: false, stall: false }
        } else if ch.qwc > 0 {
            // the tag that's already in CHCR says whether to carry on with tags afterwards
            let id = (ch.chcr >> 28) & 7;
            let irq_stop = ch.chcr >> 31 != 0 && ch.chcr & TIE != 0;
            let end = irq_stop || if dest_chain(c, ch.chcr) { id == 7 } else { id == 0 || id == 7 };
            Phase::Data { end, ring: false, stall: false }
        } else {
            Phase::Tag
        };
        self.running |= 1 << c;
    }

    fn stop(&mut self, c: usize) {
        self.ch[c].phase = Phase::Idle;
        self.running &= !(1 << c);
        if self.current == Some(c) { self.current = None; }
    }

    /// A channel finished: STR goes back to 0 and CIS says so.
    fn finish(&mut self, c: usize) {
        self.ch[c].chcr &= !STR;
        self.stat |= 1 << c;
        self.stop(c);
    }

    /// Are any channels running?
    pub fn busy(&self) -> bool { self.running != 0 }
}

impl Bus {
    /// One EE clock cycle for the DMAC (it does something every other one, on the bus clock).
    #[inline]
    pub fn tick_dmac(&mut self) {
        let d = &mut self.dmac;
        d.half = !d.half;
        if d.half || d.running == 0 || !d.on() { return; }
        self.dmac_clock();
    }

    /// Run the DMAC for `n` bus clocks (for tests).
    pub fn run_dmac(&mut self, n: u32) {
        for _ in 0..n { if self.dmac.on() { self.dmac_clock(); } }
    }

    /// One bus clock: the channel with the bus moves one thing; if it can't (or its slice is
    /// used up), the next channel that can goes instead.
    #[inline(never)]
    fn dmac_clock(&mut self) {
        let maybe = self.dmac_maybe();
        if maybe == 0 {
            self.dmac.current = None;
            return;
        }
        if let Some(c) = self.dmac.current {
            let keep = burst(c) || self.dmac.slice < SLICE;
            if keep && maybe & (1 << c) != 0 && self.dmac.allowed(c) && self.dmac_step(c) {
                self.dmac.slice += 1;
                self.dmac.busy_clocks += 1;
                return;
            }
        }
        let first = self.dmac.current.map_or(0, |c| c + 1);
        for k in 0..CHANNELS {
            let c = (first + k) % CHANNELS;
            if maybe & (1 << c) == 0 || !self.dmac.allowed(c) { continue; }
            if self.dmac_step(c) {
                self.dmac.current = Some(c);
                self.dmac.slice = 1;
                self.dmac.busy_clocks += 1;
                return;
            }
        }
        self.dmac.current = None;
    }

    /// The running channels that might be able to move something: a quick look that leaves
    /// out channels waiting for data from a device that has none (the usual state of SIF0,
    /// which waits all the time), and toIPU in the middle of a block while the IPU's FIFO is
    /// full (most of a movie).
    pub(crate) fn dmac_maybe(&self) -> u32 {
        let mut maybe = self.dmac.running;
        if maybe & (1 << 5) != 0 && self.sif.fifo0.len() < 4 { maybe &= !(1 << 5); }
        if maybe & (1 << 3) != 0 && self.ipu.out.is_empty() { maybe &= !(1 << 3); }
        if maybe & (1 << 7) != 0 && self.dmac.ch[7].chcr & DIR == 0 { maybe &= !(1 << 7); }
        if maybe & (1 << 4) != 0 && !self.ipu.wants_input() && self.dmac.ch[4].qwc != 0 && matches!(self.dmac.ch[4].phase, Phase::Data { .. }) {
            maybe &= !(1 << 4);
        }
        maybe
    }

    /// Can the DMAC do nothing at all until something pokes it? (No channel running, the DMAC
    /// off, or every running channel waiting on an empty device: see `dmac_maybe`.)
    pub(crate) fn dmac_idle(&self) -> bool {
        self.dmac.running == 0 || !self.dmac.on() || self.dmac_maybe() == 0
    }

    /// An EE clock while the DMAC is idle (`dmac_idle`): exactly what `tick_dmac` does then.
    #[inline]
    pub(crate) fn tick_dmac_idle(&mut self) {
        let d = &mut self.dmac;
        d.half = !d.half;
        if !d.half && d.running != 0 && d.on() { d.current = None; }
    }

    /// Do one clock's worth of work on channel `c`. False if it has to wait.
    fn dmac_step(&mut self, c: usize) -> bool {
        let ch = self.dmac.ch[c];
        match ch.phase {
            Phase::Idle => false,
            Phase::Tag => {
                if dest_chain(c, ch.chcr) { self.dmac_dest_tag(c) } else { self.dmac_source_tag(c) }
            }
            Phase::Data { end, .. } if ch.qwc == 0 => {
                // (only when a transfer starts with QWC = 0)
                self.dmac_block_done(c, end);
                true
            }
            Phase::Data { end, ring, stall } => self.dmac_qword(c, end, ring, stall),
        }
    }

    /// The block's last quadword went: stop, or go and read the next tag.
    fn dmac_block_done(&mut self, c: usize, end: bool) {
        if end { self.dmac.finish(c); } else { self.dmac.ch[c].phase = Phase::Tag; }
    }

    /// Can the device take a quadword (or `words` 32-bit words) from channel `c` right now?
    fn dmac_device_ready(&self, c: usize, words: usize) -> bool {
        match c {
            // a VIF takes data while it's decoding (it streams through the command), and
            // holds it in its FIFO while it waits for its VU: 8 quadwords for VIF0, 16 for VIF1
            0 => !self.vif0.blocked() || self.vif0.fifo.len() + words <= 32,
            1 => !self.vif1.blocked() || self.vif1.fifo.len() + words <= 64,
            2 => self.gif.free_for(3),
            4 => self.ipu.wants_input(),
            6 => self.sif.fifo1.len() + words <= FIFO_WORDS,
            _ => true,
        }
    }

    /// Hand a quadword to channel `c`'s device.
    fn dmac_deliver(&mut self, c: usize, q: [u32; 4]) {
        match c {
            0 => self.vif0.push_qword(q),
            1 => self.vif1.push_qword(q),
            2 => self.gif.write_from(3, crate::vu::to128(q)),
            4 => self.ipu.push_input(q),
            6 => {
                self.sif.fifo1.extend(q);
                self.sif.words_to_iop += 4;
            }
            9 => {
                let s = self.dmac.ch[9].sadr;
                self.spr_write(s, q);
                self.dmac.ch[9].sadr = (s + 16) & 0x3FF0;
            }
            // SIF2 isn't here yet
            _ => self.dmac.dropped += 1,
        }
    }

    /// Take a quadword from channel `c`'s device, if it has one.
    fn dmac_take(&mut self, c: usize) -> Option<[u32; 4]> {
        match c {
            5 => {
                if self.sif.fifo0.len() < 4 { return None; }
                Some(std::array::from_fn(|_| self.sif.fifo0.pop_front().unwrap()))
            }
            8 => {
                let s = self.dmac.ch[8].sadr;
                self.dmac.ch[8].sadr = (s + 16) & 0x3FF0;
                Some(self.spr_read(s))
            }
            3 => self.ipu.pop_output(),
            // nothing from SIF2 yet
            _ => None,
        }
    }

    /// MFIFO: is the ring empty at `addr` (the drain has caught up with channel 8)?
    /// If so, the drain waits and MEIS is set (once).
    fn dmac_ring_empty(&mut self, c: usize, addr: u32) -> bool {
        if self.dmac.wrap(addr) != self.dmac.wrap(self.dmac.ch[8].madr) { return false; }
        if !self.dmac.ch[c].stalled {
            self.dmac.ch[c].stalled = true;
            self.dmac.stat |= MEIS;
        }
        true
    }

    /// Source chain: read the next DMAtag from memory and set up the block it describes.
    fn dmac_source_tag(&mut self, c: usize) -> bool {
        let mfifo = self.dmac.mfifo_drain() == Some(c);
        let ch = self.dmac.ch[c];
        let tadr = if mfifo { self.dmac.wrap(ch.tadr) } else { ch.tadr };
        if mfifo && self.dmac_ring_empty(c, tadr) { return false; }
        let tte = ch.chcr & TTE != 0 && matches!(c, 0 | 1 | 6 | 9);
        if tte && !self.dmac_device_ready(c, if c == 6 { 4 } else { 2 }) { return false; }
        self.dmac.ch[c].stalled = false;
        let tag = self.dmac_mem_read(tadr);
        let (lo, hi) = (tag[0], tag[1]);
        let qwc = lo & 0xFFFF;
        let id = (lo >> 28) & 7;
        let irq = lo >> 31 != 0;
        let addr = hi & 0x7FFF_FFF0 | (hi & 0x8000_0000);
        let after_tag = tadr.wrapping_add(16);
        let after_data = after_tag.wrapping_add(qwc * 16);
        let stall_drain = self.dmac.stall_drain() == Some(c);
        let (rbsr, rbor) = (self.dmac.rbsr, self.dmac.rbor);
        let wrap = |a: u32| (a & rbsr) | (rbor & !rbsr);
        let ch = &mut self.dmac.ch[c];
        ch.chcr = (ch.chcr & 0xFFFF) | (lo & 0xFFFF_0000);
        let asp = (ch.chcr >> 4) & 3;
        // (where the data is, does it follow the tag, is this the end)
        let (madr, follows, mut end) = match id {
            0 => { ch.tadr = after_tag; (addr, false, true) }
            1 => { ch.tadr = after_data; (after_tag, true, false) }
            2 => { ch.tadr = addr; (after_tag, true, false) }
            3 | 4 => { ch.tadr = after_tag; (addr, false, false) }
            5 => {
                if asp < 2 { ch.asr[asp as usize] = after_data; }
                ch.chcr = (ch.chcr & !0x30) | ((asp + 1).min(2) << 4);
                ch.tadr = addr;
                (after_tag, true, false)
            }
            6 => {
                if asp > 0 {
                    ch.tadr = ch.asr[(asp - 1) as usize];
                    ch.chcr = (ch.chcr & !0x30) | ((asp - 1) << 4);
                } else {
                    ch.tadr = after_data;
                }
                (after_tag, true, asp == 0)
            }
            // end: the end tag's own address stays in TADR
            _ => (after_tag, true, true),
        };
        if irq && ch.chcr & TIE != 0 { end = true; }
        let ring = mfifo && follows;
        ch.madr = if ring { wrap(madr) } else { madr };
        ch.qwc = qwc;
        if mfifo { ch.tadr = wrap(ch.tadr); }
        ch.phase = Phase::Data { end, ring, stall: stall_drain && id == 4 };
        if tte {
            match c {
                // a VIF gets the top half: two VIFcodes
                0 => self.vif0.fifo.extend([tag[2], tag[3]]),
                1 => self.vif1.fifo.extend([tag[2], tag[3]]),
                _ => self.dmac_deliver(c, tag),
            }
        }
        if qwc == 0 { self.dmac_block_done(c, end); }
        true
    }

    /// Destination chain: the device sends the tag, which says where its data goes.
    fn dmac_dest_tag(&mut self, c: usize) -> bool {
        let Some(tag) = self.dmac_take(c) else { return false };
        let (lo, hi) = (tag[0], tag[1]);
        let qwc = lo & 0xFFFF;
        let id = (lo >> 28) & 7;
        let irq = lo >> 31 != 0;
        let ch = &mut self.dmac.ch[c];
        ch.chcr = (ch.chcr & 0xFFFF) | (lo & 0xFFFF_0000);
        let end = id == 7 || (irq && ch.chcr & TIE != 0);
        ch.madr = hi & 0x7FFF_FFF0 | (hi & 0x8000_0000);
        ch.qwc = qwc;
        // cnts (ID 0) is a cnt that also moves the stall address along
        ch.phase = Phase::Data { end, ring: false, stall: id == 0 };
        if qwc == 0 { self.dmac_block_done(c, end); }
        true
    }

    /// Move one quadword of the current block.
    fn dmac_qword(&mut self, c: usize, end: bool, ring: bool, stall: bool) -> bool {
        let ch = self.dmac.ch[c];
        if to_device(c, ch.chcr) {
            if !self.dmac_device_ready(c, 4) { return false; }
            if ring && self.dmac_ring_empty(c, ch.madr) { return false; }
            if stall && ch.madr.wrapping_add(16) > self.dmac.stadr {
                // refs data that the stall source hasn't written yet
                if !ch.stalled {
                    self.dmac.ch[c].stalled = true;
                    self.dmac.stat |= SIS;
                }
                return false;
            }
            self.dmac.ch[c].stalled = false;
            let q = self.dmac_mem_read(ch.madr);
            self.dmac_deliver(c, q);
        } else if c == 1 {
            // VIF1 reading back from the GS: there's no GS yet
            self.dmac.skipped += 1;
            self.dmac.finish(c);
            return true;
        } else {
            let Some(q) = self.dmac_take(c) else { return false };
            // MFIFO: channel 8 writes into the ring
            let madr = if c == 8 && self.dmac.mfifo_drain().is_some() { self.dmac.wrap(ch.madr) } else { ch.madr };
            self.dmac_mem_write(madr, q);
            // the stall source moves the stall address along (normal mode, or cnts tags)
            let chain = (ch.chcr >> 2) & 3 == 1;
            if self.dmac.stall_source() == Some(c) && (!chain || stall) {
                self.dmac.stadr = madr.wrapping_add(16) & 0x7FFF_FFF0;
            }
        }
        let d = &mut self.dmac;
        let in_ring = ring || (c == 8 && d.mfifo_drain().is_some());
        let next = d.ch[c].madr.wrapping_add(16);
        let next = if in_ring { d.wrap(next) } else { next };
        let ch = &mut d.ch[c];
        ch.madr = next;
        ch.qwc -= 1;
        d.moved[c] += 1;
        // interleave: after TQWC quadwords, skip SQWC in memory
        if (ch.chcr >> 2) & 3 == 2 && (c == 8 || c == 9) {
            ch.block += 1;
            if ch.block >= (d.sqwc >> 16) & 0xFF {
                ch.block = 0;
                ch.madr = ch.madr.wrapping_add((d.sqwc & 0xFF) * 16);
            }
        }
        if ch.qwc == 0 { self.dmac_block_done(c, end); }
        true
    }

    /// A quadword from memory, as the DMAC sees it (physical addresses; bit 31 = scratchpad).
    fn dmac_mem_read(&self, addr: u32) -> [u32; 4] {
        std::array::from_fn(|i| self.ee_mem_read32(addr.wrapping_add(4 * i as u32), addr >> 31 != 0))
    }

    fn dmac_mem_write(&mut self, addr: u32, q: [u32; 4]) {
        for (i, w) in q.iter().enumerate() { self.ee_mem_write32(addr.wrapping_add(4 * i as u32), addr >> 31 != 0, *w); }
    }

    fn spr_read(&self, sadr: u32) -> [u32; 4] {
        std::array::from_fn(|i| self.ee_mem_read32(sadr + 4 * i as u32, true))
    }

    fn spr_write(&mut self, sadr: u32, q: [u32; 4]) {
        for (i, w) in q.iter().enumerate() { self.ee_mem_write32(sadr + 4 * i as u32, true, *w); }
    }
}

#[cfg(test)]
mod tests {

    /// INT1 worked out without branches says the same as spelling it out.
    #[test]
    fn int1_matches_its_definition() {
        let mut d = Bus::new(vec![]).dmac;
        let mut x = 0x1234_5678_9ABC_DEF1u64;
        for n in 0..200_000u32 {
            x ^= x << 13; x ^= x >> 7; x ^= x << 17;
            // mostly random, sometimes only one bit or none
            let s = match n % 4 { 0 => x as u32, 1 => 1 << (x % 32), 2 => (x as u32) & (x >> 32) as u32, _ => 0 };
            d.stat = s;
            let spelled = s & (s >> 16) & 0x3FF != 0 || (s & SIS != 0 && s & SIM != 0) || (s & MEIS != 0 && s & MEIM != 0) || s & BEIS != 0;
            assert_eq!(d.int1(), spelled, "stat {s:#010x}");
        }
    }
    use super::*;

    fn bus() -> Bus {
        let mut b = Bus::new(vec![]);
        b.io.verbose = false;
        b.iop_io.verbose = false;
        b.write32(0xB000_E000, 1); // D_CTRL: on
        b
    }

    /// A GIFtag for an IMAGE packet of `n` quadwords, with EOP.
    fn image_tag(n: u32) -> u128 { (2u128 << 58) | 0x8000 | n as u128 }

    fn tag(qwc: u32, id: u32, irq: bool, addr: u32) -> u64 {
        (addr as u64) << 32 | (irq as u64) << 31 | (id as u64) << 28 | qwc as u64
    }

    /// Run bus clocks until channel `c` is done; how many did it take?
    fn clocks_until_done(b: &mut Bus, c: usize) -> u32 {
        let reg = BASE[c] | 0xA000_0000;
        for n in 1..100_000 {
            b.run_dmac(1);
            if b.read32(reg) & STR == 0 { return n; }
        }
        panic!("channel {c} never finished");
    }

    #[test]
    fn a_normal_transfer_takes_a_bus_clock_per_quadword() {
        let mut b = bus();
        b.write128(0x1000, image_tag(9));
        b.write32(0xB000_A010, 0x1000); // MADR
        b.write32(0xB000_A020, 10); // QWC
        b.write32(0xB000_A000, 0x101); // from memory, normal, start
        assert_ne!(b.read32(0xB000_A000) & STR, 0, "running, not finished at once");
        assert_eq!(clocks_until_done(&mut b, 2), 10);
        assert_eq!(b.gif.qwords, 10);
        assert_eq!(b.gif.packets, 1);
        assert_eq!(b.read32(0xB000_A010), 0x10A0, "MADR moved along");
        assert_eq!(b.read32(0xB000_A020), 0, "QWC counted down");
        assert_eq!(b.read32(0xB000_E010) & 0x3FF, 1 << 2, "CIS for channel 2");
        assert!(!b.dmac.int1(), "masked");
        b.write32(0xB000_E010, 1 << 18); // flip the mask on
        assert!(b.dmac.int1());
        b.write32(0xB000_E010, 1 << 2); // clear CIS
        assert!(!b.dmac.int1());
        assert_ne!(b.read32(0xB000_E010) & (1 << 18), 0, "the mask stays");
    }

    #[test]
    fn the_ee_clock_runs_the_dmac_at_half_speed() {
        let mut b = bus();
        b.write32(0xB000_A010, 0x1000);
        b.write32(0xB000_A020, 4);
        b.write128(0x1000, image_tag(3));
        b.write32(0xB000_A000, 0x101);
        for _ in 0..7 { b.tick_dmac(); }
        assert_ne!(b.read32(0xB000_A000) & STR, 0, "7 EE cycles = 3 bus clocks");
        b.tick_dmac();
        assert_eq!(b.read32(0xB000_A000) & STR, 0);
    }

    #[test]
    fn source_chain_follows_cnt_next_ref_call_ret_and_end() {
        let mut b = bus();
        // a GIF IMAGE packet of 6 quadwords, built out of pieces all over memory
        b.write64(0x2000, tag(1, 1, false, 0)); // cnt: 1 quadword after the tag
        b.write128(0x2010, image_tag(5));
        b.write64(0x2020, tag(1, 2, false, 0x3000)); // next: 1 after, then the tag at 0x3000
        b.write64(0x3000, tag(1, 3, false, 0x5000)); // ref: 1 at 0x5000, next tag follows
        b.write64(0x3010, tag(1, 5, false, 0x4000)); // call 0x4000 (1 after)
        b.write64(0x4000, tag(1, 6, false, 0)); // ret (1 after)
        b.write64(0x3030, tag(1, 7, false, 0)); // end (1 after)
        b.write32(0xB000_A030, 0x2000); // TADR
        b.write32(0xB000_A000, 0x105); // chain, start
        let clocks = clocks_until_done(&mut b, 2);
        assert_eq!(b.gif.qwords, 6);
        assert_eq!(b.gif.packets, 1);
        assert_eq!(clocks, 6 + 6, "a clock per tag and per quadword");
        assert_eq!(b.read32(0xB000_A000) >> 28 & 7, 7, "CHCR holds the last tag");
        assert_eq!(b.read32(0xB000_A000) >> 4 & 3, 0, "back out of the call");
        assert_eq!(b.read32(0xB000_A030), 0x3030, "TADR stays on the end tag");
    }

    #[test]
    fn a_tags_irq_bit_ends_the_chain_only_with_tie() {
        for tie in [false, true] {
            let mut b = bus();
            b.write64(0x2000, tag(1, 1, true, 0));
            b.write128(0x2010, image_tag(1));
            b.write64(0x2020, tag(1, 7, false, 0));
            b.write32(0xB000_A030, 0x2000);
            b.write32(0xB000_A000, 0x105 | if tie { TIE } else { 0 });
            clocks_until_done(&mut b, 2);
            assert_eq!(b.gif.qwords, if tie { 1 } else { 2 });
        }
    }

    #[test]
    fn a_chain_started_with_qwc_sends_those_first() {
        let mut b = bus();
        b.write128(0x1000, image_tag(1));
        b.write64(0x2000, tag(1, 7, false, 0));
        b.write32(0xB000_A010, 0x1000);
        b.write32(0xB000_A020, 1);
        b.write32(0xB000_A030, 0x2000);
        b.write32(0xB000_A000, (1 << 28) | 0x105); // the tag in CHCR is a cnt: carry on
        clocks_until_done(&mut b, 2);
        assert_eq!(b.gif.qwords, 2);
        assert_eq!(b.gif.packets, 1);
    }

    #[test]
    fn slice_channels_take_turns_every_8_quadwords() {
        let mut b = bus();
        // VIF0 gets 32 NOPs (8 quadwords) and the GIF one 20-quadword packet, both at once
        b.write128(0x1000, image_tag(19));
        b.write32(0xB000_A010, 0x1000);
        b.write32(0xB000_A020, 20);
        b.write32(0xB000_8010, 0x8000);
        b.write32(0xB000_8020, 16);
        b.write32(0xB000_A000, 0x101);
        b.write32(0xB000_8000, 0x101);
        let mut seen = vec![];
        for _ in 0..5 { b.run_dmac(8); seen.push((b.dmac.moved[0], b.dmac.moved[2])); }
        assert_eq!(seen, [(8, 0), (8, 8), (16, 8), (16, 16), (16, 20)]);
    }

    #[test]
    fn a_busy_vif_fills_its_fifo_and_holds_the_dma() {
        let mut b = bus();
        // MSCAL while VU0 is running: VIF0 waits, its FIFO fills up and channel 0 waits too
        b.vu0.running = true;
        b.write32(0x1000, 0x1400_0000); // MSCAL 0
        b.write32(0xB000_8010, 0x1000);
        b.write32(0xB000_8020, 20);
        b.write32(0xB000_8000, 0x101);
        for _ in 0..100 { b.run_dmac(1); b.vif0.run(&mut b.vu0, &mut b.gif); }
        assert_eq!(b.dmac.moved[0], 8, "VIF0's FIFO holds 8 quadwords");
        assert_eq!(b.read32(0xB000_8020), 12);
        assert_eq!(b.read32(0xB000_3800) >> 24 & 0x1F, 8, "FQC");
    }

    #[test]
    fn scratchpad_channels_normal_and_interleaved() {
        let mut b = bus();
        for i in 0..8 { b.write32(0x1000 + 16 * i, 100 + i); }
        // to the scratchpad: 2 quadwords at a time, skipping 1, 4 quadwords in all
        b.write32(0xB000_E030, (2 << 16) | 1);
        b.write32(0xB000_D410, 0x1000);
        b.write32(0xB000_D420, 4);
        b.write32(0xB000_D480, 0x100);
        b.write32(0xB000_D400, 0x109); // interleave, start
        clocks_until_done(&mut b, 9);
        let got: Vec<u32> = (0..4).map(|i| b.read32(0x7000_0100 + 16 * i)).collect();
        assert_eq!(got, [100, 101, 103, 104]);
        assert_eq!(b.read32(0xB000_D480), 0x140, "SADR moved along");
        // and back out again, normal mode
        b.write32(0xB000_D010, 0x8000);
        b.write32(0xB000_D020, 4);
        b.write32(0xB000_D080, 0x100);
        b.write32(0xB000_D000, 0x100);
        assert_eq!(clocks_until_done(&mut b, 8), 4);
        let got: Vec<u32> = (0..4).map(|i| b.read32(0x8000 + 16 * i)).collect();
        assert_eq!(got, [100, 101, 103, 104]);
    }

    #[test]
    fn from_scratchpad_destination_chain() {
        let mut b = bus();
        // tags in the scratchpad say where each piece goes
        b.write64(0x7000_0000, tag(1, 1, false, 0x5000));
        b.write32(0x7000_0010, 0xAA);
        b.write64(0x7000_0020, tag(2, 7, false, 0x6000));
        b.write32(0x7000_0030, 0xBB);
        b.write32(0x7000_0040, 0xCC);
        b.write32(0xB000_D000, 0x104);
        assert_eq!(clocks_until_done(&mut b, 8), 5);
        assert_eq!(b.read32(0x5000), 0xAA);
        assert_eq!(b.read32(0x6000), 0xBB);
        assert_eq!(b.read32(0x6010), 0xCC);
    }

    #[test]
    fn mfifo_ring_drains_into_the_gif_and_waits_when_empty() {
        let mut b = bus();
        b.write32(0xB000_E000, 1 | (3 << 2)); // on, MFIFO drained by the GIF
        b.write32(0xB000_E050, 0x10_0000); // ring at 1 MB
        b.write32(0xB000_E040, 0xFF0); // 4 KB
        b.write32(0xB000_E010, 1 << 30); // MEIM
        // the GIF's channel follows tags from the start of the ring, which is empty
        b.write32(0xB000_A030, 0x10_0000);
        b.write32(0xB000_A000, 0x105);
        b.run_dmac(10);
        assert_eq!(b.dmac.moved[2], 0);
        assert_ne!(b.read32(0xB000_E010) & MEIS, 0, "MFIFO empty");
        assert!(b.dmac.int1());
        b.write32(0xB000_E010, MEIS);
        // channel 8 copies a cnt tag + 2 quadwords + an end tag + 1 into the ring
        b.write64(0x7000_0000, tag(2, 1, false, 0));
        b.write128(0x7000_0010, image_tag(2));
        b.write64(0x7000_0030, tag(1, 7, false, 0));
        b.write32(0xB000_D010, 0x10_0000);
        b.write32(0xB000_D020, 5);
        b.write32(0xB000_D080, 0);
        b.write32(0xB000_D000, 0x100);
        b.run_dmac(40);
        assert_eq!(b.read32(0xB000_A000) & STR, 0, "the GIF channel reached the end tag");
        assert_eq!(b.gif.qwords, 3);
        assert_eq!(b.read32(0xB000_D010), 0x10_0050);
    }

    #[test]
    fn mfifo_wraps_round_the_ring() {
        let mut b = bus();
        b.write32(0xB000_E000, 1 | (3 << 2));
        b.write32(0xB000_E050, 0x10_0000);
        b.write32(0xB000_E040, 0x30); // a 64-byte ring: 4 quadwords
        // the drain starts near the end of the ring; channel 8 writes from there and wraps
        b.write64(0x7000_0000, tag(2, 7, false, 0));
        b.write128(0x7000_0010, image_tag(1));
        b.write32(0xB000_D010, 0x10_0030);
        b.write32(0xB000_D020, 3);
        b.write32(0xB000_D000, 0x100);
        b.run_dmac(3);
        assert_eq!(b.read32(0xB000_D010), 0x10_0020, "channel 8 wrapped");
        assert_eq!(b.read64(0x10_0000), image_tag(1) as u64, "the data after the tag landed at the ring's start");
        b.write32(0xB000_A030, 0x10_0030);
        b.write32(0xB000_A000, 0x105);
        b.run_dmac(3);
        assert_eq!(b.read32(0xB000_A000) & STR, 0);
        assert_eq!(b.gif.qwords, 2);
        assert_eq!(b.gif.packets, 1);
    }

    #[test]
    fn stall_control_holds_refs_until_the_source_has_written() {
        let mut b = bus();
        // SIF0 (channel 5) is the stall source, the GIF (channel 2) the drain
        b.write32(0xB000_E000, 1 | (1 << 4) | (2 << 6));
        b.write32(0xB000_E010, 1 << 29); // SIM
        b.write32(0xB000_E060, 0x8000); // nothing written past 0x8000 yet
        b.write64(0x2000, tag(1, 4, false, 0x8000)); // refs: 1 quadword at 0x8000
        b.write64(0x2010, tag(0, 7, false, 0));
        b.write128(0x8000, image_tag(0));
        b.write32(0xB000_A030, 0x2000);
        b.write32(0xB000_A000, 0x105);
        b.run_dmac(10);
        assert_eq!(b.gif.qwords, 0, "stalled");
        assert_ne!(b.read32(0xB000_E010) & SIS, 0);
        assert!(b.dmac.int1());
        // SIF0 writes a quadword at 0x8000 (normal mode): the stall address moves past it
        b.sif.fifo0.extend([0, 0, 0, 0]);
        b.write32(0xB000_C010, 0x8000);
        b.write32(0xB000_C020, 1);
        b.write32(0xB000_C000, 0x100);
        b.run_dmac(10);
        assert_eq!(b.read32(0xB000_E060), 0x8010);
        assert_eq!(b.gif.qwords, 1);
        assert_eq!(b.read32(0xB000_A000) & STR, 0);
    }

    #[test]
    fn the_dmac_does_nothing_while_off_held_or_not_allowed() {
        let mut b = bus();
        b.write128(0x1000, image_tag(0));
        b.write32(0xB000_A010, 0x1000);
        b.write32(0xB000_A020, 1);
        b.write32(0xB000_E000, 0); // off
        b.write32(0xB000_A000, 0x101);
        b.run_dmac(5);
        assert_eq!(b.gif.qwords, 0);
        b.write32(0xB000_E000, 1);
        b.write32(0xB000_F590, 1 << 16); // hold everything
        for _ in 0..10 { b.tick_dmac(); }
        assert_eq!(b.gif.qwords, 0);
        b.write32(0xB000_F590, 0);
        b.write32(0xB000_E020, 1 << 31); // priority control on, no channel enabled
        b.run_dmac(5);
        assert_eq!(b.gif.qwords, 0);
        b.write32(0xB000_E020, (1 << 31) | (1 << 18));
        b.run_dmac(5);
        assert_eq!(b.gif.qwords, 1);
    }

    #[test]
    fn stopping_and_restarting_a_channel_carries_on() {
        let mut b = bus();
        b.write128(0x1000, image_tag(5));
        b.write32(0xB000_A010, 0x1000);
        b.write32(0xB000_A020, 6);
        b.write32(0xB000_A000, 0x101);
        b.run_dmac(2);
        b.write32(0xB000_A000, 0x001);
        b.run_dmac(5);
        assert_eq!(b.gif.qwords, 2);
        assert_eq!(b.read32(0xB000_A020), 4);
        assert_eq!(b.read32(0xB000_E010) & 4, 0, "stopping isn't finishing");
        b.write32(0xB000_A000, 0x101);
        clocks_until_done(&mut b, 2);
        assert_eq!(b.gif.qwords, 6);
    }

    #[test]
    fn cpcond0_watches_the_channels_in_pcr() {
        let mut b = bus();
        b.write32(0xB000_E020, 1 << 2);
        assert!(!b.dmac.cpcond0());
        b.dmac.stat |= 1 << 2;
        assert!(b.dmac.cpcond0());
        b.write32(0xB000_E020, 0);
        b.dmac.stat = 0;
        assert!(b.dmac.cpcond0(), "no channels picked: always true");
    }
}

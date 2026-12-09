//! The SPU2: the PS2's sound chip. Two "cores" (each a PS1 SPU and then some: 24 voices, a
//! mixer and an echo unit) sharing 2 MB of sound memory. The IOP sees it at 0x1F90_0000:
//! core 0's registers at 0x000-0x3FF, core 1's at 0x400-0x7FF, and both cores' volumes and the
//! S/PDIF output's at 0x760-0x7FF. All registers are 16 bits.
//!
//! What GS2 has so far (from Sony's SPU2 Overview manual, ps2tek, and nocash's PS1 SPU notes
//! for the voices, which work the same way):
//!
//! - **Sound memory**, 1M 16-bit words, filled three ways: a word at a time through the data
//!   port (0x1AC, at the transfer address TSA), by IOP DMA (channel 4 for core 0, 7 for core 1:
//!   ATTR bits 4-5 = 2 to write, 3 to read; 24 IOP clocks a word), or by **AutoDMA** (ADMAS):
//!   raw 16-bit stereo streamed into the "sound data input" area (0x2000-0x27FF), 512 words (256
//!   samples left, then 256 right) into whichever half of the double buffer isn't playing.
//! - **STATX** (0x344): bit 7 = a DMA transfer is set up but hasn't finished (it reads 0x80
//!   after power on, until ATTR is set without DMA), bit 10 = the last DMA finished.
//! - **Interrupts by address** (IRQA, ATTR bit 6): when anything (a transfer, a voice reading its
//!   waveform, the input area being played, the output area being written) touches the word at
//!   IRQA, the core flags it in IRQINFO (0x7C2: bit 2 core 0, bit 3 core 1) and raises IOP
//!   interrupt 9. Turning ATTR bit 6 off clears the core's flag.
//! - **Voices**: key on (KON) / key off (KOFF), the waveform's 16-byte ADPCM blocks (header:
//!   shift + filter, then loop flags: bit 0 = end, bit 1 = repeat, bit 2 = loop start here) read
//!   at the voice's pitch (4096 = 48 kHz), loop points, ENDX (the voice passed an end flag), the
//!   ADSR envelope (ENVX) with the real rates, NAX (where it's reading). The voices' outputs are
//!   worked out (and voices 1 and 3 written to the output area, as the hardware does), but not
//!   mixed or played yet; volume slides aren't there yet either.
//!
//! The SPU2 makes a sample every 768 IOP clocks (48 kHz).

use std::collections::VecDeque;

/// 2 MB of sound memory, in 16-bit words.
const RAM_WORDS: usize = 0x10_0000;
/// IOP clocks per output sample (36,864,000 / 48,000).
pub const CLOCKS_PER_SAMPLE: u32 = 768;
/// IOP clocks per 16-bit word a DMA moves.
const DMA_CLOCKS_PER_WORD: u64 = 24;

/// ATTR bits
const ATTR_IRQ_ENABLE: u16 = 1 << 6;
/// STATX bits
const STATX_DMA_BUSY: u16 = 1 << 7;
const STATX_DMA_DONE: u16 = 1 << 10;

/// The ADPCM filters: how much of the last two samples each one adds (in 64ths).
const FILTERS: [(i32, i32); 5] = [(0, 0), (60, 0), (115, -52), (98, -55), (122, -60)];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum Phase {
    Attack,
    Decay,
    Sustain,
    Release,
    #[default]
    Off,
}

#[derive(Clone, Copy, Default)]
struct Voice {
    voll: u16,
    volr: u16,
    pitch: u16,
    adsr1: u16,
    adsr2: u16,
    /// the envelope's level (ENVX), 0-0x7FFF
    env: i32,
    phase: Phase,
    /// samples to wait before the envelope's next step
    env_wait: u32,
    /// start, loop and next addresses (in words)
    ssa: u32,
    lsa: u32,
    /// the block being played (its header word's address)
    block: u32,
    /// has been keyed on since power on (until then it doesn't read memory)
    running: bool,
    /// the pitch counter: bits 12 and up = which of the block's 28 samples
    counter: u32,
    samples: [i16; 28],
    flags: u8,
    history: [i32; 2],
    /// a new block needs reading
    fetch: bool,
    /// the last output (sample x envelope)
    out: i16,
}

#[derive(Default)]
struct Dma {
    /// IOP clocks until the transfer is done (None = no transfer)
    left: Option<u64>,
    /// where the IOP channel's address ends up
    end_madr: u32,
}

struct Core {
    /// registers GS2 only remembers
    regs: Vec<u16>,
    voices: [Voice; 24],
    attr: u16,
    statx: u16,
    tsa: u32,
    irqa: u32,
    admas: u16,
    endx: u32,
    kon: u32,
    koff: u32,
    dma: Dma,
    /// AutoDMA: words waiting to go into the input area, which halves hold unplayed data,
    /// which half gets the next block, and the IOP channel's final address
    adma_queue: VecDeque<u16>,
    adma_full: [bool; 2],
    adma_madr: Option<u32>,
}

impl Core {
    fn new() -> Core {
        Core {
            regs: vec![0; 0x200],
            voices: [Voice::default(); 24],
            attr: 0,
            statx: STATX_DMA_BUSY,
            tsa: 0,
            irqa: 0x800,
            admas: 0,
            endx: 0xFF_FFFF,
            kon: 0,
            koff: 0,
            dma: Dma::default(),
            adma_queue: VecDeque::new(),
            adma_full: [false; 2],
            adma_madr: None,
        }
    }
}

pub struct Spu2 {
    pub ram: Vec<u16>,
    cores: [Core; 2],
    /// 0x760-0x7FF: the cores' volumes and the S/PDIF output
    shared: Vec<u16>,
    irq_info: u16,
    /// IOP clocks toward the next sample
    clock: u32,
    /// where in the input/output areas' 512-word double buffers the cores are
    pos: u32,
    /// raise IOP interrupt 9
    pub irq: bool,
    /// a core's DMA finished: (IOP channel, its final address)
    pub dma_done: Vec<(usize, u32)>,
    /// samples made so far
    pub samples: u64,
    /// how many times each core has keyed a voice on (for reports and tests)
    pub key_ons: [u64; 2],
}

impl Default for Spu2 {
    fn default() -> Self { Spu2::new() }
}

/// A register's place: which core (or None for the shared ones) and its offset in that core.
fn split(offset: u32) -> (Option<usize>, u32) {
    let o = offset & 0x7FF;
    if o >= 0x760 { (None, o) } else { (Some((o >> 10) as usize), o & 0x3FF) }
}

impl Spu2 {
    pub fn new() -> Spu2 {
        Spu2 {
            ram: vec![0; RAM_WORDS],
            cores: [Core::new(), Core::new()],
            shared: vec![0; 0x50],
            irq_info: 0,
            clock: 0,
            pos: 0,
            irq: false,
            dma_done: Vec::new(),
            samples: 0,
            key_ons: [0; 2],
        }
    }

    /// Something touched sound memory at `addr`: a core watching that address interrupts.
    fn touch(&mut self, addr: u32) {
        for c in 0..2 {
            let core = &self.cores[c];
            if core.attr & ATTR_IRQ_ENABLE != 0 && core.irqa == addr && self.irq_info & (4 << c) == 0 {
                self.irq_info |= 4 << c;
                self.irq = true;
            }
        }
    }

    /// The same for a run of `len` words from `start` (wrapping round memory).
    fn touch_range(&mut self, start: u32, len: u32) {
        for c in 0..2 {
            let core = &self.cores[c];
            if core.attr & ATTR_IRQ_ENABLE == 0 || self.irq_info & (4 << c) != 0 { continue; }
            if core.irqa.wrapping_sub(start) & (RAM_WORDS as u32 - 1) < len {
                self.irq_info |= 4 << c;
                self.irq = true;
            }
        }
    }

    fn write_ram(&mut self, addr: u32, v: u16) {
        let a = addr & (RAM_WORDS as u32 - 1);
        self.ram[a as usize] = v;
        self.touch(a);
    }

    // ---- registers ---------------------------------------------------------------------

    pub fn read16(&mut self, offset: u32) -> u16 {
        let (core, o) = split(offset);
        let Some(c) = core else {
            return match o {
                0x7C2 => self.irq_info,
                _ => self.shared[((o - 0x760) / 2) as usize],
            };
        };
        let k = &self.cores[c];
        match o {
            0x000..=0x17F => {
                let v = &k.voices[(o / 16) as usize];
                match o & 0xF {
                    0x0 => v.voll,
                    0x2 => v.volr,
                    0x4 => v.pitch,
                    0x6 => v.adsr1,
                    0x8 => v.adsr2,
                    0xA => v.env as u16,
                    // the current volume: in fixed mode, the volume set
                    0xC => if v.voll & 0x8000 == 0 { v.voll << 1 } else { 0 },
                    _ => if v.volr & 0x8000 == 0 { v.volr << 1 } else { 0 },
                }
            }
            0x19A => k.attr,
            0x19C => (k.irqa >> 16) as u16,
            0x19E => k.irqa as u16,
            0x1A0 => k.kon as u16,
            0x1A2 => (k.kon >> 16) as u16,
            0x1A4 => k.koff as u16,
            0x1A6 => (k.koff >> 16) as u16,
            0x1A8 => (k.tsa >> 16) as u16,
            0x1AA => k.tsa as u16,
            0x1B0 => k.admas,
            0x1C0..=0x2DF => {
                let v = &k.voices[((o - 0x1C0) / 12) as usize];
                let a = match (o - 0x1C0) % 12 / 4 { 0 => v.ssa, 1 => v.lsa, _ => v.block + 1 + (v.counter >> 14).min(6) };
                if (o - 0x1C0) % 4 == 0 { (a >> 16) as u16 } else { a as u16 }
            }
            0x340 => k.endx as u16,
            0x342 => (k.endx >> 16) as u16,
            0x344 => k.statx,
            _ => k.regs[(o / 2) as usize],
        }
    }

    pub fn write16(&mut self, offset: u32, v: u16) {
        let (core, o) = split(offset);
        let Some(c) = core else {
            self.shared[((o - 0x760) / 2) as usize] = v;
            if o == 0x7C2 { self.irq_info = v; }
            return;
        };
        let hi = |old: u32| (old & 0xFFFF) | ((v as u32 & 0xF) << 16);
        let lo = |old: u32| (old & 0xF_0000) | v as u32;
        match o {
            0x000..=0x17F => {
                let voice = &mut self.cores[c].voices[(o / 16) as usize];
                match o & 0xF {
                    0x0 => voice.voll = v,
                    0x2 => voice.volr = v,
                    0x4 => voice.pitch = v,
                    0x6 => voice.adsr1 = v,
                    0x8 => voice.adsr2 = v,
                    0xA => voice.env = (v as i16) as i32,
                    _ => {}
                }
            }
            0x19A => {
                let k = &mut self.cores[c];
                let was = k.attr;
                k.attr = v;
                let dma_mode = (v >> 4) & 3;
                // no DMA set up (and none finished): not busy; DMA newly set up: busy
                if dma_mode == 0 && k.statx & STATX_DMA_DONE == 0 { k.statx &= !STATX_DMA_BUSY; }
                else if (was >> 4) & 3 == 0 && dma_mode != 0 { k.statx |= STATX_DMA_BUSY; }
                if v & ATTR_IRQ_ENABLE == 0 { self.irq_info &= !(4 << c); }
            }
            0x19C => self.cores[c].irqa = hi(self.cores[c].irqa),
            0x19E => self.cores[c].irqa = lo(self.cores[c].irqa),
            0x1A0 => self.cores[c].kon |= v as u32,
            0x1A2 => self.cores[c].kon |= (v as u32 & 0xFF) << 16,
            0x1A4 => self.cores[c].koff |= v as u32,
            0x1A6 => self.cores[c].koff |= (v as u32 & 0xFF) << 16,
            0x1A8 => self.cores[c].tsa = hi(self.cores[c].tsa),
            0x1AA => self.cores[c].tsa = lo(self.cores[c].tsa),
            // the data port: one word into memory at TSA
            0x1AC => {
                let a = self.cores[c].tsa;
                self.write_ram(a, v);
                self.cores[c].tsa = (a + 1) & (RAM_WORDS as u32 - 1);
            }
            0x1B0 => {
                let k = &mut self.cores[c];
                k.admas = v;
                if v & (1 << c) == 0 {
                    k.adma_queue.clear();
                    k.adma_full = [false; 2];
                }
            }
            0x1C0..=0x2DF => {
                let voice = &mut self.cores[c].voices[((o - 0x1C0) / 12) as usize];
                let field = match (o - 0x1C0) % 12 / 4 { 0 => &mut voice.ssa, 1 => &mut voice.lsa, _ => &mut voice.block };
                *field = if (o - 0x1C0) % 4 == 0 { hi(*field) } else { lo(*field) };
                if (o - 0x1C0) % 12 >= 8 { voice.block &= !7; voice.fetch = true; }
            }
            // ENDX: the hardware sets these; writing clears them
            0x340 => self.cores[c].endx &= 0xFF_0000,
            0x342 => self.cores[c].endx &= 0xFFFF,
            _ => self.cores[c].regs[(o / 2) as usize] = v,
        }
    }

    // ---- DMA -----------------------------------------------------------------------------

    /// IOP DMA into the SPU2 (`core` 0 = channel 4, 1 = channel 7): `words` 16-bit words, the
    /// channel's address ending at `end_madr`.
    pub fn dma_write(&mut self, core: usize, words: Vec<u16>, end_madr: u32) {
        let k = &mut self.cores[core];
        k.statx &= !STATX_DMA_BUSY;
        k.statx |= STATX_DMA_DONE;
        if k.admas & (1 << core) != 0 {
            k.adma_queue.extend(words);
            k.adma_madr = Some(end_madr);
            self.adma_fill(core);
            return;
        }
        let start = k.tsa;
        let n = words.len() as u32;
        for (i, w) in words.into_iter().enumerate() {
            self.ram[(start as usize + i) & (RAM_WORDS - 1)] = w;
        }
        // the transfer leaves TSA one past the end (Sony's note on interrupts after transfers)
        self.touch_range(start, n + 1);
        let k = &mut self.cores[core];
        k.tsa = (start + n) & (RAM_WORDS as u32 - 1);
        k.dma = Dma { left: Some((n as u64 * DMA_CLOCKS_PER_WORD).max(1)), end_madr };
    }

    /// IOP DMA out of the SPU2: `count` words from TSA.
    pub fn dma_read(&mut self, core: usize, count: usize, end_madr: u32) -> Vec<u16> {
        let start = self.cores[core].tsa;
        let out: Vec<u16> = (0..count).map(|i| self.ram[(start as usize + i) & (RAM_WORDS - 1)]).collect();
        // reading leaves the address 0x20 past the end
        self.touch_range(start, count as u32 + 0x20);
        let k = &mut self.cores[core];
        k.statx &= !STATX_DMA_BUSY;
        k.statx |= STATX_DMA_DONE;
        k.tsa = (start + count as u32) & (RAM_WORDS as u32 - 1);
        k.dma = Dma { left: Some((count as u64 * DMA_CLOCKS_PER_WORD).max(1)), end_madr };
        out
    }

    /// AutoDMA: put the next 512 words (256 left samples, 256 right) into a free half (the
    /// one that isn't playing, if both are free).
    fn adma_fill(&mut self, c: usize) {
        loop {
            let playing = (self.pos >> 8) as usize;
            let k = &mut self.cores[c];
            if k.adma_queue.is_empty() { break; }
            let half = match k.adma_full {
                [true, true] => break,
                [false, false] => 1 - playing,
                [a, _] => a as usize,
            };
            let block: Vec<u16> = k.adma_queue.drain(..k.adma_queue.len().min(512)).collect();
            k.adma_full[half] = true;
            let base = 0x2000 + c as u32 * 0x400 + half as u32 * 0x100;
            for (i, w) in block.into_iter().enumerate() {
                let a = if i < 256 { base + i as u32 } else { base + 0x200 + (i as u32 - 256) };
                self.write_ram(a, w);
            }
        }
        let k = &mut self.cores[c];
        if k.adma_queue.is_empty() && let Some(m) = k.adma_madr.take() {
            self.dma_done.push((if c == 0 { 4 } else { 7 }, m));
        }
    }

    // ---- time --------------------------------------------------------------------------

    /// Let `clocks` IOP clocks pass.
    pub fn tick(&mut self, clocks: u32) {
        for c in 0..2 {
            let k = &mut self.cores[c];
            if let Some(left) = k.dma.left {
                if left > clocks as u64 { k.dma.left = Some(left - clocks as u64); } else {
                    k.dma.left = None;
                    self.dma_done.push((if c == 0 { 4 } else { 7 }, k.dma.end_madr));
                }
            }
        }
        self.clock += clocks;
        while self.clock >= CLOCKS_PER_SAMPLE {
            self.clock -= CLOCKS_PER_SAMPLE;
            self.sample();
        }
    }

    /// One 48 kHz sample.
    fn sample(&mut self) {
        self.samples += 1;
        for c in 0..2 {
            let (on, off) = (std::mem::take(&mut self.cores[c].kon), std::mem::take(&mut self.cores[c].koff));
            for v in 0..24 {
                if off & (1 << v) != 0 { self.key_off(c, v); }
                if on & (1 << v) != 0 { self.key_on(c, v); }
            }
            for v in 0..24 { self.run_voice(c, v); }
            // the input area being played (AutoDMA's double buffer), left then right
            let base = 0x2000 + c as u32 * 0x400 + self.pos;
            self.touch(base);
            self.touch(base + 0x200);
            // voices 1 and 3 written to the output area
            let out = 0x400 + c as u32 * 0x800 + self.pos;
            let (v1, v3) = (self.cores[c].voices[1].out as u16, self.cores[c].voices[3].out as u16);
            self.write_ram(out, v1);
            self.write_ram(out + 0x200, v3);
        }
        self.pos = (self.pos + 1) & 0x1FF;
        // a half of the input double buffer has been played: it's free for AutoDMA
        if self.pos & 0xFF == 0 {
            let done = (1 - (self.pos >> 8)) as usize;
            for c in 0..2 {
                if self.cores[c].adma_full[done] {
                    self.cores[c].adma_full[done] = false;
                    self.adma_fill(c);
                }
            }
        }
    }

    fn key_on(&mut self, c: usize, v: usize) {
        self.key_ons[c] += 1;
        let k = &mut self.cores[c];
        k.endx &= !(1 << v);
        let voice = &mut k.voices[v];
        voice.running = true;
        voice.block = voice.ssa & !7;
        voice.fetch = true;
        voice.counter = 0;
        voice.history = [0; 2];
        voice.env = 0;
        voice.phase = Phase::Attack;
        voice.env_wait = 0;
    }

    fn key_off(&mut self, c: usize, v: usize) {
        let voice = &mut self.cores[c].voices[v];
        if voice.phase != Phase::Off {
            voice.phase = Phase::Release;
            voice.env_wait = 0;
        }
    }

    /// Read and decode the voice's next 16-byte block.
    fn fetch(&mut self, c: usize, v: usize) {
        let addr = self.cores[c].voices[v].block;
        self.touch_range(addr, 8);
        let words: Vec<u16> = (0..8).map(|i| self.ram[((addr + i) as usize) & (RAM_WORDS - 1)]).collect();
        let k = &mut self.cores[c];
        let voice = &mut k.voices[v];
        let header = words[0];
        let shift = (header & 0xF) as i32;
        let shift = if shift > 12 { 9 } else { shift };
        let (f0, f1) = FILTERS[((header >> 4) & 7).min(4) as usize];
        voice.flags = (header >> 8) as u8;
        // the loop start flag marks this block as where a repeat goes back to
        if voice.flags & 4 != 0 { voice.lsa = addr; }
        let [mut old, mut older] = voice.history;
        for i in 0..28 {
            let nibble = (words[1 + i / 4] >> ((i % 4) * 4)) & 0xF;
            let raw = ((nibble << 12) as i16 as i32) >> shift;
            let s = (raw + ((old * f0 + older * f1 + 32) >> 6)).clamp(-0x8000, 0x7FFF);
            voice.samples[i] = s as i16;
            older = old;
            old = s;
        }
        voice.history = [old, older];
        voice.fetch = false;
    }

    fn run_voice(&mut self, c: usize, v: usize) {
        if !self.cores[c].voices[v].running { return; }
        if self.cores[c].voices[v].fetch { self.fetch(c, v); }
        let k = &mut self.cores[c];
        let voice = &mut k.voices[v];
        envelope(voice);
        let s = voice.samples[(voice.counter >> 12).min(27) as usize] as i32;
        voice.out = (s * voice.env >> 15) as i16;
        voice.counter += (voice.pitch as u32).min(0x3FFF);
        if voice.counter >> 12 >= 28 {
            voice.counter -= 28 << 12;
            // the end of a block: follow its loop flags
            if voice.flags & 1 != 0 {
                k.endx |= 1 << v;
                if voice.flags & 2 != 0 {
                    voice.block = voice.lsa & !7;
                } else {
                    // end without repeat: the voice goes silent (but keeps reading memory)
                    voice.block = voice.lsa & !7;
                    voice.phase = Phase::Off;
                    voice.env = 0;
                }
            } else {
                voice.block = (voice.block + 8) & (RAM_WORDS as u32 - 1);
            }
            voice.fetch = true;
        }
    }

    /// The level a core's DMA or AutoDMA is at (for tests and reports).
    pub fn statx(&self, core: usize) -> u16 { self.cores[core].statx }
}

/// One step of the ADSR envelope (nocash's PS1 SPU notes: a rate is a shift (how many samples
/// between steps, for slow rates) and a step size (for fast rates); exponential attack slows
/// down above 0x6000, exponential decrease steps in proportion to the level).
fn envelope(v: &mut Voice) {
    let (rate, decrease, exponential) = match v.phase {
        Phase::Attack => ((v.adsr1 >> 8) & 0x7F, false, v.adsr1 & 0x8000 != 0),
        Phase::Decay => (((v.adsr1 >> 4) & 0xF) << 2, true, true),
        Phase::Sustain => ((v.adsr2 >> 6) & 0x7F, v.adsr2 & 0x4000 != 0, v.adsr2 & 0x8000 != 0),
        Phase::Release => ((v.adsr2 & 0x1F) << 2, true, v.adsr2 & 0x20 != 0),
        Phase::Off => { v.env = 0; return; }
    };
    if v.env_wait > 0 {
        v.env_wait -= 1;
    } else {
        let shift = (rate >> 2) as i32;
        let step_bits = (rate & 3) as i32;
        let mut step = if decrease { -8 + step_bits } else { 7 - step_bits };
        step <<= (11 - shift).max(0);
        let mut wait = 1u32 << (shift - 11).max(0);
        if exponential && !decrease && v.env > 0x6000 { wait *= 4; }
        if exponential && decrease { step = step * v.env >> 15; }
        v.env = (v.env + step).clamp(0, 0x7FFF);
        v.env_wait = wait - 1;
    }
    match v.phase {
        Phase::Attack if v.env >= 0x7FFF => { v.phase = Phase::Decay; v.env_wait = 0; }
        Phase::Decay => {
            let sustain = (((v.adsr1 & 0xF) as i32) + 1) * 0x800;
            if v.env <= sustain { v.phase = Phase::Sustain; v.env_wait = 0; }
        }
        Phase::Release if v.env == 0 => v.phase = Phase::Off,
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CORE1: u32 = 0x400;

    #[test]
    fn statx_is_busy_until_attr_is_set_without_dma() {
        let mut s = Spu2::new();
        assert_eq!(s.read16(0x344), 0x80, "power on");
        s.write16(0x19A, 0x8000);
        assert_eq!(s.read16(0x344), 0, "core on, no DMA");
        s.write16(0x19A, 0x8020); // DMA write mode
        assert_eq!(s.read16(0x344), 0x80);
        s.dma_write(0, vec![1, 2, 3, 4], 0x1000);
        assert_eq!(s.read16(0x344), 0x400, "the DMA is done");
        assert_eq!(s.read16(CORE1 + 0x344), 0x80, "core 1 untouched");
    }

    #[test]
    fn the_data_port_and_dma_fill_memory_at_tsa() {
        let mut s = Spu2::new();
        s.write16(0x1A8, 0x0001);
        s.write16(0x1AA, 0x2345);
        s.write16(0x1AC, 0xAAAA);
        s.write16(0x1AC, 0xBBBB);
        assert_eq!(&s.ram[0x12345..0x12347], &[0xAAAA, 0xBBBB]);
        assert_eq!((s.read16(0x1A8), s.read16(0x1AA)), (1, 0x2347));
        // DMA: done after 24 IOP clocks a word
        s.write16(CORE1 + 0x1AA, 0x3000);
        s.dma_write(1, vec![7; 100], 0x5000);
        assert_eq!(s.ram[0x3063], 7);
        s.tick(2399);
        assert!(s.dma_done.is_empty());
        s.tick(1);
        assert_eq!(s.dma_done, [(7, 0x5000)]);
        assert_eq!(s.dma_read(1, 3, 0).len(), 3);
    }

    #[test]
    fn touching_irqa_interrupts_until_the_irq_is_turned_off() {
        let mut s = Spu2::new();
        s.write16(0x19C, 0);
        s.write16(0x19E, 0x5010);
        s.write16(0x1AA, 0x5000);
        s.dma_write(0, vec![0; 0x10], 0);
        assert!(!s.irq, "interrupts off");
        s.write16(0x19A, ATTR_IRQ_ENABLE);
        s.write16(0x1AA, 0x5000);
        s.dma_write(0, vec![0; 0x10], 0);
        assert!(s.irq, "one past the end of a transfer counts");
        assert_eq!(s.read16(0x7C2), 4);
        s.write16(0x19A, 0);
        assert_eq!(s.read16(0x7C2), 0);
    }

    /// A waveform: `blocks` ADPCM blocks of a constant, the last with `last_flags`.
    fn waveform(s: &mut Spu2, at: u32, blocks: u32, last_flags: u16) {
        for b in 0..blocks {
            let flags = if b == blocks - 1 { last_flags } else if b == 0 { 4 } else { 0 };
            // shift 0, filter 0; every nibble 1 -> each sample is 0x1000
            s.ram[(at + b * 8) as usize] = flags << 8;
            for i in 1..8 { s.ram[(at + b * 8 + i) as usize] = 0x1111; }
        }
    }

    #[test]
    fn a_voice_plays_through_its_blocks_and_flags_endx() {
        let mut s = Spu2::new();
        waveform(&mut s, 0x5000, 3, 1); // end, no repeat
        s.write16(0x1C0 + 12 * 2, 0); // voice 2 SSA
        s.write16(0x1C2 + 12 * 2, 0x5000);
        s.write16(0x20 + 4, 0x1000); // pitch 1.0
        s.write16(0x20 + 6, 0x0000); // fastest attack
        s.write16(0x20 + 8, 0x0000);
        s.write16(0x1A0, 1 << 2);
        s.tick(CLOCKS_PER_SAMPLE);
        assert_eq!(s.read16(0x340) & 4, 0, "keyed on: ENDX clear");
        assert_ne!(s.read16(0x20 + 0xA), 0, "attack started");
        // 3 blocks of 28 samples
        for _ in 0..82 { s.tick(CLOCKS_PER_SAMPLE); }
        assert_eq!(s.read16(0x340) & 4, 0);
        s.tick(CLOCKS_PER_SAMPLE);
        assert_eq!(s.read16(0x340) & 4, 4, "passed the end");
        assert_eq!(s.read16(0x20 + 0xA), 0, "silent after an end without repeat");
    }

    #[test]
    fn a_repeating_voice_goes_back_to_its_loop_start_and_irqa_sees_it() {
        let mut s = Spu2::new();
        waveform(&mut s, 0x6000, 2, 3); // end + repeat; block 0 has loop start
        s.write16(0x1C2, 0x6000);
        s.write16(0x4, 0x1000);
        s.write16(0x19E, 0x6000); // IRQA = the loop start
        s.write16(0x19A, ATTR_IRQ_ENABLE);
        s.write16(0x1A0, 1);
        s.tick(CLOCKS_PER_SAMPLE);
        assert!(s.irq, "reading the first block");
        s.write16(0x19A, 0);
        s.write16(0x19A, ATTR_IRQ_ENABLE);
        s.irq = false;
        for _ in 0..56 { s.tick(CLOCKS_PER_SAMPLE); }
        assert!(s.irq, "back at the loop start");
        assert_eq!(s.read16(0x340) & 1, 1);
        assert_eq!(s.read16(0x1C6), 0x6000, "LSAX was set by the flag");
    }

    #[test]
    fn the_envelope_attacks_decays_and_releases() {
        let mut v = Voice { adsr1: 0x00F | (0x10 << 8) | (0x8 << 4), adsr2: 0x1F | (0x7F << 6), phase: Phase::Attack, ..Voice::default() };
        // attack rate 0x10: shift 4, step 7 << 7 every sample
        envelope(&mut v);
        assert_eq!(v.env, 7 << 7);
        let mut n = 1;
        while v.phase == Phase::Attack { envelope(&mut v); n += 1; }
        assert_eq!(n, 0x7FFF / (7 << 7) + 1);
        // decay to the sustain level (0xF + 1) * 0x800 = 0x8000: at once
        envelope(&mut v);
        assert_eq!(v.phase, Phase::Sustain);
        v.phase = Phase::Release;
        v.env = 0x7FFF;
        v.adsr2 = 0x00; // release rate 0: -8 << 11 a sample, linear
        envelope(&mut v);
        assert_eq!(v.env, 0x7FFF - 0x4000);
        envelope(&mut v);
        envelope(&mut v);
        assert_eq!(v.phase, Phase::Off);
    }

    #[test]
    fn autodma_fills_the_free_half_and_finishes_when_all_is_in() {
        let mut s = Spu2::new();
        s.write16(0x1B0, 1);
        // two blocks: the first into the half that isn't playing (the second), then...
        s.dma_write(0, (0..1024).map(|i| i as u16).collect(), 0x9000);
        assert_eq!(s.ram[0x2100], 0, "left, second half");
        assert_eq!(s.ram[0x2101], 1);
        assert_eq!(s.ram[0x2300], 256, "right, second half");
        assert_eq!(s.ram[0x2000], 512, "then the first half (free too)");
        assert_eq!(s.dma_done, [(4, 0x9000)]);
        s.dma_done.clear();
        // both halves full: the next block waits until a half has played (256 samples)
        s.dma_write(0, vec![0xABCD; 512], 0xA000);
        s.tick(CLOCKS_PER_SAMPLE * 255);
        assert!(s.dma_done.is_empty());
        s.tick(CLOCKS_PER_SAMPLE);
        assert_eq!(s.dma_done, [(4, 0xA000)]);
        assert_eq!(s.ram[0x2000], 0xABCD, "into the first half, which just finished playing");
    }
}

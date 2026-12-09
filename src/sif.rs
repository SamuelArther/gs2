//! The SIF ("subsystem interface"): how the EE and the IOP talk to each other.
//!
//! Two parts:
//!
//! 1. The SBUS registers, which both CPUs can see (the EE at 0x1000F200, the IOP at 0x1D000000):
//!
//!    | EE | IOP | Name | What it's for |
//!    | --- | --- | --- | --- |
//!    | 0x1000F200 | 0x1D000000 | MSCOM | a number from the EE to the IOP ("Master to Slave") |
//!    | 0x1000F210 | 0x1D000010 | SMCOM | a number from the IOP to the EE ("Slave to Master") |
//!    | 0x1000F220 | 0x1D000020 | MSFLG | flags from the EE to the IOP |
//!    | 0x1000F230 | 0x1D000030 | SMFLG | flags from the IOP to the EE |
//!    | 0x1000F240 | 0x1D000040 | CTRL  | control bits (mostly unknown) |
//!    | 0x1000F260 | 0x1D000060 | BD6   | unknown, set up at power on |
//!
//!    Only the EE writes MSCOM, only the IOP writes SMCOM. The flag registers work like a pair
//!    of semaphores: the side that *sends* a flag writes 1s to set bits, the side that
//!    *receives* it writes 1s to clear them. The bits the BIOS uses (ps2tek): 0x10000 = "SIF is
//!    set up", 0x20000 = "SIF commands are set up", 0x40000 = "the IOP has finished booting".
//!
//! 2. Two DMA paths with a FIFO in the middle, for moving whole blocks of memory:
//!    - SIF0, IOP to EE: IOP DMA channel 9 pushes, EE DMA channel 5 pulls.
//!    - SIF1, EE to IOP: EE DMA channel 6 pushes, IOP DMA channel 10 pulls.
//!
//!    Both sides use "chain" mode: they follow a list of tags in memory, each saying "this many
//!    words, from/to here". Tags have to cross the FIFO too, so that the receiving side knows
//!    where to put things:
//!    - SIF0: an IOP tag is 4 words: [IOP address + flags, word count, EE DMAtag (2 words)].
//!      With CHCR bit 8 set the IOP sends the EE DMAtag through the FIFO before the data, and
//!      the EE's channel 5 reads it to find out where the data goes in EE memory.
//!    - SIF1: the EE's BIOS puts the IOP's tag at the start of the data itself, as a
//!      quadword: [IOP address + flags, word count, 2 unused words]. IOP channel 10 runs with
//!      CHCR bit 8 set, which means "tags are 4 words": it takes those 4 words as its tag, then
//!      the data. (If the EE's channel has the "transfer tag" bit, CHCR bit 6, its own 16-byte
//!      tag goes through the FIFO first, as on any EE DMA channel.)
//!
//!    IOP tag bits: 0-23 = address, 30 = interrupt when this block is done, 31 = last block.
//!
//!    EE DMAtag bits: 0-15 = quadwords, 28-30 = what to do next (ID), 31 = interrupt,
//!    32-62 = address, 63 = the address is in the scratchpad.
//!
//!    The EE side moves everything in quadwords (4 words), so the EE DMAtag that SIF0 sends is
//!    padded out to a quadword in the FIFO and the EE's channel 5 takes all 4 words as its tag.
//!    (The real FIFO's insides can't be seen by software, so how the padding is done doesn't
//!    change anything a program can see.)
//!
//! SIF2 (EE channel 7, IOP channel 2) is for PS1 mode and debugging, and isn't here yet.

use crate::bus::Bus;
use crate::iop::io::CHCR_START;
use std::collections::VecDeque;

/// How many 32-bit words fit in each FIFO before the sending side has to wait.
const FIFO_WORDS: usize = 128;

/// EE DMA CHCR bits
const EE_STR: u32 = 1 << 8; // the channel is running
const EE_TTE: u32 = 1 << 6; // send the tag's top half before the data
const EE_TIE: u32 = 1 << 7; // a tag with its interrupt bit set stops the chain

/// Where a channel is in its transfer.
#[derive(Default, Clone, Copy, Debug)]
pub struct Progress {
    /// words left in the current block
    remaining: u32,
    /// where the next word goes / comes from
    addr: u32,
    /// the current block came from a tag with the interrupt bit set
    irq: bool,
    /// the current block is the last one
    last: bool,
    /// the address is in the EE's scratchpad (EE side only)
    spr: bool,
    /// how many of the last `remaining` words are only padding (IOP side only, see `padded`)
    pad: u32,
}

/// An IOP block of `words` words, padded up to whole quadwords: the EE's side of the SIF only
/// moves quadwords, so the SIF pads IOP-to-EE blocks with extra words and drops the extra words
/// at the end of EE-to-IOP blocks. Returns (words to move, how many of those are padding).
fn padded(words: u32) -> (u32, u32) {
    let pad = words.wrapping_neg() & 3;
    (words + pad, pad)
}

/// One EE DMA channel's registers (channels 5 and 6 here; 0-2 in `dmac.rs`).
#[derive(Default, Clone, Copy, Debug)]
pub struct EeChannel {
    pub chcr: u32,
    pub madr: u32,
    pub qwc: u32,
    pub tadr: u32,
    pub asr: [u32; 2],
    pub sadr: u32,
}

#[derive(Default)]
pub struct Sif {
    pub mscom: u32,
    pub smcom: u32,
    pub msflg: u32,
    pub smflg: u32,
    ee_ctrl: u32,
    iop_ctrl: u32,
    pub bd6: u32,
    /// SIF0 (IOP to EE) and SIF1 (EE to IOP) FIFOs
    pub fifo0: VecDeque<u32>,
    pub fifo1: VecDeque<u32>,
    /// EE channels 5 (SIF0) and 6 (SIF1)
    pub ee5: EeChannel,
    pub ee6: EeChannel,
    ee5_at: Progress,
    ee6_at: Progress,
    iop9_at: Progress,
    iop10_at: Progress,
    /// how many words went each way (for the report at the end)
    pub words_to_ee: u64,
    pub words_to_iop: u64,
    /// every change to the flag registers: (true = the EE did it, register address, new value)
    pub flag_log: Vec<(bool, u32, u32)>,
}

impl Sif {
    pub fn new() -> Sif { Sif::default() }

    fn note(&mut self, ee: bool, reg: u32, value: u32) {
        if self.flag_log.len() < 1000 { self.flag_log.push((ee, reg, value)); }
    }

    /// IOP channel 9 or 10 was just started: it begins with a fresh tag.
    pub fn reset_iop_channel(&mut self, ch: usize) {
        if ch == 9 { self.iop9_at = Progress::default(); } else { self.iop10_at = Progress::default(); }
    }

    // ---- the EE's side -----------------------------------------------------------------

    /// Does this EE address belong to the SIF?
    pub fn ee_owns(addr: u32) -> bool {
        matches!(addr, 0x1000_C000..=0x1000_C0FF | 0x1000_C400..=0x1000_C4FF | 0x1000_F200..=0x1000_F26F)
    }

    pub fn ee_read(&mut self, addr: u32) -> u32 {
        match addr {
            0x1000_C000..=0x1000_C0FF => ee_chan_read(&self.ee5, addr),
            0x1000_C400..=0x1000_C4FF => ee_chan_read(&self.ee6, addr),
            0x1000_F200 => self.mscom,
            0x1000_F210 => self.smcom,
            0x1000_F220 => self.msflg,
            0x1000_F230 => self.smflg,
            // bits 1, 8 and 28-31 always read as 1 on the EE's side (ps2tek)
            0x1000_F240 => self.ee_ctrl | 0xF000_0102,
            0x1000_F260 => self.bd6,
            _ => 0,
        }
    }

    pub fn ee_write(&mut self, addr: u32, value: u32) {
        match addr {
            0x1000_C000..=0x1000_C0FF => {
                if ee_chan_write(&mut self.ee5, addr, value) { self.ee5_at = Progress::default(); }
            }
            0x1000_C400..=0x1000_C4FF => {
                if ee_chan_write(&mut self.ee6, addr, value) { self.ee6_at = Progress::default(); }
            }
            0x1000_F200 => { self.mscom = value; self.note(true, addr, value); }
            0x1000_F220 => { self.msflg |= value; self.note(true, addr, self.msflg); }
            0x1000_F230 => { self.smflg &= !value; self.note(true, addr, self.smflg); }
            0x1000_F240 => self.ee_ctrl = value & !0xF000_0102,
            0x1000_F260 => self.bd6 = value,
            _ => {} // SMCOM can't be written from the EE
        }
    }

    // ---- the IOP's side ----------------------------------------------------------------

    pub fn iop_read(&mut self, addr: u32) -> u32 {
        match addr & 0xFF {
            0x00 => self.mscom,
            0x10 => self.smcom,
            0x20 => self.msflg,
            0x30 => self.smflg,
            // bits 1 and 28-31 read as 1 on the IOP's side, bit 8 as 0 (ps2tek)
            0x40 => (self.iop_ctrl | 0xF000_0002) & !0x100,
            0x60 => self.bd6,
            _ => 0,
        }
    }

    pub fn iop_write(&mut self, addr: u32, value: u32) {
        match addr & 0xFF {
            0x10 => { self.smcom = value; self.note(false, addr, value); }
            0x20 => { self.msflg &= !value; self.note(false, addr, self.msflg); }
            0x30 => { self.smflg |= value; self.note(false, addr, self.smflg); }
            0x40 => self.iop_ctrl = value & !0xF000_0002,
            0x60 => self.bd6 = value,
            _ => {} // MSCOM can't be written from the IOP
        }
    }
}

pub(crate) fn ee_chan_read(c: &EeChannel, addr: u32) -> u32 {
    match addr & 0xFF {
        0x00 => c.chcr,
        0x10 => c.madr,
        0x20 => c.qwc,
        0x30 => c.tadr,
        0x40 => c.asr[0],
        0x50 => c.asr[1],
        0x80 => c.sadr,
        _ => 0,
    }
}

/// Write an EE channel register. Says whether that started the channel.
pub(crate) fn ee_chan_write(c: &mut EeChannel, addr: u32, value: u32) -> bool {
    match addr & 0xFF {
        0x00 => {
            let started = value & EE_STR != 0 && c.chcr & EE_STR == 0;
            c.chcr = value;
            return started;
        }
        0x10 => c.madr = value & 0x7FFF_FFF0 | (value & 0x8000_0000),
        0x20 => c.qwc = value & 0xFFFF,
        0x30 => c.tadr = value & 0x7FFF_FFF0 | (value & 0x8000_0000),
        0x40 => c.asr[0] = value,
        0x50 => c.asr[1] = value,
        0x80 => c.sadr = value & 0x3FF0,
        _ => {}
    }
    false
}

// ---- moving the data ------------------------------------------------------------------------

impl Bus {
    pub(crate) fn ee_mem_read32(&self, addr: u32, spr: bool) -> u32 {
        let m: &[u8] = if spr { &self.scratch } else { &self.ram };
        let a = (addr as usize) & (m.len() - 1) & !3;
        u32::from_le_bytes(m[a..a + 4].try_into().unwrap())
    }

    fn ee_mem_write32(&mut self, addr: u32, spr: bool, v: u32) {
        let m: &mut [u8] = if spr { &mut self.scratch } else { &mut self.ram };
        let a = (addr as usize) & (m.len() - 1) & !3;
        m[a..a + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn iop_mem_read32(&self, addr: u32) -> u32 {
        let a = (addr as usize) & (self.iop_ram.len() - 1) & !3;
        u32::from_le_bytes(self.iop_ram[a..a + 4].try_into().unwrap())
    }

    fn iop_mem_write32(&mut self, addr: u32, v: u32) {
        let a = (addr as usize) & (self.iop_ram.len() - 1) & !3;
        self.iop_ram[a..a + 4].copy_from_slice(&v.to_le_bytes());
    }

    /// Is the SIF doing anything at all right now?
    fn sif_busy(&self) -> bool {
        let d = &self.iop_io.dma;
        self.sif.ee5.chcr & EE_STR != 0
            || self.sif.ee6.chcr & EE_STR != 0
            || d.chcr[9] & CHCR_START != 0
            || d.chcr[10] & CHCR_START != 0
    }

    /// Move as much data through the SIF as both sides allow right now.
    pub fn run_sif(&mut self) {
        if !self.sif_busy() { return; }
        loop {
            let moved = self.sif1_ee_send() | self.sif1_iop_receive() | self.sif0_iop_send() | self.sif0_ee_receive();
            if !moved { break; }
        }
    }

    // SIF1, the EE's side: EE channel 6 follows its tag list and pushes into the FIFO.
    fn sif1_ee_send(&mut self) -> bool {
        if self.sif.ee6.chcr & EE_STR == 0 || !self.io.dmac_on() { return false; }
        let mut moved = false;
        loop {
            let mut at = self.sif.ee6_at;
            if at.remaining == 0 {
                if at.last {
                    self.sif.ee6.chcr &= !EE_STR;
                    self.io.dmac_stat |= 1 << 6;
                    return true;
                }
                let c = self.sif.ee6;
                if c.chcr & 0xC == 0 {
                    // normal mode: one block of QWC quadwords from MADR
                    at = Progress { remaining: c.qwc * 4, addr: c.madr, last: true, irq: false, spr: c.madr >> 31 != 0, pad: 0 };
                } else {
                    // chain mode: read the next tag
                    if self.sif.fifo1.len() + 4 > FIFO_WORDS { return moved; }
                    let tspr = c.tadr >> 31 != 0;
                    let lo = self.ee_mem_read32(c.tadr, tspr);
                    let hi = self.ee_mem_read32(c.tadr + 4, tspr);
                    if c.chcr & EE_TTE != 0 {
                        for i in 0..4 {
                            let w = self.ee_mem_read32(c.tadr + 4 * i, tspr);
                            self.sif.fifo1.push_back(w);
                        }
                    }
                    at = self.ee_source_tag(lo, hi);
                }
                self.sif.ee6.madr = at.addr;
                self.sif.ee6.qwc = at.remaining / 4;
                moved = true;
            }
            while at.remaining > 0 && self.sif.fifo1.len() < FIFO_WORDS {
                let w = self.ee_mem_read32(at.addr, at.spr);
                self.sif.fifo1.push_back(w);
                at.addr = at.addr.wrapping_add(4);
                at.remaining -= 1;
                self.sif.words_to_iop += 1;
                moved = true;
            }
            self.sif.ee6.madr = at.addr;
            self.sif.ee6.qwc = at.remaining.div_ceil(4);
            self.sif.ee6_at = at;
            if at.remaining > 0 { return moved; }
        }
    }

    /// Follow an EE "source chain" tag (EE memory to a device) and say what block to send.
    fn ee_source_tag(&mut self, lo: u32, hi: u32) -> Progress {
        let c = &mut self.sif.ee6;
        let qwc = lo & 0xFFFF;
        let id = (lo >> 28) & 7;
        let irq = lo >> 31 != 0;
        let addr = hi & 0x7FFF_FFF0;
        let spr = hi >> 31 != 0;
        c.chcr = (c.chcr & 0xFFFF) | (lo & 0xFFFF_0000);
        let after_tag = c.tadr.wrapping_add(16);
        let after_data = after_tag.wrapping_add(qwc * 16);
        let tag_spr = c.tadr & 0x8000_0000;
        let asp = (c.chcr >> 4) & 3;
        // where the data is, and whether this is the end
        let (data, data_spr, mut last) = match id {
            0 => { c.tadr = after_tag; (addr, spr, true) }  // refe: data elsewhere, then stop
            1 => { c.tadr = after_data; (after_tag, tag_spr != 0, false) } // cnt: data follows the tag
            2 => { c.tadr = addr | (hi & 0x8000_0000); (after_tag, tag_spr != 0, false) } // next
            3 | 4 => { c.tadr = after_tag; (addr, spr, false) } // ref / refs: data elsewhere
            5 => {
                // call: remember where to come back to, go to the tag at ADDR
                if asp < 2 { c.asr[asp as usize] = after_data; }
                c.chcr = (c.chcr & !0x30) | ((asp + 1).min(2) << 4);
                c.tadr = addr | (hi & 0x8000_0000);
                (after_tag, tag_spr != 0, false)
            }
            6 => {
                // ret: come back to the remembered tag, or stop if there isn't one
                let last = asp == 0;
                if asp > 0 {
                    c.tadr = c.asr[(asp - 1) as usize];
                    c.chcr = (c.chcr & !0x30) | ((asp - 1) << 4);
                }
                (after_tag, tag_spr != 0, last)
            }
            _ => (after_tag, tag_spr != 0, true), // end: data follows the tag, then stop
        };
        if irq && c.chcr & EE_TIE != 0 { last = true; }
        Progress { remaining: qwc * 4, addr: data, irq, last, spr: data_spr, pad: 0 }
    }

    // SIF1, the IOP's side: IOP channel 10 reads tags and data out of the FIFO.
    fn sif1_iop_receive(&mut self) -> bool {
        if self.iop_io.dma.chcr[10] & CHCR_START == 0 || !self.iop_io.dma_allowed(10) { return false; }
        let mut moved = false;
        loop {
            let mut at = self.sif.iop10_at;
            if at.remaining == 0 {
                // the tag is 2 words, or 4 with CHCR bit 8 (the other 2 aren't used)
                let tag_words = if self.iop_io.dma.chcr[10] & (1 << 8) != 0 { 4 } else { 2 };
                if self.sif.fifo1.len() < tag_words { return moved; }
                let w0 = self.sif.fifo1.pop_front().unwrap();
                let w1 = self.sif.fifo1.pop_front().unwrap();
                for _ in 2..tag_words { self.sif.fifo1.pop_front(); }
                let (remaining, pad) = padded(w1 & 0x00FF_FFFF);
                at = Progress { addr: w0 & 0x00FF_FFFF, remaining, pad, irq: w0 & (1 << 30) != 0, last: w0 >> 31 != 0, spr: false };
                self.iop_io.dma.madr[10] = at.addr;
                moved = true;
            }
            while at.remaining > 0 {
                let Some(w) = self.sif.fifo1.pop_front() else { break };
                if at.remaining > at.pad {
                    self.iop_mem_write32(at.addr, w);
                    at.addr = at.addr.wrapping_add(4);
                }
                at.remaining -= 1;
                moved = true;
            }
            self.iop_io.dma.madr[10] = at.addr;
            self.sif.iop10_at = at;
            if at.remaining > 0 { return moved; }
            self.sif.iop10_at = Progress::default();
            if at.irq && self.iop_io.dma_tag_irq_enabled(10) { self.iop_io.dma_flag(10); }
            if at.last {
                self.iop_io.dma_done(10);
                return true;
            }
        }
    }

    // SIF0, the IOP's side: IOP channel 9 follows its tag list and pushes into the FIFO.
    fn sif0_iop_send(&mut self) -> bool {
        if self.iop_io.dma.chcr[9] & CHCR_START == 0 || !self.iop_io.dma_allowed(9) { return false; }
        let mut moved = false;
        loop {
            let mut at = self.sif.iop9_at;
            if at.remaining == 0 {
                let d = &self.iop_io.dma;
                let tadr = d.tadr[9];
                let chcr = d.chcr[9];
                if self.sif.fifo0.len() + 4 > FIFO_WORDS { return moved; }
                let w0 = self.iop_mem_read32(tadr);
                let w1 = self.iop_mem_read32(tadr + 4);
                if chcr & (1 << 8) != 0 {
                    // send the EE's DMAtag first, as a whole quadword (the top half is unused)
                    let (a, b) = (self.iop_mem_read32(tadr + 8), self.iop_mem_read32(tadr + 12));
                    self.sif.fifo0.extend([a, b, 0, 0]);
                    self.iop_io.dma.tadr[9] = tadr + 16;
                } else {
                    self.iop_io.dma.tadr[9] = tadr + 8;
                }
                let (remaining, pad) = padded(w1 & 0x00FF_FFFF);
                at = Progress { addr: w0 & 0x00FF_FFFF, remaining, pad, irq: w0 & (1 << 30) != 0, last: w0 >> 31 != 0, spr: false };
                self.iop_io.dma.madr[9] = at.addr;
                moved = true;
            }
            while at.remaining > 0 && self.sif.fifo0.len() < FIFO_WORDS {
                if at.remaining > at.pad {
                    let w = self.iop_mem_read32(at.addr);
                    self.sif.fifo0.push_back(w);
                    at.addr = at.addr.wrapping_add(4);
                    self.sif.words_to_ee += 1;
                } else {
                    self.sif.fifo0.push_back(0);
                }
                at.remaining -= 1;
                moved = true;
            }
            self.iop_io.dma.madr[9] = at.addr;
            self.sif.iop9_at = at;
            if at.remaining > 0 { return moved; }
            self.sif.iop9_at = Progress::default();
            if at.irq && self.iop_io.dma_tag_irq_enabled(9) { self.iop_io.dma_flag(9); }
            if at.last {
                self.iop_io.dma_done(9);
                return true;
            }
        }
    }

    // SIF0, the EE's side: EE channel 5 reads DMAtags and data out of the FIFO.
    fn sif0_ee_receive(&mut self) -> bool {
        if self.sif.ee5.chcr & EE_STR == 0 || !self.io.dmac_on() { return false; }
        let mut moved = false;
        loop {
            let mut at = self.sif.ee5_at;
            if at.remaining == 0 {
                if at.last {
                    self.sif.ee5.chcr &= !EE_STR;
                    self.io.dmac_stat |= 1 << 5;
                    self.sif.ee5_at = Progress::default();
                    return true;
                }
                let c = self.sif.ee5;
                if c.chcr & 0xC == 0 {
                    at = Progress { remaining: c.qwc * 4, addr: c.madr, last: true, irq: false, spr: c.madr >> 31 != 0, pad: 0 };
                } else {
                    // chain mode: the DMAtag comes through the FIFO as a quadword (only the bottom
                    // half means anything), and says where the data goes
                    if self.sif.fifo0.len() < 4 { return moved; }
                    let lo = self.sif.fifo0.pop_front().unwrap();
                    let hi = self.sif.fifo0.pop_front().unwrap();
                    self.sif.fifo0.drain(..2);
                    let id = (lo >> 28) & 7;
                    let irq = lo >> 31 != 0;
                    let c = &mut self.sif.ee5;
                    c.chcr = (c.chcr & 0xFFFF) | (lo & 0xFFFF_0000);
                    let last = id == 7 || (irq && c.chcr & EE_TIE != 0);
                    at = Progress { remaining: (lo & 0xFFFF) * 4, addr: hi & 0x7FFF_FFF0, irq, last, spr: hi >> 31 != 0, pad: 0 };
                }
                moved = true;
            }
            while at.remaining > 0 {
                let Some(w) = self.sif.fifo0.pop_front() else { break };
                self.ee_mem_write32(at.addr, at.spr, w);
                at.addr = at.addr.wrapping_add(4);
                at.remaining -= 1;
                moved = true;
            }
            self.sif.ee5.madr = at.addr;
            self.sif.ee5.qwc = at.remaining.div_ceil(4);
            self.sif.ee5_at = at;
            if at.remaining > 0 { return moved; }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bus() -> Bus {
        let mut bus = Bus::new(vec![]);
        bus.io.verbose = false;
        bus.iop_io.verbose = false;
        bus
    }

    #[test]
    fn flags_are_set_by_the_sender_and_cleared_by_the_receiver() {
        let mut b = bus();
        // EE to IOP: the EE sets bits, the IOP clears them
        b.write32(0xB000_F220, 0x10000);
        b.write32(0xB000_F220, 0x20000);
        assert_eq!(b.iop_read32(0xBD00_0020), 0x30000);
        b.iop_write32(0xBD00_0020, 0x10000);
        assert_eq!(b.read32(0xB000_F220), 0x20000);
        // IOP to EE: the IOP sets bits, the EE clears them
        b.iop_write32(0xBD00_0030, 0x40000);
        assert_eq!(b.read32(0xB000_F230), 0x40000);
        b.write32(0xB000_F230, 0x40000);
        assert_eq!(b.iop_read32(0xBD00_0030), 0);
        // the "mailbox" registers only go one way each
        b.write32(0xB000_F200, 0x1234);
        b.iop_write32(0xBD00_0000, 0x9999);
        assert_eq!(b.iop_read32(0xBD00_0000), 0x1234);
        b.iop_write32(0xBD00_0010, 0x5678);
        b.write32(0xB000_F210, 0x9999);
        assert_eq!(b.read32(0xB000_F210), 0x5678);
        // CTRL: bits that always read as 1 (bit 8 only on the EE's side)
        assert_eq!(b.read32(0xB000_F240) & 0xF000_0102, 0xF000_0102);
        assert_eq!(b.iop_read32(0xBD00_0040) & 0xF000_0102, 0xF000_0002);
    }

    /// Switch on the DMA controllers and the SIF channels, like the BIOS does.
    fn dma_on(b: &mut Bus) {
        b.write32(0xB000_E000, 1); // D_CTRL: EE DMAC on
        b.write32(0xB000_E010, (1 << 21) | (1 << 22)); // D_STAT: channel 5/6 interrupts allowed
        b.iop_write32(0xBF80_1570, 0x0000_8800); // DPCR2: channels 9 and 10 on (bits 11, 15)
        b.iop_write32(0xBF80_1578, 1); // DMACEN
        b.iop_write32(0xBF80_10F4, 1 << 23); // DICR master enable
    }

    #[test]
    fn sif1_moves_a_block_from_ee_ram_to_iop_ram() {
        let mut b = bus();
        dma_on(&mut b);
        // the way the BIOS does it: the IOP's tag is the first quadword of the data, followed
        // by 8 words. IOP tag: address 0x9600, "interrupt" + "last" bits, 8 words.
        let data = 0x0001_EA00u32;
        b.write32(0x8000_0000 | data, 0xC000_9600);
        b.write32(0x8000_0004 | data, 8);
        for i in 0..8 { b.write32(0x8000_0010 + data + 4 * i, 0x100 + i); }
        // EE DMAtag at 0x1E800: "refe" (ID 0), 3 quadwords at `data`
        b.write64(0x8001_E800, (data as u64) << 32 | 3);
        // IOP channel 10: chain, 4-word tags (bit 8), start; tag interrupts + mask for ch10
        b.iop_write32(0xBF80_1574, (1 << 10) | (1 << 19));
        b.iop_write32(0xBF80_1538, 0x4100_0300);
        // EE channel 6: chain mode, interrupt on tag, start
        b.write32(0xB000_C430, 0x1E800);
        b.write32(0xB000_C400, 0x184);
        b.run_sif();
        for i in 0..8 { assert_eq!(b.iop_read32(0x9600 + 4 * i), 0x100 + i); }
        assert_eq!(b.iop_read32(0x9620), 0, "nothing past the 8 words");
        assert_eq!(b.read32(0xB000_C400) & 0x100, 0, "EE channel 6 finished");
        assert_ne!(b.io.dmac_stat & (1 << 6), 0, "and said so in D_STAT");
        assert_eq!(b.iop_io.dma.chcr[10] & CHCR_START, 0, "IOP channel 10 stopped at the last tag");
        assert_ne!(b.iop_io.dma.dicr2 & (1 << 27), 0, "channel 10's interrupt flag");
        assert_ne!(b.iop_io.i_stat & (1 << 3), 0, "IOP IRQ 3 (DMA)");
        assert!(b.sif.fifo1.is_empty());
    }

    #[test]
    fn sif0_moves_a_block_from_iop_ram_to_ee_ram_padded_to_quadwords() {
        let mut b = bus();
        dma_on(&mut b);
        // 6 words in IOP RAM at 0x2000
        for i in 0..6 { b.iop_write32(0x2000 + 4 * i, 0xA0 + i); }
        b.write32(0x8010_0018, 0xDEAD); // where the 2 padding words will land
        // IOP tag at 0x3000: [address | last | interrupt, 6 words, EE DMAtag (2 words)]
        // EE DMAtag: "end" (ID 7) with the interrupt bit, 2 quadwords, to EE address 0x100000
        b.iop_write32(0x3000, 0xC000_2000);
        b.iop_write32(0x3004, 6);
        b.iop_write32(0x3008, 0x8000_0000 | (7 << 28) | 2);
        b.iop_write32(0x300C, 0x0010_0000);
        // EE channel 5: chain mode, start (it waits for tags to arrive)
        b.write32(0xB000_C000, 0x184);
        b.run_sif();
        assert_ne!(b.read32(0xB000_C000) & 0x100, 0, "still waiting: the IOP hasn't sent anything");
        // IOP channel 9: chain, send the EE tag (bit 8), from RAM (bit 0), start
        b.iop_write32(0xBF80_152C, 0x3000);
        b.iop_write32(0xBF80_1528, 0x0100_0701);
        b.run_sif();
        for i in 0..6 { assert_eq!(b.read32(0x8010_0000 + 4 * i), 0xA0 + i); }
        assert_eq!(b.read32(0x8010_0018), 0, "the block was padded out to whole quadwords");
        assert_eq!(b.read32(0xB000_C000) & 0x100, 0, "EE channel 5 finished at the end tag");
        assert_ne!(b.io.dmac_stat & (1 << 5), 0);
        assert_eq!(b.iop_io.dma.chcr[9] & CHCR_START, 0);
        assert_eq!(b.sif.words_to_ee, 6);
        assert!(b.sif.fifo0.is_empty());
    }

    #[test]
    fn a_small_fifo_still_gets_everything_across() {
        // a block bigger than the FIFO: both sides have to take turns
        let mut b = bus();
        dma_on(&mut b);
        let words = 4 * FIFO_WORDS as u32;
        for i in 0..words { b.iop_write32(0x4000 + 4 * i, i * 3); }
        b.iop_write32(0x3000, 0x8000_4000);
        b.iop_write32(0x3004, words);
        b.iop_write32(0x3008, (7 << 28) | words / 4);
        b.iop_write32(0x300C, 0x0020_0000);
        b.iop_write32(0xBF80_152C, 0x3000);
        b.iop_write32(0xBF80_1528, 0x0100_0701);
        b.write32(0xB000_C000, 0x104);
        b.run_sif();
        for i in 0..words { assert_eq!(b.read32(0x8020_0000 + 4 * i), i * 3); }
        assert_eq!(b.read32(0xB000_C000) & 0x100, 0);
    }
}

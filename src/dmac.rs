//! The EE's DMA controller, channels 0-2: VIF0, VIF1 and the GIF (path 3).
//!
//! (Channels 5 and 6, the SIF, are in `sif.rs`; D_CTRL, D_STAT and the rest of the
//! controller's own registers are in `io.rs`. The other channels aren't here yet.)
//!
//! Each channel has the same registers, at 0x1000_8000 (ch0), 0x1000_9000 (ch1) and
//! 0x1000_A000 (ch2):
//!
//! | Offset | Name | What |
//! | --- | --- | --- |
//! | 0x00 | CHCR | bit 0 = direction (1 = from memory), bits 2-3 = mode (0 normal, 1 chain), bits 4-5 = how deep in CALLs, bit 6 = TTE (send the tag too), bit 7 = TIE (a tag's IRQ bit stops the chain), bit 8 = STR (running), bits 16-31 = the last tag's top half |
//! | 0x10 | MADR | where the data is (bit 31 = in the scratchpad) |
//! | 0x20 | QWC | how many quadwords |
//! | 0x30 | TADR | where the next tag is (chain mode) |
//! | 0x40, 0x50 | ASR0, ASR1 | where CALL tags return to |
//!
//! Normal mode moves QWC quadwords from MADR. Chain mode follows a list of 128-bit "DMAtags"
//! in memory; each says how many quadwords, where they are, and where the next tag is:
//! bits 0-15 = QWC, 28-30 = ID (0 refe, 1 cnt, 2 next, 3 ref, 4 refs, 5 call, 6 ret,
//! 7 end), 31 = IRQ, 32-62 = ADDR, 63 = ADDR is in the scratchpad.
//! With TTE, a VIF channel also sends the tag's top 64 bits first: two VIFcodes.
//!
//! GS2 moves a whole transfer the moment it starts (or as soon as the DMAC is switched on and
//! not suspended): the VIFs and the GIF take all of it into their FIFOs at once.

use crate::bus::Bus;
use crate::sif::{EeChannel, ee_chan_read, ee_chan_write};

const STR: u32 = 1 << 8;
const TTE: u32 = 1 << 6;
const TIE: u32 = 1 << 7;
/// Give up on a chain after this many quadwords (a broken tag list could loop for ever).
const MAX_QWORDS: u32 = 1 << 22;

#[derive(Default)]
pub struct Dmac {
    pub ch: [EeChannel; 3],
    /// quadwords moved by each channel
    pub moved: [u64; 3],
    /// transfers GS2 can't do yet (VIF1 to memory, ...)
    pub skipped: u64,
}

impl Dmac {
    pub fn new() -> Dmac { Dmac::default() }

    /// Does this EE address belong to channels 0-2? Which one?
    pub fn channel_of(addr: u32) -> Option<usize> {
        match addr {
            0x1000_8000..=0x1000_80FF => Some(0),
            0x1000_9000..=0x1000_90FF => Some(1),
            0x1000_A000..=0x1000_A0FF => Some(2),
            _ => None,
        }
    }

    pub fn read(&self, ch: usize, addr: u32) -> u32 { ee_chan_read(&self.ch[ch], addr) }

    /// Write a register. Says whether that started the channel.
    pub fn write(&mut self, ch: usize, addr: u32, v: u32) -> bool { ee_chan_write(&mut self.ch[ch], addr, v) }

    /// Is any channel waiting to run?
    pub fn waiting(&self) -> bool { self.ch.iter().any(|c| c.chcr & STR != 0) }
}

impl Bus {
    /// Run every channel that's started, if the DMAC lets it.
    /// (D_CTRL bit 0 switches the DMAC on; D_ENABLE bit 16 holds every channel.)
    pub fn ee_dma_run(&mut self) {
        if !self.io.dmac_on() || self.io.dmac_held() { return; }
        for ch in 0..3 {
            if self.dmac.ch[ch].chcr & STR != 0 { self.ee_dma_transfer(ch); }
        }
    }

    fn ee_dma_transfer(&mut self, ch: usize) {
        let c = self.dmac.ch[ch];
        if c.chcr & 1 == 0 {
            // to memory: only VIF1 can (reading back from the GS); there's no GS to read
            self.dmac.skipped += 1;
        } else if c.chcr & 0xC == 0 {
            // normal mode: one block
            let (madr, qwc) = (c.madr, c.qwc);
            self.ee_dma_block(ch, madr, qwc);
            let c = &mut self.dmac.ch[ch];
            c.madr = madr.wrapping_add(qwc * 16);
            c.qwc = 0;
        } else {
            self.ee_dma_chain(ch);
        }
        self.dmac.ch[ch].chcr &= !STR;
        self.io.dmac_stat |= 1 << ch;
    }

    /// Move `qwc` quadwords from `addr` to the channel's device.
    fn ee_dma_block(&mut self, ch: usize, addr: u32, qwc: u32) {
        let spr = addr & 0x8000_0000 != 0;
        for n in 0..qwc {
            let a = addr.wrapping_add(16 * n);
            let w: [u32; 4] = std::array::from_fn(|i| self.ee_mem_read32(a + 4 * i as u32, spr));
            self.ee_dma_deliver(ch, w);
        }
        self.dmac.moved[ch] += qwc as u64;
    }

    fn ee_dma_deliver(&mut self, ch: usize, w: [u32; 4]) {
        match ch {
            0 => self.vif0.push_qword(w),
            1 => self.vif1.push_qword(w),
            _ => self.gif.write_qword(crate::vu::to128(w)),
        }
    }

    /// Chain mode: follow the tags until one says stop.
    fn ee_dma_chain(&mut self, ch: usize) {
        let mut total = 0;
        loop {
            let c = &mut self.dmac.ch[ch];
            let tadr = c.tadr;
            let tspr = tadr & 0x8000_0000 != 0;
            let tag: [u32; 4] = std::array::from_fn(|i| self.ee_mem_read32(tadr.wrapping_add(4 * i as u32), tspr));
            let (lo, hi) = (tag[0], tag[1]);
            let c = &mut self.dmac.ch[ch];
            let qwc = lo & 0xFFFF;
            let id = (lo >> 28) & 7;
            let irq = lo >> 31 != 0;
            let addr = hi & 0x7FFF_FFF0 | (hi & 0x8000_0000);
            c.chcr = (c.chcr & 0xFFFF) | (lo & 0xFFFF_0000);
            let after_tag = tadr.wrapping_add(16);
            let after_data = after_tag.wrapping_add(qwc * 16);
            let asp = (c.chcr >> 4) & 3;
            let (data, mut last) = match id {
                0 => { c.tadr = after_tag; (addr, true) }          // refe: data at ADDR, then stop
                1 => { c.tadr = after_data; (after_tag, false) }   // cnt: data after the tag
                2 => { c.tadr = addr; (after_tag, false) }         // next: data after the tag, next tag at ADDR
                3 | 4 => { c.tadr = after_tag; (addr, false) }     // ref / refs: data at ADDR
                5 => {
                    // call: remember where to come back to, carry on at ADDR
                    if asp < 2 { c.asr[asp as usize] = after_data; }
                    c.chcr = (c.chcr & !0x30) | ((asp + 1).min(2) << 4);
                    c.tadr = addr;
                    (after_tag, false)
                }
                6 => {
                    // ret: back to the last call, or stop if there wasn't one
                    if asp > 0 {
                        c.tadr = c.asr[(asp - 1) as usize];
                        c.chcr = (c.chcr & !0x30) | ((asp - 1) << 4);
                    }
                    (after_tag, asp == 0)
                }
                _ => (after_tag, true),                            // end: data after the tag, then stop
            };
            if irq && c.chcr & TIE != 0 { last = true; }
            let tte = c.chcr & TTE != 0;
            if tte && ch < 2 {
                // the tag's top half goes to the VIF first: two VIFcodes
                let vif = if ch == 0 { &mut self.vif0 } else { &mut self.vif1 };
                vif.fifo.extend([tag[2], tag[3]]);
            }
            self.ee_dma_block(ch, data, qwc);
            let c = &mut self.dmac.ch[ch];
            c.madr = data.wrapping_add(qwc * 16);
            c.qwc = 0;
            total += qwc + 1;
            if last || total > MAX_QWORDS { break; }
        }
    }
}

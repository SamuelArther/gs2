//! The IOP's hardware registers: everything between its RAM and its BIOS that isn't the SIF.
//!
//! | Address | What it is | In GS2 |
//! | --- | --- | --- |
//! | 0x1F80_1070 | I_STAT, I_MASK, I_CTRL: the interrupt controller | Done |
//! | 0x1F80_1080 | DMA channels 0-6 (the PS1's ones) + DPCR/DICR | Registers; OTC really works |
//! | 0x1F80_1100 | Timers 0-2 (16-bit, the PS1's) | Done (gates not yet) |
//! | 0x1F80_1480 | Timers 3-5 (32-bit, new on the PS2) | Done (gates not yet) |
//! | 0x1F80_1500 | DMA channels 7-12 + DPCR2/DICR2/DMACEN/DMACINTEN | Registers (SIF0/SIF1: see `sif.rs`) |
//! | 0x1F40_2000 | CDVD: the disc drive and its "mechacon" | Done (see `cdvd.rs`) |
//! | 0x1F90_0000 | SPU2: sound | Registers, memory, DMA, interrupts, voices (see `spu2.rs`) |
//! | 0x1F80_8200 | SIO2: controllers and memory cards | Nothing plugged in (see `sio2.rs`) |
//! | 0x1F80_1600 | USB | Stub |
//! | everything else | memory/bus setup, DEV9, ... | Stub |
//!
//! "Stub" means: it remembers what was written and hands it back when read, and says so in
//! the log (a few times per address, not forever).
//!
//! The numbers come from public documentation: psx-spx for the parts the PS2's IOP shares with
//! the PS1, and ps2tek for the PS2's additions.

use super::cdvd::Cdvd;
use super::sio2::Sio2;
use super::spu2::Spu2;
use std::collections::HashMap;

/// IOP clocks per TV scanline (NTSC: 36.864 MHz / 15734 Hz).
pub const CLOCKS_PER_LINE: u32 = 2343;
/// Scanlines per NTSC field, and the line vertical blanking starts on.
pub const LINES_PER_FIELD: u32 = 262;
pub const VBLANK_LINE: u32 = 240;

/// How many times one address gets logged before GS2 stops mentioning it,
/// and how many log lines there can be in total.
const LOG_PER_ADDRESS: u32 = 3;
const LOG_TOTAL: u32 = 400;

/// Interrupt numbers (bits in I_STAT / I_MASK)
pub const IRQ_VBLANK_START: u32 = 0;
pub const IRQ_CDVD: u32 = 2;
pub const IRQ_DMA: u32 = 3;
pub const IRQ_SPU2: u32 = 9;
pub const IRQ_VBLANK_END: u32 = 11;
pub const IRQ_SIO2: u32 = 17;
/// Timers 0-5 interrupt on these bits.
const IRQ_TIMER: [u32; 6] = [4, 5, 6, 14, 15, 16];

/// CHCR bit 24: the channel is running.
pub const CHCR_START: u32 = 1 << 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Access {
    pub write: bool,
    pub addr: u32,
    pub value: u32,
}

#[derive(Default, Clone, Copy)]
struct Timer {
    count: u32,
    mode: u32,
    target: u32,
    /// leftover clocks that didn't add up to a whole tick yet
    partial: u32,
}

/// The DMA controller's registers. Channel n's MADR/BCR/CHCR/TADR live at
/// 0x1F801080 + 16n for n = 0-6 and at 0x1F801500 + 16(n - 7) for n = 7-12.
#[derive(Default)]
pub struct Dma {
    pub madr: [u32; 13],
    pub bcr: [u32; 13],
    pub chcr: [u32; 13],
    pub tadr: [u32; 13],
    pub dpcr: u32,
    pub dicr: u32,
    pub dpcr2: u32,
    pub dicr2: u32,
    pub dmacen: u32,
    pub dmacinten: u32,
}

pub struct IopIo {
    pub i_stat: u32,
    pub i_mask: u32,
    pub i_ctrl: u32,
    timers: [Timer; 6],
    /// IOP clocks the timers haven't counted yet, and how many can go by before one of them
    /// would reach its target or wrap around (they catch up then, or when they're looked at)
    owed: u64,
    horizon: u64,
    pub dma: Dma,
    /// channels that were just started and haven't been looked at yet (bit n = channel n)
    pub dma_kicked: u32,
    pub sio2: Sio2,
    /// the disc drive
    pub cdvd: Cdvd,
    /// the sound chip
    pub spu2: Spu2,
    /// an SIO2 transfer just finished: the SIO2out DMA channel can collect the answer
    pub sio2_out_ready: bool,

    /// where the TV picture is: clocks into the current line, and the line
    line_clock: u32,
    line: u32,

    stub: HashMap<u32, u32>,
    pub touches: HashMap<u32, u32>,
    log_lines: u32,
    /// print log lines and text (tests turn this off)
    pub verbose: bool,
    pub last: Option<Access>,
    pub last_stub: Option<Access>,

    /// text the IOP's modules printed (see `tty.rs`)
    pub console: String,
}

impl Default for IopIo {
    fn default() -> Self { IopIo::new() }
}

/// A friendly name for IOP registers, for the log.
pub fn reg_name(addr: u32) -> Option<String> {
    let named = match addr {
        0x1F80_1000..=0x1F80_1023 => "memory control (expansion/BIOS/SPU/CD delays)",
        0x1F80_1060 => "RAM_SIZE",
        0x1F80_1070 => "I_STAT",
        0x1F80_1074 => "I_MASK",
        0x1F80_1078 => "I_CTRL",
        0x1F80_10F0 => "DPCR",
        0x1F80_10F4 => "DICR",
        0x1F80_1080..=0x1F80_10EF | 0x1F80_1500..=0x1F80_156F => {
            let ch = dma_channel(addr)?;
            let r = ["MADR", "BCR", "CHCR", "TADR"][((addr >> 2) & 3) as usize];
            return Some(format!("DMA ch{ch} {r}"));
        }
        0x1F80_1100..=0x1F80_112F | 0x1F80_1480..=0x1F80_14AF => {
            let n = timer_number(addr)?;
            let r = ["COUNT", "MODE", "TARGET", "?"][((addr >> 2) & 3) as usize];
            return Some(format!("timer {n} {r}"));
        }
        0x1F80_1400..=0x1F80_142F => "SSBUS setup (PS2 device delays/addresses)",
        0x1F80_1450 => "IOP config (PS1 mode switch)",
        0x1F80_1460..=0x1F80_147F => "DEV9 setup",
        0x1F80_1570 => "DPCR2",
        0x1F80_1574 => "DICR2",
        0x1F80_1578 => "DMACEN",
        0x1F80_157C => "DMACINTEN",
        0x1F80_1600..=0x1F80_16FF => "USB",
        0x1F80_1800..=0x1F80_180F => "PS1 CD-ROM",
        0x1F80_1C00..=0x1F80_1FFF => "PS1 SPU",
        0x1F80_2070 => "POST (boot progress)",
        0x1F80_8200..=0x1F80_82FF => "SIO2 (pads, memory cards)",
        0x1F40_2000..=0x1F40_20FF => "CDVD",
        0x1F90_0000..=0x1F90_FFFF => "SPU2",
        0x1E00_0000..=0x1EFF_FFFF => "expansion area: DVD player ROM (rom1), not there in GS2",
        0x1F00_0000..=0x1F3F_FFFF => "expansion area",
        0x1000_0000..=0x1000_FFFF => "DEV9 (hard drive / network)",
        0xFFFE_0130 => "cache control",
        _ => return None,
    };
    Some(named.to_string())
}

fn dma_channel(addr: u32) -> Option<usize> {
    match addr {
        0x1F80_1080..=0x1F80_10EF => Some(((addr - 0x1F80_1080) >> 4) as usize),
        0x1F80_1500..=0x1F80_155F => Some(7 + ((addr - 0x1F80_1500) >> 4) as usize),
        _ => None,
    }
}

fn timer_number(addr: u32) -> Option<usize> {
    match addr {
        0x1F80_1100..=0x1F80_112F => Some(((addr - 0x1F80_1100) >> 4) as usize),
        0x1F80_1480..=0x1F80_14AF => Some(3 + ((addr - 0x1F80_1480) >> 4) as usize),
        _ => None,
    }
}

/// What happened to the TV picture during `tick` (the EE wants to know too).
#[derive(Default, Debug, PartialEq, Eq)]
pub struct VideoEvents {
    pub vblank_start: bool,
    pub vblank_end: bool,
}

impl IopIo {
    pub fn new() -> IopIo {
        IopIo {
            i_stat: 0,
            i_mask: 0,
            i_ctrl: 0,
            timers: [Timer::default(); 6],
            owed: 0,
            horizon: 0,
            dma: Dma {
                // reset values from ps2tek: every channel priority 7, switched off
                dpcr: 0x0777_7777,
                dpcr2: 0x0777_7777,
                // GS2's guess: channel interrupts allowed until the BIOS says otherwise
                dmacinten: 1,
                ..Dma::default()
            },
            dma_kicked: 0,
            sio2: Sio2::default(),
            cdvd: Cdvd::new(),
            spu2: Spu2::new(),
            sio2_out_ready: false,
            line_clock: 0,
            line: 0,
            stub: HashMap::new(),
            touches: HashMap::new(),
            log_lines: 0,
            verbose: true,
            last: None,
            last_stub: None,
            console: String::new(),
        }
    }

    /// The line into the CPU: an interrupt is raised and unmasked, and I_CTRL lets it through.
    pub fn irq(&self) -> bool { self.i_ctrl & 1 != 0 && self.i_stat & self.i_mask != 0 }

    pub fn raise(&mut self, irq: u32) { self.i_stat |= 1 << irq; }

    fn log(&mut self, what: &str, addr: u32, value: Option<u32>) {
        // the expansion area (where a DVD player ROM would be) is read from end to end by the
        // BIOS looking for ROM files: count all of it as one address
        let key = if (0x1E00_0000..=0x1EFF_FFFF).contains(&addr) { 0x1E00_0000 } else { addr };
        let n = self.touches.entry(key).or_insert(0);
        *n += 1;
        if !self.verbose || *n > LOG_PER_ADDRESS || self.log_lines >= LOG_TOTAL { return; }
        self.log_lines += 1;
        let name = reg_name(addr).map(|n| format!(" ({n})")).unwrap_or_default();
        let val = value.map(|v| format!(" = {v:#010x}")).unwrap_or_default();
        let note = if *n == LOG_PER_ADDRESS { "  [no more logs for this address]" } else { "" };
        println!("[iop io] {what} {addr:#010x}{name}{val}{note}");
        if self.log_lines == LOG_TOTAL { println!("[iop io] (that's {LOG_TOTAL} log lines, going quiet now)"); }
    }

    /// Text from the IOP's modules (see `tty.rs`).
    pub fn print(&mut self, text: &str) {
        for c in text.chars() {
            if c == '\n' {
                if self.verbose { println!("[iop says] {}", self.console.rsplit('\n').next().unwrap_or("")); }
                self.console.push('\n');
            } else if c != '\r' {
                self.console.push(c);
            }
        }
    }

    /// A register's value without any side effects of reading it (for narrow writes).
    fn peek(&self, addr: u32) -> u32 {
        match addr {
            0x1F80_1070 => self.i_stat,
            0x1F80_1074 => self.i_mask,
            0x1F80_1078 => self.i_ctrl,
            _ => self.stub.get(&addr).copied().unwrap_or(0),
        }
    }

    /// Read `size` bytes (1, 2 or 4) from a register.
    pub fn read(&mut self, addr: u32, size: u32) -> u32 {
        // the CDVD's registers are bytes
        if (0x1F40_2000..=0x1F40_20FF).contains(&addr) {
            let v = (0..size).fold(0, |v, i| v | (self.cdvd.read8(addr + i) as u32) << (8 * i));
            self.last = Some(Access { write: false, addr, value: v });
            return v;
        }
        // the SPU2's are 16 bits
        if (0x1F90_0000..=0x1F90_07FF).contains(&addr) {
            let v = match size {
                4 => self.spu2.read16(addr) as u32 | (self.spu2.read16(addr + 2) as u32) << 16,
                2 => self.spu2.read16(addr) as u32,
                _ => (self.spu2.read16(addr & !1) >> (8 * (addr & 1))) as u32 & 0xFF,
            };
            self.last = Some(Access { write: false, addr, value: v });
            return v;
        }
        let word = addr & !3;
        let v = self.read32(word) >> (8 * (addr & 3));
        match size { 1 => v & 0xFF, 2 => v & 0xFFFF, _ => v }
    }

    /// Write `size` bytes (1, 2 or 4) to a register. Narrow writes are merged into the 32-bit
    /// register they belong to.
    pub fn write(&mut self, addr: u32, value: u32, size: u32) {
        if (0x1F40_2000..=0x1F40_20FF).contains(&addr) {
            self.last = Some(Access { write: true, addr, value });
            for i in 0..size { self.cdvd.write8(addr + i, (value >> (8 * i)) as u8); }
            return;
        }
        if (0x1F90_0000..=0x1F90_07FF).contains(&addr) {
            self.last = Some(Access { write: true, addr, value });
            match size {
                4 => {
                    self.spu2.write16(addr, value as u16);
                    self.spu2.write16(addr + 2, (value >> 16) as u16);
                }
                _ => self.spu2.write16(addr & !1, value as u16),
            }
            return;
        }
        if size == 4 { return self.write32(addr, value); }
        let word = addr & !3;
        let shift = 8 * (addr & 3);
        let mask = if size == 1 { 0xFF } else { 0xFFFF } << shift;
        // timers and DMA registers: a 16-bit write is the whole register for our purposes
        if dma_channel(word).is_some() || timer_number(word).is_some() {
            let old = if timer_number(word).is_some() { 0 } else { self.dma_peek(word) };
            return self.write32(word, (old & !mask) | ((value << shift) & mask));
        }
        let old = self.peek(word);
        self.write32(word, (old & !mask) | ((value << shift) & mask));
    }

    fn dma_peek(&self, addr: u32) -> u32 {
        let ch = dma_channel(addr).unwrap();
        match addr & 0xF {
            0x0 => self.dma.madr[ch],
            0x4 => self.dma.bcr[ch],
            0x8 => self.dma.chcr[ch],
            _ => self.dma.tadr[ch],
        }
    }

    pub fn read32(&mut self, addr: u32) -> u32 {
        let value = match addr {
            0x1F80_1070 => self.i_stat,
            0x1F80_1074 => self.i_mask,
            // reading I_CTRL hands back its value and switches interrupts off (ps2tek)
            0x1F80_1078 => std::mem::take(&mut self.i_ctrl),
            0x1F80_1080..=0x1F80_10EF | 0x1F80_1500..=0x1F80_155F => self.dma_peek(addr),
            0x1F80_10F0 => self.dma.dpcr,
            0x1F80_10F4 => self.dma.dicr,
            0x1F80_1570 => self.dma.dpcr2,
            0x1F80_1574 => self.dma.dicr2,
            0x1F80_1578 => self.dma.dmacen,
            0x1F80_157C => self.dma.dmacinten,
            0x1F80_1100..=0x1F80_112F | 0x1F80_1480..=0x1F80_14AF => self.timer_read(addr),
            a if Sio2::owns(a) => self.sio2.read(a),
            _ => {
                let v = self.stub.get(&addr).copied().unwrap_or(0);
                self.log("read  stub", addr, Some(v));
                self.last_stub = Some(Access { write: false, addr, value: v });
                v
            }
        };
        self.last = Some(Access { write: false, addr, value });
        value
    }

    pub fn write32(&mut self, addr: u32, value: u32) {
        self.last = Some(Access { write: true, addr, value });
        match addr {
            // I_STAT: writing 0 to a bit clears it, 1 leaves it alone
            0x1F80_1070 => self.i_stat &= value,
            0x1F80_1074 => self.i_mask = value & 0x03FF_FFFF,
            0x1F80_1078 => self.i_ctrl = value & 1,
            0x1F80_1080..=0x1F80_10EF | 0x1F80_1500..=0x1F80_155F => {
                let ch = dma_channel(addr).unwrap();
                match addr & 0xF {
                    0x0 => self.dma.madr[ch] = value & 0x00FF_FFFF,
                    0x4 => self.dma.bcr[ch] = value,
                    0x8 => {
                        let was = self.dma.chcr[ch];
                        self.dma.chcr[ch] = value;
                        if value & CHCR_START != 0 && was & CHCR_START == 0 { self.dma_kicked |= 1 << ch; }
                    }
                    _ => self.dma.tadr[ch] = value & 0x00FF_FFFF,
                }
            }
            0x1F80_10F0 => self.dma.dpcr = value,
            0x1F80_10F4 => {
                // bits 0-6 and 15-23 are settings; writing 1 to a flag (bits 24-30) clears it
                let d = &mut self.dma.dicr;
                *d = (*d & 0x7F00_0000 & !value) | (value & 0x00FF_807F);
                self.update_dma_irq();
            }
            0x1F80_1570 => self.dma.dpcr2 = value,
            0x1F80_1574 => {
                // tag interrupt enables (only channels 4, 9, 10 have them), channel 7-12
                // interrupt masks; writing 1 to a flag (bits 24-29) clears it
                let d = &mut self.dma.dicr2;
                *d = (*d & 0x3F00_0000 & !value) | (value & 0x003F_0610);
                self.update_dma_irq();
            }
            0x1F80_1578 => self.dma.dmacen = value,
            0x1F80_157C => self.dma.dmacinten = value,
            0x1F80_1100..=0x1F80_112F | 0x1F80_1480..=0x1F80_14AF => self.timer_write(addr, value),
            a if Sio2::owns(a) => {
                self.sio2.write(a, value);
                if std::mem::take(&mut self.sio2.finished) {
                    self.raise(IRQ_SIO2);
                    self.sio2_out_ready = true;
                }
            }
            _ => {
                self.log("write stub", addr, Some(value));
                self.last_stub = Some(Access { write: true, addr, value });
                self.stub.insert(addr, value);
            }
        }
    }

    // ---- DMA -------------------------------------------------------------------------------

    /// A channel for a device GS2 doesn't have yet was started: it finishes without moving
    /// anything. Say so in the log.
    pub fn note_dropped_dma(&mut self, ch: usize) {
        const NAMES: [&str; 13] = ["MDEC in", "MDEC out", "SIF2", "CDVD", "SPU2 core 0", "PIO", "OTC", "SPU2 core 1", "DEV9", "SIF0", "SIF1", "SIO2 in", "SIO2 out"];
        let (m, b, c) = (self.dma.madr[ch], self.dma.bcr[ch], self.dma.chcr[ch]);
        let addr = if ch < 7 { 0x1F80_1088 + 16 * ch as u32 } else { 0x1F80_1508 + 16 * (ch as u32 - 7) };
        self.log(&format!("DMA ch{ch} ({}) MADR={m:#x} BCR={b:#x} isn't emulated, finished it at once:", NAMES[ch]), addr, Some(c));
    }

    /// Is channel `ch` switched on in DPCR/DPCR2 and is the DMA controller on at all?
    pub fn dma_allowed(&self, ch: usize) -> bool {
        let enabled = if ch < 7 { self.dma.dpcr >> (4 * ch + 3) } else { self.dma.dpcr2 >> (4 * (ch - 7) + 3) };
        enabled & 1 != 0 && self.dma.dmacen & 1 != 0
    }

    /// A channel finished its transfer: it stops, and raises its interrupt flag if allowed to.
    pub fn dma_done(&mut self, ch: usize) {
        self.dma.chcr[ch] &= !CHCR_START;
        self.dma_flag(ch);
    }

    /// Raise channel `ch`'s interrupt flag (if its mask bit lets it).
    pub fn dma_flag(&mut self, ch: usize) {
        if ch < 7 {
            if self.dma.dicr & (1 << (16 + ch)) != 0 { self.dma.dicr |= 1 << (24 + ch); }
        } else if self.dma.dicr2 & (1 << (16 + ch - 7)) != 0 {
            self.dma.dicr2 |= 1 << (24 + ch - 7);
        }
        self.update_dma_irq();
    }

    /// Does channel `ch` want an interrupt for tags marked "interrupt" (DICR2 bits 0-12)?
    pub fn dma_tag_irq_enabled(&self, ch: usize) -> bool { self.dma.dicr2 & (1 << ch) != 0 }

    /// DICR bit 31, the master flag: on when there's a bus error, or when the master enable is
    /// on and any channel's flag is up. Going from off to on raises IRQ 3.
    fn update_dma_irq(&mut self) {
        let d = self.dma.dicr;
        let any = (d >> 24) & 0x7F != 0 || (self.dma.dicr2 >> 24) & 0x3F != 0;
        let master = d & (1 << 15) != 0 || (d & (1 << 23) != 0 && any);
        let was = d & (1 << 31) != 0;
        self.dma.dicr = if master { d | 1 << 31 } else { d & !(1 << 31) };
        let irqs_allowed = self.dma.dmacinten & 1 != 0 && self.dma.dmacinten & 2 == 0;
        if master && !was && irqs_allowed { self.raise(IRQ_DMA); }
    }

    // ---- timers ----------------------------------------------------------------------------
    //
    // Mode register bits (ps2tek, psx-spx):
    //   3 = go back to 0 when the count hits the target, 4 = interrupt at the target,
    //   5 = interrupt when the count wraps around, 6 = keep interrupting (else only once),
    //   7 = toggle bit 10 instead of clearing it, 8 = count something else (see `clock_divider`),
    //   9 = timer 2's divide-by-8, 10 = "an interrupt may happen" (read-only),
    //   11 = reached the target, 12 = wrapped around (both read-only, cleared by reading),
    //   13-14 = timers 4 and 5's divider (1, 8, 16, 256).
    // Writing the mode sets the count back to 0 and turns bit 10 on.

    fn timer_read(&mut self, addr: u32) -> u32 {
        self.timers_catch_up();
        let n = timer_number(addr).unwrap();
        let t = &mut self.timers[n];
        match addr & 0xF {
            0x0 => t.count,
            0x4 => {
                let m = t.mode;
                t.mode &= !(3 << 11);
                m
            }
            0x8 => t.target,
            _ => 0,
        }
    }

    fn timer_write(&mut self, addr: u32, value: u32) {
        self.timers_catch_up();
        let n = timer_number(addr).unwrap();
        let wide = n >= 3;
        let t = &mut self.timers[n];
        let mask = if wide { 0xFFFF_FFFF } else { 0xFFFF };
        match addr & 0xF {
            0x0 => t.count = value & mask,
            0x4 => {
                t.mode = (value & 0x63FF) | (1 << 10);
                t.count = 0;
                t.partial = 0;
            }
            0x8 => {
                t.target = value & mask;
                // without the toggle bit, writing the target re-arms the interrupt
                if t.mode & (1 << 7) == 0 { t.mode |= 1 << 10; }
            }
            _ => {}
        }
        self.horizon = self.timers_next_event();
    }

    /// Count the clocks the timers are owed.
    fn timers_catch_up(&mut self) {
        if self.owed == 0 { return; }
        let clocks = std::mem::take(&mut self.owed);
        self.timers_advance(clocks);
        self.horizon = self.timers_next_event();
    }

    /// How many clocks until the first time a timer reaches its target or wraps around (the
    /// only counts that do anything besides adding 1).
    fn timers_next_event(&self) -> u64 {
        let mut h = 1 << 20;
        for (n, t) in self.timers.iter().enumerate() {
            let (num, den) = IopIo::clock_divider(n, t.mode);
            let max: u64 = if n >= 3 { 0xFFFF_FFFF } else { 0xFFFF };
            let (count, target) = (t.count as u64, t.target as u64);
            // the count that does something is the d-th one from now
            let wrap = max - count + 1;
            let d = if target > count { (target - count).min(wrap) } else { wrap };
            let need = d * den as u64 - t.partial as u64;
            h = h.min(need.div_ceil(num as u64));
        }
        h
    }

    /// Let `clocks` clocks go by for the timers: from one target or wrap to the next, the
    /// counts in between just add up, and the one that lands on it is counted as usual.
    fn timers_advance(&mut self, mut clocks: u64) {
        while clocks > 0 {
            let step = clocks.min(self.timers_next_event());
            for n in 0..6 {
                let (num, den) = IopIo::clock_divider(n, self.timers[n].mode);
                let t = &mut self.timers[n];
                let p = t.partial as u64 + step * num as u64;
                let ticks = p / den as u64;
                t.partial = (p % den as u64) as u32;
                if ticks > 0 {
                    // (none of these reach the target or wrap: `step` stops at the first that would)
                    t.count += (ticks - 1) as u32;
                    self.timer_count(n);
                }
            }
            clocks -= step;
        }
    }

    /// How many IOP clocks one count of timer `n` takes, as (numerator, denominator):
    /// the timer counts `num` for every `den` clocks.
    fn clock_divider(n: usize, mode: u32) -> (u32, u32) {
        let other = mode & (1 << 8) != 0;
        match n {
            // the pixel clock, 13.5 MHz: 13.5 / 36.864 = 1125 / 3072
            0 if other => (1125, 3072),
            1 | 3 if other => (1, CLOCKS_PER_LINE),
            2 if mode & (1 << 9) != 0 => (1, 8),
            4 | 5 => (1, [1, 8, 16, 256][((mode >> 13) & 3) as usize]),
            _ => (1, 1),
        }
    }

    /// Let `clocks` IOP clock cycles pass: timers count, the TV picture moves along.
    pub fn tick(&mut self, clocks: u32) -> VideoEvents {
        // the timers catch up only when one of them would do more than add 1 (or is looked
        // at): exactly the same counts, flags and interrupts, on the same clock
        self.owed += clocks as u64;
        if self.owed >= self.horizon { self.timers_catch_up(); }

        self.cdvd.tick(clocks as u64);
        if std::mem::take(&mut self.cdvd.irq) { self.raise(IRQ_CDVD); }
        self.spu2.tick(clocks);
        if std::mem::take(&mut self.spu2.irq) { self.raise(IRQ_SPU2); }
        if !self.spu2.dma_done.is_empty() {
            for (ch, madr) in std::mem::take(&mut self.spu2.dma_done) {
                self.dma.madr[ch] = madr;
                self.dma.bcr[ch] &= 0xFFFF;
                self.dma_done(ch);
            }
        }

        let mut ev = VideoEvents::default();
        self.line_clock += clocks;
        while self.line_clock >= CLOCKS_PER_LINE {
            self.line_clock -= CLOCKS_PER_LINE;
            self.line += 1;
            if self.line == VBLANK_LINE {
                self.raise(IRQ_VBLANK_START);
                ev.vblank_start = true;
            }
            if self.line == LINES_PER_FIELD {
                self.line = 0;
                self.raise(IRQ_VBLANK_END);
                ev.vblank_end = true;
            }
        }
        ev
    }

    fn timer_count(&mut self, n: usize) {
        let wide = n >= 3;
        let t = &mut self.timers[n];
        let max = if wide { 0xFFFF_FFFF } else { 0xFFFF };
        let mut fire = false;
        if t.count == max {
            t.count = 0;
            t.mode |= 1 << 12;
            fire |= t.mode & (1 << 5) != 0;
        } else {
            t.count += 1;
        }
        if t.count == t.target {
            t.mode |= 1 << 11;
            fire |= t.mode & (1 << 4) != 0;
            if t.mode & (1 << 3) != 0 { t.count = 0; }
        }
        if fire && t.mode & (1 << 10) != 0 {
            if t.mode & (1 << 6) == 0 {
                t.mode &= !(1 << 10); // one-shot: no more until re-armed
            } else if t.mode & (1 << 7) != 0 {
                t.mode ^= 1 << 10;
            }
            self.raise(IRQ_TIMER[n]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn io() -> IopIo { let mut io = IopIo::new(); io.verbose = false; io }

    #[test]
    fn interrupts_need_stat_mask_and_ctrl() {
        let mut io = io();
        io.raise(3);
        io.write32(0x1F80_1074, 1 << 3);
        assert!(!io.irq(), "I_CTRL is off");
        io.write32(0x1F80_1078, 1);
        assert!(io.irq());
        // reading I_CTRL turns interrupts off (the kernel's "disable interrupts, remember if
        // they were on" in one go)
        assert_eq!(io.read32(0x1F80_1078), 1);
        assert!(!io.irq());
        assert_eq!(io.read32(0x1F80_1078), 0);
        io.write32(0x1F80_1078, 1);
        // writing 0 to an I_STAT bit acknowledges it
        io.write32(0x1F80_1070, !(1 << 3));
        assert!(!io.irq());
    }

    #[test]
    fn timer_hits_target_resets_and_interrupts() {
        let mut io = io();
        // timer 5 (32-bit): divide by 8, go back to 0 at the target, interrupt there, repeat
        io.write32(0x1F80_14A8, 10);
        io.write32(0x1F80_14A4, (1 << 13) | (1 << 3) | (1 << 4) | (1 << 6));
        io.tick(8 * 9);
        assert_eq!(io.read32(0x1F80_14A0), 9);
        assert_eq!(io.i_stat, 0);
        io.tick(8);
        assert_eq!(io.read32(0x1F80_14A0), 0);
        assert_ne!(io.i_stat & (1 << 16), 0);
        let mode = io.read32(0x1F80_14A4);
        assert_ne!(mode & (1 << 11), 0, "reached-target flag");
        assert_eq!(io.read32(0x1F80_14A4) & (1 << 11), 0, "reading the mode cleared it");
    }

    #[test]
    fn sixteen_bit_timer_wraps_and_one_shot_stays_quiet() {
        let mut io = io();
        // timer 2, overflow interrupt, one-shot
        io.write32(0x1F80_1128, 0xFFFF_FFFF);
        io.write32(0x1F80_1124, 1 << 5);
        io.tick(0x1_0000);
        assert_eq!(io.read32(0x1F80_1120), 0);
        assert_ne!(io.i_stat & (1 << 6), 0);
        io.i_stat = 0;
        io.tick(0x1_0000);
        assert_eq!(io.i_stat, 0, "one-shot: bit 10 went off after the first interrupt");
    }

    /// The timers as they were counted before they caught up lazily: every clock, one by one.
    fn tick_timers_every_clock(io: &mut IopIo) {
        for n in 0..6 {
            let (num, den) = IopIo::clock_divider(n, io.timers[n].mode);
            io.timers[n].partial += num;
            while io.timers[n].partial >= den {
                io.timers[n].partial -= den;
                io.timer_count(n);
            }
        }
    }

    /// Catching up lazily gives the same counts, flags and interrupts on the same clock as
    /// counting every clock, whatever the timers are set to, with the program writing and
    /// reading them as they go.
    #[test]
    fn lazy_timers_match_counting_every_clock() {
        let (mut eager, mut lazy) = (io(), io());
        let mut rng = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || { rng ^= rng << 13; rng ^= rng >> 7; rng ^= rng << 17; rng };
        let base = |n: u32| if n < 3 { 0x1F80_1100 + n * 0x10 } else { 0x1F80_1480 + (n - 3) * 0x10 };
        for clock in 0..600_000u32 {
            if clock % 3_000 == 0 {
                let n = (next() % 6) as u32;
                let target = [2, 50, 700, 0xFFFF, 0, 0x1_0005][(next() % 6) as usize];
                let count = [0, 1, 0xFFF0, 690][(next() % 4) as usize];
                // a random clock source, divider, and interrupt/reset/repeat/toggle setting
                let mode = (next() as u32) & 0x63F8;
                for io in [&mut eager, &mut lazy] {
                    io.write32(base(n) + 8, target);
                    io.write32(base(n) + 4, mode);
                    io.write32(base(n), count);
                }
            }
            tick_timers_every_clock(&mut eager);
            lazy.tick(1);
            // (tick also moves the TV picture along: only the timers' interrupts are compared)
            let timers = IRQ_TIMER.iter().fold(0, |m, i| m | 1 << i);
            assert_eq!(eager.i_stat & timers, lazy.i_stat & timers, "I_STAT on clock {clock}");
            if clock % 1_111 == 0 {
                for n in 0..6 {
                    for r in [0, 4, 8] {
                        assert_eq!(eager.read32(base(n) + r), lazy.read32(base(n) + r), "timer {n} +{r} on clock {clock}");
                    }
                }
                eager.i_stat = 0;
                lazy.i_stat = 0;
            }
        }
    }

    #[test]
    fn dma_flags_raise_irq3_through_the_master_flag() {
        let mut io = io();
        io.write32(0x1F80_1574, 1 << (16 + 2)); // channel 9's interrupt mask
        io.write32(0x1F80_10F4, 1 << 23); // master enable
        io.dma.chcr[9] = CHCR_START;
        io.dma_done(9);
        assert_eq!(io.dma.chcr[9] & CHCR_START, 0);
        assert_ne!(io.dma.dicr2 & (1 << 26), 0);
        assert_ne!(io.dma.dicr & (1 << 31), 0);
        assert_ne!(io.i_stat & (1 << IRQ_DMA), 0);
        // writing 1 to the flag clears it, and the master flag with it
        io.write32(0x1F80_1574, (1 << 26) | (1 << 18));
        assert_eq!(io.dma.dicr2 & (1 << 26), 0);
        assert_eq!(io.dma.dicr & (1 << 31), 0);
    }

    #[test]
    fn vblank_comes_once_a_field() {
        let mut io = io();
        let mut starts = 0;
        let mut ends = 0;
        for _ in 0..(CLOCKS_PER_LINE * LINES_PER_FIELD * 2).div_ceil(100) {
            let ev = io.tick(100);
            starts += ev.vblank_start as u32;
            ends += ev.vblank_end as u32;
        }
        assert_eq!((starts, ends), (2, 2));
        assert_ne!(io.i_stat & 1, 0);
        assert_ne!(io.i_stat & (1 << 11), 0);
    }
}

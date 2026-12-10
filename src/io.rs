//! EE hardware registers (0x1000_0000 to 0x1000_FFFF), plus every address nothing is wired to.
//! (The GS's privileged registers at 0x1200_0000 are in `gs/mod.rs`.)
//!
//! Only a few registers really *do* something here: the interrupt controller (INTC), the
//! timers, the RDRAM setup registers (MCH) and
//! the BIOS's debug text output. Everything else is a "stub": it remembers what was written
//! and hands it back when read, and says so in the log (a few times per address, not forever).

use std::collections::HashMap;

/// Bus clocks per TV scanline (NTSC). The EE bus runs at 147.456 MHz and an NTSC line is
/// 1/15734 of a second, so a line is about 9372 bus clocks. Used by the timers' "HBLANK" mode.
const BUS_CLOCKS_PER_LINE: u32 = 9372;

/// How many times one address gets logged before GS2 stops mentioning it,
/// and how many log lines there can be in total.
const LOG_PER_ADDRESS: u32 = 3;
const LOG_TOTAL: u32 = 400;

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
    comp: u32,
    hold: u32,
    /// leftover bus clocks that didn't add up to a whole tick yet
    partial: u32,
}

pub struct Io {
    /// remembered values for stub registers
    stub: HashMap<u32, u32>,
    /// how many times each stub/unmapped address was touched
    pub touches: HashMap<u32, u32>,
    log_lines: u32,
    /// print log lines (tests turn this off)
    pub verbose: bool,
    /// the last register access of any kind
    pub last: Option<Access>,
    /// the last access to a register GS2 doesn't really emulate yet
    pub last_stub: Option<Access>,

    pub intc_stat: u32,
    pub intc_mask: u32,
    timers: [Timer; 4],
    /// EE cycles that haven't been turned into bus clocks yet (the bus is half the EE's speed)
    ee_cycles: u64,
    /// EE cycles that have passed but haven't been given to the timers yet, and how many can
    /// pass before one of them does something (reaches its target or wraps): until then
    /// nothing but their counts changes, and those are brought up to date when read (see
    /// `tick1`)
    owed: u64,
    horizon: u64,

    mch_ricm: u32,
    mch_drd: u32,
    /// which RDRAM chip the BIOS is about to give an ID to (see `mch_read`)
    rdram_next_id: u32,

    /// text the BIOS printed through its debug output
    pub console: String,
}

/// A friendly name for registers GS2 knows about, for the log.
pub fn reg_name(addr: u32) -> Option<String> {
    let t = |n: u32, r: &str| Some(format!("T{n}_{r}"));
    let named = match addr {
        0x1000_0000..=0x1000_1FFF => {
            let n = (addr - 0x1000_0000) >> 11;
            return match addr & 0x7FF {
                0x00 => t(n, "COUNT"),
                0x10 => t(n, "MODE"),
                0x20 => t(n, "COMP"),
                0x30 => t(n, "HOLD"),
                _ => None,
            };
        }
        0x1000_2000..=0x1000_2FFF => "IPU",
        0x1000_3000..=0x1000_37FF => "GIF",
        0x1000_3800..=0x1000_3FFF => "VIF",
        0x1000_4000..=0x1000_7FFF => "FIFO",
        0x1000_8000..=0x1000_DFFF => return Some(format!("DMA ch{}", dma_channel(addr).unwrap_or(99))),
        0x1000_E000 => "D_CTRL",
        0x1000_E010 => "D_STAT",
        0x1000_E020 => "D_PCR",
        0x1000_E030 => "D_SQWC",
        0x1000_E040 => "D_RBSR",
        0x1000_E050 => "D_RBOR",
        0x1000_E060 => "D_STADR",
        0x1000_F000 => "INTC_STAT",
        0x1000_F010 => "INTC_MASK",
        0x1000_F180 => "SIO_TXFIFO, the BIOS's text output",
        0x1000_F100..=0x1000_F1FF => "SIO",
        0x1000_F200 => "SBUS_MSCOM",
        0x1000_F210 => "SBUS_SMCOM",
        0x1000_F220 => "SBUS_MSFLG",
        0x1000_F230 => "SBUS_SMFLG",
        0x1000_F240 => "SBUS_CTRL",
        0x1000_F260 => "SBUS_BD6",
        0x1000_F400..=0x1000_F42F => "MCH",
        0x1000_F430 => "MCH_RICM",
        0x1000_F440 => "MCH_DRD",
        0x1000_F520 => "D_ENABLER",
        0x1000_F590 => "D_ENABLEW",
        0x1200_1000 => "GS_CSR",
        0x1200_0000..=0x1200_1FFF => "GS",
        0x1F80_0000..=0x1F80_FFFF => "IOP I/O",
        _ => return None,
    };
    Some(named.to_string())
}

/// Which DMA channel a register in 0x1000_8000..0x1000_DFFF belongs to.
fn dma_channel(addr: u32) -> Option<usize> {
    Some(match addr & 0xFFFF_FC00 {
        0x1000_8000 => 0, // VIF0
        0x1000_9000 => 1, // VIF1
        0x1000_A000 => 2, // GIF
        0x1000_B000 => 3, // IPU out
        0x1000_B400 => 4, // IPU in
        0x1000_C000 => 5, // SIF0 (IOP -> EE)
        0x1000_C400 => 6, // SIF1 (EE -> IOP)
        0x1000_C800 => 7, // SIF2
        0x1000_D000 => 8, // scratchpad out
        0x1000_D400 => 9, // scratchpad in
        _ => return None,
    })
}

impl Default for Io {
    fn default() -> Self { Io::new() }
}

impl Io {
    /// Everything about it, as (name, value) pairs, for `jit::lockstep` to compare.
    pub fn state(&self, o: &mut Vec<(&'static str, u128)>) {
        for (n, v) in [("intc_stat", self.intc_stat), ("intc_mask", self.intc_mask), ("mch_ricm", self.mch_ricm),
            ("mch_drd", self.mch_drd), ("rdram_next_id", self.rdram_next_id)] { o.push((n, v as u128)); }
        for (n, v) in [("io ee_cycles", self.ee_cycles), ("io owed", self.owed), ("io horizon", self.horizon)] { o.push((n, v as u128)); }
        for t in &self.timers {
            o.push(("timer", (t.count as u128) << 96 | (t.mode as u128) << 64 | (t.comp as u128) << 32 | t.hold as u128));
            o.push(("timer partial", t.partial as u128));
        }
    }

    pub fn new() -> Io {
        Io {
            stub: HashMap::new(),
            touches: HashMap::new(),
            log_lines: 0,
            verbose: true,
            last: None,
            last_stub: None,
            intc_stat: 0,
            intc_mask: 0,
            timers: [Timer::default(); 4],
            ee_cycles: 0,
            owed: 0,
            horizon: 0,
            mch_ricm: 0,
            mch_drd: 0,
            rdram_next_id: 0,
            console: String::new(),
        }
    }

    /// Interrupt line 0 into the CPU: "the interrupt controller wants attention".
    pub fn int0(&self) -> bool { self.intc_stat & self.intc_mask != 0 }

    fn log(&mut self, what: &str, addr: u32, value: Option<u32>) {
        let n = self.touches.entry(addr).or_insert(0);
        *n += 1;
        if !self.verbose || *n > LOG_PER_ADDRESS || self.log_lines >= LOG_TOTAL { return; }
        self.log_lines += 1;
        let name = reg_name(addr).map(|n| format!(" ({n})")).unwrap_or_default();
        let val = value.map(|v| format!(" = {v:#010x}")).unwrap_or_default();
        let note = if *n == LOG_PER_ADDRESS { "  [no more logs for this address]" } else { "" };
        println!("[io] {what} {addr:#010x}{name}{val}{note}");
        if self.log_lines == LOG_TOTAL { println!("[io] (that's {LOG_TOTAL} log lines, going quiet now)"); }
    }

    pub fn note_rom_write(&mut self, addr: u32, value: u32) {
        self.log("write to the BIOS ROM (ignored)", addr, Some(value));
    }

    pub fn read32(&mut self, addr: u32) -> u32 {
        let value = match addr {
            0x1000_0000..=0x1000_1FFF => self.timer_read(addr),
            0x1000_F000 => self.intc_stat,
            0x1000_F010 => self.intc_mask,
            0x1000_F440 => self.mch_read(),
            0x1000_F430 => self.mch_ricm,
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
            0x1000_0000..=0x1000_1FFF => self.timer_write(addr, value),
            // INTC_STAT: writing 1 clears that bit. INTC_MASK: writing 1 flips that bit.
            0x1000_F000 => self.intc_stat &= !value,
            0x1000_F010 => self.intc_mask = (self.intc_mask ^ value) & 0x7FFF,
            // The BIOS's debug text output: one character at a time
            0x1000_F180 => self.putchar(value as u8),
            // another RAM setup register: bit 31 means "go", and the BIOS waits for it to go
            // back to 0. Whatever it starts is done instantly in GS2.
            0x1000_F410 => { self.stub.insert(addr, value & !0x8000_0000); }
            0x1000_F430 => self.mch_write(value),
            0x1000_F440 => self.mch_drd = value,
            _ => {
                self.log("write stub", addr, Some(value));
                self.last_stub = Some(Access { write: true, addr, value });
                self.stub.insert(addr, value);
            }
        }
    }

    /// An 8- or 16-bit write. Most registers are 32-bit, so this merges the new bytes into the
    /// 32-bit register they belong to (the debug text output is the one that's really 8-bit).
    pub fn write_narrow(&mut self, addr: u32, value: u32, bytes: u32) {
        if addr == 0x1000_F180 {
            self.last = Some(Access { write: true, addr, value });
            return self.putchar(value as u8);
        }
        let word = addr & !3;
        let shift = 8 * (addr & 3);
        let mask = if bytes == 1 { 0xFF } else { 0xFFFF } << shift;
        let old = self.stub.get(&word).copied().unwrap_or(0);
        self.write32(word, (old & !mask) | ((value << shift) & mask));
    }

    fn putchar(&mut self, c: u8) {
        if c == b'\n' {
            if self.verbose { println!("[ee says] {}", self.console.rsplit('\n').next().unwrap_or("")); }
            self.console.push('\n');
        } else if c != b'\r' {
            self.console.push(c as char);
        }
    }

    // ---- timers ----------------------------------------------------------------------------

    fn timer_read(&mut self, addr: u32) -> u32 {
        self.catch_up();
        let t = &self.timers[((addr - 0x1000_0000) >> 11) as usize];
        match addr & 0x7FF {
            0x00 => t.count,
            0x10 => t.mode,
            0x20 => t.comp,
            0x30 => t.hold,
            _ => 0,
        }
    }

    fn timer_write(&mut self, addr: u32, value: u32) {
        self.catch_up();
        let t = &mut self.timers[((addr - 0x1000_0000) >> 11) as usize];
        match addr & 0x7FF {
            0x00 => t.count = value & 0xFFFF,
            // bits 10 and 11 are "it happened" flags: writing 1 clears them
            0x10 => t.mode = (value & 0x3FF) | (t.mode & 0xC00 & !value),
            0x20 => t.comp = value & 0xFFFF,
            0x30 => t.hold = value & 0xFFFF,
            _ => {}
        }
        self.horizon = self.next_event();
    }

    /// One EE clock cycle. The same as `tick(1)`, only the timers are left alone until they
    /// would do something (or are read or written): a speed trick that changes nothing.
    #[inline]
    pub fn tick1(&mut self) {
        self.owed += 1;
        if self.owed >= self.horizon { self.catch_up(); }
    }

    /// How many more EE cycles until the timers do something (`tick1` catches up on the cycle
    /// that makes this 0).
    pub fn cycles_to_event(&self) -> u64 { self.horizon.saturating_sub(self.owed).max(1) }

    /// Give the timers the cycles they're owed.
    fn catch_up(&mut self) {
        if self.owed == 0 { return; }
        let n = std::mem::take(&mut self.owed);
        self.advance(n);
        self.horizon = self.next_event();
    }

    /// How many EE cycles from the last catch-up until a timer next reaches its target or
    /// wraps (or at most 2^20, so the debt stays small).
    fn next_event(&self) -> u64 {
        let mut h = 1 << 20;
        for t in &self.timers {
            if t.mode & 0x80 == 0 { continue; }
            let per = [1, 16, 256, BUS_CLOCKS_PER_LINE][(t.mode & 3) as usize] as u64;
            let (count, comp) = (t.count as u64, t.comp as u64);
            // counts to go: to the target if it's ahead, else to the wrap (which comes first)
            let k = if comp > count { (comp - count).min(0x1_0000 - count) } else { 0x1_0000 - count };
            // the bus clock that makes the k-th count, and the EE cycle that brings it
            let bus = (per * k).saturating_sub(t.partial as u64).max(1);
            h = h.min(2 * bus - self.ee_cycles);
        }
        h
    }

    /// Let time pass: `cycles` EE clock cycles.
    pub fn tick(&mut self, cycles: u64) {
        let owed = std::mem::take(&mut self.owed);
        self.advance(owed + cycles);
        self.horizon = self.next_event();
    }

    fn advance(&mut self, cycles: u64) {
        self.ee_cycles += cycles;
        let bus = (self.ee_cycles / 2) as u32;
        self.ee_cycles %= 2;
        if bus == 0 { return; }
        for n in 0..4 {
            let t = &mut self.timers[n];
            // bit 7 = the timer is switched on
            if t.mode & 0x80 == 0 { continue; }
            // bits 0-1 = how fast it counts: every bus clock, every 16, every 256, or once a line
            let per_tick = [1, 16, 256, BUS_CLOCKS_PER_LINE][(t.mode & 3) as usize];
            t.partial += bus;
            // (most bus clocks don't finish a tick: no dividing for those)
            if t.partial < per_tick { continue; }
            let ticks = if per_tick == 1 { t.partial } else { t.partial / per_tick };
            t.partial -= ticks * per_tick;
            for _ in 0..ticks.min(0x1_0000) {
                t.count += 1;
                if t.count == t.comp {
                    if t.mode & 0x100 != 0 && t.mode & 0x400 == 0 { self.intc_stat |= 1 << (9 + n); }
                    t.mode |= 0x400;
                    // bit 6 = go back to 0 when the count reaches the target
                    if t.mode & 0x40 != 0 { t.count = 0; }
                }
                if t.count > 0xFFFF {
                    t.count = 0;
                    if t.mode & 0x200 != 0 && t.mode & 0x800 == 0 { self.intc_stat |= 1 << (9 + n); }
                    t.mode |= 0x800;
                }
            }
        }
    }

    // ---- RDRAM setup (MCH) ------------------------------------------------------------------
    //
    // The PS2's main RAM is Rambus RDRAM. At power on the BIOS has to find the RAM chips and set
    // them up by sending them commands down a slow serial line, through two registers:
    // MCH_RICM (the command: which register of which chip, and what to do) and MCH_DRD (the data).
    //
    // MCH_RICM, as far as GS2 cares:
    //   bit 31      = busy (GS2 is never busy)
    //   bits 16-27  = SA, which RDRAM register to talk to (Rambus's own numbering: 0x21 = INIT,
    //                 0x23 = CNFGA, 0x24 = CNFGB, 0x40 = DEVID)
    //   bits 6-9    = SOP, what to do: 0 = read the register, 1 = write it
    //   bits 0-4    = SDEV, which chip
    // Reading a chip's register answers in MCH_DRD.
    //
    // The answers below are the ones a real PS2's two RDRAM chips give. Without them the BIOS
    // stops with "failed to initialize memory: InitRDRAM returned -1". With them it says
    // "Total accessable memory size: 32 MB".

    fn mch_write(&mut self, value: u32) {
        let sa = (value >> 16) & 0xFFF;
        let sop = (value >> 6) & 0xF;
        // "set the chip's ID" (SOP 1 on register 0x21) starting a fresh ID round
        if sa == 0x21 && sop == 1 && self.mch_drd & 0x80 == 0 { self.rdram_next_id = 0; }
        self.mch_ricm = value & !0x8000_0000;
    }

    fn mch_read(&mut self) -> u32 {
        let sa = (self.mch_ricm >> 16) & 0xFFF;
        let sop = (self.mch_ricm >> 6) & 0xF;
        if sop != 0 { return 0; }
        match sa {
            // INIT register, read while handing out chip IDs. A PS2 has two RDRAM chips:
            // the first two reads find a chip, the third finds nothing (that's the end).
            0x21 => {
                if self.rdram_next_id < 2 { self.rdram_next_id += 1; 0x1F } else { 0 }
            }
            // CNFGA / CNFGB: what kind of chip it is
            0x23 => 0x0D0D,
            0x24 => 0x0090,
            // DEVID: the chip's ID, which is what was just asked for
            0x40 => self.mch_ricm & 0x1F,
            _ => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn io() -> Io { let mut io = Io::new(); io.verbose = false; io }

    #[test]
    fn intc_stat_clears_and_mask_flips() {
        let mut io = io();
        io.intc_stat = 0b1010;
        io.write32(0x1000_F000, 0b0010);
        assert_eq!(io.read32(0x1000_F000), 0b1000);
        io.write32(0x1000_F010, 0b1100);
        io.write32(0x1000_F010, 0b0100);
        assert_eq!(io.read32(0x1000_F010), 0b1000);
        assert!(io.int0());
    }

    #[test]
    fn stub_registers_remember_and_get_counted() {
        let mut io = io();
        io.write32(0x1000_F240, 0x1234);
        assert_eq!(io.read32(0x1000_F240), 0x1234);
        assert_eq!(io.touches[&0x1000_F240], 2);
        assert_eq!(io.last_stub, Some(Access { write: false, addr: 0x1000_F240, value: 0x1234 }));
    }

    #[test]
    fn timer_counts_bus_clocks_and_hits_its_target() {
        let mut io = io();
        io.write32(0x1000_0020, 100); // T0_COMP
        io.write32(0x1000_0010, 0x80 | 0x100 | 0x40); // on, interrupt at target, back to 0
        io.write32(0x1000_F010, 1 << 9); // let timer 0 interrupt
        io.tick(2 * 99);
        assert_eq!(io.read32(0x1000_0000), 99);
        assert!(!io.int0());
        io.tick(2);
        assert_eq!(io.read32(0x1000_0000), 0, "went back to 0 at the target");
        assert!(io.int0());
        assert_ne!(io.read32(0x1000_0010) & 0x400, 0);
        io.write32(0x1000_0010, 0x80 | 0x400);
        assert_eq!(io.read32(0x1000_0010) & 0x400, 0, "writing 1 clears the flag");
    }

    /// `tick1` (the timers catch up only when they'd do something, or are looked at) must be
    /// exactly `tick(1)`: the same counts, flags and interrupts on the same cycle, whatever
    /// the timers are set to, with the program writing them as they go.
    #[test]
    fn lazy_timers_match_ticking_every_cycle() {
        let (mut eager, mut lazy) = (io(), io());
        let mut rng = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move || { rng ^= rng << 13; rng ^= rng >> 7; rng ^= rng << 17; rng };
        for both in [&mut eager, &mut lazy] { both.write32(0x1000_F010, 0xF << 9); }
        for cycle in 0..400_000u32 {
            // now and then, the program sets a timer up (or reads it: reading changes nothing)
            if cycle % 5_000 == 0 {
                let n = next() as u32 & 3;
                let at = 0x1000_0000 + n * 0x800;
                let comp = [3, 40, 600, 0xFFFF, 0][next() as usize % 5];
                let count = [0, 1, 0xFFF0, 590][next() as usize % 4];
                // on, a random speed, interrupts at the target and/or the wrap, back to 0 or not
                let mode = 0x80 | (next() as u32 & 3) | (next() as u32 & 0x340);
                for both in [&mut eager, &mut lazy] {
                    both.write32(at + 0x20, comp);
                    both.write32(at, count);
                    both.write32(at + 0x10, mode | 0xC00);
                }
            }
            eager.tick(1);
            lazy.tick1();
            assert_eq!(eager.intc_stat, lazy.intc_stat, "INTC_STAT on cycle {cycle}");
            if cycle % 777 == 0 {
                for n in 0..4 {
                    for r in [0x00, 0x10] {
                        let at = 0x1000_0000 + n * 0x800 + r;
                        assert_eq!(eager.read32(at), lazy.read32(at), "{at:#x} on cycle {cycle}");
                    }
                }
                // the program clears the interrupts it saw
                for both in [&mut eager, &mut lazy] { both.write32(0x1000_F000, 0xF << 9); }
            }
        }
    }

    #[test]
    fn debug_output_collects_text() {
        let mut io = io();
        for c in b"hi\n" { io.write_narrow(0x1000_F180, *c as u32, 1); }
        assert_eq!(io.console, "hi\n");
    }
}

//! The VIFs ("VPU interfaces"): VIF0 feeds VU0 and VIF1 feeds VU1.
//!
//! A VIF reads a stream of 32-bit words (from DMA channel 0 / 1, or written straight into its
//! FIFO at 0x1000_4000 / 0x1000_5000). The stream is a list of commands, "VIFcodes", each
//! maybe followed by data. A VIFcode is:
//!
//! | Bits | What |
//! | --- | --- |
//! | 31 | interrupt when done |
//! | 30-24 | CMD: what to do |
//! | 23-16 | NUM |
//! | 15-0 | IMMEDIATE |
//!
//! The commands (from Sony's EE User's Manual, chapter 6):
//!
//! | CMD | Name | What it does |
//! | --- | --- | --- |
//! | 0x00 | NOP | nothing |
//! | 0x01 | STCYCL | CYCLE = IMMEDIATE (CL = bits 0-7, WL = bits 8-15) |
//! | 0x02 | OFFSET | (VIF1) OFST = IMMEDIATE, TOPS = BASE, DBF = 0 |
//! | 0x03 | BASE | (VIF1) BASE = IMMEDIATE |
//! | 0x04 | ITOP | ITOPS = IMMEDIATE |
//! | 0x05 | STMOD | MODE = IMMEDIATE (0 normal, 1 offset, 2 difference) |
//! | 0x06 | MSKPATH3 | (VIF1) hold the GIF's path 3 |
//! | 0x07 | MARK | MARK = IMMEDIATE |
//! | 0x10 | FLUSHE | wait for the VU's program to end |
//! | 0x11 / 0x13 | FLUSH / FLUSHA | (VIF1) the same, and wait for the GIF |
//! | 0x14 | MSCAL | wait for the VU, then start its program at IMMEDIATE |
//! | 0x15 | MSCALF | the same (also waits for the GIF) |
//! | 0x17 | MSCNT | wait for the VU, then start it where it last ended |
//! | 0x20 | STMASK | MASK = the next word |
//! | 0x30 / 0x31 | STROW / STCOL | the Row / Col registers = the next 4 words |
//! | 0x4A | MPG | wait for the VU, then copy NUM instruction pairs into micro memory at IMMEDIATE |
//! | 0x50 / 0x51 | DIRECT / DIRECTHL | (VIF1) pass IMMEDIATE quadwords straight on to the GIF |
//! | 0x60-0x7F | UNPACK | unpack NUM vectors into data memory (see `unpack`) |
//!
//! GS2's VIFs only work on a command once all of its data has arrived, and do it all at once.
//! They wait (keeping the rest of the stream) when a command needs the VU to be idle.
//! A command with the interrupt bit stops the VIF after it (STAT.VIS) until FBRST.STC, except
//! MARK, which only interrupts (ps2autotests dma/vif/intstall).
//! Not done yet: reading VU memory back out through VIF1.

use crate::gif::Gif;
use crate::vu::Vu;
use std::collections::VecDeque;

pub struct Vif {
    /// 0 or 1
    pub id: u8,
    /// words waiting to be worked on
    pub fifo: VecDeque<u32>,
    /// a quadword being written into the FIFO one 32-bit word at a time
    partial: [u32; 4],
    pub err: u32,
    pub mark: u32,
    /// CL (bits 0-7) and WL (bits 8-15)
    pub cycle: u32,
    pub mode: u32,
    pub mask: u32,
    /// the last VIFcode
    pub code: u32,
    pub itops: u32,
    pub base: u32,
    pub ofst: u32,
    pub tops: u32,
    pub itop: u32,
    pub top: u32,
    /// double buffer flag (VIF1): which half TOPS points at
    pub dbf: bool,
    pub row: [u32; 4],
    pub col: [u32; 4],
    /// STAT's MRK bit (a MARK came through)
    mrk: bool,
    /// an interrupt bit came through: the EE's INTC hears about it (VIF0 = 4, VIF1 = 5)
    pub interrupt: bool,
    /// STAT.INT: an interrupt bit came through (until FBRST.STC)
    int_seen: bool,
    /// STAT.VIS: stopped after a command with the interrupt bit (until FBRST.STC)
    int_stall: bool,
    /// NUM: vectors (or instruction pairs) still to come for the command waiting for its data
    num: u32,
    /// the VIF is waiting for its VU to finish
    waiting_for_vu: bool,
    /// VIF1 is waiting for the GIF (DIRECT, FLUSH, FLUSHA, MSCALF)
    waiting_for_gif: bool,
    /// counts, for reports and tests
    pub commands: u64,
    pub unpacked: u64,
    pub mpg_pairs: u64,
    pub direct_qwords: u64,
    pub programs_started: u64,
    /// the last VIFcodes run, oldest first (for debugging reports)
    pub recent: VecDeque<u32>,
    /// VIFcodes GS2 didn't understand (logged once each)
    pub unknown: Vec<u32>,
}

/// What the VIF was able to do with the front of its FIFO.
enum Step {
    Done,
    /// not enough data yet, or the VU is busy
    Wait,
}

impl Vif {
    pub fn new(id: u8) -> Vif {
        Vif {
            id,
            fifo: VecDeque::new(),
            partial: [0; 4],
            err: 0,
            mark: 0,
            cycle: 0,
            mode: 0,
            mask: 0,
            code: 0,
            itops: 0,
            base: 0,
            ofst: 0,
            tops: 0,
            itop: 0,
            top: 0,
            dbf: false,
            row: [0; 4],
            col: [0; 4],
            mrk: false,
            interrupt: false,
            int_seen: false,
            int_stall: false,
            num: 0,
            waiting_for_vu: false,
            waiting_for_gif: false,
            commands: 0,
            unpacked: 0,
            mpg_pairs: 0,
            direct_qwords: 0,
            programs_started: 0,
            unknown: Vec::new(),
            recent: VecDeque::new(),
        }
    }

    /// Is the VIF stuck waiting (for its VU), so that the FIFO only fills up?
    pub fn blocked(&self) -> bool { self.waiting_for_vu || self.waiting_for_gif || self.int_stall }

    /// Add a whole quadword to the FIFO (from DMA, or a 128-bit write).
    pub fn push_qword(&mut self, words: [u32; 4]) { self.fifo.extend(words); }

    /// A 32-bit write into the FIFO's address: the quadword goes in when its last word does.
    pub fn fifo_write32(&mut self, offset: u32, v: u32) {
        let n = ((offset >> 2) & 3) as usize;
        self.partial[n] = v;
        if n == 3 { self.push_qword(self.partial); }
    }

    // ---- registers (VIF0 at 0x1000_3800, VIF1 at 0x1000_3C00) --------------------------------

    pub fn read(&self, offset: u32, vu: &Vu) -> u32 {
        match offset & 0x3F0 {
            0x00 => self.stat(vu),
            0x20 => self.err,
            0x30 => self.mark,
            0x40 => self.cycle,
            0x50 => self.mode,
            // NUM (VIF0's is 8 bits, so 256 reads as 0)
            0x60 => if self.id == 0 { self.num & 0xFF } else { self.num },
            0x70 => self.mask,
            0x80 => self.code,
            0x90 => self.itops,
            0xA0 => self.base,
            0xB0 => self.ofst,
            0xC0 => self.tops,
            0xD0 => self.itop,
            0xE0 => self.top,
            0x100..=0x130 => self.row[((offset >> 4) & 3) as usize],
            0x140..=0x170 => self.col[((offset >> 4) & 3) as usize],
            _ => 0,
        }
    }

    pub fn write(&mut self, offset: u32, v: u32) {
        match offset & 0x3F0 {
            // FBRST: bit 0 resets the VIF; bit 3 clears a stall
            0x10 => {
                if v & 1 != 0 {
                    // (the counters keep counting: they're for reports, not part of the VIF)
                    let (commands, unpacked, mpg_pairs, direct_qwords, programs_started) =
                        (self.commands, self.unpacked, self.mpg_pairs, self.direct_qwords, self.programs_started);
                    *self = Vif { commands, unpacked, mpg_pairs, direct_qwords, programs_started, unknown: std::mem::take(&mut self.unknown), ..Vif::new(self.id) };
                }
                if v & 8 != 0 { self.interrupt = false; self.int_seen = false; self.int_stall = false; }
            }
            0x20 => self.err = v & 7,
            0x30 => { self.mark = v & 0xFFFF; self.mrk = false; }
            // the Row / Col registers can be written directly too (the others are read only)
            0x100..=0x130 => self.row[((offset >> 4) & 3) as usize] = v,
            0x140..=0x170 => self.col[((offset >> 4) & 3) as usize] = v,
            _ => {}
        }
    }

    /// STAT: bits 0-1 = what it's doing (0 idle, 1 waiting for data, 2 decoding), bit 2 = VEW
    /// (waiting for the VU), bit 3 = VGW (waiting for the GIF), bit 6 = MRK, bit 7 = DBF,
    /// bits 24-28 = quadwords in the FIFO.
    fn stat(&self, vu: &Vu) -> u32 {
        let vps = if self.int_stall { 2 } else if self.fifo.is_empty() { 0 } else if self.waiting_for_vu { 2 } else { 1 };
        // (stopped by an interrupt bit, a real VIF shows an empty FIFO: dma/vif/intstall)
        let fqc = if self.int_stall { 0 } else { (self.fifo.len() as u32 / 4).min(if self.id == 0 { 8 } else { 16 }) };
        vps | (((self.waiting_for_vu && vu.running) as u32) << 2) | ((self.waiting_for_gif as u32) << 3) | ((self.mrk as u32) << 6)
            | ((self.dbf as u32) << 7) | ((self.int_stall as u32) << 10) | ((self.int_seen as u32) << 11) | (fqc << 24)
    }

    // ---- running the stream -----------------------------------------------------------------

    /// Work through as much of the FIFO as possible.
    pub fn run(&mut self, vu: &mut Vu, gif: &mut Gif) {
        while let Some(&code) = self.fifo.front() {
            if self.int_stall { return; }
            self.code = code;
            match self.command(code, vu, gif) {
                Step::Done => {
                    self.num = 0;
                    self.commands += 1;
                    if self.recent.len() == 64 { self.recent.pop_front(); }
                    self.recent.push_back(code);
                    self.waiting_for_vu = false;
                    self.waiting_for_gif = false;
                    // the interrupt bit (unless ERR.MII masks it): MARK just interrupts, the
                    // rest also stop the VIF until FBRST.STC
                    if code & 0x8000_0000 != 0 && self.err & 1 == 0 {
                        self.interrupt = true;
                        self.int_seen = true;
                        self.int_stall = (code >> 24) & 0x7F != 0x07;
                    }
                }
                Step::Wait => return,
            }
        }
    }

    /// Does the FIFO hold the VIFcode and `words` more?
    fn have(&self, words: usize) -> bool { self.fifo.len() > words }

    /// Take the VIFcode and the `words` after it.
    fn take(&mut self, words: usize) -> Vec<u32> {
        self.fifo.pop_front();
        self.fifo.drain(..words).collect()
    }

    fn wait_for_vu(&mut self, vu: &Vu) -> bool {
        self.waiting_for_vu = vu.running;
        vu.running
    }

    /// FLUSH / MSCALF wait for PATH1 and PATH2 to be done with the GIF, FLUSHA for every path.
    fn wait_for_gif(&mut self, vu: &Vu, gif: &Gif, all: bool) -> bool {
        let busy = !vu.gif_kicks.is_empty() || matches!(gif.owner, 1 | 2) || (all && gif.owner != 0);
        self.waiting_for_gif = busy;
        busy
    }

    fn command(&mut self, code: u32, vu: &mut Vu, gif: &mut Gif) -> Step {
        let imm = code & 0xFFFF;
        let num = (code >> 16) & 0xFF;
        let cmd = (code >> 24) & 0x7F;
        let vif1 = self.id == 1;
        match cmd {
            0x00 => {}
            0x01 => self.cycle = imm,
            0x02 if vif1 => { self.ofst = imm & 0x3FF; self.dbf = false; self.tops = self.base; }
            0x03 if vif1 => self.base = imm & 0x3FF,
            0x04 => self.itops = imm & 0x3FF,
            0x05 => self.mode = imm & 3,
            0x06 if vif1 => gif.path3_masked = imm & 0x8000 != 0,
            0x07 => { self.mark = imm; self.mrk = true; }
            0x10 => if self.wait_for_vu(vu) { return Step::Wait },
            0x11 | 0x13 if vif1 => {
                if self.wait_for_vu(vu) || self.wait_for_gif(vu, gif, cmd == 0x13) { return Step::Wait; }
            }
            0x14 | 0x15 | 0x17 => {
                if self.wait_for_vu(vu) || (cmd == 0x15 && vif1 && self.wait_for_gif(vu, gif, false)) { return Step::Wait; }
                self.start_program(vu, if cmd == 0x17 { None } else { Some(imm) });
            }
            0x20 => {
                if !self.have(1) { return Step::Wait; }
                self.mask = self.take(1)[0];
                return Step::Done;
            }
            0x30 | 0x31 => {
                if !self.have(4) { return Step::Wait; }
                let d = self.take(4);
                let regs = if cmd == 0x30 { &mut self.row } else { &mut self.col };
                regs.copy_from_slice(&d);
                return Step::Done;
            }
            0x4A => {
                let pairs = if num == 0 { 256 } else { num as usize };
                if !self.have(pairs * 2) || self.wait_for_vu(vu) { return Step::Wait; }
                let d = self.take(pairs * 2);
                let mask = vu.code.len() - 1;
                for (n, w) in d.iter().enumerate() {
                    let a = (imm as usize * 8 + n * 4) & mask;
                    vu.code[a..a + 4].copy_from_slice(&w.to_le_bytes());
                }
                self.mpg_pairs += pairs as u64;
                return Step::Done;
            }
            0x50 | 0x51 if vif1 => {
                let qwords = if imm == 0 { 0x10000 } else { imm as usize };
                if !self.have(qwords * 4) { return Step::Wait; }
                if !gif.free_for(2) { self.waiting_for_gif = true; return Step::Wait; }
                let d = self.take(qwords * 4);
                for q in d.chunks(4) {
                    gif.write_from(2, q.iter().enumerate().fold(0u128, |a, (i, &w)| a | (w as u128) << (32 * i)));
                }
                self.direct_qwords += qwords as u64;
                return Step::Done;
            }
            0x60..=0x7F => return self.unpack(code, vu),
            _ => {
                // (a real VIF stops with STAT.ER1 set, unless ERR.ME1 says to ignore it; GS2
                // notes it and carries on)
                if self.unknown.len() < 16 { self.unknown.push(code); }
            }
        }
        self.fifo.pop_front();
        Step::Done
    }

    /// MSCAL / MSCNT: start the VU's program. VIF1 also swaps its double buffer: the VU gets
    /// TOPS as its TOP (read with XTOP) and TOPS moves to the other half.
    fn start_program(&mut self, vu: &mut Vu, at: Option<u32>) {
        self.itop = self.itops;
        if self.id == 1 {
            self.top = self.tops;
            self.dbf = !self.dbf;
            self.tops = (self.base + if self.dbf { self.ofst } else { 0 }) & 0x3FF;
        }
        vu.top = self.top as u16;
        vu.itop = self.itop as u16;
        match at {
            Some(a) => vu.start(a),
            None => { let pc = vu.pc / 8; vu.start(pc) }
        }
        self.programs_started += 1;
    }

    /// UNPACK: turn packed numbers into quadwords in the VU's data memory.
    ///
    /// CMD bits: 4 = use the MASK register, 3-2 = how many numbers per vector (vn: 1, 2, 3, 4),
    /// 1-0 = how big each one is (vl: 32, 16 or 8 bits; vn = 4 and vl = 3 is "V4-5", a 16-bit
    /// colour with 5 bits each for x, y, z and 1 for w). IMMEDIATE bits: 0-9 = the address
    /// (quadwords), 14 = the numbers are unsigned (don't sign-extend), 15 = add TOPS (VIF1).
    fn unpack(&mut self, code: u32, vu: &mut Vu) -> Step {
        let imm = code & 0xFFFF;
        let num = match (code >> 16) & 0xFF { 0 => 256, n => n } as usize;
        let cmd = (code >> 24) & 0x7F;
        let (masked, vn, vl) = (cmd & 0x10 != 0, ((cmd >> 2) & 3) as usize + 1, (cmd & 3) as usize);
        let unsigned = imm & 0x4000 != 0;
        let mut addr = imm & 0x3FF;
        if imm & 0x8000 != 0 && self.id == 1 { addr += self.tops; }
        // WL = 0 means 256 (CL = 0 is just 0: filling with no data read; dma/vif/stcycl)
        let cl = (self.cycle & 0xFF) as usize;
        let wl = match (self.cycle >> 8) & 0xFF { 0 => 256, w => w as usize };
        // how many vectors come from the stream (fewer than are written, when filling)
        let reads = if wl <= cl { num } else { cl * (num / wl) + (num % wl).min(cl) };
        let bits = if vn == 4 && vl == 3 { 16 } else { (32 >> vl) * vn };
        let words = (reads * bits).div_ceil(32);
        if !self.have(words) {
            self.num = num as u32;
            return Step::Wait;
        }
        let data = self.take(words);
        let bytes: Vec<u8> = data.iter().flat_map(|w| w.to_le_bytes()).collect();
        let size = bits / 8;
        let mut next = 0; // the next vector to read
        for i in 0..num {
            let pos = i % wl;
            let qaddr = if cl >= wl { addr as usize + (i / wl) * cl + pos } else { addr as usize + i };
            let has_data = pos < cl;
            let input = if has_data {
                let v = decode(&bytes[next * size..], vn, vl, unsigned);
                next += 1;
                Some(v)
            } else {
                None
            };
            let mut out = vu.load(qaddr as u32, &None);
            for f in 0..4 {
                let spec = if masked { (self.mask >> (2 * (pos.min(3) * 4 + f))) & 3 } else { 0 };
                match (spec, input) {
                    (0, Some(inp)) => {
                        // fields this format doesn't fill are left as they were ("indeterminate")
                        let Some(mut v) = inp[f] else { continue };
                        match self.mode {
                            1 => v = v.wrapping_add(self.row[f]),
                            2 => { self.row[f] = self.row[f].wrapping_add(v); v = self.row[f] }
                            // mode 3 isn't in the manual: the Row registers keep the numbers
                            // (dma/vif/stmod)
                            3 => self.row[f] = v,
                            _ => {}
                        }
                        out[f] = v;
                    }
                    (1, _) => out[f] = self.row[f],
                    (2, _) => out[f] = self.col[pos.min(3)],
                    // 3 = write protected; and a filled write with specifier 0 has no data to
                    // write (the manual doesn't say what happens; GS2 leaves it alone)
                    _ => {}
                }
            }
            vu.store(qaddr as u32, 0xF, out, &mut None);
        }
        self.unpacked += num as u64;
        Step::Done
    }
}

/// Decode one packed vector (at the start of `b`, which runs on to the end of the command's
/// data) into four 32-bit fields (None = left alone).
///
/// As a real VIF does (ps2autotests dma/vif/unpack): V2 repeats x and y into z and w, and V3's
/// w is the number that follows in the stream (0 past the end of the data).
fn decode(b: &[u8], vn: usize, vl: usize, unsigned: bool) -> [Option<u32>; 4] {
    if vn == 4 && vl == 3 {
        // V4-5: RGBA 5:5:5:1, each widened to 8 bits
        let v = u16::from_le_bytes([b[0], b[1]]) as u32;
        return [Some((v & 0x1F) << 3), Some(((v >> 5) & 0x1F) << 3), Some(((v >> 10) & 0x1F) << 3), Some((v >> 15) << 7)];
    }
    let one = |n: usize| -> u32 {
        let width = 4 >> vl;
        if n * width + width > b.len() { return 0; }
        match vl {
            0 => u32::from_le_bytes(b[4 * n..4 * n + 4].try_into().unwrap()),
            1 => {
                let v = u16::from_le_bytes([b[2 * n], b[2 * n + 1]]);
                if unsigned { v as u32 } else { v as i16 as i32 as u32 }
            }
            _ => if unsigned { b[n] as u32 } else { b[n] as i8 as i32 as u32 },
        }
    };
    match vn {
        1 => [Some(one(0)); 4], // S: one number into all four fields
        2 => [Some(one(0)), Some(one(1)), Some(one(0)), Some(one(1))],
        3 => [Some(one(0)), Some(one(1)), Some(one(2)), Some(one(3))],
        _ => [Some(one(0)), Some(one(1)), Some(one(2)), Some(one(3))],
    }
}

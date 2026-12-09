//! The GIF ("GS interface"): the gate into the Graphics Synthesizer.
//!
//! Everything that gets drawn reaches the GS through the GIF as "GS packets": a 128-bit GIFtag
//! saying what follows, then the data. The GIF has three ways in: PATH1 (VU1's XGKICK),
//! PATH2 (VIF1's DIRECT) and PATH3 (DMA channel 2).
//!
//! The GIFtag:
//!
//! | Bits | What |
//! | --- | --- |
//! | 0-14 | NLOOP: how many times round |
//! | 15 | EOP: the last tag of this packet |
//! | 46 | PRE: write PRIM to the GS first |
//! | 47-57 | PRIM |
//! | 58-59 | FLG: 0 = PACKED (NREG quadwords each time round), 1 = REGLIST (NREG 64-bit values each time round), 2 = IMAGE (raw quadwords) |
//! | 60-63 | NREG: how many registers (0 means 16) |
//! | 64-127 | REGS: which GS register each one goes to, 4 bits each |
//!
//! Only one path can send at a time, and a path that starts a GS packet keeps the GIF until
//! the packet's end (the piece whose tag has EOP); the others wait. Between packets PATH1 goes
//! first, then PATH2, then PATH3. PATH3 can also be held at a packet boundary: by VIF1's
//! MSKPATH3 or by GIF_MODE bit 0 (M3R).
//!
//! The GIF unpacks each packet into GS register writes (PACKED: one register per quadword,
//! converted from the packed format; REGLIST: two 64-bit register values per quadword; IMAGE:
//! the quadwords are pixels for the current image transfer) and hands them to the GS, which
//! sits behind it. (Not done yet: IMAGE mode's "intermittent" mode, where PATH3 lets the
//! others in every 8 quadwords.)

use crate::gs::Gs;

#[derive(Default)]
pub struct Gif {
    /// quadwords left in the packet piece being read (0 = the next quadword is a GIFtag)
    left: u64,
    /// the last GIFtag (what TAG0-TAG3 show)
    pub tag: u128,
    /// counts, for reports and tests
    pub tags: u64,
    pub packets: u64,
    pub qwords: u64,
    /// register writes that would have reached the GS (PACKED and REGLIST)
    pub gs_writes: u64,
    /// image data quadwords (textures going to the GS's memory)
    pub image_qwords: u64,
    /// a quadword being written into the FIFO (0x1000_6000) one word at a time
    partial: [u32; 4],
    /// the path in the middle of sending a packet (1, 2 or 3; 0 = none)
    pub owner: u8,
    /// GIF_MODE: bit 0 M3R (hold PATH3), bit 2 IMT
    pub mode: u32,
    /// VIF1's MSKPATH3 is holding PATH3
    pub path3_masked: bool,
    /// the current tag's format and register list, and where in it the next data goes
    flg: u32,
    nreg: u32,
    reg: u32,
    /// REGLIST values still to come (the last quadword's second half can be padding)
    reglist_left: u64,
    /// the GS
    pub gs: Gs,
}

impl Gif {
    pub fn new() -> Gif { Gif::default() }

    /// May `path` send a quadword now?
    pub fn free_for(&self, path: u8) -> bool {
        if self.owner == path { return true; }
        self.owner == 0 && !(path == 3 && (self.path3_masked || self.mode & 1 != 0))
    }

    /// One quadword arriving from `path` (the caller has checked `free_for`).
    pub fn write_from(&mut self, path: u8, q: u128) {
        self.owner = path;
        self.write_qword(q);
        // the end of the piece whose tag had EOP: the end of the packet
        if self.left == 0 && self.tag & 0x8000 != 0 { self.owner = 0; }
    }

    /// One quadword arriving.
    fn write_qword(&mut self, q: u128) {
        self.qwords += 1;
        if self.left > 0 {
            self.left -= 1;
            let regs = (self.tag >> 64) as u64;
            match self.flg {
                0 => {
                    let d = (regs >> (4 * self.reg)) as u32 & 0xF;
                    self.gs.packed(d, q);
                    self.reg = (self.reg + 1) % self.nreg;
                }
                1 => {
                    for half in [q as u64, (q >> 64) as u64] {
                        if self.reglist_left == 0 { break; }
                        self.reglist_left -= 1;
                        let d = (regs >> (4 * self.reg)) as u32 & 0xF;
                        // (descriptors 0xE and 0xF write nothing in REGLIST mode)
                        if d < 0xE { self.gs.write(d, half); }
                        self.reg = (self.reg + 1) % self.nreg;
                    }
                }
                _ => self.gs.image_data(q, 128),
            }
            return;
        }
        // a GIFtag
        self.tag = q;
        self.tags += 1;
        let nloop = (q & 0x7FFF) as u64;
        let eop = q & 0x8000 != 0;
        let nreg = match (q >> 60) & 0xF { 0 => 16, n => n as u64 };
        self.flg = (q >> 58) as u32 & 3;
        self.nreg = nreg as u32;
        self.reg = 0;
        self.reglist_left = nloop * nreg;
        self.gs.new_tag();
        // PRE: the tag's PRIM field goes to PRIM first
        if q >> 46 & 1 != 0 && self.flg != 2 { self.gs.write(0x00, (q >> 47) as u64 & 0x7FF); }
        self.left = match self.flg {
            0 => { self.gs_writes += nloop * nreg; nloop * nreg }
            1 => { self.gs_writes += nloop * nreg; (nloop * nreg).div_ceil(2) }
            _ => { self.image_qwords += nloop; nloop }
        };
        if eop { self.packets += 1; }
    }

    /// A 32-bit write into the FIFO's address: the quadword goes in when its last word does.
    pub fn fifo_write32(&mut self, offset: u32, v: u32) {
        let n = ((offset >> 2) & 3) as usize;
        self.partial[n] = v;
        if n == 3 {
            let q = self.partial.iter().enumerate().fold(0u128, |a, (i, &w)| a | (w as u128) << (32 * i));
            self.write_from(3, q);
        }
    }

    /// Is the GIF in the middle of a packet?
    pub fn busy(&self) -> bool { self.left > 0 }

    /// XGKICK: VU1 sends a whole GS packet from its data memory, starting at quadword `qaddr`,
    /// up to and including the piece whose tag has EOP set. The address wraps round VU1's
    /// memory, as many times as it takes. (The caller has checked `free_for(1)`.)
    pub fn kick(&mut self, data: &[u8], qaddr: u32) {
        let count = data.len() / 16;
        let mut at = qaddr as usize;
        // (the longest packet possible is 32767 loops of 16 registers; past that, a packet
        // with no EOP anywhere is given up on)
        for _ in 0..(1 << 20) {
            let a = (at % count) * 16;
            let q = u128::from_le_bytes(data[a..a + 16].try_into().unwrap());
            self.write_from(1, q);
            at += 1;
            if self.owner == 0 { return; }
        }
        self.owner = 0;
        self.left = 0;
    }

    // ---- registers at 0x1000_3000 ------------------------------------------------------------

    pub fn read(&self, offset: u32) -> u32 {
        match offset & 0xF0 {
            // STAT: bit 0 M3R, bit 1 M3P (MSKPATH3), bit 2 IMT, bits 10-11 APATH (the path
            // sending, 0 = none), bit 9 OPH (sending); bits 24-28 = quadwords in the FIFO (always
            // 0: GS2's GIF takes everything at once)
            0x20 => {
                (self.mode & 5) | ((self.path3_masked as u32) << 1)
                    | ((self.owner != 0) as u32) << 9 | (self.owner as u32) << 10
            }
            0x40..=0x70 => (self.tag >> (32 * ((offset >> 4) & 3))) as u32,
            _ => 0,
        }
    }

    pub fn write(&mut self, offset: u32, v: u32) {
        match offset & 0xF0 {
            // CTRL bit 0: reset
            0x00 => if v & 1 != 0 { self.left = 0; self.owner = 0; self.path3_masked = false; self.mode = 0; },
            0x10 => self.mode = v & 5,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::bus::Bus;

    fn bus() -> Bus {
        let mut b = Bus::new(vec![]);
        b.io.verbose = false;
        b.write32(0xB000_E000, 1); // DMAC on
        b
    }

    /// A GIFtag for an IMAGE piece of `n` quadwords.
    fn image(n: u32, eop: bool) -> u128 { (2u128 << 58) | ((eop as u128) << 15) | n as u128 }

    #[test]
    fn a_path_keeps_the_gif_until_its_packet_ends() {
        let mut b = bus();
        // PATH3 sends the first half of a packet (tag + 1 of 3 quadwords)
        b.write128(0x1000, image(3, true));
        b.write32(0xB000_A010, 0x1000);
        b.write32(0xB000_A020, 2);
        b.write32(0xB000_A000, 0x101);
        b.run_dmac(5);
        assert_eq!(b.gif.owner, 3);
        assert_eq!(b.read32(0xB000_3020) >> 10 & 3, 3, "STAT.APATH says PATH3");
        // VIF1 DIRECT (PATH2) has to wait
        b.vif1.push_qword([0, 0, 0, 0x5000_0001]);
        b.vif1.push_qword([(1 << 15) as u32, 0, 0, 0]);
        b.vif1.run(&mut b.vu1, &mut b.gif);
        assert!(b.vif1.blocked());
        assert_ne!(b.read32(0xB000_3C00) & 8, 0, "VIF1 STAT.VGW");
        // PATH3 finishes its packet; then PATH2 goes
        b.write128(0x2000, 0);
        b.write32(0xB000_A010, 0x2000);
        b.write32(0xB000_A020, 2);
        b.write32(0xB000_A000, 0x101);
        b.run_dmac(5);
        assert_eq!(b.gif.owner, 0);
        b.vif1.run(&mut b.vu1, &mut b.gif);
        assert!(!b.vif1.blocked());
        assert_eq!(b.gif.packets, 2);
    }

    #[test]
    fn path3_can_be_masked_between_packets() {
        let mut b = bus();
        b.vif1.push_qword([0, 0, 0, 0x0600_8000]); // MSKPATH3 on
        b.vif1.run(&mut b.vu1, &mut b.gif);
        assert_ne!(b.read32(0xB000_3020) & 2, 0, "STAT.M3P");
        b.write128(0x1000, image(0, true));
        b.write32(0xB000_A010, 0x1000);
        b.write32(0xB000_A020, 1);
        b.write32(0xB000_A000, 0x101);
        b.run_dmac(5);
        assert_eq!(b.gif.qwords, 0, "held");
        b.vif1.push_qword([0, 0, 0, 0x0600_0000]); // MSKPATH3 off
        b.vif1.run(&mut b.vu1, &mut b.gif);
        b.run_dmac(5);
        assert_eq!(b.gif.qwords, 1);
        // GIF_MODE.M3R holds it too
        b.write32(0xB000_3010, 1);
        b.write32(0xB000_A010, 0x1000);
        b.write32(0xB000_A020, 1);
        b.write32(0xB000_A000, 0x101);
        b.run_dmac(5);
        assert_eq!(b.gif.qwords, 1);
        assert_eq!(b.read32(0xB000_3020) & 1, 1);
    }

    #[test]
    fn xgkick_waits_for_the_gif_and_wraps_round_vu1_memory() {
        let mut b = bus();
        // a packet at the last quadword of VU1's memory, carrying on at the start
        let last = 1023 * 16;
        b.vu1.data[last..last + 16].copy_from_slice(&image(2, true).to_le_bytes());
        b.gif.owner = 2; // PATH2 is busy
        b.vu1.gif_kicks.push(1023);
        b.tick_vus();
        assert_eq!(b.gif.qwords, 0, "waiting");
        b.gif.owner = 0;
        b.tick_vus();
        assert_eq!(b.gif.qwords, 3);
        assert_eq!(b.gif.packets, 1);
        assert_eq!(b.gif.owner, 0);
    }
}

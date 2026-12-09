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
//! GS2 has no GS yet, so its GIF reads the packets properly (so it knows where each one ends)
//! and counts them, but nothing is drawn.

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
}

impl Gif {
    pub fn new() -> Gif { Gif::default() }

    /// One quadword arriving.
    pub fn write_qword(&mut self, q: u128) {
        self.qwords += 1;
        if self.left > 0 {
            self.left -= 1;
            return;
        }
        // a GIFtag
        self.tag = q;
        self.tags += 1;
        let nloop = (q & 0x7FFF) as u64;
        let eop = q & 0x8000 != 0;
        let nreg = match (q >> 60) & 0xF { 0 => 16, n => n as u64 };
        self.left = match (q >> 58) & 3 {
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
            self.write_qword(q);
        }
    }

    /// Is the GIF in the middle of a packet?
    pub fn busy(&self) -> bool { self.left > 0 }

    /// XGKICK: VU1 sends a whole GS packet from its data memory, starting at quadword `qaddr`,
    /// up to and including the piece whose tag has EOP set.
    pub fn kick(&mut self, data: &[u8], qaddr: u32) {
        let count = data.len() / 16;
        let mut at = qaddr as usize;
        // (a packet can't be longer than VU1's memory; stop there if EOP never comes)
        for _ in 0..count {
            let a = (at % count) * 16;
            let q = u128::from_le_bytes(data[a..a + 16].try_into().unwrap());
            self.write_qword(q);
            at += 1;
            // the end of the piece that had EOP in its tag: the end of the packet
            if self.left == 0 && self.tag & 0x8000 != 0 { return; }
        }
    }

    // ---- registers at 0x1000_3000 ------------------------------------------------------------

    pub fn read(&self, offset: u32) -> u32 {
        match offset & 0xF0 {
            // STAT: bits 24-28 = quadwords in the FIFO (always 0: GS2's GIF takes everything at
            // once), bit 10 = "busy"
            0x20 => (self.busy() as u32) << 10,
            0x40..=0x70 => (self.tag >> (32 * ((offset >> 4) & 3))) as u32,
            _ => 0,
        }
    }

    pub fn write(&mut self, offset: u32, v: u32) {
        // CTRL bit 0: reset
        if offset & 0xF0 == 0 && v & 1 != 0 { self.left = 0; }
    }
}

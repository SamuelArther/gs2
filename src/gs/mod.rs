//! The GS (Graphics Synthesizer): the PS2's drawing chip, with its own 4 MB of memory holding
//! the frame buffers, Z buffers, textures and colour tables. Everything here is from Sony's GS
//! User's Manual and the EE User's Manual (for the GIF's PACKED format).
//!
//! The GS has two sets of registers:
//!
//! - **General registers** (written through the GIF, as GS packets): the vertex being built
//!   (PRIM, RGBAQ, ST, UV, XYZ2...), the drawing settings (two "contexts" of FRAME, ZBUF,
//!   TEX0, TEST, ALPHA..., picked by PRIM's CTXT bit), and image transfers (BITBLTBUF, TRXPOS,
//!   TRXREG, TRXDIR, then the pixels through HWREG or IMAGE-mode GIF data).
//! - **Privileged registers** (at 0x1200_0000 on the EE's bus): the display (PMODE, SMODE,
//!   DISPFB, DISPLAY, BGCOLOR), CSR (events: SIGNAL, FINISH, VSYNC...) and IMR (which events
//!   interrupt the EE, through INTC line 0).
//!
//! Drawing is in `draw.rs`, the memory layout in `mem.rs`.

pub mod draw;
pub mod mem;

use mem::*;

/// A vertex as the GS keeps it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vertex {
    /// screen position in 1/16 pixels (12.4 fixed point), after XYOFFSET
    pub x: i32,
    pub y: i32,
    pub z: u32,
    pub rgba: [u8; 4],
    pub s: f32,
    pub t: f32,
    pub q: f32,
    /// texel position in 1/16 texels
    pub u: u32,
    pub v: u32,
    pub fog: u8,
}

/// The vertex attributes the next vertex will get.
#[derive(Clone, Copy, Debug, Default)]
struct Current {
    rgba: [u8; 4],
    q: f32,
    s: f32,
    t: f32,
    u: u32,
    v: u32,
    fog: u8,
}

/// An image transfer in progress (host to local memory).
#[derive(Default)]
struct Transfer {
    active: bool,
    x: u32,
    y: u32,
    /// bits waiting to become pixels
    acc: u128,
    nbits: u32,
}

pub struct Gs {
    pub vram: Vec<u32>,
    /// general registers, by address (0x00-0x7F)
    pub regs: [u64; 0x80],
    current: Current,
    queue: Vec<Vertex>,
    transfer: Transfer,
    /// the colour table buffer (CLUT): 512 16-bit entries, as the GS keeps it (a 32-bit
    /// colour's low half at n, its high half at n + 256)
    pub clut: [u16; 512],
    /// the CLUT base pointers CLD 2-5 compare against
    cbp0: u32,
    cbp1: u32,

    // privileged registers
    pub pmode: u64,
    pub smode1: u64,
    pub smode2: u64,
    pub dispfb: [u64; 2],
    pub display: [u64; 2],
    pub bgcolor: u64,
    pub csr: u64,
    pub imr: u64,
    pub siglblid: u64,
    other_priv: std::collections::HashMap<u32, u64>,

    /// an event the EE hasn't masked happened: interrupt (INTC line 0)
    pub irq: bool,
    /// counts, for reports and tests
    pub prims: u64,
    pub pixels: u64,
    pub vsyncs: u64,
}

impl Default for Gs {
    fn default() -> Self { Gs::new() }
}

// CSR bits
const CSR_SIGNAL: u64 = 1 << 0;
const CSR_FINISH: u64 = 1 << 1;
const CSR_VSINT: u64 = 1 << 3;
const CSR_FIELD: u64 = 1 << 13;

impl Gs {
    pub fn new() -> Gs {
        let mut regs = [0; 0x80];
        // PRMODECONT starts at 1: the attributes come from PRIM
        regs[0x1A] = 1;
        Gs {
            vram: vec![0; WORDS],
            regs,
            current: Current { q: 1.0, ..Current::default() },
            queue: Vec::with_capacity(4),
            transfer: Transfer::default(),
            clut: [0; 512],
            cbp0: 0,
            cbp1: 0,
            pmode: 0,
            smode1: 0,
            smode2: 0,
            dispfb: [0; 2],
            display: [0; 2],
            bgcolor: 0,
            csr: 0,
            imr: 0x7F00,
            siglblid: 0,
            other_priv: Default::default(),
            irq: false,
            prims: 0,
            pixels: 0,
            vsyncs: 0,
        }
    }

    // ---- privileged registers ----------------------------------------------------------

    /// A 32-bit read of a privileged register (`offset` from 0x1200_0000).
    pub fn priv_read32(&mut self, offset: u32) -> u32 {
        let reg = offset & !7;
        let v = match reg {
            0x0000 => self.pmode,
            0x0010 => self.smode1,
            0x0020 => self.smode2,
            0x0070 => self.dispfb[0],
            0x0080 => self.display[0],
            0x0090 => self.dispfb[1],
            0x00A0 => self.display[1],
            0x00E0 => self.bgcolor,
            // CSR: the events, FIFO empty (bit 14), revision 0x1B, ID 0x55
            0x1000 => self.csr | 1 << 14 | 0x1B << 16 | 0x55 << 24,
            0x1010 => self.imr,
            0x1080 => self.siglblid,
            _ => self.other_priv.get(&reg).copied().unwrap_or(0),
        };
        (v >> (8 * (offset & 4))) as u32
    }

    pub fn priv_write32(&mut self, offset: u32, v: u32) {
        let reg = offset & !7;
        let high = offset & 4 != 0;
        let merge = |old: u64| if high { (old & 0xFFFF_FFFF) | (v as u64) << 32 } else { (old & !0xFFFF_FFFF) | v as u64 };
        match reg {
            0x0000 => self.pmode = merge(self.pmode),
            0x0010 => self.smode1 = merge(self.smode1),
            0x0020 => self.smode2 = merge(self.smode2),
            0x0070 => self.dispfb[0] = merge(self.dispfb[0]),
            0x0080 => self.display[0] = merge(self.display[0]),
            0x0090 => self.dispfb[1] = merge(self.dispfb[1]),
            0x00A0 => self.display[1] = merge(self.display[1]),
            0x00E0 => self.bgcolor = merge(self.bgcolor),
            0x1000 => {
                if high { return; }
                // writing 1 clears an event; bit 9 resets the GS
                self.csr &= !(v as u64 & 0x1F);
                if v & (1 << 9) != 0 { self.reset(); }
            }
            0x1010 => self.imr = merge(self.imr) & 0x7F00,
            0x1080 => self.siglblid = merge(self.siglblid),
            _ => { let old = self.other_priv.get(&reg).copied().unwrap_or(0); self.other_priv.insert(reg, merge(old)); }
        }
    }

    fn reset(&mut self) {
        self.csr = 0;
        self.queue.clear();
        self.transfer = Transfer::default();
    }

    /// An event: flag it in CSR and interrupt if IMR lets it (`bit` 0 SIGNAL, 1 FINISH, 3 VSYNC).
    fn event(&mut self, bit: u64) {
        let was = self.csr & bit != 0;
        self.csr |= bit;
        if !was && self.imr & (bit << 8) == 0 { self.irq = true; }
    }

    /// The start of vertical blanking: VSINT, and the next field.
    pub fn vsync(&mut self) {
        self.vsyncs += 1;
        // interlaced: the field flips every vsync
        if self.smode2 & 1 != 0 { self.csr ^= CSR_FIELD; } else { self.csr &= !CSR_FIELD; }
        self.event(CSR_VSINT);
    }

    // ---- general registers -------------------------------------------------------------

    /// A GIF PACKED-mode quadword with register descriptor `desc`.
    pub fn packed(&mut self, desc: u32, q: u128) {
        let w = |i: u32| (q >> (32 * i)) as u32;
        match desc {
            0x0 => self.write(0x00, q as u64 & 0x7FF),
            // RGBAQ: Q is the one the last ST gave
            0x1 => {
                let qv = self.current.q;
                self.write(0x01, (w(0) & 0xFF) as u64 | ((w(1) & 0xFF) as u64) << 8 | ((w(2) & 0xFF) as u64) << 16
                    | ((w(3) & 0xFF) as u64) << 24 | (qv.to_bits() as u64) << 32);
            }
            0x2 => {
                self.current.q = f32::from_bits(w(2));
                self.write(0x02, q as u64);
            }
            0x3 => self.write(0x03, (w(0) & 0x3FFF) as u64 | ((w(1) & 0x3FFF) as u64) << 16),
            // XYZF2: Z and F are the top 28 bits of their words; ADC (bit 111) = no kick
            0x4 => {
                let v = (w(0) & 0xFFFF) as u64 | ((w(1) & 0xFFFF) as u64) << 16 | ((w(2) >> 4) as u64 & 0xFF_FFFF) << 32
                    | ((w(3) >> 4) as u64 & 0xFF) << 56;
                self.write(if w(3) & (1 << 15) != 0 { 0x0C } else { 0x04 }, v);
            }
            0x5 => {
                let v = (w(0) & 0xFFFF) as u64 | ((w(1) & 0xFFFF) as u64) << 16 | (w(2) as u64) << 32;
                self.write(if w(3) & (1 << 15) != 0 { 0x0D } else { 0x05 }, v);
            }
            0xA => self.write(0x0A, ((w(3) >> 4) as u64 & 0xFF) << 56),
            // A+D: the data and the register's address
            0xE => self.write((q >> 64) as u32 & 0x7F, q as u64),
            0xF => {}
            // the rest: the low 64 bits go to the register with the descriptor's number
            d => self.write(d, q as u64),
        }
    }

    /// The start of a GS packet's GIFtag: Q goes back to 1.0.
    pub fn new_tag(&mut self) { self.current.q = 1.0; }

    /// Write a general register.
    pub fn write(&mut self, addr: u32, v: u64) {
        let addr = (addr & 0x7F) as usize;
        self.regs[addr] = v;
        match addr {
            // PRIM: starts a new primitive
            0x00 => self.queue.clear(),
            0x01 => {
                self.current.rgba = [v as u8, (v >> 8) as u8, (v >> 16) as u8, (v >> 24) as u8];
                self.current.q = f32::from_bits((v >> 32) as u32);
            }
            0x02 => {
                self.current.s = f32::from_bits(v as u32);
                self.current.t = f32::from_bits((v >> 32) as u32);
            }
            0x03 => {
                self.current.u = v as u32 & 0x3FFF;
                self.current.v = (v >> 16) as u32 & 0x3FFF;
            }
            0x04 | 0x0C => self.vertex(v as u16, (v >> 16) as u16, ((v >> 32) & 0xFF_FFFF) as u32, Some((v >> 56) as u8), addr == 0x04),
            0x05 | 0x0D => self.vertex(v as u16, (v >> 16) as u16, (v >> 32) as u32, None, addr == 0x05),
            0x0A => self.current.fog = (v >> 56) as u8,
            0x06 | 0x07 => self.tex0_written(addr - 0x06),
            // TEX2: TEX0's format and CLUT fields only
            0x16 | 0x17 => {
                let t = 0x06 + addr - 0x16;
                // PSM (bits 20-25) and CBP..CLD (bits 37-63)
                let fields = (0x3Fu64 << 20) | (0x7FF_FFFFu64 << 37);
                self.regs[t] = (self.regs[t] & !fields) | (v & fields);
                self.tex0_written(t - 0x06);
            }
            0x3F => {} // TEXFLUSH
            0x53 => self.start_transfer(),
            0x54 => self.image_data(v as u128, 64),
            // SIGNAL: SIGLBLID's ID, under the mask
            0x60 => {
                let (id, mask) = (v & 0xFFFF_FFFF, v >> 32);
                self.siglblid = (self.siglblid & !mask) | (id & mask);
                self.event(CSR_SIGNAL);
            }
            0x61 => self.event(CSR_FINISH),
            0x62 => {
                let (id, mask) = ((v & 0xFFFF_FFFF) << 32, (v >> 32) << 32);
                self.siglblid = (self.siglblid & !mask) | (id & mask);
            }
            _ => {}
        }
    }

    /// A vertex arrives: into the queue, and drawn if `kick` and there are enough.
    fn vertex(&mut self, x: u16, y: u16, z: u32, fog: Option<u8>, kick: bool) {
        let c = self.current;
        let ctxt = self.attrs() >> 9 & 1;
        let ofs = self.regs[0x18 + ctxt as usize];
        let v = Vertex {
            x: x as i32 - (ofs & 0xFFFF) as i32,
            y: y as i32 - ((ofs >> 32) & 0xFFFF) as i32,
            z,
            rgba: c.rgba,
            s: c.s,
            t: c.t,
            q: c.q,
            u: c.u,
            v: c.v,
            fog: fog.unwrap_or(c.fog),
        };
        self.queue.push(v);
        let prim = self.regs[0x00] & 7;
        let need = match prim { 0 => 1, 1 | 2 | 6 => 2, 7 => 1, _ => 3 };
        if self.queue.len() < need { return; }
        if kick && prim != 7 {
            let q = self.queue.clone();
            draw::primitive(self, prim as u32, &q);
            self.prims += 1;
        }
        // what stays queued for the next vertex
        match prim {
            2 => { self.queue.remove(0); }
            4 => { self.queue.remove(0); }
            5 => { self.queue.remove(1); }
            _ => self.queue.clear(),
        }
    }

    /// The drawing attributes (PRIM's bits 3-10), from PRIM or PRMODE (PRMODECONT).
    pub fn attrs(&self) -> u64 {
        if self.regs[0x1A] & 1 != 0 { self.regs[0x00] } else { self.regs[0x1B] }
    }

    // ---- textures and the CLUT ---------------------------------------------------------

    /// TEX0_1/2 written: maybe load the CLUT (CLD).
    fn tex0_written(&mut self, ctxt: usize) {
        let t = self.regs[0x06 + ctxt];
        let psm = (t >> 20) as u32 & 0x3F;
        if !matches!(psm, PSMT8 | PSMT4 | PSMT8H | PSMT4HL | PSMT4HH) { return; }
        let cbp = (t >> 37) as u32 & 0x3FFF;
        let load = match t >> 61 {
            1 => true,
            2 => { self.cbp0 = cbp; true }
            3 => { self.cbp1 = cbp; true }
            4 => { let l = self.cbp0 != cbp; self.cbp0 = cbp; l }
            5 => { let l = self.cbp1 != cbp; self.cbp1 = cbp; l }
            _ => false,
        };
        if load { self.load_clut(t); }
    }

    fn load_clut(&mut self, t: u64) {
        let psm = (t >> 20) as u32 & 0x3F;
        let cbp = (t >> 37) as u32 & 0x3FFF;
        let cpsm = (t >> 51) as u32 & 0xF;
        let csm2 = (t >> 55) & 1 != 0;
        let csa = (t >> 56) as usize & 0x1F;
        let eight = matches!(psm, PSMT8 | PSMT8H);
        let entries = if eight { 256 } else { 16 };
        let cpsm = if cpsm == 0 { PSMCT32 } else if cpsm == 0xA { PSMCT16S } else { PSMCT16 };
        let texclut = self.regs[0x1C];
        for i in 0..entries {
            let (x, y, bw) = if csm2 {
                // CSM2: a line of 16-bit colours at (COU*16, COV) in a CBW-wide buffer
                ((texclut >> 6 & 0x3F) as u32 * 16 + i, (texclut >> 12 & 0x3FF) as u32, (texclut & 0x3F) as u32)
            } else if eight {
                // CSM1: a 16x16 image, with entries 8-15 and 16-23 of every 32 swapped
                let j = (i & 0xE7) | ((i & 0x08) << 1) | ((i & 0x10) >> 1);
                (j % 16, j / 16, 1)
            } else {
                (i % 8, i / 8, 1)
            };
            let c = mem::read(&self.vram, if csm2 { PSMCT16 } else { cpsm }, cbp, bw, x, y);
            if cpsm == PSMCT32 && !csm2 {
                let at = if eight { i as usize } else { (csa & 15) * 16 + i as usize };
                self.clut[at] = c as u16;
                self.clut[at + 256] = (c >> 16) as u16;
            } else {
                let at = if eight { i as usize } else { csa * 16 + i as usize };
                self.clut[at & 511] = c as u16;
            }
        }
    }

    // ---- image transfers ---------------------------------------------------------------

    fn start_transfer(&mut self) {
        let dir = self.regs[0x53] & 3;
        let pos = self.regs[0x51];
        match dir {
            0 => {
                self.transfer = Transfer { active: true, x: 0, y: 0, acc: 0, nbits: 0 };
            }
            // local to local: copy the rectangle now
            2 => {
                let b = self.regs[0x50];
                let (sbp, sbw, spsm) = ((b & 0x3FFF) as u32, (b >> 16 & 0x3F) as u32, (b >> 24 & 0x3F) as u32);
                let (dbp, dbw, dpsm) = ((b >> 32 & 0x3FFF) as u32, (b >> 48 & 0x3F) as u32, (b >> 56 & 0x3F) as u32);
                let (sx, sy) = ((pos & 0x7FF) as u32, (pos >> 16 & 0x7FF) as u32);
                let (dx, dy) = ((pos >> 32 & 0x7FF) as u32, (pos >> 48 & 0x7FF) as u32);
                let r = self.regs[0x52];
                let (w, h) = ((r & 0xFFF) as u32, (r >> 32 & 0xFFF) as u32);
                for y in 0..h {
                    for x in 0..w {
                        let p = mem::read(&self.vram, spsm, sbp, sbw, sx + x, sy + y);
                        mem::write(&mut self.vram, dpsm, dbp, dbw, dx + x, dy + y, p);
                    }
                }
            }
            // local to host (VIF1 reading back) isn't there yet; 3 = off
            _ => self.transfer.active = false,
        }
    }

    /// Image data for a host-to-local transfer (`bits` of it: 64 from HWREG, 128 from IMAGE).
    pub fn image_data(&mut self, data: u128, bits: u32) {
        if !self.transfer.active { return; }
        let b = self.regs[0x50];
        let (dbp, dbw, dpsm) = ((b >> 32 & 0x3FFF) as u32, (b >> 48 & 0x3F) as u32, (b >> 56 & 0x3F) as u32);
        let pos = self.regs[0x51];
        let (dx, dy) = ((pos >> 32 & 0x7FF) as u32, (pos >> 48 & 0x7FF) as u32);
        let r = self.regs[0x52];
        let (w, h) = ((r & 0xFFF) as u32, (r >> 32 & 0xFFF) as u32);
        let bpp = mem::bits(dpsm);
        // feed 64 bits at a time so the accumulator never overflows
        for half in 0..bits / 64 {
            let t = &mut self.transfer;
            t.acc |= ((data >> (64 * half)) as u64 as u128) << t.nbits;
            t.nbits += 64;
            while self.transfer.nbits >= bpp {
                let t = &mut self.transfer;
                if t.y >= h || w == 0 { t.active = false; return; }
                let p = (t.acc & ((1u128 << bpp) - 1)) as u32;
                t.acc >>= bpp;
                t.nbits -= bpp;
                let (x, y) = (t.x, t.y);
                t.x += 1;
                if t.x >= w { t.x = 0; t.y += 1; }
                mem::write(&mut self.vram, dpsm, dbp, dbw, dx + x, dy + y, p);
            }
        }
        if self.transfer.y >= h { self.transfer.active = false; }
    }

    // ---- the picture -------------------------------------------------------------------

    /// What the display circuits show: (width, height, RGBA pixels). Circuit 2 if it's on,
    /// else circuit 1; interlaced field mode reads every line of a half-height buffer twice.
    pub fn picture(&self) -> Option<(u32, u32, Vec<u32>)> {
        let c = if self.pmode & 2 != 0 { 1 } else if self.pmode & 1 != 0 { 0 } else { return None };
        let fb = self.dispfb[c];
        let d = self.display[c];
        let magh = (d >> 23 & 0xF) as u32 + 1;
        let magv = (d >> 27 & 3) as u32 + 1;
        let w = ((d >> 32 & 0xFFF) as u32 + 1) / magh;
        let mut h = ((d >> 44 & 0x7FF) as u32 + 1) / magv;
        let field_mode = self.smode2 & 3 == 3;
        if field_mode { h /= 2; }
        let (fbp, fbw, psm) = ((fb & 0x1FF) as u32 * 32, (fb >> 9 & 0x3F) as u32, (fb >> 15 & 0x1F) as u32);
        let (dbx, dby) = ((fb >> 32 & 0x7FF) as u32, (fb >> 43 & 0x7FF) as u32);
        if w == 0 || h == 0 || w > 2048 || h > 2048 { return None; }
        let out_h = if field_mode { h * 2 } else { h };
        let mut px = Vec::with_capacity((w * out_h) as usize);
        for y in 0..out_h {
            let sy = if field_mode { y / 2 } else { y };
            for x in 0..w {
                let p = mem::read(&self.vram, psm, fbp, fbw, dbx + x, dby + sy);
                px.push(match psm {
                    PSMCT16 | PSMCT16S => draw::from16(p) | 0xFF00_0000,
                    _ => p | 0xFF00_0000,
                });
            }
        }
        Some((w, out_h, px))
    }
}

#[cfg(test)]
mod tests;

//! The EE's memory map: where every address the EE CPU uses actually goes.
//!
//! The CPU uses "virtual" addresses, which KSEG0/KSEG1 (fixed windows) or the TLB (see
//! `ee/tlb.rs`) turn into these "physical" ones:
//!
//! | Physical address | What lives there |
//! | --- | --- |
//! | 0x0000_0000 | Main RAM (RDRAM), 32 MB |
//! | 0x1000_0000 | EE hardware registers: timers, DMA, interrupts, ... (see `io.rs`) |
//! | 0x1100_0000 | VU0 micro memory (4 KB, repeated to fill 16 KB) |
//! | 0x1100_4000 | VU0 data memory (4 KB, repeated to fill 16 KB) |
//! | 0x1100_8000 | VU1 micro memory (16 KB) |
//! | 0x1100_C000 | VU1 data memory (16 KB) |
//! | 0x1200_0000 | GS privileged registers (see `gs/mod.rs`) |
//! | 0x1C00_0000 | The IOP's 2 MB of RAM (the EE can peek at it) |
//! | 0x1F40_2000 | The CDVD drive's registers, the same ones the IOP sees (see `iop/cdvd.rs`) |
//! | 0x1FC0_0000 | BIOS ROM, 4 MB |
//!
//! Plus the scratchpad: 16 KB of super fast RAM inside the EE, which only the TLB can reach
//! (the kernel puts it at virtual 0x7000_0000).
//!
//! The IOP (the PS2's second CPU) has its own, different, memory map, further down (`iop_read32`
//! and friends). Both CPUs share the BIOS ROM, the IOP's RAM and the SIF.

use crate::dmac::Dmac;
use crate::ee::tlb::Tlb;
use crate::gif::Gif;
use crate::io::{Access, Io};
use crate::ipu::Ipu;
use crate::iop::io::IopIo;
use crate::sif::Sif;
use crate::vif::Vif;
use crate::vu::Vu;

pub const RAM_SIZE: usize = 32 * 1024 * 1024;
pub const BIOS_SIZE: usize = 4 * 1024 * 1024;
pub const SCRATCH_SIZE: usize = 16 * 1024;
pub const IOP_RAM_SIZE: usize = 2 * 1024 * 1024;
pub const IOP_SCRATCH_SIZE: usize = 1024;

/// Where a virtual address really points.
enum Target {
    Ram(usize),
    Scratch(usize),
    Bios(usize),
    IopRam(usize),
    /// which VU memory (0 = VU0 code, 1 = VU0 data, 2 = VU1 code, 3 = VU1 data) and where in it
    VuMem(usize, usize),
    /// The CDVD drive's byte registers (the IOP's, see `iop/cdvd.rs`), at this physical address
    Cdvd(u32),
    /// Hardware registers, or a hole nothing is wired to: `io.rs` deals with both.
    Io(u32),
}

pub struct Bus {
    pub ram: Vec<u8>,
    pub bios: Vec<u8>,
    pub scratch: Vec<u8>,
    pub iop_ram: Vec<u8>,
    /// the two vector units (their memories are in here too)
    pub vu0: Vu,
    pub vu1: Vu,
    /// the VIFs that feed them, the GIF, and the DMA controller
    pub vif0: Vif,
    pub vif1: Vif,
    pub gif: Gif,
    pub dmac: Dmac,
    /// the picture decoder
    pub ipu: Ipu,
    /// the EE's TLB, as a table of pages (the entries themselves are in COP0)
    pub tlb: Tlb,
    pub io: Io,
    /// the IOP's 1 KB scratchpad (it's really a piece of its data cache)
    pub iop_scratch: Vec<u8>,
    /// the IOP's hardware registers
    pub iop_io: IopIo,
    /// the registers and FIFOs the two CPUs talk through
    pub sif: Sif,
    /// the EE touched a hardware register (or VU0/VU1 through COP2) since this was last
    /// cleared: the devices may have something to do (see `Ps2::step`)
    pub touched: bool,
}

impl Bus {
    pub fn new(bios: Vec<u8>) -> Bus {
        let mut rom = bios;
        rom.resize(BIOS_SIZE, 0);
        Bus {
            ram: vec![0; RAM_SIZE],
            bios: rom,
            scratch: vec![0; SCRATCH_SIZE],
            iop_ram: vec![0; IOP_RAM_SIZE],
            vu0: Vu::new(0),
            vu1: Vu::new(1),
            vif0: Vif::new(0),
            vif1: Vif::new(1),
            gif: Gif::new(),
            dmac: Dmac::new(),
            ipu: Ipu::new(),
            tlb: Tlb::new(),
            io: Io::new(),
            iop_scratch: vec![0; IOP_SCRATCH_SIZE],
            iop_io: IopIo::new(),
            sif: Sif::new(),
            touched: false,
        }
    }

    /// Turn a physical address into the thing it points at.
    fn target(phys: u32) -> Target {
        match phys {
            0x0000_0000..=0x01FF_FFFF => Target::Ram(phys as usize),
            0x1100_0000..=0x1100_FFFF => {
                let at = (phys - 0x1100_0000) as usize;
                Target::VuMem(at >> 14, at & 0x3FFF)
            }
            0x1C00_0000..=0x1C1F_FFFF => Target::IopRam((phys - 0x1C00_0000) as usize),
            // The EE sees the CDVD drive's registers at the same address the IOP does: the
            // BIOS's EE kernel reads N command status (0x1F40_2005, its bit 4) while it starts
            // up, and OSDSYS reads the disc type (0x1F40_200F) straight from here to decide
            // whether there's a disc to start (seen on the BIOS; a 0 there means "no disc",
            // and the menu comes up instead of the game)
            0x1F40_2000..=0x1F40_20FF => Target::Cdvd(phys),
            0x1FC0_0000..=0x1FFF_FFFF => Target::Bios((phys - 0x1FC0_0000) as usize),
            // (the scratchpad's made-up physical address: see `ee/tlb.rs`)
            0x7000_0000..=0x7000_3FFF => Target::Scratch((phys & 0x3FFF) as usize),
            _ => Target::Io(phys),
        }
    }

    /// Where a virtual address points, for tools, tests and loaders (the CPU itself uses
    /// `Ee::translate`, which takes TLB exceptions): KSEG0/KSEG1 as fixed, the rest through
    /// the TLB as it is now, and if the TLB doesn't map it, the layout the PS2 kernel sets up
    /// (0x0000_0000 = as-is, 0x2000_0000 and 0x3000_0000 = RAM again, 0x7000_0000 = scratchpad).
    pub fn debug_phys(&self, vaddr: u32) -> u32 {
        if vaddr >> 30 == 2 { return vaddr & 0x1FFF_FFFF; }
        let e = self.tlb.map[(vaddr >> 12) as usize];
        if e & crate::ee::tlb::VALID != 0 { return (e & !0xFFF) | (vaddr & 0xFFF); }
        match vaddr {
            0x0000_0000..=0x1FFF_FFFF => vaddr,
            0x2000_0000..=0x3FFF_FFFF => vaddr & 0x0FFF_FFFF,
            0x7000_0000..=0x7FFF_FFFF => crate::ee::tlb::SCRATCH_PHYS | (vaddr & 0x3FFF),
            _ => vaddr,
        }
    }

    /// Read `N` bytes (1, 2, 4, 8 or 16) at a physical address, little-endian, as a u128.
    /// The caller has already checked the address is lined up to `N`.
    pub fn read_phys<const N: usize>(&mut self, phys: u32) -> u128 {
        let mem = |m: &[u8], at: usize| {
            let mut b = [0u8; 16];
            b[..N].copy_from_slice(&m[at..at + N]);
            u128::from_le_bytes(b)
        };
        match Bus::target(phys) {
            Target::Ram(a) => mem(&self.ram, a),
            Target::Scratch(a) => mem(&self.scratch, a),
            Target::Bios(a) => mem(&self.bios, a),
            Target::IopRam(a) => mem(&self.iop_ram, a),
            Target::VuMem(m, a) => { let v = self.vu_mem(m); mem(v, a & (v.len() - 1)) }
            Target::Cdvd(p) => {
                let v = (0..N).fold(0u128, |v, i| v | (self.iop_io.cdvd.read8(p + i as u32) as u128) << (8 * i));
                self.io.last = Some(Access { write: false, addr: p, value: v as u32 });
                v
            }
            Target::Io(p) => {
                if !Bus::quiet_read(p) { self.touched = true; }
                // registers are 32 bits wide: wider reads are several 32-bit reads in a row,
                // narrower ones take their bytes out of the 32-bit register they're in
                if N >= 4 {
                    (0..N / 4).fold(0u128, |v, i| v | (self.ee_reg_read(p + 4 * i as u32) as u128) << (32 * i))
                } else {
                    let word = self.ee_reg_read(p & !3);
                    ((word >> (8 * (p & 3))) as u128) & ((1u128 << (8 * N)) - 1)
                }
            }
        }
    }

    fn read<const N: usize>(&mut self, vaddr: u32) -> u128 { self.read_phys::<N>(self.debug_phys(vaddr)) }

    fn write<const N: usize>(&mut self, vaddr: u32, value: u128) { self.write_phys::<N>(self.debug_phys(vaddr), value) }

    /// Write `N` bytes at a physical address.
    pub fn write_phys<const N: usize>(&mut self, phys: u32, value: u128) {
        let bytes = value.to_le_bytes();
        match Bus::target(phys) {
            Target::Ram(a) => self.ram[a..a + N].copy_from_slice(&bytes[..N]),
            Target::Scratch(a) => self.scratch[a..a + N].copy_from_slice(&bytes[..N]),
            Target::IopRam(a) => self.iop_ram[a..a + N].copy_from_slice(&bytes[..N]),
            Target::VuMem(m, a) => {
                let v = self.vu_mem(m);
                let a = a & (v.len() - 1);
                v[a..a + N].copy_from_slice(&bytes[..N]);
            }
            Target::Bios(a) => self.io.note_rom_write(0x1FC0_0000 + a as u32, value as u32),
            Target::Cdvd(p) => {
                self.io.last = Some(Access { write: true, addr: p, value: value as u32 });
                for (i, &b) in bytes[..N].iter().enumerate() { self.iop_io.cdvd.write8(p + i as u32, b); }
            }
            Target::Io(p) => {
                self.touched = true;
                if N >= 4 {
                    for i in 0..N / 4 {
                        self.ee_reg_write(p + 4 * i as u32, (value >> (32 * i)) as u32);
                    }
                } else if Sif::ee_owns(p) || Dmac::owns(p) {
                    let shift = 8 * (p & 3);
                    let mask = if N == 1 { 0xFF } else { 0xFFFF } << shift;
                    let old = self.ee_reg_read(p & !3);
                    self.ee_reg_write(p & !3, (old & !mask) | ((value as u32) << shift) & mask);
                } else {
                    self.io.write_narrow(p, value as u32, N as u32);
                }
            }
        }
    }

    /// An EE hardware register: the SIF's go to the SIF; the VIFs', the GIF's and the DMAC's
    /// to them; the rest to `io.rs`.
    fn ee_reg_read(&mut self, p: u32) -> u32 {
        if let Some(value) = self.vif_gif_read(p) {
            self.io.last = Some(Access { write: false, addr: p, value });
            return value;
        }
        if Sif::ee_owns(p) {
            let value = self.sif.ee_read(p);
            self.io.last = Some(Access { write: false, addr: p, value });
            value
        } else {
            self.io.read32(p)
        }
    }

    fn ee_reg_write(&mut self, p: u32, value: u32) {
        if self.vif_gif_write(p, value) {
            self.io.last = Some(Access { write: true, addr: p, value });
            return;
        }
        if Sif::ee_owns(p) {
            self.io.last = Some(Access { write: true, addr: p, value });
            self.sif.ee_write(p, value);
        } else {
            self.io.write32(p, value);
        }
    }

    /// One of the four VU memories, by number (see `Target::VuMem`).
    fn vu_mem(&mut self, which: usize) -> &mut Vec<u8> {
        match which {
            0 => &mut self.vu0.code,
            1 => &mut self.vu0.data,
            2 => &mut self.vu1.code,
            _ => &mut self.vu1.data,
        }
    }

    /// Let one EE clock cycle pass for the vector units (they run at the EE's speed), the
    /// VIFs feeding them and the DMA controller (at half that speed).
    /// VU0 can see VU1's registers, so it gets VU1 handed to it.
    pub fn tick_vus(&mut self) {
        if self.vu0.running {
            let vu1 = &mut self.vu1;
            self.vu0.tick(&mut Some(vu1));
        }
        if self.vu1.running {
            self.vu1.tick(&mut None);
        }
        // XGKICK: VU1 sends a GS packet to the GIF (PATH1), when the GIF is free
        while !self.vu1.gif_kicks.is_empty() && self.gif.free_for(1) {
            let at = self.vu1.gif_kicks.remove(0);
            self.gif.kick(&self.vu1.data, at);
        }
        if !self.vif0.fifo.is_empty() { self.vif0.run(&mut self.vu0, &mut self.gif); }
        if !self.vif1.fifo.is_empty() { self.vif1.run(&mut self.vu1, &mut self.gif); }
        self.tick_dmac();
        // (one look at all of them first: they're almost never set)
        if !(self.vu0.interrupt | self.vu1.interrupt | self.vif0.interrupt | self.vif1.interrupt | self.gif.gs.irq | self.ipu.irq) {
            return;
        }
        // a D or T bit stopping a program interrupts the EE (INTC 6 = VU0, 7 = VU1), and so
        // does a VIFcode with its interrupt bit (INTC 4 = VIF0, 5 = VIF1)
        if std::mem::take(&mut self.vu0.interrupt) { self.io.intc_stat |= 1 << 6; }
        if std::mem::take(&mut self.vu1.interrupt) { self.io.intc_stat |= 1 << 7; }
        if std::mem::take(&mut self.vif0.interrupt) { self.io.intc_stat |= 1 << 4; }
        if std::mem::take(&mut self.vif1.interrupt) { self.io.intc_stat |= 1 << 5; }
        // the GS: SIGNAL, FINISH, VSYNC... (INTC 0)
        if std::mem::take(&mut self.gif.gs.irq) { self.io.intc_stat |= 1; }
        // the IPU finishing a command (INTC 8)
        if std::mem::take(&mut self.ipu.irq) { self.io.intc_stat |= 1 << 8; }
    }

    /// Reading this EE register changes nothing the devices next to the EE care about (so it
    /// doesn't count as `touched`): the timers, INTC, the DMAC's registers, IPU_CMD / IPU_CTRL /
    /// IPU_BP / IPU_TOP, the GIF's and VIFs' registers, the SIF's, and the GS's privileged ones.
    /// Programs sit in loops reading these. (The FIFOs aren't here: reading the IPU's output
    /// FIFO lets the IPU carry on.) A read that gets a side effect on a device has to come
    /// out of this list.
    fn quiet_read(p: u32) -> bool {
        matches!(p, 0x1000_0000..=0x1000_203F | 0x1000_3000..=0x1000_30FF | 0x1000_3800..=0x1000_3FFF
            | 0x1000_8000..=0x1000_E0FF | 0x1000_F000..=0x1000_F01F | 0x1000_F200..=0x1000_F2FF | 0x1000_F520
            | 0x1200_0000..=0x1200_1FFF)
    }

    /// Is there nothing for `tick_vus` to do but let the clock pass? (No micro program running,
    /// nothing in the VIFs' FIFOs, no XGKICK waiting, and the DMAC idle.) That stays true
    /// until the EE touches a register (`touched`) or the IOP side moves something.
    pub fn devices_idle(&self) -> bool { self.vus_idle() && self.dmac_idle() }

    /// The cheap part of `devices_idle`.
    #[inline]
    pub fn vus_idle(&self) -> bool {
        !self.vu0.running && !self.vu1.running && self.vu1.gif_kicks.is_empty()
            && self.vif0.fifo.is_empty() && self.vif1.fifo.is_empty()
    }

    /// `tick_vus` while `devices_idle`: exactly what it does then (the DMAC's clock goes by).
    #[inline]
    pub fn tick_vus_idle(&mut self) { self.tick_dmac_idle(); }

    /// The GIF's registers (0x1000_3000), the VIFs' (0x1000_3800 / 0x1000_3C00), their FIFOs
    /// (0x1000_4000 / 0x1000_5000 / 0x1000_6000) and the DMAC.
    fn vif_gif_read(&mut self, p: u32) -> Option<u32> {
        Some(match p {
            0x1000_3000..=0x1000_30FF => self.gif.read(p),
            0x1200_0000..=0x1200_1FFF => self.gif.gs.priv_read32(p - 0x1200_0000),
            0x1000_3800..=0x1000_3BFF => self.vif0.read(p, &self.vu0),
            0x1000_3C00..=0x1000_3FFF => self.vif1.read(p, &self.vu1),
            // the FIFOs can't be read (VIF1's can, for reading back from the GS: nothing there)
            0x1000_4000..=0x1000_6FFF => 0,
            _ if Dmac::owns(p) => self.dmac.read(p),
            _ if Ipu::owns(p) => self.ipu.read32(p),
            _ => return None,
        })
    }

    fn vif_gif_write(&mut self, p: u32, v: u32) -> bool {
        match p {
            0x1000_3000..=0x1000_30FF => self.gif.write(p, v),
            0x1200_0000..=0x1200_1FFF => self.gif.gs.priv_write32(p - 0x1200_0000, v),
            0x1000_3800..=0x1000_3BFF => self.vif0.write(p, v),
            0x1000_3C00..=0x1000_3FFF => self.vif1.write(p, v),
            0x1000_4000..=0x1000_4FFF => self.vif0.fifo_write32(p, v),
            0x1000_5000..=0x1000_5FFF => self.vif1.fifo_write32(p, v),
            0x1000_6000..=0x1000_6FFF => self.gif.fifo_write32(p, v),
            _ if Dmac::owns(p) => self.dmac.write(p, v),
            _ if Ipu::owns(p) => self.ipu.write32(p, v),
            _ => return false,
        }
        true
    }

    pub fn read8(&mut self, a: u32) -> u8 { self.read::<1>(a) as u8 }
    pub fn read16(&mut self, a: u32) -> u16 { self.read::<2>(a) as u16 }
    pub fn read32(&mut self, a: u32) -> u32 { self.read::<4>(a) as u32 }
    pub fn read64(&mut self, a: u32) -> u64 { self.read::<8>(a) as u64 }
    pub fn read128(&mut self, a: u32) -> u128 { self.read::<16>(a) }
    pub fn write8(&mut self, a: u32, v: u8) { self.write::<1>(a, v as u128) }
    pub fn write16(&mut self, a: u32, v: u16) { self.write::<2>(a, v as u128) }
    pub fn write32(&mut self, a: u32, v: u32) { self.write::<4>(a, v as u128) }
    pub fn write64(&mut self, a: u32, v: u64) { self.write::<8>(a, v as u128) }
    pub fn write128(&mut self, a: u32, v: u128) { self.write::<16>(a, v) }
}

// ---- the IOP's memory map -----------------------------------------------------------------
//
// The IOP has no TLB: KUSEG (0x0000_0000), KSEG0 (0x8000_0000) and KSEG1 (0xA000_0000) are all
// windows onto the same physical addresses, and KSEG2 (0xC000_0000 up) holds only the cache
// control register at 0xFFFE_0130.
//
// | Physical address | What lives there |
// | --- | --- |
// | 0x0000_0000 | IOP RAM, 2 MB, repeated 4 times up to 8 MB |
// | 0x1D00_0000 | SIF registers (see `sif.rs`) |
// | 0x1F80_0000 | Scratchpad, 1 KB |
// | 0x1F80_1000 | Hardware registers (see `iop/io.rs`), plus CDVD at 0x1F40_2000, SPU2 at 0x1F90_0000 |
// | 0x1FC0_0000 | BIOS ROM, 4 MB (the same ROM the EE boots from) |

enum IopTarget {
    Ram(usize),
    Scratch(usize),
    Bios(usize),
    Sif(u32),
    Io(u32),
}

impl Bus {
    fn iop_target(vaddr: u32) -> IopTarget {
        let phys = if vaddr >= 0xC000_0000 { vaddr } else { vaddr & 0x1FFF_FFFF };
        match phys {
            0x0000_0000..=0x007F_FFFF => IopTarget::Ram(phys as usize & (IOP_RAM_SIZE - 1)),
            0x1D00_0000..=0x1D00_00FF => IopTarget::Sif(phys),
            0x1F80_0000..=0x1F80_03FF => IopTarget::Scratch(phys as usize & (IOP_SCRATCH_SIZE - 1)),
            0x1FC0_0000..=0x1FFF_FFFF => IopTarget::Bios((phys - 0x1FC0_0000) as usize),
            _ => IopTarget::Io(phys),
        }
    }

    fn iop_read<const N: usize>(&mut self, vaddr: u32) -> u32 {
        let mem = |m: &[u8], at: usize| {
            let mut b = [0u8; 4];
            b[..N].copy_from_slice(&m[at..at + N]);
            u32::from_le_bytes(b)
        };
        match Bus::iop_target(vaddr) {
            IopTarget::Ram(a) => mem(&self.iop_ram, a),
            IopTarget::Scratch(a) => mem(&self.iop_scratch, a),
            IopTarget::Bios(a) => mem(&self.bios, a),
            IopTarget::Sif(p) => {
                let v = self.sif.iop_read(p & !3) >> (8 * (p & 3));
                self.iop_io.last = Some(crate::iop::io::Access { write: false, addr: p, value: v });
                v
            }
            IopTarget::Io(p) => self.iop_io.read(p, N as u32),
        }
    }

    fn iop_write<const N: usize>(&mut self, vaddr: u32, value: u32) {
        let bytes = value.to_le_bytes();
        match Bus::iop_target(vaddr) {
            IopTarget::Ram(a) => self.iop_ram[a..a + N].copy_from_slice(&bytes[..N]),
            IopTarget::Scratch(a) => self.iop_scratch[a..a + N].copy_from_slice(&bytes[..N]),
            IopTarget::Bios(_) => {}
            IopTarget::Sif(p) => {
                self.iop_io.last = Some(crate::iop::io::Access { write: true, addr: p, value });
                self.sif.iop_write(p & !3, value << (8 * (p & 3)));
            }
            IopTarget::Io(p) => {
                self.iop_io.write(p, value, N as u32);
                if self.iop_io.dma_kicked != 0 { self.iop_dma_started(); }
                if std::mem::take(&mut self.iop_io.sio2_out_ready) { self.sio2_out_dma(); }
            }
        }
    }

    pub fn iop_read8(&mut self, a: u32) -> u8 { self.iop_read::<1>(a) as u8 }
    pub fn iop_read16(&mut self, a: u32) -> u16 { self.iop_read::<2>(a) as u16 }
    pub fn iop_read32(&mut self, a: u32) -> u32 { self.iop_read::<4>(a) }

    /// The IOP reading its next instruction (at a word-aligned `a`): `iop_read32`, with the
    /// usual case, IOP RAM, read straight from there.
    #[inline]
    pub fn iop_fetch(&mut self, a: u32) -> u32 {
        let phys = if a >= 0xC000_0000 { a } else { a & 0x1FFF_FFFF };
        if phys <= 0x007F_FFFF {
            let at = phys as usize & (IOP_RAM_SIZE - 1);
            return u32::from_le_bytes(self.iop_ram[at..at + 4].try_into().unwrap());
        }
        self.iop_read32(a)
    }
    pub fn iop_write8(&mut self, a: u32, v: u8) { self.iop_write::<1>(a, v as u32) }
    pub fn iop_write16(&mut self, a: u32, v: u16) { self.iop_write::<2>(a, v as u32) }
    pub fn iop_write32(&mut self, a: u32, v: u32) { self.iop_write::<4>(a, v) }

    /// An IOP DMA channel was just started.
    ///
    /// SIF0/SIF1 (9 and 10) run in `sif.rs`, a bit at a time, as both sides are ready.
    /// OTC (6) is simple enough to do right here: it fills RAM with an empty linked list
    /// (each word points at the one before it; the last one says 0xFFFFFF, "end").
    /// SIO2in (11) hands its bytes to SIO2 straight away; SIO2out (12) waits for the SIO2
    /// transfer to finish (see `sio2_out_dma`).
    /// The rest belong to devices GS2 doesn't have yet (CDVD, SPU2, DEV9, ...): they
    /// finish at once without moving anything, and say so in the log.
    fn iop_dma_started(&mut self) {
        let kicked = std::mem::take(&mut self.iop_io.dma_kicked);
        for ch in 0..13 {
            if kicked & (1 << ch) == 0 { continue; }
            match ch {
                9 | 10 => self.sif.reset_iop_channel(ch),
                // CDVD: collects sectors from the drive's buffer as they're read (`cdvd_dma`)
                3 => {}
                11 => {
                    self.iop_io.sio2.dma_block = (self.iop_io.dma.bcr[11] & 0xFFFF) as usize * 4;
                    for a in self.iop_dma_block_addresses(11) {
                        let w = u32::from_le_bytes(self.iop_ram[a..a + 4].try_into().unwrap());
                        self.iop_io.sio2.fifo_in.extend(w.to_le_bytes());
                    }
                    self.iop_io.dma_done(11);
                    // the transfer may have been waiting for these bytes
                    self.iop_io.sio2.try_transfer();
                    if std::mem::take(&mut self.iop_io.sio2.finished) {
                        self.iop_io.raise(crate::iop::io::IRQ_SIO2);
                        self.iop_io.sio2_out_ready = true;
                    }
                }
                // SIO2out: an answer may already be waiting
                12 => if !self.iop_io.sio2.fifo_out.is_empty() { self.sio2_out_dma(); },
                // SPU2 core 0 / core 1: CHCR bit 0 = from RAM to the SPU2
                4 | 7 => {
                    let core = if ch == 4 { 0 } else { 1 };
                    let addrs = self.iop_dma_block_addresses(ch);
                    let end = (self.iop_io.dma.madr[ch] + 4 * addrs.len() as u32) & 0x00FF_FFFF;
                    if self.iop_io.dma.chcr[ch] & 1 != 0 {
                        let words = addrs.iter().flat_map(|&a| [
                            u16::from_le_bytes([self.iop_ram[a], self.iop_ram[a + 1]]),
                            u16::from_le_bytes([self.iop_ram[a + 2], self.iop_ram[a + 3]]),
                        ]).collect();
                        self.iop_io.spu2.dma_write(core, words, end);
                    } else {
                        let words = self.iop_io.spu2.dma_read(core, addrs.len() * 2, end);
                        for (i, &a) in addrs.iter().enumerate() {
                            self.iop_ram[a..a + 2].copy_from_slice(&words[2 * i].to_le_bytes());
                            self.iop_ram[a + 2..a + 4].copy_from_slice(&words[2 * i + 1].to_le_bytes());
                        }
                    }
                }
                6 => {
                    let d = &self.iop_io.dma;
                    let mut addr = d.madr[6];
                    let count = match d.bcr[6] & 0xFFFF { 0 => 0x1_0000, n => n };
                    for i in 0..count {
                        let v = if i == count - 1 { 0x00FF_FFFF } else { addr.wrapping_sub(4) & 0x00FF_FFFF };
                        let a = addr as usize & (IOP_RAM_SIZE - 1) & !3;
                        self.iop_ram[a..a + 4].copy_from_slice(&v.to_le_bytes());
                        addr = addr.wrapping_sub(4);
                    }
                    self.iop_io.dma_done(6);
                }
                _ => {
                    self.iop_io.note_dropped_dma(ch);
                    self.iop_io.dma_done(ch);
                }
            }
        }
    }
}

impl Bus {
    /// The RAM offsets of every word an IOP DMA channel in block mode will move
    /// (BCR: bits 0-15 = words per block, bits 16-31 = how many blocks).
    fn iop_dma_block_addresses(&self, ch: usize) -> Vec<usize> {
        let d = &self.iop_io.dma;
        let size = d.bcr[ch] & 0xFFFF;
        let blocks = (d.bcr[ch] >> 16).max(1);
        let start = d.madr[ch];
        (0..size * blocks).map(|i| (start.wrapping_add(4 * i) as usize) & (IOP_RAM_SIZE - 1) & !3).collect()
    }

    /// IOP DMA channel 3 (CDVD): move whole blocks out of the drive's buffer as they arrive
    /// (BCR: bits 0-15 = words per block, bits 16-31 = blocks).
    pub fn cdvd_dma(&mut self) {
        let d = &self.iop_io.dma;
        if d.chcr[3] & crate::iop::io::CHCR_START == 0 || !self.iop_io.dma_allowed(3) { return; }
        let words = (d.bcr[3] & 0xFFFF).max(1) as usize;
        loop {
            let blocks = self.iop_io.dma.bcr[3] >> 16;
            if blocks == 0 {
                self.iop_io.dma_done(3);
                return;
            }
            if self.iop_io.cdvd.buffer.len() < words * 4 { return; }
            let mut a = self.iop_io.dma.madr[3];
            for _ in 0..words * 4 {
                let b = self.iop_io.cdvd.buffer.pop_front().unwrap();
                self.iop_ram[a as usize & (IOP_RAM_SIZE - 1)] = b;
                a = a.wrapping_add(1);
            }
            self.iop_io.dma.madr[3] = a & 0x00FF_FFFF;
            self.iop_io.dma.bcr[3] = (blocks - 1) << 16 | (words as u32);
        }
    }

    /// An SIO2 transfer finished: if SIO2out (DMA channel 12) is waiting, give it the answer.
    fn sio2_out_dma(&mut self) {
        if self.iop_io.dma.chcr[12] & crate::iop::io::CHCR_START == 0 { return; }
        for a in self.iop_dma_block_addresses(12) {
            if self.iop_io.sio2.fifo_out.is_empty() { break; }
            let bytes: Vec<u8> = (0..4).map(|_| self.iop_io.sio2.fifo_out.pop_front().unwrap_or(0xFF)).collect();
            self.iop_ram[a..a + 4].copy_from_slice(&bytes);
        }
        self.iop_io.dma_done(12);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kseg0_kseg1_and_kuseg_all_see_the_same_ram() {
        let mut bus = Bus::new(vec![]);
        bus.write32(0x8000_1000, 0x1234_5678);
        assert_eq!(bus.read32(0xA000_1000), 0x1234_5678);
        assert_eq!(bus.read32(0x0000_1000), 0x1234_5678);
        assert_eq!(bus.read32(0x2000_1000), 0x1234_5678);
        assert_eq!(bus.read32(0x3000_1000), 0x1234_5678);
        assert_eq!(bus.read8(0x8000_1001), 0x56);
        assert_eq!(bus.read16(0x8000_1002), 0x1234);
    }

    #[test]
    fn bios_is_at_the_reset_address_and_cant_be_written() {
        let mut rom = vec![0u8; 16];
        rom[..4].copy_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
        let mut bus = Bus::new(rom);
        assert_eq!(bus.read32(0xBFC0_0000), 0xDEAD_BEEF);
        assert_eq!(bus.read32(0x9FC0_0000), 0xDEAD_BEEF);
        bus.write32(0xBFC0_0000, 0);
        assert_eq!(bus.read32(0xBFC0_0000), 0xDEAD_BEEF);
    }

    #[test]
    fn scratchpad_is_its_own_memory_and_wraps_at_16k() {
        let mut bus = Bus::new(vec![]);
        bus.write128(0x7000_0010, 0x0011_2233_4455_6677_8899_AABB_CCDD_EEFF);
        assert_eq!(bus.read128(0x7000_0010), 0x0011_2233_4455_6677_8899_AABB_CCDD_EEFF);
        assert_eq!(bus.read64(0x7000_4010), 0x8899_AABB_CCDD_EEFF);
        assert_eq!(bus.read32(0x8000_0010), 0, "scratchpad isn't RAM");
    }
}

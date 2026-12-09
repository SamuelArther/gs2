//! The EE's memory map: where every address the EE CPU uses actually goes.
//!
//! The CPU uses "virtual" addresses. Most of the time those are just a window onto the
//! "physical" addresses below (the BIOS runs in KSEG0/KSEG1, which are fixed windows):
//!
//! | Physical address | What lives there |
//! | --- | --- |
//! | 0x0000_0000 | Main RAM (RDRAM), 32 MB |
//! | 0x1000_0000 | EE hardware registers: timers, DMA, interrupts, ... (see `io.rs`) |
//! | 0x1100_0000 | VU0/VU1 code and data memory |
//! | 0x1200_0000 | GS privileged registers (see `io.rs`) |
//! | 0x1C00_0000 | The IOP's 2 MB of RAM (the EE can peek at it) |
//! | 0x1FC0_0000 | BIOS ROM, 4 MB |
//!
//! Plus the scratchpad: 16 KB of super fast RAM inside the EE, at virtual 0x7000_0000.

use crate::io::Io;

pub const RAM_SIZE: usize = 32 * 1024 * 1024;
pub const BIOS_SIZE: usize = 4 * 1024 * 1024;
pub const SCRATCH_SIZE: usize = 16 * 1024;
pub const IOP_RAM_SIZE: usize = 2 * 1024 * 1024;
pub const VU_MEM_SIZE: usize = 64 * 1024;

/// Where a virtual address really points.
enum Target {
    Ram(usize),
    Scratch(usize),
    Bios(usize),
    IopRam(usize),
    VuMem(usize),
    /// Hardware registers, or a hole nothing is wired to: `io.rs` deals with both.
    Io(u32),
}

pub struct Bus {
    pub ram: Vec<u8>,
    pub bios: Vec<u8>,
    pub scratch: Vec<u8>,
    pub iop_ram: Vec<u8>,
    pub vu_mem: Vec<u8>,
    pub io: Io,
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
            vu_mem: vec![0; VU_MEM_SIZE],
            io: Io::new(),
        }
    }

    /// Turn a virtual address into the thing it points at.
    ///
    /// The real EE has a TLB (a little table the kernel fills in) for the "mapped" parts of the
    /// address space. GS2 doesn't have a TLB yet, so for those parts it uses the same layout the
    /// PS2 kernel sets up: 0x0000_0000 = RAM and registers as-is, 0x2000_0000 and 0x3000_0000 =
    /// RAM again (the "uncached" windows), 0x7000_0000 = scratchpad.
    fn target(vaddr: u32) -> Target {
        let phys = match vaddr {
            // KSEG0 and KSEG1: fixed windows onto physical memory (cached / uncached)
            0x8000_0000..=0xBFFF_FFFF => vaddr & 0x1FFF_FFFF,
            0x7000_0000..=0x7FFF_FFFF => return Target::Scratch((vaddr as usize) & (SCRATCH_SIZE - 1)),
            0x0000_0000..=0x1FFF_FFFF => vaddr,
            0x2000_0000..=0x3FFF_FFFF => vaddr & 0x0FFF_FFFF,
            // KSEG2/KSEG3 and the rest of KUSEG: only reachable through the TLB
            _ => return Target::Io(vaddr),
        };
        match phys {
            0x0000_0000..=0x01FF_FFFF => Target::Ram(phys as usize),
            0x1100_0000..=0x1100_FFFF => Target::VuMem((phys - 0x1100_0000) as usize),
            0x1C00_0000..=0x1C1F_FFFF => Target::IopRam((phys - 0x1C00_0000) as usize),
            0x1FC0_0000..=0x1FFF_FFFF => Target::Bios((phys - 0x1FC0_0000) as usize),
            _ => Target::Io(phys),
        }
    }

    /// Read `N` bytes (1, 2, 4, 8 or 16) at a virtual address, little-endian, as a u128.
    /// The caller has already checked the address is lined up to `N`.
    fn read<const N: usize>(&mut self, vaddr: u32) -> u128 {
        let mem = |m: &[u8], at: usize| {
            let mut b = [0u8; 16];
            b[..N].copy_from_slice(&m[at..at + N]);
            u128::from_le_bytes(b)
        };
        match Bus::target(vaddr) {
            Target::Ram(a) => mem(&self.ram, a),
            Target::Scratch(a) => mem(&self.scratch, a),
            Target::Bios(a) => mem(&self.bios, a),
            Target::IopRam(a) => mem(&self.iop_ram, a),
            Target::VuMem(a) => mem(&self.vu_mem, a),
            Target::Io(p) => {
                // registers are 32 bits wide: wider reads are several 32-bit reads in a row,
                // narrower ones take their bytes out of the 32-bit register they're in
                if N >= 4 {
                    (0..N / 4).fold(0u128, |v, i| v | (self.io.read32(p + 4 * i as u32) as u128) << (32 * i))
                } else {
                    let word = self.io.read32(p & !3);
                    ((word >> (8 * (p & 3))) as u128) & ((1u128 << (8 * N)) - 1)
                }
            }
        }
    }

    fn write<const N: usize>(&mut self, vaddr: u32, value: u128) {
        let bytes = value.to_le_bytes();
        match Bus::target(vaddr) {
            Target::Ram(a) => self.ram[a..a + N].copy_from_slice(&bytes[..N]),
            Target::Scratch(a) => self.scratch[a..a + N].copy_from_slice(&bytes[..N]),
            Target::IopRam(a) => self.iop_ram[a..a + N].copy_from_slice(&bytes[..N]),
            Target::VuMem(a) => self.vu_mem[a..a + N].copy_from_slice(&bytes[..N]),
            Target::Bios(a) => self.io.note_rom_write(0x1FC0_0000 + a as u32, value as u32),
            Target::Io(p) => {
                if N >= 4 {
                    for i in 0..N / 4 {
                        self.io.write32(p + 4 * i as u32, (value >> (32 * i)) as u32);
                    }
                } else {
                    self.io.write_narrow(p, value as u32, N as u32);
                }
            }
        }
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

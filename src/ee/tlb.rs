//! The EE's TLB: 48 entries that map virtual pages to physical ones, for every part of the
//! address space except KSEG0 and KSEG1 (0x8000_0000 to 0xBFFF_FFFF, which are fixed windows).
//!
//! Each entry (R5900 manual, chapter on the MMU) maps a *pair* of pages:
//!
//! | Register | Bits | What |
//! | --- | --- | --- |
//! | PageMask | 13-24 | page size: 0 = 4 KB, 0x3 = 16 KB, 0xF = 64 KB, 0x3F = 256 KB, 0xFF = 1 MB, 0x3FF = 4 MB, 0xFFF = 16 MB |
//! | EntryHi | 13-31 VPN2, 0-7 ASID | the virtual address of the pair, and which process it's for |
//! | EntryLo0 / EntryLo1 | 6-25 PFN, 3-5 C, 2 D, 1 V, 0 G | the even / odd page: physical frame, cache mode, writable, valid, global |
//! | EntryLo0 | 31 S | the R5900's extra: this entry maps the 16 KB scratchpad, not memory (all 16 KB, from EntryHi's 16 KB boundary) |
//!
//! An entry matches when VPN2 matches and either both G bits are set or its ASID is the current
//! one (EntryHi's). A load or store that matches nothing takes a "TLB refill" exception (its own
//! vector, +0x000); one that matches an entry with V = 0 takes a TLB invalid exception (+0x180);
//! a store to a page with D = 0 takes a TLB modified exception.
//!
//! Looking through 48 entries on every memory access would be slow, so GS2 keeps a flat table
//! with one word per 4 KB virtual page (a million of them) saying what that page maps to, and
//! fills it in again whenever the TLB changes (the kernel sets it up once at start-up, and
//! games only now and then).
//!
//! The scratchpad isn't at any physical address, so GS2 gives it a made-up one nothing else
//! uses: 0x7000_0000 (see `bus.rs`).

use super::cop0::TlbEntry;

/// Table entry bits: bits 12-31 are the physical page.
pub const MATCHED: u32 = 1 << 0;
pub const VALID: u32 = 1 << 1;
pub const DIRTY: u32 = 1 << 2;

/// The made-up physical address of the scratchpad.
pub const SCRATCH_PHYS: u32 = 0x7000_0000;

pub struct Tlb {
    /// one entry per 4 KB virtual page
    pub map: Vec<u32>,
    /// goes up every time the table is filled in again (so anything remembered from it can
    /// tell it's out of date)
    pub generation: u64,
}

impl Default for Tlb {
    fn default() -> Self { Tlb::new() }
}

impl Tlb {
    pub fn new() -> Tlb { Tlb { map: vec![0; 1 << 20], generation: 0 } }

    /// Fill the table in again from the 48 entries, for address space `asid`.
    pub fn rebuild(&mut self, entries: &[TlbEntry], asid: u32) {
        self.generation += 1;
        self.map.fill(0);
        // if two entries overlap (which software shouldn't do) the lower-numbered one wins
        for e in entries.iter().rev() {
            let global = e.entrylo0 & e.entrylo1 & 1 != 0;
            if !global && e.entryhi & 0xFF != asid & 0xFF { continue; }
            let flags0 = MATCHED | (e.entrylo0 & 6);
            if e.entrylo0 >> 31 != 0 {
                // the scratchpad: always the whole 16 KB, whatever PageMask says (the BIOS
                // sets this entry up with PageMask = 0 and puts its stack at the top of it)
                let base = e.entryhi & !0x3FFF;
                for n in 0..4u32 {
                    let v = base + (n << 12);
                    if (0x8000_0000..0xC000_0000).contains(&v) { continue; }
                    self.map[(v >> 12) as usize] = (SCRATCH_PHYS + (n << 12)) | flags0;
                }
                continue;
            }
            let mask = e.pagemask & 0x01FF_E000;
            let page = (mask | 0x1FFF) / 2 + 1; // bytes in each of the two pages
            let base = e.entryhi & !(mask | 0x1FFF);
            for (half, lo) in [e.entrylo0, e.entrylo1].into_iter().enumerate() {
                let vstart = base.wrapping_add(half as u32 * page);
                let pstart = ((lo >> 6) & 0xF_FFFF) << 12 & !(page - 1);
                let flags = MATCHED | (lo & 6);
                for n in 0..page >> 12 {
                    let v = vstart.wrapping_add(n << 12);
                    // KSEG0/KSEG1 never go through the TLB
                    if (0x8000_0000..0xC000_0000).contains(&v) { continue; }
                    self.map[(v >> 12) as usize] = pstart.wrapping_add(n << 12) | flags;
                }
            }
        }
    }
}

//! A PS2 memory card (8 MB), as the SIO2 talks to it, and the file system the PS2 keeps on it.
//!
//! **The flash**: 16,384 pages of 512 bytes, each followed by 16 spare bytes (where the
//! memory card driver, MCMAN, keeps error-correcting codes), erased 16 pages (a block) at a
//! time. GS2 keeps the card in that raw layout (528 bytes a page), the usual `.ps2` image.
//!
//! **The protocol** (ps2tek's command list): every exchange starts with 0x81 (it's for a
//! memory card, not the controller on the same port) and a command byte; the card answers
//! those two bytes with 0x00, then the command's own answer, which ends with 0x2B and the
//! "terminator" byte (0x55 until changed):
//!
//! | Command | What it does | Answer after the two 0x00s |
//! |---|---|---|
//! | 0x11 | probe | (zeros) 2B term |
//! | 0x12 | after a write or erase | (zeros) 2B term |
//! | 0x21/0x22/0x23 | set the page to erase/write/read: 4 bytes little-endian + their XOR | (zeros) 2B term |
//! | 0x26 | the card's specs | 2B, page size (2), erase block (2), pages (4), XOR of those 8, term |
//! | 0x27 | set the terminator | 00 2B term (the new one) |
//! | 0x28 | get the terminator | 2B term term |
//! | 0x42 | write n bytes (n, then the data) where the page address points, and move on | 00 2B, n zeros, XOR of the data, term |
//! | 0x43 | read n bytes | 00 2B, the data, its XOR, term |
//! | 0x81 | end of a read or write | (zeros) 2B term |
//! | 0x82 | erase the 16-page block (to 0xFF) | (zeros) 2B term |
//! | 0xBF | (during detection) | (zeros) 2B term |
//! | 0xF0 | MagicGate authentication steps: some XOR 8 bytes they're sent | see `exchange` |
//! | 0xF3, 0xF7 | more authentication | (zeros) 2B term |
//!
//! GS2's card doesn't check MagicGate authentication; it answers in the right shape.
//!
//! **The file system** (Ross Ridge's "PlayStation 2 Memory Card File System"): a superblock in
//! page 0; clusters of 2 pages; a FAT of 32-bit entries (bit 31 = in use, the rest = the next
//! cluster, 0xFFFFFFFF = the last) reached through an indirect table (the superblock's
//! `ifc_list` points to indirect clusters, which point to the FAT's clusters); directories of
//! 512-byte entries starting with "." and ".."; the last two blocks kept for MCMAN's
//! write-backups; each 128 bytes of a page with a 3-byte Hamming code in the spare area.
//! `Memcard::formatted` makes a card the way a PS2 formats one, so a new card is ready to save
//! on.

use std::path::{Path, PathBuf};

/// Bytes in a page, and in a page with its spare area.
pub const PAGE: usize = 512;
pub const RAW_PAGE: usize = PAGE + 16;
pub const PAGES: usize = 16_384;
pub const BLOCK_PAGES: usize = 16;
/// The size of a raw card image.
pub const SIZE: usize = RAW_PAGE * PAGES;

/// The standard 8 MB card's file system layout.
pub const CLUSTER_PAGES: usize = 2;
pub const CLUSTERS: u32 = (PAGES / CLUSTER_PAGES) as u32;
/// The indirect FAT cluster, the FAT's 32 clusters after it, then the first allocatable
/// cluster (where the root directory starts).
pub const IFC_CLUSTER: u32 = 8;
pub const FAT_CLUSTERS: u32 = 32;
pub const ALLOC_OFFSET: u32 = IFC_CLUSTER + 1 + FAT_CLUSTERS;
/// The last two blocks are MCMAN's backups.
pub const BACKUP_BLOCK1: u32 = (PAGES / BLOCK_PAGES) as u32 - 1;
pub const BACKUP_BLOCK2: u32 = BACKUP_BLOCK1 - 1;
/// Allocatable clusters: up to the backup blocks.
pub const ALLOC_END: u32 = BACKUP_BLOCK2 * (BLOCK_PAGES / CLUSTER_PAGES) as u32 - ALLOC_OFFSET;

/// Directory entry mode bits.
pub const DF_READ: u16 = 0x0001;
pub const DF_WRITE: u16 = 0x0002;
pub const DF_EXECUTE: u16 = 0x0004;
pub const DF_FILE: u16 = 0x0010;
pub const DF_DIRECTORY: u16 = 0x0020;
pub const DF_0400: u16 = 0x0400;
pub const DF_HIDDEN: u16 = 0x2000;
pub const DF_EXISTS: u16 = 0x8000;

/// A FAT entry for a free cluster, and for the last cluster of a file.
pub const FAT_FREE: u32 = 0x7FFF_FFFF;
pub const FAT_LAST: u32 = 0xFFFF_FFFF;

/// The 3 bytes of error-correcting code for 128 bytes of a page: a Hamming code with 6 column
/// (bit-wise) parity bits, the even groups in the low nibble of the first byte and the odd ones
/// in the high nibble, and 7 + 7 line (byte-wise) parity bits for the 128 byte positions (the
/// even groups in the second byte, the odd ones in the third). Stored inverted, so that
/// 128 zero bytes have the code 77 7F 7F.
pub fn ecc(chunk: &[u8]) -> [u8; 3] {
    assert_eq!(chunk.len(), 128);
    let odd = |b: u8| b.count_ones() & 1 == 1;
    let all = chunk.iter().fold(0u8, |x, &b| x ^ b);
    // column groups: bit 0 vs bit 1 of the bit number, bit 1 vs 2, bit 2 vs 3
    let mut column = 0u8;
    for (i, (even, oddm)) in [(0x55u8, 0xAAu8), (0x33, 0xCC), (0x0F, 0xF0)].into_iter().enumerate() {
        if odd(all & even) { column |= 1 << i; }
        if odd(all & oddm) { column |= 0x10 << i; }
    }
    let (mut line_even, mut line_odd) = (0u8, 0u8);
    for (i, &b) in chunk.iter().enumerate() {
        if odd(b) {
            line_even ^= !(i as u8) & 0x7F;
            line_odd ^= i as u8;
        }
    }
    [column ^ 0x77, line_even ^ 0x7F, line_odd ^ 0x7F]
}

/// The spare area for a page's 512 bytes: the four codes, then 4 unused bytes.
pub fn spare(page: &[u8]) -> [u8; 16] {
    let mut s = [0u8; 16];
    for c in 0..4 { s[c * 3..c * 3 + 3].copy_from_slice(&ecc(&page[c * 128..c * 128 + 128])); }
    s
}

/// A time on the card (the 8-byte form: unused, seconds, minutes, hours, day, month, year
/// (16 bits)), in Japan's time zone, as the PS2 keeps them.
pub fn card_time(sec: u8, min: u8, hour: u8, day: u8, month: u8, year: u16) -> [u8; 8] {
    let y = year.to_le_bytes();
    [0, sec, min, hour, day, month, y[0], y[1]]
}

/// Now, as a card time (UTC + 9 hours).
pub fn now() -> [u8; 8] {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) + 9 * 3600;
    let (days, rest) = (secs / 86_400, secs % 86_400);
    // days since 1970-01-01 to a date (the proleptic Gregorian calendar)
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
    let year = (yoe + era * 400 + (month <= 2) as i64) as u16;
    card_time((rest % 60) as u8, (rest / 60 % 60) as u8, (rest / 3600) as u8, day, month, year)
}

/// A 512-byte directory entry.
pub fn dir_entry(mode: u16, length: u32, cluster: u32, dir_entry: u32, time: [u8; 8], name: &str) -> [u8; 512] {
    let mut e = [0u8; 512];
    e[0..2].copy_from_slice(&mode.to_le_bytes());
    e[4..8].copy_from_slice(&length.to_le_bytes());
    e[8..16].copy_from_slice(&time);
    e[0x10..0x14].copy_from_slice(&cluster.to_le_bytes());
    e[0x14..0x18].copy_from_slice(&dir_entry.to_le_bytes());
    e[0x18..0x20].copy_from_slice(&time);
    let n = name.as_bytes();
    e[0x40..0x40 + n.len().min(31)].copy_from_slice(&n[..n.len().min(31)]);
    e
}

pub struct Memcard {
    /// the flash, 528 bytes a page
    pub data: Vec<u8>,
    term: u8,
    /// where the next read or write goes (in raw bytes)
    addr: usize,
    /// the page last set by 0x21-0x23 (an erase takes the block it's in)
    page: usize,
    /// written since it was loaded or saved
    pub dirty: bool,
    /// exchanges answered
    pub commands: u64,
}

impl Default for Memcard {
    fn default() -> Self { Memcard::blank() }
}

impl Memcard {
    /// A card fresh from the factory: unformatted, every byte 0xFF.
    pub fn blank() -> Memcard { Memcard::from_image(vec![0xFF; SIZE]) }

    /// A card from a raw image (528-byte pages; padded or cut to 8 MB of pages).
    pub fn from_image(mut data: Vec<u8>) -> Memcard {
        data.resize(SIZE, 0xFF);
        Memcard { data, term: 0x55, addr: 0, page: 0, dirty: false, commands: 0 }
    }

    /// A freshly formatted card (formatted at `time`), exactly as the PS2's own memory card
    /// driver (MCMAN, run by the BIOS browser's "Format") leaves one: blocks 0-5 programmed
    /// (the superblock, the indirect FAT, the FAT, the root directory, and every unused page
    /// in them as 0xFF with its error-correcting code), a copy of the superblock at the start
    /// of the last block (MCMAN's first backup block, the rest of it 0xFF with codes too), and
    /// everything else left erased. (`tests` checks it byte for byte against a card OSDSYS
    /// formatted.)
    pub fn formatted(time: [u8; 8]) -> Memcard {
        let mut card = Memcard::blank();
        let ff = [0xFFu8; 2 * PAGE];
        let backup = BACKUP_BLOCK1 * (BLOCK_PAGES / CLUSTER_PAGES) as u32;
        for c in (0..6 * (BLOCK_PAGES / CLUSTER_PAGES) as u32).chain(backup..backup + 8) { card.write_cluster(c, &ff); }
        // the superblock (what MCMAN doesn't fill in stays 0xFF)
        let mut sb = [0xFFu8; 2 * PAGE];
        sb[..0x17C].fill(0);
        sb[..28].copy_from_slice(b"Sony PS2 Memory Card Format ");
        sb[0x1C..0x23].copy_from_slice(b"1.2.0.0");
        let put16 = |b: &mut [u8], at: usize, v: u16| b[at..at + 2].copy_from_slice(&v.to_le_bytes());
        let put32 = |b: &mut [u8], at: usize, v: u32| b[at..at + 4].copy_from_slice(&v.to_le_bytes());
        put16(&mut sb, 0x28, PAGE as u16);
        put16(&mut sb, 0x2A, CLUSTER_PAGES as u16);
        put16(&mut sb, 0x2C, BLOCK_PAGES as u16);
        put16(&mut sb, 0x2E, 0xFF00);
        put32(&mut sb, 0x30, CLUSTERS);
        put32(&mut sb, 0x34, ALLOC_OFFSET);
        put32(&mut sb, 0x38, ALLOC_END);
        put32(&mut sb, 0x3C, 0);
        put32(&mut sb, 0x40, BACKUP_BLOCK1);
        put32(&mut sb, 0x44, BACKUP_BLOCK2);
        put32(&mut sb, 0x50, IFC_CLUSTER);
        for i in 0..32 { put32(&mut sb, 0xD0 + 4 * i, 0xFFFF_FFFF); }
        sb[0x150] = 2; // a PS2 card
        // the card's flags as MCMAN sets them: 0x01 ECC, 0x02, 0x08 may have bad blocks, 0x20
        sb[0x151] = 0x2B;
        // MCMAN's own figures after the documented fields: the cluster size in bytes, FAT
        // entries per cluster, clusters per block, -1, and at 0x170 the clusters it lets
        // files have (8001)
        put32(&mut sb, 0x154, (CLUSTER_PAGES * PAGE) as u32);
        put32(&mut sb, 0x158, 256);
        put32(&mut sb, 0x15C, (BLOCK_PAGES / CLUSTER_PAGES) as u32);
        put32(&mut sb, 0x160, 0xFFFF_FFFF);
        put32(&mut sb, 0x170, 8001);
        card.write_cluster(0, &sb);
        card.write_cluster(backup, &sb);
        // the indirect FAT: the FAT's clusters
        let mut ifc = [0xFFu8; 2 * PAGE];
        for i in 0..FAT_CLUSTERS { put32(&mut ifc, 4 * i as usize, IFC_CLUSTER + 1 + i); }
        card.write_cluster(IFC_CLUSTER, &ifc);
        // the FAT: the root directory's one cluster in use, the rest free
        for f in 0..FAT_CLUSTERS {
            let mut fat = [0u8; 2 * PAGE];
            for i in 0..256u32 {
                let n = f * 256 + i;
                let v = if n == 0 { FAT_LAST } else if n < ALLOC_END { FAT_FREE } else { FAT_LAST };
                put32(&mut fat, 4 * i as usize, v);
            }
            card.write_cluster(IFC_CLUSTER + 1 + f, &fat);
        }
        // the root directory: "." (which stands for the root itself: 2 entries) and ".."
        let mut root = [0u8; 2 * PAGE];
        root[..512].copy_from_slice(&dir_entry(DF_EXISTS | DF_0400 | DF_DIRECTORY | DF_READ | DF_WRITE | DF_EXECUTE, 2, 0, 0, time, "."));
        root[512..].copy_from_slice(&dir_entry(DF_EXISTS | DF_HIDDEN | DF_0400 | DF_DIRECTORY | DF_WRITE | DF_EXECUTE, 0, 0, 0, time, ".."));
        card.write_cluster(ALLOC_OFFSET, &root);
        card.dirty = false;
        card
    }

    /// Write a cluster (two pages, with their error-correcting codes), straight into the flash.
    pub fn write_cluster(&mut self, cluster: u32, bytes: &[u8]) {
        for p in 0..CLUSTER_PAGES {
            let page = &bytes[p * PAGE..(p + 1) * PAGE];
            let at = (cluster as usize * CLUSTER_PAGES + p) * RAW_PAGE;
            self.data[at..at + PAGE].copy_from_slice(page);
            self.data[at + PAGE..at + RAW_PAGE].copy_from_slice(&spare(page));
        }
        self.dirty = true;
    }

    /// A cluster's 1024 bytes (without the spare areas).
    pub fn read_cluster(&self, cluster: u32) -> Vec<u8> {
        (0..CLUSTER_PAGES)
            .flat_map(|p| {
                let at = (cluster as usize * CLUSTER_PAGES + p) * RAW_PAGE;
                self.data[at..at + PAGE].to_vec()
            })
            .collect()
    }

    /// The card in a file: loaded if it's there, otherwise a newly formatted card, saved there
    /// at once (making the folder if needed).
    pub fn open(path: &Path) -> std::io::Result<Memcard> {
        match std::fs::read(path) {
            Ok(image) => Ok(Memcard::from_image(image)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let card = Memcard::formatted(now());
                if let Some(dir) = path.parent() { std::fs::create_dir_all(dir)?; }
                std::fs::write(path, &card.data)?;
                Ok(card)
            }
            Err(e) => Err(e),
        }
    }

    /// Save the card to its file (if it's changed), and remember it's saved.
    pub fn save(&mut self, path: &Path) -> std::io::Result<bool> {
        if !self.dirty { return Ok(false); }
        std::fs::write(path, &self.data)?;
        self.dirty = false;
        Ok(true)
    }

    /// One exchange: the bytes sent (starting with 0x81) in, the answer out (as long as what
    /// was sent). None if it isn't for a memory card.
    pub fn exchange(&mut self, cmd: &[u8]) -> Option<Vec<u8>> {
        if cmd.first() != Some(&0x81) || cmd.len() < 2 { return None; }
        self.commands += 1;
        let n = cmd.len();
        let args = &cmd[2..];
        let arg = |i: usize| args.get(i).copied().unwrap_or(0);
        let xor = |b: &[u8]| b.iter().fold(0u8, |x, &y| x ^ y);
        let mut out = vec![0x00, 0x00];
        // the usual ending: zeros, then 2B and the terminator in the last two bytes
        let ack_at_end = |out: &mut Vec<u8>, term: u8| {
            out.resize(n.saturating_sub(2).max(out.len()), 0);
            out.extend([0x2B, term]);
        };
        match cmd[1] {
            0x21..=0x23 => {
                let page = u32::from_le_bytes([arg(0), arg(1), arg(2), arg(3)]) as usize;
                self.page = page;
                self.addr = page * RAW_PAGE;
                ack_at_end(&mut out, self.term);
            }
            0x26 => {
                let mut spec = vec![];
                spec.extend((PAGE as u16).to_le_bytes());
                spec.extend((BLOCK_PAGES as u16).to_le_bytes());
                spec.extend((PAGES as u32).to_le_bytes());
                out.push(0x2B);
                out.extend(&spec);
                out.push(xor(&spec));
                out.push(self.term);
            }
            0x27 => {
                self.term = arg(0);
                out.extend([0x00, 0x2B, self.term]);
            }
            0x28 => out.extend([0x2B, self.term, self.term]),
            0x42 => {
                let len = arg(0) as usize;
                let data: Vec<u8> = (0..len).map(|i| arg(1 + i)).collect();
                let end = (self.addr + len).min(SIZE);
                if self.addr < end {
                    self.data[self.addr..end].copy_from_slice(&data[..end - self.addr]);
                    self.dirty = true;
                }
                self.addr += len;
                out.extend([0x00, 0x2B]);
                out.extend(std::iter::repeat_n(0, len));
                out.extend([xor(&data), self.term]);
            }
            0x43 => {
                let len = arg(0) as usize;
                let data: Vec<u8> = (0..len).map(|i| self.data.get(self.addr + i).copied().unwrap_or(0xFF)).collect();
                self.addr += len;
                out.extend([0x00, 0x2B]);
                out.extend(&data);
                out.extend([xor(&data), self.term]);
            }
            0x82 => {
                let start = (self.page / BLOCK_PAGES * BLOCK_PAGES) * RAW_PAGE;
                let end = (start + BLOCK_PAGES * RAW_PAGE).min(SIZE);
                if start < end {
                    self.data[start..end].fill(0xFF);
                    self.dirty = true;
                }
                ack_at_end(&mut out, self.term);
            }
            0xF0 => match arg(0) {
                0x01 | 0x02 | 0x04 | 0x0F | 0x11 | 0x13 => {
                    let eight: Vec<u8> = (1..9).map(arg).collect();
                    out.extend([0x00, 0x2B]);
                    out.extend([0; 8]);
                    out.extend([xor(&eight), self.term]);
                }
                _ => ack_at_end(&mut out, self.term),
            },
            0xF3 => {
                self.term = 0x55;
                ack_at_end(&mut out, self.term);
            }
            // 0x11, 0x12, 0x81, 0xBF, 0xF7: just the acknowledgement
            0x11 | 0x12 | 0x81 | 0xBF | 0xF7 => ack_at_end(&mut out, self.term),
            // anything else (PS1 card commands, ...): nothing more
            _ => {}
        }
        out.resize(n, 0xFF);
        Some(out)
    }
}

/// Where memory cards live: ~/.gs2/memcards/
pub fn default_dir() -> PathBuf {
    let home = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).unwrap_or_default();
    PathBuf::from(home).join(".gs2").join("memcards")
}

#[cfg(test)]
#[path = "memcard_tests.rs"]
mod tests;

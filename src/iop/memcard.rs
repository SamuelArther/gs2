//! A PS2 memory card: 8 MB of flash in 16,384 pages of 512 bytes, each page with 16 more bytes
//! beside it for error-correcting codes. Erasing works on blocks of 16 pages.
//!
//! The SIO2 sends it commands that start with 0x81. The card answers each byte as it goes, with
//! the answers ps2tek's "SIO2 PS2 Memcards" lists, where "+" is 0x2B (the card saying "ok") and
//! T its terminator byte (0x55 until command 0x27 changes it). The BIOS sends one byte more than
//! ps2tek lists, at the front, so the answers end at the end of the transfer:
//!
//! | Command | Sent after 0x81 | Answer (ending at the end) |
//! | --- | --- | --- |
//! | 0x11 probe, 0x12, 0x81 end of read/write, 0x82 erase block | cmd, x | +, T |
//! | 0x21 erase / 0x22 write / 0x23 read at page | cmd, page (4 bytes), x, x | 5 x, +, T |
//! | 0x26 specs | cmd, 10 x | +, page size (2), block size (2), pages (4), XOR of those, T |
//! | 0x27 set terminator | cmd, new T, x | x, +, old T |
//! | 0x28 get terminator | cmd, x, x | +, T, 0x55 |
//! | 0x42 write | cmd, size, 128 bytes, x, x | +, T, 129 x, T |
//! | 0x43 read | cmd, size, 130 x | +, T, size bytes, their XOR, T |
//! | MagicGate: 0xBF, 0xF3, 0xF7, short 0xF0 | cmd, x, x | x, +, T |
//! | MagicGate: long 0xF0 | cmd, param, ... | x, +, 0s, T |
//!
//! MagicGate is the card's copy protection. ps2tek doesn't say what the card answers to it
//! (beyond where the + and T go), and GS2 doesn't know either: the BIOS gets through its
//! steps (0xF3, 0xF7, 0xF0 01-06) with these answers, then decides there's no PS2 card there.
//!
//! The card is kept in memory and saved to a raw image file (528-byte pages, 8,650,752 bytes).

use std::path::{Path, PathBuf};

pub const PAGE: usize = 512;
pub const SPARE: usize = 16;
pub const RAW_PAGE: usize = PAGE + SPARE;
pub const PAGES: usize = 16_384;
pub const PAGES_PER_BLOCK: usize = 16;
pub const IMAGE_SIZE: usize = RAW_PAGE * PAGES;

/// The card says "ok".
const OK: u8 = 0x2B;

/// Where memory card images live: ~/.gs2/memcards
pub fn default_dir() -> PathBuf {
    let home = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).unwrap_or_default();
    PathBuf::from(home).join(".gs2").join("memcards")
}

pub struct Memcard {
    /// the whole card, 528 bytes a page
    pub data: Vec<u8>,
    /// how many commands it has answered
    pub commands: u64,
    /// written to since it was loaded or saved
    pub dirty: bool,
    term: u8,
    /// the page the next read/write/erase is at, and how far into it (bytes, up to 528)
    page: usize,
    offset: usize,
}

impl Memcard {
    /// A card that has never been formatted: every byte erased.
    pub fn blank() -> Memcard {
        Memcard { data: vec![0xFF; IMAGE_SIZE], commands: 0, dirty: false, term: 0x55, page: 0, offset: 0 }
    }

    /// Load a card image, or make a new (blank) card there if there isn't one.
    pub fn open(path: &Path) -> std::io::Result<Memcard> {
        if path.exists() {
            let data = std::fs::read(path)?;
            if data.len() != IMAGE_SIZE {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("a PS2 memory card image is {IMAGE_SIZE} bytes, this is {}", data.len())));
            }
            let mut c = Memcard::blank();
            c.data = data;
            return Ok(c);
        }
        let mut c = Memcard::blank();
        if let Some(dir) = path.parent() { std::fs::create_dir_all(dir)?; }
        std::fs::write(path, &c.data)?;
        c.dirty = false;
        Ok(c)
    }

    /// Save the card if it was written to; says whether it was. It's written beside the card
    /// file first (`<file>.saving`) and only then put in its place, so if GS2 stops part way
    /// through, the card file is still the old one, whole.
    pub fn save(&mut self, path: &Path) -> std::io::Result<bool> {
        if !self.dirty { return Ok(false); }
        let mut saving = path.as_os_str().to_owned();
        saving.push(".saving");
        let saving = PathBuf::from(saving);
        let mut f = std::fs::File::create(&saving)?;
        std::io::Write::write_all(&mut f, &self.data)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&saving, path)?;
        self.dirty = false;
        Ok(true)
    }

    fn at(&self) -> usize { (self.page % PAGES) * RAW_PAGE + self.offset.min(RAW_PAGE) }

    /// One command (starting with 0x81): the answer, as long as what was sent. None if it
    /// isn't for a memory card.
    ///
    /// The answers are ps2tek's, ending at the end of the transfer. (GS2's choice, from
    /// watching the BIOS: its drivers send one byte more than ps2tek lists for each command,
    /// and carry on only when "+, T" come last, so the extra byte is at the front.)
    pub fn exchange(&mut self, cmd: &[u8]) -> Option<Vec<u8>> {
        if cmd.first() != Some(&0x81) { return None; }
        self.commands += 1;
        let n = cmd.len();
        if n < 2 { return Some(vec![0xFF; n]); }
        // the bytes after the command byte, lined up with ps2tek's lists (where the extra
        // byte is at the front, they start one later)
        let body = &cmd[2..];
        let arg = |i: usize| body.get(i + body.len().saturating_sub(Memcard::params(cmd[1], body.len()))).copied().unwrap_or(0);
        let term = self.term;
        let x = 0xFF;
        let reply: Vec<u8> = match cmd[1] {
            0x11 | 0x12 | 0x81 => vec![OK, term],
            0x82 => {
                let first = (self.page % PAGES) / PAGES_PER_BLOCK * PAGES_PER_BLOCK;
                self.data[first * RAW_PAGE..(first + PAGES_PER_BLOCK) * RAW_PAGE].fill(0xFF);
                self.dirty = true;
                vec![OK, term]
            }
            0x21..=0x23 => {
                self.page = u32::from_le_bytes([arg(0), arg(1), arg(2), arg(3)]) as usize;
                self.offset = 0;
                vec![x, x, x, x, x, OK, term]
            }
            0x26 => {
                let spec = [(PAGE & 0xFF) as u8, (PAGE >> 8) as u8, PAGES_PER_BLOCK as u8, 0, (PAGES & 0xFF) as u8, (PAGES >> 8) as u8, 0, 0];
                let mut r = vec![OK];
                r.extend(spec);
                r.push(spec.iter().fold(0, |a, b| a ^ b));
                r.push(term);
                r
            }
            0x27 => {
                self.term = arg(0);
                vec![x, OK, term]
            }
            0x28 => vec![OK, term, 0x55],
            0x42 => {
                let size = (arg(0) as usize).min(128);
                let at = self.at();
                let size = size.min(self.data.len() - at).min(RAW_PAGE - self.offset.min(RAW_PAGE));
                for i in 0..size { self.data[at + i] = arg(1 + i); }
                self.offset += size;
                self.dirty = true;
                let mut r = vec![OK, term];
                r.extend([x; 129]);
                r.push(term);
                r
            }
            0x43 => {
                let size = (arg(0) as usize).min(128);
                let at = self.at();
                let size = size.min(RAW_PAGE - self.offset.min(RAW_PAGE));
                let bytes = self.data[at..at + size].to_vec();
                self.offset += size;
                let mut r = vec![OK, term];
                r.push(bytes.iter().fold(0, |a, b| a ^ b));
                r.splice(2..2, bytes);
                r.push(term);
                r
            }
            // MagicGate (ps2tek): one byte, +, then T; F0 has its "variable" bytes before
            // the T. (GS2's choice: those are 0s, which the BIOS accepts)
            0xF0 if n > 5 => {
                let mut r = vec![x, OK];
                r.extend(vec![0; body.len().saturating_sub(3)]);
                r.push(term);
                r
            }
            _ => vec![x, OK, term],
        };
        let mut r = vec![0xFF; n];
        let k = reply.len().min(n - 1);
        r[n - k..].copy_from_slice(&reply[reply.len() - k..]);
        Some(r)
    }

    /// How many bytes after the command byte ps2tek lists for a command (the rest, at the
    /// front, are the extra ones).
    fn params(cmd: u8, sent: usize) -> usize {
        match cmd {
            0x21..=0x23 => 6,
            0x27 => 2,
            // size, 128 data bytes, 2 more / size, 130 more
            0x42 | 0x43 => 131,
            _ => sent,
        }
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(c: &mut Memcard, b: &[u8]) -> Vec<u8> { c.exchange(b).unwrap() }

    #[test]
    fn specs_and_terminator() {
        let mut c = Memcard::blank();
        assert_eq!(c.exchange(&[0x01, 0x42]), None, "not for a card");
        assert_eq!(cmd(&mut c, &[0x81, 0x11, 0, 0]), [0xFF, 0xFF, 0x2B, 0x55]);
        assert_eq!(cmd(&mut c, &[0x81, 0x26, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]), [0xFF, 0xFF, 0x2B, 0x00, 0x02, 0x10, 0x00, 0x00, 0x40, 0x00, 0x00, 0x52, 0x55]);
        assert_eq!(cmd(&mut c, &[0x81, 0x27, 0, 0x5A, 0]), [0xFF, 0xFF, 0xFF, 0x2B, 0x55]);
        assert_eq!(cmd(&mut c, &[0x81, 0x28, 0, 0, 0]), [0xFF, 0xFF, 0x2B, 0x5A, 0x55]);
        assert_eq!(cmd(&mut c, &[0x81, 0xF3, 0, 0, 0]), [0xFF, 0xFF, 0xFF, 0x2B, 0x5A]);
        assert_eq!(c.commands, 5);
    }

    #[test]
    fn write_read_and_erase_a_page() {
        let mut c = Memcard::blank();
        assert_eq!(cmd(&mut c, &[0x81, 0x22, 0, 0x21, 0, 0, 0, 0, 0]), [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x2B, 0x55]);
        let mut w = vec![0x81, 0x42, 0, 128];
        w.extend((0..128).map(|i| i as u8));
        w.extend([0, 0]);
        let r = cmd(&mut c, &w);
        assert_eq!((r[2], r[3], r[133]), (0x2B, 0x55, 0x55));
        assert!(c.dirty);
        assert_eq!(&c.data[0x21 * RAW_PAGE..0x21 * RAW_PAGE + 128], &w[4..132]);
        cmd(&mut c, &[0x81, 0x23, 0, 0x21, 0, 0, 0, 0, 0]);
        let mut rd = vec![0x81, 0x43, 0, 128];
        rd.extend([0; 130]);
        let r = cmd(&mut c, &rd);
        assert_eq!((r[2], r[3]), (0x2B, 0x55));
        assert_eq!(&r[4..132], &w[4..132]);
        assert_eq!(r[132], (0..128u8).fold(0, |a, b| a ^ b));
        assert_eq!(r[133], 0x55);
        // the next read carries on where that one stopped
        assert_eq!(cmd(&mut c, &rd)[4], 0xFF);
        // erase the block (pages 32-47) it's in
        cmd(&mut c, &[0x81, 0x21, 0, 0x22, 0, 0, 0, 0, 0]);
        assert_eq!(cmd(&mut c, &[0x81, 0x82, 0, 0]), [0xFF, 0xFF, 0x2B, 0x55]);
        assert!(c.data[0x21 * RAW_PAGE..0x22 * RAW_PAGE].iter().all(|&b| b == 0xFF));
    }

    #[test]
    fn a_card_survives_being_saved_and_loaded() {
        let path = std::env::temp_dir().join(format!("gs2-memcard-test-{}.ps2", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut c = Memcard::open(&path).unwrap();
        assert!(path.exists(), "a new card is made straight away");
        assert!(!c.save(&path).unwrap(), "nothing written yet");
        c.data[12345] = 0x42;
        c.dirty = true;
        assert!(c.save(&path).unwrap());
        assert_eq!(Memcard::open(&path).unwrap().data[12345], 0x42);
        std::fs::write(&path, [0u8; 100]).unwrap();
        assert!(Memcard::open(&path).is_err(), "the wrong size");
        let _ = std::fs::remove_file(&path);
    }
}

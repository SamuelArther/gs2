//! Reading files off a disc image: the ISO 9660 file system every PS2 disc uses, and the
//! disc's SYSTEM.CNF (which says which program to start).
//!
//! ISO 9660 in short: sector 16 is the "primary volume descriptor"; at byte 156 of it is the
//! directory record of the root directory. A directory is a run of records, each:
//! byte 0 = the record's length (0 = skip to the next sector), bytes 2-5 = the first sector
//! of the file (little-endian), bytes 10-13 = its size in bytes, byte 25 = flags (bit 1 =
//! a directory), byte 32 = the name's length, then the name ("SLUS_200.62;1").

use crate::iop::cdvd::Disc;

/// A file on the disc: where it starts and how big it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    pub sector: u32,
    pub size: u32,
    pub dir: bool,
}

fn le32(b: &[u8]) -> u32 { u32::from_le_bytes([b[0], b[1], b[2], b[3]]) }

fn record(r: &[u8]) -> Entry {
    Entry { sector: le32(&r[2..]), size: le32(&r[10..]), dir: r[25] & 2 != 0 }
}

/// The root directory.
pub fn root(disc: &mut Disc) -> Option<Entry> {
    let pvd = disc.read(16);
    if pvd[0] != 1 || &pvd[1..6] != b"CD001" { return None; }
    Some(record(&pvd[156..]))
}

/// Look for `name` (any case, with or without the ";1") in a directory.
pub fn find_in(disc: &mut Disc, dir: Entry, name: &str) -> Option<Entry> {
    let want = name.trim_end_matches(";1").to_ascii_uppercase();
    let sectors = dir.size.div_ceil(2048);
    for s in 0..sectors {
        let data = disc.read(dir.sector + s);
        let mut at = 0;
        while at + 33 < 2048 {
            let len = data[at] as usize;
            if len == 0 || at + len > 2048 { break; }
            let r = &data[at..at + len];
            let n = r[32] as usize;
            if 33 + n <= len {
                let found = String::from_utf8_lossy(&r[33..33 + n]).to_ascii_uppercase();
                if found.trim_end_matches(";1") == want { return Some(record(r)); }
            }
            at += len;
        }
    }
    None
}

/// Find a file by its path ("SYSTEM.CNF", "cdrom0:\\SLUS_200.62;1", "\\DATA\\FILE.BIN").
pub fn find(disc: &mut Disc, path: &str) -> Option<Entry> {
    let path = path.strip_prefix("cdrom0:").unwrap_or(path);
    let mut at = root(disc)?;
    for part in path.split(['\\', '/']).filter(|p| !p.is_empty()) {
        at = find_in(disc, at, part)?;
    }
    Some(at)
}

/// A whole file's bytes.
pub fn read(disc: &mut Disc, e: Entry) -> Vec<u8> {
    let mut out = Vec::with_capacity(e.size as usize);
    let mut s = e.sector;
    while out.len() < e.size as usize {
        out.extend_from_slice(&disc.read(s));
        s += 1;
    }
    out.truncate(e.size as usize);
    out
}

/// The program SYSTEM.CNF says to start (its "BOOT2 = cdrom0:\SLUS_200.62;1" line).
pub fn boot_path(disc: &mut Disc) -> Option<String> {
    let cnf = find(disc, "SYSTEM.CNF")?;
    let text = String::from_utf8_lossy(&read(disc, cnf)).into_owned();
    text.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        (k.trim() == "BOOT2").then(|| v.trim().to_string())
    })
}

/// A program (ELF file) to put in memory: its pieces (address, bytes, then this many zeros).
pub struct Elf {
    pub entry: u32,
    pub pieces: Vec<(u32, Vec<u8>, u32)>,
}

/// Read a 32-bit little-endian MIPS ELF's loadable pieces.
pub fn parse_elf(f: &[u8]) -> Option<Elf> {
    if f.len() < 52 || &f[0..4] != b"\x7FELF" || f[4] != 1 || f[5] != 1 { return None; }
    let h16 = |a: usize| u16::from_le_bytes([f[a], f[a + 1]]) as usize;
    let entry = le32(&f[24..]);
    let (phoff, phentsize, phnum) = (le32(&f[28..]) as usize, h16(42), h16(44));
    let mut pieces = vec![];
    for i in 0..phnum {
        let p = f.get(phoff + i * phentsize..phoff + i * phentsize + 32)?;
        // only PT_LOAD pieces go in memory
        if le32(p) != 1 { continue; }
        let (offset, vaddr, filesz, memsz) = (le32(&p[4..]) as usize, le32(&p[8..]), le32(&p[16..]) as usize, le32(&p[20..]));
        let bytes = f.get(offset..offset + filesz)?.to_vec();
        pieces.push((vaddr, bytes, memsz.saturating_sub(filesz as u32)));
    }
    Some(Elf { entry, pieces })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tiny ISO: sector 16 = volume descriptor, sector 20 = root dir, 21 = SYSTEM.CNF,
    /// 22 = a subdirectory "DATA" holding "X.BIN" at sector 23.
    fn image() -> Disc {
        let mut img = vec![0u8; 24 * 2048];
        fn rec(name: &str, sector: u32, size: u32, dir: bool) -> Vec<u8> {
            let mut r = vec![0u8; 33 + name.len() + (name.len() + 1) % 2];
            r[0] = r.len() as u8;
            r[2..6].copy_from_slice(&sector.to_le_bytes());
            r[10..14].copy_from_slice(&size.to_le_bytes());
            r[25] = if dir { 2 } else { 0 };
            r[32] = name.len() as u8;
            r[33..33 + name.len()].copy_from_slice(name.as_bytes());
            r
        }
        let put = |img: &mut Vec<u8>, at: usize, b: &[u8]| img[at..at + b.len()].copy_from_slice(b);
        put(&mut img, 16 * 2048, b"\x01CD001");
        put(&mut img, 16 * 2048 + 156, &rec("\0", 20, 2048, true));
        let cnf = b"BOOT2 = cdrom0:\\SLUS_200.62;1\r\nVER = 1.40\r\nVMODE = NTSC\r\n";
        let mut root = rec("\0", 20, 2048, true);
        root.extend(rec("DATA", 22, 2048, true));
        root.extend(rec("SYSTEM.CNF;1", 21, cnf.len() as u32, false));
        put(&mut img, 20 * 2048, &root);
        put(&mut img, 21 * 2048, cnf);
        put(&mut img, 22 * 2048, &rec("X.BIN;1", 23, 5, false));
        put(&mut img, 23 * 2048, b"hello");
        let path = std::env::temp_dir().join(format!("gs2-iso-test-{}", std::process::id()));
        std::fs::write(&path, img).unwrap();
        Disc::open(&path).unwrap()
    }

    #[test]
    fn finds_files_and_the_boot_program() {
        let mut d = image();
        assert_eq!(boot_path(&mut d).as_deref(), Some("cdrom0:\\SLUS_200.62;1"));
        let x = find(&mut d, "cdrom0:\\data\\x.bin;1").unwrap();
        assert_eq!(read(&mut d, x), b"hello");
        assert!(find(&mut d, "NOPE.BIN").is_none());
    }

    #[test]
    fn reads_an_elfs_loadable_pieces() {
        let mut f = vec![0u8; 0x100];
        f[0..6].copy_from_slice(b"\x7FELF\x01\x01");
        f[24..28].copy_from_slice(&0x0010_0008u32.to_le_bytes());
        f[28..32].copy_from_slice(&52u32.to_le_bytes());
        f[42..44].copy_from_slice(&32u16.to_le_bytes());
        f[44..46].copy_from_slice(&1u16.to_le_bytes());
        let ph = [1u32, 0x80, 0x0010_0000, 0, 4, 0x10];
        for (i, v) in ph.iter().enumerate() { f[52 + i * 4..56 + i * 4].copy_from_slice(&v.to_le_bytes()); }
        f[0x80..0x84].copy_from_slice(b"abcd");
        let e = parse_elf(&f).unwrap();
        assert_eq!(e.entry, 0x0010_0008);
        assert_eq!(e.pieces, vec![(0x0010_0000, b"abcd".to_vec(), 12)]);
    }
}

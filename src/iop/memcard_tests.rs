//! Memory card tests: the protocol, the error-correcting code, formatting, and saving to and
//! loading from a file.

use super::*;

fn xor(b: &[u8]) -> u8 { b.iter().fold(0, |x, y| x ^ y) }

/// "Set the page" for command 0x21/0x22/0x23: the address, its XOR, two spare bytes.
fn set(cmd: u8, page: u32) -> Vec<u8> {
    let a = page.to_le_bytes();
    vec![0x81, cmd, a[0], a[1], a[2], a[3], xor(&a), 0, 0]
}

/// Command 0x42 with `data` (and room for the answer).
fn write(data: &[u8]) -> Vec<u8> {
    let mut w = vec![0x81, 0x42, data.len() as u8];
    w.extend(data);
    w.extend([0, 0, 0]);
    w
}

/// Command 0x43 for `n` bytes.
fn read(n: usize) -> Vec<u8> {
    let mut r = vec![0x81, 0x43, n as u8];
    r.extend(std::iter::repeat_n(0, n + 3));
    r
}

#[test]
fn specs_and_terminator() {
    let mut c = Memcard::blank();
    // 512-byte pages, 16 to a block, 0x4000 pages; XOR 00^02^10^00^00^40^00^00 = 0x52
    let r = c.exchange(&[0x81, 0x26, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]).unwrap();
    assert_eq!(r, [0, 0, 0x2B, 0x00, 0x02, 0x10, 0x00, 0x00, 0x40, 0x00, 0x00, 0x52, 0x55]);
    assert_eq!(c.exchange(&[0x81, 0x28, 0, 0, 0]).unwrap(), [0, 0, 0x2B, 0x55, 0x55]);
    assert_eq!(c.exchange(&[0x81, 0x11, 0, 0]).unwrap(), [0, 0, 0x2B, 0x55]);
    assert_eq!(c.exchange(&[0x81, 0x27, 0x5A, 0, 0]).unwrap(), [0, 0, 0, 0x2B, 0x5A]);
    assert_eq!(c.exchange(&[0x81, 0x12, 0, 0]).unwrap(), [0, 0, 0x2B, 0x5A], "the new terminator");
    assert_eq!(c.exchange(&[0x01, 0x42, 0]), None, "a controller command isn't for the card");
}

#[test]
fn write_read_and_erase_a_page() {
    let mut c = Memcard::blank();
    assert_eq!(c.exchange(&set(0x22, 0x123)).unwrap()[7..], [0x2B, 0x55]);
    let data: Vec<u8> = (0..128).map(|i| i as u8).collect();
    let r = c.exchange(&write(&data)).unwrap();
    assert_eq!(r[3], 0x2B);
    assert_eq!(r[4 + 128], xor(&data));
    assert_eq!(r[4 + 128 + 1], 0x55);
    // read it back
    c.exchange(&set(0x23, 0x123));
    let r = c.exchange(&read(128)).unwrap();
    assert_eq!(&r[4..4 + 128], &data[..]);
    assert_eq!(r[4 + 128], xor(&data));
    assert_eq!(r[4 + 128 + 1], 0x55);
    // the next read carries on from there
    assert_eq!(c.exchange(&read(128)).unwrap()[4], 0xFF);
    // erase the block it's in: 16 pages from 0x120
    c.exchange(&set(0x21, 0x123));
    c.exchange(&[0x81, 0x82, 0, 0]);
    c.exchange(&set(0x23, 0x123));
    assert_eq!(c.exchange(&read(128)).unwrap()[4], 0xFF);
    assert!(c.dirty);
}

#[test]
fn the_error_correcting_code() {
    // 128 zero bytes: nothing odd anywhere, stored inverted
    assert_eq!(ecc(&[0; 128]), [0x77, 0x7F, 0x7F]);
    // 128 bytes of 0xFF: every byte even, every column even
    assert_eq!(ecc(&[0xFF; 128]), [0x77, 0x7F, 0x7F]);
    // byte 0 = 0x01: bit 0 is in the even group of all three column pairs (column 0x07), and
    // byte 0's position is all even (line even groups 0x7F, odd 0)
    let mut c = [0u8; 128];
    c[0] = 0x01;
    assert_eq!(ecc(&c), [0x07 ^ 0x77, 0x7F ^ 0x7F, 0x7F]);
    // byte 127 = 0x80: bit 7 is all odd groups (0x70), position 127 all odd
    let mut c = [0u8; 128];
    c[127] = 0x80;
    assert_eq!(ecc(&c), [0x70 ^ 0x77, 0x7F, 0x7F ^ 0x7F]);
    // what makes it a Hamming code: flipping any one bit changes the code by exactly that
    // bit's address (bit number in the columns, byte number in the lines)
    let data: Vec<u8> = (0..128u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
    let base = ecc(&data);
    for i in 0..128 {
        for bit in 0..8 {
            let mut d = data.clone();
            d[i] ^= 1 << bit;
            let e = ecc(&d);
            let col = ((bit & 1) << 4 | (1 - (bit & 1))) | ((bit >> 1 & 1) << 5 | (1 - (bit >> 1 & 1)) << 1) | ((bit >> 2 & 1) << 6 | (1 - (bit >> 2 & 1)) << 2);
            assert_eq!(e[0] ^ base[0], col as u8, "byte {i} bit {bit}");
            assert_eq!(e[1] ^ base[1], !(i as u8) & 0x7F);
            assert_eq!(e[2] ^ base[2], i as u8);
        }
    }
}

/// Read a FAT entry the way the file-system document describes (through the superblock's
/// indirect cluster list).
fn fat_entry(c: &Memcard, n: u32) -> u32 {
    let word = |b: &[u8], i: usize| u32::from_le_bytes(b[4 * i..4 * i + 4].try_into().unwrap());
    let sb = c.read_cluster(0);
    let ifc = word(&sb, 0x50 / 4 + (n / 256 / 256) as usize);
    let fat_cluster = word(&c.read_cluster(ifc), (n / 256 % 256) as usize);
    word(&c.read_cluster(fat_cluster), (n % 256) as usize)
}

#[test]
fn a_formatted_card() {
    let t = card_time(1, 2, 3, 9, 12, 2026);
    let c = Memcard::formatted(t);
    let sb = c.read_cluster(0);
    assert_eq!(&sb[..28], b"Sony PS2 Memory Card Format ");
    assert_eq!(&sb[0x1C..0x24], b"1.2.0.0\0");
    let half = |at: usize| u16::from_le_bytes([sb[at], sb[at + 1]]);
    let word = |at: usize| u32::from_le_bytes(sb[at..at + 4].try_into().unwrap());
    assert_eq!((half(0x28), half(0x2A), half(0x2C), half(0x2E)), (512, 2, 16, 0xFF00));
    // Ross Ridge's defaults for a standard card
    assert_eq!((word(0x30), word(0x34), word(0x38), word(0x3C)), (8192, 41, 8135, 0));
    assert_eq!((word(0x40), word(0x44), word(0x50)), (1023, 1022, 8));
    assert_eq!(word(0xD0), 0xFFFF_FFFF, "no bad blocks");
    assert_eq!((sb[0x150], sb[0x151]), (2, 0x2B));
    // every written page has its codes in the spare area; the rest are erased
    let page0 = &c.data[..PAGE];
    assert_eq!(&c.data[PAGE..PAGE + 12], &spare(page0)[..12]);
    // unused pages in the programmed blocks: 0xFF with the codes for 0xFF
    assert_eq!(&c.data[2 * RAW_PAGE..3 * RAW_PAGE - 4], [&[0xFFu8; 512][..], &[0x77, 0x7F, 0x7F].repeat(4)].concat());
    assert!(c.data[96 * RAW_PAGE..16368 * RAW_PAGE].iter().all(|&b| b == 0xFF), "the rest erased");
    assert_eq!(&c.data[16368 * RAW_PAGE..16369 * RAW_PAGE], &c.data[..RAW_PAGE], "the superblock's copy");
    // the FAT: the root directory's cluster is a one-cluster chain, the rest free
    assert_eq!(fat_entry(&c, 0), FAT_LAST);
    assert_eq!(fat_entry(&c, 1), FAT_FREE);
    assert_eq!(fat_entry(&c, 8134), FAT_FREE);
    // the root directory: "." with 2 entries, then ".."
    let root = c.read_cluster(ALLOC_OFFSET);
    assert_eq!(u16::from_le_bytes([root[0], root[1]]), 0x8427);
    assert_eq!(u32::from_le_bytes(root[4..8].try_into().unwrap()), 2);
    assert_eq!(&root[8..16], &t);
    assert_eq!(&root[0x40..0x42], b".\0");
    assert_eq!(u16::from_le_bytes([root[512], root[513]]), 0xA426);
    assert_eq!(&root[512 + 0x40..512 + 0x43], b"..\0");
    assert!(!c.dirty, "nothing to save yet");
}

/// FNV-1a, 64-bit: a fingerprint of a whole card image.
fn fnv(data: &[u8]) -> u64 {
    data.iter().fold(0xCBF2_9CE4_8422_2325u64, |h, &b| (h ^ b as u64).wrapping_mul(0x0100_0000_01B3))
}

#[test]
fn formatted_exactly_as_the_ps2_formats_a_card() {
    // The BIOS (SCPH-30001, OSDSYS's browser: "Unformatted. Format now?" Yes) formatting a blank
    // card in GS2 on 2026-12-09 with the emulated clock at 2026-12-01 12:00:36, the time it
    // put in the root directory. That image (8,650,752 bytes, MD5
    // 3e41e1a2c8d4c19b35cc6d801644b87e) has this fingerprint; GS2's own formatting, given the
    // same time, makes the same card to the byte: the superblock (card flags 0x2B, MCMAN's
    // figures after 0x154, 0xFF after 0x17C), its copy in the last block, the FAT, the root
    // directory, and the inverted error-correcting codes of every programmed page.
    let c = Memcard::formatted(card_time(36, 0, 12, 1, 12, 2026));
    assert_eq!(fnv(&c.data), 0xD69F_0D71_64B2_678A);
}

#[test]
fn card_times_are_japan_time() {
    let t = card_time(59, 58, 23, 31, 12, 2026);
    assert_eq!(t, [0, 59, 58, 23, 31, 12, 0xEA, 0x07]);
    let n = now();
    let year = u16::from_le_bytes([n[6], n[7]]);
    assert!((2024..2100).contains(&year));
    assert!((1..=12).contains(&n[5]) && (1..=31).contains(&n[4]) && n[3] < 24 && n[2] < 60 && n[1] < 60);
}

/// Program a page the way MCMAN does: erase its block, set the page, four 128-byte writes
/// and the 16 spare bytes, then "end".
fn program(c: &mut Memcard, page: u32, data: &[u8]) {
    c.exchange(&set(0x21, page));
    c.exchange(&[0x81, 0x82, 0, 0]);
    c.exchange(&set(0x22, page));
    for k in 0..4 { c.exchange(&write(&data[k * 128..k * 128 + 128])); }
    c.exchange(&write(&spare(data)));
    c.exchange(&[0x81, 0x81, 0, 0]);
}

fn read_page(c: &mut Memcard, page: u32) -> Vec<u8> {
    c.exchange(&set(0x23, page));
    let mut out = vec![];
    for _ in 0..4 { out.extend(&c.exchange(&read(128)).unwrap()[4..4 + 128]); }
    out.extend(&c.exchange(&read(16)).unwrap()[4..4 + 16]);
    out
}

#[test]
fn a_save_survives_being_written_to_a_file_and_loaded_back() {
    let dir = std::env::temp_dir().join(format!("gs2-memcard-test-{}", std::process::id()));
    let path = dir.join("cards").join("slot1.ps2");
    let _ = std::fs::remove_dir_all(&dir);
    // first use: a new formatted card, saved there straight away
    let mut c = Memcard::open(&path).unwrap();
    assert_eq!(std::fs::metadata(&path).unwrap().len(), SIZE as u64);
    assert_eq!(&c.read_cluster(0)[..28], b"Sony PS2 Memory Card Format ");
    assert!(!c.save(&path).unwrap(), "unchanged: nothing to save");
    // a game saves: a page of data
    let data: Vec<u8> = (0..512u32).map(|i| (i * 7 + 3) as u8).collect();
    let page = (ALLOC_OFFSET + 1) * CLUSTER_PAGES as u32;
    program(&mut c, page, &data);
    assert!(c.save(&path).unwrap());
    // ...and the PS2 is switched off and on: the card comes back with the save on it
    let mut again = Memcard::open(&path).unwrap();
    let back = read_page(&mut again, page);
    assert_eq!(&back[..512], &data[..]);
    assert_eq!(&back[512..524], &spare(&data)[..12], "with its codes");
    assert_eq!(again.data, c.data, "the whole card the same");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_sio2_sends_0x81_commands_to_the_card_beside_the_controller() {
    use super::super::sio2::{Sio2, RECV1_CONNECTED, RECV1_NOTHING};
    let mut s = Sio2::default();
    s.memcards[0] = Some(Memcard::blank());
    // port 0 (SEND3 bit 0 clear; MCMAN also sets bit 1)
    s.write(0x1F80_8200, (5 << 18) | (5 << 8) | 2);
    for b in [0x81, 0x28, 0, 0, 0] { s.write(0x1F80_8260, b); }
    s.write(0x1F80_8268, 1);
    assert_eq!(s.read(0x1F80_826C), RECV1_CONNECTED);
    assert_eq!(s.read(0x1F80_826C) & 0xF000, 0x1000, "MCMAN's test for a card");
    assert_eq!((0..5).map(|_| s.read(0x1F80_8264)).collect::<Vec<_>>(), [0, 0, 0x2B, 0x55, 0x55]);
    // the second slot is empty
    s.write(0x1F80_8200, (5 << 18) | (5 << 8) | 3);
    for b in [0x81, 0x28, 0, 0, 0] { s.write(0x1F80_8260, b); }
    s.write(0x1F80_8268, 1);
    assert_eq!(s.read(0x1F80_826C), RECV1_NOTHING);
    assert_eq!((0..5).map(|_| s.read(0x1F80_8264)).collect::<Vec<_>>(), [0xFF; 5]);
    // and the controller in port 0 still answers its own commands
    s.write(0x1F80_8200, (5 << 18) | (5 << 8));
    for b in [0x01, 0x42, 0, 0, 0] { s.write(0x1F80_8260, b); }
    s.write(0x1F80_8268, 1);
    assert_eq!(s.read(0x1F80_826C), RECV1_CONNECTED);
    assert_eq!((0..3).map(|_| s.read(0x1F80_8264)).collect::<Vec<_>>(), [0xFF, 0x41, 0x5A]);
}

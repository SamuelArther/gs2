//! Finding and checking the PS2 BIOS. GS2 doesn't come with one: use the one from your own PS2.

use crate::bus::BIOS_SIZE;
use std::path::{Path, PathBuf};

/// MD5 fingerprints of BIOS dumps GS2 has been tried with (just the fingerprints, no BIOS data).
const KNOWN_BIOSES: &[(&str, &str)] = &[("a20c97c02210f16678ca3010127caf36", "SCPH-30001 v1.10 (USA, 2000-07-27)")];

/// Where GS2 looks for a BIOS when you don't say: ~/.gs2/bios/
pub fn bios_dir() -> PathBuf {
    let home = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).unwrap_or_default();
    PathBuf::from(home).join(".gs2").join("bios")
}

pub struct Bios {
    pub rom: Vec<u8>,
    pub path: PathBuf,
    pub md5: String,
    /// The BIOS's own version stamp, like "0110AC20000727"
    /// (version 01.10, A = America, C = retail console, made 2000-07-27).
    pub version: Option<String>,
}

impl Bios {
    /// The name of this dump if GS2 knows it.
    pub fn known_as(&self) -> Option<&'static str> {
        KNOWN_BIOSES.iter().find(|(m, _)| *m == self.md5).map(|(_, n)| *n)
    }
}

pub fn load_file(path: &Path) -> Result<Bios, String> {
    let rom = std::fs::read(path).map_err(|e| format!("couldn't read the BIOS at {}: {e}", path.display()))?;
    check(&rom).map_err(|why| format!("{} isn't a PS2 BIOS ({why})", path.display()))?;
    let md5 = md5_hex(&rom);
    let version = romver(&rom);
    Ok(Bios { rom, path: path.to_path_buf(), md5, version })
}

/// Does this look like a PS2 BIOS dump? Exactly 4 MB, with a table of contents (ROMDIR) whose
/// first entry is RESET.
pub fn check(rom: &[u8]) -> Result<(), String> {
    if rom.len() != BIOS_SIZE {
        return Err(format!("it's {} bytes, a PS2 BIOS is exactly 4 MB", rom.len()));
    }
    if romdir(rom).is_none() { return Err("there's no ROMDIR table of contents in it".into()); }
    Ok(())
}

/// A BIOS loaded from somewhere else is copied into `dir` (~/.gs2/bios/), so it's found
/// from then on without saying where, even if the original goes. Nothing is copied when
/// the BIOS is already in there, or the same dump (same MD5) is. Says where the copy went.
/// (The original is never moved or changed.)
pub fn keep_copy(bios: &Bios, dir: &Path) -> Result<Option<PathBuf>, String> {
    let inside = |p: &Path| p.parent().and_then(|d| d.canonicalize().ok()) == dir.canonicalize().ok();
    if inside(&bios.path) { return Ok(None); }
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.metadata().map(|m| m.len() == BIOS_SIZE as u64).unwrap_or(false)
                && std::fs::read(&p).map(|d| md5_hex(&d) == bios.md5).unwrap_or(false)
            {
                return Ok(None);
            }
        }
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("couldn't make {}: {e}", dir.display()))?;
    let name = bios.path.file_name().map(PathBuf::from).unwrap_or_else(|| "bios.bin".into());
    // (a different file of the same name there already: add the start of the MD5 to the name)
    let mut to = dir.join(&name);
    if to.exists() {
        let stem = name.file_stem().unwrap_or_default().to_string_lossy();
        let ext = name.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
        to = dir.join(format!("{stem}-{}{ext}", &bios.md5[..8]));
    }
    std::fs::write(&to, &bios.rom).map_err(|e| format!("couldn't copy the BIOS to {}: {e}", to.display()))?;
    Ok(Some(to))
}

/// Load the BIOS: the file you named, or else the first 4 MB file in ~/.gs2/bios/.
pub fn load(choice: Option<&str>) -> Result<Bios, String> {
    if let Some(p) = choice { return load_file(Path::new(p)); }
    let dir = bios_dir();
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map_err(|_| format!("no BIOS given and {} doesn't exist (put your PS2's BIOS dump there)", dir.display()))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.metadata().map(|m| m.len() == BIOS_SIZE as u64).unwrap_or(false))
        .collect();
    files.sort();
    match files.first() {
        Some(p) => load_file(p),
        None => Err(format!("no 4 MB BIOS file in {}", dir.display())),
    }
}

/// The BIOS keeps a little table of contents ("ROMDIR") of the files inside it. One of those
/// files, ROMVER, is a short text that says which version this is. The table is a list of
/// 16-byte entries: a 10-byte name, 2 bytes of extra-info size, then the file's size.
/// It starts with an entry called "RESET".
fn romdir(rom: &[u8]) -> Option<usize> {
    (0..rom.len().saturating_sub(16)).step_by(16).find(|&i| &rom[i..i + 6] == b"RESET\0")
}

fn romver(rom: &[u8]) -> Option<String> {
    let start = romdir(rom)?;
    let mut offset = 0usize;
    for entry in rom[start..].chunks(16) {
        if entry.len() < 16 || entry[0] == 0 { break; }
        let name = &entry[..10];
        let size = u32::from_le_bytes([entry[12], entry[13], entry[14], entry[15]]) as usize;
        if name.starts_with(b"ROMVER\0") {
            let text = rom.get(offset..offset + size)?;
            return Some(String::from_utf8_lossy(text).trim_end_matches(['\0', '\n', '\r']).to_string());
        }
        // files are packed one after another, each starting on a 16-byte boundary
        offset += size.div_ceil(16) * 16;
    }
    None
}

/// MD5 (RFC 1321), only used to recognise BIOS dumps.
pub fn md5_hex(data: &[u8]) -> String {
    const S: [u32; 64] = [7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
        4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21];
    let k: Vec<u32> = (0..64).map(|i| ((i as f64 + 1.0).sin().abs() * 4294967296.0) as u32).collect();
    let mut msg = data.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 { msg.push(0); }
    msg.extend_from_slice(&bits.to_le_bytes());
    let mut h = [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476];
    for chunk in msg.chunks(64) {
        let m: Vec<u32> = chunk.chunks(4).map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]])).collect();
        let [mut a, mut b, mut c, mut d] = h;
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let t = d;
            d = c;
            c = b;
            b = b.wrapping_add(a.wrapping_add(f).wrapping_add(k[i]).wrapping_add(m[g]).rotate_left(S[i]));
            a = t;
        }
        h = [h[0].wrapping_add(a), h[1].wrapping_add(b), h[2].wrapping_add(c), h[3].wrapping_add(d)];
    }
    h.iter().flat_map(|v| v.to_le_bytes()).map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_matches_the_rfc_examples() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
    }

    /// A pretend 4 MB BIOS: a ROMDIR at 0x2000 (RESET, ROMDIR), and `tag` to tell them apart.
    fn pretend_bios(tag: u8) -> Vec<u8> {
        let mut rom = vec![0u8; BIOS_SIZE];
        rom[0x2000..0x2006].copy_from_slice(b"RESET\0");
        rom[0x2010..0x2017].copy_from_slice(b"ROMDIR\0");
        rom[0] = tag;
        rom
    }

    #[test]
    fn a_bios_from_elsewhere_is_copied_in_once() {
        let base = std::env::temp_dir().join(format!("gs2-bios-import-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (from, dir) = (base.join("downloads"), base.join("home").join(".gs2").join("bios"));
        std::fs::create_dir_all(&from).unwrap();
        let original = from.join("scph30001.bin");
        std::fs::write(&original, pretend_bios(1)).unwrap();
        let bios = load_file(&original).unwrap();
        let copy = keep_copy(&bios, &dir).unwrap().expect("a copy");
        assert_eq!(copy, dir.join("scph30001.bin"));
        assert_eq!(std::fs::read(&copy).unwrap(), bios.rom);
        assert!(original.exists(), "the original stays");
        // again: it's already there
        assert_eq!(keep_copy(&bios, &dir).unwrap(), None);
        // the copy itself, loaded from the folder: nothing to do
        assert_eq!(keep_copy(&load_file(&copy).unwrap(), &dir).unwrap(), None);
        // a different dump with the same name gets its own name
        std::fs::write(&original, pretend_bios(2)).unwrap();
        let other = load_file(&original).unwrap();
        let copy2 = keep_copy(&other, &dir).unwrap().expect("a second copy");
        assert_ne!(copy2, copy);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        // not a BIOS: refused (and so never copied)
        let small = from.join("small.bin");
        std::fs::write(&small, vec![0u8; 1024]).unwrap();
        assert!(load_file(&small).is_err());
        let no_romdir = from.join("zeros.bin");
        std::fs::write(&no_romdir, vec![0u8; BIOS_SIZE]).unwrap();
        assert!(load_file(&no_romdir).err().unwrap().contains("ROMDIR"));
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn romver_is_found_through_the_romdir() {
        // a pretend ROM: some reset code, then the table of contents, then a ROMVER file
        let mut rom = vec![0u8; 0x100];
        let entry = |name: &[u8], size: u32| {
            let mut e = [0u8; 16];
            e[..name.len()].copy_from_slice(name);
            e[12..].copy_from_slice(&size.to_le_bytes());
            e
        };
        rom[0x20..0x30].copy_from_slice(&entry(b"RESET", 0x20));
        rom[0x30..0x40].copy_from_slice(&entry(b"ROMDIR", 0x30));
        rom[0x40..0x50].copy_from_slice(&entry(b"ROMVER", 0x10));
        // RESET is 0x20 bytes at 0, ROMDIR 0x30 bytes at 0x20, so ROMVER is at 0x50
        rom[0x50..0x60].copy_from_slice(b"0110AC20000727\n\0");
        assert_eq!(romver(&rom).as_deref(), Some("0110AC20000727"));
    }
}

//! unknownbrackets' ps2autotests (github.com/unknownbrackets/ps2autotests): test programs whose
//! output on a real PS2 is in the `.expected` file next to each. GS2 runs each one with the real
//! BIOS and checks it prints exactly that.
//!
//! They run when `GS2_AUTOTESTS` names a clone of the repository (its `tests` folder has the
//! prebuilt `.elf` and `.irx` files), or is `1` for `~/.gs2/ps2autotests`; otherwise these skip
//! (and say so), as they do without a BIOS. (Opt-in for now: many of the EE-side ones don't
//! pass yet, see the resume notes, and the whole suite has to pass before anything is pushed.)
//! `GS2_AUTOTESTS_ONLY=cpu/iop` runs just the tests whose path starts so.
//!
//! How a test runs, without a PC on the other end (the tests were made with ps2link):
//! - An EE program (`.elf`) is loaded where the BIOS would start its first program (as fast
//!   boot does with a disc's), and its text comes out through the IOP's TTY.
//! - An IOP module (`.irx`) is put in the ROM as `rom0:ATAD`, which OSDSYS asks the IOP to load
//!   through LOADFILE, the same way ps2link loads one (see `swap_in_module`).
//!
//! Each test's text from "-- TEST BEGIN" to "-- TEST END" must match its `.expected` exactly
//! (line endings aside).

use gs2::ps2::Ps2;
use std::path::{Path, PathBuf};

/// The most instructions a test gets (about 2 seconds of PS2 time).
const LIMIT: u64 = 600_000_000;

fn root() -> Option<PathBuf> {
    let dir = match std::env::var("GS2_AUTOTESTS").ok()?.as_str() {
        "1" => {
            let home = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).ok()?;
            PathBuf::from(home).join(".gs2").join("ps2autotests")
        }
        d => PathBuf::from(d),
    };
    let tests = dir.join("tests");
    tests.is_dir().then_some(tests)
}

/// Every test under `dir`, as paths without the extension.
fn find(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            find(&p, out);
        } else if p.extension().is_some_and(|e| e == "expected") {
            let base = p.with_extension("");
            if base.with_extension("elf").exists() || base.with_extension("irx").exists() { out.push(base); }
        }
    }
}

/// Put an IOP module in the ROM where OSDSYS will load it: OSDSYS asks the IOP's LOADFILE
/// service to load `rom0:ATAD` (the hard disk driver) a little after it starts, just as
/// ps2link loads a test module. So the test goes in place of the PlayStation 1 driver (not
/// needed here), renamed ATAD, and the real ATAD is renamed out of the way. The sizes in the
/// ROM's directory stay as they are: the files' places in the ROM are worked out from them.
fn swap_in_module(rom: &mut [u8], irx: &[u8]) {
    let start = rom.windows(10).position(|w| w == b"RESET\0\0\0\0\0").expect("the ROM's directory");
    let (mut at, mut offset) = (start, 0usize);
    let (mut atad, mut donor) = (None, None);
    while rom[at] != 0 {
        let name = String::from_utf8_lossy(&rom[at..at + 10]).trim_end_matches('\0').to_string();
        let size = u32::from_le_bytes(rom[at + 12..at + 16].try_into().unwrap()) as usize;
        if name == "ATAD" { atad = Some(at); }
        if name == "PS1DRV" { donor = Some((at, offset, size)); }
        offset += (size + 15) & !15;
        at += 16;
    }
    let (entry, offset, size) = donor.expect("PS1DRV in the ROM");
    assert!(irx.len() <= size, "the module is bigger than the file it replaces");
    rom[offset..offset + irx.len()].copy_from_slice(irx);
    let atad = atad.expect("ATAD in the ROM");
    rom[atad..atad + 10].copy_from_slice(b"ATAX\0\0\0\0\0\0");
    rom[entry..entry + 10].copy_from_slice(b"ATAD\0\0\0\0\0\0");
}

/// Run one test; its text from "-- TEST BEGIN" to "-- TEST END" (or what there was of it).
fn run(rom: &[u8], base: &Path) -> String {
    let mut rom = rom.to_vec();
    let irx = base.with_extension("irx");
    let elf = if irx.exists() {
        swap_in_module(&mut rom, &std::fs::read(&irx).unwrap());
        None
    } else {
        Some(gs2::iso::parse_elf(&std::fs::read(base.with_extension("elf")).unwrap()).expect("an ELF"))
    };
    let mut ps2 = Ps2::new(rom);
    ps2.quiet();
    // the tests were made with ps2link, whose TTY takes all the text (the BIOS's says it took
    // none, and then the IOP's file service drops most of an EE program's printf)
    ps2.iop.host_tty = true;
    let mut elf = elf;
    let mut stop = None;
    for i in 1..=LIMIT {
        // the first user program the kernel starts: start the test instead
        if elf.is_some() && (0x0010_0000..0x0200_0000).contains(&ps2.ee.pc) {
            let e = elf.take().unwrap();
            for (addr, bytes, zeros) in &e.pieces {
                let at = (*addr & 0x1FFF_FFFF) as usize;
                ps2.bus.ram[at..at + bytes.len()].copy_from_slice(bytes);
                ps2.bus.ram[at + bytes.len()..at + bytes.len() + *zeros as usize].fill(0);
            }
            ps2.ee.set_pc(e.entry);
        }
        if let Err(e) = ps2.step() {
            stop = Some(format!("{e:?}"));
            break;
        }
        if i % 1_000_000 == 0 && ps2.bus.iop_io.console.contains("-- TEST END") { break; }
    }
    let text = ps2.bus.iop_io.console.replace('\r', "");
    let mut out = match text.find("-- TEST BEGIN") {
        Some(s) => match text[s..].find("-- TEST END") {
            Some(e) => text[s..s + e + "-- TEST END".len()].to_string(),
            None => text[s..].to_string(),
        },
        None => String::new(),
    };
    if let Some(s) = stop { out.push_str(&format!("\n[stopped: {s}]")); }
    out
}

/// Run every test under `area` (like "cpu/iop"); panics listing the ones that didn't match.
fn area(area: &str) {
    let Ok(bios) = gs2::bios::load(None) else { return eprintln!("skipping: no BIOS") };
    let Some(root) = root() else { return eprintln!("skipping: GS2_AUTOTESTS isn't set (see the top of tests/autotests.rs)") };
    let only = std::env::var("GS2_AUTOTESTS_ONLY").unwrap_or_default();
    let mut tests = vec![];
    find(&root.join(area), &mut tests);
    let mut failed = vec![];
    let mut ran = 0;
    for base in &tests {
        let name = base.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
        if !name.starts_with(&only) { continue; }
        ran += 1;
        let expected = std::fs::read_to_string(base.with_extension("expected")).unwrap().replace('\r', "");
        let got = run(&bios.rom, base);
        if got.trim_end() == expected.trim_end() {
            println!("ok   {name}");
        } else {
            let first = got.lines().zip(expected.lines()).position(|(a, b)| a != b).unwrap_or(got.lines().count().min(expected.lines().count()));
            println!("FAIL {name}: line {}: got {:?}, expected {:?}", first + 1, got.lines().nth(first).unwrap_or("(nothing)"), expected.lines().nth(first).unwrap_or("(nothing)"));
            failed.push(name);
        }
    }
    println!("{area}: {} of {ran} passed", ran - failed.len());
    assert!(failed.is_empty(), "{} failed: {failed:?}", failed.len());
}

#[test]
fn cpu_ee() { area("cpu/ee"); }
#[test]
fn cpu_ee_cop0() { area("cpu/ee_cop0"); }
#[test]
fn cpu_ee_fpu() { area("cpu/ee_fpu"); }
#[test]
fn cpu_ee_simd() { area("cpu/ee_simd"); }
#[test]
fn cpu_iop() { area("cpu/iop"); }
#[test]
fn cpu_vu0_macro() { area("cpu/vu0_macro"); }
#[test]
fn dma() { area("dma"); }
#[test]
fn gs() { area("gs"); }
#[test]
fn kernel_ee() { area("kernel/ee"); }
#[test]
fn kernel_iop() { area("kernel/iop"); }
#[test]
fn memory() { area("memory"); }
#[test]
fn vu() { area("vu"); }

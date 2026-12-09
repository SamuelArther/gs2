//! Boot the real PS2 BIOS (if there is one in ~/.gs2/bios/) and check how far it gets: the EE's
//! own start-up, the IOP's start-up and the handshake between the two, and then the PS2's menu
//! program (OSDSYS) starting and loading its files from the BIOS ROM through the IOP.
//! Skips (and says so) when there's no BIOS, because GS2 can't come with one.

use gs2::ee::Stop;
use gs2::io::Access;
use gs2::ps2::Ps2;

fn boot() -> Option<Ps2> {
    match gs2::bios::load(None) {
        Ok(b) => {
            let mut ps2 = Ps2::new(b.rom);
            ps2.quiet();
            Some(ps2)
        }
        Err(e) => {
            eprintln!("skipping the BIOS boot test: {e}");
            None
        }
    }
}

/// Run until `done` says so (or `limit` EE instructions). The IOP must never stop.
fn run_until(ps2: &mut Ps2, limit: u64, mut done: impl FnMut(&Ps2) -> bool) -> Option<Stop> {
    for _ in 0..limit {
        if let Err(stop) = ps2.step() {
            assert!(!matches!(stop, Stop::Iop { .. }), "the IOP stopped: {stop}\nIOP printed:\n{}", ps2.bus.iop_io.console);
            return Some(stop);
        }
        if done(ps2) { break; }
    }
    None
}

#[test]
fn bios_initialises_the_ee_and_asks_for_the_iop() {
    let Some(mut ps2) = boot() else { return };
    // run until the BIOS first asks SBUS_SMFLG whether the IOP is ready
    let stop = run_until(&mut ps2, 60_000_000, |p| matches!(p.bus.io.last, Some(Access { write: false, addr: 0x1000_F230, .. })));
    assert_eq!(stop, None);
    let said = &ps2.bus.io.console;
    println!("BIOS printed:\n{said}\nasked for the IOP after {} instructions, PC {:#010x}", ps2.ee.steps, ps2.ee.pc);
    assert!(said.contains("Total accessable memory size: 32 MB"), "RAM setup worked");
    for part in ["GS", "INTC", "TIMER", "DMAC", "VU1", "VIF1", "GIF", "VU0", "VIF0", "IPU", "FPU", "User Memory", "Scratch Pad"] {
        assert!(said.contains(&format!("# Initialize {part} ...")), "initialised {part}");
    }
    assert!(said.contains("# Initialize Done."));
    assert!(said.contains("CPUID=2e20"), "the BIOS saw an R5900's PRId");
    assert!(said.contains("32M"));
    assert!(matches!(ps2.bus.io.last, Some(Access { write: false, addr: 0x1000_F230, .. })), "got as far as the IOP handshake");
}

#[test]
fn the_iop_boots_and_shakes_hands_with_the_ee() {
    let Some(mut ps2) = boot() else { return };
    // the IOP boots its kernel, then the EE asks it (over the SIF) to load OSDSYS, the menu
    // program, and then to reboot with the menu's set of modules
    let stop = run_until(&mut ps2, 100_000_000, |p| p.ee.steps % 10_000 == 0 && p.bus.iop_io.console.contains("Get Reboot Request From EE"));
    let iop = ps2.bus.iop_io.console.clone();
    println!("IOP printed:\n{iop}\nafter {} EE / {} IOP instructions", ps2.ee.steps, ps2.iop.steps);
    assert_eq!(stop, None);

    // the IOP's own start-up, exactly what a real PS2 says on its debug output
    assert!(iop.contains("PlayStation 2 ======== Hard reset boot"));
    assert!(iop.contains(" ROMGEN=2000-0727, IOP info (CPUID=1f, CACH_CONFIG=1edd8, 2MB, IOP mode)"));
    assert!(iop.contains("IOP Realtime Kernel Ver.0.9.1"));
    for module in ["Reboot service module", "cdvd driver module", "Load File service", "Multi Threaded Fileio module", "iop heap service"] {
        assert!(iop.contains(module), "the IOP loaded {module}");
    }

    // the handshake, through the real SBUS registers: the EE gave the IOP its buffer address
    // (MSCOM) and said hello (MSFLG 0x10000); the IOP said "SIF ready" (SMFLG 0x10000) and
    // "SIF commands ready" (0x20000); and the EE saw it and cleared it again
    let log = &ps2.bus.sif.flag_log;
    let ee_wrote = |reg: u32| log.iter().any(|&(ee, r, _)| ee && r == reg);
    assert!(log.iter().any(|&(ee, r, v)| ee && r == 0x1000_F200 && v != 0), "EE sent MSCOM");
    assert!(log.iter().any(|&(ee, r, v)| ee && r == 0x1000_F220 && v & 0x10000 != 0), "EE set MSFLG 0x10000");
    assert!(log.iter().any(|&(ee, r, v)| !ee && r & 0xFF == 0x30 && v & 0x10000 != 0), "IOP set SMFLG 0x10000");
    assert!(log.iter().any(|&(ee, r, v)| !ee && r & 0xFF == 0x30 && v & 0x20000 != 0), "IOP set SMFLG 0x20000");
    assert!(ee_wrote(0x1000_F230), "the EE saw the IOP's flags and acknowledged them");

    // and real SIF DMA traffic: the EE's requests went to the IOP, and OSDSYS came back
    assert!(iop.contains("Loaded, rom0:OSDSYS"));
    assert!(iop.contains("start address 0x100008"));
    assert!(ps2.bus.sif.words_to_iop > 0);
    assert!(ps2.bus.sif.words_to_ee > 70_000, "OSDSYS is about 300 KB");
}

#[test]
fn osdsys_runs_and_loads_its_files_through_the_iop() {
    let Some(mut ps2) = boot() else { return };
    // How far the BIOS gets today: OSDSYS restarts the IOP with its own modules, loads its
    // fonts, sounds, textures and icons from the ROM, sets up sound, looks for the DVD player
    // ROM (rom1), and then uses VU0 for the first time, which GS2 can't do yet.
    let stop = run_until(&mut ps2, 600_000_000, |p| p.ee.steps % 10_000 == 0 && p.bus.iop_io.console.contains("rom1:DVDID"));
    let (ee, iop) = (&ps2.bus.io.console, &ps2.bus.iop_io.console);
    println!("stopped: {stop:?}\nafter {} EE / {} IOP instructions\nIOP printed:\n{iop}", ps2.ee.steps, ps2.iop.steps);
    assert!(ee.contains("# Restart Without Memory Clear Done."), "the EE kernel restarted for OSDSYS");
    assert!(iop.contains("PlayStation 2 ======== Update reboot complete"), "the IOP rebooted with OSDSYS's modules");
    assert!(iop.contains("Pad driver. for OSD"));
    assert!(iop.contains("open name rom0:ROMVER"));
    for file in ["FONTM", "FNTASCII", "SNDBOOTH", "TEXOPNGD", "ICOBDISC", "TZLIST"] {
        assert!(iop.contains(&format!("open name rom0:{file} ")), "OSDSYS loaded {file}");
    }
    assert!(iop.contains("open name rom1:DVDID"), "and went looking for the DVD player");
    assert!(ps2.bus.sif.words_to_ee > 1_000_000, "about 6 MB came from the IOP");
    assert!(ps2.bus.iop_io.sio2.transfers > 0, "the pad driver talked to SIO2 (nothing plugged in)");
}

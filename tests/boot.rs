//! Boot the real PS2 BIOS (if there is one in ~/.gs2/bios/) and check it gets through all of the
//! EE's own start-up, up to where it starts waiting for the IOP (which GS2 doesn't have yet).
//! Skips (and says so) when there's no BIOS, because GS2 can't come with one.

use gs2::io::Access;
use gs2::ps2::Ps2;

#[test]
fn bios_initialises_the_ee_and_waits_for_the_iop() {
    let bios = match gs2::bios::load(None) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("skipping the BIOS boot test: {e}");
            return;
        }
    };
    let mut ps2 = Ps2::new(bios.rom);
    ps2.bus.io.verbose = false;

    // run until the BIOS first asks SBUS_SMFLG whether the IOP is ready
    let mut asked_iop = false;
    for _ in 0..60_000_000u64 {
        if let Err(stop) = ps2.step() { panic!("stopped after {} instructions: {stop}", ps2.ee.steps); }
        if let Some(Access { write: false, addr: 0x1000_F230, .. }) = ps2.bus.io.last {
            asked_iop = true;
            break;
        }
    }
    let said = &ps2.bus.io.console;
    println!("BIOS printed:\n{said}\nasked for the IOP after {} instructions, PC {:#010x}", ps2.ee.steps, ps2.ee.pc);
    assert!(said.contains("Total accessable memory size: 32 MB"), "RAM setup worked");
    for part in ["GS", "INTC", "TIMER", "DMAC", "VU1", "VIF1", "GIF", "VU0", "VIF0", "IPU", "FPU", "User Memory", "Scratch Pad"] {
        assert!(said.contains(&format!("# Initialize {part} ...")), "initialised {part}");
    }
    assert!(said.contains("# Initialize Done."));
    assert!(said.contains("CPUID=2e20"), "the BIOS saw an R5900's PRId");
    assert!(said.contains("32M"));
    assert!(asked_iop, "got as far as the IOP handshake");
}

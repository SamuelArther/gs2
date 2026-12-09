//! Start a real game disc (GTA III, if there's an image of it in ~/Games/PS2, or the ISO named
//! by GS2_DISC) with fast boot, and check how far it gets: the game's program loads from the
//! disc, restarts the IOP with the disc's own IOP kernel and modules (read through the CDVD
//! drive and IOP DMA channel 3), loads its pad, sound and memory card drivers, starts the sound
//! chip (SPU2), and starts working the IPU (the MPEG decoder, for its intro movies).
//! Skips (and says so) when there's no BIOS or no disc image.

use gs2::ps2::Ps2;
use std::path::PathBuf;

fn disc() -> Option<PathBuf> {
    if let Ok(d) = std::env::var("GS2_DISC") { return Some(d.into()); }
    let home = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).ok()?;
    std::fs::read_dir(PathBuf::from(home).join("Games").join("PS2")).ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("Grand Theft Auto III")))
}

#[test]
fn gta3_fast_boots_loads_its_iop_modules_from_the_disc_and_starts_sound() {
    let Ok(bios) = gs2::bios::load(None) else { return eprintln!("skipping: no BIOS") };
    let Some(iso) = disc() else { return eprintln!("skipping: no GTA III disc image") };
    let mut ps2 = Ps2::new(bios.rom);
    ps2.quiet();
    ps2.insert_disc(&iso).unwrap();
    ps2.fast_boot = true;
    let ipu = |p: &Ps2| p.bus.io.touches.get(&0x1000_2010).copied().unwrap_or(0);
    for i in 0..600_000_000u64 {
        ps2.step().unwrap();
        if i % 100_000 == 0 && ipu(&ps2) > 1000 { break; }
    }
    let note = ps2.boot_note.clone().unwrap_or_default();
    assert!(note.starts_with("fast boot: cdrom0:\\SLUS_200.62;1"), "{note}");
    let iop = &ps2.bus.iop_io.console;
    assert!(iop.contains("IOP Realtime Kernel Ver. 2.1"), "the disc's IOP kernel didn't start:\n{iop}");
    for m in ["SIO2MAN", "PADMAN", "LIBSD", "SDRDRV", "MCSERV"] {
        assert!(iop.contains(&format!("cdrom0:\\SYSTEM\\{m}.IRX")), "{m} wasn't loaded:\n{iop}");
    }
    assert!(ps2.bus.iop_io.cdvd.sectors_read > 100, "only {} sectors read", ps2.bus.iop_io.cdvd.sectors_read);
    // the sound library starts the SPU2 (waiting for its STATX) and keys every voice on once
    assert_eq!(ps2.bus.iop_io.spu2.key_ons, [24, 24]);
    assert!(ipu(&ps2) > 1000, "the game didn't get to the IPU");
}

//! gs2: run the PS2 BIOS on GS2's EE and report how far it got. No window, no sound.

use gs2::io::reg_name;
use gs2::ps2::{Outcome, Ps2};
use std::collections::BTreeSet;

/// Who and what this is (fROM0 is the family of emulators GS2 belongs to; it's a beta until
/// it's completely done).
const BANNER: &str = concat!("GS2 ", env!("CARGO_PKG_VERSION"), " beta, part of fROM0. \u{a9} fROM0, Samuel Arther 2026");

const USAGE: &str = "usage: gs2 [--bios FILE] [--disc ISO] [--fast-boot] [--screenshot FILE.png] [--wav FILE.wav] [--memcard FILE] [--no-memcard] [--press BUTTONS@WHEN]... [--steps N] [--trace] [--trace-iop]

  --bios FILE   the PS2 BIOS to run (default: the 4 MB file in ~/.gs2/bios/); a copy
                is kept in ~/.gs2/bios/ so it's found from then on
  (a file given on its own, or dropped onto gs2, is the BIOS if it's 4 MB, else a disc)
  --disc ISO    put this disc image in the drive
  --fast-boot   start the disc's program straight away (skip the BIOS menu)
  --screenshot FILE.png
                save what's on the TV at the end
  --wav FILE.wav
                save what came out of the sound chip (48 kHz stereo)
  --memcard FILE
                the memory card in slot 1 (a raw 8 MB image; default
                ~/.gs2/memcards/slot1.ps2): made and formatted if it isn't there,
                saved back at the end if anything was written to it
  --no-memcard  leave the memory card slots empty
  --press BUTTONS@WHEN
                hold buttons on the controller for a tenth of a second, WHEN
                instructions in (like start@1500M or cross+up@2.5G); names: start select
                cross circle square triangle up down left right l1 l2 l3 r1 r2 r3
  --steps N     how many instructions to run (default 50,000,000)
  --trace       print every EE instruction as it runs (use a small --steps!)
  --trace-iop   print every IOP instruction as it runs";

fn main() {
    let mut bios_choice = None;
    let mut disc = None;
    let mut fast_boot = false;
    let mut screenshot: Option<String> = None;
    let mut wav: Option<String> = None;
    let mut memcard = Some(gs2::iop::memcard::default_dir().join("slot1.ps2"));
    let mut presses = vec![];
    let mut steps: u64 = 50_000_000;
    let mut trace = false;
    let mut trace_iop = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--bios" => bios_choice = args.next(),
            "--disc" => disc = args.next(),
            "--fast-boot" => fast_boot = true,
            "--screenshot" => screenshot = args.next(),
            "--wav" => wav = args.next(),
            "--memcard" => memcard = args.next().map(Into::into),
            "--no-memcard" => memcard = None,
            "--press" => presses.push(press(&args.next().unwrap_or_default())),
            "--steps" => {
                let n = args.next().unwrap_or_default().replace(['_', ','], "");
                steps = n.parse().unwrap_or_else(|_| fail("--steps needs a number"));
            }
            "--trace" => trace = true,
            "--trace-iop" => trace_iop = true,
            "-h" | "--help" => { println!("{BANNER}\n\n{USAGE}"); return; }
            // a file given on its own (as when it's dropped onto gs2): a 4 MB one is a BIOS,
            // anything else a disc image
            other if !other.starts_with('-') && std::path::Path::new(other).is_file() => {
                let size = std::fs::metadata(other).map(|m| m.len()).unwrap_or(0);
                if size == gs2::bus::BIOS_SIZE as u64 { bios_choice = Some(other.to_string()) } else { disc = Some(other.to_string()) }
            }
            other => fail(&format!("I don't know \"{other}\"\n\n{USAGE}")),
        }
    }

    println!("[gs2] {BANNER}");
    let bios = gs2::bios::load(bios_choice.as_deref()).unwrap_or_else(|e| fail(&e));
    let known = bios.known_as().map(|n| format!(" [{n}]")).unwrap_or_else(|| " [not a dump GS2 knows]".into());
    println!("[gs2] BIOS: {}{known}", bios.path.display());
    println!("[gs2] md5 {}, version {}", bios.md5, bios.version.as_deref().unwrap_or("?"));
    // a BIOS from somewhere else: keep a copy where GS2 looks, so it works next time without
    // saying where (even if the original goes)
    if bios_choice.is_some() {
        match gs2::bios::keep_copy(&bios, &gs2::bios::bios_dir()) {
            Ok(Some(to)) => println!("[gs2] Saved your BIOS to {}, so it keeps working even if you delete the original", to.display()),
            Ok(None) => {}
            Err(e) => println!("[gs2] (couldn't keep a copy of the BIOS: {e})"),
        }
    }

    let mut ps2 = Ps2::new(bios.rom);
    if let Some(d) = &disc {
        ps2.insert_disc(std::path::Path::new(d)).unwrap_or_else(|e| fail(&format!("can't open the disc image {d}: {e}")));
        println!("[gs2] disc: {d}");
    }
    ps2.fast_boot = fast_boot;
    ps2.presses = presses;
    ps2.trace = trace;
    ps2.trace_iop = trace_iop;
    ps2.bus.iop_io.spu2.capture = wav.is_some();
    if let Some(f) = &memcard {
        let card = gs2::iop::memcard::Memcard::open(f).unwrap_or_else(|e| fail(&format!("can't open the memory card {}: {e}", f.display())));
        ps2.bus.iop_io.sio2.memcards[0] = Some(card);
        println!("[gs2] memory card in slot 1: {}", f.display());
    }
    let started = std::time::Instant::now();
    // run everything but the last 2000 instructions, then watch those closely
    // to see where the BIOS is spending its time
    let watch = steps.min(2000);
    let mut outcome = ps2.run(steps - watch);
    let mut recent = BTreeSet::new();
    let mut recent_iop = BTreeSet::new();
    if outcome == Outcome::Finished {
        for _ in 0..watch {
            recent.insert(ps2.ee.pc);
            recent_iop.insert(ps2.iop.pc);
            if let Err(stop) = ps2.step() { outcome = Outcome::Stopped(stop); break; }
        }
    }
    let secs = started.elapsed().as_secs_f64();
    if let Some(n) = &ps2.boot_note { println!("[gs2] {n}"); }
    if let Some(f) = &screenshot {
        match ps2.bus.gif.gs.picture() {
            Some((w, h, px)) => match std::fs::write(f, gs2::png::encode(w, h, &px)) {
                Ok(()) => println!("[gs2] saved the picture ({w}x{h}) to {f}"),
                Err(e) => println!("[gs2] couldn't save {f}: {e}"),
            },
            None => println!("[gs2] no picture to save: the display is off"),
        }
    }

    if let (Some(f), Some(card)) = (&memcard, &mut ps2.bus.iop_io.sio2.memcards[0]) {
        match card.save(f) {
            Ok(true) => println!("[gs2] saved the memory card ({} commands) to {}", card.commands, f.display()),
            Ok(false) => println!("[gs2] the memory card wasn't written to ({} commands)", card.commands),
            Err(e) => println!("[gs2] couldn't save the memory card to {}: {e}", f.display()),
        }
    }
    if let Some(f) = &wav {
        let audio = ps2.bus.iop_io.spu2.take_audio();
        let secs = audio.len() as f64 / 2.0 / gs2::iop::spu2::SAMPLE_RATE as f64;
        match std::fs::write(f, gs2::iop::spu2::wav(&audio)) {
            Ok(()) => println!("[gs2] saved {secs:.2} seconds of sound to {f}"),
            Err(e) => println!("[gs2] couldn't save {f}: {e}"),
        }
    }

    println!();
    match &outcome {
        Outcome::Finished => println!("[gs2] ran all {} instructions", ps2.ee.steps),
        Outcome::Stopped(stop) => println!("[gs2] stopped after {} instructions: {stop}", ps2.ee.steps),
    }
    println!("[gs2] PC = {:#010x}   ({:.1} million instructions a second)", ps2.ee.pc, ps2.ee.steps as f64 / secs / 1e6);
    if outcome == Outcome::Finished && !recent.is_empty() {
        let (lo, hi) = (recent.first().unwrap(), recent.last().unwrap());
        println!("[gs2] the last {watch} instructions were all between {lo:#010x} and {hi:#010x} ({} different addresses)", recent.len());
    }
    println!("[gs2] IOP: PC = {:#010x}, {} instructions", ps2.iop.pc, ps2.iop.steps);
    if outcome == Outcome::Finished && !recent_iop.is_empty() {
        let (lo, hi) = (recent_iop.first().unwrap(), recent_iop.last().unwrap());
        println!("[gs2] meanwhile the IOP was between {lo:#010x} and {hi:#010x} ({} different addresses)", recent_iop.len());
    }
    let sif = &ps2.bus.sif;
    println!("[gs2] SIF: MSFLG={:#x} SMFLG={:#x} MSCOM={:#x} SMCOM={:#x}, {} words EE->IOP, {} words IOP->EE",
        sif.msflg, sif.smflg, sif.mscom, sif.smcom, sif.words_to_iop, sif.words_to_ee);
    let d = &ps2.bus.iop_io.dma;
    println!("[gs2] SIF DMA: EE ch5 CHCR={:#x} ch6 CHCR={:#x} TADR={:#x}, IOP ch9 CHCR={:#x} ch10 CHCR={:#x}, FIFOs {} / {} words waiting",
        ps2.bus.dmac.ch[5].chcr, ps2.bus.dmac.ch[6].chcr, ps2.bus.dmac.ch[6].tadr, d.chcr[9], d.chcr[10], sif.fifo0.len(), sif.fifo1.len());
    println!("[gs2] IOP DMA: DPCR={:#x} DPCR2={:#x} DICR={:#x} DICR2={:#x} DMACEN={:#x} DMACINTEN={:#x}, I_STAT={:#x} I_MASK={:#x} I_CTRL={}, SR={:#x}",
        d.dpcr, d.dpcr2, d.dicr, d.dicr2, d.dmacen, d.dmacinten, ps2.bus.iop_io.i_stat, ps2.bus.iop_io.i_mask, ps2.bus.iop_io.i_ctrl, ps2.iop.sr);
    if !sif.flag_log.is_empty() {
        println!("[gs2] the EE/IOP handshake (first {} changes to the SBUS registers):", sif.flag_log.len().min(12));
        for (ee, reg, v) in sif.flag_log.iter().take(12) {
            let name = gs2::io::reg_name(0x1000_F200 | (reg & 0xFF)).unwrap_or_default();
            println!("         {} wrote {name}, now {v:#x}", if *ee { "EE " } else { "IOP" });
        }
    }
    let describe = |a: &gs2::io::Access| {
        let name = reg_name(a.addr).map(|n| format!(" ({n})")).unwrap_or_default();
        format!("{} {:#010x}{name} = {:#010x}", if a.write { "write" } else { "read " }, a.addr, a.value)
    };
    if let Some(a) = &ps2.bus.io.last { println!("[gs2] last I/O register touched: {}", describe(a)); }
    if let Some(a) = &ps2.bus.io.last_stub { println!("[gs2] last not-really-emulated one: {}", describe(a)); }
    let mut busiest: Vec<_> = ps2.bus.io.touches.iter().collect();
    busiest.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    if !busiest.is_empty() {
        println!("[gs2] most-touched stub registers:");
        for (addr, n) in busiest.iter().take(8) {
            let name = reg_name(**addr).map(|n| format!(" ({n})")).unwrap_or_default();
            println!("         {addr:#010x}{name}: {n} times");
        }
    }
    let iop_describe = |a: &gs2::iop::io::Access| {
        let name = gs2::iop::io::reg_name(a.addr).map(|n| format!(" ({n})")).unwrap_or_default();
        format!("{} {:#010x}{name} = {:#010x}", if a.write { "write" } else { "read " }, a.addr, a.value)
    };
    if let Some(a) = &ps2.bus.iop_io.last { println!("[gs2] the IOP's last I/O register: {}", iop_describe(a)); }
    let mut busiest: Vec<_> = ps2.bus.iop_io.touches.iter().collect();
    busiest.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    if !busiest.is_empty() {
        println!("[gs2] the IOP's most-touched stub registers:");
        for (addr, n) in busiest.iter().take(8) {
            let name = gs2::iop::io::reg_name(**addr).map(|n| format!(" ({n})")).unwrap_or_default();
            println!("         {addr:#010x}{name}: {n} times");
        }
    }
    if !ps2.bus.io.console.is_empty() {
        println!("[gs2] the EE printed:\n{}", ps2.bus.io.console);
    }
    if !ps2.bus.iop_io.console.is_empty() {
        println!("[gs2] the IOP printed:\n{}", ps2.bus.iop_io.console);
    }
    if matches!(outcome, Outcome::Stopped(_)) { std::process::exit(1); }
}

fn fail(msg: &str) -> ! {
    eprintln!("[gs2] {msg}");
    std::process::exit(2);
}

/// A `--press` argument: buttons joined with +, an @, and when (a number, or with M or G).
fn press(arg: &str) -> gs2::ps2::Press {
    let bad = || -> ! { fail(&format!("--press wants BUTTONS@WHEN, like start@1500M, not \"{arg}\"")) };
    let Some((names, when)) = arg.split_once('@') else { bad() };
    let mut buttons = 0;
    for n in names.split('+') {
        let Some(b) = gs2::iop::pad::button(n) else { bad() };
        buttons |= b;
    }
    let when = when.replace(['_', ','], "").to_ascii_uppercase();
    let (num, scale) = match when.strip_suffix('G') {
        Some(n) => (n.to_string(), 1e9),
        None => match when.strip_suffix('M') { Some(n) => (n.to_string(), 1e6), None => (when.clone(), 1.0) },
    };
    let Ok(n) = num.parse::<f64>() else { bad() };
    // a tenth of a second at the EE's 294.912 MHz
    gs2::ps2::Press { at: (n * scale) as u64, len: 29_491_200, buttons }
}

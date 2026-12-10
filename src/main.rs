//! gs2: run the PS2 BIOS (and a disc) on GS2: in a window to play it (a game, from the list or
//! --disc), or without one to report how far it got, with the picture, sound and video saved to
//! files.

mod picker;
mod window;

use gs2::io::reg_name;
use gs2::ps2::{Outcome, Ps2};
use std::collections::BTreeSet;

/// Who and what this is (fROM0 is the family of emulators GS2 belongs to; it's a beta until
/// it's completely done).
const BANNER: &str = concat!("GS2 ", env!("CARGO_PKG_VERSION"), " beta, part of fROM0. \u{a9} fROM0, Samuel Arther 2026");

const USAGE: &str = "usage: gs2                  pick a game from your games folder (~/Games/PS2) and play it in a window
       gs2 romdir [FOLDER]  show (or change) where your games are
       gs2 --disc ISO       play that disc image in a window
       gs2 [--bios FILE] [--disc ISO] [--fast-boot] [--screenshot FILE.png] [--wav FILE.wav] [--video FILE.mp4] [--memcard FILE] [--no-memcard] [--press BUTTONS@WHEN]... [--steps N] [--trace] [--trace-iop] [--window] [--hidden] [--frames N]

  A game (from the list, --disc, or dropped onto gs2) plays in a window. With --screenshot,
  --wav, --video, --steps, --trace or --trace-iop there's no window: GS2 runs that many
  instructions (50 million unless --steps says) and reports how far it got.

  --bios FILE   the PS2 BIOS to run (default: the 4 MB file in ~/.gs2/bios/); a copy
                is kept in ~/.gs2/bios/ so it's found from then on
  (a file given on its own, or dropped onto gs2, is the BIOS if it's 4 MB, else a disc)
  --disc ISO    put this disc image in the drive
  --fast-boot   start the disc's program straight away (skip the BIOS menu)
  --screenshot FILE.png
                save what's on the TV at the end
  --wav FILE.wav
                save what came out of the sound chip (48 kHz stereo)
  --video FILE.mp4
                record what's on the TV (30 frames a second) with the sound, as
                an MP4 (needs ffmpeg on your PATH)
  --memcard FILE
                the memory card in slot 1 (a raw 8 MB image; default
                ~/.gs2/memcards/slot1.ps2): made (blank) if it isn't there,
                saved back at the end if anything was written to it
  --no-memcard  leave the memory card slots empty
  --press BUTTONS@WHEN[/FOR]
                hold buttons on the controller WHEN instructions in (like start@1500M
                or cross+up@2.5G), for a tenth of a second or FOR seconds (start@9G/2s);
                names: start select cross circle square triangle up down left right
                l1 l2 l3 r1 r2 r3
  --steps N     how many instructions to run (default 50,000,000; 1500M and 2.5G work too)
  --trace       print every EE instruction as it runs (use a small --steps!)
  --trace-iop   print every IOP instruction as it runs
  --window      play in a window even with the options above (or with no disc: the BIOS's
                menu); --steps then stops it after that many instructions, --screenshot
                saves the window's last picture and --wav the sound it played
  --hidden      the window, but never shown and with no sound device (for tests)
  --frames N    close the window after N TV fields (60 a second on a real PS2)

the window's keys:
";
const USAGE_END: &str = "

exit codes: 0 ran all the instructions; 1 the PS2 hit something GS2 can't do yet;
  2 a problem with what was asked (a file, an option); 3 GS2 hit a bug in itself (a panic)
  and stopped: the memory card was saved to a separate rescue file beside it
  (CARD.rescue-YYYYMMDD-HHMMSS.ps2) and the card file itself was left as it was";

fn main() {
    catch_panics();
    let usage = format!("{USAGE}{}{USAGE_END}", window::KEYS_HELP);
    let mut bios_choice = None;
    let mut disc = None;
    let mut fast_boot = false;
    let mut screenshot: Option<String> = None;
    let mut wav: Option<String> = None;
    let mut video: Option<String> = None;
    let mut memcard = Some(gs2::iop::memcard::default_dir().join("slot1.ps2"));
    let mut presses = vec![];
    let mut steps: u64 = 50_000_000;
    let mut trace = false;
    let mut trace_iop = false;
    let (mut window_asked, mut hidden, mut frames, mut steps_given) = (false, false, None, false);
    // just `gs2`: pick a game from your games folder and put it in the drive
    let all: Vec<String> = std::env::args().skip(1).collect();
    match all.first().map(String::as_str) {
        None => match picker::pick_game() {
            Some(game) => disc = Some(game.to_string_lossy().into_owned()),
            None => std::process::exit(2),
        },
        Some("romdir") => return picker::romdir_command(&all[1..]),
        Some(_) => {}
    }
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--bios" => bios_choice = args.next(),
            "--disc" => disc = args.next(),
            "--fast-boot" => fast_boot = true,
            "--screenshot" => screenshot = args.next(),
            "--wav" => wav = args.next(),
            "--video" => video = args.next(),
            "--memcard" => memcard = args.next().map(Into::into),
            "--no-memcard" => memcard = None,
            "--press" => presses.push(press(&args.next().unwrap_or_default())),
            "--steps" => {
                let n = args.next().unwrap_or_default();
                steps = count(&n).unwrap_or_else(|| fail("--steps needs a number (like 50000000, 1500M or 2.5G)"));
                steps_given = true;
            }
            "--window" => window_asked = true,
            "--hidden" => hidden = true,
            "--frames" => {
                let n = args.next().unwrap_or_default();
                frames = Some(count(&n).unwrap_or_else(|| fail("--frames needs a number of TV fields (like 600)")));
            }
            "--trace" => trace = true,
            "--trace-iop" => trace_iop = true,
            "-h" | "--help" => { println!("{BANNER}\n\n{usage}"); return; }
            // a file given on its own (as when it's dropped onto gs2): a 4 MB one is a BIOS,
            // anything else a disc image
            other if !other.starts_with('-') && std::path::Path::new(other).is_file() => {
                let size = std::fs::metadata(other).map(|m| m.len()).unwrap_or(0);
                if size == gs2::bus::BIOS_SIZE as u64 { bios_choice = Some(other.to_string()) } else { disc = Some(other.to_string()) }
            }
            other => fail(&format!("I don't know \"{other}\"\n\n{usage}")),
        }
    }
    // a game plays in a window, unless it's asked for something only the windowless run does
    // (tests and tools depend on those staying exactly as they are)
    let headless_only = screenshot.is_some() || wav.is_some() || video.is_some() || steps_given || trace || trace_iop;
    let window = window_asked || hidden || frames.is_some() || (disc.is_some() && !headless_only);
    if window && video.is_some() { fail("--video doesn't go with the window (leave out --window, --hidden and --frames)"); }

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
    ps2.bus.iop_io.spu2.capture = wav.is_some() || video.is_some();
    if let Some(f) = &memcard {
        let card = gs2::iop::memcard::Memcard::open(f).unwrap_or_else(|e| fail(&format!("can't open the memory card {}: {e}", f.display())));
        ps2.bus.iop_io.sio2.memcards[0] = Some(card);
        println!("[gs2] memory card in slot 1: {}", f.display());
    }
    let started = std::time::Instant::now();
    // run everything but the last 2000 instructions, then watch those closely
    // to see where the BIOS is spending its time (not in the window)
    let watch = if window { 0 } else { steps.min(2000) };
    let window_options = window.then(|| window::Options {
        name: disc.as_deref().map(|d| std::path::Path::new(d).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default())
            .unwrap_or_else(|| "PS2 BIOS (no disc)".into()),
        hidden,
        frames,
        steps: steps_given.then_some(steps),
        screenshot: screenshot.clone(),
        record_audio: wav.is_some(),
    });
    if let Some(w) = &window_options {
        println!("[gs2] {}: {}\n{}", if w.hidden { "in a hidden window" } else { "playing in a window" }, w.name, window::KEYS_HELP);
    }
    let mut recorder = video.as_ref().map(|f| Recorder::start(f).unwrap_or_else(|e| fail(&e)));
    let test_panic = TestPanic::from_env();
    // A bug in GS2 (a panic, on this thread or the GS's drawing thread) is caught here, around
    // the whole run (nothing is added to each step), and `rescue` saves the memory card and
    // stops cleanly: see rescue.rs.
    PANICKED.lock().unwrap_or_else(|e| e.into_inner()).guarded = true;
    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let run = |ps2: &mut Ps2, n: u64| match &test_panic {
            None => ps2.run(n),
            Some(t) => t.run(ps2, n),
        };
        let mut window_audio = None;
        let mut outcome = match recorder.as_mut() {
            None if window_options.is_some() => {
                let w = window_options.as_ref().unwrap();
                let ended = window::play(&mut ps2, w, &mut |ps2, n| run(ps2, n)).unwrap_or_else(|e| fail(&format!("can't open the window: {e}")));
                window_audio = Some(ended.audio);
                ended.outcome
            }
            None => run(&mut ps2, steps - watch),
            Some(r) => {
                // a frame every two fields
                let mut left = steps - watch;
                loop {
                    let n = left.min(Recorder::PER_FRAME);
                    let o = run(&mut ps2, n);
                    left -= n;
                    r.frame(ps2.bus.gif.gs.picture());
                    if o != Outcome::Finished || left == 0 { break o; }
                }
            }
        };
        let mut recent = BTreeSet::new();
        let mut recent_iop = BTreeSet::new();
        if outcome == Outcome::Finished {
            for _ in 0..watch {
                recent.insert(ps2.ee.pc);
                recent_iop.insert(ps2.iop.pc);
                if let Err(stop) = ps2.step() { outcome = Outcome::Stopped(stop); break; }
            }
        }
        // the drawing thread has done everything (a bug there shows up here at the latest)
        drop(ps2.bus.gif.gs.raster());
        let secs = started.elapsed().as_secs_f64();
        if let Some(n) = &ps2.boot_note { println!("[gs2] {n}"); }
        if let (Some(f), false) = (&screenshot, window) { // (the window saves its own)
            match ps2.bus.gif.gs.picture() {
                Some((w, h, px)) => match std::fs::write(f, gs2::png::encode(w, h, &px)) {
                    Ok(()) => println!("[gs2] saved the picture ({w}x{h}) to {f}"),
                    Err(e) => println!("[gs2] couldn't save {f}: {e}"),
                },
                None => println!("[gs2] no picture to save: the display is off"),
            }
        }
        (outcome, recent, recent_iop, secs, window_audio)
    }));
    let (outcome, recent, recent_iop, secs, window_audio) = match ran {
        Ok(r) => r,
        Err(p) => rescue(&mut ps2, &*p, memcard.as_deref(), video.as_deref().zip(recorder), wav.as_deref()),
    };
    PANICKED.lock().unwrap_or_else(|e| e.into_inner()).guarded = false;

    if let (Some(f), Some(card)) = (&memcard, &mut ps2.bus.iop_io.sio2.memcards[0]) {
        match card.save(f) {
            Ok(true) => println!("[gs2] saved the memory card ({} commands) to {}", card.commands, f.display()),
            Ok(false) => println!("[gs2] the memory card wasn't written to ({} commands)", card.commands),
            Err(e) => println!("[gs2] couldn't save the memory card to {}: {e}", f.display()),
        }
    }
    let audio = window_audio.unwrap_or_else(|| ps2.bus.iop_io.spu2.take_audio());
    if let (Some(f), Some(r)) = (&video, recorder) {
        match r.finish(f, &audio) {
            Ok(frames) => println!("[gs2] saved {frames} frames ({:.1} seconds) with the sound to {f}", frames as f64 / 29.97),
            Err(e) => println!("[gs2] couldn't save the video {f}: {e}"),
        }
    }
    if let Some(f) = &wav {
        let secs = audio.len() as f64 / 2.0 / gs2::iop::spu2::SAMPLE_RATE as f64;
        match std::fs::write(f, gs2::iop::spu2::wav(&audio)) {
            Ok(()) => println!("[gs2] saved {secs:.2} seconds of sound to {f}"),
            Err(e) => println!("[gs2] couldn't save {f}: {e}"),
        }
    }

    println!();
    match &outcome {
        Outcome::Finished if window => println!("[gs2] ran {} instructions", ps2.ee.steps),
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

/// The first panic (a bug in GS2) on any thread: what it said, where, and on which thread.
/// While `guarded`, the panic hook just notes it and `rescue` tells the user; otherwise
/// Rust's usual panic message is printed too.
struct Panicked {
    guarded: bool,
    first: Option<(String, String, String)>,
}

static PANICKED: std::sync::Mutex<Panicked> = std::sync::Mutex::new(Panicked { guarded: false, first: None });

fn catch_panics() {
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let mut p = PANICKED.lock().unwrap_or_else(|e| e.into_inner());
        if p.first.is_none() {
            let place = info.location().map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column())).unwrap_or_else(|| "?".into());
            let thread = std::thread::current().name().unwrap_or("unnamed").to_string();
            p.first = Some((gs2::rescue::panic_message(info.payload()), place, thread));
        }
        let quiet = p.guarded && std::env::var_os("RUST_BACKTRACE").is_none();
        drop(p);
        if !quiet { usual(info); }
    }));
}

/// GS2 panicked while running the PS2 (`why`). Save the memory card to a rescue file
/// (never over the card file: the card in memory may be in the middle of a save), finish a
/// --video or --wav with what there is so far, say what happened and stop with `PANIC_EXIT`.
fn rescue(ps2: &mut Ps2, why: &(dyn std::any::Any + Send), memcard: Option<&std::path::Path>,
          video: Option<(&str, Recorder)>, wav: Option<&str>) -> ! {
    use std::panic::{catch_unwind, AssertUnwindSafe};
    let first = PANICKED.lock().unwrap_or_else(|e| e.into_inner()).first.clone();
    let (what, place, thread) = first.unwrap_or_else(|| (gs2::rescue::panic_message(why), "?".into(), "main".into()));
    let say = |s: &str| eprintln!("[gs2] {s}");
    eprintln!();
    say("--------------------------------------------------------------------------------");
    say("GS2 hit a bug in itself and has to stop. Saving what it can first...");
    // 1. the memory card, first (each step on its own, so one going wrong doesn't stop the rest)
    let card = match (memcard, ps2.bus.iop_io.sio2.memcards[0].as_ref()) {
        (Some(f), Some(card)) if card.dirty => {
            Some(match catch_unwind(AssertUnwindSafe(|| gs2::rescue::save_card(f, &card.data))) {
                Ok(Ok(to)) => Ok((f, to)),
                Ok(Err(e)) => Err((f, e.to_string())),
                Err(p) => Err((f, gs2::rescue::panic_message(&*p))),
            })
        }
        (Some(f), Some(_)) => Some(Err((f, String::new()))),
        _ => None,
    };
    // 2. an emergency save state (TODO in rescue.rs: GS2 has no save states yet)
    let state = catch_unwind(AssertUnwindSafe(|| gs2::rescue::save_state(ps2))).unwrap_or(None);
    // 3. what's been recorded so far
    let audio = catch_unwind(AssertUnwindSafe(|| ps2.bus.iop_io.spu2.take_audio())).unwrap_or_default();
    let video = video.map(|(f, r)| (f, catch_unwind(AssertUnwindSafe(|| r.finish(f, &audio))).unwrap_or_else(|p| Err(gs2::rescue::panic_message(&*p)))));
    let wav = wav.map(|f| (f, std::fs::write(f, gs2::iop::spu2::wav(&audio))));

    let on = if thread == "main" { String::new() } else { format!(" (on the \"{thread}\" thread)") };
    say(&format!("what went wrong: {what}"));
    say(&format!("where: {place}{on}, after {} instructions", ps2.ee.steps));
    match &card {
        Some(Ok((f, to))) => {
            say("your saves are safe. Everything the game saved this run is in a rescue copy of the memory card:");
            say(&format!("    {}", to.display()));
            say(&format!("the memory card file itself ({}) was left exactly as it was before this run.", f.display()));
            say(&format!("to carry on with the rescued saves: gs2 --memcard \"{}\"", to.display()));
            say("(if the game was in the middle of saving when this happened, that one save may be broken in the rescue copy)");
        }
        Some(Err((f, e))) if e.is_empty() => {
            say(&format!("the game didn't save anything this run, so there was nothing to rescue: the memory card file ({}) is as it was.", f.display()));
        }
        Some(Err((f, e))) => {
            say(&format!("couldn't write the rescue copy of the memory card: {e}"));
            say(&format!("the memory card file itself ({}) was left exactly as it was before this run (anything saved this run is lost).", f.display()));
        }
        None => say("there was no memory card in, so there were no saves to rescue."),
    }
    match state {
        Some(Ok(to)) => say(&format!("an emergency save state is at {}", to.display())),
        Some(Err(e)) => say(&format!("couldn't write an emergency save state: {e}")),
        None => {}
    }
    if let Some((f, r)) = &video {
        match r {
            Ok(frames) => say(&format!("the video up to here ({frames} frames) was saved to {f}")),
            Err(e) => say(&format!("couldn't finish the video {f}: {e}")),
        }
    }
    if let Some((f, r)) = &wav {
        match r {
            Ok(()) => say(&format!("the sound up to here was saved to {f}")),
            Err(e) => say(&format!("couldn't save the sound to {f}: {e}")),
        }
    }
    say(&format!("GS2 stopped safely (exit code {}). If you report this bug, include these lines.", gs2::rescue::PANIC_EXIT));
    say("--------------------------------------------------------------------------------");
    std::process::exit(gs2::rescue::PANIC_EXIT);
}

/// `GS2_TEST_PANIC_AT=N` (or `gs@N`): for tests of the panic path only. After N instructions it
/// writes a marker into the memory card in slot 1 (as if the game had saved), then panics,
/// on this thread or (gs@) on the GS's drawing thread. Read once before the run; when it isn't
/// set (always, outside tests) the run is exactly as before.
struct TestPanic {
    at: u64,
    gs: bool,
}

/// What `GS2_TEST_PANIC_AT` writes into the card, at `TEST_PANIC_MARK_AT`.
const TEST_PANIC_MARK: &[u8] = b"GS2_TEST_PANIC_AT saved this";
const TEST_PANIC_MARK_AT: usize = 0x1_0000;

impl TestPanic {
    fn from_env() -> Option<TestPanic> {
        let v = std::env::var("GS2_TEST_PANIC_AT").ok()?;
        let (gs, n) = match v.strip_prefix("gs@") { Some(n) => (true, n), None => (false, v.as_str()) };
        let at = count(n).unwrap_or_else(|| fail(&format!("GS2_TEST_PANIC_AT wants N or gs@N, not \"{v}\"")));
        Some(TestPanic { at, gs })
    }

    /// `ps2.run(n)`, panicking on the way if it gets to `at`.
    fn run(&self, ps2: &mut Ps2, n: u64) -> Outcome {
        if ps2.cycles + n < self.at { return ps2.run(n); }
        let before = self.at.saturating_sub(ps2.cycles);
        let o = ps2.run(before);
        if o != Outcome::Finished { return o; }
        if let Some(card) = ps2.bus.iop_io.sio2.memcards[0].as_mut() {
            card.data[TEST_PANIC_MARK_AT..][..TEST_PANIC_MARK.len()].copy_from_slice(TEST_PANIC_MARK);
            card.dirty = true;
        }
        let why = format!("GS2_TEST_PANIC_AT: a test panic after {} instructions", ps2.cycles);
        if self.gs {
            ps2.bus.gif.gs.test_panic_drawing(&why);
            drop(ps2.bus.gif.gs.raster());
        }
        panic!("{why}");
    }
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
    let (when, hold) = match when.split_once('/') { Some((w, h)) => (w, Some(h)), None => (when, None) };
    let Some(at) = count(when) else { bad() };
    // a tenth of a second at the EE's 294.912 MHz, or FOR seconds
    let len = match hold {
        None => 29_491_200,
        Some(h) => match h.trim_end_matches('s').parse::<f64>() { Ok(secs) if secs > 0.0 => (secs * 294_912_000.0) as u64, _ => bad() },
    };
    gs2::ps2::Press { at, len, buttons }
}

/// A number of instructions: 50000000, 50_000_000, 1500M or 2.5G.
fn count(s: &str) -> Option<u64> {
    let s = s.replace(['_', ','], "").to_ascii_uppercase();
    let (num, scale) = match s.strip_suffix('G') {
        Some(n) => (n.to_string(), 1e9),
        None => match s.strip_suffix('M') { Some(n) => (n.to_string(), 1e6), None => (s.clone(), 1.0) },
    };
    let n = num.parse::<f64>().ok()?;
    (n >= 0.0).then_some((n * scale) as u64)
}

/// --video: frames go straight into an ffmpeg (H.264), and the sound is added at the end.
struct Recorder {
    ffmpeg: std::process::Child,
    pixels: Vec<u8>,
    frames: u64,
    silent: String,
}

impl Recorder {
    const W: usize = 640;
    const H: usize = 448;
    /// two fields at 294.912 MHz: 29.97 frames a second
    const PER_FRAME: u64 = 9_840_000;

    fn start(out: &str) -> Result<Recorder, String> {
        let silent = format!("{out}.picture-only.mp4");
        let ffmpeg = std::process::Command::new("ffmpeg")
            .args(["-y", "-loglevel", "error", "-f", "rawvideo", "-pix_fmt", "rgba", "-s", &format!("{}x{}", Self::W, Self::H),
                "-r", "30000/1001", "-i", "-", "-c:v", "libx264", "-preset", "medium", "-crf", "26", "-pix_fmt", "yuv420p", &silent])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| format!("--video needs ffmpeg on your PATH ({e})"))?;
        Ok(Recorder { ffmpeg, pixels: vec![0; Self::W * Self::H * 4], frames: 0, silent })
    }

    /// One frame: the TV picture scaled to 640x448 (black when the display is off).
    fn frame(&mut self, picture: Option<(u32, u32, Vec<u32>)>) {
        use std::io::Write;
        self.pixels.fill(0);
        if let Some((w, h, px)) = picture {
            for y in 0..Self::H {
                let sy = y * h as usize / Self::H;
                for x in 0..Self::W {
                    let v = px[sy * w as usize + x * w as usize / Self::W] | 0xFF00_0000;
                    self.pixels[(y * Self::W + x) * 4..][..4].copy_from_slice(&v.to_le_bytes());
                }
            }
        }
        if let Some(pipe) = self.ffmpeg.stdin.as_mut() { let _ = pipe.write_all(&self.pixels); }
        self.frames += 1;
    }

    /// Close the picture and put the sound with it.
    fn finish(mut self, out: &str, audio: &[i16]) -> Result<u64, String> {
        drop(self.ffmpeg.stdin.take());
        self.ffmpeg.wait().map_err(|e| e.to_string())?;
        let wav = format!("{out}.sound.wav");
        std::fs::write(&wav, gs2::iop::spu2::wav(audio)).map_err(|e| e.to_string())?;
        let ok = std::process::Command::new("ffmpeg")
            .args(["-y", "-loglevel", "error", "-i", &self.silent, "-i", &wav, "-c:v", "copy", "-c:a", "aac", "-b:a", "128k", "-shortest", out])
            .status()
            .map_err(|e| e.to_string())?
            .success();
        let _ = std::fs::remove_file(&wav);
        let _ = std::fs::remove_file(&self.silent);
        if ok { Ok(self.frames) } else { Err("ffmpeg couldn't put the picture and sound together".into()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_take_plain_numbers_and_m_and_g() {
        assert_eq!(count("50_000_000"), Some(50_000_000));
        assert_eq!(count("1500M"), Some(1_500_000_000));
        assert_eq!(count("2.5g"), Some(2_500_000_000));
        assert_eq!(count("lots"), None);
    }

    #[test]
    fn a_press_lasts_a_tenth_of_a_second_or_as_long_as_asked() {
        let p = press("start+cross@9G");
        assert_eq!((p.at, p.len), (9_000_000_000, 29_491_200));
        assert_eq!(p.buttons, gs2::iop::pad::START | gs2::iop::pad::CROSS);
        let p = press("start@25G/2s");
        assert_eq!((p.at, p.len), (25_000_000_000, 589_824_000));
    }
}

//! gs2: run the PS2 BIOS on GS2's EE and report how far it got. No window, no sound.

use gs2::io::reg_name;
use gs2::ps2::{Outcome, Ps2};
use std::collections::BTreeSet;

const USAGE: &str = "usage: gs2 [--bios FILE] [--steps N] [--trace]

  --bios FILE   the PS2 BIOS to run (default: the 4 MB file in ~/.gs2/bios/)
  --steps N     how many instructions to run (default 50,000,000)
  --trace       print every instruction as it runs (use a small --steps!)";

fn main() {
    let mut bios_choice = None;
    let mut steps: u64 = 50_000_000;
    let mut trace = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--bios" => bios_choice = args.next(),
            "--steps" => {
                let n = args.next().unwrap_or_default().replace(['_', ','], "");
                steps = n.parse().unwrap_or_else(|_| fail("--steps needs a number"));
            }
            "--trace" => trace = true,
            "-h" | "--help" => { println!("{USAGE}"); return; }
            other => fail(&format!("I don't know \"{other}\"\n\n{USAGE}")),
        }
    }

    let bios = gs2::bios::load(bios_choice.as_deref()).unwrap_or_else(|e| fail(&e));
    let known = bios.known_as().map(|n| format!(" [{n}]")).unwrap_or_else(|| " [not a dump GS2 knows]".into());
    println!("[gs2] BIOS: {}{known}", bios.path.display());
    println!("[gs2] md5 {}, version {}", bios.md5, bios.version.as_deref().unwrap_or("?"));

    let mut ps2 = Ps2::new(bios.rom);
    ps2.trace = trace;
    let started = std::time::Instant::now();
    // run everything but the last 2000 instructions, then watch those closely
    // to see where the BIOS is spending its time
    let watch = steps.min(2000);
    let mut outcome = ps2.run(steps - watch);
    let mut recent = BTreeSet::new();
    if outcome == Outcome::Finished {
        for _ in 0..watch {
            recent.insert(ps2.ee.pc);
            if let Err(stop) = ps2.step() { outcome = Outcome::Stopped(stop); break; }
        }
    }
    let secs = started.elapsed().as_secs_f64();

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
    if !ps2.bus.io.console.is_empty() {
        println!("[gs2] the BIOS printed:\n{}", ps2.bus.io.console);
    }
    if matches!(outcome, Outcome::Stopped(_)) { std::process::exit(1); }
}

fn fail(msg: &str) -> ! {
    eprintln!("[gs2] {msg}");
    std::process::exit(2);
}

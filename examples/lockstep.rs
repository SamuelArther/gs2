//! Run the recompiler's blocks against `step` on the real BIOS (and a disc), comparing the two
//! machines after every block (see `gs2::jit`).
//!
//! cargo run --release --example lockstep -- STEPS [MEM_EVERY] [DISC]
//!
//! MEM_EVERY (default 100000) is how many blocks go by between looks at memory.
//! GS2_JIT_INJECT=N flips a register bit after block N, to see the harness catch it.

use gs2::ps2::Ps2;
use std::time::Instant;

fn machine(disc: Option<&String>) -> Ps2 {
    let bios = gs2::bios::load(None).expect("no BIOS");
    let mut p = Ps2::new(bios.rom);
    p.quiet();
    if let Some(d) = disc {
        p.insert_disc(std::path::Path::new(d)).unwrap();
        p.fast_boot = true;
    }
    p
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let num = |i: usize, d: u64| a.get(i).map_or(d, |s| s.replace('_', "").parse().unwrap());
    let (steps, mem_every) = (num(1, 100_000_000), num(2, 100_000));
    let (mut cand, mut oracle) = (machine(a.get(3)), machine(a.get(3)));
    cand.jit_inject = std::env::var("GS2_JIT_INJECT").ok().and_then(|s| s.parse().ok());
    let t = Instant::now();
    let (mut done, mut blocks) = (0, 0);
    while done < steps {
        let n = (steps - done).min(50_000_000);
        match gs2::jit::lockstep(&mut cand, &mut oracle, n, mem_every) {
            Ok(b) => blocks += b,
            Err(d) => {
                println!("{d}");
                std::process::exit(1);
            }
        }
        done += n;
        println!("{done:>12} steps  {blocks:>11} blocks ({:.2} steps a block)  the same  {:.0}s",
                 done as f64 / blocks as f64, t.elapsed().as_secs_f64());
    }
}

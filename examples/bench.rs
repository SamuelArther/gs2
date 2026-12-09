//! Speed benchmark with a fingerprint, so a speed-up can be checked to change nothing.
//!
//! cargo run --release --example bench -- STEPS [EVERY] [DISC]
//!
//! Boots the BIOS (and, with DISC, fast-boots that disc) for STEPS EE instructions, printing
//! a fingerprint of the whole machine every EVERY instructions (default 250M): every memory
//! (main RAM, scratchpad, IOP RAM, VU memories, GS VRAM, SPU2 RAM), the CPUs' and VUs'
//! registers, the DMAC's channels and some counters. At the end it prints the speed, a
//! fingerprint of the picture on the TV and one of all the sound that came out. Two runs that
//! print the same lines did the same thing. The time spent fingerprinting isn't counted.

use gs2::ps2::Ps2;
use std::time::Instant;

/// A quick 64-bit hash (FNV-style over 8-byte words).
struct H(u64);
impl H {
    fn bytes(&mut self, b: &[u8]) {
        let mut chunks = b.chunks_exact(8);
        for c in &mut chunks { self.word(u64::from_le_bytes(c.try_into().unwrap())); }
        for &x in chunks.remainder() { self.word(x as u64); }
        self.word(b.len() as u64);
    }
    fn word(&mut self, w: u64) { self.0 = (self.0 ^ w).wrapping_mul(0x0100_0000_01B3).rotate_left(29); }
    fn words<T: Copy + Into<u128>>(&mut self, ws: &[T]) {
        for &w in ws { let w: u128 = w.into(); self.word(w as u64); self.word((w >> 64) as u64); }
        self.word(ws.len() as u64);
    }
}

fn fingerprint(p: &Ps2) -> u64 {
    let mut h = H(0xCBF2_9CE4_8422_2325);
    let b = &p.bus;
    h.bytes(&b.ram);
    h.bytes(&b.scratch);
    h.bytes(&b.iop_ram);
    h.bytes(&b.iop_scratch);
    for vu in [&b.vu0, &b.vu1] {
        h.bytes(&vu.code);
        h.bytes(&vu.data);
        for v in vu.vf { h.words(&v); }
        h.words(&vu.vi);
        h.words(&vu.acc);
        h.words(&[vu.q, vu.p, vu.i, vu.r, vu.mac, vu.status, vu.clip, vu.pc, vu.running as u32]);
        h.words(&[vu.cycle, vu.stalls, vu.pairs]);
    }
    h.words(&b.gif.gs.raster().vram);
    h.words(&b.gif.gs.regs);
    h.words(&[b.gif.gs.pmode, b.gif.gs.smode1, b.gif.gs.smode2, b.gif.gs.csr, b.gif.gs.imr, b.gif.gs.prims, b.gif.gs.raster().pixels, b.gif.gs.vsyncs]);
    h.words(&b.iop_io.spu2.ram);
    let e = &p.ee;
    h.words(&e.gpr);
    h.words(&[e.hi, e.lo]);
    h.words(&[e.pc, e.sa, e.fcr31, e.fpu_acc]);
    h.words(&e.fpr);
    h.words(&e.cop0.regs);
    h.words(&[e.steps, p.cycles]);
    let i = &p.iop;
    h.words(&i.regs);
    h.words(&[i.pc, i.hi, i.lo, i.sr, i.cause, i.epc]);
    h.words(&[i.steps]);
    for c in &b.dmac.ch { h.words(&[c.chcr, c.madr, c.qwc, c.tadr, c.sadr]); }
    h.words(&[b.dmac.ctrl, b.dmac.stat, b.dmac.pcr]);
    h.words(&b.dmac.moved);
    h.words(&[b.dmac.busy_clocks]);
    h.words(&b.ipu.macroblocks);
    h.words(&[b.io.intc_stat, b.io.intc_mask]);
    h.words(&[b.iop_io.cdvd.sectors_read]);
    h.0
}

/// CPU time this thread has used, in seconds (wall time elsewhere): on a shared machine it's the
/// steadier number to compare.
#[cfg(windows)]
fn cpu_secs() -> f64 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThread() -> isize;
        fn GetThreadTimes(t: isize, c: *mut u64, e: *mut u64, k: *mut u64, u: *mut u64) -> i32;
    }
    let (mut c, mut e, mut k, mut u) = (0, 0, 0, 0);
    unsafe { GetThreadTimes(GetCurrentThread(), &mut c, &mut e, &mut k, &mut u) };
    (k + u) as f64 / 1e7
}
#[cfg(not(windows))]
fn cpu_secs() -> f64 { 0.0 }

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let steps: u64 = a.get(1).map(|s| s.replace('_', "").parse().unwrap()).unwrap_or(1_000_000_000);
    let every: u64 = a.get(2).map(|s| s.replace('_', "").parse().unwrap()).unwrap_or(250_000_000);
    let bios = gs2::bios::load(None).expect("no BIOS");
    let mut p = Ps2::new(bios.rom);
    p.quiet();
    if let Some(d) = a.get(3) {
        p.insert_disc(std::path::Path::new(d)).unwrap();
        p.fast_boot = true;
    }
    p.bus.iop_io.spu2.capture = true;
    // GS2_BENCH_PCS=FROM: where the EE spends its time from step FROM on (every 101st step's PC)
    if let Some(from) = std::env::var("GS2_BENCH_PCS").ok().and_then(|s| s.parse::<u64>().ok()) {
        p.run(from);
        let mut pcs = std::collections::HashMap::<u32, u64>::new();
        for _ in 0..(steps - from) / 101 {
            p.run(100);
            *pcs.entry(p.ee.pc).or_default() += 1;
            p.run(1);
        }
        let mut v: Vec<_> = pcs.into_iter().collect();
        v.sort_by(|a, b| b.1.cmp(&a.1));
        let total: u64 = v.iter().map(|x| x.1).sum();
        for (pc, n) in v.iter().take(60) { println!("{pc:08x} {:5.2}%", *n as f64 * 100.0 / total as f64); }
        return;
    }
    let mut ran = 0.0;
    let mut cpu = 0.0;
    let mut done = 0;
    while done < steps {
        let n = every.min(steps - done);
        let (t, c) = (Instant::now(), cpu_secs());
        let r = p.run(n);
        let s = t.elapsed().as_secs_f64();
        ran += s;
        let c = cpu_secs() - c;
        cpu += c;
        done += n;
        println!("{done:>12} {:016x}  {:5.2} M/s  {:5.2} M/cpu-s  {r:?}", fingerprint(&p), n as f64 / s / 1e6, n as f64 / c / 1e6);
        if r != gs2::ps2::Outcome::Finished { break; }
    }
    let pic = p.bus.gif.gs.picture().map(|(w, hgt, px)| { let mut h = H(1); h.words(&px); format!("{w}x{hgt} {:016x}", h.0) });
    let audio = p.bus.iop_io.spu2.take_audio();
    let mut h = H(2);
    h.words(&audio.iter().map(|&s| s as u16).collect::<Vec<_>>());
    println!("picture {}", pic.unwrap_or("none".into()));
    println!("audio   {} samples {:016x}", audio.len(), h.0);
    let rate = done as f64 / ran;
    println!("speed   {:.2} M EE instr/s over {:.1}s = 1/{:.1} of a real PS2 (294.912 MHz)", rate / 1e6, ran, 294.912e6 / rate);
    println!("cpu     {:.2} M EE instr per CPU second ({:.1}s of CPU)", done as f64 / cpu / 1e6, cpu);
}

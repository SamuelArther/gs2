//! SPU2 tests. Expected numbers are worked out by hand from the formulas in Sony's SPU2
//! Overview and PSX-SPX (shown next to each), and the envelope timings are checked against the
//! manual's rate tables (section 4.1).

use super::*;

const CORE1: u32 = 0x400;

/// (a * b) >> 15, the SPU's volume multiply, for writing expected values.
fn mul(a: i32, b: i32) -> i32 { a * b >> 15 }

fn samples(s: &mut Spu2, n: u32) {
    for _ in 0..n { s.tick(CLOCKS_PER_SAMPLE); }
}

// ---- registers, memory, DMA, interrupts ------------------------------------------------------

#[test]
fn statx_follows_attrs_dma_mode() {
    let mut s = Spu2::new();
    assert_eq!(s.read16(0x344), 0x80, "power on");
    s.write16(0x19A, 0x8000);
    assert_eq!(s.read16(0x344), 0, "core on, no DMA");
    s.write16(0x19A, 0x8020); // DMA write mode
    assert_eq!(s.read16(0x344), 0x80);
    s.dma_write(0, vec![1, 2, 3, 4], 0x1000);
    s.tick(200);
    assert_eq!(s.read16(0x344), 0x80, "still in DMA mode after the DMA");
    assert_eq!(s.read16(CORE1 + 0x344), 0x80, "core 1 untouched");
}

#[test]
fn the_data_port_and_dma_fill_memory_at_tsa() {
    let mut s = Spu2::new();
    s.write16(0x1A8, 0x0001);
    s.write16(0x1AA, 0x2345);
    s.write16(0x1AC, 0xAAAA);
    s.write16(0x1AC, 0xBBBB);
    assert_eq!(&s.ram[0x12345..0x12347], &[0xAAAA, 0xBBBB]);
    assert_eq!((s.read16(0x1A8), s.read16(0x1AA)), (1, 0x2347));
    // DMA: done after 24 IOP clocks a word
    s.write16(CORE1 + 0x1AA, 0x3000);
    s.dma_write(1, vec![7; 100], 0x5000);
    assert_eq!(s.ram[0x3063], 7);
    s.tick(2399);
    assert!(s.dma_done.is_empty());
    s.tick(1);
    assert_eq!(s.dma_done, [(7, 0x5000)]);
    assert_eq!(s.dma_read(1, 3, 0).len(), 3);
}

#[test]
fn touching_irqa_interrupts_until_the_irq_is_turned_off() {
    let mut s = Spu2::new();
    s.write16(0x19C, 0);
    s.write16(0x19E, 0x5010);
    s.write16(0x1AA, 0x5000);
    s.dma_write(0, vec![0; 0x10], 0);
    assert!(!s.irq, "interrupts off");
    s.write16(0x19A, ATTR_IRQ_ENABLE);
    s.write16(0x1AA, 0x5000);
    s.dma_write(0, vec![0; 0x10], 0);
    assert!(s.irq, "one past the end of a transfer counts");
    assert_eq!(s.read16(0x7C2), 4);
    s.write16(0x19A, 0);
    assert_eq!(s.read16(0x7C2), 0);
}

#[test]
fn the_output_areas_interrupt_as_theyre_written() {
    // IRQA in core 1's MEMOUT(L) area: written at the sample position each sample
    let mut s = Spu2::new();
    s.write16(CORE1 + 0x19E, 0x1805);
    s.write16(CORE1 + 0x19A, ATTR_IRQ_ENABLE);
    samples(&mut s, 5);
    assert!(!s.irq);
    samples(&mut s, 1);
    assert!(s.irq, "the sixth sample writes 0x1805");
    assert_eq!(s.read16(0x7C2), 8, "core 1's bit");
}

#[test]
fn autodma_fills_the_free_half_and_finishes_when_all_is_in() {
    let mut s = Spu2::new();
    s.write16(0x1B0, 1);
    // two blocks: the first into the half that isn't playing (the second), then...
    s.dma_write(0, (0..1024).map(|i| i as u16).collect(), 0x9000);
    assert_eq!(s.ram[0x2100], 0, "left, second half");
    assert_eq!(s.ram[0x2101], 1);
    assert_eq!(s.ram[0x2300], 256, "right, second half");
    assert_eq!(s.ram[0x2000], 512, "then the first half (free too)");
    assert_eq!(s.dma_done, [(4, 0x9000)]);
    s.dma_done.clear();
    // both halves full: the next block waits until a half has played (256 samples)
    s.dma_write(0, vec![0xABCD; 512], 0xA000);
    s.tick(CLOCKS_PER_SAMPLE * 255);
    assert!(s.dma_done.is_empty());
    s.tick(CLOCKS_PER_SAMPLE);
    assert_eq!(s.dma_done, [(4, 0xA000)]);
    assert_eq!(s.ram[0x2000], 0xABCD, "into the first half, which just finished playing");
}

// ---- ADPCM -----------------------------------------------------------------------------------

#[test]
fn adpcm_nibbles_decode_by_shift_and_filter() {
    let mut p = [0, 0];
    // shift 0, filter 0: the nibble is the top 4 bits
    assert_eq!(decode_nibble(0x7, 0, 0, &mut p), 0x7000);
    assert_eq!(decode_nibble(0x8, 0, 0, &mut p), -0x8000);
    assert_eq!(decode_nibble(0xF, 0, 0, &mut p), -0x1000);
    // shift 12: 0x7000 >> 12
    assert_eq!(decode_nibble(0x7, 12, 0, &mut p), 7);
    // shifts 13-15 act like 9: 0x7000 >> 9 = 0x38
    assert_eq!(decode_nibble(0x7, 13, 0, &mut p), 0x38);
    assert_eq!(decode_nibble(0x7, 15, 0, &mut p), 0x38);
    // filter 1: + old * 60/64. old = 0x1000 -> (0x1000*60 + 32) >> 6 = 3840
    let mut p = [0x1000, 0];
    assert_eq!(decode_nibble(0, 0, 1, &mut p), 3840);
    assert_eq!(p, [3840, 0x1000], "history moves along");
    // filter 2: old*115 - older*52: (3840*115 - 4096*52 + 32) >> 6 = (441600 - 212992 + 32) >> 6 = 3572
    assert_eq!(decode_nibble(0, 0, 2, &mut p), 3572);
    // filter 3 (98, -55) and 4 (122, -60), negative results round down (arithmetic shift):
    // (3572*98 - 3840*55 + 32) >> 6 = (350056 - 211200 + 32) >> 6 = 2170
    assert_eq!(decode_nibble(0, 0, 3, &mut p), 2170);
    // (2170*122 - 3572*60 + 32) >> 6 = (264740 - 214320 + 32) >> 6 = 788
    assert_eq!(decode_nibble(0, 0, 4, &mut p), 788);
    // filters 5-7 don't exist: they act like 4. (788*122 - 2170*60 + 32) >> 6 = (96136 - 130200 + 32) >> 6 = -532
    assert_eq!(decode_nibble(0, 0, 7, &mut p), -532);
    // results saturate: 0x7000 + 0x7FFF*122/64
    let mut p = [0x7FFF, 0];
    assert_eq!(decode_nibble(0x7, 0, 4, &mut p), 0x7FFF);
    let mut p = [-0x8000, 0];
    assert_eq!(decode_nibble(0x8, 0, 4, &mut p), -0x8000);
}

#[test]
fn gaussian_interpolation_weights() {
    let mut v = Voice::default();
    // the four weights at each point add up to 0x7F7F-0x7F81 (PSX-SPX)
    for i in 0..256 {
        let sum = GAUSS[0xFF - i] + GAUSS[0x1FF - i] + GAUSS[0x100 + i] + GAUSS[i];
        assert!((0x7F7F..=0x7F81).contains(&sum), "point {i}: {sum:#x}");
    }
    // at point 0 (counter bits 4-11 = 0), samples 1000, 2000, 3000, 4000 (oldest first):
    // 4807*1000>>15 + 22963*2000>>15 + 4871*3000>>15 + (-1)*4000>>15 = 146 + 1401 + 445 - 1
    v.samples[..4].copy_from_slice(&[1000, 2000, 3000, 4000]);
    v.counter = 3 << 12;
    assert_eq!(v.interpolate(), 1991);
    // half way (point 0x80), all 0x4000: 412/2 + 15855/2 + 15948/2 + 424/2 (each rounded down)
    v.samples[..4].copy_from_slice(&[0x4000; 4]);
    v.counter = (3 << 12) | (0x80 << 4);
    assert_eq!(v.interpolate(), 206 + 7927 + 7974 + 212);
    // at the start of a block the samples before come from the block before
    v.hist = [100, 200, 300];
    v.samples[0] = 400;
    v.counter = 0;
    assert_eq!(v.interpolate(), mul(4807, 100) + mul(22963, 200) + mul(4871, 300) + mul(-1, 400));
    v.counter = 1 << 12;
    v.samples[1] = 500;
    assert_eq!(v.interpolate(), mul(4807, 200) + mul(22963, 300) + mul(4871, 400) + mul(-1, 500));
}

/// A waveform: `blocks` ADPCM blocks with every sample `nibble` << 12, the first with "loop
/// start" and the last with `last_flags`.
fn waveform(s: &mut Spu2, at: u32, blocks: u32, nibble: u16, last_flags: u16) {
    for b in 0..blocks {
        let flags = if b == blocks - 1 { last_flags } else if b == 0 { 4 } else { 0 };
        s.ram[(at + b * 8) as usize] = flags << 8;
        for i in 1..8 { s.ram[(at + b * 8 + i) as usize] = nibble * 0x1111; }
    }
}

/// Voice `v` of core 0 at `ssa`, pitch 0x1000, envelope straight to full and held there.
fn voice(s: &mut Spu2, v: u32, ssa: u32) {
    s.write16(0x1C0 + 12 * v, (ssa >> 16) as u16);
    s.write16(0x1C2 + 12 * v, ssa as u16);
    s.write16(v * 16 + 4, 0x1000);
    s.write16(v * 16 + 6, 0x00FF); // attack rate 0 (linear), the slowest decay, sustain level 15
    s.write16(v * 16 + 8, 0x1FC0); // sustain rate 0x7F: held
}

#[test]
fn a_voice_plays_through_its_blocks_and_flags_endx() {
    let mut s = Spu2::new();
    waveform(&mut s, 0x5000, 3, 1, 1); // end, no repeat
    voice(&mut s, 2, 0x5000);
    s.write16(0x1A0, 1 << 2);
    samples(&mut s, 1);
    assert_eq!(s.read16(0x340) & 4, 0, "keyed on: ENDX clear");
    assert_ne!(s.read16(0x20 + 0xA), 0, "attack started");
    // 3 blocks of 28 samples
    samples(&mut s, 82);
    assert_eq!(s.read16(0x340) & 4, 0);
    assert_eq!(s.read16(0x1C0 + 24 + 10), 0x5000 + 16 + 1 + 6, "NAX: the last block's last word");
    samples(&mut s, 1);
    assert_eq!(s.read16(0x340) & 4, 4, "passed the end");
    assert_eq!(s.read16(0x20 + 0xA), 0, "ENVX is 0 once ENDX is set, without a repeat");
    samples(&mut s, 1);
    assert_eq!(s.cores[0].voices[2].outx, 0, "silent");
}

#[test]
fn a_repeating_voice_goes_back_to_its_loop_start_and_irqa_sees_it() {
    let mut s = Spu2::new();
    waveform(&mut s, 0x6000, 2, 1, 3); // end + repeat; block 0 has loop start
    voice(&mut s, 0, 0x6000);
    s.write16(0x19E, 0x6000); // IRQA = the loop start
    s.write16(0x19A, ATTR_IRQ_ENABLE);
    s.write16(0x1A0, 1);
    samples(&mut s, 1);
    assert!(s.irq, "reading the first block");
    s.write16(0x19A, 0);
    s.write16(0x19A, ATTR_IRQ_ENABLE);
    s.irq = false;
    samples(&mut s, 56);
    assert!(s.irq, "back at the loop start");
    assert_eq!(s.read16(0x340) & 1, 1);
    assert_eq!(s.read16(0x1C6), 0x6000, "LSAX was set by the flag");
    assert_ne!(s.read16(0xA), 0, "still sounding");
}

#[test]
fn lsax_written_after_key_on_beats_the_loop_start_flag() {
    let mut s = Spu2::new();
    waveform(&mut s, 0x6000, 2, 1, 3);
    waveform(&mut s, 0x7000, 1, 0, 7); // a silent loop elsewhere
    voice(&mut s, 0, 0x6000);
    s.write16(0x1A0, 1);
    samples(&mut s, 2);
    // within 4 samples of the key on the write is ignored
    s.write16(0x1C6, 0x7000);
    assert_eq!(s.read16(0x1C6), 0x6000);
    samples(&mut s, 2);
    s.write16(0x1C6, 0x7000);
    assert_eq!(s.read16(0x1C6), 0x7000);
    samples(&mut s, 28 * 2);
    assert_eq!(s.read16(0x1C2 + 8), 0x7002, "went to the written loop point, not the flagged one");
    assert_eq!(s.read16(0x1C6), 0x7000, "and the block there didn't move it (its loop start flag points to itself anyway)");
    // a new key on obeys the flags again
    s.write16(0x1A0, 1);
    samples(&mut s, 1);
    assert_eq!(s.read16(0x1C6), 0x6000);
}

// ---- pitch, modulation, noise ------------------------------------------------------------------

#[test]
fn the_pitch_counter_steps_and_tops_out_at_0x4000() {
    let mut s = Spu2::new();
    waveform(&mut s, 0x5000, 8, 1, 3);
    voice(&mut s, 0, 0x5000);
    s.write16(0x4, 0x0800); // half speed
    s.write16(0x1A0, 1);
    samples(&mut s, 9);
    assert_eq!(s.cores[0].voices[0].counter, 9 * 0x800);
    // 0x3FFF is as fast as it goes (0x4000 a sample); bigger values act like 0x4000
    s.write16(0x4, 0x3FFF);
    let c = s.cores[0].voices[0].counter;
    samples(&mut s, 1);
    assert_eq!(s.cores[0].voices[0].counter, c + 0x3FFF);
    s.write16(0x4, 0xFFFF);
    let c = s.cores[0].voices[0].counter;
    samples(&mut s, 1);
    assert_eq!(s.cores[0].voices[0].counter, c + 0x4000);
}

#[test]
fn pitch_modulation_uses_the_voice_befores_last_output() {
    let mut s = Spu2::new();
    waveform(&mut s, 0x5000, 8, 4, 3); // samples 0x4000
    voice(&mut s, 0, 0x5000);
    voice(&mut s, 1, 0x5000);
    s.write16(0x180, 1 << 1); // PMON: voice 1 by voice 0
    s.write16(0x1A0, 3);
    samples(&mut s, 10);
    let before = s.cores[0].voices[0].outx;
    let c = s.cores[0].voices[1].counter;
    samples(&mut s, 1);
    // step = pitch * (OUTX + 0x8000) >> 15, with OUTX from the sample before
    let step = (0x1000 * (before + 0x8000)) >> 15;
    assert!(before > 0x2000);
    assert_eq!(s.cores[0].voices[1].counter, c + step as u32);
    assert_eq!(s.cores[0].voices[0].counter, 11 * 0x1000, "voice 0 itself isn't modulated");
}

#[test]
fn the_noise_generator_shifts_in_its_parity_at_its_rate() {
    let mut s = Spu2::new();
    // shift 15, step 3 (7): the timer (reloaded with 0x20000 >> 15 = 4) goes under zero every sample
    s.write16(0x19A, (15 << 10) | (3 << 8));
    // level 0: parity = 0^0^0^0^1 = 1 -> 1, 3, 7, 15, ...
    let mut want = 0u16;
    for _ in 0..20 {
        s.noise(0);
        let parity = ((want >> 15) ^ (want >> 12) ^ (want >> 11) ^ (want >> 10) ^ 1) & 1;
        want = (want << 1) | parity;
        assert_eq!(s.cores[0].noise_level, want);
    }
    assert_eq!(s.cores[0].noise_level & 0xF, 0xF);
    // shift 0, step 0 (4): reloaded with 0x20000, so it moves every 0x8000 samples
    let mut s = Spu2::new();
    s.write16(0x19A, 0);
    s.noise(0);
    assert_eq!(s.cores[0].noise_level, 1, "the first goes under at once");
    for _ in 0..0x8000 - 1 { s.noise(0); }
    assert_eq!(s.cores[0].noise_level, 1);
    s.noise(0);
    assert_eq!(s.cores[0].noise_level, 3);
}

#[test]
fn a_noise_voice_plays_the_noise_level() {
    let mut s = Spu2::new();
    waveform(&mut s, 0x5000, 2, 0, 3);
    voice(&mut s, 0, 0x5000);
    s.write16(0x19A, (15 << 10) | (3 << 8));
    s.write16(0x184, 1); // NON: voice 0
    s.write16(0x1A0, 1);
    samples(&mut s, 5);
    let level = s.cores[0].noise_level as i16 as i32;
    let env = s.cores[0].voices[0].env;
    samples(&mut s, 1);
    // the noise moves first, then the voice plays it with the envelope from before
    let next = s.cores[0].noise_level as i16 as i32;
    assert_ne!(level, next);
    assert_eq!(s.cores[0].voices[0].outx, next * env >> 15);
}

// ---- envelopes and volumes -------------------------------------------------------------------

#[test]
fn the_envelope_attacks_decays_and_releases() {
    let mut v = Voice { adsr1: 0x00F | (0x10 << 8) | (0x8 << 4), adsr2: 0x1F | (0x7F << 6), phase: Phase::Attack, ..Voice::default() };
    // attack rate 0x10: shift 4, step 7 << 7 every sample
    envelope(&mut v);
    assert_eq!(v.env, 7 << 7);
    let mut n = 1;
    while v.phase == Phase::Attack { envelope(&mut v); n += 1; }
    assert_eq!(n, 0x7FFF / (7 << 7) + 1);
    // decay to the sustain level (0xF + 1) * 0x800 = 0x8000: after one sample
    assert_eq!(v.phase, Phase::Decay);
    envelope(&mut v);
    assert_eq!(v.phase, Phase::Sustain);
    v.phase = Phase::Release;
    v.env = 0x7FFF;
    v.adsr2 = 0x00; // release rate 0: -8 << 11 a sample, linear
    envelope(&mut v);
    assert_eq!(v.env, 0x7FFF - 0x4000);
    envelope(&mut v);
    assert_eq!(v.env, -1, "a linear decrease shows below zero for one sample (the manual's ENVX note)");
    envelope(&mut v);
    assert_eq!((v.env, v.phase), (0, Phase::Off));
}

/// Samples for a level to go from `from` to past `to` at a rate, by the envelope generator.
fn time(r: Rate, from: i32, to: i32) -> u32 {
    let (mut level, mut counter, mut n) = (from, 0u32, 0u32);
    while if r.decrease { level > to } else { level < to } {
        if let Some(l) = rate_step(level, &mut counter, r) { level = saturate(l, r); }
        n += 1;
        assert!(n < 10_000_000, "never got there");
    }
    n
}

/// Sony's rate tables (SPU2 Overview 4.1) give times at the PS1's 44.1 kHz (they match the
/// PS1 envelope generator exactly that way): check a sample count against a table entry,
/// which has two significant figures.
fn matches_table(samples: u32, seconds: f64) -> bool {
    let t = samples as f64 / 44_100.0;
    (t - seconds).abs() <= seconds * 0.06
}

/// (The fastest rates take only a few samples, where whole samples can't match the tables'
/// two figures, so the entries checked are ones that take 30 samples or more.)
#[test]
fn envelope_timings_match_sonys_rate_tables() {
    let r = |rate: u32, decrease, exponential| Rate { rate, decrease, exponential, negative: false, frozen: false };
    let mut wrong = vec![];
    let mut check = |what: &str, rate: u32, n: u32, secs: f64| {
        if !matches_table(n, secs) { wrong.push(format!("{what} {rate:#04x}: {n} samples = {:.3} ms, table {:.3} ms", n as f64 / 44.1, secs * 1e3)); }
    };
    // 4.1.1 +lin, 0 -> 1
    for (rate, secs) in [(0x10, 0.83e-3), (0x1C, 6.6e-3), (0x20, 13e-3), (0x2D, 0.12), (0x30, 0.21), (0x40, 3.4), (0x4B, 24.0)] {
        check("+lin", rate, time(r(rate, false, false), 0, 0x7FFF), secs);
    }
    // 4.1.2 -lin, 1 -> 0
    for (rate, secs) in [(0x10, 0.73e-3), (0x20, 12e-3), (0x27, 37e-3), (0x30, 0.19), (0x40, 3.0)] {
        check("-lin", rate, time(r(rate, true, false), 0x7FFF, 0), secs);
    }
    // 4.1.3 +exp (normal phase), 0 -> 1: four times slower above 0x6000
    for (rate, secs) in [(0x10, 1.5e-3), (0x20, 23e-3), (0x29, 0.11), (0x30, 0.37), (0x40, 5.9)] {
        check("+exp", rate, time(r(rate, false, true), 0, 0x7FFF), secs);
    }
    // 4.1.5 -exp, 1 -> 0.1. The tables are worked out with exact maths (they match
    // ln(10) * 0x8000 / step samples); the hardware's step is (step * level) >> 15, rounded
    // down, which near 0.1 of a slow rate (step -8 or so) is a whole -1 instead of -0.8, so
    // slow exponential decreases get there sooner than the table says (rate 0x30: 15712
    // samples, not the table's 0.43 s): those are checked by hand below instead.
    for (rate, secs) in [(0x10, 1.6e-3), (0x18, 6.7e-3), (0x1C, 13e-3), (0x20, 27e-3)] {
        check("-exp", rate, time(r(rate, true, true), 0x7FFF, 0x7FFF / 10), secs);
    }
    // 4.1.6 decay rate DR (rate DR << 2, exponential), 1 -> 0.1
    for (dr, secs) in [(4, 1.6e-3), (6, 6.7e-3), (7, 13e-3), (8, 27e-3)] {
        check("DR", dr, time(r(dr << 2, true, true), 0x7FFF, 0x7FFF / 10), secs);
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    // the slow exponential decrease by hand: rate 0x30 is shift 12 (a step every 2 samples)
    // of -8 * level >> 15: at 0x7FFF that's -8, at 3277 (0.1) it's -26216 >> 15 = -1
    let mut counter = 0;
    let r30 = r(0x30, true, true);
    assert_eq!(rate_step(0x7FFF, &mut counter, r30), None);
    assert_eq!(rate_step(0x7FFF, &mut counter, r30), Some(0x7FFF - 8));
    rate_step(3277, &mut counter, r30);
    assert_eq!(rate_step(3277, &mut counter, r30), Some(3276));
}

#[test]
fn slow_rates_step_once_per_0x8000_samples_and_all_ones_never_moves() {
    let mut counter = 0;
    // shift 31 (rate 0x7C): 0x8000 >> 20 = 0, so 1 a sample: a step every 0x8000 samples
    let r = Rate { rate: 0x7C, decrease: false, exponential: false, negative: false, frozen: false };
    for _ in 0..0x7FFF { assert_eq!(rate_step(0, &mut counter, r), None); }
    assert_eq!(rate_step(0, &mut counter, r), Some(7));
    let r = Rate { rate: 0x7F, frozen: true, ..r };
    for _ in 0..0x10000 { assert_eq!(rate_step(0, &mut counter, r), None); }
}

#[test]
fn volumes_are_direct_or_slide() {
    let mut v = Volume::default();
    // direct: bits 0-14 are half the volume, taken on the next sample
    v.write(0x3FFF);
    assert_eq!(v.cur, 0);
    v.tick();
    assert_eq!(v.cur, 0x7FFE);
    v.write(0x4000);
    v.tick();
    assert_eq!(v.cur, -0x8000, "negative: the phase is inverted");
    // a direct value overwritten before the next sample never happens (PSX-SPX)
    let mut v = Volume::default();
    v.write(0x2000);
    v.write(0x8000 | 0x10); // +lin, rate 0x10: 7 << 7 a sample
    v.tick();
    assert_eq!(v.cur, 7 << 7);
    // -lin from 0x7FFE, rate 0: -8 << 11 a sample, to 0
    let mut v = Volume { cur: 0x7FFE, ..Volume::default() };
    v.write(0xA000);
    v.tick();
    assert_eq!(v.cur, 0x7FFE - 0x4000);
    v.tick();
    v.tick();
    assert_eq!(v.cur, 0);
    // -exp: rate 0x20 (shift 8): -64 * level >> 15 a sample
    let mut v = Volume { cur: 0x4000, ..Volume::default() };
    v.write(0xE000 | 0x20);
    v.tick();
    assert_eq!(v.cur, 0x4000 - 32);
    // +lin with the phase negative goes the other way, to -0x8000
    let mut v = Volume { cur: -0x100, ..Volume::default() };
    v.write(0x9000);
    v.tick();
    assert_eq!(v.cur, -0x100 - 0x4000);
    for _ in 0..3 { v.tick(); }
    assert_eq!(v.cur, -0x8000);
}

#[test]
fn voice_and_master_volumes_read_back_through_volx() {
    let mut s = Spu2::new();
    s.write16(0x0, 0x8000 | 0x10); // voice 0 VOLL: +lin
    s.write16(0x760, 0x1234);       // core 0 MVOLL
    samples(&mut s, 2);
    assert_eq!(s.read16(0xC), 2 * (7 << 7), "VOLXL");
    assert_eq!(s.read16(0x0), 0x8010, "VOLL reads back as written");
    assert_eq!(s.read16(0x770), 0x2468, "MVOLXL");
    assert_eq!(s.read16(0x760), 0x1234);
}

// ---- mixing ------------------------------------------------------------------------------------

/// A voice playing samples of 0x4000 at full envelope: at pitch 0x1000 the interpolation point
/// is always 0, so its output is 4807/2 + 22963/2 + 4871/2 - 1 (rounded down each) = 16318,
/// times the envelope 0x7FFF = 16317.
const STEADY: i32 = 16317;

#[test]
fn voices_mix_through_the_switches_into_the_output_areas_and_out() {
    let mut s = Spu2::new();
    waveform(&mut s, 0x5000, 4, 4, 3);
    voice(&mut s, 1, 0x5000);
    s.write16(16, 0x3FFF); // voice 1 VOLL: 0x7FFE
    s.write16(18, 0x2000); // VOLR: 0x4000
    s.write16(0x188, 1 << 1); // VMIXL: voice 1 dry left
    s.write16(0x194, 1 << 1); // VMIXER: voice 1 wet right
    s.write16(0x198, 0xFFF); // MMIX: everything on
    s.write16(0x760, 0x3FFF); // MVOL L
    s.write16(0x762, 0x3FFF);
    // core 1 takes core 0 in at AVOL and puts it out
    s.write16(CORE1 + 0x198, 0xC); // SINL, SINR
    s.write16(0x788 + 0x8, 0x7FFF); // AVOLL
    s.write16(0x788 + 0xA, 0x7FFF);
    s.write16(0x788, 0x3FFF);
    s.write16(0x78A, 0x3FFF);
    s.capture = true;
    s.write16(0x1A0, 1 << 1);
    samples(&mut s, 10);
    assert_eq!(s.cores[0].voices[1].outx, STEADY);
    let pos = (s.pos - 1) & 0x1FF;
    let l = mul(STEADY, 0x7FFE);
    let r = mul(STEADY, 0x4000);
    assert_eq!(s.ram[(0x400 + pos) as usize] as i16 as i32, STEADY, "voice 1's output");
    assert_eq!(s.ram[(0x1000 + pos) as usize] as i16 as i32, l, "MEMOUT dry L");
    assert_eq!(s.ram[(0x1200 + pos) as usize], 0, "MEMOUT dry R: not switched on");
    assert_eq!(s.ram[(0x1600 + pos) as usize] as i16 as i32, r, "MEMOUT wet R");
    // core 0's output: dry L times the master volume; the right is the effect's (off: 0)
    let out0 = mul(l, 0x7FFE);
    assert_eq!(s.ram[(0x800 + pos) as usize] as i16 as i32, out0, "core 0's output, written on its way to core 1");
    assert_eq!(s.ram[(0xA00 + pos) as usize], 0);
    let out1 = mul(mul(out0, 0x7FFF), 0x7FFE);
    let n = s.audio.len();
    assert_eq!((s.audio[n - 2] as i32, s.audio[n - 1] as i32), (out1, 0));
}

#[test]
fn the_sound_data_input_mixes_at_bvol() {
    let mut s = Spu2::new();
    s.ram[0x2000..0x2200].fill(0x2000); // core 0 MEMIN L
    s.ram[0x2200..0x2400].fill(0xE000_u16); // MEMIN R: -0x2000
    s.write16(0x198, 0xC0); // MINL, MINR
    s.write16(0x760 + 0xC, 0x4000); // BVOLL: a half
    s.write16(0x760 + 0xE, 0x8000); // BVOLR: -1
    s.write16(0x760, 0x3FFF);
    s.write16(0x762, 0x3FFF);
    samples(&mut s, 2);
    let pos = (s.pos - 1) & 0x1FF;
    assert_eq!(s.ram[(0x800 + pos) as usize] as i16 as i32, mul(0x1000, 0x7FFE));
    assert_eq!(s.ram[(0xA00 + pos) as usize] as i16 as i32, mul(0x2000, 0x7FFE), "minus times minus");
}

// ---- effects ---------------------------------------------------------------------------------

/// Core 0's effect work area at 0x10000-0x1FFFF, with the reverb registers from `addrs`
/// (APF1_SIZE... in register order) and volumes (vIIR... vRIN).
fn reverb_setup(s: &mut Spu2, addrs: [u32; 22], vols: [u16; 10]) {
    s.write16(0x2E0, 1);
    s.write16(0x2E2, 0);
    s.write16(0x33C, 1); // EEA: 0x1FFFF
    for (i, a) in addrs.into_iter().enumerate() {
        s.write16(0x2E4 + 4 * i as u32, (a >> 16) as u16);
        s.write16(0x2E6 + 4 * i as u32, a as u16);
    }
    for (i, v) in vols.into_iter().enumerate() { s.write16(0x774 + 2 * i as u32, v); }
}

#[test]
fn one_reverb_step_by_hand() {
    let mut s = Spu2::new();
    // APF1/2 sizes 0x10, 0x20; same L dst 0x100 / src 0x200, comb1 L 0x300, comb2-4 L 0x400..0x600,
    // diff L dst 0x700, diff R src 0x800, APF1 L 0x900, APF2 L 0xA00 (right side all + 0x1000)
    let mut a = [0u32; 22];
    a[rv::APF1_SIZE] = 0x10;
    a[rv::APF2_SIZE] = 0x20;
    for (i, &(l, off)) in [(rv::SAME_L_DST, 0x100), (rv::SAME_L_SRC, 0x200), (rv::COMB1_L, 0x300), (rv::COMB2_L, 0x400),
        (rv::COMB3_L, 0x500), (rv::COMB4_L, 0x600), (rv::DIFF_L_DST, 0x700), (rv::DIFF_L_SRC, 0x780), (rv::APF1_L_DST, 0x900),
        (rv::APF2_L_DST, 0xA00)].iter().enumerate()
    {
        let _ = i;
        a[l] = off;
        a[l + 1] = off + 0x1000;
    }
    a[rv::DIFF_L_SRC + 1] = 0x800; // diff R src
    // vIIR 0x4000, comb 0x2000/0x1000/0x800/0x400, vWALL 0x7FFF, vAPF1 0x3000, vAPF2 0x2000, vLIN 0x7FFF
    reverb_setup(&mut s, a, [0x4000, 0x2000, 0x1000, 0x800, 0x400, 0x7FFF, 0x3000, 0x2000, 0x7FFF, 0x7FFF]);
    let base = 0x10000usize;
    let set = |s: &mut Spu2, off: usize, v: i16| s.ram[base + off] = v as u16;
    set(&mut s, 0x200, 1000); // same src
    set(&mut s, 0xFF, 400); // same dst - 1
    set(&mut s, 0x800, -600); // diff R src
    set(&mut s, 0x6FF, 200); // diff dst - 1
    set(&mut s, 0x300, 8000);
    set(&mut s, 0x400, 4000);
    set(&mut s, 0x500, -4000);
    set(&mut s, 0x600, 2000);
    set(&mut s, 0x900 - 0x10, 3000); // APF1 src
    set(&mut s, 0xA00 - 0x20, -1000); // APF2 src
    let out = s.reverb(0, false, 2000);
    // Lin = 2000 * 0x7FFF >> 15 = 1999
    let lin = mul(2000, 0x7FFF);
    assert_eq!(lin, 1999);
    // [SAME_L_DST] = ((Lin + src*vWALL - prev) * vIIR) + prev
    let same = mul(lin + mul(1000, 0x7FFF) - 400, 0x4000) + 400;
    assert_eq!(s.ram[base + 0x100] as i16 as i32, same);
    assert_eq!(same, 1699);
    // [DIFF_L_DST] from the right side's diff source
    let diff = mul(lin + mul(-600, 0x7FFF) - 200, 0x4000) + 200;
    assert_eq!(s.ram[base + 0x700] as i16 as i32, diff);
    // combs: 8000/4 + 4000/8 - 4000/16 + 2000/32
    let comb = mul(8000, 0x2000) + mul(4000, 0x1000) + mul(-4000, 0x800) + mul(2000, 0x400);
    assert_eq!(comb, 2000 + 500 - 250 + 62);
    // APF1: t = comb - 3000*0x3000; [APF1] = t; out = t*0x3000 + 3000
    let t1 = comb - mul(3000, 0x3000);
    assert_eq!(s.ram[base + 0x900] as i16 as i32, t1);
    let o1 = mul(t1, 0x3000) + 3000;
    let t2 = o1 - mul(-1000, 0x2000);
    assert_eq!(s.ram[base + 0xA00] as i16 as i32, t2);
    assert_eq!(out, mul(t2, 0x2000) - 1000);
}

#[test]
fn the_reverbs_work_area_wraps_and_the_viir_quirk() {
    let mut s = Spu2::new();
    let mut a = [0u32; 22];
    a[rv::SAME_L_DST] = 0x10000 + 5; // past the end of a 64K-word area: wraps to 5
    reverb_setup(&mut s, a, [0x8000, 0, 0, 0, 0, 0, 0, 0, 0x7FFF, 0x7FFF]);
    // vIIR = -0x8000: (Lin - prev) * -1 + prev, then negated
    s.ram[0x10004] = 100;
    s.reverb(0, false, 1000);
    let lin = mul(1000, 0x7FFF);
    let v = mul(lin - 100, -0x8000) + 100;
    assert_eq!(s.ram[0x10005] as i16 as i32, -v);
    // the buffer address moves on a word every two samples, and wraps at EEA back to ESA
    s.cores[0].reverb.ba = 0x1FFFF;
    s.write16(0x19A, ATTR_EFFECTS);
    samples(&mut s, 1);
    assert_eq!(s.cores[0].reverb.ba, 0x1FFFF);
    samples(&mut s, 1);
    assert_eq!(s.cores[0].reverb.ba, 0x10000);
    // writing ESA starts it again there
    s.cores[0].reverb.ba = 0x12345;
    s.write16(0x2E2, 0);
    assert_eq!(s.cores[0].reverb.ba, 0x10000);
}

#[test]
fn the_reverb_touches_irqa_only_while_effects_are_on() {
    let mut s = Spu2::new();
    let mut a = [0u32; 22];
    a[rv::COMB1_L] = 0x40;
    reverb_setup(&mut s, a, [0; 10]);
    s.write16(0x19C, 1);
    s.write16(0x19E, 0x0041); // IRQA 0x10041: comb 1 L when the reverb is a word in
    s.write16(0x19A, ATTR_IRQ_ENABLE);
    samples(&mut s, 8);
    assert!(!s.irq, "effects off");
    s.write16(0x2E2, 0);
    s.write16(0x19A, ATTR_IRQ_ENABLE | ATTR_EFFECTS);
    samples(&mut s, 2);
    assert!(!s.irq, "the first left side reads 0x10040");
    samples(&mut s, 1);
    assert!(s.irq, "the second reads 0x10041");
}

/// A reverb that's just a delay: "same side" ~ copies the input in (vIIR 0x7FFF: [dst] = Lin
/// * 0x7FFF + prev * (1 - 0x7FFF)), comb 1 at full volume reads it straight back, and the two
/// all-pass filters at volume 0 are each a delay of their size (one step here). Left and right
/// use their own words.
fn delay_reverb(s: &mut Spu2) {
    let mut a = [0u32; 22];
    a[rv::APF1_SIZE] = 1;
    a[rv::APF2_SIZE] = 1;
    for side in 0..2 {
        a[rv::SAME_L_DST + side] = 0x100 + side as u32 * 0x1000;
        a[rv::COMB1_L + side] = 0x100 + side as u32 * 0x1000;
        a[rv::APF1_L_DST + side] = 0x200 + side as u32 * 0x1000;
        a[rv::APF2_L_DST + side] = 0x300 + side as u32 * 0x1000;
    }
    reverb_setup(s, a, [0x7FFF, 0x7FFF, 0, 0, 0, 0, 0, 0, 0x7FFF, 0x7FFF]);
}

#[test]
fn the_effect_path_resamples_with_the_half_band_filter() {
    let mut s = Spu2::new();
    delay_reverb(&mut s);
    s.write16(0x19A, ATTR_EFFECTS);
    // an impulse into the effect input (left)
    let outs: Vec<i32> = (0..100).map(|n| s.effect(0, if n == 0 { 0x4000 } else { 0 }, 0).0).collect();
    // filtered (39 taps, centre 19), taken every other sample, delayed 2 steps (4 samples),
    // filtered back up: symmetric about 19 + 4 + 19 = 42
    let peak = outs.iter().enumerate().max_by_key(|(_, v)| **v).unwrap().0;
    assert_eq!(peak, 42);
    for k in 1..40 { assert!((outs[42 - k] - outs[42 + k]).abs() <= 2, "symmetric at {k}: {} {}", outs[42 - k], outs[42 + k]); }
    // 41 and 43 are the middle tap (0x4000, doubled) times the taken sample beside the centre,
    // 10246 * 0x4000 >> 15 = 5123 (less a little for the not-quite-copy)
    assert!((5100..=5123).contains(&outs[41]), "{}", outs[41]);
    // the gain at 0 Hz is 1: the response adds up to the impulse (less what each stage's
    // rounding down loses, under 1%)
    let sum: i32 = outs.iter().sum();
    assert!((0x4000 - 0xA0..=0x4000).contains(&sum), "{sum:#x}");
}

#[test]
fn effect_return_goes_out_at_evol() {
    let mut s = Spu2::new();
    // MEMIN L (0x2000) at BVOL into the effect, the delay reverb, EVOL a half
    s.ram[0x2000..0x2200].fill(0x2000);
    delay_reverb(&mut s);
    s.write16(0x760 + 0xC, 0x7FFF);
    s.write16(0x760 + 0x4, 0x4000); // EVOLL
    s.write16(0x760, 0x3FFF);
    s.write16(0x198, 0x20); // MINEL only
    s.write16(0x19A, ATTR_EFFECTS);
    samples(&mut s, 200);
    let pos = (s.pos - 1) & 0x1FF;
    let out = s.ram[(0x800 + pos) as usize] as i16 as i32;
    // 0x2000 in, ~0x2000 back from the reverb, a half of that, times 0x7FFE
    assert!((out - 0x1000).abs() < 0x20, "{out:#x}");
    assert_eq!(s.ram[(0xA00 + pos) as usize], 0, "nothing on the right");
}

#[test]
fn a_wav_file_header() {
    let w = wav(&[1, -1, 2, -2]);
    assert_eq!(&w[0..4], b"RIFF");
    assert_eq!(u32::from_le_bytes(w[4..8].try_into().unwrap()), 36 + 8);
    assert_eq!(&w[8..16], b"WAVEfmt ");
    assert_eq!(u32::from_le_bytes(w[24..28].try_into().unwrap()), 48_000);
    assert_eq!(u16::from_le_bytes(w[32..34].try_into().unwrap()), 4);
    assert_eq!(&w[36..40], b"data");
    assert_eq!(&w[44..], &[1, 0, 0xFF, 0xFF, 2, 0, 0xFE, 0xFF]);
}

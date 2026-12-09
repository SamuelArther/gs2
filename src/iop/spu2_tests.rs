//! SPU2 tests, worked by hand from Sony's SPU2 Overview and psx-spx.

use super::*;

const C0: u32 = 0x1F90_0000;

/// An SPU2 with both cores out of soft reset (ATTR bit 15).
fn spu() -> Spu2 {
    let mut s = Spu2::new();
    s.write16(C0 + 0x19A, ATTR_ON);
    s.write16(C0 + 0x400 + 0x19A, ATTR_ON);
    s
}

/// Voice `v`'s register `r` (0 VOLL ... 7 VOLXR) on core `c`.
fn vreg(c: u32, v: u32, r: u32) -> u32 { C0 + 0x400 * c + 16 * v + 2 * r }
/// Voice `v`'s address register (0 SSAH, 1 SSAL, 2 LSAXH, 3 LSAXL, 4 NAXH, 5 NAXL).
fn areg(c: u32, v: u32, r: u32) -> u32 { C0 + 0x400 * c + 0x1C0 + 12 * v + 2 * r }

fn samples(s: &mut Spu2, n: u32) { s.tick(CLOCKS_PER_SAMPLE * n); }

/// An ADPCM block: header (shift, filter, flags) and 28 nibbles.
fn block(shift: u16, filter: u16, flags: u16, nibbles: [u8; 28]) -> [u16; 8] {
    let mut b = [0u16; 8];
    b[0] = shift | filter << 4 | flags << 8;
    for (i, &n) in nibbles.iter().enumerate() { b[1 + i / 4] |= ((n & 0xF) as u16) << (4 * (i % 4)); }
    b
}

fn put(s: &mut Spu2, at: u32, words: &[u16]) {
    for (i, &w) in words.iter().enumerate() { s.ram[at as usize + i] = w; }
}

#[test]
fn adpcm_decodes_by_shift_and_filter() {
    let mut s = spu();
    // shift 12 is the quietest (nibble 7 -> 7), filter 1 adds 60/64 of the last sample
    let mut n = [0u8; 28];
    n[0] = 7;
    n[1] = 0x8; // -8
    put(&mut s, 0x5000, &block(12, 1, 0, n));
    s.cores[0].voices[0].block = 0x5000;
    s.decode_block(0, 0);
    let v = s.cores[0].voices[0];
    // 7; -8 + (7 * 60 + 32) >> 6 = -8 + 7 = -1; (-60 + 32) >> 6 = -1 (rounds down)
    assert_eq!(&v.buf[3..6], &[7, -1, -1]);
    // shift 0 is the loudest: 7 << 12; filter 2: 115/64 of the last, -52/64 of the one before
    let mut m = [0u8; 28];
    m[0] = 7;
    put(&mut s, 0x5008, &block(0, 2, 0, m));
    s.cores[0].voices[0].block = 0x5008;
    s.decode_block(0, 0);
    let v = s.cores[0].voices[0];
    let (p1, p2) = (v.buf[2] as i32, v.buf[1] as i32);
    assert_eq!(v.buf[3] as i32, 0x7000 + ((p1 * 115 - p2 * 52 + 32) >> 6), "the history carries the previous block's end");
    // filter 0 with saturation: two loud nibbles can't go past 0x7FFF with filter 4
    put(&mut s, 0x5010, &block(0, 4, 0, [7; 28]));
    s.cores[0].voices[0].block = 0x5010;
    s.decode_block(0, 0);
    assert_eq!(s.cores[0].voices[0].buf[30], 0x7FFF);
    // shift 13-15 act like 9
    put(&mut s, 0x5018, &block(14, 0, 0, n));
    s.cores[0].voices[0].block = 0x5018;
    s.decode_block(0, 0);
    assert_eq!(s.cores[0].voices[0].buf[3], 7 << 3);
}

#[test]
fn gaussian_weights_sum_to_about_one() {
    for i in 0..256 {
        let sum = GAUSS[i] + GAUSS[0xFF - i] + GAUSS[0x100 + i] + GAUSS[0x1FF - i];
        assert!((0x7F7F..=0x7F81).contains(&sum), "{i}: {sum:#x}");
    }
}

#[test]
fn the_resampling_filter_has_unity_gain() {
    assert_eq!(FIR.iter().sum::<i32>(), 0x7FFE);
    assert_eq!(FIR[19], 0x4000);
}

/// A loud constant tone at voice 0: block of all-7 nibbles, filter 0, shift 0 (0x7000).
fn tone(s: &mut Spu2, at: u32, flags: u16) {
    put(s, at, &block(0, 0, flags, [7; 28]));
}

fn key_on(s: &mut Spu2, c: u32, v: u32) { s.write16(C0 + 0x400 * c + 0x1A0, 1 << v); }

#[test]
fn a_voice_plays_through_its_blocks_and_flags_endx() {
    let mut s = spu();
    tone(&mut s, 0x3000, 0);
    tone(&mut s, 0x3008, 1); // end, no repeat
    tone(&mut s, 0x3010, 0);
    s.write16(areg(0, 0, 0), 0);
    s.write16(areg(0, 0, 1), 0x3000);
    s.write16(vreg(0, 0, 2), 0x1000); // one sample per Ts
    s.write16(vreg(0, 0, 3), 0x000F); // fastest attack, SL max
    s.write16(vreg(0, 0, 4), 0x1FC0 & !0x1FC0 | (0x7F << 6) | 0x1F); // sustain frozen
    key_on(&mut s, 0, 0);
    assert_eq!(s.read16(C0 + 0x340), 0);
    samples(&mut s, 3);
    assert!(s.read16(vreg(0, 0, 5)) > 0, "the envelope is going up");
    samples(&mut s, 28 * 2);
    assert_eq!(s.read16(C0 + 0x340), 1, "ENDX after the end block");
    assert_eq!(s.read16(vreg(0, 0, 5)), 0, "ENVX 0 at the end without repeat");
    assert_eq!(s.key_ons, [1, 0]);
    s.write16(C0 + 0x340, 0);
    assert_eq!(s.read16(C0 + 0x340), 0, "writing ENDX clears it");
}

#[test]
fn a_repeating_voice_goes_back_to_its_loop_start() {
    let mut s = spu();
    tone(&mut s, 0x3000, 0);
    tone(&mut s, 0x3008, 4 | 2); // loop start
    tone(&mut s, 0x3010, 3); // end + repeat
    s.write16(areg(0, 2, 1), 0x3000);
    s.write16(vreg(0, 2, 2), 0x1000);
    key_on(&mut s, 0, 2);
    samples(&mut s, 2 + 28 * 3);
    assert_eq!(s.read16(C0 + 0x340), 1 << 2);
    assert_eq!(s.read16(areg(0, 2, 3)), 0x3008, "LSAX from the loop start flag");
    assert_eq!(s.cores[0].voices[2].block, 0x3008, "back at the loop point");
    // LSAX written by software (more than 4 Ts after key on) beats the flag
    s.write16(areg(0, 2, 3), 0x3000);
    samples(&mut s, 28 * 3);
    assert_eq!(s.read16(areg(0, 2, 3)), 0x3000);
}

#[test]
fn lsax_written_within_4_ts_of_key_on_is_ignored() {
    let mut s = spu();
    tone(&mut s, 0x3000, 4 | 2 | 1);
    s.write16(areg(0, 0, 1), 0x3000);
    s.write16(vreg(0, 0, 2), 0x1000);
    key_on(&mut s, 0, 0);
    samples(&mut s, 2);
    s.write16(areg(0, 0, 3), 0x4000);
    assert_eq!(s.read16(areg(0, 0, 3)), 0x3000);
}

#[test]
fn the_pitch_counter_tops_out_at_0x4000() {
    let mut s = spu();
    for b in 0..8 { tone(&mut s, 0x3000 + 8 * b, 0); }
    s.write16(areg(0, 0, 1), 0x3000);
    s.write16(vreg(0, 0, 2), 0x3FFF);
    key_on(&mut s, 0, 0);
    samples(&mut s, 1);
    let c0 = s.cores[0].voices[0].counter;
    samples(&mut s, 1);
    assert_eq!(s.cores[0].voices[0].counter - c0, 0x3FFF);
    s.write16(vreg(0, 0, 2), 0xFFFF);
    let c1 = s.cores[0].voices[0].counter;
    samples(&mut s, 1);
    assert_eq!((s.cores[0].voices[0].counter + (28 << 12) - c1) % (28 << 12), 0x4000);
}

#[test]
fn envelope_slides_follow_the_step_rules() {
    // rate 0 attack (shift 0, step +7): 7 << 11 a sample
    let mut c = 0;
    assert_eq!(slide(0, &mut c, 0, false, false, false, false), 7 << 11);
    // shift 12: every other sample
    let mut c = 0;
    let r = 12 << 2;
    assert_eq!(slide(0, &mut c, r, false, false, false, false), 0);
    assert_eq!(slide(0, &mut c, r, false, false, false, false), 7);
    // exponential increase above 0x6000 slows down (shift < 10: step / 4)
    let mut c = 0;
    assert_eq!(slide(0x6001, &mut c, 4 << 2, true, false, false, false), 0x6001 + ((7 << 7) >> 2));
    // exponential decrease: step scaled by the level
    let mut c = 0;
    assert_eq!(slide(0x4000, &mut c, 0, true, true, false, false), 0x4000 + ((-8 << 11) * 0x4000 >> 15));
    // frozen never moves
    let mut c = 0;
    assert_eq!(slide(0x1234, &mut c, 0x7F, false, false, false, true), 0x1234);
}

#[test]
fn volumes_are_direct_or_slide() {
    let mut s = spu();
    s.write16(vreg(0, 5, 0), 0x3FFF);
    samples(&mut s, 1);
    assert_eq!(s.read16(vreg(0, 5, 6)), 0x7FFE, "direct: twice the value");
    s.write16(vreg(0, 5, 0), 0x4000);
    samples(&mut s, 1);
    assert_eq!(s.read16(vreg(0, 5, 6)) as i16, -0x8000, "negative: phase reversed");
    // linear decrease from there... a positive volume going down to 0
    s.write16(vreg(0, 5, 1), 0x2000);
    samples(&mut s, 1);
    s.write16(vreg(0, 5, 1), 0x8000 | 0x2000); // -lin, rate 0
    samples(&mut s, 1);
    assert_eq!(s.read16(vreg(0, 5, 7)), 0x4000 - (8 << 11));
    samples(&mut s, 10);
    assert_eq!(s.read16(vreg(0, 5, 7)), 0);
}

#[test]
fn the_data_port_and_dma_fill_memory_at_tsa() {
    let mut s = spu();
    s.write16(C0 + 0x1A8, 0x0001);
    s.write16(C0 + 0x1AA, 0x2345);
    for w in [0x1111, 0x2222, 0x3333] { s.write16(C0 + 0x1AC, w); }
    s.write16(C0 + 0x19A, 1 << 4);
    assert_eq!(&s.ram[0x12345..0x12348], &[0x1111, 0x2222, 0x3333]);
    assert_ne!(s.read16(C0 + 0x344) & STATX_BUSY, 0, "busy for a while");
    s.tick(transfer_clocks(3) as u32);
    assert_eq!(s.read16(C0 + 0x344) & STATX_BUSY, 0);
    assert_eq!(s.read16(C0 + 0x344) & 0x3F, 1 << 4, "STATX shows the mode");
    // DMA on core 1: done after a word's time each
    s.write16(C0 + 0x400 + 0x1A8, 0);
    s.write16(C0 + 0x400 + 0x1AA, 0x8000);
    s.dma_write(1, vec![5; 0x200], 0x1234);
    assert_eq!(&s.ram[0x8000..0x8004], &[5, 5, 5, 5]);
    s.tick(0x420 - 1);
    assert!(s.dma_done.is_empty(), "0x100 32-bit words take 0x420 clocks");
    s.tick(1);
    assert_eq!(s.dma_done, vec![(7, 0x1234)]);
    // and back out
    s.write16(C0 + 0x400 + 0x1AA, 0x8001);
    assert_eq!(s.dma_read(1, 2, 0), vec![5, 5]);
}

#[test]
fn touching_irqa_interrupts_until_the_irq_is_turned_off() {
    let mut s = spu();
    s.write16(C0 + 0x19C, 0);
    s.write16(C0 + 0x19E, 0x4002);
    s.write16(C0 + 0x19A, ATTR_IRQ);
    s.write16(C0 + 0x1AA, 0x4000);
    s.dma_write(0, vec![1, 2, 3], 0);
    assert!(s.irq);
    assert_ne!(s.read16(C0 + 0x344) & STATX_IRQ, 0);
    s.irq = false;
    s.write16(C0 + 0x19A, 0);
    assert_eq!(s.read16(C0 + 0x344) & STATX_IRQ, 0);
    // the pointer left at TSA + size + 1 counts too (Sony)
    s.write16(C0 + 0x19A, ATTR_IRQ);
    s.write16(C0 + 0x1AA, 0x4000);
    s.write16(C0 + 0x19E, 0x4004);
    s.dma_write(0, vec![1, 2], 0);
    assert!(!s.irq, "0x4000-0x4001 written, the pointer left at 0x4003");
    s.write16(C0 + 0x19E, 0x4003);
    s.write16(C0 + 0x1AA, 0x4000);
    s.dma_write(0, vec![1, 2], 0);
    assert!(s.irq, "the pointer left at TSA + 2 + 1");
}

#[test]
fn voices_mix_through_the_switches_into_the_output_areas_and_out() {
    let mut s = spu();
    tone(&mut s, 0x3000, 3 | 4);
    s.write16(areg(0, 1, 1), 0x3000);
    s.write16(vreg(0, 1, 2), 0x1000);
    s.write16(vreg(0, 1, 0), 0x3FFF);
    s.write16(vreg(0, 1, 1), 0x3FFF);
    s.write16(vreg(0, 1, 3), 0x000F);
    s.write16(vreg(0, 1, 4), 0x1FC0);
    s.write16(C0 + 0x188, 1 << 1); // VMIXL voice 1
    s.write16(C0 + 0x198, 1 << 11); // MMIX: dry L out
    s.write16(C0 + 0x760, 0x3FFF); // MVOLL core 0
    s.write16(C0 + 0x400 + 0x198, 1 << 3 | 1 << 2); // core 1 passes core 0 through
    s.write16(C0 + 0x768 + 0x28, 0x7FFF); // AVOLL core 1
    s.write16(C0 + 0x760 + 0x28, 0x3FFF); // MVOLL core 1
    s.capture = true;
    key_on(&mut s, 0, 1);
    samples(&mut s, 200);
    let a = s.take_audio();
    let last = a[a.len() - 2];
    assert!(last > 0x6000, "loud on the left: {last}");
    assert_eq!(a[a.len() - 1], 0, "nothing on the right");
    // voice 1's output area and the dry L area have it too
    let pos = (s.pos + 0x1FF) & 0x1FF;
    assert!(s.ram[(OUT_VOICE1[0] + pos) as usize] as i16 > 0x6000);
    assert!(s.ram[(OUT_MIX[0] + pos) as usize] as i16 > 0x6000);
    assert_eq!(s.ram[(OUT_MIX[0] + 0x200 + pos) as usize], 0);
}

#[test]
fn autodma_fills_the_half_that_isnt_playing() {
    let mut s = spu();
    s.write16(C0 + 0x1B0, 1);
    // two blocks: 256 left + 256 right each
    let words: Vec<u16> = (0..1024).map(|i| i as u16).collect();
    s.dma_write(0, words, 0x777);
    assert_eq!(s.pos, 0);
    assert_eq!(s.ram[0x2100], 0, "half 1 filled first");
    assert_eq!(s.ram[0x2100 + 1], 1);
    assert_eq!(s.ram[0x2300 + 1], 257);
    assert!(s.dma_done.is_empty(), "the second block waits for half 0 to play");
    samples(&mut s, 256);
    assert_eq!(s.ram[0x2000 + 5], 512 + 5);
    assert_eq!(s.dma_done, vec![(4, 0x777)]);
}

#[test]
fn the_input_area_mixes_at_bvol() {
    let mut s = spu();
    s.ram[0x2000] = 0x4000;
    s.write16(C0 + 0x76C, 0x7FFF); // BVOLL core 0
    s.write16(C0 + 0x198, 1 << 7); // MINL
    s.write16(C0 + 0x760, 0x3FFF);
    s.write16(C0 + 0x400 + 0x198, 1 << 3);
    s.write16(C0 + 0x768 + 0x28, 0x7FFF);
    s.write16(C0 + 0x760 + 0x28, 0x3FFF);
    s.capture = true;
    samples(&mut s, 1);
    let a = s.take_audio();
    assert!((0x3FF0..=0x4000).contains(&a[0]), "{:#x}", a[0]);
}

#[test]
fn a_wav_file_header() {
    let w = wav(&[1, -1]);
    assert_eq!(&w[0..4], b"RIFF");
    assert_eq!(u32::from_le_bytes(w[4..8].try_into().unwrap()), 36 + 4);
    assert_eq!(u32::from_le_bytes(w[24..28].try_into().unwrap()), 48_000);
    assert_eq!(&w[44..48], &[1, 0, 0xFF, 0xFF]);
}

#[test]
fn in_soft_reset_voices_are_off_and_key_on_is_ignored() {
    let mut s = spu();
    tone(&mut s, 0x3000, 3 | 4);
    s.write16(areg(0, 0, 1), 0x3000);
    s.write16(vreg(0, 0, 2), 0x1000);
    s.write16(vreg(0, 0, 3), 0x000F);
    s.write16(vreg(0, 0, 4), 0x1FC0);
    key_on(&mut s, 0, 0);
    samples(&mut s, 50);
    assert!(s.read16(vreg(0, 0, 5)) > 0, "playing");
    // ATTR bit 15 to 0: every voice keyed off, its envelope at 0 (psx-spx)
    s.write16(C0 + 0x19A, 0);
    samples(&mut s, 1);
    assert_eq!(s.read16(vreg(0, 0, 5)), 0);
    key_on(&mut s, 0, 0);
    samples(&mut s, 50);
    assert_eq!(s.read16(vreg(0, 0, 5)), 0, "key on ignored in reset");
    assert_eq!(s.key_ons, [1, 0]);
    s.write16(C0 + 0x19A, ATTR_ON);
    key_on(&mut s, 0, 0);
    samples(&mut s, 50);
    assert!(s.read16(vreg(0, 0, 5)) > 0, "and back again");
}

/// What GTA III's sound driver does after its intro movie: AutoDMA off, the core reset (ATTR
/// 0, then bit 15), then it waits for STATX to show nothing busy.
#[test]
fn a_reset_after_autodma_finishes_with_statx_not_busy() {
    let mut s = spu();
    s.write16(C0 + 0x1B0, 1);
    s.dma_write(0, vec![0; 4096], 0x100);
    assert_ne!(s.read16(C0 + 0x344) & STATX_BUSY, 0, "busy feeding the input area");
    s.write16(C0 + 0x1B0, 0);
    s.write16(C0 + 0x19A, 0);
    s.write16(C0 + 0x19A, ATTR_ON);
    assert_eq!(s.read16(C0 + 0x344), 0, "the reset is done: nothing busy, mode 0");
    samples(&mut s, 1000);
    assert_eq!(s.read16(C0 + 0x344), 0);
    assert!(s.dma_done.is_empty(), "the dropped AutoDMA transfer doesn't finish");
}

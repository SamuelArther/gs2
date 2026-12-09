//! GS tests: register writes as the GIF makes them, then what lands in local memory.

use super::*;

fn gs() -> Gs {
    let mut g = Gs::new();
    // context 1: a 64-wide PSMCT32 frame at 0, scissor 0-63 x 0-63, no Z test, offset 0
    g.write(0x4C, 1 << 16);
    g.write(0x40, 63 << 16 | 63 << 48);
    g.write(0x4E, 1 << 32); // ZBUF: masked
    g.write(0x47, 0);
    g
}

fn px(g: &Gs, x: u32, y: u32) -> u32 { mem::read(&g.vram, PSMCT32, 0, 1, x, y) }

fn xyz(x: i32, y: i32, z: u32) -> u64 { (x as u64 * 16) | ((y as u64 * 16) << 16) | (z as u64) << 32 }

fn rgba(r: u8, g: u8, b: u8, a: u8) -> u64 { u64::from_le_bytes([r, g, b, a, 0, 0, 0x80, 0x3F]) }

/// How many pixels of the 64x64 frame aren't 0.
fn count(g: &Gs) -> usize { (0..64).flat_map(|y| (0..64).map(move |x| (x, y))).filter(|&(x, y)| px(g, x, y) != 0).count() }

#[test]
fn a_sprite_covers_its_first_corner_up_to_the_second() {
    let mut g = gs();
    g.write(0x00, 6); // sprite
    g.write(0x01, rgba(10, 20, 30, 40));
    g.write(0x05, xyz(2, 3, 0));
    g.write(0x05, xyz(6, 5, 0));
    assert_eq!(px(&g, 2, 3), 0x281E_140A);
    assert_eq!(px(&g, 5, 4), 0x281E_140A);
    assert_eq!(px(&g, 6, 4), 0, "the right edge isn't drawn");
    assert_eq!(px(&g, 5, 5), 0, "nor the bottom");
    assert_eq!(count(&g), 4 * 2);
    assert_eq!(g.prims, 1);
}

#[test]
fn triangles_sharing_an_edge_draw_each_pixel_once() {
    let mut g = gs();
    // two triangles making a 16x16 square, additive blending: a pixel drawn twice would show
    g.write(0x00, 3 | 1 << 6);
    g.write(0x42, 0 | 2 << 2 | 2 << 4 | 1 << 6 | 0x80 << 32); // Cs * FIX(1.0) + Cd
    g.write(0x01, rgba(1, 1, 1, 0x80));
    for (x, y) in [(0, 0), (16, 0), (0, 16), (16, 0), (16, 16), (0, 16)] { g.write(0x05, xyz(x, y, 0)); }
    assert_eq!(count(&g), 256);
    assert!((0..16).all(|y| (0..16).all(|x| px(&g, x, y) == 0x8001_0101)), "every pixel exactly once");
}

#[test]
fn strips_and_fans_reuse_vertices() {
    let mut g = gs();
    g.write(0x00, 4); // triangle strip
    g.write(0x01, rgba(9, 9, 9, 9));
    for (x, y) in [(0, 0), (0, 8), (8, 0), (8, 8), (16, 0)] { g.write(0x05, xyz(x, y, 0)); }
    assert_eq!(g.prims, 3);
    g.write(0x00, 5); // fan
    for (x, y) in [(32, 32), (40, 32), (40, 40), (32, 40)] { g.write(0x05, xyz(x, y, 0)); }
    assert_eq!(g.prims, 5);
    // XYZ3 queues without drawing
    g.write(0x00, 3);
    g.write(0x0D, xyz(0, 0, 0));
    g.write(0x0D, xyz(8, 0, 0));
    g.write(0x0D, xyz(0, 8, 0));
    assert_eq!(g.prims, 5);
}

#[test]
fn gouraud_shading_blends_the_corner_colours() {
    let mut g = gs();
    g.write(0x00, 3 | 1 << 3);
    g.write(0x01, rgba(0, 0, 0, 0));
    g.write(0x05, xyz(0, 0, 0));
    g.write(0x01, rgba(200, 0, 0, 0));
    g.write(0x05, xyz(40, 0, 0));
    g.write(0x01, rgba(0, 0, 0, 0));
    g.write(0x05, xyz(0, 40, 0));
    let r = |x| px(&g, x, 0) & 0xFF;
    assert_eq!(r(0), 0);
    assert_eq!(r(20), 100);
    assert!(r(30) > r(20));
}

#[test]
fn the_depth_test_keeps_the_nearer_pixel() {
    let mut g = gs();
    g.write(0x4E, 0x100 | 0 << 24); // ZBUF at page 0x100, PSMZ32, written
    g.write(0x47, 1 << 16 | 2 << 17); // ZTE, GEQUAL
    g.write(0x00, 6);
    g.write(0x01, rgba(1, 0, 0, 0));
    g.write(0x05, xyz(0, 0, 100));
    g.write(0x05, xyz(4, 4, 100));
    g.write(0x01, rgba(2, 0, 0, 0));
    g.write(0x05, xyz(2, 0, 50)); // further away: hidden
    g.write(0x05, xyz(8, 4, 50));
    assert_eq!(px(&g, 1, 1), 1);
    assert_eq!(px(&g, 3, 1), 1, "behind the first sprite");
    assert_eq!(px(&g, 5, 1), 2, "nothing in front there");
    assert_eq!(mem::read(&g.vram, PSMZ32, 0x100 * 32, 1, 5, 1), 50);
}

#[test]
fn alpha_test_fail_modes_and_frame_mask() {
    let mut g = gs();
    g.write(0x47, 1 | 6 << 1 | 0x80 << 4 | 1 << 12); // alpha > 0x80, else frame only... (FB_ONLY)
    g.write(0x00, 6);
    g.write(0x01, rgba(5, 5, 5, 0x10));
    g.write(0x05, xyz(0, 0, 0));
    g.write(0x05, xyz(1, 1, 0));
    assert_eq!(px(&g, 0, 0), 0x1005_0505, "FB_ONLY still writes the frame");
    g.write(0x47, 1 | 6 << 1 | 0x80 << 4);
    g.write(0x05, xyz(1, 0, 0));
    g.write(0x05, xyz(2, 1, 0));
    assert_eq!(px(&g, 1, 0), 0, "KEEP writes nothing");
    g.write(0x47, 0);
    g.write(0x4C, 1 << 16 | 0xFF00_FF00 << 32); // FBMSK: keep alpha and green
    g.write(0x05, xyz(2, 0, 0));
    g.write(0x05, xyz(3, 1, 0));
    assert_eq!(px(&g, 2, 0), 0x0005_0005);
}

#[test]
fn textures_through_a_clut_with_decal() {
    let mut g = gs();
    // a 4-bit 16x16 texture at block 0x200, its CLUT (16 PSMCT32 colours, 8x2) at block 0x300
    for i in 0..16u32 { mem::write(&mut g.vram, PSMCT32, 0x300, 1, i % 8, i / 8, 0xFF00_0000 | i * 0x10101); }
    for y in 0..16 { for x in 0..16 { mem::write(&mut g.vram, PSMT4, 0x200, 2, x, y, x); } }
    // TEX0: TBP 0x200, TBW 2, PSMT4, 16x16, TCC, decal, CBP 0x300, CLD 1
    let tex0 = 0x200 | 2 << 14 | (PSMT4 as u64) << 20 | 4 << 26 | 4 << 30 | 1 << 34 | 1 << 35 | 0x300 << 37 | 1 << 61;
    g.write(0x06, tex0);
    assert_eq!(g.clut[3], 0x0303);
    g.write(0x00, 6 | 1 << 4 | 1 << 8); // sprite, textured, UV
    g.write(0x03, 0);
    g.write(0x05, xyz(0, 0, 0));
    g.write(0x03, (16 * 16) | (16 * 16) << 16);
    g.write(0x05, xyz(16, 16, 0));
    assert_eq!(px(&g, 5, 9), 0xFF05_0505, "texel 5's colour");
    assert_eq!(px(&g, 15, 0), 0xFF0F_0F0F);
}

#[test]
fn host_to_local_transfers_in_each_format() {
    let mut g = Gs::new();
    // 4x2 PSMCT32 at (8, 4) in a 64-wide buffer at block 0x40
    g.write(0x50, (0x40u64 << 32) | 1 << 48 | (PSMCT32 as u64) << 56);
    g.write(0x51, 8 << 32 | 4 << 48);
    g.write(0x52, 4 | 2 << 32);
    g.write(0x53, 0);
    for i in 0..4u64 { g.write(0x54, (2 * i) | (2 * i + 1) << 32); }
    assert_eq!(mem::read(&g.vram, PSMCT32, 0x40, 1, 8, 4), 0);
    assert_eq!(mem::read(&g.vram, PSMCT32, 0x40, 1, 11, 5), 7);
    // 24-bit pixels straddle the 64-bit writes
    g.write(0x50, (0x40u64 << 32) | 1 << 48 | (PSMCT24 as u64) << 56);
    g.write(0x51, 0);
    g.write(0x52, 8 | 1 << 32);
    g.write(0x53, 0);
    let bytes: Vec<u8> = (0..24).collect();
    for c in bytes.chunks(8) { g.write(0x54, u64::from_le_bytes(c.try_into().unwrap())); }
    assert_eq!(mem::read(&g.vram, PSMCT24, 0x40, 1, 2, 0), 0x08_0706);
    // 4-bit, through GIF IMAGE quadwords
    g.write(0x50, (0x80u64 << 32) | 2 << 48 | (PSMT4 as u64) << 56);
    g.write(0x52, 32 | 1 << 32);
    g.write(0x53, 0);
    g.image_data(0xFEDC_BA98_7654_3210_FEDC_BA98_7654_3210, 128);
    assert_eq!(mem::read(&g.vram, PSMT4, 0x80, 2, 1, 0), 1);
    assert_eq!(mem::read(&g.vram, PSMT4, 0x80, 2, 31, 0), 0xF);
    // local to local: copy the 32-bit block over
    g.write(0x50, 0x40 | 1 << 16 | (0x100u64 << 32) | 1 << 48);
    g.write(0x51, 8 | 4 << 16);
    g.write(0x52, 4 | 2 << 32);
    g.write(0x53, 2);
    assert_eq!(mem::read(&g.vram, PSMCT32, 0x100, 1, 3, 1), 7);
}

#[test]
fn packed_mode_conversions() {
    let mut g = gs();
    g.packed(0x0, 6);
    g.packed(0x2, (1.0f32.to_bits() as u128) | (2.0f32.to_bits() as u128) << 32 | (0.5f32.to_bits() as u128) << 64);
    g.packed(0x1, 1 | 2 << 32 | 3u128 << 64 | 4u128 << 96);
    assert_eq!(g.regs[0x01], 0x3F00_0000_0403_0201, "RGBAQ with Q from ST");
    // XYZF2: Z and F from the top 28 bits of their words
    g.packed(0x4, 0x10 | 0x20 << 32 | (0x123_4560u128) << 64 | (0xAB0u128) << 96);
    assert_eq!(g.regs[0x04], 0x10 | 0x20 << 16 | 0x12_3456 << 32 | 0xAB << 56);
    // ADC: XYZ3, no kick
    g.packed(0x5, 1u128 << 111);
    assert_eq!(g.prims, 0);
    // A+D
    g.packed(0xE, 0x55 | 0x3Du128 << 64);
    assert_eq!(g.regs[0x3D], 0x55);
}

#[test]
fn signal_finish_and_vsync_interrupt_unless_masked() {
    let mut g = Gs::new();
    g.write(0x61, 0);
    assert_eq!(g.priv_read32(0x1000) & 2, 2, "FINISH flagged");
    assert!(!g.irq, "IMR masks everything at first");
    g.priv_write32(0x1000, 2);
    g.priv_write32(0x1010, 0x7F00 & !(1 << 9));
    g.write(0x61, 0);
    assert!(g.irq);
    g.irq = false;
    g.write(0x60, 0x1234 | 0xFFFF << 32);
    assert_eq!(g.siglblid & 0xFFFF_FFFF, 0x1234);
    assert!(!g.irq, "SIGNAL still masked");
    g.priv_write32(0x1010, 0x7F00 & !(1 << 11));
    g.smode2 = 1;
    g.vsync();
    assert!(g.irq);
    assert_eq!(g.priv_read32(0x1000) & (1 << 13), 1 << 13, "the field flipped");
}

#[test]
fn the_picture_comes_from_the_display_circuit() {
    let mut g = gs();
    g.write(0x00, 6);
    g.write(0x01, rgba(1, 2, 3, 0));
    g.write(0x05, xyz(0, 0, 0));
    g.write(0x05, xyz(2, 2, 0));
    g.pmode = 1;
    g.dispfb[0] = 1 << 9; // FBP 0, FBW 1, PSMCT32
    g.display[0] = (63u64 << 32) | (31u64 << 44); // 64x32
    let (w, h, p) = g.picture().unwrap();
    assert_eq!((w, h), (64, 32));
    assert_eq!(p[0], 0xFF03_0201);
    assert_eq!(p[2], 0xFF00_0000);
}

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

fn px(g: &Gs, x: u32, y: u32) -> u32 { mem::read(&g.raster().vram, PSMCT32, 0, 1, x, y) }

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
    assert_eq!(mem::read(&g.raster().vram, PSMZ32, 0x100 * 32, 1, 5, 1), 50);
}

/// A triangle with the same Z at every corner has exactly that Z at every pixel: GTA III draws
/// its HUD at Z = 0xFFFF, a black shadow and then the text over it with GEQUAL, and with a
/// hair less than 0xFFFF in places the text failed against its own shadow.
#[test]
fn a_flat_triangle_has_exactly_its_corners_z_everywhere() {
    let mut g = gs();
    g.write(0x4E, 0x100 | 0xA << 24); // ZBUF at page 0x100, PSMZ16S, written
    g.write(0x47, 1 << 16 | 2 << 17); // ZTE, GEQUAL
    // GTA III's clock's first digit (moved 440 pixels left; 12.4 fixed point): its shadow,
    // 2 pixels down and right, then the digit
    let tri = |g: &mut Gs, c: u8, d: i32| {
        g.write(0x00, 3);
        g.write(0x01, rgba(c, 0, 0, 0));
        for (x, y) in [(368, 328), (368, 731), (777, 731)] {
            g.write(0x05, (x + d) as u64 | ((y + d) as u64) << 16 | 0xFFFF << 32);
        }
    };
    tri(&mut g, 1, 32);
    tri(&mut g, 2, 0);
    let drawn: Vec<u32> = (0..64).flat_map(|y| (0..64).map(move |x| (x, y))).map(|(x, y)| px(&g, x, y)).filter(|&p| p != 0).collect();
    assert!(drawn.iter().filter(|&&p| p == 2).count() > 100);
    // where the digit covers its shadow, it wins everywhere
    for y in 0..64 { for x in 0..64 {
        let inside = |x: i32, y: i32| { let (x, y) = (x * 16 - 368, y * 16 - 328); x >= 0 && y < 403 && x * 403 <= y * 409 };
        if inside(x as i32, y as i32) && inside(x as i32 - 2, y as i32 - 2) { assert_eq!(px(&g, x, y), 2, "({x}, {y})"); }
    } }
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
    for i in 0..16u32 { mem::write(&mut g.raster().vram, PSMCT32, 0x300, 1, i % 8, i / 8, 0xFF00_0000 | i * 0x10101); }
    for y in 0..16 { for x in 0..16 { mem::write(&mut g.raster().vram, PSMT4, 0x200, 2, x, y, x); } }
    // TEX0: TBP 0x200, TBW 2, PSMT4, 16x16, TCC, decal, CBP 0x300, CLD 1
    let tex0 = 0x200 | 2 << 14 | (PSMT4 as u64) << 20 | 4 << 26 | 4 << 30 | 1 << 34 | 1 << 35 | 0x300 << 37 | 1 << 61;
    g.write(0x06, tex0);
    assert_eq!(g.raster().clut[3], 0x0303);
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
    assert_eq!(mem::read(&g.raster().vram, PSMCT32, 0x40, 1, 8, 4), 0);
    assert_eq!(mem::read(&g.raster().vram, PSMCT32, 0x40, 1, 11, 5), 7);
    // 24-bit pixels straddle the 64-bit writes
    g.write(0x50, (0x40u64 << 32) | 1 << 48 | (PSMCT24 as u64) << 56);
    g.write(0x51, 0);
    g.write(0x52, 8 | 1 << 32);
    g.write(0x53, 0);
    let bytes: Vec<u8> = (0..24).collect();
    for c in bytes.chunks(8) { g.write(0x54, u64::from_le_bytes(c.try_into().unwrap())); }
    assert_eq!(mem::read(&g.raster().vram, PSMCT24, 0x40, 1, 2, 0), 0x08_0706);
    // 4-bit, through GIF IMAGE quadwords
    g.write(0x50, (0x80u64 << 32) | 2 << 48 | (PSMT4 as u64) << 56);
    g.write(0x52, 32 | 1 << 32);
    g.write(0x53, 0);
    g.image_data(0xFEDC_BA98_7654_3210_FEDC_BA98_7654_3210, 128);
    assert_eq!(mem::read(&g.raster().vram, PSMT4, 0x80, 2, 1, 0), 1);
    assert_eq!(mem::read(&g.raster().vram, PSMT4, 0x80, 2, 31, 0), 0xF);
    // local to local: copy the 32-bit block over
    g.write(0x50, 0x40 | 1 << 16 | (0x100u64 << 32) | 1 << 48);
    g.write(0x51, 8 | 4 << 16);
    g.write(0x52, 4 | 2 << 32);
    g.write(0x53, 2);
    assert_eq!(mem::read(&g.raster().vram, PSMCT32, 0x100, 1, 3, 1), 7);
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


/// REGION_CLAMP with its minimum above its maximum draws (GS2's choice: the maximum wins)
/// instead of stopping the GS.
#[test]
fn region_clamp_with_min_above_max_uses_the_max() {
    let mut g = gs();
    // a 16x16 PSMCT32 texture at block 0x200, each texel saying where it is
    for y in 0..16 { for x in 0..16 { mem::write(&mut g.raster().vram, PSMCT32, 0x200, 1, x, y, 0xFF00_0000 | y << 8 | x); } }
    // TEX0: TBP 0x200, TBW 1, PSMCT32, 16x16, TCC, decal
    g.write(0x06, 0x200 | 1 << 14 | 4 << 26 | 4 << 30 | 1 << 34 | 1 << 35);
    // CLAMP: REGION_CLAMP both ways, MINU 10 > MAXU 3, MINV 12 > MAXV 5
    g.write(0x08, 2 | 2 << 2 | 10 << 4 | 3 << 14 | 12 << 24 | 5 << 34);
    g.write(0x00, 6 | 1 << 4 | 1 << 8); // sprite, textured, UV
    g.write(0x03, 0);
    g.write(0x05, xyz(0, 0, 0));
    g.write(0x03, (16 * 16) | (16 * 16) << 16);
    g.write(0x05, xyz(16, 16, 0));
    assert_eq!(px(&g, 0, 0), 0xFF00_0503);
    assert_eq!(px(&g, 15, 15), 0xFF00_0503);
}

/// Image data goes where BITBLTBUF, TRXPOS and TRXREG say when it arrives, even if they
/// change part way through a transfer.
#[test]
fn image_data_follows_the_transfer_registers_as_they_are_then() {
    for threaded in [false, true] {
        let mut g = Gs::with_thread(threaded);
        // 4x2 PSMCT32 at (0, 0) in a 64-wide buffer at block 0x40
        g.write(0x50, (0x40u64 << 32) | 1 << 48 | (PSMCT32 as u64) << 56);
        g.write(0x51, 0);
        g.write(0x52, 4 | 2 << 32);
        g.write(0x53, 0);
        g.image_data(1 | 2 << 32 | 3 << 64 | 4 << 96, 128);
        // the rest of it lands 16 pixels to the right, the last two at another BP
        g.write(0x51, 16 << 32);
        g.write(0x54, 5 | 6 << 32);
        g.write(0x50, (0x80u64 << 32) | 1 << 48 | (PSMCT32 as u64) << 56);
        g.write(0x54, 7 | 8 << 32);
        let r = g.raster();
        let at = |bp, x, y| mem::read(&r.vram, PSMCT32, bp, 1, x, y);
        assert_eq!([at(0x40, 0, 0), at(0x40, 3, 0)], [1, 4], "threaded {threaded}");
        assert_eq!([at(0x40, 16, 1), at(0x40, 17, 1), at(0x80, 18, 1), at(0x80, 19, 1)], [5, 6, 7, 8], "threaded {threaded}");
        assert_eq!(at(0x40, 0, 1), 0, "threaded {threaded}");
    }
}

/// Drawing on the second thread gives exactly what drawing straight away gives: a long, busy
/// run of register writes (every primitive, both contexts, textures in every format with CLUT
/// loads, Z, blending, fog, dithering, transfers in and inside memory), looked at now and then
/// along the way and at the end, the whole memory, the CLUT and the pixel count.
#[test]
fn drawing_on_a_second_thread_is_exactly_drawing_straight_away() {
    let mut x = 0x2545_F491_4F6C_DD1Du64;
    let mut next = move || { x ^= x << 13; x ^= x >> 7; x ^= x << 17; x };
    let (mut threaded, mut straight) = (Gs::with_thread(true), Gs::with_thread(false));
    let same = |a: &Gs, b: &Gs, when: &str| {
        let (a, b) = (a.raster(), b.raster());
        assert!(a.vram == b.vram, "memory differs {when}");
        assert_eq!(a.clut, b.clut, "CLUT {when}");
        assert_eq!(a.pixels, b.pixels, "pixels {when}");
    };
    let frames = [PSMCT32, PSMCT24, PSMCT16, PSMCT16S];
    let textures = [PSMCT32, PSMCT24, PSMCT16, PSMCT16S, PSMT8, PSMT4, PSMT8H, PSMT4HL, PSMT4HH];
    // CLAMP: any wrap modes, with each minimum at or below its maximum (REGION_CLAMP with
    // them the other way round panics today: that's for a separate fix, not this test)
    let clamp = |v: u64| {
        let (u0, u1, v0, v1) = (v >> 4 & 0x3FF, v >> 14 & 0x3FF, v >> 24 & 0x3FF, v >> 34 & 0x3FF);
        v & 0xF | u0.min(u1) << 4 | u0.max(u1) << 14 | v0.min(v1) << 24 | v0.max(v1) << 34
    };
    // (not a register: a quadword of image data from the GIF's IMAGE mode)
    const IMAGE_QW: u32 = 0x1_0000;
    let mut drawn = 0;
    for n in 0..20_000u32 {
        let r = next();
        let small = |v: u64, m: u64| v % m;
        let w: Vec<(u32, u64)> = match r % 16 {
            // a primitive: PRIM, then enough vertices for it with colours and coordinates
            0..=5 => {
                let prim = small(r >> 8, 7);
                // IIP, TME, FGE, ABE, FST and CTXT at random (no AA1)
                let attrs = (r >> 16) & (1 << 3 | 1 << 4 | 1 << 5 | 1 << 6 | 1 << 8 | 1 << 9);
                let mut w = vec![(0x00, prim | attrs)];
                for _ in 0..[1, 2, 2, 3, 4, 4, 2][prim as usize] {
                    let v = next();
                    let q = [1.0f32, 0.5, 2.0, 0.25][small(v, 4) as usize];
                    w.push((0x01, (v >> 2) & 0xFFFF_FFFF | (q.to_bits() as u64) << 32));
                    let (s, t) = (small(v >> 34, 64) as f32 / 32.0, small(v >> 40, 64) as f32 / 32.0);
                    w.push((0x02, s.to_bits() as u64 | (t.to_bits() as u64) << 32));
                    w.push((0x03, small(v >> 46, 2048) | small(v >> 52, 2048) << 16));
                    let (px, py) = (small(next(), 120 * 16), small(next(), 120 * 16));
                    w.push((if v & 1 << 63 != 0 { 0x04 } else { 0x05 }, px | py << 16 | small(next(), 1 << 24) << 32 | (next() & 0xFF) << 56));
                }
                drawn += 1;
                w
            }
            // the frame, Z buffer, test, alpha and texture settings, either context
            6..=11 => {
                let c = r >> 8 & 1;
                let v = next();
                match r % 16 {
                    6 => vec![(0x4C + c as u32, small(v, 8) * 2 | (1 + small(v >> 4, 3)) << 16 | (frames[small(v >> 8, 4) as usize] as u64) << 24 | if v >> 12 & 3 == 0 { (next() & 0xFF00_FF00) << 32 } else { 0 })],
                    7 => vec![(0x4E + c as u32, (16 + small(v, 8)) | small(v >> 4, 3) << 24 | (v >> 8 & 1) << 32)],
                    8 => vec![(0x47 + c as u32, v & 0x7_FFFF)],
                    9 => vec![(0x42 + c as u32, v & 0xFF | (v >> 8 & 0xFF) << 32)],
                    10 => {
                        let psm = textures[small(v, textures.len() as u64) as usize] as u64;
                        // TBP, TBW, PSM, TW/TH 8-128, TCC, TFX, CBP, CPSM, CSM, CSA, CLD
                        let tex0 = (small(v >> 4, 64) * 32) | (1 + small(v >> 10, 2)) << 14 | psm << 20 | (3 + small(v >> 12, 5)) << 26
                            | (3 + small(v >> 15, 5)) << 30 | (v >> 18 & 7) << 34 | (small(v >> 21, 16) * 32) << 37
                            | [0u64, 2, 10][small(v >> 25, 3) as usize] << 51 | (v >> 27 & 1) << 55 | (v >> 28 & 31) << 56 | small(v >> 33, 6) << 61;
                        vec![(0x06 + c as u32, tex0), (0x08 + c as u32, clamp(next())), (0x14 + c as u32, next() & 0x3F)]
                    }
                    _ => vec![(0x40 + c as u32, small(v, 64) | (64 + small(v >> 8, 64)) << 16 | small(v >> 16, 64) << 32 | (64 + small(v >> 24, 64)) << 48)],
                }
            }
            // the shared ones: TEXA, FOGCOL, DIMX, DTHE, COLCLAMP, PABE, FBA, TEXCLUT, SCANMSK
            12 => {
                let v = next();
                vec![(0x3B, v & 0xFF_0000_80FF), (0x3D, v >> 8 & 0xFF_FFFF), (0x44, next()), (0x45, v >> 40 & 1), (0x46, v >> 41 & 1),
                    (0x49, v >> 42 & 1), (0x4A + (v >> 43 & 1) as u32, v >> 44 & 1), (0x1C, v >> 45 & 0x3_FFFF), (0x22, small(v >> 50, 4))]
            }
            // a transfer into memory, in some format, with its data
            13 | 14 => {
                let v = next();
                let psm = [PSMCT32, PSMCT24, PSMCT16, PSMT8, PSMT4][small(v, 5) as usize] as u64;
                let (tw, th) = (1 + small(v >> 4, 24), 1 + small(v >> 9, 24));
                let mut w = vec![(0x50, (small(v >> 14, 64) * 32) << 32 | (1 + small(v >> 20, 2)) << 48 | psm << 56),
                    (0x51, small(v >> 22, 64) << 32 | small(v >> 28, 64) << 48), (0x52, tw | th << 32), (0x53, 0)];
                // the data through HWREG, through IMAGE (IMAGE_QW below), or both by turns, and
                // now and then TRXPOS changing part way through
                let how = small(v >> 34, 3);
                for _ in 0..(tw * th * mem::bits(psm as u32) as u64).div_ceil(64) {
                    if how == 0 || (how == 2 && next() & 1 != 0) { w.push((0x54, next())); } else { w.push((IMAGE_QW, next())); }
                    if next() % 97 == 0 { w.push((0x51, small(next(), 64) << 32 | small(next(), 64) << 48)); }
                }
                w
            }
            // a copy inside memory
            _ => {
                let v = next();
                let psm = [PSMCT32, PSMCT16, PSMT8][small(v, 3) as usize] as u64;
                vec![(0x50, small(v >> 4, 64) * 32 | 1 << 16 | psm << 24 | (small(v >> 10, 64) * 32) << 32 | 1 << 48 | psm << 56),
                    (0x51, small(v >> 16, 32) | small(v >> 21, 32) << 16 | small(v >> 26, 32) << 32 | small(v >> 31, 32) << 48),
                    (0x52, (1 + small(v >> 36, 32)) | (1 + small(v >> 41, 32)) << 32), (0x53, 2)]
            }
        };
        for (addr, v) in w {
            if addr == IMAGE_QW {
                let q = v as u128 | (v.rotate_left(17) as u128) << 64;
                threaded.image_data(q, 128);
                straight.image_data(q, 128);
            } else {
                threaded.write(addr, v);
                straight.write(addr, v);
            }
        }
        // look now and then (each look waits for the drawing thread)
        if n % 1_777 == 0 { same(&threaded, &straight, &format!("after write {n}")); }
    }
    assert!(drawn > 5_000 && threaded.raster().pixels > 100_000, "the run drew plenty");
    same(&threaded, &straight, "at the end");
    assert_eq!(threaded.prims, straight.prims);
}

#[test]
fn a_panic_on_the_drawing_thread_shows_up_where_the_gs_is_used_with_what_it_said() {
    for threaded in [false, true] {
        let mut g = Gs::with_thread(threaded);
        // (without the thread the drawing, and so the panic, happens straight away)
        let p = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| { g.test_panic_drawing("a test bug in the drawing"); let _ = g.raster().pixels; }))
            .expect_err("the panic reaches the GS's user");
        let said = crate::rescue::panic_message(&*p);
        assert!(said.contains("a test bug in the drawing"), "threaded {threaded}: {said}");
        if threaded {
            assert!(said.starts_with("the GS drawing thread stopped: "), "{said}");
            // and it keeps saying so (the thread doesn't hang or come back)
            let again = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| { let _ = g.raster().pixels; })).expect_err("still stopped");
            assert_eq!(crate::rescue::panic_message(&*again), said);
        }
    }
}

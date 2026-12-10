//! Drawing: turning a primitive into pixels, and each pixel through the GS's pipeline (GS
//! User's Manual chapter 3): scissoring, texture mapping (with the CLUT and TEXA), the texture
//! function (TFX), fog, the alpha test, the destination alpha test, the depth test, alpha
//! blending, dithering, and the masked write to the frame and Z buffers.
//!
//! Coverage follows the usual rule for the GS: a pixel is drawn when the point at its integer
//! coordinates is inside the primitive, with points on a top or left edge inside and points on
//! a bottom or right edge outside (so triangles sharing an edge never draw a pixel twice).
//! Sprites cover the pixels from their first corner up to, but not including, the second.
//!
//! Not yet: mipmapping (every texture is read at level 0, with the magnification filter) and
//! antialiasing (AA1).

use super::mem::{self, *};
use super::raster::Raster;
use super::{Gs, Vertex};

/// A 16-bit colour (5:5:5:1) as RGBA8 (alpha 0x80 if its top bit is set).
pub fn from16(p: u32) -> u32 {
    ((p & 0x1F) << 3) | ((p >> 5 & 0x1F) << 11) | ((p >> 10 & 0x1F) << 19) | if p & 0x8000 != 0 { 0x8000_0000 } else { 0 }
}

fn to16(c: u32) -> u32 {
    ((c >> 3) & 0x1F) | ((c >> 11 & 0x1F) << 5) | ((c >> 19 & 0x1F) << 10) | ((c >> 31) << 15)
}

#[derive(Clone, PartialEq)]
struct Tex {
    tbp: u32,
    tbw: u32,
    psm: u32,
    tw: i32,
    th: i32,
    tcc: bool,
    tfx: u32,
    cpsm: u32,
    csa: usize,
    wms: u32,
    wmt: u32,
    minu: i32,
    maxu: i32,
    minv: i32,
    maxv: i32,
    bilinear: bool,
    ta0: u32,
    ta1: u32,
    aem: bool,
}

/// Everything about the current drawing settings a pixel needs.
#[derive(Clone, PartialEq)]
pub(super) struct State {
    fbp: u32,
    fbw: u32,
    fpsm: u32,
    fbmsk: u32,
    zbp: u32,
    zpsm: u32,
    zmsk: bool,
    scissor: [i32; 4],
    // TEST
    ate: bool,
    atst: u32,
    aref: u32,
    afail: u32,
    date: bool,
    datm: bool,
    zte: bool,
    ztst: u32,
    // ALPHA
    abe: bool,
    blend: [u32; 4],
    fix: u32,
    pabe: bool,
    fba: bool,
    colclamp: bool,
    dither: Option<[[i32; 4]; 4]>,
    iip: bool,
    fge: bool,
    fogcol: [u32; 3],
    scanmsk: u32,
    tex: Option<Tex>,
    fst: bool,
}

impl State {
    pub(super) fn new(gs: &Gs) -> State {
        let a = gs.attrs();
        let c = (a >> 9 & 1) as usize;
        let r = &gs.regs;
        let frame = r[0x4C + c];
        let zbuf = r[0x4E + c];
        let test = r[0x47 + c];
        let alpha = r[0x42 + c];
        let sc = r[0x40 + c];
        let fpsm = (frame >> 24 & 0x3F) as u32;
        let tme = a >> 4 & 1 != 0;
        let tex = tme.then(|| {
            let t = r[0x06 + c];
            let cl = r[0x08 + c];
            let texa = r[0x3B];
            Tex {
                tbp: (t & 0x3FFF) as u32,
                tbw: (t >> 14 & 0x3F) as u32,
                psm: (t >> 20 & 0x3F) as u32,
                tw: 1 << (t >> 26 & 0xF).min(10),
                th: 1 << (t >> 30 & 0xF).min(10),
                tcc: t >> 34 & 1 != 0,
                tfx: (t >> 35 & 3) as u32,
                cpsm: (t >> 51 & 0xF) as u32,
                csa: (t >> 56 & 0x1F) as usize,
                wms: (cl & 3) as u32,
                wmt: (cl >> 2 & 3) as u32,
                minu: (cl >> 4 & 0x3FF) as i32,
                maxu: (cl >> 14 & 0x3FF) as i32,
                minv: (cl >> 24 & 0x3FF) as i32,
                maxv: (cl >> 34 & 0x3FF) as i32,
                bilinear: r[0x14 + c] >> 5 & 1 != 0,
                ta0: (texa & 0xFF) as u32,
                ta1: (texa >> 32 & 0xFF) as u32,
                aem: texa >> 15 & 1 != 0,
            }
        });
        let dimx = r[0x44];
        let dither = (r[0x45] & 1 != 0 && matches!(fpsm, PSMCT16 | PSMCT16S)).then(|| {
            let mut m = [[0; 4]; 4];
            for (y, row) in m.iter_mut().enumerate() {
                for (x, e) in row.iter_mut().enumerate() {
                    let v = (dimx >> (y * 16 + x * 4) & 7) as i32;
                    *e = if v & 4 != 0 { v - 8 } else { v };
                }
            }
            m
        });
        State {
            fbp: (frame & 0x1FF) as u32 * 32,
            fbw: (frame >> 16 & 0x3F) as u32,
            fpsm,
            fbmsk: (frame >> 32) as u32,
            zbp: (zbuf & 0x1FF) as u32 * 32,
            zpsm: (zbuf >> 24 & 0xF) as u32 | 0x30,
            zmsk: zbuf >> 32 & 1 != 0,
            scissor: [(sc & 0x7FF) as i32, (sc >> 16 & 0x7FF) as i32, (sc >> 32 & 0x7FF) as i32, (sc >> 48 & 0x7FF) as i32],
            ate: test & 1 != 0,
            atst: (test >> 1 & 7) as u32,
            aref: (test >> 4 & 0xFF) as u32,
            afail: (test >> 12 & 3) as u32,
            date: test >> 14 & 1 != 0,
            datm: test >> 15 & 1 != 0,
            zte: test >> 16 & 1 != 0,
            ztst: (test >> 17 & 3) as u32,
            abe: a >> 6 & 1 != 0,
            blend: [(alpha & 3) as u32, (alpha >> 2 & 3) as u32, (alpha >> 4 & 3) as u32, (alpha >> 6 & 3) as u32],
            fix: (alpha >> 32 & 0xFF) as u32,
            pabe: r[0x49] & 1 != 0,
            fba: r[0x4A + c] & 1 != 0,
            colclamp: r[0x46] & 1 != 0,
            dither,
            iip: a >> 3 & 1 != 0,
            fge: a >> 5 & 1 != 0,
            fogcol: [(r[0x3D] & 0xFF) as u32, (r[0x3D] >> 8 & 0xFF) as u32, (r[0x3D] >> 16 & 0xFF) as u32],
            scanmsk: (r[0x22] & 3) as u32,
            tex,
            fst: a >> 8 & 1 != 0,
        }
    }
}

/// What gets interpolated across a primitive.
#[derive(Clone, Copy, Default)]
struct Attr {
    r: f32,
    g: f32,
    b: f32,
    a: f32,
    /// texture coordinates: S, T, Q (or U, V in texels, Q = 1)
    s: f32,
    t: f32,
    q: f32,
    fog: f32,
    z: f64,
}

fn attr(v: &Vertex, fst: bool) -> Attr {
    let (s, t, q) = if fst { (v.u as f32 / 16.0, v.v as f32 / 16.0, 1.0) } else { (v.s, v.t, v.q) };
    Attr {
        r: v.rgba[0] as f32, g: v.rgba[1] as f32, b: v.rgba[2] as f32, a: v.rgba[3] as f32,
        s, t, q, fog: v.fog as f32, z: v.z as f64,
    }
}

/// The attributes at barycentric weights `l1`, `l2` (of `b` and `c`; `a` gets the rest), as
/// a start value plus steps: like the GS's own interpolation (a start value and a gradient),
/// an attribute that's the same at all three corners comes out exactly that everywhere. (A
/// weighted sum doesn't: GTA III's HUD at Z = 0xFFFF came out a hair under in places, and
/// failed its own GEQUAL depth test against the shadow drawn under it.)
fn mix3(a: &Attr, b: &Attr, c: &Attr, l1: f64, l2: f64) -> Attr {
    let (m1, m2) = (l1 as f32, l2 as f32);
    let f = |x: f32, y: f32, z: f32| x + (y - x) * m1 + (z - x) * m2;
    Attr {
        r: f(a.r, b.r, c.r), g: f(a.g, b.g, c.g), b: f(a.b, b.b, c.b), a: f(a.a, b.a, c.a),
        s: f(a.s, b.s, c.s), t: f(a.t, b.t, c.t), q: f(a.q, b.q, c.q), fog: f(a.fog, b.fog, c.fog),
        z: a.z + (b.z - a.z) * l1 + (c.z - a.z) * l2,
    }
}

fn mix2(a: &Attr, b: &Attr, t: f32) -> Attr {
    mix3(a, b, b, t as f64, 0.0)
}

/// Draw a primitive (PRIM 0-6) from its vertices (the last one is the one that kicked it),
/// with the drawing settings `st`.
pub(super) fn primitive(gs: &mut Raster, st: &State, prim: u32, v: &[Vertex]) {
    match prim {
        0 => point(gs, st, &v[0]),
        1 | 2 => line(gs, st, &v[0], &v[1]),
        3..=5 => triangle(gs, st, &v[0], &v[1], &v[2]),
        _ => sprite(gs, st, &v[0], &v[1]),
    }
}

fn point(gs: &mut Raster, st: &State, v: &Vertex) {
    let a = attr(v, st.fst);
    shade(gs, st, (v.x + 8) >> 4, (v.y + 8) >> 4, &a);
}

fn line(gs: &mut Raster, st: &State, v0: &Vertex, v1: &Vertex) {
    let (a0, a1) = (attr(v0, st.fst), attr(v1, st.fst));
    let flat = attr(v1, st.fst);
    let (x0, y0, x1, y1) = (v0.x as f32 / 16.0, v0.y as f32 / 16.0, v1.x as f32 / 16.0, v1.y as f32 / 16.0);
    let steps = (x1 - x0).abs().max((y1 - y0).abs()).round() as i32;
    for i in 0..steps.max(1) {
        let t = if steps == 0 { 0.0 } else { i as f32 / steps as f32 };
        let mut a = mix2(&a0, &a1, t);
        if !st.iip { a.r = flat.r; a.g = flat.g; a.b = flat.b; a.a = flat.a; }
        shade(gs, st, (x0 + (x1 - x0) * t).round() as i32, (y0 + (y1 - y0) * t).round() as i32, &a);
    }
}

fn triangle(gs: &mut Raster, st: &State, v0: &Vertex, v1: &Vertex, v2: &Vertex) {
    let flat = attr(v2, st.fst);
    let (mut p0, mut p1, p2) = (v0, v1, v2);
    let edge = |a: &Vertex, b: &Vertex, x: i64, y: i64| (b.x - a.x) as i64 * (y - a.y as i64) - (b.y - a.y) as i64 * (x - a.x as i64);
    let mut area = edge(p0, p1, p2.x as i64, p2.y as i64);
    if area == 0 { return; }
    if area < 0 {
        std::mem::swap(&mut p0, &mut p1);
        area = -area;
    }
    let (a0, a1, a2) = (attr(p0, st.fst), attr(p1, st.fst), attr(p2, st.fst));
    // an edge a -> b is "top-left" (pixels exactly on it are drawn) when it goes up, or
    // runs flat to the right
    let top_left = |a: &Vertex, b: &Vertex| (b.y < a.y) || (b.y == a.y && b.x > a.x);
    let tl = [top_left(p1, p2), top_left(p2, p0), top_left(p0, p1)];
    let xs = [p0.x, p1.x, p2.x];
    let ys = [p0.y, p1.y, p2.y];
    let x_min = ((*xs.iter().min().unwrap() + 15) >> 4).max(st.scissor[0]);
    let x_max = (*xs.iter().max().unwrap() >> 4).min(st.scissor[1]);
    let y_min = ((*ys.iter().min().unwrap() + 15) >> 4).max(st.scissor[2]);
    let y_max = (*ys.iter().max().unwrap() >> 4).min(st.scissor[3]);
    let inv = 1.0 / area as f64;
    for py in y_min..=y_max {
        let sy = py as i64 * 16;
        for px in x_min..=x_max {
            let sx = px as i64 * 16;
            let w = [edge(p1, p2, sx, sy), edge(p2, p0, sx, sy), edge(p0, p1, sx, sy)];
            if (0..3).any(|i| w[i] < 0 || (w[i] == 0 && !tl[i])) { continue; }
            let mut a = mix3(&a0, &a1, &a2, w[1] as f64 * inv, w[2] as f64 * inv);
            if !st.iip { a.r = flat.r; a.g = flat.g; a.b = flat.b; a.a = flat.a; }
            shade(gs, st, px, py, &a);
        }
    }
}

fn sprite(gs: &mut Raster, st: &State, v0: &Vertex, v1: &Vertex) {
    let (mut a0, mut a1) = (attr(v0, st.fst), attr(v1, st.fst));
    if !st.fst {
        // sprites aren't perspective: S/Q and T/Q at each corner, straight across
        a0 = Attr { s: a0.s / a0.q, t: a0.t / a0.q, q: 1.0, ..a0 };
        a1 = Attr { s: a1.s / a1.q, t: a1.t / a1.q, q: 1.0, ..a1 };
    }
    let (x0, x1) = (v0.x.min(v1.x), v0.x.max(v1.x));
    let (y0, y1) = (v0.y.min(v1.y), v0.y.max(v1.y));
    let px0 = ((x0 + 15) >> 4).max(st.scissor[0]);
    let px1 = ((x1 + 15) >> 4).min(st.scissor[1] + 1);
    let py0 = ((y0 + 15) >> 4).max(st.scissor[2]);
    let py1 = ((y1 + 15) >> 4).min(st.scissor[3] + 1);
    let (w, h) = ((v1.x - v0.x) as f32, (v1.y - v0.y) as f32);
    for py in py0..py1 {
        let ty = if h != 0.0 { (py * 16 - v0.y) as f32 / h } else { 0.0 };
        for px in px0..px1 {
            let tx = if w != 0.0 { (px * 16 - v0.x) as f32 / w } else { 0.0 };
            let a = Attr {
                s: a0.s + (a1.s - a0.s) * tx,
                t: a0.t + (a1.t - a0.t) * ty,
                q: 1.0,
                ..a1
            };
            shade(gs, st, px, py, &a);
        }
    }
}

// ---- one pixel --------------------------------------------------------------------------

/// The 16-bit and 24-bit texel and frame formats' alpha, from TEXA.
fn expand16(p: u32, tex: &Tex) -> [u32; 4] {
    let rgb = from16(p) & 0xFF_FFFF;
    let a = if p & 0x8000 != 0 { tex.ta1 } else if tex.aem && p & 0x7FFF == 0 { 0 } else { tex.ta0 };
    [rgb & 0xFF, rgb >> 8 & 0xFF, rgb >> 16, a]
}

fn texel(gs: &Raster, tex: &Tex, u: i32, v: i32) -> [u32; 4] {
    let wrap = |c: i32, size: i32, mode: u32, min: i32, max: i32| match mode {
        0 => c & (size - 1),
        1 => c.clamp(0, size - 1),
        // REGION_CLAMP. The manual doesn't say what happens with MIN above MAX; GS2's choice:
        // the coordinate is held to MIN first and then to MAX, so MAX wins
        2 => c.max(min).min(max),
        _ => (c & min) | max,
    };
    let u = wrap(u, tex.tw, tex.wms, tex.minu, tex.maxu) as u32;
    let v = wrap(v, tex.th, tex.wmt, tex.minv, tex.maxv) as u32;
    let p = mem::read(&gs.vram, tex.psm, tex.tbp, tex.tbw, u, v);
    let rgba32 = |c: u32| [c & 0xFF, c >> 8 & 0xFF, c >> 16 & 0xFF, c >> 24];
    match tex.psm {
        PSMCT32 | PSMZ32 => rgba32(p),
        PSMCT24 | PSMZ24 => {
            let a = if tex.aem && p & 0xFF_FFFF == 0 { 0 } else { tex.ta0 };
            [p & 0xFF, p >> 8 & 0xFF, p >> 16 & 0xFF, a]
        }
        PSMCT16 | PSMCT16S | PSMZ16 | PSMZ16S => expand16(p, tex),
        // indexed: through the CLUT
        _ => {
            let eight = matches!(tex.psm, PSMT8 | PSMT8H);
            if tex.cpsm == 0 {
                let i = if eight { p as usize } else { (tex.csa & 15) * 16 + p as usize };
                rgba32(gs.clut[i] as u32 | (gs.clut[i + 256] as u32) << 16)
            } else {
                let i = if eight { p as usize } else { tex.csa * 16 + p as usize };
                expand16(gs.clut[i & 511] as u32, tex)
            }
        }
    }
}

fn sample(gs: &Raster, tex: &Tex, s: f32, t: f32, q: f32, fst: bool) -> [u32; 4] {
    let (u, v) = if fst { (s, t) } else { (s / q * tex.tw as f32, t / q * tex.th as f32) };
    if !tex.bilinear {
        return texel(gs, tex, u.floor() as i32, v.floor() as i32);
    }
    let (u, v) = (u - 0.5, v - 0.5);
    let (u0, v0) = (u.floor(), v.floor());
    let (fu, fv) = (u - u0, v - v0);
    let (u0, v0) = (u0 as i32, v0 as i32);
    let c = [texel(gs, tex, u0, v0), texel(gs, tex, u0 + 1, v0), texel(gs, tex, u0, v0 + 1), texel(gs, tex, u0 + 1, v0 + 1)];
    let mut out = [0; 4];
    for i in 0..4 {
        let top = c[0][i] as f32 * (1.0 - fu) + c[1][i] as f32 * fu;
        let bottom = c[2][i] as f32 * (1.0 - fu) + c[3][i] as f32 * fu;
        out[i] = (top * (1.0 - fv) + bottom * fv) as u32;
    }
    out
}

/// One pixel through the whole pipeline.
fn shade(gs: &mut Raster, st: &State, x: i32, y: i32, a: &Attr) {
    if x < st.scissor[0] || x > st.scissor[1] || y < st.scissor[2] || y > st.scissor[3] { return; }
    if st.scanmsk >= 2 && (y & 1) as u32 == st.scanmsk - 2 { return; }
    let (x, y) = (x as u32, y as u32);
    let vc = [a.r.clamp(0.0, 255.0) as u32, a.g.clamp(0.0, 255.0) as u32, a.b.clamp(0.0, 255.0) as u32, a.a.clamp(0.0, 255.0) as u32];
    // texture, through TFX
    let mut c = match &st.tex {
        None => vc,
        Some(tex) => {
            let t = sample(gs, tex, a.s, a.t, a.q, st.fst);
            let m = |i: usize| ((t[i] * vc[i]) >> 7).min(255);
            match tex.tfx {
                // modulate
                0 => [m(0), m(1), m(2), if tex.tcc { m(3) } else { vc[3] }],
                // decal
                1 => [t[0], t[1], t[2], if tex.tcc { t[3] } else { vc[3] }],
                // highlight, highlight 2
                n => {
                    let h = |i: usize| (m(i) + vc[3]).min(255);
                    let alpha = if !tex.tcc { vc[3] } else if n == 2 { (t[3] + vc[3]).min(255) } else { t[3] };
                    [h(0), h(1), h(2), alpha]
                }
            }
        }
    };
    if st.fge {
        let f = a.fog.clamp(0.0, 255.0) as u32;
        for i in 0..3 { c[i] = (f * c[i] + (255 - f) * st.fogcol[i]) >> 8; }
    }

    // alpha test
    let (mut write_fb, mut write_z, mut write_alpha) = (true, !st.zmsk, true);
    if st.ate {
        let pass = match st.atst {
            0 => false,
            1 => true,
            2 => c[3] < st.aref,
            3 => c[3] <= st.aref,
            4 => c[3] == st.aref,
            5 => c[3] >= st.aref,
            6 => c[3] > st.aref,
            _ => c[3] != st.aref,
        };
        if !pass {
            match st.afail {
                0 => return,
                1 => write_z = false,
                2 => write_fb = false,
                _ => { write_z = false; write_alpha = false; }
            }
        }
    }

    let (fbp, fbw, fpsm) = (st.fbp, st.fbw, st.fpsm);
    let sixteen = matches!(fpsm, PSMCT16 | PSMCT16S);
    let dest_raw = mem::read(&gs.vram, fpsm, fbp, fbw, x, y);
    let dest = if sixteen { from16(dest_raw) } else if fpsm == PSMCT24 { dest_raw | 0x8000_0000 } else { dest_raw };

    // destination alpha test: the top bit of the alpha already there
    if st.date && ((dest >> 31) != 0) != st.datm { return; }

    // depth test
    let zmax = match st.zpsm { PSMZ32 => u32::MAX as f64, PSMZ24 => 0xFF_FFFF as f64, _ => 0xFFFF as f64 };
    let z = a.z.clamp(0.0, zmax) as u32;
    if st.zte {
        let old = mem::read(&gs.vram, st.zpsm, st.zbp, fbw, x, y);
        let pass = match st.ztst { 0 => false, 1 => true, 2 => z >= old, _ => z > old };
        if !pass { return; }
    }

    // alpha blending: ((A - B) * C >> 7) + D
    if st.abe && !(st.pabe && c[3] < 0x80) {
        let cd = [dest & 0xFF, dest >> 8 & 0xFF, dest >> 16 & 0xFF];
        let ad = dest >> 24;
        let cs = c;
        let pick = |sel: u32, i: usize| match sel { 0 => cs[i] as i32, 1 => cd[i] as i32, _ => 0 };
        let cc = match st.blend[2] { 0 => cs[3], 1 => ad, _ => st.fix } as i32;
        for i in 0..3 {
            let v = ((pick(st.blend[0], i) - pick(st.blend[1], i)) * cc >> 7) + pick(st.blend[3], i);
            c[i] = if st.colclamp { v.clamp(0, 255) as u32 } else { (v & 0xFF) as u32 };
        }
    }
    if let Some(d) = &st.dither {
        let o = d[(y & 3) as usize][(x & 3) as usize];
        for ch in c.iter_mut().take(3) { *ch = (*ch as i32 + o).clamp(0, 255) as u32; }
    }
    if st.fba { c[3] |= 0x80; }

    if write_fb {
        let mut color = c[0] | c[1] << 8 | c[2] << 16 | c[3] << 24;
        let mut mask = st.fbmsk;
        if !write_alpha { mask |= 0xFF00_0000; }
        let value = if sixteen {
            color = to16(color);
            let m16 = to16(mask) | if mask >> 31 != 0 { 0x8000 } else { 0 };
            (dest_raw & m16) | (color & !m16)
        } else {
            (dest_raw & mask) | (color & !mask)
        };
        mem::write(&mut gs.vram, fpsm, fbp, fbw, x, y, value);
    }
    if write_z && st.zte {
        mem::write(&mut gs.vram, st.zpsm, st.zbp, fbw, x, y, z);
    }
    gs.pixels += 1;
}

/* The inputs the EFU sweep feeds to each EFU instruction (see points.h).
 *
 * Each instruction gets EFU_POINTS inputs, in this order:
 *   1. edge cases: 0, -0, the biggest and smallest numbers, denormals (the VU reads them as 0),
 *      exponent 255 (a normal big number on the VU, not infinity/NaN), 1, -1, pi/2, pi, ...
 *      (this includes all 16 inputs of ps2autotests' vu/lower/efu, so the two can be checked
 *      against each other)
 *   2. every exponent 0-255 with mantissa 0 (the powers of two), and every exponent with
 *      mantissa all ones (odd exponents negative)
 *   3. sweep A and 4. sweep B: 1024 points each, packed close together where the function is
 *      tricky (see sweep() below). Most of them walk the top 10 mantissa bits one step at a
 *      time with random low bits, which is what's needed to find a lookup table plus a fix-up.
 *   5. random inputs inside the instruction's useful range
 *   6. random bit patterns (anything at all)
 *
 * (c) fROM0, Samuel Arther 2026
 */
#include "points.h"

const struct efu_op efu_ops[EFU_NOPS] = {
    {0x70, "ESADD", EFU_XYZ},
    {0x71, "ERSADD", EFU_XYZ},
    {0x72, "ELENG", EFU_XYZ},
    {0x73, "ERLENG", EFU_XYZ},
    {0x74, "EATANxy", EFU_XY},
    {0x75, "EATANxz", EFU_XZ},
    {0x76, "ESUM", EFU_XYZW},
    {0x78, "ESQRT", EFU_SCALAR},
    {0x79, "ERSQRT", EFU_SCALAR},
    {0x7A, "ERCPR", EFU_SCALAR},
    {0x7C, "ESIN", EFU_SCALAR},
    {0x7D, "EATAN", EFU_SCALAR},
    {0x7E, "EEXP", EFU_SCALAR},
};

#define ONE 0x3F800000u

/* sign, exponent, mantissa -> float bits */
static efu_u32 mk(efu_u32 s, efu_u32 e, efu_u32 m) {
    return (s & 1) << 31 | (e & 0xFF) << 23 | (m & 0x7FFFFF);
}

/* n * 2^-shift as float bits, exactly (n must be below 2^24) */
static efu_u32 scaled(efu_u32 n, int shift) {
    int top = 23;
    if (n == 0) return 0;
    while (!(n >> top)) top--;
    return mk(0, (efu_u32)(127 + top - shift), n << (23 - top));
}

/* a small xorshift random number maker: the same numbers on every machine */
static efu_u32 rng_state;
static efu_u32 rnd(void) {
    efu_u32 x = rng_state;
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    return rng_state = x;
}
static efu_u32 rnd_below(efu_u32 n) { return rnd() % n; }
static efu_u32 rnd_range(efu_u32 lo, efu_u32 hi) { return lo + rnd_below(hi - lo + 1); }

/* (C doesn't say in which order a function's arguments are worked out, and the PS2's compiler
 * and a PC's pick differently, so every random number is taken in its own statement.) */

/* a random float with an exponent from lo to hi, random sign and mantissa */
static efu_u32 rf(efu_u32 lo, efu_u32 hi) {
    efu_u32 s = rnd();
    efu_u32 e = rnd_range(lo, hi);
    efu_u32 m = rnd();
    return mk(s, e, m);
}

/* the same, but positive */
static efu_u32 pf(efu_u32 lo, efu_u32 hi) {
    efu_u32 e = rnd_range(lo, hi);
    efu_u32 m = rnd();
    return mk(0, e, m);
}

/* The edge cases (input 1 above). The first 16 are ps2autotests' constants, in its order
 * (it puts each in all four lanes and gives the one-lane instructions lane z; for its two
 * vectors, "increasing" (1, 2, 3, 4) and "decreasing" (4, 3, 2, 1), that's 3 and 2). */
static const efu_u32 edges[] = {
    0x00000000, 0x80000000, 0x7FFFFFFF, 0xFFFFFFFF, 0x3FFFFFFF, 0x7F800001, 0x00000001, 0x3F800000,
    0xBF800000, 0x00001337, 0xDEADBEEF, 0x40400000 /* increasing (1,2,3,4): its z */, 0x40000000 /* decreasing (4,3,2,1): its z */,
    0x3FC90FDB, 0x40490FDB, 0x4096CBE4,
    0x007FFFFF, 0x80000001, 0x807FFFFF,             /* denormals */
    0x00800000, 0x00800001, 0x80800000, 0x00FFFFFF, /* the smallest normal numbers */
    0x7F800000, 0xFF800000, 0x7FC00000, 0xFFC00000, 0x7F7FFFFF, 0xFF7FFFFF, 0x7F000000,
    0x3F7FFFFF, 0x3F800001, 0x3FFFFFFF, 0x40000000, 0x3F000000, 0x3E800000,
    0x3F490FDB, 0x3F490FDA, 0x3F3504F3, 0x3FB504F3, 0x3FC90FDA, 0x3FC90FDC, 0xBFC90FDB,
    0x42B17218, 0x42B17217, 0x42AEAC50, 0xC2AEAC50, 0x41200000, 0x3DCCCCCD, 0x3A83126F,
    0x01000000, 0x1F800000, 0x5F800000, 0x5F7FFFFF, 0x1F7FFFFF, 0x5EFFFFFF, 0x20000000,
    0x33800000, 0x34000000, 0x38D1B717, 0x4B000000, 0x4B7FFFFF, 0xCB000000,
};
#define NEDGES (int)(sizeof edges / sizeof edges[0])

/* Which lanes an instruction reads (x = 0 ... w = 3); the others are left 0. */
static int lane_used(enum efu_kind k, int lane) {
    switch (k) {
    case EFU_SCALAR: return lane == 0;
    case EFU_XY: return lane <= 1;
    case EFU_XZ: return lane == 0 || lane == 2;
    case EFU_XYZ: return lane <= 2;
    default: return 1;
    }
}

static void set(efu_u32 p[4], efu_u32 x, efu_u32 y, efu_u32 z, efu_u32 w) {
    p[0] = x; p[1] = y; p[2] = z; p[3] = w;
}

/* One value v put where it matters most for this kind of instruction:
 * scalar x = v; EATANxy y/x = v; EATANxz z/x = v; the vector-length ones (v, 0, 0);
 * ESUM v + 1. */
static void place(enum efu_kind k, efu_u32 v, efu_u32 p[4]) {
    switch (k) {
    case EFU_XY: set(p, ONE, v, 0, 0); break;
    case EFU_XZ: set(p, ONE, 0, v, 0); break;
    case EFU_XYZW: set(p, v, ONE, 0, 0); break;
    default: set(p, v, 0, 0, 0); break;
    }
}

/* a float with random low 13 mantissa bits and the top 10 set to k (0-1023) */
static efu_u32 top10(efu_u32 s, efu_u32 e, efu_u32 k) {
    return mk(s, e, k << 13 | rnd_below(1 << 13));
}

/* a random positive float below x (x at least 2^-20) */
static efu_u32 below(efu_u32 x) {
    efu_u32 ex = (x >> 23) & 0xFF;
    efu_u32 y = pf(ex - 20, ex);
    if (y >= x) y = mk(0, ex - 1, rnd());
    return y;
}

/* Sweeps A (which = 0) and B (which = 1): point k (0-1023). */
static void sweep(efu_u32 code, int which, efu_u32 k, efu_u32 p[4]) {
    switch (code) {
    case 0x78: case 0x79: /* ESQRT, ERSQRT: [1, 2) then [2, 4) (the exponent's last bit changes the answer) */
        set(p, top10(0, which ? 128 : 127, k), 0, 0, 0);
        break;
    case 0x7A: /* ERCPR: [1, 2), then the same mantissas with random exponents */
        set(p, top10(0, which ? rnd_range(1, 253) : 127, k), 0, 0, 0);
        break;
    case 0x7C: /* ESIN: [0, pi/2) in even steps, then [1, pi/2) packed 4x closer */
        if (!which) {
            /* pi/2 * 2^22 = 6588397.3; 1024 steps of 6434 */
            set(p, scaled(k * 6434 + rnd_below(6434), 22), 0, 0, 0);
        } else {
            /* mantissa of pi/2 is 0x490FDB; 1024 steps of 4675 */
            set(p, mk(0, 127, k * 4675 + rnd_below(4675)), 0, 0, 0);
        }
        break;
    case 0x7D: case 0x7E: /* EATAN, EEXP: [0, 1) in even steps, then [1, 2) */
        if (!which) set(p, scaled(k << 13 | rnd_below(1 << 13), 23), 0, 0, 0);
        else set(p, top10(0, 127, k), 0, 0, 0);
        break;
    case 0x74: case 0x75: { /* EATANxy / EATANxz: x = 1, the other in [0, 1); then x in [1, 2), the other below it */
        efu_u32 x = which ? top10(0, 127, k) : ONE;
        efu_u32 other = which ? below(x) : scaled(k << 13 | rnd_below(1 << 13), 23);
        if (code == 0x74) set(p, x, other, 0, 0);
        else set(p, x, 0, other, 0);
        break;
    }
    case 0x76: /* ESUM: one lane walks [1, 2), the rest random size and sign; then near-cancelling sums */
        if (!which) {
            efu_u32 s = rnd() & 1;
            efu_u32 a = top10(s, 127, k);
            efu_u32 b = rf(115, 135);
            efu_u32 c = rf(115, 135);
            efu_u32 d = rf(115, 135);
            set(p, a, b, c, d);
        } else {
            efu_u32 e = rnd_range(100, 150);
            efu_u32 a = top10(0, e, k);
            efu_u32 b = (a ^ rnd_below(1 << 8)) | 0x80000000; /* -a, give or take a few low bits */
            efu_u32 c = rf(e - 30, e - 1);
            efu_u32 d = rf(e - 30, e - 1);
            set(p, a, b, c, d);
            /* shuffle which lanes hold the big pair, in case the adder's order matters */
            if (k & 1) { efu_u32 t = p[1]; p[1] = p[2]; p[2] = t; }
            if (k & 2) { efu_u32 t = p[0]; p[0] = p[3]; p[3] = t; }
        }
        break;
    default: /* ESADD ERSADD ELENG ERLENG: (m, 0, 0) with m walking [1, 2); then three lanes near 1 */
        if (!which) set(p, top10(0, 127, k), 0, 0, 0);
        else {
            efu_u32 s = rnd() & 1;
            efu_u32 a = top10(s, 127, k);
            efu_u32 b = rf(115, 127);
            efu_u32 c = rf(115, 127);
            set(p, a, b, c, 0);
        }
        break;
    }
}

/* Random inputs inside the instruction's useful range. */
static void in_range(efu_u32 code, efu_u32 p[4]) {
    switch (code) {
    case 0x78: case 0x79: case 0x7A: /* any positive normal number */
        set(p, pf(1, 254), 0, 0, 0);
        break;
    case 0x7C: /* [-pi/2, pi/2] */
        {
            efu_u32 n = rnd_below(6588398);
            efu_u32 s = rnd() & 0x80000000;
            set(p, scaled(n, 22) | s, 0, 0, 0);
        }
        break;
    case 0x7D: /* positive, 2^-27 to 2^33 */
        set(p, pf(100, 160), 0, 0, 0);
        break;
    case 0x7E: /* positive, up to 2^7 (e^-x is tiny there) */
        set(p, pf(100, 133), 0, 0, 0);
        break;
    case 0x74: case 0x75: { /* both positive, the other one below x */
        efu_u32 x = pf(100, 150);
        if (code == 0x74) set(p, x, below(x), 0, 0);
        else set(p, x, 0, below(x), 0);
        break;
    }
    case 0x76: /* any sign, 2^-27 to 2^27 */
        {
            efu_u32 a = rf(100, 154);
            efu_u32 b = rf(100, 154);
            efu_u32 c = rf(100, 154);
            efu_u32 d = rf(100, 154);
            set(p, a, b, c, d);
        }
        break;
    default: /* any sign, squares from 2^-126 to 2^126 */
        {
            efu_u32 a = rf(64, 190);
            efu_u32 b = rf(64, 190);
            efu_u32 c = rf(64, 190);
            set(p, a, b, c, 0);
        }
        break;
    }
}

int efu_make_points(int op, efu_u32 out[][4]) {
    const struct efu_op *o = &efu_ops[op];
    int n = 0, i, lane;
    efu_u32 k, e;

    rng_state = 0x9E3779B9u ^ (o->code * 0x85EBCA6Bu);
    if (!rng_state) rng_state = 1;

    /* 1. edge cases (vector ones three ways: in every lane, placed, and in the last lane with 1s elsewhere) */
    for (i = 0; i < NEDGES; i++) {
        efu_u32 v = edges[i];
        if (o->kind == EFU_SCALAR) {
            set(out[n++], v, 0, 0, 0);
            continue;
        }
        if (i == 11) set(out[n++], ONE, 0x40000000, 0x40400000, 0x40800000);      /* increasing */
        else if (i == 12) set(out[n++], 0x40800000, 0x40400000, 0x40000000, ONE); /* decreasing */
        else set(out[n++], v, v, v, v);
        place(o->kind, v, out[n++]);
        if (o->kind == EFU_XYZW) set(out[n++], ONE, ONE, ONE, v);
        else if (o->kind == EFU_XYZ) set(out[n++], ONE, ONE, v, 0);
        else set(out[n++], v, ONE, ONE, 0); /* EATANxy/xz: v in x, 1 in the other */
    }

    /* 2. every exponent: mantissa 0, then mantissa all ones (odd exponents negative) */
    for (e = 0; e < 256; e++) place(o->kind, mk(0, e, 0), out[n++]);
    for (e = 0; e < 256; e++) place(o->kind, mk(e & 1, e, 0x7FFFFF), out[n++]);

    /* 3, 4. the two sweeps */
    for (k = 0; k < 1024; k++) sweep(o->code, 0, k, out[n++]);
    for (k = 0; k < 1024; k++) sweep(o->code, 1, k, out[n++]);

    /* 5. random in range: half of what's left */
    {
        int left = EFU_POINTS - n;
        for (i = 0; i < left / 2; i++) in_range(o->code, out[n++]);
    }

    /* 6. random bit patterns for the rest */
    while (n < EFU_POINTS) {
        efu_u32 a = rnd();
        efu_u32 b = rnd();
        efu_u32 c = rnd();
        efu_u32 d = rnd();
        set(out[n++], a, b, c, d);
    }

    /* lanes the instruction doesn't read are 0 */
    for (i = 0; i < n; i++)
        for (lane = 0; lane < 4; lane++)
            if (!lane_used(o->kind, lane)) out[i][lane] = 0;
    return n;
}

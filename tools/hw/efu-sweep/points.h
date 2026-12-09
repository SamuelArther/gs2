/* The inputs the EFU sweep feeds to each EFU instruction.
 *
 * Plain C with no PS2 headers, so the same file builds on a PC too (`make host-check`), which
 * prints how many points of each kind there are and a checksum of the whole list. The list is
 * made with whole-number maths only (no float maths), so it comes out bit-for-bit the same on
 * the PS2 and on a PC.
 *
 * (c) fROM0, Samuel Arther 2026
 */
#ifndef EFU_POINTS_H
#define EFU_POINTS_H

/* 32 bits on the PS2 and on a PC (the PS2 compiler's uint32_t is a long, which C counts as a different type) */
typedef unsigned int efu_u32;

/* How many inputs each instruction gets. */
#define EFU_POINTS 4096
/* How many EFU instructions there are. */
#define EFU_NOPS 13

/* Which lanes of the input register an instruction reads. */
enum efu_kind {
    EFU_SCALAR, /* one lane (fsf): ESQRT ERSQRT ERCPR ESIN EATAN EEXP. The sweep uses x. */
    EFU_XY,     /* EATANxy: x and y */
    EFU_XZ,     /* EATANxz: x and z */
    EFU_XYZ,    /* ESADD ERSADD ELENG ERLENG: x, y and z */
    EFU_XYZW,   /* ESUM: all four */
};

struct efu_op {
    efu_u32 code;     /* the instruction's number: bits 0-1 and 6-10 of the lower word, as gs2 counts them (0x70-0x7E) */
    const char *name;
    enum efu_kind kind;
};

extern const struct efu_op efu_ops[EFU_NOPS];

/* Fill out[0..EFU_POINTS-1] with op number `op`'s inputs (x, y, z, w as float bits).
 * Lanes the instruction doesn't read are 0. Returns the number of points (EFU_POINTS). */
int efu_make_points(int op, efu_u32 out[][4]);

#endif

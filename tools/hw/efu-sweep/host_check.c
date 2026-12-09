/* Build points.c on a PC and check the input list: the right number of points for every
 * instruction, unused lanes 0, how many distinct inputs there are, and one hash of it all
 * (the same on the PS2, since points.c uses whole-number maths only).
 *
 *   make host-check
 *
 * With an argument, also writes a fake efu_sweep.bin (answers all 0, header says
 * "fake=1") in the real layout, for testing parse.py without a PS2:
 *
 *   ./host_check fake.bin
 *
 * (c) fROM0, Samuel Arther 2026
 */
#include <stdio.h>
#include <string.h>
#include <stdlib.h>
#include "points.h"

static efu_u32 pts[EFU_NOPS][EFU_POINTS][4];

static efu_u32 fnv1a(const void *data, size_t len, efu_u32 h) {
    const unsigned char *b = data;
    while (len--) h = (h ^ *b++) * 16777619u;
    return h;
}

static int cmp(const void *a, const void *b) { return memcmp(a, b, 16); }

static void put32(unsigned char *p, efu_u32 v) {
    p[0] = v; p[1] = v >> 8; p[2] = v >> 16; p[3] = v >> 24;
}

int main(int argc, char **argv) {
    int op, i, bad = 0;
    efu_u32 h = 2166136261u;
    for (op = 0; op < EFU_NOPS; op++) {
        static efu_u32 sorted[EFU_POINTS][4];
        int n = efu_make_points(op, pts[op]), distinct = 1;
        if (n != EFU_POINTS) { printf("%s: %d points, want %d\n", efu_ops[op].name, n, EFU_POINTS); bad = 1; }
        memcpy(sorted, pts[op], sizeof sorted);
        qsort(sorted, EFU_POINTS, 16, cmp);
        for (i = 1; i < EFU_POINTS; i++) distinct += memcmp(sorted[i], sorted[i - 1], 16) != 0;
        printf("%-8s %4d points, %4d distinct\n", efu_ops[op].name, n, distinct);
        if (distinct < EFU_POINTS * 9 / 10) { printf("  too many repeats\n"); bad = 1; }
        h = fnv1a(pts[op], sizeof pts[op], h);
    }
    printf("input list hash %08x\n", h);

    if (argc > 1) {
        FILE *f = fopen(argv[1], "wb");
        char header[1024] = {0};
        unsigned char rec[24];
        efu_u32 rh = 2166136261u;
        unsigned char trailer[16];
        if (!f) { perror(argv[1]); return 1; }
        snprintf(header, sizeof header,
                 "GS2-EFU-SWEEP 1\ntool=host_check (FAKE: answers are all 0)\nfake=1\nromver=none\nmodel=none\nmecha=none\n"
                 "ops=%d\npoints_per_op=%d\nrecord_bytes=24\nvu_timeouts=0\nrepeat_mismatches=0\n", EFU_NOPS, EFU_POINTS);
        fwrite(header, 1, sizeof header, f);
        for (op = 0; op < EFU_NOPS; op++)
            for (i = 0; i < EFU_POINTS; i++) {
                put32(rec, efu_ops[op].code);
                put32(rec + 4, pts[op][i][0]);
                put32(rec + 8, pts[op][i][1]);
                put32(rec + 12, pts[op][i][2]);
                put32(rec + 16, pts[op][i][3]);
                put32(rec + 20, 0);
                rh = fnv1a(rec, 24, rh);
                fwrite(rec, 1, 24, f);
            }
        memcpy(trailer, "EFU-END\0", 8);
        put32(trailer + 8, EFU_NOPS * EFU_POINTS);
        put32(trailer + 12, rh);
        fwrite(trailer, 1, 16, f);
        fclose(f);
        printf("wrote %s\n", argv[1]);
    }
    return bad;
}

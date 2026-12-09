/* EFU sweep: measure a real PS2's VU1 EFU (elementary function unit) for GS2.
 *
 * The EFU's answers (ESIN, EATAN, EEXP, ERSQRT, ...) are approximations that are often a bit
 * off from plain float maths, and how they're worked out has never been published. This
 * program feeds each of the 13 EFU instructions EFU_POINTS inputs (see points.c), runs them on
 * VU1 in micro mode (the EFU is only on VU1, so there's no VU0/macro mode version), and
 * writes every input and answer, as raw bits, to the USB stick: mass:/efu_sweep.bin.
 * tools/hw/efu-sweep/parse.py turns that file into tests/data/efu_hw.txt for GS2's test
 * tests/efu_hw.rs. HOW-TO.md says how to run it.
 *
 * How a batch runs: the EE writes a little VU1 program into VU1's micro memory and up to
 * BATCH inputs into VU1's data memory (quadwords 0..BATCH-1), starts VU1 by writing CMSAR1,
 * and waits for it to stop. The program, for each input: LQ it into vf1, run the EFU
 * instruction on vf1, WAITP, MFP into vf2, SQ vf2 to quadword BATCH + i. The same way as
 * ps2autotests' vu/lower/efu (EFU op; WAITP; MFP), just in a loop.
 *
 * efu_sweep.bin (all numbers little-endian):
 *   bytes 0..1023  a text header, "key=value" lines, the first one "GS2-EFU-SWEEP 1",
 *                  padded with zero bytes (romver = rom0:ROMVER, model = the console's model
 *                  name, mecha = the MechaCon version, if they could be read)
 *   then           EFU_NOPS * EFU_POINTS records of 24 bytes:
 *                    u32 op     the instruction (0x70-0x7E, as in points.c); +0x100 if VU1
 *                               didn't finish that batch in time (then p is not real)
 *                    u32 in[4]  vf1's x, y, z, w (float bits)
 *                    u32 p      the answer (P, as MFP gave it, lane x)
 *   then 16 bytes  "EFU-END\0", u32 record count, u32 FNV-1a hash of all the record bytes
 *
 * (c) fROM0, Samuel Arther 2026
 */
#include <kernel.h>
#include <sifrpc.h>
#include <loadfile.h>
#include <iopcontrol.h>
#include <sbv_patches.h>
#include <debug.h>
#include <timer.h>
#include <libcdvd.h>
#include <stdio.h>
#include <string.h>
#define NEWLIB_PORT_AWARE
#include <fileXio_rpc.h>
#include <fileio.h>
#include <io_common.h>

#include "points.h"

/* the IOP modules for the USB stick, built in by the Makefile (bin2c) */
#define IRX(name) extern unsigned char name##_irx[]; extern unsigned int size_##name##_irx
IRX(iomanX);
IRX(fileXio);
IRX(bdm);
IRX(bdmfs_fatfs);
IRX(usbd);
IRX(usbmass_bd);

#define VU1_MICRO ((volatile u64 *)0x11008000)
#define VU1_DATA ((volatile u128 *)0x1100C000)
/* inputs go in data quadwords 0..BATCH-1, answers in BATCH..2*BATCH-1 (VU1 has 1024) */
#define BATCH 512
#define HEADER_BYTES 1024
#define EE_HZ 294912000u

struct rec {
    u32 op;
    u32 in[4];
    u32 p;
};

static u32 points[EFU_POINTS][4] __attribute__((aligned(64)));
static struct rec recs[EFU_NOPS * EFU_POINTS] __attribute__((aligned(64)));
static u8 readback[64 * 1024] __attribute__((aligned(64)));
static char header[HEADER_BYTES] __attribute__((aligned(64)));
static char romver[32] = "unknown";
static char model[32] = "not read yet";
static char mecha[32] = "not read yet";
static int timeouts, repeat_mismatches;

/* ---- little helpers ------------------------------------------------------------------- */

static void wait_ms(u32 ms) {
    u32 start = cpu_ticks();
    u32 len = ms * (EE_HZ / 1000);
    while (cpu_ticks() - start < len) {}
}

static u32 fnv1a(const void *data, u32 len, u32 h) {
    const u8 *b = data;
    while (len--) h = (h ^ *b++) * 16777619u;
    return h;
}

/* Say something on the TV. Rows are text lines (0 at the top). */
static void say(int row, const char *text) {
    scr_clearline(row);
    scr_setXY(0, row);
    scr_printf("%s", text);
}

/* Stop here with a message (the console just sits there). */
static void stop(const char *line1, const char *line2) {
    scr_setfontcolor(0x4040FF);
    say(20, line1);
    say(21, line2);
    say(23, "Write down what it says above, then you can turn the PS2 off.");
    for (;;) SleepThread();
}

/* ---- VU1 ------------------------------------------------------------------------------ */

#define NOPU 0x000002FFu
#define NOPL 0x8000033Cu
#define EBIT (1u << 30)

static u32 iaddiu(u32 it, u32 is, u32 imm) {
    return 0x08u << 25 | ((imm >> 11) & 0xF) << 21 | it << 16 | is << 11 | (imm & 0x7FF);
}
static u32 isubiu(u32 it, u32 is, u32 imm) { return iaddiu(it, is, imm) | 1u << 25; }
static u32 lq(u32 dest, u32 ft, u32 is, u32 imm) { return 0x00u << 25 | dest << 21 | ft << 16 | is << 11 | (imm & 0x7FF); }
static u32 sq(u32 dest, u32 fs, u32 it, u32 imm) { return 0x01u << 25 | dest << 21 | it << 16 | fs << 11 | (imm & 0x7FF); }
static u32 ibne(u32 it, u32 is, int off) { return 0x29u << 25 | it << 16 | is << 11 | ((u32)off & 0x7FF); }
/* the 0x40 group's "special" lower instructions, numbered as in gs2 (bits 6-10 and 0-1) */
static u32 lox(u32 e, u32 dest, u32 ft, u32 fs) {
    return 0x80000000u | dest << 21 | ft << 16 | fs << 11 | (e >> 2) << 6 | 0x3C | (e & 3);
}
static u32 mfp(u32 dest, u32 ft) { return lox(0x64, dest, ft, 0); }
static u32 waitp(void) { return lox(0x7B, 0, 0, 0); }

/* The EFU instruction reading vf`fs`, with the dest bits the real assembler uses
 * (EATANxy xy, EATANxz xz, ESUM xyzw, the length ones xyz, the one-lane ones fsf = x). */
static u32 efu_op(const struct efu_op *o, u32 fs) {
    u32 dest = 0;
    switch (o->kind) {
    case EFU_XY: dest = 0xC; break;
    case EFU_XZ: dest = 0xA; break;
    case EFU_XYZ: dest = 0xE; break;
    case EFU_XYZW: dest = 0xF; break;
    default: dest = 0; break; /* fsf = x (0), ftf = x (0) */
    }
    return lox(o->code, dest, 0, fs);
}

static int npairs;
static void pair(u32 upper, u32 lower) {
    VU1_MICRO[npairs++] = (u64)upper << 32 | lower;
}

/* Write the loop for instruction `o` into VU1's micro memory, handling `count` inputs. */
static void write_program(const struct efu_op *o, u32 count) {
    int loop, i;
    npairs = 0;
    pair(NOPU, iaddiu(1, 0, 0));          /* vi1 = where the next input is */
    pair(NOPU, iaddiu(2, 0, count));      /* vi2 = inputs left */
    pair(NOPU, iaddiu(3, 0, BATCH));      /* vi3 = where the next answer goes */
    loop = npairs;
    pair(NOPU, lq(0xF, 1, 1, 0));         /* LQ.xyzw vf1, 0(vi1) */
    for (i = 0; i < 4; i++) pair(NOPU, NOPL); /* let the load finish (VU1 would wait anyway) */
    pair(NOPU, efu_op(o, 1));             /* the EFU instruction on vf1 */
    pair(NOPU, waitp());                  /* WAITP */
    pair(NOPU, mfp(0xF, 2));              /* MFP.xyzw vf2, P */
    pair(NOPU, isubiu(2, 2, 1));
    pair(NOPU, iaddiu(1, 1, 1));
    pair(NOPU, NOPL);
    pair(NOPU, NOPL);
    pair(NOPU, sq(0xF, 2, 3, 0));         /* SQ.xyzw vf2, 0(vi3) */
    pair(NOPU, ibne(2, 0, loop - (npairs + 1))); /* back to the loop while vi2 != 0 */
    pair(NOPU, iaddiu(3, 3, 1));          /* (branch delay slot) */
    pair(NOPU | EBIT, NOPL);              /* end */
    pair(NOPU, NOPL);
}

static u32 vpu_stat(void) {
    u32 v;
    __asm__ volatile("cfc2 %0, $29" : "=r"(v));
    return v;
}

/* FBRST: 0x100 = force VU1 to stop, 0x200 = reset VU1 */
static void fbrst(u32 v) {
    __asm__ volatile("ctc2 %0, $28\n\tsync.p" : : "r"(v) : "memory");
}

static void vu1_start_at_0(void) {
    __asm__ volatile("sync.l\n\tctc2 $0, $31\n\tsync.p" : : : "memory"); /* CMSAR1 = 0 starts VU1 */
}

/* Run inputs points[first .. first+count-1] through instruction `o`; answers into out[].
 * Returns 0, or 1 if VU1 didn't finish in time. */
typedef union {
    u128 q;
    u32 w[4];
} quad;

/* Copy one quadword with a real 128-bit load and store (LQ/SQ), as VU memory likes it. (Plain
 * C copies of a u128 come out as two 64-bit halves with this compiler.) Both addresses must
 * be 16-byte aligned. */
static void copy_qword(volatile void *dst, const volatile void *src) {
    __asm__ volatile("lq $8, 0(%1)\n\tsq $8, 0(%0)" : : "r"(dst), "r"(src) : "$8", "memory");
}

static int run_batch(const struct efu_op *o, int first, u32 count, u32 *out) {
    u32 i, start;
    quad fill, ans;

    fill.w[0] = fill.w[1] = fill.w[2] = fill.w[3] = 0xCCCCCCCC;

    while (vpu_stat() & 0x100) {} /* VU1 should be stopped already */
    write_program(o, count);
    for (i = 0; i < count; i++) {
        copy_qword(&VU1_DATA[i], points[first + i]);
        copy_qword(&VU1_DATA[BATCH + i], &fill);
    }
    vu1_start_at_0();
    start = cpu_ticks();
    while (vpu_stat() & 0x100) {
        if (cpu_ticks() - start > EE_HZ) { /* a whole second: something's wrong */
            fbrst(0x100);
            fbrst(0x200);
            for (i = 0; i < count; i++) out[i] = 0xCCCCCCCC;
            return 1;
        }
    }
    for (i = 0; i < count; i++) {
        copy_qword(&ans, &VU1_DATA[BATCH + i]);
        out[i] = ans.w[0];
    }
    return 0;
}

/* ---- the IOP and the USB stick --------------------------------------------------------- */

static void reset_iop(void) {
    SifInitRpc(0);
    while (!SifIopReset(NULL, 0)) {}
    while (!SifIopSync()) {}
    SifInitRpc(0);
    SifLoadFileInit();
    sbv_patch_enable_lmb();
    sbv_patch_disable_prefix_check();
}

static void read_romver_fio(void) {
    char buf[32];
    int fd = fioOpen("rom0:ROMVER", FIO_O_RDONLY), n, i;
    if (fd < 0) return;
    memset(buf, 0, sizeof buf);
    n = fioRead(fd, buf, sizeof buf - 1);
    fioClose(fd);
    if (n <= 0) return;
    for (i = 0; i < n && buf[i] >= ' ' && buf[i] < 127; i++) romver[i] = buf[i];
    romver[i] = 0;
}

static int load(const char *name, unsigned char *irx, unsigned int size) {
    int ret = 0;
    int id = SifExecModuleBuffer(irx, size, 0, NULL, &ret);
    if (id < 0) {
        char line[80];
        sprintf(line, "Could not start %s (error %d).", name, id);
        stop("Something went wrong getting the USB stick ready.", line);
    }
    return id;
}

static void load_usb(void) {
    load("iomanX", iomanX_irx, size_iomanX_irx);
    load("fileXio", fileXio_irx, size_fileXio_irx);
    fileXioInit();
    load("bdm", bdm_irx, size_bdm_irx);
    load("bdmfs_fatfs", bdmfs_fatfs_irx, size_bdmfs_fatfs_irx);
    load("usbd", usbd_irx, size_usbd_irx);
    load("usbmass_bd", usbmass_bd_irx, size_usbmass_bd_irx);
}

static const char *paths[] = {"mass:/efu_sweep.bin", "mass0:/efu_sweep.bin", "mass:efu_sweep.bin"};
static const char *used_path;

/* Wait (up to 20 seconds) until the USB stick shows up. */
static int wait_for_usb(void) {
    int t;
    for (t = 0; t < 40; t++) {
        int fd = fileXioDopen("mass:/");
        if (fd < 0) fd = fileXioDopen("mass0:/");
        if (fd >= 0) {
            fileXioDclose(fd);
            return 1;
        }
        wait_ms(500);
    }
    return 0;
}

static void make_header(void) {
    int i, n = 0;
    memset(header, 0, sizeof header);
    n += sprintf(header + n, "GS2-EFU-SWEEP 1\n");
    n += sprintf(header + n, "tool=tools/hw/efu-sweep (gs2)\n");
    n += sprintf(header + n, "romver=%s\n", romver);
    n += sprintf(header + n, "model=%s\n", model);
    n += sprintf(header + n, "mecha=%s\n", mecha);
    n += sprintf(header + n, "ops=%d\n", EFU_NOPS);
    n += sprintf(header + n, "points_per_op=%d\n", EFU_POINTS);
    n += sprintf(header + n, "record_bytes=24\n");
    n += sprintf(header + n, "record=u32 op, u32 in_x, u32 in_y, u32 in_z, u32 in_w, u32 p (little-endian)\n");
    n += sprintf(header + n, "unit=VU1 micro mode, EFU op on vf1, WAITP, MFP.xyzw vf2 (lane x kept)\n");
    n += sprintf(header + n, "vu_timeouts=%d\n", timeouts);
    n += sprintf(header + n, "repeat_mismatches=%d\n", repeat_mismatches);
    n += sprintf(header + n, "op_names=");
    for (i = 0; i < EFU_NOPS; i++) n += sprintf(header + n, "%s%02x:%s", i ? "," : "", (unsigned)efu_ops[i].code, efu_ops[i].name);
    sprintf(header + n, "\n");
}

static int write_all(int fd, const void *data, int len) {
    const u8 *b = data;
    while (len > 0) {
        int chunk = len > 32768 ? 32768 : len;
        int w = fileXioWrite(fd, b, chunk);
        if (w != chunk) return 0;
        b += chunk;
        len -= chunk;
    }
    return 1;
}

/* Write the file; then read it back and check every byte. */
static void save(void) {
    struct {
        char magic[8];
        u32 count;
        u32 hash;
    } trailer;
    const u32 rec_bytes = sizeof recs;
    int fd = -1, i, ok;
    u32 at;

    memcpy(trailer.magic, "EFU-END\0", 8);
    trailer.count = EFU_NOPS * EFU_POINTS;
    trailer.hash = fnv1a(recs, rec_bytes, 2166136261u);
    make_header();

    for (i = 0; i < 3 && fd < 0; i++) {
        used_path = paths[i];
        fd = fileXioOpen(used_path, FIO_O_WRONLY | FIO_O_CREAT | FIO_O_TRUNC, 0666);
    }
    if (fd < 0) stop("Could not make efu_sweep.bin on the USB stick.", "Is it full, or locked? Try another stick (FAT32).");
    ok = write_all(fd, header, HEADER_BYTES) && write_all(fd, recs, rec_bytes) && write_all(fd, &trailer, sizeof trailer);
    fileXioClose(fd);
    if (!ok) stop("Writing to the USB stick failed partway.", "Try again, or try another stick (FAT32).");

    /* read it back */
    say(15, "Checking the file on the USB stick...");
    fd = fileXioOpen(used_path, FIO_O_RDONLY);
    if (fd < 0) stop("Could not read efu_sweep.bin back from the USB stick.", "Try again, or try another stick (FAT32).");
    ok = fileXioRead(fd, readback, HEADER_BYTES) == HEADER_BYTES && memcmp(readback, header, HEADER_BYTES) == 0;
    for (at = 0; ok && at < rec_bytes;) {
        u32 chunk = rec_bytes - at > sizeof readback ? sizeof readback : rec_bytes - at;
        ok = fileXioRead(fd, readback, chunk) == (int)chunk && memcmp(readback, (u8 *)recs + at, chunk) == 0;
        at += chunk;
    }
    ok = ok && fileXioRead(fd, readback, sizeof trailer) == (int)sizeof trailer && memcmp(readback, &trailer, sizeof trailer) == 0;
    fileXioClose(fd);
    if (!ok) stop("The file on the USB stick didn't match when read back.", "Try again, or try another stick (FAT32).");
}

/* The model name and MechaCon version (asked of the disc drive's chip), written into the
 * header afterwards: done last, so the measurements are safe on the stick even if asking
 * fails on some console. */
static void read_model_and_fix_header(void) {
    u32 stat = 0;
    char buf[32];
    u8 mv[4];
    int fd;

    strcpy(model, "unknown");
    strcpy(mecha, "unknown");
    if (sceCdInit(SCECdINoD)) {
        memset(buf, 0, sizeof buf);
        if (sceCdRM(buf, &stat) == 1 && !(stat & 0x80)) {
            int i;
            for (i = 0; i < 16 && buf[i] >= ' ' && buf[i] < 127; i++) model[i] = buf[i];
            model[i] = 0;
        }
        memset(mv, 0, sizeof mv);
        if (sceCdMV(mv, &stat) == 1) sprintf(mecha, "%02x %02x %02x %02x", mv[0], mv[1], mv[2], mv[3]);
    }
    make_header();
    fd = fileXioOpen(used_path, FIO_O_RDWR);
    if (fd >= 0) {
        if (fileXioLseek(fd, 0, FIO_SEEK_SET) == 0) fileXioWrite(fd, header, HEADER_BYTES);
        fileXioClose(fd);
    }
}

/* ---- main ------------------------------------------------------------------------------ */

int main(int argc, char *argv[]) {
    int op, i;
    char line[96];
    static u32 again[BATCH];

    (void)argc;
    (void)argv;
    init_scr();
    scr_setCursor(0);
    say(1, "GS2 EFU sweep  -  measuring this PS2's VU1 maths for GS2");
    say(2, "(c) fROM0, Samuel Arther 2026");
    say(4, "Getting ready...");

#ifndef EFU_SWEEP_ONLY
    reset_iop();
    read_romver_fio();
    load_usb();
#endif
    sprintf(line, "BIOS: %s", romver);
    say(5, line);

    fbrst(0x200); /* reset VU1 */

    for (op = 0; op < EFU_NOPS; op++) {
        const struct efu_op *o = &efu_ops[op];
        int first;
        efu_make_points(op, points);
        for (first = 0; first < EFU_POINTS; first += BATCH) {
            u32 count = EFU_POINTS - first < BATCH ? EFU_POINTS - first : BATCH;
            u32 out[BATCH];
            int bad = run_batch(o, first, count, out);
            timeouts += bad;
            for (i = 0; i < (int)count; i++) {
                struct rec *r = &recs[op * EFU_POINTS + first + i];
                r->op = o->code | (bad ? 0x100 : 0);
                memcpy(r->in, points[first + i], 16);
                r->p = out[i];
            }
        }
        sprintf(line, "Measuring: %-8s  %2d of %d done", o->name, op + 1, EFU_NOPS);
        say(7, line);
    }

    /* run each instruction's first batch again: the answers should be exactly the same */
    for (op = 0; op < EFU_NOPS; op++) {
        efu_make_points(op, points);
        timeouts += run_batch(&efu_ops[op], 0, BATCH, again);
        for (i = 0; i < BATCH; i++)
            if (again[i] != recs[op * EFU_POINTS + i].p) repeat_mismatches++;
    }
    sprintf(line, "Measuring: all done (%d points). Double-check: %d different.", EFU_NOPS * EFU_POINTS, repeat_mismatches);
    say(7, line);

#ifdef EFU_SWEEP_ONLY
    /* a test build for emulators (make SWEEP_ONLY=1): no IOP reset, no USB, results stay in RAM */
    say(9, "SWEEP_ONLY test build: nothing saved.");
    for (;;) SleepThread();
#endif
    say(9, "Looking for the USB stick...");
    if (!wait_for_usb()) stop("Couldn't find the USB stick.", "Plug it into the PS2's front USB port and run this again.");
    say(9, "Saving efu_sweep.bin to the USB stick...");
    save();
    say(11, "Data saved and checked!");
    say(13, "Asking the console its model name (a few seconds)...");
    read_model_and_fix_header();
    sprintf(line, "Model: %s   MechaCon: %s", model, mecha);
    say(13, line);

    scr_setfontcolor(0x40FF40);
    say(17, "*****************************************");
    say(18, "*   DONE, you can turn it off!          *");
    say(19, "*   Then bring the USB stick back.      *");
    say(20, "*****************************************");
    for (;;) SleepThread();
    return 0;
}

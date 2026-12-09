#!/usr/bin/env python3
"""Turn a real PS2's efu_sweep.bin (from efu_sweep.elf, see HOW-TO.md) into GS2's test fixture.

    python tools/hw/efu-sweep/parse.py efu_sweep.bin
        checks the file (size, end marker, hash, no VU1 timeouts) and writes
        tests/data/efu_hw.txt, which tests/efu_hw.rs checks GS2's EFU against
    python tools/hw/efu-sweep/parse.py efu_sweep.bin --expected ~/.gs2/ps2autotests/tests/vu/lower/efu.expected
        also checks that the sweep agrees with ps2autotests' own real-PS2 answers (the sweep
        includes all of its inputs): a good sign the sweep measured the right thing
    python tools/hw/efu-sweep/parse.py efu_sweep.bin --out somewhere.txt
        write the fixture somewhere else

The .bin layout is described at the top of efu_sweep.c. A file made by host_check (fake=1 in
its header: every answer 0) is refused unless --allow-fake, so a fake can never become the
fixture by mistake.

(c) fROM0, Samuel Arther 2026
"""

import argparse
import hashlib
import os
import struct
import sys

HEADER_BYTES = 1024
RECORD = struct.Struct("<6I")
TRAILER = struct.Struct("<8sII")

# code -> (name, lanes it reads: 0 = x ... 3 = w)
OPS = {
    0x70: ("ESADD", (0, 1, 2)),
    0x71: ("ERSADD", (0, 1, 2)),
    0x72: ("ELENG", (0, 1, 2)),
    0x73: ("ERLENG", (0, 1, 2)),
    0x74: ("EATANxy", (0, 1)),
    0x75: ("EATANxz", (0, 2)),
    0x76: ("ESUM", (0, 1, 2, 3)),
    0x78: ("ESQRT", (0,)),
    0x79: ("ERSQRT", (0,)),
    0x7A: ("ERCPR", (0,)),
    0x7C: ("ESIN", (0,)),
    0x7D: ("EATAN", (0,)),
    0x7E: ("EEXP", (0,)),
}

# ps2autotests' vu/lower/efu inputs (each is put in all four lanes; one-lane instructions read z)
AUTOTEST_INPUTS = {
    "CVF_ZERO": [0x00000000] * 4,
    "CVF_NEGZERO": [0x80000000] * 4,
    "CVF_MAX": [0x7FFFFFFF] * 4,
    "CVF_MIN": [0xFFFFFFFF] * 4,
    "CVF_MAX_MANTISSA": [0x3FFFFFFF] * 4,
    "CVF_MAX_EXP": [0x7F800001] * 4,
    "CVF_MIN_EXP": [0x00000001] * 4,
    "CVF_ONE": [0x3F800000] * 4,
    "CVF_NEGONE": [0xBF800000] * 4,
    "CVF_GARBAGE1": [0x00001337] * 4,
    "CVF_GARBAGE2": [0xDEADBEEF] * 4,
    "CVF_INCREASING": [0x3F800000, 0x40000000, 0x40400000, 0x40800000],
    "CVF_DECREASING": [0x40800000, 0x40400000, 0x40000000, 0x3F800000],
    "CVF_PI_OVER2": [0x3FC90FDB] * 4,
    "CVF_PI": [0x40490FDB] * 4,
    "CVF_3PI_OVER2": [0x4096CBE4] * 4,
}


def fnv1a(data, h=2166136261):
    for b in data:
        h = ((h ^ b) * 16777619) & 0xFFFFFFFF
    return h


class BadFile(Exception):
    pass


def read_sweep(path):
    """(header dict, list of (code, [x, y, z, w], p)) from an efu_sweep.bin, checked."""
    data = open(path, "rb").read()
    if len(data) < HEADER_BYTES + TRAILER.size:
        raise BadFile(f"{path}: only {len(data)} bytes, too short to be an EFU sweep")
    text = data[:HEADER_BYTES].split(b"\0", 1)[0].decode("ascii", "replace")
    lines = text.splitlines()
    if not lines or lines[0] != "GS2-EFU-SWEEP 1":
        raise BadFile(f"{path}: doesn't start with 'GS2-EFU-SWEEP 1' (is it the right file?)")
    header = dict(l.split("=", 1) for l in lines[1:] if "=" in l)
    body = data[HEADER_BYTES:-TRAILER.size]
    magic, count, want_hash = TRAILER.unpack(data[-TRAILER.size:])
    if magic != b"EFU-END\0":
        raise BadFile(f"{path}: the end marker is missing: the file was cut short (copy it again?)")
    if len(body) != count * RECORD.size:
        raise BadFile(f"{path}: {len(body)} bytes of records, but the end marker says {count} records")
    expect = int(header.get("ops", 0)) * int(header.get("points_per_op", 0))
    if count != expect:
        raise BadFile(f"{path}: {count} records, but the header says {expect}")
    got_hash = fnv1a(body)
    if got_hash != want_hash:
        raise BadFile(f"{path}: the records' hash is {got_hash:08x}, the file says {want_hash:08x}: the file is damaged")
    records = []
    for i in range(count):
        code, x, y, z, w, p = RECORD.unpack_from(body, i * RECORD.size)
        records.append((code, [x, y, z, w], p))
    return header, records


def check(header, records, allow_fake):
    """Problems that mean the data mustn't be used (a list of strings)."""
    problems = []
    if header.get("fake") == "1" and not allow_fake:
        problems.append("this is a FAKE file made by host_check (answers all 0), not a real PS2's")
    timeouts = sum(1 for code, _, _ in records if code & 0x100)
    if timeouts or header.get("vu_timeouts", "0") != "0":
        problems.append(f"VU1 didn't finish some batches ({timeouts} records, vu_timeouts={header.get('vu_timeouts')})")
    unknown = sorted({code for code, _, _ in records if (code & 0xFF) not in OPS})
    if unknown:
        problems.append("unknown instruction codes: " + ", ".join(f"{c:#x}" for c in unknown))
    return problems


def check_expected(records, expected_path):
    """Compare with ps2autotests' efu.expected. Returns (matched, mismatches list)."""
    by_name = {}
    for code, lanes, p in records:
        name, used = OPS[code & 0xFF]
        by_name[(name, tuple(lanes[i] for i in used))] = p
    matched, bad, op = 0, [], None
    for line in open(expected_path, encoding="ascii", errors="replace"):
        line = line.rstrip()
        if line.endswith(":") and not line.startswith(" "):
            op = line[:-1]
            continue
        parts = line.split()
        if len(parts) != 3 or parts[0] != op:
            continue
        const = parts[1].rstrip(":")
        want = int(parts[2].split("/")[0], 16)
        vec = AUTOTEST_INPUTS[const]
        used = next(u for n, u in OPS.values() if n == op)
        key = (op, (vec[2],) if len(used) == 1 else tuple(vec[i] for i in used))
        if key not in by_name:
            bad.append(f"{op} {const}: not in the sweep")
        elif by_name[key] != want:
            bad.append(f"{op} {const}: sweep {by_name[key]:08x}, efu.expected {want:08x}")
        else:
            matched += 1
    return matched, bad


def write_fixture(path, src, header, records):
    sha = hashlib.sha256(open(src, "rb").read()).hexdigest()
    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
    with open(path, "w", newline="\n") as f:
        f.write("# GS2 test fixture: VU1 EFU answers measured on a real PS2 by tools/hw/efu-sweep\n")
        f.write(f"# made by tools/hw/efu-sweep/parse.py from efu_sweep.bin (sha256 {sha})\n")
        for key in ("romver", "model", "mecha", "repeat_mismatches"):
            f.write(f"# {key}={header.get(key, '?')}\n")
        f.write(f"# points={len(records)}\n")
        f.write("# each line: NAME inputs = P (hex float bits); the inputs are the lanes the instruction\n")
        f.write("# reads: x (one-lane ones, run with fsf = x), x y (EATANxy), x z (EATANxz), x y z (ESADD\n")
        f.write("# ERSADD ELENG ERLENG), x y z w (ESUM)\n")
        for code, lanes, p in records:
            name, used = OPS[code & 0xFF]
            f.write(f"{name} {' '.join(f'{lanes[i]:08x}' for i in used)} = {p:08x}\n")


def main(argv):
    here = os.path.dirname(os.path.abspath(__file__))
    default_out = os.path.normpath(os.path.join(here, "..", "..", "..", "tests", "data", "efu_hw.txt"))
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("bin", help="efu_sweep.bin from the USB stick")
    ap.add_argument("--out", default=default_out, help=f"fixture to write (default {default_out})")
    ap.add_argument("--expected", help="ps2autotests' tests/vu/lower/efu.expected, to cross-check")
    ap.add_argument("--allow-fake", action="store_true", help="accept a host_check fake (for testing this script)")
    args = ap.parse_args(argv)

    try:
        header, records = read_sweep(args.bin)
    except (BadFile, OSError) as e:
        print(f"parse.py: {e}")
        return 1
    print(f"{args.bin}: {len(records)} points, BIOS {header.get('romver')}, model {header.get('model')}, "
          f"MechaCon {header.get('mecha')}")
    problems = check(header, records, args.allow_fake)
    for p in problems:
        print(f"parse.py: NOT USABLE: {p}")
    if problems:
        return 1
    if header.get("repeat_mismatches", "0") != "0":
        print(f"parse.py: WARNING: running the same inputs twice gave different answers "
              f"{header['repeat_mismatches']} times. The EFU should be exact; look into this before trusting the data.")
    counts = {}
    for code, _, _ in records:
        counts[OPS[code][0]] = counts.get(OPS[code][0], 0) + 1
    print("  " + ", ".join(f"{n} {c}" for n, c in counts.items()))
    if args.expected:
        matched, bad = check_expected(records, args.expected)
        for b in bad:
            print(f"parse.py: efu.expected disagrees: {b}")
        print(f"  efu.expected: {matched} answers match, {len(bad)} don't")
        if bad:
            return 1
    write_fixture(args.out, args.bin, header, records)
    print(f"wrote {args.out}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))

#!/usr/bin/env python3
"""Strict verify for GS2: the run whose numbers may go into status.json.

The normal test run skips quietly when a test ROM, BIOS or game isn't on this machine (handy
while working). This doesn't: it first checks that every required input is here, and if any
is missing it names each one and exits with 1 WITHOUT running anything, because a missing
input is never a pass. Then it runs the full suites with FROM0_STRICT=1 set and GS2_AUTOTESTS=1 and exits
non-zero if any of them failed.

    python tools/verify.py           check the inputs, then run everything
    python tools/verify.py --check   only check the inputs

The commercial inputs (games, console BIOS dumps, chip firmware) are your own dumps and are
never committed or shipped; the free test suites are downloaded (see each line's "get it").
"""

# (path, what it is, how to get it[, env var that points somewhere else instead])
REQUIRED = [
    ("~/.gs2/bios/*", "a PS2 BIOS (tests/boot.rs, sound.rs, disc.rs, autotests.rs)", "your own console's dump (4 MB)"),
    ("~/Games/PS2/Grand Theft Auto III*", "GTA III disc image (tests/disc.rs, tests/sound.rs)", "your own disc", "GS2_DISC"),
    ("~/.gs2/ps2autotests/tests", "unknownbrackets' ps2autotests with prebuilt ELF/IRX (tests/autotests.rs)", "https://github.com/unknownbrackets/ps2autotests into ~/.gs2/ps2autotests"),
]
STRICT_ENV = {'GS2_AUTOTESTS': '1'}
COMMANDS = ['cargo test --release --no-fail-fast']

import glob, os, subprocess, sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def where(path, env=None):
    """A path in the repo, or under ~ (or the folder an env var names)."""
    if env and os.environ.get(env):
        base, rest = os.environ[env], path.split("/", 1)[1] if "/" in path else ""
        return os.path.join(base, rest) if rest else base
    if path.startswith("~"):
        return os.path.expanduser(path)
    return os.path.join(ROOT, path)


def missing_inputs():
    out = []
    for item in REQUIRED:
        path, what, get = item[0], item[1], item[2]
        env = item[3] if len(item) > 3 else None
        p = where(path, env)
        if any(ch in p for ch in "*?["):
            ok = len(glob.glob(p, recursive=True)) > 0
        elif os.path.isdir(p):
            ok = any(os.scandir(p))
        else:
            ok = os.path.isfile(p)
        if not ok:
            out.append((path if not env else f"{path} (or ${env})", what, get))
    return out


def main(argv):
    if "-h" in argv or "--help" in argv:
        print(__doc__)
        return 0
    gone = missing_inputs()
    for path, what, get in gone:
        print(f"MISSING: {path}\n         {what}\n         get it: {get}")
    if gone:
        print(f"\nverify: {len(gone)} required input(s) missing. A missing input is never a pass, so the "
              "suites were not run and no score may be published from this machine.")
        return 1
    print("verify: every required input is here")
    if "--check" in argv:
        return 0
    env = dict(os.environ, FROM0_STRICT="1", **{k: v for k, v in STRICT_ENV.items()})
    env.setdefault("CARGO_BUILD_JOBS", "4")   # quiet mode (emu-resume/RULES.md)
    env.setdefault("RUST_TEST_THREADS", "2")
    failed = []
    for cmd in COMMANDS:  # each one runs even if an earlier one failed, so one run reports every suite
        print(f"\nverify: running {cmd}", flush=True)
        if subprocess.run(cmd, shell=True, cwd=ROOT, env=env).returncode != 0:
            failed.append(cmd)
    for cmd in failed:
        print(f"verify: FAILED: {cmd}")
    if not failed:
        print("\nverify: all suites ran with every input present. Now record the numbers: "
              "python tools/status.py set ... (see python tools/status.py --help)")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))

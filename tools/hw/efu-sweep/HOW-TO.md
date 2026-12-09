# How to measure your PS2's EFU (for GS2)

This little program does a bunch of maths on your real PS2's VU1 chip and saves the answers to
a USB stick. GS2 then checks its own maths against every one of them. It only reads and writes
the USB stick. It doesn't touch your memory card or anything else on the PS2.

## What you need

- your PS2 (SCPH-70001) with the FreeMcBoot memory card in
- a USB stick formatted as **FAT32** (most sticks already are)
- the file **`efu_sweep.elf`** (it's in this folder, next to this HOW-TO)

## 1. Get the USB stick ready (on the PC)

Copy just one file to the USB stick, right at the top (not inside a folder):

```
efu_sweep.elf
```

That's it. Take the stick out safely (eject it first).

## 2. Run it on the PS2

1. Plug the USB stick into one of the **front USB ports** on the PS2.
2. Turn the PS2 on. FreeMcBoot's menu comes up.
3. Pick **uLaunchELF** from the menu.
4. In uLaunchELF, open the **FileBrowser**.
5. Go into **`mass:/`** (that's the USB stick).
6. Highlight **`efu_sweep.elf`** and press **Circle (O)** to run it.

## 3. Wait

The screen says what it's doing:

- "Getting ready..."
- "Measuring: ..." (this part is super quick, about a second)
- "Looking for the USB stick..."
- "Saving efu_sweep.bin to the USB stick..."
- "Data saved and checked!"

The whole thing takes **less than a minute** (usually about 10 to 20 seconds). When you see

```
DONE, you can turn it off!
```

in green, turn the PS2 off and bring the USB stick back to the PC.

The stick now has a new file, **`efu_sweep.bin`** (about 1.3 MB). That's the measurements.

## If something goes wrong

- **Red writing on the screen:** take a photo of the screen (or write it down) and turn the PS2 off.
- **"Couldn't find the USB stick":** try the other front USB port, or another stick, and run it again.
- **It says "Data saved and checked!" but then sits there for more than a minute:** that's OK,
  the measurements are already saved. Turn it off and bring the stick back.
- Running it again is always fine. It just makes a fresh `efu_sweep.bin`.

## Back on the PC (Claude does this part)

```
python tools/hw/efu-sweep/parse.py E:/efu_sweep.bin --expected ~/.gs2/ps2autotests/tests/vu/lower/efu.expected
cargo test --release --test efu_hw
```

`parse.py` checks the file isn't damaged and writes `tests/data/efu_hw.txt`.
`tests/efu_hw.rs` then shows every point where GS2's answer is different from the real PS2's.

## For developers

- `efu_sweep.c`: the PS2 program (VU1 micro mode loop, USB saving, the file layout).
- `points.c`: the inputs (4096 for each of the 13 EFU instructions, 53,248 in all).
- Build: ps2dev v2.0.0 toolchain, then `make` (see the Makefile). `make host-check` checks
  the input list on a PC (the PS2 makes exactly the same list: hash 585de967).
- `make SWEEP_ONLY=1`: a test build for emulators (no IOP reset, no USB; the results stay in
  RAM). Tried in GS2 on 2026-12-09 (with a scratch harness stepping over TEQ, which GS2 doesn't
  have yet): all 53,248 points measured, 0 timeouts, same inputs as the PC list, and the answers
  match tests/efu_hw.rs's own. The USB part only runs on a real PS2.

© fROM0, Samuel Arther 2026

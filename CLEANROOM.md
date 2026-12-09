# Clean-room record: GS2

This file says how parts of GS2 were written, what they were written from, and what was never
looked at, so anyone can judge for themselves that they're clean-room.

## IOP rewrite 2026-12-09

### What was rewritten, and why

An audit found that an earlier agent had read PCSX2's source code while writing four of the IOP's
devices. So those four were thrown away and written again from scratch, without looking at the old
code:

- `src/iop/cdvd.rs`: the CD/DVD drive (N commands, S commands, the real-time clock, NVM and its
  config areas, seek and read timing, the disc image reader)
- `src/iop/spu2.rs` (and its tests, `src/iop/spu2_tests.rs`): the sound chip (voices, ADPCM,
  envelopes, mixing, the effect unit, DMA and AutoDMA, interrupts by address)
- `src/iop/sio2.rs`: the controller and memory card port
- `src/iop/memcard.rs`: the memory card (its commands and the card image file)

The old files, and the old `src/iop/memcard_tests.rs` and `src/iop/spu2_tests.rs`, were deleted
with `git rm` without being opened. Their tests went with them (they were part of the same
tainted work); the new modules have new tests, worked out by hand from the documents below. The
only thing seen of the old tests was their function names, printed by `cargo test` when the
baseline numbers were taken before the rewrite.

### What it was written from

- **ps2tek** (the PS2 hardware document): the CDVD registers, N and S commands, read timing and
  the DVD sector header; the SIO2 registers, its transfer sequence and the peripheral bytes; the
  memory card commands and page/block layout; the SPU2 register outline and AutoDMA. Where ps2tek
  only quotes an emulator's value (the mechacon version, ForbidDVD's result) that value was not
  used: see below.
- **Sony's "SPU2 Overview" manual (v6.0)**: the SPU2's cores, sound memory layout, waveform
  blocks and loop flags, envelopes, volumes, KON/KOF/ENDX, mixing (MMIX), the effect work area,
  interrupts by address, where a transfer leaves its pointer.
- **psx-spx / nocash's PlayStation specs** (the PS1's SPU, which each SPU2 core extends): ADPCM
  decoding and its filter table, the gaussian interpolation table, pitch and pitch modulation, the
  envelope step rules, the noise generator, SPUSTAT's bits, the reverb formula and its resampling
  filter, and the SPU's DMA rate.
- **ps2sdk's public headers** (register offsets and bit names only: `spu2_mmio_hwport.h`,
  `spu2regs.h`, `libsd-common.h`, and the CDVD drive status and disc type values).
- **The real BIOS, run as a black box** against the new code: which commands and registers it
  uses, and what makes it carry on. Every value that came from this is marked "GS2's choice" in
  the code, with what was observed.

What the BIOS showed:

- SIO2: the drivers keep CTRL's reset bits (2-3) set and start a transfer with CTRL | 1, so a
  write with bit 0 set doesn't reset. Memory cards are probed on ports 2 and 3.
- Memory card: the BIOS sends one byte more than ps2tek lists for each command and carries on
  only when "+, T" come last, so the answers end at the end of the transfer. It gets through
  the MagicGate steps (F3, F7, F0 01-06) with answers of 0s, then decides there's no PS2 card:
  what a real card answers isn't in any document, so that's left undone (and a new card is
  blank, as there's nothing yet to check a formatter against).
- SPU2: the sound library waits for STATX bit 7 after choosing a DMA mode (psx-spx: bit 7 is the
  DMA request, "same as SPUCNT.Bit5"). Turning voices off it writes 0xFFFF to the first half
  of a voice mask and 0x00FF to the second, so the first holds voices 0-15.
- CDVD: OSDSYS asks for the mechacon version, ForbidDVD (0x15), an undocumented S command 0x1A,
  config area 1 and the clock; answering 0s (and an all-zero mechacon version) it carries on,
  and games boot from disc. With a blank NVM it starts with its first-start setup (language,
  time zone, ...); going through that with the controller, it saves three words in config
  area 1, and the NVM starts with those, so the PS2 goes straight to its menu (Browser, System
  Configuration).
- SIO2 again: the pad driver polls both controller ports in one transfer, and takes "nothing
  there" as meaning neither has a pad, so RECV1 says "connected" when anything answered.

### What was never looked at

- The old `cdvd.rs`, `spu2.rs`, `sio2.rs`, `memcard.rs`, `spu2_tests.rs` and `memcard_tests.rs`,
  in the working tree or in git history.
- Any emulator's source code (PCSX2, Play!, DobieStation, MAME or any other), on the web or on
  disk, including code snippets in wikis; and earlier agents' notes or transcripts about these
  modules.
- No value was written from memory of another emulator: every constant is from the documents
  above or from watching the BIOS, and says which in a comment.

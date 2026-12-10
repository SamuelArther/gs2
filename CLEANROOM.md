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

## Booting a disc through the whole BIOS, 2026-12-09

Booting GTA III without fast boot ended in OSDSYS's menu, as if there were no disc. Found and
fixed by running the real BIOS (SCPH-30001) against GS2 and watching what it did: GS2's own
traces of the EE's and IOP's instructions, logs of every CDVD command and register it used, and
experiments with different register values. No emulator's code or notes were looked at, and
neither was the old (tainted) CDVD code; ps2sdk's `dev5_mmio_hwport.h` header was read for
register names only.

- **The EE reaches the CDVD registers.** OSDSYS on the EE reads the disc type with a byte load
  from 0x1F40200F, and the EE kernel reads N command status (0x1F402005, bit 4) while it starts.
  GS2 sent the EE's accesses there to a dummy register that read 0, so OSDSYS saw "no disc".
  Now the EE's 0x1F402000-0x1F4020FF go to the same CDVD the IOP has (`bus.rs`). (ps2tek's EE
  memory map doesn't list them; that the BIOS reads them from the EE is the evidence.)
- **The disc's key.** With the disc type right, OSDSYS prints "ExecutePs2GameDisk", has the drive
  run N command 0x0C (parameters 00 00 00 4B 00 00 00; not in ps2tek), reads SYSTEM.CNF and then
  prints " !!! !!! !!! !!!" and restarts itself into its menu. Watched: after 0x0C the IOP's
  CDVDMAN reads register 0x38 and, for each bit 0/1/2 set there (tried one bit at a time; bits
  3-7 change nothing), the five registers 0x20-0x24 / 0x28-0x2C / 0x30-0x34 (ps2sdk's header
  calls them key blocks 0-2 and 0x38 KEYSTATE), each followed by a read of 0x39. OSDSYS then
  makes an 11-character name "XXXX_NNN.NN" from those 15 bytes (the bit layout is in
  `cdvd.rs`, `disc_key`; worked out by tracing OSDSYS's code with marked bytes 41 42 43 44 45
  49 4A ... 55, which it turned into "T\"\r\x04_668.88", and checked by a unit test that
  decodes the same way) and starts the game only if that's the name in SYSTEM.CNF's BOOT2. A
  real disc's key comes from the disc in a way no document GS2 has describes, so GS2 builds the
  key from the BOOT2 name (all other bits 0), and register 0x38 says 0b111 after N command 0x0C.
  With that, OSDSYS starts rom0:PS2LOGO, which starts cdrom0:\SLUS_200.62;1, and the game loads
  its modules from the disc and plays its intro movie.
- **The logo's unscrambling (register 0x3A).** PS2LOGO's "PlayStation 2" logo came out as dark
  letters on a light box. Watched: PS2LOGO writes 0x53 to register 0x3A, reads sectors 0-11 (the
  logo), and writes 0 there again. GTA III's copy of those sectors is mostly 0xF5 and 0x0A bytes,
  and 0xF5 is exactly the key's byte 4 (which comes only from what OSDSYS checks, above). XOR
  with it, then a rotate right by 5 (bits 4-6 of 0x53), turns the logo's edges into smooth grey
  ramps (checked over all 8 rotations: the one with the least change from byte to byte), and the
  logo comes out white on black. ps2sdk's header names 0x3A `CDVDreg_DEC` and says key byte 4 is
  "used as the XOR key when enabled in CDVDreg_DEC". Which bit turns on what is GS2's choice
  (bit 0 the XOR, bit 1 the rotation), since only 0x53 has been seen.
- Still not done: the memory card's MagicGate answers (unchanged), and `rom1:DVDID` (no DVD
  player ROM in GS2; the BIOS opens it, gets -6 and carries on either way).

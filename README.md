# GS2

> Part of **[fROM0](https://github.com/SamuelArther/fROM0)**, Samuel's family of from-scratch emulators: every console, built from zero. Website: https://samuelarther.github.io/fROM0/ · Status: **In development** (not playable yet)

**GS2**: a from-scratch PlayStation 2 emulator by Samuel, named after the PS2's Graphics
Synthesizer. Part of the same family as [Sprite0](https://github.com/SamuelArther/Sprite0) (NES),
Mode7 (SNES), PSXP (PS1) and NUS0 (N64).

> Status: work in progress. Both CPUs run the real BIOS: the EE and the IOP start up, shake hands
> over the SIF, the IOP boots its kernel and modules, and the PS2's menu program (OSDSYS) starts and
> loads its fonts, sounds, textures and icons through the IOP, then plays its boot animation with
> both vector units: VU0 for its maths, VU1 microprograms fed by VIF1, and GS packets streaming
> through the GIF to the GS, which draws it: the dark blue cloud, the floating cubes and towers
> and "Sony Computer Entertainment", as on a real PS2 (`--screenshot` saves the picture). With a disc image (`--disc`), GTA III starts (through the BIOS, "PlayStation 2" logo and all, or straight away with `--fast-boot`): its program
> loads from the disc, it restarts the IOP with the disc's own kernel and modules (all read
> through the emulated CDVD drive), loads its pad, sound and memory card drivers, starts the
> sound chip (SPU2), and plays its intro movie (the Rockstar Games logo), decoded by the
> emulated MPEG decoder (IPU) and drawn by the GS. A DualShock 2 is plugged into the first
> controller port: play it in GS2's window with the keyboard or a controller (`--press`
> holds its buttons at set times). The sound chip makes the PS2's sound (`--wav` saves it): OSDSYS's boot sound with its
> reverb. A memory card is in slot 1 (`~/.gs2/memcards/slot1.ps2`, blank the first time), but the BIOS
> doesn't accept it yet (see Memory cards below).

## The goal

The same rules as the rest of the family: our own code, written from public hardware
documentation, and accuracy proven by tests.

## Running it

GS2 needs a PS2 BIOS. It doesn't come with one: use the one from your own PS2. Put it in
`~/.gs2/bios/` (any 4 MB BIOS dump in there is found by itself), or name it with `--bios`
(or drop it onto gs2): GS2 checks it's a PS2 BIOS (4 MB, with the ROM's table of contents) and
keeps a copy in `~/.gs2/bios/`, so it's found from then on even if the original is deleted.

```
cargo build --release
gs2                         pick a game from a list of your games and play it in a window
gs2 romdir D:\Games\PS2      where that list comes from (just `gs2 romdir` shows it)
gs2 --disc GAME.iso         play that disc image in a window
gs2 --steps 50M             boot just the BIOS in ~/.gs2/bios/ (no disc) for 50 million instructions
gs2 --bios FILE             boot that BIOS instead
gs2 --steps N               run N instructions
gs2 --disc GAME.iso         put a disc image in the drive
gs2 --disc GAME.iso --fast-boot
                            start the disc's program straight away instead of the BIOS menu
gs2 --screenshot FILE.png   save what's on the TV at the end (a PNG)
gs2 --wav FILE.wav          save the sound that came out (48 kHz, 16-bit stereo)
gs2 --video FILE.mp4        record what's on the TV (30 frames a second) with the sound
                            (needs ffmpeg on your PATH)
gs2 --memcard FILE          use that memory card image in slot 1 instead of
                            ~/.gs2/memcards/slot1.ps2 (made and formatted if it isn't there;
                            saved back at the end if the PS2 wrote to it)
gs2 --no-memcard            no memory card
gs2 --press start@2.5G      hold buttons on the controller for a tenth of a second at that
                            many instructions (start select cross circle square triangle
                            up down left right l1 l2 l3 r1 r2 r3, joined with +)
gs2 --press start+cross@25G/2s
                            the same, held for 2 seconds
gs2 --steps 30G             how many instructions to run (default 50 million)
gs2 --steps 100 --trace     print every EE instruction as it runs
gs2 --trace-iop             print every IOP instruction as it runs (use a small --steps!)
gs2 --window                the window even with the options above, or with no disc (the
                            BIOS's menu); --steps stops it, --screenshot saves its last picture
gs2 --hidden --frames 600   the window without showing it or opening the sound (for tests),
                            closed after 600 TV fields
```

The games folder starts out as `~/Games/PS2` (`.iso` disc images) and is kept in
`~/.gs2/config.json`. In the list, type a game's number to run it (like `gs2 --disc GAME.iso`),
or part of its name to search.

### Playing in the window

A game (picked from the list, `--disc`, or dropped onto gs2.exe) plays in a window: the
picture the GS puts out (the same one `--screenshot` saves), the sound from the SPU2 (what
`--wav` saves), and the DualShock 2 in port 1 played with the keyboard or a controller.
With `--screenshot`, `--wav`, `--video`, `--steps`, `--trace` or `--trace-iop` there's no
window and GS2 works as below (add `--window` to get it anyway).

| PS2 | Keyboard | Controller (Xbox-style) |
| --- | --- | --- |
| d-pad | arrow keys | d-pad |
| Cross / Circle / Square / Triangle | X / C / Z / S | A / B / X / Y |
| L1 / R1 | Q / E | LB / RB |
| L2 / R2 | 1 / 3 | LT / RT |
| L3 / R3 | A / D | click the sticks |
| left / right stick | | the sticks |
| Start / Select | Enter / Backspace or Right Shift | Start / Back |

F11 or Alt+Enter is fullscreen; Esc or closing the window quits, and the memory card is saved
as usual. The title bar shows how many TV fields a second GS2 manages (a real PS2: 59.94) and
how fast that is next to a real PS2. GS2 is still much slower than a real PS2 (about a
twentieth of its speed), so the game runs in slow motion, and the sound comes out in short
bits with gaps between them (at its real pitch: it's never stretched). It never runs faster
than a real PS2. If the PS2 hits something GS2 can't do yet, the last picture stays up (the
title bar says what happened) until you close it.

The GS draws on a second thread, so the rest of the PS2 keeps going while it does (anything
that looks at its memory waits for the drawing first, so the result is the same either way).
`GS2_GS_THREAD=0` draws on the same thread instead.

A recompiler (turning PS2 code into PC code, for speed) is being built, step by step, and only
counts once it's checked to do exactly what the normal way does. So far there are its blocks:
`GS2_JIT=1` runs the EE a block at a time (still interpreting each instruction), and
`cargo run --release --example lockstep -- STEPS [MEM_EVERY] [DISC]` runs a machine in blocks
next to one going a step at a time, comparing them after every block. Without `GS2_JIT=1`
nothing changes.

If GS2 hits a bug in itself (a Rust panic, on the main thread or the GS's drawing thread), it
doesn't just crash: it saves the memory card straight away to a separate rescue file beside
it, `slot1.ps2.rescue-YYYYMMDD-HHMMSS.ps2` (local time, UTC with a Z after it off Windows; `-2`,
`-3`... if that name's taken),
and never over the card file, which is left exactly as it was before the run (the card in
memory may be in the middle of a save, and the old card file is known to be good). A
`--video` or `--wav` being made is finished with what there is so far. Then it says what went
wrong and where, where the rescue card is, and stops with exit code 3. To carry on with the
rescued saves, use `--memcard` with the rescue file. (GS2 has no save states yet; when it
does, an emergency save state goes in its own file too: see `src/rescue.rs`.) The normal save
at the end is written beside the card first and then put in its place, so it's never half
written either.

| Exit code | Meaning |
| --- | --- |
| 0 | ran all the instructions |
| 1 | the PS2 hit something GS2 can't do yet |
| 2 | a problem with what was asked (a file, an option) |
| 3 | GS2 hit a bug in itself and stopped safely (memory card in a rescue file, see above) |

Without the window, GS2 runs in the terminal. When it's done it says how far the BIOS got: where both CPUs
are, how many instructions ran, the state of the SIF and the handshake, the hardware registers
touched most, and everything both CPUs printed on their debug outputs. With the SCPH-30001 BIOS
(v1.10) and `--steps 500000000`, the EE says:

```
# Initialize memory (rev:3.42, ctm:393Mhz, cpuclk:295Mhz )
# Total accessable memory size: 32 MB (B:2:8:0) (342:2:7c30)
...
# Initialize Done.

EE DECI2 Manager version 0.06 May 11 2000 18:08:48
  CPUID=2e20, BoardID=0, ROMGEN=2000-0727, 32M
...
# Restart Without Memory Clear Done.
```

and the IOP says (shortened):

```
PlayStation 2 ======== Hard reset boot
 ROMGEN=2000-0727, IOP info (CPUID=1f, CACH_CONFIG=1edd8, 2MB, IOP mode)
 <20000727-013725,ROMconf,PS20110AC20000727.bin:12608>

IOP Realtime Kernel Ver.0.9.1
    Copyright 1999 (C) Sony Computer Entertainment Inc.
Reboot service module.(99/11/10)
cdvd driver module version 0.1.1 (C)SCEI
Load File service.(99/11/05)
Multi Threaded Fileio module.(99/11/15)
iop heap service (99/11/03)
loadelf: fname rom0:OSDSYS secname all
...
Loaded, rom0:OSDSYS
start address 0x100008
Get Reboot Request From EE
...
PlayStation 2 ======== Update reboot complete
cdvdman Init
clearspu: completed
Pad driver. for OSD (2000/07/19 23:52) 392, 128
...
open name rom0:FONTM flag 1 data 48278
open fd = 2
...                                   (about 80 files: fonts, sounds, textures, icons)
open name rom0:TZLIST flag 1 data 48278
open fd = 2
...
open name rom1:DVDID flag 1 data 48278
open fd = -6
```

### How far the boot gets

1. The EE runs all of its own start-up (about 30 million instructions) and starts asking the IOP
   whether it's ready (`SBUS_SMFLG`).
2. Meanwhile the IOP boots from the same ROM (it tells itself apart from the EE by its PRId,
   0x1F), sets up its hardware, starts its kernel and loads its modules from the ROM.
3. The handshake, with nothing faked: the EE hands the IOP its buffer address (MSCOM) and sets
   MSFLG 0x10000; the IOP sets SMFLG 0x10000 ("SIF ready") and 0x20000 ("SIF commands ready");
   from then on they talk with SIF DMA (EE channels 5/6, IOP channels 9/10).
4. The EE asks the IOP to load OSDSYS (the menu program) from the ROM; about 300 KB come over
   SIF0 and the EE jumps to it. OSDSYS asks the IOP to reboot with its own set of modules
   (sound, pads, the disc drive...), which it does.
5. OSDSYS reads about 2 MB of files from the ROM through the IOP's file server (fonts, sounds,
   textures, icons, the time zone list), sets up sound (sending its boot sounds to the SPU2), and looks for the DVD player ROM (rom1),
   which isn't there.
6. After about 270 million EE instructions (0.9 seconds of PS2 time) it starts its boot
   animation: VU0 "macro mode" maths (COP2), 7 microprograms uploaded to VU1 through VIF1 (MPG)
   and started there, and every frame sent to the GS through the GIF, mostly as VIF1 DIRECT
   packets over DMA channel 1 (about 1.8 million quadwords and 80,000 GS packets by 1 billion
   instructions). Between frames the EE sits in the kernel's idle loop waiting for VBLANK.
   The GS draws it all into a 640x448 interlaced frame buffer (display circuit 2): by about
   800 million instructions the words "Sony Computer Entertainment" have faded in over the
   cloud and the cubes.

### How far a game gets (GTA III, fast boot)

Fast boot waits for the kernel to start its first user program (OSDSYS) and starts the disc's
program instead, the one SYSTEM.CNF's `BOOT2` line names (read with GS2's own ISO 9660 reader),
just as the menu would after its animation. From there it's all the game and the BIOS:

1. GTA III's program asks the IOP to reboot from the disc's IOP image: the IOP's CDVD driver
   reads it with N commands (ReadCd), the drive spins up (a third of a second), seeks and hands
   over sectors at the disc's speed through IOP DMA channel 3, ending each read with IRQ 2.
   The disc's own IOP kernel (version 2.1) starts.
2. It loads SIO2MAN, PADMAN, LIBSD, SDRDRV, MCMAN and MCSERV from `cdrom0:\SYSTEM\`.
3. The sound library starts up the SPU2 (waiting for its STATX to show the DMA mode) and keys
   every voice on once.
4. About 360 million instructions in, the game starts its intro movie. The EE reads the
   MPEG-2 headers with the IPU's FDEC/VDEC, has it decode each macroblock with BDEC (into
   scratchpad, through DMA channels 4 and 3), does the motion compensation itself, then has
   the IPU turn whole frames into RGB with CSC, which it sends to the GS. The display comes on
   at about 450 million: a green grid, "RAM OK / ROM OK", then the Rockstar Games logo.
   (The game waits for each VBLANK by reading INTC_STAT in a loop with interrupts on, which
   only works because a real EE takes an interrupt a few cycles late.)
5. When the first movie ends (about 4.45 billion instructions), the game asks the sound
   driver (SDRDRV, over SIF RPC) to change streams and yields until the answer comes back.
   The answer arrives while the EE has interrupts off; the EE takes the waiting DMA interrupt
   the moment they come back on, restarts its SIF channel and carries on. "Rockstar Games
   Presents" follows (about 5 billion), then the Grand Theft Auto III logo movie (about 8
   billion), with the pad polled about once a frame.

Without fast boot it goes the way a PS2 does with the disc in at power on: the Sony Computer
Entertainment animation, then OSDSYS sees a PS2 DVD (it reads the drive's disc type register
straight from the EE), prints `ExecutePs2GameDisk`, has the drive read the disc's key and
reads SYSTEM.CNF, checks the program name the key gives matches `BOOT2` (see CLEANROOM.md and
`disc_key` in `src/iop/cdvd.rs`), starts `rom0:PS2LOGO` (the "PlayStation 2" logo, which it reads off the disc with the drive
unscrambling it), which
starts the game. Its first module comes off the disc about 3.5 billion instructions in, and
from there it's the same as with fast boot.

The IOP's text is collected by watching its modules call IOMAN's `write` to stdout (and the
kernel's `Kprintf`) through their import tables: that's the same text a PS2 development kit
shows on its TTY. See `src/iop/tty.rs`.

## Tests

```
cargo test
```

The CPU tests hand-assemble a few instructions each and check the answers:

- EE: delay slots, branch likely, 128-bit LQ/SQ, sign extension, unaligned loads and stores,
  MULT/DIV and their odd cases, the second multiplier (MULT1/DIV1), MMI instructions,
  exceptions, the FPU's non-IEEE rounding.
- EE TLB: even/odd pages, big pages, refill vs. common vector (and inside a handler), TLBL vs.
  TLBS, BadVAddr/Context/EntryHi on a miss, invalid and read-only pages, the scratchpad entry,
  ERL, ASIDs, TLBWR between Wired and 47.
- IOP: the load delay slot (and what beats it: a write in the slot, a second load), LWL/LWR
  merging with a load still in flight, SWL/SWR, branch delay slots, BLTZAL linking when it
  doesn't branch, divide by zero, exceptions in delay slots, the BIOS exception vector and RFE,
  interrupts through I_STAT/I_MASK/I_CTRL, cache isolation, the IOP's memory map, PRId.
- IOP hardware: timers (targets, wrapping, one-shot, dividers), the DMA interrupt flags, VBLANK,
  SIO2 with nothing plugged in and with the controller (its answer, a multitap check and an
  empty memory card slot getting nothing back), the printf listener.
- The DualShock 2: buttons in digital mode, config mode, switching to analog and to
  pressure-sensitive buttons.
- SIF: the flag registers' set/clear rules, a block from EE to IOP and from IOP to EE through
  the real DMA channels (with the quadword padding), and a block bigger than the FIFO.
- VU (VU0 and VU1): the VU's own float rules (no infinities or denormals, chopping, the adder's
  one guard bit, MADD rounding twice, the overflow/underflow/sticky flags), every upper and lower
  instruction, the EFU's series (ESIN, EATAN, EEXP...), the micro-mode pipeline (FMAC latency 4
  with per-field stalls, flags showing up 4 cycles later, Q after 7/13 cycles, integer load and
  branch hazards, the I/E/D/T/M bits), VU0's window onto VU1's registers, and macro mode from
  the EE (QMFC2/QMTC2 interlocks, VCALLMS, BC2x).
- VIF and GIF: every VIFcode (UNPACK in every format with masks, modes and the cycle register,
  MPG, MSCAL/MSCNT with VIF1's double buffer, DIRECT), GIFtag parsing in all three formats, the
  GIF's paths taking turns (PATH3 masking, VIF1 waiting for the GIF, XGKICK waiting and wrapping).
- CDVD: S commands answering a byte at a time (mechacon version, the clock in BCD with a leap
  day and a new year rolling over, config records written and read back), reads spinning up then
  taking a sector's time each (ReadDvd's 2064-byte blocks with their header), the sticky status,
  the disc type by size.
- SPU2: ADPCM decoding by shift and filter (shifts 13-15, saturation, the history carried from
  block to block); the gaussian interpolation's weights; the reverb resampling filter's gain; a
  voice playing through its blocks to an end flag (ENDX, ENVX 0) or looping back to its loop
  start (which the flag sets, unless LSAX was written after key on, but not within 4 samples of
  it); the pitch counter topping out at 0x4000; envelope and volume slide steps (linear,
  exponential, frozen); direct, negative and sliding volumes; the data port and DMA filling sound
  memory at TSA with their timing and STATX; interrupts by address (including the pointer left
  after a transfer); mixing through VMIX/MMIX into the output areas and out through core 1; the
  sound data input at BVOL; AutoDMA filling the half of the input area that isn't playing; the
  WAV header.
- Memory cards: the card's commands (specs, terminator, setting the page, reading, writing,
  erasing a block), a card image saved and loaded again; SIO2 transfers waiting for their bytes,
  DMA blocks, the controller in port 1 answering and an empty port 2.
- GS: where each format puts a pixel (checked against the manual's own conversion tables for
  8- and 4-bit), writes only changing their own bits, sprites' and triangles' edges (two
  triangles sharing an edge draw every pixel exactly once), strips, fans and XYZ3, Gouraud
  shading, the depth test, the alpha test's fail modes, the frame mask, a 4-bit texture through
  a CLUT, transfers in 32/24/4-bit and local to local, the GIF's PACKED conversions (Q from ST,
  XYZF2's Z and F, ADC, A+D), SIGNAL/FINISH/VSYNC and IMR, and the picture from a display
  circuit. A PNG writer (CRC-32 and Adler-32 checked against known values).
- IPU: every VLC table is prefix-free (and the DCT tables use every code they should), FDEC
  peeks without using bits, VDEC's results (length and value), a command waiting for its data,
  BDEC on an intra macroblock (DC prediction from block to block, where each block lands,
  finding the start code after it) and a non-intra one (coded block pattern, the first
  coefficient's short code), IDEC on a two-macroblock slice (a new quantiser, colour
  conversion), CSC to RGB16, SETVQ and PACK to 4-bit indexes, the alpha thresholds.
- ISO 9660 and ELF: finding files in directories, SYSTEM.CNF's BOOT2, an ELF's loadable pieces.
- EE DMAC: a bus clock per quadword and per tag, every chain tag (CALL/RET nesting, TIE, chains
  started with QWC), slice channels taking turns, a busy VIF filling its FIFO and holding its
  channel, scratchpad transfers (normal, interleaved, destination chain), the MFIFO ring (running
  empty, wrapping), stall control, D_STAT's clear/flip rules, D_PCR and CPCOND0, stop/restart.

Four more tests boot the real BIOS: the EE's start-up, the IOP's start-up and the handshake
(checking the SBUS registers and the IOP's own text), OSDSYS loading its files through the IOP,
and OSDSYS's boot animation running on VU0, VU1, VIF1, the GIF and the GS for a billion
instructions (checking the words "Sony Computer Entertainment" are on the screen).
`tests/autotests.rs` runs unknownbrackets' ps2autotests (test programs with the output a real PS2
gives) when `GS2_AUTOTESTS` points at them, with a TTY like ps2link's attached (`Iop::host_tty`:
the BIOS's own TTY says it wrote nothing, and the IOP's file service then drops most of an EE
program's `printf`): 77 of the 78 pass. The one left, `vu/lower/efu` (EATAN of 0), needs
measurements from a real PS2 to get right.
`tests/sound.rs` boots it twice at once with `--wav`, checks both runs made exactly the same
sound, silent until the boot animation and then the boot sound; it also fast-boots GTA III (if
it's there) and checks its intro movie's sound comes out through core 0's AutoDMA input.
They skip themselves if there's no BIOS. Two more (`tests/disc.rs`) need GTA III, an image of
it in `~/Games/PS2` (or one named by `GS2_DISC`): one fast-boots it and checks the game reboots
the IOP from the disc, loads its drivers, and plays its intro movie (checking the picture for
the movie's green lines); the other boots it through the whole BIOS, without fast boot, until
the game loads its first module from the disc.

## What's there so far

| Part | What it is | State |
| --- | --- | --- |
| EE core | Toshiba/Sony R5900 (MIPS III + some MIPS IV, 128-bit registers), 294.912 MHz | Integer instructions, the common MMI ones, COP0, exceptions and interrupts |
| FPU | The EE's float unit (not quite IEEE: no infinity, chops instead of rounding) | The BIOS's start-up ones |
| VU0, VU1 | The two vector units (VU0 also as the EE's "COP2") | Done: every instruction, micro mode with the real pipeline timing, macro mode (no pipeline timing yet) |
| VIF0, VIF1 | Unpack data into the VUs' memories and start their programs | Every VIFcode; finish at once (no stalls yet), VIF1 can't read back from the GS yet |
| GIF | The way into the GS (PATH1/2/3) | Path arbitration (a path keeps the GIF until its packet's EOP), MSKPATH3/M3R, XGKICK wrapping; PACKED/REGLIST/IMAGE unpacked into GS register writes |
| EE DMAC | 10 channels | All of them, with timing: a quadword per bus clock, 8-quadword slices for VIF/GIF/IPU, bursts for SIF/scratchpad, source and destination chains, interleave, MFIFO, stall control, D_PCR, BC0F/BC0T. Devices that can't take more make their channel wait. (SIF2 isn't there: what's sent to it is dropped) |
| Memory, TLB | 32 MB RAM, 4 MB BIOS, 16 KB scratchpad; the EE's 48-entry TLB | Done: every page size, ASIDs, the scratchpad entry, refill/invalid/modified exceptions, TLBWR's Random, ERL |
| Timers, INTC, RAM setup | The bits of hardware the BIOS sets up first | Working enough for the BIOS (+ VBLANK interrupts) |
| IOP core | LSI R3000A (MIPS I, the PS1's CPU), 36.864 MHz: one instruction for every 8 of the EE's | Done: every MIPS I instruction, load delays, COP0, exceptions, interrupts |
| IOP memory | 2 MB RAM, 1 KB scratchpad, the same BIOS ROM | Done |
| IOP INTC, timers | I_STAT/I_MASK/I_CTRL, 6 timers (3 x 16-bit, 3 x 32-bit) | Done (timer gates not yet) |
| IOP DMA | 13 channels | Registers and interrupts; SIF0/SIF1/OTC/CDVD/SPU2 really move data, the rest finish at once |
| SIF | SBUS registers + SIF0/SIF1 DMA between EE and IOP | Done (SIF2 not yet) |
| SIO2 | Controllers and memory cards | Transfers run each SEND3 command against its port's device once its bytes are there; RECV1 says whether anything answered. A DualShock 2 in port 0 (digital, analog and pressure modes, config commands 0x40-0x4F); an 8 MB memory card in slot 1 (see below); no multitap yet |
| Memory cards | 8 MB of flash, 528-byte pages | The card's commands (0x11-0x43, 0x81/0x82), kept as a raw image file in `~/.gs2/memcards/`. Not there: MagicGate (the card's copy protection: undocumented, and the BIOS doesn't accept the card without it), formatting a new card |
| CDVD | The disc drive and its "mechacon" | N commands with timing (spin-up, seeks, a sector at a time at 4x DVD / 24x CD speed), IRQ 2, IOP DMA channel 3; S commands (clock, config areas, mechacon version); ISO disc images. No tray, no audio CDs, no MagicGate |
| SPU2 | Sound: two cores of 24 voices, 2 MB of sound memory, 48 kHz | Registers, sound memory, the data port, DMA (channels 4 and 7) with timing, AutoDMA, interrupts by address (IRQ 9), STATX; voices: ADPCM with loop flags and LSAX, 4-point gaussian interpolation, pitch and pitch modulation, noise, the ADSR envelope and volume slides; mixing (VMIX, MMIX, the sound data input at BVOL, core 0 into core 1 at AVOL, master volume) and the output areas in memory; the reverb (its work area, all its registers, at 24 kHz through the hardware's resampling filter, EVOL); the sound out (`--wav`). Not there: the S/PDIF bypass and core 1's 32-bit input (they only change the digital output) |
| USB, DEV9 | ... | Stubs that look idle |
| GS | Drawing: 4 MB of its own memory, two drawing contexts, the display circuits | Every memory format's layout (32/24/16/16S, 8/4-bit and their H/HL/HH forms, the Z formats), image transfers host to local and local to local, points/lines/triangles/strips/fans/sprites with the top-left rule, Gouraud shading, textures (all formats, CLUT with CSM1/CSM2/CSA, TEXA, wrap modes, bilinear), TFX, fog, alpha/destination-alpha/depth tests, blending, PABE, FBA, dithering, FBMSK/ZMSK, SCANMSK, SIGNAL/FINISH/LABEL and VSYNC interrupts, the picture from display circuit 1 or 2. Not yet: mipmapping, antialiasing, local-to-host transfers, the two circuits blended, HSYNC |
| IPU | MPEG-1/2 decoding | All ten commands: BCLR, IDEC (a slice to RGB), BDEC (a macroblock to RAW16, intra or not, frame or field DCT), VDEC (address increment, macroblock types for I/P/B/D pictures, motion codes, dual-prime vectors), FDEC, SETIQ, SETVQ, CSC, PACK (RGB16 or 4-bit indexes by vector quantisation), SETTH; VLC tables from ISO 13818-2 (both DCT tables, escapes in both MPEG-1 and MPEG-2 form), inverse quantisation with mismatch control (or MPEG-1's oddification), the alternate scan, non-linear quantiser scale, an exact floating-point inverse DCT, the manual's integer colour conversion, dither and alpha thresholds; IPU_BP/IPU_TOP, start code (SCD) and error (ECD) flags, the interrupt. A command short of data waits for DMA. Not yet: the time commands take |

What's different about the PS2's IOP compared with a PS1 (all in `src/iop/`): PRId says 0x1F;
there's no GTE; three extra 32-bit timers; six extra DMA channels (SIF0/1, SPU2 core 1, DEV9,
SIO2) with their own DPCR2/DICR2 and the DMACEN/DMACINTEN switches; I_CTRL in front of the
interrupts (reading it turns them off); SIO2 instead of the PS1's SIO0; the SIF. PS1 mode isn't
emulated: GS2's IOP is always in PS2 mode.

## What's next

The parts still to build, in order:

| # | Part | Why |
| --- | --- | --- |
| ~~1~~ | ~~VU0 macro mode, VU1, VIF, GIF packets~~ | Done: OSDSYS's boot animation runs on them |
| ~~2~~ | ~~DMAC, properly~~ | Done: every channel, with timing, stalls, MFIFO and the interrupts games wait on |
| ~~3~~ | ~~EE TLB~~ | Done: the kernel's mappings (and OSDSYS's 0xFFFFxxxx ones) really go through it |
| ~~4~~ | ~~CDVD drive + disc images~~ | Done: GTA III fast-boots and loads its IOP modules from the disc |
| ~~5~~ | ~~GS~~ | Done: OSDSYS's boot animation is drawn |
| ~~6~~ | ~~IOP reboot with the game's modules~~ | Done: GTA III's IOPRP image and modules |
| ~~6b~~ | ~~SPU2 (registers, memory, DMA, IRQ)~~ | Done (the mixing and sound out come with item 8) |
| ~~6c~~ | ~~IPU~~ | Done: GTA III's intro movie plays |
| 7 | SIF RPC under load + CDVD streaming | Open-world games stream their worlds and music from the disc all the time |
| ~~8~~ | ~~SPU2 + ADPCM streaming~~ | Done: the whole chip, and the sound out |
| 10 | ~~Pads~~, then memory cards | A DualShock 2 is done; memory cards need MagicGate |
| 11 | Cycle timing on both CPUs | Many games are sensitive to EE/IOP/VU timing |

## How it's made

**Samuel is the author.** fROM0 and everything in it are his ideas: which consoles to build and in what order, the rules (every accuracy test must pass, a clean-room BIOS, no ROMs in the repo, sharp pixels, own-view netplay), the features, and the design. He reviews the results and catches the bugs.

The code is written with **[Claude Code](https://claude.com/claude-code)** (AI coding agents) working under his rules. A change only lands when the full test suite passes in a clean copy of the code. For the whole mission, see the **[fROM0 README](https://github.com/SamuelArther/fROM0#readme)**.

## License

**GPL-3.0** (see [LICENSE](LICENSE)). You're free to use, study, share and change it. If you share a version built on it, it has to stay under the GPL with its full source code, and it has to keep the "© fROM0, Samuel Arther 2026" copyright. Nobody can turn it into a closed-source product or pass it off as their own.

---

© fROM0, Samuel Arther 2026

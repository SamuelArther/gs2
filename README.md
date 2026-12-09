# GS2

**GS2**: a from-scratch PlayStation 2 emulator by Samuel, named after the PS2's Graphics
Synthesizer. Part of the same family as [Sprite0](https://github.com/SamuelArther/Sprite0) (NES),
Mode7 (SNES), PSXP (PS1) and NUS0 (N64).

> Status: work in progress. Just the start: the EE's CPU runs the real BIOS through all of its own
> start-up, then waits for the IOP (the PS2's second CPU), which GS2 doesn't have yet.
> No picture, no sound.

## The goal

The same rules as the rest of the family: our own code, written from public hardware
documentation, and accuracy proven by tests.

## Running it

GS2 needs a PS2 BIOS. It doesn't come with one: use the one from your own PS2. Put it in
`~/.gs2/bios/` (any 4 MB BIOS dump in there is found by itself), or name it with `--bios`.

```
cargo build --release
gs2                         boot the BIOS in ~/.gs2/bios/ for 50 million instructions
gs2 --bios FILE             boot that BIOS instead
gs2 --steps N               run N instructions
gs2 --steps 100 --trace     print every instruction as it runs
```

GS2 runs in the terminal only. When it's done it says how far the BIOS got: where the CPU is,
how many instructions ran, the last hardware register it touched, and anything the BIOS printed
on its debug output. With the SCPH-30001 BIOS (v1.10) that's:

```
# Initialize memory (rev:3.42, ctm:393Mhz, cpuclk:295Mhz )
# Total accessable memory size: 32 MB (B:2:8:0) (342:2:7c30)
# TLB spad=0 kernel=1:12 default=13:30 extended=31:38
# Initialize Start.
# Initialize GS ...
...
# Initialize Done.

EE DECI2 Manager version 0.06 May 11 2000 18:08:48
  CPUID=2e20, BoardID=0, ROMGEN=2000-0727, 32M
```

and then it sits waiting for the IOP to say hello (it keeps reading `SBUS_SMFLG`, 0x1000F230).

## Tests

```
cargo test
```

The CPU tests hand-assemble a few instructions each and check the answers: delay slots, branch
likely, 128-bit LQ/SQ, sign extension, unaligned loads and stores, MULT/DIV and their odd cases,
the second multiplier (MULT1/DIV1), MMI instructions, exceptions, the FPU's non-IEEE rounding.
One more test boots the real BIOS up to the IOP handshake; it skips itself if there's no BIOS.

## What's there so far

| Part | What it is | State |
| --- | --- | --- |
| EE core | Toshiba/Sony R5900 (MIPS III + some MIPS IV, 128-bit registers), 294.912 MHz | Integer instructions, the common MMI ones, COP0, exceptions and interrupts |
| FPU | The EE's float unit (not quite IEEE: no infinity, chops instead of rounding) | The BIOS's start-up ones |
| VU0 | Vector unit 0, as "COP2" | Moving registers in and out, a handful of instructions |
| Memory | 32 MB RAM, 4 MB BIOS, 16 KB scratchpad | Done (no TLB yet: the kernel's usual layout is built in) |
| Timers, INTC, RAM setup | The bits of hardware the BIOS sets up first | Working enough for the BIOS |
| DMA, GIF, VIF, IPU, SIF | Everything that moves data around | Remembered but not doing anything yet |

## What's next

| Part | What it is |
| --- | --- |
| IOP | The PS2's second CPU, a PS1 CPU (MIPS R3000A). Next up: the BIOS is waiting for it |
| SIF | How the EE and IOP talk to each other (DMA channels 5 and 6) |
| DMAC | The DMA controller, properly |
| GS | The Graphics Synthesizer: draws everything |
| VU0/VU1 | The vector units, properly |
| SPU2, CDVD, pads, memory cards | Sound, the disc drive, controllers, saves |

## License

Not decided yet.

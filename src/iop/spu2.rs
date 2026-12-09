//! The SPU2: the PS2's sound chip. Two cores, each with 24 voices, sharing 2 MB of sound memory
//! (addressed in 16-bit words), making 48,000 stereo samples a second.
//!
//! Each core: its voices play ADPCM sound from memory (or the noise generator) at their pitch,
//! through an ADSR envelope and a left/right volume; the voices are mixed (by the VMIX
//! switches) into dry and wet sums; the sound data input (MEMIN, fed by AutoDMA) joins in at
//! BVOL; the wet sum goes through the effect (reverb) unit; and MMIX picks what goes out, at the
//! master volume. Core 0's output goes into core 1 (its "external input", at AVOL), and core 1's
//! output is what the PS2 plays.
//!
//! Sources:
//! - Sony's "SPU2 Overview" manual (v6.0): the cores, sound memory layout (input/output
//!   areas), the waveform block format and loop flags, pitch, envelope parameters, volume
//!   modes, KON/KOF/ENDX, mixing and MMIX bits, the effect work area, interrupts by address and
//!   where a transfer leaves its pointer, the register fields.
//! - psx-spx (the PS1's SPU, which the SPU2's cores extend): the ADPCM decoding formula and
//!   filter table, the gaussian interpolation and its table, the pitch counter and pitch
//!   modulation, the envelope/volume sweep step rules, the noise generator, ATTR/STATX bits, the
//!   reverb formula and its 39-tap resampling filter, the memory timing (768 clocks per sample).
//! - ps2tek: the register map's outline and AutoDMA (ADMAS bits, MEMIN halves, block layout).
//! - ps2sdk's public headers: every register's offset (spu2_mmio_hwport.h, spu2regs.h) and
//!   the ATTR bit names (libsd-common.h).
//! Anything none of these say is marked "(GS2's choice)", and was checked against the real
//! BIOS and games running on it.

use std::collections::VecDeque;

/// Samples a second (Sony: 1 Ts = 1/48000 s).
pub const SAMPLE_RATE: u32 = 48_000;
/// IOP clocks per sample: 36.864 MHz / 48 kHz.
const CLOCKS_PER_SAMPLE: u32 = 768;
/// Sound memory, in 16-bit words (2 MB).
const RAM_WORDS: usize = 1 << 20;
const ADDR_MASK: u32 = (RAM_WORDS - 1) as u32;
/// IOP clocks to move `n` 16-bit words by DMA or the data port: psx-spx's DMA transfer rates
/// give the SPU channel 0x420 clocks per 0x100 32-bit words.
fn transfer_clocks(n: usize) -> u64 {
    (n as u64 * 0x420 / 0x200).max(1)
}

/// ATTR bits (ps2sdk libsd-common.h, psx-spx). Bit 15 is psx-spx's "SPU Soft Reset (0=Reset/
/// KeyOff, 1=Normal)".
const ATTR_ON: u16 = 1 << 15;
const ATTR_EFFECTS: u16 = 1 << 7;
const ATTR_IRQ: u16 = 1 << 6;
/// ATTR bits 4-5: the transfer mode (1 = data port writes, 2 = DMA write, 3 = DMA read).
const ATTR_MODE: u16 = 3 << 4;

/// STATX bits (psx-spx's SPUSTAT): 0-5 the mode (ATTR bits 0-5), 6 interrupt, 7 DMA request
/// ("same as SPUCNT.Bit5": ATTR's DMA modes), 8 DMA write request, 9 DMA read request, 10
/// transfer busy.
const STATX_IRQ: u16 = 1 << 6;
const STATX_DMA: u16 = 1 << 7;
const STATX_DMA_WRITE: u16 = 1 << 8;
const STATX_DMA_READ: u16 = 1 << 9;
const STATX_BUSY: u16 = 1 << 10;

/// The ADPCM prediction filters (psx-spx: SPU-ADPCM has five). Filters 5-7 aren't
/// documented: (GS2's choice) they predict nothing, like filter 0.
const FILTER_POS: [i32; 8] = [0, 60, 115, 98, 122, 0, 0, 0];
const FILTER_NEG: [i32; 8] = [0, 0, -52, -55, -60, 0, 0, 0];

/// The gaussian interpolation table (psx-spx, "4-Point Gaussian Interpolation").
const GAUSS: [i32; 512] = [
    -1, -1, -1, -1, -1, -1, -1, -1,
    -1, -1, -1, -1, -1, -1, -1, -1,
    0, 0, 0, 0, 0, 0, 0, 1,
    1, 1, 1, 2, 2, 2, 3, 3,
    3, 4, 4, 5, 5, 6, 7, 7,
    8, 9, 9, 10, 11, 12, 13, 14,
    15, 16, 17, 18, 19, 21, 22, 24,
    25, 27, 28, 30, 32, 33, 35, 37,
    39, 41, 44, 46, 48, 51, 53, 56,
    58, 61, 64, 67, 70, 73, 77, 80,
    84, 87, 91, 95, 99, 103, 107, 111,
    116, 120, 125, 130, 135, 140, 145, 150,
    156, 161, 167, 173, 179, 186, 192, 199,
    205, 212, 219, 227, 234, 242, 250, 257,
    266, 274, 283, 291, 300, 309, 319, 328,
    338, 348, 358, 369, 379, 390, 401, 412,
    424, 436, 448, 460, 473, 485, 498, 512,
    525, 539, 553, 567, 582, 597, 612, 627,
    643, 659, 675, 692, 708, 726, 743, 761,
    779, 797, 816, 835, 854, 874, 894, 914,
    935, 956, 977, 999, 1020, 1043, 1066, 1089,
    1112, 1136, 1160, 1184, 1209, 1234, 1260, 1286,
    1312, 1339, 1366, 1394, 1422, 1450, 1479, 1508,
    1537, 1567, 1598, 1628, 1660, 1691, 1723, 1756,
    1789, 1822, 1856, 1890, 1924, 1959, 1995, 2031,
    2067, 2104, 2141, 2179, 2217, 2256, 2295, 2334,
    2374, 2415, 2456, 2497, 2539, 2582, 2624, 2668,
    2712, 2756, 2801, 2846, 2892, 2938, 2985, 3032,
    3079, 3128, 3176, 3225, 3275, 3325, 3376, 3427,
    3479, 3531, 3584, 3637, 3691, 3745, 3799, 3855,
    3910, 3967, 4023, 4081, 4138, 4197, 4255, 4315,
    4374, 4435, 4495, 4557, 4619, 4681, 4744, 4807,
    4871, 4935, 5000, 5065, 5131, 5197, 5264, 5332,
    5399, 5468, 5536, 5606, 5676, 5746, 5817, 5888,
    5959, 6032, 6104, 6177, 6251, 6325, 6400, 6475,
    6550, 6626, 6702, 6779, 6856, 6934, 7012, 7091,
    7170, 7249, 7329, 7409, 7490, 7571, 7653, 7735,
    7817, 7900, 7983, 8066, 8150, 8234, 8319, 8404,
    8489, 8575, 8661, 8748, 8834, 8922, 9009, 9097,
    9185, 9273, 9362, 9451, 9541, 9630, 9720, 9811,
    9901, 9992, 10083, 10174, 10266, 10358, 10450, 10542,
    10635, 10727, 10820, 10913, 11007, 11100, 11194, 11288,
    11382, 11476, 11571, 11665, 11760, 11855, 11950, 12045,
    12140, 12236, 12331, 12427, 12522, 12618, 12714, 12809,
    12905, 13001, 13097, 13193, 13289, 13385, 13481, 13577,
    13673, 13769, 13865, 13961, 14056, 14152, 14248, 14343,
    14439, 14534, 14630, 14725, 14820, 14915, 15010, 15104,
    15199, 15293, 15387, 15481, 15575, 15669, 15762, 15855,
    15948, 16041, 16133, 16226, 16317, 16409, 16500, 16592,
    16682, 16773, 16863, 16953, 17042, 17131, 17220, 17308,
    17396, 17484, 17571, 17658, 17744, 17830, 17916, 18001,
    18086, 18170, 18254, 18337, 18420, 18502, 18584, 18665,
    18746, 18826, 18905, 18985, 19063, 19141, 19219, 19295,
    19372, 19447, 19522, 19597, 19671, 19744, 19816, 19888,
    19959, 20030, 20100, 20169, 20238, 20306, 20373, 20439,
    20505, 20570, 20634, 20698, 20760, 20822, 20884, 20944,
    21004, 21063, 21121, 21178, 21235, 21290, 21345, 21399,
    21452, 21505, 21556, 21607, 21657, 21706, 21754, 21801,
    21848, 21893, 21938, 21982, 22025, 22066, 22107, 22148,
    22187, 22225, 22262, 22299, 22334, 22369, 22402, 22435,
    22467, 22498, 22527, 22556, 22584, 22611, 22637, 22662,
    22686, 22709, 22731, 22752, 22772, 22791, 22809, 22826,
    22842, 22857, 22872, 22885, 22897, 22908, 22918, 22927,
    22935, 22942, 22948, 22953, 22957, 22960, 22962, 22963,
];

/// The reverb's resampling filter (psx-spx, "Reverb Buffer Resampling").
const FIR: [i32; 39] = [-1, 0, 2, 0, -10, 0, 35, 0, -103, 0, 266, 0, -616, 0, 1332, 0, -2960, 0, 10246, 16384, 10246, 0, -2960, 0, 1332, 0, -616, 0, 266, 0, -103, 0, 35, 0, -10, 0, 2, 0, -1];

/// Where things are in sound memory (Sony's manual, "Sound Data Output Processing" and
/// "Sound Data Input Area").
const MEMIN: [u32; 2] = [0x2000, 0x2400];
/// Per core: voice 1, voice 3, dry L, dry R, wet L, wet R output areas.
const OUT_VOICE1: [u32; 2] = [0x0400, 0x0C00];
const OUT_VOICE3: [u32; 2] = [0x0600, 0x0E00];
const OUT_MIX: [u32; 2] = [0x1000, 0x1800];
/// Core 1's copy of core 0's output (its "external input").
const OUT_SIN: u32 = 0x0800;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum Phase {
    Attack,
    Decay,
    Sustain,
    Release,
    #[default]
    Off,
}

/// One step of an envelope or volume slide, as psx-spx describes it ("Envelope Operation
/// depending on Shift/Step/Mode/Direction"). `rate` is 7 bits: the shift (bits 2-6) and the
/// step (bits 0-1). `frozen` rates never move.
fn slide(level: i32, counter: &mut u32, rate: u32, exp: bool, decrease: bool, negative: bool, frozen: bool) -> i32 {
    let shift = (rate >> 2) as i32;
    let step_value = (rate & 3) as i32;
    let mut step = 7 - step_value;
    if decrease ^ negative { step = !step; }
    step <<= (11 - shift).max(0);
    let mut inc: u32 = 0x8000 >> (shift - 11).max(0).min(31);
    if exp && !decrease && level > 0x6000 {
        if shift < 10 {
            step >>= 2;
        } else if shift >= 11 {
            inc >>= 2;
        } else {
            step >>= 1;
            inc >>= 1;
        }
    } else if exp && decrease {
        step = step * level >> 15;
    }
    if frozen { return level; }
    inc = inc.max(1);
    *counter += inc;
    if *counter & 0x8000 == 0 { return level; }
    *counter -= 0x8000;
    let l = level + step;
    if !decrease {
        l.clamp(-0x8000, 0x7FFF)
    } else if negative {
        l.clamp(-0x8000, 0)
    } else {
        l
    }
}

/// A volume register (VOLL/VOLR, MVOLL/MVOLR): direct, or sliding (Sony's manual, "VOLL/VOLR").
#[derive(Clone, Copy, Default)]
struct Volume {
    raw: u16,
    level: i32,
    counter: u32,
}

impl Volume {
    /// Once a sample.
    fn update(&mut self) {
        let r = self.raw;
        if r & 0x8000 == 0 {
            // bits 0-14 are the volume / 2, signed
            self.level = ((r << 1) as i16) as i32;
            return;
        }
        let rate = (r & 0x7F) as u32;
        let (exp, decrease, negative) = (r & 0x4000 != 0, r & 0x2000 != 0, r & 0x1000 != 0);
        let l = slide(self.level, &mut self.counter, rate, exp, decrease, negative, rate == 0x7F);
        self.level = if decrease && !negative { l.max(0) } else { l };
    }
}

#[derive(Clone, Copy, Default)]
struct Voice {
    vol: [Volume; 2],
    pitch: u16,
    adsr1: u16,
    adsr2: u16,
    phase: Phase,
    env: i32,
    env_counter: u32,
    ssa: u32,
    lsax: u32,
    /// LSAX was written after key on: the loop start flags don't change it
    lsax_written: bool,
    /// the block being played, its header's flags
    block: u32,
    flags: u8,
    /// position within the block: sample number in bits 12 and up
    counter: u32,
    /// the last 3 samples of the previous block, then this block's 28
    buf: [i16; 31],
    /// the last two decoded samples (for the prediction filter)
    prev: [i32; 2],
    /// samples since key on
    since_kon: u32,
    /// last sample's output (after the envelope), for the next voice's pitch modulation
    out: i32,
}

/// The effect unit's registers, by their position (psx-spx's names).
#[derive(Clone, Copy)]
enum R {
    Apf1Size, Apf2Size, SameLDst, SameRDst, Comb1L, Comb1R, Comb2L, Comb2R, SameLSrc, SameRSrc,
    DiffLDst, DiffRDst, Comb3L, Comb3R, Comb4L, Comb4R, DiffLSrc, DiffRSrc, Apf1L, Apf1R, Apf2L, Apf2R,
}
/// Effect volumes (0x774 + 40 * core ...): vIIR, vCOMB1-4, vWALL, vAPF1, vAPF2, vLIN, vRIN.
#[derive(Clone, Copy)]
enum V { Iir, Comb1, Comb2, Comb3, Comb4, Wall, Apf1, Apf2, InL, InR }

/// A DMA transfer the SPU2 is busy with: which IOP channel, MADR at the end, and when it's done
/// (None for AutoDMA: done when all its words have gone into the input area).
#[derive(Clone, Copy)]
struct Transfer {
    ch: usize,
    end: u32,
    at: Option<u64>,
}

/// The last 39 samples, for the resampling filter.
#[derive(Clone, Copy)]
struct Hist([i32; 39]);
impl Default for Hist {
    fn default() -> Self { Hist([0; 39]) }
}

#[derive(Default)]
struct Core {
    voices: [Voice; 24],
    pmon: u32,
    non: u32,
    vmix: [u32; 4],
    mmix: u16,
    attr: u16,
    irqa: u32,
    kon: [u16; 2],
    kof: [u16; 2],
    kon_pending: u32,
    kof_pending: u32,
    tsa: u32,
    /// where the next transfer word goes
    addr: u32,
    fifo: Vec<u16>,
    admas: u16,
    esa: u32,
    eea: u32,
    raddr: [u32; 22],
    endx: u32,
    mvol: [Volume; 2],
    evol: [i16; 2],
    avol: [i16; 2],
    bvol: [i16; 2],
    rvol: [i16; 10],
    noise_level: u16,
    noise_timer: i32,
    /// the interrupt flag (STATX bit 6)
    irq: bool,
    /// the data port is busy until then
    busy_until: u64,
    transfer: Option<Transfer>,
    /// AutoDMA: words waiting to go into the input area, and which halves have been played
    adma: VecDeque<u16>,
    adma_free: [bool; 2],
    /// the effect unit: where it is in its work area, its input history (for the resampling
    /// filter) and its output history (every other one a zero)
    rpos: u32,
    rin: [Hist; 2],
    rout: [Hist; 2],
    /// this core's last output (core 0's goes to core 1)
    out: [i32; 2],
}

pub struct Spu2 {
    pub ram: Vec<u16>,
    cores: [Core; 2],
    clock: u64,
    partial: u32,
    /// samples since power on
    samples: u64,
    /// where the input/output areas are being read/written (0-511)
    pos: u32,
    /// other registers: what was written. (That includes IRQINFO at 0x7C2: no document says
    /// what its bits are, and nothing GS2 runs reads it; which core interrupted is in each
    /// core's STATX bit 6.)
    raw: Vec<u16>,
    /// the SPU2 wants to interrupt (IOP IRQ 9); the IOP side clears it
    pub irq: bool,
    /// DMA transfers that just finished: (IOP channel, MADR at the end)
    pub dma_done: Vec<(usize, u32)>,
    /// keep the sound (`take_audio`)
    pub capture: bool,
    audio: Vec<i16>,
    /// how many voices each core has keyed on
    pub key_ons: [u32; 2],
    /// any interrupt address armed? (a quick check before the per-access compare)
    watching: bool,
}

impl Default for Spu2 {
    fn default() -> Self { Spu2::new() }
}

fn sat(v: i32) -> i32 { v.clamp(-0x8000, 0x7FFF) }
fn mul(a: i32, b: i32) -> i32 { (a * b) >> 15 }

impl Spu2 {
    pub fn new() -> Spu2 {
        let mut s = Spu2 {
            ram: vec![0; RAM_WORDS],
            cores: [Core::default(), Core::default()],
            clock: 0,
            partial: 0,
            samples: 0,
            pos: 0,
            raw: vec![0; 0x400],
            irq: false,
            dma_done: vec![],
            capture: false,
            audio: vec![],
            key_ons: [0; 2],
            watching: false,
        };
        for c in &mut s.cores {
            c.adma_free = [true; 2];
            c.noise_level = 1;
        }
        s
    }

    /// The sound made since the last call: 48 kHz, left and right interleaved.
    pub fn take_audio(&mut self) -> Vec<i16> { std::mem::take(&mut self.audio) }

    // ---- interrupts by address -------------------------------------------------------------

    fn update_watching(&mut self) {
        self.watching = self.cores.iter().any(|c| c.attr & ATTR_IRQ != 0 && !c.irq);
    }

    /// Sound memory word `addr` was read or written: a core whose IRQA it is interrupts
    /// (Sony: "No matter which core accesses this address, an interrupt is generated").
    #[inline]
    fn touch(&mut self, addr: u32) {
        if !self.watching { return; }
        let addr = addr & ADDR_MASK;
        for c in 0..2 {
            let core = &mut self.cores[c];
            if core.attr & ATTR_IRQ != 0 && !core.irq && core.irqa == addr {
                core.irq = true;
                self.irq = true;
            }
        }
        self.update_watching();
    }

    fn read_ram(&mut self, addr: u32) -> u16 {
        self.touch(addr);
        self.ram[(addr & ADDR_MASK) as usize]
    }

    fn write_ram(&mut self, addr: u32, v: u16) {
        self.touch(addr);
        self.ram[(addr & ADDR_MASK) as usize] = v;
    }

    // ---- registers ---------------------------------------------------------------------------

    fn pair(h: u16, l: u16) -> u32 { (((h & 0x3F) as u32) << 16 | l as u32) & ADDR_MASK }
    fn hi(a: u32) -> u16 { (a >> 16) as u16 }
    fn lo(a: u32) -> u16 { a as u16 }

    /// Read a 16-bit register (`addr` anywhere in 0x1F900000-0x1F9007FF, or just the offset).
    pub fn read16(&mut self, addr: u32) -> u16 {
        let o = addr & 0x7FE;
        if o >= 0x760 {
            return match o {
                0x760..=0x7AF => {
                    let (c, r) = (((o - 0x760) / 0x28) as usize, ((o - 0x760) % 0x28 / 2) as usize);
                    let core = &self.cores[c];
                    match r {
                        0 | 1 => core.mvol[r].raw,
                        2 | 3 => core.evol[r - 2] as u16,
                        4 | 5 => core.avol[r - 4] as u16,
                        6 | 7 => core.bvol[r - 6] as u16,
                        8 | 9 => core.mvol[r - 8].level as u16,
                        _ => core.rvol[r - 10] as u16,
                    }
                }
                _ => self.raw[(o / 2) as usize],
            };
        }
        let c = (o >> 10) as usize;
        let r = o & 0x3FF;
        let core = &self.cores[c];
        match r {
            0x000..=0x17F => {
                let v = &core.voices[(r >> 4) as usize];
                match (r & 0xF) >> 1 {
                    0 => v.vol[0].raw,
                    1 => v.vol[1].raw,
                    2 => v.pitch,
                    3 => v.adsr1,
                    4 => v.adsr2,
                    5 => v.env as u16,
                    6 => v.vol[0].level as u16,
                    _ => v.vol[1].level as u16,
                }
            }
            0x180..=0x197 => {
                let i = ((r - 0x180) / 2) as usize;
                let m = match i / 2 { 0 => core.pmon, 1 => core.non, n => core.vmix[n - 2] };
                Spu2::mask_half(m, i & 1)
            }
            0x198 => core.mmix,
            0x19A => core.attr,
            0x19C => Spu2::hi(core.irqa),
            0x19E => Spu2::lo(core.irqa),
            0x1A0 | 0x1A2 => core.kon[((r - 0x1A0) / 2) as usize],
            0x1A4 | 0x1A6 => core.kof[((r - 0x1A4) / 2) as usize],
            0x1A8 => Spu2::hi(core.tsa),
            0x1AA => Spu2::lo(core.tsa),
            0x1B0 => core.admas,
            0x1C0..=0x2DF => {
                let v = &core.voices[((r - 0x1C0) / 12) as usize];
                let nax = v.block + 1 + ((v.counter >> 12) / 4).min(6);
                match (r - 0x1C0) % 12 / 2 {
                    0 => Spu2::hi(v.ssa),
                    1 => Spu2::lo(v.ssa),
                    2 => Spu2::hi(v.lsax),
                    3 => Spu2::lo(v.lsax),
                    4 => Spu2::hi(nax & ADDR_MASK),
                    _ => Spu2::lo(nax & ADDR_MASK),
                }
            }
            0x2E0 => Spu2::hi(core.esa),
            0x2E2 => Spu2::lo(core.esa),
            0x2E4..=0x33B => {
                let i = ((r - 0x2E4) / 4) as usize;
                if r & 2 == 0 { Spu2::hi(core.raddr[i]) } else { Spu2::lo(core.raddr[i]) }
            }
            0x33C => core.eea as u16,
            0x340 => core.endx as u16,
            0x342 => (core.endx >> 16) as u16,
            0x344 => self.statx(c),
            _ => self.raw[(o / 2) as usize],
        }
    }

    /// One half of a 24-voice mask register: the first holds voices 0-15, the second 16-23.
    /// (Seen on the BIOS: turning all voices off it writes 0xFFFF to the first and 0x00FF to
    /// the second, and the same for the VMIX switches.)
    fn mask_half(m: u32, half: usize) -> u16 { if half == 0 { m as u16 } else { (m >> 16) as u16 & 0xFF } }
    fn set_mask_half(m: &mut u32, half: usize, v: u16) {
        if half == 0 { *m = (*m & 0xFF_0000) | v as u32 } else { *m = (*m & 0xFFFF) | ((v as u32 & 0xFF) << 16) }
    }

    fn statx(&self, c: usize) -> u16 {
        let core = &self.cores[c];
        let mut s = core.attr & 0x3F;
        if core.irq { s |= STATX_IRQ; }
        match core.attr & ATTR_MODE {
            0x20 => s |= STATX_DMA | STATX_DMA_WRITE,
            0x30 => s |= STATX_DMA | STATX_DMA_READ,
            _ => {}
        }
        if self.clock < core.busy_until || core.transfer.is_some() { s |= STATX_BUSY; }
        s
    }

    pub fn write16(&mut self, addr: u32, v: u16) {
        let o = addr & 0x7FE;
        self.raw[(o / 2) as usize] = v;
        if o >= 0x760 {
            if let 0x760..=0x7AF = o {
                let (c, r) = (((o - 0x760) / 0x28) as usize, ((o - 0x760) % 0x28 / 2) as usize);
                let core = &mut self.cores[c];
                match r {
                    0 | 1 => core.mvol[r].raw = v,
                    2 | 3 => core.evol[r - 2] = v as i16,
                    4 | 5 => core.avol[r - 4] = v as i16,
                    6 | 7 => core.bvol[r - 6] = v as i16,
                    8 | 9 => core.mvol[r - 8].level = v as i16 as i32,
                    _ => core.rvol[r - 10] = v as i16,
                }
            }
            return;
        }
        let c = (o >> 10) as usize;
        let r = o & 0x3FF;
        let clock = self.clock;
        let core = &mut self.cores[c];
        match r {
            0x000..=0x17F => {
                let vo = &mut core.voices[(r >> 4) as usize];
                match (r & 0xF) >> 1 {
                    0 => vo.vol[0].raw = v,
                    1 => vo.vol[1].raw = v,
                    2 => vo.pitch = v,
                    3 => vo.adsr1 = v,
                    4 => vo.adsr2 = v,
                    5 => vo.env = v as i16 as i32,
                    6 => vo.vol[0].level = v as i16 as i32,
                    _ => vo.vol[1].level = v as i16 as i32,
                }
            }
            0x180..=0x197 => {
                let i = ((r - 0x180) / 2) as usize;
                let m = match i / 2 { 0 => &mut core.pmon, 1 => &mut core.non, n => &mut core.vmix[n - 2] };
                Spu2::set_mask_half(m, i & 1, v);
            }
            0x198 => core.mmix = v,
            0x19A => self.write_attr(c, v),
            0x19C => core.irqa = Spu2::pair(v, Spu2::lo(core.irqa)),
            0x19E => core.irqa = Spu2::pair(Spu2::hi(core.irqa), v),
            // psx-spx: while ATTR bit 15 (soft reset) is 0, key on writes are ignored
            0x1A0 | 0x1A2 if core.attr & ATTR_ON == 0 => core.kon[((r - 0x1A0) / 2) as usize] = v,
            0x1A0 | 0x1A2 => {
                let half = ((r - 0x1A0) / 2) as usize;
                core.kon[half] = v;
                let mut m = 0;
                Spu2::set_mask_half(&mut m, half, v);
                core.kon_pending |= m;
            }
            0x1A4 | 0x1A6 => {
                let half = ((r - 0x1A4) / 2) as usize;
                core.kof[half] = v;
                let mut m = 0;
                Spu2::set_mask_half(&mut m, half, v);
                core.kof_pending |= m;
            }
            0x1A8 => { core.tsa = Spu2::pair(v, Spu2::lo(core.tsa)); core.addr = core.tsa; }
            0x1AA => { core.tsa = Spu2::pair(Spu2::hi(core.tsa), v); core.addr = core.tsa; }
            0x1AC => core.fifo.push(v),
            0x1B0 => {
                core.admas = v;
                if v & (1 << c) == 0 {
                    // AutoDMA off: what was waiting for the input area is dropped, and the
                    // core isn't busy with that transfer any more (STATX bit 10). (Seen on GTA
                    // III's sound driver: it turns AutoDMA off, resets the core and waits for
                    // STATX to say it isn't busy.)
                    core.adma.clear();
                    core.adma_free = [true; 2];
                    if matches!(core.transfer, Some(Transfer { at: None, .. })) { core.transfer = None; }
                }
            }
            0x1C0..=0x2DF => {
                let vo = &mut core.voices[((r - 0x1C0) / 12) as usize];
                match (r - 0x1C0) % 12 / 2 {
                    0 => vo.ssa = Spu2::pair(v, Spu2::lo(vo.ssa)),
                    1 => vo.ssa = Spu2::pair(Spu2::hi(vo.ssa), v),
                    f @ (2 | 3) => {
                        // Sony: rewriting the loop point within 4 Ts of key on is ignored
                        if vo.since_kon >= 4 || vo.phase == Phase::Off {
                            vo.lsax = if f == 2 { Spu2::pair(v, Spu2::lo(vo.lsax)) } else { Spu2::pair(Spu2::hi(vo.lsax), v) };
                            vo.lsax_written = true;
                        }
                    }
                    _ => {}
                }
            }
            0x2E0 => { core.esa = Spu2::pair(v, Spu2::lo(core.esa)); core.rpos = core.esa; }
            0x2E2 => { core.esa = Spu2::pair(Spu2::hi(core.esa), v); core.rpos = core.esa; }
            0x2E4..=0x33B => {
                let i = ((r - 0x2E4) / 4) as usize;
                let a = core.raddr[i];
                core.raddr[i] = if r & 2 == 0 { Spu2::pair(v, Spu2::lo(a)) } else { Spu2::pair(Spu2::hi(a), v) };
            }
            0x33C => core.eea = (v & 0x3F) as u32,
            // writing ENDX clears it (Sony)
            0x340 | 0x342 => core.endx = 0,
            _ => {}
        }
        let _ = clock;
        self.update_watching();
    }

    fn write_attr(&mut self, c: usize, v: u16) {
        let core = &mut self.cores[c];
        let old = core.attr;
        core.attr = v;
        if v & ATTR_IRQ == 0 {
            core.irq = false;
        }
        // data port mode: what was put in the FIFO goes into memory at the transfer address
        if v & ATTR_MODE == 1 << 4 && (old & ATTR_MODE != 1 << 4 || !core.fifo.is_empty()) {
            let words = std::mem::take(&mut self.cores[c].fifo);
            let mut a = self.cores[c].addr;
            for w in &words {
                self.write_ram(a, *w);
                a = (a + 1) & ADDR_MASK;
            }
            // Sony: after a write the pointer is at TSA + size + 1
            self.touch(a);
            self.touch(a + 1);
            let core = &mut self.cores[c];
            core.addr = a;
            core.busy_until = self.clock + transfer_clocks(words.len());
        }
        self.update_watching();
    }

    // ---- DMA ---------------------------------------------------------------------------------

    fn channel(core: usize) -> usize { if core == 0 { 4 } else { 7 } }

    /// IOP DMA moving `words` into core `core`'s side (MADR ends at `end`).
    pub fn dma_write(&mut self, core: usize, words: Vec<u16>, end: u32) {
        let ch = Spu2::channel(core);
        if self.cores[core].admas & (1 << core) != 0 {
            // AutoDMA: the words go into the sound data input area as it frees up
            let c = &mut self.cores[core];
            c.adma.extend(words);
            c.transfer = Some(Transfer { ch, end, at: None });
            self.adma_fill(core);
            return;
        }
        let mut a = self.cores[core].addr;
        let n = words.len();
        for w in words {
            self.write_ram(a, w);
            a = (a + 1) & ADDR_MASK;
        }
        // Sony: after a write the pointer is at TSA + size + 1
        self.touch(a);
        self.touch(a + 1);
        let c = &mut self.cores[core];
        c.addr = a;
        c.transfer = Some(Transfer { ch, end, at: Some(self.clock + transfer_clocks(n)) });
    }

    /// IOP DMA reading `n` words from core `core`'s side.
    pub fn dma_read(&mut self, core: usize, n: usize, end: u32) -> Vec<u16> {
        let mut a = self.cores[core].addr;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(self.read_ram(a));
            a = (a + 1) & ADDR_MASK;
        }
        // Sony: after a read the pointer is at TSA + size + 0x20
        for i in 0..0x20 { self.touch(a + i); }
        let ch = Spu2::channel(core);
        let c = &mut self.cores[core];
        c.addr = a;
        c.transfer = Some(Transfer { ch, end, at: Some(self.clock + transfer_clocks(n)) });
        out
    }

    /// AutoDMA: fill the half of the input area that isn't playing, if it has been played, with
    /// the next 512 words (256 left then 256 right: ps2tek).
    fn adma_fill(&mut self, core: usize) {
        let playing = (self.pos >> 8) as usize;
        let half = 1 - playing;
        let c = &mut self.cores[core];
        if c.admas & (1 << core) == 0 || !c.adma_free[half] || c.adma.is_empty() { return; }
        let n = c.adma.len().min(512);
        let words: Vec<u16> = c.adma.drain(..n).collect();
        c.adma_free[half] = false;
        for (i, w) in words.into_iter().enumerate() {
            let a = MEMIN[core] + if i < 256 { 0 } else { 0x200 } + (half as u32) * 0x100 + (i as u32 & 0xFF);
            self.write_ram(a, w);
        }
        let c = &mut self.cores[core];
        if c.adma.is_empty() {
            if let Some(t) = c.transfer.take() { self.dma_done.push((t.ch, t.end)); }
        }
    }

    // ---- time --------------------------------------------------------------------------------

    /// Let `clocks` IOP clocks pass.
    pub fn tick(&mut self, clocks: u32) {
        self.clock += clocks as u64;
        for c in 0..2 {
            if let Some(Transfer { ch, end, at: Some(at) }) = self.cores[c].transfer {
                if self.clock >= at {
                    self.cores[c].transfer = None;
                    self.dma_done.push((ch, end));
                }
            }
        }
        self.partial += clocks;
        while self.partial >= CLOCKS_PER_SAMPLE {
            self.partial -= CLOCKS_PER_SAMPLE;
            self.sample();
        }
    }

    /// One sample (1 Ts) of everything.
    fn sample(&mut self) {
        let mut sin = [0i32; 2];
        let mut out = [0i32; 2];
        for c in 0..2 {
            out = self.core_sample(c, sin);
            if c == 0 { sin = out; }
        }
        if self.capture {
            self.audio.push(out[0] as i16);
            self.audio.push(out[1] as i16);
        }
        self.pos = (self.pos + 1) & 0x1FF;
        // a half of each input area has just been played
        if self.pos & 0xFF == 0 {
            let done = 1 - (self.pos >> 8) as usize;
            for c in 0..2 {
                self.cores[c].adma_free[done] = true;
                self.adma_fill(c);
            }
        }
        self.samples += 1;
    }

    fn key_on(&mut self, c: usize, v: usize) {
        self.key_ons[c] += 1;
        let core = &mut self.cores[c];
        core.endx &= !(1 << v);
        let vo = &mut core.voices[v];
        vo.phase = Phase::Attack;
        vo.env = 0;
        vo.env_counter = 0;
        vo.counter = 0;
        vo.prev = [0; 2];
        vo.buf = [0; 31];
        vo.since_kon = 0;
        vo.lsax_written = false;
        vo.block = vo.ssa;
        self.decode_block(c, v);
    }

    /// Decode the voice's current block (psx-spx "SPU ADPCM Samples", "decode_28_nibbles").
    fn decode_block(&mut self, c: usize, v: usize) {
        let block = self.cores[c].voices[v].block;
        let header = self.read_ram(block);
        let mut words = [0u16; 7];
        for (i, w) in words.iter_mut().enumerate() { *w = self.ram[((block + 1 + i as u32) & ADDR_MASK) as usize]; }
        let vo = &mut self.cores[c].voices[v];
        let mut shift = (header & 0xF) as i32;
        // psx-spx: shifts 13-15 act like 9
        if shift > 12 { shift = 9; }
        let filter = ((header >> 4) & 7) as usize;
        vo.flags = (header >> 8) as u8;
        let (f0, f1) = (FILTER_POS[filter], FILTER_NEG[filter]);
        vo.buf.copy_within(28..31, 0);
        for i in 0..28 {
            let nibble = ((words[i / 4] >> (4 * (i % 4))) & 0xF) as i16;
            let t = ((nibble << 12) >> 12) as i32;
            let s = sat(((t << 12) >> shift) + ((vo.prev[0] * f0 + vo.prev[1] * f1 + 32) >> 6));
            vo.prev[1] = vo.prev[0];
            vo.prev[0] = s;
            vo.buf[3 + i] = s as i16;
        }
        // the loop start flag: the loop point is this block (unless software set one)
        if vo.flags & 4 != 0 && !vo.lsax_written { vo.lsax = block; }
    }

    /// The envelope's next step (psx-spx's rules, Sony's parameters).
    fn envelope(vo: &mut Voice) {
        // Sony: a linear decrease shows a negative ENVX for one Ts, then it's 0 and stays there
        let was_negative = vo.env < 0;
        if was_negative { vo.env = 0; }
        let (a1, a2) = (vo.adsr1 as u32, vo.adsr2 as u32);
        match vo.phase {
            Phase::Attack => {
                let rate = (a1 >> 8) & 0x7F;
                vo.env = slide(vo.env, &mut vo.env_counter, rate, a1 & 0x8000 != 0, false, false, rate == 0x7F);
                if vo.env >= 0x7FFF {
                    vo.env = 0x7FFF;
                    vo.phase = Phase::Decay;
                    vo.env_counter = 0;
                }
            }
            Phase::Decay => {
                // down to the sustain level, (SL + 1) * 0x800 (psx-spx)
                let level = ((a1 & 0xF) as i32 + 1) * 0x800;
                if vo.env > level {
                    let rate = ((a1 >> 4) & 0xF) << 2;
                    vo.env = slide(vo.env, &mut vo.env_counter, rate, true, true, false, false).max(0);
                }
                if vo.env <= level {
                    vo.phase = Phase::Sustain;
                    vo.env_counter = 0;
                }
            }
            Phase::Sustain => {
                let rate = (a2 >> 6) & 0x7F;
                let (exp, dec) = (a2 & 0x8000 != 0, a2 & 0x4000 != 0);
                if dec && (was_negative || vo.env == 0) { return; }
                let e = slide(vo.env, &mut vo.env_counter, rate, exp, dec, false, rate == 0x7F);
                vo.env = if dec && exp { e.max(0) } else { e };
            }
            Phase::Release => {
                let exp = a2 & 0x20 != 0;
                if was_negative || vo.env == 0 {
                    vo.phase = Phase::Off;
                    return;
                }
                let rate = (a2 & 0x1F) << 2;
                let e = slide(vo.env, &mut vo.env_counter, rate, exp, true, false, a2 & 0x1F == 0x1F);
                vo.env = if exp { e.max(0) } else { e };
                if vo.env == 0 { vo.phase = Phase::Off; }
            }
            Phase::Off => vo.env = 0,
        }
    }

    /// The noise generator's next step (psx-spx), clocked by ATTR bits 8-13.
    fn noise(core: &mut Core) {
        let shift = ((core.attr >> 10) & 0xF) as i32;
        let step = ((core.attr >> 8) & 3) as i32 + 4;
        core.noise_timer -= step;
        let l = core.noise_level;
        let parity = ((l >> 15) ^ (l >> 12) ^ (l >> 11) ^ (l >> 10) ^ 1) & 1;
        if core.noise_timer < 0 {
            core.noise_level = l.wrapping_mul(2) | parity;
            core.noise_timer += 0x2_0000 >> shift;
            if core.noise_timer < 0 { core.noise_timer += 0x2_0000 >> shift; }
        }
    }

    /// Core `c`'s sample: the voices, the input area, the effect unit and the volumes.
    /// `sin` is core 0's output (core 1's external input).
    fn core_sample(&mut self, c: usize, sin: [i32; 2]) -> [i32; 2] {
        let pos = self.pos;
        // psx-spx: while ATTR bit 15 is 0, all voices are keyed off with their envelopes at 0
        if self.cores[c].attr & ATTR_ON == 0 {
            let core = &mut self.cores[c];
            core.kon_pending = 0;
            for vo in core.voices.iter_mut() {
                vo.phase = Phase::Off;
                vo.env = 0;
            }
        }
        // key on / key off written since the last sample
        let (kon, kof) = (std::mem::take(&mut self.cores[c].kon_pending), std::mem::take(&mut self.cores[c].kof_pending));
        for v in 0..24 {
            if kon & (1 << v) != 0 { self.key_on(c, v); }
            if kof & (1 << v) != 0 && self.cores[c].voices[v].phase != Phase::Off {
                let vo = &mut self.cores[c].voices[v];
                vo.phase = Phase::Release;
                vo.env_counter = 0;
            }
        }
        Spu2::noise(&mut self.cores[c]);
        let noise = self.cores[c].noise_level as i16 as i32;

        let mut mix = [0i32; 4]; // dry L, dry R, wet L, wet R
        let mut prev_out = 0;
        for v in 0..24 {
            // the samples this voice reads: its block's header and the word it's in
            let (block, word) = {
                let vo = &self.cores[c].voices[v];
                (vo.block, vo.block + 1 + ((vo.counter >> 12) / 4).min(6))
            };
            self.touch(block);
            self.touch(word);
            let core = &mut self.cores[c];
            let (pmon, non, vmix) = (core.pmon, core.non, core.vmix);
            let vo = &mut core.voices[v];
            let sample = if non & (1 << v) != 0 {
                noise
            } else {
                let i = (vo.counter >> 12) as usize;
                let g = ((vo.counter >> 4) & 0xFF) as usize;
                let b = &vo.buf;
                ((GAUSS[0xFF - g] * b[i] as i32) >> 15)
                    + ((GAUSS[0x1FF - g] * b[i + 1] as i32) >> 15)
                    + ((GAUSS[0x100 + g] * b[i + 2] as i32) >> 15)
                    + ((GAUSS[g] * b[i + 3] as i32) >> 15)
            };
            let out = mul(sample, vo.env.max(0));
            // the pitch: modulated by the previous voice's output from the last sample
            let mut step = vo.pitch as u32;
            if v > 0 && pmon & (1 << v) != 0 {
                let factor = (prev_out + 0x8000) as i64;
                step = ((((step as u16) as i16 as i64) * factor) >> 15) as u32 & 0xFFFF;
            }
            prev_out = vo.out;
            vo.out = out;
            let l = mul(out, vo.vol[0].level);
            let r = mul(out, vo.vol[1].level);
            if vmix[0] & (1 << v) != 0 { mix[0] += l; }
            if vmix[2] & (1 << v) != 0 { mix[1] += r; }
            if vmix[1] & (1 << v) != 0 { mix[2] += l; }
            if vmix[3] & (1 << v) != 0 { mix[3] += r; }
            Spu2::envelope(vo);
            vo.vol[0].update();
            vo.vol[1].update();
            vo.since_kon = vo.since_kon.saturating_add(1);
            vo.counter += step.min(0x4000);
            if v == 1 || v == 3 {
                let a = if v == 1 { OUT_VOICE1[c] } else { OUT_VOICE3[c] } + pos;
                self.write_ram(a, sat(out) as u16);
            }
            if self.cores[c].voices[v].counter >= 28 << 12 { self.next_block(c, v); }
        }
        let mix = mix.map(sat);
        for (i, &m) in mix.iter().enumerate() {
            self.write_ram(OUT_MIX[c] + 0x200 * i as u32 + pos, m as u16);
        }
        if c == 1 {
            self.write_ram(OUT_SIN + pos, sat(sin[0]) as u16);
            self.write_ram(OUT_SIN + 0x200 + pos, sat(sin[1]) as u16);
        }
        let min = [self.read_ram(MEMIN[c] + pos) as i16 as i32, self.read_ram(MEMIN[c] + 0x200 + pos) as i16 as i32];
        let core = &self.cores[c];
        let input = [mul(min[0], core.bvol[0] as i32), mul(min[1], core.bvol[1] as i32)];
        let ext = if c == 1 { [mul(sin[0], core.avol[0] as i32), mul(sin[1], core.avol[1] as i32)] } else { [0, 0] };
        let m = core.mmix;
        let bit = |b: u32| m & (1 << b) != 0;
        let pick = |on: bool, v: i32| if on { v } else { 0 };
        // MMIX (Sony): 11/10 voices dry, 9/8 voices wet, 7/6 input dry, 5/4 input wet,
        // 3/2 external dry, 1/0 external wet (L/R)
        let dry = [
            pick(bit(11), mix[0]) + pick(bit(7), input[0]) + pick(bit(3), ext[0]),
            pick(bit(10), mix[1]) + pick(bit(6), input[1]) + pick(bit(2), ext[1]),
        ];
        let wet = [
            pick(bit(9), mix[2]) + pick(bit(5), input[0]) + pick(bit(1), ext[0]),
            pick(bit(8), mix[3]) + pick(bit(4), input[1]) + pick(bit(0), ext[1]),
        ];
        let fx = self.effect(c, [sat(wet[0]), sat(wet[1])]);
        let core = &mut self.cores[c];
        core.mvol[0].update();
        core.mvol[1].update();
        let mut o = [0; 2];
        for i in 0..2 {
            let s = sat(dry[i] + mul(fx[i], core.evol[i] as i32));
            o[i] = sat(mul(s, core.mvol[i].level));
        }
        core.out = o;
        o
    }

    /// The voice has played its block: go on to the next one, or back to the loop point.
    fn next_block(&mut self, c: usize, v: usize) {
        let core = &mut self.cores[c];
        let vo = &mut core.voices[v];
        vo.counter -= 28 << 12;
        if vo.flags & 1 != 0 {
            // the end: flag it in ENDX and go to the loop point
            core.endx |= 1 << v;
            vo.block = vo.lsax;
            if vo.flags & 2 == 0 {
                // no repeat: the voice goes quiet (Sony: ENVX 0 when ENDX is set)
                vo.phase = Phase::Release;
                vo.env = 0;
            }
        } else {
            vo.block = (vo.block + 8) & ADDR_MASK;
        }
        self.decode_block(c, v);
    }

    // ---- the effect unit ---------------------------------------------------------------------

    /// The effect unit's output for this sample, from this sample's input (wet L/R). It runs
    /// at 24 kHz: its input goes through the resampling filter, and its output comes back up
    /// to 48 kHz through it too (psx-spx).
    fn effect(&mut self, c: usize, wet: [i32; 2]) -> [i32; 2] {
        let core = &mut self.cores[c];
        for i in 0..2 {
            core.rin[i].0.copy_within(1..39, 0);
            core.rin[i].0[38] = wet[i];
        }
        let run = self.samples % 2 == 0;
        let mut y = [0; 2];
        if run {
            let core = &self.cores[c];
            let down = |h: &[i32; 39]| sat(h.iter().zip(FIR.iter()).map(|(a, b)| a * b).sum::<i32>() >> 15);
            let input = [down(&core.rin[0].0), down(&core.rin[1].0)];
            y = self.reverb_step(c, input);
        }
        let core = &mut self.cores[c];
        for i in 0..2 {
            core.rout[i].0.copy_within(1..39, 0);
            core.rout[i].0[38] = y[i];
        }
        // zero-stuffed: twice the filter's gain
        let up = |h: &[i32; 39]| sat(h.iter().zip(FIR.iter()).map(|(a, b)| a * b).sum::<i32>() >> 14);
        [up(&core.rout[0].0), up(&core.rout[1].0)]
    }

    /// A work area address: `off` words after the current position, wrapped into ESA..EEA.
    fn raddr(&self, c: usize, off: i64) -> u32 {
        let core = &self.cores[c];
        let start = core.esa as i64;
        let end = (core.eea as i64) << 16 | 0xFFFF;
        let size = (end - start + 1).max(1);
        let a = core.rpos as i64 + off - start;
        (start + a.rem_euclid(size)) as u32 & ADDR_MASK
    }

    /// One 24 kHz step of the reverb (psx-spx's formula; addresses in words).
    fn reverb_step(&mut self, c: usize, input: [i32; 2]) -> [i32; 2] {
        let on = self.cores[c].attr & ATTR_EFFECTS != 0;
        let ra = self.cores[c].raddr;
        let vol = self.cores[c].rvol;
        let rv = |x: V| vol[x as usize] as i32;
        let off = |x: R| ra[x as usize] as i64;
        // reads and writes touch IRQA only while the effect unit is on (Sony)
        let rd = |s: &mut Spu2, o: i64| -> i32 {
            let a = s.raddr(c, o);
            if on { s.touch(a); }
            s.ram[a as usize] as i16 as i32
        };
        let wr = |s: &mut Spu2, o: i64, v: i32| {
            if on {
                let a = s.raddr(c, o);
                s.touch(a);
                s.ram[a as usize] = sat(v) as u16;
            }
        };
        let lin = mul(rv(V::InL), input[0]);
        let rin = mul(rv(V::InR), input[1]);
        let iir = rv(V::Iir);
        let wall = rv(V::Wall);
        let reflect = |input: i32, src: i32, back: i32| {
            let v = mul(input + mul(src, wall) - back, iir) + back;
            // psx-spx: with vIIR = -0x8000 the result comes out negated
            if iir == -0x8000 { -v } else { v }
        };
        // same side
        let (s_l, b_l) = (rd(self, off(R::SameLSrc)), rd(self, off(R::SameLDst) - 1));
        let (s_r, b_r) = (rd(self, off(R::SameRSrc)), rd(self, off(R::SameRDst) - 1));
        wr(self, off(R::SameLDst), reflect(lin, s_l, b_l));
        wr(self, off(R::SameRDst), reflect(rin, s_r, b_r));
        // different side
        let (d_l, e_l) = (rd(self, off(R::DiffRSrc)), rd(self, off(R::DiffLDst) - 1));
        let (d_r, e_r) = (rd(self, off(R::DiffLSrc)), rd(self, off(R::DiffRDst) - 1));
        wr(self, off(R::DiffLDst), reflect(lin, d_l, e_l));
        wr(self, off(R::DiffRDst), reflect(rin, d_r, e_r));
        // early echo (comb filters)
        let combs = [(R::Comb1L, R::Comb1R, V::Comb1), (R::Comb2L, R::Comb2R, V::Comb2), (R::Comb3L, R::Comb3R, V::Comb3), (R::Comb4L, R::Comb4R, V::Comb4)];
        let mut out = [0i32; 2];
        for (l, r, v) in combs {
            out[0] += mul(rv(v), rd(self, off(l)));
            out[1] += mul(rv(v), rd(self, off(r)));
        }
        // late reverb: two all-pass filters
        for (dst, size, v) in [([R::Apf1L, R::Apf1R], R::Apf1Size, V::Apf1), ([R::Apf2L, R::Apf2R], R::Apf2Size, V::Apf2)] {
            for i in 0..2 {
                let back = rd(self, off(dst[i]) - off(size));
                let t = out[i] - mul(rv(v), back);
                wr(self, off(dst[i]), t);
                out[i] = mul(sat(t), rv(v)) + back;
            }
        }
        // move along the work area
        let core = &self.cores[c];
        let end = core.eea << 16 | 0xFFFF;
        let next = if core.rpos >= end || core.rpos < core.esa { core.esa } else { core.rpos + 1 };
        self.cores[c].rpos = next;
        [sat(out[0]), sat(out[1])]
    }
}


/// A WAV file of 48 kHz stereo 16-bit sound (left and right interleaved).
pub fn wav(samples: &[i16]) -> Vec<u8> {
    let data = samples.len() as u32 * 2;
    let mut w = Vec::with_capacity(44 + data as usize);
    w.extend(b"RIFF");
    w.extend((36 + data).to_le_bytes());
    w.extend(b"WAVEfmt ");
    w.extend(16u32.to_le_bytes());
    w.extend(1u16.to_le_bytes()); // PCM
    w.extend(2u16.to_le_bytes()); // stereo
    w.extend(SAMPLE_RATE.to_le_bytes());
    w.extend((SAMPLE_RATE * 4).to_le_bytes());
    w.extend(4u16.to_le_bytes());
    w.extend(16u16.to_le_bytes());
    w.extend(b"data");
    w.extend(data.to_le_bytes());
    for s in samples { w.extend(s.to_le_bytes()); }
    w
}

#[cfg(test)]
#[path = "spu2_tests.rs"]
mod tests;

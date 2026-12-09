//! The SPU2: the PS2's sound chip. Two "cores" (each a PS1 SPU and then some: 24 voices, a
//! mixer and an effect unit) sharing 2 MB of sound memory. The IOP sees it at 0x1F90_0000:
//! core 0's registers at 0x000-0x3FF, core 1's at 0x400-0x7FF, and both cores' volumes, the
//! effect volumes and the S/PDIF output's at 0x760-0x7FF. All registers are 16 bits.
//!
//! Written from Sony's "SPU2 Overview" manual (the block diagrams, register meanings, the rate
//! tables) and, for what the PS2 kept from the PS1's SPU, nocash's PSX-SPX notes (the ADPCM
//! filters, the envelope/volume stepper, the gaussian interpolation table, the noise
//! generator, the reverb formula and its 39-tap resampling filter).
//!
//! Each core, every 48 kHz sample (768 IOP clocks):
//!
//! 1. **Voices**: 24 of them, each reading 16-byte ADPCM blocks (a header with the shift,
//!    filter and loop flags, then 28 four-bit samples) at its pitch (0x1000 = 48 kHz; a pitch
//!    counter whose bits 12+ pick the sample and bits 4-11 the gaussian interpolation point
//!    between the last four), or the core's noise generator instead (NON). Pitch modulation
//!    (PMON) scales voice n's step by voice n-1's output of the sample before. The output is
//!    the sample times the ADSR envelope (ENVX), then times each side's volume, which can
//!    slide (VOLX). Loop flags: a block with "loop start" sets LSAX as it's entered (unless
//!    LSAX was written since key on); at the end of a block with "end" the voice sets its ENDX
//!    bit and goes to LSAX, and without "repeat" it's also silenced.
//! 2. **Mixing**: the voices go to four sums (dry/wet, left/right) by VMIXL/R and VMIXEL/ER;
//!    those, the sound data input (MEMIN, fed by AutoDMA, times BVOL) and (core 1 only) the
//!    external input, which is core 0's output (times AVOL), go to the dry or effect side by
//!    MMIX.
//! 3. **Effects** (reverb): the wet side, filtered down to 24 kHz, through the reverb in the
//!    work area ESA-EEA (left on one sample, right on the next), filtered back up, times EVOL.
//! 4. **Output**: dry + effect, times the master volume (MVOL, which can slide). Core 0's goes
//!    to core 1's external input; core 1's is what comes out of the PS2.
//!
//! Along the way the hardware writes its "sound data output" areas in memory: voices 1 and 3,
//! the four voice sums, and core 0's output, 512 words each (a double buffer of 256).
//!
//! Sound memory is also reached through the data port (0x1AC, at TSA), IOP DMA (channel 4
//! for core 0, 7 for core 1; ATTR bits 4-5 = 2 to write, 3 to read; 24 IOP clocks a word),
//! and AutoDMA (ADMAS): raw 16-bit stereo streamed into the input area (0x2000-0x27FF), 512
//! words (256 samples left, then 256 right) into whichever half of the double buffer isn't
//! playing.
//!
//! **Interrupts by address**: when anything (a transfer, a voice reading its waveform, the
//! input area being played, the output area being written, the reverb) touches the word at
//! IRQA of a core with ATTR bit 6 on, the core flags it in IRQINFO (0x7C2: bit 2 core 0, bit 3
//! core 1) and raises IOP interrupt 9. Turning ATTR bit 6 off clears the core's flag.
//!
//! **STATX** (0x344): bit 7 follows ATTR's DMA mode (set while ATTR says DMA read or write,
//! clear once ATTR is set without; 0x80 at power on). The BIOS's sound drivers wait for it
//! both ways.
//!
//! Not there: core 0's S/PDIF bypass and core 1's 32-bit input mode (both only change the
//! digital output), ATTR's mute bit. Voices that were never keyed on don't read memory (the
//! manual says they free-run through it, from where isn't known; the sound library stops them).

use std::collections::VecDeque;

/// 2 MB of sound memory, in 16-bit words.
const RAM_WORDS: usize = 0x10_0000;
const RAM_MASK: u32 = RAM_WORDS as u32 - 1;
/// IOP clocks per output sample (36,864,000 / 48,000).
pub const CLOCKS_PER_SAMPLE: u32 = 768;
/// Samples a second, each way.
pub const SAMPLE_RATE: u32 = 48_000;
/// IOP clocks per 16-bit word a DMA moves.
const DMA_CLOCKS_PER_WORD: u64 = 24;

/// ATTR bits
const ATTR_EFFECTS: u16 = 1 << 7;
const ATTR_IRQ_ENABLE: u16 = 1 << 6;
/// STATX bits
const STATX_DMA_MODE: u16 = 1 << 7;

/// The ADPCM filters: how much of the last two samples each one adds (in 64ths).
const FILTERS: [(i32, i32); 5] = [(0, 0), (60, 0), (115, -52), (98, -55), (122, -60)];

/// The interpolation table (the hardware's, as listed in PSX-SPX): the weights of the four
/// samples for each of the 256 points between two samples. Each point's four weights add up
/// to 0x7F7F-0x7F81.
static GAUSS: [i32; 512] = [
    -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1,
    0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 3, 3,
    3, 4, 4, 5, 5, 6, 7, 7, 8, 9, 9, 10, 11, 12, 13, 14,
    15, 16, 17, 18, 19, 21, 22, 24, 25, 27, 28, 30, 32, 33, 35, 37,
    39, 41, 44, 46, 48, 51, 53, 56, 58, 61, 64, 67, 70, 73, 77, 80,
    84, 87, 91, 95, 99, 103, 107, 111, 116, 120, 125, 130, 135, 140, 145, 150,
    156, 161, 167, 173, 179, 186, 192, 199, 205, 212, 219, 227, 234, 242, 250, 257,
    266, 274, 283, 291, 300, 309, 319, 328, 338, 348, 358, 369, 379, 390, 401, 412,
    424, 436, 448, 460, 473, 485, 498, 512, 525, 539, 553, 567, 582, 597, 612, 627,
    643, 659, 675, 692, 708, 726, 743, 761, 779, 797, 816, 835, 854, 874, 894, 914,
    935, 956, 977, 999, 1020, 1043, 1066, 1089, 1112, 1136, 1160, 1184, 1209, 1234, 1260, 1286,
    1312, 1339, 1366, 1394, 1422, 1450, 1479, 1508, 1537, 1567, 1598, 1628, 1660, 1691, 1723, 1756,
    1789, 1822, 1856, 1890, 1924, 1959, 1995, 2031, 2067, 2104, 2141, 2179, 2217, 2256, 2295, 2334,
    2374, 2415, 2456, 2497, 2539, 2582, 2624, 2668, 2712, 2756, 2801, 2846, 2892, 2938, 2985, 3032,
    3079, 3128, 3176, 3225, 3275, 3325, 3376, 3427, 3479, 3531, 3584, 3637, 3691, 3745, 3799, 3855,
    3910, 3967, 4023, 4081, 4138, 4197, 4255, 4315, 4374, 4435, 4495, 4557, 4619, 4681, 4744, 4807,
    4871, 4935, 5000, 5065, 5131, 5197, 5264, 5332, 5399, 5468, 5536, 5606, 5676, 5746, 5817, 5888,
    5959, 6032, 6104, 6177, 6251, 6325, 6400, 6475, 6550, 6626, 6702, 6779, 6856, 6934, 7012, 7091,
    7170, 7249, 7329, 7409, 7490, 7571, 7653, 7735, 7817, 7900, 7983, 8066, 8150, 8234, 8319, 8404,
    8489, 8575, 8661, 8748, 8834, 8922, 9009, 9097, 9185, 9273, 9362, 9451, 9541, 9630, 9720, 9811,
    9901, 9992, 10083, 10174, 10266, 10358, 10450, 10542, 10635, 10727, 10820, 10913, 11007, 11100, 11194, 11288,
    11382, 11476, 11571, 11665, 11760, 11855, 11950, 12045, 12140, 12236, 12331, 12427, 12522, 12618, 12714, 12809,
    12905, 13001, 13097, 13193, 13289, 13385, 13481, 13577, 13673, 13769, 13865, 13961, 14056, 14152, 14248, 14343,
    14439, 14534, 14630, 14725, 14820, 14915, 15010, 15104, 15199, 15293, 15387, 15481, 15575, 15669, 15762, 15855,
    15948, 16041, 16133, 16226, 16317, 16409, 16500, 16592, 16682, 16773, 16863, 16953, 17042, 17131, 17220, 17308,
    17396, 17484, 17571, 17658, 17744, 17830, 17916, 18001, 18086, 18170, 18254, 18337, 18420, 18502, 18584, 18665,
    18746, 18826, 18905, 18985, 19063, 19141, 19219, 19295, 19372, 19447, 19522, 19597, 19671, 19744, 19816, 19888,
    19959, 20030, 20100, 20169, 20238, 20306, 20373, 20439, 20505, 20570, 20634, 20698, 20760, 20822, 20884, 20944,
    21004, 21063, 21121, 21178, 21235, 21290, 21345, 21399, 21452, 21505, 21556, 21607, 21657, 21706, 21754, 21801,
    21848, 21893, 21938, 21982, 22025, 22066, 22107, 22148, 22187, 22225, 22262, 22299, 22334, 22369, 22402, 22435,
    22467, 22498, 22527, 22556, 22584, 22611, 22637, 22662, 22686, 22709, 22731, 22752, 22772, 22791, 22809, 22826,
    22842, 22857, 22872, 22885, 22897, 22908, 22918, 22927, 22935, 22942, 22948, 22953, 22957, 22960, 22962, 22963,
];

/// The reverb's resampling filter (39 taps, symmetric; 0x4000 in the middle and every other
/// tap zero, so it's a half-band filter): the effect input is filtered with it before being
/// taken at 24 kHz, and the effect output (24 kHz, with zeros between) is filtered with it,
/// doubled, back to 48 kHz.
const FIR: [i32; 39] = [
    -1, 0, 2, 0, -10, 0, 35, 0, -103, 0, 266, 0, -616, 0, 1332, 0, -2960, 0, 10246, 16384,
    10246, 0, -2960, 0, 1332, 0, -616, 0, 266, 0, -103, 0, 35, 0, -10, 0, 2, 0, -1,
];

fn clamp16(v: i32) -> i32 { v.clamp(-0x8000, 0x7FFF) }

// ---- the stepper behind envelopes and volume slides -----------------------------------------

/// How a level changes over time: a 7-bit rate (shift in bits 2-6, step in bits 0-1; bigger
/// is slower), up or down, linear or exponential, and (for volumes) which way round the phase
/// is.
#[derive(Clone, Copy, Debug)]
struct Rate {
    rate: u32,
    decrease: bool,
    exponential: bool,
    negative: bool,
    /// the rate field is all ones: the level never moves
    frozen: bool,
}

/// One sample of a level changing at `r`. A counter (`counter`) gains 0x8000 >> (shift - 11)
/// each sample (at least 1, unless frozen), and when its bit 15 comes on it's cleared and the
/// level moves by the step, (7 - step) << (11 - shift) up or (-8 + step) << (11 - shift) down.
/// Exponential decrease scales the step by the level; exponential increase above 0x6000 goes
/// four times slower. Returns the new level (not saturated yet) when the level moved.
fn rate_step(level: i32, counter: &mut u32, r: Rate) -> Option<i32> {
    let shift = (r.rate >> 2) as i32;
    let mut step = 7 - (r.rate & 3) as i32;
    if r.decrease != r.negative { step = !step; }
    step <<= (11 - shift).max(0);
    let mut inc = 0x8000u32 >> (shift - 11).clamp(0, 31);
    if r.exponential && !r.decrease && level > 0x6000 {
        if shift < 10 {
            step >>= 2;
        } else if shift >= 11 {
            inc >>= 2;
        } else {
            step >>= 1;
            inc >>= 1;
        }
    } else if r.exponential && r.decrease {
        step = step * level >> 15;
    }
    if !r.frozen { inc = inc.max(1); }
    *counter += inc;
    if *counter & 0x8000 == 0 { return None; }
    *counter = 0;
    Some(level + step)
}

/// Where a level stops: increasing ones at the 16-bit limits, decreasing ones at zero (from
/// either side, by the phase).
fn saturate(level: i32, r: Rate) -> i32 {
    if !r.decrease {
        clamp16(level)
    } else if r.negative {
        level.clamp(-0x8000, 0)
    } else {
        level.max(0)
    }
}

/// A volume register that can slide (voice volumes and the master volumes). Bit 15 clear:
/// "direct", bits 0-14 are the volume / 2, taken on the next sample. Bit 15 set: a slide from
/// where it is, bit 14 exponential, bit 13 down, bit 12 negative phase, bits 0-6 the rate.
#[derive(Clone, Copy, Default)]
struct Volume {
    reg: u16,
    /// the current volume (VOLX / MVOLX)
    cur: i32,
    counter: u32,
}

impl Volume {
    fn write(&mut self, v: u16) {
        self.reg = v;
        self.counter = 0;
    }

    fn tick(&mut self) {
        let r = self.reg;
        if r & 0x8000 == 0 {
            self.cur = ((r << 1) as i16) as i32;
            return;
        }
        let (exponential, decrease) = (r & 0x4000 != 0, r & 0x2000 != 0);
        let rate = Rate {
            rate: (r & 0x7F) as u32,
            decrease,
            exponential,
            // (the phase makes no difference to an exponential decrease)
            negative: r & 0x1000 != 0 && !(exponential && decrease),
            frozen: r & 0x7F == 0x7F,
        };
        if let Some(l) = rate_step(self.cur, &mut self.counter, rate) { self.cur = saturate(l, rate); }
    }
}

// ---- voices ---------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum Phase {
    Attack,
    Decay,
    Sustain,
    Release,
    #[default]
    Off,
}

#[derive(Clone, Copy, Default)]
struct Voice {
    vol: [Volume; 2],
    pitch: u16,
    adsr1: u16,
    adsr2: u16,
    /// the envelope's level (ENVX)
    env: i32,
    phase: Phase,
    env_counter: u32,
    /// start and loop addresses, and the block being played (its header's address), in words
    ssa: u32,
    lsa: u32,
    block: u32,
    /// LSAX was written since key on: loop start flags are ignored until the next one
    lsa_locked: bool,
    /// samples since key on
    age: u32,
    /// has been keyed on since power on (until then it doesn't read memory)
    running: bool,
    /// the pitch counter: bits 12 and up = which of the block's 28 samples, 4-11 = where
    /// between it and the one before
    counter: u32,
    /// the block's samples, as far as they've been decoded
    samples: [i16; 28],
    decoded: usize,
    /// the last three samples of the block before (for interpolating across the join)
    hist: [i16; 3],
    /// the ADPCM decoder's last two samples
    adpcm: [i32; 2],
    /// the last output (sample x envelope): what voice 1 and 3 write to memory, what pitch
    /// modulation uses
    outx: i32,
}

impl Voice {
    /// The 4-point gaussian interpolation at the pitch counter.
    fn interpolate(&self) -> i32 {
        let s = (self.counter >> 12) as isize;
        let i = ((self.counter >> 4) & 0xFF) as usize;
        let at = |k: isize| -> i32 { if k >= 0 { self.samples[k as usize] as i32 } else { self.hist[(3 + k) as usize] as i32 } };
        let out = (GAUSS[0xFF - i] * at(s - 3) >> 15)
            + (GAUSS[0x1FF - i] * at(s - 2) >> 15)
            + (GAUSS[0x100 + i] * at(s - 1) >> 15)
            + (GAUSS[i] * at(s) >> 15);
        clamp16(out)
    }
}

/// Decode one ADPCM nibble with the block's shift and filter, given the decoder's last two
/// samples (newest first).
fn decode_nibble(nibble: u16, shift: u16, filter: u16, prev: &mut [i32; 2]) -> i16 {
    // shifts 13-15 act like 9; there are five filters
    let shift = if shift > 12 { 9 } else { shift as i32 };
    let (f0, f1) = FILTERS[filter.min(4) as usize];
    let raw = (((nibble << 12) as i16) as i32) >> shift;
    let s = clamp16(raw + ((prev[0] * f0 + prev[1] * f1 + 32) >> 6));
    *prev = [s, prev[0]];
    s as i16
}

/// One sample of the ADSR envelope.
fn envelope(v: &mut Voice) {
    let (rate, decrease, exponential, frozen) = match v.phase {
        Phase::Attack => {
            let r = (v.adsr1 >> 8) & 0x7F;
            (r, false, v.adsr1 & 0x8000 != 0, r == 0x7F)
        }
        Phase::Decay => (((v.adsr1 >> 4) & 0xF) << 2, true, true, false),
        Phase::Sustain => {
            let r = (v.adsr2 >> 6) & 0x7F;
            (r, v.adsr2 & 0x4000 != 0, v.adsr2 & 0x8000 != 0, r == 0x7F)
        }
        Phase::Release => ((v.adsr2 & 0x1F) << 2, true, v.adsr2 & 0x20 != 0, v.adsr2 & 0x1F == 0x1F),
        Phase::Off => {
            v.env = 0;
            return;
        }
    };
    let r = Rate { rate: rate as u32, decrease, exponential, negative: false, frozen };
    if v.env < 0 {
        // a linear decrease past zero shows in ENVX for one sample (the manual's note), then
        // it's zero
        v.env = 0;
    } else if let Some(l) = rate_step(v.env, &mut v.env_counter, r) {
        v.env = if decrease && !exponential && v.env > 0 && l < 0 { l } else { saturate(l, r) };
    }
    match v.phase {
        Phase::Attack if v.env >= 0x7FFF => {
            v.phase = Phase::Decay;
            v.env_counter = 0;
        }
        Phase::Decay if v.env <= ((v.adsr1 & 0xF) as i32 + 1) * 0x800 => {
            v.phase = Phase::Sustain;
            v.env_counter = 0;
        }
        Phase::Release if v.env == 0 => v.phase = Phase::Off,
        _ => {}
    }
}

// ---- the effect unit ------------------------------------------------------------------------

/// The reverb's address registers (offsets in words from where the reverb is in its work
/// area), in register order from 0x2E4, two registers (high, low) each.
mod rv {
    pub const APF1_SIZE: usize = 0;
    pub const APF2_SIZE: usize = 1;
    pub const SAME_L_DST: usize = 2;
    pub const COMB1_L: usize = 4;
    pub const COMB2_L: usize = 6;
    pub const SAME_L_SRC: usize = 8;
    pub const DIFF_L_DST: usize = 10;
    pub const COMB3_L: usize = 12;
    pub const COMB4_L: usize = 14;
    pub const DIFF_L_SRC: usize = 16;
    pub const APF1_L_DST: usize = 18;
    pub const APF2_L_DST: usize = 20;
}

/// The effect volumes' offsets from the core's volume block (0x760 / 0x788).
mod ev {
    pub const IIR: u32 = 0x14;
    pub const COMB1: u32 = 0x16;
    pub const WALL: u32 = 0x1E;
    pub const APF1: u32 = 0x20;
    pub const APF2: u32 = 0x22;
    pub const IN_L: u32 = 0x24;
}

#[derive(Clone)]
struct Reverb {
    /// where the reverb is in its work area
    ba: u32,
    /// the last 64 inputs and outputs of each side, at 48 kHz (outputs with zeros between)
    input: [[i32; 64]; 2],
    output: [[i32; 64]; 2],
    at: usize,
    /// right side's turn
    right: bool,
}

impl Default for Reverb {
    fn default() -> Self { Reverb { ba: 0, input: [[0; 64]; 2], output: [[0; 64]; 2], at: 0, right: false } }
}

fn fir(h: &[i32; 64], at: usize) -> i32 {
    FIR.iter().enumerate().map(|(k, &c)| c * h[(at.wrapping_sub(k)) & 63]).sum()
}

// ---- the chip -------------------------------------------------------------------------------

#[derive(Default)]
struct Dma {
    /// IOP clocks until the transfer is done (None = no transfer)
    left: Option<u64>,
    /// where the IOP channel's address ends up
    end_madr: u32,
}

struct Core {
    /// registers kept as written (the mixing switches, effect addresses and the rest)
    regs: Vec<u16>,
    voices: [Voice; 24],
    attr: u16,
    statx: u16,
    tsa: u32,
    irqa: u32,
    admas: u16,
    endx: u32,
    kon: u32,
    koff: u32,
    mvol: [Volume; 2],
    noise_timer: i32,
    noise_level: u16,
    reverb: Reverb,
    dma: Dma,
    /// AutoDMA: words waiting to go into the input area, which halves hold unplayed data,
    /// and the IOP channel's final address
    adma_queue: VecDeque<u16>,
    adma_full: [bool; 2],
    adma_madr: Option<u32>,
}

impl Core {
    fn new() -> Core {
        Core {
            regs: vec![0; 0x200],
            voices: [Voice::default(); 24],
            attr: 0,
            statx: STATX_DMA_MODE,
            tsa: 0,
            irqa: 0x800,
            admas: 0,
            endx: 0xFF_FFFF,
            kon: 0,
            koff: 0,
            mvol: [Volume::default(); 2],
            noise_timer: 0,
            noise_level: 0,
            reverb: Reverb::default(),
            dma: Dma::default(),
            adma_queue: VecDeque::new(),
            adma_full: [false; 2],
            adma_madr: None,
        }
    }

    /// A 24-bit voice mask from a register pair (voices 0-15, then 16-23).
    fn mask(&self, o: u32) -> u32 {
        let i = (o / 2) as usize;
        self.regs[i] as u32 | (self.regs[i + 1] as u32 & 0xFF) << 16
    }

    /// An address from a register pair (high 6 bits, low 16).
    fn pair(&self, o: u32) -> u32 {
        let i = (o / 2) as usize;
        (self.regs[i] as u32 & 0x3F) << 16 | self.regs[i + 1] as u32
    }

    fn esa(&self) -> u32 { self.pair(0x2E0) & RAM_MASK }
    fn eea(&self) -> u32 { ((self.regs[0x33C / 2] as u32 & 0x3F) << 16 | 0xFFFF) & RAM_MASK }
}

pub struct Spu2 {
    pub ram: Vec<u16>,
    cores: [Core; 2],
    /// 0x760-0x7FF: the cores' volumes and effect volumes, and the S/PDIF output
    shared: Vec<u16>,
    irq_info: u16,
    /// IOP clocks toward the next sample
    clock: u32,
    /// where in the input/output areas' 512-word double buffers the cores are
    pos: u32,
    /// raise IOP interrupt 9
    pub irq: bool,
    /// a core's DMA finished: (IOP channel, its final address)
    pub dma_done: Vec<(usize, u32)>,
    /// samples made so far
    pub samples: u64,
    /// how many times each core has keyed a voice on (for reports and tests)
    pub key_ons: [u64; 2],
    /// keep what comes out (in `audio`)
    pub capture: bool,
    /// what came out, while `capture` is on: 48 kHz stereo, left then right
    pub audio: Vec<i16>,
}

impl Default for Spu2 {
    fn default() -> Self { Spu2::new() }
}

/// A register's place: which core (or None for the shared ones) and its offset in that core.
fn split(offset: u32) -> (Option<usize>, u32) {
    let o = offset & 0x7FF;
    if o >= 0x760 { (None, o) } else { (Some((o >> 10) as usize), o & 0x3FF) }
}

impl Spu2 {
    pub fn new() -> Spu2 {
        Spu2 {
            ram: vec![0; RAM_WORDS],
            cores: [Core::new(), Core::new()],
            shared: vec![0; 0x50],
            irq_info: 0,
            clock: 0,
            pos: 0,
            irq: false,
            dma_done: Vec::new(),
            samples: 0,
            key_ons: [0; 2],
            capture: false,
            audio: Vec::new(),
        }
    }

    /// Something touched sound memory at `addr`: a core watching that address interrupts.
    fn touch(&mut self, addr: u32) {
        let addr = addr & RAM_MASK;
        for c in 0..2 {
            let core = &self.cores[c];
            if core.attr & ATTR_IRQ_ENABLE != 0 && core.irqa == addr && self.irq_info & (4 << c) == 0 {
                self.irq_info |= 4 << c;
                self.irq = true;
            }
        }
    }

    /// The same for a run of `len` words from `start` (wrapping round memory).
    fn touch_range(&mut self, start: u32, len: u32) {
        for c in 0..2 {
            let core = &self.cores[c];
            if core.attr & ATTR_IRQ_ENABLE == 0 || self.irq_info & (4 << c) != 0 { continue; }
            if core.irqa.wrapping_sub(start) & RAM_MASK < len {
                self.irq_info |= 4 << c;
                self.irq = true;
            }
        }
    }

    fn read_ram(&mut self, addr: u32) -> u16 {
        let a = addr & RAM_MASK;
        self.touch(a);
        self.ram[a as usize]
    }

    fn write_ram(&mut self, addr: u32, v: u16) {
        let a = addr & RAM_MASK;
        self.ram[a as usize] = v;
        self.touch(a);
    }

    /// A signed value from the shared volume block of core `c`.
    fn vol(&self, c: usize, off: u32) -> i32 { self.shared[((c as u32 * 0x28 + off) / 2) as usize] as i16 as i32 }

    // ---- registers ---------------------------------------------------------------------

    pub fn read16(&mut self, offset: u32) -> u16 {
        let (core, o) = split(offset);
        let Some(c) = core else {
            if o < 0x7B0 {
                let (c, r) = (((o - 0x760) / 0x28) as usize, (o - 0x760) % 0x28);
                match r {
                    0x0 | 0x2 => return self.cores[c].mvol[(r / 2) as usize].reg,
                    0x10 | 0x12 => return self.cores[c].mvol[((r - 0x10) / 2) as usize].cur as u16,
                    _ => {}
                }
            }
            return match o {
                0x7C2 => self.irq_info,
                _ => self.shared[((o - 0x760) / 2) as usize],
            };
        };
        let k = &self.cores[c];
        match o {
            0x000..=0x17F => {
                let v = &k.voices[(o / 16) as usize];
                match o & 0xF {
                    0x0 => v.vol[0].reg,
                    0x2 => v.vol[1].reg,
                    0x4 => v.pitch,
                    0x6 => v.adsr1,
                    0x8 => v.adsr2,
                    0xA => v.env as u16,
                    0xC => v.vol[0].cur as u16,
                    _ => v.vol[1].cur as u16,
                }
            }
            0x19A => k.attr,
            0x19C => (k.irqa >> 16) as u16,
            0x19E => k.irqa as u16,
            0x1A0 => k.kon as u16,
            0x1A2 => (k.kon >> 16) as u16,
            0x1A4 => k.koff as u16,
            0x1A6 => (k.koff >> 16) as u16,
            0x1A8 => (k.tsa >> 16) as u16,
            0x1AA => k.tsa as u16,
            0x1B0 => k.admas,
            0x1C0..=0x2DF => {
                let v = &k.voices[((o - 0x1C0) / 12) as usize];
                let a = match (o - 0x1C0) % 12 / 4 {
                    0 => v.ssa,
                    1 => v.lsa,
                    // NAX: the word to be read next
                    _ => v.block + 1 + (v.counter >> 14).min(6),
                };
                if (o - 0x1C0) % 4 == 0 { (a >> 16) as u16 } else { a as u16 }
            }
            0x340 => k.endx as u16,
            0x342 => (k.endx >> 16) as u16,
            0x344 => k.statx,
            _ => k.regs[(o / 2) as usize],
        }
    }

    pub fn write16(&mut self, offset: u32, v: u16) {
        let (core, o) = split(offset);
        let Some(c) = core else {
            self.shared[((o - 0x760) / 2) as usize] = v;
            if o < 0x7B0 {
                let (c, r) = (((o - 0x760) / 0x28) as usize, (o - 0x760) % 0x28);
                match r {
                    0x0 | 0x2 => self.cores[c].mvol[(r / 2) as usize].write(v),
                    0x10 | 0x12 => self.cores[c].mvol[((r - 0x10) / 2) as usize].cur = v as i16 as i32,
                    _ => {}
                }
            }
            if o == 0x7C2 { self.irq_info = v; }
            return;
        };
        let hi = |old: u32| (old & 0xFFFF) | ((v as u32 & 0x3F) << 16) & RAM_MASK;
        let lo = |old: u32| (old & 0xF_0000) | v as u32;
        match o {
            0x000..=0x17F => {
                let voice = &mut self.cores[c].voices[(o / 16) as usize];
                match o & 0xF {
                    0x0 => voice.vol[0].write(v),
                    0x2 => voice.vol[1].write(v),
                    0x4 => voice.pitch = v,
                    0x6 => voice.adsr1 = v,
                    0x8 => voice.adsr2 = v,
                    0xA => voice.env = v as i16 as i32,
                    0xC => voice.vol[0].cur = v as i16 as i32,
                    _ => voice.vol[1].cur = v as i16 as i32,
                }
            }
            0x19A => {
                let k = &mut self.cores[c];
                k.attr = v;
                if (v >> 4) & 3 != 0 { k.statx |= STATX_DMA_MODE; } else { k.statx &= !STATX_DMA_MODE; }
                if v & ATTR_IRQ_ENABLE == 0 { self.irq_info &= !(4 << c); }
            }
            0x19C => self.cores[c].irqa = hi(self.cores[c].irqa),
            0x19E => self.cores[c].irqa = lo(self.cores[c].irqa),
            0x1A0 => self.cores[c].kon |= v as u32,
            0x1A2 => self.cores[c].kon |= (v as u32 & 0xFF) << 16,
            0x1A4 => self.cores[c].koff |= v as u32,
            0x1A6 => self.cores[c].koff |= (v as u32 & 0xFF) << 16,
            0x1A8 => self.cores[c].tsa = hi(self.cores[c].tsa),
            0x1AA => self.cores[c].tsa = lo(self.cores[c].tsa),
            // the data port: one word into memory at TSA
            0x1AC => {
                let a = self.cores[c].tsa;
                self.write_ram(a, v);
                self.cores[c].tsa = (a + 1) & RAM_MASK;
            }
            0x1B0 => {
                let k = &mut self.cores[c];
                k.admas = v;
                if v & (1 << c) == 0 {
                    k.adma_queue.clear();
                    k.adma_full = [false; 2];
                }
            }
            0x1C0..=0x2DF => {
                let field = (o - 0x1C0) % 12 / 4;
                let voice = &mut self.cores[c].voices[((o - 0x1C0) / 12) as usize];
                match field {
                    0 => voice.ssa = if (o - 0x1C0) % 4 == 0 { hi(voice.ssa) } else { lo(voice.ssa) },
                    1 => {
                        // the manual: a new loop point takes over from the waveform's loop start
                        // flags until the next key on, but not in the first 4 samples after it
                        if voice.running && voice.age < 4 { return; }
                        voice.lsa = if (o - 0x1C0) % 4 == 0 { hi(voice.lsa) } else { lo(voice.lsa) };
                        if voice.running { voice.lsa_locked = true; }
                    }
                    _ => {
                        let a = if (o - 0x1C0) % 4 == 0 { hi(voice.block) } else { lo(voice.block) };
                        voice.block = a & !7;
                        voice.decoded = 0;
                        voice.counter &= 0xFFF;
                    }
                }
            }
            0x2E0 | 0x2E2 => {
                let k = &mut self.cores[c];
                k.regs[(o / 2) as usize] = v;
                // the reverb starts again from the start of its work area
                k.reverb.ba = k.esa();
            }
            // ENDX: the hardware sets these; writing clears them
            0x340 => self.cores[c].endx &= 0xFF_0000,
            0x342 => self.cores[c].endx &= 0xFFFF,
            _ => self.cores[c].regs[(o / 2) as usize] = v,
        }
    }

    // ---- DMA -----------------------------------------------------------------------------

    /// IOP DMA into the SPU2 (`core` 0 = channel 4, 1 = channel 7): `words` 16-bit words, the
    /// channel's address ending at `end_madr`.
    pub fn dma_write(&mut self, core: usize, words: Vec<u16>, end_madr: u32) {
        let k = &mut self.cores[core];
        if k.admas & (1 << core) != 0 {
            k.adma_queue.extend(words);
            k.adma_madr = Some(end_madr);
            self.adma_fill(core);
            return;
        }
        let start = k.tsa;
        let n = words.len() as u32;
        for (i, w) in words.into_iter().enumerate() {
            self.ram[(start as usize + i) & (RAM_WORDS - 1)] = w;
        }
        // the transfer leaves TSA one past the end (Sony's note on interrupts after transfers)
        self.touch_range(start, n + 1);
        let k = &mut self.cores[core];
        k.tsa = (start + n) & RAM_MASK;
        k.dma = Dma { left: Some((n as u64 * DMA_CLOCKS_PER_WORD).max(1)), end_madr };
    }

    /// IOP DMA out of the SPU2: `count` words from TSA.
    pub fn dma_read(&mut self, core: usize, count: usize, end_madr: u32) -> Vec<u16> {
        let start = self.cores[core].tsa;
        let out: Vec<u16> = (0..count).map(|i| self.ram[(start as usize + i) & (RAM_WORDS - 1)]).collect();
        // reading leaves the address 0x20 past the end
        self.touch_range(start, count as u32 + 0x20);
        let k = &mut self.cores[core];
        k.tsa = (start + count as u32) & RAM_MASK;
        k.dma = Dma { left: Some((count as u64 * DMA_CLOCKS_PER_WORD).max(1)), end_madr };
        out
    }

    /// AutoDMA: put the next 512 words (256 left samples, 256 right) into a free half (the
    /// one that isn't playing, if both are free).
    fn adma_fill(&mut self, c: usize) {
        loop {
            let playing = (self.pos >> 8) as usize;
            let k = &mut self.cores[c];
            if k.adma_queue.is_empty() { break; }
            let half = match k.adma_full {
                [true, true] => break,
                [false, false] => 1 - playing,
                [a, _] => a as usize,
            };
            let block: Vec<u16> = k.adma_queue.drain(..k.adma_queue.len().min(512)).collect();
            k.adma_full[half] = true;
            let base = 0x2000 + c as u32 * 0x400 + half as u32 * 0x100;
            for (i, w) in block.into_iter().enumerate() {
                let a = if i < 256 { base + i as u32 } else { base + 0x200 + (i as u32 - 256) };
                self.write_ram(a, w);
            }
        }
        let k = &mut self.cores[c];
        if k.adma_queue.is_empty() && let Some(m) = k.adma_madr.take() {
            self.dma_done.push((if c == 0 { 4 } else { 7 }, m));
        }
    }

    // ---- time --------------------------------------------------------------------------

    /// Let `clocks` IOP clocks pass.
    pub fn tick(&mut self, clocks: u32) {
        for c in 0..2 {
            let k = &mut self.cores[c];
            if let Some(left) = k.dma.left {
                if left > clocks as u64 { k.dma.left = Some(left - clocks as u64); } else {
                    k.dma.left = None;
                    self.dma_done.push((if c == 0 { 4 } else { 7 }, k.dma.end_madr));
                }
            }
        }
        self.clock += clocks;
        while self.clock >= CLOCKS_PER_SAMPLE {
            self.clock -= CLOCKS_PER_SAMPLE;
            self.sample();
        }
    }

    /// One 48 kHz sample.
    fn sample(&mut self) {
        self.samples += 1;
        let (l0, r0) = self.core_sample(0, (0, 0));
        // core 0's output, written to memory on its way to core 1
        let sin = 0x800 + self.pos;
        self.write_ram(sin, l0 as u16);
        self.write_ram(sin + 0x200, r0 as u16);
        let (l1, r1) = self.core_sample(1, (l0, r0));
        if self.capture {
            self.audio.push(l1 as i16);
            self.audio.push(r1 as i16);
        }
        self.pos = (self.pos + 1) & 0x1FF;
        // a half of the input double buffer has been played: it's free for AutoDMA
        if self.pos & 0xFF == 0 {
            let done = (1 - (self.pos >> 8)) as usize;
            for c in 0..2 {
                if self.cores[c].adma_full[done] {
                    self.cores[c].adma_full[done] = false;
                    self.adma_fill(c);
                }
            }
        }
    }

    /// One sample of core `c`, with `ext` coming in from outside (core 0's output, for core 1).
    fn core_sample(&mut self, c: usize, ext: (i32, i32)) -> (i32, i32) {
        let (on, off) = (std::mem::take(&mut self.cores[c].kon), std::mem::take(&mut self.cores[c].koff));
        for v in 0..24 {
            if off & (1 << v) != 0 { self.key_off(c, v); }
            if on & (1 << v) != 0 { self.key_on(c, v); }
        }
        self.noise(c);

        // the voices
        let k = &self.cores[c];
        let before: [i32; 24] = std::array::from_fn(|v| k.voices[v].outx);
        let (pmon, non) = (k.mask(0x180), k.mask(0x184));
        let switches = [k.mask(0x188), k.mask(0x190), k.mask(0x18C), k.mask(0x194)];
        // dry left, dry right, wet left, wet right
        let mut sums = [0i32; 4];
        for v in 0..24 {
            let modulator = (v > 0 && pmon & (1 << v) != 0).then(|| before[v - 1]);
            let x = self.run_voice(c, v, modulator, non & (1 << v) != 0);
            let voice = &mut self.cores[c].voices[v];
            voice.vol[0].tick();
            voice.vol[1].tick();
            let (l, r) = (x * voice.vol[0].cur >> 15, x * voice.vol[1].cur >> 15);
            for (i, s) in sums.iter_mut().enumerate() {
                if switches[i] & (1 << v) != 0 { *s += if i % 2 == 0 { l } else { r }; }
            }
        }
        let sums = sums.map(clamp16);

        // the output area: voices 1 and 3, then the four sums
        let pos = self.pos;
        let (v1, v3) = (self.cores[c].voices[1].outx, self.cores[c].voices[3].outx);
        let out = 0x400 + c as u32 * 0x800 + pos;
        self.write_ram(out, v1 as u16);
        self.write_ram(out + 0x200, v3 as u16);
        let memout = 0x1000 + c as u32 * 0x800 + pos;
        for (i, &s) in sums.iter().enumerate() {
            self.write_ram(memout + i as u32 * 0x200, s as u16);
        }

        // the sound data input (AutoDMA's double buffer) and the external input
        let input = 0x2000 + c as u32 * 0x400 + pos;
        let (il, ir) = (self.read_ram(input) as i16 as i32, self.read_ram(input + 0x200) as i16 as i32);
        let (bl, br) = (il * self.vol(c, 0xC) >> 15, ir * self.vol(c, 0xE) >> 15);
        let (al, ar) = if c == 1 { (ext.0 * self.vol(c, 0x8) >> 15, ext.1 * self.vol(c, 0xA) >> 15) } else { (0, 0) };

        // MMIX: which of them go to the dry side and which to the effect
        let m = self.cores[c].regs[0x198 / 2];
        let on = |bit: u32, x: i32| if m & (1 << bit) != 0 { x } else { 0 };
        let dry_l = on(11, sums[0]) + on(7, bl) + on(3, al);
        let dry_r = on(10, sums[1]) + on(6, br) + on(2, ar);
        let wet_l = on(9, sums[2]) + on(5, bl) + on(1, al);
        let wet_r = on(8, sums[3]) + on(4, br) + on(0, ar);

        let (el, er) = self.effect(c, clamp16(wet_l), clamp16(wet_r));
        let (el, er) = (el * self.vol(c, 0x4) >> 15, er * self.vol(c, 0x6) >> 15);

        let k = &mut self.cores[c];
        k.mvol[0].tick();
        k.mvol[1].tick();
        (clamp16(clamp16(dry_l + el) * k.mvol[0].cur >> 15), clamp16(clamp16(dry_r + er) * k.mvol[1].cur >> 15))
    }

    fn noise(&mut self, c: usize) {
        let k = &mut self.cores[c];
        let shift = (k.attr >> 10) & 0xF;
        let step = ((k.attr >> 8) & 3) as i32 + 4;
        k.noise_timer -= step;
        let l = k.noise_level;
        let parity = ((l >> 15) ^ (l >> 12) ^ (l >> 11) ^ (l >> 10) ^ 1) & 1;
        if k.noise_timer < 0 {
            k.noise_level = (l << 1) | parity;
            k.noise_timer += 0x20000 >> shift;
            if k.noise_timer < 0 { k.noise_timer += 0x20000 >> shift; }
        }
    }

    fn key_on(&mut self, c: usize, v: usize) {
        self.key_ons[c] += 1;
        let k = &mut self.cores[c];
        k.endx &= !(1 << v);
        let voice = &mut k.voices[v];
        voice.running = true;
        voice.block = voice.ssa & !7;
        voice.counter = 0;
        voice.decoded = 0;
        voice.hist = [0; 3];
        voice.adpcm = [0; 2];
        voice.env = 0;
        voice.env_counter = 0;
        voice.phase = Phase::Attack;
        voice.lsa_locked = false;
        voice.age = 0;
        self.enter_block(c, v);
    }

    fn key_off(&mut self, c: usize, v: usize) {
        let voice = &mut self.cores[c].voices[v];
        if voice.phase != Phase::Off {
            voice.phase = Phase::Release;
            voice.env_counter = 0;
        }
    }

    /// A voice moves to a new block: a loop start flag makes it the loop point.
    fn enter_block(&mut self, c: usize, v: usize) {
        let block = self.cores[c].voices[v].block;
        let header = self.ram[(block & RAM_MASK) as usize];
        let voice = &mut self.cores[c].voices[v];
        voice.decoded = 0;
        if header & 0x400 != 0 && !voice.lsa_locked { voice.lsa = block; }
    }

    /// Decode the voice's block up to sample `s` (a word, four samples, at a time, with the
    /// header's shift and filter as they are when the word is read).
    fn decode_to(&mut self, c: usize, v: usize, s: usize) {
        let block = self.cores[c].voices[v].block;
        while self.cores[c].voices[v].decoded <= s {
            let d = self.cores[c].voices[v].decoded;
            let header = self.ram[(block & RAM_MASK) as usize];
            let word = self.ram[((block + 1 + d as u32 / 4) & RAM_MASK) as usize];
            let voice = &mut self.cores[c].voices[v];
            for i in 0..4 {
                voice.samples[d + i] = decode_nibble((word >> (4 * i)) & 0xF, header & 0xF, (header >> 4) & 7, &mut voice.adpcm);
            }
            voice.decoded = d + 4;
        }
    }

    /// One sample of a voice: its output (sample x envelope), then its envelope and pitch
    /// counter move on.
    fn run_voice(&mut self, c: usize, v: usize, modulator: Option<i32>, noise: bool) -> i32 {
        if !self.cores[c].voices[v].running {
            self.cores[c].voices[v].outx = 0;
            return 0;
        }
        let (block, s) = {
            let voice = &self.cores[c].voices[v];
            (voice.block, (voice.counter >> 12) as usize)
        };
        self.decode_to(c, v, s);
        // each sample the hardware reads the block's header and the word being played
        self.touch(block);
        self.touch(block + 1 + s as u32 / 4);
        let noise_level = self.cores[c].noise_level as i16 as i32;
        let voice = &mut self.cores[c].voices[v];
        let sample = if noise { noise_level } else { voice.interpolate() };
        let out = sample * voice.env >> 15;
        voice.outx = out;
        envelope(voice);
        voice.age = voice.age.saturating_add(1);

        let mut step = voice.pitch as u32;
        if let Some(m) = modulator {
            step = (((voice.pitch as i16 as i32) * (m + 0x8000)) >> 15) as u32 & 0xFFFF;
        }
        if step > 0x3FFF { step = 0x4000; }
        voice.counter += step;
        if voice.counter >= 28 << 12 {
            voice.counter -= 28 << 12;
            self.end_of_block(c, v);
        }
        out
    }

    /// A voice has played its block's last sample: follow the block's loop flags.
    fn end_of_block(&mut self, c: usize, v: usize) {
        self.decode_to(c, v, 27);
        let block = self.cores[c].voices[v].block;
        let flags = self.ram[(block & RAM_MASK) as usize] >> 8;
        let k = &mut self.cores[c];
        let voice = &mut k.voices[v];
        voice.hist = [voice.samples[25], voice.samples[26], voice.samples[27]];
        if flags & 1 != 0 {
            k.endx |= 1 << v;
            voice.block = voice.lsa & !7 & RAM_MASK;
            if flags & 2 == 0 {
                // an end without repeat: silent from here (the voice still runs on from the
                // loop point)
                voice.phase = Phase::Release;
                voice.env = 0;
            }
        } else {
            voice.block = (block + 8) & RAM_MASK;
        }
        self.enter_block(c, v);
    }

    // ---- effects -------------------------------------------------------------------------

    /// One sample through core `c`'s effect unit. The reverb itself runs at 24 kHz, left on
    /// one sample and right on the next: its input is filtered before it's taken, and its
    /// output, with zeros between, is filtered after.
    fn effect(&mut self, c: usize, wet_l: i32, wet_r: i32) -> (i32, i32) {
        let rv = &mut self.cores[c].reverb;
        let at = rv.at;
        rv.input[0][at] = wet_l;
        rv.input[1][at] = wet_r;
        let side = rv.right as usize;
        let x = fir(&rv.input[side], at) >> 15;
        let y = if self.cores[c].attr & ATTR_EFFECTS != 0 { self.reverb(c, side == 1, x) } else { 0 };
        let k = &mut self.cores[c];
        let rv = &mut k.reverb;
        rv.output[side][at] = y;
        rv.output[1 - side][at] = 0;
        let out = (clamp16(fir(&rv.output[0], at) >> 14), clamp16(fir(&rv.output[1], at) >> 14));
        rv.at = (at + 1) & 63;
        rv.right = !rv.right;
        if side == 1 {
            // on to the next word of the work area
            let (esa, eea) = (k.esa(), k.eea());
            let rv = &mut k.reverb;
            rv.ba += 1;
            if rv.ba > eea || rv.ba < esa { rv.ba = esa; }
        }
        out
    }

    /// The reverb's address `off` words on from where it is, `back` words back (wrapping round
    /// the work area).
    fn reverb_addr(&self, c: usize, off: u32, back: u32) -> u32 {
        let k = &self.cores[c];
        let (esa, eea) = (k.esa(), k.eea());
        if eea < esa { return esa; }
        let size = (eea - esa + 1) as i64;
        let rel = (k.reverb.ba as i64 - esa as i64) + off as i64 - back as i64;
        esa + rel.rem_euclid(size) as u32
    }

    /// One side of the reverb (PSX-SPX's formula, with the reads and writes in the order the
    /// hardware does them): same-side and cross-side reflections into the work area, four comb
    /// taps from it, two all-pass filters. Returns the side's output (before EVOL).
    fn reverb(&mut self, c: usize, right: bool, input: i32) -> i32 {
        let side = right as usize;
        let reg = |s: &Self, i: usize| s.cores[c].pair(0x2E4 + i as u32 * 4);
        let vol = |s: &Self, off: u32| s.vol(c, off);
        let at = |s: &Self, i: usize, back: u32| s.reverb_addr(c, reg(s, i), back);

        let vin = vol(self, ev::IN_L + 2 * side as u32);
        let (viir, vwall) = (vol(self, ev::IIR), vol(self, ev::WALL));
        let inp = input * vin >> 15;
        // the IIR filter, with the hardware's quirk at vIIR = -0x8000 (the result negated)
        let iir = |src: i32, prev: i32| {
            let v = (clamp16(inp + (src * vwall >> 15) - prev) * viir >> 15) + prev;
            clamp16(if viir == -0x8000 { -v } else { v })
        };

        let a = at(self, rv::SAME_L_SRC + side, 0);
        let same_src = self.read_ram(a) as i16 as i32;
        let a = at(self, rv::SAME_L_DST + side, 1);
        let same_prev = self.read_ram(a) as i16 as i32;
        let a = at(self, rv::DIFF_L_SRC + (1 - side), 0);
        let diff_src = self.read_ram(a) as i16 as i32;
        let a = at(self, rv::SAME_L_DST + side, 0);
        self.write_ram(a, iir(same_src, same_prev) as u16);
        let a = at(self, rv::DIFF_L_DST + side, 1);
        let diff_prev = self.read_ram(a) as i16 as i32;
        let mut comb = [0i32; 4];
        let a = at(self, rv::COMB1_L + side, 0);
        comb[0] = self.read_ram(a) as i16 as i32;
        let a = at(self, rv::DIFF_L_DST + side, 0);
        self.write_ram(a, iir(diff_src, diff_prev) as u16);
        for (i, r) in [rv::COMB2_L, rv::COMB3_L, rv::COMB4_L].into_iter().enumerate() {
            let a = at(self, r + side, 0);
            comb[i + 1] = self.read_ram(a) as i16 as i32;
        }
        let apf1_size = reg(self, rv::APF1_SIZE);
        let apf2_size = reg(self, rv::APF2_SIZE);
        let a = at(self, rv::APF1_L_DST + side, apf1_size);
        let apf1_src = self.read_ram(a) as i16 as i32;
        let a = at(self, rv::APF2_L_DST + side, apf2_size);
        let apf2_src = self.read_ram(a) as i16 as i32;

        let out = clamp16((0..4).map(|i| vol(self, ev::COMB1 + 2 * i as u32) * comb[i] >> 15).sum());
        let (va1, va2) = (vol(self, ev::APF1), vol(self, ev::APF2));
        let t1 = clamp16(out - (va1 * apf1_src >> 15));
        let out = clamp16((t1 * va1 >> 15) + apf1_src);
        let t2 = clamp16(out - (va2 * apf2_src >> 15));
        let out = clamp16((t2 * va2 >> 15) + apf2_src);
        let a = at(self, rv::APF1_L_DST + side, 0);
        self.write_ram(a, t1 as u16);
        let a = at(self, rv::APF2_L_DST + side, 0);
        self.write_ram(a, t2 as u16);
        out
    }

    /// The level a core's DMA or AutoDMA is at (for tests and reports).
    pub fn statx(&self, core: usize) -> u16 { self.cores[core].statx }

    /// Take what's come out so far (see `capture`).
    pub fn take_audio(&mut self) -> Vec<i16> { std::mem::take(&mut self.audio) }
}

/// A WAV file (16-bit stereo at 48 kHz) of `samples` (left, right, left, right...).
pub fn wav(samples: &[i16]) -> Vec<u8> {
    let data = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data as usize);
    out.extend(b"RIFF");
    out.extend((36 + data).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend(1u16.to_le_bytes()); // PCM
    out.extend(2u16.to_le_bytes()); // stereo
    out.extend(SAMPLE_RATE.to_le_bytes());
    out.extend((SAMPLE_RATE * 4).to_le_bytes());
    out.extend(4u16.to_le_bytes());
    out.extend(16u16.to_le_bytes());
    out.extend(b"data");
    out.extend(data.to_le_bytes());
    for s in samples { out.extend(s.to_le_bytes()); }
    out
}

#[cfg(test)]
#[path = "spu2_tests.rs"]
mod tests;
